//! G3 over the relay: >1 MiB files cross as real `/node/v1` blob messages (`NodeFrame::BlobPut`
//! up, `HubToNode::Blob` down, `BlobAck` for resume), one envelope per chunk, read and written
//! through temp-file spools with incremental SHA-256, across a peer reconnect, and hub → peer
//! paced by credit that really runs out.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use tempfile::TempDir;
use ut_protocol::api::BlobChunk;
use ut_protocol::api::types::BlobRef;
use ut_protocol::frame::{ChannelId, Envelope, SecureChannel};
use ut_protocol::node::{HubToNode, NodeFrame};
use ut_protocol::relay_deploy::link::LinkTag;
use ut_protocol::relay_deploy::spool::{
    AckCursor, AckStep, CHUNK_DATA_BYTES, ChunkReader, SPOOL_THRESHOLD_BYTES, SpoolError,
    SpoolWriter, sha256_file,
};
use ut_protocol::relay_deploy::to_hex;
use ut_relay::Limits;

const LIMIT: u64 = 64 * 1024 * 1024;

fn make_file(dir: &TempDir, len: usize, salt: usize) -> PathBuf {
    let p = dir.path().join("upload.bin");
    let data: Vec<u8> = (0..len).map(|i| ((i * 13 + salt) % 251) as u8).collect();
    std::fs::write(&p, data).expect("write src");
    p
}

fn blob_of(src: &Path) -> ([u8; 32], BlobRef) {
    let digest = sha256_file(src).expect("hash");
    (digest, BlobRef(format!("blob:{}", to_hex(&digest))))
}

/// Seals one message and checks it is exactly one envelope (chunk size leaves room for JSON).
fn seal_one(chan: &mut SecureChannel, msg: &[u8]) -> Envelope {
    let mut envs = chan.seal_message(msg).expect("seal");
    assert_eq!(envs.len(), 1, "a blob message must be one envelope");
    envs.remove(0)
}

fn up_msg(c: BlobChunk) -> Vec<u8> {
    serde_json::to_vec(&NodeFrame::BlobPut(c)).expect("json")
}

fn as_put(msg: &[u8]) -> BlobChunk {
    match serde_json::from_slice(msg).expect("node frame") {
        NodeFrame::BlobPut(c) => c,
        other => panic!("expected BlobPut, got {other:?}"),
    }
}

fn as_blob(msg: &[u8]) -> BlobChunk {
    match serde_json::from_slice(msg).expect("hub frame") {
        HubToNode::Blob(c) => c,
        other => panic!("expected Blob, got {other:?}"),
    }
}

struct Session {
    hub_ws: Ws,
    peer_ws: Ws,
    pc: SecureChannel,
    hc: SecureChannel,
    cid: ChannelId,
    token: String,
}

async fn open_session(addr: std::net::SocketAddr, hub: &FakeHub) -> Session {
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");
    let cid = ChannelId::random().expect("cid");
    let (mut peer_ws, token) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    let (pc, hc) = handshake(&mut hub_ws, &hub.kp, &mut peer_ws, cid).await;
    Session {
        hub_ws,
        peer_ws,
        pc,
        hc,
        cid,
        token,
    }
}

impl Session {
    async fn up(&mut self, msg: &[u8]) -> Vec<u8> {
        let env = seal_one(&mut self.pc, msg);
        peer_send_env(&mut self.peer_ws, &env).await;
        hub_recv_msg(&mut self.hub_ws, &mut self.hc).await
    }
}

fn check_dest(dest: &Path, src: &Path, hex: &str) {
    assert_eq!(
        sha256_file(dest).expect("hash"),
        sha256_file(src).expect("hash")
    );
    assert_eq!(hex.len(), 64);
}

#[tokio::test]
async fn node_uploads_a_blob_in_one_envelope_chunks() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let mut s = open_session(relay.local_addr(), &hub).await;
    let (send_dir, recv_dir) = (TempDir::new().expect("tmp"), TempDir::new().expect("tmp"));
    let src = make_file(&send_dir, 5 * 1024 * 1024 / 2 + 77, 0);
    let (digest, blob) = blob_of(&src);

    let mut reader = ChunkReader::open(&src).expect("open");
    let total = reader.total();
    assert!(total > SPOOL_THRESHOLD_BYTES);
    let mut spool = SpoolWriter::create(recv_dir.path(), total, LIMIT).expect("spool");
    let mut last_done = false;
    while let Some(c) = reader.next_blob_chunk(&blob).expect("read") {
        let got = as_put(&s.up(&up_msg(c)).await);
        last_done = got.done;
        assert!(spool.write_blob_chunk(&got).expect("spool write"));
    }
    assert!(last_done);
    let dest = recv_dir.path().join("blob.bin");
    let hex = spool.finish(&dest, &digest).expect("finish");
    check_dest(&dest, &src, &hex);
    relay.shutdown().await;
}

/// Hub → peer `Blob` chunks to a peer that reads slowly through a small window: the hub must
/// actually run out of credit (and wait for it) many times, and nothing is lost.
#[tokio::test]
async fn hub_to_peer_blob_runs_out_of_credit_and_loses_nothing() {
    const WINDOW: usize = 4;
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
    let (mut peer_ws, _) = connect_peer_with(addr, &hub.id, cid, None, None, Some(16 * 1024))
        .await
        .expect("peer");
    let (mut pc, mut hc, mut window) =
        tracked_handshake(&mut hub_ws, &hub.kp, &mut peer_ws, cid).await;
    let (send_dir, recv_dir) = (TempDir::new().expect("tmp"), TempDir::new().expect("tmp"));
    let src = make_file(&send_dir, 3 * 1024 * 1024 + 5, 1);
    let (digest, blob) = blob_of(&src);

    let sender = tokio::spawn(async move {
        let mut stalls = 0u32;
        let mut reader = ChunkReader::open(&src).expect("open");
        while let Some(c) = reader.next_blob_chunk(&blob).expect("read") {
            let msg = serde_json::to_vec(&HubToNode::Blob(c)).expect("json");
            let env = seal_one(&mut hc, &msg);
            if window.available() == 0 {
                stalls += 1;
            }
            while !window.take() {
                let (tag, c, body) = hub_next_raw(&mut hub_ws).await;
                assert_eq!(
                    (tag, c),
                    (LinkTag::Credit, cid),
                    "only credit while sending"
                );
                window.grant(credit_of(&body));
            }
            hub_send_env(&mut hub_ws, &env).await;
        }
        (hub_ws, stalls)
    });

    let total = std::fs::metadata(send_dir.path().join("upload.bin"))
        .expect("meta")
        .len();
    let mut spool = SpoolWriter::create(recv_dir.path(), total, LIMIT).expect("spool");
    loop {
        let got = as_blob(&peer_recv_msg(&mut peer_ws, &mut pc).await);
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert!(spool.write_blob_chunk(&got).expect("spool write"));
        if got.done {
            break;
        }
    }
    let (_hub_ws, stalls) = sender.await.expect("sender");
    let chunks = (total as usize).div_ceil(CHUNK_DATA_BYTES) as u32;
    assert!(
        stalls >= chunks / WINDOW as u32 / 2,
        "hub waited for credit only {stalls} times for {chunks} chunks"
    );
    let dest = recv_dir.path().join("blob.bin");
    spool.finish(&dest, &digest).expect("finish");
    assert_eq!(relay.stats().sessions, 1);
    relay.shutdown().await;
}

/// The node's socket dies mid-upload. The hub spools what arrived; the node resumes the session,
/// sends from its first unanswered chunk (here one too early, then one past the gap), and the
/// hub's `BlobAck { next_offset }` steers it back to `written()`.
#[tokio::test]
async fn upload_resumes_from_written_after_the_node_drops() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let addr = relay.local_addr();
    let mut s = open_session(addr, &hub).await;
    let (send_dir, recv_dir) = (TempDir::new().expect("tmp"), TempDir::new().expect("tmp"));
    let src = make_file(&send_dir, 4 * 1024 * 1024 + 1, 2);
    let (digest, blob) = blob_of(&src);

    let mut reader = ChunkReader::open(&src).expect("open");
    let mut spool = SpoolWriter::create(recv_dir.path(), reader.total(), LIMIT).expect("spool");
    for _ in 0..10 {
        let c = reader.next_blob_chunk(&blob).expect("read").expect("chunk");
        let got = as_put(&s.up(&up_msg(c)).await);
        spool.write_blob_chunk(&got).expect("spool write");
    }
    // Two more go out unanswered, then the socket dies.
    for _ in 0..2 {
        let c = reader.next_blob_chunk(&blob).expect("read").expect("chunk");
        let env = seal_one(&mut s.pc, &up_msg(c));
        peer_send_env(&mut s.peer_ws, &env).await;
    }
    drop(s.peer_ws);

    // The hub spools whatever arrived before Detached (the relay keeps that order).
    loop {
        let (tag, c, body) = hub_next(&mut s.hub_ws).await;
        assert_eq!(c, s.cid);
        match tag {
            LinkTag::Data => {
                let env = Envelope::decode(&body).expect("env");
                let msg =
                    s.hc.open_envelope(&env)
                        .expect("open")
                        .expect("one envelope");
                spool.write_blob_chunk(&as_put(&msg)).expect("spool write");
            }
            LinkTag::Detached => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    let have = spool.written();
    assert!(have >= 10 * CHUNK_DATA_BYTES as u64);

    let (peer_ws, again) = connect_peer(addr, &hub.id, s.cid, Some(&s.token))
        .await
        .expect("resume");
    assert_eq!(again, s.token);
    s.peer_ws = peer_ws;
    hub_expect(&mut s.hub_ws, LinkTag::Resumed, s.cid).await;

    // Resent from the first unanswered chunk (offset 10 chunks): compared and accepted.
    reader.seek(10 * CHUNK_DATA_BYTES as u64).expect("seek");
    let c = reader.next_blob_chunk(&blob).expect("read").expect("chunk");
    let got = as_put(&s.up(&up_msg(c)).await);
    let _ = spool.write_blob_chunk(&got).expect("resend is fine");
    // A chunk past `written()` names where to resume; the hub answers with a `BlobAck`.
    let at = spool.written();
    reader
        .seek(at + CHUNK_DATA_BYTES as u64)
        .expect("seek past the gap");
    let c = reader.next_blob_chunk(&blob).expect("read").expect("chunk");
    let got = as_put(&s.up(&up_msg(c)).await);
    let next_offset = match spool.write_blob_chunk(&got) {
        Err(SpoolError::OutOfOrder { expected, .. }) => expected,
        other => panic!("expected a gap, got {other:?}"),
    };
    assert_eq!(next_offset, at);
    let ack = serde_json::to_vec(&HubToNode::BlobAck {
        blob: blob.clone(),
        next_offset,
        complete: false,
    })
    .expect("json");
    let env = seal_one(&mut s.hc, &ack);
    hub_send_env(&mut s.hub_ws, &env).await;
    let next = match serde_json::from_slice(&peer_recv_msg(&mut s.peer_ws, &mut s.pc).await)
        .expect("hub frame")
    {
        HubToNode::BlobAck { next_offset, .. } => next_offset,
        other => panic!("expected BlobAck, got {other:?}"),
    };
    reader.seek(next).expect("seek");
    while let Some(c) = reader.next_blob_chunk(&blob).expect("read") {
        let got = as_put(&s.up(&up_msg(c)).await);
        assert!(spool.write_blob_chunk(&got).expect("spool write"));
    }

    let dest = recv_dir.path().join("blob.bin");
    let hex = spool.finish(&dest, &digest).expect("finish");
    check_dest(&dest, &src, &hex);
    relay.shutdown().await;
}

/// G3: the node pipelines 8 chunks; one is lost on the way. Each chunk behind it draws the same
/// `BlobAck { next_offset: <gap> }`; the node goes back once and ignores the rest, so the tail is
/// resent once, not once per pipelined chunk, and the blob completes.
#[tokio::test]
async fn pipelined_upload_with_one_lost_chunk_rewinds_once() {
    const PIPELINE: u64 = 8;
    const LOST: u64 = 5;
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let s = open_session(relay.local_addr(), &hub).await;
    let Session {
        mut hub_ws,
        mut peer_ws,
        mut pc,
        mut hc,
        ..
    } = s;
    let (send_dir, recv_dir) = (TempDir::new().expect("tmp"), TempDir::new().expect("tmp"));
    let src = make_file(&send_dir, 2 * 1024 * 1024 + 9, 3);
    let (digest, blob) = blob_of(&src);
    let total = std::fs::metadata(&src).expect("meta").len();
    let chunk = CHUNK_DATA_BYTES as u64;
    let chunks = total.div_ceil(chunk);

    // The hub: spool each chunk, answer every one with a `BlobAck`.
    let ack_blob = blob.clone();
    let recv_path = recv_dir.path().to_owned();
    let hub_task = tokio::spawn(async move {
        let mut spool = SpoolWriter::create(&recv_path, total, LIMIT).expect("spool");
        loop {
            let put = as_put(&hub_recv_msg(&mut hub_ws, &mut hc).await);
            let next_offset = match spool.write_blob_chunk(&put) {
                Ok(_) => spool.written(),
                Err(SpoolError::OutOfOrder { expected, .. }) => expected,
                Err(e) => panic!("hub spool: {e}"),
            };
            let complete = next_offset == total;
            let ack = serde_json::to_vec(&HubToNode::BlobAck {
                blob: ack_blob.clone(),
                next_offset,
                complete,
            })
            .expect("json");
            hub_send_msg(&mut hub_ws, &mut hc, &ack).await;
            if complete {
                return spool;
            }
        }
    });

    // The node: keep up to PIPELINE chunks past the last acknowledged byte in flight.
    let mut reader = ChunkReader::open(&src).expect("open");
    let mut cursor = AckCursor::new(0);
    let (mut sent, mut rewinds, mut ignored, mut lost) = (0u64, 0u32, 0u32, false);
    loop {
        while reader.offset() < total && reader.offset() < cursor.acked() + PIPELINE * chunk {
            let c = reader.next_blob_chunk(&blob).expect("read").expect("chunk");
            if !lost && c.offset == LOST * chunk {
                lost = true; // dropped on the way: the hub never sees it
                continue;
            }
            let env = seal_one(&mut pc, &up_msg(c));
            peer_send_env(&mut peer_ws, &env).await;
            sent += 1;
        }
        let (next_offset, complete) =
            match serde_json::from_slice(&peer_recv_msg(&mut peer_ws, &mut pc).await)
                .expect("hub frame")
            {
                HubToNode::BlobAck {
                    next_offset,
                    complete,
                    ..
                } => (next_offset, complete),
                other => panic!("expected BlobAck, got {other:?}"),
            };
        match cursor.on_ack(next_offset, complete) {
            AckStep::Complete => break,
            AckStep::Progress => {}
            AckStep::Rewind(at) => {
                rewinds += 1;
                reader.seek(at).expect("seek");
            }
            AckStep::Ignore => ignored += 1,
        }
    }
    assert!(lost);
    assert_eq!(rewinds, 1, "one rewind for one gap");
    assert_eq!(
        ignored,
        PIPELINE as u32 - 2,
        "the other answers behind the gap"
    );
    assert!(
        sent <= chunks + PIPELINE,
        "sent {sent} messages for {chunks} chunks: the tail went out more than once"
    );
    let spool = hub_task.await.expect("hub");
    let dest = recv_dir.path().join("blob.bin");
    let hex = spool.finish(&dest, &digest).expect("finish");
    check_dest(&dest, &src, &hex);
    relay.shutdown().await;
}

/// B2: 6 chunks are confirmed, then the receiver drops its spool and sends `BlobAck { next_offset: 0 }`.
/// Because `AckCursor` lowers its baseline to 0 on `Rewind(0)`, when chunk 3 is lost during the
/// pipelined replay the sender rewinds again to chunk 3 and completes with the right SHA-256.
#[tokio::test]
async fn reset_to_zero_then_lost_chunk_rewinds_again_and_completes() {
    const PIPELINE: u64 = 4;
    const RESET_AFTER: u64 = 6;
    const LOST_ON_REPLAY: u64 = 3;
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let s = open_session(relay.local_addr(), &hub).await;
    let Session {
        mut hub_ws,
        mut peer_ws,
        mut pc,
        mut hc,
        ..
    } = s;
    let (send_dir, recv_dir) = (TempDir::new().expect("tmp"), TempDir::new().expect("tmp"));
    let src = make_file(&send_dir, 10 * CHUNK_DATA_BYTES + 19, 7);
    let (digest, blob) = blob_of(&src);
    let total = std::fs::metadata(&src).expect("meta").len();
    let chunk = CHUNK_DATA_BYTES as u64;

    let ack_blob = blob.clone();
    let recv_path = recv_dir.path().to_owned();
    let hub_task = tokio::spawn(async move {
        let mut spool = SpoolWriter::create(&recv_path, total, LIMIT).expect("spool");
        let mut reset_done = false;
        loop {
            let put = as_put(&hub_recv_msg(&mut hub_ws, &mut hc).await);
            let next_offset = if !reset_done && spool.written() == RESET_AFTER * chunk {
                // Simulate receiver clearing its spool (e.g. resend mismatch) and resetting to 0.
                reset_done = true;
                spool = SpoolWriter::create(&recv_path, total, LIMIT).expect("fresh spool");
                0
            } else {
                match spool.write_blob_chunk(&put) {
                    Ok(_) => spool.written(),
                    Err(SpoolError::OutOfOrder { expected, .. }) => expected,
                    Err(e) => panic!("hub spool: {e}"),
                }
            };
            let complete = next_offset == total;
            let ack = serde_json::to_vec(&HubToNode::BlobAck {
                blob: ack_blob.clone(),
                next_offset,
                complete,
            })
            .expect("json");
            hub_send_msg(&mut hub_ws, &mut hc, &ack).await;
            if complete {
                return spool;
            }
        }
    });

    let mut reader = ChunkReader::open(&src).expect("open");
    let mut cursor = AckCursor::new(0);
    let (mut saw_reset, mut replayed_loss, mut rewinds) = (false, false, Vec::new());
    loop {
        while reader.offset() < total && reader.offset() < cursor.acked() + PIPELINE * chunk {
            let c = reader.next_blob_chunk(&blob).expect("read").expect("chunk");
            if saw_reset && !replayed_loss && c.offset == LOST_ON_REPLAY * chunk {
                replayed_loss = true;
                continue;
            }
            let env = seal_one(&mut pc, &up_msg(c));
            peer_send_env(&mut peer_ws, &env).await;
        }
        let (next_offset, complete) =
            match serde_json::from_slice(&peer_recv_msg(&mut peer_ws, &mut pc).await)
                .expect("hub frame")
            {
                HubToNode::BlobAck {
                    next_offset,
                    complete,
                    ..
                } => (next_offset, complete),
                other => panic!("expected BlobAck, got {other:?}"),
            };
        match cursor.on_ack(next_offset, complete) {
            AckStep::Complete => break,
            AckStep::Progress => {}
            AckStep::Rewind(at) => {
                rewinds.push(at);
                if at == 0 {
                    saw_reset = true;
                }
                reader.seek(at).expect("seek");
            }
            AckStep::Ignore => {}
        }
    }
    assert!(saw_reset && replayed_loss);
    assert_eq!(
        rewinds,
        vec![0, LOST_ON_REPLAY * chunk],
        "must rewind to 0 on reset, then rewind again to chunk 3 when chunk 3 is lost on replay"
    );
    let spool = hub_task.await.expect("hub");
    let dest = recv_dir.path().join("blob.bin");
    let hex = spool.finish(&dest, &digest).expect("finish");
    check_dest(&dest, &src, &hex);
    relay.shutdown().await;
}

/// B3: a final digest mismatch on the receiver drops the spool and answers `BlobAck { next_offset: 0 }`;
/// a sender sent back to 0 twice for the same blob without completing aborts with an error instead
/// of looping forever.
#[tokio::test]
async fn digest_mismatch_resets_to_zero_and_second_reset_aborts() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let s = open_session(relay.local_addr(), &hub).await;
    let Session {
        mut hub_ws,
        mut peer_ws,
        mut pc,
        mut hc,
        ..
    } = s;
    let (send_dir, recv_dir) = (TempDir::new().expect("tmp"), TempDir::new().expect("tmp"));
    let src = make_file(&send_dir, 3 * CHUNK_DATA_BYTES + 11, 9);
    let (_, blob) = blob_of(&src);
    let wrong_digest = [0xaa; 32]; // simulates persistent digest mismatch on the receiver
    let total = std::fs::metadata(&src).expect("meta").len();

    let ack_blob = blob.clone();
    let recv_path = recv_dir.path().to_owned();
    let hub_task = tokio::spawn(async move {
        let mut spool = SpoolWriter::create(&recv_path, total, LIMIT).expect("spool");
        let mut resets = 0u32;
        while resets < 2 {
            let put = as_put(&hub_recv_msg(&mut hub_ws, &mut hc).await);
            spool.write_blob_chunk(&put).expect("write");
            let (next_offset, complete) = if spool.written() == total {
                let dest = recv_path.join("blob.bin");
                match spool.finish(&dest, &wrong_digest) {
                    Ok(_) => panic!("wrong_digest unexpectedly matched"),
                    Err(SpoolError::DigestMismatch) => {
                        resets += 1;
                        spool = SpoolWriter::create(&recv_path, total, LIMIT).expect("new spool");
                        (0, false)
                    }
                    Err(e) => panic!("unexpected finish error: {e}"),
                }
            } else {
                (spool.written(), false)
            };
            let ack = serde_json::to_vec(&HubToNode::BlobAck {
                blob: ack_blob.clone(),
                next_offset,
                complete,
            })
            .expect("json");
            hub_send_msg(&mut hub_ws, &mut hc, &ack).await;
        }
        resets
    });

    let mut reader = ChunkReader::open(&src).expect("open");
    let mut cursor = AckCursor::new(0);
    let mut resets_to_zero = 0u32;
    let aborted = loop {
        let c = reader.next_blob_chunk(&blob).expect("read").expect("chunk");
        let env = seal_one(&mut pc, &up_msg(c));
        peer_send_env(&mut peer_ws, &env).await;
        let (next_offset, complete) =
            match serde_json::from_slice(&peer_recv_msg(&mut peer_ws, &mut pc).await)
                .expect("hub frame")
            {
                HubToNode::BlobAck {
                    next_offset,
                    complete,
                    ..
                } => (next_offset, complete),
                other => panic!("expected BlobAck, got {other:?}"),
            };
        match cursor.on_ack(next_offset, complete) {
            AckStep::Complete => break false,
            AckStep::Progress | AckStep::Ignore => {}
            AckStep::Rewind(0) => {
                resets_to_zero += 1;
                if resets_to_zero >= 2 {
                    break true;
                }
                reader.seek(0).expect("seek 0");
            }
            AckStep::Rewind(at) => reader.seek(at).expect("seek"),
        }
    };
    assert!(aborted, "second reset to 0 must abort instead of looping");
    assert_eq!(resets_to_zero, 2);
    assert_eq!(hub_task.await.expect("hub"), 2);
    assert!(!recv_dir.path().join("blob.bin").exists());
    relay.shutdown().await;
}
