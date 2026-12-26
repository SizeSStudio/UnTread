//! Integration tests for `ut kb view` (read-only static HTML dashboard + single-project ontology
//! drilldown + strict `WorkOnly` fail-closed privacy isolation).

use std::process::Command;

use tempfile::TempDir;
use ut_kb::{
    DecisionInput, StaffingBookingInput, StaffingPersonInput, StaffingProjectInput,
    StaffingSnapshotPayload, Store, WorkRosterEntry, WorkRosterFile, apply_staffing_snapshot,
    apply_work_roster, record_decision_direct,
};

fn ut_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ut")
}

#[test]
fn ut_kb_view_generates_dashboard_and_project_ontology_with_strict_work_only_isolation() {
    let dir = TempDir::new().unwrap();
    let home = dir.path();
    let kb_db = home.join("ut-kb.sqlite");
    let store = Store::create(&kb_db).unwrap();

    store
        .transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                   ('ent:person:alice','person','work:main','Alice Chen','协作者（本体骨架抽取）','[\"Alice\"]','2026-12-01'),
                   ('ent:proj:harbor','project','work:project:harbor','Harbor FMS','Port fleet dispatch','[\"PRJ26001\"]','2026-12-01');
                 INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,lifecycle) VALUES
                   ('art:doc:1','repo_doc','repo_doc','work:project:harbor','ent:proj:harbor','repo:harbor','file://harbor.md','Harbor FMS spec','Harbor FMS spec',1798200000,'standard','canonical');
                 INSERT INTO relations(src,dst,rel,weight,confidence,evidence_artifact,evidence_quote,meta_json,first_seen,last_seen) VALUES
                   ('ent:person:alice','ent:proj:harbor','participates_in',1.0,'observed','art:doc:1','Alice leads Harbor','{\"visibility\":\"standard\"}','2026-12-01','2026-12-20');",
            )?;
            Ok(())
        })
        .unwrap();

    // Private owner-only people.yaml (MUST NOT appear in work_only output).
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
    personality: "OWNER_SECRET_NOTE_VIEW"
"#,
    )
    .unwrap();

    apply_work_roster(
        &store,
        &WorkRosterFile {
            version: 1,
            people: vec![WorkRosterEntry {
                entity_id: Some("ent:person:alice".into()),
                name: "Alice Chen".into(),
                aliases: vec!["Alice".into()],
                org: "Engineering".into(),
                dept: "FMS".into(),
                role_title: "Lead".into(),
                employment_status: "active".into(),
                leave_note: String::new(),
                tags: vec!["Rust".into()],
                in_pool: true,
            }],
        },
        "roster",
    )
    .unwrap();

    apply_staffing_snapshot(
        &store,
        &StaffingSnapshotPayload {
            source: "test-board".into(),
            snapshot_at: "2026-12-26T08:00:00Z".into(),
            week0: "2026-12-21".into(),
            raw_snapshot_sha256: "deadbeef".into(),
            warnings: vec![],
            people: vec![StaffingPersonInput {
                name: "Alice Chen".into(),
                tags: vec!["Rust".into()],
                in_pool: true,
                ..Default::default()
            }],
            bookings: vec![StaffingBookingInput {
                person: "Alice Chen".into(),
                project: "Harbor FMS".into(),
                project_code: Some("PRJ26001".into()),
                start: "2026-12-21".into(),
                end: "2027-01-10".into(),
                weeks: Some(3),
                pct: 120,
                status: "confirmed".into(),
                booker: Some("PM".into()),
            }],
            projects: vec![StaffingProjectInput {
                name: "Harbor FMS".into(),
                code: Some("PRJ26001".into()),
                architect: Some("Alice Chen".into()),
                ..Default::default()
            }],
            posts: vec![],
        },
        None,
    )
    .unwrap();
    drop(store);

    // Record one work decision and one private decision.
    let cfg = ut_kb::UtRuntimeConfig::default();
    let default_policy = ut_kb::ScopePolicy::default();
    record_decision_direct(
        home,
        None,
        &default_policy,
        &cfg,
        &DecisionInput {
            decision_key: Some("dec_work_harbor".into()),
            topic: "Harbor deployment boundary".into(),
            domain: Some("work:project:harbor".into()),
            entity_id: Some("ent:proj:harbor".into()),
            visibility: "work".into(),
            kind: Some("decision".into()),
            context_summary: Some("Work context".into()),
            decision_text: "Deploy FMS on-prem".into(),
            rationale: Some("Data sovereignty".into()),
            expected_outcome: Some("Zero cloud dependency".into()),
            confidence: Some(0.9),
            revisit_at: Some("2026-12-30".into()),
            source_agent: Some("owner".into()),
            source_artifact: None,
            source_ref: None,
            supersedes_key: None,
            expected_version: None,
        },
        true,
    )
    .unwrap();
    record_decision_direct(
        home,
        None,
        &default_policy,
        &cfg,
        &DecisionInput {
            decision_key: Some("dec_private_only".into()),
            topic: "PRIVATE_DECISION_TOPIC".into(),
            domain: Some("personal".into()),
            entity_id: None,
            visibility: "private".into(),
            kind: Some("decision".into()),
            context_summary: Some("Private".into()),
            decision_text: "PRIVATE_DECISION_SECRET".into(),
            rationale: None,
            expected_outcome: None,
            confidence: Some(0.8),
            revisit_at: None,
            source_agent: Some("owner".into()),
            source_artifact: None,
            source_ref: None,
            supersedes_key: None,
            expected_version: None,
        },
        true,
    )
    .unwrap();

    // 1. --help works without touching disk.
    let help = Command::new(ut_bin())
        .args(["kb", "view", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success());

    // 2. Owner mode renders index.html + projects/harbor.html with both work & owner data.
    let owner_out = home.join("views-owner");
    let out = Command::new(ut_bin())
        .args([
            "kb",
            "view",
            "--home",
            home.to_str().unwrap(),
            "--out",
            owner_out.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rep["people_count"], 1);
    assert_eq!(rep["project_pages_rendered"], 1);
    assert_eq!(rep["decisions_count"], 2);
    let owner_index = std::fs::read_to_string(owner_out.join("index.html")).unwrap();
    assert!(owner_index.contains("Harbor FMS"));
    assert!(owner_index.contains("projects/harbor.html"));
    assert!(owner_index.contains("OWNER_SECRET_NOTE_VIEW"));
    let proj_html = std::fs::read_to_string(owner_out.join("projects/harbor.html")).unwrap();
    assert!(proj_html.contains("返回 UnTread 只读总览"));

    // 3. WorkOnly without 0600 scope-policy.json fails closed.
    let work_out = home.join("views-work");
    let fail = Command::new(ut_bin())
        .args([
            "kb",
            "view",
            "--home",
            home.to_str().unwrap(),
            "--out",
            work_out.to_str().unwrap(),
            "--scope",
            "work_only",
        ])
        .output()
        .unwrap();
    assert!(!fail.status.success());

    // 4. WorkOnly with 0600 scope-policy.json succeeds and leaks ZERO owner-private content.
    let policy_path = home.join("scope-policy.json");
    std::fs::write(
        &policy_path,
        r#"{"version":1,"work_only":{"banned_domains":["personal"],"banned_entity_ids":[],"offline_export_sentinels":["OWNER_SECRET","PRIVATE_DECISION"]}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&policy_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let work_ok = Command::new(ut_bin())
        .args([
            "kb",
            "view",
            "--home",
            home.to_str().unwrap(),
            "--out",
            work_out.to_str().unwrap(),
            "--scope",
            "work_only",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        work_ok.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&work_ok.stderr)
    );
    let work_index = std::fs::read_to_string(work_out.join("index.html")).unwrap();
    assert!(work_index.contains("Harbor FMS"));
    assert!(work_index.contains("Harbor deployment boundary"));
    assert!(!work_index.contains("OWNER_SECRET_NOTE_VIEW"));
    assert!(!work_index.contains("1990-05-12"));
    assert!(!work_index.contains("PRIVATE_DECISION_SECRET"));
    let work_proj = std::fs::read_to_string(work_out.join("projects/harbor.html")).unwrap();
    assert!(!work_proj.contains("OWNER_SECRET_NOTE_VIEW"));

    // 5. Single-project drilldown CLI (`--project harbor --out single.html`).
    let single_path = home.join("single.html");
    let single = Command::new(ut_bin())
        .args([
            "kb",
            "view",
            "--home",
            home.to_str().unwrap(),
            "--project",
            "harbor",
            "--out",
            single_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        single.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&single.stderr)
    );
    assert!(single_path.is_file());
}
