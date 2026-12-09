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
}

struct Responder {
    addr: std::net::SocketAddr,
    /// Every `ClientFrame` the hub got, across connections.
    seen: Arc<Mutex<Vec<ClientFrame>>>,
    connections: Arc<Mutex<usize>>,
}

async fn responder(hub_kp: StaticKeypair, device_pub: String, scripts: Vec<Script>) -> Responder {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let connections = Arc::new(Mutex::new(0));
    let hub_id = derive_hub_id(hub_kp.public_key());
    // One in-memory hub across connections, like a real hub that keeps its state.
    let fake = Arc::new(Mutex::new({
        let mut f = FakeHub::demo();
        f.hub_id = hub_id;
        f.register_device_key(DeviceId::from(DEVICE), device_pub.clone());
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
                    Script::Serve { .. } => {
                        if let ClientFrame::Auth(ref proof) = frame
                            && let Some(ref ch) = last_challenge
                        {
                            // The proof must bind to *this* session's handshake hash.
                            verify_auth_proof(&device_pub, chan.handshake_hash(), ch, proof)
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
                            .map(|f| serde_json::to_value(f).expect("ser"))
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
