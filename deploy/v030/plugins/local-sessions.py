#!/usr/bin/env python3
"""Read-only incremental collector for local AI coding/agent sessions (Orca, Antigravity,
Claude Code, Codex, Alma) following the `ut sources` NDJSON plugin protocol.

Design guarantees:
- Strictly read-only on session directories; every scan path can be overridden via environment
  variables for isolated testing.
- Incremental cursor stored under `$UT_HOME/state/local-sessions-cursor.json` (or
  `LOCAL_SESSIONS_STATE_FILE`) keyed by file path `(mtime_ns, size)`, skipping unchanged files
  without re-parsing.
- Privacy-first default: emits `sensitivity = "private_self"` by default so private owner AI
  conversations never leak to `AccessScope::WorkOnly`. Projects explicitly listed in
  `LOCAL_SESSIONS_WORK_PROJECTS` or config `project_rules` can opt into `"standard"`.
- Alma threads come from its SQLite store (`chat_threads.db`, opened `mode=ro`), cursored per thread
  by `(updated_at, message count)`; incognito/cron threads and cron/dispatch/recovery turns are
  automation echoes and never emitted.
- Infers a meaningful `project_hint` from workspace `cwd` / repo directory / explicit rules so
  sessions route to their project instead of falling into `study:personal` or generic buckets.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone, tzinfo
import json
import os
from pathlib import Path
import re
import sqlite3
import sys
import time
from typing import Any
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

MAX_TITLE_CHARS = 140
MAX_SUMMARY_CHARS = 240
MAX_TURN_CHARS = 800
MAX_BODY_CHARS = 12000
MAX_TURNS_KEPT = 10

NOISE_PATH_MARKERS = (
    "probe-cwd",
    "claude-title",
    "t3-caches",
    "private-var-folders",
    "private-tmp",
    "/tmp/",
    "/var/folders/",
    "scratchpad",
)

AUTOMATION_ECHO_PREFIXES: tuple[str, ...] = (
    "[Orca sent this automation run",
    "──── From: FEISHU-ORCA-BRIDGE",
    "──── From: ORCA_SESSION_ID:",
    "[Orca: you are in your first run",
    "[Orca: your other chats active",
    "[Orca: Item ",
    "Tidy-up: tidy your memory",
    "You are working inside Orca, a multi-agent IDE. You are a dispatched worker.",
    "[T3 Code: the agent in T3 thread",
    "<task-notification",
    "<system-reminder",
    "[Background run rules",
    "# Goal Task:",
    "Reply with OK.",
)

# Alma marks non-human user turns via `metadata.source`; only `app` (typed by a person) is kept.
ALMA_AUTOMATION_SOURCES = {"cron", "dispatch", "recovery"}
# Alma auto-creates per-chat scratch workspaces; their dir names are not project names.
ALMA_SCRATCH_MARKERS = ("/documents/alma/", "/application support/alma/workspaces/")

GENERIC_DIR_NAMES = {
    "",
    "/",
    "users",
    "home",
    "desktop",
    "documents",
    "downloads",
    "tmp",
    "temp",
    "var",
    "private",
    "workspaces",
    "worktrees",
    "repos",
    "projects",
    "code",
    "src",
    "dev",
    "orca",
    "chat-scratch",
    "agy-sessions",
    "brain",
    "sessions",
    "sizes-studio",
}

CONTAINER_DIR_NAMES = {"workspaces", "worktrees", "repos", "projects", "code", "src", "dev"}
WORKSPACE_RE = re.compile(r"Active Workspaces:\s*\n((?:\s*-\s+[^\n]+\n?)+)")
REPO_HINT_RE = re.compile(r"Command Working Directory:\s*([^\n]+)")


def _warn(msg: str) -> None:
    sys.stderr.write(f"[local-sessions] WARN: {msg}\n")
    sys.stderr.flush()


def _clip(text: str, max_chars: int) -> str:
    cleaned = " ".join(text.split())
    if len(cleaned) <= max_chars:
        return cleaned
    return cleaned[: max(0, max_chars - 1)] + "…"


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


NAIVE_DT_FORMATS: tuple[str, ...] = (
    "%Y-%m-%d %H:%M",
    "%Y-%m-%d %H:%M:%S",
    "%Y-%m-%d %H:%M:%S.%f",
    "%Y/%m/%d %H:%M",
    "%Y/%m/%d %H:%M:%S",
    "%Y-%m-%dT%H:%M",
    "%Y-%m-%dT%H:%M:%S",
)


def resolve_local_tz(tz_name: str | None = None) -> tzinfo:
    name = (
        tz_name
        if tz_name is not None
        else (os.environ.get("LOCAL_SESSIONS_TZ") or os.environ.get("FEISHU_IM_TZ") or "")
    ).strip()
    if name:
        try:
            return ZoneInfo(name)
        except (ZoneInfoNotFoundError, ValueError, KeyError) as exc:
            _warn(f"invalid timezone {name!r}, falling back to system local tz: {exc}")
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


def parse_ts_ms(raw: Any, *, default_tz: tzinfo | None = None) -> int | None:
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


def _is_noise_path(text: str) -> bool:
    low = text.lower()
    return any(marker in low for marker in NOISE_PATH_MARKERS)


def is_automation_echo_text(text: str) -> bool:
    """Returns True for Orca/bridge/subagent automation echoes that should not pollute KB."""
    s = (text or "").lstrip()
    if not s:
        return False
    return any(s.startswith(prefix) for prefix in AUTOMATION_ECHO_PREFIXES)


def is_automation_echo_session(parsed: dict[str, Any]) -> bool:
    """Detects automated Orca/bridge/dispatched-worker/subagent echo sessions while keeping human chats."""
    turns: list[tuple[str, str]] = parsed.get("turns") or []
    user_turns = [t for role, t in turns if role == "user" and t.strip()]
    if not user_turns:
        # Assistant-only subagent logs with zero human USER_INPUT turns are internal echoes.
        return True
    if is_automation_echo_text(user_turns[0]):
        return True
    custom_title = str(parsed.get("custom_title") or "").strip()
    if custom_title and is_automation_echo_text(custom_title):
        return True
    return False


def _extract_content_text(content: Any) -> str:
    if isinstance(content, str):
        return content.strip()
    if isinstance(content, list):
        parts: list[str] = []
        for block in content:
            if isinstance(block, str):
                s = block.strip()
                if s:
                    parts.append(s)
            elif isinstance(block, dict):
                btype = str(block.get("type") or "").lower()
                if btype in {"tool_use", "tool_result", "thinking", "reasoning", "image"}:
                    continue
                txt = block.get("text")
                if isinstance(txt, str) and txt.strip():
                    parts.append(txt.strip())
        return "\n".join(parts).strip()
    if isinstance(content, dict):
        txt = content.get("text")
        if isinstance(txt, str):
            return txt.strip()
    return ""


def _strip_system_wrapper(text: str) -> str:
    # Extract inner <USER_REQUEST> when present in Antigravity/Orca transcripts.
    m = re.search(r"<USER_REQUEST>\s*(.*?)\s*</USER_REQUEST>", text, flags=re.DOTALL)
    if m:
        return m.group(1).strip()
    return text.strip()


def _clean_turn_text(text: str) -> str:
    """Strips synthetic notification/reminder/memory wrappers across all local session tools."""
    txt = _strip_system_wrapper(text)
    txt = re.sub(r"<task-notification\b[\s\S]*?</task-notification>", "", txt)
    txt = re.sub(r"<system-reminder\b[\s\S]*?</system-reminder>", "", txt)
    txt = re.sub(r"<pasted_content\b[\s\S]*?</pasted_content>", "[omitted: pasted_content]", txt)
    txt = re.sub(r"## Relevant Memories[\s\S]*?the other context stores you can search\.", "", txt)
    txt = txt.strip()
    if not txt or is_automation_echo_text(txt):
        return ""
    return txt


def infer_project_hint(
    cwd: str | None,
    fallback_dir: str | None,
    rules: list[dict[str, Any]],
) -> tuple[str | None, str | None]:
    """Returns `(project_hint, rule_sensitivity)` from explicit rules or workspace path structure."""
    haystack = " ".join(x for x in (cwd or "", fallback_dir or "") if x).strip()
    hay_low = haystack.lower()

    for rule in rules:
        if not isinstance(rule, dict):
            continue
        pattern = str(rule.get("match") or "").strip()
        if not pattern:
            continue
        if pattern.lower() in hay_low:
            hint = str(rule.get("project_hint") or "").strip() or None
            sens = str(rule.get("sensitivity") or "").strip().lower() or None
            if sens not in {"private_self", "standard", "public_work"}:
                sens = None
            return hint, sens

    if cwd:
        parts = [p for p in Path(cwd).parts if p not in {"/", "\\"}]
        # Look for `<container>/<repo_name>` first (e.g. `workspaces/SStudioBot/branch` -> `SStudioBot`).
        for idx, seg in enumerate(parts):
            if seg.lower() in CONTAINER_DIR_NAMES and idx + 1 < len(parts):
                cand = parts[idx + 1]
                if cand.lower() not in GENERIC_DIR_NAMES:
                    return cand, None
        # Otherwise take the deepest non-generic segment.
        for seg in reversed(parts):
            if seg.lower() not in GENERIC_DIR_NAMES and not seg.startswith("."):
                return seg, None

    if fallback_dir:
        # Decode Claude project directory slugs like `-Users-me-workspaces-SStudioBot-branch`.
        tokens = [t for t in re.split(r"[-/\\]+", fallback_dir) if t]
        for idx, tok in enumerate(tokens):
            if tok.lower() in CONTAINER_DIR_NAMES and idx + 1 < len(tokens):
                cand = tokens[idx + 1]
                if cand.lower() not in GENERIC_DIR_NAMES:
                    return cand, None
    return None, None


def resolve_sensitivity(
    project_hint: str | None,
    rule_sensitivity: str | None,
    work_projects: set[str],
    default_sensitivity: str = "private_self",
) -> str:
    if rule_sensitivity in {"private_self", "standard", "public_work"}:
        return rule_sensitivity
    if project_hint and project_hint.strip().lower() in work_projects:
        return "standard"
    return default_sensitivity if default_sensitivity in {"private_self", "standard", "public_work"} else "private_self"


def parse_claude_session(path: Path) -> dict[str, Any] | None:
    if _is_noise_path(path.parent.name):
        return None
    cwd = ""
    branch = ""
    session_id = path.stem
    turns: list[tuple[str, str]] = []
    latest_ts_ms: int | None = None
    custom_title = ""

    title_file = path.with_suffix("") / "custom-title.json"
    if title_file.is_file():
        try:
            td = json.loads(title_file.read_text(encoding="utf-8", errors="replace"))
            if isinstance(td, dict):
                custom_title = str(td.get("customTitle") or td.get("title") or "").strip()
        except (OSError, json.JSONDecodeError):
            pass

    try:
        with path.open("r", encoding="utf-8", errors="replace") as fh:
            for raw_line in fh:
                line = raw_line.strip()
                if not line:
                    continue
                try:
                    obj = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if not isinstance(obj, dict):
                    continue
                if not cwd and isinstance(obj.get("cwd"), str) and obj["cwd"].strip():
                    cwd = obj["cwd"].strip()
                if not branch and isinstance(obj.get("gitBranch"), str) and obj["gitBranch"].strip():
                    branch = obj["gitBranch"].strip()
                if isinstance(obj.get("sessionId"), str) and obj["sessionId"].strip():
                    session_id = obj["sessionId"].strip()
                ts_ms = parse_ts_ms(obj.get("timestamp") or obj.get("sentAtMs"))
                if ts_ms is not None:
                    latest_ts_ms = max(latest_ts_ms or 0, ts_ms)

                etype = str(obj.get("type") or "").lower()
                if etype == "summary" and isinstance(obj.get("summary"), str) and obj["summary"].strip():
                    custom_title = custom_title or obj["summary"].strip()
                elif etype in {"user", "assistant"}:
                    msg = obj.get("message")
                    if isinstance(msg, dict):
                        txt = _clean_turn_text(_extract_content_text(msg.get("content")))
                        if txt:
                            turns.append((etype, txt))
    except OSError as exc:
        _warn(f"failed reading claude session {path}: {exc}")
        return None

    if not turns:
        return None
    if cwd and _is_noise_path(cwd):
        return None

    return {
        "tool": "claude",
        "session_id": session_id,
        "cwd": cwd,
        "fallback_dir": path.parent.name,
        "branch": branch,
        "custom_title": custom_title,
        "turns": turns,
        "ts_ms": latest_ts_ms,
    }


def parse_codex_session(path: Path) -> dict[str, Any] | None:
    cwd = ""
    branch = ""
    session_id = path.stem
    turns: list[tuple[str, str]] = []
    latest_ts_ms: int | None = None

    try:
        with path.open("r", encoding="utf-8", errors="replace") as fh:
            for raw_line in fh:
                line = raw_line.strip()
                if not line:
                    continue
                try:
                    obj = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if not isinstance(obj, dict):
                    continue
                ts_ms = parse_ts_ms(obj.get("timestamp"))
                if ts_ms is not None:
                    latest_ts_ms = max(latest_ts_ms or 0, ts_ms)

                etype = str(obj.get("type") or "")
                payload = obj.get("payload") if isinstance(obj.get("payload"), dict) else {}
                if etype == "session_meta":
                    if isinstance(payload.get("cwd"), str) and payload["cwd"].strip():
                        cwd = payload["cwd"].strip()
                    sid = payload.get("session_id") or payload.get("id")
                    if isinstance(sid, str) and sid.strip():
                        session_id = sid.strip()
                    git = payload.get("git")
                    if isinstance(git, dict) and isinstance(git.get("branch"), str):
                        branch = git["branch"].strip()
                elif etype == "turn_context":
                    if not cwd and isinstance(payload.get("cwd"), str) and payload["cwd"].strip():
                        cwd = payload["cwd"].strip()
                elif etype == "response_item" and payload.get("type") == "message":
                    role = str(payload.get("role") or "").lower()
                    if role in {"user", "assistant"}:
                        txt = _clean_turn_text(_extract_content_text(payload.get("content")))
                        if txt:
                            turns.append((role, txt))
                elif etype == "event_msg":
                    ptype = str(payload.get("type") or "")
                    if ptype in {"user_message", "agent_message"}:
                        role = "user" if ptype == "user_message" else "assistant"
                        txt = _clean_turn_text(str(payload.get("message") or payload.get("text") or ""))
                        if txt:
                            turns.append((role, txt))
    except OSError as exc:
        _warn(f"failed reading codex session {path}: {exc}")
        return None

    if not turns:
        return None
    if cwd and _is_noise_path(cwd):
        return None

    return {
        "tool": "codex",
        "session_id": session_id,
        "cwd": cwd,
        "fallback_dir": "",
        "branch": branch,
        "custom_title": "",
        "turns": turns,
        "ts_ms": latest_ts_ms,
    }


def parse_antigravity_transcript(path: Path, tool: str) -> dict[str, Any] | None:
    # Path layout: .../brain/<conversation_id>/.system_generated/logs/transcript.jsonl
    try:
        conv_id = path.parents[2].name
    except IndexError:
        conv_id = path.parent.name

    cwd = ""
    turns: list[tuple[str, str]] = []
    latest_ts_ms: int | None = None

    try:
        with path.open("r", encoding="utf-8", errors="replace") as fh:
            for raw_line in fh:
                line = raw_line.strip()
                if not line:
                    continue
                try:
                    obj = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if not isinstance(obj, dict):
                    continue
                ts_ms = parse_ts_ms(obj.get("created_at") or obj.get("timestamp"))
                if ts_ms is not None:
                    latest_ts_ms = max(latest_ts_ms or 0, ts_ms)

                etype = str(obj.get("type") or "").upper()
                raw_content = str(obj.get("content") or "")
                if not cwd and raw_content:
                    m_cwd = REPO_HINT_RE.search(raw_content)
                    if m_cwd:
                        cwd = m_cwd.group(1).strip()
                    else:
                        m_ws = WORKSPACE_RE.search(raw_content)
                        if m_ws:
                            for ws_line in m_ws.group(1).splitlines():
                                cand = ws_line.strip().lstrip("-").strip()
                                if cand and "chat-scratch" not in cand:
                                    cwd = cand
                                    break
                if etype == "USER_INPUT":
                    txt = _clean_turn_text(raw_content)
                    if txt:
                        turns.append(("user", txt))
                elif etype == "PLANNER_RESPONSE":
                    txt = _clean_turn_text(raw_content)
                    if txt:
                        turns.append(("assistant", txt))
    except OSError as exc:
        _warn(f"failed reading {tool} transcript {path}: {exc}")
        return None

    if not turns:
        return None
    if cwd and _is_noise_path(cwd):
        return None

    return {
        "tool": tool,
        "session_id": conv_id,
        "cwd": cwd,
        "fallback_dir": "",
        "branch": "",
        "custom_title": "",
        "turns": turns,
        "ts_ms": latest_ts_ms,
    }


def _alma_part_text(parts: Any) -> str:
    if not isinstance(parts, list):
        return ""
    out = [
        str(p.get("text") or "").strip()
        for p in parts
        if isinstance(p, dict) and p.get("type") == "text" and str(p.get("text") or "").strip()
    ]
    return "\n".join(out).strip()


def list_alma_threads(db_path: Path, cutoff_epoch: float) -> list[dict[str, Any]]:
    """Lists non-incognito, non-cron Alma threads updated since cutoff (read-only)."""
    if not db_path.is_file():
        return []
    try:
        conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=5)
    except sqlite3.Error as exc:
        _warn(f"failed opening alma db {db_path}: {exc}")
        return []
    try:
        rows = conn.execute(
            """SELECT t.id, t.title, t.metadata, t.updated_at, COALESCE(t.is_incognito, 0), w.path,
                      (SELECT COUNT(*) FROM chat_messages m WHERE m.thread_id = t.id)
               FROM chat_threads t LEFT JOIN workspaces w ON w.id = t.workspace_id"""
        ).fetchall()
    except sqlite3.Error as exc:
        _warn(f"failed reading alma threads {db_path}: {exc}")
        return []
    finally:
        conn.close()
    threads: list[dict[str, Any]] = []
    for tid, title, meta_raw, updated_at, incognito, ws_path, n_msgs in rows:
        if incognito:
            continue
        try:
            meta = json.loads(meta_raw or "{}")
        except json.JSONDecodeError:
            meta = {}
        if not isinstance(meta, dict) or meta.get("isCron") or meta.get("cronFor") or meta.get("botLane"):
            continue
        if str(title or "").strip().startswith("Room lane ·"):
            continue
        ts_ms = parse_ts_ms(updated_at)
        if ts_ms is None or ts_ms / 1000 < cutoff_epoch:
            continue
        bot_dm = meta.get("botDm") if isinstance(meta.get("botDm"), dict) else {}
        bot_id = str(bot_dm.get("botId") or "")
        threads.append(
            {
                "id": str(tid),
                "title": str(title or "").strip(),
                "active_path": meta.get("activePath") if isinstance(meta.get("activePath"), list) else None,
                "updated_at": str(updated_at),
                "ts_ms": ts_ms,
                "workspace": str(ws_path or ""),
                "messages": int(n_msgs or 0),
                "bot_id": bot_id,
            }
        )
    threads.sort(key=lambda t: t["ts_ms"], reverse=True)
    return threads


def parse_alma_thread(db_path: Path, thread: dict[str, Any]) -> dict[str, Any] | None:
    try:
        conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=5)
        try:
            rows = conn.execute(
                "SELECT id, message, metadata, timestamp FROM chat_messages WHERE thread_id = ? ORDER BY timestamp",
                (thread["id"],),
            ).fetchall()
        finally:
            conn.close()
    except sqlite3.Error as exc:
        _warn(f"failed reading alma thread {thread['id']}: {exc}")
        return None
    by_id = {r[0]: r for r in rows}
    order = thread.get("active_path")
    # Follow the visible branch when Alma recorded one; edited/regenerated siblings are not the chat.
    if order and all(isinstance(x, str) for x in order) and any(x in by_id for x in order):
        rows = [by_id[x] for x in order if x in by_id]
    turns: list[tuple[str, str]] = []
    latest_ts_ms: int | None = None
    for _mid, msg_raw, meta_raw, ts in rows:
        try:
            msg = json.loads(msg_raw or "{}")
            meta = json.loads(meta_raw or "{}")
        except json.JSONDecodeError:
            continue
        if not isinstance(msg, dict):
            continue
        role = str(msg.get("role") or "")
        if role == "user" and isinstance(meta, dict) and str(meta.get("source") or "") in ALMA_AUTOMATION_SOURCES:
            continue
        if role not in {"user", "assistant"}:
            continue
        txt = _clean_turn_text(_alma_part_text(msg.get("parts")))
        if not txt:
            continue
        turns.append((role, txt))
        ts_ms = parse_ts_ms(ts)
        if ts_ms is not None:
            latest_ts_ms = max(latest_ts_ms or 0, ts_ms)
    if not turns:
        return None
    cwd = thread.get("workspace") or ""
    if cwd and (_is_noise_path(cwd) or any(m in cwd.lower() for m in ALMA_SCRATCH_MARKERS)):
        cwd = ""
    return {
        "tool": "alma",
        "session_id": thread["id"],
        "cwd": cwd,
        "fallback_dir": "",
        "branch": "",
        "custom_title": thread.get("title") or "",
        "bot_id": thread.get("bot_id") or "",
        "turns": turns,
        "ts_ms": latest_ts_ms or thread.get("ts_ms"),
    }


def _select_key_turns(turns: list[tuple[str, str]]) -> list[tuple[str, str]]:
    if len(turns) <= MAX_TURNS_KEPT:
        return turns
    # Keep opening context (first 4 turns) + latest conclusions (last 6 turns).
    return turns[:4] + turns[-6:]


def build_session_record(
    parsed: dict[str, Any],
    *,
    file_mtime_ms: int,
    rules: list[dict[str, Any]],
    work_projects: set[str],
    default_sensitivity: str,
    cursor_token: str,
) -> dict[str, Any]:
    tool = parsed["tool"]
    session_id = parsed["session_id"]
    cwd = parsed["cwd"]
    turns: list[tuple[str, str]] = parsed["turns"]
    ts_ms = parsed["ts_ms"] or file_mtime_ms
    ts_iso = ms_to_iso(ts_ms)

    project_hint, rule_sens = infer_project_hint(cwd, parsed.get("fallback_dir"), rules)
    sensitivity = resolve_sensitivity(project_hint, rule_sens, work_projects, default_sensitivity)

    first_user = next((t for role, t in turns if role == "user"), turns[0][1])
    last_assistant = next((t for role, t in reversed(turns) if role == "assistant"), "")
    raw_title = parsed.get("custom_title") or first_user.splitlines()[0]
    prefix = f"[{tool}/{project_hint}] " if project_hint else f"[{tool}] "
    title = _clip(prefix + raw_title, MAX_TITLE_CHARS)

    summary_src = f"Q: {_clip(first_user, 110)}"
    if last_assistant:
        summary_src += f" | A: {_clip(last_assistant, 110)}"
    summary = _clip(summary_src, MAX_SUMMARY_CHARS)

    body_lines = [
        f"Tool: {tool}",
        f"Session-ID: {session_id}",
    ]
    if cwd:
        body_lines.append(f"Workspace: {cwd}")
    if parsed.get("branch"):
        body_lines.append(f"Branch: {parsed['branch']}")
    if project_hint:
        body_lines.append(f"Project-Hint: {project_hint}")
    body_lines.append(f"Turns: {len(turns)}")
    body_lines.append(f"Updated: {ts_iso}")
    body_lines.append("")
    for role, text in _select_key_turns(turns):
        label = "User" if role == "user" else "Assistant"
        body_lines.append(f"### {label}")
        body_lines.append(_clip(text, MAX_TURN_CHARS))
        body_lines.append("")

    body = "\n".join(body_lines).strip()
    if len(body) > MAX_BODY_CHARS:
        body = body[: MAX_BODY_CHARS - 1] + "…"

    xiaomi_bot_id = os.environ.get("LOCAL_SESSIONS_XIAOMI_BOT_ID", "").strip()
    is_xiaomi = bool(xiaomi_bot_id) and str(parsed.get("bot_id") or "") == xiaomi_bot_id
    rec: dict[str, Any] = {
        "id": f"{tool}:{session_id}",
        "kind": "alma_xiaomi_session" if is_xiaomi else "local_session",
        "title": title,
        "summary": summary,
        "body": body,
        "ts": ts_iso,
        "sensitivity": "private_self" if is_xiaomi else sensitivity,
        "category": "note",
        "emit_project_event": False,
        "emit_sink_event": False,
        "cursor": cursor_token,
    }
    if is_xiaomi:
        rec["domain"] = "personal"
        rec["is_private"] = True
    elif project_hint:
        rec["project_hint"] = project_hint
    return rec


def load_config(script_path: Path, env: dict[str, str]) -> dict[str, Any]:
    cfg: dict[str, Any] = {}
    cfg_path_raw = env.get("LOCAL_SESSIONS_CONFIG", "").strip()
    candidate = Path(cfg_path_raw) if cfg_path_raw else script_path.with_name("local-sessions.json")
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
    state_file = Path(
        env.get("LOCAL_SESSIONS_STATE_FILE", "").strip()
        or cfg.get("state_file")
        or (default_state_dir / "local-sessions-cursor.json")
    )

    work_projects = {p.lower() for p in (cfg.get("work_projects") or []) if str(p).strip()}
    work_projects.update(p.lower() for p in _parse_csv(env.get("LOCAL_SESSIONS_WORK_PROJECTS")))

    rules = cfg.get("project_rules") if isinstance(cfg.get("project_rules"), list) else []

    def _dir(env_key: str, cfg_key: str, default_path: Path) -> Path | None:
        if env_key in env:
            val = env[env_key].strip()
            return Path(val).expanduser() if val else None
        if cfg_key in cfg:
            val = str(cfg[cfg_key] or "").strip()
            return Path(val).expanduser() if val else None
        return default_path

    home = Path.home()
    return {
        "claude_dir": _dir("LOCAL_SESSIONS_CLAUDE_DIR", "claude_dir", home / ".claude" / "projects"),
        "codex_dir": _dir("LOCAL_SESSIONS_CODEX_DIR", "codex_dir", home / ".codex" / "sessions"),
        "orca_agy_dir": _dir(
            "LOCAL_SESSIONS_ORCA_AGY_DIR",
            "orca_agy_dir",
            home / "Library" / "Application Support" / "orca" / "agy-sessions",
        ),
        "antigravity_dir": _dir(
            "LOCAL_SESSIONS_ANTIGRAVITY_DIR",
            "antigravity_dir",
            home / ".gemini" / "antigravity" / "brain",
        ),
        "alma_db": _dir(
            "LOCAL_SESSIONS_ALMA_DB",
            "alma_db",
            home / "Library" / "Application Support" / "alma" / "chat_threads.db",
        ),
        "state_file": state_file,
        "max_age_days": _parse_int(
            env.get("LOCAL_SESSIONS_MAX_AGE_DAYS"), int(cfg.get("max_age_days", 14)), 1, 365
        ),
        "max_items": _parse_int(
            env.get("LOCAL_SESSIONS_MAX_ITEMS"), int(cfg.get("max_items", 100)), 1, 450
        ),
        "default_sensitivity": (
            env.get("LOCAL_SESSIONS_DEFAULT_SENSITIVITY", "").strip().lower()
            or str(cfg.get("default_sensitivity") or "private_self").strip().lower()
        ),
        "work_projects": work_projects,
        "project_rules": rules,
    }


def load_state(path: Path) -> dict[str, Any]:
    if not path.is_file():
        return {"version": 1, "files": {}}
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(data, dict) and isinstance(data.get("files"), dict):
            return data
    except (OSError, json.JSONDecodeError) as exc:
        _warn(f"corrupt state file {path}, starting fresh: {exc}")
    return {"version": 1, "files": {}}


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


def discover_session_files(cfg: dict[str, Any], cutoff_epoch: float) -> list[tuple[str, Path, os.stat_result]]:
    candidates: list[tuple[str, Path, os.stat_result]] = []

    def _add(kind: str, path: Path) -> None:
        try:
            st = path.stat()
        except OSError:
            return
        if not path.is_file() or st.st_size <= 0 or st.st_mtime < cutoff_epoch:
            return
        candidates.append((kind, path, st))

    claude_dir: Path | None = cfg["claude_dir"]
    if claude_dir and claude_dir.is_dir():
        for path in claude_dir.glob("*/*.jsonl"):
            _add("claude", path)

    codex_dir: Path | None = cfg["codex_dir"]
    if codex_dir and codex_dir.is_dir():
        for path in codex_dir.rglob("*.jsonl"):
            _add("codex", path)

    orca_dir: Path | None = cfg["orca_agy_dir"]
    if orca_dir and orca_dir.is_dir():
        for path in orca_dir.glob("*/brain/*/.system_generated/logs/transcript.jsonl"):
            _add("orca", path)

    agy_dir: Path | None = cfg["antigravity_dir"]
    if agy_dir and agy_dir.is_dir():
        for path in agy_dir.glob("*/.system_generated/logs/transcript.jsonl"):
            _add("antigravity", path)

    candidates.sort(key=lambda item: item[2].st_mtime_ns, reverse=True)
    return candidates


def collect(
    cfg: dict[str, Any],
    *,
    now_epoch: float | None = None,
    dry_run: bool = False,
) -> list[dict[str, Any]]:
    now = now_epoch if now_epoch is not None else time.time()
    cutoff = now - cfg["max_age_days"] * 86400
    state = load_state(cfg["state_file"])
    tracked: dict[str, Any] = state.setdefault("files", {})

    candidates = discover_session_files(cfg, cutoff)
    live_keys = {str(path) for _, path, _ in candidates}
    alma_db: Path | None = cfg.get("alma_db")
    alma_threads = list_alma_threads(alma_db, cutoff) if alma_db else []
    live_keys.update(f"alma:{t['id']}" for t in alma_threads)
    # Prune stale cursor entries for deleted or aged-out files so state stays bounded.
    pruned = False
    for old_key in list(tracked.keys()):
        if old_key not in live_keys:
            del tracked[old_key]
            pruned = True

    records: list[dict[str, Any]] = []
    dirty = pruned
    max_mtime_ns = 0

    for kind, path, st in candidates:
        if len(records) >= cfg["max_items"]:
            break
        key = str(path)
        prev = tracked.get(key) if isinstance(tracked.get(key), dict) else None
        if prev and prev.get("mtime_ns") == st.st_mtime_ns and prev.get("size") == st.st_size:
            continue

        if kind == "claude":
            parsed = parse_claude_session(path)
        elif kind == "codex":
            parsed = parse_codex_session(path)
        else:
            parsed = parse_antigravity_transcript(path, kind)

        tracked[key] = {"mtime_ns": st.st_mtime_ns, "size": st.st_size}
        dirty = True
        if parsed is None or is_automation_echo_session(parsed):
            continue

        max_mtime_ns = max(max_mtime_ns, st.st_mtime_ns)
        rec = build_session_record(
            parsed,
            file_mtime_ms=int(st.st_mtime * 1000),
            rules=cfg["project_rules"],
            work_projects=cfg["work_projects"],
            default_sensitivity=cfg["default_sensitivity"],
            cursor_token=str(max_mtime_ns),
        )
        records.append(rec)

    for thread in alma_threads:
        if len(records) >= cfg["max_items"]:
            break
        key = f"alma:{thread['id']}"
        prev = tracked.get(key) if isinstance(tracked.get(key), dict) else None
        if prev and prev.get("updated_at") == thread["updated_at"] and prev.get("messages") == thread["messages"]:
            continue
        parsed = parse_alma_thread(alma_db, thread)  # type: ignore[arg-type]
        tracked[key] = {"updated_at": thread["updated_at"], "messages": thread["messages"]}
        dirty = True
        if parsed is None or is_automation_echo_session(parsed):
            continue
        max_mtime_ns = max(max_mtime_ns, int(thread["ts_ms"]) * 1_000_000)
        records.append(
            build_session_record(
                parsed,
                file_mtime_ms=int(thread["ts_ms"]),
                rules=cfg["project_rules"],
                work_projects=cfg["work_projects"],
                default_sensitivity=cfg["default_sensitivity"],
                cursor_token=str(max_mtime_ns),
            )
        )

    if dirty and not dry_run:
        state["updated_at"] = ms_to_iso(int(now * 1000))
        try:
            save_state(cfg["state_file"], state)
        except OSError as exc:
            _warn(f"failed saving cursor state {cfg['state_file']}: {exc}")

    return records


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Read-only local AI session NDJSON plugin for UnTread.")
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
