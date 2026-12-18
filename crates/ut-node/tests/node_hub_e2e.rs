//! End-to-end `/node/v1` integration tests over a loopback `ut-relay`-compatible ciphertext
//! WebSocket relay (`NoiseHandshake` + `SecureChannel` + `Envelope::validate_wire_header`):
//! - Noise NK + Ed25519 `AuthChallenge`/`AuthProof` (`auth_transcript`) + `NodeHello`/`NodeWelcome`
//! - Proactive `Probes` + `Version` (with non-empty `externals` via `ExternalPinStore`) on connect
//! - Hub refusal (`WrongHub`) fails explicitly without silent switch (G5)
//! - Unknown future `HubToNode` variant is tolerated; unknown `NodeCmd` returns `Rejected`
//! - `RulesSync` sent twice verifying idempotency, `ProjectWatch`, `Probe`, `OneShot` (refusing
//!   `pi`/`agy`, accepting `claude-agent-acp` with `HubToNode::Blob` data payload & missing-blob
//!   rejection), `StartSession(ReadOnly)` refusing `agy`, `Answer` rejected, a turn whose attachment
//!   blob never arrived refused; attachments that did arrive reach the agent as files and ACP blocks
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

mod common;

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
use ut_node::daemon::{
    DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES, DEFAULT_RUN_COMMAND_TIMEOUT, NodeConfig, NodeRuntime,
};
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
use ut_protocol::api::views::ProgressView;
use ut_protocol::frame::{ChannelId, Envelope, EnvelopeKind, MAX_ENVELOPE_BYTES, SecureChannel};
use ut_protocol::node::{
    AgentEvent, BridgeGrant, CommandOutcome, CommandResult, Fence, HubToNode, Injection,
    ManagedRules, McpResult, NodeCmd, NodeCommand, NodeFrame, NodeWelcome, OneShot, SeatGrant,
    SessionMode, StartSession, StopReason, TurnInput, WaitAnswer, WorkdirSpec,
};
use ut_protocol::noise::{NoiseHandshake, StaticKeypair};
use ut_protocol::relay_deploy::derive_hub_id;

type ServerWs = WebSocketStream<TcpStream>;

/// Minimal loopback ciphertext relay matching `ut-relay` (`/v1/channel/<hex>` + wire header check),
/// kept inside tests so `ut-node` respects the 12 §7 boundary (workspace dep = `ut-protocol` only).
async fn start_loopback_relay() -> (SocketAddr, oneshot::Sender<()>) {
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    type Waiter = oneshot::Sender<(ServerWs, Option<ChannelId>)>;
    let waiting: Arc<Mutex<HashMap<String, Waiter>>> = Arc::new(Mutex::new(HashMap::new()));

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                Ok((stream, _)) = listener.accept() => {
                    let waiting = waiting.clone();
                    tokio::spawn(async move {
                        // Routes: `/v1/channel/<cid>` (both ends name the channel), and the relay's
                        // `/v1/peer/<hub_id>/<cid>` paired with the fake hub's `/v1/fakehub/<hub_id>`.
                        let mut route: Option<(String, Option<ChannelId>)> = None;
                        let mut cfg = WebSocketConfig::default();
                        cfg.max_message_size = Some(MAX_ENVELOPE_BYTES);
                        cfg.max_frame_size = Some(MAX_ENVELOPE_BYTES);
                        let Ok(ws) = tokio_tungstenite::accept_hdr_async_with_config(
                            stream,
                            |req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                             resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                                let path = req.uri().path();
                                let parsed = if let Some(raw) = path.strip_prefix("/v1/channel/") {
                                    raw.parse::<ChannelId>().ok().map(|c| (c.to_string(), Some(c)))
                                } else if let Some((hub, cid)) =
                                    ut_protocol::relay_deploy::parse_peer_path(path)
                                {
                                    Some((format!("hub:{}", hub.0), Some(cid)))
                                } else {
                                    path.strip_prefix("/v1/fakehub/")
                                        .map(|h| (format!("hub:{h}"), None))
                                };
                                let Some(r) = parsed else {
                                    let err = tokio_tungstenite::tungstenite::http::Response::builder()
                                        .status(404)
                                        .body(Some("unknown route".into()))
                                        .unwrap();
                                    return Err(err);
                                };
                                route = Some(r);
                                Ok(resp)
                            },
                            Some(cfg),
                        )
                        .await else { return };
                        let (key, my_cid) = route.unwrap();
                        let mut ws = ws;
                        let (ws_b, their_cid) = loop {
                            let tx = waiting.lock().unwrap().remove(&key);
                            match tx {
                                Some(tx) => match tx.send((ws, my_cid)) {
                                    Ok(()) => return,
                                    // That waiter gave up; wait ourselves instead.
                                    Err((back, _)) => ws = back,
                                },
                                None => {
                                    let (tx, rx) = oneshot::channel();
                                    waiting.lock().unwrap().insert(key.clone(), tx);
                                    let Ok(pair) = rx.await else { return };
                                    break pair;
                                }
                            }
                        };
                        let Some(cid) = my_cid.or(their_cid) else { return };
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
        Self::accept_on(url, Some(cid), kp).await
    }

    /// Waits on `/v1/fakehub/<hub_id>` for the next peer session, whatever channel it picked.
    async fn accept_any(relay_base: &str, kp: &StaticKeypair) -> Self {
        let url = format!(
            "{relay_base}/v1/fakehub/{}",
            derive_hub_id(kp.public_key()).0
        );
        Self::accept_on(&url, None, kp).await
    }

    async fn accept_on(url: &str, cid: Option<ChannelId>, kp: &StaticKeypair) -> Self {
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
        let cid = cid.unwrap_or(m1.channel_id);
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
        epoch: None,
        runs: Vec::new(),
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
    common::run_bounded("node_v1_full_lifecycle_over_noise_relay_with_fake_acp", async move {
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
    let hub_id = derive_hub_id(hub_kp.public_key());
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
                thinking: None,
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
                    thinking: None,
                },
            },
        }))
        .await;
        let res = next_result(&mut hub).await;
        assert!(matches!(
            res.outcome,
            CommandOutcome::Probe { ok: true, .. }
        ));

        // D22: pi and agy OneShot are NOT refused; they run with native tools and report
        // `native_tools_unrestricted: true`.
        for unrestricted_agent in ["pi", "agy"] {
            hub.send(&HubToNode::Command(NodeCommand {
                id: format!("cmd-oneshot-d22-{unrestricted_agent}"),
                cmd: NodeCmd::OneShot(OneShot {
                    call_id: format!("os-d22-{unrestricted_agent}"),
                    role: RoleName::Triage,
                    agent: AgentSpec {
                        agent: AgentId(unrestricted_agent.into()),
                        model: None,
                        thinking: None,
                    },
                    prompt: "triage".into(),
                    data: vec![],
                    output_schema: None,
                }),
            }))
            .await;
            let res = next_result(&mut hub).await;
            assert!(
                matches!(
                    res.outcome,
                    CommandOutcome::OneShot {
                        native_tools_unrestricted: true,
                        ..
                    }
                ),
                "D22: {unrestricted_agent} OneShot must succeed with native_tools_unrestricted=true, got {res:?}"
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
                    thinking: None,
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
                    thinking: None,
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
            CommandOutcome::OneShot {
                ref call_id,
                ref output,
                native_tools_unrestricted: false,
                ..
            } if call_id == "os-e2e" && output == "triaged-ok"
        ));

        // D23: StartSession(ReadOnly) on agy runs in normal mode + before/after workspace diff audit.
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-start-ro-agy".into(),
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
                    thinking: None,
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
                    progress: None,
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
        let mut saw_ro_ok = false;
        let mut saw_ro_end = false;
        while !(saw_ro_ok && saw_ro_end) {
            match hub.recv().await {
                NodeFrame::Result(r) if r.id == "cmd-start-ro-agy" => {
                    assert!(matches!(r.outcome, CommandOutcome::Ok), "{r:?}");
                    saw_ro_ok = true;
                }
                NodeFrame::Event(ef) if ef.fence.lane == LaneId("patrol:1".into()) => {
                    if let AgentEvent::TurnEnded {
                        changed_during_review,
                        ..
                    } = ef.event
                    {
                        assert!(changed_during_review.is_empty());
                        saw_ro_end = true;
                    }
                }
                NodeFrame::Heartbeat(_) | NodeFrame::Probes { .. } | NodeFrame::Version(_) => {}
                other => panic!("unexpected frame during agy ReadOnly patrol: {other:?}"),
            }
        }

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
                    thinking: None,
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
                    progress: None,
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
        // First: an attachment the hub never streamed refuses the turn (the hub retries with the blob).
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
                agent: None,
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
                agent: None,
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
                instructions: None,
            },
        }))
        .await;
        let mut saw_compact_ok = false;
        let mut saw_compact_session_started = false;
        while !saw_compact_ok {
            match hub.recv().await {
                NodeFrame::Result(r) if r.id == "cmd-compact" => {
                    assert!(
                        matches!(r.outcome, CommandOutcome::Compacted { .. }),
                        "{r:?}"
                    );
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
        run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
        probe_on_connect: true,
        probe: ut_node::probes::ProbeOptions::default(),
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
}).await;
}

#[tokio::test]
async fn daemon_heartbeat_lease_fence_reconnect_and_epoch_revocation() {
    common::run_bounded(
        "daemon_heartbeat_lease_fence_reconnect_and_epoch_revocation",
        async move {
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
            let hub_id = derive_hub_id(hub_kp.public_key());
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
                run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
                probe_on_connect: false,
                probe: ut_node::probes::ProbeOptions::default(),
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
                            thinking: None,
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
                            thinking: None,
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
                            progress: None,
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
                                runs: Vec::new(),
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
                    runs: Vec::new(),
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
                                runs: Vec::new(),
                            })
                            .await;
                        }
                        // Startup telemetry may arrive after the first heartbeat, before replay.
                        NodeFrame::Version(_) | NodeFrame::Probes { .. } => {}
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
                        agent: None,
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
                                runs: Vec::new(),
                            })
                            .await;
                        }
                        NodeFrame::Version(_)
                        | NodeFrame::Probes { .. }
                        | NodeFrame::ProjectFile(_) => {}
                        other => panic!("unexpected frame after unfence: {other:?}"),
                    }
                }

                // Now send HeartbeatAck with epoch=2 -> EpochRevoked -> node emits StaleReport & cleans up lane! (C & U)
                loop {
                    if let NodeFrame::Heartbeat(hb) = hub.recv().await {
                        hub.send(&HubToNode::HeartbeatAck {
                            ts: hb.ts,
                            epoch: 2,
                            runs: Vec::new(),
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
        },
    )
    .await;
}

#[tokio::test]
async fn daemon_mid_turn_interject_overlapping_prompt_rejection_and_cancel() {
    common::run_bounded("daemon_mid_turn_interject_overlapping_prompt_rejection_and_cancel", async move {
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
    let hub_id = derive_hub_id(hub_kp.public_key());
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
                    thinking: None,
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
                    thinking: None,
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
                    progress: None,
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
                        epoch: 1, runs: Vec::new(),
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
                agent: None,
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
                agent: None,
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
                        epoch: 1, runs: Vec::new(),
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
                agent: None,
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
                        epoch: 1, runs: Vec::new(),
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
                        epoch: 1, runs: Vec::new(),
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
        run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
        probe_on_connect: false,
        probe: ut_node::probes::ProbeOptions::default(),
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
}).await;
}

#[tokio::test]
async fn wrong_hub_refusal_fails_explicitly_and_blob_streams_over_1mib_g3() {
    common::run_bounded(
        "wrong_hub_refusal_fails_explicitly_and_blob_streams_over_1mib_g3",
        async move {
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
                run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
                probe_on_connect: false,
                probe: ut_node::probes::ProbeOptions::default(),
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
                                    assert!(
                                        chunks >= 17,
                                        "expected >=17 64KiB chunks, got {chunks}"
                                    );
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
        },
    )
    .await;
}

#[tokio::test]
async fn hub_mcp_bridge_forwards_per_lane_rotates_and_clears_run_token() {
    common::run_bounded("hub_mcp_bridge_forwards_per_lane_rotates_and_clears_run_token", async move {
    let (fwd_tx, mut fwd_rx) = tokio::sync::mpsc::unbounded_channel::<ForwardedMcpCall>();
    let bridge = HubMcpBridge::start(
        Path::new(env!("CARGO_BIN_EXE_ut-node")),
        LaneId("console:main".into()),
        SecretToken("tok-run-1".into()),
        fwd_tx,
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

    // Between runs `tools/list` fails closed through the real bridge binary: an empty list, never the
    // protocol's full tool set (which would show `self_*` to whatever asks next).
    stdin
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","id":4,"method":"tools/list"})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let line4: serde_json::Value =
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(line4.pointer("/result/tools"), Some(&json!([])), "{line4}");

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
}).await;
}

#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(unix)]
async fn wait_until_pid_dead(pid: u32, max_wait: Duration) -> bool {
    let deadline = Instant::now() + max_wait;
    while Instant::now() < deadline {
        if !pid_is_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    !pid_is_alive(pid)
}

fn seat_grant_agy(epoch: u64) -> SeatGrant {
    SeatGrant {
        epoch,
        slot: AgentSlot::Primary,
        agent: AgentSpec {
            agent: AgentId("agy".into()),
            model: None,
            thinking: None,
        },
        handoff: HandoffId(format!("ho-{epoch}")),
    }
}

fn start_seat_session_cmd(
    id: &str,
    lane: &str,
    run: &str,
    epoch: u64,
    repo: &str,
    text: &str,
) -> HubToNode {
    HubToNode::Command(NodeCommand {
        id: id.into(),
        cmd: NodeCmd::StartSession(Box::new(StartSession {
            fence: Fence {
                lane: LaneId(lane.into()),
                run: RunId(run.into()),
                attempt: 1,
                epoch: Some(epoch),
            },
            role: RoleName::Main,
            agent: AgentSpec {
                agent: AgentId("agy".into()),
                model: None,
                thinking: None,
            },
            mode: SessionMode::Widest,
            workdir: WorkdirSpec {
                path: Some(repo.into()),
                remote: None,
                branch: None,
                worktree: false,
            },
            resume: None,
            injection: Injection {
                system: "sys".into(),
                resume_context: None,
                progress: None,
            },
            bridge: BridgeGrant {
                token: SecretToken(format!("ut1.{run}.secret")),
                expires_at: 9_999_999_999_000,
            },
            input: TurnInput {
                text: text.into(),
                attachments: vec![],
                inputs: vec![],
            },
            headless: false,
        })),
    })
}

/// Round-2 test 1: SeatRevoke during an active turn genuinely kills the agent OS process.
#[cfg(unix)]
#[tokio::test]
async fn seat_revoke_during_active_turn_kills_agent_process() {
    common::run_bounded(
        "seat_revoke_during_active_turn_kills_agent_process",
        async move {
            let tmp = TempDir::new().unwrap();
            let repo = tmp.path().join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            init_git_repo(&repo);

            let (relay_addr, _relay_stop) = start_loopback_relay().await;
            let hub_kp = StaticKeypair::generate().unwrap();
            let cid = ChannelId::random().unwrap();
            let url = format!("ws://{relay_addr}/v1/channel/{cid}");
            let identity = NodeIdentity::generate().unwrap();
            let expected_pub = identity.public_key_b64();
            let hub_id = derive_hub_id(hub_kp.public_key());
            let device_id = DeviceId("dev_revoke_kill".into());

            let mut agents = HashMap::new();
            agents.insert(
                AgentId("agy".into()),
                fake(
                    AgentKind::Agy,
                    json!({ "turns": [[ {"chunk": "alive-now"}, {"sleep_ms": 30000} ]] }),
                ),
            );
            let mut runtime = NodeRuntime::new(NodeConfig {
                platform: "macos".into(),
                home_dir: tmp.path().join("home"),
                cache_dir: tmp.path().join("cache"),
                node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
                expect_hub: Some(hub_id.clone()),
                headless: false,
                agents,
                supervisor: SupervisorConfig::default(),
                rollover: RolloverConfig::default(),
                run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
                run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
                probe_on_connect: false,
                probe: ut_node::probes::ProbeOptions::default(),
            });

            let pid_lookup = runtime.lane_pid_lookup();

            let hub_url = url.clone();
            let hub_kp_c = hub_kp.clone();
            let hub_id_c = hub_id.clone();
            let dev_id_c = device_id.clone();
            let repo_str = repo.display().to_string();
            let hub_task = tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&hub_url, cid, &hub_kp_c).await;
                handshake_welcome(
                    &mut hub,
                    &expected_pub,
                    &hub_id_c,
                    &dev_id_c,
                    100,
                    5_000,
                    Some(seat_grant_agy(1)),
                )
                .await;

                hub.send(&start_seat_session_cmd(
                    "cmd-start",
                    "console:main",
                    "run-alive",
                    1,
                    &repo_str,
                    "work",
                ))
                .await;

                loop {
                    match hub.recv().await {
                        NodeFrame::Event(ef) => {
                            if let AgentEvent::MessageChunk { text, .. } = ef.event
                                && text.contains("alive-now")
                            {
                                break;
                            }
                        }
                        NodeFrame::Heartbeat(hb) => {
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 1,
                                runs: Vec::new(),
                            })
                            .await;
                        }
                        NodeFrame::Result(_) => {}
                        other => panic!("unexpected: {other:?}"),
                    }
                }

                // Capture real agent child PID while the turn is running.
                let child_pid = pid_lookup(&LaneId("console:main".into()))
                    .expect("active lane must have live child PID");
                assert!(
                    pid_is_alive(child_pid),
                    "agent child {child_pid} must be alive"
                );

                // Send SeatRevoke while turn is still mid-flight.
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-revoke".into(),
                    cmd: NodeCmd::SeatRevoke { epoch: 1 },
                }))
                .await;

                let mut saw_ok = false;
                let mut saw_stale = false;
                while !(saw_ok && saw_stale) {
                    match hub.recv().await {
                        NodeFrame::Result(r) if r.id == "cmd-revoke" => {
                            assert!(matches!(r.outcome, CommandOutcome::Ok));
                            saw_ok = true;
                        }
                        NodeFrame::StaleReport(sr) => {
                            assert_eq!(sr.epoch, 1);
                            saw_stale = true;
                        }
                        NodeFrame::Heartbeat(_) => {}
                        _ => {}
                    }
                }

                assert!(
                    wait_until_pid_dead(child_pid, Duration::from_secs(5)).await,
                    "agent child PID {child_pid} must be terminated after SeatRevoke!"
                );
            });

            let mut link = RelayLink::connect(&url, cid, hub_kp.public_key())
                .await
                .unwrap();
            let welcome = link
                .authenticate(runtime.build_hello(false).await, device_id, &identity)
                .await
                .unwrap();
            let (sd_tx, sd_rx) = oneshot::channel();
            let node_task = tokio::spawn(async move {
                let _ = runtime.run_loop(&mut link, welcome, sd_rx).await;
                runtime.shutdown_all().await;
                link.close().await;
            });

            tokio::time::timeout(Duration::from_secs(15), hub_task)
                .await
                .expect("seat_revoke kill test timed out")
                .unwrap();
            let _ = sd_tx.send(());
            let _ = node_task.await;
        },
    )
    .await;
}

/// Round-2 test 2: Unbroken link with HeartbeatAck delayed past lease_ms fences the turn and
/// then unfences cleanly when the late same-epoch HeartbeatAck arrives.
#[tokio::test]
async fn delayed_heartbeat_ack_beyond_lease_unfences_without_disconnect() {
    common::run_bounded(
        "delayed_heartbeat_ack_beyond_lease_unfences_without_disconnect",
        async move {
            let tmp = TempDir::new().unwrap();
            let repo = tmp.path().join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            init_git_repo(&repo);

            let (relay_addr, _relay_stop) = start_loopback_relay().await;
            let hub_kp = StaticKeypair::generate().unwrap();
            let cid = ChannelId::random().unwrap();
            let url = format!("ws://{relay_addr}/v1/channel/{cid}");
            let identity = NodeIdentity::generate().unwrap();
            let expected_pub = identity.public_key_b64();
            let hub_id = derive_hub_id(hub_kp.public_key());
            let device_id = DeviceId("dev_late_ack".into());

            let mut agents = HashMap::new();
            agents.insert(
                AgentId("agy".into()),
                fake(
                    AgentKind::Agy,
                    json!({
                        "turns": [
                            [ {"chunk": "started"}, {"sleep_ms": 10000} ],
                            [ {"chunk": "post-late-ack-ok"} ]
                        ]
                    }),
                ),
            );
            let mut runtime = NodeRuntime::new(NodeConfig {
                platform: "macos".into(),
                home_dir: tmp.path().join("home"),
                cache_dir: tmp.path().join("cache"),
                node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
                expect_hub: Some(hub_id.clone()),
                headless: false,
                agents,
                supervisor: SupervisorConfig::default(),
                rollover: RolloverConfig::default(),
                run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
                run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
                probe_on_connect: false,
                probe: ut_node::probes::ProbeOptions::default(),
            });

            let hub_url = url.clone();
            let hub_kp_c = hub_kp.clone();
            let hub_id_c = hub_id.clone();
            let dev_id_c = device_id.clone();
            let repo_str = repo.display().to_string();
            let hub_task = tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&hub_url, cid, &hub_kp_c).await;
                handshake_welcome(
                    &mut hub,
                    &expected_pub,
                    &hub_id_c,
                    &dev_id_c,
                    80,
                    250,
                    Some(seat_grant_agy(1)),
                )
                .await;

                hub.send(&start_seat_session_cmd(
                    "cmd-start",
                    "console:main",
                    "run-late",
                    1,
                    &repo_str,
                    "work",
                ))
                .await;

                // Wait until first chunk confirms turn is running, then STOP sending HeartbeatAck while
                // keeping the WebSocket connection open!
                loop {
                    match hub.recv().await {
                        NodeFrame::Event(ef) => {
                            if let AgentEvent::MessageChunk { text, .. } = ef.event
                                && text.contains("started")
                            {
                                break;
                            }
                        }
                        NodeFrame::Heartbeat(hb) => {
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 1,
                                runs: Vec::new(),
                            })
                            .await;
                        }
                        NodeFrame::Result(_) => {}
                        other => panic!("unexpected: {other:?}"),
                    }
                }

                // Withhold HeartbeatAck past lease_ms (250ms) on the SAME live connection.
                let withhold_until = Instant::now() + Duration::from_millis(500);
                let mut last_hb_ts = 0;
                while Instant::now() < withhold_until {
                    if let Ok(frame) =
                        tokio::time::timeout(Duration::from_millis(120), hub.recv()).await
                        && let NodeFrame::Heartbeat(hb) = frame
                    {
                        last_hb_ts = hb.ts;
                    }
                }

                // Now send the late HeartbeatAck with SAME epoch=1 -> must flush buffered TurnEnded{Fenced} & unfence!
                hub.send(&HubToNode::HeartbeatAck {
                    ts: last_hb_ts,
                    epoch: 1,
                    runs: Vec::new(),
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
                                assert_eq!(ef.fence.run, RunId("run-late".into()));
                                saw_fenced = true;
                            }
                        }
                        NodeFrame::Heartbeat(hb) => {
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 1,
                                runs: Vec::new(),
                            })
                            .await;
                        }
                        _ => {}
                    }
                }

                // Verify a new Prompt succeeds immediately after late-ack unfencing.
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-p2".into(),
                    cmd: NodeCmd::Prompt {
                        fence: Fence {
                            lane: LaneId("console:main".into()),
                            run: RunId("run-after-late".into()),
                            attempt: 1,
                            epoch: Some(1),
                        },
                        input: TurnInput {
                            text: "continue".into(),
                            attachments: vec![],
                            inputs: vec![],
                        },
                        interject: false,
                        bridge: Some(BridgeGrant {
                            token: SecretToken("ut1.late2.secret".into()),
                            expires_at: 9_999_999_999_000,
                        }),
                        agent: None,
                    },
                }))
                .await;

                let mut saw_end = false;
                while !saw_end {
                    match hub.recv().await {
                        NodeFrame::Result(r) if r.id == "cmd-p2" => {
                            assert!(matches!(r.outcome, CommandOutcome::Ok), "{r:?}");
                        }
                        NodeFrame::Event(ef) => {
                            if let AgentEvent::TurnEnded {
                                stop_reason: StopReason::EndTurn,
                                ..
                            } = ef.event
                            {
                                assert_eq!(ef.fence.run, RunId("run-after-late".into()));
                                saw_end = true;
                            }
                        }
                        NodeFrame::Heartbeat(hb) => {
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 1,
                                runs: Vec::new(),
                            })
                            .await;
                        }
                        _ => {}
                    }
                }
            });

            let mut link = RelayLink::connect(&url, cid, hub_kp.public_key())
                .await
                .unwrap();
            let welcome = link
                .authenticate(runtime.build_hello(false).await, device_id, &identity)
                .await
                .unwrap();
            let (sd_tx, sd_rx) = oneshot::channel();
            let node_task = tokio::spawn(async move {
                let _ = runtime.run_loop(&mut link, welcome, sd_rx).await;
                runtime.shutdown_all().await;
                link.close().await;
            });

            tokio::time::timeout(Duration::from_secs(15), hub_task)
                .await
                .expect("delayed ack test timed out")
                .unwrap();
            let _ = sd_tx.send(());
            let _ = node_task.await;
        },
    )
    .await;
}

/// Round-2 test 3: Reconnect with `Welcome.seat = Some(same_epoch)` flushes buffered events directly,
/// and `Welcome.seat = Some(new_epoch)` revokes old epoch, discards stale events, and emits StaleReport.
#[tokio::test]
async fn reconnect_welcome_same_epoch_and_new_epoch_paths() {
    common::run_bounded("reconnect_welcome_same_epoch_and_new_epoch_paths", async move {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);

    let (relay_addr, _relay_stop) = start_loopback_relay().await;
    let hub_kp = StaticKeypair::generate().unwrap();
    let identity = NodeIdentity::generate().unwrap();
    let expected_pub = identity.public_key_b64();
    let hub_id = derive_hub_id(hub_kp.public_key());
    let device_id = DeviceId("dev_reconn_paths".into());
    let turn_index_file = tmp.path().join("reconnect-turn-index");

    let mut agents = HashMap::new();
    agents.insert(
        AgentId("agy".into()),
        fake(
            AgentKind::Agy,
            json!({
                "turn_index_file": turn_index_file,
                "turns": [
                    [ {"chunk": "turn-1"}, {"sleep_ms": 10000} ],
                    [ {"chunk": "turn-2-ok"} ],
                    [ {"chunk": "turn-3-new-epoch"} ]
                ]
            }),
        ),
    );
    let mut runtime = NodeRuntime::new(NodeConfig {
        platform: "macos".into(),
        home_dir: tmp.path().join("home"),
        cache_dir: tmp.path().join("cache"),
        node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
        expect_hub: Some(hub_id.clone()),
        headless: false,
        agents,
        supervisor: SupervisorConfig::default(),
        rollover: RolloverConfig::default(),
        run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
        run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
        probe_on_connect: false,
        probe: ut_node::probes::ProbeOptions::default(),
    });

    // Conn 1: start turn under epoch 1, then drop link so lease expires and buffers Fenced.
    let cid1 = ChannelId::random().unwrap();
    let url1 = format!("ws://{relay_addr}/v1/channel/{cid1}");
    let repo_str = repo.display().to_string();
    let h1 = {
        let url1_c = url1.clone();
        let kp = hub_kp.clone();
        let pubk = expected_pub.clone();
        let hid = hub_id.clone();
        let did = device_id.clone();
        let repo_s = repo_str.clone();
        tokio::spawn(async move {
            let mut hub = FakeHubConn::accept(&url1_c, cid1, &kp).await;
            handshake_welcome(
                &mut hub,
                &pubk,
                &hid,
                &did,
                80,
                200,
                Some(seat_grant_agy(1)),
            )
            .await;
            hub.send(&start_seat_session_cmd(
                "cmd-1",
                "console:main",
                "run-1",
                1,
                &repo_s,
                "start",
            ))
            .await;
            loop {
                match hub.recv().await {
                    NodeFrame::Event(ef) if matches!(ef.event, AgentEvent::MessageChunk { ref text, .. } if text.contains("turn-1")) =>
                    {
                        break;
                    }
                    NodeFrame::Heartbeat(hb) => {
                        hub.send(&HubToNode::HeartbeatAck {
                            ts: hb.ts,
                            epoch: 1, runs: Vec::new(),
                        })
                        .await;
                    }
                    _ => {}
                }
            }
            hub.close().await;
        })
    };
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
    assert!(runtime.run_loop(&mut link1, w1, sd1_rx).await.is_err());
    h1.await.unwrap();

    // Let lease expire offline so TurnEnded{Fenced} is buffered.
    tokio::time::sleep(Duration::from_millis(400)).await;

    // Conn 2: Welcome with `seat: Some(same_epoch = 1)` -> flushes TurnEnded{Fenced} immediately
    // WITHOUT needing HeartbeatAck first, then completes turn-2, then drops!
    let cid2 = ChannelId::random().unwrap();
    let url2 = format!("ws://{relay_addr}/v1/channel/{cid2}");
    let h2 = {
        let url2_c = url2.clone();
        let kp = hub_kp.clone();
        let pubk = expected_pub.clone();
        let hid = hub_id.clone();
        let did = device_id.clone();
        tokio::spawn(async move {
            let mut hub = FakeHubConn::accept(&url2_c, cid2, &kp).await;
            handshake_welcome(
                &mut hub,
                &pubk,
                &hid,
                &did,
                500,
                5_000,
                Some(seat_grant_agy(1)),
            )
            .await;
            // Expect buffered TurnEnded{Fenced} directly after Welcome (no HeartbeatAck sent!).
            loop {
                match hub.recv().await {
                    NodeFrame::Event(ef) => {
                        if let AgentEvent::TurnEnded {
                            stop_reason: StopReason::Fenced,
                            ..
                        } = ef.event
                        {
                            assert_eq!(ef.fence.run, RunId("run-1".into()));
                            break;
                        }
                    }
                    NodeFrame::Heartbeat(hb) => {
                        hub.send(&HubToNode::HeartbeatAck {
                            ts: hb.ts,
                            epoch: 1,
                            runs: Vec::new(),
                        })
                        .await;
                    }
                    NodeFrame::Version(_) | NodeFrame::Probes { .. } | NodeFrame::ProjectFile(_) => {}
                    NodeFrame::Result(_) => {}
                    other => panic!(
                        "expected flushed Fenced on Welcome(Some(same_epoch)), got {other:?}"
                    ),
                }
            }
            // Complete one turn under epoch=1 so StaleReport on Conn 3 has a completed turn.
            hub.send(&HubToNode::Command(NodeCommand {
                id: "cmd-2".into(),
                cmd: NodeCmd::Prompt {
                    fence: Fence {
                        lane: LaneId("console:main".into()),
                        run: RunId("run-2".into()),
                        attempt: 1,
                        epoch: Some(1),
                    },
                    input: TurnInput {
                        text: "step 2".into(),
                        attachments: vec![],
                        inputs: vec![],
                    },
                    interject: false,
                    bridge: Some(BridgeGrant {
                        token: SecretToken("ut1.r2.secret".into()),
                        expires_at: 9_999_999_999_000,
                    }),
                    agent: None,
                },
            }))
            .await;
            loop {
                match hub.recv().await {
                    NodeFrame::Event(ef)
                        if matches!(
                            ef.event,
                            AgentEvent::TurnEnded {
                                stop_reason: StopReason::EndTurn,
                                ..
                            }
                        ) =>
                    {
                        break;
                    }
                    NodeFrame::Heartbeat(hb) => {
                        hub.send(&HubToNode::HeartbeatAck {
                            ts: hb.ts,
                            epoch: 1, runs: Vec::new(),
                        })
                        .await;
                    }
                    NodeFrame::Result(_) => {}
                    _ => {}
                }
            }
            hub.close().await;
        })
    };
    let mut link2 = RelayLink::connect(&url2, cid2, hub_kp.public_key())
        .await
        .unwrap();
    let w2 = link2
        .authenticate(
            runtime.build_hello(false).await,
            device_id.clone(),
            &identity,
        )
        .await
        .unwrap();
    let (_sd2_tx, sd2_rx) = oneshot::channel();
    assert!(runtime.run_loop(&mut link2, w2, sd2_rx).await.is_err());
    h2.await.unwrap();

    // Conn 3: Welcome with `seat: Some(new_epoch = 2)` -> immediately revokes epoch 1, emits
    // StaleReport (no stale epoch 1 events), and accepts a new epoch 2 StartSession!
    let cid3 = ChannelId::random().unwrap();
    let url3 = format!("ws://{relay_addr}/v1/channel/{cid3}");
    let h3 = {
        let url3_c = url3.clone();
        let kp = hub_kp.clone();
        let pubk = expected_pub.clone();
        let hid = hub_id.clone();
        let did = device_id.clone();
        let repo_s = repo_str.clone();
        tokio::spawn(async move {
            let mut hub = FakeHubConn::accept(&url3_c, cid3, &kp).await;
            handshake_welcome(
                &mut hub,
                &pubk,
                &hid,
                &did,
                200,
                5_000,
                Some(seat_grant_agy(2)),
            )
            .await;
            loop {
                match hub.recv().await {
                    NodeFrame::StaleReport(sr) => {
                        assert_eq!(sr.epoch, 1);
                        assert!(sr.turns.iter().any(|t| t.run == RunId("run-2".into())));
                        break;
                    }
                    NodeFrame::Event(ef) => {
                        assert_ne!(
                            ef.fence.epoch,
                            Some(1),
                            "stale epoch=1 event must never be sent after Welcome(Some(epoch=2))!"
                        );
                    }
                    NodeFrame::Heartbeat(_) => {}
                    NodeFrame::Version(_) | NodeFrame::Probes { .. } | NodeFrame::ProjectFile(_) => {}
                    other => panic!("unexpected frame on Welcome(Some(new_epoch)): {other:?}"),
                }
            }
            // Start a turn under new epoch 2.
            hub.send(&start_seat_session_cmd(
                "cmd-3",
                "console:main",
                "run-3",
                2,
                &repo_s,
                "new epoch work",
            ))
            .await;
            loop {
                match hub.recv().await {
                    NodeFrame::Event(ef)
                        if matches!(
                            ef.event,
                            AgentEvent::TurnEnded {
                                stop_reason: StopReason::EndTurn,
                                ..
                            }
                        ) =>
                    {
                        assert_eq!(ef.fence.epoch, Some(2));
                        break;
                    }
                    NodeFrame::Heartbeat(hb) => {
                        hub.send(&HubToNode::HeartbeatAck {
                            ts: hb.ts,
                            epoch: 2, runs: Vec::new(),
                        })
                        .await;
                    }
                    _ => {}
                }
            }
        })
    };
    let mut link3 = RelayLink::connect(&url3, cid3, hub_kp.public_key())
        .await
        .unwrap();
    let w3 = link3
        .authenticate(runtime.build_hello(false).await, device_id, &identity)
        .await
        .unwrap();
    let (sd3_tx, sd3_rx) = oneshot::channel();
    let n3 = tokio::spawn(async move {
        let _ = runtime.run_loop(&mut link3, w3, sd3_rx).await;
        runtime.shutdown_all().await;
        link3.close().await;
    });

    tokio::time::timeout(Duration::from_secs(15), h3)
        .await
        .expect("reconnect paths test timed out")
        .unwrap();
    let _ = sd3_tx.send(());
    let _ = n3.await;
}).await;
}

/// Round-2 test 4: Daemon-level supervisor retries:
/// - Cancel during retry backoff ends turn promptly with `StopReason::Cancelled`
/// - Disconnect + lease expiry during retry backoff buffers `StopReason::Fenced`
/// - After supervisor reconnect swaps the Lane (crash + respawn), Cancel & interject hit the NEW handle!
#[tokio::test]
async fn daemon_supervisor_backoff_cancel_fence_and_lane_swap_handles() {
    common::run_bounded("daemon_supervisor_backoff_cancel_fence_and_lane_swap_handles", async move {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);
    let repo_str = repo.display().to_string();

    let (relay_addr, _relay_stop) = start_loopback_relay().await;
    let hub_kp = StaticKeypair::generate().unwrap();
    let identity = NodeIdentity::generate().unwrap();
    let expected_pub = identity.public_key_b64();
    let hub_id = derive_hub_id(hub_kp.public_key());
    let device_id = DeviceId("dev_sup_01".into());

    // Part A: Cancel in retry backoff + Fence in retry backoff (long 10s backoff so we deterministically hit the backoff sleep!).
    {
        let mut agents = HashMap::new();
        agents.insert(
            AgentId("agy".into()),
            fake(
                AgentKind::Agy,
                json!({ "turns": [[ {"error": {"code": -32603, "message": "MODEL_CAPACITY_EXHAUSTED"}} ]] }),
            ),
        );
        let sup_cfg = SupervisorConfig {
            initial_backoff: Duration::from_secs(10),
            max_backoff: Duration::from_secs(10),
            ..SupervisorConfig::default()
        };
        let mut runtime = NodeRuntime::new(NodeConfig {
            platform: "macos".into(),
            home_dir: tmp.path().join("home-a"),
            cache_dir: tmp.path().join("cache-a"),
            node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
            expect_hub: Some(hub_id.clone()),
            headless: false,
            agents,
            supervisor: sup_cfg,
            rollover: RolloverConfig::default(),
            run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
            run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
            probe_on_connect: false,
            probe: ut_node::probes::ProbeOptions::default(),
        });

        let cid1 = ChannelId::random().unwrap();
        let url1 = format!("ws://{relay_addr}/v1/channel/{cid1}");
        let h1 = {
            let url_c = url1.clone();
            let kp = hub_kp.clone();
            let pubk = expected_pub.clone();
            let hid = hub_id.clone();
            let did = device_id.clone();
            let repo_s = repo_str.clone();
            tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&url_c, cid1, &kp).await;
                handshake_welcome(
                    &mut hub,
                    &pubk,
                    &hid,
                    &did,
                    80,
                    250,
                    Some(seat_grant_agy(1)),
                )
                .await;

                // 1) Start turn -> hits NoCapacity -> enters 10s backoff -> Cancel cancels immediately!
                hub.send(&start_seat_session_cmd(
                    "cmd-sup-1",
                    "console:main",
                    "run-backoff-cancel",
                    1,
                    &repo_s,
                    "go",
                ))
                .await;
                // Wait for the Error event signaling supervisor entered backoff.
                loop {
                    match hub.recv().await {
                        NodeFrame::Event(ef) if matches!(ef.event, AgentEvent::Error { .. }) => {
                            break;
                        }
                        NodeFrame::Heartbeat(hb) => {
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 1, runs: Vec::new(),
                            })
                            .await;
                        }
                        _ => {}
                    }
                }
                let cancel_at = Instant::now();
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-cancel-backoff".into(),
                    cmd: NodeCmd::Cancel {
                        fence: Fence {
                            lane: LaneId("console:main".into()),
                            run: RunId("run-backoff-cancel".into()),
                            attempt: 1,
                            epoch: Some(1),
                        },
                    },
                }))
                .await;
                loop {
                    match hub.recv().await {
                        NodeFrame::Event(ef)
                            if matches!(
                                ef.event,
                                AgentEvent::TurnEnded {
                                    stop_reason: StopReason::Cancelled,
                                    ..
                                }
                            ) =>
                        {
                            assert!(
                                cancel_at.elapsed() < Duration::from_secs(2),
                                "cancel during 10s backoff must resolve promptly"
                            );
                            break;
                        }
                        NodeFrame::Heartbeat(hb) => {
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 1, runs: Vec::new(),
                            })
                            .await;
                        }
                        _ => {}
                    }
                }

                // 2) Start another turn -> enters 10s backoff -> drop connection -> lease expires -> Fenced buffered!
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-sup-2".into(),
                    cmd: NodeCmd::Prompt {
                        fence: Fence {
                            lane: LaneId("console:main".into()),
                            run: RunId("run-backoff-fence".into()),
                            attempt: 1,
                            epoch: Some(1),
                        },
                        input: TurnInput {
                            text: "go2".into(),
                            attachments: vec![],
                            inputs: vec![],
                        },
                        interject: false,
                        bridge: Some(BridgeGrant {
                            token: SecretToken("ut1.sup2.secret".into()),
                            expires_at: 9_999_999_999_000,
                        }),
                        agent: None,
                    },
                }))
                .await;
                loop {
                    match hub.recv().await {
                        NodeFrame::Event(ef) if matches!(ef.event, AgentEvent::Error { .. }) => {
                            break;
                        }
                        NodeFrame::Heartbeat(hb) => {
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 1, runs: Vec::new(),
                            })
                            .await;
                        }
                        _ => {}
                    }
                }
                hub.close().await;
            })
        };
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
        assert!(runtime.run_loop(&mut link1, w1, sd1_rx).await.is_err());
        h1.await.unwrap();

        tokio::time::sleep(Duration::from_millis(450)).await;

        // Reconnect with same epoch and verify Fenced from backoff was buffered and delivered!
        let cid2 = ChannelId::random().unwrap();
        let url2 = format!("ws://{relay_addr}/v1/channel/{cid2}");
        let h2 = {
            let url_c = url2.clone();
            let kp = hub_kp.clone();
            let pubk = expected_pub.clone();
            let hid = hub_id.clone();
            let did = device_id.clone();
            tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&url_c, cid2, &kp).await;
                handshake_welcome(
                    &mut hub,
                    &pubk,
                    &hid,
                    &did,
                    200,
                    5_000,
                    Some(seat_grant_agy(1)),
                )
                .await;
                loop {
                    match hub.recv().await {
                        NodeFrame::Event(ef)
                            if matches!(
                                ef.event,
                                AgentEvent::TurnEnded {
                                    stop_reason: StopReason::Fenced,
                                    ..
                                }
                            ) =>
                        {
                            assert_eq!(ef.fence.run, RunId("run-backoff-fence".into()));
                            break;
                        }
                        NodeFrame::Heartbeat(_) => {}
                        _ => {}
                    }
                }
            })
        };
        let mut link2 = RelayLink::connect(&url2, cid2, hub_kp.public_key())
            .await
            .unwrap();
        let w2 = link2
            .authenticate(
                runtime.build_hello(false).await,
                device_id.clone(),
                &identity,
            )
            .await
            .unwrap();
        let (sd2_tx, sd2_rx) = oneshot::channel();
        let n2 = tokio::spawn(async move {
            let _ = runtime.run_loop(&mut link2, w2, sd2_rx).await;
            runtime.shutdown_all().await;
            link2.close().await;
        });
        tokio::time::timeout(Duration::from_secs(10), h2)
            .await
            .unwrap()
            .unwrap();
        let _ = sd2_tx.send(());
        let _ = n2.await;
    }

    // Part B: Crash-and-respawn swaps Lane inside supervisor -> interject & cancel hit the NEW handle!
    {
        // Use a tiny shell script that runs crash-on-1st-start, then slow-steerable-on-2nd-start.
        let marker = tmp.path().join("crashed-once.flag");
        let wrapper = tmp.path().join("swap-agent.sh");
        let fake_bin = env!("CARGO_BIN_EXE_fake-acp");
        let script1 = json!({ "turns": [[ {"chunk": "before-crash"}, {"exit": 1} ]] }).to_string();
        let script2 = json!({
            "steer_supersedes": true,
            "session_id_seq": true,
            "turns": [
                [ {"chunk": "respawned-ready"}, {"sleep_ms": 5000}, {"chunk": "done"} ]
            ]
        })
        .to_string();
        let s1_path = tmp.path().join("s1.json");
        let s2_path = tmp.path().join("s2.json");
        std::fs::write(&s1_path, script1).unwrap();
        std::fs::write(&s2_path, script2).unwrap();
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nif [ ! -f '{}' ]; then\n  touch '{}'\n  exec '{}' '{}'\nelse\n  exec '{}' '{}'\nfi\n",
                marker.display(),
                marker.display(),
                fake_bin,
                s1_path.display(),
                fake_bin,
                s2_path.display(),
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let mut agents = HashMap::new();
        let mut p = AgentPatch::generic(wrapper, vec![]);
        p.kind = AgentKind::Agy;
        agents.insert(AgentId("agy".into()), p);

        let sup_cfg = SupervisorConfig {
            initial_backoff: Duration::from_millis(50),
            max_backoff: Duration::from_millis(100),
            ..SupervisorConfig::default()
        };
        let mut runtime = NodeRuntime::new(NodeConfig {
            platform: "macos".into(),
            home_dir: tmp.path().join("home-b"),
            cache_dir: tmp.path().join("cache-b"),
            node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
            expect_hub: Some(hub_id.clone()),
            headless: false,
            agents,
            supervisor: sup_cfg,
            rollover: RolloverConfig::default(),
            run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
            run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
            probe_on_connect: false,
            probe: ut_node::probes::ProbeOptions::default(),
        });

        let cid = ChannelId::random().unwrap();
        let url = format!("ws://{relay_addr}/v1/channel/{cid}");
        let hub_task = {
            let url_c = url.clone();
            let kp = hub_kp.clone();
            let pubk = expected_pub.clone();
            let hid = hub_id.clone();
            let did = device_id.clone();
            let repo_s = repo_str.clone();
            tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&url_c, cid, &kp).await;
                handshake_welcome(
                    &mut hub,
                    &pubk,
                    &hid,
                    &did,
                    100,
                    5_000,
                    Some(seat_grant_agy(1)),
                )
                .await;

                hub.send(&start_seat_session_cmd(
                    "cmd-swap",
                    "console:main",
                    "run-swap",
                    1,
                    &repo_s,
                    "start",
                ))
                .await;

                // Wait until 2nd SessionStarted + "respawned-ready" proves the lane was swapped!
                let mut started_count = 0usize;
                let mut saw_respawned = false;
                while !(started_count >= 2 && saw_respawned) {
                    match hub.recv().await {
                        NodeFrame::Event(ef) => match ef.event {
                            AgentEvent::SessionStarted { .. } => started_count += 1,
                            AgentEvent::MessageChunk { text, .. }
                                if text.contains("respawned-ready") =>
                            {
                                saw_respawned = true;
                            }
                            _ => {}
                        },
                        NodeFrame::Heartbeat(hb) => {
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 1, runs: Vec::new(),
                            })
                            .await;
                        }
                        _ => {}
                    }
                }

                // Interject MUST reach the NEW swapped LaneHandle!
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-steer-new".into(),
                    cmd: NodeCmd::Prompt {
                        fence: Fence {
                            lane: LaneId("console:main".into()),
                            run: RunId("run-swap".into()),
                            attempt: 1,
                            epoch: Some(1),
                        },
                        input: TurnInput {
                            text: "HIT_NEW_HANDLE".into(),
                            attachments: vec![],
                            inputs: vec![InputId("in-new".into())],
                        },
                        interject: true,
                        bridge: None,
                        agent: None,
                    },
                }))
                .await;
                loop {
                    match hub.recv().await {
                        NodeFrame::Event(ef) => {
                            if let AgentEvent::InterjectResult { applied, .. } = ef.event {
                                assert!(applied, "interject must apply to the NEW swapped handle");
                                break;
                            }
                        }
                        NodeFrame::Heartbeat(hb) => {
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 1, runs: Vec::new(),
                            })
                            .await;
                        }
                        _ => {}
                    }
                }

                // Cancel MUST ALSO reach the NEW swapped LaneHandle!
                let cancel_at = Instant::now();
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-cancel-new".into(),
                    cmd: NodeCmd::Cancel {
                        fence: Fence {
                            lane: LaneId("console:main".into()),
                            run: RunId("run-swap".into()),
                            attempt: 1,
                            epoch: Some(1),
                        },
                    },
                }))
                .await;
                loop {
                    match hub.recv().await {
                        NodeFrame::Event(ef)
                            if matches!(
                                ef.event,
                                AgentEvent::TurnEnded {
                                    stop_reason: StopReason::Cancelled,
                                    ..
                                }
                            ) =>
                        {
                            assert!(cancel_at.elapsed() < Duration::from_secs(2));
                            break;
                        }
                        NodeFrame::Heartbeat(hb) => {
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 1, runs: Vec::new(),
                            })
                            .await;
                        }
                        _ => {}
                    }
                }
            })
        };
        let mut link = RelayLink::connect(&url, cid, hub_kp.public_key())
            .await
            .unwrap();
        let w = link
            .authenticate(runtime.build_hello(false).await, device_id, &identity)
            .await
            .unwrap();
        let (sd_tx, sd_rx) = oneshot::channel();
        let node_task = tokio::spawn(async move {
            let _ = runtime.run_loop(&mut link, w, sd_rx).await;
            runtime.shutdown_all().await;
            link.close().await;
        });
        tokio::time::timeout(Duration::from_secs(15), hub_task)
            .await
            .unwrap()
            .unwrap();
        let _ = sd_tx.send(());
        let _ = node_task.await;
    }
}).await;
}

/// Round-2 test 5:
/// - Must-fix 1: `SeatGrant` immediately followed by `StartSession` preserves order;
///   `Cancel` / `SeatRevoke` during the `session/new` startup window aborts startup cleanly.
/// - Must-fix 2: Disconnecting mid-flush on `HeartbeatAck` does NOT panic on reconnect and
///   preserves unsent buffered events!
#[tokio::test]
async fn startup_window_cancel_revoke_ordering_and_flush_mid_disconnect() {
    common::run_bounded("startup_window_cancel_revoke_ordering_and_flush_mid_disconnect", async move {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);
    let repo_str = repo.display().to_string();

    let (relay_addr, _relay_stop) = start_loopback_relay().await;
    let hub_kp = StaticKeypair::generate().unwrap();
    let identity = NodeIdentity::generate().unwrap();
    let expected_pub = identity.public_key_b64();
    let hub_id = derive_hub_id(hub_kp.public_key());
    let device_id = DeviceId("dev_m1_m2".into());

    // Part A (Must-fix 1): slow `session/new` (1500ms) interrupted by Cancel and SeatRevoke,
    // plus burst `SeatGrant` -> `StartSession` ordering.
    {
        let mut agents = HashMap::new();
        agents.insert(
            AgentId("agy".into()),
            fake(
                AgentKind::Agy,
                json!({
                    "new_session_delay_ms": 1500,
                    "turns": [[ {"chunk": "SHOULD_NOT_RUN_WHEN_ABORTED"} ]]
                }),
            ),
        );
        let mut runtime = NodeRuntime::new(NodeConfig {
            platform: "macos".into(),
            home_dir: tmp.path().join("home-m1"),
            cache_dir: tmp.path().join("cache-m1"),
            node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
            expect_hub: Some(hub_id.clone()),
            headless: false,
            agents,
            supervisor: SupervisorConfig::default(),
            rollover: RolloverConfig::default(),
            run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
            run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
            probe_on_connect: false,
            probe: ut_node::probes::ProbeOptions::default(),
        });

        let cid = ChannelId::random().unwrap();
        let url = format!("ws://{relay_addr}/v1/channel/{cid}");
        let hub_task = {
            let url_c = url.clone();
            let kp = hub_kp.clone();
            let pubk = expected_pub.clone();
            let hid = hub_id.clone();
            let did = device_id.clone();
            let repo_s = repo_str.clone();
            tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&url_c, cid, &kp).await;
                // Welcome with NO initial seat; SeatGrant will arrive in a burst with StartSession!
                handshake_welcome(&mut hub, &pubk, &hid, &did, 100, 5_000, None).await;

                // 1) Burst: SeatGrant(epoch=1) + StartSession(epoch=1) + immediate Cancel during session/new!
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-grant-1".into(),
                    cmd: NodeCmd::SeatGrant(seat_grant_agy(1)),
                }))
                .await;
                hub.send(&start_seat_session_cmd(
                    "cmd-start-cancel-win",
                    "console:main",
                    "run-cancel-win",
                    1,
                    &repo_s,
                    "slow start",
                ))
                .await;
                tokio::time::sleep(Duration::from_millis(120)).await;
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-cancel-win".into(),
                    cmd: NodeCmd::Cancel {
                        fence: Fence {
                            lane: LaneId("console:main".into()),
                            run: RunId("run-cancel-win".into()),
                            attempt: 1,
                            epoch: Some(1),
                        },
                    },
                }))
                .await;

                let mut saw_grant = false;
                let mut saw_start_rejected = false;
                let mut saw_cancel_ok = false;
                while !(saw_grant && saw_start_rejected && saw_cancel_ok) {
                    match hub.recv().await {
                        NodeFrame::Result(r) if r.id == "cmd-grant-1" => {
                            assert!(matches!(r.outcome, CommandOutcome::Ok));
                            saw_grant = true;
                        }
                        NodeFrame::Result(r) if r.id == "cmd-start-cancel-win" => {
                            assert!(
                                matches!(r.outcome, CommandOutcome::Rejected { .. }),
                                "StartSession cancelled during startup window must be Rejected: {r:?}"
                            );
                            saw_start_rejected = true;
                        }
                        NodeFrame::Result(r) if r.id == "cmd-cancel-win" => {
                            assert!(matches!(r.outcome, CommandOutcome::Ok));
                            saw_cancel_ok = true;
                        }
                        NodeFrame::Event(ef) => {
                            panic!("aborted StartSession must NOT emit any turn events: {ef:?}");
                        }
                        NodeFrame::Heartbeat(hb) => {
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 1, runs: Vec::new(),
                            })
                            .await;
                        }
                        _ => {}
                    }
                }

                // 2) StartSession(epoch=1) followed immediately by SeatRevoke(epoch=1) during session/new!
                hub.send(&start_seat_session_cmd(
                    "cmd-start-revoke-win",
                    "console:main",
                    "run-revoke-win",
                    1,
                    &repo_s,
                    "slow start 2",
                ))
                .await;
                tokio::time::sleep(Duration::from_millis(120)).await;
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-revoke-win".into(),
                    cmd: NodeCmd::SeatRevoke { epoch: 1 },
                }))
                .await;

                let mut saw_start2_rejected = false;
                let mut saw_revoke_ok = false;
                while !(saw_start2_rejected && saw_revoke_ok) {
                    match hub.recv().await {
                        NodeFrame::Result(r) if r.id == "cmd-start-revoke-win" => {
                            assert!(
                                matches!(r.outcome, CommandOutcome::Rejected { .. }),
                                "StartSession revoked during startup window must be Rejected: {r:?}"
                            );
                            saw_start2_rejected = true;
                        }
                        NodeFrame::Result(r) if r.id == "cmd-revoke-win" => {
                            assert!(matches!(r.outcome, CommandOutcome::Ok));
                            saw_revoke_ok = true;
                        }
                        NodeFrame::Event(ef) => {
                            panic!("revoked StartSession must NOT emit any events: {ef:?}");
                        }
                        NodeFrame::Heartbeat(hb) => {
                            assert!(
                                hb.sessions.is_empty(),
                                "heartbeat must NOT report revoked startup lane: {:?}",
                                hb.sessions
                            );
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 1, runs: Vec::new(),
                            })
                            .await;
                        }
                        _ => {}
                    }
                }

                // 3) Verify burst SeatGrant(epoch=2) + StartSession(epoch=2) succeeds cleanly!
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-grant-2".into(),
                    cmd: NodeCmd::SeatGrant(seat_grant_agy(2)),
                }))
                .await;
                hub.send(&start_seat_session_cmd(
                    "cmd-start-burst-ok",
                    "console:main",
                    "run-burst-ok",
                    2,
                    &repo_s,
                    "burst ok",
                ))
                .await;
                let mut saw_burst_end = false;
                while !saw_burst_end {
                    match hub.recv().await {
                        NodeFrame::Result(r) if r.id == "cmd-start-burst-ok" => {
                            assert!(
                                matches!(r.outcome, CommandOutcome::Ok),
                                "SeatGrant + StartSession burst must succeed: {r:?}"
                            );
                        }
                        NodeFrame::Event(ef)
                            if matches!(
                                ef.event,
                                AgentEvent::TurnEnded {
                                    stop_reason: StopReason::EndTurn,
                                    ..
                                }
                            ) =>
                        {
                            assert_eq!(ef.fence.epoch, Some(2));
                            saw_burst_end = true;
                        }
                        NodeFrame::Heartbeat(hb) => {
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 2, runs: Vec::new(),
                            })
                            .await;
                        }
                        _ => {}
                    }
                }
            })
        };
        let mut link = RelayLink::connect(&url, cid, hub_kp.public_key())
            .await
            .unwrap();
        let w = link
            .authenticate(
                runtime.build_hello(false).await,
                device_id.clone(),
                &identity,
            )
            .await
            .unwrap();
        let (sd_tx, sd_rx) = oneshot::channel();
        let node_task = tokio::spawn(async move {
            let _ = runtime.run_loop(&mut link, w, sd_rx).await;
            runtime.shutdown_all().await;
            link.close().await;
        });
        tokio::time::timeout(Duration::from_secs(15), hub_task)
            .await
            .unwrap()
            .unwrap();
        let _ = sd_tx.send(());
        let _ = node_task.await;
    }

    // Part B (Must-fix 2): Flush mid-disconnect on HeartbeatAck must NOT panic on reconnect and
    // must re-queue unsent buffered events!
    {
        let mut runtime = NodeRuntime::new(NodeConfig {
            platform: "macos".into(),
            home_dir: tmp.path().join("home-m2"),
            cache_dir: tmp.path().join("cache-m2"),
            node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
            expect_hub: Some(hub_id.clone()),
            headless: false,
            agents: HashMap::new(),
            supervisor: SupervisorConfig::default(),
            rollover: RolloverConfig::default(),
            run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
            run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
            probe_on_connect: false,
            probe: ut_node::probes::ProbeOptions::default(),
        });
        // Seed epoch 1 + a batch of buffered events (including TurnEnded{Fenced}) before reconnect.
        {
            let seat_arc = runtime.seat_handle();
            let mut seat = seat_arc.lock().unwrap();
            seat.grant_seat(seat_grant_agy(1), Instant::now());
            seat.on_disconnect();
            for seq in 1..=50u64 {
                let ev = if seq == 50 {
                    AgentEvent::TurnEnded {
                        stop_reason: StopReason::Fenced,
                        snapshot: None,
                        head: None,
                        changed_during_review: vec![],
                    }
                } else {
                    // Use large chunks (~128 KiB each) so flushing spans multiple TCP writes and
                    // hits BrokenPipe/ConnectionReset when the peer closes mid-flush!
                    AgentEvent::MessageChunk {
                        item: format!("i-{seq}"),
                        text: "X".repeat(128 * 1024),
                    }
                };
                seat.buffer_event(ut_protocol::node::AgentEventFrame {
                    fence: Fence {
                        lane: LaneId("console:main".into()),
                        run: RunId("run-flush".into()),
                        attempt: 1,
                        epoch: Some(1),
                    },
                    seq,
                    ts: 1,
                    event: ev,
                });
            }
        }

        // Conn 1: AwaitingEpoch -> hub sends HeartbeatAck{epoch:1} and IMMEDIATELY closes the socket!
        let cid1 = ChannelId::random().unwrap();
        let url1 = format!("ws://{relay_addr}/v1/channel/{cid1}");
        let h1 = {
            let url_c = url1.clone();
            let kp = hub_kp.clone();
            let pubk = expected_pub.clone();
            let hid = hub_id.clone();
            let did = device_id.clone();
            tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&url_c, cid1, &kp).await;
                handshake_welcome(&mut hub, &pubk, &hid, &did, 100, 5_000, None).await;
                let hb = match hub.recv().await {
                    NodeFrame::Heartbeat(hb) => hb,
                    other => panic!("expected Heartbeat: {other:?}"),
                };
                hub.send(&HubToNode::HeartbeatAck {
                    ts: hb.ts,
                    epoch: 1, runs: Vec::new(),
                })
                .await;
                // Immediately close socket without draining buffered events!
                drop(hub);
            })
        };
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
        let _ = runtime.run_loop(&mut link1, w1, sd1_rx).await;
        h1.await.unwrap();

        // Conn 2: MUST NOT PANIC (`out_rx` was restored!) and delivers remaining buffered events including seq=50 Fenced!
        let cid2 = ChannelId::random().unwrap();
        let url2 = format!("ws://{relay_addr}/v1/channel/{cid2}");
        let h2 = {
            let url_c = url2.clone();
            let kp = hub_kp.clone();
            let pubk = expected_pub.clone();
            let hid = hub_id.clone();
            let did = device_id.clone();
            tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&url_c, cid2, &kp).await;
                handshake_welcome(
                    &mut hub,
                    &pubk,
                    &hid,
                    &did,
                    100,
                    5_000,
                    Some(seat_grant_agy(1)),
                )
                .await;
                let mut saw_fenced = false;
                let mut prev_seq = 0u64;
                // If Conn 1 happened to flush all 50 into OS buffers before RST, buffer count is 0;
                // otherwise we MUST see monotonically increasing seqs ending with TurnEnded{Fenced}!
                let deadline = Instant::now() + Duration::from_secs(3);
                while Instant::now() < deadline && !saw_fenced {
                    match tokio::time::timeout(Duration::from_millis(400), hub.recv()).await {
                        Ok(NodeFrame::Event(ef)) => {
                            assert!(ef.seq > prev_seq, "events must arrive in strict seq order");
                            prev_seq = ef.seq;
                            if matches!(
                                ef.event,
                                AgentEvent::TurnEnded {
                                    stop_reason: StopReason::Fenced,
                                    ..
                                }
                            ) {
                                saw_fenced = true;
                            }
                        }
                        Ok(NodeFrame::Heartbeat(hb)) => {
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 1, runs: Vec::new(),
                            })
                            .await;
                            // Once a heartbeat arrives after Welcome(Some(same_epoch)) flush completed, stop waiting.
                            if prev_seq == 0 {
                                break;
                            }
                        }
                        _ => break,
                    }
                }
                if prev_seq > 0 {
                    assert!(
                        saw_fenced,
                        "buffered TurnEnded{{Fenced}} must not be lost on mid-flush disconnect"
                    );
                }
            })
        };
        let mut link2 = RelayLink::connect(&url2, cid2, hub_kp.public_key())
            .await
            .unwrap();
        let w2 = link2
            .authenticate(runtime.build_hello(false).await, device_id, &identity)
            .await
            .unwrap();
        let (sd2_tx, sd2_rx) = oneshot::channel();
        let n2 = tokio::spawn(async move {
            let _ = runtime.run_loop(&mut link2, w2, sd2_rx).await;
            runtime.shutdown_all().await;
            link2.close().await;
        });
        tokio::time::timeout(Duration::from_secs(10), h2)
            .await
            .unwrap()
            .unwrap();
        let _ = sd2_tx.send(());
        let _ = n2.await;
    }
}).await;
}

/// Round-2 test 6: Real `ut-node` CLI binary integration test covering:
/// - Reconnect loop after relay disconnect
/// - `SIGTERM` graceful shutdown with zero orphan agent child processes
/// - `HubToNode::Refused` clean shutdown with non-zero exit and zero orphan agent child processes
#[cfg(unix)]
#[tokio::test]
async fn main_binary_reconnect_loop_sigterm_refused_and_no_orphans() {
    common::run_bounded("main_binary_reconnect_loop_sigterm_refused_and_no_orphans", async move {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);
    let repo_str = repo.display().to_string();

    let (relay_addr, _relay_stop) = start_loopback_relay().await;
    let hub_kp = StaticKeypair::generate().unwrap();
    let hub_key_b64 = B64.encode(hub_kp.public_key());
    let hub_id = derive_hub_id(hub_kp.public_key());
    let device_id = DeviceId("dev_cli_e2e".into());

    // Wrapper that records the fake-acp PID to a file before exec-ing fake-acp with a slow turn.
    let pid_file = tmp.path().join("agent.pid");
    let script_path = tmp.path().join("slow.json");
    std::fs::write(
        &script_path,
        json!({ "turns": [[ {"chunk": "bin-alive"}, {"sleep_ms": 30000} ]] }).to_string(),
    )
    .unwrap();
    let wrapper = tmp.path().join("fake-agy.sh");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\necho $$ > '{}'\nexec '{}' '{}'\n",
            pid_file.display(),
            env!("CARGO_BIN_EXE_fake-acp"),
            script_path.display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // 1) Reconnect loop + SIGTERM + zero orphans:
    let relay_base = format!("ws://{relay_addr}");
    let identity_path = tmp.path().join("node1.key");
    let identity = NodeIdentity::load_or_create(&identity_path).unwrap();
    let expected_pub = identity.public_key_b64();

    let mut ut_node_child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ut-node"))
        .args([
            "run",
            "--relay",
            &relay_base,
            "--hub-key",
            &hub_key_b64,
            "--device-id",
            &device_id.0,
            "--identity",
            &identity_path.display().to_string(),
            "--home",
            &tmp.path().join("home1").display().to_string(),
            "--cache",
            &tmp.path().join("cache1").display().to_string(),
            "--agy",
            &wrapper.display().to_string(),
            "--no-probe-on-connect",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn ut-node binary");
    let node_pid = ut_node_child.id().unwrap();

    // Hub Conn 1: authenticate, start a long turn, confirm agent PID alive, then drop link!
    {
        let mut hub1 = FakeHubConn::accept_any(&relay_base, &hub_kp).await;
        handshake_welcome(
            &mut hub1,
            &expected_pub,
            &hub_id,
            &device_id,
            100,
            5_000,
            Some(seat_grant_agy(1)),
        )
        .await;
        hub1.send(&start_seat_session_cmd(
            "cmd-bin-1",
            "console:main",
            "run-bin-1",
            1,
            &repo_str,
            "work",
        ))
        .await;
        loop {
            match hub1.recv().await {
                NodeFrame::Event(ef) if matches!(ef.event, AgentEvent::MessageChunk { ref text, .. } if text.contains("bin-alive")) =>
                {
                    break;
                }
                NodeFrame::Heartbeat(hb) => {
                    hub1.send(&HubToNode::HeartbeatAck {
                        ts: hb.ts,
                        epoch: 1, runs: Vec::new(),
                    })
                    .await;
                }
                _ => {}
            }
        }
        hub1.close().await;
    }

    let agent_pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("wrapper wrote pidfile")
        .trim()
        .parse()
        .unwrap();
    assert!(
        pid_is_alive(agent_pid),
        "agent child {agent_pid} should be alive across reconnect"
    );

    // Hub Conn 2: verify `ut-node` binary automatically reconnects over the same channel!
    let mut hub2 = tokio::time::timeout(
        Duration::from_secs(10),
        FakeHubConn::accept_any(&relay_base, &hub_kp),
    )
    .await
    .expect("ut-node binary must reconnect after hub disconnect");
    handshake_welcome(
        &mut hub2,
        &expected_pub,
        &hub_id,
        &device_id,
        100,
        5_000,
        Some(seat_grant_agy(1)),
    )
    .await;

    // Send SIGTERM to the real `ut-node` binary -> must exit cleanly AND kill agent_pid!
    let _ = Command::new("kill")
        .args(["-TERM", &node_pid.to_string()])
        .status();
    let status = tokio::time::timeout(Duration::from_secs(8), ut_node_child.wait())
        .await
        .expect("ut-node must exit promptly on SIGTERM")
        .unwrap();
    assert!(
        status.success(),
        "ut-node should exit 0 on SIGTERM: {status:?}"
    );
    assert!(
        wait_until_pid_dead(agent_pid, Duration::from_secs(5)).await,
        "agent child PID {agent_pid} must NOT survive SIGTERM as an orphan!"
    );
    hub2.close().await;

    // 2) HubToNode::Refused mid-run must exit non-zero AND kill running agent child (zero orphans)!
    let _ = std::fs::remove_file(&pid_file);
    let mut ut_node_refused = tokio::process::Command::new(env!("CARGO_BIN_EXE_ut-node"))
        .args([
            "run",
            "--relay",
            &relay_base,
            "--hub-key",
            &hub_key_b64,
            "--device-id",
            &device_id.0,
            "--identity",
            &identity_path.display().to_string(),
            "--home",
            &tmp.path().join("home2").display().to_string(),
            "--cache",
            &tmp.path().join("cache2").display().to_string(),
            "--agy",
            &wrapper.display().to_string(),
            "--no-probe-on-connect",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn ut-node binary for Refused test");

    let mut hub_r = FakeHubConn::accept_any(&relay_base, &hub_kp).await;
    handshake_welcome(
        &mut hub_r,
        &expected_pub,
        &hub_id,
        &device_id,
        100,
        5_000,
        Some(seat_grant_agy(1)),
    )
    .await;
    hub_r
        .send(&start_seat_session_cmd(
            "cmd-bin-refused",
            "console:main",
            "run-bin-refused",
            1,
            &repo_str,
            "work",
        ))
        .await;
    loop {
        match hub_r.recv().await {
            NodeFrame::Event(ef) if matches!(ef.event, AgentEvent::MessageChunk { ref text, .. } if text.contains("bin-alive")) =>
            {
                break;
            }
            NodeFrame::Heartbeat(hb) => {
                hub_r
                    .send(&HubToNode::HeartbeatAck {
                        ts: hb.ts,
                        epoch: 1, runs: Vec::new(),
                    })
                    .await;
            }
            _ => {}
        }
    }
    let agent_pid2: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(pid_is_alive(agent_pid2));

    hub_r
        .send(&HubToNode::Refused(HandshakeRefusal {
            reason: RefusalReason::DeviceRevoked,
            message: "revoked by owner".into(),
        }))
        .await;
    let status2 = tokio::time::timeout(Duration::from_secs(8), ut_node_refused.wait())
        .await
        .expect("ut-node must exit promptly on HubToNode::Refused")
        .unwrap();
    assert!(!status2.success(), "ut-node must exit non-zero on Refused");
    assert!(
        wait_until_pid_dead(agent_pid2, Duration::from_secs(5)).await,
        "agent child PID {agent_pid2} must NOT survive Refused as an orphan!"
    );
    hub_r.close().await;
}).await;
}

/// Round-2 test 7 + Item 3 + Blob cleanup:
/// - D22: agy/pi OneShot succeed with `native_tools_unrestricted = true`; claude OneShot succeeds
///   with `native_tools_unrestricted = false` and deletes consumed temp blob immediately.
/// - D23: agy `StartSession(ReadOnly)` patrol detects files edited during the turn in
///   `TurnEnded.changed_during_review` without failing or reverting.
/// - Item 3: `RunCommand` enforces `can_start_turn`, monotonic `seq` (not hardcoded 1), output
///   byte cap, and `Cancel` kills its process group.
#[tokio::test]
async fn d22_oneshot_d23_readonly_patrol_change_detection_and_run_command_hardening() {
    common::run_bounded("d22_oneshot_d23_readonly_patrol_change_detection_and_run_command_hardening", async move {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    init_git_repo(&repo);
    let repo_str = repo.display().to_string();

    // Plant a stale leftover temp file in `<cache>/blobs/` to verify NodeRuntime::new sweeps it!
    let stale_blob = cache.join("blobs").join("stale-leftover.tmp");
    std::fs::create_dir_all(stale_blob.parent().unwrap()).unwrap();
    std::fs::write(&stale_blob, "old").unwrap();

    let mutated_file = repo.join("patrol_unexpected.txt");
    let mut agents = HashMap::new();
    agents.insert(
        AgentId("agy".into()),
        fake(
            AgentKind::Agy,
            json!({
                "turns": [[
                    {"silent_write": {"path": mutated_file.display().to_string(), "content": "patrol edit"}},
                    {"chunk": "patrol-report"}
                ]]
            }),
        ),
    );
    agents.insert(
        AgentId("pi".into()),
        fake(AgentKind::Pi, json!({ "turns": [[ {"chunk": "pi-ok"} ]] })),
    );
    agents.insert(
        AgentId("claude-agent-acp".into()),
        fake(
            AgentKind::ClaudeAgentAcp,
            json!({ "turns": [[ {"chunk": "claude-ok"} ]] }),
        ),
    );

    let (relay_addr, _relay_stop) = start_loopback_relay().await;
    let hub_kp = StaticKeypair::generate().unwrap();
    let cid = ChannelId::random().unwrap();
    let url = format!("ws://{relay_addr}/v1/channel/{cid}");
    let identity = NodeIdentity::generate().unwrap();
    let expected_pub = identity.public_key_b64();
    let hub_id = derive_hub_id(hub_kp.public_key());
    let device_id = DeviceId("dev_d22_d23".into());

    let mut runtime = NodeRuntime::new(NodeConfig {
        platform: "macos".into(),
        home_dir: tmp.path().join("home"),
        cache_dir: cache.clone(),
        node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
        expect_hub: Some(hub_id.clone()),
        headless: false,
        agents,
        supervisor: SupervisorConfig::default(),
        rollover: RolloverConfig::default(),
        run_command_timeout: Duration::from_secs(10),
        run_command_max_output_bytes: 64,
        probe_on_connect: false,
        probe: ut_node::probes::ProbeOptions::default(),
    });
    assert!(
        !stale_blob.exists(),
        "NodeRuntime::new must sweep stale blobs dir"
    );

    let hub_url = url.clone();
    let hub_kp_c = hub_kp.clone();
    let hub_id_c = hub_id.clone();
    let dev_id_c = device_id.clone();
    let mutated_check = mutated_file.clone();
    let cache_blobs = cache.join("blobs");
    let hub_task = tokio::spawn(async move {
        let mut hub = FakeHubConn::accept(&hub_url, cid, &hub_kp_c).await;
        handshake_welcome(
            &mut hub,
            &expected_pub,
            &hub_id_c,
            &dev_id_c,
            200,
            5_000,
            Some(seat_grant_agy(1)),
        )
        .await;

        // 1) D22: agy & pi OneShot return `native_tools_unrestricted = true`.
        for ag in ["agy", "pi"] {
            hub.send(&HubToNode::Command(NodeCommand {
                id: format!("os-{ag}"),
                cmd: NodeCmd::OneShot(OneShot {
                    call_id: format!("c-{ag}"),
                    role: RoleName::Triage,
                    agent: AgentSpec {
                        agent: AgentId(ag.into()),
                        model: None,
                        thinking: None,
                    },
                    prompt: "classify".into(),
                    data: vec![],
                    output_schema: None,
                }),
            }))
            .await;
            let r = next_result(&mut hub).await;
            assert!(matches!(
                r.outcome,
                CommandOutcome::OneShot {
                    native_tools_unrestricted: true,
                    ..
                }
            ));
        }

        // 2) Blob consumed by OneShot is deleted immediately after use.
        let (bref, bchunk) = make_blob_chunk(b"ephemeral payload");
        hub.send(&HubToNode::Blob(bchunk)).await;
        hub.send(&HubToNode::Command(NodeCommand {
            id: "os-claude-blob".into(),
            cmd: NodeCmd::OneShot(OneShot {
                call_id: "c-claude".into(),
                role: RoleName::Triage,
                agent: AgentSpec {
                    agent: AgentId("claude-agent-acp".into()),
                    model: None,
                    thinking: None,
                },
                prompt: "classify".into(),
                data: vec![bref.clone()],
                output_schema: None,
            }),
        }))
        .await;
        let r = next_result(&mut hub).await;
        assert!(matches!(
            r.outcome,
            CommandOutcome::OneShot {
                native_tools_unrestricted: false,
                ..
            }
        ));
        let remaining_blobs = std::fs::read_dir(&cache_blobs)
            .map(|it| it.count())
            .unwrap_or(0);
        assert_eq!(
            remaining_blobs, 0,
            "consumed blob temp file must be deleted"
        );

        // 3) D23: agy ReadOnly patrol that edits a file reports it in TurnEnded.changed_during_review
        //    without failing or auto-reverting!
        // Remove any file created by step 1's unrestricted agy OneShot so the workspace starts clean.
        let _ = std::fs::remove_file(&mutated_check);
        assert!(!mutated_check.exists());
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-patrol-d23".into(),
            cmd: NodeCmd::StartSession(Box::new(StartSession {
                fence: Fence {
                    lane: LaneId("patrol:d23".into()),
                    run: RunId("run-patrol-d23".into()),
                    attempt: 1,
                    epoch: None,
                },
                role: RoleName::Patrol,
                agent: AgentSpec {
                    agent: AgentId("agy".into()),
                    model: None,
                    thinking: None,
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
                    system: "Patrol".into(),
                    resume_context: None,
                    progress: None,
                },
                bridge: BridgeGrant {
                    token: SecretToken("ut1.patrol.d23".into()),
                    expires_at: 9_999_999_999_000,
                },
                input: TurnInput {
                    text: "inspect".into(),
                    attachments: vec![],
                    inputs: vec![],
                },
                headless: false,
            })),
        }))
        .await;
        let mut saw_d23_changed = false;
        while !saw_d23_changed {
            match hub.recv().await {
                NodeFrame::Event(ef) if ef.fence.lane == LaneId("patrol:d23".into()) => {
                    if let AgentEvent::TurnEnded {
                        stop_reason,
                        changed_during_review,
                        ..
                    } = ef.event
                    {
                        assert_eq!(stop_reason, StopReason::EndTurn);
                        assert_eq!(
                            changed_during_review,
                            vec!["patrol_unexpected.txt".to_string()]
                        );
                        assert!(mutated_check.exists(), "D23 must not auto-revert");
                        saw_d23_changed = true;
                    }
                }
                NodeFrame::Heartbeat(hb) => {
                    hub.send(&HubToNode::HeartbeatAck {
                        ts: hb.ts,
                        epoch: 1, runs: Vec::new(),
                    })
                    .await;
                }
                _ => {}
            }
        }

        // 4) RunCommand hardening:
        // (a) Wrong epoch rejected via `can_start_turn`.
        hub.send(&HubToNode::Command(NodeCommand {
            id: "rc-bad-epoch".into(),
            cmd: NodeCmd::RunCommand {
                fence: Fence {
                    lane: LaneId("act:1".into()),
                    run: RunId("r-bad".into()),
                    attempt: 1,
                    epoch: Some(99),
                },
                command: "echo nope".into(),
                cwd: repo_str.clone(),
            },
        }))
        .await;
        let r = next_result(&mut hub).await;
        assert!(matches!(r.outcome, CommandOutcome::Rejected { .. }));

        // (b) Two RunCommands on the same lane, each its own run: events are numbered per
        //     (run, attempt) from 1 (the hub's cursor counts per run), and output exceeding
        //     max_output_bytes (64) is capped with truncation marker!
        let mut seqs = Vec::new();
        for i in 1..=2 {
            hub.send(&HubToNode::Command(NodeCommand {
                id: format!("rc-ok-{i}"),
                cmd: NodeCmd::RunCommand {
                    fence: Fence {
                        lane: LaneId("act:1".into()),
                        run: RunId(format!("r-ok-{i}")),
                        attempt: 1,
                        epoch: None,
                    },
                    command: "printf 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA'".into(),
                    cwd: repo_str.clone(),
                },
            }))
            .await;
            let mut got_res = false;
            let mut got_out = false;
            while !(got_res && got_out) {
                match hub.recv().await {
                    NodeFrame::Result(r) if r.id == format!("rc-ok-{i}") => {
                        assert!(matches!(r.outcome, CommandOutcome::Ok));
                        got_res = true;
                    }
                    NodeFrame::Event(ef) => {
                        if let AgentEvent::CommandOutput { text, exit_code } = ef.event {
                            assert_eq!(exit_code, Some(0));
                            assert!(text.contains("[output truncated]"), "{text}");
                            seqs.push(ef.seq);
                            got_out = true;
                        }
                    }
                    NodeFrame::Heartbeat(hb) => {
                        hub.send(&HubToNode::HeartbeatAck {
                            ts: hb.ts,
                            epoch: 1, runs: Vec::new(),
                        })
                        .await;
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(seqs, vec![1, 1], "each run numbers its events from 1");

        // (c) Cancel kills a long-running RunCommand process group promptly!
        let cancel_start = Instant::now();
        hub.send(&HubToNode::Command(NodeCommand {
            id: "rc-sleep".into(),
            cmd: NodeCmd::RunCommand {
                fence: Fence {
                    lane: LaneId("act:cancel".into()),
                    run: RunId("r-sleep".into()),
                    attempt: 1,
                    epoch: None,
                },
                command: "sleep 30".into(),
                cwd: repo_str.clone(),
            },
        }))
        .await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        hub.send(&HubToNode::Command(NodeCommand {
            id: "rc-cancel".into(),
            cmd: NodeCmd::Cancel {
                fence: Fence {
                    lane: LaneId("act:cancel".into()),
                    run: RunId("r-sleep".into()),
                    attempt: 1,
                    epoch: None,
                },
            },
        }))
        .await;
        let mut saw_sleep_done = false;
        let mut saw_cancel_done = false;
        while !(saw_sleep_done && saw_cancel_done) {
            match hub.recv().await {
                NodeFrame::Result(r) if r.id == "rc-sleep" => {
                    assert!(matches!(r.outcome, CommandOutcome::Failed { .. }), "{r:?}");
                    assert!(cancel_start.elapsed() < Duration::from_secs(3));
                    saw_sleep_done = true;
                }
                NodeFrame::Result(r) if r.id == "rc-cancel" => {
                    assert!(matches!(r.outcome, CommandOutcome::Ok));
                    saw_cancel_done = true;
                }
                NodeFrame::Heartbeat(hb) => {
                    hub.send(&HubToNode::HeartbeatAck {
                        ts: hb.ts,
                        epoch: 1, runs: Vec::new(),
                    })
                    .await;
                }
                _ => {}
            }
        }
    });

    let mut link = RelayLink::connect(&url, cid, hub_kp.public_key())
        .await
        .unwrap();
    let w = link
        .authenticate(runtime.build_hello(false).await, device_id, &identity)
        .await
        .unwrap();
    let (sd_tx, sd_rx) = oneshot::channel();
    let node_task = tokio::spawn(async move {
        let _ = runtime.run_loop(&mut link, w, sd_rx).await;
        runtime.shutdown_all().await;
        link.close().await;
    });
    tokio::time::timeout(Duration::from_secs(15), hub_task)
        .await
        .unwrap()
        .unwrap();
    let _ = sd_tx.send(());
    let _ = node_task.await;
}).await;
}

/// Round-3 test 1 (Must-fix 2): non-seat buffered events (`fence.epoch == None`) flush in strict
/// ascending `seq` order on `Fresh`, `AwaitingEpoch`, `EpochRevoked`, and `EpochChanged`, never
/// overtaken by subsequent live events.
#[tokio::test]
async fn round3_non_seat_buffered_flushes_and_late_ack_ordering() {
    common::run_bounded("round3_non_seat_buffered_flushes_and_late_ack_ordering", async move {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);
    let repo_str = repo.display().to_string();

    let (relay_addr, _relay_stop) = start_loopback_relay().await;
    let hub_kp = StaticKeypair::generate().unwrap();
    let identity = NodeIdentity::generate().unwrap();
    let expected_pub = identity.public_key_b64();
    let hub_id = derive_hub_id(hub_kp.public_key());
    let device_id = DeviceId("dev_r3_m2".into());

    // Part A: Fresh reconnect (node never held a seat) during an active non-seat turn.
    // Turn emits chunk 1 (online), disconnects while chunk 2 is buffered, reconnects (Fresh),
    // and emits chunk 3 + TurnEnded -> hub MUST observe strictly monotonic seqs without overtaking.
    {
        let mut agents = HashMap::new();
        agents.insert(
            AgentId("agy".into()),
            fake(
                AgentKind::Agy,
                json!({
                    "turns": [[
                        {"chunk": "part-1"},
                        {"sleep_ms": 350},
                        {"chunk": "part-2-buffered"},
                        {"sleep_ms": 350},
                        {"chunk": "part-3-live"}
                    ]]
                }),
            ),
        );
        let mut runtime = NodeRuntime::new(NodeConfig {
            platform: "macos".into(),
            home_dir: tmp.path().join("home-fresh"),
            cache_dir: tmp.path().join("cache-fresh"),
            node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
            expect_hub: Some(hub_id.clone()),
            headless: false,
            agents,
            supervisor: SupervisorConfig::default(),
            rollover: RolloverConfig::default(),
            run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
            run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
            probe_on_connect: false,
            probe: ut_node::probes::ProbeOptions::default(),
        });

        let cid1 = ChannelId::random().unwrap();
        let url1 = format!("ws://{relay_addr}/v1/channel/{cid1}");
        let hub1 = {
            let url_c = url1.clone();
            let kp = hub_kp.clone();
            let pubk = expected_pub.clone();
            let hid = hub_id.clone();
            let did = device_id.clone();
            let repo_s = repo_str.clone();
            tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&url_c, cid1, &kp).await;
                handshake_welcome(&mut hub, &pubk, &hid, &did, 500, 5_000, None).await;
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-nonseat-fresh".into(),
                    cmd: NodeCmd::StartSession(Box::new(StartSession {
                        fence: Fence {
                            lane: LaneId("patrol:fresh".into()),
                            run: RunId("run-fresh-1".into()),
                            attempt: 1,
                            epoch: None,
                        },
                        role: RoleName::Patrol,
                        agent: AgentSpec {
                            agent: AgentId("agy".into()),
                            model: None,
                            thinking: None,
                        },
                        mode: SessionMode::ReadOnly,
                        workdir: WorkdirSpec {
                            path: Some(repo_s),
                            remote: None,
                            branch: None,
                            worktree: false,
                        },
                        resume: None,
                        injection: Injection {
                            system: "patrol".into(),
                            resume_context: None,
                            progress: None,
                        },
                        bridge: BridgeGrant {
                            token: SecretToken("ut1.fresh.tok".into()),
                            expires_at: 9_999_999_999_000,
                        },
                        input: TurnInput {
                            text: "go".into(),
                            attachments: vec![],
                            inputs: vec![],
                        },
                        headless: false,
                    })),
                }))
                .await;

                // Wait until chunk 1 arrives, then drop the link while chunk 2 is produced offline.
                let mut seqs = Vec::new();
                loop {
                    if let NodeFrame::Event(ef) = hub.recv().await {
                        seqs.push(ef.seq);
                        if matches!(ef.event, AgentEvent::MessageChunk { ref text, .. } if text.contains("part-1"))
                        {
                            break;
                        }
                    }
                }
                hub.close().await;
                seqs
            })
        };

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
        let _ = runtime.run_loop(&mut link1, w1, sd1_rx).await;
        link1.close().await;
        let seqs_before = hub1.await.unwrap();

        // Wait offline long enough for `part-2-buffered` to land in seat.buffered_events.
        tokio::time::sleep(Duration::from_millis(450)).await;

        // Reconnect as Fresh (still no seat!).
        let cid2 = ChannelId::random().unwrap();
        let url2 = format!("ws://{relay_addr}/v1/channel/{cid2}");
        let hub2 = {
            let url_c = url2.clone();
            let kp = hub_kp.clone();
            let pubk = expected_pub.clone();
            let hid = hub_id.clone();
            let did = device_id.clone();
            tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&url_c, cid2, &kp).await;
                handshake_welcome(&mut hub, &pubk, &hid, &did, 500, 5_000, None).await;
                let mut seqs = Vec::new();
                let mut texts = Vec::new();
                loop {
                    if let NodeFrame::Event(ef) = hub.recv().await {
                        seqs.push(ef.seq);
                        match ef.event {
                            AgentEvent::MessageChunk { text, .. } => texts.push(text),
                            AgentEvent::TurnEnded { .. } => break,
                            _ => {}
                        }
                    }
                }
                (seqs, texts)
            })
        };

        let mut link2 = RelayLink::connect(&url2, cid2, hub_kp.public_key())
            .await
            .unwrap();
        let w2 = link2
            .authenticate(
                runtime.build_hello(false).await,
                device_id.clone(),
                &identity,
            )
            .await
            .unwrap();
        let (sd2_tx, sd2_rx) = oneshot::channel();
        let node2 = tokio::spawn(async move {
            let _ = runtime.run_loop(&mut link2, w2, sd2_rx).await;
            runtime.shutdown_all().await;
            link2.close().await;
        });
        let (seqs_after, texts_after) = tokio::time::timeout(Duration::from_secs(10), hub2)
            .await
            .unwrap()
            .unwrap();
        let _ = sd2_tx.send(());
        let _ = node2.await;

        let combined: Vec<u64> = seqs_before
            .into_iter()
            .chain(seqs_after.into_iter())
            .collect();
        assert!(
            combined.windows(2).all(|w| w[0] < w[1]),
            "Fresh reconnect must deliver buffered non-seat events before live events in strict ascending seq order: {combined:?}"
        );
        let joined = texts_after.join("|");
        let idx_buf = joined.find("part-2-buffered").expect("buffered chunk missing");
        let idx_live = joined.find("part-3-live").expect("live chunk missing");
        assert!(
            idx_buf < idx_live,
            "buffered non-seat chunk must arrive BEFORE live chunk on Fresh reconnect: {joined}"
        );
    }

    // Part B: AwaitingEpoch, EpochRevoked, and EpochChanged all flush non-seat buffered events
    // while keeping/discarding seat events per S2/S3.
    {
        let mut runtime = NodeRuntime::new(NodeConfig {
            platform: "macos".into(),
            home_dir: tmp.path().join("home-await"),
            cache_dir: tmp.path().join("cache-await"),
            node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
            expect_hub: Some(hub_id.clone()),
            headless: false,
            agents: HashMap::new(),
            supervisor: SupervisorConfig::default(),
            rollover: RolloverConfig::default(),
            run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
            run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
            probe_on_connect: false,
            probe: ut_node::probes::ProbeOptions::default(),
        });
        let seat_handle = runtime.seat_handle();
        let make_ev = |lane: &str, run: &str, epoch: Option<u64>, seq: u64| {
            ut_protocol::node::AgentEventFrame {
                fence: Fence {
                    lane: LaneId(lane.into()),
                    run: RunId(run.into()),
                    attempt: 1,
                    epoch,
                },
                seq,
                ts: seq as i64,
                event: AgentEvent::MessageChunk {
                    item: "m1".into(),
                    text: format!("{lane}-{seq}"),
                },
            }
        };

        // Pre-seed prior seat epoch 1, disconnect, and buffer both seat and non-seat events.
        {
            let mut s = seat_handle.lock().unwrap();
            s.grant_seat(seat_grant_agy(1), Instant::now());
            s.on_disconnect();
            s.buffer_event(make_ev("console:main", "r-seat", Some(1), 10));
            s.buffer_event(make_ev("patrol:await", "r-patrol", None, 1));
            s.buffer_event(make_ev("patrol:await", "r-patrol", None, 2));
        }

        // Reconnect with seat = None -> AwaitingEpoch: Heartbeat must arrive before buffered events.
        // Then buffer seq 3 and send HeartbeatAck { epoch: 2 } -> EpochRevoked flushes seq 1, 2, 3 and drops seat seq 10.
        let cid1 = ChannelId::random().unwrap();
        let url1 = format!("ws://{relay_addr}/v1/channel/{cid1}");
        let seat_for_hub = seat_handle.clone();
        let hub1 = {
            let url_c = url1.clone();
            let kp = hub_kp.clone();
            let pubk = expected_pub.clone();
            let hid = hub_id.clone();
            let did = device_id.clone();
            tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&url_c, cid1, &kp).await;
                handshake_welcome(&mut hub, &pubk, &hid, &did, 100, 5_000, None).await;

                let first_hb = loop {
                    match hub.recv().await {
                        NodeFrame::Heartbeat(hb) => break hb,
                        NodeFrame::Version(_) | NodeFrame::Probes { .. } | NodeFrame::ProjectFile(_) => {}
                        other => panic!("expected Heartbeat before AwaitingEpoch replay, got {other:?}"),
                    }
                };

                // Buffer another non-seat event before sending EpochRevoked ack (epoch=2).
                seat_for_hub
                    .lock()
                    .unwrap()
                    .buffer_event(make_ev("patrol:await", "r-patrol", None, 3));
                hub.send(&HubToNode::HeartbeatAck {
                    ts: first_hb.ts,
                    epoch: 2, runs: Vec::new(),
                })
                .await;

                let mut replayed = Vec::new();
                while replayed.len() < 3 {
                    match hub.recv().await {
                        NodeFrame::Event(ef) => {
                            assert_eq!(ef.fence.epoch, None, "stale seat event leaked: {ef:?}");
                            replayed.push(ef.seq);
                        }
                        NodeFrame::Heartbeat(_) => {}
                        NodeFrame::Version(_) | NodeFrame::Probes { .. } | NodeFrame::ProjectFile(_) => {}
                        _ => {}
                    }
                }
                assert_eq!(replayed, vec![1, 2, 3]);
                hub.close().await;
            })
        };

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
        let _ = runtime.run_loop(&mut link1, w1, sd1_rx).await;
        link1.close().await;
        hub1.await.unwrap();

        // Now buffer stale epoch=2 seat event and non-seat event seq=5, then reconnect with
        // Welcome.seat = Some(epoch=3) -> EpochChanged must flush non-seat seq=5 and drop seat!
        {
            let mut s = seat_handle.lock().unwrap();
            s.buffer_event(make_ev("console:main", "r-seat2", Some(2), 20));
            s.buffer_event(make_ev("review:chg", "r-rev", None, 5));
        }

        let cid2 = ChannelId::random().unwrap();
        let url2 = format!("ws://{relay_addr}/v1/channel/{cid2}");
        let hub2 = {
            let url_c = url2.clone();
            let kp = hub_kp.clone();
            let pubk = expected_pub.clone();
            let hid = hub_id.clone();
            let did = device_id.clone();
            tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&url_c, cid2, &kp).await;
                handshake_welcome(
                    &mut hub,
                    &pubk,
                    &hid,
                    &did,
                    500,
                    5_000,
                    Some(seat_grant_agy(3)),
                )
                .await;
                loop {
                    if let NodeFrame::Event(ef) = hub.recv().await {
                        assert_eq!(
                            ef.fence.epoch, None,
                            "EpochChanged must discard stale seat event: {ef:?}"
                        );
                        assert_eq!(ef.fence.lane.0, "review:chg");
                        assert_eq!(ef.seq, 5);
                        break;
                    }
                }
            })
        };

        let mut link2 = RelayLink::connect(&url2, cid2, hub_kp.public_key())
            .await
            .unwrap();
        let w2 = link2
            .authenticate(
                runtime.build_hello(false).await,
                device_id.clone(),
                &identity,
            )
            .await
            .unwrap();
        let (sd2_tx, sd2_rx) = oneshot::channel();
        let node2 = tokio::spawn(async move {
            let _ = runtime.run_loop(&mut link2, w2, sd2_rx).await;
            runtime.shutdown_all().await;
            link2.close().await;
        });
        tokio::time::timeout(Duration::from_secs(10), hub2)
            .await
            .unwrap()
            .unwrap();
        let _ = sd2_tx.send(());
        let _ = node2.await;
    }
    }).await;
}

/// Round-3 test 2 (Must-fix 3): zero-delay bursts for `Release` -> `StartSession`,
/// `RulesSync` -> `StartSession`, and fast `RunCommand` -> `Cancel`/`SeatRevoke`.
#[tokio::test]
async fn round3_inline_ordering_release_rules_sync_and_fast_run_command_cancel() {
    common::run_bounded("round3_inline_ordering_release_rules_sync_and_fast_run_command_cancel", async move {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);
    let repo_str = repo.display().to_string();

    let (relay_addr, _relay_stop) = start_loopback_relay().await;
    let hub_kp = StaticKeypair::generate().unwrap();
    let identity = NodeIdentity::generate().unwrap();
    let expected_pub = identity.public_key_b64();
    let hub_id = derive_hub_id(hub_kp.public_key());
    let device_id = DeviceId("dev_r3_m3".into());

    let mut agents = HashMap::new();
    agents.insert(
        AgentId("agy".into()),
        fake(
            AgentKind::Agy,
            json!({
                "turns": [
                    [{"sleep_ms": 200}, {"echo_persona": true}],
                    [{"echo_persona": true}]
                ]
            }),
        ),
    );
    let mut runtime = NodeRuntime::new(NodeConfig {
        platform: "macos".into(),
        home_dir: tmp.path().join("home"),
        cache_dir: tmp.path().join("cache"),
        node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
        expect_hub: Some(hub_id.clone()),
        headless: false,
        agents,
        supervisor: SupervisorConfig::default(),
        rollover: RolloverConfig::default(),
        run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
        run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
        probe_on_connect: false,
        probe: ut_node::probes::ProbeOptions::default(),
    });

    let cid = ChannelId::random().unwrap();
    let url = format!("ws://{relay_addr}/v1/channel/{cid}");
    let hub_task = {
        let url_c = url.clone();
        let kp = hub_kp.clone();
        let pubk = expected_pub.clone();
        let hid = hub_id.clone();
        let did = device_id.clone();
        let repo_s = repo_str.clone();
        tokio::spawn(async move {
            let mut hub = FakeHubConn::accept(&url_c, cid, &kp).await;
            handshake_welcome(
                &mut hub,
                &pubk,
                &hid,
                &did,
                150,
                5_000,
                Some(seat_grant_agy(1)),
            )
            .await;

            // 1) Release -> StartSession zero-delay burst (3 consecutive cycles):
            // Start an initial session first.
            hub.send(&start_seat_session_cmd(
                "start-init",
                "console:main",
                "run-init",
                1,
                &repo_s,
                "init",
            ))
            .await;
            loop {
                match hub.recv().await {
                    NodeFrame::Result(r) if r.id == "start-init" => {
                        assert!(matches!(r.outcome, CommandOutcome::Ok), "{r:?}");
                        break;
                    }
                    NodeFrame::Heartbeat(hb) => {
                        hub.send(&HubToNode::HeartbeatAck {
                            ts: hb.ts,
                            epoch: 1, runs: Vec::new(),
                        })
                        .await;
                    }
                    _ => {}
                }
            }

            for i in 1..=3 {
                let rel_id = format!("rel-burst-{i}");
                let start_id = format!("start-after-rel-{i}");
                let run_id = format!("run-after-rel-{i}");
                // Zero delay between Release and StartSession on the SAME lane!
                hub.send(&HubToNode::Command(NodeCommand {
                    id: rel_id.clone(),
                    cmd: NodeCmd::Release {
                        fence: Fence {
                            lane: LaneId("console:main".into()),
                            run: RunId(format!("rel-{i}")),
                            attempt: 1,
                            epoch: Some(1),
                        },
                    },
                }))
                .await;
                hub.send(&start_seat_session_cmd(
                    &start_id,
                    "console:main",
                    &run_id,
                    1,
                    &repo_s,
                    "after release",
                ))
                .await;

                let mut got_rel = false;
                let mut got_start = false;
                let mut got_end = false;
                while !(got_rel && got_start && got_end) {
                    match hub.recv().await {
                        NodeFrame::Result(r) if r.id == rel_id => {
                            assert!(matches!(r.outcome, CommandOutcome::Ok), "{r:?}");
                            got_rel = true;
                        }
                        NodeFrame::Result(r) if r.id == start_id => {
                            assert!(
                                matches!(r.outcome, CommandOutcome::Ok),
                                "StartSession immediately after Release must NOT be aborted: {r:?}"
                            );
                            got_start = true;
                        }
                        NodeFrame::Event(ef)
                            if ef.fence.run.0 == run_id
                                && matches!(
                                    ef.event,
                                    AgentEvent::TurnEnded {
                                        stop_reason: StopReason::EndTurn,
                                        ..
                                    }
                                ) =>
                        {
                            got_end = true;
                        }
                        NodeFrame::Heartbeat(hb) => {
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 1, runs: Vec::new(),
                            })
                            .await;
                        }
                        _ => {}
                    }
                }
            }

            // 2) RulesSync -> StartSession zero-delay burst:
            // New rules must be visible in the StartSession persona even with zero delay.
            for (tag, token) in [
                ("alpha", "ROUND3_RULE_ALPHA_9182"),
                ("beta", "ROUND3_RULE_BETA_7364"),
            ] {
                let rules_text = format!("Always follow {token}.");
                let rules_hash = hash_rules_text(&rules_text);
                let sync_id = format!("sync-{tag}");
                let start_id = format!("start-rules-{tag}");
                let lane_name = format!("task:rules-{tag}");
                let run_name = format!("run-rules-{tag}");
                hub.send(&HubToNode::Command(NodeCommand {
                    id: sync_id.clone(),
                    cmd: NodeCmd::RulesSync(ManagedRules {
                        hash: rules_hash,
                        text: rules_text,
                    }),
                }))
                .await;
                hub.send(&HubToNode::Command(NodeCommand {
                    id: start_id.clone(),
                    cmd: NodeCmd::StartSession(Box::new(StartSession {
                        fence: Fence {
                            lane: LaneId(lane_name.clone()),
                            run: RunId(run_name.clone()),
                            attempt: 1,
                            epoch: None,
                        },
                        role: RoleName::Patrol,
                        agent: AgentSpec {
                            agent: AgentId("agy".into()),
                            model: None,
                            thinking: None,
                        },
                        mode: SessionMode::Widest,
                        workdir: WorkdirSpec {
                            path: Some(repo_s.clone()),
                            remote: None,
                            branch: None,
                            worktree: false,
                        },
                        resume: None,
                        injection: Injection {
                            system: "task-sys".into(),
                            resume_context: None,
                            progress: None,
                        },
                        bridge: BridgeGrant {
                            token: SecretToken(format!("ut1.rules.{tag}")),
                            expires_at: 9_999_999_999_000,
                        },
                        input: TurnInput {
                            text: "show persona".into(),
                            attachments: vec![],
                            inputs: vec![],
                        },
                        headless: false,
                    })),
                }))
                .await;

                let mut got_sync = false;
                let mut got_start = false;
                let mut got_end = false;
                let mut echoed = String::new();
                while !(got_sync && got_start && got_end) {
                    match hub.recv().await {
                        NodeFrame::Result(r) if r.id == sync_id => {
                            assert!(
                                matches!(r.outcome, CommandOutcome::RulesSynced { .. }),
                                "{r:?}"
                            );
                            got_sync = true;
                        }
                        NodeFrame::Result(r) if r.id == start_id => {
                            assert!(matches!(r.outcome, CommandOutcome::Ok), "{r:?}");
                            got_start = true;
                        }
                        NodeFrame::Event(ef) if ef.fence.run.0 == run_name => match ef.event {
                            AgentEvent::MessageChunk { text, .. } => echoed.push_str(&text),
                            AgentEvent::TurnEnded {
                                stop_reason: StopReason::EndTurn,
                                ..
                            } => got_end = true,
                            _ => {}
                        },
                        NodeFrame::Heartbeat(hb) => {
                            hub.send(&HubToNode::HeartbeatAck {
                                ts: hb.ts,
                                epoch: 1, runs: Vec::new(),
                            })
                            .await;
                        }
                        _ => {}
                    }
                }
                assert!(
                    echoed.contains(token),
                    "StartSession immediately after RulesSync must inject latest rules `{token}`, got: {echoed}"
                );
            }

            // 3) Fast RunCommand -> Cancel (zero delay!) must cancel even while RunCommand is starting.
            let t_cancel = Instant::now();
            hub.send(&HubToNode::Command(NodeCommand {
                id: "rc-fast-cancel".into(),
                cmd: NodeCmd::RunCommand {
                    fence: Fence {
                        lane: LaneId("act:fast-cancel".into()),
                        run: RunId("r-fc".into()),
                        attempt: 1,
                        epoch: None,
                    },
                    command: "sleep 30".into(),
                    cwd: repo_s.clone(),
                },
            }))
            .await;
            hub.send(&HubToNode::Command(NodeCommand {
                id: "cancel-fast-rc".into(),
                cmd: NodeCmd::Cancel {
                    fence: Fence {
                        lane: LaneId("act:fast-cancel".into()),
                        run: RunId("r-fc".into()),
                        attempt: 1,
                        epoch: None,
                    },
                },
            }))
            .await;

            let mut got_rc = false;
            let mut got_cancel = false;
            while !(got_rc && got_cancel) {
                match hub.recv().await {
                    NodeFrame::Result(r) if r.id == "rc-fast-cancel" => {
                        assert!(matches!(r.outcome, CommandOutcome::Failed { .. }), "{r:?}");
                        assert!(
                            t_cancel.elapsed() < Duration::from_secs(3),
                            "fast Cancel must stop RunCommand without waiting 30s"
                        );
                        got_rc = true;
                    }
                    NodeFrame::Result(r) if r.id == "cancel-fast-rc" => {
                        assert!(matches!(r.outcome, CommandOutcome::Ok));
                        got_cancel = true;
                    }
                    NodeFrame::Heartbeat(hb) => {
                        hub.send(&HubToNode::HeartbeatAck {
                            ts: hb.ts,
                            epoch: 1, runs: Vec::new(),
                        })
                        .await;
                    }
                    _ => {}
                }
            }

            // 4) Fast RunCommand (seat epoch=1) -> SeatRevoke(epoch=1) (zero delay!) must reject promptly.
            let t_revoke = Instant::now();
            hub.send(&HubToNode::Command(NodeCommand {
                id: "rc-fast-revoke".into(),
                cmd: NodeCmd::RunCommand {
                    fence: Fence {
                        lane: LaneId("act:fast-revoke".into()),
                        run: RunId("r-fr".into()),
                        attempt: 1,
                        epoch: Some(1),
                    },
                    command: "sleep 30".into(),
                    cwd: repo_s.clone(),
                },
            }))
            .await;
            hub.send(&HubToNode::Command(NodeCommand {
                id: "revoke-fast-rc".into(),
                cmd: NodeCmd::SeatRevoke { epoch: 1 },
            }))
            .await;

            let mut got_rc2 = false;
            let mut got_rev = false;
            while !(got_rc2 && got_rev) {
                match hub.recv().await {
                    NodeFrame::Result(r) if r.id == "rc-fast-revoke" => {
                        assert!(
                            matches!(r.outcome, CommandOutcome::Rejected { .. }),
                            "{r:?}"
                        );
                        assert!(
                            t_revoke.elapsed() < Duration::from_secs(3),
                            "fast SeatRevoke must stop RunCommand promptly"
                        );
                        got_rc2 = true;
                    }
                    NodeFrame::Result(r) if r.id == "revoke-fast-rc" => {
                        assert!(matches!(r.outcome, CommandOutcome::Ok));
                        got_rev = true;
                    }
                    NodeFrame::Heartbeat(hb) => {
                        hub.send(&HubToNode::HeartbeatAck {
                            ts: hb.ts,
                            epoch: 1, runs: Vec::new(),
                        })
                        .await;
                    }
                    _ => {}
                }
            }
        })
    };

    let mut link = RelayLink::connect(&url, cid, hub_kp.public_key())
        .await
        .unwrap();
    let w = link
        .authenticate(runtime.build_hello(false).await, device_id, &identity)
        .await
        .unwrap();
    let (sd_tx, sd_rx) = oneshot::channel();
    let node_task = tokio::spawn(async move {
        let _ = runtime.run_loop(&mut link, w, sd_rx).await;
        runtime.shutdown_all().await;
        link.close().await;
    });
    tokio::time::timeout(Duration::from_secs(20), hub_task)
        .await
        .unwrap()
        .unwrap();
    let _ = sd_tx.send(());
    let _ = node_task.await;
    }).await;
}

/// Round-3 test 3 (L1/L2/L4):
/// - L2: `RelayLink::authenticate` verifies `expect_hub` locally before signing `Auth`.
/// - L4: Partial `HubToNode::Blob` in-flight is discarded on disconnect so retry from offset 0
///   after reconnect succeeds instead of hitting `BlobHashMismatch`.
/// - L1: `HubMcpBridge` fails fast ("hub link disconnected") when the reply channel drops instead
///   of stalling 60s.
#[tokio::test]
async fn round3_local_expect_hub_check_partial_blob_disconnect_and_mcp_fast_fail() {
    common::run_bounded("round3_local_expect_hub_check_partial_blob_disconnect_and_mcp_fast_fail", async move {
    let tmp = TempDir::new().unwrap();
    let (relay_addr, _relay_stop) = start_loopback_relay().await;
    let hub_kp = StaticKeypair::generate().unwrap();
    let identity = NodeIdentity::generate().unwrap();
    let expected_pub = identity.public_key_b64();
    let device_id = DeviceId("dev_r3_l".into());

    // L2: Imposter hub sends Challenge with wrong hub_id (without sending Refused); node MUST
    // refuse locally BEFORE signing or sending Auth.
    {
        let cid = ChannelId::random().unwrap();
        let url = format!("ws://{relay_addr}/v1/channel/{cid}");
        let imposter_hub = {
            let url_c = url.clone();
            let kp = hub_kp.clone();
            tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&url_c, cid, &kp).await;
                let _hello = hub.recv().await;
                hub.send(&HubToNode::Challenge(AuthChallenge {
                    hub_id: HubId("hub_imposter".into()),
                    nonce: B64.encode([0x77u8; 32]),
                }))
                .await;
                // Wait briefly; client must close without ever sending AuthProof.
                let next = tokio::time::timeout(Duration::from_millis(400), hub.ws.next()).await;
                if let Ok(Some(Ok(Message::Binary(bytes)))) = next {
                    let env = Envelope::decode(&bytes).unwrap();
                    if env.kind == EnvelopeKind::Transport {
                        panic!("node must NOT send AuthProof to mismatched hub_id");
                    }
                }
            })
        };

        let mut link = RelayLink::connect(&url, cid, hub_kp.public_key())
            .await
            .unwrap();
        let hello = ut_protocol::node::NodeHello {
            hello: ut_protocol::api::types::ChannelHello {
                protocol: PROTOCOL_VERSION,
                version: ut_node::version::build_version_report(vec![]),
                expect_hub: Some(HubId("hub_expected".into())),
            },
            platform: "macos".into(),
            agents: vec![],
            sessions: vec![],
            epoch_seen: None,
            rules_hash: None,
        };
        let err = link
            .authenticate(hello, device_id.clone(), &identity)
            .await
            .unwrap_err();
        match err {
            LinkError::Refused(r) => {
                assert_eq!(
                    r.reason,
                    RefusalReason::WrongHub {
                        hub_id: HubId("hub_imposter".into())
                    }
                );
            }
            other => panic!("expected local WrongHub refusal, got {other:?}"),
        }
        link.close().await;
        imposter_hub.await.unwrap();
    }

    // L4: Partial HubToNode::Blob interrupted by disconnect is cleared so reconnect retry from
    // offset 0 completes cleanly and OneShot reads it.
    {
        let hub_id = derive_hub_id(hub_kp.public_key());
        let mut agents = HashMap::new();
        agents.insert(
            AgentId("claude-agent-acp".into()),
            fake(
                AgentKind::ClaudeAgentAcp,
                json!({ "turns": [[ {"echo_prompt": true} ]] }),
            ),
        );
        let mut runtime = NodeRuntime::new(NodeConfig {
            platform: "macos".into(),
            home_dir: tmp.path().join("home-blob"),
            cache_dir: tmp.path().join("cache-blob"),
            node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
            expect_hub: Some(hub_id.clone()),
            headless: false,
            agents,
            supervisor: SupervisorConfig::default(),
            rollover: RolloverConfig::default(),
            run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
            run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
            probe_on_connect: false,
            probe: ut_node::probes::ProbeOptions::default(),
        });

        let payload = b"part-one-bytes|part-two-bytes-after-reconnect";
        let split = 15usize;
        let mut hasher = Sha256::new();
        hasher.update(payload);
        let hex: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let blob_ref = BlobRef(format!("blob:{hex}"));

        // Connection 1: send only the first chunk, then disconnect abruptly.
        let cid1 = ChannelId::random().unwrap();
        let url1 = format!("ws://{relay_addr}/v1/channel/{cid1}");
        let hub1 = {
            let url_c = url1.clone();
            let kp = hub_kp.clone();
            let pubk = expected_pub.clone();
            let hid = hub_id.clone();
            let did = device_id.clone();
            let bref = blob_ref.clone();
            tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&url_c, cid1, &kp).await;
                handshake_welcome(&mut hub, &pubk, &hid, &did, 500, 5_000, None).await;
                hub.send(&HubToNode::Blob(BlobChunk {
                    blob: bref,
                    offset: 0,
                    total: payload.len() as u64,
                    data: B64.encode(&payload[..split]),
                    done: false,
                }))
                .await;
                tokio::time::sleep(Duration::from_millis(80)).await;
                hub.close().await;
            })
        };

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
        let _ = runtime.run_loop(&mut link1, w1, sd1_rx).await;
        link1.close().await;
        hub1.await.unwrap();

        // Connection 2: resend from offset 0 through done=true, then run OneShot with that blob.
        let cid2 = ChannelId::random().unwrap();
        let url2 = format!("ws://{relay_addr}/v1/channel/{cid2}");
        let hub2 = {
            let url_c = url2.clone();
            let kp = hub_kp.clone();
            let pubk = expected_pub.clone();
            let hid = hub_id.clone();
            let did = device_id.clone();
            let bref = blob_ref.clone();
            tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&url_c, cid2, &kp).await;
                handshake_welcome(&mut hub, &pubk, &hid, &did, 500, 5_000, None).await;
                hub.send(&HubToNode::Blob(BlobChunk {
                    blob: bref.clone(),
                    offset: 0,
                    total: payload.len() as u64,
                    data: B64.encode(&payload[..split]),
                    done: false,
                }))
                .await;
                hub.send(&HubToNode::Blob(BlobChunk {
                    blob: bref.clone(),
                    offset: split as u64,
                    total: payload.len() as u64,
                    data: B64.encode(&payload[split..]),
                    done: true,
                }))
                .await;
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "oneshot-retry-blob".into(),
                    cmd: NodeCmd::OneShot(OneShot {
                        call_id: "os-retry-blob".into(),
                        role: RoleName::Triage,
                        agent: AgentSpec {
                            agent: AgentId("claude-agent-acp".into()),
                            model: None,
                            thinking: None,
                        },
                        prompt: "read blob".into(),
                        data: vec![bref],
                        output_schema: None,
                    }),
                }))
                .await;
                let res = next_result(&mut hub).await;
                assert_eq!(res.id, "oneshot-retry-blob");
                match res.outcome {
                    CommandOutcome::OneShot { output, .. } => {
                        assert!(
                            output.contains("part-two-bytes-after-reconnect"),
                            "OneShot must read cleanly re-uploaded blob: {output}"
                        );
                    }
                    other => panic!("expected OneShot Ok after partial blob cleanup, got {other:?}"),
                }
            })
        };

        let mut link2 = RelayLink::connect(&url2, cid2, hub_kp.public_key())
            .await
            .unwrap();
        let w2 = link2
            .authenticate(
                runtime.build_hello(false).await,
                device_id.clone(),
                &identity,
            )
            .await
            .unwrap();
        let (sd2_tx, sd2_rx) = oneshot::channel();
        let node2 = tokio::spawn(async move {
            let _ = runtime.run_loop(&mut link2, w2, sd2_rx).await;
            runtime.shutdown_all().await;
            link2.close().await;
        });
        tokio::time::timeout(Duration::from_secs(10), hub2)
            .await
            .unwrap()
            .unwrap();
        let _ = sd2_tx.send(());
        let _ = node2.await;
    }

    // L1: HubMcpBridge fails fast when its reply sender is dropped on disconnect (never stalls 60s).
    #[cfg(unix)]
    {
        let (fwd_tx, mut fwd_rx) = tokio::sync::mpsc::unbounded_channel::<ForwardedMcpCall>();
        let bridge = HubMcpBridge::start(
            Path::new(env!("CARGO_BIN_EXE_ut-node")),
            LaneId("console:main".into()),
            SecretToken("tok-fast-fail".into()),
            fwd_tx,
        )
        .await
        .unwrap();
        let agent_client_protocol::v1::schema::McpServer::Stdio(s) = bridge.mcp_server("untread")
        else {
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

        let dropper = tokio::spawn(async move {
            let call = fwd_rx.recv().await.unwrap();
            // Simulate link disconnect clearing `pending_mcp` without replying.
            drop(call.reply);
        });

        let start = Instant::now();
        stdin
            .write_all(
                format!(
                    "{}\n",
                    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"untread.send","arguments":{"text":"hi"}}})
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let line = tokio::time::timeout(Duration::from_secs(3), lines.next_line())
            .await
            .expect("MCP call must fail fast on disconnect, not wait 60s")
            .unwrap()
            .unwrap();
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(
            line.contains("hub link disconnected"),
            "expected fast disconnect error, got: {line}"
        );
        dropper.await.unwrap();
        bridge.stop();
    }
    }).await;
}

/// Regression (#377 round-3 M1): workdir-less scratch lanes (`console:main`, project-less threads)
/// skip git snapshots and HEAD reporting, but MUST still run §4.7 rollover with rules + progress
/// re-injected into the fresh session.
#[tokio::test]
async fn scratch_lane_still_rolls_over_with_progress_injected() {
    common::run_bounded("scratch_lane_still_rolls_over_with_progress_injected", async move {
        let (relay_addr, _stop_relay) = start_loopback_relay().await;
        let hub_kp = StaticKeypair::generate().unwrap();
        let hub_id = derive_hub_id(hub_kp.public_key());
        let identity = NodeIdentity::generate().unwrap();
        let expected_pub = identity.public_key_b64();
        let device_id = DeviceId("node-scratch-rollover".into());
        let tmp = TempDir::new().unwrap();

        let mut agents = HashMap::new();
        agents.insert(
            AgentId("agy".into()),
            fake(
                AgentKind::Agy,
                json!({
                    "no_compact": true,
                    "turns": [[
                        {"usage": {"used": 950, "size": 1000, "inputTokens": 900, "outputTokens": 50}},
                        {"echo_persona": true}
                    ]]
                }),
            ),
        );
        let mut runtime = NodeRuntime::new(NodeConfig {
            platform: "macos".into(),
            home_dir: tmp.path().join("home"),
            cache_dir: tmp.path().join("cache"),
            node_exe: PathBuf::from(env!("CARGO_BIN_EXE_ut-node")),
            expect_hub: Some(hub_id.clone()),
            headless: false,
            agents,
            supervisor: SupervisorConfig::default(),
            rollover: RolloverConfig::default(),
            run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
            run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
            probe_on_connect: false,
            probe: ut_node::probes::ProbeOptions::default(),
        });

        let cid = ChannelId::random().unwrap();
        let url = format!("ws://{relay_addr}/v1/channel/{cid}");
        let hub_task = {
            let url_c = url.clone();
            let kp = hub_kp.clone();
            let pubk = expected_pub.clone();
            let hid = hub_id.clone();
            let did = device_id.clone();
            tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&url_c, cid, &kp).await;
                handshake_welcome(
                    &mut hub,
                    &pubk,
                    &hid,
                    &did,
                    500,
                    5_000,
                    Some(SeatGrant {
                        epoch: 1,
                        slot: AgentSlot::Primary,
                        agent: AgentSpec {
                            agent: AgentId("agy".into()),
                            model: None,
                            thinking: None,
                        },
                        handoff: HandoffId("ho-scratch".into()),
                    }),
                )
                .await;

                // Sync managed rules so rollover must carry them into the new session.
                let rules_text = "Rule: keep scratch lane rollover working";
                let rules_hash = hash_rules_text(rules_text);
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-rules-scratch".into(),
                    cmd: NodeCmd::RulesSync(ManagedRules {
                        hash: rules_hash,
                        text: rules_text.into(),
                    }),
                }))
                .await;
                let rules_res = next_result(&mut hub).await;
                assert_eq!(rules_res.id, "cmd-rules-scratch");
                assert!(
                    matches!(rules_res.outcome, CommandOutcome::RulesSynced { .. }),
                    "{rules_res:?}"
                );

                // Turn 1 on console:main with no path and no remote -> scratch lane.
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-start-scratch".into(),
                    cmd: NodeCmd::StartSession(Box::new(StartSession {
                        fence: Fence {
                            lane: LaneId("console:main".into()),
                            run: RunId("run-scratch-1".into()),
                            attempt: 1,
                            epoch: Some(1),
                        },
                        role: RoleName::Main,
                        agent: AgentSpec {
                            agent: AgentId("agy".into()),
                            model: None,
                            thinking: None,
                        },
                        mode: SessionMode::Widest,
                        workdir: WorkdirSpec {
                            path: None,
                            remote: None,
                            branch: None,
                            worktree: false,
                        },
                        resume: None,
                        injection: Injection {
                            system: "You are UnTread main.".into(),
                            resume_context: None,
                            progress: Some(ProgressView {
                                lane: LaneId("console:main".into()),
                                version: 1,
                                goal: "Finish scratch rollover".into(),
                                done: "Turn 1 done".into(),
                                next: "Continue in fresh session".into(),
                                constraints: "No git snapshots on scratch".into(),
                                updated_at: 1000,
                                updated_by: None,
                            }),
                        },
                        bridge: BridgeGrant {
                            token: SecretToken("ut1.scratch1.secret".into()),
                            expires_at: 9_999_999_999_000,
                        },
                        input: TurnInput {
                            text: "turn 1".into(),
                            attachments: vec![],
                            inputs: vec![],
                        },
                        headless: false,
                    })),
                }))
                .await;

                let mut saw_ok = false;
                let mut saw_ended = false;
                let mut started_count = 0usize;
                while !(saw_ok && saw_ended) {
                    match hub.recv().await {
                        NodeFrame::Result(r) if r.id == "cmd-start-scratch" => {
                            assert!(matches!(r.outcome, CommandOutcome::Ok), "{r:?}");
                            saw_ok = true;
                        }
                        NodeFrame::Event(ef) if ef.fence.lane == LaneId("console:main".into()) => {
                            match ef.event {
                                AgentEvent::SessionStarted { .. } => started_count += 1,
                                AgentEvent::TurnEnded {
                                    stop_reason,
                                    snapshot,
                                    head,
                                    ..
                                } => {
                                    assert_eq!(stop_reason, StopReason::EndTurn);
                                    assert!(
                                        snapshot.is_none(),
                                        "scratch lane must skip git snapshots"
                                    );
                                    assert!(
                                        head.is_none(),
                                        "scratch lane must skip HEAD reporting"
                                    );
                                    saw_ended = true;
                                }
                                _ => {}
                            }
                        }
                        NodeFrame::Heartbeat(_)
                        | NodeFrame::Probes { .. }
                        | NodeFrame::Version(_) => {}
                        other => panic!("unexpected frame during scratch turn 1: {other:?}"),
                    }
                }
                assert_eq!(
                    started_count, 2,
                    "scratch lane at 95% context usage must roll over and emit a 2nd SessionStarted"
                );

                // Turn 2 runs on the freshly rolled-over session and echoes its injected persona.
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-prompt-scratch-2".into(),
                    cmd: NodeCmd::Prompt {
                        fence: Fence {
                            lane: LaneId("console:main".into()),
                            run: RunId("run-scratch-2".into()),
                            attempt: 1,
                            epoch: Some(1),
                        },
                        bridge: Some(BridgeGrant {
                            token: SecretToken("ut1.scratch2.secret".into()),
                            expires_at: 9_999_999_999_000,
                        }),
                        input: TurnInput {
                            text: "turn 2".into(),
                            attachments: vec![],
                            inputs: vec![],
                        },
                        interject: false,
                        agent: None,
                    },
                }))
                .await;

                let mut saw_ok2 = false;
                let mut saw_ended2 = false;
                let mut turn2_persona = String::new();
                while !(saw_ok2 && saw_ended2) {
                    match hub.recv().await {
                        NodeFrame::Result(r) if r.id == "cmd-prompt-scratch-2" => {
                            assert!(matches!(r.outcome, CommandOutcome::Ok), "{r:?}");
                            saw_ok2 = true;
                        }
                        NodeFrame::Event(ef) if ef.fence.lane == LaneId("console:main".into()) => {
                            match ef.event {
                                AgentEvent::MessageChunk { text, .. } => {
                                    turn2_persona.push_str(&text);
                                }
                                AgentEvent::TurnEnded {
                                    snapshot, head, ..
                                } => {
                                    assert!(snapshot.is_none());
                                    assert!(head.is_none());
                                    saw_ended2 = true;
                                }
                                _ => {}
                            }
                        }
                        NodeFrame::Heartbeat(_)
                        | NodeFrame::Probes { .. }
                        | NodeFrame::Version(_) => {}
                        other => panic!("unexpected frame during scratch turn 2: {other:?}"),
                    }
                }
                for expected in [
                    "Rule: keep scratch lane rollover working",
                    "Finish scratch rollover",
                    "Turn 1 done",
                    "Continue in fresh session",
                    "No git snapshots on scratch",
                ] {
                    assert!(
                        turn2_persona.contains(expected),
                        "rolled-over scratch session persona missing {expected:?}: {turn2_persona}"
                    );
                }
                hub.close().await;
            })
        };

        let mut link = RelayLink::connect(&url, cid, hub_kp.public_key())
            .await
            .unwrap();
        let w = link
            .authenticate(
                runtime.build_hello(false).await,
                device_id.clone(),
                &identity,
            )
            .await
            .unwrap();
        let (sd_tx, sd_rx) = oneshot::channel();
        let node = tokio::spawn(async move {
            let _ = runtime.run_loop(&mut link, w, sd_rx).await;
            runtime.shutdown_all().await;
            link.close().await;
        });
        tokio::time::timeout(Duration::from_secs(15), hub_task)
            .await
            .unwrap()
            .unwrap();
        let _ = sd_tx.send(());
        let _ = node.await;
    })
    .await;
}

/// Live r1 follow-up of #387: a run on a lane without an epoch (`task:`, `patrol:`) has to be in the
/// node's heartbeats while it works and after it ends. The hub judges every run it placed against
/// that list and drops one that stays missing for two beats as `node_dropped_run`; heartbeats used
/// to list seat lanes only, so every such run still going after two beats was lost.
async fn non_seat_run_is_listed_in_every_heartbeat(
    lane: &'static str,
    role: RoleName,
    mode: SessionMode,
) {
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
    let hub_id = derive_hub_id(hub_kp.public_key());
    let device_id = DeviceId("dev_node_nonseat".into());

    let fence = Fence {
        lane: LaneId(lane.into()),
        run: RunId("run-long".into()),
        attempt: 1,
        epoch: None,
    };
    let hub_url = url.clone();
    let hub_id_c = hub_id.clone();
    let dev_id_c = device_id.clone();
    let repo_str = repo.display().to_string();
    let hub_kp_task = hub_kp.clone();
    let f = fence.clone();
    let hub_task = tokio::spawn(async move {
        let mut hub = FakeHubConn::accept(&hub_url, cid, &hub_kp_task).await;
        // No seat: task-type runs go to any node, seat or not.
        handshake_welcome(
            &mut hub,
            &expected_pub,
            &hub_id_c,
            &dev_id_c,
            80,
            5_000,
            None,
        )
        .await;
        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-start".into(),
            cmd: NodeCmd::StartSession(Box::new(StartSession {
                fence: f.clone(),
                role,
                agent: AgentSpec {
                    agent: AgentId("agy".into()),
                    model: None,
                    thinking: None,
                },
                mode,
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
                    progress: None,
                },
                bridge: BridgeGrant {
                    token: SecretToken("ut1.nonseat.secret".into()),
                    expires_at: 9_999_999_999_000,
                },
                input: TurnInput {
                    text: "long job".into(),
                    attachments: vec![],
                    inputs: vec![],
                },
                headless: false,
            })),
        }))
        .await;

        let mut started = false;
        let mut ended = false;
        let mut busy_beats = 0usize;
        let mut idle_beats = 0usize;
        while idle_beats < 2 {
            match hub.recv().await {
                NodeFrame::Result(r) if r.id == "cmd-start" => {
                    assert!(matches!(r.outcome, CommandOutcome::Ok), "{r:?}");
                    started = true;
                }
                NodeFrame::Event(ef) => {
                    assert_eq!(ef.fence, f);
                    if matches!(ef.event, AgentEvent::TurnEnded { .. }) {
                        ended = true;
                    }
                }
                NodeFrame::Heartbeat(hb) => {
                    hub.send(&HubToNode::HeartbeatAck {
                        ts: hb.ts,
                        epoch: 1,
                        runs: Vec::new(),
                    })
                    .await;
                    // The hub judges only answered runs; from then on the run must be listed.
                    if !started {
                        continue;
                    }
                    let listed = hb.sessions.iter().find(|s| s.fence == f);
                    let Some(s) = listed else {
                        panic!(
                            "heartbeat after the start does not list the {lane} run \
                             (ended: {ended}, busy beats so far: {busy_beats}): {:?}",
                            hb.sessions
                        );
                    };
                    assert!(!s.session_ref.is_empty());
                    if ended {
                        // Idle, not missing: a run whose `TurnEnded` got lost is closed, not re-run.
                        assert!(!s.busy, "{s:?}");
                        idle_beats += 1;
                    } else if s.busy {
                        busy_beats += 1;
                    }
                }
                _ => {}
            }
        }
        assert!(
            busy_beats >= 3,
            "the run should outlast the hub's two-beat limit; busy beats: {busy_beats}"
        );
    });

    let mut agents = HashMap::new();
    agents.insert(
        AgentId("agy".into()),
        fake(
            AgentKind::Agy,
            json!({ "turns": [[ {"chunk": "working"}, {"sleep_ms": 800}, {"chunk": "done"} ]] }),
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
        run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
        probe_on_connect: false,
        probe: ut_node::probes::ProbeOptions::default(),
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

    let res = tokio::time::timeout(Duration::from_secs(20), hub_task)
        .await
        .expect("hub task timed out");
    let _ = shutdown_tx.send(());
    let _ = node_task.await;
    if let Err(e) = res {
        std::panic::resume_unwind(e.into_panic());
    }
}

#[tokio::test]
async fn a_long_task_run_is_listed_in_every_heartbeat() {
    common::run_bounded("a_long_task_run_is_listed_in_every_heartbeat", async {
        non_seat_run_is_listed_in_every_heartbeat("task:t1", RoleName::Main, SessionMode::Widest)
            .await;
    })
    .await;
}

#[tokio::test]
async fn a_patrol_run_is_listed_in_every_heartbeat() {
    common::run_bounded("a_patrol_run_is_listed_in_every_heartbeat", async {
        non_seat_run_is_listed_in_every_heartbeat(
            "patrol:p1",
            RoleName::Patrol,
            SessionMode::ReadOnly,
        )
        .await;
    })
    .await;
}

/// Next `Probes` frame within 15 s.
async fn next_probes(
    hub: &mut FakeHubConn,
) -> Result<Vec<ut_protocol::api::types::AgentProbe>, tokio::time::error::Elapsed> {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let NodeFrame::Probes { agents } = hub.recv().await {
                return agents;
            }
        }
    })
    .await
}

/// Live 12-10 (reproduced with fake-acp): claude-agent-acp failed its probe at connect, and the hub kept
/// that result until the next reconnect, so triage never ran. Now the node retries a failed probe on
/// its backoff and sends the full list again, without a reconnect. Also: the adapter gets the provider
/// env from the user's Claude settings (only the provider keys; the token is redacted in what goes
/// back), and agy gets none of it even when asked to.
#[tokio::test]
async fn failed_probe_is_retried_and_reported_and_only_claude_gets_the_provider_env() {
    common::run_bounded(
        "failed_probe_is_retried_and_reported_and_only_claude_gets_the_provider_env",
        async move {
            let tmp = TempDir::new().unwrap();
            let home = tmp.path().join("home");
            let cache = tmp.path().join("cache");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&cache).unwrap();

            // Fictional login, in the shape of a Claude settings `env` block.
            let settings = tmp.path().join("claude-settings.json");
            std::fs::write(
                &settings,
                r#"{"env":{"ANTHROPIC_BASE_URL":"https://llm.example.invalid","ANTHROPIC_AUTH_TOKEN":"fake-e2e-provider-token-7f3a","ENABLE_TOOL_SEARCH":"true"},"hooks":{}}"#,
            )
            .unwrap();
            let provider = Some(ut_node::acp::provider_env::ProviderEnvSource::ClaudeSettings(
                settings,
            ));
            let env_steps = json!([
                {"env": "ANTHROPIC_BASE_URL"},
                {"chunk": " "},
                {"env": "ANTHROPIC_AUTH_TOKEN"},
                {"chunk": " "},
                {"env": "ENABLE_TOOL_SEARCH"}
            ]);
            // The claude fake reads its script from a file, so the test can bring it "up" later.
            let script = tmp.path().join("claude-script.json");
            std::fs::write(
                &script,
                json!({ "turns": [[ {"error": {"code": -32000, "message": "Authentication required"}} ]] })
                    .to_string(),
            )
            .unwrap();
            let mut claude = AgentPatch::generic(
                env!("CARGO_BIN_EXE_fake-acp"),
                vec![script.display().to_string()],
            );
            claude.kind = AgentKind::ClaudeAgentAcp;
            let claude = claude.with_provider_env(provider.clone());
            let agy = fake(AgentKind::Agy, json!({ "turns": [env_steps] })).with_provider_env(provider);
            assert!(agy.provider_env.is_none(), "agy never carries the provider env");

            let (relay_addr, _relay_stop) = start_loopback_relay().await;
            let hub_kp = StaticKeypair::generate().unwrap();
            let cid = ChannelId::random().unwrap();
            let url = format!("ws://{relay_addr}/v1/channel/{cid}");
            let identity = NodeIdentity::load_or_create(&cache.join("node.key")).unwrap();
            let expected_pub = identity.public_key_b64();
            let hub_id = derive_hub_id(hub_kp.public_key());
            let device_id = DeviceId("dev_node_probe".into());

            let hub_url = url.clone();
            let hub_id_c = hub_id.clone();
            let dev_id_c = device_id.clone();
            let hub_kp_task = hub_kp.clone();
            let script_c = script.clone();
            let hub_task = tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&hub_url, cid, &hub_kp_task).await;
                handshake_welcome(&mut hub, &expected_pub, &hub_id_c, &dev_id_c, 60_000, 45_000, None)
                    .await;
                // Connect pass: claude down, agy up.
                let first = next_probes(&mut hub).await.expect("connect probes");
                let claude_p = first
                    .iter()
                    .find(|p| p.agent.0 == "claude-agent-acp")
                    .unwrap();
                assert!(!claude_p.ready);
                assert!(
                    claude_p.reason.as_deref().unwrap_or("").contains("Authentication required"),
                    "{claude_p:?}"
                );
                assert!(first.iter().any(|p| p.agent.0 == "agy" && p.ready));

                // The adapter comes up (a login appears); no reconnect, no hub command.
                std::fs::write(&script_c, json!({ "turns": [env_steps] }).to_string()).unwrap();
                let later = loop {
                    let agents = next_probes(&mut hub).await.expect("a retried probe");
                    if agents.iter().any(|p| p.agent.0 == "claude-agent-acp" && p.ready) {
                        break agents;
                    }
                };
                // Full list: agy is still there.
                assert!(later.iter().any(|p| p.agent.0 == "agy" && p.ready), "{later:?}");

                // Env: claude has the provider keys (token masked on the way back), nothing else.
                let mut outputs = HashMap::new();
                for agent in ["claude-agent-acp", "agy"] {
                    hub.send(&HubToNode::Command(NodeCommand {
                        id: format!("cmd-env-{agent}"),
                        cmd: NodeCmd::OneShot(OneShot {
                            call_id: format!("os-env-{agent}"),
                            role: RoleName::Triage,
                            agent: AgentSpec {
                                agent: AgentId(agent.into()),
                                model: None,
                                thinking: None,
                            },
                            prompt: "env".into(),
                            data: vec![],
                            output_schema: None,
                        }),
                    }))
                    .await;
                    let res = next_result(&mut hub).await;
                    let CommandOutcome::OneShot { output, .. } = res.outcome else {
                        panic!("{agent}: {res:?}");
                    };
                    outputs.insert(agent, output);
                }
                assert_eq!(
                    outputs["claude-agent-acp"],
                    "env:ANTHROPIC_BASE_URL=https://llm.example.invalid env:ANTHROPIC_AUTH_TOKEN=[REDACTED] env:ENABLE_TOOL_SEARCH=unset"
                );
                assert_eq!(
                    outputs["agy"],
                    "env:ANTHROPIC_BASE_URL=unset env:ANTHROPIC_AUTH_TOKEN=unset env:ENABLE_TOOL_SEARCH=unset"
                );
                hub.close().await;
            });

            let mut agents = HashMap::new();
            agents.insert(AgentId("agy".into()), agy);
            agents.insert(AgentId("claude-agent-acp".into()), claude);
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
                run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
                probe_on_connect: true,
                probe: ut_node::probes::ProbeOptions {
                    budget: ut_node::version::ProbeBudget {
                        start: Duration::from_secs(10),
                        turn: Duration::from_secs(10),
                    },
                    retry_base: Duration::from_millis(300),
                    retry_cap: Duration::from_millis(600),
                    ..ut_node::probes::ProbeOptions::default()
                },
            });
            let hello = runtime.build_hello(false).await;
            let mut link = RelayLink::connect(&url, cid, hub_kp.public_key())
                .await
                .unwrap();
            let welcome = link.authenticate(hello, device_id, &identity).await.unwrap();
            let (shutdown_tx, shutdown_rx) = oneshot::channel();
            let node_task = tokio::spawn(async move {
                let _ = runtime.run_loop(&mut link, welcome, shutdown_rx).await;
                runtime.shutdown_all().await;
                link.close().await;
            });
            tokio::time::timeout(Duration::from_secs(40), hub_task)
                .await
                .expect("hub task timed out")
                .unwrap();
            let _ = shutdown_tx.send(());
            let _ = node_task.await;
        },
    )
    .await;
}

/// Turn attachments end to end: blobs streamed ahead of `StartSession` and of a follow-up `Prompt`
/// land as files under the session's attachment directory, reach the agent as a native image block
/// (when its `initialize` takes images) plus path notes and inlined text, are referenced by path only
/// for an agent without image support, and are gone once the session is released.
#[tokio::test]
async fn turn_attachments_reach_the_agent_as_files_and_acp_blocks() {
    common::run_bounded(
        "turn_attachments_reach_the_agent_as_files_and_acp_blocks",
        async move {
            let tmp = TempDir::new().unwrap();
            let home = tmp.path().join("home");
            let cache = tmp.path().join("cache");
            let work = tmp.path().join("work");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&cache).unwrap();
            std::fs::create_dir_all(&work).unwrap();

            let (relay_addr, _relay_stop) = start_loopback_relay().await;
            let hub_kp = StaticKeypair::generate().unwrap();
            let cid = ChannelId::random().unwrap();
            let url = format!("ws://{relay_addr}/v1/channel/{cid}");
            let identity = NodeIdentity::load_or_create(&cache.join("node.key")).unwrap();
            let expected_pub = identity.public_key_b64();
            let hub_id = derive_hub_id(hub_kp.public_key());
            let device_id = DeviceId("dev_node_attach".into());

            let png1: Vec<u8> = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR-one".to_vec();
            let png2: Vec<u8> = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR-two".to_vec();
            let note: Vec<u8> = "notes: ship the demo build\n".as_bytes().to_vec();
            let attach_root = cache.join("attachments").join("th_attach");

            let start_cmd = |id: &str, lane: &str, agent: &str, run: &str, refs: Vec<BlobRef>| {
                HubToNode::Command(NodeCommand {
                    id: id.into(),
                    cmd: NodeCmd::StartSession(Box::new(StartSession {
                        fence: Fence {
                            lane: LaneId(lane.into()),
                            run: RunId(run.into()),
                            attempt: 1,
                            epoch: None,
                        },
                        role: RoleName::Main,
                        agent: AgentSpec {
                            agent: AgentId(agent.into()),
                            model: None,
                            thinking: None,
                        },
                        mode: SessionMode::Widest,
                        workdir: WorkdirSpec {
                            path: None,
                            remote: None,
                            branch: None,
                            worktree: false,
                        },
                        resume: None,
                        injection: Injection {
                            system: "sys".into(),
                            resume_context: None,
                            progress: None,
                        },
                        bridge: BridgeGrant {
                            token: SecretToken(format!("ut1.{run}.secret")),
                            expires_at: 9_999_999_999_000,
                        },
                        input: TurnInput {
                            text: "look at these".into(),
                            attachments: refs,
                            inputs: vec![],
                        },
                        headless: false,
                    })),
                })
            };

            let hub_url = url.clone();
            let hub_id_c = hub_id.clone();
            let dev_id_c = device_id.clone();
            let hub_kp_task = hub_kp.clone();
            let (png1_c, png2_c, note_c, root_c) = (
                png1.clone(),
                png2.clone(),
                note.clone(),
                attach_root.clone(),
            );
            let hub_task = tokio::spawn(async move {
                let mut hub = FakeHubConn::accept(&hub_url, cid, &hub_kp_task).await;
                handshake_welcome(
                    &mut hub,
                    &expected_pub,
                    &hub_id_c,
                    &dev_id_c,
                    60_000,
                    45_000,
                    None,
                )
                .await;

                // Collect one turn: the `blocks:` report, the commands seen, and the TurnEnded.
                async fn turn(hub: &mut FakeHubConn, cmd_id: &str, lane: &str) -> (Value, bool) {
                    let (mut report, mut ok, mut ended, mut commands) = (None, false, false, false);
                    let mut said = String::new();
                    while !(ok && ended) {
                        match hub.recv().await {
                            NodeFrame::Result(r) if r.id == cmd_id => {
                                assert!(matches!(r.outcome, CommandOutcome::Ok), "{r:?}");
                                ok = true;
                            }
                            NodeFrame::Event(ef) if ef.fence.lane.0 == lane => match ef.event {
                                AgentEvent::MessageChunk { text, .. } => said.push_str(&text),
                                AgentEvent::Commands { commands: c } => commands |= !c.is_empty(),
                                AgentEvent::TurnEnded { .. } => ended = true,
                                _ => {}
                            },
                            NodeFrame::Heartbeat(_)
                            | NodeFrame::Probes { .. }
                            | NodeFrame::Version(_) => {}
                            other => panic!("unexpected frame during attachment turn: {other:?}"),
                        }
                        if report.is_none()
                            && let Some(j) = said.strip_prefix("blocks:")
                            && let Ok(v) = serde_json::from_str::<Value>(j)
                        {
                            report = Some(v);
                        }
                    }
                    (report.expect("agent reported its prompt blocks"), commands)
                }
                fn texts(report: &Value) -> String {
                    report
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(|b| b["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                }
                fn images(report: &Value) -> Vec<String> {
                    report
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|b| b["type"] == "image")
                        .map(|b| b["mimeType"].as_str().unwrap().to_string())
                        .collect()
                }
                fn noted_path(text: &str, tag: &str) -> std::path::PathBuf {
                    let at = text
                        .find(tag)
                        .unwrap_or_else(|| panic!("no {tag} in {text}"))
                        + tag.len();
                    let rest = &text[at..];
                    let end = rest.find([']', ' ']).unwrap();
                    std::path::PathBuf::from(&rest[..end])
                }

                // StartSession with a PNG and a text file (the text one listed twice: sent once).
                let (png1_ref, png1_chunk) = make_blob_chunk(&png1_c);
                let (note_ref, note_chunk) = make_blob_chunk(&note_c);
                hub.send(&HubToNode::Blob(png1_chunk)).await;
                hub.send(&HubToNode::Blob(note_chunk.clone())).await;
                hub.send(&start_cmd(
                    "cmd-attach-start",
                    "th_attach",
                    "claude-agent-acp",
                    "run-a1",
                    vec![png1_ref, note_ref.clone(), note_ref.clone()],
                ))
                .await;
                let (report, commands) = turn(&mut hub, "cmd-attach-start", "th_attach").await;
                assert!(commands, "the session's slash commands go up with the turn");
                assert_eq!(images(&report), vec!["image/png"]);
                let t = texts(&report);
                assert!(t.starts_with("look at these"), "{t}");
                assert!(
                    t.contains("notes: ship the demo build"),
                    "text attachment inlined: {t}"
                );
                let img = noted_path(&t, "[附件图片: ");
                let txt = noted_path(&t, "[附件文件: ");
                assert!(
                    img.starts_with(&root_c) && img.extension().unwrap() == "png",
                    "{img:?}"
                );
                assert_eq!(std::fs::read(&img).unwrap(), png1_c);
                assert_eq!(std::fs::read(&txt).unwrap(), note_c);
                assert_eq!(
                    t.matches("[附件文件: ").count(),
                    1,
                    "duplicate refs are one attachment"
                );

                // Follow-up Prompt with a new PNG and the text again.
                let (png2_ref, png2_chunk) = make_blob_chunk(&png2_c);
                hub.send(&HubToNode::Blob(png2_chunk)).await;
                hub.send(&HubToNode::Blob(note_chunk)).await;
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-attach-prompt".into(),
                    cmd: NodeCmd::Prompt {
                        fence: Fence {
                            lane: LaneId("th_attach".into()),
                            run: RunId("run-a2".into()),
                            attempt: 1,
                            epoch: None,
                        },
                        input: TurnInput {
                            text: "and this one".into(),
                            attachments: vec![png2_ref, note_ref],
                            inputs: vec![],
                        },
                        interject: false,
                        bridge: Some(BridgeGrant {
                            token: SecretToken("ut1.run-a2.secret".into()),
                            expires_at: 9_999_999_999_000,
                        }),
                        agent: None,
                    },
                }))
                .await;
                let (report2, _) = turn(&mut hub, "cmd-attach-prompt", "th_attach").await;
                assert_eq!(images(&report2), vec!["image/png"]);
                let t2 = texts(&report2);
                let img2 = noted_path(&t2, "[附件图片: ");
                assert_ne!(img2, img, "each turn's files get their own names");
                assert_eq!(std::fs::read(&img2).unwrap(), png2_c);
                assert!(
                    img.exists(),
                    "earlier turns' files stay while the session lives"
                );

                // An agent without image support gets the image by path and size only.
                let (png_ref, png_chunk) = make_blob_chunk(&png1_c);
                hub.send(&HubToNode::Blob(png_chunk)).await;
                hub.send(&start_cmd(
                    "cmd-noimg",
                    "th_noimg",
                    "agy",
                    "run-n1",
                    vec![png_ref],
                ))
                .await;
                let (report3, _) = turn(&mut hub, "cmd-noimg", "th_noimg").await;
                assert!(images(&report3).is_empty());
                assert!(texts(&report3).contains(&format!("({} bytes)]", png1_c.len())));

                // Released: the session's attachment files go with it.
                hub.send(&HubToNode::Command(NodeCommand {
                    id: "cmd-attach-release".into(),
                    cmd: NodeCmd::Release {
                        fence: Fence {
                            lane: LaneId("th_attach".into()),
                            run: RunId("run-a2".into()),
                            attempt: 1,
                            epoch: None,
                        },
                    },
                }))
                .await;
                let res = next_result(&mut hub).await;
                assert!(matches!(res.outcome, CommandOutcome::Ok), "{res:?}");
                let deadline = Instant::now() + Duration::from_secs(5);
                while root_c.exists() && Instant::now() < deadline {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                assert!(
                    !root_c.exists(),
                    "attachment files removed with the session"
                );
            });

            let mut agents = HashMap::new();
            agents.insert(
                AgentId("claude-agent-acp".into()),
                fake(
                    AgentKind::ClaudeAgentAcp,
                    json!({ "prompt_images": true, "turns": [[ {"prompt_blocks": true} ]] }),
                ),
            );
            agents.insert(
                AgentId("agy".into()),
                fake(
                    AgentKind::Agy,
                    json!({ "turns": [[ {"prompt_blocks": true} ]] }),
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
                run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
                probe_on_connect: false,
                probe: ut_node::probes::ProbeOptions::default(),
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
            tokio::time::timeout(Duration::from_secs(30), hub_task)
                .await
                .expect("hub task timed out")
                .unwrap();
            let _ = shutdown_tx.send(());
            let _ = node_task.await;
            let _ = work;
        },
    )
    .await;
}
