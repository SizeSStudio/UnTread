"""Unit tests for deploy/v030/plugins/synthesize-macro-graph.py."""

from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import sqlite3
import stat
import sys
import tempfile
import unittest

SCRIPT_PATH = Path(__file__).resolve().parent.parent / "synthesize-macro-graph.py"


def load_module():
    spec = importlib.util.spec_from_file_location("synthesize_macro_graph", SCRIPT_PATH)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    sys.modules["synthesize_macro_graph"] = mod
    spec.loader.exec_module(mod)
    return mod


def create_fixture_home(root: Path) -> Path:
    (root / "config").mkdir(parents=True, exist_ok=True)
    (root / "briefs").mkdir(parents=True, exist_ok=True)

    (root / "config" / "project-tiers.yaml").write_text(
        """version: 1
tiers:
  ent:proj:vision-2027: P0
  ent:proj:platform-core: P0
  ent:proj:harbor-alpha: P0
  ent:proj:compliance-cra: P0
  ent:proj:eco-alliance-mou: P1
""",
        encoding="utf-8",
    )

    (root / "config" / "macro-relations.yaml").write_text(
        """version: 1
people_profiles:
  - id: ent:person:alex
    name: Alex Chen
    summary: "VP of Delivery"
    role: "VP of Delivery"
    org: "Example Robotics"
    circle: executive
    stance: "Sponsor"
  - id: ent:person:kin
    name: Jordan Lee
    summary: "Family contact"
    circle: life
    visibility: private_self
    private: true
relations:
  - src: ent:proj:compliance-cra
    rel: constrains
    dst: ent:proj:harbor-alpha
    weight: 0.95
    visibility: standard
    note: "EU cyber compliance gates acceptance"
    evidence_artifact: art:doc:cra
    evidence_quote: "CRA compliance gates Harbor Alpha acceptance"
  - src: ent:person:owner
    rel: reports_to
    dst: ent:person:alex
    weight: 1.0
    visibility: standard
    note: "Reporting line"
  - src: ent:person:owner
    rel: family_of
    dst: ent:person:kin
    weight: 1.0
    visibility: private_self
    private: true
    note: "Family"
""",
        encoding="utf-8",
    )

    (root / "briefs" / "harbor-alpha.json").write_text(
        json.dumps(
            {
                "version": 2,
                "entityId": "ent:proj:harbor-alpha",
                "slug": "harbor-alpha",
                "projectName": "Harbor Alpha Fleet Delivery",
                "statusLevel": "amber",
                "statusLabel": "Pending CRA",
                "stage": "Site Trial",
                "oneLiner": "Site trial underway; CRA compliance gates acceptance.",
                "keyPeople": [{"name": "Sam Lin", "role": "Site Lead"}],
            }
        ),
        encoding="utf-8",
    )

    db_path = root / "ut-kb.sqlite"
    conn = sqlite3.connect(db_path)
    conn.executescript(
        """
        CREATE TABLE entities(id TEXT PRIMARY KEY, kind TEXT, domain TEXT, name TEXT, summary TEXT, aliases_json TEXT, updated_at TEXT);
        CREATE TABLE artifacts(id TEXT PRIMARY KEY, kind TEXT, category TEXT, domain TEXT, entity_id TEXT, mount_id TEXT, uri TEXT, title TEXT, summary TEXT, mtime INTEGER, sensitivity TEXT, lifecycle TEXT);
        CREATE TABLE chunks(id INTEGER PRIMARY KEY, artifact_id TEXT, domain TEXT, entity_id TEXT, ordinal INTEGER, heading TEXT, raw_text TEXT, est_tokens INTEGER);
        CREATE TABLE relations(src TEXT, dst TEXT, rel TEXT, weight REAL, confidence TEXT, evidence_artifact TEXT, evidence_version TEXT, evidence_quote TEXT, meta_json TEXT, first_seen TEXT, last_seen TEXT, PRIMARY KEY(src,dst,rel));
        CREATE TABLE human_overrides(target_key TEXT PRIMARY KEY, target_kind TEXT, verdict TEXT, override_lifecycle TEXT, pin_canonical INTEGER, note TEXT, updated_at TEXT);
        CREATE TABLE entity_merges(alias_id TEXT PRIMARY KEY, canonical_id TEXT, reason TEXT, confidence TEXT, evidence_artifact TEXT, updated_at TEXT);

        INSERT INTO entities VALUES
          ('ent:proj:vision-2027','project','work:project:vision-2027','Vision 2027 Strategy','2027 strategic roadmap','[]','2026-12-20'),
          ('ent:proj:platform-core','project','work:project:platform-core','Platform Core v2','Shared autonomy platform','["Platform Core"]','2026-12-20'),
          ('ent:proj:harbor-alpha','project','work:project:harbor-alpha','Harbor Alpha','Port fleet deployment','["Harbor Alpha"]','2026-12-20'),
          ('ent:proj:compliance-cra','project','work:project:compliance-cra','CRA Compliance','Cyber compliance program','["CRA"]','2026-12-20'),
          ('ent:proj:eco-alliance-mou','project','work:project:eco-alliance-mou','Eco Alliance MOU','Partner alliance MOU','[]','2026-12-20'),
          ('ent:person:owner','person','work:main','Owner','Owner','["Owner"]','2026-12-20'),
          ('ent:person:alex','person','work:main','Alex Chen','协作者（来源：online:feishu）','["Alex"]','2026-12-20'),
          ('ent:person:sam','person','work:main','Sam Lin','协作者（本体骨架抽取）','["Sam"]','2026-12-20'),
          ('ent:person:sam-dup','person','work:main','Sam Lin (林三)','协作者（来源：online:feishu）','["Sam Lin"]','2026-12-20'),
          ('ent:person:client1','person','work:project:harbor-alpha','Morgan Patel','Client Program Director','[]','2026-12-20'),
          ('ent:person:low1','person','work:main','Noise Peer A','协作者（本体骨架抽取）','[]','2026-12-20'),
          ('ent:person:kin','person','personal:life','Jordan Lee','Family','[]','2026-12-20');

        INSERT INTO artifacts VALUES
          ('art:doc:cra','feishu_doc','external_source','work:project:harbor-alpha','ent:proj:harbor-alpha','source:feishu_doc','doc://1','Harbor Alpha Architecture & CRA','CRA doc',1797900000,'standard','canonical'),
          ('art:priv:1','wechat_dm','external_source','personal:wechat',NULL,'source:wechat_dm','dm://1','[Private Contact] 微信私聊实录 (2026-12-21, 3条)','s',1797900000,'private_self','canonical');

        INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
          ('art:doc:cra','work:project:harbor-alpha','ent:proj:harbor-alpha',0,'Overview','CRA compliance gates Harbor Alpha acceptance. Field findings from Harbor Alpha feed into Platform Core v2 roadmap.',30),
          ('art:priv:1','personal:wechat',NULL,0,'DM','Private diary note should never ground work LLM edges.',12);

        INSERT INTO relations VALUES
          ('ent:person:sam','ent:proj:harbor-alpha','role_in',1.0,'observed','art:doc:cra','','Lead','{"role":"Delivery Architect"}','2026-12-20','2026-12-20'),
          ('ent:person:owner','ent:person:client1','client_contact_of',0.9,'observed','art:doc:cra','','Primary counterpart','{}','2026-12-20','2026-12-20'),
          ('ent:person:owner','ent:person:low1','interacts_with',1.1,'observed','art:doc:cra','','Low weight group co-occurrence','{}','2026-12-20','2026-12-20'),
          ('ent:person:owner','ent:person:sam','interacts_with',3.8,'observed','art:doc:cra','','High weight core collaboration','{}','2026-12-20','2026-12-20');
        """
    )
    conn.commit()
    conn.close()
    return db_path


class SynthesizeMacroGraphTests(unittest.TestCase):
    def test_deterministic_contract_dedupe_denoise_and_privacy(self) -> None:
        mod = load_module()
        with tempfile.TemporaryDirectory() as td:
            home = Path(td)
            db_path = create_fixture_home(home)
            result = mod.synthesize(home, db_path, deterministic_only=True)

            # Frozen top-level contract
            self.assertEqual(result["version"], 1)
            self.assertIn("generatedAt", result)
            stats = result["stats"]
            for k in ("projects", "projectEdges", "people", "personEdges", "curatedEdges"):
                self.assertIn(k, stats)
            self.assertEqual(stats["projects"], 5)
            self.assertGreaterEqual(stats["curatedEdges"], 3)

            # Project layers & strict categories
            pg = result["projectGraph"]
            self.assertEqual([l["id"] for l in pg["layers"]], ["strategy", "platform", "delivery", "ecosystem"])
            by_pid = {n["id"]: n for n in pg["nodes"]}
            self.assertEqual(by_pid["ent:proj:vision-2027"]["layer"], "strategy")
            self.assertEqual(by_pid["ent:proj:platform-core"]["layer"], "platform")
            self.assertEqual(by_pid["ent:proj:harbor-alpha"]["layer"], "delivery")
            self.assertEqual(by_pid["ent:proj:eco-alliance-mou"]["layer"], "ecosystem")
            for e in pg["edges"]:
                self.assertIn(e["category"], {"hierarchy", "dependency", "tension", "synergy"})
            # Cross-project evidence scan detected Harbor Alpha -> Platform Core feeds_into
            self.assertTrue(
                any(
                    e["src"] == "ent:proj:harbor-alpha"
                    and e["dst"] == "ent:proj:platform-core"
                    and e["evidenceArtifactId"] == "art:doc:cra"
                    for e in pg["edges"]
                )
            )
            # Curated constrains edge present
            self.assertTrue(
                any(
                    e["src"] == "ent:proj:compliance-cra"
                    and e["dst"] == "ent:proj:harbor-alpha"
                    and e["rel"] == "constrains"
                    and e["confidence"] == "curated"
                    for e in pg["edges"]
                )
            )

            # People dedupe, boilerplate-free roles, low-weight interacts_with filtered out, privacy flags
            ppl = result["peopleGraph"]
            self.assertEqual([c["id"] for c in ppl["circles"]], ["executive", "internal", "external", "life"])
            p_ids = {n["id"] for n in ppl["nodes"]}
            # Bilingual duplicate `ent:person:sam-dup` merged into `ent:person:sam`
            self.assertFalse("ent:person:sam" in p_ids and "ent:person:sam-dup" in p_ids)
            for n in ppl["nodes"]:
                self.assertFalse(n["role"].startswith("协作者（"))
            kin = next(n for n in ppl["nodes"] if n["id"] == "ent:person:kin")
            self.assertEqual(kin["circle"], "life")
            self.assertTrue(kin["private"])

            for e in ppl["edges"]:
                self.assertIn(e["category"], {"hierarchy", "synergy", "tension", "external", "life"})
            # Low-weight interacts_with (weight 1.1) to low1 is filtered out!
            self.assertFalse(
                any(e["dst"] == "ent:person:low1" and e["rel"] == "interacts_with" for e in ppl["edges"])
            )
            # High-weight interacts_with (3.8) to sam is kept
            self.assertTrue(
                any(e["rel"] == "interacts_with" and e["weight"] >= 3.5 for e in ppl["edges"])
            )
            # family_of edge is marked private=True and category=life
            fam_edge = next(e for e in ppl["edges"] if e["rel"] == "family_of")
            self.assertTrue(fam_edge["private"])
            self.assertEqual(fam_edge["category"], "life")

    def test_llm_hallucination_and_private_evidence_rejection(self) -> None:
        mod = load_module()
        with tempfile.TemporaryDirectory() as td:
            home = Path(td)
            db_path = create_fixture_home(home)
            conn = mod.open_kb_readonly(db_path)
            try:
                proposals = [
                    # 1. Valid grounded edge
                    {
                        "src": "ent:proj:harbor-alpha",
                        "dst": "ent:proj:platform-core",
                        "rel": "feeds_into",
                        "evidence_artifact": "art:doc:cra",
                        "evidence_quote": "Harbor Alpha feed into Platform Core v2 roadmap",
                        "summary": "Grounded feed",
                    },
                    # 2. Fake artifact ID -> MUST reject
                    {
                        "src": "ent:proj:vision-2027",
                        "dst": "ent:proj:platform-core",
                        "rel": "depends_on",
                        "evidence_artifact": "art:does-not-exist",
                        "evidence_quote": "invented quote",
                    },
                    # 3. Existing artifact but fabricated quote -> MUST reject
                    {
                        "src": "ent:proj:vision-2027",
                        "dst": "ent:proj:harbor-alpha",
                        "rel": "blocks",
                        "evidence_artifact": "art:doc:cra",
                        "evidence_quote": "completely fabricated sentence not in doc",
                    },
                    # 4. Private artifact cited -> MUST reject
                    {
                        "src": "ent:proj:vision-2027",
                        "dst": "ent:proj:harbor-alpha",
                        "rel": "affects",
                        "evidence_artifact": "art:priv:1",
                        "evidence_quote": "Private diary note should never ground",
                    },
                    # 5. Disallowed family_of in work LLM -> MUST reject
                    {
                        "src": "ent:proj:vision-2027",
                        "dst": "ent:proj:harbor-alpha",
                        "rel": "family_of",
                        "evidence_artifact": "art:doc:cra",
                        "evidence_quote": "CRA compliance gates Harbor Alpha acceptance",
                    },
                ]
                accepted, rejected = mod.validate_llm_edge_proposals(
                    conn,
                    proposals,
                    allowed_node_ids={
                        "ent:proj:vision-2027",
                        "ent:proj:platform-core",
                        "ent:proj:harbor-alpha",
                    },
                    allowed_rels=mod.LLM_ALLOWED_PROJECT_RELS,
                )
                self.assertEqual(len(accepted), 1)
                self.assertEqual(rejected, 4)
                self.assertEqual(accepted[0]["evidenceArtifactId"], "art:doc:cra")
            finally:
                conn.close()

    def test_dry_run_and_apply_to_db_via_official_cli(self) -> None:
        mod = load_module()
        with tempfile.TemporaryDirectory() as td:
            home = Path(td)
            db_path = create_fixture_home(home)
            out_path = home / "briefs" / "macro-graph.json"

            rc = mod.main(["--home", str(home), "--deterministic-only", "--dry-run"])
            self.assertEqual(rc, 0)
            self.assertFalse(out_path.exists())

            # Create a mock `ut` binary recording invocations.
            log_file = home / "ut-calls.log"
            mock_ut = home / "mock-ut"
            mock_ut.write_text(
                f"#!/bin/sh\necho \"$@\" >> {log_file}\nexit 0\n",
                encoding="utf-8",
            )
            mock_ut.chmod(stat.S_IRWXU)

            rc = mod.main(
                [
                    "--home",
                    str(home),
                    "--deterministic-only",
                    "--apply-to-db",
                    "--ut-bin",
                    str(mock_ut),
                ]
            )
            self.assertEqual(rc, 0)
            self.assertTrue(out_path.is_file())
            written = json.loads(out_path.read_text(encoding="utf-8"))
            self.assertEqual(written["version"], 1)
            # Verify --apply-to-db wrote via `ut kb relation set` if any high-weight non-curated edge qualified
            if log_file.exists():
                self.assertIn("kb relation set", log_file.read_text(encoding="utf-8"))

    def test_wave7c_layering_edge_cap_merchant_filter_external_circle_and_daily_report_denoise(self) -> None:
        mod = load_module()
        with tempfile.TemporaryDirectory() as td:
            home = Path(td)
            (home / "config").mkdir(parents=True, exist_ok=True)
            (home / "briefs").mkdir(parents=True, exist_ok=True)
            (home / "config" / "project-tiers.yaml").write_text(
                """version: 1
tiers:
  ent:proj:annual-vision: P0
  ent:proj:kickoff-2027: P0
  ent:proj:core-platform-v2: P0
  ent:proj:compliance-cra: P0
  ent:proj:port-hamburg: P0
  ent:proj:site-neom-fms: P1
  ent:proj:site-agv-incheon: P0
  ent:proj:partner-mou: P1
  ent:proj:site-vision-film: P1
""",
                encoding="utf-8",
            )
            db_path = home / "ut-kb.sqlite"
            conn = sqlite3.connect(db_path)
            conn.executescript(
                """
                CREATE TABLE entities(id TEXT PRIMARY KEY, kind TEXT, domain TEXT, name TEXT, summary TEXT, aliases_json TEXT, updated_at TEXT);
                CREATE TABLE artifacts(id TEXT PRIMARY KEY, kind TEXT, category TEXT, domain TEXT, entity_id TEXT, mount_id TEXT, uri TEXT, title TEXT, summary TEXT, mtime INTEGER, sensitivity TEXT, lifecycle TEXT);
                CREATE TABLE chunks(id INTEGER PRIMARY KEY, artifact_id TEXT, domain TEXT, entity_id TEXT, ordinal INTEGER, heading TEXT, raw_text TEXT, est_tokens INTEGER);
                CREATE TABLE relations(src TEXT, dst TEXT, rel TEXT, weight REAL, confidence TEXT, evidence_artifact TEXT, evidence_version TEXT, evidence_quote TEXT, meta_json TEXT, first_seen TEXT, last_seen TEXT, PRIMARY KEY(src,dst,rel));
                CREATE TABLE human_overrides(target_key TEXT PRIMARY KEY, target_kind TEXT, verdict TEXT, override_lifecycle TEXT, pin_canonical INTEGER, note TEXT, updated_at TEXT);
                CREATE TABLE entity_merges(alias_id TEXT PRIMARY KEY, canonical_id TEXT, reason TEXT, confidence TEXT, evidence_artifact TEXT, updated_at TEXT);

                INSERT INTO entities VALUES
                  ('ent:org:acme','org','work:main','Acme Robotics','Internal org','[]','2026-12-20'),
                  ('ent:org:client-port','org','work:main','Harbor GmbH','External port client','[]','2026-12-20'),
                  ('ent:org:audit-ey','org','work:main','EY Advisory','External audit','[]','2026-12-20'),
                  ('ent:proj:annual-vision','project','work:main','五年战略母本','Master strategy','[]','2026-12-20'),
                  ('ent:proj:kickoff-2027','project','work:main','2027 产研项目规划','Annual plan','[]','2026-12-20'),
                  ('ent:proj:core-platform-v2','project','work:main','Core 调度平台 (PRJ-03)','Reusable platform','[]','2026-12-20'),
                  ('ent:proj:compliance-cra','project','work:main','安全与合规（Compliance · CRA）','Compliance base','[]','2026-12-20'),
                  ('ent:proj:port-hamburg','project','work:main','汉堡港交付与安全','Port delivery mentioning CRA safety','[]','2026-12-20'),
                  ('ent:proj:site-neom-fms','project','work:main','海外站点项目 FMS 评估','Site FMS assessment','[]','2026-12-20'),
                  ('ent:proj:site-agv-incheon','project','work:main','港口 54 AGVs 交付项目','Port AGV deployment cooperation','[]','2026-12-20'),
                  ('ent:proj:partner-mou','project','work:main','海外战略合作与 MOU','Strategic partnership MOU','[]','2026-12-20'),
                  ('ent:proj:site-vision-film','project','work:main','粮库智能化与愿景片','Promo vision film','[]','2026-12-20'),
                  ('ent:person:owner','person','work:main','Owner','VP Engineering','["Owner","owner-corp-domain"]','2026-12-20'),
                  ('ent:person:assistant','person','work:main','Pat Lin','CEO Assistant','["Pat Lin"]','2026-12-20'),
                  ('ent:person:daily-a','person','work:main','Daily Sender A','协作者（来源：online:feishu）','[]','2026-12-20'),
                  ('ent:person:daily-b','person','work:main','Daily Sender B','协作者（来源：online:feishu）','[]','2026-12-20'),
                  ('ent:person:ext-client','person','work:main','Henrik Client','IT Security Lead','["Henrik Client"]','2026-12-20'),
                  ('ent:person:ext-audit','person','work:main','Forrest Audit','Cybersecurity Manager','["Forrest Audit"]','2026-12-20');

                INSERT INTO artifacts VALUES
                  ('art:req:1','feishu_mail','external_source','work:main','ent:proj:port-hamburg','source:feishu_mail','mail://1','Port IT Security Requirements','Security spec',1797900000,'standard','canonical'),
                  ('art:daily:1','feishu_mail','external_source','work:main','ent:proj:port-hamburg','source:feishu_mail','mail://2','Re: 【日报】站点质保项目日报-2026-12-21','Daily report',1797900000,'standard','canonical'),
                  ('plugin:wechat-local:wechat_dm:shop1:2026-12-21','wechat_dm','external_source','personal:wechat',NULL,'source:wechat_dm','dm://shop1','[笑屋大蛋糕-芭菲（愚园路店）] 微信私聊实录 (2026-12-21, 5条)','[小程序] 联名上新',1797900000,'private_self','canonical'),
                  ('plugin:wechat-local:wechat_dm:kefu1:2026-12-21','wechat_dm','external_source','personal:wechat',NULL,'source:wechat_dm','dm://kefu1','[某品牌客服1号] 微信私聊实录 (2026-12-21, 5条)','售后回复',1797900000,'private_self','canonical'),
                  ('plugin:wechat-local:wechat_dm:human1:2026-12-21','wechat_dm','external_source','personal:wechat',NULL,'source:wechat_dm','dm://human1','[宝] 微信私聊实录 (2026-12-21, 6条)','晚饭吃什么',1797900000,'private_self','canonical');

                INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                  ('art:req:1','work:main','ent:proj:port-hamburg',0,'Req','Port IT security requirements review.',10),
                  ('art:daily:1','work:main','ent:proj:port-hamburg',0,'Daily','Daily status update.',5),
                  ('plugin:wechat-local:wechat_dm:shop1:2026-12-21','personal:wechat',NULL,0,'DM','[小程序] 联名上新限时优惠',10),
                  ('plugin:wechat-local:wechat_dm:human1:2026-12-21','personal:wechat',NULL,0,'DM','晚饭吃什么',5);

                INSERT INTO relations VALUES
                  ('ent:person:owner','ent:org:acme','belongs_to',1.0,'observed','art:req:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:assistant','ent:org:acme','belongs_to',1.0,'observed','art:req:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:assistant','ent:proj:port-hamburg','participates_in',0.9,'observed','art:req:1','','Port coordination','{}','2026-12-20','2026-12-20'),
                  ('ent:person:daily-a','ent:org:acme','belongs_to',1.0,'observed','art:daily:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:daily-b','ent:org:acme','belongs_to',1.0,'observed','art:daily:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ext-client','ent:org:client-port','belongs_to',1.0,'observed','art:req:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ext-audit','ent:org:audit-ey','belongs_to',1.0,'observed','art:req:1','','','{}','2026-12-20','2026-12-20'),
                  -- Duplicate edges between same project pair (must dedupe to single highest priority!)
                  ('ent:proj:compliance-cra','ent:proj:port-hamburg','constrains',0.95,'curated','art:req:1','','CRA gates port','{}','2026-12-20','2026-12-20'),
                  ('ent:proj:port-hamburg','ent:proj:compliance-cra','interacts_with',0.8,'inferred','art:req:1','','weak reverse','{}','2026-12-20','2026-12-20'),
                  ('ent:proj:compliance-cra','ent:proj:port-hamburg','affects',0.7,'inferred','art:req:1','','weak dup','{}','2026-12-20','2026-12-20'),
                  -- Daily report high-weight interacts_with (MUST be filtered out!)
                  ('ent:person:daily-a','ent:person:daily-b','interacts_with',4.5,'observed','art:daily:1','','Re: 【日报】站点质保项目日报-2026-12-21','{}','2026-12-20','2026-12-20'),
                  -- Real external client collaboration (MUST be retained as external!)
                  ('ent:person:ext-client','ent:person:owner','interacts_with',1.9,'observed','art:req:1','','Port IT Security Requirements','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ext-audit','ent:person:owner','interacts_with',2.2,'observed','art:req:1','','CRA Compliance Review','{}','2026-12-20','2026-12-20');
                """
            )
            conn.commit()
            conn.close()

            res = mod.synthesize(home, db_path, deterministic_only=True, max_project_edges=4)
            by_pid = {n["id"]: n for n in res["projectGraph"]["nodes"]}
            self.assertEqual(by_pid["ent:proj:annual-vision"]["layer"], "strategy")
            self.assertEqual(by_pid["ent:proj:kickoff-2027"]["layer"], "strategy")
            self.assertEqual(by_pid["ent:proj:core-platform-v2"]["layer"], "platform")
            self.assertEqual(by_pid["ent:proj:compliance-cra"]["layer"], "platform")
            self.assertEqual(by_pid["ent:proj:port-hamburg"]["layer"], "delivery")
            self.assertEqual(by_pid["ent:proj:site-neom-fms"]["layer"], "delivery")
            self.assertEqual(by_pid["ent:proj:site-agv-incheon"]["layer"], "delivery")
            self.assertEqual(by_pid["ent:proj:partner-mou"]["layer"], "ecosystem")
            self.assertEqual(by_pid["ent:proj:site-vision-film"]["layer"], "ecosystem")

            # Unordered pair deduplication + max_project_edges cap
            self.assertLessEqual(len(res["projectGraph"]["edges"]), 4)
            pair_edges = [
                e for e in res["projectGraph"]["edges"]
                if {e["src"], e["dst"]} == {"ent:proj:compliance-cra", "ent:proj:port-hamburg"}
            ]
            self.assertEqual(len(pair_edges), 1)
            self.assertEqual(pair_edges[0]["rel"], "constrains")

            # People circles: verified externals, CEO Assistant stays internal, zero shops in life
            by_person = {n["id"]: n for n in res["peopleGraph"]["nodes"]}
            self.assertEqual(by_person["ent:person:ext-client"]["circle"], "external")
            self.assertEqual(by_person["ent:person:ext-audit"]["circle"], "external")
            self.assertEqual(by_person["ent:person:assistant"]["circle"], "internal")
            all_names = [n["name"] for n in res["peopleGraph"]["nodes"]]
            self.assertFalse(any("蛋糕" in nm or "客服" in nm for nm in all_names))
            self.assertIn("宝", all_names)

            # Daily report interacts_with dropped, real external interactions kept
            self.assertFalse(
                any("日报" in e["evidenceQuote"] for e in res["peopleGraph"]["edges"])
            )
            self.assertTrue(
                any(
                    e["category"] == "external" and "ent:person:ext-client" in {e["src"], e["dst"]}
                    for e in res["peopleGraph"]["edges"]
                )
            )

    def test_accuracy_project_ranking_dirty_filter_whitespace_dedupe_role_gate_and_external_isolation(
        self,
    ) -> None:
        mod = load_module()
        with tempfile.TemporaryDirectory() as td:
            home = Path(td)
            (home / "config").mkdir(parents=True, exist_ok=True)
            (home / "briefs").mkdir(parents=True, exist_ok=True)
            (home / "config" / "project-tiers.yaml").write_text(
                """version: 1
tiers:
  ent:proj:master-vision: P0
  ent:proj:compliance-cra: P0
  ent:proj:eurogate: P0
  ent:proj:dpw-brisbane: P0
  ent:proj:ao-audit: P2
""",
                encoding="utf-8",
            )
            db_path = home / "ut-kb.sqlite"
            conn = sqlite3.connect(db_path)
            conn.executescript(
                """
                CREATE TABLE entities(id TEXT PRIMARY KEY, kind TEXT, domain TEXT, name TEXT, summary TEXT, aliases_json TEXT, updated_at TEXT);
                CREATE TABLE artifacts(id TEXT PRIMARY KEY, kind TEXT, category TEXT, domain TEXT, entity_id TEXT, mount_id TEXT, uri TEXT, title TEXT, summary TEXT, mtime INTEGER, sensitivity TEXT, lifecycle TEXT);
                CREATE TABLE chunks(id INTEGER PRIMARY KEY, artifact_id TEXT, domain TEXT, entity_id TEXT, ordinal INTEGER, heading TEXT, raw_text TEXT, est_tokens INTEGER);
                CREATE TABLE relations(src TEXT, dst TEXT, rel TEXT, weight REAL, confidence TEXT, evidence_artifact TEXT, evidence_version TEXT, evidence_quote TEXT, meta_json TEXT, first_seen TEXT, last_seen TEXT, PRIMARY KEY(src,dst,rel));
                CREATE TABLE human_overrides(target_key TEXT PRIMARY KEY, target_kind TEXT, verdict TEXT, override_lifecycle TEXT, pin_canonical INTEGER, note TEXT, updated_at TEXT);
                CREATE TABLE entity_merges(alias_id TEXT PRIMARY KEY, canonical_id TEXT, reason TEXT, confidence TEXT, evidence_artifact TEXT, updated_at TEXT);

                INSERT INTO entities VALUES
                  ('ent:org:acme','org','work:main','Acme Tech','Internal corp','[]','2026-12-20'),
                  ('ent:org:eurogate','org','work:main','EUROGATE','External port','[]','2026-12-20'),
                  ('ent:org:ey','org','work:main','EY (安永)','External audit','[]','2026-12-20'),
                  ('ent:org:tuv','org','work:main','TÜV','External certification','[]','2026-12-20'),
                  ('ent:org:hkaa','org','work:main','香港机管局（AA / HKAA）','External airport authority','[]','2026-12-20'),
                  ('ent:proj:master-vision','project','work:main','五年战略母本','Master strategy','[]','2026-12-20'),
                  ('ent:proj:compliance-cra','project','work:main','安全与合规（Compliance · CRA）','Compliance base','[]','2026-12-20'),
                  ('ent:proj:eurogate','project','work:main','EUROGATE 汉堡交付与安全','Port delivery','[]','2026-12-20'),
                  ('ent:proj:dpw-brisbane','project','work:main','DPW 澳大利亚布里斯班 Q-Chassis 35 套 1 期','Port delivery','[]','2026-12-20'),
                  ('ent:proj:dpw-dup','project','work:main','DPW 澳大利亚布里斯班Q-Chassis35套1期','Duplicate whitespace project','[]','2026-12-20'),
                  ('ent:proj:ao-audit','project','work:main','AO-Audit 操作评价与班次复盘系统','Minor audit tool','[]','2026-12-20'),
                  ('ent:proj:dirty-404','project','work:main','404','Dirty HTTP code entity','[]','2026-12-20'),
                  ('ent:proj:dirty-18','project','work:main','18','Dirty bare number','[]','2026-12-20'),
                  ('ent:person:owner','person','work:main','Owner One','VP Software','["Owner One"]','2026-12-20'),
                  ('ent:person:ceo','person','work:main','Big Boss','创始人 / CEO','["Big Boss"]','2026-12-20'),
                  ('ent:person:action-user','person','work:main','Action Engineer','被指派拟定先进模型确定预算并与项目预算池机制对齐，负责后续补充方案。','[]','2026-12-20'),
                  ('ent:person:event-user','person','work:main','Event Colleague','参与2026-10-13数据中台项目过会的关键内部干系人','[]','2026-12-20'),
                  ('ent:person:internal-client-handler','person','work:main','Internal Delivery','确认 Auto Charging 属合同交付项，并补充客户的 Operational Log 导出需求。','["Joseph"]','2026-12-20'),
                  ('ent:person:ext-joseph','person','work:main','Joseph Client','Group Head of Automation at EUROGATE Group attending Day 1 morning; focused on safety.','["Joseph"]','2026-12-20'),
                  ('ent:person:ext-alex-rich','person','work:main','Alexander Client','EUROGATE 核心项目对接人（Alex），为系统设计交付物主收件与评审人之一。','["Alex","Client, Alexander"]','2026-12-20'),
                  ('ent:person:ext-alex-dup','person','work:main','Alexander','协作者（本体骨架抽取）','["Alex","Client, Alexander"]','2026-12-20'),
                  ('ent:person:ext-tuv','person','work:main','Tuv Liaison','公司目前的 TÜV 联系人及 CE 对接人，组织了专家交流并整理评估建议。','[]','2026-12-20'),
                  ('ent:person:ext-ey-1','person','work:main','Forrest Consultant','协作者（本体骨架抽取）','["Forrest Consultant","许顾问"]','2026-12-20'),
                  ('ent:person:ext-ey-2','person','work:main','许顾问 Forrest','协作者（本体骨架抽取）','["许顾问 Forrest"]','2026-12-20'),
                  ('ent:person:ext-airport','person','work:main','Airport Lead','持份者总经理','[]','2026-12-20');

                INSERT INTO artifacts VALUES
                  ('art:work:1','feishu_doc','external_source','work:main','ent:proj:master-vision','source:feishu_doc','doc://1','Master Strategy','Strategy doc',1797900000,'standard','canonical'),
                  ('art:work:2','feishu_mail','external_source','work:main','ent:proj:eurogate','source:feishu_mail','mail://2','EUROGATE Design','Design review',1797900000,'standard','canonical'),
                  ('plugin:wechat-local:wechat_dm:promo1:2026-12-21','wechat_dm','external_source','personal:wechat',NULL,'source:wechat_dm','dm://promo1','[小海马-阿真] 微信私聊实录 (2026-12-21, 3条)','快！积分商城上新啦！立即兑换',1797900000,'private_self','canonical');

                INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                  ('art:work:1','work:main','ent:proj:master-vision',0,'Doc','Master strategy review.',10),
                  ('art:work:2','work:main','ent:proj:eurogate',0,'Mail','EUROGATE security design.',10),
                  ('plugin:wechat-local:wechat_dm:promo1:2026-12-21','personal:wechat',NULL,0,'DM','快！积分商城上新啦！好运市集来咯~ 立即兑换',10);

                INSERT INTO relations VALUES
                  ('ent:person:owner','ent:org:acme','belongs_to',1.0,'observed','art:work:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:owner','ent:proj:dirty-404','participates_in',0.9,'observed','art:work:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:owner','ent:proj:dirty-18','participates_in',0.9,'observed','art:work:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:owner','ent:proj:dpw-brisbane','participates_in',0.9,'observed','art:work:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:owner','ent:proj:dpw-dup','participates_in',0.8,'observed','art:work:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ceo','ent:org:acme','belongs_to',1.0,'observed','art:work:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ceo','ent:proj:ao-audit','participates_in',0.9,'observed','art:work:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ceo','ent:proj:master-vision','participates_in',0.8,'observed','art:work:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:action-user','ent:org:acme','belongs_to',1.0,'observed','art:work:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:action-user','ent:proj:compliance-cra','role_in',0.9,'observed','art:work:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:action-user','ent:person:owner','interacts_with',1.8,'observed','art:work:1','','Budget sync','{}','2026-12-20','2026-12-20'),
                  ('ent:person:event-user','ent:org:acme','belongs_to',1.0,'observed','art:work:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:event-user','ent:proj:compliance-cra','participates_in',0.9,'observed','art:work:1','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:event-user','ent:person:owner','interacts_with',1.8,'observed','art:work:1','','Platform review','{}','2026-12-20','2026-12-20'),
                  ('ent:person:internal-client-handler','ent:org:acme','participates_in',0.9,'observed','art:work:2','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:internal-client-handler','ent:proj:eurogate','role_in',0.9,'observed','art:work:2','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:internal-client-handler','ent:person:owner','interacts_with',2.0,'observed','art:work:2','','Contract delivery','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ext-joseph','ent:org:eurogate','role_in',0.9,'observed','art:work:2','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ext-joseph','ent:proj:eurogate','participates_in',0.9,'observed','art:work:2','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ext-alex-rich','ent:org:eurogate','belongs_to',1.0,'observed','art:work:2','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ext-alex-rich','ent:proj:eurogate','participates_in',0.9,'observed','art:work:2','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ext-alex-dup','ent:person:owner','interacts_with',2.0,'observed','art:work:2','','EUROGATE review','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ext-tuv','ent:org:tuv','interacts_with',0.9,'inferred','art:work:2','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ext-tuv','ent:proj:compliance-cra','role_in',0.9,'observed','art:work:2','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ext-ey-1','ent:org:ey','role_in',0.9,'observed','art:work:2','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ext-ey-2','ent:proj:compliance-cra','participates_in',0.9,'observed','art:work:2','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ext-ey-2','ent:org:acme','participates_in',0.8,'observed','art:work:2','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ext-airport','ent:org:hkaa','belongs_to',1.0,'observed','art:work:2','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:ext-airport','ent:person:owner','interacts_with',1.8,'observed','art:work:2','','Airport review','{}','2026-12-20','2026-12-20');
                """
            )
            conn.commit()
            conn.close()

            res = mod.synthesize(home, db_path, deterministic_only=True, max_people=30)
            by_pid = {n["id"]: n for n in res["peopleGraph"]["nodes"]}

            # 1. P0 strategy project ranks FIRST for executive (never bumped by alphabetical AO-Audit)
            self.assertEqual(by_pid["ent:person:ceo"]["projects"][0], "五年战略母本")
            # Dirty project names ('404', '18') filtered; whitespace duplicates collapsed to 1
            owner_projs = by_pid["ent:person:owner"]["projects"]
            self.assertNotIn("404", owner_projs)
            self.assertNotIn("18", owner_projs)
            self.assertEqual(
                sum(1 for p in owner_projs if "DPW" in p),
                1,
            )

            # 2. Action-sentence roles rejected; lead-clause titles extracted cleanly
            self.assertNotIn("被指派", by_pid["ent:person:action-user"]["role"])
            self.assertNotIn("参与2026", by_pid["ent:person:event-user"]["role"])
            self.assertEqual(by_pid["ent:person:ext-alex-rich"]["role"], "EUROGATE 核心项目对接人（Alex）")
            self.assertEqual(by_pid["ent:person:ext-tuv"]["role"], "TÜV 联系人及 CE 对接人")
            self.assertEqual(by_pid["ent:person:ext-joseph"]["role"], "EUROGATE 外部对接人")

            # 3. Single-word alias "Joseph" does NOT merge internal employee into external EUROGATE head
            self.assertIn("ent:person:internal-client-handler", by_pid)
            self.assertEqual(by_pid["ent:person:internal-client-handler"]["circle"], "internal")
            self.assertEqual(by_pid["ent:person:ext-joseph"]["circle"], "external")
            self.assertEqual(by_pid["ent:person:ext-joseph"]["org"], "EUROGATE")

            # 4. Verified external contacts (EUROGATE, TÜV, EY, Airport Authority) land 100% in external
            self.assertEqual(by_pid["ent:person:ext-alex-rich"]["circle"], "external")
            self.assertEqual(by_pid["ent:person:ext-tuv"]["circle"], "external")
            self.assertEqual(by_pid["ent:person:ext-airport"]["circle"], "external")
            # Duplicate EY consultant merged into one canonical external entry with compliance project preserved
            ey_nodes = [
                n for n in res["peopleGraph"]["nodes"]
                if n["id"] in {"ent:person:ext-ey-1", "ent:person:ext-ey-2"}
            ]
            self.assertEqual(len(ey_nodes), 1)
            self.assertEqual(ey_nodes[0]["circle"], "external")
            self.assertIn("安全与合规（Compliance · CRA）", ey_nodes[0]["projects"])

            # 5. Points-mall promo DM ('小海马-阿真') excluded from life circle
            self.assertFalse(any("小海马" in n["name"] for n in res["peopleGraph"]["nodes"]))

    def test_wave7d_cc_exclusion_hr_project_boundary_and_grounded_curated_backfill(self) -> None:
        mod = load_module()
        with tempfile.TemporaryDirectory() as td:
            home = Path(td)
            (home / "config").mkdir(parents=True, exist_ok=True)
            (home / "briefs").mkdir(parents=True, exist_ok=True)
            (home / "config" / "project-tiers.yaml").write_text(
                """version: 1
tiers:
  ent:proj:kickoff-2027: P0
  ent:proj:reewell-v2: P0
  ent:proj:compliance-cra: P0
  ent:proj:evergreen: P1
  ent:proj:beijing-airport: P1
""",
                encoding="utf-8",
            )
            (home / "config" / "macro-relations.yaml").write_text(
                """version: 1
people_profiles:
  - id: ent:person:owner
    name: "Owner Lead"
    summary: "软件研发负责人"
    role: "软件研发负责人"
    org: "Acme Tech"
    circle: executive
  - id: ent:person:hr-head
    name: "Martin HR"
    summary: "人力资源中心负责人（HR 线；负责公司组织架构、HC 编制与人才规划，不承担 CRA 或研发预算）"
    role: "人力资源中心负责人 (HR)"
    org: "Acme Tech · 人力资源中心"
    circle: internal
  - id: ent:person:hrbp
    name: "Vic HRBP"
    summary: "产研对口 HRBP"
    role: "产研对口 HRBP"
    org: "Acme Tech · 人力资源中心"
    circle: internal
  - id: ent:person:ai-chief
    name: "Chief AI Engineer"
    summary: "Acme Tech 首席工程师（AI创研核心负责人）"
    role: "首席工程师"
    org: "Acme Tech · AI创研"
    circle: internal
  - id: ent:person:pm-cosmo
    name: "Cosmo PM"
    summary: "软件产品（12-15 负责反提 ReeWell 功能清单）"
    role: "软件产品"
    org: "Acme Tech · Cosmo"
    circle: internal
  - id: ent:person:it-lead
    name: "IT Expansion Lead"
    summary: "新场景拓展兼 IT 负责人；牵头北京机场拓展与机房治理，无虚构项目"
    role: "新场景拓展 / IT 负责人"
    org: "Acme Tech · IT"
    circle: internal
  - id: ent:person:phantom-mention
    name: "No Real Entity Person"
    summary: "负责某个不存在的虚构代号项目 Phantom-XYZ-999"
    role: "专项负责人"
    org: "Acme Tech"
    circle: internal
relations:
  - src: ent:person:owner
    rel: collaborates_with
    dst: ent:person:hr-head
    weight: 0.9
    visibility: standard
    note: "组织规划与 HC 对齐"
  - src: ent:person:owner
    rel: collaborates_with
    dst: ent:person:pm-cosmo
    weight: 0.85
    visibility: standard
    note: "ReeWell 2.0 功能清单核对"
""",
                encoding="utf-8",
            )
            db_path = home / "ut-kb.sqlite"
            conn = sqlite3.connect(db_path)
            conn.executescript(
                """
                CREATE TABLE entities(id TEXT PRIMARY KEY, kind TEXT, domain TEXT, name TEXT, summary TEXT, aliases_json TEXT, updated_at TEXT);
                CREATE TABLE artifacts(id TEXT PRIMARY KEY, kind TEXT, category TEXT, domain TEXT, entity_id TEXT, mount_id TEXT, uri TEXT, title TEXT, summary TEXT, mtime INTEGER, sensitivity TEXT, lifecycle TEXT);
                CREATE TABLE chunks(id INTEGER PRIMARY KEY, artifact_id TEXT, domain TEXT, entity_id TEXT, ordinal INTEGER, heading TEXT, raw_text TEXT, est_tokens INTEGER);
                CREATE TABLE relations(src TEXT, dst TEXT, rel TEXT, weight REAL, confidence TEXT, evidence_artifact TEXT, evidence_version TEXT, evidence_quote TEXT, meta_json TEXT, first_seen TEXT, last_seen TEXT, PRIMARY KEY(src,dst,rel));
                CREATE TABLE human_overrides(target_key TEXT PRIMARY KEY, target_kind TEXT, verdict TEXT, override_lifecycle TEXT, pin_canonical INTEGER, note TEXT, updated_at TEXT);
                CREATE TABLE entity_merges(alias_id TEXT PRIMARY KEY, canonical_id TEXT, reason TEXT, confidence TEXT, evidence_artifact TEXT, updated_at TEXT);

                INSERT INTO entities VALUES
                  ('ent:org:acme','org','work:main','Acme Tech','Internal corp','[]','2026-12-20'),
                  ('ent:proj:kickoff-2027','project','work:main','2027 产研项目规划','Annual planning','["kickoff-2027"]','2026-12-20'),
                  ('ent:proj:reewell-v2','project','work:main','ReeWell 2.0 & 调度平台 (PRJ-03)','Core dispatch platform','["ReeWell 2.0","PRJ-03"]','2026-12-20'),
                  ('ent:proj:compliance-cra','project','work:main','安全与合规（Compliance · CRA）','EU CRA compliance','["CRA","Compliance"]','2026-12-20'),
                  ('ent:proj:evergreen','project','work:main','高雄长荣七柜项目','Port delivery site','["高雄长荣"]','2026-12-20'),
                  ('ent:proj:beijing-airport','project','work:main','北京机场 · 空港 ReeWell','Beijing airport project','["北京机场"]','2026-12-20'),
                  ('ent:proj:pactl','project','work:main','pactl','P2 cargo project','[]','2026-12-20'),
                  ('ent:workstream:datai-recruiting','workstream','work:main','数智研发中心招聘','Recruiting stream','[]','2026-12-20'),
                  ('ent:workstream:acme-ipo-pr','workstream','work:main','Acme Tech IPO 舆情巡检','Unrelated PR stream','[]','2026-12-20'),
                  ('ent:person:owner','person','work:main','Owner Lead','软件研发负责人','[]','2026-12-20'),
                  ('ent:person:hr-head','person','work:main','Martin HR','人力资源中心负责人','[]','2026-12-20'),
                  ('ent:person:hrbp','person','work:main','Vic HRBP','产研对口 HRBP','[]','2026-12-20'),
                  ('ent:person:ai-chief','person','work:main','Chief AI Engineer','Acme Tech 首席工程师','[]','2026-12-20'),
                  ('ent:person:pm-cosmo','person','work:main','Cosmo PM','软件产品','[]','2026-12-20'),
                  ('ent:person:it-lead','person','work:main','IT Expansion Lead','新场景拓展 / IT 负责人','[]','2026-12-20'),
                  ('ent:person:phantom-mention','person','work:main','No Real Entity Person','专项负责人','[]','2026-12-20');

                INSERT INTO artifacts VALUES
                  ('art:mail:cc','feishu_mail','external_source','work:main','ent:proj:evergreen','source:feishu_mail','mail://cc','高雄长荣七柜事故说明','CC mail',1797900000,'standard','canonical'),
                  ('art:mail:daily','feishu_mail','external_source','work:main','ent:proj:reewell-v2','source:feishu_mail','mail://daily','Re: 项目日报（2026/12/22）','Daily report',1797900000,'standard','canonical'),
                  ('art:doc:plan','feishu_doc','external_source','work:main','ent:proj:kickoff-2027','source:feishu_doc','doc://plan','2027 产研项目规划','Plan',1797900000,'standard','canonical');

                INSERT INTO relations VALUES
                  ('ent:person:owner','ent:org:acme','belongs_to',1.0,'observed','art:doc:plan','','','{}','2026-12-20','2026-12-20'),
                  ('ent:person:owner','ent:proj:kickoff-2027','owns_project',1.0,'curated','art:doc:plan','','Owner leads 2027 planning','{}','2026-12-20','2026-12-20'),
                  -- HR head erroneously attached to CRA (role_in) and ReeWell (cc daily report) -> MUST be stripped!
                  ('ent:person:hr-head','ent:proj:compliance-cra','role_in',0.9,'inferred','art:doc:plan','','督促各团队反馈','{}','2026-12-20','2026-12-20'),
                  ('ent:person:hr-head','ent:proj:reewell-v2','participates_in',0.4,'observed','art:mail:daily','','cc · Re: 项目日报（2026/12/22）','{"role":"cc"}','2026-12-20','2026-12-20'),
                  -- HRBP owns recruiting workstream -> allowed for HR
                  ('ent:person:hrbp','ent:workstream:datai-recruiting','owns_workstream',0.9,'inferred','art:doc:plan','','招聘对接','{}','2026-12-20','2026-12-20'),
                  -- AI chief only CC'd on Evergreen delivery site -> MUST be stripped!
                  ('ent:person:ai-chief','ent:proj:evergreen','participates_in',0.4,'observed','art:mail:cc','','cc · 高雄长荣七柜事故说明','{"role":"cc"}','2026-12-20','2026-12-20'),
                  -- Cosmo PM has P2 pactl only in DB, summary+curated note mention ReeWell -> MUST recover ReeWell 2.0!
                  ('ent:person:pm-cosmo','ent:proj:pactl','participates_in',0.9,'inferred','art:doc:plan','','重新招标调整','{}','2026-12-20','2026-12-20');
                """
            )
            conn.commit()
            conn.close()

            res = mod.synthesize(home, db_path, deterministic_only=True, max_people=20)
            by_pid = {n["id"]: n for n in res["peopleGraph"]["nodes"]}

            # 1. HR head: zero CRA/ReeWell; cleanly backfilled with HR-allowed 2027 planning & recruiting
            hr_projs = by_pid["ent:person:hr-head"]["projects"]
            self.assertFalse(any("CRA" in p or "ReeWell" in p for p in hr_projs))
            self.assertIn("2027 产研项目规划", hr_projs)
            self.assertIn("数智研发中心招聘", hr_projs)

            # 2. AI chief: CC-only delivery site removed, no false match to unrelated company IPO workstream
            self.assertEqual(by_pid["ent:person:ai-chief"]["projects"], [])

            # 3. Cosmo PM: ReeWell 2.0 recovered and ranked ahead of P2 pactl
            pm_projs = by_pid["ent:person:pm-cosmo"]["projects"]
            self.assertEqual(pm_projs[0], "ReeWell 2.0 & 调度平台 (PRJ-03)")
            self.assertIn("pactl", pm_projs)

            # 4. IT lead: 北京机场 grounded from real DB entity
            self.assertEqual(by_pid["ent:person:it-lead"]["projects"], ["北京机场 · 空港 ReeWell"])

            # 5. Non-existent project name in summary is NEVER fabricated
            self.assertEqual(by_pid["ent:person:phantom-mention"]["projects"], [])


if __name__ == "__main__":
    unittest.main()
