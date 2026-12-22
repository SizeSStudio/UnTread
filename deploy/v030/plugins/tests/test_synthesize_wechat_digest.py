"""Unit tests for deploy/v030/plugins/synthesize-wechat-digest.py."""

from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import sqlite3
import stat
import sys
import tempfile
import unittest

SCRIPT_PATH = Path(__file__).resolve().parent.parent / "synthesize-wechat-digest.py"


def load_module():
    spec = importlib.util.spec_from_file_location("synthesize_wechat_digest", SCRIPT_PATH)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    sys.modules["synthesize_wechat_digest"] = mod
    spec.loader.exec_module(mod)
    return mod


def create_wechat_fixture(root: Path, now_secs: int) -> Path:
    db_path = root / "ut-kb.sqlite"
    conn = sqlite3.connect(db_path)
    conn.executescript(
        """
        CREATE TABLE artifacts(id TEXT PRIMARY KEY, kind TEXT, domain TEXT, sensitivity TEXT, title TEXT, summary TEXT, uri TEXT, mtime INTEGER, lifecycle TEXT);
        CREATE TABLE chunks(id INTEGER PRIMARY KEY, artifact_id TEXT, ordinal INTEGER, heading TEXT, raw_text TEXT);
        """
    )

    records = [
        # 1. Watch group ("集体好奇心")
        (
            "plugin:wechat-local:wechat_group:watch1:2026-12-21",
            "wechat_group",
            "work:main",
            "standard",
            "[集体好奇心] 微信群实录 (2026-12-21, 3条)",
            "3条消息",
            "source://watch1",
            now_secs - 3600,
            "canonical",
            """# [集体好奇心] 微信群实录 (2026-12-21, 3条)

- 会话：集体好奇心
- 分层：work_group
- 日期：2026-12-21
- 消息数：3 条

## 当日分享与附件（1 项）

- `10:15` · Leader: [链接] World Model Progress Report (https://example.org/world-model)

## 对话实录

- `10:15` · **Leader**: 看看这个世界模型进展，对明年规划很有启发 https://example.org/world-model
- `10:18` · **Colleague**: 收到
- `10:20` · **Colleague**: 已同步到下周技术复盘议程。
""",
        ),
        # 2. Work group with action items
        (
            "plugin:wechat-local:wechat_group:work1:2026-12-21",
            "wechat_group",
            "work:main",
            "standard",
            "[项目模型采购对接群] 微信群实录 (2026-12-21, 12条)",
            "采购报价确认",
            "source://work1",
            now_secs - 7200,
            "canonical",
            """# [项目模型采购对接群] 微信群实录 (2026-12-21, 12条)

- 会话：项目模型采购对接群
- 分层：work_group
- 日期：2026-12-21
- 消息数：12 条

## 对话实录

- `09:00` · **Alice**: 麻烦明天中午前确认最终算力采购报价和合同条款。
- `09:05` · **Bob**: 好的
- `09:10` · **Bob**: 今天下午安排法务评审，完成后发一下修订版。
""",
        ),
        # 3. High-noise AI intel group with duplicate link + water chatter
        (
            "plugin:wechat-local:wechat_intel:ai1:2026-12-21",
            "wechat_intel",
            "personal:wechat_intel",
            "private_self",
            "[AI Agent 交流群] 微信行业干货群实录 (2026-12-21, 120条)",
            "120条消息",
            "source://ai1",
            now_secs - 1800,
            "canonical",
            """# [AI Agent 交流群] 微信行业干货群实录 (2026-12-21, 120条)

- 会话：AI Agent 交流群
- 分层：intel_group
- 日期：2026-12-21
- 消息数：120 条

## 当日分享与附件（2 项）

- `11:00` · DevA: [链接] MCP Server Production Patterns (https://example.org/mcp-patterns)
- `11:05` · DevB: [链接] MCP Server Production Patterns (https://example.org/mcp-patterns)

## 对话实录

- `11:00` · **DevA**: 分享一篇 MCP 生产实践，重点讲了只读权限隔离和审计日志 https://example.org/mcp-patterns
- `11:01` · **DevC**: 666
- `11:02` · **DevD**: [表情]
- `11:15` · **DevE**: 我们实测下来本地 SQLite FTS5 加增量索引比纯向量检索在中文专有名词召回上稳定得多，延迟能压到 20ms 以内。
""",
        ),
        # 4. High-signal official account article + promo spam article
        (
            "plugin:wechat-local:wechat_article:good1",
            "wechat_article",
            "personal:wechat",
            "private_self",
            "[公众号·深度工程] 港口无人驾驶调度系统架构演进实录",
            "港口无人驾驶调度系统架构演进实录",
            "https://mp.weixin.qq.com/s?__biz=good1",
            now_secs - 5400,
            "canonical",
            """# [公众号·深度工程] 港口无人驾驶调度系统架构演进实录

- 公众号：深度工程
- 发布时间：2026-12-21T08:00:00Z
- 原文链接：https://mp.weixin.qq.com/s?__biz=good1

---

---
title: "港口无人驾驶调度系统架构演进实录"
---

本文系统梳理了自动化集装箱码头车队调度系统在多机协同、拥堵消解与高可用容灾上的核心工程实践，并给出真实吞吐基准数据。
""",
        ),
        (
            "plugin:wechat-local:wechat_article:spam1",
            "wechat_article",
            "personal:wechat",
            "private_self",
            "[公众号·花加鲜花订阅] 「年末大促」领券满减团购早鸟39元起 48h截单",
            "领券满减团购优惠券大促",
            "https://mp.weixin.qq.com/s?__biz=spam1",
            now_secs - 5000,
            "canonical",
            """# [公众号·花加鲜花订阅] 「年末大促」领券满减团购早鸟39元起 48h截单
- 公众号：花加鲜花订阅
- 发布时间：2026-12-21T07:00:00Z
- 原文链接：https://mp.weixin.qq.com/s?__biz=spam1
""",
        ),
        # 5. Life group & DM (private)
        (
            "plugin:wechat-local:wechat_group:life1:2026-12-21",
            "wechat_group",
            "personal:wechat",
            "private_self",
            "[家庭周末计划群] 微信群实录 (2026-12-21, 4条)",
            "周末安排",
            "source://life1",
            now_secs - 9000,
            "canonical",
            """# [家庭周末计划群] 微信群实录 (2026-12-21, 4条)

- 会话：家庭周末计划群
- 分层：life_group
- 日期：2026-12-21
- 消息数：4 条

## 对话实录

- `18:00` · **FamilyA**: 别忘了周六上午 10 点体检预约，记得带身份证。
- `18:05` · **Owner**: 收到
""",
        ),
        (
            "plugin:wechat-local:wechat_dm:dm1:2026-12-21",
            "wechat_dm",
            "personal:wechat",
            "private_self",
            "[Friend One] 微信私聊实录 (2026-12-21, 2条)",
            "快递取件",
            "source://dm1",
            now_secs - 4000,
            "canonical",
            """# [Friend One] 微信私聊实录 (2026-12-21, 2条)

- 会话：Friend One
- 分层：dm
- 日期：2026-12-21
- 消息数：2 条

## 对话实录

- `15:00` · **Friend One**: 咖啡豆快递明天送到，记得查收一下。
- `15:05` · **Owner**: 好的谢谢
""",
        ),
        # 6. Out-of-window old record (20 days ago -> must be excluded for lookbackDays=7)
        (
            "plugin:wechat-local:wechat_group:old1:2026-12-01",
            "wechat_group",
            "work:main",
            "standard",
            "[历史旧群] 微信群实录 (2026-12-01, 2条)",
            "旧消息",
            "source://old1",
            now_secs - 20 * 86400,
            "canonical",
            "- 会话：历史旧群\n## 对话实录\n- `10:00` · **A**: 旧记录不应出现在 7 天简报里",
        ),
    ]

    for aid, kind, dom, sens, title, summary, uri, mtime, life, body in records:
        conn.execute(
            "INSERT INTO artifacts VALUES(?,?,?,?,?,?,?,?,?)",
            (aid, kind, dom, sens, title, summary, uri, mtime, life),
        )
        conn.execute(
            "INSERT INTO chunks(artifact_id, ordinal, heading, raw_text) VALUES(?, 0, ?, ?)",
            (aid, title, body),
        )
    conn.commit()
    conn.close()
    return db_path


class SynthesizeWechatDigestTests(unittest.TestCase):
    def test_deterministic_bucketing_dedupe_spam_filter_and_privacy(self) -> None:
        mod = load_module()
        now_secs = 1797920000
        with tempfile.TemporaryDirectory() as td:
            home = Path(td)
            db_path = create_wechat_fixture(home, now_secs)
            res = mod.synthesize_digest(home, db_path, lookback_days=7, now_epoch=now_secs)

            self.assertEqual(res["version"], 1)
            self.assertEqual(res["lookbackDays"], 7)
            self.assertIn("generatedAt", res)

            # 1. kennyWatch
            kw = res["kennyWatch"]
            self.assertEqual(kw["groupName"], "集体好奇心")
            self.assertGreaterEqual(len(kw["signals"]), 1)
            self.assertEqual(kw["signals"][0]["url"], "https://example.org/world-model")
            self.assertEqual(
                kw["signals"][0]["artifactId"],
                "plugin:wechat-local:wechat_group:watch1:2026-12-21",
            )
            # Noise reply "收到" filtered out
            self.assertFalse(any(s["takeaway"] == "收到" for s in kw["signals"]))

            # 2. workGroups (watch group not duplicated; old 20-day group excluded)
            wg_names = [g["groupName"] for g in res["workGroups"]]
            self.assertEqual(wg_names, ["项目模型采购对接群"])
            self.assertGreaterEqual(len(res["workGroups"][0]["actionItems"]), 1)

            # 3. intelDigest (duplicate URL deduplicated; chatter removed)
            self.assertEqual(len(res["intelDigest"]), 1)
            intel = res["intelDigest"][0]
            self.assertEqual(intel["groupName"], "AI Agent 交流群")
            self.assertEqual(intel["messageCount"], 120)
            urls = [lk["url"] for t in intel["topics"] for lk in t["links"]]
            self.assertEqual(urls.count("https://example.org/mcp-patterns"), 1)
            self.assertFalse(any("666" in t["takeaway"] for t in intel["topics"]))

            # 4. articles (promo spam filtered out; YAML frontmatter stripped from oneLiner)
            self.assertEqual(len(res["articles"]), 1)
            art = res["articles"][0]
            self.assertEqual(art["account"], "深度工程")
            self.assertNotIn("---", art["oneLiner"])
            self.assertIn("港口/物流", art["tags"])

            # 5. lifeNotes (strictly private: true)
            ln = res["lifeNotes"]
            self.assertTrue(ln["private"])
            self.assertGreaterEqual(len(ln["reminders"]), 1)
            self.assertTrue(any("体检" in r["summary"] for r in ln["reminders"]))
            self.assertEqual(len(ln["recentDms"]), 1)
            self.assertEqual(ln["recentDms"][0]["contact"], "Friend One")

    def test_llm_refinement_and_dry_run(self) -> None:
        mod = load_module()
        now_secs = 1797920000
        with tempfile.TemporaryDirectory() as td:
            home = Path(td)
            db_path = create_wechat_fixture(home, now_secs)
            out_path = home / "briefs" / "wechat-digest.json"

            # Stub l3-runner returning refined intel topics with one fake artifactId (must fall back safely).
            stub = home / "stub-l3.py"
            stub.write_text(
                """#!/usr/bin/env python3
import json, sys
prompt = sys.stdin.read()
if '"topics"' in prompt:
    print(json.dumps({
        "topics": [{
            "title": "MCP 生产实践与权限隔离",
            "takeaway": "强调只读权限隔离、审计日志与 FTS5 精确召回。",
            "links": [{"title": "MCP Patterns", "url": "https://example.org/mcp-patterns"}],
            "artifactId": "hallucinated-id"
        }]
    }, ensure_ascii=False))
else:
    print(json.dumps({"articles": []}, ensure_ascii=False))
""",
                encoding="utf-8",
            )
            stub.chmod(stat.S_IRWXU)

            # Dry-run writes nothing
            rc = mod.main(
                [
                    "--home",
                    str(home),
                    "--days",
                    "7",
                    "--now-epoch",
                    str(now_secs),
                    "--dry-run",
                    "--llm",
                    "--l3-runner",
                    str(stub),
                ]
            )
            self.assertEqual(rc, 0)
            self.assertFalse(out_path.exists())

            # Real write produces atomic file with refined topic & real fallback artifactId
            rc = mod.main(
                [
                    "--home",
                    str(home),
                    "--days",
                    "7",
                    "--now-epoch",
                    str(now_secs),
                    "--llm",
                    "--l3-runner",
                    str(stub),
                ]
            )
            self.assertEqual(rc, 0)
            self.assertTrue(out_path.is_file())
            written = json.loads(out_path.read_text(encoding="utf-8"))
            top = written["intelDigest"][0]["topics"][0]
            self.assertEqual(top["title"], "MCP 生产实践与权限隔离")
            self.assertEqual(top["artifactId"], "plugin:wechat-local:wechat_intel:ai1:2026-12-21")

    def test_life_dms_filter_out_merchants_shops_and_service_bots(self) -> None:
        mod = load_module()
        now_secs = 1797920000
        with tempfile.TemporaryDirectory() as td:
            home = Path(td)
            db_path = create_wechat_fixture(home, now_secs)
            conn = sqlite3.connect(db_path)
            extras = [
                (
                    "plugin:wechat-local:wechat_dm:cake:2026-12-21",
                    "wechat_dm",
                    "personal:wechat",
                    "private_self",
                    "[笑屋大蛋糕-芭菲（愚园路店）] 微信私聊实录 (2026-12-21, 5条)",
                    "蛋糕预订",
                    "source://cake",
                    now_secs - 1000,
                    "canonical",
                    "- 会话：笑屋大蛋糕-芭菲（愚园路店）\n## 对话实录\n- `12:00` · **店员**: [小程序] 联名上新限时下单",
                ),
                (
                    "plugin:wechat-local:wechat_dm:coffee:2026-12-21",
                    "wechat_dm",
                    "personal:wechat",
                    "private_self",
                    "[瑞幸首席幸运官lucky] 微信私聊实录 (2026-12-21, 3条)",
                    "联名周边",
                    "source://coffee",
                    now_secs - 900,
                    "canonical",
                    "- 会话：瑞幸首席幸运官lucky\n## 对话实录\n- `12:10` · **瑞幸首席幸运官lucky**: [小程序] 联名周边再上新",
                ),
                (
                    "plugin:wechat-local:wechat_dm:kefu:2026-12-21",
                    "wechat_dm",
                    "personal:wechat",
                    "private_self",
                    "[MeloMelo 客服1号] 微信私聊实录 (2026-12-21, 2条)",
                    "售后",
                    "source://kefu",
                    now_secs - 800,
                    "canonical",
                    "- 会话：MeloMelo 客服1号\n## 对话实录\n- `12:20` · **MeloMelo 客服1号**: 您的快递明天发出",
                ),
            ]
            for aid, kind, dom, sens, title, summary, uri, mtime, life, body in extras:
                conn.execute(
                    "INSERT INTO artifacts VALUES(?,?,?,?,?,?,?,?,?)",
                    (aid, kind, dom, sens, title, summary, uri, mtime, life),
                )
                conn.execute(
                    "INSERT INTO chunks(artifact_id, ordinal, heading, raw_text) VALUES(?, 0, ?, ?)",
                    (aid, title, body),
                )
            conn.commit()
            conn.close()

            res = mod.synthesize_digest(home, db_path, lookback_days=7, now_epoch=now_secs)
            dm_contacts = [d["contact"] for d in res["lifeNotes"]["recentDms"]]
            self.assertEqual(dm_contacts, ["Friend One"])
            rem_sources = [r["source"] for r in res["lifeNotes"]["reminders"]]
            self.assertFalse(any("蛋糕" in s or "瑞幸" in s or "客服" in s for s in rem_sources))


if __name__ == "__main__":
    unittest.main()
