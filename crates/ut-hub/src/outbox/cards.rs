//! Approval cards on Feishu (12 §6-7: with only Feishu on the phone, every send card can be approved there).
//!
//! - [`ApprovalCards::sync`] posts a card (bot → owner's DM) for each pending approval without one and
//!   re-renders, in place, every card whose content changed since it was last pushed (decided, superseded
//!   by an edit, sent, failed …). [`ApprovalCards::run`] calls it whenever the outbox signals a change.
//! - The card shows exactly what will be sent: title with the looked-up target name, the reply context,
//!   and the body verbatim (the outbox refuses bodies with bare internal ids instead of the card hiding
//!   them). A body too long for a card is cut with「已截断，共 N 字」and that card has no approve button:
//!   the owner approves after reading it all in a client.
//! - Clicks arrive as `card.action.trigger` → [`CardActionSink`] → [`Outbox::decide`]; a click only counts
//!   if it came from the card message we posted for that approval. The ack carries a toast and the
//!   re-rendered card. Only a DB write sits on the ack path; sending happens in the sender loop, kicked
//!   after the decision. Wrap it in [`crate::feishu::ack::BudgetedSink`] so the 3-second ack holds even
//!   when the write is slow; a result that lands after the ack re-renders the card through the message
//!   API ([`ApprovalCards::sync`]).
//! - After a reconnect, clicks made during the outage are gone (Feishu does not redeliver) but the cards
//!   still work, so only cards that changed are updated ([`RepushOnReconnect`]): no flood of re-posts.
//! - The card callback token is not stored (schema.md「密钥」): cards are updated through the message API.

use std::borrow::Cow;
use std::collections::HashMap;
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tracing::warn;
use ut_protocol::api::Decision;
use ut_protocol::api::views::{
    ApprovalKind, ApprovalOption, ApprovalOptionKind, ApprovalStatus, Identity,
};

use crate::feishu::FeishuError;
use crate::feishu::client::{ReconnectBackfillHook, ReconnectContext};
use crate::feishu::event::{CardActionTrigger, EventHeader};
use crate::feishu::ingest::{CardActionSink, LateCard};
use crate::feishu::openapi::{ApiCallError, BoxFut, OpenApi};
use crate::outbox::{Click, DecideOutcome, NotApplied, Outbox, OutboxError, Surface, parse_tag};

/// Marker in a button's `value` so other cards' clicks are not taken for approvals.
const VALUE_TAG: &str = "ut_approval";
/// Longest card body; longer ones are cut, marked, and lose the approve button.
const CARD_BODY_MAX: usize = 3_000;
/// Cards decided longer ago than this are left alone by [`ApprovalCards::sync`].
const SYNC_WINDOW_MS: i64 = 3 * 24 * 3600 * 1000;

/// Posts and updates interactive cards in the owner's DM.
pub trait CardPoster: Send + Sync {
    /// New card message; returns its message ref.
    fn post<'a>(&'a self, card: &'a Value) -> BoxFut<'a, Result<String, ApiCallError>>;
    /// Replace an existing card message's content.
    fn update<'a>(
        &'a self,
        msg_ref: &'a str,
        card: &'a Value,
    ) -> BoxFut<'a, Result<(), ApiCallError>>;
}

/// Bot-identity poster. Sending the owner their own cards is not "sending as the owner to others" (底线 1).
pub struct BotCardPoster {
    api: OpenApi,
    owner_open_id: String,
}

impl BotCardPoster {
    pub fn new(api: OpenApi, owner_open_id: String) -> Self {
        Self { api, owner_open_id }
    }
}

impl CardPoster for BotCardPoster {
    fn post<'a>(&'a self, card: &'a Value) -> BoxFut<'a, Result<String, ApiCallError>> {
        Box::pin(async move {
            let body = json!({
                "receive_id": self.owner_open_id,
                "msg_type": "interactive",
                "content": card.to_string(),
            });
            let data: Value = self
                .api
                .call(
                    reqwest::Method::POST,
                    "/im/v1/messages",
                    &[("receive_id_type", "open_id".to_owned())],
                    Some(&body),
                )
                .await?;
            Ok(data
                .get("message_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned())
        })
    }

    fn update<'a>(
        &'a self,
        msg_ref: &'a str,
        card: &'a Value,
    ) -> BoxFut<'a, Result<(), ApiCallError>> {
        Box::pin(async move {
            let _: Value = self
                .api
                .call(
                    reqwest::Method::PATCH,
                    &format!("/im/v1/messages/{msg_ref}"),
                    &[],
                    Some(&json!({ "content": card.to_string() })),
                )
                .await?;
            Ok(())
        })
    }
}

/// What a card shows. Built from the db; ids already replaced by names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardModel {
    pub approval_id: String,
    pub kind: ApprovalKind,
    pub status: ApprovalStatus,
    pub draft_version: u32,
    pub title: String,
    pub detail: String,
    pub options: Vec<ApprovalOption>,
    pub identity: Option<Identity>,
    /// Outbox status as text (`sent`, `awaiting_auth` …), for the decided card's footer.
    pub outbox_status: Option<String>,
    pub card_msg_ref: Option<String>,
}

impl CardModel {
    /// Whether this glance card represents an `outbound_relaxation` confirmation (as opposed to
    /// generic permission / node glance cards).
    fn is_outbound_relaxation(&self) -> bool {
        self.kind == ApprovalKind::Glance
            && serde_json::from_str::<Value>(&self.detail)
                .ok()
                .and_then(|v| {
                    v.get("what")
                        .and_then(Value::as_str)
                        .map(|w| w == "outbound_relaxation")
                })
                .unwrap_or(false)
    }

    /// Human-readable body text: glance cards store structured metadata JSON with a `text` field.
    fn display_detail(&self) -> Cow<'_, str> {
        if self.kind == ApprovalKind::Glance
            && let Ok(v) = serde_json::from_str::<Value>(&self.detail)
            && let Some(text) = v.get("text").and_then(Value::as_str)
        {
            return Cow::Owned(text.to_owned());
        }
        Cow::Borrowed(&self.detail)
    }

    /// The card cannot show the whole text, so it must not offer to approve it.
    pub fn truncated(&self) -> bool {
        self.display_detail().chars().count() > CARD_BODY_MAX
    }

    fn body(&self) -> String {
        let text = self.display_detail();
        let n = text.chars().count();
        match text.char_indices().nth(CARD_BODY_MAX) {
            Some((i, _)) => format!(
                "{}\n\n……（已截断，共 {n} 字。飞书卡片放不下全文，请在客户端看完全文后批准）",
                &text[..i]
            ),
            None => text.into_owned(),
        }
    }
}

pub fn load_card_model(
    conn: &rusqlite::Connection,
    approval_id: &str,
) -> rusqlite::Result<Option<CardModel>> {
    let row = conn
        .prepare_cached(
            "SELECT a.id, a.kind, a.status, a.draft_version, a.title, a.detail, a.options_json,
                    o.identity, o.status, a.card_msg_ref
             FROM approvals a LEFT JOIN outbox o ON o.id = a.outbox_id
             WHERE a.id = ?1",
        )?
        .query_row([approval_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, u32>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
            ))
        })
        .optional()?;
    let Some((id, kind, status, v, title, detail, options_json, identity, ob_status, card)) = row
    else {
        return Ok(None);
    };
    // Shown as stored: the title's name was looked up at enqueue and the body is what will be sent.
    Ok(Some(CardModel {
        approval_id: id,
        kind: parse_tag(&kind).unwrap_or(ApprovalKind::Send),
        status: parse_tag(&status).unwrap_or(ApprovalStatus::Voided),
        draft_version: v,
        title,
        detail,
        options: serde_json::from_str(&options_json).unwrap_or_default(),
        identity: identity.as_deref().and_then(parse_tag),
        outbox_status: ob_status,
        card_msg_ref: card,
    }))
}

fn status_line(m: &CardModel) -> String {
    let ob = m.outbox_status.as_deref().map(|s| match s {
        "approved" | "sending" => "正在发出",
        "sent" => "已发出",
        "awaiting_auth" => "等授权恢复后自动补发",
        "failed" => "发送失败",
        "unknown" => "可能已发出，请到目标处确认；确认没发出再在客户端重试",
        "expired" => "已过期未发",
        _ => "",
    });
    let is_relaxation = m.is_outbound_relaxation();
    let decided = match m.status {
        ApprovalStatus::Pending => "等你批",
        ApprovalStatus::Approved => "已批准",
        ApprovalStatus::Rejected if is_relaxation => "已拒绝，仍需确认",
        ApprovalStatus::Rejected if m.kind == ApprovalKind::Glance => "已拒绝",
        ApprovalStatus::Rejected => "已拒绝，不发",
        ApprovalStatus::Expired => "已过期",
        ApprovalStatus::Superseded if is_relaxation => "配置已变动，请看新卡",
        ApprovalStatus::Superseded if m.kind == ApprovalKind::Glance => "已作废",
        ApprovalStatus::Superseded => "已有新稿",
        ApprovalStatus::Invalidated => "你已亲自处理，作废",
        ApprovalStatus::Voided => "已作废",
    };
    match ob {
        Some(o) if !o.is_empty() && m.status == ApprovalStatus::Approved => {
            format!("{decided} · {o}")
        }
        _ => decided.to_owned(),
    }
}

/// Feishu interactive card JSON. Pending cards carry approve / reject buttons bound to the current version.
pub fn render_card(m: &CardModel) -> Value {
    let who = match m.identity {
        Some(Identity::Owner) => "以你的名义",
        Some(Identity::Bot) => "以机器人名义",
        None => "",
    };
    // Plain text, not markdown: what the card shows is what `--text` sends, character for character.
    let mut elements = vec![
        json!({ "tag": "div", "text": { "tag": "plain_text", "content": m.body() } }),
        json!({ "tag": "note", "elements": [
            { "tag": "plain_text", "content": format!("{} · 第 {} 版 {}", status_line(m), m.draft_version, who) }
        ]}),
    ];
    if m.status == ApprovalStatus::Pending {
        let button = |label: &str, kind: &str, decision: &str| {
            json!({
                "tag": "button",
                "text": { "tag": "plain_text", "content": label },
                "type": kind,
                "value": { "ut": VALUE_TAG, "ap": m.approval_id, "v": m.draft_version, "d": decision },
            })
        };
        let is_relaxation = m.is_outbound_relaxation();
        let (approve_label, reject_label, can_approve) = if is_relaxation {
            let approve = m
                .options
                .iter()
                .find(|o| o.kind == ApprovalOptionKind::Approve)
                .map(|o| o.label.as_str())
                .unwrap_or("允许免确认");
            let reject = m
                .options
                .iter()
                .find(|o| o.kind == ApprovalOptionKind::Reject)
                .map(|o| o.label.as_str())
                .unwrap_or("仍要确认");
            (approve, reject, true)
        } else if m.kind == ApprovalKind::Glance {
            let approve_opt = m
                .options
                .iter()
                .find(|o| o.kind == ApprovalOptionKind::Approve)
                .or_else(|| {
                    m.options
                        .iter()
                        .find(|o| o.kind == ApprovalOptionKind::AllowOnce)
                })
                .or_else(|| {
                    m.options
                        .iter()
                        .find(|o| o.kind == ApprovalOptionKind::AllowClassInTask)
                });
            let reject = m
                .options
                .iter()
                .find(|o| o.kind == ApprovalOptionKind::Reject)
                .map(|o| o.label.as_str())
                .unwrap_or("拒绝");
            (
                approve_opt.map(|o| o.label.as_str()).unwrap_or("批准"),
                reject,
                approve_opt.is_some(),
            )
        } else {
            ("批准并发出", "不发", true)
        };
        let actions = if m.truncated() || !can_approve {
            vec![button(reject_label, "danger", "reject")]
        } else if m.kind == ApprovalKind::Send && m.identity == Some(Identity::Bot) {
            vec![
                button(approve_label, "primary", "approve"),
                button("批准并此后免批", "default", "approve_allow_bot"),
                button(reject_label, "danger", "reject"),
            ]
        } else {
            vec![
                button(approve_label, "primary", "approve"),
                button(reject_label, "danger", "reject"),
            ]
        };
        elements.push(json!({ "tag": "action", "actions": actions }));
    }
    let template = match m.status {
        ApprovalStatus::Pending => "orange",
        ApprovalStatus::Approved => "green",
        _ => "grey",
    };
    json!({
        "config": { "wide_screen_mode": true, "update_multi": true },
        "header": { "title": { "tag": "plain_text", "content": m.title }, "template": template },
        "elements": elements,
    })
}

/// Parsed button value of one of our cards.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ButtonValue {
    approval_id: String,
    version: u32,
    action: ButtonAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ButtonAction {
    Approve,
    ApproveAllowBot,
    Reject,
}

fn parse_button(action: &CardActionTrigger) -> Option<ButtonValue> {
    let v = action.action.value.as_ref()?;
    // Feishu sometimes delivers `value` as a JSON string.
    let v = match v {
        Value::String(s) => serde_json::from_str::<Value>(s).ok()?,
        other => other.clone(),
    };
    if v.get("ut")?.as_str()? != VALUE_TAG {
        return None;
    }
    Some(ButtonValue {
        approval_id: v.get("ap")?.as_str()?.to_owned(),
        version: u32::try_from(v.get("v")?.as_u64()?).ok()?,
        action: match v.get("d")?.as_str()? {
            "approve" => ButtonAction::Approve,
            "approve_allow_bot" => ButtonAction::ApproveAllowBot,
            "reject" => ButtonAction::Reject,
            _ => return None,
        },
    })
}

fn toast(kind: &str, text: &str) -> Value {
    json!({ "type": kind, "content": text })
}

pub struct ApprovalCards {
    outbox: Outbox,
    poster: Arc<dyn CardPoster>,
    owner_open_id: Option<String>,
    kick: Option<Arc<Notify>>,
    /// Hash of the card JSON last pushed per approval, so sync only touches cards that changed. Lost on
    /// restart; the first sync then updates each card in the window once (in place, no new messages).
    pushed: Mutex<HashMap<String, u64>>,
}

fn card_hash(card: &Value) -> u64 {
    let mut h = DefaultHasher::new();
    card.to_string().hash(&mut h);
    h.finish()
}

impl ApprovalCards {
    /// `kick` wakes the sender after an approval; `owner_open_id = None` makes every click non-owner.
    pub fn new(
        outbox: Outbox,
        poster: Arc<dyn CardPoster>,
        owner_open_id: Option<String>,
        kick: Option<Arc<Notify>>,
    ) -> Self {
        Self {
            outbox,
            poster,
            owner_open_id,
            kick,
            pushed: Mutex::new(HashMap::new()),
        }
    }

    fn remember(&self, approval_id: &str, card: &Value) {
        if let Ok(mut m) = self.pushed.lock() {
            m.insert(approval_id.to_owned(), card_hash(card));
        }
    }

    fn unchanged(&self, approval_id: &str, card: &Value) -> bool {
        self.pushed
            .lock()
            .is_ok_and(|m| m.get(approval_id) == Some(&card_hash(card)))
    }

    /// The approval that owns the clicked message, if the click is for it: the button's own approval, or
    /// the one that superseded it (approve-with-edit moves the message to the new card).
    async fn clicked_card(&self, action: &CardActionTrigger) -> Option<CardModel> {
        let b = parse_button(action)?;
        let msg = action.context.as_ref()?.open_message_id.clone()?;
        let id: Option<String> = self
            .outbox
            .store()
            .read(move |c| {
                Ok::<_, OutboxError>(
                    c.prepare_cached(
                        "SELECT a.id FROM approvals a
                         WHERE a.card_msg_ref = ?1
                           AND (a.id = ?2 OR a.id = (SELECT superseded_by FROM approvals WHERE id = ?2))",
                    )?
                    .query_row(params![msg, b.approval_id], |r| r.get(0))
                    .optional()?,
                )
            })
            .await
            .ok()?;
        self.model(&id?).await.ok()?
    }

    async fn model(&self, approval_id: &str) -> Result<Option<CardModel>, OutboxError> {
        let id = approval_id.to_owned();
        self.outbox
            .store()
            .read(move |c| Ok::<_, OutboxError>(load_card_model(c, &id)?))
            .await
    }

    async fn ids(&self, sql: &'static str) -> Result<Vec<String>, OutboxError> {
        let cut = crate::store::now_ms() - SYNC_WINDOW_MS;
        self.outbox
            .store()
            .read(move |c| {
                let mut st = c.prepare(sql)?;
                let ids = if sql.contains("?1") {
                    st.query_map([cut], |r| r.get(0))?
                        .collect::<rusqlite::Result<Vec<String>>>()?
                } else {
                    st.query_map([], |r| r.get(0))?
                        .collect::<rusqlite::Result<Vec<String>>>()?
                };
                Ok::<_, OutboxError>(ids)
            })
            .await
    }

    async fn post_and_store(&self, m: &CardModel) -> Result<bool, OutboxError> {
        let card = render_card(m);
        match self.poster.post(&card).await {
            Ok(msg_ref) if !msg_ref.is_empty() => {
                self.remember(&m.approval_id, &card);
                let id = m.approval_id.clone();
                self.outbox
                    .store()
                    .write(move |tx| {
                        tx.execute(
                            "UPDATE approvals SET card_msg_ref = ?2 WHERE id = ?1",
                            params![id, msg_ref],
                        )?;
                        Ok::<_, OutboxError>(())
                    })
                    .await?;
                Ok(true)
            }
            Ok(_) => {
                warn!("approval card posted without a message id; will retry on the next push");
                Ok(false)
            }
            Err(e) => {
                warn!(error = %e, "approval card post failed; will retry on the next push");
                Ok(false)
            }
        }
    }

    async fn pending_unsnoozed_ids(&self) -> Result<Vec<String>, OutboxError> {
        let now = crate::store::now_ms();
        self.outbox
            .store()
            .read(move |c| {
                let mut st = c.prepare(
                    "SELECT id FROM approvals
                     WHERE status = 'pending'
                       AND kind IN ('send', 'glance')
                       AND card_msg_ref IS NULL
                       AND (snoozed_until IS NULL OR snoozed_until <= ?1)
                     ORDER BY created_at",
                )?;
                let ids = st
                    .query_map([now], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                Ok::<_, OutboxError>(ids)
            })
            .await
    }

    /// Posts a card for each pending, unsnoozed send or glance approval that has none yet, gated
    /// through [`crate::soul::evaluate_and_record_push_in_tx`] (`PushCategory::Approval`).
    /// Returns how many were posted.
    pub async fn push_pending(&self) -> Result<usize, OutboxError> {
        let mut n = 0;
        let tz = crate::soul::owner_timezone();
        for id in self.pending_unsnoozed_ids().await? {
            let Some(m) = self.model(&id).await? else {
                continue;
            };
            let category = match m.kind {
                ApprovalKind::Send => crate::push::PushCategory::DraftApprovalDue,
                _ => crate::push::PushCategory::Approval,
            };
            let entity_ref = format!("approval:{id}");
            let summary = m.title.clone();
            let tz_in = tz.clone();
            let decision = self
                .outbox
                .store()
                .write(move |tx| {
                    let fcm = crate::soul::has_active_fcm_token(tx);
                    let (_pq, dec) = crate::soul::evaluate_and_record_push_in_tx(
                        tx,
                        category,
                        Some(&entity_ref),
                        "待审批卡片",
                        &summary,
                        None,
                        None,
                        None,
                        fcm,
                        &tz_in,
                    )?;
                    Ok::<_, OutboxError>(dec)
                })
                .await?;
            // Suppress only when the owner is actively viewing this exact item in foreground
            // client or the push is already expired; snoozed approvals were already filtered out
            // in `pending_unsnoozed_ids`.
            if matches!(
                decision,
                crate::push::PushDecision::Suppress | crate::push::PushDecision::Expired
            ) {
                continue;
            }
            if self.post_and_store(&m).await? {
                n += 1;
            }
        }
        Ok(n)
    }

    /// Posts missing cards, then updates in place every recent card whose rendering changed since it was
    /// last pushed (decided, superseded, sent …). Returns (posted, updated).
    pub async fn sync(&self) -> Result<(usize, usize), OutboxError> {
        let posted = self.push_pending().await?;
        let mut updated = 0;
        for id in self
            .ids(
                "SELECT a.id FROM approvals a LEFT JOIN outbox o ON o.id = a.outbox_id
                 WHERE a.card_msg_ref IS NOT NULL
                   AND (a.status = 'pending' OR a.decided_at >= ?1 OR o.updated_at >= ?1 OR a.created_at >= ?1)
                 ORDER BY a.created_at",
            )
            .await?
        {
            if self.refresh(&id).await? {
                updated += 1;
            }
        }
        Ok((posted, updated))
    }

    /// Keeps Feishu cards in step with the database: on every outbox signal, and at least every `tick`
    /// (a signal sent before its transaction committed is caught by the next tick).
    pub async fn run(self: Arc<Self>, tick: Duration) {
        let signal = self.outbox.card_signal();
        loop {
            if let Err(e) = self.sync().await {
                warn!(error = %e, "approval card sync failed");
            }
            tokio::select! {
                () = signal.notified() => {}
                () = tokio::time::sleep(tick) => {}
            }
        }
    }

    /// Re-render one card in place if it changed since it was last pushed. `true` = updated.
    pub async fn refresh(&self, approval_id: &str) -> Result<bool, OutboxError> {
        let Some(m) = self.model(approval_id).await? else {
            return Ok(false);
        };
        let Some(msg_ref) = m.card_msg_ref.clone() else {
            return Ok(false);
        };
        let card = render_card(&m);
        if self.unchanged(approval_id, &card) {
            return Ok(false);
        }
        match self.poster.update(&msg_ref, &card).await {
            Ok(()) => {
                self.remember(approval_id, &card);
                Ok(true)
            }
            // The owner deleted the card. Still pending: drop the ref so the next sync posts a fresh one
            // (no client may be at hand). Decided: nothing to show any more; stop trying.
            Err(e) if e.is_gone() => {
                if m.status == ApprovalStatus::Pending {
                    let id = approval_id.to_owned();
                    let cleared = self
                        .outbox
                        .store()
                        .write(move |tx| {
                            Ok::<_, OutboxError>(tx.execute(
                                "UPDATE approvals SET card_msg_ref = NULL
                                 WHERE id = ?1 AND card_msg_ref = ?2 AND status = 'pending'",
                                rusqlite::params![id, msg_ref],
                            )?)
                        })
                        .await?;
                    if let Ok(mut p) = self.pushed.lock() {
                        p.remove(approval_id);
                    }
                    if cleared > 0 {
                        warn!("pending approval card was deleted; posting it again");
                        self.outbox.cards_changed();
                    }
                } else {
                    self.remember(approval_id, &card);
                }
                Ok(false)
            }
            Err(e) => {
                warn!(error = %e, "approval card update failed");
                Ok(false)
            }
        }
    }

    async fn handle_click(
        &self,
        header: EventHeader,
        action: CardActionTrigger,
    ) -> Result<Option<Value>, OutboxError> {
        let Some(b) = parse_button(&action) else {
            return Ok(None);
        };
        let Some(m) = self.model(&b.approval_id).await? else {
            return Ok(Some(json!({ "toast": toast("error", "找不到这张卡") })));
        };
        // The click must come from the card message we posted for this approval: a button value copied
        // into some other card (or an old copy) is not a decision on this one.
        let from = action
            .context
            .as_ref()
            .and_then(|c| c.open_message_id.as_deref());
        if m.card_msg_ref.is_none() || from != m.card_msg_ref.as_deref() {
            return Ok(Some(
                json!({ "toast": toast("error", "这张卡不是这条审批的卡，没有生效") }),
            ));
        }
        if b.action != ButtonAction::Reject && m.truncated() {
            return Ok(Some(json!({
                "toast": toast("warning", "正文太长，卡上没显示全；请在客户端看完全文后批准")
            })));
        }
        let operator = action.operator.open_id.clone().unwrap_or_default();
        let is_owner = self
            .owner_open_id
            .as_deref()
            .is_some_and(|o| !o.is_empty() && o == operator);
        let reason = action
            .action
            .input_value
            .clone()
            .or_else(|| {
                action
                    .action
                    .form_value
                    .as_ref()
                    .and_then(|f| f.get("reason"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .filter(|s| !s.trim().is_empty());
        let allow_bot = b.action == ButtonAction::ApproveAllowBot;
        let click = Click {
            approval_id: b.approval_id.clone(),
            surface: Surface::Feishu,
            actor_ref: operator,
            is_owner,
            event_key: format!("feishu:{}", header.event_id),
            draft_version: b.version,
            decision: match b.action {
                ButtonAction::Approve => Decision::Approve { text: None },
                ButtonAction::ApproveAllowBot => Decision::ApproveAndAllowBot { text: None },
                ButtonAction::Reject => Decision::Reject { reason },
            },
        };
        let is_glance = m.kind == ApprovalKind::Glance;
        let is_relaxation = m.is_outbound_relaxation();
        let outcome = self.outbox.decide(click).await?;
        let t =
            match &outcome {
                DecideOutcome::Applied {
                    status: ApprovalStatus::Approved,
                    ..
                } => {
                    if !is_glance && let Some(k) = &self.kick {
                        k.notify_one();
                    }
                    if is_relaxation {
                        toast("success", "已批准，免确认已生效")
                    } else if is_glance {
                        toast("success", "已批准")
                    } else if allow_bot {
                        toast("success", "已批准，后续以机器人名义发往此目标将直接发出")
                    } else {
                        toast("success", "已批准，正在发出")
                    }
                }
                DecideOutcome::Applied { .. } => {
                    if is_relaxation {
                        toast("info", "已拒绝，仍需确认")
                    } else if is_glance {
                        toast("info", "已拒绝")
                    } else {
                        toast("info", "已拒绝，不发")
                    }
                }
                DecideOutcome::Duplicate => toast("info", "已收到"),
                DecideOutcome::NotApplied(NotApplied::NotOwner) => {
                    toast("error", "只有本人能批这张卡")
                }
                DecideOutcome::NotApplied(NotApplied::StaleVersion { .. }) => {
                    toast("warning", "草稿已改过，请看新版本再批")
                }
                DecideOutcome::NotApplied(NotApplied::AlreadyDecided(
                    ApprovalStatus::Superseded,
                )) if is_relaxation => toast("warning", "配置已变动，请看新卡再批"),
                DecideOutcome::NotApplied(NotApplied::AlreadyDecided(
                    ApprovalStatus::Superseded,
                )) if is_glance => toast("info", "这张卡已作废"),
                DecideOutcome::NotApplied(NotApplied::AlreadyDecided(_)) => {
                    toast("info", "这张卡已经处理过了")
                }
                DecideOutcome::NotApplied(NotApplied::Unsupported) => {
                    toast("error", "这张卡不支持这个操作")
                }
                DecideOutcome::UnknownApproval => toast("error", "找不到这张卡"),
            };
        let mut resp = json!({ "toast": t });
        if let Some(m) = self.model(&b.approval_id).await? {
            let card = render_card(&m);
            self.remember(&m.approval_id, &card);
            resp["card"] = json!({ "type": "raw", "data": card });
        }
        Ok(Some(resp))
    }
}

impl CardActionSink for ApprovalCards {
    fn on_card_action(
        &self,
        header: EventHeader,
        action: CardActionTrigger,
    ) -> BoxFut<'_, Result<Option<Value>, FeishuError>> {
        Box::pin(async move {
            self.handle_click(header, action)
                .await
                .map_err(|e| FeishuError::Handler(e.to_string()))
        })
    }

    /// The clicked card rendered from what is stored now, never from the late response: another click
    /// may have landed meanwhile. Only for a message we posted for this approval (or for the card that
    /// replaced it after approve-with-edit); anything else is left alone. A failure adds a line asking
    /// for another click (buttons stay while the card is pending).
    fn late_card<'a>(
        &'a self,
        action: &'a CardActionTrigger,
        failed: bool,
    ) -> BoxFut<'a, LateCard> {
        Box::pin(async move {
            let Some(m) = self.clicked_card(action).await else {
                return LateCard::Leave;
            };
            let mut card = render_card(&m);
            if failed && let Some(els) = card["elements"].as_array_mut() {
                els.insert(
                    0,
                    json!({ "tag": "markdown", "content": "**刚才的点击没处理成功，请再点一次。**" }),
                );
            }
            LateCard::Show(card)
        })
    }
}

/// [`CardPoster::update`] as the ack wrapper's late-result path ([`crate::feishu::ack::BudgetedSink`]).
pub struct PosterUpdater(pub Arc<dyn CardPoster>);

impl crate::feishu::ack::CardMessageUpdate for PosterUpdater {
    fn update_card_message<'a>(
        &'a self,
        msg_ref: &'a str,
        card: &'a Value,
    ) -> BoxFut<'a, Result<(), ApiCallError>> {
        self.0.update(msg_ref, card)
    }
}

/// Reconnect hook: post missing cards and update changed ones (clicks during the outage never arrive, but
/// the existing cards still work, so nothing unchanged is re-posted).
pub struct RepushOnReconnect(pub Arc<ApprovalCards>);

impl ReconnectBackfillHook for RepushOnReconnect {
    fn on_reconnected(
        &self,
        _ctx: ReconnectContext,
    ) -> Pin<Box<dyn Future<Output = Result<(), FeishuError>> + Send + '_>> {
        Box::pin(async move {
            self.0
                .sync()
                .await
                .map(|_| ())
                .map_err(|e| FeishuError::Handler(e.to_string()))
        })
    }
}
