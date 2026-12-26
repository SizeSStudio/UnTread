//! End-to-end integration tests for Issue #538:
//! - Work-domain people roster & staffing snapshot ingestion (fail-closed)
//! - Zero privacy leakage between `work` staffing and `agent-home/self/people.yaml`
//! - `kb_people` structured filtering (`idle` / `overloaded` / `on_leave` / `tag` / `project` / `org`)
//! - `ut_context_pack` project-level staffing summary & anomaly alerts
//! - CLI (`ut kb staffing ...`, `ut kb people ...`) and `sources/plugin.rs` NDJSON pipeline

use std::process::Command;

use serde_json::json;
use tempfile::TempDir;
use ut_hub::kb::{KbScope, NativeKbBridge};
use ut_kb::{
    StaffingBookingInput, StaffingPersonInput, StaffingProjectInput, StaffingSnapshotPayload,
    Store, WorkRosterEntry, WorkRosterFile, apply_staffing_snapshot, apply_work_roster,
};

fn ut_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ut")
}

#[test]
fn people_staffing_privacy_boundary_mcp_router_and_context_pack() {
    let dir = TempDir::new().unwrap();
    let home = dir.path();
    let kb_db = home.join("ut-kb.sqlite");
    let store = Store::create(&kb_db).unwrap();

    // Seed baseline entities (including a placeholder person + target project).
    store
        .transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                   ('ent:person:alice','person','work:main','Alice Chen','协作者（本体骨架抽取）','[\"Alice\"]','2026-12-01'),
                   ('ent:person:bob','person','work:main','Bob Wu','协作者（来源：feishu）','[\"Bob\"]','2026-12-01'),
                   ('ent:proj:harbor','project','work:project:harbor','Harbor FMS','Port fleet dispatch','[\"PRJ26001\"]','2026-12-01');
                 INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,lifecycle) VALUES
                   ('art:doc:1','repo_doc','repo_doc','work:project:harbor','ent:proj:harbor','repo:harbor','file://harbor.md','Harbor FMS architecture','Harbor FMS delivery',1798200000,'standard','canonical');",
            )?;
            Ok(())
        })
        .unwrap();

    // Owner-only private profile with birth date & Bazi notes (MUST NEVER leak in WorkOnly).
    let private_people = home.join("agent-home").join("self").join("people.yaml");
    std::fs::create_dir_all(private_people.parent().unwrap()).unwrap();
    std::fs::write(
        &private_people,
        r#"
version: 1
people:
  ent:person:alice:
    name: "Alice Chen"
    birth_date: "1990-05-12"
    birth_time: "09:30"
    personality: "OWNER_SECRET_PERSONALITY_NOTE"
    taboos: "OWNER_SECRET_TABOO"
"#,
    )
    .unwrap();

    // Sync work roster + staffing snapshot.
    apply_work_roster(
        &store,
        &WorkRosterFile {
            version: 1,
            people: vec![
                WorkRosterEntry {
                    entity_id: Some("ent:person:alice".into()),
                    name: "Alice Chen".into(),
                    aliases: vec!["Alice".into()],
                    org: "Engineering".into(),
                    dept: "FMS".into(),
                    role_title: "Lead Engineer".into(),
                    employment_status: "active".into(),
                    leave_note: String::new(),
                    tags: vec!["Rust".into(), "FMS".into()],
                    in_pool: true,
                },
                WorkRosterEntry {
                    entity_id: None,
                    name: "Dave Offboarded".into(),
                    aliases: vec![],
                    org: "Engineering".into(),
                    dept: "Legacy".into(),
                    role_title: "Former PM".into(),
                    employment_status: "offboarded".into(),
                    leave_note: String::new(),
                    tags: vec![],
                    in_pool: false,
                },
            ],
        },
        "work-roster.yaml",
    )
    .unwrap();

    apply_staffing_snapshot(
        &store,
        &StaffingSnapshotPayload {
            source: "test-staffing".into(),
            snapshot_at: "2026-12-26T08:00:00Z".into(),
            week0: "2026-12-21".into(),
            raw_snapshot_sha256: "deadbeef".into(),
            warnings: vec![],
            people: vec![
                StaffingPersonInput {
                    name: "Alice Chen".into(),
                    tags: vec!["Rust".into(), "FMS".into()],
                    in_pool: true,
                    ..Default::default()
                },
                StaffingPersonInput {
                    name: "Bob Wu".into(),
                    tags: vec!["Arch".into()],
                    in_pool: true,
                    ..Default::default()
                },
            ],
            bookings: vec![
                StaffingBookingInput {
                    person: "Alice Chen".into(),
                    project: "Harbor FMS".into(),
                    project_code: Some("PRJ26001".into()),
                    start: "2026-12-21".into(),
                    end: "2027-01-24".into(),
                    weeks: Some(5),
                    pct: 80,
                    status: "confirmed".into(),
                    booker: Some("PM".into()),
                },
                StaffingBookingInput {
                    person: "Alice Chen".into(),
                    project: "Side Track".into(),
                    project_code: None,
                    start: "2026-12-21".into(),
                    end: "2027-01-03".into(),
                    weeks: Some(2),
                    pct: 50,
                    status: "pending".into(),
                    booker: Some("PM".into()),
                },
            ],
            projects: vec![StaffingProjectInput {
                name: "Harbor FMS".into(),
                code: Some("PRJ26001".into()),
                owner: Some("Dave Offboarded".into()),
                architect: Some("Bob Wu".into()),
                backup: Some("Alice Chen".into()),
                ..Default::default()
            }],
            posts: vec![],
        },
        None,
    )
    .unwrap();
    drop(store);

    let bridge = NativeKbBridge::new(&kb_db).with_home(home);

    // 1. WorkOnly scope sees staffing & work_profile, ZERO private_profile / birth leak.
    let work_over = bridge
        .call(KbScope::WorkOnly, "kb_people", &json!({"status": "overloaded"}))
        .unwrap();
    let work_serialized = work_over.to_string();
    assert!(!work_serialized.contains("OWNER_SECRET_PERSONALITY_NOTE"));
    assert!(!work_serialized.contains("1990-05-12"));
    assert!(!work_serialized.contains("private_profile"));
    let work_arr = work_over["data"].as_array().unwrap();
    assert_eq!(work_arr.len(), 1);
    assert_eq!(work_arr[0]["name"], "Alice Chen");
    assert_eq!(work_arr[0]["staffing"]["overloaded"], true);
    assert_eq!(work_arr[0]["work_profile"]["dept"], "FMS");

    // 2. Owner scope gets BOTH staffing AND owner-private profile.
    let owner_over = bridge
        .call(KbScope::Owner, "kb_people", &json!({"status": "overloaded"}))
        .unwrap();
    let owner_arr = owner_over["data"].as_array().unwrap();
    assert_eq!(owner_arr.len(), 1);
    assert_eq!(
        owner_arr[0]["private_profile"]["personality"],
        "OWNER_SECRET_PERSONALITY_NOTE"
    );
    assert_eq!(owner_arr[0]["staffing"]["overloaded"], true);

    // 3. Idle filter finds Bob Wu.
    let idle = bridge
        .call(KbScope::WorkOnly, "kb_people", &json!({"status": "idle"}))
        .unwrap();
    let idle_arr = idle["data"].as_array().unwrap();
    assert_eq!(idle_arr.len(), 1);
    assert_eq!(idle_arr[0]["name"], "Bob Wu");

    // 4. ut_context_pack on Harbor FMS returns staffing_summary + offboarded owner + overload alerts.
    let pack = bridge
        .call(
            KbScope::WorkOnly,
            "ut_context_pack",
            &json!({"topic": "Harbor FMS", "entity_id": "ent:proj:harbor"}),
        )
        .unwrap();
    let pack_str = pack.to_string();
    assert!(!pack_str.contains("OWNER_SECRET_PERSONALITY_NOTE"));
    let st = &pack["data"]["staffing_summary"];
    assert_eq!(st["project_name"], "Harbor FMS");
    assert_eq!(st["now_people"], 1);
    let alerts = st["alerts"].as_array().unwrap();
    assert!(alerts.iter().any(|a| a["code"] == "staffing_overloaded"));
    assert!(alerts.iter().any(|a| a["code"] == "staffing_offboarded_owner"));

    // 5. CLI subcommands (`ut kb staffing status`, `ut kb people --status idle`, `--help`) work.
    for sub in [
        &["kb", "people", "--help"][..],
        &["kb", "staffing", "--help"][..],
        &["kb", "staffing", "status", "--help"][..],
        &["kb", "staffing", "import", "--help"][..],
        &["kb", "staffing", "sync-roster", "--help"][..],
    ] {
        let out = Command::new(ut_bin()).args(sub).output().unwrap();
        assert!(out.status.success(), "help failed for {sub:?}");
    }

    // 5a. WorkOnly CLI strictly fails closed without a 0600 scope-policy.json.
    let cli_fail_closed = Command::new(ut_bin())
        .args([
            "kb",
            "people",
            "--status",
            "idle",
            "--scope",
            "work_only",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!cli_fail_closed.status.success());

    // 5b. Provision 0600 scope-policy.json -> WorkOnly CLI succeeds cleanly without private leaks.
    let policy_path = home.join("scope-policy.json");
    std::fs::write(
        &policy_path,
        r#"{"version":1,"work_only":{"banned_domains":["personal"],"banned_entity_ids":[],"offline_export_sentinels":["OWNER_SECRET"]}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&policy_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    let cli_people = Command::new(ut_bin())
        .args([
            "kb",
            "people",
            "--status",
            "idle",
            "--scope",
            "work_only",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        cli_people.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&cli_people.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&cli_people.stdout).unwrap();
    assert_eq!(parsed.as_array().unwrap().len(), 1);
    assert_eq!(parsed[0]["name"], "Bob Wu");

    // 5c. Staffing status CLI works cleanly.
    let cli_status = Command::new(ut_bin())
        .args([
            "kb",
            "staffing",
            "status",
            "--home",
            home.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(cli_status.status.success());
    let st_json: serde_json::Value = serde_json::from_slice(&cli_status.stdout).unwrap();
    assert_eq!(st_json["overloaded_this_week"], 1);
    assert_eq!(st_json["idle_this_week"], 1);
}
