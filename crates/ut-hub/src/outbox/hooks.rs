//! The outbox's share of `/api/v1` writes ([`CommandHooks`]), inside the write transaction that records
//! `client_ops`, then a wake-up after it commits:
//!
//! - `OutboxRetry`: same rules as [`super::Outbox::retry`] (shown version, approved current version,
//!   `unknown` needs the owner's word).
//! - `ApprovalDecide`: a client answer on a card, same rules as a Feishu click ([`super::Outbox::decide`]);
//!   paired clients are the owner's devices. A stale version is `conflict`.
//! - `OutboxEdit`: the owner's edit, version + 1, a new card asks again ([`super::Outbox::edit`]).
//!
//! After commit the hub's one [`Outbox`] wakes its card loop and its sender, so a client approval goes out
//! at once (not at the next sender tick) whether or not Feishu cards are on.

use rusqlite::OptionalExtension;
use ut_protocol::api::types::{LaneId, RunId};
use ut_protocol::api::views::EntityView;
use ut_protocol::api::{ApiError, Command, Decision, ErrorCode, WriteResult};
use ut_protocol::node::{Fence, WaitAnswer};

use super::{
    Click, DecideOutcome, EditBy, NotApplied, Outbox, OutboxError, Surface, decide_in_tx,
    discard_in_tx, edit_with_meta_in_tx, load_outbox, preflight_in_tx, restore_revision_in_tx,
    retry_in_tx,
};
use crate::api::{CommandHooks, WriteCtx, api_error, conflict, views};
use crate::node::NodeHub;
use crate::store::{StoreError, WriteTx};

/// Registered with the `/api/v1` server by `ut-hub`, over the hub's one outbox.
#[derive(Clone, Default)]
pub struct OutboxHooks {
    /// `None` only in tests that check the transaction alone.
    outbox: Option<Outbox>,
    answer_dispatch: Option<AnswerDispatch>,
}

#[derive(Clone)]
struct AnswerDispatch {
    store: crate::store::Store,
    nodes: NodeHub,
}

impl OutboxHooks {
    pub fn new(outbox: Outbox) -> Self {
        Self {
            outbox: Some(outbox),
            answer_dispatch: None,
        }
    }

    pub fn with_answer_dispatch(mut self, store: crate::store::Store, nodes: NodeHub) -> Self {
        self.answer_dispatch = Some(AnswerDispatch { store, nodes });
        self
    }
}

impl CommandHooks for OutboxHooks {
    fn write_in_tx(
        &self,
        tx: &WriteTx<'_>,
        ctx: &WriteCtx,
        cmd: &Command,
    ) -> Option<Result<WriteResult, Box<ApiError>>> {
        let r = match cmd {
            Command::OutboxRetry {
                outbox,
                draft_version,
                confirm_maybe_sent,
            } => retry_in_tx(
                tx,
                &outbox.0,
                *draft_version,
                confirm_maybe_sent.unwrap_or(false),
            )
            .map(|_| WriteResult::Done)
            .map_err(|e| to_api_with_latest(tx, &outbox.0, e)),
            Command::ApprovalDecide {
                approval,
                draft_version,
                decision,
            } => {
                let click = Click {
                    approval_id: approval.0.clone(),
                    surface: if ctx.surface == "android" {
                        Surface::Android
                    } else {
                        Surface::Desktop
                    },
                    actor_ref: ctx.device.0.clone(),
                    is_owner: true,
                    event_key: format!("{}:{}", ctx.device.0, ctx.client_op_id.0),
                    draft_version: *draft_version,
                    decision: decision.clone(),
                };
                decide_in_tx(tx, &click)
                    .map_err(to_api)
                    .and_then(|(outcome, _)| decided(tx, &approval.0, outcome))
            }
            Command::OutboxEdit {
                outbox,
                draft_version,
                text,
                feishu_card,
                mentions,
            } => load_outbox(tx, &outbox.0)
                .and_then(|row| row.ok_or_else(|| OutboxError::NotFound(outbox.0.clone())))
                .and_then(|row| {
                    if row.draft_version != *draft_version {
                        return Err(OutboxError::StaleVersion {
                            id: row.id.clone(),
                            current: row.draft_version,
                        });
                    }
                    edit_with_meta_in_tx(
                        tx,
                        &row,
                        text,
                        feishu_card.as_deref(),
                        mentions.as_deref(),
                        EditBy::Owner,
                        Some(&ctx.device.0),
                    )
                })
                .map(|_| WriteResult::Done)
                .map_err(|e| to_api_with_latest(tx, &outbox.0, e)),
            Command::OutboxPreflight {
                outbox,
                draft_version,
            } => preflight_in_tx(tx, &outbox.0, *draft_version)
                .map(WriteResult::Preflight)
                .map_err(|e| to_api_with_latest(tx, &outbox.0, e)),
            Command::OutboxRestoreRevision {
                outbox,
                draft_version,
                restore_version,
            } => restore_revision_in_tx(
                tx,
                &outbox.0,
                *draft_version,
                *restore_version,
                Some(&ctx.device.0),
            )
            .map(|_| WriteResult::Done)
            .map_err(|e| to_api_with_latest(tx, &outbox.0, e)),
            Command::OutboxDiscard { outbox } => {
                let surface = if ctx.surface == "android" {
                    Surface::Android
                } else {
                    Surface::Desktop
                };
                discard_in_tx(tx, &outbox.0, surface, &ctx.device.0)
                    .map(|_| WriteResult::Done)
                    .map_err(|e| to_api_with_latest(tx, &outbox.0, e))
            }
            _ => return None,
        };
        Some(r)
    }

    fn after_commit(&self, cmd: &Command) {
        if let Command::ApprovalDecide {
            approval, decision, ..
        } = cmd
            && let Some(dispatch) = &self.answer_dispatch
        {
            let dispatch = dispatch.clone();
            let approval = approval.0.clone();
            let decision = decision.clone();
            tokio::spawn(async move {
                dispatch_answer(dispatch, approval, decision).await;
            });
        }
        let Some(outbox) = &self.outbox else {
            return;
        };
        if matches!(
            cmd,
            Command::OutboxRetry { .. }
                | Command::OutboxDiscard { .. }
                | Command::ApprovalDecide { .. }
                | Command::OutboxEdit { .. }
                | Command::OutboxAiRevise { .. }
                | Command::OutboxRestoreRevision { .. }
        ) {
            outbox.cards_changed();
            outbox.kick_sender();
        }
    }
}

async fn dispatch_answer(dispatch: AnswerDispatch, approval_id: String, decision: Decision) {
    let row = match dispatch
        .store
        .read({
            let approval_id = approval_id.clone();
            move |c| {
                c.query_row(
                    "SELECT kind, request_id, run_id, attempt, status FROM approvals WHERE id = ?1",
                    [&approval_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, Option<u32>>(3)?,
                            r.get::<_, String>(4)?,
                        ))
                    },
                )
                .optional()
                .map_err(StoreError::from)
            }
        })
        .await
    {
        Ok(Some(row)) => row,
        _ => return,
    };
    let (kind, Some(request_id), Some(run_id), Some(attempt), status) = row else {
        return;
    };
    if !matches!(kind.as_str(), "ask" | "glance")
        || !matches!(status.as_str(), "approved" | "rejected")
    {
        return;
    }
    let placement = match dispatch.store.read({
        let run_id = run_id.clone();
        move |c| {
            c.query_row(
                "SELECT lane, node_id, epoch, attempt FROM runs WHERE id = ?1 AND status IN ('starting','running')",
                [&run_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<i64>>(2)?, r.get::<_, u32>(3)?)),
            ).optional().map_err(StoreError::from)
        }
    }).await {
        Ok(Some(p)) => p,
        _ => return,
    };
    let (lane, Some(node), epoch, current_attempt) = placement else {
        return;
    };
    if current_attempt != attempt {
        return;
    }
    let answer = match decision {
        Decision::Reply { text } => WaitAnswer::Reply { text },
        Decision::Choose { option } if option == "allow_class" => {
            let class = match dispatch
                .store
                .read({
                    let approval_id = approval_id.clone();
                    move |c| {
                        c.query_row(
                            "SELECT detail FROM approvals WHERE id = ?1",
                            [&approval_id],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()
                        .map_err(StoreError::from)
                    }
                })
                .await
            {
                Ok(Some(detail)) => detail,
                _ => return,
            };
            WaitAnswer::AllowClass { class }
        }
        Decision::Choose { option } => WaitAnswer::Option { option },
        Decision::Reject { .. } => WaitAnswer::Reject,
        _ => return,
    };
    let fence = Fence {
        lane: LaneId(lane),
        run: RunId(run_id),
        attempt,
        epoch: epoch.and_then(|e| u64::try_from(e).ok()),
    };
    if !dispatch
        .nodes
        .send_answer(approval_id, request_id, fence, answer)
    {
        tracing::warn!("waiting answer could not be queued because its node is offline or stale");
    } else {
        let _ = node;
    }
}

fn decided(
    tx: &WriteTx<'_>,
    approval_id: &str,
    outcome: DecideOutcome,
) -> Result<WriteResult, Box<ApiError>> {
    match outcome {
        DecideOutcome::Applied { .. } | DecideOutcome::Duplicate => Ok(WriteResult::Done),
        DecideOutcome::UnknownApproval => Err(Box::new(api_error(
            ErrorCode::NotFound,
            "no such approval".to_owned(),
        ))),
        DecideOutcome::NotApplied(NotApplied::StaleVersion { current }) => {
            let latest = views::approval(tx, approval_id)
                .ok()
                .flatten()
                .map(EntityView::Approval);
            Err(Box::new(conflict(
                format!("the card changed; current version is {current}"),
                latest,
            )))
        }
        DecideOutcome::NotApplied(NotApplied::AlreadyDecided(s)) => {
            let latest = views::approval(tx, approval_id)
                .ok()
                .flatten()
                .map(EntityView::Approval);
            Err(Box::new(conflict(
                format!("already decided ({s:?})"),
                latest,
            )))
        }
        DecideOutcome::NotApplied(NotApplied::NotOwner) => Err(Box::new(api_error(
            ErrorCode::Forbidden,
            "not the owner".to_owned(),
        ))),
        DecideOutcome::NotApplied(NotApplied::Unsupported) => Err(Box::new(api_error(
            ErrorCode::BadRequest,
            "this card does not offer that answer".to_owned(),
        ))),
    }
}

fn to_api_with_latest(tx: &WriteTx<'_>, outbox_id: &str, e: OutboxError) -> Box<ApiError> {
    if matches!(
        e,
        OutboxError::StaleVersion { .. } | OutboxError::NotEditable { .. }
    ) {
        let latest = views::outbox(tx, outbox_id)
            .ok()
            .flatten()
            .map(EntityView::Outbox);
        return Box::new(conflict(e.to_string(), latest));
    }
    to_api(e)
}

pub(crate) fn to_api(e: OutboxError) -> Box<ApiError> {
    let code = match &e {
        OutboxError::NotFound(_) => ErrorCode::NotFound,
        OutboxError::NotEditable { .. } | OutboxError::StaleVersion { .. } => ErrorCode::Conflict,
        OutboxError::Invalid(_) | OutboxError::RunNotActive(_) => ErrorCode::Forbidden,
        OutboxError::Store(_) => ErrorCode::Unavailable,
    };
    Box::new(api_error(code, e.to_string()))
}
