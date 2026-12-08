//! `ut-relay`: end-to-end encrypted Noise NK ciphertext relay (`docs/tech/12-rust-migration.md` §1, probe P4).
//!
//! Never holds keys, never buffers plaintext, and imports only `ut-protocol` from this workspace.
//! Peers connect over WebSocket to `/v1/channel/<32-hex-channel-id>`; once two peers attach to
//! the same channel, every binary [`ut_protocol::frame::Envelope`] is header-validated and
//! forwarded verbatim as ciphertext.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{Response as HttpResponse, StatusCode};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::protocol::frame::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tracing::{debug, info, warn};
use ut_protocol::frame::{ChannelId, Envelope, MAX_ENVELOPE_BYTES};

/// Default loopback listening port matching `relay.yaml` baseline.
pub const DEFAULT_RELAY_PORT: u16 = 7840;

/// URL path prefix for channel pairing WebSocket upgrades.
pub const CHANNEL_PATH_PREFIX: &str = "/v1/channel/";

/// Default upper bound on concurrent channels handled by a single relay instance.
pub const DEFAULT_MAX_CHANNELS: usize = 1024;

/// Default maximum time a peer waits alone for its partner before the relay closes the slot.
pub const DEFAULT_PAIR_TIMEOUT: Duration = Duration::from_secs(30);

/// Wire protocol version served by this relay build.
#[must_use]
pub const fn supported_protocol_version() -> u32 {
    ut_protocol::PROTOCOL_VERSION
}

/// Errors produced while binding or running [`RelayServer`].
#[derive(Debug, thiserror::Error)]
pub enum RelayError {
    /// Failed to bind or accept on the TCP listener.
    #[error("relay I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Runtime configuration for [`RelayServer`].
#[derive(Debug, Clone)]
pub struct RelayConfig {
    /// Address and port to listen on (defaults to `127.0.0.1:7840`).
    pub bind_addr: SocketAddr,
    /// Maximum concurrent channels (waiting + paired).
    pub max_channels: usize,
    /// Maximum time the first peer waits for its partner to join the same `channel_id`.
    pub pair_timeout: Duration,
    /// Maximum allowed WebSocket message/frame size in bytes (defaults to [`MAX_ENVELOPE_BYTES`]).
    pub max_frame_bytes: usize,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_RELAY_PORT),
            max_channels: DEFAULT_MAX_CHANNELS,
            pair_timeout: DEFAULT_PAIR_TIMEOUT,
            max_frame_bytes: MAX_ENVELOPE_BYTES,
        }
    }
}

type WsStream = WebSocketStream<TcpStream>;

enum ChannelSlot {
    Waiting {
        slot_id: u64,
        partner_tx: oneshot::Sender<WsStream>,
    },
    Paired {
        slot_id: u64,
    },
}

struct RelayState {
    channels: Mutex<HashMap<ChannelId, ChannelSlot>>,
    next_slot_id: AtomicU64,
    config: RelayConfig,
}

impl RelayState {
    fn new(config: RelayConfig) -> Self {
        Self {
            channels: Mutex::new(HashMap::new()),
            next_slot_id: AtomicU64::new(1),
            config,
        }
    }

    fn active_channels(&self) -> usize {
        self.channels
            .lock()
            .expect("relay channel map poisoned")
            .len()
    }

    fn remove_if_slot_matches(&self, channel_id: ChannelId, slot_id: u64) {
        let mut map = self.channels.lock().expect("relay channel map poisoned");
        let matches = match map.get(&channel_id) {
            Some(
                ChannelSlot::Waiting { slot_id: id, .. } | ChannelSlot::Paired { slot_id: id },
            ) => *id == slot_id,
            None => false,
        };
        if matches {
            map.remove(&channel_id);
        }
    }
}

/// Bound ciphertext-only WebSocket relay server ready to accept connections.
pub struct RelayServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    state: Arc<RelayState>,
}

impl RelayServer {
    /// Binds a TCP listener for the relay using `config`.
    pub async fn bind(config: RelayConfig) -> Result<Self, RelayError> {
        let listener = TcpListener::bind(config.bind_addr).await?;
        let local_addr = listener.local_addr()?;
        Ok(Self {
            listener,
            local_addr,
            state: Arc::new(RelayState::new(config)),
        })
    }

    /// Returns the actual bound socket address (useful when binding to port `0`).
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Spawns the relay accept loop onto the current Tokio runtime and returns a control handle.
    #[must_use]
    pub fn spawn(self) -> RelayHandle {
        let local_addr = self.local_addr;
        let state = Arc::clone(&self.state);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let join = tokio::spawn(async move {
            self.serve_until(shutdown_rx).await;
        });
        RelayHandle {
            local_addr,
            state,
            shutdown_tx,
            join,
        }
    }

    /// Runs the accept loop until `shutdown_rx` becomes `true`.
    pub async fn serve_until(self, mut shutdown_rx: watch::Receiver<bool>) {
        info!(
            addr = %self.local_addr,
            protocol_version = supported_protocol_version(),
            "ut-relay listening"
        );
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                accepted = self.listener.accept() => {
                    match accepted {
                        Ok((stream, _peer_addr)) => {
                            let _ = stream.set_nodelay(true);
                            let state = Arc::clone(&self.state);
                            let conn_shutdown = shutdown_rx.clone();
                            tokio::spawn(async move {
                                handle_connection(stream, state, conn_shutdown).await;
                            });
                        }
                        Err(err) => {
                            warn!(error = %err, "ut-relay accept error");
                        }
                    }
                }
            }
        }
        info!(addr = %self.local_addr, "ut-relay stopped");
    }
}

/// Handle to a background [`RelayServer`] task.
pub struct RelayHandle {
    local_addr: SocketAddr,
    state: Arc<RelayState>,
    shutdown_tx: watch::Sender<bool>,
    join: JoinHandle<()>,
}

impl RelayHandle {
    /// Returns the bound listening address.
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Formats the loopback/direct `ws://` URL for a given `channel_id`.
    #[must_use]
    pub fn ws_url(&self, channel_id: ChannelId) -> String {
        format!("ws://{}{CHANNEL_PATH_PREFIX}{channel_id}", self.local_addr)
    }

    /// Returns the number of channels currently waiting or paired.
    #[must_use]
    pub fn active_channels(&self) -> usize {
        self.state.active_channels()
    }

    /// Signals the relay to stop accepting connections and awaits its task exit.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.join.await;
    }
}

/// Extracts and validates `/v1/channel/<32-lower-hex>` from an HTTP upgrade path.
pub fn parse_channel_path(path: &str) -> Option<ChannelId> {
    let tail = path.strip_prefix(CHANNEL_PATH_PREFIX)?;
    if tail.contains('/') || tail.contains('\\') || tail.contains("..") || tail.contains('%') {
        return None;
    }
    tail.parse().ok()
}

fn reject_http(status: StatusCode) -> ErrorResponse {
    HttpResponse::builder()
        .status(status)
        .body(None)
        .expect("static status response is valid")
}

async fn handle_connection(
    stream: TcpStream,
    state: Arc<RelayState>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut ws_config = WebSocketConfig::default();
    ws_config.max_message_size = Some(state.config.max_frame_bytes);
    ws_config.max_frame_size = Some(state.config.max_frame_bytes);

    let mut chosen_channel: Option<ChannelId> = None;
    let state_for_hdr = Arc::clone(&state);

    let ws = match tokio_tungstenite::accept_hdr_async_with_config(
        stream,
        |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
            // Reject query strings or non-canonical paths to keep routing unambiguous.
            if req.uri().query().is_some() {
                return Err(reject_http(StatusCode::BAD_REQUEST));
            }
            let Some(channel_id) = parse_channel_path(req.uri().path()) else {
                return Err(reject_http(StatusCode::NOT_FOUND));
            };

            let map = state_for_hdr
                .channels
                .lock()
                .expect("relay channel map poisoned");
            match map.get(&channel_id) {
                Some(ChannelSlot::Paired { .. }) => {
                    return Err(reject_http(StatusCode::CONFLICT));
                }
                None if map.len() >= state_for_hdr.config.max_channels => {
                    return Err(reject_http(StatusCode::SERVICE_UNAVAILABLE));
                }
                _ => {}
            }
            chosen_channel = Some(channel_id);
            Ok(resp)
        },
        Some(ws_config),
    )
    .await
    {
        Ok(ws) => ws,
        Err(err) => {
            debug!(error = %err, "ws upgrade rejected");
            return;
        }
    };

    let Some(channel_id) = chosen_channel else {
        return;
    };
    let cid_short = short_channel_id(channel_id);

    enum AttachOutcome {
        WaitForPartner {
            slot_id: u64,
            partner_rx: oneshot::Receiver<WsStream>,
        },
        HandedOff {
            slot_id: u64,
            partner_tx: oneshot::Sender<WsStream>,
        },
        Rejected(CloseCode, &'static str),
    }

    let outcome = {
        let mut map = state.channels.lock().expect("relay channel map poisoned");
        match map.remove(&channel_id) {
            None => {
                if map.len() >= state.config.max_channels {
                    AttachOutcome::Rejected(CloseCode::Again, "relay at capacity")
                } else {
                    let slot_id = state.next_slot_id.fetch_add(1, Ordering::Relaxed);
                    let (partner_tx, partner_rx) = oneshot::channel();
                    map.insert(
                        channel_id,
                        ChannelSlot::Waiting {
                            slot_id,
                            partner_tx,
                        },
                    );
                    AttachOutcome::WaitForPartner {
                        slot_id,
                        partner_rx,
                    }
                }
            }
            Some(ChannelSlot::Waiting {
                slot_id,
                partner_tx,
            }) => {
                map.insert(channel_id, ChannelSlot::Paired { slot_id });
                AttachOutcome::HandedOff {
                    slot_id,
                    partner_tx,
                }
            }
            Some(paired @ ChannelSlot::Paired { .. }) => {
                map.insert(channel_id, paired);
                AttachOutcome::Rejected(CloseCode::Policy, "channel already paired")
            }
        }
    };

    match outcome {
        AttachOutcome::Rejected(code, reason) => {
            let mut ws = ws;
            let _ = ws
                .close(Some(CloseFrame {
                    code,
                    reason: reason.into(),
                }))
                .await;
        }
        AttachOutcome::HandedOff {
            slot_id,
            partner_tx,
        } => {
            if let Err(mut returned_ws) = partner_tx.send(ws) {
                // Waiting peer timed out right as partner arrived; release slot and close cleanly.
                state.remove_if_slot_matches(channel_id, slot_id);
                let _ = returned_ws.close(None).await;
            }
        }
        AttachOutcome::WaitForPartner {
            slot_id,
            partner_rx,
        } => {
            debug!(channel = %cid_short, "peer waiting for partner");
            let pair_timeout = state.config.pair_timeout;
            let partner_ws = tokio::select! {
                res = partner_rx => res.ok(),
                () = tokio::time::sleep(pair_timeout) => {
                    debug!(channel = %cid_short, "pair wait timed out");
                    None
                }
                _ = shutdown_rx.changed() => None,
            };

            let Some(ws_b) = partner_ws else {
                state.remove_if_slot_matches(channel_id, slot_id);
                let mut ws = ws;
                let _ = ws.close(None).await;
                return;
            };

            debug!(channel = %cid_short, "channel paired");
            relay_pair(channel_id, ws, ws_b, shutdown_rx).await;
            state.remove_if_slot_matches(channel_id, slot_id);
            debug!(channel = %cid_short, "channel closed");
        }
    }
}

async fn relay_pair(
    channel_id: ChannelId,
    ws_a: WsStream,
    ws_b: WsStream,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let (mut sink_a, mut stream_a) = ws_a.split();
    let (mut sink_b, mut stream_b) = ws_b.split();
    let cid_short = short_channel_id(channel_id);

    let a_to_b = pump_ciphertext(channel_id, &cid_short, &mut stream_a, &mut sink_b);
    let b_to_a = pump_ciphertext(channel_id, &cid_short, &mut stream_b, &mut sink_a);

    tokio::select! {
        _ = a_to_b => {}
        _ = b_to_a => {}
        _ = shutdown_rx.changed() => {}
    }

    let _ = sink_a.send(Message::Close(None)).await;
    let _ = sink_b.send(Message::Close(None)).await;
}

async fn pump_ciphertext<S, K>(channel_id: ChannelId, cid_short: &str, src: &mut S, dst: &mut K)
where
    S: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
    K: SinkExt<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    while let Some(item) = src.next().await {
        match item {
            Ok(Message::Binary(bytes)) => {
                // Relay validates only the routing envelope header and forwards raw ciphertext.
                if let Err(err) = Envelope::validate_wire_header(&bytes, channel_id) {
                    warn!(
                        channel = %cid_short,
                        bytes = bytes.len(),
                        reason = %err,
                        "dropping channel on invalid envelope"
                    );
                    let _ = dst
                        .send(Message::Close(Some(CloseFrame {
                            code: CloseCode::Protocol,
                            reason: "invalid envelope".into(),
                        })))
                        .await;
                    return;
                }
                if dst.send(Message::Binary(bytes)).await.is_err() {
                    return;
                }
            }
            Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
            Ok(Message::Text(_)) => {
                warn!(
                    channel = %cid_short,
                    "dropping channel on unexpected text frame"
                );
                let _ = dst
                    .send(Message::Close(Some(CloseFrame {
                        code: CloseCode::Unsupported,
                        reason: "binary ciphertext only".into(),
                    })))
                    .await;
                return;
            }
            Ok(Message::Close(_)) | Err(_) => return,
        }
    }
}

fn short_channel_id(id: ChannelId) -> String {
    let full = id.to_string();
    full[..8].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_channel_path_enforces_strict_canonical_hex() {
        let cid = ChannelId::random().expect("cid");
        let valid = format!("{CHANNEL_PATH_PREFIX}{cid}");
        assert_eq!(parse_channel_path(&valid), Some(cid));

        assert_eq!(parse_channel_path("/v1/channel/"), None);
        assert_eq!(parse_channel_path("/v1/channel/not-hex"), None);
        assert_eq!(
            parse_channel_path(&format!(
                "{CHANNEL_PATH_PREFIX}{}",
                cid.to_string().to_uppercase()
            )),
            None
        );
        assert_eq!(parse_channel_path("/v1/channel/../etc/passwd"), None);
        assert_eq!(parse_channel_path(&format!("{valid}/extra")), None);
    }
}
