//! Feishu long-connection `pbbp2` protobuf wire frames (`Header` and `Frame`).
//!
//! Field tags and proto2 `required` semantics match `@larksuiteoapi/node-sdk`'s `pbbp2` schema so
//! zero-valued required fields (such as `SeqID = 0`, `LogID = 0`, `method = 0` on ping frames) are
//! always serialized on the wire.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use prost::Message;
use serde::{Deserialize, Serialize};

/// Protobuf `pbbp2.Header` key-value metadata entry.
#[derive(Clone, PartialEq, Eq, Message)]
pub struct Header {
    /// Header key (proto2 required).
    #[prost(string, required, tag = "1")]
    pub key: String,
    /// Header value (proto2 required).
    #[prost(string, required, tag = "2")]
    pub value: String,
}

/// Protobuf `pbbp2.Frame` binary WebSocket envelope.
#[derive(Clone, PartialEq, Eq, Message)]
pub struct Frame {
    /// Monotonic frame sequence ID (proto2 required).
    #[prost(uint64, required, tag = "1")]
    pub seq_id: u64,
    /// Trace/log ID (proto2 required).
    #[prost(uint64, required, tag = "2")]
    pub log_id: u64,
    /// Gateway service identifier from the WS endpoint URL `service_id` query parameter.
    #[prost(int32, required, tag = "3")]
    pub service: i32,
    /// Frame category: `0` = control (`ping`/`pong`), `1` = data (`event`/`card`).
    #[prost(int32, required, tag = "4")]
    pub method: i32,
    /// Key-value frame headers (`type`, `message_id`, `sum`, `seq`, `trace_id`, `biz_rt`, ...).
    #[prost(message, repeated, tag = "5")]
    pub headers: Vec<Header>,
    /// Optional payload encoding descriptor.
    #[prost(string, optional, tag = "6")]
    pub payload_encoding: Option<String>,
    /// Optional payload MIME/type descriptor.
    #[prost(string, optional, tag = "7")]
    pub payload_type: Option<String>,
    /// Optional binary/UTF-8 JSON payload.
    #[prost(bytes = "vec", optional, tag = "8")]
    pub payload: Option<Vec<u8>>,
    /// Optional string log ID.
    #[prost(string, optional, tag = "9")]
    pub log_id_new: Option<String>,
}

/// Frame `method` discriminant defined by Feishu `pbbp2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum FrameMethod {
    /// Control frame (`ping` / `pong`).
    Control = 0,
    /// Data frame (`event` / `card`).
    Data = 1,
}

impl FrameMethod {
    /// Parses the raw protobuf `method` integer.
    pub fn from_raw(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::Control),
            1 => Some(Self::Data),
            _ => None,
        }
    }
}

/// Standard `pbbp2.Frame` header keys used by Feishu WS gateways.
pub mod header_key {
    pub const TYPE: &str = "type";
    pub const MESSAGE_ID: &str = "message_id";
    pub const SUM: &str = "sum";
    pub const SEQ: &str = "seq";
    pub const TRACE_ID: &str = "trace_id";
    pub const BIZ_RT: &str = "biz_rt";
    pub const HANDSHAKE_STATUS: &str = "handshake-status";
    pub const HANDSHAKE_MSG: &str = "handshake-msg";
    pub const HANDSHAKE_AUTH_ERR_CODE: &str = "handshake-autherrcode";
}

/// Standard values for the `type` header on `pbbp2.Frame`.
pub mod message_type {
    pub const EVENT: &str = "event";
    pub const CARD: &str = "card";
    pub const PING: &str = "ping";
    pub const PONG: &str = "pong";
}

/// JSON payload written into an ack `pbbp2.Frame` back to the Feishu WS gateway.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AckPayload {
    /// HTTP-style status code (`200` on success, `500` on handler failure).
    pub code: u16,
    /// Optional base64-encoded JSON body (e.g., card toast / update response).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

impl AckPayload {
    /// Builds a `200 OK` ack payload with optional JSON response body base64-encoded per SDK spec.
    pub fn ok(body: Option<&serde_json::Value>) -> Result<Self, serde_json::Error> {
        let data = match body {
            Some(v) => {
                let raw = serde_json::to_vec(v)?;
                Some(BASE64_STANDARD.encode(raw))
            }
            None => None,
        };
        Ok(Self { code: 200, data })
    }

    /// Builds a `500 Internal Server Error` ack payload.
    pub fn internal_error() -> Self {
        Self {
            code: 500,
            data: None,
        }
    }
}

impl Frame {
    /// Returns the first header matching `key`.
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.key == key)
            .map(|h| h.value.as_str())
    }

    /// Returns the parsed [`FrameMethod`].
    pub fn frame_method(&self) -> Option<FrameMethod> {
        FrameMethod::from_raw(self.method)
    }

    /// Builds a control `ping` frame matching `@larksuiteoapi/node-sdk`'s `WSClient.pingLoop`.
    pub fn new_ping(service: i32) -> Self {
        Self {
            seq_id: 0,
            log_id: 0,
            service,
            method: FrameMethod::Control as i32,
            headers: vec![Header {
                key: header_key::TYPE.to_owned(),
                value: message_type::PING.to_owned(),
            }],
            payload_encoding: None,
            payload_type: None,
            payload: None,
            log_id_new: None,
        }
    }

    /// Builds an ack frame echoing the incoming data frame's metadata plus `biz_rt` and JSON payload.
    pub fn new_ack(
        incoming: &Frame,
        biz_rt_ms: u128,
        ack: &AckPayload,
    ) -> Result<Self, serde_json::Error> {
        let mut headers = incoming.headers.clone();
        headers.push(Header {
            key: header_key::BIZ_RT.to_owned(),
            value: biz_rt_ms.to_string(),
        });
        let payload = serde_json::to_vec(ack)?;
        Ok(Self {
            seq_id: incoming.seq_id,
            log_id: incoming.log_id,
            service: incoming.service,
            method: incoming.method,
            headers,
            payload_encoding: incoming.payload_encoding.clone(),
            payload_type: incoming.payload_type.clone(),
            payload: Some(payload),
            log_id_new: incoming.log_id_new.clone(),
        })
    }

    /// Encodes the frame into protobuf wire bytes.
    pub fn encode_to_bytes(&self) -> Vec<u8> {
        self.encode_to_vec()
    }

    /// Decodes a frame from protobuf wire bytes.
    pub fn decode_from_bytes(bytes: &[u8]) -> Result<Self, prost::DecodeError> {
        Self::decode(bytes)
    }
}
