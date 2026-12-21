use flate2::{Compression, write::GzEncoder};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use tempfile::TempDir;
use ut_kb::importer::Importer;
use ut_kb::parity::{compare, compare_with_vault};
use ut_kb::search::{browse, evidence_bundle, search};
use ut_kb::vault::FileBlobStore;
use ut_kb::{AccessScope, Lifecycle, Store};

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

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
         INSERT INTO artifacts VALUES('a-private-work','markdown','repo_doc','work:alpha','e-work','mount','file:///private-work.md','工作私密方案','工作域私密内容',12,'private_self','tech_spec',0.99,0.99,'l1_human','family-pw','{\"major\":1}','v1','canonical',NULL,'','','none');
         INSERT INTO chunks VALUES(1,'a-work','work:demo','e-work',0,'安全设计','知识库安全方案',4);
         INSERT INTO chunks VALUES(2,'a-private','study:personal','e-private',0,'私密','出生信息',3);
         INSERT INTO chunks VALUES(3,'a-private-work','work:alpha','e-work',0,'工作私密','工作域私密内容',5);
         INSERT INTO chunks_fts(rowid,heading_tok,body_tok) VALUES(1,'安全 设计','知识 库 安全 方案');
         INSERT INTO chunks_fts(rowid,heading_tok,body_tok) VALUES(2,'私密','出生 信息');
         INSERT INTO chunks_fts(rowid,heading_tok,body_tok) VALUES(3,'工作 私密','工作 域 私密 内容');
         INSERT INTO events VALUES(1,'event-1','decision','work:demo','e-work','2026-12-13','agent','采用安全方案','a-work','public_work');
         INSERT INTO claims VALUES(1,'claim-1','work:demo','e-work','安全','方案通过','active',NULL,'a-work','2026-12-13',0.93,'public_work');
         INSERT INTO views VALUES(1,'view-1','work:demo','e-work','reviewer','安全','可复核','a-work','public_work');
         INSERT INTO graph_edges VALUES('a-work','e-work','about',1.0);
         INSERT INTO human_overrides VALUES('doc:a-work','artifact','keep',NULL,0,'','2026-12-13');",
    )
    .unwrap();
    let blob_hash = hex::encode(Sha256::digest(b"virtual vault blob"));
    db.execute(
        "UPDATE artifacts SET blob_sha256=? WHERE id='a-work'",
        [&blob_hash],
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
    assert_eq!(first.artifacts, 3);
    assert_eq!(first.chunks, 3);
    assert_eq!(first.events, 1);
    assert_eq!(first.claims, 1);
    assert_eq!(first.views, 1);
    assert_eq!(first, second);

    let report = compare(&source, &destination.read_pool().unwrap()).unwrap();
    assert!(report.counts_match);
    assert!(report.lifecycle_match);
    assert!(report.private_self_work_only_zero);
    let pool = destination.read_pool().unwrap();
    assert!(
        search(&pool, AccessScope::WorkOnly, "工作域私密", None, 10, 100)
            .unwrap()
            .hits
            .is_empty()
    );
    assert!(
        browse(&pool, AccessScope::WorkOnly, None, None, None, None, 10)
            .unwrap()
            .iter()
            .all(|item| item.id != "a-private-work")
    );
    let bundle = evidence_bundle(&pool, AccessScope::WorkOnly, "e-work", 10).unwrap();
    assert!(
        bundle["docs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|doc| doc["artifact_id"] != "a-private-work")
    );
}

#[test]
fn vault_missing_is_reported_but_corruption_fails() {
    let dir = TempDir::new().unwrap();
    let source = legacy_db(&dir);
    let destination = Store::create(dir.path().join("ut-kb.sqlite")).unwrap();
    let _imported = Importer::default()
        .import_legacy(&source, &destination)
        .unwrap();
    let vault = dir.path().join("vault");
    let verification = Importer::default()
        .verify_vault_report(&destination, &vault)
        .unwrap();
    assert_eq!(verification.verified, 0);
    assert_eq!(verification.missing_local, 1);
    let pool = destination.read_pool().unwrap();
    let report = compare_with_vault(&source, &pool, Some(&vault)).unwrap();
    assert!(report.vault_hashes_match);
    assert_eq!(report.vault_blobs_verified_local, 0);
    assert_eq!(report.vault_blobs_missing_local, 1);
    let expected_hash = hex::encode(Sha256::digest(b"virtual vault blob"));
    let hash_path = vault.join("work").join(&expected_hash[..2]);
    fs::create_dir_all(&hash_path).unwrap();
    let blob_path = hash_path.join(&expected_hash);
    fs::write(&blob_path, b"virtual vault blob").unwrap();
    let store = FileBlobStore::new(&vault);
    assert_eq!(
        store
            .get(ut_kb::vault::VaultNamespace::Work, &expected_hash)
            .unwrap(),
        b"virtual vault blob"
    );
    assert_eq!(
        Importer::default()
            .verify_vault(&destination, &vault)
            .unwrap(),
        1
    );
    let report = compare_with_vault(&source, &pool, Some(&vault)).unwrap();
    assert!(report.vault_hashes_match);
    assert_eq!(report.vault_blobs_verified_local, 1);

    fs::write(blob_path, b"wrong bytes").unwrap();
    let report = compare_with_vault(&source, &pool, Some(&vault)).unwrap();
    assert!(!report.vault_hashes_match);
    let error = Importer::default()
        .verify_vault_report(&destination, &vault)
        .unwrap_err();
    assert!(error.to_string().contains("vault hash mismatch"));
}

#[test]
fn raw_and_gzip_vault_blobs_pass_import_and_parity() {
    let dir = TempDir::new().unwrap();
    let source = legacy_db(&dir);
    let destination = Store::create(dir.path().join("ut-kb.sqlite")).unwrap();
    Importer::default()
        .import_legacy(&source, &destination)
        .unwrap();
    let plaintext = b"virtual vault blob";
    let expected_hash = hex::encode(Sha256::digest(plaintext));
    let vault = dir.path().join("vault");
    let hash_path = vault.join("work").join(&expected_hash[..2]);
    fs::create_dir_all(&hash_path).unwrap();
    fs::write(hash_path.join(&expected_hash), gzip(plaintext)).unwrap();

    let store = FileBlobStore::new(&vault);
    assert_eq!(
        store
            .get(ut_kb::vault::VaultNamespace::Work, &expected_hash)
            .unwrap(),
        plaintext
    );
    let verification = Importer::default()
        .verify_vault_report(&destination, &vault)
        .unwrap();
    assert_eq!(verification.verified, 1);
    assert_eq!(verification.missing_local, 0);
    let report =
        compare_with_vault(&source, &destination.read_pool().unwrap(), Some(&vault)).unwrap();
    assert!(report.vault_hashes_match);
    assert_eq!(report.vault_blobs_verified_local, 1);
    assert_eq!(report.vault_blobs_missing_local, 0);
}

#[test]
fn corrupted_or_wrong_gzip_fails_import_and_parity_closed() {
    for bytes in [gzip(b"wrong plaintext"), b"\x1f\x8bcorrupt".to_vec()] {
        let dir = TempDir::new().unwrap();
        let source = legacy_db(&dir);
        let destination = Store::create(dir.path().join("ut-kb.sqlite")).unwrap();
        Importer::default()
            .import_legacy(&source, &destination)
            .unwrap();
        let expected_hash = hex::encode(Sha256::digest(b"virtual vault blob"));
        let vault = dir.path().join("vault");
        let hash_path = vault.join("work").join(&expected_hash[..2]);
        fs::create_dir_all(&hash_path).unwrap();
        fs::write(hash_path.join(&expected_hash), bytes).unwrap();

        assert!(
            Importer::default()
                .verify_vault(&destination, &vault)
                .is_err()
        );
        let report =
            compare_with_vault(&source, &destination.read_pool().unwrap(), Some(&vault)).unwrap();
        assert!(!report.vault_hashes_match);
        assert_eq!(report.vault_blobs_verified_local, 0);
    }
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

#[test]
fn parity_detects_swapped_winners_and_missing_real_index_hits() {
    let dir = TempDir::new().unwrap();
    let src = legacy_db(&dir);
    Connection::open(&src)
        .unwrap()
        .execute(
            "UPDATE artifacts SET lifecycle_status='legacy' WHERE id='a-private'",
            [],
        )
        .unwrap();
    let db = Store::create(dir.path().join("index")).unwrap();
    Importer::default().import_legacy(&src, &db).unwrap();
    let pool = db.read_pool().unwrap();
    let healthy = compare(&src, &pool).unwrap();
    assert!(healthy.positive_probes > 0 && healthy.positive_misses == 0);
    db.transaction(|c|{c.execute_batch("UPDATE artifacts SET lifecycle=CASE WHEN id='a-work' THEN 'legacy' ELSE 'canonical' END;
        INSERT INTO chunks_fts(chunks_fts) VALUES('delete-all');")?;Ok(())}).unwrap();
    let bad = compare(&src, &pool).unwrap();
    assert!(bad.counts_match && !bad.lifecycle_match);
    assert!(bad.positive_misses > 0 && !bad.zero_hit_differences.is_empty());
}

#[test]
fn legacy_import_preserves_native_rows_on_numeric_id_collision() {
    let dir = TempDir::new().unwrap();
    let source = legacy_db(&dir);
    let destination = Store::create(dir.path().join("ut-kb.sqlite")).unwrap();

    // Seed native Rust source artifacts/chunks/events whose numeric IDs (1) collide with legacy cid/event id 1.
    destination
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at)
                 VALUES('e-work','project','work:demo','虚构项目','Rust L3 丰富摘要','[\"alias-rs\"]','2026-12-21')",
                [],
            )?;
            tx.execute(
                "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                 VALUES('src:feishu_mail:1','feishu_mail','external_source','work:demo','e-work','source:feishu_mail','source://mail/1','Native Mail','Live mail',1797819840,'public_work','mail','canonical','source','sha-mail')",
                [],
            )?;
            tx.execute(
                "INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                 VALUES(1,'src:feishu_mail:1','work:demo','e-work',0,'Mail Body','原生飞书邮件正文不可被覆盖',10)",
                [],
            )?;
            tx.execute(
                "INSERT INTO events(id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity,source_version)
                 VALUES(1,'native-ev-1','note','work:demo','e-work','2026-12-21T02:24:00Z','source:feishu_mail','Native mail event','src:feishu_mail:1','public_work','sha-mail')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    Importer::default()
        .import_legacy(&source, &destination)
        .unwrap();

    let pool = destination.read_pool().unwrap();
    let conn = pool.connection().unwrap();

    let native_chunks: i64 = conn
        .query_row(
            "SELECT count(*) FROM chunks WHERE artifact_id='src:feishu_mail:1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let legacy_chunks: i64 = conn
        .query_row(
            "SELECT count(*) FROM chunks WHERE artifact_id='a-work'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(native_chunks, 1);
    assert_eq!(legacy_chunks, 1);

    let total_events: i64 = conn
        .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total_events, 2);

    let (summary, aliases): (String, String) = conn
        .query_row(
            "SELECT summary, aliases_json FROM entities WHERE id='e-work'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(summary, "Rust L3 丰富摘要");
    assert_eq!(aliases, "[\"alias-rs\"]");

    // Re-importing with colliding IDs (including NULL-key rows) must remain idempotent and
    // never duplicate legacy rows or overwrite native rows.
    Connection::open(&source)
        .unwrap()
        .execute(
            "INSERT INTO events VALUES(3,NULL,'note','work:demo','e-work','2026-12-14','agent','无 key 旧事件','a-work','public_work')",
            [],
        )
        .unwrap();
    destination
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO events(id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity,source_version)
                 VALUES(3,NULL,'note','work:demo','e-work','2026-12-21T03:00:00Z','source:git','原生无 key 事件不可被覆盖','src:feishu_mail:1','public_work','sha-mail')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    Importer::default()
        .import_legacy(&source, &destination)
        .unwrap();
    Importer::default()
        .import_legacy(&source, &destination)
        .unwrap();

    let total_events_after_reimport: i64 = conn
        .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
        .unwrap();
    // 1 native keyed + 1 native null-key + 1 legacy keyed + 1 legacy null-key
    assert_eq!(total_events_after_reimport, 4);

    let native_null_preserved: i64 = conn
        .query_row(
            "SELECT count(*) FROM events WHERE summary='原生无 key 事件不可被覆盖'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(native_null_preserved, 1);

    assert_eq!(
        search(&pool, AccessScope::WorkOnly, "原生飞书邮件", None, 10, 1000)
            .unwrap()
            .hits
            .len(),
        1
    );
    assert_eq!(
        search(&pool, AccessScope::WorkOnly, "知识库安全", None, 10, 1000)
            .unwrap()
            .hits
            .len(),
        1
    );
}

#[test]
fn legacy_import_normalizes_ms_mtimes_and_seeds_static_archive_freshness() {
    let dir = TempDir::new().unwrap();
    let source = legacy_db(&dir);
    let src_conn = Connection::open(&source).unwrap();
    src_conn
        .execute_batch(
            "CREATE TABLE artifact_versions(id INTEGER PRIMARY KEY, artifact_id TEXT, version_no INTEGER, blob_key TEXT, blob_sha256 TEXT, mtime INTEGER, title TEXT, pinned INTEGER, created_at TEXT);
             UPDATE artifacts SET mtime = 1796800000456 WHERE id = 'a-work';
             INSERT INTO artifact_versions VALUES(1,'a-work',1,'k1','sha1',1796800000456,'工作方案',0,'2026-12-09');",
        )
        .unwrap();
    drop(src_conn);

    let destination = Store::create(dir.path().join("ut-kb.sqlite")).unwrap();
    Importer::default()
        .import_legacy(&source, &destination)
        .unwrap();

    let conn = destination.read_pool().unwrap().connection().unwrap();
    let art_mtime: i64 = conn
        .query_row("SELECT mtime FROM artifacts WHERE id='a-work'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let ver_mtime: i64 = conn
        .query_row(
            "SELECT mtime FROM artifact_versions WHERE artifact_id='a-work'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(art_mtime, 1_796_800_000);
    assert_eq!(ver_mtime, 1_796_800_000);

    let (last_indexed, stale_reason, epoch): (String, Option<String>, String) = conn
        .query_row(
            "SELECT last_indexed_at, stale_reason, migration_epoch FROM freshness WHERE id='mount'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(last_indexed, "1796800000");
    assert_eq!(stale_reason, None);
    assert_eq!(epoch, ut_kb::store::LEGACY_STATIC_ARCHIVE_EPOCH);
}
