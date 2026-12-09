//! End-to-end tests with `fake-acp` for:
//! - 12 §4.3 managed long-term rules sync (user-level files only, repo `git status` stays clean)
//! - 12 §4.7 progress tracking + context exhaustion rollover to a new ACP session (agy does not
//!   support real compaction) preserving rules, goal, done, next, and constraints.

mod common;

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use tempfile::TempDir;
use ut_node::acp::patch::{AgentKind, AgentPatch};
use ut_node::acp::session::{Lane, PermissionPolicy, SessionSpec};
use ut_node::progress::{
    ProgressRecord, RolloverConfig, RolloverOutcome, rollover_or_compact,
    rollover_or_compact_with_hook,
};
use ut_node::rules::{
    USER_RULE_TARGETS, build_session_persona, hash_rules_text, read_current_rules_hash,
    read_managed_rules_text, sync_managed_rules,
};
use ut_protocol::api::types::LaneId;
use ut_protocol::api::views::ProgressView;
use ut_protocol::node::{CommandOutcome, Injection, ManagedRules, SessionMode};

fn fake(kind: AgentKind, script: Value) -> AgentPatch {
    let mut p = AgentPatch::generic(env!("CARGO_BIN_EXE_fake-acp"), vec![]);
    p.kind = kind;
    p.set_env
        .push(("FAKE_ACP_SCRIPT".into(), script.to_string()));
    p
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git");
    assert!(out.status.success(), "git failed");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test]
async fn s4_3_rules_sync_only_touches_user_files_and_keeps_repo_git_status_clean() {
    common::run_bounded("s4_3_rules_sync_only_touches_user_files_and_keeps_repo_git_status_clean", async move {
    let tmp = TempDir::new().unwrap();
    let fake_home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&fake_home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();

    // Initialize a clean git repo.
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "tester"]);
    git(&repo, &["config", "user.email", "ut@localhost"]);
    std::fs::write(repo.join("README.md"), "# Demo\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "init"]);

    // Pre-existing user rule text must be preserved.
    let gemini_rules = fake_home.join(".gemini/GEMINI.md");
    std::fs::create_dir_all(gemini_rules.parent().unwrap()).unwrap();
    std::fs::write(&gemini_rules, "# Owner manual rule\nDo not delete me.\n").unwrap();

    let rules_text = "1. Overview first, then details.\n2. Open HTML in system browser.";
    let rules_hash = hash_rules_text(rules_text);
    let outcome = sync_managed_rules(
        &fake_home,
        &ManagedRules {
            hash: rules_hash.clone(),
            text: rules_text.into(),
        },
    );
    assert!(
        matches!(outcome, CommandOutcome::RulesSynced { ref files, .. } if files.len() == USER_RULE_TARGETS.len() && files.iter().all(|f| f.ok)),
        "{outcome:?}"
    );
    assert_eq!(
        read_current_rules_hash(&fake_home).as_deref(),
        Some(rules_hash.as_str())
    );
    let content = std::fs::read_to_string(&gemini_rules).unwrap();
    assert!(content.contains("Do not delete me."));
    assert!(content.contains("Overview first, then details."));

    // Run an agy session with session-level persona injection inside the git repo.
    let injection = Injection {
        system: "You are UnTread main agent.".into(),
        resume_context: None,
        progress: None,
    };
    let persona = build_session_persona(&injection, Some(rules_text), None);
    let patch = fake(AgentKind::Agy, json!({ "turns": [[ {"chunk": "ready"} ]] }));
    let mut lane = Lane::connect(patch, &repo).await.unwrap();
    lane.new_session(&SessionSpec {
        cwd: repo.clone(),
        mcp_servers: vec![],
        persona: Some(persona),
    })
    .await
    .unwrap();
    let meta_append = lane
        .session_info
        .pointer("/_meta/echo/meta/antigravity/systemPrompt/append")
        .and_then(Value::as_str)
        .unwrap();
    assert!(meta_append.contains("You are UnTread main agent."));
    assert!(meta_append.contains("Overview first, then details."));

    let out = lane.prompt("hi", PermissionPolicy::AutoAllowAlways).await;
    assert_eq!(out.text, "ready");
    lane.shutdown().await;

    // Repo must be 100% clean (no rules or persona files written into repo).
    assert_eq!(
        git(&repo, &["status", "--porcelain", "--untracked-files=all"]),
        ""
    );
}).await;
}

#[tokio::test]
async fn s4_7_agy_context_exhaustion_rolls_over_to_new_session_retaining_rules_and_progress() {
    common::run_bounded(
        "s4_7_agy_context_exhaustion_rolls_over_to_new_session_retaining_rules_and_progress",
        async move {
            let tmp = TempDir::new().unwrap();
            let fake_home = tmp.path().join("home");
            let work = tmp.path().join("work");
            std::fs::create_dir_all(&fake_home).unwrap();
            std::fs::create_dir_all(&work).unwrap();

            let rules_text = "Rule-A: Never use metaphors.";
            sync_managed_rules(
                &fake_home,
                &ManagedRules {
                    hash: hash_rules_text(rules_text),
                    text: rules_text.into(),
                },
            );
            let loaded_rules = read_managed_rules_text(&fake_home).unwrap();

            // First agy process simulates high context usage (920/1000 = 92% >= 85%) and rejects session/compact (-32601).
            let turn1_script = json!({
                "no_compact": true,
                "turns": [[
                    {"usage": {"used": 920, "size": 1000, "inputTokens": 900, "outputTokens": 20}},
                    {"chunk": "finished step 1"}
                ]]
            });
            // Fresh agy process after rollover gets a distinct session id and echoes its continuation prompt.
            let turn2_script = json!({
                "no_compact": true,
                "session_id_seq": true,
                "turns": [[ {"echo_prompt": true} ]]
            });

            let base_injection = Injection {
                system: "You are UnTread main agent.".into(),
                resume_context: None,
                progress: None,
            };
            let base_spec = SessionSpec {
                cwd: work.clone(),
                mcp_servers: vec![],
                persona: Some(build_session_persona(
                    &base_injection,
                    Some(&loaded_rules),
                    None,
                )),
            };

            let mut lane = Lane::connect(fake(AgentKind::Agy, turn1_script), &work)
                .await
                .unwrap();
            lane.new_session(&base_spec).await.unwrap();
            let out1 = lane
                .prompt("start shipping", PermissionPolicy::AutoAllowAlways)
                .await;
            assert_eq!(out1.text, "finished step 1");
            assert_eq!(lane.context_used, Some(920));
            assert_eq!(lane.context_size, Some(1000));

            // Agent updated progress via untread.progress_update during turn 1.
            let mut progress = ProgressRecord::new(
                LaneId("console:main".into()),
                "Deliver ut-node S1",
                "ACP + supervisor + seat done",
                "Wire /node/v1 relay link",
                "Zero unsafe, tests use fake-acp",
            );
            progress.apply_mcp_args(&json!({
                "done": "ACP + supervisor + seat + rules done"
            }));

            // Rollover detects 92% usage and agy's compact=false -> opens a brand-new session with full injection.
            let next_patch = fake(AgentKind::Agy, turn2_script);
            let outcome = rollover_or_compact(
                &mut lane,
                &base_injection,
                &base_spec,
                SessionMode::Widest,
                None,
                Some(&loaded_rules),
                Some(&progress),
                RolloverConfig::default(),
                out1.stop_reason.as_deref(),
                false,
                || next_patch.clone(),
            )
            .await
            .unwrap();

            match outcome {
                RolloverOutcome::RolledOverToNewSession {
                    injected_persona, ..
                } => {
                    assert!(injected_persona.contains("Rule-A: Never use metaphors."));
                    assert!(injected_persona.contains("Deliver ut-node S1"));
                    assert!(injected_persona.contains("Wire /node/v1 relay link"));
                    assert!(injected_persona.contains("Zero unsafe, tests use fake-acp"));
                }
                other => panic!("expected RolledOverToNewSession for agy: {other:?}"),
            }

            // Verify the new agy session actually received the re-injected persona in _meta.antigravity.systemPrompt.append!
            let new_meta_persona = lane
                .session_info
                .pointer("/_meta/echo/meta/antigravity/systemPrompt/append")
                .and_then(Value::as_str)
                .unwrap();
            assert!(new_meta_persona.contains("Deliver ut-node S1"));
            assert!(new_meta_persona.contains("Wire /node/v1 relay link"));
            assert!(new_meta_persona.contains("Rule-A: Never use metaphors."));

            // New session has clean context_used and can immediately continue working.
            assert_eq!(lane.context_used, None);
            let out2 = lane
                .prompt("continue next step", PermissionPolicy::AutoAllowAlways)
                .await;
            assert_eq!(out2.text, "continue next step");
            lane.shutdown().await;
        },
    )
    .await;
}

#[tokio::test]
async fn s4_7_max_tokens_forces_new_session_rollover_even_without_usage_update() {
    common::run_bounded(
        "s4_7_max_tokens_forces_new_session_rollover_even_without_usage_update",
        async move {
            let tmp = TempDir::new().unwrap();
            let patch1 = fake(
                AgentKind::Agy,
                json!({ "turns": [[ {"chunk": "cut off"}, {"stop": "max_tokens"} ]] }),
            );
            let patch2 = fake(
                AgentKind::Agy,
                json!({ "turns": [[ {"chunk": "continued cleanly"} ]] }),
            );
            let base_injection = Injection {
                system: "Main".into(),
                resume_context: None,
                progress: None,
            };
            let spec = SessionSpec {
                cwd: tmp.path().to_path_buf(),
                mcp_servers: vec![],
                persona: Some("Main".into()),
            };
            let mut lane = Lane::connect(patch1, tmp.path()).await.unwrap();
            lane.new_session(&spec).await.unwrap();
            let out1 = lane
                .prompt("write report", PermissionPolicy::AutoAllowAlways)
                .await;
            assert_eq!(out1.stop_reason.as_deref(), Some("max_tokens"));

            let progress = ProgressRecord::new(
                LaneId("th_1".into()),
                "Finish audit report",
                "Sections 1-2",
                "Write section 3",
                "Keep under 2 pages",
            );
            let res = rollover_or_compact(
                &mut lane,
                &base_injection,
                &spec,
                SessionMode::Widest,
                None,
                None,
                Some(&progress),
                RolloverConfig::default(),
                out1.stop_reason.as_deref(),
                false,
                || patch2.clone(),
            )
            .await
            .unwrap();
            assert!(matches!(
                res,
                RolloverOutcome::RolledOverToNewSession { .. }
            ));

            let out2 = lane
                .prompt("continue", PermissionPolicy::AutoAllowAlways)
                .await;
            assert_eq!(out2.text, "continued cleanly");
            lane.shutdown().await;
        },
    )
    .await;
}

#[tokio::test]
async fn s4_7_rollover_seeds_from_hub_injection_and_fires_handle_replacement_hook() {
    common::run_bounded(
        "s4_7_rollover_seeds_from_hub_injection_and_fires_handle_replacement_hook",
        async move {
            let tmp = TempDir::new().unwrap();
            let patch1 = fake(
                AgentKind::Agy,
                json!({ "turns": [[ {"usage": {"used": 950, "size": 1000}}, {"chunk": "done"} ]] }),
            );
            let patch2 = fake(
                AgentKind::Agy,
                json!({ "session_id_seq": true, "turns": [[ {"chunk": "ok"} ]] }),
            );
            let inj = Injection {
                system: "Main".into(),
                resume_context: None,
                progress: Some(ProgressView {
                    lane: LaneId("console:main".into()),
                    version: 2,
                    goal: "Seeded Goal".into(),
                    done: "Step 1".into(),
                    next: "Step 2".into(),
                    constraints: "None".into(),
                    updated_at: 1000,
                    updated_by: None,
                }),
            };
            let seeded = ProgressRecord::from_injection(LaneId("console:main".into()), &inj)
                .expect("seeded from hub injection");
            let spec = SessionSpec {
                cwd: tmp.path().to_path_buf(),
                mcp_servers: vec![],
                persona: Some("Main".into()),
            };
            let mut lane = Lane::connect(patch1, tmp.path()).await.unwrap();
            lane.new_session(&spec).await.unwrap();
            let _ = lane.prompt("go", PermissionPolicy::AutoAllowAlways).await;

            let mut replaced_sid = None;
            let res = rollover_or_compact_with_hook(
                &mut lane,
                &inj,
                &spec,
                SessionMode::Widest,
                None,
                None,
                Some(&seeded),
                RolloverConfig::default(),
                Some("end_turn"),
                false,
                || patch2.clone(),
                |new_lane| {
                    replaced_sid = Some(new_lane.session_id.clone());
                },
            )
            .await
            .unwrap();
            match res {
                RolloverOutcome::RolledOverToNewSession {
                    new_session_id,
                    injected_persona,
                    ..
                } => {
                    assert_eq!(replaced_sid.as_deref(), Some(new_session_id.as_str()));
                    assert!(injected_persona.contains("Seeded Goal"));
                }
                other => panic!("expected rollover: {other:?}"),
            }
            lane.shutdown().await;
        },
    )
    .await;
}

#[tokio::test]
async fn d23_readonly_rollover_preserves_audit_suffix_and_tolerates_non_enforced_mode() {
    common::run_bounded(
        "d23_readonly_rollover_preserves_audit_suffix_and_tolerates_non_enforced_mode",
        async move {
            let tmp = TempDir::new().unwrap();
            let ro1 = fake(
                AgentKind::Agy,
                json!({
                    "session_id_seq": true,
                    "no_compact": true,
                    "turns": [[
                        {"usage": {"used": 95000, "size": 100000}},
                        {"chunk": "review part 1"}
                    ]]
                }),
            )
            .for_read_only()
            .patch;
            let ro2 = fake(
                AgentKind::Agy,
                json!({
                    "session_id_seq": true,
                    "fail_set_mode": true,
                    "turns": [[{"chunk": "review part 2"}]]
                }),
            )
            .for_read_only()
            .patch;

            let inj = Injection {
                system: "You are D23 Reviewer.".into(),
                resume_context: Some("Read-only patrol".into()),
                progress: None,
            };
            let spec = SessionSpec {
                cwd: tmp.path().to_path_buf(),
                mcp_servers: vec![],
                persona: Some("You are D23 Reviewer.".into()),
            };
            let mut lane = Lane::connect(ro1, tmp.path()).await.unwrap();
            lane.new_session(&spec).await.unwrap();
            let _ = lane
                .prompt("check", PermissionPolicy::AutoAllowAlways)
                .await;

            let res = rollover_or_compact_with_hook(
                &mut lane,
                &inj,
                &spec,
                SessionMode::ReadOnly,
                None,
                Some("Rule-RO: Never touch files."),
                None,
                RolloverConfig::default(),
                Some("end_turn"),
                false,
                || ro2.clone(),
                |_| {},
            )
            .await
            .expect("D23 ReadOnlyAudit rollover must succeed even when set_mode is unsupported");

            match res {
                RolloverOutcome::RolledOverToNewSession {
                    injected_persona, ..
                } => {
                    assert!(
                        injected_persona.contains("[Read-only role (D23)]"),
                        "rollover must keep D23 read-only suffix: {injected_persona}"
                    );
                    let echoed = lane
                        .session_info
                        .pointer("/_meta/echo/meta/antigravity/systemPrompt/append")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    assert!(
                        echoed.contains("[Read-only role (D23)]"),
                        "new rolled-over session must receive D23 suffix: {echoed}"
                    );
                }
                other => panic!("expected rollover: {other:?}"),
            }
            lane.shutdown().await;
        },
    )
    .await;
}
