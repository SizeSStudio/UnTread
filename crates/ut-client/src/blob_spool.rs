//! G3 streaming attachment spool & 64 KiB chunk reader (`docs/tech/12-rust-migration.md` §7.2 G3).
//!
//! Spools attachments to a temporary file while computing SHA-256 incrementally so large payloads
//! (>= 1 MiB) are never held as giant base64 strings in memory or persisted into `cache.json`.
//!
//! TODO(relay-#351/#353): replace this local `SpoolWriter`/`ChunkReader` with the shared helper
//! from relay PR #351/#353 once it merges into `refactor/rust-v030`.

use std::fs::File;
use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use thiserror::Error;
use ut_protocol::STREAM_CHUNK_BYTES;

/// Default per-attachment size ceiling (16 MiB, configurable on `DesktopAppState`).
pub const DEFAULT_MAX_ATTACHMENT_BYTES: u64 = 16 * 1024 * 1024;

/// Errors raised while spooling or chunk-reading an attachment blob.
#[derive(Debug, Error)]
pub enum SpoolError {
    #[error("附件读写失败：{0}")]
    Io(#[from] io::Error),
    #[error("附件大小 {actual} 字节超过上限 {limit} 字节")]
    TooLarge { actual: u64, limit: u64 },
    #[error("附件内容为空")]
    Empty,
}

/// Completed spooled attachment backed by an auto-cleaned temporary file on disk.
#[derive(Debug)]
pub struct SpooledBlob {
    file: NamedTempFile,
    pub sha256: String,
    pub total: u64,
}

impl SpooledBlob {
    /// Opens an independent [`ChunkReader`] streaming 64 KiB chunks from the spooled temp file.
    pub fn open_reader(&self) -> io::Result<ChunkReader> {
        let mut f = self.file.reopen()?;
        f.seek(SeekFrom::Start(0))?;
        Ok(ChunkReader {
            file: f,
            offset: 0,
            total: self.total,
        })
    }
}

/// Incremental streaming writer that spools an attachment to a temp file while computing SHA-256.
pub struct SpoolWriter {
    file: NamedTempFile,
    hasher: Sha256,
    written: u64,
    max_bytes: u64,
}

impl SpoolWriter {
    /// Creates a new temp-file spool writer enforcing `max_bytes`.
    pub fn new(max_bytes: u64) -> Result<Self, SpoolError> {
        let file = NamedTempFile::new()?;
        Ok(Self {
            file,
            hasher: Sha256::new(),
            written: 0,
            max_bytes,
        })
    }

    /// Appends a slice of bytes, updating the incremental SHA-256 and enforcing `max_bytes`.
    pub fn write_chunk(&mut self, bytes: &[u8]) -> Result<(), SpoolError> {
        let next = self.written.saturating_add(bytes.len() as u64);
        if next > self.max_bytes {
            return Err(SpoolError::TooLarge {
                actual: next,
                limit: self.max_bytes,
            });
        }
        self.file.write_all(bytes)?;
        self.hasher.update(bytes);
        self.written = next;
        Ok(())
    }

    /// Flushes the temp file and returns the finalized [`SpooledBlob`].
    pub fn finish(mut self) -> Result<SpooledBlob, SpoolError> {
        if self.written == 0 {
            return Err(SpoolError::Empty);
        }
        self.file.flush()?;
        let digest = self.hasher.finalize();
        let mut sha256 = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut sha256, "{b:02x}");
        }
        Ok(SpooledBlob {
            file: self.file,
            sha256,
            total: self.written,
        })
    }

    /// Streams an existing file on disk through a 64 KiB buffer into a [`SpooledBlob`]
    /// without loading the entire file into RAM.
    pub fn spool_from_path(path: &Path, max_bytes: u64) -> Result<SpooledBlob, SpoolError> {
        let meta = std::fs::metadata(path)?;
        if meta.len() > max_bytes {
            return Err(SpoolError::TooLarge {
                actual: meta.len(),
                limit: max_bytes,
            });
        }
        let mut src = File::open(path)?;
        let mut writer = Self::new(max_bytes)?;
        let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            writer.write_chunk(&buf[..n])?;
        }
        writer.finish()
    }

    /// Spools an in-memory buffer (e.g. pasted clipboard screenshot) in 64 KiB chunks.
    pub fn spool_from_bytes(bytes: &[u8], max_bytes: u64) -> Result<SpooledBlob, SpoolError> {
        if (bytes.len() as u64) > max_bytes {
            return Err(SpoolError::TooLarge {
                actual: bytes.len() as u64,
                limit: max_bytes,
            });
        }
        let mut writer = Self::new(max_bytes)?;
        for chunk in bytes.chunks(STREAM_CHUNK_BYTES) {
            writer.write_chunk(chunk)?;
        }
        writer.finish()
    }
}

/// Streaming 64 KiB chunk reader over a [`SpooledBlob`].
#[derive(Debug)]
pub struct ChunkReader {
    file: File,
    offset: u64,
    total: u64,
}

impl ChunkReader {
    /// Reads the next chunk (at most 64 KiB), returning `(offset, bytes)` or `None` at EOF.
    pub fn next_chunk(&mut self) -> io::Result<Option<(u64, Vec<u8>)>> {
        if self.offset >= self.total {
            return Ok(None);
        }
        let remaining = (self.total - self.offset) as usize;
        let to_read = remaining.min(STREAM_CHUNK_BYTES);
        let mut buf = vec![0u8; to_read];
        let mut filled = 0;
        while filled < to_read {
            let n = self.file.read(&mut buf[filled..])?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        if filled == 0 {
            return Ok(None);
        }
        buf.truncate(filled);
        let chunk_offset = self.offset;
        self.offset += filled as u64;
        Ok(Some((chunk_offset, buf)))
    }
}

/// Lightweight one-shot wakeup signal fired when a background spooling thread finishes.
#[derive(Debug, Clone, Default)]
pub struct UploadWakeup {
    ready: Arc<AtomicBool>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl UploadWakeup {
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks the background spool work ready and wakes any awaiting UI async task.
    pub fn notify(&self) {
        self.ready.store(true, Ordering::Release);
        if let Ok(mut guard) = self.waker.lock()
            && let Some(w) = guard.take()
        {
            w.wake();
        }
    }

    /// Returns a future resolving once [`Self::notify`] has been called.
    pub fn wait(&self) -> UploadWakeupFuture {
        UploadWakeupFuture {
            inner: self.clone(),
        }
    }
}

/// Future returned by [`UploadWakeup::wait`].
pub struct UploadWakeupFuture {
    inner: UploadWakeup,
}

impl Future for UploadWakeupFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.inner.ready.load(Ordering::Acquire) {
            return Poll::Ready(());
        }
        if let Ok(mut guard) = self.inner.waker.lock() {
            *guard = Some(cx.waker().clone());
        }
        if self.inner.ready.load(Ordering::Acquire) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expected_sha256_hex(bytes: &[u8]) -> String {
        let digest = Sha256::digest(bytes);
        let mut hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{b:02x}");
        }
        hex
    }

    #[test]
    fn spool_writer_rejects_streaming_over_limit_and_file_over_limit() {
        // Streaming write_chunk fails as soon as cumulative bytes exceed max_bytes.
        let mut writer = SpoolWriter::new(100).expect("new writer");
        writer.write_chunk(&[1u8; 60]).expect("first chunk fits");
        assert!(matches!(
            writer.write_chunk(&[2u8; 41]),
            Err(SpoolError::TooLarge {
                actual: 101,
                limit: 100
            })
        ));

        // spool_from_bytes and spool_from_path enforce max_bytes up front.
        assert!(matches!(
            SpoolWriter::spool_from_bytes(&[0xABu8; 101], 100),
            Err(SpoolError::TooLarge {
                actual: 101,
                limit: 100
            })
        ));
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("over.bin");
        std::fs::write(&path, vec![0xCDu8; 128]).expect("write file");
        assert!(matches!(
            SpoolWriter::spool_from_path(&path, 100),
            Err(SpoolError::TooLarge {
                actual: 128,
                limit: 100
            })
        ));
    }

    #[test]
    fn spool_writer_rejects_empty_file_empty_bytes_and_empty_finish() {
        assert!(matches!(
            SpoolWriter::new(1024).expect("new").finish(),
            Err(SpoolError::Empty)
        ));
        assert!(matches!(
            SpoolWriter::spool_from_bytes(&[], 1024),
            Err(SpoolError::Empty)
        ));
        let dir = tempfile::TempDir::new().expect("tempdir");
        let empty = dir.path().join("empty.bin");
        std::fs::write(&empty, []).expect("write empty");
        assert!(matches!(
            SpoolWriter::spool_from_path(&empty, 1024),
            Err(SpoolError::Empty)
        ));
    }

    #[test]
    fn chunk_reader_handles_exact_and_adjacent_64kib_boundaries_with_matching_sha256() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let cases = [
            (1usize, 1usize),
            (STREAM_CHUNK_BYTES - 1, 1),
            (STREAM_CHUNK_BYTES, 1),
            (STREAM_CHUNK_BYTES + 1, 2),
            (STREAM_CHUNK_BYTES * 2, 2),
            (STREAM_CHUNK_BYTES * 2 + 17, 3),
        ];

        for (idx, (size, expected_chunks)) in cases.into_iter().enumerate() {
            let payload: Vec<u8> = (0..size).map(|i| ((i * 31 + idx) % 251) as u8).collect();
            let path = dir.path().join(format!("boundary-{idx}.bin"));
            std::fs::write(&path, &payload).expect("write boundary file");

            let blob = SpoolWriter::spool_from_path(&path, DEFAULT_MAX_ATTACHMENT_BYTES)
                .expect("spool file");
            assert_eq!(blob.total, size as u64);
            assert_eq!(blob.sha256, expected_sha256_hex(&payload));

            let mut reader = blob.open_reader().expect("open reader");
            let mut reassembled = Vec::with_capacity(size);
            let mut chunks = 0usize;
            while let Some((offset, chunk)) = reader.next_chunk().expect("next chunk") {
                assert_eq!(offset, reassembled.len() as u64);
                assert!(!chunk.is_empty() && chunk.len() <= STREAM_CHUNK_BYTES);
                reassembled.extend_from_slice(&chunk);
                chunks += 1;
            }
            // Repeated EOF read stays None.
            assert!(reader.next_chunk().expect("eof").is_none());
            assert_eq!(chunks, expected_chunks);
            assert_eq!(reassembled, payload);
        }
    }
}
