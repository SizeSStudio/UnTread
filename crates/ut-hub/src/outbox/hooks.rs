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
use ut_protocol::api::types::{LaneId, Origin, OriginKind, RunId};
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

async fn dispatch_answer(dispatch: AnswerDispatch, approval_id: String, _decision: Decision) {
    let _ = dispatch
        .store
        .write({
            let approval_id = approval_id.clone();
            move |tx| {
                tx.execute(
                    "UPDATE approvals
                     SET answer_delivery_status = 'pending', answer_delivery_error = NULL,
                         answer_delivery_updated_at = ?2
                     WHERE id = ?1 AND status IN ('approved', 'rejected')
                       AND answer_delivery_status IS NULL",
                    rusqlite::params![approval_id, tx.now()],
                )?;
                Ok::<_, StoreError>(())
            }
        })
        .await;
    retry_answer_delivery(dispatch.nodes, approval_id).await;
}

/// Reconcile decided ACP cards after commit, node reconnect, or a command timeout.
/// The approval row is the durable queue. `NodeHub` retains only the in-flight command.
pub(crate) async fn retry_answer_deliveries(nodes: NodeHub) {
    let ids = match nodes
        .store()
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT id FROM approvals
                 WHERE kind IN ('ask', 'glance')
                   AND status IN ('approved', 'rejected')
                   AND request_id IS NOT NULL AND run_id IS NOT NULL AND attempt IS NOT NULL
                   AND (answer_delivery_status IS NULL OR answer_delivery_status IN ('pending', 'retry')
                        OR (answer_delivery_status = 'sending'
                            AND answer_delivery_updated_at < ?1))
                 ORDER BY decided_at, id",
            )?;
            let ids = stmt
                .query_map([crate::store::now_ms() - 60_000], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, StoreError>(ids)
        })
        .await
    {
        Ok(ids) => ids,
        Err(e) => {
            tracing::warn!(error = %e, "could not scan waiting answer deliveries");
            return;
        }
    };
    for id in ids {
        retry_answer_delivery(nodes.clone(), id).await;
    }
}

async fn retry_answer_delivery(nodes: NodeHub, approval_id: String) {
    let delivery_attempt = match nodes
        .store()
        .write({
            let approval_id = approval_id.clone();
            move |tx| {
                let now = tx.now();
                let changed = tx.execute(
                    "UPDATE approvals
                     SET answer_delivery_status = 'sending',
                         answer_delivery_attempts = COALESCE(answer_delivery_attempts, 0) + 1,
                         answer_delivery_error = NULL, answer_delivery_updated_at = ?2
                     WHERE id = ?1 AND status IN ('approved', 'rejected')
                       AND (answer_delivery_status IS NULL
                            OR answer_delivery_status IN ('pending', 'retry')
                            OR (answer_delivery_status = 'sending'
                                AND answer_delivery_updated_at < ?2 - 60_000))",
                    rusqlite::params![approval_id, now],
                )?;
                if changed == 0 {
                    return Ok::<_, StoreError>(None);
                }
                let attempt = tx.query_row(
                    "SELECT answer_delivery_attempts FROM approvals WHERE id = ?1",
                    [&approval_id],
                    |r| r.get::<_, i64>(0),
                )?;
                Ok(Some(attempt))
            }
        })
        .await
    {
        Ok(Some(attempt)) => attempt,
        Ok(None) => return,
        Err(e) => {
            tracing::warn!(approval = %approval_id, error = %e, "could not claim waiting answer delivery");
            return;
        }
    };

    let row = match nodes
        .store()
        .read({
            let approval_id = approval_id.clone();
            move |c| {
                c.query_row(
                    "SELECT request_id, run_id, attempt, status, decision_json, class, forwarded
                     FROM approvals WHERE id = ?1",
                    [&approval_id],
                    |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, Option<u32>>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, Option<String>>(4)?,
                            r.get::<_, Option<String>>(5)?,
                            r.get::<_, bool>(6)?,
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
    let (Some(request_id), Some(run_id), Some(attempt), status, decision_json, class, forwarded) =
        row
    else {
        return;
    };
    if !matches!(status.as_str(), "approved" | "rejected") {
        return;
    }
    let Some(decision_json) = decision_json else {
        mark_answer_delivery(
            &nodes,
            &approval_id,
            delivery_attempt,
            "failed",
            "approval has no decision",
        )
        .await;
        return;
    };
    let Ok(decision) = serde_json::from_str::<Decision>(&decision_json) else {
        mark_answer_delivery(
            &nodes,
            &approval_id,
            delivery_attempt,
            "failed",
            "approval decision is invalid",
        )
        .await;
        return;
    };
    let placement = match nodes
        .store()
        .read({
            let run_id = run_id.clone();
            move |c| {
                c.query_row(
                    "SELECT lane, node_id, epoch, attempt, status FROM runs WHERE id = ?1",
                    [&run_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, Option<i64>>(2)?,
                            r.get::<_, u32>(3)?,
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
        Ok(Some(p)) => p,
        _ => {
            mark_answer_delivery(
                &nodes,
                &approval_id,
                delivery_attempt,
                "failed",
                "originating run is missing",
            )
            .await;
            return;
        }
    };
    let (lane, Some(_node), epoch, current_attempt, lifecycle) = placement else {
        mark_answer_delivery(
            &nodes,
            &approval_id,
            delivery_attempt,
            "retry",
            "originating node is unavailable",
        )
        .await;
        return;
    };
    if !forwarded && !matches!(lifecycle.as_str(), "starting" | "running") {
        mark_answer_delivery(
            &nodes,
            &approval_id,
            delivery_attempt,
            "failed",
            "originating run is no longer active",
        )
        .await;
        return;
    }
    if !forwarded && current_attempt != attempt {
        mark_answer_delivery(
            &nodes,
            &approval_id,
            delivery_attempt,
            "failed",
            "answer attempt is stale",
        )
        .await;
        return;
    }
    let answer = match decision {
        Decision::Reply { text } => WaitAnswer::Reply { text },
        Decision::Choose { option } if option == "allow_class" => {
            let Some(class) = class.filter(|class| !class.trim().is_empty()) else {
                mark_answer_delivery(
                    &nodes,
                    &approval_id,
                    delivery_attempt,
                    "failed",
                    "allow_class has no risk class",
                )
                .await;
                return;
            };
            WaitAnswer::AllowClass { class }
        }
        Decision::Choose { option } => WaitAnswer::Option { option },
        Decision::Reject { .. } => WaitAnswer::Reject,
        _ => {
            mark_answer_delivery(
                &nodes,
                &approval_id,
                delivery_attempt,
                "failed",
                "decision cannot answer an ACP wait",
            )
            .await;
            return;
        }
    };
    let fence = Fence {
        lane: LaneId(lane),
        run: RunId(run_id),
        attempt,
        epoch: epoch.and_then(|e| u64::try_from(e).ok()),
    };
    if forwarded {
        // Forwarded cards intentionally never target the old responder. They become a barrier input
        // for the next session on the same lane, retaining the original question and answer.
        let text = format!(
            "[UnTread] A waiting request from the previous session was answered.\n\nQuestion: {}\nAnswer: {}",
            approval_question(&nodes, &approval_id).await,
            answer_text(&answer),
        );
        let lane = fence.lane.clone();
        let post = nodes
            .lanes()
            .post(ut_hub_lane_event(&lane, &approval_id, text));
        if post.await.is_ok() {
            mark_answer_delivery(&nodes, &approval_id, delivery_attempt, "forwarded", "").await;
        } else {
            mark_answer_delivery(
                &nodes,
                &approval_id,
                delivery_attempt,
                "retry",
                "could not queue forwarded answer",
            )
            .await;
        }
    } else if !nodes.send_answer(
        approval_id.clone(),
        delivery_attempt,
        request_id,
        fence,
        answer,
    ) {
        mark_answer_delivery(
            &nodes,
            &approval_id,
            delivery_attempt,
            "retry",
            "node is offline or has a stale session",
        )
        .await;
    }
}

fn answer_text(answer: &WaitAnswer) -> String {
    match answer {
        WaitAnswer::Reply { text } => text.clone(),
        WaitAnswer::Option { option } => option.clone(),
        WaitAnswer::AllowClass { class } => format!("allow class: {class}"),
        WaitAnswer::Reject => "rejected".into(),
    }
}

fn ut_hub_lane_event(lane: &LaneId, approval_id: &str, text: String) -> crate::lane::LaneEvent {
    crate::lane::LaneEvent {
        lane: lane.clone(),
        kind: crate::lane::InputKind::System,
        source: "approval_forwarded".into(),
        source_msg_id: approval_id.to_owned(),
        origin: Origin {
            kind: OriginKind::System,
            label: "hub".into(),
        },
        device: None,
        payload: crate::lane::InputPayload {
            text,
            exclusive: true,
            data: serde_json::json!({ "approval_id": approval_id }),
            ..Default::default()
        },
        not_before: None,
    }
}

async fn approval_question(nodes: &NodeHub, approval_id: &str) -> String {
    let id = approval_id.to_owned();
    nodes
        .store()
        .read(move |c| {
            c.query_row("SELECT title FROM approvals WHERE id = ?1", [&id], |r| {
                r.get(0)
            })
            .optional()
            .map_err(StoreError::from)
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| "waiting request".into())
}

async fn mark_answer_delivery(
    nodes: &NodeHub,
    approval_id: &str,
    delivery_attempt: i64,
    status: &str,
    error: &str,
) {
    let id = approval_id.to_owned();
    let status = status.to_owned();
    let error = (!error.is_empty()).then(|| error.to_owned());
    let _ = nodes
        .store()
        .write(move |tx| {
            tx.execute(
                "UPDATE approvals SET answer_delivery_status = ?2, answer_delivery_error = ?3,
                         answer_delivery_updated_at = ?4
                 WHERE id = ?1 AND answer_delivery_status = 'sending'
                   AND answer_delivery_attempts = ?5",
                rusqlite::params![id, status, error, tx.now(), delivery_attempt],
            )?;
            Ok::<_, StoreError>(())
        })
        .await;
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
