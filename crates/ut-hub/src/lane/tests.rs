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
        thinking: None,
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
    // 2 was lost on the way: 3 is not applied and the cursor stays at 1 until 2 is re-sent.
    assert_eq!(accept(fence.clone(), 3), Accept::Gap { expected: 2 });
    assert_eq!(accept(fence.clone(), 2), Accept::Fresh);
    assert_eq!(accept(fence.clone(), 3), Accept::Fresh);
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
    // An old-epoch run relabeled with the new epoch is still stale (the run's own epoch is checked).
    let mut relabeled = fence.clone();
    relabeled.epoch = Some(2);
    assert_eq!(
        accept(relabeled, 2),
        Accept::Stale(StaleWhy::OldEpoch { current: Some(2) })
    );
    set_seat(&store, 1, "active", Some("dev_mac"));
    assert_eq!(accept(fence.clone(), 4), Accept::Fresh);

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

fn accept(store: &Store, fence: &Fence, seq: u64) -> Accept {
    let f = fence.clone();
    store
        .write_blocking(move |tx| accept_event(tx, &f, seq))
        .unwrap()
}

fn boot_set(store: &Store) -> Vec<RunId> {
    store.read_blocking(active_runs).unwrap()
}

#[test]
fn restart_recovery_reruns_only_runs_that_never_started() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    for l in ["th_a", "th_b", "th_c", "th_d"] {
        ensure(&store, general(l));
    }
    let a = post(&store, user("th_a", "1"));
    let b = post(&store, user("th_b", "2"));
    post(&store, user("th_c", "3"));
    let d = post(&store, ev("th_d", "4", OriginKind::Job, InputKind::Timer));
    let now = crate::store::now_ms();
    let runs = starts(&tick_at(&store, now));
    let run = |l: &str| runs.iter().find(|r| r.lane.id.0 == l).unwrap().clone();
    // b: running with a noted side effect; d: running (a timer run), nothing noted; a: never started.
    accept(&store, &run("th_b").fence(), 1);
    let rb = run("th_b").run;
    assert!(
        store
            .write_blocking(move |tx| note_side_effect(tx, &rb))
            .unwrap()
    );
    accept(&store, &run("th_d").fence(), 1);

    let live = run("th_c").run;
    let set = boot_set(&store);
    assert_eq!(set.len(), 4);
    let ended = store
        .write_blocking(move |tx| recover_runs(tx, &set, &|r| *r == live))
        .unwrap();
    assert_eq!(ended.len(), 3, "the live run is left alone");
    assert_eq!(
        input_status(&store, &a.input),
        "received",
        "never started: re-run"
    );
    assert_eq!(input_status(&store, &b.input), "interrupted");
    assert_eq!(
        input_status(&store, &d.input),
        "interrupted",
        "running without a noted side effect still waits for the owner (timer origin too)"
    );
    let waiting = store.read_blocking(interrupted_waiting).unwrap();
    let mut on: Vec<_> = waiting.iter().map(|w| w.lane.clone().unwrap().0).collect();
    on.sort();
    assert_eq!(on, ["th_b", "th_d"]);
    assert!(
        waiting
            .iter()
            .all(|w| w.kind == ut_protocol::api::views::WaitingKind::NeedsYou)
    );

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
    assert_eq!(
        store.read_blocking(interrupted_waiting).unwrap().len(),
        1,
        "resumed run leaves「等你」"
    );
}

/// Regression (#361 review 5): recovery keyed on `started_at < boot` missed runs stamped by a clock that
/// was ahead, leaving the lane blocked for good.
#[test]
fn recovery_uses_the_boot_set_not_the_clock() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    let a = post(&store, user("th_a", "1"));
    // Claimed while the clock was a day ahead.
    let ahead = crate::store::now_ms() + 86_400_000;
    let run = starts(&tick_at(&store, ahead)).remove(0);
    let set = boot_set(&store);
    assert_eq!(set, vec![run.run.clone()]);
    let ended = store
        .write_blocking(move |tx| recover_runs(tx, &set, &|_| false))
        .unwrap();
    assert_eq!(ended, vec![run.run]);
    assert_eq!(input_status(&store, &a.input), "received");
    assert_eq!(
        starts(&tick_at(&store, crate::store::now_ms())).len(),
        1,
        "lane not stuck"
    );
}

/// Regression (#361 review 6): "continue" re-queued every interrupted input the lane ever had.
#[test]
fn resume_continues_only_the_latest_interrupted_batch() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    let now = crate::store::now_ms();
    let mut ids = Vec::new();
    for k in 0..2 {
        let p = post(&store, user("th_a", &format!("{k}")));
        let run = starts(&tick_at(&store, now)).remove(0);
        accept(&store, &run.fence(), 1);
        let set = boot_set(&store);
        store
            .write_blocking(move |tx| recover_runs(tx, &set, &|_| false))
            .unwrap();
        assert_eq!(input_status(&store, &p.input), "interrupted");
        ids.push((p.input, run.run));
    }
    let n = store
        .write_blocking(|tx| resume_interrupted_in_tx(tx, &LaneId("th_a".into())))
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(
        input_status(&store, &ids[0].0),
        "interrupted",
        "older batch untouched"
    );
    assert_eq!(input_status(&store, &ids[1].0), "received");
    // The older one resumes by run id.
    let old = ids[0].1.clone();
    assert_eq!(
        store
            .write_blocking(move |tx| resume_run_in_tx(tx, &old))
            .unwrap(),
        1
    );
    assert_eq!(input_status(&store, &ids[0].0), "received");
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
            orphan_sweep: None,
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
                let e = if i % 4 == 0 {
                    ev(lane, &format!("{p}-{i}"), OriginKind::Job, InputKind::Timer)
                } else {
                    ev(
                        lane,
                        &format!("{p}-{i}"),
                        OriginKind::Owner,
                        InputKind::User,
                    )
                };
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

/// Regression (#361 review 1): once the exclusive input was `processing`, later owner input was offered
/// to its run as an interjection.
#[test]
fn exclusive_in_flight_blocks_interjection() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    let mut x = user("th_a", "x");
    x.payload.exclusive = true;
    post(&store, x);
    let now = crate::store::now_ms();
    let run = starts(&tick_at(&store, now)).remove(0);
    assert!(run.inputs[0].payload.exclusive);
    accept(&store, &run.fence(), 1);
    let later = post(&store, user("th_a", "after"));
    assert!(
        tick_at(&store, now).actions.is_empty(),
        "nothing joins an exclusive input's run"
    );
    assert_eq!(input_status(&store, &later.input), "received");
    finish(&store, &run, RunStatus::Done);
    assert_eq!(texts(&starts(&tick_at(&store, now))[0]), ["msg after"]);
}

/// Regression (#361 review 2, 底线): `kind = user` from someone else rode into an owner run.
#[test]
fn user_kind_from_non_owner_is_refused_and_never_interjects() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    for origin in [OriginKind::Other, OriginKind::Job, OriginKind::System] {
        let err = store
            .write_blocking(move |tx| post_in_tx(tx, &ev("th_a", "bad", origin, InputKind::User)))
            .unwrap_err();
        assert!(matches!(err, LaneError::UserFromNonOwner(o) if o == origin));
    }
    post(&store, user("th_a", "1"));
    let now = crate::store::now_ms();
    let run = starts(&tick_at(&store, now)).remove(0);
    assert_eq!(run.origin.kind, OriginKind::Owner);
    accept(&store, &run.fence(), 1);
    // A poster that bypasses post_in_tx (raw insert) still cannot interject.
    store
        .write_blocking(|tx| {
            tx.execute(
                "INSERT INTO inputs(lane, kind, source, source_msg_id, origin_kind, origin_label, payload_json, status, ts)
                 VALUES ('th_a', 'user', 'raw', 'r1', 'other', 'someone', '{\"text\":\"hi\"}', 'received', 0)",
                [],
            )?;
            Ok::<_, LaneError>(())
        })
        .unwrap();
    assert!(
        tick_at(&store, now).actions.is_empty(),
        "other-origin input not offered"
    );
}

fn note(lane: &str, id: &str) -> LaneEvent {
    let mut e = ev(lane, id, OriginKind::System, InputKind::Outbox);
    e.payload.passive = true;
    e
}

/// A passive note (routine outbox status) never starts a run or interjects; the next run of any origin
/// takes it along, in id order, and the thread does not count it as queued.
#[test]
fn passive_notes_ride_along_and_never_start_a_run() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    post(&store, note("th_a", "n1"));
    post(&store, note("th_a", "n2"));
    let now = crate::store::now_ms();
    assert!(
        tick_at(&store, now).actions.is_empty(),
        "notes alone start nothing"
    );
    let queued: i64 = store
        .read_blocking(|c| {
            Ok::<_, LaneError>(c.query_row(
                &format!(
                    "SELECT {} FROM lanes l WHERE l.id = 'th_a'",
                    "(SELECT COUNT(*) FROM inputs i WHERE i.lane = l.id AND i.status = 'received'
                                        AND CASE WHEN json_valid(i.payload_json) THEN json_extract(i.payload_json, '$.passive') END IS NOT 1)"
                ),
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(queued, 0);

    post(&store, user("th_a", "u1"));
    post(&store, note("th_a", "n3"));
    let run = starts(&tick_at(&store, now)).remove(0);
    assert_eq!(texts(&run), ["msg n1", "msg n2", "msg u1", "msg n3"]);
    assert_eq!(run.origin.kind, OriginKind::Owner, "the trigger's origin");
    accept(&store, &run.fence(), 1);

    // Never offered into a running turn.
    let late = post(&store, note("th_a", "n4"));
    assert!(tick_at(&store, now).actions.is_empty());
    finish(&store, &run, RunStatus::Done);
    assert_eq!(input_status(&store, &run.inputs[0].id), "done");
    assert!(tick_at(&store, now).actions.is_empty());
    assert_eq!(input_status(&store, &late.input), "received");

    // A job run takes it too.
    post(&store, ev("th_a", "job", OriginKind::Job, InputKind::Timer));
    let job = starts(&tick_at(&store, now)).remove(0);
    assert_eq!(texts(&job), ["msg n4", "msg job"]);
    assert_eq!(job.origin.kind, OriginKind::Job);
}

/// Notes do not hold an exclusive input back (it "waits for every earlier input") and do not join it.
#[test]
fn passive_notes_do_not_block_or_join_an_exclusive_input() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    post(&store, note("th_a", "n1"));
    let mut x = user("th_a", "x");
    x.payload.exclusive = true;
    post(&store, x);
    let now = crate::store::now_ms();
    let run = starts(&tick_at(&store, now)).remove(0);
    assert_eq!(texts(&run), ["msg x"], "exclusive runs alone");
    finish(&store, &run, RunStatus::Done);
    post(&store, user("th_a", "u"));
    assert_eq!(
        texts(&starts(&tick_at(&store, now))[0]),
        ["msg n1", "msg u"]
    );
}

/// Passive notes join runs of any origin, so only the hub's own `system` lines may be one.
#[test]
fn passive_is_only_for_system_notes() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    for (origin, kind) in [
        (OriginKind::Owner, InputKind::User),
        (OriginKind::Other, InputKind::Feishu),
        (OriginKind::Job, InputKind::Timer),
    ] {
        let mut e = ev("th_a", "p", origin, kind);
        e.payload.passive = true;
        let err = store
            .write_blocking(move |tx| post_in_tx(tx, &e))
            .unwrap_err();
        assert!(matches!(err, LaneError::BadPassive(o) if o == origin));
    }
    let mut e = note("th_a", "px");
    e.payload.exclusive = true;
    let err = store
        .write_blocking(move |tx| post_in_tx(tx, &e))
        .unwrap_err();
    assert!(matches!(err, LaneError::BadPassive(OriginKind::System)));
}

/// Regression (#361 review 3): every node event wrote a `run` row to `change_log`.
#[test]
fn node_events_emit_one_run_change() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    post(&store, user("th_a", "1"));
    let run = starts(&tick_at(&store, crate::store::now_ms())).remove(0);
    for seq in 1..=20 {
        assert_eq!(accept(&store, &run.fence(), seq), Accept::Fresh);
    }
    let r = run.run.0.clone();
    let n: i64 = store
        .read_blocking(move |c| {
            Ok::<_, LaneError>(c.query_row(
                "SELECT count(*) FROM change_log WHERE entity = 'run' AND ref = ?1",
                [r],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(n, 2, "insert + starting→running only");
}

/// Regression (#361 review 8): each tick scanned all of `inputs`.
#[test]
fn tick_queries_use_the_received_index() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let plans: Vec<String> = store
        .read_blocking(|c| {
            let mut out = Vec::new();
            for sql in [
                "SELECT DISTINCT lane FROM inputs WHERE status = 'received' AND (not_before IS NULL OR not_before <= 1)
                   AND CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.passive') END IS NOT 1",
                "SELECT MIN(not_before) FROM inputs WHERE status = 'received' AND not_before > 1
                   AND CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.passive') END IS NOT 1",
                "SELECT id FROM inputs WHERE lane = 'x' AND status = 'received' ORDER BY id LIMIT 256",
            ] {
                let detail: Vec<String> = c
                    .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?
                    .query_map([], |r| r.get::<_, String>(3))?
                    .collect::<Result<_, _>>()?;
                out.push(detail.join(" | "));
            }
            Ok::<_, LaneError>(out)
        })
        .unwrap();
    for p in plans {
        assert!(
            p.contains("inputs_received"),
            "plan does not use the partial index: {p}"
        );
    }
}

/// Regression (#361 review 13): inputs on a lane with no `lanes` row were stuck silently.
#[test]
fn inputs_on_a_missing_lane_are_reported() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    store
        .write_blocking(|tx| {
            tx.execute(
                "INSERT INTO inputs(lane, kind, source, source_msg_id, origin_kind, origin_label, payload_json, status, ts)
                 VALUES ('th_gone', 'timer', 'raw', 'g1', 'job', 'j', '{}', 'received', 0)",
                [],
            )?;
            Ok::<_, LaneError>(())
        })
        .unwrap();
    let out = tick_at(&store, crate::store::now_ms());
    assert!(out.actions.is_empty());
    assert_eq!(out.unknown_lanes, vec![LaneId("th_gone".into())]);
}

#[test]
fn ending_a_run_revokes_its_bridge_tokens() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    post(&store, user("th_a", "1"));
    let run = starts(&tick_at(&store, crate::store::now_ms())).remove(0);
    let r = run.run.0.clone();
    store
        .write_blocking(move |tx| {
            for (hash, rid) in [("h1", r.as_str()), ("h2", "r_other")] {
                tx.execute(
                    "INSERT INTO bridge_tokens(token_hash, lane, run_id, origin_kind, venue, self_scope, attempt,
                                               node_id, issued_at, expires_at)
                     VALUES (?1, 'th_a', ?2, 'owner', 'workbench', 'item', 0, 'dev', 0, 9999999999999)",
                    params![hash, rid],
                )?;
            }
            Ok::<_, LaneError>(())
        })
        .unwrap();
    finish(&store, &run, RunStatus::Done);
    let rows: Vec<(String, Option<String>)> = store
        .read_blocking(|c| {
            Ok::<_, LaneError>(
                c.prepare(
                    "SELECT token_hash, revoke_reason FROM bridge_tokens ORDER BY token_hash",
                )?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?,
            )
        })
        .unwrap();
    assert_eq!(
        rows,
        [("h1".into(), Some("run_ended".into())), ("h2".into(), None)]
    );
    // And a side effect for an ended run is refused: the caller must refuse the tool call.
    let r = run.run.clone();
    assert!(
        !store
            .write_blocking(move |tx| note_side_effect(tx, &r))
            .unwrap()
    );
}

/// Regression (#361 round 2, 1–2): the venue came from the lane *and* the first input's source, so the
/// owner's DM in `console:main` was `Dm`, and a group-sourced first input on a personal thread made the
/// whole run `Group` (or, put the other way, interjections could ride a different venue). Now it is
/// `policy::venue_for_lane` of the lane alone.
#[test]
fn run_start_carries_the_lanes_venue_whatever_the_input() {
    use ut_protocol::api::policy::Venue;
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    assert!(store.write_blocking(ensure_main_lane).unwrap());
    assert!(
        !store.write_blocking(ensure_main_lane).unwrap(),
        "idempotent"
    );
    set_seat(&store, 1, "active", Some("dev_mac"));
    ensure(&store, general("th_work"));
    let mut personal = general("th_me");
    personal.domain = Domain::Personal;
    ensure(&store, personal);
    let mut in_project = general("th_pj");
    in_project.domain = Domain::Personal;
    in_project.project_id = Some(ProjectId("pj_x".into()));
    ensure(&store, in_project);
    ensure(
        &store,
        LaneSpec::new(
            "feishu:chat:1",
            ThreadKind::Feishu,
            Domain::Work,
            RoleName::Patrol,
        ),
    );
    ensure(
        &store,
        LaneSpec::new(
            "feishu:dm:owner",
            ThreadKind::Feishu,
            Domain::Personal,
            RoleName::Patrol,
        ),
    );
    let mut dm = user(MAIN_LANE, "dm");
    dm.source = "feishu".into();
    post(&store, dm);
    post(&store, user("th_work", "w"));
    let mut sys = ev("th_me", "s", OriginKind::System, InputKind::System);
    sys.source = "feishu".into();
    post(&store, sys);
    post(&store, user("th_pj", "p"));
    let mut group = ev("feishu:chat:1", "g", OriginKind::Other, InputKind::Feishu);
    group.source = GROUP_SOURCE.into();
    post(&store, group);
    post(
        &store,
        ev("feishu:dm:owner", "d", OriginKind::Owner, InputKind::Feishu),
    );
    let runs = starts(&tick_at(&store, crate::store::now_ms()));
    let venue = |lane: &str| runs.iter().find(|r| r.lane.id.0 == lane).unwrap().venue;
    assert_eq!(venue(MAIN_LANE), Venue::Client, "owner DM in the main lane");
    assert_eq!(venue("th_work"), Venue::Workbench);
    assert_eq!(
        venue("th_me"),
        Venue::Client,
        "a feishu-sourced input moves nothing"
    );
    assert_eq!(
        venue("th_pj"),
        Venue::Workbench,
        "a project wins over personal"
    );
    assert_eq!(venue("feishu:chat:1"), Venue::Group);
    assert_eq!(venue("feishu:dm:owner"), Venue::Dm);
    for r in &runs {
        assert_eq!(r.venue, r.lane.venue());
    }
}

/// Regression (#361 round 2, 2): group-sourced input on a non-mirror lane would run under that lane's
/// (wider) venue, so it is refused at the door.
#[test]
fn group_input_only_lands_on_group_mirror_lanes() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    store.write_blocking(ensure_main_lane).unwrap();
    ensure(
        &store,
        LaneSpec::new(
            "feishu:chat:1",
            ThreadKind::Feishu,
            Domain::Work,
            RoleName::Patrol,
        ),
    );
    ensure(
        &store,
        LaneSpec::new(
            "feishu:dm:owner",
            ThreadKind::Feishu,
            Domain::Personal,
            RoleName::Patrol,
        ),
    );
    let mut personal = general("th_me");
    personal.domain = Domain::Personal;
    ensure(&store, personal);
    let group = |lane: &str, id: &str| {
        let mut e = ev(lane, id, OriginKind::Other, InputKind::Feishu);
        e.source = GROUP_SOURCE.into();
        e
    };
    for (i, lane) in [MAIN_LANE, "th_me", "feishu:dm:owner"]
        .into_iter()
        .enumerate()
    {
        let e = group(lane, &format!("g{i}"));
        let err = store
            .write_blocking(move |tx| post_in_tx(tx, &e))
            .unwrap_err();
        assert!(
            matches!(&err, LaneError::GroupInputOffMirror(l) if l.0 == lane),
            "{lane}: {err}"
        );
    }
    assert!(!post(&store, group("feishu:chat:1", "ok")).duplicate);
}

/// Regression (#361 round 2, 4): one unreadable payload (or lane override) failed every tick, so every
/// lane stopped. Now that input alone is settled `failed` and dispatch goes on.
#[test]
fn a_corrupt_row_fails_alone() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    for l in ["th_a", "th_b", "th_c"] {
        ensure(&store, general(l));
    }
    let bad: i64 = store
        .write_blocking(|tx| {
            tx.execute(
                "INSERT INTO inputs(lane, kind, source, source_msg_id, origin_kind, origin_label, payload_json, status, ts)
                 VALUES ('th_a', 'user', 'raw', 'bad', 'owner', 'o', '{not json', 'received', 0)",
                [],
            )?;
            let bad = tx.last_insert_rowid();
            tx.execute(
                "UPDATE lanes SET agent_override_json = '{oops' WHERE id = 'th_c'",
                [],
            )?;
            Ok::<_, LaneError>(bad)
        })
        .unwrap();
    let a = post(&store, user("th_a", "after"));
    let b = post(&store, user("th_b", "b1"));
    let c = post(&store, user("th_c", "c1"));
    let runs = starts(&tick_at(&store, crate::store::now_ms()));
    let mut lanes: Vec<_> = runs.iter().map(|r| r.lane.id.0.clone()).collect();
    lanes.sort();
    assert_eq!(
        lanes,
        ["th_a", "th_b", "th_c"],
        "every lane still dispatches"
    );
    assert_eq!(input_status(&store, &InputId(bad.to_string())), "failed");
    for p in [&a, &b, &c] {
        assert_eq!(input_status(&store, &p.input), "processing");
    }
    // Same role, no override on th_b: a corrupt override falls back to the role's binding.
    let agent = |l: &str| {
        runs.iter()
            .find(|r| r.lane.id.0 == l)
            .unwrap()
            .agent
            .clone()
    };
    assert_eq!(agent("th_c"), agent("th_b"));
}

/// Regression (#361 round 2, 7): recovery ran once at boot, so a run whose node vanished later (and whose
/// launcher never called `end_run`) blocked its lane for good. The sweep ends it once `is_live` denies it
/// at two consecutive sweeps (one denial, e.g. a node mid-reconnect, is not enough).
#[test]
fn orphan_sweep_ends_runs_no_node_holds() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    for l in ["th_a", "th_b", "th_c"] {
        ensure(&store, general(l));
    }
    let a = post(&store, user("th_a", "1"));
    let b = post(&store, user("th_b", "2"));
    let now = crate::store::now_ms();
    let runs = starts(&tick_at(&store, now));
    let run = |l: &str| runs.iter().find(|r| r.lane.id.0 == l).unwrap().clone();
    accept(&store, &run("th_b").fence(), 1);
    let held = run("th_b").run;

    // First sweep only records the denied runs; nothing is ended yet.
    let (ended, seen) = store
        .write_blocking(move |tx| sweep_orphans(tx, &[], &|_| false))
        .unwrap();
    assert!(ended.is_empty());
    assert_eq!(seen.len(), 2);
    // A run claimed after that sweep is only a suspect at the next one.
    post(&store, user("th_c", "3"));
    let fresh = starts(&tick_at(&store, now)).remove(0).run;
    let (h2, f2) = (held.clone(), fresh.clone());
    let (ended, seen) = store
        .write_blocking(move |tx| sweep_orphans(tx, &seen, &|r| *r == h2))
        .unwrap();
    assert_eq!(
        ended,
        vec![run("th_a").run],
        "never started: ends and re-runs"
    );
    assert_eq!(input_status(&store, &a.input), "received");
    assert_eq!(
        input_status(&store, &b.input),
        "processing",
        "held run untouched"
    );
    assert_eq!(seen, vec![f2], "held run is live, so not a suspect");
    // The node holding th_b blips: one denial only makes it a suspect.
    let (h3, fr3) = (held.clone(), fresh.clone());
    let (ended, seen) = store
        .write_blocking(move |tx| sweep_orphans(tx, &seen, &|r| *r == fr3))
        .unwrap();
    assert!(ended.is_empty(), "one denial ends nothing");
    assert_eq!(seen, vec![h3]);
    // It reconnected in time: live again, so it is cleared.
    let (h4, fr4) = (held.clone(), fresh.clone());
    let (ended, seen) = store
        .write_blocking(move |tx| sweep_orphans(tx, &seen, &|r| *r == h4 || *r == fr4))
        .unwrap();
    assert!(ended.is_empty() && seen.is_empty());
    // Gone for good: denied twice in a row, so interrupted (it had a node event), as `node_lost`.
    let fr5 = fresh.clone();
    let (_, seen) = store
        .write_blocking(move |tx| sweep_orphans(tx, &seen, &|r| *r == fr5))
        .unwrap();
    let (ended, _) = store
        .write_blocking(move |tx| sweep_orphans(tx, &seen, &|r| *r == fresh))
        .unwrap();
    assert_eq!(ended, vec![held.clone()]);
    assert_eq!(input_status(&store, &b.input), "interrupted");
    let reason: String = store
        .read_blocking(move |c| {
            Ok::<_, LaneError>(c.query_row(
                "SELECT stop_reason FROM runs WHERE id = ?1",
                [&held.0],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(reason, "node_lost");
}

/// Regression (#361 round 2, 8): an interrupted run's「等你」item could only go away by continuing it.
#[test]
fn abandoning_an_interrupted_run_drops_its_inputs_and_waiting_item() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_a"));
    let p = post(&store, user("th_a", "1"));
    let run = starts(&tick_at(&store, crate::store::now_ms())).remove(0);
    accept(&store, &run.fence(), 1);
    let set = boot_set(&store);
    store
        .write_blocking(move |tx| recover_runs(tx, &set, &|_| false))
        .unwrap();
    assert_eq!(store.read_blocking(interrupted_waiting).unwrap().len(), 1);
    let since: i64 = store
        .read_blocking(|c| {
            Ok::<_, LaneError>(c.query_row("SELECT max(seq) FROM change_log", [], |r| r.get(0))?)
        })
        .unwrap();
    let r = run.run.clone();
    assert_eq!(
        store
            .write_blocking(move |tx| abandon_run_in_tx(tx, &r))
            .unwrap(),
        1
    );
    assert_eq!(input_status(&store, &p.input), "dropped");
    assert!(store.read_blocking(interrupted_waiting).unwrap().is_empty());
    let deleted: i64 = store
        .read_blocking(move |c| {
            Ok::<_, LaneError>(c.query_row(
                "SELECT count(*) FROM change_log WHERE seq > ?1 AND entity = 'waiting' AND op = 'delete'",
                [since],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(deleted, 1, "clients drop the「等你」item");
    // Idempotent, and nothing comes back on a tick or a "continue".
    let r = run.run.clone();
    assert_eq!(
        store
            .write_blocking(move |tx| abandon_run_in_tx(tx, &r))
            .unwrap(),
        0
    );
    let r = run.run.clone();
    assert_eq!(
        store
            .write_blocking(move |tx| resume_run_in_tx(tx, &r))
            .unwrap(),
        0
    );
    assert!(starts(&tick_at(&store, crate::store::now_ms())).is_empty());
}

/// Starting and ending a run both emit an `EntityKind::Thread` upsert so live clients refresh
/// `ThreadView.current_run` and `ThreadView.status` instead of staying stuck on `Running`.
#[test]
fn run_start_and_end_emit_thread_upserts() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    ensure(&store, general("th_sync"));

    let before_start: i64 = store
        .read_blocking(|c| {
            Ok::<_, LaneError>(c.query_row(
                "SELECT COALESCE(max(seq), 0) FROM change_log",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    post(&store, user("th_sync", "ping"));
    let run = starts(&tick_at(&store, crate::store::now_ms())).remove(0);

    let start_emits: i64 = store
        .read_blocking(move |c| {
            Ok::<_, LaneError>(c.query_row(
                "SELECT count(*) FROM change_log WHERE seq > ?1 AND entity = 'thread' AND ref = 'th_sync' AND op = 'upsert'",
                [before_start],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(start_emits >= 1, "claiming a run must emit a thread upsert");

    let before_end: i64 = store
        .read_blocking(|c| {
            Ok::<_, LaneError>(c.query_row(
                "SELECT COALESCE(max(seq), 0) FROM change_log",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let fence = run.fence();
    assert_eq!(
        store
            .write_blocking(move |tx| finish_run(tx, &fence, &RunEnd::new(RunStatus::Done)))
            .unwrap(),
        Ok(())
    );
    let end_emits: i64 = store
        .read_blocking(move |c| {
            Ok::<_, LaneError>(c.query_row(
                "SELECT count(*) FROM change_log WHERE seq > ?1 AND entity = 'thread' AND ref = 'th_sync' AND op = 'upsert'",
                [before_end],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(end_emits, 1, "ending a run must emit a thread upsert");
}
