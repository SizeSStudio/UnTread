//! `ut-relay`: end-to-end encrypted ciphertext relay (`docs/tech/12-rust-migration.md` §1, §7).
//!
//! Routes Noise envelopes between one hub link and many peer sessions (devices and nodes), keyed by
//! `hub_id` and `channel_id` (wire contract: [`ut_protocol::relay_deploy`]). It never holds keys,
//! never buffers beyond one frame per socket queue, and logs only metadata (masked IP, short ids,
//! sizes, close codes). Besides header checks it only guards itself: registration tokens, per-IP
//! rate and bans, caps, timeouts, backpressure.
//!
//! Session continuity, with no crypto state on the relay:
//! - a peer whose socket drops keeps its slot for `resume_grace_s`; reconnecting with the
//!   `x-ut-resume` token it got at attach re-binds it (the hub sees `Detached` → `Resumed`);
//! - a hub link that drops keeps its sessions paused for `hub_grace_s`; when the same `hub_id`
//!   registers again it is told about every held session (`Resumed`/`Detached`) before any data.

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
use tokio::sync::{mpsc, watch};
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
    HEADER_HUB_ID, HEADER_REAL_IP, HEADER_RESUME, HEALTH_PATH, HUB_PATH, RESUME_TOKEN_BYTES, close,
    parse_peer_path, peer_path, relay_token_digest, sanitize_close, to_hex,
};

pub use config::{ConfigError, DEFAULT_RELAY_PORT, HubEntry, Limits, RelayConfig};

use guard::{ByteBucket, IpGuard, Refusal, mask_ip};

/// Close code for "the session you tried to resume is gone; handshake again on a new channel".
pub const CLOSE_SESSION_GONE: u16 = 4411;
/// Close code for "per-hub session cap reached; try later".
pub const CLOSE_TRY_AGAIN: u16 = 1013;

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
type WsSink = SplitSink<Ws, Message>;
type WsStream = SplitStream<Ws>;
type DataTx = mpsc::Sender<Out>;

enum Out {
    Frame(Bytes),
    Close(u16, String),
}

struct Tasks {
    reader: AbortHandle,
    writer: AbortHandle,
}

struct PeerHandle {
    epoch: u64,
    tx: DataTx,
    tasks: Tasks,
}

struct LinkHandle {
    epoch: u64,
    ctrl: mpsc::UnboundedSender<Out>,
    tasks: Tasks,
}

struct Session {
    /// Unique per session instance, so timers never act on a successor with the same channel id.
    sid: u64,
    resume: String,
    peer: Option<PeerHandle>,
    detach_gen: u64,
    replied: bool,
    ip: IpAddr,
}

struct HubSlot {
    link: Option<LinkHandle>,
    /// Current hub data queue; peers wait on it while the hub is away (pause, don't buffer).
    data_tx: watch::Sender<Option<DataTx>>,
    away_gen: u64,
    sessions: HashMap<ChannelId, Session>,
}

impl HubSlot {
    fn new() -> Self {
        Self {
            link: None,
            data_tx: watch::channel(None).0,
            away_gen: 0,
            sessions: HashMap::new(),
        }
    }

    fn tell_hub(&self, frame: Vec<u8>) {
        if let Some(l) = &self.link {
            let _ = l.ctrl.send(Out::Frame(Bytes::from(frame)));
        }
    }
}

struct Inner {
    hubs: HashMap<HubId, HubSlot>,
    guard: IpGuard,
    next_epoch: u64,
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

/// Decrements the live-connection count when a socket's last task ends.
struct ConnGuard(Arc<Shared>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.conns.fetch_sub(1, Ordering::Relaxed);
    }
}

enum Route {
    Hub {
        hub_id: HubId,
    },
    Peer {
        hub_id: HubId,
        channel: ChannelId,
        resume: String,
        resumed: bool,
    },
}

enum PeerEnd {
    /// Socket dropped or went silent: keep the slot for resume.
    Abrupt(Option<u16>),
    /// Peer closed on purpose: the session is over.
    Closed(u16),
    /// Peer broke the protocol: end the session.
    Protocol(u16, &'static str),
    /// Hub slot is gone (grace expired); already cleaned up.
    HubGone,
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
        let listener = TcpListener::bind(config.bind_addr).await?;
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

    /// Runs the accept loop until `shutdown_rx` becomes `true`, then closes every socket.
    pub async fn serve_until(self, mut shutdown_rx: watch::Receiver<bool>) {
        info!(
            addr = %self.local_addr,
            protocol_version = supported_protocol_version(),
            hubs = self.shared.cfg.hubs.len(),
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
                    let l = &self.shared.cfg.limits;
                    self.shared.lock().guard.prune(Instant::now(), l);
                }
                accepted = self.listener.accept() => match accepted {
                    Ok((stream, peer)) => self.shared.accept(stream, peer),
                    Err(err) => warn!(error = %err, "ut-relay accept error"),
                },
            }
        }
        self.shared.shutdown_all();
        info!(addr = %self.local_addr, "ut-relay stopped");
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

    /// Stops accepting, closes every socket with `1001`, and waits for the accept loop.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.join.await;
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic while holding the lock is a bug; keep routing rather than poisoning every socket.
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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
        let guard = ConnGuard(Arc::clone(self));
        let shared = Arc::clone(self);
        tokio::spawn(async move {
            let deadline = shared.cfg.limits.handshake_timeout();
            match tokio::time::timeout(deadline, shared.handshake(stream, peer)).await {
                Ok(Some((ws, route, ip))) => shared.attach(ws, route, ip, guard).await,
                Ok(None) => {}
                Err(_) => debug!("handshake timed out"),
            }
        });
    }

    async fn handshake(
        self: &Arc<Self>,
        mut stream: TcpStream,
        peer: SocketAddr,
    ) -> Option<(Ws, Route, IpAddr)> {
        // Plain-HTTP liveness probe; tungstenite rejects non-upgrade requests before any callback.
        let mut head = [0u8; 16];
        if let Ok(n) = stream.peek(&mut head).await
            && head[..n].starts_with(format!("GET {HEALTH_PATH} ").as_bytes())
        {
            // Drain the request first: closing with unread bytes makes the kernel send RST, not FIN.
            let mut req = Vec::with_capacity(256);
            let mut buf = [0u8; 256];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") && req.len() < 4096 {
                match stream.read(&mut buf).await {
                    Ok(0) | Err(_) => return None,
                    Ok(n) => req.extend_from_slice(&buf[..n]),
                }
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
        let mut decided: Option<(Route, IpAddr)> = None;
        let cb = |req: &Request, mut resp: Response| -> Result<Response, ErrorResponse> {
            let ip = self.client_ip(req, peer.ip());
            let route = self.route(req, ip).map_err(reject_http)?;
            if let Route::Peer { resume, .. } = &route {
                let v = HeaderValue::from_str(resume)
                    .map_err(|_| reject_http(StatusCode::INTERNAL_SERVER_ERROR))?;
                resp.headers_mut().insert(HEADER_RESUME, v);
            }
            decided = Some((route, ip));
            Ok(resp)
        };
        match tokio_tungstenite::accept_hdr_async_with_config(stream, cb, Some(ws_config)).await {
            Ok(ws) => decided.map(|(route, ip)| (ws, route, ip)),
            Err(err) => {
                debug!(error = %err, "ws upgrade rejected");
                None
            }
        }
    }

    fn client_ip(&self, req: &Request, remote: IpAddr) -> IpAddr {
        // nginx on loopback overwrites X-Real-IP; anyone else could forge it.
        if self.cfg.trust_proxy
            && remote.is_loopback()
            && let Some(ip) = req
                .headers()
                .get(HEADER_REAL_IP)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse().ok())
        {
            return ip;
        }
        remote
    }

    /// Decides an upgrade: everything that can be refused with an HTTP status is refused here.
    fn route(&self, req: &Request, ip: IpAddr) -> Result<Route, StatusCode> {
        let l = &self.cfg.limits;
        let now = Instant::now();
        let mut inner = self.lock();
        let refuse = |status: StatusCode, path: &str| {
            debug!(ip = %mask_ip(ip), path = %truncate(path, 64), status = status.as_u16(), "upgrade refused");
            status
        };
        let path = req.uri().path();
        match inner.guard.admit(ip, now, l) {
            Err(Refusal::Banned) => return Err(refuse(StatusCode::FORBIDDEN, path)),
            Err(Refusal::RateLimited) => return Err(refuse(StatusCode::TOO_MANY_REQUESTS, path)),
            Ok(()) => {}
        }
        if req.uri().query().is_some() {
            return Err(refuse(StatusCode::BAD_REQUEST, path));
        }

        if path == HUB_PATH {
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
            if !ok {
                if inner.guard.auth_failed(ip, now, l) {
                    warn!(ip = %mask_ip(ip), ban_s = l.ban_s, "ip banned after auth failures");
                }
                return Err(refuse(StatusCode::UNAUTHORIZED, path));
            }
            let hub_id = HubId(hub.unwrap_or_default().to_owned());
            if !inner.hubs.contains_key(&hub_id) && inner.hubs.len() >= l.max_hubs {
                return Err(refuse(StatusCode::SERVICE_UNAVAILABLE, path));
            }
            return Ok(Route::Hub { hub_id });
        }

        let Some((hub_id, channel)) = parse_peer_path(path) else {
            return Err(refuse(StatusCode::NOT_FOUND, path));
        };
        let offered = req
            .headers()
            .get(HEADER_RESUME)
            .and_then(|v| v.to_str().ok());
        let existing = inner.hubs.get(&hub_id).and_then(|slot| {
            slot.sessions
                .get(&channel)
                .map(|s| (s, slot.sessions.len()))
        });
        match existing {
            Some((s, _)) => match offered {
                Some(t) if ct_eq(t.as_bytes(), s.resume.as_bytes()) => Ok(Route::Peer {
                    hub_id,
                    channel,
                    resume: s.resume.clone(),
                    resumed: true,
                }),
                // Someone else's live or held session; never let a guessed id take it over.
                _ => Err(refuse(StatusCode::CONFLICT, path)),
            },
            None => {
                let count = inner.hubs.get(&hub_id).map_or(0, |s| s.sessions.len());
                if count >= l.max_sessions_per_hub {
                    return Err(refuse(StatusCode::SERVICE_UNAVAILABLE, path));
                }
                // A fresh token tells a peer that offered an old one: the session is new, handshake again.
                Ok(Route::Peer {
                    hub_id,
                    channel,
                    resume: random_token().ok_or(StatusCode::INTERNAL_SERVER_ERROR)?,
                    resumed: false,
                })
            }
        }
    }

    async fn attach(self: &Arc<Self>, ws: Ws, route: Route, ip: IpAddr, guard: ConnGuard) {
        match route {
            Route::Hub { hub_id } => self.attach_hub(ws, hub_id, ip, guard),
            Route::Peer {
                hub_id,
                channel,
                resume,
                resumed,
            } => {
                if let Err(refused) =
                    self.attach_peer(ws, hub_id, channel, resume, resumed, ip, guard)
                {
                    let (mut ws, code, reason) = *refused;
                    let _ = ws.send(close_msg(code, reason)).await;
                    let _ = ws.close(None).await;
                }
            }
        }
    }

    fn attach_hub(self: &Arc<Self>, ws: Ws, hub_id: HubId, ip: IpAddr, guard: ConnGuard) {
        let l = &self.cfg.limits;
        let (sink, stream) = ws.split();
        let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel();
        let (data_tx, data_rx) = mpsc::channel(l.hub_queue_frames);
        let mut inner = self.lock();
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
        // The new link learns every held session before it can see any of their data.
        for (cid, s) in &slot.sessions {
            let tag = if s.peer.is_some() {
                LinkTag::Resumed
            } else {
                LinkTag::Detached
            };
            let _ = ctrl_tx.send(Out::Frame(Bytes::from(link::encode_event(tag, *cid))));
        }
        let writer = tokio::spawn(write_loop(sink, Some(ctrl_rx), data_rx, l.ping()));
        let reader =
            tokio::spawn(Arc::clone(self).hub_read_loop(hub_id.clone(), epoch, stream, guard));
        slot.link = Some(LinkHandle {
            epoch,
            ctrl: ctrl_tx,
            tasks: Tasks {
                reader: reader.abort_handle(),
                writer: writer.abort_handle(),
            },
        });
        slot.data_tx.send_replace(Some(data_tx));
        info!(hub = %short(&hub_id.0), ip = %mask_ip(ip), replaced, held = slot.sessions.len(), "hub up");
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
        guard: ConnGuard,
    ) -> Result<(), Box<(Ws, u16, &'static str)>> {
        let l = &self.cfg.limits;
        let mut inner = self.lock();
        let epoch = inner.epoch();
        let Some(slot) = inner.hubs.get_mut(&hub_id) else {
            return Err(Box::new((ws, close::HUB_OFFLINE, "hub_offline")));
        };
        let link_rx = slot.data_tx.subscribe();
        let (tx, rx) = mpsc::channel(l.peer_queue_frames);
        let spawn_tasks = |sink, stream| {
            let writer = tokio::spawn(write_loop(sink, None, rx, l.ping()));
            let reader = tokio::spawn(Arc::clone(self).peer_read_loop(
                hub_id.clone(),
                cid,
                epoch,
                stream,
                link_rx,
                guard,
            ));
            PeerHandle {
                epoch,
                tx,
                tasks: Tasks {
                    reader: reader.abort_handle(),
                    writer: writer.abort_handle(),
                },
            }
        };
        let (count, hub_online) = (slot.sessions.len(), slot.link.is_some());
        match slot.sessions.get_mut(&cid) {
            Some(s) if ct_eq(s.resume.as_bytes(), resume.as_bytes()) => {
                if let Some(old) = s.peer.take() {
                    close_peer(old, close::REPLACED, "replaced");
                }
                let (sink, stream) = ws.split();
                s.peer = Some(spawn_tasks(sink, stream));
                s.ip = ip;
                slot.tell_hub(link::encode_event(LinkTag::Resumed, cid));
                debug!(hub = %short(&hub_id.0), channel = %short(&cid.to_string()), "session resumed");
                Ok(())
            }
            Some(_) => Err(Box::new((ws, close::REPLACED, "conflict"))),
            None if resumed => Err(Box::new((ws, CLOSE_SESSION_GONE, "session_gone"))),
            None if !hub_online => Err(Box::new((ws, close::HUB_OFFLINE, "hub_offline"))),
            None if count >= l.max_sessions_per_hub => Err(Box::new((ws, CLOSE_TRY_AGAIN, "full"))),
            None => {
                let (sink, stream) = ws.split();
                slot.sessions.insert(
                    cid,
                    Session {
                        sid: epoch,
                        resume,
                        peer: Some(spawn_tasks(sink, stream)),
                        detach_gen: 0,
                        replied: false,
                        ip,
                    },
                );
                slot.tell_hub(link::encode_event(LinkTag::Open, cid));
                debug!(hub = %short(&hub_id.0), channel = %short(&cid.to_string()), ip = %mask_ip(ip), "session open");
                let shared = Arc::clone(self);
                let wait = l.first_reply();
                tokio::spawn(async move {
                    tokio::time::sleep(wait).await;
                    shared.first_reply_expired(&hub_id, cid, epoch);
                });
                Ok(())
            }
        }
    }

    async fn hub_read_loop(
        self: Arc<Self>,
        hub_id: HubId,
        epoch: u64,
        mut stream: WsStream,
        _guard: ConnGuard,
    ) {
        let idle = self.cfg.limits.ping() * 2;
        let code = loop {
            let msg = match tokio::time::timeout(idle, stream.next()).await {
                Err(_) => break Some(close::IDLE),
                Ok(None | Some(Err(_))) => break None,
                Ok(Some(Ok(m))) => m,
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
        };
        self.link_down(&hub_id, epoch, code);
    }

    fn on_hub_frame(self: &Arc<Self>, hub_id: &HubId, epoch: u64, f: LinkFrame<'_>, whole: &Bytes) {
        let mut inner = self.lock();
        let inner = &mut *inner;
        let Some(slot) = inner.hubs.get_mut(hub_id) else {
            return;
        };
        if slot.link.as_ref().map(|l| l.epoch) != Some(epoch) {
            return; // a replaced link's late frames
        }
        let cid = f.channel_id;
        match f.tag {
            LinkTag::Data => {
                if Envelope::validate_wire_header(f.body, cid).is_err() {
                    warn!(hub = %short(&hub_id.0), "hub sent an invalid envelope; dropped");
                    return;
                }
                let Some(s) = slot.sessions.get_mut(&cid) else {
                    return;
                };
                s.replied = true;
                let Some(p) = &s.peer else { return }; // detached: lost, endpoints resync by seq
                if let Err(mpsc::error::TrySendError::Full(_)) =
                    p.tx.try_send(Out::Frame(whole.slice(LINK_HEADER_LEN..)))
                {
                    let pe = p.epoch;
                    debug!(hub = %short(&hub_id.0), channel = %short(&cid.to_string()), "slow peer");
                    self.detach(hub_id, slot, cid, pe, Some((close::SLOW, "slow")));
                }
            }
            LinkTag::Close => {
                let (code, reason) = f.close().unwrap_or((close::NORMAL, ""));
                let (code, reason) = sanitize_close(code, reason);
                if let Some(s) = slot.sessions.remove(&cid) {
                    if reason == "auth"
                        && inner
                            .guard
                            .auth_failed(s.ip, Instant::now(), &self.cfg.limits)
                    {
                        warn!(ip = %mask_ip(s.ip), "ip banned after auth failures");
                    }
                    if let Some(p) = s.peer {
                        close_peer(p, code, reason);
                    }
                }
            }
            // Lifecycle frames only flow relay → hub.
            LinkTag::Open | LinkTag::Resumed | LinkTag::Detached => {}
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
        if let Some(l) = slot.link.take()
            && let Some(code) = code
        {
            let _ = l.ctrl.send(Out::Close(code, String::new()));
        }
        slot.data_tx.send_replace(None);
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
        mut link_rx: watch::Receiver<Option<DataTx>>,
        _guard: ConnGuard,
    ) {
        let idle = self.cfg.limits.ping() * 2;
        let mut bucket = ByteBucket::new(&self.cfg.limits);
        let end = loop {
            let msg = match tokio::time::timeout(idle, stream.next()).await {
                Err(_) => break PeerEnd::Abrupt(Some(close::IDLE)),
                Ok(None | Some(Err(_))) => break PeerEnd::Abrupt(None),
                Ok(Some(Ok(m))) => m,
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
                    if let Some(pause) = bucket.spend(b.len(), Instant::now()) {
                        tokio::time::sleep(pause).await;
                    }
                    if !forward(&mut link_rx, Out::Frame(Bytes::from(frame))).await {
                        break PeerEnd::HubGone;
                    }
                }
                Message::Text(_) => break PeerEnd::Protocol(close::UNSUPPORTED, "text"),
                Message::Close(f) => {
                    break PeerEnd::Closed(f.map_or(close::NORMAL, |f| u16::from(f.code)));
                }
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        };
        self.peer_ended(&hub_id, cid, epoch, end);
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
        match end {
            PeerEnd::Abrupt(code) => {
                self.detach(hub_id, slot, cid, epoch, code.map(|c| (c, "idle")));
            }
            PeerEnd::Closed(code) => {
                slot.sessions.remove(&cid);
                let (code, _) = sanitize_close(code, "");
                slot.tell_hub(link::encode_close(cid, code, "peer_closed"));
                debug!(hub = %short(&hub_id.0), channel = %short(&cid.to_string()), "session closed by peer");
            }
            PeerEnd::Protocol(code, reason) => {
                if let Some(s) = slot.sessions.remove(&cid)
                    && let Some(p) = s.peer
                {
                    close_peer(p, code, reason);
                }
                slot.tell_hub(link::encode_close(cid, close::PROTOCOL, reason));
                warn!(hub = %short(&hub_id.0), channel = %short(&cid.to_string()), reason, "peer protocol error");
            }
            PeerEnd::HubGone => {}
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
            .is_some_and(|s| s.sid == sid && !s.replied);
        if !expired {
            return;
        }
        if let Some(p) = slot.sessions.remove(&cid).and_then(|s| s.peer) {
            close_peer(p, close::FIRST_REPLY_TIMEOUT, "timeout");
        }
        slot.tell_hub(link::encode_close(
            cid,
            close::FIRST_REPLY_TIMEOUT,
            "timeout",
        ));
        debug!(hub = %short(&hub_id.0), channel = %short(&cid.to_string()), "first reply timeout");
    }

    fn shutdown_all(&self) {
        let mut inner = self.lock();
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

/// Sends one frame to whichever hub link is current, waiting (not buffering) while the hub is away.
async fn forward(link_rx: &mut watch::Receiver<Option<DataTx>>, mut out: Out) -> bool {
    loop {
        let tx = link_rx.borrow_and_update().clone();
        if let Some(tx) = tx {
            match tx.send(out).await {
                Ok(()) => return true,
                Err(mpsc::error::SendError(back)) => out = back,
            }
        }
        if link_rx.changed().await.is_err() {
            return false;
        }
    }
}

/// One writer per socket: control frames first (so `Open`/`Resumed` precede that session's data),
/// then data, plus keepalive pings.
async fn write_loop(
    mut sink: WsSink,
    mut ctrl: Option<mpsc::UnboundedReceiver<Out>>,
    mut data: mpsc::Receiver<Out>,
    ping: Duration,
) {
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + ping, ping);
    loop {
        let out = tokio::select! {
            biased;
            o = recv_ctrl(&mut ctrl) => match o {
                Some(o) => o,
                None => { ctrl = None; continue; }
            },
            o = data.recv() => match o {
                Some(o) => o,
                None => break,
            },
            _ = tick.tick() => {
                if sink.send(Message::Ping(Bytes::new())).await.is_err() {
                    return;
                }
                continue;
            }
        };
        match out {
            Out::Frame(b) => {
                if sink.send(Message::Binary(b)).await.is_err() {
                    return;
                }
            }
            Out::Close(code, reason) => {
                let _ = sink.send(close_msg(code, &reason)).await;
                break;
            }
        }
    }
    let _ = sink.close().await;
}

async fn recv_ctrl(ctrl: &mut Option<mpsc::UnboundedReceiver<Out>>) -> Option<Out> {
    match ctrl {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

fn close_peer(p: PeerHandle, code: u16, reason: &str) {
    if p.tx.try_send(Out::Close(code, reason.to_owned())).is_err() {
        // Queue full (slow peer): no graceful close, drop the socket.
        p.tasks.writer.abort();
    }
    p.tasks.reader.abort();
}

fn close_link(l: LinkHandle, code: u16, reason: &str) {
    if l.ctrl.send(Out::Close(code, reason.to_owned())).is_err() {
        l.tasks.writer.abort();
    }
    l.tasks.reader.abort();
}

fn close_msg(code: u16, reason: &str) -> Message {
    Message::Close(Some(CloseFrame {
        code: code.into(),
        reason: reason.into(),
    }))
}

async fn reply_status(mut stream: TcpStream, status: &str) {
    let _ = stream
        .write_all(
            format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await;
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

fn truncate(s: &str, n: usize) -> &str {
    let mut cut = s.len().min(n);
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    &s[..cut]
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
}
