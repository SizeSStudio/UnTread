//! Project-level long-running automations (deterministic scripts scheduled by `timers`).
//!
//! Definitions live in each project's `config_json` (`ProjectFile.automations`); run state lives in
//! `timers` (`id = "auto:<project_id>:<automation_id>"`, `kind = "automation"`) plus a lightweight
//! runtime status JSON in `kv` (`automation.<project_id>.<automation_id>.status`). No schema
//! migration is required.
//!
//! Execution uses a cleared environment (`PATH`/`HOME`/`LANG`/`TMPDIR` plus `UT_HOME`,
//! `UT_PROJECT_ID`, `UT_AUTOMATION_ID`), a bounded timeout (default 120s, max 600s), bounded output,
//! and per-automation log files under `$UT_HOME/logs/automations/`.

use std::collections::{HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use ut_protocol::api::project::{AutomationSpec, ProjectFile};
use ut_protocol::api::types::{ProjectId, TsMs};
use ut_protocol::api::views::{
    EntityKind, ProjectAutomationKind, ProjectAutomationStatus, ProjectAutomationView,
    ProjectEventCategory,
};

use crate::store::{ChangeOp, Store, StoreError, WriteTx, ids, now_ms};
use crate::timers::{
    Cadence, Fired, TimerClock, TimerHandler, TimerKind, TimerSpec, cancel_in_tx, upsert_in_tx,
};

/// Minimum allowed periodic interval (1 minute) so a typo cannot fork-bomb the host.
const MIN_INTERVAL_SECS: u64 = 60;
const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 600;
const MIN_TIMEOUT_SECS: u64 = 10;
const MAX_OUTPUT_BYTES: usize = 512 * 1024;
const MAX_DRAFTS_FILE_BYTES: u64 = 1024 * 1024;
const MAX_LOG_FILE_BYTES: u64 = 1024 * 1024;
const MAX_SUMMARY_CHARS: usize = 160;
const CREATED_BY: &str = "project.automations";

/// Runtime status stored in `kv` under [`status_kv_key`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AutomationRuntimeState {
    #[serde(default)]
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
}

pub fn timer_id(project_id: &str, automation_id: &str) -> String {
    format!("auto:{project_id}:{automation_id}")
}

pub fn status_kv_key(project_id: &str, automation_id: &str) -> String {
    format!("automation.{project_id}.{automation_id}.status")
}

/// Parses intervals like `5m`, `30m`, `2h`, `1d` (enforcing `>= 60s`).
pub fn parse_every_duration(raw: &str) -> Result<Duration, String> {
    let s = raw.trim();
    if s.len() < 2 {
        return Err(format!("invalid interval {raw:?}"));
    }
    let (num, unit) = s.split_at(s.len() - 1);
    let n: u64 = num
        .trim()
        .parse()
        .map_err(|_| format!("invalid interval number in {raw:?}"))?;
    let mult = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => return Err(format!("unsupported interval unit in {raw:?}")),
    };
    let secs = n
        .checked_mul(mult)
        .ok_or_else(|| format!("interval overflow in {raw:?}"))?;
    if secs < MIN_INTERVAL_SECS {
        return Err(format!("interval {raw:?} must be at least 1m"));
    }
    Ok(Duration::from_secs(secs))
}

/// Human-readable Chinese cadence label for UI display.
pub fn format_cadence(every: Option<&str>, cron: Option<&str>) -> String {
    if let Some(raw) = every.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(d) = parse_every_duration(raw) {
            let secs = d.as_secs();
            if secs % 86_400 == 0 {
                let days = secs / 86_400;
                return if days == 1 {
                    "每天".to_owned()
                } else {
                    format!("每 {days} 天")
                };
            }
            if secs % 3600 == 0 {
                return format!("每 {} 小时", secs / 3600);
            }
            if secs % 60 == 0 {
                return format!("每 {} 分钟", secs / 60);
            }
            return format!("每 {secs} 秒");
        }
        return format!("每 {raw}");
    }
    if let Some(expr) = cron.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("定时 {expr}");
    }
    "手动触发".to_owned()
}

pub fn spec_cadence(spec: &AutomationSpec) -> Result<Option<Cadence>, String> {
    if let Some(every) = spec
        .every
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(Some(Cadence::Every(parse_every_duration(every)?)));
    }
    if let Some(cron) = spec
        .cron
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(Some(Cadence::Cron(cron.to_owned())));
    }
    Ok(None)
}

pub fn load_runtime_state(
    conn: &Connection,
    project_id: &str,
    automation_id: &str,
) -> rusqlite::Result<AutomationRuntimeState> {
    let key = status_kv_key(project_id, automation_id);
    let raw: Option<String> = conn
        .prepare_cached("SELECT value_json FROM kv WHERE key = ?1")?
        .query_row([&key], |r| r.get(0))
        .optional()?;
    Ok(raw
        .and_then(|s| serde_json::from_str::<AutomationRuntimeState>(&s).ok())
        .unwrap_or_default())
}

pub fn save_runtime_state(
    tx: &WriteTx<'_>,
    project_id: &str,
    automation_id: &str,
    state: &AutomationRuntimeState,
) -> rusqlite::Result<()> {
    let key = status_kv_key(project_id, automation_id);
    let val = serde_json::to_string(state).unwrap_or_else(|_| "{}".to_owned());
    tx.prepare_cached(
        "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json,
                                        updated_at = excluded.updated_at",
    )?
    .execute(params![key, val, tx.now()])?;
    Ok(())
}

/// Builds the list of [`ProjectAutomationView`] entries for one project (configured `automations`
/// plus any scheduled `patrol` timer on this project).
pub fn views_for_project(
    conn: &Connection,
    project_id: &str,
    file: Option<&ProjectFile>,
) -> rusqlite::Result<Vec<ProjectAutomationView>> {
    let mut out = Vec::new();
    if let Some(f) = file {
        for auto in &f.automations {
            let tid = timer_id(project_id, &auto.id);
            type TimerRow = (String, Option<i64>, i64, Option<String>, i64);
            let timer: Option<TimerRow> = conn
                .prepare_cached(
                    "SELECT status, last_fired_at, due_at, last_result, failures
                     FROM timers WHERE id = ?1",
                )?
                .query_row([&tid], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })
                .optional()?;
            let rt = load_runtime_state(conn, project_id, &auto.id)?;
            let (timer_status, last_fired, next_due, failures) = match timer {
                Some((st, last, due, _res, fail)) => (st, last, Some(due), fail.max(0) as u32),
                None => (
                    if auto.enabled {
                        "active".to_owned()
                    } else {
                        "paused".to_owned()
                    },
                    None,
                    None,
                    0,
                ),
            };
            let status = if rt.running {
                ProjectAutomationStatus::Running
            } else if timer_status == "paused" {
                ProjectAutomationStatus::Paused
            } else if failures > 0 || rt.last_ok == Some(false) {
                ProjectAutomationStatus::Failing
            } else {
                ProjectAutomationStatus::Active
            };
            out.push(ProjectAutomationView {
                id: auto.id.clone(),
                title: auto.title.clone(),
                kind: ProjectAutomationKind::Script,
                cadence: format_cadence(auto.every.as_deref(), auto.cron.as_deref()),
                status,
                description: auto.description.clone(),
                last_at: rt.last_at.or(last_fired),
                next_due_at: (timer_status == "active").then_some(next_due).flatten(),
                last_summary: rt.last_summary,
                log_path: rt.log_path,
                failures,
                controllable: auto
                    .command
                    .as_deref()
                    .is_some_and(|c| !c.trim().is_empty()),
            });
        }
    }
    Ok(out)
}

/// Syncs `ProjectFile.automations` across all active projects into `timers` (`auto:<pid>:<aid>`).
/// Existing paused status is preserved across restarts; removed automations are cancelled.
pub fn sync_automations_in_tx(tx: &WriteTx<'_>, clock: &TimerClock) -> Result<usize, StoreError> {
    let rows: Vec<(String, Option<String>)> = tx
        .prepare("SELECT id, config_json FROM projects WHERE archived_at IS NULL")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;

    let mut keep = HashSet::new();
    for (project_id, config_json) in rows {
        let Some(raw) = config_json else { continue };
        let Ok(file) = serde_json::from_str::<ProjectFile>(&raw) else {
            continue;
        };
        for auto in &file.automations {
            if auto.id.trim().is_empty()
                || auto
                    .command
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
            {
                continue;
            }
            let cadence = match spec_cadence(auto) {
                Ok(Some(c)) => c,
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!(project = %project_id, automation = %auto.id, error = %e, "invalid project automation cadence");
                    continue;
                }
            };
            let id = timer_id(&project_id, &auto.id);
            let existed: bool = tx
                .prepare_cached("SELECT 1 FROM timers WHERE id = ?1")?
                .query_row([&id], |_| Ok(true))
                .optional()?
                .unwrap_or(false);
            let spec = TimerSpec {
                id: id.clone(),
                kind: TimerKind::Automation,
                lane: None,
                project_id: Some(ProjectId(project_id.clone())),
                cadence,
                first_due: None,
                payload: json!({
                    "project_id": project_id,
                    "automation_id": auto.id,
                    "title": auto.title,
                }),
                created_by: CREATED_BY.to_owned(),
            };
            if let Err(e) = upsert_in_tx(tx, &spec, clock) {
                tracing::warn!(timer = %id, error = %e, "failed to upsert automation timer");
                continue;
            }
            if !existed && !auto.enabled {
                tx.prepare_cached("UPDATE timers SET status = 'paused' WHERE id = ?1")?
                    .execute([&id])?;
            }
            keep.insert(id);
        }
    }

    let existing: Vec<String> = tx
        .prepare("SELECT id FROM timers WHERE created_by = ?1 AND status IN ('active', 'paused')")?
        .query_map([CREATED_BY], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in existing.into_iter().filter(|id| !keep.contains(id)) {
        let _ = cancel_in_tx(tx, &id);
    }
    Ok(keep.len())
}

/// Clears any stale `running: true` flags persisted in `kv` from a previous hub process before a
/// restart or crash, so UI never stays stuck on `运行中` after reboot.
pub fn clear_stale_running_in_tx(tx: &WriteTx<'_>) -> Result<usize, StoreError> {
    let rows: Vec<(String, String)> = tx
        .prepare("SELECT key, value_json FROM kv WHERE key LIKE 'automation.%.status'")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut cleared = 0usize;
    for (key, raw) in rows {
        let Ok(mut st) = serde_json::from_str::<AutomationRuntimeState>(&raw) else {
            continue;
        };
        if !st.running {
            continue;
        }
        st.running = false;
        let val = serde_json::to_string(&st).unwrap_or_else(|_| "{}".to_owned());
        tx.prepare_cached("UPDATE kv SET value_json = ?2, updated_at = ?3 WHERE key = ?1")?
            .execute(params![key, val, tx.now()])?;
        cleared += 1;
    }
    Ok(cleared)
}

/// Runs project script automations asynchronously with concurrency dedupe, clean env, timeout,
/// bounded log files, and live `EntityKind::Project` upserts.
pub struct AutomationRunner {
    store: Store,
    home: PathBuf,
    outbox: Option<crate::outbox::Outbox>,
    in_flight: Mutex<HashSet<(String, String)>>,
    runtime: OnceLock<tokio::runtime::Handle>,
}

impl AutomationRunner {
    pub fn new(store: Store, home: PathBuf) -> Self {
        let runtime = OnceLock::new();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let _ = runtime.set(handle);
        }
        Self {
            store,
            home,
            outbox: None,
            in_flight: Mutex::new(HashSet::new()),
            runtime,
        }
    }

    /// Attaches the hub's [`crate::outbox::Outbox`] so script-ingested drafts immediately wake
    /// Feishu approval cards and the sender loop.
    pub fn with_outbox(mut self, outbox: crate::outbox::Outbox) -> Self {
        self.outbox = Some(outbox);
        self
    }

    /// Binds a Tokio runtime handle so timer callbacks running on the SQLite writer OS thread can
    /// still spawn async automation executions.
    pub fn attach_runtime(&self, handle: tokio::runtime::Handle) {
        let _ = self.runtime.set(handle);
    }

    /// Spawns one execution on the hub's Tokio runtime; duplicate overlapping triggers for the
    /// same `(project, automation)` are coalesced (dropped while in flight).
    pub fn trigger_now(self: &Arc<Self>, project_id: ProjectId, automation_id: String) {
        let Some(handle) = self
            .runtime
            .get()
            .cloned()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            tracing::warn!(project = %project_id, automation = %automation_id, "no tokio runtime to run automation");
            return;
        };
        let runner = Arc::clone(self);
        handle.spawn(async move {
            runner.execute(project_id, automation_id).await;
        });
    }

    pub fn timer_handler(self: &Arc<Self>) -> Arc<dyn TimerHandler> {
        Arc::new(AutomationTimerHandler {
            runner: Arc::clone(self),
        })
    }

    pub async fn execute(self: Arc<Self>, project_id: ProjectId, automation_id: String) {
        let key = (project_id.0.clone(), automation_id.clone());
        {
            let mut guard = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.insert(key.clone()) {
                tracing::debug!(project = %project_id, automation = %automation_id, "automation already running; skipping overlap");
                return;
            }
        }
        let _release = InFlightGuard {
            runner: Arc::clone(&self),
            key,
        };

        let loaded = self
            .store
            .read({
                let pid = project_id.0.clone();
                let aid = automation_id.clone();
                move |c| -> Result<Option<(String, String, AutomationSpec)>, StoreError> {
                    let row: Option<(String, String, Option<String>)> = c
                        .prepare_cached(
                            "SELECT slug, root_path, config_json FROM projects
                             WHERE id = ?1 AND archived_at IS NULL",
                        )?
                        .query_row([&pid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                        .optional()?;
                    let Some((slug, root_path, config_json)) = row else {
                        return Ok(None);
                    };
                    let Some(raw) = config_json else {
                        return Ok(None);
                    };
                    let Ok(file) = serde_json::from_str::<ProjectFile>(&raw) else {
                        return Ok(None);
                    };
                    let Some(spec) = file.automations.into_iter().find(|a| a.id == aid) else {
                        return Ok(None);
                    };
                    Ok(Some((slug, root_path, spec)))
                }
            })
            .await;

        let Ok(Some((slug, root_path, spec))) = loaded else {
            return;
        };
        let Some(command) = spec
            .command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };

        let log_path = self.log_file_path(&slug, &spec.id);
        let log_path_str = log_path.to_string_lossy().into_owned();

        // Mark running in `kv` and notify connected clients.
        let _ = self
            .store
            .write({
                let pid = project_id.0.clone();
                let aid = automation_id.clone();
                let lp = log_path_str.clone();
                move |tx| -> Result<(), StoreError> {
                    let mut st = load_runtime_state(tx, &pid, &aid)?;
                    st.running = true;
                    st.log_path = Some(lp);
                    save_runtime_state(tx, &pid, &aid, &st)?;
                    tx.emit(EntityKind::Project, &pid, ChangeOp::Upsert)?;
                    Ok(())
                }
            })
            .await;

        let cwd = resolve_cwd(&root_path, spec.cwd.as_deref());
        let timeout_secs = spec
            .timeout_secs
            .unwrap_or(DEFAULT_TIMEOUT_SECS)
            .clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);
        let drafts_path = self.drafts_file_path(&slug, &spec.id);
        if let Some(parent) = drafts_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::remove_file(&drafts_path);

        let outcome = run_shell_command(
            command,
            &cwd,
            &self.home,
            &project_id.0,
            &spec.id,
            &drafts_path,
            Duration::from_secs(timeout_secs),
        )
        .await;

        let finished_at = now_ms();
        append_log(&log_path, &spec.title, &outcome);

        let (ok, mut summary, notable_event) =
            summarize_outcome(&spec.title, &outcome, timeout_secs);
        let parsed_drafts = {
            let path = drafts_path.clone();
            if ok {
                tokio::task::spawn_blocking(move || read_and_cleanup_drafts_file(&path))
                    .await
                    .unwrap_or_else(|e| Err(format!("读取草稿任务异常：{e}")))
            } else {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = fs::remove_file(&path);
                })
                .await;
                Ok(Vec::new())
            }
        };
        let (draft_entries, draft_parse_err) = match parsed_drafts {
            Ok(v) => (v, None),
            Err(e) => (Vec::new(), Some(e)),
        };

        let ingested = self
            .store
            .write({
                let pid = project_id.0.clone();
                let aid = automation_id.clone();
                let lp = log_path_str.clone();
                let ev = notable_event;
                move |tx| -> Result<crate::outbox::ScriptDraftIngestReport, StoreError> {
                    let mut ingest_report = crate::outbox::ScriptDraftIngestReport::default();
                    if let Some(err) = draft_parse_err {
                        ingest_report.rejected.push(err);
                    } else if !draft_entries.is_empty() {
                        ingest_report = crate::outbox::ingest_script_drafts_in_tx(
                            tx,
                            &pid,
                            &aid,
                            &draft_entries,
                        )?;
                    }
                    if ingest_report.queued > 0 {
                        summary = format!("{summary} · 已入队 {} 条发件箱草稿", ingest_report.queued);
                    } else if !ingest_report.rejected.is_empty() {
                        summary = format!(
                            "{summary} · 草稿入队拒绝 {} 条",
                            ingest_report.rejected.len()
                        );
                    }
                    let st = AutomationRuntimeState {
                        running: false,
                        last_at: Some(finished_at),
                        last_ok: Some(ok),
                        last_summary: Some(summary),
                        log_path: Some(lp.clone()),
                    };
                    save_runtime_state(tx, &pid, &aid, &st)?;
                    let tid = timer_id(&pid, &aid);
                    if ok {
                        tx.prepare_cached(
                            "UPDATE timers SET last_fired_at = ?2, last_result = 'ok', failures = 0
                             WHERE id = ?1",
                        )?
                        .execute(params![tid, finished_at])?;
                    } else {
                        tx.prepare_cached(
                            "UPDATE timers SET last_fired_at = ?2, last_result = 'failed', failures = failures + 1
                             WHERE id = ?1",
                        )?
                        .execute(params![tid, finished_at])?;
                    }
                    if let Some((cat, title, detail)) = ev {
                        let event_id = ids::new_id("pe");
                        tx.prepare_cached(
                            "INSERT INTO project_events
                               (id, project_id, category, title, summary, source, occurred_at, created_at, source_path)
                             VALUES (?1, ?2, ?3, ?4, ?5, 'automation', ?6, ?6, ?7)",
                        )?
                        .execute(params![
                            event_id,
                            pid,
                            crate::lane::wire_str(&cat),
                            title,
                            detail,
                            finished_at,
                            lp,
                        ])?;
                    }
                    tx.emit(EntityKind::Project, &pid, ChangeOp::Upsert)?;
                    Ok(ingest_report)
                }
            })
            .await;

        match ingested {
            Ok(report) => {
                if !report.rejected.is_empty() {
                    tracing::warn!(
                        project = %project_id.0,
                        automation = %automation_id,
                        rejected = ?report.rejected,
                        "automation script outbox drafts rejected"
                    );
                }
                if report.queued > 0
                    && let Some(outbox) = &self.outbox
                {
                    outbox.cards_changed();
                    outbox.kick_sender();
                }
            }
            Err(e) => {
                tracing::warn!(
                    project = %project_id.0,
                    automation = %automation_id,
                    error = %e,
                    "failed to persist automation completion state"
                );
            }
        }
    }

    fn drafts_file_path(&self, slug: &str, automation_id: &str) -> PathBuf {
        let safe = |s: &str| -> String {
            s.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect()
        };
        let run_tag = ids::new_id("drf");
        self.home.join("logs").join("automations").join(format!(
            ".drafts-{}-{}-{}.jsonl",
            safe(slug),
            safe(automation_id),
            run_tag
        ))
    }

    fn log_file_path(&self, slug: &str, automation_id: &str) -> PathBuf {
        let safe = |s: &str| -> String {
            s.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect()
        };
        self.home.join("logs").join("automations").join(format!(
            "{}-{}.log",
            safe(slug),
            safe(automation_id)
        ))
    }
}

struct InFlightGuard {
    runner: Arc<AutomationRunner>,
    key: (String, String),
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut guard = self
            .runner
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.remove(&self.key);
    }
}

struct AutomationTimerHandler {
    runner: Arc<AutomationRunner>,
}

impl TimerHandler for AutomationTimerHandler {
    fn fire(&self, tx: &WriteTx<'_>, t: &Fired) -> Result<(), StoreError> {
        let Some(pid) = t
            .payload
            .get("project_id")
            .and_then(|v| v.as_str())
            .map(|s| ProjectId(s.to_owned()))
            .or_else(|| t.project_id.clone())
        else {
            return Ok(());
        };
        let Some(aid) = t
            .payload
            .get("automation_id")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
        else {
            return Ok(());
        };
        let mut st = load_runtime_state(tx, &pid.0, &aid)?;
        st.running = true;
        save_runtime_state(tx, &pid.0, &aid, &st)?;
        tx.emit(EntityKind::Project, &pid.0, ChangeOp::Upsert)?;
        self.runner.trigger_now(pid, aid);
        Ok(())
    }
}

#[derive(Debug)]
enum RunOutcome {
    Exited { code: Option<i32>, output: String },
    TimedOut { output: String },
    SpawnError(String),
}

fn resolve_cwd(root_path: &str, cwd: Option<&str>) -> PathBuf {
    let root = PathBuf::from(root_path);
    match cwd.map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) => {
            let p = Path::new(c);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                root.join(p)
            }
        }
        None => root,
    }
}

fn read_and_cleanup_drafts_file(
    path: &Path,
) -> Result<Vec<crate::outbox::ScriptDraftEntry>, String> {
    let read = crate::boot::private_file::read_regular_bounded(path, MAX_DRAFTS_FILE_BYTES);
    let _ = fs::remove_file(path);
    match read {
        Ok(None) => Ok(Vec::new()),
        Ok(Some(file)) => {
            let raw = String::from_utf8(file.bytes)
                .map_err(|_| "草稿文件不是有效的 UTF-8 文本".to_owned())?;
            crate::outbox::parse_script_drafts(&raw)
        }
        Err(crate::boot::private_file::FileError::NotAFile { .. }) => {
            Err("草稿文件不是常规文件（禁止符号链接或管道）".into())
        }
        Err(crate::boot::private_file::FileError::TooLarge { .. }) => {
            Err("草稿文件超过 1 MiB 上限".into())
        }
        Err(e) => Err(format!("读取草稿文件失败：{e}")),
    }
}

async fn run_shell_command(
    command: &str,
    cwd: &Path,
    ut_home: &Path,
    project_id: &str,
    automation_id: &str,
    drafts_path: &Path,
    timeout: Duration,
) -> RunOutcome {
    let mut cmd = Command::new("/bin/sh");
    cmd.env_clear();
    for key in [
        "PATH",
        "HOME",
        "USER",
        "LANG",
        "TMPDIR",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "no_proxy",
    ] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    if std::env::var_os("LANG").is_none() {
        cmd.env("LANG", "en_US.UTF-8");
    }
    cmd.env("UT_HOME", ut_home)
        .env("UT_PROJECT_ID", project_id)
        .env("UT_AUTOMATION_ID", automation_id)
        .env("UT_OUTBOX_DRAFTS_FILE", drafts_path)
        .arg("-c")
        .arg(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if cwd.is_dir() {
        cmd.current_dir(cwd);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return RunOutcome::SpawnError(e.to_string()),
    };
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let read_out = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout.take() {
            let mut limited = (&mut r).take(MAX_OUTPUT_BYTES as u64);
            let _ = limited.read_to_end(&mut buf).await;
        }
        buf
    });
    let read_err = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut r) = stderr.take() {
            let mut limited = (&mut r).take(MAX_OUTPUT_BYTES as u64);
            let _ = limited.read_to_end(&mut buf).await;
        }
        buf
    });

    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => {
            let out_b = read_out.await.unwrap_or_default();
            let err_b = read_err.await.unwrap_or_default();
            let output = combine_output(&out_b, &err_b);
            RunOutcome::Exited {
                code: status.code(),
                output,
            }
        }
        Ok(Err(e)) => RunOutcome::SpawnError(e.to_string()),
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let out_b = read_out.await.unwrap_or_default();
            let err_b = read_err.await.unwrap_or_default();
            RunOutcome::TimedOut {
                output: combine_output(&out_b, &err_b),
            }
        }
    }
}

fn combine_output(stdout: &[u8], stderr: &[u8]) -> String {
    let mut s = String::from_utf8_lossy(stdout).into_owned();
    let err = String::from_utf8_lossy(stderr);
    if !err.trim().is_empty() {
        if !s.is_empty() && !s.ends_with('\n') {
            s.push('\n');
        }
        s.push_str(&err);
    }
    s
}

fn append_log(path: &Path, title: &str, outcome: &RunOutcome) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(meta) = fs::metadata(path)
        && meta.len() > MAX_LOG_FILE_BYTES
    {
        // Keep the newest tail (~256 KiB) so logs stay bounded on disk.
        if let Ok(raw) = fs::read_to_string(path) {
            let keep: VecDeque<&str> = raw.lines().rev().take(400).collect();
            let trimmed: String = keep.into_iter().rev().collect::<Vec<_>>().join("\n");
            let _ = fs::write(path, format!("{trimmed}\n"));
        }
    }
    let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    let ts = jiff::Timestamp::now();
    let (status_line, body) = match outcome {
        RunOutcome::Exited { code, output } => (
            format!(
                "exit={}",
                code.map_or("signal".to_owned(), |c| c.to_string())
            ),
            output.as_str(),
        ),
        RunOutcome::TimedOut { output } => ("timeout".to_owned(), output.as_str()),
        RunOutcome::SpawnError(e) => ("spawn_error".to_owned(), e.as_str()),
    };
    let _ = writeln!(f, "=== [{ts}] {title} ({status_line}) ===");
    if body.trim().is_empty() {
        let _ = writeln!(f, "(no output)");
    } else {
        let _ = writeln!(f, "{}", body.trim_end());
    }
}

fn clip(s: &str, max: usize) -> String {
    let clean = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= max {
        clean
    } else {
        let mut out: String = clean.chars().take(max).collect();
        out.push('…');
        out
    }
}

fn summarize_outcome(
    title: &str,
    outcome: &RunOutcome,
    timeout_secs: u64,
) -> (bool, String, Option<(ProjectEventCategory, String, String)>) {
    match outcome {
        RunOutcome::Exited {
            code: Some(0),
            output,
        } => {
            let lines: Vec<&str> = output
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            let summary = lines
                .last()
                .map(|l| clip(l, MAX_SUMMARY_CHARS))
                .unwrap_or_else(|| "正常（无新动态）".to_owned());
            let notable = lines.iter().rev().find_map(|line| {
                if line.contains("[SWEEP:MERGE]") || line.contains("[MERGED]") {
                    Some((
                        ProjectEventCategory::Progress,
                        format!("{title}：自动合并 PR"),
                        clip(line, 240),
                    ))
                } else if line.contains("[SWEEP:FAIL]") || line.contains("[SWEEP:CONFLICT]") {
                    Some((
                        ProjectEventCategory::Blocker,
                        format!("{title}：发现 CI 失败或冲突"),
                        clip(line, 240),
                    ))
                } else if line.contains("[SWEEP:HOLD]") {
                    Some((
                        ProjectEventCategory::Note,
                        format!("{title}：敏感 PR 等待人工合并"),
                        clip(line, 240),
                    ))
                } else {
                    None
                }
            });
            (true, summary, notable)
        }
        RunOutcome::Exited { code, output } => {
            let tail = output
                .lines()
                .rev()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(|l| clip(l, 120))
                .unwrap_or_default();
            let code_str = code.map_or("signal".to_owned(), |c| c.to_string());
            let msg = if tail.is_empty() {
                format!("失败（退出码 {code_str}）")
            } else {
                format!("失败（退出码 {code_str}）：{tail}")
            };
            (
                false,
                msg.clone(),
                Some((
                    ProjectEventCategory::Blocker,
                    format!("{title} 执行失败"),
                    msg,
                )),
            )
        }
        RunOutcome::TimedOut { .. } => {
            let msg = format!("执行超时（超过 {timeout_secs} 秒）");
            (
                false,
                msg.clone(),
                Some((ProjectEventCategory::Blocker, format!("{title} 超时"), msg)),
            )
        }
        RunOutcome::SpawnError(e) => {
            let msg = format!("无法启动：{}", clip(e, 120));
            (
                false,
                msg.clone(),
                Some((
                    ProjectEventCategory::Blocker,
                    format!("{title} 启动失败"),
                    msg,
                )),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::store::StoreOptions;

    #[test]
    fn parses_intervals_and_formats_cadence() {
        assert_eq!(
            parse_every_duration("5m").unwrap(),
            Duration::from_secs(300)
        );
        assert_eq!(
            parse_every_duration("2h").unwrap(),
            Duration::from_secs(7200)
        );
        assert_eq!(
            parse_every_duration("1d").unwrap(),
            Duration::from_secs(86400)
        );
        assert!(parse_every_duration("30s").is_err(), "below 1m floor");
        assert_eq!(format_cadence(Some("5m"), None), "每 5 分钟");
        assert_eq!(format_cadence(Some("1d"), None), "每天");
        assert_eq!(format_cadence(None, Some("0 9 * * *")), "定时 0 9 * * *");
    }

    #[tokio::test]
    async fn sync_preserves_paused_and_execute_writes_log_status_and_event() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let cfg = serde_json::json!({
            "version": 1,
            "name": "Demo Ops",
            "automations": [
                {
                    "id": "pr-sweep",
                    "title": "PR 自动巡检",
                    "description": "每 5 分钟检查 open PR",
                    "every": "5m",
                    "command": "echo '[SWEEP:MERGE] PR #99 merged'"
                }
            ]
        })
        .to_string();
        let root = dir.path().to_string_lossy().into_owned();
        store
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO projects(id, slug, name, root_path, config_json, default_role, created_at, updated_at)
                     VALUES ('pj_ops', 'demo-ops', 'Demo Ops', ?1, ?2, 'main', 1, 1)",
                    params![root, cfg],
                )?;
                sync_automations_in_tx(tx, &TimerClock::default())?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();

        // Pause the timer, then re-sync: paused status must stick.
        store
            .write(|tx| {
                tx.execute(
                    "UPDATE timers SET status = 'paused' WHERE id = 'auto:pj_ops:pr-sweep'",
                    [],
                )?;
                sync_automations_in_tx(tx, &TimerClock::default())?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        let views_paused = store
            .read(|c| {
                let raw: String = c.query_row(
                    "SELECT config_json FROM projects WHERE id = 'pj_ops'",
                    [],
                    |r| r.get(0),
                )?;
                let file: ProjectFile = serde_json::from_str(&raw).unwrap();
                Ok::<_, StoreError>(views_for_project(c, "pj_ops", Some(&file))?)
            })
            .await
            .unwrap();
        assert_eq!(views_paused.len(), 1);
        assert_eq!(views_paused[0].status, ProjectAutomationStatus::Paused);
        assert_eq!(views_paused[0].cadence, "每 5 分钟");

        // Execute the automation directly and verify log, kv status, and timeline event.
        let runner = Arc::new(AutomationRunner::new(
            store.clone(),
            dir.path().to_path_buf(),
        ));
        runner
            .execute(ProjectId("pj_ops".into()), "pr-sweep".into())
            .await;

        let rt = store
            .read(|c| Ok::<_, StoreError>(load_runtime_state(c, "pj_ops", "pr-sweep")?))
            .await
            .unwrap();
        assert!(!rt.running);
        assert_eq!(rt.last_ok, Some(true));
        assert!(
            rt.last_summary
                .as_deref()
                .unwrap()
                .contains("PR #99 merged")
        );
        let log_file = rt.log_path.expect("log_path set");
        let log_text = fs::read_to_string(&log_file).unwrap();
        assert!(log_text.contains("PR #99 merged"));

        let ev_count: i64 = store
            .read(|c| {
                Ok::<_, StoreError>(c.query_row(
                    "SELECT COUNT(*) FROM project_events WHERE project_id = 'pj_ops' AND source = 'automation'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(
            ev_count, 1,
            "notable merge line should surface as one project event"
        );
    }

    #[tokio::test]
    async fn trigger_now_works_from_non_tokio_blocking_thread() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let cfg = ProjectFile {
            version: 1,
            name: "Ops".into(),
            slug: Some("ops".into()),
            group: None,
            aliases: vec![],
            dirs: vec![],
            sources: vec![],
            patrol: None,
            actions: vec![],
            automations: vec![AutomationSpec {
                id: "bg-ping".into(),
                title: "后台巡检".into(),
                description: None,
                every: Some("5m".into()),
                cron: None,
                command: Some("echo 'blocking-thread-ok'".into()),
                cwd: None,
                timeout_secs: Some(30),
                enabled: true,
            }],
            views: vec![],
            roles: None,
            outbound: vec![],
        };
        let cfg_json = serde_json::to_string(&cfg).unwrap();
        let root_str = dir.path().to_string_lossy().into_owned();
        store
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO projects(id, slug, name, root_path, config_json, created_at, updated_at)
                     VALUES ('pj_bg', 'ops', 'Ops', ?1, ?2, ?3, ?3)",
                    params![root_str, cfg_json, tx.now()],
                )?;
                sync_automations_in_tx(tx, &TimerClock::default())?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();

        let runner = Arc::new(AutomationRunner::new(
            store.clone(),
            dir.path().to_path_buf(),
        ));
        let runner_bg = Arc::clone(&runner);
        // Simulate Store::write's dedicated OS thread (outside any Tokio runtime context).
        std::thread::spawn(move || {
            assert!(tokio::runtime::Handle::try_current().is_err());
            runner_bg.trigger_now(ProjectId("pj_bg".into()), "bg-ping".into());
        })
        .join()
        .unwrap();

        let mut done = false;
        for _ in 0..50 {
            let rt = store
                .read(|c| Ok::<_, StoreError>(load_runtime_state(c, "pj_bg", "bg-ping")?))
                .await
                .unwrap();
            if rt.last_summary.as_deref() == Some("blocking-thread-ok") && !rt.running {
                done = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            done,
            "automation triggered from blocking thread must finish"
        );
    }
}
