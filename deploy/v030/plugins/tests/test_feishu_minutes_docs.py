#!/usr/bin/env python3
"""Unit tests for deploy/v030/plugins/feishu-minutes-docs.py."""

from __future__ import annotations

import importlib.util
import json
import os
from pathlib import Path
import sqlite3
import stat
import subprocess
import sys
import tempfile
import unittest

PLUGIN_PATH = Path(__file__).resolve().parents[1] / "feishu-minutes-docs.py"


def _load_plugin():
    spec = importlib.util.spec_from_file_location("feishu_minutes_docs", PLUGIN_PATH)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def _write_fake_lark_cli(directory: Path, body: str) -> Path:
    path = directory / "fake-lark-cli"
    path.write_text("#!/usr/bin/env python3\n" + body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


def _create_mock_kb_db(db_path: Path, rows: list[tuple]) -> None:
    db_path.parent.mkdir(parents=True, exist_ok=True)
    con = sqlite3.connect(db_path)
    con.executescript(
        """
        CREATE TABLE artifacts(
            id TEXT PRIMARY KEY,
            kind TEXT NOT NULL,
            domain TEXT NOT NULL,
            entity_id TEXT,
            mount_id TEXT NOT NULL,
            title TEXT NOT NULL,
            mtime INTEGER NOT NULL,
            sensitivity TEXT NOT NULL DEFAULT 'standard'
        );
        CREATE TABLE chunks(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            artifact_id TEXT NOT NULL,
            raw_text TEXT NOT NULL
        );
        """
    )
    for art_id, kind, domain, entity_id, mount_id, title, mtime, sensitivity, raw_text in rows:
        con.execute(
            "INSERT INTO artifacts(id, kind, domain, entity_id, mount_id, title, mtime, sensitivity) "
            "VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            (art_id, kind, domain, entity_id, mount_id, title, mtime, sensitivity),
        )
        con.execute(
            "INSERT INTO chunks(artifact_id, raw_text) VALUES (?, ?)",
            (art_id, raw_text),
        )
    con.commit()
    con.close()


class FeishuMinutesDocsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.mod = _load_plugin()
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def test_minutes_timezone_parsing_zero_plus8h_offset(self) -> None:
        from zoneinfo import ZoneInfo

        sh = ZoneInfo("Asia/Shanghai")
        # 2026.12.21 11:00:06 Asia/Shanghai (+08:00) == 2026-12-21T03:00:06Z
        expected_iso = "2026-12-21T03:00:06Z"
        expected_ms = 1797822006000

        ts_dot = self.mod.parse_timestamp_ms("2026.12.21 11:00:06", default_tz=sh)
        self.assertEqual(ts_dot, expected_ms)
        self.assertEqual(self.mod.ms_to_iso(ts_dot), expected_iso)

        ts_cst = self.mod.parse_timestamp_ms("2026-12-21 11:00:06 CST", default_tz=sh)
        self.assertEqual(ts_cst, expected_ms)

        ts_offset = self.mod.parse_timestamp_ms("2026-12-21T11:00:06+08:00", default_tz=sh)
        self.assertEqual(ts_offset, expected_ms)

        ts_utc = self.mod.parse_timestamp_ms("2026-12-21T03:00:06Z", default_tz=sh)
        self.assertEqual(ts_utc, expected_ms)

    def test_minutes_collection_markdown_truncation_permission_tolerance_and_idempotency(self) -> None:
        fake_cli = _write_fake_lark_cli(
            self.root,
            r"""
import json, pathlib, sys
args = sys.argv[1:]
if "minutes" in args and "+search" in args:
    print(json.dumps({
        "ok": True,
        "data": {
            "has_more": False,
            "items": [
                {
                    "token": "obcn_ok_1",
                    "display_info": "12-21 | Weekly Force &amp; Review\n&lt;b&gt;关键词:&lt;/b&gt; 交付，釜山，合规\n所有者: 张三 开始时间: 2026.12.21 11:00:06 时长: 17 分 18 秒",
                    "meta_data": {
                        "app_link": "https://example.feishu.cn/minutes/obcn_ok_1",
                        "description": "所有者: 张三 开始时间: 2026.12.21 11:00:06 时长: 17 分 18 秒"
                    }
                },
                {
                    "token": "obcn_denied",
                    "display_info": "无权限会议",
                    "meta_data": {
                        "app_link": "https://example.feishu.cn/minutes/obcn_denied",
                        "description": "所有者: 李四 开始时间: 2026.12.21 09:00:00 时长: 10 分"
                    }
                },
                {
                    "token": "obcn_empty_desc",
                    "display_info": "无描述头会议",
                    "meta_data": {
                        "app_link": "https://example.feishu.cn/minutes/obcn_empty_desc",
                        "description": ""
                    }
                }
            ]
        }
    }))
elif "minutes" in args and "+detail" in args:
    tok = args[args.index("--minute-tokens") + 1]
    out_dir = pathlib.Path(args[args.index("--output-dir") + 1])
    if tok == "obcn_denied":
        print(json.dumps({
            "ok": False,
            "error": {"type": "permission", "message": "No permission for minute"}
        }))
        sys.exit(0)
    if tok == "obcn_ok_1":
        tdir = out_dir / "artifact-ok"
        tdir.mkdir(parents=True, exist_ok=True)
        tfile = tdir / "transcript.txt"
        tfile.write_text("2026-12-21 11:00:06 CST|17min 18s\n\n" + ("逐字稿测试句子。\n" * 200), encoding="utf-8")
        print(json.dumps({
            "ok": True,
            "data": {
                "minutes": [{
                    "minute_token": "obcn_ok_1",
                    "title": "12-21 | Weekly Force &amp; Review",
                    "artifacts": {
                        "summary": "本周完成釜山现场联调，确认合规验收节点。",
                        "todos": [{"content": "补充测试报告", "assignee": "张三"}],
                        "chapters": [{
                            "start_ms": "4000",
                            "stop_ms": "138000",
                            "title": "交付与风险通报",
                            "summary_content": "釜山现场联调进展顺利。"
                        }],
                        "keywords": ["交付", "釜山", "合规"],
                        "transcript_file": str(tfile)
                    }
                }]
            }
        }))
    elif tok == "obcn_empty_desc":
        tdir = out_dir / "artifact-empty"
        tdir.mkdir(parents=True, exist_ok=True)
        tfile = tdir / "transcript.txt"
        tfile.write_text("2026-12-19 15:30:00 CST|22min 10s\n\nSpeaker 1 00:00:01\n本地化方案评审。", encoding="utf-8")
        print(json.dumps({
            "ok": True,
            "data": {
                "minutes": [{
                    "minute_token": "obcn_empty_desc",
                    "title": "无描述头会议",
                    "artifacts": {
                        "summary": "讨论本地化方案。",
                        "todos": [],
                        "chapters": [],
                        "keywords": ["本地化"],
                        "transcript_file": str(tfile)
                    }
                }]
            }
        }))
""",
        )

        ut_home = self.root / "ut-home"
        tmp_base = self.root / "minutes-tmp"
        env = {
            "PATH": os.environ.get("PATH", ""),
            "UT_HOME": str(ut_home),
            "LARK_CLI_BIN": str(fake_cli),
            "FEISHU_DOCS_ENABLED": "0",
            "FEISHU_MINUTES_TZ": "Asia/Shanghai",
            "FEISHU_MINUTES_TMP_DIR": str(tmp_base),
            "FEISHU_MINUTES_MAX_TRANSCRIPT_CHARS": "1000",
        }

        # Dry-run should emit records without writing cursor state.
        p_dry = subprocess.run(
            [sys.executable, str(PLUGIN_PATH), "--dry-run"],
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        state_file = ut_home / "state" / "feishu-minutes-docs-cursor.json"
        self.assertFalse(state_file.exists())
        dry_lines = [json.loads(l) for l in p_dry.stdout.splitlines() if l.strip()]
        self.assertEqual(len(dry_lines), 2)
        self.assertIn("obcn_denied", p_dry.stderr)
        self.assertIn("dry-run complete", p_dry.stderr)

        # Real run persists cursor and produces exact Markdown & UTC timestamps.
        p1 = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertTrue(state_file.is_file())
        recs = {r["id"]: r for r in (json.loads(l) for l in p1.stdout.splitlines() if l.strip())}
        self.assertEqual(set(recs.keys()), {"feishu_minutes:obcn_ok_1", "feishu_minutes:obcn_empty_desc"})

        r1 = recs["feishu_minutes:obcn_ok_1"]
        self.assertEqual(r1["kind"], "feishu_minutes")
        self.assertEqual(r1["external_id"], "feishu_minutes:obcn_ok_1")
        self.assertEqual(r1["ts"], "2026-12-21T03:00:06Z")
        self.assertEqual(r1["sensitivity"], "standard")
        self.assertEqual(r1["sender_name"], "张三")
        self.assertIn("# 飞书妙记 · 12-21 | Weekly Force & Review", r1["body"])
        self.assertIn("## 会议摘要", r1["body"])
        self.assertIn("## 待办事项", r1["body"])
        self.assertIn("## 章节要点", r1["body"])
        self.assertIn("## 完整逐字稿", r1["body"])
        self.assertIn("其余已截断", r1["body"])

        # Minute with empty meta_data.description recovered timestamp from transcript header.
        r2 = recs["feishu_minutes:obcn_empty_desc"]
        self.assertEqual(r2["ts"], "2026-12-19T07:30:00Z")
        self.assertIn("22min 10s", r2["body"])

        # Temp transcript directories were cleaned up.
        self.assertEqual(list(tmp_base.iterdir()), [])

        # Second run is strictly idempotent (zero duplicate emissions).
        p2 = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertEqual([l for l in p2.stdout.splitlines() if l.strip()], [])

    def test_shared_docs_discovery_private_isolation_project_hint_and_rate_limit(self) -> None:
        ut_home = self.root / "ut-home"
        kb_db = ut_home / "ut-kb.sqlite"
        now_sec = 1797822000  # 2026-12-21T03:00:00Z
        _create_mock_kb_db(
            kb_db,
            [
                # 1) Work mail with explicit entity_id -> standard + project_hint="fault-and-ao"
                (
                    "feishu:mail:m1",
                    "feishu_mail",
                    "work:project:fault-and-ao",
                    "ent:proj:fault-and-ao",
                    "source:feishu_mail",
                    "回复：南沙项目交付方案",
                    now_sec - 100,
                    "standard",
                    "请查看方案 https://example.feishu.cn/wiki/WIKIWORK01 确认里程碑。",
                ),
                # 2) DM-only docx -> MUST be private_self + domain=personal + is_private=True + no project_hint
                (
                    "plugin:feishu-user-im:dm1",
                    "feishu_dm",
                    "work:main",
                    None,
                    "source:feishu_dm",
                    "[私聊] 某同事 · 某同事: 薪酬方案",
                    now_sec - 50,
                    "private_self",
                    "私聊附件 https://example.feishu.cn/docx/DOCXPRIV01 仅你我可见",
                ),
                # 3) Mixed: appears in BOTH DM and a work group -> standard, inherits ONLY work group context
                (
                    "plugin:feishu-user-im:dm2",
                    "feishu_dm",
                    "work:main",
                    None,
                    "source:feishu_dm",
                    "[私聊] 机密私聊标题不许泄露",
                    now_sec - 40,
                    "private_self",
                    "先发你看下 https://example.feishu.cn/docx/DOCXMIXED01",
                ),
                (
                    "plugin:feishu-user-im:grp1",
                    "feishu_chat",
                    "work:main",
                    None,
                    "source:feishu_chat",
                    "[PoF 交付群] 王工: 同步文档",
                    now_sec - 30,
                    "standard",
                    "大家看下群文档 https://example.feishu.cn/docx/DOCXMIXED01",
                ),
                # 4) Permission-denied doc -> warns and skips without aborting
                (
                    "plugin:feishu-user-im:grp2",
                    "feishu_chat",
                    "work:main",
                    None,
                    "source:feishu_chat",
                    "[架构评审群] 赵工: 文档",
                    now_sec - 20,
                    "standard",
                    "参考 https://example.feishu.cn/docx/DOCXDENY01",
                ),
            ],
        )

        fake_cli = _write_fake_lark_cli(
            self.root,
            r"""
import json, sys
args = sys.argv[1:]
if "docs" in args and "+fetch" in args:
    doc = args[args.index("--doc") + 1]
    if "DOCXDENY01" in doc:
        sys.stderr.write("Forbidden: no read permission\n")
        sys.exit(1)
    if "WIKIWORK01" in doc:
        print(json.dumps({
            "ok": True,
            "data": {
                "document": {
                    "document_id": "doc_wiki_1",
                    "revision_id": 42,
                    "content": "# 南沙项目交付架构\n\n核心交付里程碑与接口设计。"
                }
            }
        }))
    elif "DOCXPRIV01" in doc:
        print(json.dumps({
            "ok": True,
            "data": {
                "document": {
                    "document_id": "doc_priv_1",
                    "revision_id": 7,
                    "content": "<title>个人私聊文档</title>\n\n仅个人可见的敏感条款。"
                }
            }
        }))
    elif "DOCXMIXED01" in doc:
        print(json.dumps({
            "ok": True,
            "data": {
                "document": {
                    "document_id": "doc_mixed_1",
                    "revision_id": 11,
                    "content": "# 联合调试清单\n\n群内共享调试步骤。"
                }
            }
        }))
""",
        )

        cfg = self.mod.load_config(
            PLUGIN_PATH,
            {
                "UT_HOME": str(ut_home),
                "LARK_CLI_BIN": str(fake_cli),
                "FEISHU_MINUTES_ENABLED": "0",
                "FEISHU_DOCS_ENABLED": "1",
                "FEISHU_DOCS_MAX_PER_RUN": "2",
            },
        )

        # First run capped at 2 fetches (most recent: DOCXDENY01 fails, DOCXMIXED01 succeeds -> 1 emitted).
        recs1 = self.mod.collect(cfg, now_ms=now_sec * 1000, dry_run=False)
        self.assertEqual(len(recs1), 1)
        mixed = recs1[0]
        self.assertEqual(mixed["id"], "feishu_doc:docx:DOCXMIXED01")
        self.assertEqual(mixed["kind"], "feishu_doc")
        self.assertEqual(mixed["sensitivity"], "standard")
        self.assertEqual(mixed["project_hint"], "PoF 交付群")
        self.assertNotIn("机密私聊标题不许泄露", mixed["body"])
        self.assertIn("PoF 交付群", mixed["body"])

        # Second run picks up the remaining 2 docs (DOCXPRIV01 + WIKIWORK01) because cap did not drop them!
        cfg["docs_max_per_run"] = 10
        recs2 = self.mod.collect(cfg, now_ms=now_sec * 1000, dry_run=False)
        by_id = {r["id"]: r for r in recs2}
        self.assertEqual(set(by_id.keys()), {"feishu_doc:docx:DOCXPRIV01", "feishu_doc:wiki:WIKIWORK01"})

        priv = by_id["feishu_doc:docx:DOCXPRIV01"]
        self.assertEqual(priv["sensitivity"], "private_self")
        self.assertEqual(priv["domain"], "personal")
        self.assertIs(priv["is_private"], True)
        self.assertNotIn("project_hint", priv)
        self.assertEqual(priv["title"], "飞书云文档 · 个人私聊文档")
        self.assertIn("private_self（仅私聊引用）", priv["body"])

        work = by_id["feishu_doc:wiki:WIKIWORK01"]
        self.assertEqual(work["sensitivity"], "standard")
        self.assertEqual(work["project_hint"], "fault-and-ao")
        self.assertNotIn("is_private", work)
        self.assertIn("归属项目提示：fault-and-ao", work["body"])

        # Third run is fully idempotent for already-fetched docs (DOCXDENY01 retries and skips).
        recs3 = self.mod.collect(cfg, now_ms=now_sec * 1000, dry_run=False)
        self.assertEqual(recs3, [])

    def test_missing_lark_cli_and_missing_kb_db_exit_cleanly(self) -> None:
        env = {
            "PATH": os.environ.get("PATH", ""),
            "UT_HOME": str(self.root / "empty-home"),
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
        self.assertIn("WARN", proc.stderr)


if __name__ == "__main__":
    unittest.main()
