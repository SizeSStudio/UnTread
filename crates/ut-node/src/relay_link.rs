//! `/node/v1` Noise NK + WebSocket transport over `ut-relay` (12 §1, §7.2 G3/G5).
//!
//! - Connects only over `wss://` or loopback `ws://` (`127.0.0.1` / `localhost` / `[::1]`).
//! - Runs Noise NK initiator handshake (`ut_protocol::noise::NoiseHandshake`) wrapped in
//!   `ut_protocol::frame::Envelope` frames, then enters authenticated, fragmented, replay-protected
//!   [`SecureChannel`] transport.
//! - Signs `ut_protocol::api::types::auth_transcript(h, hub_id, nonce)` with the node's Ed25519
//!   device private key (0600 on disk, zeroized on drop, redacted in `Debug`).
//! - Tolerates unknown future `HubToNode` enum tags by logging a warning and skipping cleanly
//!   (`docs/tech/v030/README.md`).
//! - Streams >1 MiB blobs in 64 KiB (`STREAM_CHUNK_BYTES`) chunks with incremental SHA-256 (G3).

use std::fmt;
use std::io::Write;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokio::io::AsyncReadExt;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use ut_protocol::STREAM_CHUNK_BYTES;
use ut_protocol::api::BlobChunk;
use ut_protocol::api::types::{
    AuthProof, BlobRef, DeviceId, HandshakeRefusal, HubId, PairRequest, PairResult, RefusalReason,
    auth_transcript,
};
use ut_protocol::frame::{
    ChannelId, Envelope, EnvelopeKind, FrameError, MAX_ENVELOPE_BYTES, SecureChannel,
};
use ut_protocol::node::{HubToNode, NodeFrame, NodeHello, NodeWelcome};
use ut_protocol::noise::{NOISE_KEY_LEN, NoiseError, NoiseHandshake};
use zeroize::Zeroizing;

type WsStream = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error("insecure relay URL (only wss:// or loopback ws:// allowed): {0}")]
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

/// Validate that `url` uses `wss://` or loopback `ws://`.
///
/// Rejects userinfo (`@`) in `ws://` authorities so a URL with a loopback prefix before `@`
/// cannot spoof a loopback host.
pub fn validate_relay_url(url: &str) -> Result<(), LinkError> {
    if url.starts_with("wss://") {
        return Ok(());
    }
    if let Some(rest) = url.strip_prefix("ws://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.contains('@') {
            return Err(LinkError::InsecureUrl(url.to_string()));
        }
        let host = if let Some(bracketed) = authority.strip_prefix('[') {
            let Some((addr, after)) = bracketed.split_once(']') else {
                return Err(LinkError::InsecureUrl(url.to_string()));
            };
            if !after.is_empty() && !after.starts_with(':') {
                return Err(LinkError::InsecureUrl(url.to_string()));
            }
            format!("[{addr}]")
        } else {
            let mut parts = authority.split(':');
            let h = parts.next().unwrap_or("");
            if let Some(port) = parts.next()
                && (port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()))
            {
                return Err(LinkError::InsecureUrl(url.to_string()));
            }
            if parts.next().is_some() {
                return Err(LinkError::InsecureUrl(url.to_string()));
            }
            h.to_string()
        };
        if matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]") {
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
pub struct RelayLink {
    ws: WsStream,
    channel: SecureChannel,
}

impl RelayLink {
    /// Connect to `ws_url` (e.g. `wss://relay.example/v1/channel/<32-hex>`) and complete the Noise NK
    /// initiator handshake pinned to `hub_static_pub`.
    pub async fn connect(
        ws_url: &str,
        channel_id: ChannelId,
        hub_static_pub: &[u8; NOISE_KEY_LEN],
    ) -> Result<Self, LinkError> {
        validate_relay_url(ws_url)?;

        let mut cfg = WebSocketConfig::default();
        cfg.max_message_size = Some(MAX_ENVELOPE_BYTES);
        cfg.max_frame_size = Some(MAX_ENVELOPE_BYTES);

        let (mut ws, _resp) =
            tokio_tungstenite::connect_async_with_config(ws_url, Some(cfg), false)
                .await
                .map_err(Box::new)?;

        let mut hs = NoiseHandshake::new_initiator(hub_static_pub)?;

        // Step 0: node -> relay -> hub (Noise NK message 1: -> e, es).
        let m1 = hs.write_message(&[])?;
        let env1 = Envelope::new(EnvelopeKind::Handshake, channel_id, 0, m1)?;
        send_raw_envelope(&mut ws, &env1).await?;

        // Step 1: hub -> relay -> node (Noise NK message 2: <- e, ee).
        let env2 = recv_raw_envelope(&mut ws).await?;
        if env2.kind != EnvelopeKind::Handshake {
            return Err(LinkError::Frame(FrameError::UnexpectedEnvelopeKind {
                found: env2.kind,
                expected: EnvelopeKind::Handshake,
            }));
        }
        if env2.channel_id != channel_id {
            return Err(LinkError::Frame(FrameError::ChannelMismatch));
        }
        let _ = hs.read_message(&env2.payload)?;

        let transport = hs.into_transport()?;
        let channel = SecureChannel::new(channel_id, transport);
        Ok(Self { ws, channel })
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
            send_raw_envelope(&mut self.ws, env).await?;
        }
        Ok(())
    }

    /// Receive the next `/node/v1` hub frame, returning `Ok(None)` on clean WebSocket close.
    ///
    /// Unknown future enum variants are logged and returned as [`IncomingHubFrame::Unknown`] instead
    /// of crashing the node (`docs/tech/v030/README.md`).
    pub async fn recv_frame(&mut self) -> Result<Option<IncomingHubFrame>, LinkError> {
        loop {
            let Some(env) = recv_raw_envelope_opt(&mut self.ws).await? else {
                return Ok(None);
            };
            if let Some(plaintext) = self.channel.open_envelope(&env)? {
                let raw: serde_json::Value = serde_json::from_slice(&plaintext)?;
                match serde_json::from_value::<HubToNode>(raw.clone()) {
                    Ok(frame) => return Ok(Some(IncomingHubFrame::Known(frame))),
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
                            tracing::warn!(
                                id = %cmd_id,
                                cmd_tag = %cmd_tag,
                                error = %err,
                                "unrecognized NodeCmd variant; returning unsupported result"
                            );
                            return Ok(Some(IncomingHubFrame::UnknownCommand {
                                id: cmd_id.to_string(),
                                cmd_tag,
                            }));
                        }
                        tracing::warn!(
                            tag = %tag,
                            error = %err,
                            "skipping unrecognized HubToNode frame variant"
                        );
                        return Ok(Some(IncomingHubFrame::Unknown { tag }));
                    }
                }
            }
        }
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

        let challenge = match self.recv_frame().await? {
            Some(IncomingHubFrame::Known(HubToNode::Challenge(ch))) => ch,
            Some(IncomingHubFrame::Known(HubToNode::Refused(r))) => {
                return Err(LinkError::Refused(r));
            }
            Some(other) => return Err(LinkError::UnexpectedFrame(format!("{other:?}"))),
            None => return Err(LinkError::Closed),
        };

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

        match self.recv_frame().await? {
            Some(IncomingHubFrame::Known(HubToNode::Welcome(w))) => {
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
            match self.recv_frame().await? {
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

    /// Stream a local file to the hub in 64 KiB chunks with incremental SHA-256 (12 §7.2 G3).
    ///
    /// Never loads the whole file into memory. Returns `(BlobRef, total_bytes)`.
    pub async fn stream_blob_put(&mut self, path: &Path) -> Result<(BlobRef, u64), LinkError> {
        // Pass 1: incremental SHA-256 + total size in 64 KiB reads so `BlobRef` is known upfront.
        let mut f = tokio::fs::File::open(path).await?;
        let mut hasher = Sha256::new();
        let mut total: u64 = 0;
        let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
        loop {
            let n = f.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            total = total.saturating_add(n as u64);
        }
        let hex: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let blob_ref = BlobRef(format!("blob:{hex}"));

        // Pass 2: stream 64 KiB chunks as `NodeFrame::BlobPut`.
        let mut f = tokio::fs::File::open(path).await?;
        let mut offset: u64 = 0;
        loop {
            let n = f.read(&mut buf).await?;
            if n == 0 && total > 0 {
                break;
            }
            let done = offset + n as u64 >= total;
            let chunk = BlobChunk {
                blob: blob_ref.clone(),
                offset,
                total,
                data: B64.encode(&buf[..n]),
                done,
            };
            self.send_frame(&NodeFrame::BlobPut(chunk)).await?;
            offset = offset.saturating_add(n as u64);
            if done {
                break;
            }
        }

        Ok((blob_ref, total))
    }

    pub async fn close(mut self) {
        let _ = self.ws.close(None).await;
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

async fn send_raw_envelope(ws: &mut WsStream, env: &Envelope) -> Result<(), LinkError> {
    let wire = env.encode()?;
    ws.send(Message::Binary(wire.into()))
        .await
        .map_err(Box::new)?;
    Ok(())
}

async fn recv_raw_envelope(ws: &mut WsStream) -> Result<Envelope, LinkError> {
    recv_raw_envelope_opt(ws).await?.ok_or(LinkError::Closed)
}

async fn recv_raw_envelope_opt(ws: &mut WsStream) -> Result<Option<Envelope>, LinkError> {
    loop {
        let Some(item) = ws.next().await else {
            return Ok(None);
        };
        let msg = item.map_err(Box::new)?;
        match msg {
            Message::Binary(bytes) => return Ok(Some(Envelope::decode(&bytes)?)),
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
            Message::Close(_) => return Ok(None),
            Message::Text(_) => {
                return Err(LinkError::UnexpectedFrame(
                    "unexpected plaintext WebSocket frame on ciphertext relay".into(),
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn validate_relay_url_allows_wss_and_loopback_ws_only() {
        assert!(validate_relay_url("wss://relay.example.invalid/v1/channel/aa").is_ok());
        assert!(validate_relay_url("ws://127.0.0.1:7840/v1/channel/aa").is_ok());
        assert!(validate_relay_url("ws://localhost:7840/v1/channel/aa").is_ok());
        assert!(validate_relay_url("ws://[::1]:7840/v1/channel/aa").is_ok());
        assert!(validate_relay_url("ws://192.168.1.5:7840/v1/channel/aa").is_err());
        let spoof1 = format!("ws://localhost:80{}evil.invalid/v1/channel/aa", '@');
        let spoof2 = format!("ws://127.0.0.1{}evil.invalid/v1/channel/aa", '@');
        assert!(validate_relay_url(&spoof1).is_err());
        assert!(validate_relay_url(&spoof2).is_err());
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
