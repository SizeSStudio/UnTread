//! Outbox boundary trait for `untread.send` (12 §3.3) plus a testable stub implementation.
//!
//! The real outbox + approval workflow lives in the parallel Feishu/outbox package (`src/outbox/`).
//! `ut-hub::mcp` depends only on [`OutboxPort`] so the two packages evolve independently and wire
//! together without circular coupling.
//!
//! Division of work (round 2, ※): MCP hands over only "target + body + idempotency key (≤ 50
//! chars)" plus the confirmation rule it derived from `ut-project.yaml`. Everything else happens
//! once, inside the outbox: resolving a name to an internal id, the display name shown on the card
//! (an agent-supplied display name was a way to make a card say one group and send to another),
//! checking `reply_to`, and counting the run's side effect (`note_side_effect`).
//!
//! The port works inside the caller's write transaction (review #12): `untread.send` looks up its
//! idempotency key and the port counts the side effect and inserts the outbox row in ONE `ut.db`
//! transaction, so a retry never queues twice and a queued message is never missing from
//! `runs.side_effects` (which decides whether a restart may re-run the turn).

use std::sync::Mutex;

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use ut_protocol::api::policy::outbox_preimage;
use ut_protocol::api::types::{
    ApprovalId, LaneId, OriginKind, OutboundId, OutboxId, ProjectId, RunId, TsMs,
};
use ut_protocol::api::views::{ChannelKind, Identity, OutboxMeta, OutboxStatus};

use super::token::{origin_to_str, sha256_hex};
use crate::store::ids::new_id;
use crate::store::{StoreError, WriteTx};

/// `lark-cli --idempotency-key` accepts at most 50 characters; the key is cut on the hub side so
/// every outbox implementation can pass it through unchanged.
pub const IDEM_KEY_MAX_CHARS: usize = 50;

/// Errors returned by [`OutboxPort`].
#[derive(Debug, thiserror::Error)]
pub enum OutboxPortError {
    #[error("invalid outbox request: {0}")]
    Invalid(String),
    /// `note_side_effect` found the run no longer `starting`/`running`.
    #[error("run is no longer active; nothing was queued")]
    RunNotActive,
    #[error("outbox unavailable: {0}")]
    Unavailable(String),
    #[error("store: {0}")]
    Store(#[from] StoreError),
}

impl From<rusqlite::Error> for OutboxPortError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Store(StoreError::from(e))
    }
}

/// Where `untread.send` wants the message to go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum OutboxTarget {
    /// Internal ref fixed by `ut-project.yaml` (a bound chat / person, the registered email
    /// recipients, or a `<repo>#<n>` item of a registered source). The outbox still looks up the
    /// display name itself.
    Ref(String),
    /// A name the agent gave for an unregistered target. The outbox resolves it to an internal id
    /// (refusing when it cannot); MCP never stores it as `target_ref`.
    Name(String),
}

impl OutboxTarget {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Ref(s) | Self::Name(s) => s,
        }
    }

    fn tag(&self) -> &'static str {
        match self {
            Self::Ref(_) => "ref",
            Self::Name(_) => "name",
        }
    }
}

/// Request handed from `untread.send` to the hub's outbox subsystem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnqueueOutboxRequest {
    pub project_id: Option<ProjectId>,
    pub origin_lane: LaneId,
    pub origin_run: RunId,
    pub origin_kind: OriginKind,
    pub origin_label: String,
    pub outbound_id: Option<OutboundId>,
    pub channel: ChannelKind,
    pub target: OutboxTarget,
    pub identity: Identity,
    /// Forced `true` whenever `identity == Identity::Owner` (baseline 1), the target is not
    /// registered in `ut-project.yaml` (※ review #11), a relaxation there is not owner-confirmed yet
    /// (※ N2), or a non-`Full` run sends through another project's outbound (※ N5).
    pub confirm_required: bool,
    pub body: String,
    /// `reply_to` is passed through; the outbox checks it belongs to the resolved target.
    pub meta: OutboxMeta,
    pub send_by: Option<TsMs>,
    /// Written to `outbox.idem_key` and used as the channel-side key: one MCP call → one row.
    /// At most [`IDEM_KEY_MAX_CHARS`].
    pub idem_key: String,
}

impl EnqueueOutboxRequest {
    /// Validates baseline invariants before calling an outbox implementation:
    /// - Body and target must be non-empty; the idempotency key fits the channel's limit.
    /// - `Identity::Owner` MUST require confirmation (baseline 1).
    /// - `Identity::Bot` cannot send email (README Q13).
    pub fn validate(&self) -> Result<(), OutboxPortError> {
        if self.body.trim().is_empty() {
            return Err(OutboxPortError::Invalid("body cannot be empty".into()));
        }
        if self.target.as_str().trim().is_empty() {
            return Err(OutboxPortError::Invalid("target cannot be empty".into()));
        }
        if self.idem_key.is_empty() || self.idem_key.chars().count() > IDEM_KEY_MAX_CHARS {
            return Err(OutboxPortError::Invalid(format!(
                "idem_key must be 1..={IDEM_KEY_MAX_CHARS} characters"
            )));
        }
        if self.identity == Identity::Owner && !self.confirm_required {
            return Err(OutboxPortError::Invalid(
                "owner-identity sends must always require confirmation (baseline 1)".into(),
            ));
        }
        if self.identity == Identity::Bot && self.channel == ChannelKind::Email {
            return Err(OutboxPortError::Invalid(
                "email cannot be sent as bot (README Q13)".into(),
            ));
        }
        Ok(())
    }

    /// Bytes the MCP idempotency key is derived from: everything the agent asked for, before the
    /// outbox resolves anything (the resolved `content_hash` is the outbox's business).
    pub fn request_preimage(&self) -> Vec<u8> {
        let target = format!("{}:{}", self.target.tag(), self.target.as_str());
        outbox_preimage(self.identity, self.channel, &target, &self.meta, &self.body)
    }
}

/// Shortens an arbitrary key to `<prefix><hex>` of at most [`IDEM_KEY_MAX_CHARS`] characters by
/// hashing it (the raw key may be arbitrarily long and is not needed once hashed).
pub fn short_idem_key(prefix: &str, raw: &[u8]) -> String {
    let hex = sha256_hex(raw);
    let room = IDEM_KEY_MAX_CHARS
        .saturating_sub(prefix.chars().count())
        .min(40);
    format!("{prefix}{}", &hex[..room])
}

/// Immediate acknowledgement returned by `untread.send` (12 §3.3).
/// `status` is always [`OutboxStatus::QueuedUnsent`] — the message has NOT been sent yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnqueueOutboxResult {
    pub outbox_id: OutboxId,
    pub status: OutboxStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<ApprovalId>,
    pub content_hash: String,
    pub confirm_required: bool,
}

/// Boundary trait implemented by `src/outbox/` (and [`StubOutboxPort`] in tests/bootstrap).
///
/// Both methods run inside the caller's `BEGIN IMMEDIATE` transaction and must not do I/O other
/// than SQLite; an `Err` from either rolls back everything the caller did in that transaction.
pub trait OutboxPort: Send + Sync + 'static {
    /// The row already queued under `idem_key`, if any (a retried MCP call).
    fn find_tx(
        &self,
        tx: &WriteTx<'_>,
        idem_key: &str,
    ) -> Result<Option<EnqueueOutboxResult>, OutboxPortError>;

    /// Inserts a new `queued_unsent` row (and its approval card when confirmation is required).
    ///
    /// The implementation, in this transaction and exactly once:
    /// - resolves [`OutboxTarget::Name`] to an internal id and looks up the display name for the
    ///   card from its own tables (refusing when it cannot);
    /// - checks `meta.reply_to` belongs to the resolved target;
    /// - calls `note_side_effect(req.origin_run)` and returns [`OutboxPortError::RunNotActive`]
    ///   when it reports `false`;
    /// - keeps `req.idem_key` as the row's (and the channel's) idempotency key.
    fn enqueue_tx(
        &self,
        tx: &WriteTx<'_>,
        req: EnqueueOutboxRequest,
    ) -> Result<EnqueueOutboxResult, OutboxPortError>;
}

/// Minimal outbox for unit tests and bootstrap before `src/outbox/` lands: resolves names through
/// `names` / `project_bindings`, counts the side effect and writes the real `outbox` row (so the
/// idempotency key and rollback are exercised against `ut.db`), but creates no approval card row
/// and never sends.
#[derive(Debug, Default)]
pub struct StubOutboxPort {
    recorded: Mutex<Vec<(StubRecord, EnqueueOutboxResult)>>,
}

/// What [`StubOutboxPort`] queued: the request plus what it resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StubRecord {
    pub req: EnqueueOutboxRequest,
    pub target_ref: String,
    pub target_display: String,
}

impl StubOutboxPort {
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests this stub inserted (for assertions; may include rows of a transaction that later
    /// rolled back — tests count `outbox` rows for that).
    pub fn recorded(&self) -> Vec<(StubRecord, EnqueueOutboxResult)> {
        self.recorded.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

/// `names.kind` / `project_bindings.kind` a channel's targets live under.
fn name_kind(channel: ChannelKind) -> Option<&'static str> {
    match channel {
        ChannelKind::FeishuChat => Some("chat"),
        ChannelKind::FeishuDm => Some("person"),
        _ => None,
    }
}

/// Name → internal id (unregistered target) or id → display name (registered), the way the real
/// outbox does it: from the hub's own tables, never from the agent.
fn stub_resolve(
    tx: &WriteTx<'_>,
    req: &EnqueueOutboxRequest,
) -> Result<(String, String), OutboxPortError> {
    let Some(kind) = name_kind(req.channel) else {
        // Email recipients and `<repo>#<n>` items read the same to the owner as on the wire.
        let t = req.target.as_str().trim().to_owned();
        return Ok((t.clone(), t));
    };
    match &req.target {
        OutboxTarget::Name(name) => {
            let mut stmt = tx.prepare_cached(
                "SELECT ref FROM names WHERE kind = ?1 AND display = ?2
                 UNION SELECT ref FROM project_bindings WHERE kind = ?1 AND display = ?2",
            )?;
            let refs: Vec<String> = stmt
                .query_map(params![kind, name.trim()], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            match refs.as_slice() {
                [one] => Ok((one.clone(), name.trim().to_owned())),
                [] => Err(OutboxPortError::Invalid(format!(
                    "cannot resolve `{}` to a known {kind}",
                    name.trim()
                ))),
                _ => Err(OutboxPortError::Invalid(format!(
                    "`{}` names several {kind}s; register it in ut-project.yaml",
                    name.trim()
                ))),
            }
        }
        OutboxTarget::Ref(r) => {
            let display: Option<String> = tx
                .query_row(
                    "SELECT display FROM names WHERE kind = ?1 AND ref = ?2
                     UNION SELECT display FROM project_bindings WHERE kind = ?1 AND ref = ?2
                     LIMIT 1",
                    params![kind, r],
                    |row| row.get(0),
                )
                .optional()?;
            let display = display.ok_or_else(|| {
                OutboxPortError::Invalid("no display name known for the target".into())
            })?;
            Ok((r.clone(), display))
        }
    }
}

/// `reply_to` must be a message of the resolved target (until the real outbox checks it, #364).
fn stub_check_reply_to(
    tx: &WriteTx<'_>,
    meta: &OutboxMeta,
    target_ref: &str,
) -> Result<(), OutboxPortError> {
    let Some(reply_to) = meta.reply_to.as_deref() else {
        return Ok(());
    };
    let ok: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM messages WHERE msg_ref = ?1 AND chat_ref = ?2 LIMIT 1",
            params![reply_to, target_ref],
            |r| r.get(0),
        )
        .optional()?;
    if ok.is_none() {
        return Err(OutboxPortError::Invalid(
            "reply_to is not a message of the target".into(),
        ));
    }
    Ok(())
}

impl OutboxPort for StubOutboxPort {
    fn find_tx(
        &self,
        tx: &WriteTx<'_>,
        idem_key: &str,
    ) -> Result<Option<EnqueueOutboxResult>, OutboxPortError> {
        let row = tx
            .query_row(
                "SELECT id, status, approval_id, content_hash, confirm_required
                 FROM outbox WHERE idem_key = ?1",
                params![idem_key],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((id, status, approval_id, content_hash, confirm)) = row else {
            return Ok(None);
        };
        let status: OutboxStatus = serde_json::from_value(serde_json::Value::String(status))
            .map_err(|e| OutboxPortError::Unavailable(e.to_string()))?;
        Ok(Some(EnqueueOutboxResult {
            outbox_id: OutboxId(id),
            status,
            approval_id: approval_id.map(ApprovalId),
            content_hash,
            confirm_required: confirm != 0,
        }))
    }

    fn enqueue_tx(
        &self,
        tx: &WriteTx<'_>,
        mut req: EnqueueOutboxRequest,
    ) -> Result<EnqueueOutboxResult, OutboxPortError> {
        // Baseline 1: owner-identity sends always require approval regardless of caller flags.
        if req.identity == Identity::Owner {
            req.confirm_required = true;
        }
        req.validate()?;
        let (target_ref, target_display) = stub_resolve(tx, &req)?;
        stub_check_reply_to(tx, &req.meta, &target_ref)?;
        if !note_side_effect(tx, &req.origin_run)? {
            return Err(OutboxPortError::RunNotActive);
        }
        let content_hash = sha256_hex(&outbox_preimage(
            req.identity,
            req.channel,
            &target_ref,
            &req.meta,
            &req.body,
        ));
        let outbox_id = OutboxId(new_id("ob"));
        let approval_id = req.confirm_required.then(|| ApprovalId(new_id("ap")));
        let tag = |v: serde_json::Value| v.as_str().unwrap_or_default().to_owned();
        let now = tx.now();
        tx.execute(
            "INSERT INTO outbox(id, project_id, origin_lane, origin_run, origin_kind, origin_label,
                                outbound_id, channel, target_ref, target_display, identity,
                                confirm_required, body, meta_json, content_hash, approval_id,
                                status, idem_key, send_by, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                     'queued_unsent', ?17, ?18, ?19, ?19)",
            params![
                outbox_id.0,
                req.project_id.as_ref().map(|p| p.0.clone()),
                req.origin_lane.0,
                req.origin_run.0,
                origin_to_str(req.origin_kind),
                req.origin_label,
                req.outbound_id.as_ref().map(|o| o.0.clone()),
                tag(serde_json::to_value(req.channel).unwrap_or_default()),
                target_ref,
                target_display,
                tag(serde_json::to_value(req.identity).unwrap_or_default()),
                i64::from(req.confirm_required),
                req.body,
                serde_json::to_string(&req.meta).unwrap_or_else(|_| "{}".to_owned()),
                content_hash,
                approval_id.as_ref().map(|a| a.0.clone()),
                req.idem_key,
                req.send_by,
                now,
            ],
        )?;
        let result = EnqueueOutboxResult {
            outbox_id,
            status: OutboxStatus::QueuedUnsent,
            approval_id,
            content_hash,
            confirm_required: req.confirm_required,
        };
        if let Ok(mut guard) = self.recorded.lock() {
            guard.push((
                StubRecord {
                    req,
                    target_ref,
                    target_display,
                },
                result.clone(),
            ));
        }
        Ok(result)
    }
}

/// Counts a side effect on a live run (`runs.side_effects`, schema.md): after a hub restart such a
/// run is marked `interrupted` instead of re-run. `false` = the run is not `starting`/`running`.
///
/// Same statement as `lane::note_side_effect` in #361. Called by the outbox implementation (here:
/// [`StubOutboxPort`]), not by `untread.send`, so it happens exactly once per queued message.
pub(crate) fn note_side_effect(tx: &WriteTx<'_>, run: &RunId) -> rusqlite::Result<bool> {
    let n = tx
        .prepare_cached(
            "UPDATE runs SET side_effects = side_effects + 1 WHERE id = ?1 AND status IN ('starting', 'running')",
        )?
        .execute([&run.0])?;
    Ok(n == 1)
}
