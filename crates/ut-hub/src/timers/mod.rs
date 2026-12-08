//! Table-driven timers (schema.md `timers`; §底4.1: the hub is the only scheduler).
//!
//! Definitions live in `jobs.yaml` / `ut-project.yaml` and are upserted here at load; this table only
//! holds run state. A timer fires inside one write transaction that both delivers it and moves `due_at`
//! on, so a fire is never lost or doubled across crashes:
//! - lane timers post an input with `source_msg_id = <timer_id>:<due_at>` (deduped even if re-fired);
//! - other kinds (probe, outbox retry, release …) call a [`TimerHandler`] registered for the kind, in the
//!   same transaction (behind a savepoint, so one failing handler does not block the rest).
//!
//! Missed fires (hub down, laptop asleep) are caught up once, not once per missed period, and marked
//! `catchup` with the number of skipped occurrences, so "the daily reading arrives; a missed one is re-run
//! and flagged" (12 §6 acceptance 6) holds without a burst of stale runs.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use croner::Cron;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use ut_protocol::api::types::{LaneId, Origin, OriginKind, ProjectId, TsMs};

use crate::lane::{InputKind, InputPayload, LaneError, LaneEvent, post_in_tx};
use crate::store::{Store, StoreError, WriteTx, now_ms};

/// `timers.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimerKind {
    /// A scheduled job (daily reading, digest …).
    Schedule,
    /// A one-off reminder an agent or the owner set.
    Followup,
    /// Project patrol cadence.
    Patrol,
    /// Agent recovery probe (12 §4.2).
    Probe,
    /// Retry after an upstream error (12 §4.1).
    Retry,
    /// Idle release of an agent process.
    Release,
    /// Outbox deadline / resend.
    Outbox,
}

/// When a timer fires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cadence {
    /// Once at `first_due`, then `done`.
    Once,
    /// Fixed interval; keeps its phase (next = due + k·every), so it doesn't drift with load.
    Every(Duration),
    /// Five-field cron in the clock's time zone ("按我的时区").
    Cron(String),
}

/// A timer definition to upsert.
#[derive(Debug, Clone, PartialEq)]
pub struct TimerSpec {
    /// `job:<name>`, `patrol:<project>`, `probe:<agent>`, `fu_<…>` …
    pub id: String,
    pub kind: TimerKind,
    /// Set → the fire is posted to this lane as an input.
    pub lane: Option<LaneId>,
    pub project_id: Option<ProjectId>,
    pub cadence: Cadence,
    /// First fire. Required for [`Cadence::Once`]; otherwise the cadence's next time after now.
    pub first_due: Option<TsMs>,
    /// Handed back on fire. For lane timers `text` becomes the input text and `label` the origin label.
    pub payload: serde_json::Value,
    pub created_by: String,
}

/// Time zone and lateness rules.
#[derive(Debug, Clone)]
pub struct TimerClock {
    pub tz: TimeZone,
    /// A fire later than this after `due_at` counts as a catch-up.
    pub late_after: Duration,
}

impl Default for TimerClock {
    fn default() -> Self {
        Self {
            tz: TimeZone::system(),
            late_after: Duration::from_secs(120),
        }
    }
}

impl TimerClock {
    /// `UT_TZ` (IANA name) if set and valid, else the system zone.
    pub fn from_env() -> Self {
        let tz = std::env::var("UT_TZ")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .and_then(|name| match TimeZone::get(name.trim()) {
                Ok(tz) => Some(tz),
                Err(e) => {
                    tracing::warn!(tz = name, error = %e, "UT_TZ not usable; using the system zone");
                    None
                }
            })
            .unwrap_or_else(TimeZone::system);
        Self {
            tz,
            ..Self::default()
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TimerError {
    #[error(transparent)]
    Lane(#[from] LaneError),
    #[error("bad cron {expr:?}: {msg}")]
    Cron { expr: String, msg: String },
    #[error("interval must be at least one second")]
    Interval,
    #[error("a once timer needs first_due")]
    OnceWithoutDue,
    #[error("cron {0:?} has no next occurrence")]
    NoNext(String),
}

impl From<StoreError> for TimerError {
    fn from(e: StoreError) -> Self {
        Self::Lane(LaneError::Store(e))
    }
}

impl From<rusqlite::Error> for TimerError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Lane(LaneError::from(e))
    }
}

impl From<serde_json::Error> for TimerError {
    fn from(e: serde_json::Error) -> Self {
        Self::Lane(LaneError::from(e))
    }
}

fn parse_cron(expr: &str) -> Result<Cron, TimerError> {
    Cron::from_str(expr.trim()).map_err(|e| TimerError::Cron {
        expr: expr.to_owned(),
        msg: e.to_string(),
    })
}

/// Next cron time strictly after `after_ms`, in `tz` (DST gaps and folds handled by croner + jiff).
pub fn next_cron(expr: &str, after_ms: TsMs, tz: &TimeZone) -> Result<TsMs, TimerError> {
    let cron = parse_cron(expr)?;
    let start = Timestamp::from_millisecond(after_ms)
        .map_err(|_| TimerError::NoNext(expr.to_owned()))?
        .to_zoned_datetime(tz.clone());
    let next = cron
        .find_next_occurrence(&start, false)
        .map_err(|_| TimerError::NoNext(expr.to_owned()))?;
    Ok(next.timestamp().as_millisecond())
}

fn every_ms(d: Duration) -> Result<i64, TimerError> {
    let ms = i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
    if ms < 1_000 {
        return Err(TimerError::Interval);
    }
    Ok(ms)
}

/// Inserts or updates a timer definition. Re-upserting the same cadence keeps the pending `due_at` and a
/// paused status (config reloads on every boot must not shift or un-pause schedules); a changed cadence
/// reschedules from now.
pub fn upsert_in_tx(
    tx: &WriteTx<'_>,
    spec: &TimerSpec,
    clock: &TimerClock,
) -> Result<TsMs, TimerError> {
    let now = tx.now();
    let (cron, every, due) = match &spec.cadence {
        Cadence::Once => (
            None,
            None,
            spec.first_due.ok_or(TimerError::OnceWithoutDue)?,
        ),
        Cadence::Every(d) => {
            let ms = every_ms(*d)?;
            (None, Some(ms), spec.first_due.unwrap_or(now + ms))
        }
        Cadence::Cron(expr) => {
            let next = next_cron(expr, now, &clock.tz)?;
            (
                Some(expr.trim().to_owned()),
                None,
                spec.first_due.unwrap_or(next),
            )
        }
    };
    tx.prepare_cached(
        "INSERT INTO timers(id, kind, lane, project_id, cron, every_ms, due_at, payload_json, status, created_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'active', ?9)
         ON CONFLICT(id) DO UPDATE SET
           kind = excluded.kind, lane = excluded.lane, project_id = excluded.project_id,
           payload_json = excluded.payload_json, created_by = excluded.created_by,
           due_at = CASE
             WHEN timers.status <> 'done' AND timers.cron IS excluded.cron AND timers.every_ms IS excluded.every_ms
                  AND (excluded.cron IS NOT NULL OR excluded.every_ms IS NOT NULL)
             THEN timers.due_at ELSE excluded.due_at END,
           status = CASE WHEN timers.status = 'paused' THEN 'paused' ELSE 'active' END,
           cron = excluded.cron, every_ms = excluded.every_ms",
    )?
    .execute(params![
        spec.id,
        crate::lane::wire_str(&spec.kind),
        spec.lane.as_ref().map(|l| l.0.as_str()),
        spec.project_id.as_ref().map(|p| p.0.as_str()),
        cron,
        every,
        due,
        serde_json::to_string(&spec.payload)?,
        spec.created_by,
    ])?;
    Ok(tx
        .prepare_cached("SELECT due_at FROM timers WHERE id = ?1")?
        .query_row([&spec.id], |r| r.get(0))?)
}

/// Pauses a timer. `false` if unknown or already done.
pub fn pause_in_tx(tx: &WriteTx<'_>, id: &str) -> Result<bool, TimerError> {
    Ok(tx
        .prepare_cached("UPDATE timers SET status = 'paused' WHERE id = ?1 AND status = 'active'")?
        .execute([id])?
        == 1)
}

/// Resumes a paused timer from now on: periods that passed while paused are skipped, not caught up.
pub fn resume_in_tx(tx: &WriteTx<'_>, id: &str, clock: &TimerClock) -> Result<bool, TimerError> {
    let row: Option<(Option<String>, Option<i64>, i64)> = tx
        .prepare_cached(
            "SELECT cron, every_ms, due_at FROM timers WHERE id = ?1 AND status = 'paused'",
        )?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((cron, every, due)) = row else {
        return Ok(false);
    };
    let now = tx.now();
    let due = if due > now {
        due
    } else if let Some(expr) = cron {
        next_cron(&expr, now, &clock.tz)?
    } else if let Some(ms) = every {
        phase_next(due, ms, now)
    } else {
        // A paused once-timer whose time passed fires now (it was asked for, not periodic).
        now
    };
    tx.prepare_cached("UPDATE timers SET status = 'active', due_at = ?2 WHERE id = ?1")?
        .execute(params![id, due])?;
    Ok(true)
}

/// Removes a timer definition.
pub fn cancel_in_tx(tx: &WriteTx<'_>, id: &str) -> Result<bool, TimerError> {
    Ok(tx
        .prepare_cached("DELETE FROM timers WHERE id = ?1")?
        .execute([id])?
        == 1)
}

/// First `due + k·every` strictly after `now` (k ≥ 1).
fn phase_next(due: TsMs, every: i64, now: TsMs) -> TsMs {
    if now < due {
        return due + every;
    }
    let k = (now - due) / every + 1;
    due + k * every
}

/// A fire, as handlers and lane inputs see it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fired {
    pub id: String,
    pub kind: TimerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<LaneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    pub due_at: TsMs,
    pub fired_at: TsMs,
    /// Fired later than `late_after`: a catch-up (alert on it).
    pub catchup: bool,
    /// Occurrences skipped while late (fired once instead).
    pub missed: u32,
    pub payload: serde_json::Value,
}

/// Handles fires of non-lane timers of one kind. Runs inside the firing transaction: keep it to SQL
/// (enqueue work, flip state) and return quickly; an `Err` rolls back only this timer's fire.
pub trait TimerHandler: Send + Sync + 'static {
    fn fire(&self, tx: &WriteTx<'_>, timer: &Fired) -> Result<(), StoreError>;
}

pub type Handlers = HashMap<TimerKind, Arc<dyn TimerHandler>>;

/// Outcome of one firing pass.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FireOutcome {
    pub fired: Vec<Fired>,
    /// Earliest `due_at` still pending.
    pub next_due: Option<TsMs>,
}

/// Most timers fired per transaction; the loop comes straight back for the rest.
const FIRE_BATCH: usize = 64;

/// Fires every due timer at `now` in the caller's transaction.
pub fn fire_due(
    tx: &WriteTx<'_>,
    now: TsMs,
    clock: &TimerClock,
    handlers: &Handlers,
) -> Result<FireOutcome, TimerError> {
    type Row = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
        i64,
        String,
    );
    let due: Vec<Row> = tx
        .prepare_cached(
            "SELECT id, kind, lane, project_id, cron, every_ms, due_at, payload_json FROM timers
             WHERE status = 'active' AND due_at <= ?1 ORDER BY due_at, id LIMIT ?2",
        )?
        .query_map(params![now, FIRE_BATCH as i64], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })?
        .collect::<Result<_, _>>()?;

    let late_ms = i64::try_from(clock.late_after.as_millis()).unwrap_or(i64::MAX);
    let mut out = FireOutcome::default();
    for (id, kind, lane, project, cron, every, due_at, payload) in due {
        let Some(kind) = crate::lane::wire_parse::<TimerKind>(&kind) else {
            tracing::warn!(timer = id, kind, "unknown timer kind; pausing it");
            tx.execute("UPDATE timers SET status = 'paused' WHERE id = ?1", [&id])?;
            continue;
        };
        // Where it goes next, and how many periods were skipped on the way.
        let (next, missed) = match (&cron, every) {
            (Some(expr), _) => match next_cron(expr, now, &clock.tz) {
                Ok(next) => (Some(next), count_cron_missed(expr, due_at, now, &clock.tz)),
                Err(e) => {
                    tracing::warn!(timer = id, error = %e, "cron no longer evaluates; finishing timer");
                    (None, 0)
                }
            },
            (None, Some(ms)) if ms > 0 => {
                let next = phase_next(due_at, ms, now);
                (
                    Some(next),
                    u32::try_from((now - due_at) / ms).unwrap_or(u32::MAX),
                )
            }
            _ => (None, 0),
        };
        let fired = Fired {
            id: id.clone(),
            kind,
            lane: lane.map(LaneId),
            project_id: project.map(ProjectId),
            due_at,
            fired_at: now,
            catchup: now - due_at > late_ms,
            missed,
            payload: serde_json::from_str(&payload).unwrap_or(serde_json::Value::Null),
        };
        let delivered = deliver(tx, &fired, handlers);
        let result = match (&delivered, fired.catchup) {
            (Ok(true), true) => "catchup",
            (Ok(true), false) => "ok",
            (Ok(false), _) | (Err(_), _) => "skipped",
        };
        if let Err(e) = &delivered {
            tracing::warn!(timer = fired.id, error = %e, "timer fire failed; advancing anyway");
        }
        match next {
            Some(next) => tx
                .prepare_cached(
                    "UPDATE timers SET due_at = ?2, last_fired_at = ?3, last_result = ?4 WHERE id = ?1",
                )?
                .execute(params![id, next, now, result])?,
            None => tx
                .prepare_cached(
                    "UPDATE timers SET status = 'done', last_fired_at = ?2, last_result = ?3 WHERE id = ?1",
                )?
                .execute(params![id, now, result])?,
        };
        if delivered.is_ok_and(|d| d) {
            out.fired.push(fired);
        }
    }
    out.next_due = tx
        .prepare_cached("SELECT MIN(due_at) FROM timers WHERE status = 'active'")?
        .query_row([], |r| r.get(0))?;
    Ok(out)
}

/// Cron occurrences in `(due_at, now]` (each one skipped by firing once), capped.
fn count_cron_missed(expr: &str, due_at: TsMs, now: TsMs, tz: &TimeZone) -> u32 {
    let mut n = 0u32;
    let mut t = due_at;
    while n < 10_000 {
        match next_cron(expr, t, tz) {
            Ok(next) if next <= now => {
                n += 1;
                t = next;
            }
            _ => break,
        }
    }
    n
}

/// Delivers one fire behind a savepoint. `Ok(false)` = nobody to deliver to (unknown lane, no handler).
fn deliver(tx: &WriteTx<'_>, fired: &Fired, handlers: &Handlers) -> Result<bool, TimerError> {
    tx.execute_batch("SAVEPOINT timer_fire")?;
    let result = deliver_inner(tx, fired, handlers);
    match &result {
        Ok(_) => tx.execute_batch("RELEASE timer_fire")?,
        Err(_) => tx.execute_batch("ROLLBACK TO timer_fire; RELEASE timer_fire")?,
    }
    result
}

fn deliver_inner(tx: &WriteTx<'_>, fired: &Fired, handlers: &Handlers) -> Result<bool, TimerError> {
    if let Some(lane) = &fired.lane {
        let text = fired
            .payload
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        let label = fired
            .payload
            .get("label")
            .and_then(|v| v.as_str())
            .unwrap_or(&fired.id)
            .to_owned();
        let ev = LaneEvent {
            lane: lane.clone(),
            kind: if fired.kind == TimerKind::Patrol {
                InputKind::Patrol
            } else {
                InputKind::Timer
            },
            source: "timer".into(),
            source_msg_id: format!("{}:{}", fired.id, fired.due_at),
            origin: Origin {
                kind: OriginKind::Job,
                label,
            },
            device: None,
            payload: InputPayload {
                text,
                data: serde_json::to_value(fired)?,
                ..InputPayload::default()
            },
            not_before: None,
        };
        return match post_in_tx(tx, &ev) {
            Ok(_) => Ok(true),
            Err(LaneError::UnknownLane(l)) => {
                tracing::warn!(timer = fired.id, lane = %l, "timer lane is gone; skipping fire");
                Ok(false)
            }
            Err(e) => Err(e.into()),
        };
    }
    match handlers.get(&fired.kind) {
        Some(h) => {
            h.fire(tx, fired)?;
            Ok(true)
        }
        None => {
            tracing::warn!(timer = fired.id, kind = ?fired.kind, "no handler for timer kind; skipping fire");
            Ok(false)
        }
    }
}

/// Async scheduler over [`fire_due`]. Cheap to clone.
#[derive(Clone)]
pub struct Timers {
    store: Store,
    clock: Arc<TimerClock>,
    wake: Arc<Notify>,
}

impl std::fmt::Debug for Timers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Timers").finish_non_exhaustive()
    }
}

/// Longest sleep between passes even with nothing due (covers wall-clock jumps).
const MAX_SLEEP: Duration = Duration::from_secs(60);

impl Timers {
    pub fn new(store: Store, clock: TimerClock) -> Self {
        Self {
            store,
            clock: Arc::new(clock),
            wake: Arc::new(Notify::new()),
        }
    }

    pub fn clock(&self) -> &TimerClock {
        &self.clock
    }

    pub async fn upsert(&self, spec: TimerSpec) -> Result<TsMs, TimerError> {
        let clock = self.clock.clone();
        let due = self
            .store
            .write(move |tx| upsert_in_tx(tx, &spec, &clock))
            .await?;
        self.wake.notify_one();
        Ok(due)
    }

    pub async fn pause(&self, id: String) -> Result<bool, TimerError> {
        self.store.write(move |tx| pause_in_tx(tx, &id)).await
    }

    pub async fn resume(&self, id: String) -> Result<bool, TimerError> {
        let clock = self.clock.clone();
        let ok = self
            .store
            .write(move |tx| resume_in_tx(tx, &id, &clock))
            .await?;
        self.wake.notify_one();
        Ok(ok)
    }

    pub async fn cancel(&self, id: String) -> Result<bool, TimerError> {
        self.store.write(move |tx| cancel_in_tx(tx, &id)).await
    }

    /// Re-check now (a definition was written through `upsert_in_tx` elsewhere).
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Runs the firing loop until the store closes.
    pub fn spawn(&self, handlers: Handlers) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        let handlers = Arc::new(handlers);
        tokio::spawn(async move {
            loop {
                let clock = this.clock.clone();
                let h = handlers.clone();
                let pass = this
                    .store
                    .write(move |tx| fire_due(tx, now_ms(), &clock, &h))
                    .await;
                let sleep = match pass {
                    Ok(out) if out.fired.len() >= FIRE_BATCH => Duration::ZERO,
                    Ok(out) => out
                        .next_due
                        .map(|t| Duration::from_millis((t - now_ms()).max(0) as u64))
                        .unwrap_or(MAX_SLEEP)
                        .min(MAX_SLEEP),
                    Err(TimerError::Lane(LaneError::Store(StoreError::Closed))) => return,
                    Err(e) => {
                        tracing::warn!(error = %e, "timer pass failed; retrying");
                        Duration::from_secs(1)
                    }
                };
                tokio::select! {
                    _ = tokio::time::sleep(sleep) => {}
                    _ = this.wake.notified() => {}
                }
            }
        })
    }
}

#[cfg(test)]
mod tests;
