//! `ut-node`: runs agents for the hub (`docs/tech/12-rust-migration.md` §1, §2, §4).
//!
//! One generic ACP adapter (`agent-client-protocol`) with small per-agent patches; no built-in terminal in S1.

pub mod acp;
pub mod agy_profile;
pub mod attachments;
#[cfg(unix)]
pub mod bridge;
mod command_cache;
pub mod daemon;
pub mod external_sessions;
pub mod fallback;
pub mod git_ops;
pub mod journal;
pub mod oneshot;
pub mod probes;
pub mod progress;
pub mod redact;
pub mod relay_link;
pub mod rules;
pub mod seat;
pub mod supervisor;
pub mod version;

pub mod adapters {
    //! ACP adapter and per-agent patches (12 §2.2).

    /// Capability flags an adapter reports instead of being identified by name.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct AdapterCapabilities {
        pub mid_turn_steer: bool,
        pub resume_session: bool,
        pub permission_prompts: bool,
        pub ask_user: bool,
    }
}
