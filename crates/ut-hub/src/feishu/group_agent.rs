//! Opt-in unattended Feishu group collaborator (`group_agents` in `ut-project.yaml`, Issue #507).
//!
//! Security invariants (never relaxed by an agent alone):
//! - Agents may write `group_agents` in `ut-project.yaml`, but activation requires an explicit
//!   owner click on a `kind = 'glance'` approval card (`what = 'group_agent_activation'`).
//! - Changing chat binding, trigger, `allowed_senders`, `outbound`, `cwd`, or `enabled` changes
//!   `spec_hash` and invalidates prior confirmation.
//! - Messages from `sender_kind == "bot"` are ignored (prevents self-trigger loops).
//! - Only allowlisted human senders can wake the worker; runs always enter with
//!   `OriginKind::Other` (`SelfScope::None`) on `feishu:chat:<chat_id>` (`RoleName::GroupWorker`)
//!   scoped to the project workdir.
//! - Short bursts are merged via `inputs.not_before` debounce, and per-hour run caps guard budget.

use std::path::Path;

use rusqlite::{OptionalExtension, params};
use serde_json::json;
use sha2::{Digest, Sha256};
use tracing::{debug, warn};
use ut_protocol::api::policy::{FEISHU_CHAT_LANE_PREFIX, MAIN_LANE_ID};
use ut_protocol::api::project::{GroupAgentSpec, GroupAgentTrigger, ProjectFile};
use ut_protocol::api::types::{Domain, LaneId, Origin, OriginKind, ProjectId, RoleName};
use ut_protocol::api::views::{
    ApprovalOption, ApprovalOptionKind, EntityKind, ThreadKind, WorkdirView,
};

use crate::feishu::ingest::IngestConfig;
use crate::feishu::message::IncomingMessage;
use crate::lane::{
    GROUP_SOURCE, InputKind, InputPayload, LaneError, LaneEvent, LaneSpec, ensure_lane, post_in_tx,
};
use crate::mcp::ConfirmOutcome;
use crate::store::ids::new_id;
use crate::store::{ChangeOp, StoreError, WriteTx};

pub const DEFAULT_DEBOUNCE_SECS: u32 = 8;
pub const DEFAULT_MAX_RUNS_PER_HOUR: u32 = 12;
const HOUR_MS: i64 = 3_600_000;

/// What happened when a live group message was checked against `group_agents`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupRouteOutcome {
    /// No enabled `group_agent` matched this chat, or sender/trigger did not match.
    Ignored,
    /// Matched an enabled `group_agent`, but owner has not yet approved its `glance` card.
    PendingConfirmation { card_raised: bool },
    /// Per-hour run cap reached on this group lane.
    BudgetExceeded,
    /// Routed onto `feishu:chat:<chat_id>` for `RoleName::GroupWorker`.
    Routed { lane: String },
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedGroupAgent {
    pub project_id: ProjectId,
    pub project_name: String,
    pub project_root: Option<String>,
    pub agent_id: String,
    pub chat_display: String,
    pub spec: GroupAgentSpec,
    pub spec_hash: String,
}

fn confirm_key(project_id: &ProjectId, agent_id: &str) -> String {
    format!("group_agent_confirmed:{}:{}", project_id.0, agent_id)
}

fn compute_spec_hash(project_id: &ProjectId, chat_ref: &str, spec: &GroupAgentSpec) -> String {
    let mut senders: Vec<String> = spec
        .allowed_senders
        .iter()
        .map(|s| s.trim().to_lowercase())
        .collect();
    senders.sort();
    let payload = json!({
        "v": 1,
        "project_id": project_id.0,
        "agent_id": spec.id,
        "chat_ref": chat_ref,
        "trigger": spec.trigger,
        "allowed_senders": senders,
        "outbound": spec.outbound.0,
        "cwd": spec.cwd.as_deref().map(str::trim),
        "debounce_secs": spec.debounce_secs.unwrap_or(DEFAULT_DEBOUNCE_SECS),
        "max_runs_per_hour": spec.max_runs_per_hour.unwrap_or(DEFAULT_MAX_RUNS_PER_HOUR),
        "enabled": spec.enabled,
    });
    let digest = Sha256::digest(payload.to_string().as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn resolve_chat_binding(
    tx: &WriteTx<'_>,
    project_id: &ProjectId,
    chat_display: &str,
) -> Result<Option<String>, StoreError> {
    let want = chat_display.trim();
    if want.is_empty() {
        return Ok(None);
    }
    let chat_ref: Option<String> = tx
        .prepare_cached(
            "SELECT ref FROM project_bindings
             WHERE project_id = ?1 AND kind = 'chat' AND trim(display) = ?2 AND ref IS NOT NULL
             LIMIT 1",
        )?
        .query_row(params![project_id.0, want], |r| r.get(0))
        .optional()?;
    Ok(chat_ref)
}

fn load_resolved_group_agent(
    tx: &WriteTx<'_>,
    project_id: &ProjectId,
    agent_id: &str,
) -> Result<Option<ResolvedGroupAgent>, StoreError> {
    let row: Option<(String, Option<String>, Option<String>)> = tx
        .prepare_cached(
            "SELECT name, root_path, config_json FROM projects
             WHERE id = ?1 AND archived_at IS NULL AND config_json IS NOT NULL",
        )?
        .query_row([&project_id.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((project_name, project_root, Some(cfg_json))) = row else {
        return Ok(None);
    };
    let Ok(file) = serde_json::from_str::<ProjectFile>(&cfg_json) else {
        return Ok(None);
    };
    let Some(spec) = file
        .group_agents
        .into_iter()
        .find(|g| g.id == agent_id && g.enabled)
    else {
        return Ok(None);
    };
    let Some(chat_ref) = resolve_chat_binding(tx, project_id, &spec.chat)? else {
        return Ok(None);
    };
    let chat_display = tx
        .prepare_cached("SELECT display FROM names WHERE kind = 'chat' AND ref = ?1")?
        .query_row([&chat_ref], |r| r.get::<_, String>(0))
        .optional()?
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| spec.chat.trim().to_owned());
    let spec_hash = compute_spec_hash(project_id, &chat_ref, &spec);
    Ok(Some(ResolvedGroupAgent {
        project_id: project_id.clone(),
        project_name,
        project_root,
        agent_id: spec.id.clone(),
        chat_display,
        spec,
        spec_hash,
    }))
}

fn find_for_chat(
    tx: &WriteTx<'_>,
    chat_ref: &str,
) -> Result<Option<ResolvedGroupAgent>, StoreError> {
    let candidates: Vec<(String, String, Option<String>, String, String)> = tx
        .prepare_cached(
            "SELECT DISTINCT p.id, p.name, p.root_path, p.config_json, b.display
             FROM project_bindings b
             JOIN projects p ON p.id = b.project_id AND p.archived_at IS NULL
             WHERE b.kind = 'chat' AND b.ref = ?1 AND p.config_json IS NOT NULL",
        )?
        .query_map([chat_ref], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;

    let mut matched = Vec::new();
    for (pid, pname, proot, cfg_json, bound_display) in candidates {
        let Ok(file) = serde_json::from_str::<ProjectFile>(&cfg_json) else {
            continue;
        };
        for spec in file.group_agents {
            if !spec.enabled {
                continue;
            }
            if spec.chat.trim() == bound_display.trim() {
                let project_id = ProjectId(pid.clone());
                let spec_hash = compute_spec_hash(&project_id, chat_ref, &spec);
                matched.push(ResolvedGroupAgent {
                    project_id,
                    project_name: pname.clone(),
                    project_root: proot.clone(),
                    agent_id: spec.id.clone(),
                    chat_display: bound_display.trim().to_owned(),
                    spec,
                    spec_hash,
                });
            }
        }
    }
    // Ambiguous chat claimed by multiple projects -> refuse to wake (fail closed).
    if matched.len() == 1 {
        Ok(matched.pop())
    } else {
        Ok(None)
    }
}

fn is_confirmed(tx: &WriteTx<'_>, r: &ResolvedGroupAgent) -> Result<bool, StoreError> {
    let raw: Option<String> = tx
        .prepare_cached("SELECT value_json FROM kv WHERE key = ?1")?
        .query_row([confirm_key(&r.project_id, &r.agent_id)], |row| row.get(0))
        .optional()?;
    let Some(raw) = raw else {
        return Ok(false);
    };
    let ok = serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|v| {
            v.get("spec_hash")
                .and_then(|h| h.as_str())
                .map(|h| h == r.spec_hash)
        })
        .unwrap_or(false);
    Ok(ok)
}

fn raise_activation_glance(
    tx: &WriteTx<'_>,
    r: &ResolvedGroupAgent,
) -> Result<(Option<String>, bool), StoreError> {
    let pending: Vec<(String, Option<String>)> = tx
        .prepare_cached(
            "SELECT id, json_extract(detail, '$.spec_hash') FROM approvals
             WHERE kind = 'glance' AND status = 'pending'
               AND json_valid(detail)
               AND json_extract(detail, '$.what') = 'group_agent_activation'
               AND json_extract(detail, '$.project_id') = ?1
               AND json_extract(detail, '$.agent_id') = ?2",
        )?
        .query_map(params![r.project_id.0, r.agent_id], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<Result<_, _>>()?;
    if let Some((id, _)) = pending
        .iter()
        .find(|(_, h)| h.as_deref() == Some(r.spec_hash.as_str()))
    {
        return Ok((Some(id.clone()), false));
    }

    let latest_decided: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT status, json_extract(detail, '$.spec_hash') FROM approvals
             WHERE kind = 'glance' AND status != 'pending'
               AND json_valid(detail)
               AND json_extract(detail, '$.what') = 'group_agent_activation'
               AND json_extract(detail, '$.project_id') = ?1
               AND json_extract(detail, '$.agent_id') = ?2
             ORDER BY COALESCE(decided_at, created_at) DESC, rowid DESC
             LIMIT 1",
            params![r.project_id.0, r.agent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if matches!(
        latest_decided.as_ref(),
        Some((st, Some(h))) if st == "rejected" && h == &r.spec_hash
    ) {
        let mut superseded = 0usize;
        for (old, _) in &pending {
            superseded += tx.execute(
                "UPDATE approvals SET status = 'superseded', superseded_by = NULL, decided_at = ?2
                 WHERE id = ?1 AND status = 'pending'",
                params![old, tx.now()],
            )?;
            tx.emit(EntityKind::Waiting, &format!("approval:{old}"), ChangeOp::Delete)?;
        }
        return Ok((None, superseded > 0));
    }

    let id = new_id("ap");
    let now = tx.now();
    let trigger_label = match r.spec.trigger {
        GroupAgentTrigger::OnMention => "仅 @机器人 时触发",
        GroupAgentTrigger::All => "白名单发言即触发（带防抖）",
    };
    let senders_label = r
        .spec
        .allowed_senders
        .iter()
        .map(|s| s.trim())
        .collect::<Vec<_>>()
        .join("、");
    let debounce = r.spec.debounce_secs.unwrap_or(DEFAULT_DEBOUNCE_SECS);
    let budget = r.spec.max_runs_per_hour.unwrap_or(DEFAULT_MAX_RUNS_PER_HOUR);
    let title = format!("确认开启群无人值守协作：{}", r.chat_display);
    let text = format!(
        "项目「{}」配置了群无人值守协作者（{}）：\n\
         - 目标群：{}\n\
         - 触发方式：{}\n\
         - 白名单发言人：{}\n\
         - 绑定机器人外发：{}\n\
         - 防抖 / 预算：{} 秒合并，每小时最多 {} 次\n\
         - 隔离底线：不读取 self/ 隐私，仅在项目目录内工作，忽略机器人自身发言。\n\
         确认后该群将按上述配置实时自动响应；修改任一项参数均须重新确认。",
        r.project_name,
        r.agent_id,
        r.chat_display,
        trigger_label,
        senders_label,
        r.spec.outbound.0,
        debounce,
        budget,
    );
    let detail = json!({
        "what": "group_agent_activation",
        "project_id": r.project_id.0,
        "agent_id": r.agent_id,
        "spec_hash": r.spec_hash,
        "text": text,
    })
    .to_string();
    let options = serde_json::to_string(&[
        ApprovalOption {
            id: "approve".into(),
            label: "允许开启".into(),
            kind: ApprovalOptionKind::Approve,
        },
        ApprovalOption {
            id: "reject".into(),
            label: "暂不开启".into(),
            kind: ApprovalOptionKind::Reject,
        },
    ])
    .unwrap_or_else(|_| "[]".to_owned());

    tx.execute(
        "INSERT INTO approvals(id, kind, status, origin_lane, title, detail, options_json, created_at)
         VALUES (?1, 'glance', 'pending', ?2, ?3, ?4, ?5, ?6)",
        params![id, MAIN_LANE_ID, title, detail, options, now],
    )?;

    for (old, _) in &pending {
        tx.execute(
            "UPDATE approvals SET status = 'superseded', superseded_by = ?2, decided_at = ?3
             WHERE id = ?1 AND status = 'pending'",
            params![old, id, now],
        )?;
        tx.emit(EntityKind::Waiting, &format!("approval:{old}"), ChangeOp::Delete)?;
    }
    tx.emit(
        EntityKind::Waiting,
        &format!("approval:{id}"),
        ChangeOp::Upsert,
    )?;
    Ok((Some(id), true))
}

/// Records the owner's approval of a `group_agent_activation` glance card.
pub fn confirm_group_agent(
    tx: &WriteTx<'_>,
    project_id: &ProjectId,
    agent_id: &str,
    spec_hash: &str,
) -> Result<ConfirmOutcome, StoreError> {
    let Some(current) = load_resolved_group_agent(tx, project_id, agent_id)? else {
        return Ok(ConfirmOutcome::Stale {
            superseded_by: None,
        });
    };
    if current.spec_hash != spec_hash {
        let (new_card, _) = raise_activation_glance(tx, &current)?;
        return Ok(ConfirmOutcome::Stale {
            superseded_by: new_card,
        });
    }
    tx.execute(
        "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
        params![
            confirm_key(project_id, agent_id),
            json!({ "spec_hash": spec_hash, "confirmed_at": tx.now() }).to_string(),
            tx.now(),
        ],
    )?;
    Ok(ConfirmOutcome::Confirmed)
}

/// Drops stale `group_agent_confirmed:<project_id>:*` kv rows and supersedes mismatched pending
/// `group_agent_activation` glance cards whenever `ut-project.yaml` or `project_bindings` changes.
pub fn reconcile_group_agent_confirmations(
    tx: &WriteTx<'_>,
    project_id: &ProjectId,
) -> Result<usize, StoreError> {
    let prefix = format!("group_agent_confirmed:{}:", project_id.0);
    let upper = format!("group_agent_confirmed:{};", project_id.0);
    let rows: Vec<(String, String)> = {
        let mut stmt =
            tx.prepare_cached("SELECT key, value_json FROM kv WHERE key >= ?1 AND key < ?2")?;
        let mapped = stmt.query_map(params![prefix, upper], |r| Ok((r.get(0)?, r.get(1)?)))?;
        mapped.collect::<Result<_, _>>()?
    };
    let pending_cards: Vec<(String, Option<String>, Option<String>)> = {
        let mut stmt = tx.prepare_cached(
            "SELECT id,
                    json_extract(detail, '$.agent_id'),
                    json_extract(detail, '$.spec_hash')
             FROM approvals
             WHERE kind = 'glance' AND status = 'pending'
               AND json_valid(detail)
               AND json_extract(detail, '$.what') = 'group_agent_activation'
               AND json_extract(detail, '$.project_id') = ?1",
        )?;
        let mapped = stmt.query_map(params![project_id.0], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        mapped.collect::<Result<_, _>>()?
    };

    if rows.is_empty() && pending_cards.is_empty() {
        return Ok(0);
    }

    for (key, value_json) in rows {
        let agent_id = key.strip_prefix(&prefix).unwrap_or("");
        let stored_hash = serde_json::from_str::<serde_json::Value>(&value_json)
            .ok()
            .and_then(|v| v.get("spec_hash").and_then(|h| h.as_str()).map(str::to_owned));
        let still_valid = match (
            stored_hash.as_deref(),
            load_resolved_group_agent(tx, project_id, agent_id)?,
        ) {
            (Some(h), Some(live)) => live.spec_hash == h,
            _ => false,
        };
        if !still_valid {
            tx.execute("DELETE FROM kv WHERE key = ?1", [key])?;
        }
    }

    let mut superseded = 0usize;
    let now = tx.now();
    for (card_id, agent_id, card_hash) in pending_cards {
        let still_valid = match (agent_id.as_deref(), card_hash.as_deref()) {
            (Some(aid), Some(h)) => load_resolved_group_agent(tx, project_id, aid)?
                .is_some_and(|live| live.spec_hash == h),
            _ => false,
        };
        if !still_valid {
            let n = tx.execute(
                "UPDATE approvals SET status = 'superseded', superseded_by = NULL, decided_at = ?2
                 WHERE id = ?1 AND status = 'pending'",
                params![card_id, now],
            )?;
            if n > 0 {
                superseded += n;
                tx.emit(
                    EntityKind::Waiting,
                    &format!("approval:{card_id}"),
                    ChangeOp::Delete,
                )?;
            }
        }
    }
    Ok(superseded)
}

fn sender_display_name(
    tx: &WriteTx<'_>,
    msg: &IncomingMessage,
) -> Result<Option<String>, StoreError> {
    let Some(sender_id) = msg.sender_id.as_deref() else {
        return Ok(None);
    };
    let display: Option<String> = tx
        .prepare_cached("SELECT display FROM names WHERE kind = 'person' AND ref = ?1")?
        .query_row([sender_id], |r| r.get(0))
        .optional()?;
    Ok(display.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()))
}

fn is_sender_allowed(
    spec: &GroupAgentSpec,
    sender_kind: &str,
    sender_display: Option<&str>,
) -> bool {
    let matches_name = sender_display.is_some_and(|disp| {
        let norm = disp.trim().to_lowercase();
        spec.allowed_senders
            .iter()
            .any(|a| a.trim().to_lowercase() == norm)
    });
    if matches_name {
        return true;
    }
    sender_kind == "owner"
        && spec
            .allowed_senders
            .iter()
            .any(|a| a.trim().eq_ignore_ascii_case("owner"))
}

fn trigger_matched(cfg: &IngestConfig, spec: &GroupAgentSpec, msg: &IncomingMessage) -> bool {
    match spec.trigger {
        GroupAgentTrigger::All => true,
        GroupAgentTrigger::OnMention => {
            if let Some(bot_id) = cfg.bot_open_id.as_deref()
                && msg
                    .mentions
                    .iter()
                    .any(|m| m.open_id.as_deref() == Some(bot_id))
            {
                return true;
            }
            if let Some(bot_name) = cfg.bot_name.as_deref().map(str::trim).filter(|s| !s.is_empty())
                && msg
                    .mentions
                    .iter()
                    .any(|m| m.name.trim().eq_ignore_ascii_case(bot_name))
            {
                return true;
            }
            false
        }
    }
}

fn effective_workdir(project_root: Option<&str>, cwd: Option<&str>) -> Option<WorkdirView> {
    let root = project_root?.trim();
    if root.is_empty() {
        return None;
    }
    let path = match cwd.map(str::trim).filter(|s| !s.is_empty() && *s != ".") {
        Some(rel) => Path::new(root).join(rel).to_string_lossy().into_owned(),
        None => root.to_owned(),
    };
    Some(WorkdirView {
        node: None,
        path,
        worktree: false,
        branch: None,
    })
}

/// Evaluates a live non-bot Feishu group message against confirmed `group_agents` and posts a
/// debounced, isolated (`OriginKind::Other` / `SelfScope::None`) input onto `feishu:chat:<chat_id>`.
pub(crate) fn maybe_route_group_message(
    tx: &WriteTx<'_>,
    cfg: &IngestConfig,
    msg: &IncomingMessage,
    message_row: i64,
    sender_kind: &str,
    text: &str,
) -> Result<GroupRouteOutcome, LaneError> {
    if sender_kind == "bot" {
        return Ok(GroupRouteOutcome::Ignored);
    }
    let Some(resolved) = find_for_chat(tx, &msg.chat_id)? else {
        return Ok(GroupRouteOutcome::Ignored);
    };

    if !is_confirmed(tx, &resolved)? {
        let (_, card_raised) = raise_activation_glance(tx, &resolved)?;
        debug!(
            project = %resolved.project_id.0,
            agent = %resolved.agent_id,
            card_raised,
            "group_agent matched but awaits owner glance confirmation"
        );
        return Ok(GroupRouteOutcome::PendingConfirmation { card_raised });
    }

    let sender_display = sender_display_name(tx, msg)?;
    if !is_sender_allowed(&resolved.spec, sender_kind, sender_display.as_deref()) {
        debug!(
            project = %resolved.project_id.0,
            agent = %resolved.agent_id,
            "group_agent ignored message from non-allowlisted sender"
        );
        return Ok(GroupRouteOutcome::Ignored);
    }

    if !trigger_matched(cfg, &resolved.spec, msg) {
        return Ok(GroupRouteOutcome::Ignored);
    }

    let lane_id = format!("{FEISHU_CHAT_LANE_PREFIX}{}", msg.chat_id);
    let now = tx.now();
    let max_runs = resolved
        .spec
        .max_runs_per_hour
        .unwrap_or(DEFAULT_MAX_RUNS_PER_HOUR) as i64;
    let recent_runs: i64 = tx
        .prepare_cached(
            "SELECT COUNT(*) FROM runs WHERE lane = ?1 AND started_at >= ?2",
        )?
        .query_row(params![lane_id, now - HOUR_MS], |r| r.get(0))?;
    if recent_runs >= max_runs {
        warn!(
            lane = %lane_id,
            recent_runs,
            max_runs,
            "group_agent hourly run budget reached; skipping wake"
        );
        return Ok(GroupRouteOutcome::BudgetExceeded);
    }

    let mut spec = LaneSpec::new(
        lane_id.clone(),
        ThreadKind::Feishu,
        Domain::Work,
        RoleName::GroupWorker,
    );
    spec.title = Some(format!("群协作 · {}", resolved.chat_display));
    spec.project_id = Some(resolved.project_id.clone());
    spec.workdir = effective_workdir(
        resolved.project_root.as_deref(),
        resolved.spec.cwd.as_deref(),
    );
    ensure_lane(tx, &spec)?;

    let sender_label = sender_display
        .clone()
        .unwrap_or_else(|| if sender_kind == "owner" { "Owner".into() } else { "成员".into() });
    let debounce_secs = resolved
        .spec
        .debounce_secs
        .unwrap_or(DEFAULT_DEBOUNCE_SECS) as i64;
    let not_before = (debounce_secs > 0).then_some(now + debounce_secs * 1000);
    let prompt_text = format!(
        "[群聊协作消息] 群：{} | 发言人：{}\n{}",
        resolved.chat_display, sender_label, text
    );
    let ev = LaneEvent {
        lane: LaneId(lane_id.clone()),
        kind: InputKind::Feishu,
        source: GROUP_SOURCE.to_owned(),
        source_msg_id: format!("group_msg:{message_row}"),
        origin: Origin {
            kind: OriginKind::Other,
            label: format!("群聊 · {} · {}", resolved.chat_display, sender_label),
        },
        device: None,
        payload: InputPayload {
            text: prompt_text,
            data: json!({
                "message_row": message_row,
                "feishu_msg_id": msg.message_id,
                "group_agent_id": resolved.agent_id,
                "outbound_id": resolved.spec.outbound.0,
                "chat_display": resolved.chat_display,
                "sender_display": sender_label,
                "notes": resolved.spec.notes,
            }),
            ..InputPayload::default()
        },
        not_before,
    };
    let _ = post_in_tx(tx, &ev)?;
    Ok(GroupRouteOutcome::Routed { lane: lane_id })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::project::parse_project;
    use crate::feishu::message::Mention;
    use crate::store::{Store, StoreOptions};
    use tempfile::TempDir;

    fn sample_yaml(senders: &str, trigger: &str, max_runs: u32) -> String {
        format!(
            r#"
version: 1
name: 港口排班助手
slug: harbor-roster
sources:
  - kind: feishu_chat
    id: team
    chat: 排班助手项目群
outbound:
  - as: bot
    id: team-bot
    channel: {{ kind: feishu_chat, chat: 排班助手项目群 }}
    confirm: false
group_agents:
  - id: roster-helper
    chat: 排班助手项目群
    trigger: {trigger}
    allowed_senders: [{senders}]
    outbound: team-bot
    debounce_secs: 6
    max_runs_per_hour: {max_runs}
    notes: 仅在项目目录协助改稿
"#
        )
    }

    fn make_msg(
        msg_id: &str,
        sender_id: &str,
        sender_type: &str,
        text: &str,
        mentions: Vec<Mention>,
    ) -> IncomingMessage {
        IncomingMessage {
            message_id: msg_id.into(),
            chat_id: "oc_demo_chat_1".into(),
            chat_type: Some("group".into()),
            thread_id: None,
            parent_id: None,
            root_id: None,
            sender_id: Some(sender_id.into()),
            sender_type: sender_type.into(),
            msg_type: "text".into(),
            content: json!({ "text": text }).to_string(),
            mentions,
            create_time_ms: 1_700_000_000_000,
        }
    }

    #[tokio::test]
    async fn group_agent_requires_glance_then_enforces_allowlist_trigger_debounce_and_budget() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let parsed = parse_project(&sample_yaml("Alice, Bob", "on_mention", 2)).unwrap();
        let cfg_json = serde_json::to_string(&parsed.file).unwrap();
        let root_str = dir.path().to_string_lossy().into_owned();

        store
            .write(move |tx| {
                let now = tx.now();
                tx.execute(
                    "INSERT INTO projects(id, slug, name, root_path, config_json, created_at, updated_at)
                     VALUES ('pj_demo', 'harbor-roster', '港口排班助手', ?1, ?2, ?3, ?3)",
                    params![root_str, cfg_json, now],
                )?;
                tx.execute(
                    "INSERT INTO names(kind, ref, display, updated_at) VALUES
                     ('chat', 'oc_demo_chat_1', '排班助手项目群', ?1),
                     ('person', 'ou_alice', 'Alice', ?1),
                     ('person', 'ou_mallory', 'Mallory', ?1)",
                    params![now],
                )?;
                tx.execute(
                    "INSERT INTO project_bindings(project_id, kind, display, ref, resolved_at)
                     VALUES ('pj_demo', 'chat', '排班助手项目群', 'oc_demo_chat_1', ?1)",
                    params![now],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();

        let ingest_cfg = IngestConfig {
            owner_open_id: Some("ou_owner".into()),
            owner_dm_chat: None,
            main_lane: MAIN_LANE_ID.into(),
            tz: None,
            bot_open_id: Some("ou_bot_helper".into()),
            bot_name: Some("排班助手Bot".into()),
        };

        let mention_bot = vec![Mention {
            key: "@_user_1".into(),
            open_id: Some("ou_bot_helper".into()),
            name: "排班助手Bot".into(),
        }];

        // 1. Before glance confirmation: raises ONE glance card, does NOT route.
        let m1 = make_msg("om_1", "ou_alice", "user", "@_user_1 帮我看下稿子", mention_bot.clone());
        let out1 = store
            .write({
                let cfg = ingest_cfg.clone();
                move |tx| maybe_route_group_message(tx, &cfg, &m1, 1, "known", "@排班助手Bot 帮我看下稿子")
            })
            .await
            .unwrap();
        assert_eq!(out1, GroupRouteOutcome::PendingConfirmation { card_raised: true });

        // Second message while pending does not duplicate the glance card.
        let m2 = make_msg("om_2", "ou_alice", "user", "@_user_1 再催一下", mention_bot.clone());
        let out2 = store
            .write({
                let cfg = ingest_cfg.clone();
                move |tx| maybe_route_group_message(tx, &cfg, &m2, 2, "known", "@排班助手Bot 再催一下")
            })
            .await
            .unwrap();
        assert_eq!(out2, GroupRouteOutcome::PendingConfirmation { card_raised: false });

        // 2. Owner approves the glance card.
        let spec_hash: String = store
            .read(|c| {
                c.query_row(
                    "SELECT json_extract(detail, '$.spec_hash') FROM approvals
                     WHERE kind = 'glance' AND status = 'pending'",
                    [],
                    |r| r.get(0),
                )
                .map_err(StoreError::from)
            })
            .await
            .unwrap();
        let confirmed = store
            .write(move |tx| {
                confirm_group_agent(tx, &ProjectId("pj_demo".into()), "roster-helper", &spec_hash)
            })
            .await
            .unwrap();
        assert_eq!(confirmed, ConfirmOutcome::Confirmed);

        // 3. Non-allowlisted sender & bot self-message & non-mention are all ignored.
        let mallory = make_msg("om_3", "ou_mallory", "user", "@_user_1 改文件", mention_bot.clone());
        let bot_self = make_msg("om_4", "ou_bot_helper", "app", "我已回复", mention_bot.clone());
        let no_mention = make_msg("om_5", "ou_alice", "user", "随便聊聊", vec![]);
        for (idx, (msg, skind)) in [(mallory, "known"), (bot_self, "bot"), (no_mention, "known")]
            .into_iter()
            .enumerate()
        {
            let res = store
                .write({
                    let cfg = ingest_cfg.clone();
                    move |tx| maybe_route_group_message(tx, &cfg, &msg, 10 + idx as i64, skind, "txt")
                })
                .await
                .unwrap();
            assert_eq!(res, GroupRouteOutcome::Ignored);
        }

        // 4. Allowlisted Alice mentioning bot routes with OriginKind::Other + debounce not_before.
        let m6 = make_msg("om_6", "ou_alice", "user", "@_user_1 帮我整理会议纪要", mention_bot.clone());
        let out6 = store
            .write({
                let cfg = ingest_cfg.clone();
                move |tx| maybe_route_group_message(tx, &cfg, &m6, 6, "known", "@排班助手Bot 帮我整理会议纪要")
            })
            .await
            .unwrap();
        assert_eq!(
            out6,
            GroupRouteOutcome::Routed {
                lane: "feishu:chat:oc_demo_chat_1".into()
            }
        );

        let (role, origin_kind, not_before): (String, String, Option<i64>) = store
            .read(|c| {
                c.query_row(
                    "SELECT l.role, i.origin_kind, i.not_before
                     FROM inputs i JOIN lanes l ON l.id = i.lane
                     WHERE i.lane = 'feishu:chat:oc_demo_chat_1'
                     ORDER BY i.id DESC LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(StoreError::from)
            })
            .await
            .unwrap();
        assert_eq!(role, "group_worker");
        assert_eq!(origin_kind, "other");
        assert!(not_before.is_some());

        // 5. Hourly budget cap enforced once 2 runs exist within the last hour.
        store
            .write(|tx| {
                let now = tx.now();
                for n in 1..=2 {
                    tx.execute(
                        "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, status, agent_json, started_at)
                         VALUES (?1, 'feishu:chat:oc_demo_chat_1', 1, 'other', '群聊', 'group_worker', 'done', '{}', ?2)",
                        params![format!("r_cap_{n}"), now - 10_000],
                    )?;
                }
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        let m7 = make_msg("om_7", "ou_alice", "user", "@_user_1 第三次", mention_bot.clone());
        let out7 = store
            .write({
                let cfg = ingest_cfg.clone();
                move |tx| maybe_route_group_message(tx, &cfg, &m7, 7, "known", "@排班助手Bot 第三次")
            })
            .await
            .unwrap();
        assert_eq!(out7, GroupRouteOutcome::BudgetExceeded);

        // 6. Changing allowed_senders invalidates confirmation on reconcile.
        let edited = parse_project(&sample_yaml("Alice, Bob, Charlie", "on_mention", 2)).unwrap();
        let edited_json = serde_json::to_string(&edited.file).unwrap();
        store
            .write(move |tx| {
                tx.execute(
                    "UPDATE projects SET config_json = ?1 WHERE id = 'pj_demo'",
                    [edited_json],
                )?;
                reconcile_group_agent_confirmations(tx, &ProjectId("pj_demo".into()))?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        let m8 = make_msg("om_8", "ou_alice", "user", "@_user_1 改配后", mention_bot);
        let out8 = store
            .write({
                let cfg = ingest_cfg;
                move |tx| maybe_route_group_message(tx, &cfg, &m8, 8, "known", "@排班助手Bot 改配后")
            })
            .await
            .unwrap();
        assert_eq!(out8, GroupRouteOutcome::PendingConfirmation { card_raised: true });
    }
}
