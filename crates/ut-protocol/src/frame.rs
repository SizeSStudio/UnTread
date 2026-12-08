//! Wire envelopes, >64 KiB fragmentation/reassembly, sliding replay window, and framed
//! Noise channel helpers (`docs/tech/12-rust-migration.md` §7.1, P4).

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use crate::PROTOCOL_VERSION;
use crate::noise::{
    NOISE_HASH_LEN, NOISE_MAX_MESSAGE_BYTES, NOISE_MAX_PLAINTEXT_BYTES, NoiseError, NoiseTransport,
};

/// Length of a channel pairing identifier in bytes (128-bit opaque token).
pub const CHANNEL_ID_LEN: usize = 16;

/// Fixed binary envelope header size: `version(4) | kind(1) | channel_id(16) | seq(8)`.
pub const ENVELOPE_HEADER_LEN: usize = 4 + 1 + CHANNEL_ID_LEN + 8;

/// Maximum serialized envelope size on the wire (`ENVELOPE_HEADER_LEN + 65_535`).
pub const MAX_ENVELOPE_BYTES: usize = ENVELOPE_HEADER_LEN + NOISE_MAX_MESSAGE_BYTES;

/// Fixed inner fragment header size: `msg_id(4) | frag_index(2) | frag_count(2)`.
pub const FRAGMENT_HEADER_LEN: usize = 8;

/// Maximum plaintext payload carried by a single fragment inside one Noise message.
///
/// Sits strictly below `STREAM_CHUNK_BYTES` (64 KiB) so every fragment encrypts within the
/// Noise 65,535-byte message bound, and any application payload over 64 KiB is split across
/// multiple fragments.
pub const MAX_FRAGMENT_DATA_BYTES: usize = NOISE_MAX_PLAINTEXT_BYTES - FRAGMENT_HEADER_LEN;

/// Default upper bound on a single reassembled application message (16 MiB).
pub const DEFAULT_MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Default maximum number of concurrently incomplete multi-fragment messages tracked.
pub const DEFAULT_MAX_INFLIGHT_MESSAGES: usize = 16;

/// Default sliding replay window width in sequence numbers.
pub const DEFAULT_REPLAY_WINDOW_SIZE: u64 = 1024;

/// Errors raised when parsing envelopes, reassembling fragments, checking replays, or sealing frames.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// Random bytes could not be sourced from the OS CSPRNG.
    #[error("failed to generate random channel id: {0}")]
    Randomness(String),

    /// Channel id string was not 32 lowercase hexadecimal characters.
    #[error("invalid channel id format")]
    InvalidChannelId,

    /// Wire buffer was shorter than the 29-byte envelope header.
    #[error("truncated envelope: {len} bytes (min {ENVELOPE_HEADER_LEN})")]
    TruncatedEnvelope { len: usize },

    /// Wire buffer or payload exceeded the maximum Noise envelope size.
    #[error("envelope too large: {len} bytes (max {max})")]
    EnvelopeTooLarge { len: usize, max: usize },

    /// Envelope protocol version does not match [`PROTOCOL_VERSION`].
    #[error("unsupported protocol version: {found} (expected {expected})")]
    UnsupportedVersion { found: u32, expected: u32 },

    /// Envelope kind discriminator byte was unrecognized.
    #[error("unknown envelope kind: 0x{0:02x}")]
    UnknownEnvelopeKind(u8),

    /// Envelope kind did not match what the caller expected (e.g. handshake vs transport).
    #[error("unexpected envelope kind: {found:?} (expected {expected:?})")]
    UnexpectedEnvelopeKind {
        found: EnvelopeKind,
        expected: EnvelopeKind,
    },

    /// Envelope belonged to a different channel than the bound connection.
    #[error("channel id mismatch")]
    ChannelMismatch,

    /// Replay window width was zero.
    #[error("replay window size must be at least 1")]
    InvalidReplayWindowSize,

    /// Sequence number was already authenticated and accepted.
    #[error("replayed duplicate sequence number {seq}")]
    ReplayDuplicate { seq: u64 },

    /// Sequence number fell behind the trailing edge of the replay window.
    #[error("sequence number {seq} is older than replay window floor {min_accepted}")]
    ReplayTooOld { seq: u64, min_accepted: u64 },

    /// Fragment header was truncated or had invalid `frag_index`/`frag_count`.
    #[error("malformed fragment: {0}")]
    InvalidFragment(&'static str),

    /// A fragment for an in-flight `msg_id` disagreed on `frag_count`.
    #[error("fragment count mismatch for message {msg_id}: expected {expected}, got {found}")]
    FragmentCountMismatch {
        msg_id: u32,
        expected: u16,
        found: u16,
    },

    /// Same `(msg_id, frag_index)` arrived more than once.
    #[error("duplicate fragment {frag_index} for message {msg_id}")]
    DuplicateFragment { msg_id: u32, frag_index: u16 },

    /// Reassembled message exceeded the configured byte limit or fragment count bound.
    #[error("message too large: {len} bytes (max {max})")]
    MessageTooLarge { len: usize, max: usize },

    /// Too many partial multi-fragment messages are simultaneously in flight.
    #[error("too many in-flight fragmented messages (max {max})")]
    TooManyInflightMessages { max: usize },

    /// Underlying Noise encryption or authentication failure.
    #[error(transparent)]
    Noise(#[from] NoiseError),
}

/// 128-bit channel pairing identifier routed by `ut-relay`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChannelId([u8; CHANNEL_ID_LEN]);

impl ChannelId {
    /// Generates a cryptographically random channel identifier.
    pub fn random() -> Result<Self, FrameError> {
        let mut bytes = [0u8; CHANNEL_ID_LEN];
        getrandom::fill(&mut bytes).map_err(|err| FrameError::Randomness(err.to_string()))?;
        Ok(Self(bytes))
    }

    /// Constructs a channel identifier from raw bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; CHANNEL_ID_LEN]) -> Self {
        Self(bytes)
    }

    /// Returns the raw 16-byte representation.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; CHANNEL_ID_LEN] {
        &self.0
    }
}

impl fmt::Display for ChannelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for ChannelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ChannelId({self})")
    }
}

impl FromStr for ChannelId {
    type Err = FrameError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() != CHANNEL_ID_LEN * 2 {
            return Err(FrameError::InvalidChannelId);
        }
        let raw = s.as_bytes();
        let mut out = [0u8; CHANNEL_ID_LEN];
        for (idx, slot) in out.iter_mut().enumerate() {
            let hi = decode_lower_hex(raw[idx * 2]).ok_or(FrameError::InvalidChannelId)?;
            let lo = decode_lower_hex(raw[idx * 2 + 1]).ok_or(FrameError::InvalidChannelId)?;
            *slot = (hi << 4) | lo;
        }
        Ok(Self(out))
    }
}

const fn decode_lower_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

/// Discriminator distinguishing Noise NK handshake frames from encrypted transport frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum EnvelopeKind {
    /// Noise NK handshake message (`seq` is handshake step 0 or 1).
    Handshake = 0x01,
    /// Noise NK encrypted transport ciphertext (`seq` is AEAD nonce checked by [`ReplayWindow`]).
    Transport = 0x02,
}

impl TryFrom<u8> for EnvelopeKind {
    type Error = FrameError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0x01 => Ok(Self::Handshake),
            0x02 => Ok(Self::Transport),
            other => Err(FrameError::UnknownEnvelopeKind(other)),
        }
    }
}

/// Unencrypted routing header of a wire [`Envelope`].
///
/// The relay inspects only this header to route ciphertext by `channel_id`; endpoints bind the
/// exact serialized header bytes into the Noise AEAD tag as associated data so the relay cannot
/// tamper with `version`, `kind`, `channel_id`, or `seq`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvelopeHeader {
    pub version: u32,
    pub kind: EnvelopeKind,
    pub channel_id: ChannelId,
    pub seq: u64,
}

impl EnvelopeHeader {
    /// Serializes the header into its canonical 29-byte big-endian wire representation.
    #[must_use]
    pub fn encode(&self) -> [u8; ENVELOPE_HEADER_LEN] {
        let mut out = [0u8; ENVELOPE_HEADER_LEN];
        out[0..4].copy_from_slice(&self.version.to_be_bytes());
        out[4] = self.kind as u8;
        out[5..21].copy_from_slice(self.channel_id.as_bytes());
        out[21..29].copy_from_slice(&self.seq.to_be_bytes());
        out
    }

    /// Parses and validates a 29-byte wire header from the prefix of `bytes`.
    pub fn decode(bytes: &[u8]) -> Result<Self, FrameError> {
        if bytes.len() < ENVELOPE_HEADER_LEN {
            return Err(FrameError::TruncatedEnvelope { len: bytes.len() });
        }
        let version = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if version != PROTOCOL_VERSION {
            return Err(FrameError::UnsupportedVersion {
                found: version,
                expected: PROTOCOL_VERSION,
            });
        }
        let kind = EnvelopeKind::try_from(bytes[4])?;
        let mut cid = [0u8; CHANNEL_ID_LEN];
        cid.copy_from_slice(&bytes[5..21]);
        let seq = u64::from_be_bytes([
            bytes[21], bytes[22], bytes[23], bytes[24], bytes[25], bytes[26], bytes[27], bytes[28],
        ]);
        Ok(Self {
            version,
            kind,
            channel_id: ChannelId(cid),
            seq,
        })
    }
}

/// Wire frame carrying a Noise handshake or transport ciphertext across `ut-relay`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    pub version: u32,
    pub kind: EnvelopeKind,
    pub channel_id: ChannelId,
    pub seq: u64,
    pub payload: Vec<u8>,
}

impl Envelope {
    /// Builds a validated v1 envelope carrying a Noise payload.
    pub fn new(
        kind: EnvelopeKind,
        channel_id: ChannelId,
        seq: u64,
        payload: Vec<u8>,
    ) -> Result<Self, FrameError> {
        if payload.len() > NOISE_MAX_MESSAGE_BYTES {
            return Err(FrameError::EnvelopeTooLarge {
                len: payload.len(),
                max: NOISE_MAX_MESSAGE_BYTES,
            });
        }
        Ok(Self {
            version: PROTOCOL_VERSION,
            kind,
            channel_id,
            seq,
            payload,
        })
    }

    /// Returns the envelope's header struct.
    #[must_use]
    pub const fn header(&self) -> EnvelopeHeader {
        EnvelopeHeader {
            version: self.version,
            kind: self.kind,
            channel_id: self.channel_id,
            seq: self.seq,
        }
    }

    /// Serializes the envelope to binary bytes for a single WebSocket binary frame.
    pub fn encode(&self) -> Result<Vec<u8>, FrameError> {
        if self.version != PROTOCOL_VERSION {
            return Err(FrameError::UnsupportedVersion {
                found: self.version,
                expected: PROTOCOL_VERSION,
            });
        }
        if self.payload.len() > NOISE_MAX_MESSAGE_BYTES {
            return Err(FrameError::EnvelopeTooLarge {
                len: self.payload.len(),
                max: NOISE_MAX_MESSAGE_BYTES,
            });
        }
        let mut out = Vec::with_capacity(ENVELOPE_HEADER_LEN + self.payload.len());
        out.extend_from_slice(&self.header().encode());
        out.extend_from_slice(&self.payload);
        Ok(out)
    }

    /// Parses a binary WebSocket message into an [`Envelope`].
    pub fn decode(bytes: &[u8]) -> Result<Self, FrameError> {
        if bytes.len() > MAX_ENVELOPE_BYTES {
            return Err(FrameError::EnvelopeTooLarge {
                len: bytes.len(),
                max: MAX_ENVELOPE_BYTES,
            });
        }
        let header = EnvelopeHeader::decode(bytes)?;
        Ok(Self {
            version: header.version,
            kind: header.kind,
            channel_id: header.channel_id,
            seq: header.seq,
            payload: bytes[ENVELOPE_HEADER_LEN..].to_vec(),
        })
    }

    /// Validates an opaque wire frame's bounds and routing header without copying its ciphertext.
    ///
    /// Used by `ut-relay` to enforce envelope invariants before forwarding raw binary frames.
    pub fn validate_wire_header(
        bytes: &[u8],
        expected_channel: ChannelId,
    ) -> Result<EnvelopeHeader, FrameError> {
        if bytes.len() > MAX_ENVELOPE_BYTES {
            return Err(FrameError::EnvelopeTooLarge {
                len: bytes.len(),
                max: MAX_ENVELOPE_BYTES,
            });
        }
        let header = EnvelopeHeader::decode(bytes)?;
        if header.channel_id != expected_channel {
            return Err(FrameError::ChannelMismatch);
        }
        Ok(header)
    }
}

/// Splits an arbitrary application payload into Noise-sized plaintext fragments.
///
/// Payloads up to [`MAX_FRAGMENT_DATA_BYTES`] produce a single fragment; larger payloads (including
/// anything above 64 KiB) are split into ordered chunks sharing `msg_id`.
pub fn fragment_message(msg_id: u32, payload: &[u8]) -> Result<Vec<Vec<u8>>, FrameError> {
    let chunk_count = if payload.is_empty() {
        1
    } else {
        payload.len().div_ceil(MAX_FRAGMENT_DATA_BYTES)
    };
    if chunk_count > usize::from(u16::MAX) {
        return Err(FrameError::MessageTooLarge {
            len: payload.len(),
            max: usize::from(u16::MAX) * MAX_FRAGMENT_DATA_BYTES,
        });
    }
    let frag_count = chunk_count as u16;

    if payload.is_empty() {
        let mut frag = Vec::with_capacity(FRAGMENT_HEADER_LEN);
        frag.extend_from_slice(&msg_id.to_be_bytes());
        frag.extend_from_slice(&0u16.to_be_bytes());
        frag.extend_from_slice(&1u16.to_be_bytes());
        return Ok(vec![frag]);
    }

    let mut out = Vec::with_capacity(chunk_count);
    for (idx, chunk) in payload.chunks(MAX_FRAGMENT_DATA_BYTES).enumerate() {
        let frag_index = idx as u16;
        let mut frag = Vec::with_capacity(FRAGMENT_HEADER_LEN + chunk.len());
        frag.extend_from_slice(&msg_id.to_be_bytes());
        frag.extend_from_slice(&frag_index.to_be_bytes());
        frag.extend_from_slice(&frag_count.to_be_bytes());
        frag.extend_from_slice(chunk);
        out.push(frag);
    }
    Ok(out)
}

#[derive(Debug)]
struct InflightMessage {
    frag_count: u16,
    received: usize,
    total_bytes: usize,
    slots: Vec<Option<Vec<u8>>>,
}

/// Reassembles decrypted inner fragments back into complete application messages.
///
/// Supports out-of-order fragment delivery within a message while bounding both per-message byte
/// size and concurrent in-flight message count.
#[derive(Debug)]
pub struct Reassembler {
    max_message_bytes: usize,
    max_inflight: usize,
    inflight: HashMap<u32, InflightMessage>,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::new()
    }
}

impl Reassembler {
    /// Creates a reassembler with default limits (16 MiB per message, 16 concurrent messages).
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_MAX_MESSAGE_BYTES, DEFAULT_MAX_INFLIGHT_MESSAGES)
    }

    /// Creates a reassembler with custom byte and concurrency bounds.
    #[must_use]
    pub fn with_limits(max_message_bytes: usize, max_inflight: usize) -> Self {
        Self {
            max_message_bytes,
            max_inflight: max_inflight.max(1),
            inflight: HashMap::new(),
        }
    }

    /// Returns the number of incomplete multi-fragment messages currently buffered.
    #[must_use]
    pub fn inflight_count(&self) -> usize {
        self.inflight.len()
    }

    /// Feeds one decrypted fragment; returns `Ok(Some(message))` once all parts have arrived.
    pub fn push(&mut self, fragment: &[u8]) -> Result<Option<Vec<u8>>, FrameError> {
        if fragment.len() < FRAGMENT_HEADER_LEN {
            return Err(FrameError::InvalidFragment("truncated fragment header"));
        }
        let msg_id = u32::from_be_bytes([fragment[0], fragment[1], fragment[2], fragment[3]]);
        let frag_index = u16::from_be_bytes([fragment[4], fragment[5]]);
        let frag_count = u16::from_be_bytes([fragment[6], fragment[7]]);
        let data = &fragment[FRAGMENT_HEADER_LEN..];

        if frag_count == 0 {
            return Err(FrameError::InvalidFragment("frag_count must be >= 1"));
        }
        if frag_index >= frag_count {
            return Err(FrameError::InvalidFragment("frag_index >= frag_count"));
        }
        if data.len() > MAX_FRAGMENT_DATA_BYTES {
            return Err(FrameError::InvalidFragment(
                "fragment data exceeds single Noise message limit",
            ));
        }

        // Fast path: single-fragment messages avoid touching the in-flight map.
        if frag_count == 1 {
            if data.len() > self.max_message_bytes {
                return Err(FrameError::MessageTooLarge {
                    len: data.len(),
                    max: self.max_message_bytes,
                });
            }
            return Ok(Some(data.to_vec()));
        }

        if !self.inflight.contains_key(&msg_id) {
            if self.inflight.len() >= self.max_inflight {
                return Err(FrameError::TooManyInflightMessages {
                    max: self.max_inflight,
                });
            }
            self.inflight.insert(
                msg_id,
                InflightMessage {
                    frag_count,
                    received: 0,
                    total_bytes: 0,
                    slots: vec![None; usize::from(frag_count)],
                },
            );
        }

        let entry = self
            .inflight
            .get_mut(&msg_id)
            .expect("inserted above if absent");
        if entry.frag_count != frag_count {
            return Err(FrameError::FragmentCountMismatch {
                msg_id,
                expected: entry.frag_count,
                found: frag_count,
            });
        }
        let slot = &mut entry.slots[usize::from(frag_index)];
        if slot.is_some() {
            return Err(FrameError::DuplicateFragment { msg_id, frag_index });
        }

        let new_total = entry.total_bytes.saturating_add(data.len());
        if new_total > self.max_message_bytes {
            self.inflight.remove(&msg_id);
            return Err(FrameError::MessageTooLarge {
                len: new_total,
                max: self.max_message_bytes,
            });
        }

        *slot = Some(data.to_vec());
        entry.received += 1;
        entry.total_bytes = new_total;

        if entry.received < usize::from(entry.frag_count) {
            return Ok(None);
        }

        let completed = self.inflight.remove(&msg_id).expect("entry present");
        let mut whole = Vec::with_capacity(completed.total_bytes);
        for chunk in completed.slots.into_iter().flatten() {
            whole.extend_from_slice(&chunk);
        }
        Ok(Some(whole))
    }
}

/// Sliding-window anti-replay filter (RFC 6479 ring bitmap).
///
/// Supports two-phase validation: call [`Self::check`] before AEAD decryption so replayed/stale
/// frames are rejected cheaply, and call [`Self::accept`] only after authentication succeeds so
/// unauthenticated spoofed sequence numbers cannot advance the window.
#[derive(Debug, Clone)]
pub struct ReplayWindow {
    initialized: bool,
    highest: u64,
    window_size: u64,
    bitmap: Vec<u64>,
}

impl Default for ReplayWindow {
    fn default() -> Self {
        Self::new(DEFAULT_REPLAY_WINDOW_SIZE).expect("default window size >= 1")
    }
}

impl ReplayWindow {
    /// Creates a replay window accepting sequence numbers within `[highest - window_size + 1, highest]`.
    pub fn new(window_size: u64) -> Result<Self, FrameError> {
        if window_size == 0 {
            return Err(FrameError::InvalidReplayWindowSize);
        }
        // Ring needs floor((W - 1) / 64) + 2 words so advancing into a new 64-bit aligned block
        // never aliases a word still holding active window bits.
        let num_words = usize::try_from((window_size - 1) / 64 + 2)
            .map_err(|_| FrameError::InvalidReplayWindowSize)?;
        Ok(Self {
            initialized: false,
            highest: 0,
            window_size,
            bitmap: vec![0u64; num_words],
        })
    }

    /// Returns the highest sequence number accepted so far, or `None` if empty.
    #[must_use]
    pub const fn highest_seq(&self) -> Option<u64> {
        if self.initialized {
            Some(self.highest)
        } else {
            None
        }
    }

    /// Checks whether `seq` would be accepted without mutating window state.
    pub fn check(&self, seq: u64) -> Result<(), FrameError> {
        if !self.initialized || seq > self.highest {
            return Ok(());
        }
        let diff = self.highest - seq;
        if diff >= self.window_size {
            let min_accepted = self.highest - self.window_size + 1;
            return Err(FrameError::ReplayTooOld { seq, min_accepted });
        }
        let (word_idx, bit_mask) = self.bit_pos(seq);
        if (self.bitmap[word_idx] & bit_mask) != 0 {
            return Err(FrameError::ReplayDuplicate { seq });
        }
        Ok(())
    }

    /// Validates and records `seq` in the sliding window.
    pub fn accept(&mut self, seq: u64) -> Result<(), FrameError> {
        self.check(seq)?;
        if !self.initialized {
            self.initialized = true;
            self.highest = seq;
            self.bitmap.fill(0);
            let (word_idx, bit_mask) = self.bit_pos(seq);
            self.bitmap[word_idx] = bit_mask;
            return Ok(());
        }

        if seq > self.highest {
            let shift = seq - self.highest;
            if shift >= self.window_size {
                self.bitmap.fill(0);
            } else {
                let old_word = self.highest / 64;
                let new_word = seq / 64;
                let num_words = self.bitmap.len() as u64;
                for w in (old_word + 1)..=new_word {
                    let idx = (w % num_words) as usize;
                    self.bitmap[idx] = 0;
                }
            }
            self.highest = seq;
        }

        let (word_idx, bit_mask) = self.bit_pos(seq);
        self.bitmap[word_idx] |= bit_mask;
        Ok(())
    }

    fn bit_pos(&self, seq: u64) -> (usize, u64) {
        let num_words = self.bitmap.len() as u64;
        let word_idx = ((seq / 64) % num_words) as usize;
        let bit_mask = 1u64 << (seq % 64);
        (word_idx, bit_mask)
    }
}

/// High-level authenticated, fragmented, replay-protected Noise NK channel bound to a [`ChannelId`].
#[derive(Debug)]
pub struct SecureChannel {
    channel_id: ChannelId,
    transport: NoiseTransport,
    replay_window: ReplayWindow,
    reassembler: Reassembler,
    next_msg_id: u32,
}

impl SecureChannel {
    /// Creates a secure channel with default replay window (1024) and reassembly limits (16 MiB).
    #[must_use]
    pub fn new(channel_id: ChannelId, transport: NoiseTransport) -> Self {
        Self::with_replay_window(channel_id, transport, ReplayWindow::default())
    }

    /// Creates a secure channel with an explicit replay window configuration.
    #[must_use]
    pub fn with_replay_window(
        channel_id: ChannelId,
        transport: NoiseTransport,
        replay_window: ReplayWindow,
    ) -> Self {
        Self {
            channel_id,
            transport,
            replay_window,
            reassembler: Reassembler::new(),
            next_msg_id: 0,
        }
    }

    /// Returns the bound channel identifier.
    #[must_use]
    pub const fn channel_id(&self) -> ChannelId {
        self.channel_id
    }

    /// Returns the 32-byte Noise handshake hash (`h`).
    #[must_use]
    pub const fn handshake_hash(&self) -> &[u8; NOISE_HASH_LEN] {
        self.transport.handshake_hash()
    }

    /// Fragments and encrypts `plaintext` into one or more transport [`Envelope`]s.
    ///
    /// Each envelope's 29-byte header is authenticated as AEAD associated data.
    pub fn seal_message(&mut self, plaintext: &[u8]) -> Result<Vec<Envelope>, FrameError> {
        let msg_id = self.next_msg_id;
        self.next_msg_id = self.next_msg_id.wrapping_add(1);

        let fragments = fragment_message(msg_id, plaintext)?;
        let mut envelopes = Vec::with_capacity(fragments.len());
        let channel_id = self.channel_id;
        for frag in fragments {
            let (seq, ciphertext) = self.transport.encrypt_with_ad(
                |nonce| {
                    EnvelopeHeader {
                        version: PROTOCOL_VERSION,
                        kind: EnvelopeKind::Transport,
                        channel_id,
                        seq: nonce,
                    }
                    .encode()
                },
                &frag,
            )?;
            envelopes.push(Envelope::new(
                EnvelopeKind::Transport,
                channel_id,
                seq,
                ciphertext,
            )?);
        }
        Ok(envelopes)
    }

    /// Authenticates, replay-checks, decrypts, and reassembles an incoming transport [`Envelope`].
    ///
    /// Returns `Ok(Some(plaintext))` when the final fragment of a message arrives, or `Ok(None)`
    /// while waiting for remaining fragments.
    pub fn open_envelope(&mut self, envelope: &Envelope) -> Result<Option<Vec<u8>>, FrameError> {
        if envelope.version != PROTOCOL_VERSION {
            return Err(FrameError::UnsupportedVersion {
                found: envelope.version,
                expected: PROTOCOL_VERSION,
            });
        }
        if envelope.kind != EnvelopeKind::Transport {
            return Err(FrameError::UnexpectedEnvelopeKind {
                found: envelope.kind,
                expected: EnvelopeKind::Transport,
            });
        }
        if envelope.channel_id != self.channel_id {
            return Err(FrameError::ChannelMismatch);
        }

        // Phase 1: reject duplicate or stale sequence numbers before paying AEAD cost.
        self.replay_window.check(envelope.seq)?;

        // Phase 2: authenticate header (AD) + ciphertext at `envelope.seq`.
        let header_ad = envelope.header().encode();
        let fragment =
            self.transport
                .decrypt_with_ad(envelope.seq, &header_ad, &envelope.payload)?;

        // Phase 3: commit to replay window only after AEAD verification succeeded.
        self.replay_window.accept(envelope.seq)?;

        // Phase 4: reassemble fragmented application payload.
        self.reassembler.push(&fragment)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::STREAM_CHUNK_BYTES;
    use crate::noise::{NoiseHandshake, StaticKeypair};

    fn make_paired_channels(window_size: u64) -> (SecureChannel, SecureChannel) {
        let channel_id = ChannelId::random().expect("channel id");
        let hub_kp = StaticKeypair::generate().expect("keygen");
        let mut init = NoiseHandshake::new_initiator(hub_kp.public_key()).expect("init");
        let mut resp = NoiseHandshake::new_responder(&hub_kp).expect("resp");

        let m1 = init.write_message(&[]).expect("m1");
        resp.read_message(&m1).expect("read m1");
        let m2 = resp.write_message(&[]).expect("m2");
        init.read_message(&m2).expect("read m2");

        let client = SecureChannel::with_replay_window(
            channel_id,
            init.into_transport().expect("init tx"),
            ReplayWindow::new(window_size).expect("window"),
        );
        let hub = SecureChannel::with_replay_window(
            channel_id,
            resp.into_transport().expect("resp tx"),
            ReplayWindow::new(window_size).expect("window"),
        );
        (client, hub)
    }

    #[test]
    fn envelope_roundtrip_and_header_validation() {
        let cid = ChannelId::random().expect("cid");
        let parsed: ChannelId = cid.to_string().parse().expect("parse hex");
        assert_eq!(cid, parsed);

        let env = Envelope::new(EnvelopeKind::Transport, cid, 42, vec![1, 2, 3, 4]).expect("env");
        let wire = env.encode().expect("encode");
        assert_eq!(wire.len(), ENVELOPE_HEADER_LEN + 4);

        let header = Envelope::validate_wire_header(&wire, cid).expect("validate");
        assert_eq!(header.version, PROTOCOL_VERSION);
        assert_eq!(header.kind, EnvelopeKind::Transport);
        assert_eq!(header.channel_id, cid);
        assert_eq!(header.seq, 42);

        let decoded = Envelope::decode(&wire).expect("decode");
        assert_eq!(decoded, env);

        let other_cid = ChannelId::from_bytes([0xff; CHANNEL_ID_LEN]);
        assert!(matches!(
            Envelope::validate_wire_header(&wire, other_cid),
            Err(FrameError::ChannelMismatch)
        ));
    }

    #[test]
    fn fragment_and_reassemble_over_64kib_and_over_1mib() {
        // Just over 64 KiB must split into multiple fragments.
        let payload_65k: Vec<u8> = (0..(STREAM_CHUNK_BYTES + 123))
            .map(|i| (i % 251) as u8)
            .collect();
        let frags = fragment_message(7, &payload_65k).expect("fragment 65k");
        assert_eq!(frags.len(), 2);
        let mut r = Reassembler::new();
        // Deliver out of order to verify index-based reassembly.
        assert_eq!(r.push(&frags[1]).expect("push 1"), None);
        assert_eq!(r.push(&frags[0]).expect("push 0"), Some(payload_65k));
        assert_eq!(r.inflight_count(), 0);

        // Over 1 MiB payload round-trip.
        let payload_big: Vec<u8> = (0..(1024 * 1024 + 4096))
            .map(|i| ((i * 31) % 256) as u8)
            .collect();
        let frags_big = fragment_message(8, &payload_big).expect("fragment >1MiB");
        assert!(frags_big.len() >= 17);
        let mut out = None;
        for frag in &frags_big {
            out = r.push(frag).expect("push frag");
        }
        assert_eq!(out, Some(payload_big));
        assert_eq!(r.inflight_count(), 0);
    }

    #[test]
    fn empty_payload_fragments_and_reassembles() {
        let frags = fragment_message(0, &[]).expect("empty");
        assert_eq!(frags.len(), 1);
        let mut r = Reassembler::new();
        assert_eq!(r.push(&frags[0]).expect("push"), Some(Vec::new()));
    }

    #[test]
    fn replay_window_rejects_duplicates_and_too_old_allows_reordering() {
        let mut w = ReplayWindow::new(64).expect("window");

        // seq 0 must be accepted as first packet.
        w.accept(0).expect("seq 0");
        assert!(matches!(
            w.accept(0),
            Err(FrameError::ReplayDuplicate { seq: 0 })
        ));

        // Out-of-order within window.
        w.accept(10).expect("seq 10");
        w.accept(5).expect("seq 5");
        assert!(matches!(
            w.accept(5),
            Err(FrameError::ReplayDuplicate { seq: 5 })
        ));

        // Advance past word boundary so seq 0 falls out of [1, 64].
        w.accept(64).expect("seq 64");
        assert!(matches!(
            w.accept(0),
            Err(FrameError::ReplayTooOld {
                seq: 0,
                min_accepted: 1
            })
        ));
        // seq 1 is still on the floor edge of [1, 64] and unseen.
        w.accept(1).expect("seq 1");
        assert!(matches!(
            w.accept(1),
            Err(FrameError::ReplayDuplicate { seq: 1 })
        ));

        // Advance across a second word boundary to verify ring-buffer clearing.
        w.accept(128).expect("seq 128");
        assert!(matches!(
            w.accept(64),
            Err(FrameError::ReplayTooOld {
                seq: 64,
                min_accepted: 65
            })
        ));
        w.accept(65).expect("seq 65");

        // Large jump resets bitmap cleanly.
        w.accept(10_000).expect("seq 10_000");
        assert!(matches!(
            w.accept(9_936),
            Err(FrameError::ReplayTooOld {
                seq: 9_936,
                min_accepted: 9_937
            })
        ));
        w.accept(9_937).expect("seq 9_937");
    }

    #[test]
    fn secure_channel_rejects_replay_and_tampering_without_poisoning_window() {
        let (mut client, mut hub) = make_paired_channels(64);

        let envs0 = client.seal_message(b"first").expect("seal 0");
        assert_eq!(envs0.len(), 1);
        assert_eq!(
            hub.open_envelope(&envs0[0]).expect("open 0"),
            Some(b"first".to_vec())
        );

        // Exact replay must be rejected.
        assert!(matches!(
            hub.open_envelope(&envs0[0]),
            Err(FrameError::ReplayDuplicate { seq: 0 })
        ));

        // Forged huge seq must fail AEAD and must NOT advance the replay window!
        let mut forged = envs0[0].clone();
        forged.seq = 999_999;
        assert!(matches!(
            hub.open_envelope(&forged),
            Err(FrameError::Noise(NoiseError::DecryptionFailed))
        ));

        // Legitimate seq 1 still succeeds because forged seq did not poison the window.
        let envs1 = client.seal_message(b"second").expect("seal 1");
        assert_eq!(
            hub.open_envelope(&envs1[0]).expect("open 1"),
            Some(b"second".to_vec())
        );

        // Tampered ciphertext fails AEAD.
        let envs2 = client.seal_message(b"third").expect("seal 2");
        let mut tampered = envs2[0].clone();
        tampered.payload[0] ^= 0x80;
        assert!(matches!(
            hub.open_envelope(&tampered),
            Err(FrameError::Noise(NoiseError::DecryptionFailed))
        ));
        // Original authentic seq 2 still succeeds because tampered packet did not mark seq 2 used.
        assert_eq!(
            hub.open_envelope(&envs2[0]).expect("open 2"),
            Some(b"third".to_vec())
        );
    }

    #[test]
    fn reassembler_rejects_malformed_duplicate_and_oversized_fragments() {
        let mut r = Reassembler::with_limits(100, 1);

        // Truncated header
        assert!(matches!(
            r.push(&[0, 1, 2]),
            Err(FrameError::InvalidFragment(_))
        ));

        // frag_count == 0
        assert!(matches!(
            r.push(&[0, 0, 0, 1, 0, 0, 0, 0]),
            Err(FrameError::InvalidFragment(_))
        ));

        // frag_index >= frag_count
        assert!(matches!(
            r.push(&[0, 0, 0, 1, 0, 2, 0, 2]),
            Err(FrameError::InvalidFragment(_))
        ));

        // First fragment of msg 1 (2 parts, 60 bytes each -> exceeds 100 bytes on part 2)
        let mut f0 = vec![0, 0, 0, 1, 0, 0, 0, 2];
        f0.extend_from_slice(&[0xaa; 60]);
        assert_eq!(r.push(&f0).expect("f0"), None);

        // Duplicate fragment 0 rejected
        assert!(matches!(
            r.push(&f0),
            Err(FrameError::DuplicateFragment {
                msg_id: 1,
                frag_index: 0
            })
        ));

        // Mismatched frag_count rejected
        let mut bad_count = vec![0, 0, 0, 1, 0, 1, 0, 3];
        bad_count.extend_from_slice(&[0xbb; 10]);
        assert!(matches!(
            r.push(&bad_count),
            Err(FrameError::FragmentCountMismatch {
                msg_id: 1,
                expected: 2,
                found: 3
            })
        ));

        // Second concurrent message exceeds max_inflight = 1
        let mut other = vec![0, 0, 0, 2, 0, 0, 0, 2];
        other.extend_from_slice(&[0xcc; 10]);
        assert!(matches!(
            r.push(&other),
            Err(FrameError::TooManyInflightMessages { max: 1 })
        ));

        // Part 2 pushes total over 100 bytes -> rejected and evicted
        let mut f1 = vec![0, 0, 0, 1, 0, 1, 0, 2];
        f1.extend_from_slice(&[0xdd; 60]);
        assert!(matches!(
            r.push(&f1),
            Err(FrameError::MessageTooLarge { len: 120, max: 100 })
        ));
        assert_eq!(r.inflight_count(), 0);
    }

    #[test]
    fn envelope_rejects_bad_version_kind_and_bounds() {
        assert!(matches!(
            Envelope::decode(&[0u8; ENVELOPE_HEADER_LEN - 1]),
            Err(FrameError::TruncatedEnvelope { .. })
        ));
        let mut bad_ver = [0u8; ENVELOPE_HEADER_LEN];
        bad_ver[0..4].copy_from_slice(&99u32.to_be_bytes());
        assert!(matches!(
            Envelope::decode(&bad_ver),
            Err(FrameError::UnsupportedVersion {
                found: 99,
                expected: PROTOCOL_VERSION
            })
        ));
        let mut bad_kind = [0u8; ENVELOPE_HEADER_LEN];
        bad_kind[0..4].copy_from_slice(&PROTOCOL_VERSION.to_be_bytes());
        bad_kind[4] = 0x7f;
        assert!(matches!(
            Envelope::decode(&bad_kind),
            Err(FrameError::UnknownEnvelopeKind(0x7f))
        ));
        assert!(matches!(
            ReplayWindow::new(0),
            Err(FrameError::InvalidReplayWindowSize)
        ));
    }
}
