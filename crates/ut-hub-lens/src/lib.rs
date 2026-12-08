//! `ut-hub-lens`: deterministic natal/divination math engines & pure-Rust SVG -> `resvg` card renderer (`G9`).
//!
//! Produces identical SVG/PNG output across headless Linux VPS (Feishu cards) and NSH desktop/mobile clients.

/// Supported deterministic lens engines (`DESIGN §参1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LensKind {
    Bazi,
    Ziwei,
    Liuyao,
}

/// Bound wire protocol version.
pub const WIRE_PROTOCOL_VERSION: u32 = ut_protocol::PROTOCOL_VERSION;
