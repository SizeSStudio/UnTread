//! `ut-hub-runner`: native multi-provider LLM loop replacing JS `pi-coding-agent` (`docs/tech/12-rust-migration.md` §2.2, P-R4).
//!
//! Responsibilities:
//! - First-class streaming & tool calls for Anthropic Messages, OpenAI (Chat + Responses), Gemini, and Ollama (empty key allowed).
//! - Multi-key failover per endpoint with cached `model -> key` mapping.
//! - Pi `.jsonl` session compatibility, mid-run `steer`, thinking block stripping across model switches,
//!   scoped TTL `(provider, endpoint, model)` AutoCompact cache (`INV-A6`).
//! - MCP output 3-tier compression (`Exact`, `Compact`, `Passthrough`) and Active Image Manager batch eviction.

/// MCP tool output compression policy (`DESIGN §办1.1`, `12-rust-migration.md` §2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpCompressionTier {
    /// Deterministic structural field extraction.
    Exact,
    /// Summarize oversized payloads via the `light` model tier.
    Compact,
    /// Forward raw tool output unmodified.
    Passthrough,
}

/// Supported upstream LLM wire dialects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderDialect {
    AnthropicMessages,
    OpenAiChat,
    OpenAiResponses,
    GeminiGenerateContent,
    OllamaNative,
}

/// Validates that an external MCP entry in `mcp.yaml` does not collide with reserved internal IDs.
pub fn is_valid_external_mcp_name(name: &str) -> bool {
    !name.trim().is_empty() && !ut_protocol::is_reserved_mcp_id(name)
}
