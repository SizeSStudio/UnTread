//! Content-addressed blobs (`blob:<sha256>`) in `$UT_HOME/blobs`, moved in 64 KiB chunks (G3).
//!
//! Uploads append to `tmp/<sha>.part`; the final chunk is hashed incrementally from disk and renamed in
//! place, so a half-written or mismatched upload never appears under its name.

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

/// `(blob, complete)`. Chunks must arrive in order; a repeated chunk (retry) is accepted as a no-op.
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
    if data.len() > STREAM_CHUNK_BYTES || offset + data.len() as u64 > total {
        return Err(bad("chunk out of range"));
    }
    let tmp = dir.join("tmp");
    std::fs::create_dir_all(&tmp).map_err(ie)?;
    let part = tmp.join(format!("{sha}.part"));
    let mut f = std::fs::OpenOptions::new()
        .create(true)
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
    if offset == len {
        f.write_all(&data).map_err(ie)?;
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
