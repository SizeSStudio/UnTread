//! Writing to `inputs`: post (deduped), withdraw, resume after interruption.

use rusqlite::{OptionalExtension, params};
use ut_protocol::api::types::{InputId, LaneId};

use super::{LaneError, LaneEvent, Posted, wire_str};
use crate::store::WriteTx;

/// Queues `ev` on its lane inside the caller's transaction. Commit order is delivery order.
///
/// A replay of the same `(source, source_msg_id)` returns the first row and changes nothing, so posters
/// can retry freely and ack their source only after this commits.
pub fn post_in_tx(tx: &WriteTx<'_>, ev: &LaneEvent) -> Result<Posted, LaneError> {
    if let Some(id) = existing(tx, ev)? {
        return Ok(Posted {
            input: id,
            duplicate: true,
        });
    }
    let lane_exists: bool = tx
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM lanes WHERE id = ?1)")?
        .query_row([&ev.lane.0], |r| r.get(0))?;
    if !lane_exists {
        return Err(LaneError::UnknownLane(ev.lane.clone()));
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
    Ok(Posted {
        input: InputId(tx.last_insert_rowid().to_string()),
        duplicate: false,
    })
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
    let n = tx
        .prepare_cached(
            "UPDATE inputs SET status = 'withdrawn' WHERE id = ?1 AND status = 'received'",
        )?
        .execute([id])?;
    Ok(n == 1)
}

/// The owner said "continue" on a lane whose run was interrupted with side effects (schema.md `runs`:
/// `side_effects > 0` never re-runs on its own). Its inputs queue again for the next run.
pub fn resume_interrupted_in_tx(tx: &WriteTx<'_>, lane: &LaneId) -> Result<usize, LaneError> {
    Ok(tx
        .prepare_cached(
            "UPDATE inputs SET status = 'received', run_id = NULL, interject_applied = NULL
             WHERE lane = ?1 AND status = 'interrupted'",
        )?
        .execute([&lane.0])?)
}
