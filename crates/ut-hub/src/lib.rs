//! `ut-hub`: the always-on hub (`docs/tech/12-rust-migration.md` §1, §3, §6).
//!
//! Runs no model loop: every role is handed to an agent on a node (12 §2). Holds outbound credentials,
//! `self/` and secrets; agents reach them only through the `untread` MCP (12 §3).

pub mod api;
pub mod boot;
pub mod chart;
pub mod config;
pub mod deliveries;
pub mod feishu;
mod ffi;
pub mod home;
pub mod kb;
pub mod lane;
pub mod learn;
pub mod life;
pub mod mcp;
pub mod memory;
pub mod node;
pub mod outbox;
pub mod pair_link;
pub mod push;
mod rule_review;
pub mod skills;
pub mod soul;
pub mod sources;
pub mod store;
pub mod timers;
pub mod triage;

/// Debounce before announcing a task as done, so a tool finishing just before the next turn does not ping.
pub const TASK_DONE_NOTIFY_DEBOUNCE_MS: u64 = 2_500;

/// Shared banner for the `ut` and `ut-hub` binaries.
pub fn print_bootstrap_banner(bin_name: &str) {
    println!(
        "{bin_name} v{} (protocol v{}, schema v{})",
        env!("CARGO_PKG_VERSION"),
        ut_protocol::PROTOCOL_VERSION,
        store::SCHEMA_VERSION,
    );
}
