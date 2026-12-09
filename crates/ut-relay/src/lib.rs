//! `ut-relay`: end-to-end encrypted ciphertext relay (`docs/tech/12-rust-migration.md` §1, §7).
//!
//! Routes Noise envelopes between one hub link and many peer sessions (devices and nodes), keyed by
//! `hub_id` and `channel_id` (wire contract: [`ut_protocol::relay_deploy`]). It never holds keys,
//! keeps only bounded queues, and logs only metadata (masked IP, short ids, sizes, close codes).
//! Besides header checks it only guards itself: registration tokens, per-IP rate and bans, caps,
//! timeouts, backpressure and credit.
//!
//! Session continuity, with no crypto state on the relay:
//! - a peer whose socket drops keeps its slot for `resume_grace_s`; reconnecting with the
//!   `x-ut-resume` token it got at attach re-binds it (the hub sees `Detached` → `Resumed`, or a
//!   bare `Resumed` on a takeover); a token for a session that is gone gets 4411;
//! - a hub link that drops keeps its sessions paused for `hub_grace_s`; when the same `hub_id`
//!   registers again it is told about every held session, then `Synced`, before any data.
//!
//! Flow: relay → hub frames share one ordered queue (lifecycle frames can't overtake a session's
//! data); its data share is capped by a semaphore, so a slow hub pauses peers instead of growing it.
//! Hub → peer data is credit-based: each session's peer queue is the hub's window.
//!
//! Closing: a relay-side close flushes the socket's queue (each frame within the send timeout),
//! sends the code, then waits up to 5 s for the far side's close; shutdown waits for all of that.

mod config;
mod guard;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::task::{AbortHandle, JoinHandle};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{HeaderValue, Response as HttpResponse, StatusCode};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::protocol::frame::CloseFrame;
use tokio_tungstenite::tungstenite::{Bytes, Message};
use tracing::{debug, info, warn};
use ut_protocol::api::types::HubId;
use ut_protocol::frame::{ChannelId, Envelope};
use ut_protocol::relay_deploy::link::{
    self, LINK_HEADER_LEN, LinkFrame, LinkTag, MAX_LINK_FRAME_BYTES,
};
use ut_protocol::relay_deploy::{
    HEADER_HUB_ID, HEADER_LINK_VERSION, HEADER_REAL_IP, HEADER_RESUME, HEALTH_PATH, HUB_PATH,
    LINK_VERSION, MAX_FIRST_FRAME_BYTES, PEER_PATH_PREFIX, RESUME_TOKEN_BYTES, close,
    is_canonical_resume_token, parse_peer_path, peer_path, relay_token_digest, sanitize_close,
    to_hex,
};

pub use config::{ConfigError, DEFAULT_RELAY_PORT, HubEntry, Limits, RelayConfig};

use guard::{ByteBucket, IpGuard, mask_ip};

/// Same as [`close::SESSION_GONE`] (kept for callers of the first draft).
pub const CLOSE_SESSION_GONE: u16 = close::SESSION_GONE;
/// Same as [`close::TRY_AGAIN`].
pub const CLOSE_TRY_AGAIN: u16 = close::TRY_AGAIN;

/// Wire protocol version served by this relay build.
#[must_use]
pub const fn supported_protocol_version() -> u32 {
    ut_protocol::PROTOCOL_VERSION
}

/// Errors produced while binding or running [`RelayServer`].
#[derive(Debug, thiserror::Error)]
pub enum RelayError {
    #[error("relay I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Point-in-time counters (tests and the shutdown log).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RelayStats {
    pub hubs_online: usize,
    pub hubs_away: usize,
    pub sessions: usize,
    pub sessions_detached: usize,
    pub connections: usize,
}

type Ws = WebSocketStream<TcpStream>;
/// An upgraded socket the relay turns away with `(code, reason)`.
type Refused = Box<(Ws, u16, &'static str)>;
type WsSink = SplitSink<Ws, Message>;
type WsStream = SplitStream<Ws>;

/// One queued frame. Peer → hub `Data` carries a permit of the link's data budget, released once
/// the frame is written; `written` fires once the socket accepted it (`Open` starts the
/// first-reply timer there, not when queued behind a slow link).
struct Item {
    bytes: Bytes,
    permit: Option<OwnedSemaphorePermit>,
    written: Option<oneshot::Sender<()>>,
}

impl Item {
    fn plain(bytes: impl Into<Bytes>) -> Self {
        Self {
            bytes: bytes.into(),
            permit: None,
            written: None,
        }
    }
}

/// Set once to ask a writer to flush what is queued and then close with `(code, reason)`.
/// Dropping the sender without setting it flushes and closes without a code.
type Stop = Option<(u16, String)>;

/// Sending side of a hub link's ordered queue.
#[derive(Clone)]
struct LinkTx {
    tx: mpsc::UnboundedSender<Item>,
    permits: Arc<Semaphore>,
}

impl LinkTx {
    fn push(&self, frame: Vec<u8>) {
        let _ = self.tx.send(Item::plain(frame));
    }

    /// Like [`push`](Self::push); the receiver resolves once the frame is on the socket (or errs
    /// when the link died first).
    fn push_tracked(&self, frame: Vec<u8>) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        let _ = self.tx.send(Item {
            written: Some(tx),
            ..Item::plain(frame)
        });
        rx
    }
}

/// A socket's reader isn't aborted on a relay-side close: it stops forwarding and lingers until
/// the far side answers the close (see [`linger`]).
struct Tasks {
    writer: AbortHandle,
    stop: watch::Sender<Stop>,
}

struct PeerHandle {
    epoch: u64,
    tx: mpsc::Sender<Item>,
    tasks: Tasks,
}

impl PeerHandle {
    fn queued(&self) -> usize {
        self.tx.max_capacity() - self.tx.capacity()
    }
}

struct LinkHandle {
    epoch: u64,
    out: LinkTx,
    tasks: Tasks,
}

struct Session {
    /// Unique per session instance, so timers never act on a successor with the same channel id.
    sid: u64,
    resume: String,
    peer: Option<PeerHandle>,
    detach_gen: u64,
    /// Flips once the hub sends its first `Data`; until then the peer may push one small frame.
    replied: watch::Sender<bool>,
    /// Credit the hub holds (or has in flight) for this session, by the relay's books.
    outstanding: u32,
}

struct HubSlot {
    link: Option<LinkHandle>,
    /// Current hub queue; peers wait on it while the hub is away (pause, don't buffer).
    link_tx: watch::Sender<Option<LinkTx>>,
    away_gen: u64,
    sessions: HashMap<ChannelId, Session>,
}

impl HubSlot {
    fn new() -> Self {
        Self {
            link: None,
            link_tx: watch::channel(None).0,
            away_gen: 0,
            sessions: HashMap::new(),
        }
    }

    /// Queues a frame for the hub in order with everything else; dropped while the hub is away
    /// (the registration sync replaces it).
    fn tell_hub(&self, frame: Vec<u8>) {
        if let Some(l) = &self.link {
            l.out.push(frame);
        }
    }

    /// Ends a session the relay decided to end: peer gets what is queued, then `peer_close`; hub
    /// gets `Close(hub_close)`.
    fn end_session(&mut self, cid: ChannelId, peer_close: (u16, &str), hub_close: (u16, &str)) {
        if let Some(p) = self.sessions.remove(&cid).and_then(|s| s.peer) {
            close_peer(p, peer_close.0, peer_close.1);
        }
        self.tell_hub(link::encode_close(cid, hub_close.0, hub_close.1));
    }
}

/// Grants the hub whatever room the session's peer queue has beyond the credit it already holds.
/// `eager` sends any amount (attach, resume, sync); otherwise wait for a quarter window to batch.
fn top_up(out: Option<&LinkTx>, cid: ChannelId, s: &mut Session, window: u32, eager: bool) {
    let (Some(out), Some(p)) = (out, &s.peer) else {
        return;
    };
    let queued = u32::try_from(p.queued()).unwrap_or(u32::MAX);
    let free = window.saturating_sub(queued).saturating_sub(s.outstanding);
    let min = if eager { 1 } else { (window / 4).max(1) };
    if free >= min {
        s.outstanding += free;
        out.push(link::encode_credit(cid, free));
    }
}

struct Inner {
    hubs: HashMap<HubId, HubSlot>,
    guard: IpGuard,
    next_epoch: u64,
    /// Set by shutdown: handshakes still in flight are turned away instead of attaching.
    closing: bool,
}

impl Inner {
    fn epoch(&mut self) -> u64 {
        self.next_epoch += 1;
        self.next_epoch
    }
}

struct Shared {
    cfg: RelayConfig,
    allowed: HashMap<HubId, [u8; 32]>,
    inner: Mutex<Inner>,
    conns: AtomicUsize,
}

/// Decrements the live-connection count once both of a socket's tasks have ended.
struct ConnGuard(Arc<Shared>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.conns.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Where an upgrade goes, decided before the 101.
enum Route {
    Hub {
        hub_id: HubId,
        /// Link version agreed in the upgrade, echoed in the `101`.
        link_version: u32,
    },
    Peer {
        hub_id: HubId,
        channel: ChannelId,
        resume: String,
        resumed: bool,
    },
}

/// Client address as the relay counts it.
#[derive(Clone, Copy)]
struct Client {
    ip: IpAddr,
    /// `false` for loopback without a usable `X-Real-IP`: every such client shares 127.0.0.1, so it
    /// must not feed bans (that would be one shared bucket).
    countable: bool,
}

enum PeerEnd {
    /// Socket dropped, went silent, or stopped taking writes: keep the slot for resume.
    Abrupt(Option<u16>),
    /// Peer closed on purpose: the session is over.
    Closed(u16),
    /// Peer broke the protocol: end the session.
    Protocol(u16, &'static str),
    /// Session or hub slot already gone; whoever removed it cleaned up.
    Gone,
}

/// Bound relay server ready to accept connections.
pub struct RelayServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    shared: Arc<Shared>,
}

impl RelayServer {
    /// Binds a TCP listener using `config`.
    pub async fn bind(config: RelayConfig) -> Result<Self, RelayError> {
        let sock = match config.bind_addr {
            SocketAddr::V4(_) => tokio::net::TcpSocket::new_v4()?,
            SocketAddr::V6(_) => tokio::net::TcpSocket::new_v6()?,
        };
        sock.set_reuseaddr(true)?;
        // Cap accepted sockets' kernel send buffer (inherited from the listener) so OS TCP
        // auto-tuning can't park megabytes ahead of `Open` (eating `first_reply_ms`) or let
        // `write_loop` exit seconds before a slow peer drains the tail (making `CLOSE_LINGER`
        // expire and RST the final frames and close code).
        let _ = sock.set_send_buffer_size(SOCKET_SNDBUF);
        sock.bind(config.bind_addr)?;
        let listener = sock.listen(1024)?;
        let local_addr = listener.local_addr()?;
        let allowed = config
            .hubs
            .iter()
            .map(|h| (h.hub_id.clone(), h.token_sha256))
            .collect();
        Ok(Self {
            listener,
            local_addr,
            shared: Arc::new(Shared {
                cfg: config,
                allowed,
                inner: Mutex::new(Inner {
                    hubs: HashMap::new(),
                    guard: IpGuard::default(),
                    next_epoch: 0,
                    closing: false,
                }),
                conns: AtomicUsize::new(0),
            }),
        })
    }

    /// Actual bound address (useful with port `0`).
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Spawns the accept loop and returns a control handle.
    #[must_use]
    pub fn spawn(self) -> RelayHandle {
        let local_addr = self.local_addr;
        let shared = Arc::clone(&self.shared);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let join = tokio::spawn(self.serve_until(shutdown_rx));
        RelayHandle {
            local_addr,
            shared,
            shutdown_tx,
            join,
        }
    }

    /// Runs the accept loop until `shutdown_rx` becomes `true`, then closes every socket with
    /// `1001` and waits (up to [`SHUTDOWN_WAIT`]) until they are all gone, so a SIGTERM still
    /// gets the code to every peer and hub before the process exits.
    pub async fn serve_until(self, mut shutdown_rx: watch::Receiver<bool>) {
        let Self {
            listener,
            local_addr,
            shared,
        } = self;
        info!(
            addr = %local_addr,
            protocol_version = supported_protocol_version(),
            hubs = shared.cfg.hubs.len(),
            "ut-relay listening"
        );
        let mut prune = tokio::time::interval(Duration::from_secs(60));
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = prune.tick() => {
                    let l = &shared.cfg.limits;
                    shared.lock().guard.prune(Instant::now(), l);
                }
                accepted = listener.accept() => match accepted {
                    Ok((stream, peer)) => shared.accept(stream, peer),
                    Err(err) => warn!(error = %err, "ut-relay accept error"),
                },
            }
        }
        // Stop taking connections now rather than leaving them in the backlog unanswered.
        drop(listener);
        shared.shutdown_all();
        let deadline = tokio::time::Instant::now() + SHUTDOWN_WAIT;
        while shared.conns.load(Ordering::Relaxed) > 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        info!(addr = %local_addr, left = shared.conns.load(Ordering::Relaxed), "ut-relay stopped");
    }
}

/// Handle to a background [`RelayServer`].
pub struct RelayHandle {
    local_addr: SocketAddr,
    shared: Arc<Shared>,
    shutdown_tx: watch::Sender<bool>,
    join: JoinHandle<()>,
}

impl RelayHandle {
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// `ws://` URL of the hub registration route.
    #[must_use]
    pub fn hub_url(&self) -> String {
        format!("ws://{}{HUB_PATH}", self.local_addr)
    }

    /// `ws://` URL of one peer session.
    #[must_use]
    pub fn peer_url(&self, hub_id: &HubId, channel_id: ChannelId) -> String {
        format!("ws://{}{}", self.local_addr, peer_path(hub_id, channel_id))
    }

    #[must_use]
    pub fn stats(&self) -> RelayStats {
        self.shared.stats()
    }

    /// Stops accepting, closes every socket with `1001`, waits until they are gone (bounded by
    /// [`SHUTDOWN_WAIT`]) and returns the counters at that point.
    pub async fn shutdown(self) -> RelayStats {
        let _ = self.shutdown_tx.send(true);
        let _ = self.join.await;
        self.shared.stats()
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic while holding the lock is a bug; keep routing rather than poisoning every socket.
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn window(&self) -> u32 {
        u32::try_from(self.cfg.limits.peer_queue_frames).unwrap_or(u32::MAX)
    }

    fn stats(&self) -> RelayStats {
        let inner = self.lock();
        let mut s = RelayStats {
            connections: self.conns.load(Ordering::Relaxed),
            ..RelayStats::default()
        };
        for slot in inner.hubs.values() {
            if slot.link.is_some() {
                s.hubs_online += 1;
            } else {
                s.hubs_away += 1;
            }
            s.sessions += slot.sessions.len();
            s.sessions_detached += slot.sessions.values().filter(|x| x.peer.is_none()).count();
        }
        s
    }

    fn accept(self: &Arc<Self>, stream: TcpStream, peer: SocketAddr) {
        let _ = stream.set_nodelay(true);
        if self.conns.load(Ordering::Relaxed) >= self.cfg.limits.max_connections {
            tokio::spawn(reply_status(stream, "503 Service Unavailable"));
            return;
        }
        self.conns.fetch_add(1, Ordering::Relaxed);
        let guard = Arc::new(ConnGuard(Arc::clone(self)));
        let shared = Arc::clone(self);
        tokio::spawn(async move {
            let deadline = shared.cfg.limits.handshake_timeout();
            match tokio::time::timeout(deadline, shared.handshake(stream, peer)).await {
                Ok(Some((ws, route, client))) => shared.attach(ws, route, client, guard).await,
                Ok(None) => {}
                Err(_) => debug!("handshake timed out"),
            }
        });
    }

    async fn handshake(
        self: &Arc<Self>,
        mut stream: TcpStream,
        peer: SocketAddr,
    ) -> Option<(Ws, Route, Client)> {
        // Plain-HTTP liveness probe; tungstenite rejects non-upgrade requests before any callback.
        let mut head = [0u8; 16];
        if let Ok(n) = stream.peek(&mut head).await
            && head[..n].starts_with(format!("GET {HEALTH_PATH} ").as_bytes())
        {
            if !drain_request_head(&mut stream).await {
                return None;
            }
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nok\n")
                .await;
            let _ = stream.shutdown().await;
            return None;
        }

        let mut ws_config = WebSocketConfig::default();
        ws_config.max_message_size = Some(MAX_LINK_FRAME_BYTES);
        ws_config.max_frame_size = Some(MAX_LINK_FRAME_BYTES);
        let mut decided: Option<(Route, Client)> = None;
        let cb = |req: &Request, mut resp: Response| -> Result<Response, ErrorResponse> {
            let client = self.client(req, peer.ip());
            let route = self.route(req, client).map_err(reject_http)?;
            match &route {
                Route::Peer { resume, .. } => {
                    let v = HeaderValue::from_str(resume)
                        .map_err(|_| reject_http(StatusCode::INTERNAL_SERVER_ERROR))?;
                    resp.headers_mut().insert(HEADER_RESUME, v);
                }
                // Always answered, so a hub never has to guess what an absent header meant.
                Route::Hub { link_version, .. } => {
                    resp.headers_mut()
                        .insert(HEADER_LINK_VERSION, HeaderValue::from(*link_version));
                }
            }
            decided = Some((route, client));
            Ok(resp)
        };
        match tokio_tungstenite::accept_hdr_async_with_config(stream, cb, Some(ws_config)).await {
            Ok(ws) => decided.map(|(route, client)| (ws, route, client)),
            Err(err) => {
                debug!(error = %err, "ws upgrade rejected");
                None
            }
        }
    }

    fn client(&self, req: &Request, remote: IpAddr) -> Client {
        if !remote.is_loopback() {
            return Client {
                ip: remote,
                countable: true,
            };
        }
        // nginx on loopback overwrites X-Real-IP; anyone else could forge it.
        if self.cfg.trust_proxy
            && let Some(ip) = req
                .headers()
                .get(HEADER_REAL_IP)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse().ok())
        {
            return Client {
                ip,
                countable: true,
            };
        }
        Client {
            ip: remote,
            countable: false,
        }
    }

    /// Decides an upgrade: everything that can be refused with an HTTP status is refused here.
    fn route(&self, req: &Request, client: Client) -> Result<Route, StatusCode> {
        let l = &self.cfg.limits;
        let now = Instant::now();
        let ip = client.ip;
        let mut inner = self.lock();
        let path = req.uri().path();
        let refuse = |status: StatusCode| {
            debug!(ip = %mask_ip(ip), path = %path_label(path), status = status.as_u16(), "upgrade refused");
            status
        };
        if inner.closing {
            return Err(refuse(StatusCode::SERVICE_UNAVAILABLE));
        }
        // Like bans, the rate only counts real client addresses: loopback without X-Real-IP is
        // every local client at once, and one shared bucket would let one starve the rest.
        if client.countable && !inner.guard.admit(ip, now, l) {
            return Err(refuse(StatusCode::TOO_MANY_REQUESTS));
        }
        if req.uri().query().is_some() {
            return Err(refuse(StatusCode::BAD_REQUEST));
        }

        if path == HUB_PATH {
            let link_version = match req.headers().get(HEADER_LINK_VERSION) {
                None => LINK_VERSION,
                Some(v) => match v.to_str().ok().and_then(parse_link_version) {
                    Some(asked) => asked.min(LINK_VERSION),
                    None => return Err(refuse(StatusCode::BAD_REQUEST)),
                },
            };
            let hub = req
                .headers()
                .get(HEADER_HUB_ID)
                .and_then(|v| v.to_str().ok());
            let token = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "));
            let ok = match (hub, token) {
                (Some(hub), Some(token)) => self
                    .allowed
                    .get(&HubId(hub.to_owned()))
                    .is_some_and(|want| ct_eq(want, &relay_token_digest(token))),
                _ => false,
            };
            // Bans only stop wrong tokens; the right token always registers.
            if !ok {
                if client.countable {
                    if inner.guard.banned(ip, now) {
                        return Err(refuse(StatusCode::FORBIDDEN));
                    }
                    if inner.guard.auth_failed(ip, now, l) {
                        warn!(ip = %mask_ip(ip), ban_s = l.ban_s, "ip banned after registration failures");
                    }
                }
                return Err(refuse(StatusCode::UNAUTHORIZED));
            }
            let hub_id = HubId(hub.unwrap_or_default().to_owned());
            if !inner.hubs.contains_key(&hub_id) && inner.hubs.len() >= l.max_hubs {
                return Err(refuse(StatusCode::SERVICE_UNAVAILABLE));
            }
            return Ok(Route::Hub {
                hub_id,
                link_version,
            });
        }

        let Some((hub_id, channel)) = parse_peer_path(path) else {
            return Err(refuse(StatusCode::NOT_FOUND));
        };
        let offered = req
            .headers()
            .get(HEADER_RESUME)
            .and_then(|v| v.to_str().ok());
        let slot = inner.hubs.get(&hub_id);
        match slot.and_then(|slot| slot.sessions.get(&channel)) {
            Some(s) => match offered {
                Some(t) if ct_eq(t.as_bytes(), s.resume.as_bytes()) => Ok(Route::Peer {
                    hub_id,
                    channel,
                    resume: s.resume.clone(),
                    resumed: true,
                }),
                // Someone else's live or held session; never let a guessed id take it over.
                _ => Err(refuse(StatusCode::CONFLICT)),
            },
            // The named session is gone (grace over, hub gone, relay restarted): upgrade and close
            // with 4411, the one signal peers act on to start over on a new channel. Never hand
            // out a fresh session under a channel the peer thinks is its old one.
            None if offered.is_some() => match offered.filter(|t| is_canonical_resume_token(t)) {
                Some(t) => Ok(Route::Peer {
                    hub_id,
                    channel,
                    resume: t.to_owned(),
                    resumed: true,
                }),
                None => Err(refuse(StatusCode::BAD_REQUEST)),
            },
            None => {
                let count = slot.map_or(0, |s| s.sessions.len());
                if count >= l.max_sessions_per_hub {
                    return Err(refuse(StatusCode::SERVICE_UNAVAILABLE));
                }
                Ok(Route::Peer {
                    hub_id,
                    channel,
                    resume: random_token().ok_or(StatusCode::INTERNAL_SERVER_ERROR)?,
                    resumed: false,
                })
            }
        }
    }

    async fn attach(self: &Arc<Self>, ws: Ws, route: Route, client: Client, conn: Arc<ConnGuard>) {
        let refused = match route {
            Route::Hub { hub_id, .. } => self.attach_hub(ws, hub_id, client.ip, Arc::clone(&conn)),
            Route::Peer {
                hub_id,
                channel,
                resume,
                resumed,
            } => self.attach_peer(
                ws,
                hub_id,
                channel,
                resume,
                resumed,
                client.ip,
                Arc::clone(&conn),
            ),
        };
        // Refusals after the 101 (4404, 4411, 1013, 1001 …) close like any other relay-side close:
        // send the code, then wait briefly for the far side's close so it isn't lost to an RST.
        // `conn` stays held until then: the socket is still open.
        if let Err(refused) = refused {
            let (mut ws, code, reason) = *refused;
            let limit = self.cfg.limits.idle();
            let _ = tokio::time::timeout(limit, ws.send(close_msg(code, reason))).await;
            let _ = tokio::time::timeout(CLOSE_LINGER, read_until_close(&mut ws)).await;
        }
        drop(conn);
    }

    fn attach_hub(
        self: &Arc<Self>,
        ws: Ws,
        hub_id: HubId,
        ip: IpAddr,
        conn: Arc<ConnGuard>,
    ) -> Result<(), Refused> {
        let l = &self.cfg.limits;
        let window = self.window();
        let mut inner = self.lock();
        if inner.closing {
            return Err(Box::new((ws, close::GOING_AWAY, "shutdown")));
        }
        let (sink, stream) = ws.split();
        let (tx, rx) = mpsc::unbounded_channel();
        let out = LinkTx {
            tx,
            permits: Arc::new(Semaphore::new(l.hub_queue_frames)),
        };
        let epoch = inner.epoch();
        let slot = inner
            .hubs
            .entry(hub_id.clone())
            .or_insert_with(HubSlot::new);
        let replaced = slot
            .link
            .take()
            .map(|old| close_link(old, close::REPLACED, "replaced"))
            .is_some();
        // The new link learns every held session, then `Synced`, before it can see any data.
        // Its credit starts from zero: whatever the old link held died with it.
        for (cid, s) in &mut slot.sessions {
            s.outstanding = 0;
            if s.peer.is_some() {
                out.push(link::encode_event(LinkTag::Resumed, *cid));
                top_up(Some(&out), *cid, s, window, true);
            } else {
                out.push(link::encode_event(LinkTag::Detached, *cid));
            }
        }
        out.push(link::encode_synced());
        let (stop, stop_rx) = watch::channel(None);
        let (dead_tx, dead_rx) = oneshot::channel();
        let writer = tokio::spawn(write_loop(
            sink,
            Queue::Link(rx),
            stop_rx,
            WriterCfg::new(l),
            || {},
            (dead_tx, Arc::clone(&conn)),
        ));
        tokio::spawn(Arc::clone(self).hub_read_loop(
            hub_id.clone(),
            epoch,
            stream,
            (dead_rx, stop.subscribe()),
            conn,
        ));
        slot.link = Some(LinkHandle {
            epoch,
            out: out.clone(),
            tasks: Tasks {
                writer: writer.abort_handle(),
                stop,
            },
        });
        slot.link_tx.send_replace(Some(out));
        info!(hub = %short(&hub_id.0), ip = %mask_ip(ip), replaced, held = slot.sessions.len(), "hub up");
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn attach_peer(
        self: &Arc<Self>,
        ws: Ws,
        hub_id: HubId,
        cid: ChannelId,
        resume: String,
        resumed: bool,
        ip: IpAddr,
        conn: Arc<ConnGuard>,
    ) -> Result<(), Refused> {
        let l = &self.cfg.limits;
        let window = self.window();
        let mut inner = self.lock();
        if inner.closing {
            return Err(Box::new((ws, close::GOING_AWAY, "shutdown")));
        }
        let epoch = inner.epoch();
        let Some(slot) = inner.hubs.get_mut(&hub_id) else {
            // A resume names a session; with the hub slot gone, so is the session.
            return Err(if resumed {
                Box::new((ws, close::SESSION_GONE, "session_gone"))
            } else {
                Box::new((ws, close::HUB_OFFLINE, "hub_offline"))
            });
        };
        let hub_online = slot.link.is_some();
        let count = slot.sessions.len();
        let fresh = match slot.sessions.get(&cid) {
            Some(s) if ct_eq(s.resume.as_bytes(), resume.as_bytes()) => false,
            Some(_) => return Err(Box::new((ws, close::REPLACED, "conflict"))),
            None if resumed => return Err(Box::new((ws, close::SESSION_GONE, "session_gone"))),
            None if !hub_online => return Err(Box::new((ws, close::HUB_OFFLINE, "hub_offline"))),
            None if count >= l.max_sessions_per_hub => {
                return Err(Box::new((ws, close::TRY_AGAIN, "full")));
            }
            None => true,
        };
        if fresh {
            slot.sessions.insert(
                cid,
                Session {
                    sid: epoch,
                    resume,
                    peer: None,
                    detach_gen: 0,
                    replied: watch::channel(false).0,
                    outstanding: 0,
                },
            );
        }
        let HubSlot {
            link: hub_link,
            link_tx,
            sessions,
            ..
        } = slot;
        let out = hub_link.as_ref().map(|h| &h.out);
        let Some(s) = sessions.get_mut(&cid) else {
            return Ok(()); // just inserted or matched above
        };
        if let Some(old) = s.peer.take() {
            close_peer(old, close::REPLACED, "replaced");
        }
        // Tell the hub before the peer's tasks exist, so `Open`/`Resumed` precede its first `Data`.
        // A peer that takes over a still-attached session (old socket replaced above) also yields
        // a bare `Resumed`, with no `Detached` before it.
        let opened = match out {
            Some(out) if fresh => Some(out.push_tracked(link::encode_event(LinkTag::Open, cid))),
            Some(out) => {
                out.push(link::encode_event(LinkTag::Resumed, cid));
                None
            }
            None => None,
        };

        let (sink, stream) = ws.split();
        let (tx, rx) = mpsc::channel(l.peer_queue_frames);
        let (stop, stop_rx) = watch::channel(None);
        let (dead_tx, dead_rx) = oneshot::channel();
        let poke = {
            let shared = Arc::clone(self);
            let hub_id = hub_id.clone();
            move || shared.peer_dequeued(&hub_id, cid, epoch)
        };
        let writer = tokio::spawn(write_loop(
            sink,
            Queue::Peer(rx),
            stop_rx,
            WriterCfg::new(l),
            poke,
            (dead_tx, Arc::clone(&conn)),
        ));
        tokio::spawn(Arc::clone(self).peer_read_loop(
            hub_id.clone(),
            cid,
            epoch,
            stream,
            PeerWatch {
                link: link_tx.subscribe(),
                replied: s.replied.subscribe(),
                writer_dead: dead_rx,
                stop: stop.subscribe(),
            },
            conn,
        ));
        s.peer = Some(PeerHandle {
            epoch,
            tx,
            tasks: Tasks {
                writer: writer.abort_handle(),
                stop,
            },
        });
        top_up(out, cid, s, window, true);

        if fresh {
            debug!(hub = %short(&hub_id.0), channel = %short(&cid.to_string()), ip = %mask_ip(ip), "session open");
            let shared = Arc::clone(self);
            let wait = l.first_reply();
            tokio::spawn(async move {
                // The hub can't answer an `Open` still queued behind data, so the clock starts
                // once it is written. A link that dies first errs here; start the clock anyway.
                if let Some(opened) = opened {
                    let _ = opened.await;
                }
                tokio::time::sleep(wait).await;
                shared.first_reply_expired(&hub_id, cid, epoch);
            });
        } else {
            debug!(hub = %short(&hub_id.0), channel = %short(&cid.to_string()), "session resumed");
        }
        Ok(())
    }

    async fn hub_read_loop(
        self: Arc<Self>,
        hub_id: HubId,
        epoch: u64,
        mut stream: WsStream,
        (mut writer_dead, mut stop): (oneshot::Receiver<()>, watch::Receiver<Stop>),
        _conn: Arc<ConnGuard>,
    ) {
        let idle = self.cfg.limits.idle();
        let main = async {
            loop {
                let msg = tokio::select! {
                    _ = &mut writer_dead => break None,
                    m = tokio::time::timeout(idle, stream.next()) => match m {
                        Err(_) => break Some(close::IDLE),
                        Ok(None | Some(Err(_))) => break None,
                        Ok(Some(Ok(m))) => m,
                    },
                };
                match msg {
                    Message::Binary(b) => match LinkFrame::parse(&b) {
                        Ok(f) => self.on_hub_frame(&hub_id, epoch, f, &b),
                        Err(err) => {
                            warn!(hub = %short(&hub_id.0), error = %err, "bad link frame");
                            break Some(close::PROTOCOL);
                        }
                    },
                    Message::Text(_) => break Some(close::UNSUPPORTED),
                    Message::Close(_) => break None,
                    Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                }
            }
        };
        let code = tokio::select! {
            code = main => Some(code),
            // The relay closed this link (replaced, shutting down): stop handling frames now.
            _ = stop.changed() => None,
        };
        if let Some(code) = code {
            self.link_down(&hub_id, epoch, code);
        }
        if stop.borrow().is_some() {
            linger(&mut stream, &mut writer_dead).await;
        }
    }

    fn on_hub_frame(&self, hub_id: &HubId, epoch: u64, f: LinkFrame<'_>, whole: &Bytes) {
        let window = self.window();
        let mut inner = self.lock();
        let Some(slot) = inner.hubs.get_mut(hub_id) else {
            return;
        };
        if slot.link.as_ref().map(|l| l.epoch) != Some(epoch) {
            return; // a replaced link's late frames
        }
        let cid = f.channel_id;
        match f.tag {
            LinkTag::Data => {
                let out = slot.link.as_ref().map(|l| &l.out);
                let Some(s) = slot.sessions.get_mut(&cid) else {
                    return; // crossed the session's Close
                };
                // An invalid envelope still costs its credit (the hub spent one on it), so the
                // books stay in step with the hub's `SendWindow` and garbage can't bypass credit.
                let valid = Envelope::validate_wire_header(f.body, cid).is_ok();
                let overrun = match s.outstanding.checked_sub(1) {
                    None => true,
                    Some(left) if !valid => {
                        s.outstanding = left;
                        warn!(hub = %short(&hub_id.0), "hub sent an invalid envelope; dropped");
                        // Nothing reached the peer queue, so no dequeue will hand the credit
                        // back; return it now or the session's window shrinks for good.
                        top_up(out, cid, s, window, true);
                        false
                    }
                    Some(left) => {
                        s.outstanding = left;
                        s.replied.send_if_modified(|r| !std::mem::replace(r, true));
                        // Detached: dropped; the credit comes back on `Resumed`.
                        s.peer.as_ref().is_some_and(|p| {
                            matches!(
                                p.tx.try_send(Item::plain(whole.slice(LINK_HEADER_LEN..))),
                                Err(mpsc::error::TrySendError::Full(_))
                            )
                        })
                    }
                };
                if overrun {
                    warn!(hub = %short(&hub_id.0), channel = %short(&cid.to_string()), "hub sent data without credit");
                    slot.end_session(cid, (close::SLOW, "slow"), (close::PROTOCOL, "no_credit"));
                }
            }
            LinkTag::Close => {
                let (code, reason) = f.close().unwrap_or((close::NORMAL, ""));
                let (code, reason) = sanitize_close(code, reason);
                if let Some(p) = slot.sessions.remove(&cid).and_then(|s| s.peer) {
                    close_peer(p, code, reason);
                }
            }
            // Lifecycle and credit frames only flow relay → hub.
            LinkTag::Open
            | LinkTag::Resumed
            | LinkTag::Detached
            | LinkTag::Credit
            | LinkTag::Synced => {}
        }
    }

    /// The peer writer took one frame off the queue: maybe hand the room back to the hub.
    fn peer_dequeued(&self, hub_id: &HubId, cid: ChannelId, epoch: u64) {
        let window = self.window();
        let mut inner = self.lock();
        let Some(HubSlot { link, sessions, .. }) = inner.hubs.get_mut(hub_id) else {
            return;
        };
        let Some(s) = sessions.get_mut(&cid) else {
            return;
        };
        if s.peer.as_ref().map(|p| p.epoch) == Some(epoch) {
            top_up(link.as_ref().map(|l| &l.out), cid, s, window, false);
        }
    }

    fn link_down(self: &Arc<Self>, hub_id: &HubId, epoch: u64, code: Option<u16>) {
        let mut inner = self.lock();
        let Some(slot) = inner.hubs.get_mut(hub_id) else {
            return;
        };
        if slot.link.as_ref().map(|l| l.epoch) != Some(epoch) {
            return;
        }
        if let Some(l) = slot.link.take() {
            l.out.permits.close();
            match code {
                Some(code) => {
                    l.tasks.stop.send_replace(Some((code, String::new())));
                }
                None => l.tasks.writer.abort(),
            }
        }
        slot.link_tx.send_replace(None);
        slot.away_gen += 1;
        let away_gen = slot.away_gen;
        info!(hub = %short(&hub_id.0), sessions = slot.sessions.len(), "hub down; holding sessions");
        let shared = Arc::clone(self);
        let hub_id = hub_id.clone();
        let wait = self.cfg.limits.hub_grace();
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            shared.hub_grace_expired(&hub_id, away_gen);
        });
    }

    fn hub_grace_expired(&self, hub_id: &HubId, away_gen: u64) {
        let mut inner = self.lock();
        let expired = inner
            .hubs
            .get(hub_id)
            .is_some_and(|s| s.link.is_none() && s.away_gen == away_gen);
        if !expired {
            return;
        }
        if let Some(slot) = inner.hubs.remove(hub_id) {
            info!(hub = %short(&hub_id.0), sessions = slot.sessions.len(), "hub grace expired");
            for s in slot.sessions.into_values() {
                if let Some(p) = s.peer {
                    close_peer(p, close::HUB_OFFLINE, "hub_offline");
                }
            }
        }
    }

    async fn peer_read_loop(
        self: Arc<Self>,
        hub_id: HubId,
        cid: ChannelId,
        epoch: u64,
        mut stream: WsStream,
        w: PeerWatch,
        _conn: Arc<ConnGuard>,
    ) {
        let PeerWatch {
            mut link,
            mut replied,
            mut writer_dead,
            mut stop,
        } = w;
        let idle = self.cfg.limits.idle();
        let mut bucket = ByteBucket::new(&self.cfg.limits);
        let mut early_sent = false;
        let main = async {
            loop {
                let msg = tokio::select! {
                    _ = &mut writer_dead => break PeerEnd::Abrupt(None),
                    m = tokio::time::timeout(idle, stream.next()) => match m {
                        Err(_) => break PeerEnd::Abrupt(Some(close::IDLE)),
                        Ok(None | Some(Err(_))) => break PeerEnd::Abrupt(None),
                        Ok(Some(Ok(m))) => m,
                    },
                };
                match msg {
                    Message::Binary(b) => {
                        // The only inspection: a well-formed header for this very channel.
                        if Envelope::validate_wire_header(&b, cid).is_err() {
                            break PeerEnd::Protocol(close::PROTOCOL, "bad_envelope");
                        }
                        let Ok(frame) = link::encode(LinkTag::Data, cid, &b) else {
                            break PeerEnd::Protocol(close::PROTOCOL, "bad_envelope");
                        };
                        // Until the hub answers, one small frame (Noise message 1) goes through; the
                        // next waits here (first_reply_ms bounds the wait), so an unanswered session
                        // can't push data at the hub.
                        if !*replied.borrow() {
                            if early_sent {
                                if replied.wait_for(|r| *r).await.is_err() {
                                    break PeerEnd::Gone;
                                }
                            } else if b.len() > MAX_FIRST_FRAME_BYTES {
                                break PeerEnd::Protocol(close::PROTOCOL, "first_frame_too_large");
                            } else {
                                early_sent = true;
                            }
                        }
                        if let Some(pause) = bucket.spend(b.len(), Instant::now()) {
                            tokio::time::sleep(pause).await;
                        }
                        if !forward(&mut link, Bytes::from(frame)).await {
                            break PeerEnd::Gone;
                        }
                    }
                    Message::Text(_) => break PeerEnd::Protocol(close::UNSUPPORTED, "text"),
                    Message::Close(f) => {
                        break PeerEnd::Closed(f.map_or(close::NORMAL, |f| u16::from(f.code)));
                    }
                    Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                }
            }
        };
        let end = tokio::select! {
            end = main => Some(end),
            // The relay ended or replaced this connection: stop forwarding at once.
            _ = stop.changed() => None,
        };
        if let Some(end) = end {
            self.peer_ended(&hub_id, cid, epoch, end);
        }
        if stop.borrow().is_some() {
            linger(&mut stream, &mut writer_dead).await;
        }
    }

    fn peer_ended(self: &Arc<Self>, hub_id: &HubId, cid: ChannelId, epoch: u64, end: PeerEnd) {
        let mut inner = self.lock();
        let Some(slot) = inner.hubs.get_mut(hub_id) else {
            return;
        };
        let ours = slot
            .sessions
            .get(&cid)
            .and_then(|s| s.peer.as_ref())
            .is_some_and(|p| p.epoch == epoch);
        if !ours {
            return; // replaced by a resume, or already cleaned up
        }
        // Everything this peer sent is already in the hub queue (forward awaited it), so these
        // lifecycle frames land after its last `Data`.
        match end {
            PeerEnd::Abrupt(code) => {
                self.detach(hub_id, slot, cid, epoch, code.map(|c| (c, "idle")));
            }
            PeerEnd::Closed(code) => {
                // Dropping the handle lets the writer flush and finish the close handshake.
                slot.sessions.remove(&cid);
                let (code, _) = sanitize_close(code, "");
                slot.tell_hub(link::encode_close(cid, code, "peer_closed"));
                debug!(hub = %short(&hub_id.0), channel = %short(&cid.to_string()), "session closed by peer");
            }
            PeerEnd::Protocol(code, reason) => {
                slot.end_session(cid, (code, reason), (close::PROTOCOL, reason));
                warn!(hub = %short(&hub_id.0), channel = %short(&cid.to_string()), reason, "peer protocol error");
            }
            PeerEnd::Gone => {}
        }
    }

    /// Unbinds a session's peer and starts its resume grace. Lock held by the caller.
    fn detach(
        self: &Arc<Self>,
        hub_id: &HubId,
        slot: &mut HubSlot,
        cid: ChannelId,
        peer_epoch: u64,
        close_with: Option<(u16, &str)>,
    ) {
        let Some(s) = slot.sessions.get_mut(&cid) else {
            return;
        };
        if s.peer.as_ref().map(|p| p.epoch) != Some(peer_epoch) {
            return;
        }
        if let Some(p) = s.peer.take() {
            match close_with {
                Some((code, reason)) => close_peer(p, code, reason),
                None => p.tasks.writer.abort(),
            }
        }
        s.detach_gen += 1;
        let (sid, detach_gen) = (s.sid, s.detach_gen);
        slot.tell_hub(link::encode_event(LinkTag::Detached, cid));
        debug!(hub = %short(&hub_id.0), channel = %short(&cid.to_string()), "session detached");
        let shared = Arc::clone(self);
        let hub_id = hub_id.clone();
        let wait = self.cfg.limits.resume_grace();
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            shared.resume_grace_expired(&hub_id, cid, sid, detach_gen);
        });
    }

    fn resume_grace_expired(&self, hub_id: &HubId, cid: ChannelId, sid: u64, detach_gen: u64) {
        let mut inner = self.lock();
        let Some(slot) = inner.hubs.get_mut(hub_id) else {
            return;
        };
        let expired = slot
            .sessions
            .get(&cid)
            .is_some_and(|s| s.sid == sid && s.peer.is_none() && s.detach_gen == detach_gen);
        if expired {
            slot.sessions.remove(&cid);
            slot.tell_hub(link::encode_close(cid, close::GOING_AWAY, "peer_gone"));
            debug!(hub = %short(&hub_id.0), channel = %short(&cid.to_string()), "resume grace expired");
        }
    }

    fn first_reply_expired(&self, hub_id: &HubId, cid: ChannelId, sid: u64) {
        let mut inner = self.lock();
        let Some(slot) = inner.hubs.get_mut(hub_id) else {
            return;
        };
        let expired = slot
            .sessions
            .get(&cid)
            .is_some_and(|s| s.sid == sid && !*s.replied.borrow());
        if !expired {
            return;
        }
        let timeout = (close::FIRST_REPLY_TIMEOUT, "timeout");
        slot.end_session(cid, timeout, timeout);
        debug!(hub = %short(&hub_id.0), channel = %short(&cid.to_string()), "first reply timeout");
    }

    fn shutdown_all(&self) {
        let mut inner = self.lock();
        inner.closing = true;
        for (_, slot) in inner.hubs.drain() {
            if let Some(l) = slot.link {
                close_link(l, close::GOING_AWAY, "shutdown");
            }
            for s in slot.sessions.into_values() {
                if let Some(p) = s.peer {
                    close_peer(p, close::GOING_AWAY, "shutdown");
                }
            }
        }
    }
}

/// What a peer reader waits on besides its socket.
struct PeerWatch {
    link: watch::Receiver<Option<LinkTx>>,
    replied: watch::Receiver<bool>,
    writer_dead: oneshot::Receiver<()>,
    /// Set when the relay closes this connection.
    stop: watch::Receiver<Stop>,
}

/// Puts one peer frame on whichever hub link is current, waiting (not buffering) while the hub is
/// away or its data budget is spent.
async fn forward(link_rx: &mut watch::Receiver<Option<LinkTx>>, bytes: Bytes) -> bool {
    loop {
        let cur = link_rx.borrow_and_update().clone();
        if let Some(l) = cur {
            let permit = tokio::select! {
                p = Arc::clone(&l.permits).acquire_owned() => p.ok(),
                // Link replaced or gone while waiting: retry on the new one.
                _ = link_rx.changed() => None,
            };
            if let Some(permit) = permit
                && l.tx
                    .send(Item {
                        permit: Some(permit),
                        ..Item::plain(bytes.clone())
                    })
                    .is_ok()
            {
                return true;
            }
            if link_rx.has_changed().is_err() {
                return false;
            }
            continue;
        }
        if link_rx.changed().await.is_err() {
            return false;
        }
    }
}

/// A writer's queue: bounded towards a peer, unbounded (data share capped by permits) towards a hub.
enum Queue {
    Peer(mpsc::Receiver<Item>),
    Link(mpsc::UnboundedReceiver<Item>),
}

impl Queue {
    async fn recv(&mut self) -> Option<Item> {
        match self {
            Self::Peer(r) => r.recv().await,
            Self::Link(r) => r.recv().await,
        }
    }

    fn close(&mut self) {
        match self {
            Self::Peer(r) => r.close(),
            Self::Link(r) => r.close(),
        }
    }
}

#[derive(Clone, Copy)]
struct WriterCfg {
    ping: Duration,
    /// Longest one write (or the final flush) may take before the socket counts as dead.
    send_timeout: Duration,
}

impl WriterCfg {
    const fn new(l: &Limits) -> Self {
        Self {
            ping: l.ping(),
            send_timeout: l.idle(),
        }
    }
}

/// One writer per socket. Frames leave in queue order; on stop, what is already queued is flushed
/// before the close frame, so a close never overtakes data. Keepalive pings go first. Exiting for
/// any reason drops `dead`, which wakes the socket's reader (and starts its close linger).
async fn write_loop(
    mut sink: WsSink,
    mut rx: Queue,
    mut stop: watch::Receiver<Stop>,
    cfg: WriterCfg,
    mut on_item: impl FnMut() + Send,
    dead: (oneshot::Sender<()>, Arc<ConnGuard>),
) {
    let _dead = dead;
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + cfg.ping, cfg.ping);
    let close = loop {
        tokio::select! {
            biased;
            _ = tick.tick() => {
                if !send(&mut sink, Message::Ping(Bytes::new()), cfg.send_timeout).await {
                    return;
                }
            }
            r = stop.changed() => break if r.is_ok() { stop.borrow().clone() } else { None },
            item = rx.recv() => match item {
                Some(item) => {
                    on_item();
                    if !send_item(&mut sink, item, cfg.send_timeout).await {
                        return;
                    }
                }
                None => break None,
            },
        }
    };
    // Flush what is queued (bounded: the peer queue, or the link's data permits, now closed).
    // Each frame gets its own timeout: a slow reader that keeps taking frames gets all of them and
    // then the close code; only one that stalls for a whole timeout is cut off.
    rx.close();
    while let Some(item) = rx.recv().await {
        if !send_item(&mut sink, item, cfg.send_timeout).await {
            return;
        }
    }
    if let Some((code, reason)) = close {
        let _ = send(&mut sink, close_msg(code, &reason), cfg.send_timeout).await;
    }
    let _ = tokio::time::timeout(cfg.send_timeout, sink.close()).await;
}

async fn send_item(sink: &mut WsSink, item: Item, limit: Duration) -> bool {
    let Item {
        bytes,
        permit,
        written,
    } = item;
    let ok = send(sink, Message::Binary(bytes), limit).await;
    drop(permit);
    if ok && let Some(w) = written {
        let _ = w.send(());
    }
    ok
}

async fn send(sink: &mut WsSink, msg: Message, limit: Duration) -> bool {
    matches!(
        tokio::time::timeout(limit, sink.send(msg)).await,
        Ok(Ok(()))
    )
}

/// Flushes what the peer already has queued, then closes; its reader stops forwarding now.
fn close_peer(p: PeerHandle, code: u16, reason: &str) {
    p.tasks.stop.send_replace(Some((code, reason.to_owned())));
}

fn close_link(l: LinkHandle, code: u16, reason: &str) {
    l.out.permits.close();
    l.tasks.stop.send_replace(Some((code, reason.to_owned())));
}

/// Longest a reader waits for the far side to answer a close the relay sent.
const CLOSE_LINGER: Duration = Duration::from_secs(5);
/// Kernel send buffer cap inherited by accepted sockets (disables multi-MiB TCP auto-tuning).
/// 128 KiB (~2 maximal envelopes) is ample on loopback behind nginx and keeps slow-link buffering
/// and memory per connection bounded.
const SOCKET_SNDBUF: u32 = 128 * 1024;
/// Longest shutdown waits for sockets to finish closing (flush, close frame, linger). systemd's
/// default stop timeout is 90 s; peers that answer promptly are gone in milliseconds.
pub const SHUTDOWN_WAIT: Duration = Duration::from_secs(10);

/// After the relay decides to close, keep reading (and discarding) while the writer flushes and
/// sends the close frame, then up to [`CLOSE_LINGER`] more for the far side's close or EOF.
/// Dropping the socket early would leave the far side writing (e.g. pongs) into a closed socket;
/// the resulting RST makes its kernel discard the unread data and close frame, and it would see a
/// bare drop instead of the code. The linger clock starts only once the writer is done, so a slow
/// flush doesn't eat it.
async fn linger(stream: &mut WsStream, writer_done: &mut oneshot::Receiver<()>) {
    if !writer_done.is_terminated() {
        tokio::select! {
            _ = &mut *writer_done => {}
            // Far side closed or dropped mid-flush: nothing left to wait for.
            () = read_until_close(stream) => return,
        }
    }
    let _ = tokio::time::timeout(CLOSE_LINGER, read_until_close(stream)).await;
}

async fn read_until_close<S>(stream: &mut S)
where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    while let Some(Ok(m)) = stream.next().await {
        if m.is_close() {
            break;
        }
    }
}

fn close_msg(code: u16, reason: &str) -> Message {
    Message::Close(Some(CloseFrame {
        code: code.into(),
        reason: reason.into(),
    }))
}

async fn reply_status(mut stream: TcpStream, status: &str) {
    // Read the request head first: closing with unread bytes makes the kernel send RST, and the
    // client would never see the status.
    let _ = tokio::time::timeout(Duration::from_secs(1), drain_request_head(&mut stream)).await;
    let _ = stream
        .write_all(
            format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await;
    let _ = stream.shutdown().await;
}

async fn drain_request_head(stream: &mut TcpStream) -> bool {
    let mut req = Vec::with_capacity(256);
    let mut buf = [0u8; 256];
    while !req.windows(4).any(|w| w == b"\r\n\r\n") && req.len() < 4096 {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => return false,
            Ok(n) => req.extend_from_slice(&buf[..n]),
        }
    }
    true
}

/// `x-ut-link-version` value: a plain decimal `u32` ≥ 1 (no sign, no leading zero).
fn parse_link_version(v: &str) -> Option<u32> {
    if v.is_empty() || v.starts_with('0') || !v.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    v.parse().ok()
}

fn reject_http(status: StatusCode) -> ErrorResponse {
    let mut resp = HttpResponse::new(None);
    *resp.status_mut() = status;
    resp
}

fn random_token() -> Option<String> {
    let mut b = [0u8; RESUME_TOKEN_BYTES];
    getrandom::fill(&mut b).ok()?;
    Some(to_hex(&b))
}

/// Constant-time equality, so token checks don't leak a prefix through timing.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn short(s: &str) -> &str {
    &s[..s.len().min(8)]
}

/// Log label for a request path: route kind and short ids only; full ids never reach the log.
fn path_label(path: &str) -> String {
    if path == HUB_PATH {
        return HUB_PATH.to_owned();
    }
    match parse_peer_path(path) {
        Some((hub, cid)) => format!(
            "{PEER_PATH_PREFIX}{}…/{}…",
            short(&hub.0),
            short(&cid.to_string())
        ),
        None => "other".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ut_protocol::frame::MAX_ENVELOPE_BYTES;

    #[test]
    fn ct_eq_matches_only_identical() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }

    #[test]
    fn tokens_are_canonical() {
        let t = random_token().unwrap();
        assert!(ut_protocol::relay_deploy::is_canonical_resume_token(&t));
        assert_ne!(t, random_token().unwrap());
    }

    #[test]
    fn envelope_cap_fits_in_link_frames() {
        const { assert!(MAX_ENVELOPE_BYTES + LINK_HEADER_LEN <= MAX_LINK_FRAME_BYTES) };
    }

    #[test]
    fn path_labels_keep_ids_short() {
        let hub = HubId("ab".repeat(16));
        let cid = ChannelId::from_bytes([0xcd; 16]);
        let label = path_label(&peer_path(&hub, cid));
        assert!(!label.contains(&hub.0) && !label.contains(&cid.to_string()));
        assert!(label.starts_with("/v1/peer/abababab"));
        assert_eq!(path_label(HUB_PATH), HUB_PATH);
        assert_eq!(
            path_label(&format!("/v1/peer/{}", "AB".repeat(16))),
            "other"
        );
    }

    /// The resume token passed the upgrade check, but the session expired before attach: the peer
    /// must hear 4411, not land silently in a fresh session it believes is the old one. The window
    /// between `route` and `attach` is too short to hit over a socket, so drive `attach` directly.
    #[tokio::test]
    async fn resume_of_a_vanished_session_closes_with_session_gone() {
        let server = RelayServer::bind(RelayConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            ..RelayConfig::default()
        })
        .await
        .unwrap();
        let shared = Arc::clone(&server.shared);
        let hub = HubId("ab".repeat(16));
        shared.lock().hubs.insert(hub.clone(), HubSlot::new());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = tokio::spawn(async move {
            let tcp = TcpStream::connect(addr).await.unwrap();
            tokio_tungstenite::client_async(format!("ws://{addr}/"), tcp)
                .await
                .unwrap()
                .0
        });
        let (tcp, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let mut client = client.await.unwrap();

        shared.conns.fetch_add(1, Ordering::Relaxed);
        let conn = Arc::new(ConnGuard(Arc::clone(&shared)));
        let route = Route::Peer {
            hub_id: hub,
            channel: ChannelId::from_bytes([1; 16]),
            resume: random_token().unwrap(),
            resumed: true,
        };
        let who = Client {
            ip: IpAddr::from([127, 0, 0, 1]),
            countable: false,
        };
        // `attach` lingers for the client's close reply, so drive it alongside the client.
        let attach = tokio::spawn({
            let shared = Arc::clone(&shared);
            async move { shared.attach(ws, route, who, conn).await }
        });
        match client.next().await {
            Some(Ok(Message::Close(Some(f)))) => {
                assert_eq!(u16::from(f.code), close::SESSION_GONE);
            }
            other => panic!("expected a 4411 close, got {other:?}"),
        }
        let started = Instant::now();
        assert!(client.next().await.is_none(), "close handshake completes");
        attach.await.unwrap();
        assert!(
            started.elapsed() < CLOSE_LINGER,
            "released on the close reply, not the linger timeout"
        );
        assert_eq!(shared.stats().sessions, 0);
        assert_eq!(shared.conns.load(Ordering::Relaxed), 0);
    }
}
