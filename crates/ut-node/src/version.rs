//! Version reporting (§4.4) and external CLI version pinning with probe-before-switch (§4.5).
//!
//! - [`build_version_report`] builds the `/node/v1` [`VersionReport`] from compile-time git commit,
//!   CI `build_seq`, target triple, and live-probed external CLI statuses.
//! - [`ExternalPinStore`] tracks pinned external CLI versions (`agy`, `claude`, `claude-agent-acp`,
//!   `node`, `pi`, `lark-cli`). Upgrades must pass a real probe session before switching; on probe
//!   failure the store rolls back to the previous pinned version and reports the exact failing
//!   dependency and version.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use ut_protocol::api::types::{
    AgentCapabilities, AgentId, AgentProbe, Component, ExternalVersion, ProbeState, TsMs,
    VersionReport,
};

use crate::acp::patch::{AgentKind, AgentPatch, probe_claude_node_binary};
use crate::acp::session::{Lane, PermissionPolicy, SessionSpec};

/// Default start-up budget (spawn + `initialize`) of a live external-CLI probe session.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// Default budget for the probe's one model turn. agy can sit 12–20 s before its first token on a cold
/// session (docs/tech/log.md, 12-10: MCP warm-up 0–13 s, then the model), so the old 30 s marked a slow
/// but healthy agent unready; 90 s leaves room for that and a slow upstream.
pub const DEFAULT_PROBE_TURN_TIMEOUT: Duration = Duration::from_secs(90);

/// Time limits of one probe. `session/new` has the session layer's own limit (60 s).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeBudget {
    /// Spawn + `initialize`.
    pub start: Duration,
    /// The one `session/prompt`.
    pub turn: Duration,
}

impl Default for ProbeBudget {
    fn default() -> Self {
        Self {
            start: DEFAULT_PROBE_TIMEOUT,
            turn: DEFAULT_PROBE_TURN_TIMEOUT,
        }
    }
}

impl ProbeBudget {
    /// Same limit for start-up and the turn (tests, recovery probes with an explicit timeout).
    pub fn uniform(t: Duration) -> Self {
        Self { start: t, turn: t }
    }
}

/// Build this node binary's [`VersionReport`] for `NodeHello` / `NodeFrame::Version` (12 §4.4).
pub fn build_version_report(externals: Vec<ExternalVersion>) -> VersionReport {
    let build_seq = option_env!("UT_BUILD_SEQ")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .or_else(|| {
            std::env::var("UT_BUILD_SEQ")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
        });
    let built_at = option_env!("UT_BUILT_AT").and_then(|s| s.trim().parse::<TsMs>().ok());
    let commit = option_env!("UT_BUILD_COMMIT")
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string();
    let target = option_env!("UT_BUILD_TARGET")
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    VersionReport {
        component: Component::Node,
        version: env!("CARGO_PKG_VERSION").to_string(),
        commit,
        build_seq,
        built_at,
        target,
        externals,
    }
}

/// Run a real minimal ACP session probe against `patch` (12 §4.2, §4.5).
///
/// Status lights only trust live handshake + minimal prompt results, never config switches.
///
/// - No MCP servers and an empty prompt context: the probe checks the agent and its upstream, not the
///   tools a session would get, and stays a single short turn (it costs one tiny model call).
/// - `claude-agent-acp` is probed the way light roles run it (D22: `tools: []`, `strictMcpConfig`,
///   `settingSources: []`): that is the use that depends on the provider env the node hands it, and it
///   skips plugin and settings loading, so the probe is cheaper and does not pass on settings a light
///   role never sees.
/// - The failure reason goes to the hub (`probes_json`): it is redacted like agent output.
/// - An agy turn that times out with no output gets a hint: whether agy listed its slash commands, and
///   which of the owner's profile links the node can't open (see [`crate::agy_profile`]).
pub async fn probe_acp_agent(
    agent_id: impl Into<String>,
    patch: &AgentPatch,
    cwd: &Path,
    headless: bool,
    budget: ProbeBudget,
) -> AgentProbe {
    let agent = AgentId(agent_id.into());
    let mut probe = probe_inner(agent, patch, cwd, headless, budget).await;
    if let Some(reason) = probe.reason.take() {
        probe.reason = Some(crate::redact::Redactor::new().redact(&reason));
    }
    probe
}

async fn probe_inner(
    agent: AgentId,
    patch: &AgentPatch,
    cwd: &Path,
    headless: bool,
    budget: ProbeBudget,
) -> AgentProbe {
    let fail =
        |version: Option<String>, capabilities: AgentCapabilities, reason: String| AgentProbe {
            agent: agent.clone(),
            version,
            ready: false,
            capabilities,
            reason: Some(reason),
            models: Vec::new(),
        };

    // For claude-agent-acp, verify Node >= 24 (Node 24 LTS recommended; Node 25+ warns and proceeds).
    if patch.kind == AgentKind::ClaudeAgentAcp
        && let Err(e) = probe_claude_node_binary(&patch.program)
    {
        return fail(None, AgentCapabilities::default(), e.to_string());
    }

    let (patch, light) = if patch.kind == AgentKind::ClaudeAgentAcp {
        (patch.for_one_shot().patch, true)
    } else {
        (patch.clone(), false)
    };
    let mode = patch.one_shot_mode();

    let mut lane = match tokio::time::timeout(budget.start, Lane::connect(patch, cwd)).await {
        Ok(Ok(l)) => l,
        Ok(Err(e)) => return fail(None, AgentCapabilities::default(), e.to_string()),
        Err(_) => {
            return fail(
                None,
                AgentCapabilities::default(),
                format!("initialize timed out after {}s", budget.start.as_secs()),
            );
        }
    };

    let version = lane
        .init
        .pointer("/agentInfo/version")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let capabilities = lane.capabilities(headless);

    let spec = SessionSpec {
        cwd: cwd.to_path_buf(),
        mcp_servers: vec![],
        persona: None,
    };
    let setup = async {
        lane.new_session(&spec).await?;
        // Light roles run in the strict mode; a probe that skipped it would pass on a mode they can't get.
        if light {
            lane.apply_mode_spec(&mode).await?;
        }
        Ok::<(), crate::acp::AcpError>(())
    }
    .await;
    if let Err(e) = setup {
        let is_agy = lane.patch.kind == AgentKind::Agy;
        let agent_home = lane.patch.agent_home();
        let listed_commands = !lane.commands.is_empty();
        lane.shutdown().await;
        let mut reason = format!("session/new failed: {e}");
        if is_agy && e.is_timeout {
            reason.push_str(
                &crate::agy_profile::stall_hint(agent_home.as_deref(), listed_commands).await,
            );
        }
        return fail(version, capabilities, reason);
    }
    // What the owner can pick in the composer (model + thinking strength), as this agent reports it.
    let models = lane.model_options();

    let out = lane
        .prompt_blocks(
            vec![agent_client_protocol::v1::schema::ContentBlock::Text(
                agent_client_protocol::v1::schema::TextContent::new("Reply with OK."),
            )],
            PermissionPolicy::Reject,
            budget.turn,
        )
        .await;
    let listed_commands = !lane.commands.is_empty();
    let is_agy = lane.patch.kind == AgentKind::Agy;
    let agent_home = lane.patch.agent_home();
    lane.shutdown().await;

    if let Some(err) = out.error {
        let mut reason = format!("probe turn failed: {err}");
        // Live 12-10: under launchd agy hung loading a skill linked into ~/Documents; say so instead of
        // leaving a bare timeout that looks like a slow upstream.
        if is_agy && err.is_timeout && out.first_activity.is_none() {
            reason.push_str(
                &crate::agy_profile::stall_hint(agent_home.as_deref(), listed_commands).await,
            );
        }
        return AgentProbe {
            models,
            ..fail(version, capabilities, reason)
        };
    }

    AgentProbe {
        agent,
        version,
        ready: true,
        capabilities,
        reason: None,
        models,
    }
}

/// One pinned external CLI binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedBinary {
    pub path: PathBuf,
    pub version: String,
}

/// Persisted state for one external CLI managed on this node (12 §4.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalPin {
    pub name: String,
    pub current: PinnedBinary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<PinnedBinary>,
    /// `true` when `current` is the pinned target; `false` after a failed upgrade rolled back.
    pub pinned: bool,
    pub probe: ProbeState,
    /// Exact dependency + version + reason when a probe or upgrade failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Outcome of [`ExternalPinStore::upgrade_with_probe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeOutcome {
    Promoted {
        name: String,
        version: String,
    },
    RolledBack {
        name: String,
        failed_version: String,
        reverted_to: String,
        reason: String,
    },
}

/// Disk-backed store of pinned external CLI versions with probe-before-switch rollback (12 §4.5).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExternalPinStore {
    pub pins: BTreeMap<String, ExternalPin>,
}

impl ExternalPinStore {
    pub fn load(path: &Path) -> std::io::Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path)?;
        serde_json::from_str(&raw)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Record an initial known-good pinned version (probe state starts `Unknown` until probed).
    pub fn register_initial(
        &mut self,
        name: impl Into<String>,
        path: PathBuf,
        version: impl Into<String>,
        probe: ProbeState,
    ) {
        let name = name.into();
        self.pins.insert(
            name.clone(),
            ExternalPin {
                name,
                current: PinnedBinary {
                    path,
                    version: version.into(),
                },
                previous: None,
                pinned: true,
                probe,
                last_error: None,
            },
        );
    }

    /// Record a live probe observation for an external CLI binary (used at startup / `NodeCmd::Probe`).
    pub fn record_probe(
        &mut self,
        name: impl Into<String>,
        path: PathBuf,
        version: impl Into<String>,
        ready: bool,
        reason: Option<String>,
    ) {
        let name = name.into();
        let version = version.into();
        let probe = if ready {
            ProbeState::Ok
        } else {
            ProbeState::Failed
        };
        if let Some(existing) = self.pins.get_mut(&name) {
            if existing.current.version == version || existing.probe != ProbeState::Ok {
                existing.current = PinnedBinary { path, version };
                existing.probe = probe;
                existing.last_error = reason;
            } else if !ready {
                // Keep the working pinned version intact, only log the probe failure.
                existing.last_error = reason;
            } else {
                existing.previous = Some(existing.current.clone());
                existing.current = PinnedBinary { path, version };
                existing.pinned = true;
                existing.probe = ProbeState::Ok;
                existing.last_error = None;
            }
        } else {
            self.pins.insert(
                name.clone(),
                ExternalPin {
                    name,
                    current: PinnedBinary { path, version },
                    previous: None,
                    pinned: ready,
                    probe,
                    last_error: reason,
                },
            );
        }
    }

    /// Try upgrading `name` to `candidate`. Runs `probe_fn` first; only promotes on `Ok(())`.
    /// On failure, preserves the existing working pinned version (`pinned` & `probe` remain intact)
    /// and records `last_error` naming the exact dependency & candidate version that broke (12 §4.5).
    pub async fn upgrade_with_probe<F, Fut>(
        &mut self,
        name: &str,
        candidate: PinnedBinary,
        probe_fn: F,
    ) -> UpgradeOutcome
    where
        F: FnOnce(&PinnedBinary) -> Fut,
        Fut: std::future::Future<Output = Result<(), String>>,
    {
        match probe_fn(&candidate).await {
            Ok(()) => {
                let prev = self.pins.get(name).map(|p| p.current.clone());
                self.pins.insert(
                    name.to_string(),
                    ExternalPin {
                        name: name.to_string(),
                        current: candidate.clone(),
                        previous: prev,
                        pinned: true,
                        probe: ProbeState::Ok,
                        last_error: None,
                    },
                );
                UpgradeOutcome::Promoted {
                    name: name.to_string(),
                    version: candidate.version,
                }
            }
            Err(reason) => {
                let failed_version = candidate.version.clone();
                let detail = format!("{name} {failed_version} probe failed: {reason}");
                if let Some(existing) = self.pins.get_mut(name) {
                    // The existing version was NOT broken; keep its `pinned` and `probe` status
                    // healthy after rolling back the failed candidate upgrade.
                    existing.last_error = Some(detail.clone());
                    let reverted_to = existing.current.version.clone();
                    UpgradeOutcome::RolledBack {
                        name: name.to_string(),
                        failed_version,
                        reverted_to,
                        reason: detail,
                    }
                } else {
                    self.pins.insert(
                        name.to_string(),
                        ExternalPin {
                            name: name.to_string(),
                            current: candidate,
                            previous: None,
                            pinned: false,
                            probe: ProbeState::Failed,
                            last_error: Some(detail.clone()),
                        },
                    );
                    UpgradeOutcome::RolledBack {
                        name: name.to_string(),
                        failed_version,
                        reverted_to: "none".to_string(),
                        reason: detail,
                    }
                }
            }
        }
    }

    /// Convert tracked CLI pins into `/node/v1` [`ExternalVersion`] entries for [`VersionReport`].
    pub fn to_external_versions(&self) -> Vec<ExternalVersion> {
        self.pins
            .values()
            .map(|p| ExternalVersion {
                name: p.name.clone(),
                version: p.current.version.clone(),
                pinned: p.pinned,
                probe: p.probe,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn version_report_populates_component_version_commit_and_target() {
        let rep = build_version_report(vec![ExternalVersion {
            name: "agy".into(),
            version: "1.5.25".into(),
            pinned: true,
            probe: ProbeState::Ok,
        }]);
        assert_eq!(rep.component, Component::Node);
        assert_eq!(rep.version, env!("CARGO_PKG_VERSION"));
        assert!(!rep.commit.is_empty());
        assert!(rep.target.is_some());
        assert_eq!(rep.externals.len(), 1);
    }

    #[tokio::test]
    async fn pin_store_persists_and_rolls_back_on_failed_probe() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("pins.json");

        let mut store = ExternalPinStore::default();
        store.register_initial("agy", PathBuf::from("/bin/agy-1"), "1.5.25", ProbeState::Ok);

        let ok = store
            .upgrade_with_probe(
                "agy",
                PinnedBinary {
                    path: PathBuf::from("/bin/agy-2"),
                    version: "1.5.26".into(),
                },
                |_| async { Ok(()) },
            )
            .await;
        assert_eq!(
            ok,
            UpgradeOutcome::Promoted {
                name: "agy".into(),
                version: "1.5.26".into(),
            }
        );
        assert_eq!(store.pins["agy"].current.version, "1.5.26");
        assert_eq!(
            store.pins["agy"].previous.as_ref().unwrap().version,
            "1.5.25"
        );

        let fail = store
            .upgrade_with_probe(
                "agy",
                PinnedBinary {
                    path: PathBuf::from("/bin/agy-3"),
                    version: "1.6.0-broken".into(),
                },
                |_| async { Err("initialize returned -32603".into()) },
            )
            .await;
        match fail {
            UpgradeOutcome::RolledBack {
                name,
                failed_version,
                reverted_to,
                reason,
            } => {
                assert_eq!(name, "agy");
                assert_eq!(failed_version, "1.6.0-broken");
                assert_eq!(reverted_to, "1.5.26");
                assert!(reason.contains("agy") && reason.contains("1.6.0-broken"));
            }
            other => panic!("expected rollback: {other:?}"),
        }
        // Existing working version 1.5.26 stays pinned & ProbeState::Ok after candidate rollback.
        assert_eq!(store.pins["agy"].current.version, "1.5.26");
        assert!(store.pins["agy"].pinned);
        assert_eq!(store.pins["agy"].probe, ProbeState::Ok);
        assert!(
            store.pins["agy"]
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("1.6.0-broken"))
        );

        store.save(&file).unwrap();
        let loaded = ExternalPinStore::load(&file).unwrap();
        assert_eq!(loaded.pins["agy"].current.version, "1.5.26");
        assert!(loaded.to_external_versions()[0].pinned);
        assert_eq!(loaded.to_external_versions()[0].probe, ProbeState::Ok);
    }
}
