//! One Noise NK session, whatever carried it (loopback socket or a relay channel).
//!
//! ```text
//! Noise m1 → m2 ─► Hello → Challenge ─► [Pair → PairResult]* ─► Auth ─┬─► client: Welcome, queries, writes, events
//!                                                                   └─► node: handed to NodeEntry
//! ```
//!
//! The transport gives raw envelope bytes in and takes envelope bytes out; this module owns the
//! `SecureChannel`, so encryption, replay checks and reassembly happen in exactly one place.

use std::collections::HashSet;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde::Serialize;
use tokio::sync::{broadcast, mpsc};
use tokio::time::{Instant, timeout_at};
use ut_protocol::api::stream::{Beat, Snapshot};
use ut_protocol::api::types::{
    AuthChallenge, AuthProof, ChannelHello, ClientOpId, DeviceId, DeviceRole, HandshakeRefusal,
    PairRequest, RefusalReason, Seq,
};
use ut_protocol::api::{ClientFrame, HubFrame, Welcome};
use ut_protocol::frame::{Envelope, EnvelopeKind, SecureChannel};
use ut_protocol::node::{NodeFrame, NodeHello};
use ut_protocol::noise::NoiseHandshake;

use super::devices::{AuthCheck, check_auth, note_auth, pair, random_bytes};
use super::link::close;
use super::{Api, NodeConn, WriteCtx, query, stream, views, write};
use crate::store::StoreError;

/// From the first byte to `Auth` done.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// Frames queued between the session and a node entry.
const NODE_QUEUE: usize = 256;

/// What a transport sends out for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Out {
    Data(Vec<u8>),
    Close(u16, &'static str),
}

/// The transport side of one session.
pub(crate) struct Wire {
    pub inbound: mpsc::Receiver<Vec<u8>>,
    pub outbound: mpsc::Sender<Out>,
    /// The relay link says frames in either direction may have been lost (`Resumed`, re-registration).
    /// `None` for transports that can't lose frames behind the session's back (loopback).
    pub resync: Option<mpsc::Receiver<()>>,
}

/// Longest `client_op_id` accepted; longer is refused, never truncated (truncating merges distinct ids).
const MAX_CLIENT_OP_ID: usize = 128;

/// Next resync notice; pending forever when the transport has none. A closed channel disarms it.
async fn next_resync(r: &mut Option<mpsc::Receiver<()>>) {
    match r {
        Some(rx) => {
            if rx.recv().await.is_none() {
                *r = None;
                std::future::pending::<()>().await;
            }
        }
        None => std::future::pending::<()>().await,
    }
}

/// `true` = the session must end because its device was removed. A lagged receiver may have missed the
/// kick, so it asks the database.
pub(super) async fn kicked(
    api: &Api,
    device: &DeviceId,
    k: Result<DeviceId, broadcast::error::RecvError>,
) -> bool {
    match k {
        Ok(k) => &k == device,
        Err(broadcast::error::RecvError::Lagged(_)) => !api.device_active(device).await,
        Err(broadcast::error::RecvError::Closed) => false,
    }
}

enum Hello {
    Client(ChannelHello),
    Node(Box<NodeHello>),
}

impl Hello {
    fn channel(&self) -> &ChannelHello {
        match self {
            Self::Client(h) => h,
            Self::Node(h) => &h.hello,
        }
    }
}

struct Conn {
    chan: SecureChannel,
    wire: Wire,
}

impl Conn {
    async fn send(&mut self, frame: &impl Serialize) -> bool {
        let Ok(bytes) = serde_json::to_vec(frame) else {
            return false;
        };
        let Ok(envs) = self.chan.seal_message(&bytes) else {
            return false;
        };
        for env in envs {
            let Ok(raw) = env.encode() else {
                return false;
            };
            if self.wire.outbound.send(Out::Data(raw)).await.is_err() {
                return false;
            }
        }
        true
    }

    async fn close(&self, code: u16, reason: &'static str) {
        let _ = self.wire.outbound.send(Out::Close(code, reason)).await;
    }

    /// One inbound envelope → `Ok(Some(plaintext))` when a message completes, `Ok(None)` mid-fragment,
    /// `Err` on a bad envelope (the session ends: tampering, replay or garbage).
    fn open(&mut self, raw: &[u8]) -> Result<Option<Vec<u8>>, ()> {
        let env = Envelope::decode(raw).map_err(|_| ())?;
        self.chan.open_envelope(&env).map_err(|_| ())
    }
}

/// Runs a session to the end.
pub(crate) async fn run(api: Api, mut wire: Wire) {
    // Subscribe before the signature check reads `devices`: a removal committed before this point is
    // seen by the check, one committed after it sends a kick this receiver gets.
    let kicks = api.subscribe_kicks();
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let Some(chan) = noise(&api, &mut wire, deadline).await else {
        let _ = wire
            .outbound
            .send(Out::Close(close::PROTOCOL, "handshake"))
            .await;
        return;
    };
    let mut conn = Conn { chan, wire };
    let Some((hello, device, role)) = authenticate(&api, &mut conn, deadline).await else {
        return;
    };
    match (role, hello) {
        (DeviceRole::Client, hello) => {
            // 12 §4.4: record desktop/android client version on auth and close satisfied
            // "还没装上" deliveries automatically.
            let version = hello.channel().version.clone();
            let dev_id = device.0.clone();
            if let Err(e) = api
                .store()
                .write(move |tx| {
                    crate::deliveries::record_version_and_settle_in_tx(tx, &dev_id, &version)
                        .map(|_| ())
                        .map_err(StoreError::from)
                })
                .await
            {
                tracing::warn!(device = %device, error = %e, "failed to record client version report");
            }
            let session_id = api.next_session_id();
            client(api.clone(), conn, device.clone(), session_id, kicks).await;
            // Half-done uploads belong to this session only (a relay resume keeps the session,
            // while a lingering old connection exiting must never wipe a newer session's upload).
            crate::node::blob_in::forget_session(api.blob_spools(), &device, session_id);
        }
        (DeviceRole::Node, Hello::Node(hello)) => node(api, conn, device, *hello, kicks).await,
        (DeviceRole::Node, Hello::Client(_)) => {
            refuse(
                &mut conn,
                RefusalReason::AuthFailed,
                "a node must send a node hello",
            )
            .await;
        }
    }
}

async fn noise(api: &Api, wire: &mut Wire, deadline: Instant) -> Option<SecureChannel> {
    let raw = timeout_at(deadline, wire.inbound.recv()).await.ok()??;
    let env = Envelope::decode(&raw).ok()?;
    if env.kind != EnvelopeKind::Handshake || env.seq != 0 {
        return None;
    }
    let mut hs = NoiseHandshake::new_responder(api.keys().keypair()).ok()?;
    hs.read_message(&env.payload).ok()?;
    let m2 = hs.write_message(&[]).ok()?;
    let reply = Envelope::new(EnvelopeKind::Handshake, env.channel_id, 1, m2)
        .ok()?
        .encode()
        .ok()?;
    wire.outbound.send(Out::Data(reply)).await.ok()?;
    Some(SecureChannel::new(
        env.channel_id,
        hs.into_transport().ok()?,
    ))
}

async fn refuse(conn: &mut Conn, reason: RefusalReason, message: &str) {
    conn.send(&HubFrame::Refused(HandshakeRefusal {
        reason,
        message: message.into(),
    }))
    .await;
    conn.close(close::AUTH, "refused").await;
}

/// Next complete plaintext frame as JSON; `None` = transport gone, deadline passed, or bad envelope.
async fn next_json(conn: &mut Conn, deadline: Option<Instant>) -> Option<serde_json::Value> {
    loop {
        let raw = match deadline {
            Some(d) => timeout_at(d, conn.wire.inbound.recv()).await.ok()??,
            None => conn.wire.inbound.recv().await?,
        };
        match conn.open(&raw) {
            Ok(Some(plain)) => match serde_json::from_slice(&plain) {
                Ok(v) => return Some(v),
                Err(_) => {
                    tracing::debug!("dropping non-JSON frame");
                }
            },
            Ok(None) => {}
            Err(()) => {
                conn.close(close::PROTOCOL, "bad_envelope").await;
                return None;
            }
        }
    }
}

fn tag(v: &serde_json::Value) -> &str {
    v.get("t").and_then(|t| t.as_str()).unwrap_or("")
}

async fn authenticate(
    api: &Api,
    conn: &mut Conn,
    deadline: Instant,
) -> Option<(Hello, DeviceId, DeviceRole)> {
    let mut hello: Option<Hello> = None;
    let mut nonce: Option<[u8; 32]> = None;
    loop {
        let v = next_json(conn, Some(deadline)).await?;
        match tag(&v) {
            "hello" => {
                // A node hello is a channel hello plus `platform` / `agents`.
                let h = if v.get("platform").is_some() && v.get("agents").is_some() {
                    Hello::Node(Box::new(serde_json::from_value(v).ok()?))
                } else {
                    Hello::Client(serde_json::from_value(v).ok()?)
                };
                let ch = h.channel();
                if ch.protocol != ut_protocol::PROTOCOL_VERSION {
                    refuse(
                        conn,
                        RefusalReason::UpgradeRequired {
                            min_protocol: ut_protocol::PROTOCOL_VERSION,
                            min_version: None,
                        },
                        "protocol version not supported",
                    )
                    .await;
                    return None;
                }
                if let Some(expect) = &ch.expect_hub
                    && expect != api.keys().hub_id()
                {
                    // G5: tell the device which hub this is; it must never silently switch.
                    refuse(
                        conn,
                        RefusalReason::WrongHub {
                            hub_id: api.keys().hub_id().clone(),
                        },
                        "this is not the hub you paired with",
                    )
                    .await;
                    return None;
                }
                let n = random_bytes::<32>();
                nonce = Some(n);
                hello = Some(h);
                if !conn
                    .send(&HubFrame::Challenge(AuthChallenge {
                        hub_id: api.keys().hub_id().clone(),
                        nonce: B64.encode(n),
                    }))
                    .await
                {
                    return None;
                }
            }
            "pair" => {
                // Same shape from clients and nodes (`{"t":"pair", ...PairRequest}`).
                let Ok(req) = serde_json::from_value::<PairRequest>(v) else {
                    continue;
                };
                let hub = api.keys().hub_id().clone();
                let res = api
                    .store()
                    .write(move |tx| pair(tx, &req, &hub).map_err(StoreError::from))
                    .await;
                let result = match res {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::warn!(error = %e, "pairing failed");
                        ut_protocol::api::types::PairResult::Rejected {
                            reason: "internal error".into(),
                        }
                    }
                };
                if !conn.send(&HubFrame::PairResult(result)).await {
                    return None;
                }
            }
            "auth" => {
                let (Some(n), Some(h)) = (nonce, hello.take()) else {
                    refuse(conn, RefusalReason::AuthFailed, "send hello first").await;
                    return None;
                };
                let Ok(proof) = serde_json::from_value::<AuthProof>(v) else {
                    refuse(conn, RefusalReason::AuthFailed, "malformed auth").await;
                    return None;
                };
                let hh = *conn.chan.handshake_hash();
                let hub = api.keys().hub_id().clone();
                let p = proof.clone();
                let check = api
                    .store()
                    .read(move |c| check_auth(c, &p, &hh, &hub, &n).map_err(StoreError::from))
                    .await;
                // Only known devices get a row, failures at most once a minute each: nothing an
                // unauthenticated peer sends can grow the database.
                let note = match &check {
                    Ok(AuthCheck::Ok { .. }) => Some(true),
                    Ok(AuthCheck::Failed) if api.auth_failures().allow(&proof.device_id.0) => {
                        Some(false)
                    }
                    _ => None,
                };
                if let Some(ok) = note {
                    let dev = proof.device_id.clone();
                    if let Err(e) = api
                        .store()
                        .write(move |tx| note_auth(tx, &dev, ok).map_err(StoreError::from))
                        .await
                    {
                        tracing::warn!(error = %e, "recording auth failed");
                    }
                }
                return match check {
                    Ok(AuthCheck::Ok { device, role }) => Some((h, device, role)),
                    Ok(AuthCheck::Revoked) => {
                        refuse(
                            conn,
                            RefusalReason::DeviceRevoked,
                            "this device was removed; pair again",
                        )
                        .await;
                        None
                    }
                    _ => {
                        refuse(
                            conn,
                            RefusalReason::AuthFailed,
                            "signature or device not recognized",
                        )
                        .await;
                        None
                    }
                };
            }
            other => tracing::debug!(tag = other, "ignoring frame before auth"),
        }
    }
}

async fn surface(api: &Api, device: &DeviceId) -> String {
    let d = device.0.clone();
    let platform: Option<String> = api
        .store()
        .read(move |c| {
            c.query_row("SELECT platform FROM devices WHERE id = ?1", [&d], |r| {
                r.get(0)
            })
            .map_err(StoreError::from)
        })
        .await
        .ok();
    match platform.as_deref() {
        Some("android") => "android".into(),
        _ => "desktop".into(),
    }
}

async fn client(
    api: Api,
    mut conn: Conn,
    device: DeviceId,
    session_id: u64,
    mut kicks: broadcast::Receiver<DeviceId>,
) {
    if !conn
        .send(&HubFrame::Welcome(Welcome {
            hub: api.info().clone(),
            device_id: device.clone(),
            role: DeviceRole::Client,
        }))
        .await
    {
        return;
    }
    let surface = surface(&api, &device).await;
    let mut seq_rx = api.store().subscribe_seq();
    let mut deltas = api.subscribe_deltas();
    let mut beat = tokio::time::interval_at(Instant::now() + api.opts().beat, api.opts().beat);
    // Cursor: newest seq this connection has been sent (None until it subscribes).
    let mut cursor: Option<Seq> = None;
    // Subscribed clients receive live `Delta`s by default unless they explicitly collapse an item.
    let mut collapsed: HashSet<String> = HashSet::new();

    loop {
        tokio::select! {
            raw = conn.wire.inbound.recv() => {
                let Some(raw) = raw else { return };
                let plain = match conn.open(&raw) {
                    Ok(Some(p)) => p,
                    Ok(None) => continue,
                    Err(()) => {
                        conn.close(close::PROTOCOL, "bad_envelope").await;
                        return;
                    }
                };
                let frame = match serde_json::from_slice::<ClientFrame>(&plain) {
                    Ok(f) => f,
                    Err(e) => {
                        // Readers tolerate new variants; so do we (log, skip).
                        tracing::debug!(error = %e, "skipping unknown client frame");
                        continue;
                    }
                };
                let ok = match frame {
                    ClientFrame::Query { id, query: q } => {
                        let reply = query::query(&api, q).await;
                        conn.send(&HubFrame::Reply { id, reply: Box::new(reply) }).await
                    }
                    ClientFrame::Write { id, client_op_id, command } => {
                        let reply = if client_op_id.0.is_empty()
                            || client_op_id.0.chars().count() > MAX_CLIENT_OP_ID
                        {
                            ut_protocol::api::Reply::Error(super::api_error(
                                ut_protocol::api::ErrorCode::BadRequest,
                                format!("client_op_id must be 1..={MAX_CLIENT_OP_ID} characters"),
                            ))
                        } else {
                            let ctx = WriteCtx {
                                device: device.clone(),
                                client_op_id: ClientOpId(client_op_id.0),
                                surface: surface.clone(),
                            };
                            write::write(&api, ctx, session_id, command).await
                        };
                        conn.send(&HubFrame::Reply { id, reply: Box::new(reply) }).await
                    }
                    ClientFrame::Subscribe { after } => {
                        match subscribe(&api, &mut conn, after).await {
                            Ok(c) => { cursor = c; true }
                            Err(()) => false,
                        }
                    }
                    ClientFrame::Expand { item, expanded: on } => {
                        if on { collapsed.remove(&item.0); } else { collapsed.insert(item.0); }
                        true
                    }
                    ClientFrame::Hello(_) | ClientFrame::Auth(_) | ClientFrame::Pair(_) => true,
                };
                if !ok { return; }
            }
            changed = seq_rx.changed() => {
                if changed.is_err() { return; }
                if let Some(c) = cursor {
                    match pump(&api, &mut conn, c).await {
                        Some(c) => cursor = Some(c),
                        None => return,
                    }
                }
            }
            d = deltas.recv() => {
                match d {
                    Ok(d) if cursor.is_some() && !collapsed.contains(&d.item.0) => {
                        // Ensure the initial durable `Item` upsert hits the wire before chunk 1's Delta.
                        if let Some(c) = cursor {
                            match pump(&api, &mut conn, c).await {
                                Some(next) => cursor = Some(next),
                                None => return,
                            }
                        }
                        if !conn.send(&HubFrame::Delta(d)).await { return; }
                    }
                    // A lagging receiver loses increments; the client heals from the next snapshot.
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
            k = kicks.recv() => {
                if kicked(&api, &device, k).await {
                    conn.close(close::AUTH, "device_removed").await;
                    return;
                }
            }
            () = next_resync(&mut conn.wire.resync) => {
                // Events or replies may have been lost on the relay: a Beat with our seq right away. A
                // client whose cursor is behind it subscribes again from that cursor and re-sends what
                // it has no reply for (relay contract, *Loss and reconciliation*).
                let seq = cursor.unwrap_or_else(|| api.store().current_seq());
                let waiting = api
                    .store()
                    .read(|c| views::waiting(c).map(|w| w.len() as u32).map_err(StoreError::from))
                    .await
                    .unwrap_or(0);
                let b = Beat { seq, status: Some(api.status(waiting)) };
                if !conn.send(&HubFrame::Beat(b)).await { return; }
            }
            _ = beat.tick() => {
                if let Some(c) = cursor {
                    let waiting = api
                        .store()
                        .read(|c| views::waiting(c).map(|w| w.len() as u32).map_err(StoreError::from))
                        .await
                        .unwrap_or(0);
                    let b = Beat { seq: c, status: Some(api.status(waiting)) };
                    if !conn.send(&HubFrame::Beat(b)).await { return; }
                }
            }
        }
    }
}

/// Handles `Subscribe`: `Reset` if the cursor is older than the log, else replay, then snapshots of
/// streaming items. `Ok(Some(cursor))` = live; `Ok(None)` = sent `Reset` (the client bootstraps and
/// subscribes again, so no cursor until then); `Err` = connection gone.
async fn subscribe(api: &Api, conn: &mut Conn, after: Option<Seq>) -> Result<Option<Seq>, ()> {
    let Some(after) = after else {
        return Ok(Some(api.store().current_seq()));
    };
    let floor = api
        .store()
        .read(|c| stream::replay_floor(c).map_err(StoreError::from))
        .await
        .map_err(|_| ())?;
    let current = api.store().current_seq();
    if after > current || after < floor {
        return if conn.send(&HubFrame::Reset).await {
            Ok(None)
        } else {
            Err(())
        };
    }
    let cursor = pump(api, conn, after).await.ok_or(())?;
    let items = api
        .store()
        .read(|c| views::streaming_items(c).map_err(StoreError::from))
        .await
        .unwrap_or_default();
    for it in items {
        let Some(run) = it.run_id.clone() else {
            continue;
        };
        let mut text = it.text.clone().unwrap_or_default();
        let mut chunk_seq = 0;
        if let Some((live_seq, pending)) = api.nodes().stream_snapshot_state(&run, &it.id.0) {
            chunk_seq = live_seq;
            if !pending.is_empty() {
                text.push_str(&pending);
            }
        }
        let snap = Snapshot {
            run,
            item: it.id.clone(),
            text,
            tool: it.tool.as_ref().map(|t| t.title.clone()),
            chunk_seq,
        };
        if !conn.send(&HubFrame::Snapshot(snap)).await {
            return Err(());
        }
    }
    Ok(Some(cursor))
}

/// Sends every change after `cursor` up to the newest commit. Returns the new cursor.
async fn pump(api: &Api, conn: &mut Conn, mut cursor: Seq) -> Option<Seq> {
    loop {
        let upto = api.store().current_seq();
        if cursor >= upto {
            return Some(cursor);
        }
        let roles = api.roles().current();
        let nodes = api.nodes().clone();
        let tz = api.timezone();
        let from = cursor;
        let batch = api
            .store()
            .read(move |c| {
                let (rows, next) = stream::next_batch(c, from, upto, stream::BATCH)?;
                let live = |d: &DeviceId| nodes.live(d);
                let mut out = Vec::new();
                for r in rows {
                    if let Some(d) = stream::durable(c, &roles, &live, &tz, &r)? {
                        out.push(d);
                    }
                }
                Ok::<_, StoreError>((out, next))
            })
            .await;
        let (events, next) = match batch {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!(error = %e, "event replay failed");
                return Some(cursor);
            }
        };
        for ev in events {
            if !conn.send(&HubFrame::Durable(ev)).await {
                return None;
            }
        }
        cursor = next;
    }
}

async fn node(
    api: Api,
    mut conn: Conn,
    device: DeviceId,
    hello: NodeHello,
    mut kicks: broadcast::Receiver<DeviceId>,
) {
    let (frames_tx, frames_rx) = mpsc::channel(NODE_QUEUE);
    let (out_tx, mut out_rx) = mpsc::channel(NODE_QUEUE);
    let (resync_tx, resync_rx) = mpsc::channel(1);
    let entry = api.nodes().serve(NodeConn {
        device: device.clone(),
        hello,
        frames: frames_rx,
        out: out_tx,
        resync: resync_rx,
    });
    let task = tokio::spawn(entry);
    loop {
        tokio::select! {
            raw = conn.wire.inbound.recv() => {
                let Some(raw) = raw else { break };
                let plain = match conn.open(&raw) {
                    Ok(Some(p)) => p,
                    Ok(None) => continue,
                    Err(()) => { conn.close(close::PROTOCOL, "bad_envelope").await; break; }
                };
                match serde_json::from_slice::<NodeFrame>(&plain) {
                    Ok(f) => {
                        if frames_tx.send(f).await.is_err() { break; }
                    }
                    Err(e) => tracing::debug!(error = %e, device = %device, "skipping unknown node frame"),
                }
            }
            out = out_rx.recv() => {
                match out {
                    Some(f) => { if !conn.send(&f).await { break; } }
                    None => { conn.close(close::NORMAL, "done").await; break; }
                }
            }
            k = kicks.recv() => {
                if kicked(&api, &device, k).await {
                    conn.close(close::AUTH, "device_removed").await;
                    break;
                }
            }
            () = next_resync(&mut conn.wire.resync) => {
                // The node entry answers with each run's `last_event_seq` so the node re-sends after it.
                let _ = resync_tx.try_send(());
            }
        }
    }
    drop(frames_tx);
    // The entry sees its frames end and wraps up (marks the node offline).
    let _ = task.await;
}
