//! `claude-agent-acp`'s own provider login (endpoint, token, model defaults), handed to that adapter's
//! process only.
//!
//! Why: on some machines the owner's Claude Code reaches its API only through the `env` block of
//! `~/.claude/settings.json` (`ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`, …). D22 light roles run the
//! adapter with `settingSources: []`, so it never reads that block and calls the default endpoint,
//! which fails ("Authentication required", or a 60 s `session/new` timeout behind a firewall). Live
//! 12-10: triage never ran for that reason.
//!
//! What goes through: only provider and model keys ([`is_provider_key`]); hooks, permissions, plugins
//! and every other setting stay out, so `settingSources: []` and `tools: []` keep their meaning. Source:
//! a node-local env file (`--claude-env-file`, must be 0600) or else the user's Claude settings `env`
//! (`$CLAUDE_CONFIG_DIR/settings.json`, default `~/.claude/settings.json`). Read at each adapter spawn,
//! so a rotated token needs no node restart.
//!
//! This is the agent's own login, like agy's, not a UT secret, but it is handled like one: the values
//! are never logged or printed ([`ProviderEnv`]'s `Debug` lists key names only), never put in events,
//! prompts or hub-bound frames, and never given to agy, pi or any other agent (only
//! [`super::patch::AgentPatch::claude_agent_acp`] carries a source). Secret-looking values are also
//! registered with the process-wide redactor, so an adapter that echoes one gets it masked.

use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

/// Keys taken from the source. Provider and model selection only.
pub fn is_provider_key(key: &str) -> bool {
    const EXACT: &[&str] = &[
        // Third-party providers (Claude Code docs: Bedrock / Vertex / Foundry).
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
        "CLAUDE_CODE_SKIP_BEDROCK_AUTH",
        "CLAUDE_CODE_SKIP_VERTEX_AUTH",
        "CLAUDE_CODE_SKIP_FOUNDRY_AUTH",
        "CLOUD_ML_REGION",
        "AWS_REGION",
    ];
    let valid_name = !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    valid_name && (key.starts_with("ANTHROPIC_") || EXACT.contains(&key))
}

/// Values of these keys are credentials: registered with the redactor.
fn is_secret_key(key: &str) -> bool {
    ["TOKEN", "KEY", "SECRET", "HEADERS", "PASSWORD"]
        .iter()
        .any(|w| key.contains(w))
}

/// Where the adapter's provider env comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderEnvSource {
    /// The `env` block of a Claude settings JSON file. A missing file is "nothing to add".
    ClaudeSettings(PathBuf),
    /// A node-local `KEY=VALUE` file, mode 0600 (refused otherwise). A missing file is an error.
    EnvFile(PathBuf),
}

impl ProviderEnvSource {
    /// `$CLAUDE_CONFIG_DIR/settings.json`, else `$HOME/.claude/settings.json` (the real home of the
    /// node process, not `--home`, which is the node's own directory).
    pub fn default_claude_settings() -> Option<Self> {
        if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
            return Some(Self::ClaudeSettings(
                PathBuf::from(dir).join("settings.json"),
            ));
        }
        std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| Self::ClaudeSettings(PathBuf::from(h).join(".claude/settings.json")))
    }

    pub fn path(&self) -> &Path {
        match self {
            Self::ClaudeSettings(p) | Self::EnvFile(p) => p,
        }
    }

    /// Read the provider keys. Error messages name the file and line, never a value.
    pub fn load(&self) -> Result<ProviderEnv, ProviderEnvError> {
        let vars = match self {
            Self::ClaudeSettings(path) => load_settings(path)?,
            Self::EnvFile(path) => load_env_file(path)?,
        };
        let env = ProviderEnv { vars };
        for (k, v) in &env.vars {
            if is_secret_key(k) {
                crate::redact::register_global_secret(v.as_str());
            }
        }
        Ok(env)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderEnvError {
    #[error("read {path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
    #[error("{path}: not valid JSON settings (line {line}, column {column})")]
    Json {
        path: String,
        line: usize,
        column: usize,
    },
    #[error("{path}: must not be readable by group or others (chmod 600)")]
    Permissions { path: String },
    #[error("{path}: line {line} is not KEY=VALUE")]
    Syntax { path: String, line: usize },
}

/// Provider env for one adapter spawn. `Debug` shows key names only.
#[derive(Clone, Default)]
pub struct ProviderEnv {
    vars: Vec<(String, Zeroizing<String>)>,
}

impl std::fmt::Debug for ProviderEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderEnv")
            .field("keys", &self.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl ProviderEnv {
    pub fn is_empty(&self) -> bool {
        self.vars.is_empty()
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.vars.iter().map(|(k, _)| k.as_str())
    }

    /// Only for setting the child's environment.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.vars.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    fn push(vars: &mut Vec<(String, Zeroizing<String>)>, key: &str, value: String) {
        if !is_provider_key(key) {
            return;
        }
        vars.retain(|(k, _)| k != key);
        vars.push((key.to_owned(), Zeroizing::new(value)));
    }
}

fn io_err(path: &Path, source: std::io::Error) -> ProviderEnvError {
    ProviderEnvError::Io {
        path: path.display().to_string(),
        source,
    }
}

fn load_settings(path: &Path) -> Result<Vec<(String, Zeroizing<String>)>, ProviderEnvError> {
    let raw = match std::fs::read(path) {
        Ok(b) => Zeroizing::new(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io_err(path, e)),
    };
    // serde_json's error text carries only a position, never the offending input.
    let doc: serde_json::Value =
        serde_json::from_slice(&raw).map_err(|e| ProviderEnvError::Json {
            path: path.display().to_string(),
            line: e.line(),
            column: e.column(),
        })?;
    let mut vars = Vec::new();
    if let Some(env) = doc.get("env").and_then(|e| e.as_object()) {
        for (k, v) in env {
            // Claude Code takes env values as strings; numbers/bools are written unquoted sometimes.
            let value = match v {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::Bool(b) => b.to_string(),
                _ => continue,
            };
            ProviderEnv::push(&mut vars, k, value);
        }
    }
    Ok(vars)
}

fn load_env_file(path: &Path) -> Result<Vec<(String, Zeroizing<String>)>, ProviderEnvError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(path).map_err(|e| io_err(path, e))?;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(ProviderEnvError::Permissions {
                path: path.display().to_string(),
            });
        }
    }
    let raw = Zeroizing::new(std::fs::read_to_string(path).map_err(|e| io_err(path, e))?);
    let mut vars = Vec::new();
    for (i, line) in raw.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            return Err(ProviderEnvError::Syntax {
                path: path.display().to_string(),
                line: i + 1,
            });
        };
        let k = k.trim();
        let v = v.trim();
        let v = v
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(v);
        ProviderEnv::push(&mut vars, k, v.to_owned());
    }
    Ok(vars)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    // Fictional values only.
    const SETTINGS: &str = r#"{
        "env": {
            "ANTHROPIC_BASE_URL": "https://llm.example.invalid/v1",
            "ANTHROPIC_AUTH_TOKEN": "fake-provider-token-0001",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL": "example-small",
            "CLAUDE_CODE_MAX_OUTPUT_TOKENS": 4096,
            "ENABLE_TOOL_SEARCH": "true",
            "HTTPS_PROXY": "http://proxy.example.invalid:1",
            "lower_case": "x"
        },
        "hooks": { "PreToolUse": [] },
        "permissions": { "allow": ["Bash(*)"] }
    }"#;

    #[test]
    fn settings_env_keeps_only_provider_keys() {
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("settings.json");
        std::fs::write(&p, SETTINGS).unwrap();
        let env = ProviderEnvSource::ClaudeSettings(p).load().unwrap();
        let mut keys: Vec<&str> = env.keys().collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "ANTHROPIC_AUTH_TOKEN",
                "ANTHROPIC_BASE_URL",
                "ANTHROPIC_DEFAULT_HAIKU_MODEL"
            ]
        );
        let token = env
            .iter()
            .find(|(k, _)| *k == "ANTHROPIC_AUTH_TOKEN")
            .map(|(_, v)| v);
        assert_eq!(token, Some("fake-provider-token-0001"));
    }

    #[test]
    fn debug_and_errors_never_show_values() {
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("settings.json");
        std::fs::write(&p, SETTINGS).unwrap();
        let env = ProviderEnvSource::ClaudeSettings(p.clone()).load().unwrap();
        let dbg = format!("{env:?}");
        assert!(dbg.contains("ANTHROPIC_AUTH_TOKEN"));
        assert!(!dbg.contains("fake-provider-token-0001"));
        assert!(!dbg.contains("llm.example.invalid"));

        std::fs::write(
            &p,
            "{\"env\": {\"ANTHROPIC_AUTH_TOKEN\": \"fake-provider-token-0001\" ",
        )
        .unwrap();
        let err = ProviderEnvSource::ClaudeSettings(p)
            .load()
            .unwrap_err()
            .to_string();
        assert!(!err.contains("fake-provider-token-0001"), "{err}");
    }

    #[test]
    fn secret_values_are_registered_with_the_redactor() {
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("settings.json");
        std::fs::write(
            &p,
            r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"fake-provider-token-redact-me","ANTHROPIC_BASE_URL":"https://llm.example.invalid"}}"#,
        )
        .unwrap();
        ProviderEnvSource::ClaudeSettings(p).load().unwrap();
        let out = crate::redact::Redactor::new()
            .redact("401: bad token fake-provider-token-redact-me at https://llm.example.invalid");
        assert!(!out.contains("fake-provider-token-redact-me"), "{out}");
        // Not a credential: stays readable in error messages.
        assert!(out.contains("https://llm.example.invalid"), "{out}");
    }

    #[test]
    fn missing_settings_is_empty_missing_env_file_is_an_error() {
        let dir = TempDir::new().unwrap();
        let env = ProviderEnvSource::ClaudeSettings(dir.path().join("nope.json"))
            .load()
            .unwrap();
        assert!(env.is_empty());
        assert!(
            ProviderEnvSource::EnvFile(dir.path().join("nope.env"))
                .load()
                .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn env_file_must_be_0600_and_is_filtered() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("claude.env");
        std::fs::write(
            &p,
            "# provider\nexport ANTHROPIC_BASE_URL=\"https://llm.example.invalid\"\nANTHROPIC_AUTH_TOKEN='fake-provider-token-0002'\nPATH=/evil\n\nCLAUDE_CODE_USE_BEDROCK=1\n",
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = ProviderEnvSource::EnvFile(p.clone()).load().unwrap_err();
        assert!(matches!(err, ProviderEnvError::Permissions { .. }));

        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        let env = ProviderEnvSource::EnvFile(p.clone()).load().unwrap();
        let got: Vec<(&str, &str)> = env.iter().collect();
        assert_eq!(
            got,
            [
                ("ANTHROPIC_BASE_URL", "https://llm.example.invalid"),
                ("ANTHROPIC_AUTH_TOKEN", "fake-provider-token-0002"),
                ("CLAUDE_CODE_USE_BEDROCK", "1"),
            ]
        );

        std::fs::write(&p, "ANTHROPIC_AUTH_TOKEN fake-provider-token-0002\n").unwrap();
        let err = ProviderEnvSource::EnvFile(p)
            .load()
            .unwrap_err()
            .to_string();
        assert!(err.contains("line 1"), "{err}");
        assert!(!err.contains("fake-provider-token-0002"), "{err}");
    }

    #[test]
    fn provider_key_filter() {
        assert!(is_provider_key("ANTHROPIC_API_KEY"));
        assert!(is_provider_key("ANTHROPIC_MODEL"));
        assert!(is_provider_key("CLAUDE_CODE_USE_VERTEX"));
        for k in [
            "PATH",
            "HOME",
            "NODE_OPTIONS",
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
            "anthropic_base_url",
            "ANTHROPIC_X=Y",
        ] {
            assert!(!is_provider_key(k), "{k}");
        }
    }
}
