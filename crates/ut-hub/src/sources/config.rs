//! `$UT_HOME/sources.yaml`: which external sources the hub polls (mail, git, read-only plugins).
//!
//! The file is optional: missing means every source is off and nothing is logged. It names commands the
//! hub runs, so it is read like `config/*.yaml` (regular file, ours, not writable by group/other). Parse
//! errors are redacted (they can quote a value) and plugin `env` values never reach a log or status line.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::boot::private_file::{Strictness, read_checked};
use crate::feishu::redact::Redactor;

pub const FILE_NAME: &str = "sources.yaml";
const MAX_BYTES: u64 = 256 * 1024;

/// Work items may be attributed to projects and reach `work:*` KB domains; personal items never do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceDomain {
    #[default]
    Work,
    Personal,
}

impl SourceDomain {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Work => "work",
            Self::Personal => "personal",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SourcesConfig {
    pub mail: MailSourcesConfig,
    pub git: GitSourcesConfig,
    pub plugins: Vec<ExternalPluginConfig>,
    pub event_sink: Option<EventSinkConfig>,
}

/// Optional "Single Capture, Dual Consumers" sink configured under `event_sink:` in `sources.yaml`.
/// Missing (`None`) keeps the exact legacy behavior.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EventSinkConfig {
    /// Append one structured JSON line per newly added or substantively updated source record.
    pub ndjson_path: Option<PathBuf>,
    /// Optional local 0-token router command receiving the emitted NDJSON batch on stdin.
    pub hook_cmd: Option<String>,
    /// Arguments passed to `hook_cmd` (executed directly without a shell).
    pub hook_args: Vec<String>,
    /// Timeout for each `hook_cmd` invocation in seconds (default 15, clamped 1..=300).
    pub hook_timeout_secs: u64,
}

impl Default for EventSinkConfig {
    fn default() -> Self {
        Self {
            ndjson_path: None,
            hook_cmd: None,
            hook_args: Vec::new(),
            hook_timeout_secs: default_hook_timeout(),
        }
    }
}

impl EventSinkConfig {
    pub fn normalized_hook_cmd(&self) -> Option<&str> {
        non_empty(self.hook_cmd.as_deref())
    }

    pub fn hook_timeout(&self) -> Duration {
        Duration::from_secs(self.hook_timeout_secs.clamp(1, 300))
    }

    pub fn is_active(&self) -> bool {
        self.ndjson_path
            .as_deref()
            .is_some_and(|p| !p.as_os_str().is_empty())
            || self.normalized_hook_cmd().is_some()
    }
}

fn default_hook_timeout() -> u64 {
    15
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MailSourcesConfig {
    pub enabled: bool,
    pub interval_secs: u64,
    pub accounts: Vec<MailAccountConfig>,
}

impl Default for MailSourcesConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_secs: 300,
            accounts: Vec::new(),
        }
    }
}

/// How an account is read. Only `lark_cli` is implemented; `imap` and `gmail` parse so a config written
/// for them today keeps loading, and report "not implemented" as their status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailAccountKind {
    #[default]
    LarkCli,
    Imap,
    Gmail,
}

impl MailAccountKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LarkCli => "lark_cli",
            Self::Imap => "imap",
            Self::Gmail => "gmail",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailAccountConfig {
    pub id: String,
    #[serde(default)]
    pub kind: MailAccountKind,
    #[serde(default)]
    pub domain: SourceDomain,
    #[serde(default)]
    pub mailbox: Option<String>,
    #[serde(default)]
    pub max_fetch: Option<u32>,
    /// Case-insensitive substrings of the sender; matching mail is never fetched.
    #[serde(default)]
    pub exclude_senders: Vec<String>,
    /// `lark-cli` binary (default `lark-cli` on `PATH`).
    #[serde(default)]
    pub lark_cli_bin: Option<String>,
    /// `HOME` the CLI keeps its login in (default: the hub's `hub.yaml` `lark_cli.home`, else `$UT_HOME/lark`).
    #[serde(default)]
    pub lark_cli_home: Option<String>,
}

impl MailAccountConfig {
    pub fn mailbox(&self) -> &str {
        self.mailbox
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or("me")
    }

    pub fn max_fetch(&self) -> u32 {
        self.max_fetch.unwrap_or(30).clamp(1, 200)
    }

    pub fn bin(&self) -> &str {
        self.lark_cli_bin
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .unwrap_or("lark-cli")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitlabRepoConfig {
    /// Self-hosted instance host name; empty = the CLI's default host.
    #[serde(default)]
    pub host: Option<String>,
    /// `group/name`.
    pub project: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GitSourcesConfig {
    pub enabled: bool,
    pub interval_secs: u64,
    /// `git log` of every active project's local repos.
    pub scan_local_projects: bool,
    pub lookback_days: u32,
    pub timeout_secs: u64,
    /// Extra `owner/name` repos besides the ones project files list.
    pub github_repos: Vec<String>,
    pub gitlab_repos: Vec<GitlabRepoConfig>,
    pub gh_bin: Option<String>,
    pub glab_bin: Option<String>,
}

impl Default for GitSourcesConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_secs: 600,
            scan_local_projects: true,
            lookback_days: 7,
            timeout_secs: 15,
            github_repos: Vec::new(),
            gitlab_repos: Vec::new(),
            gh_bin: None,
            glab_bin: None,
        }
    }
}

impl GitSourcesConfig {
    pub fn gh(&self) -> &str {
        non_empty(self.gh_bin.as_deref()).unwrap_or("gh")
    }
    pub fn glab(&self) -> &str {
        non_empty(self.glab_bin.as_deref()).unwrap_or("glab")
    }
}

/// A read-only source: a command that prints one JSON object per line (line format: [`super::plugin`]).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalPluginConfig {
    pub id: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// `[program, args...]`, run without a shell.
    pub command: Vec<String>,
    #[serde(default)]
    pub domain: SourceDomain,
    #[serde(default = "default_plugin_interval")]
    pub interval_secs: u64,
    #[serde(default = "default_plugin_timeout")]
    pub timeout_secs: u64,
    /// Extra environment for the command. Values are never logged or shown.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

// Hand-written so a `{:?}` anywhere can never print an env value.
impl std::fmt::Debug for ExternalPluginConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalPluginConfig")
            .field("id", &self.id)
            .field("enabled", &self.enabled)
            .field("command", &self.command.first())
            .field("domain", &self.domain)
            .field("interval_secs", &self.interval_secs)
            .field("timeout_secs", &self.timeout_secs)
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .finish()
    }
}

fn yes() -> bool {
    true
}
fn default_plugin_interval() -> u64 {
    1800
}
fn default_plugin_timeout() -> u64 {
    45
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

#[derive(Debug, thiserror::Error)]
pub enum SourcesConfigError {
    #[error("{path}: {msg}")]
    Read { path: PathBuf, msg: String },
    #[error("{path}: {msg}")]
    Parse { path: PathBuf, msg: String },
}

/// Ids end up in KB artifact ids and `kv` keys: keep them short and plain.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl SourcesConfig {
    pub fn path(home: &Path) -> PathBuf {
        home.join(FILE_NAME)
    }

    /// `Ok(None)` when `sources.yaml` does not exist (or is empty): every source off, nothing logged.
    pub fn load(home: &Path) -> Result<Option<Self>, SourcesConfigError> {
        let path = Self::path(home);
        let bytes = match read_checked(&path, MAX_BYTES, Strictness::NoForeignWrite) {
            Ok(Some(b)) => b,
            Ok(None) => return Ok(None),
            Err(e) => {
                return Err(SourcesConfigError::Read {
                    path,
                    msg: e.to_string(),
                });
            }
        };
        let text = std::str::from_utf8(&bytes).map_err(|_| SourcesConfigError::Parse {
            path: path.clone(),
            msg: "not UTF-8".into(),
        })?;
        Self::parse(text).map_err(|msg| SourcesConfigError::Parse { path, msg })
    }

    /// Parses the file's text; `Ok(None)` for an empty document.
    pub fn parse(text: &str) -> Result<Option<Self>, String> {
        if text.trim().is_empty() {
            return Ok(None);
        }
        serde_yaml_ng::from_str::<Option<Self>>(text)
            .map_err(|e| Redactor::new(Vec::<String>::new()).redact(&e.to_string()))
    }

    /// Problems that disable one entry (the rest still run): bad or duplicate ids, empty commands.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for a in &self.mail.accounts {
            if !valid_id(&a.id) {
                out.push(format!(
                    "mail account `{}`: id must be 1-64 of [A-Za-z0-9._-]",
                    a.id
                ));
            } else if !seen.insert(format!("mail:{}", a.id)) {
                out.push(format!("mail account `{}` is listed twice", a.id));
            }
        }
        let mut seen = BTreeSet::new();
        for p in &self.plugins {
            if !valid_id(&p.id) {
                out.push(format!(
                    "plugin `{}`: id must be 1-64 of [A-Za-z0-9._-]",
                    p.id
                ));
            } else if !seen.insert(p.id.clone()) {
                out.push(format!("plugin `{}` is listed twice", p.id));
            }
            if p.command.first().is_none_or(|c| c.trim().is_empty()) {
                out.push(format!("plugin `{}`: command is empty", p.id));
            }
        }
        if let Some(sink) = &self.event_sink {
            if sink
                .ndjson_path
                .as_deref()
                .is_some_and(|p| p.as_os_str().is_empty())
            {
                out.push("event_sink.ndjson_path is empty".into());
            }
            if !sink.hook_args.is_empty() && sink.normalized_hook_cmd().is_none() {
                out.push("event_sink.hook_args requires event_sink.hook_cmd".into());
            }
        }
        out
    }

    /// Mail accounts that will run: section enabled, id valid and first of its name.
    pub fn mail_accounts(&self) -> Vec<&MailAccountConfig> {
        if !self.mail.enabled {
            return Vec::new();
        }
        let mut seen = BTreeSet::new();
        self.mail
            .accounts
            .iter()
            .filter(|a| valid_id(&a.id) && seen.insert(a.id.as_str()))
            .collect()
    }

    /// Plugins that will run: enabled, id valid and first of its name, non-empty command.
    pub fn active_plugins(&self) -> Vec<&ExternalPluginConfig> {
        let mut seen = BTreeSet::new();
        self.plugins
            .iter()
            .filter(|p| {
                p.enabled
                    && valid_id(&p.id)
                    && p.command.first().is_some_and(|c| !c.trim().is_empty())
                    && seen.insert(p.id.as_str())
            })
            .collect()
    }

    pub fn any_enabled(&self) -> bool {
        !self.mail_accounts().is_empty() || self.git.enabled || !self.active_plugins().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_empty_file_is_off() {
        let d = tempfile::TempDir::new().unwrap();
        assert!(SourcesConfig::load(d.path()).unwrap().is_none());
        std::fs::write(d.path().join(FILE_NAME), "  \n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                d.path().join(FILE_NAME),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        assert!(SourcesConfig::load(d.path()).unwrap().is_none());
        assert!(!SourcesConfig::default().any_enabled());
    }

    #[test]
    fn parses_full_example_with_defaults() {
        let text = include_str!("../../../../docs/tech/v030/sources.example.yaml");
        let cfg = SourcesConfig::parse(text).unwrap().unwrap();
        assert!(cfg.mail.enabled);
        assert_eq!(cfg.mail.interval_secs, 300);
        let work = &cfg.mail.accounts[0];
        assert_eq!(work.kind, MailAccountKind::LarkCli);
        assert_eq!(work.domain, SourceDomain::Work);
        assert_eq!(work.mailbox(), "me");
        assert_eq!(work.max_fetch(), 30);
        assert_eq!(work.bin(), "lark-cli");
        let personal = &cfg.mail.accounts[1];
        assert_eq!(personal.kind, MailAccountKind::Gmail);
        assert_eq!(personal.domain, SourceDomain::Personal);
        assert!(cfg.git.enabled);
        assert!(cfg.git.scan_local_projects);
        assert_eq!(cfg.git.lookback_days, 7);
        assert_eq!(
            cfg.git.gitlab_repos[0].host.as_deref(),
            Some("git.example.test")
        );
        let plugin = &cfg.plugins[0];
        assert!(plugin.enabled);
        assert_eq!(plugin.interval_secs, 1800);
        assert_eq!(plugin.timeout_secs, 45);
        assert!(cfg.problems().is_empty(), "{:?}", cfg.problems());
        assert!(cfg.any_enabled());
        // Debug never shows env values.
        let dbg = format!("{plugin:?}");
        assert!(!dbg.contains("example-token-value"), "{dbg}");
    }

    #[test]
    fn minimal_sections_default_off_and_problems_are_reported() {
        let cfg = SourcesConfig::parse("plugins:\n  - id: bad id\n    command: []\n  - id: ok\n    command: [echo]\n  - id: ok\n    command: [echo]\n")
            .unwrap()
            .unwrap();
        assert!(!cfg.mail.enabled);
        assert!(!cfg.git.enabled);
        let problems = cfg.problems();
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert_eq!(cfg.active_plugins().len(), 1);
        assert!(SourcesConfig::parse("mail:\n  enable: true\n").is_err());
    }

    #[test]
    fn event_sink_is_optional_and_parses_defaults() {
        let legacy = SourcesConfig::parse("git:\n  enabled: true\n")
            .unwrap()
            .unwrap();
        assert!(legacy.event_sink.is_none());

        let with_sink = SourcesConfig::parse(
            "event_sink:\n  ndjson_path: /tmp/ut-events.ndjson\n  hook_cmd: /usr/local/bin/router\n  hook_args: [--mode, fast]\n",
        )
        .unwrap()
        .unwrap();
        let sink = with_sink.event_sink.as_ref().unwrap();
        assert_eq!(
            sink.ndjson_path.as_deref(),
            Some(Path::new("/tmp/ut-events.ndjson"))
        );
        assert_eq!(sink.normalized_hook_cmd(), Some("/usr/local/bin/router"));
        assert_eq!(sink.hook_args, vec!["--mode", "fast"]);
        assert_eq!(sink.hook_timeout_secs, 15);
        assert!(sink.is_active());
        assert!(with_sink.problems().is_empty());

        let bad_sink = SourcesConfig::parse("event_sink:\n  hook_args: [--orphan]\n")
            .unwrap()
            .unwrap();
        assert_eq!(bad_sink.problems().len(), 1);
    }
}
