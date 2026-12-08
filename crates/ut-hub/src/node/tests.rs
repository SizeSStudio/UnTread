//! Seat state machine (direct, plus a randomized interleaving check of S1/S2/S4/S13) and the node link end
//! to end with a fake node: grant, run delivery, fenced events, `Unsupported`, reconnect across epochs.

use std::sync::Arc;
use std::time::Duration;

use proptest::prelude::*;
use rusqlite::{OptionalExtension, params};
use tempfile::TempDir;
use tokio::sync::mpsc;
use ut_protocol::api::types::*;
use ut_protocol::node::*;

use super::seat::{self, NodeFact, SeatConfig, SeatOut, SlotAgents};
use super::*;
use crate::api::{Api, ApiOptions, HubKeys};
use crate::config::roles::{RoleTable, RolesHandle};
use crate::lane::{
    Dispatcher, DispatcherOptions, InputKind, InputPayload, LaneEvent, LaneSpec, Lanes, MAIN_LANE,
};
use crate::store::{Store, StoreError, StoreOptions};

fn agents() -> SlotAgents {
    SlotAgents {
        primary: AgentSpec {
            agent: AgentId("agy".into()),
            model: None,
        },
        fallback: AgentSpec {
            agent: AgentId("claude-agent-acp".into()),
            model: None,
        },
    }
}

fn probe(agent: &str, headless: bool) -> AgentProbe {
    AgentProbe {
        agent: AgentId(agent.into()),
        version: None,
        ready: true,
        capabilities: AgentCapabilities {
            headless,
            ..AgentCapabilities::default()
        },
        reason: None,
    }
}

fn fact(id: &str, rank: u32, probes: Vec<AgentProbe>) -> NodeFact {
    NodeFact {
        id: DeviceId(id.into()),
        online: true,
        last_heartbeat: 0,
        online_since: Some(0),
        seat_rank: Some(rank),
        probes,
    }
}

fn mac() -> NodeFact {
    fact(
        "mac",
        0,
        vec![probe("agy", false), probe("claude-agent-acp", false)],
    )
}

fn vps() -> NodeFact {
    fact(
        "vps",
        1,
        vec![probe("agy", true), probe("claude-agent-acp", true)],
    )
}

fn open(dir: &TempDir) -> Store {
    Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap()
}

async fn setup() -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    Lanes::new(store.clone())
        .ensure(LaneSpec::main())
        .await
        .unwrap();
    (dir, store)
}

fn tick(store: &Store, now: i64, facts: Vec<NodeFact>, cfg: &SeatConfig) -> Vec<SeatOut> {
    let cfg = cfg.clone();
    store
        .write_blocking(move |tx| {
            seat::tick(tx, now, &facts, &agents(), &cfg).map_err(|e| match e {
                crate::lane::LaneError::Store(s) => s,
                other => StoreError::Io(std::io::Error::other(other.to_string())),
            })
        })
        .unwrap()
}

#[derive(Debug, Clone, PartialEq)]
struct SeatRow {
    epoch: i64,
    phase: String,
    holder: Option<String>,
    slot: String,
    fallback: Option<String>,
}

fn seat_row(store: &Store) -> SeatRow {
    store
        .read_blocking(|c| {
            c.query_row(
                "SELECT epoch, phase, holder_node, slot, fallback_handoff_id FROM seat WHERE role = 'main'",
                [],
                |r| {
                    Ok(SeatRow {
                        epoch: r.get(0)?,
                        phase: r.get(1)?,
                        holder: r.get(2)?,
                        slot: r.get(3)?,
                        fallback: r.get(4)?,
                    })
                },
            )
            .map_err(StoreError::from)
        })
        .unwrap()
}

/// An active run on the main lane under `epoch`, with one input and one bridge token.
fn busy(store: &Store, id: &str, epoch: i64) {
    let id = id.to_owned();
    store
        .write_blocking(move |tx| {
            tx.execute(
                "INSERT INTO runs(id, lane, attempt, epoch, origin_kind, origin_label, role, agent_json, status,
                                  started_at)
                 VALUES (?1, 'console:main', 0, ?2, 'owner', 'owner@test', 'main', '{\"agent\":\"agy\"}', 'running', 0)",
                params![id, epoch],
            )?;
            tx.execute(
                "INSERT INTO inputs(lane, kind, source, source_msg_id, origin_kind, origin_label, payload_json,
                                    status, run_id, ts)
                 VALUES ('console:main', 'user', 'test', ?1, 'owner', 'owner@test', '{\"text\":\"x\"}',
                         'processing', ?1, 0)",
                [&id],
            )?;
            tx.execute(
                "INSERT INTO bridge_tokens(token_hash, lane, run_id, origin_kind, venue, self_scope, epoch, attempt,
                                           node_id, issued_at, expires_at)
                 VALUES (?1, 'console:main', ?1, 'owner', 'client', 'full', ?2, 0, 'x', 0, 9999999999999)",
                params![id, epoch],
            )?;
            Ok::<_, StoreError>(())
        })
        .unwrap();
}

fn finish(store: &Store, id: &str, head: Option<&str>) {
    let id = id.to_owned();
    let head = head.map(|c| {
        serde_json::to_string(&HeadState {
            repo: "https://example.invalid/demo/app.git".into(),
            branch: Some("main".into()),
            commit: c.into(),
            ahead: 1,
            dirty: vec![],
        })
        .unwrap()
    });
    store
        .write_blocking(move |tx| {
            tx.execute(
                "UPDATE runs SET status = 'done', ended_at = 1, head_json = COALESCE(?2, head_json) WHERE id = ?1",
                params![id, head],
            )?;
            tx.execute(
                "UPDATE inputs SET status = 'done' WHERE run_id = ?1",
                [&id],
            )?;
            Ok::<_, StoreError>(())
        })
        .unwrap();
}

fn one<T: rusqlite::types::FromSql>(store: &Store, sql: &'static str) -> T {
    store
        .read_blocking(move |c| c.query_row(sql, [], |r| r.get(0)).map_err(StoreError::from))
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn mac_lost_goes_to_vps_and_comes_back_at_the_turn_boundary() {
    let (_d, store) = setup().await;
    let cfg = SeatConfig::default();
    tokio::task::spawn_blocking(move || {
        // T1: both online → the Mac (rank 0) gets the seat.
        let outs = tick(&store, 1_000, vec![mac(), vps()], &cfg);
        assert!(matches!(&outs[..], [SeatOut::Grant { node, grant }] if node.0 == "mac" && grant.epoch == 1));
        busy(&store, "r1", 1);

        // E1 → T2: the Mac goes quiet for > 60 s; immediate switch, old run fenced, token revoked.
        let mut m = mac();
        m.online = false;
        m.online_since = None;
        let mut v = vps();
        v.last_heartbeat = 61_500;
        let outs = tick(&store, 61_500, vec![m, v.clone()], &cfg);
        assert_eq!(outs.len(), 2);
        assert!(matches!(&outs[0], SeatOut::Revoke { node, epoch: 1 } if node.0 == "mac"));
        assert!(matches!(&outs[1], SeatOut::Grant { node, grant } if node.0 == "vps" && grant.epoch == 2));
        let s = seat_row(&store);
        assert_eq!((s.epoch, s.phase.as_str(), s.holder.as_deref()), (2, "active", Some("vps")));
        let r1: String = one(&store, "SELECT status FROM runs WHERE id = 'r1'");
        assert_eq!(r1, "fenced");
        let input: String = one(&store, "SELECT status FROM inputs WHERE source_msg_id = 'r1'");
        assert_eq!(input, "received", "fenced turn's input goes back to the queue");
        let revoked: Option<String> = one(&store, "SELECT revoke_reason FROM bridge_tokens WHERE run_id = 'r1'");
        assert_eq!(revoked.as_deref(), Some("epoch_changed"));

        // The Mac comes back at 70 s; the VPS is mid-turn.
        busy(&store, "r2", 2);
        let mut m = mac();
        m.online_since = Some(70_000);
        m.last_heartbeat = 70_000;
        v.last_heartbeat = 150_000;
        // Not yet stable (needs 120 s): nothing.
        assert!(tick(&store, 150_000, vec![m.clone(), v.clone()], &cfg).is_empty());
        assert_eq!(seat_row(&store).phase, "active");
        // Stable, but the VPS is busy: drain, no epoch change yet (S5).
        m.last_heartbeat = 190_000;
        v.last_heartbeat = 190_000;
        assert!(tick(&store, 190_000, vec![m.clone(), v.clone()], &cfg).is_empty());
        let s = seat_row(&store);
        assert_eq!((s.epoch, s.phase.as_str()), (2, "draining"));
        // Turn ends → T6 back to the Mac with the reverse handoff.
        finish(&store, "r2", Some("c2"));
        let outs = tick(&store, 191_000, vec![m, v], &cfg);
        assert!(matches!(&outs[1], SeatOut::Grant { node, grant } if node.0 == "mac" && grant.epoch == 3));
        let s = seat_row(&store);
        assert_eq!((s.epoch, s.phase.as_str(), s.holder.as_deref()), (3, "active", Some("mac")));
        let reasons: Vec<String> = store
            .read_blocking(|c| {
                c.prepare("SELECT reason FROM seat_handoffs ORDER BY to_epoch")?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(StoreError::from)
            })
            .unwrap();
        assert_eq!(reasons, ["vacant_filled", "holder_lost", "preferred_back"]);
        // The new segment on the Mac records where the VPS left off.
        let base: Option<String> =
            one(&store, "SELECT base_commit FROM exec_segments WHERE epoch = 3 AND lane = 'console:main'");
        assert_eq!(base.as_deref(), Some("c2"));
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn draining_target_drop_stays_put() {
    let (_d, store) = setup().await;
    let cfg = SeatConfig::default();
    tokio::task::spawn_blocking(move || {
        // Only the VPS at first.
        let mut v = vps();
        tick(&store, 0, vec![v.clone()], &cfg);
        busy(&store, "r1", 1);
        let mut m = mac();
        m.online_since = Some(1_000);
        m.last_heartbeat = 130_000;
        v.last_heartbeat = 130_000;
        tick(&store, 130_000, vec![m.clone(), v.clone()], &cfg);
        assert_eq!(seat_row(&store).phase, "draining");
        // T7: the Mac drops before the turn ends.
        m.online = false;
        m.online_since = None;
        tick(&store, 131_000, vec![m, v], &cfg);
        let s = seat_row(&store);
        assert_eq!(
            (s.epoch, s.phase.as_str(), s.holder.as_deref()),
            (1, "active", Some("vps"))
        );
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn fallback_then_vacant_then_primary_creates_one_review() {
    let (_d, store) = setup().await;
    let cfg = SeatConfig::default();
    tokio::task::spawn_blocking(move || {
        // A finished run left HEAD at `base1` before anything.
        busy(&store, "r0", 0);
        finish(&store, "r0", Some("base1"));
        // Only a VPS that runs Claude: T1 straight into fallback starts a fallback period (S13).
        let only_claude = fact("vps", 1, vec![probe("claude-agent-acp", true)]);
        tick(&store, 0, vec![only_claude.clone()], &cfg);
        let s = seat_row(&store);
        assert_eq!(s.slot, "fallback");
        assert!(s.fallback.is_some());
        let period = s.fallback.clone();
        // Work happens; HEAD moves to `head2`.
        busy(&store, "r1", 1);
        finish(&store, "r1", Some("head2"));
        // T3: the VPS is lost and nobody can take over → vacant, period kept.
        let mut gone = only_claude.clone();
        gone.online = false;
        gone.online_since = None;
        tick(&store, 61_000, vec![gone.clone()], &cfg);
        let s = seat_row(&store);
        assert_eq!((s.phase.as_str(), s.epoch), ("vacant", 2));
        assert_eq!(s.fallback, period);
        // T1 into primary on the Mac: one review for (lane, repo), period cleared.
        let mut m = mac();
        m.last_heartbeat = 70_000;
        m.online_since = Some(70_000);
        tick(&store, 70_000, vec![m.clone(), gone.clone()], &cfg);
        let s = seat_row(&store);
        assert_eq!((s.slot.as_str(), s.fallback), ("primary", None));
        let (n, base, head): (i64, String, String) = store
            .read_blocking(|c| {
                c.query_row(
                    "SELECT COUNT(*), MIN(base_commit), MIN(head_commit) FROM reviews",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(StoreError::from)
            })
            .unwrap();
        assert_eq!((n, base.as_str(), head.as_str()), (1, "base1", "head2"));
        // A repeated tick changes nothing (S6).
        assert!(tick(&store, 71_000, vec![m, gone], &cfg).is_empty());
        let n: i64 = one(&store, "SELECT COUNT(*) FROM reviews");
        assert_eq!(n, 1);
    })
    .await
    .unwrap();
}

// ---------------------------------------------------------------- randomized interleavings

#[derive(Debug, Clone)]
enum Op {
    Connect(usize),
    Disconnect(usize),
    Beat(usize),
    Advance(i64),
    StartRun,
    EndRun,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0usize..3).prop_map(Op::Connect),
        (0usize..3).prop_map(Op::Disconnect),
        (0usize..3).prop_map(Op::Beat),
        (1i64..90_000).prop_map(Op::Advance),
        Just(Op::StartRun),
        Just(Op::EndRun),
    ]
}

fn check_invariants(store: &Store) -> Result<(), TestCaseError> {
    let s = seat_row(store);
    let to: Vec<(i64, i64)> = store
        .read_blocking(|c| {
            c.prepare("SELECT from_epoch, to_epoch FROM seat_handoffs ORDER BY to_epoch")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(StoreError::from)
        })
        .unwrap();
    // S1: every epoch step has exactly one handoff, contiguous, each +1.
    prop_assert_eq!(to.len() as i64, s.epoch);
    for (i, (from, to)) in to.iter().enumerate() {
        prop_assert_eq!(*to, i as i64 + 1);
        prop_assert_eq!(*from, *to - 1);
    }
    // S2 / S4: no active seat-lane run under an old epoch; at most one active run per lane.
    let stale: i64 = one(
        store,
        "SELECT COUNT(*) FROM runs WHERE status IN ('starting', 'running') AND epoch IS NOT NULL
           AND epoch <> (SELECT epoch FROM seat WHERE role = 'main')",
    );
    prop_assert_eq!(stale, 0);
    let dup: i64 = one(
        store,
        "SELECT COUNT(*) FROM (SELECT lane FROM runs WHERE status IN ('starting', 'running')
                               GROUP BY lane HAVING COUNT(*) > 1)",
    );
    prop_assert_eq!(dup, 0);
    // S9: no live token from an old epoch.
    let live_old: i64 = one(
        store,
        "SELECT COUNT(*) FROM bridge_tokens WHERE revoked_at IS NULL AND epoch IS NOT NULL
           AND epoch <> (SELECT epoch FROM seat WHERE role = 'main')",
    );
    prop_assert_eq!(live_old, 0);
    // S13: holding the primary slot means no open fallback period.
    if s.phase != "vacant" && s.slot == "primary" {
        prop_assert!(s.fallback.is_none());
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

    #[test]
    fn seat_invariants_hold_under_random_interleavings(ops in prop::collection::vec(op(), 1..60)) {
        let dir = TempDir::new().unwrap();
        let store = open(&dir);
        store
            .write_blocking(|tx| crate::lane::ensure_lane(tx, &LaneSpec::main()).map(|_| ()).map_err(|e| match e {
                crate::lane::LaneError::Store(s) => s,
                o => StoreError::Io(std::io::Error::other(o.to_string())),
            }))
            .unwrap();
        let cfg = SeatConfig::default();
        let mut nodes = vec![
            fact("n0", 0, vec![probe("agy", false)]),
            fact("n1", 1, vec![probe("agy", true), probe("claude-agent-acp", true)]),
            fact("n2", 2, vec![probe("claude-agent-acp", true)]),
        ];
        for n in &mut nodes {
            n.online = false;
            n.online_since = None;
        }
        let mut now = 0i64;
        let mut runs = 0;
        // Creates the seat row (vacant).
        tick(&store, now, nodes.clone(), &cfg);
        for op in ops {
            match op {
                Op::Connect(i) if !nodes[i].online => {
                    nodes[i].online = true;
                    nodes[i].online_since = Some(now);
                    nodes[i].last_heartbeat = now;
                }
                Op::Disconnect(i) => {
                    nodes[i].online = false;
                    nodes[i].online_since = None;
                }
                Op::Beat(i) if nodes[i].online => nodes[i].last_heartbeat = now,
                Op::Advance(ms) => {
                    now += ms;
                    // Online nodes keep beating unless the op sequence says otherwise.
                    for n in nodes.iter_mut().filter(|n| n.online) {
                        if ms < 30_000 {
                            n.last_heartbeat = now;
                        }
                    }
                }
                Op::StartRun => {
                    let s = seat_row(&store);
                    let active: i64 = one(&store, "SELECT COUNT(*) FROM runs WHERE status IN ('starting', 'running')");
                    if s.phase == "active" && active == 0 {
                        runs += 1;
                        busy(&store, &format!("p{runs}"), s.epoch);
                    }
                }
                Op::EndRun => {
                    let id: Option<String> = store
                        .read_blocking(|c| c.query_row(
                            "SELECT id FROM runs WHERE status IN ('starting', 'running')", [], |r| r.get(0),
                        ).optional().map_err(StoreError::from))
                        .unwrap();
                    if let Some(id) = id {
                        finish(&store, &id, Some(&format!("h{now}")));
                    }
                }
                _ => {}
            }
            tick(&store, now, nodes.clone(), &cfg);
            check_invariants(&store)?;
        }
    }
}

// ---------------------------------------------------------------- end to end with a fake node

struct Rig {
    _dir: TempDir,
    store: Store,
    lanes: Lanes,
    hub: NodeHub,
}

async fn rig() -> Rig {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let lanes = Lanes::new(store.clone());
    lanes.ensure(LaneSpec::main()).await.unwrap();
    let roles = RolesHandle::fixed(RoleTable::defaults());
    let opts = NodeOptions {
        tick: Duration::from_millis(50),
        seat: SeatConfig {
            takeover_ms: 400,
            ..SeatConfig::default()
        },
        ..NodeOptions::default()
    };
    let hub = NodeHub::new(store.clone(), lanes.clone(), roles.clone(), opts);
    let api = Api::builder(
        store.clone(),
        lanes.clone(),
        roles.clone(),
        HubKeys::generate().unwrap(),
        ApiOptions::new(dir.path().join("blobs")),
    )
    .nodes(Arc::new(hub.clone()))
    .build();
    hub.attach(api);
    hub.spawn_ticker();
    Dispatcher::new(
        lanes.clone(),
        roles,
        Arc::new(hub.clone()),
        DispatcherOptions {
            restart_grace: Duration::from_secs(3600),
            idle_tick: Duration::from_millis(200),
        },
    )
    .spawn();
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO devices(id, public_key, name, platform, role, seat_rank, created_at)
                 VALUES ('dev_mac', 'pk-mac', 'Test Mac', 'macos', 'node', 0, 0)",
                [],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    Rig {
        _dir: dir,
        store,
        lanes,
        hub,
    }
}

struct FakeNode {
    frames: mpsc::Sender<NodeFrame>,
    out: mpsc::Receiver<HubToNode>,
}

fn connect(hub: &NodeHub, epoch_seen: Option<Epoch>) -> FakeNode {
    let (ftx, frx) = mpsc::channel(64);
    let (otx, orx) = mpsc::channel(64);
    let mut version = crate::api::hub_version();
    version.component = Component::Node;
    let conn = crate::api::NodeConn {
        device: DeviceId("dev_mac".into()),
        hello: NodeHello {
            hello: ChannelHello {
                protocol: ut_protocol::PROTOCOL_VERSION,
                version,
                expect_hub: None,
            },
            platform: "macos".into(),
            agents: vec![probe("agy", false)],
            sessions: vec![],
            epoch_seen,
            rules_hash: None,
        },
        frames: frx,
        out: otx,
    };
    tokio::spawn(crate::api::NodeEntry::serve(hub, conn));
    FakeNode {
        frames: ftx,
        out: orx,
    }
}

impl FakeNode {
    async fn next(&mut self) -> HubToNode {
        tokio::time::timeout(Duration::from_secs(5), self.out.recv())
            .await
            .expect("timed out waiting for the hub")
            .expect("link closed")
    }

    async fn command(&mut self) -> NodeCommand {
        loop {
            if let HubToNode::Command(c) = self.next().await {
                return c;
            }
        }
    }

    async fn send(&self, f: NodeFrame) {
        self.frames.send(f).await.unwrap();
    }

    async fn event(&self, fence: &Fence, seq: u64, event: AgentEvent) {
        self.send(NodeFrame::Event(AgentEventFrame {
            fence: fence.clone(),
            seq,
            ts: 1,
            event,
        }))
        .await;
    }
}

async fn wait_for<T>(store: &Store, sql: &'static str, want: T)
where
    T: PartialEq + std::fmt::Debug + Send + 'static + rusqlite::types::FromSql,
{
    for _ in 0..100 {
        let got: Option<T> = store
            .read(move |c| {
                c.query_row(sql, [], |r| r.get(0))
                    .optional()
                    .map_err(StoreError::from)
            })
            .await
            .unwrap();
        if got.as_ref() == Some(&want) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{sql} never became {want:?}");
}

fn user(id: &str, text: &str) -> LaneEvent {
    LaneEvent {
        lane: LaneId(MAIN_LANE.into()),
        kind: InputKind::User,
        source: "test".into(),
        source_msg_id: id.into(),
        origin: Origin {
            kind: OriginKind::Owner,
            label: "owner@test".into(),
        },
        device: None,
        payload: InputPayload {
            text: text.into(),
            ..InputPayload::default()
        },
        not_before: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn node_gets_seat_runs_turns_and_reconnects_across_epochs() {
    let r = rig().await;
    let mut node = connect(&r.hub, None);

    // Welcome always carries the global epoch; then the seat is granted.
    let HubToNode::Welcome(w) = node.next().await else {
        panic!("welcome first");
    };
    assert!(w.epoch.is_some());
    assert!(w.lease_ms < 60_000);
    let grant = loop {
        if let NodeCmd::SeatGrant(g) = node.command().await.cmd {
            break g;
        }
    };
    assert_eq!(grant.epoch, 1);
    assert_eq!(grant.slot, AgentSlot::Primary);

    // Heartbeats are acked with the epoch.
    node.send(NodeFrame::Heartbeat(Heartbeat {
        ts: 1,
        sessions: vec![],
    }))
    .await;
    loop {
        if let HubToNode::HeartbeatAck { epoch, .. } = node.next().await {
            assert_eq!(epoch, 1);
            break;
        }
    }

    // An owner message becomes a run delivered as StartSession on the seat holder.
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let cmd = node.command().await;
    let NodeCmd::StartSession(start) = cmd.cmd else {
        panic!("expected StartSession, got {:?}", cmd.cmd);
    };
    let fence = start.fence.clone();
    assert_eq!(fence.epoch, Some(1));
    assert_eq!(fence.attempt, 1);
    assert_eq!(start.mode, SessionMode::Widest);
    assert_eq!(start.input.text, "hello");
    assert!(!start.headless);
    let token_rows: i64 = one(
        &r.store,
        "SELECT COUNT(*) FROM bridge_tokens WHERE revoked_at IS NULL",
    );
    assert_eq!(token_rows, 1);

    node.event(
        &fence,
        1,
        AgentEvent::SessionStarted {
            session_ref: "sess-1".into(),
            resumed: false,
        },
    )
    .await;
    node.event(
        &fence,
        2,
        AgentEvent::MessageChunk {
            item: "a1".into(),
            text: "Hi ".into(),
        },
    )
    .await;
    // An event from an older attempt is dropped.
    let old = Fence {
        attempt: 0,
        ..fence.clone()
    };
    node.event(
        &old,
        3,
        AgentEvent::MessageChunk {
            item: "a1".into(),
            text: "STALE".into(),
        },
    )
    .await;
    node.event(
        &fence,
        3,
        AgentEvent::MessageDone {
            item: "a1".into(),
            text: "Hi there".into(),
        },
    )
    .await;
    node.event(
        &fence,
        4,
        AgentEvent::TurnEnded {
            stop_reason: StopReason::EndTurn,
            snapshot: None,
            head: None,
        },
    )
    .await;
    wait_for(
        &r.store,
        "SELECT status FROM runs ORDER BY started_at LIMIT 1",
        "done".to_owned(),
    )
    .await;
    let text: String = one(
        &r.store,
        "SELECT text FROM run_items WHERE node_item = 'a1'",
    );
    assert_eq!(text, "Hi there");
    let sref: String = one(
        &r.store,
        "SELECT session_ref FROM lane_sessions WHERE attempt = 1",
    );
    assert_eq!(sref, "sess-1");
    let live: i64 = one(
        &r.store,
        "SELECT COUNT(*) FROM bridge_tokens WHERE revoked_at IS NULL",
    );
    assert_eq!(live, 0, "the run's token dies with it");

    // The live session is reused with Prompt; the node answers Unsupported → the run goes back.
    node.send(NodeFrame::Heartbeat(Heartbeat {
        ts: 2,
        sessions: vec![LiveSession {
            fence: fence.clone(),
            session_ref: "sess-1".into(),
            busy: false,
            waiting: false,
        }],
    }))
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    r.lanes.post(user("m2", "again")).await.unwrap();
    let cmd = loop {
        let c = node.command().await;
        if matches!(c.cmd, NodeCmd::Prompt { .. }) {
            break c;
        }
    };
    let NodeCmd::Prompt {
        interject, bridge, ..
    } = &cmd.cmd
    else {
        unreachable!()
    };
    assert!(!interject);
    assert!(bridge.is_some(), "a new run always carries a fresh token");
    node.send(NodeFrame::Result(CommandResult {
        id: cmd.id.clone(),
        outcome: CommandOutcome::Unsupported { reason: None },
    }))
    .await;
    wait_for(
        &r.store,
        "SELECT status FROM inputs WHERE source_msg_id = 'm2'",
        "received".to_owned(),
    )
    .await;

    // The node drops; with no one else the seat goes vacant (epoch 2) after the takeover window.
    drop(node);
    wait_for(&r.store, "SELECT epoch FROM seat WHERE role = 'main'", 2i64).await;
    let phase: String = one(&r.store, "SELECT phase FROM seat WHERE role = 'main'");
    assert_eq!(phase, "vacant");

    // It reconnects having seen epoch 1: Welcome says the epoch moved, so it hands in a StaleReport.
    let mut node = connect(&r.hub, Some(1));
    let HubToNode::Welcome(w) = node.next().await else {
        panic!("welcome");
    };
    assert!(w.epoch.unwrap() >= 2);
    node.send(NodeFrame::StaleReport(StaleReport {
        epoch: 1,
        lane: LaneId(MAIN_LANE.into()),
        turns: vec![],
        unpushed: vec![],
        local_only: vec!["notes.txt".into()],
    }))
    .await;
    // And an event still fenced with epoch 1 changes nothing.
    node.event(
        &fence,
        9,
        AgentEvent::MessageChunk {
            item: "late".into(),
            text: "late".into(),
        },
    )
    .await;
    wait_for(
        &r.store,
        "SELECT json_array_length(stale_json) FROM seat_handoffs WHERE from_epoch = 1",
        1i64,
    )
    .await;
    let late: i64 = one(
        &r.store,
        "SELECT COUNT(*) FROM run_items WHERE node_item = 'late'",
    );
    assert_eq!(late, 0);
}
