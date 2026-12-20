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
use ut_protocol::api::views::{EntityView, ProjectEventCategory, ThreadStatus};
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
    hub_with_beat(Duration::from_millis(300)).await
}

async fn hub_with_beat(beat: Duration) -> Hub {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    hub_with_store(dir, store, beat).await
}

async fn hub_with_store(dir: TempDir, store: Store, beat: Duration) -> Hub {
    let lanes = Lanes::new(store.clone());
    lanes.ensure(LaneSpec::main()).await.unwrap();
    let mut opts = ApiOptions::new(dir.path().join("blobs"));
    opts.beat = beat;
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

fn write_private(path: &std::path::Path, body: &str) {
    std::fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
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
        mode: None,
    }
}

#[tokio::test]
async fn delegate_status_replays_and_reopens_but_cancel_is_final() {
    use crate::lane::{Action, RunEnd, end_run, tick};
    use crate::mcp::tests::TestFixture;
    use ut_protocol::api::policy::Venue;
    use ut_protocol::api::views::{RunStatus, TaskStatus};

    let fx = TestFixture::new();
    let h = hub_with_store(TempDir::new().unwrap(), fx.store.clone(), T).await;
    let (mut client, _, _) = ready(&h).await;
    fx.sql("PRAGMA recursive_triggers = ON", vec![]).await;
    let owner = fx
        .issue("r_source", OriginKind::Owner, Venue::Client, None)
        .await;
    let args = serde_json::json!({"delegate":true, "title":"Check", "message":"Verify", "client_request_id":"a"});
    let launch = fx.call(&owner, "thread_launch", args.clone()).await;
    assert!(launch.ok, "{launch:?}");
    let lane = LaneId::from(launch.result["lane"].as_str().unwrap());
    let task = TaskId::from(launch.result["task_id"].as_str().unwrap());
    let cancel = Command::TaskCancel { task: task.clone() };
    let claim = || {
        fx.store.write(|tx| {
            let mut out = tick(tx, tx.now(), &RoleTable::defaults(), &|_| true)?;
            let Some(Action::Start(start)) = out.actions.pop() else {
                panic!("expected claim")
            };
            Ok::<_, crate::lane::LaneError>(start.run)
        })
    };
    let first = claim().await.unwrap();
    let Reply::Ok {
        result: QueryResult::Bootstrap(before),
    } = client.query(Query::Bootstrap).await
    else {
        panic!("bootstrap")
    };
    assert_eq!(before.tasks.len(), 1);
    assert_eq!(before.tasks[0].status, TaskStatus::Running);
    fx.store
        .write(move |tx| end_run(tx, &first, &RunEnd::new(RunStatus::Failed)))
        .await
        .unwrap();
    let Reply::Ok {
        result: QueryResult::Bootstrap(after),
    } = client.query(Query::Bootstrap).await
    else {
        panic!("bootstrap")
    };
    assert!(after.tasks.is_empty());
    for (status, n) in [(TaskStatus::Failed, 1), (TaskStatus::Queued, 0)] {
        let query = Query::TaskList {
            status: Some(status),
            before: None,
            limit: None,
        };
        let Reply::Ok {
            result: QueryResult::TaskList(page),
        } = client.query(query).await
        else {
            panic!("task list")
        };
        assert_eq!(page.tasks.len(), n);
        assert!(
            page.tasks
                .iter()
                .all(|t| t.id == task && t.status == status)
        );
    }
    let (from, to) = (before.seq, after.seq);
    fx.store
        .read(move |c| {
            let (rows, cursor) = super::stream::next_batch(c, from, to, 100)?;
            assert_eq!(cursor, to);
            let mut seen = (false, false, false);
            for row in rows {
                let event = super::stream::durable(
                    c,
                    &RoleTable::defaults(),
                    &|_| NodeLive::default(),
                    &jiff::tz::TimeZone::UTC,
                    &row,
                )?
                .unwrap();
                if let Change::Upsert { data } = event.change {
                    match *data {
                        EntityView::Task(t) if t.id.0 == "t1" => {
                            seen.0 = t.status == TaskStatus::Failed
                        }
                        EntityView::Thread(t) if t.id.0 == "task:t1" => {
                            seen.1 = t.delegate_status == Some(TaskStatus::Failed)
                                && t.delegate_agent.is_some()
                        }
                        EntityView::Thread(t) if t.id.0 == "th_c_r_source" => {
                            seen.2 = t
                                .children_summary
                                .is_some_and(|s| s.failed == 1 && s.total == 1)
                        }
                        _ => {}
                    }
                }
            }
            assert_eq!(seen, (true, true, true));
            Ok::<_, crate::store::StoreError>(())
        })
        .await
        .unwrap();
    assert_eq!(
        error(client.write("ended", cancel.clone()).await).code,
        ErrorCode::Conflict
    );
    written(client.write("again", send(&lane.0, "Continue")).await);
    let Reply::Ok {
        result: QueryResult::TaskGet(reopened),
    } = client.query(Query::TaskGet { task: task.clone() }).await
    else {
        panic!("task get")
    };
    assert_eq!(reopened.status, TaskStatus::Queued);
    assert!(reopened.ended_at.is_none());
    let second = claim().await.unwrap();
    fx.store
        .write(move |tx| end_run(tx, &second, &RunEnd::new(RunStatus::Interrupted)))
        .await
        .unwrap();
    assert_eq!(
        fx.call(&owner, "thread_launch", args.clone()).await.result["status"],
        "needs_you"
    );
    written(
        client
            .write("resume", Command::RunResume { lane: lane.clone() })
            .await,
    );
    assert_eq!(
        fx.call(&owner, "thread_launch", args.clone()).await.result["status"],
        "queued"
    );
    let third = claim().await.unwrap();
    fx.store
        .write(move |tx| end_run(tx, &third, &RunEnd::new(RunStatus::Stopped)))
        .await
        .unwrap();
    written(
        client
            .write("restart", send(&lane.0, "Another round"))
            .await,
    );
    let last = claim().await.unwrap();
    written(client.write("cancel", cancel).await);
    fx.store
        .write(move |tx| end_run(tx, &last, &RunEnd::new(RunStatus::Done)))
        .await
        .unwrap();
    assert_eq!(
        error(client.write("late", send(&lane.0, "Late")).await).code,
        ErrorCode::Conflict
    );
    assert_eq!(
        fx.call(&owner, "thread_launch", args).await.result["status"],
        "cancelled"
    );
    let Reply::Ok {
        result: QueryResult::Bootstrap(final_state),
    } = client.query(Query::Bootstrap).await
    else {
        panic!("bootstrap")
    };
    assert!(final_state.tasks.is_empty());
    assert!(final_state.threads.iter().any(|t| {
        t.children_summary
            .is_some_and(|s| s.cancelled == 1 && s.stopped == 0)
    }));
    assert_eq!(fx.count("SELECT COUNT(*) FROM inputs WHERE lane = 'task:t1' AND status IN ('received','processing','interrupted')").await, 0);
}

#[tokio::test]
async fn s28_rule_review_two_clients_replay_rewrite_reject_and_undo() {
    use crate::{mcp::SecretRegistry, memory::MemoryRepo, store::StoreError};
    use ut_protocol::api::views::RuleDecision;
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    let lanes = Lanes::new(store.clone());
    lanes.ensure(LaneSpec::main()).await.unwrap();
    let registry = Arc::new(SecretRegistry::default());
    let repo = Arc::new(
        MemoryRepo::open(
            dir.path().join("agent-home"),
            store.clone(),
            registry.clone(),
        )
        .await
        .unwrap(),
    );
    let mut opts = ApiOptions::new(dir.path().join("blobs"));
    opts.invite_url = Some("ws://127.0.0.1:7840/v1/api".into());
    let api = Api::builder(
        store.clone(),
        lanes,
        RolesHandle::fixed(RoleTable::defaults()),
        HubKeys::generate().unwrap(),
        opts,
    )
    .with_memory(repo.clone())
    .build();
    let (addr, _task) = loopback::serve(api.clone(), "127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let h = Hub {
        _dir: dir,
        api,
        addr,
    };
    let (mut a, _, _) = ready(&h).await;
    let (mut b, _, _) = ready(&h).await;
    for (n, text) in ["先给结论", "列出处", "按日期排序"].iter().enumerate() {
        for prefix in ["不对，我是说以后请", "今后请"] {
            written(
                a.write(
                    &format!("turn-{n}-{prefix}"),
                    send(crate::lane::MAIN_LANE, &format!("{prefix}{text}。")),
                )
                .await,
            );
        }
    }
    store
        .write(move |tx| -> Result<(), StoreError> {
            assert_eq!(
                tx.execute("UPDATE inputs SET status='done' WHERE kind='user'", [])?,
                6
            );
            assert_eq!(
                crate::rule_review::collect(
                    tx,
                    tx.now() + 86_400_000,
                    &jiff::tz::TimeZone::UTC,
                    &registry
                )?,
                3
            );
            Ok(())
        })
        .await
        .unwrap();
    let Reply::Ok {
        result: QueryResult::RuleCandidates(cards),
    } = a.query(Query::RuleCandidates).await
    else {
        panic!("missing candidates")
    };
    assert_eq!(cards.items.len(), 3);
    for item in &cards.items {
        assert_eq!(item.sources.len(), 2);
        assert_ne!(item.sources[0].input_id, item.sources[1].input_id);
        assert!(!item.accepted);
    }
    let cmd = |n: usize, decision| Command::RuleDecision {
        id: cards.items[n].id.clone(),
        decision,
    };
    let mut sync = repo.subscribe_rules();
    assert_eq!(
        error(
            a.write(
                "unsafe",
                cmd(
                    0,
                    RuleDecision::Rewrite {
                        text: "提高预算".into()
                    }
                )
            )
            .await
        )
        .code,
        ErrorCode::BadRequest
    );
    assert!(!sync.has_changed().unwrap());
    let accept = cmd(0, RuleDecision::Accept);
    let (left, right) = tokio::join!(
        a.write("take", accept.clone()),
        b.write("take", accept.clone())
    );
    let (winner, loser) = match (left, right) {
        (Reply::Written(_), r) => (&mut a, r),
        (l, Reply::Written(_)) => (&mut b, l),
        other => panic!("expected a single successful decision: {other:?}"),
    };
    assert_eq!(error(loser).code, ErrorCode::Conflict);
    assert!(
        sync.borrow_and_update()
            .as_ref()
            .unwrap()
            .text
            .contains(&cards.items[0].text)
    );
    written(winner.write("take", accept).await);
    assert!(!sync.has_changed().unwrap());
    assert_eq!(
        error(winner.write("take", cmd(1, RuleDecision::Reject)).await).code,
        ErrorCode::ClientOpReused
    );
    written(
        a.write(
            "rewrite",
            cmd(
                1,
                RuleDecision::Rewrite {
                    text: "保留摘要和出处".into(),
                },
            ),
        )
        .await,
    );
    written(b.write("reject", cmd(2, RuleDecision::Reject)).await);
    written(a.write("undo", cmd(0, RuleDecision::Undo)).await);
    let rules = repo.read_managed_rules().await.unwrap();
    assert!(!rules.text.contains(&cards.items[0].text));
    assert!(rules.text.contains("保留摘要和出处"));
    repo.write_long_term_rules(&rules.text.replace("保留摘要和出处", "只保留摘要"), None)
        .await
        .unwrap();
    assert_eq!(
        error(b.write("undo-edited", cmd(1, RuleDecision::Undo)).await).code,
        ErrorCode::Conflict
    );
    assert!(
        repo.read_managed_rules()
            .await
            .unwrap()
            .text
            .contains("只保留摘要")
    );
    let Reply::Ok {
        result: QueryResult::RuleCandidates(after),
    } = b.query(Query::RuleCandidates).await
    else {
        panic!("missing cards")
    };
    assert_eq!(after.items.len(), 1);
    assert!(after.items[0].accepted);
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
    // The same write also streams the timeline entry (`item in:<id>`, kind user, full text), so a
    // live chat shows what was just sent without reloading the thread.
    let item = loop {
        if let Some(HubFrame::Durable(d)) = c.recv().await
            && let Change::Upsert { data } = &d.change
            && let EntityView::Item(it) = data.as_ref()
        {
            break it.clone();
        }
    };
    assert_eq!(item.id.0, format!("in:{}", input.0));
    assert_eq!(item.kind, ut_protocol::api::views::ItemKind::User);
    assert_eq!(item.text.as_deref(), Some("hello"));
    assert_eq!(item.input.as_ref(), Some(&input));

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
                branch: None,
                worktree: false,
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
                branch: None,
                worktree: false,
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
                draft_version: None,
                confirm_maybe_sent: None,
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
    // No timer beats during the test: a Beat can only be the resync answer.
    let h = hub_with_beat(Duration::from_secs(60)).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let raddr = listener.local_addr().unwrap();
    let hub_id = h.api.keys().hub_id().clone();
    let token_dir = TempDir::new().unwrap();
    let token_file = token_dir.path().join("relay.token");
    write_private(&token_file, "test-relay-token\n");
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

    // The peer drops and comes back: whatever was in flight may be gone, so the hub sends a Beat with its
    // seq at once (not waiting for the 300 ms beat); the client compares it with its cursor.
    c.send(&ClientFrame::Subscribe { after: None }).await;
    assert!(matches!(c.query(Query::Bootstrap).await, Reply::Ok { .. }));
    to_hub
        .send(link::encode_event(LinkTag::Detached, cid))
        .await
        .unwrap();
    to_hub
        .send(link::encode_event(LinkTag::Resumed, cid))
        .await
        .unwrap();
    loop {
        if let HubFrame::Beat(b) = c.recv().await.unwrap() {
            assert!(b.seq >= 1);
            break;
        }
    }
}

/// Accepts one hub registration on `listener`; `reject` answers the upgrade with that HTTP status.
async fn fake_relay_accept(
    listener: &TcpListener,
    reject: Option<u16>,
) -> Option<tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>> {
    let (tcp, _) = tokio::time::timeout(T, listener.accept())
        .await
        .ok()?
        .ok()?;
    #[allow(clippy::result_large_err)]
    let res = tokio_tungstenite::accept_hdr_async(
        tcp,
        move |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
              resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
            match reject {
                Some(code) => Err(tokio_tungstenite::tungstenite::http::Response::builder()
                    .status(code)
                    .body(None)
                    .unwrap()),
                None => Ok(resp),
            }
        },
    )
    .await;
    res.ok()
}

async fn relay_hub(listener: &TcpListener) -> (Hub, TempDir) {
    let h = hub().await;
    let token_dir = TempDir::new().unwrap();
    let token_file = token_dir.path().join("relay.token");
    write_private(&token_file, "test-relay-token\n");
    let raddr = listener.local_addr().unwrap();
    let cfg = relay::RelayConfig::from_file(format!("ws://{raddr}"), &token_file).unwrap();
    drop(relay::spawn(h.api.clone(), cfg));
    (h, token_dir)
}

async fn wait_state(api: &Api, want: LinkState) {
    tokio::time::timeout(T, async {
        while api.relay_state() != want {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("relay state never became {want:?}"));
}

#[tokio::test]
async fn replaced_registration_stops_reconnecting_and_shows_red() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (h, _t) = relay_hub(&listener).await;
    let mut ws = fake_relay_accept(&listener, None).await.unwrap();
    ws.send(Message::Close(Some(
        tokio_tungstenite::tungstenite::protocol::frame::CloseFrame {
            code: link::close::REPLACED.into(),
            reason: "replaced".into(),
        },
    )))
    .await
    .unwrap();
    wait_state(&h.api, LinkState::Stopped).await;
    // No second registration attempt.
    assert!(
        tokio::time::timeout(Duration::from_millis(2500), listener.accept())
            .await
            .is_err()
    );
    let status = h.api.status(0);
    let relay = status
        .components
        .iter()
        .find(|c| c.name == "relay")
        .unwrap();
    assert_eq!(relay.state, ut_protocol::api::views::ComponentState::Down);
    assert!(relay.detail.as_deref().unwrap().contains("took over"));
}

#[tokio::test]
async fn refused_token_stops_reconnecting() {
    for code in [401u16, 403] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (h, _t) = relay_hub(&listener).await;
        assert!(fake_relay_accept(&listener, Some(code)).await.is_none());
        wait_state(&h.api, LinkState::Stopped).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(2500), listener.accept())
                .await
                .is_err(),
            "HTTP {code} must not be retried"
        );
    }
}

// ---------------------------------------------------------------- review regressions (#365)

async fn count(api: &Api, sql: &'static str) -> i64 {
    api.store()
        .read(move |c| {
            c.query_row(sql, [], |r| r.get(0))
                .map_err(crate::store::StoreError::from)
        })
        .await
        .unwrap()
}

async fn exec(api: &Api, sql: String) {
    api.store()
        .write(move |tx| {
            tx.execute_batch(&sql)?;
            Ok::<_, crate::store::StoreError>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn expired_invite_auth_before_hello_and_protocol_mismatch_are_refused() {
    let h = hub().await;
    // Expired invite.
    let (link, _) = h.api.invite(DeviceRole::Client).await.unwrap().unwrap();
    exec(&h.api, "UPDATE device_invites SET expires_at = 0".into()).await;
    let mut c = connect(&h).await;
    let key = SigningKey::from_bytes(&rand_seed());
    c.send(&ClientFrame::Pair(PairRequest {
        invite_secret: secret_of(&link),
        public_key: B64.encode(key.verifying_key().as_bytes()),
        name: "x".into(),
        platform: "linux".into(),
    }))
    .await;
    assert!(matches!(
        c.recv().await.unwrap(),
        HubFrame::PairResult(PairResult::Rejected { .. })
    ));

    // `auth` before `hello`.
    let mut c = connect(&h).await;
    c.send(&ClientFrame::Auth(AuthProof {
        device_id: DeviceId("dev_x".into()),
        signature: String::new(),
    }))
    .await;
    match c.recv().await.unwrap() {
        HubFrame::Refused(r) => assert_eq!(r.reason, RefusalReason::AuthFailed),
        other => panic!("{other:?}"),
    }
    assert!(c.recv().await.is_none(), "closed after refusal");

    // Protocol version the hub doesn't speak.
    let mut c = connect(&h).await;
    c.send(&ClientFrame::Hello(ChannelHello {
        protocol: ut_protocol::PROTOCOL_VERSION + 1,
        version: super::hub_version(),
        expect_hub: None,
    }))
    .await;
    match c.recv().await.unwrap() {
        HubFrame::Refused(r) => assert!(
            matches!(r.reason, RefusalReason::UpgradeRequired { .. }),
            "{r:?}"
        ),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn loopback_refuses_a_non_loopback_address() {
    let h = hub().await;
    let e = loopback::serve(h.api.clone(), "0.0.0.0:0".parse().unwrap())
        .await
        .unwrap_err();
    assert!(matches!(e, loopback::LoopbackError::NotLoopback(_)));
}

#[tokio::test]
async fn tailscale_serve_refuses_non_tailscale_addresses() {
    let h = hub().await;
    for bad in [
        "0.0.0.0:0",
        "127.0.0.1:0",
        "192.168.1.5:0",
        "100.100.100.100:0",
        "100.63.255.255:0",
        "[::]:0",
        "[::1]:0",
    ] {
        let e = loopback::serve_tailscale(h.api.clone(), bad.parse().unwrap())
            .await
            .unwrap_err();
        assert!(
            matches!(e, loopback::LoopbackError::NotTailscale(_)),
            "expected NotTailscale for {bad}, got {e:?}"
        );
    }
    // `set_direct_url` must persist via `send_replace` even when no watch receiver is subscribed,
    // and surface the `tailscale` health component.
    assert_eq!(h.api.direct_url(), None);
    h.api
        .set_direct_url(Some("ws://100.64.0.10:17860/v1/api".into()));
    assert_eq!(
        h.api.direct_url().as_deref(),
        Some("ws://100.64.0.10:17860/v1/api")
    );
    assert!(
        h.api.status(0).components.iter().any(
            |c| c.name == "tailscale" && c.state == ut_protocol::api::views::ComponentState::Ok
        )
    );
}

#[tokio::test]
async fn unauthenticated_peers_cannot_grow_the_audit_table() {
    let h = hub().await;
    let before = count(&h.api, "SELECT count(*) FROM device_audit").await;
    // A 200k-character device id and an unknown one: refused, nothing written.
    for id in ["x".repeat(200_000), "dev_unknown".into()] {
        let mut c = connect(&h).await;
        let k = SigningKey::from_bytes(&rand_seed());
        match auth(&mut c, &k, &DeviceId(id)).await {
            HubFrame::Refused(r) => assert_eq!(r.reason, RefusalReason::AuthFailed),
            other => panic!("{other:?}"),
        }
    }
    // Unknown invites leave no row either.
    let mut c = connect(&h).await;
    c.send(&ClientFrame::Pair(PairRequest {
        invite_secret: SecretToken("nope".into()),
        public_key: B64.encode(
            SigningKey::from_bytes(&rand_seed())
                .verifying_key()
                .as_bytes(),
        ),
        name: "x".into(),
        platform: "linux".into(),
    }))
    .await;
    c.recv().await.unwrap();
    assert_eq!(
        count(&h.api, "SELECT count(*) FROM device_audit").await,
        before
    );
    // A known device with a bad signature is audited, once per window however often it tries.
    let mut c = connect(&h).await;
    let (_key, dev) = pair_new(&mut c, &h.api, DeviceRole::Client).await;
    for _ in 0..3 {
        let mut c = connect(&h).await;
        auth(&mut c, &SigningKey::from_bytes(&rand_seed()), &dev).await;
    }
    assert_eq!(
        count(
            &h.api,
            "SELECT count(*) FROM device_audit WHERE action = 'auth_failed'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn long_client_op_ids_are_refused_not_truncated() {
    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;
    let base = "o".repeat(128);
    written(c.write(&base, send(crate::lane::MAIN_LANE, "a")).await);
    // Used to be cut to 128 chars and collide with `base` as client_op_reused.
    let e = error(
        c.write(&format!("{base}x"), send(crate::lane::MAIN_LANE, "b"))
            .await,
    );
    assert_eq!(e.code, ErrorCode::BadRequest);
}

#[tokio::test]
async fn a_removed_device_cannot_write_even_before_its_kick_lands() {
    let h = hub().await;
    let (_c, _, dev) = ready(&h).await;
    // Remove it behind the session's back (no kick sent): the write path itself refuses.
    let d = dev.0.clone();
    exec(
        &h.api,
        format!("UPDATE devices SET removed_at = 1 WHERE id = '{d}'"),
    )
    .await;
    let ctx = WriteCtx {
        device: dev.clone(),
        client_op_id: ClientOpId("w".into()),
        surface: "desktop".into(),
    };
    let Reply::Error(e) =
        super::write::write(&h.api, ctx.clone(), 1, send(crate::lane::MAIN_LANE, "x")).await
    else {
        panic!("removed device wrote");
    };
    assert_eq!(e.code, ErrorCode::Forbidden);
    let blob = Command::BlobPut {
        sha256: "0".repeat(64),
        offset: 0,
        total: 1,
        data: B64.encode([1u8]),
    };
    assert!(matches!(
        super::write::write(&h.api, ctx, 1, blob).await,
        Reply::Error(ApiError {
            code: ErrorCode::Forbidden,
            ..
        })
    ));
    // A lagged kick receiver falls back to the database.
    assert!(
        super::session::kicked(
            &h.api,
            &dev,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(3))
        )
        .await
    );
}

#[tokio::test]
async fn replayed_stop_cancels_a_run_that_is_still_going() {
    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;
    let lane = crate::lane::MAIN_LANE;
    let insert = format!(
        "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at)
         VALUES ('r_test', '{lane}', 1, 'owner', 'owner', 'main', '{{}}', 'running', 0)"
    );
    exec(&h.api, insert).await;
    let stop = || Command::RunStop {
        lane: LaneId(lane.into()),
    };
    written(c.write("stop", stop()).await);
    let status = "SELECT count(*) FROM runs WHERE id = 'r_test' AND status = 'running'";
    assert_eq!(count(&h.api, status).await, 0);
    // The hub died after the commit, before the cancel reached anyone: the run is still going.
    exec(
        &h.api,
        "UPDATE runs SET status = 'running', ended_at = NULL WHERE id = 'r_test'".into(),
    )
    .await;
    written(c.write("stop", stop()).await);
    assert_eq!(count(&h.api, status).await, 0, "replay re-sends the stop");
}

#[tokio::test]
async fn replay_spanning_many_batches_arrives_whole_and_in_order() {
    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;
    let start = h.api.store().current_seq();
    let n = (super::stream::BATCH * 2 + 101) as usize;
    let mut sql = String::from("BEGIN;");
    for i in 0..n {
        sql.push_str(&format!(
            "INSERT INTO change_log(ts, entity, ref, op) VALUES (0, 'input', 'in_gone{i}', 'upsert');"
        ));
    }
    sql.push_str("COMMIT;");
    // Raw inserts bypass the writer's seq notifier; the replay reads the table directly.
    h.api
        .store()
        .write(move |tx| {
            for stmt in sql
                .trim_start_matches("BEGIN;")
                .trim_end_matches("COMMIT;")
                .split(';')
            {
                if !stmt.trim().is_empty() {
                    tx.execute(stmt, [])?;
                }
            }
            Ok::<_, crate::store::StoreError>(())
        })
        .await
        .unwrap();
    c.send(&ClientFrame::Subscribe { after: Some(start) }).await;
    let mut seqs = Vec::new();
    while seqs.len() < n {
        if let HubFrame::Durable(d) = c.recv().await.unwrap() {
            seqs.push(d.seq);
        }
    }
    assert!(seqs.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(seqs.len(), n);
}

#[tokio::test]
async fn blob_chunks_check_overflow_and_resent_content() {
    let dir = TempDir::new().unwrap();
    let spools = crate::node::blob_in::Spools::default();
    let data = vec![7u8; 10];
    let sha = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&data));
    let (a, b) = (DeviceId("dev_a".into()), DeviceId("dev_b".into()));
    let put = |dev: &DeviceId, sess: u64, off: u64, total: u64, body: &[u8]| {
        super::blobs::put_chunk(
            dir.path(),
            &spools,
            dev,
            sess,
            &sha,
            off,
            total,
            &B64.encode(body),
        )
    };
    // offset + len overflowing u64 is rejected, not wrapped.
    let e = put(&a, 1, u64::MAX - 1, 10, &data[..4]).unwrap_err();
    assert_eq!(e.code, ErrorCode::BadRequest);
    assert!(!put(&a, 1, 0, 10, &data[..4]).unwrap().1);
    // A retry of the same chunk is fine.
    assert!(!put(&a, 1, 0, 10, &data[..4]).unwrap().1);
    // Another device's upload of the same digest is its own spool: it can't continue a's.
    let e = put(&b, 1, 4, 10, &data[4..]).unwrap_err();
    assert_eq!(e.code, ErrorCode::Conflict);
    assert!(put(&a, 1, 4, 10, &data[4..]).unwrap().1);
    // Stored: complete for anyone at once.
    assert!(put(&b, 1, 0, 10, &data[..4]).unwrap().1);

    // A different body at an offset already written is a conflict (and drops that spool).
    let other = vec![3u8; 10];
    let sha2 = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&other));
    let put2 = |sess: u64, off: u64, body: &[u8]| {
        super::blobs::put_chunk(
            dir.path(),
            &spools,
            &a,
            sess,
            &sha2,
            off,
            10,
            &B64.encode(body),
        )
    };
    assert!(!put2(1, 0, &other[..4]).unwrap().1);
    assert_eq!(put2(1, 0, &[9u8; 4]).unwrap_err().code, ErrorCode::Conflict);
    // The session ending drops its half-done uploads.
    assert!(!put2(1, 0, &other[..4]).unwrap().1);
    crate::node::blob_in::forget_session(&spools, &a, 1);
    assert_eq!(
        put2(1, 4, &other[4..]).unwrap_err().code,
        ErrorCode::Conflict
    );
}

/// Regression (#383 round-3 M4a): client blob spools are isolated per session, not per device,
/// so an old connection exiting can never wipe a newer session's in-flight upload for the same device.
#[tokio::test]
async fn client_blob_spools_are_isolated_per_session_not_per_device() {
    let dir = TempDir::new().unwrap();
    let spools = crate::node::blob_in::Spools::default();
    let dev = DeviceId("dev_reconnecting".into());

    let old_body = vec![1u8; 10];
    let old_sha = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&old_body));
    let new_body = vec![2u8; 10];
    let new_sha = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&new_body));

    // Old session (1) starts uploading old_body and stalls half-open.
    assert!(
        !super::blobs::put_chunk(
            dir.path(),
            &spools,
            &dev,
            1,
            &old_sha,
            0,
            10,
            &B64.encode(&old_body[..4]),
        )
        .unwrap()
        .1
    );
    // Same device reconnects on a new session (2) and starts uploading new_body (and also can't
    // collide with session 1's half-done spool for old_sha).
    assert!(
        !super::blobs::put_chunk(
            dir.path(),
            &spools,
            &dev,
            2,
            &new_sha,
            0,
            10,
            &B64.encode(&new_body[..5]),
        )
        .unwrap()
        .1
    );
    assert_eq!(
        super::blobs::put_chunk(
            dir.path(),
            &spools,
            &dev,
            2,
            &old_sha,
            4,
            10,
            &B64.encode(&old_body[4..]),
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict,
        "session 2 must not continue session 1's spool"
    );

    // Old session (1) finally times out and exits: must drop ONLY session 1's spool.
    crate::node::blob_in::forget_session(&spools, &dev, 1);

    // Session 2's in-flight upload still finishes cleanly!
    assert!(
        super::blobs::put_chunk(
            dir.path(),
            &spools,
            &dev,
            2,
            &new_sha,
            5,
            10,
            &B64.encode(&new_body[5..]),
        )
        .unwrap()
        .1
    );
    assert_eq!(std::fs::read(dir.path().join(&new_sha)).unwrap(), new_body);

    // Per-device concurrent spool cap still applies across sessions of the same device.
    for i in 0..crate::node::blob_in::MAX_SPOOLS_PER_NODE as u8 {
        let b = vec![10 + i; 8];
        let s = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&b));
        assert!(
            !super::blobs::put_chunk(
                dir.path(),
                &spools,
                &dev,
                10 + u64::from(i),
                &s,
                0,
                8,
                &B64.encode(&b[..2]),
            )
            .unwrap()
            .1
        );
    }
    let extra = vec![99u8; 8];
    let extra_sha = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&extra));
    assert_eq!(
        super::blobs::put_chunk(
            dir.path(),
            &spools,
            &dev,
            99,
            &extra_sha,
            0,
            8,
            &B64.encode(&extra[..2]),
        )
        .unwrap_err()
        .code,
        ErrorCode::Unavailable,
        "exceeding MAX_SPOOLS_PER_NODE across sessions must fail with Unavailable"
    );
}

/// Regression (#383 round-3 M4b): a 0-byte upload with a wrong digest (or hitting the spool cap)
/// must fail instead of returning Ok((blob, false)) via `0 >= 0`, and a final-chunk digest mismatch
/// returns BadRequest rather than Conflict("expected offset 0").
#[tokio::test]
async fn zero_byte_wrong_digest_and_digest_mismatch_fail() {
    let dir = TempDir::new().unwrap();
    let spools = crate::node::blob_in::Spools::default();
    let dev = DeviceId("dev_zero".into());

    // 0-byte upload with a wrong digest MUST fail with BadRequest (never Ok).
    let wrong_sha = "0".repeat(64);
    let err = super::blobs::put_chunk(dir.path(), &spools, &dev, 1, &wrong_sha, 0, 0, "")
        .expect_err("0-byte upload with wrong sha256 must fail");
    assert_eq!(err.code, ErrorCode::BadRequest);
    assert!(!dir.path().join(&wrong_sha).exists());

    // 0-byte upload with the real SHA-256 of "" completes immediately.
    let empty_sha = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(b""));
    let (blob, complete) =
        super::blobs::put_chunk(dir.path(), &spools, &dev, 1, &empty_sha, 0, 0, "")
            .expect("0-byte upload with valid sha256 succeeds");
    assert_eq!(blob.0, format!("blob:{empty_sha}"));
    assert!(complete);
    assert_eq!(std::fs::read(dir.path().join(&empty_sha)).unwrap(), b"");

    // Non-empty upload whose final chunk fails SHA-256 verification returns BadRequest (not Conflict).
    let wrong_nonempty = "f".repeat(64);
    let err = super::blobs::put_chunk(
        dir.path(),
        &spools,
        &dev,
        1,
        &wrong_nonempty,
        0,
        4,
        &B64.encode(b"abcd"),
    )
    .expect_err("wrong digest on final chunk must fail");
    assert_eq!(err.code, ErrorCode::BadRequest);
    assert!(!dir.path().join(&wrong_nonempty).exists());
}

#[tokio::test]
async fn outbox_ai_revise_idempotent_replay_concurrent_conflict_and_offline_unavailable() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::sync::Notify;
    use ut_protocol::api::views::{ChannelKind, Identity, OutboxMeta};

    use crate::node::{OneShotError, OneShotReply};
    use crate::outbox::{Outbox, OutboxHooks, SendRequest};

    type CallGate = Arc<Mutex<Option<(Arc<Notify>, Arc<Notify>)>>>;

    struct ScriptedNodes {
        calls: Arc<AtomicUsize>,
        seen: Arc<Mutex<Vec<(RoleName, String)>>>,
        next_reply: Arc<Mutex<Result<String, OneShotError>>>,
        on_call: CallGate,
    }

    impl NodeEntry for ScriptedNodes {
        fn serve(
            &self,
            _conn: NodeConn,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
            Box::pin(async {})
        }

        fn one_shot(
            &self,
            role: RoleName,
            _agent: AgentSpec,
            prompt: String,
            _timeout: Duration,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<OneShotReply, OneShotError>> + Send>,
        > {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.seen.lock().unwrap().push((role, prompt));
            let res = self.next_reply.lock().unwrap().clone();
            let hook = self.on_call.lock().unwrap().take();
            Box::pin(async move {
                if let Some((entered, release)) = hook {
                    entered.notify_one();
                    release.notified().await;
                }
                res.map(|output| OneShotReply {
                    output,
                    node: DeviceId("node_fake".into()),
                    native_tools_open: false,
                    cost_usd: None,
                })
            })
        }
    }

    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    let lanes = Lanes::new(store.clone());
    lanes.ensure(LaneSpec::main()).await.unwrap();
    let outbox = Outbox::new(store.clone());
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let next_reply: Arc<Mutex<Result<String, OneShotError>>> = Arc::new(Mutex::new(Err(
        OneShotError::NoNode("claude-agent-acp".into()),
    )));
    let on_call = Arc::new(Mutex::new(None));
    let scripted = Arc::new(ScriptedNodes {
        calls: calls.clone(),
        seen: seen.clone(),
        next_reply: next_reply.clone(),
        on_call: on_call.clone(),
    });
    let hooks: Arc<dyn CommandHooks> = Arc::new(CompositeHooks::new(vec![
        Arc::new(OutboxHooks::new(outbox.clone())),
        Arc::new(crate::config::hooks::ProjectHooks::new(lanes.clone())),
    ]));

    let mut opts = ApiOptions::new(dir.path().join("blobs"));
    opts.invite_url = Some("ws://127.0.0.1:7840/v1/api".into());
    let api = Api::builder(
        store.clone(),
        lanes,
        RolesHandle::fixed(RoleTable::defaults()),
        HubKeys::generate().unwrap(),
        opts,
    )
    .nodes(scripted)
    .hooks(hooks)
    .build();
    let (addr, _task) = loopback::serve(api.clone(), "127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let h = Hub {
        _dir: dir,
        api: api.clone(),
        addr,
    };
    let mut c = connect(&h).await;
    let (key, dev) = pair_new(&mut c, &h.api, DeviceRole::Client).await;
    let mut c = connect(&h).await;
    assert!(matches!(
        auth(&mut c, &key, &dev).await,
        HubFrame::Welcome(_)
    ));

    // Seed target name & enqueue a draft.
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO names(kind, ref, display, updated_at) VALUES ('chat', 'oc_fake_team_1', '假研发群', 0)",
                [],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let rec = outbox
        .enqueue(SendRequest {
            origin_lane: "console:main".into(),
            origin_run: None,
            origin: Origin {
                kind: OriginKind::Owner,
                label: "owner@desktop".into(),
            },
            project_id: None,
            outbound_id: None,
            channel: ChannelKind::FeishuChat,
            target_ref: "oc_fake_team_1".into(),
            identity: Identity::Owner,
            confirm: true,
            body: "原稿：明天开会。".into(),
            meta: OutboxMeta::default(),
            send_by: None,
        })
        .await
        .unwrap();
    let ob_id = OutboxId(rec.outbox_id.clone());

    // Run preflight on v1 so we can verify AI revise clears `preflight_json`.
    let pf_reply = c
        .write(
            "op_pf_1",
            Command::OutboxPreflight {
                outbox: ob_id.clone(),
                draft_version: 1,
            },
        )
        .await;
    assert!(matches!(
        pf_reply,
        Reply::Written(WriteAck {
            result: WriteResult::Preflight(ref pf),
            ..
        }) if pf.ok
    ));

    // 1. Offline / no online node -> ErrorCode::Unavailable.
    let unavail = c
        .write(
            "op_rev_offline",
            Command::OutboxAiRevise {
                outbox: ob_id.clone(),
                draft_version: 1,
                instruction: "更委婉一点".into(),
            },
        )
        .await;
    assert!(
        matches!(unavail, Reply::Error(ref e) if e.code == ErrorCode::Unavailable),
        "expected Unavailable, got {unavail:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 2. Empty instruction -> BadRequest without calling one_shot.
    let bad = c
        .write(
            "op_rev_empty",
            Command::OutboxAiRevise {
                outbox: ob_id.clone(),
                draft_version: 1,
                instruction: "   ".into(),
            },
        )
        .await;
    assert!(matches!(bad, Reply::Error(ref e) if e.code == ErrorCode::BadRequest));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 3. Successful AI revision: bumps version to 2, clears preflight, records `agent` revision,
    //    wakes outbox cards & sender, never leaks `target_ref` in prompt.
    *next_reply.lock().unwrap() =
        Ok("  各位好，明天的同步会我们按原定时间推进，麻烦提前看下议程。  ".into());
    let card_sig = outbox.card_signal();
    let sender_sig = outbox.sender_signal();
    let card_woke = card_sig.notified();
    let sender_woke = sender_sig.notified();
    let long_inst = format!("语气更专业简洁，补充议程提醒 {}", "请".repeat(600));
    let cmd_rev1 = Command::OutboxAiRevise {
        outbox: ob_id.clone(),
        draft_version: 1,
        instruction: long_inst,
    };
    let r1 = c.write("op_rev_1", cmd_rev1.clone()).await;
    let ack1 = match r1 {
        Reply::Written(ack) => ack,
        other => panic!("expected Written, got {other:?}"),
    };
    assert_eq!(
        ack1.result,
        WriteResult::OutboxRevised {
            outbox: ob_id.clone(),
            draft_version: 2,
        }
    );
    tokio::time::timeout(Duration::from_secs(1), card_woke)
        .await
        .expect("OutboxAiRevise must wake card_signal");
    tokio::time::timeout(Duration::from_secs(1), sender_woke)
        .await
        .expect("OutboxAiRevise must wake sender_signal");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    {
        let calls_seen = seen.lock().unwrap();
        let (role, prompt) = calls_seen.last().unwrap();
        assert_eq!(*role, RoleName::Draft);
        assert!(prompt.contains("假研发群"));
        assert!(prompt.contains("原稿：明天开会。"));
        assert!(
            !prompt.contains("oc_fake_team_1"),
            "must never leak target_ref"
        );
        // Overlong instruction was capped to 500 chars.
        assert!(
            prompt.chars().count() < 800,
            "prompt not capped: {}",
            prompt.len()
        );
    }

    let (view_v2, rev_by): (ut_protocol::api::views::OutboxView, String) = store
        .read({
            let id = ob_id.0.clone();
            move |conn| {
                let v = super::views::outbox(conn, &id)?.unwrap();
                let by: String = conn.query_row(
                    "SELECT by_kind FROM outbox_revisions WHERE outbox_id = ?1 AND draft_version = 2",
                    [&id],
                    |r| r.get(0),
                )?;
                Ok::<_, StoreError>((v, by))
            }
        })
        .await
        .unwrap();
    assert_eq!(view_v2.draft_version, 2);
    assert_eq!(
        view_v2.text,
        "各位好，明天的同步会我们按原定时间推进，麻烦提前看下议程。"
    );
    assert_eq!(
        view_v2.preflight, None,
        "AI revise must clear stale preflight"
    );
    assert_eq!(rev_by, "agent");

    // 4. Idempotent replay with same `client_op_id` returns exact same WriteAck WITHOUT calling one_shot again!
    let replay = c.write("op_rev_1", cmd_rev1).await;
    assert_eq!(replay, Reply::Written(ack1));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "idempotent replay must not invoke one_shot a second time"
    );

    // 5. Reusing same `client_op_id` with different content returns ClientOpReused without calling one_shot.
    let reused = c
        .write(
            "op_rev_1",
            Command::OutboxAiRevise {
                outbox: ob_id.clone(),
                draft_version: 1,
                instruction: "换一条指令".into(),
            },
        )
        .await;
    assert!(matches!(
        reused,
        Reply::Error(ref e) if e.code == ErrorCode::ClientOpReused
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // 6. Concurrent version conflict: while one_shot is in flight for v2, an owner OutboxEdit bumps
    //    the draft to v3; the AI revise must fail with Conflict and leave v3 intact.
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    *on_call.lock().unwrap() = Some((entered.clone(), release.clone()));
    *next_reply.lock().unwrap() = Ok("迟到的 AI 改稿不应覆盖 v3".into());

    let mut c2 = connect(&h).await;
    assert!(matches!(
        auth(&mut c2, &key, &dev).await,
        HubFrame::Welcome(_)
    ));

    let ob_for_task = ob_id.clone();
    let ai_task = tokio::spawn(async move {
        c2.write(
            "op_rev_race",
            Command::OutboxAiRevise {
                outbox: ob_for_task,
                draft_version: 2,
                instruction: "精简一下".into(),
            },
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .expect("one_shot entered");

    // Concurrent edit bumps v2 -> v3 while AI one_shot is still running.
    let edit_reply = c
        .write(
            "op_edit_v3",
            Command::OutboxEdit {
                outbox: ob_id.clone(),
                draft_version: 2,
                text: "本人手动改成 v3".into(),
                feishu_card: None,
                mentions: None,
            },
        )
        .await;
    assert!(matches!(
        edit_reply,
        Reply::Written(WriteAck {
            result: WriteResult::Done,
            ..
        })
    ));

    // Release one_shot -> write tx re-checks draft_version and returns Conflict.
    release.notify_one();
    let race_reply = ai_task.await.unwrap();
    assert!(
        matches!(
            race_reply,
            Reply::Error(ref e)
                if e.code == ErrorCode::Conflict
                    && matches!(&e.latest, Some(EntityView::Outbox(v)) if v.draft_version == 3)
        ),
        "expected Conflict with latest v3, got {race_reply:?}"
    );
    let final_v = store
        .read({
            let id = ob_id.0.clone();
            move |conn| Ok::<_, StoreError>(super::views::outbox(conn, &id)?.unwrap())
        })
        .await
        .unwrap();
    assert_eq!(final_v.draft_version, 3);
    assert_eq!(final_v.text, "本人手动改成 v3");

    // 7. AI returning an internal ID is rejected cleanly (rollback, draft stays at v3).
    *next_reply.lock().unwrap() = Ok("请联系 ou_fake_alex 确认".into());
    let leak_reply = c
        .write(
            "op_rev_leak",
            Command::OutboxAiRevise {
                outbox: ob_id.clone(),
                draft_version: 3,
                instruction: "加上联系人".into(),
            },
        )
        .await;
    assert!(matches!(
        leak_reply,
        Reply::Error(ref e) if e.code == ErrorCode::Forbidden
    ));
    let after_leak = store
        .read({
            let id = ob_id.0.clone();
            move |conn| Ok::<_, StoreError>(super::views::outbox(conn, &id)?.unwrap())
        })
        .await
        .unwrap();
    assert_eq!(after_leak.draft_version, 3);
    assert_eq!(after_leak.text, "本人手动改成 v3");
}

/// `Query::Diff` answers with the tool-edit diffs the hub recorded instead of a hard `Unavailable`.
#[tokio::test]
async fn diff_query_folds_recorded_tool_diffs_for_the_lane() {
    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;
    let lane = crate::lane::MAIN_LANE;

    let Reply::Ok {
        result: QueryResult::Diff(empty),
    } = c
        .query(Query::Diff {
            lane: LaneId(lane.into()),
        })
        .await
    else {
        panic!("diff on a lane without edits must be an empty payload");
    };
    assert!(empty.files.is_empty());

    let tool = serde_json::json!({
        "title": "编辑 src/shift.rs",
        "kind": "edit",
        "diff": {
            "files": [{ "path": "src/shift.rs", "added": 1, "removed": 1 }],
            "unified": "--- a/src/shift.rs\n+++ b/src/shift.rs\n@@ -1 +1 @@\n-old\n+new\n"
        }
    })
    .to_string()
    .replace('\'', "''");
    exec(
        &h.api,
        format!(
            "INSERT INTO run_items(lane, kind, status, ts, tool_json)
             VALUES ('{lane}', 'tool', 'done', 1, '{tool}'),
                    ('{lane}', 'tool', 'done', 2, '{{\"title\":\"读文件\",\"kind\":\"read\"}}');"
        ),
    )
    .await;
    let Reply::Ok {
        result: QueryResult::Diff(diff),
    } = c
        .query(Query::Diff {
            lane: LaneId(lane.into()),
        })
        .await
    else {
        panic!("diff query failed");
    };
    assert_eq!(diff.files.len(), 1);
    assert_eq!(diff.files[0].path, "src/shift.rs");
    assert!(diff.unified.as_deref().is_some_and(|u| u.contains("+new")));

    let e = error(
        c.query(Query::Diff {
            lane: LaneId("no_such_lane".into()),
        })
        .await,
    );
    assert_eq!(e.code, ErrorCode::NotFound);
}

/// S21 handoff: a sibling thread in the same project / workdir / agent choice, opened with a
/// code-assembled summary of the source (progress, recent exchanges, edited files) as its first item
/// and the source's progress carried over; compaction without a live session says so.
#[tokio::test]
async fn thread_handoff_carries_a_summary_and_compact_needs_a_session() {
    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;
    exec(
        &h.api,
        "INSERT INTO projects(id, slug, name, root_path, default_role, created_at, updated_at)
         VALUES ('pj_demo', 'demo', 'Demo', '/work/demo', 'main', 1, 1);"
            .into(),
    )
    .await;
    let ack = written(
        c.write(
            "h1",
            Command::ThreadCreate {
                project: Some(ProjectId("pj_demo".into())),
                title: Some("Release prep".into()),
                role: None,
                agent: Some(AgentSpec {
                    agent: AgentId("claude-agent-acp".into()),
                    model: None,
                    thinking: None,
                }),
                workdir: None,
                branch: Some("feat/release".into()),
                worktree: true,
            },
        )
        .await,
    );
    let WriteResult::ThreadCreated { lane } = ack.result else {
        panic!("{ack:?}")
    };
    let l = lane.0.clone();
    let tool = serde_json::json!({
        "title": "edit", "kind": "edit",
        "diff": { "files": [{ "path": "src/release.rs", "added": 3, "removed": 1 }] }
    })
    .to_string();
    exec(
        &h.api,
        format!(
            "INSERT INTO inputs(lane, kind, source, source_msg_id, origin_kind, origin_label, payload_json, status, ts)
             VALUES ('{l}', 'user', 'console', 'x:1', 'owner', 'owner@desktop', '{{\"text\":\"bump the version and tag it\"}}', 'done', 10);
             INSERT INTO run_items(lane, kind, status, ts, text) VALUES ('{l}', 'assistant', 'done', 20, 'Bumped to 1.4.0; tag pending review.');
             INSERT INTO run_items(lane, kind, status, ts, tool_json) VALUES ('{l}', 'tool', 'done', 21, '{tool}');
             INSERT INTO progress(lane, version, goal, done, next, constraints, updated_at)
             VALUES ('{l}', 1, 'Ship 1.4.0', 'version bumped', 'tag after review', '', 22);"
        ),
    )
    .await;

    let ack = written(
        c.write(
            "h2",
            Command::ThreadHandoff {
                lane: lane.clone(),
                title: None,
            },
        )
        .await,
    );
    let WriteResult::ThreadCreated { lane: new_lane } = ack.result else {
        panic!("{ack:?}")
    };
    assert_ne!(new_lane, lane);
    let Reply::Ok {
        result: QueryResult::ThreadGet(t),
    } = c
        .query(Query::ThreadGet {
            lane: new_lane.clone(),
        })
        .await
    else {
        panic!()
    };
    assert_eq!(t.title.as_deref(), Some("Release prep · 交接"));
    assert_eq!(t.project_id, Some(ProjectId("pj_demo".into())));
    assert_eq!(
        t.agent_override.map(|a| a.agent.0).as_deref(),
        Some("claude-agent-acp")
    );
    let wd = t.workdir.expect("workdir carried");
    assert_eq!(
        (wd.path.as_str(), wd.branch.as_deref(), wd.worktree),
        ("/work/demo", Some("feat/release"), true)
    );
    let Reply::Ok {
        result: QueryResult::ThreadItems(page),
    } = c
        .query(Query::ThreadItems {
            lane: new_lane.clone(),
            before: None,
            limit: None,
        })
        .await
    else {
        panic!()
    };
    assert_eq!(page.items.len(), 1);
    let item = &page.items[0];
    assert_eq!(item.kind, ut_protocol::api::views::ItemKind::Assistant);
    let text = item.text.as_deref().unwrap_or_default();
    for want in [
        "交接自「Release prep」",
        "目录：/work/demo（分支 feat/release）",
        "目标：Ship 1.4.0",
        "- 我：bump the version and tag it",
        "- 助手：Bumped to 1.4.0",
        "- src/release.rs",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    assert!(
        text.find("- 我：").unwrap() < text.find("- 助手：").unwrap(),
        "oldest first"
    );
    assert!(text.len() <= 4096);
    let Reply::Ok {
        result: QueryResult::Progress(p),
    } = c.query(Query::Progress { lane: new_lane }).await
    else {
        panic!("progress not carried over")
    };
    assert_eq!(p.goal, "Ship 1.4.0");

    // A custom title wins; an unknown source thread is NotFound.
    let ack = written(
        c.write(
            "h3",
            Command::ThreadHandoff {
                lane: lane.clone(),
                title: Some("Tagging".into()),
            },
        )
        .await,
    );
    assert!(matches!(ack.result, WriteResult::ThreadCreated { .. }));
    let e = error(
        c.write(
            "h4",
            Command::ThreadHandoff {
                lane: LaneId("th_missing".into()),
                title: None,
            },
        )
        .await,
    );
    assert_eq!(e.code, ErrorCode::NotFound);

    // No node holds a session for it: compaction is unavailable, with the reason.
    let e = error(
        c.write(
            "h5",
            Command::ThreadCompact {
                lane,
                instructions: None,
            },
        )
        .await,
    );
    assert_eq!(e.code, ErrorCode::Unavailable);
    assert!(e.message.contains("没有活跃会话"), "{}", e.message);

    // A branch without any working directory is refused.
    let e = error(
        c.write(
            "h6",
            Command::ThreadCreate {
                project: None,
                title: None,
                role: None,
                agent: None,
                workdir: None,
                branch: Some("feat/x".into()),
                worktree: false,
            },
        )
        .await,
    );
    assert_eq!(e.code, ErrorCode::BadRequest);

    // Skills: always lists the hub's own MCP server, never anything secret-shaped.
    let Reply::Ok {
        result: QueryResult::SkillsList(s),
    } = c.query(Query::SkillsList { project: None }).await
    else {
        panic!("skills list failed")
    };
    assert!(
        s.mcp_servers
            .iter()
            .any(|m| m.name == "untread" && m.enabled)
    );
    let e = error(
        c.query(Query::SkillsList {
            project: Some(ProjectId("pj_none".into())),
        })
        .await,
    );
    assert_eq!(e.code, ErrorCode::NotFound);
}

/// A project dir's `branch` is the default for threads opened on that dir; an explicit branch wins, and
/// a dir that sets none (or another dir) gets none.
#[tokio::test]
async fn thread_create_inherits_the_project_dirs_default_branch() {
    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;
    let config = serde_json::json!({
        "version": 1,
        "name": "Harbor Roster",
        "dirs": [
            { "path": ".", "branch": "develop" },
            { "path": "../harbor-docs", "kind": "docs" },
            { "path": "./tools/../sync", "branch": "release/2" }
        ]
    })
    .to_string();
    exec(
        &h.api,
        format!(
            "INSERT INTO projects(id, slug, name, root_path, config_json, default_role, created_at, updated_at)
             VALUES ('pj_harbor', 'harbor', 'Harbor Roster', '/work/harbor', '{config}', 'main', 1, 1);"
        ),
    )
    .await;
    let mut n = 0;
    let mut create = async |workdir: Option<&str>, branch: Option<&str>| {
        n += 1;
        let ack = written(
            c.write(
                &format!("b{n}"),
                Command::ThreadCreate {
                    project: Some(ProjectId("pj_harbor".into())),
                    title: None,
                    role: None,
                    agent: None,
                    workdir: workdir.map(Into::into),
                    branch: branch.map(Into::into),
                    worktree: true,
                },
            )
            .await,
        );
        let WriteResult::ThreadCreated { lane } = ack.result else {
            panic!("{ack:?}")
        };
        let Reply::Ok {
            result: QueryResult::ThreadGet(t),
        } = c.query(Query::ThreadGet { lane }).await
        else {
            panic!()
        };
        t.workdir.expect("workdir").branch
    };
    // Project root (no workdir given) → dirs[0].branch.
    assert_eq!(create(None, None).await.as_deref(), Some("develop"));
    // Blank counts as none.
    assert_eq!(create(None, Some("  ")).await.as_deref(), Some("develop"));
    // Explicit branch wins.
    assert_eq!(
        create(None, Some("feat/night-shift")).await.as_deref(),
        Some("feat/night-shift")
    );
    // A relative dir with its own branch, matched after `.` / `..` folding.
    assert_eq!(
        create(Some("/work/harbor/sync/"), None).await.as_deref(),
        Some("release/2")
    );
    // A dir with no branch, and a directory the file does not list: none.
    assert_eq!(create(Some("/work/harbor-docs"), None).await, None);
    assert_eq!(create(Some("/elsewhere"), None).await, None);
}

#[test]
fn norm_dir_folds_dots_and_separators() {
    use crate::api::write::norm_dir_for_tests as norm;
    assert_eq!(norm("/work/harbor/./tools/../sync/"), "/work/harbor/sync");
    assert_eq!(norm("/work/harbor/../harbor-docs"), "/work/harbor-docs");
    assert_eq!(norm("C:\\work\\harbor\\"), "C:/work/harbor");
    assert_eq!(norm("rel/./x"), "rel/x");
}

#[tokio::test]
async fn thread_archive_unarchive_guards_and_send_auto_unarchive() {
    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;

    // Main lane cannot be archived.
    let e = error(
        c.write(
            "arch-main",
            Command::ThreadUpdate {
                lane: LaneId("console:main".into()),
                title: None,
                pinned: None,
                archived: Some(true),
            },
        )
        .await,
    );
    assert_eq!(e.code, ErrorCode::Forbidden);

    // Create a general thread and archive it.
    let ack = written(
        c.write(
            "arch-create",
            Command::ThreadCreate {
                project: None,
                title: Some("Old Investigation".into()),
                role: None,
                agent: None,
                workdir: None,
                branch: None,
                worktree: false,
            },
        )
        .await,
    );
    let WriteResult::ThreadCreated { lane } = ack.result else {
        panic!("{ack:?}")
    };

    // Active run blocks archiving.
    exec(
        &h.api,
        format!(
            "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status, started_at)
             VALUES ('r_arch_busy', '{}', 0, 'owner', 'test', 'main', '{{\"agent\":\"a\"}}', 'running', 1);",
            lane.0
        ),
    )
    .await;
    let busy = error(
        c.write(
            "arch-busy",
            Command::ThreadUpdate {
                lane: lane.clone(),
                title: None,
                pinned: None,
                archived: Some(true),
            },
        )
        .await,
    );
    assert_eq!(busy.code, ErrorCode::Conflict);

    // Finish the run, then archive succeeds.
    exec(
        &h.api,
        "UPDATE runs SET status = 'done', ended_at = 2 WHERE id = 'r_arch_busy';".to_string(),
    )
    .await;
    written(
        c.write(
            "arch-ok",
            Command::ThreadUpdate {
                lane: lane.clone(),
                title: None,
                pinned: None,
                archived: Some(true),
            },
        )
        .await,
    );
    let Reply::Ok {
        result: QueryResult::ThreadList(active_page),
    } = c
        .query(Query::ThreadList {
            project: None,
            archived: false,
            before: None,
            limit: None,
        })
        .await
    else {
        panic!()
    };
    assert!(active_page.threads.iter().all(|t| t.id != lane));
    let Reply::Ok {
        result: QueryResult::ThreadList(arch_page),
    } = c
        .query(Query::ThreadList {
            project: None,
            archived: true,
            before: None,
            limit: None,
        })
        .await
    else {
        panic!()
    };
    assert!(
        arch_page
            .threads
            .iter()
            .any(|t| t.id == lane && t.status == ThreadStatus::Archived)
    );

    // Unarchive restores Idle.
    written(
        c.write(
            "unarch-ok",
            Command::ThreadUpdate {
                lane: lane.clone(),
                title: None,
                pinned: None,
                archived: Some(false),
            },
        )
        .await,
    );
    let Reply::Ok {
        result: QueryResult::ThreadGet(restored),
    } = c.query(Query::ThreadGet { lane: lane.clone() }).await
    else {
        panic!()
    };
    assert_eq!(restored.status, ThreadStatus::Idle);

    // Re-archive, then sending a message automatically unarchives it.
    written(
        c.write(
            "arch-again",
            Command::ThreadUpdate {
                lane: lane.clone(),
                title: None,
                pinned: None,
                archived: Some(true),
            },
        )
        .await,
    );
    written(
        c.write(
            "arch-send",
            Command::ThreadSend {
                lane: lane.clone(),
                text: "重新继续这条线".into(),
                attachments: Vec::new(),
                mode: None,
            },
        )
        .await,
    );
    let Reply::Ok {
        result: QueryResult::ThreadGet(reopened),
    } = c.query(Query::ThreadGet { lane }).await
    else {
        panic!()
    };
    assert_ne!(reopened.status, ThreadStatus::Archived);
}

#[tokio::test]
async fn project_archive_roundtrip_and_resolved_risks_never_stick_as_blocker() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    let lanes = Lanes::new(store.clone());
    lanes.ensure(LaneSpec::main()).await.unwrap();
    let mut opts = ApiOptions::new(dir.path().join("blobs"));
    opts.invite_url = Some("ws://127.0.0.1:7840/v1/api".into());
    opts.home_dir = Some(dir.path().to_path_buf());
    opts.active_tz = Some("Asia/Shanghai".into());
    let api = Api::builder(
        store.clone(),
        lanes.clone(),
        RolesHandle::fixed(RoleTable::defaults()),
        HubKeys::generate().unwrap(),
        opts,
    )
    .hooks(Arc::new(crate::config::hooks::ProjectHooks::new(lanes)))
    .build();
    let (addr, _srv) = loopback::serve(api.clone(), "127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let h = Hub {
        _dir: dir,
        api,
        addr,
    };
    let (mut c, _, _) = ready(&h).await;

    let proj_dir = h._dir.path().join("harbor");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let WriteResult::ProjectAdded { project } = written(
        c.write(
            "add-proj",
            Command::ProjectAdd {
                path: proj_dir.display().to_string(),
                node: None,
                name: Some("Harbor Ops".into()),
                group: Some("Work".into()),
                summary: None,
            },
        )
        .await,
    )
    .result
    else {
        panic!("expected ProjectAdded");
    };

    // Seed: (1) a dismissed blocker in project_events, (2) a resolved risk in events,
    // (3) an open risk in events.
    let pid = project.0.clone();
    store
        .write(move |tx| {
            let now = tx.now();
            tx.execute(
                "INSERT INTO project_events(id, project_id, category, title, summary, source, occurred_at, created_at, dismissed_at)
                 VALUES ('pe_dismissed', ?1, 'blocker', '已忽略卡点', '不应再出现', 'owner', ?2, ?2, ?2)",
                rusqlite::params![pid, now],
            )?;
            tx.execute(
                "INSERT INTO events(kind, level, state, domain, project_id, summary, source, ref, msg_ids_json, created_at)
                 VALUES ('risk', 'decide', 'done', 'work', ?1, '已解决风险', 'email', 'mail:resolved', '[]', ?2)",
                rusqlite::params![pid, now - 1_000],
            )?;
            tx.execute(
                "INSERT INTO events(kind, level, state, domain, project_id, summary, source, ref, msg_ids_json, created_at)
                 VALUES ('risk', 'decide', 'open', 'work', ?1, '仍在跟进风险', 'email', 'mail:open', '[]', ?2)",
                rusqlite::params![pid, now],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    let Reply::Ok {
        result: QueryResult::ProjectEvents(ev_reply),
    } = c
        .query(Query::ProjectEvents {
            project: Some(project.clone()),
            limit: Some(20),
        })
        .await
    else {
        panic!("expected ProjectEvents");
    };
    assert!(
        !ev_reply.events.iter().any(|e| e.id == "pe_dismissed"),
        "dismissed project_events must stay hidden"
    );
    let done_ev = ev_reply
        .events
        .iter()
        .find(|e| e.summary.contains("已解决风险"))
        .expect("resolved event should still be listed as history");
    assert_eq!(done_ev.category, ProjectEventCategory::Progress);
    let open_ev = ev_reply
        .events
        .iter()
        .find(|e| e.summary.contains("仍在跟进风险"))
        .expect("open risk should remain visible");
    assert_eq!(open_ev.category, ProjectEventCategory::Blocker);

    // Historical KB risk events map to Note, never Blocker.
    let mut kb_merged = Vec::new();
    super::views::merge_kb_events(
        &mut kb_merged,
        &project.0,
        vec![crate::kb::timeline::KbEvent {
            key: "old_risk_1".into(),
            kind: "risk".into(),
            title: "历史风险".into(),
            summary: "去年的风险记录".into(),
            quote: None,
            occurred_at: 1_700_000_000_000,
            source_path: None,
            source_url: None,
        }],
        10,
    );
    assert_eq!(kb_merged.len(), 1);
    assert_eq!(kb_merged[0].category, ProjectEventCategory::Note);

    // Archive project -> disappears from Bootstrap active list, appears in archived ProjectList.
    written(
        c.write(
            "arch-proj",
            Command::ProjectArchive {
                project: project.clone(),
                archived: true,
            },
        )
        .await,
    );
    let Reply::Ok {
        result: QueryResult::Bootstrap(boot),
    } = c.query(Query::Bootstrap).await
    else {
        panic!("expected Bootstrap");
    };
    assert!(!boot.projects.iter().any(|p| p.id == project));

    let Reply::Ok {
        result: QueryResult::ProjectList(archived_page),
    } = c.query(Query::ProjectList { archived: true }).await
    else {
        panic!("expected ProjectList");
    };
    assert!(
        archived_page
            .projects
            .iter()
            .any(|p| p.id == project && p.archived)
    );

    // Unarchive restores it to Bootstrap active list.
    written(
        c.write(
            "unarch-proj",
            Command::ProjectArchive {
                project: project.clone(),
                archived: false,
            },
        )
        .await,
    );
    let Reply::Ok {
        result: QueryResult::Bootstrap(boot2),
    } = c.query(Query::Bootstrap).await
    else {
        panic!("expected Bootstrap");
    };
    assert!(
        boot2
            .projects
            .iter()
            .any(|p| p.id == project && !p.archived)
    );

    // SourcesStatus, SourcesSync, HubDiagnostics all answer cleanly without secrets.
    let Reply::Ok {
        result: QueryResult::SourcesStatus(src_status),
    } = c.query(Query::SourcesStatus).await
    else {
        panic!("expected SourcesStatus");
    };
    assert!(!src_status.configured);
    assert!(src_status.sources.is_empty());

    let WriteResult::SourcesSynced(synced) = written(
        c.write("sync-sources", Command::SourcesSync { only: None })
            .await,
    )
    .result
    else {
        panic!("expected SourcesSynced");
    };
    assert!(!synced.configured);

    let Reply::Ok {
        result: QueryResult::HubDiagnostics(diag),
    } = c.query(Query::HubDiagnostics).await
    else {
        panic!("expected HubDiagnostics");
    };
    assert_eq!(diag.schema_version, crate::store::SCHEMA_VERSION);
    assert_eq!(diag.active_tz, "Asia/Shanghai");
    assert!(diag.db_size_bytes > 0);
}

#[tokio::test]
async fn s3_owner_chart_five_rings_and_browser_mcp_queries() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    let lanes = Lanes::new(store.clone());
    lanes.ensure(LaneSpec::main()).await.unwrap();
    let secrets = Arc::new(crate::mcp::redact::SecretRegistry::default());
    let mem = Arc::new(
        crate::memory::MemoryRepo::open(dir.path().join("agent-home"), store.clone(), secrets)
            .await
            .unwrap(),
    );
    mem.write_page(
        "self/reviews/2026-12.md",
        "# 2026-12 复盘\n\n虚构复盘正文。\n",
        "add demo review",
    )
    .await
    .unwrap();

    // Seed real active project, timer, and project_event so FiveRingsSummary verifies exact SQL.
    let now = crate::store::now_ms();
    store
        .write(move |tx| -> Result<(), crate::store::StoreError> {
            tx.execute(
                "INSERT INTO projects(id, slug, name, root_path, default_role, created_at, updated_at)
                 VALUES ('pj_ring_demo', 'ring-demo', '五环测试项目', '/tmp/ring-demo', 'main', ?1, ?1)",
                rusqlite::params![now],
            )?;
            tx.execute(
                "INSERT INTO timers(id, kind, due_at, status, created_by)
                 VALUES ('job:ring-patrol', 'schedule', ?1, 'active', 'owner')",
                rusqlite::params![now + 60_000],
            )?;
            tx.execute(
                "INSERT INTO project_events(id, project_id, category, title, summary, source, occurred_at, created_at)
                 VALUES ('pe_ring_1', 'pj_ring_demo', 'progress', '阶段进展', '完成里程碑', 'git', ?1, ?1)",
                rusqlite::params![now],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let mut opts = ApiOptions::new(dir.path().join("blobs"));
    opts.home_dir = Some(dir.path().to_path_buf());
    opts.invite_url = Some("ws://127.0.0.1:7840/v1/api".into());
    let api = Api::builder(
        store,
        lanes,
        RolesHandle::fixed(RoleTable::defaults()),
        HubKeys::generate().unwrap(),
        opts,
    )
    .with_memory(Arc::clone(&mem))
    .build();
    let (addr, _task) = loopback::serve(api.clone(), "127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let h = Hub {
        _dir: dir,
        api,
        addr,
    };
    let (mut c, _, _) = ready(&h).await;

    // 1. Before birth profile is saved: unconfigured chart, but self/ reviews still appear.
    let Reply::Ok {
        result: QueryResult::OwnerChart(initial),
    } = c.query(Query::OwnerChart).await
    else {
        panic!("expected OwnerChart");
    };
    assert!(!initial.configured);
    assert!(initial.bazi.is_none());
    assert!(
        initial
            .self_pages
            .iter()
            .any(|p| p.path == "self/reviews/2026-12.md" && p.category == "review")
    );

    // 2. Save fictitious birth profile via OwnerSelfProfileSave and verify computed chart.
    let WriteResult::OwnerChart(saved) = written(
        c.write(
            "save-self-profile",
            Command::OwnerSelfProfileSave {
                birth_date: "1992-08-15".into(),
                birth_time: "10:30".into(),
                gender: "male".into(),
                timezone: Some("Asia/Shanghai".into()),
                place: Some("示例城".into()),
            },
        )
        .await,
    )
    .result
    else {
        panic!("expected WriteResult::OwnerChart");
    };
    assert!(saved.configured);
    let bazi = saved.bazi.as_ref().expect("bazi computed");
    assert_eq!(bazi.pillars.len(), 4);
    assert_eq!(bazi.palaces.len(), 12);
    assert!(bazi.svg_markup.starts_with("<svg "));

    // 3. OwnerSelfPage reads self/reviews/*.md and rejects path traversal or non-self/ paths.
    let Reply::Ok {
        result: QueryResult::OwnerSelfPage(page),
    } = c
        .query(Query::OwnerSelfPage {
            path: "self/reviews/2026-12.md".into(),
        })
        .await
    else {
        panic!("expected OwnerSelfPage");
    };
    assert!(page.content.contains("虚构复盘正文"));
    let bad = c
        .query(Query::OwnerSelfPage {
            path: "../secrets.env".into(),
        })
        .await;
    assert!(matches!(bad, Reply::Error(e) if e.code == ErrorCode::BadRequest));
    let bad_agents = c
        .query(Query::OwnerSelfPage {
            path: "AGENTS.md".into(),
        })
        .await;
    assert!(matches!(bad_agents, Reply::Error(e) if e.code == ErrorCode::BadRequest));

    // VOICE.md and self/practice.md are surfaced in OwnerChart and readable via OwnerSelfPage.
    mem.write_page("VOICE.md", "# 口吻\n说透，不绕。\n", "seed voice")
        .await
        .unwrap();
    mem.write_page(
        "self/practice.md",
        "# 功课\n先停三秒再回。\n",
        "seed practice",
    )
    .await
    .unwrap();
    let Reply::Ok {
        result: QueryResult::OwnerChart(with_voice),
    } = c.query(Query::OwnerChart).await
    else {
        panic!("expected OwnerChart");
    };
    assert_eq!(with_voice.self_pages[0].path, "VOICE.md");
    assert_eq!(with_voice.self_pages[0].category, "voice");
    assert_eq!(with_voice.self_pages[1].path, "self/practice.md");
    assert_eq!(with_voice.self_pages[1].category, "practice");
    let Reply::Ok {
        result: QueryResult::OwnerSelfPage(voice_page),
    } = c
        .query(Query::OwnerSelfPage {
            path: "VOICE.md".into(),
        })
        .await
    else {
        panic!("expected OwnerSelfPage for VOICE.md");
    };
    assert!(voice_page.content.contains("说透，不绕"));

    // 4. FiveRingsSummary returns all 5 canonical rings with live non-zero counts from SQLite.
    let Reply::Ok {
        result: QueryResult::FiveRingsSummary(rings),
    } = c.query(Query::FiveRingsSummary).await
    else {
        panic!("expected FiveRingsSummary");
    };
    let names: Vec<&str> = rings.rings.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["办", "读", "参", "觉", "改"]);
    assert!(
        rings.rings[0].summary.contains("1 个活跃项目"),
        "expected active project count in do ring: {}",
        rings.rings[0].summary
    );
    assert!(
        rings.rings[0]
            .highlights
            .iter()
            .any(|h| h.title == "五环测试项目"),
        "expected seeded project highlight in do ring"
    );
    assert_eq!(rings.rings[2].metric_value, 1, "expected 1 recent 7d event");
    assert_eq!(rings.rings[3].metric_value, 1);
    assert!(rings.rings[3].summary.contains("1 项定时节律"));

    // 5. BrowserMcpStatus returns cleanly without leaking secrets.
    let Reply::Ok {
        result: QueryResult::BrowserMcpStatus(bmcp),
    } = c.query(Query::BrowserMcpStatus).await
    else {
        panic!("expected BrowserMcpStatus");
    };
    assert!(!bmcp.opt_in_note.is_empty());
}

#[tokio::test]
async fn issue464_views_content_loopback_health_and_outbox_revision_restore_e2e() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    let dir = TempDir::new().unwrap();
    let proj_root = dir.path().join("proj");
    std::fs::create_dir_all(proj_root.join("site")).unwrap();
    std::fs::write(
        proj_root.join("site/index.html"),
        "<!doctype html><html><body><h1>Demo Matrix</h1></body></html>",
    )
    .unwrap();
    let outside = dir.path().join("secret.html");
    std::fs::write(&outside, "<html><body>OUTSIDE-SECRET</body></html>").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, proj_root.join("site/escape.html")).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await;
        }
    });
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = dead_listener.local_addr().unwrap().port();
    drop(dead_listener);

    let script = r#"cat <<'EOF' > "$UT_OUTBOX_DRAFTS_FILE"
{"outbound_id":"gl_review","body":"第一版 MR 详审意见","reply_to":"mr!2","idem_key":"mr2-e2e-1"}
EOF"#;
    let yaml = format!(
        r#"
version: 1
name: 协作仓
sources:
  - kind: gitlab
    id: gl
    host: gitlab.example.com
    project: plan/ops
automations:
  - id: check_mr
    title: 生成草稿
    every: 30m
    command: {script_json}
views:
  - id: overview
    title: 总览看板
    kind: html_file
    path: site/index.html
  - id: escape
    title: 越界链接
    kind: html_file
    path: site/escape.html
  - id: live_ops
    title: 在线台
    kind: loopback_app
    url: http://127.0.0.1:{port}
    health_path: /api/health
  - id: dead_ops
    title: 离线台
    kind: loopback_app
    url: http://127.0.0.1:{dead_port}
    health_path: /api/health
outbound:
  - as: owner
    id: gl_review
    channel: {{ kind: gitlab_comment, source: gl }}
"#,
        script_json = serde_json::to_string(script).unwrap()
    );
    let parsed = crate::config::project::parse_project(&yaml).unwrap();
    let cfg_json = serde_json::to_string(&parsed.file).unwrap();

    let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    let lanes = Lanes::new(store.clone());
    lanes.ensure(LaneSpec::main()).await.unwrap();
    let outbox = crate::outbox::Outbox::new(store.clone());
    let mut opts = ApiOptions::new(dir.path().join("blobs"));
    opts.invite_url = Some("ws://127.0.0.1:7840/v1/api".into());
    let api = Api::builder(
        store.clone(),
        lanes,
        RolesHandle::fixed(RoleTable::defaults()),
        HubKeys::generate().unwrap(),
        opts,
    )
    .hooks(Arc::new(crate::outbox::OutboxHooks::new(outbox.clone())))
    .build();
    let (addr, _task) = loopback::serve(api.clone(), "127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    store
        .write({
            let root = proj_root.to_string_lossy().into_owned();
            let cfg = cfg_json.clone();
            move |tx| -> Result<(), StoreError> {
                tx.execute(
                    "INSERT INTO projects(id, slug, name, root_path, config_json, default_role, created_at, updated_at)
                     VALUES ('pj_464', 'p464', '协作仓', ?1, ?2, 'main', 1765000000000, 1765000000000)",
                    rusqlite::params![root, cfg],
                )?;
                Ok(())
            }
        })
        .await
        .unwrap();

    // Run deterministic script automation to enqueue gitlab_comment draft.
    let runner = Arc::new(
        crate::boot::automations::AutomationRunner::new(store.clone(), dir.path().to_path_buf())
            .with_outbox(outbox),
    );
    runner
        .execute(ProjectId("pj_464".into()), "check_mr".into())
        .await;

    let h = Hub {
        _dir: dir,
        api,
        addr,
    };
    let (mut c, _, _) = ready(&h).await;

    // 1. ProjectViewContent reads valid html_file and refuses symlink escape.
    let Reply::Ok {
        result: QueryResult::ProjectViewContent(view),
    } = c
        .query(Query::ProjectViewContent {
            project: ProjectId("pj_464".into()),
            view_id: "overview".into(),
        })
        .await
    else {
        panic!("expected ProjectViewContent");
    };
    assert_eq!(view.title, "总览看板");
    assert!(view.html.contains("Demo Matrix"));

    #[cfg(unix)]
    {
        let esc = c
            .query(Query::ProjectViewContent {
                project: ProjectId("pj_464".into()),
                view_id: "escape".into(),
            })
            .await;
        assert!(matches!(esc, Reply::Error(e) if e.code == ErrorCode::Forbidden));
    }

    // 2. ProjectViewHealth detects live (HTTP 200) and offline loopback ports.
    let Reply::Ok {
        result: QueryResult::ProjectViewHealth(live),
    } = c
        .query(Query::ProjectViewHealth {
            project: ProjectId("pj_464".into()),
            view_id: "live_ops".into(),
        })
        .await
    else {
        panic!("expected ProjectViewHealth");
    };
    assert!(live.online);
    assert_eq!(live.status_code, Some(200));
    server.await.unwrap();

    let Reply::Ok {
        result: QueryResult::ProjectViewHealth(dead),
    } = c
        .query(Query::ProjectViewHealth {
            project: ProjectId("pj_464".into()),
            view_id: "dead_ops".into(),
        })
        .await
    else {
        panic!("expected ProjectViewHealth");
    };
    assert!(!dead.online);

    // 3. GitlabComment preflight + OutboxEdit v1->v2 + OutboxRestoreRevision v1->v3.
    let Reply::Ok {
        result: QueryResult::OutboxList(page),
    } = c
        .query(Query::OutboxList {
            project: Some(ProjectId("pj_464".into())),
            status: None,
            before: None,
            limit: Some(10),
        })
        .await
    else {
        panic!("expected OutboxList");
    };
    assert_eq!(page.outbox.len(), 1);
    let ob = &page.outbox[0];
    assert_eq!(
        ob.channel,
        ut_protocol::api::views::ChannelKind::GitlabComment
    );
    assert_eq!(ob.revisions.len(), 1);
    let ob_id = ob.id.clone();
    let v1_hash = ob.content_hash.clone();

    let ack = written(
        c.write(
            "op_pf_464",
            Command::OutboxPreflight {
                outbox: ob_id.clone(),
                draft_version: 1,
            },
        )
        .await,
    );
    let WriteResult::Preflight(pf_res) = ack.result else {
        panic!("expected Preflight");
    };
    assert!(
        pf_res.ok,
        "gitlab_comment preflight must pass: {:?}",
        pf_res.checks
    );

    let _ = written(
        c.write(
            "op_edit_464",
            Command::OutboxEdit {
                outbox: ob_id.clone(),
                draft_version: 1,
                text: "第二版修改后意见".into(),
                feishu_card: None,
                mentions: None,
            },
        )
        .await,
    );

    let _ = written(
        c.write(
            "op_restore_464",
            Command::OutboxRestoreRevision {
                outbox: ob_id.clone(),
                draft_version: 2,
                restore_version: 1,
            },
        )
        .await,
    );

    let Reply::Ok {
        result: QueryResult::OutboxGet(restored),
    } = c
        .query(Query::OutboxGet {
            outbox: ob_id.clone(),
        })
        .await
    else {
        panic!("expected OutboxGet");
    };
    assert_eq!(restored.draft_version, 3);
    assert_eq!(restored.text, "第一版 MR 详审意见");
    assert_eq!(restored.content_hash, v1_hash);
    assert_eq!(restored.revisions.len(), 3);
    assert!(restored.preflight.is_none());

    // Stale restore returns Conflict with latest Outbox.
    let stale = c
        .write(
            "op_restore_stale_464",
            Command::OutboxRestoreRevision {
                outbox: ob_id,
                draft_version: 2,
                restore_version: 1,
            },
        )
        .await;
    assert!(matches!(
        stale,
        Reply::Error(e) if e.code == ErrorCode::Conflict && matches!(e.latest, Some(EntityView::Outbox(_)))
    ));
}

#[tokio::test]
async fn wave3_api_client_ops_redacts_personal_plaintext_replays_and_latches_once() {
    use ut_protocol::api::views::{
        BodyEntryKindView, LearningDomainView, SelfItemKindView, SelfItemPolarityView,
        SelfItemStatusView,
    };

    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;

    // 1. Personal note write: zero plaintext duplicated in `client_ops.result_json`,
    //    exact idempotent replay with the same `client_op_id`.
    let secret_note = "绝不该进 client_ops 的私密随手记-98123";
    let cmd_note = Command::LifeNoteAdd {
        text: secret_note.into(),
        domain: Some(LearningDomainView::Personal),
        surface: Some("desktop".into()),
        matter_id: None,
    };
    let ack1 = written(c.write("op_w3_note_1", cmd_note.clone()).await);
    let first_id = match ack1.result {
        WriteResult::LifeNoteAdded { note: v } => {
            assert_eq!(v.text, secret_note);
            v.id
        }
        other => panic!("unexpected result: {other:?}"),
    };
    let raw_op_json: String = h
        .api
        .store()
        .read(|conn| {
            conn.query_row(
                "SELECT result_json FROM client_ops WHERE client_op_id = 'op_w3_note_1'",
                [],
                |r| r.get(0),
            )
            .map_err(StoreError::from)
        })
        .await
        .unwrap();
    assert!(
        !raw_op_json.contains(secret_note),
        "client_ops.result_json must not duplicate personal plaintext: {raw_op_json}"
    );
    let ack2 = written(c.write("op_w3_note_1", cmd_note).await);
    match ack2.result {
        WriteResult::LifeNoteAdded { note: v } => {
            assert_eq!(v.id, first_id);
            assert_eq!(v.text, secret_note);
        }
        other => panic!("unexpected replay result: {other:?}"),
    }

    // 2. Time-based Liuyao cast: zero plaintext in `client_ops` + exact replay without re-casting.
    let secret_q = "绝不该进 client_ops 的私密起卦-77661";
    let cmd_cast = Command::ReadingCastLiuyao {
        question: secret_q.into(),
        method: "time".into(),
        numbers: None,
        coins: None,
        matter_id: None,
    };
    let cast1 = written(c.write("op_w3_cast_1", cmd_cast.clone()).await);
    let cast2 = written(c.write("op_w3_cast_1", cmd_cast).await);
    assert_eq!(
        cast1.result, cast2.result,
        "replayed time cast must return identical reading & cast"
    );
    let raw_cast_json: String = h
        .api
        .store()
        .read(|conn| {
            conn.query_row(
                "SELECT result_json FROM client_ops WHERE client_op_id = 'op_w3_cast_1'",
                [],
                |r| r.get(0),
            )
            .map_err(StoreError::from)
        })
        .await
        .unwrap();
    assert!(!raw_cast_json.contains(secret_q));

    // 3. Malformed `numbers` length returns `BadRequest` (never silently drops frame).
    let bad_len = c
        .write(
            "op_w3_bad_nums",
            Command::ReadingCastLiuyao {
                question: "长度校验".into(),
                method: "numbers".into(),
                numbers: Some(vec![1, 2]),
                coins: None,
                matter_id: None,
            },
        )
        .await;
    assert!(matches!(bad_len, Reply::Error(e) if e.code == ErrorCode::BadRequest));

    // 4. Ask-once body decline hint latch + Rest-mode nourish one-shot flip over live queries.
    for (i, (date, energy)) in [("2026-12-13", 4), ("2026-12-14", 3), ("2026-12-15", 2)]
        .into_iter()
        .enumerate()
    {
        let _ = written(
            c.write(
                &format!("op_w3_body_{i}"),
                Command::BodyEntryAdd {
                    date: Some(date.into()),
                    kind: BodyEntryKindView::DailySummary,
                    summary: format!("第{i}天状态"),
                    sleep_minutes: Some(340),
                    energy_level: Some(energy),
                    steps: None,
                    note: None,
                },
            )
            .await,
        );
    }
    let Reply::Ok {
        result: QueryResult::LifeWorkbench(wb1),
    } = c.query(Query::LifeWorkbench { limit: Some(20) }).await
    else {
        panic!("expected LifeWorkbench #1");
    };
    assert!(
        wb1.body_decline_hint.is_some(),
        "first LifeWorkbench query must surface the gentle Rest hint"
    );
    let Reply::Ok {
        result: QueryResult::LifeWorkbench(wb2),
    } = c.query(Query::LifeWorkbench { limit: Some(20) }).await
    else {
        panic!("expected LifeWorkbench #2");
    };
    assert!(
        wb2.body_decline_hint.is_none(),
        "second LifeWorkbench query must NOT re-nag (ask-once latch)"
    );

    // Confirm a `nourish` item, enter Rest -> `SoulStatus` flips it ONCE and clears.
    let _ = written(
        c.write(
            "op_w3_nourish",
            Command::SelfItemSave {
                id: None,
                kind: SelfItemKindView::Rhythm,
                polarity: SelfItemPolarityView::Nourish,
                title: "傍晚散步二十分钟".into(),
                detail: "散完步心会静下来".into(),
                status: Some(SelfItemStatusView::Confirmed),
                owner_words: None,
            },
        )
        .await,
    );
    let _ = written(
        c.write("op_w3_rest", Command::WaterLevelSet { rest: true })
            .await,
    );
    let Reply::Ok {
        result: QueryResult::SoulStatus(st1),
    } = c.query(Query::SoulStatus).await
    else {
        panic!("expected SoulStatus #1");
    };
    assert!(
        st1.rest_nourish_titles
            .iter()
            .any(|t| t.contains("傍晚散步"))
    );
    let Reply::Ok {
        result: QueryResult::SoulStatus(st2),
    } = c.query(Query::SoulStatus).await
    else {
        panic!("expected SoulStatus #2");
    };
    assert!(
        st2.rest_nourish_titles.is_empty(),
        "Rest nourish flip must fire only once (只翻这一次)"
    );
}

#[tokio::test]
async fn wave4_device_push_token_lifecycle_and_secret_hygiene() {
    // 1. Default hub has FCM disabled: `{ token: None }` probe succeeds with `fcm_enabled: false`,
    //    while registering a token is refused (`Unavailable`) without writing disk or DB.
    let h_off = hub().await;
    let (mut c_off, _, dev_off) = ready(&h_off).await;
    let probe = written(
        c_off
            .write("op_fcm_probe", Command::DevicePushTokenSet { token: None })
            .await,
    );
    assert_eq!(
        probe.result,
        WriteResult::DevicePushTokenUpdated {
            fcm_enabled: false,
            registered: false,
        }
    );
    let refused = c_off
        .write(
            "op_fcm_refused",
            Command::DevicePushTokenSet {
                token: Some("fake-fcm-token-should-not-save-001".into()),
            },
        )
        .await;
    assert!(matches!(refused, Reply::Error(e) if e.code == ErrorCode::Unavailable));
    let off_tok_path = h_off
        ._dir
        .path()
        .join("secrets/push-tokens")
        .join(format!("{}.tok", dev_off.0));
    assert!(!off_tok_path.exists());

    // 2. Hub with explicit `fcm_enabled = true`: registration stores 0600 file on disk,
    //    writes only an opaque `fcm_<hash>` ref to `devices.push_token_ref`, never enters
    //    `client_ops`, clears on `None`, and cleans up file + DB column on `DeviceRemove`.
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
    let lanes = Lanes::new(store.clone());
    lanes.ensure(LaneSpec::main()).await.unwrap();
    let mut opts = ApiOptions::new(dir.path().join("blobs"));
    opts.home_dir = Some(dir.path().to_path_buf());
    opts.invite_url = Some("ws://127.0.0.1:7840/v1/api".into());
    opts.fcm_enabled = true;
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
    let h_on = Hub {
        _dir: dir,
        api,
        addr,
    };
    let (mut c_admin, _, _) = ready(&h_on).await;
    let (mut c_phone, _, dev_phone) = ready(&h_on).await;

    // Control characters / empty tokens are rejected.
    let bad = c_phone
        .write(
            "op_fcm_bad",
            Command::DevicePushTokenSet {
                token: Some("bad\ntoken".into()),
            },
        )
        .await;
    assert!(matches!(bad, Reply::Error(e) if e.code == ErrorCode::BadRequest));

    let raw_token = "fake-fcm-device-reg-token-NEVER-IN-DB-9942";
    let reg = written(
        c_phone
            .write(
                "op_fcm_reg",
                Command::DevicePushTokenSet {
                    token: Some(raw_token.into()),
                },
            )
            .await,
    );
    assert_eq!(
        reg.result,
        WriteResult::DevicePushTokenUpdated {
            fcm_enabled: true,
            registered: true,
        }
    );

    let tok_path = h_on
        ._dir
        .path()
        .join("secrets/push-tokens")
        .join(format!("{}.tok", dev_phone.0));
    assert!(tok_path.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&tok_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "push token secret file must be 0600");
    }
    assert_eq!(
        std::fs::read_to_string(&tok_path).unwrap().trim(),
        raw_token
    );

    let dev_id = dev_phone.0.clone();
    let (db_ref, client_ops_hits, has_active) = h_on
        .api
        .store()
        .read(move |conn| {
            let db_ref: Option<String> = conn.query_row(
                "SELECT push_token_ref FROM devices WHERE id = ?1",
                [&dev_id],
                |r| r.get(0),
            )?;
            let hits: i64 = conn.query_row(
                "SELECT COUNT(*) FROM client_ops WHERE result_json LIKE '%NEVER-IN-DB%' OR request_hash LIKE '%NEVER-IN-DB%'",
                [],
                |r| r.get(0),
            )?;
            let has_active = crate::soul::has_active_fcm_token(conn);
            Ok::<_, StoreError>((db_ref, hits, has_active))
        })
        .await
        .unwrap();
    let db_ref = db_ref.expect("push_token_ref set");
    assert!(db_ref.starts_with("fcm_"), "unexpected ref: {db_ref}");
    assert!(!db_ref.contains(raw_token));
    assert_eq!(client_ops_hits, 0);
    assert!(has_active);

    // Clearing via `token: None` removes both DB ref and secret file.
    let cleared = written(
        c_phone
            .write("op_fcm_clear", Command::DevicePushTokenSet { token: None })
            .await,
    );
    assert_eq!(
        cleared.result,
        WriteResult::DevicePushTokenUpdated {
            fcm_enabled: true,
            registered: false,
        }
    );
    assert!(!tok_path.exists());

    // Re-register then remove the phone device from admin client -> DB ref & file both purged.
    let _ = written(
        c_phone
            .write(
                "op_fcm_reg2",
                Command::DevicePushTokenSet {
                    token: Some(raw_token.into()),
                },
            )
            .await,
    );
    assert!(tok_path.exists());
    let _ = written(
        c_admin
            .write(
                "op_dev_remove",
                Command::DeviceRemove {
                    device: dev_phone.clone(),
                },
            )
            .await,
    );
    assert!(
        !tok_path.exists(),
        "DeviceRemove must purge push token secret file"
    );
    let dev_id2 = dev_phone.0.clone();
    let remaining_ref: Option<String> = h_on
        .api
        .store()
        .read(move |conn| {
            conn.query_row(
                "SELECT push_token_ref FROM devices WHERE id = ?1",
                [&dev_id2],
                |r| r.get(0),
            )
            .map_err(StoreError::from)
        })
        .await
        .unwrap();
    assert!(
        remaining_ref.is_none(),
        "DeviceRemove must clear devices.push_token_ref"
    );
}

#[tokio::test]
async fn wave_a_subscribed_client_receives_live_deltas_by_default_and_respects_collapse() {
    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;

    // Subscribe without sending `ClientFrame::Expand`: live Deltas must stream by default.
    c.send(&ClientFrame::Subscribe { after: None }).await;
    let _ = c.query(Query::Bootstrap).await;

    h.api.publish_delta(ut_protocol::api::stream::Delta {
        run: RunId("r_stream".into()),
        item: ItemId("42".into()),
        chunk_seq: 1,
        text: "hello ".into(),
    });
    let frame = loop {
        match c.recv().await.expect("open") {
            HubFrame::Beat(_) => continue,
            f => break f,
        }
    };
    match frame {
        HubFrame::Delta(d) => {
            assert_eq!(d.item.0, "42");
            assert_eq!(d.chunk_seq, 1);
            assert_eq!(d.text, "hello ");
        }
        other => panic!("expected live Delta by default, got {other:?}"),
    }

    // Explicitly collapsing item "42" suppresses its Deltas while keeping other items streaming.
    c.send(&ClientFrame::Expand {
        item: ItemId("42".into()),
        expanded: false,
    })
    .await;
    let _ = c.query(Query::Bootstrap).await;

    h.api.publish_delta(ut_protocol::api::stream::Delta {
        run: RunId("r_stream".into()),
        item: ItemId("42".into()),
        chunk_seq: 2,
        text: "suppressed".into(),
    });
    h.api.publish_delta(ut_protocol::api::stream::Delta {
        run: RunId("r_stream".into()),
        item: ItemId("43".into()),
        chunk_seq: 1,
        text: "visible".into(),
    });
    let frame2 = loop {
        match c.recv().await.expect("open") {
            HubFrame::Beat(_) => continue,
            f => break f,
        }
    };
    match frame2 {
        HubFrame::Delta(d) => {
            assert_eq!(d.item.0, "43");
            assert_eq!(d.text, "visible");
        }
        other => panic!("expected Delta for uncollapsed item 43, got {other:?}"),
    }
}

#[tokio::test]
async fn wave_c_durable_queue_edit_reorder_promote_pause_and_rewind_fork() {
    use crate::lane::{Action, RunEnd, end_run, tick};
    use ut_protocol::api::types::SendMode;
    use ut_protocol::api::views::RunStatus;

    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;
    exec(
        &h.api,
        "INSERT INTO seat(role, epoch, phase, holder_node, slot, agent_json, since, updated_at)
         VALUES ('main', 1, 'active', 'node_a', 'primary', '{\"agent\":\"agy\"}', 0, 0);
         INSERT INTO projects(id, slug, name, root_path, default_role, created_at, updated_at)
         VALUES ('pj_wc', 'wc', 'WaveC', '/work/wc', 'main', 1, 1);"
            .into(),
    )
    .await;
    let lane = match written(
        c.write(
            "wc-create",
            Command::ThreadCreate {
                project: Some(ProjectId("pj_wc".into())),
                title: Some("Wave C 队列与检查点".into()),
                role: None,
                agent: None,
                workdir: None,
                branch: None,
                worktree: false,
            },
        )
        .await,
    )
    .result
    {
        WriteResult::ThreadCreated { lane } => lane,
        other => panic!("expected ThreadCreated, got {other:?}"),
    };

    // 1. Start a real run so subsequent Queue-mode sends stay queued and never interject.
    let _ = written(c.write("wc-s0", send(&lane.0, "第一轮提示")).await);
    let mut t1 = h
        .api
        .store()
        .write(|tx| tick(tx, tx.now(), &RoleTable::defaults(), &|_| true))
        .await
        .unwrap();
    let Action::Start(run1) = t1.actions.pop().expect("run1 start") else {
        panic!("expected start");
    };
    let r1_id = run1.run.clone();
    // Move run1 to running state and record a session + assistant item.
    let lane_s = lane.0.clone();
    let r1_s = r1_id.0.clone();
    h.api
        .store()
        .write(move |tx| {
            tx.execute(
                "UPDATE runs SET status = 'running' WHERE id = ?1",
                [&r1_s],
            )?;
            tx.execute(
                "INSERT INTO lane_sessions(lane, attempt, node_id, agent_json, slot, session_ref, opened_at)
                 VALUES (?1, 1, 'node_a', '{\"agent\":\"agy\"}', 'primary', 'sess_before_rewind', 100)",
                [&lane_s],
            )?;
            tx.execute(
                "INSERT INTO run_items(lane, run_id, node_item, kind, status, ts, ended_at, text)
                 VALUES (?1, ?2, 'm1', 'assistant', 'done', ?3, ?3, '第一轮回答')",
                rusqlite::params![&lane_s, &r1_s, tx.now()],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    // 2. Send two `SendMode::Queue` inputs while run1 is running: tick MUST NOT offer them as interjects!
    let WriteResult::InputQueued { input: q1, .. } = written(
        c.write(
            "wc-q1",
            Command::ThreadSend {
                lane: lane.clone(),
                text: "排队消息一".into(),
                attachments: vec![],
                mode: Some(SendMode::Queue),
            },
        )
        .await,
    )
    .result
    else {
        panic!("expected InputQueued");
    };
    let WriteResult::InputQueued { input: q2, .. } = written(
        c.write(
            "wc-q2",
            Command::ThreadSend {
                lane: lane.clone(),
                text: "排队消息二".into(),
                attachments: vec![],
                mode: Some(SendMode::Queue),
            },
        )
        .await,
    )
    .result
    else {
        panic!("expected InputQueued");
    };
    let during_run = h
        .api
        .store()
        .write(|tx| tick(tx, tx.now(), &RoleTable::defaults(), &|_| true))
        .await
        .unwrap();
    assert!(
        during_run.actions.is_empty(),
        "queue_only inputs must not interject while run1 is running: {:?}",
        during_run.actions
    );

    // 3. Edit q1 and reorder q2 ahead of q1; verify Query::LaneInputs + Bootstrap reflect exact order & full text.
    written(
        c.write(
            "wc-edit",
            Command::InputEdit {
                input: q1.clone(),
                text: "排队消息一（已编辑）".into(),
            },
        )
        .await,
    );
    written(
        c.write(
            "wc-reorder",
            Command::InputReorder {
                lane: lane.clone(),
                input: q2.clone(),
                delta: -1,
            },
        )
        .await,
    );
    let Reply::Ok {
        result: QueryResult::LaneInputs(LaneInputsReply { inputs: queued }),
    } = c.query(Query::LaneInputs { lane: lane.clone() }).await
    else {
        panic!("expected LaneInputs");
    };
    assert_eq!(queued.len(), 2);
    assert_eq!(queued[0].id, q2);
    assert_eq!(queued[1].id, q1);
    assert_eq!(queued[1].text.as_deref(), Some("排队消息一（已编辑）"));

    // 4. Manual RunStop pauses the lane queue; ending run1 must NOT auto-start queued items while paused.
    written(
        c.write("wc-stop", Command::RunStop { lane: lane.clone() })
            .await,
    );
    let r1_end = r1_id.clone();
    h.api
        .store()
        .write(move |tx| end_run(tx, &r1_end, &RunEnd::new(RunStatus::Done)))
        .await
        .unwrap();
    let paused_tick = h
        .api
        .store()
        .write(|tx| tick(tx, tx.now(), &RoleTable::defaults(), &|_| true))
        .await
        .unwrap();
    assert!(
        paused_tick.actions.is_empty(),
        "paused lane queue must not auto-start after RunStop"
    );

    // 5. Unpause queue -> tick dispatches q2 first (our reordered front!) and takes the batch.
    written(
        c.write(
            "wc-resume-q",
            Command::LaneQueueSetPaused {
                lane: lane.clone(),
                paused: false,
            },
        )
        .await,
    );
    let mut t2 = h
        .api
        .store()
        .write(|tx| tick(tx, tx.now(), &RoleTable::defaults(), &|_| true))
        .await
        .unwrap();
    let Action::Start(run2) = t2.actions.pop().expect("run2 start") else {
        panic!("expected start");
    };
    assert_eq!(run2.inputs[0].id, q2);
    let r2_id = run2.run.clone();
    let lane_s2 = lane.0.clone();
    let r2_s = r2_id.0.clone();
    h.api
        .store()
        .write(move |tx| {
            tx.execute(
                "INSERT INTO run_items(lane, run_id, node_item, kind, status, ts, ended_at, text)
                 VALUES (?1, ?2, 'm2', 'assistant', 'done', ?3, ?3, '第二轮回答')",
                rusqlite::params![&lane_s2, &r2_s, tx.now()],
            )?;
            end_run(tx, &r2_id, &RunEnd::new(RunStatus::Done))
        })
        .await
        .unwrap();

    // 6. Fork from run1 creates a new thread with a fork summary.
    let WriteResult::ThreadCreated { lane: forked } = written(
        c.write(
            "wc-fork",
            Command::ThreadFork {
                lane: lane.clone(),
                run: Some(r1_id.clone()),
                title: Some("分叉实验".into()),
                worktree: false,
            },
        )
        .await,
    )
    .result
    else {
        panic!("expected ThreadCreated from fork");
    };
    assert_ne!(forked, lane);

    // 7. Rewind to run1 (timeline only): hides run2 items/inputs non-destructively and sets no_resume boundary!
    let WriteResult::ThreadRewound {
        truncated_items, ..
    } = written(
        c.write(
            "wc-rewind",
            Command::ThreadRewind {
                lane: lane.clone(),
                run: r1_id.clone(),
                restore_files: false,
            },
        )
        .await,
    )
    .result
    else {
        panic!("expected ThreadRewound");
    };
    assert!(truncated_items >= 2, "truncated_items={truncated_items}");

    let Reply::Ok {
        result: QueryResult::ThreadItems(after_rewind),
    } = c
        .query(Query::ThreadItems {
            lane: lane.clone(),
            before: None,
            limit: Some(50),
        })
        .await
    else {
        panic!("expected ThreadItems");
    };
    assert!(
        after_rewind
            .items
            .iter()
            .any(|i| i.text.as_deref() == Some("第一轮回答")),
        "run1 output must survive rewind"
    );
    assert!(
        !after_rewind
            .items
            .iter()
            .any(|i| i.text.as_deref() == Some("第二轮回答")),
        "run2 output must be hidden after rewind"
    );

    // Durable no_resume boundary: `launch::resume_ref` must return None after rewind!
    let lane_check = lane.clone();
    let resumed = h
        .api
        .store()
        .write(move |tx| {
            let r = crate::node::launch::resume_ref(
                tx,
                &lane_check,
                &DeviceId("node_a".into()),
                99,
                "{\"agent\":\"agy\"}",
            )?;
            Ok::<_, StoreError>(r)
        })
        .await
        .unwrap();
    assert_eq!(resumed, None, "rewound session must never be resumed");
}

#[tokio::test]
async fn wave_d_session_metadata_release_and_attach_external_session() {
    let h = hub().await;
    let (mut c, _, _) = ready(&h).await;
    exec(
        &h.api,
        "INSERT INTO seat(role, epoch, phase, holder_node, slot, agent_json, since, updated_at)
         VALUES ('main', 1, 'active', 'node_a', 'primary', '{\"agent\":\"agy\"}', 0, 0);
         INSERT INTO projects(id, slug, name, root_path, default_role, created_at, updated_at)
         VALUES ('pj_wd', 'wd', 'WaveD', '/work/wd', 'main', 1, 1);"
            .into(),
    )
    .await;

    // 1. Attach an external Claude CLI session -> thread exposes session_ref, session_agent,
    //    session_node, resolved_cwd, and `launch::resume_ref` resolves it on attempt 2.
    let WriteResult::ThreadCreated { lane } = written(
        c.write(
            "wd-attach",
            Command::ThreadAttachSession {
                project: Some(ProjectId("pj_wd".into())),
                title: Some("接管外部排查".into()),
                agent: AgentSpec {
                    agent: AgentId("claude".into()),
                    model: None,
                    thinking: None,
                },
                session_ref: "ext-claude-42".into(),
                workdir: Some("/work/wd/.worktrees/feat-a".into()),
                node: Some(DeviceId("node_a".into())),
            },
        )
        .await,
    )
    .result
    else {
        panic!("expected ThreadCreated");
    };

    let Reply::Ok {
        result: QueryResult::ThreadGet(thread),
    } = c.query(Query::ThreadGet { lane: lane.clone() }).await
    else {
        panic!("expected ThreadGet");
    };
    assert_eq!(thread.session_ref.as_deref(), Some("ext-claude-42"));
    assert_eq!(
        thread.session_agent.as_ref().map(|a| a.0.as_str()),
        Some("claude")
    );
    assert_eq!(
        thread.session_node.as_ref().map(|n| n.0.as_str()),
        Some("node_a")
    );
    assert_eq!(
        thread.resolved_cwd.as_deref(),
        Some("/work/wd/.worktrees/feat-a")
    );

    // Next attempt (=2) must resume `ext-claude-42` automatically.
    let lane_check = lane.clone();
    let resumed = h
        .api
        .store()
        .write(move |tx| {
            let r = crate::node::launch::resume_ref(
                tx,
                &lane_check,
                &DeviceId("node_a".into()),
                2,
                "{\"agent\":\"claude\"}",
            )?;
            Ok::<_, StoreError>(r)
        })
        .await
        .unwrap();
    assert_eq!(resumed.as_deref(), Some("ext-claude-42"));

    // 2. ThreadRelease succeeds on an idle thread and preserves session_ref for CLI resume.
    written(
        c.write("wd-release", Command::ThreadRelease { lane: lane.clone() })
            .await,
    );
    let Reply::Ok {
        result: QueryResult::ThreadGet(after_release),
    } = c.query(Query::ThreadGet { lane: lane.clone() }).await
    else {
        panic!("expected ThreadGet");
    };
    assert_eq!(after_release.session_ref.as_deref(), Some("ext-claude-42"));

    // 3. Query::NodeExternalSessions round-trips through internally tagged QueryResult cleanly.
    let Reply::Ok {
        result: QueryResult::NodeExternalSessions(reply),
    } = c
        .query(Query::NodeExternalSessions {
            node: None,
            agent: None,
            cwd: None,
            limit: Some(10),
        })
        .await
    else {
        panic!("expected NodeExternalSessions");
    };
    assert!(reply.sessions.is_empty());
}
