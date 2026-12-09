//! The MCP layer's view of the outbox (`untread.send`, #357 `mcp/outbox.rs` at `bfabbbd`).
//!
//! #357 is not merged yet, so the trait and its request/result types are mirrored here with the same
//! signatures (its `StubOutboxPort` stays in #357); whichever lands second replaces its copy with a
//! re-export of the other. [`Outbox`] implements it for real: synchronous, inside the caller's
//! transaction.
//!
//! Division of work (※ round 2/3): MCP hands over only "target + body + idempotency key (≤ 50 chars)"
//! plus the confirmation rule it derived from `ut-project.yaml`. Everything else happens here, once:
//! - an [`OutboxTarget::Name`] is resolved to an internal id from the hub's own tables (refused when it
//!   matches nothing or more than one), and the card's display name is looked up from the resolved id
//!   and locked into the hash, so an injected agent cannot make the card say one group while the row
//!   targets another;
//! - `meta.reply_to` is checked against the resolved target;
//! - the run's side effect is counted (`note_side_effect`) in the same transaction, and a run that is no
//!   longer active gets [`OutboxPortError::RunNotActive`];
//! - the caller's `idem_key` is kept as the row's key (a retried MCP call finds its row); the key handed
//!   to the channel is derived from it per draft version by [`super::channel_idem_key`].

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ut_protocol::api::policy::outbox_preimage;
use ut_protocol::api::types::Origin;
use ut_protocol::api::types::{
    ApprovalId, LaneId, OriginKind, OutboundId, OutboxId, ProjectId, RunId, TsMs,
};
use ut_protocol::api::views::{ChannelKind, Identity, OutboxMeta, OutboxStatus};

use super::{Outbox, OutboxError, SendRequest, enqueue_in_tx, names_kind, parse_tag, refs_named};
use crate::lane::note_side_effect;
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

impl From<OutboxError> for OutboxPortError {
    fn from(e: OutboxError) -> Self {
        match e {
            OutboxError::Store(s) => Self::Store(s),
            OutboxError::RunNotActive(_) => Self::RunNotActive,
            other => Self::Invalid(other.to_string()),
        }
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
    let hex = hex::encode(Sha256::digest(raw));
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
    /// From [`Outbox`]: the stored `outbox.content_hash`, i.e. the v2 hash (`outbox_preimage_v2`, the
    /// looked-up display name included), the same value the approval locks.
    pub content_hash: String,
    pub confirm_required: bool,
}

/// Boundary trait implemented by `src/outbox/` (and `StubOutboxPort` in #357's tests/bootstrap).
///
/// Both methods run inside the caller's `BEGIN IMMEDIATE` transaction and must not do I/O other
/// than SQLite; an `Err` from either rolls back everything the caller did in that transaction.
///
/// Contract for implementations (#357 `bfabbbd` round 3 #7). The caller already validated the
/// request; the implementation enforces the safety rules again rather than trusting it:
/// - **Owner identity**: force `confirm_required = true` for `Identity::Owner`, then call
///   [`EnqueueOutboxRequest::validate`] (baseline 1; bots never send email, README Q13).
/// - **Targets**: [`OutboxTarget::Ref`] is an internal id fixed by `ut-project.yaml`.
///   [`OutboxTarget::Name`] is a name the agent typed: on `feishu_chat` / `feishu_dm` resolve it to
///   exactly one internal id from the hub's own tables (`names`, `project_bindings`) and refuse
///   when it matches none or several (重名拒绝, never pick one); on `email` it is the literal
///   address(es) and on `*_comment` the literal `<repo>#<n>`. A `Name` target always needs
///   confirmation: set `confirm_required = true` even if the caller did not.
/// - **Display**: the name shown on the card comes from the implementation's own tables, never
///   from the agent.
/// - **`reply_to`**: only for Feishu (`feishu_chat`, `feishu_dm`); it must be a stored message
///   (`messages`, `surface = 'feishu'`). In a chat, `chat_ref` equals the resolved target; in a
///   DM, the message is `p2p` (`media_json.chat_type`) and its `sender_ref` equals the resolved
///   person. Anything else is refused.
/// - **Side effect**: call `note_side_effect(req.origin_run)` exactly once, inside `enqueue_tx`,
///   and return [`OutboxPortError::RunNotActive`] when it reports `false`.
/// - **Idempotency**: keep `req.idem_key` as the row's and the channel's idempotency key.
/// - **Result**: `content_hash` in [`EnqueueOutboxResult`] is the implementation's own hash of
///   what it will send (after resolving), not anything MCP computed.
pub trait OutboxPort: Send + Sync + 'static {
    /// The row already queued under `idem_key`, if any (a retried MCP call).
    fn find_tx(
        &self,
        tx: &WriteTx<'_>,
        idem_key: &str,
    ) -> Result<Option<EnqueueOutboxResult>, OutboxPortError>;

    /// Inserts a new `queued_unsent` row (and its approval card when confirmation is required),
    /// following the contract on the trait.
    fn enqueue_tx(
        &self,
        tx: &WriteTx<'_>,
        req: EnqueueOutboxRequest,
    ) -> Result<EnqueueOutboxResult, OutboxPortError>;
}

/// [`OutboxTarget`] → internal id. A name is looked up in the name cache and project bindings of the
/// channel's kind and must match exactly one id; channels without names (email, comments) use the
/// string itself, which reads the same to the owner as on the wire.
fn resolve_target(
    tx: &WriteTx<'_>,
    channel: ChannelKind,
    target: &OutboxTarget,
) -> Result<String, OutboxPortError> {
    let (OutboxTarget::Name(name), Some(kind)) = (target, names_kind(channel)) else {
        return Ok(target.as_str().trim().to_owned());
    };
    let name = name.trim();
    match refs_named(tx, kind, name)?.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(OutboxPortError::Invalid(format!(
            "cannot resolve `{name}` to a known {kind}"
        ))),
        _ => Err(OutboxPortError::Invalid(format!(
            "`{name}` names several {kind}s; register it in ut-project.yaml"
        ))),
    }
}

impl OutboxPort for Outbox {
    fn find_tx(
        &self,
        tx: &WriteTx<'_>,
        idem_key: &str,
    ) -> Result<Option<EnqueueOutboxResult>, OutboxPortError> {
        let row = tx
            .prepare_cached(
                "SELECT id, status, approval_id, content_hash, confirm_required
                 FROM outbox WHERE idem_key = ?1",
            )?
            .query_row(params![idem_key], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, bool>(4)?,
                ))
            })
            .optional()?;
        let Some((id, status, approval_id, content_hash, confirm_required)) = row else {
            return Ok(None);
        };
        let status = parse_tag(&status)
            .ok_or_else(|| OutboxPortError::Unavailable(format!("unknown status {status}")))?;
        Ok(Some(EnqueueOutboxResult {
            outbox_id: OutboxId(id),
            status,
            approval_id: approval_id.map(ApprovalId),
            content_hash,
            confirm_required,
        }))
    }

    fn enqueue_tx(
        &self,
        tx: &WriteTx<'_>,
        mut req: EnqueueOutboxRequest,
    ) -> Result<EnqueueOutboxResult, OutboxPortError> {
        // Baseline 1 and the trait contract (#357 bfabbbd): owner sends and agent-typed names
        // always require confirmation regardless of caller flags.
        if req.identity == Identity::Owner || matches!(req.target, OutboxTarget::Name(_)) {
            req.confirm_required = true;
        }
        req.validate()?;
        let target_ref = resolve_target(tx, req.channel, &req.target)?;
        let send = SendRequest {
            origin_lane: req.origin_lane.0.clone(),
            origin_run: Some(req.origin_run.0.clone()),
            origin: Origin {
                kind: req.origin_kind,
                label: req.origin_label.clone(),
            },
            project_id: req.project_id.as_ref().map(|p| p.0.clone()),
            outbound_id: req.outbound_id.as_ref().map(|o| o.0.clone()),
            channel: req.channel,
            target_ref,
            identity: req.identity,
            confirm: req.confirm_required,
            body: req.body.clone(),
            meta: req.meta.clone(),
            send_by: req.send_by,
        };
        // Counted here, once (#357 no longer counts in `server.rs`); `Outbox::enqueue` counts on its
        // own path. Any later refusal rolls the count back with the caller's transaction.
        if !note_side_effect(tx, &req.origin_run).map_err(OutboxError::from)? {
            return Err(OutboxPortError::RunNotActive);
        }
        let rec = enqueue_in_tx(tx, &send, Some(req.idem_key.as_str()))?;
        let content_hash: String = tx.query_row(
            "SELECT content_hash FROM outbox WHERE id = ?1",
            [&rec.outbox_id],
            |r| r.get(0),
        )?;
        if rec.approval_id.is_some() {
            self.cards_changed();
        }
        Ok(EnqueueOutboxResult {
            outbox_id: OutboxId(rec.outbox_id),
            status: rec.status,
            approval_id: rec.approval_id.map(ApprovalId),
            content_hash,
            confirm_required: req.confirm_required,
        })
    }
}
