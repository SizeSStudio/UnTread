#!/usr/bin/env python3
"""Unit tests for deploy/v030/plugins/feishu-user-events.py."""

from __future__ import annotations

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

PLUGIN_PATH = Path(__file__).resolve().parents[1] / "feishu-user-events.py"

REQUIRED_SINK_KEYS = {
    "source_kind",
    "chat_id",
    "chat_type",
    "sender_id",
    "sender_name",
    "message_id",
    "title",
    "text",
    "ts",
    "sensitivity",
    "domain",
    "entity_id",
    "artifact_id",
    "op",
}


class FeishuUserEventsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def test_mock_stdin_normalizes_all_four_families_deduplicates_and_writes_sink_and_inbox(self) -> None:
        sink_path = self.root / "sink" / "events.ndjson"
        inbox_dir = self.root / "inbox"

        raw_events = [
            # 1a. Approval instance
            {
                "type": "approval.instance.status_changed_v4",
                "event_id": "evt_appr_inst_1",
                "timestamp": "1797800100000",
                "approval_code": "APPR-POF",
                "instance_code": "INST-9001",
                "status": "APPROVED",
                "operate_time": "1797800100000",
                "start_user": {"open_id": "ou_starter_1"},
            },
            # Duplicate of 1a -> must be deduplicated
            {
                "type": "approval.instance.status_changed_v4",
                "event_id": "evt_appr_inst_1",
                "timestamp": "1797800100000",
                "approval_code": "APPR-POF",
                "instance_code": "INST-9001",
                "status": "APPROVED",
            },
            # 1b. Approval task
            {
                "type": "approval.task.status_changed_v4",
                "event_id": "evt_appr_task_1",
                "timestamp": "1797800105000",
                "approval_code": "APPR-POF",
                "instance_code": "INST-9001",
                "task_id": "TASK-42",
                "status": "PENDING",
                "assigned_user": {"open_id": "ou_approver_1"},
            },
            # 2. Drive comment notice
            {
                "type": "drive.notice.comment_add_v1",
                "event_id": "evt_drive_1",
                "timestamp": "1797800110000",
                "file_token": "doccn_test_1",
                "file_type": "docx",
                "comment_id": "cmt_1",
                "reply_id": "rpl_1",
                "notice_type": "add_comment",
                "is_mentioned": True,
                "from_open_id": "ou_commenter_1",
            },
            # 3. Minutes generated
            {
                "type": "minutes.minute.generated_v1",
                "event_id": "evt_min_1",
                "timestamp": "1797800120000",
                "minute_token": "obcn_test_min_1",
                "title": "PoF 周例会纪要",
                "minute_source": {"source_type": "meeting", "source_entity_id": "mtg_1"},
            },
            # 4. Task update (native V2 envelope)
            {
                "header": {
                    "event_id": "evt_task_1",
                    "event_type": "task.task.update_user_access_v2",
                    "create_time": "1797800130000",
                },
                "event": {
                    "task_guid": "task-guid-99",
                    "event_types": ["task_create", "task_assignees_update"],
                },
            },
        ]
        stdin_text = "\n".join(json.dumps(e, ensure_ascii=False) for e in raw_events) + "\nnot-json-line\n"

        proc = subprocess.run(
            [
                sys.executable,
                str(PLUGIN_PATH),
                "--mock-stdin",
                "--sink-path",
                str(sink_path),
                "--inbox-dir",
                str(inbox_dir),
            ],
            input=stdin_text,
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn("malformed", proc.stderr)

        sink_lines = [json.loads(l) for l in sink_path.read_text(encoding="utf-8").splitlines() if l.strip()]
        self.assertEqual(len(sink_lines), 5)
        for ev in sink_lines:
            self.assertEqual(set(ev.keys()), REQUIRED_SINK_KEYS)
            self.assertTrue(ev["ts"].endswith("Z"))
            self.assertEqual(ev["sensitivity"], "standard")

        kinds = [ev["source_kind"] for ev in sink_lines]
        self.assertEqual(
            kinds,
            [
                "feishu_approval_instance",
                "feishu_approval_task",
                "feishu_drive_comment",
                "feishu_minutes",
                "feishu_task",
            ],
        )
        self.assertEqual(sink_lines[0]["op"], "updated")
        self.assertEqual(sink_lines[0]["sender_id"], "ou_starter_1")
        self.assertEqual(sink_lines[1]["op"], "added")
        self.assertIn("(@me)", sink_lines[2]["title"])
        self.assertIn("PoF 周例会纪要", sink_lines[3]["title"])
        self.assertEqual(sink_lines[4]["op"], "added")

        inbox_file = inbox_dir / "feishu-user-events.ndjson"
        self.assertTrue(inbox_file.is_file())
        inbox_lines = [json.loads(l) for l in inbox_file.read_text(encoding="utf-8").splitlines() if l.strip()]
        self.assertEqual(len(inbox_lines), 5)
        self.assertTrue(all("id" in x and "title" in x and "body" in x for x in inbox_lines))

    def test_dry_run_and_once_stops_after_first_event(self) -> None:
        sink_path = self.root / "should-not-exist.ndjson"
        stdin_text = (
            json.dumps(
                {
                    "type": "minutes.minute.generated_v1",
                    "event_id": "evt_1",
                    "timestamp": "1797800200000",
                    "minute_token": "obcn_1",
                    "title": "First minute",
                }
            )
            + "\n"
            + json.dumps(
                {
                    "type": "minutes.minute.generated_v1",
                    "event_id": "evt_2",
                    "timestamp": "1797800201000",
                    "minute_token": "obcn_2",
                    "title": "Second minute",
                }
            )
            + "\n"
        )
        proc = subprocess.run(
            [
                sys.executable,
                str(PLUGIN_PATH),
                "--mock-stdin",
                "--dry-run",
                "--once",
                "--sink-path",
                str(sink_path),
            ],
            input=stdin_text,
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertFalse(sink_path.exists())
        out_lines = [json.loads(l) for l in proc.stdout.splitlines() if l.strip()]
        self.assertEqual(len(out_lines), 1)
        self.assertEqual(out_lines[0]["message_id"], "evt_1")

    def test_naive_timestamp_uses_configured_local_timezone(self) -> None:
        import os

        stdin_text = (
            json.dumps(
                {
                    "type": "minutes.minute.generated_v1",
                    "event_id": "evt_tz_naive",
                    "timestamp": "2026-12-21 12:09",
                    "minute_token": "obcn_tz_1",
                    "title": "Naive local timestamp",
                }
            )
            + "\n"
            + json.dumps(
                {
                    "type": "minutes.minute.generated_v1",
                    "event_id": "evt_tz_offset",
                    "timestamp": "2026-12-21T12:09:00+08:00",
                    "minute_token": "obcn_tz_2",
                    "title": "Offset timestamp",
                }
            )
            + "\n"
        )
        env = dict(os.environ)
        env["FEISHU_IM_TZ"] = "Asia/Shanghai"
        proc = subprocess.run(
            [sys.executable, str(PLUGIN_PATH), "--mock-stdin", "--dry-run"],
            input=stdin_text,
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        out_lines = [json.loads(l) for l in proc.stdout.splitlines() if l.strip()]
        self.assertEqual(len(out_lines), 2)
        self.assertEqual(out_lines[0]["ts"], "2026-12-21T04:09:00Z")
        self.assertEqual(out_lines[1]["ts"], "2026-12-21T04:09:00Z")


if __name__ == "__main__":
    unittest.main()
