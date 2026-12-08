use std::sync::Mutex;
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
    assert_eq!(inputs[0].0, format!("job:daily:{due0}"));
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

#[test]
fn failing_handler_is_isolated_and_missing_handler_skips() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir);
    struct Boom;
    impl TimerHandler for Boom {
        fn fire(&self, tx: &WriteTx<'_>, _t: &Fired) -> Result<(), StoreError> {
            // Writes, then fails: the write must roll back with it.
            tx.execute(
                "INSERT INTO kv(key, value_json, updated_at) VALUES ('boom', '1', 0)",
                [],
            )?;
            Err(StoreError::Closed)
        }
    }
    let t0 = 1_800_000_000_000;
    for (id, kind) in [("retry:a", TimerKind::Retry), ("rel:a", TimerKind::Release)] {
        let mut s = spec(id, Cadence::Once);
        s.kind = kind;
        s.first_due = Some(t0);
        upsert(&store, s);
    }
    let mut h = Handlers::new();
    h.insert(TimerKind::Retry, Arc::new(Boom) as Arc<dyn TimerHandler>);
    let out = fire(&store, t0, h);
    assert!(out.fired.is_empty());
    assert_eq!(
        row(&store, "retry:a"),
        (t0, "done".into(), Some("skipped".into()))
    );
    assert_eq!(
        row(&store, "rel:a"),
        (t0, "done".into(), Some("skipped".into()))
    );
    let boom: i64 = store
        .read_blocking(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT count(*) FROM kv WHERE key = 'boom'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(boom, 0, "failed handler's writes rolled back");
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
