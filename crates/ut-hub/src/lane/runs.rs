//! Hub half of `TaskLifecycle` (12 §7.3; seat-state-machine.md S2, S4).
//!
//! - `attempt` is the lane's session generation (`lane_sessions`): it only grows, one per opened session.
//! - Every node report carries a [`Fence`]. It is accepted only for the lane's current attempt, the run's
//!   own attempt, an active run, and on seat lanes the current seat epoch. Anything else is dropped and
//!   changes nothing (the caller logs it).
//! - Event `seq` is deduped per run and attempt through `runs.last_event_seq`.

use rusqlite::{Connection, OptionalExtension, params};
use ut_protocol::api::policy::is_seat_lane;
use ut_protocol::api::types::{
    AgentSlot, AgentSpec, Attempt, DeviceId, Epoch, InputId, RunId, TsMs,
};
use ut_protocol::api::views::{RunStatus, ThreadKind};
use ut_protocol::node::{Fence, HeadState, SnapshotRef};

use ut_protocol::api::views::EntityKind;

use super::{LaneError, wire_parse, wire_str};
use crate::store::{ChangeOp, WriteTx};

/// Why a fenced report was dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaleWhy {
    UnknownRun,
    /// The run belongs to another lane than the fence says.
    LaneMismatch,
    /// The lane has moved on to a newer session (or the run was re-attempted).
    OldAttempt {
        current: Attempt,
    },
    /// The run already ended (done, failed, stopped, fenced …).
    RunEnded(RunStatus),
    /// Seat lane written with an epoch that is not the current one.
    OldEpoch {
        current: Option<Epoch>,
    },
}

/// Verdict on one node event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Accept {
    /// New; apply it.
    Fresh,
    /// `seq` already seen for this run and attempt.
    Duplicate,
    /// Past a gap: `expected` (`last + 1`) never arrived. Not applied; the node re-sends from the
    /// cursor (`HeartbeatAck.runs`), so the hub never moves its cursor over a lost event.
    Gap {
        expected: u64,
    },
    Stale(StaleWhy),
}

struct RunRow {
    lane: String,
    attempt: Attempt,
    epoch: Option<Epoch>,
    status: RunStatus,
    last_event_seq: u64,
}

fn run_row(conn: &Connection, run: &RunId) -> rusqlite::Result<Option<RunRow>> {
    conn.prepare_cached(
        "SELECT lane, attempt, epoch, status, last_event_seq FROM runs WHERE id = ?1",
    )?
    .query_row([&run.0], |r| {
        Ok(RunRow {
            lane: r.get(0)?,
            attempt: r.get(1)?,
            epoch: r.get::<_, Option<i64>>(2)?.map(|e| e as Epoch),
            status: wire_parse(&r.get::<_, String>(3)?).unwrap_or(RunStatus::Failed),
            last_event_seq: r.get::<_, i64>(4)? as u64,
        })
    })
    .optional()
}

/// The lane's current session generation; 0 before any session opened.
pub(crate) fn current_attempt(conn: &Connection, lane: &str) -> rusqlite::Result<Attempt> {
    conn.prepare_cached("SELECT COALESCE(MAX(attempt), 0) FROM lane_sessions WHERE lane = ?1")?
        .query_row([lane], |r| r.get(0))
}

/// Current seat epoch; `None` until the seat row exists.
pub(crate) fn seat_epoch(conn: &Connection) -> rusqlite::Result<Option<Epoch>> {
    conn.prepare_cached("SELECT epoch FROM seat WHERE role = 'main'")?
        .query_row([], |r| r.get::<_, i64>(0))
        .optional()
        .map(|e| e.map(|v| v as Epoch))
}

pub(crate) fn lane_is_seat(conn: &Connection, lane: &str) -> rusqlite::Result<bool> {
    let row: Option<(String, String)> = conn
        .prepare_cached("SELECT kind, role FROM lanes WHERE id = ?1")?
        .query_row([lane], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    Ok(row.is_some_and(
        |(kind, role)| match (wire_parse::<ThreadKind>(&kind), wire_parse(&role)) {
            (Some(k), Some(r)) => is_seat_lane(k, r),
            _ => false,
        },
    ))
}

fn active(status: RunStatus) -> bool {
    matches!(status, RunStatus::Starting | RunStatus::Running)
}

/// Checks a fence without writing. `Ok(Ok(last_event_seq))` when current.
pub fn check_fence(conn: &Connection, fence: &Fence) -> Result<Result<u64, StaleWhy>, LaneError> {
    let Some(run) = run_row(conn, &fence.run)? else {
        return Ok(Err(StaleWhy::UnknownRun));
    };
    if run.lane != fence.lane.0 {
        return Ok(Err(StaleWhy::LaneMismatch));
    }
    let current = current_attempt(conn, &run.lane)?;
    if fence.attempt != current || run.attempt != current {
        return Ok(Err(StaleWhy::OldAttempt { current }));
    }
    if !active(run.status) {
        return Ok(Err(StaleWhy::RunEnded(run.status)));
    }
    // Only seat lanes carry an epoch (policy::is_seat_lane); task lanes follow their attempt alone.
    if lane_is_seat(conn, &run.lane)? {
        let seat = seat_epoch(conn)?;
        if fence.epoch.is_none() || fence.epoch != seat || run.epoch != seat {
            return Ok(Err(StaleWhy::OldEpoch { current: seat }));
        }
    }
    Ok(Ok(run.last_event_seq))
}

/// Accepts (or drops) one node event. A fresh event advances `last_event_seq` and moves a `starting`
/// run to `running`; the caller applies the event in the same transaction.
pub fn accept_event(tx: &WriteTx<'_>, fence: &Fence, seq: u64) -> Result<Accept, LaneError> {
    let last = match check_fence(tx, fence)? {
        Ok(last) => last,
        Err(why) => return Ok(Accept::Stale(why)),
    };
    if seq <= last {
        return Ok(Accept::Duplicate);
    }
    if seq > last + 1 {
        return Ok(Accept::Gap { expected: last + 1 });
    }
    // Two statements: `cl_runs_u` fires on `UPDATE OF status` even when the value is unchanged, so status
    // is only written on the one real transition (else every node event would emit a `run` change).
    tx.prepare_cached("UPDATE runs SET last_event_seq = ?2 WHERE id = ?1")?
        .execute(params![fence.run.0, seq as i64])?;
    tx.prepare_cached("UPDATE runs SET status = 'running' WHERE id = ?1 AND status = 'starting'")?
        .execute([&fence.run.0])?;
    Ok(Accept::Fresh)
}

/// Opens a new agent session for an active run: the lane's attempt goes up by one, the previous open
/// session closes with `close_reason`, and the run moves to the new attempt (its event `seq` restarts).
/// Returns the new attempt, which goes into the run's `Fence`.
pub fn open_session(
    tx: &WriteTx<'_>,
    run: &RunId,
    node: &DeviceId,
    agent: &AgentSpec,
    slot: AgentSlot,
    close_reason: &str,
) -> Result<Attempt, LaneError> {
    let Some(row) = run_row(tx, run)? else {
        return Err(LaneError::UnknownRun(run.clone()));
    };
    if !active(row.status) {
        return Err(LaneError::RunNotActive(run.clone()));
    }
    let next = current_attempt(tx, &row.lane)? + 1;
    tx.prepare_cached(
        "UPDATE lane_sessions SET closed_at = ?2, close_reason = ?3 WHERE lane = ?1 AND closed_at IS NULL",
    )?
    .execute(params![row.lane, tx.now(), close_reason])?;
    let agent_json = serde_json::to_string(agent)?;
    tx.prepare_cached(
        "INSERT INTO lane_sessions(lane, attempt, epoch, node_id, agent_json, slot, opened_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        row.lane,
        next,
        row.epoch.map(|e| e as i64),
        node.0,
        agent_json,
        wire_str(&slot),
        tx.now(),
    ])?;
    tx.prepare_cached(
        "UPDATE runs SET attempt = ?2, node_id = ?3, agent_json = ?4, last_event_seq = 0 WHERE id = ?1",
    )?
    .execute(params![run.0, next, node.0, agent_json])?;
    Ok(next)
}

/// Opens a session generation for `lane` without a run (warming, `NodeCmd::WarmSession`): like
/// [`open_session`] the attempt goes up by one and the previous open session closes, so the next run
/// claimed on the lane carries this attempt and reuses the warm session through the usual check.
pub fn open_warm_session(
    tx: &WriteTx<'_>,
    lane: &str,
    epoch: Option<Epoch>,
    node: &DeviceId,
    agent: &AgentSpec,
    slot: AgentSlot,
) -> Result<Attempt, LaneError> {
    let next = current_attempt(tx, lane)? + 1;
    tx.prepare_cached(
        "UPDATE lane_sessions SET closed_at = ?2, close_reason = ?3 WHERE lane = ?1 AND closed_at IS NULL",
    )?
    .execute(params![lane, tx.now(), "released"])?;
    tx.prepare_cached(
        "INSERT INTO lane_sessions(lane, attempt, epoch, node_id, agent_json, slot, opened_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        lane,
        next,
        epoch.map(|e| e as i64),
        node.0,
        serde_json::to_string(agent)?,
        wire_str(&slot),
        tx.now(),
    ])?;
    Ok(next)
}

/// Records the agent's session id and resolved working directory once the node reports
/// `SessionStarted` (for resuming later and native CLI escape hatch).
pub fn set_session_ref(
    tx: &WriteTx<'_>,
    fence: &Fence,
    session_ref: &str,
    resolved_cwd: Option<&str>,
) -> Result<bool, LaneError> {
    let n = tx
        .prepare_cached(
            "UPDATE lane_sessions
             SET session_ref = ?3,
                 resolved_cwd = COALESCE(?4, resolved_cwd)
             WHERE lane = ?1 AND attempt = ?2",
        )?
        .execute(params![
            fence.lane.0,
            fence.attempt,
            session_ref,
            resolved_cwd
        ])?;
    if n == 1 {
        tx.emit(EntityKind::Thread, &fence.lane.0, ChangeOp::Upsert)?;
    }
    Ok(n == 1)
}

/// Closes a session (released when idle, voided, failed …). The row stays: a later run may resume it.
pub fn close_session(
    tx: &WriteTx<'_>,
    lane: &str,
    attempt: Attempt,
    reason: &str,
) -> Result<bool, LaneError> {
    let n = tx
        .prepare_cached(
            "UPDATE lane_sessions SET closed_at = ?3, close_reason = ?4
             WHERE lane = ?1 AND attempt = ?2 AND closed_at IS NULL",
        )?
        .execute(params![lane, attempt, tx.now(), reason])?;
    let run_ids: Vec<String> = tx
        .prepare_cached("SELECT id FROM runs WHERE lane = ?1 AND attempt = ?2 AND status IN ('starting', 'running')")?
        .query_map(params![lane, attempt], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for run_id in run_ids {
        crate::outbox::invalidate_run_approvals(tx, &run_id, Some(attempt), "session_replaced")?;
    }
    Ok(n == 1)
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq)]
pub struct RunEnd {
    /// Terminal status (`done`, `failed`, `stopped`, `interrupted`, `fenced`).
    pub status: RunStatus,
    pub stop_reason: Option<String>,
    pub snapshot: Option<SnapshotRef>,
    pub head: Option<HeadState>,
    /// Put the run's inputs back in the queue instead of closing them (upstream error being retried,
    /// fenced turn to continue on the new holder). `Some(t)` = not before `t`.
    pub requeue: Option<Option<TsMs>>,
}

impl RunEnd {
    pub fn new(status: RunStatus) -> Self {
        Self {
            status,
            stop_reason: None,
            snapshot: None,
            head: None,
            requeue: None,
        }
    }
}

/// Ends a run after checking the node's fence (`TurnEnded`). Stale reports change nothing.
pub fn finish_run(
    tx: &WriteTx<'_>,
    fence: &Fence,
    end: &RunEnd,
) -> Result<Result<(), StaleWhy>, LaneError> {
    if let Err(why) = check_fence(tx, fence)? {
        return Ok(Err(why));
    }
    end_run(tx, &fence.run, end)?;
    Ok(Ok(()))
}

/// Ends a run on the hub's own authority (no fence): seat epoch change, launcher gave up, restart
/// recovery. No-op (`false`) if the run already ended.
///
/// In the same transaction the run's bridge tokens are revoked (`run_ended`, schema.md `bridge_tokens`),
/// and an `interrupted` end surfaces a `needs_you` item ([`interrupted_waiting`](super::interrupted_waiting)).
pub fn end_run(tx: &WriteTx<'_>, run: &RunId, end: &RunEnd) -> Result<bool, LaneError> {
    let status = if active(end.status) {
        RunStatus::Failed
    } else {
        end.status
    };
    let head = end.head.as_ref().map(serde_json::to_string).transpose()?;
    let n = tx
        .prepare_cached(
            "UPDATE runs SET status = ?2, stop_reason = ?3, snapshot_ref = ?4, snapshot_commit = ?5,
                             head_json = COALESCE(?6, head_json), ended_at = ?7
             WHERE id = ?1 AND status IN ('starting', 'running')",
        )?
        .execute(params![
            run.0,
            wire_str(&status),
            end.stop_reason,
            end.snapshot.as_ref().map(|s| s.git_ref.as_str()),
            end.snapshot.as_ref().map(|s| s.commit.as_str()),
            head,
            tx.now(),
        ])?;
    if n == 0 {
        return Ok(false);
    }
    let lane: String = tx
        .prepare_cached("SELECT lane FROM runs WHERE id = ?1")?
        .query_row([&run.0], |r| r.get(0))?;
    // A terminal lifecycle transition voids every unanswered card owned by this run. This is
    // deliberately centralized here so normal completion, cancellation, fencing and recovery agree.
    crate::outbox::invalidate_run_approvals(tx, &run.0, None, "run_ended")?;
    settle_inputs(tx, run, status, end.requeue)?;
    tx.prepare_cached(
        "UPDATE bridge_tokens SET revoked_at = ?2, revoke_reason = 'run_ended'
         WHERE run_id = ?1 AND revoked_at IS NULL",
    )?
    .execute(params![run.0, tx.now()])?;
    if status == RunStatus::Interrupted && end.requeue.is_none() {
        tx.emit(
            EntityKind::Waiting,
            &super::inbox::waiting_id(run),
            ChangeOp::Upsert,
        )?;
    }
    // Push the refreshed `ThreadView` so clients clear `current_run` / `Running` as soon as the turn settles.
    tx.emit(EntityKind::Thread, &lane, ChangeOp::Upsert)?;
    // Wave B: when a delegated child thread reaches a terminal/interrupted outcome without automatic
    // requeue, post a passive `TaskDone` return note to `parent_lane` (never waking a System run on
    // `console:main`, so warm personal sessions stay intact) and evaluate `OwnerTaskTerminal` push.
    if end.requeue.is_none()
        && matches!(
            status,
            RunStatus::Done | RunStatus::Failed | RunStatus::Interrupted
        )
    {
        let _ = notify_delegate_parent_run_in_tx(tx, &lane, run, status);
    }
    Ok(true)
}

fn truncate_summary(raw: &str, max_chars: usize) -> String {
    let single: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (i, ch) in single.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Posts a passive `InputKind::TaskDone` return note to a delegated thread's `parent_lane` and
/// records an `OwnerTaskTerminal` push evaluation when the child completes, fails, or interrupts.
pub(crate) fn notify_delegate_parent_run_in_tx(
    tx: &WriteTx<'_>,
    child_lane: &str,
    run: &RunId,
    status: RunStatus,
) -> Result<(), LaneError> {
    let meta: Option<(Option<String>, Option<String>, String)> = tx
        .prepare_cached("SELECT parent_lane, title, relationship FROM lanes WHERE id = ?1")?
        .query_row([child_lane], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((Some(parent_lane), title, relationship)) = meta else {
        return Ok(());
    };
    if relationship != "delegate" || parent_lane.is_empty() || parent_lane == child_lane {
        return Ok(());
    }
    let title = title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(child_lane)
        .to_owned();
    let progress_line: Option<String> = tx
        .prepare_cached(
            "SELECT done, next FROM progress WHERE lane = ?1 ORDER BY version DESC LIMIT 1",
        )?
        .query_row([child_lane], |r| {
            let done: String = r.get(0)?;
            let next: String = r.get(1)?;
            Ok(if !done.trim().is_empty() { done } else { next })
        })
        .optional()?;
    let assistant_line: Option<String> =
        if progress_line.as_deref().is_none_or(|s| s.trim().is_empty()) {
            tx.prepare_cached(
                "SELECT text FROM run_items
             WHERE run_id = ?1 AND kind = 'assistant' AND text IS NOT NULL AND trim(text) <> ''
             ORDER BY id DESC LIMIT 1",
            )?
            .query_row([&run.0], |r| r.get(0))
            .optional()?
        } else {
            None
        };
    let summary = progress_line
        .filter(|s| !s.trim().is_empty())
        .or(assistant_line)
        .map(|s| truncate_summary(&s, 200))
        .unwrap_or_default();

    let (status_key, status_zh) = match status {
        RunStatus::Done => ("done", "已完成"),
        RunStatus::Failed => ("failed", "执行失败"),
        RunStatus::Interrupted => ("interrupted", "已中断，待处理"),
        _ => return Ok(()),
    };
    let text = if summary.is_empty() {
        format!("子任务「{title}」{status_zh}")
    } else {
        format!("子任务「{title}」{status_zh}：{summary}")
    };
    let ev = super::LaneEvent {
        lane: ut_protocol::api::types::LaneId(parent_lane.clone()),
        kind: super::InputKind::TaskDone,
        source: "delegate_return".into(),
        source_msg_id: format!("delegate:{child_lane}:run:{}:{status_key}", run.0),
        origin: ut_protocol::api::types::Origin {
            kind: ut_protocol::api::types::OriginKind::System,
            label: "子任务回流".into(),
        },
        device: None,
        payload: super::InputPayload {
            text: text.clone(),
            attachments: Vec::new(),
            exclusive: false,
            passive: true,
            queue_only: false,
            data: serde_json::json!({
                "child_lane": child_lane,
                "title": title,
                "run_id": run.0,
                "status": status_key,
                "summary": summary,
            }),
        },
        not_before: None,
    };
    let posted = super::inbox::post_in_tx(tx, &ev)?;
    tx.emit(EntityKind::Thread, &parent_lane, ChangeOp::Upsert)?;
    if !posted.duplicate {
        let tz = crate::soul::owner_timezone();
        let has_fcm = crate::soul::has_active_fcm_token(tx);
        let _ = crate::soul::evaluate_and_record_push_in_tx(
            tx,
            crate::push::PushCategory::OwnerTaskTerminal,
            Some(&format!("thread:{child_lane}")),
            &format!("{title} · {status_zh}"),
            &text,
            Some(&parent_lane),
            None,
            None,
            has_fcm,
            &tz,
        );
    }
    Ok(())
}

/// Posts a passive `InputKind::Approval` notice to a delegated thread's `parent_lane` when the
/// child pauses on an approval/question/outbox card, and refreshes thread views for both lanes.
pub(crate) fn notify_delegate_parent_approval_in_tx(
    tx: &WriteTx<'_>,
    child_lane: &str,
    approval_id: &str,
    approval_title: &str,
) -> Result<(), LaneError> {
    tx.emit(EntityKind::Thread, child_lane, ChangeOp::Upsert)?;
    let meta: Option<(Option<String>, Option<String>, String)> = tx
        .prepare_cached("SELECT parent_lane, title, relationship FROM lanes WHERE id = ?1")?
        .query_row([child_lane], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((Some(parent_lane), title, relationship)) = meta else {
        return Ok(());
    };
    if relationship != "delegate" || parent_lane.is_empty() || parent_lane == child_lane {
        return Ok(());
    }
    let child_title = title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(child_lane);
    let prompt_title = truncate_summary(approval_title, 120);
    let text = format!("子任务「{child_title}」等待确认：{prompt_title}");
    let ev = super::LaneEvent {
        lane: ut_protocol::api::types::LaneId(parent_lane.clone()),
        kind: super::InputKind::Approval,
        source: "delegate_return".into(),
        source_msg_id: format!("delegate:{child_lane}:ap:{approval_id}"),
        origin: ut_protocol::api::types::Origin {
            kind: ut_protocol::api::types::OriginKind::System,
            label: "子任务等待确认".into(),
        },
        device: None,
        payload: super::InputPayload {
            text,
            attachments: Vec::new(),
            exclusive: false,
            passive: true,
            queue_only: false,
            data: serde_json::json!({
                "child_lane": child_lane,
                "title": child_title,
                "approval_id": approval_id,
                "status": "waiting",
            }),
        },
        not_before: None,
    };
    let _ = super::inbox::post_in_tx(tx, &ev)?;
    tx.emit(EntityKind::Thread, &parent_lane, ChangeOp::Upsert)?;
    Ok(())
}

/// Closes out a finished run's inputs.
///
/// Batch inputs (`interject_applied` NULL) and applied interjections (1) follow the run's outcome.
/// Interjections still in flight (0: offered, no answer yet) were never seen by the agent as far as we
/// know, so they go back to the queue for the next run rather than being lost.
fn settle_inputs(
    tx: &WriteTx<'_>,
    run: &RunId,
    status: RunStatus,
    requeue: Option<Option<TsMs>>,
) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "UPDATE inputs SET status = 'received', run_id = NULL
         WHERE run_id = ?1 AND status = 'processing' AND interject_applied = 0",
    )?
    .execute([&run.0])?;
    match requeue {
        Some(not_before) => {
            tx.prepare_cached(
                "UPDATE inputs SET status = 'received', run_id = NULL, interject_applied = NULL,
                                   not_before = ?2
                 WHERE run_id = ?1 AND status = 'processing'",
            )?
            .execute(params![run.0, not_before])?;
        }
        None => {
            let to = match status {
                RunStatus::Done | RunStatus::Stopped => "done",
                RunStatus::Interrupted => "interrupted",
                _ => "failed",
            };
            tx.prepare_cached(
                "UPDATE inputs SET status = ?2 WHERE run_id = ?1 AND status = 'processing'",
            )?
            .execute(params![run.0, to])?;
        }
    }
    Ok(())
}

/// Node's answer to an interjection (`AgentEvent::InterjectResult`). Applied → the input rides on this
/// run; not applied → it queues for the next run ("下一轮带上").
pub fn interject_result(
    tx: &WriteTx<'_>,
    fence: &Fence,
    input: &InputId,
    applied: bool,
) -> Result<Result<bool, StaleWhy>, LaneError> {
    if let Err(why) = check_fence(tx, fence)? {
        return Ok(Err(why));
    }
    let Ok(id) = input.0.parse::<i64>() else {
        return Ok(Ok(false));
    };
    let sql = if applied {
        "UPDATE inputs SET interject_applied = 1
         WHERE id = ?1 AND run_id = ?2 AND status = 'processing' AND interject_applied = 0"
    } else {
        "UPDATE inputs SET status = 'received', run_id = NULL
         WHERE id = ?1 AND run_id = ?2 AND status = 'processing' AND interject_applied = 0"
    };
    let n = tx.prepare_cached(sql)?.execute(params![id, fence.run.0])?;
    Ok(Ok(n == 1))
}

/// The run caused something that must not happen twice (outbox entry, approval, task), recorded for audit
/// (schema.md `runs.side_effects`).
///
/// Restart recovery does not depend on this count: any run the node already reported on is treated as
/// possibly having had side effects (actions outside the hub, like a file write, are invisible here) and
/// ends `interrupted` ([`recover_runs`](super::recover_runs)).
///
/// **`false` means the run is no longer active (ended, fenced, unknown): the caller must refuse the tool
/// call** rather than perform the action for a run nobody is tracking.
pub fn note_side_effect(tx: &WriteTx<'_>, run: &RunId) -> Result<bool, LaneError> {
    let n = tx
        .prepare_cached(
            "UPDATE runs SET side_effects = side_effects + 1 WHERE id = ?1 AND status IN ('starting', 'running')",
        )?
        .execute([&run.0])?;
    Ok(n == 1)
}
