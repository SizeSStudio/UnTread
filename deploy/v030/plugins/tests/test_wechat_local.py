#!/usr/bin/env python3
"""Unit tests for deploy/v030/plugins/wechat-local.py."""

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
from zoneinfo import ZoneInfo

REPO_ROOT = Path(__file__).resolve().parents[4]
PLUGIN_PATH = Path(__file__).resolve().parents[1] / "wechat-local.py"
EXAMPLE_YAML_PATH = REPO_ROOT / "docs" / "tech" / "v030" / "wechat-sources.example.yaml"


def _load_plugin():
    spec = importlib.util.spec_from_file_location("wechat_local", PLUGIN_PATH)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def _write_fake_wx(directory: Path, body: str) -> Path:
    path = directory / "fake-wx"
    path.write_text("#!/usr/bin/env python3\n" + body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


class WechatLocalPluginTests(unittest.TestCase):
    def setUp(self) -> None:
        self.mod = _load_plugin()
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def test_example_yaml_parses_with_stdlib_parser(self) -> None:
        raw = EXAMPLE_YAML_PATH.read_text(encoding="utf-8")
        parsed = self.mod.parse_simple_yaml(raw)
        self.assertEqual(parsed["version"], 1)
        self.assertGreaterEqual(len(parsed["work_groups"]), 2)
        self.assertEqual(parsed["work_groups"][0]["project_hint"], "ent:proj:harbor-roster")
        self.assertGreaterEqual(len(parsed["intel_groups"]), 2)
        self.assertGreaterEqual(len(parsed["life_groups"]), 1)
        self.assertGreaterEqual(len(parsed["personal_groups"]), 1)
        self.assertIn("业主群", parsed["exclude_groups"])
        self.assertIs(parsed["include_dms"], False)
        self.assertEqual(parsed["dm_whitelist"], [])
        self.assertIs(parsed["articles"]["enabled"], True)
        self.assertEqual(parsed["articles"]["lookback_days"], 7)
        self.assertEqual(parsed["articles"]["max_per_run"], 15)
        self.assertEqual(parsed["articles"]["domain"], "work")

    def test_extract_json_tolerates_daemon_startup_noise(self) -> None:
        noisy = (
            "[wx-daemon] starting background daemon on /tmp/wx.sock...\n"
            "notice: ready\n"
            '{"meta":{"status":"ok"},"sessions":[{"username":"1@chatroom","chat":"Demo"}]}\n'
        )
        parsed = self.mod.extract_json_payload(noisy)
        self.assertIsInstance(parsed, dict)
        self.assertEqual(parsed["sessions"][0]["chat"], "Demo")

    def test_timezone_zero_plus8h_offset_and_future_clamping(self) -> None:
        sh = ZoneInfo("Asia/Shanghai")
        # 2026-12-22 10:26:17 +08:00 == 2026-12-22T02:26:17Z == epoch 1797906377
        ts_int = self.mod.parse_timestamp_ms(1797906377, "2026-12-22 10:26", default_tz=sh)
        self.assertEqual(ts_int, 1797906377000)
        self.assertEqual(self.mod.ms_to_iso(ts_int), "2026-12-22T02:26:17Z")

        # Naive string without integer timestamp anchors to Asia/Shanghai, never UTC.
        ts_naive = self.mod.parse_timestamp_ms(None, "2026-12-22 10:26:00", default_tz=sh)
        self.assertEqual(self.mod.ms_to_iso(ts_naive), "2026-12-22T02:26:00Z")

        # Future timestamp (> now + tolerance) is clamped to now so future_records == 0.
        now_ms = 1797906400000
        clamped, was_future = self.mod.clamp_timestamp_ms(now_ms + 8 * 3600 * 1000, now_ms)
        self.assertTrue(was_future)
        self.assertEqual(clamped, now_ms)

    def test_three_tier_group_bucketing_exclude_priority_and_dm_isolation(self) -> None:
        cfg_file = self.root / "wechat-sources.yaml"
        cfg_file.write_text(
            """
version: 1
work_groups:
  - match: "港口交付"
    project_hint: "ent:proj:harbor-roster"
  - match: "重叠测试群"
intel_groups:
  - match: "AI Agent"
  - match: "公开行业雷达"
    domain: "work:intel:wechat"
  - match: "重叠测试群"
life_groups:
  - match: "家人"
personal_groups:
  - match: "修学"
  - match: "重叠测试群"
exclude_groups:
  - "业主群"
  - "港口交付-业主群"
include_dms: true
dm_whitelist:
  - "关键合伙人"
articles:
  enabled: false
""",
            encoding="utf-8",
        )
        cfg, _, err = self.mod.load_config({"UT_HOME": str(self.root)}, config_override=str(cfg_file))
        self.assertIsNone(err)
        assert cfg is not None

        # 1. Exclude wins even if it also matches work_groups.
        self.assertIsNone(
            self.mod.classify_session(
                {"username": "100@chatroom", "chat": "港口交付-业主群", "chat_type": "group", "is_group": True},
                cfg,
            )
        )
        # 2. Fail-closed: personal_groups beats intel_groups and work_groups on overlap.
        overlap = self.mod.classify_session(
            {"username": "101@chatroom", "chat": "重叠测试群", "chat_type": "group", "is_group": True},
            cfg,
        )
        self.assertEqual(overlap["tier"], "personal_group")
        self.assertEqual(overlap["domain"], "personal:wechat")
        self.assertEqual(overlap["sensitivity"], "private_self")
        self.assertTrue(overlap["is_private"])
        self.assertIsNone(overlap["project_hint"])

        # 3. Work group preserves project_hint and standard work domain.
        work = self.mod.classify_session(
            {"username": "102@chatroom", "chat": "港口交付一线群", "chat_type": "group", "is_group": True},
            cfg,
        )
        self.assertEqual(work["tier"], "work_group")
        self.assertEqual(work["kind"], "wechat_group")
        self.assertEqual(work["domain"], "work")
        self.assertEqual(work["sensitivity"], "standard")
        self.assertFalse(work["is_private"])
        self.assertEqual(work["project_hint"], "ent:proj:harbor-roster")

        # 4. Intel group defaults to personal:wechat_intel + private_self + kind=wechat_intel.
        intel_priv = self.mod.classify_session(
            {"username": "103@chatroom", "chat": "AI Agent 讨论群", "chat_type": "group", "is_group": True},
            cfg,
        )
        self.assertEqual(intel_priv["tier"], "intel_group")
        self.assertEqual(intel_priv["kind"], "wechat_intel")
        self.assertEqual(intel_priv["domain"], "personal:wechat_intel")
        self.assertEqual(intel_priv["sensitivity"], "private_self")
        self.assertTrue(intel_priv["is_private"])

        # 5. Intel group with explicit domain=work:intel:wechat stays work without project_hint.
        intel_work = self.mod.classify_session(
            {"username": "104@chatroom", "chat": "公开行业雷达群", "chat_type": "group", "is_group": True},
            cfg,
        )
        self.assertEqual(intel_work["tier"], "intel_group")
        self.assertEqual(intel_work["kind"], "wechat_intel")
        self.assertEqual(intel_work["domain"], "work:intel:wechat")
        self.assertEqual(intel_work["sensitivity"], "standard")
        self.assertFalse(intel_work["is_private"])
        self.assertIsNone(intel_work["project_hint"])

        # 6. life_groups & personal_groups both classify as private_self personal:wechat.
        life = self.mod.classify_session(
            {"username": "105@chatroom", "chat": "周末家人群", "chat_type": "group", "is_group": True},
            cfg,
        )
        self.assertEqual(life["tier"], "personal_group")
        self.assertEqual(life["domain"], "personal:wechat")
        self.assertEqual(life["sensitivity"], "private_self")

        # 7. Unmatched group is dropped (strict whitelist).
        self.assertIsNone(
            self.mod.classify_session(
                {"username": "106@chatroom", "chat": "随机无关群", "chat_type": "group", "is_group": True},
                cfg,
            )
        )

        # 8. DM respects dm_whitelist and hardcodes private_self + personal:wechat + p2p.
        dm_ok = self.mod.classify_session(
            {"username": "wxid_partner", "chat": "关键合伙人", "chat_type": "private", "is_group": False},
            cfg,
        )
        self.assertEqual(dm_ok["tier"], "dm")
        self.assertEqual(dm_ok["kind"], "wechat_dm")
        self.assertEqual(dm_ok["chat_type"], "p2p")
        self.assertEqual(dm_ok["domain"], "personal:wechat")
        self.assertEqual(dm_ok["sensitivity"], "private_self")
        self.assertTrue(dm_ok["is_private"])

        self.assertIsNone(
            self.mod.classify_session(
                {"username": "wxid_other", "chat": "普通联系人", "chat_type": "private", "is_group": False},
                cfg,
            )
        )
        # Official accounts and system placeholders are never treated as DMs.
        self.assertIsNone(
            self.mod.classify_session(
                {"username": "gh_abc", "chat": "关键合伙人官方号", "chat_type": "official_account", "is_group": False},
                cfg,
            )
        )

    def test_end_to_end_aggregation_link_preservation_articles_and_cursor_idempotency(self) -> None:
        # Mock wx CLI with daemon banner prefix, 3 group tiers, 1 DM, and 3 articles
        # (1 ok mp article, 1 failing mp article that must skip without aborting, 1 tenpay URL that must be filtered).
        phase_file = self.root / "mock_phase.txt"
        phase_file.write_text("run1", encoding="utf-8")
        fake_wx = _write_fake_wx(
            self.root,
            f"""
import json, pathlib, sys
args = sys.argv[1:]
mode = pathlib.Path({str(phase_file)!r}).read_text(encoding="utf-8").strip()

if args[0] == "sessions":
    # Simulate daemon startup notice on stdout before JSON
    print("[wx-daemon] connected to /tmp/wx.sock")
    ts_work = 1797900000 if mode == "run1" else 1797903600
    print(json.dumps({{
        "meta": {{"status": "ok"}},
        "sessions": [
            {{"username": "1001@chatroom", "chat": "港口交付群", "chat_type": "group", "is_group": True, "timestamp": ts_work}},
            {{"username": "1002@chatroom", "chat": "AI 干货群", "chat_type": "group", "is_group": True, "timestamp": 1797900100}},
            {{"username": "1003@chatroom", "chat": "家人生活群", "chat_type": "group", "is_group": True, "timestamp": 1797900200}},
            {{"username": "1004@chatroom", "chat": "小区业主群", "chat_type": "group", "is_group": True, "timestamp": 1797900300}},
            {{"username": "wxid_dm_1", "chat": "重要好友", "chat_type": "private", "is_group": False, "timestamp": 1797900400}},
        ]
    }}))
elif args[0] == "history":
    chat = args[1]
    before_ts = int(args[args.index("--before") + 1]) if "--before" in args else 0
    msgs_by_chat = {{
        "1001@chatroom": [
            {{"local_id": 1, "timestamp": 1797896400, "time": "2026-12-22 07:40", "sender": "Alice", "sender_username": "wxid_a", "type_id": "text", "content": "上午确认岸桥联调窗口"}},
            {{"local_id": 2, "timestamp": 1797900000, "time": "2026-12-22 08:40", "sender": "Bob", "sender_username": "wxid_b", "type_id": "appmsg", "appmsg_type": 6, "content": "[文件] 联调验收清单_v2.pdf (1.8 MB, pdf)"}},
        ],
        "1002@chatroom": [
            {{"local_id": 10, "timestamp": 1797899000, "time": "2026-12-22 08:23", "sender": "Carol", "sender_username": "wxid_c", "type_id": "appmsg", "appmsg_type": 5, "content": "[链接] 2026 AI Agent 工程架构深度复盘"}},
            {{"local_id": 11, "timestamp": 1797899500, "time": "2026-12-22 08:31", "sender": "Dave", "sender_username": "wxid_d", "type_id": "text", "content": "参考开源实现 https://example.com/agent-runtime-2026"}},
            {{"local_id": 12, "timestamp": 1797900100, "time": "2026-12-22 08:41", "sender": "Eve", "sender_username": "wxid_e", "type_id": "appmsg", "appmsg_type": 57, "content": "[引用] 赞同\\n  ↳ Carol: wxid_c: <?xml version=\\"1.0\\"?> <msg> <img aeskey=\\"deadbeef\\" /> </msg>"}},
        ],
        "1003@chatroom": [
            {{"local_id": 20, "timestamp": 1797900200, "time": "2026-12-22 08:43", "sender": "Mom", "sender_username": "wxid_m", "type_id": "text", "content": "晚上回家吃饭"}},
        ],
        "wxid_dm_1": [
            {{"local_id": 30, "timestamp": 1797900400, "time": "2026-12-22 08:46", "sender": "重要好友", "sender_username": "wxid_dm_1", "type_id": "text", "content": "私密个人约定"}},
        ],
    }}
    if mode == "run2":
        msgs_by_chat["1001@chatroom"].append(
            {{"local_id": 3, "timestamp": 1797903600, "time": "2026-12-22 09:40", "sender": "Alice", "sender_username": "wxid_a", "type_id": "text", "content": "下午补充：测试全部通过"}}
        )
    filtered = [m for m in msgs_by_chat.get(chat, []) if m["timestamp"] > before_ts]
    print(json.dumps({{"username": chat, "messages": filtered}}))
elif args[0] == "articles" and args[1] == "list":
    print(json.dumps({{
        "count": 3,
        "articles": [
            {{
                "account": "航运前沿",
                "account_username": "gh_shipping",
                "canonical_id": "MzIyNTU2NzM2OA==|2247965285|1",
                "title": "自动化码头调度实践",
                "digest": "聚焦港口自动化最新趋势",
                "topic": "科技",
                "timestamp": 1797901200,
                "time": "2026-12-22 09:00",
                "url": "https://mp.weixin.qq.com/s?__biz=MzIyNTU2NzM2OA==&mid=2247965285&idx=1&sn=abc"
            }},
            {{
                "account": "抓取失败号",
                "account_username": "gh_broken",
                "canonical_id": "MzIyNTU2NzM2OA==|2247965286|1",
                "title": "这篇会抓取失败",
                "digest": "模拟单篇超时",
                "timestamp": 1797901300,
                "time": "2026-12-22 09:01",
                "url": "https://mp.weixin.qq.com/s?__biz=MzIyNTU2NzM2OA==&mid=2247965286&idx=1&sn=fail"
            }},
            {{
                "account": "微信支付",
                "account_username": "gh_pay",
                "canonical_id": "https://tenpay.wechatpay.cn/pay/123",
                "title": "支付凭证",
                "timestamp": 1797901400,
                "time": "2026-12-22 09:03",
                "url": "https://tenpay.wechatpay.cn/cgi-bin/mmpayweb-bin/jumpuserroll?id=1"
            }},
        ]
    }}))
elif args[0] == "articles" and args[1] == "fetch":
    url = args[2]
    if "sn=fail" in url:
        sys.stderr.write("HTTP 502 upstream error\\n")
        sys.exit(1)
    print(json.dumps({{
        "account": "航运前沿",
        "canonical_id": "MzIyNTU2NzM2OA==|2247965285|1",
        "title": "自动化码头调度实践",
        "url": url,
        "markdown": "## 核心观点\\n\\n通过多智能体调度提升岸桥效率 18%。",
        "char_count": 32,
        "cached": False
    }}))
""",
        )

        cfg_dir = self.root / "config"
        cfg_dir.mkdir(parents=True, exist_ok=True)
        cfg_file = cfg_dir / "wechat-sources.yaml"
        cfg_file.write_text(
            f"""
version: 1
wx_bin: "{fake_wx}"
lookback_days: 7
tz: "Asia/Shanghai"
work_groups:
  - match: "港口交付"
    project_hint: "ent:proj:harbor-roster"
intel_groups:
  - match: "AI 干货群"
life_groups:
  - match: "家人生活群"
exclude_groups:
  - "业主群"
include_dms: true
dm_whitelist:
  - "重要好友"
articles:
  enabled: true
  lookback_days: 7
  max_per_run: 10
  domain: "work"
""",
            encoding="utf-8",
        )

        env = {
            **os.environ,
            "UT_HOME": str(self.root),
            "MOCK_WX_PHASE": "run1",
        }
        # 1) --dry-run produces all 5 items (work_group, intel_group, life_group, dm, 1 ok article)
        #    and does NOT create cursor or lock files!
        proc_dry = subprocess.run(
            [sys.executable, str(PLUGIN_PATH), "--dry-run"],
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )
        self.assertEqual(proc_dry.returncode, 0, proc_dry.stderr)
        state_file = self.root / "state" / "wechat-local-cursor.json"
        lock_file = self.root / "state" / "wechat-local.lock"
        self.assertFalse(state_file.exists(), "--dry-run must not write cursor file")
        self.assertFalse(lock_file.exists(), "--dry-run must not create lock file")

        dry_items = [json.loads(line) for line in proc_dry.stdout.splitlines() if line.strip()]
        self.assertEqual(len(dry_items), 5)
        by_kind = {item["kind"]: [] for item in dry_items}
        for item in dry_items:
            by_kind[item["kind"]].append(item)
        self.assertEqual(len(by_kind["wechat_group"]), 2)
        self.assertEqual(len(by_kind["wechat_intel"]), 1)
        self.assertEqual(len(by_kind["wechat_dm"]), 1)
        self.assertEqual(len(by_kind["wechat_article"]), 1)

        # Verify work group day aggregation & file preservation
        work_item = [x for x in by_kind["wechat_group"] if not x["is_private"]][0]
        self.assertEqual(work_item["domain"], "work")
        self.assertEqual(work_item["sensitivity"], "standard")
        self.assertEqual(work_item["project_hint"], "ent:proj:harbor-roster")
        self.assertTrue(work_item["id"].startswith("wechat_group:"))
        self.assertTrue(work_item["id"].endswith(":2026-12-22"))
        self.assertIn("当日分享与附件", work_item["body"])
        self.assertIn("[文件] 联调验收清单_v2.pdf (1.8 MB, pdf)", work_item["body"])
        self.assertEqual(work_item["ts"], "2026-12-22T00:40:00Z")

        # Verify intel group default isolation + link/article-title preservation + XML noise cleanup
        intel_item = by_kind["wechat_intel"][0]
        self.assertEqual(intel_item["domain"], "personal:wechat_intel")
        self.assertEqual(intel_item["sensitivity"], "private_self")
        self.assertTrue(intel_item["is_private"])
        self.assertNotIn("project_hint", intel_item)
        self.assertIn("当日分享与附件", intel_item["body"])
        self.assertIn("[链接] 2026 AI Agent 工程架构深度复盘", intel_item["body"])
        self.assertIn("https://example.com/agent-runtime-2026", intel_item["body"])
        self.assertNotIn("aeskey", intel_item["body"])
        self.assertIn("[图片]", intel_item["body"])

        # Verify life/personal group and DM privacy redline
        life_item = [x for x in by_kind["wechat_group"] if x["is_private"]][0]
        self.assertEqual(life_item["domain"], "personal:wechat")
        self.assertEqual(life_item["sensitivity"], "private_self")
        self.assertNotIn("project_hint", life_item)

        dm_item = by_kind["wechat_dm"][0]
        self.assertEqual(dm_item["domain"], "personal:wechat")
        self.assertEqual(dm_item["sensitivity"], "private_self")
        self.assertTrue(dm_item["is_private"])
        self.assertEqual(dm_item["chat_type"], "p2p")
        self.assertNotIn("project_hint", dm_item)

        # Verify article: ok article ingested, failing article warned & skipped, tenpay filtered out
        art_item = by_kind["wechat_article"][0]
        self.assertEqual(art_item["id"], "wechat_article:MzIyNTU2NzM2OA_2247965285_1")
        self.assertEqual(art_item["domain"], "work:intel:wechat")
        self.assertEqual(art_item["sensitivity"], "standard")
        self.assertIn("岸桥效率 18%", art_item["body"])
        self.assertIn("article_fetch_failed", proc_dry.stderr)

        # 2) Real run 1 writes cursor atomically (0600)
        proc_r1 = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )
        self.assertEqual(proc_r1.returncode, 0, proc_r1.stderr)
        self.assertTrue(state_file.is_file())
        self.assertEqual(len([l for l in proc_r1.stdout.splitlines() if l.strip()]), 5)

        # 3) Idempotent repeat run with no new messages emits 0 items
        proc_idem = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )
        self.assertEqual(proc_idem.returncode, 0, proc_idem.stderr)
        self.assertEqual([l for l in proc_idem.stdout.splitlines() if l.strip()], [])

        # 4) Run 2 adds one afternoon message to work group: re-emits ONLY work group for 2026-12-22
        #    containing BOTH morning AND afternoon messages (lossless same-day upsert!).
        phase_file.write_text("run2", encoding="utf-8")
        proc_r2 = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )
        self.assertEqual(proc_r2.returncode, 0, proc_r2.stderr)
        r2_items = [json.loads(l) for l in proc_r2.stdout.splitlines() if l.strip()]
        self.assertEqual(len(r2_items), 1)
        self.assertEqual(r2_items[0]["id"], work_item["id"])
        self.assertIn("上午确认岸桥联调窗口", r2_items[0]["body"])
        self.assertIn("下午补充：测试全部通过", r2_items[0]["body"])

    def test_missing_config_and_missing_wx_degrade_gracefully(self) -> None:
        # Missing config exits 0 with structured JSON warning on stderr and empty stdout.
        proc_no_cfg = subprocess.run(
            [sys.executable, str(PLUGIN_PATH)],
            capture_output=True,
            text=True,
            env={**os.environ, "UT_HOME": str(self.root)},
            check=False,
        )
        self.assertEqual(proc_no_cfg.returncode, 0)
        self.assertEqual(proc_no_cfg.stdout.strip(), "")
        self.assertIn("config_unavailable", proc_no_cfg.stderr)

        # Missing wx binary exits 0 with warning JSON and empty stdout (never crashes other sources).
        cfg_dir = self.root / "config"
        cfg_dir.mkdir(parents=True, exist_ok=True)
        (cfg_dir / "wechat-sources.yaml").write_text(
            'version: 1\nwx_bin: "/nonexistent/wx-missing"\nwork_groups:\n  - match: "Demo"\narticles:\n  enabled: false\n',
            encoding="utf-8",
        )
        proc_no_wx = subprocess.run(
            [sys.executable, str(PLUGIN_PATH), "--dry-run"],
            capture_output=True,
            text=True,
            env={**os.environ, "UT_HOME": str(self.root)},
            check=False,
        )
        self.assertEqual(proc_no_wx.returncode, 0)
        self.assertEqual(proc_no_wx.stdout.strip(), "")
        self.assertIn("wx_unavailable", proc_no_wx.stderr)

    def test_installed_wx_that_fails_exits_nonzero_without_traceback(self) -> None:
        fake_wx = _write_fake_wx(self.root, "import sys\nsys.stderr.write('daemon lost permission\\n')\nsys.exit(3)\n")
        cfg_dir = self.root / "config"
        cfg_dir.mkdir(parents=True, exist_ok=True)
        (cfg_dir / "wechat-sources.yaml").write_text(
            f'version: 1\nwx_bin: "{fake_wx}"\nwork_groups:\n  - match: "Demo"\narticles:\n  enabled: false\n',
            encoding="utf-8",
        )
        proc = subprocess.run(
            [sys.executable, str(PLUGIN_PATH), "--dry-run"],
            capture_output=True,
            text=True,
            env={**os.environ, "UT_HOME": str(self.root)},
            check=False,
        )
        self.assertEqual(proc.returncode, 2)
        self.assertEqual(proc.stdout.strip(), "")
        self.assertIn("wx_unavailable", proc.stderr)
        self.assertNotIn("Traceback", proc.stderr)

    def test_history_backward_pagination_walks_multiple_pages(self) -> None:
        # Generate 135 messages (exceeds HISTORY_PAGE_SIZE=100) so pagination must invoke --after.
        fake_wx = _write_fake_wx(
            self.root,
            r"""
import json, sys
args = sys.argv[1:]
limit = int(args[args.index("-n") + 1]) if "-n" in args else 50
before_ts = int(args[args.index("--before") + 1]) if "--before" in args else 0
after_ts = int(args[args.index("--after") + 1]) if "--after" in args else None
base = 1797890000
all_msgs = [
    {"local_id": i + 1, "timestamp": base + i * 10, "sender": "U", "content": f"msg-{i}"}
    for i in range(135)
]
filtered = [m for m in all_msgs if m["timestamp"] > before_ts and (after_ts is None or m["timestamp"] < after_ts)]
# Mimic real `wx history`: returns the newest `limit` messages in chronological ascending order.
page = filtered[-limit:]
print(json.dumps({"username": args[1], "messages": page}))
""",
        )
        cfg = {
            "wx_bin": str(fake_wx),
            "timeout_secs": 10,
            "max_messages_per_chat": 200,
        }
        msgs, err = self.mod.fetch_chat_messages_since(
            cfg, "999@chatroom", 1797890000, ZoneInfo("Asia/Shanghai")
        )
        self.assertIsNone(err)
        self.assertEqual(len(msgs), 135)

    def test_delta_msgs_only_emits_new_sink_text_and_suppresses_self_only(self) -> None:
        tz = ZoneInfo("Asia/Shanghai")
        now_ms = 1798350000000
        meta = {
            "username": "wx_friend_1",
            "chat_name": "FriendA",
            "tier": "dm",
            "kind": "wechat_dm",
            "domain": "personal",
            "sensitivity": "private_self",
            "is_private": True,
            "chat_type": "p2p",
        }
        m1 = {"local_id": 10, "timestamp": 1798340000, "sender": "FriendA", "is_self": False, "content": "早上好旧消息"}
        m2 = {"local_id": 11, "timestamp": 1798345000, "sender": "FriendA", "is_self": False, "content": "下午新提问"}
        m3 = {"local_id": 12, "timestamp": 1798346000, "sender": "我", "is_self": True, "content": "收到"}

        rec_other, _ = self.mod.build_day_record(
            meta, "2026-12-27",
            [(1798340000000, 10, m1), (1798345000000, 11, m2)],
            local_tz=tz, now_ms=now_ms, max_messages_per_day=300,
            delta_msgs=[(1798345000000, 11, m2)],
        )
        self.assertTrue(rec_other["emit_sink_event"])
        self.assertIn("下午新提问", rec_other["sink_text"])
        self.assertNotIn("早上好旧消息", rec_other["sink_text"])
        self.assertEqual(rec_other["message_id"], "2026-12-27:11")

        rec_self, _ = self.mod.build_day_record(
            meta, "2026-12-27",
            [(1798340000000, 10, m1), (1798346000000, 12, m3)],
            local_tz=tz, now_ms=now_ms, max_messages_per_day=300,
            delta_msgs=[(1798346000000, 12, m3)],
        )
        self.assertFalse(rec_self["emit_sink_event"])
        self.assertEqual(rec_self["message_id"], "2026-12-27:12")


if __name__ == "__main__":
    unittest.main()
