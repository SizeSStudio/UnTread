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


if __name__ == "__main__":
    unittest.main()
