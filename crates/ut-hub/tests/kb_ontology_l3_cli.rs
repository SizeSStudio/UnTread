//! End-to-end CLI tests for standalone `ut kb ontology --l3`.

use std::path::PathBuf;
use std::process::Command;

use rusqlite::Connection;
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use ut_kb::{ReadPool, Store as KbStore};

fn ut_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ut"))
}

fn seed_two_pack_kb(home: &TempDir) -> PathBuf {
    let kb_db = home.path().join("ut-kb.sqlite");
    let store = KbStore::create(&kb_db).unwrap();
    store
        .transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                   ('ent:proj:alpha','project','work:alpha','Alpha Project','Pilot','[]','2026-12-01'),
                   ('ent:proj:alpha-old','project','work:alpha','Alpha Old','Legacy alias','[]','2026-11-01'),
                   ('ent:proj:beta','project','work:beta','Beta Project','Second project','[]','2026-12-02');
                 INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,lifecycle,content_sha256) VALUES
                   ('art:doc:alpha','feishu_doc','online','work:alpha','ent:proj:alpha','m','feishu://alpha','Alpha Risk Memo','Summary A',1765000000,'public_work','canonical','sha-alpha'),
                   ('art:doc:beta','feishu_doc','online','work:beta','ent:proj:beta','m','feishu://beta','Beta Delivery Plan','Summary B',1765000100,'public_work','canonical','sha-beta');
                 INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                   ('art:doc:alpha','work:alpha','ent:proj:alpha',0,'Risk','Annex 4 acceptance deadline is blocked by pending security audit sign-off from Legal. Alpha Old was renamed to Alpha Project.',40),
                   ('art:doc:beta','work:beta','ent:proj:beta',0,'Plan','Beta Project delivers Fleet Gateway v2 in Q1 with Customer ACME.',25);",
            )?;
            Ok(())
        })
        .unwrap();
    kb_db
}

fn alpha_mock_payload() -> String {
    serde_json::json!({
        "pack_key": "pack:ent:proj:alpha",
        "entities": [
            {
                "id": "ent:deliverable:annex-4",
                "kind": "deliverable",
                "name": "Annex 4 Acceptance",
                "summary": "Acceptance milestone",
                "aliases": [],
                "evidence_artifact": "art:doc:alpha",
                "evidence_quote": "Annex 4 acceptance deadline"
            },
            {
                "id": "ent:tension:security-audit-signoff",
                "kind": "tension",
                "name": "Pending Security Audit Sign-off",
                "summary": "Legal sign-off blocks acceptance",
                "aliases": [],
                "evidence_artifact": "art:doc:alpha",
                "evidence_quote": "blocked by pending security audit sign-off from Legal"
            }
        ],
        "relations": [
            {
                "src": "ent:tension:security-audit-signoff",
                "dst": "ent:deliverable:annex-4",
                "rel": "blocks",
                "role": null,
                "status": "open",
                "note": "Legal sign-off required",
                "evidence_artifact": "art:doc:alpha",
                "evidence_quote": "Annex 4 acceptance deadline is blocked by pending security audit sign-off"
            },
            {
                "src": "ent:tension:security-audit-signoff",
                "dst": "ent:proj:alpha",
                "rel": "affects",
                "role": null,
                "status": null,
                "note": "hallucinated relation must be rejected",
                "evidence_artifact": "art:doc:alpha",
                "evidence_quote": "completely fabricated quote not in artifact"
            }
        ],
        "merges": [
            {
                "alias_id": "ent:proj:alpha-old",
                "canonical_id": "ent:proj:alpha",
                "reason": "Renamed project",
                "evidence_artifact": "art:doc:alpha",
                "evidence_quote": "Alpha Old was renamed to Alpha Project"
            }
        ]
    })
    .to_string()
}

#[test]
fn ut_kb_ontology_l3_dry_run_needs_no_credentials_and_does_not_write_db() {
    let home = TempDir::new().unwrap();
    let kb_db = seed_two_pack_kb(&home);

    let out = ut_bin()
        .env_clear()
        .args([
            "kb",
            "ontology",
            "--l3",
            "--dry-run",
            "--home",
            home.path().to_str().unwrap(),
            "--max-packs",
            "1",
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
    assert_eq!(parsed["dry_run"], true);
    assert_eq!(parsed["backend"], "dry-run");
    assert_eq!(parsed["packs_available"], 2);
    assert_eq!(parsed["packs_planned"], 1);
    assert_eq!(parsed["packs_attempted"], 0);
    assert_eq!(parsed["packs_succeeded"], 0);
    assert_eq!(parsed["artifacts_planned"], 1);
    assert!(parsed["est_tokens_planned"].as_u64().unwrap() > 0);
    assert_eq!(parsed["errors"].as_array().unwrap().len(), 0);
    assert_eq!(parsed["packs"].as_array().unwrap().len(), 1);

    // Dry-run must leave ontology_l3_runs untouched.
    let pool = ReadPool::open(&kb_db).unwrap();
    let stats = ut_kb::ontology_stats(&pool).unwrap();
    assert_eq!(stats.l3_packs_completed, 0);
}

#[cfg(unix)]
#[test]
fn ut_kb_ontology_l3_cmd_persists_grounded_extraction_and_handles_failure_and_timeout() {
    let home = TempDir::new().unwrap();
    let kb_db = seed_two_pack_kb(&home);
    let payload_file = home.path().join("alpha-payload.json");
    std::fs::write(&payload_file, alpha_mock_payload()).unwrap();

    // 1. Failing command returns non-zero, reports structured error, and does not corrupt DB.
    let fail_out = ut_bin()
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args([
            "kb",
            "ontology",
            "--l3",
            "--home",
            home.path().to_str().unwrap(),
            "--project",
            "alpha",
            "--l3-cmd",
            "echo 'upstream boom' >&2; exit 7",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        !fail_out.status.success(),
        "failing l3-cmd should exit non-zero"
    );
    let fail_json: Value = serde_json::from_slice(&fail_out.stdout).unwrap();
    assert_eq!(fail_json["packs_planned"], 1);
    assert_eq!(fail_json["packs_succeeded"], 0);
    assert_eq!(fail_json["errors"].as_array().unwrap().len(), 1);
    assert_eq!(fail_json["errors"][0]["stage"], "invoke");
    assert!(
        fail_json["errors"][0]["error"]
            .as_str()
            .unwrap()
            .contains("upstream boom")
    );

    // 2. Timeout returns non-zero, reports timeout error, and leaves ontology_l3_runs empty.
    let timeout_out = ut_bin()
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args([
            "kb",
            "ontology",
            "--l3",
            "--home",
            home.path().to_str().unwrap(),
            "--project",
            "alpha",
            "--timeout-secs",
            "1",
            "--l3-cmd",
            "sleep 5",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!timeout_out.status.success());
    let timeout_json: Value = serde_json::from_slice(&timeout_out.stdout).unwrap();
    assert_eq!(timeout_json["packs_succeeded"], 0);
    assert!(
        timeout_json["errors"][0]["error"]
            .as_str()
            .unwrap()
            .contains("timed out")
    );

    let conn = Connection::open(&kb_db).unwrap();
    let runs_before: i64 = conn
        .query_row("SELECT COUNT(*) FROM ontology_l3_runs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(runs_before, 0);
    drop(conn);

    // 3. Working command succeeds, enforces grounding filter, writes ontology_l3_runs/entities/relations/merges.
    let cmd_str = format!(
        "cat >/dev/null && cat '{}'",
        payload_file.to_string_lossy().replace('\'', "'\\''")
    );
    let ok_out = ut_bin()
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args([
            "kb",
            "ontology",
            "--l3",
            "--home",
            home.path().to_str().unwrap(),
            "--project",
            "alpha",
            "--l3-cmd",
            &cmd_str,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        ok_out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&ok_out.stdout),
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let ok_json: Value = serde_json::from_slice(&ok_out.stdout).unwrap();
    assert_eq!(ok_json["backend"], "command");
    assert_eq!(ok_json["packs_planned"], 1);
    assert_eq!(ok_json["packs_succeeded"], 1);
    assert_eq!(ok_json["entities_added"], 2);
    assert_eq!(ok_json["relations_added"], 1);
    assert_eq!(ok_json["merges"], 1);
    assert_eq!(ok_json["rejected_ungrounded"], 1);
    assert_eq!(ok_json["errors"].as_array().unwrap().len(), 0);

    // Verify persisted rows in SQLite.
    let conn = Connection::open(&kb_db).unwrap();
    let runs_after: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM ontology_l3_runs WHERE pack_key='pack:ent:proj:alpha'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(runs_after, 1);
    let blocks_rel: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM relations WHERE rel='blocks' AND dst='ent:deliverable:annex-4'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(blocks_rel, 1);
    let hallucinated_rel: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM relations WHERE rel='affects'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(hallucinated_rel, 0);
    let merges_cnt: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM entity_merges WHERE alias_id='ent:proj:alpha-old' AND canonical_id='ent:proj:alpha'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(merges_cnt, 1);
    drop(conn);

    // 4. Second run skips unchanged alpha pack (0 planned).
    let second = ut_bin()
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args([
            "kb",
            "ontology",
            "--l3",
            "--home",
            home.path().to_str().unwrap(),
            "--project",
            "alpha",
            "--l3-cmd",
            &cmd_str,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(second.status.success());
    let second_json: Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(second_json["packs_planned"], 0);
    assert_eq!(second_json["packs_succeeded"], 0);
}

#[cfg(unix)]
#[tokio::test]
async fn ut_kb_ontology_l3_openai_compat_reads_secrets_env_and_applies_via_cli() {
    use std::os::unix::fs::PermissionsExt;

    let home = TempDir::new().unwrap();
    let _kb_db = seed_two_pack_kb(&home);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let response_body = serde_json::json!({
        "id": "chatcmpl-cli-1",
        "model": "litellm/gemini-2.5-flash",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": alpha_mock_payload()
            }
        }]
    })
    .to_string();

    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut req_buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut expected_total: Option<usize> = None;
        loop {
            let n = stream.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            req_buf.extend_from_slice(&chunk[..n]);
            if expected_total.is_none()
                && let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n")
            {
                let headers = String::from_utf8_lossy(&req_buf[..pos]);
                let content_len = headers
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.eq_ignore_ascii_case("content-length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                expected_total = Some(pos + 4 + content_len);
            }
            if let Some(total) = expected_total
                && req_buf.len() >= total
            {
                break;
            }
        }
        let req_text = String::from_utf8_lossy(&req_buf);
        assert!(
            req_text
                .to_ascii_lowercase()
                .contains("authorization: bearer sk-cli-secrets-test"),
            "missing bearer token in request:\n{req_text}"
        );
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
            response_body.len()
        );
        stream.write_all(reply.as_bytes()).await.unwrap();
        let _ = stream.shutdown().await;
    });

    // Write 0600 secrets.env in temp home to verify secrets.env integration.
    let secrets_path = home.path().join("secrets.env");
    std::fs::write(
        &secrets_path,
        format!(
            "UT_KB_L3_API_BASE=http://{addr}/v1\nUT_KB_L3_API_KEY=sk-cli-secrets-test\nUT_KB_L3_MODEL=gemini-2.5-flash\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&secrets_path, std::fs::Permissions::from_mode(0o600)).unwrap();

    let home_path = home.path().to_path_buf();
    let out = tokio::task::spawn_blocking(move || {
        ut_bin()
            .env_clear()
            .args([
                "kb",
                "ontology",
                "--l3",
                "--home",
                home_path.to_str().unwrap(),
                "--project",
                "alpha",
                "--json",
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    server.await.unwrap();

    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["backend"], "openai_compat");
    assert_eq!(parsed["packs_succeeded"], 1);
    assert_eq!(parsed["entities_added"], 2);
    assert_eq!(parsed["relations_added"], 1);
    assert_eq!(parsed["merges"], 1);
    assert_eq!(parsed["rejected_ungrounded"], 1);
}

#[cfg(unix)]
#[test]
fn ut_kb_ontology_l3_handles_invalid_json_missing_backend_and_build_combo() {
    let home = TempDir::new().unwrap();
    let _kb_db = seed_two_pack_kb(&home);

    // 1. Missing backend config fails fast with clear hint (exit non-zero).
    let missing = ut_bin()
        .env_clear()
        .args([
            "kb",
            "ontology",
            "--l3",
            "--home",
            home.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(stderr.contains("UT_KB_L3_CMD") && stderr.contains("UT_KB_L3_API_BASE"));

    // 2. --dry-run combined with --build is rejected (exit 2).
    let conflict = ut_bin()
        .env_clear()
        .args([
            "kb",
            "ontology",
            "--l3",
            "--build",
            "--dry-run",
            "--home",
            home.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(conflict.status.code(), Some(2));

    // 3. Invalid JSON from --l3-cmd reports parse-stage error and exits non-zero.
    let bad_json = ut_bin()
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args([
            "kb",
            "ontology",
            "--l3",
            "--home",
            home.path().to_str().unwrap(),
            "--project",
            "alpha",
            "--l3-cmd",
            "cat >/dev/null && echo 'not valid json'",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!bad_json.status.success());
    let parsed: Value = serde_json::from_slice(&bad_json.stdout).unwrap();
    assert_eq!(parsed["packs_succeeded"], 0);
    assert_eq!(parsed["errors"][0]["stage"], "parse");

    // 4. --build --l3 runs L2 skeleton first and then L3 extraction cleanly.
    let payload_file = home.path().join("alpha-payload.json");
    std::fs::write(&payload_file, alpha_mock_payload()).unwrap();
    let cmd_str = format!(
        "cat >/dev/null && cat '{}'",
        payload_file.to_string_lossy().replace('\'', "'\\''")
    );
    let combo = ut_bin()
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args([
            "kb",
            "ontology",
            "--build",
            "--l3",
            "--home",
            home.path().to_str().unwrap(),
            "--project",
            "alpha",
            "--l3-cmd",
            &cmd_str,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        combo.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&combo.stdout),
        String::from_utf8_lossy(&combo.stderr)
    );
    let combo_json: Value = serde_json::from_slice(&combo.stdout).unwrap();
    assert!(combo_json.get("skeleton").is_some());
    assert_eq!(combo_json["packs_succeeded"], 1);
    assert_eq!(combo_json["entities_added"], 2);
}
