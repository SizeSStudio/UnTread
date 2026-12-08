//! G3 over the relay: a >1 MiB file goes peer → relay → hub as 64 KiB chunks, each its own Noise
//! message, read and written through temp-file spools with incremental SHA-256 on both ends.

mod common;

use common::*;
use tempfile::TempDir;
use ut_protocol::STREAM_CHUNK_BYTES;
use ut_protocol::frame::ChannelId;
use ut_protocol::relay_deploy::spool::{
    ChunkReader, SPOOL_THRESHOLD_BYTES, SpoolWriter, sha256_file,
};

#[tokio::test]
async fn large_file_streams_through_spools_over_the_relay() {
    let hub = FakeHub::new("token");
    let relay = start_relay(&[&hub], test_limits()).await;
    let addr = relay.local_addr();
    let mut hub_ws = connect_hub(addr, &hub.id.0, &hub.token).await.expect("hub");
    let cid = ChannelId::random().expect("cid");
    let (mut ws, _) = connect_peer(addr, &hub.id, cid, None).await.expect("peer");
    let (mut pc, mut hc) = handshake(&mut hub_ws, &hub.kp, &mut ws, cid).await;

    let send_dir = TempDir::new().expect("tmp");
    let recv_dir = TempDir::new().expect("tmp");
    let src = send_dir.path().join("upload.bin");
    let data: Vec<u8> = (0..(5 * 1024 * 1024 / 2 + 77))
        .map(|i| (i * 13 % 251) as u8)
        .collect();
    std::fs::write(&src, &data).expect("write src");
    drop(data);

    let mut reader = ChunkReader::open(&src).expect("open");
    let total = reader.total();
    assert!(total > SPOOL_THRESHOLD_BYTES);
    let mut spool = SpoolWriter::create(recv_dir.path(), total, None).expect("spool");
    let mut chunks = 0usize;
    while let Some((offset, chunk)) = reader.next_chunk().expect("read") {
        // offset(8) | bytes: the receiver checks order itself, the relay only sees ciphertext.
        let mut msg = Vec::with_capacity(8 + chunk.len());
        msg.extend_from_slice(&offset.to_be_bytes());
        msg.extend_from_slice(chunk);
        peer_send_msg(&mut ws, &mut pc, &msg).await;
        let got = hub_recv_msg(&mut hub_ws, &mut hc).await;
        let off = u64::from_be_bytes(got[..8].try_into().expect("offset"));
        assert!(got.len() - 8 <= STREAM_CHUNK_BYTES);
        assert!(spool.write_chunk(off, &got[8..]).expect("spool write"));
        chunks += 1;
    }
    let sent = reader.digest();
    let dest = recv_dir.path().join("blob.bin");
    let hex = spool.finish(&dest).expect("finish");
    assert_eq!(chunks, (total as usize).div_ceil(STREAM_CHUNK_BYTES));
    assert_eq!(sha256_file(&dest).expect("hash"), sent);
    assert_eq!(hex.len(), 64);
    assert_eq!(std::fs::metadata(&dest).expect("meta").len(), total);
    relay.shutdown().await;
}
