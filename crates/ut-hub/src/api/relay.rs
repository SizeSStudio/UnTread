//! Relay entry: the hub's one WebSocket to `ut-relay` (`/v1/hub`), carrying every peer session as link
//! frames tagged by `channel_id` ([`super::link`], #351).
//!
//! - Sessions outlive the link: the relay holds them across a hub reconnect, and the hub keeps their
//!   Noise state. On every registration the relay names the sessions it still holds and ends the list
//!   with `Synced`; sessions it did not name are dropped here.
//! - Flow control hub → peer: one credit per `Data`. Without credit, frames queue per session (and while
//!   the peer is detached or the link is down); a queue over the cap closes that session as slow.
//! - The relay only ever sees envelope ciphertext; the token proves this hub to the relay and is read
//!   once from a 0600 file, never logged.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use ut_protocol::api::types::SecretToken;
use ut_protocol::frame::ChannelId;

use super::link::{self, LinkFrame, LinkTag, SendWindow, close};
use super::session::{self, Out, Wire};
use super::{Api, LinkState};

/// Envelopes queued per session while it has no credit / is detached / the link is down.
const MAX_QUEUED: usize = 4096;
/// Inbound envelopes buffered per session before it counts as slow.
const SESSION_INBOUND: usize = 256;
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);

/// Where the relay is and how this hub proves itself to it.
#[derive(Clone)]
pub struct RelayConfig {
    /// `wss://relay.example` (or loopback `ws://` for tests); `/v1/hub` is appended.
    pub url: String,
    pub token: SecretToken,
}

impl std::fmt::Debug for RelayConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayConfig")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RelayError {
    #[error("relay URL must be wss:// (or ws:// on loopback): {0}")]
    InsecureUrl(String),
    #[error("websocket: {0}")]
    Ws(#[from] Box<tokio_tungstenite::tungstenite::Error>),
    #[error("bad header value")]
    Header,
    #[error("link protocol: {0}")]
    Link(#[from] link::LinkError),
    #[error("link closed")]
    Closed,
}

impl RelayConfig {
    /// Reads the token from a file (first line). The file is the hub's, mode 0600, outside the repo.
    pub fn from_file(url: String, token_file: &std::path::Path) -> std::io::Result<Self> {
        let raw = zeroize::Zeroizing::new(std::fs::read_to_string(token_file)?);
        let token = raw.lines().next().unwrap_or("").trim().to_owned();
        if token.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "relay token file is empty",
            ));
        }
        Ok(Self {
            url,
            token: SecretToken(token),
        })
    }

    fn validate(&self) -> Result<String, RelayError> {
        let u =
            url::Url::parse(&self.url).map_err(|_| RelayError::InsecureUrl(self.url.clone()))?;
        let ok = match u.scheme() {
            "wss" => true,
            "ws" => matches!(
                u.host_str(),
                Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
            ),
            _ => false,
        };
        if !ok || !u.username().is_empty() || u.password().is_some() {
            return Err(RelayError::InsecureUrl(self.url.clone()));
        }
        Ok(format!(
            "{}{}",
            self.url.trim_end_matches('/'),
            link::HUB_PATH
        ))
    }
}

enum FromSession {
    Out(Out),
    Ended,
}

struct Chan {
    inbound: mpsc::Sender<Vec<u8>>,
    window: SendWindow,
    queue: VecDeque<Vec<u8>>,
    detached: bool,
}

struct Mux {
    api: Api,
    chans: HashMap<ChannelId, Chan>,
    to_link: mpsc::Sender<(ChannelId, FromSession)>,
}

impl Mux {
    fn open(&mut self, cid: ChannelId) {
        let (in_tx, in_rx) = mpsc::channel(SESSION_INBOUND);
        let (out_tx, mut out_rx) = mpsc::channel(64);
        self.chans.insert(
            cid,
            Chan {
                inbound: in_tx,
                window: SendWindow::default(),
                queue: VecDeque::new(),
                detached: false,
            },
        );
        tokio::spawn(session::run(
            self.api.clone(),
            Wire {
                inbound: in_rx,
                outbound: out_tx,
            },
        ));
        let to_link = self.to_link.clone();
        tokio::spawn(async move {
            while let Some(o) = out_rx.recv().await {
                if to_link.send((cid, FromSession::Out(o))).await.is_err() {
                    return;
                }
            }
            let _ = to_link.send((cid, FromSession::Ended)).await;
        });
    }

    /// Envelopes that may go now (credit, attached). Queue over the cap → the session is closed as slow.
    fn push(&mut self, cid: ChannelId, env: Vec<u8>) -> Vec<Vec<u8>> {
        let Some(ch) = self.chans.get_mut(&cid) else {
            return Vec::new();
        };
        ch.queue.push_back(env);
        if ch.queue.len() > MAX_QUEUED {
            self.chans.remove(&cid);
            return vec![link::encode_close(cid, close::SLOW, "slow")];
        }
        self.flush(cid)
    }

    fn flush(&mut self, cid: ChannelId) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let Some(ch) = self.chans.get_mut(&cid) else {
            return out;
        };
        while !ch.detached && !ch.queue.is_empty() && ch.window.take() {
            if let Some(env) = ch.queue.pop_front() {
                match link::encode_data(cid, &env) {
                    Ok(f) => out.push(f),
                    Err(e) => tracing::warn!(error = %e, "dropping oversize envelope"),
                }
            }
        }
        out
    }

    /// Session output while the link is up: frames to send now.
    fn on_session(&mut self, cid: ChannelId, msg: FromSession) -> Vec<Vec<u8>> {
        match msg {
            FromSession::Out(Out::Data(env)) => self.push(cid, env),
            FromSession::Out(Out::Close(code, reason)) => {
                // Flush what the peer may still take (e.g. the `Refused` frame), then close.
                let mut out = self.flush(cid);
                if self.chans.remove(&cid).is_some() {
                    out.push(link::encode_close(cid, code, reason));
                }
                out
            }
            FromSession::Ended => {
                let mut out = self.flush(cid);
                if self.chans.remove(&cid).is_some() {
                    out.push(link::encode_close(cid, close::NORMAL, "done"));
                }
                out
            }
        }
    }

    /// Relay → hub frame. Returns frames to send back.
    fn on_relay(
        &mut self,
        f: &LinkFrame<'_>,
        named: &mut Option<HashSet<ChannelId>>,
    ) -> Vec<Vec<u8>> {
        let cid = f.channel_id;
        if let Some(n) = named.as_mut()
            && matches!(f.tag, LinkTag::Open | LinkTag::Resumed | LinkTag::Detached)
        {
            n.insert(cid);
        }
        match f.tag {
            LinkTag::Open => {
                self.chans.remove(&cid);
                self.open(cid);
                Vec::new()
            }
            LinkTag::Credit => {
                if let (Some(n), Some(ch)) = (f.credit(), self.chans.get_mut(&cid)) {
                    ch.window.grant(n);
                }
                self.flush(cid)
            }
            LinkTag::Data => {
                let Some(ch) = self.chans.get(&cid) else {
                    return Vec::new();
                };
                match ch.inbound.try_send(f.body.to_vec()) {
                    Ok(()) => Vec::new(),
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        self.chans.remove(&cid);
                        vec![link::encode_close(cid, close::SLOW, "slow")]
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => Vec::new(),
                }
            }
            LinkTag::Detached => {
                if let Some(ch) = self.chans.get_mut(&cid) {
                    ch.detached = true;
                }
                Vec::new()
            }
            LinkTag::Resumed => match self.chans.get_mut(&cid) {
                Some(ch) => {
                    ch.detached = false;
                    self.flush(cid)
                }
                // No Noise state for it (hub restarted): end it so the peer handshakes again.
                None => vec![link::encode_close(cid, close::NORMAL, "unknown_session")],
            },
            LinkTag::Close => {
                self.chans.remove(&cid);
                Vec::new()
            }
            LinkTag::Synced => {
                if let Some(n) = named.take() {
                    self.chans.retain(|cid, _| n.contains(cid));
                }
                Vec::new()
            }
        }
    }

    /// A new registration starts every window at zero.
    fn reset_windows(&mut self) {
        for ch in self.chans.values_mut() {
            ch.window.reset();
        }
    }
}

/// Runs the relay link until aborted, reconnecting with backoff.
pub fn spawn(api: Api, cfg: RelayConfig) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run(api, cfg))
}

async fn run(api: Api, cfg: RelayConfig) {
    let (to_link, mut from_sessions) = mpsc::channel(1024);
    let mut mux = Mux {
        api: api.clone(),
        chans: HashMap::new(),
        to_link,
    };
    let mut backoff = BACKOFF_MIN;
    loop {
        api.set_relay_state(LinkState::Connecting);
        match connect(&api, &cfg).await {
            Ok(ws) => {
                api.set_relay_state(LinkState::Up);
                backoff = BACKOFF_MIN;
                if let Err(e) = serve(&mut mux, ws, &mut from_sessions).await {
                    tracing::info!(error = %e, "relay link ended");
                }
            }
            Err(e) => tracing::warn!(error = %e, "relay connect failed"),
        }
        api.set_relay_state(LinkState::Down);
        // Keep taking session output while down: it queues until the link is back.
        let until = Instant::now() + backoff + Duration::from_millis(fastrand::u64(..500));
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(until) => break,
                m = from_sessions.recv() => {
                    let Some((cid, msg)) = m else { return };
                    match msg {
                        FromSession::Out(Out::Data(env)) => {
                            let _ = mux.push(cid, env);
                        }
                        // Can't tell the relay now; the next sync names it and we answer then.
                        _ => {
                            mux.chans.remove(&cid);
                        }
                    }
                }
            }
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(api: &Api, cfg: &RelayConfig) -> Result<Ws, RelayError> {
    let url = cfg.validate()?;
    let mut req = url.into_client_request().map_err(Box::new)?;
    let h = req.headers_mut();
    h.insert(
        link::HEADER_HUB_ID,
        HeaderValue::from_str(&api.keys().hub_id().0).map_err(|_| RelayError::Header)?,
    );
    let mut auth = HeaderValue::from_str(&format!("Bearer {}", cfg.token.0))
        .map_err(|_| RelayError::Header)?;
    auth.set_sensitive(true);
    h.insert("authorization", auth);
    let mut wcfg = WebSocketConfig::default();
    wcfg.max_message_size = Some(link::MAX_LINK_FRAME_BYTES);
    wcfg.max_frame_size = Some(link::MAX_LINK_FRAME_BYTES);
    let (ws, _) = tokio_tungstenite::connect_async_with_config(req, Some(wcfg), false)
        .await
        .map_err(Box::new)?;
    Ok(ws)
}

async fn serve(
    mux: &mut Mux,
    ws: Ws,
    from_sessions: &mut mpsc::Receiver<(ChannelId, FromSession)>,
) -> Result<(), RelayError> {
    let (mut sink, mut stream) = ws.split();
    mux.reset_windows();
    // Sessions the relay names before `Synced`; the rest are gone.
    let mut named = Some(HashSet::new());
    loop {
        let out = tokio::select! {
            msg = stream.next() => {
                match msg {
                    Some(Ok(Message::Binary(b))) => {
                        let f = LinkFrame::parse(&b)?;
                        mux.on_relay(&f, &mut named)
                    }
                    Some(Ok(Message::Close(_))) | None => return Err(RelayError::Closed),
                    Some(Ok(_)) => Vec::new(),
                    Some(Err(e)) => return Err(RelayError::Ws(Box::new(e))),
                }
            }
            m = from_sessions.recv() => {
                let Some((cid, msg)) = m else { return Ok(()) };
                mux.on_session(cid, msg)
            }
        };
        for f in out {
            sink.send(Message::Binary(f.into()))
                .await
                .map_err(|e| RelayError::Ws(Box::new(e)))?;
        }
    }
}
