//! Feishu v2.0 event envelopes, typed payloads (`im.message.receive_v1`, `card.action.trigger`),
//! and the async dispatch trait.
//!
//! Every struct retains unknown JSON fields verbatim in `extra` (`#[serde(flatten)]`) so newer
//! Feishu schema additions survive round-tripping without losing data. Custom `Debug`
//! implementations mask tokens and user identity fields so debug formatting cannot leak PII.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::feishu::FeishuError;

/// Event type string for incoming IM messages.
pub const EVENT_IM_MESSAGE_RECEIVE_V1: &str = "im.message.receive_v1";

/// Event type string for interactive card callbacks.
pub const EVENT_CARD_ACTION_TRIGGER: &str = "card.action.trigger";

/// Top-level Feishu v2.0 event JSON envelope delivered inside a `pbbp2.Frame` payload.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    #[serde(default)]
    pub schema: Option<String>,
    pub header: EventHeader,
    #[serde(default)]
    pub event: Value,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl fmt::Debug for EventEnvelope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventEnvelope")
            .field("schema", &self.schema)
            .field("header", &self.header)
            .field("extra_keys", &self.extra.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Standard v2.0 event metadata header.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct EventHeader {
    pub event_id: String,
    pub event_type: String,
    #[serde(default)]
    pub create_time: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub tenant_key: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl fmt::Debug for EventHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventHeader")
            .field("event_id", &self.event_id)
            .field("event_type", &self.event_type)
            .field("create_time", &self.create_time)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("app_id", &self.app_id.as_ref().map(|_| "[REDACTED]"))
            .field(
                "tenant_key",
                &self.tenant_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("extra_keys", &self.extra.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Feishu multi-namespace user identifier (`open_id`, `user_id`, `union_id`).
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UserId {
    #[serde(default)]
    pub union_id: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub open_id: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl fmt::Debug for UserId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserId")
            .field("union_id", &self.union_id.as_ref().map(|_| "[REDACTED]"))
            .field("user_id", &self.user_id.as_ref().map(|_| "[REDACTED]"))
            .field("open_id", &self.open_id.as_ref().map(|_| "[REDACTED]"))
            .field("extra_keys", &self.extra.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Sender block inside `im.message.receive_v1`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct EventSender {
    #[serde(default)]
    pub sender_id: Option<UserId>,
    pub sender_type: String,
    #[serde(default)]
    pub tenant_key: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl fmt::Debug for EventSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventSender")
            .field("sender_id", &self.sender_id)
            .field("sender_type", &self.sender_type)
            .field(
                "tenant_key",
                &self.tenant_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("extra_keys", &self.extra.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Mention entry inside `im.message.receive_v1.message.mentions`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct MessageMention {
    pub key: String,
    pub id: UserId,
    pub name: String,
    #[serde(default)]
    pub tenant_key: Option<String>,
    #[serde(default)]
    pub mentioned_type: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl fmt::Debug for MessageMention {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MessageMention")
            .field("key", &self.key)
            .field("id", &self.id)
            .field("name", &"[REDACTED]")
            .field(
                "tenant_key",
                &self.tenant_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("mentioned_type", &self.mentioned_type)
            .field("extra_keys", &self.extra.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Message body inside `im.message.receive_v1`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct EventMessage {
    pub message_id: String,
    #[serde(default)]
    pub root_id: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    pub create_time: String,
    #[serde(default)]
    pub update_time: Option<String>,
    pub chat_id: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    pub chat_type: String,
    pub message_type: String,
    pub content: String,
    #[serde(default, deserialize_with = "crate::feishu::null_as_default")]
    pub mentions: Vec<MessageMention>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl fmt::Debug for EventMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventMessage")
            .field("message_id", &"[REDACTED]")
            .field("chat_id", &"[REDACTED]")
            .field("chat_type", &self.chat_type)
            .field("message_type", &self.message_type)
            .field("content_len", &self.content.len())
            .field("mentions_count", &self.mentions.len())
            .field("extra_keys", &self.extra.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Official `im.message.receive_v1` event payload.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ImMessageReceiveV1 {
    pub sender: EventSender,
    pub message: EventMessage,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl fmt::Debug for ImMessageReceiveV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImMessageReceiveV1")
            .field("sender", &self.sender)
            .field("message", &self.message)
            .field("extra_keys", &self.extra.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Operator block inside `card.action.trigger` v2.0 callback payload.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CardOperator {
    #[serde(default)]
    pub tenant_key: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub open_id: Option<String>,
    #[serde(default)]
    pub union_id: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl fmt::Debug for CardOperator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CardOperator")
            .field(
                "tenant_key",
                &self.tenant_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("user_id", &self.user_id.as_ref().map(|_| "[REDACTED]"))
            .field("open_id", &self.open_id.as_ref().map(|_| "[REDACTED]"))
            .field("union_id", &self.union_id.as_ref().map(|_| "[REDACTED]"))
            .field("extra_keys", &self.extra.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Triggered interactive component action inside `card.action.trigger`.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CardAction {
    #[serde(default)]
    pub value: Option<Value>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub option: Option<String>,
    #[serde(default)]
    pub options: Option<Vec<String>>,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub form_value: Option<Value>,
    #[serde(default)]
    pub input_value: Option<String>,
    #[serde(default)]
    pub checked: Option<bool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl fmt::Debug for CardAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CardAction")
            .field("tag", &self.tag)
            .field("name", &self.name)
            .field("has_value", &self.value.is_some())
            .field("extra_keys", &self.extra.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Context block inside `card.action.trigger` v2.0 callback payload.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CardContext {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub preview_token: Option<String>,
    #[serde(default)]
    pub open_message_id: Option<String>,
    #[serde(default)]
    pub open_chat_id: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl fmt::Debug for CardContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CardContext")
            .field("url", &self.url.as_ref().map(|_| "[REDACTED]"))
            .field(
                "preview_token",
                &self.preview_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "open_message_id",
                &self.open_message_id.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "open_chat_id",
                &self.open_chat_id.as_ref().map(|_| "[REDACTED]"),
            )
            .field("extra_keys", &self.extra.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Official `card.action.trigger` v2.0 callback payload.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CardActionTrigger {
    pub operator: CardOperator,
    #[serde(default)]
    pub token: Option<String>,
    pub action: CardAction,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub delivery_type: Option<String>,
    #[serde(default)]
    pub context: Option<CardContext>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl fmt::Debug for CardActionTrigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CardActionTrigger")
            .field("operator", &self.operator)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("action", &self.action)
            .field("host", &self.host)
            .field("delivery_type", &self.delivery_type)
            .field("context", &self.context)
            .field("extra_keys", &self.extra.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Dispatched Feishu event parsed from a reassembled `pbbp2.Frame` JSON payload.
#[derive(Clone, PartialEq)]
pub enum FeishuEvent {
    ImMessageReceiveV1 {
        schema: Option<String>,
        header: EventHeader,
        event: Box<ImMessageReceiveV1>,
        extra: Map<String, Value>,
    },
    CardActionTrigger {
        schema: Option<String>,
        header: EventHeader,
        event: Box<CardActionTrigger>,
        extra: Map<String, Value>,
    },
    /// Any other subscribed event type, preserved verbatim.
    Unknown {
        schema: Option<String>,
        header: EventHeader,
        event: Value,
        extra: Map<String, Value>,
    },
}

impl fmt::Debug for FeishuEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ImMessageReceiveV1 { header, event, .. } => f
                .debug_struct("FeishuEvent::ImMessageReceiveV1")
                .field("header", header)
                .field("event", event)
                .finish(),
            Self::CardActionTrigger { header, event, .. } => f
                .debug_struct("FeishuEvent::CardActionTrigger")
                .field("header", header)
                .field("event", event)
                .finish(),
            Self::Unknown { header, .. } => f
                .debug_struct("FeishuEvent::Unknown")
                .field("header", header)
                .finish(),
        }
    }
}

impl FeishuEvent {
    /// Returns the `header.event_type` string.
    pub fn event_type(&self) -> &str {
        match self {
            Self::ImMessageReceiveV1 { header, .. }
            | Self::CardActionTrigger { header, .. }
            | Self::Unknown { header, .. } => &header.event_type,
        }
    }

    /// Returns the `header.event_id` string.
    pub fn event_id(&self) -> &str {
        match self {
            Self::ImMessageReceiveV1 { header, .. }
            | Self::CardActionTrigger { header, .. }
            | Self::Unknown { header, .. } => &header.event_id,
        }
    }

    /// Parses raw UTF-8 JSON bytes into a typed [`FeishuEvent`], preserving unknown fields verbatim.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        let envelope: EventEnvelope = serde_json::from_slice(bytes)?;
        match envelope.header.event_type.as_str() {
            EVENT_IM_MESSAGE_RECEIVE_V1 => {
                let parsed: ImMessageReceiveV1 = serde_json::from_value(envelope.event)?;
                Ok(Self::ImMessageReceiveV1 {
                    schema: envelope.schema,
                    header: envelope.header,
                    event: Box::new(parsed),
                    extra: envelope.extra,
                })
            }
            EVENT_CARD_ACTION_TRIGGER => {
                let parsed: CardActionTrigger = serde_json::from_value(envelope.event)?;
                Ok(Self::CardActionTrigger {
                    schema: envelope.schema,
                    header: envelope.header,
                    event: Box::new(parsed),
                    extra: envelope.extra,
                })
            }
            _ => Ok(Self::Unknown {
                schema: envelope.schema,
                header: envelope.header,
                event: envelope.event,
                extra: envelope.extra,
            }),
        }
    }
}

/// Async handler invoked for every decoded Feishu event.
///
/// Returning `Ok(Some(json))` embeds that JSON (base64-encoded) in the `pbbp2` ack payload — e.g.
/// to deliver an immediate toast or card update for `card.action.trigger`.
pub trait EventHandler: Send + Sync {
    fn handle(
        &self,
        event: FeishuEvent,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Value>, FeishuError>> + Send + '_>>;
}
