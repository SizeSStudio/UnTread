#!/usr/bin/env python3
"""Read-only Feishu `auth=user` IM incremental collector for `ut sources sync --only plugins`.

Design guarantees:
- Strictly read-only: only invokes `lark-cli im +chat-list --as user` and
  `lark-cli im +chat-messages-list --as user`. Never sends or mutates anything in Feishu.
- Hard privacy isolation: every 1:1 P2P message (`chat_type == "p2p"`) is hardcoded to
  `sensitivity = "private_self"` (cannot be overridden by env or config), so
  `ut kb mcp --scope work_only` physically isolates owner DMs.
- Whitelisted or recently active non-bot work groups are tagged `sensitivity = "standard"`
  with full `chat_id`, `chat_type`, `sender_id`, `sender_name`, and `message_id`.
- Group discovery uses bounded `+chat-list` pagination, with priority chat IDs always polled
  and excluded chat IDs never polled.
- Idempotent incremental cursor stored under `$UT_HOME/state/feishu-user-im-cursor.json`
  (or `FEISHU_USER_IM_STATE_FILE`) with bounded `seen_ids` per chat.
- Fault-tolerant: missing `lark-cli` or per-chat permission errors log warnings to stderr
  and never crash the remaining chats in the batch.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timedelta, timezone, tzinfo
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from typing import Any
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

MAX_SEEN_IDS_PER_CHAT = 200
MAX_TITLE_CHARS = 160
MAX_SUMMARY_CHARS = 240
MAX_BODY_CHARS = 12000
CLOCK_SKEW_OVERLAP_MS = 5000
FUTURE_CURSOR_TOLERANCE_MS = 60_000
NAIVE_DT_FORMATS: tuple[str, ...] = (
    "%Y-%m-%d %H:%M",
    "%Y-%m-%d %H:%M:%S",
    "%Y-%m-%d %H:%M:%S.%f",
    "%Y/%m/%d %H:%M",
    "%Y/%m/%d %H:%M:%S",
    "%Y-%m-%dT%H:%M",
    "%Y-%m-%dT%H:%M:%S",
)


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


def _parse_csv(raw: str | None) -> list[str]:
    if not raw:
        return []
    return [part.strip() for part in raw.split(",") if part.strip()]


def _clip(text: str, max_chars: int) -> str:
    cleaned = " ".join(text.split())
    if len(cleaned) <= max_chars:
        return cleaned
    return cleaned[: max(0, max_chars - 1)] + "…"


def _warn(msg: str) -> None:
    sys.stderr.write(f"[feishu-user-im] WARN: {msg}\n")
    sys.stderr.flush()


def resolve_local_tz(tz_name: str | None = None) -> tzinfo:
    """Resolves the timezone used for naive timestamps (no explicit offset):
    `tz_name` / `FEISHU_IM_TZ` (e.g. `Asia/Shanghai`) if provided, otherwise host local timezone.
    """
    name = (tz_name if tz_name is not None else os.environ.get("FEISHU_IM_TZ", "")).strip()
    if name:
        try:
            return ZoneInfo(name)
        except (ZoneInfoNotFoundError, ValueError, KeyError) as exc:
            _warn(f"invalid FEISHU_IM_TZ={name!r}, falling back to system local tz: {exc}")
    return datetime.now().astimezone().tzinfo or timezone.utc


def _parse_datetime_string(raw: str) -> datetime | None:
    s = raw.strip()
    if not s:
        return None
    iso = s[:-1] + "+00:00" if s.endswith(("Z", "z")) else s
    try:
        return datetime.fromisoformat(iso)
    except ValueError:
        pass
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
        # Naive strings returned by `lark-cli` (e.g. "2026-12-21 12:09") are in local time,
        # never UTC; attach local tz (or FEISHU_IM_TZ) before converting to UTC epoch ms.
        dt = dt.replace(tzinfo=default_tz or resolve_local_tz())
    return int(dt.astimezone(timezone.utc).timestamp() * 1000)


def ms_to_iso(ts_ms: int) -> str:
    return (
        datetime.fromtimestamp(ts_ms / 1000.0, tz=timezone.utc)
        .isoformat(timespec="seconds")
        .replace("+00:00", "Z")
    )


def load_config(script_path: Path, env: dict[str, str]) -> dict[str, Any]:
    cfg: dict[str, Any] = {}
    cfg_path_raw = env.get("FEISHU_USER_IM_CONFIG", "").strip()
    candidate = Path(cfg_path_raw) if cfg_path_raw else script_path.with_name("feishu-user-im.json")
    if candidate.is_file():
        try:
            loaded = json.loads(candidate.read_text(encoding="utf-8"))
            if isinstance(loaded, dict):
                cfg.update(loaded)
        except (OSError, json.JSONDecodeError) as exc:
            _warn(f"failed to load config {candidate}: {exc}")

    ut_home = env.get("UT_HOME", "").strip()
    default_state_dir = (
        Path(ut_home) / "state"
        if ut_home
        else Path.home() / ".local" / "state" / "ut-rs"
    )
    state_dir = Path(env.get("FEISHU_USER_IM_STATE_DIR", "").strip() or cfg.get("state_dir") or default_state_dir)
    state_file = Path(
        env.get("FEISHU_USER_IM_STATE_FILE", "").strip()
        or cfg.get("state_file")
        or (state_dir / "feishu-user-im-cursor.json")
    )

    group_whitelist = list(cfg.get("group_whitelist") or [])
    env_wl = _parse_csv(env.get("FEISHU_USER_IM_GROUP_WHITELIST"))
    if env_wl:
        group_whitelist = env_wl

    exclude_chats = set(cfg.get("exclude_chat_ids") or []) | set(cfg.get("bot_chat_ids") or [])
    exclude_chats.update(_parse_csv(env.get("FEISHU_USER_IM_EXCLUDE_CHAT_IDS")))
    exclude_chats.update(_parse_csv(env.get("FEISHU_USER_IM_EXCLUDE_CHATS")))
    exclude_chats.update(_parse_csv(env.get("FEISHU_USER_IM_BOT_CHATS")))

    priority_chats = list(cfg.get("priority_chat_ids") or [])
    env_priority = _parse_csv(env.get("FEISHU_USER_IM_PRIORITY_CHAT_IDS"))
    if env_priority:
        priority_chats = env_priority

    return {
        "lark_cli_bin": env.get("LARK_CLI_BIN", "").strip() or str(cfg.get("lark_cli_bin") or "lark-cli"),
        "lark_cli_home": env.get("LARK_CLI_HOME", "").strip() or str(cfg.get("lark_cli_home") or ""),
        "state_file": state_file,
        "include_p2p": _parse_bool(env.get("FEISHU_USER_IM_INCLUDE_P2P"), bool(cfg.get("include_p2p", True))),
        "include_groups": _parse_bool(env.get("FEISHU_USER_IM_INCLUDE_GROUPS"), bool(cfg.get("include_groups", True))),
        "exclude_muted": _parse_bool(env.get("FEISHU_USER_IM_EXCLUDE_MUTED"), bool(cfg.get("exclude_muted", True))),
        "group_whitelist": [str(x).strip() for x in group_whitelist if str(x).strip()],
        "exclude_chat_ids": {str(x).strip() for x in exclude_chats if str(x).strip()},
        "priority_chat_ids": [str(x).strip() for x in priority_chats if str(x).strip()],
        "max_p2p": _parse_int(env.get("FEISHU_USER_IM_MAX_P2P"), int(cfg.get("max_p2p", 30)), 1, 100),
        "max_groups": _parse_int(env.get("FEISHU_USER_IM_MAX_GROUPS"), int(cfg.get("max_groups", 100)), 1, 500),
        "page_size": _parse_int(env.get("FEISHU_USER_IM_PAGE_SIZE"), int(cfg.get("page_size", 50)), 1, 50),
        "chat_page_size": _parse_int(
            env.get("FEISHU_USER_IM_CHAT_PAGE_SIZE"), int(cfg.get("chat_page_size", 50)), 1, 50
        ),
        "max_group_pages": _parse_int(
            env.get("FEISHU_USER_IM_MAX_GROUP_PAGES"), int(cfg.get("max_group_pages", 4)), 1, 20
        ),
        "max_message_pages": _parse_int(
            env.get("FEISHU_USER_IM_MAX_MESSAGE_PAGES"), int(cfg.get("max_message_pages", 5)), 1, 20
        ),
        "lookback_hours": _parse_int(
            env.get("FEISHU_USER_IM_LOOKBACK_HOURS"), int(cfg.get("lookback_hours", 24)), 1, 24 * 30
        ),
        "timeout_secs": _parse_int(
            env.get("FEISHU_USER_IM_TIMEOUT_SECS"), int(cfg.get("timeout_secs", 20)), 2, 120
        ),
        "sync_timeout_secs": _parse_int(
            env.get("FEISHU_USER_IM_SYNC_TIMEOUT_SECS"), int(cfg.get("sync_timeout_secs", 105)), 5, 300
        ),
        "tz_name": env.get("FEISHU_IM_TZ", "").strip() or str(cfg.get("tz") or "").strip(),
    }


def load_state(path: Path) -> dict[str, Any]:
    if not path.is_file():
        return {"version": 1, "chats": {}}
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(data, dict) and isinstance(data.get("chats"), dict):
            return data
    except (OSError, json.JSONDecodeError) as exc:
        _warn(f"corrupt state file {path}, starting fresh: {exc}")
    return {"version": 1, "chats": {}}


def save_state(path: Path, state: dict[str, Any]) -> None:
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
    cfg: dict[str, Any], args: list[str], *, deadline: float | None = None
) -> tuple[dict[str, Any] | None, str | None]:
    cmd = [cfg["lark_cli_bin"], *args]
    child_env = {
        k: v
        for k, v in os.environ.items()
        if k in {"PATH", "HOME", "LANG", "LC_ALL", "TMPDIR", "HTTPS_PROXY", "HTTP_PROXY", "NO_PROXY"}
    }
    if cfg["lark_cli_home"]:
        child_env["HOME"] = cfg["lark_cli_home"]
    timeout_secs = float(cfg["timeout_secs"])
    if deadline is not None:
        remaining_secs = deadline - time.monotonic()
        if remaining_secs <= 0:
            return None, "sync deadline reached"
        timeout_secs = min(timeout_secs, remaining_secs)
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
        return None, f"timed out after {cfg['timeout_secs']}s running {' '.join(args[:3])}"
    except OSError as exc:
        return None, f"spawn failed: {exc}"

    if proc.returncode != 0:
        err = (proc.stderr or proc.stdout or "").strip()
        return None, f"exit {proc.returncode}: {_clip(err, 220)}"

    raw = proc.stdout.strip()
    if not raw:
        return {}, None
    try:
        parsed = json.loads(raw)
        return (parsed if isinstance(parsed, dict) else {"items": parsed}), None
    except json.JSONDecodeError as exc:
        return None, f"invalid JSON from lark-cli: {exc}"


def _extract_chats(payload: dict[str, Any]) -> list[dict[str, Any]]:
    data = payload.get("data") if isinstance(payload.get("data"), dict) else payload
    for key in ("chats", "items"):
        val = data.get(key)
        if isinstance(val, list):
            return [x for x in val if isinstance(x, dict)]
    return []


def _extract_messages(payload: dict[str, Any]) -> list[dict[str, Any]]:
    data = payload.get("data") if isinstance(payload.get("data"), dict) else payload
    for key in ("messages", "items"):
        val = data.get(key)
        if isinstance(val, list):
            return [x for x in val if isinstance(x, dict)]
    return []


def _extract_page(payload: dict[str, Any]) -> tuple[bool, str]:
    data = payload.get("data") if isinstance(payload.get("data"), dict) else payload
    has_more = bool(data.get("has_more"))
    page_token = str(data.get("page_token") or data.get("next_page_token") or "").strip()
    return has_more, page_token


def _extract_sender(msg: dict[str, Any]) -> tuple[str, str]:
    sender = msg.get("sender")
    sender_id = ""
    sender_name = ""
    if isinstance(sender, dict):
        sid = sender.get("id") or sender.get("open_id") or sender.get("user_id")
        if isinstance(sid, dict):
            sid = sid.get("open_id") or sid.get("user_id") or sid.get("union_id")
        if not sid and isinstance(sender.get("sender_id"), dict):
            sid = (
                sender["sender_id"].get("open_id")
                or sender["sender_id"].get("user_id")
                or sender["sender_id"].get("union_id")
            )
        sender_id = str(sid or "").strip()
        sender_name = str(sender.get("name") or sender.get("sender_name") or "").strip()
    elif isinstance(sender, str):
        sender_id = sender.strip()
    if not sender_id:
        sender_id = str(msg.get("sender_id") or "").strip()
    if not sender_name:
        sender_name = str(msg.get("sender_name") or "").strip()
    return sender_id, sender_name


def _extract_content_text(msg: dict[str, Any]) -> str:
    content = msg.get("content")
    if content is None and isinstance(msg.get("body"), dict):
        content = msg["body"].get("content")
    if isinstance(content, dict):
        if isinstance(content.get("text"), str):
            return content["text"].strip()
        return json.dumps(content, ensure_ascii=False)
    if not isinstance(content, str):
        return ""
    stripped = content.strip()
    if stripped.startswith("{") and stripped.endswith("}"):
        try:
            decoded = json.loads(stripped)
            if isinstance(decoded, dict) and isinstance(decoded.get("text"), str):
                return decoded["text"].strip()
        except json.JSONDecodeError:
            pass
    return stripped


def _list_chats(
    cfg: dict[str, Any],
    *,
    chat_type: str,
    page_size: int,
    max_pages: int,
    exclude_muted: bool,
    deadline: float | None,
) -> tuple[list[dict[str, Any]], str | None]:
    listed: list[dict[str, Any]] = []
    page_token = ""
    seen_tokens: set[str] = set()

    for _ in range(max_pages):
        args = [
            "im",
            "+chat-list",
            "--as",
            "user",
            "--types",
            chat_type,
            "--sort",
            "active_time",
            "--page-size",
            str(page_size),
            "--format",
            "json",
        ]
        if exclude_muted:
            args.append("--exclude-muted")
        if page_token:
            args.extend(["--page-token", page_token])

        payload, err = run_lark_json(cfg, args, deadline=deadline)
        if err:
            return listed, err
        listed.extend(_extract_chats(payload or {}))
        has_more, next_token = _extract_page(payload or {})
        if not has_more or not next_token or next_token in seen_tokens:
            break
        seen_tokens.add(next_token)
        page_token = next_token

    return listed, None


def discover_chats(cfg: dict[str, Any], *, deadline: float | None = None) -> list[dict[str, str]]:
    """Returns normalized list of `{chat_id, chat_type, name}` targets."""
    targets: list[dict[str, str]] = []
    seen_ids: set[str] = set()
    excluded = cfg["exclude_chat_ids"]

    if cfg["include_p2p"]:
        listed_p2p, err = _list_chats(
            cfg,
            chat_type="p2p",
            page_size=cfg["max_p2p"],
            max_pages=1,
            exclude_muted=cfg["exclude_muted"],
            deadline=deadline,
        )
        if err:
            _warn(f"p2p chat-list failed: {err}")
        else:
            for chat in listed_p2p[: cfg["max_p2p"]]:
                cid = str(chat.get("chat_id") or "").strip()
                if not cid or cid in excluded or cid in seen_ids:
                    continue
                if str(chat.get("chat_status") or "normal") not in {"", "normal"}:
                    continue
                seen_ids.add(cid)
                targets.append(
                    {
                        "chat_id": cid,
                        "chat_type": "p2p",
                        "name": str(chat.get("name") or cid).strip(),
                    }
                )

    if cfg["include_groups"]:
        whitelist: list[str] = cfg["group_whitelist"]
        priority: list[str] = cfg["priority_chat_ids"]
        known_names: dict[str, str] = {}
        listed_groups, err = _list_chats(
            cfg,
            chat_type="group",
            page_size=cfg["chat_page_size"],
            max_pages=cfg["max_group_pages"],
            exclude_muted=cfg["exclude_muted"] and not whitelist,
            deadline=deadline,
        )
        if err:
            _warn(f"group chat-list failed: {err}")
        for chat in listed_groups:
            cid = str(chat.get("chat_id") or "").strip()
            if cid:
                known_names[cid] = str(chat.get("name") or cid).strip()

        requested_groups: list[str] = []
        for cid in [*priority, *whitelist]:
            normalized = str(cid).strip()
            if normalized and normalized not in requested_groups:
                requested_groups.append(normalized)

        for cid in requested_groups:
            if cid in excluded or cid in seen_ids:
                continue
            seen_ids.add(cid)
            targets.append(
                {
                    "chat_id": cid,
                    "chat_type": "group",
                    "name": known_names.get(cid, cid),
                }
            )

        added_groups = 0
        for chat in listed_groups:
            if added_groups >= cfg["max_groups"]:
                break
            cid = str(chat.get("chat_id") or "").strip()
            if not cid or cid in excluded or cid in seen_ids:
                continue
            if str(chat.get("chat_status") or "normal") not in {"", "normal"}:
                continue
            if str(chat.get("chat_mode") or "").lower() == "p2p":
                continue
            seen_ids.add(cid)
            added_groups += 1
            targets.append(
                {
                    "chat_id": cid,
                    "chat_type": "group",
                    "name": str(chat.get("name") or cid).strip(),
                }
            )

    return targets


def build_plugin_record(
    chat: dict[str, str],
    msg: dict[str, Any],
    ts_ms: int,
    cursor_token: str,
) -> dict[str, Any] | None:
    if msg.get("deleted") is True:
        return None
    msg_type = str(msg.get("msg_type") or "text").strip().lower()
    if msg_type == "system":
        return None
    message_id = str(msg.get("message_id") or "").strip()
    if not message_id:
        return None

    text = _extract_content_text(msg)
    if not text:
        return None
    if len(text) > MAX_BODY_CHARS:
        text = text[: MAX_BODY_CHARS - 1] + "…"

    chat_id = chat["chat_id"]
    chat_type = "p2p" if chat["chat_type"] == "p2p" else "group"
    chat_name = chat["name"] or chat_id
    sender_id, sender_name = _extract_sender(msg)
    display_sender = sender_name or sender_id or "unknown"
    ts_iso = ms_to_iso(ts_ms)

    # Hard security invariant: 1:1 P2P is ALWAYS `private_self` (never visible to `work_only`).
    if chat_type == "p2p":
        kind = "feishu_dm"
        sensitivity = "private_self"
        title = _clip(f"[私聊] {chat_name} · {display_sender}: {text}", MAX_TITLE_CHARS)
        project_hint = None
    else:
        kind = "feishu_chat"
        sensitivity = "standard"
        title = _clip(f"[{chat_name}] {display_sender}: {text}", MAX_TITLE_CHARS)
        project_hint = chat_name

    summary = _clip(f"{display_sender}: {text}", MAX_SUMMARY_CHARS)
    body_lines = [
        f"Chat: {chat_name} ({chat_id})",
        f"Type: {chat_type}",
        f"Sender: {display_sender}" + (f" ({sender_id})" if sender_id and sender_id != display_sender else ""),
        f"Message-ID: {message_id}",
        f"Time: {ts_iso}",
        "",
        text,
    ]
    record: dict[str, Any] = {
        "id": f"{chat_id}:{message_id}",
        "kind": kind,
        "title": title,
        "summary": summary,
        "body": "\n".join(body_lines),
        "ts": ts_iso,
        "sensitivity": sensitivity,
        "chat_id": chat_id,
        "chat_type": chat_type,
        "sender_id": sender_id,
        "sender_name": sender_name or display_sender,
        "message_id": message_id,
        "emit_project_event": False,
        "cursor": cursor_token,
    }
    if project_hint:
        record["project_hint"] = project_hint
    return record


def collect(
    cfg: dict[str, Any],
    *,
    now_ms: int | None = None,
    dry_run: bool = False,
) -> list[dict[str, Any]]:
    now = now_ms if now_ms is not None else int(datetime.now(timezone.utc).timestamp() * 1000)
    local_tz = resolve_local_tz(cfg.get("tz_name") or None)
    state = load_state(cfg["state_file"])
    chat_cursors: dict[str, Any] = state.setdefault("chats", {})
    deadline = time.monotonic() + cfg["sync_timeout_secs"]
    targets = discover_chats(cfg, deadline=deadline)
    if not targets:
        return []

    emitted: list[dict[str, Any]] = []
    max_seen_ts = 0
    state_dirty = False

    for chat in targets:
        if time.monotonic() >= deadline:
            _warn("sync deadline reached; remaining chats skipped")
            break
        cid = chat["chat_id"]
        entry = chat_cursors.get(cid) if isinstance(chat_cursors.get(cid), dict) else {}
        last_ts_ms = int(entry.get("last_ts_ms") or 0)
        seen_ids_list = [str(x) for x in (entry.get("seen_ids") or []) if str(x)]
        seen_ids = set(seen_ids_list)

        # Heal cursors poisoned by future timestamps (e.g. from earlier naive-as-UTC runs)
        # while keeping `seen_ids` intact so already-ingested messages are not re-emitted.
        cursor_healed = False
        if last_ts_ms > now + FUTURE_CURSOR_TOLERANCE_MS:
            _warn(
                f"chat {cid} cursor last_ts_ms ({ms_to_iso(last_ts_ms)}) is in the future; "
                "resetting watermark to lookback window (seen_ids preserved)"
            )
            last_ts_ms = 0
            cursor_healed = True

        if last_ts_ms > 0:
            start_ms = max(0, last_ts_ms - CLOCK_SKEW_OVERLAP_MS)
        else:
            start_ms = int(
                (datetime.fromtimestamp(now / 1000.0, tz=timezone.utc) - timedelta(hours=cfg["lookback_hours"]))
                .timestamp()
                * 1000
            )

        messages: list[dict[str, Any]] = []
        page_token = ""
        seen_page_tokens: set[str] = set()
        message_err: str | None = None
        for _ in range(cfg["max_message_pages"]):
            args = [
                "im",
                "+chat-messages-list",
                "--as",
                "user",
                "--chat-id",
                cid,
                "--start",
                ms_to_iso(start_ms),
                "--order",
                "asc",
                "--page-size",
                str(cfg["page_size"]),
                "--no-reactions",
                "--format",
                "json",
            ]
            if page_token:
                args.extend(["--page-token", page_token])
            payload, err = run_lark_json(cfg, args, deadline=deadline)
            if err:
                message_err = err
                break
            messages.extend(_extract_messages(payload or {}))
            has_more, next_token = _extract_page(payload or {})
            if not has_more or not next_token or next_token in seen_page_tokens:
                break
            seen_page_tokens.add(next_token)
            page_token = next_token

        if message_err:
            _warn(f"chat {cid} ({chat['chat_type']}) message page stopped: {message_err}")
        if not messages and message_err:
            continue
        new_last_ts = last_ts_ms
        new_seen = list(seen_ids_list)

        for msg in messages:
            mid = str(msg.get("message_id") or "").strip()
            if not mid or mid in seen_ids:
                continue
            ts_ms = (
                parse_timestamp_ms(msg.get("create_time"), default_tz=local_tz)
                or parse_timestamp_ms(msg.get("update_time"), default_tz=local_tz)
                or now
            )
            if last_ts_ms > 0 and ts_ms < last_ts_ms:
                continue
            max_seen_ts = max(max_seen_ts, ts_ms)
            rec = build_plugin_record(chat, msg, ts_ms, str(max_seen_ts))
            seen_ids.add(mid)
            new_seen.append(mid)
            if ts_ms > new_last_ts:
                new_last_ts = ts_ms
            if rec is not None:
                emitted.append(rec)

        if cursor_healed or new_last_ts != last_ts_ms or len(new_seen) != len(seen_ids_list):
            chat_cursors[cid] = {
                "last_ts_ms": new_last_ts,
                "seen_ids": new_seen[-MAX_SEEN_IDS_PER_CHAT:],
                "chat_type": chat["chat_type"],
            }
            state_dirty = True

    if state_dirty and not dry_run:
        state["updated_at"] = ms_to_iso(now)
        try:
            save_state(cfg["state_file"], state)
        except OSError as exc:
            _warn(f"failed to save cursor state {cfg['state_file']}: {exc}")

    return emitted


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Read-only Feishu user IM NDJSON plugin for UnTread.")
    parser.add_argument("--dry-run", action="store_true", help="Do not persist updated cursor state.")
    args = parser.parse_args(argv)

    cfg = load_config(Path(__file__).resolve(), dict(os.environ))
    records = collect(cfg, dry_run=args.dry_run)
    for rec in records:
        sys.stdout.write(json.dumps(rec, ensure_ascii=False) + "\n")
    sys.stdout.flush()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
