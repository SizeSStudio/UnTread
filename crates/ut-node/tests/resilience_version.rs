//! End-to-end tests with `fake-acp` for 12 §4.1 (auto-resume, backoff, fingerprint circuit breaker,
//! quota window, auth/ban escalation), §4.4 (VersionReport), and §4.5 (CLI pinning & probe rollback).

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc;
use ut_node::acp::ErrorClass;
use ut_node::acp::patch::{AgentKind, AgentPatch};
use ut_node::acp::session::{Lane, PermissionPolicy, SessionSpec, SharedPermissionPolicy};
use ut_node::redact::Redactor;
use ut_node::supervisor::{SupervisedOutcome, SupervisorConfig, TurnControl, TurnSupervisor};
use ut_node::version::{
    ExternalPinStore, PinnedBinary, ProbeBudget, UpgradeOutcome, build_version_report,
    probe_acp_agent,
};
use ut_protocol::api::types::{Component, ErrorClass as ProtoErrorClass, ProbeState};
use ut_protocol::node::{AgentEvent, SessionMode, StopReason};

fn fake(kind: AgentKind, script: Value) -> AgentPatch {
    let mut p = AgentPatch::generic(env!("CARGO_BIN_EXE_fake-acp"), vec![]);
    p.kind = kind;
    p.set_env
        .push(("FAKE_ACP_SCRIPT".into(), script.to_string()));
    p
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
async fn s4_1_no_capacity_auto_continues_in_same_session() {
    common::run_bounded("s4_1_no_capacity_auto_continues_in_same_session", async move {
    let dir = TempDir::new().unwrap();
    let script = json!({
        "turns": [
            [{"chunk": "part1 "}, {"error": {"code": -32603, "message": "RESOURCE_EXHAUSTED: MODEL_CAPACITY_EXHAUSTED: No capacity available for model gemini-4-neon"}}],
            [{"error": {"code": -32603, "message": "RESOURCE_EXHAUSTED: MODEL_CAPACITY_EXHAUSTED: No capacity available for model gemini-4-neon"}}],
            [{"echo_prompt": true}, {"chunk": " -> finished"}]
        ]
    });
    let patch = fake(AgentKind::Agy, script);
    let spec = SessionSpec {
        cwd: dir.path().to_path_buf(),
        mcp_servers: vec![],
        persona: None,
    };
    let mut lane = Lane::connect(patch.clone(), dir.path()).await.unwrap();
    lane.new_session(&spec).await.unwrap();
    let orig_sid = lane.session_id.clone();

    let (tx, mut rx) = mpsc::unbounded_channel();
    let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);
    let sup = TurnSupervisor::new(fast_config());

    let res = sup
        .run_turn(
            &mut lane,
            &spec,
            SessionMode::Widest,
            None,
            "do work",
            &policy,
            Some(&tx),
            &Redactor::new(),
            || patch.clone(),
        )
        .await;

    match res {
        SupervisedOutcome::Completed { outcome, metrics } => {
            assert_eq!(metrics.attempts, 3);
            assert_eq!(metrics.retries, 2);
            assert_eq!(metrics.reconnects, 0);
            assert_eq!(lane.session_id, orig_sid);
            assert!(outcome.text.contains("part1 "), "{}", outcome.text);
            assert!(
                outcome.text.contains("继续 -> finished"),
                "{}",
                outcome.text
            );
        }
        other => panic!("expected completion after 2 retries: {other:?}"),
    }

    drop(tx);
    let mut error_events = 0;
    while let Some(ev) = rx.recv().await {
        if matches!(
            ev,
            AgentEvent::Error {
                class: ProtoErrorClass::NoCapacity,
                ..
            }
        ) {
            error_events += 1;
        }
    }
    assert_eq!(error_events, 2);
    lane.shutdown().await;
}).await;
}

#[tokio::test]
async fn s4_1_same_fingerprint_5x_trips_circuit_breaker_and_opens_card() {
    common::run_bounded(
        "s4_1_same_fingerprint_5x_trips_circuit_breaker_and_opens_card",
        async move {
            let dir = TempDir::new().unwrap();
            let script = json!({
                "turns": [
                    [{"error": {"code": -32603, "message": "upstream 502 Bad Gateway req=1"}}],
                    [{"error": {"code": -32603, "message": "upstream 502 Bad Gateway req=2"}}],
                    [{"error": {"code": -32603, "message": "upstream 502 Bad Gateway req=3"}}],
                    [{"error": {"code": -32603, "message": "upstream 502 Bad Gateway req=4"}}],
                    [{"error": {"code": -32603, "message": "upstream 502 Bad Gateway req=5"}}]
                ]
            });
            let patch = fake(AgentKind::Agy, script);
            let spec = SessionSpec {
                cwd: dir.path().to_path_buf(),
                mcp_servers: vec![],
                persona: None,
            };
            let mut lane = Lane::connect(patch.clone(), dir.path()).await.unwrap();
            lane.new_session(&spec).await.unwrap();

            let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);
            let sup = TurnSupervisor::new(fast_config());

            let res = sup
                .run_turn(
                    &mut lane,
                    &spec,
                    SessionMode::Widest,
                    None,
                    "go",
                    &policy,
                    None,
                    &Redactor::new(),
                    || patch.clone(),
                )
                .await;

            match res {
                SupervisedOutcome::EscalateCard {
                    agent,
                    class,
                    fingerprint,
                    immediate_fallback,
                    metrics,
                    ..
                } => {
                    assert_eq!(agent, "agy");
                    assert_eq!(class, ProtoErrorClass::Upstream5xx);
                    assert!(fingerprint.starts_with("upstream_5xx:"));
                    assert!(!immediate_fallback);
                    assert_eq!(metrics.attempts, 5);
                    assert_eq!(metrics.consecutive_same_fingerprint, 5);
                }
                other => panic!("expected EscalateCard at 5x identical fingerprint: {other:?}"),
            }
            lane.shutdown().await;
        },
    )
    .await;
}

#[tokio::test]
async fn s4_1_network_drop_respawns_resumes_and_completes() {
    common::run_bounded(
        "s4_1_network_drop_respawns_resumes_and_completes",
        async move {
            let dir = TempDir::new().unwrap();
            let dying_script = json!({ "turns": [[ {"chunk": "before-drop "}, {"exit": 1} ]] });
            let healthy_script =
                json!({ "turns": [[ {"echo_prompt": true}, {"chunk": " recovered"} ]] });

            let patch_dead = fake(AgentKind::Agy, dying_script);
            let patch_ok = fake(AgentKind::Agy, healthy_script);
            let spec = SessionSpec {
                cwd: dir.path().to_path_buf(),
                mcp_servers: vec![],
                persona: None,
            };
            let mut lane = Lane::connect(patch_dead, dir.path()).await.unwrap();
            lane.new_session(&spec).await.unwrap();

            let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);
            let sup = TurnSupervisor::new(fast_config());

            let res = sup
                .run_turn(
                    &mut lane,
                    &spec,
                    SessionMode::Widest,
                    None,
                    "start",
                    &policy,
                    None,
                    &Redactor::new(),
                    || patch_ok.clone(),
                )
                .await;

            match res {
                SupervisedOutcome::Completed { outcome, metrics } => {
                    assert_eq!(metrics.attempts, 2);
                    assert_eq!(metrics.reconnects, 1);
                    assert!(outcome.text.contains("before-drop "), "{}", outcome.text);
                    assert!(outcome.text.contains("继续 recovered"), "{}", outcome.text);
                }
                other => panic!("expected reconnect completion: {other:?}"),
            }
            lane.shutdown().await;
        },
    )
    .await;
}

#[tokio::test]
async fn s4_1_sustained_no_capacity_and_quota_recommend_fallback_or_wait() {
    common::run_bounded("s4_1_sustained_no_capacity_and_quota_recommend_fallback_or_wait", async move {
    let dir = TempDir::new().unwrap();

    // 1. Sustained NoCapacity beyond threshold -> FallbackRecommended
    let cap_script = json!({
        "turns": [[ {"error": {"code": -32603, "message": "MODEL_CAPACITY_EXHAUSTED"}} ]]
    });
    let patch = fake(AgentKind::Agy, cap_script);
    let spec = SessionSpec {
        cwd: dir.path().to_path_buf(),
        mcp_servers: vec![],
        persona: None,
    };
    let mut lane = Lane::connect(patch.clone(), dir.path()).await.unwrap();
    lane.new_session(&spec).await.unwrap();

    let mut cfg = fast_config();
    cfg.no_capacity_fallback_after = Duration::from_millis(25);
    cfg.initial_backoff = Duration::from_millis(20);
    let sup = TurnSupervisor::new(cfg);
    let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);

    let res = sup
        .run_turn(
            &mut lane,
            &spec,
            SessionMode::Widest,
            None,
            "go",
            &policy,
            None,
            &Redactor::new(),
            || patch.clone(),
        )
        .await;
    assert!(
        matches!(
            res,
            SupervisedOutcome::FallbackRecommended {
                class: ErrorClass::NoCapacity,
                ..
            }
        ),
        "{res:?}"
    );
    lane.shutdown().await;

    // 2. Quota without fallback waits for short reset window and resumes
    let quota_script = json!({
        "turns": [
            [{"error": {"code": -32603, "message": "You have exhausted your capacity on this model. Your quota will reset after 40ms."}}],
            [{"chunk": "resumed-after-quota"}]
        ]
    });
    let patch_q = fake(AgentKind::Agy, quota_script);
    let mut lane = Lane::connect(patch_q.clone(), dir.path()).await.unwrap();
    lane.new_session(&spec).await.unwrap();

    let mut cfg_no_fb = fast_config();
    cfg_no_fb.fallback_available = false;
    let sup_q = TurnSupervisor::new(cfg_no_fb);
    let res = sup_q
        .run_turn(
            &mut lane,
            &spec,
            SessionMode::Widest,
            None,
            "go",
            &policy,
            None,
            &Redactor::new(),
            || patch_q.clone(),
        )
        .await;
    match res {
        SupervisedOutcome::Completed { outcome, metrics } => {
            assert_eq!(metrics.attempts, 2);
            assert_eq!(outcome.text, "resumed-after-quota");
        }
        other => panic!("expected quota wait completion: {other:?}"),
    }
    lane.shutdown().await;
}).await;
}

#[tokio::test]
async fn s4_1_auth_expired_and_banned_escalate_immediately_naming_agent() {
    common::run_bounded(
        "s4_1_auth_expired_and_banned_escalate_immediately_naming_agent",
        async move {
            let dir = TempDir::new().unwrap();
            let spec = SessionSpec {
                cwd: dir.path().to_path_buf(),
                mcp_servers: vec![],
                persona: None,
            };
            let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);
            let sup = TurnSupervisor::new(fast_config());

            for (code, msg, want_class) in [
                (
                    -32000,
                    "Authentication required",
                    ProtoErrorClass::AuthExpired,
                ),
                (
                    -32603,
                    "403 PERMISSION_DENIED: account suspended for Terms of Service violation",
                    ProtoErrorClass::Banned,
                ),
            ] {
                let patch = fake(
                    AgentKind::Agy,
                    json!({ "turns": [[ {"error": {"code": code, "message": msg}} ]] }),
                );
                let mut lane = Lane::connect(patch.clone(), dir.path()).await.unwrap();
                lane.new_session(&spec).await.unwrap();
                let res = sup
                    .run_turn(
                        &mut lane,
                        &spec,
                        SessionMode::Widest,
                        None,
                        "hi",
                        &policy,
                        None,
                        &Redactor::new(),
                        || patch.clone(),
                    )
                    .await;
                match res {
                    SupervisedOutcome::EscalateCard {
                        agent,
                        class,
                        message,
                        immediate_fallback,
                        metrics,
                        ..
                    } => {
                        assert_eq!(agent, "agy");
                        assert_eq!(class, want_class);
                        assert!(message.contains("agy"), "{message}");
                        assert!(immediate_fallback);
                        assert_eq!(metrics.attempts, 1, "must never retry auth/ban");
                    }
                    other => panic!("expected immediate EscalateCard: {other:?}"),
                }
                lane.shutdown().await;
            }
        },
    )
    .await;
}

#[tokio::test]
async fn s4_4_and_s4_5_version_report_and_probe_before_switch_rollback() {
    common::run_bounded("s4_4_and_s4_5_version_report_and_probe_before_switch_rollback", async move {
    let dir = TempDir::new().unwrap();
    let good_patch = fake(
        AgentKind::Generic,
        json!({ "turns": [[ {"chunk": "OK"} ]] }),
    );
    let bad_patch = fake(
        AgentKind::Generic,
        json!({ "turns": [[ {"error": {"code": -32603, "message": "broken cli upgrade"}} ]] }),
    );

    let good_probe = probe_acp_agent(
        "agy",
        &good_patch,
        dir.path(),
        true,
        ProbeBudget::uniform(Duration::from_secs(10)),
    )
    .await;
    assert!(good_probe.ready, "{good_probe:?}");
    assert!(good_probe.capabilities.headless);

    let mut store = ExternalPinStore::default();
    store.register_initial(
        "agy",
        PathBuf::from(env!("CARGO_BIN_EXE_fake-acp")),
        "1.5.25",
        ProbeState::Ok,
    );

    // Upgrade to broken candidate runs real fake-acp probe, fails, and rolls back to 1.5.25.
    let bad_clone = bad_patch.clone();
    let cwd = dir.path().to_path_buf();
    let outcome = store
        .upgrade_with_probe(
            "agy",
            PinnedBinary {
                path: PathBuf::from(env!("CARGO_BIN_EXE_fake-acp")),
                version: "1.6.0-bad".into(),
            },
            |_| async move {
                let p =
                    probe_acp_agent("agy", &bad_clone, &cwd, true, ProbeBudget::uniform(Duration::from_secs(10))).await;
                if p.ready {
                    Ok(())
                } else {
                    Err(p.reason.unwrap_or_else(|| "probe failed".into()))
                }
            },
        )
        .await;

    assert!(
        matches!(
            outcome,
            UpgradeOutcome::RolledBack {
                ref name,
                ref failed_version,
                ref reverted_to,
                ..
            } if name == "agy" && failed_version == "1.6.0-bad" && reverted_to == "1.5.25"
        ),
        "{outcome:?}"
    );

    let report = build_version_report(store.to_external_versions());
    assert_eq!(report.component, Component::Node);
    assert_eq!(report.version, env!("CARGO_PKG_VERSION"));
    assert!(!report.commit.is_empty());
    assert_eq!(report.externals.len(), 1);
    assert_eq!(report.externals[0].version, "1.5.25");
    assert!(report.externals[0].pinned);
    assert_eq!(report.externals[0].probe, ProbeState::Ok);
}).await;
}

#[tokio::test]
async fn s4_1_no_capacity_reaches_fallback_past_fingerprint_threshold_and_total_cap_stops_varying_errors()
 {
    common::run_bounded("s4_1_no_capacity_reaches_fallback_past_fingerprint_threshold_and_total_cap_stops_varying_errors", async move {
    let dir = TempDir::new().unwrap();
    let spec = SessionSpec {
        cwd: dir.path().to_path_buf(),
        mcp_servers: vec![],
        persona: None,
    };
    let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);

    // 1. NoCapacity fails > max_identical_fingerprint (e.g. 7+ times) without tripping EscalateCard,
    //    then recommends fallback once `no_capacity_fallback_after` elapses.
    let cap_script = json!({
        "turns": [[ {"error": {"code": -32603, "message": "MODEL_CAPACITY_EXHAUSTED"}} ]]
    });
    let patch = fake(AgentKind::Agy, cap_script);
    let mut lane = Lane::connect(patch.clone(), dir.path()).await.unwrap();
    lane.new_session(&spec).await.unwrap();

    let mut cfg = fast_config();
    cfg.max_identical_fingerprint = 2;
    cfg.initial_backoff = Duration::from_millis(5);
    cfg.max_backoff = Duration::from_millis(5);
    cfg.no_capacity_fallback_after = Duration::from_millis(300);
    let sup = TurnSupervisor::new(cfg);

    let res = sup
        .run_turn(
            &mut lane,
            &spec,
            SessionMode::Widest,
            None,
            "go",
            &policy,
            None,
            &Redactor::new(),
            || patch.clone(),
        )
        .await;
    match res {
        SupervisedOutcome::FallbackRecommended {
            class: ErrorClass::NoCapacity,
            metrics,
            ..
        } => {
            assert!(
                metrics.attempts > 2,
                "must survive past max_identical_fingerprint=2 to reach fallback: {metrics:?}"
            );
        }
        other => panic!("expected FallbackRecommended past fingerprint threshold: {other:?}"),
    }
    lane.shutdown().await;

    // 2. Varying 5xx messages (different fingerprints each time) must still stop at max_total_retries.
    let varying = json!({
        "turns": [
            [{"error": {"code": -32603, "message": "upstream 502 alpha"}}],
            [{"error": {"code": -32603, "message": "upstream 502 beta"}}],
            [{"error": {"code": -32603, "message": "upstream 502 gamma"}}],
            [{"error": {"code": -32603, "message": "upstream 502 delta"}}]
        ]
    });
    let patch2 = fake(AgentKind::Agy, varying);
    let mut lane2 = Lane::connect(patch2.clone(), dir.path()).await.unwrap();
    lane2.new_session(&spec).await.unwrap();
    let mut cfg2 = fast_config();
    cfg2.max_identical_fingerprint = 5;
    cfg2.max_total_retries = 3;
    let res2 = TurnSupervisor::new(cfg2)
        .run_turn(
            &mut lane2,
            &spec,
            SessionMode::Widest,
            None,
            "go",
            &policy,
            None,
            &Redactor::new(),
            || patch2.clone(),
        )
        .await;
    assert!(
        matches!(res2, SupervisedOutcome::EscalateCard { .. }),
        "expected EscalateCard on max_total_retries: {res2:?}"
    );
    lane2.shutdown().await;
}).await;
}

#[tokio::test]
async fn s4_1_cancel_and_fence_kill_hung_acp_without_late_events() {
    common::run_bounded("s4_1_cancel_and_fence_kill_hung_acp_without_late_events", async move {
        for (fenced, label) in [(false, "cancel"), (true, "fence")] {
            let dir = TempDir::new().unwrap();
            let pid_marker = dir.path().join(format!("{label}.pid"));
            let script = json!({
                "pid_marker": pid_marker,
                "turns": [[{"chunk": "before-stop"}, {"hang": true}]]
            });
            let patch = fake(AgentKind::Agy, script);
            let spec = SessionSpec { cwd: dir.path().to_path_buf(), mcp_servers: vec![], persona: None };
            let mut lane = Lane::connect(patch.clone(), dir.path()).await.unwrap();
            lane.new_session(&spec).await.unwrap();
            let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);
            let control = TurnControl::new();
            let signal = control.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(80)).await;
                if fenced { signal.fence(); } else { signal.cancel(); }
            });
            let (result, events) = {
                let (tx, mut rx) = mpsc::unbounded_channel();
                let result = TurnSupervisor::new(fast_config())
                    .run_turn_controlled(
                        &mut lane, &spec, SessionMode::Widest, None, "go", None,
                        &policy, Some(&tx), &Redactor::new(), &control, || patch.clone(), |_| {},
                    ).await;
                drop(tx);
                let mut events = Vec::new();
                while let Some(ev) = rx.recv().await { events.push(ev); }
                (result, events)
            };
            assert!(matches!(events.as_slice(), [AgentEvent::MessageChunk { text, .. }] if text == "before-stop"));
            if fenced {
                assert!(matches!(result, SupervisedOutcome::Fenced { .. }));
            } else {
                assert!(matches!(result, SupervisedOutcome::Cancelled { .. }));
            }
            let pid: u32 = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Ok(s) = tokio::fs::read_to_string(&pid_marker).await {
                        break s.trim().parse().unwrap();
                    }
                    tokio::task::yield_now().await;
                }
            }).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            let alive = std::process::Command::new("kill").args(["-0", &pid.to_string()]).status().map(|s| s.success()).unwrap_or(false);
            assert!(!alive, "fake ACP child survived {label}");
            lane.shutdown().await;
        }
    }).await;
}

#[tokio::test]
async fn s4_1_supervisor_respects_cancel_fence_during_backoff_and_invokes_lane_replaced_hook() {
    common::run_bounded("s4_1_supervisor_respects_cancel_fence_during_backoff_and_invokes_lane_replaced_hook", async move {
    let dir = TempDir::new().unwrap();
    let spec = SessionSpec {
        cwd: dir.path().to_path_buf(),
        mcp_servers: vec![],
        persona: None,
    };
    let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);

    // 1. Cancel during long backoff immediately aborts without sending "继续".
    let err_script = json!({
        "turns": [
            [{"error": {"code": -32603, "message": "upstream 502 Bad Gateway"}}],
            [{"chunk": "should-never-run"}]
        ]
    });
    let patch = fake(AgentKind::Agy, err_script);
    let mut lane = Lane::connect(patch.clone(), dir.path()).await.unwrap();
    lane.new_session(&spec).await.unwrap();

    let mut cfg = fast_config();
    cfg.initial_backoff = Duration::from_secs(30);
    let control = TurnControl::new();
    let c2 = control.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        c2.cancel();
    });
    let res = TurnSupervisor::new(cfg.clone())
        .run_turn_controlled(
            &mut lane,
            &spec,
            SessionMode::Widest,
            None,
            "go",
            None,
            &policy,
            None,
            &Redactor::new(),
            &control,
            || patch.clone(),
            |_| {},
        )
        .await;
    assert!(
        matches!(res, SupervisedOutcome::Cancelled { ref metrics, .. } if metrics.attempts == 1),
        "cancel during backoff must stop before attempt 2: {res:?}"
    );
    lane.shutdown().await;

    // 2. Lease fence via `can_start_check` stops retry on Network error (Invariant S3).
    let fenced_flag = Arc::new(AtomicBool::new(false));
    let ff = fenced_flag.clone();
    let control_fence = TurnControl::new().with_can_start_check(move || {
        if ff.load(Ordering::SeqCst) {
            Err(StopReason::Fenced)
        } else {
            Ok(())
        }
    });
    let net_script = json!({
        "turns": [[ {"error": {"code": -32603, "message": "read ECONNRESET"}} ]]
    });
    let patch_net = fake(AgentKind::Agy, net_script);
    let mut lane_f = Lane::connect(patch_net.clone(), dir.path()).await.unwrap();
    lane_f.new_session(&spec).await.unwrap();
    let ff2 = fenced_flag.clone();
    let cf2 = control_fence.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        ff2.store(true, Ordering::SeqCst);
        cf2.fence();
    });
    let res_f = TurnSupervisor::new(cfg)
        .run_turn_controlled(
            &mut lane_f,
            &spec,
            SessionMode::Widest,
            None,
            "go",
            None,
            &policy,
            None,
            &Redactor::new(),
            &control_fence,
            || patch_net.clone(),
            |_| {},
        )
        .await;
    assert!(
        matches!(res_f, SupervisedOutcome::Fenced { ref metrics, .. } if metrics.attempts == 1),
        "fence must stop supervisor before retrying: {res_f:?}"
    );
    lane_f.shutdown().await;

    // 3. Reconnect calls `on_lane_replaced` with the new Lane so handles/session_ref stay live.
    let dying_script = json!({ "turns": [[ {"exit": 1} ]] });
    let ok_script = json!({ "turns": [[ {"chunk": "back"} ]] });
    let p_dead = fake(AgentKind::Agy, dying_script);
    let p_ok = fake(AgentKind::Agy, ok_script);
    let mut lane_r = Lane::connect(p_dead, dir.path()).await.unwrap();
    lane_r.new_session(&spec).await.unwrap();
    let swapped = Arc::new(AtomicUsize::new(0));
    let sw = swapped.clone();
    let res_r = TurnSupervisor::new(fast_config())
        .run_turn_controlled(
            &mut lane_r,
            &spec,
            SessionMode::Widest,
            None,
            "start",
            Some("Goal: finish task"),
            &policy,
            None,
            &Redactor::new(),
            &TurnControl::new(),
            || p_ok.clone(),
            move |_new_lane| {
                sw.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await;
    assert!(
        matches!(res_r, SupervisedOutcome::Completed { .. }),
        "{res_r:?}"
    );
    assert_eq!(swapped.load(Ordering::SeqCst), 1);
    lane_r.shutdown().await;
}).await;
}

/// Live 12-10: agy's probe turn had the same 30 s as start-up and failed on a slow cold start (agy can
/// sit 12–20 s before its first token). The turn now has its own, longer budget.
#[tokio::test]
async fn probe_turn_has_its_own_budget() {
    let defaults = ProbeBudget::default();
    assert!(defaults.turn >= Duration::from_secs(60), "{defaults:?}");
    assert!(defaults.start <= defaults.turn);

    let dir = TempDir::new().unwrap();
    let slow = fake(
        AgentKind::Agy,
        json!({ "turns": [[ {"sleep_ms": 1500}, {"chunk": "OK"} ]] }),
    );
    let tight = ProbeBudget {
        start: Duration::from_secs(10),
        turn: Duration::from_millis(500),
    };
    let p = probe_acp_agent("agy", &slow, dir.path(), false, tight).await;
    assert!(!p.ready);
    assert!(
        p.reason
            .as_deref()
            .unwrap_or("")
            .contains("session/prompt timed out"),
        "{p:?}"
    );
    let roomy = ProbeBudget {
        start: Duration::from_millis(500),
        turn: Duration::from_secs(10),
    };
    let p = probe_acp_agent("agy", &slow, dir.path(), false, roomy).await;
    assert!(p.ready, "a slow turn within the turn budget passes: {p:?}");
}

#[tokio::test]
async fn prompt_idle_timeout_resets_on_streaming_updates() {
    let dir = TempDir::new().unwrap();
    // Total runtime ~750ms across 5 chunks (150ms apart), well above the 400ms idle timeout.
    let active = fake(
        AgentKind::Agy,
        json!({
            "turns": [[
                {"sleep_ms": 150}, {"chunk": "step 1 "},
                {"sleep_ms": 150}, {"chunk": "step 2 "},
                {"sleep_ms": 150}, {"chunk": "step 3 "},
                {"sleep_ms": 150}, {"chunk": "step 4 "},
                {"sleep_ms": 150}, {"chunk": "done"}
            ]]
        }),
    );
    let tight = ProbeBudget {
        start: Duration::from_secs(10),
        turn: Duration::from_millis(400),
    };
    let p = probe_acp_agent("agy", &active, dir.path(), false, tight).await;
    assert!(
        p.ready,
        "an actively streaming turn must reset the idle timeout instead of failing: {p:?}"
    );
}
