//! Async Noise NK WebSocket client transport for connecting to `ut-hub` via loopback or
//! `ut-relay` (`/v1/channel/<32-hex-channel-id>`, 12 §5.1, §7.1, P4).

use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use thiserror::Error;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use ut_protocol::api::{ClientFrame, HubFrame};
use ut_protocol::frame::{ChannelId, Envelope, EnvelopeKind, FrameError, SecureChannel};
use ut_protocol::noise::{NOISE_HASH_LEN, NOISE_KEY_LEN, NoiseError, NoiseHandshake};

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
    #[error("WebSocket 连接失败：{0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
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

type ClientWs = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Authenticated Noise NK transport over WebSocket carrying `/api/v1` JSON frames inside
/// fragmented, replay-protected [`Envelope`]s, with connect/handshake timeouts and Beat liveness.
pub struct NoiseWsTransport {
    ws: ClientWs,
    channel: SecureChannel,
    timeouts: TransportTimeouts,
    last_activity: Instant,
}

impl NoiseWsTransport {
    /// Connects using [`TransportTimeouts::default()`] and completes the Noise NK handshake.
    pub async fn connect_noise(
        endpoint: &HubEndpoint,
        channel_id: ChannelId,
    ) -> Result<Self, TransportError> {
        Self::connect_noise_with_timeouts(endpoint, channel_id, TransportTimeouts::default()).await
    }

    /// Connects with explicit connect, handshake, and Beat liveness timeouts.
    pub async fn connect_noise_with_timeouts(
        endpoint: &HubEndpoint,
        channel_id: ChannelId,
        timeouts: TransportTimeouts,
    ) -> Result<Self, TransportError> {
        endpoint.validate()?;
        let (ws_url, hub_static_pub) = match endpoint {
            HubEndpoint::Relay {
                url,
                hub_static_pub,
            } => (url.as_str(), *hub_static_pub),
            HubEndpoint::Loopback { .. } => {
                return Err(TransportError::Endpoint(ConnectionError::InvalidUrl(
                    "Noise NK 连接需要 HubEndpoint::Relay（携带主静态公钥）".to_owned(),
                )));
            }
        };

        let (ws, _) = timeout(timeouts.connect, connect_async(ws_url))
            .await
            .map_err(|_| TransportError::ConnectTimeout(timeouts.connect))??;
        timeout(
            timeouts.handshake,
            Self::handshake_initiator_with_timeouts(ws, channel_id, &hub_static_pub, timeouts),
        )
        .await
        .map_err(|_| TransportError::HandshakeTimeout(timeouts.handshake))?
    }

    /// Runs the Noise NK initiator handshake over an already-connected WebSocket stream.
    pub async fn handshake_initiator(
        ws: ClientWs,
        channel_id: ChannelId,
        hub_static_pub: &[u8; NOISE_KEY_LEN],
    ) -> Result<Self, TransportError> {
        Self::handshake_initiator_with_timeouts(
            ws,
            channel_id,
            hub_static_pub,
            TransportTimeouts::default(),
        )
        .await
    }

    async fn handshake_initiator_with_timeouts(
        mut ws: ClientWs,
        channel_id: ChannelId,
        hub_static_pub: &[u8; NOISE_KEY_LEN],
        timeouts: TransportTimeouts,
    ) -> Result<Self, TransportError> {
        let mut hs = NoiseHandshake::new_initiator(hub_static_pub)?;
        let m1 = hs.write_message(&[])?;
        let env1 = Envelope::new(EnvelopeKind::Handshake, channel_id, 0, m1)?;
        ws.send(Message::Binary(env1.encode()?.into())).await?;

        let m2_bytes = loop {
            match ws.next().await {
                Some(Ok(Message::Binary(b))) => break b,
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                Some(Ok(Message::Close(_))) | None => return Err(TransportError::Closed),
                Some(Ok(_)) => return Err(TransportError::UnexpectedHandshakeMessage),
                Some(Err(err)) => return Err(TransportError::WebSocket(err)),
            }
        };

        let env2 = Envelope::decode(&m2_bytes)?;
        if env2.kind != EnvelopeKind::Handshake || env2.channel_id != channel_id {
            return Err(TransportError::UnexpectedHandshakeMessage);
        }
        let _ = hs.read_message(&env2.payload)?;
        let transport = hs.into_transport()?;
        let channel = SecureChannel::new(channel_id, transport);
        Ok(Self {
            ws,
            channel,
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

    /// Returns `true` if a hub frame (`Beat` or payload) or WS Pong arrived within `beat` timeout.
    pub fn is_alive(&self) -> bool {
        self.last_activity.elapsed() <= self.timeouts.beat
    }

    /// Serializes, fragments, encrypts, and sends one [`ClientFrame`].
    pub async fn send_frame(&mut self, frame: &ClientFrame) -> Result<(), TransportError> {
        let plaintext = serde_json::to_vec(frame)?;
        let envelopes = self.channel.seal_message(&plaintext)?;
        for env in envelopes {
            self.ws.send(Message::Binary(env.encode()?.into())).await?;
        }
        Ok(())
    }

    /// Receives, authenticates, reassembles, and tolerantly decodes the next [`HubFrame`],
    /// enforcing the configured `beat` liveness deadline.
    pub async fn recv_frame(&mut self) -> Result<HubFrame, TransportError> {
        self.recv_frame_with_timeout(self.timeouts.beat).await
    }

    /// Receives the next [`HubFrame`] within `deadline`, updating liveness on every inbound frame.
    ///
    /// Production wiring note (Round 4 #4 / #9): when this returns
    /// `Err(TransportError::Decode(FrameDecodeError::UnknownRefusal { code, message }))`, callers
    /// must route it to `ConnectionMachine::on_unknown_refusal(&code, &message)` so truly unknown
    /// refusal codes retry up to the configured cap (default 5) and then escalate to terminal
    /// `UpgradeRequired` ("需要升级客户端").
    pub async fn recv_frame_with_timeout(
        &mut self,
        deadline: Duration,
    ) -> Result<HubFrame, TransportError> {
        timeout(deadline, async {
            loop {
                let msg = match self.ws.next().await {
                    Some(Ok(m)) => m,
                    Some(Err(err)) => return Err(TransportError::WebSocket(err)),
                    None => return Err(TransportError::Closed),
                };
                match msg {
                    Message::Binary(bytes) => {
                        self.last_activity = Instant::now();
                        let env = Envelope::decode(&bytes)?;
                        if let Some(plaintext) = self.channel.open_envelope(&env)?
                            && let Some(frame) = decode_hub_frame_tolerant(&plaintext)?
                        {
                            return Ok(frame);
                        }
                    }
                    Message::Ping(_) | Message::Pong(_) => {
                        self.last_activity = Instant::now();
                    }
                    Message::Frame(_) => {}
                    Message::Close(_) => return Err(TransportError::Closed),
                    Message::Text(_) => return Err(TransportError::UnexpectedHandshakeMessage),
                }
            }
        })
        .await
        .map_err(|_| TransportError::BeatTimeout(deadline))?
    }

    /// Gracefully closes the underlying WebSocket connection.
    pub async fn close(mut self) {
        let _ = self.ws.close(None).await;
    }
}
