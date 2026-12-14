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
use ut_protocol::api::types::{LaneId, OriginKind, ProjectId, RunId};
use ut_protocol::api::views::{EntityKind, EntityRef, ProgressView, WaitingKind, WaitingView};

use super::policy::ToolAccess;
use super::token::{VerifiedRun, ensure_run_live};
use crate::store::{Store, StoreError, fts, now_ms};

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
