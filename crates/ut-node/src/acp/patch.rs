//! Per-agent differences on top of the one generic adapter (12 §2.2, D21).
//!
//! Everything here is derived from P2 measurements (`docs/tech/log.md`, v0.30 P2 row), official CLI
//! `--help`/docs, and D21:
//! - `agy`: unmodified official `agy acp --stdio --dangerously-skip-permissions`, session `mode=auto`,
//!   persona via `_meta.antigravity.systemPrompt.append`. Never extracts credentials or patches the binary.
//!   Does NOT support enforced tool-disabled one-shot or read-only mode (`agy acp` has no `--no-tools`/
//!   `--no-mcp`/`--settings` flag or read-only mode; `default`/`plan` still run `read_file` without
//!   prompting and custom `--agent` still exposes global MCP servers).
//! - `claude-agent-acp`: Node >= 24 (Node 24 LTS recommended; Node 25+ allowed with warning),
//!   `bypassPermissions` for widest mode, enforced one-shot (`_meta.claudeCode.options.tools = []` +
//!   `strictMcpConfig = true` + `default` mode), enforced read-only (`tools = ["Read","Glob","Grep"]` +
//!   `disallowedTools` + `strictMcpConfig = true` + `plan` mode), persona via ACP `systemPrompt`.
//! - `pi` / `pi-acp`: `pi-acp` hardcodes `pi --mode rpc --no-themes` with no `--no-tools`/`--tools`
//!   forwarding and no permission gate for built-in tools; refused for one-shot and read-only roles.

use std::path::{Path, PathBuf};

use agent_client_protocol::v1::schema::{ContentBlock, Meta, SystemPrompt, TextContent};
use serde_json::{Value, json};
use ut_protocol::api::types::AgentCapabilities;

use super::{AcpError, AgentCommand};

/// Minimum supported Node.js major version for `claude-agent-acp` (24 LTS recommended; >= 24 allowed).
pub const REQUIRED_CLAUDE_NODE_MAJOR: u32 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    /// Official `agy acp --stdio`, unmodified (12 §2.2, D13, D21).
    Agy,
    /// `@agentclientprotocol/claude-agent-acp` on Node >= 24 (Node 24 LTS recommended).
    ClaudeAgentAcp,
    /// `pi` / `pi-acp` ACP adapter.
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

/// Tool restriction policy enforced at session creation (`session/new` / `session/resume`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ToolPolicy {
    /// Normal widest-mode coding session (D21).
    #[default]
    Full,
    /// Enforced read-only (`review` / `patrol`): read/search tools only, zero mutations, no user global MCP.
    ReadOnly,
    /// Enforced tool-disabled (`oneshot` light roles): zero native tools, zero user global MCP.
    NoTools,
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

/// Error when a Node runtime fails the `claude-agent-acp` minimum version check.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NodeVersionError {
    #[error("could not execute node binary `{binary}`: {message}")]
    ExecFailed { binary: PathBuf, message: String },
    #[error("could not parse node version output: {raw:?}")]
    Unparseable { raw: String },
    #[error(
        "claude-agent-acp requires Node >= {REQUIRED_CLAUDE_NODE_MAJOR} (found v{found_major}, raw {raw:?}; Node {REQUIRED_CLAUDE_NODE_MAJOR} LTS recommended)"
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

/// Verify that `version_output` is Node >= 24 for `claude-agent-acp`.
/// Node 24 LTS is recommended; Node 25+ is allowed with a warning (P2 passed 25/25 on Node 25.8.1).
pub fn validate_claude_node_version(version_output: &str) -> Result<u32, NodeVersionError> {
    let major = parse_node_major(version_output).ok_or_else(|| NodeVersionError::Unparseable {
        raw: version_output.trim().to_string(),
    })?;
    if major < REQUIRED_CLAUDE_NODE_MAJOR {
        return Err(NodeVersionError::UnsupportedMajor {
            found_major: major,
            raw: version_output.trim().to_string(),
        });
    }
    if major != REQUIRED_CLAUDE_NODE_MAJOR {
        tracing::warn!(
            found_major = major,
            recommended_major = REQUIRED_CLAUDE_NODE_MAJOR,
            raw = %version_output.trim(),
            "claude-agent-acp running on non-LTS Node; Node 24 LTS is recommended"
        );
    }
    Ok(major)
}

/// Execute `node --version` and verify it satisfies Node >= 24 (warning if non-24).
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
    pub tool_policy: ToolPolicy,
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
            tool_policy: ToolPolicy::Full,
        }
    }

    /// `claude-agent-acp` run by an explicit Node >= 24 binary (Node 24 LTS recommended, 12 §4.5).
    pub fn claude_agent_acp(node: impl Into<PathBuf>, entry: &Path) -> Self {
        Self {
            kind: AgentKind::ClaudeAgentAcp,
            program: node.into(),
            args: vec![entry.display().to_string()],
            // Its own login lives under the user's Claude config; let a non-default one through.
            extra_env_keys: vec!["CLAUDE_CONFIG_DIR".into()],
            set_env: vec![],
            tool_policy: ToolPolicy::Full,
        }
    }

    /// `pi-acp` adapter (no tool-disabling / read-only enforcement over ACP).
    pub fn pi_acp(program: impl Into<PathBuf>, args: Vec<String>) -> Self {
        Self {
            kind: AgentKind::Pi,
            program: program.into(),
            args,
            extra_env_keys: vec![],
            set_env: vec![],
            tool_policy: ToolPolicy::Full,
        }
    }

    pub fn generic(program: impl Into<PathBuf>, args: Vec<String>) -> Self {
        Self {
            kind: AgentKind::Generic,
            program: program.into(),
            args,
            extra_env_keys: vec![],
            set_env: vec![],
            tool_policy: ToolPolicy::Full,
        }
    }

    /// Clone this patch configured for a one-shot light role with native tools disabled (12 §2.3, §3.1).
    ///
    /// Only agents that genuinely disable all native tools and user-global MCP servers via official
    /// parameters/session options are accepted; others are explicitly refused rather than relying on
    /// prompt instructions alone.
    pub fn for_one_shot(&self) -> Result<Self, AcpError> {
        match self.kind {
            AgentKind::ClaudeAgentAcp => {
                let mut cloned = self.clone();
                cloned.tool_policy = ToolPolicy::NoTools;
                Ok(cloned)
            }
            AgentKind::Agy => Err(AcpError::new(
                None,
                "agy acp cannot run tool-disabled one-shot roles: agy acp exposes no --no-tools/--no-mcp/--settings flag or ACP tool-disable option (default/plan modes still run read_file without prompting, and custom --agent still loads user-global MCP servers); use claude-agent-acp",
                None,
            )),
            AgentKind::Pi => Err(AcpError::new(
                None,
                "pi-acp cannot run tool-disabled one-shot roles: pi-acp hardcodes 'pi --mode rpc --no-themes' without --no-tools and does not gate built-in tools via session/request_permission; use claude-agent-acp",
                None,
            )),
            AgentKind::Generic => Err(AcpError::new(
                None,
                "generic ACP agent cannot guarantee native tools are disabled for one-shot roles; use claude-agent-acp",
                None,
            )),
        }
    }

    /// Clone this patch configured for an enforced read-only role (`review` / `patrol`).
    ///
    /// Agents without genuine write/shell-blocking enforcement are refused with a clear explanation.
    pub fn for_read_only(&self) -> Result<Self, AcpError> {
        match self.kind {
            AgentKind::ClaudeAgentAcp => {
                let mut cloned = self.clone();
                cloned.tool_policy = ToolPolicy::ReadOnly;
                Ok(cloned)
            }
            AgentKind::Agy => Err(AcpError::new(
                None,
                "agy acp cannot run enforced read-only roles (review/patrol): agy acp has no read-only CLI flag or ACP session mode (default allows sandboxed commands without prompting, plan writes artifacts, and user-global MCP servers remain exposed); use claude-agent-acp",
                None,
            )),
            AgentKind::Pi => Err(AcpError::new(
                None,
                "pi-acp cannot run enforced read-only roles (review/patrol): pi-acp hardcodes 'pi --mode rpc --no-themes' without --tools read,grep,find,ls and exposes only thinking-level modes; use claude-agent-acp",
                None,
            )),
            AgentKind::Generic => Err(AcpError::new(
                None,
                "generic ACP agent cannot guarantee read-only enforcement; use claude-agent-acp",
                None,
            )),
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

    /// Agent-specific `_meta` options enforcing [`ToolPolicy`] at `session/new` / `session/resume`.
    pub fn session_meta(&self) -> Option<Meta> {
        if self.kind != AgentKind::ClaudeAgentAcp {
            return None;
        }
        let options = match self.tool_policy {
            ToolPolicy::Full => return None,
            ToolPolicy::NoTools => json!({
                "tools": [],
                "strictMcpConfig": true
            }),
            ToolPolicy::ReadOnly => json!({
                "tools": ["Read", "Glob", "Grep"],
                "disallowedTools": [
                    "Write", "Edit", "NotebookEdit", "Bash",
                    "WebFetch", "WebSearch", "Agent", "Task"
                ],
                "strictMcpConfig": true
            }),
        };
        let mut meta = Meta::new();
        meta.insert("claudeCode".into(), json!({ "options": options }));
        Some(meta)
    }

    /// Combine optional persona and [`ToolPolicy`] `_meta` for `session/new` / `session/resume`.
    pub fn merge_session_meta(
        &self,
        persona: Option<&str>,
    ) -> (Option<SystemPrompt>, Option<Meta>) {
        let (sp, persona_meta) = match persona {
            Some(text) => self.persona(text),
            None => (None, None),
        };
        let policy_meta = self.session_meta();
        let merged = match (persona_meta, policy_meta) {
            (None, None) => None,
            (Some(m), None) | (None, Some(m)) => Some(m),
            (Some(mut a), Some(b)) => {
                for (k, v) in b {
                    a.insert(k, v);
                }
                Some(a)
            }
        };
        (sp, merged)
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

    /// Permission mode applied on top of `ToolPolicy::NoTools` for one-shot light roles.
    pub fn one_shot_mode(&self) -> WidestMode {
        match self.kind {
            AgentKind::ClaudeAgentAcp => WidestMode::Mode("default".into()),
            AgentKind::Agy | AgentKind::Pi | AgentKind::Generic => WidestMode::None,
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
    fn agy_patch_uses_d21_flags_and_refuses_oneshot_and_readonly() {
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

        assert!(p.for_one_shot().is_err());
        assert!(p.for_read_only().is_err());
        assert!(AgentPatch::pi_acp("pi-acp", vec![]).for_one_shot().is_err());
        assert!(
            AgentPatch::pi_acp("pi-acp", vec![])
                .for_read_only()
                .is_err()
        );
    }

    #[test]
    fn claude_patch_enforces_oneshot_and_readonly_via_claude_code_options() {
        let p = AgentPatch::claude_agent_acp("node", Path::new("claude-agent-acp.js"));
        let os = p.for_one_shot().expect("claude supports oneshot");
        assert_eq!(os.tool_policy, ToolPolicy::NoTools);
        assert_eq!(os.one_shot_mode(), WidestMode::Mode("default".into()));
        let (_, meta) = os.merge_session_meta(Some("classify"));
        let opts = &meta.expect("meta")["claudeCode"]["options"];
        assert_eq!(opts["tools"], json!([]));
        assert_eq!(opts["strictMcpConfig"], json!(true));

        let ro = p.for_read_only().expect("claude supports readonly");
        assert_eq!(ro.tool_policy, ToolPolicy::ReadOnly);
        assert_eq!(ro.read_only_mode(), WidestMode::Mode("plan".into()));
        let (_, ro_meta) = ro.merge_session_meta(None);
        let ro_opts = &ro_meta.expect("meta")["claudeCode"]["options"];
        assert_eq!(ro_opts["tools"], json!(["Read", "Glob", "Grep"]));
        assert_eq!(ro_opts["strictMcpConfig"], json!(true));
    }

    #[test]
    fn claude_node_version_allows_24_and_newer_rejects_older() {
        assert_eq!(validate_claude_node_version("v24.11.0\n"), Ok(24));
        assert_eq!(validate_claude_node_version("24.0.1"), Ok(24));
        assert_eq!(validate_claude_node_version("v25.8.1"), Ok(25));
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
