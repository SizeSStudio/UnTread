use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::params;
use tempfile::TempDir;
use ut_protocol::api::types::{AgentSlot, AgentSpec, Domain, Origin, OriginKind, RoleName};
use ut_protocol::api::views::{RunStatus, ThreadKind};
use ut_protocol::node::Fence;

use super::*;
use crate::config::roles::{RoleTable, RolesHandle};
use crate::store::{Store, StoreOptions};

pub(super) fn open(dir: &TempDir) -> Store {
    Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap()
}

pub(super) fn ev(lane: &str, id: &str, origin: OriginKind, kind: InputKind) -> LaneEvent {
    LaneEvent {
        lane: LaneId(lane.into()),
        kind,
        source: "test".into(),
        source_msg_id: id.into(),
        origin: Origin {
            kind: origin,
            label: "test".into(),
        },
        device: None,
        payload: InputPayload {
            text: format!("msg {id}"),
            ..InputPayload::default()
        },
        not_before: None,
    }
}

fn user(lane: &str, id: &str) -> LaneEvent {
    ev(lane, id, OriginKind::Owner, InputKind::User)
}

fn general(id: &str) -> LaneSpec {
    // Patrol role on a general thread: not a seat lane, so no seat row needed.
    LaneSpec::new(id, ThreadKind::General, Domain::Work, RoleName::Patrol)
}

fn post(store: &Store, e: LaneEvent) -> Posted {
    store.write_blocking(move |tx| post_in_tx(tx, &e)).unwrap()
}

fn ensure(store: &Store, spec: LaneSpec) {
    store
        .write_blocking(move |tx| ensure_lane(tx, &spec))
        .unwrap();
}

fn tick_at(store: &Store, now: TsMs) -> TickOutcome {
    store
        .write_blocking(move |tx| tick(tx, now, &RoleTable::defaults(), &|_| true))
        .unwrap()
}

fn starts(out: &TickOutcome) -> Vec<RunStart> {
    out.actions
        .iter()
        .filter_map(|a| match a {
            Action::Start(r) => Some((**r).clone()),
            Action::Interject(_) => None,
        })
        .collect()
}

fn texts(run: &RunStart) -> Vec<String> {
    run.inputs.iter().map(|i| i.payload.text.clone()).collect()
}

fn finish(store: &Store, run: &RunStart, status: RunStatus) {
    let fence = run.fence();
    store
        .write_blocking(move |tx| finish_run(tx, &fence, &RunEnd::new(status)))
        .unwrap()
        .unwrap();
}

fn input_status(store: &Store, id: &InputId) -> String {
    let id: i64 = id.0.parse().unwrap();
    store
        .read_blocking(move |c| {
            Ok::<_, LaneError>(c.query_row(
                "SELECT status FROM inputs WHERE id = ?1",
                [id],
                |r| r.get(0),
            )?)
        })
        .unwrap()
}

pub(super) fn set_seat(store: &Store, epoch: i64, phase: &str, holder: Option<&str>) {
    let (phase, holder) = (phase.to_owned(), holder.map(str::to_owned));
    store
        .write_blocking(move |tx| {
            tx.execute(
                "INSERT INTO seat(role, epoch, phase, holder_node, slot, agent_json, since, updated_at)
                 VALUES ('main', ?1, ?2, ?3, 'primary', '{\"agent\":\"agy\"}', ?4, ?4)
                 ON CONFLICT(role) DO UPDATE SET epoch = ?1, phase = ?2, holder_node = ?3",
                params![epoch, phase, holder, tx.now()],
            )?;
            Ok::<_, LaneError>(())
        })
        .unwrap();
}

#[test]
fn post_dedupes_and_rejects_unknown_lanes() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    let a = post(&store, user("th_a", "1"));
    let again = post(&store, user("th_a", "1"));
    assert!(!a.duplicate);
    assert!(again.duplicate);
    assert_eq!(a.input, again.input);
    let err = store
        .write_blocking(|tx| post_in_tx(tx, &user("th_nope", "2")))
        .unwrap_err();
    assert!(matches!(err, LaneError::UnknownLane(_)));
    // ensure_lane is idempotent.
    assert!(
        !store
            .write_blocking(|tx| ensure_lane(tx, &general("th_a")))
            .unwrap()
    );
}

#[test]
fn one_run_per_lane_and_batches_by_origin() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    ensure(&store, general("th_b"));
    post(&store, user("th_a", "1"));
    post(&store, user("th_a", "2"));
    post(&store, ev("th_a", "3", OriginKind::Job, InputKind::Timer));
    post(&store, user("th_b", "4"));

    let out = tick_at(&store, crate::store::now_ms());
    let runs = starts(&out);
    assert_eq!(runs.len(), 2, "one run on each lane");
    let a = runs.iter().find(|r| r.lane.id.0 == "th_a").unwrap();
    assert_eq!(
        texts(a),
        ["msg 1", "msg 2"],
        "job input does not join an owner run"
    );
    assert_eq!(a.origin.kind, OriginKind::Owner);
    assert_eq!(a.agent.agent.0, "agy", "patrol default binding");

    // While th_a's run is active nothing else starts there.
    assert!(starts(&tick_at(&store, crate::store::now_ms())).is_empty());
    finish(&store, a, RunStatus::Done);
    let next = starts(&tick_at(&store, crate::store::now_ms()));
    assert_eq!(next.len(), 1);
    assert_eq!(texts(&next[0]), ["msg 3"]);
    assert_eq!(next[0].origin.kind, OriginKind::Job);
    assert_eq!(input_status(&store, &a.inputs[0].id), "done");
}

#[test]
fn exclusive_input_is_a_barrier() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    post(&store, user("th_a", "1"));
    let mut x = user("th_a", "2");
    x.payload.exclusive = true;
    post(&store, x);
    post(&store, user("th_a", "3"));

    let now = crate::store::now_ms();
    let r1 = starts(&tick_at(&store, now)).remove(0);
    assert_eq!(texts(&r1), ["msg 1"], "stops before the barrier");
    finish(&store, &r1, RunStatus::Done);
    let r2 = starts(&tick_at(&store, now)).remove(0);
    assert_eq!(texts(&r2), ["msg 2"], "barrier runs alone");
    finish(&store, &r2, RunStatus::Done);
    let r3 = starts(&tick_at(&store, now)).remove(0);
    assert_eq!(texts(&r3), ["msg 3"]);
}

#[test]
fn deferred_inputs_are_skipped_but_hold_a_later_barrier() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    let now = crate::store::now_ms();
    let mut later = user("th_a", "1");
    later.not_before = Some(now + 60_000);
    post(&store, later);
    post(&store, user("th_a", "2"));
    let mut x = user("th_a", "3");
    x.payload.exclusive = true;
    post(&store, x);

    let out = tick_at(&store, now);
    assert_eq!(out.next_wake, Some(now + 60_000));
    let r = starts(&out).remove(0);
    assert_eq!(texts(&r), ["msg 2"], "deferred one is skipped");
    finish(&store, &r, RunStatus::Done);
    assert!(
        starts(&tick_at(&store, now)).is_empty(),
        "barrier waits for the deferred input before it"
    );
    let r = starts(&tick_at(&store, now + 60_000)).remove(0);
    assert_eq!(texts(&r), ["msg 1"]);
    finish(&store, &r, RunStatus::Done);
    let r = starts(&tick_at(&store, now + 60_000)).remove(0);
    assert_eq!(texts(&r), ["msg 3"]);
}

#[test]
fn interjection_applies_or_rolls_to_the_next_run() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    post(&store, ev("th_a", "job", OriginKind::Job, InputKind::Timer));
    let now = crate::store::now_ms();
    let run = starts(&tick_at(&store, now)).remove(0);
    let fence = run.fence();

    // Not offered while the run is only `starting`.
    post(&store, user("th_a", "u1"));
    assert!(tick_at(&store, now).actions.is_empty());
    let f = fence.clone();
    assert_eq!(
        store
            .write_blocking(move |tx| accept_event(tx, &f, 1))
            .unwrap(),
        Accept::Fresh
    );
    // Timer events never interject.
    post(
        &store,
        ev("th_a", "job2", OriginKind::Job, InputKind::Timer),
    );
    let out = tick_at(&store, now);
    let [Action::Interject(req)] = out.actions.as_slice() else {
        panic!("expected one interjection, got {:?}", out.actions);
    };
    assert_eq!(req.inputs.len(), 1);
    assert_eq!(req.inputs[0].payload.text, "msg u1");
    assert_eq!(req.fence, fence);
    // Offered once only.
    assert!(tick_at(&store, now).actions.is_empty());

    let (f, id) = (fence.clone(), req.inputs[0].id.clone());
    assert!(
        store
            .write_blocking(move |tx| interject_result(tx, &f, &id, false))
            .unwrap()
            .unwrap()
    );
    assert_eq!(input_status(&store, &req.inputs[0].id), "received");
    // A second owner message is offered (the first was declined, so it waits for the next run).
    post(&store, user("th_a", "u2"));
    let out = tick_at(&store, now);
    let [Action::Interject(req2)] = out.actions.as_slice() else {
        panic!("expected u2 offered");
    };
    assert_eq!(req2.inputs[0].payload.text, "msg u2");
    let (f, id) = (fence.clone(), req2.inputs[0].id.clone());
    store
        .write_blocking(move |tx| interject_result(tx, &f, &id, true))
        .unwrap()
        .unwrap();

    finish(&store, &run, RunStatus::Done);
    assert_eq!(
        input_status(&store, &req2.inputs[0].id),
        "done",
        "applied rides the run"
    );
    let next = starts(&tick_at(&store, now)).remove(0);
    assert_eq!(
        texts(&next),
        ["msg u1"],
        "declined one runs next, before job2"
    );
    assert_eq!(next.origin.kind, OriginKind::Owner);
}

#[test]
fn unanswered_interjection_is_requeued_when_the_run_ends() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    post(&store, user("th_a", "1"));
    let now = crate::store::now_ms();
    let run = starts(&tick_at(&store, now)).remove(0);
    let f = run.fence();
    store
        .write_blocking(move |tx| accept_event(tx, &f, 1))
        .unwrap();
    let u2 = post(&store, user("th_a", "2"));
    assert!(matches!(
        tick_at(&store, now).actions.as_slice(),
        [Action::Interject(_)]
    ));
    finish(&store, &run, RunStatus::Done);
    assert_eq!(input_status(&store, &u2.input), "received");
    assert_eq!(texts(&starts(&tick_at(&store, now))[0]), ["msg 2"]);
}

#[test]
fn seat_lanes_wait_for_an_active_seat() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, LaneSpec::main());
    post(&store, user(MAIN_LANE, "1"));
    let now = crate::store::now_ms();
    assert!(
        starts(&tick_at(&store, now)).is_empty(),
        "no seat row = vacant"
    );
    set_seat(&store, 3, "draining", Some("dev_mac"));
    assert!(starts(&tick_at(&store, now)).is_empty(), "draining queues");
    set_seat(&store, 4, "active", Some("dev_mac"));
    let run = starts(&tick_at(&store, now)).remove(0);
    assert!(run.lane.seat_lane);
    assert_eq!(run.epoch, Some(4));
    assert_eq!(run.node.as_ref().map(|n| n.0.as_str()), Some("dev_mac"));
    assert_eq!(run.fence().epoch, Some(4));
}

#[test]
fn launcher_can_hold_a_lane_back() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    post(&store, user("th_a", "1"));
    let out = store
        .write_blocking(|tx| {
            tick(tx, crate::store::now_ms(), &RoleTable::defaults(), &|_| {
                false
            })
        })
        .unwrap();
    assert!(out.actions.is_empty());
}

#[test]
fn fences_drop_stale_reports() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, LaneSpec::main());
    set_seat(&store, 1, "active", Some("dev_mac"));
    post(&store, user(MAIN_LANE, "1"));
    let run = starts(&tick_at(&store, crate::store::now_ms())).remove(0);
    let agent = AgentSpec {
        agent: "agy".into(),
        model: None,
    };
    let (r, a) = (run.run.clone(), agent.clone());
    let attempt = store
        .write_blocking(move |tx| {
            open_session(
                tx,
                &r,
                &DeviceId("dev_mac".into()),
                &a,
                AgentSlot::Primary,
                "handoff",
            )
        })
        .unwrap();
    assert_eq!(attempt, 1);
    let mut fence = run.fence();
    fence.attempt = attempt;

    let accept = |f: Fence, seq: u64| {
        store
            .write_blocking(move |tx| accept_event(tx, &f, seq))
            .unwrap()
    };
    assert_eq!(accept(fence.clone(), 1), Accept::Fresh);
    assert_eq!(accept(fence.clone(), 1), Accept::Duplicate);
    assert_eq!(
        accept(run.fence(), 2),
        Accept::Stale(StaleWhy::OldAttempt { current: 1 }),
        "attempt 0 fence after the session opened"
    );
    let mut wrong_epoch = fence.clone();
    wrong_epoch.epoch = Some(0);
    assert_eq!(
        accept(wrong_epoch, 2),
        Accept::Stale(StaleWhy::OldEpoch { current: Some(1) })
    );
    let mut no_epoch = fence.clone();
    no_epoch.epoch = None;
    assert!(matches!(
        accept(no_epoch, 2),
        Accept::Stale(StaleWhy::OldEpoch { .. })
    ));
    let mut other_lane = fence.clone();
    other_lane.lane = LaneId("th_x".into());
    assert_eq!(accept(other_lane, 2), Accept::Stale(StaleWhy::LaneMismatch));

    // Seat epoch moves on: even the current attempt is stale now.
    set_seat(&store, 2, "active", Some("dev_vps"));
    assert_eq!(
        accept(fence.clone(), 2),
        Accept::Stale(StaleWhy::OldEpoch { current: Some(2) })
    );
    set_seat(&store, 1, "active", Some("dev_mac"));
    assert_eq!(accept(fence.clone(), 2), Accept::Fresh);

    let f = fence.clone();
    store
        .write_blocking(move |tx| finish_run(tx, &f, &RunEnd::new(RunStatus::Done)))
        .unwrap()
        .unwrap();
    assert_eq!(
        accept(fence.clone(), 3),
        Accept::Stale(StaleWhy::RunEnded(RunStatus::Done))
    );
    let f = fence.clone();
    assert!(
        store
            .write_blocking(move |tx| finish_run(tx, &f, &RunEnd::new(RunStatus::Failed)))
            .unwrap()
            .is_err(),
        "a second TurnEnded is stale"
    );
    // Next run on the lane reuses the live session's attempt.
    post(&store, user(MAIN_LANE, "2"));
    let run2 = starts(&tick_at(&store, crate::store::now_ms())).remove(0);
    assert_eq!(run2.attempt, 1);
}

#[test]
fn restart_recovery_requeues_or_interrupts() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    ensure(&store, general("th_b"));
    ensure(&store, general("th_c"));
    let a = post(&store, user("th_a", "1"));
    let b = post(&store, user("th_b", "2"));
    post(&store, user("th_c", "3"));
    let now = crate::store::now_ms();
    let runs = starts(&tick_at(&store, now));
    let run_b = runs
        .iter()
        .find(|r| r.lane.id.0 == "th_b")
        .unwrap()
        .run
        .clone();
    let run_c = runs
        .iter()
        .find(|r| r.lane.id.0 == "th_c")
        .unwrap()
        .run
        .clone();
    let rb = run_b.clone();
    store
        .write_blocking(move |tx| note_side_effect(tx, &rb))
        .unwrap();

    let live = run_c.clone();
    let ended = store
        .write_blocking(move |tx| recover_runs(tx, now + 1, &|r| *r == live))
        .unwrap();
    assert_eq!(ended.len(), 2, "the live run is left alone");
    assert_eq!(
        input_status(&store, &a.input),
        "received",
        "no side effects: re-run"
    );
    assert_eq!(input_status(&store, &b.input), "interrupted");
    let again = starts(&tick_at(&store, now));
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].lane.id.0, "th_a");

    let n = store
        .write_blocking(|tx| resume_interrupted_in_tx(tx, &LaneId("th_b".into())))
        .unwrap();
    assert_eq!(n, 1);
    let resumed = starts(&tick_at(&store, now));
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0].lane.id.0, "th_b");
}

#[test]
fn requeue_with_backoff_and_withdraw() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    let a = post(&store, user("th_a", "1"));
    let now = crate::store::now_ms();
    let run = starts(&tick_at(&store, now)).remove(0);
    let fence = run.fence();
    store
        .write_blocking(move |tx| {
            finish_run(
                tx,
                &fence,
                &RunEnd {
                    requeue: Some(Some(now + 5_000)),
                    ..RunEnd::new(RunStatus::Failed)
                },
            )
        })
        .unwrap()
        .unwrap();
    assert_eq!(input_status(&store, &a.input), "received");
    assert!(starts(&tick_at(&store, now)).is_empty(), "backing off");
    let b = post(&store, user("th_a", "2"));
    let id = b.input.clone();
    assert!(
        store
            .write_blocking(move |tx| withdraw_in_tx(tx, &id))
            .unwrap()
    );
    let r = starts(&tick_at(&store, now + 5_000)).remove(0);
    assert_eq!(texts(&r), ["msg 1"], "withdrawn input never runs");
    let id = a.input.clone();
    assert!(
        !store
            .write_blocking(move |tx| withdraw_in_tx(tx, &id))
            .unwrap(),
        "taken inputs cannot be withdrawn"
    );
}

/// Launcher that "runs" each turn on a spawned task and reports back like a node would.
struct EchoLauncher {
    store: Store,
    started: Mutex<Vec<RunStart>>,
}

impl RunLauncher for EchoLauncher {
    fn start(&self, run: RunStart) {
        self.started.lock().unwrap().push(run.clone());
        let store = self.store.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(fastrand::u64(0..3))).await;
            let fence = run.fence();
            store
                .write(move |tx| {
                    accept_event(tx, &fence, 1)?;
                    finish_run(tx, &fence, &RunEnd::new(RunStatus::Done)).map(|_| ())
                })
                .await
                .unwrap();
        });
    }

    fn interject(&self, req: InterjectRequest) {
        let store = self.store.clone();
        tokio::spawn(async move {
            store
                .write(move |tx| {
                    for i in &req.inputs {
                        interject_result(tx, &req.fence, &i.id, false)?.ok();
                    }
                    Ok::<_, LaneError>(())
                })
                .await
                .unwrap();
        });
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dispatcher_loop_loses_no_wakeups() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let lanes = Lanes::new(store.clone());
    for l in ["th_a", "th_b", "th_c"] {
        lanes.ensure(general(l)).await.unwrap();
    }
    let launcher = Arc::new(EchoLauncher {
        store: store.clone(),
        started: Mutex::new(Vec::new()),
    });
    let handle = Dispatcher::new(
        lanes.clone(),
        RolesHandle::fixed(RoleTable::defaults()),
        launcher.clone(),
        DispatcherOptions {
            restart_grace: Duration::from_secs(3600),
            // Long enough that only real signals can drive the test to completion.
            idle_tick: Duration::from_secs(3600),
        },
    )
    .spawn();

    // Concurrent posters: half through `Lanes::post`, half inside their own transactions (no wake call).
    let mut posters = Vec::new();
    for p in 0..8 {
        let lanes = lanes.clone();
        posters.push(tokio::spawn(async move {
            for i in 0..25 {
                let lane = ["th_a", "th_b", "th_c"][(p + i) % 3];
                let origin = if i % 4 == 0 {
                    OriginKind::Job
                } else {
                    OriginKind::Owner
                };
                let e = ev(lane, &format!("{p}-{i}"), origin, InputKind::User);
                if p % 2 == 0 {
                    lanes.post(e).await.unwrap();
                } else {
                    lanes
                        .store()
                        .write(move |tx| post_in_tx(tx, &e))
                        .await
                        .unwrap();
                }
                if i % 7 == 0 {
                    tokio::task::yield_now().await;
                }
            }
        }));
    }
    for p in posters {
        p.await.unwrap();
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let open: i64 = store
            .read(|c| {
                Ok::<_, LaneError>(c.query_row(
                    "SELECT count(*) FROM inputs WHERE status NOT IN ('done')",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        if open == 0 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{open} inputs never processed: a wake-up was lost"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    handle.abort();
    let started = launcher.started.lock().unwrap();
    let total: usize = started.iter().map(|r| r.inputs.len()).sum();
    assert_eq!(total, 200, "every input ran exactly once");
}
