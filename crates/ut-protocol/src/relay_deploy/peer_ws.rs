//! One peer session's socket (feature `peer-ws`): the part of the relay contract every peer (node,
//! desktop) runs the same way, so it lives here once instead of in each. Not wire; free to change.
//!
//! - [`PeerSocket::connect`] dials the session URL ([`super::dial::peer_url`]), keeps the
//!   [`super::HEADER_RESUME`] token from the `101`, and hands the raw socket back for the Noise
//!   handshake ([`PeerSocket::handshake`]).
//! - After the handshake one I/O task owns the socket: it reads continuously (pings answered),
//!   pings every [`PING_EVERY`], treats [`READ_IDLE`] of silence or a stuck write as a drop, and on a
//!   drop whose action is *resume* ([`super::dial::on_close`]) redials the same path with the token
//!   within [`RESUME_GRACE`]. A `4411` right after that `101` ends the session like any other
//!   *new channel* code.
//! - Frames in flight across a drop are lost both ways; the caller reconciles (`/node/v1`:
//!   `HeartbeatAck.runs` cursors and command resends; `/api/v1`: `Beat`/`Subscribe`). Envelope bytes
//!   cross unchanged: encryption stays with the caller's `SecureChannel`.
//! - When the session can't continue the inbound side ends; [`PeerSocket::ended`] says why.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::dial::{PeerAction, backoff, on_close, on_http};
use super::{HEADER_RESUME, is_canonical_resume_token};
use crate::frame::{ChannelId, Envelope, EnvelopeKind, MAX_ENVELOPE_BYTES};
use crate::noise::{NOISE_KEY_LEN, NoiseHandshake, NoiseTransport};

/// The raw socket type.
pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Keepalive ping period (the relay pings every 25 s; ours keeps NAT state warm too).
pub const PING_EVERY: Duration = Duration::from_secs(20);
/// Nothing heard (not even a pong) for this long = dropped without a close code.
pub const READ_IDLE: Duration = Duration::from_secs(50);
/// One write onto the socket; longer means the path is stuck.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
/// The relay holds a dropped session this long (`resume_grace_s`); stop redialling a bit before.
pub const RESUME_GRACE: Duration = Duration::from_secs(28);
/// Upgrade (TCP + TLS + HTTP) within this.
pub const DIAL_TIMEOUT: Duration = Duration::from_secs(15);
/// Envelopes buffered each way between the caller and the I/O task.
const QUEUE: usize = 256;
/// The caller left the inbound queue full this long: it is stuck (or blocked on our full outbound
/// queue), so end the session instead of letting the two queues wait on each other forever.
pub const DELIVER_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(30)
};

/// Why dialling failed.
#[derive(Debug, thiserror::Error)]
pub enum DialError {
    #[error("upgrade refused with HTTP {0}")]
    Http(u16),
    #[error("websocket: {0}")]
    Ws(Box<WsError>),
    #[error("dial timed out")]
    Timeout,
    #[error("bad resume token header")]
    Header,
    #[error("closed during the handshake (code {0:?})")]
    Closed(Option<u16>),
    #[error("handshake: {0}")]
    Handshake(String),
}

/// Why a session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerEnd {
    /// The caller closed it.
    Local,
    /// Dropped with this close code (or none) and not resumable; start over on a new channel.
    Dropped(Option<u16>),
    /// Redialling the same session failed (refused, past the grace).
    ResumeFailed(String),
}

/// A connected socket before the Noise handshake.
pub struct Dialled {
    pub ws: Ws,
    /// `None` on the hub's loopback entry (nothing to resume there).
    pub resume_token: Option<String>,
}

fn ws_config() -> WebSocketConfig {
    let mut cfg = WebSocketConfig::default();
    cfg.max_message_size = Some(MAX_ENVELOPE_BYTES);
    cfg.max_frame_size = Some(MAX_ENVELOPE_BYTES);
    cfg
}

/// Dials `url`, offering `resume` when redialling a session.
pub async fn dial(url: &str, resume: Option<&str>) -> Result<Dialled, DialError> {
    let mut req = url
        .into_client_request()
        .map_err(|e| DialError::Ws(Box::new(e)))?;
    if let Some(t) = resume {
        let v = HeaderValue::from_str(t).map_err(|_| DialError::Header)?;
        req.headers_mut().insert(HEADER_RESUME, v);
    }
    let fut = tokio_tungstenite::connect_async_with_config(req, Some(ws_config()), false);
    let (ws, resp) = match tokio::time::timeout(DIAL_TIMEOUT, fut).await {
        Err(_) => return Err(DialError::Timeout),
        Ok(Err(WsError::Http(r))) => return Err(DialError::Http(r.status().as_u16())),
        Ok(Err(e)) => return Err(DialError::Ws(Box::new(e))),
        Ok(Ok(x)) => x,
    };
    let resume_token = match resp.headers().get(HEADER_RESUME) {
        None => None,
        Some(v) => {
            let t = v.to_str().map_err(|_| DialError::Header)?;
            if !is_canonical_resume_token(t) {
                return Err(DialError::Header);
            }
            Some(t.to_owned())
        }
    };
    Ok(Dialled { ws, resume_token })
}

/// Noise NK initiator over a freshly dialled socket: message 1 out, message 2 in. Returns the
/// transport and the socket for [`PeerSocket::spawn`]. No timer of our own for message 2 (the
/// relay ends a late hub with 4408), but a silent socket still fails after [`READ_IDLE`].
pub async fn handshake(
    mut ws: Ws,
    channel_id: ChannelId,
    hub_static_pub: &[u8; NOISE_KEY_LEN],
) -> Result<(Ws, NoiseTransport), DialError> {
    let hs_err = |e: &dyn std::fmt::Display| DialError::Handshake(e.to_string());
    let mut hs = NoiseHandshake::new_initiator(hub_static_pub).map_err(|e| hs_err(&e))?;
    let m1 = hs.write_message(&[]).map_err(|e| hs_err(&e))?;
    let env1 = Envelope::new(EnvelopeKind::Handshake, channel_id, 0, m1).map_err(|e| hs_err(&e))?;
    let wire = env1.encode().map_err(|e| hs_err(&e))?;
    ws.send(Message::Binary(wire.into()))
        .await
        .map_err(|e| DialError::Ws(Box::new(e)))?;
    let m2 = loop {
        let next = tokio::time::timeout(READ_IDLE, ws.next())
            .await
            .map_err(|_| DialError::Timeout)?;
        match next {
            Some(Ok(Message::Binary(b))) => break b,
            Some(Ok(Message::Close(f))) => {
                return Err(DialError::Closed(f.map(|f| u16::from(f.code))));
            }
            None => return Err(DialError::Closed(None)),
            Some(Err(e)) => return Err(DialError::Ws(Box::new(e))),
            Some(Ok(Message::Text(_))) => return Err(hs_err(&"text frame during handshake")),
            Some(Ok(_)) => {}
        }
    };
    let env2 = Envelope::decode(&m2).map_err(|e| hs_err(&e))?;
    if env2.kind != EnvelopeKind::Handshake || env2.channel_id != channel_id {
        return Err(hs_err(&"unexpected handshake envelope"));
    }
    hs.read_message(&env2.payload).map_err(|e| hs_err(&e))?;
    let transport = hs.into_transport().map_err(|e| hs_err(&e))?;
    Ok((ws, transport))
}

/// The caller's side of one session's I/O task.
pub struct PeerSocket {
    out_tx: mpsc::Sender<Vec<u8>>,
    in_rx: mpsc::Receiver<Vec<u8>>,
    end: Arc<Mutex<Option<PeerEnd>>>,
    resumes: Arc<AtomicU32>,
    close_tx: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl PeerSocket {
    /// Starts the I/O task on a socket whose handshake is complete. `url` and `resume_token` are
    /// what a resume redials with; without a token a drop ends the session.
    pub fn spawn(ws: Ws, url: String, resume_token: Option<String>) -> Self {
        let (out_tx, out_rx) = mpsc::channel(QUEUE);
        let (in_tx, in_rx) = mpsc::channel(QUEUE);
        let (close_tx, close_rx) = oneshot::channel();
        let end = Arc::new(Mutex::new(None));
        let resumes = Arc::new(AtomicU32::new(0));
        let task = tokio::spawn(io_task(Io {
            ws,
            url,
            token: resume_token,
            out_rx,
            in_tx,
            close_rx,
            end: end.clone(),
            resumes: resumes.clone(),
        }));
        Self {
            out_tx,
            in_rx,
            end,
            resumes,
            close_tx: Some(close_tx),
            task: Some(task),
        }
    }

    /// Queues one envelope; `false` once the session has ended.
    pub async fn send(&self, envelope: Vec<u8>) -> bool {
        self.out_tx.send(envelope).await.is_ok()
    }

    /// Next envelope from the hub; `None` once the session has ended (see [`Self::ended`]).
    /// Cancel-safe.
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        self.in_rx.recv().await
    }

    /// Why the session ended, once it has.
    pub fn ended(&self) -> Option<PeerEnd> {
        self.end.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Successful resumes so far (each one may have lost frames both ways).
    pub fn resumes(&self) -> u32 {
        self.resumes.load(Ordering::Relaxed)
    }

    /// Closes the session (close frame, best effort) and waits up to `limit` for the task.
    pub async fn close(&mut self, limit: Duration) {
        if let Some(tx) = self.close_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            // Past the limit the task is aborted on drop; a stuck close must not hold up shutdown.
            let _ = tokio::time::timeout(limit, task).await;
        }
    }
}

impl Drop for PeerSocket {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

struct Io {
    ws: Ws,
    url: String,
    token: Option<String>,
    out_rx: mpsc::Receiver<Vec<u8>>,
    in_tx: mpsc::Sender<Vec<u8>>,
    close_rx: oneshot::Receiver<()>,
    end: Arc<Mutex<Option<PeerEnd>>>,
    resumes: Arc<AtomicU32>,
}

enum Pump {
    Local,
    Dropped(Option<u16>),
    /// The caller stopped draining inbound frames; resuming would not help.
    Stalled,
}

async fn io_task(mut io: Io) {
    let end = loop {
        match pump(&mut io).await {
            Pump::Local => {
                let _ = tokio::time::timeout(Duration::from_secs(2), io.ws.close(None)).await;
                break PeerEnd::Local;
            }
            Pump::Stalled => {
                let _ = tokio::time::timeout(Duration::from_secs(2), io.ws.close(None)).await;
                break PeerEnd::Dropped(None);
            }
            Pump::Dropped(code) => {
                let Some(token) = io.token.clone() else {
                    break PeerEnd::Dropped(code);
                };
                if on_close(code) != PeerAction::Resume {
                    break PeerEnd::Dropped(code);
                }
                match resume(&mut io, &token).await {
                    Ok(ws) => {
                        io.ws = ws;
                        io.resumes.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) => break e,
                }
            }
        }
    };
    *io.end.lock().unwrap_or_else(|p| p.into_inner()) = Some(end);
    // Dropping `in_tx` ends the caller's `recv`.
}

async fn pump(io: &mut Io) -> Pump {
    let mut ping = tokio::time::interval_at(Instant::now() + PING_EVERY, PING_EVERY);
    let mut heard = Instant::now();
    loop {
        // Not `biased`: a steady stream either way must not starve the other (or the pings).
        tokio::select! {
            _ = &mut io.close_rx => return Pump::Local,
            out = io.out_rx.recv() => {
                let Some(bytes) = out else { return Pump::Local };
                match tokio::time::timeout(WRITE_TIMEOUT, io.ws.send(Message::Binary(bytes.into()))).await {
                    Ok(Ok(())) => {}
                    _ => return Pump::Dropped(None),
                }
            }
            msg = tokio::time::timeout_at(heard + READ_IDLE, io.ws.next()) => {
                let Ok(msg) = msg else { return Pump::Dropped(None) };
                match msg {
                    Some(Ok(Message::Binary(b))) => {
                        // Time spent waiting on the caller is not socket silence.
                        match deliver(io, b.to_vec()).await {
                            Some(p) => return p,
                            None => heard = Instant::now(),
                        }
                    }
                    Some(Ok(Message::Close(f))) => return Pump::Dropped(f.map(|f| u16::from(f.code))),
                    Some(Ok(Message::Text(_))) => {
                        // Text on a binary-only socket is a protocol bug; treat as a drop with 1003.
                        return Pump::Dropped(Some(super::close::UNSUPPORTED));
                    }
                    Some(Ok(_)) => heard = Instant::now(),
                    None | Some(Err(_)) => return Pump::Dropped(None),
                }
            }
            _ = ping.tick() => {
                if tokio::time::timeout(WRITE_TIMEOUT, io.ws.send(Message::Ping(Vec::new().into()))).await.is_err() {
                    return Pump::Dropped(None);
                }
            }
        }
    }
}

/// Hands one inbound envelope to the caller; `Some` ends the pump (closed, gone, or stalled).
async fn deliver(io: &mut Io, bytes: Vec<u8>) -> Option<Pump> {
    tokio::select! {
        biased;
        _ = &mut io.close_rx => Some(Pump::Local),
        r = tokio::time::timeout(DELIVER_TIMEOUT, io.in_tx.send(bytes)) => match r {
            Ok(Ok(())) => None,
            Ok(Err(_)) => Some(Pump::Local),
            Err(_) => Some(Pump::Stalled),
        },
    }
}

async fn resume(io: &mut Io, token: &str) -> Result<Ws, PeerEnd> {
    let deadline = Instant::now() + RESUME_GRACE;
    let mut attempt = 0u32;
    let mut floor = Duration::ZERO;
    loop {
        let wait = if attempt == 0 {
            Duration::ZERO
        } else {
            backoff(attempt, floor, jitter())
        };
        if Instant::now() + wait > deadline {
            return Err(PeerEnd::ResumeFailed("past the resume grace".into()));
        }
        tokio::select! {
            biased;
            _ = &mut io.close_rx => return Err(PeerEnd::Local),
            () = tokio::time::sleep(wait) => {}
        }
        attempt += 1;
        match dial(&io.url, Some(token)).await {
            Ok(d) => return Ok(d.ws),
            Err(DialError::Http(s)) => match on_http(s) {
                (PeerAction::Resume, f) => floor = f,
                _ => return Err(PeerEnd::ResumeFailed(format!("HTTP {s}"))),
            },
            Err(_) => floor = Duration::ZERO,
        }
    }
}

/// Jitter in `0.0..1.0` from the OS RNG (falls back to 0.5).
pub fn jitter() -> f64 {
    let mut b = [0u8; 4];
    if getrandom::fill(&mut b).is_err() {
        return 0.5;
    }
    f64::from(u32::from_le_bytes(b)) / f64::from(u32::MAX)
}

#[cfg(all(test, feature = "peer-ws"))]
mod tests {
    use super::*;

    /// A caller that stops reading must end the session (A1): the I/O task may not sit forever on a
    /// full inbound queue while the caller sits on a full outbound one.
    #[tokio::test]
    async fn a_caller_that_stops_reading_ends_the_session() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            for _ in 0..(QUEUE + 8) {
                if ws.send(Message::Binary(vec![1u8; 8].into())).await.is_err() {
                    return;
                }
            }
            // Keep the socket open; only the stalled caller may end the session.
            while ws.next().await.is_some() {}
        });
        let url = format!("ws://{addr}/");
        let d = dial(&url, None).await.unwrap();
        let sock = PeerSocket::spawn(d.ws, url, Some("unused".into()));
        let deadline = Instant::now() + Duration::from_secs(10);
        while sock.ended().is_none() {
            assert!(Instant::now() < deadline, "stalled session never ended");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(sock.ended(), Some(PeerEnd::Dropped(None)));
        assert_eq!(sock.resumes(), 0, "a stalled caller is not resumed");
        server.abort();
    }
}
