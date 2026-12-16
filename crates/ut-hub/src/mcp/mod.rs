//! Hub-side `untread` MCP service (`rmcp`), bridge token auth, capability matrix, and redaction
//! (`docs/tech/12-rust-migration.md` §3.1, §3.2, §3.3).

pub(crate) mod life;
mod outbound;
pub mod outbox;
pub mod policy;
pub mod redact;
pub mod server;
pub mod token;
mod tools;

#[cfg(test)]
pub(crate) mod tests;

pub use outbound::{ConfirmOutcome, confirm_outbound, reconcile_outbound_confirmations};
pub(crate) use outbound::{
    normalize_gitlab_host, normalize_gitlab_project, resolve_script_outbound, validate_github_repo,
    validate_safe_config_id,
};
pub use outbox::{
    EnqueueOutboxRequest, EnqueueOutboxResult, IDEM_KEY_MAX_CHARS, OutboxPort, OutboxPortError,
    OutboxTarget, StubOutboxPort, StubRecord,
};
pub use policy::{
    SUMMARY_MAX_CHARS, ToolAccess, ToolId, allowed_memory_visibilities, audit_self_access,
    evaluate_tool, fold_path, is_birth_profile_path, is_private_memory_path, memory_visibility,
    normalize_rel_path, record_self_access, scoped_summary, scoped_title,
};
pub use redact::{REDACTED_MASK, SecretRegistry, redact_patterns};
pub use server::{UntreadMcp, UntreadMcpSession};
pub use token::{
    BRIDGE_KEY_REL_PATH, DEFAULT_TOKEN_MAX_TTL_MS, IssueTokenRequest, RevokeReason, TokenAuthority,
    TokenError, TokenSigner, VerifiedRun,
};
pub use token::{RunTokenFacts, SignedToken};
