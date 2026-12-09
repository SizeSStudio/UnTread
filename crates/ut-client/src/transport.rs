//! Async Noise NK client transport to `ut-hub`, through `ut-relay` (`/v1/peer/<hub_id>/<channel_id>`)
//! or the hub's own loopback entry (12 §5.1, §7.1, P4).
//!
//! The socket is the shared `ut_protocol::relay_deploy::peer_ws::PeerSocket`: it reads continuously,
//! pings, and resumes the session with `x-ut-resume` after a drop. Frames in flight across a resume are
//! lost both ways; the hub answers the relay's `Resumed` with a `Beat`, and the connection machine
//! re-subscribes past its cursor (relay contract, *Loss and reconciliation*).

use std::time::{Duration, Instant};

use thiserror::Error;
use tokio::time::timeout;
use ut_protocol::api::types::HubId;
use ut_protocol::api::{ClientFrame, HubFrame};
use ut_protocol::frame::{ChannelId, Envelope, FrameError, SecureChannel};
use ut_protocol::noise::{NOISE_HASH_LEN, NOISE_KEY_LEN, NoiseError};
use ut_protocol::relay_deploy::dial;
use ut_protocol::relay_deploy::peer_ws::{self, DialError, PeerEnd, PeerSocket};

use crate::connection::{
    ConnectionError, FrameDecodeError, HubEndpoint, decode_hub_frame_tolerant,
};

/// Default TCP/WebSocket connect timeout.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Default Noise NK 1-RTT handshake timeout.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Default heartbeat/activity liveness timeout (`HubFrame::Beat` or any inbound frame).
pub const DEFAULT_BEAT_TIMEOUT: Duration = Duration::from_secs(45);

/// Configurable timeouts for [`NoiseWsTransport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransportTimeouts {
    pub connect: Duration,
    pub handshake: Duration,
    pub beat: Duration,
}

impl Default for TransportTimeouts {
    fn default() -> Self {
        Self {
            connect: DEFAULT_CONNECT_TIMEOUT,
            handshake: DEFAULT_HANDSHAKE_TIMEOUT,
            beat: DEFAULT_BEAT_TIMEOUT,
        }
    }
}

/// Errors raised while connecting or exchanging encrypted frames over [`NoiseWsTransport`].
#[derive(Debug, Error)]
pub enum TransportError {
    #[error(transparent)]
    Endpoint(#[from] ConnectionError),
    #[error("连接中继失败：{0}")]
    Dial(#[from] DialError),
    #[error("主公钥推出的 hub_id 是 {derived}，与配对记录的 {expected} 不符，拒绝连接")]
    HubIdMismatch { expected: HubId, derived: HubId },
    #[error("中继会话已结束：{0:?}")]
    SessionEnded(PeerEnd),
    #[error("连接超时（{0:?}）")]
    ConnectTimeout(Duration),
    #[error("Noise 握手超时（{0:?}）")]
    HandshakeTimeout(Duration),
    #[error("心跳超时（超过 {0:?} 未收到主心跳或消息）")]
    BeatTimeout(Duration),
    #[error(transparent)]
    Noise(#[from] NoiseError),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("JSON 编解码失败：{0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Decode(#[from] FrameDecodeError),
    #[error("对端意外断开连接")]
    Closed,
    #[error("握手收到非二进制或非握手帧")]
    UnexpectedHandshakeMessage,
}

/// Authenticated Noise NK transport carrying `/api/v1` JSON frames inside fragmented,
/// replay-protected [`Envelope`]s, with connect/handshake timeouts and Beat liveness.
pub struct NoiseWsTransport {
    io: PeerSocket,
    channel: SecureChannel,
    timeouts: TransportTimeouts,
    last_activity: Instant,
}

impl NoiseWsTransport {
    /// New session to `hub_id` with [`TransportTimeouts::default()`] (see [`Self::connect_peer_with_timeouts`]).
    pub async fn connect_peer(
        endpoint: &HubEndpoint,
        hub_id: &HubId,
    ) -> Result<Self, TransportError> {
        Self::connect_peer_with_timeouts(endpoint, hub_id, TransportTimeouts::default()).await
    }

    /// New session to `hub_id` on a fresh random channel. `endpoint.url` is the pairing link's
    /// `relay=`: a relay base URL (dialled at `/v1/peer/<hub_id>/<channel>`) or the hub's loopback
    /// `/v1/api`. Refuses before dialling when `hub_id` is not `derive_hub_id` of the pinned key (G5).
    pub async fn connect_peer_with_timeouts(
        endpoint: &HubEndpoint,
        hub_id: &HubId,
        timeouts: TransportTimeouts,
    ) -> Result<Self, TransportError> {
        let (base, hub_static_pub) = relay_parts(endpoint)?;
        dial::check_hub_id(&hub_static_pub, hub_id).map_err(|derived| {
            TransportError::HubIdMismatch {
                expected: hub_id.clone(),
                derived,
            }
        })?;
        let channel_id = ChannelId::random()?;
        let url = dial::peer_url(base, hub_id, channel_id);
        Self::connect_url(&url, channel_id, &hub_static_pub, timeouts).await
    }

    /// Connects to exactly `endpoint.url` on `channel_id` using [`TransportTimeouts::default()`].
    ///
    /// Test seam only: it does **not** check that the hub's `hub_id` derives from the pinned key
    /// (G5). Production code dials with [`Self::connect_peer`].
    #[doc(hidden)]
    pub async fn connect_noise(
        endpoint: &HubEndpoint,
        channel_id: ChannelId,
    ) -> Result<Self, TransportError> {
        Self::connect_noise_with_timeouts(endpoint, channel_id, TransportTimeouts::default()).await
    }

    /// Connects to exactly `endpoint.url` with explicit timeouts and completes the Noise NK handshake.
    /// Test seam only, like [`Self::connect_noise`].
    #[doc(hidden)]
    pub async fn connect_noise_with_timeouts(
        endpoint: &HubEndpoint,
        channel_id: ChannelId,
        timeouts: TransportTimeouts,
    ) -> Result<Self, TransportError> {
        let (url, hub_static_pub) = relay_parts(endpoint)?;
        Self::connect_url(url, channel_id, &hub_static_pub, timeouts).await
    }

    async fn connect_url(
        url: &str,
        channel_id: ChannelId,
        hub_static_pub: &[u8; NOISE_KEY_LEN],
        timeouts: TransportTimeouts,
    ) -> Result<Self, TransportError> {
        let d = timeout(timeouts.connect, peer_ws::dial(url, None))
            .await
            .map_err(|_| TransportError::ConnectTimeout(timeouts.connect))??;
        let (ws, transport) = timeout(
            timeouts.handshake,
            peer_ws::handshake(d.ws, channel_id, hub_static_pub),
        )
        .await
        .map_err(|_| TransportError::HandshakeTimeout(timeouts.handshake))?
        .map_err(|e| match e {
            DialError::Closed(_) => TransportError::Closed,
            DialError::Handshake(_) => TransportError::UnexpectedHandshakeMessage,
            other => TransportError::Dial(other),
        })?;
        Ok(Self {
            io: PeerSocket::spawn(ws, url.to_owned(), d.resume_token),
            channel: SecureChannel::new(channel_id, transport),
            timeouts,
            last_activity: Instant::now(),
        })
    }

    /// Returns the 32-byte Noise handshake hash (`h`) for channel-bound `AuthProof` signing.
    pub const fn handshake_hash(&self) -> &[u8; NOISE_HASH_LEN] {
        self.channel.handshake_hash()
    }

    /// Returns the bound relay [`ChannelId`].
    pub const fn channel_id(&self) -> ChannelId {
        self.channel.channel_id()
    }

    /// Successful relay resumes on this session (each may have lost frames both ways).
    pub fn resumes(&self) -> u32 {
        self.io.resumes()
    }

    /// Returns `true` if a hub frame arrived within the `beat` timeout.
    pub fn is_alive(&self) -> bool {
        self.last_activity.elapsed() <= self.timeouts.beat
    }

    /// Serializes, fragments, encrypts, and sends one [`ClientFrame`].
    pub async fn send_frame(&mut self, frame: &ClientFrame) -> Result<(), TransportError> {
        // `Pair` carries the invite secret: wipe the plaintext once sealed.
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(frame)?);
        let envelopes = self.channel.seal_message(&plaintext)?;
        for env in envelopes {
            if !self.io.send(env.encode()?).await {
                return Err(self.ended_error());
            }
        }
        Ok(())
    }

    /// Receives, authenticates, reassembles, and tolerantly decodes the next [`HubFrame`],
    /// enforcing the configured `beat` liveness deadline.
    /// The deadline is absolute (last frame heard + `beat`), so a caller that cancels and re-polls
    /// this (a `select!` with outbound sends) can't keep pushing it back.
    pub async fn recv_frame(&mut self) -> Result<HubFrame, TransportError> {
        let beat = self.timeouts.beat;
        let left = (self.last_activity + beat).saturating_duration_since(Instant::now());
        self.recv_frame_with_timeout(left)
            .await
            .map_err(|e| match e {
                TransportError::BeatTimeout(_) => TransportError::BeatTimeout(beat),
                other => other,
            })
    }

    /// Receives the next [`HubFrame`] within `deadline`. Cancel-safe up to a whole envelope.
    ///
    /// `Err(TransportError::Decode(FrameDecodeError::UnknownRefusal { .. }))` goes to
    /// `ConnectionMachine::on_unknown_refusal`, which caps retries and then asks for an upgrade.
    pub async fn recv_frame_with_timeout(
        &mut self,
        deadline: Duration,
    ) -> Result<HubFrame, TransportError> {
        timeout(deadline, async {
            loop {
                let Some(bytes) = self.io.recv().await else {
                    return Err(self.ended_error());
                };
                self.last_activity = Instant::now();
                let env = Envelope::decode(&bytes)?;
                if let Some(plaintext) = self.channel.open_envelope(&env)?
                    && let Some(frame) = decode_hub_frame_tolerant(&plaintext)?
                {
                    return Ok(frame);
                }
            }
        })
        .await
        .map_err(|_| TransportError::BeatTimeout(deadline))?
    }

    fn ended_error(&self) -> TransportError {
        match self.io.ended() {
            None | Some(PeerEnd::Dropped(None) | PeerEnd::Local) => TransportError::Closed,
            Some(end) => TransportError::SessionEnded(end),
        }
    }

    /// Closes the session (bounded: a black-holed socket can't hold up the caller).
    pub async fn close(mut self) {
        self.io.close(Duration::from_secs(2)).await;
    }
}

fn relay_parts(endpoint: &HubEndpoint) -> Result<(&str, [u8; NOISE_KEY_LEN]), TransportError> {
    endpoint.validate()?;
    match endpoint {
        HubEndpoint::Relay {
            url,
            hub_static_pub,
        } => Ok((url.as_str(), *hub_static_pub)),
        HubEndpoint::Loopback { .. } => Err(TransportError::Endpoint(ConnectionError::InvalidUrl(
            "Noise NK 连接需要 HubEndpoint::Relay（携带主静态公钥）".to_owned(),
        ))),
    }
}
