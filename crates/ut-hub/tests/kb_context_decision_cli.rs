//! End-to-end CLI tests for `ut kb context-pack`, `ut kb decision ...`, and fail-closed
//! `ut kb mcp --scope work_only` startup validation.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::Value;
use ut_kb::Store;

fn ut_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ut")
}

fn seed_full_kb(home: &std::path::Path) {
    let db_path = home.join("ut-kb.sqlite");
    let store = Store::create(&db_path).unwrap();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    store
        .transaction(|tx| {
            tx.execute_batch(&format!(
                "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                   ('ent:proj:beta','project','work:project:beta','Beta Platform','Enterprise platform','[]','2026-12-26'),
                   ('ent:proj:side','project','work:personal-dev','Side Project','Personal side project','[]','2026-12-26');
                 INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256) VALUES
                   ('art:beta1','markdown','repo_doc','work:project:beta','ent:proj:beta','repo:beta','file:///work/beta.md','Beta Architecture','Enterprise spec',{now_secs},'public_work','spec','canonical','source','sha-b1'),
                   ('art:side1','markdown','repo_doc','work:personal-dev','ent:proj:side','repo:side','file:///personal/side.md','Beta Side Notes','Personal side leak',{now_secs},'public_work','spec','canonical','source','sha-s1'),
                   ('art:priv1','markdown','wiki_note','study:personal',NULL,'personal-wiki','file:///priv.md','Beta Private Journal','Private leak',{now_secs},'private_self','note','canonical','source','sha-p1');
                 INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                   (1,'art:beta1','work:project:beta','ent:proj:beta',0,'Arch','Beta enterprise platform deployment checklist',10),
                   (2,'art:side1','work:personal-dev','ent:proj:side',0,'Side','Beta personal-dev secret notes',10),
                   (3,'art:priv1','study:personal',NULL,0,'Priv','Beta private_self personal journal',10);"
            ))?;
            ut_kb::store::rebuild_fts(tx)?;
            Ok(())
        })
        .unwrap();
}

#[cfg(unix)]
#[test]
fn work_only_cli_and_mcp_fail_closed_without_0600_policy() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::TempDir::new().unwrap();
    let home = dir.path();
    seed_full_kb(home);

    // 1. Missing scope-policy.json on full DB -> Fail-Closed exit non-zero
    let out_missing = Command::new(ut_bin())
        .args([
            "kb",
            "context-pack",
            "--topic",
            "Beta",
            "--scope",
            "work_only",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!out_missing.status.success());
    let stderr = String::from_utf8_lossy(&out_missing.stderr);
    assert!(stderr.contains("fail-closed"), "stderr={stderr}");

    // 2. Permissive 0644 scope-policy.json -> Fail-Closed exit non-zero
    let pol_path = home.join("scope-policy.json");
    std::fs::write(
        &pol_path,
        r#"{"version":1,"work_only":{"banned_domains":["work:personal-dev"],"banned_entity_ids":["ent:proj:side"]}}"#,
    )
    .unwrap();
    std::fs::set_permissions(&pol_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let out_perm = Command::new(ut_bin())
        .args([
            "kb",
            "mcp",
            "--scope",
            "work_only",
            "--home",
            home.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!out_perm.status.success());
    assert!(String::from_utf8_lossy(&out_perm.stderr).contains("unsafe mode"));

    // 3. --allow-decision-inbox with work_only -> rejected immediately
    std::fs::set_permissions(&pol_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let out_write = Command::new(ut_bin())
        .args([
            "kb",
            "mcp",
            "--scope",
            "work_only",
            "--allow-decision-inbox",
            "--home",
            home.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!out_write.status.success());

    // 4. Valid 0600 scope-policy.json + custom ut-runtime-config.json -> succeeds with zero leaks
    let cfg_path = home.join("ut-runtime-config.json");
    std::fs::write(
        &cfg_path,
        r#"{"version":1,"context_pack":{"default_token_budget":900,"half_life_days":21.0,"max_decisions":4}}"#,
    )
    .unwrap();
    let out_ok = Command::new(ut_bin())
        .args([
            "kb",
            "context-pack",
            "--topic",
            "Beta",
            "--scope",
            "work_only",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out_ok.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out_ok.stderr)
    );
    let txt = String::from_utf8_lossy(&out_ok.stdout);
    assert!(txt.contains("art:beta1"));
    assert!(!txt.contains("art:side1"));
    assert!(!txt.contains("art:priv1"));
    let parsed: Value = serde_json::from_str(&txt).unwrap();
    assert_eq!(parsed["completeness"]["token_budget"], 900);
    assert_eq!(parsed["completeness"]["half_life_days"], 21.0);
}

#[test]
fn decision_cli_full_closed_loop_record_sync_rebuild_due_calibrate_verify() {
    let dir = tempfile::TempDir::new().unwrap();
    let home = dir.path();
    seed_full_kb(home);

    // 1. Propose to inbox
    let rec = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "record",
            "--inbox",
            "--key",
            "dec:cli-1",
            "--topic",
            "Beta Canary Rollout",
            "--decision-text",
            "Roll out Beta to 10% cluster first",
            "--visibility",
            "work",
            "--domain",
            "work:project:beta",
            "--entity-id",
            "ent:proj:beta",
            "--expected-outcome",
            "Error rate stays below 0.1%",
            "--revisit-at",
            "2026-12-25",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        rec.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&rec.stderr)
    );
    let rec_json: Value = serde_json::from_slice(&rec.stdout).unwrap();
    assert_eq!(rec_json["status"], "queued");

    // 2. Sync inbox -> ledger.jsonl + ut-decisions.sqlite
    let sync = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "sync",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(sync.status.success());
    let sync_json: Value = serde_json::from_slice(&sync.stdout).unwrap();
    assert_eq!(sync_json["accepted"], 1);

    // 3. Direct confirmed decision
    let rec2 = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "record",
            "--confirm",
            "--key",
            "dec:cli-confirmed",
            "--topic",
            "Beta SLA Gate",
            "--decision-text",
            "Require P95 under 150ms before cutover",
            "--visibility",
            "work",
            "--domain",
            "work:project:beta",
            "--revisit-at",
            "2026-12-24",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(rec2.status.success());

    // 4. Due list
    let due = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "due",
            "--before",
            "2026-12-26",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(due.status.success());
    let due_json: Value = serde_json::from_slice(&due.stdout).unwrap();
    assert_eq!(due_json.as_array().unwrap().len(), 1);
    assert_eq!(due_json[0]["decision_key"], "dec:cli-confirmed");

    // 5. apply-calibration via --stdin-json
    let mut child = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "apply-calibration",
            "--stdin-json",
            "--home",
            home.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(
            br#"{"decision_key":"dec:cli-confirmed","run_kind":"auto_digest","verdict":"hit","observed_facts":"P95 measured at 28ms","model":"qwen4-35b","confidence":0.92}"#,
        )
        .unwrap();
    let cal_out = child.wait_with_output().unwrap();
    assert!(
        cal_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&cal_out.stderr)
    );
    let cal_json: Value = serde_json::from_slice(&cal_out.stdout).unwrap();
    // Default calibration.mode = owner_card -> auto_digest downgraded to pending_owner
    assert_eq!(cal_json["verdict"], "pending_owner");

    // 6. Owner verify (append-only)
    let ver = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "verify",
            "dec:cli-confirmed",
            "--verdict",
            "hit",
            "--facts",
            "Verified 28ms P95 on production copy",
            "--lesson",
            "FTS5 sidecar stays fast without bloating main DB",
            "--home",
            home.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(ver.status.success());

    // 7. Rebuild sidecar DB from ledger.jsonl -> 100% intact
    std::fs::remove_file(home.join("ut-decisions.sqlite")).unwrap();
    let reb = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "rebuild",
            "--home",
            home.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(reb.status.success());

    let recalled = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "recall",
            "--query",
            "SLA",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(recalled.status.success());
    let rec_arr: Value = serde_json::from_slice(&recalled.stdout).unwrap();
    assert_eq!(rec_arr.as_array().unwrap().len(), 1);
    assert_eq!(rec_arr[0]["status"], "calibrated");
    assert_eq!(rec_arr[0]["latest_calibration"]["owner_verified"], true);
    assert_eq!(rec_arr[0]["latest_calibration"]["verdict"], "hit");

    // 8. Overlapping open decision triggers non-blocking conflict_warnings & `decision conflicts` CLI
    let rec_a = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "record",
            "--confirm",
            "--key",
            "dec:cli-conflict-a",
            "--topic",
            "Beta Pricing Tier Strategy",
            "--decision-text",
            "Charge annual enterprise license for Beta",
            "--visibility",
            "work",
            "--domain",
            "work:project:beta",
            "--entity-id",
            "ent:proj:beta",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(rec_a.status.success());

    let rec_b = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "record",
            "--confirm",
            "--key",
            "dec:cli-conflict-b",
            "--topic",
            "Beta Pricing Tier Discount",
            "--decision-text",
            "Offer 20 percent pilot discount on Beta",
            "--visibility",
            "work",
            "--domain",
            "work:project:beta",
            "--entity-id",
            "ent:proj:beta",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(rec_b.status.success());
    let rec_b_json: Value = serde_json::from_slice(&rec_b.stdout).unwrap();
    assert!(
        !rec_b_json["conflict_warnings"]
            .as_array()
            .unwrap()
            .is_empty(),
        "expected conflict_warnings in record output: {rec_b_json}"
    );

    let conf_cli = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "conflicts",
            "--scope",
            "work_only",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(conf_cli.status.success());
    let conf_arr: Value = serde_json::from_slice(&conf_cli.stdout).unwrap();
    assert!(
        !conf_arr.as_array().unwrap().is_empty(),
        "expected conflict pair in `ut kb decision conflicts`: {conf_arr}"
    );
}

#[test]
fn decision_subcommand_help_prints_usage_without_touching_data() {
    let dir = tempfile::TempDir::new().unwrap();
    let expected_flags: &[(&str, &str)] = &[
        ("record", "--topic"),
        ("sync", "--runtime-config"),
        ("rebuild", "--home"),
        ("due", "--before"),
        ("recall", "--include-proposed"),
        ("conflicts", "--scope"),
        ("apply-calibration", "--stdin-json"),
        ("verify", "--verdict"),
        ("import-revisits", "--file"),
        ("import-events", "--prune-non-decisions"),
        ("drop", "--reason"),
    ];
    for (sub, flag) in expected_flags {
        let out = Command::new(ut_bin())
            .args(["kb", "decision", sub, "--help", "--home"])
            .arg(dir.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{sub}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let prefix = format!("usage: ut kb decision {sub}");
        assert!(
            stdout.starts_with(&prefix),
            "{sub} must print its own usage starting with {prefix:?}, got: {stdout}"
        );
        assert!(
            stdout.contains(flag),
            "{sub} usage missing expected flag {flag:?}: {stdout}"
        );
    }
    // Unknown subcommand --help fails cleanly with exit 2
    let unknown = Command::new(ut_bin())
        .args(["kb", "decision", "unknown-sub", "--help"])
        .output()
        .unwrap();
    assert!(!unknown.status.success());
    // Nothing was created in the home by a help request.
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn decision_import_events_cli_skips_pr_merges_lowers_machine_trust_and_supports_drop_prune() {
    let dir = tempfile::TempDir::new().unwrap();
    let home = dir.path();
    seed_full_kb(home);

    // Add 0600 scope-policy.json banning work:personal-dev / ent:proj:side
    let pol_path = home.join("scope-policy.json");
    std::fs::write(
        &pol_path,
        r#"{"version":1,"work_only":{"banned_domains":["work:personal-dev"],"banned_entity_ids":["ent:proj:side"]}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&pol_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    // Seed decision events: PR merge (skipped), genuine hub:project_events:* (owner_confirmed),
    // private machine collector (agent_proposed), banned side-project (private + agent_proposed)
    let store = Store::open(home.join("ut-kb.sqlite")).unwrap();
    store
        .transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO events(id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity) VALUES
                   (1,'online:gh:pr:demo/beta#1','decision','work:project:beta','ent:proj:beta','2026-12-20 14:30','git-remote','[PR #1 MERGED] Adopt beta rollout gate','art:beta1','standard'),
                   (2,'hub:project_events:pe_beta_dec1','decision','work:project:beta','ent:proj:beta','2026-12-20 15:00','','Adopt beta rollout gate\nDetails on canary checks','art:beta1','standard'),
                   (3,NULL,'decision','study:personal',NULL,'2026-12-21T09:00:00Z','self','Personal private study goal must never leak','art:priv1','private_self'),
                   (4,'ev:side:2','decision','work:personal-dev','ent:proj:side','2026-12-22T09:00:00Z','','Side project decision stays private','art:side1','public_work');",
            )?;
            Ok(())
        })
        .unwrap();
    drop(store);

    // 1. --dry-run --json skips PR merge with not_a_decision:pr_merge and writes nothing
    let dry = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "import-events",
            "--dry-run",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        dry.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_json: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["scanned"], 4);
    assert_eq!(dry_json["imported"], 3);
    assert_eq!(dry_json["skipped"], 1);
    assert_eq!(dry_json["skipped_reasons"]["not_a_decision:pr_merge"], 1);
    assert_eq!(dry_json["by_trust"]["owner_confirmed"], 1);
    assert_eq!(dry_json["by_trust"]["agent_proposed"], 2);
    assert!(!home.join("ut-decisions.sqlite").exists());

    // 2. Real import writes ledger + sidecar DB
    let real = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "import-events",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(real.status.success());
    let real_json: Value = serde_json::from_slice(&real.stdout).unwrap();
    assert_eq!(real_json["dry_run"], false);
    assert_eq!(real_json["imported"], 3);
    assert_eq!(real_json["by_visibility"]["work"], 1);
    assert_eq!(real_json["by_visibility"]["private"], 2);

    // 3. Re-running is idempotent
    let again = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "import-events",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(again.status.success());
    let again_json: Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(again_json["imported"], 0);
    assert_eq!(again_json["skipped"], 4);
    assert_eq!(again_json["skipped_reasons"]["not_a_decision:pr_merge"], 1);
    assert_eq!(again_json["skipped_reasons"]["existing_decision_key"], 3);

    // 4. Owner recall with --include-proposed sees all 3; work_only recall sees ONLY the 1 confirmed work decision
    let owner_rec = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "recall",
            "--scope",
            "owner",
            "--include-proposed",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(owner_rec.status.success());
    let owner_arr: Value = serde_json::from_slice(&owner_rec.stdout).unwrap();
    assert_eq!(owner_arr.as_array().unwrap().len(), 3);

    let work_rec = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "recall",
            "--scope",
            "work_only",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(work_rec.status.success());
    let work_arr: Value = serde_json::from_slice(&work_rec.stdout).unwrap();
    let arr = work_arr.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["decision_key"], "evt:hub:project_events:pe_beta_dec1");
    assert_eq!(arr[0]["visibility"], "work");
    assert_eq!(arr[0]["trust"], "owner_confirmed");

    // 5. `ut kb decision drop` (dry-run then real) appends to ledger and excludes dropped from recall + survives rebuild
    let drop_dry = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "drop",
            "evt:hub:project_events:pe_beta_dec1",
            "--reason",
            "not_a_decision:pr_merge",
            "--dry-run",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        drop_dry.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&drop_dry.stderr)
    );
    let drop_dry_json: Value = serde_json::from_slice(&drop_dry.stdout).unwrap();
    assert_eq!(drop_dry_json["dry_run"], true);
    assert_eq!(drop_dry_json["dropped_count"], 1);

    let drop_real = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "drop",
            "evt:hub:project_events:pe_beta_dec1",
            "--reason",
            "not_a_decision:pr_merge",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(drop_real.status.success());
    let drop_real_json: Value = serde_json::from_slice(&drop_real.stdout).unwrap();
    assert_eq!(drop_real_json["dropped_count"], 1);

    // Rebuild sidecar DB from ledger.jsonl -> dropped stays dropped and excluded from default recall
    let reb = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "rebuild",
            "--home",
            home.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(reb.status.success());

    let after_drop_rec = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "recall",
            "--scope",
            "work_only",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(after_drop_rec.status.success());
    let after_drop_arr: Value = serde_json::from_slice(&after_drop_rec.stdout).unwrap();
    assert!(after_drop_arr.as_array().unwrap().is_empty());

    // --status dropped still retrieves the dropped record for auditability
    let audit_dropped = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "recall",
            "--scope",
            "owner",
            "--status",
            "dropped",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(audit_dropped.status.success());
    let audit_arr: Value = serde_json::from_slice(&audit_dropped.stdout).unwrap();
    assert_eq!(audit_arr.as_array().unwrap().len(), 1);
    assert_eq!(
        audit_arr[0]["decision_key"],
        "evt:hub:project_events:pe_beta_dec1"
    );
}

#[cfg(unix)]
#[test]
fn pending_replies_cli_and_decision_optimistic_lock_cli_end_to_end() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::TempDir::new().unwrap();
    let home = dir.path();
    let db_path = home.join("ut-kb.sqlite");
    let store = Store::create(&db_path).unwrap();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let two_hours_ago = now_secs - 7200;
    let one_hour_ago = now_secs - 3600;

    store
        .transaction(|tx| {
            tx.execute_batch(&format!(
                "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                   ('ent:person:owner','person','work:main','Alex Rivera','Owner','[\"Alex\",\"usr_owner_cli\"]','2026-12-26');
                 INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256) VALUES
                   ('plugin:wechat-local:wechat_dm:hash_priv:2026-12-26','wechat_dm','external_source','personal:wechat',NULL,'source:wechat_dm','source://wc/1','[Morgan] 微信私聊实录 (2026-12-26, 1条)','Morgan: 晚饭吃什么',{two_hours_ago},'private_self','note','canonical','source','sha-wc1'),
                   ('plugin:feishu-user-im:chat_grp_work:m1','feishu_chat','external_source','work:project:beta',NULL,'source:feishu_chat','source://fs/1','[Beta Ops] Casey: @Alex 确认发布时间','Casey: @Alex 确认发布时间',{one_hour_ago},'standard','note','canonical','source','sha-fs1');
                 INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                   (1,'plugin:wechat-local:wechat_dm:hash_priv:2026-12-26','personal:wechat',NULL,0,'WC','- 会话：Morgan\n- 分层：dm\n\n## 对话实录\n\n- `18:00` · **Morgan**: 晚饭吃什么',16),
                   (2,'plugin:feishu-user-im:chat_grp_work:m1','work:project:beta',NULL,0,'FS','Chat: Beta Ops (chat_grp_work)\nType: group\nSender: Casey (usr_casey_cli)\nMessage-ID: m1\n\n@Alex 确认发布时间',16);"
            ))?;
            Ok(())
        })
        .unwrap();
    drop(store);

    // 1. work_only fails closed without 0600 scope-policy.json
    let fail_closed = Command::new(ut_bin())
        .args([
            "kb",
            "pending",
            "--scope",
            "work_only",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!fail_closed.status.success());

    let pol_path = home.join("scope-policy.json");
    std::fs::write(&pol_path, r#"{"version":1,"work_only":{}}"#).unwrap();
    std::fs::set_permissions(&pol_path, std::fs::Permissions::from_mode(0o600)).unwrap();

    // 2. Owner sees both private DM (high) and work group (normal)
    let owner_out = Command::new(ut_bin())
        .args([
            "kb",
            "pending",
            "--scope",
            "owner",
            "--min-age-mins",
            "30",
            "--limit",
            "10",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        owner_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&owner_out.stderr)
    );
    let owner_json: Value = serde_json::from_slice(&owner_out.stdout).unwrap();
    assert_eq!(owner_json["total_pending"], 2);
    assert_eq!(owner_json["items"][0]["source_kind"], "wechat_dm");
    assert_eq!(owner_json["items"][0]["priority"], "high");
    assert_eq!(owner_json["items"][1]["source_kind"], "feishu_chat");
    assert_eq!(owner_json["items"][1]["priority"], "normal");

    // 3. WorkOnly physically excludes private wechat_dm and only returns work group
    let work_out = Command::new(ut_bin())
        .args([
            "kb",
            "pending",
            "--scope",
            "work_only",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        work_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&work_out.stderr)
    );
    let work_str = String::from_utf8_lossy(&work_out.stdout);
    assert!(!work_str.contains("wechat_dm"));
    assert!(!work_str.contains("Morgan"));
    assert!(!work_str.contains("晚饭吃什么"));
    let work_json: Value = serde_json::from_slice(&work_out.stdout).unwrap();
    assert_eq!(work_json["items"].as_array().unwrap().len(), 1);
    assert_eq!(work_json["items"][0]["conversation_title"], "Beta Ops");

    // 4. Decision CLI optimistic lock: create v1 -> update with --expected-version 1 -> v2 -> stale v1 fails
    let rec1 = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "record",
            "--key",
            "dec:cli:optlock",
            "--topic",
            "CLI Lock Policy",
            "--decision-text",
            "Use version 1 release window",
            "--visibility",
            "work",
            "--domain",
            "work",
            "--expected-version",
            "0",
            "--confirm",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        rec1.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&rec1.stderr)
    );
    let rec1_json: Value = serde_json::from_slice(&rec1.stdout).unwrap();
    assert_eq!(rec1_json["version"], 1);

    let rec2 = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "record",
            "--key",
            "dec:cli:optlock",
            "--topic",
            "CLI Lock Policy",
            "--decision-text",
            "Use version 2 release window after review",
            "--visibility",
            "work",
            "--domain",
            "work",
            "--expected-version",
            "1",
            "--confirm",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        rec2.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&rec2.stderr)
    );
    let rec2_json: Value = serde_json::from_slice(&rec2.stdout).unwrap();
    assert_eq!(rec2_json["status"], "updated");
    assert_eq!(rec2_json["version"], 2);

    let rec_conflict = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "record",
            "--key",
            "dec:cli:optlock",
            "--topic",
            "CLI Lock Policy",
            "--decision-text",
            "Conflicting stale overwrite attempt",
            "--visibility",
            "work",
            "--domain",
            "work",
            "--expected-version",
            "1",
            "--confirm",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!rec_conflict.status.success());
    let conflict_err = String::from_utf8_lossy(&rec_conflict.stderr);
    assert!(
        conflict_err.contains("version conflict"),
        "stderr={conflict_err}"
    );

    // 5. Recall CLI exposes current version == 2
    let recall_out = Command::new(ut_bin())
        .args([
            "kb",
            "decision",
            "recall",
            "--query",
            "CLI Lock Policy",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(recall_out.status.success());
    let recall_arr: Value = serde_json::from_slice(&recall_out.stdout).unwrap();
    assert_eq!(recall_arr.as_array().unwrap().len(), 1);
    assert_eq!(recall_arr[0]["version"], 2);
}
