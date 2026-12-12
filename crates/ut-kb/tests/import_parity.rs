use rusqlite::Connection;
use tempfile::TempDir;
use ut_kb::importer::Importer;
use ut_kb::parity::compare;
use ut_kb::search::{browse, search};
use ut_kb::{AccessScope, Lifecycle, Store};

fn legacy_db(dir: &TempDir) -> std::path::PathBuf {
    let path = dir.path().join("legacy.sqlite");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE entities(id TEXT PRIMARY KEY, kind TEXT, domain TEXT, name TEXT, summary TEXT, aliases_json TEXT, updated_at TEXT);
         CREATE TABLE artifacts(id TEXT PRIMARY KEY, kind TEXT, category TEXT, domain TEXT, entity_id TEXT, mount_id TEXT, uri TEXT, title TEXT, summary TEXT, mtime INTEGER, sensitivity TEXT, doc_class TEXT, doc_class_confidence REAL, entity_confidence REAL, classification_source TEXT, doc_family_id TEXT, version_rank TEXT, version_label TEXT, lifecycle_status TEXT, superseded_by TEXT, blob_key TEXT, blob_sha256 TEXT, vault_status TEXT);
         CREATE TABLE chunks(cid INTEGER PRIMARY KEY, artifact_id TEXT, domain TEXT, entity_id TEXT, ord INTEGER, heading TEXT, raw_text TEXT, est_tokens INTEGER);
         CREATE TABLE events(id INTEGER PRIMARY KEY, event_key TEXT UNIQUE, kind TEXT, domain TEXT, entity_id TEXT, ts TEXT, agent TEXT, summary TEXT, artifact_id TEXT, sensitivity TEXT);
         CREATE TABLE claims(id INTEGER PRIMARY KEY, claim_key TEXT UNIQUE, domain TEXT, entity_id TEXT, topic TEXT, text TEXT, status TEXT, superseded_by TEXT, source_artifact TEXT, doc_date TEXT, confidence REAL, sensitivity TEXT);
         CREATE TABLE views(id INTEGER PRIMARY KEY, view_key TEXT UNIQUE, domain TEXT, entity_id TEXT, observer TEXT, topic TEXT, text TEXT, source_artifact TEXT, sensitivity TEXT);
         CREATE TABLE graph_edges(src TEXT, dst TEXT, rel TEXT, weight REAL, PRIMARY KEY(src,dst,rel));
         CREATE TABLE human_overrides(target_key TEXT PRIMARY KEY, target_kind TEXT, verdict TEXT, override_lifecycle TEXT, pin_canonical INTEGER, note TEXT, updated_at TEXT);
         CREATE VIRTUAL TABLE chunks_fts USING fts5(heading_tok, body_tok, content='');
         INSERT INTO entities VALUES('e-work','project','work:demo','虚构项目','安全方案','[]','2026-12-13');
         INSERT INTO entities VALUES('e-private','topic','study:personal','虚构私密','不可见','[]','2026-12-13');
         INSERT INTO artifacts VALUES('a-work','markdown','repo_doc','work:demo','e-work','mount','file:///work.md','工作方案','公开内容',10,'public_work','tech_spec',0.91,0.88,'l2_rule','family-1','{\"major\":1}','v1','canonical',NULL,'','','none');
         INSERT INTO artifacts VALUES('a-private','markdown','repo_doc','study:personal','e-private','mount','file:///private.md','私密方案','私密内容',11,'private_self','tech_spec',0.99,0.99,'l1_human','family-p','{\"major\":1}','v1','canonical',NULL,'','','none');
         INSERT INTO chunks VALUES(1,'a-work','work:demo','e-work',0,'安全设计','知识库安全方案',4);
         INSERT INTO chunks VALUES(2,'a-private','study:personal','e-private',0,'私密','出生信息',3);
         INSERT INTO chunks_fts(rowid,heading_tok,body_tok) VALUES(1,'安全 设计','知识 库 安全 方案');
         INSERT INTO chunks_fts(rowid,heading_tok,body_tok) VALUES(2,'私密','出生 信息');
         INSERT INTO events VALUES(1,'event-1','decision','work:demo','e-work','2026-12-13','agent','采用安全方案','a-work','public_work');
         INSERT INTO claims VALUES(1,'claim-1','work:demo','e-work','安全','方案通过','active',NULL,'a-work','2026-12-13',0.93,'public_work');
         INSERT INTO views VALUES(1,'view-1','work:demo','e-work','reviewer','安全','可复核','a-work','public_work');
         INSERT INTO graph_edges VALUES('a-work','e-work','about',1.0);
         INSERT INTO human_overrides VALUES('doc:a-work','artifact','keep',NULL,0,'','2026-12-13');",
    )
    .unwrap();
    path
}

#[test]
fn import_is_idempotent_and_parity_counts_are_stable() {
    let dir = TempDir::new().unwrap();
    let source = legacy_db(&dir);
    let destination = Store::create(dir.path().join("ut-kb.sqlite")).unwrap();
    let first = Importer::default()
        .import_legacy(&source, &destination)
        .unwrap();
    let second = Importer::default()
        .import_legacy(&source, &destination)
        .unwrap();
    assert_eq!(first.entities, 2);
    assert_eq!(first.artifacts, 2);
    assert_eq!(first.chunks, 2);
    assert_eq!(first.events, 1);
    assert_eq!(first.claims, 1);
    assert_eq!(first.views, 1);
    assert_eq!(first, second);

    let report = compare(&source, &destination.read_pool().unwrap()).unwrap();
    assert!(report.counts_match);
    assert!(report.lifecycle_match);
    assert!(report.private_self_work_only_zero);
}

#[test]
fn search_and_browse_apply_lifecycle_and_scope_gates() {
    let dir = TempDir::new().unwrap();
    let source = legacy_db(&dir);
    let destination = Store::create(dir.path().join("ut-kb.sqlite")).unwrap();
    Importer::default()
        .import_legacy(&source, &destination)
        .unwrap();
    let pool = destination.read_pool().unwrap();

    let hits = search(&pool, AccessScope::WorkOnly, "知识库安全", None, 10, 100).unwrap();
    assert_eq!(hits.hits.len(), 1);
    assert_eq!(hits.hits[0].artifact_id, "a-work");
    assert!(
        search(&pool, AccessScope::WorkOnly, "出生信息", None, 10, 100)
            .unwrap()
            .hits
            .is_empty()
    );

    let canonical = browse(&pool, AccessScope::WorkOnly, None, None, None, None, 10).unwrap();
    assert_eq!(canonical.len(), 1);
    assert_eq!(canonical[0].lifecycle, Lifecycle::Canonical.as_str());
}
