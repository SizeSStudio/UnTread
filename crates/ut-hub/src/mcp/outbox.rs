//! Outbox boundary trait for `untread.send` (12 §3.3) plus a testable stub implementation.
//!
//! The real outbox + approval workflow lives in the parallel Feishu/outbox package (`src/outbox/`).
//! `ut-hub::mcp` depends only on [`OutboxPort`] so the two packages evolve independently and wire
//! together without circular coupling.

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use ut_protocol::api::policy::outbox_preimage;
use ut_protocol::api::types::{
    ApprovalId, LaneId, OriginKind, OutboundId, OutboxId, ProjectId, RunId, TsMs,
};
use ut_protocol::api::views::{ChannelKind, Identity, OutboxMeta, OutboxStatus};

use super::token::sha256_hex;
use crate::store::ids::new_id;

/// Errors returned by [`OutboxPort::enqueue`].
#[derive(Debug, thiserror::Error)]
pub enum OutboxPortError {
    #[error("invalid outbox request: {0}")]
    Invalid(String),
    #[error("outbox unavailable: {0}")]
    Unavailable(String),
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
    /// Forced `true` whenever `identity == Identity::Owner` (baseline 1).
    pub confirm_required: bool,
    pub body: String,
    pub meta: OutboxMeta,
    pub send_by: Option<TsMs>,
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
pub trait OutboxPort: Send + Sync + 'static {
    fn enqueue<'a>(
        &'a self,
        req: EnqueueOutboxRequest,
    ) -> Pin<Box<dyn Future<Output = Result<EnqueueOutboxResult, OutboxPortError>> + Send + 'a>>;
}

/// In-memory stub outbox for PR ① / unit tests before the real `src/outbox/` implementation wires in.
#[derive(Debug, Default)]
pub struct StubOutboxPort {
    recorded: Mutex<Vec<(EnqueueOutboxRequest, EnqueueOutboxResult)>>,
}

impl StubOutboxPort {
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of every request accepted by this stub (for assertions in tests).
    pub fn recorded(&self) -> Vec<(EnqueueOutboxRequest, EnqueueOutboxResult)> {
        self.recorded.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl OutboxPort for StubOutboxPort {
    fn enqueue<'a>(
        &'a self,
        mut req: EnqueueOutboxRequest,
    ) -> Pin<Box<dyn Future<Output = Result<EnqueueOutboxResult, OutboxPortError>> + Send + 'a>>
    {
        Box::pin(async move {
            // Baseline 1: owner-identity sends always require approval regardless of caller flags.
            if req.identity == Identity::Owner {
                req.confirm_required = true;
            }
            req.validate()?;
            let content_hash = req.content_hash();
            let outbox_id = OutboxId(new_id("ob"));
            let approval_id = req.confirm_required.then(|| ApprovalId(new_id("ap")));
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
        })
    }
}
