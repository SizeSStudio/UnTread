//! `ut-relay` end to end over loopback: fake hubs and fake peers (devices, nodes) speaking Noise NK.
//! Covers per-session routing across hubs, G5 `hub_id` binding, peer resume, hub link grace,
//! ciphertext-only forwarding (tap capture), replay/tamper rejection, and the configurable limits.

mod common;

use std::time::{Duration, Instant};

use common::*;
use futures_util::SinkExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use ut_protocol::frame::{ChannelId, Envelope, EnvelopeKind, FrameError};
use ut_protocol::noise::{NoiseError, NoiseHandshake};
use ut_protocol::relay_deploy::close;
use ut_protocol::relay_deploy::link::LinkTag;
use ut_relay::Limits;

fn http_status(err: WsError) -> StatusCode {
    match err {
        WsError::Http(resp) => resp.status(),
        other => panic!("expected an HTTP refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn sessions_route_per_channel_across_hubs_devices_and_nodes() {
    let (a, b) = (FakeHub::new("token-a"), FakeHub::new("token-b"));
    let relay = start_relay(&[&a, &b], test_limits()).await;
    let addr = relay.local_addr();
    let mut hub_a = connect_hub(addr, &a.id.0, &a.token).await.expect("hub a");
    let mut hub_b = connect_hub(addr, &b.id.0, &b.token).await.expect("hub b");

    // Two devices and a node on hub A, one device on hub B: each its own channel and Noise session.
    let mut sessions = Vec::new();
    for (hub, label) in [
        (&a, "desktop"),
        (&a, "android"),
        (&a, "node-mac"),
        (&b, "desktop-b"),
    ] {
        let hub_ws = if hub.id == a.id {
            &mut hub_a
        } else {
            &mut hub_b
        };
        let cid = ChannelId::random().expect("cid");
        let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
        let (pc, hc) = handshake(hub_ws, &hub.kp, &mut ws, cid).await;
        sessions.push((hub.id.clone(), label, ws, pc, hc));
    }
    assert_eq!(relay.stats().sessions, 4);

    for (hub_id, label, ws, pc, hc) in &mut sessions {
        let hub_ws = if *hub_id == a.id {
            &mut hub_a
        } else {
            &mut hub_b
        };
        let up = format!("from {label}");
        peer_send_msg(ws, pc, up.as_bytes()).await;
        assert_eq!(hub_recv_msg(hub_ws, hc).await, up.as_bytes());
        let down = format!("to {label}");
        hub_send_msg(hub_ws, hc, down.as_bytes()).await;
        assert_eq!(peer_recv_msg(ws, pc).await, down.as_bytes());
    }

    // Hub closes one session with an app code; that peer alone sees it.
    let (_, _, ws0, pc0, _) = &mut sessions[0];
    hub_send_close(&mut hub_a, pc0.channel_id(), 4001, "revoked").await;
    assert_eq!(expect_peer_closed(ws0).await, Some(4001));
    let (_, _, ws1, pc1, hc1) = &mut sessions[1];
    peer_send_msg(ws1, pc1, b"still here").await;
    assert_eq!(hub_recv_msg(&mut hub_a, hc1).await, b"still here");

    relay.shutdown().await;
}

#[tokio::test]
async fn hub_id_binding_never_routes_to_another_hub() {
    let (a, b) = (FakeHub::new("token-a"), FakeHub::new("token-b"));
    let unlisted = FakeHub::new("token-x");
    let relay = start_relay(&[&a, &b], test_limits()).await;
    let addr = relay.local_addr();
    let mut hub_a = connect_hub(addr, &a.id.0, &a.token).await.expect("hub a");

    // B is listed but offline, the third is not listed: both get 4404, never a fallback to A.
    for target in [&b.id, &unlisted.id] {
        let cid = ChannelId::random().expect("cid");
        let (mut ws, _) = connect_peer(addr, target, cid, None)
            .await
            .expect("upgrade");
        assert_eq!(expect_peer_closed(&mut ws).await, Some(close::HUB_OFFLINE));
    }

    // A peer that holds the wrong key for the hub it reached fails Noise NK on the hub side.
    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(addr, &a.id, cid, None).await.expect("peer");
    hub_expect(&mut hub_a, LinkTag::Open, cid).await;
    let mut wrong = NoiseHandshake::new_initiator(b.kp.public_key()).expect("ini");
    let m1 = wrong.write_message(b"probe").expect("m1");
    peer_send_env(
        &mut ws,
        &Envelope::new(EnvelopeKind::Handshake, cid, 0, m1).expect("env"),
    )
    .await;
    let body = hub_expect(&mut hub_a, LinkTag::Data, cid).await;
    let mut resp = NoiseHandshake::new_responder(&a.kp).expect("resp");
    assert!(matches!(
        resp.read_message(&Envelope::decode(&body).expect("env").payload),
        Err(NoiseError::DecryptionFailed)
    ));

    // Registration needs a listed hub_id and its token.
    assert_eq!(
        http_status(
            connect_hub(addr, &b.id.0, "token-a")
                .await
                .expect_err("wrong token")
        ),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        http_status(
            connect_hub(addr, &unlisted.id.0, &unlisted.token)
                .await
                .expect_err("unlisted")
        ),
        StatusCode::UNAUTHORIZED
    );
    relay.shutdown().await;
}

#[tokio::test]
async fn peer_reconnect_resumes_the_same_noise_session() {
    let hub = FakeHub::new("token");
    let relay = start_relay(
        &[&hub],
        Limits {
            resume_grace_s: 1,
            ..test_limits()
        },
    )
    .await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");
    let cid = ChannelId::random().expect("cid");
    let (mut ws, token) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    let (mut pc, mut hc) = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;
    peer_send_msg(&mut ws, &mut pc, b"before drop").await;
    assert_eq!(hub_recv_msg(&mut hub_ws, &mut hc).await, b"before drop");

    // Abrupt drop (no close frame): the hub hears Detached, the slot is held.
    drop(ws);
    hub_expect(&mut hub_ws, LinkTag::Detached, cid).await;
    assert_eq!(relay.stats().sessions_detached, 1);

    // Someone without the token can't take the held session.
    let wrong = "0".repeat(32);
    assert_eq!(
        http_status(
            connect_peer(addr, &hub.id, cid, Some(&wrong))
                .await
                .expect_err("hijack")
        ),
        StatusCode::CONFLICT
    );

    // Same token: same session, same Noise state, both directions keep working.
    let (mut ws, again) = connect_peer(addr, &hub.id, cid, Some(&token))
        .await
        .expect("resume");
    assert_eq!(again, token);
    hub_expect(&mut hub_ws, LinkTag::Resumed, cid).await;
    peer_send_msg(&mut ws, &mut pc, b"after resume").await;
    assert_eq!(hub_recv_msg(&mut hub_ws, &mut hc).await, b"after resume");
    hub_send_msg(&mut hub_ws, &mut hc, b"welcome back").await;
    assert_eq!(peer_recv_msg(&mut ws, &mut pc).await, b"welcome back");

    // A second live connection with the token takes over; the first is told it was replaced.
    let (ws2, _) = connect_peer(addr, &hub.id, cid, Some(&token))
        .await
        .expect("takeover");
    hub_expect(&mut hub_ws, LinkTag::Resumed, cid).await;
    assert_eq!(expect_peer_closed(&mut ws).await, Some(close::REPLACED));

    // Past the grace the session is gone: the hub gets Close, and resuming with the old token
    // gets 4411 (start over on a new channel), never a fresh session under the old channel id.
    drop(ws2);
    hub_expect(&mut hub_ws, LinkTag::Detached, cid).await;
    let body = hub_expect(&mut hub_ws, LinkTag::Close, cid).await;
    assert_eq!(u16::from_be_bytes([body[0], body[1]]), close::GOING_AWAY);
    let (mut ws3, echoed) = connect_peer(addr, &hub.id, cid, Some(&token))
        .await
        .expect("upgrade");
    assert_eq!(echoed, token);
    assert_eq!(
        expect_peer_closed(&mut ws3).await,
        Some(close::SESSION_GONE)
    );
    assert_eq!(relay.stats().sessions, 0, "no session was opened for it");

    // An explicit close ends the session at once, no grace.
    let cid2 = ChannelId::random().expect("cid");
    let (mut ws4, _) = connect_peer(addr, &hub.id, cid2, None).await.expect("peer");
    let _ = handshake(&mut hub_ws, &hub.kp, &mut ws4, cid2).await;
    ws4.close(None).await.expect("close");
    hub_expect(&mut hub_ws, LinkTag::Close, cid2).await;
    relay.shutdown().await;
}

#[tokio::test]
async fn hub_link_drop_holds_sessions_until_it_registers_again() {
    let hub = FakeHub::new("token");
    let relay = start_relay(
        &[&hub],
        Limits {
            hub_grace_s: 1,
            ..test_limits()
        },
    )
    .await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");
    let cid = ChannelId::random().expect("cid");
    let (mut ws, token) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    let (mut pc, mut hc) = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;

    drop(hub_ws);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(relay.stats().hubs_away, 1);

    // Sent while the hub is away: the relay pauses this peer instead of buffering or dropping.
    peer_send_msg(&mut ws, &mut pc, b"while hub away").await;

    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token)
        .await
        .expect("hub again");
    hub_expect(&mut hub_ws, LinkTag::Resumed, cid).await;
    assert_eq!(hub_recv_msg(&mut hub_ws, &mut hc).await, b"while hub away");
    hub_send_msg(&mut hub_ws, &mut hc, b"back").await;
    assert_eq!(peer_recv_msg(&mut ws, &mut pc).await, b"back");

    // A detached session is reported as Detached to a re-registered hub.
    drop(ws);
    hub_expect(&mut hub_ws, LinkTag::Detached, cid).await;
    let mut hub_ws2 = connect_hub(addr, &hub.id.0, &hub.token)
        .await
        .expect("replace");
    assert!(matches!(
        next_msg(&mut hub_ws).await,
        Got::Closed(Some(close::REPLACED))
    ));
    hub_expect(&mut hub_ws2, LinkTag::Detached, cid).await;
    let (mut ws, _) = connect_peer(addr, &hub.id, cid, Some(&token))
        .await
        .expect("resume");
    hub_expect(&mut hub_ws2, LinkTag::Resumed, cid).await;

    // Hub gone past its grace: peers get 4404 and the slot is freed.
    drop(hub_ws2);
    assert_eq!(expect_peer_closed(&mut ws).await, Some(close::HUB_OFFLINE));
    assert_eq!(relay.stats().hubs_away + relay.stats().hubs_online, 0);
    relay.shutdown().await;
}

#[tokio::test]
async fn relay_forwards_only_ciphertext() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let (peer_tap, peer_bytes) = tap_proxy(relay.local_addr()).await;
    let (hub_tap, hub_bytes) = tap_proxy(relay.local_addr()).await;

    let mut hub_ws = connect_hub(hub_tap, &hub.id.0, &hub.token)
        .await
        .expect("hub");
    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(peer_tap, &hub.id, cid, None)
        .await
        .expect("peer");
    let (mut pc, mut hc) = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;

    let marker = b"UT-PLAINTEXT-MARKER-6f1d";
    let mut big = Vec::new();
    while big.len() < 300 * 1024 {
        big.extend_from_slice(marker);
    }
    peer_send_msg(&mut ws, &mut pc, marker).await;
    assert_eq!(hub_recv_msg(&mut hub_ws, &mut hc).await, marker);
    hub_send_msg(&mut hub_ws, &mut hc, &big).await;
    assert_eq!(peer_recv_msg(&mut ws, &mut pc).await, big);
    tokio::time::sleep(Duration::from_millis(50)).await;

    for (side, bytes) in [("peer", &peer_bytes), ("hub", &hub_bytes)] {
        let bytes = bytes.lock().expect("cap");
        assert!(
            bytes.len() > big.len(),
            "{side} capture too small: {}",
            bytes.len()
        );
        assert!(
            !contains(&bytes, marker),
            "plaintext marker visible on the {side} link"
        );
        // Noise handshake payloads are encrypted too.
        assert!(!contains(&bytes, b"hello-from-peer") && !contains(&bytes, b"hello-from-hub"));
    }
    relay.shutdown().await;
}

#[tokio::test]
async fn replays_tampering_and_spoofed_channels_are_rejected() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");
    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    let (mut pc, mut hc) = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;

    let env = pc.seal_message(b"once").expect("seal").remove(0);
    peer_send_env(&mut ws, &env).await;
    peer_send_env(&mut ws, &env).await;
    let first = Envelope::decode(&hub_expect(&mut hub_ws, LinkTag::Data, cid).await).expect("e");
    assert_eq!(
        hc.open_envelope(&first).expect("open"),
        Some(b"once".to_vec())
    );
    let replay = Envelope::decode(&hub_expect(&mut hub_ws, LinkTag::Data, cid).await).expect("e");
    assert!(matches!(
        hc.open_envelope(&replay),
        Err(FrameError::ReplayDuplicate { .. })
    ));

    let mut tampered = pc.seal_message(b"intact").expect("seal").remove(0);
    tampered.payload[0] ^= 1;
    peer_send_env(&mut ws, &tampered).await;
    let got = Envelope::decode(&hub_expect(&mut hub_ws, LinkTag::Data, cid).await).expect("e");
    assert!(matches!(
        hc.open_envelope(&got),
        Err(FrameError::Noise(NoiseError::DecryptionFailed))
    ));

    // An envelope for another channel never leaves the relay; the session ends with 1002.
    let other = ChannelId::random().expect("cid");
    peer_send_env(
        &mut ws,
        &Envelope::new(EnvelopeKind::Transport, other, 9, vec![0; 32]).expect("e"),
    )
    .await;
    assert_eq!(expect_peer_closed(&mut ws).await, Some(close::PROTOCOL));
    let body = hub_expect(&mut hub_ws, LinkTag::Close, cid).await;
    assert_eq!(u16::from_be_bytes([body[0], body[1]]), close::PROTOCOL);

    // Text frames are refused.
    let cid2 = ChannelId::random().expect("cid");
    let (mut ws2, _) = connect_peer(addr, &hub.id, cid2, None).await.expect("peer");
    hub_expect(&mut hub_ws, LinkTag::Open, cid2).await;
    ws2.send(Message::text("hello")).await.expect("send");
    assert_eq!(expect_peer_closed(&mut ws2).await, Some(close::UNSUPPORTED));
    relay.shutdown().await;
}

#[tokio::test]
async fn over_1mib_messages_cross_in_64k_frames() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");
    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    let (mut pc, mut hc) = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;

    let payload: Vec<u8> = (0..(3 * 1024 * 1024 / 2))
        .map(|i| (i % 251) as u8)
        .collect();
    peer_send_msg(&mut ws, &mut pc, &payload).await;
    assert_eq!(hub_recv_msg(&mut hub_ws, &mut hc).await, payload);
    hub_send_msg(&mut hub_ws, &mut hc, &payload).await;
    assert_eq!(peer_recv_msg(&mut ws, &mut pc).await, payload);
    relay.shutdown().await;
}

#[tokio::test]
async fn limits_refuse_with_clear_codes() {
    let hub = FakeHub::new("token");
    let relay = start_relay(
        &[&hub],
        Limits {
            max_sessions_per_hub: 1,
            first_reply_ms: 200,
            ..test_limits()
        },
    )
    .await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");

    // Hub never answers the handshake: 4408 to the peer, Close to the hub, slot freed.
    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    hub_expect(&mut hub_ws, LinkTag::Open, cid).await;
    assert_eq!(
        expect_peer_closed(&mut ws).await,
        Some(close::FIRST_REPLY_TIMEOUT)
    );
    hub_expect(&mut hub_ws, LinkTag::Close, cid).await;

    // Per-hub session cap.
    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    let _ = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;
    let err = connect_peer(addr, &hub.id, ChannelId::random().expect("cid"), None)
        .await
        .expect_err("cap");
    assert_eq!(http_status(err), StatusCode::SERVICE_UNAVAILABLE);

    relay.shutdown().await;

    // Per-IP connection rate (real client addresses only, as nginx reports them).
    let relay = start_relay(
        &[&hub],
        Limits {
            conn_per_min: 2,
            ..Limits::default()
        },
    )
    .await;
    let addr = relay.local_addr();
    let from = Some("198.51.100.20");
    for _ in 0..2 {
        let cid = ChannelId::random().expect("cid");
        let _ = connect_peer_with(addr, &hub.id, cid, None, from, None).await;
    }
    let cid = ChannelId::random().expect("cid");
    let err = connect_peer_with(addr, &hub.id, cid, None, from, None)
        .await
        .expect_err("rate");
    assert_eq!(http_status(err), StatusCode::TOO_MANY_REQUESTS);
    // Another address has its own bucket; loopback without X-Real-IP (every local client at
    // once) is never rate-counted, like it is never banned.
    let cid = ChannelId::random().expect("cid");
    connect_peer_with(addr, &hub.id, cid, None, Some("198.51.100.21"), None)
        .await
        .expect("other address");
    for _ in 0..5 {
        let cid = ChannelId::random().expect("cid");
        connect_peer(addr, &hub.id, cid, None)
            .await
            .expect("loopback is not rate-limited");
    }
    relay.shutdown().await;
}

#[tokio::test]
async fn bad_paths_and_health() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let addr = relay.local_addr();
    let cid = ChannelId::random().expect("cid");
    let req = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(
        format!("ws://{addr}/v1/channel/{cid}"),
    )
    .expect("req");
    let tcp = TcpStream::connect(addr).await.expect("tcp");
    let err = tokio_tungstenite::client_async(req, tcp)
        .await
        .expect_err("404");
    assert_eq!(http_status(err), StatusCode::NOT_FOUND);
    // The all-zero channel is the link-wide id (`Synced`); no peer may use it.
    let zero = ChannelId::from_bytes([0; 16]);
    let err = connect_peer(addr, &hub.id, zero, None)
        .await
        .expect_err("zero channel");
    assert_eq!(http_status(err), StatusCode::NOT_FOUND);

    let mut tcp = TcpStream::connect(addr).await.expect("tcp");
    tcp.write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .expect("write");
    let mut out = String::new();
    tcp.read_to_string(&mut out).await.expect("read");
    assert!(
        out.starts_with("HTTP/1.1 200") && out.ends_with("ok\n"),
        "{out}"
    );
    relay.shutdown().await;
}

/// Probe numbers for `docs/tech/log.md`; run with
/// `cargo test -p ut-relay --release --test relay_e2e -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "latency probe; run on demand with --release"]
async fn probe_latency_metrics() {
    let hub = FakeHub::new("token");
    // Lift the per-session byte bucket: ~22 MiB of echo would otherwise measure the throttle, not the relay.
    let limits = Limits {
        session_bytes_per_s: u64::MAX / 4,
        session_burst_bytes: u64::MAX / 4,
        ..test_limits()
    };
    let relay = start_relay(&[&hub], limits).await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");

    let mut hs = Vec::new();
    for i in 0..55 {
        let cid = ChannelId::random().expect("cid");
        let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
        let t = Instant::now();
        let _ = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;
        if i >= 5 {
            hs.push(t.elapsed().as_micros() as u64);
        }
        ws.close(None).await.expect("close");
        hub_expect(&mut hub_ws, LinkTag::Close, cid).await;
    }

    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    let (mut pc, mut hc) = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;
    let payload: Vec<u8> = (0..1024 * 1024).map(|i| (i % 251) as u8).collect();
    let echo = tokio::spawn(async move {
        for _ in 0..22 {
            let m = hub_recv_msg(&mut hub_ws, &mut hc).await;
            hub_send_msg(&mut hub_ws, &mut hc, &m).await;
        }
    });
    let mut rtt = Vec::new();
    for i in 0..22 {
        let t = Instant::now();
        peer_send_msg(&mut ws, &mut pc, &payload).await;
        assert_eq!(peer_recv_msg(&mut ws, &mut pc).await.len(), payload.len());
        if i >= 2 {
            rtt.push(t.elapsed().as_micros() as u64);
        }
    }
    echo.await.expect("echo");
    hs.sort_unstable();
    rtt.sort_unstable();
    println!(
        "RELAY_METRICS handshake_us n={} p50={} p95={}",
        hs.len(),
        hs[hs.len() / 2],
        hs[hs.len() * 95 / 100]
    );
    println!(
        "RELAY_METRICS rtt_1mib_us n={} p50={} p95={}",
        rtt.len(),
        rtt[rtt.len() / 2],
        rtt[rtt.len() * 95 / 100]
    );
    relay.shutdown().await;
}
