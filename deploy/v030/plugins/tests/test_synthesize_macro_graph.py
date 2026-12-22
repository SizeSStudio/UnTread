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


if __name__ == "__main__":
    unittest.main()
