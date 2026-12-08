//! `ut-hub-feishu`: native Feishu long-connection & CardKit adapter (`docs/tech/12-rust-migration.md` P-R5).
//!
//! Replaces `@larksuiteoapi/node-sdk` with `prost` (`pbbp2.Frame`) + `tokio-tungstenite`,
//! guarantees <3s frame ACK, ~1.3 Hz single-in-flight CardKit streaming, and zero-secret logging.

/// Maximum frame ACK deadline mandated by Feishu long-connection gateway (milliseconds).
pub const FEISHU_WS_ACK_DEADLINE_MS: u64 = 3_000;

/// Verified single-card streaming interval (~1.3 updates/sec, `docs/tech/log.md` P9).
pub const CARDKIT_STREAM_INTERVAL_MS: u64 = 750;

/// Bound wire protocol version.
pub const WIRE_PROTOCOL_VERSION: u32 = ut_protocol::PROTOCOL_VERSION;
