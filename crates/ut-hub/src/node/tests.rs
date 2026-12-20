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
            thinking: None,
        },
        fallback: AgentSpec {
            agent: AgentId("claude-agent-acp".into()),
            model: None,
            thinking: None,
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
        models: Vec::new(),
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
        // Dead either way: `end_run` revokes the run's token (`run_ended`) before the epoch sweep would.
        let live: i64 = one(&store, "SELECT COUNT(*) FROM bridge_tokens WHERE run_id = 'r1' AND revoked_at IS NULL");
        assert_eq!(live, 0);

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
    /// agy on node `i` probes ready / not ready (E5 input).
    Agy(usize, bool),
    /// The hub restarts: live connections are re-made now, nodes not seen get the takeover window (T11).
    Restart,
    /// A seat run starts on lane 0 (`console:main`) or 1 (`th_x`, created on first use).
    StartRun(usize),
    /// The active run ends, reporting a head on repo 0 or 1.
    EndRun(usize),
    /// The active run parks on a glance card.
    Card,
    /// A late event fenced with an epoch that is gone.
    OldEvent,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (0usize..3).prop_map(Op::Connect),
        2 => (0usize..3).prop_map(Op::Disconnect),
        2 => (0usize..3).prop_map(Op::Beat),
        4 => (1i64..90_000).prop_map(Op::Advance),
        2 => (0usize..3, any::<bool>()).prop_map(|(i, b)| Op::Agy(i, b)),
        1 => Just(Op::Restart),
        3 => (0usize..2).prop_map(Op::StartRun),
        3 => (0usize..2).prop_map(Op::EndRun),
        1 => Just(Op::Card),
        1 => Just(Op::OldEvent),
    ]
}

const LANES: [&str; 2] = ["console:main", "th_x"];
const REPOS: [&str; 2] = [
    "https://example.invalid/demo/app.git",
    "https://example.invalid/demo/lib.git",
];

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

/// Nodes as the model sees them at `now`: one silent past the takeover time is gone.
fn model_live(nodes: &[NodeFact], now: i64, takeover: i64) -> Vec<NodeFact> {
    nodes
        .iter()
        .map(|n| {
            let mut n = n.clone();
            if now - n.last_heartbeat > takeover {
                n.online = false;
                n.online_since = None;
            }
            n
        })
        .collect()
}

/// The model's view of who may hold what, computed from the facts alone (not from `seat.rs`).
fn can_run(n: &NodeFact, agent: &str, preferred: bool) -> bool {
    n.online
        && n.seat_rank.is_some()
        && n.probes
            .iter()
            .any(|p| p.agent.0 == agent && p.ready && (preferred || p.capabilities.headless))
}

fn model_preferred(nodes: &[NodeFact]) -> Option<&NodeFact> {
    let mut v: Vec<&NodeFact> = nodes.iter().filter(|n| n.seat_rank.is_some()).collect();
    v.sort_by(|a, b| (a.seat_rank, &a.id.0).cmp(&(b.seat_rank, &b.id.0)));
    v.into_iter()
        .find(|n| can_run(n, "agy", true) || can_run(n, "claude-agent-acp", true))
}

fn agent_for(slot: &str) -> &'static str {
    if slot == "primary" {
        "agy"
    } else {
        "claude-agent-acp"
    }
}

#[derive(Debug, Clone)]
struct Handoff {
    id: String,
    reason: String,
    to_epoch: i64,
    to_node: Option<String>,
    from_slot: String,
    to_slot: String,
}

fn handoffs_after(store: &Store, epoch: i64) -> Vec<Handoff> {
    store
        .read_blocking(move |c| {
            c.prepare(
                "SELECT id, reason, to_epoch, to_node, from_slot, to_slot FROM seat_handoffs
                 WHERE to_epoch > ?1 ORDER BY to_epoch",
            )?
            .query_map([epoch], |r| {
                Ok(Handoff {
                    id: r.get(0)?,
                    reason: r.get(1)?,
                    to_epoch: r.get(2)?,
                    to_node: r.get(3)?,
                    from_slot: r.get(4)?,
                    to_slot: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
        })
        .unwrap()
}

/// A seat run as the launcher would start it: run row, input, token, and the lane's segment (S6).
fn start_seat_run(store: &Store, id: &str, lane: &str, epoch: i64, node: &str, slot: &str) {
    let (id, lane, node, slot) = (
        id.to_owned(),
        lane.to_owned(),
        node.to_owned(),
        slot.to_owned(),
    );
    store
        .write_blocking(move |tx| {
            tx.execute(
                "INSERT INTO runs(id, lane, attempt, epoch, origin_kind, origin_label, role, agent_json, status,
                                  node_id, started_at)
                 VALUES (?1, ?2, 0, ?3, 'owner', 'owner@test', 'main', '{\"agent\":\"agy\"}', 'running', ?4, 0)",
                params![id, lane, epoch, node],
            )?;
            tx.execute(
                "INSERT INTO inputs(lane, kind, source, source_msg_id, origin_kind, origin_label, payload_json,
                                    status, run_id, ts)
                 VALUES (?2, 'user', 'test', ?1, 'owner', 'owner@test', '{\"text\":\"x\"}', 'processing', ?1, 0)",
                params![id, lane],
            )?;
            let slot: AgentSlot = crate::lane::wire_parse(&slot).unwrap();
            seat::ensure_segment(
                tx,
                &LaneId(lane),
                epoch as u64,
                &DeviceId(node),
                slot,
                &agents().get(slot).clone(),
                0,
            )
            .map_err(super::launch::store_err)?;
            Ok::<_, StoreError>(())
        })
        .unwrap();
}

/// `TurnEnded` with a head, as the event path applies it (segment learns the head, run done).
fn end_seat_run(store: &Store, id: &str, lane: &str, epoch: i64, repo: &str, commit: &str) {
    let (id, lane) = (id.to_owned(), lane.to_owned());
    let head = HeadState {
        repo: repo.into(),
        branch: Some("main".into()),
        commit: commit.into(),
        ahead: 1,
        dirty: vec![],
    };
    store
        .write_blocking(move |tx| {
            seat::note_head(tx, &LaneId(lane), epoch as u64, &head)
                .map_err(super::launch::store_err)?;
            tx.execute(
                "UPDATE runs SET status = 'done', ended_at = 1, head_json = ?2 WHERE id = ?1",
                params![id, serde_json::to_string(&head).unwrap()],
            )?;
            tx.execute("UPDATE inputs SET status = 'done' WHERE run_id = ?1", [&id])?;
            Ok::<_, StoreError>(())
        })
        .unwrap();
}

/// Seat-lane work in progress at `now`, by the model's own rule: an active seat run not parked on a card
/// for `drain_wait_ms`.
fn model_busy(store: &Store, now: i64, drain_wait: i64) -> bool {
    store
        .read_blocking(move |c| {
            let n: i64 = c.query_row(
                "SELECT COUNT(*) FROM runs r
                 WHERE r.status = 'running' AND r.epoch IS NOT NULL
                   AND COALESCE((SELECT MIN(created_at) FROM approvals a
                                 WHERE a.run_id = r.id AND a.status = 'pending'), ?1 + 1) > ?1 - ?2",
                params![now, drain_wait],
                |r| r.get(0),
            )?;
            Ok::<_, StoreError>(n > 0)
        })
        .unwrap()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 96, ..ProptestConfig::default() })]

    #[test]
    fn seat_matches_an_independent_model_under_random_interleavings(
        ops in prop::collection::vec(op(), 1..80),
    ) {
        let dir = TempDir::new().unwrap();
        let store = open(&dir);
        store
            .write_blocking(|tx| crate::lane::ensure_lane(tx, &LaneSpec::main()).map(|_| ()).map_err(super::launch::store_err))
            .unwrap();
        let cfg = SeatConfig::default();
        let mut nodes = vec![
            fact("n0", 0, vec![probe("agy", false), probe("claude-agent-acp", false)]),
            fact("n1", 1, vec![probe("agy", true), probe("claude-agent-acp", true)]),
            fact("n2", 2, vec![probe("claude-agent-acp", true)]),
        ];
        for n in &mut nodes {
            n.online = false;
            n.online_since = None;
        }
        let mut now = 0i64;
        let mut n_runs = 0;
        let mut th_x = false;
        let mut ended: Vec<(String, String, i64)> = Vec::new();
        // Model of fallback periods: the open one (its handoff id) and what it touched.
        let mut period: Option<String> = None;
        let mut touched: std::collections::BTreeSet<(String, String)> = Default::default();
        let mut expected_reviews: std::collections::BTreeMap<String, usize> = Default::default();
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
                    for n in nodes.iter_mut().filter(|n| n.online) {
                        if ms < 30_000 {
                            n.last_heartbeat = now;
                        }
                    }
                }
                Op::Agy(i, ready) => {
                    for p in nodes[i].probes.iter_mut().filter(|p| p.agent.0 == "agy") {
                        p.ready = ready;
                    }
                }
                Op::Restart => {
                    for n in nodes.iter_mut() {
                        n.last_heartbeat = now;
                        if n.online {
                            n.online_since = Some(now);
                        }
                    }
                }
                Op::StartRun(l) => {
                    let s = seat_row(&store);
                    let active: i64 = one(&store, "SELECT COUNT(*) FROM runs WHERE status IN ('starting', 'running')");
                    if s.phase == "active" && active == 0 && let Some(h) = s.holder.clone() {
                        if l == 1 && !th_x {
                            let spec = LaneSpec::new("th_x", ut_protocol::api::views::ThreadKind::General,
                                Domain::Personal, RoleName::Main);
                            store.write_blocking(move |tx| crate::lane::ensure_lane(tx, &spec)
                                .map(|_| ()).map_err(super::launch::store_err)).unwrap();
                            th_x = true;
                        }
                        n_runs += 1;
                        start_seat_run(&store, &format!("p{n_runs}"), LANES[l], s.epoch, &h, &s.slot);
                    }
                }
                Op::EndRun(repo) => {
                    let row: Option<(String, String, i64)> = store
                        .read_blocking(|c| c.query_row(
                            "SELECT id, lane, epoch FROM runs WHERE status IN ('starting', 'running')", [],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        ).optional().map_err(StoreError::from))
                        .unwrap();
                    if let Some((id, lane, epoch)) = row {
                        n_runs += 1;
                        end_seat_run(&store, &id, &lane, epoch, REPOS[repo], &format!("h{n_runs}"));
                        if seat_row(&store).slot == "fallback" {
                            touched.insert((lane.clone(), REPOS[repo].to_owned()));
                        }
                        ended.push((id, lane, epoch));
                    }
                }
                Op::Card => {
                    store.write_blocking(move |tx| {
                        tx.execute(
                            "INSERT INTO approvals(id, kind, status, origin_lane, run_id, request_id, attempt, title,
                                                   detail, options_json, created_at)
                             SELECT 'ap_' || id, 'glance', 'pending', lane, id, 'req', 0, 't', 'd', '[]', ?1
                             FROM runs WHERE status = 'running'
                               AND NOT EXISTS (SELECT 1 FROM approvals WHERE id = 'ap_' || runs.id)",
                            [now],
                        )?;
                        Ok::<_, StoreError>(())
                    }).unwrap();
                }
                Op::OldEvent => {
                    let s = seat_row(&store);
                    if s.epoch >= 2 {
                        let fence = Fence {
                            lane: LaneId(MAIN_LANE.into()),
                            run: RunId("p1".into()),
                            attempt: 0,
                            epoch: Some((s.epoch - 1) as u64),
                        };
                        let before: i64 = one(&store, "SELECT COALESCE(SUM(last_event_seq), 0) FROM runs");
                        let got = store.write_blocking(move |tx| crate::lane::accept_event(tx, &fence, 99)
                            .map_err(super::launch::store_err)).unwrap();
                        prop_assert!(matches!(got, crate::lane::Accept::Stale(_)), "old fence accepted");
                        let after: i64 = one(&store, "SELECT COALESCE(SUM(last_event_seq), 0) FROM runs");
                        prop_assert_eq!(before, after);
                    }
                }
                _ => {}
            }

            // --- what the model expects from this tick, from the facts and the row before it
            let before = seat_row(&store);
            let row_stable: i64 = one(&store, "SELECT return_stable_ms FROM seat WHERE role = 'main'");
            let busy = model_busy(&store, now, cfg.drain_wait_ms);
            let silent = before.holder.as_ref().is_some_and(|h| {
                nodes.iter().find(|n| &n.id.0 == h).is_none_or(|n| now - n.last_heartbeat > cfg.takeover_ms)
            });

            tick(&store, now, nodes.clone(), &cfg);
            check_invariants(&store)?;
            let after = seat_row(&store);
            let live = model_live(&nodes, now, cfg.takeover_ms);
            let nodes = &live;
            let new = handoffs_after(&store, before.epoch);

            // E1 exactly when the holder has been silent past the takeover time, and only then.
            if silent {
                prop_assert!(new.first().is_some_and(|h| h.reason == "holder_lost"),
                    "holder silent > {} ms but kept the seat", cfg.takeover_ms);
            }
            for h in &new {
                if h.reason == "holder_lost" {
                    prop_assert!(silent, "holder_lost while the holder was still beating");
                }
                // E3 / E5 land only at a turn boundary (S5).
                if h.reason == "preferred_back" || h.reason == "primary_back" {
                    prop_assert!(!busy, "{} switched mid-turn", h.reason);
                }
                // A new holder can run the slot it got.
                if let Some(n) = &h.to_node {
                    let f = nodes.iter().find(|f| &f.id.0 == n).unwrap();
                    let pref = model_preferred(nodes).is_some_and(|p| &p.id.0 == n);
                    prop_assert!(can_run(f, agent_for(&h.to_slot), pref), "{} can't run {}", n, h.to_slot);
                }
                // Fallback periods, by the model.
                if h.to_slot == "fallback" && h.to_node.is_some() && period.is_none() {
                    period = Some(h.id.clone());
                    touched.clear();
                } else if h.to_slot == "primary" && h.to_node.is_some() && let Some(p) = period.take() {
                    expected_reviews.insert(p, touched.len());
                    touched.clear();
                }
                let _ = (&h.from_slot, h.to_epoch);
            }
            // T1: a vacant seat with a preferred node is filled by it, on agy if it can run it.
            if before.phase == "vacant" && !silent && let Some(p) = model_preferred(nodes) {
                prop_assert_eq!(after.holder.as_deref(), Some(p.id.0.as_str()));
                let want = if can_run(p, "agy", true) { "primary" } else { "fallback" };
                prop_assert_eq!(after.slot.as_str(), want);
            }
            // T5: a tick that changes nothing leaves no seat active on fallback while some node can run agy
            // (a handoff tick may land on fallback via T1's node-first rule; the next tick drains back).
            // Same for a tick that ends a draining (T7 drops the target; T5 re-targets next tick).
            if new.is_empty() && before.phase == "active" && after.phase == "active" && after.slot == "fallback" {
                let pref = model_preferred(nodes).map(|p| p.id.clone());
                prop_assert!(!nodes.iter().any(|n| can_run(n, "agy", Some(&n.id) == pref.as_ref())),
                    "stuck on fallback while agy is ready somewhere");
            }
            // T4: a preferred node stable long enough that can run the current primary slot is drained to.
            if !silent && before.phase == "active" && before.slot == "primary" && new.is_empty()
                && let Some(p) = model_preferred(nodes)
                && before.holder.as_deref() != Some(p.id.0.as_str())
                && p.online_since.is_some_and(|s| now - s >= row_stable)
                && can_run(p, "agy", true)
            {
                let target: Option<String> = one(&store, "SELECT target_node FROM seat WHERE role = 'main'");
                prop_assert!(after.phase == "draining" && target.as_deref() == Some(p.id.0.as_str()),
                    "preferred node stable but not drained to");
            }
        }
        // S6: one review per (lane, repo) the fallback slot touched in each closed period.
        for (period, want) in &expected_reviews {
            let p = period.clone();
            let got: i64 = store.read_blocking(move |c| c.query_row(
                "SELECT COUNT(*) FROM reviews WHERE handoff_id = ?1", [p], |r| r.get(0))
                .map_err(StoreError::from)).unwrap();
            prop_assert_eq!(got as usize, *want, "reviews for period {}", period);
        }
        let total: i64 = one(&store, "SELECT COUNT(*) FROM reviews");
        prop_assert_eq!(total as usize, expected_reviews.values().sum::<usize>());
    }
}

// ---------------------------------------------------------------- end to end with a fake node

struct Rig {
    _dir: TempDir,
    store: Store,
    lanes: Lanes,
    hub: NodeHub,
    opts: NodeOptions,
    /// The hub's ticker and dispatcher; a restart stops them.
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

/// One hub process on `store`: node hub, `/api/v1`, seat ticker, dispatcher.
fn build_hub(
    store: &Store,
    dir: &TempDir,
    opts: NodeOptions,
) -> (NodeHub, Lanes, Vec<tokio::task::JoinHandle<()>>) {
    let lanes = Lanes::new(store.clone());
    let roles = RolesHandle::fixed(RoleTable::defaults());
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
    let ticker = hub.spawn_ticker();
    let dispatcher = Dispatcher::new(
        lanes.clone(),
        roles,
        Arc::new(hub.clone()),
        DispatcherOptions {
            restart_grace: Duration::from_secs(3600),
            idle_tick: Duration::from_millis(200),
            orphan_sweep: None,
        },
    )
    .spawn();
    (hub, lanes, vec![ticker, dispatcher])
}

impl Rig {
    /// A hub restart: the old hub's tasks stop and its memory is gone; a new hub opens the same
    /// database. Drop the fake nodes first (their links belong to the old hub).
    fn restart(&mut self) {
        for t in self.tasks.drain(..) {
            t.abort();
        }
        let (hub, lanes, tasks) = build_hub(&self.store, &self._dir, self.opts.clone());
        self.hub = hub;
        self.lanes = lanes;
        self.tasks = tasks;
    }
}

async fn rig() -> Rig {
    rig_with(NodeOptions::default()).await
}

/// `opts` with test timings (fast tick, 400 ms takeover) unless the test set them. Warming the main lane
/// is off: these fake nodes script every command they expect ([`rig_warm`] turns it on).
async fn rig_with(mut opts: NodeOptions) -> Rig {
    opts.warm_main_lane = false;
    rig_inner(opts).await
}

/// [`rig_with`] with the main lane warmed after a grant (`NodeCmd::WarmSession`).
async fn rig_warm(mut opts: NodeOptions) -> Rig {
    opts.warm_main_lane = true;
    rig_inner(opts).await
}

async fn rig_inner(mut opts: NodeOptions) -> Rig {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    Lanes::new(store.clone())
        .ensure(LaneSpec::main())
        .await
        .unwrap();
    opts.tick = Duration::from_millis(50);
    if opts.seat.takeover_ms == SeatConfig::default().takeover_ms {
        opts.seat.takeover_ms = 400;
    }
    let (hub, lanes, tasks) = build_hub(&store, &dir, opts.clone());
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
        opts,
        tasks,
    }
}

struct FakeNode {
    frames: mpsc::Sender<NodeFrame>,
    out: mpsc::Receiver<HubToNode>,
    /// What the relay session layer pokes after a `Resumed` / re-registration.
    resync: mpsc::Sender<()>,
}

fn connect(hub: &NodeHub, epoch_seen: Option<Epoch>) -> FakeNode {
    connect_as(
        hub,
        "dev_mac",
        vec![probe("agy", false)],
        epoch_seen,
        vec![],
    )
}

fn connect_as(
    hub: &NodeHub,
    device: &str,
    agents: Vec<AgentProbe>,
    epoch_seen: Option<Epoch>,
    sessions: Vec<LiveSession>,
) -> FakeNode {
    let (ftx, frx) = mpsc::channel(64);
    let (otx, orx) = mpsc::channel(64);
    let (rtx, rrx) = mpsc::channel(1);
    let mut version = crate::api::hub_version();
    version.component = Component::Node;
    let conn = crate::api::NodeConn {
        device: DeviceId(device.into()),
        hello: NodeHello {
            hello: ChannelHello {
                protocol: ut_protocol::PROTOCOL_VERSION,
                version,
                expect_hub: None,
            },
            platform: "macos".into(),
            agents,
            sessions,
            epoch_seen,
            rules_hash: None,
        },
        frames: frx,
        out: otx,
        resync: rrx,
    };
    tokio::spawn(crate::api::NodeEntry::serve(hub, conn));
    FakeNode {
        frames: ftx,
        out: orx,
        resync: rtx,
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
            resolved_cwd: None,
            agent: None,
            config_status: None,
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
            changed_during_review: vec![],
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
            warm: false,
            agent: None,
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

// ---------------------------------------------------------------- review regressions (#368)

async fn add_node(store: &Store, id: &str, rank: i64) {
    let id = id.to_owned();
    store
        .write(move |tx| {
            tx.execute(
                "INSERT OR IGNORE INTO devices(id, public_key, name, platform, role, seat_rank, created_at)
                 VALUES (?1, 'pk-' || ?1, 'Test node', 'linux', 'node', ?2, 0)",
                params![id, rank],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
}

async fn val<T>(store: &Store, sql: String) -> T
where
    T: Send + 'static + rusqlite::types::FromSql,
{
    store
        .read(move |c| {
            c.query_row(&sql, [], |r| r.get(0))
                .map_err(StoreError::from)
        })
        .await
        .unwrap()
}

async fn eventually(store: &Store, sql: &str, want: i64) {
    for _ in 0..100 {
        if val::<i64>(store, sql.to_owned()).await == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{sql} never became {want}");
}

impl FakeNode {
    async fn granted(&mut self) -> SeatGrant {
        loop {
            if let NodeCmd::SeatGrant(g) = self.command().await.cmd {
                return g;
            }
        }
    }

    /// Next `StartSession` (skipping other commands): `(command id, start)`.
    async fn start(&mut self) -> (String, StartSession) {
        loop {
            let c = self.command().await;
            if let NodeCmd::StartSession(s) = c.cmd {
                return (c.id, *s);
            }
        }
    }

    async fn beat(&self, sessions: Vec<LiveSession>) {
        self.send(NodeFrame::Heartbeat(Heartbeat { ts: 1, sessions }))
            .await;
    }

    /// Next `HeartbeatAck` that lists at least one run cursor.
    async fn cursors(&mut self) -> Vec<RunCursor> {
        loop {
            if let HubToNode::HeartbeatAck { runs, .. } = self.next().await
                && !runs.is_empty()
            {
                return runs;
            }
        }
    }

    /// Commands that arrive within `ms`.
    async fn commands_within(&mut self, ms: u64) -> Vec<NodeCmd> {
        let mut v = Vec::new();
        let until = tokio::time::Instant::now() + Duration::from_millis(ms);
        while let Ok(Some(f)) = tokio::time::timeout_at(until, self.out.recv()).await {
            if let HubToNode::Command(c) = f {
                v.push(c.cmd);
            }
        }
        v
    }
}

fn session(fence: &Fence, busy: bool) -> LiveSession {
    LiveSession {
        fence: fence.clone(),
        session_ref: "sess".into(),
        busy,
        waiting: false,
        warm: false,
        agent: None,
    }
}

/// Short command / retry timings; a long takeover so a fake node that doesn't beat keeps the seat.
fn fast() -> NodeOptions {
    NodeOptions {
        heartbeat_ms: 100,
        ack_ms: 400,
        retry_base_ms: 100,
        retry_cap_ms: 200,
        seat: SeatConfig {
            takeover_ms: 30_000,
            ..SeatConfig::default()
        },
        ..NodeOptions::default()
    }
}

/// Heartbeats every 100 ms until the node's frame channel closes (a node that stays fresh).
fn keep_beating(node: &FakeNode) -> tokio::task::JoinHandle<()> {
    let frames = node.frames.clone();
    tokio::spawn(async move {
        loop {
            let hb = NodeFrame::Heartbeat(Heartbeat {
                ts: 1,
                sessions: vec![],
            });
            if frames.send(hb).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
}

/// Live test 12-10 (reproduced): a session still starting (not answered, not listed yet) is not
/// carried over by heartbeats; it gets the `ack_ms` deadline instead.
#[tokio::test(flavor = "multi_thread")]
async fn a_starting_run_is_not_lost_to_heartbeats() {
    let r = rig_with(NodeOptions {
        ack_ms: 10_000,
        ..fast()
    })
    .await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let (_id, s) = node.start().await;
    for _ in 0..6 {
        node.beat(vec![]).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let dropped: i64 = val(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE stop_reason = 'node_dropped_run'".into(),
    )
    .await;
    assert_eq!(dropped, 0, "a starting run was carried over");
    // The session starts late; its events land on the same run.
    node.event(&s.fence, 1, chunk_ev("a")).await;
    node.event(&s.fence, 2, tool_ev()).await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM run_items WHERE node_item = 't'",
        1,
    )
    .await;
}

/// Must-fix 2 (reproduced): a run command the node never answers no longer wedges the lane.
#[tokio::test(flavor = "multi_thread")]
async fn an_unanswered_run_command_goes_back_and_is_redelivered() {
    let r = rig_with(fast()).await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let (_id, first) = node.start().await;
    // Silence: no result, no event.
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE stop_reason = 'no_answer'",
        1,
    )
    .await;
    let (_id, again) = node.start().await;
    assert_eq!(again.input.text, "hello");
    assert_ne!(again.fence.run, first.fence.run);
}

/// Must-fix 2: a run the node stops listing is carried over; a session idle while its run stays open
/// closes the run; a relay resync gets the resend cursors at once.
#[tokio::test(flavor = "multi_thread")]
async fn dropped_and_idle_runs_are_settled_and_resync_sends_cursors() {
    let r = rig_with(fast()).await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let (_id, s) = node.start().await;
    node.event(
        &s.fence,
        1,
        AgentEvent::SessionStarted {
            session_ref: "sess".into(),
            resumed: false,
            resolved_cwd: None,
            agent: None,
            config_status: None,
        },
    )
    .await;
    wait_for(
        &r.store,
        "SELECT session_ref FROM lane_sessions WHERE session_ref IS NOT NULL",
        "sess".to_owned(),
    )
    .await;
    // Resync from the relay: the hub says where it is for this run.
    node.resync.send(()).await.unwrap();
    let c = node.cursors().await;
    assert_eq!(
        c,
        vec![RunCursor {
            run: s.fence.run.clone(),
            last_event_seq: 1
        }]
    );
    // Two heartbeats without it: lost. It had started, so the work continues instead of re-running.
    node.beat(vec![]).await;
    node.beat(vec![]).await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE stop_reason = 'node_dropped_run'",
        1,
    )
    .await;
    let m1: String = val(
        &r.store,
        "SELECT status FROM inputs WHERE source_msg_id = 'm1'".into(),
    )
    .await;
    assert_eq!(m1, "done");
    let (_id, cont) = node.start().await;
    assert!(
        cont.input.text.starts_with("[UnTread]"),
        "{}",
        cont.input.text
    );
    assert!(cont.input.text.contains("hello"));
    // This one runs, then the node's session sits idle twice with the run still open: closed as done.
    node.event(
        &cont.fence,
        1,
        AgentEvent::SessionStarted {
            session_ref: "sess2".into(),
            resumed: false,
            resolved_cwd: None,
            agent: None,
            config_status: None,
        },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    node.beat(vec![session(&cont.fence, false)]).await;
    node.beat(vec![session(&cont.fence, false)]).await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE stop_reason = 'turn_end_lost' AND status = 'done'",
        1,
    )
    .await;
}

/// Must-fix 3 + same-batch 8: a fenced turn continues as a "continue" input; events for it afterwards
/// make the hub tell the node to stop, once.
#[tokio::test(flavor = "multi_thread")]
async fn fenced_turn_continues_and_late_events_draw_one_cancel() {
    let r = rig_with(fast()).await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    r.lanes
        .post(user("m1", "refactor the parser"))
        .await
        .unwrap();
    let (_id, s) = node.start().await;
    node.event(
        &s.fence,
        1,
        AgentEvent::MessageChunk {
            item: "a".into(),
            text: "working".into(),
        },
    )
    .await;
    node.event(
        &s.fence,
        2,
        AgentEvent::TurnEnded {
            stop_reason: StopReason::Fenced,
            snapshot: None,
            head: None,
            changed_during_review: vec![],
        },
    )
    .await;
    let (_id, cont) = node.start().await;
    assert!(cont.input.text.contains("## Original request"));
    assert!(cont.input.text.contains("refactor the parser"));
    let continues: i64 = val(
        &r.store,
        "SELECT COUNT(*) FROM inputs WHERE source = 'hub' AND json_extract(payload_json, '$.exclusive') = 1"
            .into(),
    )
    .await;
    assert_eq!(continues, 1);
    // The node keeps talking about the ended run: one Cancel, not one per event.
    for seq in 3..6 {
        node.event(
            &s.fence,
            seq,
            AgentEvent::MessageChunk {
                item: "a".into(),
                text: "more".into(),
            },
        )
        .await;
    }
    let cancels = node
        .commands_within(500)
        .await
        .into_iter()
        .filter(|c| matches!(c, NodeCmd::Cancel { fence } if fence.run == s.fence.run))
        .count();
    assert_eq!(cancels, 1);
}

/// Same-batch 9 (reproduced): streaming chunks don't each take a write transaction.
#[tokio::test(flavor = "multi_thread")]
async fn streaming_chunks_are_batched_and_flushed_before_the_next_event() {
    let r = rig_with(NodeOptions {
        flush_ms: 60_000,
        ..fast()
    })
    .await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let (_id, s) = node.start().await;
    let chunk = |t: &str| AgentEvent::MessageChunk {
        item: "a".into(),
        text: t.into(),
    };
    node.event(&s.fence, 1, chunk("a")).await;
    wait_for(
        &r.store,
        "SELECT text FROM run_items WHERE node_item = 'a'",
        "a".to_owned(),
    )
    .await;
    // Let the first event's own follow-up writes (ack, status) land before taking the baseline: on a
    // loaded CI runner one landed inside the window below and looked like a chunk write.
    let mut log_before: i64 = val(&r.store, "SELECT COUNT(*) FROM change_log".into()).await;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let now: i64 = val(&r.store, "SELECT COUNT(*) FROM change_log".into()).await;
        if now == log_before {
            break;
        }
        log_before = now;
    }
    for seq in 2..50 {
        node.event(&s.fence, seq, chunk("b")).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let log_after: i64 = val(&r.store, "SELECT COUNT(*) FROM change_log".into()).await;
    assert_eq!(log_before, log_after, "48 chunks wrote nothing");
    let text: String = val(
        &r.store,
        "SELECT text FROM run_items WHERE node_item = 'a'".into(),
    )
    .await;
    assert_eq!(text, "a");
    // The next non-chunk event flushes first, so the timeline keeps its order.
    node.event(
        &s.fence,
        50,
        AgentEvent::ToolCall {
            item: "t".into(),
            title: "read".into(),
            kind: None,
            input_summary: None,
            locations: vec![],
        },
    )
    .await;
    wait_for(
        &r.store,
        "SELECT text FROM run_items WHERE node_item = 'a'",
        format!("a{}", "b".repeat(48)),
    )
    .await;
    // …and the event after the chunks is applied, not refused as a gap (wiring ② M1).
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM run_items WHERE node_item = 't'",
        1,
    )
    .await;
}

fn chunk_ev(text: &str) -> AgentEvent {
    AgentEvent::MessageChunk {
        item: "a".into(),
        text: text.into(),
    }
}

fn tool_ev() -> AgentEvent {
    AgentEvent::ToolCall {
        item: "t".into(),
        title: "read".into(),
        kind: None,
        input_summary: None,
        locations: vec![],
    }
}

fn turn_end_ev() -> AgentEvent {
    AgentEvent::TurnEnded {
        stop_reason: StopReason::EndTurn,
        snapshot: None,
        head: None,
        changed_during_review: vec![],
    }
}

async fn run_seq(store: &Store, run: &RunId) -> i64 {
    val(
        store,
        format!("SELECT last_event_seq FROM runs WHERE id = '{}'", run.0),
    )
    .await
}

/// Wiring ② M1 (reproduced in review): chunks taken in memory used to leave the database cursor
/// behind, so the strict `last + 1` refused the next tool call and turn end forever.
#[tokio::test(flavor = "multi_thread")]
async fn streamed_chunks_then_tool_call_and_turn_end_all_land() {
    let r = rig_with(NodeOptions {
        flush_ms: 60_000,
        ..fast()
    })
    .await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let (_id, s) = node.start().await;
    node.event(&s.fence, 1, chunk_ev("a")).await;
    wait_for(
        &r.store,
        "SELECT text FROM run_items WHERE node_item = 'a'",
        "a".to_owned(),
    )
    .await;
    for seq in 2..=4 {
        node.event(&s.fence, seq, chunk_ev("b")).await;
    }
    node.event(&s.fence, 5, tool_ev()).await;
    node.event(&s.fence, 6, turn_end_ev()).await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM run_items WHERE node_item = 't'",
        1,
    )
    .await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE status = 'done'",
        1,
    )
    .await;
    assert_eq!(run_seq(&r.store, &s.fence.run).await, 6);
    let text: String = val(
        &r.store,
        "SELECT text FROM run_items WHERE node_item = 'a'".into(),
    )
    .await;
    assert_eq!(text, "abbb");
}

/// Wiring ② M1 + M2: the cursor the node gets is what the database holds, so a hub restart in the
/// middle of a stream loses nothing: the node resends from that cursor and the turn completes.
#[tokio::test(flavor = "multi_thread")]
async fn hub_restart_mid_stream_resends_from_the_persisted_cursor() {
    let mut r = rig_with(NodeOptions {
        flush_ms: 60_000,
        ..fast()
    })
    .await;
    let mut node = connect(&r.hub, None);
    let grant = node.granted().await;
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let (_id, s) = node.start().await;
    node.event(&s.fence, 1, chunk_ev("a")).await;
    wait_for(
        &r.store,
        "SELECT text FROM run_items WHERE node_item = 'a'",
        "a".to_owned(),
    )
    .await;
    for seq in 2..=4 {
        node.event(&s.fence, seq, chunk_ev("b")).await;
    }
    // Chunks 2–4 are only in memory: the cursor the node is told stays at what's written.
    node.beat(vec![session(&s.fence, true)]).await;
    let c = node.cursors().await;
    assert_eq!(c[0].last_event_seq, 1, "cursor = persisted, not seen");

    drop(node);
    r.restart();
    let mut node = connect_as(
        &r.hub,
        "dev_mac",
        vec![probe("agy", false)],
        Some(grant.epoch),
        vec![session(&s.fence, true)],
    );
    let HubToNode::Welcome(w) = node.next().await else {
        panic!("welcome first");
    };
    assert_eq!(
        w.runs,
        vec![RunCursor {
            run: s.fence.run.clone(),
            last_event_seq: 1
        }]
    );
    // The node resends past the cursor, then carries on.
    for seq in 2..=4 {
        node.event(&s.fence, seq, chunk_ev("b")).await;
    }
    node.event(&s.fence, 5, tool_ev()).await;
    node.event(&s.fence, 6, turn_end_ev()).await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE status = 'done'",
        1,
    )
    .await;
    assert_eq!(run_seq(&r.store, &s.fence.run).await, 6);
    let text: String = val(
        &r.store,
        "SELECT text FROM run_items WHERE node_item = 'a'".into(),
    )
    .await;
    assert_eq!(text, "abbb", "each chunk exactly once");
    let tools: i64 = val(
        &r.store,
        "SELECT COUNT(*) FROM run_items WHERE node_item = 't'".into(),
    )
    .await;
    assert_eq!(tools, 1);
}

/// Wiring ② M2: a range the node can't resend is skipped with a visible notice, never stalls the run;
/// a report that starts past a hole is not taken until the hole is filled.
#[tokio::test(flavor = "multi_thread")]
async fn events_lost_records_a_notice_and_moves_the_cursor() {
    let r = rig_with(fast()).await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let (_id, s) = node.start().await;
    node.event(&s.fence, 1, chunk_ev("a")).await;
    let lost = |from, to| {
        NodeFrame::EventsLost(EventsLost {
            fence: s.fence.clone(),
            from_seq: from,
            to_seq: to,
            reason: EventsLostReason::BufferFull,
        })
    };
    // 3..4 while 2 is still missing: not taken.
    node.send(lost(3, 4)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(run_seq(&r.store, &s.fence.run).await, 1);
    node.send(lost(2, 4)).await;
    node.event(&s.fence, 5, tool_ev()).await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM run_items WHERE node_item = 't'",
        1,
    )
    .await;
    let notice: String = val(
        &r.store,
        "SELECT text FROM run_items WHERE kind = 'notice'".into(),
    )
    .await;
    assert!(notice.contains("丢了 3 条事件"), "{notice}");
    assert_eq!(run_seq(&r.store, &s.fence.run).await, 5);
    // A repeat is a no-op.
    node.send(lost(2, 4)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM run_items WHERE kind = 'notice'",
        1,
    )
    .await;
}

/// Wiring ② M2: a node that never fills a gap (old build, bug) doesn't stall the run either: past
/// `GAP_GIVE_UP_BEATS` heartbeat periods the hub records the loss itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_gap_nobody_fills_is_skipped_after_the_give_up_limit() {
    let r = rig_with(fast()).await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let (_id, s) = node.start().await;
    node.event(&s.fence, 1, chunk_ev("a")).await;
    for _ in 0..80 {
        node.event(&s.fence, 3, tool_ev()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let n: i64 = val(
            &r.store,
            "SELECT COUNT(*) FROM run_items WHERE node_item = 't'".into(),
        )
        .await;
        if n == 1 {
            break;
        }
    }
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM run_items WHERE node_item = 't'",
        1,
    )
    .await;
    let notice: String = val(
        &r.store,
        "SELECT text FROM run_items WHERE kind = 'notice'".into(),
    )
    .await;
    assert!(notice.contains("第 2–2 条"), "{notice}");
}

/// #374 round 2 N1 (reproduced): past the give-up limit, an event from a node that doesn't own the
/// run must not record the owner's gap as lost or move the cursor; the owner's resend still lands.
#[tokio::test(flavor = "multi_thread")]
async fn a_foreign_event_past_the_limit_does_not_skip_the_owners_gap() {
    let r = rig_with(fast()).await;
    add_node(&r.store, "dev_vps", 1).await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    let other = connect_as(&r.hub, "dev_vps", vec![probe("agy", true)], None, vec![]);
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let (_id, s) = node.start().await;
    node.event(&s.fence, 1, chunk_ev("a")).await;
    // The owner's gap opens (2 missing) and stays open past the limit.
    node.event(&s.fence, 3, tool_ev()).await;
    let limit = u64::from(fast().heartbeat_ms) * 40;
    tokio::time::sleep(Duration::from_millis(limit + 500)).await;
    for _ in 0..5 {
        other.event(&s.fence, 999, tool_ev()).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let notices: i64 = val(
        &r.store,
        "SELECT COUNT(*) FROM run_items WHERE kind = 'notice'".into(),
    )
    .await;
    assert_eq!(
        notices, 0,
        "a foreign event recorded the owner's gap as lost"
    );
    assert!(run_seq(&r.store, &s.fence.run).await < 999);
    // The owner fills the gap; nothing was skipped.
    node.event(&s.fence, 2, chunk_ev("b")).await;
    node.event(&s.fence, 3, tool_ev()).await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM run_items WHERE node_item = 't'",
        1,
    )
    .await;
    assert_eq!(run_seq(&r.store, &s.fence.run).await, 3);
}

/// Same-batch 7 (reproduced): a lane no node can take backs off and ends in「等你」, not a 10 s loop.
#[tokio::test(flavor = "multi_thread")]
async fn unplaceable_runs_back_off_then_wait_for_the_owner() {
    let r = rig_with(NodeOptions {
        retry_base_ms: 50,
        retry_cap_ms: 100,
        retry_limit: 2,
        ..fast()
    })
    .await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    let spec = LaneSpec::new(
        "task:t1",
        ut_protocol::api::views::ThreadKind::Task,
        Domain::Work,
        RoleName::Review,
    );
    r.lanes.ensure(spec).await.unwrap();
    r.store
        .write(|tx| {
            tx.execute(
                "UPDATE lanes SET agent_override_json = '{\"agent\":\"nobody\"}' WHERE id = 'task:t1'",
                [],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let mut ev = user("t1", "look");
    ev.lane = LaneId("task:t1".into());
    r.lanes.post(ev).await.unwrap();
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE lane = 'task:t1' AND status = 'interrupted'",
        1,
    )
    .await;
    // Two backed-off retries, then it waits: exactly three attempts, and no more after.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let runs: i64 = val(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE lane = 'task:t1'".into(),
    )
    .await;
    assert_eq!(runs, 3);
}

/// Same-batch 11: only the epoch's holder may hand in a StaleReport; a repeat replaces it; its
/// local-only files reach the handoff text marked「等 Mac」.
#[tokio::test(flavor = "multi_thread")]
async fn stale_reports_are_checked_deduped_and_used() {
    let r = rig().await;
    add_node(&r.store, "dev_vps", 1).await;
    let mut mac = connect(&r.hub, None);
    mac.granted().await;
    let mut vps = connect_as(&r.hub, "dev_vps", vec![probe("agy", true)], None, vec![]);
    let _beat = keep_beating(&vps);
    drop(mac);
    let g = vps.granted().await;
    assert_eq!(g.epoch, 2);
    let report = |files: &[&str]| {
        NodeFrame::StaleReport(StaleReport {
            epoch: 1,
            lane: LaneId(MAIN_LANE.into()),
            turns: vec![],
            unpushed: vec![],
            local_only: files.iter().map(|f| (*f).to_owned()).collect(),
        })
    };
    // Not the holder of epoch 1: ignored.
    vps.send(report(&["forged.txt"])).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let n: i64 = val(
        &r.store,
        "SELECT json_array_length(stale_json) FROM seat_handoffs WHERE from_epoch = 1".into(),
    )
    .await;
    assert_eq!(n, 0);
    let mac = connect(&r.hub, Some(1));
    mac.send(report(&["notes.txt"])).await;
    mac.send(report(&["notes.txt"])).await;
    eventually(
        &r.store,
        "SELECT json_array_length(stale_json) FROM seat_handoffs WHERE from_epoch = 1",
        1,
    )
    .await;
    let local: String = val(
        &r.store,
        "SELECT local_only_json FROM exec_segments WHERE epoch = 2 AND lane = 'console:main'"
            .into(),
    )
    .await;
    assert!(local.contains("notes.txt") && !local.contains("forged"));
    let text = r
        .store
        .write(|tx| super::launch::handoff_text(tx, MAIN_LANE).map_err(StoreError::from))
        .await
        .unwrap()
        .unwrap();
    assert!(
        text.contains("notes.txt") && text.contains("等 Mac"),
        "{text}"
    );
}

/// Stop goes to the node holding the run; removing the holder's device moves the seat at once.
#[tokio::test(flavor = "multi_thread")]
async fn stop_run_reaches_the_node_and_removing_the_holder_frees_the_seat() {
    let r = rig().await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let (_id, s) = node.start().await;
    assert!(crate::api::NodeEntry::stop_run(&r.hub, &s.fence.run));
    let got = loop {
        if let NodeCmd::Cancel { fence } = node.command().await.cmd {
            break fence;
        }
    };
    assert_eq!(got, s.fence);
    r.store
        .write(|tx| {
            tx.execute("UPDATE devices SET removed_at = 1 WHERE id = 'dev_mac'", [])?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    crate::api::NodeEntry::kick(&r.hub, &DeviceId("dev_mac".into()));
    eventually(&r.store, "SELECT epoch FROM seat WHERE role = 'main'", 2).await;
    let phase: String = val(
        &r.store,
        "SELECT phase FROM seat WHERE role = 'main'".into(),
    )
    .await;
    assert_eq!(phase, "vacant");
}

/// Must-fix 6 + low: a run counts as live through its node's reconnect grace; events from a node the run
/// was not placed on are dropped.
#[tokio::test(flavor = "multi_thread")]
async fn liveness_grace_and_events_only_from_the_placed_node() {
    let r = rig_with(NodeOptions {
        orphan_ms: 500,
        seat: SeatConfig {
            takeover_ms: 30_000,
            ..SeatConfig::default()
        },
        ..fast()
    })
    .await;
    add_node(&r.store, "dev_vps", 1).await;
    let mut mac = connect(&r.hub, None);
    mac.granted().await;
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let (_id, s) = mac.start().await;
    let vps = connect_as(&r.hub, "dev_vps", vec![probe("agy", true)], None, vec![]);
    vps.event(
        &s.fence,
        1,
        AgentEvent::MessageChunk {
            item: "x".into(),
            text: "forged".into(),
        },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let n: i64 = val(
        &r.store,
        "SELECT COUNT(*) FROM run_items WHERE node_item = 'x'".into(),
    )
    .await;
    assert_eq!(n, 0);
    drop(mac);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        RunLauncher::is_live(&r.hub, &s.fence.run),
        "inside the grace"
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        !RunLauncher::is_live(&r.hub, &s.fence.run),
        "past the grace"
    );
}

/// Must-fix 3 (hub side): a handoff carries a started run over as "continue"; an unstarted one re-runs.
#[tokio::test(flavor = "multi_thread")]
async fn handoff_carries_started_work_over_and_reruns_unstarted_work() {
    let (_d, store) = setup().await;
    let cfg = SeatConfig::default();
    tokio::task::spawn_blocking(move || {
        tick(&store, 1_000, vec![mac(), vps()], &cfg);
        busy(&store, "r1", 1);
        store
            .write_blocking(|tx| {
                tx.execute("UPDATE runs SET last_event_seq = 3 WHERE id = 'r1'", [])?;
                Ok::<_, StoreError>(())
            })
            .unwrap();
        let mut m = mac();
        m.online = false;
        let mut v = vps();
        v.last_heartbeat = 61_500;
        tick(&store, 61_500, vec![m, v], &cfg);
        let r1: String = one(&store, "SELECT status FROM runs WHERE id = 'r1'");
        assert_eq!(r1, "fenced");
        let orig: String = one(&store, "SELECT status FROM inputs WHERE source_msg_id = 'r1'");
        assert_eq!(orig, "done", "not re-run");
        let (text, excl, origin): (String, i64, String) = store
            .read_blocking(|c| {
                c.query_row(
                    "SELECT json_extract(payload_json, '$.text'), json_extract(payload_json, '$.exclusive'),
                            origin_kind
                     FROM inputs WHERE source_msg_id = 'continue:r1' AND status = 'received'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(StoreError::from)
            })
            .unwrap();
        assert!(text.contains("cut off"));
        assert_eq!((excl, origin.as_str()), (1, "owner"));
    })
    .await
    .unwrap();
}

/// Must-fix 4 (reproduced): a lane that first runs inside a fallback period, and a second repo a turn
/// moved to, are both reviewed.
#[tokio::test(flavor = "multi_thread")]
async fn fallback_work_on_a_new_lane_and_a_second_repo_is_reviewed() {
    let (_d, store) = setup().await;
    let cfg = SeatConfig::default();
    tokio::task::spawn_blocking(move || {
        let only_claude = fact("vps", 1, vec![probe("claude-agent-acp", true)]);
        tick(&store, 0, vec![only_claude.clone()], &cfg);
        assert_eq!(seat_row(&store).slot, "fallback");
        let spec = LaneSpec::new(
            "th_new",
            ut_protocol::api::views::ThreadKind::General,
            Domain::Personal,
            RoleName::Main,
        );
        store
            .write_blocking(move |tx| {
                crate::lane::ensure_lane(tx, &spec)
                    .map(|_| ())
                    .map_err(super::launch::store_err)
            })
            .unwrap();
        start_seat_run(&store, "f1", "th_new", 1, "vps", "fallback");
        end_seat_run(&store, "f1", "th_new", 1, REPOS[0], "c1");
        start_seat_run(&store, "f2", "th_new", 1, "vps", "fallback");
        end_seat_run(&store, "f2", "th_new", 1, REPOS[1], "c2");
        // agy shows up on a node: back to primary at the boundary, one review per (lane, repo).
        let mut v = only_claude.clone();
        v.probes.push(probe("agy", true));
        v.last_heartbeat = 1_000;
        tick(&store, 1_000, vec![v], &cfg);
        assert_eq!(seat_row(&store).slot, "primary");
        let pairs: Vec<(String, String, String, String)> = store
            .read_blocking(|c| {
                c.prepare("SELECT lane, repo, base_commit, head_commit FROM reviews ORDER BY repo")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(StoreError::from)
            })
            .unwrap();
        assert_eq!(pairs.len(), 2, "{pairs:?}");
        assert!(pairs.iter().all(|p| p.0 == "th_new"));
        assert_eq!((pairs[0].2.as_str(), pairs[0].3.as_str()), ("c1~1", "c1"));
        assert_eq!((pairs[1].2.as_str(), pairs[1].3.as_str()), ("c2~1", "c2"));
    })
    .await
    .unwrap();
}

/// Relay contract: on a resync the hub re-sends every unanswered command with its original id, and a
/// reconnecting node gets each held run's resend cursor in its `Welcome`.
#[tokio::test(flavor = "multi_thread")]
async fn resync_resends_unanswered_commands_and_welcome_carries_cursors() {
    let r = rig_with(NodeOptions {
        ack_ms: 10_000,
        ..fast()
    })
    .await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let (id, s) = node.start().await;
    node.resync.send(()).await.unwrap();
    let again = loop {
        if let HubToNode::Command(c) = node.next().await
            && matches!(c.cmd, NodeCmd::StartSession(_))
        {
            break c;
        }
    };
    assert_eq!(
        again.id, id,
        "same id, so the node can answer from its store"
    );
    node.event(
        &s.fence,
        1,
        AgentEvent::SessionStarted {
            session_ref: "sess".into(),
            resumed: false,
            resolved_cwd: None,
            agent: None,
            config_status: None,
        },
    )
    .await;
    wait_for(
        &r.store,
        "SELECT last_event_seq FROM runs WHERE status = 'running'",
        1i64,
    )
    .await;
    drop(node);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut node = connect_as(
        &r.hub,
        "dev_mac",
        vec![probe("agy", false)],
        Some(1),
        vec![session(&s.fence, true)],
    );
    let HubToNode::Welcome(w) = node.next().await else {
        panic!("welcome first");
    };
    assert_eq!(
        w.runs,
        vec![RunCursor {
            run: s.fence.run.clone(),
            last_event_seq: 1
        }]
    );
}

// ---------------------------------------------------------------- D23 review orchestration, D22 marker

/// A fallback period that touched one repo, closed by agy coming back: returns the review id.
fn close_a_fallback_period(store: &Store) -> String {
    let cfg = SeatConfig::default();
    store
        .write_blocking(|tx| {
            tx.execute(
                "UPDATE lanes SET workdir_json = '{\"path\":\"/work/demo/app\",\"branch\":\"old\"}'
                 WHERE id = 'console:main'",
                [],
            )?;
            Ok::<_, StoreError>(())
        })
        .unwrap();
    let only_claude = fact("vps", 1, vec![probe("claude-agent-acp", true)]);
    tick(store, 0, vec![only_claude.clone()], &cfg);
    start_seat_run(store, "f1", MAIN_LANE, 1, "vps", "fallback");
    end_seat_run(store, "f1", MAIN_LANE, 1, REPOS[0], "c1");
    let mut v = only_claude;
    v.probes.push(probe("agy", true));
    v.last_heartbeat = 1_000;
    tick(store, 1_000, vec![v], &cfg);
    one(store, "SELECT id FROM reviews")
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_a_fallback_period_starts_a_review_task_for_the_primary_agent() {
    let (_d, store) = setup().await;
    tokio::task::spawn_blocking(move || {
        let review = close_a_fallback_period(&store);
        let (status, task): (String, String) = store
            .read_blocking(move |c| {
                c.query_row(
                    "SELECT status, task_id FROM reviews WHERE id = ?1",
                    [review],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(StoreError::from)
            })
            .unwrap();
        assert_eq!((status.as_str(), task.as_str()), ("running", "t1"));
        let (kind, role, agent, workdir): (String, String, String, String) = one_row(
            &store,
            "SELECT kind, role, agent_override_json, workdir_json FROM lanes WHERE id = 'task:t1'",
        );
        assert_eq!((kind.as_str(), role.as_str()), ("task", "review"));
        assert!(agent.contains("\"agy\""), "{agent}");
        // The lane's directory, on the review's branch.
        assert!(
            workdir.contains("/work/demo/app") && workdir.contains("\"main\""),
            "{workdir}"
        );
        let text: String = one(
            &store,
            "SELECT json_extract(payload_json, '$.text') FROM inputs
             WHERE lane = 'task:t1' AND status = 'received' AND kind = 'review'",
        );
        assert!(text.contains("c1~1..c1"), "{text}");
        assert!(text.contains("Do not change anything"));
        assert!(text.contains("VERDICT: ok"));
        let origin: String = one(
            &store,
            "SELECT origin_kind FROM inputs WHERE lane = 'task:t1'",
        );
        assert_eq!(origin, "system");
        // A repeated recovery signal adds no second task (S6).
        let mut v = fact(
            "vps",
            1,
            vec![probe("claude-agent-acp", true), probe("agy", true)],
        );
        v.last_heartbeat = 2_000;
        tick(&store, 2_000, vec![v], &SeatConfig::default());
        let tasks: i64 = one(&store, "SELECT COUNT(*) FROM tasks");
        assert_eq!(tasks, 1);
    })
    .await
    .unwrap();
}

fn one_row<A, B, C, D>(store: &Store, sql: &'static str) -> (A, B, C, D)
where
    A: rusqlite::types::FromSql + Send + 'static,
    B: rusqlite::types::FromSql + Send + 'static,
    C: rusqlite::types::FromSql + Send + 'static,
    D: rusqlite::types::FromSql + Send + 'static,
{
    store
        .read_blocking(move |c| {
            c.query_row(sql, [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .map_err(StoreError::from)
        })
        .unwrap()
}

/// The review run on its task lane, with the agent's final message.
fn review_run(store: &Store, id: &str, reply: &str) -> Fence {
    let (id2, reply) = (id.to_owned(), reply.to_owned());
    store
        .write_blocking(move |tx| {
            tx.execute(
                "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json, status,
                                  node_id, started_at)
                 VALUES (?1, 'task:t1', 0, 'system', 'system@review', 'review', '{\"agent\":\"agy\"}',
                         'running', 'vps', 0)",
                [&id2],
            )?;
            tx.execute(
                "INSERT INTO run_items(lane, run_id, node_item, kind, status, ts, text)
                 VALUES ('task:t1', ?1, 'a', 'assistant', 'done', 0, ?2)",
                params![id2, reply],
            )?;
            Ok::<_, StoreError>(())
        })
        .unwrap();
    Fence {
        lane: LaneId("task:t1".into()),
        run: RunId(id.into()),
        attempt: 0,
        epoch: None,
    }
}

fn review_ended(store: &Store, fence: Fence, stop: StopReason, changed: Vec<String>) {
    store
        .write_blocking(move |tx| {
            // As on the event path: `finish_run` closes the run first.
            tx.execute(
                "UPDATE runs SET status = 'done', ended_at = 1 WHERE id = ?1",
                [&fence.run.0],
            )?;
            super::review::on_turn_ended(tx, &fence, stop, &changed)
                .map_err(super::launch::store_err)
        })
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_review_stores_verdict_and_changed_files_and_shows_a_card() {
    let (_d, store) = setup().await;
    tokio::task::spawn_blocking(move || {
        let review = close_a_fallback_period(&store);
        let fence = review_run(&store, "rv_run", "src/a.rs:3 off by one\nVERDICT: issues");
        // The agent touched a file while reviewing: listed, not a failure, nothing rolled back.
        review_ended(
            &store,
            fence,
            StopReason::EndTurn,
            vec!["src/a.rs".into(), "notes.md".into()],
        );
        let r = review.clone();
        let view = store
            .read_blocking(move |c| crate::api::views::review(c, &r).map_err(StoreError::from))
            .unwrap()
            .unwrap();
        assert_eq!(view.status, ut_protocol::api::views::ReviewStatus::Done);
        assert_eq!(
            view.verdict,
            Some(ut_protocol::api::views::ReviewVerdict::Issues)
        );
        assert_eq!(view.changed_during_review, vec!["src/a.rs", "notes.md"]);
        assert!(view.findings.unwrap().contains("off by one"));
        let card = view.approval_id.expect("a review card");
        let (kind, status, origin, detail): (String, String, String, String) = store
            .read_blocking(move |c| {
                c.query_row(
                    "SELECT kind, status, origin_lane, detail FROM approvals WHERE id = ?1",
                    [card.0],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .map_err(StoreError::from)
            })
            .unwrap();
        assert_eq!(
            (kind.as_str(), status.as_str(), origin.as_str()),
            ("review", "pending", MAIN_LANE)
        );
        assert!(
            detail.contains("复核期间改了这些文件") && detail.contains("- src/a.rs"),
            "{detail}"
        );
        assert!(detail.contains("c1~1..c1"));
        let task: String = one(&store, "SELECT status FROM tasks WHERE id = 't1'");
        assert_eq!(task, "done");
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_review_pauses_and_an_ok_one_says_so() {
    let (_d, store) = setup().await;
    tokio::task::spawn_blocking(move || {
        close_a_fallback_period(&store);
        // S7: the review's own error pauses it (no card, no fallback).
        let fence = review_run(&store, "rv_1", "partial");
        review_ended(&store, fence, StopReason::Error, vec![]);
        let s: String = one(&store, "SELECT status FROM reviews");
        assert_eq!(s, "paused");
        let cards: i64 = one(
            &store,
            "SELECT COUNT(*) FROM approvals WHERE kind = 'review'",
        );
        assert_eq!(cards, 0);
        // It runs again later and finds nothing.
        let fence = review_run(&store, "rv_2", "Checked the diff.\nVERDICT: ok");
        review_ended(&store, fence, StopReason::EndTurn, vec![]);
        let (status, verdict, changed, title): (String, String, String, String) = one_row(
            &store,
            "SELECT r.status, r.verdict, r.changed_json, a.title FROM reviews r
             JOIN approvals a ON a.id = r.approval_id",
        );
        assert_eq!(
            (status.as_str(), verdict.as_str(), changed.as_str()),
            ("done", "ok", "[]")
        );
        assert!(
            title.contains("没问题") && !title.contains("改动"),
            "{title}"
        );
    })
    .await
    .unwrap();
}

/// End to end: the review task is dispatched to the node like any task; the node's `TurnEnded` with
/// `changed_during_review` produces the card.
#[tokio::test(flavor = "multi_thread")]
async fn a_review_task_runs_on_the_node_and_its_turn_end_produces_the_card() {
    let r = rig().await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    let _beat = keep_beating(&node);
    r.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO reviews(id, handoff_id, lane, repo, branch, base_commit, head_commit, status, created_at)
                 VALUES ('rv_x', 'ho_x', 'console:main', 'https://example.invalid/demo/app.git', 'main',
                         'b0', 'h1', 'pending', 0)",
                [],
            )?;
            let agy = AgentSpec {
                agent: AgentId("agy".into()),
                model: None,
                thinking: None,
            };
            super::review::start_tasks(tx, "ho_x", &agy).map_err(super::launch::store_err)?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    r.lanes.wake();
    let (_id, s) = node.start().await;
    assert_eq!(s.fence.lane.0, "task:t1");
    assert_eq!(s.role, RoleName::Review);
    assert_eq!(s.agent.agent.0, "agy");
    assert!(s.input.text.contains("b0..h1"));
    node.event(
        &s.fence,
        1,
        AgentEvent::MessageDone {
            item: "m".into(),
            text: "fine\nVERDICT: ok".into(),
        },
    )
    .await;
    node.event(
        &s.fence,
        2,
        AgentEvent::TurnEnded {
            stop_reason: StopReason::EndTurn,
            snapshot: None,
            head: None,
            changed_during_review: vec!["Cargo.lock".into()],
        },
    )
    .await;
    wait_for(
        &r.store,
        "SELECT status FROM reviews WHERE id = 'rv_x'",
        "done".to_owned(),
    )
    .await;
    let detail: String = val(
        &r.store,
        "SELECT a.detail FROM approvals a JOIN reviews r ON r.approval_id = a.id".into(),
    )
    .await;
    assert!(
        detail.contains("Cargo.lock") && detail.contains("没问题"),
        "{detail}"
    );
}

/// D22: a light role on an agent that can't close its tools runs (not refused) and is marked on the run;
/// the node's own `OneShot { native_tools_unrestricted }` marks it too; the roles view lists such roles.
#[tokio::test(flavor = "multi_thread")]
async fn light_runs_with_native_tools_on_are_marked() {
    let r = rig_with(fast()).await;
    let mut node = connect_as(
        &r.hub,
        "dev_mac",
        vec![probe("agy", false), probe("claude-agent-acp", false)],
        None,
        vec![],
    );
    node.granted().await;
    let _beat = keep_beating(&node);
    for (lane, agent) in [
        ("task:light-agy", "agy"),
        ("task:light-claude", "claude-agent-acp"),
    ] {
        let spec = LaneSpec::new(
            lane,
            ut_protocol::api::views::ThreadKind::Task,
            Domain::Work,
            RoleName::Triage,
        );
        r.lanes.ensure(spec).await.unwrap();
        let (l, a) = (lane.to_owned(), agent.to_owned());
        r.store
            .write(move |tx| {
                tx.execute(
                    "UPDATE lanes SET agent_override_json = ?2 WHERE id = ?1",
                    params![l, format!("{{\"agent\":\"{a}\"}}")],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        let mut ev = user(lane, "sort this");
        ev.lane = LaneId(lane.into());
        ev.kind = InputKind::System;
        ev.origin.kind = OriginKind::System;
        r.lanes.post(ev).await.unwrap();
        let (id, s) = node.start().await;
        assert_eq!(s.fence.lane.0, lane);
        if agent == "claude-agent-acp" {
            // Claude closes its tools at prepare time; the node still reports how it really ran.
            node.send(NodeFrame::Result(CommandResult {
                id,
                outcome: CommandOutcome::OneShot {
                    call_id: "c".into(),
                    output: "{}".into(),
                    cost_usd: None,
                    native_tools_unrestricted: true,
                },
            }))
            .await;
        }
    }
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE lane LIKE 'task:light-%' AND native_tools_open = 1",
        2,
    )
    .await;
    let run: String = val(
        &r.store,
        "SELECT id FROM runs WHERE lane = 'task:light-agy'".into(),
    )
    .await;
    let view = r
        .store
        .read(move |c| crate::api::views::run(c, &run).map_err(StoreError::from))
        .await
        .unwrap()
        .unwrap();
    assert!(view.native_tools_unrestricted);
    // Roles view: D22 defaults bind the light roles to Claude, which closes its tools, so nothing is
    // marked; rebinding one to agy marks it.
    let roles = r
        .store
        .read(|c| {
            crate::api::views::roles_view(c, &RoleTable::defaults()).map_err(StoreError::from)
        })
        .await
        .unwrap();
    assert!(
        roles.native_tools_open.is_empty(),
        "{:?}",
        roles.native_tools_open
    );
    let agy_triage = RoleTable {
        file: crate::config::roles::parse_roles("version: 1\nroles:\n  triage: { agent: agy }\n")
            .unwrap(),
        snapshot_id: None,
    };
    let roles = r
        .store
        .read(move |c| crate::api::views::roles_view(c, &agy_triage).map_err(StoreError::from))
        .await
        .unwrap();
    assert!(roles.native_tools_open.contains(&RoleName::Triage));
    assert!(!roles.native_tools_open.contains(&RoleName::Main));
    assert!(!roles.native_tools_open.contains(&RoleName::Review));
}

/// hub-boot #379 MF-1: light calls go out as `NodeCmd::OneShot` (no session, no bridge), wait past
/// `ack_ms` for the agent's answer, and carry the D22 tools mark back.
#[tokio::test(flavor = "multi_thread")]
async fn one_shot_goes_out_as_one_shot_and_waits_for_its_result() {
    let r = rig_with(fast()).await;
    let mut node = connect_as(&r.hub, "dev_mac", vec![probe("agy", false)], None, vec![]);
    // The link must be registered first, or `one_shot` answers `NoNode` and nothing goes out (CI flake).
    node.granted().await;
    let agent = AgentSpec {
        agent: AgentId("agy".into()),
        model: None,
        thinking: None,
    };
    let hub = r.hub.clone();
    let a = agent.clone();
    let call = tokio::spawn(async move {
        hub.one_shot(
            RoleName::Triage,
            a,
            "sort these".into(),
            None,
            Duration::from_secs(5),
        )
        .await
    });
    let (id, req) = loop {
        let c = node.command().await;
        if let NodeCmd::OneShot(o) = c.cmd {
            break (c.id, o);
        }
    };
    assert_eq!(req.role, RoleName::Triage);
    assert_eq!(req.prompt, "sort these");
    assert!(req.data.is_empty());
    // Longer than `ack_ms` (400 ms): a one-shot is not expired like a run command. It is not a run
    // either, so heartbeats that list no session don't touch it.
    for _ in 0..9 {
        node.beat(vec![]).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    node.send(NodeFrame::Result(CommandResult {
        id,
        outcome: CommandOutcome::OneShot {
            call_id: req.call_id.clone(),
            output: "{\"events\":[]}".into(),
            cost_usd: None,
            native_tools_unrestricted: true,
        },
    }))
    .await;
    let reply = call.await.unwrap().unwrap();
    assert_eq!(reply.output, "{\"events\":[]}");
    assert!(reply.native_tools_open);
    assert_eq!(reply.node, DeviceId("dev_mac".into()));
    let tokens: i64 = val(&r.store, "SELECT count(*) FROM bridge_tokens".into()).await;
    assert_eq!(tokens, 0, "no bridge token for a light call");

    // Unanswered: the caller's timeout, and the waiter is gone.
    let err = r
        .hub
        .one_shot(
            RoleName::Triage,
            agent,
            "p".into(),
            None,
            Duration::from_millis(300),
        )
        .await
        .unwrap_err();
    assert_eq!(err, OneShotError::Timeout);
    assert!(lock(&r.hub.inner.one_shots).is_empty());
    // An agent no node has ready.
    let err = r
        .hub
        .one_shot(
            RoleName::Triage,
            AgentSpec {
                agent: AgentId("claude".into()),
                model: None,
                thinking: None,
            },
            "p".into(),
            None,
            Duration::from_millis(300),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, OneShotError::NoNode(_)), "{err:?}");
}

/// Commands up to and including the next `StartSession`, each recorded with `answer` the way a node's
/// dedup cache keeps them: `(id, start)`.
async fn start_recording(
    node: &mut FakeNode,
    seen: &mut HashMap<String, CommandOutcome>,
) -> (String, StartSession) {
    loop {
        let c = node.command().await;
        let is_start = matches!(c.cmd, NodeCmd::StartSession(_));
        if !is_start {
            seen.insert(c.id.clone(), CommandOutcome::Ok);
        }
        if let NodeCmd::StartSession(s) = c.cmd {
            return (c.id, *s);
        }
    }
}

/// Live test 12-10 F1 (reproduced): the node process outlived a hub restart, and its dedup cache
/// answers a repeated command id with the old answer. The new hub numbered its commands from `c1`
/// again, so its first `StartSession` came back `Ok` without the node running it; two heartbeats
/// later the run was carried over as `node_dropped_run`. The fake node here keeps that cache.
#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_hub_never_reuses_a_command_id_the_node_answered() {
    let mut r = rig_with(NodeOptions {
        ack_ms: 10_000,
        ..fast()
    })
    .await;
    let mut answered: HashMap<String, CommandOutcome> = HashMap::new();
    let mut node = connect(&r.hub, None);
    r.lanes.post(user("m1", "first")).await.unwrap();
    let (id, s) = start_recording(&mut node, &mut answered).await;
    node.send(NodeFrame::Result(CommandResult {
        id: id.clone(),
        outcome: CommandOutcome::Ok,
    }))
    .await;
    answered.insert(id, CommandOutcome::Ok);
    node.event(&s.fence, 1, turn_end_ev()).await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE status = 'done'",
        1,
    )
    .await;
    let epoch = s.fence.epoch;

    // Same node process, new hub on the same database.
    drop(node);
    r.restart();
    let mut node = connect_as(&r.hub, "dev_mac", vec![probe("agy", false)], epoch, vec![]);
    r.lanes.post(user("m2", "second")).await.unwrap();
    let (id, s2) = start_recording(&mut node, &mut answered).await;
    assert_eq!(s2.input.text, "second");
    let cached = answered.get(&id).cloned();
    // As the node does: a known id gets its cached answer and nothing runs; a new one starts a session.
    node.send(NodeFrame::Result(CommandResult {
        id: id.clone(),
        outcome: cached.clone().unwrap_or(CommandOutcome::Ok),
    }))
    .await;
    let listed = if cached.is_some() {
        vec![]
    } else {
        vec![session(&s2.fence, true)]
    };
    for _ in 0..4 {
        node.beat(listed.clone()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        cached.is_none(),
        "the restarted hub sent `{id}`, an id the node already answered for the old hub"
    );
    let dropped: i64 = val(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE stop_reason = 'node_dropped_run'".into(),
    )
    .await;
    assert_eq!(dropped, 0, "the new turn was carried over");
}

/// Resends keep their order, whatever the boot tag.
#[test]
fn command_ids_carry_their_sequence() {
    assert_eq!(cmd_seq("c7.abc1234"), 7);
    assert_eq!(cmd_seq("c12.abc1234"), 12);
    assert_eq!(cmd_seq("x"), u64::MAX);
}

/// Live test 12-10 F2 (reproduced): `main` runs on agy ran shell commands and read the agent's own
/// profile with its native tools, yet stayed `native_tools_open = 0`: only light (one-shot) roles were
/// marked. Every run on an agent that can't close its tools is marked, new session or reused one.
#[tokio::test(flavor = "multi_thread")]
async fn session_runs_on_an_agent_that_cannot_close_its_tools_are_marked() {
    let r = rig_with(fast()).await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let (id, s) = node.start().await;
    assert_eq!(s.agent.agent.0, "agy");
    assert_eq!(s.role, RoleName::Main);
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE native_tools_open = 1",
        1,
    )
    .await;
    let run = s.fence.run.0.clone();
    let view = r
        .store
        .read(move |c| crate::api::views::run(c, &run).map_err(StoreError::from))
        .await
        .unwrap()
        .unwrap();
    assert!(view.native_tools_unrestricted);

    // The next turn on the same lane (reused session or a new one) is marked as well.
    node.send(NodeFrame::Result(CommandResult {
        id,
        outcome: CommandOutcome::Ok,
    }))
    .await;
    node.event(&s.fence, 1, turn_end_ev()).await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE status = 'done'",
        1,
    )
    .await;
    node.beat(vec![session(&s.fence, false)]).await;
    r.lanes.post(user("m2", "again")).await.unwrap();
    loop {
        let c = node.command().await;
        if matches!(c.cmd, NodeCmd::Prompt { .. } | NodeCmd::StartSession(_)) {
            break;
        }
    }
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE native_tools_open = 1",
        2,
    )
    .await;

    // Claude closes its tools for light calls; its sessions are not marked as "no switch".
    assert!(!crate::config::roles::run_native_tools_open(&AgentId(
        "claude-agent-acp".into()
    )));
    assert!(crate::config::roles::run_native_tools_open(&AgentId(
        "pi".into()
    )));
}

/// Live r1 follow-up of #387: a task-lane run (no epoch) that the node lists while it works is kept
/// however many beats it takes, and the next run on that lane starts its own session even though the
/// node still lists the idle one: only seat lanes reuse a live session (task-type runs pick their
/// agent per run).
#[tokio::test(flavor = "multi_thread")]
async fn a_long_task_run_the_node_lists_is_kept_and_the_next_run_opens_its_own_session() {
    let r = rig_with(NodeOptions {
        ack_ms: 10_000,
        ..fast()
    })
    .await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    let spec = LaneSpec::new(
        "task:t1",
        ut_protocol::api::views::ThreadKind::Task,
        Domain::Work,
        RoleName::Main,
    );
    r.lanes.ensure(spec).await.unwrap();
    let mut ev = user("t1", "long job");
    ev.lane = LaneId("task:t1".into());
    r.lanes.post(ev).await.unwrap();
    let (id, s) = node.start().await;
    assert_eq!(s.fence.epoch, None);
    node.send(NodeFrame::Result(CommandResult {
        id,
        outcome: CommandOutcome::Ok,
    }))
    .await;
    node.event(&s.fence, 1, chunk_ev("working")).await;
    for _ in 0..6 {
        node.beat(vec![session(&s.fence, true)]).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let dropped: i64 = val(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE stop_reason = 'node_dropped_run'".into(),
    )
    .await;
    assert_eq!(dropped, 0, "a listed task run was carried over");
    node.event(&s.fence, 2, turn_end_ev()).await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE lane = 'task:t1' AND status = 'done'",
        1,
    )
    .await;

    // The node keeps the idle session and lists it; the next run still opens a new one.
    node.beat(vec![session(&s.fence, false)]).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut ev = user("t2", "next step");
    ev.lane = LaneId("task:t1".into());
    r.lanes.post(ev).await.unwrap();
    let next = loop {
        let c = node.command().await;
        match c.cmd {
            NodeCmd::StartSession(s2) => break Ok(*s2),
            NodeCmd::Prompt { fence, .. } if fence.lane == s.fence.lane => break Err(fence),
            _ => {}
        }
    };
    let s2 = next.unwrap_or_else(|f| panic!("the task lane reused the node's session: {f:?}"));
    assert_eq!(s2.fence.lane, s.fence.lane);
    assert_ne!(s2.fence.run, s.fence.run);
}

/// A system event on the main lane (does not interject into a running owner turn).
fn system_note(id: &str) -> LaneEvent {
    LaneEvent {
        kind: InputKind::System,
        origin: Origin {
            kind: OriginKind::System,
            label: "test".into(),
        },
        ..user(id, "status")
    }
}

/// Runs one turn on the main lane; while it runs a system input queues behind it, and the node's last
/// heartbeat lists the session busy. Then the turn ends with `stop`. Returns the next run command.
async fn queued_after_turn_end(stop: StopReason) -> (StartSession, NodeCmd) {
    let r = rig_with(fast()).await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let (id, s) = node.start().await;
    node.send(NodeFrame::Result(CommandResult {
        id,
        outcome: CommandOutcome::Ok,
    }))
    .await;
    node.event(
        &s.fence,
        1,
        AgentEvent::SessionStarted {
            session_ref: "sess-1".into(),
            resumed: false,
            resolved_cwd: None,
            agent: None,
            config_status: None,
        },
    )
    .await;
    node.beat(vec![session(&s.fence, true)]).await;
    r.lanes.post(system_note("n1")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    node.event(
        &s.fence,
        2,
        AgentEvent::TurnEnded {
            stop_reason: stop,
            snapshot: None,
            head: None,
            changed_during_review: vec![],
        },
    )
    .await;
    // No heartbeat between the turn's end and the next command.
    loop {
        let c = node.command().await;
        if matches!(c.cmd, NodeCmd::Prompt { .. } | NodeCmd::StartSession(_)) {
            return (s, c.cmd);
        }
    }
}

/// Live 12-10: an outbox status queued behind a turn started 1 ms after it ended, saw the session still
/// `busy` in the 15 s-old heartbeat, and opened a new agy session (cold start, ~13 s to first output vs
/// ~5.5 s warm). A clean turn end now marks the session idle at once, so the queued input reuses it.
#[tokio::test(flavor = "multi_thread")]
async fn a_queued_input_reuses_the_session_its_turn_just_ended_in() {
    let (s, cmd) = queued_after_turn_end(StopReason::EndTurn).await;
    let NodeCmd::Prompt {
        fence, interject, ..
    } = cmd
    else {
        panic!("opened a new session instead of reusing the idle one: {cmd:?}");
    };
    assert!(!interject);
    assert_eq!(fence.lane, s.fence.lane);
    assert_eq!(fence.attempt, s.fence.attempt, "same session generation");
    assert_ne!(fence.run, s.fence.run);
}

/// A turn that ended in an error may have left no usable session: the hub waits for the node's
/// heartbeat to say so, as before, and starts a session meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_that_ended_in_error_does_not_mark_its_session_reusable() {
    let (_s, cmd) = queued_after_turn_end(StopReason::Error).await;
    assert!(
        matches!(cmd, NodeCmd::StartSession(_)),
        "expected a new session, got {cmd:?}"
    );
}

fn down(agent: &str) -> AgentProbe {
    AgentProbe {
        ready: false,
        reason: Some("session/new timed out after 60s (Network)".into()),
        ..probe(agent, false)
    }
}

async fn probes_of(store: &Store) -> Vec<AgentProbe> {
    let raw: String = val(
        store,
        "SELECT probes_json FROM devices WHERE id = 'dev_mac'".into(),
    )
    .await;
    serde_json::from_str(&raw).unwrap()
}

/// Live 12-10: claude-agent-acp failed its probe at hello, and triage then failed every pass with
/// `NoNode`. A later `Probes` from the node (its retry) makes the one-shot picker take it; a one-agent
/// list replaces that agent only.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_probe_update_makes_the_one_shot_picker_see_the_agent() {
    let r = rig_with(fast()).await;
    let mut node = connect_as(
        &r.hub,
        "dev_mac",
        vec![probe("agy", false), down("claude-agent-acp")],
        None,
        vec![],
    );
    node.granted().await;
    let claude = AgentSpec {
        agent: AgentId("claude-agent-acp".into()),
        model: None,
        thinking: None,
    };
    let err = r
        .hub
        .one_shot(
            RoleName::Triage,
            claude.clone(),
            "sort".into(),
            None,
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
    assert_eq!(err, OneShotError::NoNode("claude-agent-acp".into()));

    node.send(NodeFrame::Probes {
        agents: vec![probe("claude-agent-acp", false)],
    })
    .await;
    let mut merged = Vec::new();
    for _ in 0..100 {
        merged = probes_of(&r.store).await;
        if merged
            .iter()
            .any(|p| p.agent.0 == "claude-agent-acp" && p.ready)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let ready: Vec<(&str, bool)> = merged
        .iter()
        .map(|p| (p.agent.0.as_str(), p.ready))
        .collect();
    assert_eq!(ready, [("agy", true), ("claude-agent-acp", true)]);

    let hub = r.hub.clone();
    let call = tokio::spawn(async move {
        hub.one_shot(
            RoleName::Triage,
            claude,
            "sort".into(),
            None,
            Duration::from_secs(5),
        )
        .await
    });
    let (id, req) = loop {
        let c = node.command().await;
        if let NodeCmd::OneShot(o) = c.cmd {
            break (c.id, o);
        }
    };
    assert_eq!(req.agent.agent.0, "claude-agent-acp");
    node.send(NodeFrame::Result(CommandResult {
        id,
        outcome: CommandOutcome::OneShot {
            call_id: req.call_id.clone(),
            output: "{\"events\":[]}".into(),
            cost_usd: None,
            native_tools_unrestricted: false,
        },
    }))
    .await;
    let reply = call.await.unwrap().unwrap();
    assert_eq!(reply.node, DeviceId("dev_mac".into()));

    // A full list from a reconnect's hello replaces everything (an agent the node dropped is gone).
    assert_eq!(
        super::events::merge_probes(
            Some(&serde_json::to_string(&merged).unwrap()),
            vec![down("agy")]
        ),
        serde_json::to_string(&vec![down("agy"), probe("claude-agent-acp", false)]).unwrap()
    );
}

/// Probes gate taking the seat, not keeping it (seat-state-machine.md §3 E5): the holder's agy probe
/// turning unready neither moves the seat nor holds back main-lane runs. Real turns (E4) and silence
/// (E1) move it.
#[tokio::test(flavor = "multi_thread")]
async fn a_holder_whose_probe_turns_unready_still_gets_seat_runs() {
    let r = rig_with(fast()).await;
    let mut node = connect(&r.hub, None);
    let grant = node.granted().await;
    assert_eq!(grant.slot, AgentSlot::Primary);
    let _beat = keep_beating(&node);
    node.send(NodeFrame::Probes {
        agents: vec![down("agy")],
    })
    .await;
    for _ in 0..100 {
        if probes_of(&r.store).await.iter().all(|p| !p.ready) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let (_id, start) = node.start().await;
    assert_eq!(start.fence.epoch, Some(grant.epoch));
    assert_eq!(start.input.text, "hello");
    let row = seat_row(&r.store);
    assert_eq!(row.holder.as_deref(), Some("dev_mac"));
    assert_eq!(row.epoch, grant.epoch as i64);
    assert_eq!(row.phase, "active");
}

// ------------------------------------------------------------------ warming the main lane (#392 follow-up)

impl FakeNode {
    /// Next `WarmSession` (skipping other commands): `(command id, start)`.
    async fn warm_cmd(&mut self) -> (String, StartSession) {
        loop {
            let c = self.command().await;
            if let NodeCmd::WarmSession(s) = c.cmd {
                return (c.id, *s);
            }
        }
    }

    async fn answer(&self, id: &str, outcome: CommandOutcome) {
        self.send(NodeFrame::Result(CommandResult {
            id: id.to_owned(),
            outcome,
        }))
        .await;
    }
}

fn warm_session(fence: &Fence) -> LiveSession {
    LiveSession {
        fence: fence.clone(),
        session_ref: "sess-warm".into(),
        busy: false,
        waiting: false,
        warm: true,
        agent: None,
    }
}

async fn eventually_live(hub: &NodeHub, f: impl Fn(&NodeLive) -> bool) {
    let dev = DeviceId("dev_mac".into());
    for _ in 0..100 {
        if f(&crate::api::NodeEntry::live(hub, &dev)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("node live state never matched");
}

/// After the grant the hub opens the main lane's session without a run, built like a run's own; the first
/// message then binds that session with a `Prompt` (no `StartSession` on the turn path) and the warm
/// token is retired. A reconnecting node without the session is warmed again.
#[tokio::test(flavor = "multi_thread")]
async fn the_main_lane_is_warmed_after_a_grant_and_the_first_run_reuses_it() {
    let r = rig_warm(fast()).await;
    let mut node = connect(&r.hub, None);
    let grant = node.granted().await;
    let (id, warm) = node.warm_cmd().await;
    assert_eq!(warm.fence.lane, LaneId(MAIN_LANE.into()));
    assert!(warm.fence.run.0.starts_with("warm:"), "{:?}", warm.fence);
    assert_eq!(warm.fence.attempt, 1);
    assert_eq!(warm.fence.epoch, Some(grant.epoch));
    assert!(warm.input.text.is_empty() && warm.input.inputs.is_empty());
    assert_eq!(warm.mode, SessionMode::Widest);
    assert_eq!(warm.role, RoleName::Main);
    assert!(warm.injection.system.contains(MAIN_LANE));
    assert_eq!(
        one::<i64>(
            &r.store,
            "SELECT COUNT(*) FROM bridge_tokens WHERE run_id = 'warm:1' AND origin_kind = 'owner'
             AND revoked_at IS NULL"
        ),
        1
    );
    assert_eq!(
        one::<i64>(
            &r.store,
            "SELECT COUNT(*) FROM lane_sessions WHERE lane = 'console:main' AND closed_at IS NULL"
        ),
        1
    );
    node.answer(&id, CommandOutcome::Ok).await;
    eventually_live(&r.hub, |l| l.warm_sessions == 1 && l.running_sessions == 0).await;

    r.lanes.post(user("m1", "hello")).await.unwrap();
    let cmd = node.command().await;
    let NodeCmd::Prompt {
        fence,
        input,
        interject,
        bridge,
        ..
    } = cmd.cmd
    else {
        panic!(
            "expected the warm session reused with Prompt, got {:?}",
            cmd.cmd
        );
    };
    assert!(!interject && bridge.is_some());
    assert_eq!(input.text, "hello");
    assert_eq!(fence.attempt, warm.fence.attempt);
    assert!(fence.run.0.starts_with("r_"), "{fence:?}");
    assert_eq!(
        one::<String>(
            &r.store,
            "SELECT revoke_reason FROM bridge_tokens WHERE run_id = 'warm:1'"
        ),
        "bound"
    );
    assert_eq!(
        one::<i64>(
            &r.store,
            "SELECT COUNT(*) FROM lane_sessions WHERE lane = 'console:main'"
        ),
        1,
        "one session generation: the warm one"
    );
    // The node binds the run and reports the session under the run's fence, as a fresh start would.
    node.event(
        &fence,
        1,
        AgentEvent::SessionStarted {
            session_ref: "sess-warm".into(),
            resumed: false,
            resolved_cwd: None,
            agent: None,
            config_status: None,
        },
    )
    .await;
    wait_for(
        &r.store,
        "SELECT COALESCE(session_ref, '') FROM lane_sessions WHERE lane = 'console:main' AND attempt = 1",
        "sess-warm".to_owned(),
    )
    .await;
    node.event(
        &fence,
        2,
        AgentEvent::TurnEnded {
            stop_reason: StopReason::EndTurn,
            snapshot: None,
            head: None,
            changed_during_review: vec![],
        },
    )
    .await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE status = 'done'",
        1,
    )
    .await;
    // Once per link and epoch: no second warm while the session lives.
    let again = node.commands_within(400).await;
    assert!(
        !again.iter().any(|c| matches!(c, NodeCmd::WarmSession(_))),
        "{again:?}"
    );

    // A node that comes back without its sessions (restart) is warmed again, next generation.
    drop(node);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut node = connect(&r.hub, Some(grant.epoch));
    let (_, warm2) = node.warm_cmd().await;
    assert_eq!(warm2.fence.attempt, 2);
    assert_eq!(
        warm2.resume.as_deref(),
        Some("sess-warm"),
        "a warm session resumes the lane's last session like a run would"
    );
}

/// A node that still lists an idle session for the lane (only the hub restarted) is not warmed.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_still_has_the_lanes_session_is_not_warmed() {
    let r = rig_warm(fast()).await;
    let fence = Fence {
        lane: LaneId(MAIN_LANE.into()),
        run: RunId("r_old".into()),
        attempt: 0,
        epoch: Some(1),
    };
    let mut node = connect_as(
        &r.hub,
        "dev_mac",
        vec![probe("agy", false)],
        None,
        vec![session(&fence, false)],
    );
    node.granted().await;
    let cmds = node.commands_within(600).await;
    assert!(
        !cmds.iter().any(|c| matches!(c, NodeCmd::WarmSession(_))),
        "{cmds:?}"
    );
}

/// The first message racing an unfinished warm waits for it and binds it: exactly one session.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_racing_the_warm_gets_the_warm_session_and_only_one() {
    let r = rig_warm(NodeOptions {
        ack_ms: 5_000,
        ..fast()
    })
    .await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    let (id, warm) = node.warm_cmd().await;
    // The message lands while the node is still opening the warm session.
    r.lanes.post(user("m1", "quick")).await.unwrap();
    let early = node.commands_within(500).await;
    assert!(
        early.is_empty(),
        "the run waits for the warm instead of starting its own: {early:?}"
    );
    node.answer(&id, CommandOutcome::Ok).await;
    let cmd = node.command().await;
    let NodeCmd::Prompt { fence, .. } = cmd.cmd else {
        panic!("expected Prompt on the warm session, got {:?}", cmd.cmd);
    };
    assert_eq!(fence.attempt, warm.fence.attempt);
    assert_eq!(
        one::<i64>(
            &r.store,
            "SELECT COUNT(*) FROM lane_sessions WHERE lane = 'console:main'"
        ),
        1
    );
    // Heartbeats listing the bound session (busy) keep it one.
    node.beat(vec![LiveSession {
        busy: true,
        warm: false,
        ..warm_session(&fence)
    }])
    .await;
    let more = node.commands_within(300).await;
    assert!(
        !more
            .iter()
            .any(|c| matches!(c, NodeCmd::StartSession(_) | NodeCmd::WarmSession(_))),
        "{more:?}"
    );
}

/// A warm that fails (or that an old node doesn't know) changes nothing for the first run: it starts
/// its own session as before, on the next generation.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_or_unsupported_warm_falls_back_to_a_normal_start() {
    for outcome in [
        CommandOutcome::Failed {
            class: ErrorClass::Other,
            message: "agent did not start".into(),
        },
        CommandOutcome::Unsupported { reason: None },
    ] {
        let r = rig_warm(fast()).await;
        let mut node = connect(&r.hub, None);
        node.granted().await;
        let (id, warm) = node.warm_cmd().await;
        node.answer(&id, outcome.clone()).await;
        wait_for(
            &r.store,
            "SELECT revoked_at IS NOT NULL FROM bridge_tokens WHERE run_id LIKE 'warm:%'",
            true,
        )
        .await;
        eventually_live(&r.hub, |l| l.warm_sessions == 0).await;
        r.lanes.post(user("m1", "hello")).await.unwrap();
        let (_, start) = node.start().await;
        assert_eq!(start.input.text, "hello", "{outcome:?}");
        assert_eq!(start.fence.attempt, warm.fence.attempt + 1, "{outcome:?}");
    }
}

/// A warm the node never answers holds the first run no longer than the command deadline.
#[tokio::test(flavor = "multi_thread")]
async fn an_unanswered_warm_does_not_hold_the_first_run() {
    let r = rig_warm(fast()).await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    let (_, warm) = node.warm_cmd().await;
    r.lanes.post(user("m1", "hello")).await.unwrap();
    let at = std::time::Instant::now();
    let (_, start) = node.start().await;
    assert!(at.elapsed() < Duration::from_secs(3), "{:?}", at.elapsed());
    assert_eq!(start.fence.attempt, warm.fence.attempt + 1);
}

/// Wave 5 end to end through `/api/v1` writes and the node link:
/// - `ThreadCreate { branch, worktree }` lands on the thread and in `StartSession.workdir`;
/// - a turn's attachments stream to the node as `HubToNode::Blob` before the command naming them;
/// - context occupancy and slash commands from the node show on the thread, spend is still booked;
/// - `ThreadCompact` is refused mid-turn, then reaches the node's session and records its answer.
#[tokio::test(flavor = "multi_thread")]
async fn thread_branch_attachments_context_and_compact_reach_the_node() {
    use base64::Engine as _;
    use ut_protocol::api::{Command, ErrorCode, Query, QueryResult, Reply, WriteResult};

    let r = rig_with(NodeOptions {
        ack_ms: 10_000,
        ..fast()
    })
    .await;
    let mut node = connect(&r.hub, None);
    node.granted().await;
    let api = r.hub.api().unwrap().clone();
    let write = |op: &'static str, cmd: Command| {
        let api = api.clone();
        async move { crate::api::write_as(&api, "dev_mac", op, cmd).await }
    };
    let thread = |lane: LaneId| {
        let api = api.clone();
        async move {
            match crate::api::query_as(&api, Query::ThreadGet { lane }).await {
                Reply::Ok {
                    result: QueryResult::ThreadGet(t),
                } => t,
                other => panic!("{other:?}"),
            }
        }
    };

    let Reply::Written(ack) = write(
        "w5-create",
        Command::ThreadCreate {
            project: None,
            title: Some("Branch work".into()),
            role: None,
            agent: None,
            workdir: Some("/work/demo".into()),
            branch: Some("  feat/demo ".into()),
            worktree: true,
        },
    )
    .await
    else {
        panic!("create failed");
    };
    let WriteResult::ThreadCreated { lane } = ack.result else {
        panic!("{ack:?}");
    };
    let wd = thread(lane.clone()).await.workdir.expect("workdir");
    assert_eq!(
        (wd.path.as_str(), wd.branch.as_deref(), wd.worktree),
        ("/work/demo", Some("feat/demo"), true)
    );

    // Upload a small PNG, then send it with the message.
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR-w5".to_vec();
    let sha = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&png));
    let blob = BlobRef(format!("blob:{sha}"));
    assert!(matches!(
        write(
            "w5-blob",
            Command::BlobPut {
                sha256: sha.clone(),
                offset: 0,
                total: png.len() as u64,
                data: base64::engine::general_purpose::STANDARD.encode(&png),
            },
        )
        .await,
        Reply::Written(_)
    ));
    // A blob the hub never got is refused at send time, not on every delivery retry.
    let Reply::Error(e) = write(
        "w5-send-missing",
        Command::ThreadSend {
            lane: lane.clone(),
            text: "x".into(),
            attachments: vec![BlobRef(format!("blob:{}", "0".repeat(64)))],
            mode: None,
        },
    )
    .await
    else {
        panic!("missing blob accepted");
    };
    assert_eq!(e.code, ErrorCode::BadRequest);
    assert!(matches!(
        write(
            "w5-send",
            Command::ThreadSend {
                lane: lane.clone(),
                text: "see screenshot".into(),
                attachments: vec![blob.clone(), blob.clone()],
                mode: None,
            },
        )
        .await,
        Reply::Written(_)
    ));

    // The blob arrives (once) before the StartSession that names it.
    let mut chunks = Vec::new();
    let (cmd_id, start) = loop {
        match node.next().await {
            HubToNode::Blob(c) => chunks.push(c),
            HubToNode::Command(c) => {
                if let NodeCmd::StartSession(s) = c.cmd {
                    break (c.id, *s);
                }
            }
            _ => {}
        }
    };
    assert_eq!(chunks.len(), 1, "a blob named twice is streamed once");
    assert_eq!(chunks[0].blob, blob);
    assert!(chunks[0].done);
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&chunks[0].data)
            .unwrap(),
        png
    );
    assert_eq!(start.fence.lane, lane);
    assert_eq!(start.input.attachments, vec![blob.clone(), blob.clone()]);
    assert_eq!(start.workdir.branch.as_deref(), Some("feat/demo"));
    assert!(start.workdir.worktree);
    assert_eq!(start.workdir.path.as_deref(), Some("/work/demo"));
    node.send(NodeFrame::Result(CommandResult {
        id: cmd_id,
        outcome: CommandOutcome::Ok,
    }))
    .await;

    // Mid-turn: occupancy and commands show on the thread; compaction is refused while it runs.
    node.event(
        &start.fence,
        1,
        AgentEvent::Usage {
            input_tokens: None,
            output_tokens: None,
            cost_usd: None,
            used: Some(91_000),
            size: Some(200_000),
        },
    )
    .await;
    node.event(
        &start.fence,
        2,
        AgentEvent::Commands {
            commands: vec!["compact".into(), "review".into()],
        },
    )
    .await;
    node.event(
        &start.fence,
        3,
        AgentEvent::Usage {
            input_tokens: Some(10),
            output_tokens: Some(5),
            cost_usd: None,
            used: None,
            size: None,
        },
    )
    .await;
    let l = lane.0.clone();
    eventually(
        &r.store,
        &format!("SELECT COUNT(*) FROM lanes WHERE id = '{l}' AND context_used = 91000"),
        1,
    )
    .await;
    eventually(
        &r.store,
        &format!("SELECT COUNT(*) FROM usage WHERE lane = '{l}' AND input_tokens = 10"),
        1,
    )
    .await;
    let rows: i64 = val(
        &r.store,
        format!("SELECT COUNT(*) FROM usage WHERE lane = '{l}'"),
    )
    .await;
    assert_eq!(rows, 1, "occupancy alone is not booked as spend");
    let t = thread(lane.clone()).await;
    assert_eq!(
        (t.context_used, t.context_size),
        (Some(91_000), Some(200_000))
    );
    assert_eq!(t.available_commands, vec!["compact", "review"]);
    node.beat(vec![session(&start.fence, true)]).await;
    let Reply::Error(e) = write(
        "w5-compact-busy",
        Command::ThreadCompact {
            lane: lane.clone(),
            instructions: None,
        },
    )
    .await
    else {
        panic!("compaction mid-turn accepted");
    };
    assert_eq!(e.code, ErrorCode::Conflict);

    // Turn over, session idle: the compaction goes to the node's session with the instructions.
    node.event(&start.fence, 4, turn_end_ev()).await;
    eventually(
        &r.store,
        &format!("SELECT COUNT(*) FROM runs WHERE lane = '{l}' AND status = 'done'"),
        1,
    )
    .await;
    node.beat(vec![session(&start.fence, false)]).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(matches!(
        write(
            "w5-compact",
            Command::ThreadCompact {
                lane: lane.clone(),
                instructions: Some("  keep the decisions ".into()),
            },
        )
        .await,
        Reply::Written(_)
    ));
    let (cid, fence, instructions) = loop {
        let c = node.command().await;
        if let NodeCmd::Compact {
            fence,
            instructions,
        } = c.cmd
        {
            break (c.id, fence, instructions);
        }
    };
    assert_eq!(fence, start.fence);
    assert_eq!(instructions.as_deref(), Some("keep the decisions"));
    node.send(NodeFrame::Result(CommandResult {
        id: cid,
        outcome: CommandOutcome::Compacted {
            context_used: Some(12_000),
            context_size: Some(200_000),
            commands: vec![],
            via: Some("session/compact".into()),
        },
    }))
    .await;
    eventually(
        &r.store,
        &format!("SELECT COUNT(*) FROM lanes WHERE id = '{l}' AND context_used = 12000"),
        1,
    )
    .await;
    assert_eq!(
        thread(lane.clone()).await.available_commands,
        vec!["compact", "review"],
        "an empty command list in the answer keeps the known one"
    );
}

/// Live 12-14 regression: `AgentEvent::Error` must write a `kind = 'notice'` timeline item rather
/// than queuing a `lane_inputs` row with `wake = true`, so it never renders as a user bubble or
/// starts a bogus follow-up agent turn after the run ends.
#[tokio::test(flavor = "multi_thread")]
async fn agent_error_records_notice_without_queuing_a_followup_input() {
    let r = rig_with(fast()).await;
    let mut node = connect(&r.hub, None);
    node.granted().await;

    r.lanes.post(user("err-1", "do work")).await.unwrap();
    let start = loop {
        let c = node.command().await;
        if let NodeCmd::StartSession(s) = c.cmd {
            node.send(NodeFrame::Result(CommandResult {
                id: c.id,
                outcome: CommandOutcome::Ok,
            }))
            .await;
            break *s;
        }
    };
    let inputs_before: i64 = val(
        &r.store,
        "SELECT COUNT(*) FROM inputs WHERE lane = 'console:main'".into(),
    )
    .await;

    node.event(
        &start.fence,
        1,
        AgentEvent::Error {
            class: ErrorClass::Network,
            fingerprint: "network:deadbeef".into(),
            message: "session/prompt timed out after 900s".into(),
            retry_at: None,
        },
    )
    .await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM run_items WHERE lane = 'console:main' AND kind = 'notice' AND text LIKE '%agent_error%'",
        1,
    )
    .await;

    // Duplicate replay of the same error seq stays idempotent.
    node.event(
        &start.fence,
        1,
        AgentEvent::Error {
            class: ErrorClass::Network,
            fingerprint: "network:deadbeef".into(),
            message: "session/prompt timed out after 900s".into(),
            retry_at: None,
        },
    )
    .await;

    node.event(&start.fence, 2, turn_end_ev()).await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE lane = 'console:main' AND status = 'done'",
        1,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(120)).await;

    let inputs_after: i64 = val(
        &r.store,
        "SELECT COUNT(*) FROM inputs WHERE lane = 'console:main'".into(),
    )
    .await;
    assert_eq!(
        inputs_after, inputs_before,
        "AgentEvent::Error must not insert into inputs"
    );
    let notices: i64 = val(
        &r.store,
        "SELECT COUNT(*) FROM run_items WHERE lane = 'console:main' AND kind = 'notice' AND text LIKE '%agent_error%'".into(),
    )
    .await;
    assert_eq!(notices, 1, "idempotent notice row");
    let total_runs: i64 = val(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE lane = 'console:main'".into(),
    )
    .await;
    assert_eq!(
        total_runs, 1,
        "AgentEvent::Error must not trigger a follow-up agent run"
    );
}

#[tokio::test]
async fn wave_a_live_deltas_cover_thought_without_duplicating_chunk_one_and_preserve_tool_diff() {
    let r = rig_with(fast()).await;
    let api = r.hub.api().expect("rig attaches api");
    let mut deltas = api.subscribe_deltas();

    let mut node = connect(&r.hub, None);
    r.hub.tick_once().await.unwrap();
    let _grant = node.command().await;

    r.lanes.post(user("m1", "stream test")).await.unwrap();
    let start = match node.command().await.cmd {
        NodeCmd::StartSession(s) => s,
        other => panic!("expected StartSession, got {other:?}"),
    };

    // Chunk 1 creates the row (Durable carries chunk 1, so NO duplicate Delta for chunk 1).
    node.event(
        &start.fence,
        1,
        AgentEvent::ThoughtChunk {
            item: "t1".into(),
            text: "思考1".into(),
        },
    )
    .await;
    // Chunk 2 takes the fast path and emits Delta(chunk_seq = 1) for ThoughtChunk too!
    node.event(
        &start.fence,
        2,
        AgentEvent::ThoughtChunk {
            item: "t1".into(),
            text: "思考2".into(),
        },
    )
    .await;
    let d_thought = tokio::time::timeout(Duration::from_secs(2), deltas.recv())
        .await
        .expect("thought delta timeout")
        .expect("thought delta recv");
    assert_eq!(d_thought.chunk_seq, 1);
    assert_eq!(d_thought.text, "思考2");

    node.event(
        &start.fence,
        3,
        AgentEvent::MessageChunk {
            item: "a1".into(),
            text: "答复1".into(),
        },
    )
    .await;
    node.event(
        &start.fence,
        4,
        AgentEvent::MessageChunk {
            item: "a1".into(),
            text: "答复2".into(),
        },
    )
    .await;
    let d_msg = tokio::time::timeout(Duration::from_secs(2), deltas.recv())
        .await
        .expect("msg delta timeout")
        .expect("msg delta recv");
    assert_eq!(d_msg.chunk_seq, 1);
    assert_eq!(d_msg.text, "答复2");

    // ToolUpdate with inline unified diff (no blob) preserves unified diff for `活页 · Diff`.
    node.event(
        &start.fence,
        5,
        AgentEvent::ToolCall {
            item: "tool1".into(),
            title: "edit src/lib.rs".into(),
            kind: Some("edit".into()),
            input_summary: Some("src/lib.rs".into()),
            locations: vec![],
        },
    )
    .await;
    node.event(
        &start.fence,
        6,
        AgentEvent::ToolUpdate {
            item: "tool1".into(),
            status: ut_protocol::node::ToolStatus::Completed,
            output_summary: Some("ok".into()),
            diff: Some(ut_protocol::api::views::DiffPayload {
                files: vec![ut_protocol::api::views::DiffFileStat {
                    path: "src/lib.rs".into(),
                    added: 2,
                    removed: 1,
                }],
                unified: Some(
                    "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,2 @@\n-old\n+new\n+line2\n"
                        .into(),
                ),
                blob: None,
            }),
        },
    )
    .await;
    node.event(&start.fence, 7, turn_end_ev()).await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE lane = 'console:main' AND status = 'done'",
        1,
    )
    .await;

    let diff = r
        .store
        .read(|c| crate::api::views::lane_tool_diff(c, "console:main").map_err(StoreError::from))
        .await
        .unwrap();
    assert_eq!(diff.files.len(), 1);
    assert!(
        diff.unified.as_deref().is_some_and(|u| u.contains("+new")),
        "inline tool unified diff must be preserved: {diff:?}"
    );
}

#[tokio::test]
async fn wave_a_warm_session_passes_updated_model_and_switches_agent_cleanly() {
    let r = rig_with(fast()).await;
    let mut node = connect_as(
        &r.hub,
        "dev_mac",
        vec![probe("agy", false), probe("claude", false)],
        None,
        vec![],
    );
    r.hub.tick_once().await.unwrap();
    let _grant = node.command().await;

    // Turn 1 starts a session with agy.
    r.lanes.post(user("m1", "turn 1")).await.unwrap();
    let start1 = match node.command().await.cmd {
        NodeCmd::StartSession(s) => s,
        other => panic!("expected StartSession, got {other:?}"),
    };
    node.event(
        &start1.fence,
        1,
        AgentEvent::SessionStarted {
            session_ref: "s1".into(),
            resumed: false,
            resolved_cwd: None,
            agent: None,
            config_status: None,
        },
    )
    .await;
    node.event(&start1.fence, 2, turn_end_ev()).await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE lane = 'console:main' AND status = 'done'",
        1,
    )
    .await;

    // Switch model + thinking on the same agent (`agy`): MUST reuse warm session via Prompt.agent!
    let updated_agy = ut_protocol::api::types::AgentSpec {
        agent: AgentId("agy".into()),
        model: Some("gemini-pro-next".into()),
        thinking: Some("high".into()),
    };
    let agy_json = serde_json::to_string(&updated_agy).unwrap();
    r.store
        .write(move |tx| {
            tx.execute(
                "UPDATE lanes SET agent_override_json = ?1 WHERE id = 'console:main'",
                [agy_json],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    r.lanes
        .post(user("m2", "turn 2 with new model"))
        .await
        .unwrap();
    let cmd2 = node.command().await;
    let NodeCmd::Prompt {
        fence: fence2,
        agent: prompt_agent,
        interject: false,
        ..
    } = cmd2.cmd
    else {
        panic!(
            "expected warm Prompt with updated model, got {:?}",
            cmd2.cmd
        );
    };
    assert_eq!(prompt_agent.map(|b| *b), Some(updated_agy));
    node.event(&fence2, 1, turn_end_ev()).await;
    eventually(
        &r.store,
        "SELECT COUNT(*) FROM runs WHERE lane = 'console:main' AND status = 'done'",
        2,
    )
    .await;

    // Now switch the underlying agent binary (`agy` -> `claude`): MUST open a fresh StartSession!
    let claude_spec = ut_protocol::api::types::AgentSpec {
        agent: AgentId("claude".into()),
        model: Some("claude-sonnet".into()),
        thinking: None,
    };
    let claude_json = serde_json::to_string(&claude_spec).unwrap();
    r.store
        .write(move |tx| {
            tx.execute(
                "UPDATE lanes SET agent_override_json = ?1 WHERE id = 'console:main'",
                [claude_json],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();

    r.lanes.post(user("m3", "turn 3 on claude")).await.unwrap();
    let cmd3 = node.command().await;
    let NodeCmd::StartSession(start3) = cmd3.cmd else {
        panic!(
            "switching agent binary must open StartSession, got {:?}",
            cmd3.cmd
        );
    };
    assert_eq!(start3.agent, claude_spec);
    assert!(
        start3.resume.is_none(),
        "different agent must not resume agy session_ref"
    );
}
