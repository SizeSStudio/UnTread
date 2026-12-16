//! `ut-protocol`: wire contracts shared by every crate (`docs/tech/12-rust-migration.md` §7).
//!
//! - No workspace dependencies; every cross-crate type lives here.
//! - `/api/v1` and `/node/v1` only widen; the snapshot baseline is the first Rust release (`cargo test -p ut-protocol`),
//!   with no TS wire parity.
//! - Large payloads stream as blob messages: the sender keeps each message to one envelope, the
//!   receiver accepts up to `STREAM_CHUNK_BYTES` raw bytes per chunk (12 §7.2 G3).

pub mod api;
pub mod frame;
pub mod mcp;
pub mod node;
pub mod noise;
pub mod relay_deploy;

/// Current `/api/v1` & `/node/v1` wire major version.
pub const PROTOCOL_VERSION: u32 = 1;

/// Standard streaming chunk size (64 KiB) for Noise payload frames and large transfers (12 §7.2 G3).
pub const STREAM_CHUNK_BYTES: usize = 64 * 1024;

/// Reserved built-in MCP server identifiers that external `mcp.yaml` entries may never shadow so `untread` cannot be impersonated.
pub const RESERVED_MCP_IDS: [&str; 6] = ["untread", "ut", "sbot", "untread-kb", "ut-kb", "sbot-kb"];

/// Returns `true` if `name` collides (case-insensitively) with any reserved internal MCP identifier.
pub fn is_reserved_mcp_id(name: &str) -> bool {
    let trimmed = name.trim();
    RESERVED_MCP_IDS
        .iter()
        .any(|reserved| trimmed.eq_ignore_ascii_case(reserved))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_mcp_ids_are_case_insensitive() {
        assert!(is_reserved_mcp_id("UnTread"));
        assert!(is_reserved_mcp_id(" sbot-kb "));
        assert!(!is_reserved_mcp_id("github"));
    }
}
