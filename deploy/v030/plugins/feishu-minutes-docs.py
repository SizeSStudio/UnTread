#!/usr/bin/env python3
"""Read-only 0-token Feishu Minutes & Shared Docs/Wiki collector for `ut sources sync --only plugins`.

Design guarantees:
- Pure Python 3 standard library, zero LLM calls (0-token).
- Strictly read-only:
  - Only invokes `lark-cli minutes +search --as user`, `lark-cli minutes +detail --as user`,
    and `lark-cli docs +fetch --as user`. Never mutates anything in Feishu.
  - Opens `$UT_HOME/ut-kb.sqlite` strictly read-only (`file:<path>?mode=ro` + `PRAGMA query_only=ON`).
- Hard privacy isolation (fail-closed):
  - Any Feishu doc/wiki URL that appears ONLY in `source:feishu_dm` or `sensitivity='private_self'`
    (or `personal:*` / `study:personal` domain) records is emitted with
    `sensitivity = "private_self"`, `domain = "personal"`, `is_private = True`, and NO `project_hint`,
    so `AccessScope::WorkOnly` can never read it.
  - Work group/mail referenced docs inherit project routing hints (`entity_id` / `work:project:*` /
    `[群名]`) exclusively from non-private references.
- Strict timezone accuracy:
  - Naive local timestamps (e.g. `2026.12.21 11:00:06`) are anchored to `FEISHU_MINUTES_TZ`
    (default `Asia/Shanghai`, falling back to host local timezone) before converting to UTC `Z`.
    Never produces +8h future timestamps.
- Idempotent incremental cursor stored under `$UT_HOME/state/feishu-minutes-docs-cursor.json`
  (0600 atomic write) with bounded state size. `--dry-run` never mutates the cursor file.
- Fault-tolerant: single-item permission errors, deleted docs, or timeouts warn on stderr and
  never abort the rest of the batch.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timedelta, timezone, tzinfo
import hashlib
import html
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from typing import Any
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

MAX_TITLE_CHARS = 160
MAX_SUMMARY_CHARS = 240
MAX_SEEN_MINUTES = 1000
MAX_SEEN_DOCS = 2000
FUTURE_TOLERANCE_MS = 60_000
MINUTES_OVERLAP_HOURS = 48

FEISHU_DOC_URL_RE = re.compile(
    r"https://([A-Za-z0-9.-]+\.feishu\.cn)/(docx|wiki)/([A-Za-z0-9]+)"
)
HTML_TAG_RE = re.compile(r"</?[A-Za-z][^>]*>")
TITLE_TAG_RE = re.compile(r"<title>\s*(.*?)\s*</title>", flags=re.IGNORECASE | re.DOTALL)
MD_H1_RE = re.compile(r"^\s*#\s+(.+?)\s*$", flags=re.MULTILINE)
BRACKET_CHANNEL_RE = re.compile(r"^\s*\[([^\[\]]+)\]")
TRANSCRIPT_HEADER_RE = re.compile(
    r"^\s*([0-9]{4}[./-][0-9]{1,2}[./-][0-9]{1,2}\s+[0-9]{1,2}:[0-9]{2}(?::[0-9]{2})?)"
    r"(?:\s+([A-Z]{2,5}|[+-][0-9]{2}:?[0-9]{2}))?(?:\s*\|\s*(.+?))?\s*$"
)
DESC_OWNER_RE = re.compile(r"所有者\s*[:：]\s*(.+?)(?=\s+(?:开始时间|时长)\s*[:：]|$)")
DESC_START_RE = re.compile(
    r"开始时间\s*[:：]\s*([0-9]{4}[./-][0-9]{1,2}[./-][0-9]{1,2}"
    r"(?:[T\s][0-9]{1,2}:[0-9]{2}(?::[0-9]{2})?(?:[Zz]|[+-][0-9]{2}:?[0-9]{2})?)?)"
)
DESC_DURATION_RE = re.compile(r"时长\s*[:：]\s*(.+?)$")
DISPLAY_KEYWORDS_RE = re.compile(r"关键词\s*[:：]\s*(.+?)$")

NAIVE_DT_FORMATS: tuple[str, ...] = (
    "%Y.%m.%d %H:%M:%S",
    "%Y.%m.%d %H:%M",
    "%Y.%m.%d",
    "%Y-%m-%d %H:%M:%S.%f",
    "%Y-%m-%d %H:%M:%S",
    "%Y-%m-%d %H:%M",
    "%Y-%m-%d",
    "%Y/%m/%d %H:%M:%S",
    "%Y/%m/%d %H:%M",
    "%Y/%m/%d",
    "%Y-%m-%dT%H:%M:%S",
    "%Y-%m-%dT%H:%M",
)

TZ_ABBREV_OFFSETS: dict[str, tzinfo] = {
    "UTC": timezone.utc,
    "GMT": timezone.utc,
    "Z": timezone.utc,
    "CST": timezone(timedelta(hours=8)),
    "HKT": timezone(timedelta(hours=8)),
    "SGT": timezone(timedelta(hours=8)),
    "JST": timezone(timedelta(hours=9)),
}


def _warn(msg: str) -> None:
    sys.stderr.write(f"[feishu-minutes-docs] WARN: {msg}\n")
    sys.stderr.flush()


def _info(msg: str) -> None:
    sys.stderr.write(f"[feishu-minutes-docs] INFO: {msg}\n")
    sys.stderr.flush()


def _parse_bool(raw: str | None, default: bool) -> bool:
    if raw is None or raw.strip() == "":
        return default
    return raw.strip().lower() in {"1", "true", "yes", "on"}


def _parse_int(raw: str | None, default: int, lo: int, hi: int) -> int:
    if raw is None or raw.strip() == "":
        return default
    try:
        return max(lo, min(hi, int(raw.strip())))
    except ValueError:
        return default


def _clip(text: str, max_chars: int) -> str:
    cleaned = " ".join(text.split())
    if len(cleaned) <= max_chars:
        return cleaned
    return cleaned[: max(0, max_chars - 1)] + "…"


def _sha256_hex(*parts: str) -> str:
    h = hashlib.sha256()
    for part in parts:
        h.update(part.encode("utf-8", errors="replace"))
        h.update(b"\x1f")
    return h.hexdigest()


def _clean_html_text(raw: str) -> str:
    if not raw:
        return ""
    # Unescape twice in case upstream double-escaped HTML entities inside JSON.
    unescaped = html.unescape(html.unescape(raw))
    return HTML_TAG_RE.sub("", unescaped).strip()


def resolve_local_tz(tz_name: str | None = None) -> tzinfo:
    """Resolves timezone for naive Feishu timestamps.

    Precedence: explicit `tz_name` -> `FEISHU_MINUTES_TZ` -> `FEISHU_IM_TZ` -> `Asia/Shanghai`
    -> host local timezone -> UTC.
    """
    candidates: list[str] = []
    if tz_name and tz_name.strip():
        candidates.append(tz_name.strip())
    else:
        for env_key in ("FEISHU_MINUTES_TZ", "FEISHU_IM_TZ"):
            val = os.environ.get(env_key, "").strip()
            if val:
                candidates.append(val)
        candidates.append("Asia/Shanghai")

    for name in candidates:
        try:
            return ZoneInfo(name)
        except (ZoneInfoNotFoundError, ValueError, KeyError) as exc:
            if name != "Asia/Shanghai":
                _warn(f"invalid timezone {name!r}, falling back: {exc}")
    return datetime.now().astimezone().tzinfo or timezone.utc


def _parse_datetime_string(raw: str) -> datetime | None:
    s = raw.strip()
    if not s:
        return None
    # Normalize dot-separated dates before trying ISO parsing only when offset is present.
    iso = s[:-1] + "+00:00" if s.endswith(("Z", "z")) else s
    try:
        return datetime.fromisoformat(iso)
    except ValueError:
        pass
    # Handle trailing timezone abbreviation such as "2026-12-21 11:00:06 CST".
    parts = s.rsplit(" ", 1)
    if len(parts) == 2 and parts[1].upper() in TZ_ABBREV_OFFSETS:
        tz = TZ_ABBREV_OFFSETS[parts[1].upper()]
        base = _parse_datetime_string(parts[0])
        if base is not None and base.tzinfo is None:
            return base.replace(tzinfo=tz)
    for fmt in NAIVE_DT_FORMATS:
        try:
            return datetime.strptime(s, fmt)
        except ValueError:
            continue
    return None


def parse_timestamp_ms(raw: Any, *, default_tz: tzinfo | None = None) -> int | None:
    if raw is None:
        return None
    if isinstance(raw, (int, float)):
        val = int(raw)
        if val <= 0:
            return None
        return val if val >= 10**12 else val * 1000
    s = str(raw).strip()
    if not s:
        return None
    if s.isdigit():
        val = int(s)
        if val <= 0:
            return None
        return val if val >= 10**12 else val * 1000
    dt = _parse_datetime_string(s)
    if dt is None:
        return None
    if dt.tzinfo is None:
        dt = dt.replace(tzinfo=default_tz or resolve_local_tz())
    return int(dt.astimezone(timezone.utc).timestamp() * 1000)


def ms_to_iso(ts_ms: int) -> str:
    return (
        datetime.fromtimestamp(ts_ms / 1000.0, tz=timezone.utc)
        .isoformat(timespec="seconds")
        .replace("+00:00", "Z")
    )


def _format_ms_mmss(raw: Any) -> str:
    try:
        total_sec = max(0, int(str(raw).strip()) // 1000)
    except (ValueError, TypeError):
        return ""
    mins, secs = divmod(total_sec, 60)
    hours, mins = divmod(mins, 60)
    if hours > 0:
        return f"{hours:02d}:{mins:02d}:{secs:02d}"
    return f"{mins:02d}:{secs:02d}"


def load_config(script_path: Path, env: dict[str, str]) -> dict[str, Any]:
    cfg: dict[str, Any] = {}
    cfg_path_raw = env.get("FEISHU_MINUTES_DOCS_CONFIG", "").strip()
    candidate = (
        Path(cfg_path_raw)
        if cfg_path_raw
        else script_path.with_name("feishu-minutes-docs.json")
    )
    if candidate.is_file():
        try:
            loaded = json.loads(candidate.read_text(encoding="utf-8"))
            if isinstance(loaded, dict):
                cfg.update(loaded)
        except (OSError, json.JSONDecodeError) as exc:
            _warn(f"failed to load config {candidate}: {exc}")

    ut_home_raw = env.get("UT_HOME", "").strip()
    default_ut_home = Path.home() / ".local" / "share" / "ut-rs" / "home"
    ut_home = Path(ut_home_raw) if ut_home_raw else default_ut_home

    default_state_dir = (
        Path(ut_home_raw) / "state"
        if ut_home_raw
        else Path.home() / ".local" / "state" / "ut-rs"
    )
    state_dir = Path(
        env.get("FEISHU_MINUTES_DOCS_STATE_DIR", "").strip()
        or cfg.get("state_dir")
        or default_state_dir
    )
    state_file = Path(
        env.get("FEISHU_MINUTES_DOCS_STATE_FILE", "").strip()
        or cfg.get("state_file")
        or (state_dir / "feishu-minutes-docs-cursor.json")
    )

    kb_db_raw = (
        env.get("FEISHU_DOCS_KB_DB", "").strip()
        or env.get("UT_KB_DB", "").strip()
        or str(cfg.get("kb_db") or "").strip()
    )
    kb_db = Path(kb_db_raw) if kb_db_raw else (ut_home / "ut-kb.sqlite")

    tz_name = (
        env.get("FEISHU_MINUTES_TZ", "").strip()
        or env.get("FEISHU_IM_TZ", "").strip()
        or str(cfg.get("tz") or "").strip()
    )

    return {
        "lark_cli_bin": env.get("LARK_CLI_BIN", "").strip()
        or str(cfg.get("lark_cli_bin") or "lark-cli"),
        "lark_cli_home": env.get("LARK_CLI_HOME", "").strip()
        or str(cfg.get("lark_cli_home") or ""),
        "state_file": state_file,
        "kb_db": kb_db,
        "tz_name": tz_name,
        "minutes_enabled": _parse_bool(
            env.get("FEISHU_MINUTES_ENABLED"), bool(cfg.get("minutes_enabled", True))
        ),
        "docs_enabled": _parse_bool(
            env.get("FEISHU_DOCS_ENABLED"), bool(cfg.get("docs_enabled", True))
        ),
        "minutes_lookback_days": _parse_int(
            env.get("FEISHU_MINUTES_LOOKBACK_DAYS"),
            int(cfg.get("minutes_lookback_days", 14)),
            1,
            365,
        ),
        "minutes_page_size": _parse_int(
            env.get("FEISHU_MINUTES_PAGE_SIZE"),
            int(cfg.get("minutes_page_size", 30)),
            1,
            30,
        ),
        "minutes_max_pages": _parse_int(
            env.get("FEISHU_MINUTES_MAX_PAGES"),
            int(cfg.get("minutes_max_pages", 5)),
            1,
            20,
        ),
        "minutes_max_per_run": _parse_int(
            env.get("FEISHU_MINUTES_MAX_PER_RUN"),
            int(cfg.get("minutes_max_per_run", 30)),
            1,
            200,
        ),
        "minutes_max_transcript_chars": _parse_int(
            env.get("FEISHU_MINUTES_MAX_TRANSCRIPT_CHARS"),
            int(cfg.get("minutes_max_transcript_chars", 60000)),
            1000,
            200000,
        ),
        "minutes_timeout_secs": _parse_int(
            env.get("FEISHU_MINUTES_TIMEOUT_SECS"),
            int(cfg.get("minutes_timeout_secs", 30)),
            5,
            180,
        ),
        "minutes_tmp_dir": env.get("FEISHU_MINUTES_TMP_DIR", "").strip()
        or str(cfg.get("minutes_tmp_dir") or ""),
        "docs_lookback_days": _parse_int(
            env.get("FEISHU_DOCS_LOOKBACK_DAYS"),
            int(cfg.get("docs_lookback_days", 14)),
            1,
            365,
        ),
        "docs_max_per_run": _parse_int(
            env.get("FEISHU_DOCS_MAX_PER_RUN"),
            int(cfg.get("docs_max_per_run", 15)),
            1,
            100,
        ),
        "docs_max_body_chars": _parse_int(
            env.get("FEISHU_DOCS_MAX_BODY_CHARS"),
            int(cfg.get("docs_max_body_chars", 60000)),
            1000,
            200000,
        ),
        "docs_timeout_secs": _parse_int(
            env.get("FEISHU_DOCS_TIMEOUT_SECS"),
            int(cfg.get("docs_timeout_secs", 25)),
            5,
            180,
        ),
    }


def _empty_state() -> dict[str, Any]:
    return {
        "version": 1,
        "minutes": {"last_sync_ts_ms": 0, "seen": {}},
        "docs": {"last_rowid": 0, "seen": {}},
    }


def load_state(path: Path) -> dict[str, Any]:
    if not path.is_file():
        return _empty_state()
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(data, dict):
            state = _empty_state()
            if isinstance(data.get("minutes"), dict):
                state["minutes"]["last_sync_ts_ms"] = int(
                    data["minutes"].get("last_sync_ts_ms") or 0
                )
                if isinstance(data["minutes"].get("seen"), dict):
                    state["minutes"]["seen"] = data["minutes"]["seen"]
            if isinstance(data.get("docs"), dict):
                state["docs"]["last_rowid"] = int(data["docs"].get("last_rowid") or 0)
                if isinstance(data["docs"].get("seen"), dict):
                    state["docs"]["seen"] = data["docs"]["seen"]
            return state
    except (OSError, ValueError, json.JSONDecodeError) as exc:
        _warn(f"corrupt state file {path}, starting fresh: {exc}")
    return _empty_state()


def _prune_seen_map(seen: dict[str, Any], max_entries: int) -> dict[str, Any]:
    if len(seen) <= max_entries:
        return seen
    ranked = sorted(
        seen.items(),
        key=lambda kv: str(kv[1].get("fetched_at") or "") if isinstance(kv[1], dict) else "",
        reverse=True,
    )
    return dict(ranked[:max_entries])


def save_state(path: Path, state: dict[str, Any]) -> None:
    state["minutes"]["seen"] = _prune_seen_map(state["minutes"]["seen"], MAX_SEEN_MINUTES)
    state["docs"]["seen"] = _prune_seen_map(state["docs"]["seen"], MAX_SEEN_DOCS)
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f".{path.name}.tmp.{os.getpid()}")
    payload = json.dumps(state, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(payload)
        os.replace(tmp, path)
    except OSError:
        try:
            tmp.unlink(missing_ok=True)
        except OSError:
            pass
        raise


def run_lark_json(
    cfg: dict[str, Any], args: list[str], *, timeout_secs: int
) -> tuple[dict[str, Any] | None, str | None]:
    cmd = [cfg["lark_cli_bin"], *args]
    child_env = {
        k: v
        for k, v in os.environ.items()
        if k in {"PATH", "HOME", "LANG", "LC_ALL", "TMPDIR", "HTTPS_PROXY", "HTTP_PROXY", "NO_PROXY"}
    }
    if cfg["lark_cli_home"]:
        child_env["HOME"] = cfg["lark_cli_home"]
    try:
        proc = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            timeout=timeout_secs,
            env=child_env,
            check=False,
        )
    except FileNotFoundError:
        return None, f"{cfg['lark_cli_bin']} not installed"
    except subprocess.TimeoutExpired:
        return None, f"timed out after {timeout_secs}s running {' '.join(args[:3])}"
    except OSError as exc:
        return None, f"spawn failed: {exc}"

    raw = proc.stdout.strip()
    if proc.returncode != 0:
        err = (proc.stderr or raw or "").strip()
        return None, f"exit {proc.returncode}: {_clip(err, 240)}"

    if not raw:
        return {}, None
    try:
        parsed = json.loads(raw)
    except json.JSONDecodeError as exc:
        return None, f"invalid JSON from lark-cli: {exc}"

    if not isinstance(parsed, dict):
        return {"items": parsed}, None

    if parsed.get("ok") is False:
        err_obj = parsed.get("error")
        if isinstance(err_obj, dict):
            msg = err_obj.get("message") or json.dumps(err_obj, ensure_ascii=False)
        else:
            msg = str(err_obj or "unknown lark-cli error")
        return None, _clip(str(msg), 240)

    return parsed, None


# ---------------------------------------------------------------------------
# Source A: Feishu Minutes (`feishu_minutes`)
# ---------------------------------------------------------------------------


def parse_minute_search_item(item: dict[str, Any]) -> dict[str, Any] | None:
    token = str(item.get("token") or item.get("minute_token") or "").strip()
    if not token:
        return None

    display_raw = str(item.get("display_info") or "")
    display_clean = _clean_html_text(display_raw)
    lines = [ln.strip() for ln in display_clean.splitlines() if ln.strip()]

    meta = item.get("meta_data") if isinstance(item.get("meta_data"), dict) else {}
    app_link = str(meta.get("app_link") or item.get("app_link") or "").strip()
    desc = _clean_html_text(str(meta.get("description") or ""))

    title = str(item.get("title") or "").strip()
    if not title and lines:
        title = lines[0]
    title = _clean_html_text(title) or token

    keywords_str = ""
    meta_line_from_display = ""
    for ln in lines[1:]:
        m_kw = DISPLAY_KEYWORDS_RE.search(ln)
        if m_kw and not keywords_str:
            keywords_str = m_kw.group(1).strip()
        elif ("所有者" in ln or "开始时间" in ln) and not meta_line_from_display:
            meta_line_from_display = ln

    meta_text = desc or meta_line_from_display
    owner = ""
    start_raw = ""
    duration = ""
    if meta_text:
        m_owner = DESC_OWNER_RE.search(meta_text)
        if m_owner:
            owner = m_owner.group(1).strip()
        m_start = DESC_START_RE.search(meta_text)
        if m_start:
            start_raw = m_start.group(1).strip()
        m_dur = DESC_DURATION_RE.search(meta_text)
        if m_dur:
            duration = m_dur.group(1).strip()

    keywords: list[str] = []
    if keywords_str:
        keywords = [
            k.strip()
            for k in re.split(r"[，,、;；]+", keywords_str)
            if k.strip()
        ]

    meta_sig = _sha256_hex(token, title, meta_text, app_link, ",".join(keywords))
    return {
        "token": token,
        "title": title,
        "owner": owner,
        "start_raw": start_raw,
        "duration": duration,
        "keywords": keywords,
        "app_link": app_link,
        "meta_sig": meta_sig,
    }


def _parse_transcript_header(text: str) -> tuple[str, str]:
    """Extracts `(start_raw, duration)` from line 1 of a lark-cli transcript file if present."""
    for ln in text.splitlines()[:3]:
        s = ln.strip()
        if not s:
            continue
        m = TRANSCRIPT_HEADER_RE.match(s)
        if m:
            dt_part = m.group(1).strip()
            tz_part = (m.group(2) or "").strip()
            dur_part = (m.group(3) or "").strip()
            start_str = f"{dt_part} {tz_part}".strip()
            return start_str, dur_part
        break
    return "", ""


def _normalize_summary(raw: Any) -> str:
    if raw is None:
        return ""
    if isinstance(raw, str):
        return _clean_html_text(raw)
    if isinstance(raw, dict):
        for key in ("content", "text", "summary"):
            val = raw.get(key)
            if isinstance(val, str) and val.strip():
                return _clean_html_text(val)
        return json.dumps(raw, ensure_ascii=False)
    if isinstance(raw, list):
        parts = [_normalize_summary(x) for x in raw]
        return "\n".join(p for p in parts if p)
    return str(raw).strip()


def _normalize_todos(raw: Any) -> list[str]:
    if not isinstance(raw, list):
        return []
    out: list[str] = []
    for item in raw:
        if isinstance(item, str):
            s = _clean_html_text(item)
            if s:
                out.append(s)
        elif isinstance(item, dict):
            text = _clean_html_text(
                str(
                    item.get("content")
                    or item.get("title")
                    or item.get("text")
                    or item.get("description")
                    or ""
                )
            )
            if not text:
                continue
            extras: list[str] = []
            assignee = item.get("assignee") or item.get("owner") or item.get("assignee_name")
            if isinstance(assignee, dict):
                assignee = assignee.get("name") or assignee.get("id")
            if assignee:
                extras.append(f"负责人: {assignee}")
            due = item.get("due_time") or item.get("deadline")
            if due:
                extras.append(f"截止: {due}")
            status = item.get("status")
            if status:
                extras.append(f"状态: {status}")
            if extras:
                out.append(f"{text}（{'；'.join(extras)}）")
            else:
                out.append(text)
    return out


def _normalize_chapters(raw: Any) -> list[dict[str, str]]:
    if not isinstance(raw, list):
        return []
    out: list[dict[str, str]] = []
    for ch in raw:
        if not isinstance(ch, dict):
            continue
        title = _clean_html_text(str(ch.get("title") or ""))
        content = _clean_html_text(
            str(ch.get("summary_content") or ch.get("content") or ch.get("summary") or "")
        )
        start_s = _format_ms_mmss(ch.get("start_ms"))
        stop_s = _format_ms_mmss(ch.get("stop_ms"))
        time_range = f"{start_s} - {stop_s}" if start_s and stop_s else (start_s or stop_s)
        if title or content:
            out.append({"title": title, "content": content, "range": time_range})
    return out


def _make_minutes_tmpdir(cfg: dict[str, Any]) -> str:
    configured = cfg.get("minutes_tmp_dir", "").strip()
    if configured:
        Path(configured).mkdir(parents=True, exist_ok=True)
        return tempfile.mkdtemp(dir=configured, prefix="ut-minutes-")
    # `lark-cli minutes +detail --output-dir` only permits CWD, `/tmp`, or `~/files`
    # (macOS `/var/folders/...` is rejected by lark-cli's allowlist).
    if Path("/tmp").is_dir():
        return tempfile.mkdtemp(dir="/tmp", prefix="ut-minutes-")
    return tempfile.mkdtemp(prefix="ut-minutes-")


def _read_transcript_file(path_raw: str | None) -> str:
    if not path_raw:
        return ""
    p = Path(path_raw)
    if not p.is_file():
        return ""
    try:
        return p.read_text(encoding="utf-8", errors="replace").strip()
    except OSError as exc:
        _warn(f"failed to read transcript file {p}: {exc}")
        return ""


def _build_minute_markdown(
    *,
    title: str,
    owner: str,
    start_display: str,
    ts_iso: str,
    duration: str,
    keywords: list[str],
    app_link: str,
    summary_text: str,
    todos: list[str],
    chapters: list[dict[str, str]],
    transcript: str,
    max_transcript_chars: int,
) -> tuple[str, bool]:
    transcript_truncated = False
    transcript_body = transcript
    orig_len = len(transcript)
    if orig_len > max_transcript_chars:
        transcript_truncated = True
        cut = transcript[:max_transcript_chars]
        nl = cut.rfind("\n")
        if nl > int(max_transcript_chars * 0.8):
            cut = cut[:nl]
        transcript_body = (
            f"{cut.rstrip()}\n\n"
            f"> [注：完整逐字稿共 {orig_len} 字，已按上限保留前 {len(cut)} 字，其余已截断]"
        )

    lines: list[str] = [f"# 飞书妙记 · {title}", ""]
    if owner:
        lines.append(f"- 所有者：{owner}")
    if start_display:
        lines.append(f"- 开始时间：{start_display} ({ts_iso})")
    else:
        lines.append(f"- 开始时间：{ts_iso}")
    if duration:
        lines.append(f"- 时长：{duration}")
    if keywords:
        lines.append(f"- 关键词：{'、'.join(keywords)}")
    if app_link:
        lines.append(f"- 链接：{app_link}")
    if orig_len == 0:
        lines.append("- 逐字稿状态：无逐字稿")
    elif transcript_truncated:
        lines.append(f"- 逐字稿状态：已截断（保留 {len(cut)} / {orig_len} 字）")
    else:
        lines.append(f"- 逐字稿状态：完整保留（{orig_len} 字）")

    if summary_text:
        lines.extend(["", "## 会议摘要", "", summary_text])

    if todos:
        lines.extend(["", "## 待办事项", ""])
        for td in todos:
            lines.append(f"- {td}")

    if chapters:
        lines.extend(["", "## 章节要点", ""])
        for idx, ch in enumerate(chapters, start=1):
            heading = ch["title"] or f"章节 {idx}"
            if ch["range"]:
                lines.append(f"### {idx}. {heading} ({ch['range']})")
            else:
                lines.append(f"### {idx}. {heading}")
            if ch["content"]:
                lines.append("")
                lines.append(ch["content"])
            lines.append("")

    if transcript_body:
        lines.extend(["", "## 完整逐字稿", "", transcript_body])

    return "\n".join(lines).strip() + "\n", transcript_truncated


def collect_minutes(
    cfg: dict[str, Any],
    state: dict[str, Any],
    *,
    now_ms: int,
    local_tz: tzinfo,
) -> tuple[list[dict[str, Any]], bool]:
    minutes_state = state["minutes"]
    last_sync_ts_ms = int(minutes_state.get("last_sync_ts_ms") or 0)
    seen: dict[str, Any] = minutes_state.setdefault("seen", {})

    if last_sync_ts_ms > now_ms + FUTURE_TOLERANCE_MS:
        _warn(
            f"minutes cursor last_sync_ts_ms ({ms_to_iso(last_sync_ts_ms)}) is in the future; "
            "resetting to lookback window"
        )
        last_sync_ts_ms = 0

    now_dt = datetime.fromtimestamp(now_ms / 1000.0, tz=timezone.utc)
    if last_sync_ts_ms > 0:
        start_dt = datetime.fromtimestamp(last_sync_ts_ms / 1000.0, tz=timezone.utc) - timedelta(
            hours=MINUTES_OVERLAP_HOURS
        )
    else:
        start_dt = now_dt - timedelta(days=cfg["minutes_lookback_days"])
    start_iso = start_dt.isoformat(timespec="seconds").replace("+00:00", "Z")

    listed: list[dict[str, Any]] = []
    seen_tokens_in_run: set[str] = set()
    page_token = ""
    for _ in range(cfg["minutes_max_pages"]):
        args = [
            "minutes",
            "+search",
            "--start",
            start_iso,
            "--page-size",
            str(cfg["minutes_page_size"]),
            "--as",
            "user",
            "--format",
            "json",
        ]
        if page_token:
            args.extend(["--page-token", page_token])

        payload, err = run_lark_json(cfg, args, timeout_secs=cfg["minutes_timeout_secs"])
        if err:
            _warn(f"minutes +search failed: {err}")
            break
        data = payload.get("data") if isinstance((payload or {}).get("data"), dict) else (payload or {})
        items = data.get("items") if isinstance(data.get("items"), list) else []
        for raw_item in items:
            if not isinstance(raw_item, dict):
                continue
            parsed = parse_minute_search_item(raw_item)
            if parsed is None or parsed["token"] in seen_tokens_in_run:
                continue
            seen_tokens_in_run.add(parsed["token"])
            listed.append(parsed)

        has_more = bool(data.get("has_more"))
        next_token = str(data.get("page_token") or "").strip()
        if not has_more or not next_token:
            break
        page_token = next_token

    if not listed:
        return [], False

    emitted: list[dict[str, Any]] = []
    state_dirty = False
    fetched_count = 0
    max_ts_ms = last_sync_ts_ms

    for item in listed:
        token = item["token"]
        prev = seen.get(token) if isinstance(seen.get(token), dict) else None
        if prev is not None and prev.get("meta_sig") == item["meta_sig"]:
            # Skip already-captured minutes unless previous capture had no summary/transcript yet
            # and the meeting is still recent (< 24h old).
            prev_ts = int(prev.get("ts_ms") or 0)
            missing_artifacts = not prev.get("has_summary") and not prev.get("has_transcript")
            recently_created = prev_ts > 0 and (now_ms - prev_ts) < 24 * 3600 * 1000
            if not (missing_artifacts and recently_created):
                continue

        if fetched_count >= cfg["minutes_max_per_run"]:
            break
        fetched_count += 1

        tmp_dir = _make_minutes_tmpdir(cfg)
        try:
            detail_args = [
                "minutes",
                "+detail",
                "--minute-tokens",
                token,
                "--summary",
                "--todo",
                "--chapter",
                "--keyword",
                "--transcript",
                "--output-dir",
                tmp_dir,
                "--overwrite",
                "--as",
                "user",
                "--format",
                "json",
            ]
            detail_payload, err = run_lark_json(
                cfg, detail_args, timeout_secs=cfg["minutes_timeout_secs"]
            )
            if err:
                _warn(f"minutes +detail skipped for {token}: {err}")
                continue

            d_data = (
                detail_payload.get("data")
                if isinstance((detail_payload or {}).get("data"), dict)
                else (detail_payload or {})
            )
            minutes_list = d_data.get("minutes") if isinstance(d_data.get("minutes"), list) else []
            detail = (
                minutes_list[0]
                if minutes_list and isinstance(minutes_list[0], dict)
                else (d_data if isinstance(d_data, dict) else {})
            )
            artifacts = (
                detail.get("artifacts") if isinstance(detail.get("artifacts"), dict) else {}
            )

            title = _clean_html_text(str(detail.get("title") or "")) or item["title"]
            summary_text = _normalize_summary(artifacts.get("summary"))
            todos = _normalize_todos(artifacts.get("todos"))
            chapters = _normalize_chapters(artifacts.get("chapters"))
            kw_raw = artifacts.get("keywords")
            keywords = (
                [_clean_html_text(str(k)) for k in kw_raw if str(k).strip()]
                if isinstance(kw_raw, list) and kw_raw
                else item["keywords"]
            )
            transcript = _read_transcript_file(artifacts.get("transcript_file"))
        finally:
            shutil.rmtree(tmp_dir, ignore_errors=True)

        start_raw = item["start_raw"]
        duration = item["duration"]
        if (not start_raw or not duration) and transcript:
            t_start, t_dur = _parse_transcript_header(transcript)
            if not start_raw and t_start:
                start_raw = t_start
            if not duration and t_dur:
                duration = t_dur

        ts_ms = parse_timestamp_ms(start_raw, default_tz=local_tz) if start_raw else None
        if ts_ms is None:
            ts_ms = now_ms
        elif ts_ms > now_ms + FUTURE_TOLERANCE_MS:
            _warn(
                f"minute {token} parsed timestamp {ms_to_iso(ts_ms)} is in the future "
                f"(raw={start_raw!r}); clamping to now"
            )
            ts_ms = now_ms
        ts_iso = ms_to_iso(ts_ms)

        md_body, _truncated = _build_minute_markdown(
            title=title,
            owner=item["owner"],
            start_display=start_raw,
            ts_iso=ts_iso,
            duration=duration,
            keywords=keywords,
            app_link=item["app_link"],
            summary_text=summary_text,
            todos=todos,
            chapters=chapters,
            transcript=transcript,
            max_transcript_chars=cfg["minutes_max_transcript_chars"],
        )
        content_sha = _sha256_hex(md_body)
        if ts_ms > max_ts_ms:
            max_ts_ms = ts_ms

        seen[token] = {
            "meta_sig": item["meta_sig"],
            "content_sha": content_sha,
            "ts_ms": ts_ms,
            "has_summary": bool(summary_text),
            "has_transcript": bool(transcript),
            "fetched_at": ms_to_iso(now_ms),
        }
        state_dirty = True

        if prev is not None and prev.get("content_sha") == content_sha:
            continue

        summary_src = summary_text or (
            chapters[0]["content"] if chapters and chapters[0]["content"] else ""
        )
        if not summary_src and keywords:
            summary_src = f"关键词: {'、'.join(keywords[:10])}"
        record_summary = _clip(summary_src or title, MAX_SUMMARY_CHARS)
        external_id = f"feishu_minutes:{token}"

        rec: dict[str, Any] = {
            "id": external_id,
            "external_id": external_id,
            "kind": "feishu_minutes",
            "title": _clip(f"飞书妙记 · {title}", MAX_TITLE_CHARS),
            "summary": record_summary,
            "body": md_body,
            "ts": ts_iso,
            "sensitivity": "standard",
            "emit_project_event": False,
            "cursor": str(max_ts_ms),
        }
        if item["app_link"]:
            rec["url"] = item["app_link"]
        if item["owner"]:
            rec["sender_name"] = item["owner"]
        emitted.append(rec)

    if max_ts_ms > last_sync_ts_ms:
        minutes_state["last_sync_ts_ms"] = max_ts_ms
        state_dirty = True

    return emitted, state_dirty


# ---------------------------------------------------------------------------
# Source B: Shared Feishu Docs / Wiki (`feishu_doc`)
# ---------------------------------------------------------------------------


def _is_private_source_row(mount_id: str, sensitivity: str, domain: str) -> bool:
    m = (mount_id or "").strip().lower()
    s = (sensitivity or "").strip().lower()
    d = (domain or "").strip().lower()
    return (
        m == "source:feishu_dm"
        or s == "private_self"
        or d.startswith("personal:")
        or d == "personal"
        or d == "study:personal"
    )


def _derive_project_hint(
    entity_id: str | None, domain: str | None, mount_id: str | None, title: str | None
) -> str | None:
    ent = (entity_id or "").strip()
    if ent.startswith("ent:proj:") and len(ent) > len("ent:proj:"):
        return ent[len("ent:proj:") :].strip() or None
    dom = (domain or "").strip()
    if dom.startswith("work:project:") and len(dom) > len("work:project:"):
        return dom[len("work:project:") :].strip() or None
    if (mount_id or "").strip().lower() == "source:feishu_chat" and title:
        m = BRACKET_CHANNEL_RE.match(title)
        if m:
            chan = m.group(1).strip()
            if chan and chan != "私聊":
                return chan
    return None


def _source_mount_label(mount_id: str) -> str:
    return {
        "source:feishu_chat": "飞书群聊",
        "source:feishu_mail": "飞书邮件",
        "source:feishu_dm": "飞书私聊",
    }.get(mount_id, mount_id)


def scan_referenced_docs_from_kb(
    kb_db: Path,
    *,
    cutoff_mtime_sec: int,
    last_rowid: int,
) -> tuple[list[dict[str, Any]], int]:
    """Read-only scan of `$UT_HOME/ut-kb.sqlite` for Feishu docx/wiki URLs shared in IM/mail."""
    if not kb_db.is_file():
        _warn(f"ut-kb.sqlite not found at {kb_db}; skipping shared feishu_doc discovery")
        return [], last_rowid

    uri = f"file:{kb_db.resolve()}?mode=ro"
    con: sqlite3.Connection | None = None
    try:
        con = sqlite3.connect(uri, uri=True, timeout=5.0)
        con.execute("PRAGMA query_only = ON")
        rows = con.execute(
            """
            SELECT a.rowid, a.id, a.mount_id, a.domain, a.entity_id, a.sensitivity, a.mtime, a.title, c.raw_text
            FROM artifacts a
            JOIN chunks c ON c.artifact_id = a.id
            WHERE a.mount_id IN ('source:feishu_chat', 'source:feishu_mail', 'source:feishu_dm')
              AND (a.mtime >= ? OR a.rowid > ?)
              AND c.raw_text LIKE '%feishu.cn/%'
            ORDER BY a.mtime DESC, a.rowid DESC
            """,
            (cutoff_mtime_sec, last_rowid),
        ).fetchall()
    except sqlite3.Error as exc:
        _warn(f"read-only SQLite scan failed on {kb_db}: {exc}")
        return [], last_rowid
    finally:
        if con is not None:
            con.close()

    by_doc: dict[tuple[str, str], dict[str, Any]] = {}
    max_rowid = last_rowid

    for rowid, art_id, mount_id, domain, entity_id, sensitivity, mtime, title, raw_text in rows:
        if isinstance(rowid, int) and rowid > max_rowid:
            max_rowid = rowid
        if not raw_text:
            continue
        is_priv = _is_private_source_row(mount_id, sensitivity, domain)
        ref_mtime = int(mtime or 0)
        for match in FEISHU_DOC_URL_RE.finditer(raw_text):
            doc_type = match.group(2).lower()
            token = match.group(3)
            url = match.group(0)
            key = (doc_type, token)
            entry = by_doc.get(key)
            if entry is None:
                entry = {
                    "doc_type": doc_type,
                    "token": token,
                    "url": url,
                    "latest_mtime": ref_mtime,
                    "max_rowid": int(rowid or 0),
                    "work_refs": [],
                    "private_ref_count": 0,
                }
                by_doc[key] = entry
            if ref_mtime > entry["latest_mtime"]:
                entry["latest_mtime"] = ref_mtime
            if isinstance(rowid, int) and rowid > entry["max_rowid"]:
                entry["max_rowid"] = rowid
            if is_priv:
                entry["private_ref_count"] += 1
            else:
                hint = _derive_project_hint(entity_id, domain, mount_id, title)
                entry["work_refs"].append(
                    {
                        "artifact_id": str(art_id or ""),
                        "mount_id": str(mount_id or ""),
                        "domain": str(domain or ""),
                        "entity_id": str(entity_id or "").strip() or None,
                        "title": str(title or "").strip(),
                        "mtime": ref_mtime,
                        "project_hint": hint,
                    }
                )

    candidates: list[dict[str, Any]] = []
    for entry in by_doc.values():
        work_refs = entry["work_refs"]
        is_private_only = len(work_refs) == 0
        project_hint: str | None = None
        source_contexts: list[str] = []

        if not is_private_only:
            # Prefer references that carry an explicit entity_id, then work:project:*, then recency.
            work_refs.sort(
                key=lambda r: (
                    1 if r["entity_id"] else 0,
                    1 if r["project_hint"] else 0,
                    r["mtime"],
                ),
                reverse=True,
            )
            for ref in work_refs:
                if not project_hint and ref["project_hint"]:
                    project_hint = ref["project_hint"]
                label = _source_mount_label(ref["mount_id"])
                ctx_str = f"{label}《{_clip(ref['title'], 80)}》" if ref["title"] else label
                if ctx_str not in source_contexts and len(source_contexts) < 3:
                    source_contexts.append(ctx_str)

        candidates.append(
            {
                "doc_type": entry["doc_type"],
                "token": entry["token"],
                "url": entry["url"],
                "latest_mtime": entry["latest_mtime"],
                "max_rowid": entry["max_rowid"],
                "is_private_only": is_private_only,
                "project_hint": project_hint if not is_private_only else None,
                "source_contexts": source_contexts if not is_private_only else [],
            }
        )

    candidates.sort(key=lambda c: (c["latest_mtime"], c["max_rowid"]), reverse=True)
    return candidates, max_rowid


def _extract_doc_title_and_clean_body(
    doc_obj: dict[str, Any], raw_content: str, fallback_token: str
) -> tuple[str, str]:
    explicit_title = _clean_html_text(str(doc_obj.get("title") or ""))
    content = raw_content.strip()

    m_tag = TITLE_TAG_RE.search(content)
    tag_title = _clean_html_text(m_tag.group(1)) if m_tag else ""
    if m_tag:
        content = (content[: m_tag.start()] + content[m_tag.end() :]).strip()

    m_h1 = MD_H1_RE.search(content)
    h1_title = _clean_html_text(m_h1.group(1)) if m_h1 else ""

    title = explicit_title or tag_title or h1_title or f"飞书云文档 {fallback_token}"
    return title, content


def collect_shared_docs(
    cfg: dict[str, Any],
    state: dict[str, Any],
    *,
    now_ms: int,
) -> tuple[list[dict[str, Any]], bool]:
    docs_state = state["docs"]
    last_rowid = int(docs_state.get("last_rowid") or 0)
    seen: dict[str, Any] = docs_state.setdefault("seen", {})

    cutoff_sec = int(
        (
            datetime.fromtimestamp(now_ms / 1000.0, tz=timezone.utc)
            - timedelta(days=cfg["docs_lookback_days"])
        ).timestamp()
    )
    candidates, max_rowid = scan_referenced_docs_from_kb(
        cfg["kb_db"], cutoff_mtime_sec=cutoff_sec, last_rowid=last_rowid
    )
    if not candidates:
        return [], False

    emitted: list[dict[str, Any]] = []
    state_dirty = False
    fetched_count = 0
    all_pending_processed = True

    for cand in candidates:
        doc_type = cand["doc_type"]
        token = cand["token"]
        doc_key = f"{doc_type}:{token}"
        is_private_only: bool = cand["is_private_only"]
        sensitivity = "private_self" if is_private_only else "standard"
        project_hint = None if is_private_only else cand["project_hint"]

        prev = seen.get(doc_key) if isinstance(seen.get(doc_key), dict) else None
        if (
            prev is not None
            and prev.get("sensitivity") == sensitivity
            and prev.get("project_hint") == project_hint
        ):
            continue

        if fetched_count >= cfg["docs_max_per_run"]:
            all_pending_processed = False
            break
        fetched_count += 1

        args = [
            "docs",
            "+fetch",
            "--doc",
            cand["url"],
            "--doc-format",
            "markdown",
            "--as",
            "user",
            "--format",
            "json",
        ]
        payload, err = run_lark_json(cfg, args, timeout_secs=cfg["docs_timeout_secs"])
        if err:
            _warn(f"docs +fetch skipped for {doc_key}: {err}")
            continue

        data = payload.get("data") if isinstance((payload or {}).get("data"), dict) else (payload or {})
        doc_obj = data.get("document") if isinstance(data.get("document"), dict) else data
        raw_content = str(doc_obj.get("content") or "").strip()
        if not raw_content:
            _warn(f"docs +fetch returned empty content for {doc_key}; skipping")
            continue

        revision_id = doc_obj.get("revision_id")
        doc_title, cleaned_content = _extract_doc_title_and_clean_body(
            doc_obj, raw_content, token
        )

        orig_len = len(cleaned_content)
        max_body = cfg["docs_max_body_chars"]
        if orig_len > max_body:
            cut = cleaned_content[:max_body]
            nl = cut.rfind("\n")
            if nl > int(max_body * 0.8):
                cut = cut[:nl]
            cleaned_content = (
                f"{cut.rstrip()}\n\n"
                f"> [注：文档正文共 {orig_len} 字，已按上限保留前 {len(cut)} 字，其余已截断]"
            )

        ref_ts_ms = cand["latest_mtime"] * 1000 if cand["latest_mtime"] > 0 else now_ms
        if ref_ts_ms > now_ms + FUTURE_TOLERANCE_MS:
            ref_ts_ms = now_ms
        ts_iso = ms_to_iso(ref_ts_ms)

        header_lines: list[str] = [
            f"# 飞书云文档 · {doc_title}",
            "",
            f"- 链接：{cand['url']}",
            f"- 类型：{doc_type}",
        ]
        if revision_id is not None:
            header_lines.append(f"- 版本：rev {revision_id}")
        if is_private_only:
            header_lines.append("- 可见边界：private_self（仅私聊引用）")
        else:
            if cand["source_contexts"]:
                header_lines.append(f"- 来源引用：{'；'.join(cand['source_contexts'])}")
            if project_hint:
                header_lines.append(f"- 归属项目提示：{project_hint}")

        md_body = "\n".join(header_lines) + "\n\n" + cleaned_content.strip() + "\n"
        content_sha = _sha256_hex(sensitivity, str(project_hint or ""), md_body)

        seen[doc_key] = {
            "revision_id": revision_id,
            "content_sha": content_sha,
            "sensitivity": sensitivity,
            "project_hint": project_hint,
            "fetched_at": ms_to_iso(now_ms),
        }
        state_dirty = True

        if prev is not None and prev.get("content_sha") == content_sha:
            continue

        summary_prefix = (
            f"[项目:{project_hint}] " if (not is_private_only and project_hint) else ""
        )
        record_summary = _clip(f"{summary_prefix}{cleaned_content}", MAX_SUMMARY_CHARS)
        external_id = f"feishu_doc:{doc_type}:{token}"

        rec: dict[str, Any] = {
            "id": external_id,
            "external_id": external_id,
            "kind": "feishu_doc",
            "title": _clip(f"飞书云文档 · {doc_title}", MAX_TITLE_CHARS),
            "summary": record_summary,
            "body": md_body,
            "url": cand["url"],
            "ts": ts_iso,
            "sensitivity": sensitivity,
            "emit_project_event": False,
            "cursor": str(max_rowid),
        }
        if is_private_only:
            # Triple fail-closed privacy markers for DM-only / private_self-only docs.
            rec["domain"] = "personal"
            rec["is_private"] = True
        elif project_hint:
            rec["project_hint"] = project_hint

        emitted.append(rec)

    if all_pending_processed and max_rowid > last_rowid:
        docs_state["last_rowid"] = max_rowid
        state_dirty = True

    return emitted, state_dirty


def collect(
    cfg: dict[str, Any],
    *,
    now_ms: int | None = None,
    dry_run: bool = False,
) -> list[dict[str, Any]]:
    now = now_ms if now_ms is not None else int(datetime.now(timezone.utc).timestamp() * 1000)
    local_tz = resolve_local_tz(cfg.get("tz_name") or None)
    state = load_state(cfg["state_file"])

    emitted: list[dict[str, Any]] = []
    dirty = False

    if cfg["minutes_enabled"]:
        min_recs, min_dirty = collect_minutes(cfg, state, now_ms=now, local_tz=local_tz)
        emitted.extend(min_recs)
        dirty = dirty or min_dirty

    if cfg["docs_enabled"]:
        doc_recs, doc_dirty = collect_shared_docs(cfg, state, now_ms=now)
        emitted.extend(doc_recs)
        dirty = dirty or doc_dirty

    if dry_run:
        n_min = sum(1 for r in emitted if r.get("kind") == "feishu_minutes")
        n_doc = sum(1 for r in emitted if r.get("kind") == "feishu_doc")
        n_priv = sum(1 for r in emitted if r.get("sensitivity") == "private_self")
        _info(
            f"dry-run complete (cursor not written): total={len(emitted)} "
            f"minutes={n_min} docs={n_doc} private_self={n_priv}"
        )
    elif dirty:
        state["updated_at"] = ms_to_iso(now)
        try:
            save_state(cfg["state_file"], state)
        except OSError as exc:
            _warn(f"failed to save cursor state {cfg['state_file']}: {exc}")

    return emitted


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Read-only 0-token Feishu Minutes & Shared Docs/Wiki NDJSON plugin for UnTread."
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Do not persist updated cursor state; print NDJSON records to stdout and summary to stderr.",
    )
    args = parser.parse_args(argv)

    cfg = load_config(Path(__file__).resolve(), dict(os.environ))
    records = collect(cfg, dry_run=args.dry_run)
    for rec in records:
        sys.stdout.write(json.dumps(rec, ensure_ascii=False) + "\n")
    sys.stdout.flush()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
