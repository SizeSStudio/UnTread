//! `/api/v1` project command hooks (`ProjectAdd`, `ProjectGroupSet`, `ProjectPatrolNow`, `ActionRun`).
//!
//! Runs inside the `/api/v1` write transaction that records `client_ops`, so retries get the exact
//! same receipt. After commit, `ProjectPatrolNow` and `ActionRun` wake the dispatcher through
//! [`Lanes::wake`] (in addition to `change_log`'s seq watch).

use std::path::Path;
use std::sync::Arc;

use rusqlite::{OptionalExtension, params};
use serde_json::json;
use ut_protocol::api::project::{ActionNodeSel, ActionRun, ProjectFile};
use ut_protocol::api::types::{
    ActionId, DeviceId, Domain, LaneId, Origin, OriginKind, ProjectId, RoleName,
};
use ut_protocol::api::views::{EntityKind, ProjectEventCategory, ThreadKind, WorkdirView};
use ut_protocol::api::{ApiError, Command, ErrorCode, WriteResult};

use super::project::{parse_project, project_aliases, slug_from_name};
use super::roles::{RoleMode, hub_only, role_mode};
use super::{looks_like_internal_id, sha256_hex};
use crate::api::{CommandHooks, WriteCtx, api_error};
use crate::lane::{
    InputKind, InputPayload, LaneError, LaneEvent, LaneSpec, Lanes, ensure_lane, post_in_tx,
    wire_str,
};
use crate::store::{ChangeOp, WriteTx, ids};

/// Maximum characters stored in `projects.name` and each alias entry.
const MAX_NAME_CHARS: usize = 120;
/// Maximum characters stored in `projects.group_name`.
const MAX_GROUP_CHARS: usize = 48;
/// Maximum characters stored in `projects.summary`.
const MAX_SUMMARY_CHARS: usize = 20_000;

/// Inputs for creating an active work project inside a hub write transaction.
/// Shared by `/api/v1` (`Command::ProjectAdd`) and `untread` MCP (`project_create`).
#[derive(Debug, Clone, Default)]
pub(crate) struct ProjectCreateInput<'a> {
    pub root_path: Option<&'a str>,
    pub node: Option<&'a DeviceId>,
    pub name: Option<&'a str>,
    pub group: Option<&'a str>,
    pub summary: Option<&'a str>,
    pub aliases: Option<&'a [String]>,
    pub pinned: Option<bool>,
    /// `/api/v1` `Command::ProjectAdd` requires a non-empty `path`; MCP `project_create` allows
    /// virtual projects with no `root_path` when `name` is provided.
    pub require_path: bool,
}

/// Partial-update payload for an existing active work project inside a hub write transaction.
/// Shared by `/api/v1` (`Command::ProjectGroupSet`, `Command::ProjectPin`) and `untread` MCP (`project_update`).
#[derive(Debug, Clone, Default)]
pub(crate) struct ProjectUpdateInput<'a> {
    pub name: Option<&'a str>,
    pub group: Option<&'a str>,
    pub summary: Option<&'a str>,
    pub root_path: Option<&'a str>,
    pub aliases: Option<&'a [String]>,
    pub pinned: Option<bool>,
}

/// Snapshot of a created or updated project row returned to hub callers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectRecord {
    pub id: ProjectId,
    pub slug: String,
    pub name: String,
    pub group: Option<String>,
    pub summary: Option<String>,
    pub root_path: String,
    pub node_id: Option<String>,
    pub default_role: String,
    pub aliases: Vec<String>,
    pub pinned: bool,
    pub config_path: Option<String>,
    pub config_error: Option<String>,
}

/// Registered with the `/api/v1` server alongside [`crate::outbox::OutboxHooks`] via
/// [`crate::api::CompositeHooks`].
#[derive(Clone, Default)]
pub struct ProjectHooks {
    lanes: Option<Lanes>,
    capture: Option<Arc<crate::kb::CaptureQueue>>,
    automations: Option<Arc<crate::boot::automations::AutomationRunner>>,
}

impl ProjectHooks {
    pub fn new(lanes: Lanes) -> Self {
        Self {
            lanes: Some(lanes),
            capture: None,
            automations: None,
        }
    }

    pub fn with_capture(mut self, capture: Arc<crate::kb::CaptureQueue>) -> Self {
        self.capture = Some(capture);
        self
    }

    pub fn with_automations(
        mut self,
        automations: Arc<crate::boot::automations::AutomationRunner>,
    ) -> Self {
        self.automations = Some(automations);
        self
    }
}

impl CommandHooks for ProjectHooks {
    fn write_in_tx(
        &self,
        tx: &WriteTx<'_>,
        ctx: &WriteCtx,
        cmd: &Command,
    ) -> Option<Result<WriteResult, Box<ApiError>>> {
        let r = match cmd {
            Command::ProjectAdd {
                path,
                node,
                name,
                group,
                summary,
            } => project_add_in_tx(
                tx,
                path,
                node.as_ref(),
                name.as_deref(),
                group.as_deref(),
                summary.as_deref(),
            ),
            Command::ProjectGroupSet { project, group } => {
                project_group_set_in_tx(tx, project, group.as_deref())
            }
            Command::ProjectPatrolNow { project } => project_patrol_now_in_tx(tx, ctx, project),
            Command::ProjectDefinitionSet { project, summary } => {
                project_definition_set_in_tx(tx, project, summary)
            }
            Command::ProjectNoteAdd {
                project,
                text,
                category,
            } => project_note_add_in_tx(tx, project, text, *category, self.capture.clone()),
            Command::MiscEventAssign { event_id, project } => {
                misc_event_assign_in_tx(tx, event_id, project)
            }
            Command::MiscEventReassign {
                event_id,
                from_project,
                project,
            } => misc_event_reassign_in_tx(tx, event_id, from_project, project),
            Command::MiscEventDismiss { event_id } => misc_event_dismiss_in_tx(tx, event_id),
            Command::EventResolve { event_id, state } => event_resolve_in_tx(tx, *event_id, state),
            Command::EventPromoteProject {
                event_id,
                name,
                group,
            } => event_promote_project_in_tx(tx, *event_id, name, group.as_deref()),
            Command::BriefingRefresh => briefing_refresh_in_tx(tx),
            Command::ActionRun { project, action } => action_run_in_tx(tx, ctx, project, action),
            Command::ProjectAutomationRun {
                project,
                automation_id,
            } => project_automation_run_in_tx(tx, project, automation_id),
            Command::ProjectAutomationToggle {
                project,
                automation_id,
                enabled,
            } => project_automation_toggle_in_tx(tx, project, automation_id, *enabled),
            Command::ProjectArchive { project, archived } => {
                project_archive_in_tx(tx, project, *archived)
            }
            Command::ProjectPin { project, pinned } => project_pin_in_tx(tx, project, *pinned),
            _ => return None,
        };
        Some(r)
    }

    fn after_commit(&self, cmd: &Command) {
        if let Command::ProjectAutomationRun {
            project,
            automation_id,
        } = cmd
            && let Some(runner) = &self.automations
        {
            runner.trigger_now(project.clone(), automation_id.clone());
        }
        let Some(lanes) = &self.lanes else {
            return;
        };
        if matches!(
            cmd,
            Command::ProjectPatrolNow { .. } | Command::ActionRun { .. }
        ) {
            lanes.wake();
        }
    }
}

fn bad_request(msg: impl Into<String>) -> Box<ApiError> {
    Box::new(api_error(ErrorCode::BadRequest, msg))
}

fn not_found(msg: impl Into<String>) -> Box<ApiError> {
    Box::new(api_error(ErrorCode::NotFound, msg))
}

fn forbidden(msg: impl Into<String>) -> Box<ApiError> {
    Box::new(api_error(ErrorCode::Forbidden, msg))
}

fn internal_err(e: impl std::fmt::Display) -> Box<ApiError> {
    tracing::warn!(error = %e, "project hook failed");
    Box::new(api_error(ErrorCode::Internal, "internal error"))
}

fn lane_err(e: LaneError) -> Box<ApiError> {
    match e {
        LaneError::UnknownLane(l) => not_found(format!("no such thread {l}")),
        LaneError::Store(s) => internal_err(s),
        other => Box::new(api_error(ErrorCode::Conflict, other.to_string())),
    }
}

fn normalize_group(group: Option<&str>) -> Option<String> {
    group
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(MAX_GROUP_CHARS).collect())
}

fn normalize_summary(summary: Option<&str>) -> Option<String> {
    summary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(MAX_SUMMARY_CHARS).collect())
}

fn validate_project_name(raw: &str) -> Result<String, Box<ApiError>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(bad_request("project name cannot be empty"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(bad_request("project name contains control characters"));
    }
    if looks_like_internal_id(trimmed) {
        return Err(bad_request(
            "project name must be a display name, not an internal id",
        ));
    }
    Ok(trimmed.chars().take(MAX_NAME_CHARS).collect())
}

fn normalize_aliases(raw: &[String]) -> Result<Vec<String>, Box<ApiError>> {
    let mut out = Vec::new();
    for entry in raw {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().any(char::is_control) {
            return Err(bad_request(
                "project aliases cannot contain control characters",
            ));
        }
        if looks_like_internal_id(trimmed) {
            return Err(bad_request(
                "project aliases must be display names, not internal ids",
            ));
        }
        let capped: String = trimmed.chars().take(MAX_NAME_CHARS).collect();
        if !out
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(&capped))
        {
            out.push(capped);
        }
    }
    Ok(out)
}

fn minimal_project_file(
    name: &str,
    slug: &str,
    group: Option<&str>,
    aliases: Vec<String>,
) -> ProjectFile {
    ProjectFile {
        version: 1,
        name: name.to_owned(),
        slug: Some(slug.to_owned()),
        group: group.map(str::to_owned),
        dirs: Vec::new(),
        aliases,
        sources: Vec::new(),
        patrol: None,
        actions: Vec::new(),
        automations: Vec::new(),
        views: Vec::new(),
        roles: None,
        outbound: Vec::new(),
    }
}

struct LoadedYaml {
    name: String,
    base_slug: String,
    group_name: Option<String>,
    config_path: Option<String>,
    config_hash: Option<String>,
    config_json: Option<String>,
    config_error: Option<String>,
    default_role: String,
}

fn load_yaml_at_root(root_path: &str, fallback_name: &str) -> Result<LoadedYaml, Box<ApiError>> {
    let yaml_path = Path::new(root_path).join("ut-project.yaml");
    match std::fs::read_to_string(&yaml_path) {
        Ok(yaml) => match parse_project(&yaml) {
            Ok(parsed) => {
                let name = parsed.file.name.trim().to_owned();
                let group_name = normalize_group(parsed.file.group.as_deref());
                let default_role = parsed
                    .file
                    .roles
                    .as_ref()
                    .and_then(|r| r.default)
                    .map(|r| wire_str(&r))
                    .unwrap_or_else(|| "main".to_owned());
                let json = serde_json::to_string(&parsed.file).map_err(internal_err)?;
                Ok(LoadedYaml {
                    name,
                    base_slug: parsed.slug,
                    group_name,
                    config_path: Some(yaml_path.to_string_lossy().into_owned()),
                    config_hash: Some(parsed.hash),
                    config_json: Some(json),
                    config_error: None,
                    default_role,
                })
            }
            Err(err) => Ok(LoadedYaml {
                name: fallback_name.to_owned(),
                base_slug: slug_from_name(fallback_name),
                group_name: None,
                config_path: Some(yaml_path.to_string_lossy().into_owned()),
                config_hash: Some(sha256_hex(yaml.as_bytes())),
                config_json: None,
                config_error: Some(err.issues().join("; ")),
                default_role: "main".to_owned(),
            }),
        },
        Err(_) => Ok(LoadedYaml {
            name: fallback_name.to_owned(),
            base_slug: slug_from_name(fallback_name),
            group_name: None,
            config_path: None,
            config_hash: None,
            config_json: None,
            config_error: None,
            default_role: "main".to_owned(),
        }),
    }
}

fn project_archive_in_tx(
    tx: &WriteTx<'_>,
    project: &ProjectId,
    archived: bool,
) -> Result<WriteResult, Box<ApiError>> {
    let exists: Option<Option<i64>> = tx
        .prepare_cached("SELECT archived_at FROM projects WHERE id = ?1")
        .map_err(internal_err)?
        .query_row([&project.0], |r| r.get(0))
        .optional()
        .map_err(internal_err)?;
    let Some(prev_archived) = exists else {
        return Err(not_found("no such project"));
    };
    let now = tx.now();
    if archived {
        let ts = prev_archived.unwrap_or(now);
        tx.prepare_cached("UPDATE projects SET archived_at = ?2, updated_at = ?3 WHERE id = ?1")
            .map_err(internal_err)?
            .execute(params![project.0, ts, now])
            .map_err(internal_err)?;
        // Active sidebar lists exclude archived projects; emit Delete so live clients remove it cleanly.
        tx.emit(EntityKind::Project, &project.0, ChangeOp::Delete)
            .map_err(internal_err)?;
    } else {
        tx.prepare_cached("UPDATE projects SET archived_at = NULL, updated_at = ?2 WHERE id = ?1")
            .map_err(internal_err)?
            .execute(params![project.0, now])
            .map_err(internal_err)?;
        tx.emit(EntityKind::Project, &project.0, ChangeOp::Upsert)
            .map_err(internal_err)?;
    }
    Ok(WriteResult::Done)
}

fn project_definition_set_in_tx(
    tx: &WriteTx<'_>,
    project: &ProjectId,
    summary: &str,
) -> Result<WriteResult, Box<ApiError>> {
    let exists: bool = tx
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1 AND archived_at IS NULL)",
        )
        .map_err(internal_err)?
        .query_row([&project.0], |r| r.get(0))
        .map_err(internal_err)?;
    if !exists {
        return Err(not_found("no such project"));
    }
    tx.prepare_cached("UPDATE projects SET summary = ?2, updated_at = ?3 WHERE id = ?1")
        .map_err(internal_err)?
        .execute(params![
            project.0,
            summary.chars().take(20_000).collect::<String>(),
            tx.now()
        ])
        .map_err(internal_err)?;
    tx.emit(EntityKind::Project, &project.0, ChangeOp::Upsert)
        .map_err(internal_err)?;
    Ok(WriteResult::Done)
}

fn project_note_add_in_tx(
    tx: &WriteTx<'_>,
    project: &ProjectId,
    text: &str,
    category: ProjectEventCategory,
    capture: Option<Arc<crate::kb::CaptureQueue>>,
) -> Result<WriteResult, Box<ApiError>> {
    let exists: bool = tx
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1 AND archived_at IS NULL)",
        )
        .map_err(internal_err)?
        .query_row([&project.0], |r| r.get(0))
        .map_err(internal_err)?;
    if !exists {
        return Err(not_found("no such project"));
    }
    let now = tx.now();
    let id = ids::new_id("pe");
    let category = serde_json::to_value(category)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "note".into());
    let text: String = text.chars().take(20_000).collect();
    tx.prepare_cached(
        "INSERT INTO project_events(id, project_id, category, title, summary, source, occurred_at, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'owner', ?6, ?6)",
    )
    .map_err(internal_err)?
    .execute(params![
        id.clone(),
        project.0,
        category.clone(),
        text.clone(),
        text.clone(),
        now
    ])
    .map_err(internal_err)?;
    tx.emit(EntityKind::Project, &project.0, ChangeOp::Upsert)
        .map_err(internal_err)?;
    if let Some(capture) = capture {
        let payload = serde_json::json!({
            "kind": "project_note",
            "project_id": project.0,
            "category": category,
            "text": text,
            "occurred_at": now,
        })
        .to_string();
        let capture_id = format!("project-note:{id}");
        // The capture queue is a migration aid. Keep its disk I/O off the hub writer path.
        std::thread::spawn(move || {
            if let Err(error) = capture.append_payload(
                &capture_id,
                "owner@desktop",
                "project_event",
                "hub",
                now,
                "project-event-v1",
                "rust-v030",
                &payload,
            ) {
                tracing::warn!(%error, "project note migration capture failed");
            }
        });
    }
    Ok(WriteResult::Done)
}

fn misc_event_assign_in_tx(
    tx: &WriteTx<'_>,
    event_id: &str,
    project: &ProjectId,
) -> Result<WriteResult, Box<ApiError>> {
    let project_exists: bool = tx
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1 AND archived_at IS NULL)",
        )
        .map_err(internal_err)?
        .query_row([&project.0], |r| r.get(0))
        .map_err(internal_err)?;
    if !project_exists {
        return Err(not_found("no such project"));
    }
    // `Query::ProjectEvents` hands out `event:<id>` for ledger rows and `pe_…` ids for timeline rows;
    // accept exactly what it returned (and a bare ledger id from older clients).
    let ledger_id = event_id
        .strip_prefix("event:")
        .unwrap_or(event_id)
        .parse::<i64>()
        .ok();
    let changed = match ledger_id {
        Some(id) => tx
            .prepare_cached(
                "UPDATE events SET project_id = ?2
                 WHERE id = ?1 AND project_id IS NULL AND state IN ('open', 'seen')",
            )
            .map_err(internal_err)?
            .execute(params![id, project.0])
            .map_err(internal_err)?,
        None if event_id.starts_with("event:") => {
            return Err(bad_request("invalid event id"));
        }
        None => tx
            .prepare_cached(
                "UPDATE project_events SET project_id = ?2
                 WHERE id = ?1 AND project_id IS NULL AND dismissed_at IS NULL",
            )
            .map_err(internal_err)?
            .execute(params![event_id, project.0])
            .map_err(internal_err)?,
    };
    if changed == 0 {
        return Err(not_found("no such unassigned event"));
    }
    tx.emit(EntityKind::Project, &project.0, ChangeOp::Upsert)
        .map_err(internal_err)?;
    Ok(WriteResult::Done)
}

fn misc_event_reassign_in_tx(
    tx: &WriteTx<'_>,
    event_id: &str,
    from_project: &ProjectId,
    project: &ProjectId,
) -> Result<WriteResult, Box<ApiError>> {
    let project_exists: bool = tx
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1 AND archived_at IS NULL)",
        )
        .map_err(internal_err)?
        .query_row([&project.0], |r| r.get(0))
        .map_err(internal_err)?;
    if !project_exists {
        return Err(not_found("no such project"));
    }
    if project == from_project {
        return Err(bad_request("请选择其他项目"));
    }
    // Mail and imported timeline rows have a separate authoritative source and linked records.
    let id = event_id
        .strip_prefix("event:")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|id| event_id == format!("event:{id}") && *id > 0)
        .ok_or_else(|| bad_request("无效的消息事件"))?;
    let changed = tx
        .execute(
            "UPDATE events SET project_id = ?2 WHERE id = ?1 AND project_id = ?3
             AND domain = 'work' AND source = 'feishu'",
            params![id, project.0, from_project.0],
        )
        .map_err(internal_err)?;
    if changed == 0 {
        return Err(Box::new(api_error(
            ErrorCode::Conflict,
            "归属已变化或事件不可更正，请重新打开项目核对".to_owned(),
        )));
    }
    for pid in [from_project, project] {
        tx.emit(EntityKind::Project, &pid.0, ChangeOp::Upsert)
            .map_err(internal_err)?;
    }
    Ok(WriteResult::Done)
}

fn misc_event_dismiss_in_tx(
    tx: &WriteTx<'_>,
    event_id: &str,
) -> Result<WriteResult, Box<ApiError>> {
    let now = tx.now();
    let ledger_id = event_id
        .strip_prefix("event:")
        .unwrap_or(event_id)
        .parse::<i64>()
        .ok();
    let (changed, dismissed_summary): (usize, Option<String>) = match ledger_id {
        Some(id) => {
            let summary: Option<String> = tx
                .prepare_cached("SELECT summary FROM events WHERE id = ?1")
                .map_err(internal_err)?
                .query_row([id], |r| r.get(0))
                .optional()
                .map_err(internal_err)?;
            let n = tx
                .prepare_cached(
                    "UPDATE events
                     SET state = 'dropped', done_at = ?2, done_by = 'owner@dismiss'
                     WHERE id = ?1 AND project_id IS NULL AND state IN ('open', 'seen')",
                )
                .map_err(internal_err)?
                .execute(params![id, now])
                .map_err(internal_err)?;
            (n, summary)
        }
        None if event_id.starts_with("event:") => {
            return Err(bad_request("invalid event id"));
        }
        None => {
            let summary: Option<String> = tx
                .prepare_cached("SELECT title FROM project_events WHERE id = ?1")
                .map_err(internal_err)?
                .query_row([event_id], |r| r.get(0))
                .optional()
                .map_err(internal_err)?;
            let n = tx
                .prepare_cached(
                    "UPDATE project_events SET dismissed_at = ?2
                     WHERE id = ?1 AND project_id IS NULL AND dismissed_at IS NULL",
                )
                .map_err(internal_err)?
                .execute(params![event_id, now])
                .map_err(internal_err)?;
            (n, summary)
        }
    };
    if changed == 0 {
        return Err(not_found("no such unassigned event"));
    }
    if let Some(text) = dismissed_summary.as_deref() {
        let _ = crate::soul::record_dismissal_in_tx(
            tx,
            crate::push::DismissalKind::Suggestion,
            text,
            Some("owner_dismiss"),
        );
    }
    Ok(WriteResult::Done)
}

fn event_resolve_in_tx(
    tx: &WriteTx<'_>,
    event_id: i64,
    state: &str,
) -> Result<WriteResult, Box<ApiError>> {
    let next = state.trim();
    if !matches!(next, "done" | "dropped" | "seen") {
        return Err(bad_request("state must be done, dropped, or seen"));
    }
    let now = tx.now();
    let row: Option<Option<String>> = tx
        .prepare_cached("SELECT meta_json FROM events WHERE id = ?1")
        .map_err(internal_err)?
        .query_row([event_id], |r| r.get(0))
        .optional()
        .map_err(internal_err)?;
    let Some(meta_raw) = row else {
        return Err(not_found("no such event"));
    };
    tx.prepare_cached(
        "UPDATE events SET state = ?2, done_at = ?3, done_by = 'owner' WHERE id = ?1",
    )
    .map_err(internal_err)?
    .execute(params![event_id, next, now])
    .map_err(internal_err)?;
    if matches!(next, "done" | "dropped")
        && let Some(meta) = meta_raw.as_deref().and_then(|s| {
            serde_json::from_str::<crate::sources::mail_lifecycle::MailEventMeta>(s).ok()
        })
    {
        let mut pe_ids: Vec<String> = Vec::new();
        if let Some(pe_id) = meta.unassigned_event_id {
            pe_ids.push(pe_id);
        }
        if !meta.mail_id.is_empty() {
            pe_ids.push(crate::sources::kb_writer::project_event_id(&format!(
                "feishu:mail:{}",
                meta.mail_id
            )));
        }
        for u in &meta.thread_updates {
            if !u.mail_id.is_empty() {
                pe_ids.push(crate::sources::kb_writer::project_event_id(&format!(
                    "feishu:mail:{}",
                    u.mail_id
                )));
            }
        }
        for pe_id in pe_ids {
            let _ = tx.execute(
                "UPDATE project_events SET dismissed_at = ?2 WHERE id = ?1 AND project_id IS NULL",
                params![pe_id, now],
            );
        }
    }
    tx.emit(
        EntityKind::Waiting,
        &format!("event:{event_id}"),
        ChangeOp::Delete,
    )
    .map_err(internal_err)?;
    Ok(WriteResult::Done)
}

fn event_promote_project_in_tx(
    tx: &WriteTx<'_>,
    event_id: i64,
    name: &str,
    group: Option<&str>,
) -> Result<WriteResult, Box<ApiError>> {
    let clean_name = name.trim();
    if clean_name.is_empty() {
        return Err(bad_request("project name cannot be empty"));
    }
    let row: Option<(Option<String>, String, Option<String>)> = tx
        .prepare_cached("SELECT project_id, summary, meta_json FROM events WHERE id = ?1")
        .map_err(internal_err)?
        .query_row([event_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()
        .map_err(internal_err)?;
    let Some((existing_pid, summary, meta_raw)) = row else {
        return Err(not_found("no such event"));
    };
    if let Some(pid) = existing_pid {
        return Ok(WriteResult::ProjectAdded {
            project: ProjectId(pid),
        });
    }

    let mut meta: crate::sources::mail_lifecycle::MailEventMeta = meta_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    let mut aliases = meta.suggested_aliases.clone();
    for a in crate::sources::mail_lifecycle::derive_project_aliases(clean_name) {
        if !aliases.iter().any(|x| x.eq_ignore_ascii_case(&a)) {
            aliases.push(a);
        }
    }
    let base_slug = slug_from_name(clean_name);
    let slug = unique_slug(tx, &base_slug).map_err(internal_err)?;
    let project_file = ProjectFile {
        version: 1,
        name: clean_name.to_owned(),
        slug: Some(slug.clone()),
        group: normalize_group(group),
        dirs: Vec::new(),
        aliases,
        sources: Vec::new(),
        patrol: None,
        actions: Vec::new(),
        automations: Vec::new(),
        views: Vec::new(),
        roles: None,
        outbound: Vec::new(),
    };
    let config_json = serde_json::to_string(&project_file).map_err(internal_err)?;
    let id = ids::new_id("pj");
    let now = tx.now();
    let group_name = normalize_group(group);
    tx.prepare_cached(
        "INSERT INTO projects(id, slug, name, node_id, root_path, config_path, config_hash,
                              config_json, config_error, default_role, group_name, summary, created_at, updated_at)
         VALUES (?1, ?2, ?3, NULL, '', NULL, NULL, ?4, NULL, 'main', ?5, ?6, ?7, ?7)",
    )
    .map_err(internal_err)?
    .execute(params![id, slug, clean_name, config_json, group_name, summary, now])
    .map_err(internal_err)?;

    meta.suggested_project = None;
    let updated_meta = serde_json::to_string(&meta).map_err(internal_err)?;
    tx.execute(
        "UPDATE events SET project_id = ?2, meta_json = ?3 WHERE id = ?1",
        params![event_id, id, updated_meta],
    )
    .map_err(internal_err)?;
    if let Some(pe_id) = &meta.unassigned_event_id {
        let _ = tx.execute(
            "UPDATE project_events SET project_id = ?2, dismissed_at = NULL WHERE id = ?1",
            params![pe_id, id],
        );
    }
    if let Some(prep_lane) = &meta.prep_lane {
        let _ = tx.execute(
            "UPDATE lanes SET project_id = ?2 WHERE id = ?1 AND project_id IS NULL",
            params![prep_lane, id],
        );
        let _ = tx.emit(EntityKind::Thread, prep_lane, ChangeOp::Upsert);
    }
    tx.emit(EntityKind::Project, &id, ChangeOp::Upsert)
        .map_err(internal_err)?;
    tx.emit(
        EntityKind::Waiting,
        &format!("event:{event_id}"),
        ChangeOp::Upsert,
    )
    .map_err(internal_err)?;
    Ok(WriteResult::ProjectAdded {
        project: ProjectId(id),
    })
}

fn briefing_refresh_in_tx(tx: &WriteTx<'_>) -> Result<WriteResult, Box<ApiError>> {
    let now = tx.now();
    let briefing = crate::api::views::synthesize_briefing(tx, now).map_err(internal_err)?;
    tx.prepare_cached(
        "INSERT INTO briefings(date_label, generated_at, verdict, must_reply_count, source_label, whisper)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )
    .map_err(internal_err)?
    .execute(params![
        briefing.date_label,
        briefing.generated_at,
        briefing.verdict,
        briefing.must_reply_count,
        briefing.source_label,
        briefing.whisper,
    ])
    .map_err(internal_err)?;
    Ok(WriteResult::Done)
}

fn basename_from_path(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or("project")
        .to_owned()
}

fn unique_slug(tx: &WriteTx<'_>, base: &str) -> rusqlite::Result<String> {
    let base = if base.is_empty() { "project" } else { base };
    let exists = |candidate: &str| -> rusqlite::Result<bool> {
        tx.prepare_cached("SELECT EXISTS(SELECT 1 FROM projects WHERE slug = ?1)")?
            .query_row([candidate], |r| r.get(0))
    };
    if !exists(base)? {
        return Ok(base.to_owned());
    }
    for n in 2..100u32 {
        let suffix = format!("-{n}");
        let prefix: String = base
            .chars()
            .take(64usize.saturating_sub(suffix.len()))
            .collect();
        let candidate = format!("{}{suffix}", prefix.trim_end_matches('-'));
        if !exists(&candidate)? {
            return Ok(candidate);
        }
    }
    loop {
        let suffix = format!("-{:04x}", fastrand::u16(..));
        let prefix: String = base
            .chars()
            .take(64usize.saturating_sub(suffix.len()))
            .collect();
        let candidate = format!("{}{suffix}", prefix.trim_end_matches('-'));
        if !exists(&candidate)? {
            return Ok(candidate);
        }
    }
}

pub(crate) fn create_project_in_tx(
    tx: &WriteTx<'_>,
    input: &ProjectCreateInput<'_>,
) -> Result<ProjectRecord, Box<ApiError>> {
    let root_path = input.root_path.map(str::trim).unwrap_or("");
    if input.require_path && root_path.is_empty() {
        return Err(bad_request("project path cannot be empty"));
    }
    if root_path.chars().any(char::is_control) {
        return Err(bad_request("project path contains control characters"));
    }
    let explicit_name = match input.name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(validate_project_name(raw)?),
        None => None,
    };
    if root_path.is_empty() && explicit_name.is_none() {
        return Err(bad_request(
            "project_create requires a non-empty name or root_path",
        ));
    }
    let explicit_aliases = match input.aliases {
        Some(raw) => Some(normalize_aliases(raw)?),
        None => None,
    };
    let node_id = input
        .node
        .map(|d| d.0.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let (
        mut name,
        mut base_slug,
        mut group_name,
        config_path,
        config_hash,
        mut config_json,
        config_error,
        role,
    ) = if !root_path.is_empty() {
        let fallback_name = basename_from_path(root_path);
        let loaded = load_yaml_at_root(root_path, &fallback_name)?;
        (
            loaded.name,
            loaded.base_slug,
            loaded.group_name,
            loaded.config_path,
            loaded.config_hash,
            loaded.config_json,
            loaded.config_error,
            loaded.default_role,
        )
    } else {
        let nm = explicit_name.clone().unwrap_or_default();
        let slug = slug_from_name(&nm);
        (nm, slug, None, None, None, None, None, "main".to_owned())
    };

    if let Some(custom_name) = explicit_name {
        name = custom_name;
        if config_path.is_none() {
            base_slug = slug_from_name(&name);
        }
    }
    if let Some(custom_group) = normalize_group(input.group) {
        group_name = Some(custom_group);
    }
    let summary_text = normalize_summary(input.summary);

    let slug = unique_slug(tx, &base_slug).map_err(internal_err)?;

    if let Some(aliases_vec) = explicit_aliases {
        if let Some(err_msg) = &config_error
            && !aliases_vec.is_empty()
        {
            return Err(bad_request(format!(
                "cannot set aliases while ut-project.yaml has errors: {err_msg}"
            )));
        }
        if let Some(raw_json) = &config_json
            && let Ok(mut file) = serde_json::from_str::<ProjectFile>(raw_json)
        {
            file.name = name.clone();
            file.slug = Some(slug.clone());
            file.group = group_name.clone();
            file.aliases = aliases_vec;
            config_json = Some(serde_json::to_string(&file).map_err(internal_err)?);
        } else if !aliases_vec.is_empty() {
            let file = minimal_project_file(&name, &slug, group_name.as_deref(), aliases_vec);
            config_json = Some(serde_json::to_string(&file).map_err(internal_err)?);
        }
    }

    let id = ids::new_id("pj");
    let now = tx.now();
    let pinned = input.pinned.unwrap_or(false);
    tx.prepare_cached(
        "INSERT INTO projects(id, slug, name, node_id, root_path, config_path, config_hash,
                              config_json, config_error, default_role, group_name, summary, pinned, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14)",
    )
    .map_err(internal_err)?
    .execute(params![
        id,
        slug,
        name,
        node_id,
        root_path,
        config_path,
        config_hash,
        config_json,
        config_error,
        role,
        group_name,
        summary_text,
        pinned,
        now,
    ])
    .map_err(internal_err)?;
    tx.emit(EntityKind::Project, &id, ChangeOp::Upsert)
        .map_err(internal_err)?;

    let aliases = config_json
        .as_deref()
        .map(project_aliases)
        .unwrap_or_default();
    Ok(ProjectRecord {
        id: ProjectId(id),
        slug,
        name,
        group: group_name,
        summary: summary_text,
        root_path: root_path.to_owned(),
        node_id,
        default_role: role,
        aliases,
        pinned,
        config_path,
        config_error,
    })
}

pub(crate) fn update_project_in_tx(
    tx: &WriteTx<'_>,
    project: &ProjectId,
    input: &ProjectUpdateInput<'_>,
) -> Result<ProjectRecord, Box<ApiError>> {
    if input.name.is_none()
        && input.group.is_none()
        && input.summary.is_none()
        && input.root_path.is_none()
        && input.aliases.is_none()
        && input.pinned.is_none()
    {
        return Err(bad_request(
            "project_update requires at least one field to update (name, group, summary, root_path, aliases, or pinned)",
        ));
    }

    type ExistingRow = (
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
        bool,
    );
    let existing: Option<ExistingRow> = tx
        .prepare_cached(
            "SELECT slug, name, node_id, root_path, config_path, config_hash, config_json,
                    config_error, default_role, group_name, summary, pinned
             FROM projects WHERE id = ?1 AND archived_at IS NULL",
        )
        .map_err(internal_err)?
        .query_row([&project.0], |r| {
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
            ))
        })
        .optional()
        .map_err(internal_err)?;
    let Some((
        slug,
        mut name,
        node_id,
        mut root_path,
        mut config_path,
        mut config_hash,
        mut config_json,
        mut config_error,
        mut default_role,
        mut group_name,
        mut summary,
        mut pinned,
    )) = existing
    else {
        return Err(not_found("no such project"));
    };

    let validated_name = match input.name {
        Some(raw) => Some(validate_project_name(raw)?),
        None => None,
    };
    let validated_aliases = match input.aliases {
        Some(raw) => Some(normalize_aliases(raw)?),
        None => None,
    };

    if let Some(raw_path) = input.root_path {
        let trimmed = raw_path.trim();
        if trimmed.chars().any(char::is_control) {
            return Err(bad_request("project path contains control characters"));
        }
        root_path = trimmed.to_owned();
        if trimmed.is_empty() {
            config_path = None;
            config_hash = None;
            config_error = None;
        } else {
            let prev_aliases = config_json
                .as_deref()
                .map(project_aliases)
                .unwrap_or_default();
            let loaded = load_yaml_at_root(trimmed, &name)?;
            if loaded.config_path.is_some() {
                config_path = loaded.config_path;
                config_hash = loaded.config_hash;
                config_error = loaded.config_error;
                default_role = loaded.default_role;
                if group_name.is_none() && input.group.is_none() {
                    group_name = loaded.group_name;
                }
                config_json = match loaded.config_json {
                    Some(raw_json) => {
                        if let Ok(mut file) = serde_json::from_str::<ProjectFile>(&raw_json) {
                            if file.aliases.is_empty() && !prev_aliases.is_empty() {
                                file.aliases = prev_aliases;
                            }
                            Some(serde_json::to_string(&file).map_err(internal_err)?)
                        } else {
                            Some(raw_json)
                        }
                    }
                    None => None,
                };
            } else {
                config_path = None;
                config_hash = None;
                config_error = None;
            }
        }
    }

    if let Some(new_name) = validated_name {
        name = new_name;
    }
    if let Some(raw_group) = input.group {
        group_name = normalize_group(Some(raw_group));
    }
    if let Some(raw_summary) = input.summary {
        summary = normalize_summary(Some(raw_summary));
    }
    if let Some(next_pinned) = input.pinned {
        pinned = next_pinned;
    }

    if let Some(aliases_vec) = validated_aliases {
        if let Some(err_msg) = &config_error
            && !aliases_vec.is_empty()
        {
            return Err(bad_request(format!(
                "cannot set aliases while ut-project.yaml has errors: {err_msg}"
            )));
        }
        if let Some(raw_json) = &config_json
            && let Ok(mut file) = serde_json::from_str::<ProjectFile>(raw_json)
        {
            file.name = name.clone();
            file.slug = Some(slug.clone());
            file.group = group_name.clone();
            file.aliases = aliases_vec;
            config_json = Some(serde_json::to_string(&file).map_err(internal_err)?);
        } else if !aliases_vec.is_empty() {
            let file = minimal_project_file(&name, &slug, group_name.as_deref(), aliases_vec);
            config_json = Some(serde_json::to_string(&file).map_err(internal_err)?);
        }
    } else if (input.name.is_some() || input.group.is_some())
        && let Some(raw_json) = &config_json
        && let Ok(mut file) = serde_json::from_str::<ProjectFile>(raw_json)
    {
        // Keep `config_json` in sync so `views::project` does not fall back to a stale `file.group`.
        if input.name.is_some() {
            file.name = name.clone();
        }
        if input.group.is_some() {
            file.group = group_name.clone();
        }
        config_json = Some(serde_json::to_string(&file).map_err(internal_err)?);
    }

    let now = tx.now();
    tx.prepare_cached(
        "UPDATE projects
         SET name = ?2, root_path = ?3, config_path = ?4, config_hash = ?5,
             config_json = ?6, config_error = ?7, default_role = ?8,
             group_name = ?9, summary = ?10, pinned = ?11, updated_at = ?12
         WHERE id = ?1 AND archived_at IS NULL",
    )
    .map_err(internal_err)?
    .execute(params![
        project.0,
        name,
        root_path,
        config_path,
        config_hash,
        config_json,
        config_error,
        default_role,
        group_name,
        summary,
        pinned,
        now,
    ])
    .map_err(internal_err)?;
    tx.emit(EntityKind::Project, &project.0, ChangeOp::Upsert)
        .map_err(internal_err)?;

    let aliases = config_json
        .as_deref()
        .map(project_aliases)
        .unwrap_or_default();
    Ok(ProjectRecord {
        id: project.clone(),
        slug,
        name,
        group: group_name,
        summary,
        root_path,
        node_id,
        default_role,
        aliases,
        pinned,
        config_path,
        config_error,
    })
}

fn project_add_in_tx(
    tx: &WriteTx<'_>,
    path: &str,
    node: Option<&DeviceId>,
    explicit_name: Option<&str>,
    explicit_group: Option<&str>,
    explicit_summary: Option<&str>,
) -> Result<WriteResult, Box<ApiError>> {
    let rec = create_project_in_tx(
        tx,
        &ProjectCreateInput {
            root_path: Some(path),
            node,
            name: explicit_name,
            group: explicit_group,
            summary: explicit_summary,
            aliases: None,
            pinned: None,
            require_path: true,
        },
    )?;
    Ok(WriteResult::ProjectAdded { project: rec.id })
}

fn project_group_set_in_tx(
    tx: &WriteTx<'_>,
    project: &ProjectId,
    group: Option<&str>,
) -> Result<WriteResult, Box<ApiError>> {
    update_project_in_tx(
        tx,
        project,
        &ProjectUpdateInput {
            group: Some(group.unwrap_or("")),
            ..ProjectUpdateInput::default()
        },
    )?;
    Ok(WriteResult::Done)
}

fn project_pin_in_tx(
    tx: &WriteTx<'_>,
    project: &ProjectId,
    pinned: bool,
) -> Result<WriteResult, Box<ApiError>> {
    update_project_in_tx(
        tx,
        project,
        &ProjectUpdateInput {
            pinned: Some(pinned),
            ..ProjectUpdateInput::default()
        },
    )?;
    Ok(WriteResult::Done)
}

struct ActiveProject {
    name: String,
    node_id: Option<String>,
    root_path: String,
    config_json: Option<String>,
}

fn load_active_project(
    tx: &WriteTx<'_>,
    project: &ProjectId,
) -> Result<ActiveProject, Box<ApiError>> {
    tx.prepare_cached(
        "SELECT name, node_id, root_path, config_json FROM projects
         WHERE id = ?1 AND archived_at IS NULL",
    )
    .map_err(internal_err)?
    .query_row([&project.0], |r| {
        Ok(ActiveProject {
            name: r.get(0)?,
            node_id: r.get(1)?,
            root_path: r.get(2)?,
            config_json: r.get(3)?,
        })
    })
    .optional()
    .map_err(internal_err)?
    .ok_or_else(|| not_found("no such project"))
}

fn project_patrol_now_in_tx(
    tx: &WriteTx<'_>,
    ctx: &WriteCtx,
    project: &ProjectId,
) -> Result<WriteResult, Box<ApiError>> {
    let ActiveProject {
        name,
        node_id,
        root_path,
        config_json,
    } = load_active_project(tx, project)?;
    let file: Option<ProjectFile> = config_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());
    // Patrol role is strictly read-only (`ReadOnlyRole` -> Patrol | Review).
    let patrol_role = file
        .as_ref()
        .and_then(|f| f.roles.as_ref())
        .and_then(|r| r.patrol)
        .map(RoleName::from)
        .unwrap_or(RoleName::Patrol);

    let lane = LaneId(format!("patrol:{}", project.0));
    let mut spec = LaneSpec::new(lane.0.clone(), ThreadKind::Task, Domain::Work, patrol_role);
    spec.title = Some(format!("巡检 · {name}").chars().take(200).collect());
    spec.project_id = Some(project.clone());
    spec.workdir = Some(WorkdirView {
        node: node_id.clone().map(DeviceId),
        path: root_path.clone(),
        branch: None,
        worktree: false,
    });
    spec.created_by_device = Some(ctx.device.clone());
    ensure_lane(tx, &spec).map_err(lane_err)?;

    let now = tx.now();
    tx.prepare_cached(
        "INSERT INTO patrols(project_id, status, started_at) VALUES (?1, 'running', ?2)",
    )
    .map_err(internal_err)?
    .execute(params![project.0, now])
    .map_err(internal_err)?;
    let patrol_id = tx.last_insert_rowid();

    let mut prompt = format!(
        "立即巡检项目「{name}」\n根目录：{root_path}\n触发来源：手动巡检（{}）",
        ctx.surface
    );
    if let Some(notes) = file
        .as_ref()
        .and_then(|f| f.patrol.as_ref())
        .and_then(|p| p.notes.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        prompt.push_str(&format!("\n巡检说明：{notes}"));
    }

    post_in_tx(
        tx,
        &LaneEvent {
            lane: lane.clone(),
            kind: InputKind::Patrol,
            source: "project_patrol".into(),
            source_msg_id: format!(
                "patrol:{}:{}:{}",
                project.0, ctx.device.0, ctx.client_op_id.0
            ),
            origin: Origin {
                kind: OriginKind::Job,
                label: "patrol".into(),
            },
            device: Some(ctx.device.clone()),
            payload: InputPayload {
                text: prompt,
                data: json!({
                    "patrol_id": patrol_id,
                    "project_id": project.0,
                    "project_name": name,
                    "root_path": root_path,
                    "trigger": "manual",
                    "surface": ctx.surface,
                }),
                ..InputPayload::default()
            },
            not_before: None,
        },
    )
    .map_err(lane_err)?;

    tx.prepare_cached("UPDATE lanes SET last_item_at = ?2 WHERE id = ?1")
        .map_err(internal_err)?
        .execute(params![lane.0, now])
        .map_err(internal_err)?;
    tx.emit(EntityKind::Project, &project.0, ChangeOp::Upsert)
        .map_err(internal_err)?;
    tx.emit(EntityKind::Thread, &lane.0, ChangeOp::Upsert)
        .map_err(internal_err)?;
    Ok(WriteResult::Done)
}

fn action_run_in_tx(
    tx: &WriteTx<'_>,
    ctx: &WriteCtx,
    project: &ProjectId,
    action: &ActionId,
) -> Result<WriteResult, Box<ApiError>> {
    let ActiveProject {
        name,
        node_id,
        root_path,
        config_json,
    } = load_active_project(tx, project)?;
    let file: ProjectFile = config_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .ok_or_else(|| not_found("project has no configured actions"))?;
    let spec = file
        .actions
        .iter()
        .find(|a| a.id == *action)
        .ok_or_else(|| not_found(format!("no such action `{action}`")))?;

    let project_default_role = file.roles.as_ref().and_then(|r| r.default);
    let (role, prompt, mode) = match &spec.run {
        ActionRun::Agent(agent_run) => {
            let role = agent_run
                .role
                .or(project_default_role)
                .unwrap_or(RoleName::Main);
            if hub_only(role) || role_mode(role) == RoleMode::OneShot {
                return Err(forbidden("this role cannot hold an action thread"));
            }
            (role, agent_run.prompt.clone(), "agent")
        }
        ActionRun::Command(cmd_run) => {
            let role = project_default_role
                .filter(|r| !hub_only(*r) && role_mode(*r) != RoleMode::OneShot)
                .unwrap_or(RoleName::Main);
            let text = format!(
                "执行项目「{name}」一键动作「{}」：\n```sh\n{}\n```",
                spec.title, cmd_run.command
            );
            (role, text, "command")
        }
    };

    let workdir_path = match spec.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(rel) => Path::new(&root_path)
            .join(rel)
            .to_string_lossy()
            .into_owned(),
        None => root_path.clone(),
    };
    let workdir_node = match &spec.node {
        Some(ActionNodeSel::Named(named)) => tx
            .prepare_cached(
                "SELECT id FROM devices WHERE role = 'node' AND removed_at IS NULL AND name = ?1 LIMIT 1",
            )
            .map_err(internal_err)?
            .query_row([&named.node], |r| r.get::<_, String>(0))
            .optional()
            .map_err(internal_err)?
            .or(node_id)
            .map(DeviceId),
        _ => node_id.map(DeviceId),
    };

    let lane = LaneId(ids::new_id("act").replacen('_', ":", 1));
    let mut lane_spec = LaneSpec::new(lane.0.clone(), ThreadKind::Action, Domain::Work, role);
    lane_spec.title = Some(format!("动作：{}", spec.title).chars().take(200).collect());
    lane_spec.project_id = Some(project.clone());
    lane_spec.workdir = Some(WorkdirView {
        node: workdir_node,
        path: workdir_path,
        branch: None,
        worktree: false,
    });
    lane_spec.created_by_device = Some(ctx.device.clone());
    ensure_lane(tx, &lane_spec).map_err(lane_err)?;

    let now = tx.now();
    post_in_tx(
        tx,
        &LaneEvent {
            lane: lane.clone(),
            kind: InputKind::System,
            source: "action".into(),
            source_msg_id: format!(
                "action:{}:{}:{}:{}",
                project.0, action.0, ctx.device.0, ctx.client_op_id.0
            ),
            origin: Origin {
                kind: OriginKind::Owner,
                label: format!("action@{}", ctx.surface),
            },
            device: Some(ctx.device.clone()),
            payload: InputPayload {
                text: prompt,
                data: json!({
                    "project_id": project.0,
                    "action_id": action.0,
                    "action_title": spec.title,
                    "mode": mode,
                }),
                ..InputPayload::default()
            },
            not_before: None,
        },
    )
    .map_err(lane_err)?;

    tx.prepare_cached("UPDATE lanes SET last_item_at = ?2 WHERE id = ?1")
        .map_err(internal_err)?
        .execute(params![lane.0, now])
        .map_err(internal_err)?;
    Ok(WriteResult::ActionStarted { lane })
}

fn find_project_automation(
    tx: &WriteTx<'_>,
    project: &ProjectId,
    automation_id: &str,
) -> Result<ut_protocol::api::project::AutomationSpec, Box<ApiError>> {
    let config_json: Option<Option<String>> = tx
        .prepare_cached("SELECT config_json FROM projects WHERE id = ?1 AND archived_at IS NULL")
        .map_err(internal_err)?
        .query_row([&project.0], |r| r.get(0))
        .optional()
        .map_err(internal_err)?;
    let Some(raw_opt) = config_json else {
        return Err(not_found(format!("no such project {}", project.0)));
    };
    let Some(raw) = raw_opt else {
        return Err(not_found("project has no automations configured"));
    };
    let file: ProjectFile =
        serde_json::from_str(&raw).map_err(|_| bad_request("project config is unreadable"))?;
    file.automations
        .into_iter()
        .find(|a| a.id == automation_id)
        .ok_or_else(|| not_found(format!("no such automation {automation_id}")))
}

fn project_automation_run_in_tx(
    tx: &WriteTx<'_>,
    project: &ProjectId,
    automation_id: &str,
) -> Result<WriteResult, Box<ApiError>> {
    let spec = find_project_automation(tx, project, automation_id)?;
    if spec
        .command
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        return Err(bad_request("this automation has no runnable command"));
    }
    let mut rt = crate::boot::automations::load_runtime_state(tx, &project.0, automation_id)
        .map_err(internal_err)?;
    rt.running = true;
    crate::boot::automations::save_runtime_state(tx, &project.0, automation_id, &rt)
        .map_err(internal_err)?;
    tx.emit(EntityKind::Project, &project.0, ChangeOp::Upsert)
        .map_err(internal_err)?;
    Ok(WriteResult::Done)
}

fn project_automation_toggle_in_tx(
    tx: &WriteTx<'_>,
    project: &ProjectId,
    automation_id: &str,
    enabled: bool,
) -> Result<WriteResult, Box<ApiError>> {
    let _spec = find_project_automation(tx, project, automation_id)?;
    let clock = crate::timers::TimerClock::from_env();
    let _ = crate::boot::automations::sync_automations_in_tx(tx, &clock);
    let tid = crate::boot::automations::timer_id(&project.0, automation_id);
    let status = if enabled { "active" } else { "paused" };
    let updated = if enabled {
        tx.prepare_cached(
            "UPDATE timers SET status = 'active', failures = 0, retry_at = NULL WHERE id = ?1",
        )
        .map_err(internal_err)?
        .execute([&tid])
        .map_err(internal_err)?
    } else {
        tx.prepare_cached("UPDATE timers SET status = 'paused' WHERE id = ?1")
            .map_err(internal_err)?
            .execute([&tid])
            .map_err(internal_err)?
    };
    if updated == 0 {
        return Err(not_found(format!("no scheduled timer for {automation_id}")));
    }
    tracing::info!(project = %project.0, automation = %automation_id, status, "project automation toggled");
    tx.emit(EntityKind::Project, &project.0, ChangeOp::Upsert)
        .map_err(internal_err)?;
    Ok(WriteResult::Done)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use tempfile::TempDir;
    use ut_protocol::api::types::{ClientOpId, OutboxId};
    use ut_protocol::api::views::{
        ChannelKind, Identity, OutboxMeta, PatrolStatus, ProjectView, ThreadView,
    };

    use super::*;
    use crate::api::{CompositeHooks, views};
    use crate::outbox::{Outbox, OutboxHooks, SendRequest};
    use crate::store::{Store, StoreError, StoreOptions};

    fn ctx(op: &str) -> WriteCtx {
        WriteCtx {
            device: DeviceId("dev_test".into()),
            client_op_id: ClientOpId(op.into()),
            surface: "desktop".into(),
        }
    }

    async fn run_cmd(
        store: &Store,
        hooks: &Arc<dyn CommandHooks>,
        op: &str,
        cmd: Command,
    ) -> Result<WriteResult, Box<ApiError>> {
        let h = hooks.clone();
        let c = cmd.clone();
        let wctx = ctx(op);
        let out = store
            .write(move |tx| Ok::<_, StoreError>(h.write_in_tx(tx, &wctx, &c).expect("handled")))
            .await
            .unwrap();
        if out.is_ok() {
            hooks.after_commit(&cmd);
        }
        out
    }

    #[tokio::test]
    async fn project_add_reads_yaml_and_falls_back_with_unique_slugs() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let lanes = Lanes::new(store.clone());
        let hooks: Arc<dyn CommandHooks> = Arc::new(ProjectHooks::new(lanes));

        // 1. Directory with valid `ut-project.yaml` including `group`, `roles`, and `actions`.
        let p1_dir = dir.path().join("harbor");
        std::fs::create_dir_all(&p1_dir).unwrap();
        std::fs::write(
            p1_dir.join("ut-project.yaml"),
            r#"
version: 1
name: Harbor Roster
slug: harbor-roster
group: 核心研发
roles:
  default: main
  patrol: patrol
patrol:
  every: 2h
  notes: 检查阻断 PR 与发件箱
actions:
  - id: test
    title: 跑单测
    run: { command: "cargo test" }
    cwd: crates/core
  - id: triage-pr
    title: 整理 PR
    run: { prompt: "汇总本周打开的 PR 风险", role: main }
"#,
        )
        .unwrap();

        let WriteResult::ProjectAdded { project: p1 } = run_cmd(
            &store,
            &hooks,
            "add1",
            Command::ProjectAdd {
                path: p1_dir.to_string_lossy().into_owned(),
                node: None,
                name: None,
                group: None,
                summary: None,
            },
        )
        .await
        .unwrap() else {
            panic!("expected ProjectAdded");
        };

        let view1 = store
            .read({
                let id = p1.0.clone();
                move |c| Ok::<_, StoreError>(views::project(c, &id)?.unwrap())
            })
            .await
            .unwrap();
        assert_eq!(view1.name, "Harbor Roster");
        assert_eq!(view1.group.as_deref(), Some("核心研发"));
        assert_eq!(view1.actions.len(), 2);
        assert!(view1.config.hash.is_some());
        assert!(view1.config.error.is_none());

        // Emitted `EntityKind::Project` in change_log.
        let emitted: i64 = store
            .read({
                let id = p1.0.clone();
                move |c| {
                    Ok::<_, StoreError>(c.query_row(
                        "SELECT count(*) FROM change_log WHERE entity = 'project' AND ref = ?1",
                        [&id],
                        |r| r.get(0),
                    )?)
                }
            })
            .await
            .unwrap();
        assert_eq!(emitted, 1);

        // 2. Directories without `ut-project.yaml` sharing the same basename get distinct slugs.
        let dup_a = dir.path().join("a").join("my-app");
        let dup_b = dir.path().join("b").join("my-app");
        std::fs::create_dir_all(&dup_a).unwrap();
        std::fs::create_dir_all(&dup_b).unwrap();
        let WriteResult::ProjectAdded { project: p2 } = run_cmd(
            &store,
            &hooks,
            "add2",
            Command::ProjectAdd {
                path: dup_a.to_string_lossy().into_owned(),
                node: Some(DeviceId("node_mac".into())),
                name: None,
                group: None,
                summary: None,
            },
        )
        .await
        .unwrap() else {
            panic!("expected ProjectAdded");
        };
        let WriteResult::ProjectAdded { project: p3 } = run_cmd(
            &store,
            &hooks,
            "add3",
            Command::ProjectAdd {
                path: dup_b.to_string_lossy().into_owned(),
                node: None,
                name: None,
                group: None,
                summary: None,
            },
        )
        .await
        .unwrap() else {
            panic!("expected ProjectAdded");
        };
        assert_ne!(p2, p3);
        let slugs: (String, String) = store
            .read({
                let (id2, id3) = (p2.0.clone(), p3.0.clone());
                move |c| {
                    Ok::<_, StoreError>((
                        c.query_row("SELECT slug FROM projects WHERE id = ?1", [&id2], |r| {
                            r.get(0)
                        })?,
                        c.query_row("SELECT slug FROM projects WHERE id = ?1", [&id3], |r| {
                            r.get(0)
                        })?,
                    ))
                }
            })
            .await
            .unwrap();
        assert_eq!(slugs.0, "my-app");
        assert_eq!(slugs.1, "my-app-2");

        // 3. Empty path is rejected with BadRequest.
        let err = run_cmd(
            &store,
            &hooks,
            "add_empty",
            Command::ProjectAdd {
                path: "   ".into(),
                node: None,
                name: None,
                group: None,
                summary: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);

        // 4. Explicit name, group, and summary override directory defaults without requiring YAML.
        let line_dir = dir.path().join("line-x");
        std::fs::create_dir_all(&line_dir).unwrap();
        let WriteResult::ProjectAdded { project: p4 } = run_cmd(
            &store,
            &hooks,
            "add_custom",
            Command::ProjectAdd {
                path: line_dir.to_string_lossy().into_owned(),
                node: Some(DeviceId("node_mac".into())),
                name: Some("星象研习线".into()),
                group: Some("自研实验".into()),
                summary: Some("独立研究与产品验证条线".into()),
            },
        )
        .await
        .unwrap() else {
            panic!("expected ProjectAdded");
        };
        let view4 = store
            .read({
                let id = p4.0.clone();
                move |c| Ok::<_, StoreError>(views::project(c, &id)?.unwrap())
            })
            .await
            .unwrap();
        assert_eq!(view4.name, "星象研习线");
        assert_eq!(view4.group.as_deref(), Some("自研实验"));
        assert_eq!(view4.summary.as_deref(), Some("独立研究与产品验证条线"));
    }

    #[tokio::test]
    async fn project_group_set_updates_truncates_and_clears() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let hooks: Arc<dyn CommandHooks> = Arc::new(ProjectHooks::new(Lanes::new(store.clone())));

        let pdir = dir.path().join("solo");
        std::fs::create_dir_all(&pdir).unwrap();
        let WriteResult::ProjectAdded { project } = run_cmd(
            &store,
            &hooks,
            "add",
            Command::ProjectAdd {
                path: pdir.to_string_lossy().into_owned(),
                node: None,
                name: None,
                group: None,
                summary: None,
            },
        )
        .await
        .unwrap() else {
            panic!("expected ProjectAdded");
        };

        // Long group name is trimmed and capped at 48 chars.
        let long = format!("  {}  ", "组".repeat(60));
        let res = run_cmd(
            &store,
            &hooks,
            "grp1",
            Command::ProjectGroupSet {
                project: project.clone(),
                group: Some(long),
            },
        )
        .await
        .unwrap();
        assert_eq!(res, WriteResult::Done);
        let view = store
            .read({
                let id = project.0.clone();
                move |c| Ok::<_, StoreError>(views::project(c, &id)?.unwrap())
            })
            .await
            .unwrap();
        assert_eq!(view.group.as_deref().map(|s| s.chars().count()), Some(48));

        // Blank string clears `projects.group_name` to NULL.
        run_cmd(
            &store,
            &hooks,
            "grp2",
            Command::ProjectGroupSet {
                project: project.clone(),
                group: Some("   ".into()),
            },
        )
        .await
        .unwrap();
        let view = store
            .read({
                let id = project.0.clone();
                move |c| Ok::<_, StoreError>(views::project(c, &id)?.unwrap())
            })
            .await
            .unwrap();
        assert_eq!(view.group, None);

        // Missing project returns NotFound.
        let err = run_cmd(
            &store,
            &hooks,
            "grp_missing",
            Command::ProjectGroupSet {
                project: ProjectId("pj_missing".into()),
                group: Some("A".into()),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn project_patrol_now_and_action_run_post_inputs_and_wake_lanes() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let lanes = Lanes::new(store.clone());
        let hooks: Arc<dyn CommandHooks> = Arc::new(ProjectHooks::new(lanes.clone()));

        let pdir = dir.path().join("ops");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(
            pdir.join("ut-project.yaml"),
            r#"
version: 1
name: Ops Console
patrol:
  every: 1h
  notes: 关注线上延迟
actions:
  - id: deploy-check
    title: 发布前检查
    run: { command: "cargo check" }
    cwd: sub
  - id: summarize
    title: 生成周报
    run: { prompt: "整理本周变更" }
  - id: bad-oneshot
    title: 非法角色动作
    run: { prompt: "只出文字", role: draft }
"#,
        )
        .unwrap();
        let WriteResult::ProjectAdded { project } = run_cmd(
            &store,
            &hooks,
            "add",
            Command::ProjectAdd {
                path: pdir.to_string_lossy().into_owned(),
                node: None,
                name: None,
                group: None,
                summary: None,
            },
        )
        .await
        .unwrap() else {
            panic!("expected ProjectAdded");
        };

        // 1. ProjectPatrolNow ensures `patrol:<id>` lane, inserts running patrol, posts input, wakes lanes.
        let wake = lanes.wake_handle();
        let woke = wake.notified();
        let res = run_cmd(
            &store,
            &hooks,
            "patrol1",
            Command::ProjectPatrolNow {
                project: project.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(res, WriteResult::Done);
        tokio::time::timeout(Duration::from_secs(1), woke)
            .await
            .expect("ProjectPatrolNow must wake lanes");

        let patrol_lane = format!("patrol:{}", project.0);
        let (view, input_text, lane_role): (ProjectView, String, String) = store
            .read({
                let pid = project.0.clone();
                let lid = patrol_lane.clone();
                move |c| {
                    let view = views::project(c, &pid)?.unwrap();
                    let input_text: String = c.query_row(
                        "SELECT payload_json FROM inputs WHERE lane = ?1 AND kind = 'patrol'",
                        [&lid],
                        |r| r.get(0),
                    )?;
                    let lane_role: String =
                        c.query_row("SELECT role FROM lanes WHERE id = ?1", [&lid], |r| r.get(0))?;
                    Ok::<_, StoreError>((view, input_text, lane_role))
                }
            })
            .await
            .unwrap();
        assert_eq!(view.patrol.status, PatrolStatus::Running);
        assert_eq!(lane_role, "patrol");
        assert!(input_text.contains("Ops Console"));
        assert!(input_text.contains("关注线上延迟"));

        // 2. ActionRun (command + cwd) creates `act:...` lane, posts input, wakes lanes, returns ActionStarted.
        let woke = wake.notified();
        let WriteResult::ActionStarted { lane: cmd_lane } = run_cmd(
            &store,
            &hooks,
            "act1",
            Command::ActionRun {
                project: project.clone(),
                action: ActionId("deploy-check".into()),
            },
        )
        .await
        .unwrap() else {
            panic!("expected ActionStarted");
        };
        tokio::time::timeout(Duration::from_secs(1), woke)
            .await
            .expect("ActionRun must wake lanes");
        assert!(cmd_lane.0.starts_with("act:"));
        let (thread, input_payload): (ThreadView, String) = store
            .read({
                let lid = cmd_lane.0.clone();
                move |c| {
                    let thread = views::thread(c, &lid)?.unwrap();
                    let payload: String = c.query_row(
                        "SELECT payload_json FROM inputs WHERE lane = ?1",
                        [&lid],
                        |r| r.get(0),
                    )?;
                    Ok::<_, StoreError>((thread, payload))
                }
            })
            .await
            .unwrap();
        assert_eq!(thread.kind, ThreadKind::Action);
        assert_eq!(thread.project_id.as_ref(), Some(&project));
        assert!(thread.workdir.unwrap().path.ends_with("sub"));
        assert!(input_payload.contains("cargo check"));

        // 3. ActionRun (agent) works too; unknown action -> NotFound; one-shot role -> Forbidden.
        let WriteResult::ActionStarted { lane: agent_lane } = run_cmd(
            &store,
            &hooks,
            "act2",
            Command::ActionRun {
                project: project.clone(),
                action: ActionId("summarize".into()),
            },
        )
        .await
        .unwrap() else {
            panic!("expected ActionStarted");
        };
        assert_ne!(cmd_lane, agent_lane);

        let err = run_cmd(
            &store,
            &hooks,
            "act_missing",
            Command::ActionRun {
                project: project.clone(),
                action: ActionId("nope".into()),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);

        let err = run_cmd(
            &store,
            &hooks,
            "act_oneshot",
            Command::ActionRun {
                project: project.clone(),
                action: ActionId("bad-oneshot".into()),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Forbidden);
    }

    #[tokio::test]
    async fn composite_hooks_routes_outbox_and_project_commands() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let lanes = Lanes::new(store.clone());
        lanes.ensure_main().await.unwrap();
        let outbox = Outbox::new(store.clone());
        let hooks: Arc<dyn CommandHooks> = Arc::new(CompositeHooks::new(vec![
            Arc::new(OutboxHooks::new(outbox.clone())),
            Arc::new(ProjectHooks::new(lanes)),
        ]));

        // Project command goes through ProjectHooks.
        let pdir = dir.path().join("comp");
        std::fs::create_dir_all(&pdir).unwrap();
        let WriteResult::ProjectAdded { project } = run_cmd(
            &store,
            &hooks,
            "c1",
            Command::ProjectAdd {
                path: pdir.to_string_lossy().into_owned(),
                node: None,
                name: None,
                group: None,
                summary: None,
            },
        )
        .await
        .unwrap() else {
            panic!("expected ProjectAdded");
        };
        assert!(project.0.starts_with("pj_"));

        // Outbox command goes through OutboxHooks.
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO names(kind, ref, display, updated_at) VALUES ('chat', 'oc_fake_comp', '组合测试群', 0)",
                    [],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        let rec = outbox
            .enqueue(SendRequest {
                origin_lane: "console:main".into(),
                origin_run: None,
                origin: Origin {
                    kind: OriginKind::Owner,
                    label: "owner@desktop".into(),
                },
                project_id: Some(project.0.clone()),
                outbound_id: None,
                channel: ChannelKind::FeishuChat,
                target_ref: "oc_fake_comp".into(),
                identity: Identity::Owner,
                confirm: true,
                body: "测试组合钩子预检".into(),
                meta: OutboxMeta::default(),
                send_by: None,
            })
            .await
            .unwrap();
        let WriteResult::Preflight(pf) = run_cmd(
            &store,
            &hooks,
            "c2",
            Command::OutboxPreflight {
                outbox: OutboxId(rec.outbox_id),
                draft_version: 1,
            },
        )
        .await
        .unwrap() else {
            panic!("expected Preflight");
        };
        assert!(pf.ok);
    }

    /// The id `Query::ProjectEvents` hands out is exactly what `MiscEventAssign` accepts, for both
    /// ledger rows (`event:<id>`) and timeline rows (`pe_…`); unknown ids are `NotFound`.
    #[tokio::test]
    async fn misc_event_assign_accepts_ids_returned_by_project_events() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let hooks: Arc<dyn CommandHooks> = Arc::new(ProjectHooks::new(Lanes::new(store.clone())));
        let project_dir = dir.path().join("dock");
        std::fs::create_dir_all(&project_dir).unwrap();
        let WriteResult::ProjectAdded { project } = run_cmd(
            &store,
            &hooks,
            "add",
            Command::ProjectAdd {
                path: project_dir.to_string_lossy().into_owned(),
                node: None,
                name: None,
                group: None,
                summary: None,
            },
        )
        .await
        .unwrap() else {
            panic!("expected ProjectAdded");
        };
        store
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO events(source, ref, kind, level, summary, domain, state, created_at)
                     VALUES ('feishu', 'msg_demo_1', 'info', 'fyi', '供应商来电确认对账口径', 'work', 'open', 1765000000000);
                     INSERT INTO project_events(id, project_id, category, title, summary, source, occurred_at, created_at)
                     VALUES ('pe_demo_1', NULL, 'external', '外部来函', '外部来函：周五前回复', 'mail', 1765000001000, 1765000001000);",
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        let unassigned = store
            .read(|c| Ok::<_, StoreError>(views::project_events(c, None, 20)?))
            .await
            .unwrap();
        let ids: Vec<String> = unassigned.iter().map(|e| e.id.clone()).collect();
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert!(ids.iter().any(|i| i.starts_with("event:")), "{ids:?}");
        assert!(ids.contains(&"pe_demo_1".to_owned()), "{ids:?}");

        for (n, id) in ids.iter().enumerate() {
            run_cmd(
                &store,
                &hooks,
                &format!("assign{n}"),
                Command::MiscEventAssign {
                    event_id: id.clone(),
                    project: project.clone(),
                },
            )
            .await
            .unwrap_or_else(|e| panic!("assign {id}: {e:?}"));
        }
        let (left, filed) = store
            .read({
                let pid = project.0.clone();
                move |c| {
                    Ok::<_, StoreError>((
                        views::project_events(c, None, 20)?,
                        views::project_events(c, Some(&pid), 20)?,
                    ))
                }
            })
            .await
            .unwrap();
        assert!(left.is_empty(), "{left:?}");
        for id in &ids {
            assert!(filed.iter().any(|e| &e.id == id), "{id} not filed");
        }

        let second = dir.path().join("yard");
        std::fs::create_dir_all(&second).unwrap();
        let WriteResult::ProjectAdded { project: target } = run_cmd(
            &store,
            &hooks,
            "add-yard",
            Command::ProjectAdd {
                path: second.to_string_lossy().into_owned(),
                node: None,
                name: None,
                group: None,
                summary: None,
            },
        )
        .await
        .unwrap() else {
            panic!("missing project")
        };
        let event = filed.iter().find(|e| e.can_reassign).unwrap();
        let correction = || Command::MiscEventReassign {
            event_id: event.id.clone(),
            from_project: project.clone(),
            project: target.clone(),
        };
        run_cmd(&store, &hooks, "move", correction()).await.unwrap();
        let stale = run_cmd(&store, &hooks, "stale", correction())
            .await
            .unwrap_err();
        assert_eq!(stale.code, ErrorCode::Conflict);
        let old = project.0.clone();
        let (before, after) = store
            .read(move |c| {
                Ok::<_, StoreError>((
                    views::project_events(c, Some(&old), 20)?,
                    views::project_events(c, Some(&target.0), 20)?,
                ))
            })
            .await
            .unwrap();
        assert!(before.iter().all(|e| e.id != event.id));
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].id, event.id);
        assert_eq!(after[0].summary, event.summary);

        // Already filed, unknown, or malformed: honest errors, never a silent success.
        for (n, bad) in [ids[0].as_str(), "event:999999", "pe_missing", "event:abc"]
            .into_iter()
            .enumerate()
        {
            let err = run_cmd(
                &store,
                &hooks,
                &format!("bad{n}"),
                Command::MiscEventAssign {
                    event_id: bad.to_owned(),
                    project: project.clone(),
                },
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err.code, ErrorCode::NotFound | ErrorCode::BadRequest),
                "{bad}: {err:?}"
            );
        }

        // Ad-hoc non-project outbox rows (e.g. sent self-test messages) never appear in the
        // unassigned queue, while project-bound outbox rows stay on their project's timeline.
        // Dismissing unassigned ledger + project_events rows removes them from the queue while
        // preserving the underlying rows for audit.
        let pid_str = project.0.clone();
        store
            .write(move |tx| {
                tx.execute_batch(&format!(
                    "INSERT INTO outbox(id, project_id, origin_lane, origin_kind, origin_label, channel, target_ref, target_display, identity, confirm_required, body, content_hash, status, draft_version, idem_key, created_at, updated_at)
                     VALUES ('ob_misc_test', NULL, 'console:main', 'owner', 'owner@client', 'feishu_dm', 'ou_fake_owner', 'Demo Owner', 'owner', 1, '测试', 'h1', 'queued_unsent', 1, 'idem_misc_1', 100, 100),
                            ('ob_misc_bot', NULL, 'console:main', 'owner', 'owner@client', 'feishu_chat', 'oc_fake_room', 'Demo Room', 'bot', 0, '测试发出', 'h3', 'sent', 1, 'idem_misc_2', 100, 100),
                            ('ob_proj_1', '{pid_str}', 'console:main', 'owner', 'owner@client', 'feishu_chat', 'oc_fake_proj', 'Demo Group', 'bot', 0, '同步进展', 'h2', 'sent', 1, 'idem_proj_1', 101, 101);
                     INSERT INTO events(source, ref, kind, level, summary, domain, state, created_at)
                     VALUES ('feishu', 'om_misc_dismiss', 'info', 'fyi', '一次性行政通知', 'work', 'open', 102),
                            ('feishu', 'om_misc_done', 'info', 'fyi', '已结束杂事', 'work', 'done', 103);
                     INSERT INTO project_events(id, project_id, category, title, summary, source, occurred_at, created_at)
                     VALUES ('pe_misc_dismiss', NULL, 'note', '临时零散备注', '不属于任何项目', 'owner', 104, 104);"
                ))?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();

        let unassigned2 = store
            .read(|c| Ok::<_, StoreError>(views::project_events(c, None, 20)?))
            .await
            .unwrap();
        let ids2: Vec<String> = unassigned2.iter().map(|e| e.id.clone()).collect();
        assert_eq!(
            ids2.len(),
            2,
            "only open ledger + undismissed pe_ should appear: {ids2:?}"
        );
        assert!(!ids2.iter().any(|i| i.starts_with("outbox:")), "{ids2:?}");
        assert!(ids2.contains(&"pe_misc_dismiss".to_owned()), "{ids2:?}");

        let proj_timeline = store
            .read({
                let pid = project.0.clone();
                move |c| Ok::<_, StoreError>(views::project_events(c, Some(&pid), 20)?)
            })
            .await
            .unwrap();
        assert!(proj_timeline.iter().any(|e| e.id == "outbox:ob_proj_1"));

        for (n, id) in ids2.iter().enumerate() {
            run_cmd(
                &store,
                &hooks,
                &format!("dismiss{n}"),
                Command::MiscEventDismiss {
                    event_id: id.clone(),
                },
            )
            .await
            .unwrap_or_else(|e| panic!("dismiss {id}: {e:?}"));
        }
        let after_dismiss = store
            .read(|c| Ok::<_, StoreError>(views::project_events(c, None, 20)?))
            .await
            .unwrap();
        assert!(after_dismiss.is_empty(), "{after_dismiss:?}");

        // Repeating dismiss on an already-dismissed event returns NotFound.
        let dup_err = run_cmd(
            &store,
            &hooks,
            "dismiss_dup",
            Command::MiscEventDismiss {
                event_id: "pe_misc_dismiss".to_owned(),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(dup_err.code, ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn briefing_refresh_writes_a_chinese_date_and_source() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let hooks: Arc<dyn CommandHooks> = Arc::new(ProjectHooks::new(Lanes::new(store.clone())));
        run_cmd(&store, &hooks, "brief", Command::BriefingRefresh)
            .await
            .unwrap();
        let b = store
            .read(|c| Ok::<_, StoreError>(views::today_briefing(c)?.unwrap()))
            .await
            .unwrap();
        assert!(!b.date_label.starts_with("day-"), "{}", b.date_label);
        assert!(b.date_label.contains(" 月 ") && b.date_label.contains("周"));
        assert_eq!(b.source_label, "实时汇总");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn event_promote_project_and_resolve_close_the_mail_lifecycle() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let lanes = Lanes::new(store.clone());
        let hooks: Arc<dyn CommandHooks> = Arc::new(ProjectHooks::new(lanes.clone()));

        let tz = jiff::tz::TimeZone::get("Asia/Shanghai").unwrap();
        let mut owner = crate::sources::mail_lifecycle::OwnerIdentity::default();
        owner.add_email("alex.chen@localhost");
        let rec = crate::sources::mail_lifecycle::MailRecord {
            message_id: "m-prom-1".into(),
            thread_id: "th-prom-1".into(),
            folder: "INBOX".into(),
            from_name: "林商务".into(),
            from_addr: "lin@localhost".into(),
            to: vec!["alex.chen@localhost".into()],
            cc: vec![],
            subject:
                "【合同预评审】【请于 [12月16日18点] 前回复】【星海机场20台无人驾驶牵引车项目】"
                    .into(),
            body: "超期未收到将视为无异议。".into(),
            ts_ms: 1_797_228_776_000,
            attachments: vec!["合同.docx".into()],
            unread: true,
            source_path: None,
        };
        let hub_db = crate::sources::hubdb::HubDb::Store(store.clone());
        tokio::task::spawn_blocking(move || {
            crate::sources::mail_lifecycle::ingest_mail_records(&hub_db, &[rec], &owner, &tz)
        })
        .await
        .unwrap()
        .unwrap();

        let event_id: i64 = store
            .read(|c| {
                c.query_row(
                    "SELECT id FROM events WHERE thread_ref = 'th-prom-1'",
                    [],
                    |r| r.get(0),
                )
                .map_err(StoreError::from)
            })
            .await
            .unwrap();

        // Waiting view exposes the deadline mail with suggested_project, while the unassigned
        // inbox must not duplicate the same mail below on the Today page.
        let waiting_before = store
            .read(|c| views::waiting(c).map_err(StoreError::from))
            .await
            .unwrap();
        let item = waiting_before
            .iter()
            .find(|w| w.id == format!("event:{event_id}"))
            .expect("mail deadline in waiting");
        assert!(item.silent_consent);
        assert_eq!(
            item.suggested_project.as_deref(),
            Some("星海机场20台无人驾驶牵引车项目")
        );
        let unassigned_before = store
            .read(|c| views::project_events(c, None, 50).map_err(StoreError::from))
            .await
            .unwrap();
        assert!(
            unassigned_before.is_empty(),
            "active MailDeadline must not appear a second time in unassigned_events: {unassigned_before:?}"
        );

        // One-click promote into a Project links the event and project_events, and the project
        // timeline surfaces the email exactly once (not duplicated by events + project_events).
        let WriteResult::ProjectAdded { project } = run_cmd(
            &store,
            &hooks,
            "promote-1",
            Command::EventPromoteProject {
                event_id,
                name: "星海机场20台无人驾驶牵引车项目".into(),
                group: Some("机场交付".into()),
            },
        )
        .await
        .unwrap() else {
            panic!("expected ProjectAdded");
        };

        let pid_check = project.0.clone();
        let project_timeline = store
            .read(move |c| views::project_events(c, Some(&pid_check), 50).map_err(StoreError::from))
            .await
            .unwrap();
        assert_eq!(
            project_timeline.len(),
            1,
            "promoted mail should appear once on project timeline, not twice: {project_timeline:?}"
        );

        let waiting_after_promote = store
            .read(|c| views::waiting(c).map_err(StoreError::from))
            .await
            .unwrap();
        let item2 = waiting_after_promote
            .iter()
            .find(|w| w.id == format!("event:{event_id}"))
            .expect("still open until resolved");
        assert_eq!(item2.project_id.as_ref(), Some(&project));
        assert!(item2.suggested_project.is_none());

        // Resolve marks event done and removes it from Waiting.
        run_cmd(
            &store,
            &hooks,
            "resolve-1",
            Command::EventResolve {
                event_id,
                state: "done".into(),
            },
        )
        .await
        .unwrap();
        let waiting_after_resolve = store
            .read(|c| views::waiting(c).map_err(StoreError::from))
            .await
            .unwrap();
        assert!(
            !waiting_after_resolve
                .iter()
                .any(|w| w.id == format!("event:{event_id}"))
        );

        // Resolving an unassigned mail as `done` must also dismiss its unassigned project_event
        // so it does not resurface in the bottom 未归项事件 list.
        let pe2 = crate::sources::kb_writer::project_event_id("feishu:mail:mail-done-2");
        let meta2 = serde_json::json!({
            "mail_id": "mail-done-2",
            "subject": "【合同预评审】星海单条款审核",
            "from": "周法务",
            "is_contract_review": true,
            "lifecycle_phase": "needs_reply",
            "unassigned_event_id": pe2,
        })
        .to_string();
        let ev2_id: i64 = store
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO project_events(id, project_id, category, title, summary, source, occurred_at, created_at)
                     VALUES (?1, NULL, 'external', '【合同预评审】星海单条款审核', '需审核', 'feishu_mail', 1797200000000, 1797200000000)",
                    [&pe2],
                )?;
                tx.execute(
                    "INSERT INTO events(source, ref, chat_ref, actor_ref, kind, level, summary, domain,
                                        project_id, state, msg_ids_json, created_at, due_at, silent_consent,
                                        thread_ref, meta_json)
                     VALUES ('email', 'feishu:mail:thread:th-done-2', 'mail:th-done-2', '周法务', 'deadline',
                             'reply', '需审核', 'work', NULL, 'open', '[\"mail-done-2\"]', 1797200000000,
                             1797415200000, 0, 'th-done-2', ?1)",
                    [&meta2],
                )?;
                Ok::<i64, StoreError>(tx.last_insert_rowid())
            })
            .await
            .unwrap();
        run_cmd(
            &store,
            &hooks,
            "resolve-done-2",
            Command::EventResolve {
                event_id: ev2_id,
                state: "done".into(),
            },
        )
        .await
        .unwrap();
        let unassigned_after_done = store
            .read(|c| views::project_events(c, None, 50).map_err(StoreError::from))
            .await
            .unwrap();
        assert!(
            unassigned_after_done.is_empty(),
            "resolving mail as done must dismiss its unassigned project_event: {unassigned_after_done:?}"
        );
    }

    #[tokio::test]
    async fn project_pin_persists_emits_and_rejects_missing_or_archived() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let hooks: Arc<dyn CommandHooks> = Arc::new(ProjectHooks::new(Lanes::new(store.clone())));

        let pdir = dir.path().join("pin-proj");
        std::fs::create_dir_all(&pdir).unwrap();
        let WriteResult::ProjectAdded { project } = run_cmd(
            &store,
            &hooks,
            "pin-add",
            Command::ProjectAdd {
                path: pdir.to_string_lossy().into_owned(),
                node: None,
                name: Some("Pin Target".into()),
                group: Some("Core".into()),
                summary: None,
            },
        )
        .await
        .unwrap() else {
            panic!("expected ProjectAdded");
        };

        let before = store
            .read({
                let id = project.0.clone();
                move |c| Ok::<_, StoreError>(views::project(c, &id)?.unwrap())
            })
            .await
            .unwrap();
        assert!(!before.pinned);

        let res = run_cmd(
            &store,
            &hooks,
            "pin-on",
            Command::ProjectPin {
                project: project.clone(),
                pinned: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(res, WriteResult::Done);
        let pinned_view = store
            .read({
                let id = project.0.clone();
                move |c| Ok::<_, StoreError>(views::project(c, &id)?.unwrap())
            })
            .await
            .unwrap();
        assert!(pinned_view.pinned);
        assert_eq!(pinned_view.group.as_deref(), Some("Core"));

        run_cmd(
            &store,
            &hooks,
            "pin-off",
            Command::ProjectPin {
                project: project.clone(),
                pinned: false,
            },
        )
        .await
        .unwrap();
        let unpinned_view = store
            .read({
                let id = project.0.clone();
                move |c| Ok::<_, StoreError>(views::project(c, &id)?.unwrap())
            })
            .await
            .unwrap();
        assert!(!unpinned_view.pinned);

        // Archiving makes `ProjectPin` return NotFound.
        run_cmd(
            &store,
            &hooks,
            "pin-archive",
            Command::ProjectArchive {
                project: project.clone(),
                archived: true,
            },
        )
        .await
        .unwrap();
        let err = run_cmd(
            &store,
            &hooks,
            "pin-archived-fail",
            Command::ProjectPin {
                project,
                pinned: true,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);
    }
}
