#!/usr/bin/env python3
"""Read-only Staffing (resource booking & workload) NDJSON collector for UnTread v0.30 (#538).

Strictly read-only; never submits forms, clicks buttons, or writes to upstream boards.
Supports three read-only ingestion modes (auto-selected via CLI flags or env vars):

1. Standard REST/JSON endpoint or local JSON file:
     --json-file PATH   / STAFFING_JSON_FILE
     --json-url  URL    / STAFFING_JSON_URL
2. Read-only SQLite snapshot import (e.g., migrating/mirroring an existing staffing DB):
     --sqlite PATH      / STAFFING_SQLITE_PATH
3. Read-only Streamlit websocket board protocol (lazy optional deps: streamlit/websockets/pyarrow):
     --streamlit-url URL / STAFFING_STREAMLIT_URL
   Enforces `_guard_readonly_backmsg()` so ONLY a bare `rerun_script` with empty widget state
   can ever leave this process.

Fail-closed contract:
- Always persists the raw snapshot to `$UT_HOME/snapshots/staffing/` before parsing.
- Runs structural sanity checks (`week0`, required columns/tables, valid date & pct bounds).
- On schema drift or parse failure, exits non-zero with a clear stderr message and emits NOTHING
  to stdout so `ut sources sync` preserves the previous valid snapshot untouched.
"""

from __future__ import annotations

import argparse
from collections import defaultdict
from datetime import date, datetime, timedelta, timezone
import hashlib
from html.parser import HTMLParser
import json
import os
from pathlib import Path
import re
import sqlite3
import sys
import time
from typing import Any
from urllib.parse import urlsplit, urlunsplit
import urllib.request

DEFAULT_TZ = "Asia/Shanghai"
MAX_WS_MESSAGE_BYTES = 64 * 2**20

_WEEK0_RE = re.compile(r"(\d{1,2})/(\d{1,2})\s*起")
_CELL_RE = re.compile(r"^\s*(\d{1,2})/(\d{1,2})\s*~\s*(\d{1,2})/(\d{1,2})\s*(.*?)\s*$", re.S)
_LOCKED_RE = re.compile(r"^锁定\s*(\d+)\s*/\s*(\d+)\s*[：:]\s*(.*)$", re.S)
_OPTION_RE = re.compile(r"^\s*(\S+?)\s+·\s+(.+?)\s*(?:（([^（）]*)）)?\s*$")
_DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")

BOOKING_COLUMNS = ("资源", "项目", "开始", "结束", "周数", "投入%", "状态", "预定人")


class SchemaDriftError(RuntimeError):
    """Raised when an upstream staffing payload/board fails fail-closed sanity checks."""


class ReadOnlyViolation(RuntimeError):
    """Raised if anything attempts to send a mutating message to an upstream board."""


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def monday_of(d: date) -> date:
    return d - timedelta(days=d.weekday())


def resolve_mmdd(month: int, day: int, ref: date) -> date:
    candidates = []
    for y in (ref.year - 1, ref.year, ref.year + 1):
        try:
            d = date(y, month, day)
            candidates.append((abs((d - ref).days), d))
        except ValueError:
            continue
    if not candidates:
        raise SchemaDriftError(f"invalid MM/DD date: {month:02d}/{day:02d}")
    candidates.sort(key=lambda t: t[0])
    return candidates[0][1]


def normalize_booking_status(raw: str) -> str:
    s = (raw or "").strip()
    low = s.lower()
    if low == "pending" or "审批" in s or "⏳" in s or low == "tentative":
        return "pending"
    if low == "confirmed" or "确认" in s or "✅" in s or not low:
        return "confirmed"
    return low


def parse_date_iso(raw: Any) -> str:
    if raw is None:
        return ""
    s = str(raw).strip()
    if len(s) >= 10 and _DATE_RE.match(s[:10]):
        date.fromisoformat(s[:10])
        return s[:10]
    raise SchemaDriftError(f"invalid ISO date: {raw!r}")


def parse_pct(raw: Any) -> int:
    if isinstance(raw, (int, float)):
        val = int(round(raw * 100)) if 0 < float(raw) <= 1.0 and isinstance(raw, float) else int(round(raw))
    else:
        s = str(raw or "").strip().rstrip("%").strip()
        if not s:
            raise SchemaDriftError("missing booking pct")
        f = float(s)
        val = int(round(f * 100)) if 0 < f <= 1.0 and "%" not in str(raw) else int(round(f))
    if val < 0 or val > 500:
        raise SchemaDriftError(f"booking pct out of range 0..500: {val}")
    return val


def validate_normalized_payload(payload: dict[str, Any]) -> None:
    """Fail-closed structural sanity check matching `ut-kb::staffing::validate_staffing_snapshot`."""
    if not isinstance(payload, dict):
        raise SchemaDriftError("payload must be a JSON object")
    week0 = parse_date_iso(payload.get("week0"))
    if not week0:
        raise SchemaDriftError("missing week0")
    people = payload.get("people")
    bookings = payload.get("bookings")
    projects = payload.get("projects")
    if not isinstance(people, list) or not isinstance(bookings, list) or not isinstance(projects, list):
        raise SchemaDriftError("people/bookings/projects must be lists")
    if not people and not bookings and not projects:
        raise SchemaDriftError("empty staffing payload (zero people/bookings/projects)")
    for idx, p in enumerate(people):
        if not isinstance(p, dict) or not str(p.get("name") or "").strip():
            raise SchemaDriftError(f"people[{idx}] missing name")
    for idx, b in enumerate(bookings):
        if not isinstance(b, dict):
            raise SchemaDriftError(f"bookings[{idx}] must be object")
        if not str(b.get("person") or "").strip() or not str(b.get("project") or "").strip():
            raise SchemaDriftError(f"bookings[{idx}] missing person or project")
        s = parse_date_iso(b.get("start"))
        e = parse_date_iso(b.get("end"))
        if e < s:
            raise SchemaDriftError(f"bookings[{idx}] end {e} < start {s}")
        pct = parse_pct(b.get("pct"))
        b["start"] = s
        b["end"] = e
        b["pct"] = pct
        b["status"] = normalize_booking_status(str(b.get("status") or ""))
    for idx, pr in enumerate(projects):
        if not isinstance(pr, dict) or not str(pr.get("name") or "").strip():
            raise SchemaDriftError(f"projects[{idx}] missing name")


# ---------------------------------------------------------------------------
# Mode 1: Standard JSON file / REST endpoint
# ---------------------------------------------------------------------------

def load_from_json_file(path: Path) -> tuple[dict[str, Any], bytes]:
    raw = path.read_bytes()
    data = json.loads(raw.decode("utf-8"))
    return data, raw


def load_from_json_url(url: str, timeout: float = 30.0) -> tuple[dict[str, Any], bytes]:
    parsed = urlsplit(url)
    if parsed.scheme not in ("http", "https"):
        raise SchemaDriftError(f"unsupported URL scheme: {url!r}")
    req = urllib.request.Request(url, headers={"Accept": "application/json"}, method="GET")
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        if resp.status != 200:
            raise RuntimeError(f"HTTP {resp.status} fetching {url}")
        raw = resp.read()
    data = json.loads(raw.decode("utf-8"))
    return data, raw


# ---------------------------------------------------------------------------
# Mode 2: Read-only SQLite import (e.g. existing pm-workbench SQLite)
# ---------------------------------------------------------------------------

def load_from_pmw_sqlite(db_path: Path, source_name: str = "staffing-sqlite") -> tuple[dict[str, Any], bytes]:
    if not db_path.is_file():
        raise FileNotFoundError(f"staffing sqlite not found: {db_path}")
    uri = f"file:{db_path}?mode=ro"
    conn = sqlite3.connect(uri, uri=True)
    conn.row_factory = sqlite3.Row
    try:
        run = conn.execute(
            "SELECT id, ended_at, detail FROM collect_run "
            "WHERE source = 'staffing' AND status = 'ok' ORDER BY id DESC LIMIT 1"
        ).fetchone()
        if run is None:
            raise SchemaDriftError("no successful staffing collect_run found in sqlite")
        run_id = run["id"]
        detail = json.loads(run["detail"] or "{}")
        week0 = detail.get("week0") or monday_of(date.today()).isoformat()
        snapshot_at = run["ended_at"] or utc_now_iso()

        people = []
        for r in conn.execute(
            "SELECT name, leave, tags FROM staffing_person WHERE run_id = ? ORDER BY name",
            (run_id,),
        ):
            tags = json.loads(r["tags"] or "[]") if isinstance(r["tags"], str) else []
            people.append(
                {
                    "name": r["name"],
                    "leave": r["leave"] or None,
                    "tags": [str(t).strip() for t in tags if str(t).strip()],
                    "in_pool": True,
                }
            )

        bookings = []
        for r in conn.execute(
            "SELECT person, project, start_date, end_date, weeks, pct, status, booker "
            "FROM staffing_booking WHERE run_id = ?",
            (run_id,),
        ):
            bookings.append(
                {
                    "person": r["person"],
                    "project": r["project"],
                    "start": r["start_date"],
                    "end": r["end_date"],
                    "weeks": int(r["weeks"] or 1),
                    "pct": int(r["pct"] or 0),
                    "status": normalize_booking_status(r["status"] or ""),
                    "booker": r["booker"] or None,
                }
            )

        projects = []
        for r in conn.execute(
            "SELECT name, code, architect, backup, people_now, effort_now, pw_ahead, pw_past "
            "FROM staffing_project WHERE run_id = ?",
            (run_id,),
        ):
            projects.append(
                {
                    "name": r["name"],
                    "code": r["code"] or None,
                    "architect": r["architect"] or None,
                    "backup": r["backup"] or None,
                    "people_now": r["people_now"],
                    "effort_now": r["effort_now"],
                    "pw_ahead": r["pw_ahead"],
                    "pw_past": r["pw_past"],
                }
            )

        posts = []
        has_posts = conn.execute(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='staffing_post'"
        ).fetchone()
        if has_posts:
            for r in conn.execute(
                "SELECT person, kind, code, project FROM staffing_post WHERE run_id = ?",
                (run_id,),
            ):
                posts.append(
                    {
                        "person": r["person"],
                        "kind": r["kind"],
                        "code": r["code"] or None,
                        "project": r["project"],
                    }
                )

        payload = {
            "source": source_name,
            "snapshot_at": snapshot_at,
            "week0": week0,
            "warnings": detail.get("warnings") or [],
            "people": people,
            "bookings": bookings,
            "projects": projects,
            "posts": posts,
        }
        raw = json.dumps(payload, ensure_ascii=False, sort_keys=True).encode("utf-8")
        return payload, raw
    finally:
        conn.close()


# ---------------------------------------------------------------------------
# Mode 3: Read-only Streamlit websocket protocol + HTML/Arrow parser
# ---------------------------------------------------------------------------

class _HtmlTableCollector(HTMLParser):
    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.tables: list[list[list[dict[str, Any]]]] = []
        self._cell: dict[str, Any] | None = None
        self._spans: list[dict[str, Any]] = []
        self._bold: str | None = None

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        a = dict(attrs)
        if tag == "table":
            self.tables.append([])
        elif not self.tables:
            return
        elif tag == "tr":
            self.tables[-1].append([])
        elif tag in ("td", "th") and self.tables[-1]:
            self._cell = {"th": tag == "th", "text": "", "bold": [], "spans": []}
            self.tables[-1][-1].append(self._cell)
        elif self._cell is None:
            return
        elif tag == "span":
            span = {"cls": (a.get("class") or "").split(), "title": a.get("title") or "", "text": ""}
            self._cell["spans"].append(span)
            self._spans.append(span)
        elif tag == "b":
            self._bold = ""
        elif tag == "br":
            self._cell["text"] += "\n"

    def handle_endtag(self, tag: str) -> None:
        if tag in ("td", "th"):
            self._cell, self._spans, self._bold = None, [], None
        elif tag == "span" and self._spans:
            self._spans.pop()
        elif tag == "b" and self._bold is not None and self._cell is not None:
            self._cell["bold"].append(self._bold.strip())
            self._bold = None

    def handle_data(self, data: str) -> None:
        if self._cell is None:
            return
        self._cell["text"] += data
        for s in self._spans:
            s["text"] += data
        if self._bold is not None:
            self._bold += data


def _extract_tables(snapshot: dict[str, Any]) -> list[list[list[dict[str, Any]]]]:
    out = []
    for el in snapshot.get("elements", []):
        if el.get("type") in ("markdown", "html") and "<table" in (el.get("body") or ""):
            p = _HtmlTableCollector()
            p.feed(el["body"])
            p.close()
            out.extend(p.tables)
    return out


def _table_header(table: list[list[dict[str, Any]]]) -> list[str]:
    if table and table[0] and all(c["th"] for c in table[0]):
        return [c["text"].strip() for c in table[0]]
    return []


def guard_readonly_backmsg(bm: Any) -> bytes:
    """Strictly refuse any BackMsg other than a bare fresh page load with zero widget state."""
    if bm.WhichOneof("type") != "rerun_script":
        raise ReadOnlyViolation(f"refusing non-rerun BackMsg {bm.WhichOneof('type')!r}")
    if len(bm.rerun_script.widget_states.widgets):
        raise ReadOnlyViolation("refusing BackMsg carrying widget_states (read-only guard)")
    return bm.SerializeToString()


def fetch_streamlit_snapshot(page_url: str, tz_name: str = DEFAULT_TZ, timeout: float = 90.0) -> dict[str, Any]:
    """One read-only page load against a Streamlit staffing board (lazy optional dependencies)."""
    try:
        import pyarrow as pa
        import streamlit
        from streamlit.proto.BackMsg_pb2 import BackMsg
        from streamlit.proto.ForwardMsg_pb2 import ForwardMsg
        from websockets.sync.client import connect
    except ImportError as exc:
        raise RuntimeError(
            f"missing optional streamlit dependency ({exc.name}); install streamlit/websockets/pyarrow or use --json-file/--sqlite"
        ) from exc

    u = urlsplit(page_url)
    if u.scheme not in ("http", "https"):
        raise ValueError(f"staffing URL must be http(s), got {page_url!r}")
    path = u.path if u.path.endswith("/") else u.path + "/"
    ws_url = urlunsplit(("ws" if u.scheme == "http" else "wss", u.netloc, path + "_stcore/stream", "", ""))

    bm = BackMsg()
    bm.rerun_script.query_string = ""
    bm.rerun_script.page_script_hash = ""
    bm.rerun_script.context_info.timezone = tz_name
    payload_bytes = guard_readonly_backmsg(bm)

    deadline = time.monotonic() + timeout
    messages: list[bytes] = []
    with connect(ws_url, subprotocols=["streamlit"], open_timeout=20, close_timeout=5, max_size=MAX_WS_MESSAGE_BYTES) as ws:
        ws.send(payload_bytes)
        while True:
            left = deadline - time.monotonic()
            if left <= 0:
                raise TimeoutError(f"streamlit board did not finish within {timeout:.0f}s")
            raw = ws.recv(timeout=left)
            if isinstance(raw, str):
                raise SchemaDriftError("unexpected text frame on streamlit stream")
            messages.append(raw)
            fm = ForwardMsg()
            fm.ParseFromString(raw)
            if fm.WhichOneof("type") == "script_finished":
                break

    snap: dict[str, Any] = {
        "server_version": None,
        "proto_version": streamlit.__version__,
        "elements": [],
        "finished": None,
    }
    for raw in messages:
        fm = ForwardMsg()
        fm.ParseFromString(raw)
        kind = fm.WhichOneof("type")
        if kind == "new_session":
            snap["server_version"] = fm.new_session.initialize.environment_info.streamlit_version
        elif kind == "script_finished":
            snap["finished"] = ForwardMsg.ScriptFinishedStatus.Name(fm.script_finished)
        elif kind == "delta" and fm.delta.WhichOneof("type") == "new_element":
            el = fm.delta.new_element
            et = el.WhichOneof("type")
            e = getattr(el, et)
            d: dict[str, Any] = {"type": et}
            if et in ("markdown", "html", "text", "heading", "alert"):
                d["body"] = getattr(e, "body", "")
            elif et == "metric":
                d["label"], d["body"] = e.label, e.body
            elif et == "selectbox":
                d["label"], d["options"] = e.label, list(e.options)
            elif et == "dataframe":
                tbl = pa.ipc.open_stream(e.arrow_data.data).read_all()
                keep = [n for n in tbl.schema.names if not n.startswith("__index_level_")]
                tbl = tbl.select(keep)
                cols = tbl.to_pydict()
                d["columns"] = keep
                d["rows"] = [
                    [
                        v.isoformat() if isinstance(v, (date, datetime)) else v
                        for v in (cols[c][i] for c in keep)
                    ]
                    for i in range(tbl.num_rows)
                ]
            snap["elements"].append(d)
    return snap


def parse_streamlit_snapshot(
    snapshot: dict[str, Any], today: date | None = None, source_name: str = "staffing-board"
) -> dict[str, Any]:
    """Parses a decoded Streamlit staffing board snapshot with fail-closed sanity checks."""
    today = today or date.today()
    finished = snapshot.get("finished")
    if finished and finished != "FINISHED_SUCCESSFULLY":
        raise SchemaDriftError(f"board script did not finish cleanly: {finished}")

    tables = _extract_tables(snapshot)
    pool_tables = [
        t
        for t in tables
        if len(_table_header(t)) >= 3
        and _table_header(t)[0] == "姓名"
        and _table_header(t)[1] in ("标签", "技能标签")
        and any(h.startswith("未来") for h in _table_header(t)[2:])
    ]
    if len(pool_tables) != 1:
        raise SchemaDriftError(f"expected 1 pool schedule table, found {len(pool_tables)}")
    pool_tbl = pool_tables[0]
    headers = _table_header(pool_tbl)
    week_ix = next(i for i, h in enumerate(headers) if h.startswith("未来"))
    m = _WEEK0_RE.search(headers[week_ix])
    if not m:
        raise SchemaDriftError(f"pool schedule header missing 'MM/DD 起': {headers[week_ix]!r}")
    week0 = resolve_mmdd(int(m.group(1)), int(m.group(2)), today)

    people: list[dict[str, Any]] = []
    for row in pool_tbl[1:]:
        if len(row) <= week_ix:
            continue
        name_cell = row[0]
        name = (name_cell["bold"][0] if name_cell["bold"] else name_cell["text"].split("·")[0]).strip()
        if not name:
            continue
        leave = None
        for sp in name_cell["spans"]:
            if "off" in sp["cls"]:
                txt = sp["text"].strip().lstrip("·").strip()
                if txt:
                    leave = txt
        tags = [sp["text"].strip() for sp in row[1]["spans"] if "tag" in sp["cls"] and sp["text"].strip()]
        week_locks: dict[str, int] = {}
        expected = week0
        for col_i, sp in enumerate(row[week_ix]["spans"]):
            title = sp.get("title") or ""
            cm = _CELL_RE.match(title)
            if not cm:
                raise SchemaDriftError(f"pool row {name!r} week {col_i}: unexpected cell title {title!r}")
            cell_start = resolve_mmdd(int(cm.group(1)), int(cm.group(2)), expected)
            if cell_start != expected:
                raise SchemaDriftError(f"pool row {name!r} week {col_i}: expected {expected}, got {cell_start}")
            rest = cm.group(5)
            if rest == "空闲":
                week_locks[cell_start.isoformat()] = 0
            else:
                lm = _LOCKED_RE.match(rest)
                if not lm:
                    raise SchemaDriftError(f"pool row {name!r} week {col_i}: unexpected lock text {rest!r}")
                week_locks[cell_start.isoformat()] = int(lm.group(1))
            expected = expected + timedelta(days=7)
        people.append(
            {
                "name": name,
                "leave": leave,
                "tags": tags,
                "in_pool": True,
                "week_locks": week_locks,
            }
        )

    booking_dfs = [
        el
        for el in snapshot.get("elements", [])
        if el.get("type") == "dataframe" and all(c in (el.get("columns") or []) for c in BOOKING_COLUMNS)
    ]
    if len(booking_dfs) != 1:
        raise SchemaDriftError(f"expected 1 预定清单 dataframe, found {len(booking_dfs)}")
    bdf = booking_dfs[0]
    col_ix = {c: i for i, c in enumerate(bdf["columns"])}
    bookings: list[dict[str, Any]] = []
    for row in bdf.get("rows") or []:
        person = str(row[col_ix["资源"]] or "").strip()
        project = str(row[col_ix["项目"]] or "").strip()
        if not person or not project:
            continue
        bookings.append(
            {
                "person": person,
                "project": project,
                "start": parse_date_iso(row[col_ix["开始"]]),
                "end": parse_date_iso(row[col_ix["结束"]]),
                "weeks": int(row[col_ix["周数"]] or 1),
                "pct": parse_pct(row[col_ix["投入%"]]),
                "status": normalize_booking_status(str(row[col_ix["状态"]] or "")),
                "booker": str(row[col_ix["预定人"]] or "").strip() or None,
            }
        )

    projects_by_name: dict[str, dict[str, Any]] = {}
    for el in snapshot.get("elements", []):
        if el.get("type") == "selectbox" and el.get("label") == "项目":
            for opt in el.get("options") or []:
                om = _OPTION_RE.match(str(opt))
                if om:
                    code, pname, arch = om.group(1).strip(), om.group(2).strip(), (om.group(3) or "").strip()
                    projects_by_name[pname] = {
                        "name": pname,
                        "code": code or None,
                        "architect": arch or None,
                    }
    for b in bookings:
        projects_by_name.setdefault(b["project"], {"name": b["project"]})

    payload = {
        "source": source_name,
        "snapshot_at": utc_now_iso(),
        "week0": week0.isoformat(),
        "warnings": [],
        "people": people,
        "bookings": bookings,
        "projects": list(projects_by_name.values()),
        "posts": [],
    }
    validate_normalized_payload(payload)
    return payload


# ---------------------------------------------------------------------------
# Snapshot persistence + NDJSON emission
# ---------------------------------------------------------------------------

def save_raw_snapshot(raw_bytes: bytes, ut_home: str, source_name: str) -> tuple[str, Path | None]:
    digest = hashlib.sha256(raw_bytes).hexdigest()
    if not ut_home:
        return digest, None
    snap_dir = Path(ut_home) / "snapshots" / "staffing"
    snap_dir.mkdir(parents=True, exist_ok=True)
    ts = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    out_path = snap_dir / f"{source_name}-{ts}-{digest[:10]}.json"
    out_path.write_bytes(raw_bytes)
    # Keep last 12 raw snapshots to avoid disk bloat.
    files = sorted(snap_dir.glob(f"{source_name}-*.json"), key=lambda p: p.stat().st_mtime, reverse=True)
    for stale in files[12:]:
        try:
            stale.unlink()
        except OSError:
            pass
    return digest, out_path


def render_overview_markdown(payload: dict[str, Any]) -> str:
    week0 = date.fromisoformat(payload["week0"])
    week0_end = week0 + timedelta(days=6)
    by_person: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for b in payload["bookings"]:
        s = date.fromisoformat(b["start"])
        e = date.fromisoformat(b["end"])
        if s <= week0_end and e >= week0:
            by_person[b["person"]].append(b)
    idle, over, leave = [], [], []
    for p in payload["people"]:
        name = p["name"]
        if p.get("leave") or p.get("employment_status") == "on_leave":
            leave.append(f"{name}({p.get('leave') or '休假'})")
            continue
        slots = by_person.get(name, [])
        tot = sum(int(x["pct"]) for x in slots)
        if not slots:
            idle.append(name)
        elif tot > 100 or len(slots) >= 3:
            over.append(f"{name}({tot}%/{len(slots)}项)")
    lines = [
        f"快照时间：{payload.get('snapshot_at') or '-'} · 基准周：{payload['week0']}（来源：{payload.get('source') or 'staffing'}）",
        f"池内人数：{len(payload['people'])} · 预定条数：{len(payload['bookings'])} · 涉及项目：{len(payload['projects'])}",
        f"本周过载（{len(over)}）：{', '.join(over[:15]) or '无'}",
        f"本周空闲（{len(idle)}）：{', '.join(idle[:15]) or '无'}",
        f"休假（{len(leave)}）：{', '.join(leave[:15]) or '无'}",
    ]
    return "\n".join(lines)


def build_ndjson_record(payload: dict[str, Any], raw_sha: str, url: str | None = None) -> dict[str, Any]:
    payload["raw_snapshot_sha256"] = raw_sha
    cursor = f"{payload['week0']}|{raw_sha[:16]}"
    return {
        "id": "staffing-snapshot",
        "kind": "staffing_snapshot",
        "title": f"[Staffing] 人员排期与投入负载快照（{payload['week0']} 起）",
        "summary": (
            f"池内 {len(payload['people'])} 人 · 预定 {len(payload['bookings'])} 条 · "
            f"项目 {len(payload['projects'])} 个"
        ),
        "body": render_overview_markdown(payload),
        "url": url,
        "ts": payload.get("snapshot_at") or utc_now_iso(),
        "category": "note",
        "emit_project_event": False,
        "cursor": cursor,
        "staffing_payload": payload,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Read-only Staffing NDJSON collector for UnTread")
    parser.add_argument("--json-file", default=os.environ.get("STAFFING_JSON_FILE", ""))
    parser.add_argument("--json-url", default=os.environ.get("STAFFING_JSON_URL", ""))
    parser.add_argument("--sqlite", default=os.environ.get("STAFFING_SQLITE_PATH", ""))
    parser.add_argument("--streamlit-url", default=os.environ.get("STAFFING_STREAMLIT_URL", ""))
    parser.add_argument("--source-name", default=os.environ.get("UT_SOURCE_ID", "staffing"))
    parser.add_argument("--tz", default=os.environ.get("STAFFING_TZ", DEFAULT_TZ))
    parser.add_argument("--timeout", type=float, default=float(os.environ.get("STAFFING_TIMEOUT", "90")))
    args = parser.parse_args(argv)

    ut_home = os.environ.get("UT_HOME", "").strip()
    prev_cursor = os.environ.get("UT_SOURCE_CURSOR", "").strip()
    url_ref: str | None = None

    if args.json_file:
        payload, raw_bytes = load_from_json_file(Path(args.json_file))
    elif args.json_url:
        url_ref = args.json_url
        payload, raw_bytes = load_from_json_url(args.json_url, timeout=args.timeout)
    elif args.sqlite:
        payload, raw_bytes = load_from_pmw_sqlite(Path(args.sqlite), source_name=args.source_name)
    elif args.streamlit_url:
        url_ref = args.streamlit_url
        snap = fetch_streamlit_snapshot(args.streamlit_url, tz_name=args.tz, timeout=args.timeout)
        raw_bytes = json.dumps(snap, ensure_ascii=False, sort_keys=True).encode("utf-8")
        # Persist raw snapshot BEFORE structural sanity check (fail-closed audit trail).
        raw_sha, _ = save_raw_snapshot(raw_bytes, ut_home, args.source_name)
        payload = parse_streamlit_snapshot(snap, source_name=args.source_name)
        validate_normalized_payload(payload)
        record = build_ndjson_record(payload, raw_sha, url=url_ref)
        if prev_cursor and record["cursor"] == prev_cursor:
            return 0
        sys.stdout.write(json.dumps(record, ensure_ascii=False) + "\n")
        return 0
    else:
        sys.stderr.write(
            "staffing-collector: configure one of --json-file / --json-url / --sqlite / --streamlit-url "
            "(or STAFFING_JSON_FILE / STAFFING_JSON_URL / STAFFING_SQLITE_PATH / STAFFING_STREAMLIT_URL)\n"
        )
        return 2

    # Persist raw snapshot BEFORE structural sanity check (fail-closed audit trail).
    raw_sha, _ = save_raw_snapshot(raw_bytes, ut_home, args.source_name)
    if "source" not in payload or not payload["source"]:
        payload["source"] = args.source_name
    if "snapshot_at" not in payload or not payload["snapshot_at"]:
        payload["snapshot_at"] = utc_now_iso()
    validate_normalized_payload(payload)

    record = build_ndjson_record(payload, raw_sha, url=url_ref)
    if prev_cursor and record["cursor"] == prev_cursor:
        return 0
    sys.stdout.write(json.dumps(record, ensure_ascii=False) + "\n")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        sys.stderr.write(f"staffing-collector error: {exc}\n")
        sys.exit(1)
