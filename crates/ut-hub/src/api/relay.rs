//! Relay entry: the hub's one WebSocket to `ut-relay` (`/v1/hub`), carrying every peer session as link
//! frames tagged by `channel_id` ([`super::link`], #351).
//!
//! - Sessions outlive the link: the relay holds them across a hub reconnect, and the hub keeps their
//!   Noise state. On every registration the relay names the sessions it still holds and ends the list
//!   with `Synced`; sessions it did not name are dropped here.
//! - Flow control hub → peer: one credit per `Data`. Without credit, frames queue per session (and while
//!   the peer is detached or the link is down); a queue over the cap closes that session as slow.
//!   Peer → hub is capped in bytes per session, so a burst waits instead of closing the session.
//! - After `Resumed`, and for every session still alive at `Synced`, the session layer is told to
//!   resync: frames in flight on the old link or socket may be gone. A `Resumed` for a session we hold
//!   no Noise state for, or whose handshake we never finished, is answered with 4411; every other frame
//!   for an unknown session is ignored (the relay's frozen contract, `relay_deploy` *Hub: connect*).
//! - The link dies on 50 s of silence (we ping every 20 s) or a stuck send. `4409` (another hub took the
//!   registration) and HTTP 401/403 stop reconnecting and light the relay red; 429 backs off longer.
//! - The relay only ever sees envelope ciphertext; the token proves this hub to the relay and is read
//!   once from a 0600 file, never logged.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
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
/// Inbound bytes waiting for one session before it counts as slow (a burst of uploads fits).
pub(crate) const INBOUND_MAX_BYTES: usize = 8 * 1024 * 1024;
/// Envelopes handed to the session task at a time; the rest wait in the per-session byte budget.
const SESSION_INBOUND: usize = 64;
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// The relay said 429: don't come back sooner than this.
const BACKOFF_RATE_LIMITED: Duration = Duration::from_secs(60);
/// No frame (data, credit, pong) for this long → the link is dead, reconnect.
const READ_IDLE: Duration = Duration::from_secs(50);
const PING_EVERY: Duration = Duration::from_secs(20);
/// One frame onto the socket; longer means the TCP path is stuck.
const SEND_TIMEOUT: Duration = Duration::from_secs(15);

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
    /// Carries the URL with any userinfo stripped (a password in the URL must not reach logs).
    #[error("relay URL must be wss:// (or ws:// on loopback) without credentials: {0}")]
    InsecureUrl(String),
    #[error("websocket: {0}")]
    Ws(#[from] Box<tokio_tungstenite::tungstenite::Error>),
    #[error("relay answered HTTP {0}")]
    Http(u16),
    #[error("bad header value")]
    Header,
    #[error("link protocol: {0}")]
    Link(#[from] link::LinkError),
    #[error("link closed (code {0:?})")]
    Closed(Option<u16>),
    #[error("no frame from the relay for {}s", READ_IDLE.as_secs())]
    Idle,
    #[error("send to the relay stuck for {}s", SEND_TIMEOUT.as_secs())]
    SendTimeout,
}

/// What the reconnect loop does after a link ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Next {
    Retry,
    /// Retry, but not sooner than this.
    RetryAfter(Duration),
    /// Retrying can't help (another hub holds the registration, the token is refused); the owner must act.
    Stop(&'static str),
}

impl RelayError {
    pub(crate) fn next(&self) -> Next {
        match self {
            Self::Closed(Some(close::REPLACED)) => {
                Next::Stop("another hub connection took over this relay registration")
            }
            Self::Http(401 | 403) => Next::Stop("the relay refused this hub's token"),
            Self::InsecureUrl(_) => Next::Stop("the relay URL is not allowed"),
            Self::Http(429) => Next::RetryAfter(BACKOFF_RATE_LIMITED),
            _ => Next::Retry,
        }
    }
}

/// `raw` without userinfo, for error text.
pub(crate) fn redact_url(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(mut u) => {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.to_string()
        }
        Err(_) => "<unparseable>".into(),
    }
}

impl RelayConfig {
    /// Reads the token from a file (first line). The file is the hub's, mode 0600, outside the repo;
    /// a group- or world-readable file is refused.
    pub fn from_file(url: String, token_file: &std::path::Path) -> std::io::Result<Self> {
        super::keys::check_private(token_file)?;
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
        let insecure = || RelayError::InsecureUrl(redact_url(&self.url));
        let u = url::Url::parse(&self.url).map_err(|_| insecure())?;
        let ok = match u.scheme() {
            "wss" => true,
            "ws" => matches!(
                u.host_str(),
                Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
            ),
            _ => false,
        };
        if !ok || !u.username().is_empty() || u.password().is_some() {
            return Err(insecure());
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

/// Session output tagged with the session's generation: a reused `channel_id` gets a new one, so a
/// late frame from the old session can't reach (or close) the new one.
type SessionMsg = (ChannelId, u64, FromSession);

struct Chan {
    era: u64,
    /// Peer → session, unbounded but capped by `inbound_bytes` (a forwarder feeds the session).
    inbound: mpsc::UnboundedSender<Vec<u8>>,
    inbound_bytes: Arc<AtomicUsize>,
    /// "Frames may have been lost; resync." Capacity one: repeated notices collapse.
    resync: mpsc::Sender<()>,
    window: SendWindow,
    queue: VecDeque<Vec<u8>>,
    detached: bool,
    /// The session has sent Noise message 2: the handshake is complete on our side. A `Resumed` before
    /// that can't be reconciled (the peer never resumes an unfinished handshake), so it gets 4411.
    replied: bool,
}

impl Chan {
    fn resync(&self) {
        let _ = self.resync.try_send(());
    }
}

struct Mux {
    api: Api,
    chans: HashMap<ChannelId, Chan>,
    to_link: mpsc::Sender<SessionMsg>,
    next_era: u64,
}

impl Mux {
    fn new(api: Api, to_link: mpsc::Sender<SessionMsg>) -> Self {
        Self {
            api,
            chans: HashMap::new(),
            to_link,
            next_era: 0,
        }
    }

    fn open(&mut self, cid: ChannelId) {
        self.next_era += 1;
        let era = self.next_era;
        let (raw_tx, mut raw_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (in_tx, in_rx) = mpsc::channel(SESSION_INBOUND);
        let (out_tx, mut out_rx) = mpsc::channel(64);
        let (resync_tx, resync_rx) = mpsc::channel(1);
        let bytes = Arc::new(AtomicUsize::new(0));
        self.chans.insert(
            cid,
            Chan {
                era,
                inbound: raw_tx,
                inbound_bytes: bytes.clone(),
                resync: resync_tx,
                window: SendWindow::default(),
                queue: VecDeque::new(),
                detached: false,
                replied: false,
            },
        );
        // Forwarder: waits on the session instead of failing when it is busy; the byte count is what
        // decides "slow".
        tokio::spawn(async move {
            while let Some(b) = raw_rx.recv().await {
                let n = b.len();
                if in_tx.send(b).await.is_err() {
                    return;
                }
                bytes.fetch_sub(n, Ordering::Relaxed);
            }
        });
        tokio::spawn(session::run(
            self.api.clone(),
            Wire {
                inbound: in_rx,
                outbound: out_tx,
                resync: Some(resync_rx),
            },
        ));
        let to_link = self.to_link.clone();
        tokio::spawn(async move {
            while let Some(o) = out_rx.recv().await {
                if to_link.send((cid, era, FromSession::Out(o))).await.is_err() {
                    return;
                }
            }
            let _ = to_link.send((cid, era, FromSession::Ended)).await;
        });
    }

    fn current(&self, cid: ChannelId, era: u64) -> bool {
        self.chans.get(&cid).is_some_and(|c| c.era == era)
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

    /// Session output while the link is up: frames to send now. Stale generations are ignored.
    fn on_session(&mut self, cid: ChannelId, era: u64, msg: FromSession) -> Vec<Vec<u8>> {
        if !self.current(cid, era) {
            return Vec::new();
        }
        match msg {
            FromSession::Out(Out::Data(env)) => {
                if let Some(ch) = self.chans.get_mut(&cid) {
                    ch.replied = true;
                }
                self.push(cid, env)
            }
            FromSession::Out(Out::Close(code, reason)) => {
                // Flush what the peer may still take (e.g. the `Refused` frame), then close.
                let mut out = self.flush(cid);
                self.chans.remove(&cid);
                out.push(link::encode_close(cid, code, reason));
                out
            }
            FromSession::Ended => {
                let mut out = self.flush(cid);
                self.chans.remove(&cid);
                out.push(link::encode_close(cid, close::NORMAL, "done"));
                out
            }
        }
    }

    /// Session output while the link is down: data queues; a close can't be told to the relay now (the
    /// next sync names the session and we answer `SESSION_GONE` then).
    fn on_session_offline(&mut self, cid: ChannelId, era: u64, msg: FromSession) {
        if !self.current(cid, era) {
            return;
        }
        match msg {
            FromSession::Out(Out::Data(env)) => {
                if let Some(ch) = self.chans.get_mut(&cid) {
                    ch.replied = true;
                }
                let _ = self.push(cid, env);
            }
            _ => {
                self.chans.remove(&cid);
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
        let syncing = named.is_some();
        if let Some(n) = named.as_mut()
            && matches!(f.tag, LinkTag::Open | LinkTag::Resumed | LinkTag::Detached)
        {
            n.insert(cid);
        }
        let gone = || {
            vec![link::encode_close(
                cid,
                close::SESSION_GONE,
                "unknown_session",
            )]
        };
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
                let n = f.body.len();
                let before = ch.inbound_bytes.fetch_add(n, Ordering::Relaxed);
                if before + n > INBOUND_MAX_BYTES {
                    self.chans.remove(&cid);
                    return vec![link::encode_close(cid, close::SLOW, "slow")];
                }
                if ch.inbound.send(f.body.to_vec()).is_err() {
                    // The session already ended; its `Ended` closes the channel.
                    ch.inbound_bytes.fetch_sub(n, Ordering::Relaxed);
                }
                Vec::new()
            }
            // Unknown sessions: only a `Resumed` is answered (relay contract, *Hub: connect*); a
            // `Detached` for one is ignored like its `Data`, `Credit` and `Close`.
            LinkTag::Detached => {
                if let Some(ch) = self.chans.get_mut(&cid) {
                    ch.detached = true;
                }
                Vec::new()
            }
            LinkTag::Resumed => match self.chans.get_mut(&cid) {
                // Handshake never finished here: nothing to reconcile, the peer starts over.
                Some(ch) if !ch.replied => {
                    self.chans.remove(&cid);
                    gone()
                }
                Some(ch) => {
                    ch.detached = false;
                    // During a registration sync the notice waits for `Synced`, once per session.
                    if !syncing {
                        ch.resync();
                    }
                    self.flush(cid)
                }
                // No Noise state for it (hub restarted): the peer handshakes again on a new channel.
                None => gone(),
            },
            LinkTag::Close => {
                self.chans.remove(&cid);
                Vec::new()
            }
            LinkTag::Synced => {
                if let Some(n) = named.take() {
                    self.chans.retain(|cid, _| n.contains(cid));
                    for ch in self.chans.values().filter(|c| !c.detached) {
                        ch.resync();
                    }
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

    #[cfg(test)]
    fn session_count(&self) -> usize {
        self.chans.len()
    }
}

/// Runs the relay link until aborted (or until retrying can't help), reconnecting with backoff.
pub fn spawn(api: Api, cfg: RelayConfig) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run(api, cfg))
}

async fn run(api: Api, cfg: RelayConfig) {
    let (to_link, mut from_sessions) = mpsc::channel(1024);
    let mut mux = Mux::new(api.clone(), to_link);
    let mut backoff = BACKOFF_MIN;
    loop {
        api.set_relay_state(LinkState::Connecting, None);
        let res = match connect(&api, &cfg).await {
            Ok(ws) => {
                api.set_relay_state(LinkState::Up, None);
                backoff = BACKOFF_MIN;
                serve(&mut mux, ws, &mut from_sessions).await
            }
            Err(e) => Err(e),
        };
        let mut wait = backoff;
        if let Err(e) = res {
            match e.next() {
                Next::Stop(why) => {
                    tracing::error!(error = %e, "relay link stopped: {why}");
                    api.set_relay_state(LinkState::Stopped, Some(why.into()));
                    return;
                }
                Next::RetryAfter(floor) => wait = wait.max(floor),
                Next::Retry => {}
            }
            tracing::warn!(error = %e, "relay link down");
        }
        api.set_relay_state(LinkState::Down, None);
        // Keep taking session output while down: it queues until the link is back.
        let until = Instant::now() + wait + Duration::from_millis(fastrand::u64(..500));
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(until) => break,
                m = from_sessions.recv() => {
                    let Some((cid, era, msg)) = m else { return };
                    mux.on_session_offline(cid, era, msg);
                }
            }
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(api: &Api, cfg: &RelayConfig) -> Result<Ws, RelayError> {
    use tokio_tungstenite::tungstenite::Error as WsError;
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
    h.insert(
        link::HEADER_LINK_VERSION,
        HeaderValue::from(link::LINK_VERSION),
    );
    let mut wcfg = WebSocketConfig::default();
    wcfg.max_message_size = Some(link::MAX_LINK_FRAME_BYTES);
    wcfg.max_frame_size = Some(link::MAX_LINK_FRAME_BYTES);
    let connecting = tokio_tungstenite::connect_async_with_config(req, Some(wcfg), false);
    match tokio::time::timeout(READ_IDLE, connecting).await {
        Err(_) => Err(RelayError::Idle),
        Ok(Ok((ws, _))) => Ok(ws),
        Ok(Err(WsError::Http(resp))) => Err(RelayError::Http(resp.status().as_u16())),
        Ok(Err(e)) => Err(RelayError::Ws(Box::new(e))),
    }
}

async fn serve(
    mux: &mut Mux,
    ws: Ws,
    from_sessions: &mut mpsc::Receiver<SessionMsg>,
) -> Result<(), RelayError> {
    let (mut sink, mut stream) = ws.split();
    mux.reset_windows();
    // Sessions the relay names before `Synced`; the rest are gone.
    let mut named = Some(HashSet::new());
    let mut last_read = Instant::now();
    let mut ping = tokio::time::interval_at(Instant::now() + PING_EVERY, PING_EVERY);
    loop {
        let out = tokio::select! {
            msg = stream.next() => {
                last_read = Instant::now();
                match msg {
                    Some(Ok(Message::Binary(b))) => match LinkFrame::parse(&b) {
                        Ok(f) => binary(mux.on_relay(&f, &mut named)),
                        Err(e) => {
                            // Same as the relay does: a malformed frame ends the link with 1002.
                            let bye = Message::Close(Some(
                                tokio_tungstenite::tungstenite::protocol::frame::CloseFrame {
                                    code: close::LINK_PROTOCOL.into(),
                                    reason: "bad_frame".into(),
                                },
                            ));
                            let _ = tokio::time::timeout(SEND_TIMEOUT, sink.send(bye)).await;
                            return Err(e.into());
                        }
                    },
                    Some(Ok(Message::Close(c))) => {
                        return Err(RelayError::Closed(c.map(|c| u16::from(c.code))));
                    }
                    None => return Err(RelayError::Closed(None)),
                    Some(Ok(_)) => Vec::new(),
                    Some(Err(e)) => return Err(RelayError::Ws(Box::new(e))),
                }
            }
            m = from_sessions.recv() => {
                let Some((cid, era, msg)) = m else { return Ok(()) };
                binary(mux.on_session(cid, era, msg))
            }
            // Keeps the relay's idle timer fed and draws a pong that feeds ours.
            _ = ping.tick() => vec![Message::Ping(Vec::new().into())],
            _ = tokio::time::sleep_until(last_read + READ_IDLE) => return Err(RelayError::Idle),
        };
        for m in out {
            match tokio::time::timeout(SEND_TIMEOUT, sink.send(m)).await {
                Err(_) => return Err(RelayError::SendTimeout),
                Ok(Err(e)) => return Err(RelayError::Ws(Box::new(e))),
                Ok(Ok(())) => {}
            }
        }
    }
}

fn binary(frames: Vec<Vec<u8>>) -> Vec<Message> {
    frames
        .into_iter()
        .map(|f| Message::Binary(f.into()))
        .collect()
}

#[cfg(test)]
pub(crate) fn validate_for_test(cfg: &RelayConfig) -> Result<String, RelayError> {
    cfg.validate()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::roles::{RoleTable, RolesHandle};
    use crate::lane::{LaneSpec, Lanes};
    use crate::store::{Store, StoreOptions};

    async fn mux() -> (tempfile::TempDir, Mux, mpsc::Receiver<SessionMsg>) {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let lanes = Lanes::new(store.clone());
        lanes.ensure(LaneSpec::main()).await.unwrap();
        let api = Api::builder(
            store,
            lanes,
            RolesHandle::fixed(RoleTable::defaults()),
            super::super::HubKeys::generate().unwrap(),
            super::super::ApiOptions::new(dir.path().join("blobs")),
        )
        .build();
        let (tx, rx) = mpsc::channel(64);
        (dir, Mux::new(api, tx), rx)
    }

    fn cid(n: u8) -> ChannelId {
        ChannelId::from_bytes([n; 16])
    }

    fn feed(m: &mut Mux, frame: &[u8], named: &mut Option<HashSet<ChannelId>>) -> Vec<Vec<u8>> {
        m.on_relay(&LinkFrame::parse(frame).unwrap(), named)
    }

    fn closes(out: &[Vec<u8>]) -> Vec<(ChannelId, u16)> {
        out.iter()
            .filter_map(|f| {
                let f = LinkFrame::parse(f).unwrap();
                f.close().map(|(code, _)| (f.channel_id, code))
            })
            .collect()
    }

    #[tokio::test]
    async fn unknown_sessions_get_session_gone_only_on_resumed() {
        let (_d, mut m, _rx) = mux().await;
        let mut live = None;
        let out = feed(
            &mut m,
            &link::encode_event(LinkTag::Resumed, cid(9)),
            &mut live,
        );
        assert_eq!(closes(&out), vec![(cid(9), close::SESSION_GONE)]);
        // Everything else for an unknown session is ignored.
        assert!(
            feed(
                &mut m,
                &link::encode_event(LinkTag::Detached, cid(9)),
                &mut live
            )
            .is_empty()
        );
        assert!(feed(&mut m, &link::encode_credit(cid(9), 3), &mut live).is_empty());
        assert!(feed(&mut m, &link::encode_data(cid(9), b"x").unwrap(), &mut live).is_empty());
        assert!(feed(&mut m, &link::encode_close(cid(9), 1000, "x"), &mut live).is_empty());
        // A session whose handshake we never answered can't be resumed either.
        feed(
            &mut m,
            &link::encode_event(LinkTag::Open, cid(8)),
            &mut live,
        );
        let out = feed(
            &mut m,
            &link::encode_event(LinkTag::Resumed, cid(8)),
            &mut live,
        );
        assert_eq!(closes(&out), vec![(cid(8), close::SESSION_GONE)]);
        assert_eq!(m.session_count(), 0);
        // Same inside a registration sync: the relay names a session this (restarted) hub never had.
        let mut sync = Some(HashSet::new());
        let out = feed(
            &mut m,
            &link::encode_event(LinkTag::Resumed, cid(9)),
            &mut sync,
        );
        assert_eq!(closes(&out), vec![(cid(9), close::SESSION_GONE)]);
    }

    #[tokio::test]
    async fn synced_drops_sessions_the_relay_did_not_name_and_resyncs_survivors() {
        let (_d, mut m, _rx) = mux().await;
        let mut live = None;
        for n in [1, 2, 3] {
            feed(
                &mut m,
                &link::encode_event(LinkTag::Open, cid(n)),
                &mut live,
            );
        }
        assert_eq!(m.session_count(), 3);
        // Grab the resync senders' peers by swapping in receivers we hold.
        let mut notices = HashMap::new();
        for n in [1, 2, 3] {
            let (tx, rx) = mpsc::channel(1);
            let ch = m.chans.get_mut(&cid(n)).unwrap();
            ch.resync = tx;
            // As if each had answered Noise message 1.
            ch.replied = true;
            notices.insert(n, rx);
        }
        // Re-registration: 1 is attached (registration `Resumed`, no `Detached` first), 2 is detached,
        // 3 is not named → gone.
        m.reset_windows();
        let mut sync = Some(HashSet::new());
        feed(
            &mut m,
            &link::encode_event(LinkTag::Resumed, cid(1)),
            &mut sync,
        );
        assert!(
            notices.get_mut(&1).unwrap().try_recv().is_err(),
            "notice waits for Synced"
        );
        feed(
            &mut m,
            &link::encode_event(LinkTag::Detached, cid(2)),
            &mut sync,
        );
        feed(&mut m, &link::encode_synced(), &mut sync);
        assert!(sync.is_none());
        assert_eq!(m.session_count(), 2);
        assert!(!m.chans.contains_key(&cid(3)));
        assert!(notices.get_mut(&1).unwrap().try_recv().is_ok());
        assert!(notices.get_mut(&2).unwrap().try_recv().is_err());
        // The detached one resyncs when it comes back.
        feed(
            &mut m,
            &link::encode_event(LinkTag::Resumed, cid(2)),
            &mut live,
        );
        assert!(notices.get_mut(&2).unwrap().try_recv().is_ok());
    }

    #[tokio::test]
    async fn detached_sessions_queue_until_resumed_with_credit() {
        let (_d, mut m, _rx) = mux().await;
        let mut live = None;
        feed(
            &mut m,
            &link::encode_event(LinkTag::Open, cid(1)),
            &mut live,
        );
        let era = m.chans[&cid(1)].era;
        feed(&mut m, &link::encode_credit(cid(1), 10), &mut live);
        // Noise message 2 went out (spends one credit): the handshake is complete here.
        let m2 = m.on_session(cid(1), era, FromSession::Out(Out::Data(b"m2".to_vec())));
        assert_eq!(m2.len(), 1);
        feed(
            &mut m,
            &link::encode_event(LinkTag::Detached, cid(1)),
            &mut live,
        );
        let out = m.on_session(cid(1), era, FromSession::Out(Out::Data(b"x".to_vec())));
        assert!(out.is_empty(), "nothing goes to a detached peer");
        let out = feed(
            &mut m,
            &link::encode_event(LinkTag::Resumed, cid(1)),
            &mut live,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(LinkFrame::parse(&out[0]).unwrap().body, b"x");
    }

    #[tokio::test]
    async fn a_reused_channel_ignores_the_old_sessions_output() {
        let (_d, mut m, _rx) = mux().await;
        let mut live = None;
        feed(
            &mut m,
            &link::encode_event(LinkTag::Open, cid(1)),
            &mut live,
        );
        let old = m.chans[&cid(1)].era;
        feed(
            &mut m,
            &link::encode_event(LinkTag::Open, cid(1)),
            &mut live,
        );
        feed(&mut m, &link::encode_credit(cid(1), 10), &mut live);
        // The old session ending must not close the new one, nor its data reach the new peer.
        assert!(m.on_session(cid(1), old, FromSession::Ended).is_empty());
        assert!(
            m.on_session(cid(1), old, FromSession::Out(Out::Data(b"old".to_vec())))
                .is_empty()
        );
        assert_eq!(m.session_count(), 1);
        let new = m.chans[&cid(1)].era;
        assert_ne!(old, new);
        let out = m.on_session(cid(1), new, FromSession::Out(Out::Data(b"new".to_vec())));
        assert_eq!(LinkFrame::parse(&out[0]).unwrap().body, b"new");
    }

    #[tokio::test]
    async fn inbound_bursts_wait_and_only_a_byte_overrun_is_slow() {
        let (_d, mut m, _rx) = mux().await;
        let mut live = None;
        feed(
            &mut m,
            &link::encode_event(LinkTag::Open, cid(1)),
            &mut live,
        );
        // Far more frames than the session channel holds, well under the byte cap: nothing closes.
        let small = link::encode_data(cid(1), &[0u8; 64]).unwrap();
        for _ in 0..(SESSION_INBOUND * 8) {
            assert!(feed(&mut m, &small, &mut live).is_empty());
        }
        // Pretend the session is stuck with the budget nearly used: the next frame overruns it.
        m.chans[&cid(1)]
            .inbound_bytes
            .store(INBOUND_MAX_BYTES - 10, Ordering::Relaxed);
        let out = feed(&mut m, &small, &mut live);
        assert_eq!(closes(&out), vec![(cid(1), close::SLOW)]);
        assert_eq!(m.session_count(), 0);
    }

    #[tokio::test]
    async fn outbound_queue_over_the_cap_closes_as_slow() {
        let (_d, mut m, _rx) = mux().await;
        let mut live = None;
        feed(
            &mut m,
            &link::encode_event(LinkTag::Open, cid(1)),
            &mut live,
        );
        let era = m.chans[&cid(1)].era;
        for _ in 0..MAX_QUEUED {
            assert!(
                m.on_session(cid(1), era, FromSession::Out(Out::Data(vec![1])))
                    .is_empty()
            );
        }
        let out = m.on_session(cid(1), era, FromSession::Out(Out::Data(vec![1])));
        assert_eq!(closes(&out), vec![(cid(1), close::SLOW)]);
    }

    #[test]
    fn link_endings_map_to_retry_backoff_or_stop() {
        assert!(matches!(
            RelayError::Closed(Some(close::REPLACED)).next(),
            Next::Stop(_)
        ));
        assert!(matches!(RelayError::Http(401).next(), Next::Stop(_)));
        assert!(matches!(RelayError::Http(403).next(), Next::Stop(_)));
        assert_eq!(
            RelayError::Http(429).next(),
            Next::RetryAfter(BACKOFF_RATE_LIMITED)
        );
        assert_eq!(RelayError::Idle.next(), Next::Retry);
        assert_eq!(RelayError::Closed(None).next(), Next::Retry);
        assert_eq!(RelayError::Http(502).next(), Next::Retry);
    }
}
