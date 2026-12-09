//! Content-addressed blobs (`blob:<sha256>`) in `$UT_HOME/blobs`, moved in 64 KiB chunks (G3).
//!
//! Uploads append to `tmp/<sha>.part`; the final chunk is hashed incrementally from disk and renamed in
//! place, so a half-written or mismatched upload never appears under its name. Abandoned parts are
//! swept after a day. TODO(#353): switch to `SpoolWriter` / `sweep_stale` once it merges.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use sha2::{Digest, Sha256};
use ut_protocol::STREAM_CHUNK_BYTES;
use ut_protocol::api::types::BlobRef;
use ut_protocol::api::{ApiError, BlobChunk, ErrorCode};

use super::api_error;

/// Boxed: `ApiError` is large and these return on hot paths.
type BErr = Box<ApiError>;

fn ie<E: std::fmt::Display>(e: E) -> BErr {
    Box::new(super::internal(e))
}

/// Largest upload the hub accepts.
pub(crate) const MAX_BLOB_BYTES: u64 = 512 * 1024 * 1024;
/// A `.part` untouched this long is an abandoned upload.
const STALE_PART: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// Removes `.part` files not written to for `max_age`. Best effort.
pub(crate) fn sweep_stale(tmp: &Path, max_age: std::time::Duration) -> usize {
    let Ok(rd) = std::fs::read_dir(tmp) else {
        return 0;
    };
    let mut n = 0;
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("part") {
            continue;
        }
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age >= max_age);
        if old && std::fs::remove_file(&p).is_ok() {
            n += 1;
        }
    }
    n
}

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

/// `(blob, complete)`. Chunks must arrive in order; a repeated chunk (retry) must match what is on disk
/// and is then a no-op (a different body at the same offset is a conflict, not silently ignored).
pub(crate) fn put_chunk(
    dir: &Path,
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
    let data = B64
        .decode(data_b64)
        .map_err(|_| bad("data is not base64"))?;
    let end = offset
        .checked_add(data.len() as u64)
        .filter(|e| *e <= total && data.len() <= STREAM_CHUNK_BYTES)
        .ok_or_else(|| bad("chunk out of range"))?;
    let tmp = dir.join("tmp");
    std::fs::create_dir_all(&tmp).map_err(ie)?;
    let part = tmp.join(format!("{sha}.part"));
    if offset == 0 && !part.exists() {
        // A new upload is a good moment to clear out abandoned ones.
        sweep_stale(&tmp, STALE_PART);
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(&part)
        .map_err(ie)?;
    let len = f.metadata().map_err(ie)?.len();
    if offset > len {
        return Err(Box::new(api_error(
            ErrorCode::Conflict,
            format!("expected offset {len}"),
        )));
    }
    // Bytes already on disk must equal the resent ones; only the tail past `len` is appended.
    let overlap = (len.min(end) - offset) as usize;
    if overlap > 0 {
        let mut have = vec![0u8; overlap];
        f.seek(SeekFrom::Start(offset)).map_err(ie)?;
        f.read_exact(&mut have).map_err(ie)?;
        if have != data[..overlap] {
            return Err(Box::new(api_error(
                ErrorCode::Conflict,
                format!("chunk at {offset} differs from the one already stored"),
            )));
        }
    }
    if end > len {
        f.write_all(&data[overlap..]).map_err(ie)?;
    }
    let len = f.metadata().map_err(ie)?.len();
    drop(f);
    if len < total {
        return Ok((blob, false));
    }
    // Incremental hash from disk: never hold the whole blob in memory.
    let mut h = Sha256::new();
    let mut r = std::fs::File::open(&part).map_err(ie)?;
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    loop {
        let n = r.read(&mut buf).map_err(ie)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    if hex::encode(h.finalize()) != sha {
        let _ = std::fs::remove_file(&part);
        return Err(bad("sha256 mismatch; upload discarded"));
    }
    std::fs::rename(&part, final_path(dir, sha)).map_err(ie)?;
    Ok((blob, true))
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
