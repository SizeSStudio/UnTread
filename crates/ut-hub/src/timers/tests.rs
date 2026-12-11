use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::TempDir;
use ut_protocol::api::types::{Domain, RoleName};
use ut_protocol::api::views::ThreadKind;

use super::*;
use crate::lane::{LaneSpec, ensure_lane};
use crate::store::StoreOptions;

fn open(dir: &TempDir) -> Store {
    Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap()
}

/// Fictional zone with DST, so cron tests exercise the zone math.
fn clock() -> TimerClock {
    TimerClock {
        tz: TimeZone::get("Europe/Berlin").unwrap(),
        late_after: Duration::from_secs(120),
    }
}

fn ms(s: &str) -> TsMs {
    s.parse::<Timestamp>().unwrap().as_millisecond()
}

fn spec(id: &str, cadence: Cadence) -> TimerSpec {
    TimerSpec {
        id: id.into(),
        kind: TimerKind::Schedule,
        lane: None,
        project_id: None,
        cadence,
        first_due: None,
        payload: serde_json::json!({ "text": "daily reading", "label": "daily" }),
        created_by: "test".into(),
    }
}

fn upsert(store: &Store, s: TimerSpec) -> TsMs {
    store
        .write_blocking(move |tx| upsert_in_tx(tx, &s, &clock()))
        .unwrap()
}

fn fire(store: &Store, now: TsMs, handlers: Handlers) -> FireOutcome {
    store
        .write_blocking(move |tx| fire_due(tx, now, &clock(), &handlers))
        .unwrap()
}

fn row(store: &Store, id: &str) -> (i64, String, Option<String>) {
    let id = id.to_owned();
    store
        .read_blocking(move |c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT due_at, status, last_result FROM timers WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })
        .unwrap()
}

#[test]
fn cron_follows_the_zone_across_dst() {
    let tz = clock().tz;
    // 09:00 Berlin is 08:00Z in winter and 07:00Z in summer.
    assert_eq!(
        next_cron("0 9 * * *", ms("2026-03-28T12:00:00Z"), &tz).unwrap(),
        ms("2026-03-29T07:00:00Z")
    );
    assert_eq!(
        next_cron("0 9 * * *", ms("2026-03-27T12:00:00Z"), &tz).unwrap(),
        ms("2026-03-28T08:00:00Z")
    );
    // Strictly after.
    assert_eq!(
        next_cron("*/15 * * * *", ms("2026-01-05T10:15:00Z"), &tz).unwrap(),
        ms("2026-01-05T10:30:00Z")
    );
    assert!(matches!(
        next_cron("0 25 * * *", 0, &tz),
        Err(TimerError::Cron { .. })
    ));
}

#[test]
fn lane_timer_posts_once_per_due_and_catches_up_once() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    store
        .write_blocking(|tx| {
            ensure_lane(
                tx,
                &LaneSpec::new(
                    "th_daily",
                    ThreadKind::General,
                    Domain::Personal,
                    RoleName::Main,
                ),
            )
        })
        .unwrap();
    let due0 = ms("2026-01-05T08:00:00Z");
    let mut s = spec("job:daily", Cadence::Cron("0 9 * * *".into()));
    s.lane = Some(LaneId("th_daily".into()));
    s.first_due = Some(due0);
    assert_eq!(upsert(&store, s), due0);

    // On time.
    let out = fire(&store, due0 + 1_000, Handlers::new());
    assert_eq!(out.fired.len(), 1);
    assert!(!out.fired[0].catchup);
    assert_eq!(out.next_due, Some(ms("2026-01-06T08:00:00Z")));
    assert_eq!(row(&store, "job:daily").2.as_deref(), Some("ok"));
    // Nothing due until tomorrow.
    assert!(
        fire(&store, due0 + 60_000, Handlers::new())
            .fired
            .is_empty()
    );

    // Hub was down three days: one catch-up fire, missed count recorded, next due from now.
    let late = ms("2026-01-09T10:30:00Z");
    let out = fire(&store, late, Handlers::new());
    assert_eq!(out.fired.len(), 1);
    assert!(out.fired[0].catchup);
    assert_eq!(out.fired[0].missed, 3, "06, 07, 08 skipped; 09 fired late");
    assert_eq!(
        row(&store, "job:daily"),
        (
            ms("2026-01-10T08:00:00Z"),
            "active".into(),
            Some("catchup".into())
        )
    );

    let inputs: Vec<(String, String, String, String)> = store
        .read_blocking(|c| {
            c.prepare(
                "SELECT source_msg_id, kind, origin_kind, payload_json FROM inputs ORDER BY id",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
        })
        .unwrap();
    assert_eq!(inputs.len(), 2);
    assert!(inputs[0].0.starts_with(&format!("job:daily:{due0}:")));
    assert_eq!(inputs[0].1, "timer");
    assert_eq!(inputs[0].2, "job");
    let payload: InputPayload = serde_json::from_str(&inputs[1].3).unwrap();
    assert_eq!(payload.text, "daily reading");
    assert_eq!(payload.data["catchup"], true);
}

#[test]
fn every_keeps_phase_and_once_finishes() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
    struct Rec(std::sync::Arc<Mutex<Vec<String>>>);
    impl TimerHandler for Rec {
        fn fire(&self, _tx: &WriteTx<'_>, t: &Fired) -> Result<(), StoreError> {
            self.0.lock().unwrap().push(t.id.clone());
            Ok(())
        }
    }
    let handlers = || {
        let mut h = Handlers::new();
        h.insert(
            TimerKind::Probe,
            std::sync::Arc::new(Rec(seen.clone())) as Arc<dyn TimerHandler>,
        );
        h.insert(
            TimerKind::Followup,
            std::sync::Arc::new(Rec(seen.clone())) as Arc<dyn TimerHandler>,
        );
        h
    };
    let t0 = 1_800_000_000_000;
    let mut probe = spec("probe:agy", Cadence::Every(Duration::from_secs(300)));
    probe.kind = TimerKind::Probe;
    probe.first_due = Some(t0);
    upsert(&store, probe);
    let mut fu = spec("fu_1", Cadence::Once);
    fu.kind = TimerKind::Followup;
    fu.first_due = Some(t0 + 10);
    upsert(&store, fu);

    // Fired 40 s late: next due stays on the 5-minute grid.
    let out = fire(&store, t0 + 40_000, handlers());
    assert_eq!(out.fired.len(), 2);
    assert_eq!(row(&store, "probe:agy").0, t0 + 300_000);
    assert_eq!(row(&store, "fu_1").1, "done");
    assert_eq!(out.next_due, Some(t0 + 300_000));
    // 17 minutes later: one fire, three periods counted as missed.
    let out = fire(&store, t0 + 300_000 + 17 * 60_000, handlers());
    assert_eq!(out.fired.len(), 1);
    assert_eq!(out.fired[0].missed, 3);
    assert_eq!(row(&store, "probe:agy").0, t0 + 300_000 * 5);
    assert_eq!(seen.lock().unwrap().len(), 3);
}

fn count(store: &Store, sql: &'static str) -> i64 {
    store
        .read_blocking(move |c| Ok::<_, StoreError>(c.query_row(sql, [], |r| r.get(0))?))
        .unwrap()
}

fn retry_state(store: &Store, id: &str) -> (Option<i64>, u32) {
    let id = id.to_owned();
    store
        .read_blocking(move |c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT retry_at, failures FROM timers WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap()
}

/// Handler that fails while `fail` is set and records successful fires.
struct Flaky {
    fail: Flag,
    ok: Seen,
}

impl TimerHandler for Flaky {
    fn fire(&self, tx: &WriteTx<'_>, t: &Fired) -> Result<(), StoreError> {
        // Writes, then (maybe) fails: the write must roll back with it.
        tx.execute(
            "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, '1', 0)
             ON CONFLICT(key) DO UPDATE SET value_json = value_json + 1",
            [format!("fired:{}", t.id)],
        )?;
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(StoreError::Closed);
        }
        self.ok.lock().unwrap().push((t.id.clone(), t.due_at));
        Ok(())
    }
}

type Flag = Arc<std::sync::atomic::AtomicBool>;
type Seen = Arc<Mutex<Vec<(String, TsMs)>>>;

fn flaky() -> (Handlers, Flag, Seen) {
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let ok = Arc::new(Mutex::new(Vec::new()));
    let mut h = Handlers::new();
    for kind in [TimerKind::Retry, TimerKind::Probe, TimerKind::Followup] {
        h.insert(
            kind,
            Arc::new(Flaky {
                fail: fail.clone(),
                ok: ok.clone(),
            }) as Arc<dyn TimerHandler>,
        );
    }
    (h, fail, ok)
}

/// Regression (#361 review 9): a failed once-timer was marked done and never retried.
#[test]
fn failing_once_timer_retries_with_backoff_then_gives_up() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let t0 = 1_800_000_000_000;
    let mut s = spec("retry:a", Cadence::Once);
    s.kind = TimerKind::Retry;
    s.first_due = Some(t0);
    upsert(&store, s);
    let (h, _fail, ok) = flaky();
    let out = fire(&store, t0, h.clone());
    assert!(out.fired.is_empty());
    assert!(out.alerts.is_empty());
    assert_eq!(
        row(&store, "retry:a"),
        (t0, "active".into(), Some("retrying".into())),
        "a failed once-timer stays active"
    );
    assert_eq!(retry_state(&store, "retry:a"), (Some(t0 + 30_000), 1));
    assert_eq!(
        count(&store, "SELECT count(*) FROM kv WHERE key LIKE 'fired:%'"),
        0,
        "failed handler's writes rolled back"
    );
    assert_eq!(out.next_due, Some(t0 + 30_000));
    // Not before the backoff.
    assert!(fire(&store, t0 + 29_999, h.clone()).fired.is_empty());
    assert_eq!(retry_state(&store, "retry:a").1, 1);

    // Retries at +30 s, +60 s, +120 s, +240 s; the fifth failure gives up and alerts.
    let mut at = t0 + 30_000;
    let mut alerts = Vec::new();
    for n in 2..=MAX_FAILURES {
        let out = fire(&store, at, h.clone());
        alerts.extend(out.alerts);
        if n < MAX_FAILURES {
            let (retry, failures) = retry_state(&store, "retry:a");
            assert_eq!(failures, n);
            assert_eq!(retry, Some(at + (30_000 << (n - 1))));
            at = retry.unwrap();
        }
    }
    assert_eq!(
        alerts,
        [TimerAlert {
            id: "retry:a".into(),
            failures: MAX_FAILURES,
            gave_up: true
        }]
    );
    assert_eq!(
        row(&store, "retry:a"),
        (t0, "done".into(), Some("gave_up".into()))
    );
    assert!(ok.lock().unwrap().is_empty());
}

/// Regression (#361 round 2, 6): a once-timer nobody takes (no handler for its kind, or its lane was
/// deleted) ended `done` / `skipped` without a word. Now it retries like any failed delivery and gives up
/// with an alert.
#[test]
fn undeliverable_once_timer_retries_then_gives_up_with_an_alert() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let t0 = 1_800_000_000_000;
    let mut no_handler = spec("rel:a", Cadence::Once);
    no_handler.kind = TimerKind::Release;
    no_handler.first_due = Some(t0);
    upsert(&store, no_handler);
    let mut no_lane = spec("fu_lane", Cadence::Once);
    no_lane.kind = TimerKind::Followup;
    no_lane.lane = Some(LaneId("th_deleted".into()));
    no_lane.first_due = Some(t0);
    upsert(&store, no_lane);

    let (h, _fail, _ok) = flaky();
    let out = fire(&store, t0, h.clone());
    assert!(out.fired.is_empty());
    for id in ["rel:a", "fu_lane"] {
        assert_eq!(
            row(&store, id),
            (t0, "active".into(), Some("retrying".into())),
            "{id}: undeliverable is a failure, not a finish"
        );
        assert_eq!(retry_state(&store, id), (Some(t0 + 30_000), 1));
    }
    let mut at = t0;
    let mut alerts = Vec::new();
    for _ in 1..MAX_FAILURES {
        at = retry_state(&store, "rel:a").0.unwrap();
        alerts.extend(fire(&store, at, h.clone()).alerts);
    }
    alerts.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(
        alerts,
        [
            TimerAlert {
                id: "fu_lane".into(),
                failures: MAX_FAILURES,
                gave_up: true
            },
            TimerAlert {
                id: "rel:a".into(),
                failures: MAX_FAILURES,
                gave_up: true
            }
        ]
    );
    for id in ["rel:a", "fu_lane"] {
        assert_eq!(row(&store, id), (t0, "done".into(), Some("gave_up".into())));
    }
    assert!(at > t0);
}

#[test]
fn once_timer_retry_succeeds_with_its_original_due() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let t0 = 1_800_000_000_000;
    let mut s = spec("fu_x", Cadence::Once);
    s.kind = TimerKind::Followup;
    s.first_due = Some(t0);
    upsert(&store, s.clone());
    let (h, fail, ok) = flaky();
    fire(&store, t0, h.clone());
    fail.store(false, std::sync::atomic::Ordering::SeqCst);
    let out = fire(&store, t0 + 30_000, h.clone());
    assert_eq!(out.fired.len(), 1);
    assert_eq!(
        out.fired[0].due_at, t0,
        "the fire keeps its due (lane dedupe key)"
    );
    assert_eq!(row(&store, "fu_x"), (t0, "done".into(), Some("ok".into())));
    assert_eq!(retry_state(&store, "fu_x"), (None, 0));
    // A boot reload of the same definition does not fire it again (#361 review 10).
    upsert(&store, s);
    assert_eq!(row(&store, "fu_x").1, "done");
    assert!(fire(&store, t0 + 3_600_000, h).fired.is_empty());
    assert_eq!(*ok.lock().unwrap(), [("fu_x".to_owned(), t0)]);
}

#[test]
fn periodic_timer_moves_on_after_a_failure_and_alerts_on_a_streak() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let t0 = 1_800_000_000_000;
    let mut s = spec("probe:x", Cadence::Every(Duration::from_secs(60)));
    s.kind = TimerKind::Probe;
    s.first_due = Some(t0);
    upsert(&store, s);
    let (h, fail, _ok) = flaky();
    let mut alerts = Vec::new();
    for k in 0..MAX_FAILURES as i64 {
        let out = fire(&store, t0 + k * 60_000, h.clone());
        alerts.extend(out.alerts);
        assert_eq!(
            row(&store, "probe:x").0,
            t0 + (k + 1) * 60_000,
            "next period is the retry"
        );
    }
    assert_eq!(alerts.len(), 1);
    assert!(!alerts[0].gave_up);
    assert_eq!(row(&store, "probe:x").1, "active");
    fail.store(false, std::sync::atomic::Ordering::SeqCst);
    fire(&store, t0 + 5 * 60_000, h);
    assert_eq!(
        retry_state(&store, "probe:x").1,
        0,
        "success clears the streak"
    );
}

/// Regression (#361 review 10): a finished once-timer re-upserted (every boot reloads definitions) fired
/// again.
#[test]
fn done_once_timer_is_not_reactivated_by_the_same_definition() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let t0 = 1_800_000_000_000;
    let mut s = spec("fu_once", Cadence::Once);
    s.kind = TimerKind::Followup;
    s.first_due = Some(t0);
    upsert(&store, s.clone());
    let (h, fail, ok) = flaky();
    fail.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(fire(&store, t0, h.clone()).fired.len(), 1);
    for _ in 0..3 {
        upsert(&store, s.clone());
        assert!(fire(&store, t0 + 10_000, h.clone()).fired.is_empty());
    }
    assert_eq!(row(&store, "fu_once").1, "done");
    // A new time is a new reminder.
    s.first_due = Some(t0 + 20_000);
    upsert(&store, s);
    assert_eq!(row(&store, "fu_once").1, "active");
    assert_eq!(fire(&store, t0 + 20_000, h).fired.len(), 1);
    assert_eq!(ok.lock().unwrap().len(), 2);
}

/// Regression (#361 review 11): after a brief forward clock jump, due_at stayed in the future.
#[test]
fn clock_stepping_back_pulls_periodic_dues_back() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let t0 = ms("2026-01-05T07:00:00Z");
    let mut every = spec("probe:e", Cadence::Every(Duration::from_secs(600)));
    every.kind = TimerKind::Probe;
    every.first_due = Some(t0);
    upsert(&store, every);
    let mut daily = spec("job:d", Cadence::Cron("0 9 * * *".into()));
    daily.kind = TimerKind::Followup;
    daily.first_due = Some(t0);
    upsert(&store, daily);
    let (h, fail, _ok) = flaky();
    fail.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(fire(&store, t0, h.clone()).fired.len(), 2);

    // Clock jumps three days ahead, both fire there, then the clock comes back.
    let ahead = t0 + 3 * 86_400_000;
    assert_eq!(fire(&store, ahead, h.clone()).fired.len(), 2);
    assert!(row(&store, "job:d").0 > ahead);
    let back = t0 + 120_000;
    let out = fire(&store, back, h.clone());
    assert!(out.fired.is_empty());
    assert_eq!(
        row(&store, "probe:e").0,
        t0 + 600_000,
        "back on the grid, one period ahead at most"
    );
    assert_eq!(
        row(&store, "job:d").0,
        ms("2026-01-05T08:00:00Z"),
        "next 09:00 Berlin after now"
    );
    assert_eq!(out.next_due, Some(t0 + 600_000));
    // A due legitimately far ahead without a fire in the future is left alone.
    let mut later = spec("probe:later", Cadence::Every(Duration::from_secs(60)));
    later.kind = TimerKind::Probe;
    later.first_due = Some(t0 + 86_400_000);
    upsert(&store, later);
    fire(&store, back, h);
    assert_eq!(row(&store, "probe:later").0, t0 + 86_400_000);
}

/// Regression (#361 review 7): catching up 64 minutely crons after a long outage took 2.5 s inside the
/// write transaction (every count re-parsed the expression, up to 10 000 steps each).
#[test]
fn catching_up_many_crons_stays_fast() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let now = ms("2026-03-01T00:00:00Z");
    for k in 0..64 {
        let mut s = spec(&format!("job:{k}"), Cadence::Cron("* * * * *".into()));
        s.kind = TimerKind::Followup;
        s.first_due = Some(now - 30 * 86_400_000);
        upsert(&store, s);
    }
    let (h, fail, _ok) = flaky();
    fail.store(false, std::sync::atomic::Ordering::SeqCst);
    let started = std::time::Instant::now();
    let out = fire(&store, now, h);
    let took = started.elapsed();
    assert_eq!(out.fired.len(), 64);
    assert!(
        out.fired
            .iter()
            .all(|f| f.missed == MISSED_CAP && f.catchup)
    );
    eprintln!("64 crons caught up in {took:?}");
    assert!(
        took < Duration::from_millis(1_500),
        "catch-up took {took:?}"
    );
}

#[test]
fn upsert_keeps_schedule_and_pause_resume() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let t0 = 1_800_000_000_000;
    let mut s = spec("patrol:pj", Cadence::Every(Duration::from_secs(3600)));
    s.kind = TimerKind::Patrol;
    s.first_due = Some(t0);
    assert_eq!(upsert(&store, s.clone()), t0);
    // Reload with the same cadence: due unchanged even with a different first_due.
    s.first_due = Some(t0 + 5);
    assert_eq!(upsert(&store, s.clone()), t0);
    // Paused survives a reload.
    assert!(
        store
            .write_blocking(|tx| pause_in_tx(tx, "patrol:pj"))
            .unwrap()
    );
    upsert(&store, s.clone());
    assert_eq!(row(&store, "patrol:pj").1, "paused");
    assert!(
        fire(&store, t0 + 10 * 3_600_000, Handlers::new())
            .fired
            .is_empty()
    );
    // Changed cadence reschedules.
    s.cadence = Cadence::Every(Duration::from_secs(7200));
    s.first_due = Some(t0 + 99);
    assert_eq!(upsert(&store, s), t0 + 99);
    // Resume after the due passed: next grid point after now, no catch-up for paused time.
    let resumed = store
        .write_blocking(|tx| resume_in_tx(tx, "patrol:pj", &clock()))
        .unwrap();
    assert!(resumed);
    let (due, status, _) = row(&store, "patrol:pj");
    assert_eq!(status, "active");
    assert!(due > crate::store::now_ms() - 1, "resumed into the future");
    assert!(
        store
            .write_blocking(|tx| cancel_in_tx(tx, "patrol:pj"))
            .unwrap()
    );
    assert!(matches!(
        store.write_blocking(|tx| upsert_in_tx(tx, &spec("x", Cadence::Once), &clock())),
        Err(TimerError::OnceWithoutDue)
    ));
    assert!(matches!(
        store.write_blocking(|tx| upsert_in_tx(
            tx,
            &spec("y", Cadence::Every(Duration::from_millis(10))),
            &clock()
        )),
        Err(TimerError::Interval)
    ));
}

#[tokio::test]
async fn scheduler_loop_fires_and_wakes_on_upsert() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    store
        .write(|tx| {
            ensure_lane(
                tx,
                &LaneSpec::new("th_fu", ThreadKind::General, Domain::Work, RoleName::Main),
            )
        })
        .await
        .unwrap();
    let timers = Timers::new(store.clone(), clock());
    let handle = timers.spawn(Handlers::new());
    // Upserted after the loop went to sleep with nothing due: the wake must pick it up.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut s = spec("fu_soon", Cadence::Once);
    s.kind = TimerKind::Followup;
    s.lane = Some(LaneId("th_fu".into()));
    s.first_due = Some(crate::store::now_ms() + 100);
    timers.upsert(s).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let n: i64 = store
            .read(|c| {
                Ok::<_, StoreError>(c.query_row("SELECT count(*) FROM inputs", [], |r| r.get(0))?)
            })
            .await
            .unwrap();
        if n == 1 {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "timer never fired");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    handle.abort();
}

/// The redefinition chain the proptest found (seed `75d9e954…`): one id goes every 5 min → every 60 s →
/// once, each new definition starting at a due the previous one already delivered. Each definition is a
/// new schedule (upsert reschedules on a changed cadence), so each fires exactly once there; re-upserting
/// the finished once-timer does not fire it again.
fn redefine_chain(store: &Store, lane: Option<&str>, h: &Handlers) -> Vec<(TsMs, TsMs)> {
    let d = ms("2026-01-05T07:00:00Z");
    let mut out = Vec::new();
    for cadence in [
        Cadence::Every(Duration::from_secs(300)),
        Cadence::Every(Duration::from_secs(60)),
        Cadence::Once,
    ] {
        let mut s = spec("fu_x", cadence);
        s.kind = TimerKind::Followup;
        s.lane = lane.map(|l| LaneId(l.into()));
        s.first_due = Some(d);
        assert_eq!(upsert(store, s), d);
        let fired = fire(store, d, h.clone()).fired;
        assert_eq!(fired.len(), 1, "a new definition fires at its first due");
        out.push((fired[0].due_at, row(store, "fu_x").0));
    }
    assert_eq!(row(store, "fu_x").1, "done");
    // Same once definition again (every boot reloads it): stays done, no second fire.
    let mut s = spec("fu_x", Cadence::Once);
    s.kind = TimerKind::Followup;
    s.lane = lane.map(|l| LaneId(l.into()));
    s.first_due = Some(d);
    upsert(store, s);
    assert!(fire(store, d + 1_000, h.clone()).fired.is_empty());
    assert_eq!(row(store, "fu_x").1, "done");
    out
}

#[test]
fn redefined_timer_fires_once_at_a_due_the_old_schedule_delivered() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let (h, fail, ok) = flaky();
    fail.store(false, std::sync::atomic::Ordering::SeqCst);
    let d = ms("2026-01-05T07:00:00Z");
    // (fired due, due after the fire): each schedule moves on by its own rule.
    assert_eq!(
        redefine_chain(&store, None, &h),
        vec![(d, d + 300_000), (d, d + 60_000), (d, d)]
    );
    assert_eq!(*ok.lock().unwrap(), vec![("fu_x".to_owned(), d); 3]);
}

/// Lane timers dedupe on `source_msg_id`; with `<id>:<due>` alone the second and third definitions'
/// fires were swallowed as replays and the timer still ended `done`/`ok` — lost fires.
#[test]
fn redefined_lane_timer_posts_each_definition_and_dedupes_refires() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    store
        .write_blocking(|tx| {
            ensure_lane(
                tx,
                &LaneSpec::new(
                    "th_fu",
                    ThreadKind::General,
                    Domain::Personal,
                    RoleName::Main,
                ),
            )
        })
        .unwrap();
    redefine_chain(&store, Some("th_fu"), &Handlers::new());
    let keys = |store: &Store| -> Vec<String> {
        store
            .read_blocking(|c| {
                c.prepare("SELECT source_msg_id FROM inputs WHERE source = 'timer' ORDER BY id")?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(StoreError::from)
            })
            .unwrap()
    };
    let posted = keys(&store);
    assert_eq!(posted.len(), 3, "one input per definition: {posted:?}");
    let d = ms("2026-01-05T07:00:00Z");
    assert!(posted.iter().all(|k| k.starts_with(&format!("fu_x:{d}:"))));

    // One schedule re-firing a due it already posted (clock stepped back onto it) stays one input.
    let mut s = spec("job:step", Cadence::Every(Duration::from_secs(300)));
    s.lane = Some(LaneId("th_fu".into()));
    s.first_due = Some(d);
    upsert(&store, s);
    fire(&store, d, Handlers::new());
    fire(&store, d + 300_000, Handlers::new());
    // Back to just before `d`: the due is pulled back onto `d`, which fires again.
    let out = fire(&store, d - 1, Handlers::new());
    assert!(out.fired.is_empty());
    assert_eq!(row(&store, "job:step").0, d);
    assert_eq!(fire(&store, d, Handlers::new()).fired.len(), 1);
    let step: Vec<String> = keys(&store)
        .into_iter()
        .filter(|k| k.starts_with("job:step:"))
        .collect();
    assert_eq!(step.len(), 2, "re-fire of a posted due deduped: {step:?}");
}

/// hub-boot #380 MF-6: a cron due computed in the wrong zone (the hub first ran without `UT_TZ`) is not
/// locked in when the zone is fixed; re-upserting in the same zone still keeps the pending due.
#[test]
fn a_cron_due_from_another_zone_is_recomputed() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    let in_zone = |name: &'static str| TimerClock {
        tz: TimeZone::get(name).unwrap(),
        late_after: Duration::from_secs(120),
    };
    let up = |clock: TimerClock| {
        let s = spec("job:morning", Cadence::Cron("50 7 * * *".into()));
        store
            .write_blocking(move |tx| upsert_in_tx(tx, &s, &clock))
            .unwrap()
    };
    let utc = up(in_zone("UTC"));
    let again = up(in_zone("UTC"));
    assert_eq!(utc, again, "same zone keeps the pending due");
    let tokyo = up(in_zone("Asia/Tokyo"));
    assert_ne!(tokyo, utc, "the zone fix moves it");
    // Tokyo has no DST: 07:50 local is 22:50 UTC.
    let secs_of_day = (tokyo / 1000).rem_euclid(86_400);
    assert_eq!(secs_of_day, (22 * 60 + 50) * 60);
    assert_eq!(row(&store, "job:morning").0, tokyo);
}
