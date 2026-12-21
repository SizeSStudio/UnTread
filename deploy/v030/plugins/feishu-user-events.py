#!/usr/bin/env python3
"""Lightweight Feishu `auth=user` real-time event consumer for launchd.

Subscribes via `lark-cli event consume <EventKey> --as user` to 4 user-auth event families:
  1. Approval status changes:
     - `approval.instance.status_changed_v4`
     - `approval.task.status_changed_v4`
  2. Drive document comment notices:
     - `drive.notice.comment_add_v1`
  3. Feishu Minutes generated:
     - `minutes.minute.generated_v1`
  4. Feishu Task updates:
     - `task.task.update_user_access_v2`

Each received event is normalized into the unified `event_sink` NDJSON schema and atomically
appended to `--sink-path` (plus optionally mirrored as a `SourceItem`-compatible NDJSON line
to `--inbox-dir` so `ut sources sync` can ingest it into `ut-kb`).

Supports `--dry-run`, `--once`, and `--mock-stdin` for deterministic unit testing.
"""

from __future__ import annotations

import argparse
from collections import deque
from datetime import datetime, timezone, tzinfo
import json
import os
from pathlib import Path
import queue
import signal
import subprocess
import sys
import threading
from typing import Any
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

try:
    import fcntl
except ImportError:  # pragma: no cover - Windows fallback
    fcntl = None  # type: ignore[assignment]

DEFAULT_EVENT_KEYS: tuple[str, ...] = (
    "approval.instance.status_changed_v4",
    "approval.task.status_changed_v4",
    "drive.notice.comment_add_v1",
    "minutes.minute.generated_v1",
    "task.task.update_user_access_v2",
)

MAX_EVENT_TEXT_BYTES = 4 * 1024
MAX_DEDUP_IDS = 5000


def _warn(msg: str) -> None:
    sys.stderr.write(f"[feishu-user-events] WARN: {msg}\n")
    sys.stderr.flush()


def _info(msg: str) -> None:
    sys.stderr.write(f"[feishu-user-events] INFO: {msg}\n")
    sys.stderr.flush()


def truncate_utf8_bytes(text: str, max_bytes: int = MAX_EVENT_TEXT_BYTES) -> str:
    cleaned = text.strip()
    raw = cleaned.encode("utf-8")
    if len(raw) <= max_bytes:
        return cleaned
    ellipsis = "…".encode("utf-8")
    if max_bytes < len(ellipsis):
        return raw[:max_bytes].decode("utf-8", errors="ignore")
    budget = max_bytes - len(ellipsis)
    clipped = raw[:budget].decode("utf-8", errors="ignore")
    return clipped + "…"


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


def parse_ts_iso(raw: Any, fallback_iso: str | None = None, *, default_tz: tzinfo | None = None) -> str:
    if raw is not None:
        if isinstance(raw, (int, float)):
            val = int(raw)
            if val > 0:
                ms = val if val >= 10**12 else val * 1000
                return (
                    datetime.fromtimestamp(ms / 1000.0, tz=timezone.utc)
                    .isoformat(timespec="seconds")
                    .replace("+00:00", "Z")
                )
        s = str(raw).strip()
        if s.isdigit():
            val = int(s)
            if val > 0:
                ms = val if val >= 10**12 else val * 1000
                return (
                    datetime.fromtimestamp(ms / 1000.0, tz=timezone.utc)
                    .isoformat(timespec="seconds")
                    .replace("+00:00", "Z")
                )
        elif s:
            dt = _parse_datetime_string(s)
            if dt is not None:
                if dt.tzinfo is None:
                    dt = dt.replace(tzinfo=default_tz or resolve_local_tz())
                return dt.astimezone(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")
    return fallback_iso or (
        datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")
    )


def _detect_event_key(raw: dict[str, Any], hint_key: str | None = None) -> str:
    if hint_key:
        return hint_key
    top_type = raw.get("type")
    if isinstance(top_type, str) and top_type.strip():
        return top_type.strip()
    header = raw.get("header")
    if isinstance(header, dict):
        et = header.get("event_type")
        if isinstance(et, str) and et.strip():
            return et.strip()
    return "unknown"


def _nested_open_id(obj: Any) -> str:
    if isinstance(obj, dict):
        return str(obj.get("open_id") or obj.get("user_id") or obj.get("union_id") or "").strip()
    if isinstance(obj, str):
        return obj.strip()
    return ""


def normalize_event(
    raw: dict[str, Any],
    *,
    event_key: str | None = None,
    sensitivity: str = "standard",
    domain: str = "work:main",
) -> tuple[dict[str, Any], dict[str, Any]]:
    """Normalizes one `lark-cli event consume` JSON object into:
    1. A unified `event_sink` NDJSON event dict (all 14 required fields);
    2. A `SourceItem`-compatible NDJSON dict for optional inbox -> `ut sources sync` ingestion.
    """
    key = _detect_event_key(raw, event_key)
    header = raw.get("header") if isinstance(raw.get("header"), dict) else {}
    event_obj = raw.get("event") if isinstance(raw.get("event"), dict) else {}

    event_id = str(raw.get("event_id") or header.get("event_id") or "").strip()
    ts = parse_ts_iso(
        raw.get("operate_time")
        or raw.get("timestamp")
        or header.get("create_time")
        or event_obj.get("timestamp")
    )

    chat_id = str(raw.get("chat_id") or event_obj.get("chat_id") or "").strip()
    chat_type = str(raw.get("chat_type") or event_obj.get("chat_type") or "").strip()
    sender_id = ""
    sender_name = str(raw.get("sender_name") or "").strip()
    op = "added"

    if key == "approval.instance.status_changed_v4":
        source_kind = "feishu_approval_instance"
        approval_code = str(raw.get("approval_code") or "").strip()
        instance_code = str(raw.get("instance_code") or "").strip()
        status = str(raw.get("status") or "").strip()
        sender_id = _nested_open_id(raw.get("start_user"))
        title = f"[审批实例] {instance_code or approval_code or 'unknown'} · {status or 'UPDATED'}"
        text = (
            f"Approval instance status changed\n"
            f"approval_code: {approval_code}\n"
            f"instance_code: {instance_code}\n"
            f"status: {status}\n"
            f"starter: {sender_id}"
        )
        dedup_suffix = event_id or f"{instance_code}:{status}:{ts}"
        op = "added" if status == "PENDING" else "updated"
    elif key == "approval.task.status_changed_v4":
        source_kind = "feishu_approval_task"
        approval_code = str(raw.get("approval_code") or "").strip()
        instance_code = str(raw.get("instance_code") or "").strip()
        task_id = str(raw.get("task_id") or "").strip()
        status = str(raw.get("status") or "").strip()
        sender_id = _nested_open_id(raw.get("assigned_user"))
        title = f"[审批任务] {task_id or instance_code or 'unknown'} · {status or 'UPDATED'}"
        text = (
            f"Approval task status changed\n"
            f"approval_code: {approval_code}\n"
            f"instance_code: {instance_code}\n"
            f"task_id: {task_id}\n"
            f"status: {status}\n"
            f"assignee: {sender_id}"
        )
        dedup_suffix = event_id or f"{task_id}:{status}:{ts}"
        op = "added" if status == "PENDING" else "updated"
    elif key == "drive.notice.comment_add_v1":
        source_kind = "feishu_drive_comment"
        file_token = str(raw.get("file_token") or "").strip()
        file_type = str(raw.get("file_type") or "doc").strip()
        comment_id = str(raw.get("comment_id") or "").strip()
        reply_id = str(raw.get("reply_id") or "").strip()
        notice_type = str(raw.get("notice_type") or "add_comment").strip()
        is_mentioned = bool(raw.get("is_mentioned", False))
        sender_id = str(raw.get("from_open_id") or raw.get("from_user_id") or "").strip()
        mention_tag = " (@me)" if is_mentioned else ""
        title = f"[文档评论] {file_type}:{file_token} · {notice_type}{mention_tag}"
        text = (
            f"Drive comment notice\n"
            f"file_type: {file_type}\n"
            f"file_token: {file_token}\n"
            f"comment_id: {comment_id}\n"
            f"reply_id: {reply_id}\n"
            f"notice_type: {notice_type}\n"
            f"is_mentioned: {str(is_mentioned).lower()}\n"
            f"from_open_id: {sender_id}"
        )
        dedup_suffix = event_id or f"{file_token}:{comment_id}:{reply_id}"
        op = "added"
    elif key == "minutes.minute.generated_v1":
        source_kind = "feishu_minutes"
        minute_token = str(raw.get("minute_token") or "").strip()
        minute_title = str(raw.get("title") or "").strip()
        minute_source = raw.get("minute_source") if isinstance(raw.get("minute_source"), dict) else {}
        source_type = str(minute_source.get("source_type") or "").strip()
        source_entity = str(minute_source.get("source_entity_id") or "").strip()
        title = f"[飞书妙记] {minute_title or minute_token or 'generated'}"
        text = (
            f"Feishu minute generated\n"
            f"minute_token: {minute_token}\n"
            f"title: {minute_title}\n"
            f"source_type: {source_type}\n"
            f"source_entity_id: {source_entity}"
        )
        dedup_suffix = event_id or minute_token or ts
        op = "added"
    elif key == "task.task.update_user_access_v2":
        source_kind = "feishu_task"
        task_guid = str(event_obj.get("task_guid") or raw.get("task_guid") or "").strip()
        event_types_raw = event_obj.get("event_types") or raw.get("event_types") or []
        event_types = [str(x).strip() for x in event_types_raw if str(x).strip()] if isinstance(event_types_raw, list) else []
        types_label = ",".join(event_types) if event_types else "update"
        title = f"[飞书任务] {task_guid or 'unknown'} · {types_label}"
        text = (
            f"Feishu task updated\n"
            f"task_guid: {task_guid}\n"
            f"event_types: {types_label}"
        )
        dedup_suffix = event_id or f"{task_guid}:{types_label}:{ts}"
        op = "added" if "task_create" in event_types else "updated"
    else:
        source_kind = "feishu_user_event"
        title = f"[飞书事件] {key}"
        text = json.dumps(raw, ensure_ascii=False)
        dedup_suffix = event_id or f"{key}:{ts}"

    artifact_id = f"feishu:event:{source_kind}:{dedup_suffix}"
    clipped_text = truncate_utf8_bytes(text, MAX_EVENT_TEXT_BYTES)
    sink_event = {
        "source_kind": source_kind,
        "chat_id": chat_id,
        "chat_type": chat_type,
        "sender_id": sender_id,
        "sender_name": sender_name,
        "message_id": event_id or dedup_suffix,
        "title": title,
        "text": clipped_text,
        "ts": ts,
        "sensitivity": sensitivity,
        "domain": domain,
        "entity_id": None,
        "artifact_id": artifact_id,
        "op": op,
    }
    inbox_item = {
        "id": f"{source_kind}:{dedup_suffix}",
        "kind": source_kind,
        "title": title,
        "summary": title,
        "body": clipped_text,
        "ts": ts,
        "sensitivity": sensitivity,
        "chat_id": chat_id,
        "chat_type": chat_type,
        "sender_id": sender_id,
        "sender_name": sender_name,
        "message_id": event_id or dedup_suffix,
        "emit_project_event": False,
    }
    return sink_event, inbox_item


class BoundedDeduper:
    def __init__(self, max_size: int = MAX_DEDUP_IDS) -> None:
        self._max_size = max(1, max_size)
        self._order: deque[str] = deque()
        self._seen: set[str] = set()

    def seen_before(self, key: str) -> bool:
        if not key:
            return False
        if key in self._seen:
            return True
        if len(self._order) >= self._max_size:
            oldest = self._order.popleft()
            self._seen.discard(oldest)
        self._order.append(key)
        self._seen.add(key)
        return False


def append_ndjson_atomic(path: Path, record: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    line = (json.dumps(record, ensure_ascii=False) + "\n").encode("utf-8")
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
    try:
        if fcntl is not None:
            fcntl.flock(fd, fcntl.LOCK_EX)
        try:
            view = memoryview(line)
            written = 0
            while written < len(view):
                n = os.write(fd, view[written:])
                if n <= 0:
                    raise OSError("short write appending NDJSON event")
                written += n
        finally:
            if fcntl is not None:
                fcntl.flock(fd, fcntl.LOCK_UN)
    finally:
        os.close(fd)


def handle_raw_line(
    raw_line: str,
    *,
    event_key: str | None,
    deduper: BoundedDeduper,
    sink_path: Path | None,
    inbox_dir: Path | None,
    dry_run: bool,
    out_stream: Any = sys.stdout,
) -> bool:
    line = raw_line.strip()
    if not line:
        return False
    try:
        payload = json.loads(line)
    except json.JSONDecodeError as exc:
        _warn(f"skipping malformed event line: {exc}")
        return False
    if not isinstance(payload, dict):
        _warn("skipping non-object event line")
        return False

    sink_event, inbox_item = normalize_event(payload, event_key=event_key)
    dedup_key = f"{sink_event['source_kind']}:{sink_event['message_id']}"
    if deduper.seen_before(dedup_key):
        return False

    if dry_run:
        out_stream.write(json.dumps(sink_event, ensure_ascii=False) + "\n")
        out_stream.flush()
        return True

    if sink_path is not None:
        try:
            append_ndjson_atomic(sink_path, sink_event)
        except OSError as exc:
            _warn(f"failed writing sink {sink_path}: {exc}")

    if inbox_dir is not None:
        try:
            append_ndjson_atomic(inbox_dir / "feishu-user-events.ndjson", inbox_item)
        except OSError as exc:
            _warn(f"failed writing inbox {inbox_dir}: {exc}")

    return True


def run_mock_stdin(
    *,
    event_key: str | None,
    sink_path: Path | None,
    inbox_dir: Path | None,
    dry_run: bool,
    once: bool,
    in_stream: Any = sys.stdin,
    out_stream: Any = sys.stdout,
) -> int:
    deduper = BoundedDeduper()
    processed = 0
    for line in in_stream:
        if handle_raw_line(
            line,
            event_key=event_key,
            deduper=deduper,
            sink_path=sink_path,
            inbox_dir=inbox_dir,
            dry_run=dry_run,
            out_stream=out_stream,
        ):
            processed += 1
            if once and processed >= 1:
                break
    return 0


def run_live(
    *,
    lark_cli_bin: str,
    lark_cli_home: str,
    event_keys: list[str],
    sink_path: Path | None,
    inbox_dir: Path | None,
    dry_run: bool,
    once: bool,
    timeout: str | None,
) -> int:
    stop_event = threading.Event()
    event_queue: queue.Queue[tuple[str, str]] = queue.Queue(maxsize=1024)
    procs: list[subprocess.Popen[str]] = []
    procs_lock = threading.Lock()

    def _request_stop(_signum: int, _frame: Any) -> None:
        stop_event.set()

    signal.signal(signal.SIGTERM, _request_stop)
    signal.signal(signal.SIGINT, _request_stop)

    child_env = {
        k: v
        for k, v in os.environ.items()
        if k in {"PATH", "HOME", "LANG", "LC_ALL", "TMPDIR", "HTTPS_PROXY", "HTTP_PROXY", "NO_PROXY"}
    }
    if lark_cli_home:
        child_env["HOME"] = lark_cli_home

    def _spawn_reader(key: str) -> None:
        cmd = [lark_cli_bin, "event", "consume", key, "--as", "user"]
        if once:
            cmd.extend(["--max-events", "1"])
        if timeout:
            cmd.extend(["--timeout", timeout])
        try:
            # Keep stdin open via PIPE so unbounded `lark-cli event consume` does not exit on EOF.
            proc = subprocess.Popen(
                cmd,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                bufsize=1,
                env=child_env,
            )
        except FileNotFoundError:
            _warn(f"{lark_cli_bin} not installed; cannot subscribe {key}")
            return
        except OSError as exc:
            _warn(f"failed spawning consumer for {key}: {exc}")
            return

        with procs_lock:
            procs.append(proc)

        def _drain_stderr() -> None:
            assert proc.stderr is not None
            for err_line in proc.stderr:
                s = err_line.strip()
                if not s:
                    continue
                if s.startswith("[event] ready"):
                    _info(s)
                else:
                    _warn(f"{key}: {s}")

        err_thread = threading.Thread(target=_drain_stderr, daemon=True)
        err_thread.start()

        assert proc.stdout is not None
        try:
            for out_line in proc.stdout:
                if stop_event.is_set():
                    break
                try:
                    event_queue.put((key, out_line), timeout=1.0)
                except queue.Full:
                    _warn(f"event queue full; dropping line from {key}")
        finally:
            err_thread.join(timeout=1.0)
            rc = proc.wait()
            if rc != 0 and not stop_event.is_set():
                _warn(f"consumer for {key} exited with code {rc}")

    threads: list[threading.Thread] = []
    for key in event_keys:
        t = threading.Thread(target=_spawn_reader, args=(key,), daemon=True)
        t.start()
        threads.append(t)

    deduper = BoundedDeduper()
    processed = 0
    try:
        while not stop_event.is_set():
            if not any(t.is_alive() for t in threads) and event_queue.empty():
                break
            try:
                key, raw_line = event_queue.get(timeout=0.25)
            except queue.Empty:
                continue
            if handle_raw_line(
                raw_line,
                event_key=key,
                deduper=deduper,
                sink_path=sink_path,
                inbox_dir=inbox_dir,
                dry_run=dry_run,
            ):
                processed += 1
                if once and processed >= 1:
                    stop_event.set()
                    break
    finally:
        stop_event.set()
        # Graceful shutdown: close stdin and send SIGTERM (never kill -9 so minutes unsubscribes cleanly).
        with procs_lock:
            for proc in procs:
                try:
                    if proc.stdin is not None:
                        proc.stdin.close()
                except OSError:
                    pass
                if proc.poll() is None:
                    try:
                        proc.terminate()
                    except OSError:
                        pass
        for t in threads:
            t.join(timeout=5.0)

    return 0


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Feishu auth=user real-time event consumer writing to UnTread event_sink NDJSON."
    )
    parser.add_argument(
        "--events",
        default=os.environ.get("FEISHU_USER_EVENTS", ",".join(DEFAULT_EVENT_KEYS)),
        help="Comma-separated lark-cli EventKeys to subscribe.",
    )
    parser.add_argument(
        "--sink-path",
        default=os.environ.get("UT_EVENT_SINK_NDJSON", ""),
        help="Target event_sink NDJSON file path.",
    )
    parser.add_argument(
        "--inbox-dir",
        default=os.environ.get("FEISHU_USER_EVENTS_INBOX", ""),
        help="Optional directory to mirror SourceItem NDJSON lines for `ut sources sync`.",
    )
    parser.add_argument(
        "--lark-cli-bin",
        default=os.environ.get("LARK_CLI_BIN", "lark-cli"),
        help="Path to lark-cli binary.",
    )
    parser.add_argument(
        "--lark-cli-home",
        default=os.environ.get("LARK_CLI_HOME", ""),
        help="Optional HOME directory containing lark-cli user login.",
    )
    parser.add_argument(
        "--timeout",
        default=os.environ.get("FEISHU_USER_EVENTS_TIMEOUT", ""),
        help="Optional bounded duration passed to `lark-cli event consume --timeout` (e.g. 30s, 5m).",
    )
    parser.add_argument("--dry-run", action="store_true", help="Print normalized NDJSON to stdout without writing files.")
    parser.add_argument("--once", action="store_true", help="Exit after handling one event.")
    parser.add_argument(
        "--mock-stdin",
        action="store_true",
        help="Read raw lark-cli event NDJSON lines from stdin instead of spawning lark-cli.",
    )
    parser.add_argument(
        "--event-key",
        default="",
        help="Optional explicit EventKey hint when using --mock-stdin.",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    sink_path = Path(args.sink_path).expanduser() if args.sink_path.strip() else None
    inbox_dir = Path(args.inbox_dir).expanduser() if args.inbox_dir.strip() else None

    if args.mock_stdin:
        return run_mock_stdin(
            event_key=args.event_key.strip() or None,
            sink_path=sink_path,
            inbox_dir=inbox_dir,
            dry_run=args.dry_run,
            once=args.once,
        )

    event_keys = [k.strip() for k in args.events.split(",") if k.strip()]
    if not event_keys:
        _warn("no event keys specified")
        return 2

    return run_live(
        lark_cli_bin=args.lark_cli_bin,
        lark_cli_home=args.lark_cli_home,
        event_keys=event_keys,
        sink_path=sink_path,
        inbox_dir=inbox_dir,
        dry_run=args.dry_run,
        once=args.once,
        timeout=args.timeout.strip() or None,
    )


if __name__ == "__main__":
    raise SystemExit(main())
