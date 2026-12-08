//! Approval cards on Feishu (12 §6-7: with only Feishu on the phone, every send card can be approved there).
//!
//! - [`ApprovalCards::push_pending`] posts a card (bot → owner's DM) for each pending approval without one.
//! - Clicks arrive as `card.action.trigger` → [`CardActionSink`] → [`Outbox::decide`]; the ack carries a
//!   toast and the re-rendered card. Only a DB write sits on the ack path; sending happens in the sender
//!   loop, kicked after the decision, so the 3-second ack holds.
//! - After a reconnect, clicks made during the outage are gone (Feishu does not redeliver), so every still
//!   pending card is posted again ([`RepushOnReconnect`]).
//! - The card callback token is not stored (schema.md「密钥」): cards are updated through the message API.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tracing::{debug, warn};
use ut_protocol::api::Decision;
use ut_protocol::api::views::{ApprovalStatus, Identity};

use crate::feishu::FeishuError;
use crate::feishu::client::{ReconnectBackfillHook, ReconnectContext};
use crate::feishu::event::{CardActionTrigger, EventHeader};
use crate::feishu::ingest::CardActionSink;
use crate::feishu::internal_id::replace_internal_ids;
use crate::feishu::openapi::{ApiCallError, BoxFut, OpenApi};
use crate::outbox::{Click, DecideOutcome, NotApplied, Outbox, OutboxError, Surface, parse_tag};

/// Budget for the decision inside the ack (the WS client itself gives up at 2.5 s).
pub const DEFAULT_ACK_BUDGET: Duration = Duration::from_millis(2_000);
/// Marker in a button's `value` so other cards' clicks are not taken for approvals.
const VALUE_TAG: &str = "ut_approval";
/// Card text is a preview; the full body is on the desktop / in the card detail.
const CARD_BODY_MAX: usize = 3_000;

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
    pub status: ApprovalStatus,
    pub draft_version: u32,
    pub title: String,
    pub detail: String,
    pub identity: Option<Identity>,
    /// Outbox status as text (`sent`, `awaiting_auth` …), for the decided card's footer.
    pub outbox_status: Option<String>,
    pub card_msg_ref: Option<String>,
}

fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

pub fn load_card_model(
    conn: &rusqlite::Connection,
    approval_id: &str,
) -> rusqlite::Result<Option<CardModel>> {
    let row = conn
        .prepare_cached(
            "SELECT a.id, a.status, a.draft_version, a.title, a.detail, o.identity, o.status, a.card_msg_ref
             FROM approvals a LEFT JOIN outbox o ON o.id = a.outbox_id
             WHERE a.id = ?1",
        )?
        .query_row([approval_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, u32>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
            ))
        })
        .optional()?;
    let Some((id, status, v, title, detail, identity, ob_status, card)) = row else {
        return Ok(None);
    };
    let mut names = conn.prepare_cached("SELECT display FROM names WHERE ref = ?1 LIMIT 1")?;
    let mut resolve = |id: &str| names.query_row([id], |r| r.get::<_, String>(0)).ok();
    let title = replace_internal_ids(&title, &mut resolve, "（未解析的对象）");
    let detail = replace_internal_ids(&detail, &mut resolve, "（未解析的对象）");
    Ok(Some(CardModel {
        approval_id: id,
        status: parse_tag(&status).unwrap_or(ApprovalStatus::Voided),
        draft_version: v,
        title,
        detail,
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
        "unknown" => "不确定是否发出，请到目标处确认",
        "expired" => "已过期未发",
        _ => "",
    });
    let decided = match m.status {
        ApprovalStatus::Pending => "等你批",
        ApprovalStatus::Approved => "已批准",
        ApprovalStatus::Rejected => "已拒绝，不发",
        ApprovalStatus::Expired => "已过期",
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
    let mut elements = vec![
        json!({ "tag": "markdown", "content": truncate_chars(&m.detail, CARD_BODY_MAX) }),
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
        elements.push(json!({
            "tag": "action",
            "actions": [button("批准并发出", "primary", "approve"), button("不发", "danger", "reject")],
        }));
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
    approve: bool,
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
        approve: match v.get("d")?.as_str()? {
            "approve" => true,
            "reject" => false,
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
    pub ack_budget: Duration,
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
            ack_budget: DEFAULT_ACK_BUDGET,
        }
    }

    async fn model(&self, approval_id: &str) -> Result<Option<CardModel>, OutboxError> {
        let id = approval_id.to_owned();
        self.outbox
            .store()
            .read(move |c| Ok::<_, OutboxError>(load_card_model(c, &id)?))
            .await
    }

    async fn pending_ids(&self, with_card: bool) -> Result<Vec<String>, OutboxError> {
        self.outbox
            .store()
            .read(move |c| {
                let sql = if with_card {
                    "SELECT id FROM approvals WHERE status = 'pending' AND card_msg_ref IS NOT NULL ORDER BY created_at"
                } else {
                    "SELECT id FROM approvals WHERE status = 'pending' AND card_msg_ref IS NULL ORDER BY created_at"
                };
                let ids = c
                    .prepare(sql)?
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                Ok::<_, OutboxError>(ids)
            })
            .await
    }

    async fn post_and_store(&self, m: &CardModel) -> Result<bool, OutboxError> {
        match self.poster.post(&render_card(m)).await {
            Ok(msg_ref) => {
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
            Err(e) => {
                warn!(error = %e, "approval card post failed; will retry on the next push");
                Ok(false)
            }
        }
    }

    /// Posts a card for each pending approval that has none yet. Returns how many were posted.
    pub async fn push_pending(&self) -> Result<usize, OutboxError> {
        let mut n = 0;
        for id in self.pending_ids(false).await? {
            if let Some(m) = self.model(&id).await?
                && self.post_and_store(&m).await?
            {
                n += 1;
            }
        }
        Ok(n)
    }

    /// After a reconnect: post every still-pending card again (clicks during the outage were lost), and
    /// turn the old copy into a pointer to the new one.
    pub async fn repush_pending(&self) -> Result<usize, OutboxError> {
        let mut n = 0;
        for id in self.pending_ids(true).await? {
            let Some(m) = self.model(&id).await? else {
                continue;
            };
            let old = m.card_msg_ref.clone();
            if self.post_and_store(&m).await? {
                n += 1;
                if let Some(old) = old {
                    let note = json!({
                        "config": { "wide_screen_mode": true, "update_multi": true },
                        "header": { "title": { "tag": "plain_text", "content": m.title }, "template": "grey" },
                        "elements": [{ "tag": "markdown", "content": "连接中断过，这张卡已重新推送，请在新卡上操作。" }],
                    });
                    if let Err(e) = self.poster.update(&old, &note).await {
                        debug!(error = %e, "old approval card not updated");
                    }
                }
            }
        }
        Ok(n)
    }

    /// Re-render one card in place (after a decision elsewhere, an edit, or a send result).
    pub async fn refresh(&self, approval_id: &str) -> Result<bool, OutboxError> {
        let Some(m) = self.model(approval_id).await? else {
            return Ok(false);
        };
        let Some(msg_ref) = m.card_msg_ref.clone() else {
            return Ok(false);
        };
        match self.poster.update(&msg_ref, &render_card(&m)).await {
            Ok(()) => Ok(true),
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
        let click = Click {
            approval_id: b.approval_id.clone(),
            surface: Surface::Feishu,
            actor_ref: operator,
            is_owner,
            event_key: format!("feishu:{}", header.event_id),
            draft_version: b.version,
            decision: if b.approve {
                Decision::Approve { text: None }
            } else {
                Decision::Reject { reason }
            },
        };
        let outcome = self.outbox.decide(click).await?;
        let t = match &outcome {
            DecideOutcome::Applied {
                status: ApprovalStatus::Approved,
                ..
            } => {
                if let Some(k) = &self.kick {
                    k.notify_one();
                }
                toast("success", "已批准，正在发出")
            }
            DecideOutcome::Applied { .. } => toast("info", "已拒绝，不发"),
            DecideOutcome::Duplicate => toast("info", "已收到"),
            DecideOutcome::NotApplied(NotApplied::NotOwner) => toast("error", "只有本人能批这张卡"),
            DecideOutcome::NotApplied(NotApplied::StaleVersion { .. }) => {
                toast("warning", "草稿已改过，请看新版本再批")
            }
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
            resp["card"] = json!({ "type": "raw", "data": render_card(&m) });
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
            match tokio::time::timeout(self.ack_budget, self.handle_click(header, action)).await {
                Ok(Ok(v)) => Ok(v),
                Ok(Err(e)) => Err(FeishuError::Handler(e.to_string())),
                // The write may still commit; the toast must not claim either way.
                Err(_) => Ok(Some(json!({ "toast": toast("info", "已收到，处理中") }))),
            }
        })
    }
}

/// Reconnect hook: re-post pending cards (clicks during the outage never arrive).
pub struct RepushOnReconnect(pub Arc<ApprovalCards>);

impl ReconnectBackfillHook for RepushOnReconnect {
    fn on_reconnected(
        &self,
        _ctx: ReconnectContext,
    ) -> Pin<Box<dyn Future<Output = Result<(), FeishuError>> + Send + '_>> {
        Box::pin(async move {
            self.0
                .repush_pending()
                .await
                .map(|_| ())
                .map_err(|e| FeishuError::Handler(e.to_string()))
        })
    }
}
