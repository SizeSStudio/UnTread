//! End-to-end CLI tests for `ut kb ingest` and `ut kb parity`.

use std::process::Command;

use rusqlite::Connection;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use ut_hub::kb::CaptureQueue;
use ut_hub::store::{Store as HubStore, StoreError as HubStoreError, StoreOptions};
use ut_kb::importer::Importer;
use ut_kb::model::AccessScope;
use ut_kb::search;
use ut_kb::store::{ReadPool, Store as KbStore};

fn ut_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ut"))
}

#[test]
fn ut_kb_ingest_dir_and_default_pipeline_with_json_and_text() {
    let home = TempDir::new().unwrap();
    let docs = home.path().join("ad-hoc-docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("spec.md"), "# 增量导入\n\n命令行挂载测试内容").unwrap();

    // 1. Explicit `--dir` with `--json` ingests only the directory mount.
    let out = ut_bin()
        .env_clear()
        .env("UT_HOME", home.path())
        .args([
            "kb",
            "ingest",
            "--dir",
            docs.to_str().unwrap(),
            "--domain",
            "work:cli",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["directory"]["domain"], "work:cli");
    assert_eq!(parsed["directory"]["report"]["added"], 1);
    assert!(parsed.get("capture").is_none());
    assert!(parsed.get("events").is_none());
    assert!(parsed.get("projects").is_none());

    // 2. Populate capture queue, project, and project_event, then run default `ut kb ingest` (no mode flags).
    let queue = CaptureQueue::from_home(home.path()).unwrap();
    queue
        .append_payload(
            "cli-cap-1",
            "owner@desktop",
            "project_event",
            "hub",
            1_765_000_000_000,
            "v1",
            "rust-v030",
            r#"{"title":"CLI捕获条目","text":"默认命令应当同时消化捕获队列"}"#,
        )
        .unwrap();
    let proj_dir = home.path().join("proj-a");
    std::fs::create_dir_all(&proj_dir).unwrap();
    std::fs::write(proj_dir.join("note.md"), "# 项目文档\n\n默认项目扫描内容").unwrap();
    let proj_dir_str = proj_dir.to_string_lossy().into_owned();
    let hub_store = HubStore::open(home.path().join("ut.db"), StoreOptions::default()).unwrap();
    hub_store
        .write_blocking(move |tx| {
            tx.execute(
                "INSERT INTO projects(id, slug, name, root_path, default_role, created_at, updated_at)
                 VALUES ('pj_cli', 'cli-proj', 'CLI Project', ?1, 'main', 1000, 1000)",
                [proj_dir_str],
            )?;
            tx.execute(
                "INSERT INTO project_events(id, project_id, category, title, summary, source, occurred_at, created_at)
                 VALUES ('pe_cli_1', 'pj_cli', 'decision', 'CLI事件同步', '默认命令同时同步项目事件', 'owner', 1765000001000, 1765000001000)",
                [],
            )?;
            Ok::<_, HubStoreError>(())
        })
        .unwrap();

    let out2 = ut_bin()
        .env_clear()
        .env("UT_HOME", home.path())
        .args(["kb", "ingest", "--json"])
        .output()
        .unwrap();
    assert!(
        out2.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
    let parsed2: Value = serde_json::from_slice(&out2.stdout).unwrap();
    assert!(parsed2.get("directory").is_none());
    assert_eq!(parsed2["capture"]["drained"], 1);
    assert_eq!(parsed2["events"]["synced"], 1);
    assert_eq!(parsed2["projects"]["dirs_ingested"], 1);

    // 3. Human-readable re-run is idempotent.
    let out3 = ut_bin()
        .env_clear()
        .env("UT_HOME", home.path())
        .args(["kb", "ingest"])
        .output()
        .unwrap();
    assert!(out3.status.success());
    let text = String::from_utf8_lossy(&out3.stdout);
    assert!(text.contains("capture"), "{text}");
    assert!(text.contains("drained=0"), "{text}");
    assert!(text.contains("events"), "{text}");
    assert!(text.contains("synced=0"), "{text}");

    let pool = ReadPool::open(home.path().join("ut-kb.sqlite")).unwrap();
    assert!(
        !search::search(&pool, AccessScope::WorkOnly, "命令行挂载", None, 10, 0)
            .unwrap()
            .hits
            .is_empty()
    );
    assert!(
        !search::search(&pool, AccessScope::WorkOnly, "消化捕获队列", None, 10, 0)
            .unwrap()
            .hits
            .is_empty()
    );
    assert!(
        !search::search(&pool, AccessScope::WorkOnly, "同步项目事件", None, 10, 0)
            .unwrap()
            .hits
            .is_empty()
    );
}

#[test]
fn ut_kb_parity_prints_local_verified_and_missing_vault_counts() {
    let dir = TempDir::new().unwrap();
    let legacy_path = dir.path().join("legacy.sqlite");
    let native_path = dir.path().join("ut-kb.sqlite");
    let vault_dir = dir.path().join("vault");

    let blob_present = b"verified-local-blob-bytes";
    let hash_present = hex::encode(Sha256::digest(blob_present));
    let hash_missing = "a".repeat(64);

    let blob_path = vault_dir
        .join("work")
        .join(&hash_present[..2])
        .join(&hash_present);
    std::fs::create_dir_all(blob_path.parent().unwrap()).unwrap();
    std::fs::write(&blob_path, blob_present).unwrap();

    let legacy = Connection::open(&legacy_path).unwrap();
    legacy
        .execute_batch(&format!(
            "CREATE TABLE entities(id TEXT PRIMARY KEY, kind TEXT, domain TEXT, name TEXT, summary TEXT, aliases_json TEXT, updated_at TEXT);
             CREATE TABLE artifacts(id TEXT PRIMARY KEY, kind TEXT, category TEXT, domain TEXT, entity_id TEXT, mount_id TEXT, uri TEXT, title TEXT, summary TEXT, mtime INTEGER, sensitivity TEXT, doc_class TEXT, doc_class_confidence REAL, entity_confidence REAL, classification_source TEXT, doc_family_id TEXT, version_rank TEXT, version_label TEXT, lifecycle_status TEXT, superseded_by TEXT, blob_key TEXT, blob_sha256 TEXT, vault_status TEXT);
             CREATE TABLE chunks(cid INTEGER PRIMARY KEY, artifact_id TEXT, domain TEXT, entity_id TEXT, ord INTEGER, heading TEXT, raw_text TEXT, est_tokens INTEGER);
             CREATE VIRTUAL TABLE chunks_fts USING fts5(heading_tok, body_tok, content='');
             CREATE TABLE events(id INTEGER PRIMARY KEY, event_key TEXT, kind TEXT, domain TEXT, entity_id TEXT, ts TEXT, agent TEXT, summary TEXT, artifact_id TEXT, sensitivity TEXT);
             CREATE TABLE claims(id INTEGER PRIMARY KEY, claim_key TEXT, domain TEXT, entity_id TEXT, topic TEXT, text TEXT, status TEXT, superseded_by TEXT, source_artifact TEXT, doc_date TEXT, confidence REAL, sensitivity TEXT);
             CREATE TABLE views(id INTEGER PRIMARY KEY, view_key TEXT, domain TEXT, entity_id TEXT, observer TEXT, topic TEXT, text TEXT, source_artifact TEXT, sensitivity TEXT);
             INSERT INTO artifacts VALUES ('a1','markdown','repo_doc','work:demo',NULL,'m1','file:///1','Doc1','sum',1,'standard','research_ref',1.0,1.0,'l2','f1','{{}}','v1','canonical',NULL,'k1','{hash_present}','ok');
             INSERT INTO artifacts VALUES ('a2','markdown','repo_doc','work:demo',NULL,'m1','file:///2','Doc2','sum',2,'standard','research_ref',1.0,1.0,'l2','f2','{{}}','v1','canonical',NULL,'k2','{hash_missing}','ok');"
        ))
        .unwrap();
    drop(legacy);

    let store = KbStore::create(&native_path).unwrap();
    Importer::default()
        .import_legacy(&legacy_path, &store)
        .unwrap();

    let out = ut_bin()
        .env_clear()
        .env("UT_HOME", dir.path())
        .args([
            "kb",
            "parity",
            "--legacy-db",
            legacy_path.to_str().unwrap(),
            "--kb-db",
            native_path.to_str().unwrap(),
            "--vault-dir",
            vault_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(
            "vault_hashes_match true (vault_blobs_verified_local=1 vault_blobs_missing_local=1)"
        ),
        "unexpected parity stdout:\n{stdout}"
    );
}
