//! Rows → `/api/v1` views. Every view is read fresh when sent (`change_log` only says *what* changed),
//! so replays are idempotent and intermediate states may be skipped (§触6.4).
//!
//! Values this build does not know (a newer writer's enum value) degrade to the least surprising variant
//! instead of failing the whole read.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Row, params};
use ut_protocol::api::policy::is_seat_lane;
use ut_protocol::api::project::{
    ActionNodeKeyword, ActionNodeSel, ActionRun, ProjectFile, ProjectViewSpec, SourceSpec,
};
use ut_protocol::api::roles::AgentChoice;
use ut_protocol::api::types::*;
use ut_protocol::api::views::*;

use crate::config::roles::{ALL_ROLES, RoleTable, native_tools_open};
use crate::lane::{InputPayload, wire_parse};

/// Longest `InputView.preview`.
const PREVIEW_CHARS: usize = 120;

fn json<T: serde::de::DeserializeOwned>(s: Option<String>) -> Option<T> {
    s.and_then(|s| serde_json::from_str(&s).ok())
}

fn agent_or_unknown(s: &str) -> AgentSpec {
    serde_json::from_str(s).unwrap_or_else(|_| AgentSpec {
        agent: AgentId("unknown".into()),
        model: None,
        thinking: None,
    })
}

// ---------------------------------------------------------------- threads, runs, inputs

const THREAD_COLS: &str =
    "l.id, l.kind, l.domain, l.title, l.project_id, l.role, l.agent_override_json,
    l.pinned, l.archived, l.created_at, l.last_item_at, l.task_id, l.workdir_json,
    (SELECT id FROM runs r WHERE r.lane = l.id AND r.status IN ('starting', 'running')),
    (SELECT COUNT(*) FROM inputs i WHERE i.lane = l.id AND i.status = 'received' AND i.rewound_at IS NULL
                                        AND CASE WHEN json_valid(i.payload_json) THEN json_extract(i.payload_json, '$.passive') END IS NOT 1),
    (SELECT COUNT(*) FROM approvals a WHERE a.origin_lane = l.id AND a.status = 'pending'
                                           AND a.kind IN ('glance', 'ask')),
    (SELECT COUNT(*) FROM inputs i WHERE i.lane = l.id AND i.status = 'interrupted' AND i.rewound_at IS NULL),
    l.context_used, l.context_size, l.available_commands_json,
    l.relationship, l.parent_lane, l.parent_run,
    CASE WHEN l.relationship = 'delegate'
         THEN (SELECT status FROM runs WHERE lane = l.id ORDER BY rowid DESC LIMIT 1)
         ELSE (SELECT status FROM runs WHERE lane = l.id ORDER BY started_at DESC, rowid DESC LIMIT 1) END,
    (SELECT status FROM tasks WHERE lane = l.id AND l.relationship = 'delegate'),
    (SELECT agent_json FROM runs WHERE lane = l.id AND l.relationship = 'delegate' ORDER BY rowid DESC LIMIT 1),
    COALESCE(l.queue_paused, 0)";

fn children_summary(c: &Connection, parent: &str) -> rusqlite::Result<Option<ChildrenSummary>> {
    let mut summary = ChildrenSummary::default();
    let mut stmt = c.prepare_cached(
        "SELECT state, COUNT(*) FROM delegate_states WHERE parent_lane = ?1 GROUP BY state",
    )?;
    let mut rows = stmt.query([parent])?;
    while let Some(row) = rows.next()? {
        let n: u32 = row.get(1)?;
        summary.total += n;
        match row.get::<_, String>(0)?.as_str() {
            "queued" => summary.queued += n,
            "running" => summary.running += n,
            "waiting" => summary.waiting += n,
            "interrupted" => summary.interrupted += n,
            "done" => summary.done += n,
            "failed" => summary.failed += n,
            "stopped" => summary.stopped += n,
            "cancelled" => summary.cancelled += n,
            _ => summary.idle += n,
        }
    }
    Ok((summary.total > 0).then_some(summary))
}

type LatestSessionInfo = (
    Option<String>,
    Option<DeviceId>,
    Option<AgentId>,
    Option<String>,
);

fn latest_session_info(c: &Connection, lane: &str) -> rusqlite::Result<LatestSessionInfo> {
    let row: Option<(String, String, String, Option<String>)> = c
        .prepare_cached(
            "SELECT session_ref, node_id, agent_json, resolved_cwd
             FROM lane_sessions
             WHERE lane = ?1 AND session_ref IS NOT NULL
               AND attempt > COALESCE(
                   (SELECT MAX(attempt) FROM lane_sessions WHERE lane = ?1 AND close_reason = 'rewound'),
                   0
               )
             ORDER BY attempt DESC LIMIT 1",
        )?
        .query_row([lane], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .optional()?;
    match row {
        Some((session_ref, node_id, agent_json, resolved_cwd)) => {
            let agent = serde_json::from_str::<AgentSpec>(&agent_json)
                .ok()
                .map(|spec| spec.agent);
            Ok((
                Some(session_ref),
                Some(DeviceId(node_id)),
                agent,
                resolved_cwd,
            ))
        }
        None => Ok((None, None, None, None)),
    }
}

fn thread_row(c: &Connection, r: &Row<'_>) -> rusqlite::Result<ThreadView> {
    let kind = wire_parse(&r.get::<_, String>(1)?).unwrap_or(ThreadKind::General);
    let archived: bool = r.get(8)?;
    let current_run: Option<String> = r.get(13)?;
    let queued: i64 = r.get(14)?;
    let waits: i64 = r.get(15)?;
    let interrupted: i64 = r.get(16)?;
    let id = LaneId(r.get(0)?);
    let relation = (r.get::<_, String>(20)? == "delegate").then_some(ThreadRelation::Delegate);
    let parent_lane = r.get::<_, Option<String>>(21)?.map(LaneId);
    let parent_run = r.get::<_, Option<String>>(22)?.map(RunId);
    let last_run_status = r.get::<_, Option<String>>(23)?.and_then(|s| wire_parse(&s));
    let children_summary = children_summary(c, &id.0)?;
    let (session_ref, session_node, session_agent, resolved_cwd) = latest_session_info(c, &id.0)?;
    let delegate_status = r.get::<_, Option<String>>(24)?.and_then(|s| wire_parse(&s));
    let status = if archived {
        ThreadStatus::Archived
    } else if delegate_status == Some(TaskStatus::Cancelled) {
        ThreadStatus::Idle
    } else if delegate_status == Some(TaskStatus::Waiting) || (current_run.is_some() && waits > 0) {
        ThreadStatus::Waiting
    } else if current_run.is_some() {
        ThreadStatus::Running
    } else if delegate_status == Some(TaskStatus::Queued) {
        ThreadStatus::Queued
    } else if interrupted > 0 {
        ThreadStatus::Interrupted
    } else if queued > 0 {
        ThreadStatus::Queued
    } else {
        ThreadStatus::Idle
    };
    Ok(ThreadView {
        relation,
        parent_lane,
        parent_run,
        children_summary,
        last_run_status,
        delegate_status,
        delegate_agent: json(r.get(25)?),
        id,
        kind,
        domain: wire_parse(&r.get::<_, String>(2)?).unwrap_or(Domain::Work),
        title: r.get(3)?,
        project_id: r.get::<_, Option<String>>(4)?.map(ProjectId),
        role: wire_parse(&r.get::<_, String>(5)?).unwrap_or(RoleName::Main),
        agent_override: json(r.get(6)?),
        status,
        pinned: r.get(7)?,
        created_at: r.get(9)?,
        last_item_at: r.get(10)?,
        task_id: r.get::<_, Option<String>>(11)?.map(TaskId),
        workdir: json(r.get(12)?),
        current_run: current_run.map(RunId),
        queued_inputs: queued.max(0) as u32,
        context_used: r.get::<_, Option<i64>>(17)?.map(|v| v.max(0) as u64),
        context_size: r.get::<_, Option<i64>>(18)?.map(|v| v.max(0) as u64),
        available_commands: json(r.get(19)?).unwrap_or_default(),
        queue_paused: r.get::<_, i64>(26)? != 0,
        session_ref,
        session_node,
        session_agent,
        resolved_cwd,
    })
}

pub fn thread(c: &Connection, lane: &str) -> rusqlite::Result<Option<ThreadView>> {
    c.prepare_cached(&format!(
        "SELECT {THREAD_COLS} FROM lanes l WHERE l.id = ?1"
    ))?
    .query_row([lane], |r| thread_row(c, r))
    .optional()
}

/// Sort key for thread pages: newest activity first.
const THREAD_ORDER: &str = "COALESCE(l.last_item_at, l.created_at)";

/// `(threads, next)`; `before` is the previous page's `next` (`<sortkey>|<id>`).
pub fn threads(
    c: &Connection,
    project: Option<&str>,
    archived: Option<bool>,
    before: Option<&str>,
    limit: u32,
) -> rusqlite::Result<(Vec<ThreadView>, Option<String>)> {
    let (bk, bid) = parse_cursor(before);
    let sql = format!(
        "SELECT {THREAD_COLS}, {THREAD_ORDER} AS thread_sort_key FROM lanes l
         WHERE (?1 IS NULL OR l.project_id = ?1) AND (?2 IS NULL OR l.archived = ?2)
           AND (?3 IS NULL OR ({THREAD_ORDER}, l.id) < (?3, ?4))
         ORDER BY {THREAD_ORDER} DESC, l.id DESC LIMIT ?5"
    );
    let mut out = Vec::new();
    let mut last_key = None;
    let mut stmt = c.prepare_cached(&sql)?;
    let rows = stmt.query_map(
        params![project, archived, bk, bid, i64::from(limit) + 1],
        |r| {
            let sort_key = r.get::<_, i64>("thread_sort_key")?;
            Ok((thread_row(c, r)?, sort_key))
        },
    )?;
    for row in rows {
        let (t, key) = row?;
        if out.len() == limit as usize {
            let next = last_key.map(|(k, id): (i64, String)| format!("{k}|{id}"));
            return Ok((out, next));
        }
        last_key = Some((key, t.id.0.clone()));
        out.push(t);
    }
    Ok((out, None))
}

fn parse_cursor(c: Option<&str>) -> (Option<i64>, Option<String>) {
    match c.and_then(|c| c.split_once('|')) {
        Some((k, id)) => (k.parse().ok(), Some(id.to_owned())),
        None => (None, None),
    }
}

/// Generic page helper for prefixed-id tables ordered by `created_at` (approvals, outbox, tasks, reviews).
fn cursor_page<T>(rows: Vec<(T, i64, String)>, limit: u32) -> (Vec<T>, Option<String>) {
    let mut out = Vec::new();
    let mut next = None;
    for (i, (v, k, id)) in rows.into_iter().enumerate() {
        if i == limit as usize {
            break;
        }
        next = Some(format!("{k}|{id}"));
        out.push(v);
    }
    let full = out.len() == limit as usize;
    (out, if full { next } else { None })
}

const RUN_COLS: &str =
    "runs.id, runs.lane, runs.status, runs.origin_kind, runs.origin_label, runs.agent_json,
    runs.node_id, runs.epoch, runs.attempt, runs.started_at, runs.ended_at, runs.stop_reason,
    runs.native_tools_open, runs.snapshot_ref, runs.snapshot_commit,
    runs.effective_agent_json, runs.config_status";

fn run_row(r: &Row<'_>) -> rusqlite::Result<RunView> {
    let requested_agent = agent_or_unknown(&r.get::<_, String>(5)?);
    let effective_agent = r
        .get::<_, Option<String>>(15)?
        .and_then(|json| serde_json::from_str::<AgentSpec>(&json).ok());
    let config_status = r.get::<_, Option<String>>(16)?;
    Ok(RunView {
        id: RunId(r.get(0)?),
        lane: LaneId(r.get(1)?),
        status: wire_parse(&r.get::<_, String>(2)?).unwrap_or(RunStatus::Failed),
        origin: Origin {
            kind: wire_parse(&r.get::<_, String>(3)?).unwrap_or(OriginKind::Other),
            label: r.get(4)?,
        },
        agent: requested_agent.clone(),
        requested_agent: Some(requested_agent.clone()),
        effective_agent: effective_agent.clone(),
        effective_agent_status: config_status,
        effective_agent_source: effective_agent.as_ref().map(|_| "acp_session".to_owned()),
        node: r.get::<_, Option<String>>(6)?.map(DeviceId),
        epoch: r.get::<_, Option<i64>>(7)?.map(|e| e as Epoch),
        attempt: r.get(8)?,
        started_at: r.get(9)?,
        ended_at: r.get(10)?,
        stop_reason: r.get(11)?,
        native_tools_unrestricted: r.get::<_, i64>(12)? != 0,
        snapshot_ref: r.get(13)?,
        snapshot_commit: r.get(14)?,
    })
}

pub fn run(c: &Connection, id: &str) -> rusqlite::Result<Option<RunView>> {
    c.prepare_cached(&format!("SELECT {RUN_COLS} FROM runs WHERE id = ?1"))?
        .query_row([id], run_row)
        .optional()
}

pub fn active_runs(c: &Connection) -> rusqlite::Result<Vec<RunView>> {
    c.prepare_cached(&format!(
        "SELECT {RUN_COLS} FROM runs WHERE status IN ('starting', 'running') ORDER BY started_at"
    ))?
    .query_map([], run_row)?
    .collect()
}

pub fn lane_runs(c: &Connection, lane: &str, limit: u32) -> rusqlite::Result<Vec<RunView>> {
    c.prepare_cached(&format!(
        "SELECT {RUN_COLS} FROM runs WHERE lane = ?1 ORDER BY rowid DESC LIMIT ?2"
    ))?
    .query_map(params![lane, i64::from(limit)], run_row)?
    .collect()
}

const INPUT_COLS: &str =
    "id, lane, origin_kind, origin_label, status, ts, payload_json, interject_applied, run_id";

fn input_row(r: &Row<'_>) -> rusqlite::Result<InputView> {
    let payload: InputPayload = serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default();
    let status = wire_parse(&r.get::<_, String>(4)?).unwrap_or(InputStatus::Failed);
    let preview: String = payload.text.chars().take(PREVIEW_CHARS).collect();
    let text = (status == InputStatus::Received).then(|| payload.text.clone());
    let mode = payload.queue_only.then_some(SendMode::Queue);
    Ok(InputView {
        id: InputId(r.get::<_, i64>(0)?.to_string()),
        lane: LaneId(r.get(1)?),
        origin: Origin {
            kind: wire_parse(&r.get::<_, String>(2)?).unwrap_or(OriginKind::Other),
            label: r.get(3)?,
        },
        status,
        ts: r.get(5)?,
        preview,
        interject_applied: r.get::<_, Option<i64>>(7)?.map(|v| v == 1),
        run_id: r.get::<_, Option<String>>(8)?.map(RunId),
        text,
        mode,
        attachments: payload.attachments,
    })
}

pub fn queued_inputs(c: &Connection, lane: Option<&str>) -> rusqlite::Result<Vec<InputView>> {
    match lane {
        Some(lane) => c
            .prepare_cached(&format!(
                "SELECT {INPUT_COLS} FROM inputs
                 WHERE lane = ?1 AND status = 'received' AND rewound_at IS NULL
                   AND CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.passive') END IS NOT 1
                 ORDER BY COALESCE(sort_key, id) ASC, id ASC LIMIT 200"
            ))?
            .query_map([lane], input_row)?
            .collect(),
        None => c
            .prepare_cached(&format!(
                "SELECT {INPUT_COLS} FROM inputs
                 WHERE status = 'received' AND rewound_at IS NULL
                   AND CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.passive') END IS NOT 1
                 ORDER BY lane ASC, COALESCE(sort_key, id) ASC, id ASC LIMIT 500"
            ))?
            .query_map([], input_row)?
            .collect(),
    }
}

pub fn input(c: &Connection, id: &str) -> rusqlite::Result<Option<InputView>> {
    let Ok(n) = id.parse::<i64>() else {
        return Ok(None);
    };
    c.prepare_cached(&format!("SELECT {INPUT_COLS} FROM inputs WHERE id = ?1"))?
        .query_row([n], input_row)
        .optional()
}

// ---------------------------------------------------------------- timeline

const ITEM_COLS: &str =
    "id, lane, run_id, kind, status, ts, ended_at, author_json, text, truncated, tool_json";

fn item_row(r: &Row<'_>) -> rusqlite::Result<TimelineItem> {
    Ok(TimelineItem {
        id: ItemId(r.get::<_, i64>(0)?.to_string()),
        lane: LaneId(r.get(1)?),
        run_id: r.get::<_, Option<String>>(2)?.map(RunId),
        kind: wire_parse(&r.get::<_, String>(3)?).unwrap_or(ItemKind::Notice),
        status: wire_parse(&r.get::<_, String>(4)?).unwrap_or(ItemStatus::Done),
        ts: r.get(5)?,
        ended_at: r.get(6)?,
        author: json(r.get(7)?),
        text: r.get(8)?,
        truncated: r.get(9)?,
        tool: json(r.get(10)?),
        origin: None,
        input: None,
        attachments: Vec::new(),
        linked_lane: None,
        linked_status: None,
    })
}

/// An owner/other input as a `kind = user` timeline entry (`id = in:<input>`).
fn input_item_row(r: &Row<'_>) -> rusqlite::Result<TimelineItem> {
    let id: i64 = r.get(0)?;
    let payload: InputPayload = serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default();
    let status: String = r.get(4)?;
    let linked_lane = payload
        .data
        .get("child_lane")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| LaneId(s.to_owned()));
    let linked_status = payload
        .data
        .get("status")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Ok(TimelineItem {
        id: ItemId(format!("in:{id}")),
        lane: LaneId(r.get(1)?),
        run_id: r.get::<_, Option<String>>(8)?.map(RunId),
        kind: ItemKind::User,
        status: match status.as_str() {
            "failed" | "dropped" => ItemStatus::Failed,
            "withdrawn" => ItemStatus::Cancelled,
            _ => ItemStatus::Done,
        },
        ts: r.get(5)?,
        ended_at: None,
        author: None,
        text: Some(payload.text),
        truncated: false,
        tool: None,
        origin: Some(Origin {
            kind: wire_parse(&r.get::<_, String>(2)?).unwrap_or(OriginKind::Other),
            label: r.get(3)?,
        }),
        input: Some(InputId(id.to_string())),
        attachments: payload.attachments,
        linked_lane,
        linked_status,
    })
}

pub fn item(c: &Connection, id: &str) -> rusqlite::Result<Option<TimelineItem>> {
    if let Some(input) = id.strip_prefix("in:") {
        let Ok(n) = input.parse::<i64>() else {
            return Ok(None);
        };
        return c
            .prepare_cached(&format!("SELECT {INPUT_COLS} FROM inputs WHERE id = ?1"))?
            .query_row([n], input_item_row)
            .optional();
    }
    let Ok(n) = id.parse::<i64>() else {
        return Ok(None);
    };
    c.prepare_cached(&format!("SELECT {ITEM_COLS} FROM run_items WHERE id = ?1"))?
        .query_row([n], item_row)
        .optional()
}

/// Newest first; inputs and run items merged by `(ts, class, id)` (an input sorts before an item at the
/// same millisecond). `(items, more)`.
pub fn thread_items(
    c: &Connection,
    lane: &str,
    before: Option<&str>,
    limit: u32,
) -> rusqlite::Result<(Vec<TimelineItem>, bool)> {
    // Cursor key of `before` (or +∞).
    let key: (i64, i64, i64) = match before {
        Some(b) => match b.strip_prefix("in:") {
            Some(n) => match n.parse::<i64>() {
                Ok(n) => c
                    .query_row("SELECT ts FROM inputs WHERE id = ?1", [n], |r| r.get(0))
                    .optional()?
                    .map_or((i64::MAX, 0, 0), |ts| (ts, 0, n)),
                Err(_) => (i64::MAX, 0, 0),
            },
            None => match b.parse::<i64>() {
                Ok(n) => c
                    .query_row("SELECT ts FROM run_items WHERE id = ?1", [n], |r| r.get(0))
                    .optional()?
                    .map_or((i64::MAX, 0, 0), |ts| (ts, 1, n)),
                Err(_) => (i64::MAX, 0, 0),
            },
        },
        None => (i64::MAX, 2, 0),
    };
    let take = i64::from(limit) + 1;
    let mut all: Vec<((i64, i64, i64), TimelineItem)> = Vec::new();
    let mut stmt = c.prepare_cached(&format!(
        "SELECT {INPUT_COLS} FROM inputs
         WHERE lane = ?1 AND rewound_at IS NULL AND (ts, 0, id) < (?2, ?3, ?4)
         ORDER BY ts DESC, id DESC LIMIT ?5"
    ))?;
    for row in stmt.query_map(params![lane, key.0, key.1, key.2, take], |r| {
        Ok((
            (r.get::<_, i64>(5)?, 0, r.get::<_, i64>(0)?),
            input_item_row(r)?,
        ))
    })? {
        all.push(row?);
    }
    let mut stmt = c.prepare_cached(&format!(
        "SELECT {ITEM_COLS} FROM run_items
         WHERE lane = ?1 AND rewound_at IS NULL AND (ts, 1, id) < (?2, ?3, ?4)
         ORDER BY ts DESC, id DESC LIMIT ?5"
    ))?;
    for row in stmt.query_map(params![lane, key.0, key.1, key.2, take], |r| {
        Ok(((r.get::<_, i64>(5)?, 1, r.get::<_, i64>(0)?), item_row(r)?))
    })? {
        all.push(row?);
    }
    all.sort_by_key(|x| std::cmp::Reverse(x.0));
    let more = all.len() > limit as usize;
    all.truncate(limit as usize);
    Ok((all.into_iter().map(|(_, i)| i).collect(), more))
}

/// Items still streaming (for the `Snapshot` frames sent after a subscribe).
pub fn streaming_items(c: &Connection) -> rusqlite::Result<Vec<TimelineItem>> {
    c.prepare_cached(&format!(
        "SELECT {ITEM_COLS} FROM run_items WHERE status = 'streaming' ORDER BY id"
    ))?
    .query_map([], item_row)?
    .collect()
}

// ---------------------------------------------------------------- approvals, outbox

const APPROVAL_COLS: &str =
    "a.id, a.kind, a.status, a.origin_lane, a.task_id, a.outbox_id, a.review_id,
    a.forwarded, a.draft_version, a.created_at, a.expires_at, a.title, a.detail, a.options_json,
    a.decided_at, a.decided_via, (SELECT identity FROM outbox o WHERE o.id = a.outbox_id),
    a.answer_delivery_status, a.answer_delivery_error";

fn approval_row(r: &Row<'_>) -> rusqlite::Result<ApprovalView> {
    let kind = wire_parse(&r.get::<_, String>(1)?).unwrap_or(ApprovalKind::Glance);
    let raw_detail: String = r.get(12)?;
    let detail = if kind == ApprovalKind::Glance {
        serde_json::from_str::<serde_json::Value>(&raw_detail)
            .ok()
            .and_then(|v| {
                v.get("text")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or(raw_detail)
    } else {
        raw_detail
    };
    Ok(ApprovalView {
        id: ApprovalId(r.get(0)?),
        kind,
        status: wire_parse(&r.get::<_, String>(2)?).unwrap_or(ApprovalStatus::Voided),
        origin_lane: LaneId(r.get(3)?),
        task_id: r.get::<_, Option<String>>(4)?.map(TaskId),
        outbox_id: r.get::<_, Option<String>>(5)?.map(OutboxId),
        identity: r.get::<_, Option<String>>(16)?.and_then(|s| wire_parse(&s)),
        review_id: r.get::<_, Option<String>>(6)?.map(ReviewId),
        forwarded: r.get(7)?,
        draft_version: r.get(8)?,
        created_at: r.get(9)?,
        expires_at: r.get(10)?,
        title: r.get(11)?,
        detail,
        options: serde_json::from_str(&r.get::<_, String>(13)?).unwrap_or_default(),
        decided_at: r.get(14)?,
        decided_via: r.get(15)?,
        answer_delivery_status: r.get(17)?,
        answer_delivery_error: r.get(18)?,
    })
}

pub fn approval(c: &Connection, id: &str) -> rusqlite::Result<Option<ApprovalView>> {
    c.prepare_cached(&format!(
        "SELECT {APPROVAL_COLS} FROM approvals a WHERE a.id = ?1"
    ))?
    .query_row([id], approval_row)
    .optional()
}

pub fn approvals(
    c: &Connection,
    status: Option<ApprovalStatus>,
    lane: Option<&str>,
    before: Option<&str>,
    limit: u32,
) -> rusqlite::Result<(Vec<ApprovalView>, Option<String>)> {
    let (bk, bid) = parse_cursor(before);
    let status = status.map(|s| crate::lane::wire_str(&s));
    let rows = c
        .prepare_cached(&format!(
            "SELECT {APPROVAL_COLS} FROM approvals a
             WHERE (?1 IS NULL OR a.status = ?1) AND (?2 IS NULL OR a.origin_lane = ?2)
               AND (?3 IS NULL OR (a.created_at, a.id) < (?3, ?4))
             ORDER BY a.created_at DESC, a.id DESC LIMIT ?5"
        ))?
        .query_map(params![status, lane, bk, bid, i64::from(limit) + 1], |r| {
            let v = approval_row(r)?;
            let k = v.created_at;
            let id = v.id.0.clone();
            Ok((v, k, id))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(cursor_page(rows, limit))
}

const OUTBOX_COLS: &str = "id, project_id, origin_lane, origin_kind, origin_label, channel, target_display,
    identity, body, meta_json, draft_version, content_hash, status, confirm_required, preflight_json,
    approval_id, attempts, send_by, sent_at, error_json, created_at, updated_at";

fn outbox_revisions_for(
    c: &Connection,
    outbox_id: &str,
) -> rusqlite::Result<Vec<OutboxRevisionView>> {
    let mut st = c.prepare_cached(
        "SELECT draft_version, body, content_hash, by_kind, ts
         FROM outbox_revisions
         WHERE outbox_id = ?1
         ORDER BY draft_version DESC
         LIMIT 20",
    )?;
    let rows = st
        .query_map([outbox_id], |r| {
            Ok(OutboxRevisionView {
                draft_version: r.get(0)?,
                text: r.get(1)?,
                content_hash: r.get(2)?,
                by_kind: r.get(3)?,
                ts: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn outbox_row(r: &Row<'_>) -> rusqlite::Result<OutboxView> {
    Ok(OutboxView {
        id: OutboxId(r.get(0)?),
        project_id: r.get::<_, Option<String>>(1)?.map(ProjectId),
        origin_lane: LaneId(r.get(2)?),
        origin: Origin {
            kind: wire_parse(&r.get::<_, String>(3)?).unwrap_or(OriginKind::Other),
            label: r.get(4)?,
        },
        channel: wire_parse(&r.get::<_, String>(5)?).unwrap_or(ChannelKind::FeishuDm),
        target: TargetView {
            display: r.get(6)?,
            detail: None,
        },
        identity: wire_parse(&r.get::<_, String>(7)?).unwrap_or(Identity::Owner),
        text: r.get(8)?,
        meta: serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default(),
        draft_version: r.get(10)?,
        content_hash: r.get(11)?,
        status: wire_parse(&r.get::<_, String>(12)?).unwrap_or(OutboxStatus::Unknown),
        confirm_required: r.get(13)?,
        preflight: json(r.get(14)?),
        approval_id: r.get::<_, Option<String>>(15)?.map(ApprovalId),
        attempts: r.get(16)?,
        send_by: r.get(17)?,
        sent_at: r.get(18)?,
        error: json(r.get(19)?),
        revisions: Vec::new(),
        created_at: r.get(20)?,
        updated_at: r.get(21)?,
    })
}

pub fn outbox(c: &Connection, id: &str) -> rusqlite::Result<Option<OutboxView>> {
    let mut item = c
        .prepare_cached(&format!("SELECT {OUTBOX_COLS} FROM outbox WHERE id = ?1"))?
        .query_row([id], outbox_row)
        .optional()?;
    if let Some(ref mut v) = item {
        v.revisions = outbox_revisions_for(c, &v.id.0)?;
    }
    Ok(item)
}

/// Not yet terminal (for `Bootstrap`).
const OUTBOX_OPEN: &str =
    "('queued_unsent', 'approved', 'sending', 'awaiting_auth', 'failed', 'unknown')";

pub fn outbox_page(
    c: &Connection,
    project: Option<&str>,
    status: Option<OutboxStatus>,
    open_only: bool,
    before: Option<&str>,
    limit: u32,
) -> rusqlite::Result<(Vec<OutboxView>, Option<String>)> {
    let (bk, bid) = parse_cursor(before);
    let status = status.map(|s| crate::lane::wire_str(&s));
    let mut rows = c
        .prepare_cached(&format!(
            "SELECT {OUTBOX_COLS} FROM outbox
             WHERE (?1 IS NULL OR project_id = ?1) AND (?2 IS NULL OR status = ?2)
               AND (?3 = 0 OR status IN {OUTBOX_OPEN})
               AND (?4 IS NULL OR (created_at, id) < (?4, ?5))
             ORDER BY created_at DESC, id DESC LIMIT ?6"
        ))?
        .query_map(
            params![project, status, open_only, bk, bid, i64::from(limit) + 1],
            |r| {
                let v = outbox_row(r)?;
                let k = v.created_at;
                let id = v.id.0.clone();
                Ok((v, k, id))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    for (v, _, _) in &mut rows {
        v.revisions = outbox_revisions_for(c, &v.id.0)?;
    }
    Ok(cursor_page(rows, limit))
}

// ---------------------------------------------------------------- tasks, reviews, progress

const TASK_COLS: &str = "t.id, t.lane, t.origin_lane, t.goal, t.status, t.review_id, t.result_json,
    t.created_at, t.ended_at, l.workdir_json, l.agent_override_json, l.role,
    l.relationship, l.parent_lane, l.parent_run, t.parent_task";

fn task_row(c: &Connection, r: &Row<'_>, roles: &RoleTable) -> rusqlite::Result<TaskView> {
    let lane: String = r.get(1)?;
    let session: Option<(u32, String, String)> = c
        .prepare_cached(
            "SELECT attempt, node_id, agent_json FROM lane_sessions WHERE lane = ?1
             ORDER BY attempt DESC LIMIT 1",
        )?
        .query_row([&lane], |s| Ok((s.get(0)?, s.get(1)?, s.get(2)?)))
        .optional()?;
    let role: RoleName = r
        .get::<_, Option<String>>(11)?
        .and_then(|s| wire_parse(&s))
        .unwrap_or(RoleName::Main);
    let agent = match (&session, json::<AgentSpec>(r.get(10)?)) {
        (Some((_, _, a)), _) => agent_or_unknown(a),
        (None, Some(a)) => a,
        (None, None) => role_agent(roles, role),
    };
    let result: Option<serde_json::Value> = json(r.get(6)?);
    Ok(TaskView {
        relation: (r.get::<_, Option<String>>(12)?.as_deref() == Some("delegate"))
            .then_some(ThreadRelation::Delegate),
        parent_lane: r.get::<_, Option<String>>(13)?.map(LaneId),
        parent_run: r.get::<_, Option<String>>(14)?.map(RunId),
        children_summary: children_summary(c, &lane)?,
        parent_task: r.get::<_, Option<String>>(15)?.map(TaskId),
        id: TaskId(r.get(0)?),
        lane: LaneId(lane.clone()),
        origin_lane: r.get::<_, Option<String>>(2)?.map(LaneId),
        goal: r.get(3)?,
        status: wire_parse(&r.get::<_, String>(4)?).unwrap_or(TaskStatus::NeedsYou),
        attempt: session.as_ref().map_or(0, |s| s.0),
        node: session.map(|s| DeviceId(s.1)),
        agent,
        workdir: json(r.get(9)?),
        segments: segments(c, &lane)?,
        review_id: r.get::<_, Option<String>>(5)?.map(ReviewId),
        created_at: r.get(7)?,
        ended_at: r.get(8)?,
        result_summary: result
            .and_then(|v| v.get("summary").and_then(|s| s.as_str()).map(str::to_owned)),
    })
}

fn segments(c: &Connection, lane: &str) -> rusqlite::Result<Vec<ExecSegment>> {
    c.prepare_cached(
        "SELECT agent_json, node_id, slot, epoch, attempt, repo, branch, base_commit, head_commit,
                started_at, ended_at
         FROM exec_segments WHERE lane = ?1 ORDER BY started_at, id",
    )?
    .query_map([lane], |r| {
        let repo: Option<String> = r.get(5)?;
        Ok(ExecSegment {
            agent: agent_or_unknown(&r.get::<_, String>(0)?),
            node: DeviceId(r.get(1)?),
            slot: wire_parse(&r.get::<_, String>(2)?).unwrap_or(AgentSlot::Primary),
            epoch: r.get::<_, Option<i64>>(3)?.map(|e| e as Epoch),
            attempt: r.get(4)?,
            range: match repo {
                Some(repo) => Some(CommitRange {
                    repo,
                    branch: r.get(6)?,
                    base: r.get(7)?,
                    head: r.get(8)?,
                }),
                None => None,
            },
            started_at: r.get(9)?,
            ended_at: r.get(10)?,
        })
    })?
    .collect()
}

pub fn task(c: &Connection, id: &str, roles: &RoleTable) -> rusqlite::Result<Option<TaskView>> {
    let mut stmt = c.prepare_cached(&format!(
        "SELECT {TASK_COLS} FROM tasks t LEFT JOIN lanes l ON l.id = t.lane WHERE t.id = ?1"
    ))?;
    let mut rows = stmt.query([id])?;
    match rows.next()? {
        Some(r) => task_row(c, r, roles).map(Some),
        None => Ok(None),
    }
}

const TASK_OPEN: &str = "('queued', 'running', 'waiting', 'waiting_node', 'needs_you')";

pub fn tasks(
    c: &Connection,
    roles: &RoleTable,
    status: Option<TaskStatus>,
    open_only: bool,
    before: Option<&str>,
    limit: u32,
) -> rusqlite::Result<(Vec<TaskView>, Option<String>)> {
    let (bk, bid) = parse_cursor(before);
    let status = status.map(|s| crate::lane::wire_str(&s));
    let mut stmt = c.prepare_cached(&format!(
        "SELECT {TASK_COLS} FROM tasks t LEFT JOIN lanes l ON l.id = t.lane
         WHERE (?1 IS NULL OR t.status = ?1) AND (?2 = 0 OR t.status IN {TASK_OPEN})
           AND (?3 IS NULL OR (t.created_at, t.id) < (?3, ?4))
         ORDER BY t.created_at DESC, t.id DESC LIMIT ?5"
    ))?;
    let mut rows = stmt.query(params![status, open_only, bk, bid, i64::from(limit) + 1])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let v = task_row(c, r, roles)?;
        let k = v.created_at;
        let id = v.id.0.clone();
        out.push((v, k, id));
    }
    Ok(cursor_page(out, limit))
}

const REVIEW_COLS: &str =
    "id, handoff_id, lane, repo, branch, base_commit, head_commit, status, verdict,
    findings, task_id, created_at, changed_json, approval_id";

fn review_row(r: &Row<'_>) -> rusqlite::Result<ReviewView> {
    Ok(ReviewView {
        id: ReviewId(r.get(0)?),
        handoff_id: HandoffId(r.get(1)?),
        lane: LaneId(r.get(2)?),
        range: CommitRange {
            repo: r.get(3)?,
            branch: r.get(4)?,
            base: Some(r.get(5)?),
            head: Some(r.get(6)?),
        },
        status: wire_parse(&r.get::<_, String>(7)?).unwrap_or(ReviewStatus::Pending),
        verdict: r.get::<_, Option<String>>(8)?.and_then(|s| wire_parse(&s)),
        findings: r.get(9)?,
        task_id: r.get::<_, Option<String>>(10)?.map(TaskId),
        created_at: r.get(11)?,
        changed_during_review: serde_json::from_str(&r.get::<_, String>(12)?).unwrap_or_default(),
        approval_id: r.get::<_, Option<String>>(13)?.map(ApprovalId),
    })
}

pub fn review(c: &Connection, id: &str) -> rusqlite::Result<Option<ReviewView>> {
    c.prepare_cached(&format!("SELECT {REVIEW_COLS} FROM reviews WHERE id = ?1"))?
        .query_row([id], review_row)
        .optional()
}

pub fn reviews(
    c: &Connection,
    status: Option<ReviewStatus>,
    open_only: bool,
    before: Option<&str>,
    limit: u32,
) -> rusqlite::Result<(Vec<ReviewView>, Option<String>)> {
    let (bk, bid) = parse_cursor(before);
    let status = status.map(|s| crate::lane::wire_str(&s));
    let rows = c
        .prepare_cached(&format!(
            "SELECT {REVIEW_COLS} FROM reviews
             WHERE (?1 IS NULL OR status = ?1) AND (?2 = 0 OR status IN ('pending', 'running', 'paused'))
               AND (?3 IS NULL OR (created_at, id) < (?3, ?4))
             ORDER BY created_at DESC, id DESC LIMIT ?5"
        ))?
        .query_map(params![status, open_only, bk, bid, i64::from(limit) + 1], |r| {
            let v = review_row(r)?;
            let k = v.created_at;
            let id = v.id.0.clone();
            Ok((v, k, id))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(cursor_page(rows, limit))
}

pub fn progress(c: &Connection, lane: &str) -> rusqlite::Result<Option<ProgressView>> {
    c.prepare_cached(
        "SELECT lane, version, goal, done, next, constraints, updated_at, run_id FROM progress
         WHERE lane = ?1 ORDER BY version DESC LIMIT 1",
    )?
    .query_row([lane], |r| {
        Ok(ProgressView {
            lane: LaneId(r.get(0)?),
            version: r.get(1)?,
            goal: r.get(2)?,
            done: r.get(3)?,
            next: r.get(4)?,
            constraints: r.get(5)?,
            updated_at: r.get(6)?,
            updated_by: r.get::<_, Option<String>>(7)?.map(RunId),
        })
    })
    .optional()
}

// ---------------------------------------------------------------- projects

pub fn project(c: &Connection, id: &str) -> rusqlite::Result<Option<ProjectView>> {
    type ProjectRow = (
        String,
        String,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        Option<i64>,
        bool,
    );
    let row: Option<ProjectRow> = c
        .prepare_cached(
            "SELECT id, name, node_id, root_path, config_path, config_hash, config_json, config_error,
                    default_role, group_name, summary, archived_at, pinned
             FROM projects WHERE id = ?1",
        )?
        .query_row([id], |r| {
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
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
                r.get(12)?,
            ))
        })
        .optional()?;
    let Some((
        id,
        name,
        node,
        root,
        cpath,
        chash,
        cjson,
        cerr,
        role,
        group_name,
        summary,
        archived_at,
        pinned,
    )) = row
    else {
        return Ok(None);
    };
    let file: Option<ProjectFile> = json(cjson);
    let group = group_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            file.as_ref()
                .and_then(|f| f.group.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
    let node_id = node.map(DeviceId);
    let mut dirs = vec![ProjectDirView {
        path: root.clone(),
        node: node_id.clone(),
    }];
    let (actions, sources) = match &file {
        Some(f) => {
            for d in f.dirs.iter().skip(1) {
                dirs.push(ProjectDirView {
                    path: d.path.clone(),
                    node: node_id.clone(),
                });
            }
            let actions = f
                .actions
                .iter()
                .map(|a| ActionView {
                    id: a.id.clone(),
                    title: a.title.clone(),
                    node: a
                        .node
                        .clone()
                        .unwrap_or(ActionNodeSel::Keyword(ActionNodeKeyword::Seat)),
                    agent: matches!(a.run, ActionRun::Agent(_)),
                    confirm: a.confirm,
                })
                .collect();
            let sources = f.sources.iter().map(source_view).collect();
            (actions, sources)
        }
        None => (Vec::new(), Vec::new()),
    };
    let patrol: Option<(String, i64, Option<String>)> = c
        .prepare_cached(
            "SELECT status, started_at, summary FROM patrols WHERE project_id = ?1
             ORDER BY started_at DESC LIMIT 1",
        )?
        .query_row([&id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let next_due: Option<i64> = c
        .prepare_cached(
            "SELECT due_at FROM timers WHERE kind = 'patrol' AND project_id = ?1 AND status = 'active'",
        )?
        .query_row([&id], |r| r.get(0))
        .optional()?;
    let outbox_pending: i64 = c
        .prepare_cached(&format!(
            "SELECT COUNT(*) FROM outbox WHERE project_id = ?1 AND status IN {OUTBOX_OPEN}"
        ))?
        .query_row([&id], |r| r.get(0))?;
    let automations = crate::boot::automations::views_for_project(c, &id, file.as_ref())?;
    let mut views = file
        .as_ref()
        .map(|f| project_view_entries(&root, f))
        .unwrap_or_default();
    if !views
        .iter()
        .any(|v| v.id == crate::kb::ontology_view::KB_ONTOLOGY_VIEW_ID)
        && let Some(db_path) = c.path()
        && let Some(home_dir) = std::path::Path::new(db_path).parent()
    {
        let kb_db = home_dir.join("ut-kb.sqlite");
        let aliases: Vec<String> = file.as_ref().map(|f| f.aliases.clone()).unwrap_or_default();
        if kb_db.is_file()
            && crate::kb::ontology_view::has_project_ontology(&kb_db, &id, &name, &aliases)
        {
            views.insert(
                0,
                ProjectViewEntry {
                    id: crate::kb::ontology_view::KB_ONTOLOGY_VIEW_ID.into(),
                    title: crate::kb::ontology_view::KB_ONTOLOGY_VIEW_TITLE.into(),
                    kind: ProjectViewKind::HtmlFile,
                    target: "ut-kb://ontology".into(),
                    resolved_path: Some(kb_db.to_string_lossy().into_owned()),
                    health_path: None,
                    refresh_action: None,
                    start_action: None,
                },
            );
        }
    }
    let business_activity_7d = project_activity_7d(c, &id)?;
    let activity_7d = project_total_activity_7d(c, &id)?;
    let last_successful_status_at = c
        .query_row(
            "SELECT COALESCE(ended_at, started_at) FROM patrols
             WHERE project_id = ?1 AND status = 'ok' AND page_md IS NOT NULL
             ORDER BY started_at DESC LIMIT 1",
            [&id],
            |r| r.get::<_, Option<i64>>(0),
        )
        .optional()?
        .flatten();
    Ok(Some(ProjectView {
        id: ProjectId(id),
        name,
        group,
        dirs,
        config: ProjectConfigState {
            path: cpath,
            hash: chash,
            error: cerr,
        },
        patrol: PatrolView {
            status: match patrol.as_ref().map(|p| p.0.as_str()) {
                None => PatrolStatus::Never,
                Some("running") => PatrolStatus::Running,
                Some("ok") => PatrolStatus::Ok,
                Some(_) => PatrolStatus::Failed,
            },
            last_at: patrol.as_ref().map(|p| p.1),
            next_due_at: next_due,
            summary: patrol.and_then(|p| p.2),
        },
        actions,
        sources,
        automations,
        views,
        default_role: wire_parse(&role).unwrap_or(RoleName::Main),
        outbox_pending: outbox_pending.max(0) as u32,
        summary,
        business_activity_7d,
        activity_7d,
        last_successful_status_at,
        archived: archived_at.is_some(),
        pinned,
    }))
}

fn project_view_entries(root_path: &str, file: &ProjectFile) -> Vec<ProjectViewEntry> {
    let root = std::path::Path::new(root_path);
    let canonical_root = std::fs::canonicalize(root).ok();
    file.views
        .iter()
        .map(|spec| match spec {
            ProjectViewSpec::HtmlFile {
                id,
                title,
                path,
                refresh_action,
            } => {
                let resolved_path = if crate::config::project::validate_html_view_path(path).is_ok()
                {
                    let candidate = root.join(path.trim());
                    match (&canonical_root, std::fs::canonicalize(&candidate)) {
                        (Some(cr), Ok(cf)) if cf.starts_with(cr) && cf.is_file() => {
                            Some(cf.to_string_lossy().into_owned())
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                ProjectViewEntry {
                    id: id.clone(),
                    title: title.clone(),
                    kind: ProjectViewKind::HtmlFile,
                    target: path.clone(),
                    resolved_path,
                    health_path: None,
                    refresh_action: refresh_action.clone(),
                    start_action: None,
                }
            }
            ProjectViewSpec::LoopbackApp {
                id,
                title,
                url,
                health_path,
                start_action,
            } => ProjectViewEntry {
                id: id.clone(),
                title: title.clone(),
                kind: ProjectViewKind::LoopbackApp,
                target: url.clone(),
                resolved_path: None,
                health_path: health_path.clone(),
                refresh_action: None,
                start_action: start_action.clone(),
            },
        })
        .collect()
}

/// Owner's civil calendar offset (UTC+8): day buckets and briefing labels follow the owner's day,
/// not rolling 24 h windows.
pub const OWNER_UTC_OFFSET_MS: i64 = 8 * 3_600_000;

/// Days since the Unix epoch on the owner's (UTC+8) calendar.
pub fn owner_day(ts_ms: i64) -> i64 {
    (ts_ms + OWNER_UTC_OFFSET_MS).div_euclid(86_400_000)
}

/// `(year, month, day)` for days since the Unix epoch (Howard Hinnant's `civil_from_days`).
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// Briefing eyebrow date in the owner's calendar, e.g. `12 月 13 日 · 周日`.
pub fn cn_date_label(ts_ms: i64) -> String {
    const WEEKDAYS: [&str; 7] = ["周四", "周五", "周六", "周日", "周一", "周二", "周三"];
    let day = owner_day(ts_ms);
    let (_, m, d) = civil_from_days(day);
    format!("{m} 月 {d} 日 · {}", WEEKDAYS[day.rem_euclid(7) as usize])
}

/// Natural source label for briefings computed from the hub's live tables.
pub const BRIEFING_LIVE_SOURCE: &str = "实时汇总";

/// Older hubs stored internal tokens (`day-<n>`, `hub live state`) in `briefings`; show them as words.
fn sanitize_briefing(mut view: BriefingView) -> BriefingView {
    if view.date_label.trim().is_empty() || view.date_label.starts_with("day-") {
        view.date_label = cn_date_label(view.generated_at);
    }
    if view.source_label.trim().is_empty() || view.source_label == "hub live state" {
        view.source_label = BRIEFING_LIVE_SOURCE.to_owned();
    }
    view
}

/// Chinese label for an outbox status slug (wire values stay unchanged); same words the desktop
/// uses for `OutboxStatus`, so one state never has two names.
pub fn outbox_status_label(status: &str) -> &str {
    match status {
        "queued_unsent" => "待确认",
        "approved" => "已批待发",
        "rejected" => "已拒绝",
        "sending" => "发送中",
        "sent" => "已发出",
        "failed" => "发送失败",
        "awaiting_auth" => "等待授权",
        "expired" => "已过期",
        "unknown" => "结果不明",
        "invalidated" => "已失效",
        other => other,
    }
}

/// Chinese label for a patrol status slug.
pub fn patrol_status_label(status: &str) -> &str {
    match status {
        "running" => "进行中",
        "ok" => "已完成",
        "failed" => "失败",
        "skipped" => "已跳过",
        other => other,
    }
}

/// Per-day business activity for the last 7 owner-calendar days (oldest first, today last).
/// Runtime patrols and raw run heartbeats stay out of this signal.
fn project_activity_7d(c: &Connection, project: &str) -> rusqlite::Result<Vec<u16>> {
    let today = owner_day(crate::store::now_ms());
    let first_day = today - 6;
    let start = first_day * 86_400_000 - OWNER_UTC_OFFSET_MS;
    let mut counts = [0u16; 7];
    let mut stmt = c.prepare_cached(
        "SELECT occurred_at FROM project_events WHERE project_id = ?1 AND occurred_at >= ?2
         UNION ALL SELECT created_at FROM events WHERE project_id = ?1 AND created_at >= ?2
         UNION ALL SELECT created_at FROM outbox WHERE project_id = ?1 AND created_at >= ?2",
    )?;
    for row in stmt.query_map(params![project, start], |r| r.get::<_, i64>(0))? {
        let idx = owner_day(row?) - first_day;
        if (0..7).contains(&idx) {
            counts[idx as usize] = counts[idx as usize].saturating_add(1);
        }
    }
    Ok(counts.into())
}

/// Per-day broad project activity for the last 7 owner-calendar days.
/// This includes business events and maintenance/outbox activity used only for secondary UI hints.
fn project_total_activity_7d(c: &Connection, project: &str) -> rusqlite::Result<Vec<u16>> {
    let today = owner_day(crate::store::now_ms());
    let first_day = today - 6;
    let start = first_day * 86_400_000 - OWNER_UTC_OFFSET_MS;
    let mut counts = [0u16; 7];
    let mut stmt = c.prepare_cached(
        "SELECT occurred_at FROM project_events WHERE project_id = ?1 AND occurred_at >= ?2
         UNION ALL SELECT created_at FROM events WHERE project_id = ?1 AND created_at >= ?2
         UNION ALL SELECT created_at FROM outbox WHERE project_id = ?1 AND created_at >= ?2
         UNION ALL SELECT started_at FROM patrols WHERE project_id = ?1 AND started_at >= ?2",
    )?;
    for row in stmt.query_map(params![project, start], |r| r.get::<_, i64>(0))? {
        let idx = owner_day(row?) - first_day;
        if (0..7).contains(&idx) {
            counts[idx as usize] = counts[idx as usize].saturating_add(1);
        }
    }
    Ok(counts.into())
}

/// Every tool-edit diff recorded on a lane's run items, oldest first, folded into one payload. The
/// live workdir diff needs the node (`NodeCmd::GitDiff`); this is what the hub itself knows.
pub fn lane_tool_diff(c: &Connection, lane: &str) -> rusqlite::Result<DiffPayload> {
    let mut files: Vec<DiffFileStat> = Vec::new();
    let mut unified: Vec<String> = Vec::new();
    let mut complete = true;
    let mut stmt = c.prepare_cached(
        "SELECT tool_json FROM run_items WHERE lane = ?1 AND tool_json IS NOT NULL
         ORDER BY ts, id",
    )?;
    for row in stmt.query_map([lane], |r| r.get::<_, Option<String>>(0))? {
        let Some(tool) = json::<ToolCallView>(row?) else {
            continue;
        };
        let Some(diff) = tool.diff else { continue };
        if diff.files.is_empty() && diff.unified.as_deref().is_none_or(str::is_empty) {
            continue;
        }
        files.extend(diff.files);
        match diff.unified {
            Some(u) if !u.is_empty() => unified.push(u),
            _ => complete = false,
        }
    }
    Ok(DiffPayload {
        files,
        unified: (complete && !unified.is_empty()).then(|| unified.join("\n")),
        blob: None,
    })
}

fn public_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let prefix = if i + 3 <= chars.len() {
            chars[i..i + 3].iter().collect::<String>()
        } else {
            String::new()
        };
        if matches!(prefix.as_str(), "oc_" | "ou_" | "om_" | "pj_" | "pe_") {
            out.push_str("相关事项");
            i += 3;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '_' | '-'))
            {
                i += 1;
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.trim().to_owned()
}

fn concise_title(text: &str) -> String {
    let text = public_text(text);
    let mut prev: Option<char> = None;
    let mut iter = text.char_indices().peekable();
    let mut cut = text.len();
    while let Some((i, ch)) = iter.next() {
        let next = iter.peek().map(|&(_, c)| c);
        let is_break = match ch {
            '。' | '！' | '？' | '\n' => true,
            // ASCII `.` / `!` / `?` only end a sentence when followed by whitespace or EOF, so
            // version strings (`App2.0`, `v1.0.8`), decimals (`75.5`), filenames (`app.db`) and
            // MR refs (`!42`) are never chopped mid-token.
            '.' => {
                prev.is_some_and(|p| !p.is_whitespace() && p != '.')
                    && next.is_none_or(char::is_whitespace)
            }
            '!' | '?' => {
                prev.is_some_and(|p| !p.is_whitespace()) && next.is_none_or(char::is_whitespace)
            }
            _ => false,
        };
        if is_break {
            cut = i;
            break;
        }
        prev = Some(ch);
    }
    let first = &text[..cut];
    let mut chars: Vec<char> = first.trim().chars().take(48).collect();
    if chars.len() == 48
        && chars.last().is_some_and(|ch| ch.is_ascii_alphanumeric())
        && first
            .chars()
            .nth(48)
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
        && let Some(boundary) = chars.iter().rposition(|ch| ch.is_whitespace())
    {
        chars.truncate(boundary);
    }
    let title: String = chars.into_iter().collect();
    if title.is_empty() {
        "未命名事项".into()
    } else {
        title
    }
}

fn quote_if_distinct(raw: Option<String>, summary: &str, title: &str) -> Option<String> {
    let quote = raw
        .filter(|s| !s.trim().is_empty())
        .map(|s| public_text(&s))
        .filter(|s| !s.is_empty());
    quote.or_else(|| {
        (summary != title && summary.chars().count() > title.chars().count())
            .then(|| summary.to_owned())
    })
}

fn public_source(source: &str, fallback: &str) -> String {
    match source.to_ascii_lowercase().as_str() {
        s if s.starts_with("feishu") => "feishu".into(),
        s if s.starts_with("mail") || s.starts_with("email") => "email".into(),
        s if s.starts_with("github") => "github".into(),
        s if s.starts_with("gitlab") => "gitlab".into(),
        "owner" => "owner".into(),
        "agent" => "agent".into(),
        "kb" => "kb".into(),
        "patrol" => "patrol".into(),
        "outbox" => "outbox".into(),
        _ => fallback.into(),
    }
}

fn message_quote(c: &Connection, msg_ids_json: &str) -> rusqlite::Result<Option<String>> {
    let mut stmt = c.prepare_cached(
        "SELECT text FROM messages
         WHERE id IN (SELECT value FROM json_each(?1)) ORDER BY ts, id",
    )?;
    let texts: Vec<String> = stmt
        .query_map([msg_ids_json], |r| r.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;
    let quote = texts
        .into_iter()
        .map(|text| public_text(&text))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Ok((!quote.is_empty()).then_some(quote))
}

/// Title key for "same event": lowercase, no whitespace or punctuation.
fn title_key(title: &str) -> String {
    title
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The names a project's KB history may be filed under: id, name, slug, folder name.
pub fn project_kb_keys(
    c: &Connection,
    project: &str,
) -> rusqlite::Result<Option<crate::kb::timeline::ProjectKeys>> {
    let row: Option<(String, String, String, Option<String>)> = c
        .prepare_cached("SELECT name, slug, root_path, config_json FROM projects WHERE id = ?1")?
        .query_row([project], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    Ok(row.map(|(name, slug, root, config)| {
        let folder = std::path::Path::new(&root)
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        let aliases = config
            .as_deref()
            .map(crate::config::project::project_aliases)
            .unwrap_or_default();
        crate::kb::timeline::ProjectKeys::with_aliases(
            [project, name.as_str(), slug.as_str(), folder.as_str()],
            aliases.iter().map(String::as_str),
        )
    }))
}

/// Folds the project's KB history (already work-scoped by [`crate::kb::timeline`]) into its timeline:
/// same redaction as every other row, skipping what the timeline already shows (same KB key, or the
/// same time and title), newest first, `limit` in all.
pub fn merge_kb_events(
    events: &mut Vec<ProjectEventView>,
    project: &str,
    kb: Vec<crate::kb::timeline::KbEvent>,
    limit: u32,
) {
    let mut seen: std::collections::HashSet<(i64, String)> = events
        .iter()
        .map(|e| (e.occurred_at, title_key(&e.title)))
        .collect();
    let ids: std::collections::HashSet<String> = events.iter().map(|e| e.id.clone()).collect();
    for ev in kb {
        let id = format!("kb:{}", ev.key);
        if let Some(raw_id) = ev.key.strip_prefix("src:")
            && ids.contains(&crate::sources::kb_writer::project_event_id(raw_id))
        {
            continue;
        }
        let summary = public_text(&ev.summary);
        if summary.is_empty() || ids.contains(&id) {
            continue;
        }
        let raw_title = if ev.title.trim().is_empty() {
            summary.as_str()
        } else {
            ev.title.as_str()
        };
        let title = concise_title(&public_text(raw_title));
        if !seen.insert((ev.occurred_at, title_key(&title))) {
            continue;
        }
        // Historical KB `risk` / `blocker` entries are archival context, not live open blockers in
        // `ut.db`; keep them as `Note` so old KB entries cannot pin a project in "需关注" forever.
        let category = match ev.kind.to_ascii_lowercase().as_str() {
            "decision" | "commitment" => ProjectEventCategory::Decision,
            "progress" => ProjectEventCategory::Progress,
            "risk" | "blocker" | "note" => ProjectEventCategory::Note,
            "milestone" | "release" => ProjectEventCategory::Milestone,
            _ => ProjectEventCategory::External,
        };
        let source = match ev.kind.to_ascii_lowercase().as_str() {
            "feishu_mail" | "git_pr" | "git_issue" | "git_commit" | "git_activity" => {
                ev.kind.to_ascii_lowercase()
            }
            _ => "kb".into(),
        };
        events.push(ProjectEventView {
            can_reassign: false,
            id,
            project_id: Some(ProjectId(project.to_owned())),
            category,
            quote: quote_if_distinct(ev.quote.map(|q| public_text(&q)), &summary, &title),
            title,
            summary,
            source,
            occurred_at: ev.occurred_at,
            thread_id: None,
            outbox_id: None,
            source_path: ev.source_path,
            source_url: ev.source_url,
        });
    }
    events.sort_by(|a, b| {
        b.occurred_at
            .cmp(&a.occurred_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    events.truncate(limit as usize);
}

pub fn project_events(
    c: &Connection,
    project: Option<&str>,
    limit: u32,
) -> rusqlite::Result<Vec<ProjectEventView>> {
    use std::collections::HashSet;

    // For the unassigned inbox (`project = None`), hide `project_events` rows that are already
    // surfaced prominently at the top of Today as active `WaitingKind::MailDeadline` cards, so
    // one mail never appears twice on the same screen.
    let mut active_waiting_mail_pe_ids: HashSet<String> = HashSet::new();
    if project.is_none() {
        let mut wstmt = c.prepare_cached(
            "SELECT meta_json FROM events
             WHERE source = 'email' AND state = 'open' AND level IN ('reply', 'decide')",
        )?;
        for row in wstmt.query_map([], |r| r.get::<_, Option<String>>(0))? {
            if let Some(raw) = row?
                && let Ok(meta) =
                    serde_json::from_str::<crate::sources::mail_lifecycle::MailEventMeta>(&raw)
            {
                if let Some(pe_id) = meta.unassigned_event_id {
                    active_waiting_mail_pe_ids.insert(pe_id);
                }
                if !meta.mail_id.is_empty() {
                    active_waiting_mail_pe_ids.insert(crate::sources::kb_writer::project_event_id(
                        &format!("feishu:mail:{}", meta.mail_id),
                    ));
                }
            }
        }
    }

    let mut out = Vec::new();
    let mut seen_pe_ids: HashSet<String> = HashSet::new();
    let mut stmt = c.prepare_cached(
        "SELECT id, project_id, category, title, summary, source, occurred_at, thread_id, outbox_id,
                quote, source_path, source_url
         FROM project_events
         WHERE dismissed_at IS NULL
           AND ((?1 IS NULL AND project_id IS NULL) OR project_id = ?1)
           AND lower(source) <> 'sdlc_item'
         ORDER BY occurred_at DESC, created_at DESC, id DESC LIMIT ?2",
    )?;
    for row in stmt.query_map(params![project, i64::from(limit)], |r| {
        let id: String = r.get(0)?;
        let raw_title: String = r.get(3)?;
        let summary = public_text(&r.get::<_, String>(4)?);
        let title = concise_title(if raw_title.trim().is_empty() {
            &summary
        } else {
            &raw_title
        });
        let quote = quote_if_distinct(r.get(9)?, &summary, &title);
        Ok(ProjectEventView {
            can_reassign: false,
            id,
            project_id: r.get::<_, Option<String>>(1)?.map(ProjectId),
            category: wire_parse(&r.get::<_, String>(2)?).unwrap_or(ProjectEventCategory::Other),
            title,
            summary,
            source: public_source(&r.get::<_, String>(5)?, "owner"),
            occurred_at: r.get(6)?,
            thread_id: r.get::<_, Option<String>>(7)?.map(LaneId),
            outbox_id: r.get::<_, Option<String>>(8)?.map(OutboxId),
            quote,
            source_path: r.get(10)?,
            source_url: r.get(11)?,
        })
    })? {
        let item = row?;
        if active_waiting_mail_pe_ids.contains(&item.id) {
            continue;
        }
        seen_pe_ids.insert(item.id.clone());
        out.push(item);
    }

    // The legacy event ledger is also part of the project timeline; for the unassigned queue
    // (`project = None`), surface only still-open/seen events so settled or dismissed items do not
    // linger asking to be filed into a project. Mail lifecycle rows (`source = 'email'`) are
    // deduplicated against both `WaitingKind::MailDeadline` (for `project = None`) and their
    // canonical `project_events` row (`pe_src_*`) so one email never renders twice.
    let mut stmt = c.prepare_cached(
        "SELECT id, project_id, kind, summary, source, msg_ids_json, created_at, level, meta_json, state, ref,
                domain = 'work' AND source = 'feishu'
         FROM events
         WHERE (?1 IS NULL AND project_id IS NULL AND state IN ('open', 'seen')) OR project_id = ?1
         ORDER BY created_at DESC LIMIT ?2",
    )?;
    for row in stmt.query_map(params![project, i64::from(limit)], |r| {
        let id: i64 = r.get(0)?;
        let project_id: Option<String> = r.get(1)?;
        let kind: String = r.get(2)?;
        let raw_summary: String = r.get(3)?;
        let raw_source: String = r.get(4)?;
        let msg_ids_json: String = r.get(5)?;
        let created_at: i64 = r.get(6)?;
        let level: String = r.get(7)?;
        let meta_raw: Option<String> = r.get(8)?;
        let state: String = r.get(9)?;
        let ev_ref: String = r.get(10)?;
        Ok((
            id,
            project_id,
            kind,
            raw_summary,
            raw_source,
            msg_ids_json,
            created_at,
            level,
            meta_raw,
            state,
            ev_ref,
            r.get::<_, bool>(11)?,
        ))
    })? {
        let (
            id,
            project_id,
            kind,
            raw_summary,
            raw_source,
            msg_ids_json,
            created_at,
            level,
            meta_raw,
            state,
            ev_ref,
            work_message,
        ) = row?;
        if raw_source == "email" {
            if project.is_none() && matches!(level.as_str(), "reply" | "decide") {
                continue;
            }
            // Deduplicate triage-created email events (`meta_json IS NULL`, `ref = <message_id>`)
            // against their canonical `project_events` row (`pe_src_<hash("feishu:mail:<id>")>`).
            if !ev_ref.is_empty()
                && seen_pe_ids.contains(&crate::sources::kb_writer::project_event_id(&format!(
                    "feishu:mail:{ev_ref}"
                )))
            {
                continue;
            }
            if let Some(meta) = meta_raw.as_deref().and_then(|s| {
                serde_json::from_str::<crate::sources::mail_lifecycle::MailEventMeta>(s).ok()
            }) {
                let linked_pe_seen = meta
                    .unassigned_event_id
                    .as_deref()
                    .is_some_and(|pe| seen_pe_ids.contains(pe))
                    || (!meta.mail_id.is_empty()
                        && seen_pe_ids.contains(&crate::sources::kb_writer::project_event_id(
                            &format!("feishu:mail:{}", meta.mail_id),
                        )));
                if linked_pe_seen {
                    continue;
                }
            }
        }
        // Resolved or dropped risk events are historical records, not active blockers.
        let is_open_event = matches!(state.as_str(), "open" | "seen");
        let category = match kind.as_str() {
            "decision" => ProjectEventCategory::Decision,
            "progress" => ProjectEventCategory::Progress,
            "risk" if is_open_event => ProjectEventCategory::Blocker,
            "risk" if state == "done" => ProjectEventCategory::Progress,
            "risk" => ProjectEventCategory::Note,
            "commitment" => ProjectEventCategory::Decision,
            _ => ProjectEventCategory::External,
        };
        let summary = public_text(&raw_summary);
        let title = concise_title(&summary);
        let quote = message_quote(c, &msg_ids_json)?;
        out.push(ProjectEventView {
            can_reassign: work_message,
            id: format!("event:{id}"),
            project_id: project_id.map(ProjectId),
            category,
            title: title.clone(),
            summary: summary.clone(),
            source: public_source(&raw_source, "feishu"),
            occurred_at: created_at,
            thread_id: None,
            outbox_id: None,
            quote: quote_if_distinct(quote, &summary, &title),
            source_path: None,
            source_url: None,
        });
    }
    // Outbound rows belong on a project's timeline only when linked to that project; ad-hoc
    // non-project sends (e.g. DMs or self-tests) are handled in Outbox/Waiting and must not pile
    // up in the "未归项事件" inbox.
    if let Some(pid) = project {
        let mut stmt = c.prepare_cached(
            "SELECT id, project_id, target_display, status, body, updated_at FROM outbox
             WHERE project_id = ?1
             ORDER BY updated_at DESC LIMIT ?2",
        )?;
        for row in stmt.query_map(params![pid, i64::from(limit)], |r| {
            let id: String = r.get(0)?;
            let target = public_text(&r.get::<_, String>(2)?);
            let status: String = r.get(3)?;
            let summary = format!("外发状态：{}", outbox_status_label(&status));
            Ok(ProjectEventView {
                can_reassign: false,
                id: format!("outbox:{id}"),
                project_id: r.get::<_, Option<String>>(1)?.map(ProjectId),
                category: ProjectEventCategory::Outbox,
                title: concise_title(&format!("外发 · {target}")),
                summary,
                source: "outbox".into(),
                occurred_at: r.get(5)?,
                thread_id: None,
                outbox_id: Some(OutboxId(id)),
                quote: quote_if_distinct(r.get(4)?, "", ""),
                source_path: None,
                source_url: None,
            })
        })? {
            out.push(row?);
        }
    }
    let mut stmt = c.prepare_cached(
        "SELECT id, project_id, status, COALESCE(summary, ''), page_md, error, COALESCE(ended_at, started_at)
         FROM patrols WHERE (?1 IS NULL AND project_id IS NULL) OR project_id = ?1
         ORDER BY started_at DESC LIMIT ?2",
    )?;
    for row in stmt.query_map(params![project, i64::from(limit)], |r| {
        let id: i64 = r.get(0)?;
        let status: String = r.get(2)?;
        let raw_summary: String = r.get(3)?;
        let summary = if raw_summary.trim().is_empty() {
            format!("巡检状态：{}", patrol_status_label(&status))
        } else {
            public_text(&raw_summary)
        };
        let title = concise_title(&summary);
        let page_md: Option<String> = r.get(4)?;
        let error: Option<String> = r.get(5)?;
        let raw_quote = page_md
            .filter(|body| body.chars().count() > summary.chars().count())
            .or(error.filter(|body| !body.trim().is_empty()));
        Ok(ProjectEventView {
            can_reassign: false,
            id: format!("patrol:{id}"),
            project_id: r.get::<_, Option<String>>(1)?.map(ProjectId),
            category: ProjectEventCategory::Patrol,
            title: title.clone(),
            summary: summary.clone(),
            source: "patrol".into(),
            occurred_at: r.get(6)?,
            thread_id: None,
            outbox_id: None,
            quote: quote_if_distinct(raw_quote, &summary, &title),
            source_path: None,
            source_url: None,
        })
    })? {
        out.push(row?);
    }
    out.sort_by(|a, b| {
        b.occurred_at
            .cmp(&a.occurred_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    out.truncate(limit as usize);
    Ok(out)
}

#[derive(Default)]
struct BriefingFacts {
    must_reply: u32,
    waiting_projects: Vec<String>,
    blockers: Vec<String>,
    active_24h: Vec<(String, i64, Option<String>)>,
    active_7d: Vec<(String, i64, Option<String>)>,
    unassigned_events: u32,
}

fn distinct_names(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for name in names
        .into_iter()
        .map(|name| public_text(&name))
        .filter(|name| !name.is_empty())
    {
        if !out.iter().any(|existing| existing == &name) {
            out.push(name);
        }
    }
    out
}

fn quoted_names(names: &[String], max: usize) -> String {
    let names = names
        .iter()
        .take(max)
        .map(|name| format!("「{name}」"))
        .collect::<Vec<_>>();
    match names.as_slice() {
        [] => "暂无具体项目".into(),
        [one] => one.clone(),
        _ => format!("{}等", names.join("、")),
    }
}

fn latest_patrol_verdict(c: &Connection, project_id: &str) -> rusqlite::Result<Option<String>> {
    c.prepare_cached(
        "SELECT status, COALESCE(summary, error, '') FROM patrols
         WHERE project_id = ?1 ORDER BY started_at DESC LIMIT 1",
    )?
    .query_row([project_id], |r| {
        let status: String = r.get(0)?;
        let detail: String = r.get(1)?;
        let status = patrol_status_label(&status);
        Ok(if detail.trim().is_empty() {
            status.to_owned()
        } else {
            format!("{status}：{}", concise_title(&detail))
        })
    })
    .optional()
}

fn briefing_facts(c: &Connection, now: i64) -> rusqlite::Result<BriefingFacts> {
    let pending_approvals: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM approvals
             WHERE status = 'pending' AND (snoozed_until IS NULL OR snoozed_until <= ?1)",
            [now],
            |r| r.get(0),
        )
        .or_else(|_| {
            c.query_row(
                "SELECT COUNT(*) FROM approvals WHERE status = 'pending'",
                [],
                |r| r.get(0),
            )
        })?;
    let other_must_reply: i64 = c.query_row(
        "SELECT
           (SELECT COUNT(*) FROM outbox
              WHERE status IN ('queued_unsent', 'awaiting_auth', 'failed', 'unknown')
                AND (status <> 'queued_unsent' OR approval_id IS NULL))
         + (SELECT COUNT(*) FROM tasks WHERE status = 'needs_you')
         + (SELECT COUNT(*) FROM deliveries WHERE status = 'pending' AND COALESCE(commit_sha, '') <> 'triage')
         + (SELECT COUNT(*) FROM events
              WHERE source = 'email' AND state = 'open' AND level IN ('reply', 'decide'))",
        [],
        |r| r.get(0),
    )?;
    let must_reply = pending_approvals + other_must_reply;
    let mut waiting_projects = Vec::new();
    let mut stmt = c.prepare_cached(
        "SELECT p.name FROM approvals a
         LEFT JOIN lanes l ON l.id = a.origin_lane
         LEFT JOIN projects p ON p.id = l.project_id
         WHERE a.status = 'pending'
         UNION ALL
         SELECT p.name FROM outbox o
         LEFT JOIN projects p ON p.id = o.project_id
         WHERE o.status IN ('queued_unsent', 'awaiting_auth', 'failed', 'unknown')
         ORDER BY 1 LIMIT 8",
    )?;
    for row in stmt.query_map([], |r| r.get::<_, Option<String>>(0))? {
        if let Some(name) = row? {
            waiting_projects.push(name);
        }
    }

    let mut blockers = Vec::new();
    let mut stmt = c.prepare_cached(
        "SELECT COALESCE(p.name, '强时效邮件'), e.summary FROM events e
         LEFT JOIN projects p ON p.id = e.project_id
         WHERE e.state = 'open' AND (e.kind IN ('risk', 'deadline') OR (e.source = 'email' AND e.silent_consent = 1))
         ORDER BY e.silent_consent DESC, COALESCE(e.due_at, e.created_at) ASC LIMIT 4",
    )?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (name, summary) = row?;
        blockers.push(format!(
            "{}：{}",
            public_text(&name),
            concise_title(&summary)
        ));
    }
    let mut stmt = c.prepare_cached(
        "SELECT p.name, COALESCE(pa.summary, pa.error, '巡检失败') FROM patrols pa
         JOIN projects p ON p.id = pa.project_id
         WHERE pa.status = 'failed'
           AND pa.id = (SELECT p2.id FROM patrols p2 WHERE p2.project_id = pa.project_id ORDER BY p2.started_at DESC LIMIT 1)
         ORDER BY pa.started_at DESC LIMIT 4",
    )?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (name, summary) = row?;
        blockers.push(format!(
            "{}巡检失败：{}",
            public_text(&name),
            concise_title(&summary)
        ));
    }

    let mut active_24h = Vec::new();
    let mut active_7d = Vec::new();
    let mut stmt = c.prepare_cached(
        "SELECT p.id, p.name,
           (SELECT COUNT(*) FROM project_events e WHERE e.project_id = p.id AND e.occurred_at >= ?1)
         + (SELECT COUNT(*) FROM events e WHERE e.project_id = p.id AND e.created_at >= ?1)
         + (SELECT COUNT(*) FROM patrols x WHERE x.project_id = p.id AND COALESCE(x.ended_at, x.started_at) >= ?1)
         + (SELECT COUNT(*) FROM runs r JOIN lanes l ON l.id = r.lane WHERE l.project_id = p.id AND r.started_at >= ?1)
         + (SELECT COUNT(*) FROM outbox o WHERE o.project_id = p.id AND o.created_at >= ?1),
           (SELECT COUNT(*) FROM project_events e WHERE e.project_id = p.id AND e.occurred_at >= ?2)
         + (SELECT COUNT(*) FROM events e WHERE e.project_id = p.id AND e.created_at >= ?2)
         + (SELECT COUNT(*) FROM patrols x WHERE x.project_id = p.id AND COALESCE(x.ended_at, x.started_at) >= ?2)
         + (SELECT COUNT(*) FROM runs r JOIN lanes l ON l.id = r.lane WHERE l.project_id = p.id AND r.started_at >= ?2)
         + (SELECT COUNT(*) FROM outbox o WHERE o.project_id = p.id AND o.created_at >= ?2)
         FROM projects p WHERE p.archived_at IS NULL ORDER BY 3 DESC, 4 DESC, p.name LIMIT 8",
    )?;
    let day = 86_400_000;
    for row in stmt.query_map(params![now - day, now - 7 * day], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })? {
        let (id, name, count_24h, count_7d) = row?;
        let verdict = latest_patrol_verdict(c, &id)?;
        if count_24h > 0 {
            active_24h.push((name.clone(), count_24h, verdict.clone()));
        }
        if count_7d > 0 {
            active_7d.push((name, count_7d, verdict));
        }
    }
    let unassigned_events: i64 = c.query_row(
        "SELECT COUNT(*) FROM events WHERE project_id IS NULL AND state = 'open'",
        [],
        |r| r.get(0),
    )?;
    Ok(BriefingFacts {
        must_reply: must_reply.max(0) as u32,
        waiting_projects: distinct_names(waiting_projects),
        blockers,
        active_24h,
        active_7d,
        unassigned_events: unassigned_events.max(0) as u32,
    })
}

pub(crate) fn synthesize_briefing(
    c: &Connection,
    generated_at: i64,
) -> rusqlite::Result<BriefingView> {
    synthesize_briefing_in_tz(c, generated_at, &crate::soul::owner_timezone())
}

pub(crate) fn synthesize_briefing_in_tz(
    c: &Connection,
    generated_at: i64,
    tz: &jiff::tz::TimeZone,
) -> rusqlite::Result<BriefingView> {
    let facts = briefing_facts(c, generated_at)?;
    let mut clauses = Vec::new();
    if facts.must_reply > 0 {
        clauses.push(format!(
            "待你处理 {} 项审批、外发或任务，涉及{}",
            facts.must_reply,
            quoted_names(&facts.waiting_projects, 3)
        ));
    } else {
        clauses.push("当前没有待你处理的审批或外发草稿".into());
    }
    if facts.blockers.is_empty() {
        clauses.push("暂无开放阻塞或失败巡检".into());
    } else {
        clauses.push(format!(
            "阻塞与巡检告警：{}",
            facts
                .blockers
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join("；")
        ));
    }
    if facts.active_24h.is_empty() && facts.active_7d.is_empty() {
        clauses.push("近24小时与近7日暂无项目活动".into());
    } else {
        let today = facts
            .active_24h
            .iter()
            .map(|(name, _, _)| name.clone())
            .collect::<Vec<_>>();
        let week = facts
            .active_7d
            .iter()
            .map(|(name, _, _)| name.clone())
            .collect::<Vec<_>>();
        let mut activity = if today.is_empty() {
            format!("近7日活跃项目有{}", quoted_names(&week, 3))
        } else {
            format!(
                "近24小时{}有更新，近7日活跃项目包括{}",
                quoted_names(&today, 3),
                quoted_names(&week, 3)
            )
        };
        if let Some((name, _, Some(verdict))) =
            facts.active_24h.first().or_else(|| facts.active_7d.first())
        {
            activity.push_str(&format!(
                "；{}最近巡检{}",
                public_text(name),
                public_text(verdict)
            ));
        }
        clauses.push(activity);
    }
    if facts.unassigned_events > 0 {
        clauses.push(format!(
            "另有 {} 条外部群动态待归入项目",
            facts.unassigned_events
        ));
    }
    let wl = crate::soul::get_water_level(c);
    let water_level = crate::soul::water_level_view(&wl, generated_at, tz);
    let dream_diff = crate::soul::latest_active_dream_diff(c, generated_at)
        .map(|d| crate::soul::dream_diff_to_view(&d, None));
    let buffered_night_count = crate::soul::buffered_morning_count(c);
    // Keep Today briefing work-scoped so personal-domain few-shot bodies never bleed in (§读5.1).
    let learned_recent = crate::soul::list_learned_items(
        c,
        Some(ut_protocol::api::views::LearningDomainView::Work),
        false,
        5,
    )
    .unwrap_or_default();

    let (verdict, whisper) = if wl.is_rest() {
        // DESIGN §寸6: in 省心 mode, keep the morning briefing calm & short (only must-reply + blockers).
        let mut slim = Vec::new();
        slim.push(format!("省心中 · 第 {} 天", water_level.days_in_rest));
        if facts.must_reply > 0 {
            slim.push(format!(
                "待你处理 {} 项，涉及{}",
                facts.must_reply,
                quoted_names(&facts.waiting_projects, 3)
            ));
        } else {
            slim.push("暂无待你处理的事项".into());
        }
        if !facts.blockers.is_empty() {
            slim.push(format!(
                "告警：{}",
                facts
                    .blockers
                    .iter()
                    .take(2)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("；")
            ));
        }
        let hint = if water_level.days_in_rest >= 3 {
            Some("省心已满 3 天，随时可回常态；不回复则继续保持。".to_owned())
        } else if buffered_night_count > 0 {
            Some(format!("夜间暂存了 {buffered_night_count} 条非紧急提醒。"))
        } else {
            None
        };
        (slim.join("；"), hint)
    } else {
        if buffered_night_count > 0 {
            clauses.push(format!("夜里暂存了 {buffered_night_count} 条提醒"));
        }
        let hint = dream_diff.as_ref().map(|d| d.summary_line.clone());
        (clauses.join("；"), hint)
    };

    Ok(BriefingView {
        date_label: cn_date_label(generated_at),
        generated_at,
        verdict,
        must_reply_count: facts.must_reply,
        source_label: BRIEFING_LIVE_SOURCE.into(),
        whisper,
        water_level: Some(water_level),
        dream_diff,
        buffered_night_count,
        learned_recent,
    })
}

pub fn today_briefing(c: &Connection) -> rusqlite::Result<Option<BriefingView>> {
    today_briefing_in_tz(c, &crate::soul::owner_timezone())
}

pub fn today_briefing_in_tz(
    c: &Connection,
    tz: &jiff::tz::TimeZone,
) -> rusqlite::Result<Option<BriefingView>> {
    // The persisted row is an audit trail. Re-synthesize on every read so stale rows and the old
    // empty-state boilerplate cannot hide live approvals, patrols, or project activity.
    Ok(Some(sanitize_briefing(synthesize_briefing_in_tz(
        c,
        crate::store::now_ms(),
        tz,
    )?)))
}

fn source_view(s: &SourceSpec) -> SourceView {
    let (id, kind, display) = match s {
        SourceSpec::Github { id, repo, .. } => (id, "github", repo.clone()),
        SourceSpec::Gitlab { id, project, .. } => (id, "gitlab", project.clone()),
        SourceSpec::FeishuChat { id, chat } => (id, "feishu_chat", chat.clone()),
        SourceSpec::EmailLabel { id, label, .. } => (id, "email_label", label.clone()),
    };
    SourceView {
        id: id.clone(),
        kind: kind.to_owned(),
        display,
    }
}

pub fn projects(c: &Connection) -> rusqlite::Result<Vec<ProjectView>> {
    projects_by_archived(c, false)
}

pub fn projects_by_archived(c: &Connection, archived: bool) -> rusqlite::Result<Vec<ProjectView>> {
    let sql = if archived {
        "SELECT id FROM projects WHERE archived_at IS NOT NULL ORDER BY archived_at DESC, name"
    } else {
        "SELECT id FROM projects WHERE archived_at IS NULL ORDER BY name"
    };
    let ids: Vec<String> = c
        .prepare_cached(sql)?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(p) = project(c, &id)? {
            out.push(p);
        }
    }
    Ok(out)
}

/// Latest good status page.
pub fn project_status(
    c: &Connection,
    id: &str,
    roles: &RoleTable,
) -> rusqlite::Result<Option<ProjectStatusPage>> {
    c.prepare_cached(
        "SELECT ended_at, started_at, page_md, sources_read_json, agent_json FROM patrols
         WHERE project_id = ?1 AND status = 'ok' AND page_md IS NOT NULL
         ORDER BY started_at DESC LIMIT 1",
    )?
    .query_row([id], |r| {
        Ok(ProjectStatusPage {
            project_id: ProjectId(id.to_owned()),
            generated_at: r.get::<_, Option<i64>>(0)?.unwrap_or(r.get(1)?),
            markdown: r.get(2)?,
            sources_read: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
            agent: r
                .get::<_, Option<String>>(4)?
                .map(|a| agent_or_unknown(&a))
                .unwrap_or_else(|| role_agent(roles, RoleName::Patrol)),
        })
    })
    .optional()
}

// ---------------------------------------------------------------- seat, devices, nodes

/// Live facts about a node that only the hub's memory knows (the node link fills them in).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeLive {
    pub online: bool,
    pub running_sessions: u32,
    /// Opened ahead of a run and idle (warm main lane).
    pub warm_sessions: u32,
    pub last_heartbeat: Option<TsMs>,
}

/// Agent a role resolves to (first candidate for `other_than_producer`).
pub fn role_agent(roles: &RoleTable, role: RoleName) -> AgentSpec {
    let r = roles.resolve(role);
    AgentSpec {
        agent: match r.agent {
            AgentChoice::Fixed(a) => a,
            AgentChoice::OtherThanProducer(o) => o
                .other_than_producer
                .first()
                .cloned()
                .unwrap_or_else(|| AgentId("agy".into())),
        },
        model: r.model,
        thinking: None,
    }
}

pub fn seat(
    c: &Connection,
    roles: &RoleTable,
    live: &dyn Fn(&DeviceId) -> NodeLive,
) -> rusqlite::Result<SeatView> {
    type SeatRow = (
        i64,
        String,
        String,
        Option<String>,
        String,
        String,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let row: Option<SeatRow> = c
        .prepare_cached(
            "SELECT epoch, phase, blocked_on_json, holder_node, slot, agent_json, since, target_node,
                    target_slot, target_reason, last_handoff_id
             FROM seat WHERE role = 'main'",
        )?
        .query_row([], |r| {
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
                r.get(9)?,
                r.get(10)?,
            ))
        })
        .optional()?;
    let preferred = preferred_node(c, live)?;
    let Some((epoch, phase, blocked, holder, slot, agent, since, tnode, tslot, treason, last)) =
        row
    else {
        return Ok(SeatView {
            epoch: 0,
            phase: SeatPhase::Vacant,
            holder: None,
            holder_name: None,
            on_preferred: false,
            slot: AgentSlot::Primary,
            agent: role_agent(roles, RoleName::Main),
            since: 0,
            target: None,
            last_handoff: None,
            waiting_on_preferred: Vec::new(),
            blocked_on: Vec::new(),
        });
    };
    let holder_name = match &holder {
        Some(h) => c
            .prepare_cached("SELECT name FROM devices WHERE id = ?1")?
            .query_row([h], |r| r.get(0))
            .optional()?,
        None => None,
    };
    let on_preferred = holder.is_some() && holder == preferred.as_ref().map(|p| p.0.clone());
    Ok(SeatView {
        epoch: epoch as Epoch,
        phase: wire_parse(&phase).unwrap_or(SeatPhase::Vacant),
        holder: holder.map(DeviceId),
        holder_name,
        on_preferred,
        slot: wire_parse(&slot).unwrap_or(AgentSlot::Primary),
        agent: agent_or_unknown(&agent),
        since,
        target: match (tnode, tslot) {
            (Some(n), Some(s)) => Some(SeatTarget {
                node: DeviceId(n),
                slot: wire_parse(&s).unwrap_or(AgentSlot::Primary),
                reason: treason.unwrap_or_default(),
            }),
            _ => None,
        },
        last_handoff: last.map(HandoffId),
        // Files only on the preferred node are recorded per segment; the seat view lists none until the
        // handoff text names them (filled by the seat module when it writes exec_segments).
        waiting_on_preferred: Vec::new(),
        blocked_on: serde_json::from_str(&blocked).unwrap_or_default(),
    })
}

/// Online node with the smallest `seat_rank` (ties by id, Q12).
fn preferred_node(
    c: &Connection,
    live: &dyn Fn(&DeviceId) -> NodeLive,
) -> rusqlite::Result<Option<DeviceId>> {
    let ids: Vec<String> = c
        .prepare_cached(
            "SELECT id FROM devices WHERE role = 'node' AND removed_at IS NULL AND seat_rank IS NOT NULL
             ORDER BY seat_rank, id",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(ids.into_iter().map(DeviceId).find(|d| live(d).online))
}

const DEVICE_COLS: &str =
    "id, name, platform, role, created_at, last_seen, last_ip_masked, seat_rank,
    max_parallel, probes_json";

fn versions(c: &Connection, device: &str) -> rusqlite::Result<Vec<VersionReport>> {
    // Latest report per component.
    c.prepare_cached(
        "SELECT component, version, commit_sha, build_seq, built_at, target, externals_json
         FROM version_reports v WHERE device_id = ?1
           AND reported_at = (SELECT MAX(reported_at) FROM version_reports w
                              WHERE w.device_id = v.device_id AND w.component = v.component)
         ORDER BY component",
    )?
    .query_map([device], |r| {
        Ok(VersionReport {
            component: wire_parse(&r.get::<_, String>(0)?).unwrap_or(Component::Node),
            version: r.get(1)?,
            commit: r.get(2)?,
            build_seq: r.get::<_, Option<i64>>(3)?.map(|v| v as u64),
            built_at: r.get(4)?,
            target: r.get(5)?,
            externals: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default(),
        })
    })?
    .collect()
}

fn device_row(c: &Connection, r: &Row<'_>) -> rusqlite::Result<DeviceView> {
    let id: String = r.get(0)?;
    Ok(DeviceView {
        versions: versions(c, &id)?,
        id: DeviceId(id),
        name: r.get(1)?,
        platform: r.get(2)?,
        role: wire_parse(&r.get::<_, String>(3)?).unwrap_or(DeviceRole::Client),
        created_at: r.get(4)?,
        last_seen: r.get(5)?,
        ip_masked: r.get(6)?,
    })
}

/// `None` also for removed devices: the stream turns that into a delete.
pub fn device(c: &Connection, id: &str) -> rusqlite::Result<Option<DeviceView>> {
    let mut stmt = c.prepare_cached(&format!(
        "SELECT {DEVICE_COLS} FROM devices WHERE id = ?1 AND removed_at IS NULL"
    ))?;
    let mut rows = stmt.query([id])?;
    match rows.next()? {
        Some(r) => device_row(c, r).map(Some),
        None => Ok(None),
    }
}

pub fn devices(c: &Connection) -> rusqlite::Result<Vec<DeviceView>> {
    let mut stmt = c.prepare_cached(&format!(
        "SELECT {DEVICE_COLS} FROM devices WHERE removed_at IS NULL ORDER BY created_at"
    ))?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(device_row(c, r)?);
    }
    Ok(out)
}

fn node_row(r: &Row<'_>, live: &dyn Fn(&DeviceId) -> NodeLive) -> rusqlite::Result<NodeView> {
    let id = DeviceId(r.get(0)?);
    let l = live(&id);
    Ok(NodeView {
        name: r.get(1)?,
        online: l.online,
        seat_rank: r.get::<_, Option<i64>>(7)?.map(|v| v as u32),
        agents: json(r.get(9)?).unwrap_or_default(),
        running_sessions: l.running_sessions,
        warm_sessions: l.warm_sessions,
        max_parallel: r.get::<_, Option<i64>>(8)?.map(|v| v as u32),
        last_heartbeat: l.last_heartbeat,
        device_id: id,
    })
}

pub fn node(
    c: &Connection,
    id: &str,
    live: &dyn Fn(&DeviceId) -> NodeLive,
) -> rusqlite::Result<Option<NodeView>> {
    c.prepare_cached(&format!(
        "SELECT {DEVICE_COLS} FROM devices WHERE id = ?1 AND role = 'node' AND removed_at IS NULL"
    ))?
    .query_row([id], |r| node_row(r, live))
    .optional()
}

pub fn nodes(
    c: &Connection,
    live: &dyn Fn(&DeviceId) -> NodeLive,
) -> rusqlite::Result<Vec<NodeView>> {
    c.prepare_cached(&format!(
        "SELECT {DEVICE_COLS} FROM devices WHERE role = 'node' AND removed_at IS NULL
         ORDER BY seat_rank IS NULL, seat_rank, id"
    ))?
    .query_map([], |r| node_row(r, live))?
    .collect()
}

// ---------------------------------------------------------------- waiting, roles

/// 「等你 N」, computed by the hub so every surface shows the same N (README Q7). A send approval and
/// its outbox row count once (the card); `awaiting_auth` is its own entry.
pub fn waiting(c: &Connection) -> rusqlite::Result<Vec<WaitingView>> {
    waiting_in_tz(c, &crate::soul::owner_timezone())
}

pub fn waiting_in_tz(
    c: &Connection,
    tz: &jiff::tz::TimeZone,
) -> rusqlite::Result<Vec<WaitingView>> {
    let mut out = Vec::new();
    let now = crate::store::now_ms();
    let mut stmt = c.prepare_cached(
        "SELECT a.id, a.kind, a.title, a.origin_lane, a.created_at, l.project_id,
                a.snoozed_until, o.send_by, a.expires_at
         FROM approvals a
         LEFT JOIN lanes l ON l.id = a.origin_lane
         LEFT JOIN outbox o ON o.id = a.outbox_id
         WHERE a.status = 'pending' ORDER BY a.created_at",
    )?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<i64>>(6)?,
            r.get::<_, Option<i64>>(7)?,
            r.get::<_, Option<i64>>(8)?,
        ))
    })? {
        let (id, kind, title, lane, since, project, snoozed_until, send_by, expires_at) = row?;
        let (kind, rank) = match wire_parse::<ApprovalKind>(&kind) {
            Some(ApprovalKind::Send) => (WaitingKind::OutboxConfirm, 10),
            Some(ApprovalKind::Ask) => (WaitingKind::Ask, 20),
            Some(ApprovalKind::Glance) => (WaitingKind::Glance, 20),
            Some(ApprovalKind::Review) => (WaitingKind::ReviewVerdict, 40),
            _ => (WaitingKind::Approval, 30),
        };
        let effective_deadline = match (send_by, expires_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        // In-run ask/glance cards block an active agent turn and are never snoozeable.
        let snooze_options = if matches!(kind, WaitingKind::Ask | WaitingKind::Glance) {
            Vec::new()
        } else {
            crate::soul::snooze_options_for(now, tz, effective_deadline)
        };
        out.push(WaitingView {
            id: format!("approval:{id}"),
            kind,
            title,
            target: EntityRef {
                entity: EntityKind::Approval,
                id,
            },
            lane: Some(LaneId(lane)),
            project_id: project.map(ProjectId),
            since,
            rank,
            due_at: send_by,
            silent_consent: false,
            suggested_project: None,
            detail: None,
            source_path: None,
            snoozed_until,
            snooze_options,
        });
    }
    let mut stmt = c.prepare_cached(
        "SELECT id, target_display, origin_lane, project_id, updated_at FROM outbox
         WHERE status = 'awaiting_auth' ORDER BY updated_at",
    )?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, i64>(4)?,
        ))
    })? {
        let (id, target, lane, project, since) = row?;
        out.push(WaitingView {
            id: format!("outbox:{id}"),
            kind: WaitingKind::AwaitingAuth,
            title: target,
            target: EntityRef {
                entity: EntityKind::Outbox,
                id,
            },
            lane: Some(LaneId(lane)),
            project_id: project.map(ProjectId),
            since,
            rank: 15,
            due_at: None,
            silent_consent: false,
            suggested_project: None,
            detail: None,
            source_path: None,
            snoozed_until: None,
            snooze_options: Vec::new(),
        });
    }
    let mut stmt = c.prepare_cached(
        "SELECT t.id, t.goal, t.lane, l.project_id, t.created_at FROM tasks t
         LEFT JOIN lanes l ON l.id = t.lane WHERE t.status = 'needs_you' ORDER BY t.created_at",
    )?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, i64>(4)?,
        ))
    })? {
        let (id, goal, lane, project, since) = row?;
        out.push(WaitingView {
            id: format!("task:{id}"),
            kind: WaitingKind::NeedsYou,
            title: goal,
            target: EntityRef {
                entity: EntityKind::Task,
                id,
            },
            lane: Some(LaneId(lane)),
            project_id: project.map(ProjectId),
            since,
            rank: 25,
            due_at: None,
            silent_consent: false,
            suggested_project: None,
            detail: None,
            source_path: None,
            snoozed_until: None,
            snooze_options: Vec::new(),
        });
    }
    let mut stmt = c.prepare_cached(
        "SELECT id, title, lane, task_id, created_at FROM deliveries
         WHERE status = 'pending' AND COALESCE(commit_sha, '') <> 'triage' ORDER BY created_at",
    )?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, i64>(4)?,
        ))
    })? {
        let (id, title, lane, task, since) = row?;
        out.push(WaitingView {
            id: format!("delivery:{id}"),
            kind: WaitingKind::NotInstalled,
            title,
            target: EntityRef {
                entity: EntityKind::Waiting,
                id: id.to_string(),
            },
            lane: lane.map(LaneId),
            project_id: None,
            since,
            rank: 35,
            due_at: None,
            silent_consent: false,
            suggested_project: None,
            detail: None,
            source_path: None,
            snoozed_until: None,
            snooze_options: Vec::new(),
        });
        let _ = task;
    }
    let mut stmt = c.prepare_cached(
        "SELECT id, summary, project_id, created_at, due_at, silent_consent, meta_json
         FROM events
         WHERE source = 'email' AND state = 'open' AND level IN ('reply', 'decide')
         ORDER BY COALESCE(due_at, created_at) ASC",
    )?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, Option<i64>>(4)?,
            r.get::<_, i64>(5)? != 0,
            r.get::<_, Option<String>>(6)?,
        ))
    })? {
        let (id, summary, project_id, since, due_at, silent_consent, meta_raw) = row?;
        let meta: crate::sources::mail_lifecycle::MailEventMeta = meta_raw
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let title = if meta.subject.trim().is_empty() {
            concise_title(&summary)
        } else {
            meta.subject.clone()
        };
        let rank = match due_at {
            Some(due)
                if due - now <= 6 * 3_600_000 && (silent_consent || due > now - 86_400_000) =>
            {
                3
            }
            Some(due) if due - now <= 24 * 3_600_000 => 8,
            _ if silent_consent => 9,
            _ => 12,
        };
        let mut detail_parts = Vec::new();
        if !meta.from.is_empty() {
            detail_parts.push(meta.from.clone());
        }
        if !meta.attachments.is_empty() {
            detail_parts.push(format!("附件 {}", meta.attachments.len()));
        }
        if !meta.thread_updates.is_empty() {
            detail_parts.push(format!("{} 条同事回复", meta.thread_updates.len()));
        }
        let detail = if detail_parts.is_empty() {
            Some(summary)
        } else {
            Some(detail_parts.join(" · "))
        };
        out.push(WaitingView {
            id: format!("event:{id}"),
            kind: WaitingKind::MailDeadline,
            title,
            target: EntityRef {
                entity: EntityKind::Waiting,
                id: format!("event:{id}"),
            },
            lane: meta.prep_lane.map(LaneId),
            project_id: project_id.clone().map(ProjectId),
            since,
            rank,
            due_at,
            silent_consent,
            suggested_project: if project_id.is_none() {
                meta.suggested_project
            } else {
                None
            },
            detail,
            source_path: meta.source_path,
            snoozed_until: None,
            snooze_options: Vec::new(),
        });
    }
    let blocked: Option<i64> = c
        .prepare_cached("SELECT since FROM seat WHERE role = 'main' AND phase = 'blocked'")?
        .query_row([], |r| r.get(0))
        .optional()?;
    if let Some(since) = blocked {
        out.push(WaitingView {
            id: "seat:main".into(),
            kind: WaitingKind::SeatAlert,
            title: "主对话暂停：席位在等".into(),
            target: EntityRef {
                entity: EntityKind::Seat,
                id: "main".into(),
            },
            lane: Some(LaneId(crate::lane::MAIN_LANE.into())),
            project_id: None,
            since,
            rank: 5,
            due_at: None,
            silent_consent: false,
            suggested_project: None,
            detail: None,
            source_path: None,
            snoozed_until: None,
            snooze_options: Vec::new(),
        });
    }
    out.sort_by(|a, b| a.rank.cmp(&b.rank).then(a.since.cmp(&b.since)));
    Ok(out)
}

pub fn roles_view(c: &Connection, roles: &RoleTable) -> rusqlite::Result<RolesView> {
    let meta: Option<(String, i64)> = match &roles.snapshot_id {
        Some(id) => c
            .prepare_cached("SELECT hash, loaded_at FROM roles_snapshots WHERE id = ?1")?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?,
        None => None,
    };
    // Errors of the newest load if it failed (the hub kept the last good table).
    let errors: Vec<String> = c
        .prepare_cached("SELECT errors_json FROM roles_snapshots ORDER BY loaded_at DESC LIMIT 1")?
        .query_row([], |r| r.get::<_, String>(0))
        .optional()?
        .and_then(|e| serde_json::from_str(&e).ok())
        .unwrap_or_default();
    let mut map = BTreeMap::new();
    for r in roles.all() {
        map.insert(
            r.role,
            ut_protocol::api::roles::RoleBinding {
                agent: r.agent,
                model: r.model,
                node: Some(r.node),
                note: None,
            },
        );
    }
    Ok(RolesView {
        snapshot_id: roles
            .snapshot_id
            .clone()
            .unwrap_or_else(|| "defaults".into()),
        hash: meta.as_ref().map(|m| m.0.clone()).unwrap_or_default(),
        loaded_at: meta.map_or(0, |m| m.1),
        roles: map,
        errors,
        native_tools_open: ALL_ROLES
            .iter()
            .copied()
            .filter(|r| native_tools_open(*r, &role_agent(roles, *r).agent))
            .collect(),
    })
}

/// Is this lane a seat lane (`policy::is_seat_lane`), and does it exist?
pub fn lane_kind(
    c: &Connection,
    lane: &str,
) -> rusqlite::Result<Option<(ThreadKind, RoleName, bool)>> {
    c.prepare_cached("SELECT kind, role FROM lanes WHERE id = ?1")?
        .query_row([lane], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .optional()
        .map(|o| {
            o.map(|(k, r)| {
                let k = wire_parse(&k).unwrap_or(ThreadKind::General);
                let r = wire_parse(&r).unwrap_or(RoleName::Main);
                (k, r, is_seat_lane(k, r))
            })
        })
}

#[cfg(test)]
mod folio_label_tests {
    use super::*;

    #[test]
    fn civil_dates_and_weekdays_in_owner_calendar() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        // 2026-12-13 00:30 in UTC+8 is still 12-12 in UTC.
        let ts = 1_765_557_000_000 + 365 * 86_400_000;
        assert_eq!(cn_date_label(ts), "12 月 13 日 · 周日");
        assert_eq!(cn_date_label(0), "1 月 1 日 · 周四");
    }

    #[test]
    fn legacy_briefing_tokens_are_sanitized_on_read() {
        let v = sanitize_briefing(BriefingView {
            date_label: "day-20800".into(),
            generated_at: 0,
            verdict: "x".into(),
            must_reply_count: 0,
            source_label: "hub live state".into(),
            whisper: None,
            water_level: None,
            dream_diff: None,
            buffered_night_count: 0,
            learned_recent: Vec::new(),
        });
        assert_eq!(v.date_label, "1 月 1 日 · 周四");
        assert_eq!(v.source_label, BRIEFING_LIVE_SOURCE);
    }

    #[test]
    fn status_slugs_read_as_words() {
        assert_eq!(outbox_status_label("queued_unsent"), "待确认");
        assert_eq!(outbox_status_label("sent"), "已发出");
        assert_eq!(outbox_status_label("failed"), "发送失败");
        assert_eq!(patrol_status_label("running"), "进行中");
    }

    #[test]
    fn briefing_synthesis_names_live_facts_without_internal_tokens() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE projects(id TEXT, name TEXT, archived_at INTEGER);
             CREATE TABLE approvals(status TEXT, origin_lane TEXT);
             CREATE TABLE lanes(id TEXT, project_id TEXT);
             CREATE TABLE outbox(status TEXT, project_id TEXT, approval_id TEXT, created_at INTEGER);
             CREATE TABLE tasks(status TEXT);
             CREATE TABLE deliveries(commit_sha TEXT, status TEXT);
             CREATE TABLE events(project_id TEXT, source TEXT DEFAULT 'feishu', level TEXT DEFAULT 'watch', state TEXT, kind TEXT, summary TEXT, created_at INTEGER, due_at INTEGER, silent_consent INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE project_events(project_id TEXT, occurred_at INTEGER);
             CREATE TABLE patrols(id INTEGER, project_id TEXT, status TEXT, summary TEXT, error TEXT, started_at INTEGER, ended_at INTEGER);
             CREATE TABLE runs(lane TEXT, started_at INTEGER);",
        )
        .unwrap();
        let now = crate::store::now_ms();
        c.execute(
            "INSERT INTO projects VALUES ('pj_live', '港口调度', NULL)",
            [],
        )
        .unwrap();
        c.execute("INSERT INTO approvals VALUES ('pending', 'lane')", [])
            .unwrap();
        c.execute("INSERT INTO lanes VALUES ('lane', 'pj_live')", [])
            .unwrap();
        c.execute(
            "INSERT INTO outbox VALUES ('queued_unsent', 'pj_live', NULL, ?1)",
            [now],
        )
        .unwrap();
        c.execute(
            "INSERT INTO events(project_id, state, kind, summary, created_at) VALUES ('pj_live', 'open', 'risk', '等待回滚窗口确认', ?1)",
            [now],
        )
        .unwrap();
        c.execute(
            "INSERT INTO events(project_id, state, kind, summary, created_at) VALUES (NULL, 'open', 'progress', '群里有一条待归项动态', ?1)",
            [now],
        )
        .unwrap();
        c.execute(
            "INSERT INTO patrols VALUES (1, 'pj_live', 'failed', '巡检发现接口超时', NULL, ?1, ?1)",
            [now],
        )
        .unwrap();
        c.execute("INSERT INTO project_events VALUES ('pj_live', ?1)", [now])
            .unwrap();

        let briefing = synthesize_briefing(&c, now).unwrap();
        assert_eq!(briefing.source_label, BRIEFING_LIVE_SOURCE);
        assert_eq!(briefing.must_reply_count, 2);
        assert!(briefing.verdict.contains("港口调度"));
        assert!(briefing.verdict.contains("阻塞") || briefing.verdict.contains("巡检"));
        assert!(briefing.verdict.contains("另有 1 条外部群动态待归入项目"));
        assert!(!briefing.verdict.contains("pj_live"));
        assert!(!briefing.verdict.contains("状态已汇总"));
    }

    #[test]
    fn project_events_separate_headline_digest_and_raw_quote() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE project_events(id TEXT, project_id TEXT, category TEXT, title TEXT, summary TEXT, source TEXT, occurred_at INTEGER, created_at INTEGER, thread_id TEXT, outbox_id TEXT, quote TEXT, dismissed_at INTEGER, source_path TEXT, source_url TEXT);
             CREATE TABLE events(id INTEGER, project_id TEXT, kind TEXT, summary TEXT, source TEXT, ref TEXT DEFAULT '', msg_ids_json TEXT, state TEXT DEFAULT 'open', level TEXT DEFAULT 'watch', meta_json TEXT, created_at INTEGER, domain TEXT);
             CREATE TABLE messages(id INTEGER, ts INTEGER, text TEXT);
             CREATE TABLE outbox(id TEXT, project_id TEXT, target_display TEXT, status TEXT, body TEXT, updated_at INTEGER);
             CREATE TABLE patrols(id INTEGER, project_id TEXT, status TEXT, summary TEXT, page_md TEXT, error TEXT, started_at INTEGER, ended_at INTEGER);",
        )
        .unwrap();
        c.execute("INSERT INTO project_events VALUES ('pe_1', 'pj_1', 'progress', '接口超时。后续详情不应进入标题', '接口超时，正在切换备用链路并观察恢复情况', 'owner', 30, 30, NULL, NULL, NULL, NULL, NULL, NULL)", [])
            .unwrap();
        let dup_mail_pe = crate::sources::kb_writer::project_event_id("feishu:mail:mail_dup_1");
        c.execute("INSERT INTO project_events VALUES (?1, 'pj_1', 'external', '重复邮件', '来自数据源的邮件记录', 'email', 25, 25, NULL, NULL, NULL, NULL, NULL, NULL)", [&dup_mail_pe])
            .unwrap();
        c.execute(
            "INSERT INTO messages VALUES (1, 10, '群里原话：今晚先切备用链路，明早复盘。')",
            [],
        )
        .unwrap();
        c.execute("INSERT INTO events VALUES (1, 'pj_1', 'risk', '接口风险仍在观察', 'feishu', 'om_1', '[1]', 'open', 'watch', NULL, 20, 'work')", [])
            .unwrap();
        c.execute("INSERT INTO events VALUES (2, 'pj_1', 'ask', '重复邮件的 Triage 记录', 'email', 'mail_dup_1', '[]', 'open', 'reply', NULL, 25, 'work')", [])
            .unwrap();
        c.execute("INSERT INTO patrols VALUES (2, 'pj_1', 'ok', '巡检通过', '# 巡检报告\\n\\n备用链路已验证，延迟恢复正常。', NULL, 40, 40)", [])
            .unwrap();

        let events = project_events(&c, Some("pj_1"), 10).unwrap();
        assert!(
            events.iter().all(|e| e.id != "event:2"),
            "triage email event already represented by pe_src_* must be deduplicated"
        );
        let timeline = events.iter().find(|event| event.id == "pe_1").unwrap();
        assert_eq!(timeline.title, "接口超时");
        assert!(timeline.summary.contains("备用链路"));
        assert!(timeline.quote.is_some());
        assert!(timeline.quote.as_deref().unwrap().contains("备用链路"));
        let ledger = events.iter().find(|event| event.id == "event:1").unwrap();
        assert!(
            ledger
                .quote
                .as_deref()
                .unwrap()
                .contains("今晚先切备用链路")
        );
        let patrol = events.iter().find(|event| event.id == "patrol:2").unwrap();
        assert!(patrol.quote.as_deref().unwrap().contains("备用链路已验证"));
        assert_eq!(patrol.source, "patrol");
    }

    #[test]
    fn activity_buckets_follow_owner_days_and_exclude_patrol_and_raw_runs() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE project_events(project_id TEXT, occurred_at INTEGER);
             CREATE TABLE events(project_id TEXT, created_at INTEGER);
             CREATE TABLE patrols(project_id TEXT, started_at INTEGER, ended_at INTEGER);
             CREATE TABLE runs(lane TEXT, started_at INTEGER);
             CREATE TABLE lanes(id TEXT, project_id TEXT);
             CREATE TABLE outbox(project_id TEXT, created_at INTEGER);",
        )
        .unwrap();
        let now = crate::store::now_ms();
        let today_start = owner_day(now) * 86_400_000 - OWNER_UTC_OFFSET_MS;
        c.execute("INSERT INTO events VALUES ('p', ?1)", [today_start + 1_000])
            .unwrap();
        c.execute(
            "INSERT INTO patrols VALUES ('p', ?1, NULL)",
            [today_start - 1_000],
        )
        .unwrap();
        c.execute("INSERT INTO lanes VALUES ('lane-p', 'p')", [])
            .unwrap();
        c.execute(
            "INSERT INTO runs VALUES ('lane-p', ?1)",
            [today_start + 2_000],
        )
        .unwrap();
        let business_days = project_activity_7d(&c, "p").unwrap();
        let all_days = project_total_activity_7d(&c, "p").unwrap();
        assert_eq!(business_days.len(), 7);
        assert_eq!(business_days[6], 1, "ledger event today: {business_days:?}");
        assert_eq!(
            business_days[5], 0,
            "patrol is maintenance, not business activity: {business_days:?}"
        );
        assert_eq!(
            all_days[6], 1,
            "raw run is not business activity: {all_days:?}"
        );
        assert_eq!(
            all_days[5], 1,
            "broad activity includes maintenance patrols: {all_days:?}"
        );
    }

    #[test]
    fn run_view_exposes_rejected_session_configuration() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE runs(id TEXT, lane TEXT, status TEXT, origin_kind TEXT, origin_label TEXT,
                agent_json TEXT, node_id TEXT, epoch INTEGER, attempt INTEGER, started_at INTEGER,
                ended_at INTEGER, stop_reason TEXT, native_tools_open INTEGER, snapshot_ref TEXT,
                snapshot_commit TEXT, effective_agent_json TEXT, config_status TEXT);",
        )
        .unwrap();
        c.execute_batch(r#"
            INSERT INTO runs(id,lane,status,origin_kind,origin_label,agent_json,attempt,started_at,native_tools_open)
            VALUES ('r1','lane','running','owner','test','{"agent":"agy","model":"new"}',1,1,0),
                   ('r2','lane','running','owner','test','{"agent":"agy","model":"new"}',1,2,0);
        "#).unwrap();
        assert!(run(&c, "r1").unwrap().unwrap().effective_agent.is_none());
        c.execute_batch(r#"
            UPDATE runs SET effective_agent_json = '{"agent":"agy","model":"old"}', config_status = 'rejected' WHERE id = 'r1';
            UPDATE runs SET effective_agent_json = agent_json, config_status = 'applied' WHERE id = 'r2';
        "#).unwrap();
        assert_eq!(
            run(&c, "r2")
                .unwrap()
                .unwrap()
                .effective_agent
                .unwrap()
                .model
                .as_deref(),
            Some("new")
        );
        let view = run(&c, "r1").unwrap().unwrap();
        assert_eq!(view.effective_agent_status.as_deref(), Some("rejected"));
        assert_eq!(
            view.effective_agent.as_ref().unwrap().model.as_deref(),
            Some("old")
        );
    }

    #[test]
    fn concise_title_preserves_versions_decimals_filenames_and_mr_refs() {
        assert_eq!(concise_title("[飞书群聊] App2.0"), "[飞书群聊] App2.0");
        assert_eq!(
            concise_title("【发版通知】系统 V1.0.108 升级通知"),
            "【发版通知】系统 V1.0.108 升级通知"
        );
        assert_eq!(concise_title("Score B (75.5)"), "Score B (75.5)");
        assert_eq!(
            concise_title("检查 app.db 同步状态"),
            "检查 app.db 同步状态"
        );
        assert_eq!(concise_title("!42 架构评审意见"), "!42 架构评审意见");
        assert_eq!(
            concise_title("Fixed timeout. Follow-up next week."),
            "Fixed timeout"
        );
        assert_eq!(
            concise_title("Release v0.30 deployed."),
            "Release v0.30 deployed"
        );
        assert_eq!(concise_title("Done! Next step"), "Done");
        assert_eq!(concise_title("Ready? Ship it"), "Ready");
        assert_eq!(concise_title("接口超时。后续详情"), "接口超时");
    }
}
