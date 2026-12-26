"""Unit tests for deploy/v030/plugins/staffing-collector.py (all synthetic/fictitious data)."""

from __future__ import annotations

from datetime import date
import importlib.util
import io
import json
import os
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest.mock import patch

PLUGIN_PATH = Path(__file__).resolve().parents[1] / "staffing-collector.py"
SPEC = importlib.util.spec_from_file_location("staffing_collector", PLUGIN_PATH)
assert SPEC and SPEC.loader
MOD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MOD)


class _FakeWidgetStates:
    def __init__(self, widgets: list[str]) -> None:
        self.widgets = widgets


class _FakeRerun:
    def __init__(self, widgets: list[str]) -> None:
        self.widget_states = _FakeWidgetStates(widgets)


class _FakeBackMsg:
    def __init__(self, msg_type: str = "rerun_script", widgets: list[str] | None = None) -> None:
        self._type = msg_type
        self.rerun_script = _FakeRerun(widgets or [])

    def WhichOneof(self, _field: str) -> str:
        return self._type

    def SerializeToString(self) -> bytes:
        return b"ok-readonly"


class StaffingCollectorTests(unittest.TestCase):
    def test_readonly_guard_blocks_mutations(self) -> None:
        self.assertEqual(MOD.guard_readonly_backmsg(_FakeBackMsg()), b"ok-readonly")
        with self.assertRaises(MOD.ReadOnlyViolation):
            MOD.guard_readonly_backmsg(_FakeBackMsg(msg_type="stop_script"))
        with self.assertRaises(MOD.ReadOnlyViolation):
            MOD.guard_readonly_backmsg(_FakeBackMsg(widgets=["button_submit"]))

    def test_json_file_mode_saves_snapshot_emits_ndjson_and_honors_cursor(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            home = Path(td) / "ut-home"
            src_json = Path(td) / "staffing.json"
            src_json.write_text(
                json.dumps(
                    {
                        "week0": "2026-12-21",
                        "people": [
                            {"name": "Alice Chen", "tags": ["Rust", "FMS"], "in_pool": True},
                            {"name": "Bob Wu", "tags": ["Arch"], "in_pool": True},
                        ],
                        "bookings": [
                            {
                                "person": "Alice Chen",
                                "project": "Harbor FMS",
                                "start": "2026-12-21",
                                "end": "2027-01-10",
                                "pct": 80,
                                "status": "已确认",
                            }
                        ],
                        "projects": [{"name": "Harbor FMS", "code": "PRJ26001", "architect": "Bob Wu"}],
                    }
                ),
                encoding="utf-8",
            )
            buf = io.StringIO()
            with patch.dict(os.environ, {"UT_HOME": str(home), "UT_SOURCE_CURSOR": ""}), patch("sys.stdout", buf):
                rc = MOD.main(["--json-file", str(src_json), "--source-name", "unit-staffing"])
            self.assertEqual(rc, 0)
            lines = [ln for ln in buf.getvalue().splitlines() if ln.strip()]
            self.assertEqual(len(lines), 1)
            rec = json.loads(lines[0])
            self.assertEqual(rec["kind"], "staffing_snapshot")
            self.assertEqual(rec["staffing_payload"]["bookings"][0]["status"], "confirmed")
            self.assertTrue(list((home / "snapshots" / "staffing").glob("unit-staffing-*.json")))

            # Second run with identical cursor emits nothing.
            buf2 = io.StringIO()
            with patch.dict(os.environ, {"UT_HOME": str(home), "UT_SOURCE_CURSOR": rec["cursor"]}), patch("sys.stdout", buf2):
                rc2 = MOD.main(["--json-file", str(src_json), "--source-name", "unit-staffing"])
            self.assertEqual(rc2, 0)
            self.assertEqual(buf2.getvalue().strip(), "")

    def test_schema_drift_fails_closed_after_persisting_raw_snapshot(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            home = Path(td) / "ut-home"
            bad_json = Path(td) / "bad.json"
            bad_json.write_text(json.dumps({"week0": "bad-date", "people": [], "bookings": [], "projects": []}), encoding="utf-8")
            with patch.dict(os.environ, {"UT_HOME": str(home)}):
                with self.assertRaises(MOD.SchemaDriftError):
                    MOD.main(["--json-file", str(bad_json), "--source-name", "drift-test"])
            # Raw snapshot was still saved for postmortem before rejecting.
            self.assertTrue(list((home / "snapshots" / "staffing").glob("drift-test-*.json")))

    def test_streamlit_snapshot_parser_and_drift_detection(self) -> None:
        html_table = (
            "<table>"
            "<tr><th>姓名</th><th>标签</th><th>未来 9 个月（12/21 起，一格一周）</th></tr>"
            "<tr>"
            "<td><b>Alice Chen</b></td>"
            "<td><span class='tag'>Rust</span><span class='tag'>FMS</span></td>"
            "<td><span class='wk' title='12/21~12/27 锁定 1/3：Harbor FMS✅'>1</span>"
            "<span class='wk' title='12/28~01/03 空闲'>0</span></td>"
            "</tr>"
            "<tr>"
            "<td><b>Carol Lin</b><span class='off'>· 产假</span></td>"
            "<td><span class='tag'>QA</span></td>"
            "<td><span class='wk' title='12/21~12/27 空闲'>0</span>"
            "<span class='wk' title='12/28~01/03 空闲'>0</span></td>"
            "</tr>"
            "</table>"
        )
        snap = {
            "finished": "FINISHED_SUCCESSFULLY",
            "elements": [
                {"type": "html", "body": html_table},
                {
                    "type": "dataframe",
                    "columns": list(MOD.BOOKING_COLUMNS),
                    "rows": [["Alice Chen", "Harbor FMS", "2026-12-21", "2026-12-27", 1, "80%", "已确认✅", "PM"]],
                },
                {"type": "selectbox", "label": "项目", "options": ["PRJ26001 · Harbor FMS（Bob Wu）"]},
            ],
        }
        parsed = MOD.parse_streamlit_snapshot(snap, today=date(2026, 12, 23))
        self.assertEqual(parsed["week0"], "2026-12-21")
        self.assertEqual(len(parsed["people"]), 2)
        self.assertEqual(parsed["people"][1]["leave"], "产假")
        self.assertEqual(parsed["bookings"][0]["pct"], 80)
        self.assertEqual(parsed["projects"][0]["code"], "PRJ26001")
        self.assertEqual(parsed["projects"][0]["architect"], "Bob Wu")

        # Missing dataframe triggers SchemaDriftError.
        broken = {"finished": "FINISHED_SUCCESSFULLY", "elements": [{"type": "html", "body": html_table}]}
        with self.assertRaises(MOD.SchemaDriftError):
            MOD.parse_streamlit_snapshot(broken, today=date(2026, 12, 23))

    def test_pmw_sqlite_readonly_import(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            db = Path(td) / "pmw.sqlite3"
            conn = sqlite3.connect(db)
            conn.executescript(
                """
                CREATE TABLE collect_run(id INTEGER PRIMARY KEY, source TEXT, status TEXT, ended_at TEXT, detail TEXT);
                CREATE TABLE staffing_person(run_id INTEGER, name TEXT, leave TEXT, tags TEXT);
                CREATE TABLE staffing_booking(run_id INTEGER, person TEXT, project TEXT, start_date TEXT, end_date TEXT, weeks INTEGER, pct INTEGER, status TEXT, booker TEXT);
                CREATE TABLE staffing_project(run_id INTEGER, name TEXT, code TEXT, architect TEXT, backup TEXT, people_now INTEGER, effort_now REAL, pw_ahead REAL, pw_past REAL);
                INSERT INTO collect_run VALUES (7, 'staffing', 'ok', '2026-12-26T08:00:00Z', '{"week0":"2026-12-21"}');
                INSERT INTO staffing_person VALUES (7, 'Alice Chen', NULL, '["Rust"]');
                INSERT INTO staffing_booking VALUES (7, 'Alice Chen', 'Harbor FMS', '2026-12-21', '2026-12-27', 1, 100, '已确认', 'PM');
                INSERT INTO staffing_project VALUES (7, 'Harbor FMS', 'PRJ26001', 'Bob Wu', NULL, 1, 1.0, 2.0, 1.0);
                """
            )
            conn.commit()
            conn.close()

            payload, _ = MOD.load_from_pmw_sqlite(db)
            MOD.validate_normalized_payload(payload)
            self.assertEqual(payload["week0"], "2026-12-21")
            self.assertEqual(len(payload["bookings"]), 1)
            self.assertEqual(payload["projects"][0]["code"], "PRJ26001")


if __name__ == "__main__":
    unittest.main()
