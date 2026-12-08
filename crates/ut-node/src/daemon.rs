//! `/node/v1` node runtime & command dispatcher (`ut-node` ↔ `ut-hub` via `ut-relay`).
//!
//! Wires every `NodeCmd` variant to the concrete modules:
//! - `StartSession` / `Prompt` / `Cancel` / `Release` / `Compact` → `acp::session`, `supervisor`,
//!   `seat` (Invariant S3), `git_ops` (§4.6 local snapshot + worktree), `progress` (§4.7 rollover),
//!   and `bridge::HubMcpBridge` (§3.2 token per run, never rotated on interject).
//! - Turns run concurrently on spawned tasks so `McpCall`/`McpResult`, `Cancel`, mid-turn
//!   `interject`, `Heartbeat`, and `SeatRevoke` remain non-blocking while a turn is in flight.
//! - `OneShot` → `oneshot::run_oneshot` (12 §2.3, §3.1).
//! - `SeatGrant` / `SeatRevoke` → `seat::SeatController` + `NodeFrame::StaleReport`.
//! - `Probe` → `version::probe_acp_agent` (§4.2, §4.5).
//! - `RulesSync` → `rules::sync_managed_rules` (§4.3).
//! - `GitDiff` / `WorktreeRemove` → `git_ops`.
//! - `ProjectWatch` / `ProjectUnwatch` → `ut-project.yaml` reader (1 MiB cap + SHA-256).
//! - `RunCommand` → project one-click action runner (`AgentEvent::CommandOutput`, redacted).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use tokio::process::Command as TokioCommand;
use tokio::sync::{Mutex, mpsc, oneshot};
use ut_protocol::PROTOCOL_VERSION;
use ut_protocol::api::types::{
    AgentId, AgentProbe, ChannelHello, ErrorClass as ProtoErrorClass, HubId, InputId, LaneId, TsMs,
};
use ut_protocol::node::{
    AgentEvent, AgentEventFrame, CommandOutcome, CommandResult, Fence, HubToNode, McpResult,
    NodeCmd, NodeCommand, NodeFrame, NodeHello, NodeWelcome, ProjectFileReport, SessionMode,
    StartSession, StopReason,
};

use crate::acp::patch::AgentPatch;
use crate::acp::session::{
    Lane, LaneHandle, PermissionPolicy, SessionSpec, SharedPermissionPolicy,
};
#[cfg(unix)]
use crate::bridge::{ForwardedMcpCall, HubMcpBridge};
use crate::git_ops::{
    compute_git_diff, create_turn_snapshot, inspect_head_state, is_git_repo, prepare_workdir,
    remove_worktree,
};
use crate::oneshot::{DEFAULT_ONESHOT_TIMEOUT, run_oneshot};
use crate::progress::{ProgressRecord, RolloverConfig, rollover_or_compact};
use crate::redact::Redactor;
use crate::relay_link::{IncomingHubFrame, LinkError, RelayLink};
use crate::rules::{
    build_session_persona, read_current_rules_hash, read_managed_rules_text, sync_managed_rules,
};
use crate::seat::{AckOutcome, ActiveSeatLane, DEFAULT_LEASE_MS, SeatController};
use crate::supervisor::{SupervisedOutcome, SupervisorConfig, TurnSupervisor};
use crate::version::{
    DEFAULT_PROBE_TIMEOUT, ExternalPinStore, build_version_report, probe_acp_agent,
};

/// Maximum size of a `ut-project.yaml` file accepted by `ProjectWatch` (1 MiB, per `ut-protocol`).
const MAX_PROJECT_FILE_BYTES: u64 = 1024 * 1024;

/// Configuration for [`NodeRuntime`].
#[derive(Debug, Clone)]
pub struct NodeConfig {
    /// Platform label reported in `NodeHello.platform` (`macos`, `linux`, `windows`).
    pub platform: String,
    /// Home directory containing user-level agent rule files (`~/.claude`, `~/.gemini`, `~/.codex`).
    pub home_dir: PathBuf,
    /// Local cache directory for worktrees, headless mirrors, and external CLI pins.
    pub cache_dir: PathBuf,
    /// Path to `ut-node` binary (spawned by agents for `mcp-bridge connect`).
    pub node_exe: PathBuf,
    /// Expected hub ID (G5 anti-split-brain).
    pub expect_hub: Option<HubId>,
    /// Whether this node runs headless (VPS takeover, D19).
    pub headless: bool,
    /// Registered agent patches keyed by canonical `AgentId` (`agy`, `claude-agent-acp`, `pi`).
    pub agents: HashMap<AgentId, AgentPatch>,
    /// §4.1 supervisor configuration.
    pub supervisor: SupervisorConfig,
    /// §4.7 rollover configuration.
    pub rollover: RolloverConfig,
}

impl NodeConfig {
    pub fn current_platform() -> String {
        match std::env::consts::OS {
            "macos" => "macos".into(),
            "windows" => "windows".into(),
            _ => "linux".into(),
        }
    }
}

struct ManagedLane {
    lane: Arc<Mutex<Lane>>,
    handle: LaneHandle,
    fence: Fence,
    mode: SessionMode,
    model: Option<String>,
    agent_id: AgentId,
    base_injection: ut_protocol::node::Injection,
    spec: SessionSpec,
    cwd: PathBuf,
    policy: SharedPermissionPolicy,
    turn_seq: u64,
    event_seq: Arc<AtomicU64>,
    #[cfg(unix)]
    bridge: Option<HubMcpBridge>,
    progress: Arc<Mutex<Option<ProgressRecord>>>,
}

/// Core `/node/v1` runtime state.
pub struct NodeRuntime {
    pub config: NodeConfig,
    pub seat: Arc<Mutex<SeatController>>,
    pub pins: ExternalPinStore,
    lanes: HashMap<LaneId, ManagedLane>,
    /// Preserved session refs for released or revoked lanes (for resume).
    session_refs: HashMap<LaneId, String>,
    /// Idempotency cache for `NodeCommand.id` (re-sent command IDs execute only once).
    seen_commands: HashMap<String, CommandOutcome>,
    /// Watched project root directories → last reported `ut-project.yaml` hash.
    watched_projects: HashMap<String, Option<String>>,
    draining: bool,
    /// Pending outbound MCP calls awaiting `HubToNode::McpResult`.
    pending_mcp: HashMap<String, oneshot::Sender<McpResult>>,
    /// Outbound frames queued for transmission over `RelayLink`.
    out_tx: mpsc::UnboundedSender<NodeFrame>,
    out_rx: Option<mpsc::UnboundedReceiver<NodeFrame>>,
    #[cfg(unix)]
    mcp_tx: mpsc::UnboundedSender<ForwardedMcpCall>,
    #[cfg(unix)]
    mcp_rx: Option<mpsc::UnboundedReceiver<ForwardedMcpCall>>,
}

impl NodeRuntime {
    pub fn new(config: NodeConfig) -> Self {
        let pins_path = config.cache_dir.join("external-pins.json");
        let pins = ExternalPinStore::load(&pins_path).unwrap_or_default();
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        #[cfg(unix)]
        let (mcp_tx, mcp_rx) = mpsc::unbounded_channel();
        Self {
            config,
            seat: Arc::new(Mutex::new(SeatController::new(DEFAULT_LEASE_MS))),
            pins,
            lanes: HashMap::new(),
            session_refs: HashMap::new(),
            seen_commands: HashMap::new(),
            watched_projects: HashMap::new(),
            draining: false,
            pending_mcp: HashMap::new(),
            out_tx,
            out_rx: Some(out_rx),
            #[cfg(unix)]
            mcp_tx,
            #[cfg(unix)]
            mcp_rx: Some(mcp_rx),
        }
    }

    /// Build [`NodeHello`] for handshake authentication or pairing.
    pub async fn build_hello(&self, run_probes: bool) -> NodeHello {
        let agent_probes = if run_probes {
            self.probe_all_agents().await
        } else {
            vec![]
        };
        let seat = self.seat.lock().await;
        NodeHello {
            hello: ChannelHello {
                protocol: PROTOCOL_VERSION,
                version: build_version_report(self.pins.to_external_versions()),
                expect_hub: self.config.expect_hub.clone(),
            },
            platform: self.config.platform.clone(),
            agents: agent_probes,
            sessions: seat.live_sessions(),
            epoch_seen: seat.epoch_seen(),
            rules_hash: read_current_rules_hash(&self.config.home_dir),
        }
    }

    /// Probe all configured agents and return live [`AgentProbe`] results.
    pub async fn probe_all_agents(&self) -> Vec<AgentProbe> {
        let probe_dir = self.config.cache_dir.join("probe-cwd");
        let _ = std::fs::create_dir_all(&probe_dir);
        let mut out = Vec::new();
        for (id, patch) in &self.config.agents {
            out.push(
                probe_acp_agent(
                    id.0.clone(),
                    patch,
                    &probe_dir,
                    self.config.headless,
                    DEFAULT_PROBE_TIMEOUT,
                )
                .await,
            );
        }
        out
    }

    /// Resolve a `HubToNode::McpResult` back to the waiting [`HubMcpBridge`] call.
    pub fn handle_mcp_result(&mut self, res: McpResult) {
        if let Some(tx) = self.pending_mcp.remove(&res.call_id) {
            let _ = tx.send(res);
        }
    }

    /// Poll watched project directories and emit `ProjectFileReport` for any changes.
    pub fn poll_watched_projects(&mut self) -> Vec<ProjectFileReport> {
        let mut changed = Vec::new();
        let roots: Vec<String> = self.watched_projects.keys().cloned().collect();
        for root in roots {
            let report = read_project_file(&root);
            let prev = self.watched_projects.get(&root).cloned().flatten();
            if prev != report.hash {
                self.watched_projects.insert(root, report.hash.clone());
                changed.push(report);
            }
        }
        changed
    }

    /// Execute one [`NodeCommand`] with idempotent deduplication on `cmd.id`.
    pub async fn handle_command(&mut self, cmd: NodeCommand) -> CommandResult {
        if let Some(cached) = self.seen_commands.get(&cmd.id) {
            return CommandResult {
                id: cmd.id,
                outcome: cached.clone(),
            };
        }

        let outcome = self.dispatch_cmd(cmd.cmd).await;
        if self.seen_commands.len() > 1024 {
            self.seen_commands.clear();
        }
        self.seen_commands.insert(cmd.id.clone(), outcome.clone());
        CommandResult {
            id: cmd.id,
            outcome,
        }
    }

    async fn dispatch_cmd(&mut self, cmd: NodeCmd) -> CommandOutcome {
        match cmd {
            NodeCmd::StartSession(start) => self.cmd_start_session(*start).await,
            NodeCmd::Prompt {
                fence,
                input,
                interject,
                bridge,
            } => self.cmd_prompt(fence, input, interject, bridge).await,
            NodeCmd::Cancel { fence } => {
                if let Some(ml) = self.lanes.get(&fence.lane) {
                    let _ = ml.handle.cancel();
                }
                CommandOutcome::Ok
            }
            NodeCmd::Answer { .. } => CommandOutcome::Ok,
            NodeCmd::Release { fence } => {
                if let Some(ml) = self.lanes.remove(&fence.lane) {
                    let lane = ml.lane.lock().await;
                    self.session_refs
                        .insert(fence.lane.clone(), lane.session_id.clone());
                    drop(lane);
                    if let Ok(lane) = Arc::try_unwrap(ml.lane) {
                        lane.into_inner().shutdown().await;
                    }
                }
                CommandOutcome::Ok
            }
            NodeCmd::Compact { fence } => self.cmd_compact(fence).await,
            NodeCmd::OneShot(req) => {
                let Some(patch) = self.config.agents.get(&req.agent.agent).cloned() else {
                    return CommandOutcome::Failed {
                        class: ProtoErrorClass::Other,
                        message: format!("unknown agent `{}`", req.agent.agent),
                    };
                };
                match run_oneshot(&patch, &req, &[], DEFAULT_ONESHOT_TIMEOUT, &Redactor::new())
                    .await
                {
                    Ok(res) => res.into_outcome(),
                    Err(e) => CommandOutcome::Failed {
                        class: e.class.to_protocol(),
                        message: e.message,
                    },
                }
            }
            NodeCmd::SeatGrant(grant) => {
                self.seat.lock().await.grant_seat(grant, Instant::now());
                CommandOutcome::Ok
            }
            NodeCmd::SeatRevoke { epoch } => {
                let reports = self.seat.lock().await.revoke_epoch(epoch);
                let revoked_lanes: HashSet<LaneId> = self
                    .lanes
                    .iter()
                    .filter(|(_, ml)| ml.fence.epoch == Some(epoch))
                    .map(|(id, _)| id.clone())
                    .collect();
                for lane_id in revoked_lanes {
                    if let Some(ml) = self.lanes.remove(&lane_id) {
                        let _ = ml.handle.cancel();
                        if let Ok(lane) = Arc::try_unwrap(ml.lane) {
                            let inner = lane.into_inner();
                            self.session_refs.insert(lane_id, inner.session_id.clone());
                            inner.shutdown().await;
                        }
                    }
                }
                for sr in reports {
                    let _ = self.out_tx.send(NodeFrame::StaleReport(sr));
                }
                CommandOutcome::Ok
            }
            NodeCmd::Probe { agent } => {
                let Some(patch) = self.config.agents.get(&agent.agent).cloned() else {
                    return CommandOutcome::Probe {
                        ok: false,
                        class: Some(ProtoErrorClass::Other),
                    };
                };
                let probe_dir = self.config.cache_dir.join("probe-cwd");
                let _ = std::fs::create_dir_all(&probe_dir);
                let p = probe_acp_agent(
                    agent.agent.0,
                    &patch,
                    &probe_dir,
                    self.config.headless,
                    DEFAULT_PROBE_TIMEOUT,
                )
                .await;
                let class = if p.ready {
                    None
                } else {
                    let msg = p.reason.as_deref().unwrap_or("");
                    Some(crate::acp::classify(None, msg, None).to_protocol())
                };
                CommandOutcome::Probe { ok: p.ready, class }
            }
            NodeCmd::Drain { .. } => {
                self.draining = true;
                CommandOutcome::Ok
            }
            NodeCmd::RunCommand {
                fence,
                command,
                cwd,
            } => self.cmd_run_command(fence, &command, &cwd).await,
            NodeCmd::WorktreeRemove { path } => match remove_worktree(Path::new(&path)) {
                Ok(()) => CommandOutcome::Ok,
                Err(e) => CommandOutcome::Failed {
                    class: ProtoErrorClass::Other,
                    message: e.to_string(),
                },
            },
            NodeCmd::GitDiff(req) => match compute_git_diff(&req) {
                Ok(diff) => CommandOutcome::Diff(diff),
                Err(e) => CommandOutcome::Failed {
                    class: ProtoErrorClass::Other,
                    message: e.to_string(),
                },
            },
            NodeCmd::ProjectWatch { root_path } => {
                let report = read_project_file(&root_path);
                self.watched_projects.insert(root_path, report.hash.clone());
                CommandOutcome::ProjectFile(report)
            }
            NodeCmd::ProjectUnwatch { root_path } => {
                self.watched_projects.remove(&root_path);
                CommandOutcome::Ok
            }
            NodeCmd::RulesSync(rules) => sync_managed_rules(&self.config.home_dir, &rules),
        }
    }

    async fn cmd_start_session(&mut self, start: StartSession) -> CommandOutcome {
        if self.draining {
            return CommandOutcome::Rejected {
                reason: "node is draining".into(),
            };
        }
        let is_seat = start.fence.epoch.is_some();
        if let Err(e) =
            self.seat
                .lock()
                .await
                .can_start_turn(is_seat, start.fence.epoch, Instant::now())
        {
            return CommandOutcome::Rejected {
                reason: e.to_string(),
            };
        }
        let Some(patch) = self.config.agents.get(&start.agent.agent).cloned() else {
            return CommandOutcome::Failed {
                class: ProtoErrorClass::Other,
                message: format!("unknown agent `{}`", start.agent.agent),
            };
        };

        let cwd = match prepare_workdir(&start.workdir, &self.config.cache_dir, &start.fence.lane.0)
        {
            Ok(p) => p,
            Err(e) => {
                return CommandOutcome::Failed {
                    class: ProtoErrorClass::Other,
                    message: e.to_string(),
                };
            }
        };

        let redactor = Redactor::new().with_secret(start.bridge.token.0.clone());

        #[cfg(unix)]
        let (bridge_opt, mcp_servers) = match HubMcpBridge::start(
            &self.config.node_exe,
            start.bridge.token.clone(),
            self.mcp_tx.clone(),
            vec![],
        )
        .await
        {
            Ok(b) => {
                let srv = b.mcp_server("untread");
                (Some(b), vec![srv])
            }
            Err(e) => {
                return CommandOutcome::Failed {
                    class: ProtoErrorClass::Other,
                    message: format!("start MCP bridge: {e}"),
                };
            }
        };
        #[cfg(not(unix))]
        let mcp_servers = vec![];

        let rules_text = read_managed_rules_text(&self.config.home_dir);
        let persona = build_session_persona(&start.injection, rules_text.as_deref(), None);
        let spec = SessionSpec {
            cwd: cwd.clone(),
            mcp_servers,
            persona: Some(persona),
        };

        let mut lane = match Lane::connect(patch.clone(), &cwd).await {
            Ok(l) => l,
            Err(e) => {
                return CommandOutcome::Failed {
                    class: e.class.to_protocol(),
                    message: redactor.redact(&e.message),
                };
            }
        };

        let mut resumed = false;
        let resume_target = start
            .resume
            .clone()
            .or_else(|| self.session_refs.get(&start.fence.lane).cloned());
        if let Some(ref sid) = resume_target
            && ((lane.caps.resume && lane.resume_session(sid, &spec).await.is_ok())
                || (lane.caps.load && lane.load_session(sid, &spec).await.is_ok()))
        {
            resumed = true;
        }
        if !resumed && let Err(e) = lane.new_session(&spec).await {
            lane.shutdown().await;
            return CommandOutcome::Failed {
                class: e.class.to_protocol(),
                message: redactor.redact(&e.message),
            };
        }

        let _ = lane.apply_session_mode(start.mode).await;
        let _ = lane.apply_model(start.agent.model.as_deref()).await;

        let initial_policy = match start.mode {
            SessionMode::Widest => PermissionPolicy::AutoAllowAlways,
            SessionMode::ReadOnly => PermissionPolicy::ReadOnly,
        };
        let shared_policy = SharedPermissionPolicy::new(initial_policy);
        let lane_handle = lane.handle();
        let session_ref = lane.session_id.clone();

        let event_seq = Arc::new(AtomicU64::new(1));
        let seq = event_seq.fetch_add(1, Ordering::SeqCst);
        let _ = self.out_tx.send(NodeFrame::Event(AgentEventFrame {
            fence: start.fence.clone(),
            seq,
            ts: now_ms(),
            event: AgentEvent::SessionStarted {
                session_ref: session_ref.clone(),
                resumed,
            },
        }));

        if is_seat {
            self.seat.lock().await.register_lane(ActiveSeatLane {
                fence: start.fence.clone(),
                session_ref: session_ref.clone(),
                busy: true,
                waiting: false,
                handle: Some(lane_handle.clone()),
                permission_policy: shared_policy.clone(),
                repo_path: is_git_repo(&cwd).then(|| cwd.clone()),
                completed_turns: vec![],
                fenced: false,
                next_seq: 100_000,
            });
        }

        let ml = ManagedLane {
            lane: Arc::new(Mutex::new(lane)),
            handle: lane_handle,
            fence: start.fence.clone(),
            mode: start.mode,
            model: start.agent.model.clone(),
            agent_id: start.agent.agent.clone(),
            base_injection: start.injection,
            spec,
            cwd,
            policy: shared_policy,
            turn_seq: 1,
            event_seq,
            #[cfg(unix)]
            bridge: bridge_opt,
            progress: Arc::new(Mutex::new(None)),
        };
        self.lanes.insert(start.fence.lane.clone(), ml);

        // Spawn turn asynchronously so the node event loop keeps pumping MCP calls, Cancel, and Heartbeats.
        self.spawn_turn_on_lane(
            &start.fence.lane.clone(),
            start.fence,
            start.input.text,
            redactor,
        );
        CommandOutcome::Ok
    }

    async fn cmd_prompt(
        &mut self,
        fence: Fence,
        input: ut_protocol::node::TurnInput,
        interject: bool,
        bridge: Option<ut_protocol::node::BridgeGrant>,
    ) -> CommandOutcome {
        if self.draining {
            return CommandOutcome::Rejected {
                reason: "node is draining".into(),
            };
        }
        if interject {
            // Interjection keeps the active run's bridge token (12 §3.2: never upgrades scheduled run).
            let Some(ml) = self.lanes.get(&fence.lane) else {
                return CommandOutcome::Rejected {
                    reason: "no active session for lane".into(),
                };
            };
            let applied = ml.handle.steer(&input.text).await.is_ok();
            let input_id = input
                .inputs
                .first()
                .cloned()
                .unwrap_or_else(|| InputId("interject".into()));
            let seq = ml.event_seq.fetch_add(1, Ordering::SeqCst);
            let _ = self.out_tx.send(NodeFrame::Event(AgentEventFrame {
                fence,
                seq,
                ts: now_ms(),
                event: AgentEvent::InterjectResult {
                    input: input_id,
                    applied,
                },
            }));
            return CommandOutcome::Ok;
        }

        let is_seat = fence.epoch.is_some();
        if let Err(e) = self
            .seat
            .lock()
            .await
            .can_start_turn(is_seat, fence.epoch, Instant::now())
        {
            return CommandOutcome::Rejected {
                reason: e.to_string(),
            };
        }
        let Some(ml) = self.lanes.get_mut(&fence.lane) else {
            return CommandOutcome::Rejected {
                reason: "no active session for lane".into(),
            };
        };

        let mut redactor = Redactor::new();
        if let Some(grant) = bridge {
            redactor.add_secret(grant.token.0.clone());
            #[cfg(unix)]
            if let Some(b) = &ml.bridge {
                b.rotate_token(grant.token);
            }
        }
        ml.fence = fence.clone();
        ml.turn_seq += 1;

        self.spawn_turn_on_lane(&fence.lane.clone(), fence, input.text, redactor);
        CommandOutcome::Ok
    }

    async fn cmd_compact(&mut self, fence: Fence) -> CommandOutcome {
        let Some(ml) = self.lanes.get(&fence.lane) else {
            return CommandOutcome::Rejected {
                reason: "no active session for lane".into(),
            };
        };
        let Some(patch) = self.config.agents.get(&ml.agent_id).cloned() else {
            return CommandOutcome::Failed {
                class: ProtoErrorClass::Other,
                message: format!("unknown agent `{}`", ml.agent_id),
            };
        };
        let rules_text = read_managed_rules_text(&self.config.home_dir);
        let prog = ml.progress.lock().await.clone();
        let mut lane_guard = ml.lane.lock().await;
        match rollover_or_compact(
            &mut lane_guard,
            &ml.base_injection,
            &ml.spec,
            ml.mode,
            ml.model.as_deref(),
            rules_text.as_deref(),
            prog.as_ref(),
            self.config.rollover,
            None,
            true,
            || patch.clone(),
        )
        .await
        {
            Ok(_) => CommandOutcome::Ok,
            Err(e) => CommandOutcome::Failed {
                class: e.class.to_protocol(),
                message: e.message,
            },
        }
    }

    async fn cmd_run_command(&mut self, fence: Fence, command: &str, cwd: &str) -> CommandOutcome {
        let redactor = Redactor::new();
        let output = TokioCommand::new("sh")
            .args(["-c", command])
            .current_dir(cwd)
            .output()
            .await;
        match output {
            Ok(out) => {
                let mut combined = String::from_utf8_lossy(&out.stdout).to_string();
                let stderr = String::from_utf8_lossy(&out.stderr);
                if !stderr.is_empty() {
                    if !combined.is_empty() {
                        combined.push('\n');
                    }
                    combined.push_str(&stderr);
                }
                let safe = redactor.redact(&combined);
                let _ = self.out_tx.send(NodeFrame::Event(AgentEventFrame {
                    fence,
                    seq: 1,
                    ts: now_ms(),
                    event: AgentEvent::CommandOutput {
                        text: safe,
                        exit_code: out.status.code(),
                    },
                }));
                CommandOutcome::Ok
            }
            Err(e) => CommandOutcome::Failed {
                class: ProtoErrorClass::Other,
                message: e.to_string(),
            },
        }
    }

    fn spawn_turn_on_lane(
        &self,
        lane_id: &LaneId,
        fence: Fence,
        prompt_text: String,
        redactor: Redactor,
    ) {
        let Some(ml) = self.lanes.get(lane_id) else {
            return;
        };
        let Some(patch) = self.config.agents.get(&ml.agent_id).cloned() else {
            return;
        };
        let lane_arc = ml.lane.clone();
        let spec = ml.spec.clone();
        let mode = ml.mode;
        let model = ml.model.clone();
        let base_injection = ml.base_injection.clone();
        let cwd = ml.cwd.clone();
        let policy = ml.policy.clone();
        let turn_seq = ml.turn_seq;
        let event_seq = ml.event_seq.clone();
        let progress_arc = ml.progress.clone();
        let supervisor_cfg = self.config.supervisor.clone();
        let rollover_cfg = self.config.rollover;
        let home_dir = self.config.home_dir.clone();
        let out_tx = self.out_tx.clone();
        let seat_arc = self.seat.clone();
        let lane_id = lane_id.clone();

        tokio::spawn(async move {
            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<AgentEvent>();
            // Forward streamed events in real time to `out_tx`.
            let out_fwd = out_tx.clone();
            let fence_fwd = fence.clone();
            let seq_fwd = event_seq.clone();
            let fwd_task = tokio::spawn(async move {
                while let Some(ev) = ev_rx.recv().await {
                    let seq = seq_fwd.fetch_add(1, Ordering::SeqCst);
                    let _ = out_fwd.send(NodeFrame::Event(AgentEventFrame {
                        fence: fence_fwd.clone(),
                        seq,
                        ts: now_ms(),
                        event: ev,
                    }));
                }
            });

            let supervisor = TurnSupervisor::new(supervisor_cfg);
            let mut lane_guard = lane_arc.lock().await;
            let outcome = supervisor
                .run_turn(
                    &mut lane_guard,
                    &spec,
                    mode,
                    model.as_deref(),
                    &prompt_text,
                    &policy,
                    Some(&ev_tx),
                    &redactor,
                    || patch.clone(),
                )
                .await;
            drop(ev_tx);
            let _ = fwd_task.await;

            let (stop_reason, summary_text) = match &outcome {
                SupervisedOutcome::Completed { outcome: o, .. } => {
                    let sr = match o.stop_reason.as_deref() {
                        Some("cancelled") => StopReason::Cancelled,
                        Some("max_tokens") => StopReason::MaxTokens,
                        Some("refusal") => StopReason::Refusal,
                        _ => StopReason::EndTurn,
                    };
                    (sr, o.text.clone())
                }
                SupervisedOutcome::FallbackRecommended { .. }
                | SupervisedOutcome::QuotaWait { .. }
                | SupervisedOutcome::EscalateCard { .. }
                | SupervisedOutcome::Failed { .. } => (StopReason::Error, String::new()),
            };

            let snapshot = if is_git_repo(&cwd) {
                create_turn_snapshot(&cwd, &lane_id.0, fence.epoch.unwrap_or(0), turn_seq).ok()
            } else {
                None
            };
            let head = inspect_head_state(&cwd);

            let last_stop = match stop_reason {
                StopReason::MaxTokens => Some("max_tokens"),
                _ => Some("end_turn"),
            };
            let rules_text = read_managed_rules_text(&home_dir);
            let prog = progress_arc.lock().await.clone();
            let _ = rollover_or_compact(
                &mut lane_guard,
                &base_injection,
                &spec,
                mode,
                model.as_deref(),
                rules_text.as_deref(),
                prog.as_ref(),
                rollover_cfg,
                last_stop,
                false,
                || patch.clone(),
            )
            .await;
            drop(lane_guard);

            let seq = event_seq.fetch_add(1, Ordering::SeqCst);
            let _ = out_tx.send(NodeFrame::Event(AgentEventFrame {
                fence: fence.clone(),
                seq,
                ts: now_ms(),
                event: AgentEvent::TurnEnded {
                    stop_reason,
                    snapshot,
                    head,
                },
            }));

            if fence.epoch.is_some() && stop_reason == StopReason::EndTurn {
                let short_summary: String = summary_text.chars().take(200).collect();
                seat_arc
                    .lock()
                    .await
                    .record_completed_turn(&lane_id, fence.run, short_summary);
            }
        });
    }

    /// Run the duplex `/node/v1` event loop on an authenticated [`RelayLink`] until closed or
    /// `shutdown_rx` signals stop.
    pub async fn run_loop(
        &mut self,
        link: &mut RelayLink,
        welcome: NodeWelcome,
        mut shutdown_rx: oneshot::Receiver<()>,
    ) -> Result<(), LinkError> {
        let initial_epoch = welcome.seat.as_ref().map_or(0, |s| s.epoch);
        let _ = self.seat.lock().await.on_reconnect(
            welcome.lease_ms,
            initial_epoch,
            welcome.seat,
            Instant::now(),
        );

        let mut out_rx = self
            .out_rx
            .take()
            .expect("run_loop called with active out_rx");
        #[cfg(unix)]
        let mut mcp_rx = self
            .mcp_rx
            .take()
            .expect("run_loop called with active mcp_rx");

        let hb_ms = u64::from(welcome.heartbeat_ms.max(100));
        let mut hb_tick = tokio::time::interval(Duration::from_millis(hb_ms));
        hb_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut watch_tick = tokio::time::interval(Duration::from_secs(2));
        watch_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let result = loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    break Ok(());
                }
                _ = hb_tick.tick() => {
                    let sessions = {
                        let mut seat = self.seat.lock().await;
                        let _ = seat.check_lease(Instant::now());
                        seat.live_sessions()
                    };
                    let hb = NodeFrame::Heartbeat(ut_protocol::node::Heartbeat {
                        ts: now_ms(),
                        sessions,
                    });
                    if let Err(e) = link.send_frame(&hb).await {
                        self.seat.lock().await.on_disconnect();
                        break Err(e);
                    }
                }
                _ = watch_tick.tick() => {
                    let mut failed = None;
                    for report in self.poll_watched_projects() {
                        if let Err(e) = link.send_frame(&NodeFrame::ProjectFile(report)).await {
                            self.seat.lock().await.on_disconnect();
                            failed = Some(e);
                            break;
                        }
                    }
                    if let Some(e) = failed {
                        break Err(e);
                    }
                }
                Some(frame) = out_rx.recv() => {
                    if let Err(e) = link.send_frame(&frame).await {
                        self.seat.lock().await.on_disconnect();
                        break Err(e);
                    }
                }
                Some(fwd) = recv_mcp(&mut mcp_rx) => {
                    if fwd.call.tool == "untread.progress_update" || fwd.call.tool == "progress_update" {
                        for ml in self.lanes.values() {
                            let mut guard = ml.progress.lock().await;
                            let rec = guard.get_or_insert_with(|| {
                                ProgressRecord::new(ml.fence.lane.clone(), "", "", "", "")
                            });
                            rec.apply_mcp_args(&fwd.call.args);
                        }
                    }
                    self.pending_mcp.insert(fwd.call.call_id.clone(), fwd.reply);
                    if let Err(e) = link.send_frame(&NodeFrame::McpCall(fwd.call)).await {
                        self.seat.lock().await.on_disconnect();
                        break Err(e);
                    }
                }
                inbound = link.recv_frame() => {
                    match inbound {
                        Ok(None) => {
                            self.seat.lock().await.on_disconnect();
                            break Ok(());
                        }
                        Ok(Some(IncomingHubFrame::Unknown { .. })) => {}
                        Ok(Some(IncomingHubFrame::Known(frame))) => {
                            match frame {
                                HubToNode::HeartbeatAck { epoch, .. } => {
                                    let outcome = self.seat.lock().await.on_heartbeat_ack(epoch, Instant::now());
                                    if let AckOutcome::EpochRevoked { stale_reports, .. } = outcome {
                                        for sr in stale_reports {
                                            let _ = link.send_frame(&NodeFrame::StaleReport(sr)).await;
                                        }
                                    }
                                }
                                HubToNode::Command(cmd) => {
                                    let res = self.handle_command(cmd).await;
                                    while let Ok(ev) = out_rx.try_recv() {
                                        let _ = link.send_frame(&ev).await;
                                    }
                                    if let Err(e) = link.send_frame(&NodeFrame::Result(res)).await {
                                        self.seat.lock().await.on_disconnect();
                                        break Err(e);
                                    }
                                }
                                HubToNode::McpResult(res) => {
                                    self.handle_mcp_result(res);
                                }
                                HubToNode::Refused(r) => {
                                    self.seat.lock().await.on_disconnect();
                                    break Err(LinkError::Refused(r));
                                }
                                HubToNode::Challenge(_)
                                | HubToNode::Welcome(_)
                                | HubToNode::PairResult(_)
                                | HubToNode::Blob(_)
                                | HubToNode::BlobAck { .. } => {}
                            }
                        }
                        Err(e) => {
                            self.seat.lock().await.on_disconnect();
                            break Err(e);
                        }
                    }
                }
            }
        };

        self.out_rx = Some(out_rx);
        #[cfg(unix)]
        {
            self.mcp_rx = Some(mcp_rx);
        }
        result
    }
}

#[cfg(unix)]
async fn recv_mcp(rx: &mut mpsc::UnboundedReceiver<ForwardedMcpCall>) -> Option<ForwardedMcpCall> {
    rx.recv().await
}

/// Read `<root_path>/ut-project.yaml`, enforcing the 1 MiB size ceiling and computing SHA-256.
pub fn read_project_file(root_path: &str) -> ProjectFileReport {
    let config_path = Path::new(root_path).join("ut-project.yaml");
    if !config_path.exists() {
        return ProjectFileReport {
            root_path: root_path.to_string(),
            config_path: None,
            hash: None,
            text: None,
            error: None,
        };
    }
    let display = config_path.display().to_string();
    match std::fs::metadata(&config_path) {
        Ok(meta) if meta.len() > MAX_PROJECT_FILE_BYTES => {
            return ProjectFileReport {
                root_path: root_path.to_string(),
                config_path: Some(display),
                hash: None,
                text: None,
                error: Some(format!(
                    "ut-project.yaml exceeds 1 MiB limit ({} bytes)",
                    meta.len()
                )),
            };
        }
        Err(e) => {
            return ProjectFileReport {
                root_path: root_path.to_string(),
                config_path: Some(display),
                hash: None,
                text: None,
                error: Some(e.to_string()),
            };
        }
        Ok(_) => {}
    }

    match std::fs::read_to_string(&config_path) {
        Ok(text) => {
            let mut h = Sha256::new();
            h.update(text.as_bytes());
            let hash: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
            ProjectFileReport {
                root_path: root_path.to_string(),
                config_path: Some(display),
                hash: Some(hash),
                text: Some(text),
                error: None,
            }
        }
        Err(e) => ProjectFileReport {
            root_path: root_path.to_string(),
            config_path: Some(display),
            hash: None,
            text: None,
            error: Some(e.to_string()),
        },
    }
}

fn now_ms() -> TsMs {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as TsMs)
        .unwrap_or(0)
}
