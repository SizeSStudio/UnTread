//! Per-agent differences on top of the one generic adapter (12 §2.2). Everything here was measured in P2
//! (`docs/tech/log.md`, v0.30 P2 row); nothing is inferred from an agent's name at runtime beyond picking a patch.

use std::path::{Path, PathBuf};

use agent_client_protocol::v1::schema::{ContentBlock, Meta, SystemPrompt, TextContent};
use serde_json::{Value, json};

use super::AgentCommand;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    /// Official `agy acp --stdio`, unmodified (12 §2.2, D13).
    Agy,
    /// `@agentclientprotocol/claude-agent-acp` on a pinned Node.
    ClaudeAgentAcp,
    /// Any other ACP agent (tests: `fake-acp`).
    Generic,
}

/// How to put the agent into its widest permission mode for an owner thread (12 §3.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WidestMode {
    /// `session/set_config_option { configId, value }`.
    ConfigOption {
        config_id: String,
        value: String,
    },
    /// `session/set_mode { modeId }`.
    Mode(String),
    None,
}

#[derive(Debug, Clone)]
pub struct AgentPatch {
    pub kind: AgentKind,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub extra_env_keys: Vec<String>,
    pub set_env: Vec<(String, String)>,
}

impl AgentPatch {
    /// agy 1.5.25. `--include-default-customizations=false` keeps the machine's own agy plugins/MCP/rules out of
    /// UT sessions unless asked (TS `AGY_OFFLINE_ARGS`); the owner's own rules still live in `~/.gemini`.
    pub fn agy(binary: impl Into<PathBuf>, include_default_customizations: bool) -> Self {
        let mut args = vec!["acp".to_string(), "--stdio".to_string()];
        if !include_default_customizations {
            args.push("--include-default-customizations=false".into());
        }
        Self {
            kind: AgentKind::Agy,
            program: binary.into(),
            args,
            extra_env_keys: vec![],
            set_env: vec![],
        }
    }

    /// claude-agent-acp run by an explicit Node binary (both pinned, 12 §4.5).
    pub fn claude_agent_acp(node: impl Into<PathBuf>, entry: &Path) -> Self {
        Self {
            kind: AgentKind::ClaudeAgentAcp,
            program: node.into(),
            args: vec![entry.display().to_string()],
            // Its own login lives under the user's Claude config; let a non-default one through.
            extra_env_keys: vec!["CLAUDE_CONFIG_DIR".into()],
            set_env: vec![],
        }
    }

    pub fn generic(program: impl Into<PathBuf>, args: Vec<String>) -> Self {
        Self {
            kind: AgentKind::Generic,
            program: program.into(),
            args,
            extra_env_keys: vec![],
            set_env: vec![],
        }
    }

    pub fn command(&self, cwd: &Path) -> AgentCommand {
        AgentCommand {
            program: self.program.clone(),
            args: self.args.clone(),
            cwd: cwd.to_path_buf(),
            extra_env_keys: self.extra_env_keys.clone(),
            set_env: self.set_env.clone(),
        }
    }

    /// Session-level persona (12 §4.3): never a file in the repo.
    /// - agy: `_meta.antigravity.systemPrompt.append` (advertised as `agentCapabilities._meta.antigravity
    ///   .systemPrompt.append`; agy logs "missing 'append' key" for any other shape). Plain
    ///   `_meta.systemPrompt` is silently ignored.
    /// - claude-agent-acp: the spec field `systemPrompt { mode: append }`, appended to the Claude Code preset.
    pub fn persona(&self, text: &str) -> (Option<SystemPrompt>, Option<Meta>) {
        match self.kind {
            AgentKind::Agy => {
                let mut meta = Meta::new();
                meta.insert(
                    "antigravity".into(),
                    json!({ "systemPrompt": { "append": text } }),
                );
                (None, Some(meta))
            }
            AgentKind::ClaudeAgentAcp | AgentKind::Generic => (
                Some(SystemPrompt::new(vec![ContentBlock::Text(
                    TextContent::new(text),
                )])),
                None,
            ),
        }
    }

    /// Widest mode for an owner thread (12 §3.1).
    /// - agy: `mode` config option, value `auto` ("approve edits and safe commands; ask before irreversible
    ///   actions"). It is the widest per-session value; what agy still asks arrives as `request_permission` and
    ///   becomes a glance card. agy's process-wide `--dangerously-skip-permissions` is not used: it would also
    ///   silence the asks of job/system runs sharing the process.
    /// - claude-agent-acp: `bypassPermissions` (offered when not root, or with `IS_SANDBOX`). Its new sessions
    ///   start in `auto` (log.md P5–P8), which still routes some calls through its classifier.
    pub fn widest_mode(&self) -> WidestMode {
        match self.kind {
            AgentKind::Agy => WidestMode::ConfigOption {
                config_id: "mode".into(),
                value: "auto".into(),
            },
            AgentKind::ClaudeAgentAcp => WidestMode::Mode("bypassPermissions".into()),
            AgentKind::Generic => WidestMode::None,
        }
    }

    /// Whether a second `session/prompt` during a turn steers it. agy documents it; claude-agent-acp advertises
    /// `_meta.steering.supported` and queues otherwise.
    pub fn steers_mid_turn(&self, init: &Value) -> bool {
        match self.kind {
            AgentKind::Agy => true,
            AgentKind::ClaudeAgentAcp | AgentKind::Generic => init
                .pointer("/_meta/steering/supported")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }
}

/// Session capabilities read from `initialize`, used instead of the agent's name where possible.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionCaps {
    pub load: bool,
    pub resume: bool,
    pub close: bool,
}

impl SessionCaps {
    pub fn from_initialize(init: &Value) -> Self {
        let caps = init.get("agentCapabilities").unwrap_or(&Value::Null);
        let sc = caps.get("sessionCapabilities").unwrap_or(&Value::Null);
        Self {
            load: caps
                .get("loadSession")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || sc.get("load").is_some(),
            resume: sc.get("resume").is_some(),
            close: sc.get("close").is_some(),
        }
    }
}
