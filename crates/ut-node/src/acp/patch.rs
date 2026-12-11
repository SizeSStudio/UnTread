//! Per-agent differences on top of the one generic adapter (12 §2.2, D21, D22, D23).
//!
//! Everything here is derived from P2 measurements (`docs/tech/log.md`, v0.30 P2 row), official CLI
//! `--help`/docs, and owner decisions D21–D23:
//! - `agy`: unmodified official `agy acp --stdio --dangerously-skip-permissions`, session `mode=auto`,
//!   persona via `_meta.antigravity.systemPrompt.append`. Never extracts credentials or patches the binary.
//!   Cannot disable native tools over ACP: per D22, one-shot runs with native tools and reports
//!   `native_tools_unrestricted = true`; per D23, read-only/review roles run in normal mode with
//!   before/after workspace diff auditing.
//! - `claude-agent-acp`: Node >= 24 (Node 24 LTS recommended; Node 25+ allowed with warning),
//!   `bypassPermissions` for widest mode, enforced one-shot (`_meta.claudeCode.options.tools = []` +
//!   `strictMcpConfig = true` + `settingSources = []` + `default` mode), enforced read-only
//!   (`tools = ["Read","Glob","Grep"]` + `disallowedTools` + `strictMcpConfig = true` +
//!   `settingSources = ["user"]` + `plan` mode), persona via ACP `systemPrompt`.
//! - `pi` / `pi-acp`: cannot disable native tools over ACP; follows D22/D23 (unrestricted flag /
//!   before-after audit) rather than refusing.

use std::path::{Path, PathBuf};

use agent_client_protocol::v1::schema::{ContentBlock, Meta, SystemPrompt, TextContent};
use serde_json::{Value, json};
use ut_protocol::api::types::AgentCapabilities;

use super::AgentCommand;
use super::provider_env::{ProviderEnv, ProviderEnvSource};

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
    /// Enforced read-only (`claude-agent-acp`): read/search tools only, no project/local settings, `plan` mode.
    ReadOnly,
    /// D23 prompt-enforced read-only (`agy` / `pi` / `generic`): normal mode + before/after workspace audit.
    ReadOnlyAudit,
    /// Enforced tool-disabled (`claude-agent-acp` one-shot): `tools: []`, `strictMcpConfig: true`, `settingSources: []`.
    NoTools,
    /// D22 unrestricted one-shot (`agy` / `pi` / `generic`): runs with native tools enabled, disclosed via flag & audit log.
    OneShotUnrestricted,
}

/// Prepared one-shot patch with D22 disclosure on whether native tools remain active.
#[derive(Debug, Clone)]
pub struct OneShotPatch {
    pub patch: AgentPatch,
    /// `true` when the agent cannot disable native tools (`agy`, `pi`, `generic`).
    pub native_tools_unrestricted: bool,
}

/// Prepared read-only patch with D23 disclosure on whether tool restriction is enforced or audited.
#[derive(Debug, Clone)]
pub struct ReadOnlyPatch {
    pub patch: AgentPatch,
    /// `true` when the agent enforces read-only tools (`claude-agent-acp`);
    /// `false` when the agent runs in normal mode with before/after workspace diff auditing (`agy`, `pi`, `generic`).
    pub enforced: bool,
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
    /// The agent's own provider login, read at each spawn (`claude-agent-acp` only; see
    /// [`super::provider_env`]). `None` for every other agent.
    pub provider_env: Option<ProviderEnvSource>,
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
            provider_env: None,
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
            provider_env: None,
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
            provider_env: None,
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
            provider_env: None,
        }
    }

    /// Clone this patch configured for a one-shot light role (12 §2.3, §3.1, D22).
    ///
    /// - `claude-agent-acp`: genuinely disables all native tools, MCP, and `settingSources` (`[]`),
    ///   returning `native_tools_unrestricted = false`.
    /// - `agy` / `pi` / `generic`: runs with native tools active (not refused per D22) and returns
    ///   `native_tools_unrestricted = true` so the caller logs an audit record and reports the flag.
    pub fn for_one_shot(&self) -> OneShotPatch {
        let mut cloned = self.clone();
        match self.kind {
            AgentKind::ClaudeAgentAcp => {
                cloned.tool_policy = ToolPolicy::NoTools;
                OneShotPatch {
                    patch: cloned,
                    native_tools_unrestricted: false,
                }
            }
            AgentKind::Agy | AgentKind::Pi | AgentKind::Generic => {
                cloned.tool_policy = ToolPolicy::OneShotUnrestricted;
                OneShotPatch {
                    patch: cloned,
                    native_tools_unrestricted: true,
                }
            }
        }
    }

    /// Clone this patch configured for a read-only role (`review` / `patrol`, D23).
    ///
    /// - `claude-agent-acp`: enforced read-only (`tools: ["Read","Glob","Grep"]`, `disallowedTools`,
    ///   `strictMcpConfig: true`, `settingSources: ["user"]`, `plan` mode), `enforced = true`.
    /// - `agy` / `pi` / `generic`: normal mode + before/after workspace diff audit (`enforced = false`).
    pub fn for_read_only(&self) -> ReadOnlyPatch {
        let mut cloned = self.clone();
        match self.kind {
            AgentKind::ClaudeAgentAcp => {
                cloned.tool_policy = ToolPolicy::ReadOnly;
                ReadOnlyPatch {
                    patch: cloned,
                    enforced: true,
                }
            }
            AgentKind::Agy | AgentKind::Pi | AgentKind::Generic => {
                cloned.tool_policy = ToolPolicy::ReadOnlyAudit;
                ReadOnlyPatch {
                    patch: cloned,
                    enforced: false,
                }
            }
        }
    }

    /// Give `claude-agent-acp` its provider login from `source` (no-op for other agents: the
    /// login is never handed to agy, pi or a generic agent).
    pub fn with_provider_env(mut self, source: Option<ProviderEnvSource>) -> Self {
        if self.kind == AgentKind::ClaudeAgentAcp {
            self.provider_env = source;
        }
        self
    }

    /// The `HOME` the agent process will get: an explicit `set_env` value, else the node's own.
    pub fn agent_home(&self) -> Option<PathBuf> {
        self.set_env
            .iter()
            .rev()
            .find(|(k, _)| k == "HOME")
            .map(|(_, v)| PathBuf::from(v))
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
    }

    pub fn command(&self, cwd: &Path) -> AgentCommand {
        let provider_env = match (&self.provider_env, self.kind) {
            (Some(src), AgentKind::ClaudeAgentAcp) => match src.load() {
                Ok(env) => env,
                Err(e) => {
                    // Names the file and line only (ProviderEnvError never carries a value).
                    tracing::warn!(error = %e, "claude-agent-acp provider env not loaded; starting without it");
                    ProviderEnv::default()
                }
            },
            _ => ProviderEnv::default(),
        };
        AgentCommand {
            program: self.program.clone(),
            args: self.args.clone(),
            cwd: cwd.to_path_buf(),
            extra_env_keys: self.extra_env_keys.clone(),
            set_env: self.set_env.clone(),
            provider_env,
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
            ToolPolicy::Full | ToolPolicy::ReadOnlyAudit | ToolPolicy::OneShotUnrestricted => {
                return None;
            }
            ToolPolicy::NoTools => json!({
                "tools": [],
                "strictMcpConfig": true,
                "settingSources": []
            }),
            ToolPolicy::ReadOnly => json!({
                "tools": ["Read", "Glob", "Grep"],
                "disallowedTools": [
                    "Write", "Edit", "NotebookEdit", "Bash",
                    "WebFetch", "WebSearch", "Agent", "Task"
                ],
                "strictMcpConfig": true,
                // Strip project/local settings so untrusted repo `.claude/settings.json` hooks cannot execute.
                "settingSources": ["user"]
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

    /// Permission mode applied for one-shot light roles (D22).
    pub fn one_shot_mode(&self) -> WidestMode {
        match self.kind {
            AgentKind::ClaudeAgentAcp => WidestMode::Mode("default".into()),
            AgentKind::Agy | AgentKind::Pi | AgentKind::Generic => self.widest_mode(),
        }
    }

    /// Permission mode for `review` / `patrol` roles (12 §2.1, D23).
    pub fn read_only_mode(&self) -> WidestMode {
        match self.kind {
            AgentKind::ClaudeAgentAcp => WidestMode::Mode("plan".into()),
            AgentKind::Agy | AgentKind::Pi | AgentKind::Generic => self.widest_mode(),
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
    fn agy_patch_uses_d21_flags_and_follows_d22_d23() {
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

        // D22: agy/pi one-shot runs with native tools and sets `native_tools_unrestricted = true`.
        let os = p.for_one_shot();
        assert!(os.native_tools_unrestricted);
        assert_eq!(os.patch.tool_policy, ToolPolicy::OneShotUnrestricted);
        let pi_os = AgentPatch::pi_acp("pi-acp", vec![]).for_one_shot();
        assert!(pi_os.native_tools_unrestricted);
        assert_eq!(pi_os.patch.tool_policy, ToolPolicy::OneShotUnrestricted);

        // D23: agy/pi read-only uses normal mode + before/after workspace diff audit (`enforced = false`).
        let ro = p.for_read_only();
        assert!(!ro.enforced);
        assert_eq!(ro.patch.tool_policy, ToolPolicy::ReadOnlyAudit);
        assert_eq!(ro.patch.read_only_mode(), p.widest_mode());
        let pi_ro = AgentPatch::pi_acp("pi-acp", vec![]).for_read_only();
        assert!(!pi_ro.enforced);
        assert_eq!(pi_ro.patch.tool_policy, ToolPolicy::ReadOnlyAudit);
    }

    #[test]
    fn claude_patch_enforces_oneshot_and_readonly_via_claude_code_options() {
        let p = AgentPatch::claude_agent_acp("node", Path::new("claude-agent-acp.js"));
        let os = p.for_one_shot();
        assert!(!os.native_tools_unrestricted);
        assert_eq!(os.patch.tool_policy, ToolPolicy::NoTools);
        assert_eq!(os.patch.one_shot_mode(), WidestMode::Mode("default".into()));
        let (_, meta) = os.patch.merge_session_meta(Some("classify"));
        let opts = &meta.expect("meta")["claudeCode"]["options"];
        assert_eq!(opts["tools"], json!([]));
        assert_eq!(opts["strictMcpConfig"], json!(true));
        assert_eq!(opts["settingSources"], json!([]));

        let ro = p.for_read_only();
        assert!(ro.enforced);
        assert_eq!(ro.patch.tool_policy, ToolPolicy::ReadOnly);
        assert_eq!(ro.patch.read_only_mode(), WidestMode::Mode("plan".into()));
        let (_, ro_meta) = ro.patch.merge_session_meta(None);
        let ro_opts = &ro_meta.expect("meta")["claudeCode"]["options"];
        assert_eq!(ro_opts["tools"], json!(["Read", "Glob", "Grep"]));
        assert_eq!(ro_opts["strictMcpConfig"], json!(true));
        assert_eq!(ro_opts["settingSources"], json!(["user"]));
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
