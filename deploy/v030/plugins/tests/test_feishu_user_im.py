#!/usr/bin/env python3
"""Unit tests for deploy/v030/plugins/feishu-user-im.py."""

from __future__ import annotations

import importlib.util
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

PLUGIN_PATH = Path(__file__).resolve().parents[1] / "feishu-user-im.py"


def _load_plugin():
    spec = importlib.util.spec_from_file_location("feishu_user_im", PLUGIN_PATH)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def _write_fake_lark_cli(directory: Path, body: str) -> Path:
    path = directory / "fake-lark-cli"
    path.write_text("#!/usr/bin/env python3\n" + body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


class FeishuUserImTests(unittest.TestCase):
    def setUp(self) -> None:
        self.mod = _load_plugin()
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def _group_cfg(self, **overrides):
        cfg = self.mod.load_config(
            PLUGIN_PATH,
            {
                "FEISHU_USER_IM_INCLUDE_P2P": "0",
                "FEISHU_USER_IM_INCLUDE_GROUPS": "1",
                "FEISHU_USER_IM_CHAT_PAGE_SIZE": "20",
                "FEISHU_USER_IM_MAX_GROUP_PAGES": "3",
                "FEISHU_USER_IM_MAX_GROUPS": "50",
            },
        )
        cfg.update(overrides)
        return cfg

    def test_group_after_twentieth_is_discovered_by_pagination(self) -> None:
        calls = []

        def fake_run_lark_json(cfg, args, *, deadline=None):
            token = args[args.index("--page-token") + 1] if "--page-token" in args else ""
            calls.append(token)
            if token == "":
                chats = [
                    {"chat_id": f"oc_group_{index:02d}", "name": f"Group {index:02d}", "chat_mode": "group"}
                    for index in range(1, 21)
                ]
                return {"data": {"chats": chats, "has_more": True, "page_token": "page-2"}}, None
            return {
                "data": {
                    "chats": [{"chat_id": "oc_group_21", "name": "Group 21", "chat_mode": "group"}],
                    "has_more": False,
                }
            }, None

        with mock.patch.object(self.mod, "run_lark_json", side_effect=fake_run_lark_json):
            targets = self.mod.discover_chats(self._group_cfg())

        ids = [target["chat_id"] for target in targets]
        self.assertIn("oc_group_21", ids)
        self.assertEqual(calls, ["", "page-2"])

    def test_priority_chat_is_discovered_even_when_not_listed(self) -> None:
        def fake_run_lark_json(cfg, args, *, deadline=None):
            return {"data": {"chats": [], "has_more": False}}, None

        cfg = self._group_cfg(priority_chat_ids=["oc_priority_unlisted"])
        with mock.patch.object(self.mod, "run_lark_json", side_effect=fake_run_lark_json):
            targets = self.mod.discover_chats(cfg)

        self.assertEqual(
            targets,
            [{"chat_id": "oc_priority_unlisted", "chat_type": "group", "name": "oc_priority_unlisted"}],
        )

    def test_exclude_chat_ids_filters_paginated_groups(self) -> None:
        def fake_run_lark_json(cfg, args, *, deadline=None):
            return {
                "data": {
                    "chats": [
                        {"chat_id": "oc_noise", "name": "Noise", "chat_mode": "group"},
                        {"chat_id": "oc_keep", "name": "Keep", "chat_mode": "group"},
                    ],
                    "has_more": False,
                }
            }, None

        cfg = self._group_cfg(exclude_chat_ids={"oc_noise"})
        with mock.patch.object(self.mod, "run_lark_json", side_effect=fake_run_lark_json):
            targets = self.mod.discover_chats(cfg)

        self.assertEqual([target["chat_id"] for target in targets], ["oc_keep"])

    def test_p2p_forced_private_self_group_standard_and_cursor_dedupe(self) -> None:
        fake_cli = _write_fake_lark_cli(
            self.root,
            r"""
import json, sys
args = sys.argv[1:]
if "+chat-list" in args:
    if "p2p" in args:
        print(json.dumps({
            "data": {
                "chats": [
                    {"chat_id": "oc_dm_peer_1", "name": "张老板私聊", "chat_mode": "p2p", "chat_status": "normal"}
                ]
            }
        }))
    else:
        print(json.dumps({
            "data": {
                "chats": [
                    {"chat_id": "oc_grp_work_1", "name": "PoF 现场交付群", "chat_mode": "group", "chat_status": "normal"},
                    {"chat_id": "oc_grp_bot_skip", "name": "Bot 通知群", "chat_mode": "group", "chat_status": "normal"}
                ]
            }
        }))
elif "+chat-messages-list" in args:
    cid = args[args.index("--chat-id") + 1]
    if cid == "oc_dm_peer_1":
        print(json.dumps({
            "data": {
                "messages": [
                    {
                        "message_id": "om_dm_1",
                        "msg_type": "text",
                        "create_time": "1797800001000",
                        "sender": {"id": "ou_peer_1", "name": "王总"},
                        "content": "{\"text\":\"合同底价仅限我们两人知晓\"}",
                        "deleted": False,
                    },
                    {
                        "message_id": "om_dm_recalled",
                        "msg_type": "text",
                        "create_time": "1797800002000",
                        "sender": {"id": "ou_peer_1", "name": "王总"},
                        "content": "recalled",
                        "deleted": True,
                    },
                ]
            }
        }))
    elif cid == "oc_grp_work_1":
        print(json.dumps({
            "data": {
                "messages": [
                    {
                        "message_id": "om_grp_1",
                        "msg_type": "text",
                        "create_time": "1797800005000",
                        "sender": {"id": "ou_eng_1", "name": "李工"},
                        "content": "PoF 岸桥联调完成，准备验收。",
                        "deleted": False,
                    }
                ]
            }
        }))
    else:
        sys.stderr.write("unexpected bot chat polled\n")
        sys.exit(2)
""",
        )

        env = {
            "PATH": os.environ.get("PATH", ""),
            "UT_HOME": str(self.root / "ut-home"),
            "LARK_CLI_BIN": str(fake_cli),
            "FEISHU_USER_IM_BOT_CHATS": "oc_grp_bot_skip",
        }
        # First run: emits 1 p2p (private_self) + 1 group (standard); skips recalled & bot chat.
        p1 = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        lines1 = [json.loads(l) for l in p1.stdout.splitlines() if l.strip()]
        self.assertEqual(len(lines1), 2)

        by_type = {item["chat_type"]: item for item in lines1}
        p2p = by_type["p2p"]
        self.assertEqual(p2p["kind"], "feishu_dm")
        self.assertEqual(p2p["sensitivity"], "private_self")
        self.assertEqual(p2p["chat_id"], "oc_dm_peer_1")
        self.assertEqual(p2p["sender_id"], "ou_peer_1")
        self.assertEqual(p2p["sender_name"], "王总")
        self.assertEqual(p2p["message_id"], "om_dm_1")
        self.assertNotIn("project_hint", p2p)

        grp = by_type["group"]
        self.assertEqual(grp["kind"], "feishu_chat")
        self.assertEqual(grp["sensitivity"], "standard")
        self.assertEqual(grp["chat_id"], "oc_grp_work_1")
        self.assertEqual(grp["sender_id"], "ou_eng_1")
        self.assertEqual(grp["sender_name"], "李工")
        self.assertEqual(grp["message_id"], "om_grp_1")
        self.assertEqual(grp["project_hint"], "PoF 现场交付群")

        # Second run with same upstream output: cursor deduplicates all previously seen messages.
        p2 = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        lines2 = [json.loads(l) for l in p2.stdout.splitlines() if l.strip()]
        self.assertEqual(lines2, [])

    def test_single_chat_permission_error_warns_without_crashing_batch(self) -> None:
        fake_cli = _write_fake_lark_cli(
            self.root,
            r"""
import json, sys
args = sys.argv[1:]
if "+chat-list" in args:
    print(json.dumps({"chats": []}))
elif "+chat-messages-list" in args:
    cid = args[args.index("--chat-id") + 1]
    if cid == "oc_denied":
        sys.stderr.write("Permission denied (99991679)\n")
        sys.exit(3)
    print(json.dumps({
        "messages": [
            {
                "message_id": "om_ok_1",
                "msg_type": "text",
                "create_time": "1797800010000",
                "sender": {"id": "ou_ok_1", "name": "周工"},
                "content": "正常群消息",
            }
        ]
    }))
""",
        )
        env = {
            "PATH": os.environ.get("PATH", ""),
            "UT_HOME": str(self.root / "ut-home"),
            "LARK_CLI_BIN": str(fake_cli),
            "FEISHU_USER_IM_INCLUDE_P2P": "0",
            "FEISHU_USER_IM_GROUP_WHITELIST": "oc_denied,oc_allowed",
        }
        proc = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        lines = [json.loads(l) for l in proc.stdout.splitlines() if l.strip()]
        self.assertEqual(len(lines), 1)
        self.assertEqual(lines[0]["chat_id"], "oc_allowed")
        self.assertIn("oc_denied", proc.stderr)
        self.assertIn("WARN", proc.stderr)

    def test_missing_lark_cli_warns_and_exits_cleanly(self) -> None:
        env = {
            "PATH": os.environ.get("PATH", ""),
            "UT_HOME": str(self.root / "ut-home"),
            "LARK_CLI_BIN": "/nonexistent/lark-cli-missing",
        }
        proc = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0)
        self.assertEqual(proc.stdout.strip(), "")
        self.assertIn("not installed", proc.stderr)

    def test_timezone_parsing_naive_local_offset_and_epoch(self) -> None:
        from zoneinfo import ZoneInfo

        sh = ZoneInfo("Asia/Shanghai")
        # 2026-12-21 12:09 CST (+08:00) == 2026-12-21T04:09:00Z == 1797826140000 ms
        expected_iso = "2026-12-21T04:09:00Z"
        expected_ms = 1797826140000

        # 1) Naive string from lark-cli interpreted in local/configured timezone
        ts_naive_min = self.mod.parse_timestamp_ms("2026-12-21 12:09", default_tz=sh)
        self.assertEqual(ts_naive_min, expected_ms)
        self.assertEqual(self.mod.ms_to_iso(ts_naive_min), expected_iso)

        ts_naive_sec = self.mod.parse_timestamp_ms("2026-12-21 12:09:30", default_tz=sh)
        self.assertEqual(self.mod.ms_to_iso(ts_naive_sec), "2026-12-21T04:09:30Z")

        # 2) Explicit +08:00 offset MUST NOT be shifted twice
        ts_explicit_offset = self.mod.parse_timestamp_ms("2026-12-21T12:09:00+08:00", default_tz=sh)
        self.assertEqual(ts_explicit_offset, expected_ms)
        self.assertEqual(self.mod.ms_to_iso(ts_explicit_offset), expected_iso)

        # 3) Explicit UTC Z preserved directly
        ts_utc = self.mod.parse_timestamp_ms("2026-12-21T04:09:00Z", default_tz=sh)
        self.assertEqual(ts_utc, expected_ms)

        # 4) Epoch ms & seconds converted accurately
        self.assertEqual(self.mod.parse_timestamp_ms("1797826140000", default_tz=sh), expected_ms)
        self.assertEqual(self.mod.parse_timestamp_ms(1797826140, default_tz=sh), expected_ms)

    def test_end_to_end_feishu_im_tz_and_future_cursor_self_healing(self) -> None:
        fake_cli = _write_fake_lark_cli(
            self.root,
            r"""
import json, sys
args = sys.argv[1:]
if "+chat-list" in args:
    print(json.dumps({"data": {"chats": []}}))
elif "+chat-messages-list" in args:
    print(json.dumps({
        "data": {
            "messages": [
                {
                    "message_id": "om_tz_naive",
                    "msg_type": "text",
                    "create_time": "2026-12-21 12:09",
                    "sender": {"id": "ou_tz_1", "name": "陈工"},
                    "content": "北京时间 12:09 发的群消息",
                },
                {
                    "message_id": "om_tz_offset",
                    "msg_type": "text",
                    "create_time": "2026-12-21T12:10:00+08:00",
                    "sender": {"id": "ou_tz_1", "name": "陈工"},
                    "content": "带 +08:00 偏移的消息",
                },
            ]
        }
    }))
""",
        )
        ut_home = self.root / "ut-home"
        state_file = ut_home / "state" / "feishu-user-im-cursor.json"
        state_file.parent.mkdir(parents=True, exist_ok=True)
        # Seed a poisoned future cursor (+8h ahead) with one already-seen ID to verify self-healing.
        state_file.write_text(
            json.dumps(
                {
                    "version": 1,
                    "chats": {
                        "oc_tz_grp": {
                            "last_ts_ms": 4_102_444_800_000,  # year 2100 in the future
                            "seen_ids": ["om_already_seen"],
                        }
                    },
                }
            ),
            encoding="utf-8",
        )
        env = {
            "PATH": os.environ.get("PATH", ""),
            "UT_HOME": str(ut_home),
            "LARK_CLI_BIN": str(fake_cli),
            "FEISHU_IM_TZ": "Asia/Shanghai",
            "FEISHU_USER_IM_INCLUDE_P2P": "0",
            "FEISHU_USER_IM_GROUP_WHITELIST": "oc_tz_grp",
        }
        proc = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn("in the future", proc.stderr)
        lines = [json.loads(l) for l in proc.stdout.splitlines() if l.strip()]
        self.assertEqual(len(lines), 2)
        self.assertEqual(lines[0]["ts"], "2026-12-21T04:09:00Z")
        self.assertEqual(lines[1]["ts"], "2026-12-21T04:10:00Z")
        # Cursor watermark healed to true UTC ms (2026-12-21T04:10:00Z) while preserving seen_ids.
        saved = json.loads(state_file.read_text(encoding="utf-8"))
        self.assertEqual(saved["chats"]["oc_tz_grp"]["last_ts_ms"], 1797826200000)
        self.assertIn("om_already_seen", saved["chats"]["oc_tz_grp"]["seen_ids"])


if __name__ == "__main__":
    unittest.main()
