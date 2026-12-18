//! Outbox and send approvals (12 §3.3, §7.3 `ApprovalOutbox`; schema.md「外发」).
//!
//! - `untread.send` lands here as [`Outbox::enqueue`] (or [`port::OutboxPort`] inside the MCP layer's own
//!   transaction): one row in `outbox` with status `queued_unsent`, returned at once. The calling run keeps
//!   going; nothing has been sent.
//! - What the card shows is what goes out (底线 1): the target's display name is looked up here from
//!   `target_ref` (never taken from the caller) and locked into `content_hash`; a reply must point at a
//!   message in the target chat, and the card names its sender and quotes it; bare internal ids in the body
//!   are refused instead of being rewritten on the card only.
//! - Anything that needs confirming (everything as the owner and bot sends with `confirm`) also gets one
//!   `approvals(kind = send)` row. Approving locks `approved_hash = content_hash`; editing bumps the version,
//!   clears the lock and opens a new card (one approval id = one text; the old card is `superseded`).
//! - [`Outbox::decide`] records every click in `approval_actions` (`event_key` dedups Feishu's repeated
//!   events; the partial unique index lets one click per card take effect). Migration 3's triggers refuse
//!   any confirmed row past `approved` without an applied approve on its current version.
//! - [`sender::Sender`] is the only code that moves a row to `sending`, and only when the lock still matches.
//!
//! Every state change the originating lane should know about becomes an input on that lane through
//! [`crate::lane::post_in_tx`], so its next run sees the real status.

pub mod cards;
pub mod git_comment;
pub mod hooks;
pub mod lark_cli;
pub mod mentions;
pub mod port;
pub mod sender;
pub mod transport;

pub use hooks::OutboxHooks;

use std::collections::BTreeSet;
use std::sync::Arc;

use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use tracing::warn;
use ut_protocol::api::Decision;
use ut_protocol::api::policy::{outbox_preimage_v2, outbox_retryable};
use ut_protocol::api::types::{LaneId, Origin, OriginKind, OutboundId, ProjectId, RunId};
use ut_protocol::api::views::{
    ApprovalOption, ApprovalOptionKind, ApprovalStatus, ChannelKind, EntityKind, Identity,
    OutboxMeta, OutboxStatus, Preflight, PreflightCheck,
};

use crate::feishu::internal_id::{contains_internal_id, replace_internal_ids};
use crate::lane::{InputKind, InputPayload, LaneError, LaneEvent, note_side_effect, post_in_tx};
use crate::mcp::{ConfirmOutcome, confirm_outbound};
use crate::store::{ChangeOp, Store, StoreError, WriteTx, ids};

#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod resolve_tests;
#[cfg(test)]
pub(crate) mod tests;

#[derive(Debug, thiserror::Error)]
pub enum OutboxError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("invalid send request: {0}")]
    Invalid(String),
    #[error("outbox {0} not found")]
    NotFound(String),
    #[error("outbox {id} is {status}; it can no longer be edited")]
    NotEditable { id: String, status: String },
    /// The run that asked is no longer active (ended, fenced): nothing was queued.
    #[error("run {0} is no longer active; nothing was queued")]
    RunNotActive(String),
    /// The client acted on a version that is no longer the row's current one.
    #[error("outbox {id} is at version {current}; reload before acting on it")]
    StaleVersion { id: String, current: u32 },
}

impl From<rusqlite::Error> for OutboxError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Store(StoreError::Sqlite(e))
    }
}

impl From<serde_json::Error> for OutboxError {
    fn from(e: serde_json::Error) -> Self {
        Self::Store(StoreError::Json(e))
    }
}

impl From<LaneError> for OutboxError {
    fn from(e: LaneError) -> Self {
        match e {
            LaneError::Store(s) => Self::Store(s),
            other => Self::Invalid(other.to_string()),
        }
    }
}

/// snake_case name of a unit enum (the form every enum column stores).
pub(crate) fn tag<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v)
        .map(|s| s.trim_matches('"').to_owned())
        .unwrap_or_default()
}

pub(crate) fn parse_tag<T: serde::de::DeserializeOwned>(s: &str) -> Option<T> {
    serde_json::from_value(Value::String(s.to_owned())).ok()
}

/// `outbox.content_hash`: hex sha256 of the v2 preimage (target display name included, migration 3).
pub fn content_hash(
    identity: Identity,
    channel: ChannelKind,
    target_ref: &str,
    target_display: &str,
    meta: &OutboxMeta,
    body: &str,
) -> String {
    hex::encode(Sha256::digest(outbox_preimage_v2(
        identity,
        channel,
        target_ref,
        target_display,
        meta,
        body,
    )))
}

/// `lark-cli --idempotency-key` and the OpenAPI `uuid` take at most 50 characters. Longer keys (the MCP
/// layer's `mcp:<sha256>`) are hashed down; the same key always maps to the same channel key.
pub const CHANNEL_IDEM_MAX: usize = 50;

/// The key sent with the message. Version 1 uses the row key; later versions add `:v<n>` so an edited and
/// re-approved text is not dropped by the channel as a repeat of v1 (Feishu dedups on the key alone),
/// while retries of one version keep one key.
pub fn channel_idem_key(idem_key: &str, draft_version: u32) -> String {
    let raw = if draft_version <= 1 {
        idem_key.to_owned()
    } else {
        format!("{idem_key}:v{draft_version}")
    };
    if raw.len() <= CHANNEL_IDEM_MAX && raw.is_ascii() {
        return raw;
    }
    let h = hex::encode(Sha256::digest(raw.as_bytes()));
    format!("uth{}", &h[..CHANNEL_IDEM_MAX - 3])
}

/// What a run asks to send (`untread.send`). The display name is not part of it: the outbox looks it up.
#[derive(Debug, Clone)]
pub struct SendRequest {
    pub origin_lane: String,
    /// The run that asked. Counted as a side effect in the same transaction; an inactive run is refused.
    pub origin_run: Option<String>,
    pub origin: Origin,
    pub project_id: Option<String>,
    /// `ut-project.yaml` outbound id, if the send came through one.
    pub outbound_id: Option<String>,
    pub channel: ChannelKind,
    /// Internal id (`oc_…` / `ou_…` / address). Never leaves the hub.
    pub target_ref: String,
    pub identity: Identity,
    /// Only meaningful for `identity = bot`; owner sends are always confirmed (底线 1).
    pub confirm: bool,
    pub body: String,
    pub meta: OutboxMeta,
    /// Give up (status `expired`) if still unsent at this time.
    pub send_by: Option<i64>,
}

/// What `untread.send` returns. `status` is always `queued_unsent`: not sent yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SendReceipt {
    pub outbox_id: String,
    pub status: OutboxStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
}

impl SendReceipt {
    /// The MCP tool result. The note is there so the agent cannot read the receipt as "delivered".
    pub fn tool_result(&self) -> Value {
        json!({
            "outbox_id": self.outbox_id,
            "status": tag(&self.status),
            "note": if self.approval_id.is_some() {
                "已进发件箱，等本人批准后才会发出；现在还没发出，不要写「已通知」。批准、拒绝、发出或失败会作为事件回到这条线程。"
            } else {
                "已进发件箱，稍后由发件箱发出；现在还没发出，不要写「已通知」。发出或失败会作为事件回到这条线程。"
            },
        })
    }
}

/// Where a decision came from (`approval_actions.surface`, `approvals.decided_via`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Desktop,
    Android,
    Feishu,
}

impl Surface {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Android => "android",
            Self::Feishu => "feishu",
        }
    }
}

/// One click / answer on a card.
#[derive(Debug, Clone)]
pub struct Click {
    pub approval_id: String,
    pub surface: Surface,
    /// Device id, or the Feishu operator (already checked against the owner by the caller → `is_owner`).
    pub actor_ref: String,
    pub is_owner: bool,
    /// Feishu `event_id` / `<device>:<client_op_id>`: the same click delivered twice is recorded once.
    pub event_key: String,
    /// Version the card showed. A click on an older version does not take effect.
    pub draft_version: u32,
    pub decision: Decision,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotApplied {
    NotOwner,
    StaleVersion {
        current: u32,
    },
    AlreadyDecided(ApprovalStatus),
    /// The card does not offer this answer (e.g. `reply` on a send card).
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecideOutcome {
    /// This click took effect (on a new card when the click also edited the text).
    Applied {
        status: ApprovalStatus,
        outbox: Option<(String, OutboxStatus)>,
    },
    /// Same `event_key` already recorded; nothing changed.
    Duplicate,
    /// Recorded in `approval_actions` with `applied = 0`.
    NotApplied(NotApplied),
    UnknownApproval,
}

/// Who edited a draft (`outbox_revisions.by_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditBy {
    Agent,
    Patrol,
    Owner,
    /// Selecting a prior draft does not establish authorship of its words.
    Restore,
}

impl EditBy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Patrol => "patrol",
            Self::Owner => "owner",
            Self::Restore => "restore",
        }
    }
}

/// Counts for the「等你 N」view (README Q7): a confirm-needing send counts once, as its card; a send stuck
/// on auth counts separately.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WaitingCounts {
    pub approvals: u32,
    pub awaiting_auth: u32,
}

/// Invalidates in-run session approvals (`glance` / `ask`) that can no longer be answered by the
/// session that created them. Durable async approvals (`send` outbox confirmations, `plan`, `review`)
/// outlive the run that drafted them and must NOT be voided when the run ends.
/// `attempt = None` is a terminal run lifecycle change. With an attempt it is a session replacement.
pub(crate) fn invalidate_run_approvals(
    tx: &WriteTx<'_>,
    run_id: &str,
    attempt: Option<u32>,
    reason: &str,
) -> rusqlite::Result<usize> {
    let n = match attempt {
        Some(attempt) => tx.execute(
            "UPDATE approvals SET status = 'voided', decided_at = ?3
             WHERE run_id = ?1 AND status = 'pending' AND forwarded = 0
               AND kind IN ('glance', 'ask') AND attempt = ?2",
            params![run_id, attempt, tx.now()],
        )?,
        None => tx.execute(
            "UPDATE approvals SET status = 'voided', decided_at = ?2
             WHERE run_id = ?1 AND status = 'pending' AND forwarded = 0
               AND kind IN ('glance', 'ask')",
            params![run_id, tx.now()],
        )?,
    };
    if n > 0 {
        tracing::debug!(
            run = run_id,
            reason,
            count = n,
            "invalidated pending session approvals"
        );
    }
    Ok(n)
}

/// Startup self-heal: restores `kind = 'send'` approvals that were wrongly marked `voided` by an
/// earlier version of `invalidate_run_approvals` when their drafting run ended, provided the linked
/// outbox row is still `queued_unsent` and no decision was ever applied.
pub(crate) fn heal_voided_send_approvals_in_tx(tx: &WriteTx<'_>) -> rusqlite::Result<usize> {
    let ids: Vec<String> = tx
        .prepare_cached(
            "SELECT a.id FROM approvals a
             JOIN outbox o ON o.id = a.outbox_id AND o.approval_id = a.id
             WHERE a.kind = 'send'
               AND a.status = 'voided'
               AND o.status = 'queued_unsent'
               AND NOT EXISTS (
                   SELECT 1 FROM approval_actions x
                   WHERE x.approval_id = a.id AND x.applied = 1
               )",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in &ids {
        tx.prepare_cached(
            "UPDATE approvals SET status = 'pending', decided_at = NULL WHERE id = ?1",
        )?
        .execute([id])?;
        tx.emit(
            ut_protocol::api::views::EntityKind::Waiting,
            &format!("approval:{id}"),
            crate::store::ChangeOp::Upsert,
        )?;
    }
    Ok(ids.len())
}

pub fn waiting_counts(conn: &rusqlite::Connection) -> rusqlite::Result<WaitingCounts> {
    let approvals: u32 = conn.query_row(
        "SELECT count(*) FROM approvals WHERE status = 'pending'",
        [],
        |r| r.get(0),
    )?;
    let awaiting_auth: u32 = conn.query_row(
        "SELECT count(*) FROM outbox WHERE status = 'awaiting_auth'",
        [],
        |r| r.get(0),
    )?;
    Ok(WaitingCounts {
        approvals,
        awaiting_auth,
    })
}

/// Shared handle over the store. Cheap to clone.
#[derive(Clone)]
pub struct Outbox {
    store: Store,
    /// Something about a card changed (new card, decision, send result): the Feishu card loop re-syncs.
    cards: Arc<Notify>,
    /// Something may be ready to send (a no-confirm draft, an approval, a retry): the sender runs a pass
    /// now instead of at its next tick. One per outbox, so every path that commits a sendable row (MCP,
    /// card clicks, client commands) wakes the same sender.
    sender: Arc<Notify>,
    /// The owner's Feishu `open_id` (`people.yaml`): what `owner` / `self` / `本人` address in a send.
    owner_ref: Option<Arc<str>>,
}

impl std::fmt::Debug for Outbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Outbox").finish_non_exhaustive()
    }
}

/// An event for the lane that asked to send, through the lane module's single posting entry. Keyed so
/// re-running the same transition cannot add it twice. `text` is for people (and the agent); the rest
/// goes in `data`. `wake = false` posts a passive note ([`InputPayload::passive`]): kept on the lane and
/// seen by its next run, but it starts none ([`wakes_agent`]). Returns `false` for a duplicate or a lane
/// that no longer exists (logged: a missing status event is not a safety problem, a failed send
/// transaction would be).
pub(crate) fn lane_event(
    tx: &WriteTx<'_>,
    lane: &str,
    key: &str,
    kind: InputKind,
    text: String,
    data: Value,
    wake: bool,
) -> Result<bool, OutboxError> {
    let ev = LaneEvent {
        lane: LaneId(lane.to_owned()),
        kind,
        source: "outbox".into(),
        source_msg_id: key.to_owned(),
        origin: Origin {
            kind: OriginKind::System,
            label: "发件箱".into(),
        },
        device: None,
        payload: InputPayload {
            text,
            data,
            passive: !wake,
            ..InputPayload::default()
        },
        not_before: None,
    };
    match post_in_tx(tx, &ev) {
        Ok(p) => Ok(!p.duplicate),
        Err(LaneError::UnknownLane(l)) => {
            warn!(lane = %l.0, key, "outbox event for a lane that does not exist; dropped");
            Ok(false)
        }
        Err(e) => Err(e.into()),
    }
}

/// Whether a status change needs the agent to act, so it starts a run on the lane that asked to send.
/// Routine progress (approved, sent, the owner handled it) is only recorded: the next run sees it, and the
/// outbox and its card show it meanwhile. Live 12-10, each such wake-up was a full ~16 s agent turn that
/// only re-read the waiting list and held the main lane while the owner's next message queued behind it.
/// Failures, expiry, an unclear result, an auth problem, and a rejection that says why still wake it.
pub(crate) fn wakes_agent(status: OutboxStatus, reason: Option<&str>) -> bool {
    match status {
        OutboxStatus::Failed
        | OutboxStatus::AwaitingAuth
        | OutboxStatus::Expired
        | OutboxStatus::Unknown => true,
        OutboxStatus::Rejected => reason.is_some_and(|r| !r.trim().is_empty()),
        OutboxStatus::QueuedUnsent
        | OutboxStatus::Approved
        | OutboxStatus::Sending
        | OutboxStatus::Sent
        | OutboxStatus::Invalidated => false,
    }
}

/// One line for the lane: what happened to the send, in words.
pub(crate) fn status_text(status: OutboxStatus, target: &str) -> String {
    let what = match status {
        OutboxStatus::QueuedUnsent => "已回到发件箱，等批准",
        OutboxStatus::Approved => "已批准，等发送器发出（还没发出）",
        OutboxStatus::Rejected => "被拒绝，不发",
        OutboxStatus::Sending => "正在发出",
        OutboxStatus::Sent => "已发出",
        OutboxStatus::Failed => "发送失败，没有发出",
        OutboxStatus::AwaitingAuth => "因授权问题暂未发出，授权恢复后补发",
        OutboxStatus::Expired => "到期未发，已放弃",
        OutboxStatus::Unknown => "不确定是否已发出，需要本人到目标处确认",
        OutboxStatus::Invalidated => "已作废（本人已亲自处理）",
    };
    format!("发到「{target}」的消息{what}")
}

fn send_options() -> Vec<ApprovalOption> {
    vec![
        ApprovalOption {
            id: "approve".into(),
            label: "批准并发出".into(),
            kind: ApprovalOptionKind::Approve,
        },
        ApprovalOption {
            id: "reject".into(),
            label: "不发".into(),
            kind: ApprovalOptionKind::Reject,
        },
    ]
}

/// Card title: who sends, and whether it goes to a group or one person (a group and a person can share a
/// name; the title must not leave that open).
pub(crate) fn approval_title(
    identity: Identity,
    channel: ChannelKind,
    target_display: &str,
) -> String {
    let who = match identity {
        Identity::Owner => "以你的名义",
        Identity::Bot => "以机器人名义",
    };
    let place = match channel {
        ChannelKind::FeishuChat => format!("发到群「{target_display}」"),
        ChannelKind::FeishuDm => format!("私聊发给「{target_display}」"),
        ChannelKind::Email => format!("发邮件给「{target_display}」"),
        ChannelKind::GithubComment | ChannelKind::GitlabComment => {
            format!("评论到「{target_display}」")
        }
    };
    format!("{who}{place}")
}

/// The message a send replies to, as the card shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReplyContext {
    pub sender: String,
    pub excerpt: String,
}

const REPLY_EXCERPT_CHARS: usize = 80;

/// Card detail: header lines (subject, cc, reply context, mentions, card header/summary), then the exact body.
pub(crate) fn approval_detail(
    meta: &OutboxMeta,
    reply: Option<&ReplyContext>,
    body: &str,
) -> String {
    let mut d = String::new();
    if let Some(s) = &meta.subject {
        d.push_str(&format!("主题：{s}\n"));
    }
    if !meta.cc.is_empty() {
        d.push_str(&format!("抄送：{}\n", meta.cc.join("、")));
    }
    if let Some(r) = reply {
        d.push_str(&format!("回复 {} 的消息：「{}」\n", r.sender, r.excerpt));
    }
    if !meta.mentions.is_empty() {
        let formatted: Vec<String> = meta
            .mentions
            .iter()
            .map(|m| format!("@{}", m.trim().trim_start_matches('@')))
            .filter(|m| m.len() > 1)
            .collect();
        if !formatted.is_empty() {
            d.push_str(&format!("将真实 @ 提醒：{}\n", formatted.join("、")));
        }
    }
    if let Some(card) = &meta.feishu_card {
        let mut head = format!("飞书卡片：{}", card.header.trim());
        if let Some(tag) = card.tag.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            head.push_str(&format!(" [{tag}]"));
        }
        d.push_str(&head);
        d.push('\n');
        if let Some(sub) = card
            .subtitle
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            d.push_str(&format!("副标题：{sub}\n"));
        }
    }
    if !meta.attachments.is_empty() {
        let names: Vec<&str> = meta
            .attachments
            .iter()
            .map(|a| a.name.trim())
            .filter(|n| !n.is_empty())
            .collect();
        if !names.is_empty() {
            d.push_str(&format!("附件：{}\n", names.join("、")));
        }
    }
    if !d.is_empty() {
        d.push('\n');
    }
    d.push_str(body);
    d
}

pub(crate) fn names_kind(channel: ChannelKind) -> Option<&'static str> {
    match channel {
        ChannelKind::FeishuChat => Some("chat"),
        ChannelKind::FeishuDm => Some("person"),
        // The address / comment location is itself readable and is exactly where it goes.
        ChannelKind::Email | ChannelKind::GithubComment | ChannelKind::GitlabComment => None,
    }
}

/// The name the card shows for `target_ref`, looked up here (never the caller's word for it): the
/// live name from `names` comes first, with a differing `project_bindings` name shown alongside as
/// `实时名（绑定名）`; `project_bindings` is the fallback when `names` has no entry (including when
/// `project_id` is `None`, matching `port::resolve_target`). No name → refused, so a card can never
/// say one group while the row points at another.
pub(crate) fn resolve_target_display(
    conn: &rusqlite::Connection,
    project_id: Option<&str>,
    channel: ChannelKind,
    target_ref: &str,
) -> Result<String, OutboxError> {
    let Some(kind) = names_kind(channel) else {
        return Ok(target_ref.trim().to_owned());
    };
    let valid = |d: String| {
        let d = d.trim().to_owned();
        (!d.is_empty() && !contains_internal_id(&d)).then_some(d)
    };
    let live: Option<String> = conn
        .prepare_cached("SELECT display FROM names WHERE kind = ?1 AND ref = ?2")?
        .query_row(params![kind, target_ref], |r| r.get(0))
        .optional()?
        .and_then(valid);
    let bound_any = || -> rusqlite::Result<Option<String>> {
        Ok(conn
            .prepare_cached(
                "SELECT display FROM project_bindings WHERE kind = ?1 AND ref = ?2
                 ORDER BY resolved_at DESC LIMIT 1",
            )?
            .query_row(params![kind, target_ref], |r| r.get(0))
            .optional()?
            .and_then(valid))
    };
    let bound: Option<String> = match project_id {
        Some(p) => {
            let scoped = conn
                .prepare_cached(
                    "SELECT display FROM project_bindings WHERE project_id = ?1 AND kind = ?2 AND ref = ?3
                     ORDER BY resolved_at DESC LIMIT 1",
                )?
                .query_row(params![p, kind, target_ref], |r| r.get(0))
                .optional()?
                .and_then(valid);
            match scoped {
                Some(b) => Some(b),
                None if live.is_none() => bound_any()?,
                None => None,
            }
        }
        None => bound_any()?,
    };
    let ambiguous = |name: &str| -> rusqlite::Result<bool> {
        Ok(refs_named(conn, kind, name)?
            .iter()
            .any(|r| r != target_ref))
    };
    let display = match (live, bound) {
        (Some(l), Some(b)) if l != b => {
            if ambiguous(&l)? && ambiguous(&b)? {
                return Err(OutboxError::Invalid(format!(
                    "「{l}」names more than one {kind}; the card could not tell them apart. Rename one or bind the right one in ut-project.yaml under another name"
                )));
            }
            let combined = format!("{l}（{b}）");
            if ambiguous(&combined)? {
                return Err(OutboxError::Invalid(format!(
                    "「{combined}」names more than one {kind}; the card could not tell them apart. Rename one or bind the right one in ut-project.yaml under another name"
                )));
            }
            combined
        }
        (Some(d), _) | (None, Some(d)) => {
            if ambiguous(&d)? {
                return Err(OutboxError::Invalid(format!(
                    "「{d}」names more than one {kind}; the card could not tell them apart. Rename one or bind the right one in ut-project.yaml under another name"
                )));
            }
            d
        }
        (None, None) => {
            return Err(OutboxError::Invalid(format!(
                "the hub knows no name for this {kind} yet, and the approval card must show who it goes to; address it by its Feishu name, or ask the owner to bind it in ut-project.yaml"
            )));
        }
    };
    Ok(display)
}

/// Every internal id the name cache or a project binding knows under `display` (one `kind`),
/// compared after trimming surrounding whitespace so `"全员群"` and `"全员群 "` are treated alike.
pub(crate) fn refs_named(
    conn: &rusqlite::Connection,
    kind: &str,
    display: &str,
) -> rusqlite::Result<Vec<String>> {
    let target = display.trim();
    if target.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare_cached(
        "SELECT ref, display FROM names WHERE kind = ?1
         UNION ALL SELECT ref, display FROM project_bindings WHERE kind = ?1",
    )?;
    let mut out = BTreeSet::new();
    let mut rows = stmt.query([kind])?;
    while let Some(row) = rows.next()? {
        let r: String = row.get(0)?;
        let d: String = row.get(1)?;
        if d.trim() == target {
            out.insert(r);
        }
    }
    Ok(out.into_iter().collect())
}

/// Name shown for the owner when `people.yaml` has no `owner.name`.
pub const OWNER_FALLBACK_NAME: &str = "本人";

/// Puts the owner in the name cache so a send to them resolves on a fresh database (nothing else
/// would: Feishu events carry no sender names). A configured `owner.name` wins over what the cache
/// holds; without one, [`OWNER_FALLBACK_NAME`] only fills a gap and never overwrites a learned name.
pub fn seed_owner_name(
    tx: &WriteTx<'_>,
    open_id: &str,
    name: Option<&str>,
) -> rusqlite::Result<()> {
    let open_id = open_id.trim();
    if open_id.is_empty() {
        return Ok(());
    }
    let now = tx.now();
    match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => crate::feishu::ingest::upsert_name(tx, "person", open_id, n, now),
        None => tx
            .prepare_cached(
                "INSERT INTO names(kind, ref, display, updated_at) VALUES ('person', ?1, ?2, ?3)
                 ON CONFLICT(kind, ref) DO NOTHING",
            )?
            .execute(params![open_id, OWNER_FALLBACK_NAME, now])
            .map(drop),
    }
}

/// Up to `limit` names an agent can use as a target of `kind`, most recently seen first: the lane's
/// project bindings always, the whole name cache only when `all` (the cache spans the owner's own
/// chats, which a group or workbench run must not learn about from an error message).
pub(crate) fn known_target_names(
    conn: &rusqlite::Connection,
    kind: &str,
    project_id: Option<&str>,
    all: bool,
    limit: usize,
) -> rusqlite::Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |d: String| {
        let d = d.trim().to_owned();
        if !d.is_empty() && !contains_internal_id(&d) && !out.contains(&d) {
            out.push(d);
        }
    };
    if let Some(p) = project_id {
        let mut st = conn.prepare_cached(
            "SELECT display FROM project_bindings WHERE project_id = ?1 AND kind = ?2
             ORDER BY resolved_at DESC",
        )?;
        for d in st.query_map(params![p, kind], |r| r.get::<_, String>(0))? {
            push(d?);
        }
    }
    if all {
        let mut st = conn.prepare_cached(
            "SELECT display FROM names WHERE kind = ?1 ORDER BY updated_at DESC, display",
        )?;
        for d in st.query_map([kind], |r| r.get::<_, String>(0))? {
            push(d?);
        }
    }
    out.truncate(limit);
    Ok(out)
}

fn person_name(conn: &rusqlite::Connection, id: &str) -> rusqlite::Result<Option<String>> {
    Ok(conn
        .prepare_cached("SELECT display FROM names WHERE kind = 'person' AND ref = ?1")?
        .query_row([id], |r| r.get::<_, String>(0))
        .optional()?
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty()))
}

/// Checks `meta.reply_to` against `target_ref` and builds what the card shows about it. The transport
/// replies by message id alone, so the message must be in the target chat (DM: from the target person),
/// or the card would name one place while the reply lands in another.
pub(crate) fn reply_context(
    conn: &rusqlite::Connection,
    channel: ChannelKind,
    target_ref: &str,
    meta: &OutboxMeta,
) -> Result<Option<ReplyContext>, OutboxError> {
    if matches!(
        channel,
        ChannelKind::GithubComment | ChannelKind::GitlabComment
    ) {
        // Validate both target and issue/PR/MR number at enqueue time (even when `reply_to` is
        // omitted) so a bare repo target without `#N` / `mr!N` fails loudly up front.
        git_comment::validate_comment_target(channel, target_ref, meta.reply_to.as_deref())
            .map_err(OutboxError::Invalid)?;
        return Ok(None);
    }
    let Some(reply_to) = meta.reply_to.as_deref() else {
        return Ok(None);
    };
    if !matches!(channel, ChannelKind::FeishuChat | ChannelKind::FeishuDm) {
        return Err(OutboxError::Invalid(
            "reply_to is only supported for Feishu and GitHub/GitLab comment messages".into(),
        ));
    }
    let row: Option<(String, String, String, String, Option<String>)> = conn
        .prepare_cached(
            "SELECT chat_ref, sender_ref, sender_kind, text, json_extract(media_json, '$.chat_type')
             FROM messages WHERE surface = 'feishu' AND msg_ref = ?1",
        )?
        .query_row([reply_to], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()?;
    let Some((chat_ref, sender_ref, sender_kind, text, chat_type)) = row else {
        return Err(OutboxError::Invalid(
            "reply_to is not a stored message; cannot show what is being replied to".into(),
        ));
    };
    let same_place = match channel {
        ChannelKind::FeishuChat => chat_ref == target_ref,
        _ => chat_type.as_deref() == Some("p2p") && sender_ref == target_ref,
    };
    if !same_place {
        return Err(OutboxError::Invalid(
            "reply_to is not a message in the target chat".into(),
        ));
    }
    let sender = if sender_kind == "owner" {
        "你".to_owned()
    } else {
        person_name(conn, &sender_ref)?.unwrap_or_else(|| "（未解析的发送人）".to_owned())
    };
    let mut names = conn.prepare_cached("SELECT display FROM names WHERE ref = ?1 LIMIT 1")?;
    let text = replace_internal_ids(
        &text,
        |id| names.query_row([id], |r| r.get::<_, String>(0)).ok(),
        "（未解析的对象）",
    );
    let excerpt = match text.char_indices().nth(REPLY_EXCERPT_CHARS) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text,
    };
    Ok(Some(ReplyContext {
        sender,
        excerpt: excerpt.replace('\n', " "),
    }))
}

/// The card shows the body as it will be sent; a bare internal id there would either leak onto the
/// owner's screen or (if the card replaced it with a name) show something other than what is sent.
fn check_text(what: &str, text: &str) -> Result<(), OutboxError> {
    if contains_internal_id(text) {
        return Err(OutboxError::Invalid(format!(
            "{what} contains an internal id; write the person's or group's name instead"
        )));
    }
    if contains_at_tag(text) {
        return Err(OutboxError::Invalid(format!(
            "{what} contains an <at> tag; the card would show the tag while Feishu notifies people (even everyone)"
        )));
    }
    Ok(())
}

/// `<at user_id="…">` (any case, any attribute or none): Feishu turns it into a mention, so the card's
/// plain text would not be what recipients get.
pub(crate) fn contains_at_tag(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.match_indices("<at").any(|(i, m)| {
        lower[i + m.len()..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || c == '>' || c == '/')
    })
}

/// Whether `meta` or `body` contains an `@all` / `@所有人` / `@全体成员` mention (outside emails and
/// code blocks). Used to enforce owner approval (`confirm_required = true`) on group broadcasts.
pub(crate) fn requests_at_all_mention(meta: &OutboxMeta, body: &str) -> bool {
    if meta.mentions.iter().any(|m| mentions::is_at_all_name(m)) {
        return true;
    }
    if mentions::contains_at_all_mention(body) {
        return true;
    }
    if let Some(card) = &meta.feishu_card {
        if card
            .fields
            .iter()
            .any(|f| mentions::contains_at_all_mention(&f.value))
        {
            return true;
        }
        if card
            .sections
            .iter()
            .any(|s| mentions::contains_at_all_mention(&s.markdown))
        {
            return true;
        }
    }
    false
}

fn validate_action_url(url: &str) -> Result<(), OutboxError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(OutboxError::Invalid(
            "feishu_card.action.url contains control characters or whitespace".into(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("https://") && !lower.starts_with("http://") {
        return Err(OutboxError::Invalid(
            "feishu_card.action.url must start with https:// or http://".into(),
        ));
    }
    if contains_internal_id(trimmed) {
        return Err(OutboxError::Invalid(
            "feishu_card.action.url contains an internal id".into(),
        ));
    }
    Ok(())
}

/// Resolves every explicit display name in `meta.mentions` to a verified Feishu target (`ou_...`,
/// or `all` in a group chat), preferring current target chat members before global contacts.
pub(crate) fn resolve_mentions_in_tx(
    conn: &rusqlite::Connection,
    channel: ChannelKind,
    target_ref: &str,
    mentions_list: &[String],
) -> Result<Vec<transport::ResolvedMention>, OutboxError> {
    let catalog = mentions::collect_mention_catalog_in_tx(conn, channel, target_ref)?;
    let mut seen = BTreeSet::new();
    let mut resolved = Vec::new();
    for raw in mentions_list {
        let name = raw.trim().trim_start_matches('@').trim();
        if name.is_empty() {
            return Err(OutboxError::Invalid("mentions contains an empty name".into()));
        }
        check_text("mentions", name)?;
        check_single_line("mentions", name)?;
        if mentions::is_at_all_name(name) {
            if channel != ChannelKind::FeishuChat {
                return Err(OutboxError::Invalid(
                    "mentions 中的 @all 仅允许用于飞书群聊".into(),
                ));
            }
            if seen.insert("all".to_owned()) {
                resolved.push(transport::ResolvedMention {
                    display: "all".to_owned(),
                    open_id: "all".to_owned(),
                });
            }
            continue;
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            continue;
        }
        match mentions::resolve_explicit_mention_in_catalog(name, &catalog) {
            mentions::ExplicitMentionLookup::Found(m) => resolved.push(m),
            mentions::ExplicitMentionLookup::NotFound => {
                // Fallback to exact `refs_named` check so any non-`ou_` binding gets a clear error.
                let refs = refs_named(conn, "person", name)?;
                match refs.as_slice() {
                    [id] if !mentions::is_valid_user_open_id(id) => {
                        return Err(OutboxError::Invalid(format!(
                            "@提醒成员「{name}」绑定的标识非飞书用户 open_id，已拒绝"
                        )));
                    }
                    [id] => resolved.push(transport::ResolvedMention {
                        display: name.to_owned(),
                        open_id: id.clone(),
                    }),
                    [] => {
                        return Err(OutboxError::Invalid(format!(
                            "无法解析 @提醒成员「{name}」：请确认该成员已在飞书通讯录或历史群聊中出现"
                        )));
                    }
                    _ => {
                        return Err(OutboxError::Invalid(format!(
                            "@提醒成员「{name}」匹配到多位同名联系人，已拒绝猜测"
                        )));
                    }
                }
            }
            mentions::ExplicitMentionLookup::Ambiguous => {
                return Err(OutboxError::Invalid(format!(
                    "@提醒成员「{name}」匹配到多位同名联系人，已拒绝猜测"
                )));
            }
        }
    }
    Ok(resolved)
}

fn check_single_line(what: &str, text: &str) -> Result<(), OutboxError> {
    if text.chars().any(char::is_control) {
        return Err(OutboxError::Invalid(format!(
            "{what} contains control characters"
        )));
    }
    Ok(())
}

pub(crate) fn meta_contains_internal_id(meta: &OutboxMeta) -> bool {
    if meta.subject.as_deref().is_some_and(contains_internal_id) {
        return true;
    }
    if meta.cc.iter().any(|c| contains_internal_id(c)) {
        return true;
    }
    if meta.mentions.iter().any(|m| contains_internal_id(m)) {
        return true;
    }
    if let Some(card) = &meta.feishu_card
        && (contains_internal_id(&card.header)
            || card.subtitle.as_deref().is_some_and(contains_internal_id)
            || card.tag.as_deref().is_some_and(contains_internal_id)
            || card.tone.as_deref().is_some_and(contains_internal_id)
            || card.note.as_deref().is_some_and(contains_internal_id)
            || card.metrics.iter().any(|m| {
                contains_internal_id(&m.label)
                    || contains_internal_id(&m.value)
                    || m.hint.as_deref().is_some_and(contains_internal_id)
                    || m.tone.as_deref().is_some_and(contains_internal_id)
            })
            || card
                .fields
                .iter()
                .any(|f| contains_internal_id(&f.label) || contains_internal_id(&f.value))
            || card.sections.iter().any(|s| {
                s.title.as_deref().is_some_and(contains_internal_id)
                    || contains_internal_id(&s.markdown)
                    || s.tone.as_deref().is_some_and(contains_internal_id)
            })
            || card.actions.iter().any(|a| {
                contains_internal_id(&a.label)
                    || a.url.as_deref().is_some_and(contains_internal_id)
            }))
    {
        return true;
    }
    false
}

fn validate_content(
    channel: ChannelKind,
    meta: &OutboxMeta,
    body: &str,
) -> Result<(), OutboxError> {
    if body.trim().is_empty() {
        return Err(OutboxError::Invalid("body is empty".into()));
    }
    if channel != ChannelKind::Email && (meta.subject.is_some() || !meta.cc.is_empty()) {
        return Err(OutboxError::Invalid(
            "subject and cc are only supported for email".into(),
        ));
    }
    if !meta.mentions.is_empty() {
        if !matches!(channel, ChannelKind::FeishuChat | ChannelKind::FeishuDm) {
            return Err(OutboxError::Invalid(
                "mentions is only supported for Feishu channels".into(),
            ));
        }
        for mention in &meta.mentions {
            let trimmed = mention.trim().trim_start_matches('@').trim();
            if trimmed.is_empty() {
                return Err(OutboxError::Invalid("mentions contains an empty name".into()));
            }
            if mentions::is_at_all_name(trimmed) && channel != ChannelKind::FeishuChat {
                return Err(OutboxError::Invalid(
                    "mentions 中的 @all 仅允许用于飞书群聊".into(),
                ));
            }
            check_text("mentions", trimmed)?;
            check_single_line("mentions", trimmed)?;
        }
    }
    if let Some(card) = &meta.feishu_card {
        if !matches!(channel, ChannelKind::FeishuChat | ChannelKind::FeishuDm) {
            return Err(OutboxError::Invalid(
                "feishu_card is only supported for Feishu channels".into(),
            ));
        }
        if card.header.trim().is_empty() {
            return Err(OutboxError::Invalid("feishu_card.header is empty".into()));
        }
        check_text("feishu_card.header", &card.header)?;
        if let Some(subtitle) = &card.subtitle {
            check_text("feishu_card.subtitle", subtitle)?;
        }
        if let Some(tag) = &card.tag {
            check_text("feishu_card.tag", tag)?;
        }
        if let Some(tone) = &card.tone {
            check_text("feishu_card.tone", tone)?;
        }
        if let Some(note) = &card.note {
            check_text("feishu_card.note", note)?;
        }
        for metric in &card.metrics {
            check_text("feishu_card.metric.label", &metric.label)?;
            check_text("feishu_card.metric.value", &metric.value)?;
            if let Some(hint) = &metric.hint {
                check_text("feishu_card.metric.hint", hint)?;
            }
            if let Some(tone) = &metric.tone {
                check_text("feishu_card.metric.tone", tone)?;
            }
        }
        for field in &card.fields {
            check_text("feishu_card.field.label", &field.label)?;
            check_text("feishu_card.field.value", &field.value)?;
        }
        for section in &card.sections {
            if let Some(title) = &section.title {
                check_text("feishu_card.section.title", title)?;
            }
            check_text("feishu_card.section.markdown", &section.markdown)?;
            if let Some(tone) = &section.tone {
                check_text("feishu_card.section.tone", tone)?;
            }
        }
        for action in &card.actions {
            check_text("feishu_card.action.label", &action.label)?;
            if let Some(url) = &action.url {
                validate_action_url(url)?;
            }
        }
    }
    check_text("body", body)?;
    if let Some(s) = &meta.subject {
        check_text("subject", s)?;
        check_single_line("subject", s)?;
    }
    for c in &meta.cc {
        check_text("cc", c)?;
        check_single_line("cc", c)?;
    }
    Ok(())
}

fn validate(req: &SendRequest) -> Result<(), OutboxError> {
    validate_content(req.channel, &req.meta, &req.body)?;
    let trimmed_target = req.target_ref.trim();
    if trimmed_target.is_empty() {
        return Err(OutboxError::Invalid("target is empty".into()));
    }
    // Non-Feishu channels show `target_ref` verbatim on the card (and email targets map to headers),
    // so reject bare internal ids, `<at>`, line breaks, and any embedded control characters.
    if names_kind(req.channel).is_none() {
        check_text("target", trimmed_target)?;
        if req.target_ref.contains(['\r', '\n']) {
            return Err(OutboxError::Invalid(
                "target contains control characters".into(),
            ));
        }
        check_single_line("target", trimmed_target)?;
    }
    if req.identity == Identity::Bot && req.channel == ChannelKind::Email {
        return Err(OutboxError::Invalid(
            "bot identity cannot send email (README Q13)".into(),
        ));
    }
    Ok(())
}

/// Row fields the decision, preflight, and edit paths need.
pub(crate) struct OutboxRow {
    pub(crate) id: String,
    pub(crate) origin_lane: String,
    pub(crate) status: String,
    pub(crate) identity: Identity,
    pub(crate) channel: ChannelKind,
    pub(crate) target_ref: String,
    pub(crate) target_display: String,
    pub(crate) body: String,
    pub(crate) content_hash: String,
    pub(crate) meta: OutboxMeta,
    pub(crate) draft_version: u32,
    pub(crate) approval_id: Option<String>,
}

pub(crate) fn load_outbox(
    tx: &rusqlite::Connection,
    id: &str,
) -> Result<Option<OutboxRow>, OutboxError> {
    let row = tx
        .prepare_cached(
            "SELECT id, origin_lane, status, identity, channel, target_ref, target_display, body,
                    content_hash, meta_json, draft_version, approval_id
             FROM outbox WHERE id = ?1",
        )?
        .query_row([id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, u32>(10)?,
                r.get::<_, Option<String>>(11)?,
            ))
        })
        .optional()?;
    let Some((
        id,
        lane,
        status,
        identity,
        channel,
        target_ref,
        target_display,
        body,
        content_hash,
        meta,
        v,
        ap,
    )) = row
    else {
        return Ok(None);
    };
    let bad = |what: &str| OutboxError::Invalid(format!("outbox row has unknown {what}"));
    Ok(Some(OutboxRow {
        id,
        origin_lane: lane,
        status,
        identity: parse_tag(&identity).ok_or_else(|| bad("identity"))?,
        channel: parse_tag(&channel).ok_or_else(|| bad("channel"))?,
        target_ref,
        target_display,
        body,
        content_hash,
        meta: serde_json::from_str(&meta)?,
        draft_version: v,
        approval_id: ap,
    }))
}

/// Statuses a draft can still be edited in. Once sending started (or ended) the text is history.
const EDITABLE: &[&str] = &[
    "queued_unsent",
    "approved",
    "awaiting_auth",
    "failed",
    "expired",
];

pub(crate) fn is_editable(status: &str) -> bool {
    EDITABLE.contains(&status)
}

/// Result of an edit: the new version and the card that now has to approve it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edited {
    pub draft_version: u32,
    /// The new card (always a new id when the row is confirmed: one approval id = one text).
    pub approval_id: Option<String>,
    /// The card it replaced, now `superseded`.
    pub superseded: Option<String>,
}

/// Edit inside an existing write transaction (body only, keeping existing meta).
pub(crate) fn edit_in_tx(
    tx: &WriteTx<'_>,
    row: &OutboxRow,
    body: &str,
    by: EditBy,
    by_ref: Option<&str>,
) -> Result<Edited, OutboxError> {
    edit_with_meta_in_tx(tx, row, body, None, None, by, by_ref)
}

/// Edit inside an existing write transaction, optionally updating `feishu_card` and `mentions`
/// atomically alongside `body` so preview, `content_hash`, approval card, and wire payload never drift.
pub(crate) fn edit_with_meta_in_tx(
    tx: &WriteTx<'_>,
    row: &OutboxRow,
    body: &str,
    new_feishu_card: Option<&ut_protocol::api::views::FeishuCardSpec>,
    new_mentions: Option<&[String]>,
    by: EditBy,
    by_ref: Option<&str>,
) -> Result<Edited, OutboxError> {
    if !EDITABLE.contains(&row.status.as_str()) {
        return Err(OutboxError::NotEditable {
            id: row.id.clone(),
            status: row.status.clone(),
        });
    }
    let mut next_meta = row.meta.clone();
    if let Some(card) = new_feishu_card {
        next_meta.feishu_card = Some(Box::new(card.clone()));
    }
    if let Some(mentions) = new_mentions {
        next_meta.mentions = mentions
            .iter()
            .map(|m| m.trim().trim_start_matches('@').trim().to_owned())
            .filter(|m| !m.is_empty())
            .collect();
    }
    validate_content(row.channel, &next_meta, body)?;
    if !next_meta.mentions.is_empty() {
        resolve_mentions_in_tx(tx, row.channel, &row.target_ref, &next_meta.mentions)?;
    }
    let reply = reply_context(tx, row.channel, &row.target_ref, &next_meta)?;
    let v = row.draft_version + 1;
    let meta_json = serde_json::to_string(&next_meta)?;
    let hash = content_hash(
        row.identity,
        row.channel,
        &row.target_ref,
        &row.target_display,
        &next_meta,
        body,
    );
    let now = tx.now();
    tx.prepare_cached(
        "INSERT INTO outbox_revisions(outbox_id, draft_version, body, content_hash, by_kind, by_ref, ts)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![row.id, v, body, hash, by.as_str(), by_ref, now])?;
    // Back to the start: the old approval was for other text/card. Attempts and auth waits restart too (new
    // content, new chances); `send_by` belonged to the old draft and its card.
    tx.prepare_cached(
        "UPDATE outbox SET body = ?2, meta_json = ?3, draft_version = ?4, content_hash = ?5,
                approved_hash = NULL, preflight_json = NULL, status = 'queued_unsent', attempts = 0,
                auth_waits = 0, next_try_at = NULL, error_json = NULL, send_by = NULL, updated_at = ?6
         WHERE id = ?1",
    )?
    .execute(params![row.id, body, meta_json, v, hash, now])?;
    let mut approval_id = None;
    let mut superseded = None;
    if let Some(ap) = &row.approval_id {
        // A new card for the new text/card; the old one (pending or decided) is superseded and points to it.
        // `expires_at` is not copied: it was the old draft's deadline.
        let new_ap = ids::new_id("ap");
        tx.prepare_cached(
            "INSERT INTO approvals(id, kind, status, origin_lane, run_id, task_id, outbox_id, draft_version,
                                   attempt, title, detail, options_json, trigger_msg_ref, created_at)
             SELECT ?2, kind, 'pending', origin_lane, run_id, task_id, outbox_id, ?3,
                    attempt, title, ?4, options_json, trigger_msg_ref, ?5
             FROM approvals WHERE id = ?1",
        )?
        .execute(params![
            ap,
            new_ap,
            v,
            approval_detail(&next_meta, reply.as_ref(), body),
            now
        ])?;
        tx.execute(
            "UPDATE approvals SET status = 'superseded', superseded_by = ?2
             WHERE id = ?1 AND status IN ('pending', 'approved', 'expired')",
            params![ap, new_ap],
        )?;
        tx.execute(
            "UPDATE outbox SET approval_id = ?2 WHERE id = ?1",
            params![row.id, new_ap],
        )?;
        superseded = Some(ap.clone());
        approval_id = Some(new_ap);
    }
    Ok(Edited {
        draft_version: v,
        approval_id,
        superseded,
    })
}

impl Outbox {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            cards: Arc::new(Notify::new()),
            sender: Arc::new(Notify::new()),
            owner_ref: None,
        }
    }

    /// Lets `untread.send` address the owner by alias ([`port::OWNER_ALIASES`]). Pair it with
    /// [`seed_owner_name`] so the card has a name to show.
    #[must_use]
    pub fn with_owner(mut self, open_id: Option<String>) -> Self {
        self.owner_ref = open_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .map(Into::into);
        self
    }

    pub(crate) fn owner_ref(&self) -> Option<&str> {
        self.owner_ref.as_deref()
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Fires whenever a card may need posting or re-rendering ([`cards::ApprovalCards::run`] waits on it).
    pub fn card_signal(&self) -> Arc<Notify> {
        self.cards.clone()
    }

    pub(crate) fn cards_changed(&self) {
        self.cards.notify_one();
    }

    /// Wakes [`sender::Sender::run`] ([`sender::Sender::new`] waits on this signal).
    pub fn sender_signal(&self) -> Arc<Notify> {
        self.sender.clone()
    }

    pub(crate) fn kick_sender(&self) {
        self.sender.notify_one();
    }

    /// `untread.send`: store the draft (and its card), return at once. Never blocks on the owner. The
    /// originating run is counted as having a side effect in the same transaction; an inactive run is
    /// refused rather than queuing a send nobody tracks.
    pub async fn enqueue(&self, req: SendRequest) -> Result<SendReceipt, OutboxError> {
        validate(&req)?;
        let rec = self
            .store
            .write(move |tx| {
                if let Some(run) = &req.origin_run
                    && !note_side_effect(tx, &RunId(run.clone()))?
                {
                    return Err(OutboxError::RunNotActive(run.clone()));
                }
                enqueue_in_tx(tx, &req, None)
            })
            .await?;
        if rec.approval_id.is_some() {
            self.cards_changed();
        } else {
            self.kick_sender();
        }
        Ok(rec)
    }

    /// Records one click; applies it if it is the first decisive one from the owner on the current version.
    /// `Approve { text: Some(..) }` on a send card = edit (new card), then approve the new card in the same
    /// transaction.
    pub async fn decide(&self, click: Click) -> Result<DecideOutcome, OutboxError> {
        let (outcome, notify_cards) = self.store.write(move |tx| decide_in_tx(tx, &click)).await?;
        if notify_cards {
            self.cards_changed();
            self.kick_sender();
        }
        Ok(outcome)
    }

    /// `OutboxEdit`: same row, version + 1, old lock cleared; a new card asks again and the old card is
    /// marked superseded (the card loop posts the new one and re-renders the old one).
    pub async fn edit(
        &self,
        outbox_id: &str,
        body: String,
        by: EditBy,
        by_ref: Option<String>,
    ) -> Result<Edited, OutboxError> {
        let id = outbox_id.to_owned();
        let ed = self
            .store
            .write(move |tx| {
                let row = load_outbox(tx, &id)?.ok_or_else(|| OutboxError::NotFound(id.clone()))?;
                edit_in_tx(tx, &row, &body, by, by_ref.as_deref())
            })
            .await?;
        self.cards_changed();
        Ok(ed)
    }

    /// Restores a prior revision from `outbox_revisions` as a new `draft_version`, superseding
    /// any existing approval card and recomputing the hash lock.
    pub async fn restore_revision(
        &self,
        outbox_id: &str,
        current_draft_version: u32,
        restore_version: u32,
        by_ref: Option<String>,
    ) -> Result<Edited, OutboxError> {
        let id = outbox_id.to_owned();
        let res = self
            .store
            .write(move |tx| {
                restore_revision_in_tx(
                    tx,
                    &id,
                    current_draft_version,
                    restore_version,
                    by_ref.as_deref(),
                )
            })
            .await?;
        self.cards_changed();
        Ok(res)
    }

    /// `OutboxRetry`: a row in a [`outbox_retryable`] state goes back to the queue with its lock and
    /// idempotency key unchanged (the channel dedups on the key, so a retry after an ambiguous failure
    /// cannot double-send).
    ///
    /// - `draft_version` is the version the client showed; missing (an old client) or stale → refused.
    /// - A confirmed row only goes back when its current version is approved: one that expired before
    ///   anyone approved it would otherwise sit in the queue with a dead card. Edit it instead (new card).
    /// - An `unknown` row (may already have been sent) only goes back with `confirm_maybe_sent = true`,
    ///   the owner's word that they checked (the client shows「可能已发出」before asking).
    pub async fn retry(
        &self,
        outbox_id: &str,
        draft_version: Option<u32>,
        confirm_maybe_sent: bool,
    ) -> Result<OutboxStatus, OutboxError> {
        let id = outbox_id.to_owned();
        let status = self
            .store
            .write(move |tx| retry_in_tx(tx, &id, draft_version, confirm_maybe_sent))
            .await?;
        self.kick_sender();
        Ok(status)
    }

    /// I replied myself where the draft was going (or the trigger was withdrawn): drop the draft and its card.
    pub async fn invalidate(&self, outbox_id: &str, why: &str) -> Result<bool, OutboxError> {
        let id = outbox_id.to_owned();
        let why = why.to_owned();
        let changed = self
            .store
            .write(move |tx| {
                let Some(row) = load_outbox(tx, &id)? else {
                    return Ok::<_, OutboxError>(false);
                };
                if !matches!(
                    row.status.as_str(),
                    "queued_unsent" | "approved" | "awaiting_auth"
                ) {
                    return Ok(false);
                }
                tx.execute(
                    "UPDATE outbox SET status = 'invalidated', approved_hash = NULL, updated_at = ?2 WHERE id = ?1",
                    params![id, tx.now()],
                )?;
                if let Some(ap) = &row.approval_id {
                    tx.execute(
                        "UPDATE approvals SET status = 'invalidated' WHERE id = ?1 AND status IN ('pending', 'approved')",
                        [ap],
                    )?;
                }
                lane_event(
                    tx,
                    &row.origin_lane,
                    &format!("{id}:v{}:invalidated", row.draft_version),
                    InputKind::Outbox,
                    status_text(OutboxStatus::Invalidated, &row.target_display),
                    json!({ "outbox_id": id, "status": "invalidated", "target": row.target_display, "reason": why }),
                    wakes_agent(OutboxStatus::Invalidated, None),
                )?;
                Ok(true)
            })
            .await?;
        if changed {
            self.cards_changed();
        }
        Ok(changed)
    }
}

/// Inserts the row (and its card) inside the caller's transaction. `idem_key = None` uses the row id.
/// The caller has already counted the side effect (or has no run).
pub(crate) fn enqueue_in_tx(
    tx: &WriteTx<'_>,
    req: &SendRequest,
    idem_key: Option<&str>,
) -> Result<SendReceipt, OutboxError> {
    validate(req)?;
    // Trim non-Feishu target_ref before hashing and storage so `target_ref` and `target_display` match.
    let target_ref = if names_kind(req.channel).is_none() {
        req.target_ref.trim()
    } else {
        req.target_ref.as_str()
    };
    let target_display =
        resolve_target_display(tx, req.project_id.as_deref(), req.channel, target_ref)?;
    if !req.meta.mentions.is_empty() {
        resolve_mentions_in_tx(tx, req.channel, target_ref, &req.meta.mentions)?;
    }
    let reply = reply_context(tx, req.channel, target_ref, &req.meta)?;
    let id = ids::new_id("ob");
    let now = tx.now();
    let git_missing_bot_creds = req.identity == Identity::Bot
        && matches!(
            req.channel,
            ChannelKind::GithubComment | ChannelKind::GitlabComment
        )
        && !git_comment::has_bot_credentials(req.channel);
    let broadcast_at_all =
        req.channel == ChannelKind::FeishuChat && requests_at_all_mention(&req.meta, &req.body);
    let confirm = req.identity == Identity::Owner
        || req.confirm
        || git_missing_bot_creds
        || broadcast_at_all;
    let meta_json = serde_json::to_string(&req.meta)?;
    let hash = content_hash(
        req.identity,
        req.channel,
        target_ref,
        &target_display,
        &req.meta,
        &req.body,
    );
    tx.prepare_cached(
        "INSERT INTO outbox(id, project_id, origin_lane, origin_run, origin_kind, origin_label, outbound_id,
                            channel, target_ref, target_display, identity, confirm_required, body, meta_json,
                            content_hash, status, idem_key, send_by, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 'queued_unsent', ?16, ?17, ?18, ?18)",
    )?
    .execute(params![
        id,
        req.project_id,
        req.origin_lane,
        req.origin_run,
        tag(&req.origin.kind),
        req.origin.label,
        req.outbound_id,
        tag(&req.channel),
        target_ref,
        target_display,
        tag(&req.identity),
        confirm,
        req.body,
        meta_json,
        hash,
        idem_key.unwrap_or(&id),
        req.send_by,
        now,
    ])?;
    let by = match req.origin.kind {
        OriginKind::Owner => EditBy::Owner,
        OriginKind::Job if req.origin.label == "patrol" => EditBy::Patrol,
        _ => EditBy::Agent,
    };
    tx.prepare_cached(
        "INSERT INTO outbox_revisions(outbox_id, draft_version, body, content_hash, by_kind, by_ref, ts)
         VALUES (?1, 1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![
        id,
        req.body,
        hash,
        by.as_str(),
        req.origin_run,
        now
    ])?;

    let mut approval_id = None;
    if confirm {
        let ap = ids::new_id("ap");
        tx.prepare_cached(
            "INSERT INTO approvals(id, kind, status, origin_lane, run_id, outbox_id, draft_version, attempt,
                                   title, detail, options_json, expires_at, trigger_msg_ref, created_at)
             VALUES (?1, 'send', 'pending', ?2, ?3, ?4, 1,
                     (SELECT attempt FROM runs WHERE id = ?3), ?5, ?6, ?7, ?8, ?9, ?10)",
        )?
        .execute(params![
            ap,
            req.origin_lane,
            req.origin_run,
            id,
            approval_title(req.identity, req.channel, &target_display),
            approval_detail(&req.meta, reply.as_ref(), &req.body),
            serde_json::to_string(&send_options())?,
            req.send_by,
            req.meta.reply_to,
            now,
        ])?;
        tx.execute(
            "UPDATE outbox SET approval_id = ?2 WHERE id = ?1",
            params![id, ap],
        )?;
        approval_id = Some(ap);
    }
    Ok(SendReceipt {
        outbox_id: id,
        status: OutboxStatus::QueuedUnsent,
        approval_id,
    })
}

fn action_name(d: &Decision) -> &'static str {
    match d {
        Decision::Approve { .. } => "approve",
        Decision::Reject { .. } => "reject",
        Decision::Choose { .. } => "choose",
        Decision::Reply { .. } => "reply",
        Decision::Ack => "ack",
    }
}

/// Parsed `outbound_relaxation` glance card metadata from `approvals.detail`.
enum GlancePayload {
    Other,
    OutboundRelaxation {
        project_id: ProjectId,
        outbound_id: OutboundId,
        spec_hash: String,
    },
    GroupAgentActivation {
        project_id: ProjectId,
        agent_id: String,
        spec_hash: String,
    },
    /// Marked `what = "outbound_relaxation"` / `"group_agent_activation"` but missing required fields; never confirm.
    MalformedOutboundRelaxation,
}

fn parse_glance_payload(detail: &str) -> GlancePayload {
    let Ok(v) = serde_json::from_str::<Value>(detail) else {
        return GlancePayload::Other;
    };
    let what = v.get("what").and_then(Value::as_str);
    let field = |k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    match what {
        Some("outbound_relaxation") => match (
            field("project_id"),
            field("outbound_id"),
            field("spec_hash"),
        ) {
            (Some(p), Some(o), Some(h)) => GlancePayload::OutboundRelaxation {
                project_id: ProjectId(p),
                outbound_id: OutboundId(o),
                spec_hash: h,
            },
            _ => GlancePayload::MalformedOutboundRelaxation,
        },
        Some("group_agent_activation") => {
            match (field("project_id"), field("agent_id"), field("spec_hash")) {
                (Some(p), Some(a), Some(h)) => GlancePayload::GroupAgentActivation {
                    project_id: ProjectId(p),
                    agent_id: a,
                    spec_hash: h,
                },
                _ => GlancePayload::MalformedOutboundRelaxation,
            }
        }
        _ => GlancePayload::Other,
    }
}

/// Maps a decision on a `kind = 'glance'` approval to `Approved` or `Rejected`, or `None` to
/// refuse as `NotApplied::Unsupported`. On `outbound_relaxation` cards only `Approve` / `Reject`
/// options are accepted; on other glance cards `AllowOnce` and `AllowClassInTask` also approve,
/// while `Reject` always rejects and unknown / non-approve options are refused so they can never
/// silently become `Approved`.
fn resolve_glance_decision(
    decision: &Decision,
    options_json: &str,
    is_outbound_relaxation: bool,
) -> Option<ApprovalStatus> {
    match decision {
        Decision::Approve { .. } => {
            if !is_outbound_relaxation {
                let options: Vec<ApprovalOption> = serde_json::from_str(options_json).ok()?;
                let has_approve = options.iter().any(|o| {
                    matches!(
                        o.kind,
                        ApprovalOptionKind::Approve
                            | ApprovalOptionKind::AllowOnce
                            | ApprovalOptionKind::AllowClassInTask
                    )
                });
                if !has_approve {
                    return None;
                }
            }
            Some(ApprovalStatus::Approved)
        }
        Decision::Reject { .. } => Some(ApprovalStatus::Rejected),
        Decision::Choose { option } => {
            let options: Vec<ApprovalOption> = serde_json::from_str(options_json).ok()?;
            let opt = options.iter().find(|o| o.id == *option)?;
            match opt.kind {
                ApprovalOptionKind::Approve => Some(ApprovalStatus::Approved),
                ApprovalOptionKind::AllowOnce | ApprovalOptionKind::AllowClassInTask
                    if !is_outbound_relaxation =>
                {
                    Some(ApprovalStatus::Approved)
                }
                ApprovalOptionKind::Reject => Some(ApprovalStatus::Rejected),
                ApprovalOptionKind::AllowOnce
                | ApprovalOptionKind::AllowClassInTask
                | ApprovalOptionKind::Reply
                | ApprovalOptionKind::Ack => None,
            }
        }
        Decision::Reply { .. } | Decision::Ack => None,
    }
}

/// Returns `(outcome, cards_changed)`. `cards_changed` is true whenever the card loop should sync
/// (applied decision, or a stale outbound-relaxation glance card superseded / replaced).
fn decide_in_tx(tx: &WriteTx<'_>, click: &Click) -> Result<(DecideOutcome, bool), OutboxError> {
    let seen = tx
        .prepare_cached("SELECT 1 FROM approval_actions WHERE event_key = ?1")?
        .exists([&click.event_key])?;
    if seen {
        return Ok((DecideOutcome::Duplicate, false));
    }
    let ap = tx
        .prepare_cached(
            "SELECT kind, status, draft_version, outbox_id, origin_lane, detail, options_json,
                    run_id, attempt
             FROM approvals WHERE id = ?1",
        )?
        .query_row([&click.approval_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, u32>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<u32>>(8)?,
            ))
        })
        .optional()?;
    let Some((
        kind,
        status,
        version,
        outbox_id,
        origin_lane,
        detail,
        options_json,
        run_id,
        attempt,
    )) = ap
    else {
        return Ok((DecideOutcome::UnknownApproval, false));
    };
    let status: ApprovalStatus = parse_tag(&status).unwrap_or(ApprovalStatus::Voided);

    let record = |approval_id: &str,
                  applied: bool,
                  version: u32,
                  note: Option<String>|
     -> rusqlite::Result<()> {
        tx.prepare_cached(
            "INSERT INTO approval_actions(approval_id, ts, surface, actor_ref, event_key, action, draft_version, applied, note)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?
        .execute(params![
            approval_id,
            tx.now(),
            click.surface.as_str(),
            click.actor_ref,
            click.event_key,
            action_name(&click.decision),
            version,
            applied,
            note,
        ])?;
        Ok(())
    };

    let refuse = |why: NotApplied| -> Result<(DecideOutcome, bool), OutboxError> {
        record(
            &click.approval_id,
            false,
            click.draft_version,
            Some(format!("{why:?}")),
        )?;
        Ok((DecideOutcome::NotApplied(why), false))
    };
    if !click.is_owner {
        return refuse(NotApplied::NotOwner);
    }
    if status != ApprovalStatus::Pending {
        return refuse(NotApplied::AlreadyDecided(status));
    }
    // Only in-run session prompts (`glance` / `ask` tied to a live session `run_id`) require the
    // originating run to still be active. Async `send` outbox confirmations carry `run_id` purely
    // as provenance and are normally decided AFTER the drafting run finishes.
    if matches!(kind.as_str(), "glance" | "ask")
        && let Some(run_id) = &run_id
    {
        let valid: Option<(String, i64, i64, String)> = tx
            .query_row(
                "SELECT lane, attempt, COALESCE(epoch, -1), status FROM runs WHERE id = ?1",
                [run_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let valid = valid.is_some_and(|(lane, current_attempt, _epoch, lifecycle)| {
            lane == origin_lane
                && attempt == Some(current_attempt as u32)
                && matches!(lifecycle.as_str(), "starting" | "running")
        });
        if !valid {
            return refuse(NotApplied::AlreadyDecided(ApprovalStatus::Voided));
        }
    }
    if click.draft_version != version {
        return refuse(NotApplied::StaleVersion { current: version });
    }
    let is_send = kind == "send";
    if is_send
        && !matches!(
            click.decision,
            Decision::Approve { .. } | Decision::Reject { .. }
        )
    {
        return refuse(NotApplied::Unsupported);
    }

    // Glance cards (including desktop `Decision::Choose { option }`): map options explicitly and
    // refuse unknown / non-approve options so `Choose("reject")` can never become `Approved`.
    // Outbound-relaxation glance cards (#357): approving calls `confirm_outbound` in this same
    // transaction. On `Stale`, supersede this card (without asserting row count, since
    // `confirm_outbound` -> `raise_relaxation_glance` may already have marked it superseded) and
    // wake the card loop so the superseded card re-renders and any newer glance card is posted.
    let mut glance_status: Option<ApprovalStatus> = None;
    if kind == "glance" {
        let payload = parse_glance_payload(&detail);
        let is_outbound_relaxation = !matches!(payload, GlancePayload::Other);
        let Some(resolved) =
            resolve_glance_decision(&click.decision, &options_json, is_outbound_relaxation)
        else {
            return refuse(NotApplied::Unsupported);
        };
        if is_outbound_relaxation && resolved == ApprovalStatus::Approved {
            let outcome = match payload {
                GlancePayload::OutboundRelaxation {
                    project_id,
                    outbound_id,
                    spec_hash,
                } => confirm_outbound(tx, &project_id, &outbound_id, &spec_hash)?,
                GlancePayload::GroupAgentActivation {
                    project_id,
                    agent_id,
                    spec_hash,
                } => crate::feishu::group_agent::confirm_group_agent(
                    tx,
                    &project_id,
                    &agent_id,
                    &spec_hash,
                )?,
                GlancePayload::MalformedOutboundRelaxation | GlancePayload::Other => {
                    ConfirmOutcome::Stale {
                        superseded_by: None,
                    }
                }
            };
            if let ConfirmOutcome::Stale { superseded_by } = outcome {
                tx.execute(
                    "UPDATE approvals SET status = 'superseded', superseded_by = ?2, decided_at = ?3
                     WHERE id = ?1",
                    params![click.approval_id, superseded_by, tx.now()],
                )?;
                tx.emit(
                    EntityKind::Waiting,
                    &format!("approval:{}", click.approval_id),
                    ChangeOp::Delete,
                )?;
                record(
                    &click.approval_id,
                    false,
                    click.draft_version,
                    Some("Stale".to_owned()),
                )?;
                return Ok((
                    DecideOutcome::NotApplied(NotApplied::AlreadyDecided(
                        ApprovalStatus::Superseded,
                    )),
                    true,
                ));
            }
        }
        glance_status = Some(resolved);
    }

    let row = match (&outbox_id, is_send) {
        (Some(ob), true) => load_outbox(tx, ob)?,
        _ => None,
    };
    // A send card must be the row's current card; anything else is a card the row has moved past.
    if is_send
        && row
            .as_ref()
            .is_none_or(|r| r.approval_id.as_deref() != Some(click.approval_id.as_str()))
    {
        return refuse(NotApplied::AlreadyDecided(ApprovalStatus::Superseded));
    }

    let mut version = version;
    let mut approval_id = click.approval_id.clone();
    let mut row = row;
    if let (Decision::Approve { text: Some(t) }, Some(r)) = (&click.decision, &row)
        && !t.trim().is_empty()
    {
        // Edit → new card for the new text, and this click approves that card. The Feishu message (if
        // any) moves to the new card so it re-renders with the outcome.
        let ed = edit_in_tx(tx, r, t, EditBy::Owner, Some(click.actor_ref.as_str()))?;
        version = ed.draft_version;
        if let Some(new_ap) = ed.approval_id {
            tx.execute(
                "UPDATE approvals SET card_msg_ref = (SELECT card_msg_ref FROM approvals WHERE id = ?1)
                 WHERE id = ?2",
                params![click.approval_id, new_ap],
            )?;
            tx.execute(
                "UPDATE approvals SET card_msg_ref = NULL WHERE id = ?1",
                [&click.approval_id],
            )?;
            approval_id = new_ap;
        }
        row = load_outbox(tx, &r.id)?;
    }

    let new_status = glance_status.unwrap_or(match click.decision {
        Decision::Reject { .. } => ApprovalStatus::Rejected,
        _ => ApprovalStatus::Approved,
    });
    record(&approval_id, true, version, None)?;
    let device = matches!(click.surface, Surface::Desktop | Surface::Android)
        .then_some(click.actor_ref.as_str());
    tx.prepare_cached(
        "UPDATE approvals SET status = ?2, decision_json = ?3, decided_by_device = ?4, decided_via = ?5,
                decided_at = ?6, snoozed_until = NULL, snooze_preset = NULL
         WHERE id = ?1",
    )?
    .execute(params![
        approval_id,
        tag(&new_status),
        serde_json::to_string(&click.decision)?,
        device,
        click.surface.as_str(),
        tx.now(),
    ])?;
    if let Err(e) = crate::soul::settle_approval_pushes_in_tx(tx, &approval_id) {
        tracing::warn!(approval = %approval_id, error = %e, "settling snoozed push rows failed");
    }
    tx.emit(
        EntityKind::Waiting,
        &format!("approval:{approval_id}"),
        ChangeOp::Delete,
    )?;

    let mut outbox_change = None;
    if let Some(row) = row {
        let (ob_status, reason) = match &click.decision {
            Decision::Reject { reason } => {
                tx.execute(
                    "UPDATE outbox SET status = 'rejected', error_json = ?2, updated_at = ?3
                     WHERE id = ?1 AND status IN ('queued_unsent', 'failed', 'expired', 'awaiting_auth')",
                    params![
                        row.id,
                        json!({ "reason": reason.clone().unwrap_or_else(|| "本人拒绝".into()) })
                            .to_string(),
                        tx.now()
                    ],
                )?;
                (OutboxStatus::Rejected, reason.clone())
            }
            _ => {
                // Lock exactly the text the card showed at `version`.
                tx.execute(
                    "UPDATE outbox SET status = 'approved', approved_hash = content_hash, next_try_at = NULL,
                            updated_at = ?2
                     WHERE id = ?1 AND status = 'queued_unsent' AND draft_version = ?3",
                    params![row.id, tx.now(), version],
                )?;
                (OutboxStatus::Approved, None)
            }
        };
        let key = format!("{}:v{version}:{}", row.id, tag(&ob_status));
        lane_event(
            tx,
            &row.origin_lane,
            &key,
            InputKind::Outbox,
            status_text(ob_status, &row.target_display),
            json!({
                "outbox_id": row.id,
                "status": tag(&ob_status),
                "target": row.target_display,
                "draft_version": version,
                "reason": reason,
                "via": click.surface.as_str(),
            }),
            wakes_agent(ob_status, reason.as_deref()),
        )?;
        // Only compare adjacent, owner-authored transitions. The approved body is independently
        // usable as an example even when the last revision came from an agent.
        let learn_domain = crate::soul::learning_domain_for_outbox(tx, &row.id, &row.origin_lane);
        let signal = match ob_status {
            OutboxStatus::Approved => {
                // v1 records who initiated the run. A prior applied approval already accounted
                // for its edits, even if its card was later superseded.
                let owner_edits = tx.prepare_cached(
                    "SELECT cur.draft_version, prev.body, cur.body
                     FROM outbox_revisions cur JOIN outbox_revisions prev
                       ON prev.outbox_id = cur.outbox_id AND prev.draft_version = cur.draft_version - 1
                     WHERE cur.outbox_id = ?1 AND cur.draft_version <= ?2
                       AND cur.by_kind = 'owner' AND cur.body <> prev.body
                       AND cur.draft_version > COALESCE((
                         SELECT MAX(x.draft_version) FROM approvals a
                         JOIN approval_actions x ON x.approval_id = a.id
                         WHERE a.outbox_id = ?1 AND x.applied = 1 AND x.action = 'approve'
                           AND x.draft_version < ?2
                       ), 1)
                     ORDER BY cur.draft_version",
                )?
                .query_map(params![row.id, version], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
                Some(if owner_edits.is_empty() {
                    crate::learn::OutboxLearningSignal::OriginalApproved {
                        body: row.body.clone(),
                    }
                } else {
                    crate::learn::OutboxLearningSignal::OwnerEditsThenApproved {
                        owner_edits,
                        final_body: row.body.clone(),
                    }
                })
            }
            OutboxStatus::Rejected => Some(crate::learn::OutboxLearningSignal::Rejected {
                draft_body: row.body.clone(),
                reason: reason.clone(),
            }),
            _ => None,
        };
        let provenance = format!("{}:v{version}", row.id);
        if let Some(sig) = signal
            && let Err(e) = crate::soul::record_outbox_learning_in_tx(
                tx,
                &sig,
                Some(row.target_ref.as_str()),
                learn_domain,
                &provenance,
            )
        {
            tracing::warn!(outbox = %row.id, error = %e, "outbox style learning failed");
        }
        outbox_change = Some((row.id, ob_status));
    } else {
        let text = match new_status {
            ApprovalStatus::Rejected => "本人拒绝了这张卡",
            _ => "本人已答复这张卡",
        };
        lane_event(
            tx,
            &origin_lane,
            &format!("{}:{}", click.approval_id, tag(&new_status)),
            InputKind::Approval,
            text.to_owned(),
            json!({
                "approval_id": click.approval_id,
                "status": tag(&new_status),
                "decision": click.decision,
            }),
            true,
        )?;
    }
    Ok((
        DecideOutcome::Applied {
            status: new_status,
            outbox: outbox_change,
        },
        true,
    ))
}

/// [`Outbox::retry`] inside a caller's write transaction (the `/api/v1` `OutboxRetry` hook runs in the
/// transaction that also records `client_ops`).
pub fn retry_in_tx(
    tx: &WriteTx<'_>,
    id: &str,
    draft_version: Option<u32>,
    confirm_maybe_sent: bool,
) -> Result<OutboxStatus, OutboxError> {
    let id = id.to_owned();
    let row = load_outbox(tx, &id)?.ok_or_else(|| OutboxError::NotFound(id.clone()))?;
    let status: Option<OutboxStatus> = parse_tag(&row.status);
    if !status.is_some_and(outbox_retryable) {
        return Err(OutboxError::NotEditable {
            id: id.clone(),
            status: row.status,
        });
    }
    match draft_version {
        None => {
            return Err(OutboxError::Invalid(
                "retry must name the draft version it was shown".into(),
            ));
        }
        Some(v) if v != row.draft_version => {
            return Err(OutboxError::StaleVersion {
                id: id.clone(),
                current: row.draft_version,
            });
        }
        Some(_) => {}
    }
    if status == Some(OutboxStatus::Unknown) && !confirm_maybe_sent {
        return Err(OutboxError::Invalid(
                "this message may already have been sent; retry needs confirm_maybe_sent after checking"
                    .into(),
            ));
    }
    // Same conditions as migration 3's lock trigger, checked here to refuse with a reason.
    let (confirm, approved): (bool, bool) = tx.query_row(
        "SELECT o.confirm_required,
                    o.approved_hash = o.content_hash AND EXISTS(
                        SELECT 1 FROM approvals a
                        WHERE a.id = o.approval_id AND a.kind = 'send' AND a.outbox_id = o.id
                          AND a.status = 'approved' AND a.draft_version = o.draft_version)
             FROM outbox o WHERE o.id = ?1",
        [&id],
        |r| Ok((r.get(0)?, r.get::<_, Option<bool>>(1)?.unwrap_or(false))),
    )?;
    if confirm && !approved {
        return Err(OutboxError::Invalid(
            "this version was never approved; edit it to get a new card".into(),
        ));
    }
    let next = if confirm {
        OutboxStatus::Approved
    } else {
        OutboxStatus::QueuedUnsent
    };
    tx.execute(
        "UPDATE outbox SET status = ?2, attempts = 0, auth_waits = 0, next_try_at = NULL,
                    error_json = NULL, send_by = NULL, retries = retries + 1, updated_at = ?3
             WHERE id = ?1",
        params![id, tag(&next), tx.now()],
    )?;
    Ok(next)
}

/// Deterministic preflight check on a single outbox draft version, persisted to `outbox.preflight_json`
/// (which triggers `cl_outbox_u` → `change_log` `EntityKind::Outbox` upsert).
pub(crate) fn preflight_in_tx(
    tx: &WriteTx<'_>,
    id: &str,
    draft_version: u32,
) -> Result<Preflight, OutboxError> {
    let row = load_outbox(tx, id)?.ok_or_else(|| OutboxError::NotFound(id.to_owned()))?;
    if row.draft_version != draft_version {
        return Err(OutboxError::StaleVersion {
            id: row.id,
            current: row.draft_version,
        });
    }
    let body_ok = !row.body.trim().is_empty();
    let target_ok = !row.target_ref.trim().is_empty()
        && !row.target_display.trim().is_empty()
        && !contains_internal_id(&row.target_display);
    let no_internal_ids_ok =
        !contains_internal_id(&row.body) && !meta_contains_internal_id(&row.meta);
    let transport_ok = matches!(
        row.channel,
        ChannelKind::FeishuChat
            | ChannelKind::FeishuDm
            | ChannelKind::GithubComment
            | ChannelKind::GitlabComment
    );
    let transport_label = match row.channel {
        ChannelKind::FeishuChat | ChannelKind::FeishuDm => "飞书发送器已安装",
        ChannelKind::GithubComment => "GitHub 评论发送器（gh）已安装",
        ChannelKind::GitlabComment => "GitLab 评论发送器（glab）已安装",
        _ => "该外部渠道尚未安装真实发送器，已阻断",
    };
    let mut checks = vec![
        PreflightCheck {
            name: "transport_installed".to_owned(),
            ok: transport_ok,
            detail: Some(transport_label.into()),
        },
        PreflightCheck {
            name: "body_non_empty".to_owned(),
            ok: body_ok,
            detail: Some(if body_ok {
                "正文非空".to_owned()
            } else {
                "正文为空".to_owned()
            }),
        },
        PreflightCheck {
            name: "target_valid".to_owned(),
            ok: target_ok,
            detail: Some(if target_ok {
                format!("目标有效：{}", row.target_display)
            } else {
                "目标为空或包含内部 ID".to_owned()
            }),
        },
        PreflightCheck {
            name: "no_internal_ids".to_owned(),
            ok: no_internal_ids_ok,
            detail: Some(if no_internal_ids_ok {
                "未发现内部 ID 泄漏".to_owned()
            } else {
                "内容包含内部 ID（ou_/oc_/om_）".to_owned()
            }),
        },
    ];
    if matches!(
        row.channel,
        ChannelKind::GithubComment | ChannelKind::GitlabComment
    ) {
        let git_target = git_comment::validate_comment_target(
            row.channel,
            &row.target_ref,
            row.meta.reply_to.as_deref(),
        );
        checks.push(PreflightCheck {
            name: "git_comment_target".to_owned(),
            ok: git_target.is_ok(),
            detail: Some(match git_target {
                Ok(desc) => format!("评论落点校验通过：{desc}"),
                Err(e) => e,
            }),
        });
    }
    if row.meta.feishu_card.is_some() {
        let compat_ok = matches!(row.channel, ChannelKind::FeishuChat | ChannelKind::FeishuDm);
        checks.push(PreflightCheck {
            name: "channel_card_compat".to_owned(),
            ok: compat_ok,
            detail: Some(if compat_ok {
                "飞书结构化卡片与当前飞书渠道兼容".to_owned()
            } else {
                "feishu_card 仅允许用于飞书群聊或飞书私聊渠道".to_owned()
            }),
        });
    }
    if !row.meta.mentions.is_empty() {
        let mention_res = if matches!(row.channel, ChannelKind::FeishuChat | ChannelKind::FeishuDm)
        {
            resolve_mentions_in_tx(tx, row.channel, &row.target_ref, &row.meta.mentions)
        } else {
            Err(OutboxError::Invalid(
                "mentions 仅允许用于飞书群聊或飞书私聊渠道".into(),
            ))
        };
        checks.push(PreflightCheck {
            name: "mentions_resolved".to_owned(),
            ok: mention_res.is_ok(),
            detail: Some(match mention_res {
                Ok(list) => {
                    let names: Vec<String> =
                        list.iter().map(|m| format!("@{}", m.display)).collect();
                    format!("将真实 @ 提醒：{}（已解析 {} 人）", names.join("、"), list.len())
                }
                Err(e) => e.to_string(),
            }),
        });
    }
    let ok = checks.iter().all(|c| c.ok);
    let now = tx.now();
    let preflight = Preflight {
        ok,
        at: now,
        content_hash: row.content_hash,
        checks,
    };
    let json = serde_json::to_string(&preflight)?;
    tx.prepare_cached("UPDATE outbox SET preflight_json = ?2, updated_at = ?3 WHERE id = ?1")?
        .execute(params![row.id, json, now])?;
    Ok(preflight)
}

/// Discards any unsent outbox item (`queued_unsent | approved | awaiting_auth | failed | expired |
/// unknown | invalidated`) directly to `rejected` and closes any linked pending `approvals`.
///
/// - Already `rejected`: closes any stray pending approval and returns `Ok(false)` idempotently.
/// - `sent` / `sending`: refused with [`OutboxError::NotEditable`] (mapped to `Conflict` + latest).
pub(crate) fn discard_in_tx(
    tx: &WriteTx<'_>,
    id: &str,
    surface: Surface,
    actor_ref: &str,
) -> Result<bool, OutboxError> {
    let row = load_outbox(tx, id)?.ok_or_else(|| OutboxError::NotFound(id.to_owned()))?;
    let status: Option<OutboxStatus> = parse_tag(&row.status);
    if matches!(status, Some(OutboxStatus::Sent | OutboxStatus::Sending)) {
        return Err(OutboxError::NotEditable {
            id: row.id,
            status: row.status,
        });
    }

    let now = tx.now();
    let reason = "本人删除待发消息";
    let device = matches!(surface, Surface::Desktop | Surface::Android).then_some(actor_ref);
    let decision_json = serde_json::to_string(&Decision::Reject {
        reason: Some(reason.to_owned()),
    })?;

    // Collect every pending approval bound to this outbox (either via `approvals.outbox_id` or `outbox.approval_id`).
    let mut pending_approvals: Vec<String> = {
        let mut stmt = tx.prepare_cached(
            "SELECT id FROM approvals
             WHERE status = 'pending' AND (outbox_id = ?1 OR (?2 IS NOT NULL AND id = ?2))",
        )?;
        stmt.query_map(params![row.id, row.approval_id], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    pending_approvals.sort();
    pending_approvals.dedup();

    for aid in &pending_approvals {
        tx.prepare_cached(
            "UPDATE approvals SET status = 'rejected', decision_json = ?2, decided_by_device = ?3,
                    decided_via = ?4, decided_at = ?5
             WHERE id = ?1 AND status = 'pending'",
        )?
        .execute(params![aid, decision_json, device, surface.as_str(), now])?;
        tx.emit(
            EntityKind::Waiting,
            &format!("approval:{aid}"),
            ChangeOp::Delete,
        )?;
    }

    if status == Some(OutboxStatus::Rejected) {
        return Ok(false);
    }

    tx.prepare_cached(
        "UPDATE outbox SET status = 'rejected', next_try_at = NULL, error_json = ?2, updated_at = ?3
         WHERE id = ?1",
    )?
    .execute(params![
        row.id,
        json!({ "reason": reason }).to_string(),
        now
    ])?;
    tx.emit(
        EntityKind::Waiting,
        &format!("outbox:{}", row.id),
        ChangeOp::Delete,
    )?;

    // Record audit input on the originating lane without waking the agent.
    let key = format!("{}:v{}:discarded", row.id, row.draft_version);
    lane_event(
        tx,
        &row.origin_lane,
        &key,
        InputKind::Outbox,
        format!("发到「{}」的待发消息已被本人删除", row.target_display),
        json!({
            "outbox_id": row.id,
            "status": "rejected",
            "target": row.target_display,
            "draft_version": row.draft_version,
            "reason": reason,
            "via": surface.as_str(),
        }),
        false,
    )?;
    Ok(true)
}

/// Restores a prior revision from `outbox_revisions` as a brand-new draft version (Issue #464 P2).
///
/// Delegates to [`edit_in_tx`] so `draft_version` increments, `content_hash` recomputes, any prior
/// approval card is superseded, and preflight is cleared — keeping every hash-lock invariant intact.
pub(crate) fn restore_revision_in_tx(
    tx: &WriteTx<'_>,
    id: &str,
    current_draft_version: u32,
    restore_version: u32,
    by_ref: Option<&str>,
) -> Result<Edited, OutboxError> {
    let row = load_outbox(tx, id)?.ok_or_else(|| OutboxError::NotFound(id.to_owned()))?;
    if row.draft_version != current_draft_version {
        return Err(OutboxError::StaleVersion {
            id: row.id,
            current: row.draft_version,
        });
    }
    let body: Option<String> = tx
        .prepare_cached(
            "SELECT body FROM outbox_revisions WHERE outbox_id = ?1 AND draft_version = ?2",
        )?
        .query_row(params![row.id, restore_version], |r| r.get(0))
        .optional()?;
    let Some(body) = body else {
        return Err(OutboxError::Invalid(format!(
            "找不到发件箱 {id} 的历史版本 v{restore_version}"
        )));
    };
    edit_in_tx(tx, &row, &body, EditBy::Restore, by_ref)
}

/// One draft entry emitted by a deterministic project `automation` or `action` script via
/// `UT_OUTBOX_DRAFTS_FILE` (JSON array or JSONL, Issue #464 P0).
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptDraftEntry {
    pub outbound_id: String,
    pub body: String,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    #[serde(default)]
    pub feishu_card: Option<ut_protocol::api::views::FeishuCardSpec>,
    #[serde(default)]
    pub mentions: Vec<String>,
    #[serde(default)]
    pub idem_key: Option<String>,
    #[serde(default)]
    pub send_by: Option<i64>,
}

/// Outcome of ingesting a script's `UT_OUTBOX_DRAFTS_FILE`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptDraftIngestReport {
    pub queued: usize,
    pub deduplicated: usize,
    pub rejected: Vec<String>,
}

const MAX_SCRIPT_DRAFTS_PER_RUN: usize = 50;
const MAX_SCRIPT_IDEM_KEY_BYTES: usize = 128;

/// Parses a JSON array or newline-delimited JSON (JSONL) script draft payload.
pub fn parse_script_drafts(raw: &str) -> Result<Vec<ScriptDraftEntry>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.starts_with('[') {
        let list: Vec<ScriptDraftEntry> =
            serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON array: {e}"))?;
        if list.len() > MAX_SCRIPT_DRAFTS_PER_RUN {
            return Err(format!(
                "too many drafts ({} > {MAX_SCRIPT_DRAFTS_PER_RUN})",
                list.len()
            ));
        }
        return Ok(list);
    }
    let mut out = Vec::new();
    for (idx, line) in trimmed.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if out.len() >= MAX_SCRIPT_DRAFTS_PER_RUN {
            return Err(format!(
                "too many drafts (>{MAX_SCRIPT_DRAFTS_PER_RUN} lines)"
            ));
        }
        let item: ScriptDraftEntry = serde_json::from_str(l)
            .map_err(|e| format!("line {}: invalid JSON draft: {e}", idx + 1))?;
        out.push(item);
    }
    Ok(out)
}

/// Ingests deterministic script drafts into UnTread's single `outbox` table inside `tx`
/// (Issue #464 P0).
///
/// Every draft MUST reference an `outbound_id` declared in the project's `ut-project.yaml`,
/// resolves its destination through the hub's authoritative bindings/sources, and strictly keeps
/// `Owner` sends behind an approval card and `Bot` sends confirmed unless already owner-confirmed.
pub fn ingest_script_drafts_in_tx(
    tx: &WriteTx<'_>,
    project_id: &str,
    source_label: &str,
    entries: &[ScriptDraftEntry],
) -> Result<ScriptDraftIngestReport, StoreError> {
    use ut_protocol::api::policy::MAIN_LANE_ID;
    use ut_protocol::api::project::{OutboundSpec, ProjectFile};
    use ut_protocol::api::types::ProjectId;

    let mut report = ScriptDraftIngestReport::default();
    if entries.is_empty() {
        return Ok(report);
    }
    let config_json: Option<String> = tx
        .prepare_cached("SELECT config_json FROM projects WHERE id = ?1 AND archived_at IS NULL")?
        .query_row([project_id], |r| r.get(0))
        .optional()?
        .flatten();
    let Some(raw_cfg) = config_json else {
        report
            .rejected
            .push("项目缺少 ut-project.yaml 配置，无法校验外发渠道".into());
        return Ok(report);
    };
    let Ok(file) = serde_json::from_str::<ProjectFile>(&raw_cfg) else {
        report
            .rejected
            .push("项目配置解析失败，无法入队草稿".into());
        return Ok(report);
    };

    let pid = ProjectId(project_id.to_owned());

    for (idx, entry) in entries.iter().enumerate() {
        let oid = entry.outbound_id.trim();
        let body = entry.body.trim();
        if oid.is_empty() || body.is_empty() {
            report
                .rejected
                .push(format!("draft #{}: outbound_id 或 body 为空", idx + 1));
            continue;
        }
        let Some(spec) = file.outbound.iter().find(|o| match o {
            OutboundSpec::Owner { id, .. } | OutboundSpec::Bot { id, .. } => id.0 == oid,
        }) else {
            report
                .rejected
                .push(format!("draft #{}: 未在 ut-project.yaml 声明渠道 `{oid}`", idx + 1));
            continue;
        };

        // Reuse MCP's exact `load_entry` + `spec_hash` confirmation check so retargeted repos,
        // GitLab hosts, or bindings immediately invalidate any prior owner confirmation.
        let resolved = match crate::mcp::resolve_script_outbound(tx, &pid, &file, spec) {
            Ok(v) => v,
            Err(reason) => {
                report
                    .rejected
                    .push(format!("draft #{} ({oid}): {reason}", idx + 1));
                continue;
            }
        };

        let meta = OutboxMeta {
            subject: entry.subject.clone(),
            cc: entry.cc.clone(),
            reply_to: entry.reply_to.clone(),
            feishu_card: entry.feishu_card.clone().map(Box::new),
            mentions: entry.mentions.clone(),
            attachments: Vec::new(),
        };

        // Pre-validate git comment targets so broken drafts fail loudly instead of poisoning outbox.
        if matches!(
            resolved.channel,
            ChannelKind::GithubComment | ChannelKind::GitlabComment
        ) && let Err(reason) = git_comment::validate_comment_target(
            resolved.channel,
            &resolved.target_ref,
            meta.reply_to.as_deref(),
        ) {
            report
                .rejected
                .push(format!("draft #{} ({oid}): {reason}", idx + 1));
            continue;
        }

        let raw_idem = match entry.idem_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(k) => {
                if k.len() > MAX_SCRIPT_IDEM_KEY_BYTES || k.chars().any(char::is_control) {
                    report.rejected.push(format!(
                        "draft #{} ({oid}): idem_key 超过 {MAX_SCRIPT_IDEM_KEY_BYTES} 字节或含控制字符",
                        idx + 1
                    ));
                    continue;
                }
                let mut h = Sha256::new();
                h.update(project_id.as_bytes());
                h.update(b"\0");
                h.update(source_label.as_bytes());
                h.update(b"\0");
                h.update(k.as_bytes());
                format!("script:k:{}", &hex::encode(h.finalize())[..32])
            }
            None => {
                // Without an explicit `idem_key`, scope deduplication to this exact run timestamp
                // + index so recurring identical reminders on future runs are not silently dropped.
                let mut h = Sha256::new();
                h.update(project_id.as_bytes());
                h.update(b"\0");
                h.update(source_label.as_bytes());
                h.update(b"\0");
                h.update(tx.now().to_le_bytes());
                h.update(b"\0");
                h.update((idx as u64).to_le_bytes());
                h.update(b"\0");
                h.update(oid.as_bytes());
                h.update(b"\0");
                h.update(body.as_bytes());
                format!("script:r:{}", &hex::encode(h.finalize())[..32])
            }
        };

        let existed: bool = tx
            .prepare_cached("SELECT 1 FROM outbox WHERE idem_key = ?1")?
            .query_row([&raw_idem], |_| Ok(true))
            .optional()?
            .unwrap_or(false);
        if existed {
            report.deduplicated += 1;
            continue;
        }

        let req = SendRequest {
            origin_lane: MAIN_LANE_ID.to_owned(),
            origin_run: None,
            origin: Origin {
                kind: OriginKind::Job,
                label: format!("automation:{source_label}"),
            },
            project_id: Some(project_id.to_owned()),
            outbound_id: Some(oid.to_owned()),
            channel: resolved.channel,
            target_ref: resolved.target_ref,
            identity: resolved.identity,
            confirm: resolved.confirm_required,
            body: body.to_owned(),
            meta,
            send_by: entry.send_by,
        };
        tx.execute_batch("SAVEPOINT ut_script_draft")?;
        match enqueue_in_tx(tx, &req, Some(&raw_idem)) {
            Ok(_) => {
                tx.execute_batch("RELEASE SAVEPOINT ut_script_draft")?;
                report.queued += 1;
                let _ = tx.emit(EntityKind::Project, project_id, ChangeOp::Upsert);
            }
            Err(e) => {
                tx.execute_batch(
                    "ROLLBACK TO SAVEPOINT ut_script_draft; RELEASE SAVEPOINT ut_script_draft",
                )?;
                report
                    .rejected
                    .push(format!("draft #{} ({oid}): {e}", idx + 1));
            }
        }
    }
    Ok(report)
}
