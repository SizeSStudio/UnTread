//! Timers as a randomized state machine over the real store: repeated upserts of the same definition,
//! forward clock jumps and steps back, failing handlers and once-timer retries.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use proptest::prelude::*;
use tempfile::TempDir;

use super::*;
use crate::store::StoreOptions;

const IDS: [&str; 4] = ["t0", "t1", "t2", "t3"];

#[derive(Debug, Clone)]
enum Op {
    /// New definition: cadence 0 = once, 1 = every 60 s, 2 = every 5 min, 3 = cron every 5 min.
    Upsert {
        id: usize,
        cadence: u8,
        offset_s: u16,
    },
    /// The last definition again, unchanged (every boot reloads them).
    Reupsert(usize),
    Advance(u16),
    /// Wall clock jumps ahead (minutes to days) without real time passing.
    Jump(u32),
    /// Wall clock comes back to real time.
    Back,
    Fire,
    Fail(bool),
    /// The handler keeps failing while time moves past every pending retry, [`MAX_FAILURES`] passes in a
    /// row: every once-timer must end `gave_up` (without this the generator almost never got there).
    FailStreak,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (0..4usize, 0..4u8, 0..600u16).prop_map(|(id, cadence, offset_s)| Op::Upsert { id, cadence, offset_s }),
        2 => (0..4usize).prop_map(Op::Reupsert),
        3 => (0..900u16).prop_map(Op::Advance),
        1 => (60..300_000u32).prop_map(Op::Jump),
        1 => Just(Op::Back),
        5 => Just(Op::Fire),
        2 => prop::bool::weighted(0.4).prop_map(Op::Fail),
        1 => Just(Op::FailStreak),
    ]
}

struct Rec {
    fail: Arc<AtomicBool>,
}

impl TimerHandler for Rec {
    fn fire(&self, _tx: &WriteTx<'_>, _t: &Fired) -> Result<(), StoreError> {
        if self.fail.load(Ordering::SeqCst) {
            Err(StoreError::Closed)
        } else {
            Ok(())
        }
    }
}

struct Row {
    cron: Option<String>,
    every: Option<i64>,
    due: i64,
    status: String,
    last_result: Option<String>,
    failures: u32,
    retry_at: Option<i64>,
}

/// (timer, definition generation, due).
type Delivery = (String, u32, TsMs);

struct World {
    _dir: TempDir,
    store: Store,
    clock: TimerClock,
    handlers: Handlers,
    fail: Arc<AtomicBool>,
    /// Real time; `now` is the wall clock, ahead of it after a jump.
    real: TsMs,
    now: TsMs,
    specs: HashMap<usize, TimerSpec>,
    /// Definition generation per timer: bumped when an upsert reschedules (see [`reschedules`]).
    generation: HashMap<String, u32>,
    /// Successful deliveries per (timer, generation, due). A new definition is a new schedule and may
    /// legitimately fire at a due an old one already delivered, so counts are per generation.
    delivered: Arc<Mutex<HashMap<Delivery, u32>>>,
    /// Last delivered due per periodic timer in its current generation, and whether the clock stepped
    /// back since.
    last_due: HashMap<String, (TsMs, bool)>,
    /// Timers whose `due_at` was last set by a fire (the period bound applies to them).
    settled: HashMap<String, bool>,
}

impl World {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let fail = Arc::new(AtomicBool::new(false));
        let mut handlers = Handlers::new();
        handlers.insert(
            TimerKind::Followup,
            Arc::new(Rec { fail: fail.clone() }) as Arc<dyn TimerHandler>,
        );
        let t0 = "2026-01-05T06:58:00Z"
            .parse::<Timestamp>()
            .unwrap()
            .as_millisecond();
        Self {
            _dir: dir,
            store,
            clock: TimerClock {
                tz: TimeZone::get("Europe/Berlin").unwrap(),
                late_after: Duration::from_secs(120),
            },
            handlers,
            fail,
            real: t0,
            now: t0,
            specs: HashMap::new(),
            generation: HashMap::new(),
            delivered: Arc::default(),
            last_due: HashMap::new(),
            settled: HashMap::new(),
        }
    }

    fn row(&self, id: &str) -> Option<Row> {
        let id = id.to_owned();
        self.store
            .read_blocking(move |c| {
                Ok::<_, StoreError>(
                    c.query_row(
                        "SELECT cron, every_ms, due_at, status, last_result, failures, retry_at
                         FROM timers WHERE id = ?1",
                        [id],
                        |r| {
                            Ok(Row {
                                cron: r.get(0)?,
                                every: r.get(1)?,
                                due: r.get(2)?,
                                status: r.get(3)?,
                                last_result: r.get(4)?,
                                failures: r.get(5)?,
                                retry_at: r.get(6)?,
                            })
                        },
                    )
                    .optional()?,
                )
            })
            .unwrap()
    }

    fn upsert(&self, spec: TimerSpec) {
        let clock = self.clock.clone();
        self.store
            .write_blocking(move |tx| upsert_in_tx(tx, &spec, &clock))
            .unwrap();
    }

    fn apply(&mut self, op: Op) {
        match op {
            Op::Upsert {
                id,
                cadence,
                offset_s,
            } => {
                let cadence = match cadence {
                    0 => Cadence::Once,
                    1 => Cadence::Every(Duration::from_secs(60)),
                    2 => Cadence::Every(Duration::from_secs(300)),
                    _ => Cadence::Cron("*/5 * * * *".into()),
                };
                let spec = TimerSpec {
                    id: IDS[id].into(),
                    kind: TimerKind::Followup,
                    lane: None,
                    project_id: None,
                    cadence,
                    first_due: Some(self.now + i64::from(offset_s) * 1_000),
                    payload: serde_json::json!({}),
                    created_by: "prop".into(),
                };
                self.upsert(spec.clone());
                if self
                    .specs
                    .get(&id)
                    .is_none_or(|old| reschedules(old, &spec))
                {
                    *self.generation.entry(IDS[id].into()).or_default() += 1;
                    self.last_due.remove(IDS[id]);
                }
                self.specs.insert(id, spec);
                self.settled.insert(IDS[id].into(), false);
            }
            Op::Reupsert(id) => {
                let Some(spec) = self.specs.get(&id).cloned() else {
                    return;
                };
                let before = self.row(IDS[id]).unwrap();
                self.upsert(spec);
                let after = self.row(IDS[id]).unwrap();
                assert_eq!(
                    (after.due, &after.status, after.failures, after.retry_at),
                    (before.due, &before.status, before.failures, before.retry_at),
                    "re-upserting the same definition changes nothing ({})",
                    IDS[id]
                );
            }
            Op::Advance(s) => {
                self.real += i64::from(s) * 1_000;
                self.now += i64::from(s) * 1_000;
            }
            Op::Jump(s) => self.now += i64::from(s) * 1_000,
            Op::Back => {
                if self.now > self.real {
                    for v in self.last_due.values_mut() {
                        v.1 = true;
                    }
                }
                self.now = self.real;
            }
            Op::Fire => self.fire(),
            Op::Fail(f) => self.fail.store(f, Ordering::SeqCst),
            Op::FailStreak => self.fail_streak(),
        }
        self.check();
    }

    fn fire(&mut self) {
        type Snap = Option<(i64, Option<i64>, u32, Option<String>)>;
        let snap = |w: &Self| -> Vec<Snap> {
            IDS.iter()
                .map(|id| {
                    w.row(id)
                        .map(|r| (r.due, r.retry_at, r.failures, r.last_result))
                })
                .collect()
        };
        let before = snap(self);
        let (now, clock, h) = (self.now, self.clock.clone(), self.handlers.clone());
        let out = self
            .store
            .write_blocking(move |tx| fire_due(tx, now, &clock, &h))
            .unwrap();
        for f in &out.fired {
            *self
                .delivered
                .lock()
                .unwrap()
                .entry(self.key(&f.id, f.due_at))
                .or_default() += 1;
            let periodic = self
                .row(&f.id)
                .is_some_and(|r| r.cron.is_some() || r.every.is_some());
            if periodic {
                if let Some((last, stepped)) = self.last_due.get(&f.id) {
                    assert!(
                        *stepped || f.due_at > *last,
                        "{} fired due {} again (last {last})",
                        f.id,
                        f.due_at
                    );
                }
                self.last_due.insert(f.id.clone(), (f.due_at, false));
            }
        }
        // Timers this pass fired or moved.
        for (k, after) in snap(self).into_iter().enumerate() {
            if after != before[k] || out.fired.iter().any(|f| f.id == IDS[k]) {
                self.settled.insert(IDS[k].into(), true);
            }
        }
        // After a pass nothing due is left, and periodic dues set by a fire sit at most a period ahead,
        // even after the clock stepped back.
        for id in IDS {
            let Some(r) = self.row(id) else { continue };
            if r.status != "active" {
                continue;
            }
            assert!(
                r.retry_at.unwrap_or(r.due) > now,
                "{id} still due after a pass"
            );
            if !self.settled.get(id).copied().unwrap_or(false) {
                continue;
            }
            if let Some(ms) = r.every {
                assert!(
                    r.due <= now + ms,
                    "{id} due {} more than a period after {now}",
                    r.due
                );
            }
            if let Some(expr) = &r.cron {
                let next = next_cron(expr, now, &self.clock.tz).unwrap();
                assert!(
                    r.due <= next,
                    "{id} due {} after the next occurrence {next}",
                    r.due
                );
            }
        }
    }

    fn key(&self, id: &str, due: TsMs) -> Delivery {
        let g = self.generation.get(id).copied().unwrap_or(0);
        (id.to_owned(), g, due)
    }

    fn check(&self) {
        let delivered = self.delivered.lock().unwrap();
        for (id, spec) in &self.specs {
            let r = self.row(IDS[*id]).unwrap();
            if spec.cadence != Cadence::Once {
                continue;
            }
            let n = delivered
                .get(&self.key(IDS[*id], r.due))
                .copied()
                .unwrap_or(0);
            assert!(n <= 1, "once-timer {} delivered {n} times", IDS[*id]);
            match r.status.as_str() {
                "done" if n == 1 => assert_eq!(r.failures, 0),
                "done" => {
                    assert_eq!(
                        r.last_result.as_deref(),
                        Some("gave_up"),
                        "once-timer done undelivered"
                    );
                    assert_eq!(r.failures, MAX_FAILURES);
                }
                "active" => {
                    assert_eq!(n, 0, "delivered once-timer still active");
                    assert_eq!(
                        r.failures > 0,
                        r.retry_at.is_some(),
                        "a failed once-timer waits to retry"
                    );
                    assert!(r.failures < MAX_FAILURES);
                }
                other => panic!("once-timer {other}"),
            }
        }
    }

    fn fail_streak(&mut self) {
        self.fail.store(true, Ordering::SeqCst);
        let once: Vec<&str> = self
            .specs
            .iter()
            .filter(|(_, s)| s.cadence == Cadence::Once)
            .map(|(id, _)| IDS[*id])
            .collect();
        for _ in 0..MAX_FAILURES {
            // Move (real time and wall clock together) just past the latest pending fire, so every
            // active timer fails once per pass.
            let latest = IDS
                .iter()
                .filter_map(|id| self.row(id))
                .filter(|r| r.status == "active")
                .map(|r| r.retry_at.unwrap_or(r.due))
                .max();
            let Some(latest) = latest else { break };
            let step = (latest - self.now).max(0) + 1_000;
            self.real += step;
            self.now += step;
            self.fire();
            self.check();
        }
        for id in once {
            let r = self.row(id).unwrap();
            assert_eq!(
                r.status, "done",
                "{id} still active after {MAX_FAILURES} failed passes"
            );
        }
        self.fail.store(false, Ordering::SeqCst);
    }

    /// With the handler healthy and real time moving on, every pending once-timer is delivered.
    fn drain(&mut self) {
        self.apply(Op::Fail(false));
        self.apply(Op::Back);
        // A once-timer set while the clock was ahead waits for real time to get there.
        let latest = IDS
            .iter()
            .filter_map(|id| self.row(id))
            .map(|r| r.retry_at.unwrap_or(r.due))
            .max()
            .unwrap_or(self.real);
        while self.real <= latest + 3_600_000 {
            self.apply(Op::Advance(900));
            self.apply(Op::Fire);
        }
        let delivered = self.delivered.lock().unwrap();
        for (id, spec) in &self.specs {
            if spec.cadence != Cadence::Once {
                continue;
            }
            let r = self.row(IDS[*id]).unwrap();
            assert_eq!(r.status, "done", "once-timer {} never finished", IDS[*id]);
            let n = delivered
                .get(&self.key(IDS[*id], r.due))
                .copied()
                .unwrap_or(0);
            assert!(n == 1 || r.last_result.as_deref() == Some("gave_up"));
        }
    }
}

/// Whether upserting `new` over `old` starts a new schedule (the contract of [`upsert_in_tx`]): a changed
/// cadence does, and so does a once-timer moved to another time. The same periodic cadence keeps its
/// pending due and the same once time keeps its state, `done` included, so those continue the generation.
fn reschedules(old: &TimerSpec, new: &TimerSpec) -> bool {
    old.cadence != new.cadence || (new.cadence == Cadence::Once && old.first_due != new.first_due)
}

proptest! {
    // `PROPTEST_CASES` raises the count for soak runs (an explicit `cases` would otherwise ignore it).
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(96),
        ..ProptestConfig::default()
    })]

    #[test]
    fn timers_state_machine(ops in prop::collection::vec(op(), 1..80)) {
        let mut w = World::new();
        for o in ops {
            w.apply(o);
        }
        w.drain();
    }
}
