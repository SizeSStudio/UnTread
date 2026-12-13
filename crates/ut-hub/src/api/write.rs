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
    DeviceRole, Domain, LaneId, Origin, OriginKind, OutboxId, RoleName, RunId,
};
use ut_protocol::api::views::{
    ChannelKind, EntityKind, EntityView, RunStatus, SeatPhase, ThreadKind, WorkdirView,
};
use ut_protocol::api::{ApiError, Command, ErrorCode, Reply, WriteAck, WriteResult};

use super::devices::{audit_in_tx, create_invite, emit_device, invite_link};
use super::{Api, WriteCtx, api_error, blobs, conflict, internal, views};
use crate::config::roles::{RoleMode, hub_only, role_mode};
use crate::lane::{
    InputKind, InputPayload, LaneError, LaneEvent, LaneSpec, RunEnd, end_run, ensure_lane,
    post_in_tx, resume_interrupted_in_tx, wire_parse, withdraw_in_tx,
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
}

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
                return Ok((
                    WriteAck {
                        seq,
                        result: serde_json::from_str(&result)?,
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
            // The plaintext invite link is never stored (底线 2); a replay says "issued, generate again".
            let stored = match &result {
                WriteResult::Invite { expires_at, .. } => WriteResult::InviteAlreadyIssued {
                    expires_at: *expires_at,
                },
                other => other.clone(),
            };
            tx.prepare_cached(
                "INSERT INTO client_ops(device_id, client_op_id, request_hash, result_json, seq, ts)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                ctx.device.0,
                ctx.client_op_id.0,
                hash,
                serde_json::to_string(&stored)?,
                seq,
                tx.now()
            ])?;
            Ok((WriteAck { seq, result }, effects))
        })
        .await;
    match res {
        Ok((ack, effects)) => {
            run_effects(api, effects).await;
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
            Effect::Kick(device) => api.kick(&device),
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
            let default_branch = proj.as_ref().and_then(|p| {
                p.3.as_deref()
                    .and_then(|raw| serde_json::from_str::<ut_protocol::api::project::ProjectFile>(raw).ok())
                    .and_then(|cfg| cfg.dirs.into_iter().find_map(|d| d.branch))
            });
            let resolved_branch = branch
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or(default_branch);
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
                branch: resolved_branch,
                worktree: worktree.unwrap_or(false),
            });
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
        } => {
            let (kind, seat_lane) = lane_exists(tx, lane)?;
            if kind == ThreadKind::Feishu {
                return Err(err(ErrorCode::Forbidden, "Feishu mirrors are read-only"));
            }
            if text.trim().is_empty() && attachments.is_empty() {
                return Err(err(ErrorCode::BadRequest, "empty message"));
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
                        ..InputPayload::default()
                    },
                    not_before: None,
                },
            )?;
            tx.prepare_cached("UPDATE lanes SET last_item_at = ?2 WHERE id = ?1")?
                .execute(params![lane.0, tx.now()])?;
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
            lane_exists(tx, lane)?;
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
        Command::RunStop { lane } => {
            lane_exists(tx, lane)?;
            let run = active_run(tx, &lane.0)?
                .ok_or_else(|| WErr::Api(Box::new(conflict("nothing is running", None))))?;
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
            tx.prepare_cached("UPDATE devices SET removed_at = ?2, removed_by = ?3 WHERE id = ?1")?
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
            let Some(url) = api.opts().invite_url.clone() else {
                return Err(err(
                    ErrorCode::Unavailable,
                    "no relay or loopback address configured for pairing links",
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
        Command::BlobPut { .. } | Command::OutboxAiRevise { .. } => {
            return Err(err(ErrorCode::BadRequest, "unexpected"));
        }
        // Approvals and outbox, projects and actions: owned by their packages (CommandHooks).
        other => match api.hooks().write_in_tx(tx, ctx, other) {
            Some(r) => r?,
            None => {
                return Err(err(
                    ErrorCode::Unavailable,
                    format!("{} is not available on this hub yet", command_name(other)),
                ));
            }
        },
    })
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
    },
}

fn build_outbox_revise_prompt(
    channel: ChannelKind,
    target_display: &str,
    body: &str,
    instruction: &str,
) -> String {
    let channel_label = match channel {
        ChannelKind::FeishuChat => "飞书群聊 (feishu_chat)",
        ChannelKind::FeishuDm => "飞书私聊 (feishu_dm)",
        ChannelKind::Email => "邮件 (email)",
        ChannelKind::GithubComment => "GitHub 评论 (github_comment)",
        ChannelKind::GitlabComment => "GitLab 评论 (gitlab_comment)",
    };
    format!(
        "请根据用户改稿指令重写以下待发送消息正文。\n\
         要求：\n\
         1. 只输出改写后的纯文本正文，不要附加解释、引号、前后缀或 Markdown 代码块。\n\
         2. 保持原意清晰准确，不要编造事实，不要包含任何内部 ID（如 ou_/oc_/om_）或 <at> 标签。\n\n\
         渠道：{channel_label}\n\
         发送目标：{target_display}\n\
         改稿指令：{instruction}\n\n\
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
                Ok(RevisePrecheck::Ready {
                    channel: row.channel,
                    target_display: row.target_display,
                    body: row.body,
                    instruction,
                })
            }
        })
        .await;

    let (channel, target_display, body, instruction) = match precheck {
        Ok(RevisePrecheck::Replay(ack)) => {
            api.hooks().after_commit(&committed_cmd);
            return Reply::Written(ack);
        }
        Ok(RevisePrecheck::Ready {
            channel,
            target_display,
            body,
            instruction,
        }) => (channel, target_display, body, instruction),
        Err(WErr::Api(e)) => return Reply::Error(*e),
        Err(WErr::Store(e)) => return Reply::Error(internal(e)),
    };

    let prompt = build_outbox_revise_prompt(channel, &target_display, &body, &instruction);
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
