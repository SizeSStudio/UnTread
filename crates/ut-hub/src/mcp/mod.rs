//! Hub-side `untread` MCP service (`rmcp`), bridge token auth, capability matrix, and redaction
//! (`docs/tech/12-rust-migration.md` §3.1, §3.2, §3.3).

pub mod outbox;
pub mod policy;
pub mod redact;
pub mod server;
pub mod token;

#[cfg(test)]
mod tests;

pub use outbox::{
    EnqueueOutboxRequest, EnqueueOutboxResult, OutboxPort, OutboxPortError, StubOutboxPort,
};
pub use policy::{
    SUMMARY_MAX_CHARS, SUMMARY_MAX_LINES, ToolAccess, ToolId, allowed_memory_visibilities,
    cap_self_summary, evaluate_tool, is_private_memory_path, normalize_rel_path,
    record_self_access,
};
pub use redact::{REDACTED_MASK, SecretRegistry, redact_patterns};
pub use server::{UntreadMcp, UntreadMcpSession};
pub use token::{
    DEFAULT_TOKEN_TTL_MS, IssueTokenRequest, RevokeReason, TokenAuthority, TokenError, TokenSigner,
    VerifiedRun,
};
