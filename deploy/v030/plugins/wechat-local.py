#!/usr/bin/env python3
"""Read-only 0-token macOS local WeChat collector (`wx` CLI) for `ut sources sync --only plugins`.

Design guarantees:
- Pure Python 3 standard library (zero third-party deps, zero LLM calls / 0-token).
- Strictly read-only: only invokes `wx sessions --json`, `wx history --json`,
  `wx articles list --json`, and `wx articles fetch --json`. Never mutates WeChat state.
- Whitelist-only 3-tier group bucketing & fail-closed privacy isolation:
  - Reads tiered rules from `$UT_HOME/config/wechat-sources.yaml` (or `WECHAT_SOURCES_CONFIG`).
    Missing config emits a warning on stderr and collects nothing.
  - Priority order (strictly most-restrictive first):
    `exclude_groups` > `life_groups` / `personal_groups` > `intel_groups` > `work_groups`.
    Unmatched groups are dropped.
  - `work_groups`: `kind = "wechat_group"`, `domain = "work"`, `sensitivity = "standard"`,
    eligible for `ProjectIndex` routing.
  - `intel_groups` (high-volume industry/AI/interest discussions): `kind = "wechat_intel"`
    (`mount = source:wechat_intel`), defaults to `domain = "personal:wechat_intel"` +
    `sensitivity = "private_self"` + `is_private = True` (configurable per rule to
    `work:intel:wechat`), keeping daily distillation cleanly isolated from work P0 projects.
  - `life_groups` / `personal_groups` and every 1:1 DM (`wechat_dm`): hardcoded to
    `domain = "personal:wechat"`, `sensitivity = "private_self"`, `is_private = True`,
    and NO `project_hint`, matching Rust-side double fail-closed isolation.
- Anti-fragmentation day aggregation & link/attachment preservation:
  - Aggregates messages per `(chat, local YYYY-MM-DD)` into a single structured Markdown record
    with deterministic id `wechat_group:<chat_hash>:<YYYY-MM-DD>`,
    `wechat_intel:<chat_hash>:<YYYY-MM-DD>`, or `wechat_dm:<chat_hash>:<YYYY-MM-DD>`.
  - Preserves shared URLs, article titles (`[链接]`), filenames (`[文件]`), and video channel
    titles (`[视频号]`) both inline and in a dedicated `## 当日分享与附件` section so
    downstream distillation never loses links or attachments even on busy days.
  - Re-fetches the full affected local day when new messages arrive so `ut-hub` upsert never
    overwrites morning messages with afternoon-only deltas.
- Official account articles:
  - Fetches recent `mp.weixin.qq.com` articles via `wx articles list` + `wx articles fetch`
    (filtering out payment/service URLs like `tenpay.wechatpay.cn`). Single-article fetch
    failures warn on stderr and skip without aborting the batch.
- Timezone accuracy & zero future timestamps:
  - Uses UTC epoch integer timestamps when present; naive local strings anchor to `WECHAT_LOCAL_TZ`
    (default `Asia/Shanghai`). All emitted timestamps are UTC `Z` and clamped `<= now` (zero future_records).
- Concurrency guard & cursor persistence:
  - Non-blocking `fcntl.flock` lock prevents overlapping runs.
  - Cursor saved atomically (0600) to `$UT_HOME/state/wechat-local-cursor.json`.
  - `--dry-run` never creates/modifies lock or cursor files and never prints raw private message content to stderr.
"""

from __future__ import annotations

import argparse
from collections import defaultdict
from datetime import datetime, timedelta, timezone, tzinfo
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from typing import Any
from urllib.parse import parse_qs, urlparse
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

PLUGIN_NAME = "wechat-local"
MAX_TITLE_CHARS = 160
MAX_SUMMARY_CHARS = 240
MAX_ARTICLE_BODY_CHARS = 28_000
MAX_DAY_BODY_CHARS = 28_000
MAX_SEEN_IDS_PER_CHAT = 200
MAX_SEEN_ARTICLES = 2000
MAX_DM_SESSIONS_DEFAULT = 20
HISTORY_PAGE_SIZE = 100
FUTURE_TOLERANCE_MS = 60_000

NAIVE_DT_FORMATS: tuple[str, ...] = (
    "%Y-%m-%d %H:%M:%S.%f",
    "%Y-%m-%d %H:%M:%S",
    "%Y-%m-%d %H:%M",
    "%Y/%m/%d %H:%M:%S",
    "%Y/%m/%d %H:%M",
    "%Y-%m-%dT%H:%M:%S",
    "%Y-%m-%dT%H:%M",
)

SYSTEM_USERNAMES: frozenset[str] = frozenset(
    {
        "weixin",
        "filehelper",
        "fmessage",
        "medianote",
        "floatbottle",
        "newsapp",
        "mphelper",
        "brandsessionholder",
        "notification_messages",
        "chatroom_session_box",
        "notifymessage",
        "qmessage",
        "qqmail",
        "tmessage",
    }
)

SAFE_ID_CHARS_RE = re.compile(r"[^A-Za-z0-9._-]+")
URL_RE = re.compile(r"https?://[^\s<>\"'\]）】》]+")
XML_BLOB_RE = re.compile(r"(?:wxid_[A-Za-z0-9_-]+\s*:\s*)?<\?xml\b.*", flags=re.IGNORECASE | re.DOTALL)
XML_TITLE_RE = re.compile(r"<title>(?:<!\[CDATA\[)?(.*?)(?:\]\]>)?</title>", flags=re.IGNORECASE | re.DOTALL)
XML_URL_RE = re.compile(r"<url>(?:<!\[CDATA\[)?(https?://[^<\]]+)(?:\]\]>)?</url>", flags=re.IGNORECASE | re.DOTALL)
SHARE_PREFIX_RE = re.compile(r"^\[(链接|文件|视频号|小程序|文章)\]\s*(.+)$")


def _log_stderr(level: str, event: str, message: str, **extra: Any) -> None:
    payload: dict[str, Any] = {
        "level": level,
        "plugin": PLUGIN_NAME,
        "event": event,
        "message": message,
    }
    if extra:
        payload.update(extra)
    sys.stderr.write(json.dumps(payload, ensure_ascii=False, sort_keys=True) + "\n")
    sys.stderr.flush()


def _warn(event: str, message: str, **extra: Any) -> None:
    _log_stderr("warn", event, message, **extra)


def _info(event: str, message: str, **extra: Any) -> None:
    _log_stderr("info", event, message, **extra)


def _parse_bool(raw: Any, default: bool) -> bool:
    if isinstance(raw, bool):
        return raw
    if raw is None:
        return default
    s = str(raw).strip().lower()
    if not s:
        return default
    if s in {"1", "true", "yes", "on"}:
        return True
    if s in {"0", "false", "no", "off"}:
        return False
    return default


def _parse_int(raw: Any, default: int, lo: int, hi: int) -> int:
    if raw is None or str(raw).strip() == "":
        return default
    try:
        return max(lo, min(hi, int(str(raw).strip())))
    except ValueError:
        return default


def _clip(text: str, max_chars: int) -> str:
    cleaned = " ".join(text.split())
    if len(cleaned) <= max_chars:
        return cleaned
    return cleaned[: max(0, max_chars - 1)] + "…"


def _chat_hash(username: str) -> str:
    return hashlib.sha256(username.encode("utf-8", errors="replace")).hexdigest()[:12]


def resolve_local_tz(tz_name: str | None = None) -> tzinfo:
    candidates: list[str] = []
    if tz_name and tz_name.strip():
        candidates.append(tz_name.strip())
    else:
        env_tz = os.environ.get("WECHAT_LOCAL_TZ", "").strip()
        if env_tz:
            candidates.append(env_tz)
        candidates.append("Asia/Shanghai")

    for name in candidates:
        try:
            return ZoneInfo(name)
        except (ZoneInfoNotFoundError, ValueError, KeyError) as exc:
            if name != "Asia/Shanghai":
                _warn("invalid_tz", f"invalid timezone {name!r}, falling back: {exc}")
    return datetime.now().astimezone().tzinfo or timezone.utc


def parse_timestamp_ms(
    raw_ts: Any,
    raw_time_str: Any = None,
    *,
    default_tz: tzinfo | None = None,
) -> int | None:
    """Converts integer Unix seconds/ms or naive/ISO datetime strings to UTC epoch ms."""
    if raw_ts is not None:
        if isinstance(raw_ts, (int, float)) and not isinstance(raw_ts, bool):
            val = int(raw_ts)
            if val > 0:
                return val if val >= 10**12 else val * 1000
        else:
            s = str(raw_ts).strip()
            if s.isdigit():
                val = int(s)
                if val > 0:
                    return val if val >= 10**12 else val * 1000

    if raw_time_str is not None:
        s = str(raw_time_str).strip()
        if s:
            iso = s[:-1] + "+00:00" if s.endswith(("Z", "z")) else s
            dt: datetime | None = None
            try:
                dt = datetime.fromisoformat(iso)
            except ValueError:
                for fmt in NAIVE_DT_FORMATS:
                    try:
                        dt = datetime.strptime(s, fmt)
                        break
                    except ValueError:
                        continue
            if dt is not None:
                if dt.tzinfo is None:
                    dt = dt.replace(tzinfo=default_tz or resolve_local_tz())
                return int(dt.astimezone(timezone.utc).timestamp() * 1000)
    return None


def clamp_timestamp_ms(ts_ms: int | None, now_ms: int) -> tuple[int, bool]:
    """Clamps future timestamps so zero `future_records` are emitted."""
    if ts_ms is None or ts_ms <= 0:
        return now_ms, False
    if ts_ms > now_ms + FUTURE_TOLERANCE_MS:
        return now_ms, True
    if ts_ms > now_ms:
        return now_ms, False
    return ts_ms, False


def ms_to_iso(ts_ms: int) -> str:
    return (
        datetime.fromtimestamp(ts_ms / 1000.0, tz=timezone.utc)
        .isoformat(timespec="seconds")
        .replace("+00:00", "Z")
    )


def extract_json_payload(stdout: str) -> Any:
    """Extracts the first valid JSON object or array from stdout.

    Tolerates `wx` printing non-JSON notices (e.g. daemon startup hints like
    `[wx-daemon] started`) before the JSON payload.
    """
    if not stdout or not stdout.strip():
        return None
    decoder = json.JSONDecoder()
    n = len(stdout)
    pos = 0
    while pos < n:
        next_obj = stdout.find("{", pos)
        next_arr = stdout.find("[", pos)
        candidates = [i for i in (next_obj, next_arr) if i != -1]
        if not candidates:
            return None
        start = min(candidates)
        try:
            obj, _end = decoder.raw_decode(stdout, start)
            if isinstance(obj, (dict, list)):
                return obj
        except json.JSONDecodeError:
            pass
        pos = start + 1
    return None


# ---------------------------------------------------------------------------
# Minimal zero-dependency YAML subset parser (covers wechat-sources.yaml + JSON)
# ---------------------------------------------------------------------------


def _strip_yaml_comment(line: str) -> str:
    """Strips `# ...` comments outside single/double quotes."""
    in_single = False
    in_double = False
    escaped = False
    for idx, ch in enumerate(line):
        if in_double:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_double = False
        elif in_single:
            if ch == "'":
                in_single = False
        else:
            if ch == '"':
                in_double = True
            elif ch == "'":
                in_single = True
            elif ch == "#" and (idx == 0 or line[idx - 1].isspace()):
                return line[:idx].rstrip()
    return line.rstrip()


def _parse_yaml_scalar(raw: str) -> Any:
    s = raw.strip()
    if not s or s in {"~", "null", "Null", "NULL"}:
        return None
    if s == "[]":
        return []
    if s == "{}":
        return {}
    if s.startswith("[") and s.endswith("]"):
        inner = s[1:-1].strip()
        if not inner:
            return []
        parts: list[Any] = []
        buf: list[str] = []
        in_s = False
        in_d = False
        esc = False
        for ch in inner:
            if in_d:
                buf.append(ch)
                if esc:
                    esc = False
                elif ch == "\\":
                    esc = True
                elif ch == '"':
                    in_d = False
            elif in_s:
                buf.append(ch)
                if ch == "'":
                    in_s = False
            else:
                if ch == '"':
                    in_d = True
                    buf.append(ch)
                elif ch == "'":
                    in_s = True
                    buf.append(ch)
                elif ch == ",":
                    parts.append(_parse_yaml_scalar("".join(buf)))
                    buf = []
                else:
                    buf.append(ch)
        if buf:
            parts.append(_parse_yaml_scalar("".join(buf)))
        return parts
    if len(s) >= 2 and s[0] == '"' and s[-1] == '"':
        try:
            return json.loads(s)
        except json.JSONDecodeError:
            return s[1:-1]
    if len(s) >= 2 and s[0] == "'" and s[-1] == "'":
        return s[1:-1].replace("''", "'")
    low = s.lower()
    if low == "true":
        return True
    if low == "false":
        return False
    if re.fullmatch(r"-?[0-9]+", s):
        try:
            return int(s)
        except ValueError:
            pass
    return s


def _split_yaml_kv(text: str) -> tuple[str, str] | None:
    """Splits `key: value` outside quotes; returns None if not a mapping entry."""
    in_s = False
    in_d = False
    esc = False
    for idx, ch in enumerate(text):
        if in_d:
            if esc:
                esc = False
            elif ch == "\\":
                esc = True
            elif ch == '"':
                in_d = False
        elif in_s:
            if ch == "'":
                in_s = False
        else:
            if ch == '"':
                in_d = True
            elif ch == "'":
                in_s = True
            elif ch == ":" and (idx + 1 == len(text) or text[idx + 1].isspace()):
                key = str(_parse_yaml_scalar(text[:idx])).strip()
                val = text[idx + 1 :].strip()
                return key, val
    return None


def parse_simple_yaml(text: str) -> dict[str, Any]:
    """Parses JSON or the indented YAML subset used by `wechat-sources.yaml`."""
    cleaned_full = text.lstrip("\ufeff").strip()
    if not cleaned_full:
        return {}
    if cleaned_full.startswith("{"):
        loaded = json.loads(cleaned_full)
        if not isinstance(loaded, dict):
            raise ValueError("top-level config must be a mapping")
        return loaded

    lines: list[tuple[int, str]] = []
    for raw_line in text.lstrip("\ufeff").splitlines():
        stripped = _strip_yaml_comment(raw_line)
        if not stripped.strip():
            continue
        indent = len(stripped) - len(stripped.lstrip(" "))
        lines.append((indent, stripped.lstrip(" ")))

    def parse_block(idx: int, min_indent: int) -> tuple[Any, int]:
        if idx >= len(lines):
            return {}, idx
        first_indent, first_content = lines[idx]
        if first_content == "-" or first_content.startswith("- "):
            items: list[Any] = []
            while idx < len(lines):
                ind, content = lines[idx]
                if ind < min_indent:
                    break
                if ind != first_indent or not (content == "-" or content.startswith("- ")):
                    break
                rest = content[1:].lstrip(" ")
                idx += 1
                if not rest:
                    if idx < len(lines) and lines[idx][0] > ind:
                        child, idx = parse_block(idx, lines[idx][0])
                        items.append(child)
                    else:
                        items.append(None)
                    continue
                kv = _split_yaml_kv(rest)
                if kv is not None:
                    k, v_raw = kv
                    entry: dict[str, Any] = {}
                    if v_raw:
                        entry[k] = _parse_yaml_scalar(v_raw)
                    elif idx < len(lines) and lines[idx][0] > ind + 2:
                        entry[k], idx = parse_block(idx, lines[idx][0])
                    else:
                        entry[k] = None
                    # Consume sibling keys belonging to this list-item mapping.
                    while idx < len(lines) and lines[idx][0] > ind:
                        sub_ind, sub_content = lines[idx]
                        sub_kv = _split_yaml_kv(sub_content)
                        if sub_kv is None:
                            break
                        sk, sv_raw = sub_kv
                        idx += 1
                        if sv_raw:
                            entry[sk] = _parse_yaml_scalar(sv_raw)
                        elif idx < len(lines) and lines[idx][0] > sub_ind:
                            entry[sk], idx = parse_block(idx, lines[idx][0])
                        else:
                            entry[sk] = None
                    items.append(entry)
                else:
                    items.append(_parse_yaml_scalar(rest))
            return items, idx

        mapping: dict[str, Any] = {}
        while idx < len(lines):
            ind, content = lines[idx]
            if ind < min_indent:
                break
            if ind != first_indent:
                break
            kv = _split_yaml_kv(content)
            if kv is None:
                raise ValueError(f"invalid YAML mapping line: {content!r}")
            k, v_raw = kv
            idx += 1
            if v_raw:
                mapping[k] = _parse_yaml_scalar(v_raw)
            elif idx < len(lines) and lines[idx][0] > ind:
                mapping[k], idx = parse_block(idx, lines[idx][0])
            else:
                mapping[k] = None
        return mapping, idx

    parsed, _ = parse_block(0, 0)
    if not isinstance(parsed, dict):
        raise ValueError("top-level config must be a YAML mapping")
    return parsed


# ---------------------------------------------------------------------------
# Configuration & rule normalization
# ---------------------------------------------------------------------------


def _normalize_group_rules(
    raw: Any,
    *,
    allow_project_hint: bool,
    allow_domain: bool = False,
) -> list[dict[str, str]]:
    rules: list[dict[str, str]] = []
    if not isinstance(raw, list):
        return rules
    for entry in raw:
        if isinstance(entry, str):
            m = entry.strip()
            if m:
                rules.append({"match": m})
        elif isinstance(entry, dict):
            m = str(entry.get("match") or entry.get("name") or "").strip()
            u = str(entry.get("username") or "").strip()
            if not m and not u:
                continue
            item: dict[str, str] = {}
            if m:
                item["match"] = m
            if u:
                item["username"] = u
            if allow_project_hint:
                hint = str(entry.get("project_hint") or "").strip()
                if hint:
                    item["project_hint"] = hint
            if allow_domain:
                dom = str(entry.get("domain") or "").strip()
                if dom:
                    item["domain"] = dom
            rules.append(item)
    return rules


def _normalize_str_list(raw: Any) -> list[str]:
    out: list[str] = []
    if not isinstance(raw, list):
        return out
    for entry in raw:
        if isinstance(entry, str):
            s = entry.strip()
            if s:
                out.append(s)
        elif isinstance(entry, dict):
            s = str(entry.get("match") or entry.get("name") or entry.get("username") or "").strip()
            if s:
                out.append(s)
    return out


def resolve_wx_bin(cfg_wx_bin: str | None, env: dict[str, str]) -> str:
    for candidate in (
        env.get("WX_BIN", "").strip(),
        (cfg_wx_bin or "").strip(),
    ):
        if candidate:
            return candidate
    found = shutil.which("wx")
    if found:
        return found
    local_bin = Path.home() / ".local" / "bin" / "wx"
    if local_bin.is_file():
        return str(local_bin)
    return "wx"


def load_config(
    env: dict[str, str],
    *,
    config_override: str | None = None,
) -> tuple[dict[str, Any] | None, Path, str | None]:
    ut_home_raw = env.get("UT_HOME", "").strip()
    ut_home = Path(ut_home_raw) if ut_home_raw else (Path.home() / ".local" / "share" / "ut-rs" / "home")
    cfg_path_raw = (config_override or env.get("WECHAT_SOURCES_CONFIG", "")).strip()
    cfg_path = Path(cfg_path_raw) if cfg_path_raw else (ut_home / "config" / "wechat-sources.yaml")

    if not cfg_path.is_file():
        return None, cfg_path, f"wechat sources config not found at {cfg_path}"

    try:
        raw_cfg = parse_simple_yaml(cfg_path.read_text(encoding="utf-8"))
    except (OSError, ValueError, json.JSONDecodeError) as exc:
        return None, cfg_path, f"failed to parse {cfg_path}: {exc}"

    articles_raw = raw_cfg.get("articles")
    if not isinstance(articles_raw, dict):
        articles_raw = {}

    state_dir = Path(
        env.get("WECHAT_LOCAL_STATE_DIR", "").strip()
        or str(raw_cfg.get("state_dir") or "")
        or str(ut_home / "state")
    )
    state_file = Path(
        env.get("WECHAT_LOCAL_STATE_FILE", "").strip()
        or str(raw_cfg.get("state_file") or "")
        or str(state_dir / "wechat-local-cursor.json")
    )
    lock_file = state_dir / "wechat-local.lock"

    articles_domain_raw = str(articles_raw.get("domain") or "work").strip().lower()
    articles_is_personal = (
        articles_domain_raw == "personal"
        or articles_domain_raw.startswith("personal:")
        or articles_domain_raw == "study:personal"
    )

    personal_groups = _normalize_group_rules(
        raw_cfg.get("life_groups"), allow_project_hint=False
    ) + _normalize_group_rules(
        raw_cfg.get("personal_groups"), allow_project_hint=False
    )
    intel_groups = _normalize_group_rules(
        raw_cfg.get("intel_groups"), allow_project_hint=False, allow_domain=True
    )

    cfg: dict[str, Any] = {
        "config_path": cfg_path,
        "wx_bin": resolve_wx_bin(str(raw_cfg.get("wx_bin") or ""), env),
        "state_file": state_file,
        "lock_file": lock_file,
        "work_groups": _normalize_group_rules(raw_cfg.get("work_groups"), allow_project_hint=True),
        "intel_groups": intel_groups,
        "personal_groups": personal_groups,
        "exclude_groups": _normalize_str_list(raw_cfg.get("exclude_groups")),
        "include_dms": _parse_bool(raw_cfg.get("include_dms"), False),
        "dm_whitelist": _normalize_str_list(raw_cfg.get("dm_whitelist")),
        "max_dms": _parse_int(
            env.get("WECHAT_LOCAL_MAX_DMS") or raw_cfg.get("max_dms"),
            MAX_DM_SESSIONS_DEFAULT,
            1,
            200,
        ),
        "lookback_days": _parse_int(
            env.get("WECHAT_LOCAL_LOOKBACK_DAYS") or raw_cfg.get("lookback_days"),
            7,
            1,
            90,
        ),
        "max_sessions": _parse_int(
            env.get("WECHAT_LOCAL_MAX_SESSIONS") or raw_cfg.get("max_sessions"),
            200,
            10,
            1000,
        ),
        "max_messages_per_chat": _parse_int(
            env.get("WECHAT_LOCAL_MAX_MESSAGES_PER_CHAT") or raw_cfg.get("max_messages_per_chat"),
            400,
            20,
            2000,
        ),
        "max_messages_per_day": _parse_int(
            env.get("WECHAT_LOCAL_MAX_MESSAGES_PER_DAY") or raw_cfg.get("max_messages_per_day"),
            300,
            10,
            1000,
        ),
        "timeout_secs": _parse_int(
            env.get("WECHAT_LOCAL_TIMEOUT_SECS") or raw_cfg.get("timeout_secs"),
            25,
            3,
            180,
        ),
        "tz_name": env.get("WECHAT_LOCAL_TZ", "").strip() or str(raw_cfg.get("tz") or "").strip(),
        "articles": {
            "enabled": _parse_bool(
                env.get("WECHAT_LOCAL_ARTICLES_ENABLED")
                if env.get("WECHAT_LOCAL_ARTICLES_ENABLED", "").strip()
                else articles_raw.get("enabled"),
                True,
            ),
            "lookback_days": _parse_int(
                env.get("WECHAT_LOCAL_ARTICLES_LOOKBACK_DAYS") or articles_raw.get("lookback_days"),
                7,
                1,
                90,
            ),
            "max_per_run": _parse_int(
                env.get("WECHAT_LOCAL_ARTICLES_MAX_PER_RUN") or articles_raw.get("max_per_run"),
                15,
                1,
                100,
            ),
            "is_personal": articles_is_personal,
            "domain": "personal:wechat" if articles_is_personal else "work:intel:wechat",
            "include_accounts": _normalize_str_list(articles_raw.get("include_accounts")),
            "exclude_accounts": _normalize_str_list(articles_raw.get("exclude_accounts")),
            "browser_history": _parse_bool(articles_raw.get("browser_history"), False),
            "fetch_body": _parse_bool(articles_raw.get("fetch_body"), True),
        },
    }
    return cfg, cfg_path, None


# ---------------------------------------------------------------------------
# Cursor state & advisory file lock
# ---------------------------------------------------------------------------


def load_state(path: Path) -> dict[str, Any]:
    if not path.is_file():
        return {"version": 1, "chats": {}, "articles": {"seen": {}}}
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(data, dict):
            chats = data.get("chats") if isinstance(data.get("chats"), dict) else {}
            arts = data.get("articles") if isinstance(data.get("articles"), dict) else {}
            seen = arts.get("seen") if isinstance(arts.get("seen"), dict) else {}
            return {"version": 1, "chats": chats, "articles": {"seen": seen}}
    except (OSError, json.JSONDecodeError) as exc:
        _warn("state_corrupt", f"corrupt cursor file {path}, starting fresh: {exc}")
    return {"version": 1, "chats": {}, "articles": {"seen": {}}}


def save_state(path: Path, state: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    # Trim seen articles to bounded size (keep most recently recorded).
    seen = state.get("articles", {}).get("seen", {})
    if isinstance(seen, dict) and len(seen) > MAX_SEEN_ARTICLES:
        sorted_items = sorted(seen.items(), key=lambda kv: str(kv[1]), reverse=True)[:MAX_SEEN_ARTICLES]
        state["articles"]["seen"] = dict(sorted_items)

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


def acquire_lock(lock_path: Path) -> Any | None:
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    fh = open(lock_path, "a+", encoding="utf-8")
    try:
        fcntl.flock(fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        return fh
    except BlockingIOError:
        fh.close()
        return None


# ---------------------------------------------------------------------------
# Subprocess wrapper for `wx`
# ---------------------------------------------------------------------------


class WxUnavailable(RuntimeError):
    """wx is installed but its daemon/session listing failed (e.g. lost macOS TCC/FDA)."""


def run_wx_json(cfg: dict[str, Any], args: list[str], *, timeout_secs: int | None = None) -> tuple[Any, str | None]:
    cmd = [cfg["wx_bin"], *args]
    timeout = timeout_secs if timeout_secs is not None else int(cfg["timeout_secs"])
    child_env = {
        k: v
        for k, v in os.environ.items()
        if k in {"PATH", "HOME", "LANG", "LC_ALL", "TMPDIR", "HTTPS_PROXY", "HTTP_PROXY", "NO_PROXY"}
    }
    try:
        proc = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            timeout=timeout,
            env=child_env,
            check=False,
        )
    except FileNotFoundError:
        return None, f"{cfg['wx_bin']} not installed"
    except subprocess.TimeoutExpired:
        return None, f"timed out after {timeout}s running wx {' '.join(args[:2])}"
    except OSError as exc:
        return None, f"failed executing wx: {exc}"

    payload = extract_json_payload(proc.stdout)
    if proc.returncode != 0:
        err_tail = (proc.stderr or proc.stdout or "").strip().splitlines()
        detail = err_tail[-1][:240] if err_tail else f"exit {proc.returncode}"
        return None, f"wx {' '.join(args[:2])} failed ({proc.returncode}): {detail}"
    if payload is None:
        return None, f"wx {' '.join(args[:2])} returned non-JSON output"
    return payload, None


# ---------------------------------------------------------------------------
# Session classification (whitelist + exclude + fail-closed privacy)
# ---------------------------------------------------------------------------


def _matches_pattern(pattern: str, chat_name: str, username: str) -> bool:
    p = pattern.strip().lower()
    if not p:
        return False
    if username.strip().lower() == p:
        return True
    return p in chat_name.strip().lower()


def _matches_rule(rule: dict[str, str], chat_name: str, username: str) -> bool:
    rule_user = rule.get("username", "").strip()
    if rule_user and username.strip().lower() == rule_user.lower():
        return True
    pat = rule.get("match", "").strip()
    if pat:
        return _matches_pattern(pat, chat_name, username)
    return False


def _is_personal_domain_str(raw: str) -> bool:
    low = raw.strip().lower()
    return low == "personal" or low.startswith("personal:") or low == "study:personal"


def classify_session(session: dict[str, Any], cfg: dict[str, Any]) -> dict[str, Any] | None:
    """Classifies a `wx sessions` row into `work_group`, `intel_group`, `personal_group`, `dm`, or `None`.

    Priority (strictly fail-closed / most restrictive first):
    1. Drop official accounts, folded/system placeholders.
    2. Drop any chat matching `exclude_groups` (highest priority).
    3. Groups: `life_groups` / `personal_groups` > `intel_groups` > `work_groups`. Unmatched -> drop.
    4. DMs: only when `include_dms=True`; if `dm_whitelist` non-empty, must match whitelist.
       Always tagged `personal:wechat` + `private_self` + `is_private=True`.
    """
    username = str(session.get("username") or "").strip()
    chat_name = str(session.get("chat") or "").strip() or username
    if not username:
        return None

    low_user = username.lower()
    chat_type = str(session.get("chat_type") or "").strip().lower()
    is_group = bool(session.get("is_group")) or chat_type == "group" or low_user.endswith("@chatroom")

    if low_user in SYSTEM_USERNAMES or low_user.startswith("gh_"):
        return None
    if chat_type in {"official_account", "folded", "service", "system"}:
        return None

    # Highest priority: explicit exclusion list.
    for ex in cfg["exclude_groups"]:
        if _matches_pattern(ex, chat_name, username):
            return None

    if is_group:
        # 1) Fail-closed: life_groups / personal_groups take top precedence.
        for rule in cfg["personal_groups"]:
            if _matches_rule(rule, chat_name, username):
                return {
                    "tier": "personal_group",
                    "kind": "wechat_group",
                    "chat_type": "group",
                    "domain": "personal:wechat",
                    "sensitivity": "private_self",
                    "is_private": True,
                    "project_hint": None,
                    "username": username,
                    "chat_name": chat_name,
                }
        # 2) Industry/AI/interest high-volume intel groups (default personal:wechat_intel + private_self).
        for rule in cfg.get("intel_groups", []):
            if _matches_rule(rule, chat_name, username):
                raw_dom = str(rule.get("domain") or "personal:wechat_intel").strip()
                dom_low = raw_dom.lower()
                if not raw_dom or _is_personal_domain_str(dom_low):
                    eff_domain = "personal:wechat_intel" if dom_low in {"", "personal", "personal:wechat_intel"} else raw_dom
                    is_priv = True
                    sens = "private_self"
                else:
                    eff_domain = "work:intel:wechat" if dom_low in {"work", "work:intel:wechat"} else raw_dom
                    is_priv = False
                    sens = "standard"
                return {
                    "tier": "intel_group",
                    "kind": "wechat_intel",
                    "chat_type": "group",
                    "domain": eff_domain,
                    "sensitivity": sens,
                    "is_private": is_priv,
                    "project_hint": None,
                    "username": username,
                    "chat_name": chat_name,
                }
        # 3) Work & project groups (domain=work, routable to work projects).
        for rule in cfg["work_groups"]:
            if _matches_rule(rule, chat_name, username):
                return {
                    "tier": "work_group",
                    "kind": "wechat_group",
                    "chat_type": "group",
                    "domain": "work",
                    "sensitivity": "standard",
                    "is_private": False,
                    "project_hint": rule.get("project_hint") or chat_name,
                    "username": username,
                    "chat_name": chat_name,
                }
        return None

    # 1:1 DM branch
    if chat_type not in {"", "private", "dm", "p2p"}:
        return None
    if not cfg["include_dms"]:
        return None
    dm_whitelist = cfg["dm_whitelist"]
    if dm_whitelist:
        if not any(_matches_pattern(pat, chat_name, username) for pat in dm_whitelist):
            return None
    return {
        "tier": "dm",
        "kind": "wechat_dm",
        "chat_type": "p2p",
        "domain": "personal:wechat",
        "sensitivity": "private_self",
        "is_private": True,
        "project_hint": None,
        "username": username,
        "chat_name": chat_name,
    }


# ---------------------------------------------------------------------------
# History fetch & day-level Markdown aggregation
# ---------------------------------------------------------------------------


def _local_day_start_sec(ts_ms: int, local_tz: tzinfo) -> int:
    dt = datetime.fromtimestamp(ts_ms / 1000.0, tz=timezone.utc).astimezone(local_tz)
    start = dt.replace(hour=0, minute=0, second=0, microsecond=0)
    return int(start.astimezone(timezone.utc).timestamp())


def fetch_chat_messages_since(
    cfg: dict[str, Any],
    username: str,
    floor_sec: int,
    local_tz: tzinfo,
) -> tuple[list[dict[str, Any]], str | None]:
    """Fetches messages with `timestamp >= floor_sec` via `wx history` backward pagination.

    `wx history -n <N> --before <floor>` returns the newest `N` messages strictly newer than
    `<floor>`. When a full page is returned, subsequent pages pass `--after <min_seen_sec>`
    alongside `--before <floor>` to walk backward toward `floor_sec` without dropping messages.
    """
    all_msgs: list[dict[str, Any]] = []
    seen_keys: set[tuple[int, str]] = set()
    lower_bound = max(0, floor_sec - 1)
    upper_after: int | None = None
    max_total = int(cfg["max_messages_per_chat"])
    max_pages = max(1, (max_total + HISTORY_PAGE_SIZE - 1) // HISTORY_PAGE_SIZE)

    for _page in range(max_pages):
        remaining = max_total - len(all_msgs)
        if remaining <= 0:
            break
        page_limit = min(HISTORY_PAGE_SIZE, remaining)
        cmd_args = [
            "history",
            username,
            "-n",
            str(page_limit),
            "--before",
            str(lower_bound),
        ]
        if upper_after is not None:
            cmd_args.extend(["--after", str(upper_after)])
        cmd_args.append("--json")

        data, err = run_wx_json(cfg, cmd_args)
        if err is not None:
            return all_msgs, err
        raw_msgs = data.get("messages") if isinstance(data, dict) else None
        if not isinstance(raw_msgs, list) or not raw_msgs:
            break

        min_seen_sec: int | None = None
        added_this_page = 0
        for msg in raw_msgs:
            if not isinstance(msg, dict):
                continue
            ts_ms = parse_timestamp_ms(msg.get("timestamp"), msg.get("time"), default_tz=local_tz)
            if ts_ms is None:
                continue
            ts_sec = ts_ms // 1000
            if min_seen_sec is None or ts_sec < min_seen_sec:
                min_seen_sec = ts_sec
            if ts_sec < floor_sec:
                continue
            local_id = str(msg.get("local_id") or "")
            if local_id:
                dedupe_key = (ts_sec, f"id:{local_id}")
            else:
                digest = hashlib.sha256(
                    f"{msg.get('sender_username') or msg.get('sender') or ''}|{msg.get('content') or ''}".encode(
                        "utf-8", errors="replace"
                    )
                ).hexdigest()[:12]
                dedupe_key = (ts_sec, f"h:{digest}")
            if dedupe_key in seen_keys:
                continue
            seen_keys.add(dedupe_key)
            all_msgs.append(msg)
            added_this_page += 1

        if (
            len(raw_msgs) < page_limit
            or min_seen_sec is None
            or min_seen_sec <= floor_sec
            or (upper_after is not None and min_seen_sec >= upper_after)
            or added_this_page == 0
        ):
            break
        upper_after = min_seen_sec

    return all_msgs, None


def _resolve_sender_display(msg: dict[str, Any], chat_name: str, is_dm: bool) -> str:
    for key in ("sender", "sender_group_nickname", "sender_contact_display", "sender_username"):
        val = str(msg.get(key) or "").strip()
        if val:
            return val
    return chat_name if is_dm else "成员"


def _sanitize_xml_noise(text: str) -> str:
    """Replaces raw WeChat XML fragments inside quoted replies while preserving any title/url."""
    if "<?xml" not in text.lower():
        return text
    m = XML_BLOB_RE.search(text)
    if not m:
        return text
    xml_part = m.group(0)
    prefix = text[: m.start()].rstrip()
    low_xml = xml_part.lower()
    extracted: list[str] = []
    title_m = XML_TITLE_RE.search(xml_part)
    url_m = XML_URL_RE.search(xml_part)
    if title_m and title_m.group(1).strip():
        extracted.append(title_m.group(1).strip())
    if url_m and url_m.group(1).strip():
        extracted.append(url_m.group(1).strip())
    if extracted:
        replacement = " ".join(extracted)
    elif "<img" in low_xml:
        replacement = "[图片]"
    elif "<videomsg" in low_xml:
        replacement = "[视频]"
    elif "<voicemsg" in low_xml:
        replacement = "[语音]"
    elif "<emoji" in low_xml:
        replacement = "[表情]"
    else:
        replacement = "[富媒体消息]"
    return f"{prefix} {replacement}".strip() if prefix else replacement


def _extract_shares(msg: dict[str, Any], cleaned_text: str) -> list[str]:
    """Extracts shared links, article titles, filenames, and video channel titles for preservation."""
    found: list[str] = []
    seen_local: set[str] = set()

    def add(item: str) -> None:
        norm = item.strip()
        if norm and norm not in seen_local:
            seen_local.add(norm)
            found.append(norm)

    # Check structured share lines (`[链接] ...`, `[文件] ...`, `[视频号] ...`, etc.).
    for raw_ln in cleaned_text.splitlines():
        ln = raw_ln.strip()
        if ln.startswith("↳"):
            ln = ln.lstrip("↳").strip()
            if ":" in ln:
                maybe_rest = ln.split(":", 1)[1].strip()
                if SHARE_PREFIX_RE.match(maybe_rest):
                    ln = maybe_rest
        if SHARE_PREFIX_RE.match(ln):
            add(ln)

    # Check explicit URLs anywhere in content or optional msg.url field.
    extra_url = str(msg.get("url") or "").strip()
    if extra_url and extra_url.startswith(("http://", "https://")):
        add(extra_url)
    for url_m in URL_RE.finditer(cleaned_text):
        url = url_m.group(0).rstrip(".,;!)）]】》")
        if url:
            add(url)

    return found


def _format_message_content(msg: dict[str, Any]) -> tuple[str, list[str]]:
    raw_content = str(msg.get("content") or "").strip()
    type_id = str(msg.get("type_id") or "").strip().lower()
    type_label = str(msg.get("type") or "").strip()
    if not raw_content:
        return f"[{type_label or type_id or '消息'}]", []

    cleaned = _sanitize_xml_noise(raw_content)
    shares = _extract_shares(msg, cleaned)

    lines = [ln.strip() for ln in cleaned.splitlines() if ln.strip()]
    joined = " / ".join(lines)

    # Append optional top-level url if `wx` populated one not already in content.
    extra_url = str(msg.get("url") or "").strip()
    if extra_url and extra_url.startswith(("http://", "https://")) and extra_url not in joined:
        joined = f"{joined} ({extra_url})"

    # Preserve complete URLs & share titles when clipping long prose.
    if len(joined) > 800:
        urls = [u for u in URL_RE.findall(joined)]
        clipped = joined[:760].rstrip() + "…"
        missing_urls = [u for u in urls if u not in clipped]
        if missing_urls:
            clipped += " " + " ".join(missing_urls[:3])
        joined = clipped
    return joined, shares


def build_day_record(
    chat_meta: dict[str, Any],
    day_str: str,
    day_msgs: list[tuple[int, int, dict[str, Any]]],
    *,
    local_tz: tzinfo,
    now_ms: int,
    max_messages_per_day: int,
    delta_msgs: list[tuple[int, int, dict[str, Any]]] | None = None,
) -> tuple[dict[str, Any], int]:
    """Aggregates one chat's messages for `day_str` (`YYYY-MM-DD`) into one plugin NDJSON item."""
    day_msgs.sort(key=lambda t: (t[0], t[1]))
    total_count = len(day_msgs)
    truncated_count = 0
    kept_msgs = day_msgs
    if total_count > max_messages_per_day:
        # Keep the latest `max_messages_per_day` messages so recent decisions aren't cut off.
        truncated_count = total_count - max_messages_per_day
        kept_msgs = day_msgs[-max_messages_per_day:]

    is_dm = chat_meta["tier"] == "dm"
    chat_name = chat_meta["chat_name"]
    username = chat_meta["username"]
    c_hash = _chat_hash(username)

    participants: list[str] = []
    seen_participants: set[str] = set()
    rendered_lines: list[str] = []
    shared_items: list[str] = []
    seen_shares: set[str] = set()
    last_sender_name = ""
    last_sender_id = ""
    last_local_id = ""
    last_ts_ms = 0
    clamped_future = 0
    sample_snippets: list[str] = []

    for ts_ms, local_id, msg in kept_msgs:
        clamped_ms, was_future = clamp_timestamp_ms(ts_ms, now_ms)
        if was_future:
            clamped_future += 1
        if clamped_ms >= last_ts_ms:
            last_ts_ms = clamped_ms
            last_local_id = str(local_id) if local_id else last_local_id
            last_sender_id = str(msg.get("sender_username") or "").strip() or last_sender_id
        local_dt = datetime.fromtimestamp(clamped_ms / 1000.0, tz=timezone.utc).astimezone(local_tz)
        hhmm = local_dt.strftime("%H:%M")
        sender = _resolve_sender_display(msg, chat_name, is_dm)
        last_sender_name = sender
        if sender not in seen_participants:
            seen_participants.add(sender)
            participants.append(sender)
        text, msg_shares = _format_message_content(msg)
        rendered_lines.append(f"- `{hhmm}` · **{sender}**: {text}")
        for sh in msg_shares:
            if sh not in seen_shares:
                seen_shares.add(sh)
                shared_items.append(f"- `{hhmm}` · {sender}: {sh}")
        if text and not text.startswith("[表情"):
            sample_snippets.append(f"{sender}: {text}")

    if is_dm:
        prefix = "微信私聊"
    elif chat_meta["tier"] == "intel_group":
        prefix = "微信行业干货群"
    else:
        prefix = "微信群"
    header_title = f"[{chat_name}] {prefix}实录 ({day_str}, {total_count}条)"
    title = _clip(header_title, MAX_TITLE_CHARS)

    participants_preview = "、".join(participants[:12])
    if len(participants) > 12:
        participants_preview += f" 等 {len(participants)} 人"

    md_parts = [
        f"# {title}",
        "",
        f"- 会话：{chat_name}",
        f"- 分层：{chat_meta['tier']}",
        f"- 日期：{day_str}",
        f"- 消息数：{total_count} 条",
        f"- 参与人（{len(participants)} 人）：{participants_preview or '未知'}",
        "",
    ]
    if shared_items:
        md_parts.append(f"## 当日分享与附件（{len(shared_items)} 项）")
        md_parts.append("")
        md_parts.extend(shared_items[:80])
        md_parts.append("")
    md_parts.extend(["## 对话实录", ""])
    if truncated_count > 0:
        md_parts.append(f"> 注：当日消息超过上限，已省略较早的 {truncated_count} 条，保留最新 {len(kept_msgs)} 条。")
        md_parts.append("")
    md_parts.extend(rendered_lines)
    body = "\n".join(md_parts)
    if len(body) > MAX_DAY_BODY_CHARS:
        body = body[: MAX_DAY_BODY_CHARS - 20].rstrip() + "\n\n…(truncated)"

    tail_preview = " | ".join(sample_snippets[-3:]) if sample_snippets else ""
    summary_raw = f"{day_str} 共 {total_count} 条消息（{len(participants)} 人参与）"
    if tail_preview:
        summary_raw += f"：{tail_preview}"
    summary = _clip(summary_raw, MAX_SUMMARY_CHARS)

    ext_id = f"{chat_meta['kind']}:{c_hash}:{day_str}"
    is_archival_wechat = chat_meta["kind"] in {"wechat_intel", "wechat_article"}

    # Build strict incremental sink_text from delta_msgs when available (never re-send full day).
    effective_delta = list(delta_msgs) if delta_msgs is not None else list(kept_msgs)
    effective_delta.sort(key=lambda t: (t[0], t[1]))
    delta_lines: list[str] = []
    delta_has_other_sender = False
    delta_lids: list[str] = []
    for d_ts_ms, d_lid, d_msg in effective_delta:
        d_clamped, _ = clamp_timestamp_ms(d_ts_ms, now_ms)
        d_hhmm = datetime.fromtimestamp(d_clamped / 1000.0, tz=timezone.utc).astimezone(local_tz).strftime("%H:%M")
        d_sender = _resolve_sender_display(d_msg, chat_name, is_dm)
        d_text, _ = _format_message_content(d_msg)
        delta_lines.append(f"- `{d_hhmm}` · **{d_sender}**: {d_text}")
        if d_lid:
            delta_lids.append(str(d_lid))
        is_self_msg = bool(d_msg.get("is_self")) or d_sender.strip().lower() in {"我", "me", "self"}
        if not is_self_msg:
            delta_has_other_sender = True

    sink_text = "\n".join(delta_lines[-20:]).strip()
    if delta_lids:
        msg_id_token = f"{day_str}:{delta_lids[0]}-{delta_lids[-1]}" if delta_lids[0] != delta_lids[-1] else f"{day_str}:{delta_lids[-1]}"
    else:
        msg_id_token = f"{day_str}:{last_local_id or total_count}"
    should_emit_sink = (not is_archival_wechat) and bool(effective_delta) and delta_has_other_sender

    record: dict[str, Any] = {
        "id": ext_id,
        "kind": chat_meta["kind"],
        "title": title,
        "summary": summary,
        "body": body,
        "sink_text": sink_text,
        "ts": ms_to_iso(last_ts_ms or now_ms),
        "domain": chat_meta["domain"],
        "sensitivity": chat_meta["sensitivity"],
        "is_private": bool(chat_meta["is_private"]),
        "chat_id": username,
        "chat_type": chat_meta["chat_type"],
        "sender_id": last_sender_id,
        "sender_name": last_sender_name,
        "message_id": msg_id_token,
        "emit_project_event": False,
        "emit_sink_event": should_emit_sink,
    }
    if not chat_meta["is_private"] and chat_meta.get("project_hint"):
        record["project_hint"] = chat_meta["project_hint"]

    return record, clamped_future


# ---------------------------------------------------------------------------
# Official Account Articles (`wx articles list` + `wx articles fetch`)
# ---------------------------------------------------------------------------


def is_mp_article_url(url: str) -> bool:
    if not url:
        return False
    try:
        parsed = urlparse(url.strip())
    except ValueError:
        return False
    return parsed.scheme in {"http", "https"} and parsed.netloc.lower() == "mp.weixin.qq.com"


def article_biz_mid_idx(article: dict[str, Any]) -> str:
    """Derives a stable `biz_mid_idx` identifier for `wechat_article:<biz_mid_idx>`."""
    canon = str(article.get("canonical_id") or "").strip()
    if canon and "|" in canon and "://" not in canon:
        parts = [p.strip().rstrip("=") for p in canon.split("|") if p.strip()]
        if len(parts) >= 2:
            raw_key = "_".join(parts[:3])
            sanitized = SAFE_ID_CHARS_RE.sub("_", raw_key).strip("_")
            if sanitized:
                return sanitized

    url = str(article.get("url") or "").strip()
    if url:
        try:
            qs = parse_qs(urlparse(url).query)
            biz = (qs.get("__biz") or [""])[0].strip().rstrip("=")
            mid = (qs.get("mid") or [""])[0].strip()
            idx = (qs.get("idx") or ["1"])[0].strip()
            if biz and mid:
                raw_key = f"{biz}_{mid}_{idx}"
                sanitized = SAFE_ID_CHARS_RE.sub("_", raw_key).strip("_")
                if sanitized:
                    return sanitized
        except ValueError:
            pass
        return hashlib.sha256(url.encode("utf-8", errors="replace")).hexdigest()[:16]

    fallback = f"{article.get('account') or ''}|{article.get('title') or ''}|{article.get('timestamp') or ''}"
    return hashlib.sha256(fallback.encode("utf-8", errors="replace")).hexdigest()[:16]


def collect_articles(
    cfg: dict[str, Any],
    state: dict[str, Any],
    *,
    local_tz: tzinfo,
    now_ms: int,
) -> tuple[list[dict[str, Any]], dict[str, int]]:
    art_cfg = cfg["articles"]
    stats = {"articles_listed": 0, "articles_emitted": 0, "articles_skipped": 0, "future_clamped": 0}
    if not art_cfg["enabled"]:
        return [], stats

    seen: dict[str, str] = state.setdefault("articles", {}).setdefault("seen", {})
    list_limit = max(art_cfg["max_per_run"] * 3, 50)
    list_args = [
        "articles",
        "list",
        "--since",
        f"{art_cfg['lookback_days']}d",
        "-n",
        str(min(list_limit, 200)),
        "--json",
    ]
    if art_cfg["browser_history"]:
        list_args.insert(-1, "--browser-history")

    data, err = run_wx_json(cfg, list_args)
    if err is not None:
        _warn("articles_list_failed", f"skipping articles batch: {err}")
        return [], stats

    raw_articles = data.get("articles") if isinstance(data, dict) else (data if isinstance(data, list) else [])
    if not isinstance(raw_articles, list):
        return [], stats

    stats["articles_listed"] = len(raw_articles)
    include_accounts = [a.lower() for a in art_cfg["include_accounts"]]
    exclude_accounts = [a.lower() for a in art_cfg["exclude_accounts"]]

    out: list[dict[str, Any]] = []
    processed = 0
    for art in raw_articles:
        if processed >= art_cfg["max_per_run"]:
            break
        if not isinstance(art, dict):
            continue
        url = str(art.get("url") or "").strip()
        if not is_mp_article_url(url):
            stats["articles_skipped"] += 1
            continue

        account = str(art.get("account") or "").strip() or "公众号"
        account_user = str(art.get("account_username") or "").strip()
        acc_low = account.lower()
        if exclude_accounts and any(ex in acc_low or ex == account_user.lower() for ex in exclude_accounts):
            stats["articles_skipped"] += 1
            continue
        if include_accounts and not any(inc in acc_low or inc == account_user.lower() for inc in include_accounts):
            stats["articles_skipped"] += 1
            continue

        key = article_biz_mid_idx(art)
        if key in seen:
            continue

        title_raw = str(art.get("title") or "").strip()
        digest = str(art.get("digest") or "").strip()
        topic = str(art.get("topic") or "").strip()
        body_md = str(art.get("body_markdown") or "").strip()

        if not body_md and art_cfg["fetch_body"]:
            fetched, fetch_err = run_wx_json(cfg, ["articles", "fetch", url, "--json"])
            if fetch_err is not None or not isinstance(fetched, dict):
                _warn(
                    "article_fetch_failed",
                    f"skipping article {key} ({account}): {fetch_err or 'invalid response'}",
                )
                stats["articles_skipped"] += 1
                continue
            body_md = str(fetched.get("markdown") or "").strip()
            if not title_raw:
                title_raw = str(fetched.get("title") or "").strip()
            if not body_md:
                _warn("article_empty", f"skipping article {key} ({account}): empty markdown")
                stats["articles_skipped"] += 1
                continue

        if not title_raw:
            title_raw = f"{account} 文章 ({key})"

        ts_ms_raw = parse_timestamp_ms(art.get("timestamp"), art.get("time"), default_tz=local_tz)
        ts_ms, was_future = clamp_timestamp_ms(ts_ms_raw, now_ms)
        if was_future:
            stats["future_clamped"] += 1
        ts_iso = ms_to_iso(ts_ms)

        title = _clip(f"[公众号·{account}] {title_raw}", MAX_TITLE_CHARS)
        summary = _clip(digest or title_raw, MAX_SUMMARY_CHARS)

        meta_lines = [
            f"# {title}",
            "",
            f"- 公众号：{account}",
            f"- 发布时间：{ts_iso}",
        ]
        if topic:
            meta_lines.append(f"- 分类：{topic}")
        meta_lines.append(f"- 原文链接：{url}")
        if digest:
            meta_lines.extend(["", f"> {digest}"])
        meta_lines.extend(["", "---", "", body_md or digest or title_raw])
        full_body = "\n".join(meta_lines)
        if len(full_body) > MAX_ARTICLE_BODY_CHARS:
            full_body = full_body[: MAX_ARTICLE_BODY_CHARS - 20].rstrip() + "\n\n…(truncated)"

        is_personal = bool(art_cfg["is_personal"])
        record: dict[str, Any] = {
            "id": f"wechat_article:{key}",
            "kind": "wechat_article",
            "title": title,
            "summary": summary,
            "body": full_body,
            "url": url,
            "ts": ts_iso,
            "domain": "personal:wechat" if is_personal else art_cfg["domain"],
            "sensitivity": "private_self" if is_personal else "standard",
            "is_private": is_personal,
            "chat_id": account_user or account,
            "chat_type": "official_account",
            "sender_id": account_user,
            "sender_name": account,
            "message_id": key,
            "emit_project_event": False,
            "emit_sink_event": False,
        }
        out.append(record)
        seen[key] = ts_iso
        processed += 1
        stats["articles_emitted"] += 1

    return out, stats


# ---------------------------------------------------------------------------
# Main collection orchestration
# ---------------------------------------------------------------------------


def collect(
    cfg: dict[str, Any],
    state: dict[str, Any],
    *,
    now_ms: int | None = None,
) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    local_tz = resolve_local_tz(cfg.get("tz_name"))
    now = now_ms if now_ms is not None else int(datetime.now(timezone.utc).timestamp() * 1000)
    lookback_ms = int(cfg["lookback_days"]) * 86_400 * 1000
    first_run_floor_ms = now - lookback_ms

    stats: dict[str, Any] = {
        "sessions_scanned": 0,
        "matched_work_groups": 0,
        "matched_intel_groups": 0,
        "matched_personal_groups": 0,
        "matched_dms": 0,
        "chats_skipped_unchanged": 0,
        "items_emitted": 0,
        "items_by_kind": defaultdict(int),
        "items_by_sensitivity": defaultdict(int),
        "items_by_domain": defaultdict(int),
        "future_records": 0,
        "future_clamped": 0,
    }
    records: list[dict[str, Any]] = []

    has_chat_targets = bool(
        cfg["work_groups"]
        or cfg.get("intel_groups")
        or cfg["personal_groups"]
        or cfg["include_dms"]
    )
    if has_chat_targets:
        sess_data, err = run_wx_json(cfg, ["sessions", "-n", str(cfg["max_sessions"]), "--json"])
        if err is not None:
            _warn("wx_unavailable", f"wx sessions failed: {err}")
            if err.endswith("not installed"):
                # No wx on this machine: nothing to collect, not an outage.
                return [], stats
            # Never run `wx daemon stop` from launchd: a respawned daemon loses macOS TCC/FDA inherited from the user's terminal.
            # Fail the run so `ut sources` shows the outage and keeps the cursor, instead of a silent empty sync.
            raise WxUnavailable(f"wx sessions failed: {err}")

        raw_sessions = (
            sess_data.get("sessions")
            if isinstance(sess_data, dict)
            else (sess_data if isinstance(sess_data, list) else [])
        )
        if not isinstance(raw_sessions, list):
            raw_sessions = []
        stats["sessions_scanned"] = len(raw_sessions)

        chat_states: dict[str, Any] = state.setdefault("chats", {})
        dm_count = 0

        for sess in raw_sessions:
            if not isinstance(sess, dict):
                continue
            meta = classify_session(sess, cfg)
            if meta is None:
                continue
            if meta["tier"] == "dm":
                if dm_count >= int(cfg["max_dms"]):
                    continue
                dm_count += 1
                stats["matched_dms"] += 1
            elif meta["tier"] == "personal_group":
                stats["matched_personal_groups"] += 1
            elif meta["tier"] == "intel_group":
                stats["matched_intel_groups"] += 1
            else:
                stats["matched_work_groups"] += 1

            username = meta["username"]
            cstate = chat_states.get(username)
            if not isinstance(cstate, dict):
                cstate = {}
            last_ts_ms = int(cstate.get("last_ts_ms") or 0)
            last_seen_ids = set(str(x) for x in (cstate.get("seen_local_ids") or []))

            sess_ts_ms = parse_timestamp_ms(sess.get("timestamp"), sess.get("time"), default_tz=local_tz)
            # Fast skip if session has no activity newer than our cursor (or older than initial lookback).
            if last_ts_ms > 0 and sess_ts_ms is not None and sess_ts_ms < last_ts_ms:
                stats["chats_skipped_unchanged"] += 1
                continue
            if last_ts_ms == 0 and sess_ts_ms is not None and sess_ts_ms < first_run_floor_ms:
                stats["chats_skipped_unchanged"] += 1
                continue

            # Fetch from the start of the local day of our cursor so same-day updates remain lossless.
            anchor_ms = last_ts_ms if last_ts_ms > 0 else first_run_floor_ms
            floor_sec = _local_day_start_sec(anchor_ms, local_tz)

            msgs, hist_err = fetch_chat_messages_since(cfg, username, floor_sec, local_tz)
            if hist_err is not None:
                _warn(
                    "history_fetch_failed",
                    f"skipping chat {_chat_hash(username)} ({meta['tier']}): {hist_err}",
                )
                continue

            buckets: dict[str, list[tuple[int, int, dict[str, Any]]]] = defaultdict(list)
            delta_buckets: dict[str, list[tuple[int, int, dict[str, Any]]]] = defaultdict(list)
            dirty_days: set[str] = set()
            new_max_ts_ms = last_ts_ms
            new_seen_ids_at_max: set[str] = set(last_seen_ids) if last_ts_ms > 0 else set()

            for msg in msgs:
                msg_ts_ms = parse_timestamp_ms(msg.get("timestamp"), msg.get("time"), default_tz=local_tz)
                if msg_ts_ms is None:
                    continue
                if last_ts_ms == 0 and msg_ts_ms < first_run_floor_ms:
                    continue
                clamped_ms, _ = clamp_timestamp_ms(msg_ts_ms, now)
                local_day = datetime.fromtimestamp(clamped_ms / 1000.0, tz=timezone.utc).astimezone(local_tz).strftime(
                    "%Y-%m-%d"
                )
                local_id_int = 0
                try:
                    local_id_int = int(msg.get("local_id") or 0)
                except (TypeError, ValueError):
                    local_id_int = 0
                local_id_str = str(local_id_int) if local_id_int else ""

                buckets[local_day].append((msg_ts_ms, local_id_int, msg))

                is_new = False
                if last_ts_ms == 0:
                    is_new = True
                elif msg_ts_ms > last_ts_ms:
                    is_new = True
                elif msg_ts_ms == last_ts_ms and local_id_str and local_id_str not in last_seen_ids:
                    is_new = True

                if is_new:
                    dirty_days.add(local_day)
                    delta_buckets[local_day].append((msg_ts_ms, local_id_int, msg))

                if msg_ts_ms > new_max_ts_ms:
                    new_max_ts_ms = msg_ts_ms
                    new_seen_ids_at_max = {local_id_str} if local_id_str else set()
                elif msg_ts_ms == new_max_ts_ms and local_id_str:
                    new_seen_ids_at_max.add(local_id_str)

            if not dirty_days:
                stats["chats_skipped_unchanged"] += 1
                continue

            for day_str in sorted(dirty_days):
                day_msgs = buckets.get(day_str)
                if not day_msgs:
                    continue
                rec, clamped_cnt = build_day_record(
                    meta,
                    day_str,
                    day_msgs,
                    local_tz=local_tz,
                    now_ms=now,
                    max_messages_per_day=int(cfg["max_messages_per_day"]),
                    delta_msgs=delta_buckets.get(day_str),
                )
                stats["future_clamped"] += clamped_cnt
                records.append(rec)

            # Update per-chat cursor cleanly (bounded seen_local_ids).
            chat_states[username] = {
                "last_ts_ms": new_max_ts_ms,
                "seen_local_ids": sorted(new_seen_ids_at_max)[-MAX_SEEN_IDS_PER_CHAT:],
                "tier": meta["tier"],
            }

    # Official account articles
    art_records, art_stats = collect_articles(cfg, state, local_tz=local_tz, now_ms=now)
    records.extend(art_records)
    stats.update(art_stats)
    stats["future_clamped"] += art_stats.get("future_clamped", 0)

    # Final safety verification: verify zero future records & count breakdowns.
    for rec in records:
        rec_ts_ms = parse_timestamp_ms(None, rec.get("ts"))
        if rec_ts_ms is not None and rec_ts_ms > now + FUTURE_TOLERANCE_MS:
            stats["future_records"] += 1
        stats["items_by_kind"][rec["kind"]] += 1
        stats["items_by_sensitivity"][rec["sensitivity"]] += 1
        stats["items_by_domain"][rec["domain"]] += 1
    stats["items_emitted"] = len(records)
    stats["items_by_kind"] = dict(stats["items_by_kind"])
    stats["items_by_sensitivity"] = dict(stats["items_by_sensitivity"])
    stats["items_by_domain"] = dict(stats["items_by_domain"])
    return records, stats


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Read-only 0-token macOS WeChat collector plugin for ut sources sync."
    )
    parser.add_argument(
        "--config",
        default="",
        help="Path to wechat-sources.yaml (default: $UT_HOME/config/wechat-sources.yaml)",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Read-only dry run: emit NDJSON to stdout and summary to stderr without writing cursor or lock files.",
    )
    parser.add_argument(
        "--strict",
        action="store_true",
        help="Exit non-zero if config is missing or wx fails (default: fault-tolerant exit 0 with stderr warning).",
    )
    args = parser.parse_args(argv)

    cfg, cfg_path, cfg_err = load_config(dict(os.environ), config_override=args.config or None)
    if cfg is None:
        _warn("config_unavailable", cfg_err or f"missing config {cfg_path}")
        return 1 if args.strict else 0

    lock_fh = None
    if not args.dry_run:
        try:
            lock_fh = acquire_lock(cfg["lock_file"])
        except OSError as exc:
            _warn("lock_error", f"cannot acquire lock {cfg['lock_file']}: {exc}")
            return 1 if args.strict else 0
        if lock_fh is None:
            _warn("already_running", f"another {PLUGIN_NAME} instance holds {cfg['lock_file']}; skipping")
            return 0

    try:
        state = load_state(cfg["state_file"])
        try:
            records, stats = collect(cfg, state)
        except WxUnavailable:
            return 2

        # Attach opaque cursor token on the last item so `ut-hub` records sync progress.
        cursor_token = ms_to_iso(int(datetime.now(timezone.utc).timestamp() * 1000))
        for idx, rec in enumerate(records):
            if idx == len(records) - 1:
                rec = {**rec, "cursor": cursor_token}
            sys.stdout.write(json.dumps(rec, ensure_ascii=False) + "\n")
        sys.stdout.flush()

        if not args.dry_run:
            save_state(cfg["state_file"], state)
        else:
            _info("dry_run_summary", "completed read-only dry-run (cursor untouched)", stats=stats)
        return 0
    finally:
        if lock_fh is not None:
            try:
                fcntl.flock(lock_fh.fileno(), fcntl.LOCK_UN)
            except OSError:
                pass
            lock_fh.close()


if __name__ == "__main__":
    raise SystemExit(main())
