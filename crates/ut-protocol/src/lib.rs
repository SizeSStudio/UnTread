//! `ut-protocol`: shared wire contracts across `ut-hub`, `ut-node`, `ut-relay`, `ut-kb`, and `ut-app`.
//!
//! Compile-time boundary (`docs/tech/12-rust-migration.md` §3):
//! - Zero internal workspace dependencies.
//! - `/api/v1` and `/node/v1` schemas only widen (checked against `crates/ut-protocol/snapshot.json`, baselined at the first Rust release;
//!   no TS wire parity, see `docs/tech/12-rust-migration.md` §0.1).
//! - Payloads exceeding `STREAM_CHUNK_BYTES` must stream in 64 KiB chunks without full-file buffering (`G4`).

/// Current `/api/v1` & `/node/v1` wire major version.
pub const PROTOCOL_VERSION: u32 = 1;

/// Standard streaming chunk size (64 KiB) for Noise payload frames and Vault transfers (`G4`).
pub const STREAM_CHUNK_BYTES: usize = 64 * 1024;

/// Reserved built-in MCP server identifiers that external `mcp.yaml` entries may never shadow (`DESIGN §办3.2`).
pub const RESERVED_MCP_IDS: [&str; 6] = [
    "untread",
    "ut",
    "sbot",
    "untread-kb",
    "ut-kb",
    "sbot-kb",
];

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
