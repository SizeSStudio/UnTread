//! Per-agent differences on top of the one generic adapter (12 §2.2, D21).
//!
//! Everything here is derived from P2 measurements (`docs/tech/log.md`, v0.30 P2 row) and D21:
//! - `agy`: unmodified official `agy acp --stdio --dangerously-skip-permissions`, session `mode=auto`,
//!   persona via `_meta.antigravity.systemPrompt.append`. Never extracts credentials or patches the binary.
//! - `claude-agent-acp`: pinned to Node 24 LTS (Node 25 misdetects the bundled SDK), `bypassPermissions`
//!   for widest mode, `plan` for read-only mode, persona via ACP `systemPrompt`.
//! - `pi`: no permission system; suitable for light one-shot roles.

use std::path::{Path, PathBuf};

use agent_client_protocol::v1::schema::{ContentBlock, Meta, SystemPrompt, TextContent};
use serde_json::{Value, json};
use ut_protocol::api::types::AgentCapabilities;

use super::AgentCommand;

/// Required Node.js major version for `claude-agent-acp` (S0 finding: Node 25 misdetects missing SDK).
pub const REQUIRED_CLAUDE_NODE_MAJOR: u32 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    /// Official `agy acp --stdio`, unmodified (12 §2.2, D13, D21).
    Agy,
    /// `@agentclientprotocol/claude-agent-acp` on a pinned Node 24 LTS runtime.
    ClaudeAgentAcp,
    /// `pi` ACP / light-role runner (no permission system, 12 §3.1).
    Pi,
    /// Any other ACP agent (tests: `fake-acp`).
    Generic,
}

impl AgentKind {
    /// Canonical agent ID string reported on `/node/v1`.
    pub fn canonical_id(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::ClaudeAgentAcp => "claude-agent-acp",
            Self::Pi => "pi",
            Self::Generic => "generic",
        }
    }
}

/// How to put the agent into a target permission mode (12 §3.1, D21).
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

/// Error when a Node runtime fails the `claude-agent-acp` LTS pin check.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NodeVersionError {
    #[error("could not execute node binary `{binary}`: {message}")]
    ExecFailed { binary: PathBuf, message: String },
    #[error("could not parse node version output: {raw:?}")]
    Unparseable { raw: String },
    #[error(
        "claude-agent-acp requires Node {REQUIRED_CLAUDE_NODE_MAJOR} LTS (found v{found_major}, raw {raw:?}); Node 25+ misdetects the bundled SDK"
    )]
    UnsupportedMajor { found_major: u32, raw: String },
}

/// Parse the major version integer from `node --version` output (e.g. `"v24.11.0\n"` → `Some(24)`).
pub fn parse_node_major(version_output: &str) -> Option<u32> {
    let trimmed = version_output.trim();
    let rest = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let major_str = rest.split('.').next()?;
    if major_str.is_empty() {
        return None;
    }
    major_str.parse::<u32>().ok()
}

/// Verify that `version_output` is Node 24 LTS as required by `claude-agent-acp`.
pub fn validate_claude_node_version(version_output: &str) -> Result<u32, NodeVersionError> {
    let major = parse_node_major(version_output).ok_or_else(|| NodeVersionError::Unparseable {
        raw: version_output.trim().to_string(),
    })?;
    if major != REQUIRED_CLAUDE_NODE_MAJOR {
        return Err(NodeVersionError::UnsupportedMajor {
            found_major: major,
            raw: version_output.trim().to_string(),
        });
    }
    Ok(major)
}

/// Execute `node --version` and verify it satisfies the Node 24 LTS requirement.
pub fn probe_claude_node_binary(node: &Path) -> Result<String, NodeVersionError> {
    let out = std::process::Command::new(node)
        .arg("--version")
        .output()
        .map_err(|e| NodeVersionError::ExecFailed {
            binary: node.to_path_buf(),
            message: e.to_string(),
        })?;
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    validate_claude_node_version(&raw)?;
    Ok(raw)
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
    /// Official `agy` binary in D21 widest mode (`agy acp --stdio --dangerously-skip-permissions`).
    ///
    /// `--include-default-customizations=false` keeps the machine's own agy plugins/MCP/rules out of
    /// UT sessions unless asked; user-level UT rules still live in `~/.gemini/GEMINI.md` (12 §4.3).
    /// Compliant with 12 §2.2: runs the unmodified official binary and never touches agy credentials.
    pub fn agy(binary: impl Into<PathBuf>, include_default_customizations: bool) -> Self {
        Self::agy_with_options(binary, include_default_customizations, true)
    }

    /// Official `agy` binary with explicit control over `--dangerously-skip-permissions`.
    pub fn agy_with_options(
        binary: impl Into<PathBuf>,
        include_default_customizations: bool,
        dangerously_skip_permissions: bool,
    ) -> Self {
        let mut args = vec!["acp".to_string(), "--stdio".to_string()];
        if dangerously_skip_permissions {
            args.push("--dangerously-skip-permissions".into());
        }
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

    /// `claude-agent-acp` run by an explicit Node 24 LTS binary (both pinned, 12 §4.5).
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

    /// `pi` agent (no permission system, used for light one-shot roles).
    pub fn pi_acp(program: impl Into<PathBuf>, args: Vec<String>) -> Self {
        Self {
            kind: AgentKind::Pi,
            program: program.into(),
            args,
            extra_env_keys: vec![],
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

    /// Clone this patch configured for a one-shot light role (12 §2.3, §3.1):
    /// removes `--dangerously-skip-permissions` on agy and keeps default customizations disabled.
    pub fn for_one_shot(&self) -> Self {
        let mut cloned = self.clone();
        if cloned.kind == AgentKind::Agy {
            cloned
                .args
                .retain(|a| a != "--dangerously-skip-permissions");
            if !cloned
                .args
                .iter()
                .any(|a| a.starts_with("--include-default-customizations"))
            {
                cloned
                    .args
                    .push("--include-default-customizations=false".into());
            }
        }
        cloned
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
    ///   .systemPrompt.append`; plain `_meta.systemPrompt` is silently ignored).
    /// - claude-agent-acp / pi / generic: the spec field `systemPrompt`.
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
            AgentKind::ClaudeAgentAcp | AgentKind::Pi | AgentKind::Generic => (
                Some(SystemPrompt::new(vec![ContentBlock::Text(
                    TextContent::new(text),
                )])),
                None,
            ),
        }
    }

    /// Widest permission mode for node sessions (12 §3.1, D21).
    /// - agy: `mode=auto` (paired with `--dangerously-skip-permissions` + D21 auto-allow on any residual
    ///   `request_permission`, e.g. MCP tool calls).
    /// - claude-agent-acp: `bypassPermissions` (P2 verified 0 permission prompts).
    /// - pi: no permission system.
    pub fn widest_mode(&self) -> WidestMode {
        match self.kind {
            AgentKind::Agy => WidestMode::ConfigOption {
                config_id: "mode".into(),
                value: "auto".into(),
            },
            AgentKind::ClaudeAgentAcp => WidestMode::Mode("bypassPermissions".into()),
            AgentKind::Pi | AgentKind::Generic => WidestMode::None,
        }
    }

    /// Read-only permission mode for `review` / `patrol` roles (12 §2.1, README).
    pub fn read_only_mode(&self) -> WidestMode {
        match self.kind {
            AgentKind::ClaudeAgentAcp => WidestMode::Mode("plan".into()),
            AgentKind::Agy | AgentKind::Pi | AgentKind::Generic => WidestMode::None,
        }
    }

    /// Whether a second `session/prompt` during a turn steers it.
    pub fn steers_mid_turn(&self, init: &Value) -> bool {
        match self.kind {
            AgentKind::Agy => true,
            AgentKind::ClaudeAgentAcp | AgentKind::Pi | AgentKind::Generic => init
                .pointer("/_meta/steering/supported")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }

    /// Derive `/node/v1` [`AgentCapabilities`] from `initialize` response and known patch behavior.
    pub fn to_capabilities(&self, init: &Value, headless: bool) -> AgentCapabilities {
        let caps = SessionCaps::from_initialize(init);
        // agy 1.5.25 rejects `session/compact` (-32601) and `/compact` does not reduce context usage
        // (S0 P2 finding), so agy reports `compact = false` to trigger §4.7 new-session rollover.
        let compact = match self.kind {
            AgentKind::Agy => false,
            AgentKind::ClaudeAgentAcp | AgentKind::Pi | AgentKind::Generic => init
                .pointer("/agentCapabilities/sessionCapabilities/compact")
                .is_some(),
        };
        let permission_request = !matches!(self.kind, AgentKind::Pi);
        let ask = init
            .pointer("/_meta/ask/supported")
            .and_then(Value::as_bool)
            .unwrap_or(matches!(self.kind, AgentKind::ClaudeAgentAcp));
        AgentCapabilities {
            interject: self.steers_mid_turn(init),
            resume: caps.resume || caps.load,
            compact,
            permission_request,
            ask,
            headless,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_patch_uses_d21_flags_and_antigravity_meta_persona() {
        let p = AgentPatch::agy("/usr/local/bin/agy", false);
        assert_eq!(p.kind, AgentKind::Agy);
        assert!(p.args.contains(&"acp".to_string()));
        assert!(p.args.contains(&"--stdio".to_string()));
        assert!(
            p.args
                .contains(&"--dangerously-skip-permissions".to_string())
        );
        assert!(
            p.args
                .contains(&"--include-default-customizations=false".to_string())
        );
        assert_eq!(
            p.widest_mode(),
            WidestMode::ConfigOption {
                config_id: "mode".into(),
                value: "auto".into()
            }
        );

        let (sp, meta) = p.persona("be concise");
        assert!(sp.is_none());
        let meta = meta.expect("agy uses _meta");
        assert_eq!(
            meta.get("antigravity"),
            Some(&json!({ "systemPrompt": { "append": "be concise" } }))
        );

        let oneshot = p.for_one_shot();
        assert!(
            !oneshot
                .args
                .contains(&"--dangerously-skip-permissions".to_string())
        );
    }

    #[test]
    fn claude_node_24_pin_rejects_node_25() {
        assert_eq!(validate_claude_node_version("v24.11.0\n"), Ok(24));
        assert_eq!(validate_claude_node_version("24.0.1"), Ok(24));
        assert!(matches!(
            validate_claude_node_version("v25.8.1"),
            Err(NodeVersionError::UnsupportedMajor {
                found_major: 25,
                ..
            })
        ));
        assert!(matches!(
            validate_claude_node_version("v22.14.0"),
            Err(NodeVersionError::UnsupportedMajor {
                found_major: 22,
                ..
            })
        ));
        assert!(matches!(
            validate_claude_node_version("not-a-version"),
            Err(NodeVersionError::Unparseable { .. })
        ));
    }

    #[test]
    fn agy_reports_compact_false_and_interject_true() {
        let p = AgentPatch::agy("agy", false);
        let init = json!({
            "agentCapabilities": {
                "loadSession": true,
                "sessionCapabilities": { "resume": {}, "compact": {} }
            }
        });
        let caps = p.to_capabilities(&init, true);
        assert!(caps.interject);
        assert!(caps.resume);
        assert!(!caps.compact, "agy does not support real compaction");
        assert!(caps.headless);
    }
}
