//! Feishu application WebSocket long-connection module (`docs/tech/12-rust-migration.md` §6, §8 P3).
//!
//! Implements the `pbbp2.Frame` protobuf transport over `tokio-tungstenite`, HTTP endpoint
//! discovery (`/callback/ws/endpoint`), ping/pong keepalive with dynamic server config updates,
//! fragmented large-event reassembly, typed event dispatch (`im.message.receive_v1`,
//! `card.action.trigger`) preserving unknown fields, reconnect backfill hook trait, and strict
//! credential/identity log redaction.
//!
//! S1 adds ingest (`ingest`): messages into `ut.db`, owner DMs onto the main lane, and history
//! backfill after reconnects (`openapi`), since Feishu does not redeliver missed events.

pub mod ack;
pub mod cardkit;
pub mod client;
pub mod event;
pub mod fragment;
pub mod group_agent;
pub mod hooks;
pub mod ingest;
pub mod internal_id;
pub mod message;
pub mod observer;
pub mod openapi;
pub mod proto;
pub mod reaction;
pub mod redact;

#[cfg(test)]
mod tests;

pub use client::{
    ConnectionState, DEFAULT_ACK_TIMEOUT, DEFAULT_ENDPOINT_TIMEOUT, DEFAULT_FEISHU_DOMAIN,
    DEFAULT_HANDSHAKE_TIMEOUT, DEFAULT_PING_TIMEOUT, EndpointTicket, FeishuWsClient,
    FeishuWsConfig, FeishuWsHandle, NoopBackfillHook, ReconnectBackfillHook, ReconnectContext,
    ServerClientConfig, WS_ENDPOINT_PATH, endpoint_code,
};
pub use event::{
    CardAction, CardActionTrigger, CardContext, CardOperator, EVENT_CARD_ACTION_TRIGGER,
    EVENT_IM_MESSAGE_RECEIVE_V1, EventEnvelope, EventHandler, EventHeader, EventMessage,
    EventSender, FeishuEvent, ImMessageReceiveV1, MessageMention, UserId,
};
pub use fragment::{
    DEFAULT_FRAGMENT_TTL, DEFAULT_MAX_FRAGMENTS, DEFAULT_MAX_INFLIGHT, ExpiredFragment,
    FragmentAssembler, FragmentError, FragmentMeta,
};
pub use ingest::{
    BackfillReport, Backfiller, CardActionSink, FeishuInbound, Ingest, IngestConfig, IngestError,
    Ingested, MAIN_LANE, NoopCardSink,
};
pub use message::{IncomingMessage, Mention};
pub use observer::{FeishuUserObserver, ObserverConfig, ObserverReport, ObserverStatus};
pub use openapi::{ApiCallError, ChatInfo, MessageHistory, OpenApi, Page};
pub use proto::{AckPayload, Frame, FrameMethod, Header, header_key, message_type};
pub use redact::{Redactor, SecretString};

/// Errors returned by the Feishu WebSocket client and event handlers.
#[derive(Debug, thiserror::Error)]
pub enum FeishuError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("endpoint discovery failed: {0}")]
    Endpoint(String),
    #[error("endpoint rejected request: code={code}, msg={msg}")]
    EndpointCode { code: i64, msg: String },
    #[error("websocket transport error: {0}")]
    Transport(String),
    #[error("websocket handshake timed out")]
    HandshakeTimeout,
    #[error("reconnect attempts exhausted after {attempts} tries")]
    ReconnectExhausted { attempts: i32 },
    #[error("event handler failed: {0}")]
    Handler(String),
    #[error("internal error: {0}")]
    Internal(String),
}

/// `#[serde(default, deserialize_with = "null_as_default")]`: Feishu sends `"items": null` /
/// `"mentions": null` for empty lists, and `default` alone only covers a missing field.
pub(crate) fn null_as_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de> + Default,
{
    Ok(<Option<T> as serde::Deserialize>::deserialize(d)?.unwrap_or_default())
}
