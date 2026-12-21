use super::*;
use rusqlite::Connection;

fn db() -> (tempfile::TempDir, std::path::PathBuf) {
    let d = tempfile::TempDir::new().unwrap();
    let p = d.path().join("kb.sqlite");
    let c = Connection::open(&p).unwrap();
    c.execute_batch(
        "CREATE TABLE entities(id TEXT PRIMARY KEY, kind TEXT, domain TEXT, name TEXT, summary TEXT, aliases_json TEXT, updated_at TEXT);
         CREATE TABLE artifacts(id TEXT PRIMARY KEY, kind TEXT, category TEXT, domain TEXT, entity_id TEXT, title TEXT, summary TEXT, uri TEXT, mtime INTEGER, parsed_chars INTEGER, headings_json TEXT, lifecycle_status TEXT, sensitivity TEXT, vault_status TEXT, blob_key TEXT, doc_class TEXT);
         CREATE TABLE chunks(cid INTEGER PRIMARY KEY, artifact_id TEXT, domain TEXT, entity_id TEXT, ord INTEGER, heading TEXT, raw_text TEXT, est_tokens INTEGER);
         CREATE VIRTUAL TABLE chunks_fts USING fts5(heading_tok, body_tok, content='');
         CREATE TABLE events(id INTEGER, domain TEXT, sensitivity TEXT, ts TEXT);
         CREATE TABLE claims(id INTEGER, domain TEXT, entity_id TEXT, topic TEXT, text TEXT, status TEXT, doc_date TEXT, superseded_by TEXT, source_artifact TEXT, updated_at TEXT, sensitivity TEXT);",
    ).unwrap();
    c.execute("INSERT INTO entities VALUES ('e1','project','work:demo','Demo','summary','[]','2026-12-13')", []).unwrap();
    c.execute("INSERT INTO artifacts VALUES ('a1','markdown','repo_doc','work:demo','e1','Canon','sum','file:///x',1,10,'[\"H\"]','canonical','public_work','none','','research_ref')", []).unwrap();
    c.execute("INSERT INTO artifacts VALUES ('a2','markdown','repo_doc','study:personal','e1','Private','secret','file:///p',1,10,'[]','canonical','private_self','none','','research_ref')", []).unwrap();
    c.execute(
        "INSERT INTO chunks VALUES (1,'a1','work:demo','e1',0,'H','知识库安全',4)",
        [],
    )
    .unwrap();
    c.execute(
        "INSERT INTO chunks_fts(rowid,heading_tok,body_tok) VALUES (1,'知识 库','知识 库 安全')",
        [],
    )
    .unwrap();
    (d, p)
}

#[test]
fn missing_database_is_offline_and_never_created() {
    let d = tempfile::TempDir::new().unwrap();
    let p = d.path().join("missing.sqlite");
    let b = LegacyKbBridge::new(&p);
    let s = b.status(KbScope::Owner);
    assert!(!s.available);
    assert_eq!(s.provenance.freshness, BridgeFreshness::Offline);
    assert!(!p.exists());
}

#[test]
fn scope_matrix_fails_closed_and_cannot_escalate() {
    assert_eq!(
        evaluate_kb_scope("owner", "owner", "full").unwrap(),
        KbScope::Owner
    );
    assert_eq!(
        evaluate_kb_scope("job", "work", "item").unwrap(),
        KbScope::WorkOnly
    );
    assert!(evaluate_kb_scope("other", "work", "full").is_err());
    assert!(!KbScope::WorkOnly.allows(KbScope::Owner));
    assert!(KbScope::Owner.allows(KbScope::WorkOnly));
}

#[test]
fn search_and_evidence_apply_scope_and_canonical_filters() {
    let (d, p) = db();
    let b = LegacyKbBridge::new(p);
    let hit = b
        .search(KbScope::WorkOnly, "知识库", None, 8, 4000)
        .unwrap();
    assert_eq!(hit["data"]["hits"].as_array().unwrap().len(), 1);
    let ev = b.evidence_bundle(KbScope::WorkOnly, "e1", 16).unwrap();
    assert_eq!(ev["data"]["docs"].as_array().unwrap().len(), 1);
    assert!(!ev.to_string().contains("Private"));
    drop(d);
}

#[test]
fn native_reads_bind_versions_and_report_mount_loss_and_recovery() {
    use serde_json::json;
    use std::fs;
    use ut_kb::{IngestMount, Store, ingest_mount};
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("mount");
    fs::create_dir(&root).unwrap();
    let path = root.join("合同.md");
    fs::write(&path, "海港合同初版").unwrap();
    let mount = IngestMount::new("demo", &root);
    let store = Store::create(tmp.path().join("native")).unwrap();
    let router = KbRouter::new(Some(NativeKbBridge::new(store.path())), None);
    let scope = KbScope::WorkOnly;
    let search = |query| {
        router
            .call(scope, "kb_search", &json!({"query":query}))
            .unwrap()
    };
    ingest_mount(&store, &mount).unwrap();
    let original = search("海港");
    assert_eq!(original["provenance"]["freshness"], "live");
    assert_eq!(
        search("不存在")["data"]["completeness"]["reasons"],
        json!(["no_match"])
    );
    let hit = &original["data"]["hits"][0];
    let args = json!({"artifact_id":hit["artifact_id"],"chunk_id":hit["chunk_id"],"expected_version":hit["version"]});
    let read = |name| router.call(scope, name, &args);
    assert_eq!(
        read("kb_outline").unwrap()["data"]["version"],
        hit["version"]
    );
    assert_eq!(read("kb_read_chunk").unwrap()["data"][0][2], "海港合同初版");
    let away = tmp.path().join("away");
    fs::rename(&root, &away).unwrap();
    ingest_mount(&store, &mount).unwrap();
    let status = router.status(scope);
    assert!(status.available);
    assert_eq!(status.provenance.freshness, BridgeFreshness::Stale);
    assert_eq!(status.counts.documents, 1);
    assert_eq!(search("海港")["data"]["hits"][0], *hit);
    let miss = search("不存在");
    assert_eq!(miss["data"]["completeness"]["status"], "partial");
    assert_eq!(
        miss["data"]["completeness"]["reasons"],
        json!(["source_unhealthy"])
    );
    fs::rename(away, &root).unwrap();
    fs::write(path, "海港合同新版").unwrap();
    ingest_mount(&store, &mount).unwrap();
    assert_eq!(
        router.status(scope).provenance.freshness,
        BridgeFreshness::Live
    );
    for name in ["kb_outline", "kb_read_chunk"] {
        assert!(read(name).unwrap_err().contains("version changed"));
    }
}

#[test]
fn legacy_static_archive_mounts_stay_live_while_unhealthy_active_mount_alerts_stale() {
    use serde_json::json;
    use std::fs;
    use ut_kb::importer::Importer;
    use ut_kb::{IngestMount, Store, ingest_mount};

    let tmp = tempfile::TempDir::new().unwrap();
    let legacy_path = tmp.path().join("legacy.sqlite");
    let legacy = Connection::open(&legacy_path).unwrap();
    legacy
        .execute_batch(
            "CREATE TABLE entities(id TEXT PRIMARY KEY, kind TEXT, domain TEXT, name TEXT, summary TEXT, aliases_json TEXT, updated_at TEXT);
             CREATE TABLE artifacts(id TEXT PRIMARY KEY, kind TEXT, category TEXT, domain TEXT, entity_id TEXT, mount_id TEXT, uri TEXT, title TEXT, summary TEXT, mtime INTEGER, sensitivity TEXT, doc_class TEXT, doc_class_confidence REAL, entity_confidence REAL, classification_source TEXT, doc_family_id TEXT, version_rank TEXT, version_label TEXT, lifecycle_status TEXT, superseded_by TEXT, blob_key TEXT, blob_sha256 TEXT, vault_status TEXT);
             CREATE TABLE chunks(cid INTEGER PRIMARY KEY, artifact_id TEXT, domain TEXT, entity_id TEXT, ord INTEGER, heading TEXT, raw_text TEXT, est_tokens INTEGER);
             INSERT INTO artifacts VALUES('leg:1','markdown','repo_doc','work:demo',NULL,'archive-legacy','file:///leg.md','历史归档','旧文档',1796800000123,'public_work','doc',0.9,0.9,'l2_rule','','{}','','canonical',NULL,'','','none');
             INSERT INTO chunks VALUES(1,'leg:1','work:demo',NULL,0,'历史归档','历史归档正文内容',8);",
        )
        .unwrap();
    drop(legacy);

    let store = Store::create(tmp.path().join("native.sqlite")).unwrap();
    Importer::default()
        .import_legacy(&legacy_path, &store)
        .unwrap();

    let router = KbRouter::new(Some(NativeKbBridge::new(store.path())), None);
    let status = router.status(KbScope::WorkOnly);
    assert!(status.available);
    assert_eq!(status.provenance.freshness, BridgeFreshness::Live);
    assert_eq!(status.provenance.stale_reason, None);
    assert_eq!(
        status.provenance.last_updated_at.as_deref(),
        Some("1796800000")
    );
    let search = router
        .call(
            KbScope::WorkOnly,
            "kb_search",
            &json!({"query": "历史归档"}),
        )
        .unwrap();
    assert_eq!(search["provenance"]["freshness"], "live");
    assert_eq!(search["data"]["completeness"]["status"], "complete");

    // An unhealthy active mount must still accurately alert Stale / source_unhealthy.
    let active_dir = tmp.path().join("active-missing");
    fs::create_dir(&active_dir).unwrap();
    fs::write(active_dir.join("live.md"), "# 活跃文档\n\n实时同步内容").unwrap();
    let mount = IngestMount::new("active-live", &active_dir);
    ingest_mount(&store, &mount).unwrap();
    assert_eq!(
        router.status(KbScope::WorkOnly).provenance.freshness,
        BridgeFreshness::Live
    );

    fs::remove_dir_all(&active_dir).unwrap();
    ingest_mount(&store, &mount).unwrap();
    let broken = router.status(KbScope::WorkOnly);
    assert_eq!(broken.provenance.freshness, BridgeFreshness::Stale);
    assert_eq!(
        broken.provenance.stale_reason.as_deref(),
        Some("source_unhealthy")
    );
}

#[test]
fn legacy_snapshot_enforces_overrides_versions_and_total_cost() {
    use serde_json::json;
    let (_tmp, path) = db();
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("ALTER TABLE artifacts ADD COLUMN doc_family_id TEXT DEFAULT 'one';
        CREATE TABLE human_overrides(target_key TEXT PRIMARY KEY, verdict TEXT,override_lifecycle TEXT,pin_canonical INTEGER,updated_at TEXT);
        UPDATE artifacts SET lifecycle_status='superseded' WHERE id='a1';
        INSERT INTO human_overrides VALUES('doc:a1','keep',NULL,1,'2026-01-01');
        INSERT INTO chunks VALUES(2,'a1','work:demo','e1',1,'H','知识库安全',4);
        INSERT INTO chunks_fts(rowid,heading_tok,body_tok) VALUES(2,'知识 库','知识 库 安全');").unwrap();
    let router = KbRouter::new(None, Some(LegacyKbBridge::new(path)));
    let scope = KbScope::WorkOnly;
    let search = || {
        router
            .call(
                scope,
                "kb_search",
                &json!({"query":"知识","token_budget":4}),
            )
            .unwrap()
    };
    let hit = search();
    assert_eq!(hit["provenance"]["freshness"], "stale");
    assert_eq!(hit["data"]["hits"].as_array().unwrap().len(), 1);
    assert_eq!(hit["data"]["used_tokens"], 4);
    assert_eq!(
        hit["data"]["reasons"],
        json!(["legacy_snapshot", "token_budget"])
    );
    let args = json!({"artifact_id":"a1","expected_version":hit["data"]["hits"][0]["version"]});
    for name in ["kb_outline", "kb_read_chunk"] {
        let rev = router.call(scope, name, &args).unwrap();
        assert_eq!(rev["data"]["artifact"]["historical"], false);
        assert!(
            router
                .call(
                    scope,
                    name,
                    &json!({"artifact_id":"a1","expected_version":"old"})
                )
                .is_err()
        );
    }
    conn.execute("UPDATE human_overrides SET verdict='noise'", [])
        .unwrap();
    assert_eq!(search()["data"]["hits"], json!([]));
    assert!(router.call(scope, "kb_read_chunk", &args).is_err());
    assert_eq!(router.status(scope).counts.documents, 0);
}

#[test]
fn native_router_exposes_ontology_entity_graph_and_people() {
    use serde_json::json;
    use ut_kb::{RelationConfidence, RelationInput, Store, upsert_relation};
    let tmp = tempfile::TempDir::new().unwrap();
    let store = Store::create(tmp.path().join("native.sqlite")).unwrap();
    store
        .transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                   ('ent:harbor','org','work:harbor','Harbor Group','Client','[\"Harbor\"]','2026-12-16'),
                   ('ent:person:alice','person','work:harbor','Alice','Lead','[\"Alice\"]','2026-12-16'),
                   ('ent:person:bob','person','work:harbor','Bob','Sim','[\"Bob\"]','2026-12-16'),
                   ('ent:self:secret','topic','study:personal','Private','Hidden','[]','2026-12-16');",
            )?;
            Ok(())
        })
        .unwrap();
    upsert_relation(
        &store,
        &RelationInput {
            src: "ent:person:alice".into(),
            dst: "ent:harbor".into(),
            rel: "belongs_to".into(),
            weight: 1.0,
            confidence: RelationConfidence::Observed,
            evidence_artifact: None,
            evidence_quote: "mail header".into(),
            meta_json: "{}".into(),
            observed_at: "2026-12-16".into(),
        },
    )
    .unwrap();
    upsert_relation(
        &store,
        &RelationInput {
            src: "ent:person:alice".into(),
            dst: "ent:person:bob".into(),
            rel: "interacts_with".into(),
            weight: 2.0,
            confidence: RelationConfidence::Observed,
            evidence_artifact: None,
            evidence_quote: "chat".into(),
            meta_json: "{}".into(),
            observed_at: "2026-12-16".into(),
        },
    )
    .unwrap();

    let router = KbRouter::new(Some(NativeKbBridge::new(store.path())), None);
    let card = router
        .call(KbScope::WorkOnly, "kb_entity", &json!({"query": "Alice"}))
        .unwrap();
    assert_eq!(card["data"]["entity"]["id"], "ent:person:alice");
    assert_eq!(card["data"]["outgoing"].as_array().unwrap().len(), 2);

    // Private entity stays invisible under WorkOnly.
    let private_card = router
        .call(
            KbScope::WorkOnly,
            "kb_entity",
            &json!({"entity_id": "ent:self:secret"}),
        )
        .unwrap();
    assert!(private_card["data"].is_null());

    let graph = router
        .call(
            KbScope::WorkOnly,
            "kb_graph",
            &json!({"query": "Harbor", "target_entity_id": "ent:person:bob", "depth": 2}),
        )
        .unwrap();
    assert_eq!(graph["data"]["paths"].as_array().unwrap().len(), 1);
    assert_eq!(graph["data"]["paths"][0]["hops"], 2);

    let people = router
        .call(KbScope::WorkOnly, "kb_people", &json!({"query": "Alice"}))
        .unwrap();
    assert_eq!(people["data"].as_array().unwrap().len(), 1);
    assert_eq!(people["data"][0]["orgs"], json!(["Harbor Group"]));

    // Owner-private person birth/Bazi/communication profile MUST only appear on KbScope::Owner.
    let prof_path = super::person_profiles::people_profiles_path(tmp.path());
    std::fs::create_dir_all(prof_path.parent().unwrap()).unwrap();
    std::fs::write(
        &prof_path,
        "version: 1\npeople:\n  ent:person:alice:\n    name: Alice\n    birth_date: '1992-08-15'\n    birth_time: '10:30'\n    comm_style: '先讲结论再给细节'\n",
    )
    .unwrap();
    let scoped_router = KbRouter::new(
        Some(NativeKbBridge::new(store.path()).with_home(tmp.path())),
        None,
    );
    let work_card = scoped_router
        .call(KbScope::WorkOnly, "kb_entity", &json!({"query": "Alice"}))
        .unwrap();
    assert!(work_card["data"].get("private_profile").is_none());
    let non_sens_people = scoped_router
        .call(
            KbScope::NonSensitive,
            "kb_people",
            &json!({"query": "Alice"}),
        )
        .unwrap();
    assert!(non_sens_people["data"][0].get("private_profile").is_none());

    let owner_card = scoped_router
        .call(KbScope::Owner, "kb_entity", &json!({"query": "Alice"}))
        .unwrap();
    assert_eq!(
        owner_card["data"]["private_profile"]["comm_style"],
        json!("先讲结论再给细节")
    );
    assert_eq!(
        owner_card["data"]["private_profile"]["bazi"]["pillars"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
}
