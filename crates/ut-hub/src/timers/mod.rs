//! Table-driven timers (schema.md `timers`; §底4.1: the hub is the only scheduler).
//!
//! Definitions live in `jobs.yaml` / `ut-project.yaml` and are upserted here at load; this table only
//! holds run state. A timer fires inside one write transaction that both delivers it and moves `due_at`
//! on, so a fire is never lost or doubled across crashes:
//! - lane timers post an input with `source_msg_id = <timer_id>:<due_at>:<schedule>` (deduped even if
//!   re-fired; see [`dedupe_key`] for why the schedule is in it);
//! - other kinds (probe, outbox retry, release …) call a [`TimerHandler`] registered for the kind, in the
//!   same transaction (behind a savepoint, so one failing handler does not block the rest).
//!
//! Missed fires (hub down, laptop asleep) are caught up once, not once per missed period, and marked
//! `catchup` with the number of skipped occurrences, so "the daily reading arrives; a missed one is re-run
//! and flagged" (12 §6 acceptance 6) holds without a burst of stale runs.
//!
//! Failed deliveries (a handler error, a lane that no longer exists, no handler for the kind): a once-timer stays active and retries with backoff ([`MAX_FAILURES`] tries, then
//! `gave_up` and a [`TimerAlert`]); a periodic one moves on (its next period is the retry) and alerts after
//! [`MAX_FAILURES`] failures in a row. If the wall clock steps back after a fire, periodic dues left more
//! than a period ahead are pulled back, so a brief forward jump does not silence a timer.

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
    /// Project-level recurring automation script.
    Automation,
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
    /// `UT_TZ` (IANA name) if set and valid, else the system zone (with a warning: a server's system zone
    /// is often UTC, which would move every "09:00" job). The zone in effect is logged when the scheduler
    /// starts ([`Timers::spawn`]).
    pub fn from_env() -> Self {
        Self::from_env_or(None)
    }

    /// `UT_TZ`, else `configured` (`hub.yaml` `tz`), else the system zone. Never a silent UTC: an
    /// unusable name falls back to the system zone with a warning, and the zone in effect is logged.
    pub fn from_env_or(configured: Option<&str>) -> Self {
        let pick = |what: &str, name: &str| match TimeZone::get(name.trim()) {
            Ok(tz) => Some(tz),
            Err(e) => {
                tracing::warn!(tz = name, error = %e, "{what} is not a usable time zone; ignored");
                None
            }
        };
        let env = std::env::var("UT_TZ").ok().filter(|n| !n.trim().is_empty());
        let tz = env
            .as_deref()
            .and_then(|n| pick("UT_TZ", n))
            .or_else(|| {
                configured
                    .filter(|n| !n.trim().is_empty())
                    .and_then(|n| pick("hub.yaml tz", n))
            })
            .unwrap_or_else(|| {
                static WARNED_NO_TZ: std::sync::Once = std::sync::Once::new();
                WARNED_NO_TZ.call_once(|| {
                    tracing::warn!(
                        "neither UT_TZ nor hub.yaml tz set; cron timers use the system zone"
                    );
                });
                TimeZone::system()
            });
        Self {
            tz,
            ..Self::default()
        }
    }

    /// IANA name of the zone, or `"<fixed offset>"` style text when it has none.
    pub fn zone_name(&self) -> String {
        self.tz
            .iana_name()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{:?}", self.tz))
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
    /// Nobody takes the fire: its lane is gone or no handler is registered for its kind. Counts as a
    /// failed delivery (retried, then `gave_up` + alert), never as a silent finish.
    #[error("timer {id}: {why}")]
    Undeliverable { id: String, why: String },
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
    next_of(&parse_cron(expr)?, after_ms, tz).ok_or_else(|| TimerError::NoNext(expr.to_owned()))
}

/// [`next_cron`] for an already parsed expression (parsing is the expensive part).
fn next_of(cron: &Cron, after_ms: TsMs, tz: &TimeZone) -> Option<TsMs> {
    let start = Timestamp::from_millisecond(after_ms)
        .ok()?
        .to_zoned_datetime(tz.clone());
    let next = cron.find_next_occurrence(&start, false).ok()?;
    Some(next.timestamp().as_millisecond())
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
/// reschedules from now. A once-timer re-upserted with the same time keeps its state: if it already
/// fired (`done`) it does not fire again.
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
    let periodic = cron.is_some() || every.is_some();
    // (cron, every_ms, due_at, status, failures)
    type Row = (Option<String>, Option<i64>, i64, String, i64);
    let old: Option<Row> = tx
        .prepare_cached(
            "SELECT cron, every_ms, due_at, status, failures FROM timers WHERE id = ?1",
        )?
        .query_row([&spec.id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()?;
    // (due_at, status, keep failure/retry state)
    let (due, status, keep) = match old {
        None => (due, "active".to_owned(), false),
        Some((old_cron, old_every, old_due, old_status, failures)) => {
            let same = old_cron == cron && old_every == every;
            // Periodic: same cadence keeps its pending due (a finished cron restarts). Once: same time
            // keeps its state, `done` included.
            let keep = if periodic {
                old_status != "done"
            } else {
                old_due == due
            };
            // A cron's pending due computed in another zone (the hub first ran without `UT_TZ` / `tz`)
            // must not stay locked in: a future due that is not the cadence's next time in the current
            // zone is recomputed. An overdue one still fires (catch-up), one in retry keeps its state.
            let stale_zone = cron.is_some()
                && spec.first_due.is_none()
                && old_due > now
                && old_due != due
                && failures == 0;
            if same && keep && stale_zone {
                (due, old_status, false)
            } else if same && keep {
                (old_due, old_status, true)
            } else if old_status == "paused" {
                (due, old_status, false)
            } else {
                (due, "active".to_owned(), false)
            }
        }
    };
    tx.prepare_cached(
        "INSERT INTO timers(id, kind, lane, project_id, cron, every_ms, due_at, payload_json, status, created_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(id) DO UPDATE SET
           kind = excluded.kind, lane = excluded.lane, project_id = excluded.project_id,
           cron = excluded.cron, every_ms = excluded.every_ms, due_at = excluded.due_at,
           payload_json = excluded.payload_json, status = excluded.status, created_by = excluded.created_by,
           failures = CASE WHEN ?11 THEN failures ELSE 0 END,
           retry_at = CASE WHEN ?11 THEN retry_at ELSE NULL END",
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
        status,
        spec.created_by,
        keep,
    ])?;
    Ok(due)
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
    tx.prepare_cached(
        "UPDATE timers SET status = 'active', due_at = ?2, retry_at = NULL, failures = 0 WHERE id = ?1",
    )?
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

/// Handles fires of timers of one kind. Runs inside the firing transaction: keep it to SQL
/// (enqueue work, flip state) and return quickly; an `Err` rolls back only this timer's fire.
///
/// By default a handler only runs when the timer has no explicit `lane`; override
/// [`TimerHandler::handles_lane`] to return `true` when the handler owns delivery for lane-bound
/// timers of that kind as well (e.g. companion schedules and push-gated follow-ups).
pub trait TimerHandler: Send + Sync + 'static {
    fn handles_lane(&self) -> bool {
        false
    }
    fn fire(&self, tx: &WriteTx<'_>, timer: &Fired) -> Result<(), StoreError>;
}

pub type Handlers = HashMap<TimerKind, Arc<dyn TimerHandler>>;

/// A timer that keeps failing to deliver. Alert the owner on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimerAlert {
    pub id: String,
    /// Failures in a row.
    pub failures: u32,
    /// A once-timer that stopped retrying (`done`, `last_result = gave_up`).
    pub gave_up: bool,
}

/// Outcome of one firing pass.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FireOutcome {
    pub fired: Vec<Fired>,
    /// Earliest `due_at` (or retry time) still pending.
    pub next_due: Option<TsMs>,
    pub alerts: Vec<TimerAlert>,
}

/// Most timers fired per transaction; the loop comes straight back for the rest.
const FIRE_BATCH: usize = 64;

/// Missed occurrences are counted up to here (`Fired.missed` saturates). Enough to tell "a few" from
/// "weeks", cheap enough to stay inside the write transaction.
pub const MISSED_CAP: u32 = 256;

/// ※ Delivery tries before a once-timer gives up (and failures in a row before a periodic one alerts).
pub const MAX_FAILURES: u32 = 5;

/// Backoff before retry `n` (1-based) of a once-timer: 30 s, doubling, at most an hour.
fn retry_backoff(n: u32) -> i64 {
    (30_000i64 << n.saturating_sub(1).min(7)).min(3_600_000)
}

/// After the clock stepped back past a fire (`last_fired_at > now`), pulls periodic dues that sit more
/// than a period ahead back to the first occurrence after now.
fn realign_after_clock_step(
    tx: &WriteTx<'_>,
    now: TsMs,
    clock: &TimerClock,
) -> Result<(), TimerError> {
    let rows: Vec<(String, Option<String>, Option<i64>, i64)> = tx
        .prepare_cached(
            "SELECT id, cron, every_ms, due_at FROM timers
             WHERE status = 'active' AND last_fired_at > ?1 AND due_at > ?1
               AND (cron IS NOT NULL OR every_ms IS NOT NULL)",
        )?
        .query_map([now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (id, cron, every, due) in rows {
        let fixed = match (cron, every) {
            (Some(expr), _) => parse_cron(&expr)
                .ok()
                .and_then(|c| next_of(&c, now, &clock.tz))
                .filter(|next| due > *next),
            (None, Some(ms)) if ms > 0 && due > now + ms => Some(due - ((due - now - 1) / ms) * ms),
            _ => None,
        };
        if let Some(fixed) = fixed {
            tracing::warn!(
                timer = id,
                from = due,
                to = fixed,
                "clock stepped back; rescheduling timer"
            );
            tx.prepare_cached("UPDATE timers SET due_at = ?2 WHERE id = ?1")?
                .execute(params![id, fixed])?;
        }
    }
    Ok(())
}

/// Fires every due timer at `now` in the caller's transaction.
pub fn fire_due(
    tx: &WriteTx<'_>,
    now: TsMs,
    clock: &TimerClock,
    handlers: &Handlers,
) -> Result<FireOutcome, TimerError> {
    realign_after_clock_step(tx, now, clock)?;
    type Row = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
        i64,
        String,
        u32,
    );
    let due: Vec<Row> = tx
        .prepare_cached(
            "SELECT id, kind, lane, project_id, cron, every_ms, due_at, payload_json, failures FROM timers
             WHERE status = 'active' AND COALESCE(retry_at, due_at) <= ?1
             ORDER BY COALESCE(retry_at, due_at), id LIMIT ?2",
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
                r.get(8)?,
            ))
        })?
        .collect::<Result<_, _>>()?;

    let late_ms = i64::try_from(clock.late_after.as_millis()).unwrap_or(i64::MAX);
    let mut out = FireOutcome::default();
    for (id, kind, lane, project, cron, every, due_at, payload, failures) in due {
        let Some(kind) = crate::lane::wire_parse::<TimerKind>(&kind) else {
            tracing::warn!(timer = id, kind, "unknown timer kind; pausing it");
            tx.execute("UPDATE timers SET status = 'paused' WHERE id = ?1", [&id])?;
            continue;
        };
        let periodic = cron.is_some() || every.is_some();
        // Where it goes next, and how many periods were skipped on the way.
        let (next, missed) = match (&cron, every) {
            (Some(expr), _) => match parse_cron(expr)
                .ok()
                .and_then(|c| next_of(&c, now, &clock.tz).map(|n| (c, n)))
            {
                Some((c, next)) => (Some(next), count_cron_missed(&c, due_at, now, &clock.tz)),
                None => {
                    tracing::warn!(
                        timer = id,
                        cron = expr,
                        "cron no longer evaluates; finishing timer"
                    );
                    (None, 0)
                }
            },
            (None, Some(ms)) if ms > 0 => {
                let next = phase_next(due_at, ms, now);
                (
                    Some(next),
                    u32::try_from((now - due_at) / ms)
                        .unwrap_or(u32::MAX)
                        .min(MISSED_CAP),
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
        let key = dedupe_key(&fired, cron.as_deref(), every);
        match deliver(tx, &fired, &key, handlers) {
            Ok(()) => {
                let result = if fired.catchup { "catchup" } else { "ok" };
                settle(tx, &id, next, now, result, 0)?;
                out.fired.push(fired);
            }
            Err(e) => {
                let failures = failures.saturating_add(1);
                if periodic || failures >= MAX_FAILURES {
                    // Periodic: the next period is the retry. Once: out of tries.
                    let result = if periodic { "skipped" } else { "gave_up" };
                    tracing::warn!(timer = fired.id, failures, error = %e, result, "timer fire failed");
                    settle(tx, &id, next, now, result, failures)?;
                    if !periodic || failures % MAX_FAILURES == 0 {
                        tracing::error!(
                            timer = fired.id,
                            failures,
                            gave_up = !periodic,
                            "timer keeps failing"
                        );
                        out.alerts.push(TimerAlert {
                            id,
                            failures,
                            gave_up: !periodic,
                        });
                    }
                } else {
                    let at = now + retry_backoff(failures);
                    tracing::warn!(timer = fired.id, failures, retry_at = at, error = %e, "timer fire failed; retrying");
                    tx.prepare_cached(
                        "UPDATE timers SET retry_at = ?2, failures = ?3, last_fired_at = ?4,
                                           last_result = 'retrying' WHERE id = ?1",
                    )?
                    .execute(params![id, at, failures, now])?;
                }
            }
        }
    }
    out.next_due = tx
        .prepare_cached(
            "SELECT MIN(COALESCE(retry_at, due_at)) FROM timers WHERE status = 'active'",
        )?
        .query_row([], |r| r.get(0))?;
    Ok(out)
}

/// Moves a fired timer on: to `next`, or `done` when there is none.
fn settle(
    tx: &WriteTx<'_>,
    id: &str,
    next: Option<TsMs>,
    now: TsMs,
    result: &str,
    failures: u32,
) -> Result<(), TimerError> {
    match next {
        Some(next) => tx
            .prepare_cached(
                "UPDATE timers SET due_at = ?2, last_fired_at = ?3, last_result = ?4, failures = ?5,
                                   retry_at = NULL WHERE id = ?1",
            )?
            .execute(params![id, next, now, result, failures])?,
        None => tx
            .prepare_cached(
                "UPDATE timers SET status = 'done', last_fired_at = ?2, last_result = ?3, failures = ?4,
                                   retry_at = NULL WHERE id = ?1",
            )?
            .execute(params![id, now, result, failures])?,
    };
    Ok(())
}

/// Cron occurrences in `(due_at, now]` (each one skipped by firing once), up to [`MISSED_CAP`].
fn count_cron_missed(cron: &Cron, due_at: TsMs, now: TsMs, tz: &TimeZone) -> u32 {
    let mut n = 0u32;
    let mut t = due_at;
    while n < MISSED_CAP {
        match next_of(cron, t, tz) {
            Some(next) if next <= now => {
                n += 1;
                t = next;
            }
            _ => break,
        }
    }
    n
}

/// Delivers one fire behind a savepoint. A fire nobody takes (lane gone, no handler) is an error like any
/// other failed delivery, so a once-timer retries and then gives up loudly instead of ending silently.
fn deliver(
    tx: &WriteTx<'_>,
    fired: &Fired,
    key: &str,
    handlers: &Handlers,
) -> Result<(), TimerError> {
    tx.execute_batch("SAVEPOINT timer_fire")?;
    let result = deliver_inner(tx, fired, key, handlers);
    match &result {
        Ok(_) => tx.execute_batch("RELEASE timer_fire")?,
        Err(_) => tx.execute_batch("ROLLBACK TO timer_fire; RELEASE timer_fire")?,
    }
    result
}

/// `source_msg_id` of a lane fire: `<timer_id>:<due_at>:<8 hex of the schedule>`.
///
/// The inbox dedupes on it and reports a replay as success, so a key shared by two different fires
/// silently drops the second. `<timer_id>:<due_at>` alone was shared: an upsert that changes the schedule
/// (periodic → once, another period) starts a new one from `first_due`, and that can be a due the old
/// schedule already delivered; the new fire was marked `ok` with no input posted. The schedule (kind, lane,
/// cadence — what an upsert reschedules on) keeps re-fires of one schedule deduped (clock stepped back
/// onto a due it already fired) and gives a changed one its own key. Changing back to an earlier schedule
/// at a due that schedule already delivered stays deduped: same job, same time, already posted.
fn dedupe_key(fired: &Fired, cron: Option<&str>, every: Option<i64>) -> String {
    let schedule = format!(
        "{}\n{}\n{}\n{}",
        crate::lane::wire_str(&fired.kind),
        fired.lane.as_ref().map_or("", |l| l.0.as_str()),
        cron.unwrap_or(""),
        every.map(|ms| ms.to_string()).unwrap_or_default()
    );
    let h = crate::config::sha256_hex(schedule.as_bytes());
    format!("{}:{}:{}", fired.id, fired.due_at, &h[..8])
}

fn deliver_inner(
    tx: &WriteTx<'_>,
    fired: &Fired,
    key: &str,
    handlers: &Handlers,
) -> Result<(), TimerError> {
    if let Some(h) = handlers.get(&fired.kind).filter(|h| h.handles_lane()) {
        return Ok(h.fire(tx, fired)?);
    }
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
            source_msg_id: key.to_owned(),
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
            Ok(_) => Ok(()),
            Err(LaneError::UnknownLane(l)) => Err(TimerError::Undeliverable {
                id: fired.id.clone(),
                why: format!("lane {l} does not exist"),
            }),
            Err(e) => Err(e.into()),
        };
    }
    match handlers.get(&fired.kind) {
        Some(h) => Ok(h.fire(tx, fired)?),
        None => Err(TimerError::Undeliverable {
            id: fired.id.clone(),
            why: format!("no handler registered for kind {:?}", fired.kind),
        }),
    }
}

/// Recomputes `due_at` for every future active cron timer using `tz` (called on live hub timezone
/// change). Already-due timers (`due_at <= now`) are left untouched so no due fire is ever skipped.
pub fn recompute_cron_dues_in_tx(
    tx: &WriteTx<'_>,
    tz: &TimeZone,
) -> Result<usize, TimerError> {
    let now = tx.now();
    let rows: Vec<(String, String)> = {
        let mut st = tx.prepare_cached(
            "SELECT id, cron FROM timers WHERE status = 'active' AND cron IS NOT NULL AND due_at > ?1",
        )?;
        st.query_map([now], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut updated = 0usize;
    for (id, expr) in rows {
        if let Ok(next) = next_cron(&expr, now, tz) {
            tx.prepare_cached("UPDATE timers SET due_at = ?2 WHERE id = ?1")?
                .execute(params![id, next])?;
            updated += 1;
        }
    }
    Ok(updated)
}

/// Async scheduler over [`fire_due`]. Cheap to clone.
#[derive(Clone)]
pub struct Timers {
    store: Store,
    clock: Arc<std::sync::RwLock<TimerClock>>,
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
            clock: Arc::new(std::sync::RwLock::new(clock)),
            wake: Arc::new(Notify::new()),
        }
    }

    pub fn clock(&self) -> TimerClock {
        self.clock
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Hot-updates the scheduler's timezone and wakes the firing loop immediately.
    pub fn set_tz(&self, tz: TimeZone) {
        let mut guard = self.clock.write().unwrap_or_else(|p| p.into_inner());
        guard.tz = tz;
        drop(guard);
        self.wake.notify_one();
    }

    pub async fn upsert(&self, spec: TimerSpec) -> Result<TsMs, TimerError> {
        let clock = self.clock();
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
        let clock = self.clock();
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

    /// Runs the firing loop until the store closes. Alerts are only logged; see [`Timers::spawn_with_alerts`].
    pub fn spawn(&self, handlers: Handlers) -> tokio::task::JoinHandle<()> {
        self.spawn_with_alerts(handlers, |_| {})
    }

    /// [`Timers::spawn`], handing every [`TimerAlert`] to `alerts` (wire it to the owner's notifications);
    /// they are also logged at `error`. A full batch leaves `next_due <= now`, so the loop comes straight
    /// back for the rest.
    pub fn spawn_with_alerts(
        &self,
        handlers: Handlers,
        alerts: impl Fn(TimerAlert) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        let handlers = Arc::new(handlers);
        tracing::info!(tz = %self.clock().zone_name(), "timers started");
        tokio::spawn(async move {
            loop {
                let clock = this.clock();
                let h = handlers.clone();
                let pass = this
                    .store
                    .write(move |tx| fire_due(tx, now_ms(), &clock, &h))
                    .await;
                if let Ok(out) = &pass {
                    for a in &out.alerts {
                        alerts(a.clone());
                    }
                }
                let sleep = match pass {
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

#[cfg(test)]
mod proptests;
