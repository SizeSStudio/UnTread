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

use ut_protocol::api::views::{BotOutboundRulesReply, EntityView};
use ut_protocol::api::{ApiError, Command, ErrorCode, WriteResult};

use super::{
    Click, DecideOutcome, EditBy, NotApplied, Outbox, OutboxError, Surface, bot_allow,
    decide_in_tx, discard_in_tx, edit_with_meta_in_tx, load_outbox, preflight_in_tx,
    restore_revision_in_tx, retry_in_tx,
};
use crate::api::{CommandHooks, WriteCtx, api_error, conflict, views};
use crate::store::WriteTx;

/// Registered with the `/api/v1` server by `ut-hub`, over the hub's one outbox.
#[derive(Clone, Default)]
pub struct OutboxHooks {
    /// `None` only in tests that check the transaction alone.
    outbox: Option<Outbox>,
}

impl OutboxHooks {
    pub fn new(outbox: Outbox) -> Self {
        Self {
            outbox: Some(outbox),
        }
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
            Command::BotOutboundRuleAdd { channel, target } => {
                let owner_ref = self.outbox.as_ref().and_then(Outbox::owner_ref);
                bot_allow::add_by_target_in_tx(tx, *channel, target, owner_ref)
                    .and_then(|_| bot_allow::list_rules(tx).map_err(OutboxError::Store))
                    .map(|rules| WriteResult::BotOutboundRules(BotOutboundRulesReply { rules }))
                    .map_err(to_api)
            }
            Command::BotOutboundRuleToggle { rule_id, enabled } => {
                bot_allow::set_enabled_in_tx(tx, rule_id, *enabled)
                    .and_then(|opt| {
                        opt.ok_or_else(|| OutboxError::NotFound(rule_id.clone()))?;
                        bot_allow::list_rules(tx).map_err(OutboxError::Store)
                    })
                    .map(|rules| WriteResult::BotOutboundRules(BotOutboundRulesReply { rules }))
                    .map_err(to_api)
            }
            Command::BotOutboundRuleDelete { rule_id } => bot_allow::delete_in_tx(tx, rule_id)
                .and_then(|deleted| {
                    if !deleted {
                        return Err(OutboxError::NotFound(rule_id.clone()));
                    }
                    bot_allow::list_rules(tx).map_err(OutboxError::Store)
                })
                .map(|rules| WriteResult::BotOutboundRules(BotOutboundRulesReply { rules }))
                .map_err(to_api),
            _ => return None,
        };
        Some(r)
    }

    fn after_commit(&self, cmd: &Command) {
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

fn decided(
    tx: &WriteTx<'_>,
    approval_id: &str,
    outcome: DecideOutcome,
) -> Result<WriteResult, Box<ApiError>> {
    match outcome {
        DecideOutcome::Applied { .. } | DecideOutcome::Duplicate => Ok(WriteResult::Done),
        DecideOutcome::UnknownApproval => {
            Err(Box::new(api_error(ErrorCode::NotFound, "no such approval".to_owned())))
        }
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
            Err(Box::new(conflict(format!("already decided ({s:?})"), latest)))
        }
        DecideOutcome::NotApplied(NotApplied::NotOwner) => {
            Err(Box::new(api_error(ErrorCode::Forbidden, "not the owner".to_owned())))
        }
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
