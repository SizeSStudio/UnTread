//! Real [`OutboxPort`] implementation backed by [`Outbox`] (`untread.send`, 12 §3.3).
//!
//! The trait and its request/result types live in [`crate::mcp::outbox`] (#357, merged on
//! `refactor/rust-v030`) and are re-exported here. [`Outbox`] implements it synchronously inside
//! the caller's `BEGIN IMMEDIATE` transaction:
//! - an [`OutboxTarget::Name`] is resolved to an internal id from the hub's own tables (refused
//!   when it matches nothing or more than one, trimmed consistently), and the card's display name
//!   is looked up from the resolved id and locked into the hash, so an injected agent cannot make
//!   the card say one group while the row targets another;
//! - `meta.reply_to` is checked against the resolved target;
//! - the run's side effect is counted (`note_side_effect`) in the same transaction, and a run that
//!   is no longer active gets [`OutboxPortError::RunNotActive`];
//! - the caller's `idem_key` is kept as the row's key (a retried MCP call finds its row); the key
//!   handed to the channel is derived from it per draft version by [`super::channel_idem_key`].

use rusqlite::{OptionalExtension, params};
use ut_protocol::api::types::{ApprovalId, Origin, OutboxId};
use ut_protocol::api::views::{ChannelKind, Identity};

pub use crate::mcp::outbox::{
    EnqueueOutboxRequest, EnqueueOutboxResult, IDEM_KEY_MAX_CHARS, OutboxPort, OutboxPortError,
    OutboxTarget, short_idem_key,
};

use super::{Outbox, OutboxError, SendRequest, enqueue_in_tx, names_kind, parse_tag, refs_named};
use crate::lane::note_side_effect;
use crate::store::WriteTx;

impl From<OutboxError> for OutboxPortError {
    fn from(e: OutboxError) -> Self {
        match e {
            OutboxError::Store(s) => Self::Store(s),
            OutboxError::RunNotActive(_) => Self::RunNotActive,
            other => Self::Invalid(other.to_string()),
        }
    }
}

/// [`OutboxTarget`] → internal id. A name is looked up in the name cache and project bindings of the
/// channel's kind (compared after trimming whitespace) and must match exactly one id; channels
/// without names (email, comments) use the string itself, which reads the same to the owner as on
/// the wire.
fn resolve_target(
    tx: &WriteTx<'_>,
    channel: ChannelKind,
    target: &OutboxTarget,
) -> Result<String, OutboxPortError> {
    let (OutboxTarget::Name(name), Some(kind)) = (target, names_kind(channel)) else {
        let raw = target.as_str();
        if names_kind(channel).is_none() && raw.contains(['\r', '\n']) {
            return Err(OutboxPortError::Invalid(
                "target contains control characters".into(),
            ));
        }
        return Ok(raw.trim().to_owned());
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

    /// Called after the MCP layer's transaction committed: cards re-sync, and a no-confirm draft goes now.
    fn notify_cards_changed(&self) {
        self.cards_changed();
        self.kick_sender();
    }
}
