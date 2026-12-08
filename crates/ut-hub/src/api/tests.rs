//! `/api/v1` end to end over real sockets: a test client speaks Noise NK + device auth to the loopback
//! entry, and a fake relay drives the `/v1/hub` link (credit, sync, multiplexing).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signer, SigningKey};
use futures_util::{SinkExt, StreamExt};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use ut_protocol::api::stream::Change;
use ut_protocol::api::types::*;
use ut_protocol::api::views::{EntityView, ThreadStatus};
use ut_protocol::api::*;
use ut_protocol::frame::{ChannelId, Envelope, EnvelopeKind, SecureChannel};
use ut_protocol::noise::NoiseHandshake;

use super::link::{self, LinkFrame, LinkTag};
use super::*;
use crate::config::roles::{RoleTable, RolesHandle};
use crate::lane::{LaneSpec, Lanes};
use crate::store::{Store, StoreOptions};

const T: Duration = Duration::from_secs(5);

type Routes =
    Arc<std::sync::Mutex<std::collections::HashMap<ChannelId, tokio::sync::mpsc::Sender<Vec<u8>>>>>;

struct Hub {
    _dir: TempDir,
    api: Api,
    addr: SocketAddr,
}

async fn hub() -> Hub {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    let lanes = Lanes::new(store.clone());
    lanes.ensure(LaneSpec::main()).await.unwrap();
    let mut opts = ApiOptions::new(dir.path().join("blobs"));
    opts.beat = Duration::from_millis(300);
    opts.invite_url = Some("ws://127.0.0.1:7840/v1/api".into());
    let api = Api::builder(
        store,
        lanes,
        RolesHandle::fixed(RoleTable::defaults()),
        HubKeys::generate().unwrap(),
        opts,
    )
    .build();
    let (addr, _task) = loopback::serve(api.clone(), "127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    Hub {
        _dir: dir,
        api,
        addr,
    }
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Minimal client: Noise initiator + JSON frames. Generic over how envelopes travel.
struct Client<W> {
    io: W,
    chan: SecureChannel,
    next_id: u64,
}

trait EnvIo {
    async fn send_env(&mut self, raw: Vec<u8>);
    /// `None` = closed.
    async fn recv_env(&mut self) -> Option<Vec<u8>>;
}

impl EnvIo for Ws {
    async fn send_env(&mut self, raw: Vec<u8>) {
        self.send(Message::Binary(raw.into())).await.unwrap();
    }
    async fn recv_env(&mut self) -> Option<Vec<u8>> {
        loop {
            match self.next().await? {
                Ok(Message::Binary(b)) => return Some(b.to_vec()),
                Ok(Message::Close(_)) | Err(_) => return None,
                Ok(_) => {}
            }
        }
    }
}

impl<W: EnvIo> Client<W> {
    async fn handshake(mut io: W, hub_pub: &[u8; 32]) -> Self {
        let cid = ChannelId::random().unwrap();
        let mut hs = NoiseHandshake::new_initiator(hub_pub).unwrap();
        let m1 = hs.write_message(&[]).unwrap();
        io.send_env(
            Envelope::new(EnvelopeKind::Handshake, cid, 0, m1)
                .unwrap()
                .encode()
                .unwrap(),
        )
        .await;
        let m2 = tokio::time::timeout(T, io.recv_env())
            .await
            .unwrap()
            .unwrap();
        let env = Envelope::decode(&m2).unwrap();
        assert_eq!(env.kind, EnvelopeKind::Handshake);
        hs.read_message(&env.payload).unwrap();
        Self {
            io,
            chan: SecureChannel::new(cid, hs.into_transport().unwrap()),
            next_id: 0,
        }
    }

    async fn send(&mut self, f: &ClientFrame) {
        let bytes = serde_json::to_vec(f).unwrap();
        for env in self.chan.seal_message(&bytes).unwrap() {
            self.io.send_env(env.encode().unwrap()).await;
        }
    }

    /// Next frame; `None` = the hub closed.
    async fn recv(&mut self) -> Option<HubFrame> {
        loop {
            let raw = tokio::time::timeout(T, self.io.recv_env())
                .await
                .expect("timed out waiting for hub")?;
            let env = Envelope::decode(&raw).unwrap();
            if let Some(p) = self.chan.open_envelope(&env).unwrap() {
                return Some(serde_json::from_slice(&p).unwrap());
            }
        }
    }

    /// Skips beats/events until a reply to `id`.
    async fn reply(&mut self, id: u64) -> Reply {
        loop {
            match self.recv().await.expect("closed") {
                HubFrame::Reply { id: got, reply } if got == id => return *reply,
                _ => {}
            }
        }
    }

    async fn query(&mut self, q: Query) -> Reply {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&ClientFrame::Query { id, query: q }).await;
        self.reply(id).await
    }

    async fn write(&mut self, op: &str, command: Command) -> Reply {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&ClientFrame::Write {
            id,
            client_op_id: ClientOpId(op.into()),
            command,
        })
        .await;
        self.reply(id).await
    }

    async fn hello(&mut self, expect: Option<HubId>) -> HubFrame {
        self.send(&ClientFrame::Hello(ChannelHello {
            protocol: ut_protocol::PROTOCOL_VERSION,
            version: super::hub_version(),
            expect_hub: expect,
        }))
        .await;
        self.recv().await.expect("closed")
    }
}

async fn connect(h: &Hub) -> Client<Ws> {
    let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/v1/api", h.addr))
        .await
        .unwrap();
    Client::handshake(ws, h.api.keys().keypair().public_key()).await
}

fn secret_of(link: &SecretToken) -> SecretToken {
    SecretToken(link.0.split_once('#').unwrap().1.to_owned())
}

/// Pairs a fresh key with a hub-made invite; returns the key and its device id.
async fn pair_new<W: EnvIo>(
    c: &mut Client<W>,
    api: &Api,
    role: DeviceRole,
) -> (SigningKey, DeviceId) {
    let (link, _) = api.invite(role).await.unwrap().unwrap();
    let key = SigningKey::from_bytes(&rand_seed());
    c.send(&ClientFrame::Pair(PairRequest {
        invite_secret: secret_of(&link),
        public_key: B64.encode(key.verifying_key().as_bytes()),
        name: "Test laptop".into(),
        platform: "macos".into(),
    }))
    .await;
    match c.recv().await.unwrap() {
        HubFrame::PairResult(PairResult::Paired {
            device_id,
            hub_id,
            role: got,
        }) => {
            assert_eq!(&hub_id, api.keys().hub_id());
            assert_eq!(got, role);
            (key, device_id)
        }
        other => panic!("pairing failed: {other:?}"),
    }
}

fn rand_seed() -> [u8; 32] {
    super::devices::random_bytes::<32>()
}

async fn auth<W: EnvIo>(c: &mut Client<W>, key: &SigningKey, device: &DeviceId) -> HubFrame {
    let HubFrame::Challenge(ch) = c.hello(None).await else {
        panic!("expected challenge");
    };
    let nonce = B64.decode(&ch.nonce).unwrap();
    let sig = key.sign(&auth_transcript(
        c.chan.handshake_hash(),
        &ch.hub_id,
        &nonce,
    ));
    c.send(&ClientFrame::Auth(AuthProof {
        device_id: device.clone(),
        signature: B64.encode(sig.to_bytes()),
    }))
    .await;
    c.recv().await.expect("closed")
}

/// Paired and authenticated client.
async fn ready(h: &Hub) -> (Client<Ws>, SigningKey, DeviceId) {
    let mut c = connect(h).await;
    let (key, dev) = pair_new(&mut c, &h.api, DeviceRole::Client).await;
    match auth(&mut c, &key, &dev).await {
        HubFrame::Welcome(w) => assert_eq!(w.device_id, dev),
        other => panic!("expected welcome, got {other:?}"),
    }
    (c, key, dev)
}

fn written(r: Reply) -> WriteAck {
    match r {
        Reply::Written(a) => a,
        other => panic!("expected written, got {other:?}"),
    }
}

fn error(r: Reply) -> ApiError {
    match r {
        Reply::Error(e) => e,
        other => panic!("expected error, got {other:?}"),
    }
}

fn send(lane: &str, text: &str) -> Command {
    Command::ThreadSend {
        lane: LaneId(lane.into()),
        text: text.into(),
        attachments: vec![],
    }
}

#[tokio::test]
async fn pair_auth_write_replay_and_stream() {
    let h = hub().await;
    let (mut c, _key, dev) = ready(&h).await;

    // Subscribe live, then write: the input arrives as a Durable event.
    c.send(&ClientFrame::Subscribe { after: None }).await;
    let ack = written(c.write("op-1", send(crate::lane::MAIN_LANE, "hello")).await);
    let WriteResult::InputQueued { input, interjected } = ack.result.clone() else {
        panic!("{ack:?}");
    };
    assert!(!interjected);
    let ev = loop {
        if let Some(HubFrame::Durable(d)) = c.recv().await
            && let Change::Upsert { data } = &d.change
            && let EntityView::Input(i) = data.as_ref()
        {
            break (d.seq, i.clone());
        }
    };
    assert_eq!(ev.1.id, input);
    assert_eq!(ev.1.preview, "hello");
    assert_eq!(ev.1.origin.kind, OriginKind::Owner);
    assert_eq!(ev.1.origin.label, "owner@desktop");
    assert!(ev.0 <= ack.seq);

    // Same client_op_id + same content → same receipt; different content → client_op_reused.
    let again = written(c.write("op-1", send(crate::lane::MAIN_LANE, "hello")).await);
    assert_eq!(again, ack);
    let e = error(c.write("op-1", send(crate::lane::MAIN_LANE, "other")).await);
    assert_eq!(e.code, ErrorCode::ClientOpReused);

    // Bootstrap reflects it, with a seq taken in the same snapshot.
    let Reply::Ok {
        result: QueryResult::Bootstrap(b),
    } = c.query(Query::Bootstrap).await
    else {
        panic!("bootstrap");
    };
    assert!(b.seq >= ack.seq);
    let main = b
        .threads
        .iter()
        .find(|t| t.id.0 == crate::lane::MAIN_LANE)
        .unwrap();
    assert_eq!(main.queued_inputs, 1);
    assert_eq!(main.status, ThreadStatus::Queued);
    assert!(b.devices.iter().any(|d| d.id == dev));
    assert_eq!(&b.hub.hub_id, h.api.keys().hub_id());
    assert_eq!(b.roles.snapshot_id, "defaults");

    // The timeline merges the input in as a `user` item.
    let Reply::Ok {
        result: QueryResult::ThreadItems(page),
    } = c
        .query(Query::ThreadItems {
            lane: LaneId(crate::lane::MAIN_LANE.into()),
            before: None,
            limit: None,
        })
        .await
    else {
        panic!("items");
    };
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].id.0, format!("in:{}", input.0));
    assert_eq!(page.items[0].text.as_deref(), Some("hello"));
}

#[tokio::test]
async fn replay_after_cursor_then_beat() {
    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;
    let a = written(c.write("a", send(crate::lane::MAIN_LANE, "one")).await);
    let b = written(c.write("b", send(crate::lane::MAIN_LANE, "two")).await);
    // Replay from just before the second write: only the second input comes back.
    c.send(&ClientFrame::Subscribe { after: Some(a.seq) }).await;
    let mut seen = Vec::new();
    loop {
        match c.recv().await.unwrap() {
            HubFrame::Durable(d) => {
                assert!(d.seq > a.seq);
                if let Change::Upsert { data } = d.change
                    && let EntityView::Input(i) = *data
                {
                    seen.push(i.preview);
                }
            }
            HubFrame::Beat(beat) => {
                assert!(beat.seq >= b.seq);
                assert!(beat.status.is_some());
                break;
            }
            _ => {}
        }
    }
    assert_eq!(seen, vec!["two".to_owned()]);
}

#[tokio::test]
async fn pruned_cursor_gets_reset() {
    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;
    written(c.write("a", send(crate::lane::MAIN_LANE, "x")).await);
    let top = h.api.store().current_seq();
    h.api
        .store()
        .write(move |tx| {
            tx.execute("DELETE FROM change_log WHERE seq < ?1", [top])?;
            Ok::<_, crate::store::StoreError>(())
        })
        .await
        .unwrap();
    c.send(&ClientFrame::Subscribe { after: Some(0) }).await;
    loop {
        match c.recv().await.unwrap() {
            HubFrame::Reset => break,
            HubFrame::Durable(_) => panic!("must not replay across a gap"),
            _ => {}
        }
    }
}

#[tokio::test]
async fn refusals_wrong_hub_bad_signature_revoked() {
    let h = hub().await;

    let mut c = connect(&h).await;
    match c.hello(Some(HubId("0".repeat(32)))).await {
        HubFrame::Refused(r) => assert_eq!(
            r.reason,
            RefusalReason::WrongHub {
                hub_id: h.api.keys().hub_id().clone()
            }
        ),
        other => panic!("{other:?}"),
    }

    let mut c = connect(&h).await;
    let (_key, dev) = pair_new(&mut c, &h.api, DeviceRole::Client).await;
    let wrong = SigningKey::from_bytes(&rand_seed());
    match auth(&mut c, &wrong, &dev).await {
        HubFrame::Refused(r) => assert_eq!(r.reason, RefusalReason::AuthFailed),
        other => panic!("{other:?}"),
    }

    // Device A removes device B; B's live session is dropped and B can no longer log in.
    let (mut a, _, _) = ready(&h).await;
    let (mut b, bkey, bdev) = ready(&h).await;
    written(
        a.write(
            "rm",
            Command::DeviceRemove {
                device: bdev.clone(),
            },
        )
        .await,
    );
    assert!(
        tokio::time::timeout(T, async {
            loop {
                if b.recv().await.is_none() {
                    break;
                }
            }
        })
        .await
        .is_ok(),
        "removed device's session must close"
    );
    let mut b2 = connect(&h).await;
    match auth(&mut b2, &bkey, &bdev).await {
        HubFrame::Refused(r) => assert_eq!(r.reason, RefusalReason::DeviceRevoked),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn invite_link_is_shown_once_and_pairs_with_its_role() {
    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;
    let ack = written(
        c.write(
            "inv",
            Command::PairInvite {
                role: DeviceRole::Node,
            },
        )
        .await,
    );
    let WriteResult::Invite { link, expires_at } = ack.result else {
        panic!("invite");
    };
    assert!(link.0.starts_with("untread://pair?"));
    assert!(link.0.contains(&format!("hub={}", h.api.keys().hub_id().0)));
    // Replay: no plaintext link, ever.
    let again = written(
        c.write(
            "inv",
            Command::PairInvite {
                role: DeviceRole::Node,
            },
        )
        .await,
    );
    assert_eq!(
        again.result,
        WriteResult::InviteAlreadyIssued { expires_at }
    );
    let stored: String = h
        .api
        .store()
        .read(|c| {
            c.query_row(
                "SELECT result_json FROM client_ops WHERE client_op_id = 'inv'",
                [],
                |r| r.get(0),
            )
            .map_err(crate::store::StoreError::from)
        })
        .await
        .unwrap();
    assert!(!stored.contains(&secret_of(&link).0));

    // The role comes from the invite: this one makes a node even if asked by a client app.
    let mut n = connect(&h).await;
    let key = SigningKey::from_bytes(&rand_seed());
    n.send(&ClientFrame::Pair(PairRequest {
        invite_secret: secret_of(&link),
        public_key: B64.encode(key.verifying_key().as_bytes()),
        name: "Test VPS".into(),
        platform: "linux".into(),
    }))
    .await;
    match n.recv().await.unwrap() {
        HubFrame::PairResult(PairResult::Paired { role, .. }) => assert_eq!(role, DeviceRole::Node),
        other => panic!("{other:?}"),
    }
    // Used once.
    let mut n2 = connect(&h).await;
    let key2 = SigningKey::from_bytes(&rand_seed());
    n2.send(&ClientFrame::Pair(PairRequest {
        invite_secret: secret_of(&link),
        public_key: B64.encode(key2.verifying_key().as_bytes()),
        name: "x".into(),
        platform: "linux".into(),
    }))
    .await;
    assert!(matches!(
        n2.recv().await.unwrap(),
        HubFrame::PairResult(PairResult::Rejected { .. })
    ));
}

#[tokio::test]
async fn threads_blobs_and_unhandled_commands() {
    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;
    let ack = written(
        c.write(
            "t1",
            Command::ThreadCreate {
                project: None,
                title: Some("Draft notes".into()),
                role: None,
                agent: None,
                workdir: None,
            },
        )
        .await,
    );
    let WriteResult::ThreadCreated { lane } = ack.result else {
        panic!()
    };
    assert!(lane.0.starts_with("th_"));
    written(
        c.write(
            "t2",
            Command::ThreadUpdate {
                lane: lane.clone(),
                title: None,
                pinned: Some(true),
                archived: None,
            },
        )
        .await,
    );
    let Reply::Ok {
        result: QueryResult::ThreadGet(t),
    } = c.query(Query::ThreadGet { lane: lane.clone() }).await
    else {
        panic!()
    };
    assert!(t.pinned);
    assert_eq!(t.title.as_deref(), Some("Draft notes"));
    // One-shot roles cannot hold a thread.
    let e = error(
        c.write(
            "t3",
            Command::ThreadCreate {
                project: None,
                title: None,
                role: Some(RoleName::Triage),
                agent: None,
                workdir: None,
            },
        )
        .await,
    );
    assert_eq!(e.code, ErrorCode::Forbidden);

    // Blob in two chunks, read back.
    let data: Vec<u8> = (0..(ut_protocol::STREAM_CHUNK_BYTES + 10))
        .map(|i| (i % 251) as u8)
        .collect();
    let sha = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&data));
    let (a, b) = data.split_at(ut_protocol::STREAM_CHUNK_BYTES);
    let total = data.len() as u64;
    let r1 = written(
        c.write(
            "b1",
            Command::BlobPut {
                sha256: sha.clone(),
                offset: 0,
                total,
                data: B64.encode(a),
            },
        )
        .await,
    );
    assert!(matches!(
        r1.result,
        WriteResult::BlobStored {
            complete: false,
            ..
        }
    ));
    let r2 = written(
        c.write(
            "b2",
            Command::BlobPut {
                sha256: sha.clone(),
                offset: a.len() as u64,
                total,
                data: B64.encode(b),
            },
        )
        .await,
    );
    let WriteResult::BlobStored { blob, complete } = r2.result else {
        panic!()
    };
    assert!(complete);
    let mut back = Vec::new();
    let mut offset = 0;
    loop {
        let Reply::Ok {
            result: QueryResult::BlobRead(chunk),
        } = c
            .query(Query::BlobRead {
                blob: blob.clone(),
                offset,
            })
            .await
        else {
            panic!()
        };
        back.extend(B64.decode(&chunk.data).unwrap());
        offset = back.len() as u64;
        if chunk.done {
            break;
        }
    }
    assert_eq!(back, data);

    // Outbox commands belong to another package: unavailable until it registers hooks.
    let e = error(
        c.write(
            "o1",
            Command::OutboxRetry {
                outbox: OutboxId("ob_x".into()),
            },
        )
        .await,
    );
    assert_eq!(e.code, ErrorCode::Unavailable);
}

#[tokio::test]
async fn blocked_seat_refuses_sends_to_seat_lanes() {
    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;
    h.api
        .store()
        .write(|tx| {
            tx.execute(
                "INSERT INTO seat(role, epoch, phase, slot, agent_json, since, updated_at)
                 VALUES ('main', 1, 'blocked', 'primary', '{\"agent\":\"agy\"}', 0, 0)",
                [],
            )?;
            Ok::<_, crate::store::StoreError>(())
        })
        .await
        .unwrap();
    let e = error(c.write("s", send(crate::lane::MAIN_LANE, "hi")).await);
    assert_eq!(e.code, ErrorCode::Unavailable);
}

// ---------------------------------------------------------------- relay

/// One session's envelopes through the fake relay, as link frames on the hub's socket.
struct RelayedClient {
    cid: ChannelId,
    to_hub: tokio::sync::mpsc::Sender<Vec<u8>>,
    from_hub: tokio::sync::mpsc::Receiver<Vec<u8>>,
}

impl EnvIo for RelayedClient {
    async fn send_env(&mut self, raw: Vec<u8>) {
        let f = link::encode_data(self.cid, &raw).unwrap();
        self.to_hub.send(f).await.unwrap();
    }
    async fn recv_env(&mut self) -> Option<Vec<u8>> {
        self.from_hub.recv().await
    }
}

#[tokio::test]
async fn relay_link_registers_multiplexes_and_respects_credit() {
    let h = hub().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let raddr = listener.local_addr().unwrap();
    let hub_id = h.api.keys().hub_id().clone();
    let token_dir = TempDir::new().unwrap();
    let token_file = token_dir.path().join("relay.token");
    std::fs::write(&token_file, "test-relay-token\n").unwrap();
    let cfg = relay::RelayConfig::from_file(format!("ws://{raddr}"), &token_file).unwrap();
    let _link = relay::spawn(h.api.clone(), cfg);

    // Accept the hub and check its registration headers.
    let (tcp, _) = tokio::time::timeout(T, listener.accept())
        .await
        .unwrap()
        .unwrap();
    let seen = Arc::new(std::sync::Mutex::new(None));
    let seen2 = seen.clone();
    #[allow(clippy::result_large_err)]
    let ws = tokio_tungstenite::accept_hdr_async(
        tcp,
        move |req: &tokio_tungstenite::tungstenite::handshake::server::Request,
              resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
            let h = req.headers();
            *seen2.lock().unwrap() = Some((
                req.uri().path().to_owned(),
                h.get(link::HEADER_HUB_ID)
                    .map(|v| v.to_str().unwrap().to_owned()),
                h.get("authorization")
                    .map(|v| v.to_str().unwrap().to_owned()),
            ));
            Ok(resp)
        },
    )
    .await
    .unwrap();
    let (path, id, authz) = seen.lock().unwrap().clone().unwrap();
    assert_eq!(path, "/v1/hub");
    assert_eq!(id.as_deref(), Some(hub_id.0.as_str()));
    assert_eq!(authz.as_deref(), Some("Bearer test-relay-token"));

    let (mut sink, mut stream) = ws.split();
    sink.send(Message::Binary(link::encode_synced().into()))
        .await
        .unwrap();

    // Relay pump: frames from test clients go to the hub; hub frames are routed back by channel id.
    let (to_hub, mut to_hub_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
    let (credits_tx, mut credits_rx) = tokio::sync::mpsc::channel::<(ChannelId, u32)>(8);
    let routes: Routes = Arc::default();
    let data_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (r2, dc) = (routes.clone(), data_count.clone());
    tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(f) = to_hub_rx.recv() => { sink.send(Message::Binary(f.into())).await.unwrap(); }
                Some((cid, n)) = credits_rx.recv() => {
                    sink.send(Message::Binary(link::encode_credit(cid, n).into())).await.unwrap();
                }
                m = stream.next() => {
                    let Some(Ok(Message::Binary(b))) = m else { return };
                    let f = LinkFrame::parse(&b).unwrap();
                    if f.tag == LinkTag::Data {
                        dc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let tx = r2.lock().unwrap().get(&f.channel_id).cloned();
                        if let Some(tx) = tx { let _ = tx.send(f.body.to_vec()).await; }
                    }
                }
            }
        }
    });

    // A session opens; the hub may not answer Noise message 2 until it has credit.
    let open = |routes: &Routes| {
        let cid = ChannelId::random().unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        routes.lock().unwrap().insert(cid, tx);
        (cid, rx)
    };
    let (cid, rx) = open(&routes);
    to_hub
        .send(link::encode_event(LinkTag::Open, cid))
        .await
        .unwrap();
    let mut io = RelayedClient {
        cid,
        to_hub: to_hub.clone(),
        from_hub: rx,
    };
    let mut hs = NoiseHandshake::new_initiator(h.api.keys().keypair().public_key()).unwrap();
    let m1 = hs.write_message(&[]).unwrap();
    io.send_env(
        Envelope::new(EnvelopeKind::Handshake, cid, 0, m1)
            .unwrap()
            .encode()
            .unwrap(),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        data_count.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "no Data without credit"
    );
    credits_tx.send((cid, 1)).await.unwrap();
    let m2 = tokio::time::timeout(T, io.recv_env())
        .await
        .unwrap()
        .unwrap();
    let env = Envelope::decode(&m2).unwrap();
    hs.read_message(&env.payload).unwrap();
    let mut c = Client {
        io,
        chan: SecureChannel::new(cid, hs.into_transport().unwrap()),
        next_id: 0,
    };
    // With the one credit spent, the challenge waits for more.
    c.send(&ClientFrame::Hello(ChannelHello {
        protocol: ut_protocol::PROTOCOL_VERSION,
        version: super::hub_version(),
        expect_hub: None,
    }))
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(data_count.load(std::sync::atomic::Ordering::SeqCst), 1);
    credits_tx.send((cid, 64)).await.unwrap();
    assert!(matches!(c.recv().await.unwrap(), HubFrame::Challenge(_)));

    // Pair and log in over the relay, then a query round-trips.
    let (key, dev) = pair_new(&mut c, &h.api, DeviceRole::Client).await;
    match auth(&mut c, &key, &dev).await {
        HubFrame::Welcome(_) => {}
        other => panic!("{other:?}"),
    }
    assert!(matches!(c.query(Query::Bootstrap).await, Reply::Ok { .. }));
    assert_eq!(h.api.relay_state(), LinkState::Up);
}
