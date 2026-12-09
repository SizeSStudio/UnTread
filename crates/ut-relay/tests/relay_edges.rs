//! Slow ends, close handshakes, credit across a detach, takeover and shutdown (#351 round 2).

mod common;

use std::time::{Duration, Instant};

use common::*;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use ut_protocol::frame::{ChannelId, Envelope, EnvelopeKind, SecureChannel};
use ut_protocol::noise::{NoiseHandshake, StaticKeypair};
use ut_protocol::relay_deploy::close;
use ut_protocol::relay_deploy::link::{self, LinkFrame, LinkTag, SendWindow};
use ut_relay::Limits;

/// Small enough that a test reader that sleeps really backs the relay up.
const SMALL_RCVBUF: u32 = 16 * 1024;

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

async fn wait_for_connections(relay: &ut_relay::RelayHandle, want: usize, within: Duration) {
    let until = Instant::now() + within;
    while relay.stats().connections != want {
        assert!(
            Instant::now() < until,
            "connections stuck at {} (want {want})",
            relay.stats().connections
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// N1: a hub link reading 1 MiB/s while one peer uploads flat out. A new session must still get
/// its `Open` early and complete the handshake instead of timing out with 4408. The first-reply
/// limit (2 s) is below how long the `Open` waits behind the upload (~2.8 s), so a clock started
/// at attach instead of when the `Open` is written fails here.
#[tokio::test]
async fn new_session_handshakes_while_a_slow_hub_is_saturated() {
    const HUB_BYTES_PER_S: f64 = 1024.0 * 1024.0;
    const FIRST_REPLY_MS: u64 = 2_000;
    let hub = FakeHub::new("token");
    let relay = start_relay(
        &[&hub],
        Limits {
            first_reply_ms: FIRST_REPLY_MS,
            hub_queue_frames: 48,
            ..test_limits()
        },
    )
    .await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub_with(addr, &hub.id.0, &hub.token, None, Some(SMALL_RCVBUF))
        .await
        .expect("hub");

    let up = ChannelId::random().expect("cid");
    let (mut up_ws, _) = connect_peer(addr, &hub.id, up, None).await.expect("peer");
    let _ = handshake(&mut hub_ws, &hub.kp, &mut up_ws, up).await;
    let uploader = tokio::spawn(async move {
        for seq in 10u64.. {
            let env = Envelope::new(EnvelopeKind::Transport, up, seq, vec![7; 60_000]).expect("e");
            if up_ws
                .send(Message::Binary(env.encode().expect("enc").into()))
                .await
                .is_err()
            {
                break;
            }
        }
    });

    // The slow hub: reads at 1 MiB/s, answers the new session's message 1 when it gets there.
    let (seen_tx, mut seen) = mpsc::unbounded_channel();
    let fresh = ChannelId::random().expect("cid");
    let slow_hub = tokio::spawn(async move {
        let start = Instant::now();
        let mut read = 0usize;
        loop {
            let Some(Ok(msg)) = hub_ws.next().await else {
                return;
            };
            let Message::Binary(b) = msg else { continue };
            read += b.len();
            let due = Duration::from_secs_f64(read as f64 / HUB_BYTES_PER_S);
            if let Some(wait) = due.checked_sub(start.elapsed()) {
                tokio::time::sleep(wait).await;
            }
            let f = LinkFrame::parse(&b).expect("frame");
            if f.channel_id != fresh {
                continue;
            }
            let _ = seen_tx.send(f.tag);
            match f.tag {
                LinkTag::Data => {
                    let reply =
                        Envelope::new(EnvelopeKind::Handshake, fresh, 1, vec![3; 48]).expect("e");
                    hub_send_env(&mut hub_ws, &reply).await;
                }
                LinkTag::Close => return,
                _ => {}
            }
        }
    });

    // Let the uploader fill everything between it and the hub first.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let t = Instant::now();
    let (mut ws, _) = connect_peer(addr, &hub.id, fresh, None)
        .await
        .expect("peer");
    let m1 = Envelope::new(EnvelopeKind::Handshake, fresh, 0, vec![1; 48]).expect("e");
    peer_send_env(&mut ws, &m1).await;
    let got = tokio::time::timeout(Duration::from_secs(15), ws.next())
        .await
        .expect("reply in time");
    match got {
        Some(Ok(Message::Binary(b))) => {
            assert_eq!(Envelope::decode(&b).expect("env").seq, 1);
        }
        other => panic!(
            "expected the hub's reply, got {other:?} after {:?}",
            t.elapsed()
        ),
    }
    let elapsed = t.elapsed();
    assert!(
        elapsed > Duration::from_millis(FIRST_REPLY_MS),
        "Open wasn't queued past first_reply_ms ({elapsed:?})"
    );
    assert_eq!(seen.recv().await, Some(LinkTag::Open));
    assert_eq!(seen.recv().await, Some(LinkTag::Credit));
    assert_eq!(seen.recv().await, Some(LinkTag::Data));
    println!("slow hub: handshake took {elapsed:?}");
    uploader.abort();
    slow_hub.abort();
    relay.shutdown().await;
}

/// N2: the hub sends a burst and closes; the peer reads slowly (much longer than one send
/// timeout in total). It must get every frame, then the hub's close code.
#[tokio::test]
async fn slow_peer_gets_every_frame_then_the_close_code() {
    const FRAMES: usize = 30;
    let hub = FakeHub::new("token");
    let relay = start_relay(
        &[&hub],
        Limits {
            // One write may take 2 s; the whole flush below takes about 5 s.
            ping_s: 1,
            peer_queue_frames: 32,
            ..test_limits()
        },
    )
    .await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");
    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer_with(addr, &hub.id, cid, None, None, Some(SMALL_RCVBUF))
        .await
        .expect("peer");
    let (_pc, _hc, mut window) = tracked_handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;
    assert!(window.available() >= FRAMES as u64);
    for seq in 0..FRAMES as u64 {
        assert!(window.take());
        let env =
            Envelope::new(EnvelopeKind::Transport, cid, 100 + seq, vec![9; 60_000]).expect("env");
        hub_send_env(&mut hub_ws, &env).await;
    }
    hub_send_close(&mut hub_ws, cid, 4001, "done").await;
    // Keep the hub link answering pings while the peer drains.
    let hub_reader = tokio::spawn(async move { while hub_ws.next().await.is_some() {} });

    let t = Instant::now();
    let mut got = 0;
    let code = loop {
        tokio::time::sleep(Duration::from_millis(160)).await;
        match next_msg(&mut ws).await {
            Got::Binary(b) => {
                assert_eq!(Envelope::decode(&b).expect("env").seq, 100 + got);
                got += 1;
            }
            Got::Closed(code) => break code,
        }
    };
    assert_eq!(got, FRAMES as u64, "every frame before the close");
    assert_eq!(code, Some(4001));
    assert!(
        t.elapsed() > Duration::from_secs(2),
        "the flush outlasted one send timeout ({:?})",
        t.elapsed()
    );
    hub_reader.abort();
    relay.shutdown().await;
}

/// Data the hub sends while a session is detached is dropped but costs credit; the relay hands
/// that credit back with `Resumed`, and the full window works again afterwards.
#[tokio::test]
async fn credit_spent_while_detached_comes_back_on_resume() {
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
    let (mut ws, token) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    let (mut pc, mut hc, mut window) = tracked_handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;

    drop(ws);
    let (tag, _, _) = hub_next_tracked(&mut hub_ws, cid, &mut window).await;
    assert_eq!(tag, LinkTag::Detached);
    // A hub that doesn't hold data while detached spends its whole window on nothing.
    let mut lost = 0;
    while window.take() {
        hub_send_msg(&mut hub_ws, &mut hc, b"into the void").await;
        lost += 1;
    }
    assert!(lost > 0);

    let (mut ws, _) = connect_peer(addr, &hub.id, cid, Some(&token))
        .await
        .expect("resume");
    let (tag, _, _) = hub_next_tracked(&mut hub_ws, cid, &mut window).await;
    assert_eq!(tag, LinkTag::Resumed);
    // The `Credit` follows the `Resumed` at once; read until the window is full again.
    while window.available() < WINDOW as u64 {
        let (tag, c, body) = hub_next_raw(&mut hub_ws).await;
        assert_eq!((tag, c), (LinkTag::Credit, cid));
        window.grant(credit_of(&body));
    }
    assert_eq!(window.available(), WINDOW as u64);
    for i in 0..WINDOW as u32 {
        assert!(window.take());
        hub_send_msg(&mut hub_ws, &mut hc, &i.to_be_bytes()).await;
    }
    for i in 0..WINDOW as u32 {
        assert_eq!(peer_recv_msg(&mut ws, &mut pc).await, i.to_be_bytes());
    }
    relay.shutdown().await;
}

/// A newer socket resumes while the old one is still attached: the hub sees a bare `Resumed`
/// (no `Detached`), the old socket gets 4409, and the session carries on on the new socket.
#[tokio::test]
async fn takeover_resume_keeps_the_session_without_a_detach() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");
    let cid = ChannelId::random().expect("cid");
    let (mut old, token) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    let (mut pc, mut hc, mut window) = tracked_handshake(&mut hub_ws, &hub.kp, &mut old, cid).await;

    let (mut new, again) = connect_peer(addr, &hub.id, cid, Some(&token))
        .await
        .expect("takeover");
    assert_eq!(again, token);
    let (tag, c, _) = hub_next_tracked(&mut hub_ws, cid, &mut window).await;
    assert_eq!((tag, c), (LinkTag::Resumed, cid), "no Detached before it");
    assert_eq!(expect_peer_closed(&mut old).await, Some(close::REPLACED));
    let s = relay.stats();
    assert_eq!((s.sessions, s.sessions_detached), (1, 0));

    peer_send_msg(&mut new, &mut pc, b"from the new socket").await;
    let (tag, _, body) = hub_next_tracked(&mut hub_ws, cid, &mut window).await;
    assert_eq!(tag, LinkTag::Data);
    let env = Envelope::decode(&body).expect("env");
    assert_eq!(
        hc.open_envelope(&env).expect("open"),
        Some(b"from the new socket".to_vec())
    );
    assert!(window.take());
    hub_send_msg(&mut hub_ws, &mut hc, b"to the new socket").await;
    assert_eq!(peer_recv_msg(&mut new, &mut pc).await, b"to the new socket");
    relay.shutdown().await;
}

/// A peer that never answers the relay's close frame still frees its connection after the
/// linger (5 s), not never.
#[tokio::test]
async fn peer_that_never_answers_a_close_is_released_after_the_linger() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");
    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    let _ = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;
    assert_eq!(relay.stats().connections, 2);

    // The peer stops reading from here on, so it never sees nor answers the close.
    let t = Instant::now();
    hub_send_close(&mut hub_ws, cid, close::NORMAL, "bye").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        relay.stats().connections,
        2,
        "still lingering for the reply"
    );
    wait_for_connections(&relay, 1, Duration::from_secs(5)).await;
    let took = t.elapsed();
    assert!(
        (Duration::from_secs(4)..Duration::from_secs(8)).contains(&took),
        "{took:?}"
    );
    drop(ws);
    relay.shutdown().await;
}

/// N4 + C1: an invalid envelope from the hub costs one credit, and the relay returns it at once
/// (nothing reached the peer queue, so no dequeue would). The window is whole again afterwards.
#[tokio::test]
async fn invalid_envelopes_cost_credit_that_comes_back_at_once() {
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
    // m2 used one credit; spend the rest on frames that aren't envelopes.
    let mut spent = 0;
    while window.take() {
        hub_send_raw(
            &mut hub_ws,
            link::encode(LinkTag::Data, cid, &[0xee; 40]).expect("frame"),
        )
        .await;
        spent += 1;
    }
    assert!(spent > 0);
    // Without the immediate top-up no `Credit` would come: the read below times out.
    while window.available() < WINDOW as u64 {
        let (tag, c, body) = hub_next_raw(&mut hub_ws).await;
        assert_eq!((tag, c), (LinkTag::Credit, cid), "only credit comes back");
        window.grant(credit_of(&body));
    }
    assert_eq!(window.available(), WINDOW as u64, "exactly the full window");
    for i in 0..WINDOW as u32 {
        assert!(window.take());
        hub_send_msg(&mut hub_ws, &mut hc, &i.to_be_bytes()).await;
    }
    for i in 0..WINDOW as u32 {
        assert_eq!(peer_recv_msg(&mut ws, &mut pc).await, i.to_be_bytes());
    }
    relay.shutdown().await;
}

/// N6: the close linger starts only once the writer has flushed. A peer that reads slowly (the
/// flush takes well over the 5 s linger) and keeps pinging must still get every frame, then the
/// close code. Starting the linger at the close decision would stop reading mid-flush; the
/// peer's pings then sit unread and closing the socket resets it, losing the tail and the code.
#[tokio::test]
async fn close_linger_starts_after_the_flush() {
    const FRAMES: usize = 60;
    let hub = FakeHub::new("token");
    let relay = start_relay(
        &[&hub],
        Limits {
            peer_queue_frames: 64,
            ..test_limits()
        },
    )
    .await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");
    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer_with(addr, &hub.id, cid, None, None, Some(SMALL_RCVBUF))
        .await
        .expect("peer");
    let (_pc, _hc, mut window) = tracked_handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;
    assert!(window.available() >= FRAMES as u64);
    for seq in 0..FRAMES as u64 {
        assert!(window.take());
        let env =
            Envelope::new(EnvelopeKind::Transport, cid, 100 + seq, vec![9; 60_000]).expect("env");
        hub_send_env(&mut hub_ws, &env).await;
    }
    hub_send_close(&mut hub_ws, cid, 4001, "done").await;
    let hub_reader = tokio::spawn(async move { while hub_ws.next().await.is_some() {} });

    let t = Instant::now();
    let mut got = 0;
    let code = loop {
        tokio::time::sleep(Duration::from_millis(160)).await;
        // Traffic the relay must keep reading while it flushes.
        let _ = ws.send(Message::Ping(Vec::new().into())).await;
        match next_msg(&mut ws).await {
            Got::Binary(b) => {
                assert_eq!(Envelope::decode(&b).expect("env").seq, 100 + got);
                got += 1;
            }
            Got::Closed(code) => break code,
        }
    };
    let took = t.elapsed();
    assert_eq!(
        got, FRAMES as u64,
        "every frame before the close ({took:?})"
    );
    assert_eq!(code, Some(4001));
    assert!(
        took > Duration::from_secs(6),
        "flush outlasted the linger ({took:?})"
    );
    hub_reader.abort();
    relay.shutdown().await;
}

/// N5: shutdown closes every socket with 1001 and returns only once they are gone.
#[tokio::test]
async fn shutdown_sends_1001_everywhere_and_waits_for_the_sockets() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");
    let mut readers = Vec::new();
    for _ in 0..3 {
        let cid = ChannelId::random().expect("cid");
        let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
        let _ = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;
        readers.push(tokio::spawn(
            async move { expect_peer_closed(&mut ws).await },
        ));
    }
    readers.push(tokio::spawn(async move {
        expect_peer_closed(&mut hub_ws).await
    }));
    assert_eq!(relay.stats().connections, 4);

    let stats = relay.shutdown().await;
    assert_eq!(stats.connections, 0, "shutdown waited for every socket");
    for r in readers {
        assert_eq!(r.await.expect("reader"), Some(close::GOING_AWAY));
    }
}

/// D6: the relay answers every hub upgrade with `x-ut-link-version` = the lower of the two
/// versions (absent on the request = 1); a malformed value is a 400.
#[tokio::test]
async fn link_version_is_negotiated_down_in_the_upgrade() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let addr = relay.local_addr();
    for (asked, want) in [(None, "1"), (Some("1"), "1"), (Some("7"), "1")] {
        let (mut ws, answered) = connect_hub_versioned(addr, &hub.id.0, &hub.token, asked)
            .await
            .expect("hub");
        assert_eq!(answered.as_deref(), Some(want), "asked {asked:?}");
        assert_eq!(hub_next_raw(&mut ws).await.0, LinkTag::Synced);
        drop(ws);
    }
    for bad in ["0", "01", "+2", "1.0", "x", "99999999999"] {
        let err = connect_hub_versioned(addr, &hub.id.0, &hub.token, Some(bad))
            .await
            .err()
            .unwrap_or_else(|| panic!("{bad:?} accepted"));
        match err {
            tokio_tungstenite::tungstenite::Error::Http(resp) => {
                assert_eq!(resp.status().as_u16(), 400, "{bad:?}");
            }
            other => panic!("{bad:?}: {other:?}"),
        }
    }
    relay.shutdown().await;
}
