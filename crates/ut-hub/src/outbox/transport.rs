//! How an approved row leaves the hub. Owner identity → `lark-cli --as user` (the user login lives only on
//! the hub, 12 §3.1); bot identity → OpenAPI with the app's tenant token. Tests plug in a fake.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use ut_protocol::api::views::{ChannelKind, Identity, OutboxMeta};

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
    /// Channel-side idempotency key (≤ 50 chars), the same on every retry of this row.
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
}

impl AuthProblem {
    pub fn code(self) -> &'static str {
        match self {
            Self::CliMissing => "lark_cli_missing",
            Self::Missing => "user_auth_missing",
            Self::Expired => "user_auth_expired",
            Self::ScopeMissing => "user_scope_missing",
        }
    }

    /// One line for the owner: what to do, not what broke.
    pub fn hint(self) -> &'static str {
        match self {
            Self::CliMissing => "主上没装 lark-cli：装好并以主账号登录后会自动补发",
            Self::Missing => "飞书个人身份没登录：在主上运行 lark-cli auth login，登录后自动补发",
            Self::Expired => "飞书个人身份授权过期：重新授权（lark-cli auth login）后自动补发",
            Self::ScopeMissing => "飞书个人身份缺发消息权限：重新授权并勾选消息权限后自动补发",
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

/// Picks the transport by identity.
pub struct Router {
    pub owner: Arc<dyn Transport>,
    pub bot: Arc<dyn Transport>,
}

impl Transport for Router {
    fn send<'a>(&'a self, msg: &'a OutboundMessage) -> BoxFut<'a, Result<String, SendError>> {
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

impl Transport for BotTransport {
    fn send<'a>(&'a self, msg: &'a OutboundMessage) -> BoxFut<'a, Result<String, SendError>> {
        Box::pin(async move {
            let content = json!({ "text": msg.body }).to_string();
            let (path, query, body) = match (&msg.meta.reply_to, msg.channel) {
                (Some(reply_to), ChannelKind::FeishuChat | ChannelKind::FeishuDm) => (
                    format!("/im/v1/messages/{reply_to}/reply"),
                    vec![],
                    json!({ "msg_type": "text", "content": content, "uuid": msg.idem_key }),
                ),
                (None, ChannelKind::FeishuChat) => (
                    "/im/v1/messages".to_owned(),
                    vec![("receive_id_type", "chat_id".to_owned())],
                    json!({ "receive_id": msg.target_ref, "msg_type": "text", "content": content, "uuid": msg.idem_key }),
                ),
                (None, ChannelKind::FeishuDm) => (
                    "/im/v1/messages".to_owned(),
                    vec![("receive_id_type", "open_id".to_owned())],
                    json!({ "receive_id": msg.target_ref, "msg_type": "text", "content": content, "uuid": msg.idem_key }),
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
            Ok(data.message_id.unwrap_or_default())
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
