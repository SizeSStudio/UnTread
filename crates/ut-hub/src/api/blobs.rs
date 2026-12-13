//! Content-addressed blobs (`blob:<sha256>`) in `$UT_HOME/blobs`, moved in 64 KiB chunks (G3).
//!
//! Uploads go through a per-(device, blob) `SpoolWriter` (`node::blob_in`, shared with node uploads):
//! hashed as written, renamed in place only when the digest matches, so a half-written or mismatched
//! upload never appears under its name.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ut_protocol::STREAM_CHUNK_BYTES;
use ut_protocol::api::types::{BlobRef, DeviceId};

use crate::node::blob_in::{PutError, Spools};
use ut_protocol::api::{ApiError, BlobChunk, ErrorCode};

use super::api_error;

/// Boxed: `ApiError` is large and these return on hot paths.
type BErr = Box<ApiError>;

fn ie<E: std::fmt::Display>(e: E) -> BErr {
    Box::new(super::internal(e))
}

/// Largest upload the hub accepts.
pub(crate) const MAX_BLOB_BYTES: u64 = 512 * 1024 * 1024;
fn valid_sha(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn blob_ref(sha: &str) -> BlobRef {
    BlobRef(format!("blob:{sha}"))
}

fn final_path(dir: &Path, sha: &str) -> PathBuf {
    dir.join(sha)
}

fn bad(msg: &str) -> BErr {
    Box::new(api_error(ErrorCode::BadRequest, msg))
}

/// `(blob, complete)`. Chunks go into this session's own spool for the blob (`node::blob_in`,
/// isolated per `(device, session_id, blob)` with a per-device cap of `MAX_SPOOLS_PER_NODE`),
/// never shared with other sessions or devices by digest. A resent chunk the spool already has is
/// a no-op; a gap or differing resend is a conflict; a digest mismatch (including 0-byte uploads)
/// is `BadRequest`; exceeding the device's concurrent spool cap is `Unavailable`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn put_chunk(
    dir: &Path,
    spools: &Spools,
    device: &DeviceId,
    session_id: u64,
    sha: &str,
    offset: u64,
    total: u64,
    data_b64: &str,
) -> Result<(BlobRef, bool), BErr> {
    if !valid_sha(sha) {
        return Err(bad("sha256 must be 64 lowercase hex"));
    }
    if total > MAX_BLOB_BYTES {
        return Err(bad("blob too large"));
    }
    let blob = blob_ref(sha);
    if final_path(dir, sha).exists() {
        return Ok((blob, true));
    }
    let len = B64
        .decode(data_b64)
        .map_err(|_| bad("data is not base64"))?
        .len();
    let end = offset
        .checked_add(len as u64)
        .filter(|e| *e <= total && len <= STREAM_CHUNK_BYTES)
        .ok_or_else(|| bad("chunk out of range"))?;
    let chunk = BlobChunk {
        blob: blob.clone(),
        offset,
        total,
        data: data_b64.to_owned(),
        done: end == total,
    };
    match crate::node::blob_in::put_checked(dir, spools, device, session_id, &chunk) {
        Ok((_, complete)) => Ok((blob, complete)),
        Err(PutError::OutOfOrder { expected }) => Err(Box::new(api_error(
            ErrorCode::Conflict,
            format!("expected offset {expected}"),
        ))),
        Err(PutError::ResendMismatch) => Err(Box::new(api_error(
            ErrorCode::Conflict,
            "resent chunk differs; upload discarded",
        ))),
        Err(PutError::TotalChanged) => Err(Box::new(api_error(
            ErrorCode::Conflict,
            "blob total changed; upload discarded",
        ))),
        Err(PutError::DigestMismatch) => Err(bad("sha256 mismatch; upload discarded")),
        Err(PutError::TooManySpools) => Err(Box::new(api_error(
            ErrorCode::Unavailable,
            "too many concurrent blob uploads for this device",
        ))),
        Err(PutError::InvalidRef) => Err(bad("sha256 must be 64 lowercase hex")),
        Err(PutError::Io(e)) => Err(ie(e)),
    }
}

/// The blob is complete in the store (uploads only appear under their name once the digest matched).
pub(crate) fn stored(dir: &Path, blob: &BlobRef) -> bool {
    blob.0
        .strip_prefix("blob:")
        .filter(|s| valid_sha(s))
        .is_some_and(|sha| final_path(dir, sha).is_file())
}

pub(crate) fn read_chunk(dir: &Path, blob: &BlobRef, offset: u64) -> Result<BlobChunk, BErr> {
    let Some(sha) = blob.0.strip_prefix("blob:").filter(|s| valid_sha(s)) else {
        return Err(bad("not a blob ref"));
    };
    let mut f = std::fs::File::open(final_path(dir, sha))
        .map_err(|_| Box::new(api_error(ErrorCode::NotFound, "no such blob")))?;
    let total = f.metadata().map_err(ie)?.len();
    if offset > total {
        return Err(bad("offset past end"));
    }
    f.seek(SeekFrom::Start(offset)).map_err(ie)?;
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES.min((total - offset) as usize)];
    f.read_exact(&mut buf).map_err(ie)?;
    let end = offset + buf.len() as u64;
    Ok(BlobChunk {
        blob: blob.clone(),
        offset,
        total,
        data: B64.encode(&buf),
        done: end >= total,
    })
}
