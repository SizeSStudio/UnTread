use rusqlite::Connection;
use tempfile::TempDir;
use ut_kb::{
    AccessScope, GraphQuery, Importer, RelationConfidence, RelationInput, Store,
    detect_generic_aliases, entity_card, graph_view, materialize_skeleton, people_directory,
    upsert_relation,
};

#[test]
fn importer_merges_both_graph_edges_and_doc_relations() {
    let dir = TempDir::new().unwrap();
    let legacy_path = dir.path().join("legacy.sqlite");
    let src = Connection::open(&legacy_path).unwrap();
    src.execute_batch(
        "CREATE TABLE entities(id TEXT PRIMARY KEY, kind TEXT, domain TEXT, name TEXT, summary TEXT, aliases_json TEXT, updated_at TEXT);
         CREATE TABLE artifacts(id TEXT PRIMARY KEY, kind TEXT, category TEXT, domain TEXT, entity_id TEXT, mount_id TEXT, uri TEXT, title TEXT, summary TEXT, mtime INTEGER, sensitivity TEXT, doc_class TEXT, doc_class_confidence REAL, entity_confidence REAL, classification_source TEXT, doc_family_id TEXT, version_rank TEXT, version_label TEXT, lifecycle_status TEXT, superseded_by TEXT, blob_key TEXT, blob_sha256 TEXT, vault_status TEXT);
         CREATE TABLE chunks(cid INTEGER PRIMARY KEY, artifact_id TEXT, domain TEXT, entity_id TEXT, ord INTEGER, heading TEXT, raw_text TEXT, est_tokens INTEGER);
         CREATE TABLE events(id INTEGER PRIMARY KEY, event_key TEXT UNIQUE, kind TEXT, domain TEXT, entity_id TEXT, ts TEXT, agent TEXT, summary TEXT, artifact_id TEXT, sensitivity TEXT);
         CREATE TABLE claims(id INTEGER PRIMARY KEY, claim_key TEXT UNIQUE, domain TEXT, entity_id TEXT, topic TEXT, text TEXT, status TEXT, superseded_by TEXT, source_artifact TEXT, doc_date TEXT, confidence REAL, sensitivity TEXT);
         CREATE TABLE views(id INTEGER PRIMARY KEY, view_key TEXT UNIQUE, domain TEXT, entity_id TEXT, observer TEXT, topic TEXT, text TEXT, source_artifact TEXT, sensitivity TEXT);
         CREATE TABLE graph_edges(src TEXT, dst TEXT, rel TEXT, weight REAL, PRIMARY KEY(src,dst,rel));
         CREATE TABLE doc_relations(src_id TEXT, dst_id TEXT, rel_type TEXT, weight REAL, meta_json TEXT, updated_at TEXT, PRIMARY KEY(src_id,dst_id,rel_type));
         CREATE TABLE human_overrides(target_key TEXT PRIMARY KEY, target_kind TEXT, verdict TEXT, override_lifecycle TEXT, pin_canonical INTEGER, note TEXT, updated_at TEXT);
         INSERT INTO entities VALUES('ent:acme','org','work:acme','Acme Harbor','Client','[\"Acme\"]','2026-12-01');
         INSERT INTO entities VALUES('ent:proj:acme-sim','project','work:acme','acme-sim','Sim','[]','2026-12-01');
         INSERT INTO artifacts VALUES('art:1','markdown','repo_doc','work:acme','ent:proj:acme-sim','m','file:///1.md','Doc 1','s',100,'public_work','tech_spec',1.0,1.0,'l2_rule','','{}','','canonical',NULL,'','','none');
         INSERT INTO artifacts VALUES('art:2','markdown','repo_doc','work:acme','ent:proj:acme-sim','m','file:///2.md','Doc 2','s',100,'public_work','tech_spec',1.0,1.0,'l2_rule','','{}','','canonical',NULL,'','','none');
         INSERT INTO graph_edges VALUES('ent:acme','ent:proj:acme-sim','owns_project',1.0);
         INSERT INTO doc_relations VALUES('art:1','art:2','links_to',1.0,'{}','2026-12-01');",
    )
    .unwrap();

    let dest = Store::create(dir.path().join("ut-kb.sqlite")).unwrap();
    let report = Importer::default()
        .import_legacy(&legacy_path, &dest)
        .unwrap();
    assert_eq!(report.relations, 2);

    let pool = dest.read_pool().unwrap();
    let card = entity_card(&pool, AccessScope::WorkOnly, "ent:acme", 20, true)
        .unwrap()
        .expect("acme entity card");
    assert!(
        card.outgoing
            .iter()
            .any(|e| e.rel == "owns_project" && e.peer_id == "ent:proj:acme-sim")
    );
}

#[test]
fn skeleton_materializer_extracts_org_project_peer_edges_and_respects_privacy_and_overrides() {
    let dir = TempDir::new().unwrap();
    let store = Store::create(dir.path().join("ut-kb.sqlite")).unwrap();

    let alice_mail = format!(
        "# Mail\n- 发件人: Alice Chen <{}>\n- 收件人: Bob Lin、Carol Wu\n- 抄送: Owner\n",
        ["alice", "acme-ops.io"].join("@")
    );
    let secret_dm = format!(
        "# DM\n- 发件人: Secret Person <{}>\n- 收件人: Owner\n",
        ["secret", "hidden.io"].join("@")
    );
    store
        .transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                   ('ent:acme','org','work:acme','Acme Harbor','Client','[\"Acme\",\"FMS\"]','2026-12-01'),
                   ('ent:proj:acme-security','project','work:acme','acme-security','Security','[]','2026-12-01'),
                   ('ent:person:owner','person','work:acme','Owner','Self','[\"Owner\"]','2026-12-01'),
                   ('ent:private','topic','study:personal','Private Study','Hidden','[]','2026-12-01');
                 INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,lifecycle,content_sha256) VALUES
                   ('art:mail:1','feishu_mail','online','work:acme','ent:acme','online','mail://1','[飞书邮件] Acme Weekly','Weekly',1765000000,'public_work','canonical','sha1'),
                   ('art:chat:1','feishu_chat','online','work:acme','ent:proj:acme-security','online','chat://1','[飞书群聊] Acme Security','Chat',1765000100,'public_work','canonical','sha2'),
                   ('art:dm:1','feishu_dm','online','work:acme','ent:acme','online','dm://1','[飞书私聊] Secret DM','DM',1765000200,'private_self','canonical','sha3');
                 INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                   ('art:chat:1','work:acme','ent:proj:acme-security',0,'Chat','# Chat\n- 统计: 近 14 天 5 条消息 · 活跃发言人: Bob Lin、David Park\n',20);",
            )?;
            tx.execute(
                "INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES('art:mail:1','work:acme','ent:acme',0,'Mail',?,20)",
                [&alice_mail],
            )?;
            tx.execute(
                "INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES('art:dm:1','work:acme','ent:acme',0,'DM',?,20)",
                [&secret_dm],
            )?;
            Ok(())
        })
        .unwrap();

    let report = materialize_skeleton(&store).unwrap();
    assert_eq!(report.scanned_artifacts, 2); // DM excluded
    assert!(report.belongs_to_edges >= 1);
    assert!(report.participates_in_edges >= 4);
    assert!(report.interacts_with_edges >= 2);
    assert_eq!(report.workstream_edges, 1);
    assert_eq!(report.alias_warnings.len(), 1);
    assert_eq!(report.alias_warnings[0].generic_alias, "FMS");

    let pool = store.read_pool().unwrap();
    // Private DM sender must never be created as an entity.
    assert!(
        entity_card(&pool, AccessScope::Owner, "Secret Person", 10, true)
            .unwrap()
            .is_none()
    );

    // Alice belongs_to ent:acme (matched via acme-ops.io stem) and interacts_with Bob Lin.
    let alice = entity_card(&pool, AccessScope::WorkOnly, "Alice Chen", 20, true)
        .unwrap()
        .expect("alice card");
    assert!(
        alice.outgoing.iter().any(|e| e.rel == "belongs_to"
            && e.peer_id == "ent:acme"
            && e.confidence == "observed")
    );
    assert!(
        alice
            .outgoing
            .iter()
            .any(|e| e.rel == "participates_in" && e.peer_id == "ent:acme")
    );

    // Path from Alice Chen to David Park goes through Bob Lin (2 hops), NOT through ent:person:owner.
    let g = graph_view(
        &pool,
        AccessScope::WorkOnly,
        &GraphQuery {
            start: "Alice Chen",
            target: Some("David Park"),
            depth: 2,
            rel_filter: None,
            include_inferred: true,
            limit: 40,
        },
    )
    .unwrap();
    assert!(!g.paths.is_empty());
    assert!(
        g.paths
            .iter()
            .all(|p| !p.nodes.iter().any(|n| n == "ent:person:owner"))
    );
    assert_eq!(g.paths[0].hops, 2);
    assert_eq!(g.paths[0].confidence, "observed");

    // Inferred workstream edge can be confirmed or hidden via human_overrides.
    let acme_inferred = entity_card(&pool, AccessScope::WorkOnly, "ent:acme", 20, true)
        .unwrap()
        .unwrap();
    assert!(
        acme_inferred
            .outgoing
            .iter()
            .any(|e| e.rel == "owns_workstream" && e.confidence == "inferred")
    );
    let acme_no_inferred = entity_card(&pool, AccessScope::WorkOnly, "ent:acme", 20, false)
        .unwrap()
        .unwrap();
    assert!(
        !acme_no_inferred
            .outgoing
            .iter()
            .any(|e| e.rel == "owns_workstream")
    );

    // Human confirm promotes inferred -> confirmed even when include_inferred=false.
    store
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO human_overrides(target_key,target_kind,verdict,updated_at) VALUES(?1,'relation','confirm','2026-12-16')",
                ["rel:ent:acme|owns_workstream|ent:proj:acme-security"],
            )?;
            Ok(())
        })
        .unwrap();
    let acme_confirmed = entity_card(&pool, AccessScope::WorkOnly, "ent:acme", 20, false)
        .unwrap()
        .unwrap();
    assert!(
        acme_confirmed
            .outgoing
            .iter()
            .any(|e| e.rel == "owns_workstream" && e.confidence == "confirmed")
    );

    // Human noise hides an edge completely.
    upsert_relation(
        &store,
        &RelationInput {
            src: "ent:acme".into(),
            dst: "ent:proj:acme-security".into(),
            rel: "blocks".into(),
            weight: 1.0,
            confidence: RelationConfidence::Inferred,
            evidence_artifact: Some("art:mail:1".into()),
            evidence_quote: "test".into(),
            meta_json: "{}".into(),
            observed_at: "2026-12-16".into(),
        },
    )
    .unwrap();
    store
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO human_overrides(target_key,target_kind,verdict,updated_at) VALUES(?1,'relation','noise','2026-12-16')",
                ["rel:ent:acme|blocks|ent:proj:acme-security"],
            )?;
            Ok(())
        })
        .unwrap();
    let acme_after_noise = entity_card(&pool, AccessScope::WorkOnly, "ent:acme", 20, true)
        .unwrap()
        .unwrap();
    assert!(!acme_after_noise.outgoing.iter().any(|e| e.rel == "blocks"));

    // People directory enriches people with orgs, projects, and peers.
    let people = people_directory(&pool, AccessScope::WorkOnly, Some("Alice"), 10).unwrap();
    assert_eq!(people.len(), 1);
    assert!(people[0].orgs.contains(&"Acme Harbor".to_owned()));
    assert!(!people[0].top_peers.is_empty());

    // Generic alias detector surfaces FMS warning.
    let warnings = detect_generic_aliases(&pool).unwrap();
    assert_eq!(warnings.len(), 1);
}

#[test]
fn v2_database_upgrades_cleanly_to_v3_and_readonly_queries_work_before_upgrade() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("v2.sqlite");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(
        "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
         INSERT INTO meta VALUES('schema_version','2');
         CREATE TABLE entities(id TEXT PRIMARY KEY, kind TEXT NOT NULL, domain TEXT NOT NULL, name TEXT NOT NULL, summary TEXT NOT NULL DEFAULT '', aliases_json TEXT NOT NULL DEFAULT '[]', updated_at TEXT NOT NULL DEFAULT '');
         CREATE TABLE artifacts(id TEXT PRIMARY KEY, kind TEXT NOT NULL, category TEXT NOT NULL DEFAULT 'repo_doc', domain TEXT NOT NULL, entity_id TEXT, mount_id TEXT NOT NULL DEFAULT '', uri TEXT NOT NULL, title TEXT NOT NULL, summary TEXT NOT NULL DEFAULT '', mtime INTEGER NOT NULL DEFAULT 0, source_size INTEGER NOT NULL DEFAULT 0, content_sha256 TEXT NOT NULL DEFAULT '', sensitivity TEXT NOT NULL DEFAULT 'standard', doc_class TEXT NOT NULL DEFAULT 'research_ref', doc_class_confidence REAL NOT NULL DEFAULT 1.0, entity_confidence REAL NOT NULL DEFAULT 1.0, classification_source TEXT NOT NULL DEFAULT 'l2_rule', doc_family_id TEXT NOT NULL DEFAULT '', version_rank TEXT NOT NULL DEFAULT '{}', version_label TEXT NOT NULL DEFAULT '', lifecycle TEXT NOT NULL DEFAULT 'canonical', lifecycle_source TEXT NOT NULL DEFAULT 'auto', superseded_by TEXT, blob_key TEXT NOT NULL DEFAULT '', blob_sha256 TEXT NOT NULL DEFAULT '', vault_status TEXT NOT NULL DEFAULT 'none');
         CREATE TABLE chunks(id INTEGER PRIMARY KEY, artifact_id TEXT NOT NULL, domain TEXT NOT NULL, entity_id TEXT, ordinal INTEGER NOT NULL DEFAULT 0, heading TEXT NOT NULL DEFAULT '', raw_text TEXT NOT NULL, est_tokens INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE events(id INTEGER PRIMARY KEY, event_key TEXT UNIQUE, kind TEXT NOT NULL, domain TEXT NOT NULL, entity_id TEXT, ts TEXT NOT NULL, agent TEXT NOT NULL DEFAULT '', summary TEXT NOT NULL, artifact_id TEXT, sensitivity TEXT NOT NULL DEFAULT 'standard', source_version TEXT);
         CREATE TABLE claims(id INTEGER PRIMARY KEY, claim_key TEXT UNIQUE, domain TEXT NOT NULL, entity_id TEXT, topic TEXT NOT NULL, text TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active', superseded_by TEXT, source_artifact TEXT, doc_date TEXT NOT NULL DEFAULT '', confidence REAL NOT NULL DEFAULT 0.8, sensitivity TEXT NOT NULL DEFAULT 'standard', source_version TEXT);
         CREATE TABLE relations(src TEXT NOT NULL, dst TEXT NOT NULL, rel TEXT NOT NULL, weight REAL NOT NULL DEFAULT 1.0, PRIMARY KEY(src,dst,rel));
         CREATE TABLE human_overrides(target_key TEXT PRIMARY KEY, target_kind TEXT NOT NULL, verdict TEXT NOT NULL, override_lifecycle TEXT, pin_canonical INTEGER NOT NULL DEFAULT 0, note TEXT NOT NULL DEFAULT '', updated_at TEXT NOT NULL DEFAULT '');
         INSERT INTO entities VALUES('ent:harbor','org','work:harbor','Harbor','Org','[]','2026-12-01');
         INSERT INTO entities VALUES('ent:person:lee','person','work:harbor','Lee','PM','[]','2026-12-01');
         INSERT INTO relations VALUES('ent:person:lee','ent:harbor','belongs_to',1.0);",
    )
    .unwrap();
    drop(raw);

    // Read-only query before upgrade must succeed cleanly.
    let pre_pool = ut_kb::ReadPool::open(&path).unwrap();
    let pre_card = entity_card(&pre_pool, AccessScope::WorkOnly, "Lee", 10, true)
        .unwrap()
        .expect("v2 readonly card");
    assert_eq!(pre_card.outgoing.len(), 1);

    // Opening Store upgrades v2 -> v4 in-place and enables materialize_skeleton.
    let store = Store::open(&path).unwrap();
    let report = materialize_skeleton(&store).unwrap();
    assert_eq!(report.relation_counts.get("belongs_to"), Some(&1));
}

#[test]
fn backfill_clean_aliases_merge_and_l3_grounding_work_end_to_end() {
    let dir = TempDir::new().unwrap();
    let legacy_path = dir.path().join("legacy.sqlite");
    let legacy = Connection::open(&legacy_path).unwrap();
    legacy
        .execute_batch(
            "CREATE TABLE graph_edges(src TEXT, dst TEXT, rel TEXT, weight REAL, PRIMARY KEY(src,dst,rel));
             INSERT INTO graph_edges VALUES('ent:acme','ent:proj:acme-sim','owns_project',1.0);
             INSERT INTO graph_edges VALUES('ent:private','ent:proj:acme-sim','owns_project',1.0);",
        )
        .unwrap();
    drop(legacy);

    let kb_path = dir.path().join("ut-kb.sqlite");
    let store = Store::create(&kb_path).unwrap();
    store
        .transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                   ('ent:acme','org','work:acme','Acme Harbor','Client','[\"Acme\",\"FMS\"]','2026-12-01'),
                   ('ent:proj:acme-sim','project','work:acme','Acme Sim','Sim','[]','2026-12-01'),
                   ('ent:person:alex-cn','person','work:acme','亚历克斯','PM','[]','2026-12-01'),
                   ('ent:person:alex-en','person','work:acme','Alex Lin','PM','[]','2026-12-01'),
                   ('ent:private','topic','study:personal','Private','Hidden','[]','2026-12-01');
                 INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,lifecycle,content_sha256) VALUES
                   ('art:doc:1','feishu_doc','online','work:acme','ent:proj:acme-sim','m','feishu://doc/1','Acme Sim Contract Review','Contract review',1765000000,'public_work','canonical','sha1'),
                   ('art:dm:1','feishu_dm','online','work:acme','ent:proj:acme-sim','m','feishu://dm/1','Secret DM','Hidden',1765000100,'private_self','canonical','sha2');
                 INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                   ('art:doc:1','work:acme','ent:proj:acme-sim',0,'Header','- 负责人: 亚历克斯(Alex Lin) · 最近编辑: Sam Chen\nCR-07 acceptance is blocked by unresolved customs API liability cap. Mitigation plan: split Phase 1 liability waiver.',40),
                   ('art:dm:1','work:acme','ent:proj:acme-sim',0,'DM','Secret personal note that must never enter L3 packs.',12);",
            )?;
            Ok(())
        })
        .unwrap();

    // 1. Legacy backfill imports work edge and skips private edge.
    let bf = ut_kb::backfill_legacy_graph_edges(&legacy_path, &store).unwrap();
    assert_eq!(bf.imported_edges, 1);
    assert_eq!(bf.skipped_private, 1);

    // 2. Clean generic aliases removes FMS.
    let cleaned = ut_kb::clean_generic_aliases(&store).unwrap();
    assert_eq!(cleaned.len(), 1);
    assert_eq!(cleaned[0].generic_alias, "FMS");
    let pool = store.read_pool().unwrap();
    assert!(ut_kb::detect_generic_aliases(&pool).unwrap().is_empty());

    // 3. L2 skeleton scans feishu_doc headers.
    let l2 = materialize_skeleton(&store).unwrap();
    assert!(l2.scanned_artifacts >= 1);

    // 4. L3 pack builder includes canonical work doc and excludes feishu_dm.
    let packs = ut_kb::build_l3_packs(&pool, &ut_kb::PackBuildOptions::default()).unwrap();
    assert_eq!(packs.len(), 1);
    assert_eq!(packs[0].artifacts.len(), 1);
    assert_eq!(packs[0].artifacts[0].id, "art:doc:1");

    // 5. Apply L3 extraction with grounded + ungrounded + same_as merge.
    let payload = ut_kb::L3ExtractionPayload {
        pack_key: packs[0].pack_key.clone(),
        content_fp: Some(packs[0].content_fp.clone()),
        model: Some("test".into()),
        artifact_count: Some(1),
        entities: vec![
            ut_kb::L3EntityProposal {
                id: "ent:deliverable:cr-07".into(),
                kind: "deliverable".into(),
                name: "CR-07 Acceptance".into(),
                summary: "Contract change request 07".into(),
                aliases: vec!["CR-07".into()],
                evidence_artifact: "art:doc:1".into(),
                evidence_quote: "CR-07 acceptance is blocked".into(),
            },
            ut_kb::L3EntityProposal {
                id: "ent:tension:liability-cap".into(),
                kind: "tension".into(),
                name: "Customs API Liability Cap".into(),
                summary: "Unresolved liability cap blocking CR-07".into(),
                aliases: vec![],
                evidence_artifact: "art:doc:1".into(),
                evidence_quote: "unresolved customs API liability cap".into(),
            },
        ],
        relations: vec![
            ut_kb::L3RelationProposal {
                src: "ent:tension:liability-cap".into(),
                dst: "ent:deliverable:cr-07".into(),
                rel: "blocks".into(),
                role: None,
                status: Some("open".into()),
                note: None,
                evidence_artifact: "art:doc:1".into(),
                evidence_quote:
                    "CR-07 acceptance is blocked by unresolved customs API liability cap".into(),
            },
            ut_kb::L3RelationProposal {
                src: "ent:proj:acme-sim".into(),
                dst: "ent:deliverable:cr-07".into(),
                rel: "delivers".into(),
                role: None,
                status: None,
                note: None,
                evidence_artifact: "art:doc:1".into(),
                evidence_quote: "hallucinated non-existent evidence snippet".into(),
            },
        ],
        merges: vec![ut_kb::L3MergeProposal {
            alias_id: "ent:person:alex-en".into(),
            canonical_id: "ent:person:alex-cn".into(),
            reason: "bilingual header 亚历克斯(Alex Lin)".into(),
            evidence_artifact: "art:doc:1".into(),
            evidence_quote: "负责人: 亚历克斯(Alex Lin)".into(),
        }],
    };
    let applied = ut_kb::apply_l3_extraction(&store, &payload).unwrap();
    assert_eq!(applied.entities_created, 2);
    assert_eq!(applied.relations_written, 1);
    assert_eq!(applied.rejected_ungrounded, 1);
    assert_eq!(applied.merges_applied, 1);

    // Merged alias ID still resolves cleanly via entity_card!
    let merged_card = entity_card(&pool, AccessScope::WorkOnly, "ent:person:alex-en", 20, true)
        .unwrap()
        .expect("merged person should resolve to canonical");
    assert_eq!(merged_card.entity.id, "ent:person:alex-cn");

    // Incremental pack builder skips completed pack unless force=true.
    let pending = ut_kb::build_l3_packs(&pool, &ut_kb::PackBuildOptions::default()).unwrap();
    assert!(pending.is_empty());

    let stats = ut_kb::ontology_stats(&pool).unwrap();
    assert_eq!(stats.l3_packs_completed, 1);
    assert_eq!(stats.entity_merges_total, 1);
    assert_eq!(stats.entities_by_kind.get("deliverable"), Some(&1));
    assert_eq!(stats.entities_by_kind.get("tension"), Some(&1));
}

#[test]
fn merge_entity_detailed_migrates_all_tables_relations_and_overrides_without_conflicts() {
    let dir = TempDir::new().unwrap();
    let store = Store::create(dir.path().join("ut-kb.sqlite")).unwrap();
    store
        .transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                   ('ent:proj:alpha-old','project','work:demo','Alpha Old','Old summary','[\"AO-1\",\"FMS\"]','2026-11-01'),
                   ('ent:proj:alpha-v2','project','work:demo','Alpha v2','Canonical summary','[\"AV2\"]','2026-12-01'),
                   ('ent:person:pat','person','work:demo','Pat','Engineer','[]','2026-12-01');
                 INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,lifecycle,content_sha256) VALUES
                   ('art:1','markdown','repo_doc','work:demo','ent:proj:alpha-old','m','file:///1.md','Doc 1','s',1765000000,'standard','canonical','sha1');
                 INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                   ('art:1','work:demo','ent:proj:alpha-old',0,'H','body',5);
                 INSERT INTO events(event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity) VALUES
                   ('ev:1','note','work:demo','ent:proj:alpha-old','2026-12-01','a','s','art:1','standard');
                 INSERT INTO claims(claim_key,domain,entity_id,topic,text,status,source_artifact,doc_date,confidence,sensitivity) VALUES
                   ('cl:1','work:demo','ent:proj:alpha-old','scope','Claim 1','active','art:1','2026-12-01',0.9,'standard');
                 INSERT INTO views(view_key,domain,entity_id,observer,topic,text,source_artifact,sensitivity) VALUES
                   ('vw:1','work:demo','ent:proj:alpha-old','rev','arch','View 1','art:1','standard');
                 INSERT INTO relations(src,dst,rel,weight,confidence,evidence_artifact,evidence_quote,meta_json,first_seen,last_seen) VALUES
                   ('ent:person:pat','ent:proj:alpha-old','participates_in',0.9,'observed','art:1','pat old','{}','2026-10-01','2026-11-15'),
                   ('ent:person:pat','ent:proj:alpha-v2','participates_in',0.6,'inferred','art:1','pat v2','{}','2026-12-01','2026-12-10'),
                   ('ent:proj:alpha-old','ent:proj:alpha-v2','depends_on',1.0,'inferred','art:1','self loop','{}','2026-11-01','2026-11-02');
                 INSERT INTO human_overrides(target_key,target_kind,verdict,note,updated_at) VALUES
                   ('rel:ent:person:pat|participates_in|ent:proj:alpha-old','relation','confirm','verified','2026-12-15'),
                   ('entity:ent:proj:alpha-old','entity','override','Human curated summary','2026-12-15');",
            )?;
            Ok(())
        })
        .unwrap();

    let pool = store.read_pool().unwrap();
    let preview = ut_kb::preview_merge_entity(&pool, "ent:proj:alpha-old", "ent:proj:alpha-v2").unwrap();
    assert!(preview.merged && preview.dry_run);
    assert_eq!(preview.artifacts_updated, 1);
    assert_eq!(preview.chunks_updated, 1);
    assert_eq!(preview.events_updated, 1);
    assert_eq!(preview.claims_updated, 1);
    assert_eq!(preview.views_updated, 1);
    assert_eq!(preview.relations_rewritten, 1);
    assert_eq!(preview.self_loops_dropped, 1);

    let report = ut_kb::merge_entity_detailed(
        &store,
        "ent:proj:alpha-old",
        "ent:proj:alpha-v2",
        "consolidate duplicate project",
        RelationConfidence::Confirmed,
        None,
    )
    .unwrap();
    assert!(report.merged);
    assert_eq!(report.artifacts_updated, 1);
    assert_eq!(report.chunks_updated, 1);
    assert_eq!(report.events_updated, 1);
    assert_eq!(report.claims_updated, 1);
    assert_eq!(report.views_updated, 1);
    assert_eq!(report.relations_rewritten, 1);
    assert_eq!(report.self_loops_dropped, 1);
    assert_eq!(report.overrides_updated, 2);
    // Generic alias "FMS" is skipped; real aliases are folded.
    assert!(report.aliases_added.contains(&"Alpha Old".to_owned()));
    assert!(report.aliases_added.contains(&"AO-1".to_owned()));
    assert!(!report.aliases_added.iter().any(|a| a.eq_ignore_ascii_case("fms")));

    let conn = pool.connection().unwrap();
    // Old entity deleted and recorded in entity_merges with non-empty timestamp.
    let old_exists: bool = conn
        .query_row("SELECT EXISTS(SELECT 1 FROM entities WHERE id='ent:proj:alpha-old')", [], |r| r.get(0))
        .unwrap();
    assert!(!old_exists);
    let (canon_id, ts): (String, String) = conn
        .query_row(
            "SELECT canonical_id, updated_at FROM entity_merges WHERE alias_id='ent:proj:alpha-old'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(canon_id, "ent:proj:alpha-v2");
    assert!(!ts.is_empty());

    // Merged relation preserved earliest first_seen ('2026-10-01') and highest weight/confidence.
    let (first_seen, last_seen, weight, conf): (String, String, f64, String) = conn
        .query_row(
            "SELECT first_seen, last_seen, weight, confidence FROM relations WHERE src='ent:person:pat' AND dst='ent:proj:alpha-v2' AND rel='participates_in'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(first_seen, "2026-10-01");
    assert_eq!(last_seen, "2026-12-10");
    assert!((weight - 0.9).abs() < 1e-6);
    assert_eq!(conf, "observed");

    // Migrated entity override is automatically consumed by entity_card!
    let card = entity_card(&pool, AccessScope::WorkOnly, "ent:proj:alpha-old", 20, true)
        .unwrap()
        .expect("merged alias resolves to canonical");
    assert_eq!(card.entity.id, "ent:proj:alpha-v2");
    assert_eq!(card.entity.summary, "Human curated summary");
    assert!(card.incoming.iter().any(|e| e.src == "ent:person:pat" && e.confidence == "confirmed"));
}

#[test]
fn materialize_skeleton_enriches_stub_person_summaries_without_overwriting_curated_or_leaking_private() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("ut-kb.sqlite");
    let store = Store::create(&db_path).unwrap();
    let dana_mail = format!(
        "From: Dana Wu <{}>\nTo: Evan Li <{}>\nSubject: Port West milestone sync\n\nConfirmed gate schedule.",
        ["dana", "example-ops.io"].join("@"),
        ["evan", "example-ops.io"].join("@"),
    );
    store
        .transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                   ('ent:org:example','org','work:main','Example Robotics','Partner org','[\"example\"]','2026-12-20'),
                   ('ent:proj:port-west','project','work:project:port-west','Port West Pilot','Container yard rollout','[]','2026-12-20'),
                   ('ent:proj:priv-journal','project','personal:context','Private Journal','Personal notes','[]','2026-12-20'),
                   ('ent:person:stub-worker','person','work:main','Dana Wu','协作者（本体骨架抽取）','[\"Dana Wu\"]','2026-12-20'),
                   ('ent:person:curated-lead','person','work:main','Evan Li','首席系统架构师，负责海外交付评审','[\"Evan Li\"]','2026-12-20'),
                   ('ent:person:isolated','person','work:main','Ghost User','协作者（本体骨架抽取）','[\"Ghost User\"]','2026-12-20');
                 INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,lifecycle,content_sha256) VALUES
                   ('art:mail:1','feishu_mail','external_source','work:project:port-west','ent:proj:port-west','source:mail','mail://1','Port West milestone sync','Sync',1798000000,'public_work','canonical','sha-m1'),
                   ('art:priv:1','markdown','note','personal:context','ent:proj:priv-journal','personal-context','file:///priv.md','Private secret note','Secret',1798000000,'private_self','canonical','sha-p1');
                 INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                   ('art:priv:1','personal:context','ent:proj:priv-journal',0,'note','Private journal content',10);
                 INSERT INTO relations(src,dst,rel,weight,confidence,evidence_artifact,evidence_quote,meta_json,first_seen,last_seen) VALUES
                   ('ent:person:stub-worker','ent:proj:priv-journal','participates_in',1.0,'observed','art:priv:1','should never leak into work summary','{\"visibility\":\"private_self\"}','2026-12-20','2026-12-20');",
            )?;
            tx.execute(
                "INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES('art:mail:1','work:project:port-west','ent:proj:port-west',0,'mail',?,20)",
                [&dana_mail],
            )?;
            Ok(())
        })
        .unwrap();

    let report = materialize_skeleton(&store).unwrap();
    assert!(
        report.stub_summaries_enriched >= 1,
        "expected stub person summary to be enriched, got {:?}",
        report
    );

    let pool = ut_kb::ReadPool::open(&db_path).unwrap();
    let conn = pool.connection().unwrap();

    let dana_summary: String = conn
        .query_row(
            "SELECT summary FROM entities WHERE id='ent:person:stub-worker'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_ne!(dana_summary, "协作者（本体骨架抽取）");
    assert!(
        dana_summary.chars().count() >= 12,
        "enriched summary too short: {dana_summary}"
    );
    assert!(
        dana_summary.contains("Port West Pilot"),
        "expected project name in summary: {dana_summary}"
    );
    assert!(
        !dana_summary.contains("Private Journal"),
        "private project leaked into work person summary: {dana_summary}"
    );

    // Curated summary must never be overwritten.
    let evan_summary: String = conn
        .query_row(
            "SELECT summary FROM entities WHERE id='ent:person:curated-lead'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(evan_summary, "首席系统架构师，负责海外交付评审");

    // Truly isolated stub person with zero relations is left untouched (no fabricated summary).
    let ghost_summary: String = conn
        .query_row(
            "SELECT summary FROM entities WHERE id='ent:person:isolated'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ghost_summary, "协作者（本体骨架抽取）");
}
