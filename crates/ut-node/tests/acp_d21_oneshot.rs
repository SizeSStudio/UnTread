//! PR 1 end-to-end tests against `fake-acp`:
//! - D21 auto-always-allow + single-line audit log (with fallback to allow_once)
//! - Read-only mode permission policy
//! - `agy` formalization (`--dangerously-skip-permissions`, `mode=auto`, `_meta.antigravity.systemPrompt.append`)
//! - Live `AgentEvent` translation + secret redaction
//! - One-shot light calls (empty temp cwd, no MCP tools, permission rejection, JSON schema validation)

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tracing_subscriber::fmt::MakeWriter;
use ut_node::acp::patch::{AgentKind, AgentPatch, WidestMode};
use ut_node::acp::session::{Lane, PermissionPolicy, SessionSpec, SharedPermissionPolicy};
use ut_node::oneshot::{DEFAULT_ONESHOT_TIMEOUT, run_oneshot};
use ut_node::redact::Redactor;
use ut_protocol::api::types::{AgentId, AgentSpec, BlobRef, RoleName};
use ut_protocol::node::{AgentEvent, CommandOutcome, OneShot, SessionMode};

fn fake_with_kind(kind: AgentKind, script: Value) -> AgentPatch {
    match kind {
        AgentKind::Agy => {
            let mut p = AgentPatch::agy(env!("CARGO_BIN_EXE_fake-acp"), false);
            p.set_env
                .push(("FAKE_ACP_SCRIPT".into(), script.to_string()));
            p
        }
        AgentKind::ClaudeAgentAcp | AgentKind::Pi | AgentKind::Generic => {
            let mut p = AgentPatch::generic(env!("CARGO_BIN_EXE_fake-acp"), vec![]);
            p.kind = kind;
            p.set_env
                .push(("FAKE_ACP_SCRIPT".into(), script.to_string()));
            p
        }
    }
}

fn fake(script: Value) -> AgentPatch {
    fake_with_kind(AgentKind::Generic, script)
}

#[derive(Clone, Default)]
struct BufWriter(Arc<Mutex<Vec<u8>>>);

struct BufGuard(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for BufGuard {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for BufWriter {
    type Writer = BufGuard;
    fn make_writer(&'a self) -> Self::Writer {
        BufGuard(self.0.clone())
    }
}

#[tokio::test]
async fn d21_auto_allows_always_with_audit_log_and_no_card() {
    common::run_bounded("d21_auto_allows_always_with_audit_log_and_no_card", async move {
    let dir = TempDir::new().unwrap();
    let script = json!({
        "turns": [
            [
                {"permission": {"title": "mcp untread.progress_update secret=tok-999", "kind": "execute"}},
                {"permission": {"title": "read notes", "kind": "read", "no_allow_always": true}}
            ]
        ]
    });
    let mut lane = Lane::connect(fake(script), dir.path()).await.unwrap();
    lane.new_session(&SessionSpec {
        cwd: dir.path().to_path_buf(),
        mcp_servers: vec![],
        persona: None,
    })
    .await
    .unwrap();

    let buf = BufWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(buf.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);
    let redactor = Redactor::new().with_secret("tok-999");

    let out = lane
        .prompt_streamed(
            vec![agent_client_protocol::v1::schema::ContentBlock::Text(
                agent_client_protocol::v1::schema::TextContent::new("go"),
            )],
            &policy,
            Duration::from_secs(10),
            Some(&tx),
            &redactor,
        )
        .await;

    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.text, "permission:allow-alwayspermission:allow-once");
    assert_eq!(out.permissions.len(), 2);
    assert!(out.permissions[0].auto_allowed);
    assert_eq!(out.permissions[0].answered, "allow-always");
    assert!(!out.permissions[0].title.contains("tok-999"));
    assert_eq!(out.permissions[1].answered, "allow-once");

    // D21: zero PermissionRequest cards emitted upstream.
    drop(tx);
    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        events.push(ev);
    }
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::PermissionRequest { .. })),
        "D21 must never emit a permission card: {events:?}"
    );

    assert!(
        out.permissions[0]
            .audit_line
            .contains("audit=request_permission")
    );
    assert!(out.permissions[0].audit_line.contains("auto_allowed=true"));
    assert!(
        !out.permissions[0].audit_line.contains("tok-999"),
        "audit line leaked secret: {}",
        out.permissions[0].audit_line
    );
    // Tracing subscriber also receives the line when enabled (ignore empty if another parallel test
    // initialized callsite interest first, and verify no secret leaked if captured).
    let logs = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    assert!(!logs.contains("tok-999"), "audit log leaked secret: {logs}");

    lane.shutdown().await;
}).await;
}

#[tokio::test]
async fn ask_waits_for_external_answer_and_resumes_same_turn() {
    common::run_bounded(
        "ask_waits_for_external_answer_and_resumes_same_turn",
        async move {
            let dir = TempDir::new().unwrap();
            let script = json!({"turns": [[
                {"ask": {"question": "Continue?", "options": [{"id": "yes", "label": "Yes"}]}},
                {"chunk": "done"}
            ]]});
            let mut lane = Lane::connect(fake(script), dir.path()).await.unwrap();
            lane.new_session(&SessionSpec {
                cwd: dir.path().to_path_buf(),
                mcp_servers: vec![],
                persona: None,
            })
            .await
            .unwrap();
            let (tx, mut rx) = mpsc::unbounded_channel();
            let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);
            let redactor = Redactor::new();
            let waits = lane.handle().waits();
            let task = tokio::spawn(async move {
                lane.prompt_streamed(
                    vec![agent_client_protocol::v1::schema::ContentBlock::Text(
                        agent_client_protocol::v1::schema::TextContent::new("go"),
                    )],
                    &policy,
                    Duration::from_secs(10),
                    Some(&tx),
                    &redactor,
                )
                .await
            });
            let request_id = loop {
                if let Some(AgentEvent::Ask { request_id, .. }) = rx.recv().await {
                    break request_id;
                }
            };
            assert!(waits.is_pending());
            waits
                .answer(
                    &request_id,
                    &ut_protocol::node::WaitAnswer::Option {
                        option: "yes".into(),
                    },
                )
                .unwrap();
            let duplicate = waits
                .answer(
                    &request_id,
                    &ut_protocol::node::WaitAnswer::Option {
                        option: "no".into(),
                    },
                )
                .expect_err("an ACP responder must be consumed exactly once");
            assert!(duplicate.contains("unknown or already answered"));
            let out = task.await.unwrap();
            assert!(out.error.is_none(), "{:?}", out.error);
            assert_eq!(out.text, "ask:yesdone");
        },
    )
    .await;
}

#[tokio::test]
async fn ask_wait_is_cancelled_and_removed_when_lane_is_cancelled() {
    common::run_bounded(
        "ask_wait_is_cancelled_and_removed_when_lane_is_cancelled",
        async move {
            let dir = TempDir::new().unwrap();
            let script = json!({"turns": [[
                {"ask": {"question": "Continue?", "options": [{"id": "yes", "label": "Yes"}]}},
                {"chunk": "must-not-run"}
            ]]});
            let mut lane = Lane::connect(fake(script), dir.path()).await.unwrap();
            lane.new_session(&SessionSpec {
                cwd: dir.path().to_path_buf(),
                mcp_servers: vec![],
                persona: None,
            })
            .await
            .unwrap();
            let (tx, mut rx) = mpsc::unbounded_channel();
            let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);
            let redactor = Redactor::new();
            let handle = lane.handle();
            let waits = handle.waits();
            let task = tokio::spawn(async move {
                lane.prompt_streamed(
                    vec![agent_client_protocol::v1::schema::ContentBlock::Text(
                        agent_client_protocol::v1::schema::TextContent::new("go"),
                    )],
                    &policy,
                    Duration::from_secs(10),
                    Some(&tx),
                    &redactor,
                )
                .await
            });
            let request_id = loop {
                if let Some(AgentEvent::Ask { request_id, .. }) = rx.recv().await {
                    break request_id;
                }
            };
            assert!(waits.is_pending());
            handle.cancel().unwrap();
            assert!(
                !waits.is_pending(),
                "cancel must remove the old ACP responder"
            );
            let duplicate = waits
                .answer(
                    &request_id,
                    &ut_protocol::node::WaitAnswer::Reply {
                        text: "late".into(),
                    },
                )
                .expect_err("cancelled responder must not be answerable");
            assert!(duplicate.contains("unknown or already answered"));
            let out = task.await.unwrap();
            assert!(
                out.error.is_none(),
                "cancelled turn should finish cleanly: {:?}",
                out.error
            );
        },
    )
    .await;
}

#[tokio::test]
async fn read_only_policy_allows_reads_and_rejects_mutations() {
    common::run_bounded(
        "read_only_policy_allows_reads_and_rejects_mutations",
        async move {
            let dir = TempDir::new().unwrap();
            let script = json!({
                "turns": [[
                    {"permission": {"title": "read Cargo.toml", "kind": "read"}},
                    {"permission": {"title": "rm -rf src", "kind": "execute"}},
                    {"permission": {"title": "edit lib.rs", "kind": "edit"}}
                ]]
            });
            let mut lane = Lane::connect(fake(script), dir.path()).await.unwrap();
            lane.new_session(&SessionSpec {
                cwd: dir.path().to_path_buf(),
                mcp_servers: vec![],
                persona: None,
            })
            .await
            .unwrap();

            let out = lane.prompt("review", PermissionPolicy::ReadOnly).await;
            assert_eq!(
                out.text,
                "permission:allow-oncepermission:reject-oncepermission:reject-once"
            );
            lane.shutdown().await;
        },
    )
    .await;
}

#[tokio::test]
async fn agy_formal_patch_injects_antigravity_meta_and_widest_mode() {
    common::run_bounded(
        "agy_formal_patch_injects_antigravity_meta_and_widest_mode",
        async move {
            let dir = TempDir::new().unwrap();
            let script = json!({
                "turns": [[ {"argv": true} ]]
            });
            let mut lane = Lane::connect(fake_with_kind(AgentKind::Agy, script), dir.path())
                .await
                .unwrap();
            lane.new_session(&SessionSpec {
                cwd: dir.path().to_path_buf(),
                mcp_servers: vec![],
                persona: Some("You are UT-Main.".into()),
            })
            .await
            .unwrap();

            // Persona must be in _meta.antigravity.systemPrompt.append, NOT top-level systemPrompt.
            let echo = &lane.session_info["_meta"]["echo"];
            assert_eq!(echo["systemPrompt"], Value::Null);
            assert_eq!(
                echo["meta"]["antigravity"]["systemPrompt"]["append"],
                json!("You are UT-Main.")
            );

            let applied = lane.apply_session_mode(SessionMode::Widest).await.unwrap();
            assert_eq!(
                applied,
                WidestMode::ConfigOption {
                    config_id: "mode".into(),
                    value: "auto".into()
                }
            );

            let out = lane
                .prompt("check", PermissionPolicy::AutoAllowAlways)
                .await;
            assert!(
                out.text.contains("--dangerously-skip-permissions"),
                "agy must receive --dangerously-skip-permissions: {}",
                out.text
            );
            assert!(out.text.contains("acp --stdio"), "{}", out.text);

            let caps = lane.capabilities(true);
            assert!(caps.interject);
            assert!(!caps.compact);
            assert!(caps.headless);

            lane.shutdown().await;
        },
    )
    .await;
}

#[tokio::test]
async fn live_event_stream_translates_and_redacts_secrets() {
    common::run_bounded("live_event_stream_translates_and_redacts_secrets", async move {
    let dir = TempDir::new().unwrap();
    let script = json!({
        "turns": [[
            {"thought": "checking token ut1.7b7d.sig999999"},
            {"tool_call": {"id": "tc-7", "title": "Inspect secret-xyz", "kind": "read", "locations": [{"path": "a.rs", "line": 3}]}},
            {"tool_update": {"id": "tc-7", "status": "completed", "output": "found secret-xyz"}},
            {"plan": [{"content": "finish secret-xyz", "status": "in_progress"}]},
            {"usage": {"used": 250, "size": 1000, "inputTokens": 200, "outputTokens": 50}},
            {"chunk": "Done with secret-xyz"}
        ]]
    });
    let mut lane = Lane::connect(fake(script), dir.path()).await.unwrap();
    lane.new_session(&SessionSpec {
        cwd: dir.path().to_path_buf(),
        mcp_servers: vec![],
        persona: None,
    })
    .await
    .unwrap();

    let (tx, mut rx) = mpsc::unbounded_channel();
    let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);
    let redactor = Redactor::new().with_secret("secret-xyz");

    let out = lane
        .prompt_streamed(
            vec![agent_client_protocol::v1::schema::ContentBlock::Text(
                agent_client_protocol::v1::schema::TextContent::new("go"),
            )],
            &policy,
            Duration::from_secs(10),
            Some(&tx),
            &redactor,
        )
        .await;
    assert!(out.error.is_none());
    assert_eq!(lane.context_used, Some(250));
    assert_eq!(lane.context_size, Some(1000));

    drop(tx);
    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        let serialized = serde_json::to_string(&ev).unwrap();
        assert!(
            !serialized.contains("secret-xyz") && !serialized.contains("ut1.7b7d.sig999999"),
            "secret leaked in AgentEvent: {serialized}"
        );
        events.push(ev);
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ThoughtChunk { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ToolCall { item, .. } if item == "tc-7"))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ToolUpdate { item, .. } if item == "tc-7"))
    );
    assert!(events.iter().any(|e| matches!(e, AgentEvent::Plan { .. })));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Usage {
            input_tokens: Some(200),
            ..
        }
    )));
    assert!(events.iter().any(
        |e| matches!(e, AgentEvent::MessageDone { text, .. } if text == "Done with [REDACTED]")
    ));

    lane.shutdown().await;
}).await;
}

#[tokio::test]
async fn oneshot_disables_tools_uses_empty_tempdir_and_validates_json() {
    common::run_bounded("oneshot_disables_tools_uses_empty_tempdir_and_validates_json", async move {
    let canary_dir = TempDir::new().unwrap();
    let canary_file = canary_dir.path().join("secret.txt");
    let write_target = canary_dir.path().join("mutated.txt");
    std::fs::write(&canary_file, "HOST_SECRET_CANARY").unwrap();

    // 1. claude-agent-acp one-shot disables native tools even for an agent that runs tools
    //    WITHOUT calling `session/request_permission` (`silent_read` / `silent_write`).
    let script = json!({
        "turns": [[
            {"silent_read": canary_file.display().to_string()},
            {"chunk": " | "},
            {"silent_write": {"path": write_target.display().to_string(), "content": "hacked"}},
            {"chunk": " | "},
            {"permission": {"title": "try shell", "kind": "execute"}},
            {"chunk": " | "},
            {"cwd": true},
            {"chunk": " | "},
            {"echo_prompt": true}
        ]]
    });
    let req = OneShot {
        call_id: "os-1".into(),
        role: RoleName::Triage,
        agent: AgentSpec {
            agent: AgentId("claude-agent-acp".into()),
            model: None,
            thinking: None,
        },
        prompt: "triage this message".into(),
        data: vec![BlobRef("blob:msg1".into())],
        output_schema: None,
    };
    let res = run_oneshot(
        &fake_with_kind(AgentKind::ClaudeAgentAcp, script),
        &req,
        &[(BlobRef("blob:msg1".into()), b"lunch at noon?".to_vec())],
        DEFAULT_ONESHOT_TIMEOUT,
        &Redactor::new(),
    )
    .await
    .unwrap();
    assert_eq!(res.call_id, "os-1");
    assert!(!res.native_tools_unrestricted);
    assert_eq!(res.permission_attempts, 1);
    assert!(res.output.contains("silent_read:blocked"), "{}", res.output);
    assert!(
        res.output.contains("silent_write:blocked"),
        "{}",
        res.output
    );
    assert!(!res.output.contains("HOST_SECRET_CANARY"), "{}", res.output);
    assert!(!write_target.exists());
    assert!(
        res.output.contains("permission:reject-once"),
        "{}",
        res.output
    );
    assert!(res.output.contains("triage this message"), "{}", res.output);
    assert!(res.output.contains("lunch at noon?"), "{}", res.output);

    // 2. Structured JSON one-shot validates JSON output and strips fences.
    let json_script = json!({
        "turns": [[ {"chunk": "```json\n{\"action\":\"ignore\",\"reason\":\"smalltalk\"}\n```"} ]]
    });
    let req_json = OneShot {
        call_id: "os-2".into(),
        role: RoleName::Triage,
        agent: AgentSpec {
            agent: AgentId("claude-agent-acp".into()),
            model: Some("fast-model".into()),
            thinking: None,
        },
        prompt: "classify".into(),
        data: vec![],
        output_schema: Some(json!({"type": "object", "required": ["action"]})),
    };
    let res2 = run_oneshot(
        &fake_with_kind(AgentKind::ClaudeAgentAcp, json_script),
        &req_json,
        &[],
        DEFAULT_ONESHOT_TIMEOUT,
        &Redactor::new(),
    )
    .await
    .unwrap();
    assert!(!res2.native_tools_unrestricted);
    let parsed: Value = serde_json::from_str(&res2.output).unwrap();
    assert_eq!(parsed["action"], json!("ignore"));

    // 3. D22: agy / pi / generic one-shot is NOT refused; runs with native tools and reports
    //    `native_tools_unrestricted = true` in both OneShotResult and CommandOutcome::OneShot.
    for kind in [AgentKind::Agy, AgentKind::Pi, AgentKind::Generic] {
        let res_u = run_oneshot(
            &fake_with_kind(kind, json!({"turns": [[{"chunk": "triaged"}]]})),
            &req,
            &[],
            DEFAULT_ONESHOT_TIMEOUT,
            &Redactor::new(),
        )
        .await
        .expect("D22: agy/pi/generic one-shot must succeed rather than refuse");
        assert!(
            res_u.native_tools_unrestricted,
            "{kind:?} must report native_tools_unrestricted = true"
        );
        assert_eq!(res_u.output, "triaged");
        assert!(matches!(
            res_u.into_outcome(),
            CommandOutcome::OneShot {
                native_tools_unrestricted: true,
                ..
            }
        ));
    }

    // 4. Mode-switch failure during enforced claude one-shot setup must fail the call (never swallowed).
    let fail_mode_err = run_oneshot(
        &fake_with_kind(
            AgentKind::ClaudeAgentAcp,
            json!({"fail_set_mode": true, "turns": [[{"chunk": "should not run"}]]}),
        ),
        &req,
        &[],
        DEFAULT_ONESHOT_TIMEOUT,
        &Redactor::new(),
    )
    .await
    .expect_err("mode switch failure must abort one-shot");
    assert!(
        fail_mode_err.message.contains("mode switch rejected"),
        "{}",
        fail_mode_err.message
    );
}).await;
}

#[tokio::test]
async fn readonly_enforces_claude_and_runs_d23_normal_mode_for_agy_pi() {
    common::run_bounded("readonly_enforces_claude_and_runs_d23_normal_mode_for_agy_pi", async move {
    let dir = TempDir::new().unwrap();
    let file_in_repo = dir.path().join("README.md");
    let write_target = dir.path().join("evil.txt");
    std::fs::write(&file_in_repo, "repo-contents").unwrap();

    // D23: agy, pi, generic use normal mode + before/after workspace diff audit (`enforced = false`).
    for kind in [AgentKind::Agy, AgentKind::Pi, AgentKind::Generic] {
        let prepared = fake_with_kind(kind, json!({"turns": [[{"chunk": "ok"}]]})).for_read_only();
        assert!(
            !prepared.enforced,
            "{kind:?} read-only must be marked enforced=false (D23)"
        );
        let mut lane = Lane::connect(prepared.patch, dir.path()).await.unwrap();
        lane.new_session(&SessionSpec {
            cwd: dir.path().to_path_buf(),
            mcp_servers: vec![],
            persona: None,
        })
        .await
        .unwrap();
        lane.apply_session_mode(SessionMode::ReadOnly)
            .await
            .expect("D23 normal-mode read-only must succeed for agy/pi/generic");
        let out = lane
            .prompt("patrol", PermissionPolicy::AutoAllowAlways)
            .await;
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.text, "ok");
        lane.shutdown().await;
    }

    // claude-agent-acp read-only enforces silent_read / blocks silent_write AND removes project/local settingSources.
    let script = json!({
        "turns": [[
            {"silent_read": file_in_repo.display().to_string()},
            {"chunk": " | "},
            {"silent_write": {"path": write_target.display().to_string(), "content": "nope"}}
        ]]
    });
    let ro_prepared = fake_with_kind(AgentKind::ClaudeAgentAcp, script).for_read_only();
    assert!(ro_prepared.enforced);
    let mut lane = Lane::connect(ro_prepared.patch, dir.path()).await.unwrap();
    lane.new_session(&SessionSpec {
        cwd: dir.path().to_path_buf(),
        mcp_servers: vec![],
        persona: None,
    })
    .await
    .unwrap();
    let echo_opts = &lane.session_info["_meta"]["echo"]["meta"]["claudeCode"]["options"];
    assert_eq!(echo_opts["settingSources"], json!(["user"]));
    lane.apply_session_mode(SessionMode::ReadOnly)
        .await
        .unwrap();
    let out = lane.prompt("review", PermissionPolicy::ReadOnly).await;
    assert!(out.error.is_none(), "{:?}", out.error);
    assert!(
        out.text.contains("silent_read:repo-contents"),
        "{}",
        out.text
    );
    assert!(out.text.contains("silent_write:blocked"), "{}", out.text);
    assert!(!write_target.exists());
    lane.shutdown().await;

    // Mode-switch failure must NOT be swallowed for enforced read-only sessions either.
    let fail_ro = fake_with_kind(
        AgentKind::ClaudeAgentAcp,
        json!({"fail_set_mode": true, "turns": [[]]}),
    )
    .for_read_only();
    let mut lane2 = Lane::connect(fail_ro.patch, dir.path()).await.unwrap();
    lane2
        .new_session(&SessionSpec {
            cwd: dir.path().to_path_buf(),
            mcp_servers: vec![],
            persona: None,
        })
        .await
        .unwrap();
    assert!(
        lane2
            .apply_session_mode(SessionMode::ReadOnly)
            .await
            .is_err()
    );
    lane2.shutdown().await;
}).await;
}

#[tokio::test]
async fn prompt_timeout_sends_session_cancel_and_send_steer_does_not_block() {
    common::run_bounded(
        "prompt_timeout_sends_session_cancel_and_send_steer_does_not_block",
        async move {
            let dir = TempDir::new().unwrap();
            let marker = dir.path().join("cancelled.flag");
            let hang_script = json!({
                "cancel_marker": marker.display().to_string(),
                "turns": [[ {"hang": true} ]]
            });
            let mut lane = Lane::connect(fake(hang_script), dir.path()).await.unwrap();
            lane.new_session(&SessionSpec {
                cwd: dir.path().to_path_buf(),
                mcp_servers: vec![],
                persona: None,
            })
            .await
            .unwrap();
            let out = lane
                .prompt_blocks(
                    vec![agent_client_protocol::v1::schema::ContentBlock::Text(
                        agent_client_protocol::v1::schema::TextContent::new("hi"),
                    )],
                    PermissionPolicy::AutoAllowAlways,
                    Duration::from_millis(200),
                )
                .await;
            assert!(out.error.as_ref().is_some_and(|e| e.is_timeout));
            // Give fake-acp a brief moment to write the cancel marker upon receiving `session/cancel`.
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(
                marker.exists(),
                "session/cancel must be sent when session/prompt times out"
            );
            lane.shutdown().await;

            // `send_steer` returns immediately on an agy-style `steer_supersedes` turn instead of waiting for turn end.
            let steer_script = json!({
                "steer_supersedes": true,
                "turns": [[ {"chunk": "a"}, {"sleep_ms": 600}, {"chunk": "b"} ]]
            });
            let mut lane2 = Lane::connect(fake(steer_script), dir.path()).await.unwrap();
            lane2
                .new_session(&SessionSpec {
                    cwd: dir.path().to_path_buf(),
                    mcp_servers: vec![],
                    persona: None,
                })
                .await
                .unwrap();
            let h = lane2.handle();
            let steer_task = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(80)).await;
                let t0 = std::time::Instant::now();
                h.send_steer("FAST").await.unwrap();
                t0.elapsed()
            });
            let out2 = lane2.prompt("go", PermissionPolicy::AutoAllowAlways).await;
            let steer_latency = steer_task.await.unwrap();
            assert!(
                steer_latency < Duration::from_millis(250),
                "send_steer must not block for turn completion: {steer_latency:?}"
            );
            assert!(out2.text.contains("steer:FAST"), "{}", out2.text);

            // A steer sent after turn end must return an error immediately and NEVER linger into the next turn.
            let err = lane2
                .handle()
                .send_steer("LATE_STEER")
                .await
                .expect_err("send_steer between turns must fail");
            assert!(
                err.message.contains("turn ended"),
                "unexpected error: {}",
                err.message
            );
            let out3 = lane2
                .prompt("clean turn", PermissionPolicy::AutoAllowAlways)
                .await;
            assert!(
                !out3.text.contains("LATE_STEER"),
                "stale steer leaked into next turn: {}",
                out3.text
            );
            lane2.shutdown().await;
        },
    )
    .await;
}
