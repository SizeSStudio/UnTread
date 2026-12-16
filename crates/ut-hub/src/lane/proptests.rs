//! 12 §7.3 as randomized state-machine tests over the real store, each step checked against an
//! independent model (not a copy of the implementation's queries):
//! - `DispatcherInbox`: one run per lane, barriers (an exclusive input runs alone, after everything before
//!   it, and nothing joins or interjects while it is open), only `user` + `owner` interjects, no mixed
//!   origins, seat gating (phase and holder), `can_start`, restart recovery with and without side effects,
//!   interruption and "continue", clock rollback, exactly-once delivery, and nothing left once the system
//!   drains (the async loop is covered in `tests.rs::dispatcher_loop_loses_no_wakeups`).
//! - `TaskLifecycle` (hub side): `attempt` only grows; reports for an old attempt or a repeated `seq`
//!   are dropped.

use std::collections::HashMap;

use proptest::prelude::*;
use rusqlite::params;
use tempfile::TempDir;
use ut_protocol::api::types::{AgentSlot, AgentSpec, DeviceId, Domain, OriginKind, RoleName};
use ut_protocol::api::views::{RunStatus, ThreadKind};
use ut_protocol::node::Fence;

use super::tests::{ev, open, set_seat};
use super::*;
use crate::config::roles::RoleTable;
use crate::store::Store;

const LANES: [&str; 3] = [MAIN_LANE, "th_a", "th_b"];
const PHASES: [&str; 4] = ["active", "vacant", "draining", "blocked"];

#[derive(Debug, Clone)]
enum Op {
    Post {
        lane: usize,
        owner: bool,
        user: bool,
        exclusive: bool,
        defer: u8,
    },
    /// A `kind = user`, `origin = other` row written around `post_in_tx` (a non-conforming poster).
    RawUser(usize),
    Repost(usize),
    Withdraw(usize),
    /// Bit `l` set = the launcher can start on lane `l`.
    Tick(u8),
    Advance(u16),
    ClockBack(u16),
    Begin {
        lane: usize,
        new_session: bool,
    },
    SideEffect(usize),
    Finish {
        lane: usize,
        outcome: u8,
    },
    Answer {
        k: usize,
        applied: bool,
    },
    Seat {
        phase: usize,
        holder: bool,
    },
    /// PR ④'s epoch change, as far as lanes see it: active seat runs end `fenced` and requeue.
    SeatBump,
    /// Bit `l` set = a node still holds lane `l`'s run.
    Restart(u8),
    Resume(usize),
    /// "Don't continue" on the lane's newest interrupted run.
    Abandon(usize),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        5 => (0..3usize, any::<bool>(), any::<bool>(), prop::bool::weighted(0.2), 0..3u8).prop_map(
            |(lane, owner, user, exclusive, defer)| Op::Post { lane, owner, user, exclusive, defer }
        ),
        1 => (0..3usize).prop_map(Op::RawUser),
        1 => (0..64usize).prop_map(Op::Repost),
        1 => (0..64usize).prop_map(Op::Withdraw),
        5 => prop_oneof![4 => Just(0b111u8), 1 => 0..8u8].prop_map(Op::Tick),
        2 => (0..3000u16).prop_map(Op::Advance),
        1 => (0..3000u16).prop_map(Op::ClockBack),
        3 => (0..3usize, prop::bool::weighted(0.2)).prop_map(|(lane, new_session)| Op::Begin { lane, new_session }),
        1 => (0..3usize).prop_map(Op::SideEffect),
        3 => (0..3usize, 0..4u8).prop_map(|(lane, outcome)| Op::Finish { lane, outcome }),
        2 => (0..8usize, any::<bool>()).prop_map(|(k, applied)| Op::Answer { k, applied }),
        1 => (0..4usize, prop::bool::weighted(0.8)).prop_map(|(phase, holder)| Op::Seat { phase, holder }),
        1 => Just(Op::SeatBump),
        1 => (0..8u8).prop_map(Op::Restart),
        1 => (0..3usize).prop_map(Op::Resume),
        1 => (0..3usize).prop_map(Op::Abandon),
    ]
}

/// Where the model thinks an input is.
#[derive(Debug, Clone, PartialEq)]
enum St {
    Queued,
    /// In run `r`'s starting batch.
    Batch(String),
    /// Offered to run `r` as an interjection, no answer yet.
    Offered(String),
    /// Interjection the node applied to run `r`.
    Applied(String),
    Done,
    Failed,
    Withdrawn,
    /// Run `r` was interrupted; waits for "continue".
    Interrupted(String),
    /// The owner abandoned the interrupted run instead.
    Dropped,
}

impl St {
    fn db(&self) -> (&'static str, Option<&str>) {
        match self {
            St::Queued => ("received", None),
            St::Batch(r) | St::Offered(r) | St::Applied(r) => ("processing", Some(r)),
            St::Done => ("done", None),
            St::Failed => ("failed", None),
            St::Withdrawn => ("withdrawn", None),
            St::Dropped => ("dropped", None),
            St::Interrupted(_) => ("interrupted", None),
        }
    }

    fn open(&self) -> bool {
        matches!(
            self,
            St::Queued | St::Batch(_) | St::Offered(_) | St::Applied(_)
        )
    }
}

#[derive(Debug, Clone)]
struct MInput {
    id: InputId,
    num: i64,
    lane: usize,
    owner: bool,
    user: bool,
    exclusive: bool,
    not_before: Option<TsMs>,
    st: St,
    ev: Option<LaneEvent>,
    /// Already offered as an interjection (answered "not applied" or left unanswered): it waits for a
    /// batch and is not offered again.
    tried: bool,
}

struct Live {
    start: RunStart,
    fence: Fence,
    /// Got at least one node event (the run is `running`).
    running: bool,
    seq: u64,
    side_effect: bool,
}

struct Seat {
    epoch: i64,
    phase: &'static str,
    holder: Option<&'static str>,
}

struct World {
    _dir: TempDir,
    store: Store,
    now: TsMs,
    inputs: Vec<MInput>,
    live: HashMap<String, Live>,
    interjects: Vec<InterjectRequest>,
    /// Input → how many runs that ended done/stopped delivered it (batch or applied interjection).
    delivered: HashMap<InputId, u32>,
    seat: Seat,
    /// Interrupted runs per lane, oldest first.
    interrupted: HashMap<usize, Vec<String>>,
    raw: usize,
}

fn lane_ix(lane: &str) -> usize {
    LANES.iter().position(|l| *l == lane).unwrap()
}

impl World {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let store = open(&dir);
        store
            .write_blocking(|tx| {
                ensure_main_lane(tx)?;
                for l in &LANES[1..] {
                    ensure_lane(
                        tx,
                        &LaneSpec::new(*l, ThreadKind::General, Domain::Work, RoleName::Patrol),
                    )?;
                }
                Ok::<_, LaneError>(())
            })
            .unwrap();
        set_seat(&store, 1, "active", Some("dev_mac"));
        Self {
            _dir: dir,
            store,
            now: 1_800_000_000_000,
            inputs: Vec::new(),
            live: HashMap::new(),
            interjects: Vec::new(),
            delivered: HashMap::new(),
            seat: Seat {
                epoch: 1,
                phase: "active",
                holder: Some("dev_mac"),
            },
            interrupted: HashMap::new(),
            raw: 0,
        }
    }

    fn q<T: Send + 'static>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> T {
        self.store
            .read_blocking(move |c| f(c).map_err(LaneError::from))
            .unwrap()
    }

    fn input(&mut self, id: &InputId) -> &mut MInput {
        self.inputs.iter_mut().find(|i| i.id == *id).unwrap()
    }

    fn of_run(&mut self, run: &str) -> impl Iterator<Item = &mut MInput> {
        let run = run.to_owned();
        self.inputs.iter_mut().filter(move |i| match &i.st {
            St::Batch(r) | St::Offered(r) | St::Applied(r) => *r == run,
            _ => false,
        })
    }

    fn write_seat(&self) {
        set_seat(
            &self.store,
            self.seat.epoch,
            self.seat.phase,
            self.seat.holder,
        );
    }

    fn apply(&mut self, op: Op) {
        match op {
            Op::Post {
                lane,
                owner,
                user,
                exclusive,
                defer,
            } => {
                let n = self.inputs.len();
                let mut e = ev(
                    LANES[lane],
                    &format!("m{n}"),
                    if owner {
                        OriginKind::Owner
                    } else {
                        OriginKind::Job
                    },
                    if user {
                        InputKind::User
                    } else {
                        InputKind::Timer
                    },
                );
                e.payload.exclusive = exclusive;
                e.not_before = (defer > 0).then(|| self.now + i64::from(defer) * 1_000);
                let ev2 = e.clone();
                let r = self.store.write_blocking(move |tx| post_in_tx(tx, &ev2));
                if user && !owner {
                    assert!(
                        matches!(r, Err(LaneError::UserFromNonOwner(_))),
                        "kind=user from a non-owner must be refused: {r:?}"
                    );
                    return self.check();
                }
                let p = r.unwrap();
                assert!(!p.duplicate);
                self.inputs.push(MInput {
                    num: p.input.0.parse().unwrap(),
                    id: p.input,
                    lane,
                    owner,
                    user,
                    exclusive,
                    not_before: e.not_before,
                    st: St::Queued,
                    ev: Some(e),
                    tried: false,
                });
            }
            Op::RawUser(lane) => {
                self.raw += 1;
                let key = format!("raw{}", self.raw);
                let k2 = key.clone();
                let id = self
                    .store
                    .write_blocking(move |tx| {
                        tx.execute(
                            "INSERT INTO inputs(lane, kind, source, source_msg_id, origin_kind, origin_label,
                                                payload_json, status, ts)
                             VALUES (?1, 'user', 'raw', ?2, 'other', 'someone', '{\"text\":\"raw\"}', 'received', 0)",
                            params![LANES[lane], k2],
                        )?;
                        Ok::<_, LaneError>(tx.last_insert_rowid())
                    })
                    .unwrap();
                self.inputs.push(MInput {
                    id: InputId(id.to_string()),
                    num: id,
                    lane,
                    owner: false,
                    user: true,
                    exclusive: false,
                    not_before: None,
                    st: St::Queued,
                    ev: None,
                    tried: false,
                });
            }
            Op::Repost(k) => {
                let posted: Vec<&MInput> = self.inputs.iter().filter(|i| i.ev.is_some()).collect();
                if let Some(i) = posted.get(k % posted.len().max(1)) {
                    let (e, id) = (i.ev.clone().unwrap(), i.id.clone());
                    let p = self
                        .store
                        .write_blocking(move |tx| post_in_tx(tx, &e))
                        .unwrap();
                    assert!(p.duplicate, "replay must dedupe");
                    assert_eq!(p.input, id);
                }
            }
            Op::Withdraw(k) => {
                if !self.inputs.is_empty() {
                    let k = k % self.inputs.len();
                    let id = self.inputs[k].id.clone();
                    let got = self
                        .store
                        .write_blocking(move |tx| withdraw_in_tx(tx, &id))
                        .unwrap();
                    let want = self.inputs[k].st == St::Queued;
                    assert_eq!(got, want, "withdraw only takes queued inputs");
                    if want {
                        self.inputs[k].st = St::Withdrawn;
                    }
                }
            }
            Op::Tick(mask) => self.tick(mask),
            Op::Advance(ms) => self.now += i64::from(ms),
            Op::ClockBack(ms) => self.now -= i64::from(ms),
            Op::Begin { lane, new_session } => {
                let Some(live) = self.live.get_mut(LANES[lane]) else {
                    return self.check();
                };
                if new_session && !live.running {
                    let run = live.start.run.clone();
                    let attempt = self
                        .store
                        .write_blocking(move |tx| {
                            open_session(
                                tx,
                                &run,
                                &DeviceId("dev".into()),
                                &AgentSpec {
                                    agent: "agy".into(),
                                    model: None,
                                    thinking: None,
                                },
                                AgentSlot::Primary,
                                "handoff",
                            )
                        })
                        .unwrap();
                    assert_eq!(attempt, live.fence.attempt + 1, "attempt grows by one");
                    live.fence.attempt = attempt;
                    live.seq = 0;
                }
                live.seq += 1;
                let (f, s) = (live.fence.clone(), live.seq);
                let a = self
                    .store
                    .write_blocking(move |tx| accept_event(tx, &f, s))
                    .unwrap();
                assert_eq!(a, Accept::Fresh);
                live.running = true;
            }
            Op::SideEffect(lane) => {
                let Some(live) = self.live.get_mut(LANES[lane]) else {
                    return self.check();
                };
                let run = live.start.run.clone();
                assert!(
                    self.store
                        .write_blocking(move |tx| note_side_effect(tx, &run))
                        .unwrap()
                );
                live.side_effect = true;
            }
            Op::Finish { lane, outcome } => {
                let Some(live) = self.live.remove(LANES[lane]) else {
                    return self.check();
                };
                let end = match outcome {
                    0 => RunEnd::new(RunStatus::Done),
                    1 => RunEnd::new(RunStatus::Failed),
                    2 => RunEnd {
                        requeue: Some(Some(self.now + 500)),
                        ..RunEnd::new(RunStatus::Failed)
                    },
                    _ => RunEnd::new(RunStatus::Stopped),
                };
                let f = live.fence.clone();
                let end2 = end.clone();
                let r = self
                    .store
                    .write_blocking(move |tx| finish_run(tx, &f, &end2))
                    .unwrap();
                assert!(r.is_ok(), "current fence accepted: {r:?}");
                self.settle(&live.start.run.0, &end);
                self.interjects.retain(|r| r.fence.run != live.start.run);
                // A late report for the ended run is dropped.
                let f = live.fence.clone();
                let late = self
                    .store
                    .write_blocking(move |tx| accept_event(tx, &f, 999))
                    .unwrap();
                assert!(matches!(late, Accept::Stale(_)));
            }
            Op::Answer { k, applied } => {
                if self.interjects.is_empty() {
                    return self.check();
                }
                let req = self.interjects.remove(k % self.interjects.len());
                for i in &req.inputs {
                    let (f, id) = (req.fence.clone(), i.id.clone());
                    let r = self
                        .store
                        .write_blocking(move |tx| interject_result(tx, &f, &id, applied))
                        .unwrap();
                    let offered = self.input(&i.id).st == St::Offered(req.fence.run.0.clone());
                    assert_eq!(r, Ok(offered), "answer lands only on a live offer");
                    if offered {
                        self.input(&i.id).tried = true;
                        self.input(&i.id).st = if applied {
                            St::Applied(req.fence.run.0.clone())
                        } else {
                            St::Queued
                        };
                    }
                }
            }
            Op::Seat { phase, holder } => {
                self.seat.phase = PHASES[phase];
                self.seat.holder = holder.then_some("dev_mac");
                self.write_seat();
            }
            Op::SeatBump => {
                // ④ moves the epoch first and fences the runs after: in between, the old run is still
                // active and only the epoch check stops its reports.
                self.seat.epoch += 1;
                self.seat.phase = "active";
                self.seat.holder = Some("dev_vps");
                self.write_seat();
                let live = self.live.remove(MAIN_LANE);
                self.interjects.retain(|r| r.fence.lane.0 != MAIN_LANE);
                if let Some(live) = live {
                    let current = Some(self.seat.epoch as u64);
                    let (f, s) = (live.fence.clone(), live.seq + 1);
                    let got = self
                        .store
                        .write_blocking(move |tx| accept_event(tx, &f, s))
                        .unwrap();
                    assert_eq!(
                        got,
                        Accept::Stale(StaleWhy::OldEpoch { current }),
                        "a report under the old epoch is dropped"
                    );
                    let run = live.start.run.clone();
                    let end = RunEnd {
                        requeue: Some(None),
                        ..RunEnd::new(RunStatus::Fenced)
                    };
                    let end2 = end.clone();
                    assert!(
                        self.store
                            .write_blocking(move |tx| end_run(tx, &run, &end2))
                            .unwrap()
                    );
                    self.settle(&live.start.run.0, &end);
                }
            }
            Op::Restart(mask) => self.restart(mask),
            Op::Resume(lane) => {
                let latest = self.interrupted.get_mut(&lane).and_then(|runs| {
                    // The newest interrupted run that still has inputs waiting.
                    while let Some(r) = runs.last() {
                        if self_has_interrupted(&self.inputs, r) {
                            return runs.pop();
                        }
                        runs.pop();
                    }
                    None
                });
                let got = self
                    .store
                    .write_blocking(move |tx| {
                        resume_interrupted_in_tx(tx, &LaneId(LANES[lane].into()))
                    })
                    .unwrap();
                let mut want = 0;
                if let Some(run) = latest {
                    for i in &mut self.inputs {
                        if i.st == St::Interrupted(run.clone()) {
                            i.st = St::Queued;
                            i.tried = false;
                            want += 1;
                        }
                    }
                }
                assert_eq!(
                    got, want,
                    "continue re-queues the latest interrupted batch only"
                );
            }
            Op::Abandon(lane) => {
                let Some(run) = self.interrupted.get_mut(&lane).and_then(|runs| runs.pop()) else {
                    return self.check();
                };
                let r = RunId(run.clone());
                let got = self
                    .store
                    .write_blocking(move |tx| abandon_run_in_tx(tx, &r))
                    .unwrap();
                let mut want = 0;
                for i in &mut self.inputs {
                    if i.st == St::Interrupted(run.clone()) {
                        i.st = St::Dropped;
                        want += 1;
                    }
                }
                assert_eq!(got, want, "abandon drops exactly that run's inputs");
                let waiting = self.store.read_blocking(interrupted_waiting).unwrap();
                assert!(
                    !waiting.iter().any(|w| w.target.id == run),
                    "abandoned run still waits for the owner"
                );
            }
        }
        self.check();
    }

    /// Model of how a run's inputs settle when it ends.
    fn settle(&mut self, run: &str, end: &RunEnd) {
        let ok =
            matches!(end.status, RunStatus::Done | RunStatus::Stopped) && end.requeue.is_none();
        let ids: Vec<InputId> = self.of_run(run).map(|i| i.id.clone()).collect();
        for id in ids {
            let i = self.input(&id);
            let st = std::mem::replace(&mut i.st, St::Queued);
            match (st, end.requeue) {
                // Never seen by the agent as far as the hub knows: back to the queue (not re-offered).
                (St::Offered(_), _) => i.tried = true,
                (_, Some(nb)) => {
                    i.not_before = nb;
                    i.tried = false;
                }
                (_, None) => {
                    i.st = match end.status {
                        RunStatus::Done | RunStatus::Stopped => St::Done,
                        RunStatus::Interrupted => St::Interrupted(run.to_owned()),
                        _ => St::Failed,
                    };
                }
            }
            let done = i.st == St::Done;
            if ok && done {
                *self.delivered.entry(id).or_default() += 1;
            }
        }
    }

    fn restart(&mut self, mask: u8) {
        let mut boot: Vec<RunId> = self.live.values().map(|l| l.start.run.clone()).collect();
        boot.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            self.store.read_blocking(active_runs).unwrap(),
            boot,
            "boot set = the runs the model has live"
        );
        let held: Vec<RunId> = (0..LANES.len())
            .filter(|l| mask & (1 << l) != 0)
            .filter_map(|l| self.live.get(LANES[l]).map(|v| v.start.run.clone()))
            .collect();
        let held2 = held.clone();
        let mut ended = self
            .store
            .write_blocking(move |tx| recover_runs(tx, &boot, &|r| held2.contains(r)))
            .unwrap();
        ended.sort_by(|a, b| a.0.cmp(&b.0));
        let lanes: Vec<String> = self.live.keys().cloned().collect();
        let mut want = Vec::new();
        for lane in lanes {
            if held.contains(&self.live[&lane].start.run) {
                continue;
            }
            let live = self.live.remove(&lane).unwrap();
            let run = live.start.run.clone();
            want.push(run.clone());
            self.interjects.retain(|r| r.fence.run != run);
            // Only a run the agent never got going on re-runs by itself.
            let fresh = !live.running && !live.side_effect;
            let end = if fresh {
                RunEnd {
                    requeue: Some(None),
                    ..RunEnd::new(RunStatus::Failed)
                }
            } else {
                self.interrupted
                    .entry(lane_ix(&lane))
                    .or_default()
                    .push(run.0.clone());
                RunEnd::new(RunStatus::Interrupted)
            };
            self.settle(&run.0, &end);
        }
        want.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(ended, want, "recovered exactly the unheld boot runs");
    }

    fn tick(&mut self, mask: u8) {
        let now = self.now;
        let allowed = move |l: &LaneInfo| mask & (1 << lane_ix(&l.id.0)) != 0;
        let out = self
            .store
            .write_blocking(move |tx| tick(tx, now, &RoleTable::defaults(), &allowed))
            .unwrap();
        assert!(out.unknown_lanes.is_empty());
        for a in out.actions {
            match a {
                Action::Start(run) => {
                    self.check_start(&run, mask);
                    for i in &run.inputs {
                        let m = self.input(&i.id);
                        m.st = St::Batch(run.run.0.clone());
                        m.tried = false;
                    }
                    self.live.insert(
                        run.lane.id.0.clone(),
                        Live {
                            fence: run.fence(),
                            start: *run,
                            running: false,
                            seq: 0,
                            side_effect: false,
                        },
                    );
                }
                Action::Interject(req) => {
                    self.check_interject(&req);
                    for i in &req.inputs {
                        self.input(&i.id).st = St::Offered(req.fence.run.0.clone());
                    }
                    self.interjects.push(req);
                }
            }
        }
        self.check_interject_liveness();
    }

    /// Independent of the dispatcher's queries: after a tick, every queued owner `user` input that is due,
    /// was never offered, and has no open exclusive input before it on its lane has been offered to that
    /// lane's running turn, unless the turn belongs to an exclusive input. (Catches "never interjects".)
    fn check_interject_liveness(&self) {
        for (lane_id, live) in &self.live {
            if !live.running {
                continue;
            }
            let lane = lane_ix(lane_id);
            let run = &live.start.run.0;
            let exclusive_run = self
                .inputs
                .iter()
                .any(|x| x.exclusive && x.st == St::Batch(run.clone()));
            if exclusive_run {
                continue;
            }
            for m in &self.inputs {
                let due = m.not_before.is_none_or(|t| t <= self.now);
                if m.lane != lane || m.st != St::Queued || !m.user || !m.owner || m.tried || !due {
                    continue;
                }
                let barred = self
                    .inputs
                    .iter()
                    .any(|x| x.lane == lane && x.exclusive && x.st.open() && x.num <= m.num);
                assert!(
                    barred,
                    "owner input {} waited while run {run} was open for interjections",
                    m.num
                );
            }
        }
    }

    /// No queued exclusive input on `lane` may precede `num` (nothing jumps a barrier).
    fn check_no_barrier_before(&self, lane: usize, num: i64) {
        for x in &self.inputs {
            if x.lane == lane && x.exclusive && x.st.open() && x.num < num {
                panic!("input {num} jumped exclusive input {}", x.num);
            }
        }
    }

    fn check_start(&self, run: &RunStart, mask: u8) {
        let lane = lane_ix(&run.lane.id.0);
        assert!(
            mask & (1 << lane) != 0,
            "started on a lane the launcher refused"
        );
        assert!(
            !self.live.contains_key(&run.lane.id.0),
            "second run started on {lane}"
        );
        assert!(!run.inputs.is_empty());
        if run.lane.seat_lane {
            assert_eq!(
                self.seat.phase, "active",
                "seat lane ran while the seat was {}",
                self.seat.phase
            );
            let holder = self.seat.holder.expect("seat lane ran with no holder");
            assert_eq!(run.node.as_ref().map(|n| n.0.as_str()), Some(holder));
            assert_eq!(run.epoch, Some(self.seat.epoch as u64));
            assert_eq!(run.fence().epoch, Some(self.seat.epoch as u64));
        }
        for i in &run.inputs {
            let m = self.inputs.iter().find(|x| x.id == i.id).unwrap();
            assert_eq!(m.st, St::Queued, "started an input that was not queued");
            assert_eq!(m.lane, lane);
            assert!(
                m.not_before.is_none_or(|t| t <= self.now),
                "deferred input taken early"
            );
            assert_eq!(i.origin.kind, run.origin.kind, "origins mixed in one run");
        }
        if run.inputs.iter().any(|i| i.payload.exclusive) {
            assert_eq!(run.inputs.len(), 1, "exclusive input runs alone");
            let num: i64 = run.inputs[0].id.0.parse().unwrap();
            for x in &self.inputs {
                assert!(
                    !(x.lane == lane && x.num < num && x.st.open()),
                    "exclusive input {num} started with earlier input {} open",
                    x.num
                );
            }
        } else {
            for i in &run.inputs {
                self.check_no_barrier_before(lane, i.id.0.parse().unwrap());
            }
        }
    }

    fn check_interject(&self, req: &InterjectRequest) {
        let live = self
            .live
            .get(&req.fence.lane.0)
            .expect("interject into a live run");
        assert!(live.running, "interject only into a running turn");
        assert_eq!(req.fence, live.fence);
        let lane = lane_ix(&req.fence.lane.0);
        // An exclusive input anywhere in the run (its batch) is a barrier for the whole run.
        for x in &self.inputs {
            if x.st == St::Batch(live.start.run.0.clone()) {
                assert!(
                    !x.exclusive,
                    "offered into the run of exclusive input {}",
                    x.num
                );
            }
        }
        for i in &req.inputs {
            let m = self.inputs.iter().find(|x| x.id == i.id).unwrap();
            assert!(
                m.user && m.owner,
                "only the owner's own words interject (input {})",
                m.num
            );
            assert_eq!(m.st, St::Queued);
            assert!(!m.exclusive);
            assert!(m.not_before.is_none_or(|t| t <= self.now));
            self.check_no_barrier_before(lane, m.num);
        }
    }

    fn check(&self) {
        let rows: HashMap<i64, (String, Option<String>)> = self.q(|c| {
            c.prepare("SELECT id, status, run_id FROM inputs")?
                .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
                .collect()
        });
        assert_eq!(rows.len(), self.inputs.len());
        for m in &self.inputs {
            let (status, run) = &rows[&m.num];
            let (want, want_run) = m.st.db();
            assert_eq!(
                status, want,
                "input {} is {status}, model says {:?}",
                m.num, m.st
            );
            if want == "processing" {
                assert_eq!(
                    run.as_deref(),
                    want_run,
                    "input {} bound to the wrong run",
                    m.num
                );
            }
        }
        let (multi, stray): (i64, i64) = self.q(|c| {
            Ok((
                c.query_row(
                    "SELECT count(*) FROM (SELECT lane FROM runs WHERE status IN ('starting','running')
                     GROUP BY lane HAVING count(*) > 1)",
                    [],
                    |r| r.get(0),
                )?,
                c.query_row(
                    "SELECT count(*) FROM inputs WHERE status = 'received' AND run_id IS NOT NULL",
                    [],
                    |r| r.get(0),
                )?,
            ))
        });
        assert_eq!(multi, 0, "two active runs on one lane");
        assert_eq!(stray, 0, "queued input still bound to a run");
        for (id, n) in &self.delivered {
            assert!(*n <= 1, "input {id} delivered {n} times");
        }
    }

    /// Runs everything to completion; afterwards nothing may be left queued.
    fn drain(&mut self) {
        self.apply(Op::Seat {
            phase: 0,
            holder: true,
        });
        for _ in 0..500 {
            while !self.interjects.is_empty() {
                self.apply(Op::Answer {
                    k: 0,
                    applied: false,
                });
            }
            for l in 0..LANES.len() {
                while self
                    .inputs
                    .iter()
                    .any(|i| i.lane == l && matches!(i.st, St::Interrupted(_)))
                {
                    self.apply(Op::Resume(l));
                }
            }
            let lanes: Vec<usize> = (0..LANES.len())
                .filter(|l| self.live.contains_key(LANES[*l]))
                .collect();
            for l in lanes {
                self.apply(Op::Begin {
                    lane: l,
                    new_session: false,
                });
                self.apply(Op::Finish {
                    lane: l,
                    outcome: 0,
                });
            }
            self.now += 10_000;
            self.apply(Op::Tick(0b111));
            if self.live.is_empty()
                && self.interjects.is_empty()
                && !self
                    .inputs
                    .iter()
                    .any(|i| i.st.open() || matches!(i.st, St::Interrupted(_)))
            {
                break;
            }
        }
        for m in &self.inputs {
            let n = self.delivered.get(&m.id).copied().unwrap_or(0);
            match m.st {
                St::Done => assert_eq!(n, 1, "done input {} delivered {n} times", m.num),
                St::Failed | St::Withdrawn | St::Dropped => {
                    assert_eq!(n, 0, "{:?} input {} delivered", m.st, m.num)
                }
                ref other => panic!(
                    "input {} left {other:?} after draining: lost wake-up",
                    m.num
                ),
            }
        }
    }
}

fn self_has_interrupted(inputs: &[MInput], run: &str) -> bool {
    inputs
        .iter()
        .any(|i| i.st == St::Interrupted(run.to_owned()))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, ..ProptestConfig::default() })]

    #[test]
    fn dispatcher_inbox(ops in prop::collection::vec(op(), 1..100)) {
        let mut w = World::new();
        for o in ops {
            w.apply(o);
        }
        w.drain();
    }

    #[test]
    fn task_lifecycle_attempts(ops in prop::collection::vec((0..4u8, -2i8..=1, 1..6u64), 1..60)) {
        let mut w = World::new();
        w.apply(Op::Post { lane: 1, owner: true, user: true, exclusive: false, defer: 0 });
        w.tick(0b111);
        let mut fence = w.live["th_a"].fence.clone();
        let mut opened = 0u32;
        let mut last_seq = 0u64;
        for (kind, offset, seq) in ops {
            match kind {
                0 => {
                    let run = fence.run.clone();
                    let a = w.store.write_blocking(move |tx| {
                        open_session(tx, &run, &DeviceId("dev".into()),
                            &AgentSpec { agent: "agy".into(), model: None, thinking: None }, AgentSlot::Primary, "handoff")
                    }).unwrap();
                    opened += 1;
                    prop_assert_eq!(a, opened);
                    fence.attempt = a;
                    last_seq = 0;
                }
                1 => {
                    // Finish and start the next run on the lane: attempt carries over.
                    let f = fence.clone();
                    w.store.write_blocking(move |tx| finish_run(tx, &f, &RunEnd::new(RunStatus::Done))).unwrap().unwrap();
                    let run = w.live.remove("th_a").unwrap().start.run.0;
                    w.settle(&run, &RunEnd::new(RunStatus::Done));
                    w.apply(Op::Post { lane: 1, owner: true, user: true, exclusive: false, defer: 0 });
                    w.tick(0b111);
                    let next = w.live["th_a"].fence.clone();
                    prop_assert_eq!(next.attempt, opened);
                    fence = next;
                    last_seq = 0;
                }
                _ => {
                    // Offsets that clamp back onto the current attempt are a current fence.
                    let target = (i64::from(fence.attempt) + i64::from(offset)).max(0) as u32;
                    let mut f = fence.clone();
                    f.attempt = target;
                    let got = w.store.write_blocking(move |tx| accept_event(tx, &f, seq)).unwrap();
                    let want = if target != fence.attempt {
                        Accept::Stale(StaleWhy::OldAttempt { current: opened })
                    } else if seq <= last_seq {
                        Accept::Duplicate
                    } else if seq > last_seq + 1 {
                        Accept::Gap { expected: last_seq + 1 }
                    } else {
                        last_seq = seq;
                        Accept::Fresh
                    };
                    prop_assert_eq!(got, want);
                }
            }
        }
        let attempts: Vec<u32> = w.q(|c| {
            c.prepare("SELECT attempt FROM lane_sessions WHERE lane = 'th_a' ORDER BY rowid")?
                .query_map([], |r| r.get(0))?
                .collect()
        });
        prop_assert_eq!(attempts, (1..=opened).collect::<Vec<_>>());
    }
}
