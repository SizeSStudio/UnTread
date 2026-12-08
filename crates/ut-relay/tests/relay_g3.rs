//! G3 over the relay: >1 MiB files cross as chunk messages (one envelope each), read and written
//! through temp-file spools with incremental SHA-256 on both ends, in both directions, and across
//! a peer reconnect that resumes from what the receiver already has.

mod common;

use std::path::{Path, PathBuf};

use common::*;
use tempfile::TempDir;
use ut_protocol::frame::{ChannelId, Envelope, SecureChannel};
use ut_protocol::relay_deploy::link::LinkTag;
use ut_protocol::relay_deploy::spool::{
    CHUNK_DATA_BYTES, ChunkReader, SPOOL_THRESHOLD_BYTES, SpoolWriter, encode_chunk, parse_chunk,
    sha256_file,
};

const LIMIT: u64 = 64 * 1024 * 1024;

fn make_file(dir: &TempDir, len: usize, salt: usize) -> PathBuf {
    let p = dir.path().join("upload.bin");
    let data: Vec<u8> = (0..len).map(|i| ((i * 13 + salt) % 251) as u8).collect();
    std::fs::write(&p, data).expect("write src");
    p
}

/// Seals one message and checks it is exactly one envelope (chunk size fits a fragment).
fn seal_one(chan: &mut SecureChannel, msg: &[u8]) -> Envelope {
    let mut envs = chan.seal_message(msg).expect("seal");
    assert_eq!(envs.len(), 1, "a chunk message must be one envelope");
    envs.remove(0)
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

    async fn down(&mut self, msg: &[u8]) -> Vec<u8> {
        let env = seal_one(&mut self.hc, msg);
        hub_send_env(&mut self.hub_ws, &env).await;
        peer_recv_msg(&mut self.peer_ws, &mut self.pc).await
    }
}

/// Sends every chunk from the reader's current offset; the receiver spools them.
async fn pump(s: &mut Session, reader: &mut ChunkReader, spool: &mut SpoolWriter, upward: bool) {
    while let Some((offset, chunk)) = reader.next_chunk().expect("read") {
        let msg = encode_chunk(offset, chunk);
        let got = if upward {
            s.up(&msg).await
        } else {
            s.down(&msg).await
        };
        let (off, data) = parse_chunk(&got).expect("chunk");
        assert!(spool.write_chunk(off, data).expect("spool write"));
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
async fn peer_to_hub_with_the_digest_after_the_last_chunk() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let mut s = open_session(relay.local_addr(), &hub).await;
    let (send_dir, recv_dir) = (TempDir::new().expect("tmp"), TempDir::new().expect("tmp"));
    let src = make_file(&send_dir, 5 * 1024 * 1024 / 2 + 77, 0);

    let mut reader = ChunkReader::open(&src).expect("open");
    let total = reader.total();
    assert!(total > SPOOL_THRESHOLD_BYTES);
    let mut spool = SpoolWriter::create(recv_dir.path(), total, LIMIT).expect("spool");
    pump(&mut s, &mut reader, &mut spool, true).await;
    // The sender only knows the digest once it has read everything; it travels last.
    let digest = s.up(&reader.digest()).await;
    let dest = recv_dir.path().join("blob.bin");
    let hex = spool
        .finish(&dest, &digest.try_into().expect("32 bytes"))
        .expect("finish");
    check_dest(&dest, &src, &hex);
    relay.shutdown().await;
}

#[tokio::test]
async fn hub_to_peer_with_the_digest_up_front() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let mut s = open_session(relay.local_addr(), &hub).await;
    let (send_dir, recv_dir) = (TempDir::new().expect("tmp"), TempDir::new().expect("tmp"));
    let src = make_file(&send_dir, 3 * 1024 * 1024 + 5, 1);

    // e.g. a BlobPut that names the digest before the bytes.
    let digest: [u8; 32] = s
        .down(&sha256_file(&src).expect("hash"))
        .await
        .try_into()
        .expect("32 bytes");
    let mut reader = ChunkReader::open(&src).expect("open");
    let mut spool = SpoolWriter::create(recv_dir.path(), reader.total(), LIMIT).expect("spool");
    pump(&mut s, &mut reader, &mut spool, false).await;
    let dest = recv_dir.path().join("blob.bin");
    let hex = spool.finish(&dest, &digest).expect("finish");
    check_dest(&dest, &src, &hex);
    relay.shutdown().await;
}

#[tokio::test]
async fn transfer_resumes_from_written_after_the_peer_drops() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let addr = relay.local_addr();
    let mut s = open_session(addr, &hub).await;
    let (send_dir, recv_dir) = (TempDir::new().expect("tmp"), TempDir::new().expect("tmp"));
    let src = make_file(&send_dir, 4 * 1024 * 1024 + 1, 2);

    let mut reader = ChunkReader::open(&src).expect("open");
    let mut spool = SpoolWriter::create(recv_dir.path(), reader.total(), LIMIT).expect("spool");
    for _ in 0..10 {
        let (offset, chunk) = reader.next_chunk().expect("read").expect("chunk");
        let got = s.up(&encode_chunk(offset, chunk)).await;
        let (off, data) = parse_chunk(&got).expect("chunk");
        spool.write_chunk(off, data).expect("spool write");
    }
    // One more goes out, then the socket dies before the sender hears anything back.
    let (offset, chunk) = reader.next_chunk().expect("read").expect("chunk");
    let env = seal_one(&mut s.pc, &encode_chunk(offset, chunk));
    peer_send_env(&mut s.peer_ws, &env).await;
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
                let (off, data) = parse_chunk(&msg).expect("chunk");
                spool.write_chunk(off, data).expect("spool write");
            }
            LinkTag::Detached => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    let have = spool.written();
    assert!(have >= 10 * CHUNK_DATA_BYTES as u64);

    // Same token: same session and Noise state. The sender asks where to resume and backs up one
    // chunk further than needed: the repeat is checked against disk and ignored.
    let (peer_ws, again) = connect_peer(addr, &hub.id, s.cid, Some(&s.token))
        .await
        .expect("resume");
    assert_eq!(again, s.token);
    s.peer_ws = peer_ws;
    hub_expect(&mut s.hub_ws, LinkTag::Resumed, s.cid).await;
    reader.seek(have - CHUNK_DATA_BYTES as u64).expect("seek");
    let (offset, chunk) = reader.next_chunk().expect("read").expect("chunk");
    let got = s.up(&encode_chunk(offset, chunk)).await;
    let (off, data) = parse_chunk(&got).expect("chunk");
    assert!(!spool.write_chunk(off, data).expect("identical resend"));
    pump(&mut s, &mut reader, &mut spool, true).await;

    let digest = reader.digest();
    let dest = recv_dir.path().join("blob.bin");
    let hex = spool.finish(&dest, &digest).expect("finish");
    check_dest(&dest, &src, &hex);
    relay.shutdown().await;
}
