//! `ut-node`: dual-channel distributed node daemon (`docs/tech/05-node.md`, `12-rust-migration.md` §2.1, Wave R5).
//!
//! Deliberately carries ZERO runtime dependency on `herdr-core` (see `12-rust-migration.md` §2.1):
//! - `pty` (Channel A · `ut-pty`): built-in persistent PTY session pool (`portable-pty` + ring replay buffer + OSC 7501).
//! - `adapters` (Channel B): structured agent adapters (`agy acp`, Claude CLI/ACP, Codex `app-server`, Pi `--mode rpc`, generic ACP).

pub mod pty {
    //! Channel A (`ut-pty`): persistent interactive PTY sessions streamed over Noise NK to NSH `<Terminal>`.

    /// Default ring-buffer replay bytes retained per persistent PTY session across client reconnects (`P-R2`).
    pub const DEFAULT_REPLAY_RING_BYTES: usize = 64 * 1024;

    /// Terminal semantic status reported via structured OSC 7501 sequences (never PTY screen-scraping, `INV-A2`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Osc7501State {
        Running,
        NeedsInput,
        Idle,
    }
}

pub mod adapters {
    //! Channel B: structured coding-agent adapters reporting explicit capability flags (`DESIGN §办3.2`).

    /// Capability flags advertised per structured adapter.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct AdapterCapabilities {
        pub mid_turn_steer: bool,
        pub resume_session: bool,
        pub permission_prompts: bool,
        pub ask_user: bool,
    }
}

/// Built-in embedded `ut-kb` online sources available on this node (`G2`).
pub const NODE_KB_SOURCES: [&str; 4] = ut_kb::ingest::BUILTIN_ONLINE_SOURCES;
