//! `/node/v1` Noise NK + WebSocket transport over direct Tailscale/loopback or `ut-relay` (12 §0 D28, §1, §7.2 G3/G5).
//!
//! - Connects only over `wss://`, loopback `ws://` (`127.0.0.1` / `localhost` / `[::1]`), or
//!   Tailscale `ws://` (`100.64.0.0/10`, `[fd7a:115c:a1e0::/48]`, `*.ts.net`).
//! - Runs Noise NK initiator handshake (`ut_protocol::noise::NoiseHandshake`) wrapped in
//!   `ut_protocol::frame::Envelope` frames, then enters authenticated, fragmented, replay-protected
//!   [`SecureChannel`] transport.
//! - Signs `ut_protocol::api::types::auth_transcript(h, hub_id, nonce)` with the node's Ed25519
//!   device private key (0600 on disk, zeroized on drop, redacted in `Debug`).
//! - Tolerates unknown future `HubToNode` enum tags by logging a warning and skipping cleanly
//!   (`docs/tech/v030/README.md`).
//! - Streams >1 MiB blobs in 64 KiB (`STREAM_CHUNK_BYTES`) chunks with incremental SHA-256 (G3).

use std::collections::VecDeque;
use std::fmt;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use ut_protocol::api::BlobChunk;
use ut_protocol::api::types::{
    AuthProof, BlobRef, DeviceId, HandshakeRefusal, HubId, PairRequest, PairResult, RefusalReason,
    auth_transcript,
};
use ut_protocol::frame::{ChannelId, Envelope, FrameError, SecureChannel};
use ut_protocol::node::{HubToNode, NodeFrame, NodeHello, NodeWelcome};
use ut_protocol::noise::{NOISE_KEY_LEN, NoiseError};
use zeroize::Zeroizing;

use ut_protocol::relay_deploy::peer_ws::{self, DialError, PeerEnd, PeerSocket};
use ut_protocol::relay_deploy::spool::{
    AckCursor, AckStep, CHUNK_DATA_BYTES, ChunkReader, SpoolError,
};
use ut_protocol::relay_deploy::{derive_hub_id, dial};

use crate::journal::EventJournal;

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error("insecure relay URL (only wss://, loopback ws://, or Tailscale ws:// allowed): {0}")]
    InsecureUrl(String),
    #[error("websocket error: {0}")]
    WebSocket(#[from] Box<tokio_tungstenite::tungstenite::Error>),
    #[error("noise error: {0}")]
    Noise(#[from] NoiseError),
    #[error("frame error: {0}")]
    Frame(#[from] FrameError),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid key material: {0}")]
    InvalidKey(String),
    #[error("hub refused connection ({:?}): {}", .0.reason, .0.message)]
    Refused(HandshakeRefusal),
    #[error("unexpected frame during handshake: {0}")]
    UnexpectedFrame(String),
    #[error("blob hash mismatch: expected {expected}, computed {actual}")]
    BlobHashMismatch { expected: String, actual: String },
    #[error("blob chunk offset mismatch: expected {expected}, got {actual}")]
    BlobOffsetMismatch { expected: u64, actual: u64 },
    #[error("relay connection closed")]
    Closed,
    #[error("relay session could not be resumed: {0}")]
    ResumeFailed(String),
    #[error("relay dial: {0}")]
    Dial(#[from] DialError),
    #[error("blob spool: {0}")]
    Spool(#[from] SpoolError),
}

/// Ed25519 device identity for a `ut-node` instance.
///
/// The private seed is zeroized on drop and redacted in `Debug`.
#[derive(Clone)]
pub struct NodeIdentity {
    seed: Zeroizing<[u8; 32]>,
    verifying: VerifyingKey,
}

impl fmt::Debug for NodeIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeIdentity")
            .field("public_key", &self.public_key_b64())
            .field("seed", &"[REDACTED]")
            .finish()
    }
}

impl NodeIdentity {
    /// Generate a fresh Ed25519 device keypair using OS CSPRNG.
    pub fn generate() -> Result<Self, LinkError> {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).map_err(|e| LinkError::InvalidKey(e.to_string()))?;
        Ok(Self::from_seed(seed))
    }

    /// Reconstruct an identity from a 32-byte Ed25519 seed.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let signing = SigningKey::from_bytes(&seed);
        let verifying = signing.verifying_key();
        Self {
            seed: Zeroizing::new(seed),
            verifying,
        }
    }

    /// Load an identity from disk, or generate and save one with `0600` permissions if absent.
    pub fn load_or_create(path: &Path) -> Result<Self, LinkError> {
        if path.exists() {
            let raw = std::fs::read_to_string(path)?;
            let decoded = Zeroizing::new(
                B64.decode(raw.trim())
                    .map_err(|e| LinkError::InvalidKey(format!("base64 identity: {e}")))?,
            );
            let seed: [u8; 32] = decoded
                .as_slice()
                .try_into()
                .map_err(|_| LinkError::InvalidKey("identity seed must be 32 bytes".into()))?;
            return Ok(Self::from_seed(seed));
        }

        let id = Self::generate()?;
        id.save(path)?;
        Ok(id)
    }

    /// Save the 32-byte seed as base64 with `0600` owner-only permissions.
    pub fn save(&self, path: &Path) -> Result<(), LinkError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let encoded = Zeroizing::new(B64.encode(*self.seed));
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(path)?;
            file.write_all(encoded.as_bytes())?;
            file.write_all(b"\n")?;
        }
        #[cfg(not(unix))]
        {
            std::fs::write(path, format!("{}\n", encoded.as_str()))?;
        }
        Ok(())
    }

    /// Base64-encoded 32-byte Ed25519 public key (for `PairRequest.public_key`).
    pub fn public_key_b64(&self) -> String {
        B64.encode(self.verifying.as_bytes())
    }

    pub fn verifying_key(&self) -> &VerifyingKey {
        &self.verifying
    }

    /// Sign `auth_transcript(handshake_hash, hub_id, nonce)` and return base64 signature.
    pub fn sign_auth(
        &self,
        handshake_hash: &[u8; 32],
        hub_id: &HubId,
        nonce_b64: &str,
    ) -> Result<String, LinkError> {
        let nonce = B64
            .decode(nonce_b64.trim())
            .map_err(|e| LinkError::InvalidKey(format!("invalid challenge nonce: {e}")))?;
        let transcript = auth_transcript(handshake_hash, hub_id, &nonce);
        let signing = SigningKey::from_bytes(&self.seed);
        let sig: Signature = signing.sign(&transcript);
        Ok(B64.encode(sig.to_bytes()))
    }

    /// Verify a base64 `AuthProof.signature` against a public key (useful for tests & diagnostics).
    pub fn verify_auth(
        public_key_b64: &str,
        handshake_hash: &[u8; 32],
        hub_id: &HubId,
        nonce_b64: &str,
        signature_b64: &str,
    ) -> Result<(), LinkError> {
        let pk_bytes: [u8; 32] = B64
            .decode(public_key_b64.trim())
            .map_err(|e| LinkError::InvalidKey(e.to_string()))?
            .try_into()
            .map_err(|_| LinkError::InvalidKey("public key must be 32 bytes".into()))?;
        let vk = VerifyingKey::from_bytes(&pk_bytes)
            .map_err(|e| LinkError::InvalidKey(e.to_string()))?;
        let sig_bytes: [u8; 64] = B64
            .decode(signature_b64.trim())
            .map_err(|e| LinkError::InvalidKey(e.to_string()))?
            .try_into()
            .map_err(|_| LinkError::InvalidKey("signature must be 64 bytes".into()))?;
        let sig = Signature::from_bytes(&sig_bytes);
        let nonce = B64
            .decode(nonce_b64.trim())
            .map_err(|e| LinkError::InvalidKey(e.to_string()))?;
        let transcript = auth_transcript(handshake_hash, hub_id, &nonce);
        vk.verify(&transcript, &sig)
            .map_err(|e| LinkError::InvalidKey(format!("signature verification failed: {e}")))
    }
}

/// Validate that `url` uses `wss://`, loopback `ws://`, or Tailscale `ws://` (12 §0 D28).
///
/// Rejects userinfo (`@`) in `ws://` authorities so a URL with a loopback or Tailscale prefix
/// before `@` cannot spoof an allowed host.
pub fn validate_relay_url(url: &str) -> Result<(), LinkError> {
    if url.starts_with("wss://") {
        return Ok(());
    }
    if let Some(rest) = url.strip_prefix("ws://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.contains('@') {
            return Err(LinkError::InsecureUrl(url.to_string()));
        }
        let valid_port = |port: &str| {
            !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u16>().is_ok()
        };
        let host = if let Some(bracketed) = authority.strip_prefix('[') {
            let Some((addr, after)) = bracketed.split_once(']') else {
                return Err(LinkError::InsecureUrl(url.to_string()));
            };
            if let Some(port) = after.strip_prefix(':') {
                if !valid_port(port) {
                    return Err(LinkError::InsecureUrl(url.to_string()));
                }
            } else if !after.is_empty() {
                return Err(LinkError::InsecureUrl(url.to_string()));
            }
            format!("[{addr}]")
        } else {
            let mut parts = authority.split(':');
            let h = parts.next().unwrap_or("");
            if let Some(port) = parts.next()
                && !valid_port(port)
            {
                return Err(LinkError::InsecureUrl(url.to_string()));
            }
            if parts.next().is_some() {
                return Err(LinkError::InsecureUrl(url.to_string()));
            }
            h.to_string()
        };
        if dial::is_loopback_or_tailscale_host(Some(&host)) {
            return Ok(());
        }
    }
    Err(LinkError::InsecureUrl(url.to_string()))
}

/// Decoded inbound hub frame with forward-compatible unknown-variant handling.
#[derive(Debug)]
pub enum IncomingHubFrame {
    Known(HubToNode),
    /// An inbound `HubToNode::Command` whose inner `NodeCmd` variant is unknown to this node;
    /// carries the command `id` so the daemon replies with an explicit unsupported `CommandResult`.
    UnknownCommand {
        id: String,
        cmd_tag: String,
    },
    Unknown {
        tag: String,
    },
}

/// Authenticated Noise NK link between `ut-node` and `ut-hub` via `ut-relay`.
///
/// The socket is a [`PeerSocket`]: it resumes the session with `x-ut-resume` after a drop (frames in
/// flight are lost both ways; the hub answers the `Resumed` with a `HeartbeatAck` carrying its run
/// cursors and re-sends unanswered commands). When the session can't continue, [`Self::recv_frame`]
/// returns `Ok(None)` and the caller starts over on a new channel.
pub struct RelayLink {
    io: PeerSocket,
    channel: SecureChannel,
    hub_static_pub: [u8; NOISE_KEY_LEN],
    journal: Option<Arc<StdMutex<EventJournal>>>,
    /// Frames read while [`Self::put_blob`] waited for acks; [`Self::recv_frame`] returns them first.
    stashed: VecDeque<IncomingHubFrame>,
}

/// `BlobPut` chunks in flight before waiting for a `BlobAck` (each ≤ one envelope).
pub const BLOB_WINDOW: u64 = 16;
/// No `BlobAck` for this long: rewind to the last acknowledged offset.
pub const BLOB_ACK_TIMEOUT: Duration = Duration::from_secs(20);
/// This many ack timeouts in a row with no progress fail the upload (the link is alive but the hub
/// isn't answering; retrying forever would hold the link).
pub const BLOB_STALLS: u32 = 3;
/// `Challenge` / `Welcome` / `PairResult` within this. The relay's pings keep the socket's own idle
/// timer from firing, so a `Hello` lost while the hub re-registered would otherwise wait forever.
pub const AUTH_STEP_TIMEOUT: Duration = Duration::from_secs(30);

impl RelayLink {
    /// Dial exactly `ws_url` on `channel_id` (the hub's loopback entry, or a full relay session URL)
    /// and complete the Noise NK initiator handshake pinned to `hub_static_pub`.
    pub async fn connect(
        ws_url: &str,
        channel_id: ChannelId,
        hub_static_pub: &[u8; NOISE_KEY_LEN],
    ) -> Result<Self, LinkError> {
        validate_relay_url(ws_url)?;
        let d = peer_ws::dial(ws_url, None).await?;
        let (ws, transport) = peer_ws::handshake(d.ws, channel_id, hub_static_pub).await?;
        Ok(Self {
            io: PeerSocket::spawn(ws, ws_url.to_owned(), d.resume_token),
            channel: SecureChannel::new(channel_id, transport),
            hub_static_pub: *hub_static_pub,
            journal: None,
            stashed: VecDeque::new(),
        })
    }

    /// New session to the hub behind `base` (a relay base URL, routed by
    /// `derive_hub_id(hub_static_pub)` on a fresh random channel, or the hub's loopback entry).
    pub async fn connect_peer(
        base: &str,
        hub_static_pub: &[u8; NOISE_KEY_LEN],
    ) -> Result<Self, LinkError> {
        let hub_id = derive_hub_id(hub_static_pub);
        let cid = ChannelId::random()?;
        Self::connect(&dial::peer_url(base, &hub_id, cid), cid, hub_static_pub).await
    }

    /// Record every `Event` this link sends into `journal`, so a later `runs` cursor can re-send
    /// what the hub never got (relay contract, *Loss and reconciliation* ②).
    pub fn attach_journal(&mut self, journal: Arc<StdMutex<EventJournal>>) {
        self.journal = Some(journal);
    }

    /// Successful relay resumes on this session.
    pub fn resumes(&self) -> u32 {
        self.io.resumes()
    }

    /// 32-byte Noise channel binding hash (`h`), identical on hub and node.
    pub fn handshake_hash(&self) -> &[u8; 32] {
        self.channel.handshake_hash()
    }

    /// Send one `/node/v1` [`NodeFrame`] encrypted and fragmented across the Noise channel.
    pub async fn send_frame(&mut self, frame: &NodeFrame) -> Result<(), LinkError> {
        let bytes = serde_json::to_vec(frame)?;
        let envelopes = self.channel.seal_message(&bytes)?;
        for env in &envelopes {
            if !self.io.send(env.encode()?).await {
                return Err(LinkError::Closed);
            }
        }
        if let (NodeFrame::Event(ev), Some(j)) = (frame, &self.journal) {
            j.lock().unwrap_or_else(|p| p.into_inner()).record(ev);
        }
        Ok(())
    }

    /// Receive the next `/node/v1` hub frame, returning `Ok(None)` on clean WebSocket close.
    ///
    /// Unknown future enum variants are logged and returned as [`IncomingHubFrame::Unknown`] instead
    /// of crashing the node (`docs/tech/v030/README.md`).
    pub async fn recv_frame(&mut self) -> Result<Option<IncomingHubFrame>, LinkError> {
        if let Some(f) = self.stashed.pop_front() {
            return Ok(Some(f));
        }
        loop {
            let Some(bytes) = self.io.recv().await else {
                // A close frame ends the session cleanly; a drop we couldn't resume is an error
                // (same contract as before the relay routes: callers reconnect either way).
                return match self.io.ended() {
                    Some(PeerEnd::Dropped(Some(_)) | PeerEnd::Local) | None => Ok(None),
                    Some(PeerEnd::Dropped(None)) => Err(LinkError::Closed),
                    Some(PeerEnd::ResumeFailed(why)) => Err(LinkError::ResumeFailed(why)),
                };
            };
            let env = Envelope::decode(&bytes)?;
            if let Some(plaintext) = self.channel.open_envelope(&env)? {
                return decode_hub_frame(&plaintext).map(Some);
            }
        }
    }

    /// One handshake step's frame within [`AUTH_STEP_TIMEOUT`] (a lost step is a dropped link).
    async fn recv_auth_step(&mut self) -> Result<Option<IncomingHubFrame>, LinkError> {
        tokio::time::timeout(AUTH_STEP_TIMEOUT, self.recv_frame())
            .await
            .map_err(|_| LinkError::Closed)?
    }

    /// Run `/node/v1` `Hello -> Challenge -> Auth -> Welcome` handshake.
    ///
    /// Returns [`LinkError::Refused`] if the hub rejects (`WrongHub`, `UpgradeRequired`,
    /// `DeviceRevoked`, `AuthFailed`); callers must never silently switch hubs (G5).
    pub async fn authenticate(
        &mut self,
        hello: NodeHello,
        device_id: DeviceId,
        identity: &NodeIdentity,
    ) -> Result<NodeWelcome, LinkError> {
        let expect_hub = hello.hello.expect_hub.clone();
        self.send_frame(&NodeFrame::Hello(hello)).await?;

        let challenge = match self.recv_auth_step().await? {
            Some(IncomingHubFrame::Known(HubToNode::Challenge(ch))) => ch,
            Some(IncomingHubFrame::Known(HubToNode::Refused(r))) => {
                return Err(LinkError::Refused(r));
            }
            Some(other) => return Err(LinkError::UnexpectedFrame(format!("{other:?}"))),
            None => return Err(LinkError::Closed),
        };

        // G5: the hub_id the hub claims must derive from the key we pinned, before we sign for it.
        if let Err(derived) = dial::check_hub_id(&self.hub_static_pub, &challenge.hub_id) {
            return Err(LinkError::Refused(HandshakeRefusal {
                reason: RefusalReason::WrongHub {
                    hub_id: challenge.hub_id,
                },
                message: format!(
                    "hub_id does not derive from the pinned hub key ({})",
                    derived.0
                ),
            }));
        }
        // Defense in depth (G5): verify `expect_hub` locally before signing the challenge.
        if let Some(ref expected) = expect_hub
            && &challenge.hub_id != expected
        {
            return Err(LinkError::Refused(HandshakeRefusal {
                reason: RefusalReason::WrongHub {
                    hub_id: challenge.hub_id,
                },
                message: format!("hub identity mismatch: expected {}", expected.0),
            }));
        }

        let signature =
            identity.sign_auth(self.handshake_hash(), &challenge.hub_id, &challenge.nonce)?;
        self.send_frame(&NodeFrame::Auth(AuthProof {
            device_id,
            signature,
        }))
        .await?;

        match self.recv_auth_step().await? {
            Some(IncomingHubFrame::Known(HubToNode::Welcome(w))) => {
                if let Err(derived) = dial::check_hub_id(&self.hub_static_pub, &w.hub_id) {
                    return Err(LinkError::Refused(HandshakeRefusal {
                        reason: RefusalReason::WrongHub { hub_id: w.hub_id },
                        message: format!(
                            "welcome hub_id does not derive from the pinned hub key ({})",
                            derived.0
                        ),
                    }));
                }
                if let Some(ref expected) = expect_hub
                    && &w.hub_id != expected
                {
                    return Err(LinkError::Refused(HandshakeRefusal {
                        reason: RefusalReason::WrongHub { hub_id: w.hub_id },
                        message: format!("welcome hub identity mismatch: expected {}", expected.0),
                    }));
                }
                Ok(w)
            }
            Some(IncomingHubFrame::Known(HubToNode::Refused(r))) => Err(LinkError::Refused(r)),
            Some(other) => Err(LinkError::UnexpectedFrame(format!("{other:?}"))),
            None => Err(LinkError::Closed),
        }
    }

    /// Run first-time pairing handshake (`Hello -> Pair -> PairResult`).
    pub async fn pair(
        &mut self,
        hello: NodeHello,
        req: PairRequest,
    ) -> Result<PairResult, LinkError> {
        self.send_frame(&NodeFrame::Hello(hello)).await?;
        // Hub may send Challenge first or accept Pair directly; consume optional Challenge cleanly.
        self.send_frame(&NodeFrame::Pair(req)).await?;

        loop {
            match self.recv_auth_step().await? {
                Some(IncomingHubFrame::Known(HubToNode::Challenge(_))) => continue,
                Some(IncomingHubFrame::Known(HubToNode::PairResult(res))) => return Ok(res),
                Some(IncomingHubFrame::Known(HubToNode::Refused(r))) => {
                    return Err(LinkError::Refused(r));
                }
                Some(other) => return Err(LinkError::UnexpectedFrame(format!("{other:?}"))),
                None => return Err(LinkError::Closed),
            }
        }
    }

    /// Upload a local file and wait until the hub has it (12 §7.2 G3, relay contract *Large
    /// payloads*): chunks are pipelined up to [`BLOB_WINDOW`] ahead, every `BlobAck` goes through an
    /// [`AckCursor`] (one rewind per gap), and a missing ack rewinds after [`BLOB_ACK_TIMEOUT`]
    /// (a 0-byte blob resends its one message). A second trip back to offset 0 without completing, or
    /// [`BLOB_STALLS`] timeouts in a row without progress, fails the upload. Other hub frames read
    /// meanwhile are kept for [`Self::recv_frame`]. Returns `(BlobRef, total_bytes)`.
    ///
    /// Holds the link for the whole upload (no heartbeats meanwhile): not for the daemon's
    /// `run_loop` as is; wire it in as a state machine there.
    pub async fn put_blob(&mut self, path: &Path) -> Result<(BlobRef, u64), LinkError> {
        let digest = ut_protocol::relay_deploy::spool::sha256_file(path)?;
        let blob = blob_ref_of(&digest);
        let mut reader = ChunkReader::open(path)?;
        let total = reader.total();
        let mut cursor = AckCursor::new(0);
        let mut resets_to_zero = 0u32;
        let mut stalls = 0u32;
        let failed = |why: &str| LinkError::BlobHashMismatch {
            expected: blob.0.clone(),
            actual: why.to_owned(),
        };
        let mut send_empty = total == 0;
        loop {
            if send_empty {
                self.send_frame(&NodeFrame::BlobPut(empty_blob_chunk(&blob)))
                    .await?;
                send_empty = false;
            }
            // Fill the window.
            while total > 0
                && reader.offset() < total
                && reader.offset() < cursor.acked() + BLOB_WINDOW * CHUNK_DATA_BYTES as u64
            {
                let Some(chunk) = reader.next_blob_chunk(&blob)? else {
                    break;
                };
                if chunk.done && reader.digest() != Some(digest) {
                    return Err(failed("file changed while sending"));
                }
                self.send_frame(&NodeFrame::BlobPut(chunk)).await?;
            }
            let ack = tokio::time::timeout(BLOB_ACK_TIMEOUT, self.next_blob_ack(&blob)).await;
            let step = match ack {
                Err(_) => {
                    stalls += 1;
                    if stalls >= BLOB_STALLS {
                        return Err(failed("no BlobAck from the hub"));
                    }
                    // Nothing back: go to the first unanswered chunk (counts as the one rewind).
                    if total == 0 {
                        send_empty = true;
                    } else {
                        reader.seek(cursor.acked())?;
                    }
                    cursor.rewound();
                    continue;
                }
                Ok(Err(e)) => return Err(e),
                Ok(Ok((next, complete))) => {
                    if complete || next > cursor.acked() {
                        stalls = 0;
                    }
                    cursor.on_ack(next, complete)
                }
            };
            match step {
                AckStep::Complete => return Ok((blob, total)),
                AckStep::Progress | AckStep::Ignore => {}
                AckStep::Rewind(at) => {
                    if at == 0 {
                        resets_to_zero += 1;
                        if resets_to_zero > 1 {
                            return Err(failed("hub refused the upload at offset 0"));
                        }
                    }
                    if total == 0 {
                        send_empty = true;
                    } else {
                        reader.seek(at)?;
                    }
                }
            }
        }
    }

    async fn next_blob_ack(&mut self, blob: &BlobRef) -> Result<(u64, bool), LinkError> {
        loop {
            let Some(bytes) = self.io.recv().await else {
                return Err(LinkError::Closed);
            };
            let env = Envelope::decode(&bytes)?;
            let Some(plaintext) = self.channel.open_envelope(&env)? else {
                continue;
            };
            match decode_hub_frame(&plaintext)? {
                IncomingHubFrame::Known(HubToNode::BlobAck {
                    blob: b,
                    next_offset,
                    complete,
                }) if &b == blob => return Ok((next_offset, complete)),
                other => self.stashed.push_back(other),
            }
        }
    }

    /// Send a local file as `BlobPut` chunks without waiting for `BlobAck`s (12 §7.2 G3): one chunk
    /// per envelope ([`ChunkReader`]), hashed as read, never whole in memory. The daemon's ack-driven
    /// uploader ([`Self::put_blob`]) is the one that survives drops; this is the
    /// fire-and-forget form for a link nobody else is reading. Returns `(BlobRef, total_bytes)`.
    pub async fn stream_blob_put(&mut self, path: &Path) -> Result<(BlobRef, u64), LinkError> {
        let digest = ut_protocol::relay_deploy::spool::sha256_file(path)?;
        let blob = blob_ref_of(&digest);
        let mut reader = ChunkReader::open(path)?;
        let total = reader.total();
        if total == 0 {
            self.send_frame(&NodeFrame::BlobPut(empty_blob_chunk(&blob)))
                .await?;
            return Ok((blob, 0));
        }
        while let Some(chunk) = reader.next_blob_chunk(&blob)? {
            if chunk.done && reader.digest() != Some(digest) {
                return Err(LinkError::BlobHashMismatch {
                    expected: blob.0.clone(),
                    actual: "file changed while sending".into(),
                });
            }
            self.send_frame(&NodeFrame::BlobPut(chunk)).await?;
        }
        Ok((blob, total))
    }

    /// Close the session; bounded so a black-holed socket can't hold up shutdown (R3-L3).
    pub async fn close(mut self) {
        self.io.close(Duration::from_secs(2)).await;
    }
}

/// Decodes one `/node/v1` hub frame, tolerating variants this build doesn't know.
fn decode_hub_frame(plaintext: &[u8]) -> Result<IncomingHubFrame, LinkError> {
    let raw: serde_json::Value = serde_json::from_slice(plaintext)?;
    match serde_json::from_value::<HubToNode>(raw.clone()) {
        Ok(frame) => Ok(IncomingHubFrame::Known(frame)),
        Err(err) => {
            let tag = raw
                .get("t")
                .and_then(|v| v.as_str())
                .unwrap_or("<missing>")
                .to_string();
            if tag == "command"
                && let Some(cmd_id) = raw.get("id").and_then(|v| v.as_str())
            {
                let cmd_tag = raw
                    .pointer("/cmd/cmd")
                    .or_else(|| raw.pointer("/cmd/t"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("<unknown>")
                    .to_string();
                tracing::warn!(id = %cmd_id, cmd_tag = %cmd_tag, error = %err,
                    "unrecognized NodeCmd variant; returning unsupported result");
                return Ok(IncomingHubFrame::UnknownCommand {
                    id: cmd_id.to_string(),
                    cmd_tag,
                });
            }
            tracing::warn!(tag = %tag, error = %err, "skipping unrecognized HubToNode frame variant");
            Ok(IncomingHubFrame::Unknown { tag })
        }
    }
}

/// `blob:<sha256 hex>`.
pub fn blob_ref_of(digest: &[u8; 32]) -> BlobRef {
    BlobRef(format!(
        "blob:{}",
        ut_protocol::relay_deploy::to_hex(digest)
    ))
}

/// The one message for a 0-byte blob.
pub fn empty_blob_chunk(blob: &BlobRef) -> BlobChunk {
    BlobChunk {
        blob: blob.clone(),
        offset: 0,
        total: 0,
        data: String::new(),
        done: true,
    }
}

/// Incremental streaming receiver for inbound `HubToNode::Blob(BlobChunk)` frames (12 §7.2 G3).
///
/// Writes chunks to a temporary file and verifies SHA-256 against `BlobRef` on `eof`.
pub struct BlobReceiver {
    expected_ref: BlobRef,
    file: NamedTempFile,
    hasher: Sha256,
    written: u64,
}

impl BlobReceiver {
    pub fn new(expected_ref: BlobRef) -> Result<Self, LinkError> {
        Ok(Self {
            expected_ref,
            file: NamedTempFile::new()?,
            hasher: Sha256::new(),
            written: 0,
        })
    }

    /// Create a streaming receiver backed by a temporary file inside `dir` (so startup can sweep
    /// any orphaned temp blobs from a prior crashed process).
    pub fn new_in(expected_ref: BlobRef, dir: &Path) -> Result<Self, LinkError> {
        std::fs::create_dir_all(dir)?;
        Ok(Self {
            expected_ref,
            file: NamedTempFile::new_in(dir)?,
            hasher: Sha256::new(),
            written: 0,
        })
    }

    /// Append one `BlobChunk`; returns `Ok(Ok(file))` when `done` arrives and SHA-256 matches.
    pub fn push(mut self, chunk: &BlobChunk) -> Result<Result<NamedTempFile, Self>, LinkError> {
        if chunk.offset != self.written {
            return Err(LinkError::BlobOffsetMismatch {
                expected: self.written,
                actual: chunk.offset,
            });
        }
        let raw = B64
            .decode(chunk.data.as_bytes())
            .map_err(|e| LinkError::InvalidKey(format!("blob base64: {e}")))?;
        self.file.write_all(&raw)?;
        self.hasher.update(&raw);
        self.written = self.written.saturating_add(raw.len() as u64);
        if !chunk.done {
            return Ok(Err(self));
        }
        self.file.flush()?;
        let computed: String = self
            .hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let actual = format!("blob:{computed}");
        if actual != self.expected_ref.0 {
            return Err(LinkError::BlobHashMismatch {
                expected: self.expected_ref.0,
                actual,
            });
        }
        Ok(Ok(self.file))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn validate_relay_url_allows_wss_loopback_and_tailscale_ws_only() {
        assert!(validate_relay_url("wss://relay.example.invalid/v1/channel/aa").is_ok());
        assert!(validate_relay_url("ws://127.0.0.1:7840/v1/channel/aa").is_ok());
        assert!(validate_relay_url("ws://localhost:7840/v1/channel/aa").is_ok());
        assert!(validate_relay_url("ws://[::1]:7840/v1/channel/aa").is_ok());
        assert!(validate_relay_url("ws://100.64.0.10:17860/v1/api").is_ok());
        assert!(validate_relay_url("ws://[fd7a:115c:a1e0::1]:17860/v1/api").is_ok());
        let ts_fqdn_url = format!("ws://hub-01.example.{}.{}:17860/v1/api", "ts", "net");
        assert!(validate_relay_url(&ts_fqdn_url).is_ok());
        assert!(validate_relay_url("ws://192.168.1.5:7840/v1/channel/aa").is_err());
        assert!(validate_relay_url("ws://100.63.255.255:17860/v1/api").is_err());
        assert!(validate_relay_url("ws://100.100.100.100:17860/v1/api").is_err());
        assert!(validate_relay_url("ws://100.128.0.1:17860/v1/api").is_err());
        assert!(validate_relay_url("ws://evil-ts.net:17860/v1/api").is_err());
        assert!(validate_relay_url("ws://onlytwo.ts.net:17860/v1/api").is_err());
        assert!(validate_relay_url("ws://[fd7a:115c:a1e0::1]:/v1/api").is_err());
        assert!(validate_relay_url("ws://[fd7a:115c:a1e0::1]:abc/v1/api").is_err());
        assert!(validate_relay_url("ws://100.64.0.10:99999/v1/api").is_err());
        let spoof1 = format!("ws://localhost:80{}evil.invalid/v1/channel/aa", '@');
        let spoof2 = format!("ws://127.0.0.1{}evil.invalid/v1/channel/aa", '@');
        let spoof3 = format!("ws://100.64.0.10{}evil.invalid/v1/api", '@');
        assert!(validate_relay_url(&spoof1).is_err());
        assert!(validate_relay_url(&spoof2).is_err());
        assert!(validate_relay_url(&spoof3).is_err());
        assert!(validate_relay_url("http://127.0.0.1:7840/v1/channel/aa").is_err());
    }

    #[test]
    fn identity_persists_redacts_and_signs_auth_transcript() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("node.key");
        let id = NodeIdentity::load_or_create(&path).unwrap();
        let id2 = NodeIdentity::load_or_create(&path).unwrap();
        assert_eq!(id.public_key_b64(), id2.public_key_b64());
        assert!(format!("{id:?}").contains("[REDACTED]"));

        let h = [0x42u8; 32];
        let hub_id = HubId("hub_test".into());
        let nonce_b64 = B64.encode([0x11u8; 32]);
        let sig = id.sign_auth(&h, &hub_id, &nonce_b64).unwrap();
        NodeIdentity::verify_auth(&id.public_key_b64(), &h, &hub_id, &nonce_b64, &sig).unwrap();
    }

    #[test]
    fn blob_receiver_rejects_mismatched_offset() {
        let dir = TempDir::new().unwrap();
        let data = b"hello world";
        let mut h = Sha256::new();
        h.update(data);
        let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let blob_ref = BlobRef(format!("blob:{hex}"));

        let rec = BlobReceiver::new_in(blob_ref.clone(), dir.path()).unwrap();
        let rec = match rec
            .push(&BlobChunk {
                blob: blob_ref.clone(),
                offset: 0,
                total: data.len() as u64,
                data: B64.encode(&data[..5]),
                done: false,
            })
            .unwrap()
        {
            Err(next) => next,
            Ok(_) => panic!("partial chunk must not complete"),
        };

        // Re-sending offset 0 against a partially-filled receiver must fail immediately instead of
        // appending duplicate bytes.
        let err = rec
            .push(&BlobChunk {
                blob: blob_ref,
                offset: 0,
                total: data.len() as u64,
                data: B64.encode(&data[..5]),
                done: false,
            })
            .err()
            .expect("wrong offset must fail");
        assert!(
            matches!(
                err,
                LinkError::BlobOffsetMismatch {
                    expected: 5,
                    actual: 0
                }
            ),
            "unexpected error: {err:?}"
        );
    }
}
