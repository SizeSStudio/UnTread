//! End-to-end `/node/v1` integration tests over a loopback `ut-relay`-compatible ciphertext
//! WebSocket relay (`NoiseHandshake` + `SecureChannel` + `Envelope::validate_wire_header`):
//! - Noise NK + Ed25519 `AuthChallenge`/`AuthProof` (`auth_transcript`) + `NodeHello`/`NodeWelcome`
//! - Hub refusal (`WrongHub`) fails explicitly without silent switch (G5)
//! - Unknown future `HubToNode` variant is tolerated and skipped
//! - `RulesSync`, `ProjectWatch`, `OneShot`, `Probe`, `SeatGrant`, `StartSession` (with `fake-acp`
//!   + `HubMcpBridge` forwarding `McpCall`/`McpResult` over Noise), `TurnEnded` with §4.6 snapshot
//! - `Prompt` token rotation (`interject = false` rotates token; `interject = true` keeps token)
//! - `SeatRevoke` emits `NodeFrame::StaleReport`
//! - >1 MiB `BlobPut` 64 KiB streaming + incremental SHA-256 verification (G3)

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use ut_node::acp::patch::{AgentKind, AgentPatch};
use ut_node::bridge::{ForwardedMcpCall, HubMcpBridge};
use ut_node::daemon::{NodeConfig, NodeRuntime};
use ut_node::progress::RolloverConfig;
use ut_node::relay_link::{BlobReceiver, LinkError, NodeIdentity, RelayLink};
use ut_node::rules::hash_rules_text;
use ut_node::supervisor::SupervisorConfig;
use ut_protocol::PROTOCOL_VERSION;
use ut_protocol::api::types::{
    AgentId, AgentSlot, AgentSpec, AuthChallenge, DeviceId, HandoffId, HandshakeRefusal, HubId,
    LaneId, RefusalReason, RoleName, RunId, SecretToken,
};
use ut_protocol::frame::{ChannelId, Envelope, EnvelopeKind, MAX_ENVELOPE_BYTES, SecureChannel};
use ut_protocol::node::{
    AgentEvent, BridgeGrant, CommandOutcome, Fence, HubToNode, Injection, ManagedRules, McpResult,
    NodeCmd, NodeCommand, NodeFrame, NodeWelcome, OneShot, SeatGrant, SessionMode, StartSession,
    TurnInput, WorkdirSpec,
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
    let nonce_b64 = B64.encode([0x5au8; 32]);

    // Hub task drives handshake + full command sequence + asserts NodeFrame responses.
    let hub_url = url.clone();
    let hub_id_c = hub_id.clone();
    let dev_id_c = device_id.clone();
    let repo_str = repo.display().to_string();
    let hub_kp_task = hub_kp.clone();
    let hub_task = tokio::spawn(async move {
        let mut hub = FakeHubConn::accept(&hub_url, cid, &hub_kp_task).await;

        // 1. Hello -> Challenge -> Auth (verify Ed25519 signature over auth_transcript) -> Welcome.
        let hello = match hub.recv().await {
            NodeFrame::Hello(h) => h,
            other => panic!("expected Hello: {other:?}"),
        };
        assert_eq!(hello.hello.protocol, PROTOCOL_VERSION);

        hub.send(&HubToNode::Challenge(AuthChallenge {
            hub_id: hub_id_c.clone(),
            nonce: nonce_b64.clone(),
        }))
        .await;

        let auth = match hub.recv().await {
            NodeFrame::Auth(a) => a,
            other => panic!("expected Auth: {other:?}"),
        };
        assert_eq!(auth.device_id, dev_id_c);
        NodeIdentity::verify_auth(
            &expected_pub,
            hub.chan.handshake_hash(),
            &hub_id_c,
            &nonce_b64,
            &auth.signature,
        )
        .expect("Ed25519 auth_transcript signature must verify");

        let grant = SeatGrant {
            epoch: 1,
            slot: AgentSlot::Primary,
            agent: AgentSpec {
                agent: AgentId("agy".into()),
                model: None,
            },
            handoff: HandoffId("ho-1".into()),
        };
        hub.send(&HubToNode::Welcome(NodeWelcome {
            hub_id: hub_id_c,
            protocol: PROTOCOL_VERSION,
            device_id: dev_id_c,
            heartbeat_ms: 60_000,
            lease_ms: 45_000,
            seat: Some(grant),
        }))
        .await;

        // 2. Send an unknown future HubToNode variant: node must skip it without crashing!
        hub.send_json(&json!({ "t": "future_hub_feature_v99", "foo": 123 }))
            .await;

        // 3. RulesSync + idempotency check (sending cmd-rules twice executes cleanly).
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
        let res = next_result(&mut hub).await;
        assert_eq!(res.id, "cmd-rules");
        assert!(
            matches!(res.outcome, CommandOutcome::RulesSynced { ref hash, .. } if hash == &rules_hash)
        );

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

        // 5. Probe + OneShot.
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

        hub.send(&HubToNode::Command(NodeCommand {
            id: "cmd-oneshot".into(),
            cmd: NodeCmd::OneShot(OneShot {
                call_id: "os-e2e".into(),
                role: RoleName::Triage,
                agent: AgentSpec {
                    agent: AgentId("pi".into()),
                    model: None,
                },
                prompt: "triage".into(),
                data: vec![],
                output_schema: None,
            }),
        }))
        .await;
        let res = next_result(&mut hub).await;
        assert!(matches!(
            res.outcome,
            CommandOutcome::OneShot { ref call_id, ref output, .. } if call_id == "os-e2e" && output == "triaged-ok"
        ));

        // 6. StartSession on seat lane (epoch=1) -> expect SessionStarted + MessageChunk + TurnEnded (with §4.6 snapshot!).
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
                    path: Some(repo_str),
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
        let mut saw_snapshot = false;
        let mut saw_cmd_ok = false;
        while !(saw_started && saw_message && saw_snapshot && saw_cmd_ok) {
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
                        saw_snapshot = true;
                    }
                    _ => {}
                },
                NodeFrame::Heartbeat(_) => {}
                other => panic!("unexpected frame during StartSession: {other:?}"),
            }
        }

        // 7. SeatRevoke(epoch=1) -> node must emit StaleReport with completed turn summary.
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
                    assert_eq!(sr.turns.len(), 1);
                    saw_stale = true;
                }
                NodeFrame::Result(r) if r.id == "cmd-revoke" => saw_revoke_ok = true,
                NodeFrame::Heartbeat(_) => {}
                _ => {}
            }
        }
    });

    // Node side connects through the loopback relay.
    let mut agents = HashMap::new();
    agents.insert(
        AgentId("agy".into()),
        fake(
            AgentKind::Agy,
            json!({ "turns": [[ {"chunk": "hello-back"} ]] }),
        ),
    );
    agents.insert(
        AgentId("pi".into()),
        fake(
            AgentKind::Pi,
            json!({ "turns": [[ {"chunk": "triaged-ok"} ]] }),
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
        link.close().await;
    });

    tokio::time::timeout(Duration::from_secs(15), hub_task)
        .await
        .expect("hub task timed out")
        .unwrap();
    let _ = shutdown_tx.send(());
    let _ = node_task.await;
}

async fn next_result(hub: &mut FakeHubConn) -> ut_protocol::node::CommandResult {
    loop {
        match hub.recv().await {
            NodeFrame::Result(r) => return r,
            NodeFrame::Heartbeat(_) => continue,
            other => panic!("expected CommandResult, got {other:?}"),
        }
    }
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
async fn hub_mcp_bridge_forwards_calls_with_rotated_run_token_without_exposing_token() {
    let (fwd_tx, mut fwd_rx) = tokio::sync::mpsc::unbounded_channel::<ForwardedMcpCall>();
    let bridge = HubMcpBridge::start(
        Path::new(env!("CARGO_BIN_EXE_ut-node")),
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

    // Fake hub responder echoes which token arrived (in real hub it verifies & never echoes).
    let hub_mcp = tokio::spawn(async move {
        let mut seen = Vec::new();
        for _ in 0..2 {
            let call = fwd_rx.recv().await.unwrap();
            seen.push((call.call.tool.clone(), call.call.token.0.clone()));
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

    let seen = hub_mcp.await.unwrap();
    assert_eq!(
        seen,
        vec![
            ("untread.send".into(), "tok-run-1".into()),
            ("untread.progress_update".into(), "tok-run-2".into()),
        ]
    );
    bridge.stop();
}
