//! End-to-end `/node/v1` integration tests over a loopback `ut-relay`-compatible ciphertext
//! WebSocket relay (`NoiseHandshake` + `SecureChannel` + `Envelope::validate_wire_header`):
//! - Noise NK + Ed25519 `AuthChallenge`/`AuthProof` (`auth_transcript`) + `NodeHello`/`NodeWelcome`
//! - Proactive `Probes` + `Version` (with non-empty `externals` via `ExternalPinStore`) on connect
//! - Hub refusal (`WrongHub`) fails explicitly without silent switch (G5)
//! - Unknown future `HubToNode` variant is tolerated; unknown `NodeCmd` returns `Rejected`
//! - `RulesSync` sent twice verifying idempotency, `ProjectWatch`, `Probe`, `OneShot` (refusing
//!   `pi`/`agy`, accepting `claude-agent-acp` with `HubToNode::Blob` data payload & missing-blob
//!   rejection), `StartSession(ReadOnly)` refusing `agy`, `Answer` & `TurnInput.attachments`
//!   explicitly rejected
//! - `StartSession` -> `Prompt` (rotating bridge token + rejecting overlapping non-interject
//!   `Prompt` + unique snapshot seq) -> `RunCommand` -> `Compact` -> `Release` -> `SeatRevoke`
//! - Short `heartbeat_ms`/`lease_ms` daemon-level tests: `Heartbeat` + `HeartbeatAck`, disconnect
//!   -> independent lease expiry (`StopReason::Fenced`) -> `Welcome { seat: None }` (`AwaitingEpoch`)
//!   staying fenced until `HeartbeatAck { epoch: 1 }` delivers `Fenced` & unfences ->
//!   `HeartbeatAck { epoch: 2 }` emitting `StaleReport` & shutting down the lane
//! - Mid-turn `Prompt(interject=true)` (non-blocking with `steer_supersedes: true`) & mid-turn
//!   `Cancel` without blocking heartbeats
//! - Per-lane hub-confirmed `progress_update` isolation (rejected MCP call ignored; lane A never
//!   pollutes lane B)
//! - >1 MiB `BlobPut` 64 KiB streaming + incremental SHA-256 verification (G3)
//! - `HubMcpBridge` per-lane forwarding, token rotation, and `clear_token` run boundary enforcement

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use ut_node::acp::patch::{AgentKind, AgentPatch};
use ut_node::bridge::{ForwardedMcpCall, HubMcpBridge};
use ut_node::daemon::{DEFAULT_RUN_COMMAND_TIMEOUT, NodeConfig, NodeRuntime};
use ut_node::progress::RolloverConfig;
use ut_node::relay_link::{BlobReceiver, LinkError, NodeIdentity, RelayLink};
use ut_node::rules::hash_rules_text;
use ut_node::supervisor::SupervisorConfig;
use ut_protocol::PROTOCOL_VERSION;
use ut_protocol::api::BlobChunk;
use ut_protocol::api::types::{
    AgentId, AgentSlot, AgentSpec, AuthChallenge, BlobRef, DeviceId, HandoffId, HandshakeRefusal,
    HubId, InputId, LaneId, RefusalReason, RoleName, RunId, SecretToken,
};
use ut_protocol::frame::{ChannelId, Envelope, EnvelopeKind, MAX_ENVELOPE_BYTES, SecureChannel};
use ut_protocol::node::{
    AgentEvent, BridgeGrant, CommandOutcome, CommandResult, Fence, HubToNode, Injection,
    ManagedRules, McpResult, NodeCmd, NodeCommand, NodeFrame, NodeWelcome, OneShot, SeatGrant,
    SessionMode, StartSession, StopReason, TurnInput, WaitAnswer, WorkdirSpec,
};
use ut_protocol::noise::{NoiseHandshake, StaticKeypair};

type ServerWs = WebSocketStream<TcpStream>;

/// Minimal loopback ciphertext relay matching `ut-relay` (`/v1/channel/<hex>` + wire header check),
/// kept inside tests so `ut-node` respects the 12 §7 boundary (workspace dep = `ut-protocol` only).
async fn start_loopback_relay() -> (SocketAddr, oneshot::Sender<()>) {
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    let waiting: Arc<Mutex<HashMap<ChannelId, oneshot::Sender<ServerWs>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                Ok((stream, _)) = listener.accept() => {
                    let waiting = waiting.clone();
                    tokio::spawn(async move {
                        let mut cid_opt = None;
                        let mut cfg = WebSocketConfig::default();
                        cfg.max_message_size = Some(MAX_ENVELOPE_BYTES);
                        cfg.max_frame_size = Some(MAX_ENVELOPE_BYTES);
                        let Ok(ws) = tokio_tungstenite::accept_hdr_async_with_config(
                            stream,
                            |req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                             resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                                let cid: ChannelId = req
                                    .uri()
                                    .path()
                                    .strip_prefix("/v1/channel/")
                                    .unwrap()
                                    .parse()
                                    .unwrap();
                                cid_opt = Some(cid);
                                Ok(resp)
                            },
                            Some(cfg),
                        )
                        .await else { return };
                        let cid = cid_opt.unwrap();
                        let partner = {
                            let mut map = waiting.lock().unwrap();
                            if let Some(tx) = map.remove(&cid) {
                                let _ = tx.send(ws);
                                return;
                            } else {
                                let (tx, rx) = oneshot::channel();
                                map.insert(cid, tx);
                                rx
                            }
                        };
                        let Ok(ws_b) = partner.await else { return };
                        let (mut sink_a, mut stream_a) = ws.split();
                        let (mut sink_b, mut stream_b) = ws_b.split();
                        let a2b = async {
                            while let Some(Ok(Message::Binary(b))) = stream_a.next().await {
                                Envelope::validate_wire_header(&b, cid).expect("valid envelope");
                                if sink_b.send(Message::Binary(b)).await.is_err() {
                                    break;
                                }
                            }
                        };
                        let b2a = async {
                            while let Some(Ok(Message::Binary(b))) = stream_b.next().await {
                                Envelope::validate_wire_header(&b, cid).expect("valid envelope");
                                if sink_a.send(Message::Binary(b)).await.is_err() {
                                    break;
                                }
                            }
                        };
                        tokio::select! { _ = a2b => {}, _ = b2a => {} }
                    });
                }
            }
        }
    });
    (addr, stop_tx)
}

/// Fake hub responder endpoint over the ciphertext relay.
struct FakeHubConn {
    ws: WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
    chan: SecureChannel,
}

impl FakeHubConn {
    async fn accept(url: &str, cid: ChannelId, kp: &StaticKeypair) -> Self {
        let mut cfg = WebSocketConfig::default();
        cfg.max_message_size = Some(MAX_ENVELOPE_BYTES);
        cfg.max_frame_size = Some(MAX_ENVELOPE_BYTES);
        let (mut ws, _) = tokio_tungstenite::connect_async_with_config(url, Some(cfg), false)
            .await
            .unwrap();
        let mut hs = NoiseHandshake::new_responder(kp).unwrap();
        let m1 = loop {
            if let Some(Ok(Message::Binary(b))) = ws.next().await {
                break Envelope::decode(&b).unwrap();
            }
        };
        hs.read_message(&m1.payload).unwrap();
        let m2 = hs.write_message(&[]).unwrap();
        let env2 = Envelope::new(EnvelopeKind::Handshake, cid, 1, m2).unwrap();
        ws.send(Message::Binary(env2.encode().unwrap().into()))
            .await
            .unwrap();
        let chan = SecureChannel::new(cid, hs.into_transport().unwrap());
        Self { ws, chan }
    }

    async fn send_json(&mut self, value: &Value) {
        let bytes = serde_json::to_vec(value).unwrap();
        for env in self.chan.seal_message(&bytes).unwrap() {
            self.ws
                .send(Message::Binary(env.encode().unwrap().into()))
                .await
                .unwrap();
        }
    }

    async fn send(&mut self, frame: &HubToNode) {
        self.send_json(&serde_json::to_value(frame).unwrap()).await;
    }

    async fn recv(&mut self) -> NodeFrame {
        loop {
            let msg = self.ws.next().await.unwrap().unwrap();
            if let Message::Binary(b) = msg {
                let env = Envelope::decode(&b).unwrap();
                if let Some(pt) = self.chan.open_envelope(&env).unwrap() {
                    return serde_json::from_slice(&pt).unwrap();
                }
            }
        }
    }

    async fn close(mut self) {
        let _ = self.ws.close(None).await;
    }
}

fn fake(kind: AgentKind, script: Value) -> AgentPatch {
    let mut p = AgentPatch::generic(env!("CARGO_BIN_EXE_fake-acp"), vec![]);
    p.kind = kind;
    p.set_env
        .push(("FAKE_ACP_SCRIPT".into(), script.to_string()));
    p
}

fn init_git_repo(dir: &Path) {
    let run = |args: &[&str]| {
        let o = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success());
    };
    run(&["init", "-q"]);
    run(&["config", "user.name", "tester"]);
    run(&["config", "user.email", "ut@localhost"]);
    std::fs::write(dir.join("hello.txt"), "v1\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-qm", "init"]);
}

async fn next_result(hub: &mut FakeHubConn) -> CommandResult {
    loop {
        match hub.recv().await {
            NodeFrame::Result(r) => return r,
            NodeFrame::Heartbeat(_) | NodeFrame::Probes { .. } | NodeFrame::Version(_) => continue,
            other => panic!("expected CommandResult, got {other:?}"),
        }
    }
}

async fn handshake_welcome(
    hub: &mut FakeHubConn,
    expected_pub: &str,
    hub_id: &HubId,
    device_id: &DeviceId,
    heartbeat_ms: u32,
    lease_ms: u32,
    seat: Option<SeatGrant>,
) {
    let hello = match hub.recv().await {
        NodeFrame::Hello(h) => h,
        other => panic!("expected Hello: {other:?}"),
    };
    assert_eq!(hello.hello.protocol, PROTOCOL_VERSION);

    let nonce_b64 = B64.encode([0x5au8; 32]);
    hub.send(&HubToNode::Challenge(AuthChallenge {
        hub_id: hub_id.clone(),
        nonce: nonce_b64.clone(),
    }))
    .await;

    let auth = match hub.recv().await {
        NodeFrame::Auth(a) => a,
        other => panic!("expected Auth: {other:?}"),
    };
    assert_eq!(auth.device_id, *device_id);
    NodeIdentity::verify_auth(
        expected_pub,
        hub.chan.handshake_hash(),
        hub_id,
        &nonce_b64,
        &auth.signature,
    )
    .expect("Ed25519 auth_transcript signature must verify");

    hub.send(&HubToNode::Welcome(NodeWelcome {
        hub_id: hub_id.clone(),
        protocol: PROTOCOL_VERSION,
        device_id: device_id.clone(),
        heartbeat_ms,
        lease_ms,
        seat,
    }))
    .await;
}

fn make_blob_chunk(data: &[u8]) -> (BlobRef, BlobChunk) {
    let mut h = Sha256::new();
    h.update(data);
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let blob_ref = BlobRef(format!("blob:{hex}"));
    let chunk = BlobChunk {
        blob: blob_ref.clone(),
        offset: 0,
        total: data.len() as u64,
        data: B64.encode(data),
        done: true,
    };
    (blob_ref, chunk)
}

#[tokio::test]
async fn node_v1_full_lifecycle_over_noise_relay_with_fake_acp() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let cache = tmp.path().join("cache");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);
    std::fs::write(repo.join("ut-project.yaml"), "name: demo-project\n").unwrap();

    let (relay_addr, _relay_stop) = start_loopback_relay().await;
    let hub_kp = StaticKeypair::generate().unwrap();
    let cid = ChannelId::random().unwrap();
    let url = format!("ws://{relay_addr}/v1/channel/{cid}");

    let identity = NodeIdentity::load_or_create(&cache.join("node.key")).unwrap();
    let expected_pub = identity.public_key_b64();
    let hub_id = HubId("hub_test_01".into());
    let device_id = DeviceId("dev_node_mac".into());

    let hub_url = url.clone();
    let hub_id_c = hub_id.clone();
    let dev_id_c = device_id.clone();
    let repo_str = repo.display().to_string();
    let hub_kp_task = hub_kp.clone();
    let hub_task = tokio::spawn(async move {
        let mut hub = FakeHubConn::accept(&hub_url, cid, &hub_kp_task).await;

        let grant = SeatGrant {
            epoch: 1,
            slot: AgentSlot::Primary,
            agent: AgentSpec {
                agent: AgentId("agy".into()),
                model: None,
            },
            handoff: HandoffId("ho-1".into()),
        };
        handshake_welcome(
            &mut hub,
            &expected_pub,
            &hub_id_c,
            &dev_id_c,
            60_000,
            45_000,
            Some(grant),
        )
        .await;

        // 1. I & Q: Node proactively sends Probes + Version (with non-empty externals) on connect!
        let mut saw_probes = false;
        let mut saw_version = false;
        while !(saw_probes && saw_version) {
            match hub.recv().await {
                NodeFrame::Probes { agents } => {
                    assert!(agents.len() >= 3, "expected all configured agents probed");
                    assert!(
                        agents
                            .iter()
                            .any(|p| p.agent == AgentId("agy".into()) && p.ready)
                    );
                    saw_probes = true;
                }
                NodeFrame::Version(v) => {
                    assert!(
                        !v.externals.is_empty(),
                        "VersionReport.externals must be populated from ExternalPinStore"
                    );
                    saw_version = true;
                }
                NodeFrame::Heartbeat(_) => {}
                other => panic!("unexpected frame while waiting for connect probes: {other:?}"),
            }
        }

        // 2. Unknown future HubToNode variant is tolerated and skipped.
        hub.send_json(&json!({ "t": "future_hub_feature_v99", "foo": 123 }))
            .await;

        // 2b. Unknown future NodeCmd variant returns CommandOutcome::Rejected (not silently dropped).
        hub.send_json(&json!({
            "t": "command",
            "id": "cmd-unknown-v99",
            "cmd": { "cmd": "future_cmd_v99", "arg": 1 }
        }))
        .await;
        let res = next_result(&mut hub).await;
        assert_eq!(res.id, "cmd-unknown-v99");
        assert!(
            matches!(res.outcome, CommandOutcome::Rejected { ref reason } if reason.contains("future_cmd_v99")),
            "expected Rejected for unknown NodeCmd: {res:?}"
        );

        // 3. RulesSync sent TWICE with the same id -> idempotency returns cached outcome.
        let rules_text = "Keep replies short.";
        let rules_hash = hash_rules_text(rules_text);
        let rules_cmd = HubToNode::Command(NodeCommand {
            id: "cmd-rules".into(),
            cmd: NodeCmd::RulesSync(ManagedRules {
                hash: rules_hash.clone(),
                text: rules_text.into(),
            }),
        });
        hub.send(&rules_cmd).await;
        let res1 = next_result(&mut hub).await;
        assert_eq!(res1.id, "cmd-rules");
        assert!(
            matches!(res1.outcome, CommandOutcome::RulesSynced { ref hash, .. } if hash == &rules_hash)
        );
        hub.send(&rules_cmd).await;
        let res2 = next_result(&mut hub).await;
        assert_eq!(res2.id, "cmd-rules");
        assert_eq!(res2.outcome, res1.outcome, "cmd-rules must be idempotent");

        // 4. ProjectWatch reads ut-project.yaml.
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-proj".into(),
            cmd: NodeCmd::ProjectWatch {
                root_path: repo_str.clone(),
            },
        }))
        .await;
        let res = next_result(&mut hub).await;
        assert!(matches!(
            res.outcome,
            CommandOutcome::ProjectFile(ref pf) if pf.text.as_deref() == Some("name: demo-project\n")
        ));

        // 5. Probe + OneShot security & blob checks (F & R).
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-probe".into(),
            cmd: NodeCmd::Probe {
                agent: AgentSpec {
                    agent: AgentId("agy".into()),
                    model: None,
                },
            },
        }))
        .await;
        let res = next_result(&mut hub).await;
        assert!(matches!(
            res.outcome,
            CommandOutcome::Probe { ok: true, .. }
        ));

        // F: pi and agy must be REJECTED for OneShot (cannot truly disable native tools).
        for disallowed in ["pi", "agy"] {
            hub.send(&HubToNode::Command(NodeCommand {
                id: format!("cmd-oneshot-deny-{disallowed}"),
                cmd: NodeCmd::OneShot(OneShot {
                    call_id: format!("os-deny-{disallowed}"),
                    role: RoleName::Triage,
                    agent: AgentSpec {
                        agent: AgentId(disallowed.into()),
                        model: None,
                    },
                    prompt: "triage".into(),
                    data: vec![],
                    output_schema: None,
                }),
            }))
            .await;
            let res = next_result(&mut hub).await;
            assert!(
                matches!(res.outcome, CommandOutcome::Rejected { .. }),
                "{disallowed} must be rejected for OneShot, got {res:?}"
            );
        }

        // R: OneShot referencing an unreceived blob must be REJECTED (not silently passed &[]).
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-oneshot-missing-blob".into(),
            cmd: NodeCmd::OneShot(OneShot {
                call_id: "os-missing".into(),
                role: RoleName::Triage,
                agent: AgentSpec {
                    agent: AgentId("claude-agent-acp".into()),
                    model: None,
                },
                prompt: "triage".into(),
                data: vec![BlobRef("blob:0000".into())],
                output_schema: None,
            }),
        }))
        .await;
        let res = next_result(&mut hub).await;
        assert!(matches!(res.outcome, CommandOutcome::Rejected { .. }));

        // R + F: Send HubToNode::Blob first, then OneShot on claude-agent-acp succeeds!
        let (blob_ref, blob_chunk) = make_blob_chunk(b"untrusted email body");
        hub.send(&HubToNode::Blob(blob_chunk)).await;
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-oneshot-ok".into(),
            cmd: NodeCmd::OneShot(OneShot {
                call_id: "os-e2e".into(),
                role: RoleName::Triage,
                agent: AgentSpec {
                    agent: AgentId("claude-agent-acp".into()),
                    model: None,
                },
                prompt: "triage".into(),
                data: vec![blob_ref],
                output_schema: None,
            }),
        }))
        .await;
        let res = next_result(&mut hub).await;
        assert!(matches!(
            res.outcome,
            CommandOutcome::OneShot { ref call_id, ref output, .. }
                if call_id == "os-e2e" && output == "triaged-ok"
        ));

        // G: StartSession(ReadOnly) on agy must be REJECTED.
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-start-ro-deny".into(),
            cmd: NodeCmd::StartSession(Box::new(StartSession {
                fence: Fence {
                    lane: LaneId("patrol:1".into()),
                    run: RunId("run-ro".into()),
                    attempt: 1,
                    epoch: None,
                },
                role: RoleName::Patrol,
                agent: AgentSpec {
                    agent: AgentId("agy".into()),
                    model: None,
                },
                mode: SessionMode::ReadOnly,
                workdir: WorkdirSpec {
                    path: Some(repo_str.clone()),
                    remote: None,
                    branch: None,
                    worktree: false,
                },
                resume: None,
                injection: Injection {
                    system: "Read-only patrol.".into(),
                    resume_context: None,
                },
                bridge: BridgeGrant {
                    token: SecretToken("ut1.ro.secret".into()),
                    expires_at: 9_999_999_999_000,
                },
                input: TurnInput {
                    text: "check".into(),
                    attachments: vec![],
                    inputs: vec![],
                },
                headless: false,
            })),
        }))
        .await;
        let res = next_result(&mut hub).await;
        assert!(
            matches!(res.outcome, CommandOutcome::Rejected { .. }),
            "agy ReadOnly must be rejected: {res:?}"
        );

        // R: Answer must return Rejected (not silent Ok).
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-answer".into(),
            cmd: NodeCmd::Answer {
                fence: Fence {
                    lane: LaneId("console:main".into()),
                    run: RunId("run-1".into()),
                    attempt: 1,
                    epoch: Some(1),
                },
                request_id: "q-1".into(),
                answer: WaitAnswer::Reply { text: "yes".into() },
            },
        }))
        .await;
        let res = next_result(&mut hub).await;
        assert!(matches!(res.outcome, CommandOutcome::Rejected { .. }));

        // 6. StartSession on seat lane (epoch=1) -> SessionStarted + MessageChunk + TurnEnded (with snapshot 1).
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-start".into(),
            cmd: NodeCmd::StartSession(Box::new(StartSession {
                fence: Fence {
                    lane: LaneId("console:main".into()),
                    run: RunId("run-1".into()),
                    attempt: 1,
                    epoch: Some(1),
                },
                role: RoleName::Main,
                agent: AgentSpec {
                    agent: AgentId("agy".into()),
                    model: None,
                },
                mode: SessionMode::Widest,
                workdir: WorkdirSpec {
                    path: Some(repo_str.clone()),
                    remote: None,
                    branch: None,
                    worktree: false,
                },
                resume: None,
                injection: Injection {
                    system: "You are UT main.".into(),
                    resume_context: None,
                },
                bridge: BridgeGrant {
                    token: SecretToken("ut1.run1.secret".into()),
                    expires_at: 9_999_999_999_000,
                },
                input: TurnInput {
                    text: "hello from hub".into(),
                    attachments: vec![],
                    inputs: vec![],
                },
                headless: false,
            })),
        }))
        .await;

        let mut saw_started = false;
        let mut saw_message = false;
        let mut snap1_ref = None;
        let mut saw_cmd_ok = false;
        while !(saw_started && saw_message && snap1_ref.is_some() && saw_cmd_ok) {
            match hub.recv().await {
                NodeFrame::Result(r) if r.id == "cmd-start" => {
                    assert!(matches!(r.outcome, CommandOutcome::Ok));
                    saw_cmd_ok = true;
                }
                NodeFrame::Event(ef) => match ef.event {
                    AgentEvent::SessionStarted { .. } => saw_started = true,
                    AgentEvent::MessageChunk { text, .. } if text.contains("hello-back") => {
                        saw_message = true
                    }
                    AgentEvent::TurnEnded {
                        snapshot: Some(snap),
                        ..
                    } => {
                        assert!(snap.git_ref.starts_with("refs/ut/snap/"));
                        snap1_ref = Some(snap.git_ref);
                    }
                    _ => {}
                },
                NodeFrame::Heartbeat(_) | NodeFrame::Probes { .. } | NodeFrame::Version(_) => {}
                other => panic!("unexpected frame during StartSession: {other:?}"),
            }
        }

        // 7. Follow-up Prompt(interject=false) rotates bridge token & produces distinct snapshot seq (O & S).
        // First verify attachments are rejected (R).
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-prompt-attach".into(),
            cmd: NodeCmd::Prompt {
                fence: Fence {
                    lane: LaneId("console:main".into()),
                    run: RunId("run-attach".into()),
                    attempt: 1,
                    epoch: Some(1),
                },
                input: TurnInput {
                    text: "see file".into(),
                    attachments: vec![BlobRef("blob:abcd".into())],
                    inputs: vec![],
                },
                interject: false,
                bridge: None,
            },
        }))
        .await;
        let res = next_result(&mut hub).await;
        assert!(matches!(res.outcome, CommandOutcome::Rejected { .. }));

        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-prompt-2".into(),
            cmd: NodeCmd::Prompt {
                fence: Fence {
                    lane: LaneId("console:main".into()),
                    run: RunId("run-2".into()),
                    attempt: 1,
                    epoch: Some(1),
                },
                input: TurnInput {
                    text: "second turn".into(),
                    attachments: vec![],
                    inputs: vec![],
                },
                interject: false,
                bridge: Some(BridgeGrant {
                    token: SecretToken("ut1.run2.secret".into()),
                    expires_at: 9_999_999_999_000,
                }),
            },
        }))
        .await;

        let mut saw_p2_ok = false;
        let mut snap2_ref = None;
        while !(saw_p2_ok && snap2_ref.is_some()) {
            match hub.recv().await {
                NodeFrame::Result(r) if r.id == "cmd-prompt-2" => {
                    assert!(matches!(r.outcome, CommandOutcome::Ok));
                    saw_p2_ok = true;
                }
                NodeFrame::Event(ef) => {
                    if let AgentEvent::TurnEnded {
                        snapshot: Some(snap),
                        ..
                    } = ef.event
                    {
                        assert_eq!(ef.fence.run, RunId("run-2".into()));
                        snap2_ref = Some(snap.git_ref);
                    }
                }
                NodeFrame::Heartbeat(_) => {}
                other => panic!("unexpected frame during Prompt 2: {other:?}"),
            }
        }
        assert_ne!(
            snap1_ref, snap2_ref,
            "turn 2 snapshot must not overwrite turn 1 snapshot"
        );

        // 8. RunCommand executes asynchronously and emits CommandOutput.
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-exec".into(),
            cmd: NodeCmd::RunCommand {
                fence: Fence {
                    lane: LaneId("console:main".into()),
                    run: RunId("run-exec".into()),
                    attempt: 1,
                    epoch: Some(1),
                },
                command: "echo ut-exec-ok".into(),
                cwd: repo_str.clone(),
            },
        }))
        .await;
        let mut saw_exec_ok = false;
        let mut saw_exec_out = false;
        while !(saw_exec_ok && saw_exec_out) {
            match hub.recv().await {
                NodeFrame::Result(r) if r.id == "cmd-exec" => {
                    assert!(matches!(r.outcome, CommandOutcome::Ok));
                    saw_exec_ok = true;
                }
                NodeFrame::Event(ef) => {
                    if let AgentEvent::CommandOutput { text, exit_code } = ef.event {
                        assert!(text.contains("ut-exec-ok"), "{text}");
                        assert_eq!(exit_code, Some(0));
                        saw_exec_out = true;
                    }
                }
                NodeFrame::Heartbeat(_) => {}
                other => panic!("unexpected frame during RunCommand: {other:?}"),
            }
        }

        // 9. Compact rolls over / compacts on active lane and reports new SessionStarted (L).
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-compact".into(),
            cmd: NodeCmd::Compact {
                fence: Fence {
                    lane: LaneId("console:main".into()),
                    run: RunId("run-2".into()),
                    attempt: 1,
                    epoch: Some(1),
                },
            },
        }))
        .await;
        let mut saw_compact_ok = false;
        let mut saw_compact_session_started = false;
        while !saw_compact_ok {
            match hub.recv().await {
                NodeFrame::Result(r) if r.id == "cmd-compact" => {
                    assert!(matches!(r.outcome, CommandOutcome::Ok), "{r:?}");
                    saw_compact_ok = true;
                }
                NodeFrame::Event(ef) => {
                    if let AgentEvent::SessionStarted { .. } = ef.event {
                        saw_compact_session_started = true;
                    }
                }
                NodeFrame::Heartbeat(_) => {}
                other => panic!("unexpected frame during Compact: {other:?}"),
            }
        }
        assert!(
            saw_compact_session_started,
            "rollover Compact must report updated SessionStarted (review item L)"
        );

        // 10. SeatRevoke(epoch=1) -> emits StaleReport with 2 completed turns.
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-revoke".into(),
            cmd: NodeCmd::SeatRevoke { epoch: 1 },
        }))
        .await;
        let mut saw_stale = false;
        let mut saw_revoke_ok = false;
        while !(saw_stale && saw_revoke_ok) {
            match hub.recv().await {
                NodeFrame::StaleReport(sr) => {
                    assert_eq!(sr.epoch, 1);
                    assert_eq!(sr.turns.len(), 2);
                    saw_stale = true;
                }
                NodeFrame::Result(r) if r.id == "cmd-revoke" => saw_revoke_ok = true,
                NodeFrame::Heartbeat(_) => {}
                _ => {}
            }
        }

        // 11. Release on already-revoked or non-existent lane is idempotent Ok.
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-release".into(),
            cmd: NodeCmd::Release {
                fence: Fence {
                    lane: LaneId("console:main".into()),
                    run: RunId("run-2".into()),
                    attempt: 1,
                    epoch: Some(1),
                },
            },
        }))
        .await;
        let res = next_result(&mut hub).await;
        assert!(matches!(res.outcome, CommandOutcome::Ok));
    });

    let mut agents = HashMap::new();
    agents.insert(
        AgentId("agy".into()),
        fake(
            AgentKind::Agy,
            json!({
                "turns": [
                    [ {"chunk": "hello-back"} ],
                    [ {"chunk": "second-turn-ok"} ]
                ]
            }),
        ),
    );
    agents.insert(
        AgentId("claude-agent-acp".into()),
        fake(
            AgentKind::ClaudeAgentAcp,
            json!({ "turns": [[ {"chunk": "triaged-ok"} ]] }),
        ),
    );
    agents.insert(
        AgentId("pi".into()),
        fake(
            AgentKind::Pi,
            json!({ "turns": [[ {"chunk": "should-never-run"} ]] }),
        ),
    );
    let mut runtime = NodeRuntime::new(NodeConfig {
        platform: "macos".into(),
        home_dir: home,
        cache_dir: cache,
        node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
        expect_hub: Some(hub_id),
        headless: false,
        agents,
        supervisor: SupervisorConfig::default(),
        rollover: RolloverConfig::default(),
        run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
        probe_on_connect: true,
    });

    let hello = runtime.build_hello(false).await;
    let mut link = RelayLink::connect(&url, cid, hub_kp.public_key())
        .await
        .unwrap();
    let welcome = link
        .authenticate(hello, device_id, &identity)
        .await
        .unwrap();

    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let node_task = tokio::spawn(async move {
        let _ = runtime.run_loop(&mut link, welcome, shutdown_rx).await;
        runtime.shutdown_all().await;
        link.close().await;
    });

    tokio::time::timeout(Duration::from_secs(20), hub_task)
        .await
        .expect("hub task timed out")
        .unwrap();
    let _ = shutdown_tx.send(());
    let _ = node_task.await;
}

#[tokio::test]
async fn daemon_heartbeat_lease_fence_reconnect_and_epoch_revocation() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let cache = tmp.path().join("cache");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);

    let (relay_addr, _relay_stop) = start_loopback_relay().await;
    let hub_kp = StaticKeypair::generate().unwrap();
    let cid1 = ChannelId::random().unwrap();
    let url1 = format!("ws://{relay_addr}/v1/channel/{cid1}");
    let cid2 = ChannelId::random().unwrap();
    let url2 = format!("ws://{relay_addr}/v1/channel/{cid2}");

    let identity = NodeIdentity::load_or_create(&cache.join("node.key")).unwrap();
    let expected_pub = identity.public_key_b64();
    let hub_id = HubId("hub_lease_01".into());
    let device_id = DeviceId("dev_node_lease".into());

    let mut agents = HashMap::new();
    agents.insert(
        AgentId("agy".into()),
        fake(
            AgentKind::Agy,
            json!({
                "turns": [
                    [ {"chunk": "working..."}, {"sleep_ms": 5000}, {"chunk": "never"} ],
                    [ {"chunk": "after-unfence-ok"} ]
                ]
            }),
        ),
    );
    let mut runtime = NodeRuntime::new(NodeConfig {
        platform: "macos".into(),
        home_dir: home,
        cache_dir: cache,
        node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
        expect_hub: Some(hub_id.clone()),
        headless: false,
        agents,
        supervisor: SupervisorConfig::default(),
        rollover: RolloverConfig::default(),
        run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
        probe_on_connect: false,
    });

    // --- Connection 1: short heartbeat_ms=80, lease_ms=250 ---
    let hub_kp1 = hub_kp.clone();
    let url1_c = url1.clone();
    let hub_id1 = hub_id.clone();
    let dev_id1 = device_id.clone();
    let pub1 = expected_pub.clone();
    let repo_str = repo.display().to_string();
    let hub1_task = tokio::spawn(async move {
        let mut hub = FakeHubConn::accept(&url1_c, cid1, &hub_kp1).await;
        handshake_welcome(
            &mut hub,
            &pub1,
            &hub_id1,
            &dev_id1,
            80,
            250,
            Some(SeatGrant {
                epoch: 1,
                slot: AgentSlot::Primary,
                agent: AgentSpec {
                    agent: AgentId("agy".into()),
                    model: None,
                },
                handoff: HandoffId("ho-lease".into()),
            }),
        )
        .await;

        // Start a long turn (5s sleep).
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-start".into(),
            cmd: NodeCmd::StartSession(Box::new(StartSession {
                fence: Fence {
                    lane: LaneId("console:main".into()),
                    run: RunId("run-long".into()),
                    attempt: 1,
                    epoch: Some(1),
                },
                role: RoleName::Main,
                agent: AgentSpec {
                    agent: AgentId("agy".into()),
                    model: None,
                },
                mode: SessionMode::Widest,
                workdir: WorkdirSpec {
                    path: Some(repo_str),
                    remote: None,
                    branch: None,
                    worktree: false,
                },
                resume: None,
                injection: Injection {
                    system: "sys".into(),
                    resume_context: None,
                },
                bridge: BridgeGrant {
                    token: SecretToken("ut1.lease1.secret".into()),
                    expires_at: 9_999_999_999_000,
                },
                input: TurnInput {
                    text: "long task".into(),
                    attachments: vec![],
                    inputs: vec![],
                },
                headless: false,
            })),
        }))
        .await;

        // Verify real Heartbeat arrives with busy=true & fence=run-long (T), reply HeartbeatAck once,
        // wait for first chunk, then DROP the connection!
        let mut saw_hb_busy = false;
        let mut saw_chunk = false;
        while !(saw_hb_busy && saw_chunk) {
            match hub.recv().await {
                NodeFrame::Heartbeat(hb) => {
                    if hb
                        .sessions
                        .iter()
                        .any(|s| s.busy && s.fence.run == RunId("run-long".into()))
                    {
                        saw_hb_busy = true;
                    }
                    hub.send(&HubToNode::HeartbeatAck {
                        ts: hb.ts,
                        epoch: 1,
                    })
                    .await;
                }
                NodeFrame::Event(ef) => {
                    if let AgentEvent::MessageChunk { text, .. } = ef.event
                        && text.contains("working")
                    {
                        saw_chunk = true;
                    }
                }
                NodeFrame::Result(_) => {}
                other => panic!("unexpected frame on conn1: {other:?}"),
            }
        }
        // Drop connection while turn is running!
        hub.close().await;
    });

    let mut link1 = RelayLink::connect(&url1, cid1, hub_kp.public_key())
        .await
        .unwrap();
    let w1 = link1
        .authenticate(
            runtime.build_hello(false).await,
            device_id.clone(),
            &identity,
        )
        .await
        .unwrap();
    let (_sd1_tx, sd1_rx) = oneshot::channel();
    let run1_res = runtime.run_loop(&mut link1, w1, sd1_rx).await;
    assert!(run1_res.is_err(), "link1 should terminate when hub drops");
    hub1_task.await.unwrap();

    // Wait > lease_ms (250ms) WHILE DISCONNECTED: independent lease watcher must fence & cancel
    // the in-flight turn and buffer TurnEnded { stop_reason: StopReason::Fenced }! (D & E)
    tokio::time::sleep(Duration::from_millis(500)).await;

    // --- Connection 2: Welcome with seat: None (AwaitingEpoch!) -> HeartbeatAck(epoch=1) unfences
    // and delivers buffered Fenced -> new Prompt succeeds -> HeartbeatAck(epoch=2) revokes & emits StaleReport! ---
    let hub_kp2 = hub_kp.clone();
    let url2_c = url2.clone();
    let hub_id2 = hub_id.clone();
    let dev_id2 = device_id.clone();
    let pub2 = expected_pub.clone();
    let hub2_task = tokio::spawn(async move {
        let mut hub = FakeHubConn::accept(&url2_c, cid2, &hub_kp2).await;
        // C: Reconnect with seat: None -> AwaitingEpoch.
        handshake_welcome(&mut hub, &pub2, &hub_id2, &dev_id2, 80, 250, None).await;

        // Node MUST send Heartbeat first (NOT leak buffered Fenced event before ack!).
        let first_hb = match hub.recv().await {
            NodeFrame::Heartbeat(hb) => hb,
            other => panic!("expected immediate Heartbeat in AwaitingEpoch, got {other:?}"),
        };
        // Acknowledge epoch=1 -> unfences lane & flushes buffered TurnEnded { Fenced }!
        hub.send(&HubToNode::HeartbeatAck {
            ts: first_hb.ts,
            epoch: 1,
        })
        .await;

        let mut saw_fenced = false;
        while !saw_fenced {
            match hub.recv().await {
                NodeFrame::Event(ef) => {
                    if let AgentEvent::TurnEnded {
                        stop_reason: StopReason::Fenced,
                        ..
                    } = ef.event
                    {
                        assert_eq!(ef.fence.run, RunId("run-long".into()));
                        saw_fenced = true;
                    }
                }
                NodeFrame::Heartbeat(hb) => {
                    hub.send(&HubToNode::HeartbeatAck {
                        ts: hb.ts,
                        epoch: 1,
                    })
                    .await;
                }
                other => panic!("unexpected frame waiting for Fenced: {other:?}"),
            }
        }

        // D: After LeaseRenewed unfenced the lane, a new Prompt on the same lane must SUCCEED!
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-after-unfence".into(),
            cmd: NodeCmd::Prompt {
                fence: Fence {
                    lane: LaneId("console:main".into()),
                    run: RunId("run-after".into()),
                    attempt: 1,
                    epoch: Some(1),
                },
                input: TurnInput {
                    text: "continue after unfence".into(),
                    attachments: vec![],
                    inputs: vec![],
                },
                interject: false,
                bridge: Some(BridgeGrant {
                    token: SecretToken("ut1.lease2.secret".into()),
                    expires_at: 9_999_999_999_000,
                }),
            },
        }))
        .await;

        let mut saw_after_ok = false;
        let mut saw_after_ended = false;
        while !(saw_after_ok && saw_after_ended) {
            match hub.recv().await {
                NodeFrame::Result(r) if r.id == "cmd-after-unfence" => {
                    assert!(matches!(r.outcome, CommandOutcome::Ok), "{r:?}");
                    saw_after_ok = true;
                }
                NodeFrame::Event(ef) => {
                    if let AgentEvent::TurnEnded {
                        stop_reason: StopReason::EndTurn,
                        ..
                    } = ef.event
                    {
                        assert_eq!(ef.fence.run, RunId("run-after".into()));
                        saw_after_ended = true;
                    }
                }
                NodeFrame::Heartbeat(hb) => {
                    hub.send(&HubToNode::HeartbeatAck {
                        ts: hb.ts,
                        epoch: 1,
                    })
                    .await;
                }
                other => panic!("unexpected frame after unfence: {other:?}"),
            }
        }

        // Now send HeartbeatAck with epoch=2 -> EpochRevoked -> node emits StaleReport & cleans up lane! (C & U)
        loop {
            if let NodeFrame::Heartbeat(hb) = hub.recv().await {
                hub.send(&HubToNode::HeartbeatAck {
                    ts: hb.ts,
                    epoch: 2,
                })
                .await;
                break;
            }
        }

        let mut saw_stale = false;
        while !saw_stale {
            match hub.recv().await {
                NodeFrame::StaleReport(sr) => {
                    assert_eq!(sr.epoch, 1);
                    assert_eq!(sr.turns.len(), 1);
                    assert_eq!(sr.turns[0].run, RunId("run-after".into()));
                    saw_stale = true;
                }
                NodeFrame::Heartbeat(_) => {}
                other => panic!("unexpected frame waiting for StaleReport: {other:?}"),
            }
        }
    });

    let mut link2 = RelayLink::connect(&url2, cid2, hub_kp.public_key())
        .await
        .unwrap();
    let w2 = link2
        .authenticate(runtime.build_hello(false).await, device_id, &identity)
        .await
        .unwrap();
    let (sd2_tx, sd2_rx) = oneshot::channel();
    let node2_task = tokio::spawn(async move {
        let _ = runtime.run_loop(&mut link2, w2, sd2_rx).await;
        runtime.shutdown_all().await;
        link2.close().await;
    });

    tokio::time::timeout(Duration::from_secs(15), hub2_task)
        .await
        .expect("hub2 task timed out")
        .unwrap();
    let _ = sd2_tx.send(());
    let _ = node2_task.await;
}

#[tokio::test]
async fn daemon_mid_turn_interject_overlapping_prompt_rejection_and_cancel() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let cache = tmp.path().join("cache");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);

    let (relay_addr, _relay_stop) = start_loopback_relay().await;
    let hub_kp = StaticKeypair::generate().unwrap();
    let cid = ChannelId::random().unwrap();
    let url = format!("ws://{relay_addr}/v1/channel/{cid}");

    let identity = NodeIdentity::load_or_create(&cache.join("node.key")).unwrap();
    let expected_pub = identity.public_key_b64();
    let hub_id = HubId("hub_steer_01".into());
    let device_id = DeviceId("dev_node_steer".into());

    let hub_url = url.clone();
    let hub_id_c = hub_id.clone();
    let dev_id_c = device_id.clone();
    let repo_str = repo.display().to_string();
    let hub_kp_task = hub_kp.clone();
    let hub_task = tokio::spawn(async move {
        let mut hub = FakeHubConn::accept(&hub_url, cid, &hub_kp_task).await;
        handshake_welcome(
            &mut hub,
            &expected_pub,
            &hub_id_c,
            &dev_id_c,
            80,
            5_000,
            Some(SeatGrant {
                epoch: 1,
                slot: AgentSlot::Primary,
                agent: AgentSpec {
                    agent: AgentId("agy".into()),
                    model: None,
                },
                handoff: HandoffId("ho-steer".into()),
            }),
        )
        .await;

        // Turn 1: sleeps 700ms so we can test overlapping Prompt rejection + non-blocking interject!
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-start".into(),
            cmd: NodeCmd::StartSession(Box::new(StartSession {
                fence: Fence {
                    lane: LaneId("console:main".into()),
                    run: RunId("run-steer".into()),
                    attempt: 1,
                    epoch: Some(1),
                },
                role: RoleName::Main,
                agent: AgentSpec {
                    agent: AgentId("agy".into()),
                    model: None,
                },
                mode: SessionMode::Widest,
                workdir: WorkdirSpec {
                    path: Some(repo_str),
                    remote: None,
                    branch: None,
                    worktree: false,
                },
                resume: None,
                injection: Injection {
                    system: "sys".into(),
                    resume_context: None,
                },
                bridge: BridgeGrant {
                    token: SecretToken("ut1.steer1.secret".into()),
                    expires_at: 9_999_999_999_000,
                },
                input: TurnInput {
                    text: "start slow turn".into(),
                    attachments: vec![],
                    inputs: vec![],
                },
                headless: false,
            })),
        }))
        .await;

        // Wait until first chunk confirms turn 1 is mid-flight.
        loop {
            match hub.recv().await {
                NodeFrame::Event(ef) => {
                    if let AgentEvent::MessageChunk { text, .. } = ef.event
                        && text.contains("step-1")
                    {
                        break;
                    }
                }
                NodeFrame::Heartbeat(hb) => {
                    hub.send(&HubToNode::HeartbeatAck {
                        ts: hb.ts,
                        epoch: 1,
                    })
                    .await;
                }
                NodeFrame::Result(_) => {}
                other => panic!("unexpected: {other:?}"),
            }
        }

        // S: Overlapping non-interject Prompt while turn is busy MUST be rejected!
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-overlap".into(),
            cmd: NodeCmd::Prompt {
                fence: Fence {
                    lane: LaneId("console:main".into()),
                    run: RunId("run-overlap".into()),
                    attempt: 1,
                    epoch: Some(1),
                },
                input: TurnInput {
                    text: "should reject".into(),
                    attachments: vec![],
                    inputs: vec![],
                },
                interject: false,
                bridge: Some(BridgeGrant {
                    token: SecretToken("ut1.overlap.secret".into()),
                    expires_at: 9_999_999_999_000,
                }),
            },
        }))
        .await;

        // A: Send mid-turn interject; with steer_supersedes=true (agy behavior), InterjectResult
        // must arrive immediately WITHOUT waiting for the rest of the turn!
        let interject_sent_at = Instant::now();
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-interject".into(),
            cmd: NodeCmd::Prompt {
                fence: Fence {
                    lane: LaneId("console:main".into()),
                    run: RunId("run-steer".into()),
                    attempt: 1,
                    epoch: Some(1),
                },
                input: TurnInput {
                    text: "pivot now".into(),
                    attachments: vec![],
                    inputs: vec![InputId("in-1".into())],
                },
                interject: true,
                bridge: None,
            },
        }))
        .await;

        let mut saw_overlap_rejected = false;
        let mut saw_interject_result = false;
        let mut saw_steer_chunk = false;
        let mut saw_turn1_ended = false;
        let mut heartbeats_during_turn = 0usize;
        while !(saw_overlap_rejected && saw_interject_result && saw_steer_chunk && saw_turn1_ended)
        {
            match hub.recv().await {
                NodeFrame::Result(r) if r.id == "cmd-overlap" => {
                    assert!(
                        matches!(r.outcome, CommandOutcome::Rejected { .. }),
                        "overlapping Prompt must be rejected: {r:?}"
                    );
                    saw_overlap_rejected = true;
                }
                NodeFrame::Result(r) if r.id == "cmd-interject" => {
                    assert!(matches!(r.outcome, CommandOutcome::Ok));
                }
                NodeFrame::Event(ef) => match ef.event {
                    AgentEvent::InterjectResult { input, applied } => {
                        assert_eq!(input, InputId("in-1".into()));
                        assert!(applied);
                        assert!(
                            !saw_turn1_ended,
                            "InterjectResult must arrive BEFORE turn ends (non-blocking!)"
                        );
                        assert!(interject_sent_at.elapsed() < Duration::from_millis(400));
                        saw_interject_result = true;
                    }
                    AgentEvent::MessageChunk { text, .. } if text.contains("steer:pivot now") => {
                        saw_steer_chunk = true;
                    }
                    AgentEvent::TurnEnded {
                        stop_reason: StopReason::EndTurn,
                        ..
                    } => {
                        saw_turn1_ended = true;
                    }
                    _ => {}
                },
                NodeFrame::Heartbeat(hb) => {
                    heartbeats_during_turn += 1;
                    hub.send(&HubToNode::HeartbeatAck {
                        ts: hb.ts,
                        epoch: 1,
                    })
                    .await;
                }
                _ => {}
            }
        }
        assert!(
            heartbeats_during_turn >= 2,
            "heartbeats must keep flowing during active turn & steer, saw {heartbeats_during_turn}"
        );

        // Turn 2: long sleep (5s) -> Cancel mid-turn -> TurnEnded { Cancelled } promptly!
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-turn2".into(),
            cmd: NodeCmd::Prompt {
                fence: Fence {
                    lane: LaneId("console:main".into()),
                    run: RunId("run-cancel".into()),
                    attempt: 1,
                    epoch: Some(1),
                },
                input: TurnInput {
                    text: "long task to cancel".into(),
                    attachments: vec![],
                    inputs: vec![],
                },
                interject: false,
                bridge: Some(BridgeGrant {
                    token: SecretToken("ut1.cancel.secret".into()),
                    expires_at: 9_999_999_999_000,
                }),
            },
        }))
        .await;

        loop {
            match hub.recv().await {
                NodeFrame::Event(ef) => {
                    if let AgentEvent::MessageChunk { text, .. } = ef.event
                        && text.contains("cancel-ready")
                    {
                        break;
                    }
                }
                NodeFrame::Heartbeat(hb) => {
                    hub.send(&HubToNode::HeartbeatAck {
                        ts: hb.ts,
                        epoch: 1,
                    })
                    .await;
                }
                NodeFrame::Result(_) => {}
                _ => {}
            }
        }

        let cancel_at = Instant::now();
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-cancel".into(),
            cmd: NodeCmd::Cancel {
                fence: Fence {
                    lane: LaneId("console:main".into()),
                    run: RunId("run-cancel".into()),
                    attempt: 1,
                    epoch: Some(1),
                },
            },
        }))
        .await;

        let mut saw_cancel_ok = false;
        let mut saw_cancelled = false;
        while !(saw_cancel_ok && saw_cancelled) {
            match hub.recv().await {
                NodeFrame::Result(r) if r.id == "cmd-cancel" => {
                    assert!(matches!(r.outcome, CommandOutcome::Ok));
                    saw_cancel_ok = true;
                }
                NodeFrame::Event(ef) => {
                    if let AgentEvent::TurnEnded {
                        stop_reason: StopReason::Cancelled,
                        ..
                    } = ef.event
                    {
                        assert!(cancel_at.elapsed() < Duration::from_secs(2));
                        saw_cancelled = true;
                    }
                }
                NodeFrame::Heartbeat(hb) => {
                    hub.send(&HubToNode::HeartbeatAck {
                        ts: hb.ts,
                        epoch: 1,
                    })
                    .await;
                }
                _ => {}
            }
        }
    });

    let mut agents = HashMap::new();
    agents.insert(
        AgentId("agy".into()),
        fake(
            AgentKind::Agy,
            json!({
                "steer_supersedes": true,
                "turns": [
                    [ {"chunk": "step-1"}, {"sleep_ms": 500}, {"chunk": "step-2"} ],
                    [ {"chunk": "cancel-ready"}, {"sleep_ms": 5000}, {"chunk": "never"} ]
                ]
            }),
        ),
    );
    let mut runtime = NodeRuntime::new(NodeConfig {
        platform: "macos".into(),
        home_dir: home,
        cache_dir: cache,
        node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
        expect_hub: Some(hub_id),
        headless: false,
        agents,
        supervisor: SupervisorConfig::default(),
        rollover: RolloverConfig::default(),
        run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
        probe_on_connect: false,
    });

    let mut link = RelayLink::connect(&url, cid, hub_kp.public_key())
        .await
        .unwrap();
    let welcome = link
        .authenticate(runtime.build_hello(false).await, device_id, &identity)
        .await
        .unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let node_task = tokio::spawn(async move {
        let _ = runtime.run_loop(&mut link, welcome, shutdown_rx).await;
        runtime.shutdown_all().await;
        link.close().await;
    });

    tokio::time::timeout(Duration::from_secs(15), hub_task)
        .await
        .expect("hub steer/cancel task timed out")
        .unwrap();
    let _ = shutdown_tx.send(());
    let _ = node_task.await;
}

#[tokio::test]
async fn wrong_hub_refusal_fails_explicitly_and_blob_streams_over_1mib_g3() {
    let tmp = TempDir::new().unwrap();
    let (relay_addr, _relay_stop) = start_loopback_relay().await;
    let hub_kp = StaticKeypair::generate().unwrap();

    // 1. G5 WrongHub refusal must return LinkError::Refused cleanly.
    let cid1 = ChannelId::random().unwrap();
    let url1 = format!("ws://{relay_addr}/v1/channel/{cid1}");
    let hub_kp1 = hub_kp.clone();
    let url1_c = url1.clone();
    let h1 = tokio::spawn(async move {
        let mut hub = FakeHubConn::accept(&url1_c, cid1, &hub_kp1).await;
        let _ = hub.recv().await;
        hub.send(&HubToNode::Refused(HandshakeRefusal {
            reason: RefusalReason::WrongHub {
                hub_id: HubId("hub_other".into()),
            },
            message: "expected hub_a, connected to hub_other".into(),
        }))
        .await;
    });

    let id = NodeIdentity::generate().unwrap();
    let rt = NodeRuntime::new(NodeConfig {
        platform: "linux".into(),
        home_dir: tmp.path().to_path_buf(),
        cache_dir: tmp.path().to_path_buf(),
        node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
        expect_hub: Some(HubId("hub_a".into())),
        headless: true,
        agents: HashMap::new(),
        supervisor: SupervisorConfig::default(),
        rollover: RolloverConfig::default(),
        run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
        probe_on_connect: false,
    });
    let mut link1 = RelayLink::connect(&url1, cid1, hub_kp.public_key())
        .await
        .unwrap();
    let err = link1
        .authenticate(rt.build_hello(false).await, DeviceId("dev-1".into()), &id)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        LinkError::Refused(HandshakeRefusal {
            reason: RefusalReason::WrongHub { .. },
            ..
        })
    ));
    h1.await.unwrap();

    // 2. G3 >1 MiB streaming BlobPut in 64 KiB chunks + incremental SHA-256 verification.
    let big_file = tmp.path().join("big.bin");
    let big_bytes: Vec<u8> = (0..(1024 * 1024 + 5000))
        .map(|i| ((i * 31 + 7) % 256) as u8)
        .collect();
    std::fs::write(&big_file, &big_bytes).unwrap();

    let cid2 = ChannelId::random().unwrap();
    let url2 = format!("ws://{relay_addr}/v1/channel/{cid2}");
    let url2_c = url2.clone();
    let expected_len = big_bytes.len();
    let hub_kp2 = hub_kp.clone();
    let h2 = tokio::spawn(async move {
        let mut hub = FakeHubConn::accept(&url2_c, cid2, &hub_kp2).await;
        let mut receiver: Option<BlobReceiver> = None;
        let mut chunks = 0usize;
        loop {
            match hub.recv().await {
                NodeFrame::BlobPut(chunk) => {
                    chunks += 1;
                    let rec = receiver
                        .take()
                        .unwrap_or_else(|| BlobReceiver::new(chunk.blob.clone()).unwrap());
                    match rec.push(&chunk).unwrap() {
                        Ok(tmp_file) => {
                            let got = std::fs::read(tmp_file.path()).unwrap();
                            assert_eq!(got.len(), expected_len);
                            assert!(chunks >= 17, "expected >=17 64KiB chunks, got {chunks}");
                            break;
                        }
                        Err(next_rec) => receiver = Some(next_rec),
                    }
                }
                other => panic!("expected BlobPut: {other:?}"),
            }
        }
    });

    let mut link2 = RelayLink::connect(&url2, cid2, hub_kp.public_key())
        .await
        .unwrap();
    let (blob_ref, total) = link2.stream_blob_put(&big_file).await.unwrap();
    assert!(blob_ref.0.starts_with("blob:"));
    assert_eq!(total as usize, big_bytes.len());
    h2.await.unwrap();
    link2.close().await;
}

#[tokio::test]
async fn hub_mcp_bridge_forwards_per_lane_rotates_and_clears_run_token() {
    let (fwd_tx, mut fwd_rx) = tokio::sync::mpsc::unbounded_channel::<ForwardedMcpCall>();
    let bridge = HubMcpBridge::start(
        Path::new(env!("CARGO_BIN_EXE_ut-node")),
        LaneId("console:main".into()),
        SecretToken("tok-run-1".into()),
        fwd_tx,
        vec![],
    )
    .await
    .unwrap();

    let srv = bridge.mcp_server("untread");
    let srv_json = serde_json::to_string(&srv).unwrap();
    assert!(
        !srv_json.contains("tok-run-1"),
        "token leaked into mcpServers!"
    );

    let hub_mcp = tokio::spawn(async move {
        let mut seen = Vec::new();
        for _ in 0..2 {
            let call = fwd_rx.recv().await.unwrap();
            seen.push((
                call.lane.0.clone(),
                call.call.tool.clone(),
                call.call.token.0.clone(),
            ));
            let _ = call.reply.send(McpResult {
                call_id: call.call.call_id,
                ok: true,
                result: json!({ "status": "queued_unsent" }),
            });
        }
        seen
    });

    let agent_client_protocol::v1::schema::McpServer::Stdio(s) = srv else {
        panic!("expected stdio");
    };
    let mut child = tokio::process::Command::new(&s.command)
        .args(&s.args)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();

    // Call 1 under run 1 token.
    stdin
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"untread.send","arguments":{"channel":"feishu_chat","target":"t","text":"hi"}}})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let line1 = lines.next_line().await.unwrap().unwrap();
    assert!(line1.contains("queued_unsent"), "{line1}");

    // Rotate token for run 2 (interject would NOT call rotate_token).
    bridge.rotate_token(SecretToken("tok-run-2".into()));
    stdin
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"untread.progress_update","arguments":{"goal":"g"}}})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let line2 = lines.next_line().await.unwrap().unwrap();
    assert!(line2.contains("queued_unsent"), "{line2}");

    // S: Clearing token between runs causes subsequent MCP calls to be rejected locally (never sent with stale token!).
    bridge.clear_token();
    stdin
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"untread.send","arguments":{"text":"stray"}}})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let line3 = lines.next_line().await.unwrap().unwrap();
    assert!(
        line3.contains("no active run bridge token"),
        "expected stray call between runs rejected: {line3}"
    );

    let seen = hub_mcp.await.unwrap();
    assert_eq!(
        seen,
        vec![
            (
                "console:main".into(),
                "untread.send".into(),
                "tok-run-1".into()
            ),
            (
                "console:main".into(),
                "untread.progress_update".into(),
                "tok-run-2".into()
            ),
        ]
    );
    bridge.stop();
}
