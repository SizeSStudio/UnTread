//! End-to-end tests with `fake-acp` for 12 §4.1 (auto-resume, backoff, fingerprint circuit breaker,
//! quota window, auth/ban escalation), §4.4 (VersionReport), and §4.5 (CLI pinning & probe rollback).

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc;
use ut_node::acp::ErrorClass;
use ut_node::acp::patch::{AgentKind, AgentPatch};
use ut_node::acp::session::{Lane, PermissionPolicy, SessionSpec, SharedPermissionPolicy};
use ut_node::redact::Redactor;
use ut_node::supervisor::{SupervisedOutcome, SupervisorConfig, TurnSupervisor};
use ut_node::version::{
    ExternalPinStore, PinnedBinary, UpgradeOutcome, build_version_report, probe_acp_agent,
};
use ut_protocol::api::types::{Component, ErrorClass as ProtoErrorClass, ProbeState};
use ut_protocol::node::{AgentEvent, SessionMode};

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
}

#[tokio::test]
async fn s4_1_same_fingerprint_5x_trips_circuit_breaker_and_opens_card() {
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
}

#[tokio::test]
async fn s4_1_network_drop_respawns_resumes_and_completes() {
    let dir = TempDir::new().unwrap();
    let dying_script = json!({ "turns": [[ {"chunk": "before-drop "}, {"exit": 1} ]] });
    let healthy_script = json!({ "turns": [[ {"echo_prompt": true}, {"chunk": " recovered"} ]] });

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
}

#[tokio::test]
async fn s4_1_sustained_no_capacity_and_quota_recommend_fallback_or_wait() {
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
}

#[tokio::test]
async fn s4_1_auth_expired_and_banned_escalate_immediately_naming_agent() {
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
}

#[tokio::test]
async fn s4_4_and_s4_5_version_report_and_probe_before_switch_rollback() {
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
        Duration::from_secs(10),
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
                    probe_acp_agent("agy", &bad_clone, &cwd, true, Duration::from_secs(10)).await;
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
    assert!(!report.externals[0].pinned);
    assert_eq!(report.externals[0].probe, ProbeState::Failed);
}
