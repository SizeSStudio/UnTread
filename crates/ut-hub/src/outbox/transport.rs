//! How an approved row leaves the hub. Owner identity → `lark-cli --as user` (the user login lives only on
//! the hub, 12 §3.1); bot identity → OpenAPI with the app's tenant token. Tests plug in a fake.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use ut_protocol::api::views::{ChannelKind, FeishuCardSpec, Identity, OutboxMeta};

use crate::feishu::openapi::{ApiCallError, BoxFut, OpenApi};

/// One message to deliver, snapshotted from the row when it was claimed.
#[derive(Debug, Clone)]
pub struct OutboundMessage {
    pub outbox_id: String,
    pub identity: Identity,
    pub channel: ChannelKind,
    pub target_ref: String,
    pub meta: OutboxMeta,
    pub body: String,
    /// Channel-side idempotency key (≤ 50 chars, [`super::channel_idem_key`]), the same on every retry.
    pub idem_key: String,
}

/// Why the owner identity cannot send right now (`outbox.error_json.reason` = `awaiting_auth:<code>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthProblem {
    /// `lark-cli` is not installed on the hub.
    CliMissing,
    /// No user login.
    Missing,
    /// Login (refresh token) expired.
    Expired,
    /// Logged in, but the token lacks a scope this send needs.
    ScopeMissing,
    /// `gh` / `glab` CLI is not installed on the hub.
    GitCliMissing,
    /// GitHub / GitLab CLI login is missing or expired.
    GitAuthExpired,
}

impl AuthProblem {
    pub fn code(self) -> &'static str {
        match self {
            Self::CliMissing => "lark_cli_missing",
            Self::Missing => "user_auth_missing",
            Self::Expired => "user_auth_expired",
            Self::ScopeMissing => "user_scope_missing",
            Self::GitCliMissing => "git_cli_missing",
            Self::GitAuthExpired => "git_auth_expired",
        }
    }

    /// Can the hub fix it by itself (refresh the login)? A missing scope or a missing CLI needs the
    /// owner; retrying those automatically only re-sends into the same refusal.
    pub fn renewable(self) -> bool {
        matches!(self, Self::Missing | Self::Expired)
    }

    /// One line for the owner: what to do, not what broke.
    pub fn hint(self) -> &'static str {
        match self {
            Self::CliMissing => "主上没装 lark-cli：装好并以主账号登录后会自动补发",
            Self::Missing => "飞书个人身份没登录：在主上运行 lark-cli auth login，登录后自动补发",
            Self::Expired => "飞书个人身份授权过期：重新授权（lark-cli auth login）后自动补发",
            Self::ScopeMissing => "飞书个人身份缺发消息权限：重新授权并勾选消息权限后自动补发",
            Self::GitCliMissing => "主上没装 gh / glab CLI：安装并完成后重新登录即可补发评论",
            Self::GitAuthExpired => "GitHub / GitLab CLI 登录已失效：在主上重新登录后点击重试",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    /// Nothing was sent; send again after auth comes back (status `awaiting_auth`, not counted as an attempt).
    #[error("auth: {problem:?}: {detail}")]
    Auth {
        problem: AuthProblem,
        detail: String,
    },
    /// Nothing was sent; safe to retry later.
    #[error("transient: {0}")]
    Transient(String),
    /// Will not work by retrying (bad target, unsupported channel, content refused).
    #[error("permanent: {0}")]
    Permanent(String),
    /// May have been sent. Never retried automatically (status `unknown`).
    #[error("unknown outcome: {0}")]
    Unknown(String),
}

impl SendError {
    /// Class code for events and `error_json` (the detail text only goes to the log).
    pub fn class(&self) -> &'static str {
        match self {
            Self::Auth { problem, .. } => problem.code(),
            Self::Transient(_) => "send_transient",
            Self::Permanent(_) => "send_refused",
            Self::Unknown(_) => "send_outcome_unknown",
        }
    }

    /// Fixed hint for the owner, per class.
    pub fn hint(&self) -> &'static str {
        match self {
            Self::Auth { problem, .. } => problem.hint(),
            Self::Transient(_) => "暂时发不出去（网络或对方限流），没有发出；稍后可在客户端重试",
            Self::Permanent(_) => "对方拒收（目标不存在、机器人不在群里或没权限），没有发出",
            Self::Unknown(_) => "可能已发出；请到目标处确认，确认没发出再手动重试",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthState {
    Ready,
    NotReady(AuthProblem),
}

pub trait Transport: Send + Sync {
    /// Delivers `msg`; `Ok` carries the channel's message ref.
    fn send<'a>(&'a self, msg: &'a OutboundMessage) -> BoxFut<'a, Result<String, SendError>>;

    /// Self-check and renew the identity's authorization if it can be done without the owner (refresh
    /// token still valid). Called before a row waiting on auth is retried.
    fn renew<'a>(&'a self, identity: Identity) -> BoxFut<'a, AuthState>;
}

/// Picks the transport by channel and identity: GitHub / GitLab comments go through
/// `git_comment` (if configured), Feishu channels route by identity (`owner` vs `bot`).
pub struct Router {
    pub owner: Arc<dyn Transport>,
    pub bot: Arc<dyn Transport>,
    pub git_comment: Option<Arc<dyn Transport>>,
}

impl Transport for Router {
    fn send<'a>(&'a self, msg: &'a OutboundMessage) -> BoxFut<'a, Result<String, SendError>> {
        if matches!(
            msg.channel,
            ChannelKind::GithubComment | ChannelKind::GitlabComment
        ) {
            return match &self.git_comment {
                Some(t) => t.send(msg),
                None => Box::pin(async {
                    Err(SendError::Permanent(
                        "git comment transport is not configured".into(),
                    ))
                }),
            };
        }
        match msg.identity {
            Identity::Owner => self.owner.send(msg),
            Identity::Bot => self.bot.send(msg),
        }
    }

    fn renew<'a>(&'a self, identity: Identity) -> BoxFut<'a, AuthState> {
        match identity {
            Identity::Owner => self.owner.renew(identity),
            Identity::Bot => self.bot.renew(identity),
        }
    }
}

/// Bot-identity sends over OpenAPI (`im/v1/messages`, `uuid` = idempotency key).
pub struct BotTransport {
    api: OpenApi,
}

impl BotTransport {
    pub fn new(api: OpenApi) -> Self {
        Self { api }
    }
}

#[derive(Deserialize)]
struct SentData {
    #[serde(default)]
    message_id: Option<String>,
}

pub(crate) fn map_api_error(e: ApiCallError) -> SendError {
    match e {
        ApiCallError::NotSent(m) => SendError::Transient(m),
        ApiCallError::Uncertain(m) => SendError::Unknown(m),
        // 5xx / rate limit: Feishu did not take it.
        ApiCallError::Code { http, code, msg }
            if http >= 500 || http == 429 || code == 99_991_400 =>
        {
            SendError::Transient(format!("code={code} {msg}"))
        }
        // Bot not in the chat, no permission, bad target: retrying will not help.
        ApiCallError::Code { code, msg, .. } => SendError::Permanent(format!("code={code} {msg}")),
    }
}

pub(crate) fn feishu_card_payload(card: &FeishuCardSpec) -> Value {
    let mut elements = vec![json!({
        "tag": "markdown",
        "content": card.header,
    })];
    if !card.fields.is_empty() {
        elements.push(json!({
            "tag": "div",
            "fields": card.fields.iter().map(|field| json!({
                "is_short": true,
                "text": {"tag": "lark_md", "content": format!("**{}**\\n{}", field.label, field.value)},
            })).collect::<Vec<_>>(),
        }));
    }
    if let Some(note) = &card.note {
        elements.push(json!({
            "tag": "note",
            "elements": [{"tag": "plain_text", "content": note}],
        }));
    }
    if !card.actions.is_empty() {
        elements.push(json!({
            "tag": "action",
            "actions": card.actions.iter().map(|action| json!({
                "tag": "button",
                "text": {"tag": "plain_text", "content": action.label},
                "type": if action.primary { "primary" } else { "default" },
            })).collect::<Vec<_>>(),
        }));
    }
    json!({
        "config": {"wide_screen_mode": true},
        "header": {
            "template": card.tone.as_deref().unwrap_or("blue"),
            "title": {"tag": "plain_text", "content": card.header},
            "subtitle": card.tag.as_deref().unwrap_or_default(),
        },
        "elements": elements,
    })
}

fn feishu_content(meta: &OutboxMeta, body: &str) -> Result<(String, &'static str), SendError> {
    match &meta.feishu_card {
        Some(card) => Ok((feishu_card_payload(card).to_string(), "interactive")),
        None => Ok((json!({ "text": body }).to_string(), "text")),
    }
}

impl Transport for BotTransport {
    fn send<'a>(&'a self, msg: &'a OutboundMessage) -> BoxFut<'a, Result<String, SendError>> {
        Box::pin(async move {
            let (content, msg_type) = feishu_content(&msg.meta, &msg.body)?;
            // With `reply_to` the target is the replied message's chat; the outbox checked at enqueue that
            // it is `target_ref` (and locked it into the hash), so the card names where the reply lands.
            let (path, query, body) = match (&msg.meta.reply_to, msg.channel) {
                (Some(reply_to), ChannelKind::FeishuChat | ChannelKind::FeishuDm) => (
                    format!("/im/v1/messages/{reply_to}/reply"),
                    vec![],
                    json!({ "msg_type": msg_type, "content": content, "uuid": msg.idem_key }),
                ),
                (None, ChannelKind::FeishuChat) => (
                    "/im/v1/messages".to_owned(),
                    vec![("receive_id_type", "chat_id".to_owned())],
                    json!({ "receive_id": msg.target_ref, "msg_type": msg_type, "content": content, "uuid": msg.idem_key }),
                ),
                (None, ChannelKind::FeishuDm) => (
                    "/im/v1/messages".to_owned(),
                    vec![("receive_id_type", "open_id".to_owned())],
                    json!({ "receive_id": msg.target_ref, "msg_type": msg_type, "content": content, "uuid": msg.idem_key }),
                ),
                (_, other) => {
                    return Err(SendError::Permanent(format!(
                        "bot identity cannot send on {other:?}"
                    )));
                }
            };
            let data: SentData = self
                .api
                .call(reqwest::Method::POST, &path, &query, Some(&body))
                .await
                .map_err(map_api_error)?;
            // Code 0 without a message id: we cannot tell what happened, so never call it sent.
            data.message_id
                .filter(|m| !m.is_empty())
                .ok_or_else(|| SendError::Unknown("send answered without a message id".into()))
        })
    }

    fn renew<'a>(&'a self, _identity: Identity) -> BoxFut<'a, AuthState> {
        // The tenant token refreshes itself inside `OpenApi`.
        Box::pin(async { AuthState::Ready })
    }
}

/// Picks the message id out of whatever JSON shape a send returned.
pub(crate) fn message_id_of(v: &Value) -> Option<String> {
    [
        v.get("message_id"),
        v.pointer("/data/message_id"),
        v.pointer("/data/id"),
    ]
    .into_iter()
    .flatten()
    .find_map(|x| x.as_str().map(str::to_owned))
}
