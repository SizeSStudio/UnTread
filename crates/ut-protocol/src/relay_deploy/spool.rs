//! G3 large payloads (12 §7.2): anything over [`SPOOL_THRESHOLD_BYTES`] moves in
//! [`STREAM_CHUNK_BYTES`] chunks through a temp file with an incremental SHA-256, so neither end
//! ever holds the whole payload in memory.
//!
//! - Sender: [`ChunkReader`] reads a file 64 KiB at a time and hashes as it goes.
//! - Receiver: [`SpoolWriter`] appends chunks to a private temp file next to the destination,
//!   hashes as it goes, and on [`SpoolWriter::finish`] checks length + digest, fsyncs, and renames
//!   into place (atomic on one filesystem). An unfinished spool deletes its temp file on drop.
//!
//! Chunks must arrive in order; a resent chunk that was already written (same offset, same length,
//! e.g. after a reconnect) is accepted and ignored, so retries are idempotent.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::STREAM_CHUNK_BYTES;

use super::to_hex;

/// Payloads above this size must stream through a spool instead of one in-memory buffer.
pub const SPOOL_THRESHOLD_BYTES: u64 = 1024 * 1024;

/// Errors while spooling or reading a large payload.
#[derive(Debug, thiserror::Error)]
pub enum SpoolError {
    #[error("spool I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("chunk of {len} bytes exceeds {STREAM_CHUNK_BYTES}")]
    ChunkTooLarge { len: usize },
    #[error("chunk at offset {offset} out of order (expected {expected})")]
    OutOfOrder { offset: u64, expected: u64 },
    #[error("chunk ends past declared total {total}")]
    PastTotal { total: u64 },
    #[error("payload incomplete: {written} of {total} bytes")]
    Incomplete { written: u64, total: u64 },
    #[error("sha256 mismatch")]
    DigestMismatch,
    #[error("failed to generate temp file name")]
    Randomness,
}

/// Receiving side: temp file + running digest.
#[derive(Debug)]
pub struct SpoolWriter {
    file: Option<File>,
    tmp: PathBuf,
    hasher: Sha256,
    written: u64,
    total: u64,
    expect: Option<[u8; 32]>,
}

impl SpoolWriter {
    /// Starts a spool of `total` bytes in `dir` (use the destination's directory so the final
    /// rename stays on one filesystem). `expect` is the sender's SHA-256, when known up front.
    pub fn create(dir: &Path, total: u64, expect: Option<[u8; 32]>) -> Result<Self, SpoolError> {
        let mut rnd = [0u8; 8];
        getrandom::fill(&mut rnd).map_err(|_| SpoolError::Randomness)?;
        let tmp = dir.join(format!(".ut-spool-{}.part", to_hex(&rnd)));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Payloads can be private (screenshots, documents): owner-only from the first byte.
            opts.mode(0o600);
        }
        let file = opts.open(&tmp)?;
        Ok(Self {
            file: Some(file),
            tmp,
            hasher: Sha256::new(),
            written: 0,
            total,
            expect,
        })
    }

    /// Bytes accepted so far; a reconnecting sender resumes from here.
    #[must_use]
    pub const fn written(&self) -> u64 {
        self.written
    }

    /// Appends one chunk. Returns `false` when it was a duplicate of bytes already written.
    pub fn write_chunk(&mut self, offset: u64, data: &[u8]) -> Result<bool, SpoolError> {
        if data.len() > STREAM_CHUNK_BYTES {
            return Err(SpoolError::ChunkTooLarge { len: data.len() });
        }
        let len = data.len() as u64;
        let end = offset
            .checked_add(len)
            .ok_or(SpoolError::PastTotal { total: self.total })?;
        if end > self.total {
            return Err(SpoolError::PastTotal { total: self.total });
        }
        if offset != self.written {
            // Already-written chunk resent after a reconnect: accept, don't rewrite or rehash.
            if end <= self.written {
                return Ok(false);
            }
            return Err(SpoolError::OutOfOrder {
                offset,
                expected: self.written,
            });
        }
        let file = self.file.as_mut().ok_or(SpoolError::Incomplete {
            written: self.written,
            total: self.total,
        })?;
        file.write_all(data)?;
        self.hasher.update(data);
        self.written = end;
        Ok(true)
    }

    /// Verifies length and digest, fsyncs, and renames to `dest`. Returns the lowercase-hex SHA-256.
    pub fn finish(mut self, dest: &Path) -> Result<String, SpoolError> {
        if self.written != self.total {
            return Err(SpoolError::Incomplete {
                written: self.written,
                total: self.total,
            });
        }
        let digest: [u8; 32] = std::mem::take(&mut self.hasher).finalize().into();
        if self.expect.is_some_and(|want| want != digest) {
            return Err(SpoolError::DigestMismatch);
        }
        if let Some(file) = self.file.take() {
            file.sync_all()?;
        }
        std::fs::rename(&self.tmp, dest)?;
        // Renamed away: nothing left for Drop to clean.
        self.tmp = PathBuf::new();
        Ok(to_hex(&digest))
    }
}

impl Drop for SpoolWriter {
    fn drop(&mut self) {
        self.file.take();
        if !self.tmp.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

/// Sending side: one 64 KiB chunk at a time, hashed as read.
#[derive(Debug)]
pub struct ChunkReader {
    file: File,
    hasher: Sha256,
    offset: u64,
    total: u64,
    buf: Vec<u8>,
}

impl ChunkReader {
    /// Opens `path`; `total` is its length at open time.
    pub fn open(path: &Path) -> Result<Self, SpoolError> {
        let file = File::open(path)?;
        let total = file.metadata()?.len();
        Ok(Self {
            file,
            hasher: Sha256::new(),
            offset: 0,
            total,
            buf: vec![0u8; STREAM_CHUNK_BYTES],
        })
    }

    #[must_use]
    pub const fn total(&self) -> u64 {
        self.total
    }

    /// Next `(offset, chunk)`, or `None` at the end. The slice is valid until the next call.
    pub fn next_chunk(&mut self) -> Result<Option<(u64, &[u8])>, SpoolError> {
        let mut filled = 0;
        while filled < self.buf.len() {
            match self.file.read(&mut self.buf[filled..])? {
                0 => break,
                n => filled += n,
            }
        }
        if filled == 0 {
            return Ok(None);
        }
        let offset = self.offset;
        self.offset += filled as u64;
        let chunk = &self.buf[..filled];
        self.hasher.update(chunk);
        Ok(Some((offset, chunk)))
    }

    /// SHA-256 of everything read; call after `next_chunk` returned `None`.
    #[must_use]
    pub fn digest(self) -> [u8; 32] {
        self.hasher.finalize().into()
    }
}

/// SHA-256 of a file, streamed (for `BlobPut` idempotency keys and verifying downloads).
pub fn sha256_file(path: &Path) -> Result<[u8; 32], SpoolError> {
    let mut r = ChunkReader::open(path)?;
    while r.next_chunk()?.is_some() {}
    Ok(r.digest())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 % 251) as u8).collect()
    }

    fn write_src(dir: &TempDir, data: &[u8]) -> PathBuf {
        let p = dir.path().join("src.bin");
        std::fs::write(&p, data).unwrap();
        p
    }

    fn tmp_files(dir: &TempDir) -> usize {
        std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".part")
            })
            .count()
    }

    #[test]
    fn over_1mib_round_trips_in_64k_chunks_with_matching_digest() {
        let dir = TempDir::new().unwrap();
        let data = sample(3 * 1024 * 1024 + 123);
        let src = write_src(&dir, &data);
        let want = sha256_file(&src).unwrap();
        assert_eq!(want, <[u8; 32]>::from(Sha256::digest(&data)));

        let mut r = ChunkReader::open(&src).unwrap();
        assert!(r.total() > SPOOL_THRESHOLD_BYTES);
        let mut w = SpoolWriter::create(dir.path(), r.total(), Some(want)).unwrap();
        let mut chunks = 0;
        while let Some((off, chunk)) = r.next_chunk().unwrap() {
            assert!(chunk.len() <= STREAM_CHUNK_BYTES);
            assert!(w.write_chunk(off, chunk).unwrap());
            chunks += 1;
        }
        assert_eq!(chunks, data.len().div_ceil(STREAM_CHUNK_BYTES));
        assert_eq!(r.digest(), want);
        let dest = dir.path().join("dest.bin");
        assert_eq!(w.finish(&dest).unwrap(), to_hex(&want));
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        assert_eq!(tmp_files(&dir), 0);
    }

    #[test]
    fn resent_chunks_are_idempotent_and_gaps_are_refused() {
        let dir = TempDir::new().unwrap();
        let data = sample(3 * STREAM_CHUNK_BYTES);
        let mut w = SpoolWriter::create(dir.path(), data.len() as u64, None).unwrap();
        let c = |i: usize| &data[i * STREAM_CHUNK_BYTES..(i + 1) * STREAM_CHUNK_BYTES];
        assert!(w.write_chunk(0, c(0)).unwrap());
        assert!(!w.write_chunk(0, c(0)).unwrap());
        assert!(matches!(
            w.write_chunk(2 * STREAM_CHUNK_BYTES as u64, c(2)),
            Err(SpoolError::OutOfOrder { .. })
        ));
        assert!(w.write_chunk(STREAM_CHUNK_BYTES as u64, c(1)).unwrap());
        assert!(w.write_chunk(2 * STREAM_CHUNK_BYTES as u64, c(2)).unwrap());
        let dest = dir.path().join("d");
        w.finish(&dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
    }

    #[test]
    fn bad_input_is_refused_and_leaves_no_temp_file() {
        let dir = TempDir::new().unwrap();
        let mut w = SpoolWriter::create(dir.path(), 10, Some([0; 32])).unwrap();
        assert!(matches!(
            w.write_chunk(0, &vec![0; STREAM_CHUNK_BYTES + 1]),
            Err(SpoolError::ChunkTooLarge { .. })
        ));
        assert!(matches!(
            w.write_chunk(5, b"123456"),
            Err(SpoolError::PastTotal { .. })
        ));
        w.write_chunk(0, b"0123456789").unwrap();
        let dest = dir.path().join("d");
        assert!(matches!(w.finish(&dest), Err(SpoolError::DigestMismatch)));
        assert!(!dest.exists());
        assert_eq!(tmp_files(&dir), 0);

        let mut w = SpoolWriter::create(dir.path(), 10, None).unwrap();
        w.write_chunk(0, b"01234").unwrap();
        assert!(matches!(
            w.finish(&dest),
            Err(SpoolError::Incomplete { .. })
        ));
        assert_eq!(tmp_files(&dir), 0);

        let w = SpoolWriter::create(dir.path(), 10, None).unwrap();
        assert_eq!(tmp_files(&dir), 1);
        drop(w);
        assert_eq!(tmp_files(&dir), 0);
    }

    #[cfg(unix)]
    #[test]
    fn spool_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        let w = SpoolWriter::create(dir.path(), 1, None).unwrap();
        let mode = std::fs::metadata(&w.tmp).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
