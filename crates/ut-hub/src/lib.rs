//! `ut-hub`: UnTread core brain (`docs/tech/03-hub.md`, `12-rust-migration.md` Wave R6).
//!
//! Enforces:
//! - Three hard red lines: L2 outbound approval cards, write-only secrets, and `self/` isolation (`DESIGN §读5.1`).
//! - TLA+ state machines: `DispatcherInbox`, `ApprovalOutbox`, `TaskLifecycle`, `ImproveRollback`.
//! - Compile-time read-only boundary to `ut-kb` (`default-features = false, features = ["readonly"]`).

pub use ut_hub_feishu::FEISHU_WS_ACK_DEADLINE_MS;
pub use ut_hub_lens::LensKind;
pub use ut_hub_runner::{McpCompressionTier, ProviderDialect};

/// Debounce window (milliseconds) before emitting task-completion notifications (`INV-A1`).
pub const TASK_DONE_NOTIFY_DEBOUNCE_MS: u64 = 2_500;

/// Target `sbot.db` schema version verified at boot.
pub const fn target_db_version() -> u32 {
    ut_hub_db::TARGET_USER_VERSION
}

/// Read-only KB query tokenization exposed to Hub search (`ut-kb::ingest` is unreachable at compile time).
pub fn tokenize_kb_query(q: &str) -> String {
    ut_kb::tokenize::cjk_tokenize(q)
}

/// Shared CLI banner entrypoint for `ut` and `ut-hub` binaries during Wave R6 bootstrap.
pub fn print_bootstrap_banner(bin_name: &str) {
    println!(
        "{bin_name} v{} (protocol v{}, target sbot.db user_version={}) — Wave R6 skeleton",
        env!("CARGO_PKG_VERSION"),
        ut_protocol::PROTOCOL_VERSION,
        target_db_version()
    );
}
