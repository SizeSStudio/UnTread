//! The live link (#356 wiring acceptance): `RelayHubTransport` + `Reconnector` over real Noise NK
//! sockets to a scripted loopback responder (no live hub, no relay).
//!
//! - a dropped session sends in-flight writes back to `Pending`, redials with backoff, re-authenticates
//!   with a proof bound to the new session's handshake hash, and delivers the write;
//! - an unknown refusal code is retried up to the cap, then the session goes terminal
//!   (`UpgradeRequired`) and stops redialling.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;
use ut_client::HubProfileKind;
use ut_client::connection::{ConnectionState, HubEndpoint, HubProfile};
use ut_client::fake_hub::FakeHub;
use ut_client::hub_link::{Pumped, Reconnector, RelayHubTransport};
use ut_client::keystore::{DeviceKeyStore, verify_auth_proof};
use ut_client::platform::KeystoreBackend;
use ut_client::session::{ClientSession, default_desktop_version};
use ut_client::transport::TransportTimeouts;
use ut_protocol::api::types::{DeviceId, LaneId, RefusalReason};
use ut_protocol::api::{ClientFrame, Command, HubFrame};
use ut_protocol::frame::{Envelope, EnvelopeKind, SecureChannel};
use ut_protocol::noise::{NoiseHandshake, StaticKeypair};
use ut_protocol::relay_deploy::derive_hub_id;

const DEVICE: &str = "dev-desktop-main";

/// What the responder does with each successive connection.
#[derive(Clone, Copy)]
enum Script {
    /// Serve the in-memory hub; drop the socket after this many client frames.
    Serve { drop_after: Option<usize> },
    /// Answer `Hello` with a refusal code this build doesn't know, then close.
    RefuseUnknown,
    /// Serve, but the Bootstrap reply has a shape this build can't decode (a newer hub).
    BreakBootstrap,
}

/// Breaks the first object that looks like a Bootstrap (has `hub` and `seq`): `seq` becomes text.
fn break_bootstrap(v: &mut serde_json::Value) -> bool {
    match v {
        serde_json::Value::Object(m) => {
            if m.contains_key("hub") && m.contains_key("seq") {
                m.insert("seq".into(), serde_json::json!("not a number"));
                return true;
            }
            m.values_mut().any(break_bootstrap)
        }
        serde_json::Value::Array(a) => a.iter_mut().any(break_bootstrap),
        _ => false,
    }
}

struct Responder {
    addr: std::net::SocketAddr,
    /// Every `ClientFrame` the hub got, across connections.
    seen: Arc<Mutex<Vec<ClientFrame>>>,
    connections: Arc<Mutex<usize>>,
}

async fn responder(hub_kp: StaticKeypair, device_pub: String, scripts: Vec<Script>) -> Responder {
    let key = device_pub.clone();
    responder_with(
        hub_kp,
        Some(device_pub),
        move |f| f.register_device_key(DeviceId::from(DEVICE), key),
        scripts,
    )
    .await
}

/// [`responder`] with its own setup of the in-memory hub (devices, invites).
async fn responder_with(
    hub_kp: StaticKeypair,
    device_pub: Option<String>,
    setup: impl FnOnce(&mut FakeHub),
    scripts: Vec<Script>,
) -> Responder {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let connections = Arc::new(Mutex::new(0));
    let hub_id = derive_hub_id(hub_kp.public_key());
    // One in-memory hub across connections, like a real hub that keeps its state.
    let fake = Arc::new(Mutex::new({
        let mut f = FakeHub::demo();
        f.hub_id = hub_id;
        setup(&mut f);
        f
    }));
    let (seen_c, conns_c) = (seen.clone(), connections.clone());
    tokio::spawn(async move {
        let mut scripts: VecDeque<Script> = scripts.into();
        while let Ok((stream, _)) = listener.accept().await {
            *conns_c.lock().unwrap() += 1;
            let script = scripts
                .pop_front()
                .unwrap_or(Script::Serve { drop_after: None });
            let mut ws = accept_async(stream).await.expect("ws accept");
            let mut hs = NoiseHandshake::new_responder(&hub_kp).expect("responder");
            let Some(Ok(Message::Binary(m1))) = ws.next().await else {
                continue;
            };
            let env1 = Envelope::decode(&m1).expect("m1");
            assert_eq!(env1.kind, EnvelopeKind::Handshake);
            let cid = env1.channel_id;
            hs.read_message(&env1.payload).expect("read m1");
            let m2 = hs.write_message(&[]).expect("m2");
            let env2 = Envelope::new(EnvelopeKind::Handshake, cid, 1, m2).expect("env2");
            ws.send(Message::Binary(env2.encode().expect("enc").into()))
                .await
                .expect("send m2");
            let mut chan = SecureChannel::new(cid, hs.into_transport().expect("transport"));
            fake.lock()
                .unwrap()
                .set_handshake_hash(*chan.handshake_hash());
            let mut last_challenge = None;
            let mut frames = 0usize;
            while let Some(Ok(Message::Binary(bytes))) = ws.next().await {
                let env = Envelope::decode(&bytes).expect("env");
                let Some(pt) = chan.open_envelope(&env).expect("open") else {
                    continue;
                };
                let frame: ClientFrame = serde_json::from_slice(&pt).expect("client frame");
                frames += 1;
                let replies: Vec<serde_json::Value> = match script {
                    Script::RefuseUnknown => vec![serde_json::json!({
                        "t": "refused",
                        "reason": { "code": "reason_from_the_future" },
                        "message": "newer hub"
                    })],
                    Script::Serve { .. } | Script::BreakBootstrap => {
                        if let ClientFrame::Auth(ref proof) = frame
                            && let Some(ref ch) = last_challenge
                            && let Some(ref device_pub) = device_pub
                        {
                            // The proof must bind to *this* session's handshake hash.
                            verify_auth_proof(device_pub, chan.handshake_hash(), ch, proof)
                                .expect("AuthProof bound to the live handshake hash");
                        }
                        seen_c.lock().unwrap().push(frame.clone());
                        let out = fake.lock().unwrap().handle_frame(frame);
                        out.into_iter()
                            .inspect(|f| {
                                if let HubFrame::Challenge(ch) = f {
                                    last_challenge = Some(ch.clone());
                                }
                            })
                            .map(|f| {
                                let mut v = serde_json::to_value(f).expect("ser");
                                if matches!(script, Script::BreakBootstrap) {
                                    break_bootstrap(&mut v);
                                }
                                v
                            })
                            .collect()
                    }
                };
                for r in replies {
                    let pt = serde_json::to_vec(&r).expect("ser");
                    for e in chan.seal_message(&pt).expect("seal") {
                        let _ = ws
                            .send(Message::Binary(e.encode().expect("enc").into()))
                            .await;
                    }
                }
                let stop = match script {
                    Script::RefuseUnknown => true,
                    Script::BreakBootstrap => false,
                    Script::Serve { drop_after } => drop_after.is_some_and(|n| frames >= n),
                };
                if stop {
                    break; // drop the socket without a close frame
                }
            }
        }
    });
    Responder {
        addr,
        seen,
        connections,
    }
}

struct Live {
    session: ClientSession<RelayHubTransport>,
    rec: Reconnector,
}

async fn live(
    hub_kp: &StaticKeypair,
    addr: std::net::SocketAddr,
    key_store: &DeviceKeyStore,
) -> Live {
    let hub_id = derive_hub_id(hub_kp.public_key());
    let endpoint = HubEndpoint::Relay {
        url: format!("ws://{addr}/v1/api"),
        hub_static_pub: *hub_kp.public_key(),
    };
    let timeouts = TransportTimeouts {
        connect: Duration::from_secs(5),
        handshake: Duration::from_secs(5),
        beat: Duration::from_secs(30),
    };
    let t = RelayHubTransport::connect(&endpoint, &hub_id, timeouts)
        .await
        .expect("connect");
    let profile = HubProfile {
        hub_id: hub_id.clone(),
        label: "loopback".into(),
        kind: HubProfileKind::LocalSelfHosted,
        endpoint: endpoint.clone(),
        device_id: Some(DeviceId::from(DEVICE)),
    };
    let mut session = ClientSession::new(profile, default_desktop_version(), t, None);
    let kp = key_store.load(&hub_id).expect("device key");
    session.set_challenge_signer(Box::new(move |ch, h| {
        kp.sign_challenge(DeviceId::from(DEVICE), h, ch)
            .map_err(|e| e.to_string())
    }));
    session.begin_connect().expect("hello");
    let rec = Reconnector::new(
        tokio::runtime::Handle::current(),
        endpoint,
        hub_id,
        timeouts,
    );
    Live { session, rec }
}

/// Pumps until `done` or the deadline; returns every pump result.
async fn pump_until(
    l: &mut Live,
    limit: Duration,
    mut done: impl FnMut(&ClientSession<RelayHubTransport>) -> bool,
) -> Vec<Pumped> {
    let deadline = Instant::now() + limit;
    let mut log = Vec::new();
    while Instant::now() < deadline {
        let p = l.rec.pump(&mut l.session);
        if !matches!(p, Pumped::Frames(0) | Pumped::Redialling) {
            log.push(p.clone());
        }
        if done(&l.session) {
            return log;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "not done within {limit:?}; pumped {log:?}, state {:?}",
        l.session.connection.state()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drop_redials_reauths_and_delivers_pending_write() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let hub_kp = StaticKeypair::generate().expect("hub key");
        let device = key_store
            .generate_and_store(&derive_hub_id(hub_kp.public_key()))
            .expect("device key");
        // First session dies right after the client's 4th frame (Hello, Auth, bootstrap, the write).
        let r = responder(
            hub_kp.clone(),
            device.public_key_base64(),
            vec![
                Script::Serve {
                    drop_after: Some(4),
                },
                Script::Serve { drop_after: None },
            ],
        )
        .await;
        let mut l = live(&hub_kp, r.addr, &key_store).await;
        pump_until(&mut l, Duration::from_secs(10), |s| {
            s.connection.state().is_connected()
        })
        .await;

        let op = l
            .session
            .send_command(Command::ThreadSend {
                lane: LaneId::from("console:main"),
                text: "after the drop".into(),
                attachments: vec![],
                mode: None,
            })
            .expect("write");
        let log = pump_until(&mut l, Duration::from_secs(20), |s| {
            s.connection.state().is_connected() && s.write_queue.active_count() == 0
        })
        .await;
        assert!(
            log.iter().any(|p| matches!(p, Pumped::Dropped(_))),
            "the first session must drop: {log:?}"
        );
        assert_eq!(*r.connections.lock().unwrap(), 2, "exactly one redial");
        // The write reached the hub with the same op id, whichever session carried it.
        let delivered =
            r.seen.lock().unwrap().iter().any(
                |f| matches!(f, ClientFrame::Write { client_op_id, .. } if *client_op_id == op),
            );
        assert!(delivered, "pending write delivered after redial");
    })
    .await
    .expect("bounded");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_refusals_hit_the_cap_then_stop_redialling() {
    tokio::time::timeout(Duration::from_secs(90), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let hub_kp = StaticKeypair::generate().expect("hub key");
        let device = key_store
            .generate_and_store(&derive_hub_id(hub_kp.public_key()))
            .expect("device key");
        let r = responder(
            hub_kp.clone(),
            device.public_key_base64(),
            vec![Script::RefuseUnknown; 10],
        )
        .await;
        let mut l = live(&hub_kp, r.addr, &key_store).await;
        l.session.connection.set_max_unknown_refusals(3);
        let log = pump_until(&mut l, Duration::from_secs(60), |s| {
            s.connection.state().is_terminal()
        })
        .await;
        match l.session.connection.state() {
            ConnectionState::Refused(r) => {
                assert!(
                    matches!(r.reason, RefusalReason::UpgradeRequired { .. }),
                    "{r:?}"
                )
            }
            other => panic!("expected Refused(UpgradeRequired), got {other:?}"),
        }
        assert_eq!(
            log.iter()
                .filter(|p| matches!(p, Pumped::Dropped(_)))
                .count(),
            2,
            "two retries before the third refusal goes terminal: {log:?}"
        );
        let dialled = *r.connections.lock().unwrap();
        assert_eq!(dialled, 3);
        // Terminal: no more redials.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(l.rec.pump(&mut l.session), Pumped::Terminal);
        assert_eq!(*r.connections.lock().unwrap(), dialled);
    })
    .await
    .expect("bounded");
}

/// A hub behind a "relay" that keeps the session across a drop: the 101 carries an `x-ut-resume`
/// token, a redial with it re-attaches the same Noise channel (no new handshake), and the hub then
/// sends a `Beat` with its seq, as `ut-hub` does on `Resumed`. The first `Write` is applied but its
/// reply and event are lost with the socket: the client must reconcile on its own.
struct Resumable {
    addr: std::net::SocketAddr,
    seen: Arc<Mutex<Vec<ClientFrame>>>,
    connections: Arc<Mutex<usize>>,
    hub_seq: Arc<Mutex<i64>>,
}

async fn resumable_responder(hub_kp: StaticKeypair, device_pub: String) -> Resumable {
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let connections = Arc::new(Mutex::new(0));
    let hub_seq = Arc::new(Mutex::new(0i64));
    let hub_id = derive_hub_id(hub_kp.public_key());
    let fake = Arc::new(Mutex::new({
        let mut f = FakeHub::demo();
        f.hub_id = hub_id;
        f.register_device_key(DeviceId::from(DEVICE), device_pub.clone());
        f
    }));
    let (seen_c, conns_c, seq_c) = (seen.clone(), connections.clone(), hub_seq.clone());
    tokio::spawn(async move {
        let mut kept: Option<SecureChannel> = None;
        let mut lost_once = false;
        while let Ok((stream, _)) = listener.accept().await {
            *conns_c.lock().unwrap() += 1;
            let asked = Arc::new(Mutex::new(None::<String>));
            let asked_c = asked.clone();
            let cb = move |req: &Request, mut resp: Response| {
                *asked_c.lock().unwrap() = req
                    .headers()
                    .get("x-ut-resume")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                resp.headers_mut()
                    .insert("x-ut-resume", TOKEN.parse().expect("header"));
                Ok(resp)
            };
            let mut ws = tokio_tungstenite::accept_hdr_async(stream, cb)
                .await
                .expect("ws accept");
            let resumed = asked.lock().unwrap().as_deref() == Some(TOKEN);
            let mut chan = if resumed {
                kept.take().expect("a session to resume")
            } else {
                let mut hs = NoiseHandshake::new_responder(&hub_kp).expect("responder");
                let Some(Ok(Message::Binary(m1))) = ws.next().await else {
                    continue;
                };
                let env1 = Envelope::decode(&m1).expect("m1");
                let cid = env1.channel_id;
                hs.read_message(&env1.payload).expect("read m1");
                let m2 = hs.write_message(&[]).expect("m2");
                let env2 = Envelope::new(EnvelopeKind::Handshake, cid, 1, m2).expect("env2");
                ws.send(Message::Binary(env2.encode().expect("enc").into()))
                    .await
                    .expect("send m2");
                let chan = SecureChannel::new(cid, hs.into_transport().expect("transport"));
                fake.lock()
                    .unwrap()
                    .set_handshake_hash(*chan.handshake_hash());
                chan
            };
            let mut out: Vec<HubFrame> = Vec::new();
            if resumed {
                let seq = fake.lock().unwrap().seq;
                out.push(HubFrame::Beat(ut_protocol::api::stream::Beat {
                    seq,
                    status: None,
                }));
            }
            let mut drop_now = false;
            loop {
                for f in out.drain(..) {
                    let pt = serde_json::to_vec(&f).expect("ser");
                    for e in chan.seal_message(&pt).expect("seal") {
                        let _ = ws
                            .send(Message::Binary(e.encode().expect("enc").into()))
                            .await;
                    }
                }
                if drop_now {
                    break;
                }
                let Some(Ok(Message::Binary(bytes))) = ws.next().await else {
                    break;
                };
                let env = Envelope::decode(&bytes).expect("env");
                let Some(pt) = chan.open_envelope(&env).expect("open") else {
                    continue;
                };
                let frame: ClientFrame = serde_json::from_slice(&pt).expect("client frame");
                seen_c.lock().unwrap().push(frame.clone());
                let is_write = matches!(frame, ClientFrame::Write { .. });
                let replies = fake.lock().unwrap().handle_frame(frame);
                *seq_c.lock().unwrap() = fake.lock().unwrap().seq;
                if is_write && !lost_once {
                    // Applied, but the reply and its event die with the socket.
                    lost_once = true;
                    drop_now = true;
                    continue;
                }
                out = replies;
            }
            // Drop without a close frame; keep the channel for a resume.
            kept = Some(chan);
        }
    });
    Resumable {
        addr,
        seen,
        connections,
        hub_seq,
    }
}

/// Wiring ④ M2: the link drops while the relay keeps the session. The client resumes on the same
/// channel (no new handshake), subscribes from its durable cursor and re-sends the unanswered write
/// under the same op id: the lost reply and event both arrive, nothing is skipped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resume_reconciles_lost_reply_and_event_without_a_new_session() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let hub_kp = StaticKeypair::generate().expect("hub key");
        let device = key_store
            .generate_and_store(&derive_hub_id(hub_kp.public_key()))
            .expect("device key");
        let r = resumable_responder(hub_kp.clone(), device.public_key_base64()).await;
        let mut l = live(&hub_kp, r.addr, &key_store).await;
        pump_until(&mut l, Duration::from_secs(10), |s| {
            s.connection.state().is_connected()
        })
        .await;
        let before = l.session.store.last_seq;

        let op = l
            .session
            .send_command(Command::ThreadSend {
                lane: LaneId::from("console:main"),
                text: "across the blip".into(),
                attachments: vec![],
                mode: None,
            })
            .expect("write");
        let hub_seq = r.hub_seq.clone();
        let log = pump_until(&mut l, Duration::from_secs(20), move |s| {
            let want = *hub_seq.lock().unwrap();
            s.connection.state().is_connected()
                && s.write_queue.active_count() == 0
                && want > before
                && s.store.last_seq == want
        })
        .await;
        assert!(
            !log.iter().any(|p| matches!(p, Pumped::Dropped(_))),
            "a resume is not a reconnect: {log:?}"
        );
        assert_eq!(*r.connections.lock().unwrap(), 2, "one resume redial");
        let seen = r.seen.lock().unwrap();
        let hellos = seen
            .iter()
            .filter(|f| matches!(f, ClientFrame::Hello(_)))
            .count();
        assert_eq!(hellos, 1, "same session: no second handshake");
        let writes = seen
            .iter()
            .filter(|f| matches!(f, ClientFrame::Write { client_op_id, .. } if *client_op_id == op))
            .count();
        assert_eq!(
            writes, 2,
            "the unanswered write was re-sent under the same op id"
        );
        assert!(
            seen.iter()
                .any(|f| matches!(f, ClientFrame::Subscribe { after: Some(a) } if *a == before)),
            "subscribed again from the durable cursor"
        );
    })
    .await
    .expect("bounded");
}

/// Wiring ④ M3: a Bootstrap this build can't decode is terminal (upgrade required), not a drop:
/// no redial, so no 1 Hz reconnect-and-bootstrap storm.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn undecodable_bootstrap_is_terminal_and_never_redials() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
        let hub_kp = StaticKeypair::generate().expect("hub key");
        let device = key_store
            .generate_and_store(&derive_hub_id(hub_kp.public_key()))
            .expect("device key");
        let r = responder(
            hub_kp.clone(),
            device.public_key_base64(),
            vec![Script::BreakBootstrap; 5],
        )
        .await;
        let mut l = live(&hub_kp, r.addr, &key_store).await;
        let log = pump_until(&mut l, Duration::from_secs(10), |s| {
            s.connection.state().is_terminal()
        })
        .await;
        match l.session.connection.state() {
            ConnectionState::Refused(r) => assert!(
                matches!(r.reason, RefusalReason::UpgradeRequired { .. }),
                "{r:?}"
            ),
            other => panic!("expected Refused(UpgradeRequired), got {other:?}"),
        }
        assert!(
            !log.iter().any(|p| matches!(p, Pumped::Dropped(_))),
            "no redial: {log:?}"
        );
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(l.rec.pump(&mut l.session), Pumped::Terminal);
        assert_eq!(*r.connections.lock().unwrap(), 1, "dialled once");
    })
    .await
    .expect("bounded");
}

/// #378 (a): a saved paired hub is used at startup, live, never the demo; nothing saved = demo.
#[test]
fn startup_uses_the_saved_hub_live_and_the_demo_only_when_unpaired() {
    use ut_client::app_state::DesktopAppState;
    use ut_client::profile_store::PairedProfileStore;
    let rt = tokio::runtime::Runtime::new().expect("rt");
    let dir = tempfile::TempDir::new().expect("dir");
    let store = PairedProfileStore::new(dir.path());
    let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");

    // Nothing paired: the in-memory demo.
    let demo = DesktopAppState::startup_with(Some(store.clone()), Ok(key_store.clone()));
    assert!(demo.is_demo_mode);
    drop(demo);

    let hub_kp = StaticKeypair::generate().expect("hub key");
    let hub_id = derive_hub_id(hub_kp.public_key());
    let device = key_store.generate_and_store(&hub_id).expect("device key");
    let r = rt.block_on(responder(
        hub_kp.clone(),
        device.public_key_base64(),
        vec![Script::Serve { drop_after: None }],
    ));
    store
        .save(&HubProfile {
            hub_id: hub_id.clone(),
            label: "saved".into(),
            kind: HubProfileKind::LocalSelfHosted,
            endpoint: HubEndpoint::Relay {
                url: format!("ws://{}/v1/api", r.addr),
                hub_static_pub: *hub_kp.public_key(),
            },
            device_id: Some(DeviceId::from(DEVICE)),
        })
        .expect("save");
    let mut app = DesktopAppState::startup_with(Some(store), Ok(key_store));
    assert!(
        !app.is_demo_mode,
        "a paired desktop never starts in the demo"
    );
    assert!(app.reconnector.is_some());
    assert_eq!(app.session.store.hub_id, hub_id);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !app.session.connection.state().is_connected() {
        assert!(
            Instant::now() < deadline,
            "{:?}",
            app.session.connection.state()
        );
        app.poll_events();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(*r.connections.lock().unwrap(), 1);
}

/// #378 (a): pairing over the live link saves the profile; the next start connects to it.
#[test]
fn live_pairing_saves_the_profile_and_the_next_start_connects() {
    use ut_client::app_state::DesktopAppState;
    use ut_client::profile_store::PairedProfileStore;
    let rt = tokio::runtime::Runtime::new().expect("rt");
    let dir = tempfile::TempDir::new().expect("dir");
    let store = PairedProfileStore::new(dir.path());
    let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
    let hub_kp = StaticKeypair::generate().expect("hub key");
    let hub_id = derive_hub_id(hub_kp.public_key());
    let secret = "live-invite-secret-01";
    let r = rt.block_on(responder_with(
        hub_kp.clone(),
        None,
        move |f| {
            f.active_invites.insert(
                secret.to_owned(),
                ut_protocol::api::types::DeviceRole::Client,
            );
        },
        vec![],
    ));
    let pub_b64 = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(hub_kp.public_key())
    };
    let mut link = url::Url::parse("untread://pair").expect("url");
    link.query_pairs_mut()
        .append_pair("hub", &hub_id.0)
        .append_pair("relay", &format!("ws://{}/v1/api", r.addr))
        .append_pair("pub", &pub_b64);
    let link = format!("{link}#{secret}");

    let mut app = DesktopAppState::startup_with(Some(store.clone()), Ok(key_store.clone()));
    assert!(app.is_demo_mode);
    app.set_pairing_link_input(link);
    assert!(app.submit_pairing_link(), "{:?}", app.notice);
    let deadline = Instant::now() + Duration::from_secs(15);
    while !(!app.is_demo_mode && app.session.connection.state().is_connected()) {
        assert!(
            Instant::now() < deadline,
            "notice {:?}, state {:?}",
            app.notice,
            app.session.connection.state()
        );
        app.poll_events();
        std::thread::sleep(Duration::from_millis(20));
    }
    let saved = store.load().expect("profile saved");
    assert_eq!(saved.hub_id, hub_id);
    drop(app);

    // Restart: straight onto the saved hub.
    let mut again = DesktopAppState::startup_with(Some(store), Ok(key_store));
    assert!(!again.is_demo_mode);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !again.session.connection.state().is_connected() {
        assert!(
            Instant::now() < deadline,
            "{:?}",
            again.session.connection.state()
        );
        again.poll_events();
        std::thread::sleep(Duration::from_millis(20));
    }
    // F2: Bootstrap hydrates console:main timeline without needing a manual tab switch.
    let main_lane = LaneId::from("console:main");
    let hydrate_deadline = Instant::now() + Duration::from_secs(5);
    while again.session.store.items_for_lane(&main_lane).is_empty() {
        assert!(
            Instant::now() < hydrate_deadline,
            "console:main timeline should hydrate automatically after live Bootstrap"
        );
        again.poll_events();
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Regression (#383 round-3 M3a): unpair_current_hub deletes paired-hub.json (plus key & cache)
/// so the next startup cleanly enters unpaired/demo mode without any false error notice.
#[test]
fn unpair_current_hub_deletes_profile_and_restarts_cleanly_in_demo() {
    use ut_client::app_state::DesktopAppState;
    use ut_client::profile_store::PairedProfileStore;
    let rt = tokio::runtime::Runtime::new().expect("rt");
    let dir = tempfile::TempDir::new().expect("dir");
    let store = PairedProfileStore::new(dir.path());
    let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
    let hub_kp = StaticKeypair::generate().expect("hub key");
    let hub_id = derive_hub_id(hub_kp.public_key());
    let device = key_store.generate_and_store(&hub_id).expect("device key");
    let r = rt.block_on(responder(
        hub_kp.clone(),
        device.public_key_base64(),
        vec![Script::Serve { drop_after: None }],
    ));
    store
        .save(&HubProfile {
            hub_id: hub_id.clone(),
            label: "saved".into(),
            kind: HubProfileKind::LocalSelfHosted,
            endpoint: HubEndpoint::Relay {
                url: format!("ws://{}/v1/api", r.addr),
                hub_static_pub: *hub_kp.public_key(),
            },
            device_id: Some(DeviceId::from(DEVICE)),
        })
        .expect("save");

    let mut app = DesktopAppState::startup_with(Some(store.clone()), Ok(key_store.clone()));
    assert!(!app.is_demo_mode);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !app.session.connection.state().is_connected() {
        assert!(Instant::now() < deadline);
        app.poll_events();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(dir.path().join("paired-hub.json").exists());

    app.unpair_current_hub();
    assert!(app.is_unpaired());
    assert!(app.reconnector.is_none());
    assert!(
        !dir.path().join("paired-hub.json").exists(),
        "unpair_current_hub must delete paired-hub.json"
    );
    assert!(store.load().is_none());
    assert!(matches!(
        key_store.load(&hub_id),
        Err(ut_client::keystore::KeystoreError::KeyNotFound)
    ));
    drop(app);

    // Next start must enter demo/unpaired cleanly with NO false "已保存的主无法使用" error.
    let restarted = DesktopAppState::startup_with(Some(store), Ok(key_store));
    assert!(restarted.is_demo_mode);
    assert!(
        restarted.notice.is_none(),
        "clean restart after unpair must not show an error notice: {:?}",
        restarted.notice
    );
}

/// Regression (#383 round-3 M3b): when startup fails on a broken saved profile (or an orphaned
/// keychain entry exists without a valid profile), unpair_current_hub clears both paired-hub.json
/// and the leftover key in live_keys so re-pairing the same hub is never deadlocked.
#[test]
fn startup_failure_and_orphaned_key_unpair_and_repair_without_deadlock() {
    use ut_client::app_state::DesktopAppState;
    use ut_client::profile_store::PairedProfileStore;
    let rt = tokio::runtime::Runtime::new().expect("rt");
    let dir = tempfile::TempDir::new().expect("dir");
    let store = PairedProfileStore::new(dir.path());
    let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
    let hub_kp = StaticKeypair::generate().expect("hub key");
    let hub_id = derive_hub_id(hub_kp.public_key());
    let secret1 = "repair-invite-secret-01";
    let secret2 = "repair-invite-secret-02";
    let r = rt.block_on(responder_with(
        hub_kp.clone(),
        None,
        move |f| {
            f.active_invites.insert(
                secret1.to_owned(),
                ut_protocol::api::types::DeviceRole::Client,
            );
            f.active_invites.insert(
                secret2.to_owned(),
                ut_protocol::api::types::DeviceRole::Client,
            );
        },
        vec![],
    ));
    let pub_b64 = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(hub_kp.public_key())
    };
    let make_link = |secret: &str| {
        let mut link = url::Url::parse("untread://pair").expect("url");
        link.query_pairs_mut()
            .append_pair("hub", &hub_id.0)
            .append_pair("relay", &format!("ws://{}/v1/api", r.addr))
            .append_pair("pub", &pub_b64);
        format!("{link}#{secret}")
    };

    // Case 1: broken saved profile (missing device_id) while keychain already holds a key for hub_id.
    let _ = key_store.generate_and_store(&hub_id).expect("seed key");
    store
        .save(&HubProfile {
            hub_id: hub_id.clone(),
            label: "broken".into(),
            kind: HubProfileKind::LocalSelfHosted,
            endpoint: HubEndpoint::Relay {
                url: format!("ws://{}/v1/api", r.addr),
                hub_static_pub: *hub_kp.public_key(),
            },
            device_id: None,
        })
        .expect("save broken profile");

    let mut app = DesktopAppState::startup_with(Some(store.clone()), Ok(key_store.clone()));
    assert!(app.is_demo_mode, "broken saved profile falls back to demo");
    assert!(app.reconnector.is_none());
    assert!(app.has_pending_unpair_cleanup());
    assert!(
        app.notice
            .as_deref()
            .unwrap_or("")
            .contains("已保存的主无法使用")
    );

    // Unpair clears BOTH paired-hub.json AND the stale key in live_keys -> re-pairing succeeds!
    app.unpair_current_hub();
    assert!(!dir.path().join("paired-hub.json").exists());
    assert!(matches!(
        key_store.load(&hub_id),
        Err(ut_client::keystore::KeystoreError::KeyNotFound)
    ));

    app.set_pairing_link_input(make_link(secret1));
    assert!(app.submit_pairing_link(), "{:?}", app.notice);
    let deadline = Instant::now() + Duration::from_secs(15);
    while !(!app.is_demo_mode && app.session.connection.state().is_connected()) {
        assert!(
            Instant::now() < deadline,
            "re-pair after broken startup should connect: notice={:?} state={:?}",
            app.notice,
            app.session.connection.state()
        );
        app.poll_events();
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(app);

    // Case 2: paired-hub.json deleted externally while key remains orphaned in keychain.
    store.clear().expect("remove profile externally");
    let mut app2 = DesktopAppState::startup_with(Some(store.clone()), Ok(key_store.clone()));
    assert!(app2.is_demo_mode);
    assert!(app2.notice.is_none());
    // Attempting to pair hits KeyAlreadyExists, which arms pending unpair cleanup so unpair works.
    app2.set_pairing_link_input(make_link(secret2));
    assert!(app2.submit_pairing_link());
    let deadline = Instant::now() + Duration::from_secs(10);
    while app2.is_pairing() {
        assert!(Instant::now() < deadline);
        app2.poll_events();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        app2.has_pending_unpair_cleanup(),
        "KeyAlreadyExists must enable unpair cleanup for the colliding hub"
    );
    app2.unpair_current_hub();
    assert!(matches!(
        key_store.load(&hub_id),
        Err(ut_client::keystore::KeystoreError::KeyNotFound)
    ));
    // Now re-pairing the same hub succeeds immediately!
    app2.set_pairing_link_input(make_link(secret2));
    assert!(app2.submit_pairing_link(), "{:?}", app2.notice);
    let deadline = Instant::now() + Duration::from_secs(15);
    while !(!app2.is_demo_mode && app2.session.connection.state().is_connected()) {
        assert!(
            Instant::now() < deadline,
            "re-pair after clearing orphaned key should connect: notice={:?} state={:?}",
            app2.notice,
            app2.session.connection.state()
        );
        app2.poll_events();
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Regression (#383 round-3 M3c): when the OS keychain errors/is unavailable, startup falls back
/// cleanly to unpaired/demo, pairing a real link reports the real keychain error (never "未注册该演示端点"),
/// and unpair still deletes any saved paired-hub.json.
#[test]
fn keychain_error_falls_back_cleanly_and_never_reports_false_demo_endpoint_error() {
    use ut_client::app_state::DesktopAppState;
    use ut_client::keystore::KeystoreError;
    use ut_client::profile_store::PairedProfileStore;

    let dir = tempfile::TempDir::new().expect("dir");
    let store = PairedProfileStore::new(dir.path());
    let hub_kp = StaticKeypair::generate().expect("hub key");
    let hub_id = derive_hub_id(hub_kp.public_key());
    let pub_b64 = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(hub_kp.public_key())
    };
    let mut link = url::Url::parse("untread://pair").expect("url");
    link.query_pairs_mut()
        .append_pair("hub", &hub_id.0)
        .append_pair("relay", "wss://relay.example.invalid/v1/api")
        .append_pair("pub", &pub_b64);
    let real_link = format!("{link}#secret-01");

    // Unpaired + keychain unavailable: falls back cleanly to demo with no startup error.
    let mut app =
        DesktopAppState::startup_with(Some(store.clone()), Err(KeystoreError::UnavailableBackend));
    assert!(app.is_demo_mode);
    assert!(app.reconnector.is_none());
    assert!(app.notice.is_none());

    // Pasting a real hub link reports the real keychain failure, never a demo endpoint error.
    app.set_pairing_link_input(real_link);
    assert!(!app.submit_pairing_link());
    let notice = app.notice.as_deref().unwrap_or("");
    assert!(
        notice.contains("系统钥匙串不可用"),
        "expected real keychain error, got: {notice}"
    );
    assert!(
        !notice.contains("未注册该演示端点"),
        "must not mask keychain failure as demo endpoint error: {notice}"
    );
    drop(app);

    // Saved profile + keychain error: falls back to demo with real error, and unpair clears profile.
    store
        .save(&HubProfile {
            hub_id: hub_id.clone(),
            label: "saved".into(),
            kind: HubProfileKind::LocalSelfHosted,
            endpoint: HubEndpoint::Relay {
                url: "wss://relay.example.invalid/v1/api".into(),
                hub_static_pub: *hub_kp.public_key(),
            },
            device_id: Some(DeviceId::from(DEVICE)),
        })
        .expect("save");
    let mut app2 = DesktopAppState::startup_with(
        Some(store.clone()),
        Err(KeystoreError::Keyring("keychain locked".into())),
    );
    assert!(app2.is_demo_mode);
    assert!(app2.reconnector.is_none());
    assert!(
        app2.notice
            .as_deref()
            .unwrap_or("")
            .contains("keychain locked"),
        "expected keychain error detail in notice: {:?}",
        app2.notice
    );
    app2.unpair_current_hub();
    assert!(!dir.path().join("paired-hub.json").exists());
    assert!(store.load().is_none());
}

#[test]
fn pair_from_link_file_pairs_live_saves_profile_and_removes_one_time_file() {
    use ut_client::hub_link::pair_from_link_file;
    use ut_client::profile_store::PairedProfileStore;

    let rt = tokio::runtime::Runtime::new().expect("rt");
    let dir = tempfile::TempDir::new().expect("dir");
    let store = PairedProfileStore::new(dir.path().join("profile"));
    let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("ks");
    let hub_kp = StaticKeypair::generate().expect("hub key");
    let hub_id = derive_hub_id(hub_kp.public_key());
    let secret = "cli-file-pair-secret-01";

    let r = rt.block_on(responder_with(
        hub_kp.clone(),
        None,
        move |f| {
            f.active_invites.insert(
                secret.to_owned(),
                ut_protocol::api::types::DeviceRole::Client,
            );
        },
        vec![],
    ));
    let pub_b64 = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(hub_kp.public_key())
    };
    let mut link = url::Url::parse("untread://pair").expect("url");
    link.query_pairs_mut()
        .append_pair("hub", &hub_id.0)
        .append_pair("relay", &format!("ws://{}/v1/api", r.addr))
        .append_pair("pub", &pub_b64);

    let link_file = dir.path().join("one-time.link");
    std::fs::write(&link_file, format!("{link}#{secret}\n")).expect("write link file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&link_file, std::fs::Permissions::from_mode(0o600))
            .expect("chmod 0600");
    }

    let profile = pair_from_link_file(
        &link_file,
        Some("CLI Mac".to_owned()),
        &store,
        &key_store,
        Duration::from_secs(10),
    )
    .expect("pair_from_link_file must succeed");

    assert_eq!(profile.hub_id, hub_id);
    assert!(profile.device_id.is_some());
    assert_eq!(store.load(), Some(profile));
    assert!(key_store.load(&hub_id).is_ok());
    assert!(
        !link_file.exists(),
        "one-time link file must be removed after successful pairing"
    );
}
