//! The MCP layer's view of the outbox (`untread.send`, #357 `mcp/outbox.rs`).
//!
//! #357 is not merged yet, so the trait and its request/result types are mirrored here with the same
//! signatures; whichever lands second replaces its copy with a re-export of the other (merge order is the
//! integrator's call). [`Outbox`] implements it for real: synchronous, inside the caller's transaction.
//!
//! Differences from the stub that matter for 底线 1:
//! - `target_display` in the request is ignored: the outbox looks the name up from `target_ref` and locks
//!   it into the hash, so an injected agent cannot make the card say one group while the row targets
//!   another.
//! - The caller's `idem_key` is kept as the row's key (a retried MCP call finds its row); the key handed
//!   to the channel is shortened to ≤ 50 characters by [`super::channel_idem_key`] at send time.
//! - The caller counts the run's side effect (`note_side_effect`) before `enqueue_tx`; the outbox refuses
//!   a run that is not active rather than counting twice.

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use ut_protocol::api::policy::outbox_preimage;
use ut_protocol::api::types::Origin;
use ut_protocol::api::types::{
    ApprovalId, LaneId, OriginKind, OutboundId, OutboxId, ProjectId, RunId, TsMs,
};
use ut_protocol::api::views::{ChannelKind, Identity, OutboxMeta, OutboxStatus};

use super::{Outbox, OutboxError, SendRequest, enqueue_in_tx, parse_tag};
use crate::store::{StoreError, WriteTx};

/// Errors returned by [`OutboxPort`].
#[derive(Debug, thiserror::Error)]
pub enum OutboxPortError {
    #[error("invalid outbox request: {0}")]
    Invalid(String),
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
            other => Self::Invalid(other.to_string()),
        }
    }
}

/// Request handed from `untread.send` to the outbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnqueueOutboxRequest {
    pub project_id: Option<ProjectId>,
    pub origin_lane: LaneId,
    pub origin_run: RunId,
    pub origin_kind: OriginKind,
    pub origin_label: String,
    pub outbound_id: Option<OutboundId>,
    pub channel: ChannelKind,
    pub target_ref: String,
    /// Ignored by [`Outbox`]: the outbox looks the display name up itself (底线 1, #364 review).
    pub target_display: String,
    pub identity: Identity,
    /// Forced `true` whenever `identity == Identity::Owner` (baseline 1).
    pub confirm_required: bool,
    pub body: String,
    pub meta: OutboxMeta,
    pub send_by: Option<TsMs>,
    /// Written to `outbox.idem_key`: one MCP call → one row.
    pub idem_key: String,
}

impl EnqueueOutboxRequest {
    /// Baseline invariants before calling an outbox implementation.
    pub fn validate(&self) -> Result<(), OutboxPortError> {
        if self.body.trim().is_empty() {
            return Err(OutboxPortError::Invalid("body cannot be empty".into()));
        }
        if self.target_ref.trim().is_empty() {
            return Err(OutboxPortError::Invalid(
                "target_ref cannot be empty".into(),
            ));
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

    /// Fingerprint of what was asked (v1 preimage, no display name): the MCP layer folds it into its
    /// idempotency key. The stored `outbox.content_hash` is the v2 hash with the looked-up name.
    pub fn content_hash(&self) -> String {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(outbox_preimage(
            self.identity,
            self.channel,
            &self.target_ref,
            &self.meta,
            &self.body,
        )))
    }
}

/// Immediate acknowledgement returned by `untread.send`; `status` is always `queued_unsent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnqueueOutboxResult {
    pub outbox_id: OutboxId,
    pub status: OutboxStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<ApprovalId>,
    pub content_hash: String,
    pub confirm_required: bool,
}

/// Boundary trait the MCP layer calls. Both methods run inside the caller's `BEGIN IMMEDIATE`
/// transaction and do no I/O other than SQLite; an `Err` rolls back everything the caller did.
pub trait OutboxPort: Send + Sync + 'static {
    /// The row already queued under `idem_key`, if any (a retried MCP call).
    fn find_tx(
        &self,
        tx: &WriteTx<'_>,
        idem_key: &str,
    ) -> Result<Option<EnqueueOutboxResult>, OutboxPortError>;

    /// Inserts a new `queued_unsent` row (and its approval card when confirmation is required).
    fn enqueue_tx(
        &self,
        tx: &WriteTx<'_>,
        req: EnqueueOutboxRequest,
    ) -> Result<EnqueueOutboxResult, OutboxPortError>;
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
        if req.identity == Identity::Owner {
            req.confirm_required = true;
        }
        req.validate()?;
        // The caller counted the side effect; still refuse a run nobody is tracking any more.
        let active = tx
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM runs WHERE id = ?1 AND status IN ('starting', 'running'))",
            )?
            .query_row([&req.origin_run.0], |r| r.get::<_, bool>(0))?;
        if !active {
            return Err(OutboxPortError::Invalid(format!(
                "run {} is no longer active; nothing was queued",
                req.origin_run.0
            )));
        }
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
            target_ref: req.target_ref.clone(),
            identity: req.identity,
            confirm: req.confirm_required,
            body: req.body.clone(),
            meta: req.meta.clone(),
            send_by: req.send_by,
        };
        let idem = (!req.idem_key.is_empty()).then_some(req.idem_key.as_str());
        let rec = enqueue_in_tx(tx, &send, idem)?;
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
