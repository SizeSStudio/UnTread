//! G3 large payloads (12 §7.2): anything over [`SPOOL_THRESHOLD_BYTES`] moves in chunks of at most
//! [`CHUNK_DATA_BYTES`] through a temp file with an incremental SHA-256, so neither end ever holds
//! the whole payload in memory. Works the same in both directions (peer → hub, hub → peer).
//!
//! - Sender: [`ChunkReader`] reads a file one chunk at a time and hashes as it goes; after a
//!   reconnect, [`ChunkReader::seek`] to the receiver's [`SpoolWriter::written`] and carry on.
//! - Wire: each chunk is one application message `offset(u64 BE) | bytes` ([`encode_chunk`],
//!   [`parse_chunk`]), sized so it seals into exactly one envelope. Length, digest and naming
//!   travel in the caller's own messages (e.g. `BlobPut`); the digest may come up front or with
//!   the last chunk.
//! - Receiver: [`SpoolWriter`] appends chunks to an owner-only temp file in the destination's
//!   directory, hashes as it goes, and [`SpoolWriter::finish`] checks length and the sender's
//!   digest (always required), fsyncs and renames into place. An unfinished spool deletes its temp
//!   file on drop; [`sweep_stale`] removes ones a crash left behind.
//!
//! Chunks must arrive in order. A resent chunk that was already written (e.g. after a reconnect)
//! is compared with what is on disk: identical is a no-op, different is an error.
//!
//! All I/O here is blocking (`std::fs`). From async code run it on a blocking thread
//! (`tokio::task::spawn_blocking`); `finish` fsyncs and can take milliseconds.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::STREAM_CHUNK_BYTES;
use crate::frame::MAX_FRAGMENT_DATA_BYTES;

use super::to_hex;

/// Payloads above this size must stream through a spool instead of one in-memory buffer.
pub const SPOOL_THRESHOLD_BYTES: u64 = 1024 * 1024;
/// `offset(u64 BE)` in front of each chunk message.
pub const CHUNK_HEADER_LEN: usize = 8;
/// Chunk size [`ChunkReader`] produces: header plus data fill one Noise fragment exactly, so one
/// chunk is one envelope (a full 64 KiB would spill a few bytes into a second one).
pub const CHUNK_DATA_BYTES: usize = MAX_FRAGMENT_DATA_BYTES - CHUNK_HEADER_LEN;

const SPOOL_PREFIX: &str = ".ut-spool-";
const SPOOL_SUFFIX: &str = ".part";

const _: () = assert!(CHUNK_DATA_BYTES <= STREAM_CHUNK_BYTES);

/// Errors while spooling or reading a large payload.
#[derive(Debug, thiserror::Error)]
pub enum SpoolError {
    #[error("spool I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("payload of {total} bytes exceeds the {limit} byte limit")]
    TooLarge { total: u64, limit: u64 },
    #[error("chunk of {len} bytes exceeds {STREAM_CHUNK_BYTES}")]
    ChunkTooLarge { len: usize },
    #[error("malformed chunk message")]
    BadChunk,
    #[error("chunk at offset {offset} out of order (expected {expected})")]
    OutOfOrder { offset: u64, expected: u64 },
    #[error("chunk ends past declared total {total}")]
    PastTotal { total: u64 },
    #[error("resent chunk at offset {offset} differs from the bytes already written")]
    ResendMismatch { offset: u64 },
    #[error("payload incomplete: {written} of {total} bytes")]
    Incomplete { written: u64, total: u64 },
    #[error("sha256 mismatch")]
    DigestMismatch,
}

/// `offset(u64 BE) | data`: one chunk as an application message.
#[must_use]
pub fn encode_chunk(offset: u64, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(CHUNK_HEADER_LEN + data.len());
    out.extend_from_slice(&offset.to_be_bytes());
    out.extend_from_slice(data);
    out
}

/// Splits a chunk message into `(offset, data)`.
pub fn parse_chunk(msg: &[u8]) -> Result<(u64, &[u8]), SpoolError> {
    let (head, data) = msg
        .split_first_chunk::<CHUNK_HEADER_LEN>()
        .ok_or(SpoolError::BadChunk)?;
    if data.len() > STREAM_CHUNK_BYTES {
        return Err(SpoolError::ChunkTooLarge { len: data.len() });
    }
    Ok((u64::from_be_bytes(*head), data))
}

/// Receiving side: temp file + running digest.
#[derive(Debug)]
pub struct SpoolWriter {
    file: NamedTempFile,
    hasher: Sha256,
    written: u64,
    total: u64,
}

impl SpoolWriter {
    /// Starts a spool of `total` bytes in `dir` (the destination's directory, so the final rename
    /// stays on one filesystem). `limit` is the largest payload the caller accepts; `total` comes
    /// from the sender, so it is checked before anything touches the disk.
    pub fn create(dir: &Path, total: u64, limit: u64) -> Result<Self, SpoolError> {
        if total > limit {
            return Err(SpoolError::TooLarge { total, limit });
        }
        // tempfile creates owner-only (0600 on Unix) files: payloads can be private.
        let file = tempfile::Builder::new()
            .prefix(SPOOL_PREFIX)
            .suffix(SPOOL_SUFFIX)
            .tempfile_in(dir)?;
        Ok(Self {
            file,
            hasher: Sha256::new(),
            written: 0,
            total,
        })
    }

    /// Bytes accepted so far; a reconnecting sender resumes from here.
    #[must_use]
    pub const fn written(&self) -> u64 {
        self.written
    }

    /// Declared payload length.
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.total
    }

    /// Appends one chunk. Returns `false` when it repeats bytes already written (checked equal).
    pub fn write_chunk(&mut self, offset: u64, data: &[u8]) -> Result<bool, SpoolError> {
        if data.len() > STREAM_CHUNK_BYTES {
            return Err(SpoolError::ChunkTooLarge { len: data.len() });
        }
        let end = offset
            .checked_add(data.len() as u64)
            .filter(|end| *end <= self.total)
            .ok_or(SpoolError::PastTotal { total: self.total })?;
        if offset != self.written {
            if end <= self.written {
                self.check_resent(offset, data)?;
                return Ok(false);
            }
            return Err(SpoolError::OutOfOrder {
                offset,
                expected: self.written,
            });
        }
        if data.is_empty() {
            return Ok(false);
        }
        self.file.as_file_mut().write_all(data)?;
        self.hasher.update(data);
        self.written = end;
        Ok(true)
    }

    fn check_resent(&mut self, offset: u64, data: &[u8]) -> Result<(), SpoolError> {
        let f = self.file.as_file_mut();
        let mut have = vec![0u8; data.len()];
        f.seek(SeekFrom::Start(offset))?;
        let read = f.read_exact(&mut have);
        f.seek(SeekFrom::Start(self.written))?;
        read?;
        if have != data {
            return Err(SpoolError::ResendMismatch { offset });
        }
        Ok(())
    }

    /// Checks length and the sender's `expect`ed SHA-256, fsyncs, and renames to `dest`
    /// (replacing it). Returns the lowercase-hex digest. On error the temp file is removed.
    pub fn finish(mut self, dest: &Path, expect: &[u8; 32]) -> Result<String, SpoolError> {
        if self.written != self.total {
            return Err(SpoolError::Incomplete {
                written: self.written,
                total: self.total,
            });
        }
        let digest: [u8; 32] = std::mem::take(&mut self.hasher).finalize().into();
        if digest != *expect {
            return Err(SpoolError::DigestMismatch);
        }
        self.file.as_file().sync_all()?;
        self.file
            .persist(dest)
            .map_err(|e| SpoolError::Io(e.error))?;
        Ok(to_hex(&digest))
    }
}

/// Removes spool temp files in `dir` last modified more than `older_than` ago (left by a crash or
/// a kill; a clean exit deletes its own). Call at startup for every spool directory; pass a
/// non-zero `older_than` if another process may be spooling into the same directory right now.
/// Returns how many files were removed.
pub fn sweep_stale(dir: &Path, older_than: Duration) -> io::Result<usize> {
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with(SPOOL_PREFIX) && name.ends_with(SPOOL_SUFFIX)) {
            continue;
        }
        let meta = entry.metadata()?;
        let age = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .unwrap_or_default();
        if meta.is_file() && age >= older_than {
            std::fs::remove_file(entry.path())?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Sending side: one chunk at a time, hashed as read.
#[derive(Debug)]
pub struct ChunkReader {
    file: File,
    hasher: Sha256,
    offset: u64,
    total: u64,
    buf: Vec<u8>,
}

impl ChunkReader {
    /// Opens `path`; `total` is its length at open time, and reading stops there even if the file
    /// grows.
    pub fn open(path: &Path) -> Result<Self, SpoolError> {
        let file = File::open(path)?;
        let total = file.metadata()?.len();
        Ok(Self {
            file,
            hasher: Sha256::new(),
            offset: 0,
            total,
            buf: vec![0u8; CHUNK_DATA_BYTES],
        })
    }

    #[must_use]
    pub const fn total(&self) -> u64 {
        self.total
    }

    /// Offset of the next chunk.
    #[must_use]
    pub const fn offset(&self) -> u64 {
        self.offset
    }

    /// Next `(offset, chunk)`, or `None` at the end. The slice is valid until the next call.
    pub fn next_chunk(&mut self) -> Result<Option<(u64, &[u8])>, SpoolError> {
        let want = usize::try_from(self.total - self.offset)
            .unwrap_or(usize::MAX)
            .min(self.buf.len());
        let filled = self.fill(want)?;
        if filled == 0 {
            return Ok(None);
        }
        let offset = self.offset;
        self.offset += filled as u64;
        let chunk = &self.buf[..filled];
        self.hasher.update(chunk);
        Ok(Some((offset, chunk)))
    }

    /// Continues from `offset` (a receiver's [`SpoolWriter::written`] after a reconnect). Bytes
    /// before it are read and hashed again as needed, so [`digest`](Self::digest) stays the
    /// digest of the whole file.
    pub fn seek(&mut self, offset: u64) -> Result<(), SpoolError> {
        if offset > self.total {
            return Err(SpoolError::PastTotal { total: self.total });
        }
        if offset < self.offset {
            self.file.seek(SeekFrom::Start(0))?;
            self.hasher = Sha256::new();
            self.offset = 0;
        }
        while self.offset < offset {
            let want = usize::try_from(offset - self.offset)
                .unwrap_or(usize::MAX)
                .min(self.buf.len());
            let n = self.fill(want)?;
            if n == 0 {
                return Err(SpoolError::Io(io::ErrorKind::UnexpectedEof.into()));
            }
            self.hasher.update(&self.buf[..n]);
            self.offset += n as u64;
        }
        Ok(())
    }

    fn fill(&mut self, want: usize) -> io::Result<usize> {
        let mut filled = 0;
        while filled < want {
            match self.file.read(&mut self.buf[filled..want])? {
                0 => break,
                n => filled += n,
            }
        }
        Ok(filled)
    }

    /// SHA-256 of the file; call after `next_chunk` returned `None`.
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
    use std::path::PathBuf;
    use tempfile::TempDir;

    const NO_LIMIT: u64 = u64::MAX;

    fn sample(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 % 251) as u8).collect()
    }

    fn sha(data: &[u8]) -> [u8; 32] {
        Sha256::digest(data).into()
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
                let n = e.as_ref().unwrap().file_name();
                let n = n.to_string_lossy();
                n.starts_with(SPOOL_PREFIX) && n.ends_with(SPOOL_SUFFIX)
            })
            .count()
    }

    #[test]
    fn over_1mib_round_trips_in_one_envelope_chunks_with_matching_digest() {
        let dir = TempDir::new().unwrap();
        let data = sample(3 * 1024 * 1024 + 123);
        let src = write_src(&dir, &data);
        let want = sha256_file(&src).unwrap();
        assert_eq!(want, sha(&data));

        let mut r = ChunkReader::open(&src).unwrap();
        assert!(r.total() > SPOOL_THRESHOLD_BYTES);
        let mut w = SpoolWriter::create(dir.path(), r.total(), NO_LIMIT).unwrap();
        let mut chunks = 0;
        while let Some((off, chunk)) = r.next_chunk().unwrap() {
            let msg = encode_chunk(off, chunk);
            assert!(
                msg.len() <= MAX_FRAGMENT_DATA_BYTES,
                "one fragment per chunk"
            );
            let (off2, data2) = parse_chunk(&msg).unwrap();
            assert!(w.write_chunk(off2, data2).unwrap());
            chunks += 1;
        }
        assert_eq!(chunks, data.len().div_ceil(CHUNK_DATA_BYTES));
        assert_eq!(r.digest(), want);
        let dest = dir.path().join("dest.bin");
        assert_eq!(w.finish(&dest, &want).unwrap(), to_hex(&want));
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        assert_eq!(tmp_files(&dir), 0);
    }

    #[test]
    fn resent_chunks_are_compared_and_gaps_are_refused() {
        let dir = TempDir::new().unwrap();
        let c = CHUNK_DATA_BYTES;
        let data = sample(3 * c);
        let mut w = SpoolWriter::create(dir.path(), data.len() as u64, NO_LIMIT).unwrap();
        let part = |i: usize| &data[i * c..(i + 1) * c];
        assert!(w.write_chunk(0, part(0)).unwrap());
        assert!(w.write_chunk(c as u64, part(1)).unwrap());
        // Identical resend: no-op, and the next write still lands at the end.
        assert!(!w.write_chunk(0, part(0)).unwrap());
        let mut forged = part(0).to_vec();
        forged[100] ^= 1;
        assert!(matches!(
            w.write_chunk(0, &forged),
            Err(SpoolError::ResendMismatch { offset: 0 })
        ));
        assert!(matches!(
            w.write_chunk(3 * c as u64 - 10, &[0; 10]),
            Err(SpoolError::OutOfOrder { .. })
        ));
        assert!(w.write_chunk(2 * c as u64, part(2)).unwrap());
        let dest = dir.path().join("d");
        w.finish(&dest, &sha(&data)).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
    }

    #[test]
    fn bad_input_is_refused_and_leaves_no_temp_file() {
        let dir = TempDir::new().unwrap();
        assert!(matches!(
            SpoolWriter::create(dir.path(), 11, 10),
            Err(SpoolError::TooLarge {
                total: 11,
                limit: 10
            })
        ));
        assert_eq!(tmp_files(&dir), 0);

        let mut w = SpoolWriter::create(dir.path(), 10, 10).unwrap();
        assert!(matches!(
            w.write_chunk(0, &vec![0; STREAM_CHUNK_BYTES + 1]),
            Err(SpoolError::ChunkTooLarge { .. })
        ));
        assert!(matches!(
            w.write_chunk(5, b"123456"),
            Err(SpoolError::PastTotal { .. })
        ));
        assert!(matches!(
            w.write_chunk(u64::MAX, b"1"),
            Err(SpoolError::PastTotal { .. })
        ));
        w.write_chunk(0, b"0123456789").unwrap();
        let dest = dir.path().join("d");
        // The digest is checked even when it only arrives at the end.
        assert!(matches!(
            w.finish(&dest, &[0; 32]),
            Err(SpoolError::DigestMismatch)
        ));
        assert!(!dest.exists());
        assert_eq!(tmp_files(&dir), 0);

        let mut w = SpoolWriter::create(dir.path(), 10, NO_LIMIT).unwrap();
        w.write_chunk(0, b"01234").unwrap();
        assert!(matches!(
            w.finish(&dest, &sha(b"01234")),
            Err(SpoolError::Incomplete { .. })
        ));
        assert_eq!(tmp_files(&dir), 0);

        let w = SpoolWriter::create(dir.path(), 10, NO_LIMIT).unwrap();
        assert_eq!(tmp_files(&dir), 1);
        drop(w);
        assert_eq!(tmp_files(&dir), 0);

        assert!(matches!(parse_chunk(&[0; 7]), Err(SpoolError::BadChunk)));
    }

    #[test]
    fn reader_seek_keeps_the_whole_file_digest() {
        let dir = TempDir::new().unwrap();
        let data = sample(5 * CHUNK_DATA_BYTES / 2);
        let src = write_src(&dir, &data);
        let mut r = ChunkReader::open(&src).unwrap();
        r.next_chunk().unwrap();
        r.next_chunk().unwrap();
        // Back to the middle of the first chunk, then forward past where we were.
        r.seek(100).unwrap();
        let (off, chunk) = r.next_chunk().unwrap().unwrap();
        assert_eq!((off, chunk), (100, &data[100..100 + CHUNK_DATA_BYTES]));
        r.seek(2 * CHUNK_DATA_BYTES as u64).unwrap();
        while r.next_chunk().unwrap().is_some() {}
        assert_eq!(r.digest(), sha(&data));

        let mut r = ChunkReader::open(&src).unwrap();
        assert!(matches!(
            r.seek(data.len() as u64 + 1),
            Err(SpoolError::PastTotal { .. })
        ));
    }

    #[test]
    fn sweep_removes_only_stale_spool_files() {
        let dir = TempDir::new().unwrap();
        let live = SpoolWriter::create(dir.path(), 1, NO_LIMIT).unwrap();
        // A crash leaves the temp file behind: simulate by keeping it past the writer.
        let (_, crashed) = live.file.keep().unwrap();
        std::fs::write(dir.path().join("keep.bin"), b"x").unwrap();
        let fresh = SpoolWriter::create(dir.path(), 1, NO_LIMIT).unwrap();
        assert_eq!(
            sweep_stale(dir.path(), Duration::from_secs(3600)).unwrap(),
            0
        );
        assert_eq!(sweep_stale(dir.path(), Duration::ZERO).unwrap(), 2);
        assert!(!crashed.exists());
        assert!(dir.path().join("keep.bin").exists());
        drop(fresh); // already swept; dropping must not panic
    }

    #[cfg(unix)]
    #[test]
    fn spool_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        let w = SpoolWriter::create(dir.path(), 1, NO_LIMIT).unwrap();
        let mode = std::fs::metadata(w.file.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
