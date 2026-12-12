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
