//! Fake hub and fake peers speaking the relay contract over real loopback sockets.
#![allow(dead_code, unreachable_pub)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use ut_protocol::api::types::HubId;
use ut_protocol::frame::{ChannelId, Envelope, EnvelopeKind, SecureChannel};
use ut_protocol::noise::{NoiseHandshake, StaticKeypair};
use ut_protocol::relay_deploy::link::{self, LinkFrame, LinkTag, MAX_LINK_FRAME_BYTES, SendWindow};
use ut_protocol::relay_deploy::{
    HEADER_HUB_ID, HEADER_LINK_VERSION, HEADER_REAL_IP, HEADER_RESUME, HUB_PATH, derive_hub_id,
    peer_path, relay_token_digest,
};
use ut_relay::{HubEntry, Limits, RelayConfig, RelayHandle, RelayServer};

pub type Ws = WebSocketStream<TcpStream>;

pub const WAIT: Duration = Duration::from_secs(5);

/// Generous limits so tests only hit the one they exercise.
pub fn test_limits() -> Limits {
    Limits {
        conn_per_min: 10_000,
        ..Limits::default()
    }
}

pub struct FakeHub {
    pub kp: StaticKeypair,
    pub id: HubId,
    pub token: String,
}

impl FakeHub {
    pub fn new(token: &str) -> Self {
        let kp = StaticKeypair::generate().expect("keygen");
        let id = derive_hub_id(kp.public_key());
        Self {
            kp,
            id,
            token: token.to_owned(),
        }
    }

    pub fn entry(&self) -> HubEntry {
        HubEntry {
            hub_id: self.id.clone(),
            token_sha256: relay_token_digest(&self.token),
        }
    }
}

pub async fn start_relay(hubs: &[&FakeHub], limits: Limits) -> RelayHandle {
    let config = RelayConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        trust_proxy: true,
        hubs: hubs.iter().map(|h| h.entry()).collect(),
        limits,
    };
    RelayServer::bind(config).await.expect("bind").spawn()
}

fn ws_config() -> WebSocketConfig {
    let mut cfg = WebSocketConfig::default();
    cfg.max_message_size = Some(MAX_LINK_FRAME_BYTES);
    cfg.max_frame_size = Some(MAX_LINK_FRAME_BYTES);
    cfg
}

/// Registers `hub` on the relay at `addr` (pass a tap proxy address to capture traffic).
pub async fn connect_hub(addr: SocketAddr, hub_id: &str, token: &str) -> Result<Ws, WsError> {
    connect_hub_from(addr, hub_id, token, None).await
}

/// TCP connection with an optional small receive buffer, so a test reader that reads slowly
/// really backs the relay up instead of parking megabytes in the kernel.
pub async fn tcp_connect(addr: SocketAddr, rcvbuf: Option<u32>) -> TcpStream {
    let sock = TcpSocket::new_v4().expect("socket");
    if let Some(n) = rcvbuf {
        sock.set_recv_buffer_size(n).expect("rcvbuf");
    }
    let tcp = sock.connect(addr).await.expect("tcp");
    tcp.set_nodelay(true).expect("nodelay");
    tcp
}

/// Like [`connect_hub`], claiming to come from `real_ip` through a loopback proxy.
pub async fn connect_hub_from(
    addr: SocketAddr,
    hub_id: &str,
    token: &str,
    real_ip: Option<&str>,
) -> Result<Ws, WsError> {
    connect_hub_with(addr, hub_id, token, real_ip, None).await
}

/// [`connect_hub`] with every knob.
pub async fn connect_hub_with(
    addr: SocketAddr,
    hub_id: &str,
    token: &str,
    real_ip: Option<&str>,
    rcvbuf: Option<u32>,
) -> Result<Ws, WsError> {
    let mut req = format!("ws://{addr}{HUB_PATH}")
        .into_client_request()
        .expect("request");
    req.headers_mut()
        .insert(HEADER_HUB_ID, HeaderValue::from_str(hub_id).expect("hdr"));
    req.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).expect("hdr"),
    );
    if let Some(ip) = real_ip {
        req.headers_mut()
            .insert(HEADER_REAL_IP, HeaderValue::from_str(ip).expect("hdr"));
    }
    let tcp = tcp_connect(addr, rcvbuf).await;
    let (ws, _) = tokio_tungstenite::client_async_with_config(req, tcp, Some(ws_config())).await?;
    Ok(ws)
}

/// Registers with `x-ut-link-version: <asked>` (if any); returns the version the `101` answered.
pub async fn connect_hub_versioned(
    addr: SocketAddr,
    hub_id: &str,
    token: &str,
    asked: Option<&str>,
) -> Result<(Ws, Option<String>), WsError> {
    let mut req = format!("ws://{addr}{HUB_PATH}")
        .into_client_request()
        .expect("request");
    req.headers_mut()
        .insert(HEADER_HUB_ID, HeaderValue::from_str(hub_id).expect("hdr"));
    req.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).expect("hdr"),
    );
    if let Some(v) = asked {
        req.headers_mut()
            .insert(HEADER_LINK_VERSION, HeaderValue::from_str(v).expect("hdr"));
    }
    let tcp = tcp_connect(addr, None).await;
    let (ws, resp) =
        tokio_tungstenite::client_async_with_config(req, tcp, Some(ws_config())).await?;
    let answered = resp
        .headers()
        .get(HEADER_LINK_VERSION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    Ok((ws, answered))
}

/// Opens (or resumes) a peer session; returns the socket and the resume token the relay issued.
pub async fn connect_peer(
    addr: SocketAddr,
    hub_id: &HubId,
    cid: ChannelId,
    resume: Option<&str>,
) -> Result<(Ws, String), WsError> {
    connect_peer_with(addr, hub_id, cid, resume, None, None).await
}

/// [`connect_peer`] with every knob: `real_ip` as set by a loopback proxy, a small `rcvbuf`.
pub async fn connect_peer_with(
    addr: SocketAddr,
    hub_id: &HubId,
    cid: ChannelId,
    resume: Option<&str>,
    real_ip: Option<&str>,
    rcvbuf: Option<u32>,
) -> Result<(Ws, String), WsError> {
    let mut req = format!("ws://{addr}{}", peer_path(hub_id, cid))
        .into_client_request()
        .expect("request");
    if let Some(t) = resume {
        req.headers_mut()
            .insert(HEADER_RESUME, HeaderValue::from_str(t).expect("hdr"));
    }
    if let Some(ip) = real_ip {
        req.headers_mut()
            .insert(HEADER_REAL_IP, HeaderValue::from_str(ip).expect("hdr"));
    }
    let tcp = tcp_connect(addr, rcvbuf).await;
    let (ws, resp) =
        tokio_tungstenite::client_async_with_config(req, tcp, Some(ws_config())).await?;
    let token = resp
        .headers()
        .get(HEADER_RESUME)
        .and_then(|v| v.to_str().ok())
        .expect("resume token header")
        .to_owned();
    Ok((ws, token))
}

pub enum Got {
    Binary(Vec<u8>),
    Closed(Option<u16>),
}

pub async fn next_msg(ws: &mut Ws) -> Got {
    loop {
        let msg = tokio::time::timeout(WAIT, ws.next())
            .await
            .expect("socket activity in time");
        match msg {
            Some(Ok(Message::Binary(b))) => return Got::Binary(b.to_vec()),
            Some(Ok(Message::Close(f))) => return Got::Closed(f.map(|f| u16::from(f.code))),
            None | Some(Err(_)) => return Got::Closed(None),
            Some(Ok(_)) => {}
        }
    }
}

/// Next link frame on a hub socket as `(tag, channel, body)`, including `Credit` and `Synced`.
pub async fn hub_next_raw(ws: &mut Ws) -> (LinkTag, ChannelId, Vec<u8>) {
    match next_msg(ws).await {
        Got::Binary(b) => {
            let f = LinkFrame::parse(&b).expect("valid link frame");
            (f.tag, f.channel_id, f.body.to_vec())
        }
        Got::Closed(code) => panic!("hub link closed unexpectedly: {code:?}"),
    }
}

/// Next session frame on a hub socket; skips `Credit` and `Synced` (the fake hub sends well
/// within the window unless a test tracks credit itself with [`hub_next_raw`]).
pub async fn hub_next(ws: &mut Ws) -> (LinkTag, ChannelId, Vec<u8>) {
    loop {
        let f = hub_next_raw(ws).await;
        if !matches!(f.0, LinkTag::Credit | LinkTag::Synced) {
            return f;
        }
    }
}

/// Sends one link frame as-is.
pub async fn hub_send_raw(ws: &mut Ws, frame: Vec<u8>) {
    ws.send(Message::Binary(frame.into()))
        .await
        .expect("hub send");
}

pub async fn hub_expect(ws: &mut Ws, tag: LinkTag, cid: ChannelId) -> Vec<u8> {
    let (t, c, body) = hub_next(ws).await;
    assert_eq!((t, c), (tag, cid), "unexpected link frame");
    body
}

pub async fn hub_send_env(ws: &mut Ws, env: &Envelope) {
    let wire = env.encode().expect("encode");
    let frame = link::encode(LinkTag::Data, env.channel_id, &wire).expect("link frame");
    ws.send(Message::Binary(frame.into()))
        .await
        .expect("hub send");
}

pub async fn hub_send_close(ws: &mut Ws, cid: ChannelId, code: u16, reason: &str) {
    let frame = link::encode_close(cid, code, reason);
    ws.send(Message::Binary(frame.into()))
        .await
        .expect("hub send");
}

pub async fn peer_send_env(ws: &mut Ws, env: &Envelope) {
    let wire = env.encode().expect("encode");
    ws.send(Message::Binary(wire.into()))
        .await
        .expect("peer send");
}

pub async fn peer_recv_env(ws: &mut Ws) -> Envelope {
    match next_msg(ws).await {
        Got::Binary(b) => Envelope::decode(&b).expect("envelope"),
        Got::Closed(code) => panic!("peer closed unexpectedly: {code:?}"),
    }
}

pub async fn expect_peer_closed(ws: &mut Ws) -> Option<u16> {
    loop {
        match next_msg(ws).await {
            Got::Closed(code) => return code,
            Got::Binary(_) => {}
        }
    }
}

/// Noise NK handshake for a session the hub just saw `Open` for. Returns `(peer, hub)` channels.
pub async fn handshake(
    hub_ws: &mut Ws,
    kp: &StaticKeypair,
    peer_ws: &mut Ws,
    cid: ChannelId,
) -> (SecureChannel, SecureChannel) {
    hub_expect(hub_ws, LinkTag::Open, cid).await;
    let mut ini = NoiseHandshake::new_initiator(kp.public_key()).expect("initiator");
    let mut resp = NoiseHandshake::new_responder(kp).expect("responder");

    let m1 = ini.write_message(b"hello-from-peer").expect("m1");
    peer_send_env(
        peer_ws,
        &Envelope::new(EnvelopeKind::Handshake, cid, 0, m1).expect("e1"),
    )
    .await;
    let body = hub_expect(hub_ws, LinkTag::Data, cid).await;
    let e1 = Envelope::decode(&body).expect("e1 decode");
    assert_eq!(
        resp.read_message(&e1.payload).expect("read m1"),
        b"hello-from-peer"
    );

    let m2 = resp.write_message(b"hello-from-hub").expect("m2");
    hub_send_env(
        hub_ws,
        &Envelope::new(EnvelopeKind::Handshake, cid, 1, m2).expect("e2"),
    )
    .await;
    let e2 = peer_recv_env(peer_ws).await;
    assert_eq!(
        ini.read_message(&e2.payload).expect("read m2"),
        b"hello-from-hub"
    );

    (
        SecureChannel::new(cid, ini.into_transport().expect("ini transport")),
        SecureChannel::new(cid, resp.into_transport().expect("resp transport")),
    )
}

pub async fn peer_send_msg(ws: &mut Ws, chan: &mut SecureChannel, plaintext: &[u8]) {
    for env in chan.seal_message(plaintext).expect("seal") {
        peer_send_env(ws, &env).await;
    }
}

pub async fn peer_recv_msg(ws: &mut Ws, chan: &mut SecureChannel) -> Vec<u8> {
    loop {
        let env = peer_recv_env(ws).await;
        if let Some(m) = chan.open_envelope(&env).expect("open") {
            return m;
        }
    }
}

pub async fn hub_send_msg(ws: &mut Ws, chan: &mut SecureChannel, plaintext: &[u8]) {
    for env in chan.seal_message(plaintext).expect("seal") {
        hub_send_env(ws, &env).await;
    }
}

pub async fn hub_recv_msg(ws: &mut Ws, chan: &mut SecureChannel) -> Vec<u8> {
    let cid = chan.channel_id();
    loop {
        let body = hub_expect(ws, LinkTag::Data, cid).await;
        let env = Envelope::decode(&body).expect("envelope");
        if let Some(m) = chan.open_envelope(&env).expect("open") {
            return m;
        }
    }
}

/// TCP proxy that records every byte in both directions, standing in for a packet capture.
pub async fn tap_proxy(target: SocketAddr) -> (SocketAddr, Arc<Mutex<Vec<u8>>>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind tap");
    let addr = listener.local_addr().expect("tap addr");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let cap = Arc::clone(&captured);
    tokio::spawn(async move {
        while let Ok((inbound, _)) = listener.accept().await {
            let outbound = TcpStream::connect(target).await.expect("tap connect");
            let (ri, wi) = inbound.into_split();
            let (ro, wo) = outbound.into_split();
            tokio::spawn(pump(ri, wo, Arc::clone(&cap)));
            tokio::spawn(pump(ro, wi, Arc::clone(&cap)));
        }
    });
    (addr, captured)
}

async fn pump(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    cap: Arc<Mutex<Vec<u8>>>,
) {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        cap.lock().expect("cap").extend_from_slice(&buf[..n]);
        if to.write_all(&buf[..n]).await.is_err() {
            break;
        }
    }
    let _ = to.shutdown().await;
}

pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Body of a `Credit` frame.
pub fn credit_of(body: &[u8]) -> u32 {
    u32::from_be_bytes(body.try_into().expect("credit body"))
}

/// Next non-`Credit` frame for the hub, folding `Credit` for `cid` into `window`.
pub async fn hub_next_tracked(
    ws: &mut Ws,
    cid: ChannelId,
    window: &mut SendWindow,
) -> (LinkTag, ChannelId, Vec<u8>) {
    loop {
        let (tag, c, body) = hub_next_raw(ws).await;
        match tag {
            LinkTag::Credit if c == cid => window.grant(credit_of(&body)),
            LinkTag::Credit | LinkTag::Synced => {}
            _ => return (tag, c, body),
        }
    }
}

/// Noise handshake that keeps the hub's credit books.
pub async fn tracked_handshake(
    hub_ws: &mut Ws,
    kp: &StaticKeypair,
    peer_ws: &mut Ws,
    cid: ChannelId,
) -> (SecureChannel, SecureChannel, SendWindow) {
    let mut window = SendWindow::default();
    let (tag, c, _) = hub_next_tracked(hub_ws, cid, &mut window).await;
    assert_eq!((tag, c), (LinkTag::Open, cid));
    let mut ini = NoiseHandshake::new_initiator(kp.public_key()).expect("ini");
    let mut resp = NoiseHandshake::new_responder(kp).expect("resp");
    let m1 = ini.write_message(b"m1").expect("m1");
    peer_send_env(
        peer_ws,
        &Envelope::new(EnvelopeKind::Handshake, cid, 0, m1).expect("e1"),
    )
    .await;
    let (tag, _, body) = hub_next_tracked(hub_ws, cid, &mut window).await;
    assert_eq!(tag, LinkTag::Data);
    resp.read_message(&Envelope::decode(&body).expect("e1").payload)
        .expect("read m1");
    let m2 = resp.write_message(b"m2").expect("m2");
    assert!(window.take(), "credit granted with Open");
    hub_send_env(
        hub_ws,
        &Envelope::new(EnvelopeKind::Handshake, cid, 1, m2).expect("e2"),
    )
    .await;
    let e2 = peer_recv_env(peer_ws).await;
    ini.read_message(&e2.payload).expect("read m2");
    (
        SecureChannel::new(cid, ini.into_transport().expect("ini t")),
        SecureChannel::new(cid, resp.into_transport().expect("resp t")),
        window,
    )
}
