//! Outbox boundary trait for `untread.send` (12 §3.3) plus a testable stub implementation.
//!
//! The real outbox + approval workflow lives in the parallel Feishu/outbox package (`src/outbox/`).
//! `ut-hub::mcp` depends only on [`OutboxPort`] so the two packages evolve independently and wire
//! together without circular coupling.
//!
//! The port works inside the caller's write transaction (review #12): `untread.send` looks up its
//! idempotency key, counts the run's side effect and inserts the outbox row in ONE `ut.db`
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
    pub target_ref: String,
    pub target_display: String,
    pub identity: Identity,
    /// Forced `true` whenever `identity == Identity::Owner` (baseline 1) or the target is not
    /// registered in `ut-project.yaml` (※ review #11).
    pub confirm_required: bool,
    pub body: String,
    pub meta: OutboxMeta,
    pub send_by: Option<TsMs>,
    /// Written to `outbox.idem_key`: one MCP call → one row → one channel-side idempotency key.
    pub idem_key: String,
}
impl EnqueueOutboxRequest {
    /// Validates baseline invariants before calling an outbox implementation:
    /// - Body and target must be non-empty.
    /// - `Identity::Owner` MUST require confirmation (baseline 1).
    /// - `Identity::Bot` cannot send email (README Q13).
    pub fn validate(&self) -> Result<(), OutboxPortError> {
        if self.body.trim().is_empty() {
            return Err(OutboxPortError::Invalid("body cannot be empty".into()));
        }
        if self.target_ref.trim().is_empty() || self.target_display.trim().is_empty() {
            return Err(OutboxPortError::Invalid(
                "target_ref and target_display cannot be empty".into(),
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

    /// Computes `sha256(policy::outbox_preimage(..))` matching `outbox.content_hash`.
    pub fn content_hash(&self) -> String {
        let preimage = outbox_preimage(
            self.identity,
            self.channel,
            &self.target_ref,
            &self.meta,
            &self.body,
        );
        sha256_hex(&preimage)
    }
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
    fn enqueue_tx(
        &self,
        tx: &WriteTx<'_>,
        req: EnqueueOutboxRequest,
    ) -> Result<EnqueueOutboxResult, OutboxPortError>;
}

/// Minimal outbox for unit tests and bootstrap before `src/outbox/` lands: writes the real
/// `outbox` row (so the idempotency key and rollback are exercised against `ut.db`) but creates no
/// approval card row and never sends.
#[derive(Debug, Default)]
pub struct StubOutboxPort {
    recorded: Mutex<Vec<(EnqueueOutboxRequest, EnqueueOutboxResult)>>,
}

impl StubOutboxPort {
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests this stub inserted (for assertions; may include rows of a transaction that later
    /// rolled back — tests count `outbox` rows for that).
    pub fn recorded(&self) -> Vec<(EnqueueOutboxRequest, EnqueueOutboxResult)> {
        self.recorded.lock().map(|g| g.clone()).unwrap_or_default()
    }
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
        let content_hash = req.content_hash();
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
                req.target_ref,
                req.target_display,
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
            guard.push((req, result.clone()));
        }
        Ok(result)
    }
}

/// Counts a side effect on a live run (`runs.side_effects`, schema.md): after a hub restart such a
/// run is marked `interrupted` instead of re-run. `false` = the run is not `starting`/`running`.
///
/// Same statement as `lane::note_side_effect` in #361; call that instead once it is merged.
pub(crate) fn note_side_effect(tx: &WriteTx<'_>, run: &RunId) -> rusqlite::Result<bool> {
    let n = tx
        .prepare_cached(
            "UPDATE runs SET side_effects = side_effects + 1 WHERE id = ?1 AND status IN ('starting', 'running')",
        )?
        .execute([&run.0])?;
    Ok(n == 1)
}
