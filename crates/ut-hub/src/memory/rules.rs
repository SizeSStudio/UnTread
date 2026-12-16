//! Long-term rules single source of truth & managed rule block generation (12 §4.3).
//!
//! Rules and writing preferences live in ONE file inside `agent-home` (`rules.md`).
//! From that single source, the hub computes a [`ManagedRules`] payload (`{ hash, text }`)
//! for `NodeCmd::RulesSync` so every node injects the exact same UT-managed block into
//! user-level agent rule files (`~/.claude/CLAUDE.md`, `~/.gemini/GEMINI.md`, `~/.codex/AGENTS.md`)
//! without touching repository files.
//!
//! Hard safety guards (12 §3.1, §4.3):
//! - Secrets / tokens / credentials are rejected before writing `rules.md` or generating a block.
//! - Managed marker strings cannot be forged inside the rules body.

use ut_protocol::mcp;
use ut_protocol::node::ManagedRules;

use crate::mcp::redact::SecretRegistry;

/// Single-source-of-truth path inside `agent-home` for the owner's long-term rules (12 §4.3).
pub const LONG_TERM_RULES_PATH: &str = "rules.md";

/// Marker strings, shared with the node through `ut_protocol::mcp` (review #15).
pub use ut_protocol::mcp::{MANAGED_END_MARKER, MANAGED_START_PREFIX, render_managed_block};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RulesError {
    #[error("long-term rules rejected: contains a secret or credential pattern (12 §3.1)")]
    ContainsSecret,
    #[error("long-term rules rejected: body must not contain UT:MANAGED markers")]
    ContainsManagedMarker,
    #[error("long-term rules rejected: exceeds maximum size ({actual} > {max} bytes)")]
    TooLarge { actual: usize, max: usize },
}

/// Maximum managed rules size (64 KiB) so user-level rule files stay concise.
pub const MAX_RULES_BYTES: usize = 64 * 1024;

/// Checks `raw_markdown` against [`SecretRegistry`] and marker injection, then produces the
/// [`ManagedRules`] (`{ hash, text }`) sent via `NodeCmd::RulesSync`, normalized and hashed by
/// `ut_protocol::mcp::managed_rules` exactly as the node does.
pub fn build_managed_rules(
    raw_markdown: &str,
    secrets: &SecretRegistry,
) -> Result<ManagedRules, RulesError> {
    // Include the final LF written by the repo so a valid write always passes the next read.
    let managed = mcp::managed_rules(raw_markdown);
    let persisted_bytes = managed.text.len() + usize::from(!managed.text.is_empty());
    if persisted_bytes > MAX_RULES_BYTES {
        return Err(RulesError::TooLarge {
            actual: persisted_bytes,
            max: MAX_RULES_BYTES,
        });
    }
    if secrets.contains_secret(raw_markdown) {
        return Err(RulesError::ContainsSecret);
    }
    if raw_markdown.contains("UT:MANAGED:START") || raw_markdown.contains("UT:MANAGED:END") {
        return Err(RulesError::ContainsManagedMarker);
    }
    Ok(managed)
}
