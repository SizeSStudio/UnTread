//! 12 §7.3 as randomized state-machine tests over the real store:
//! - `DispatcherInbox`: one run per lane, barriers, no mixed origins, exactly-once delivery, nothing left
//!   behind once the system drains (no lost wake-up at the tick level; the async loop is covered in
//!   `tests.rs::dispatcher_loop_loses_no_wakeups`).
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

#[derive(Debug, Clone)]
enum Op {
    Post {
        lane: usize,
        owner: bool,
        user: bool,
        exclusive: bool,
        defer: u8,
    },
    Repost(usize),
    Withdraw(usize),
    Tick,
    Advance(u16),
    Begin {
        lane: usize,
        new_session: bool,
    },
    Finish {
        lane: usize,
        outcome: u8,
    },
    Answer {
        k: usize,
        applied: bool,
    },
    Seat(bool),
    /// PR ④'s epoch change, as far as lanes see it: active seat runs end `fenced` and requeue.
    SeatBump,
    Restart,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        5 => (0..3usize, any::<bool>(), any::<bool>(), prop::bool::weighted(0.15), 0..3u8).prop_map(
            |(lane, owner, user, exclusive, defer)| Op::Post { lane, owner, user, exclusive, defer }
        ),
        1 => (0..64usize).prop_map(Op::Repost),
        1 => (0..64usize).prop_map(Op::Withdraw),
        5 => Just(Op::Tick),
        2 => (0..3000u16).prop_map(Op::Advance),
        3 => (0..3usize, prop::bool::weighted(0.2)).prop_map(|(lane, new_session)| Op::Begin { lane, new_session }),
        3 => (0..3usize, 0..4u8).prop_map(|(lane, outcome)| Op::Finish { lane, outcome }),
        2 => (0..8usize, any::<bool>()).prop_map(|(k, applied)| Op::Answer { k, applied }),
        1 => any::<bool>().prop_map(Op::Seat),
        1 => Just(Op::SeatBump),
        1 => Just(Op::Restart),
    ]
}

struct Live {
    start: RunStart,
    fence: Fence,
    running: bool,
    seq: u64,
    applied: Vec<InputId>,
}

struct World {
    _dir: TempDir,
    store: Store,
    now: TsMs,
    posted: Vec<LaneEvent>,
    ids: Vec<InputId>,
    live: HashMap<String, Live>,
    interjects: Vec<InterjectRequest>,
    /// Input → how many runs that ended done/stopped delivered it (batch or applied interjection).
    delivered: HashMap<InputId, u32>,
    seat_epoch: i64,
}

impl World {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let store = open(&dir);
        store
            .write_blocking(|tx| {
                ensure_lane(tx, &LaneSpec::main())?;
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
            posted: Vec::new(),
            ids: Vec::new(),
            live: HashMap::new(),
            interjects: Vec::new(),
            delivered: HashMap::new(),
            seat_epoch: 1,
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

    fn apply(&mut self, op: Op) {
        match op {
            Op::Post {
                lane,
                owner,
                user,
                exclusive,
                defer,
            } => {
                let n = self.posted.len();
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
                let p = self
                    .store
                    .write_blocking(move |tx| post_in_tx(tx, &ev2))
                    .unwrap();
                assert!(!p.duplicate);
                self.posted.push(e);
                self.ids.push(p.input);
            }
            Op::Repost(k) => {
                if let Some(e) = self.posted.get(k % self.posted.len().max(1)).cloned() {
                    let p = self
                        .store
                        .write_blocking(move |tx| post_in_tx(tx, &e))
                        .unwrap();
                    assert!(p.duplicate, "replay must dedupe");
                }
            }
            Op::Withdraw(k) => {
                if let Some(id) = self.ids.get(k % self.ids.len().max(1)).cloned() {
                    self.store
                        .write_blocking(move |tx| withdraw_in_tx(tx, &id))
                        .unwrap();
                }
            }
            Op::Tick => self.tick(),
            Op::Advance(ms) => self.now += i64::from(ms),
            Op::Begin { lane, new_session } => {
                let Some(live) = self.live.get_mut(LANES[lane]) else {
                    return;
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
            Op::Finish { lane, outcome } => {
                let Some(live) = self.live.remove(LANES[lane]) else {
                    return;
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
                let ok_end = matches!(end.status, RunStatus::Done | RunStatus::Stopped)
                    && end.requeue.is_none();
                let f = live.fence.clone();
                let r = self
                    .store
                    .write_blocking(move |tx| finish_run(tx, &f, &end))
                    .unwrap();
                assert!(r.is_ok(), "current fence accepted: {r:?}");
                if ok_end {
                    for id in live.start.inputs.iter().map(|i| &i.id).chain(&live.applied) {
                        *self.delivered.entry(id.clone()).or_default() += 1;
                    }
                }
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
                    return;
                }
                let req = self.interjects.remove(k % self.interjects.len());
                for i in &req.inputs {
                    let (f, id) = (req.fence.clone(), i.id.clone());
                    let r = self
                        .store
                        .write_blocking(move |tx| interject_result(tx, &f, &id, applied))
                        .unwrap();
                    if r == Ok(true)
                        && applied
                        && let Some(live) = self.live.get_mut(req.fence.lane.0.as_str())
                    {
                        live.applied.push(i.id.clone());
                    }
                }
            }
            Op::Seat(active) => {
                set_seat(
                    &self.store,
                    self.seat_epoch,
                    if active { "active" } else { "vacant" },
                    active.then_some("dev_mac"),
                );
            }
            Op::SeatBump => {
                let run = self.live.remove(MAIN_LANE).map(|l| l.start.run);
                self.interjects.retain(|r| r.fence.lane.0 != MAIN_LANE);
                if let Some(run) = run {
                    self.store
                        .write_blocking(move |tx| {
                            end_run(
                                tx,
                                &run,
                                &RunEnd {
                                    requeue: Some(None),
                                    ..RunEnd::new(RunStatus::Fenced)
                                },
                            )
                        })
                        .unwrap();
                }
                self.seat_epoch += 1;
                set_seat(&self.store, self.seat_epoch, "active", Some("dev_vps"));
            }
            Op::Restart => {
                let now = self.now;
                self.store
                    .write_blocking(move |tx| recover_runs(tx, now + 1, &|_| false))
                    .unwrap();
                self.live.clear();
                self.interjects.clear();
            }
        }
        self.check();
    }

    fn tick(&mut self) {
        let now = self.now;
        let out = self
            .store
            .write_blocking(move |tx| tick(tx, now, &RoleTable::defaults(), &|_| true))
            .unwrap();
        for a in out.actions {
            match a {
                Action::Start(run) => {
                    let lane = run.lane.id.0.clone();
                    assert!(
                        !self.live.contains_key(&lane),
                        "second run started on {lane}"
                    );
                    self.check_start(&run);
                    self.live.insert(
                        lane,
                        Live {
                            fence: run.fence(),
                            start: *run,
                            running: false,
                            seq: 0,
                            applied: Vec::new(),
                        },
                    );
                }
                Action::Interject(req) => {
                    let live = self
                        .live
                        .get(&req.fence.lane.0)
                        .expect("interject into a live run");
                    assert!(live.running, "interject only into a running turn");
                    assert_eq!(req.fence, live.fence);
                    for i in &req.inputs {
                        assert_eq!(i.kind, InputKind::User, "only owner words interject");
                        assert!(!i.payload.exclusive);
                    }
                    self.check_before_barrier(&req.fence.lane.0, req.inputs.iter().map(|i| &i.id));
                    self.interjects.push(req);
                }
            }
        }
    }

    fn check_start(&self, run: &RunStart) {
        assert!(!run.inputs.is_empty());
        for i in &run.inputs {
            assert_eq!(i.origin.kind, run.origin.kind, "origins mixed in one run");
            let posted = &self.posted[self.ids.iter().position(|x| *x == i.id).unwrap()];
            assert!(
                posted.not_before.is_none_or(|t| t <= self.now),
                "deferred input taken early"
            );
        }
        if run.lane.seat_lane {
            assert_eq!(run.epoch, Some(self.seat_epoch as u64));
        }
        let lane = run.lane.id.0.clone();
        if run.inputs.iter().any(|i| i.payload.exclusive) {
            assert_eq!(run.inputs.len(), 1, "exclusive input runs alone");
            let id: i64 = run.inputs[0].id.0.parse().unwrap();
            let earlier: i64 = self.q(move |c| {
                c.query_row(
                    "SELECT count(*) FROM inputs WHERE lane = ?1 AND id < ?2 AND status IN ('received','processing')",
                    params![lane, id],
                    |r| r.get(0),
                )
            });
            assert_eq!(earlier, 0, "barrier started with earlier inputs open");
        } else {
            self.check_before_barrier(&lane, run.inputs.iter().map(|i| &i.id));
        }
    }

    /// Nothing may run or interject past a still-queued exclusive input.
    fn check_before_barrier<'a>(&self, lane: &str, ids: impl Iterator<Item = &'a InputId>) {
        let lane = lane.to_owned();
        let barrier: Option<i64> = self.q(move |c| {
            c.query_row(
                "SELECT MIN(id) FROM inputs WHERE lane = ?1 AND status = 'received'
                   AND json_extract(payload_json, '$.exclusive') = 1",
                [lane],
                |r| r.get(0),
            )
        });
        if let Some(b) = barrier {
            for id in ids {
                assert!(
                    id.0.parse::<i64>().unwrap() < b,
                    "input {id} jumped barrier {b}"
                );
            }
        }
    }

    fn check(&self) {
        let (multi, orphans, stray): (i64, i64, i64) = self.q(|c| {
            Ok((
                c.query_row(
                    "SELECT count(*) FROM (SELECT lane FROM runs WHERE status IN ('starting','running')
                     GROUP BY lane HAVING count(*) > 1)",
                    [],
                    |r| r.get(0),
                )?,
                c.query_row(
                    "SELECT count(*) FROM inputs i WHERE i.status = 'processing' AND NOT EXISTS
                       (SELECT 1 FROM runs r WHERE r.id = i.run_id AND r.status IN ('starting','running'))",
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
        assert_eq!(orphans, 0, "processing input without an active run");
        assert_eq!(stray, 0, "queued input still bound to a run");
        for (id, n) in &self.delivered {
            assert!(*n <= 1, "input {id} delivered {n} times");
        }
    }

    /// Runs everything to completion; afterwards nothing may be left queued.
    fn drain(&mut self) {
        set_seat(&self.store, self.seat_epoch, "active", Some("dev_mac"));
        for _ in 0..500 {
            while !self.interjects.is_empty() {
                self.apply(Op::Answer {
                    k: 0,
                    applied: false,
                });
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
            self.tick();
            if self.live.is_empty() && self.interjects.is_empty() {
                break;
            }
        }
        let open: i64 = self.q(|c| {
            c.query_row(
                "SELECT count(*) FROM inputs WHERE status IN ('received','processing')",
                [],
                |r| r.get(0),
            )
        });
        assert_eq!(open, 0, "inputs left queued after draining: lost wake-up");
        let rows: Vec<(i64, String)> = self.q(|c| {
            c.prepare("SELECT id, status FROM inputs")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        });
        for (id, status) in rows {
            let n = self
                .delivered
                .get(&InputId(id.to_string()))
                .copied()
                .unwrap_or(0);
            match status.as_str() {
                "done" => assert_eq!(n, 1, "done input {id} delivered {n} times"),
                "failed" | "withdrawn" => assert_eq!(n, 0, "{status} input {id} delivered"),
                other => panic!("input {id} ended {other}"),
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 96, ..ProptestConfig::default() })]

    #[test]
    fn dispatcher_inbox(ops in prop::collection::vec(op(), 1..80)) {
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
        w.tick();
        let mut fence = w.live["th_a"].fence.clone();
        let mut opened = 0u32;
        let mut last_seq = 0u64;
        for (kind, offset, seq) in ops {
            match kind {
                0 => {
                    let run = fence.run.clone();
                    let a = w.store.write_blocking(move |tx| {
                        open_session(tx, &run, &DeviceId("dev".into()),
                            &AgentSpec { agent: "agy".into(), model: None }, AgentSlot::Primary, "handoff")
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
                    w.live.clear();
                    w.apply(Op::Post { lane: 1, owner: true, user: true, exclusive: false, defer: 0 });
                    w.tick();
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
