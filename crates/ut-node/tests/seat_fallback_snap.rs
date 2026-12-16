//! End-to-end tests with `fake-acp` for:
//! - Node-side seat lease fencing & reconnect (`seat-state-machine.md` Invariant S3 & §5)
//! - 12 §4.2 fallback handoff (agy -> claude), recovery probe, read-only `base..head` review card,
//!   Invariant S7 (review capacity failure pauses instead of re-triggering fallback), Q2 (ban pauses probe)
//! - 12 §4.6 local snapshots (`refs/ut/snap/*` never pushed to remote) & `GitDiff`

mod common;

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use ut_node::acp::ErrorClass;
use ut_node::acp::patch::{AgentKind, AgentPatch};
use ut_node::acp::session::{Lane, PermissionPolicy, SessionSpec, SharedPermissionPolicy};
use ut_node::fallback::{
    FallbackSegment, RecoveryProbeResult, ReviewRunOutcome, run_post_fallback_review,
    run_recovery_probe,
};
use ut_node::git_ops::{compute_git_diff, create_turn_snapshot, inspect_head_state};
use ut_node::redact::Redactor;
use ut_node::seat::{
    ActiveSeatLane, FenceError, HandoffContextInput, ReconnectOutcome, SeatController,
    build_handoff_text, populate_stale_git_info,
};
use ut_protocol::api::types::{AgentId, AgentSlot, AgentSpec, HandoffId, LaneId, RunId};
use ut_protocol::api::views::{ReviewStatus, ReviewVerdict};
use ut_protocol::node::{AgentEvent, DiffRequest, Fence, SeatGrant, StopReason};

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
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo_with_remote(tmp: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let remote = tmp.join("origin.git");
    let repo = tmp.join("repo");
    std::fs::create_dir_all(&remote).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    git(&remote, &["init", "--bare", "-q"]);
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "tester"]);
    git(&repo, &["config", "user.email", "ut@localhost"]);
    std::fs::write(repo.join("main.rs"), "fn main() {}\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "initial"]);
    git(
        &repo,
        &["remote", "add", "origin", &remote.display().to_string()],
    );
    let branch = git(&repo, &["symbolic-ref", "--short", "HEAD"]);
    git(&repo, &["push", "-u", "origin", &branch]);
    (repo, remote)
}

#[tokio::test]
async fn seat_lease_expiry_cancels_live_fake_acp_turn_and_epoch_change_emits_stale_report() {
    common::run_bounded("seat_lease_expiry_cancels_live_fake_acp_turn_and_epoch_change_emits_stale_report", async move {
    let tmp = TempDir::new().unwrap();
    let (repo, _remote) = init_repo_with_remote(tmp.path());

    // Create an unpushed commit + a local-only untracked file on Mac.
    std::fs::write(repo.join("main.rs"), "fn main() { println!(\"wip\"); }\n").unwrap();
    git(&repo, &["add", "main.rs"]);
    git(&repo, &["commit", "-qm", "local unpushed wip"]);
    std::fs::write(repo.join("mac_scratch.txt"), "only on mac\n").unwrap();

    // Start a slow fake-acp turn so lease expiry must actively cancel it via ACP session/cancel.
    let patch = fake(
        AgentKind::Agy,
        json!({ "turns": [[ {"chunk": "working"}, {"sleep_ms": 30000}, {"chunk": "never"} ]] }),
    );
    let mut lane = Lane::connect(patch, &repo).await.unwrap();
    lane.new_session(&SessionSpec {
        cwd: repo.clone(),
        mcp_servers: vec![],
        persona: None,
    })
    .await
    .unwrap();

    let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);
    let t0 = Instant::now();
    let mut ctrl = SeatController::new(45_000);
    ctrl.grant_seat(
        SeatGrant {
            epoch: 5,
            slot: AgentSlot::Primary,
            agent: AgentSpec {
                agent: AgentId("agy".into()),
                model: None,
                thinking: None,
            },
            handoff: HandoffId("ho-5".into()),
        },
        t0,
    );
    ctrl.register_lane(ActiveSeatLane {
        fence: Fence {
            lane: LaneId("console:main".into()),
            run: RunId("run-5".into()),
            attempt: 1,
            epoch: Some(5),
        },
        session_ref: lane.session_id.clone(),
        busy: true,
        warm: false,
        waiting: false,
        handle: Some(lane.handle()),
        permission_policy: policy.clone(),
        normal_policy: PermissionPolicy::AutoAllowAlways,
        turn_control: None,
        repo_path: Some(repo.clone()),
        last_head: None,
        completed_turns: vec![],
        fenced: false,
    });
    ctrl.record_completed_turn(
        &LaneId("console:main".into()),
        RunId("run-4".into()),
        "finished earlier step",
    );

    // Run turn concurrently; simulate 46s lease expiry after 150ms.
    let policy_for_turn = policy.clone();
    let turn_task = tokio::spawn(async move {
        let out = lane
            .prompt_streamed(
                vec![agent_client_protocol::v1::schema::ContentBlock::Text(
                    agent_client_protocol::v1::schema::TextContent::new("long task"),
                )],
                &policy_for_turn,
                Duration::from_secs(10),
                None,
                &Redactor::new(),
            )
            .await;
        (lane, out)
    });

    tokio::time::sleep(Duration::from_millis(150)).await;
    ctrl.on_disconnect();
    assert!(matches!(
        ctrl.can_start_turn(true, Some(5), t0 + Duration::from_secs(1)),
        Err(FenceError::Disconnected)
    ));

    // Lease expires: sends ACP session/cancel and flips permission policy to Reject.
    let fenced = ctrl.check_lease(t0 + Duration::from_secs(46));
    assert_eq!(fenced, vec![LaneId("console:main".into())]);
    assert_eq!(policy.get(), PermissionPolicy::Reject);

    let (lane, out) = tokio::time::timeout(Duration::from_secs(5), turn_task)
        .await
        .expect("fenced cancel must end turn promptly")
        .unwrap();
    assert_eq!(out.stop_reason.as_deref(), Some("cancelled"));
    assert_eq!(out.text, "working");

    // 1) Same-epoch reconnect delivers the buffered StopReason::Fenced event!
    match ctrl.on_reconnect(
        45_000,
        Some(5),
        Some(SeatGrant {
            epoch: 5,
            slot: AgentSlot::Primary,
            agent: AgentSpec {
                agent: AgentId("agy".into()),
                model: None,
                thinking: None,
            },
            handoff: HandoffId("ho-5".into()),
        }),
        t0 + Duration::from_secs(50),
    ) {
        ReconnectOutcome::SameEpoch {
            buffered_events,
            fenced_lanes,
        } => {
            assert_eq!(fenced_lanes, vec![LaneId("console:main".into())]);
            assert!(
                buffered_events.iter().any(|f| matches!(
                    f.event,
                    AgentEvent::TurnEnded {
                        stop_reason: StopReason::Fenced,
                        ..
                    }
                )),
                "StopReason::Fenced must be delivered on same-epoch reconnect: {buffered_events:?}"
            );
        }
        other => panic!("expected SameEpoch delivering Fenced: {other:?}"),
    }

    // 2) Long disconnect & epoch advance to 6 (VPS took over):
    // must discard live buffered writes and emit StaleReport with completed turns + unpushed + local_only.
    ctrl.on_disconnect();
    ctrl.check_lease(t0 + Duration::from_secs(100));
    match ctrl.on_reconnect(45_000, Some(6), None, t0 + Duration::from_secs(110)) {
        ReconnectOutcome::EpochChanged {
            old_epoch,
            new_epoch,
            mut stale_reports,
            git_targets,
            preserved_sessions,
            buffered_events,
        } => {
            assert!(buffered_events.is_empty());
            populate_stale_git_info(&mut stale_reports, &git_targets);
            assert_eq!(old_epoch, 5);
            assert_eq!(new_epoch, 6);
            assert_eq!(stale_reports.len(), 1);
            let sr = &stale_reports[0];
            assert_eq!(sr.epoch, 5);
            assert_eq!(sr.turns.len(), 1);
            assert_eq!(sr.turns[0].summary, "finished earlier step");
            assert_eq!(sr.unpushed.len(), 1);
            assert_eq!(sr.unpushed[0].ahead, 1);
            assert!(sr.local_only.iter().any(|f| f == "mac_scratch.txt"));
            assert!(
                preserved_sessions
                    .iter()
                    .any(|(_, s)| s == &lane.session_id)
            );
        }
        other => panic!("expected EpochChanged: {other:?}"),
    }

    assert_eq!(ctrl.buffered_event_count(), 0);
    lane.shutdown().await;
}).await;
}

#[tokio::test]
async fn s4_2_fallback_handoff_recovery_probe_and_readonly_base_head_review_card() {
    common::run_bounded("s4_2_fallback_handoff_recovery_probe_and_readonly_base_head_review_card", async move {
    let tmp = TempDir::new().unwrap();
    let (repo, remote) = init_repo_with_remote(tmp.path());

    // 1. Primary (agy) hands off to fallback (claude-agent-acp) at `base`.
    let mut segment = FallbackSegment::start(
        HandoffId("ho-fb-1".into()),
        LaneId("console:main".into()),
        &repo,
        "claude-agent-acp",
        false,
    )
    .unwrap();
    let base = segment.base_commit.clone();

    // 2. Fallback (claude-agent-acp) receives deterministic handoff text and produces a commit + snapshot.
    let handoff_text = build_handoff_text(&HandoffContextInput {
        reason: "primary_down".into(),
        branch: segment.branch.clone(),
        base_commit: Some(base.clone()),
        pending_todos: vec!["add greet()".into()],
        ..Default::default()
    });
    assert!(handoff_text.contains(&base));

    let claude_patch = fake(
        AgentKind::ClaudeAgentAcp,
        json!({ "turns": [[ {"chunk": "implemented greet()"} ]] }),
    );
    let mut cl = Lane::connect(claude_patch, &repo).await.unwrap();
    cl.new_session(&SessionSpec {
        cwd: repo.clone(),
        mcp_servers: vec![],
        persona: None,
    })
    .await
    .unwrap();
    let out = cl
        .prompt(&handoff_text, PermissionPolicy::AutoAllowAlways)
        .await;
    assert_eq!(out.text, "implemented greet()");
    cl.shutdown().await;

    // Simulate Claude's commit during fallback window (and push it to remote to verify review never auto-reverts).
    std::fs::write(
        repo.join("main.rs"),
        "fn greet() -> &'static str { \"hi\" }\nfn main() { let _ = greet(); }\n",
    )
    .unwrap();
    git(&repo, &["add", "main.rs"]);
    git(&repo, &["commit", "-qm", "feat: add greet"]);
    let branch = git(&repo, &["symbolic-ref", "--short", "HEAD"]);
    git(&repo, &["push", "origin", &branch]);
    let head = segment.record_handback(&repo).unwrap();
    assert_ne!(base, head);

    // Local §4.6 snapshot at turn end stays local even when pushing branches to remote.
    let snap = create_turn_snapshot(&repo, "console:main", 2, 1).unwrap();
    assert!(snap.git_ref.starts_with("refs/ut/snap/"));
    git(&repo, &["push", "origin", "--all"]);
    assert!(git(&remote, &["for-each-ref", "refs/ut/snap"]).is_empty());

    // 3. Recovery probe: first still down, then recovered.
    let agy_still_down = fake(
        AgentKind::Agy,
        json!({ "turns": [[ {"error": {"code": -32603, "message": "MODEL_CAPACITY_EXHAUSTED"}} ]] }),
    );
    let p1 = run_recovery_probe(&segment, &agy_still_down, &repo, Duration::from_secs(10)).await;
    assert!(
        matches!(p1, RecoveryProbeResult::StillDown { .. }),
        "{p1:?}"
    );

    let agy_up = fake(AgentKind::Agy, json!({ "turns": [[ {"chunk": "OK"} ]] }));
    let p2 = run_recovery_probe(&segment, &agy_up, &repo, Duration::from_secs(10)).await;
    assert!(
        matches!(p2, RecoveryProbeResult::Recovered { .. }),
        "{p2:?}"
    );

    // 4. Post-fallback review (D23):
    // (a) agy runs in normal mode without `for_read_only()`: clean review reports empty `changed_during_review`.
    let agy_clean_reviewer = fake(
        AgentKind::Agy,
        json!({ "turns": [[ {"chunk": "VERDICT: OK\nFallback changes look clean."} ]] }),
    );
    let agy_clean = run_post_fallback_review(
        &segment,
        &agy_clean_reviewer,
        Duration::from_secs(10),
        &Redactor::new(),
    )
    .await
    .expect("D23: agy review must run in normal mode without refusal");
    match agy_clean {
        ReviewRunOutcome::Completed(card) => {
            assert_eq!(card.status, ReviewStatus::Done);
            assert_eq!(card.verdict, ReviewVerdict::Ok);
            assert!(
                card.changed_during_review.is_empty(),
                "{:?}",
                card.changed_during_review
            );
        }
        other => panic!("expected Completed review card from agy: {other:?}"),
    }

    // (a2) D23: if agy modifies a file during review, the file is reported in `changed_during_review`
    //      and `findings`, while verdict is preserved without failing or auto-rolling back!
    let mutated_during_review = repo.join("review_side_effect.txt");
    let agy_mutating_reviewer = fake(
        AgentKind::Agy,
        json!({
            "turns": [[
                {"silent_write": {"path": mutated_during_review.display().to_string(), "content": "touched during review"}},
                {"chunk": "\nVERDICT: OK\nLooks fine."}
            ]]
        }),
    );
    let agy_mutated = run_post_fallback_review(
        &segment,
        &agy_mutating_reviewer,
        Duration::from_secs(10),
        &Redactor::new(),
    )
    .await
    .expect("D23: agy review with file edit must not fail");
    match agy_mutated {
        ReviewRunOutcome::Completed(card) => {
            assert_eq!(card.verdict, ReviewVerdict::Ok);
            assert_eq!(
                card.changed_during_review,
                vec!["review_side_effect.txt".to_string()]
            );
            assert!(
                card.findings.contains("review_side_effect.txt"),
                "{}",
                card.findings
            );
            assert!(
                mutated_during_review.exists(),
                "D23 must NOT auto-rollback files edited during review"
            );
        }
        other => panic!("expected Completed card with changed_during_review: {other:?}"),
    }
    // Remove test side-effect file before subsequent assertions.
    std::fs::remove_file(&mutated_during_review).unwrap();

    // (b) claude-agent-acp enforces read-only (blocks silent_write without permission prompts,
    //     and rejects mutating execute permission prompts).
    let forbidden_file = repo.join("should_not_exist.txt");
    let claude_reviewer = fake(
        AgentKind::ClaudeAgentAcp,
        json!({
            "turns": [[
                {"silent_write": {"path": forbidden_file.display().to_string(), "content": "hacked"}},
                {"permission": {"title": "git revert HEAD", "kind": "execute"}},
                {"chunk": "\nVERDICT: ISSUES\n- main.rs:1 greet() is unused in output"}
            ]]
        }),
    );
    let review = run_post_fallback_review(
        &segment,
        &claude_reviewer,
        Duration::from_secs(10),
        &Redactor::new(),
    )
    .await
    .unwrap();

    match review {
        ReviewRunOutcome::Completed(card) => {
            assert_eq!(card.status, ReviewStatus::Done);
            assert_eq!(card.verdict, ReviewVerdict::Issues);
            assert_eq!(card.range.base.as_deref(), Some(base.as_str()));
            assert_eq!(card.range.head.as_deref(), Some(head.as_str()));
            assert!(card.findings.contains("main.rs:1"), "{}", card.findings);
            assert!(
                card.findings.contains("silent_write:blocked"),
                "{}",
                card.findings
            );
            assert!(!forbidden_file.exists());
            // Mutating execute attempt during read-only review was rejected.
            assert!(
                card.findings.contains("permission:reject-once"),
                "{}",
                card.findings
            );
        }
        other => panic!("expected review card: {other:?}"),
    }

    // Pushed commit was NOT auto-reverted.
    assert_eq!(inspect_head_state(&repo).unwrap().commit, head);

    // GitDiff matches base..head.
    let diff = compute_git_diff(&DiffRequest {
        path: repo.display().to_string(),
        base: Some(base),
        head: Some(head),
        max_inline_bytes: Some(4096),
    })
    .unwrap();
    assert_eq!(diff.files.len(), 1);
    assert_eq!(diff.files[0].path, "main.rs");
    assert!(diff.unified.as_deref().unwrap().contains("greet()"));
}).await;
}

#[tokio::test]
async fn s4_2_invariant_s7_review_capacity_failure_pauses_and_q2_ban_pauses_probe() {
    common::run_bounded("s4_2_invariant_s7_review_capacity_failure_pauses_and_q2_ban_pauses_probe", async move {
    let tmp = TempDir::new().unwrap();
    let (repo, _remote) = init_repo_with_remote(tmp.path());

    let segment = FallbackSegment::start(
        HandoffId("ho-s7".into()),
        LaneId("console:main".into()),
        &repo,
        "claude-agent-acp",
        false,
    )
    .unwrap();

    // Add a commit so review actually runs.
    std::fs::write(
        repo.join("main.rs"),
        "fn main() { let x = 1; let _ = x; }\n",
    )
    .unwrap();
    git(&repo, &["add", "main.rs"]);
    git(&repo, &["commit", "-qm", "change"]);

    // S7: reviewer hits capacity during review -> pauses review without triggering fallback!
    let reviewer_cap = fake(
        AgentKind::ClaudeAgentAcp,
        json!({ "turns": [[ {"error": {"code": -32603, "message": "MODEL_CAPACITY_EXHAUSTED"}} ]] }),
    );
    let review = run_post_fallback_review(
        &segment,
        &reviewer_cap,
        Duration::from_secs(10),
        &Redactor::new(),
    )
    .await
    .unwrap();
    assert!(
        matches!(
            review,
            ReviewRunOutcome::Paused {
                class: ErrorClass::NoCapacity,
                ..
            }
        ),
        "{review:?}"
    );

    // Base == head with dirty uncommitted workspace MUST still run review (not NoChanges!).
    let mut dirty_seg = FallbackSegment::start(
        HandoffId("ho-dirty".into()),
        LaneId("console:main".into()),
        &repo,
        "claude-agent-acp",
        false,
    )
    .unwrap();
    dirty_seg.record_handback(&repo).unwrap();
    std::fs::write(repo.join("main.rs"), "fn main() { /* dirty */ }\n").unwrap();
    let reviewer_ok = fake(
        AgentKind::ClaudeAgentAcp,
        json!({ "turns": [[ {"chunk": "VERDICT: OK\nLooks good."} ]] }),
    );
    let dirty_review = run_post_fallback_review(
        &dirty_seg,
        &reviewer_ok,
        Duration::from_secs(10),
        &Redactor::new(),
    )
    .await
    .unwrap();
    assert!(
        matches!(
            dirty_review,
            ReviewRunOutcome::Completed(ref c) if c.verdict == ReviewVerdict::Ok
        ),
        "dirty workspace with base==head must be reviewed: {dirty_review:?}"
    );

    // Q2: banned account stops probing until owner confirms.
    let mut banned_seg = segment;
    banned_seg.primary_banned = true;
    let agy_ok = fake(AgentKind::Agy, json!({ "turns": [[ {"chunk": "OK"} ]] }));
    let probe = run_recovery_probe(&banned_seg, &agy_ok, &repo, Duration::from_secs(10)).await;
    assert_eq!(probe, RecoveryProbeResult::PausedBanned);
}).await;
}
