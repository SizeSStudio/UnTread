//! Probe P4 end-to-end integration tests and loopback latency measurement:
//! client <-> `ut-relay` (ciphertext-only WebSocket) <-> hub using Noise NK, >64 KiB
//! fragmentation/reassembly (>1 MiB payload), replay rejection, and tampering rejection.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use ut_protocol::frame::{
    ChannelId, Envelope, EnvelopeKind, FrameError, MAX_ENVELOPE_BYTES, ReplayWindow, SecureChannel,
};
use ut_protocol::noise::{NoiseError, NoiseHandshake, StaticKeypair};
use ut_relay::{RelayConfig, RelayHandle, RelayServer};

type ClientWs = WebSocketStream<TcpStream>;

async fn start_test_relay() -> RelayHandle {
    let config = RelayConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        ..RelayConfig::default()
    };
    RelayServer::bind(config)
        .await
        .expect("bind loopback relay")
        .spawn()
}

async fn connect_ws(addr: SocketAddr, url: &str) -> Result<ClientWs, WsError> {
    let tcp = TcpStream::connect(addr).await.expect("tcp connect");
    tcp.set_nodelay(true).expect("tcp nodelay");
    let mut cfg = WebSocketConfig::default();
    cfg.max_message_size = Some(MAX_ENVELOPE_BYTES);
    cfg.max_frame_size = Some(MAX_ENVELOPE_BYTES);
    let (ws, _resp) = tokio_tungstenite::client_async_with_config(url, tcp, Some(cfg)).await?;
    Ok(ws)
}

async fn send_envelope(ws: &mut ClientWs, env: &Envelope) {
    let wire = env.encode().expect("encode envelope");
    ws.send(Message::Binary(wire.into()))
        .await
        .expect("send binary envelope");
}

async fn recv_envelope(ws: &mut ClientWs) -> Envelope {
    loop {
        let msg = ws
            .next()
            .await
            .expect("ws stream open")
            .expect("ws frame ok");
        match msg {
            Message::Binary(bytes) => return Envelope::decode(&bytes).expect("decode envelope"),
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
            other => panic!("unexpected ws message: {other:?}"),
        }
    }
}

async fn send_secure_message(ws: &mut ClientWs, chan: &mut SecureChannel, plaintext: &[u8]) {
    let envelopes = chan.seal_message(plaintext).expect("seal message");
    for env in &envelopes {
        send_envelope(ws, env).await;
    }
}

async fn recv_secure_message(ws: &mut ClientWs, chan: &mut SecureChannel) -> Vec<u8> {
    loop {
        let env = recv_envelope(ws).await;
        if let Some(msg) = chan.open_envelope(&env).expect("open envelope") {
            return msg;
        }
    }
}

async fn handshake_over_relay(
    relay: &RelayHandle,
    channel_id: ChannelId,
    hub_kp: &StaticKeypair,
    replay_window_size: u64,
) -> (ClientWs, SecureChannel, ClientWs, SecureChannel) {
    let url = relay.ws_url(channel_id);
    let addr = relay.local_addr();

    // Hub connects first (responder), client connects second (initiator knowing only hub's pubkey).
    let (hub_ws_res, client_ws_res) = tokio::join!(connect_ws(addr, &url), connect_ws(addr, &url));
    let mut hub_ws = hub_ws_res.expect("hub connect");
    let mut client_ws = client_ws_res.expect("client connect");

    let mut client_hs = NoiseHandshake::new_initiator(hub_kp.public_key()).expect("initiator hs");
    let mut hub_hs = NoiseHandshake::new_responder(hub_kp).expect("responder hs");

    // Step 0: client -> relay -> hub (Noise NK message 1: -> e, es).
    let m1 = client_hs.write_message(b"ut-client-hello").expect("m1");
    let env1 = Envelope::new(EnvelopeKind::Handshake, channel_id, 0, m1).expect("env1");
    send_envelope(&mut client_ws, &env1).await;

    let recv1 = recv_envelope(&mut hub_ws).await;
    assert_eq!(recv1.kind, EnvelopeKind::Handshake);
    assert_eq!(recv1.channel_id, channel_id);
    assert_eq!(recv1.seq, 0);
    let p1 = hub_hs.read_message(&recv1.payload).expect("hub read m1");
    assert_eq!(p1, b"ut-client-hello");

    // Step 1: hub -> relay -> client (Noise NK message 2: <- e, ee).
    let m2 = hub_hs.write_message(b"ut-hub-hello").expect("m2");
    let env2 = Envelope::new(EnvelopeKind::Handshake, channel_id, 1, m2).expect("env2");
    send_envelope(&mut hub_ws, &env2).await;

    let recv2 = recv_envelope(&mut client_ws).await;
    assert_eq!(recv2.kind, EnvelopeKind::Handshake);
    assert_eq!(recv2.channel_id, channel_id);
    assert_eq!(recv2.seq, 1);
    let p2 = client_hs
        .read_message(&recv2.payload)
        .expect("client read m2");
    assert_eq!(p2, b"ut-hub-hello");

    let client_tx = client_hs.into_transport().expect("client transport");
    let hub_tx = hub_hs.into_transport().expect("hub transport");
    assert_eq!(client_tx.handshake_hash(), hub_tx.handshake_hash());

    let client_chan = SecureChannel::with_replay_window(
        channel_id,
        client_tx,
        ReplayWindow::new(replay_window_size).expect("client window"),
    );
    let hub_chan = SecureChannel::with_replay_window(
        channel_id,
        hub_tx,
        ReplayWindow::new(replay_window_size).expect("hub window"),
    );

    (client_ws, client_chan, hub_ws, hub_chan)
}

#[tokio::test]
async fn handshake_and_bidirectional_messages_including_over_1mib() {
    let relay = start_test_relay().await;
    let hub_kp = StaticKeypair::generate().expect("keygen");
    let channel_id = ChannelId::random().expect("channel id");

    let (mut client_ws, mut client_chan, mut hub_ws, mut hub_chan) =
        handshake_over_relay(&relay, channel_id, &hub_kp, 1024).await;

    // Bidirectional small messages.
    send_secure_message(&mut client_ws, &mut client_chan, b"hello hub via relay").await;
    let got_hub = recv_secure_message(&mut hub_ws, &mut hub_chan).await;
    assert_eq!(got_hub, b"hello hub via relay");

    send_secure_message(&mut hub_ws, &mut hub_chan, b"hello client via relay").await;
    let got_client = recv_secure_message(&mut client_ws, &mut client_chan).await;
    assert_eq!(got_client, b"hello client via relay");

    // > 1 MiB fragmented message (1 MiB + 4 KiB = 1_052_672 bytes) client -> relay -> hub -> relay -> client.
    let big_payload: Vec<u8> = (0..(1024 * 1024 + 4096))
        .map(|i| ((i * 73 + 19) % 256) as u8)
        .collect();
    let sealed_big = client_chan.seal_message(&big_payload).expect("seal >1MiB");
    assert!(
        sealed_big.len() >= 17,
        "expected >1 MiB payload to span at least 17 fragments, got {}",
        sealed_big.len()
    );

    // Send concurrently while hub receives so loopback TCP buffers never stall.
    let send_task = tokio::spawn(async move {
        for env in &sealed_big {
            send_envelope(&mut client_ws, env).await;
        }
        client_ws
    });
    let received_by_hub = recv_secure_message(&mut hub_ws, &mut hub_chan).await;
    let mut client_ws = send_task.await.expect("send task");
    assert_eq!(received_by_hub, big_payload);

    // Hub echoes the > 1 MiB message back to client.
    let echo_sealed = hub_chan
        .seal_message(&received_by_hub)
        .expect("hub seal >1MiB");
    let hub_send_task = tokio::spawn(async move {
        for env in &echo_sealed {
            send_envelope(&mut hub_ws, env).await;
        }
        hub_ws
    });
    let received_by_client = recv_secure_message(&mut client_ws, &mut client_chan).await;
    let mut hub_ws = hub_send_task.await.expect("hub send task");
    assert_eq!(received_by_client, big_payload);

    let _ = client_ws.close(None).await;
    let _ = hub_ws.close(None).await;
    relay.shutdown().await;
}

#[tokio::test]
async fn replay_duplicate_and_too_old_are_rejected_over_relay() {
    let relay = start_test_relay().await;
    let hub_kp = StaticKeypair::generate().expect("keygen");
    let channel_id = ChannelId::random().expect("channel id");

    // Small 64-entry replay window to exercise both duplicate and too-old rejection cleanly.
    let (mut client_ws, mut client_chan, mut hub_ws, mut hub_chan) =
        handshake_over_relay(&relay, channel_id, &hub_kp, 64).await;

    // Frame seq = 0 arrives legitimately.
    let first_envs = client_chan.seal_message(b"msg-0").expect("seal 0");
    assert_eq!(first_envs.len(), 1);
    assert_eq!(first_envs[0].seq, 0);
    send_envelope(&mut client_ws, &first_envs[0]).await;
    let env0 = recv_envelope(&mut hub_ws).await;
    assert_eq!(
        hub_chan.open_envelope(&env0).expect("accept 0"),
        Some(b"msg-0".to_vec())
    );

    // Replay exact wire frame seq = 0 through the relay -> hub must reject as duplicate.
    send_envelope(&mut client_ws, &first_envs[0]).await;
    let replayed = recv_envelope(&mut hub_ws).await;
    assert!(matches!(
        hub_chan.open_envelope(&replayed),
        Err(FrameError::ReplayDuplicate { seq: 0 })
    ));

    // Advance window by 70 legitimate messages (seq 1..=70); save seq = 2 for stale replay test.
    let mut saved_old: Option<Envelope> = None;
    for i in 1..=70u32 {
        let body = format!("msg-{i}");
        let envs = client_chan.seal_message(body.as_bytes()).expect("seal");
        if i == 2 {
            saved_old = Some(envs[0].clone());
        }
        send_envelope(&mut client_ws, &envs[0]).await;
        let received = recv_envelope(&mut hub_ws).await;
        let pt = hub_chan.open_envelope(&received).expect("accept advancing");
        assert_eq!(pt, Some(body.into_bytes()));
    }

    // Re-inject seq = 2 after highest = 70 (window floor = 70 - 64 + 1 = 7) -> ReplayTooOld.
    let stale = saved_old.expect("saved seq 2");
    send_envelope(&mut client_ws, &stale).await;
    let stale_recv = recv_envelope(&mut hub_ws).await;
    assert!(matches!(
        hub_chan.open_envelope(&stale_recv),
        Err(FrameError::ReplayTooOld {
            seq: 2,
            min_accepted: 7
        })
    ));

    // Legitimate next message (seq = 71) still succeeds.
    send_secure_message(&mut client_ws, &mut client_chan, b"still-alive").await;
    assert_eq!(
        recv_secure_message(&mut hub_ws, &mut hub_chan).await,
        b"still-alive"
    );

    let _ = client_ws.close(None).await;
    let _ = hub_ws.close(None).await;
    relay.shutdown().await;
}

#[tokio::test]
async fn tampering_and_wrong_keys_are_rejected_over_relay() {
    let relay = start_test_relay().await;
    let hub_kp = StaticKeypair::generate().expect("keygen");
    let channel_id = ChannelId::random().expect("channel id");

    let (mut client_ws, mut client_chan, mut hub_ws, mut hub_chan) =
        handshake_over_relay(&relay, channel_id, &hub_kp, 64).await;

    // 1. Bit-flipped ciphertext must fail AEAD authentication.
    let valid_envs = client_chan.seal_message(b"authentic").expect("seal");
    let mut tampered_ct = valid_envs[0].clone();
    tampered_ct.payload[0] ^= 0x01;
    send_envelope(&mut client_ws, &tampered_ct).await;
    let rx_tampered = recv_envelope(&mut hub_ws).await;
    assert!(matches!(
        hub_chan.open_envelope(&rx_tampered),
        Err(FrameError::Noise(NoiseError::DecryptionFailed))
    ));

    // 2. Tampered sequence number in envelope header must fail AEAD and must NOT advance window.
    let mut tampered_seq = valid_envs[0].clone();
    tampered_seq.seq = 5000;
    send_envelope(&mut client_ws, &tampered_seq).await;
    let rx_bad_seq = recv_envelope(&mut hub_ws).await;
    assert!(matches!(
        hub_chan.open_envelope(&rx_bad_seq),
        Err(FrameError::Noise(NoiseError::DecryptionFailed))
    ));

    // Original untampered frame seq = 0 still succeeds because neither tampered frame poisoned state.
    send_envelope(&mut client_ws, &valid_envs[0]).await;
    let rx_valid = recv_envelope(&mut hub_ws).await;
    assert_eq!(
        hub_chan.open_envelope(&rx_valid).expect("original valid"),
        Some(b"authentic".to_vec())
    );

    // 3. Envelope claiming a different channel_id causes the relay itself to terminate the pair.
    let wrong_cid = ChannelId::random().expect("wrong cid");
    let spoofed =
        Envelope::new(EnvelopeKind::Transport, wrong_cid, 99, vec![0u8; 32]).expect("spoofed");
    send_envelope(&mut client_ws, &spoofed).await;
    let hub_next = tokio::time::timeout(Duration::from_secs(2), hub_ws.next())
        .await
        .expect("hub should see relay close promptly");
    match hub_next {
        None | Some(Ok(Message::Close(_))) | Some(Err(_)) => {}
        Some(Ok(other)) => panic!("relay forwarded spoofed channel frame: {other:?}"),
    }

    // 4. Initiator with wrong responder public key (bad QR anchor) fails Noise NK handshake.
    let wrong_kp = StaticKeypair::generate().expect("wrong keygen");
    let cid2 = ChannelId::random().expect("cid2");
    let url2 = relay.ws_url(cid2);
    let addr = relay.local_addr();
    let (h2, c2) = tokio::join!(connect_ws(addr, &url2), connect_ws(addr, &url2));
    let mut h2 = h2.expect("h2");
    let mut c2 = c2.expect("c2");

    let mut bad_client_hs =
        NoiseHandshake::new_initiator(wrong_kp.public_key()).expect("bad initiator");
    let mut real_hub_hs = NoiseHandshake::new_responder(&hub_kp).expect("real responder");
    let m1 = bad_client_hs.write_message(b"probe").expect("m1");
    send_envelope(
        &mut c2,
        &Envelope::new(EnvelopeKind::Handshake, cid2, 0, m1).expect("env"),
    )
    .await;
    let rx = recv_envelope(&mut h2).await;
    assert!(matches!(
        real_hub_hs.read_message(&rx.payload),
        Err(NoiseError::DecryptionFailed)
    ));

    let _ = h2.close(None).await;
    let _ = c2.close(None).await;
    relay.shutdown().await;
}

#[tokio::test]
async fn relay_enforces_two_peer_pairing_and_cleans_up_slots() {
    let relay = start_test_relay().await;
    let cid = ChannelId::random().expect("cid");
    let url = relay.ws_url(cid);
    let addr = relay.local_addr();

    // Invalid path returns HTTP 404.
    let bad_url = format!("ws://{addr}/v1/channel/not-a-valid-hex-id");
    let err = connect_ws(addr, &bad_url)
        .await
        .expect_err("invalid path rejected");
    assert!(matches!(
        err,
        WsError::Http(resp) if resp.status() == StatusCode::NOT_FOUND
    ));

    // Pair two peers on `cid`.
    let (a, b) = tokio::join!(connect_ws(addr, &url), connect_ws(addr, &url));
    let mut ws_a = a.expect("peer a");
    let mut ws_b = b.expect("peer b");

    // Allow pairing task to mark slot Paired, then assert a 3rd peer gets 409 Conflict.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(relay.active_channels(), 1);

    let err3 = connect_ws(addr, &url)
        .await
        .expect_err("third peer rejected");
    assert!(matches!(
        err3,
        WsError::Http(resp) if resp.status() == StatusCode::CONFLICT
    ));

    let _ = ws_a.close(None).await;
    let _ = ws_b.close(None).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(relay.active_channels(), 0);

    relay.shutdown().await;
}

#[tokio::test]
async fn probe_p4_latency_metrics() {
    let relay = start_test_relay().await;
    let hub_kp = StaticKeypair::generate().expect("keygen");

    // 1. Measure Noise NK handshake over loopback WebSocket relay (warmup + 50 iterations).
    const HS_WARMUP: usize = 5;
    const HS_ITERS: usize = 50;
    let mut hs_samples_us = Vec::with_capacity(HS_ITERS);

    for i in 0..(HS_WARMUP + HS_ITERS) {
        let cid = ChannelId::random().expect("cid");
        let url = relay.ws_url(cid);
        let addr = relay.local_addr();
        let (h_res, c_res) = tokio::join!(connect_ws(addr, &url), connect_ws(addr, &url));
        let mut hub_ws = h_res.expect("hub ws");
        let mut client_ws = c_res.expect("client ws");

        let start = Instant::now();
        let mut client_hs = NoiseHandshake::new_initiator(hub_kp.public_key()).expect("init");
        let mut hub_hs = NoiseHandshake::new_responder(&hub_kp).expect("resp");

        let m1 = client_hs.write_message(&[]).expect("m1");
        send_envelope(
            &mut client_ws,
            &Envelope::new(EnvelopeKind::Handshake, cid, 0, m1).expect("e1"),
        )
        .await;
        let rx1 = recv_envelope(&mut hub_ws).await;
        hub_hs.read_message(&rx1.payload).expect("hub read m1");

        let m2 = hub_hs.write_message(&[]).expect("m2");
        send_envelope(
            &mut hub_ws,
            &Envelope::new(EnvelopeKind::Handshake, cid, 1, m2).expect("e2"),
        )
        .await;
        let rx2 = recv_envelope(&mut client_ws).await;
        client_hs
            .read_message(&rx2.payload)
            .expect("client read m2");

        let _c_tx = client_hs.into_transport().expect("client tx");
        let _h_tx = hub_hs.into_transport().expect("hub tx");
        let elapsed_us = start.elapsed().as_micros() as u64;

        if i >= HS_WARMUP {
            hs_samples_us.push(elapsed_us);
        }

        let _ = client_ws.close(None).await;
        let _ = hub_ws.close(None).await;
    }

    hs_samples_us.sort_unstable();
    let hs_p50_us = hs_samples_us[HS_ITERS / 2];
    let hs_p95_us = hs_samples_us[(HS_ITERS * 95) / 100];
    let hs_mean_us = hs_samples_us.iter().sum::<u64>() / HS_ITERS as u64;

    // 2. Measure 1 MiB round-trip latency (client -> relay -> hub -> relay -> client).
    const ONE_MIB: usize = 1024 * 1024;
    const RT_WARMUP: usize = 2;
    const RT_ITERS: usize = 20;
    let payload: Vec<u8> = (0..ONE_MIB).map(|i| (i % 251) as u8).collect();

    let cid = ChannelId::random().expect("cid");
    let (mut client_ws, mut client_chan, mut hub_ws, mut hub_chan) =
        handshake_over_relay(&relay, cid, &hub_kp, 4096).await;

    // Spawn hub echo loop for RT_WARMUP + RT_ITERS messages.
    let hub_task = tokio::spawn(async move {
        for _ in 0..(RT_WARMUP + RT_ITERS) {
            let msg = recv_secure_message(&mut hub_ws, &mut hub_chan).await;
            send_secure_message(&mut hub_ws, &mut hub_chan, &msg).await;
        }
        let _ = hub_ws.close(None).await;
    });

    let mut rt_samples_us = Vec::with_capacity(RT_ITERS);
    for i in 0..(RT_WARMUP + RT_ITERS) {
        let start = Instant::now();
        send_secure_message(&mut client_ws, &mut client_chan, &payload).await;
        let echoed = recv_secure_message(&mut client_ws, &mut client_chan).await;
        let elapsed_us = start.elapsed().as_micros() as u64;
        assert_eq!(echoed.len(), ONE_MIB);
        assert_eq!(echoed[0], payload[0]);
        assert_eq!(echoed[ONE_MIB - 1], payload[ONE_MIB - 1]);
        if i >= RT_WARMUP {
            rt_samples_us.push(elapsed_us);
        }
    }

    let _ = client_ws.close(None).await;
    hub_task.await.expect("hub echo task");

    rt_samples_us.sort_unstable();
    let rt_p50_us = rt_samples_us[RT_ITERS / 2];
    let rt_p95_us = rt_samples_us[(RT_ITERS * 95) / 100];
    let rt_mean_us = rt_samples_us.iter().sum::<u64>() / RT_ITERS as u64;

    println!(
        "P4_METRICS handshake_us(n={HS_ITERS}): p50={hs_p50_us} p95={hs_p95_us} mean={hs_mean_us} ({:.2} ms p50)",
        hs_p50_us as f64 / 1000.0
    );
    println!(
        "P4_METRICS rtt_1mib_us(n={RT_ITERS}): p50={rt_p50_us} p95={rt_p95_us} mean={rt_mean_us} ({:.2} ms p50)",
        rt_p50_us as f64 / 1000.0
    );

    relay.shutdown().await;
}
