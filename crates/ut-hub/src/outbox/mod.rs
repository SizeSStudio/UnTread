//! Outbox and send approvals (12 §3.3, §7.3 `ApprovalOutbox`; schema.md「外发」).
//!
//! - `untread.send` lands here as [`Outbox::enqueue`]: one row in `outbox` with status `queued_unsent`,
//!   returned at once. The calling run keeps going; nothing has been sent.
//! - Anything that needs confirming (everything as the owner — 底线 1 — and bot sends with `confirm`) also
//!   gets one `approvals(kind = send)` row. Approving locks `approved_hash = content_hash`; editing bumps the
//!   version in place, clears the lock and sends the card back to `pending`.
//! - [`Outbox::decide`] records every click in `approval_actions` (`event_key` dedups Feishu's repeated
//!   events; the partial unique index lets one click per card take effect).
//! - [`sender::Sender`] is the only code that moves a row to `sending`, and only when the lock still matches.
//!
//! Every state change that the originating lane should know about (approved, rejected, sent, waiting for
//! auth, failed) becomes an `inputs` row on that lane, so its next run sees the real status.

pub mod cards;
pub mod lark_cli;
pub mod sender;
pub mod transport;

use std::sync::Arc;

use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ut_protocol::api::Decision;
use ut_protocol::api::policy::outbox_preimage;
use ut_protocol::api::types::{Origin, OriginKind};
use ut_protocol::api::views::{
    ApprovalOption, ApprovalOptionKind, ApprovalStatus, ChannelKind, Identity, OutboxMeta,
    OutboxStatus,
};

use crate::feishu::LaneWake;
use crate::feishu::internal_id::contains_internal_id;
use crate::store::{Store, StoreError, WriteTx, ids};

#[cfg(test)]
mod model_tests;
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

/// snake_case name of a unit enum (the form every enum column stores).
pub(crate) fn tag<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v)
        .map(|s| s.trim_matches('"').to_owned())
        .unwrap_or_default()
}

pub(crate) fn parse_tag<T: serde::de::DeserializeOwned>(s: &str) -> Option<T> {
    serde_json::from_value(Value::String(s.to_owned())).ok()
}

/// `outbox.content_hash`: hex sha256 of the protocol preimage.
pub fn content_hash(
    identity: Identity,
    channel: ChannelKind,
    target_ref: &str,
    meta: &OutboxMeta,
    body: &str,
) -> String {
    hex::encode(Sha256::digest(outbox_preimage(
        identity, channel, target_ref, meta, body,
    )))
}

/// What a run asks to send (`untread.send`, resolved by the MCP layer: target as internal id + display name).
#[derive(Debug, Clone)]
pub struct SendRequest {
    pub origin_lane: String,
    pub origin_run: Option<String>,
    pub origin: Origin,
    pub project_id: Option<String>,
    /// `ut-project.yaml` outbound id, if the send came through one.
    pub outbound_id: Option<String>,
    pub channel: ChannelKind,
    /// Internal id (`oc_…` / `ou_…` / message id / address). Never leaves the hub.
    pub target_ref: String,
    /// What a person sees: group or person name. Must not itself be an internal id.
    pub target_display: String,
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
    /// This click took effect.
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
}

impl EditBy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Patrol => "patrol",
            Self::Owner => "owner",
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

/// Shared handle: store + lane wake. Cheap to clone.
#[derive(Clone)]
pub struct Outbox {
    store: Store,
    wake: Arc<dyn LaneWake>,
}

impl std::fmt::Debug for Outbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Outbox").finish_non_exhaustive()
    }
}

/// An event for the lane that asked to send. Keyed so re-running the same transition cannot add it twice.
pub(crate) fn lane_event(
    tx: &WriteTx<'_>,
    lane: &str,
    key: &str,
    payload: &Value,
) -> rusqlite::Result<bool> {
    let n = tx
        .prepare_cached(
            "INSERT INTO inputs(lane, kind, source, source_msg_id, origin_kind, origin_label, payload_json, status, ts)
             VALUES (?1, 'outbox', 'outbox', ?2, 'system', '发件箱', ?3, 'received', ?4)
             ON CONFLICT(source, source_msg_id) DO NOTHING",
        )?
        .execute(params![lane, key, payload.to_string(), tx.now()])?;
    Ok(n > 0)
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

pub(crate) fn approval_title(identity: Identity, target_display: &str) -> String {
    match identity {
        Identity::Owner => format!("以你的名义发到「{target_display}」"),
        Identity::Bot => format!("以机器人名义发到「{target_display}」"),
    }
}

pub(crate) fn approval_detail(meta: &OutboxMeta, body: &str) -> String {
    let mut d = String::new();
    if let Some(s) = &meta.subject {
        d.push_str(&format!("主题：{s}\n"));
    }
    if !meta.cc.is_empty() {
        d.push_str(&format!("抄送：{}\n", meta.cc.join("、")));
    }
    if meta.reply_to.is_some() {
        d.push_str("（回复原消息）\n");
    }
    if !d.is_empty() {
        d.push('\n');
    }
    d.push_str(body);
    d
}

fn validate(req: &SendRequest) -> Result<(), OutboxError> {
    if req.body.trim().is_empty() {
        return Err(OutboxError::Invalid("body is empty".into()));
    }
    if req.target_ref.trim().is_empty() {
        return Err(OutboxError::Invalid("target is empty".into()));
    }
    // The card shows `target_display`; an unresolved id there would leak onto the owner's screen (§6-2).
    if req.target_display.trim().is_empty() || contains_internal_id(&req.target_display) {
        return Err(OutboxError::Invalid(
            "target has no display name; resolve the group or person name first".into(),
        ));
    }
    if req.identity == Identity::Bot && req.channel == ChannelKind::Email {
        return Err(OutboxError::Invalid(
            "bot identity cannot send email (README Q13)".into(),
        ));
    }
    Ok(())
}

/// Row fields the decision and edit paths need.
struct OutboxRow {
    id: String,
    origin_lane: String,
    status: String,
    identity: Identity,
    channel: ChannelKind,
    target_ref: String,
    target_display: String,
    meta: OutboxMeta,
    draft_version: u32,
    approval_id: Option<String>,
}

fn load_outbox(tx: &rusqlite::Connection, id: &str) -> Result<Option<OutboxRow>, OutboxError> {
    let row = tx
        .prepare_cached(
            "SELECT id, origin_lane, status, identity, channel, target_ref, target_display, meta_json,
                    draft_version, approval_id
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
                r.get::<_, u32>(8)?,
                r.get::<_, Option<String>>(9)?,
            ))
        })
        .optional()?;
    let Some((id, lane, status, identity, channel, target_ref, target_display, meta, v, ap)) = row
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

/// Result of an edit: the new version and the card that now has to approve it (a new card when the old
/// one had already been decided).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edited {
    pub draft_version: u32,
    pub approval_id: Option<String>,
}

/// Edit inside an existing write transaction.
fn edit_in_tx(
    tx: &WriteTx<'_>,
    row: &OutboxRow,
    body: &str,
    by: EditBy,
    by_ref: Option<&str>,
) -> Result<Edited, OutboxError> {
    if !EDITABLE.contains(&row.status.as_str()) {
        return Err(OutboxError::NotEditable {
            id: row.id.clone(),
            status: row.status.clone(),
        });
    }
    if body.trim().is_empty() {
        return Err(OutboxError::Invalid("body is empty".into()));
    }
    let v = row.draft_version + 1;
    let hash = content_hash(row.identity, row.channel, &row.target_ref, &row.meta, body);
    let now = tx.now();
    tx.prepare_cached(
        "INSERT INTO outbox_revisions(outbox_id, draft_version, body, content_hash, by_kind, by_ref, ts)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![row.id, v, body, hash, by.as_str(), by_ref, now])?;
    // Back to the start: the old approval was for other text. Attempts restart too (new content, new chances).
    tx.prepare_cached(
        "UPDATE outbox SET body = ?2, draft_version = ?3, content_hash = ?4, approved_hash = NULL,
                preflight_json = NULL, status = 'queued_unsent', attempts = 0, next_try_at = NULL,
                error_json = NULL, updated_at = ?5
         WHERE id = ?1",
    )?
    .execute(params![row.id, body, v, hash, now])?;
    let mut approval_id = row.approval_id.clone();
    if let Some(ap) = &row.approval_id {
        let status: String =
            tx.query_row("SELECT status FROM approvals WHERE id = ?1", [ap], |r| {
                r.get(0)
            })?;
        if status == "pending" {
            // Same card, new version: clicks on the old version stop counting (draft_version is the lock).
            tx.prepare_cached(
                "UPDATE approvals SET draft_version = ?2, detail = ?3 WHERE id = ?1",
            )?
            .execute(params![ap, v, approval_detail(&row.meta, body)])?;
        } else {
            // A card takes effect once (`approval_actions_once`), so text changed after a decision needs a
            // new card; the old one is marked superseded and points to it.
            let new_ap = ids::new_id("ap");
            tx.prepare_cached(
                "INSERT INTO approvals(id, kind, status, origin_lane, run_id, task_id, outbox_id, draft_version,
                                       title, detail, options_json, expires_at, trigger_msg_ref, created_at)
                 SELECT ?2, kind, 'pending', origin_lane, run_id, task_id, outbox_id, ?3, title, ?4, options_json,
                        expires_at, trigger_msg_ref, ?5
                 FROM approvals WHERE id = ?1",
            )?
            .execute(params![ap, new_ap, v, approval_detail(&row.meta, body), now])?;
            tx.execute(
                "UPDATE approvals SET status = 'superseded', superseded_by = ?2 WHERE id = ?1",
                params![ap, new_ap],
            )?;
            tx.execute(
                "UPDATE outbox SET approval_id = ?2 WHERE id = ?1",
                params![row.id, new_ap],
            )?;
            approval_id = Some(new_ap);
        }
    }
    Ok(Edited {
        draft_version: v,
        approval_id,
    })
}

impl Outbox {
    pub fn new(store: Store, wake: Arc<dyn LaneWake>) -> Self {
        Self { store, wake }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub(crate) fn wake_all(&self, lanes: &[String]) {
        for l in lanes {
            self.wake.wake(l);
        }
    }

    /// `untread.send`: store the draft (and its card), return at once. Never blocks on the owner.
    pub async fn enqueue(&self, req: SendRequest) -> Result<SendReceipt, OutboxError> {
        validate(&req)?;
        self.store.write(move |tx| enqueue_in_tx(tx, &req)).await
    }

    /// Records one click; applies it if it is the first decisive one from the owner on the current version.
    /// `Approve { text: Some(..) }` on a send card = edit, then approve the new version in the same transaction.
    pub async fn decide(&self, click: Click) -> Result<DecideOutcome, OutboxError> {
        let (outcome, lanes) = self.store.write(move |tx| decide_in_tx(tx, &click)).await?;
        self.wake_all(&lanes);
        Ok(outcome)
    }

    /// `OutboxEdit`: same row, version + 1, old lock cleared; the card asks again (in place while still
    /// pending, a new card if it had been decided).
    pub async fn edit(
        &self,
        outbox_id: &str,
        body: String,
        by: EditBy,
        by_ref: Option<String>,
    ) -> Result<Edited, OutboxError> {
        let id = outbox_id.to_owned();
        self.store
            .write(move |tx| {
                let row = load_outbox(tx, &id)?.ok_or_else(|| OutboxError::NotFound(id.clone()))?;
                edit_in_tx(tx, &row, &body, by, by_ref.as_deref())
            })
            .await
    }

    /// `OutboxRetry`: a `failed` / `expired` row goes back to the queue with its lock and idempotency key
    /// unchanged (the channel dedups on the key, so a retry after an ambiguous failure cannot double-send).
    pub async fn retry(&self, outbox_id: &str) -> Result<OutboxStatus, OutboxError> {
        let id = outbox_id.to_owned();
        self.store
            .write(move |tx| {
                let row = load_outbox(tx, &id)?.ok_or_else(|| OutboxError::NotFound(id.clone()))?;
                if !matches!(row.status.as_str(), "failed" | "expired") {
                    return Err(OutboxError::NotEditable {
                        id: id.clone(),
                        status: row.status,
                    });
                }
                // Confirmed rows keep their lock only if it still matches; otherwise they need a new approval.
                let next: String = tx.query_row(
                    "SELECT CASE WHEN confirm_required = 0 THEN 'queued_unsent'
                                 WHEN approved_hash = content_hash AND approval_id IS NOT NULL THEN 'approved'
                                 ELSE 'queued_unsent' END
                     FROM outbox WHERE id = ?1",
                    [&id],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "UPDATE outbox SET status = ?2, attempts = 0, next_try_at = NULL, error_json = NULL,
                            send_by = NULL, updated_at = ?3
                     WHERE id = ?1",
                    params![id, next, tx.now()],
                )?;
                Ok(parse_tag(&next).unwrap_or(OutboxStatus::QueuedUnsent))
            })
            .await
    }

    /// I replied myself where the draft was going (or the trigger was withdrawn): drop the draft and its card.
    pub async fn invalidate(&self, outbox_id: &str, why: &str) -> Result<bool, OutboxError> {
        let id = outbox_id.to_owned();
        let why = why.to_owned();
        let (changed, lanes) = self
            .store
            .write(move |tx| {
                let Some(row) = load_outbox(tx, &id)? else {
                    return Ok::<_, OutboxError>((false, vec![]));
                };
                if !matches!(
                    row.status.as_str(),
                    "queued_unsent" | "approved" | "awaiting_auth"
                ) {
                    return Ok((false, vec![]));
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
                let mut lanes = vec![];
                if lane_event(
                    tx,
                    &row.origin_lane,
                    &format!("{id}:invalidated"),
                    &json!({ "outbox_id": id, "status": "invalidated", "target": row.target_display, "reason": why }),
                )? {
                    lanes.push(row.origin_lane);
                }
                Ok((true, lanes))
            })
            .await?;
        self.wake_all(&lanes);
        Ok(changed)
    }
}

fn enqueue_in_tx(tx: &WriteTx<'_>, req: &SendRequest) -> Result<SendReceipt, OutboxError> {
    let id = ids::new_id("ob");
    let now = tx.now();
    let confirm = req.identity == Identity::Owner || req.confirm;
    let meta_json = serde_json::to_string(&req.meta)?;
    let hash = content_hash(
        req.identity,
        req.channel,
        &req.target_ref,
        &req.meta,
        &req.body,
    );
    tx.prepare_cached(
        "INSERT INTO outbox(id, project_id, origin_lane, origin_run, origin_kind, origin_label, outbound_id,
                            channel, target_ref, target_display, identity, confirm_required, body, meta_json,
                            content_hash, status, idem_key, send_by, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 'queued_unsent', ?1, ?16, ?17, ?17)",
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
        req.target_ref,
        req.target_display,
        tag(&req.identity),
        confirm,
        req.body,
        meta_json,
        hash,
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
            "INSERT INTO approvals(id, kind, status, origin_lane, run_id, outbox_id, draft_version, title, detail,
                                   options_json, expires_at, trigger_msg_ref, created_at)
             VALUES (?1, 'send', 'pending', ?2, ?3, ?4, 1, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?
        .execute(params![
            ap,
            req.origin_lane,
            req.origin_run,
            id,
            approval_title(req.identity, &req.target_display),
            approval_detail(&req.meta, &req.body),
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

fn decide_in_tx(
    tx: &WriteTx<'_>,
    click: &Click,
) -> Result<(DecideOutcome, Vec<String>), OutboxError> {
    let seen = tx
        .prepare_cached("SELECT 1 FROM approval_actions WHERE event_key = ?1")?
        .exists([&click.event_key])?;
    if seen {
        return Ok((DecideOutcome::Duplicate, vec![]));
    }
    let ap = tx
        .prepare_cached(
            "SELECT kind, status, draft_version, outbox_id, origin_lane FROM approvals WHERE id = ?1",
        )?
        .query_row([&click.approval_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, u32>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .optional()?;
    let Some((kind, status, version, outbox_id, origin_lane)) = ap else {
        return Ok((DecideOutcome::UnknownApproval, vec![]));
    };
    let status: ApprovalStatus = parse_tag(&status).unwrap_or(ApprovalStatus::Voided);

    let record = |applied: bool, version: u32, note: Option<String>| -> rusqlite::Result<()> {
        tx.prepare_cached(
            "INSERT INTO approval_actions(approval_id, ts, surface, actor_ref, event_key, action, draft_version, applied, note)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?
        .execute(params![
            click.approval_id,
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

    let refuse = |why: NotApplied| -> Result<(DecideOutcome, Vec<String>), OutboxError> {
        record(false, click.draft_version, Some(format!("{why:?}")))?;
        Ok((DecideOutcome::NotApplied(why), vec![]))
    };
    if !click.is_owner {
        return refuse(NotApplied::NotOwner);
    }
    if status != ApprovalStatus::Pending {
        return refuse(NotApplied::AlreadyDecided(status));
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

    let mut version = version;
    let mut lanes = Vec::new();
    let mut outbox_change = None;
    let row = match (&outbox_id, is_send) {
        (Some(ob), true) => load_outbox(tx, ob)?,
        _ => None,
    };
    if let (Decision::Approve { text: Some(t) }, Some(row)) = (&click.decision, &row)
        && !t.trim().is_empty()
    {
        // The card is pending (checked above), so the edit keeps this approval id.
        version =
            edit_in_tx(tx, row, t, EditBy::Owner, Some(click.actor_ref.as_str()))?.draft_version;
    }

    let new_status = match click.decision {
        Decision::Reject { .. } => ApprovalStatus::Rejected,
        _ => ApprovalStatus::Approved,
    };
    record(true, version, None)?;
    let device = matches!(click.surface, Surface::Desktop | Surface::Android)
        .then_some(click.actor_ref.as_str());
    tx.prepare_cached(
        "UPDATE approvals SET status = ?2, decision_json = ?3, decided_by_device = ?4, decided_via = ?5,
                decided_at = ?6
         WHERE id = ?1",
    )?
    .execute(params![
        click.approval_id,
        tag(&new_status),
        serde_json::to_string(&click.decision)?,
        device,
        click.surface.as_str(),
        tx.now(),
    ])?;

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
        let key = format!("{}:{}:v{version}", row.id, tag(&ob_status));
        if lane_event(
            tx,
            &row.origin_lane,
            &key,
            &json!({
                "outbox_id": row.id,
                "status": tag(&ob_status),
                "target": row.target_display,
                "draft_version": version,
                "reason": reason,
                "via": click.surface.as_str(),
            }),
        )? {
            lanes.push(row.origin_lane.clone());
        }
        outbox_change = Some((row.id, ob_status));
    } else if lane_event(
        tx,
        &origin_lane,
        &format!("{}:{}", click.approval_id, tag(&new_status)),
        &json!({
            "approval_id": click.approval_id,
            "status": tag(&new_status),
            "decision": click.decision,
        }),
    )? {
        lanes.push(origin_lane);
    }
    Ok((
        DecideOutcome::Applied {
            status: new_status,
            outbox: outbox_change,
        },
        lanes,
    ))
}
