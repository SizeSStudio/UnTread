//! G3 large payloads (12 §7.2): local tools for the two ends of a transfer. **Not a wire format**
//! and not part of the frozen relay contract: what crosses the wire is the `/api/v1` and
//! `/node/v1` blob messages, JSON with an `offset` and base64 `data`:
//!
//! | direction | message | answer |
//! |---|---|---|
//! | client → hub | `ClientFrame::Write { command: Command::BlobPut { sha256, offset, total, data } }` | `WriteResult::BlobStored { complete }` |
//! | hub → client | `Query::BlobRead` → `QueryResult::BlobRead(BlobChunk)` | — |
//! | node → hub | `NodeFrame::BlobPut(BlobChunk)` | `HubToNode::BlobAck { next_offset, complete }` |
//! | hub → node | `NodeFrame::BlobGet { blob, offset }` → `HubToNode::Blob(BlobChunk)` | — |
//!
//! Anything over [`SPOOL_THRESHOLD_BYTES`] must go this way, so neither end holds the whole
//! payload in memory:
//!
//! - Sender: [`ChunkReader`] reads the file one chunk at a time (hashing as it goes) and
//!   [`ChunkReader::next_blob_chunk`] / [`encode_chunk`] turn a chunk into a message. A chunk
//!   is at most [`CHUNK_DATA_BYTES`], sized so one blob message (JSON, base64, the request frame
//!   around it) seals into exactly one Noise envelope: a lost envelope then loses a whole chunk,
//!   never half a message (see *Loss and reconciliation* in the module above).
//! - Receiver: [`SpoolWriter`] appends chunks ([`SpoolWriter::write_blob_chunk`] /
//!   [`parse_chunk`]) to an owner-only temp file in the destination's directory (isolated per
//!   `(device or session, blob)`, never shared across sessions by digest alone), hashes as it
//!   goes, and [`SpoolWriter::finish`] checks length and the expected SHA-256 (the blob is named by
//!   its digest, so it is known up front), fsyncs and renames into place. An unfinished spool
//!   deletes its temp file on drop; [`sweep_stale`] removes ones a crash left behind.
//!
//! An empty file yields no chunk ([`ChunkReader::next_blob_chunk`] returns `None` at once): the
//! sender sends the one message itself, `offset: 0, total: 0, data: "", done: true`; the receiver
//! creates a spool of total 0 and finishes it (the digest of nothing).
//!
//! # Resuming and gaps
//!
//! The protocol rule is in the module above (*Large payloads*); this is how the helpers carry it
//! out. The receiver takes chunks strictly in order:
//!
//! - a chunk at [`SpoolWriter::written`] is appended;
//! - a chunk wholly or partly before it (a resend) is compared with the bytes on disk: identical
//!   is a no-op (any new tail is appended), different is [`SpoolError::ResendMismatch`] — drop the
//!   upload and send the sender back to 0 (`/node/v1`: `BlobAck { next_offset: 0, complete: false }`;
//!   `/api/v1`: an error). A final [`SpoolError::DigestMismatch`] at `written == total` does the
//!   same;
//! - a chunk past it (one before it was lost) is [`SpoolError::OutOfOrder`]; nothing is written.
//!   `/node/v1`: answer `BlobAck { next_offset: written(), complete: false }`. `/api/v1`: answer
//!   the write with an error (`bad_request`; no offset, and never `conflict`).
//!
//! The sender may pipeline chunks and calls [`ChunkReader::seek`] to go back:
//!
//! - before sending the final (`done`) chunk, verify [`ChunkReader::digest`] matches the expected
//!   SHA-256; if the file changed, fail immediately and do not send the final chunk;
//! - after a resume, any `Resumed` on the hub side, or a request timeout: to the first chunk
//!   without an answer (then [`AckCursor::rewound`]);
//! - `/node/v1`: feed every `BlobAck` to an [`AckCursor`]; seek where it says
//!   [`AckStep::Rewind`] and ignore [`AckStep::Ignore`]. It rewinds once per gap/reset (lowering
//!   its baseline to `next_offset` so a reset to `0` still catches later gaps): the chunks
//!   pipelined behind a lost one each draw the same non-advancing `BlobAck`, and obeying every
//!   one would resend the tail again for each;
//! - `/api/v1`: on the first error reply, go back to the first chunk without a `BlobStored` and
//!   resend from there, each with a **new** `client_op_id` (the old one would replay the stored
//!   error; `BlobPut` is idempotent by digest and offset anyway); ignore errors for chunks sent
//!   before that rewind;
//! - if the first chunk resent after a rewind is rejected again, start over once from offset `0`;
//!   if offset `0` is also rejected — or if the same blob is sent back to `0` a second time
//!   without completing in between — fail the upload with an error (on `/node/v1`, surface via
//!   existing `CommandOutcome` / `AgentEvent::Error`).
//!
//! All I/O here is blocking (`std::fs`). From async code run it on a blocking thread
//! (`tokio::task::spawn_blocking`); `finish` fsyncs and can take milliseconds.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::STREAM_CHUNK_BYTES;
use crate::api::BlobChunk;
use crate::api::types::BlobRef;
use crate::frame::MAX_FRAGMENT_DATA_BYTES;

use super::to_hex;

/// Payloads above this size must stream through a spool instead of one in-memory buffer.
pub const SPOOL_THRESHOLD_BYTES: u64 = 1024 * 1024;
/// Raw bytes per chunk [`ChunkReader`] produces: base64 makes 61,440 B of it, leaving
/// [`CHUNK_MESSAGE_HEADROOM`] bytes of one Noise fragment for the JSON around it (field names,
/// ids, the 64-hex digest, offsets). A multiple of 3, so the base64 has no padding.
pub const CHUNK_DATA_BYTES: usize = 45 * 1024;
/// Room left in one fragment after a full chunk's base64; a whole blob message must fit in it.
pub const CHUNK_MESSAGE_HEADROOM: usize = MAX_FRAGMENT_DATA_BYTES - CHUNK_DATA_BYTES / 3 * 4;

const SPOOL_PREFIX: &str = ".ut-spool-";
const SPOOL_SUFFIX: &str = ".part";

const _: () = assert!(CHUNK_DATA_BYTES <= STREAM_CHUNK_BYTES && CHUNK_DATA_BYTES.is_multiple_of(3));
const _: () = assert!(CHUNK_MESSAGE_HEADROOM >= 2048);

/// Errors while spooling or reading a large payload.
#[derive(Debug, thiserror::Error)]
pub enum SpoolError {
    #[error("spool I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("payload of {total} bytes exceeds the {limit} byte limit")]
    TooLarge { total: u64, limit: u64 },
    #[error("chunk of {len} bytes exceeds {STREAM_CHUNK_BYTES}")]
    ChunkTooLarge { len: usize },
    #[error("chunk data is not base64")]
    BadChunk,
    #[error("chunk declares total {declared}, spool expects {total}")]
    TotalChanged { declared: u64, total: u64 },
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

/// A chunk's bytes as the `data` field of a blob message (standard base64, padded).
#[must_use]
pub fn encode_chunk(data: &[u8]) -> String {
    B64.encode(data)
}

/// The bytes of a blob message's `data` field; refuses more than [`STREAM_CHUNK_BYTES`] (the
/// protocol's per-chunk cap) before decoding anything.
pub fn parse_chunk(data: &str) -> Result<Vec<u8>, SpoolError> {
    if data.len() > STREAM_CHUNK_BYTES.div_ceil(3) * 4 {
        return Err(SpoolError::ChunkTooLarge {
            len: data.len() / 4 * 3,
        });
    }
    B64.decode(data).map_err(|_| SpoolError::BadChunk)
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

    /// Appends one chunk (rules in the module docs). Returns `false` when nothing new was
    /// written (an identical resend).
    pub fn write_chunk(&mut self, offset: u64, data: &[u8]) -> Result<bool, SpoolError> {
        if data.len() > STREAM_CHUNK_BYTES {
            return Err(SpoolError::ChunkTooLarge { len: data.len() });
        }
        let end = offset
            .checked_add(data.len() as u64)
            .filter(|end| *end <= self.total)
            .ok_or(SpoolError::PastTotal { total: self.total })?;
        if offset > self.written {
            return Err(SpoolError::OutOfOrder {
                offset,
                expected: self.written,
            });
        }
        // Whatever overlaps what is already on disk must match it byte for byte.
        let seen = usize::try_from(self.written - offset)
            .unwrap_or(usize::MAX)
            .min(data.len());
        if seen > 0 {
            self.check_resent(offset, &data[..seen])?;
        }
        let fresh = &data[seen..];
        if fresh.is_empty() {
            return Ok(false);
        }
        self.file.as_file_mut().write_all(fresh)?;
        self.hasher.update(fresh);
        self.written = end;
        Ok(true)
    }

    /// [`write_chunk`](Self::write_chunk) for a `BlobChunk` (`/node/v1` `BlobPut`, `/api/v1`
    /// `BlobRead`); its `total` must match the spool's.
    pub fn write_blob_chunk(&mut self, chunk: &BlobChunk) -> Result<bool, SpoolError> {
        if chunk.total != self.total {
            return Err(SpoolError::TotalChanged {
                declared: chunk.total,
                total: self.total,
            });
        }
        self.write_chunk(chunk.offset, &parse_chunk(&chunk.data)?)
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

/// Sending side: one chunk at a time, hashed as read (except from [`open_at`](Self::open_at)).
#[derive(Debug)]
pub struct ChunkReader {
    file: File,
    /// `None` for [`open_at`](Self::open_at) readers: they serve ranges and never hash.
    hasher: Option<Sha256>,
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
            hasher: Some(Sha256::new()),
            offset: 0,
            total,
            buf: vec![0u8; CHUNK_DATA_BYTES],
        })
    }

    /// Opens `path` positioned at `offset`, without hashing: for serving a download from where
    /// the receiver asks (`BlobGet { offset }`, `BlobRead { offset }`) without reading and hashing
    /// everything before it. [`seek`](Self::seek) then jumps directly and
    /// [`digest`](Self::digest) is `None`.
    pub fn open_at(path: &Path, offset: u64) -> Result<Self, SpoolError> {
        let mut file = File::open(path)?;
        let total = file.metadata()?.len();
        if offset > total {
            return Err(SpoolError::PastTotal { total });
        }
        file.seek(SeekFrom::Start(offset))?;
        Ok(Self {
            file,
            hasher: None,
            offset,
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
        if let Some(h) = &mut self.hasher {
            h.update(chunk);
        }
        Ok(Some((offset, chunk)))
    }

    /// Continues from `offset` (a receiver's [`SpoolWriter::written`] after a reconnect). On a
    /// hashing reader bytes before it are read and hashed again as needed, so
    /// [`digest`](Self::digest) stays the digest of the whole file; an
    /// [`open_at`](Self::open_at) reader jumps straight there.
    pub fn seek(&mut self, offset: u64) -> Result<(), SpoolError> {
        if offset > self.total {
            return Err(SpoolError::PastTotal { total: self.total });
        }
        if self.hasher.is_none() {
            self.file.seek(SeekFrom::Start(offset))?;
            self.offset = offset;
            return Ok(());
        }
        if offset < self.offset {
            self.file.seek(SeekFrom::Start(0))?;
            self.hasher = Some(Sha256::new());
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
            if let Some(h) = &mut self.hasher {
                h.update(&self.buf[..n]);
            }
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

    /// The next chunk as a `BlobChunk` for `blob` (`done` on the last one), or `None` at the end.
    /// An empty file has no chunk at all: `None` on the first call, so the caller sends the one
    /// `done` message itself (module docs).
    pub fn next_blob_chunk(&mut self, blob: &BlobRef) -> Result<Option<BlobChunk>, SpoolError> {
        let total = self.total;
        Ok(self.next_chunk()?.map(|(offset, data)| BlobChunk {
            blob: blob.clone(),
            offset,
            total,
            data: encode_chunk(data),
            done: offset + data.len() as u64 == total,
        }))
    }

    /// SHA-256 of the bytes read so far (the whole file once `offset() == total()`, e.g. right
    /// after reading the `done` chunk so the sender can self-check before sending it without
    /// consuming the reader). `None` for an [`open_at`](Self::open_at) reader.
    #[must_use]
    pub fn digest(&self) -> Option<[u8; 32]> {
        self.hasher.as_ref().map(|h| h.clone().finalize().into())
    }
}

/// What a sender does with one `/node/v1` `BlobAck` (see [`AckCursor`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckStep {
    /// The receiver moved on; keep sending.
    Progress,
    /// A chunk was lost (or the receiver reset): [`ChunkReader::seek`] here and send on.
    Rewind(u64),
    /// Another answer to a chunk sent behind the same gap; already handled.
    Ignore,
    /// The receiver has the whole payload.
    Complete,
}

/// Sender-side reading of `BlobAck`s for a pipelined upload: rewind once per gap.
///
/// A `BlobAck` whose `next_offset` is above the baseline (the highest `next_offset` since the
/// upload started, resumed, or last rewound) is progress. One that isn't means a gap or reset:
/// lower the baseline to `next_offset`, rewind there once, and ignore further `BlobAck`s that do
/// not advance past that baseline until one does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AckCursor {
    acked: u64,
    rewound: bool,
}

impl AckCursor {
    /// Starts at `offset`: 0, or where a resumed upload picks up.
    #[must_use]
    pub const fn new(offset: u64) -> Self {
        Self {
            acked: offset,
            rewound: false,
        }
    }

    /// Current baseline: highest `next_offset` acknowledged since start, resume, or last rewind.
    #[must_use]
    pub const fn acked(&self) -> u64 {
        self.acked
    }

    /// Reads one `BlobAck`.
    pub const fn on_ack(&mut self, next_offset: u64, complete: bool) -> AckStep {
        if complete {
            return AckStep::Complete;
        }
        if next_offset > self.acked {
            self.acked = next_offset;
            self.rewound = false;
            return AckStep::Progress;
        }
        if self.rewound {
            return AckStep::Ignore;
        }
        self.acked = next_offset;
        self.rewound = true;
        AckStep::Rewind(next_offset)
    }

    /// The sender went back on its own (resume, `Resumed`, timeout): answers to chunks sent
    /// before that don't trigger another rewind.
    pub const fn rewound(&mut self) {
        self.rewound = true;
    }
}

/// SHA-256 of a file, streamed (for `BlobPut` idempotency keys and verifying downloads).
pub fn sha256_file(path: &Path) -> Result<[u8; 32], SpoolError> {
    let mut r = ChunkReader::open(path)?;
    while r.next_chunk()?.is_some() {}
    Ok(r.digest().unwrap_or_default()) // `open` always hashes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::fragment_message;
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
        let blob = BlobRef(format!("blob:{}", to_hex(&want)));
        let mut chunks = 0;
        let mut done = false;
        while let Some(c) = r.next_blob_chunk(&blob).unwrap() {
            assert!(!done, "only the last chunk is done");
            done = c.done;
            let msg = serde_json::to_vec(&crate::node::NodeFrame::BlobPut(c.clone())).unwrap();
            assert_eq!(fragment_message(0, &msg).unwrap().len(), 1, "one envelope");
            assert!(w.write_blob_chunk(&c).unwrap());
            chunks += 1;
        }
        assert!(done);
        assert_eq!(chunks, data.len().div_ceil(CHUNK_DATA_BYTES));
        assert_eq!(r.digest(), Some(want));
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
        // A chunk past `written()` (one before it was lost) names where to resume.
        assert!(matches!(
            w.write_chunk(3 * c as u64 - 10, &[0; 10]),
            Err(SpoolError::OutOfOrder { expected, .. }) if expected == 2 * c as u64
        ));
        // A resend straddling `written()` (e.g. other chunk boundaries): the overlap is
        // compared, the new tail appended.
        let from = 2 * c - 100;
        assert!(w.write_chunk(from as u64, &data[from..from + 300]).unwrap());
        assert_eq!(w.written(), (from + 300) as u64);
        let mut bad = data[from..from + 400].to_vec();
        bad[0] ^= 1;
        assert!(matches!(
            w.write_chunk(from as u64, &bad),
            Err(SpoolError::ResendMismatch { .. })
        ));
        assert!(w.write_chunk(2 * c as u64, part(2)).unwrap());
        let dest = dir.path().join("d");
        w.finish(&dest, &sha(&data)).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
    }

    /// N8: every blob message, with the widest values its fields can take, seals into exactly
    /// one envelope at full chunk size, so a lost envelope loses a whole chunk and nothing else.
    #[test]
    fn a_full_chunk_blob_message_is_one_envelope() {
        use crate::api::types::ClientOpId;
        use crate::api::{ClientFrame, Command, HubFrame, QueryResult, Reply};
        use crate::node::{HubToNode, NodeFrame};

        let data = encode_chunk(&[0xff; CHUNK_DATA_BYTES]);
        let sha = "f".repeat(64);
        let chunk = BlobChunk {
            blob: BlobRef(format!("blob:{sha}")),
            offset: u64::MAX,
            total: u64::MAX,
            data: data.clone(),
            done: false,
        };
        let messages = [
            serde_json::to_vec(&ClientFrame::Write {
                id: u64::MAX,
                // Far longer than any client's op id (uuid-sized in practice).
                client_op_id: ClientOpId("o".repeat(256)),
                command: Command::BlobPut {
                    sha256: sha.clone(),
                    offset: u64::MAX,
                    total: u64::MAX,
                    data,
                },
            }),
            serde_json::to_vec(&HubFrame::Reply {
                id: u64::MAX,
                reply: Box::new(Reply::Ok {
                    result: QueryResult::BlobRead(chunk.clone()),
                }),
            }),
            serde_json::to_vec(&NodeFrame::BlobPut(chunk.clone())),
            serde_json::to_vec(&HubToNode::Blob(chunk)),
        ];
        for msg in messages {
            let msg = msg.unwrap();
            assert!(
                msg.len() + 1024 <= MAX_FRAGMENT_DATA_BYTES,
                "{} bytes leave under 1 KiB of headroom",
                msg.len()
            );
            assert_eq!(fragment_message(7, &msg).unwrap().len(), 1);
        }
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

        assert!(matches!(
            parse_chunk("not base64!"),
            Err(SpoolError::BadChunk)
        ));
        let huge = encode_chunk(&vec![0; STREAM_CHUNK_BYTES + 3]);
        assert!(matches!(
            parse_chunk(&huge),
            Err(SpoolError::ChunkTooLarge { .. })
        ));
        assert_eq!(parse_chunk(&encode_chunk(b"abc")).unwrap(), b"abc");

        // A blob chunk must agree with the spool on the total.
        let mut w = SpoolWriter::create(dir.path(), 10, NO_LIMIT).unwrap();
        let c = BlobChunk {
            blob: BlobRef("blob:x".into()),
            offset: 0,
            total: 11,
            data: encode_chunk(b"0123456789"),
            done: true,
        };
        assert!(matches!(
            w.write_blob_chunk(&c),
            Err(SpoolError::TotalChanged {
                declared: 11,
                total: 10
            })
        ));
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
        assert_eq!(r.digest(), Some(sha(&data)));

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
    #[test]
    fn open_at_serves_a_range_without_hashing() {
        let dir = TempDir::new().unwrap();
        let data = sample(3 * CHUNK_DATA_BYTES + 5);
        let src = write_src(&dir, &data);
        let at = 2 * CHUNK_DATA_BYTES as u64 + 7;
        let mut r = ChunkReader::open_at(&src, at).unwrap();
        assert_eq!(r.offset(), at);
        let blob = BlobRef("blob:x".into());
        let c = r.next_blob_chunk(&blob).unwrap().unwrap();
        assert_eq!(c.offset, at);
        let at = usize::try_from(at).unwrap();
        assert_eq!(parse_chunk(&c.data).unwrap(), &data[at..]);
        assert!(c.done);
        // Backwards jumps straight there too.
        r.seek(1).unwrap();
        let (off, chunk) = r.next_chunk().unwrap().unwrap();
        assert_eq!((off, chunk), (1, &data[1..=CHUNK_DATA_BYTES]));
        assert_eq!(r.digest(), None);
        assert!(matches!(
            ChunkReader::open_at(&src, data.len() as u64 + 1),
            Err(SpoolError::PastTotal { .. })
        ));
    }

    #[test]
    fn empty_file_has_no_chunk_and_the_caller_sends_done() {
        let dir = TempDir::new().unwrap();
        let src = write_src(&dir, b"");
        let mut r = ChunkReader::open(&src).unwrap();
        assert!(
            r.next_blob_chunk(&BlobRef("blob:e".into()))
                .unwrap()
                .is_none()
        );
        assert_eq!(r.digest(), Some(sha(b"")));
        let done = BlobChunk {
            blob: BlobRef("blob:e".into()),
            offset: 0,
            total: 0,
            data: String::new(),
            done: true,
        };
        let out = TempDir::new().unwrap();
        let mut w = SpoolWriter::create(out.path(), 0, NO_LIMIT).unwrap();
        assert!(!w.write_blob_chunk(&done).unwrap());
        let dest = out.path().join("empty.bin");
        w.finish(&dest, &sha(b"")).unwrap();
        assert_eq!(std::fs::metadata(&dest).unwrap().len(), 0);
    }

    #[test]
    fn ack_cursor_rewinds_once_per_gap() {
        let mut c = AckCursor::new(0);
        assert_eq!(c.on_ack(10, false), AckStep::Progress);
        assert_eq!(c.on_ack(20, false), AckStep::Progress);
        // Chunk at 20 lost; three pipelined behind it all answer 20.
        assert_eq!(c.on_ack(20, false), AckStep::Rewind(20));
        assert_eq!(c.on_ack(20, false), AckStep::Ignore);
        assert_eq!(c.on_ack(20, false), AckStep::Ignore);
        assert_eq!(c.on_ack(30, false), AckStep::Progress);
        // A later gap rewinds again.
        assert_eq!(c.on_ack(30, false), AckStep::Rewind(30));
        // A rewind of the sender's own (timeout) also absorbs stale answers.
        assert_eq!(c.on_ack(40, false), AckStep::Progress);
        c.rewound();
        assert_eq!(c.on_ack(40, false), AckStep::Ignore);
        assert_eq!(c.acked(), 40);
        assert_eq!(c.on_ack(40, true), AckStep::Complete);
    }

    /// B2: a rewind lowers the baseline to `next_offset`, so after a receiver reset to 0 a gap
    /// during the replay still triggers a rewind instead of being ignored against the old 6-chunk
    /// watermark.
    #[test]
    fn ack_cursor_lowers_baseline_on_rewind_to_zero() {
        let mut c = AckCursor::new(0);
        for i in 1..=6u64 {
            assert_eq!(c.on_ack(i * 10, false), AckStep::Progress);
        }
        assert_eq!(c.acked(), 60);
        // Receiver clears spool and sends the sender back to 0.
        assert_eq!(c.on_ack(0, false), AckStep::Rewind(0));
        assert_eq!(c.acked(), 0);
        // Another stale 0 behind the reset is ignored.
        assert_eq!(c.on_ack(0, false), AckStep::Ignore);
        // Replay advances chunks 0, 1, 2 (offsets 10, 20, 30) — all below the old 60 watermark.
        assert_eq!(c.on_ack(10, false), AckStep::Progress);
        assert_eq!(c.on_ack(20, false), AckStep::Progress);
        assert_eq!(c.on_ack(30, false), AckStep::Progress);
        // Chunk 3 is lost during replay: must rewind to 30 once, then ignore duplicates.
        assert_eq!(c.on_ack(30, false), AckStep::Rewind(30));
        assert_eq!(c.acked(), 30);
        assert_eq!(c.on_ack(30, false), AckStep::Ignore);
        assert_eq!(c.on_ack(40, false), AckStep::Progress);
        assert_eq!(c.on_ack(70, true), AckStep::Complete);
    }

    /// B3: the sender checks `ChunkReader::digest()` right after reading the final (`done`) chunk
    /// and before sending it. If the file changed on disk mid-upload, the mismatch is caught
    /// locally without consuming the reader (or sending the final chunk).
    #[test]
    fn sender_digest_self_check_catches_mid_upload_change_before_last_chunk() {
        let dir = TempDir::new().unwrap();
        let data = sample(3 * CHUNK_DATA_BYTES - 17);
        let src = write_src(&dir, &data);
        let expected = sha256_file(&src).unwrap();
        let blob = BlobRef(format!("blob:{}", to_hex(&expected)));

        // Clean file: digest matches right when `done == true`, and reader stays usable for seek.
        let mut clean = ChunkReader::open(&src).unwrap();
        let mut last = None;
        while let Some(c) = clean.next_blob_chunk(&blob).unwrap() {
            if c.done {
                assert_eq!(clean.digest(), Some(expected));
                last = Some(c);
            }
        }
        assert!(last.is_some());
        clean.seek(0).unwrap();
        assert_eq!(clean.offset(), 0);

        // File modified before the final chunk is read: self-check catches it before sending.
        let mut r = ChunkReader::open(&src).unwrap();
        let c0 = r.next_blob_chunk(&blob).unwrap().unwrap();
        assert!(!c0.done);
        let c1 = r.next_blob_chunk(&blob).unwrap().unwrap();
        assert!(!c1.done);
        let mut mutated = data;
        mutated[2 * CHUNK_DATA_BYTES + 10] ^= 0xff;
        std::fs::write(&src, &mutated).unwrap();
        let c2 = r.next_blob_chunk(&blob).unwrap().unwrap();
        assert!(c2.done);
        assert_ne!(
            r.digest(),
            Some(expected),
            "modified file must fail self-check before sending the done chunk"
        );
    }
}
