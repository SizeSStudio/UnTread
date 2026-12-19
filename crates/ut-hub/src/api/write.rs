//! Writes. One transaction per command: the change, its `change_log` rows and the `client_ops` record
//! commit together, so a retry with the same `client_op_id` gets the same receipt (same `seq`) and a
//! retry with different content gets `client_op_reused` (§触6.4).
//!
//! Side effects outside the database (cancel a run on its node, drop a removed device's links) run
//! after the commit. A replay re-derives them from the current state (the run is still going → cancel
//! again), so a hub that died between the commit and the effect doesn't leave them undone.
//!
//! The writing device is re-checked inside the transaction: a removal that commits while the session's
//! kick is still in flight can't be followed by a write from it.

use std::time::Duration;

use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};
use ut_protocol::api::types::{
    DeviceRole, Domain, LaneId, Origin, OriginKind, OutboxId, ProjectId, RoleName, RunId, SendMode,
};
use ut_protocol::api::views::{
    ChannelKind, EntityKind, EntityView, RunStatus, SeatPhase, ThreadKind, WorkdirView,
};
use ut_protocol::api::{ApiError, Command, ErrorCode, Reply, WriteAck, WriteResult};

use super::devices::{audit_in_tx, create_invite, emit_device, invite_link};
use super::{Api, WriteCtx, api_error, blobs, conflict, internal, views};
use crate::config::roles::{RoleMode, hub_only, role_mode};
use crate::lane::{
    InputKind, InputPayload, LaneError, LaneEvent, LaneSpec, RunEnd, edit_input_in_tx, end_run,
    ensure_lane, post_in_tx, promote_input_in_tx, reorder_input_in_tx, resume_interrupted_in_tx,
    set_queue_paused_in_tx, wire_parse, withdraw_in_tx,
};
use crate::node::OneShotError;
use crate::outbox::{EditBy, OutboxError};
use crate::store::{ChangeOp, StoreError, WriteTx, ids};

/// Timeout for light-role `draft` one-shot revision (`OutboxAiRevise`).
const OUTBOX_AI_REVISE_TIMEOUT: Duration = Duration::from_secs(60);
/// Hard cap on user revision instruction length (chars).
const OUTBOX_AI_INSTRUCTION_MAX_CHARS: usize = 500;

/// Work to do after the commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Effect {
    StopRun(RunId),
    Kick(ut_protocol::api::types::DeviceId),
    /// The owner's `/compact`: sent to the node holding the lane's session after the commit.
    Compact {
        lane: LaneId,
        instructions: Option<String>,
    },
    /// Releases the live ACP child process for `lane` while preserving its `session_ref`.
    ReleaseLane(LaneId),
}

/// Longest compaction instruction passed to the agent (chars).
const COMPACT_INSTRUCTIONS_MAX_CHARS: usize = 2000;
/// Budget of the handoff summary written into the new thread (S21: code-assembled, not a model call).
const HANDOFF_SUMMARY_BUDGET: usize = 4 * 1024;

#[derive(Debug)]
enum WErr {
    Api(Box<ApiError>),
    Store(StoreError),
}

impl From<StoreError> for WErr {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}
impl From<rusqlite::Error> for WErr {
    fn from(e: rusqlite::Error) -> Self {
        Self::Store(StoreError::Sqlite(e))
    }
}
impl From<serde_json::Error> for WErr {
    fn from(e: serde_json::Error) -> Self {
        Self::Store(StoreError::Json(e))
    }
}
impl From<LaneError> for WErr {
    fn from(e: LaneError) -> Self {
        match e {
            LaneError::Store(s) => Self::Store(s),
            LaneError::UnknownLane(l) => Self::Api(Box::new(api_error(
                ErrorCode::NotFound,
                format!("no such thread {l}"),
            ))),
            other => Self::Api(Box::new(api_error(ErrorCode::Conflict, other.to_string()))),
        }
    }
}
impl From<Box<ApiError>> for WErr {
    fn from(e: Box<ApiError>) -> Self {
        Self::Api(e)
    }
}

fn err(code: ErrorCode, msg: impl Into<String>) -> WErr {
    WErr::Api(Box::new(api_error(code, msg)))
}

fn request_hash(cmd: &Command) -> String {
    hex::encode(Sha256::digest(serde_json::to_vec(cmd).unwrap_or_default()))
}

fn removed() -> WErr {
    err(ErrorCode::Forbidden, "this device was removed; pair again")
}

pub(crate) async fn write(api: &Api, ctx: WriteCtx, session_id: u64, cmd: Command) -> Reply {
    // Blob chunks are idempotent by sha256 on their own and touch only files, so they skip client_ops.
    if let Command::BlobPut {
        sha256,
        offset,
        total,
        data,
    } = cmd
    {
        if !api.device_active(&ctx.device).await {
            return Reply::Error(api_error(
                ErrorCode::Forbidden,
                "this device was removed; pair again",
            ));
        }
        let dir = api.opts().blobs_dir.clone();
        let seq = api.store().current_seq();
        let spools = api.blob_spools().clone();
        let device = ctx.device.clone();
        return match tokio::task::spawn_blocking(move || {
            blobs::put_chunk(
                &dir, &spools, &device, session_id, &sha256, offset, total, &data,
            )
        })
        .await
        {
            Ok(Ok((blob, complete))) => Reply::Written(WriteAck {
                seq,
                result: WriteResult::BlobStored { blob, complete },
            }),
            Ok(Err(e)) => Reply::Error(*e),
            Err(e) => Reply::Error(internal(e)),
        };
    }

    // Inline AI draft revision runs an async one-shot call before committing the edited draft inside
    // an idempotent `client_ops` write transaction.
    if let Command::OutboxAiRevise {
        outbox,
        draft_version,
        instruction,
    } = &cmd
    {
        return write_outbox_ai_revise(
            api,
            ctx,
            cmd.clone(),
            outbox.clone(),
            *draft_version,
            instruction.clone(),
        )
        .await;
    }

    // On-demand external sources sync runs external CLIs asynchronously outside SQLite locks.
    if let Command::SourcesSync { only } = &cmd {
        return write_sources_sync(api, &ctx, only.clone()).await;
    }

    // Owner birth profile save writes strictly to `agent-home/self.yaml` (never logged, never in KB).
    if let Command::OwnerSelfProfileSave {
        birth_date,
        birth_time,
        gender,
        timezone,
        place,
    } = &cmd
    {
        return write_owner_self_profile_save(
            api,
            &ctx,
            birth_date,
            birth_time,
            gender,
            timezone.as_deref(),
            place.as_deref(),
        )
        .await;
    }

    // Hot-reloading hub operational settings (`hub.yaml`, `sources.yaml`, `jobs.yaml`, `roles.yaml`).
    if let Command::HubSettingsUpdate { patch } = &cmd {
        return write_hub_settings_update(api, &ctx, patch).await;
    }
    if let Command::JobToggle { name, enabled } = &cmd {
        return write_job_toggle(api, &ctx, name, *enabled).await;
    }
    if let Command::JobRunNow { name } = &cmd {
        return write_job_run_now(api, &ctx, name).await;
    }
    if let Command::RoleBindingUpdate {
        role,
        agent,
        model,
        node,
    } = &cmd
    {
        return write_role_binding_update(
            api,
            &ctx,
            *role,
            agent,
            model.as_deref(),
            node.as_deref(),
        )
        .await;
    }
    if let Command::PresenceHeartbeat { viewing_ref } = &cmd {
        return write_presence_heartbeat(api, &ctx, viewing_ref.as_deref()).await;
    }
    if let Command::DevicePushTokenSet { token } = cmd {
        return write_device_push_token_set(api, &ctx, token).await;
    }
    if let Command::RuleDecision { id, decision } = &cmd
        && !matches!(decision, ut_protocol::api::views::RuleDecision::Reject)
    {
        return decide_rule(api, &ctx, &cmd, id, decision).await;
    }
    if let Command::DreamRollback { run_id } = &cmd {
        return write_dream_rollback(api, &ctx, &cmd, run_id).await;
    }
    if let Command::MemoryForget { path, line, reason } = &cmd {
        return write_memory_forget(api, &ctx, &cmd, path, line, reason).await;
    }
    if let Command::ThreadRewind {
        lane,
        run,
        restore_files,
    } = &cmd
    {
        return write_thread_rewind(api, &ctx, &cmd, lane, run, *restore_files).await;
    }

    let hash = request_hash(&cmd);
    let committed_cmd = cmd.clone();
    let api2 = api.clone();
    let res = api
        .store()
        .write(move |tx| -> Result<(WriteAck, Vec<Effect>), WErr> {
            if !super::devices::is_active(tx, &ctx.device.0)? {
                return Err(removed());
            }
            let prior: Option<(String, String, i64)> = tx
                .prepare_cached(
                    "SELECT request_hash, result_json, seq FROM client_ops
                     WHERE device_id = ?1 AND client_op_id = ?2",
                )?
                .query_row(params![ctx.device.0, ctx.client_op_id.0], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .optional()?;
            if let Some((h, result, seq)) = prior {
                if h != hash {
                    return Err(err(
                        ErrorCode::ClientOpReused,
                        "client_op_id was used for a different write",
                    ));
                }
                let replayed = if let Some(res) = rehydrate_wave3_personal_replay(
                    tx,
                    &api2,
                    &cmd,
                    &result,
                )? {
                    res
                } else {
                    serde_json::from_str(&result)?
                };
                return Ok((
                    WriteAck {
                        seq,
                        result: replayed,
                    },
                    replay_effects(tx, &cmd)?,
                ));
            }
            let mut effects = Vec::new();
            let result = apply(tx, &api2, &ctx, &cmd, &mut effects)?;
            let seq: i64 =
                tx.query_row("SELECT COALESCE(MAX(seq), 0) FROM change_log", [], |r| {
                    r.get(0)
                })?;
            // Never store plaintext invite links (底线 2) or duplicate Wave 3 owner-personal
            // content into `client_ops.result_json`: Wave 3 writes store only an opaque entity ref
            // and re-hydrate from the canonical table on idempotent replay.
            let stored_json = if let Some(w3_ref) = redact_wave3_personal_result(&result) {
                serde_json::to_string(&w3_ref)?
            } else {
                let stored = match &result {
                    WriteResult::Invite { expires_at, .. } => WriteResult::InviteAlreadyIssued {
                        expires_at: *expires_at,
                    },
                    other => other.clone(),
                };
                serde_json::to_string(&stored)?
            };
            tx.prepare_cached(
                "INSERT INTO client_ops(device_id, client_op_id, request_hash, result_json, seq, ts)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                ctx.device.0,
                ctx.client_op_id.0,
                hash,
                stored_json,
                seq,
                tx.now()
            ])?;
            Ok((WriteAck { seq, result }, effects))
        })
        .await;
    match res {
        Ok((ack, effects)) => {
            run_effects(api, effects).await;
            if let WriteResult::OutlookCreated { ref outlook } = ack.result
                && let Some(mem) = api.memory()
            {
                crate::mcp::life::mirror_outlook_to_memory(mem, outlook).await;
            }
            api.hooks().after_commit(&committed_cmd);
            Reply::Written(ack)
        }
        Err(WErr::Api(e)) => Reply::Error(*e),
        Err(WErr::Store(e)) => Reply::Error(internal(e)),
    }
}

async fn run_effects(api: &Api, effects: Vec<Effect>) {
    for e in effects {
        match e {
            Effect::StopRun(run) => {
                if !api.nodes().stop_run(&run) {
                    // No node holds it (not delivered yet, or the node is gone): stop it here.
                    let r = run.clone();
                    let res = api
                        .store()
                        .write(move |tx| {
                            end_run(
                                tx,
                                &r,
                                &RunEnd {
                                    stop_reason: Some("owner_stop".into()),
                                    ..RunEnd::new(RunStatus::Stopped)
                                },
                            )
                        })
                        .await;
                    if let Err(e) = res {
                        tracing::warn!(run = %run, error = %e, "stopping run failed");
                    }
                }
            }
            Effect::Kick(device) => {
                if let Some(home) = api.opts().resolved_home_dir() {
                    remove_push_token_secret(&home, &device.0);
                }
                api.kick(&device);
            }
            Effect::Compact { lane, instructions } => {
                if !api.nodes().compact_lane(&lane, instructions) {
                    tracing::info!(lane = %lane.0, "compaction not sent: the session's node is gone");
                }
            }
            Effect::ReleaseLane(lane) => {
                let _ = api.nodes().release_lane(&lane);
            }
        }
    }
}

/// Effects a replayed command still owes: the first execution's may have been lost with the process.
fn replay_effects(tx: &WriteTx<'_>, cmd: &Command) -> Result<Vec<Effect>, WErr> {
    Ok(match cmd {
        Command::RunStop { lane } => active_run(tx, &lane.0)?
            .map(Effect::StopRun)
            .into_iter()
            .collect(),
        Command::TaskCancel { task } => {
            let lane: Option<String> = tx
                .prepare_cached("SELECT lane FROM tasks WHERE id = ?1 AND status = 'cancelled'")?
                .query_row([&task.0], |r| r.get(0))
                .optional()?;
            match lane {
                Some(l) => active_run(tx, &l)?
                    .map(Effect::StopRun)
                    .into_iter()
                    .collect(),
                None => Vec::new(),
            }
        }
        // Kicking again is harmless; a still-open link of a removed device is not.
        Command::DeviceRemove { device } => vec![Effect::Kick(device.clone())],
        _ => Vec::new(),
    })
}

fn lane_exists(tx: &WriteTx<'_>, lane: &LaneId) -> Result<(ThreadKind, bool), WErr> {
    views::lane_kind(tx, &lane.0)?
        .map(|(k, _, seat)| (k, seat))
        .ok_or_else(|| err(ErrorCode::NotFound, format!("no such thread {lane}")))
}

fn active_run(tx: &WriteTx<'_>, lane: &str) -> rusqlite::Result<Option<RunId>> {
    tx.prepare_cached("SELECT id FROM runs WHERE lane = ?1 AND status IN ('starting', 'running')")?
        .query_row([lane], |r| r.get::<_, String>(0))
        .optional()
        .map(|o| o.map(RunId))
}

/// `/`-separated, `.` and `..` folded, no trailing slash: enough to compare a project dir with a
/// thread's workdir as text (the directory lives on a node, not here).
fn norm_dir(p: &str) -> String {
    let p = p.trim().replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." if parts.last().is_some_and(|l| *l != "..") => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    let body = parts.join("/");
    if p.starts_with('/') {
        format!("/{body}")
    } else {
        body
    }
}

#[cfg(test)]
pub(crate) fn norm_dir_for_tests(p: &str) -> String {
    norm_dir(p)
}

/// The `branch` the project file sets on the `dirs` entry that is `workdir` (relative entries resolve
/// against the project root).
pub(crate) fn dir_default_branch(root: &str, config_json: &str, workdir: &str) -> Option<String> {
    let file: ut_protocol::api::project::ProjectFile = serde_json::from_str(config_json).ok()?;
    let want = norm_dir(workdir);
    file.dirs.iter().find_map(|d| {
        let b = d
            .branch
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())?;
        let path = d.path.trim();
        let abs = if path.starts_with('/') || path.contains(':') {
            path.to_owned()
        } else {
            format!("{root}/{path}")
        };
        (norm_dir(&abs) == want).then(|| b.to_owned())
    })
}

fn apply(
    tx: &WriteTx<'_>,
    api: &Api,
    ctx: &WriteCtx,
    cmd: &Command,
    effects: &mut Vec<Effect>,
) -> Result<WriteResult, WErr> {
    Ok(match cmd {
        Command::ThreadCreate {
            project,
            title,
            role,
            agent,
            workdir,
            branch,
            worktree,
        } => {
            let proj: Option<(Option<String>, String, String, Option<String>)> = match project {
                Some(p) => Some(
                    tx.prepare_cached(
                        "SELECT node_id, root_path, default_role, config_json FROM projects
                         WHERE id = ?1 AND archived_at IS NULL",
                    )?
                    .query_row([&p.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                    .optional()?
                    .ok_or_else(|| err(ErrorCode::NotFound, "no such project"))?,
                ),
                None => None,
            };
            let role = role
                .or_else(|| proj.as_ref().and_then(|p| wire_parse(&p.2)))
                .unwrap_or(ut_protocol::api::types::RoleName::Main);
            // A thread is a session; one-shot roles have no session, and hub-only roles never leave the hub.
            if hub_only(role) || role_mode(role) == RoleMode::OneShot {
                return Err(err(ErrorCode::Forbidden, "this role cannot hold a thread"));
            }
            let path = workdir
                .clone()
                .or_else(|| proj.as_ref().map(|p| p.1.clone()));
            // No branch asked for: the project's `dirs[].branch` for that directory, if it sets one.
            let branch = branch
                .as_deref()
                .map(str::trim)
                .filter(|b| !b.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    let (_, root, _, config) = proj.as_ref()?;
                    dir_default_branch(root, config.as_deref()?, path.as_deref()?)
                });
            let mut spec = LaneSpec::new(
                ids::new_thread_lane(),
                ThreadKind::General,
                if project.is_some() {
                    Domain::Work
                } else {
                    Domain::Personal
                },
                role,
            );
            spec.title = title.clone().map(|t| t.chars().take(200).collect());
            spec.project_id = project.clone();
            spec.workdir = path.map(|path| WorkdirView {
                node: proj
                    .as_ref()
                    .and_then(|p| p.0.clone())
                    .map(ut_protocol::api::types::DeviceId),
                path,
                branch: branch.as_deref().map(|b| b.chars().take(200).collect()),
                worktree: *worktree,
            });
            if spec.workdir.is_none() && (*worktree || branch.is_some()) {
                return Err(err(
                    ErrorCode::BadRequest,
                    "a branch or worktree needs a working directory (project or workdir)",
                ));
            }
            spec.created_by_device = Some(ctx.device.clone());
            ensure_lane(tx, &spec)?;
            if let Some(a) = agent {
                tx.prepare_cached("UPDATE lanes SET agent_override_json = ?2 WHERE id = ?1")?
                    .execute(params![spec.id.0, serde_json::to_string(a)?])?;
            }
            WriteResult::ThreadCreated { lane: spec.id }
        }
        Command::ThreadSend {
            lane,
            text,
            attachments,
            mode,
        } => {
            let (kind, seat_lane) = lane_exists(tx, lane)?;
            if kind == ThreadKind::Feishu {
                return Err(err(ErrorCode::Forbidden, "Feishu mirrors are read-only"));
            }
            if text.trim().is_empty() && attachments.is_empty() {
                return Err(err(ErrorCode::BadRequest, "empty message"));
            }
            // Checked here, not when the run starts: a missing blob would only fail on every retry.
            let blobs_dir = &api.opts().blobs_dir;
            if let Some(missing) = attachments.iter().find(|b| !blobs::stored(blobs_dir, b)) {
                return Err(err(
                    ErrorCode::BadRequest,
                    format!("attachment {missing} is not uploaded (BlobPut it first)"),
                ));
            }
            if seat_lane {
                let phase: Option<String> = tx
                    .prepare_cached("SELECT phase FROM seat WHERE role = 'main'")?
                    .query_row([], |r| r.get(0))
                    .optional()?;
                // blocked: the main conversation is read-only until the seat recovers (S12).
                if phase.and_then(|p| wire_parse::<SeatPhase>(&p)) == Some(SeatPhase::Blocked) {
                    return Err(err(
                        ErrorCode::Unavailable,
                        "the main agent seat is blocked; queued messages are kept",
                    ));
                }
            }
            let send_mode = mode.unwrap_or(SendMode::Auto);
            let posted = post_in_tx(
                tx,
                &LaneEvent {
                    lane: lane.clone(),
                    kind: InputKind::User,
                    source: "console".into(),
                    source_msg_id: format!("{}:{}", ctx.device.0, ctx.client_op_id.0),
                    origin: Origin {
                        kind: OriginKind::Owner,
                        label: format!("owner@{}", ctx.surface),
                    },
                    device: Some(ctx.device.clone()),
                    payload: InputPayload {
                        text: text.clone(),
                        attachments: attachments.clone(),
                        queue_only: send_mode == SendMode::Queue,
                        ..InputPayload::default()
                    },
                    not_before: None,
                },
            )?;
            if send_mode == SendMode::StopAndRun {
                if let Ok(input_num) = posted.input.0.parse::<i64>() {
                    let min_key: i64 = tx.query_row(
                        "SELECT COALESCE(MIN(COALESCE(sort_key, id)), 1) FROM inputs
                         WHERE lane = ?1 AND status = 'received' AND rewound_at IS NULL",
                        [&lane.0],
                        |r| r.get(0),
                    )?;
                    tx.prepare_cached("UPDATE inputs SET sort_key = ?2 WHERE id = ?1")?
                        .execute(params![input_num, min_key.saturating_sub(1)])?;
                }
                if let Some(run) = active_run(tx, &lane.0)? {
                    effects.push(Effect::StopRun(run));
                }
            }
            if send_mode != SendMode::Queue {
                tx.prepare_cached("UPDATE lanes SET queue_paused = 0 WHERE id = ?1 AND queue_paused != 0")?
                    .execute([&lane.0])?;
            }
            tx.prepare_cached("UPDATE lanes SET last_item_at = ?2 WHERE id = ?1")?
                .execute(params![lane.0, tx.now()])?;
            tx.prepare_cached("UPDATE lanes SET archived = 0 WHERE id = ?1 AND archived != 0")?
                .execute([&lane.0])?;
            // Whether it rides on the running turn is the node's answer; it shows up on the input.
            WriteResult::InputQueued {
                input: posted.input,
                interjected: false,
            }
        }
        Command::ThreadUpdate {
            lane,
            title,
            pinned,
            archived,
        } => {
            let (kind, _) = lane_exists(tx, lane)?;
            if *archived == Some(true) {
                match kind {
                    ThreadKind::Main => {
                        return Err(err(ErrorCode::Forbidden, "主对话不能归档"));
                    }
                    ThreadKind::Feishu => {
                        return Err(err(ErrorCode::Forbidden, "飞书镜像线程不能归档"));
                    }
                    _ => {}
                }
                if active_run(tx, &lane.0)?.is_some() {
                    return Err(err(ErrorCode::Conflict, "这一轮还在跑，结束后再归档"));
                }
            }
            tx.prepare_cached(
                "UPDATE lanes SET title = COALESCE(?2, title), pinned = COALESCE(?3, pinned),
                                  archived = COALESCE(?4, archived)
                 WHERE id = ?1",
            )?
            .execute(params![
                lane.0,
                title
                    .as_ref()
                    .map(|t| t.chars().take(200).collect::<String>()),
                pinned,
                archived
            ])?;
            WriteResult::Done
        }
        Command::ThreadSetAgent { lane, agent } => {
            lane_exists(tx, lane)?;
            tx.prepare_cached("UPDATE lanes SET agent_override_json = ?2 WHERE id = ?1")?
                .execute(params![
                    lane.0,
                    agent.as_ref().map(serde_json::to_string).transpose()?
                ])?;
            WriteResult::Done
        }
        Command::ThreadCompact { lane, instructions } => {
            let (kind, _) = lane_exists(tx, lane)?;
            if kind == ThreadKind::Feishu {
                return Err(err(
                    ErrorCode::Forbidden,
                    "Feishu mirrors have no agent session",
                ));
            }
            if active_run(tx, &lane.0)?.is_some() {
                return Err(err(ErrorCode::Conflict, "这一轮还在跑，结束后再压缩"));
            }
            match api.nodes().lane_session_busy(lane) {
                None => {
                    return Err(err(
                        ErrorCode::Unavailable,
                        "当前线程没有活跃会话，无法压缩",
                    ));
                }
                Some(true) => {
                    return Err(err(ErrorCode::Conflict, "这一轮还在跑，结束后再压缩"));
                }
                Some(false) => {}
            }
            effects.push(Effect::Compact {
                lane: lane.clone(),
                instructions: instructions
                    .as_deref()
                    .map(str::trim)
                    .filter(|i| !i.is_empty())
                    .map(|i| i.chars().take(COMPACT_INSTRUCTIONS_MAX_CHARS).collect()),
            });
            WriteResult::Done
        }
        Command::ThreadHandoff { lane, title } => {
            let new_lane = handoff_in_tx(tx, ctx, lane, title.as_deref())?;
            WriteResult::ThreadCreated { lane: new_lane }
        }
        Command::RunStop { lane } => {
            lane_exists(tx, lane)?;
            let run = active_run(tx, &lane.0)?
                .ok_or_else(|| WErr::Api(Box::new(conflict("nothing is running", None))))?;
            // Pause any pending follow-up queue on manual stop so queued prompts never fire unexpectedly.
            let has_queued: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM inputs
                 WHERE lane = ?1 AND status = 'received' AND rewound_at IS NULL
                   AND CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.passive') END IS NOT 1)",
                [&lane.0],
                |r| r.get(0),
            )?;
            if has_queued {
                set_queue_paused_in_tx(tx, lane, true)?;
            }
            effects.push(Effect::StopRun(run));
            WriteResult::Done
        }
        Command::RunResume { lane } => {
            lane_exists(tx, lane)?;
            if resume_interrupted_in_tx(tx, lane)? == 0 {
                return Err(WErr::Api(Box::new(conflict(
                    "nothing was interrupted",
                    None,
                ))));
            }
            tx.emit(EntityKind::Thread, &lane.0, ChangeOp::Upsert)?;
            WriteResult::Done
        }
        Command::InputWithdraw { input } => {
            if !withdraw_in_tx(tx, input)? {
                let latest =
                    views::input(tx, &input.0)?.map(ut_protocol::api::views::EntityView::Input);
                return Err(WErr::Api(Box::new(conflict(
                    "already taken by a run",
                    latest,
                ))));
            }
            WriteResult::Done
        }
        Command::InputEdit { input, text } => {
            if text.trim().is_empty() {
                return Err(err(ErrorCode::BadRequest, "empty message"));
            }
            if !edit_input_in_tx(tx, input, text)? {
                let latest =
                    views::input(tx, &input.0)?.map(ut_protocol::api::views::EntityView::Input);
                return Err(WErr::Api(Box::new(conflict(
                    "already taken by a run",
                    latest,
                ))));
            }
            WriteResult::Done
        }
        Command::InputReorder { lane, input, delta } => {
            lane_exists(tx, lane)?;
            if !reorder_input_in_tx(tx, lane, input, *delta)? {
                return Err(WErr::Api(Box::new(conflict(
                    "input is no longer queued on this lane",
                    None,
                ))));
            }
            WriteResult::Done
        }
        Command::InputPromote { input, mode } => {
            let Some((_, stop_run)) = promote_input_in_tx(tx, input, *mode)? else {
                let latest =
                    views::input(tx, &input.0)?.map(ut_protocol::api::views::EntityView::Input);
                return Err(WErr::Api(Box::new(conflict(
                    "already taken by a run",
                    latest,
                ))));
            };
            if let Some(run) = stop_run {
                effects.push(Effect::StopRun(run));
            }
            WriteResult::Done
        }
        Command::LaneQueueSetPaused { lane, paused } => {
            lane_exists(tx, lane)?;
            set_queue_paused_in_tx(tx, lane, *paused)?;
            WriteResult::Done
        }
        Command::ThreadFork {
            lane,
            run,
            title,
            worktree,
        } => {
            let new_lane = fork_in_tx(tx, ctx, lane, run.as_ref(), title.as_deref(), *worktree)?;
            WriteResult::ThreadCreated { lane: new_lane }
        }
        Command::ThreadRewind { .. } => {
            return Err(err(ErrorCode::BadRequest, "unexpected"));
        }
        Command::ThreadRelease { lane } => {
            lane_exists(tx, lane)?;
            if active_run(tx, &lane.0)?.is_some() {
                return Err(WErr::Api(Box::new(conflict(
                    "这一轮还在跑，请先停止后再释放进程",
                    None,
                ))));
            }
            effects.push(Effect::ReleaseLane(lane.clone()));
            WriteResult::Done
        }
        Command::ThreadAttachSession {
            project,
            title,
            agent,
            session_ref,
            workdir,
            node,
        } => {
            let trimmed_ref = session_ref.trim();
            if trimmed_ref.is_empty()
                || trimmed_ref.len() > 256
                || trimmed_ref.chars().any(char::is_control)
            {
                return Err(err(ErrorCode::BadRequest, "invalid session_ref"));
            }
            let proj: Option<(Option<String>, String, String)> = match project {
                Some(p) => Some(
                    tx.prepare_cached(
                        "SELECT node_id, root_path, default_role FROM projects
                         WHERE id = ?1 AND archived_at IS NULL",
                    )?
                    .query_row([&p.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .optional()?
                    .ok_or_else(|| err(ErrorCode::NotFound, "no such project"))?,
                ),
                None => None,
            };
            let role = proj
                .as_ref()
                .and_then(|p| wire_parse(&p.2))
                .unwrap_or(RoleName::Main);
            let resolved_path = workdir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| proj.as_ref().map(|p| p.1.clone()));
            let target_node = node
                .as_ref()
                .map(|n| n.0.clone())
                .or_else(|| proj.as_ref().and_then(|p| p.0.clone()))
                .or_else(|| {
                    tx.prepare_cached(
                        "SELECT holder_node FROM seat WHERE role = 'main' AND holder_node IS NOT NULL",
                    )
                    .ok()?
                    .query_row([], |r| r.get::<_, String>(0))
                    .optional()
                    .ok()
                    .flatten()
                })
                .or_else(|| {
                    tx.prepare_cached(
                        "SELECT id FROM devices WHERE role = 'node' AND revoked_at IS NULL
                         ORDER BY last_seen DESC LIMIT 1",
                    )
                    .ok()?
                    .query_row([], |r| r.get::<_, String>(0))
                    .optional()
                    .ok()
                    .flatten()
                })
                .unwrap_or_else(|| "local".to_owned());

            let mut spec = LaneSpec::new(
                ids::new_thread_lane(),
                ThreadKind::General,
                if project.is_some() {
                    Domain::Work
                } else {
                    Domain::Personal
                },
                role,
            );
            spec.title = title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(|t| t.chars().take(200).collect())
                .or_else(|| Some(format!("外部会话 · {}", agent.agent.0)));
            spec.project_id = project.clone();
            spec.workdir = resolved_path.clone().map(|path| WorkdirView {
                node: Some(ut_protocol::api::types::DeviceId(target_node.clone())),
                path,
                branch: None,
                worktree: false,
            });
            spec.created_by_device = Some(ctx.device.clone());
            ensure_lane(tx, &spec)?;
            let agent_json = serde_json::to_string(agent)?;
            tx.prepare_cached("UPDATE lanes SET agent_override_json = ?2 WHERE id = ?1")?
                .execute(params![spec.id.0, &agent_json])?;
            let now = tx.now();
            // Seed attempt = 1 so `open_session` starts at attempt 2 and `launch::resume_ref`
            // (which checks `attempt < current AND attempt > rewound_max`) immediately resumes it.
            tx.prepare_cached(
                "INSERT INTO lane_sessions
                    (lane, attempt, node_id, agent_json, slot, session_ref, resolved_cwd, opened_at, closed_at, close_reason)
                 VALUES (?1, 1, ?2, ?3, 'primary', ?4, ?5, ?6, ?6, 'attached')",
            )?
            .execute(params![
                spec.id.0,
                target_node,
                agent_json,
                trimmed_ref,
                resolved_path,
                now,
            ])?;
            let notice = format!(
                "已导入外部 {} 会话（{}）；发送下一条消息即可直接续接。",
                agent.agent.0, trimmed_ref
            );
            tx.prepare_cached(
                "INSERT INTO run_items(lane, run_id, node_item, kind, status, ts, ended_at, text)
                 VALUES (?1, NULL, 'attach', 'notice', 'done', ?2, ?2, ?3)",
            )?
            .execute(params![spec.id.0, now, notice])?;
            tx.prepare_cached("UPDATE lanes SET last_item_at = ?2 WHERE id = ?1")?
                .execute(params![spec.id.0, now])?;
            WriteResult::ThreadCreated { lane: spec.id }
        }
        Command::TaskCancel { task } => {
            let lane: Option<String> = tx
                .prepare_cached("SELECT lane FROM tasks WHERE id = ?1")?
                .query_row([&task.0], |r| r.get(0))
                .optional()?;
            let lane = lane.ok_or_else(|| err(ErrorCode::NotFound, "no such task"))?;
            let n = tx
                .prepare_cached(
                    "UPDATE tasks SET status = 'cancelled', ended_at = ?2
                     WHERE id = ?1 AND status IN ('queued', 'running', 'waiting', 'waiting_node', 'needs_you')",
                )?
                .execute(params![task.0, tx.now()])?;
            if n == 0 {
                return Err(WErr::Api(Box::new(conflict(
                    "task already ended",
                    views::task(tx, &task.0, &api.roles().current())?
                        .map(ut_protocol::api::views::EntityView::Task),
                ))));
            }
            tx.prepare_cached(
                "UPDATE inputs SET status = 'dropped' WHERE lane = ?1 AND status = 'received'",
            )?
            .execute([&lane])?;
            if let Some(run) = active_run(tx, &lane)? {
                effects.push(Effect::StopRun(run));
            }
            WriteResult::Done
        }
        Command::DeviceRename { device, name } => {
            let name: String = name.trim().chars().take(64).collect();
            if name.is_empty() {
                return Err(err(ErrorCode::BadRequest, "empty name"));
            }
            let role: Option<String> = tx
                .prepare_cached("SELECT role FROM devices WHERE id = ?1 AND removed_at IS NULL")?
                .query_row([&device.0], |r| r.get(0))
                .optional()?;
            let role = role.ok_or_else(|| err(ErrorCode::NotFound, "no such device"))?;
            tx.prepare_cached("UPDATE devices SET name = ?2 WHERE id = ?1")?
                .execute(params![device.0, name])?;
            audit_in_tx(tx, device, "renamed", &ctx.device.0, None)?;
            emit_device(tx, device, wire_parse(&role).unwrap_or(DeviceRole::Client))?;
            WriteResult::Done
        }
        Command::DeviceRemove { device } => {
            let role: Option<String> = tx
                .prepare_cached("SELECT role FROM devices WHERE id = ?1 AND removed_at IS NULL")?
                .query_row([&device.0], |r| r.get(0))
                .optional()?;
            let role: DeviceRole = role
                .and_then(|r| wire_parse(&r))
                .ok_or_else(|| err(ErrorCode::NotFound, "no such device"))?;
            tx.prepare_cached(
                "UPDATE devices SET removed_at = ?2, removed_by = ?3, push_token_ref = NULL WHERE id = ?1",
            )?
            .execute(params![device.0, tx.now(), ctx.device.0])?;
            audit_in_tx(tx, device, "removed", &ctx.device.0, None)?;
            // Takes effect now: queued inputs from it are void, its bridge tokens die, its runs stop.
            tx.prepare_cached(
                "UPDATE inputs SET status = 'dropped' WHERE device_id = ?1 AND status = 'received'",
            )?
            .execute([&device.0])?;
            tx.prepare_cached(
                "UPDATE bridge_tokens SET revoked_at = ?2, revoke_reason = 'device_removed'
                 WHERE node_id = ?1 AND revoked_at IS NULL",
            )?
            .execute(params![device.0, tx.now()])?;
            let runs: Vec<String> = tx
                .prepare_cached(
                    "SELECT DISTINCT r.id FROM runs r
                     WHERE r.status IN ('starting', 'running')
                       AND (r.node_id = ?1 OR EXISTS (SELECT 1 FROM inputs i WHERE i.run_id = r.id
                                                                         AND i.device_id = ?1))",
                )?
                .query_map([&device.0], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            for run in runs {
                let run = RunId(run);
                end_run(
                    tx,
                    &run,
                    &RunEnd {
                        stop_reason: Some("device_removed".into()),
                        ..RunEnd::new(RunStatus::Stopped)
                    },
                )?;
                effects.push(Effect::StopRun(run));
            }
            tx.emit(EntityKind::Device, &device.0, ChangeOp::Delete)?;
            if role == DeviceRole::Node {
                tx.emit(EntityKind::Node, &device.0, ChangeOp::Delete)?;
            }
            effects.push(Effect::Kick(device.clone()));
            WriteResult::Done
        }
        Command::PairInvite { role } => {
            let Some(url) = api.invite_url() else {
                return Err(err(
                    ErrorCode::Unavailable,
                    "no relay, Tailscale, or loopback address configured for pairing links",
                ));
            };
            let (secret, expires_at) = create_invite(tx, *role, &ctx.device)?;
            let link = invite_link(api.keys().hub_id(), &url, &api.keys().public_b64(), &secret);
            WriteResult::Invite { link, expires_at }
        }
        Command::NodeSettings {
            device,
            max_parallel,
            seat_rank,
        } => {
            let n = tx
                .prepare_cached(
                    "UPDATE devices SET max_parallel = ?2, seat_rank = ?3
                     WHERE id = ?1 AND role = 'node' AND removed_at IS NULL",
                )?
                .execute(params![device.0, max_parallel, seat_rank])?;
            if n == 0 {
                return Err(err(ErrorCode::NotFound, "no such node"));
            }
            emit_device(tx, device, DeviceRole::Node)?;
            WriteResult::Done
        }
        Command::WaterLevelSet { rest } => {
            let tz = api.timezone();
            let view = crate::soul::set_water_level_in_tx(tx, *rest, &tz)?;
            WriteResult::WaterLevelUpdated(view)
        }
        Command::WaitingSnooze { approval, preset } => {
            let tz = api.timezone();
            let until_ms = crate::soul::snooze_approval_in_tx(tx, &approval.0, *preset, &tz)
                .map_err(|msg| err(ErrorCode::BadRequest, msg))?;
            WriteResult::WaitingSnoozed {
                approval: approval.clone(),
                until_ms,
            }
        }
        Command::RuleDecision {
            id,
            decision: ut_protocol::api::views::RuleDecision::Reject,
        } => {
            if tx.execute("UPDATE rule_candidates SET status='rejected',decided_at=?2 WHERE id=?1 AND status='pending'",params![id,tx.now()])? != 1 {
                return Err(err(ErrorCode::Conflict,"这条候选已处理或过期"));
            }
            WriteResult::Done
        }
        Command::RuleDecision { .. } => return Err(err(ErrorCode::BadRequest, "unexpected")),
        Command::LearnedVeto { id, reason } => {
            let found = crate::soul::veto_learned_item_in_tx(tx, id, reason.clone())?;
            if !found {
                return Err(err(ErrorCode::NotFound, "找不到该条已学习记录"));
            }
            WriteResult::LearnedVetoed { id: id.clone() }
        }
        Command::ReadingCastLiuyao {
            question,
            method,
            numbers,
            coins,
            matter_id,
        } => {
            let tz = api.timezone();
            let (reading, cast) = crate::life::cast_liuyao_and_record_in_tx(
                tx,
                question,
                method,
                numbers.as_deref(),
                coins.as_deref(),
                matter_id.as_deref(),
                &tz,
            )
            .map_err(|msg| err(ErrorCode::BadRequest, msg))?;
            WriteResult::ReadingCreated {
                reading: Box::new(reading),
                cast: Box::new(cast),
            }
        }
        Command::ReadingRevisit {
            id,
            feeling,
            owner_words,
        } => {
            let view = crate::life::revisit_reading_in_tx(tx, id, *feeling, owner_words)
                .map_err(|msg| err(ErrorCode::BadRequest, msg))?;
            WriteResult::ReadingRevisited {
                reading: Box::new(view),
            }
        }
        Command::CrosscheckCreate {
            kind,
            question,
            sources,
            agreements,
            divergences,
            blind_spots,
            suggestion,
        } => {
            let view = crate::life::create_crosscheck_in_tx(
                tx,
                kind,
                question,
                sources,
                agreements,
                divergences,
                blind_spots,
                suggestion,
            )
            .map_err(|msg| err(ErrorCode::BadRequest, msg))?;
            WriteResult::CrosscheckCreated {
                crosscheck: Box::new(view),
            }
        }
        Command::CrosscheckRevisit {
            id,
            feeling,
            owner_words,
        } => {
            let view = crate::life::revisit_crosscheck_in_tx(tx, id, *feeling, owner_words)
                .map_err(|msg| err(ErrorCode::BadRequest, msg))?;
            WriteResult::CrosscheckRevisited {
                crosscheck: Box::new(view),
            }
        }
        Command::OutlookCreate {
            horizon,
            period,
            intention_words,
            items,
            reading_ids,
        } => {
            let view = crate::life::create_outlook_in_tx(
                tx,
                *horizon,
                period,
                intention_words,
                items,
                reading_ids,
            )
            .map_err(|msg| err(ErrorCode::BadRequest, msg))?;
            WriteResult::OutlookCreated {
                outlook: Box::new(view),
            }
        }
        Command::OutlookRevisit {
            id,
            item_index,
            feeling,
            owner_words,
        } => {
            let view =
                crate::life::revisit_outlook_in_tx(tx, id, *item_index, *feeling, owner_words)
                    .map_err(|msg| err(ErrorCode::BadRequest, msg))?;
            WriteResult::OutlookRevisited {
                outlook: Box::new(view),
            }
        }
        Command::PersonalReviewSubmit {
            id,
            kind,
            period,
            draft_facts,
            owner_reflection,
            status,
        } => {
            let view = crate::life::submit_personal_review_in_tx(
                tx,
                id.as_deref(),
                *kind,
                period,
                draft_facts.as_deref(),
                owner_reflection.as_deref(),
                *status,
            )
            .map_err(|msg| err(ErrorCode::BadRequest, msg))?;
            WriteResult::PersonalReviewSaved {
                review: Box::new(view),
            }
        }
        Command::SelfItemSave {
            id,
            kind,
            polarity,
            title,
            detail,
            status,
            owner_words,
        } => {
            let view = crate::life::save_self_item_in_tx(
                tx,
                id.as_deref(),
                *kind,
                *polarity,
                title,
                detail,
                *status,
                owner_words.as_deref(),
            )
            .map_err(|msg| err(ErrorCode::BadRequest, msg))?;
            WriteResult::SelfItemSaved {
                item: Box::new(view),
            }
        }
        Command::NoticingRecord {
            self_item_id,
            first_by_owner,
            prompted,
            has_new_facts,
            owner_words,
            ref_note,
        } => {
            let agent_home = api
                .opts()
                .resolved_home_dir()
                .map(|h| h.join("agent-home"));
            let thresholds = crate::life::load_measure_thresholds(agent_home.as_deref());
            let (noticing, item_status) = crate::life::record_noticing_in_tx(
                tx,
                self_item_id,
                *first_by_owner,
                *prompted,
                *has_new_facts,
                owner_words.as_deref(),
                ref_note.as_deref(),
                thresholds,
            )
            .map_err(|msg| err(ErrorCode::BadRequest, msg))?;
            WriteResult::NoticingRecorded {
                noticing: Box::new(noticing),
                item_status,
            }
        }
        Command::LifeNoteAdd {
            text,
            domain,
            surface,
            matter_id,
        } => {
            let view = crate::life::add_life_note_in_tx(
                tx,
                text,
                domain.unwrap_or(ut_protocol::api::views::LearningDomainView::Personal),
                surface.as_deref(),
                matter_id.as_deref(),
            )
            .map_err(|msg| err(ErrorCode::BadRequest, msg))?;
            WriteResult::LifeNoteAdded {
                note: Box::new(view),
            }
        }
        Command::BodyEntryAdd {
            date,
            kind,
            summary,
            sleep_minutes,
            energy_level,
            steps,
            note,
        } => {
            let tz = api.timezone();
            let view = crate::life::add_body_entry_in_tx(
                tx,
                date.as_deref(),
                *kind,
                summary,
                *sleep_minutes,
                *energy_level,
                *steps,
                note.as_deref(),
                &tz,
            )
            .map_err(|msg| err(ErrorCode::BadRequest, msg))?;
            WriteResult::BodyEntryAdded {
                entry: Box::new(view),
            }
        }
        Command::BlobPut { .. }
        | Command::OutboxAiRevise { .. }
        | Command::SourcesSync { .. }
        | Command::OwnerSelfProfileSave { .. }
        | Command::HubSettingsUpdate { .. }
        | Command::JobToggle { .. }
        | Command::JobRunNow { .. }
        | Command::RoleBindingUpdate { .. }
        | Command::PresenceHeartbeat { .. }
        | Command::DevicePushTokenSet { .. }
        | Command::DreamRollback { .. }
        | Command::MemoryForget { .. } => {
            return Err(err(ErrorCode::BadRequest, "unexpected"));
        }
        // Approvals and outbox, projects and actions: owned by their packages (CommandHooks).
        other => match api.hooks().write_in_tx(tx, ctx, other) {
            Some(r) => r?,
            None => match other {
                Command::BotOutboundRuleAdd { channel, target } => {
                    crate::outbox::bot_allow::add_by_target_in_tx(tx, *channel, target, None)
                        .map_err(crate::outbox::hooks::to_api)?;
                    let rules = crate::outbox::bot_allow::list_rules(tx)?;
                    WriteResult::BotOutboundRules(ut_protocol::api::views::BotOutboundRulesReply {
                        rules,
                    })
                }
                Command::BotOutboundRuleToggle { rule_id, enabled } => {
                    let found = crate::outbox::bot_allow::set_enabled_in_tx(tx, rule_id, *enabled)
                        .map_err(crate::outbox::hooks::to_api)?;
                    if found.is_none() {
                        return Err(err(ErrorCode::NotFound, format!("rule {rule_id} not found")));
                    }
                    let rules = crate::outbox::bot_allow::list_rules(tx)?;
                    WriteResult::BotOutboundRules(ut_protocol::api::views::BotOutboundRulesReply {
                        rules,
                    })
                }
                Command::BotOutboundRuleDelete { rule_id } => {
                    let deleted = crate::outbox::bot_allow::delete_in_tx(tx, rule_id)
                        .map_err(crate::outbox::hooks::to_api)?;
                    if !deleted {
                        return Err(err(ErrorCode::NotFound, format!("rule {rule_id} not found")));
                    }
                    let rules = crate::outbox::bot_allow::list_rules(tx)?;
                    WriteResult::BotOutboundRules(ut_protocol::api::views::BotOutboundRulesReply {
                        rules,
                    })
                }
                _ => {
                    return Err(err(
                        ErrorCode::Unavailable,
                        format!("{} is not available on this hub yet", command_name(other)),
                    ));
                }
            },
        },
    })
}

type HandoffSource = (
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
);

/// S21 handoff: a sibling thread (same project, role, agent choice, workdir) whose first item is a
/// code-assembled summary of the source thread, and which inherits the source's progress record so the
/// first run's resume context carries the goal on.
fn handoff_in_tx(
    tx: &WriteTx<'_>,
    ctx: &WriteCtx,
    lane: &LaneId,
    title: Option<&str>,
) -> Result<LaneId, WErr> {
    fork_or_handoff_in_tx(tx, ctx, lane, None, title, false, false)
}

fn fork_in_tx(
    tx: &WriteTx<'_>,
    ctx: &WriteCtx,
    lane: &LaneId,
    run: Option<&RunId>,
    title: Option<&str>,
    worktree: bool,
) -> Result<LaneId, WErr> {
    fork_or_handoff_in_tx(tx, ctx, lane, run, title, worktree, true)
}

fn fork_or_handoff_in_tx(
    tx: &WriteTx<'_>,
    ctx: &WriteCtx,
    lane: &LaneId,
    run: Option<&RunId>,
    title: Option<&str>,
    force_worktree: bool,
    is_fork: bool,
) -> Result<LaneId, WErr> {
    let src: Option<HandoffSource> = tx
        .prepare_cached(
            "SELECT kind, domain, title, project_id, role, agent_override_json, workdir_json
             FROM lanes WHERE id = ?1",
        )?
        .query_row([&lane.0], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .optional()?;
    let (kind, domain, old_title, project_id, role, agent_json, workdir_json) =
        src.ok_or_else(|| err(ErrorCode::NotFound, format!("no such thread {lane}")))?;
    let kind: ThreadKind = wire_parse(&kind).unwrap_or(ThreadKind::General);
    if kind == ThreadKind::Feishu {
        return Err(err(
            ErrorCode::Forbidden,
            "Feishu mirrors cannot be handed off",
        ));
    }
    let role: RoleName = wire_parse(&role).unwrap_or(RoleName::Main);
    if hub_only(role) || role_mode(role) == RoleMode::OneShot {
        return Err(err(ErrorCode::Forbidden, "this role cannot hold a thread"));
    }
    let mut workdir: Option<WorkdirView> = workdir_json.and_then(|w| serde_json::from_str(&w).ok());
    let mut run_cutoff_ts: Option<i64> = None;
    let mut fork_commit: Option<String> = None;
    if let Some(rid) = run {
        let row: Option<(i64, Option<i64>, Option<String>)> = tx
            .prepare_cached(
                "SELECT started_at, ended_at, snapshot_commit FROM runs WHERE id = ?1 AND lane = ?2",
            )?
            .query_row(params![rid.0, lane.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        let Some((started_at, ended_at, snap_commit)) = row else {
            return Err(err(ErrorCode::NotFound, format!("no such run {rid} on {lane}")));
        };
        run_cutoff_ts = Some(ended_at.unwrap_or(started_at));
        fork_commit = snap_commit;
    }
    if force_worktree {
        let Some(wd) = workdir.as_mut() else {
            return Err(err(
                ErrorCode::BadRequest,
                "开启独立 worktree 分叉需要工作目录",
            ));
        };
        wd.worktree = true;
        if let Some(commit) = fork_commit.clone() {
            wd.branch = Some(commit);
        }
    }
    let base_title = old_title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| "线程".into());
    let suffix = if is_fork { "分叉" } else { "交接" };
    let new_title: String = title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{base_title} · {suffix}"))
        .chars()
        .take(200)
        .collect();

    let summary = handoff_summary_upto(
        tx,
        &lane.0,
        &base_title,
        workdir.as_ref(),
        run_cutoff_ts,
        is_fork,
    )?;

    // Main / task / action lanes hand off into an ordinary thread: the seat and task machinery stay
    // with the source.
    let mut spec = LaneSpec::new(
        ids::new_thread_lane(),
        ThreadKind::General,
        wire_parse(&domain).unwrap_or(Domain::Work),
        role,
    );
    spec.title = Some(new_title);
    spec.project_id = project_id.map(ProjectId);
    spec.workdir = workdir;
    spec.created_by_device = Some(ctx.device.clone());
    ensure_lane(tx, &spec)?;
    if let Some(a) = agent_json {
        tx.prepare_cached("UPDATE lanes SET agent_override_json = ?2 WHERE id = ?1")?
            .execute(params![spec.id.0, a])?;
    }
    let now = tx.now();
    tx.prepare_cached(
        "INSERT INTO progress(lane, version, goal, done, next, constraints, run_id, updated_at)
         SELECT ?2, 1, goal, done, next, constraints, NULL, ?3 FROM progress
         WHERE lane = ?1 ORDER BY version DESC LIMIT 1",
    )?
    .execute(params![lane.0, spec.id.0, now])?;
    tx.prepare_cached(
        "INSERT INTO run_items(lane, run_id, node_item, kind, status, ts, ended_at, text)
         VALUES (?1, NULL, ?2, 'assistant', 'done', ?3, ?3, ?4)",
    )?
    .execute(params![
        spec.id.0,
        if is_fork { "fork" } else { "handoff" },
        now,
        summary
    ])?;
    tx.prepare_cached("UPDATE lanes SET last_item_at = ?2 WHERE id = ?1")?
        .execute(params![spec.id.0, now])?;
    Ok(spec.id)
}

async fn write_thread_rewind(
    api: &Api,
    ctx: &WriteCtx,
    cmd: &Command,
    lane: &LaneId,
    run: &RunId,
    restore_files: bool,
) -> Reply {
    let hash = request_hash(cmd);
    let hash_check = hash.clone();
    let device_id = ctx.device.0.clone();
    let op_id = ctx.client_op_id.0.clone();
    let lane_id = lane.0.clone();
    let run_id = run.0.clone();

    type RewindLookup = (
        Option<WriteAck>,
        Option<(i64, i64, Option<i64>, Option<String>, Option<String>, Option<WorkdirView>)>,
    );
    let precheck = api
        .store()
        .read(move |c| -> Result<RewindLookup, WErr> {
            if !super::devices::is_active(c, &device_id)? {
                return Err(removed());
            }
            let prior: Option<(String, String, i64)> = c
                .prepare_cached(
                    "SELECT request_hash, result_json, seq FROM client_ops
                     WHERE device_id = ?1 AND client_op_id = ?2",
                )?
                .query_row(params![device_id, op_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .optional()?;
            if let Some((h, result, seq)) = prior {
                if h != hash_check {
                    return Err(err(
                        ErrorCode::ClientOpReused,
                        "client_op_id was used for a different write",
                    ));
                }
                let parsed: WriteResult = serde_json::from_str(&result)?;
                return Ok((Some(WriteAck { seq, result: parsed }), None));
            }
            let lane_row: Option<(String, Option<String>)> = c
                .prepare_cached("SELECT kind, workdir_json FROM lanes WHERE id = ?1")?
                .query_row([&lane_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let Some((kind_str, workdir_json)) = lane_row else {
                return Err(err(ErrorCode::NotFound, format!("no such thread {lane_id}")));
            };
            if wire_parse::<ThreadKind>(&kind_str) == Some(ThreadKind::Feishu) {
                return Err(err(ErrorCode::Forbidden, "Feishu mirrors cannot be rewound"));
            }
            let active: Option<String> = c
                .prepare_cached(
                    "SELECT id FROM runs WHERE lane = ?1 AND status IN ('starting', 'running') LIMIT 1",
                )?
                .query_row([&lane_id], |r| r.get(0))
                .optional()?;
            if active.is_some() {
                return Err(WErr::Api(Box::new(conflict(
                    "这一轮还在跑，请先停止后再回退",
                    None,
                ))));
            }
            type TargetRunRow = (i64, i64, Option<i64>, Option<String>, Option<String>);
            let run_row: Option<TargetRunRow> = c
                .prepare_cached(
                    "SELECT rowid, started_at, ended_at, snapshot_ref, node_id
                     FROM runs WHERE id = ?1 AND lane = ?2",
                )?
                .query_row(params![run_id, lane_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })
                .optional()?;
            let Some((target_rowid, started_at, ended_at, snapshot_ref, node_id)) = run_row else {
                return Err(err(ErrorCode::NotFound, format!("no such run {run_id}")));
            };
            let workdir: Option<WorkdirView> =
                workdir_json.and_then(|raw| serde_json::from_str(&raw).ok());
            Ok((
                None,
                Some((
                    target_rowid,
                    started_at,
                    ended_at,
                    snapshot_ref,
                    node_id,
                    workdir,
                )),
            ))
        })
        .await;

    let (target_rowid, started_at, ended_at, snapshot_ref, run_node, workdir) = match precheck {
        Ok((Some(ack), _)) => return Reply::Written(ack),
        Ok((None, Some(meta))) => meta,
        Ok((None, None)) => return Reply::Error(api_error(ErrorCode::Internal, "missing rewind meta")),
        Err(WErr::Api(e)) => return Reply::Error(*e),
        Err(WErr::Store(e)) => return Reply::Error(internal(e)),
    };

    // Always release any live session first so subsequent turns start fresh from the rewound point.
    let _ = api.nodes().release_lane(lane);

    let backup_ref = if restore_files {
        let Some(snap_ref) = snapshot_ref.filter(|s| !s.trim().is_empty()) else {
            return Reply::Error(api_error(
                ErrorCode::BadRequest,
                "该轮次没有关联的文件快照，仅可回退对话时间线",
            ));
        };
        let Some(wd) = workdir.filter(|w| !w.path.trim().is_empty()) else {
            return Reply::Error(api_error(
                ErrorCode::BadRequest,
                "当前线程没有关联工作目录，无法还原文件快照",
            ));
        };
        let target_node = wd.node.or_else(|| run_node.map(ut_protocol::api::types::DeviceId));
        match api
            .nodes()
            .restore_snapshot(
                target_node,
                wd.path,
                lane.clone(),
                snap_ref,
                Duration::from_secs(15),
            )
            .await
        {
            Ok(backup) => backup,
            Err(msg) => {
                return Reply::Error(api_error(
                    ErrorCode::Unavailable,
                    format!("文件快照还原失败：{msg}"),
                ));
            }
        }
    } else {
        None
    };

    let lane_clone = lane.clone();
    let run_clone = run.clone();
    let backup_clone = backup_ref.clone();
    let ctx_clone = ctx.clone();
    let boundary_ts = ended_at.unwrap_or(started_at);
    let committed_cmd = cmd.clone();

    let res = api
        .store()
        .write(move |tx| -> Result<WriteAck, WErr> {
            if !super::devices::is_active(tx, &ctx_clone.device.0)? {
                return Err(removed());
            }
            if active_run(tx, &lane_clone.0)?.is_some() {
                return Err(WErr::Api(Box::new(conflict(
                    "这一轮还在跑，请先停止后再回退",
                    None,
                ))));
            }
            let now = tx.now();
            let hidden_items = tx
                .prepare_cached(
                    "UPDATE run_items SET rewound_at = ?3
                     WHERE lane = ?1 AND rewound_at IS NULL
                       AND (
                         (run_id IS NOT NULL AND run_id IN (
                             SELECT id FROM runs WHERE lane = ?1 AND rowid > ?2
                         ))
                         OR (run_id IS NULL AND ts > ?4)
                       )",
                )?
                .execute(params![lane_clone.0, target_rowid, now, boundary_ts])?;
            let hidden_inputs = tx
                .prepare_cached(
                    "UPDATE inputs SET rewound_at = ?3,
                                       status = CASE WHEN status = 'received' THEN 'withdrawn' ELSE status END
                     WHERE lane = ?1 AND rewound_at IS NULL
                       AND (
                         (run_id IS NOT NULL AND run_id IN (
                             SELECT id FROM runs WHERE lane = ?1 AND rowid > ?2
                         ))
                         OR (run_id IS NULL AND (status = 'received' OR ts > ?4))
                       )",
                )?
                .execute(params![lane_clone.0, target_rowid, now, boundary_ts])?;

            // Durable no_resume boundary: close any open session with `close_reason = 'rewound'`,
            // or record a synthetic closed boundary attempt so `launch::resume_ref` never resumes
            // an agent session containing post-rewind history.
            let closed = tx
                .prepare_cached(
                    "UPDATE lane_sessions SET closed_at = ?2, close_reason = 'rewound'
                     WHERE lane = ?1 AND closed_at IS NULL",
                )?
                .execute(params![lane_clone.0, now])?;
            if closed == 0 {
                let next_attempt: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(attempt), 0) + 1 FROM lane_sessions WHERE lane = ?1",
                    [&lane_clone.0],
                    |r| r.get(0),
                )?;
                tx.prepare_cached(
                    "INSERT INTO lane_sessions(lane, attempt, node_id, agent_json, slot, opened_at, closed_at, close_reason)
                     VALUES (?1, ?2, 'hub', '{\"agent\":\"rewind\"}', 'primary', ?3, ?3, 'rewound')",
                )?
                .execute(params![lane_clone.0, next_attempt, now])?;
            }

            let notice_text = if restore_files {
                match &backup_clone {
                    Some(b) => format!("已回退至检查点（文件已还原，原状态已自动备份至 {b}）"),
                    None => "已回退至检查点（工作区文件已还原）".to_owned(),
                }
            } else {
                "已回退对话时间线至检查点（工作区文件未改动）".to_owned()
            };
            let _ = post_in_tx(
                tx,
                &LaneEvent {
                    lane: lane_clone.clone(),
                    kind: InputKind::System,
                    source: "rewind".into(),
                    source_msg_id: format!("rewind:{}:{}:{}", lane_clone.0, run_clone.0, ctx_clone.client_op_id.0),
                    origin: Origin {
                        kind: OriginKind::System,
                        label: "检查点回退".into(),
                    },
                    device: None,
                    payload: InputPayload {
                        text: notice_text,
                        passive: true,
                        data: serde_json::json!({
                            "rewound_to_run": run_clone.0,
                            "restore_files": restore_files,
                            "backup_ref": backup_clone,
                        }),
                        ..InputPayload::default()
                    },
                    not_before: None,
                },
            )?;
            tx.emit(EntityKind::Thread, &lane_clone.0, ChangeOp::Upsert)?;

            let result = WriteResult::ThreadRewound {
                backup_ref: backup_clone,
                truncated_items: (hidden_items + hidden_inputs) as u32,
            };
            let seq: i64 =
                tx.query_row("SELECT COALESCE(MAX(seq), 0) FROM change_log", [], |r| {
                    r.get(0)
                })?;
            tx.prepare_cached(
                "INSERT INTO client_ops(device_id, client_op_id, request_hash, result_json, seq, ts)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                ctx_clone.device.0,
                ctx_clone.client_op_id.0,
                hash,
                serde_json::to_string(&result)?,
                seq,
                now
            ])?;
            Ok(WriteAck { seq, result })
        })
        .await;

    match res {
        Ok(ack) => {
            api.hooks().after_commit(&committed_cmd);
            Reply::Written(ack)
        }
        Err(WErr::Api(e)) => Reply::Error(*e),
        Err(WErr::Store(e)) => Reply::Error(internal(e)),
    }
}

fn clip(text: &str, max_chars: usize) -> String {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= max_chars {
        t
    } else {
        let mut s: String = t.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

/// The handoff/fork text: source, workdir, progress, the last exchanges (optionally bounded by
/// `cutoff_ts` for point-in-time fork) and the files its tools edited. Deterministic: no model call.
fn handoff_summary_upto(
    tx: &WriteTx<'_>,
    lane: &str,
    title: &str,
    workdir: Option<&WorkdirView>,
    cutoff_ts: Option<i64>,
    is_fork: bool,
) -> Result<String, WErr> {
    let prefix = if is_fork { "分叉自" } else { "交接自" };
    let mut head = format!("{prefix}「{}」\n", clip(title, 80));
    if let Some(w) = workdir {
        head.push_str(&format!("目录：{}", w.path));
        if let Some(b) = &w.branch {
            head.push_str(&format!("（分支 {b}）"));
        }
        head.push('\n');
    }
    if let Some(p) = views::progress(tx, lane)? {
        head.push_str("\n## 目标与进度\n");
        for (label, v) in [
            ("目标", &p.goal),
            ("已完成", &p.done),
            ("下一步", &p.next),
            ("约束", &p.constraints),
        ] {
            if !v.trim().is_empty() {
                head.push_str(&format!("{label}：{}\n", clip(v, 400)));
            }
        }
    }

    let cutoff = cutoff_ts.unwrap_or(i64::MAX);
    // Last exchanges: owner inputs and assistant replies, merged by time.
    let mut turns: Vec<(i64, i64, String)> = Vec::new();
    let mut stmt = tx.prepare_cached(
        "SELECT ts, id, payload_json FROM inputs
         WHERE lane = ?1 AND kind = 'user' AND rewound_at IS NULL AND ts <= ?2
         ORDER BY ts DESC, id DESC LIMIT 8",
    )?;
    for row in stmt.query_map(params![lane, cutoff], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (ts, id, payload) = row?;
        let text = serde_json::from_str::<serde_json::Value>(&payload)
            .ok()
            .and_then(|v| v.get("text").and_then(|t| t.as_str()).map(str::to_owned))
            .unwrap_or_default();
        if !text.trim().is_empty() {
            turns.push((ts, id, format!("- 我：{}", clip(&text, 300))));
        }
    }
    let mut stmt = tx.prepare_cached(
        "SELECT ts, id, text FROM run_items
         WHERE lane = ?1 AND kind = 'assistant' AND rewound_at IS NULL
           AND text IS NOT NULL AND text <> '' AND ts <= ?2
         ORDER BY ts DESC, id DESC LIMIT 8",
    )?;
    for row in stmt.query_map(params![lane, cutoff], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (ts, id, text) = row?;
        turns.push((ts, id, format!("- 助手：{}", clip(&text, 300))));
    }
    turns.sort_by_key(|t| std::cmp::Reverse((t.0, t.1)));

    let mut files: Vec<String> = Vec::new();
    for f in views::lane_tool_diff(tx, lane)?.files {
        if !files.contains(&f.path) {
            files.push(f.path);
        }
    }
    let files_block = if files.is_empty() {
        String::new()
    } else {
        let shown = files.len().min(20);
        let mut b = String::from("\n## 改过的文件\n");
        for f in &files[..shown] {
            b.push_str(&format!("- {}\n", clip(f, 160)));
        }
        if files.len() > shown {
            b.push_str(&format!("- …另外 {} 个\n", files.len() - shown));
        }
        b
    };

    // Newest exchanges first into the budget, then printed oldest first.
    let mut budget = HANDOFF_SUMMARY_BUDGET
        .saturating_sub(head.len() + files_block.len() + "\n## 最近对话\n".len());
    let mut kept: Vec<&str> = Vec::new();
    for (_, _, line) in &turns {
        if line.len() + 1 > budget {
            break;
        }
        budget -= line.len() + 1;
        kept.push(line);
    }
    let mut out = head;
    if !kept.is_empty() {
        out.push_str("\n## 最近对话\n");
        for line in kept.iter().rev() {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str(&files_block);
    if out.len() > HANDOFF_SUMMARY_BUDGET {
        let mut cut = HANDOFF_SUMMARY_BUDGET;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    Ok(out.trim_end().to_owned())
}

fn command_name(cmd: &Command) -> String {
    serde_json::to_value(cmd)
        .ok()
        .and_then(|v| v.get("cmd").and_then(|c| c.as_str()).map(str::to_owned))
        .unwrap_or_else(|| "command".into())
}

enum RevisePrecheck {
    Replay(WriteAck),
    Ready {
        channel: ChannelKind,
        target_display: String,
        body: String,
        instruction: String,
        style_context: Option<String>,
    },
}

pub(crate) fn build_outbox_revise_prompt(
    channel: ChannelKind,
    target_display: &str,
    body: &str,
    instruction: &str,
    style_context: Option<&str>,
) -> String {
    let channel_label = match channel {
        ChannelKind::FeishuChat => "飞书群聊 (feishu_chat)",
        ChannelKind::FeishuDm => "飞书私聊 (feishu_dm)",
        ChannelKind::Email => "邮件 (email)",
        ChannelKind::GithubComment => "GitHub 评论 (github_comment)",
        ChannelKind::GitlabComment => "GitLab 评论 (gitlab_comment)",
    };
    let style_section = style_context
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("\n\n{s}"))
        .unwrap_or_default();
    format!(
        "请根据用户改稿指令重写以下待发送消息正文。\n\
         要求：\n\
         1. 只输出改写后的纯文本正文，不要附加解释、引号、前后缀或 Markdown 代码块。\n\
         2. 保持原意清晰准确，不要编造事实，不要包含任何内部 ID（如 ou_/oc_/om_）或 <at> 标签。\n\n\
         渠道：{channel_label}\n\
         发送目标：{target_display}\n\
         改稿指令：{instruction}{style_section}\n\n\
         当前正文：\n{body}"
    )
}

async fn write_outbox_ai_revise(
    api: &Api,
    ctx: WriteCtx,
    committed_cmd: Command,
    outbox: OutboxId,
    draft_version: u32,
    instruction: String,
) -> Reply {
    let hash = request_hash(&committed_cmd);
    let precheck = api
        .store()
        .read({
            let device = ctx.device.0.clone();
            let op_id = ctx.client_op_id.0.clone();
            let hash = hash.clone();
            let outbox_id = outbox.0.clone();
            let instruction = instruction.clone();
            move |c| -> Result<RevisePrecheck, WErr> {
                if !super::devices::is_active(c, &device)? {
                    return Err(removed());
                }
                let prior: Option<(String, String, i64)> = c
                    .prepare_cached(
                        "SELECT request_hash, result_json, seq FROM client_ops
                         WHERE device_id = ?1 AND client_op_id = ?2",
                    )?
                    .query_row(params![device, op_id], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })
                    .optional()?;
                if let Some((h, result, seq)) = prior {
                    if h != hash {
                        return Err(err(
                            ErrorCode::ClientOpReused,
                            "client_op_id was used for a different write",
                        ));
                    }
                    return Ok(RevisePrecheck::Replay(WriteAck {
                        seq,
                        result: serde_json::from_str(&result)?,
                    }));
                }
                let trimmed = instruction.trim();
                if trimmed.is_empty() {
                    return Err(err(
                        ErrorCode::BadRequest,
                        "改稿指令不能为空 / revision instruction cannot be empty",
                    ));
                }
                let instruction: String = trimmed
                    .chars()
                    .take(OUTBOX_AI_INSTRUCTION_MAX_CHARS)
                    .collect();
                let row = crate::outbox::load_outbox(c, &outbox_id)
                    .map_err(|e| WErr::Api(crate::outbox::hooks::to_api(e)))?
                    .ok_or_else(|| {
                        err(ErrorCode::NotFound, format!("outbox {outbox_id} not found"))
                    })?;
                if !crate::outbox::is_editable(&row.status) {
                    let latest = views::outbox(c, &outbox_id)?.map(EntityView::Outbox);
                    return Err(WErr::Api(Box::new(conflict(
                        format!(
                            "outbox {} is {}; it can no longer be edited",
                            row.id, row.status
                        ),
                        latest,
                    ))));
                }
                if row.draft_version != draft_version {
                    let latest = views::outbox(c, &outbox_id)?.map(EntityView::Outbox);
                    return Err(WErr::Api(Box::new(conflict(
                        format!(
                            "outbox {} is at version {}; reload before acting on it",
                            row.id, row.draft_version
                        ),
                        latest,
                    ))));
                }
                let learn_domain =
                    crate::soul::learning_domain_for_outbox(c, &row.id, &row.origin_lane);
                let style_context =
                    crate::soul::draft_style_context_for(c, &row.target_ref, learn_domain)
                        .ok()
                        .flatten();
                Ok(RevisePrecheck::Ready {
                    channel: row.channel,
                    target_display: row.target_display,
                    body: row.body,
                    instruction,
                    style_context,
                })
            }
        })
        .await;

    let (channel, target_display, body, instruction, style_context) = match precheck {
        Ok(RevisePrecheck::Replay(ack)) => {
            api.hooks().after_commit(&committed_cmd);
            return Reply::Written(ack);
        }
        Ok(RevisePrecheck::Ready {
            channel,
            target_display,
            body,
            instruction,
            style_context,
        }) => (channel, target_display, body, instruction, style_context),
        Err(WErr::Api(e)) => return Reply::Error(*e),
        Err(WErr::Store(e)) => return Reply::Error(internal(e)),
    };

    let prompt = build_outbox_revise_prompt(
        channel,
        &target_display,
        &body,
        &instruction,
        style_context.as_deref(),
    );
    let agent = views::role_agent(&api.roles().current(), RoleName::Draft);
    let reply = match api
        .nodes()
        .one_shot(RoleName::Draft, agent, prompt, OUTBOX_AI_REVISE_TIMEOUT)
        .await
    {
        Ok(r) => r,
        Err(OneShotError::NoNode(agent_name)) => {
            return Reply::Error(api_error(
                ErrorCode::Unavailable,
                format!(
                    "当前无可用在线节点运行改稿角色（{agent_name}），请先确认节点在线 / no online node has a ready {agent_name} for draft revision"
                ),
            ));
        }
        Err(e) => {
            return Reply::Error(api_error(
                ErrorCode::Unavailable,
                format!("AI 改稿暂不可用：{e} / AI draft revision unavailable: {e}"),
            ));
        }
    };

    let revised = reply.output.trim().to_owned();
    if revised.is_empty() {
        return Reply::Error(api_error(
            ErrorCode::Unavailable,
            "AI 改稿返回了空正文，请重试 / AI draft revision returned empty text",
        ));
    }

    let res = api
        .store()
        .write(move |tx| -> Result<WriteAck, WErr> {
            if !super::devices::is_active(tx, &ctx.device.0)? {
                return Err(removed());
            }
            let prior: Option<(String, String, i64)> = tx
                .prepare_cached(
                    "SELECT request_hash, result_json, seq FROM client_ops
                     WHERE device_id = ?1 AND client_op_id = ?2",
                )?
                .query_row(params![ctx.device.0, ctx.client_op_id.0], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .optional()?;
            if let Some((h, result, seq)) = prior {
                if h != hash {
                    return Err(err(
                        ErrorCode::ClientOpReused,
                        "client_op_id was used for a different write",
                    ));
                }
                return Ok(WriteAck {
                    seq,
                    result: serde_json::from_str(&result)?,
                });
            }
            let row = crate::outbox::load_outbox(tx, &outbox.0)
                .map_err(|e| WErr::Api(crate::outbox::hooks::to_api(e)))?
                .ok_or_else(|| {
                    err(
                        ErrorCode::NotFound,
                        format!("outbox {} not found", outbox.0),
                    )
                })?;
            if row.draft_version != draft_version {
                let latest = views::outbox(tx, &outbox.0)?.map(EntityView::Outbox);
                return Err(WErr::Api(Box::new(conflict(
                    format!(
                        "outbox {} is at version {}; reload before acting on it",
                        row.id, row.draft_version
                    ),
                    latest,
                ))));
            }
            let edited =
                crate::outbox::edit_in_tx(tx, &row, &revised, EditBy::Agent, Some(&ctx.device.0))
                    .map_err(|e| match e {
                    OutboxError::NotEditable { .. } | OutboxError::StaleVersion { .. } => {
                        let latest = views::outbox(tx, &outbox.0)
                            .ok()
                            .flatten()
                            .map(EntityView::Outbox);
                        WErr::Api(Box::new(conflict(e.to_string(), latest)))
                    }
                    other => WErr::Api(crate::outbox::hooks::to_api(other)),
                })?;
            let seq: i64 =
                tx.query_row("SELECT COALESCE(MAX(seq), 0) FROM change_log", [], |r| {
                    r.get(0)
                })?;
            let result = WriteResult::OutboxRevised {
                outbox: outbox.clone(),
                draft_version: edited.draft_version,
            };
            tx.prepare_cached(
                "INSERT INTO client_ops(device_id, client_op_id, request_hash, result_json, seq, ts)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                ctx.device.0,
                ctx.client_op_id.0,
                hash,
                serde_json::to_string(&result)?,
                seq,
                tx.now()
            ])?;
            Ok(WriteAck { seq, result })
        })
        .await;

    match res {
        Ok(ack) => {
            api.hooks().after_commit(&committed_cmd);
            Reply::Written(ack)
        }
        Err(WErr::Api(e)) => Reply::Error(*e),
        Err(WErr::Store(e)) => Reply::Error(internal(e)),
    }
}

async fn write_sources_sync(api: &Api, ctx: &WriteCtx, only: Option<String>) -> Reply {
    if !api.device_active(&ctx.device).await {
        return Reply::Error(api_error(
            ErrorCode::Forbidden,
            "this device was removed; pair again",
        ));
    }
    let parsed_only = match only.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => None,
        Some(raw) => match raw.parse::<crate::sources::Only>() {
            Ok(v) => Some(v),
            Err(e) => return Reply::Error(api_error(ErrorCode::BadRequest, e)),
        },
    };
    let Some(home) = api.opts().resolved_home_dir() else {
        return Reply::Error(api_error(
            ErrorCode::Unavailable,
            "hub home directory is not configured for external sources",
        ));
    };
    let Ok(_guard) = api.sources_sync_lock().try_lock() else {
        return Reply::Error(api_error(
            ErrorCode::Conflict,
            "数据源同步正在进行中，请稍候",
        ));
    };
    let home_for_cfg = home.clone();
    let cfg = match tokio::task::spawn_blocking(move || crate::sources::SourcesConfig::load(&home_for_cfg))
        .await
    {
        Ok(Ok(Some(cfg))) => cfg,
        Ok(Ok(None)) => {
            let reply = super::query::sources_status_reply(api).await;
            return Reply::Written(WriteAck {
                seq: api.store().current_seq(),
                result: WriteResult::SourcesSynced(reply),
            });
        }
        Ok(Err(e)) => return Reply::Error(api_error(ErrorCode::Unavailable, e.to_string())),
        Err(e) => return Reply::Error(internal(e)),
    };
    let lark_cli_home = api
        .opts()
        .lark_cli_home
        .clone()
        .unwrap_or_else(|| home.join("lark-cli"));
    let src_ctx = crate::sources::SourcesContext::for_hub(&home, api.store().clone(), lark_cli_home);
    let _ = crate::sources::sync_once(&src_ctx, &cfg, parsed_only).await;
    let reply = super::query::sources_status_reply(api).await;
    Reply::Written(WriteAck {
        seq: api.store().current_seq(),
        result: WriteResult::SourcesSynced(reply),
    })
}

async fn write_owner_self_profile_save(
    api: &Api,
    ctx: &WriteCtx,
    birth_date: &str,
    birth_time: &str,
    gender: &str,
    timezone: Option<&str>,
    place: Option<&str>,
) -> Reply {
    if !api.device_active(&ctx.device).await {
        return Reply::Error(api_error(
            ErrorCode::Forbidden,
            "this device was removed; pair again",
        ));
    }
    let profile = match crate::chart::validate_birth_input(
        birth_date, birth_time, gender, timezone, place,
    ) {
        Ok(p) => p,
        Err(msg) => return Reply::Error(api_error(ErrorCode::BadRequest, msg)),
    };
    let Some(mem) = api.memory() else {
        return Reply::Error(api_error(
            ErrorCode::Unavailable,
            "记忆仓库尚未挂载，无法保存 self.yaml",
        ));
    };
    let existing = mem.read_self_profile().await.ok().flatten();
    let target_path = existing
        .as_ref()
        .map(|d| d.path.as_str())
        .unwrap_or("self.yaml");
    let yaml = crate::chart::merge_self_yaml(
        existing.as_ref().map(|d| d.raw_yaml.as_str()),
        &profile,
    );
    // Commit message intentionally omits birth details (DESIGN §读5.1).
    if let Err(e) = mem
        .write_page(target_path, &yaml, "update self profile")
        .await
    {
        return Reply::Error(internal(e));
    }
    let view = super::query::owner_chart_reply(api).await;
    Reply::Written(WriteAck {
        seq: api.store().current_seq(),
        result: WriteResult::OwnerChart(Box::new(view)),
    })
}

async fn write_presence_heartbeat(
    api: &Api,
    ctx: &WriteCtx,
    viewing_ref: Option<&str>,
) -> Reply {
    if !api.device_active(&ctx.device).await {
        return Reply::Error(api_error(
            ErrorCode::Forbidden,
            "this device was removed; pair again",
        ));
    }
    let viewing = viewing_ref.map(str::to_owned);
    if let Err(e) = api
        .store()
        .write(move |tx| crate::soul::record_presence_in_tx(tx, viewing.as_deref()))
        .await
    {
        return Reply::Error(internal(e));
    }
    Reply::Written(WriteAck {
        seq: api.store().current_seq(),
        result: WriteResult::PresenceAck,
    })
}

/// Maximum byte length accepted for a device FCM push registration token.
const MAX_PUSH_TOKEN_BYTES: usize = 4096;

fn sanitize_push_token_device_name(device_id: &str) -> Result<String, &'static str> {
    if device_id.is_empty()
        || device_id.len() > 64
        || device_id == "."
        || device_id == ".."
        || !device_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("invalid device id for push token storage");
    }
    Ok(device_id.to_owned())
}

fn ensure_private_dir(path: &std::path::Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(format!("{} is not a regular directory", path.display()));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(path).map_err(|err| format!("create dir {}: {err}", path.display()))?;
        }
        Err(e) => return Err(format!("stat {}: {e}", path.display())),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod 0700 {}: {e}", path.display()))?;
    }
    Ok(())
}

fn push_token_file_path(
    home: &std::path::Path,
    device_id: &str,
) -> Result<std::path::PathBuf, String> {
    let clean = sanitize_push_token_device_name(device_id).map_err(str::to_owned)?;
    Ok(home
        .join("secrets")
        .join("push-tokens")
        .join(format!("{clean}.tok")))
}

fn write_push_token_secret(
    home: &std::path::Path,
    device_id: &str,
    raw_token: &str,
) -> Result<(), String> {
    use std::io::Write as _;
    let secrets_dir = home.join("secrets");
    ensure_private_dir(&secrets_dir)?;
    let tokens_dir = secrets_dir.join("push-tokens");
    ensure_private_dir(&tokens_dir)?;
    let target = push_token_file_path(home, device_id)?;
    if let Ok(meta) = std::fs::symlink_metadata(&target)
        && (meta.file_type().is_symlink() || !meta.file_type().is_file())
    {
        return Err("push token target is not a regular file".to_owned());
    }
    let tmp = tokens_dir.join(format!(
        ".{}.tmp",
        hex::encode(super::devices::random_bytes::<8>())
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(raw_token.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write push token secret: {e}"));
    }
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename push token secret: {e}"));
    }
    Ok(())
}

pub(crate) fn remove_push_token_secret(home: &std::path::Path, device_id: &str) {
    let secrets_dir = home.join("secrets");
    let Ok(smeta) = std::fs::symlink_metadata(&secrets_dir) else {
        return;
    };
    if smeta.file_type().is_symlink() || !smeta.file_type().is_dir() {
        return;
    }
    let tokens_dir = secrets_dir.join("push-tokens");
    let Ok(tmeta) = std::fs::symlink_metadata(&tokens_dir) else {
        return;
    };
    if tmeta.file_type().is_symlink() || !tmeta.file_type().is_dir() {
        return;
    }
    let Ok(target) = push_token_file_path(home, device_id) else {
        return;
    };
    if let Ok(meta) = std::fs::symlink_metadata(&target)
        && meta.file_type().is_file()
    {
        let _ = std::fs::remove_file(&target);
    }
}

async fn write_device_push_token_set(
    api: &Api,
    ctx: &WriteCtx,
    token: Option<String>,
) -> Reply {
    if !api.device_active(&ctx.device).await {
        return Reply::Error(api_error(
            ErrorCode::Forbidden,
            "this device was removed; pair again",
        ));
    }
    let fcm_enabled = api.opts().fcm_enabled;
    let home = api.opts().resolved_home_dir();
    let device = ctx.device.clone();

    match token {
        None => {
            let dev_for_tx = device.clone();
            let res = api
                .store()
                .write(move |tx| -> Result<(), WErr> {
                    let row: Option<(String, Option<String>)> = tx
                        .prepare_cached(
                            "SELECT role, push_token_ref FROM devices WHERE id = ?1 AND removed_at IS NULL",
                        )?
                        .query_row([&dev_for_tx.0], |r| Ok((r.get(0)?, r.get(1)?)))
                        .optional()?;
                    let Some((role, existing)) = row else {
                        return Err(removed());
                    };
                    if existing.is_some() {
                        tx.prepare_cached(
                            "UPDATE devices SET push_token_ref = NULL WHERE id = ?1",
                        )?
                        .execute([&dev_for_tx.0])?;
                        audit_in_tx(tx, &dev_for_tx, "push_token_cleared", &dev_for_tx.0, None)?;
                        emit_device(
                            tx,
                            &dev_for_tx,
                            wire_parse(&role).unwrap_or(DeviceRole::Client),
                        )?;
                    }
                    Ok(())
                })
                .await;
            match res {
                Ok(()) => {
                    if let Some(h) = home {
                        let dev_id = device.0.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            remove_push_token_secret(&h, &dev_id);
                        })
                        .await;
                    }
                    Reply::Written(WriteAck {
                        seq: api.store().current_seq(),
                        result: WriteResult::DevicePushTokenUpdated {
                            fcm_enabled,
                            registered: false,
                        },
                    })
                }
                Err(WErr::Api(e)) => Reply::Error(*e),
                Err(WErr::Store(e)) => Reply::Error(internal(e)),
            }
        }
        Some(raw) => {
            let raw = zeroize::Zeroizing::new(raw);
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.len() > MAX_PUSH_TOKEN_BYTES
                || trimmed.chars().any(char::is_control)
            {
                return Reply::Error(api_error(
                    ErrorCode::BadRequest,
                    "invalid push token format",
                ));
            }
            if !fcm_enabled {
                return Reply::Error(api_error(
                    ErrorCode::Unavailable,
                    "主端尚未启用 FCM 推送（hub.yaml fcm.enabled 默认关闭）",
                ));
            }
            let token_ref = format!(
                "fcm_{}",
                &hex::encode(Sha256::digest(trimmed.as_bytes()))[..16]
            );
            let token_for_io = zeroize::Zeroizing::new(trimmed.to_owned());
            drop(raw);
            let wrote_file = if let Some(h) = home.clone() {
                let dev_id = device.0.clone();
                match tokio::task::spawn_blocking(move || {
                    write_push_token_secret(&h, &dev_id, &token_for_io)
                })
                .await
                {
                    Ok(Ok(())) => true,
                    Ok(Err(msg)) => {
                        tracing::warn!(error = %msg, "failed to store device push token secret");
                        return Reply::Error(api_error(
                            ErrorCode::Internal,
                            "failed to persist device push token",
                        ));
                    }
                    Err(e) => return Reply::Error(internal(e)),
                }
            } else {
                false
            };

            let dev_for_tx = device.clone();
            let res = api
                .store()
                .write(move |tx| -> Result<(), WErr> {
                    let row: Option<(String, Option<String>)> = tx
                        .prepare_cached(
                            "SELECT role, push_token_ref FROM devices WHERE id = ?1 AND removed_at IS NULL",
                        )?
                        .query_row([&dev_for_tx.0], |r| Ok((r.get(0)?, r.get(1)?)))
                        .optional()?;
                    let Some((role, existing)) = row else {
                        return Err(removed());
                    };
                    tx.prepare_cached(
                        "INSERT INTO kv(key, value_json, updated_at) VALUES ('runtime.fcm_enabled', 'true', ?1)
                         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
                    )?
                    .execute([tx.now()])?;
                    if existing.as_deref() != Some(token_ref.as_str()) {
                        tx.prepare_cached(
                            "UPDATE devices SET push_token_ref = ?2 WHERE id = ?1",
                        )?
                        .execute(params![dev_for_tx.0, token_ref])?;
                        audit_in_tx(tx, &dev_for_tx, "push_token_updated", &dev_for_tx.0, None)?;
                        emit_device(
                            tx,
                            &dev_for_tx,
                            wire_parse(&role).unwrap_or(DeviceRole::Client),
                        )?;
                    }
                    Ok(())
                })
                .await;
            match res {
                Ok(()) => Reply::Written(WriteAck {
                    seq: api.store().current_seq(),
                    result: WriteResult::DevicePushTokenUpdated {
                        fcm_enabled: true,
                        registered: true,
                    },
                }),
                Err(err_val) => {
                    if wrote_file && let Some(h) = home {
                        let dev_id = device.0.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            remove_push_token_secret(&h, &dev_id);
                        })
                        .await;
                    }
                    match err_val {
                        WErr::Api(e) => Reply::Error(*e),
                        WErr::Store(e) => Reply::Error(internal(e)),
                    }
                }
            }
        }
    }
}

async fn check_client_op_replay(
    api: &Api,
    ctx: &WriteCtx,
    hash: &str,
) -> Result<Option<WriteAck>, Box<ApiError>> {
    let device = ctx.device.0.clone();
    let op_id = ctx.client_op_id.0.clone();
    let hash = hash.to_owned();
    let res = api
        .store()
        .read(move |c| -> Result<Option<WriteAck>, WErr> {
            if !super::devices::is_active(c, &device)? {
                return Err(removed());
            }
            let prior: Option<(String, String, i64)> = c
                .prepare_cached(
                    "SELECT request_hash, result_json, seq FROM client_ops
                     WHERE device_id = ?1 AND client_op_id = ?2",
                )?
                .query_row(params![device, op_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .optional()?;
            if let Some((h, result, seq)) = prior {
                if h != hash {
                    return Err(err(
                        ErrorCode::ClientOpReused,
                        "client_op_id was used for a different write",
                    ));
                }
                return Ok(Some(WriteAck {
                    seq,
                    result: serde_json::from_str(&result)?,
                }));
            }
            Ok(None)
        })
        .await;
    match res {
        Ok(ack) => Ok(ack),
        Err(WErr::Api(e)) => Err(e),
        Err(WErr::Store(e)) => Err(Box::new(internal(e))),
    }
}

async fn record_client_op(
    api: &Api,
    ctx: &WriteCtx,
    hash: String,
    result: WriteResult,
) -> Result<WriteAck, Box<ApiError>> {
    let device = ctx.device.0.clone();
    let op_id = ctx.client_op_id.0.clone();
    api.store()
        .write(move |tx| -> Result<WriteAck, StoreError> {
            let seq: i64 =
                tx.query_row("SELECT COALESCE(MAX(seq), 0) FROM change_log", [], |r| {
                    r.get(0)
                })?;
            tx.prepare_cached(
                "INSERT OR IGNORE INTO client_ops
                   (device_id, client_op_id, request_hash, result_json, seq, ts)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                device,
                op_id,
                hash,
                serde_json::to_string(&result)?,
                seq,
                tx.now()
            ])?;
            Ok(WriteAck { seq, result })
        })
        .await
        .map_err(|e| Box::new(internal(e)))
}

async fn decide_rule(
    api: &Api,
    ctx: &WriteCtx,
    cmd: &Command,
    id: &str,
    decision: &ut_protocol::api::views::RuleDecision,
) -> Reply {
    use crate::{
        memory::{LONG_TERM_RULES_PATH, MemoryError},
        rule_review,
    };
    use ut_protocol::api::views::RuleDecision;
    let hash = request_hash(cmd);
    match check_client_op_replay(api, ctx, &hash).await {
        Ok(Some(ack)) => return Reply::Written(ack),
        Err(e) => return Reply::Error(*e),
        Ok(None) => {}
    }
    let Some(repo) = api.memory() else {
        return Reply::Error(api_error(ErrorCode::Unavailable, "记忆仓库尚未挂载"));
    };
    let undo = matches!(decision, RuleDecision::Undo);
    let key = id.to_owned();
    let prior = match api
        .store()
        .read(move |c| rule_review::active(c, &key, undo).map_err(StoreError::from))
        .await
    {
        Ok(Some(text)) => text,
        Ok(None) => return Reply::Error(api_error(ErrorCode::Conflict, "这条候选已处理或过期")),
        Err(e) => return Reply::Error(internal(e)),
    };
    let text = match decision {
        RuleDecision::Rewrite { text } => text.trim().to_owned(),
        _ => prior.clone(),
    };
    if !undo && !rule_review::eligible(&text) {
        return Reply::Error(api_error(
            ErrorCode::BadRequest,
            "请填写一条具体的做事偏好，权限、预算和审批只能由本人直接设置",
        ));
    }
    let base = match repo.read_page(LONG_TERM_RULES_PATH).await {
        Ok(page) => page.map(|p| p.content),
        Err(_) => return Reply::Error(api_error(ErrorCode::Unavailable, "读取长期规则失败")),
    };
    let Some(next) = rule_review::edit(base.as_deref().unwrap_or_default(), id, &text, undo) else {
        return Reply::Error(api_error(
            ErrorCode::Conflict,
            "这条规则已经存在或被修改，请核对长期规则",
        ));
    };
    let rules_hash = ut_protocol::mcp::hash_rules_text(&next);
    let key = id.to_owned();
    let request = ctx.clone();
    let op_hash = hash.clone();
    // The Git journal recovers according to this same transaction's memory.head.
    let guard = move |tx: &WriteTx<'_>| -> Result<(), String> {
        let commit = || -> Result<(), StoreError> {
            let status = if undo { "undone" } else { "accepted" };
            let from = if undo { "accepted" } else { "pending" };
            if tx.execute("UPDATE rule_candidates SET status=?1,decided_at=?2,text=?3,rules_hash=?4
                WHERE id=?5 AND status=?6 AND text=?7 AND EXISTS(SELECT 1 FROM devices WHERE id=?8 AND role='client' AND removed_at IS NULL)",
                params![status,tx.now(),text,rules_hash,key,from,prior,request.device.0])? != 1 {
                return Err(StoreError::Sqlite(rusqlite::Error::QueryReturnedNoRows));
            }
            tx.execute(
                "INSERT INTO client_ops(device_id,client_op_id,request_hash,result_json,seq,ts)
                SELECT ?1,?2,?3,?4,COALESCE(MAX(seq),0),?5 FROM change_log",
                params![
                    request.device.0,
                    request.client_op_id.0,
                    op_hash,
                    serde_json::to_string(&WriteResult::Done)?,
                    tx.now()
                ],
            )?;
            Ok(())
        };
        commit().map_err(|_| "规则决定未提交".to_owned())
    };
    let saved = repo
        .write_rules_if_unchanged(&next, base.as_deref(), Some(Box::new(guard)))
        .await;
    match check_client_op_replay(api, ctx, &hash).await {
        Ok(Some(ack)) => Reply::Written(ack),
        Err(e) => Reply::Error(*e),
        Ok(None) => match saved {
            Err(MemoryError::Rules(_)) => Reply::Error(api_error(
                ErrorCode::BadRequest,
                "内容不符合长期规则的保存要求",
            )),
            Err(MemoryError::Io(_) | MemoryError::Store(_) | MemoryError::Git(_)) => Reply::Error(
                api_error(ErrorCode::Unavailable, "保存长期规则失败，请重试"),
            ),
            _ => Reply::Error(api_error(
                ErrorCode::Conflict,
                "候选已处理或长期规则已改变，请刷新",
            )),
        },
    }
}

async fn write_dream_rollback(api: &Api, ctx: &WriteCtx, cmd: &Command, run_id: &str) -> Reply {
    let hash = request_hash(cmd);
    match check_client_op_replay(api, ctx, &hash).await {
        Ok(Some(ack)) => return Reply::Written(ack),
        Ok(None) => {}
        Err(e) => return Reply::Error(*e),
    }
    let Some(mem) = api.memory() else {
        return Reply::Error(api_error(
            ErrorCode::Unavailable,
            "记忆仓库尚未挂载，无法回滚 dream 变动",
        ));
    };
    match crate::soul::rollback_dream_run(api.store(), mem, run_id).await {
        Ok(commits) => {
            let result = WriteResult::DreamRolledBack {
                run_id: run_id.to_owned(),
                commits,
            };
            match record_client_op(api, ctx, hash, result).await {
                Ok(ack) => Reply::Written(ack),
                Err(e) => Reply::Error(*e),
            }
        }
        Err(crate::soul::DreamRollbackError::Conflict(msg)) => {
            Reply::Error(api_error(ErrorCode::Conflict, msg))
        }
        Err(crate::soul::DreamRollbackError::NotFound(id)) => Reply::Error(api_error(
            ErrorCode::NotFound,
            format!("找不到记忆沉淀记录 `{id}`"),
        )),
        Err(crate::soul::DreamRollbackError::AlreadyRolledBack(id)) => Reply::Error(api_error(
            ErrorCode::Conflict,
            format!("记忆沉淀 `{id}` 已回滚过"),
        )),
        Err(crate::soul::DreamRollbackError::Io(msg)) => {
            Reply::Error(api_error(ErrorCode::BadRequest, msg))
        }
    }
}

async fn write_memory_forget(
    api: &Api,
    ctx: &WriteCtx,
    cmd: &Command,
    path: &str,
    line: &str,
    reason: &str,
) -> Reply {
    let hash = request_hash(cmd);
    match check_client_op_replay(api, ctx, &hash).await {
        Ok(Some(ack)) => return Reply::Written(ack),
        Ok(None) => {}
        Err(e) => return Reply::Error(*e),
    }
    let Some(mem) = api.memory() else {
        return Reply::Error(api_error(
            ErrorCode::Unavailable,
            "记忆仓库尚未挂载，无法遗忘记忆条目",
        ));
    };
    let tz = api.timezone();
    match crate::soul::owner_forget_line(mem, path, line, reason, &tz).await {
        Ok((p, archive_path)) => {
            // Only path & archive_path are persisted in client_ops (never the forgotten line text).
            let result = WriteResult::MemoryForgotten {
                path: p,
                archive_path,
            };
            match record_client_op(api, ctx, hash, result).await {
                Ok(ack) => Reply::Written(ack),
                Err(e) => Reply::Error(*e),
            }
        }
        Err(msg) => Reply::Error(api_error(ErrorCode::BadRequest, msg)),
    }
}

async fn write_hub_settings_update(
    api: &Api,
    ctx: &WriteCtx,
    patch: &ut_protocol::api::views::HubSettingsPatch,
) -> Reply {
    if !api.device_active(&ctx.device).await {
        return Reply::Error(api_error(
            ErrorCode::Forbidden,
            "this device was removed; pair again",
        ));
    }
    let Some(rt) = api.runtime_settings_handle() else {
        return Reply::Error(api_error(
            ErrorCode::Unavailable,
            "hub home directory is not configured for hub settings",
        ));
    };
    match rt.apply_patch(patch).await {
        Ok(view) => Reply::Written(WriteAck {
            seq: api.store().current_seq(),
            result: WriteResult::HubSettings(Box::new(view)),
        }),
        Err(e) => Reply::Error(*e),
    }
}

async fn write_job_toggle(api: &Api, ctx: &WriteCtx, name: &str, enabled: bool) -> Reply {
    if !api.device_active(&ctx.device).await {
        return Reply::Error(api_error(
            ErrorCode::Forbidden,
            "this device was removed; pair again",
        ));
    }
    let Some(rt) = api.runtime_settings_handle() else {
        return Reply::Error(api_error(
            ErrorCode::Unavailable,
            "hub home directory is not configured for hub settings",
        ));
    };
    match rt.toggle_job(name, enabled).await {
        Ok(view) => Reply::Written(WriteAck {
            seq: api.store().current_seq(),
            result: WriteResult::HubSettings(Box::new(view)),
        }),
        Err(e) => Reply::Error(*e),
    }
}

async fn write_job_run_now(api: &Api, ctx: &WriteCtx, name: &str) -> Reply {
    if !api.device_active(&ctx.device).await {
        return Reply::Error(api_error(
            ErrorCode::Forbidden,
            "this device was removed; pair again",
        ));
    }
    let Some(rt) = api.runtime_settings_handle() else {
        return Reply::Error(api_error(
            ErrorCode::Unavailable,
            "hub home directory is not configured for hub settings",
        ));
    };
    match rt.run_job_now(name, &ctx.client_op_id.0).await {
        Ok(()) => Reply::Written(WriteAck {
            seq: api.store().current_seq(),
            result: WriteResult::Done,
        }),
        Err(e) => Reply::Error(*e),
    }
}

async fn write_role_binding_update(
    api: &Api,
    ctx: &WriteCtx,
    role: RoleName,
    agent: &str,
    model: Option<&str>,
    node: Option<&str>,
) -> Reply {
    if !api.device_active(&ctx.device).await {
        return Reply::Error(api_error(
            ErrorCode::Forbidden,
            "this device was removed; pair again",
        ));
    }
    let Some(rt) = api.runtime_settings_handle() else {
        return Reply::Error(api_error(
            ErrorCode::Unavailable,
            "hub home directory is not configured for hub settings",
        ));
    };
    match rt.update_role_binding(role, agent, model, node).await {
        Ok(view) => Reply::Written(WriteAck {
            seq: api.store().current_seq(),
            result: WriteResult::Roles(Box::new(view)),
        }),
        Err(e) => Reply::Error(*e),
    }
}

/// Minimal opaque replay receipt stored in `client_ops.result_json` for Wave 3 owner-personal
/// writes so note/body/reflection/reading plaintext is never duplicated outside its canonical
/// ledger table.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Wave3PersonalRef {
    w3_kind: String,
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    item_id: Option<String>,
}

fn redact_wave3_personal_result(result: &WriteResult) -> Option<Wave3PersonalRef> {
    let (kind, id, item_id) = match result {
        WriteResult::ReadingCreated { reading, .. } => ("reading_cast", reading.id.clone(), None),
        WriteResult::ReadingRevisited { reading } => ("reading_revisit", reading.id.clone(), None),
        WriteResult::CrosscheckCreated { crosscheck } => {
            ("crosscheck_create", crosscheck.id.clone(), None)
        }
        WriteResult::CrosscheckRevisited { crosscheck } => {
            ("crosscheck_revisit", crosscheck.id.clone(), None)
        }
        WriteResult::OutlookCreated { outlook } => ("outlook_create", outlook.id.clone(), None),
        WriteResult::OutlookRevisited { outlook } => ("outlook_revisit", outlook.id.clone(), None),
        WriteResult::PersonalReviewSaved { review } => {
            ("personal_review", review.id.clone(), None)
        }
        WriteResult::SelfItemSaved { item } => ("self_item", item.id.clone(), None),
        WriteResult::NoticingRecorded { noticing, .. } => (
            "noticing",
            noticing.id.clone(),
            Some(noticing.self_item_id.clone()),
        ),
        WriteResult::LifeNoteAdded { note } => ("life_note", note.id.clone(), None),
        WriteResult::BodyEntryAdded { entry } => ("body_entry", entry.id.clone(), None),
        _ => return None,
    };
    Some(Wave3PersonalRef {
        w3_kind: kind.to_owned(),
        id,
        item_id,
    })
}

fn rehydrate_wave3_personal_replay(
    tx: &WriteTx<'_>,
    api: &Api,
    cmd: &Command,
    raw_json: &str,
) -> Result<Option<WriteResult>, WErr> {
    let Ok(r) = serde_json::from_str::<Wave3PersonalRef>(raw_json) else {
        return Ok(None);
    };
    let not_found = || err(ErrorCode::NotFound, "历史记录已不存在，无法重放");
    let res = match r.w3_kind.as_str() {
        "reading_cast" => {
            let reading = crate::life::get_reading(tx, &r.id)?.ok_or_else(not_found)?;
            let (method, numbers, coins) = match cmd {
                Command::ReadingCastLiuyao {
                    method,
                    numbers,
                    coins,
                    ..
                } => (method.as_str(), numbers.as_deref(), coins.as_deref()),
                _ => (reading.method.as_str(), None, None),
            };
            let tz = api.timezone();
            let cast = crate::life::liuyao::cast_liuyao(
                &reading.question,
                method,
                numbers,
                coins,
                reading.ts,
                &tz,
            )
            .map_err(|m| err(ErrorCode::Internal, m))?;
            WriteResult::ReadingCreated {
                reading: Box::new(reading),
                cast: Box::new(cast),
            }
        }
        "reading_revisit" => {
            let v = crate::life::get_reading(tx, &r.id)?.ok_or_else(not_found)?;
            WriteResult::ReadingRevisited {
                reading: Box::new(v),
            }
        }
        "crosscheck_create" => {
            let v = crate::life::get_crosscheck(tx, &r.id)?.ok_or_else(not_found)?;
            WriteResult::CrosscheckCreated {
                crosscheck: Box::new(v),
            }
        }
        "crosscheck_revisit" => {
            let v = crate::life::get_crosscheck(tx, &r.id)?.ok_or_else(not_found)?;
            WriteResult::CrosscheckRevisited {
                crosscheck: Box::new(v),
            }
        }
        "outlook_create" => {
            let v = crate::life::get_outlook(tx, &r.id)?.ok_or_else(not_found)?;
            WriteResult::OutlookCreated {
                outlook: Box::new(v),
            }
        }
        "outlook_revisit" => {
            let v = crate::life::get_outlook(tx, &r.id)?.ok_or_else(not_found)?;
            WriteResult::OutlookRevisited {
                outlook: Box::new(v),
            }
        }
        "personal_review" => {
            let v = crate::life::get_personal_review(tx, &r.id)?.ok_or_else(not_found)?;
            WriteResult::PersonalReviewSaved {
                review: Box::new(v),
            }
        }
        "self_item" => {
            let v = crate::life::get_self_item(tx, &r.id)?.ok_or_else(not_found)?;
            WriteResult::SelfItemSaved { item: Box::new(v) }
        }
        "noticing" => {
            let noticing = crate::life::get_noticing(tx, &r.id)?.ok_or_else(not_found)?;
            let item_id = r
                .item_id
                .as_deref()
                .unwrap_or(&noticing.self_item_id);
            let item_status = crate::life::get_self_item(tx, item_id)?
                .map(|i| i.status)
                .ok_or_else(not_found)?;
            WriteResult::NoticingRecorded {
                noticing: Box::new(noticing),
                item_status,
            }
        }
        "life_note" => {
            let v = crate::life::get_life_note(tx, &r.id)?.ok_or_else(not_found)?;
            WriteResult::LifeNoteAdded { note: Box::new(v) }
        }
        "body_entry" => {
            let v = crate::life::get_body_entry(tx, &r.id)?.ok_or_else(not_found)?;
            WriteResult::BodyEntryAdded { entry: Box::new(v) }
        }
        _ => return Ok(None),
    };
    Ok(Some(res))
}
