//! The generic adapter against `fake-acp`: streaming, steer, cancel, load/resume, permissions, and the §4.1
//! error classes (no capacity, quota, network drop, slow upstream).

mod common;

use std::time::Duration;

use serde_json::{Value, json};
use ut_node::acp::ErrorClass;
use ut_node::acp::patch::{AgentPatch, WidestMode};
use ut_node::acp::session::{Lane, PermissionPolicy, SessionSpec};

fn fake(script: Value) -> AgentPatch {
    let mut p = AgentPatch::generic(env!("CARGO_BIN_EXE_fake-acp"), vec![]);
    p.set_env
        .push(("FAKE_ACP_SCRIPT".into(), script.to_string()));
    p
}

fn spec() -> SessionSpec {
    SessionSpec {
        cwd: std::env::temp_dir(),
        mcp_servers: vec![],
        persona: Some("You are Tester-7.".into()),
    }
}

async fn lane(script: Value) -> Lane {
    let mut lane = Lane::connect(fake(script), &std::env::temp_dir())
        .await
        .expect("connect");
    lane.new_session(&spec()).await.expect("session/new");
    lane
}

#[tokio::test]
async fn normal_turn_streams_and_completes() {
    common::run_bounded("normal_turn_streams_and_completes", async move {
    let mut l = lane(json!({ "turns": [[ {"thought": "hm"}, {"chunk": "hello "}, {"sleep_ms": 20}, {"chunk": "world"} ]] })).await;
    // Persona went out as the spec's systemPrompt for a generic agent.
    let echo = &l.session_info["_meta"]["echo"]["systemPrompt"];
    assert_eq!(echo["content"][0]["text"], json!("You are Tester-7."));
    let out = l.prompt("hi", PermissionPolicy::AllowOnce).await;
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.stop_reason.as_deref(), Some("end_turn"));
    assert_eq!(out.text, "hello world");
    assert!(out.first_activity.unwrap() <= out.first_text.unwrap());
    l.shutdown().await;
}).await;
}

#[tokio::test]
async fn no_capacity_is_recognised() {
    common::run_bounded("no_capacity_is_recognised", async move {
    let mut l = lane(json!({ "turns": [[ {"chunk": "par"}, {"error": {"code": -32603,
        "message": "RESOURCE_EXHAUSTED: MODEL_CAPACITY_EXHAUSTED: No capacity available for model gemini-4-neon"}} ]] }))
    .await;
    let out = l.prompt("hi", PermissionPolicy::AllowOnce).await;
    assert_eq!(out.error_class(), Some(&ErrorClass::NoCapacity));
    assert!(out.error_class().unwrap().retry_in_place());
    l.shutdown().await;
}).await;
}

#[tokio::test]
async fn quota_is_recognised_with_reset() {
    common::run_bounded("quota_is_recognised_with_reset", async move {
    let mut l = lane(json!({ "turns": [[ {"error": {"code": -32603,
        "message": "You have exhausted your capacity on this model. Your quota will reset after 2h3m."}} ]] }))
    .await;
    let out = l.prompt("hi", PermissionPolicy::AllowOnce).await;
    match out.error_class() {
        Some(ErrorClass::Quota { resets }) => {
            assert_eq!(resets.as_deref(), Some("reset after 2h3m"))
        }
        other => panic!("{other:?}"),
    }
    l.shutdown().await;
}).await;
}

#[tokio::test]
async fn claude_style_structured_quota() {
    common::run_bounded("claude_style_structured_quota", async move {
    let mut l = lane(json!({ "turns": [[ {"error": {"code": -32603, "message": "You've hit your session limit · resets 3:40pm",
        "data": {"errorKind": "rate_limit", "rateLimit": {"usageLimit": true}}}} ]] }))
    .await;
    let out = l.prompt("hi", PermissionPolicy::AllowOnce).await;
    assert!(
        matches!(out.error_class(), Some(ErrorClass::Quota { .. })),
        "{:?}",
        out.error
    );
    l.shutdown().await;
}).await;
}

#[tokio::test]
async fn network_drop_mid_turn_is_network() {
    common::run_bounded("network_drop_mid_turn_is_network", async move {
        let mut l = lane(json!({ "turns": [[ {"chunk": "half"}, {"exit": 1} ]] })).await;
        let out = tokio::time::timeout(
            Duration::from_secs(10),
            l.prompt("hi", PermissionPolicy::AllowOnce),
        )
        .await
        .expect("a dead agent must not hang the turn");
        assert_eq!(out.text, "half");
        assert_eq!(
            out.error_class(),
            Some(&ErrorClass::Network),
            "{:?}",
            out.error
        );
        l.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn slow_upstream_is_cancelled() {
    common::run_bounded("slow_upstream_is_cancelled", async move {
        let mut l = lane(
        json!({ "turns": [[ {"chunk": "thinking"}, {"sleep_ms": 30000}, {"chunk": "never"} ]] }),
    )
    .await;
        let h = l.handle();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            h.cancel().unwrap();
        });
        let out = l.prompt("hi", PermissionPolicy::AllowOnce).await;
        assert_eq!(out.stop_reason.as_deref(), Some("cancelled"));
        assert!(out.elapsed < Duration::from_secs(5));
        assert_eq!(out.text, "thinking");
        l.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn hung_prompt_times_out_as_network() {
    common::run_bounded("hung_prompt_times_out_as_network", async move {
        let mut l = lane(json!({ "turns": [[ {"hang": true} ]] })).await;
        let out = l
            .prompt_blocks(
                vec![agent_client_protocol::v1::schema::ContentBlock::Text(
                    agent_client_protocol::v1::schema::TextContent::new("hi"),
                )],
                PermissionPolicy::AllowOnce,
                Duration::from_millis(300),
            )
            .await;
        assert_eq!(
            out.error_class(),
            Some(&ErrorClass::Network),
            "{:?}",
            out.error
        );
        l.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn permission_request_answered_by_policy() {
    common::run_bounded("permission_request_answered_by_policy", async move {
        let script =
            json!({ "turns": [[ {"permission": {"title": "rm -rf build", "kind": "execute"}} ]] });
        let mut l = lane(script.clone()).await;
        let out = l.prompt("hi", PermissionPolicy::AllowOnce).await;
        assert_eq!(out.text, "permission:allow-once");
        assert_eq!(out.permissions.len(), 1);
        assert_eq!(out.permissions[0].title, "rm -rf build");
        let out = l.prompt("again", PermissionPolicy::Reject).await;
        assert_eq!(out.text, "permission:reject-once");
        let out = l.prompt("again", PermissionPolicy::Cancel).await;
        assert_eq!(out.text, "permission:cancelled");
        l.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn steer_lands_in_the_running_turn() {
    common::run_bounded("steer_lands_in_the_running_turn", async move {
        let mut l =
            lane(json!({ "turns": [[ {"chunk": "a"}, {"sleep_ms": 400}, {"chunk": "b"} ]] })).await;
        let h = l.handle();
        let steer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            h.steer("also say KIWI").await
        });
        let out = l.prompt("go", PermissionPolicy::AllowOnce).await;
        assert!(out.text.contains("steer:also say KIWI"), "{}", out.text);
        assert!(out.text_seen_at("KIWI").unwrap() < out.elapsed);
        let r = steer.await.unwrap().expect("steer answered");
        assert_eq!(r["stopReason"], json!("end_turn"));
        l.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn agy_style_steer_keeps_the_turn_open() {
    common::run_bounded("agy_style_steer_keeps_the_turn_open", async move {
    // agy answers the original prompt `end_turn` as soon as a steer arrives; the turn must not end there.
    let mut l = lane(json!({ "steer_supersedes": true,
        "turns": [[ {"chunk": "a"}, {"sleep_ms": 300}, {"chunk": "b"}, {"sleep_ms": 300}, {"chunk": "c"}, {"stop": "max_tokens"} ]] }))
    .await;
    let h = l.handle();
    let steer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        h.steer("KIWI").await
    });
    let out = l.prompt("go", PermissionPolicy::AllowOnce).await;
    assert_eq!(out.text, "asteer:KIWIbc", "{:?}", out.error);
    assert_eq!(
        out.stop_reason.as_deref(),
        Some("max_tokens"),
        "final stop comes from the steer's response"
    );
    assert_eq!(out.steers.len(), 1);
    assert!(out.steers[0].answered.is_some());
    assert_eq!(
        steer.await.unwrap().unwrap()["stopReason"],
        json!("max_tokens")
    );
    // No turn running: the steer is refused so the caller can queue it.
    assert!(l.handle().steer("late").await.is_err());
    l.shutdown().await;
}).await;
}

#[tokio::test]
async fn session_reports_models_and_thinking_strength_applies() {
    common::run_bounded(
        "session_reports_models_and_thinking_strength_applies",
        async move {
            let mut l = lane(json!({ "turns": [] })).await;
            // `AgentProbe.models` comes from the `session/new` result.
            let models = l.model_options();
            let ids: Vec<_> = models.iter().map(|m| m.id.as_str()).collect();
            assert_eq!(ids, ["fake-fast", "fake-deep"]);
            assert_eq!(models[0].thinking_config_id.as_deref(), Some("effort"));
            assert_eq!(models[0].thinking_levels, ["low", "medium", "high"]);
            assert_eq!(models[0].default_thinking.as_deref(), Some("medium"));

            // The session's own option id (`effort`) is used, and the lane remembers the level so a
            // respawn re-applies it.
            l.apply_thinking(Some("high"))
                .await
                .expect("apply_thinking");
            assert_eq!(l.thinking.as_deref(), Some("high"));
            let id = l.session_id.clone();
            l.resume_session(&id, &spec()).await.expect("resume");
            assert_eq!(
                l.session_info["configOptions"][1]["currentValue"],
                json!("high")
            );

            l.apply_model(Some("fake-deep")).await.expect("switch");
            assert_eq!(l.effective_model().as_deref(), Some("fake-deep"));
            // No choice = agent default, and nothing is sent.
            l.apply_thinking(None).await.expect("none");
            assert_eq!(l.thinking, None);
            l.shutdown().await;
        },
    )
    .await;
}

#[tokio::test]
async fn rejected_config_keeps_the_previous_effective_model() {
    common::run_bounded(
        "rejected_config_keeps_the_previous_effective_model",
        async move {
            let mut l = lane(json!({
                "reject_config_id": "model",
                "reject_config_value": "fake-deep",
                "turns": []
            }))
            .await;
            assert_eq!(l.effective_model().as_deref(), Some("fake-fast"));
            let err = l
                .apply_model(Some("fake-deep"))
                .await
                .expect_err("rejection");
            assert!(
                err.message.contains("configuration rejected"),
                "{}",
                err.message
            );
            assert_eq!(l.effective_model().as_deref(), Some("fake-fast"));
            l.apply_model(Some("fake-fast")).await.expect("recover");
            assert_eq!(l.effective_model().as_deref(), Some("fake-fast"));
            l.shutdown().await;
        },
    )
    .await;
}

#[tokio::test]
async fn load_replays_resume_reattaches_config_and_compact() {
    common::run_bounded(
        "load_replays_resume_reattaches_config_and_compact",
        async move {
            let mut l = lane(json!({ "turns": [[ {"chunk": "first answer"} ]] })).await;
            let _ = l
                .prompt("first question", PermissionPolicy::AllowOnce)
                .await;
            let id = l.session_id.clone();
            l.load_session(&id, &spec()).await.expect("load");
            let replay: Vec<_> = l
                .idle_updates
                .iter()
                .filter_map(|u| u.pointer("/content/text").and_then(Value::as_str))
                .collect();
            assert_eq!(replay, vec!["first question", "first answer"]);
            l.resume_session(&id, &spec()).await.expect("resume");
            let r = l
                .set_config_option("mode", "wide")
                .await
                .expect("set_config_option");
            assert_eq!(r["configOptions"][0]["currentValue"], json!("wide"));
            assert_eq!(l.apply_widest_mode().await.unwrap(), WidestMode::None);
            let c = l.compact(None).await.expect("compact");
            assert_eq!(c["via"], json!("session/compact"));
            assert_eq!(c["result"]["summary"], json!("compacted"));
            l.shutdown().await;
        },
    )
    .await;
}

#[tokio::test]
async fn agent_env_is_allowlisted() {
    common::run_bounded("agent_env_is_allowlisted", async move {
        // cargo sets CARGO_MANIFEST_DIR for this test process; it is not on the allowlist, so the agent must not see it.
        assert!(std::env::var("CARGO_MANIFEST_DIR").is_ok());
        let patch = fake(json!({ "turns": [[ {"env": "CARGO_MANIFEST_DIR"}, {"env": "PATH"} ]] }));
        let mut l = Lane::connect(patch, &std::env::temp_dir()).await.unwrap();
        l.new_session(&spec()).await.unwrap();
        let out = l.prompt("hi", PermissionPolicy::AllowOnce).await;
        assert!(
            out.text.contains("env:CARGO_MANIFEST_DIR=unset"),
            "{}",
            out.text
        );
        assert!(!out.text.contains("env:PATH=unset"));
        l.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn compact_falls_back_to_slash_command() {
    common::run_bounded("compact_falls_back_to_slash_command", async move {
        let mut l = lane(json!({ "no_compact": true, "turns": [[ {"chunk": "x"} ]] })).await;
        assert!(l.has_command("compact"));
        let c = l.compact(None).await.expect("compact via slash command");
        assert_eq!(c["via"], json!("/compact"));
        assert_eq!(c["usedAfter"], json!(10));
        l.shutdown().await;
    })
    .await;
}
