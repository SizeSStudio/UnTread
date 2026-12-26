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

    def test_llm_intel_retries_smaller_slice_after_timeout_and_passes_runner_timeout(self) -> None:
        mod = load_module()
        with tempfile.TemporaryDirectory() as td:
            home = Path(td)
            calls = home / "calls.log"
            stub = home / "stub-l3.py"
            stub.write_text(
                f"""#!/usr/bin/env python3
import json, os, sys, time
prompt = sys.stdin.read()
with open({str(calls)!r}, "a") as fh:
    fh.write(f"{{len(prompt)}} {{os.environ.get('UT_KB_L3_TIMEOUT_SECS')}}\\n")
if len(prompt) > 4000:
    time.sleep(5)
print(json.dumps({{"topics": [{{"title": "T", "takeaway": "K", "links": [], "artifactId": "a1"}}]}}))
""",
                encoding="utf-8",
            )
            digest = [{"groupName": "G", "messageCount": 30, "topics": []}]
            recs = [
                {"id": f"a{i}", "mtime": i, "raw_text": "信" * 5000, "parsed": {"groupName": "G", "date": "2026-12-26"}}
                for i in range(1, 4)
            ]
            stats = mod.refine_with_llm(
                home, digest, recs, [], [], l3_runner_override=str(stub), timeout_secs=2, budget_secs=60
            )
            self.assertEqual(stats["intelGroupsRefined"], 1)
            lines = calls.read_text().splitlines()
            self.assertEqual(len(lines), 2)
            first, second = (int(x.split()[0]) for x in lines)
            self.assertGreater(first, second)
            # Runner always gets an inner timeout so it can fail cleanly before the outer kill.
            self.assertTrue(all(x.split()[1] == "30" for x in lines))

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

    def test_accuracy_kenny_watch_dedupe_ad_articles_and_life_denoise(self) -> None:
        mod = load_module()
        now_secs = 1797920000
        with tempfile.TemporaryDirectory() as td:
            home = Path(td)
            db_path = home / "ut-kb.sqlite"
            conn = sqlite3.connect(db_path)
            conn.executescript(
                """
                CREATE TABLE artifacts(
                    id TEXT PRIMARY KEY,
                    kind TEXT,
                    domain TEXT,
                    sensitivity TEXT,
                    title TEXT,
                    summary TEXT,
                    uri TEXT,
                    mtime INTEGER,
                    lifecycle TEXT
                );
                CREATE TABLE chunks(
                    id INTEGER PRIMARY KEY,
                    artifact_id TEXT,
                    ordinal INTEGER,
                    heading TEXT,
                    raw_text TEXT
                );
                """
            )
            rows = [
                # 1. kennyWatch: duplicate share/message pairs + [图片] local_id placeholders
                (
                    "plugin:wechat-local:wechat_group:watch_dedupe:2026-12-21",
                    "wechat_group",
                    "work:wechat",
                    "standard",
                    "[集体好奇心] 微信群聊实录 (2026-12-21, 8条)",
                    "集体好奇心讨论",
                    "source://watch_dedupe",
                    now_secs - 3600,
                    "canonical",
                    """# [集体好奇心] 微信群聊实录 (2026-12-21)
- 会话：集体好奇心
- 分层：watch
- 日期：2026-12-21
- 消息数：8

## 当日分享与附件
- `10:00` · **Leader**: [视频号] GitHubStore: 开源版 Tesla Reality View 来了：环视相机一键变可飞行世界 ()
- `10:15` · **Leader**: [链接] 深夜炸场！Skydive泄密风波撞上π1发布 (https://example.org/skydive)

## 对话实录
- `10:00` · **Leader**: [视频号] GitHubStore: 开源版 Tesla Reality View 来了：环视相机一键变可飞行世界
- `10:01` · **Member**: [图片] local_id=279
- `10:02` · **Member**: [图片] local_id=281
- `10:03` · **Member**: [语音] 12s
- `10:15` · **Leader**: [链接] 深夜炸场！Skydive泄密风波撞上π1发布 (https://example.org/skydive)
- `10:20` · **Member**: 用aa的数据试了一下，效果不错。
""",
                ),
                # 2. Articles: 5 mall/dining/flower/coffee/scan-placeholder ads + 1 real engineering article
                (
                    "plugin:wechat-local:wechat_article:ad1",
                    "wechat_article",
                    "personal:wechat",
                    "private_self",
                    "[公众号·花加鲜花订阅] 「圣诞」48h截单 年宵花早鸟¥39起",
                    "年宵花早鸟",
                    "https://mp.example.org/ad1",
                    now_secs - 1000,
                    "canonical",
                    "- 公众号：花加鲜花订阅\n- 发布时间：2026-12-21\n---\n鲜花订阅满减优惠。",
                ),
                (
                    "plugin:wechat-local:wechat_article:ad2",
                    "wechat_article",
                    "personal:wechat",
                    "private_self",
                    "[公众号·上海国华广场] 百分百万象季｜多重年终感恩回馈惊喜开启",
                    "年终感恩回馈",
                    "https://mp.example.org/ad2",
                    now_secs - 1100,
                    "canonical",
                    "- 公众号：上海国华广场\n- 发布时间：2026-12-21\n---\n购物中心年末大促。",
                ),
                (
                    "plugin:wechat-local:wechat_article:ad3",
                    "wechat_article",
                    "personal:wechat",
                    "private_self",
                    "[公众号·很久以前羊肉串] 分享图片",
                    "分享图片",
                    "https://mp.example.org/ad3",
                    now_secs - 1200,
                    "canonical",
                    "- 公众号：很久以前羊肉串\n- 发布时间：2026-12-21\n---\n微信扫一扫可打开此内容",
                ),
                (
                    "plugin:wechat-local:wechat_article:ad4",
                    "wechat_article",
                    "personal:wechat",
                    "private_self",
                    "[公众号·瑞幸咖啡] 10000杯免费喝！冬至五养系列",
                    "免费喝",
                    "https://mp.example.org/ad4",
                    now_secs - 1300,
                    "canonical",
                    "- 公众号：瑞幸咖啡\n- 发布时间：2026-12-21\n---\n限时优惠。",
                ),
                (
                    "plugin:wechat-local:wechat_article:ad5",
                    "wechat_article",
                    "personal:wechat",
                    "private_self",
                    "[公众号·某绘图工具] 年终汇报图表",
                    "年终汇报图表",
                    "https://mp.example.org/ad5",
                    now_secs - 1400,
                    "canonical",
                    "- 公众号：某绘图工具\n- 发布时间：2026-12-21\n---\n微信扫一扫可打开此内容",
                ),
                (
                    "plugin:wechat-local:wechat_article:real1",
                    "wechat_article",
                    "personal:wechat",
                    "private_self",
                    "[公众号·深度工程] 港口自动驾驶多车协同架构拆解",
                    "拆解港口无人牵引车调度与安全合规架构设计。",
                    "https://mp.example.org/real1",
                    now_secs - 1500,
                    "canonical",
                    "- 公众号：深度工程\n- 发布时间：2026-12-21\n---\n详细介绍港口多车调度算法、低时延通讯与欧盟合规要求。",
                ),
                # 3. Life groups & DMs: broker spam, #接龙, points mall promo, image-only DM, <8-char chatter, and real appointment
                (
                    "plugin:wechat-local:wechat_group:broker:2026-12-21",
                    "wechat_group",
                    "personal:wechat",
                    "private_self",
                    "[小红书咨询666] 微信群聊实录 (2026-12-21, 3条)",
                    "笋盘推荐",
                    "source://broker",
                    now_secs - 2000,
                    "canonical",
                    "- 会话：小红书咨询666\n- 分层：life\n- 日期：2026-12-21\n## 对话实录\n- `11:00` · **中介**: 明天看房，满五唯一笋盘人车分流",
                ),
                (
                    "plugin:wechat-local:wechat_group:jielong:2026-12-21",
                    "wechat_group",
                    "personal:wechat",
                    "private_self",
                    "[日常打卡群] 微信群聊实录 (2026-12-21, 4条)",
                    "打卡",
                    "source://jielong",
                    now_secs - 2100,
                    "canonical",
                    "- 会话：日常打卡群\n- 分层：life\n- 日期：2026-12-21\n## 对话实录\n- `08:00` · **群友A**: [链接] #接龙 12月22日打卡\n- `08:05` · **群友B**: 在喝了，还行\n- `08:06` · **群友C**: 谢谢乔工\n- `08:07` · **群友D**: [图片] local_id=99",
                ),
                (
                    "plugin:wechat-local:wechat_dm:promo_dm:2026-12-21",
                    "wechat_dm",
                    "personal:wechat",
                    "private_self",
                    "[小海马-阿真] 微信私聊实录 (2026-12-21, 2条)",
                    "积分商城",
                    "source://promo_dm",
                    now_secs - 2200,
                    "canonical",
                    "- 会话：小海马-阿真\n- 日期：2026-12-21\n## 对话实录\n- `10:00` · **小海马-阿真**: 快！积分商城上新啦！立即兑换",
                ),
                (
                    "plugin:wechat-local:wechat_dm:img_only:2026-12-21",
                    "wechat_dm",
                    "personal:wechat",
                    "private_self",
                    "[纯图好友] 微信私聊实录 (2026-12-21, 1条)",
                    "图片",
                    "source://img_only",
                    now_secs - 2300,
                    "canonical",
                    "- 会话：纯图好友\n- 日期：2026-12-21\n## 对话实录\n- `10:00` · **纯图好友**: [图片] local_id=501",
                ),
                (
                    "plugin:wechat-local:wechat_dm:real_visit:2026-12-21",
                    "wechat_dm",
                    "personal:wechat",
                    "private_self",
                    "[Friend Visit] 微信私聊实录 (2026-12-21, 2条)",
                    "明天来访",
                    "source://real_visit",
                    now_secs - 1800,
                    "canonical",
                    "- 会话：Friend Visit\n- 日期：2026-12-21\n## 对话实录\n- `15:00` · **Friend Visit**: ok的，那我明天下午17点一共过来3位，谢谢[呲牙]",
                ),
            ]
            for aid, kind, dom, sens, title, summary, uri, mtime, life, body in rows:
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

            # 1. kennyWatch: 3 deduplicated signals, zero [图片] local_id= placeholders
            sigs = res["kennyWatch"]["signals"]
            self.assertEqual(len(sigs), 3)
            self.assertFalse(any("local_id" in s["takeaway"] or "[图片]" in s["takeaway"] for s in sigs))
            self.assertEqual(sum(1 for s in sigs if "Tesla Reality View" in s["takeaway"]), 1)
            self.assertEqual(sum(1 for s in sigs if "Skydive" in s["takeaway"]), 1)

            # 2. articles: all 5 ads/placeholders stripped & counted in filteredAdArticles
            self.assertEqual(len(res["articles"]), 1)
            self.assertEqual(res["filteredAdArticles"], 5)
            self.assertEqual(res["articles"][0]["account"], "深度工程")

            # 3. lifeNotes: broker, #接龙, promo DM, image-only DM, and <8-char chatter all removed
            rems = res["lifeNotes"]["reminders"]
            self.assertEqual(len(rems), 1)
            self.assertEqual(rems[0]["source"], "Friend Visit")
            self.assertIn("明天下午17点", rems[0]["summary"])
            dm_contacts = [d["contact"] for d in res["lifeNotes"]["recentDms"]]
            self.assertEqual(dm_contacts, ["Friend Visit"])

    def test_wave7d_medical_articles_dm_spam_work_dms_split_and_actionable_reminders(self) -> None:
        mod = load_module()
        now_secs = 1798010000
        with tempfile.TemporaryDirectory() as td:
            home = Path(td)
            db_path = home / "ut-kb.sqlite"
            conn = sqlite3.connect(db_path)
            conn.executescript(
                """
                CREATE TABLE artifacts(
                    id TEXT PRIMARY KEY,
                    kind TEXT,
                    domain TEXT,
                    sensitivity TEXT,
                    title TEXT,
                    summary TEXT,
                    uri TEXT,
                    mtime INTEGER,
                    lifecycle TEXT
                );
                CREATE TABLE chunks(
                    id INTEGER PRIMARY KEY,
                    artifact_id TEXT,
                    ordinal INTEGER,
                    heading TEXT,
                    raw_text TEXT
                );
                """
            )
            rows = [
                # 1. Medical/hospital/broadcast articles -> MUST be filtered into filteredAdArticles
                (
                    "plugin:wechat-local:wechat_article:med1",
                    "wechat_article",
                    "personal:wechat",
                    "private_self",
                    "[公众号·上海岳阳医院服务中心] 【膏方门诊】固本养发：脱发的膏方调补",
                    "膏方门诊",
                    "https://mp.example.org/med1",
                    now_secs - 100,
                    "canonical",
                    "- 公众号：上海岳阳医院服务中心\n- 发布时间：2026-12-23\n---\n冬季调经养血膏方门诊。",
                ),
                (
                    "plugin:wechat-local:wechat_article:med2",
                    "wechat_article",
                    "personal:wechat",
                    "private_self",
                    "[公众号·红房子医院患者移动服务平台] 做好这几点，分娩更安全！| 红·live直播预告",
                    "分娩直播预告",
                    "https://mp.example.org/med2",
                    now_secs - 110,
                    "canonical",
                    "- 公众号：红房子医院患者移动服务平台\n- 发布时间：2026-12-23\n---\n妇科医生讲解好月经与弹力袜、宫颈科科普月。",
                ),
                (
                    "plugin:wechat-local:wechat_article:med3",
                    "wechat_article",
                    "personal:wechat",
                    "private_self",
                    "[公众号·上海市皮肤病医院] 名医谈疾病 | 银屑病关节炎会表现为腱鞘滑膜炎吗？",
                    "名医谈疾病",
                    "https://mp.example.org/med3",
                    now_secs - 120,
                    "canonical",
                    "- 公众号：上海市皮肤病医院\n- 发布时间：2026-12-23\n---\n医保微课堂与科普大赛。",
                ),
                (
                    "plugin:wechat-local:wechat_article:mall_shanghai",
                    "wechat_article",
                    "personal:wechat",
                    "private_self",
                    "[公众号·杭州来福士] 商户资讯丨冬日见面会与一日店长",
                    "商户资讯",
                    "https://mp.example.org/mall1",
                    now_secs - 130,
                    "canonical",
                    "- 公众号：杭州来福士\n- 发布时间：2026-12-23\n---\nshanghai daily cafe event.",
                ),
                # 2. Generic article vs Tech/AI/Logistics article (tech must rank FIRST even if slightly older)
                (
                    "plugin:wechat-local:wechat_article:generic1",
                    "wechat_article",
                    "personal:wechat",
                    "private_self",
                    "[公众号·综合观察] 校招 | 2027 管培生项目启动",
                    "校招启动",
                    "https://mp.example.org/generic1",
                    now_secs - 200,
                    "canonical",
                    "- 公众号：综合观察\n- 发布时间：2026-12-23\n---\n校园招聘宣讲信息。",
                ),
                (
                    "plugin:wechat-local:wechat_article:tech1",
                    "wechat_article",
                    "personal:wechat",
                    "private_self",
                    "[公众号·产业前沿] 港口自动驾驶与 AI Agent 协同调度实践",
                    "港口无人驾驶与智能体协同。",
                    "https://mp.example.org/tech1",
                    now_secs - 500,
                    "canonical",
                    "- 公众号：产业前沿\n- 发布时间：2026-12-22\n---\n深度拆解集装箱码头 AI Agent 调度架构。",
                ),
                # 3. New DM spam: Haimati livestream, psychology master recruiting, temple release broadcast
                (
                    "plugin:wechat-local:wechat_dm:haimati:2026-12-23",
                    "wechat_dm",
                    "personal:wechat",
                    "private_self",
                    "[小海马-阿真] 微信私聊实录 (2026-12-23, 2条)",
                    "海马体直播",
                    "source://haimati",
                    now_secs - 300,
                    "canonical",
                    "- 会话：小海马-阿真\n- 日期：2026-12-23\n## 对话实录\n"
                    "- `10:00` · **小海马-阿真**: 拍新年照限时优惠，明天截止\n"
                    "- `10:01` · **小海马-阿真**: [视频号直播] 海马体照相馆: 新年畅拍专场-2套更划算",
                ),
                (
                    "plugin:wechat-local:wechat_dm:psych:2026-12-23",
                    "wechat_dm",
                    "personal:wechat",
                    "private_self",
                    "[糖心理顾问5] 微信私聊实录 (2026-12-23, 1条)",
                    "在职硕士",
                    "source://psych",
                    now_secs - 310,
                    "canonical",
                    "- 会话：糖心理顾问5\n- 日期：2026-12-23\n## 对话实录\n"
                    "- `10:05` · **糖心理顾问5**: 您是否要读这个专为在职“量身打造”的心理学硕士？周末上课，学信网可查。",
                ),
                (
                    "plugin:wechat-local:wechat_dm:temple:2026-12-23",
                    "wechat_dm",
                    "personal:wechat",
                    "private_self",
                    "[星霜荏苒🎈] 微信私聊实录 (2026-12-23, 1条)",
                    "放生法会",
                    "source://temple",
                    now_secs - 320,
                    "canonical",
                    "- 会话：星霜荏苒🎈\n- 日期：2026-12-23\n## 对话实录\n"
                    "- `10:10` · **星霜荏苒🎈**: 师兄冬至吉祥，寺院阿弥陀佛圣诞放生法会慈悲启愿！",
                ),
                # 4. Work DMs -> MUST split out of lifeNotes.recentDms into workDms[] (private_self isolated!)
                (
                    "plugin:wechat-local:wechat_dm:work_colleague:2026-12-23",
                    "wechat_dm",
                    "personal:wechat",
                    "private_self",
                    "[Phoebe 西井] 微信私聊实录 (2026-12-23, 2条)",
                    "律所核查说明",
                    "source://work_colleague",
                    now_secs - 400,
                    "canonical",
                    "- 会话：Phoebe 西井\n- 日期：2026-12-23\n## 对话实录\n"
                    "- `14:00` · **Owner**: [文件] 修改清单与三家律所封闭式核查说明.docx\n"
                    "- `14:05` · **Phoebe 西井**: 收到，我转给法务确认合同条款。",
                ),
                (
                    "plugin:wechat-local:wechat_dm:work_topic:2026-12-23",
                    "wechat_dm",
                    "personal:wechat",
                    "private_self",
                    "[乐按兰] 微信私聊实录 (2026-12-23, 2条)",
                    "海外模型清单",
                    "source://work_topic",
                    now_secs - 410,
                    "canonical",
                    "- 会话：乐按兰\n- 日期：2026-12-23\n## 对话实录\n"
                    "- `14:10` · **乐按兰**: 我安排同事整理一下海外模型清单，发给您看下\n"
                    "- `14:12` · **乐按兰**: 好的 下周二上午还是下午方便",
                ),
                # 5. Noise groups (welcome, XML <msg><location>, noisy 96-msg tail) vs real life DMs/reminders
                (
                    "plugin:wechat-local:wechat_group:welcome_grp:2026-12-23",
                    "wechat_group",
                    "personal:wechat",
                    "private_self",
                    "[社区兴趣群] 微信群聊实录 (2026-12-23, 5条)",
                    "欢迎新人",
                    "source://welcome_grp",
                    now_secs - 420,
                    "canonical",
                    "- 会话：社区兴趣群\n- 日期：2026-12-23\n- 消息数：5 条\n## 对话实录\n"
                    "- `09:00` · **群主**: 欢迎新同学小明加入我们的练习群，明天欢迎打卡！",
                ),
                (
                    "plugin:wechat-local:wechat_group:xml_loc_grp:2026-12-23",
                    "wechat_group",
                    "personal:wechat",
                    "private_self",
                    "[好友聚会群] 微信群聊实录 (2026-12-23, 96条)",
                    "定位与闲聊",
                    "source://xml_loc_grp",
                    now_secs - 430,
                    "canonical",
                    "- 会话：好友聚会群\n- 日期：2026-12-23\n- 消息数：96 条\n## 对话实录\n"
                    '- `12:00` · **群友A**: <msg> / <location x="31.3" y="121.5" label="上海市某路1号" poiname="火锅店"/>\n'
                    "- `12:05` · **群友B**: 没必要用手写，让 llm 按你预期写就行，反正大家都在水群聊天。",
                ),
                (
                    "plugin:wechat-local:wechat_dm:real_family:2026-12-23",
                    "wechat_dm",
                    "personal:wechat",
                    "private_self",
                    "[宝] 微信私聊实录 (2026-12-23, 3条)",
                    "一月2号票",
                    "source://real_family",
                    now_secs - 200,
                    "canonical",
                    "- 会话：宝\n- 日期：2026-12-23\n## 对话实录\n"
                    "- `11:59` · **宝**: 一月2号票还没出来\n"
                    "- `12:00` · **宝**: 我要买个耳塞",
                ),
                (
                    "plugin:wechat-local:wechat_dm:real_guest:2026-12-23",
                    "wechat_dm",
                    "personal:wechat",
                    "private_self",
                    "[张孟伦] 微信私聊实录 (2026-12-23, 2条)",
                    "明天到访",
                    "source://real_guest",
                    now_secs - 250,
                    "canonical",
                    "- 会话：张孟伦\n- 日期：2026-12-23\n## 对话实录\n"
                    "- `13:00` · **张孟伦**: 收到，明天上午十点半前到\n"
                    "- `13:01` · **Owner**: okok",
                ),
            ]
            for aid, kind, dom, sens, title, summary, uri, mtime, life, body in rows:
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

            # 1. Hospital/medical/mall spam filtered & counted; tech/AI article ranks FIRST
            self.assertEqual(res["filteredAdArticles"], 4)
            self.assertEqual(len(res["articles"]), 2)
            self.assertEqual(res["articles"][0]["account"], "产业前沿")
            self.assertIn("港口/物流", res["articles"][0]["tags"])

            # 2. New DM spam completely removed from recentDms, workDms, and reminders
            all_dm_contacts = [d["contact"] for d in res["lifeNotes"]["recentDms"]] + [
                d["contact"] for d in res["workDms"]
            ]
            for banned in ("小海马-阿真", "糖心理顾问5", "星霜荏苒🎈"):
                self.assertNotIn(banned, all_dm_contacts)
                self.assertFalse(any(banned in r["source"] for r in res["lifeNotes"]["reminders"]))

            # 3. Work DMs split out of lifeNotes.recentDms into private_self workDms[] (not workGroups)
            work_dm_contacts = [d["contact"] for d in res["workDms"]]
            self.assertEqual(set(work_dm_contacts), {"Phoebe 西井", "乐按兰"})
            for wd in res["workDms"]:
                self.assertTrue(wd["private"])
                self.assertEqual(wd["sensitivity"], "private_self")
            self.assertEqual(res["workGroups"], [])
            life_dm_contacts = [d["contact"] for d in res["lifeNotes"]["recentDms"]]
            self.assertEqual(set(life_dm_contacts), {"宝", "张孟伦"})

            # 4. Reminders strip welcome / <msg><location> / 共96条 tails and surface real actionable todos
            rems = res["lifeNotes"]["reminders"]
            rem_summaries = [r["summary"] for r in rems]
            self.assertFalse(any("欢迎" in s or "<msg>" in s or "<location" in s or "共 96 条" in s for s in rem_summaries))
            self.assertTrue(any("一月2号票" in s for s in rem_summaries))
            self.assertTrue(any("明天上午十点半前到" in s for s in rem_summaries))
            self.assertTrue(any("下周二" in s for s in rem_summaries))


if __name__ == "__main__":
    unittest.main()
