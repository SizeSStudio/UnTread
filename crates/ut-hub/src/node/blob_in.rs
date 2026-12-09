//! Node → hub blobs (`NodeFrame::BlobPut`, G3): one `SpoolWriter` per `(node, blob)`, never shared
//! across nodes by digest alone (relay contract, *Large payloads*). Answers follow the contract:
//!
//! - appended → `BlobAck { next_offset: written }`; all bytes in and the digest matches → renamed
//!   into the blob store, `complete: true` (a blob already stored is complete at once);
//! - a chunk past what we have (one before it was lost) → nothing written, `next_offset: written`;
//! - a resend that differs, a changed `total`, a bad digest, a refusal (too large, bad ref) → the
//!   spool is dropped and the answer is `next_offset: 0` (a refusal stays refused at 0).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ut_protocol::api::BlobChunk;
use ut_protocol::api::types::{BlobRef, DeviceId};
use ut_protocol::relay_deploy::spool::{SpoolError, SpoolWriter, sweep_stale};

use crate::api::blobs::MAX_BLOB_BYTES;

/// In-progress uploads by node; dropped with the node's link.
pub(super) type Spools = Arc<Mutex<HashMap<(DeviceId, BlobRef), SpoolWriter>>>;

/// Spools a crash left behind are older than this.
const STALE: Duration = Duration::from_secs(24 * 3600);

fn lock(s: &Spools) -> std::sync::MutexGuard<'_, HashMap<(DeviceId, BlobRef), SpoolWriter>> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

fn digest_of(blob: &BlobRef) -> Option<[u8; 32]> {
    let hex = blob.0.strip_prefix("blob:")?;
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// One chunk; returns `(next_offset, complete)`. Blocking file I/O: call from `spawn_blocking`.
pub(super) fn put(dir: &Path, spools: &Spools, node: &DeviceId, chunk: &BlobChunk) -> (u64, bool) {
    let Some(digest) = digest_of(&chunk.blob) else {
        return (0, false);
    };
    let sha = &chunk.blob.0["blob:".len()..];
    let dest = dir.join(sha);
    if dest.exists() {
        return (chunk.total, true);
    }
    let key = (node.clone(), chunk.blob.clone());
    let mut map = lock(spools);
    if !map.contains_key(&key) {
        if chunk.offset != 0 {
            return (0, false);
        }
        if std::fs::create_dir_all(dir).is_err() {
            return (0, false);
        }
        if map.is_empty() {
            let _ = sweep_stale(dir, STALE);
        }
        match SpoolWriter::create(dir, chunk.total, MAX_BLOB_BYTES) {
            Ok(w) => {
                map.insert(key.clone(), w);
            }
            Err(_) => return (0, false),
        }
    }
    let Some(w) = map.get_mut(&key) else {
        return (0, false);
    };
    match w.write_blob_chunk(chunk) {
        Ok(_) => {}
        Err(SpoolError::OutOfOrder { expected, .. }) => return (expected, false),
        Err(_) => {
            map.remove(&key);
            return (0, false);
        }
    }
    if w.written() < w.total() {
        return (w.written(), false);
    }
    let Some(w) = map.remove(&key) else {
        return (0, false);
    };
    let total = w.total();
    match w.finish(&dest, &digest) {
        Ok(_) => (total, true),
        Err(_) => (0, false),
    }
}

/// Forget a node's half-done uploads (their temp files go with them).
pub(super) fn forget_node(spools: &Spools, node: &DeviceId) {
    lock(spools).retain(|(n, _), _| n != node);
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    use tempfile::TempDir;
    use ut_protocol::relay_deploy::to_hex;

    fn chunk(blob: &BlobRef, offset: u64, total: u64, data: &[u8]) -> BlobChunk {
        BlobChunk {
            blob: blob.clone(),
            offset,
            total,
            data: base64::engine::general_purpose::STANDARD.encode(data),
            done: offset + data.len() as u64 == total,
        }
    }

    #[test]
    fn in_order_gap_mismatch_and_isolation() {
        let dir = TempDir::new().unwrap();
        let spools = Spools::default();
        let body = vec![7u8; 100];
        let blob = BlobRef(format!("blob:{}", to_hex(&Sha256::digest(&body))));
        let (a, b) = (DeviceId("dev_a".into()), DeviceId("dev_b".into()));

        assert_eq!(
            put(dir.path(), &spools, &a, &chunk(&blob, 0, 100, &body[..40])),
            (40, false)
        );
        // A gap: nothing written, told where we are.
        assert_eq!(
            put(dir.path(), &spools, &a, &chunk(&blob, 80, 100, &body[80..])),
            (40, false)
        );
        // Another node's upload of the same digest starts from its own zero.
        assert_eq!(
            put(dir.path(), &spools, &b, &chunk(&blob, 40, 100, &body[40..])),
            (0, false)
        );
        // A resend that differs resets to 0.
        assert_eq!(
            put(dir.path(), &spools, &a, &chunk(&blob, 0, 100, &[9u8; 40])),
            (0, false)
        );
        assert_eq!(
            put(dir.path(), &spools, &a, &chunk(&blob, 0, 100, &body[..60])),
            (60, false)
        );
        assert_eq!(
            put(dir.path(), &spools, &a, &chunk(&blob, 60, 100, &body[60..])),
            (100, true)
        );
        assert_eq!(std::fs::read(dir.path().join(&blob.0[5..])).unwrap(), body);
        // Already stored: complete at once, whoever asks.
        assert_eq!(
            put(dir.path(), &spools, &b, &chunk(&blob, 0, 100, &body[..1])),
            (100, true)
        );
    }

    #[test]
    fn bad_digest_and_empty_blob() {
        let dir = TempDir::new().unwrap();
        let spools = Spools::default();
        let n = DeviceId("dev".into());
        let wrong = BlobRef(format!("blob:{}", "0".repeat(64)));
        assert_eq!(
            put(dir.path(), &spools, &n, &chunk(&wrong, 0, 3, b"abc")),
            (0, false)
        );
        let empty = BlobRef(format!("blob:{}", to_hex(&Sha256::digest(b""))));
        assert_eq!(
            put(dir.path(), &spools, &n, &chunk(&empty, 0, 0, b"")),
            (0, true)
        );
        assert_eq!(
            put(
                dir.path(),
                &spools,
                &n,
                &chunk(&BlobRef("x".into()), 0, 1, b"a")
            ),
            (0, false)
        );
    }
}
