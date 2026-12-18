//! `roles.yaml`: role → agent, with code defaults, validation, snapshots and hot reload.
//!
//! The file only picks `{ agent, model?, node? }`. Whether a role gets native tools and which permission mode
//! it runs in is decided here in code ([`role_mode`]): agents can write `roles.yaml`, so anything in it is
//! something an agent could grant itself (README「角色默认」).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rusqlite::params;
use tokio::sync::watch;
use ut_protocol::api::project::{NodeKeyword, NodeSel};
use ut_protocol::api::roles::{AgentChoice, OtherThanProducer, RoleBinding, RolesFile};
use ut_protocol::api::types::{AgentId, RoleName};
use ut_protocol::node::SessionMode;

use super::{ConfigError, sha256_hex};
use crate::store::{Store, StoreError};

/// Every role, in a stable order (for listing and defaults).
pub const ALL_ROLES: [RoleName; 11] = [
    RoleName::Main,
    RoleName::Fallback,
    RoleName::Review,
    RoleName::Patrol,
    RoleName::GroupWorker,
    RoleName::Triage,
    RoleName::Draft,
    RoleName::CommitCheck,
    RoleName::Title,
    RoleName::LensRead,
    RoleName::Dream,
];

/// How a role runs. Hard-coded, never from config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleMode {
    /// A long-lived ACP session on a node, with native tools, in this permission mode.
    Session(SessionMode),
    /// One-shot call with native tools off, empty temp cwd, only the data it needs (12 §2.3).
    OneShot,
}

pub fn role_mode(role: RoleName) -> RoleMode {
    match role {
        RoleName::Main | RoleName::Fallback | RoleName::GroupWorker => {
            RoleMode::Session(SessionMode::Widest)
        }
        RoleName::Review | RoleName::Patrol => RoleMode::Session(SessionMode::ReadOnly),
        RoleName::Triage
        | RoleName::Draft
        | RoleName::CommitCheck
        | RoleName::Title
        | RoleName::LensRead
        | RoleName::Dream => RoleMode::OneShot,
    }
}

/// D22: only the Claude adapter can really switch native tools off for a one-shot call
/// (`tools: []`, `strictMcpConfig`, `settingSources: []`). Any other agent (agy, Gemini, pi) runs light
/// work with its tools on — allowed, the owner accepted the risk — and is marked as such.
pub fn closes_native_tools(agent: &AgentId) -> bool {
    agent.0.starts_with("claude")
}

/// D22: a light (one-shot) role bound to an agent that can't close its native tools. This is the
/// roles-table mark (「此角色原生工具未关」); a run's own mark is [`run_native_tools_open`].
pub fn native_tools_open(role: RoleName, agent: &AgentId) -> bool {
    role_mode(role) == RoleMode::OneShot && !closes_native_tools(agent)
}

/// D22, D25: `runs.native_tools_open` for a run on `agent`, whatever its role. An agent that can't close
/// its native tools has them on in every mode, sessions included (live test 12-10 F2: agy `main` runs
/// ran shell commands and read its profile while unmarked, because only one-shot roles were marked).
/// Claude sessions also run with tools (D21 widest mode), but there UT keeps them on by choice and
/// closes them for light calls; the mark is for "UT has no switch".
pub fn run_native_tools_open(agent: &AgentId) -> bool {
    !closes_native_tools(agent)
}

/// Roles that read `self/` and so may only run under the hub account (12 §3.1).
pub fn hub_only(role: RoleName) -> bool {
    matches!(role, RoleName::LensRead | RoleName::Dream)
}

/// ※ D22 default model for light roles.
pub const LIGHT_DEFAULT_MODEL: &str = "claude-haiku-5-5";

fn fixed(agent: &str) -> AgentChoice {
    AgentChoice::Fixed(AgentId::from(agent))
}

/// README「角色默认」. D22: light roles default to Claude Haiku through the Claude adapter, the one
/// agent that really closes its native tools; §2.3's bake-off may pick another model later.
pub fn default_binding(role: RoleName) -> RoleBinding {
    let mut model = None;
    let (agent, node) = match role {
        RoleName::Main | RoleName::Patrol | RoleName::GroupWorker => {
            (fixed("agy"), NodeKeyword::Seat)
        }
        RoleName::Fallback => (fixed("claude-agent-acp"), NodeKeyword::Seat),
        RoleName::Review => (
            AgentChoice::OtherThanProducer(OtherThanProducer {
                other_than_producer: vec!["agy".into(), "claude-agent-acp".into()],
            }),
            NodeKeyword::Seat,
        ),
        RoleName::Triage | RoleName::Draft | RoleName::CommitCheck | RoleName::Title => {
            model = Some(LIGHT_DEFAULT_MODEL.to_owned());
            (fixed("claude-agent-acp"), NodeKeyword::Any)
        }
        RoleName::LensRead | RoleName::Dream => {
            model = Some(LIGHT_DEFAULT_MODEL.to_owned());
            (fixed("claude-agent-acp"), NodeKeyword::Hub)
        }
    };
    RoleBinding {
        agent,
        model,
        node: Some(NodeSel::Keyword(node)),
        note: None,
    }
}

/// Parses and validates `roles.yaml` text.
pub fn parse_roles(yaml: &str) -> Result<RolesFile, ConfigError> {
    let file: RolesFile =
        serde_yaml_ng::from_str(yaml).map_err(|e| ConfigError::Parse(e.to_string()))?;
    validate_roles(&file)?;
    Ok(file)
}

/// Rules the schema cannot express.
pub fn validate_roles(file: &RolesFile) -> Result<(), ConfigError> {
    let mut issues = Vec::new();
    if file.version != 1 {
        issues.push(format!(
            "version {} is not supported (expected 1)",
            file.version
        ));
    }
    for (role, b) in &file.roles {
        let name = role_str(*role);
        let node = b.node.clone().unwrap_or_else(|| {
            default_binding(*role)
                .node
                .unwrap_or(NodeSel::Keyword(NodeKeyword::Any))
        });
        let on_hub = matches!(node, NodeSel::Keyword(NodeKeyword::Hub));
        if hub_only(*role) && !on_hub {
            issues.push(format!("{name}: reads self/, so node must be `hub`"));
        }
        if matches!(role_mode(*role), RoleMode::Session(_)) && on_hub {
            issues.push(format!(
                "{name}: runs a tool-enabled session, which never runs under the hub account; use `seat`, `any` or a named node"
            ));
        }
        if let NodeSel::Named(n) = &node
            && n.node.trim().is_empty()
        {
            issues.push(format!("{name}: node name is empty"));
        }
        match &b.agent {
            AgentChoice::Fixed(a) if a.0.trim().is_empty() => {
                issues.push(format!("{name}: agent is empty"));
            }
            AgentChoice::Fixed(_) => {}
            AgentChoice::OtherThanProducer(o) => {
                if *role != RoleName::Review {
                    issues.push(format!(
                        "{name}: `other_than_producer` only makes sense for `review`"
                    ));
                }
                if o.other_than_producer.len() < 2 {
                    issues.push(format!(
                        "{name}: `other_than_producer` needs at least two agents to choose from"
                    ));
                }
            }
        }
        if b.model.as_deref().is_some_and(|m| m.trim().is_empty()) {
            issues.push(format!(
                "{name}: model is empty (omit it to use the agent's default)"
            ));
        }
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(ConfigError::Invalid(issues))
    }
}

fn role_str(role: RoleName) -> String {
    match serde_json::to_value(role) {
        Ok(serde_json::Value::String(s)) => s,
        _ => format!("{role:?}"),
    }
}

/// A role resolved against file + defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRole {
    pub role: RoleName,
    pub agent: AgentChoice,
    pub model: Option<String>,
    pub node: NodeSel,
    pub mode: RoleMode,
    /// `true` when the file did not mention this role.
    pub defaulted: bool,
}

/// The loaded role table. `snapshot_id` is what runs record (`runs.roles_snapshot_id`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleTable {
    pub file: RolesFile,
    /// `None` when running on code defaults (no file).
    pub snapshot_id: Option<String>,
}

impl RoleTable {
    pub fn defaults() -> Self {
        Self {
            file: RolesFile {
                version: 1,
                roles: BTreeMap::new(),
            },
            snapshot_id: None,
        }
    }

    pub fn resolve(&self, role: RoleName) -> ResolvedRole {
        let default = default_binding(role);
        let (b, defaulted) = match self.file.roles.get(&role) {
            Some(b) => (b.clone(), false),
            None => (default.clone(), true),
        };
        ResolvedRole {
            role,
            agent: b.agent,
            model: b.model,
            node: b
                .node
                .or(default.node)
                .unwrap_or(NodeSel::Keyword(NodeKeyword::Any)),
            mode: role_mode(role),
            defaulted,
        }
    }

    /// Every role, resolved (for `Bootstrap` / role views).
    pub fn all(&self) -> Vec<ResolvedRole> {
        ALL_ROLES.iter().map(|r| self.resolve(*r)).collect()
    }
}

/// Snapshot id: first 12 hex of the content hash (schema.md `roles_snapshots.id`).
pub fn snapshot_id(yaml: &str) -> String {
    sha256_hex(yaml.as_bytes())[..12].to_owned()
}

/// Where a load came from (`roles_snapshots.source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotSource {
    File,
    InitEval,
    Owner,
}

impl SnapshotSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::InitEval => "init_eval",
            Self::Owner => "owner",
        }
    }
}

/// Parses `yaml`, records a `roles_snapshots` row either way (failed loads keep their errors for the
/// console), and returns the table if valid. Same content twice is one row (hash UNIQUE).
pub async fn load_and_record(
    store: &Store,
    yaml: String,
    source: SnapshotSource,
) -> Result<Result<RoleTable, ConfigError>, StoreError> {
    let hash = sha256_hex(yaml.as_bytes());
    let id = hash[..12].to_owned();
    let parsed = parse_roles(&yaml);
    let (parsed_json, errors_json) = match &parsed {
        Ok(f) => (serde_json::to_string(f)?, "[]".to_owned()),
        Err(e) => ("null".to_owned(), serde_json::to_string(&e.issues())?),
    };
    let row_id = id.clone();
    store
        .write(move |tx| {
            tx.execute(
                "INSERT OR IGNORE INTO roles_snapshots(id, hash, yaml, parsed_json, source, errors_json, loaded_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![row_id, hash, yaml, parsed_json, source.as_str(), errors_json, tx.now()],
            )?;
            Ok::<_, StoreError>(())
        })
        .await?;
    Ok(parsed.map(|file| RoleTable {
        file,
        snapshot_id: Some(id),
    }))
}

/// Hot-reloaded role table. Readers call `current()`; a bad edit keeps the last good table (and logs it),
/// so a typo never stops the hub from dispatching.
#[derive(Debug, Clone)]
pub struct RolesHandle {
    rx: watch::Receiver<Arc<RoleTable>>,
    tx: Option<Arc<watch::Sender<Arc<RoleTable>>>>,
}

impl RolesHandle {
    pub fn current(&self) -> Arc<RoleTable> {
        self.rx.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<Arc<RoleTable>> {
        self.rx.clone()
    }

    /// Immediately swaps the active role table for all subscribers (used by API hot-updates).
    pub fn push(&self, table: Arc<RoleTable>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(table);
        }
    }

    /// A handle that never changes (tests, or running without a file).
    pub fn fixed(table: RoleTable) -> Self {
        let (tx, rx) = watch::channel(Arc::new(table));
        Self {
            rx,
            tx: Some(Arc::new(tx)),
        }
    }
}

/// Default poll interval for `roles.yaml`. Polling a tiny file beats a watcher dependency here: editors
/// replace files by rename, which notify backends report inconsistently across macOS and Linux.
pub const ROLES_POLL: Duration = Duration::from_secs(2);

/// Loads `path` once (missing file = code defaults), then polls it and swaps the table on valid changes.
/// The returned handle is ready immediately; the poll task stops when every handle is dropped.
pub async fn watch_roles(
    store: Store,
    path: PathBuf,
    every: Duration,
) -> Result<RolesHandle, StoreError> {
    let (initial, mut last_hash) = match read_file(&path)? {
        None => (RoleTable::defaults(), None),
        Some(yaml) => {
            let hash = sha256_hex(yaml.as_bytes());
            match load_and_record(&store, yaml, SnapshotSource::File).await? {
                Ok(t) => (t, Some(hash)),
                Err(e) => {
                    tracing::error!(path = %path.display(), error = %e, "roles.yaml invalid; using code defaults");
                    (RoleTable::defaults(), Some(hash))
                }
            }
        }
    };
    let (tx, rx) = watch::channel(Arc::new(initial));
    let tx = Arc::new(tx);
    let tx_watch = Arc::clone(&tx);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if tx_watch.is_closed() {
                break;
            }
            let yaml = match read_file(&path) {
                Ok(Some(y)) => y,
                // Deleting the file keeps the last table: removing config by accident should not reset roles.
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "roles.yaml unreadable");
                    continue;
                }
            };
            let hash = sha256_hex(yaml.as_bytes());
            if last_hash.as_deref() == Some(hash.as_str()) {
                continue;
            }
            last_hash = Some(hash);
            match load_and_record(&store, yaml, SnapshotSource::File).await {
                Ok(Ok(table)) => {
                    tracing::info!(snapshot = ?table.snapshot_id, "roles.yaml reloaded");
                    let _ = tx_watch.send(Arc::new(table));
                }
                Ok(Err(e)) => {
                    tracing::error!(error = %e, "roles.yaml invalid; keeping the previous table")
                }
                Err(e) => tracing::error!(error = %e, "recording roles snapshot failed"),
            }
        }
    });
    Ok(RolesHandle { rx, tx: Some(tx) })
}

fn read_file(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::store::StoreOptions;

    const EXAMPLE: &str = include_str!("../../../../docs/tech/v030/roles.example.yaml");

    #[test]
    fn example_parses_and_validates() {
        let f = parse_roles(EXAMPLE).unwrap();
        assert_eq!(f.version, 1);
        let t = RoleTable {
            file: f,
            snapshot_id: None,
        };
        let lens = t.resolve(RoleName::LensRead);
        assert_eq!(lens.node, NodeSel::Keyword(NodeKeyword::Hub));
        assert_eq!(lens.mode, RoleMode::OneShot);
        assert_eq!(
            t.resolve(RoleName::Review).mode,
            RoleMode::Session(SessionMode::ReadOnly)
        );
    }

    #[test]
    fn defaults_follow_readme_table_and_pass_validation() {
        let t = RoleTable::defaults();
        assert_eq!(t.all().len(), 10);
        assert_eq!(t.resolve(RoleName::Main).agent, fixed("agy"));
        assert_eq!(
            t.resolve(RoleName::Fallback).agent,
            fixed("claude-agent-acp")
        );
        assert!(t.resolve(RoleName::Dream).defaulted);
        let mut roles = BTreeMap::new();
        for r in t.all() {
            roles.insert(r.role, default_binding(r.role));
        }
        validate_roles(&RolesFile { version: 1, roles }).unwrap();
    }

    #[test]
    fn rejects_unsafe_and_nonsense_bindings() {
        let bad = "version: 1\nroles:\n  dream: { agent: pi, node: seat }\n  main: { agent: agy, node: hub }\n  triage: { agent: { other_than_producer: [a, b] } }\n  draft: { agent: '' }\n";
        let err = parse_roles(bad).unwrap_err();
        let issues = err.issues();
        assert_eq!(issues.len(), 4, "{issues:?}");
        // Unknown fields are schema errors (no way to smuggle a permission mode in).
        let err =
            parse_roles("version: 1\nroles:\n  main: { agent: agy, mode: widest }\n").unwrap_err();
        assert!(matches!(err, ConfigError::Parse(_)));
        assert!(parse_roles("version: 2\nroles: {}\n").is_err());
    }

    #[tokio::test]
    async fn hot_reload_swaps_on_valid_change_and_keeps_last_good() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let path = dir.path().join("roles.yaml");

        let h = watch_roles(store.clone(), path.clone(), Duration::from_millis(20))
            .await
            .unwrap();
        assert_eq!(h.current().snapshot_id, None);

        let mut rx = h.subscribe();
        std::fs::write(
            &path,
            "version: 1\nroles:\n  triage: { agent: pi, model: m1 }\n",
        )
        .unwrap();
        tokio::time::timeout(Duration::from_secs(5), rx.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            h.current().resolve(RoleName::Triage).model.as_deref(),
            Some("m1")
        );
        let good = h.current().snapshot_id.clone();

        // Invalid edit: recorded with errors, table unchanged.
        std::fs::write(
            &path,
            "version: 1\nroles:\n  dream: { agent: pi, node: any }\n",
        )
        .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let n: i64 = store
                .read(|c| {
                    Ok::<_, StoreError>(c.query_row(
                        "SELECT count(*) FROM roles_snapshots WHERE errors_json <> '[]'",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .await
                .unwrap();
            if n == 1 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "invalid load never recorded"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(h.current().snapshot_id, good);
        assert!(!rx.has_changed().unwrap());
    }
}
