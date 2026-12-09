//! Ordering, flow control, sync and self-protection edges of `ut-relay` (review of #351).

mod common;

use std::collections::HashSet;
use std::time::Duration;

use common::*;
use futures_util::SinkExt;
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use ut_protocol::frame::{ChannelId, Envelope, EnvelopeKind, SecureChannel};
use ut_protocol::noise::{NoiseHandshake, StaticKeypair};
use ut_protocol::relay_deploy::link::{LINK_CHANNEL, LinkTag, SendWindow};
use ut_protocol::relay_deploy::{MAX_FIRST_FRAME_BYTES, close};
use ut_relay::Limits;

fn http_status(err: WsError) -> StatusCode {
    match err {
        WsError::Http(resp) => resp.status(),
        other => panic!("expected an HTTP refusal, got {other:?}"),
    }
}

fn close_of(body: &[u8]) -> (u16, String) {
    (
        u16::from_be_bytes([body[0], body[1]]),
        String::from_utf8(body[2..].to_vec()).expect("utf8 reason"),
    )
}

fn credit_of(body: &[u8]) -> u32 {
    u32::from_be_bytes(body.try_into().expect("credit body"))
}

/// Next non-`Credit` frame for the hub, folding `Credit` for `cid` into `window`.
async fn hub_next_tracked(
    ws: &mut Ws,
    cid: ChannelId,
    window: &mut SendWindow,
) -> (LinkTag, ChannelId, Vec<u8>) {
    loop {
        let (tag, c, body) = hub_next_raw(ws).await;
        match tag {
            LinkTag::Credit if c == cid => window.grant(credit_of(&body)),
            LinkTag::Credit | LinkTag::Synced => {}
            _ => return (tag, c, body),
        }
    }
}

/// Noise handshake that keeps the hub's credit books.
async fn tracked_handshake(
    hub_ws: &mut Ws,
    kp: &StaticKeypair,
    peer_ws: &mut Ws,
    cid: ChannelId,
) -> (SecureChannel, SecureChannel, SendWindow) {
    let mut window = SendWindow::default();
    let (tag, c, _) = hub_next_tracked(hub_ws, cid, &mut window).await;
    assert_eq!((tag, c), (LinkTag::Open, cid));
    let mut ini = NoiseHandshake::new_initiator(kp.public_key()).expect("ini");
    let mut resp = NoiseHandshake::new_responder(kp).expect("resp");
    let m1 = ini.write_message(b"m1").expect("m1");
    peer_send_env(
        peer_ws,
        &Envelope::new(EnvelopeKind::Handshake, cid, 0, m1).expect("e1"),
    )
    .await;
    let (tag, _, body) = hub_next_tracked(hub_ws, cid, &mut window).await;
    assert_eq!(tag, LinkTag::Data);
    resp.read_message(&Envelope::decode(&body).expect("e1").payload)
        .expect("read m1");
    let m2 = resp.write_message(b"m2").expect("m2");
    assert!(window.take(), "credit granted with Open");
    hub_send_env(
        hub_ws,
        &Envelope::new(EnvelopeKind::Handshake, cid, 1, m2).expect("e2"),
    )
    .await;
    let e2 = peer_recv_env(peer_ws).await;
    ini.read_message(&e2.payload).expect("read m2");
    (
        SecureChannel::new(cid, ini.into_transport().expect("ini t")),
        SecureChannel::new(cid, resp.into_transport().expect("resp t")),
        window,
    )
}

#[tokio::test]
async fn a_close_never_overtakes_data_in_either_direction() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");

    for round in 0..5 {
        // Peer bursts 200 messages and closes at once: the hub sees all 200, then Close.
        let cid = ChannelId::random().expect("cid");
        let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
        let (mut pc, mut hc) = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;
        for i in 0..200u32 {
            peer_send_msg(&mut ws, &mut pc, &i.to_be_bytes()).await;
        }
        ws.close(None).await.expect("close");
        for i in 0..200u32 {
            assert_eq!(
                hub_recv_msg(&mut hub_ws, &mut hc).await,
                i.to_be_bytes(),
                "round {round}: message {i} lost or out of order"
            );
        }
        hub_expect(&mut hub_ws, LinkTag::Close, cid).await;

        // Hub bursts 200 messages and closes the session: the peer sees all 200, then the code.
        let cid = ChannelId::random().expect("cid");
        let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
        let (mut pc, mut hc) = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;
        for i in 0..200u32 {
            hub_send_msg(&mut hub_ws, &mut hc, &i.to_be_bytes()).await;
        }
        hub_send_close(&mut hub_ws, cid, 4001, "done").await;
        for i in 0..200u32 {
            assert_eq!(peer_recv_msg(&mut ws, &mut pc).await, i.to_be_bytes());
        }
        assert_eq!(expect_peer_closed(&mut ws).await, Some(4001));
    }
    relay.shutdown().await;
}

#[tokio::test]
async fn hub_to_slow_peer_is_paced_by_credit_without_loss() {
    const WINDOW: usize = 8;
    let hub = FakeHub::new("token");
    let relay = start_relay(
        &[&hub],
        Limits {
            peer_queue_frames: WINDOW,
            ..test_limits()
        },
    )
    .await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");
    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    let (mut pc, mut hc, mut window) = tracked_handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;

    let payload: Vec<u8> = (0..8 * 1024 * 1024).map(|i| (i % 253) as u8).collect();
    let envs = hc.seal_message(&payload).expect("seal");
    let frames = envs.len();
    let sender = tokio::spawn(async move {
        let mut max_held = window.available();
        for env in envs {
            while !window.take() {
                let (tag, c, body) = hub_next_raw(&mut hub_ws).await;
                assert_eq!(
                    (tag, c),
                    (LinkTag::Credit, cid),
                    "only credit while sending"
                );
                window.grant(credit_of(&body));
                max_held = max_held.max(window.available());
            }
            hub_send_env(&mut hub_ws, &env).await;
        }
        (hub_ws, max_held)
    });

    // The peer reads slowly; nothing may be dropped and the session must stay up.
    let mut got = None;
    for _ in 0..frames {
        let env = peer_recv_env(&mut ws).await;
        tokio::time::sleep(Duration::from_millis(2)).await;
        if let Some(m) = pc.open_envelope(&env).expect("open") {
            got = Some(m);
        }
    }
    assert_eq!(got.expect("whole message"), payload);
    let (_hub_ws, max_held) = sender.await.expect("sender");
    assert!(
        max_held <= WINDOW as u64,
        "hub held {max_held} credits, window is {WINDOW}"
    );
    assert_eq!(relay.stats().sessions, 1);
    relay.shutdown().await;
}

#[tokio::test]
async fn hub_ignoring_credit_loses_only_that_session() {
    let hub = FakeHub::new("token");
    let relay = start_relay(
        &[&hub],
        Limits {
            peer_queue_frames: 4,
            ..test_limits()
        },
    )
    .await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");
    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    let _ = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;
    let other = ChannelId::random().expect("cid");
    let (mut ws2, _) = connect_peer(addr, &hub.id, other, None)
        .await
        .expect("peer");
    let (mut pc2, mut hc2) = handshake(&mut hub_ws, &hub.kp, &mut ws2, other).await;

    // The peer doesn't read; the hub floods far past any credit it was given.
    for seq in 0..800u64 {
        let env =
            Envelope::new(EnvelopeKind::Transport, cid, 10 + seq, vec![7; 60_000]).expect("env");
        hub_send_env(&mut hub_ws, &env).await;
    }
    let body = loop {
        let (tag, c, body) = hub_next(&mut hub_ws).await;
        if (tag, c) == (LinkTag::Close, cid) {
            break body;
        }
    };
    assert_eq!(close_of(&body), (close::PROTOCOL, "no_credit".to_owned()));
    assert_eq!(expect_peer_closed(&mut ws).await, Some(close::SLOW));

    // The other session on the same link is untouched.
    hub_send_msg(&mut hub_ws, &mut hc2, b"still fine").await;
    assert_eq!(peer_recv_msg(&mut ws2, &mut pc2).await, b"still fine");
    relay.shutdown().await;
}

#[tokio::test]
async fn sync_names_held_sessions_and_hub_drops_the_rest() {
    let hub = FakeHub::new("token");
    let relay = start_relay(
        &[&hub],
        Limits {
            hub_grace_s: 5,
            ..test_limits()
        },
    )
    .await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");
    // First registration: nothing held, sync is just `Synced`.
    let (tag, c, _) = hub_next_raw(&mut hub_ws).await;
    assert_eq!((tag, c), (LinkTag::Synced, LINK_CHANNEL));

    let (gone, kept, held) = (
        ChannelId::random().expect("cid"),
        ChannelId::random().expect("cid"),
        ChannelId::random().expect("cid"),
    );
    let (mut ws_gone, _) = connect_peer(addr, &hub.id, gone, None).await.expect("peer");
    let _ = handshake(&mut hub_ws, &hub.kp, &mut ws_gone, gone).await;
    let (mut ws_kept, _) = connect_peer(addr, &hub.id, kept, None).await.expect("peer");
    let _ = handshake(&mut hub_ws, &hub.kp, &mut ws_kept, kept).await;
    let (mut ws_held, _) = connect_peer(addr, &hub.id, held, None).await.expect("peer");
    let _ = handshake(&mut hub_ws, &hub.kp, &mut ws_held, held).await;

    drop(hub_ws);
    tokio::time::sleep(Duration::from_millis(100)).await;
    // While the hub is away: one session ends, one peer drops (held for resume).
    ws_gone.close(None).await.expect("close");
    drop(ws_held);
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token)
        .await
        .expect("hub again");
    let mut named = HashSet::new();
    let mut credit_for_kept = 0;
    loop {
        let (tag, c, body) = hub_next_raw(&mut hub_ws).await;
        match tag {
            LinkTag::Synced => break,
            LinkTag::Resumed => assert_eq!(c, kept),
            LinkTag::Detached => assert_eq!(c, held),
            LinkTag::Credit => {
                assert_eq!(c, kept);
                credit_for_kept += credit_of(&body);
            }
            other => panic!("unexpected {other:?} in sync"),
        }
        named.insert(c);
    }
    assert!(!named.contains(&gone), "a session that ended is not named");
    assert_eq!(named, HashSet::from([kept, held]));
    assert_eq!(credit_for_kept, Limits::default().peer_queue_frames as u32);
    relay.shutdown().await;
}

#[tokio::test]
async fn peer_waits_for_the_hubs_first_reply() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");

    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    hub_expect(&mut hub_ws, LinkTag::Open, cid).await;
    let first = Envelope::new(EnvelopeKind::Handshake, cid, 0, vec![1; 48]).expect("e");
    let second = Envelope::new(EnvelopeKind::Transport, cid, 1, vec![2; 1000]).expect("e");
    peer_send_env(&mut ws, &first).await;
    peer_send_env(&mut ws, &second).await;
    let got = Envelope::decode(&hub_expect(&mut hub_ws, LinkTag::Data, cid).await).expect("e");
    assert_eq!(got.seq, 0);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), hub_next(&mut hub_ws))
            .await
            .is_err(),
        "second frame must wait for the hub's reply"
    );
    let reply = Envelope::new(EnvelopeKind::Handshake, cid, 1, vec![3; 48]).expect("e");
    hub_send_env(&mut hub_ws, &reply).await;
    let got = Envelope::decode(&hub_expect(&mut hub_ws, LinkTag::Data, cid).await).expect("e");
    assert_eq!(got.seq, 1);

    // An oversized first frame ends the session.
    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    hub_expect(&mut hub_ws, LinkTag::Open, cid).await;
    let big = Envelope::new(
        EnvelopeKind::Handshake,
        cid,
        0,
        vec![0; MAX_FIRST_FRAME_BYTES],
    )
    .expect("e");
    peer_send_env(&mut ws, &big).await;
    assert_eq!(expect_peer_closed(&mut ws).await, Some(close::PROTOCOL));
    let body = hub_expect(&mut hub_ws, LinkTag::Close, cid).await;
    assert_eq!(close_of(&body).0, close::PROTOCOL);
    relay.shutdown().await;
}

#[tokio::test]
async fn silent_peer_is_detached_with_4410() {
    let hub = FakeHub::new("token");
    let relay = start_relay(
        &[&hub],
        Limits {
            ping_s: 1,
            ..test_limits()
        },
    )
    .await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");
    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    let _ = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;
    // The peer stops reading (no pongs); the hub keeps answering pings while it waits.
    hub_expect(&mut hub_ws, LinkTag::Detached, cid).await;
    assert_eq!(expect_peer_closed(&mut ws).await, Some(close::IDLE));
    relay.shutdown().await;
}

#[tokio::test]
async fn hub_and_connection_caps_refuse_with_503() {
    let (a, b) = (FakeHub::new("token-a"), FakeHub::new("token-b"));
    let relay = start_relay(
        &[&a, &b],
        Limits {
            max_hubs: 1,
            max_connections: 2,
            ..test_limits()
        },
    )
    .await;
    let addr = relay.local_addr();
    let mut hub_a = connect_hub(addr, &a.id.0, &a.token).await.expect("hub a");
    assert_eq!(
        http_status(
            connect_hub(addr, &b.id.0, &b.token)
                .await
                .expect_err("max_hubs")
        ),
        StatusCode::SERVICE_UNAVAILABLE
    );
    // Re-registering a hub that already has a slot is not a new hub.
    let hub_a2 = connect_hub(addr, &a.id.0, &a.token)
        .await
        .expect("re-register");
    assert_eq!(expect_peer_closed(&mut hub_a).await, Some(close::REPLACED));
    drop(hub_a);

    // max_connections = 2: the hub link plus one peer; a third socket gets 503.
    let mut hub_a2 = hub_a2;
    let mut live = 0;
    for _ in 0..50 {
        live = relay.stats().connections;
        if live == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(live, 1, "replaced link released its slot");
    let cid = ChannelId::random().expect("cid");
    let (ws, _) = connect_peer(addr, &a.id, cid, None).await.expect("peer");
    hub_expect(&mut hub_a2, LinkTag::Open, cid).await;
    let err = connect_peer(addr, &a.id, ChannelId::random().expect("cid"), None)
        .await
        .expect_err("max_connections");
    assert_eq!(http_status(err), StatusCode::SERVICE_UNAVAILABLE);
    drop(ws);
    hub_expect(&mut hub_a2, LinkTag::Detached, cid).await;
    for _ in 0..50 {
        if relay.stats().connections == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    connect_peer(addr, &a.id, ChannelId::random().expect("cid"), None)
        .await
        .expect("slot freed");
    relay.shutdown().await;
}

#[tokio::test]
async fn bans_follow_x_real_ip_and_never_stop_the_right_token() {
    let hub = FakeHub::new("token");
    let relay = start_relay(
        &[&hub],
        Limits {
            auth_fail_max: 2,
            ..test_limits()
        },
    )
    .await;
    let addr = relay.local_addr();
    let try_hub = |token: &'static str, ip: Option<&'static str>| {
        let id = hub.id.0.clone();
        async move { connect_hub_from(addr, &id, token, ip).await }
    };

    let bad = Some("198.51.100.7");
    for _ in 0..2 {
        assert_eq!(
            http_status(try_hub("nope", bad).await.expect_err("wrong")),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        http_status(try_hub("nope", bad).await.expect_err("banned")),
        StatusCode::FORBIDDEN
    );
    // Another client behind the same proxy is not affected.
    assert_eq!(
        http_status(
            try_hub("nope", Some("198.51.100.8"))
                .await
                .expect_err("wrong")
        ),
        StatusCode::UNAUTHORIZED
    );
    // The right token registers even from the banned address.
    let mut ok = try_hub("token", bad)
        .await
        .expect("right token ignores the ban");
    let _ = ok.close(None).await;

    // IPv6 is counted per /64.
    for ip in ["2001:db8:1:2::1", "2001:db8:1:2::2"] {
        let _ = try_hub("nope", Some(ip)).await;
    }
    assert_eq!(
        http_status(
            try_hub("nope", Some("2001:db8:1:2:ffff::9"))
                .await
                .expect_err("banned /64")
        ),
        StatusCode::FORBIDDEN
    );

    // Loopback without X-Real-IP shares 127.0.0.1 with every local client: never banned.
    for _ in 0..5 {
        assert_eq!(
            http_status(try_hub("nope", None).await.expect_err("wrong")),
            StatusCode::UNAUTHORIZED
        );
    }
    relay.shutdown().await;
}

#[tokio::test]
async fn impostor_with_the_token_but_not_the_key_gets_no_session() {
    let real = FakeHub::new("token");
    let relay = start_relay(&[&real], test_limits()).await;
    let addr = relay.local_addr();
    // Holds the relay token (say it leaked) but not the hub's Noise private key.
    let impostor_kp = StaticKeypair::generate().expect("kp");
    let mut fake = connect_hub(addr, &real.id.0, &real.token)
        .await
        .expect("token is enough to register");

    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(addr, &real.id, cid, None).await.expect("peer");
    hub_expect(&mut fake, LinkTag::Open, cid).await;
    // The peer knows the real hub key from its pairing code.
    let mut ini = NoiseHandshake::new_initiator(real.kp.public_key()).expect("ini");
    let m1 = ini.write_message(b"secret hello").expect("m1");
    peer_send_env(
        &mut ws,
        &Envelope::new(EnvelopeKind::Handshake, cid, 0, m1).expect("e1"),
    )
    .await;
    let body = hub_expect(&mut fake, LinkTag::Data, cid).await;
    let mut resp = NoiseHandshake::new_responder(&impostor_kp).expect("resp");
    assert!(
        resp.read_message(&Envelope::decode(&body).expect("e1").payload)
            .is_err(),
        "impostor can't read message 1"
    );
    // Whatever it answers, the peer's handshake fails: no transport keys, no session.
    let forged = Envelope::new(EnvelopeKind::Handshake, cid, 1, vec![0x5a; 64]).expect("e2");
    hub_send_env(&mut fake, &forged).await;
    let e2 = peer_recv_env(&mut ws).await;
    assert!(ini.read_message(&e2.payload).is_err());
    relay.shutdown().await;
}

#[tokio::test]
async fn text_frames_on_the_hub_link_are_refused() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let mut hub_ws = connect_hub(relay.local_addr(), &hub.id.0, &hub.token)
        .await
        .expect("hub");
    hub_ws.send(Message::text("hi")).await.expect("send");
    loop {
        match next_msg(&mut hub_ws).await {
            Got::Closed(code) => {
                assert_eq!(code, Some(close::UNSUPPORTED));
                break;
            }
            Got::Binary(_) => {} // the sync
        }
    }
    relay.shutdown().await;
}

/// Numbers for `docs/tech/log.md` (the review's two repros); run with
/// `cargo test -p ut-relay --release --test relay_flow -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "probe; ~25 s, run on demand with --release"]
async fn probe_flow_numbers() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");

    // 200 messages then an immediate close, 20 times: how often does data land after Close?
    let mut late = 0;
    for _ in 0..20 {
        let cid = ChannelId::random().expect("cid");
        let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
        let (mut pc, _hc) = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;
        for i in 0..200u32 {
            peer_send_msg(&mut ws, &mut pc, &i.to_be_bytes()).await;
        }
        ws.close(None).await.expect("close");
        let mut data = 0;
        loop {
            let (tag, c, _) = hub_next(&mut hub_ws).await;
            match (tag, c == cid) {
                (LinkTag::Data, true) => data += 1,
                (LinkTag::Close, true) => break,
                _ => {}
            }
        }
        if data != 200 {
            late += 1;
        }
    }

    // 48 MiB hub → peer, peer reads at ~2 MiB/s.
    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    let (mut pc, mut hc, mut window) = tracked_handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;
    let total = 48 * 1024 * 1024;
    let chunk = vec![9u8; 1024 * 1024];
    let mut envs = Vec::new();
    for _ in 0..total / chunk.len() {
        envs.extend(hc.seal_message(&chunk).expect("seal"));
    }
    let sender = tokio::spawn(async move {
        for env in envs {
            while !window.take() {
                let (_, _, body) = hub_next_raw(&mut hub_ws).await;
                window.grant(credit_of(&body));
            }
            hub_send_env(&mut hub_ws, &env).await;
        }
    });
    let t = std::time::Instant::now();
    let mut received = 0usize;
    while received < total {
        let env = peer_recv_env(&mut ws).await;
        if let Some(m) = pc.open_envelope(&env).expect("open") {
            received += m.len();
        }
        let due = Duration::from_secs_f64(received as f64 / (2.0 * 1024.0 * 1024.0));
        if let Some(wait) = due.checked_sub(t.elapsed()) {
            tokio::time::sleep(wait).await;
        }
    }
    sender.await.expect("sender");
    println!(
        "RELAY_FLOW burst_close late={late}/20 slow_peer received={} MiB of 48 in {:.1} s, sessions={}",
        received / (1024 * 1024),
        t.elapsed().as_secs_f64(),
        relay.stats().sessions
    );
    relay.shutdown().await;
}
