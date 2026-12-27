#!/usr/bin/env python3
"""Unit tests for deploy/v030/plugins/local-sessions.py."""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

PLUGIN_PATH = Path(__file__).resolve().parents[1] / "local-sessions.py"


class LocalSessionsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def _base_env(self) -> dict[str, str]:
        return {
            "PATH": os.environ.get("PATH", ""),
            "UT_HOME": str(self.root / "ut-home"),
            "LOCAL_SESSIONS_CLAUDE_DIR": str(self.root / "claude"),
            "LOCAL_SESSIONS_CODEX_DIR": str(self.root / "codex"),
            "LOCAL_SESSIONS_ORCA_AGY_DIR": str(self.root / "orca-agy"),
            "LOCAL_SESSIONS_ANTIGRAVITY_DIR": str(self.root / "antigravity"),
            # Never fall through to the real Alma store on the dev machine.
            "LOCAL_SESSIONS_ALMA_DB": str(self.root / "alma" / "chat_threads.db"),
        }

    def test_scans_all_four_tools_infers_project_respects_privacy_and_cursor_incrementally(self) -> None:
        # 1. Claude Code session in SStudioBot workspace (default private_self)
        claude_proj = self.root / "claude" / "-Users-dev-workspaces-SStudioBot-wave3a"
        claude_proj.mkdir(parents=True)
        claude_file = claude_proj / "sess-claude-1.jsonl"
        claude_file.write_text(
            "\n".join(
                [
                    json.dumps(
                        {
                            "type": "user",
                            "sessionId": "sess-claude-1",
                            "cwd": "/Users/dev/workspaces/SStudioBot/wave3a",
                            "gitBranch": "wave3a",
                            "timestamp": "2026-12-21T03:00:00Z",
                            "message": {"role": "user", "content": "帮我排查 event_sink 权限隔离边界"},
                        }
                    ),
                    json.dumps(
                        {
                            "type": "assistant",
                            "sessionId": "sess-claude-1",
                            "timestamp": "2026-12-21T03:02:00Z",
                            "message": {
                                "role": "assistant",
                                "content": [{"type": "text", "text": "已确认 p2p 强制标记 private_self。"}],
                            },
                        }
                    ),
                ]
            )
            + "\n",
            encoding="utf-8",
        )

        # Noise probe directory -> must be skipped
        noise_dir = self.root / "claude" / "-Users-dev-cache-probe-cwd"
        noise_dir.mkdir(parents=True)
        (noise_dir / "noise.jsonl").write_text(
            json.dumps({"type": "user", "message": {"role": "user", "content": "probe"}}) + "\n",
            encoding="utf-8",
        )

        # 2. Codex session mapped to explicit work project -> standard
        codex_dir = self.root / "codex" / "2026" / "12" / "21"
        codex_dir.mkdir(parents=True)
        codex_file = codex_dir / "rollout-codex-1.jsonl"
        codex_file.write_text(
            "\n".join(
                [
                    json.dumps(
                        {
                            "type": "session_meta",
                            "timestamp": "2026-12-21T03:10:00Z",
                            "payload": {
                                "session_id": "codex-pof-1",
                                "cwd": "/Users/dev/repos/PoF",
                                "git": {"branch": "main"},
                            },
                        }
                    ),
                    json.dumps(
                        {
                            "type": "response_item",
                            "timestamp": "2026-12-21T03:11:00Z",
                            "payload": {
                                "type": "message",
                                "role": "user",
                                "content": [{"type": "input_text", "text": "核对 PoF 码头联调清单"}],
                            },
                        }
                    ),
                    json.dumps(
                        {
                            "type": "response_item",
                            "timestamp": "2026-12-21T03:12:00Z",
                            "payload": {
                                "type": "message",
                                "role": "assistant",
                                "content": [{"type": "output_text", "text": "已完成 12 项检查，无阻塞。"}],
                            },
                        }
                    ),
                ]
            )
            + "\n",
            encoding="utf-8",
        )

        # 3. Orca Antigravity transcript
        orca_log = (
            self.root
            / "orca-agy"
            / "profile-1"
            / "brain"
            / "conv-orca-1"
            / ".system_generated"
            / "logs"
            / "transcript.jsonl"
        )
        orca_log.parent.mkdir(parents=True)
        orca_log.write_text(
            "\n".join(
                [
                    json.dumps(
                        {
                            "type": "USER_INPUT",
                            "created_at": "2026-12-21T03:20:00Z",
                            "content": "Command Working Directory: /Users/dev/workspaces/UnTread/feat-x\n<USER_REQUEST>\n整理本周架构复盘\n</USER_REQUEST>",
                        }
                    ),
                    json.dumps(
                        {
                            "type": "PLANNER_RESPONSE",
                            "created_at": "2026-12-21T03:21:00Z",
                            "content": "已输出架构复盘草稿。",
                        }
                    ),
                ]
            )
            + "\n",
            encoding="utf-8",
        )

        # 4. Standalone Antigravity transcript
        agy_log = (
            self.root
            / "antigravity"
            / "conv-agy-1"
            / ".system_generated"
            / "logs"
            / "transcript.jsonl"
        )
        agy_log.parent.mkdir(parents=True)
        agy_log.write_text(
            json.dumps(
                {
                    "type": "USER_INPUT",
                    "created_at": "2026-12-21T03:25:00Z",
                    "content": "个人读书笔记整理",
                }
            )
            + "\n",
            encoding="utf-8",
        )

        env = self._base_env()
        env["LOCAL_SESSIONS_WORK_PROJECTS"] = "PoF"

        # First run: all 4 valid sessions emitted (noise skipped).
        p1 = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        recs1 = {json.loads(l)["id"]: json.loads(l) for l in p1.stdout.splitlines() if l.strip()}
        self.assertEqual(
            set(recs1.keys()),
            {"claude:sess-claude-1", "codex:codex-pof-1", "orca:conv-orca-1", "antigravity:conv-agy-1"},
        )

        # Privacy & project_hint checks
        self.assertEqual(recs1["claude:sess-claude-1"]["project_hint"], "SStudioBot")
        self.assertEqual(recs1["claude:sess-claude-1"]["sensitivity"], "private_self")
        self.assertEqual(recs1["codex:codex-pof-1"]["project_hint"], "PoF")
        self.assertEqual(recs1["codex:codex-pof-1"]["sensitivity"], "standard")
        self.assertEqual(recs1["orca:conv-orca-1"]["project_hint"], "UnTread")
        self.assertEqual(recs1["orca:conv-orca-1"]["sensitivity"], "private_self")
        self.assertEqual(recs1["antigravity:conv-agy-1"]["sensitivity"], "private_self")
        self.assertNotIn("project_hint", recs1["antigravity:conv-agy-1"])

        # Second run with no file modifications -> 0 records emitted (cursor skips unchanged files).
        p2 = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertEqual(p2.stdout.strip(), "")

        # Appending a new turn to claude session updates size/mtime -> only that session re-emits.
        with claude_file.open("a", encoding="utf-8") as fh:
            fh.write(
                json.dumps(
                    {
                        "type": "user",
                        "sessionId": "sess-claude-1",
                        "timestamp": "2026-12-21T04:00:00Z",
                        "message": {"role": "user", "content": "补充一条新的测试断言"},
                    }
                )
                + "\n"
            )
        p3 = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        recs3 = [json.loads(l) for l in p3.stdout.splitlines() if l.strip()]
        self.assertEqual(len(recs3), 1)
        self.assertEqual(recs3[0]["id"], "claude:sess-claude-1")
        self.assertIn("补充一条新的测试断言", recs3[0]["body"])

    def test_config_project_rules_override_hint_and_sensitivity(self) -> None:
        cfg_file = self.root / "sessions-cfg.json"
        cfg_file.write_text(
            json.dumps(
                {
                    "project_rules": [
                        {
                            "match": "custom-repo-xyz",
                            "project_hint": "PRJ-9001",
                            "sensitivity": "standard",
                        }
                    ]
                }
            ),
            encoding="utf-8",
        )
        codex_dir = self.root / "codex"
        codex_dir.mkdir(parents=True)
        (codex_dir / "s1.jsonl").write_text(
            "\n".join(
                [
                    json.dumps(
                        {
                            "type": "session_meta",
                            "payload": {"session_id": "s1", "cwd": "/opt/work/custom-repo-xyz"},
                        }
                    ),
                    json.dumps(
                        {
                            "type": "event_msg",
                            "payload": {"type": "user_message", "message": "检查部署状态"},
                        }
                    ),
                ]
            )
            + "\n",
            encoding="utf-8",
        )
        env = self._base_env()
        env["LOCAL_SESSIONS_CONFIG"] = str(cfg_file)
        proc = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        recs = [json.loads(l) for l in proc.stdout.splitlines() if l.strip()]
        self.assertEqual(len(recs), 1)
        self.assertEqual(recs[0]["project_hint"], "PRJ-9001")
        self.assertEqual(recs[0]["sensitivity"], "standard")

    def test_naive_timestamp_uses_configured_local_timezone(self) -> None:
        codex_dir = self.root / "codex"
        codex_dir.mkdir(parents=True)
        (codex_dir / "tz.jsonl").write_text(
            "\n".join(
                [
                    json.dumps(
                        {
                            "type": "session_meta",
                            "timestamp": "2026-12-21 12:09",
                            "payload": {"session_id": "tz-1", "cwd": "/Users/dev/repos/PoF"},
                        }
                    ),
                    json.dumps(
                        {
                            "type": "event_msg",
                            "timestamp": "2026-12-21 12:09",
                            "payload": {"type": "user_message", "message": "本地时间测试"},
                        }
                    ),
                ]
            )
            + "\n",
            encoding="utf-8",
        )
        env = self._base_env()
        env["LOCAL_SESSIONS_TZ"] = "Asia/Shanghai"
        proc = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        recs = [json.loads(l) for l in proc.stdout.splitlines() if l.strip()]
        self.assertEqual(len(recs), 1)
        self.assertEqual(recs[0]["ts"], "2026-12-21T04:09:00Z")

    def test_filters_orca_automation_echoes_and_preserves_human_sessions(self) -> None:
        orca_base = self.root / "orca-agy" / "profile-1" / "brain"

        def write_orca_transcript(conv_id: str, lines: list[dict[str, object]]) -> None:
            p = orca_base / conv_id / ".system_generated" / "logs" / "transcript.jsonl"
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text("\n".join(json.dumps(x, ensure_ascii=False) for x in lines) + "\n", encoding="utf-8")

        echo_cases = [
            ("echo-auto", "[Orca sent this automation run. No person sent a new message.]\nCheck queue."),
            ("echo-bridge", "──── From: FEISHU-ORCA-BRIDGE (feishu-orca-bridge) (handoff) ────\nForward ping"),
            ("echo-peer", "──── From: ORCA_SESSION_ID:11142E4B-AB7F-43E9-B081-2D55A138FB86 ────\nWorker status"),
            ("echo-first-run", "[Orca: you are in your first run until your owner's first message here is handled.]"),
            ("echo-other-chats", "[Orca: your other chats active in the last 48 h, newest first.]"),
            ("echo-item", "[Orca: Item 15 is In progress but nothing is running for it.]"),
            ("echo-tidy", "Tidy-up: tidy your memory using your chats since your last tidy-up."),
            ("echo-worker", "You are working inside Orca, a multi-agent IDE. You are a dispatched worker.\nTask A"),
        ]
        for cid, prompt in echo_cases:
            write_orca_transcript(
                cid,
                [
                    {
                        "type": "USER_INPUT",
                        "created_at": "2026-12-23T08:00:00Z",
                        "content": f"<USER_REQUEST>\n{prompt}\n</USER_REQUEST>",
                    },
                    {
                        "type": "PLANNER_RESPONSE",
                        "created_at": "2026-12-23T08:01:00Z",
                        "content": "Done.",
                    },
                ],
            )

        # Assistant-only subagent log (zero USER_INPUT turns) -> must be skipped
        write_orca_transcript(
            "echo-subagent-no-user",
            [
                {
                    "type": "PLANNER_RESPONSE",
                    "created_at": "2026-12-23T08:02:00Z",
                    "content": "Image generated and sent to the caller agent.",
                }
            ],
        )

        # Genuine human-initiated Orca session -> MUST be preserved!
        write_orca_transcript(
            "human-orca-1",
            [
                {
                    "type": "USER_INPUT",
                    "created_at": "2026-12-23T09:00:00Z",
                    "content": "Command Working Directory: /Users/dev/workspaces/UnTread/main\n<USER_REQUEST>\n帮我复盘本周架构改动并列出风险项\n</USER_REQUEST>",
                },
                {
                    "type": "PLANNER_RESPONSE",
                    "created_at": "2026-12-23T09:02:00Z",
                    "content": "已梳理本周 3 项架构风险。",
                },
            ],
        )

        # Genuine human-initiated Claude session -> MUST be preserved!
        claude_dir = self.root / "claude" / "-Users-dev-workspaces-SStudioBot-main"
        claude_dir.mkdir(parents=True)
        (claude_dir / "human-claude-1.jsonl").write_text(
            json.dumps(
                {
                    "type": "user",
                    "sessionId": "human-claude-1",
                    "cwd": "/Users/dev/workspaces/SStudioBot/main",
                    "timestamp": "2026-12-23T09:05:00Z",
                    "message": {"role": "user", "content": "排查宏图谱人员过滤边界"},
                },
                ensure_ascii=False,
            )
            + "\n",
            encoding="utf-8",
        )

        env = self._base_env()
        proc = subprocess.run(
            [sys.executable, str(PLUGIN_PATH), "--dry-run"],
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        recs = [json.loads(l) for l in proc.stdout.splitlines() if l.strip()]
        ids = {r["id"] for r in recs}
        self.assertEqual(ids, {"orca:human-orca-1", "claude:human-claude-1"})


    def test_alma_threads_follow_active_path_and_drop_automation_and_incognito(self) -> None:
        import sqlite3

        db = self.root / "alma" / "chat_threads.db"
        db.parent.mkdir(parents=True)
        conn = sqlite3.connect(db)
        conn.executescript(
            """
            CREATE TABLE workspaces (id TEXT PRIMARY KEY, path TEXT);
            CREATE TABLE chat_threads (id TEXT PRIMARY KEY, title TEXT, metadata TEXT, created_at TEXT,
              updated_at TEXT, is_incognito INTEGER DEFAULT 0, workspace_id TEXT);
            CREATE TABLE chat_messages (id TEXT PRIMARY KEY, thread_id TEXT, message TEXT, metadata TEXT,
              timestamp TEXT);
            INSERT INTO workspaces VALUES
              ('w-scratch', '/Users/dev/Documents/Alma/2026-12-26/chat-abc'),
              ('w-repo', '/Users/dev/workspaces/HarborOps/main');
            """
        )

        def thread(tid: str, ws: str, meta: dict, incognito: int = 0) -> None:
            conn.execute(
                "INSERT INTO chat_threads VALUES (?,?,?,?,?,?,?)",
                (tid, f"title {tid}", json.dumps(meta), "2026-12-26T01:00:00Z", "2026-12-26T02:00:00Z", incognito, ws),
            )

        def msg(mid: str, tid: str, role: str, text: str, source: str | None, ts: str) -> None:
            meta = {"source": source} if source else {}
            conn.execute(
                "INSERT INTO chat_messages VALUES (?,?,?,?,?)",
                (mid, tid, json.dumps({"id": mid, "role": role, "parts": [{"type": "step-start"}, {"type": "text", "text": text}]}), json.dumps(meta), ts),
            )

        thread("t-human", "w-repo", {"activePath": ["m1", "m2b"]})
        msg("m1", "t-human", "user", "梳理码头排班的风险", "app", "2026-12-26T01:00:00Z")
        msg("m2a", "t-human", "assistant", "旧回答（被重新生成）", None, "2026-12-26T01:01:00Z")
        msg("m2b", "t-human", "assistant", "列出 3 项风险", None, "2026-12-26T01:02:00Z")
        thread("t-scratch", "w-scratch", {})
        msg("s1", "t-scratch", "user", "随手问一句", "app", "2026-12-26T01:00:00Z")
        msg("s2", "t-scratch", "assistant", "好的", None, "2026-12-26T01:00:30Z")
        thread("t-cron", "w-repo", {"isCron": True})
        msg("c1", "t-cron", "user", "定时巡检", "cron", "2026-12-26T01:00:00Z")
        thread("t-dispatch", "w-repo", {})
        msg("d1", "t-dispatch", "user", "派单回声", "dispatch", "2026-12-26T01:00:00Z")
        msg("d2", "t-dispatch", "assistant", "已执行", None, "2026-12-26T01:00:10Z")
        thread("t-incognito", "w-repo", {}, incognito=1)
        msg("i1", "t-incognito", "user", "隐身对话", "app", "2026-12-26T01:00:00Z")
        conn.commit()
        conn.close()

        env = self._base_env()
        env["LOCAL_SESSIONS_MAX_AGE_DAYS"] = "365"

        def run() -> list[dict[str, object]]:
            proc = subprocess.run([sys.executable, str(PLUGIN_PATH)], env=env, capture_output=True, text=True, check=True)
            return [json.loads(l) for l in proc.stdout.splitlines() if l.strip()]

        recs = {r["id"]: r for r in run()}
        self.assertEqual(set(recs), {"alma:t-human", "alma:t-scratch"})
        human = recs["alma:t-human"]
        self.assertEqual(human["sensitivity"], "private_self")
        self.assertIn("列出 3 项风险", human["body"])
        self.assertNotIn("旧回答", human["body"])
        self.assertEqual(human.get("project_hint"), "HarborOps")
        self.assertNotIn("project_hint", recs["alma:t-scratch"])
        self.assertNotIn("Workspace:", recs["alma:t-scratch"]["body"])
        # Unchanged threads are skipped by the per-thread cursor.
        self.assertEqual(run(), [])

    def test_strips_task_notification_in_claude_turns_and_skips_room_lane_title(self) -> None:
        claude_proj = self.root / "claude" / "-Users-dev-workspaces-MyProj"
        claude_proj.mkdir(parents=True)
        sess = claude_proj / "sess-task-notif.jsonl"
        rows = [
            {
                "type": "user",
                "cwd": "/Users/dev/workspaces/MyProj",
                "sessionId": "sess-task-notif",
                "timestamp": "2026-12-26T10:00:00Z",
                "message": {"content": "请检查构建流水线"},
            },
            {
                "type": "user",
                "timestamp": "2026-12-26T10:01:00Z",
                "message": {
                    "content": "<task-notification><task-id>t1</task-id><status>completed</status></task-notification> 真实补充说明"
                },
            },
            {
                "type": "assistant",
                "timestamp": "2026-12-26T10:02:00Z",
                "message": {"content": "流水线已核查完毕。"},
            },
        ]
        sess.write_text("\n".join(json.dumps(r, ensure_ascii=False) for r in rows) + "\n", encoding="utf-8")

        env = self._base_env()
        env["LOCAL_SESSIONS_MAX_AGE_DAYS"] = "365"
        proc = subprocess.run([sys.executable, str(PLUGIN_PATH)], env=env, capture_output=True, text=True, check=True)
        recs = [json.loads(l) for l in proc.stdout.splitlines() if l.strip()]
        self.assertEqual(len(recs), 1)
        self.assertNotIn("<task-notification>", recs[0]["body"])
        self.assertIn("真实补充说明", recs[0]["body"])


if __name__ == "__main__":
    unittest.main()
