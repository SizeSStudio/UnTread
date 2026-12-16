//! Executable node-side S01–S30 regression seams.

mod common;

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use ut_node::acp::patch::{AgentKind, AgentPatch};
use ut_node::acp::session::{Lane, PermissionPolicy, SessionSpec, SharedPermissionPolicy};
use ut_node::fallback::{FallbackSegment, RecoveryProbeResult, run_recovery_probe};
use ut_node::redact::Redactor;
use ut_node::seat::{ActiveSeatLane, ReconnectOutcome, SeatController};
use ut_node::supervisor::{SupervisedOutcome, SupervisorConfig, TurnControl, TurnSupervisor};
use ut_node::version::{ExternalPinStore, PinnedBinary, UpgradeOutcome, build_version_report};
use ut_protocol::api::types::{
    AgentId, AgentSlot, AgentSpec, Component, HandoffId, LaneId, ProbeState, RunId,
};
use ut_protocol::node::{AgentEvent, Fence, SeatGrant, SessionMode};

fn fake(script: Value) -> AgentPatch {
    let mut patch = AgentPatch::generic(env!("CARGO_BIN_EXE_fake-acp"), vec![]);
    patch.kind = AgentKind::Agy;
    patch
        .set_env
        .push(("FAKE_ACP_SCRIPT".into(), script.to_string()));
    patch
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

fn init_repo(tmp: &Path) -> std::path::PathBuf {
    let repo = tmp.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "tester"]);
    git(&repo, &["config", "user.email", "ut@localhost"]);
    std::fs::write(repo.join("main.rs"), "fn main() {}\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "initial"]);
    repo
}

fn fast_config() -> SupervisorConfig {
    SupervisorConfig {
        max_identical_fingerprint: 5,
        max_total_retries: 20,
        initial_backoff: Duration::from_millis(10),
        max_backoff: Duration::from_millis(30),
        no_capacity_fallback_after: Duration::from_secs(60),
        max_inline_quota_wait: Duration::from_secs(2),
        continue_prompt: "继续".into(),
        prompt_timeout: Duration::from_secs(10),
        fallback_available: true,
    }
}

#[tokio::test]
async fn s17_s18_s22_capacity_fallback_probe_and_resume_keep_session_truthful() {
    common::run_bounded("s17_s18_s22_capacity_fallback_probe_and_resume_keep_session_truthful", async {
        let dir = TempDir::new().unwrap();
        let repo = init_repo(dir.path());
        let spec = SessionSpec { cwd: repo.clone(), mcp_servers: vec![], persona: None };
        let patch = fake(json!({
            "turns": [
                [{"error": {"code": -32603, "message": "MODEL_CAPACITY_EXHAUSTED"}}],
                [{"echo_prompt": true}, {"chunk": " resumed"}]
            ]
        }));
        let mut lane = Lane::connect(patch.clone(), dir.path()).await.unwrap();
        lane.new_session(&spec).await.unwrap();
        let session = lane.session_id.clone();
        let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);
        let result = TurnSupervisor::new(fast_config()).run_turn(
            &mut lane, &spec, SessionMode::Widest, None, "work", &policy, None,
            &Redactor::new(), || patch.clone(),
        ).await;
        match result {
            SupervisedOutcome::Completed { outcome, metrics } => {
                assert_eq!(metrics.attempts, 2);
                assert_eq!(metrics.reconnects, 0);
                assert_eq!(lane.session_id, session);
                assert!(outcome.text.contains("继续 resumed"));
            }
            other => panic!("capacity retry must complete in the same session: {other:?}"),
        }
        lane.shutdown().await;

        let fallback_patch = fake(json!({"turns": [[{"error": {"code": -32603, "message": "MODEL_CAPACITY_EXHAUSTED"}}]]}));
        let mut fallback_lane = Lane::connect(fallback_patch.clone(), &repo).await.unwrap();
        fallback_lane.new_session(&spec).await.unwrap();
        let mut cfg = fast_config();
        cfg.no_capacity_fallback_after = Duration::from_millis(1);
        let result = TurnSupervisor::new(cfg).run_turn(
            &mut fallback_lane, &spec, SessionMode::Widest, None, "work", &policy, None,
            &Redactor::new(), || fallback_patch.clone(),
        ).await;
        assert!(matches!(result, SupervisedOutcome::FallbackRecommended { .. }));
        let segment = FallbackSegment::start(
            HandoffId("handoff-fixture".into()), LaneId("console:main".into()), &repo, "agy", false,
        ).unwrap();
        let recovered_patch = fake(json!({"turns": [[{"chunk": "probe recovered"}]]}));
        let probe = run_recovery_probe(&segment, &recovered_patch, &repo, Duration::from_secs(2)).await;
        assert!(matches!(probe, RecoveryProbeResult::Recovered { .. }), "{probe:?}");
        fallback_lane.shutdown().await;
    }).await;
}

#[tokio::test]
async fn s29_fence_cancels_acp_without_retry_or_late_events() {
    common::run_bounded("s29_fence_cancels_acp_without_retry_or_late_events", async {
        let dir = TempDir::new().unwrap();
        let marker = dir.path().join("fenced.pid");
        let patch = fake(json!({"pid_marker": marker, "turns": [[{"chunk": "before-fence"}, {"hang": true}]]}));
        let spec = SessionSpec { cwd: dir.path().to_path_buf(), mcp_servers: vec![], persona: None };
        let mut lane = Lane::connect(patch.clone(), dir.path()).await.unwrap();
        lane.new_session(&spec).await.unwrap();
        let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);
        let control = TurnControl::new();
        let signal = control.clone();
        tokio::spawn(async move { tokio::time::sleep(Duration::from_millis(80)).await; signal.fence(); });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let result = TurnSupervisor::new(fast_config()).run_turn_controlled(
            &mut lane, &spec, SessionMode::Widest, None, "work", None, &policy, Some(&tx),
            &Redactor::new(), &control, || patch.clone(), |_| {},
        ).await;
        drop(tx);
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await { events.push(event); }
        assert!(matches!(result, SupervisedOutcome::Fenced { .. }));
        assert!(events.iter().all(|event| !matches!(event, AgentEvent::MessageChunk { text, .. } if text == "never")));
        let pid: u32 = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(text) = tokio::fs::read_to_string(&marker).await { break text.trim().parse().unwrap(); }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let alive = std::process::Command::new("kill").args(["-0", &pid.to_string()]).status().map(|s| s.success()).unwrap_or(false);
        assert!(!alive);
        lane.shutdown().await;
    }).await;
}

#[tokio::test]
async fn s23_s24_version_probe_rollback_and_stale_reconnect_reconcile_without_data_loss() {
    let dir = TempDir::new().unwrap();
    let mut pins = ExternalPinStore::default();
    pins.register_initial("agy", dir.path().join("agy"), "1", ProbeState::Ok);
    let promoted = pins
        .upgrade_with_probe(
            "agy",
            PinnedBinary {
                path: dir.path().join("agy-2"),
                version: "2".into(),
            },
            |_| async { Ok(()) },
        )
        .await;
    assert!(matches!(promoted, UpgradeOutcome::Promoted { .. }));
    let rolled_back = pins
        .upgrade_with_probe(
            "agy",
            PinnedBinary {
                path: dir.path().join("agy-3"),
                version: "3".into(),
            },
            |_| async { Err("probe fixture failed".into()) },
        )
        .await;
    assert!(
        matches!(rolled_back, UpgradeOutcome::RolledBack { reverted_to, .. } if reverted_to == "2")
    );
    let versions = pins.to_external_versions();
    assert_eq!(versions[0].version, "2");
    assert_eq!(versions[0].probe, ProbeState::Ok);
    let report = build_version_report(versions);
    assert_eq!(report.component, Component::Node);

    let t0 = Instant::now();
    let mut controller = SeatController::new(45_000);
    controller.grant_seat(
        SeatGrant {
            epoch: 4,
            slot: AgentSlot::Primary,
            agent: AgentSpec {
                agent: AgentId("agy".into()),
                model: None,
                thinking: None,
            },
            handoff: HandoffId("handoff-4".into()),
        },
        t0,
    );
    controller.register_lane(ActiveSeatLane {
        fence: Fence {
            lane: LaneId("console:main".into()),
            run: RunId("run-4".into()),
            attempt: 1,
            epoch: Some(4),
        },
        session_ref: "session-fixture".into(),
        busy: false,
        warm: false,
        waiting: false,
        handle: None,
        permission_policy: SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways),
        normal_policy: PermissionPolicy::AutoAllowAlways,
        turn_control: None,
        repo_path: Some(dir.path().into()),
        last_head: None,
        completed_turns: vec![],
        fenced: false,
    });
    controller.record_completed_turn(
        &LaneId("console:main".into()),
        RunId("run-old".into()),
        "completed before reconnect",
    );
    controller.on_disconnect();
    controller.check_lease(t0 + Duration::from_secs(46));
    let outcome = controller.on_reconnect(45_000, Some(5), None, t0 + Duration::from_secs(50));
    match outcome {
        ReconnectOutcome::EpochChanged {
            old_epoch,
            new_epoch,
            stale_reports,
            preserved_sessions,
            ..
        } => {
            assert_eq!((old_epoch, new_epoch), (4, 5));
            assert_eq!(stale_reports.len(), 1);
            assert_eq!(
                stale_reports[0].turns[0].summary,
                "completed before reconnect"
            );
            assert!(
                preserved_sessions
                    .iter()
                    .any(|(_, session)| session == "session-fixture")
            );
        }
        other => panic!("expected stale reconciliation after epoch change: {other:?}"),
    }
}
