//! Hub-backed MCP tool implementations: progress (§4.7), events, messages, and waiting list (Q7).
//!
//! All tools enforce:
//! - Scope/domain isolation from [`VerifiedRun`] and [`ToolAccess`] (※ visibility model, review #1, #4):
//!   DMs, unregistered chats and personal lanes are owner domain, readable only with
//!   `ToolAccess::Full` (owner in DM/client). Everyone else sees the work domain: chats registered
//!   as project chats in `ut-project.yaml` (`project_bindings.kind = 'chat'`), work-domain lanes,
//!   and their own lane.
//! - Zero raw Feishu internal IDs (`oc_`, `ou_`, `om_`) in output: refs are resolved through `names`
//!   (§6 acceptance 2).

use std::collections::HashMap;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ut_protocol::api::types::{
    DeviceId, Domain, LaneId, Origin, OriginKind, ProjectId, RoleName, RunId,
};
use ut_protocol::api::views::{
    EntityKind, EntityRef, ProgressView, ThreadKind, WaitingKind, WaitingView, WorkdirView,
};

use super::policy::ToolAccess;
use super::token::{VerifiedRun, ensure_run_live};
use crate::config::roles::{RoleMode, hub_only, role_mode};
use crate::lane::{
    InputKind, InputPayload, LaneEvent, LaneSpec, ensure_lane, post_in_tx, wire_parse,
};
use crate::store::{ChangeOp, Store, StoreError, fts, now_ms};

const DAY_MS: i64 = 86_400_000;

/// Appends a new versioned progress record for `run.lane` (12 §4.7).
/// Older versions remain in `progress` so the goal is never silently lost. The run must still be
/// live (and its seat epoch unchanged) in the same transaction as the insert (round 2 N10).
pub(crate) async fn exec_progress_update(
    store: &Store,
    run: &VerifiedRun,
    goal: String,
    done: String,
    next: String,
    constraints: String,
) -> Result<Value, String> {
    if goal.trim().is_empty() {
        return Err("progress_update requires a non-empty goal".to_owned());
    }
    let lane = run.lane.0.clone();
    let run_id = run.run_id.0.clone();
    let run_live = run.clone();
    let view = store
        .write(move |tx| {
            ensure_run_live(tx, &run_live)
                .map_err(|e| ProgressError::Refused(format!("run no longer live: {e}")))?;
            let next_ver: i64 = tx.query_row(
                "SELECT COALESCE(MAX(version), 0) + 1 FROM progress WHERE lane = ?1",
                params![lane],
                |r| r.get(0),
            )?;
            let updated_at = tx.now();
            tx.execute(
                "INSERT INTO progress(lane, version, goal, done, next, constraints, run_id, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    lane,
                    next_ver,
                    goal,
                    done,
                    next,
                    constraints,
                    run_id,
                    updated_at,
                ],
            )?;
            Ok::<_, ProgressError>(ProgressView {
                lane: LaneId(lane),
                version: u32::try_from(next_ver).unwrap_or(u32::MAX),
                goal,
                done,
                next,
                constraints,
                updated_at,
                updated_by: Some(RunId(run_id)),
            })
        })
        .await
        .map_err(|e| e.to_string())?;

    serde_json::to_value(view).map_err(|e| e.to_string())
}

/// Error inside the `progress_update` write transaction.
#[derive(Debug, thiserror::Error)]
enum ProgressError {
    #[error("{0}")]
    Refused(String),
    #[error("store: {0}")]
    Store(#[from] StoreError),
}

impl From<rusqlite::Error> for ProgressError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Store(StoreError::from(e))
    }
}

/// Job / System runs get the "own lane" exemption only on a work-domain lane (※ round 2 N8): a
/// timer or system run landing on `console:main` or a personal thread must not read the owner's
/// main-conversation progress or approval titles through it.
fn job_like(run: &VerifiedRun) -> bool {
    matches!(run.origin_kind, OriginKind::Job | OriginKind::System)
}

fn lane_is_work(conn: &Connection, lane: &str) -> rusqlite::Result<bool> {
    Ok(conn
        .query_row(
            "SELECT domain FROM lanes WHERE id = ?1",
            params![lane],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .is_some_and(|d| d == "work"))
}

/// Reads the latest progress record for the requested lane. Another lane's progress can carry
/// owner-domain content, so it needs `ToolAccess::Full` (review #4: owner in a group used to pass).
/// A Job / System run reads its own lane only if that lane is work domain (※ N8).
pub(crate) async fn exec_progress_get(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    requested_lane: Option<String>,
) -> Result<Value, String> {
    let target_lane = match requested_lane.filter(|s| !s.trim().is_empty()) {
        Some(l) if l == run.lane.0 || *access == ToolAccess::Full => l,
        Some(_) => {
            return Err(
                "denied: reading another lane's progress needs owner DM or client".to_owned(),
            );
        }
        None => run.lane.0.clone(),
    };

    let lane_key = target_lane.clone();
    let check_own = *access != ToolAccess::Full && job_like(run);
    let found = store
        .read(move |conn| {
            if check_own && !lane_is_work(conn, &lane_key)? {
                return Ok(Err(()));
            }
            let row = conn
                .query_row(
                    "SELECT version, goal, done, next, constraints, run_id, updated_at
                     FROM progress
                     WHERE lane = ?1
                     ORDER BY version DESC
                     LIMIT 1",
                    params![lane_key],
                    |r| {
                        Ok(ProgressView {
                            lane: LaneId(lane_key.clone()),
                            version: u32::try_from(r.get::<_, i64>(0)?).unwrap_or(0),
                            goal: r.get(1)?,
                            done: r.get(2)?,
                            next: r.get(3)?,
                            constraints: r.get(4)?,
                            updated_by: r.get::<_, Option<String>>(5)?.map(RunId),
                            updated_at: r.get(6)?,
                        })
                    },
                )
                .optional()?;
            Ok::<_, StoreError>(Ok(row))
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|()| {
            "denied: a job or system run reads lane progress only on a work lane".to_owned()
        })?;

    match found {
        Some(progress) => Ok(json!({ "found": true, "progress": progress })),
        None => Ok(json!({ "found": false, "lane": target_lane })),
    }
}

/// Queries tracked events/matters from `events`, scoped to `work` domain outside `Owner + Full`
/// and resolving internal IDs through `names` (§6 acceptance 2).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn exec_events_query(
    store: &Store,
    access: ToolAccess,
    days: Option<u32>,
    source: Option<String>,
    level: Option<String>,
    state: Option<String>,
    query: Option<String>,
    limit: Option<u32>,
) -> Result<Value, String> {
    let days = days.unwrap_or(7).clamp(1, 90);
    let since = now_ms().saturating_sub(i64::from(days) * DAY_MS);
    let cap = limit.unwrap_or(30).clamp(1, 100);
    let work_only = access != ToolAccess::Full;
    let max_summary = if work_only { 160 } else { 240 };

    let rows = store
        .read(move |conn| {
            let mut sql = String::from(
                "SELECT id, source, chat_ref, actor_ref, kind, level, summary, link,
                        domain, project_id, state, done_at, done_by, created_at
                 FROM events
                 WHERE created_at >= ?",
            );
            let mut args: Vec<rusqlite::types::Value> =
                vec![rusqlite::types::Value::Integer(since)];
            if work_only {
                sql.push_str(" AND domain = 'work'");
            }
            if let Some(s) = source.filter(|v| !v.trim().is_empty()) {
                sql.push_str(" AND source = ?");
                args.push(rusqlite::types::Value::Text(s));
            }
            if let Some(l) = level.filter(|v| !v.trim().is_empty()) {
                sql.push_str(" AND level = ?");
                args.push(rusqlite::types::Value::Text(l));
            }
            if let Some(st) = state.filter(|v| !v.trim().is_empty()) {
                sql.push_str(" AND state = ?");
                args.push(rusqlite::types::Value::Text(st));
            }
            if let Some(q) = query.filter(|v| !v.trim().is_empty()) {
                let pat = format!("%{}%", fts::escape_like(q.trim()));
                sql.push_str(" AND summary LIKE ? ESCAPE '\\'");
                args.push(rusqlite::types::Value::Text(pat));
            }
            sql.push_str(" ORDER BY created_at DESC, id DESC LIMIT ?");
            args.push(rusqlite::types::Value::Integer(i64::from(cap)));

            let names = load_names_map(conn)?;
            let mut stmt = conn.prepare_cached(&sql)?;
            let iter = stmt.query_map(params_from_iter(args.iter()), |r| {
                let chat_ref: Option<String> = r.get(2)?;
                let actor_ref: Option<String> = r.get(3)?;
                let raw_summary: String = r.get(6)?;
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "source": r.get::<_, String>(1)?,
                    "chat": chat_ref.as_deref().map(|id| resolve_display(&names, "chat", id)),
                    "actor": actor_ref.as_deref().map(|id| resolve_display(&names, "person", id)),
                    "kind": r.get::<_, String>(4)?,
                    "level": r.get::<_, String>(5)?,
                    "summary": truncate_chars(&raw_summary, max_summary),
                    "link": r.get::<_, Option<String>>(7)?,
                    "domain": r.get::<_, String>(8)?,
                    "project_id": r.get::<_, Option<String>>(9)?,
                    "state": r.get::<_, String>(10)?,
                    "done_at": r.get::<_, Option<i64>>(11)?,
                    "done_by": r.get::<_, Option<String>>(12)?,
                    "created_at": r.get::<_, i64>(13)?,
                }))
            })?;
            let collected: Result<Vec<Value>, _> = iter.collect();
            Ok::<_, StoreError>(collected?)
        })
        .await
        .map_err(|e| e.to_string())?;

    Ok(json!({
        "days": days,
        "work_only": work_only,
        "count": rows.len(),
        "events": rows,
    }))
}

/// Full-text searches ingested messages (`messages_fts` + LIKE fallback for `< 3` char CJK, G2),
/// resolving internal IDs to display names via `names` so raw `oc_`/`ou_`/`om_` never surface.
///
/// Outside `ToolAccess::Full` only messages from registered project chats are searched (※ review #1).
pub(crate) async fn exec_messages_search(
    store: &Store,
    access: &ToolAccess,
    query: String,
    surface: Option<String>,
    limit: Option<u32>,
) -> Result<Value, String> {
    if query.trim().is_empty() {
        return Err("messages_search requires a non-empty query".to_owned());
    }
    let cap = limit.unwrap_or(20).clamp(1, 50);
    let work_only = *access != ToolAccess::Full;

    let hits = store
        .read(move |conn| {
            let ids = if work_only {
                search_work_messages(conn, &query, surface.as_deref(), cap)?
            } else {
                fts::search_messages(conn, &query, surface.as_deref(), cap)?
            };
            let names = load_names_map(conn)?;
            let mut out = Vec::with_capacity(ids.len());
            let mut stmt = conn.prepare_cached(
                "SELECT id, surface, chat_ref, sender_ref, sender_kind, ts, text, triage_status, event_id
                 FROM messages
                 WHERE id = ?1",
            )?;
            for id in ids {
                if let Some(row) = stmt
                    .query_row(params![id], |r| {
                        let chat_ref: String = r.get(2)?;
                        let sender_ref: String = r.get(3)?;
                        let text: String = r.get(6)?;
                        Ok(json!({
                            "id": r.get::<_, i64>(0)?,
                            "surface": r.get::<_, String>(1)?,
                            "chat": resolve_display(&names, "chat", &chat_ref),
                            "sender": resolve_display(&names, "person", &sender_ref),
                            "sender_kind": r.get::<_, String>(4)?,
                            "ts": r.get::<_, i64>(5)?,
                            "text": truncate_chars(&text, 400),
                            "triage_status": r.get::<_, String>(7)?,
                            "event_id": r.get::<_, Option<i64>>(8)?,
                        }))
                    })
                    .optional()?
                {
                    out.push(row);
                }
            }
            Ok::<_, StoreError>(out)
        })
        .await
        .map_err(|e| e.to_string())?;

    Ok(json!({
        "work_only": work_only,
        "count": hits.len(),
        "messages": hits,
    }))
}

/// Chats registered as project chats in a live `ut-project.yaml`: the work domain for messages.
const WORK_CHATS_SQL: &str = "SELECT pb.ref FROM project_bindings pb
     JOIN projects p ON p.id = pb.project_id
     WHERE pb.kind = 'chat' AND p.archived_at IS NULL";

/// [`fts::search_messages`] restricted to [`WORK_CHATS_SQL`] inside the query, so the limit applies
/// after filtering (filtering afterwards would let owner-domain hits crowd out work ones).
fn search_work_messages(
    conn: &Connection,
    q: &str,
    surface: Option<&str>,
    limit: u32,
) -> rusqlite::Result<Vec<i64>> {
    let Some(query) = fts::TextQuery::parse(q) else {
        return Ok(Vec::new());
    };
    let mut sql = String::from("SELECT m.id FROM messages m");
    let mut args: Vec<SqlValue> = Vec::new();
    let fts_expr = query.fts_match();
    if let Some(expr) = &fts_expr {
        sql.push_str(" JOIN messages_fts ON messages_fts.rowid = m.id WHERE messages_fts MATCH ?");
        args.push(SqlValue::Text(expr.clone()));
    } else {
        sql.push_str(" WHERE 1");
    }
    for pat in query.like_patterns() {
        sql.push_str(" AND m.text LIKE ? ESCAPE '\\'");
        args.push(SqlValue::Text(pat));
    }
    if let Some(s) = surface {
        sql.push_str(" AND m.surface = ?");
        args.push(SqlValue::Text(s.to_owned()));
    }
    sql.push_str(" AND m.chat_ref IN (");
    sql.push_str(WORK_CHATS_SQL);
    sql.push(')');
    sql.push_str(if fts_expr.is_some() {
        " ORDER BY messages_fts.rank, m.ts DESC LIMIT ?"
    } else {
        " ORDER BY m.ts DESC LIMIT ?"
    });
    args.push(SqlValue::Integer(i64::from(limit)));
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args.iter()), |r| r.get(0))?;
    rows.collect()
}

/// Computes the unified "Waiting on You" (`等你 N`) list directly from `ut.db` (README Q7).
///
/// Deduplication rule (Q7): an outbound draft with a pending `approvals(kind = send)` counts ONCE
/// via the approval card (`WaitingKind::OutboxConfirm`); `outbox(status = awaiting_auth)` is a
/// separate delivery-side item (`WaitingKind::AwaitingAuth`).
///
/// Outside `ToolAccess::Full` only items on this run's lane or on work-domain lanes (or tied to a
/// project) are listed, plus the lane-less seat alert (review #4). For a Job / System run the own
/// lane counts only if it is work domain (※ N8).
pub(crate) async fn exec_waiting_list(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    limit: Option<u32>,
) -> Result<Value, String> {
    let cap = limit.unwrap_or(50).clamp(1, 200) as usize;
    let work_only = *access != ToolAccess::Full;
    let own_lane = run.lane.clone();
    let own_lane_needs_work = job_like(run);

    let own_lane_key = own_lane.0.clone();
    let (mut items, work_lanes, own_lane_ok) = store
        .read(move |conn| {
            let mut list: Vec<WaitingView> = Vec::new();

            // 1. Pending approvals (send / glance / ask / plan / review).
            let mut ap_stmt = conn.prepare_cached(
                "SELECT id, kind, title, origin_lane, created_at
                 FROM approvals
                 WHERE status = 'pending'",
            )?;
            let ap_rows = ap_stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?;
            for row in ap_rows {
                let (id, kind_str, title, origin_lane, created_at) = row?;
                let (wkind, rank) = match kind_str.as_str() {
                    "send" => (WaitingKind::OutboxConfirm, 100),
                    "glance" => (WaitingKind::Glance, 90),
                    "ask" => (WaitingKind::Ask, 85),
                    "review" => (WaitingKind::ReviewVerdict, 70),
                    _ => (WaitingKind::Approval, 80),
                };
                list.push(WaitingView {
                    id: format!("approval:{id}"),
                    kind: wkind,
                    title,
                    target: EntityRef {
                        entity: EntityKind::Approval,
                        id,
                    },
                    lane: Some(LaneId(origin_lane)),
                    project_id: None,
                    since: created_at,
                    rank,
                    due_at: None,
                    silent_consent: false,
                    suggested_project: None,
                    detail: None,
                    source_path: None,
                    snoozed_until: None,
                    snooze_options: Vec::new(),
                });
            }

            // 2. Outbox items awaiting auth (separate from approval cards, Q7) and unlinked drafts.
            let mut ob_stmt = conn.prepare_cached(
                "SELECT id, status, target_display, origin_lane, project_id, updated_at, approval_id
                 FROM outbox
                 WHERE status = 'awaiting_auth'
                    OR (status = 'queued_unsent' AND confirm_required = 1 AND approval_id IS NULL)",
            )?;
            let ob_rows = ob_stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<String>>(6)?,
                ))
            })?;
            for row in ob_rows {
                let (id, status, target_display, origin_lane, project_id, updated_at, _ap) = row?;
                let (wkind, rank, title) = if status == "awaiting_auth" {
                    (
                        WaitingKind::AwaitingAuth,
                        95,
                        format!("授权过期待续期：{target_display}"),
                    )
                } else {
                    (
                        WaitingKind::OutboxConfirm,
                        88,
                        format!("待确认外发：{target_display}"),
                    )
                };
                list.push(WaitingView {
                    id: format!("outbox:{id}"),
                    kind: wkind,
                    title,
                    target: EntityRef {
                        entity: EntityKind::Outbox,
                        id,
                    },
                    lane: Some(LaneId(origin_lane)),
                    project_id: project_id.map(ProjectId),
                    since: updated_at,
                    rank,
                    due_at: None,
                    silent_consent: false,
                    suggested_project: None,
                    detail: None,
                    source_path: None,
                    snoozed_until: None,
                    snooze_options: Vec::new(),
                });
            }

            // 3. Tasks marked `needs_you`.
            let mut task_stmt = conn.prepare_cached(
                "SELECT id, lane, goal, created_at
                 FROM tasks
                 WHERE status = 'needs_you'",
            )?;
            let task_rows = task_stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            for row in task_rows {
                let (id, lane, goal, created_at) = row?;
                list.push(WaitingView {
                    id: format!("task:{id}"),
                    kind: WaitingKind::NeedsYou,
                    title: truncate_chars(&goal, 120),
                    target: EntityRef {
                        entity: EntityKind::Task,
                        id,
                    },
                    lane: Some(LaneId(lane)),
                    project_id: None,
                    since: created_at,
                    rank: 75,
                    due_at: None,
                    silent_consent: false,
                    suggested_project: None,
                    detail: None,
                    source_path: None,
                    snoozed_until: None,
                    snooze_options: Vec::new(),
                });
            }

            // 4. Pending deliveries ("还没装上", 12 §4.4).
            let mut del_stmt = conn.prepare_cached(
                "SELECT id, title, lane, created_at
                 FROM deliveries
                 WHERE status = 'pending' AND COALESCE(commit_sha, '') <> 'triage'",
            )?;
            let del_rows = del_stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            for row in del_rows {
                let (id, title, lane, created_at) = row?;
                let id_str = id.to_string();
                list.push(WaitingView {
                    id: format!("delivery:{id_str}"),
                    kind: WaitingKind::NotInstalled,
                    title: format!("还没装上：{title}"),
                    target: EntityRef {
                        entity: EntityKind::Waiting,
                        id: id_str,
                    },
                    lane: lane.map(LaneId),
                    project_id: None,
                    since: created_at,
                    rank: 60,
                    due_at: None,
                    silent_consent: false,
                    suggested_project: None,
                    detail: None,
                    source_path: None,
                    snoozed_until: None,
                    snooze_options: Vec::new(),
                });
            }

            // 5. Open actionable mail deadlines (contract pre-reviews, hard DDL).
            let mut mail_stmt = conn.prepare_cached(
                "SELECT id, summary, project_id, created_at, due_at, silent_consent, meta_json
                 FROM events
                 WHERE source = 'email' AND state = 'open' AND level IN ('reply', 'decide')
                 ORDER BY COALESCE(due_at, created_at) ASC",
            )?;
            let mail_rows = mail_stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, i64>(5)? != 0,
                    r.get::<_, Option<String>>(6)?,
                ))
            })?;
            for row in mail_rows {
                let (id, summary, project_id, created_at, due_at, silent_consent, meta_raw) = row?;
                let meta: crate::sources::mail_lifecycle::MailEventMeta = meta_raw
                    .as_deref()
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or_default();
                let title = if meta.subject.trim().is_empty() {
                    truncate_chars(&summary, 120)
                } else {
                    truncate_chars(&meta.subject, 120)
                };
                list.push(WaitingView {
                    id: format!("event:{id}"),
                    kind: WaitingKind::MailDeadline,
                    title,
                    target: EntityRef {
                        entity: EntityKind::Waiting,
                        id: format!("event:{id}"),
                    },
                    lane: meta.prep_lane.map(LaneId),
                    project_id: project_id.clone().map(ProjectId),
                    since: created_at,
                    rank: if silent_consent { 105 } else { 92 },
                    due_at,
                    silent_consent,
                    suggested_project: if project_id.is_none() {
                        meta.suggested_project
                    } else {
                        None
                    },
                    detail: Some(truncate_chars(&summary, 160)),
                    source_path: meta.source_path,
                    snoozed_until: None,
                    snooze_options: Vec::new(),
                });
            }

            // 6. Blocked seat alert.
            let blocked_seat: Option<(String, i64)> = conn
                .query_row(
                    "SELECT role, since FROM seat WHERE phase = 'blocked' LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((role, since)) = blocked_seat {
                list.push(WaitingView {
                    id: format!("seat:{role}"),
                    kind: WaitingKind::SeatAlert,
                    title: format!("主 agent 席位阻塞（{role}）"),
                    target: EntityRef {
                        entity: EntityKind::Seat,
                        id: role,
                    },
                    lane: None,
                    project_id: None,
                    since,
                    rank: 110,
                    due_at: None,
                    silent_consent: false,
                    suggested_project: None,
                    detail: None,
                    source_path: None,
                    snoozed_until: None,
                    snooze_options: Vec::new(),
                });
            }

            let own_lane_ok = !own_lane_needs_work || lane_is_work(conn, &own_lane_key)?;
            let work_lanes: std::collections::HashSet<String> = if work_only {
                let mut stmt = conn.prepare_cached("SELECT id FROM lanes WHERE domain = 'work'")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                rows.collect::<Result<_, _>>()?
            } else {
                Default::default()
            };
            Ok::<_, StoreError>((list, work_lanes, own_lane_ok))
        })
        .await
        .map_err(|e| e.to_string())?;

    if work_only {
        items.retain(|w| match &w.lane {
            Some(lane) => {
                (own_lane_ok && *lane == own_lane)
                    || work_lanes.contains(&lane.0)
                    || w.project_id.is_some()
            }
            None => w.kind == WaitingKind::SeatAlert,
        });
    }

    items.sort_by(|a, b| b.rank.cmp(&a.rank).then_with(|| a.since.cmp(&b.since)));
    let total = items.len();
    items.truncate(cap);

    Ok(json!({
        "work_only": work_only,
        "total": total,
        "items": items,
    }))
}

fn load_names_map(conn: &Connection) -> rusqlite::Result<HashMap<(String, String), String>> {
    let mut stmt = conn.prepare_cached("SELECT kind, ref, display FROM names")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut map = HashMap::new();
    for row in rows {
        let (k, v) = row?;
        map.insert(k, v);
    }
    Ok(map)
}

/// Resolves an internal channel/person ref to its display name. Never echoes raw `oc_`/`ou_`/`om_` IDs.
fn resolve_display(names: &HashMap<(String, String), String>, kind: &str, raw_ref: &str) -> String {
    if let Some(display) = names.get(&(kind.to_owned(), raw_ref.to_owned())) {
        return display.clone();
    }
    if looks_like_internal_id(raw_ref) {
        return "(未命名)".to_owned();
    }
    raw_ref.to_owned()
}

fn looks_like_internal_id(s: &str) -> bool {
    let Some((prefix, rest)) = s.split_once('_') else {
        return false;
    };
    matches!(prefix, "oc" | "ou" | "om" | "on" | "cli")
        && rest.len() >= 12
        && rest.bytes().all(|b| b.is_ascii_hexdigit())
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        let cut: String = s.chars().take(max_chars).collect();
        format!("{cut}…")
    }
}

/// Categories an agent may record (the timeline's own kinds: outbox, patrol and external come from
/// the hub itself).
const PROJECT_EVENT_CATEGORIES: [&str; 6] = [
    "decision",
    "blocker",
    "progress",
    "milestone",
    "note",
    "other",
];
const PROJECT_EVENT_TITLE_MAX: usize = 200;
const PROJECT_EVENT_TEXT_MAX: usize = 4000;

/// Error inside the `project_event_add` write transaction.
#[derive(Debug, thiserror::Error)]
enum ProjectEventError {
    #[error("{0}")]
    Refused(String),
    #[error("store: {0}")]
    Store(#[from] StoreError),
}

impl From<rusqlite::Error> for ProjectEventError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Store(StoreError::from(e))
    }
}

fn clean_text(s: &str, max: usize) -> String {
    super::redact::redact_patterns(s.trim())
        .chars()
        .take(max)
        .collect()
}

/// `project_event_add`: one entry on a project's timeline (`project_events`, source `agent`), and a
/// project change for subscribed clients. `Scoped` callers write only from a work-domain lane, and
/// only to that lane's project when the lane belongs to one.
pub(crate) async fn exec_project_event_add(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: ut_protocol::mcp::ProjectEventAddArgs,
) -> Result<Value, String> {
    let category = args.category.trim().to_ascii_lowercase();
    if !PROJECT_EVENT_CATEGORIES.contains(&category.as_str()) {
        return Err(format!(
            "invalid category `{}`: use one of {}",
            args.category,
            PROJECT_EVENT_CATEGORIES.join(", ")
        ));
    }
    let title = clean_text(&args.title, PROJECT_EVENT_TITLE_MAX);
    if title.is_empty() {
        return Err("project_event_add requires a non-empty title".to_owned());
    }
    let summary = args
        .summary
        .as_deref()
        .map(|s| clean_text(s, PROJECT_EVENT_TEXT_MAX))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| title.clone());
    let quote = args
        .quote
        .as_deref()
        .map(|s| clean_text(s, PROJECT_EVENT_TEXT_MAX))
        .filter(|s| !s.is_empty());
    let project = args.project_id.0.clone();
    let scoped = *access != ToolAccess::Full;
    let run_live = run.clone();
    let lane = run.lane.0.clone();
    let cat = category.clone();
    let id = store
        .write(move |tx| {
            ensure_run_live(tx, &run_live)
                .map_err(|e| ProjectEventError::Refused(format!("run no longer live: {e}")))?;
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1 AND archived_at IS NULL)",
                [&project],
                |r| r.get(0),
            )?;
            if !exists {
                return Err(ProjectEventError::Refused("unknown project".into()));
            }
            if scoped {
                let (domain, lane_project): (String, Option<String>) = tx
                    .query_row(
                        "SELECT domain, project_id FROM lanes WHERE id = ?1",
                        [&lane],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?
                    .unwrap_or_else(|| ("personal".into(), None));
                if domain != "work" {
                    return Err(ProjectEventError::Refused(
                        "denied: only work-domain threads write project timelines outside owner DM/client".into(),
                    ));
                }
                if lane_project.as_deref().is_some_and(|p| p != project) {
                    return Err(ProjectEventError::Refused(
                        "denied: this thread belongs to another project".into(),
                    ));
                }
            }
            let now = tx.now();
            let occurred = args.occurred_at.filter(|t| *t > 0).unwrap_or(now);
            let id = crate::store::ids::new_id("pe");
            tx.execute(
                "INSERT INTO project_events(id, project_id, category, title, summary, source, quote,
                                            thread_id, occurred_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'agent', ?6, ?7, ?8, ?9)",
                params![id, project, cat, title, summary, quote, lane, occurred, now],
            )?;
            tx.execute(
                "UPDATE projects SET updated_at = ?2 WHERE id = ?1",
                params![project, now],
            )?;
            tx.emit(EntityKind::Project, &project, crate::store::ChangeOp::Upsert)?;
            Ok::<_, ProjectEventError>(id)
        })
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!({ "id": id, "project_id": args.project_id, "category": category }))
}

// ---------------------------------------------------------------- projects & threads (t3-code style ACP orchestration)

const THREAD_TITLE_MAX: usize = 200;
const THREAD_MESSAGE_MAX: usize = 120_000;
const THREAD_BRANCH_MAX: usize = 200;
const THREAD_LIST_DEFAULT_LIMIT: u32 = 20;
const THREAD_LIST_MAX_LIMIT: u32 = 100;

struct ResolvedProject {
    id: String,
    slug: String,
    name: String,
    node_id: Option<String>,
    root_path: String,
    default_role: String,
    config_json: Option<String>,
}

fn resolve_project_row(c: &Connection, raw: &str) -> Result<ResolvedProject, ProjectEventError> {
    let query = raw.trim();
    if query.is_empty() {
        return Err(ProjectEventError::Refused(
            "project identifier cannot be empty".into(),
        ));
    }
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<ResolvedProject> {
        Ok(ResolvedProject {
            id: r.get(0)?,
            slug: r.get(1)?,
            name: r.get(2)?,
            node_id: r.get(3)?,
            root_path: r.get(4)?,
            default_role: r.get(5)?,
            config_json: r.get(6)?,
        })
    };
    // Exact id first.
    if let Some(p) = c
        .prepare_cached(
            "SELECT id, slug, name, node_id, root_path, default_role, config_json
             FROM projects WHERE id = ?1 AND archived_at IS NULL",
        )?
        .query_row([query], map_row)
        .optional()?
    {
        return Ok(p);
    }
    // Case-insensitive exact slug or display name match.
    let lowered = query.to_lowercase();
    let mut stmt = c.prepare_cached(
        "SELECT id, slug, name, node_id, root_path, default_role, config_json
         FROM projects WHERE archived_at IS NULL
         ORDER BY updated_at DESC, id ASC",
    )?;
    let mut slug_matches = Vec::new();
    let mut name_matches = Vec::new();
    for row in stmt.query_map([], map_row)? {
        let p = row?;
        if p.slug.to_lowercase() == lowered {
            slug_matches.push(p);
        } else if p.name.trim().to_lowercase() == lowered {
            name_matches.push(p);
        }
    }
    if slug_matches.len() == 1 {
        return Ok(slug_matches.remove(0));
    }
    if name_matches.len() == 1 {
        return Ok(name_matches.remove(0));
    }
    if slug_matches.len() > 1 || name_matches.len() > 1 {
        return Err(ProjectEventError::Refused(format!(
            "ambiguous project `{query}`; pass an exact project id from projects_list"
        )));
    }
    Err(ProjectEventError::Refused(format!(
        "unknown project `{query}` (call projects_list to inspect active projects)"
    )))
}

fn deterministic_launch_lane(caller_lane: &str, client_request_id: &str) -> LaneId {
    let mut h = Sha256::new();
    h.update(b"ut-thread-launch-v1:");
    h.update(caller_lane.as_bytes());
    h.update(b":");
    h.update(client_request_id.as_bytes());
    let digest = h.finalize();
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    LaneId(format!("th_req_{hex}"))
}

/// `projects_list`: active work projects (no owner-private self/ content).
pub(crate) async fn exec_projects_list(store: &Store) -> Result<Value, String> {
    let projects = store
        .read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT id, slug, name, group_name, node_id, root_path, default_role, summary, config_json, pinned
                 FROM projects WHERE archived_at IS NULL
                 ORDER BY pinned DESC, updated_at DESC, id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                let config_json: Option<String> = r.get(8)?;
                let aliases = config_json
                    .as_deref()
                    .map(crate::config::project::project_aliases)
                    .unwrap_or_default();
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "slug": r.get::<_, String>(1)?,
                    "name": r.get::<_, String>(2)?,
                    "group": r.get::<_, Option<String>>(3)?,
                    "node_id": r.get::<_, Option<String>>(4)?,
                    "root_path": r.get::<_, String>(5)?,
                    "default_role": r.get::<_, String>(6)?,
                    "summary": r.get::<_, Option<String>>(7)?,
                    "aliases": aliases,
                    "pinned": r.get::<_, bool>(9)?,
                }))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(StoreError::from)
        })
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!({
        "count": projects.len(),
        "projects": projects,
    }))
}

fn project_record_json(rec: &crate::config::hooks::ProjectRecord) -> Value {
    json!({
        "id": rec.id,
        "slug": rec.slug,
        "name": rec.name,
        "group": rec.group,
        "summary": rec.summary,
        "root_path": rec.root_path,
        "node_id": rec.node_id,
        "default_role": rec.default_role,
        "aliases": rec.aliases,
        "pinned": rec.pinned,
        "config_path": rec.config_path,
        "config_error": rec.config_error,
    })
}

/// `project_create`: create an active work project, reusing `config/hooks.rs` transaction logic.
/// Restricted to owner sessions (enforced both by `policy::evaluate_tool` and here).
pub(crate) async fn exec_project_create(
    store: &Store,
    run: &VerifiedRun,
    args: ut_protocol::mcp::ProjectCreateArgs,
) -> Result<Value, String> {
    if run.origin_kind != OriginKind::Owner {
        return Err("denied: project_create is restricted to owner sessions".to_owned());
    }
    let run_live = run.clone();
    let rec = store
        .write(move |tx| {
            ensure_run_live(tx, &run_live)
                .map_err(|e| ProjectEventError::Refused(format!("run no longer live: {e}")))?;
            let input = crate::config::hooks::ProjectCreateInput {
                root_path: args.root_path.as_deref(),
                node: None,
                name: args.name.as_deref(),
                group: args.group.as_deref(),
                summary: args.summary.as_deref(),
                aliases: args.aliases.as_deref(),
                pinned: args.pinned,
                require_path: false,
            };
            crate::config::hooks::create_project_in_tx(tx, &input)
                .map_err(|err| ProjectEventError::Refused(err.message))
        })
        .await
        .map_err(|e| e.to_string())?;
    Ok(project_record_json(&rec))
}

/// `project_update`: update an existing active work project's metadata, reusing `config/hooks.rs`.
/// Restricted to owner sessions (enforced both by `policy::evaluate_tool` and here).
pub(crate) async fn exec_project_update(
    store: &Store,
    run: &VerifiedRun,
    args: ut_protocol::mcp::ProjectUpdateArgs,
) -> Result<Value, String> {
    if run.origin_kind != OriginKind::Owner {
        return Err("denied: project_update is restricted to owner sessions".to_owned());
    }
    let run_live = run.clone();
    let rec = store
        .write(move |tx| {
            ensure_run_live(tx, &run_live)
                .map_err(|e| ProjectEventError::Refused(format!("run no longer live: {e}")))?;
            let target = resolve_project_row(tx, &args.project)?;
            let input = crate::config::hooks::ProjectUpdateInput {
                name: args.name.as_deref(),
                group: args.group.as_deref(),
                summary: args.summary.as_deref(),
                root_path: args.root_path.as_deref(),
                aliases: args.aliases.as_deref(),
                pinned: args.pinned,
            };
            crate::config::hooks::update_project_in_tx(tx, &ProjectId(target.id), &input)
                .map_err(|err| ProjectEventError::Refused(err.message))
        })
        .await
        .map_err(|e| e.to_string())?;
    Ok(project_record_json(&rec))
}

/// `thread_launch`: create a top-level ACP thread under a project (or inherit the caller's project)
/// and optionally queue its initial prompt via `post_in_tx` so the hub dispatcher wakes the node's
/// ACP session immediately. Mirrors `t3_thread_launch` while preserving UnTread's capability ceiling.
pub(crate) async fn exec_thread_launch(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: ut_protocol::mcp::ThreadLaunchArgs,
    call_id: Option<&str>,
) -> Result<Value, String> {
    let title = clean_text(&args.title, THREAD_TITLE_MAX);
    if title.is_empty() {
        return Err("thread_launch requires a non-empty title".to_owned());
    }
    let message = args
        .message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(THREAD_MESSAGE_MAX).collect::<String>());
    let req_id = args
        .client_request_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let call_key = call_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let scoped = *access != ToolAccess::Full;
    let run_live = run.clone();
    let caller_lane = run.lane.0.clone();

    let out = store
        .write(move |tx| {
            ensure_run_live(tx, &run_live)
                .map_err(|e| ProjectEventError::Refused(format!("run no longer live: {e}")))?;

            let proj: Option<ResolvedProject> = match args.project.as_deref().map(str::trim) {
                Some(raw) if !raw.is_empty() => Some(resolve_project_row(tx, raw)?),
                _ => {
                    let inherited: Option<String> = tx
                        .prepare_cached("SELECT project_id FROM lanes WHERE id = ?1")?
                        .query_row([&caller_lane], |r| r.get(0))
                        .optional()?
                        .flatten();
                    match inherited {
                        Some(pid) => Some(resolve_project_row(tx, &pid)?),
                        None => None,
                    }
                }
            };

            if scoped && proj.is_none() {
                return Err(ProjectEventError::Refused(
                    "denied: outside owner DM/client, thread_launch requires an active work project (pass `project` or call `projects_list`)".into(),
                ));
            }

            let role = args
                .role
                .or_else(|| proj.as_ref().and_then(|p| wire_parse(&p.default_role)))
                .unwrap_or(RoleName::Main);
            if hub_only(role) || role_mode(role) == RoleMode::OneShot {
                return Err(ProjectEventError::Refused(
                    "this role cannot hold a thread".into(),
                ));
            }

            let workdir_path = args
                .workdir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| proj.as_ref().map(|p| p.root_path.clone()));
            let branch = args
                .branch
                .as_deref()
                .map(str::trim)
                .filter(|b| !b.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    let p = proj.as_ref()?;
                    crate::api::write::dir_default_branch(
                        &p.root_path,
                        p.config_json.as_deref()?,
                        workdir_path.as_deref()?,
                    )
                });
            if workdir_path.is_none() && (args.worktree || branch.is_some()) {
                return Err(ProjectEventError::Refused(
                    "a branch or worktree needs a working directory (project or workdir)".into(),
                ));
            }

            let domain = if proj.is_some() { Domain::Work } else { Domain::Personal };
            // Scope the inbox key by caller; transport call IDs are only unique within one run.
            let mut delegate_key = None;
            let task_id = if args.delegate {
                if message.is_none() {
                    return Err(ProjectEventError::Refused("delegate requires a non-empty message".into()));
                }
                if lane_is_work(tx, &caller_lane)? != (domain == Domain::Work) {
                    return Err(ProjectEventError::Refused("denied: cross-domain delegation".into()));
                }
                delegate_key = req_id.as_ref().map(|id| json!([&caller_lane, "request", id]).to_string())
                    .or_else(|| call_key.as_ref().map(|id| json!([&caller_lane, "call", &run_live.run_id, id]).to_string()));
                if let Some(key) = &delegate_key
                    && let Some((lane, input)) = tx.query_row(
                        "SELECT lane, id FROM inputs WHERE source = 'mcp_delegate' AND source_msg_id = ?1",
                        [key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                    ).optional()?
                {
                    // Return stored provenance even when a later run retries with different args.
                    let (task, parent_lane, parent_run, status, title, role, workdir): (
                        String,
                        String,
                        String,
                        String,
                        String,
                        String,
                        Option<String>,
                    ) = tx.query_row(
                        "SELECT t.id, l.parent_lane, l.parent_run, t.status, l.title, l.role, l.workdir_json
                         FROM lanes l JOIN tasks t ON t.lane = l.id AND t.id = l.task_id
                         WHERE l.id = ?1 AND l.relationship = 'delegate' AND l.parent_lane = ?2
                         AND l.project_id IS ?3 AND l.domain = ?4",
                        params![lane, caller_lane, proj.as_ref().map(|p| &p.id), crate::lane::wire_str(&domain)],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
                    ).optional()?.ok_or_else(|| ProjectEventError::Refused("delegate request scope mismatch".into()))?;
                    return Ok(json!({
                        "lane": lane, "input_id": input.to_string(), "task_id": task, "status": status,
                        "parent_lane": parent_lane, "parent_run": parent_run, "deduplicated": true,
                        "project_id": proj.as_ref().map(|p| &p.id), "project_name": proj.as_ref().map(|p| &p.name),
                        "title": title, "role": role, "domain": domain, "started": true,
                        "workdir": workdir.and_then(|w| serde_json::from_str::<WorkdirView>(&w).ok()),
                    }));
                }
                Some(crate::store::ids::next_task_id(tx)?)
            } else {
                None
            };
            let lane_id = match (&req_id, &task_id) {
                (_, Some(task)) => LaneId(format!("task:{task}")),
                (Some(cid), None) => deterministic_launch_lane(&caller_lane, cid),
                (None, None) => LaneId(crate::store::ids::new_thread_lane()),
            };
            let workdir = workdir_path.map(|path| WorkdirView {
                node: proj
                    .as_ref()
                    .and_then(|p| p.node_id.clone())
                    .map(DeviceId),
                path,
                branch: branch
                    .as_deref()
                    .map(|b| b.chars().take(THREAD_BRANCH_MAX).collect()),
                worktree: args.worktree,
            });
            let kind = if args.delegate { ThreadKind::Task } else { ThreadKind::General };
            let mut spec = LaneSpec::new(lane_id.0.clone(), kind, domain, role);
            spec.task_id = task_id.clone().map(ut_protocol::api::types::TaskId);
            spec.title = Some(title.clone());
            spec.project_id = proj.as_ref().map(|p| ProjectId(p.id.clone()));
            spec.workdir = workdir.clone();

            let created = ensure_lane(tx, &spec)
                .map_err(|e| ProjectEventError::Refused(e.to_string()))?;
            if let Some(task) = &task_id {
                if !created || !crate::lane::note_side_effect(tx, &run_live.run_id)
                    .map_err(|e| ProjectEventError::Refused(e.to_string()))?
                {
                    return Err(ProjectEventError::Refused("cannot create delegate".into()));
                }
                tx.execute(
                    "UPDATE lanes SET parent_lane = ?2, parent_run = ?3, relationship = 'delegate' WHERE id = ?1",
                    params![lane_id.0, caller_lane, run_live.run_id.0],
                )?;
                tx.execute(
                    "INSERT INTO tasks(id, lane, goal, status, created_at, parent_task)
                     VALUES (?1, ?2, ?3, 'queued', ?4, (SELECT id FROM tasks WHERE lane = ?5))",
                    params![task, lane_id.0, message, tx.now(), caller_lane],
                )?;
            }
            if created {
                if let Some(a) = &args.agent {
                    tx.prepare_cached("UPDATE lanes SET agent_override_json = ?2 WHERE id = ?1")?
                        .execute(params![
                            lane_id.0,
                            serde_json::to_string(a)
                                .map_err(|e| ProjectEventError::Refused(e.to_string()))?
                        ])?;
                }
                tx.emit(EntityKind::Thread, &lane_id.0, ChangeOp::Upsert)?;
                if let Some(p) = &proj {
                    tx.execute(
                        "UPDATE projects SET updated_at = ?2 WHERE id = ?1",
                        params![p.id, tx.now()],
                    )?;
                    tx.emit(EntityKind::Project, &p.id, ChangeOp::Upsert)?;
                }
            }

            let mut input_id: Option<String> = None;
            let mut started = false;
            if let Some(msg) = message {
                let dedup_token = req_id
                    .as_deref()
                    .or(call_key.as_deref())
                    .unwrap_or(&lane_id.0);
                let posted = post_in_tx(
                    tx,
                    &LaneEvent {
                        lane: lane_id.clone(),
                        kind: if args.delegate { InputKind::System } else { InputKind::User },
                        source: if args.delegate { "mcp_delegate" } else { "mcp_thread_launch" }.into(),
                        source_msg_id: delegate_key.unwrap_or_else(|| format!("{caller_lane}:{dedup_token}")),
                        origin: if args.delegate {
                            Origin { kind: OriginKind::System, label: "system@task".into() }
                        } else {
                            Origin { kind: OriginKind::Owner, label: format!("thread_launch:{caller_lane}") }
                        },
                        device: None,
                        payload: InputPayload {
                            text: msg,
                            ..InputPayload::default()
                        },
                        not_before: None,
                    },
                )
                .map_err(|e| ProjectEventError::Refused(e.to_string()))?;
                if args.delegate && posted.duplicate {
                    return Err(ProjectEventError::Refused("delegate input conflict".into()));
                }
                if !posted.duplicate {
                    tx.prepare_cached("UPDATE lanes SET last_item_at = ?2 WHERE id = ?1")?
                        .execute(params![lane_id.0, tx.now()])?;
                    tx.emit(EntityKind::Thread, &lane_id.0, ChangeOp::Upsert)?;
                }
                input_id = Some(posted.input.0);
                started = true;
            }

            let mut result = json!({
                "lane": lane_id,
                "project_id": proj.as_ref().map(|p| &p.id),
                "project_name": proj.as_ref().map(|p| &p.name),
                "title": title,
                "role": role,
                "domain": domain,
                "workdir": workdir,
                "input_id": input_id,
                "started": started,
                "deduplicated": !created,
            });
            if let Some(task) = task_id {
                result["task_id"] = json!(task);
                result["parent_lane"] = json!(caller_lane);
                result["parent_run"] = json!(run_live.run_id);
                result["status"] = json!("queued");
            }
            Ok::<_, ProjectEventError>(result)
        })
        .await
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// `thread_list`: list threads newest first, optionally scoped to one project.
pub(crate) async fn exec_thread_list(
    store: &Store,
    access: &ToolAccess,
    args: ut_protocol::mcp::ThreadListArgs,
) -> Result<Value, String> {
    let scoped = *access != ToolAccess::Full;
    let limit = args
        .limit
        .unwrap_or(THREAD_LIST_DEFAULT_LIMIT)
        .clamp(1, THREAD_LIST_MAX_LIMIT);
    let archived_filter = if args.include_archived {
        None
    } else {
        Some(false)
    };
    let project_arg = args.project.clone();
    let res = store
        .read(move |c| {
            let pid = match project_arg.as_deref().map(str::trim) {
                Some(raw) if !raw.is_empty() => Some(resolve_project_row(c, raw)?.id),
                _ => None,
            };
            // Over-fetch slightly when filtering out personal threads so the requested limit stays full.
            let fetch_limit = if scoped {
                limit.saturating_mul(2).min(200)
            } else {
                limit
            };
            let (rows, _) =
                crate::api::views::threads(c, pid.as_deref(), archived_filter, None, fetch_limit)?;
            let mut threads = Vec::new();
            for t in rows {
                if scoped && t.domain != Domain::Work {
                    continue;
                }
                threads.push(json!({
                    "lane": t.id,
                    "project_id": t.project_id,
                    "title": t.title,
                    "kind": t.kind,
                    "domain": t.domain,
                    "role": t.role,
                    "status": t.status,
                    "current_run": t.current_run,
                    "relation": t.relation,
                    "parent_lane": t.parent_lane,
                    "parent_run": t.parent_run,
                    "last_run_status": t.last_run_status,
                    "delegate_status": t.delegate_status,
                    "delegate_agent": t.delegate_agent,
                    "children_summary": t.children_summary,
                    "queued_inputs": t.queued_inputs,
                    "last_item_at": t.last_item_at,
                    "workdir": t.workdir,
                }));
                if threads.len() >= limit as usize {
                    break;
                }
            }
            Ok::<_, ProjectEventError>(json!({
                "count": threads.len(),
                "work_only": scoped,
                "threads": threads,
            }))
        })
        .await
        .map_err(|e| e.to_string())?;
    Ok(res)
}

/// `thread_read`: inspect a thread's status and recent timeline items (work-domain only when scoped).
pub(crate) async fn exec_thread_read(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: ut_protocol::mcp::ThreadReadArgs,
) -> Result<Value, String> {
    let scoped = *access != ToolAccess::Full;
    let lane = args.lane.trim().to_owned();
    if lane.is_empty() {
        return Err("thread_read requires a non-empty lane".to_owned());
    }
    let limit = args
        .limit
        .unwrap_or(THREAD_LIST_DEFAULT_LIMIT)
        .clamp(1, THREAD_LIST_MAX_LIMIT);
    let before = args.before.clone();
    let caller_lane = run.lane.0.clone();
    let caller_is_job_like = job_like(run);

    let res = store
        .read(move |c| {
            let Some(thread) = crate::api::views::thread(c, &lane)? else {
                return Err(ProjectEventError::Refused(format!(
                    "unknown thread `{lane}`"
                )));
            };
            if scoped && thread.domain != Domain::Work {
                let own_work =
                    lane == caller_lane && !caller_is_job_like && lane_is_work(c, &lane)?;
                if !own_work {
                    return Err(ProjectEventError::Refused(
                        "denied: reading personal/main threads requires owner DM or client".into(),
                    ));
                }
            }
            let (items, more) =
                crate::api::views::thread_items(c, &lane, before.as_deref(), limit)?;
            let progress = crate::api::views::progress(c, &lane)?;
            let serialized_items: Vec<Value> = items
                .into_iter()
                .map(|item| serde_json::to_value(item).unwrap_or(Value::Null))
                .collect();
            Ok::<_, ProjectEventError>(json!({
                "thread": {
                    "lane": thread.id,
                    "project_id": thread.project_id,
                    "title": thread.title,
                    "kind": thread.kind,
                    "domain": thread.domain,
                    "role": thread.role,
                    "status": thread.status,
                    "current_run": thread.current_run,
                    "relation": thread.relation,
                    "parent_lane": thread.parent_lane,
                    "parent_run": thread.parent_run,
                    "last_run_status": thread.last_run_status,
                    "delegate_status": thread.delegate_status,
                    "delegate_agent": thread.delegate_agent,
                    "children_summary": thread.children_summary,
                    "queued_inputs": thread.queued_inputs,
                    "last_item_at": thread.last_item_at,
                    "workdir": thread.workdir,
                    "progress": progress,
                },
                "more": more,
                "count": serialized_items.len(),
                "items": serialized_items,
            }))
        })
        .await
        .map_err(|e| e.to_string())?;
    Ok(res)
}

/// `thread_send`: enqueue a prompt on an existing thread and wake its ACP run.
pub(crate) async fn exec_thread_send(
    store: &Store,
    run: &VerifiedRun,
    access: &ToolAccess,
    args: ut_protocol::mcp::ThreadSendArgs,
    call_id: Option<&str>,
) -> Result<Value, String> {
    let lane_raw = args.lane.trim().to_owned();
    if lane_raw.is_empty() {
        return Err("thread_send requires a non-empty lane".to_owned());
    }
    let msg: String = args
        .message
        .trim()
        .chars()
        .take(THREAD_MESSAGE_MAX)
        .collect();
    if msg.is_empty() {
        return Err("thread_send requires a non-empty message".to_owned());
    }
    let scoped = *access != ToolAccess::Full;
    let run_live = run.clone();
    let caller_lane = run.lane.0.clone();
    let req_id = args
        .client_request_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let call_key = call_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let out = store
        .write(move |tx| {
            ensure_run_live(tx, &run_live)
                .map_err(|e| ProjectEventError::Refused(format!("run no longer live: {e}")))?;
            let row: Option<(String, String, bool)> = tx
                .prepare_cached("SELECT kind, domain, archived FROM lanes WHERE id = ?1")?
                .query_row([&lane_raw], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()?;
            let Some((kind_str, domain_str, archived)) = row else {
                return Err(ProjectEventError::Refused(format!(
                    "unknown thread `{lane_raw}`"
                )));
            };
            let kind = wire_parse::<ThreadKind>(&kind_str).unwrap_or(ThreadKind::General);
            if kind == ThreadKind::Feishu {
                return Err(ProjectEventError::Refused(
                    "Feishu mirrors are read-only".into(),
                ));
            }
            if kind == ThreadKind::Main || lane_raw == crate::lane::MAIN_LANE {
                return Err(ProjectEventError::Refused(
                    "denied: thread_send cannot target console:main".into(),
                ));
            }
            if scoped && domain_str != "work" {
                return Err(ProjectEventError::Refused(
                    "denied: outside owner DM/client, thread_send can only target work-domain threads".into(),
                ));
            }

            let dedup_token = req_id
                .as_deref()
                .or(call_key.as_deref())
                .map(str::to_owned)
                .unwrap_or_else(|| crate::store::ids::new_id("ts"));
            let lane_id = LaneId(lane_raw.clone());
            let posted = post_in_tx(
                tx,
                &LaneEvent {
                    lane: lane_id.clone(),
                    kind: InputKind::User,
                    source: "mcp_thread_send".into(),
                    source_msg_id: format!("{caller_lane}:{lane_raw}:{dedup_token}"),
                    origin: Origin {
                        kind: OriginKind::Owner,
                        label: format!("thread_send:{caller_lane}"),
                    },
                    device: None,
                    payload: InputPayload {
                        text: msg,
                        ..InputPayload::default()
                    },
                    not_before: None,
                },
            )
            .map_err(|e| ProjectEventError::Refused(e.to_string()))?;

            if !posted.duplicate {
                tx.prepare_cached("UPDATE lanes SET last_item_at = ?2 WHERE id = ?1")?
                    .execute(params![lane_raw, tx.now()])?;
                if archived {
                    tx.prepare_cached("UPDATE lanes SET archived = 0 WHERE id = ?1")?
                        .execute([&lane_raw])?;
                }
                tx.emit(EntityKind::Thread, &lane_raw, ChangeOp::Upsert)?;
            }

            Ok::<_, ProjectEventError>(json!({
                "lane": lane_id,
                "input_id": posted.input,
                "deduplicated": posted.duplicate,
            }))
        })
        .await
        .map_err(|e| e.to_string())?;
    Ok(out)
}
