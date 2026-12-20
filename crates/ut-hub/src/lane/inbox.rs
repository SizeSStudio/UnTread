//! Writing to `inputs`: post (deduped), withdraw, resume after interruption.

use rusqlite::{Connection, OptionalExtension, params};
use ut_protocol::api::policy::FEISHU_CHAT_LANE_PREFIX;
use ut_protocol::api::types::{InputId, LaneId, OriginKind, RunId, SendMode};
use ut_protocol::api::views::{EntityKind, EntityRef, ThreadKind, WaitingKind, WaitingView};

use super::{
    GROUP_SOURCE, InputKind, InputPayload, LaneError, LaneEvent, Posted, wire_parse, wire_str,
};
use crate::store::{ChangeOp, WriteTx};

/// Queues `ev` on its lane inside the caller's transaction. Commit order is delivery order.
///
/// A replay of the same `(source, source_msg_id)` returns the first row and changes nothing, so posters
/// can retry freely and ack their source only after this commits.
///
/// `kind = user` is only accepted from `origin = owner` ([`LaneError::UserFromNonOwner`]): `user` is what
/// may interject into an owner run, and an owner run can read all of `self/`.
///
/// Group-sourced input (`source = feishu_group`) only goes to a group mirror lane (`feishu:chat:*`, kind
/// `feishu`) ([`LaneError::GroupInputOffMirror`]): the venue is the lane's, so group text on any other lane
/// would run with that lane's wider `self/` scope.
pub fn post_in_tx(tx: &WriteTx<'_>, ev: &LaneEvent) -> Result<Posted, LaneError> {
    if ev.kind == InputKind::User && ev.origin.kind != OriginKind::Owner {
        return Err(LaneError::UserFromNonOwner(ev.origin.kind));
    }
    if ev.payload.passive && (ev.origin.kind != OriginKind::System || ev.payload.exclusive) {
        return Err(LaneError::BadPassive(ev.origin.kind));
    }
    if let Some(id) = existing(tx, ev)? {
        return Ok(Posted {
            input: id,
            duplicate: true,
        });
    }
    let lane_kind: Option<String> = tx
        .prepare_cached("SELECT kind FROM lanes WHERE id = ?1")?
        .query_row([&ev.lane.0], |r| r.get(0))
        .optional()?;
    let Some(lane_kind) = lane_kind else {
        return Err(LaneError::UnknownLane(ev.lane.clone()));
    };
    if ev.source == GROUP_SOURCE && !is_group_mirror(&ev.lane, &lane_kind) {
        return Err(LaneError::GroupInputOffMirror(ev.lane.clone()));
    }
    if !ev.payload.passive && lane_kind == "task" && cancelled_delegate(tx, &ev.lane.0)? {
        return Err(LaneError::TaskCancelled(ev.lane.clone()));
    }
    let payload = serde_json::to_string(&ev.payload)?;
    tx.prepare_cached(
        "INSERT INTO inputs(lane, kind, source, source_msg_id, origin_kind, origin_label, device_id,
                            payload_json, status, not_before, ts)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'received', ?9, ?10)",
    )?
    .execute(params![
        ev.lane.0,
        ev.kind.as_str(),
        ev.source,
        ev.source_msg_id,
        wire_str(&ev.origin.kind),
        ev.origin.label,
        ev.device.as_ref().map(|d| d.0.as_str()),
        payload,
        ev.not_before,
        tx.now(),
    ])?;
    let input = InputId(tx.last_insert_rowid().to_string());
    // The `cl_inputs_i` trigger only logs `input`; the timeline renders `item in:<id>`
    // (`views::item`), so without this a live client never sees what was just sent.
    tx.emit(EntityKind::Item, &input_item_id(&input), ChangeOp::Upsert)?;
    Ok(Posted {
        input,
        duplicate: false,
    })
}

/// Timeline id of an input row (`views::item` resolves the `in:` prefix against `inputs`).
pub(crate) fn input_item_id(input: &InputId) -> String {
    format!("in:{}", input.0)
}

pub(super) fn cancelled_delegate(c: &Connection, lane: &str) -> rusqlite::Result<bool> {
    c.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM lanes l JOIN tasks t ON t.id = l.task_id AND t.lane = l.id
                       WHERE l.id = ?1 AND l.relationship = 'delegate' AND t.review_id IS NULL
                         AND t.status = 'cancelled')",
    )?
    .query_row([lane], |r| r.get(0))
}

/// A Feishu group mirror lane: kind `feishu`, id `feishu:chat:*` (its venue is `Group`).
fn is_group_mirror(lane: &LaneId, kind: &str) -> bool {
    wire_parse::<ThreadKind>(kind) == Some(ThreadKind::Feishu)
        && lane.0.starts_with(FEISHU_CHAT_LANE_PREFIX)
}

fn existing(tx: &WriteTx<'_>, ev: &LaneEvent) -> rusqlite::Result<Option<InputId>> {
    tx.prepare_cached("SELECT id FROM inputs WHERE source = ?1 AND source_msg_id = ?2")?
        .query_row(params![ev.source, ev.source_msg_id], |r| r.get::<_, i64>(0))
        .optional()
        .map(|id| id.map(|i| InputId(i.to_string())))
}

/// Withdraws a queued input. Only `received` ones: once a run took it, it is the agent's.
pub fn withdraw_in_tx(tx: &WriteTx<'_>, input: &InputId) -> Result<bool, LaneError> {
    let Ok(id) = input.0.parse::<i64>() else {
        return Ok(false);
    };
    let lane: Option<String> = tx
        .prepare_cached("SELECT lane FROM inputs WHERE id = ?1 AND status = 'received'")?
        .query_row([id], |r| r.get(0))
        .optional()?;
    let n = tx
        .prepare_cached(
            "UPDATE inputs SET status = 'withdrawn' WHERE id = ?1 AND status = 'received'",
        )?
        .execute([id])?;
    if n == 1 {
        // The timeline entry turns `cancelled`; clients only learn that from an `item` change.
        tx.emit(EntityKind::Item, &input_item_id(input), ChangeOp::Upsert)?;
        tx.emit(EntityKind::Input, &input.0, ChangeOp::Upsert)?;
        if let Some(lane) = lane {
            tx.emit(EntityKind::Thread, &lane, ChangeOp::Upsert)?;
        }
    }
    Ok(n == 1)
}

/// Edits the text of a still-queued (`received`) input in place.
pub fn edit_input_in_tx(tx: &WriteTx<'_>, input: &InputId, text: &str) -> Result<bool, LaneError> {
    let Ok(id) = input.0.parse::<i64>() else {
        return Ok(false);
    };
    let row: Option<(String, String)> = tx
        .prepare_cached(
            "SELECT lane, payload_json FROM inputs
             WHERE id = ?1 AND status = 'received' AND rewound_at IS NULL",
        )?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((lane, raw_payload)) = row else {
        return Ok(false);
    };
    let mut payload: InputPayload = serde_json::from_str(&raw_payload).unwrap_or_default();
    payload.text = text.to_owned();
    let updated = serde_json::to_string(&payload)?;
    let n = tx
        .prepare_cached(
            "UPDATE inputs SET payload_json = ?2 WHERE id = ?1 AND status = 'received'",
        )?
        .execute(params![id, updated])?;
    if n == 1 {
        tx.emit(EntityKind::Input, &input.0, ChangeOp::Upsert)?;
        tx.emit(EntityKind::Item, &input_item_id(input), ChangeOp::Upsert)?;
        tx.emit(EntityKind::Thread, &lane, ChangeOp::Upsert)?;
    }
    Ok(n == 1)
}

/// Reorders a queued (`received`, non-passive) input within `lane` by `delta` positions.
pub fn reorder_input_in_tx(
    tx: &WriteTx<'_>,
    lane: &LaneId,
    input: &InputId,
    delta: i32,
) -> Result<bool, LaneError> {
    let Ok(target_id) = input.0.parse::<i64>() else {
        return Ok(false);
    };
    let mut ids: Vec<i64> = tx
        .prepare_cached(
            "SELECT id FROM inputs
             WHERE lane = ?1 AND status = 'received' AND rewound_at IS NULL
               AND CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.passive') END IS NOT 1
             ORDER BY COALESCE(sort_key, id) ASC, id ASC",
        )?
        .query_map([&lane.0], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let Some(pos) = ids.iter().position(|id| *id == target_id) else {
        return Ok(false);
    };
    let max_idx = ids.len().saturating_sub(1) as isize;
    let next_pos = (pos as isize + delta as isize).clamp(0, max_idx) as usize;
    if next_pos == pos {
        return Ok(true);
    }
    let moved = ids.remove(pos);
    ids.insert(next_pos, moved);
    let mut stmt = tx.prepare_cached("UPDATE inputs SET sort_key = ?2 WHERE id = ?1")?;
    for (idx, id) in ids.iter().enumerate() {
        stmt.execute(params![id, (idx + 1) as i64])?;
    }
    drop(stmt);
    for id in &ids {
        tx.emit(EntityKind::Input, &id.to_string(), ChangeOp::Upsert)?;
    }
    tx.emit(EntityKind::Thread, &lane.0, ChangeOp::Upsert)?;
    Ok(true)
}

/// Promotes a queued (`received`) input to `Steer` (clear `queue_only` so dispatcher immediately
/// interjects) or `StopAndRun` (move to front, unpause queue, return active run to stop).
pub fn promote_input_in_tx(
    tx: &WriteTx<'_>,
    input: &InputId,
    mode: SendMode,
) -> Result<Option<(LaneId, Option<RunId>)>, LaneError> {
    let Ok(id) = input.0.parse::<i64>() else {
        return Ok(None);
    };
    let row: Option<(String, String)> = tx
        .prepare_cached(
            "SELECT lane, payload_json FROM inputs
             WHERE id = ?1 AND status = 'received' AND rewound_at IS NULL",
        )?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((lane, raw_payload)) = row else {
        return Ok(None);
    };
    let mut payload: InputPayload = serde_json::from_str(&raw_payload).unwrap_or_default();
    payload.queue_only = mode == SendMode::Queue;
    let updated = serde_json::to_string(&payload)?;
    if mode == SendMode::StopAndRun {
        let min_key: i64 = tx.query_row(
            "SELECT COALESCE(MIN(COALESCE(sort_key, id)), 1) FROM inputs
             WHERE lane = ?1 AND status = 'received' AND rewound_at IS NULL",
            [&lane],
            |r| r.get(0),
        )?;
        tx.prepare_cached(
            "UPDATE inputs SET payload_json = ?2, sort_key = ?3, interject_applied = NULL
             WHERE id = ?1 AND status = 'received'",
        )?
        .execute(params![id, updated, min_key.saturating_sub(1)])?;
        tx.prepare_cached("UPDATE lanes SET queue_paused = 0 WHERE id = ?1")?
            .execute([&lane])?;
    } else {
        tx.prepare_cached(
            "UPDATE inputs SET payload_json = ?2, interject_applied = NULL
             WHERE id = ?1 AND status = 'received'",
        )?
        .execute(params![id, updated])?;
        if mode != SendMode::Queue {
            tx.prepare_cached("UPDATE lanes SET queue_paused = 0 WHERE id = ?1")?
                .execute([&lane])?;
        }
    }
    let active_run = if mode == SendMode::StopAndRun {
        tx.prepare_cached(
            "SELECT id FROM runs WHERE lane = ?1 AND status IN ('starting', 'running') LIMIT 1",
        )?
        .query_row([&lane], |r| r.get::<_, String>(0))
        .optional()?
        .map(RunId)
    } else {
        None
    };
    tx.emit(EntityKind::Input, &input.0, ChangeOp::Upsert)?;
    tx.emit(EntityKind::Thread, &lane, ChangeOp::Upsert)?;
    Ok(Some((LaneId(lane), active_run)))
}

/// Pauses or resumes the durable queued-prompt runner for `lane`.
pub fn set_queue_paused_in_tx(
    tx: &WriteTx<'_>,
    lane: &LaneId,
    paused: bool,
) -> Result<(), LaneError> {
    tx.prepare_cached("UPDATE lanes SET queue_paused = ?2 WHERE id = ?1")?
        .execute(params![lane.0, i64::from(paused)])?;
    tx.emit(EntityKind::Thread, &lane.0, ChangeOp::Upsert)?;
    Ok(())
}

/// "Continue" on a lane: re-queues the inputs of the lane's most recently interrupted run that still
/// has interrupted inputs. Older interrupted runs stay as their own `needs_you` items
/// ([`interrupted_waiting`]) and resume through [`resume_run_in_tx`].
pub fn resume_interrupted_in_tx(tx: &WriteTx<'_>, lane: &LaneId) -> Result<usize, LaneError> {
    let run: Option<String> = tx
        .prepare_cached(
            "SELECT r.id FROM runs r
             WHERE r.lane = ?1 AND r.status = 'interrupted'
               AND EXISTS (SELECT 1 FROM inputs i WHERE i.run_id = r.id AND i.status = 'interrupted')
             ORDER BY r.ended_at DESC, r.rowid DESC LIMIT 1",
        )?
        .query_row([&lane.0], |r| r.get(0))
        .optional()?;
    match run {
        Some(run) => resume_run_in_tx(tx, &RunId(run)),
        None => Ok(0),
    }
}

/// The owner said "continue" on one run that was interrupted (schema.md `runs`: a run that may have had
/// side effects never re-runs on its own). Only that run's inputs queue again.
pub fn resume_run_in_tx(tx: &WriteTx<'_>, run: &RunId) -> Result<usize, LaneError> {
    let n = tx
        .prepare_cached(
            "UPDATE inputs SET status = 'received', run_id = NULL, interject_applied = NULL
             WHERE run_id = ?1 AND status = 'interrupted'",
        )?
        .execute([&run.0])?;
    if n > 0 {
        tx.emit(EntityKind::Waiting, &waiting_id(run), ChangeOp::Delete)?;
    }
    Ok(n)
}

/// The owner chose not to continue an interrupted run: its interrupted inputs become `dropped` (kept, never
/// queued again) and its「等你」item goes away. Returns how many inputs were dropped; 0 if the run has none
/// left (already resumed or abandoned).
pub fn abandon_run_in_tx(tx: &WriteTx<'_>, run: &RunId) -> Result<usize, LaneError> {
    let n = tx
        .prepare_cached(
            "UPDATE inputs SET status = 'dropped', interject_applied = NULL
             WHERE run_id = ?1 AND status = 'interrupted'",
        )?
        .execute([&run.0])?;
    if n > 0 {
        tx.emit(EntityKind::Waiting, &waiting_id(run), ChangeOp::Delete)?;
    }
    Ok(n)
}

pub(super) fn waiting_id(run: &RunId) -> String {
    format!("run:{}", run.0)
}

/// `needs_you` items for runs that were interrupted and still hold inputs (hub restart mid-turn,
/// whatever the run's origin, timers included). The waiting aggregator merges these into「等你 N」.
pub fn interrupted_waiting(conn: &Connection) -> Result<Vec<WaitingView>, LaneError> {
    let mut stmt = conn.prepare_cached(
        "SELECT r.id, r.lane, l.project_id, COALESCE(r.ended_at, r.started_at), count(i.id)
         FROM runs r
         JOIN inputs i ON i.run_id = r.id AND i.status = 'interrupted'
         LEFT JOIN lanes l ON l.id = r.lane
         WHERE r.status = 'interrupted'
         GROUP BY r.id ORDER BY 4 DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (run, lane, project, since, n) = row?;
        let run = RunId(run);
        out.push(WaitingView {
            id: waiting_id(&run),
            kind: WaitingKind::NeedsYou,
            title: format!("这一轮中断了（{n} 条输入），要不要继续"),
            target: EntityRef {
                entity: EntityKind::Run,
                id: run.0,
            },
            lane: Some(LaneId(lane)),
            project_id: project.map(ut_protocol::api::types::ProjectId),
            since,
            rank: 0,
            due_at: None,
            silent_consent: false,
            suggested_project: None,
            detail: None,
            source_path: None,
            snoozed_until: None,
            snooze_options: Vec::new(),
        });
    }
    Ok(out)
}
