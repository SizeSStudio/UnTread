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

/// One upload. Its own lock, so file writes and the final `fsync` never hold up other uploads;
/// `None` once finished or dropped.
type Slot = Arc<Mutex<Option<SpoolWriter>>>;

/// In-progress uploads keyed by `(device, session_id, blob)`.
///
/// Nodes use `session_id = 0` (single active link per node); `/api/v1` clients assign a monotonic
/// `session_id` per connection so a lingering old session exiting can never wipe a newer session's
/// upload for the same device. The per-device cap (`MAX_SPOOLS_PER_NODE`) is still enforced across
/// all sessions of the device.
pub(crate) type Spools = Arc<Mutex<HashMap<(DeviceId, u64, BlobRef), Slot>>>;

/// Typed outcome of [`put_checked`] so `/api/v1` maps each failure to an exact `ErrorCode`,
/// while `/node/v1` keeps its `(next_offset, complete)` wire contract via [`put`].
#[derive(Debug)]
pub(crate) enum PutError {
    InvalidRef,
    OutOfOrder { expected: u64 },
    TooManySpools,
    ResendMismatch,
    TotalChanged,
    DigestMismatch,
    Io(String),
}

/// Spools a crash left behind are older than this.
const STALE: Duration = Duration::from_secs(24 * 3600);

/// Uploads one node may have open at once (each holds a temp file and an fd). A node that keeps
/// starting and abandoning uploads gets `next_offset: 0` past this instead of filling the disk.
pub(crate) const MAX_SPOOLS_PER_NODE: usize = 4;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Drops `key` from the table if it still maps to `slot` (a newer upload may have replaced it).
fn remove_slot(spools: &Spools, key: &(DeviceId, u64, BlobRef), slot: &Slot) {
    let mut map = lock(spools);
    if map.get(key).is_some_and(|s| Arc::ptr_eq(s, slot)) {
        map.remove(key);
    }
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

/// One chunk; returns `(next_offset, complete)` or a typed [`PutError`].
/// Blocking file I/O: call from `spawn_blocking`.
pub(crate) fn put_checked(
    dir: &Path,
    spools: &Spools,
    device: &DeviceId,
    session_id: u64,
    chunk: &BlobChunk,
) -> Result<(u64, bool), PutError> {
    let Some(digest) = digest_of(&chunk.blob) else {
        return Err(PutError::InvalidRef);
    };
    let sha = &chunk.blob.0["blob:".len()..];
    let dest = dir.join(sha);
    if dest.exists() {
        return Ok((chunk.total, true));
    }
    let key = (device.clone(), session_id, chunk.blob.clone());
    let slot = {
        let mut map = lock(spools);
        if let Some(s) = map.get(&key) {
            s.clone()
        } else {
            if chunk.offset != 0 {
                return Err(PutError::OutOfOrder { expected: 0 });
            }
            if map.keys().filter(|(d, _, _)| d == device).count() >= MAX_SPOOLS_PER_NODE {
                return Err(PutError::TooManySpools);
            }
            if let Err(e) = std::fs::create_dir_all(dir) {
                return Err(PutError::Io(e.to_string()));
            }
            if map.is_empty() {
                let _ = sweep_stale(dir, STALE);
            }
            match SpoolWriter::create(dir, chunk.total, MAX_BLOB_BYTES) {
                Ok(w) => {
                    let s: Slot = Arc::new(Mutex::new(Some(w)));
                    map.insert(key.clone(), s.clone());
                    s
                }
                Err(e) => return Err(PutError::Io(e.to_string())),
            }
        }
    };
    let mut guard = lock(&slot);
    let Some(w) = guard.as_mut() else {
        return Err(PutError::OutOfOrder { expected: 0 });
    };
    match w.write_blob_chunk(chunk) {
        Ok(_) => {}
        Err(SpoolError::OutOfOrder { expected, .. }) => {
            return Err(PutError::OutOfOrder { expected });
        }
        Err(err) => {
            *guard = None;
            drop(guard);
            remove_slot(spools, &key, &slot);
            return Err(match err {
                SpoolError::ResendMismatch { .. } => PutError::ResendMismatch,
                SpoolError::TotalChanged { .. } => PutError::TotalChanged,
                other => PutError::Io(other.to_string()),
            });
        }
    }
    if w.written() < w.total() {
        return Ok((w.written(), false));
    }
    let Some(w) = guard.take() else {
        return Err(PutError::OutOfOrder { expected: 0 });
    };
    remove_slot(spools, &key, &slot);
    let total = w.total();
    match w.finish(&dest, &digest) {
        Ok(_) => Ok((total, true)),
        Err(SpoolError::DigestMismatch) => Err(PutError::DigestMismatch),
        Err(e) => Err(PutError::Io(e.to_string())),
    }
}

/// One chunk for `/node/v1`; returns `(next_offset, complete)`. Blocking file I/O: call from `spawn_blocking`.
pub(crate) fn put(dir: &Path, spools: &Spools, node: &DeviceId, chunk: &BlobChunk) -> (u64, bool) {
    match put_checked(dir, spools, node, 0, chunk) {
        Ok(res) => res,
        Err(PutError::OutOfOrder { expected }) => (expected, false),
        Err(_) => (0, false),
    }
}

/// Forget a node's half-done uploads (their temp files go with them).
pub(crate) fn forget_node(spools: &Spools, node: &DeviceId) {
    lock(spools).retain(|(n, _, _), _| n != node);
}

/// Forget only one client session's half-done uploads (leaving other sessions of the same device intact).
pub(crate) fn forget_session(spools: &Spools, device: &DeviceId, session_id: u64) {
    lock(spools).retain(|(d, s, _), _| !(d == device && *s == session_id));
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
    fn a_node_gets_a_bounded_number_of_open_uploads() {
        let dir = TempDir::new().unwrap();
        let spools = Spools::default();
        let (a, b) = (DeviceId("dev_a".into()), DeviceId("dev_b".into()));
        let body = |i: u8| vec![i; 10];
        let blob = |i: u8| BlobRef(format!("blob:{}", to_hex(&Sha256::digest(body(i)))));
        for i in 0..MAX_SPOOLS_PER_NODE as u8 {
            assert_eq!(
                put(
                    dir.path(),
                    &spools,
                    &a,
                    &chunk(&blob(i), 0, 10, &body(i)[..4])
                ),
                (4, false)
            );
        }
        let over = MAX_SPOOLS_PER_NODE as u8;
        assert_eq!(
            put(
                dir.path(),
                &spools,
                &a,
                &chunk(&blob(over), 0, 10, &body(over)[..4])
            ),
            (0, false),
            "past the cap a new upload is refused at 0"
        );
        // Other nodes have their own allowance.
        assert_eq!(
            put(
                dir.path(),
                &spools,
                &b,
                &chunk(&blob(over), 0, 10, &body(over)[..4])
            ),
            (4, false)
        );
        // Finishing one frees a place.
        assert_eq!(
            put(
                dir.path(),
                &spools,
                &a,
                &chunk(&blob(0), 4, 10, &body(0)[4..])
            ),
            (10, true)
        );
        assert_eq!(
            put(
                dir.path(),
                &spools,
                &a,
                &chunk(&blob(over), 0, 10, &body(over)[..4])
            ),
            (4, false)
        );
        forget_node(&spools, &a);
        assert_eq!(lock(&spools).len(), 1);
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
