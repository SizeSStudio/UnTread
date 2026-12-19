//! Loopback Noise NK + Ed25519 AuthProof + `/api/v1` FakeHub end-to-end integration test.
//!
//! Runs 100% locally on an ephemeral `127.0.0.1:0` listener — never touches any live VPS or Mac hub.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;
use ut_client::HubProfileKind;
use ut_client::connection::{
    ConnectionEvent, ConnectionMachine, ConnectionState, HubEndpoint, HubProfile,
};
use ut_client::fake_hub::{DEMO_HUB_ID, FakeHub};
use ut_client::keystore::{DeviceKeyStore, verify_auth_proof};
use ut_client::platform::KeystoreBackend;
use ut_client::session::default_desktop_version;
use ut_client::store::ClientStore;
use ut_client::transport::{NoiseWsTransport, TransportError, TransportTimeouts};
use ut_protocol::api::types::{DeviceId, HandshakeRefusal, HubId, LaneId, RefusalReason};
use ut_protocol::api::{ClientFrame, Command, HubFrame};
use ut_protocol::frame::{ChannelId, Envelope, EnvelopeKind, SecureChannel};
use ut_protocol::noise::{NoiseHandshake, StaticKeypair};

async fn spawn_noise_fake_hub(
    hub_kp: StaticKeypair,
    channel_id: ChannelId,
    expected_device_pub_b64: String,
    mut fake_hub: FakeHub,
) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");

    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let mut ws = accept_async(stream).await.expect("ws accept");

        // Complete Noise NK responder handshake.
        let mut hs = NoiseHandshake::new_responder(&hub_kp).expect("responder");
        let m1_bytes = match ws.next().await {
            Some(Ok(Message::Binary(b))) => b,
            _ => return,
        };
        let env1 = Envelope::decode(&m1_bytes).expect("decode m1");
        assert_eq!(env1.kind, EnvelopeKind::Handshake);
        assert_eq!(env1.channel_id, channel_id);
        let _ = hs.read_message(&env1.payload).expect("read m1");
        let m2 = hs.write_message(&[]).expect("write m2");
        let env2 = Envelope::new(EnvelopeKind::Handshake, channel_id, 1, m2).expect("env2");
        ws.send(Message::Binary(env2.encode().expect("enc").into()))
            .await
            .expect("send m2");

        let mut chan = SecureChannel::new(channel_id, hs.into_transport().expect("transport"));
        // Bind FakeHub's built-in Ed25519 verifier to the live Noise handshake hash & client key.
        fake_hub.set_handshake_hash(*chan.handshake_hash());
        fake_hub.register_device_key(
            DeviceId::from("dev-desktop-main"),
            expected_device_pub_b64.clone(),
        );
        let mut last_challenge = None;

        while let Some(Ok(msg)) = ws.next().await {
            let Message::Binary(bytes) = msg else {
                continue;
            };
            let env = Envelope::decode(&bytes).expect("decode env");
            let Some(pt) = chan.open_envelope(&env).expect("open env") else {
                continue;
            };
            let client_frame: ClientFrame = serde_json::from_slice(&pt).expect("client frame");

            // Verify Ed25519 AuthProof cryptographically against the live Noise handshake hash.
            if let ClientFrame::Auth(ref proof) = client_frame
                && let Some(ref ch) = last_challenge
            {
                verify_auth_proof(&expected_device_pub_b64, chan.handshake_hash(), ch, proof)
                    .expect("Ed25519 AuthProof must verify against Noise handshake hash");
            }

            let responses = fake_hub.handle_frame(client_frame);
            for resp in responses {
                if let HubFrame::Challenge(ref ch) = resp {
                    last_challenge = Some(ch.clone());
                }
                let out_pt = serde_json::to_vec(&resp).expect("ser resp");
                for out_env in chan.seal_message(&out_pt).expect("seal") {
                    ws.send(Message::Binary(out_env.encode().expect("enc").into()))
                        .await
                        .expect("send resp");
                }
            }
        }
    });

    addr
}

#[tokio::test]
async fn noise_nk_handshake_ed25519_auth_bootstrap_and_write_roundtrip() {
    let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("keystore");
    let hub_id = HubId::from(DEMO_HUB_ID);
    let device_kp = key_store.generate_and_store(&hub_id).expect("gen key");
    let hub_kp = StaticKeypair::generate().expect("hub key");
    let channel_id = ChannelId::random().expect("cid");

    let addr = spawn_noise_fake_hub(
        hub_kp.clone(),
        channel_id,
        device_kp.public_key_base64(),
        FakeHub::demo(),
    )
    .await;

    let endpoint = HubEndpoint::Relay {
        url: format!("ws://{addr}/v1/channel/{channel_id}"),
        hub_static_pub: *hub_kp.public_key(),
    };
    let mut transport = NoiseWsTransport::connect_noise(&endpoint, channel_id)
        .await
        .expect("connect noise");
    assert!(transport.is_alive());

    let profile = HubProfile {
        hub_id: hub_id.clone(),
        label: "回环 Noise 假主".to_owned(),
        kind: HubProfileKind::LocalSelfHosted,
        endpoint,
        device_id: Some(DeviceId::from("dev-desktop-main")),
    };
    let mut sm = ConnectionMachine::new(profile, default_desktop_version(), None);
    let mut store = ClientStore::new(hub_id.clone());

    for frame in sm.begin_connect().expect("begin") {
        transport.send_frame(&frame).await.expect("send hello");
    }

    // Drive Hello -> Challenge -> Ed25519 Auth -> Welcome -> Bootstrap -> Subscribe -> Beat.
    let mut bootstrapped = false;
    while !bootstrapped {
        let incoming = transport.recv_frame().await.expect("recv");
        let h_hash = *transport.handshake_hash();
        let step = sm
            .on_hub_frame(incoming, |ch| {
                device_kp
                    .sign_challenge(DeviceId::from("dev-desktop-main"), &h_hash, ch)
                    .map_err(|e| e.to_string())
            })
            .expect("sm step");
        for ev in step.events {
            if let ConnectionEvent::Bootstrapped(boot) = ev {
                store.apply_bootstrap(*boot).expect("bootstrap matches hub");
                bootstrapped = true;
            }
        }
        for out in step.outgoing {
            transport.send_frame(&out).await.expect("send out");
        }
    }

    assert!(sm.state().is_connected());
    assert_eq!(store.projects.len(), 2);
    assert_eq!(store.waiting_count(), 5);

    // Send a write over the Noise NK tunnel and receive its ack.
    let req_id = sm.alloc_request_id();
    transport
        .send_frame(&ClientFrame::Write {
            id: req_id,
            client_op_id: ut_protocol::api::types::ClientOpId::from("op-noise-1"),
            command: Command::ThreadSend {
                lane: LaneId::from("console:main"),
                text: "经 Noise NK 加密通道发送".to_owned(),
                attachments: Vec::new(),
                mode: None,
            },
        })
        .await
        .expect("send write");

    // Receive Beat + Reply + Durable frames until we see our Reply.
    loop {
        let f = transport.recv_frame().await.expect("recv write reply");
        if let HubFrame::Reply { id, .. } = f
            && id == req_id
        {
            break;
        }
    }
    transport.close().await;
}

#[tokio::test]
async fn noise_nk_wrong_hub_is_refused_without_signing_or_fallback_g5() {
    let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("keystore");
    let expected_hub = HubId::from("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee");
    let device_kp = key_store
        .generate_and_store(&expected_hub)
        .expect("gen key");
    let hub_kp = StaticKeypair::generate().expect("hub key");
    let channel_id = ChannelId::random().expect("cid");

    // Server actually hosts `DEMO_HUB_ID`, NOT `expected_hub`!
    let addr = spawn_noise_fake_hub(
        hub_kp.clone(),
        channel_id,
        device_kp.public_key_base64(),
        FakeHub::demo(),
    )
    .await;

    let endpoint = HubEndpoint::Relay {
        url: format!("ws://{addr}/v1/channel/{channel_id}"),
        hub_static_pub: *hub_kp.public_key(),
    };
    let mut transport = NoiseWsTransport::connect_noise(&endpoint, channel_id)
        .await
        .expect("connect noise");

    let profile = HubProfile {
        hub_id: expected_hub,
        label: "错误主测试".to_owned(),
        kind: HubProfileKind::RemoteCloud,
        endpoint,
        device_id: Some(DeviceId::from("dev-desktop-main")),
    };
    let mut sm = ConnectionMachine::new(profile, default_desktop_version(), None);
    for frame in sm.begin_connect().expect("begin") {
        transport.send_frame(&frame).await.expect("send hello");
    }

    let incoming = transport.recv_frame().await.expect("recv refusal");
    let step = sm
        .on_hub_frame(incoming, |_| panic!("must never sign for wrong hub"))
        .expect("step");
    assert!(step.should_close);
    assert!(matches!(
        sm.state(),
        ConnectionState::Refused(HandshakeRefusal {
            reason: RefusalReason::WrongHub { hub_id },
            ..
        }) if hub_id.0 == DEMO_HUB_ID
    ));
    transport.close().await;
}

#[tokio::test]
async fn noise_transport_enforces_handshake_and_beat_timeouts() {
    // 1. Handshake timeout when server accepts WS but never sends Noise M2.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let _stall_task = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let mut ws = accept_async(stream).await.expect("accept");
            let _ = ws.next().await; // read M1, never respond
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    let hub_kp = StaticKeypair::generate().expect("hub key");
    let channel_id = ChannelId::random().expect("cid");
    let endpoint = HubEndpoint::Relay {
        url: format!("ws://{addr}/v1/channel/{channel_id}"),
        hub_static_pub: *hub_kp.public_key(),
    };
    let err = NoiseWsTransport::connect_noise_with_timeouts(
        &endpoint,
        channel_id,
        TransportTimeouts {
            connect: Duration::from_secs(2),
            handshake: Duration::from_millis(120),
            beat: Duration::from_millis(120),
        },
    )
    .await
    .err()
    .expect("must time out during stalled handshake");
    assert!(matches!(err, TransportError::HandshakeTimeout(_)));

    // 2. Beat liveness timeout when server completes handshake then stops sending frames/Beats.
    let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("keystore");
    let hub_id = HubId::from(DEMO_HUB_ID);
    let device_kp = key_store.generate_and_store(&hub_id).expect("gen key");
    let hub_kp2 = StaticKeypair::generate().expect("hub key 2");
    let cid2 = ChannelId::random().expect("cid 2");
    let addr2 = spawn_noise_fake_hub(
        hub_kp2.clone(),
        cid2,
        device_kp.public_key_base64(),
        FakeHub::demo(),
    )
    .await;
    let endpoint2 = HubEndpoint::Relay {
        url: format!("ws://{addr2}/v1/channel/{cid2}"),
        hub_static_pub: *hub_kp2.public_key(),
    };
    let mut transport = NoiseWsTransport::connect_noise_with_timeouts(
        &endpoint2,
        cid2,
        TransportTimeouts {
            connect: Duration::from_secs(2),
            handshake: Duration::from_secs(2),
            beat: Duration::from_millis(120),
        },
    )
    .await
    .expect("connect");
    let beat_err = transport.recv_frame().await.expect_err("beat timeout");
    assert!(matches!(beat_err, TransportError::BeatTimeout(_)));
    assert!(!transport.is_alive());
    transport.close().await;
}
