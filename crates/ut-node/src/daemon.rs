//! `/node/v1` node runtime & command dispatcher (`ut-node` ↔ `ut-hub` via `ut-relay`).
//!
//! Wires every `NodeCmd` variant to the concrete modules:
//! - Long-running commands (`StartSession`, `OneShot`, `Probe`, `RunCommand`, `Compact`, `Release`,
//!   `GitDiff`, `WorktreeRemove`) run on spawned tasks and deliver `NodeFrame::Result` over `out_tx`,
//!   so `run_loop` never blocks heartbeats, `McpCall`/`McpResult`, `Cancel`, mid-turn `interject`,
//!   or `SeatRevoke`.
//! - An independent lease-watcher task ticks `SeatController::check_lease` even while the relay
//!   link is disconnected (Invariant S3).
//! - `StartSession(ReadOnly)` enforces `AgentPatch::for_read_only()` and fails loudly on mode-switch
//!   failure; `OneShot` enforces `AgentPatch::for_one_shot()` and passes received `Blob` payloads.
//! - `HubMcpBridge` tags calls per lane and only mirrors confirmed `progress_update` / `progress_get`
//!   results after hub validation; bridge tokens rotate strictly when the new run begins and are
//!   cleared when a run ends (12 §3.2).
//! - Lane swaps (supervisor reconnect / §4.7 rollover) immediately update the live `LaneHandle`,
//!   `SeatController` handle, `session_refs`, child PID, and emit `AgentEvent::SessionStarted`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::process::Command as TokioCommand;
use tokio::sync::{Mutex as TokioMutex, Notify, mpsc, oneshot, watch};
use ut_protocol::PROTOCOL_VERSION;
use ut_protocol::api::types::{
    AgentId, AgentProbe, BlobRef, ChannelHello, Epoch, ErrorClass as ProtoErrorClass, HubId,
    InputId, LaneId, SecretToken, TsMs,
};
use ut_protocol::node::{
    AgentEvent, AgentEventFrame, CommandOutcome, CommandResult, Fence, HubToNode, LiveSession,
    ManagedRules, McpResult, NodeCmd, NodeCommand, NodeFrame, NodeHello, NodeWelcome,
    ProjectFileReport, SessionMode, StartSession, StopReason,
};

use crate::acp::patch::AgentPatch;
use crate::acp::session::{
    Lane, LaneHandle, PermissionPolicy, SessionSpec, SharedPermissionPolicy,
};
use crate::attachments::{AttachmentDir, build_prompt, image_capable};
#[cfg(unix)]
use crate::bridge::{ForwardedMcpCall, HubMcpBridge};
use crate::command_cache::CommandCache;
use crate::git_ops::{
    capture_workspace_snapshot_async, compute_git_diff_async, create_turn_snapshot_async,
    diff_workspace_snapshots_async, inspect_head_state_async, is_git_repo, is_scratch_dir,
    next_snapshot_seq_async, prepare_workdir_async, remove_lane_scratch_dir, remove_worktree_async,
    restore_snapshot_with_backup_async, sweep_scratch_dirs,
};
use crate::journal::{EventJournal, Resend};
use crate::oneshot::{DEFAULT_ONESHOT_TIMEOUT, run_oneshot};
use crate::probes::{ProbeBook, ProbeOptions};
use crate::progress::{ProgressRecord, RolloverConfig, rollover_or_compact_with_hook};
use crate::redact::Redactor;
use crate::relay_link::{BlobReceiver, IncomingHubFrame, LinkError, RelayLink};
use crate::rules::{
    D23_READ_ONLY_AUDIT_SUFFIX, build_session_persona, read_current_rules_hash,
    read_managed_rules_text, sync_managed_rules,
};
use crate::seat::{
    AckOutcome, ActiveSeatLane, DEFAULT_LEASE_MS, FenceError, ReconnectOutcome, SeatController,
    populate_stale_git_info_async,
};
use crate::supervisor::{SupervisedOutcome, SupervisorConfig, TurnControl, TurnSupervisor};
use crate::version::{ExternalPinStore, build_version_report, probe_acp_agent};
use agent_client_protocol::v1::schema::{ContentBlock, McpServer, McpServerStdio};

/// Maximum size of a `ut-project.yaml` file accepted by `ProjectWatch` (1 MiB, per `ut-protocol`).
const MAX_PROJECT_FILE_BYTES: u64 = 1024 * 1024;
/// Default timeout for `NodeCmd::RunCommand`.
pub const DEFAULT_RUN_COMMAND_TIMEOUT: Duration = Duration::from_secs(300);
/// Default output byte ceiling for `NodeCmd::RunCommand` (256 KiB).
pub const DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES: usize = 256 * 1024;

/// Opt-in stdio Browser MCP server configuration for `ut-node` (S3, 12 §9.1).
///
/// Strictly OFF by default (new host capabilities require explicit owner opt-in); never injected
/// into `SessionMode::ReadOnly` or one-shot light roles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserMcpConfig {
    pub name: String,
    pub command: PathBuf,
    pub args: Vec<String>,
}

impl BrowserMcpConfig {
    /// Builds an ACP `McpServer::Stdio` entry only when BOTH `mode` and `lane` permit browser
    /// automation: rejects `ReadOnly` sessions and any shared/external Feishu group or non-owner
    /// DM lane (`feishu:chat:*`, `feishu:dm:<other>`, unknown lanes).
    pub fn to_acp_server(&self, mode: SessionMode, lane: &LaneId) -> Option<McpServer> {
        use ut_protocol::api::policy::{
            ACTION_LANE_PREFIX, MAIN_LANE_ID, OWNER_DM_LANE_ID, TASK_LANE_PREFIX,
            THREAD_LANE_PREFIX,
        };
        if mode == SessionMode::ReadOnly {
            return None;
        }
        let id = lane.0.as_str();
        let owner_lane = id == MAIN_LANE_ID
            || id == OWNER_DM_LANE_ID
            || id.starts_with(THREAD_LANE_PREFIX)
            || id.starts_with(TASK_LANE_PREFIX)
            || id.starts_with(ACTION_LANE_PREFIX);
        if !owner_lane {
            return None;
        }
        let name = if self.name.trim().is_empty() {
            "browser".to_owned()
        } else {
            self.name.trim().to_owned()
        };
        Some(McpServer::Stdio(
            McpServerStdio::new(name, self.command.clone()).args(self.args.clone()),
        ))
    }
}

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
    /// Timeout for `NodeCmd::RunCommand` (default 300s).
    pub run_command_timeout: Duration,
    /// Output byte cap for `NodeCmd::RunCommand` (default 256 KiB; 0 uses default).
    pub run_command_max_output_bytes: usize,
    /// Whether `run_loop` spawns agent probes + `Probes`/`Version` reporting right after `Welcome`, and
    /// failed probes are retried in the background ([`crate::probes`]).
    pub probe_on_connect: bool,
    /// Probe budget, retry backoff and reuse window.
    pub probe: ProbeOptions,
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

/// Dedup key for hub commands: the id and a hash of the command body. A resend is the same id with
/// the same body; the same id with another body is a new command. A hub that restarts numbers its
/// ids again, and a node that outlived it used to answer the new command from its cache without
/// running it (live test 12-10 F1: the first turn was "accepted", never started, then dropped).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CommandKey {
    id: String,
    body: [u8; 32],
}

impl CommandKey {
    fn of(cmd: &NodeCommand) -> Self {
        let json = serde_json::to_vec(&cmd.cmd).unwrap_or_default();
        Self {
            id: cmd.id.clone(),
            body: Sha256::digest(&json).into(),
        }
    }
}

struct ManagedLane {
    lane: Arc<TokioMutex<Option<Lane>>>,
    handle: Arc<StdRwLock<LaneHandle>>,
    child_pid: Arc<AtomicU32>,
    fence: Arc<StdMutex<Fence>>,
    mode: SessionMode,
    agent_spec: Arc<StdMutex<ut_protocol::api::types::AgentSpec>>,
    agent_id: AgentId,
    base_injection: ut_protocol::node::Injection,
    spec: SessionSpec,
    cwd: PathBuf,
    policy: SharedPermissionPolicy,
    turn_seq: Arc<AtomicU64>,
    event_seq: Arc<AtomicU64>,
    turn_running: Arc<AtomicBool>,
    /// Monotonic generation for turns on this `ManagedLane` so an older turn's cleanup never clears
    /// a newer turn's `active_control`.
    turn_gen: Arc<AtomicU64>,
    active_control: Arc<StdMutex<Option<(u64, TurnControl)>>>,
    #[cfg(unix)]
    bridge: Arc<StdMutex<Option<HubMcpBridge>>>,
    progress: Arc<StdMutex<Option<ProgressRecord>>>,
    /// Opened by `WarmSession`: no run bound yet. The first `Prompt` binds its run and clears it.
    warm: Arc<AtomicBool>,
    /// `SessionStarted` of a warm session, held back until a run is bound: a warm session has no run
    /// on the hub, so an event under its placeholder fence would be dropped as stale (and stop it).
    pending_started: Arc<StdMutex<Option<(String, bool)>>>,
    /// Where this session's turn attachments are written; removed with the session.
    attachments: AttachmentDir,
    /// The agent's `initialize` said it takes image content blocks.
    prompt_images: bool,
}

impl ManagedLane {
    /// Attachment notes (and image blocks) for one turn's prompt.
    fn turn_prompt(
        &self,
        text: &str,
        blobs: Vec<Vec<u8>>,
    ) -> Result<(String, Vec<ContentBlock>), String> {
        if blobs.is_empty() {
            return Ok((text.to_string(), Vec::new()));
        }
        let files = self
            .attachments
            .materialize(blobs)
            .map_err(|e| format!("write attachments: {e}"))?;
        Ok(build_prompt(text, &files, self.prompt_images))
    }

    fn current_handle(&self) -> LaneHandle {
        self.handle
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn update_from_lane(&self, new_lane: &Lane) {
        // A rollover creates a new ACP session. Any responder left in the old registry belongs to
        // that old session and must be cancelled before the handle is replaced.
        self.current_handle().clear_waits();
        if let Ok(mut h) = self.handle.write() {
            *h = new_lane.handle();
        }
        self.child_pid
            .store(new_lane.pid().unwrap_or(0), Ordering::SeqCst);
    }

    fn current_fence(&self) -> Fence {
        self.fence.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn current_agent(&self) -> ut_protocol::api::types::AgentSpec {
        self.agent_spec
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn stop_bridge(&self) {
        #[cfg(unix)]
        if let Some(b) = self.bridge.lock().unwrap_or_else(|p| p.into_inner()).take() {
            b.clear_token();
            b.stop();
        }
    }

    fn clear_bridge_token(&self) {
        #[cfg(unix)]
        if let Some(ref b) = *self.bridge.lock().unwrap_or_else(|p| p.into_inner()) {
            b.clear_token();
        }
    }

    fn rotate_bridge_token(&self, token: SecretToken) {
        #[cfg(unix)]
        if let Some(ref b) = *self.bridge.lock().unwrap_or_else(|p| p.into_inner()) {
            b.rotate_token(token);
        }
        #[cfg(not(unix))]
        let _ = token;
    }

    fn signal_cancel(&self) {
        if let Some((_, ref ctrl)) = *self
            .active_control
            .lock()
            .unwrap_or_else(|p| p.into_inner())
        {
            ctrl.cancel();
        }
        let _ = self.current_handle().cancel();
    }

    fn signal_fence(&self) {
        if let Some((_, ref ctrl)) = *self
            .active_control
            .lock()
            .unwrap_or_else(|p| p.into_inner())
        {
            ctrl.fence();
        }
        let _ = self.current_handle().cancel();
    }

    async fn shutdown_lane(&self) {
        self.stop_bridge();
        let acquired = tokio::time::timeout(Duration::from_secs(3), self.lane.lock()).await;
        match acquired {
            Ok(mut guard) => {
                if let Some(lane) = guard.take() {
                    lane.shutdown().await;
                }
            }
            Err(_) => {
                let pid = self.child_pid.load(Ordering::SeqCst);
                if pid > 0 {
                    kill_pid_group(pid);
                }
            }
        }
    }
}

/// Handle registered inline when `StartSession` arrives, so `Cancel` / `SeatRevoke` arriving
/// during the 2-3s spawn + `session/new` window immediately aborts startup and kills any child.
#[derive(Clone)]
struct StartingHandle {
    id: u64,
    epoch: Option<Epoch>,
    cancelled: Arc<AtomicBool>,
    revoked: Arc<AtomicBool>,
    notify: Arc<Notify>,
    child_pid: Arc<AtomicU32>,
}

impl StartingHandle {
    fn new(id: u64, epoch: Option<Epoch>) -> Self {
        Self {
            id,
            epoch,
            cancelled: Arc::new(AtomicBool::new(false)),
            revoked: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
            child_pid: Arc::new(AtomicU32::new(0)),
        }
    }

    fn is_aborted(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst) || self.revoked.load(Ordering::SeqCst)
    }

    fn abort_reason(&self) -> &'static str {
        if self.revoked.load(Ordering::SeqCst) {
            "seat revoked before session started"
        } else {
            "cancelled before session started"
        }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
        let pid = self.child_pid.load(Ordering::SeqCst);
        if pid > 0 {
            kill_pid_group(pid);
        }
    }

    fn revoke(&self) {
        self.revoked.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
        let pid = self.child_pid.load(Ordering::SeqCst);
        if pid > 0 {
            kill_pid_group(pid);
        }
    }

    async fn run_cancellable<T, F: std::future::Future<Output = T>>(&self, fut: F) -> Option<T> {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_aborted() {
            return None;
        }
        tokio::select! {
            biased;
            _ = &mut notified => None,
            v = fut => {
                if self.is_aborted() {
                    None
                } else {
                    Some(v)
                }
            }
        }
    }
}

/// Active `NodeCmd::RunCommand` tracked so `Cancel`, `SeatRevoke`, and `shutdown_all` kill its group.
#[derive(Clone)]
struct RunningCommand {
    id: u64,
    lane: LaneId,
    epoch: Option<Epoch>,
    pid: Arc<AtomicU32>,
    cancelled: Arc<AtomicBool>,
    fenced: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl RunningCommand {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
        let pid = self.pid.load(Ordering::SeqCst);
        if pid > 0 {
            kill_pid_group(pid);
        }
    }

    fn fence(&self) {
        self.fenced.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
        let pid = self.pid.load(Ordering::SeqCst);
        if pid > 0 {
            kill_pid_group(pid);
        }
    }
}

struct PendingMcp {
    lane: LaneId,
    tool: String,
    args: serde_json::Value,
    reply: oneshot::Sender<McpResult>,
}

struct RulesSyncJob {
    seq: u64,
    rules: ManagedRules,
    reply: oneshot::Sender<CommandOutcome>,
}

/// Command state reserved or detached inline in arrival order before spawning async work.
enum PreparedDispatch {
    StartSession {
        start: Box<StartSession>,
        starting: StartingHandle,
        required_rules_seq: u64,
        /// `WarmSession`: open the session, run no turn.
        warm: bool,
    },
    Release {
        lane: LaneId,
        detached_lane: Option<Arc<ManagedLane>>,
    },
    RunCommand {
        fence: Fence,
        command: String,
        cwd: String,
        handle: RunningCommand,
    },
    RulesSync {
        done_rx: oneshot::Receiver<CommandOutcome>,
    },
    Other(NodeCmd),
}

/// Which of the two session-opening commands `prepare_command_inline` got.
enum CmdKind {
    Warm,
    Other,
}

struct RuntimeInner {
    config: NodeConfig,
    seat: Arc<StdMutex<SeatController>>,
    pins: Arc<StdMutex<ExternalPinStore>>,
    /// Last probe result per agent and the retry schedule.
    probe_book: Arc<StdMutex<ProbeBook>>,
    /// One probe pass at a time (connect pass, retries, `NodeCmd::Probe`).
    probe_gate: Arc<TokioMutex<()>>,
    /// Wakes the retry loop when the schedule changes.
    probe_wake: Arc<Notify>,
    lanes: Arc<StdMutex<HashMap<LaneId, Arc<ManagedLane>>>>,
    starting_lanes: Arc<StdMutex<HashMap<LaneId, StartingHandle>>>,
    running_commands: Arc<StdMutex<Vec<RunningCommand>>>,
    command_seqs: Arc<StdMutex<HashMap<LaneId, Arc<AtomicU64>>>>,
    next_op_id: Arc<AtomicU64>,
    rules_seq: Arc<AtomicU64>,
    rules_done_rx: watch::Receiver<u64>,
    rules_sync_tx: mpsc::UnboundedSender<RulesSyncJob>,
    session_refs: Arc<StdMutex<HashMap<LaneId, String>>>,
    /// Answers by [`CommandKey`]: a resend gets the same answer, never runs twice. Bounded by age
    /// and count ([`CommandCache`]).
    seen_commands: Arc<StdMutex<CommandCache<CommandKey, CommandOutcome>>>,
    in_flight_commands: Arc<StdMutex<HashSet<CommandKey>>>,
    watched_projects: Arc<StdMutex<HashMap<String, Option<String>>>>,
    draining: Arc<AtomicBool>,
    drain_deadline_ms: Arc<AtomicU64>,
    drain_timed_out: Arc<AtomicBool>,
    pending_mcp: Arc<StdMutex<HashMap<String, PendingMcp>>>,
    blob_in_flight: Arc<StdMutex<HashMap<BlobRef, BlobReceiver>>>,
    /// Events written to a link and not yet confirmed by a hub cursor; outlives each link.
    journal: Arc<StdMutex<EventJournal>>,
    received_blobs: Arc<StdMutex<HashMap<BlobRef, NamedTempFile>>>,
    out_tx: mpsc::UnboundedSender<NodeFrame>,
    browser_mcp: Arc<StdRwLock<Option<BrowserMcpConfig>>>,
    #[cfg(unix)]
    mcp_tx: mpsc::UnboundedSender<ForwardedMcpCall>,
}

impl RuntimeInner {
    fn update_drain_state(&self, now: TsMs) {
        if !self.draining.load(Ordering::SeqCst) {
            return;
        }
        let deadline = self.drain_deadline_ms.load(Ordering::SeqCst);
        if deadline > 0 && now as u64 >= deadline {
            self.drain_timed_out.store(true, Ordering::SeqCst);
        }
    }

    #[cfg(test)]
    fn drain_timed_out(&self) -> bool {
        self.drain_timed_out.load(Ordering::SeqCst)
    }

    /// Emit an `AgentEventFrame` respecting seat fencing and epoch validity (S2/S3/S9):
    /// - Old-epoch / revoked-seat events are dropped silently.
    /// - Events generated while disconnected, lease-expired, or fenced (including `AwaitingEpoch`)
    ///   are buffered in `SeatController` until epoch continuity is confirmed.
    fn emit_event(&self, mut frame: AgentEventFrame) {
        let mut seat = self.seat.lock().unwrap_or_else(|p| p.into_inner());
        let is_seat = frame.fence.epoch.is_some();
        if let Some(ep) = frame.fence.epoch
            && seat.epoch_seen().is_some_and(|seen| seen > ep)
        {
            return;
        }
        // Numbered here, under the seat lock and in send order, whatever `seq` the caller used: the
        // hub accepts only `last + 1`, so the cursor in `runs` names exactly what it is missing.
        // Only events that go out or into the buffer get a number (a numbered event that is never
        // sent is a gap nobody can fill).
        match seat.can_start_turn(is_seat, frame.fence.epoch, Instant::now()) {
            Ok(()) => {
                seat.stamp(&mut frame);
                drop(seat);
                let _ = self.out_tx.send(NodeFrame::Event(frame));
            }
            Err(FenceError::NoSeat | FenceError::EpochMismatch { .. }) => {
                // Seat was revoked or epoch advanced: drop old-epoch event silently (S2/S9).
            }
            Err(
                FenceError::Disconnected | FenceError::LeaseExpired { .. } | FenceError::Fenced,
            ) => {
                seat.stamp(&mut frame);
                seat.buffer_event(frame);
            }
        }
    }

    /// Probe every configured agent now; returns the full list.
    async fn probe_all_agents(&self) -> Vec<AgentProbe> {
        let mut ids: Vec<AgentId> = self.config.agents.keys().cloned().collect();
        ids.sort();
        self.probe_agents(&ids).await;
        self.probe_list()
    }

    fn probe_list(&self) -> Vec<AgentProbe> {
        self.probe_book
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .list()
    }

    /// Probe `ids` one after another (never two passes at once) and record the results. Returns them.
    async fn probe_agents(&self, ids: &[AgentId]) -> Vec<AgentProbe> {
        let _gate = self.probe_gate.lock().await;
        let probe_dir = self.config.cache_dir.join("probe-cwd");
        let _ = std::fs::create_dir_all(&probe_dir);
        let mut out = Vec::new();
        for id in ids {
            let Some(patch) = self.config.agents.get(id) else {
                continue;
            };
            let p = probe_acp_agent(
                id.0.clone(),
                patch,
                &probe_dir,
                self.config.headless,
                self.config.probe.budget,
            )
            .await;
            if p.ready {
                tracing::info!(agent = %id.0, "agent probe passed");
            } else {
                tracing::warn!(agent = %id.0, reason = p.reason.as_deref().unwrap_or(""), "agent probe failed");
            }
            self.record_probe_in_pins(&p, &patch.program);
            self.probe_book
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .record(p.clone(), Instant::now(), &self.config.probe);
            out.push(p);
        }
        self.probe_wake.notify_one();
        out
    }

    /// Send the full probe list and the version report to the hub.
    fn report_probes(&self) {
        let _ = self.out_tx.send(NodeFrame::Probes {
            agents: self.probe_list(),
        });
        let _ = self.out_tx.send(self.build_version_frame());
    }

    /// Connect pass: probe what is not known ready and fresh, then report the full list.
    async fn probe_on_connect(&self) {
        let due = self
            .probe_book
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .due_on_connect(
                self.config.agents.keys(),
                Instant::now(),
                &self.config.probe,
            );
        self.probe_agents(&due).await;
        self.report_probes();
    }

    fn record_probe_in_pins(&self, probe: &AgentProbe, program: &Path) {
        let ver = probe
            .version
            .clone()
            .unwrap_or_else(|| "unknown".to_string());
        let pins_path = self.config.cache_dir.join("external-pins.json");
        let mut pins = self.pins.lock().unwrap_or_else(|p| p.into_inner());
        pins.record_probe(
            probe.agent.0.clone(),
            program.to_path_buf(),
            ver,
            probe.ready,
            probe.reason.clone(),
        );
        let _ = pins.save(&pins_path);
    }

    fn build_version_frame(&self) -> NodeFrame {
        let exts = self
            .pins
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .to_external_versions();
        NodeFrame::Version(build_version_report(exts))
    }

    fn poll_watched_projects(&self) -> Vec<ProjectFileReport> {
        let roots: Vec<String> = self
            .watched_projects
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .keys()
            .cloned()
            .collect();
        let mut changed = Vec::new();
        for root in roots {
            let report = read_project_file(&root);
            let mut map = self
                .watched_projects
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let prev = map.get(&root).cloned().flatten();
            if prev != report.hash {
                map.insert(root, report.hash.clone());
                changed.push(report);
            }
        }
        changed
    }

    /// Return every watched project file, used after a relay resume because ProjectFile has no ack.
    fn all_watched_projects(&self) -> Vec<ProjectFileReport> {
        let mut roots: Vec<String> = self
            .watched_projects
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .keys()
            .cloned()
            .collect();
        roots.sort();
        roots
            .into_iter()
            .map(|root| read_project_file(&root))
            .collect()
    }

    fn next_command_seq(&self, lane_id: &LaneId) -> u64 {
        if let Some(ml) = self
            .lanes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(lane_id)
            .cloned()
        {
            return ml.event_seq.fetch_add(1, Ordering::SeqCst);
        }
        let counter = {
            let mut map = self.command_seqs.lock().unwrap_or_else(|p| p.into_inner());
            map.entry(lane_id.clone())
                .or_insert_with(|| Arc::new(AtomicU64::new(1)))
                .clone()
        };
        counter.fetch_add(1, Ordering::SeqCst)
    }

    fn register_starting(&self, lane_id: &LaneId, epoch: Option<Epoch>) -> StartingHandle {
        let id = self.next_op_id.fetch_add(1, Ordering::SeqCst) + 1;
        let handle = StartingHandle::new(id, epoch);
        let prev = self
            .starting_lanes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(lane_id.clone(), handle.clone());
        if let Some(old) = prev {
            old.cancel();
        }
        handle
    }

    fn clear_starting(&self, lane_id: &LaneId, id: u64) {
        let mut map = self
            .starting_lanes
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if map.get(lane_id).is_some_and(|h| h.id == id) {
            map.remove(lane_id);
        }
    }

    fn register_running_command(&self, lane: LaneId, epoch: Option<Epoch>) -> RunningCommand {
        let id = self.next_op_id.fetch_add(1, Ordering::SeqCst) + 1;
        let handle = RunningCommand {
            id,
            lane,
            epoch,
            pid: Arc::new(AtomicU32::new(0)),
            cancelled: Arc::new(AtomicBool::new(false)),
            fenced: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
        };
        self.running_commands
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(handle.clone());
        handle
    }

    fn clear_running_command(&self, id: u64) {
        self.running_commands
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|c| c.id != id);
    }

    /// Synchronously detach and cancel a lane for `NodeCmd::Release` before the next command is
    /// processed so a following `StartSession` on the same lane can never be aborted by an older
    /// `Release`'s async shutdown task.
    fn detach_lane_for_release(&self, lane_id: &LaneId) -> Option<Arc<ManagedLane>> {
        if let Some(h) = self
            .starting_lanes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(lane_id)
        {
            h.cancel();
        }
        let cmds: Vec<RunningCommand> = self
            .running_commands
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|c| &c.lane == lane_id)
            .cloned()
            .collect();
        for c in cmds {
            c.cancel();
        }
        let ml = self
            .lanes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(lane_id);
        self.seat
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove_lane(lane_id);
        if let Some(ref ml) = ml {
            // Inline, not after the async shutdown (R3-L2): a `StartSession` right behind the Release
            // must already see this session to resume it.
            self.remember_session(lane_id, ml);
            ml.signal_cancel();
            ml.stop_bridge();
        }
        ml
    }

    /// Every session this node holds, for `NodeHello` / `Heartbeat`: seat lanes from the seat
    /// controller, and lanes without an epoch (`task:`, `patrol:`, review, mirror lanes, light roles
    /// run as a session) from `lanes`. The hub judges every run it placed here against this list and
    /// drops one that stays missing for two beats, so a session left off it is a run lost
    /// (live r1 follow-up of #387: only seat lanes were listed).
    fn live_sessions(&self) -> Vec<LiveSession> {
        let mut sessions = self
            .seat
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .live_sessions();
        let lanes: HashMap<LaneId, Arc<ManagedLane>> =
            self.lanes.lock().unwrap_or_else(|p| p.into_inner()).clone();
        for s in &mut sessions {
            if let Some(ml) = lanes.get(&s.fence.lane) {
                s.agent = Some(ml.current_agent());
                s.waiting = !ml.current_handle().pending_waits().is_empty();
            }
        }
        for ml in lanes.into_values() {
            let fence = ml.current_fence();
            if fence.epoch.is_some() || sessions.iter().any(|s| s.fence.lane == fence.lane) {
                continue;
            }
            sessions.push(LiveSession {
                session_ref: ml.current_handle().session_id().to_owned(),
                busy: ml.turn_running.load(Ordering::SeqCst),
                waiting: !ml.current_handle().pending_waits().is_empty(),
                warm: ml.warm.load(Ordering::SeqCst),
                agent: Some(ml.current_agent()),
                fence,
            });
        }
        sessions
    }

    /// Record `ml`'s current session as the lane's resume target.
    fn remember_session(&self, lane_id: &LaneId, ml: &ManagedLane) {
        let sid = ml
            .handle
            .read()
            .map(|h| h.session_id().to_owned())
            .unwrap_or_default();
        if !sid.is_empty() {
            self.session_refs
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(lane_id.clone(), sid);
        }
    }

    fn enqueue_rules_sync(&self, rules: ManagedRules) -> oneshot::Receiver<CommandOutcome> {
        let seq = self.rules_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let (reply, rx) = oneshot::channel();
        if self
            .rules_sync_tx
            .send(RulesSyncJob { seq, rules, reply })
            .is_err()
        {
            let (tx, rx2) = oneshot::channel();
            let _ = tx.send(CommandOutcome::Failed {
                class: ProtoErrorClass::Other,
                message: "rules sync worker stopped".into(),
            });
            return rx2;
        }
        rx
    }

    async fn wait_for_rules_seq(&self, target_seq: u64) {
        if target_seq == 0 {
            return;
        }
        let mut rx = self.rules_done_rx.clone();
        let _ = rx.wait_for(|&done| done >= target_seq).await;
    }

    async fn read_managed_rules_text_after(&self, required_seq: u64) -> Option<String> {
        self.wait_for_rules_seq(required_seq).await;
        let home = self.config.home_dir.clone();
        tokio::task::spawn_blocking(move || read_managed_rules_text(&home))
            .await
            .unwrap_or(None)
    }

    /// Clear link-scoped ephemeral state on disconnect: drop pending MCP replies (waking bridges
    /// immediately instead of waiting 60s, L1) and discard partial inbound blobs so retried
    /// transfers restart cleanly at offset 0 (L4).
    fn clear_link_ephemeral_state(&self) {
        self.pending_mcp
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        self.blob_in_flight
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    fn cache_command_outcome(&self, key: CommandKey, outcome: &CommandOutcome) {
        self.seen_commands
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key, outcome.clone(), Instant::now());
    }

    /// Clean up every managed lane, in-flight `StartSession`, and `RunCommand` belonging to
    /// `epoch <= revoked_epoch` (matching `seat.rs`), cancelling turns, closing MCP bridges,
    /// preserving `session_ref`, and shutting down agent process groups asynchronously.
    fn cleanup_revoked_lanes(&self, revoked_epoch: u64) {
        // 1. Abort any in-flight StartSession with `epoch <= revoked_epoch` (必修 1).
        let aborted_starts: Vec<StartingHandle> = {
            let mut map = self
                .starting_lanes
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let ids: Vec<LaneId> = map
                .iter()
                .filter(|(_, h)| h.epoch.is_some_and(|ep| ep <= revoked_epoch))
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter().filter_map(|id| map.remove(&id)).collect()
        };
        for h in aborted_starts {
            h.revoke();
        }

        // 2. Fence and kill any active RunCommand with `epoch <= revoked_epoch` (同批 3).
        let fenced_cmds: Vec<RunningCommand> = {
            let cmds = self
                .running_commands
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            cmds.iter()
                .filter(|c| c.epoch.is_some_and(|ep| ep <= revoked_epoch))
                .cloned()
                .collect()
        };
        for c in fenced_cmds {
            c.fence();
        }

        // 3. Remove and shut down all active ManagedLanes with `epoch <= revoked_epoch`.
        let removed: Vec<(LaneId, Arc<ManagedLane>)> = {
            let mut map = self.lanes.lock().unwrap_or_else(|p| p.into_inner());
            let ids: Vec<LaneId> = map
                .iter()
                .filter(|(_, ml)| {
                    ml.current_fence()
                        .epoch
                        .is_some_and(|ep| ep <= revoked_epoch)
                })
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| map.remove(&id).map(|ml| (id, ml)))
                .collect()
        };
        for (lane_id, ml) in removed {
            self.remember_session(&lane_id, &ml);
            ml.signal_fence();
            ml.stop_bridge();
            tokio::spawn(async move {
                let acquired = tokio::time::timeout(Duration::from_secs(3), ml.lane.lock()).await;
                match acquired {
                    Ok(mut guard) => {
                        if let Some(lane) = guard.take() {
                            lane.shutdown().await;
                        }
                    }
                    Err(_) => {
                        let pid = ml.child_pid.load(Ordering::SeqCst);
                        if pid > 0 {
                            kill_pid_group(pid);
                        }
                    }
                }
            });
        }
    }

    fn cancel_lane_inline(&self, lane_id: &LaneId) {
        if let Some(h) = self
            .starting_lanes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(lane_id)
            .cloned()
        {
            h.cancel();
        }
        let cmds: Vec<RunningCommand> = self
            .running_commands
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|c| &c.lane == lane_id)
            .cloned()
            .collect();
        for c in cmds {
            c.cancel();
        }
        if let Some(ml) = self
            .lanes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(lane_id)
            .cloned()
        {
            ml.signal_cancel();
        }
    }

    /// Execute instant control commands inline in arrival order (`SeatGrant`, `SeatRevoke`,
    /// `Cancel`, `Drain`, `Answer`, `ProjectUnwatch`), returning `Some(outcome)` if handled inline
    /// or `None` if the command should run asynchronously.
    fn is_admission_blocked(&self, cmd: &NodeCmd) -> bool {
        if !self.draining.load(Ordering::SeqCst) {
            return false;
        }
        matches!(
            cmd,
            NodeCmd::StartSession(_)
                | NodeCmd::WarmSession(_)
                | NodeCmd::Prompt { .. }
                | NodeCmd::Compact { .. }
                | NodeCmd::OneShot(_)
                | NodeCmd::Probe { .. }
                | NodeCmd::RunCommand { .. }
                | NodeCmd::WorktreeRemove { .. }
                | NodeCmd::GitDiff(_)
                | NodeCmd::RestoreSnapshot { .. }
                | NodeCmd::ProjectWatch { .. }
                | NodeCmd::RulesSync(_)
                | NodeCmd::ListExternalSessions { .. }
        )
    }

    fn try_dispatch_inline(&self, cmd: &NodeCmd) -> Option<CommandOutcome> {
        if self.is_admission_blocked(cmd) {
            return Some(CommandOutcome::Rejected {
                reason: "node is draining".into(),
            });
        }
        match cmd {
            NodeCmd::SeatGrant(grant) => {
                self.seat
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .grant_seat(grant.clone(), Instant::now());
                Some(CommandOutcome::Ok)
            }
            NodeCmd::SeatRevoke { epoch } => {
                let (reports, git_targets) = self
                    .seat
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .revoke_epoch(*epoch);
                self.cleanup_revoked_lanes(*epoch);
                if git_targets.is_empty() {
                    for sr in reports {
                        let _ = self.out_tx.send(NodeFrame::StaleReport(sr));
                    }
                } else {
                    let out_tx = self.out_tx.clone();
                    tokio::spawn(async move {
                        let hydrated = populate_stale_git_info_async(reports, git_targets).await;
                        for sr in hydrated {
                            let _ = out_tx.send(NodeFrame::StaleReport(sr));
                        }
                    });
                }
                Some(CommandOutcome::Ok)
            }
            NodeCmd::Cancel { fence } => {
                self.cancel_lane_inline(&fence.lane);
                Some(CommandOutcome::Ok)
            }
            NodeCmd::Drain { deadline } => {
                let now = now_ms();
                let deadline = (*deadline).max(now);
                self.drain_deadline_ms
                    .store(deadline as u64, Ordering::SeqCst);
                self.drain_timed_out.store(false, Ordering::SeqCst);
                self.draining.store(true, Ordering::SeqCst);
                Some(CommandOutcome::Ok)
            }
            NodeCmd::Answer {
                fence,
                request_id,
                answer,
            } => {
                let Some(ml) = self
                    .lanes
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(&fence.lane)
                    .cloned()
                else {
                    return Some(CommandOutcome::Rejected {
                        reason: "no active session for answer lane".into(),
                    });
                };
                let current = ml.current_fence();
                if current != *fence {
                    return Some(CommandOutcome::Rejected {
                        reason: format!(
                            "stale answer fence: current={current:?}, requested={fence:?}"
                        ),
                    });
                }
                let handle = ml.current_handle();
                let Some(wait) = handle
                    .pending_waits()
                    .into_iter()
                    .find(|w| w.request_id == *request_id)
                else {
                    return Some(CommandOutcome::Rejected {
                        reason: format!("unknown or already answered request: {request_id}"),
                    });
                };
                if wait.session_id != handle.session_id() {
                    return Some(CommandOutcome::Rejected {
                        reason: "answer session no longer active".into(),
                    });
                }
                match handle.answer_wait(request_id, answer) {
                    Ok(()) => Some(CommandOutcome::Ok),
                    Err(reason) => Some(CommandOutcome::Failed {
                        class: ProtoErrorClass::Network,
                        message: reason,
                    }),
                }
            }
            NodeCmd::ProjectUnwatch { root_path } => {
                self.watched_projects
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(root_path);
                Some(CommandOutcome::Ok)
            }
            _ => None,
        }
    }

    /// Reserve or detach state inline in exact arrival order before spawning async execution:
    /// - `StartSession`: registers [`StartingHandle`] and captures pending `rules_seq`.
    /// - `Release`: detaches & cancels current lane/start/commands so a following `StartSession`
    ///   is never killed by the older `Release`'s async shutdown.
    /// - `RunCommand`: pre-registers [`RunningCommand`] (with `pid = 0`) so a fast `Cancel` or
    ///   `SeatRevoke` reaches commands still starting.
    /// - `RulesSync`: enqueues sequentially onto the `spawn_blocking` rules worker so a following
    ///   `StartSession` waits for the new rules before reading them.
    fn prepare_command_inline(&self, cmd: NodeCmd) -> PreparedDispatch {
        let cmd_kind = if matches!(cmd, NodeCmd::WarmSession(_)) {
            CmdKind::Warm
        } else {
            CmdKind::Other
        };
        match cmd {
            NodeCmd::StartSession(start) | NodeCmd::WarmSession(start) => {
                let warm = matches!(cmd_kind, CmdKind::Warm);
                let starting = self.register_starting(&start.fence.lane, start.fence.epoch);
                let required_rules_seq = self.rules_seq.load(Ordering::SeqCst);
                PreparedDispatch::StartSession {
                    start,
                    starting,
                    required_rules_seq,
                    warm,
                }
            }
            NodeCmd::Release { fence } => {
                let detached_lane = self.detach_lane_for_release(&fence.lane);
                PreparedDispatch::Release {
                    lane: fence.lane.clone(),
                    detached_lane,
                }
            }
            NodeCmd::RunCommand {
                fence,
                command,
                cwd,
            } => {
                let handle = self.register_running_command(fence.lane.clone(), fence.epoch);
                PreparedDispatch::RunCommand {
                    fence,
                    command,
                    cwd,
                    handle,
                }
            }
            NodeCmd::RulesSync(rules) => {
                let done_rx = self.enqueue_rules_sync(rules);
                PreparedDispatch::RulesSync { done_rx }
            }
            other => PreparedDispatch::Other(other),
        }
    }

    /// Execute a command directly (used by unit tests).
    async fn execute_command(self: &Arc<Self>, cmd: NodeCommand) -> CommandResult {
        let key = CommandKey::of(&cmd);
        {
            let seen = self.seen_commands.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(cached) = seen.get(&key, Instant::now()) {
                return CommandResult {
                    id: cmd.id,
                    outcome: cached,
                };
            }
        }
        let outcome = if let Some(inline_out) = self.try_dispatch_inline(&cmd.cmd) {
            inline_out
        } else {
            let prepared = self.prepare_command_inline(cmd.cmd);
            self.dispatch_prepared_async(prepared).await
        };
        self.cache_command_outcome(key, &outcome);
        CommandResult {
            id: cmd.id,
            outcome,
        }
    }

    /// Ordered command entry point for `run_loop`:
    /// - Instant control commands (`SeatGrant`, `SeatRevoke`, `Cancel`, `Drain`, `Answer`,
    ///   `ProjectUnwatch`) execute **inline in exact arrival order**.
    /// - `StartSession`, `Release`, `RunCommand`, and `RulesSync` reserve/detach/enqueue inline
    ///   via [`Self::prepare_command_inline`] BEFORE spawning async work.
    /// - Long-running work runs on spawned tasks so heartbeats & MCP never stall.
    fn handle_incoming_command(self: &Arc<Self>, cmd: NodeCommand) {
        let key = CommandKey::of(&cmd);
        {
            let seen = self.seen_commands.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(cached) = seen.get(&key, Instant::now()) {
                let _ = self.out_tx.send(NodeFrame::Result(CommandResult {
                    id: cmd.id,
                    outcome: cached,
                }));
                return;
            }
        }
        if let Some(outcome) = self.try_dispatch_inline(&cmd.cmd) {
            self.cache_command_outcome(key, &outcome);
            let _ = self.out_tx.send(NodeFrame::Result(CommandResult {
                id: cmd.id,
                outcome,
            }));
            return;
        }
        {
            let mut inflight = self
                .in_flight_commands
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if !inflight.insert(key.clone()) {
                return;
            }
        }
        let prepared = self.prepare_command_inline(cmd.cmd);
        let me = self.clone();
        tokio::spawn(async move {
            let outcome = me.dispatch_prepared_async(prepared).await;
            me.cache_command_outcome(key.clone(), &outcome);
            me.in_flight_commands
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&key);
            let _ = me.out_tx.send(NodeFrame::Result(CommandResult {
                id: cmd.id,
                outcome,
            }));
        });
    }

    async fn dispatch_prepared_async(
        self: &Arc<Self>,
        prepared: PreparedDispatch,
    ) -> CommandOutcome {
        match prepared {
            PreparedDispatch::StartSession {
                start,
                starting,
                required_rules_seq,
                warm,
            } => {
                self.cmd_start_session(*start, starting, required_rules_seq, warm)
                    .await
            }
            PreparedDispatch::Release {
                lane,
                detached_lane,
            } => {
                let released = detached_lane.is_some();
                if let Some(ml) = detached_lane {
                    let acquired =
                        tokio::time::timeout(Duration::from_secs(3), ml.lane.lock()).await;
                    match acquired {
                        Ok(mut guard) => {
                            if let Some(lane) = guard.take() {
                                lane.shutdown().await;
                            }
                        }
                        Err(_) => {
                            let pid = ml.child_pid.load(Ordering::SeqCst);
                            if pid > 0 {
                                kill_pid_group(pid);
                            }
                        }
                    }
                }
                // A one-shot lane's scratch cwd goes with it.
                if released {
                    let cache = self.config.cache_dir.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        remove_lane_scratch_dir(&cache, &lane.0)
                    })
                    .await;
                }
                CommandOutcome::Ok
            }
            PreparedDispatch::RunCommand {
                fence,
                command,
                cwd,
                handle,
            } => self.cmd_run_command(fence, &command, &cwd, handle).await,
            PreparedDispatch::RulesSync { done_rx } => {
                done_rx.await.unwrap_or_else(|_| CommandOutcome::Failed {
                    class: ProtoErrorClass::Other,
                    message: "rules sync worker dropped".into(),
                })
            }
            PreparedDispatch::Other(cmd) => match cmd {
                NodeCmd::Prompt {
                    fence,
                    input,
                    interject,
                    bridge,
                    agent,
                } => {
                    self.cmd_prompt(fence, input, interject, bridge, agent.map(|b| *b))
                        .await
                }
                NodeCmd::Compact {
                    fence,
                    instructions,
                } => self.cmd_compact(fence, instructions).await,
                NodeCmd::OneShot(req) => self.cmd_oneshot(req).await,
                NodeCmd::Probe { agent } => {
                    if !self.config.agents.contains_key(&agent.agent) {
                        return CommandOutcome::Probe {
                            ok: false,
                            class: Some(ProtoErrorClass::Other),
                        };
                    }
                    let Some(p) = self
                        .probe_agents(std::slice::from_ref(&agent.agent))
                        .await
                        .pop()
                    else {
                        return CommandOutcome::Probe {
                            ok: false,
                            class: Some(ProtoErrorClass::Other),
                        };
                    };
                    let ok = p.ready;
                    let class = if ok {
                        None
                    } else {
                        let msg = p.reason.as_deref().unwrap_or("");
                        Some(crate::acp::classify(None, msg, None).to_protocol())
                    };
                    // The full list (capabilities, headless) + updated VersionReport: a one-agent list
                    // would read as "the other agents are gone" to a hub that replaces.
                    self.report_probes();
                    CommandOutcome::Probe { ok, class }
                }
                NodeCmd::WorktreeRemove { path } => {
                    match remove_worktree_async(PathBuf::from(path)).await {
                        Ok(()) => CommandOutcome::Ok,
                        Err(e) => CommandOutcome::Failed {
                            class: ProtoErrorClass::Other,
                            message: e.to_string(),
                        },
                    }
                }
                NodeCmd::GitDiff(req) => match compute_git_diff_async(req).await {
                    Ok(diff) => CommandOutcome::Diff(diff),
                    Err(e) => CommandOutcome::Failed {
                        class: ProtoErrorClass::Other,
                        message: e.to_string(),
                    },
                },
                NodeCmd::RestoreSnapshot {
                    path,
                    lane,
                    snapshot_ref,
                } => match restore_snapshot_with_backup_async(
                    PathBuf::from(path),
                    lane.0,
                    snapshot_ref,
                )
                .await
                {
                    Ok(backup_ref) => CommandOutcome::SnapshotRestored { backup_ref },
                    Err(e) => CommandOutcome::Failed {
                        class: ProtoErrorClass::Other,
                        message: e.to_string(),
                    },
                },
                NodeCmd::ListExternalSessions { agent, cwd, limit } => {
                    let redactor = Redactor::new();
                    match tokio::task::spawn_blocking(move || {
                        crate::external_sessions::discover_external_sessions(
                            agent.as_ref(),
                            cwd.as_deref(),
                            limit,
                            &redactor,
                        )
                    })
                    .await
                    {
                        Ok(sessions) => CommandOutcome::ExternalSessions { sessions },
                        Err(e) => CommandOutcome::Failed {
                            class: ProtoErrorClass::Other,
                            message: e.to_string(),
                        },
                    }
                }
                NodeCmd::ProjectWatch { root_path } => {
                    let report = read_project_file(&root_path);
                    self.watched_projects
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(root_path, report.hash.clone());
                    CommandOutcome::ProjectFile(report)
                }
                // Inline or prepared commands should have been caught earlier; handle defensively.
                other => self
                    .try_dispatch_inline(&other)
                    .unwrap_or(CommandOutcome::Ok),
            },
        }
    }

    /// Takes the turn's attachment blobs (sent ahead of the command as `HubToNode::Blob`) out of
    /// `received_blobs`, in order, once each. All or nothing: a missing one refuses the turn and the
    /// hub sends them again with its retry.
    async fn take_attachments(&self, refs: &[BlobRef]) -> Result<Vec<Vec<u8>>, String> {
        if refs.is_empty() {
            return Ok(Vec::new());
        }
        let mut unique: Vec<&BlobRef> = Vec::with_capacity(refs.len());
        for r in refs {
            if !unique.contains(&r) {
                unique.push(r);
            }
        }
        let files: Vec<NamedTempFile> = {
            let mut map = self
                .received_blobs
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(missing) = unique.iter().find(|r| !map.contains_key(**r)) {
                return Err(format!("missing attachment blob `{missing}`"));
            }
            unique.iter().filter_map(|r| map.remove(*r)).collect()
        };
        let mut out = Vec::with_capacity(files.len());
        for f in files {
            out.push(
                tokio::fs::read(f.path())
                    .await
                    .map_err(|e| format!("read attachment blob: {e}"))?,
            );
            // `f` drops here and deletes its temp file.
        }
        Ok(out)
    }

    async fn cmd_oneshot(&self, req: ut_protocol::node::OneShot) -> CommandOutcome {
        let Some(patch) = self.config.agents.get(&req.agent.agent).cloned() else {
            return CommandOutcome::Failed {
                class: ProtoErrorClass::Other,
                message: format!("unknown agent `{}`", req.agent.agent),
            };
        };

        // Load any explicitly requested data blobs received via `HubToNode::Blob`; reject if missing
        // without consuming partial blobs, then remove & delete temp files immediately after read.
        let consumed_files: Vec<(BlobRef, NamedTempFile)> = {
            let mut map = self
                .received_blobs
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            for blob_ref in &req.data {
                if !map.contains_key(blob_ref) {
                    return CommandOutcome::Rejected {
                        reason: format!("missing one-shot data blob `{blob_ref}`"),
                    };
                }
            }
            let mut taken = Vec::with_capacity(req.data.len());
            for blob_ref in &req.data {
                if let Some(f) = map.remove(blob_ref) {
                    taken.push((blob_ref.clone(), f));
                }
            }
            taken
        };

        let mut data_blobs: Vec<(BlobRef, Vec<u8>)> = Vec::with_capacity(consumed_files.len());
        for (blob_ref, temp_file) in consumed_files {
            match tokio::fs::read(temp_file.path()).await {
                Ok(bytes) => data_blobs.push((blob_ref, bytes)),
                Err(e) => {
                    return CommandOutcome::Failed {
                        class: ProtoErrorClass::Other,
                        message: format!("read one-shot blob `{blob_ref}`: {e}"),
                    };
                }
            }
            // `temp_file` drops here and removes the file from disk immediately.
        }

        // D22: agy/pi/generic are NOT refused; `run_oneshot` logs audit & sets `native_tools_unrestricted`.
        match run_oneshot(
            &patch,
            &req,
            &data_blobs,
            DEFAULT_ONESHOT_TIMEOUT,
            &Redactor::new(),
        )
        .await
        {
            Ok(res) => res.into_outcome(),
            Err(e) => CommandOutcome::Failed {
                class: e.class.to_protocol(),
                message: e.message,
            },
        }
    }

    async fn cmd_start_session(
        self: &Arc<Self>,
        start: StartSession,
        starting: StartingHandle,
        required_rules_seq: u64,
        warm: bool,
    ) -> CommandOutcome {
        let lane_id = start.fence.lane.clone();
        let outcome = self
            .cmd_start_session_inner(start, &starting, required_rules_seq, warm)
            .await;
        self.clear_starting(&lane_id, starting.id);
        outcome
    }

    /// `StartSession`, or with `warm` a `WarmSession`: the same session (workdir, MCP bridge, rules,
    /// persona, resume, mode, model) but no first turn and no events; the lane waits idle for the
    /// `Prompt` that binds a run ([`Self::cmd_prompt`]).
    async fn cmd_start_session_inner(
        self: &Arc<Self>,
        start: StartSession,
        starting: &StartingHandle,
        required_rules_seq: u64,
        warm: bool,
    ) -> CommandOutcome {
        // Timing (info, no content): splits a slow first reply into session start vs the model.
        let received = Instant::now();
        tracing::info!(
            lane = %start.fence.lane.0,
            run = %start.fence.run.0,
            attempt = start.fence.attempt,
            agent = %start.agent.agent.0,
            resume = start.resume.is_some(),
            warm,
            "timing: start_session received"
        );
        // Taken first, so any refusal below drops them; the hub streams them again with a retry.
        let attachment_blobs = match self.take_attachments(&start.input.attachments).await {
            Ok(b) => b,
            Err(reason) => return CommandOutcome::Rejected { reason },
        };
        if starting.is_aborted() {
            return CommandOutcome::Rejected {
                reason: starting.abort_reason().into(),
            };
        }
        if self.draining.load(Ordering::SeqCst) {
            return CommandOutcome::Rejected {
                reason: "node is draining".into(),
            };
        }
        let is_seat = start.fence.epoch.is_some();
        if let Err(e) = self
            .seat
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .can_start_turn(is_seat, start.fence.epoch, Instant::now())
        {
            return CommandOutcome::Rejected {
                reason: e.to_string(),
            };
        }
        let Some(base_patch) = self.config.agents.get(&start.agent.agent).cloned() else {
            return CommandOutcome::Failed {
                class: ProtoErrorClass::Other,
                message: format!("unknown agent `{}`", start.agent.agent),
            };
        };

        // D23: Claude enforces read-only (`enforced=true`); agy/pi run normal mode + before/after
        // workspace diff audit (`enforced=false`).
        let (effective_patch, ro_enforced) = match start.mode {
            SessionMode::Widest => (base_patch, false),
            SessionMode::ReadOnly => {
                let ro = base_patch.for_read_only();
                (ro.patch, ro.enforced)
            }
        };

        let Some(cwd_res) = starting
            .run_cancellable(prepare_workdir_async(
                start.workdir.clone(),
                self.config.cache_dir.clone(),
                start.fence.lane.0.clone(),
            ))
            .await
        else {
            return CommandOutcome::Rejected {
                reason: starting.abort_reason().into(),
            };
        };
        let cwd = match cwd_res {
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
        let (bridge_opt, mut mcp_servers) = {
            let Some(bridge_res) = starting
                .run_cancellable(HubMcpBridge::start(
                    &self.config.node_exe,
                    start.fence.lane.clone(),
                    start.bridge.token.clone(),
                    self.mcp_tx.clone(),
                ))
                .await
            else {
                return CommandOutcome::Rejected {
                    reason: starting.abort_reason().into(),
                };
            };
            match bridge_res {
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
            }
        };
        #[cfg(not(unix))]
        let mut mcp_servers = vec![];
        if let Some(browser_srv) = self
            .browser_mcp
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .and_then(|cfg| cfg.to_acp_server(start.mode, &start.fence.lane))
        {
            mcp_servers.push(browser_srv);
        }

        let stop_start_bridge = |#[cfg(unix)] bridge_opt: Option<HubMcpBridge>| {
            #[cfg(unix)]
            if let Some(b) = bridge_opt {
                b.clear_token();
                b.stop();
            }
        };

        // K: Seed per-lane ProgressRecord from hub injection (structured `Injection.progress` first).
        let seeded_progress =
            ProgressRecord::from_injection(start.fence.lane.clone(), &start.injection);

        // Wait for any earlier `RulesSync` enqueued before this `StartSession` before reading rules.
        let Some(rules_text) = starting
            .run_cancellable(self.read_managed_rules_text_after(required_rules_seq))
            .await
        else {
            stop_start_bridge(
                #[cfg(unix)]
                bridge_opt,
            );
            return CommandOutcome::Rejected {
                reason: starting.abort_reason().into(),
            };
        };
        let mut persona = build_session_persona(
            &start.injection,
            rules_text.as_deref(),
            seeded_progress.as_ref(),
        );
        if start.mode == SessionMode::ReadOnly && !ro_enforced {
            persona.push_str(D23_READ_ONLY_AUDIT_SUFFIX);
        }
        let spec = SessionSpec {
            cwd: cwd.clone(),
            mcp_servers,
            persona: Some(persona),
        };

        let prep_ms = received.elapsed().as_millis() as u64;
        let connect_at = Instant::now();
        let Some(connect_res) = starting
            .run_cancellable(Lane::connect(effective_patch.clone(), &cwd))
            .await
        else {
            stop_start_bridge(
                #[cfg(unix)]
                bridge_opt,
            );
            return CommandOutcome::Rejected {
                reason: starting.abort_reason().into(),
            };
        };
        let mut lane = match connect_res {
            Ok(l) => l,
            Err(e) => {
                stop_start_bridge(
                    #[cfg(unix)]
                    bridge_opt,
                );
                return CommandOutcome::Failed {
                    class: e.class.to_protocol(),
                    message: redactor.redact(&e.message),
                };
            }
        };
        tracing::info!(
            lane = %start.fence.lane.0,
            run = %start.fence.run.0,
            prep_ms,
            spawn_init_ms = connect_at.elapsed().as_millis() as u64,
            ms = received.elapsed().as_millis() as u64,
            "timing: agent process up"
        );
        starting
            .child_pid
            .store(lane.pid().unwrap_or(0), Ordering::SeqCst);
        if starting.is_aborted() {
            lane.shutdown().await;
            stop_start_bridge(
                #[cfg(unix)]
                bridge_opt,
            );
            return CommandOutcome::Rejected {
                reason: starting.abort_reason().into(),
            };
        }

        let session_at = Instant::now();
        let mut how = "new";
        let mut resumed = false;
        let resume_target = start.resume.clone().or_else(|| {
            self.session_refs
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&start.fence.lane)
                .cloned()
        });
        if let Some(ref sid) = resume_target {
            if lane.caps.resume {
                match starting
                    .run_cancellable(lane.resume_session(sid, &spec))
                    .await
                {
                    Some(Ok(_)) => {
                        resumed = true;
                        how = "resume";
                    }
                    Some(Err(_)) => {}
                    None => {
                        lane.shutdown().await;
                        stop_start_bridge(
                            #[cfg(unix)]
                            bridge_opt,
                        );
                        return CommandOutcome::Rejected {
                            reason: starting.abort_reason().into(),
                        };
                    }
                }
            }
            if !resumed && lane.caps.load {
                match starting
                    .run_cancellable(lane.load_session(sid, &spec))
                    .await
                {
                    Some(Ok(_)) => {
                        resumed = true;
                        how = "load";
                    }
                    Some(Err(_)) => {}
                    None => {
                        lane.shutdown().await;
                        stop_start_bridge(
                            #[cfg(unix)]
                            bridge_opt,
                        );
                        return CommandOutcome::Rejected {
                            reason: starting.abort_reason().into(),
                        };
                    }
                }
            }
        }
        if !resumed {
            match starting.run_cancellable(lane.new_session(&spec)).await {
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    lane.shutdown().await;
                    stop_start_bridge(
                        #[cfg(unix)]
                        bridge_opt,
                    );
                    return CommandOutcome::Failed {
                        class: e.class.to_protocol(),
                        message: redactor.redact(&e.message),
                    };
                }
                None => {
                    lane.shutdown().await;
                    stop_start_bridge(
                        #[cfg(unix)]
                        bridge_opt,
                    );
                    return CommandOutcome::Rejected {
                        reason: starting.abort_reason().into(),
                    };
                }
            }
        }

        let session_ms = session_at.elapsed().as_millis() as u64;
        let mode_at = Instant::now();
        // Apply session mode: for enforced Claude ReadOnly, mode-switch failure is fatal.
        match starting
            .run_cancellable(lane.apply_session_mode(start.mode))
            .await
        {
            Some(Ok(_)) => {}
            Some(Err(e)) if start.mode == SessionMode::ReadOnly && ro_enforced => {
                lane.shutdown().await;
                stop_start_bridge(
                    #[cfg(unix)]
                    bridge_opt,
                );
                return CommandOutcome::Failed {
                    class: e.class.to_protocol(),
                    message: format!("failed to enter enforced read-only mode: {}", e.message),
                };
            }
            Some(Err(_)) => {}
            None => {
                lane.shutdown().await;
                stop_start_bridge(
                    #[cfg(unix)]
                    bridge_opt,
                );
                return CommandOutcome::Rejected {
                    reason: starting.abort_reason().into(),
                };
            }
        }
        match starting
            .run_cancellable(lane.apply_model(start.agent.model.as_deref()))
            .await
        {
            Some(Ok(())) => {}
            Some(Err(e)) => {
                lane.shutdown().await;
                stop_start_bridge(
                    #[cfg(unix)]
                    bridge_opt,
                );
                return CommandOutcome::Failed {
                    class: e.class.to_protocol(),
                    message: format!("failed to apply requested model: {}", e.message),
                };
            }
            None => {
                lane.shutdown().await;
                stop_start_bridge(
                    #[cfg(unix)]
                    bridge_opt,
                );
                return CommandOutcome::Rejected {
                    reason: starting.abort_reason().into(),
                };
            }
        }
        // Every turn, warm lane or not: a changed strength in the thread's agent spec applies next turn.
        match starting
            .run_cancellable(lane.apply_thinking(start.agent.thinking.as_deref()))
            .await
        {
            Some(Ok(())) => {}
            Some(Err(e)) => {
                lane.shutdown().await;
                stop_start_bridge(
                    #[cfg(unix)]
                    bridge_opt,
                );
                return CommandOutcome::Failed {
                    class: e.class.to_protocol(),
                    message: format!("failed to apply requested thinking level: {}", e.message),
                };
            }
            None => {
                lane.shutdown().await;
                stop_start_bridge(
                    #[cfg(unix)]
                    bridge_opt,
                );
                return CommandOutcome::Rejected {
                    reason: starting.abort_reason().into(),
                };
            }
        }

        let mut reported_agent = start.agent.clone();
        if let Some(model) = lane.effective_model() {
            reported_agent.model = Some(model);
        }
        reported_agent.thinking = lane.thinking.clone();

        tracing::info!(
            lane = %start.fence.lane.0,
            run = %start.fence.run.0,
            how,
            warm,
            session_ms,
            mode_model_ms = mode_at.elapsed().as_millis() as u64,
            ms = received.elapsed().as_millis() as u64,
            "timing: session ready"
        );

        let initial_policy = match start.mode {
            SessionMode::Widest => PermissionPolicy::AutoAllowAlways,
            SessionMode::ReadOnly => {
                if ro_enforced {
                    PermissionPolicy::ReadOnly
                } else {
                    PermissionPolicy::AutoAllowAlways
                }
            }
        };
        let shared_policy = SharedPermissionPolicy::new(initial_policy);
        let lane_handle = lane.handle();
        let child_pid = lane.pid().unwrap_or(0);
        let session_ref = lane.session_id.clone();
        let prompt_images = image_capable(&lane.init);

        // A scratch cwd is not a project: no seat repo, no snapshots, no HEAD reports for it.
        let scratch = is_scratch_dir(&self.config.cache_dir, &cwd);
        let init_turn_seq = if scratch {
            1
        } else {
            next_snapshot_seq_async(
                cwd.clone(),
                start.fence.lane.0.clone(),
                start.fence.epoch.unwrap_or(0),
            )
            .await
        };
        let repo_for_seat = if scratch {
            None
        } else {
            is_git_repo_async(cwd.clone()).await.then_some(cwd.clone())
        };

        // 必修 1: Re-check cancellation, draining, and `can_start_turn` right before registering
        // the lane into `seat` and `lanes`, so a `Cancel` or `SeatRevoke` during startup can NEVER
        // leave a zombie lane or stale-epoch heartbeat behind!
        let event_seq = Arc::new(AtomicU64::new(1));
        let ml = Arc::new(ManagedLane {
            lane: Arc::new(TokioMutex::new(Some(lane))),
            handle: Arc::new(StdRwLock::new(lane_handle.clone())),
            child_pid: Arc::new(AtomicU32::new(child_pid)),
            fence: Arc::new(StdMutex::new(start.fence.clone())),
            mode: start.mode,
            agent_spec: Arc::new(StdMutex::new(reported_agent.clone())),
            agent_id: start.agent.agent.clone(),
            base_injection: start.injection,
            spec,
            cwd: cwd.clone(),
            policy: shared_policy.clone(),
            turn_seq: Arc::new(AtomicU64::new(init_turn_seq)),
            event_seq: event_seq.clone(),
            turn_running: Arc::new(AtomicBool::new(!warm)),
            turn_gen: Arc::new(AtomicU64::new(0)),
            active_control: Arc::new(StdMutex::new(None)),
            #[cfg(unix)]
            bridge: Arc::new(StdMutex::new(bridge_opt)),
            progress: Arc::new(StdMutex::new(seeded_progress)),
            warm: Arc::new(AtomicBool::new(warm)),
            pending_started: Arc::new(StdMutex::new(warm.then(|| (session_ref.clone(), resumed)))),
            attachments: AttachmentDir::new(&self.config.cache_dir, &start.fence.lane.0),
            prompt_images,
        });

        let register_err: Option<String> = {
            let mut seat = self.seat.lock().unwrap_or_else(|p| p.into_inner());
            if starting.is_aborted() {
                Some(starting.abort_reason().to_string())
            } else if self.draining.load(Ordering::SeqCst) {
                Some("node is draining".to_string())
            } else if let Err(e) = seat.can_start_turn(is_seat, start.fence.epoch, Instant::now()) {
                Some(e.to_string())
            } else {
                if is_seat {
                    seat.register_lane(ActiveSeatLane {
                        fence: start.fence.clone(),
                        session_ref: session_ref.clone(),
                        busy: !warm,
                        warm,
                        waiting: false,
                        handle: Some(lane_handle),
                        permission_policy: shared_policy,
                        normal_policy: initial_policy,
                        turn_control: None,
                        repo_path: repo_for_seat,
                        last_head: None,
                        completed_turns: vec![],
                        fenced: false,
                    });
                }
                None
            }
        };
        if let Some(reason) = register_err {
            ml.shutdown_lane().await;
            return CommandOutcome::Rejected { reason };
        }

        // Replace any stale previous ManagedLane cleanly, re-checking `starting.is_aborted()`
        // under the `lanes` lock so a `Cancel`/`SeatRevoke` arriving between `seat` and `lanes`
        // locks can never leave a zombie lane behind.
        let prev = {
            let mut map = self.lanes.lock().unwrap_or_else(|p| p.into_inner());
            if starting.is_aborted() {
                drop(map);
                if is_seat {
                    self.seat
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove_lane(&start.fence.lane);
                }
                ml.shutdown_lane().await;
                return CommandOutcome::Rejected {
                    reason: starting.abort_reason().into(),
                };
            }
            self.remember_session(&start.fence.lane, &ml);
            map.insert(start.fence.lane.clone(), ml.clone())
        };
        if let Some(old_ml) = prev {
            old_ml.signal_cancel();
            tokio::spawn(async move { old_ml.shutdown_lane().await });
        }

        if warm {
            // Ready and idle: the bridge keeps the list-only warm token until a run's `Prompt`
            // rotates in that run's token. A Cancel / Revoke that raced the end of startup still wins.
            if starting.is_aborted() {
                ml.signal_cancel();
            }
            return CommandOutcome::Ok;
        }

        let seq = event_seq.fetch_add(1, Ordering::SeqCst);
        self.emit_event(AgentEventFrame {
            fence: start.fence.clone(),
            seq,
            ts: now_ms(),
            event: AgentEvent::SessionStarted {
                session_ref,
                resumed,
                resolved_cwd: Some(ml.cwd.to_string_lossy().into_owned()),
                agent: Some(ml.current_agent()),
                config_status: Some("applied".to_owned()),
            },
        });

        let (prompt_text, blocks) = match ml.turn_prompt(&start.input.text, attachment_blobs) {
            Ok(p) => p,
            Err(message) => {
                // Registered already: unregister and stop it so no idle half-started lane is left.
                self.lanes
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&start.fence.lane);
                if is_seat {
                    self.seat
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove_lane(&start.fence.lane);
                }
                ml.shutdown_lane().await;
                return CommandOutcome::Failed {
                    class: ProtoErrorClass::Other,
                    message,
                };
            }
        };
        self.spawn_turn_on_lane(
            ml.clone(),
            start.fence,
            prompt_text,
            blocks,
            None,
            None,
            redactor,
            received,
        );
        if starting.is_aborted() {
            ml.signal_cancel();
        }
        CommandOutcome::Ok
    }

    async fn cmd_prompt(
        self: &Arc<Self>,
        fence: Fence,
        input: ut_protocol::node::TurnInput,
        interject: bool,
        bridge: Option<ut_protocol::node::BridgeGrant>,
        agent: Option<ut_protocol::api::types::AgentSpec>,
    ) -> CommandOutcome {
        let received = Instant::now();
        // Taken first, so every refusal below also drops this turn's streamed blobs.
        let attachment_blobs = match self.take_attachments(&input.attachments).await {
            Ok(b) => b,
            Err(reason) => return CommandOutcome::Rejected { reason },
        };
        if self.draining.load(Ordering::SeqCst) {
            return CommandOutcome::Rejected {
                reason: "node is draining".into(),
            };
        }
        let ml = self
            .lanes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&fence.lane)
            .cloned();
        let Some(ml) = ml else {
            return CommandOutcome::Rejected {
                reason: "no active session for lane".into(),
            };
        };

        if interject {
            // A & S: Non-blocking steer dispatch (does NOT wait for turn completion on agy),
            // and never rotates the active run's bridge token (12 §3.2).
            let handle = ml.current_handle();
            // Only attempt mid-turn steering when the agent actually supports it; otherwise report
            // `applied: false` so the hub leaves the input queued cleanly for the next turn.
            let applied = if !handle.steers_mid_turn() {
                false
            } else {
                // A steer is text only: attachments ride along as paths the agent can open.
                match ml.turn_prompt(&input.text, attachment_blobs) {
                    Ok((text, _)) => handle.send_steer(&text).await.is_ok(),
                    Err(e) => {
                        tracing::warn!(lane = %fence.lane.0, error = %e, "interject attachments not written");
                        false
                    }
                }
            };
            let input_ids: Vec<InputId> = if input.inputs.is_empty() {
                vec![InputId("interject".into())]
            } else {
                input.inputs.clone()
            };
            for input_id in input_ids {
                let seq = ml.event_seq.fetch_add(1, Ordering::SeqCst);
                self.emit_event(AgentEventFrame {
                    fence: fence.clone(),
                    seq,
                    ts: now_ms(),
                    event: AgentEvent::InterjectResult {
                        input: input_id,
                        applied,
                    },
                });
            }
            return CommandOutcome::Ok;
        }

        let is_seat = fence.epoch.is_some();
        if let Err(e) = self
            .seat
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .can_start_turn(is_seat, fence.epoch, Instant::now())
        {
            return CommandOutcome::Rejected {
                reason: e.to_string(),
            };
        }

        if let Some(ref spec) = agent
            && spec.agent != ml.agent_id
        {
            return CommandOutcome::Rejected {
                reason: format!(
                    "agent mismatch on live session: live={}, requested={}",
                    ml.agent_id.0, spec.agent.0
                ),
            };
        }

        // S: Strict run boundary — refuse a non-interject Prompt while another run is active!
        if ml.turn_running.swap(true, Ordering::SeqCst) {
            return CommandOutcome::Rejected {
                reason: "lane already has an active turn; use interject=true or wait for TurnEnded"
                    .into(),
            };
        }

        // The first run on a warm session binds it: the hub learns the session from this run's
        // `SessionStarted`, exactly as if the run had opened it, and the turn numbering starts where a
        // `StartSession` would have started it.
        let was_warm = ml.warm.swap(false, Ordering::SeqCst);
        tracing::info!(
            lane = %fence.lane.0,
            run = %fence.run.0,
            attempt = fence.attempt,
            warm = was_warm,
            "timing: prompt received (session reused)"
        );
        let mut redactor = Redactor::new();
        let pending_token = bridge.map(|g| {
            redactor.add_secret(g.token.0.clone());
            g.token
        });
        *ml.fence.lock().unwrap_or_else(|p| p.into_inner()) = fence.clone();
        if was_warm {
            let started = ml
                .pending_started
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            if let Some((session_ref, resumed)) = started {
                let seq = ml.event_seq.fetch_add(1, Ordering::SeqCst);
                self.emit_event(AgentEventFrame {
                    fence: fence.clone(),
                    seq,
                    ts: now_ms(),
                    event: AgentEvent::SessionStarted {
                        session_ref,
                        resumed,
                        resolved_cwd: Some(ml.cwd.to_string_lossy().into_owned()),
                        agent: Some(ml.current_agent()),
                        config_status: Some("applied".to_owned()),
                    },
                });
            }
        } else {
            ml.turn_seq.fetch_add(1, Ordering::SeqCst);
        }

        let (prompt_text, blocks) = match ml.turn_prompt(&input.text, attachment_blobs) {
            Ok(p) => p,
            Err(message) => {
                ml.turn_running.store(false, Ordering::SeqCst);
                return CommandOutcome::Failed {
                    class: ProtoErrorClass::Other,
                    message,
                };
            }
        };
        self.spawn_turn_on_lane(
            ml,
            fence,
            prompt_text,
            blocks,
            pending_token,
            agent,
            redactor,
            received,
        );
        CommandOutcome::Ok
    }

    /// `NodeCmd::Compact`: the owner's `/compact`. With `instructions` the agent's own compaction
    /// (`session/compact` or its `/compact` command) is tried first; without, or when that fails, the
    /// §4.7 path compacts or rolls over to a fresh session. Answers with the context left afterwards
    /// (the session is idle, so this can't be an `Event` of a run the hub already closed).
    async fn cmd_compact(
        self: &Arc<Self>,
        fence: Fence,
        instructions: Option<String>,
    ) -> CommandOutcome {
        let ml = self
            .lanes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&fence.lane)
            .cloned();
        let Some(ml) = ml else {
            return CommandOutcome::Rejected {
                reason: "no active session for lane".into(),
            };
        };
        let Some(base_patch) = self.config.agents.get(&ml.agent_id).cloned() else {
            return CommandOutcome::Failed {
                class: ProtoErrorClass::Other,
                message: format!("unknown agent `{}`", ml.agent_id),
            };
        };
        let effective_patch = match ml.mode {
            SessionMode::Widest => base_patch,
            SessionMode::ReadOnly => base_patch.for_read_only().patch,
        };

        let rules_text = self
            .read_managed_rules_text_after(self.rules_seq.load(Ordering::SeqCst))
            .await;
        let prog = ml
            .progress
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let mut lane_guard = ml.lane.lock().await;
        let Some(lane) = lane_guard.as_mut() else {
            return CommandOutcome::Rejected {
                reason: "session already closed".into(),
            };
        };

        let instructions = instructions
            .map(|i| i.trim().to_string())
            .filter(|i| !i.is_empty());
        if let Some(text) = instructions.as_deref()
            && let Ok(v) = lane.compact(Some(text)).await
        {
            let via = v
                .get("via")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            return compacted_outcome(lane, via);
        }

        let me = self.clone();
        let ml_hook = ml.clone();
        let lane_id = fence.lane.clone();
        let fence_hook = fence.clone();
        let active_model = ml.current_agent().model;
        let res = rollover_or_compact_with_hook(
            lane,
            &ml.base_injection,
            &ml.spec,
            ml.mode,
            active_model.as_deref(),
            rules_text.as_deref(),
            prog.as_ref(),
            self.config.rollover,
            None,
            true,
            || effective_patch.clone(),
            |new_lane| {
                me.on_lane_swapped(&ml_hook, &lane_id, &fence_hook, new_lane);
            },
        )
        .await;
        match res {
            Ok(outcome) => {
                let via = match outcome {
                    crate::progress::RolloverOutcome::NotNeeded => None,
                    crate::progress::RolloverOutcome::CompactedAndReinjected { .. } => {
                        Some("session/compact".to_string())
                    }
                    crate::progress::RolloverOutcome::RolledOverToNewSession { .. } => {
                        Some("rollover".to_string())
                    }
                };
                compacted_outcome(lane, via)
            }
            Err(e) => CommandOutcome::Failed {
                class: e.class.to_protocol(),
                message: e.message,
            },
        }
    }

    async fn cmd_run_command(
        &self,
        fence: Fence,
        command: &str,
        cwd: &str,
        handle: RunningCommand,
    ) -> CommandOutcome {
        let outcome = self
            .cmd_run_command_inner(fence, command, cwd, &handle)
            .await;
        self.clear_running_command(handle.id);
        outcome
    }

    async fn cmd_run_command_inner(
        &self,
        fence: Fence,
        command: &str,
        cwd: &str,
        handle: &RunningCommand,
    ) -> CommandOutcome {
        if handle.fenced.load(Ordering::SeqCst) {
            return CommandOutcome::Rejected {
                reason: "RunCommand stopped: seat revoked".into(),
            };
        }
        if handle.cancelled.load(Ordering::SeqCst) {
            return CommandOutcome::Failed {
                class: ProtoErrorClass::Other,
                message: "RunCommand cancelled".into(),
            };
        }
        if self.draining.load(Ordering::SeqCst) {
            return CommandOutcome::Rejected {
                reason: "node is draining".into(),
            };
        }
        let is_seat = fence.epoch.is_some();
        if let Err(e) = self
            .seat
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .can_start_turn(is_seat, fence.epoch, Instant::now())
        {
            return CommandOutcome::Rejected {
                reason: e.to_string(),
            };
        }

        let redactor = Redactor::new();
        let mut cmd = TokioCommand::new("sh");
        cmd.args(["-c", command])
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                return CommandOutcome::Failed {
                    class: ProtoErrorClass::Other,
                    message: e.to_string(),
                };
            }
        };
        let pid = child.id().unwrap_or(0);
        handle.pid.store(pid, Ordering::SeqCst);

        // Re-check abort / seat state after publishing `pid` so a `Cancel` or `SeatRevoke`
        // arriving before `cmd.spawn()` completed immediately kills the child group.
        let post_spawn_fence_err = if handle.fenced.load(Ordering::SeqCst) {
            Some("RunCommand stopped: seat revoked".to_string())
        } else if handle.cancelled.load(Ordering::SeqCst) {
            None
        } else {
            self.seat
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .can_start_turn(is_seat, fence.epoch, Instant::now())
                .err()
                .map(|e| e.to_string())
        };
        if let Some(reason) = post_spawn_fence_err {
            if pid > 0 {
                kill_pid_group(pid);
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            return CommandOutcome::Rejected { reason };
        }
        if handle.cancelled.load(Ordering::SeqCst) {
            if pid > 0 {
                kill_pid_group(pid);
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            return CommandOutcome::Failed {
                class: ProtoErrorClass::Other,
                message: "RunCommand cancelled".into(),
            };
        }

        let max_bytes = if self.config.run_command_max_output_bytes == 0 {
            DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES
        } else {
            self.config.run_command_max_output_bytes
        };
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let stdout_task = tokio::spawn(async move {
            match stdout_pipe {
                Some(r) => read_bounded(r, max_bytes).await,
                None => (Vec::new(), false),
            }
        });
        let stderr_task = tokio::spawn(async move {
            match stderr_pipe {
                Some(r) => read_bounded(r, max_bytes).await,
                None => (Vec::new(), false),
            }
        });

        let notified = handle.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        enum RunStop {
            Exited(std::io::Result<std::process::ExitStatus>),
            TimedOut,
            Signalled,
        }
        let stop =
            if handle.cancelled.load(Ordering::SeqCst) || handle.fenced.load(Ordering::SeqCst) {
                RunStop::Signalled
            } else {
                tokio::select! {
                    status = child.wait() => RunStop::Exited(status),
                    _ = tokio::time::sleep(self.config.run_command_timeout) => RunStop::TimedOut,
                    _ = &mut notified => RunStop::Signalled,
                }
            };

        // Always kill the entire process group on timeout, cancel/fence, OR normal exit so
        // background grandchildren spawned by `sh -c ...` cannot survive as orphans.
        if pid > 0 {
            kill_pid_group(pid);
        }
        if !matches!(stop, RunStop::Exited(_)) {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }

        let (stdout_bytes, stdout_trunc) = stdout_task.await.unwrap_or_default();
        let (stderr_bytes, stderr_trunc) = stderr_task.await.unwrap_or_default();

        if handle.fenced.load(Ordering::SeqCst) {
            return CommandOutcome::Rejected {
                reason: "RunCommand stopped: seat revoked".into(),
            };
        }
        if handle.cancelled.load(Ordering::SeqCst) {
            return CommandOutcome::Failed {
                class: ProtoErrorClass::Other,
                message: "RunCommand cancelled".into(),
            };
        }

        match stop {
            RunStop::Exited(Ok(status)) => {
                let mut combined = String::from_utf8_lossy(&stdout_bytes).to_string();
                let stderr = String::from_utf8_lossy(&stderr_bytes);
                if !stderr.is_empty() {
                    if !combined.is_empty() {
                        combined.push('\n');
                    }
                    combined.push_str(&stderr);
                }
                let mut truncated = stdout_trunc || stderr_trunc;
                if combined.len() > max_bytes {
                    let mut end = max_bytes;
                    while end > 0 && !combined.is_char_boundary(end) {
                        end -= 1;
                    }
                    combined.truncate(end);
                    truncated = true;
                }
                if truncated {
                    combined.push_str("\n...[output truncated]");
                }
                let safe = redactor.redact(&combined);
                let seq = self.next_command_seq(&fence.lane);
                self.emit_event(AgentEventFrame {
                    fence,
                    seq,
                    ts: now_ms(),
                    event: AgentEvent::CommandOutput {
                        text: safe,
                        exit_code: status.code(),
                    },
                });
                CommandOutcome::Ok
            }
            RunStop::Exited(Err(e)) => CommandOutcome::Failed {
                class: ProtoErrorClass::Other,
                message: e.to_string(),
            },
            RunStop::TimedOut => CommandOutcome::Failed {
                class: ProtoErrorClass::Other,
                message: format!(
                    "RunCommand timed out after {}s",
                    self.config.run_command_timeout.as_secs()
                ),
            },
            RunStop::Signalled => CommandOutcome::Failed {
                class: ProtoErrorClass::Other,
                message: "RunCommand cancelled".into(),
            },
        }
    }

    /// L: Update live handles, `SeatController`, `session_refs`, and emit `SessionStarted`
    /// whenever a reconnect or §4.7 rollover replaces the underlying `Lane`.
    fn on_lane_swapped(&self, ml: &ManagedLane, lane_id: &LaneId, fence: &Fence, new_lane: &Lane) {
        ml.update_from_lane(new_lane);
        let new_sid = new_lane.session_id.clone();
        self.seat
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .update_lane_handle(lane_id, new_lane.handle(), new_sid.clone());
        self.session_refs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(lane_id.clone(), new_sid.clone());
        let seq = ml.event_seq.fetch_add(1, Ordering::SeqCst);
        self.emit_event(AgentEventFrame {
            fence: fence.clone(),
            seq,
            ts: now_ms(),
            event: AgentEvent::SessionStarted {
                session_ref: new_sid,
                resumed: false,
                resolved_cwd: Some(ml.cwd.to_string_lossy().into_owned()),
                agent: Some(ml.current_agent()),
                config_status: Some("applied".to_owned()),
            },
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_turn_on_lane(
        self: &Arc<Self>,
        ml: Arc<ManagedLane>,
        fence: Fence,
        prompt_text: String,
        prompt_blocks: Vec<ContentBlock>,
        pending_bridge_token: Option<SecretToken>,
        pending_agent: Option<ut_protocol::api::types::AgentSpec>,
        redactor: Redactor,
        received: Instant,
    ) {
        let lane_id = fence.lane.clone();
        let Some(base_patch) = self.config.agents.get(&ml.agent_id).cloned() else {
            ml.turn_running.store(false, Ordering::SeqCst);
            return;
        };
        let effective_patch = match ml.mode {
            SessionMode::Widest => base_patch,
            SessionMode::ReadOnly => base_patch.for_read_only().patch,
        };

        // E & T: Wire TurnControl to SeatController::can_start_turn and register live fence/busy!
        let seat_check = self.seat.clone();
        let is_seat = fence.epoch.is_some();
        let check_epoch = fence.epoch;
        let control = TurnControl::new().with_can_start_check(move || {
            let seat = seat_check.lock().unwrap_or_else(|p| p.into_inner());
            seat.can_start_turn(is_seat, check_epoch, Instant::now())
                .map_err(|_| StopReason::Fenced)
        });
        let my_gen = ml.turn_gen.fetch_add(1, Ordering::SeqCst) + 1;
        *ml.active_control.lock().unwrap_or_else(|p| p.into_inner()) =
            Some((my_gen, control.clone()));
        if is_seat {
            self.seat
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .begin_turn(&lane_id, fence.clone(), control.clone());
        }

        let me = self.clone();
        tokio::spawn(async move {
            // D23: For ReadOnly roles (`review` / `patrol`), snapshot workspace before the turn so
            // any unexpected edits (e.g. from agy normal-mode patrol) are reported in `TurnEnded`.
            let before_ro_snap = if ml.mode == SessionMode::ReadOnly {
                capture_workspace_snapshot_async(ml.cwd.clone()).await
            } else {
                None
            };

            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<AgentEvent>();
            let me_fwd = me.clone();
            let fence_fwd = fence.clone();
            let seq_fwd = ml.event_seq.clone();
            // Set right before the prompt goes to the agent; the first output is timed from it.
            let prompt_at = Arc::new(StdMutex::new(Instant::now()));
            let prompt_at_fwd = prompt_at.clone();
            let fwd_task = tokio::spawn(async move {
                let mut first = true;
                while let Some(ev) = ev_rx.recv().await {
                    if first && let Some(kind) = output_kind(&ev) {
                        first = false;
                        let sent = *prompt_at_fwd.lock().unwrap_or_else(|p| p.into_inner());
                        tracing::info!(
                            lane = %fence_fwd.lane.0,
                            run = %fence_fwd.run.0,
                            kind,
                            model_ms = sent.elapsed().as_millis() as u64,
                            ms = received.elapsed().as_millis() as u64,
                            "timing: first agent update"
                        );
                    }
                    let seq = seq_fwd.fetch_add(1, Ordering::SeqCst);
                    me_fwd.emit_event(AgentEventFrame {
                        fence: fence_fwd.clone(),
                        seq,
                        ts: now_ms(),
                        event: ev,
                    });
                }
            });

            // Capture a turn-0 baseline snapshot before the very first turn mutates a git repo so
            // pre-turn-1 state is always recoverable.
            if ml.turn_seq.load(Ordering::SeqCst) == 0
                && !is_scratch_dir(&me.config.cache_dir, &ml.cwd)
                && is_git_repo_async(ml.cwd.clone()).await
            {
                let _ = create_turn_snapshot_async(
                    ml.cwd.clone(),
                    lane_id.0.clone(),
                    fence.epoch.unwrap_or(0),
                    0,
                )
                .await;
            }

            let mut lane_guard = ml.lane.lock().await;
            // S: Rotate bridge token right as this run takes ownership of the lane.
            if let Some(tok) = pending_bridge_token {
                ml.rotate_bridge_token(tok);
            }

            let outcome = if let Some(lane) = lane_guard.as_mut() {
                // Apply model / thinking updates requested on a reused warm session before prompting.
                if let Some(mut spec) = pending_agent {
                    let prev = ml.current_agent();
                    let model_changed = prev.model != spec.model;
                    let thinking_changed = prev.thinking != spec.thinking;
                    let mut applied = true;
                    if model_changed && let Err(err) = lane.apply_model(spec.model.as_deref()).await
                    {
                        tracing::warn!(error = %err, "ACP rejected requested model, keeping effective agent config");
                        applied = false;
                    }
                    if thinking_changed
                        && applied
                        && let Err(err) = lane.apply_thinking(spec.thinking.as_deref()).await
                    {
                        tracing::warn!(error = %err, "ACP rejected requested thinking level, keeping effective agent config");
                        applied = false;
                        if err.message.contains("rollback failed") {
                            tracing::error!(
                                "ACP session configuration is uncertain; aborting session before retry"
                            );
                            lane.abort().await;
                        } else if model_changed {
                            // apply_thinking only undoes its own variant switch.
                            if let Some(old) = prev.model.as_deref()
                                && lane.set_config_option("model", old).await.is_ok()
                                && lane.effective_model().as_deref() == Some(old)
                            {
                                lane.requested_model = prev.model.clone();
                            } else {
                                lane.abort().await;
                            }
                        }
                    }
                    if applied {
                        spec.model = lane.effective_model().or(spec.model);
                        *ml.agent_spec.lock().unwrap_or_else(|p| p.into_inner()) = spec;
                    }
                    let seq = ml.event_seq.fetch_add(1, Ordering::SeqCst);
                    me.emit_event(AgentEventFrame {
                        fence: fence.clone(),
                        seq,
                        ts: now_ms(),
                        event: AgentEvent::SessionStarted {
                            session_ref: lane.session_id.clone(),
                            resumed: true,
                            resolved_cwd: Some(ml.cwd.to_string_lossy().into_owned()),
                            agent: Some(ml.current_agent()),
                            config_status: Some(if applied {
                                "applied".to_owned()
                            } else {
                                "rejected".to_owned()
                            }),
                        },
                    });
                }
                let active_model = ml.current_agent().model;
                // What the session already knows (from `session/new` or a compaction between turns)
                // goes up first; changes during the turn follow from the translator.
                if lane.context_used.is_some() || lane.context_size.is_some() {
                    let _ = ev_tx.send(AgentEvent::Usage {
                        input_tokens: None,
                        output_tokens: None,
                        cost_usd: None,
                        used: lane.context_used,
                        size: lane.context_size,
                    });
                }
                if !lane.commands.is_empty() {
                    let mut ev = AgentEvent::Commands {
                        commands: lane.commands.clone(),
                    };
                    redactor.redact_event(&mut ev);
                    let _ = ev_tx.send(ev);
                }
                let fresh_ctx = ml
                    .progress
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                    .map(ProgressRecord::render_block);
                let supervisor = TurnSupervisor::new(me.config.supervisor.clone());
                let me_hook = me.clone();
                let ml_hook = ml.clone();
                let lane_id_hook = lane_id.clone();
                let fence_hook = fence.clone();
                *prompt_at.lock().unwrap_or_else(|p| p.into_inner()) = Instant::now();
                tracing::info!(
                    lane = %lane_id.0,
                    run = %fence.run.0,
                    ms = received.elapsed().as_millis() as u64,
                    "timing: prompt sent"
                );
                Some(
                    supervisor
                        .run_turn_controlled_with_blocks(
                            lane,
                            &ml.spec,
                            ml.mode,
                            active_model.as_deref(),
                            &prompt_text,
                            prompt_blocks,
                            fresh_ctx.as_deref(),
                            &ml.policy,
                            Some(&ev_tx),
                            &redactor,
                            &control,
                            || effective_patch.clone(),
                            |new_lane| {
                                me_hook.on_lane_swapped(
                                    &ml_hook,
                                    &lane_id_hook,
                                    &fence_hook,
                                    new_lane,
                                );
                            },
                        )
                        .await,
                )
            } else {
                None
            };

            drop(ev_tx);
            let _ = fwd_task.await;

            // S: Clear bridge token as soon as the run finishes so stray calls between runs fail.
            ml.clear_bridge_token();

            let (stop_reason, summary_text) = match outcome {
                Some(SupervisedOutcome::Completed { outcome: o, .. }) => {
                    let sr = match o.stop_reason.as_deref() {
                        Some("cancelled") => StopReason::Cancelled,
                        Some("max_tokens") => StopReason::MaxTokens,
                        Some("refusal") => StopReason::Refusal,
                        _ => StopReason::EndTurn,
                    };
                    (sr, o.text)
                }
                Some(SupervisedOutcome::Cancelled { .. }) => (StopReason::Cancelled, String::new()),
                Some(SupervisedOutcome::Fenced { .. }) => (StopReason::Fenced, String::new()),
                // M: Emit distinct structured AgentEvent::Error before TurnEnded so hub can
                // distinguish FallbackRecommended / EscalateCard / QuotaWait.
                Some(SupervisedOutcome::FallbackRecommended {
                    agent,
                    class,
                    fingerprint,
                    message,
                    retry_at,
                    ..
                }) => {
                    let seq = ml.event_seq.fetch_add(1, Ordering::SeqCst);
                    me.emit_event(AgentEventFrame {
                        fence: fence.clone(),
                        seq,
                        ts: now_ms(),
                        event: AgentEvent::Error {
                            class: class.to_protocol(),
                            fingerprint,
                            message: format!("[fallback_recommended] {agent}: {message}"),
                            retry_at,
                        },
                    });
                    (StopReason::Error, String::new())
                }
                Some(SupervisedOutcome::QuotaWait {
                    agent,
                    resets,
                    retry_at,
                    message,
                    ..
                }) => {
                    let seq = ml.event_seq.fetch_add(1, Ordering::SeqCst);
                    me.emit_event(AgentEventFrame {
                        fence: fence.clone(),
                        seq,
                        ts: now_ms(),
                        event: AgentEvent::Error {
                            class: ProtoErrorClass::Quota,
                            fingerprint: format!("quota_wait:{agent}"),
                            message: format!(
                                "[quota_wait] {agent} (resets={}): {message}",
                                resets.as_deref().unwrap_or("unknown")
                            ),
                            retry_at,
                        },
                    });
                    (StopReason::Error, String::new())
                }
                Some(SupervisedOutcome::EscalateCard {
                    agent,
                    class,
                    fingerprint,
                    message,
                    immediate_fallback,
                    ..
                }) => {
                    let seq = ml.event_seq.fetch_add(1, Ordering::SeqCst);
                    me.emit_event(AgentEventFrame {
                        fence: fence.clone(),
                        seq,
                        ts: now_ms(),
                        event: AgentEvent::Error {
                            class,
                            fingerprint,
                            message: format!(
                                "[escalate_card immediate_fallback={immediate_fallback}] {agent}: {message}"
                            ),
                            retry_at: None,
                        },
                    });
                    (StopReason::Error, String::new())
                }
                Some(SupervisedOutcome::Failed { error, .. }) => {
                    let seq = ml.event_seq.fetch_add(1, Ordering::SeqCst);
                    me.emit_event(AgentEventFrame {
                        fence: fence.clone(),
                        seq,
                        ts: now_ms(),
                        event: AgentEvent::Error {
                            class: error.class.to_protocol(),
                            fingerprint: error.fingerprint(),
                            message: redactor.redact(&error.message),
                            retry_at: None,
                        },
                    });
                    (StopReason::Error, String::new())
                }
                None => (StopReason::Cancelled, String::new()),
            };

            // D23: Compare before/after workspace snapshot for ReadOnly roles (patrol/review).
            let changed_during_review = if let Some(before) = before_ro_snap {
                if let Some(after) = capture_workspace_snapshot_async(ml.cwd.clone()).await {
                    let diff = diff_workspace_snapshots_async(ml.cwd.clone(), before, after).await;
                    if !diff.is_empty() {
                        tracing::info!(
                            target: "ut_node::audit",
                            lane = %lane_id.0,
                            files = ?diff,
                            "audit=readonly_workspace_mutated lane={} changed_during_review={:?}",
                            lane_id.0,
                            diff
                        );
                    }
                    diff
                } else {
                    vec![]
                }
            } else {
                vec![]
            };

            // U: When fenced (lease expired or seat revoked), skip snapshot & rollover!
            let stop_reason = if control.is_fenced() && stop_reason != StopReason::Fenced {
                StopReason::Fenced
            } else {
                stop_reason
            };
            let scratch = is_scratch_dir(&me.config.cache_dir, &ml.cwd);
            let (snapshot, head) = if scratch {
                (None, None)
            } else if stop_reason == StopReason::Fenced {
                (None, inspect_head_state_async(ml.cwd.clone()).await)
            } else {
                let turn_seq = ml.turn_seq.load(Ordering::SeqCst);
                let snap = if is_git_repo_async(ml.cwd.clone()).await {
                    create_turn_snapshot_async(
                        ml.cwd.clone(),
                        lane_id.0.clone(),
                        fence.epoch.unwrap_or(0),
                        turn_seq,
                    )
                    .await
                    .ok()
                } else {
                    None
                };
                let head = inspect_head_state_async(ml.cwd.clone()).await;
                (snap, head)
            };

            // §4.7 rollover / compact runs for every unfenced lane, including scratch lanes
            // (console:main and project-less threads). Scratch skips only git snapshots & HEAD.
            if stop_reason != StopReason::Fenced
                && let Some(lane) = lane_guard.as_mut()
            {
                let last_stop = match stop_reason {
                    StopReason::MaxTokens => Some("max_tokens"),
                    _ => Some("end_turn"),
                };
                let rules_text = me
                    .read_managed_rules_text_after(me.rules_seq.load(Ordering::SeqCst))
                    .await;
                let prog = ml
                    .progress
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone();
                let me_hook = me.clone();
                let ml_hook = ml.clone();
                let lane_id_hook = lane_id.clone();
                let fence_hook = fence.clone();
                let active_model = ml.current_agent().model;
                let _ = rollover_or_compact_with_hook(
                    lane,
                    &ml.base_injection,
                    &ml.spec,
                    ml.mode,
                    active_model.as_deref(),
                    rules_text.as_deref(),
                    prog.as_ref(),
                    me.config.rollover,
                    last_stop,
                    false,
                    || effective_patch.clone(),
                    |new_lane| {
                        me_hook.on_lane_swapped(&ml_hook, &lane_id_hook, &fence_hook, new_lane);
                    },
                )
                .await;
            }
            drop(lane_guard);

            {
                let mut ac = ml.active_control.lock().unwrap_or_else(|p| p.into_inner());
                if ac.as_ref().is_some_and(|(g, _)| *g == my_gen) {
                    *ac = None;
                }
            }
            ml.turn_running.store(false, Ordering::SeqCst);
            let prompt_sent = *prompt_at.lock().unwrap_or_else(|p| p.into_inner());
            tracing::info!(
                lane = %lane_id.0,
                run = %fence.run.0,
                stop = ?stop_reason,
                turn_ms = prompt_sent.elapsed().as_millis() as u64,
                ms = received.elapsed().as_millis() as u64,
                "timing: turn ended"
            );

            let seq = ml.event_seq.fetch_add(1, Ordering::SeqCst);
            me.emit_event(AgentEventFrame {
                fence: fence.clone(),
                seq,
                ts: now_ms(),
                event: AgentEvent::TurnEnded {
                    stop_reason,
                    snapshot,
                    head: head.clone(),
                    changed_during_review,
                },
            });

            if is_seat {
                let mut seat = me.seat.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(h) = head {
                    seat.update_lane_head(&lane_id, h);
                }
                if stop_reason == StopReason::EndTurn {
                    let short_summary: String = summary_text.chars().take(200).collect();
                    seat.record_completed_turn_for_fence(&lane_id, &fence, short_summary);
                } else {
                    seat.finish_turn_if_fence(&lane_id, &fence);
                }
            }
        });
    }

    fn handle_mcp_result(&self, res: McpResult) {
        let pending = self
            .pending_mcp
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&res.call_id);
        let Some(pending) = pending else {
            return;
        };
        // J & K: Only update the SPECIFIC lane's ProgressRecord, and ONLY after hub confirms `ok`.
        if res.ok
            && matches!(
                pending.tool.as_str(),
                "untread.progress_update"
                    | "progress_update"
                    | "untread.progress_get"
                    | "progress_get"
            )
            && let Some(ml) = self
                .lanes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&pending.lane)
                .cloned()
        {
            let mut guard = ml.progress.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(parsed) = ProgressRecord::from_json_value(pending.lane.clone(), &res.result)
            {
                *guard = Some(parsed);
            } else if matches!(
                pending.tool.as_str(),
                "untread.progress_update" | "progress_update"
            ) {
                let rec = guard.get_or_insert_with(|| {
                    ProgressRecord::new(pending.lane.clone(), "", "", "", "")
                });
                rec.apply_mcp_args(&pending.args);
            }
        }
        let _ = pending.reply.send(res);
    }

    fn handle_blob_chunk(&self, chunk: ut_protocol::api::BlobChunk) {
        let blob_ref = chunk.blob.clone();
        let blobs_dir = self.config.cache_dir.join("blobs");
        let rec = {
            let mut inflight = self
                .blob_in_flight
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            match inflight.remove(&blob_ref) {
                Some(r) => r,
                None => match BlobReceiver::new_in(blob_ref.clone(), &blobs_dir) {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::warn!(blob = %blob_ref.0, error = %e, "failed to create BlobReceiver");
                        return;
                    }
                },
            }
        };
        match rec.push(&chunk) {
            Ok(Ok(file)) => {
                self.received_blobs
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(blob_ref, file);
            }
            Ok(Err(next_rec)) => {
                self.blob_in_flight
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(blob_ref, next_rec);
            }
            Err(e) => {
                tracing::warn!(blob = %blob_ref.0, error = %e, "failed to receive HubToNode::Blob chunk");
            }
        }
    }

    async fn shutdown_all_inner(&self) {
        // 1. Abort all in-flight StartSessions and kill any spawned children.
        let starts: Vec<StartingHandle> = self
            .starting_lanes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain()
            .map(|(_, h)| h)
            .collect();
        for h in starts {
            h.cancel();
        }
        // 2. Kill all active RunCommand process groups.
        let cmds: Vec<RunningCommand> = self
            .running_commands
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain(..)
            .collect();
        for c in cmds {
            c.cancel();
        }
        // 3. Cancel & shut down all active ManagedLanes and MCP bridges.
        let all: Vec<Arc<ManagedLane>> = self
            .lanes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain()
            .map(|(_, ml)| ml)
            .collect();
        for ml in &all {
            ml.signal_cancel();
        }
        for ml in all {
            ml.shutdown_lane().await;
        }
        // 4. Drop any remaining received temp blobs, partial uploads, and pending MCP replies.
        self.clear_link_ephemeral_state();
        self.received_blobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }
}

/// What `Compact` answers: the session's context after compaction and its current slash commands.
fn compacted_outcome(lane: &Lane, via: Option<String>) -> CommandOutcome {
    CommandOutcome::Compacted {
        context_used: lane.context_used,
        context_size: lane.context_size,
        commands: lane.commands.clone(),
        via,
    }
}

/// Cloneable closure for reading a lane's live child OS PID while `run_loop` is running.
pub type LanePidLookup = Arc<dyn Fn(&LaneId) -> Option<u32> + Send + Sync>;

/// Core `/node/v1` runtime state.
pub struct NodeRuntime {
    inner: Arc<RuntimeInner>,
    out_rx: Option<mpsc::UnboundedReceiver<NodeFrame>>,
    #[cfg(unix)]
    mcp_rx: Option<mpsc::UnboundedReceiver<ForwardedMcpCall>>,
    lease_stop: Arc<Notify>,
    /// Stops the probe retry loop.
    probe_stop: watch::Sender<bool>,
}

impl NodeRuntime {
    pub fn new(config: NodeConfig) -> Self {
        // Sweep any orphaned temp blob files from prior runs under `<cache_dir>/blobs`.
        let blobs_dir = config.cache_dir.join("blobs");
        if blobs_dir.exists() {
            let _ = std::fs::remove_dir_all(&blobs_dir);
        }
        // And attachment files of sessions a crashed process never dropped.
        let _ = std::fs::remove_dir_all(config.cache_dir.join("attachments"));
        sweep_scratch_dirs(&config.cache_dir);
        let pins_path = config.cache_dir.join("external-pins.json");
        let pins = ExternalPinStore::load(&pins_path).unwrap_or_default();
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        #[cfg(unix)]
        let (mcp_tx, mcp_rx) = mpsc::unbounded_channel();
        let (rules_sync_tx, mut rules_sync_rx) = mpsc::unbounded_channel::<RulesSyncJob>();
        let (rules_done_tx, rules_done_rx) = watch::channel(0u64);
        let rules_home = config.home_dir.clone();
        tokio::spawn(async move {
            while let Some(job) = rules_sync_rx.recv().await {
                let home = rules_home.clone();
                let rules = job.rules;
                let outcome =
                    tokio::task::spawn_blocking(move || sync_managed_rules(&home, &rules))
                        .await
                        .unwrap_or_else(|e| CommandOutcome::Failed {
                            class: ProtoErrorClass::Other,
                            message: format!("rules sync task failed: {e}"),
                        });
                let _ = rules_done_tx.send(job.seq);
                let _ = job.reply.send(outcome);
            }
        });

        let seat = Arc::new(StdMutex::new(SeatController::new(DEFAULT_LEASE_MS)));
        let inner = Arc::new(RuntimeInner {
            config,
            seat: seat.clone(),
            pins: Arc::new(StdMutex::new(pins)),
            probe_book: Arc::new(StdMutex::new(ProbeBook::default())),
            probe_gate: Arc::new(TokioMutex::new(())),
            probe_wake: Arc::new(Notify::new()),
            lanes: Arc::new(StdMutex::new(HashMap::new())),
            starting_lanes: Arc::new(StdMutex::new(HashMap::new())),
            running_commands: Arc::new(StdMutex::new(Vec::new())),
            command_seqs: Arc::new(StdMutex::new(HashMap::new())),
            next_op_id: Arc::new(AtomicU64::new(0)),
            rules_seq: Arc::new(AtomicU64::new(0)),
            rules_done_rx,
            rules_sync_tx,
            session_refs: Arc::new(StdMutex::new(HashMap::new())),
            seen_commands: Arc::new(StdMutex::new(CommandCache::default())),
            in_flight_commands: Arc::new(StdMutex::new(HashSet::new())),
            watched_projects: Arc::new(StdMutex::new(HashMap::new())),
            draining: Arc::new(AtomicBool::new(false)),
            drain_deadline_ms: Arc::new(AtomicU64::new(0)),
            drain_timed_out: Arc::new(AtomicBool::new(false)),
            pending_mcp: Arc::new(StdMutex::new(HashMap::new())),
            blob_in_flight: Arc::new(StdMutex::new(HashMap::new())),
            journal: Arc::new(StdMutex::new(EventJournal::default())),
            received_blobs: Arc::new(StdMutex::new(HashMap::new())),
            out_tx,
            browser_mcp: Arc::new(StdRwLock::new(None)),
            #[cfg(unix)]
            mcp_tx,
        });

        // D: Independent lease-watcher task — keeps enforcing lease_ms even while disconnected!
        let lease_stop = Arc::new(Notify::new());
        let lease_stop_bg = lease_stop.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(50));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = lease_stop_bg.notified() => break,
                    _ = tick.tick() => {
                        let _ = seat.lock().unwrap_or_else(|p| p.into_inner()).check_lease(Instant::now());
                    }
                }
            }
        });

        let (probe_stop, probe_stop_rx) = watch::channel(false);
        if inner.config.probe_on_connect {
            spawn_probe_retries(
                Arc::downgrade(&inner),
                inner.probe_wake.clone(),
                probe_stop_rx,
            );
        }

        Self {
            inner,
            out_rx: Some(out_rx),
            #[cfg(unix)]
            mcp_rx: Some(mcp_rx),
            lease_stop,
            probe_stop,
        }
    }

    /// Configures an opt-in stdio browser MCP server (default off; never injected into `ReadOnly`
    /// sessions or one-shot light roles).
    pub fn with_browser_mcp(self, cfg: BrowserMcpConfig) -> Self {
        *self
            .inner
            .browser_mcp
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(cfg);
        self
    }

    pub fn seat_handle(&self) -> Arc<StdMutex<SeatController>> {
        self.inner.seat.clone()
    }

    /// Return the OS PID of the currently running ACP agent child for `lane`, if any.
    pub fn lane_child_pid(&self, lane: &LaneId) -> Option<u32> {
        let pid = self
            .inner
            .lanes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(lane)
            .map(|ml| ml.child_pid.load(Ordering::SeqCst))
            .unwrap_or(0);
        (pid > 0).then_some(pid)
    }

    /// Cloneable PID lookup closure usable concurrently while `run_loop` borrows `&mut self`.
    pub fn lane_pid_lookup(&self) -> LanePidLookup {
        let lanes = self.inner.lanes.clone();
        Arc::new(move |lane: &LaneId| {
            let pid = lanes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(lane)
                .map(|ml| ml.child_pid.load(Ordering::SeqCst))
                .unwrap_or(0);
            (pid > 0).then_some(pid)
        })
    }

    /// Build [`NodeHello`] for handshake authentication or pairing.
    pub async fn build_hello(&self, run_probes: bool) -> NodeHello {
        let agent_probes = if run_probes {
            self.inner.probe_all_agents().await
        } else {
            self.inner.probe_list()
        };
        let exts = self
            .inner
            .pins
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .to_external_versions();
        let epoch_seen = self
            .inner
            .seat
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .epoch_seen();
        let sessions = self.inner.live_sessions();
        let target_rules_seq = self.inner.rules_seq.load(Ordering::SeqCst);
        self.inner.wait_for_rules_seq(target_rules_seq).await;
        let rules_home = self.inner.config.home_dir.clone();
        let rules_hash = tokio::task::spawn_blocking(move || read_current_rules_hash(&rules_home))
            .await
            .unwrap_or(None);
        NodeHello {
            hello: ChannelHello {
                protocol: PROTOCOL_VERSION,
                version: build_version_report(exts),
                expect_hub: self.inner.config.expect_hub.clone(),
            },
            platform: self.inner.config.platform.clone(),
            agents: agent_probes,
            sessions,
            epoch_seen,
            rules_hash,
        }
    }

    /// Probe all configured agents and return live [`AgentProbe`] results.
    pub async fn probe_all_agents(&self) -> Vec<AgentProbe> {
        self.inner.probe_all_agents().await
    }

    /// Execute one [`NodeCommand`] with idempotent deduplication on `cmd.id`.
    pub async fn handle_command(&mut self, cmd: NodeCommand) -> CommandResult {
        self.inner.execute_command(cmd).await
    }

    /// Explicitly cancel & shut down every managed lane, starting lane, running command, and MCP
    /// bridge before process exit (B).
    pub async fn shutdown_all(&mut self) {
        self.lease_stop.notify_waiters();
        let _ = self.probe_stop.send(true);
        self.inner.shutdown_all_inner().await;
    }

    /// Drain any `NodeFrame::Event` frames sitting in `out_rx` on disconnect into `SeatController`'s
    /// buffer (in original order ahead of newer post-disconnect events), preserving non-Event frames
    /// in `out_tx` (同批 5).
    fn drain_out_rx_events_into_seat(
        &self,
        out_rx: &mut mpsc::UnboundedReceiver<NodeFrame>,
        first_unsent: Option<AgentEventFrame>,
    ) {
        let mut events = Vec::new();
        if let Some(ev) = first_unsent {
            events.push(ev);
        }
        let mut non_events = Vec::new();
        while let Ok(frame) = out_rx.try_recv() {
            match frame {
                NodeFrame::Event(ev) => events.push(ev),
                other => non_events.push(other),
            }
        }
        for other in non_events {
            let _ = self.inner.out_tx.send(other);
        }
        if !events.is_empty() {
            self.inner
                .seat
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .requeue_buffered_events_front(events);
        }
    }

    /// Drain any `NodeFrame::Event` frames currently queued in `out_rx` (preserving non-Event
    /// frames in `out_tx`), drop stale-epoch events, re-buffer any currently fenced events, and
    /// return the sendable events in arrival order so a `HeartbeatAck` / reconnect flush can merge
    /// and sort them with buffered events without letting higher-`seq` frames overtake lower ones.
    fn take_sendable_out_rx_events(
        &self,
        out_rx: &mut mpsc::UnboundedReceiver<NodeFrame>,
    ) -> Vec<AgentEventFrame> {
        let mut events = Vec::new();
        let mut non_events = Vec::new();
        while let Ok(frame) = out_rx.try_recv() {
            match frame {
                NodeFrame::Event(ev) => events.push(ev),
                other => non_events.push(other),
            }
        }
        for other in non_events {
            let _ = self.inner.out_tx.send(other);
        }
        if events.is_empty() {
            return events;
        }
        let mut seat = self.inner.seat.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        let mut sendable = Vec::with_capacity(events.len());
        for ev in events {
            let is_seat = ev.fence.epoch.is_some();
            if let Some(ep) = ev.fence.epoch
                && seat.epoch_seen().is_some_and(|seen| seen > ep)
            {
                continue;
            }
            match seat.can_start_turn(is_seat, ev.fence.epoch, now) {
                Ok(()) => sendable.push(ev),
                Err(FenceError::NoSeat | FenceError::EpochMismatch { .. }) => {}
                Err(
                    FenceError::Disconnected | FenceError::LeaseExpired { .. } | FenceError::Fenced,
                ) => {
                    seat.buffer_event(ev);
                }
            }
        }
        sendable
    }

    /// Merge any already-enqueued sendable `out_rx` events with `buffered_events` and flush them
    /// in per-fence `seq` order during `run_loop` startup before entering the `select!` loop.
    async fn flush_reconnect_buffered_events(
        &mut self,
        link: &mut RelayLink,
        buffered_events: Vec<AgentEventFrame>,
    ) -> Result<(), LinkError> {
        if buffered_events.is_empty() {
            return Ok(());
        }
        let mut rx_opt = self.out_rx.take();
        let mut to_flush = if let Some(ref mut rx) = rx_opt {
            self.take_sendable_out_rx_events(rx)
        } else {
            Vec::new()
        };
        to_flush.extend(buffered_events);
        let res = self
            .flush_buffered_events(link, to_flush, rx_opt.as_mut())
            .await;
        self.out_rx = rx_opt;
        res
    }

    /// Flush buffered events over `link` in order; on send failure marks disconnect, drains any
    /// queued `out_rx` events ahead of post-disconnect buffered events, and puts `unsent` at the
    /// very front so `[unsent..., out_rx..., post_disconnect...]` preserves exact seq order (必修 2 + 同批 5).
    async fn flush_buffered_events(
        &self,
        link: &mut RelayLink,
        mut buffered_events: Vec<AgentEventFrame>,
        out_rx: Option<&mut mpsc::UnboundedReceiver<NodeFrame>>,
    ) -> Result<(), LinkError> {
        order_events_per_fence_by_seq(&mut buffered_events);
        let mut iter = buffered_events.into_iter();
        while let Some(ev) = iter.next() {
            if let Err(e) = link.send_frame(&NodeFrame::Event(ev.clone())).await {
                let mut unsent = Vec::new();
                unsent.push(ev);
                unsent.extend(iter);
                self.inner
                    .seat
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .on_disconnect();
                if let Some(rx) = out_rx {
                    self.drain_out_rx_events_into_seat(rx, None);
                }
                self.inner
                    .seat
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .requeue_buffered_events_front(unsent);
                return Err(e);
            }
        }
        Ok(())
    }

    /// Re-send journaled events past the hub's `runs` cursors (relay contract, *Loss and
    /// reconciliation* ②). Seat events of an epoch we have since lost are not re-sent.
    /// Ranges it can't resend (dropped from a full buffer or journal) go as `EventsLost`, in seq
    /// order with the rest, so the hub records them and moves on instead of waiting. `all`: a new
    /// link, resend everything; otherwise what was sent just now is assumed still in flight.
    async fn resend_journal(
        &self,
        link: &mut RelayLink,
        runs: &[ut_protocol::node::RunCursor],
        all: bool,
    ) -> Result<(), LinkError> {
        let (lost, seen) = {
            let mut seat = self.inner.seat.lock().unwrap_or_else(|p| p.into_inner());
            (seat.take_lost(), seat.epoch_seen())
        };
        let missing = {
            let mut j = self.inner.journal.lock().unwrap_or_else(|p| p.into_inner());
            for (fence, seq, reason) in lost {
                j.note_lost(&fence, seq, reason);
            }
            j.resend_after(runs, all)
        };
        for r in missing {
            let fence = r.fence();
            if let (Some(ep), Some(seen)) = (fence.epoch, seen)
                && seen > ep
            {
                continue;
            }
            let frame = match r {
                Resend::Event(ev) => NodeFrame::Event(ev),
                Resend::Lost(l) => NodeFrame::EventsLost(l),
            };
            link.send_frame(&frame).await?;
        }
        Ok(())
    }

    /// Re-send authoritative snapshots after a resumed connection. These frames have no cursor,
    /// so journal and buffered event replay must complete before this method is called.
    async fn send_reconciliation(&self, link: &mut RelayLink) -> Result<(), LinkError> {
        for frame in [
            self.inner.build_version_frame(),
            NodeFrame::Probes {
                agents: self.inner.probe_list(),
            },
        ] {
            link.send_frame(&frame).await?;
        }
        for report in self.inner.all_watched_projects() {
            link.send_frame(&NodeFrame::ProjectFile(report)).await?;
        }
        Ok(())
    }

    /// Run the duplex `/node/v1` event loop on an authenticated [`RelayLink`] until closed or
    /// `shutdown_rx` signals stop.
    pub async fn run_loop(
        &mut self,
        link: &mut RelayLink,
        welcome: NodeWelcome,
        mut shutdown_rx: oneshot::Receiver<()>,
    ) -> Result<(), LinkError> {
        //同批 5: Move any stray `NodeFrame::Event` left in `out_rx` before reconnect into the seat
        // buffer BEFORE `on_reconnect`, so SameEpoch flushes them in strict seq order and
        // EpochChanged discards stale-epoch events completely!
        if let Some(ref mut rx) = self.out_rx {
            let mut stray_events = Vec::new();
            let mut non_events = Vec::new();
            while let Ok(frame) = rx.try_recv() {
                match frame {
                    NodeFrame::Event(ev) => stray_events.push(ev),
                    other => non_events.push(other),
                }
            }
            for other in non_events {
                let _ = self.inner.out_tx.send(other);
            }
            if !stray_events.is_empty() {
                self.inner
                    .seat
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .requeue_buffered_events_front(stray_events);
            }
        }

        link.attach_journal(self.inner.journal.clone());
        // The hub's global epoch, when it sends one, settles same-or-moved at once; only an old hub
        // without it leaves us waiting for the first `HeartbeatAck` (`AwaitingEpoch`).
        let hub_epoch = welcome
            .epoch
            .or_else(|| welcome.seat.as_ref().map(|s| s.epoch));
        let welcome_runs = welcome.runs.clone();
        let reconnect_outcome = self
            .inner
            .seat
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .on_reconnect(welcome.lease_ms, hub_epoch, welcome.seat, Instant::now());

        // Sent before the drop but past the hub's cursor: lost on the way. These are older than
        // anything buffered, so they go first.
        if let Err(e) = self.resend_journal(link, &welcome_runs, true).await {
            self.inner
                .seat
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .on_disconnect();
            self.inner.clear_link_ephemeral_state();
            return Err(e);
        }

        // C: Act on every ReconnectOutcome variant (never drop!).
        // Flush surviving non-seat buffered events on Fresh/EpochChanged/AwaitingEpoch as well so
        // live post-reconnect events can never overtake older buffered events.
        let mut reconcile_after_epoch = false;
        let mut reconcile_after_ack = false;
        match reconnect_outcome {
            ReconnectOutcome::SameEpoch {
                buffered_events, ..
            } => {
                if let Err(e) = self
                    .flush_reconnect_buffered_events(link, buffered_events)
                    .await
                {
                    self.inner.clear_link_ephemeral_state();
                    return Err(e);
                }
                if !reconcile_after_epoch {
                    reconcile_after_epoch = true;
                }
            }
            ReconnectOutcome::EpochChanged {
                old_epoch,
                stale_reports,
                git_targets,
                buffered_events,
                ..
            } => {
                self.inner.cleanup_revoked_lanes(old_epoch);
                if let Err(e) = self
                    .flush_reconnect_buffered_events(link, buffered_events)
                    .await
                {
                    self.inner.clear_link_ephemeral_state();
                    return Err(e);
                }
                let hydrated = populate_stale_git_info_async(stale_reports, git_targets).await;
                for sr in hydrated {
                    if let Err(e) = link.send_frame(&NodeFrame::StaleReport(sr)).await {
                        self.inner
                            .seat
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .on_disconnect();
                        self.inner.clear_link_ephemeral_state();
                        return Err(e);
                    }
                }
                if !reconcile_after_epoch {
                    reconcile_after_epoch = true;
                }
            }
            ReconnectOutcome::AwaitingEpoch { buffered_events } => {
                // Keep all buffered events behind the immediate Heartbeat. The Ack resolves
                // whether the seat epoch survived before anything buffered can be released.
                // Send an immediate Heartbeat so the hub replies with HeartbeatAck { epoch }
                // and resolves whether our fenced lanes stay on the same epoch or get revoked.
                let sessions = self.inner.live_sessions();
                let hb = NodeFrame::Heartbeat(ut_protocol::node::Heartbeat {
                    ts: now_ms(),
                    sessions,
                });
                if let Err(e) = link.send_frame(&hb).await {
                    self.inner
                        .seat
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .on_disconnect();
                    self.inner.clear_link_ephemeral_state();
                    return Err(e);
                }
                // The first HeartbeatAck resolves the epoch before buffered events and snapshots
                // can be sent.
                self.inner
                    .seat
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .requeue_buffered_events_front(buffered_events);
                reconcile_after_ack = true;
            }
            ReconnectOutcome::Fresh { buffered_events } => {
                if let Err(e) = self
                    .flush_reconnect_buffered_events(link, buffered_events)
                    .await
                {
                    self.inner.clear_link_ephemeral_state();
                    return Err(e);
                }
            }
        }

        // Reconciliation frames have no cursor. For a resumed connection with an already known
        // epoch, send them after journal/event replay. AwaitingEpoch defers them until the first
        // HeartbeatAck resolves the epoch.
        if reconcile_after_epoch
            && !reconcile_after_ack
            && let Err(e) = self.send_reconciliation(link).await
        {
            self.inner
                .seat
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .on_disconnect();
            self.inner.clear_link_ephemeral_state();
            return Err(e);
        }

        // I & Q: Probe agents asynchronously right after connect and emit Probes + Version.
        if self.inner.config.probe_on_connect {
            let inner_p = self.inner.clone();
            tokio::spawn(async move { inner_p.probe_on_connect().await });
        }

        let mut out_rx = self
            .out_rx
            .take()
            .expect("run_loop called with active out_rx");
        #[cfg(unix)]
        let mut mcp_rx = self
            .mcp_rx
            .take()
            .expect("run_loop called with active mcp_rx");

        let hb_ms = u64::from(welcome.heartbeat_ms.max(50));
        let mut hb_tick = tokio::time::interval(Duration::from_millis(hb_ms));
        hb_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut watch_tick = tokio::time::interval(Duration::from_secs(2));
        watch_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let mut drained_on_disconnect = false;
        let result = loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    break Ok(());
                }
                _ = hb_tick.tick() => {
                    self.inner.update_drain_state(now_ms());
                    let _ = self
                        .inner
                        .seat
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .check_lease(Instant::now());
                    let sessions = self.inner.live_sessions();
                    let hb = NodeFrame::Heartbeat(ut_protocol::node::Heartbeat {
                        ts: now_ms(),
                        sessions,
                    });
                    if let Err(e) = link.send_frame(&hb).await {
                        self.inner.seat.lock().unwrap_or_else(|p| p.into_inner()).on_disconnect();
                        break Err(e);
                    }
                }
                _ = watch_tick.tick() => {
                    let mut failed = None;
                    for report in self.inner.poll_watched_projects() {
                        if let Err(e) = link.send_frame(&NodeFrame::ProjectFile(report)).await {
                            self.inner.seat.lock().unwrap_or_else(|p| p.into_inner()).on_disconnect();
                            failed = Some(e);
                            break;
                        }
                    }
                    if let Some(e) = failed {
                        break Err(e);
                    }
                }
                Some(frame) = out_rx.recv() => {
                    // Re-verify epoch/fence right before writing an Event over the wire (同批 5).
                    if let NodeFrame::Event(ev) = frame {
                        let decision = {
                            let mut seat = self.inner.seat.lock().unwrap_or_else(|p| p.into_inner());
                            let is_seat = ev.fence.epoch.is_some();
                            if let Some(ep) = ev.fence.epoch
                                && seat.epoch_seen().is_some_and(|seen| seen > ep)
                            {
                                0u8 // stale -> drop
                            } else {
                                match seat.can_start_turn(is_seat, ev.fence.epoch, Instant::now()) {
                                    Ok(()) => 1u8, // send now
                                    Err(FenceError::NoSeat | FenceError::EpochMismatch { .. }) => 0u8,
                                    Err(
                                        FenceError::Disconnected
                                        | FenceError::LeaseExpired { .. }
                                        | FenceError::Fenced,
                                    ) => {
                                        seat.buffer_event(ev.clone());
                                        2u8 // buffered
                                    }
                                }
                            }
                        };
                        if decision == 1
                            && let Err(e) = link.send_frame(&NodeFrame::Event(ev.clone())).await
                        {
                            self.inner.seat.lock().unwrap_or_else(|p| p.into_inner()).on_disconnect();
                            self.drain_out_rx_events_into_seat(&mut out_rx, Some(ev));
                            drained_on_disconnect = true;
                            break Err(e);
                        }
                    } else if let Err(e) = link.send_frame(&frame).await {
                        self.inner.seat.lock().unwrap_or_else(|p| p.into_inner()).on_disconnect();
                        self.drain_out_rx_events_into_seat(&mut out_rx, None);
                        drained_on_disconnect = true;
                        break Err(e);
                    }
                }
                Some(fwd) = recv_mcp(&mut mcp_rx) => {
                    let call_id = fwd.call.call_id.clone();
                    let pending = PendingMcp {
                        lane: fwd.lane,
                        tool: fwd.call.tool.clone(),
                        args: fwd.call.args.clone(),
                        reply: fwd.reply,
                    };
                    {
                        let mut map = self
                            .inner
                            .pending_mcp
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        map.retain(|_, p| !p.reply.is_closed());
                        map.insert(call_id.clone(), pending);
                    }
                    if let Err(e) = link.send_frame(&NodeFrame::McpCall(fwd.call)).await {
                        self.inner
                            .pending_mcp
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .remove(&call_id);
                        self.inner.seat.lock().unwrap_or_else(|p| p.into_inner()).on_disconnect();
                        break Err(e);
                    }
                }
                inbound = link.recv_frame() => {
                    match inbound {
                        Ok(None) => {
                            self.inner.seat.lock().unwrap_or_else(|p| p.into_inner()).on_disconnect();
                            break Ok(());
                        }
                        Ok(Some(IncomingHubFrame::UnknownCommand { id, cmd_tag })) => {
                            let res = CommandResult {
                                id,
                                outcome: CommandOutcome::Rejected {
                                    reason: format!("unsupported command variant: {cmd_tag}"),
                                },
                            };
                            if let Err(e) = link.send_frame(&NodeFrame::Result(res)).await {
                                self.inner.seat.lock().unwrap_or_else(|p| p.into_inner()).on_disconnect();
                                break Err(e);
                            }
                        }
                        Ok(Some(IncomingHubFrame::Unknown { .. })) => {}
                        Ok(Some(IncomingHubFrame::Known(frame))) => {
                            match frame {
                                HubToNode::HeartbeatAck { epoch, runs, .. } => {
                                    let outcome = self
                                        .inner
                                        .seat
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner())
                                        .on_heartbeat_ack(epoch, Instant::now());
                                    if let Err(e) = self.resend_journal(link, &runs, false).await {
                                        self.inner.seat.lock().unwrap_or_else(|p| p.into_inner()).on_disconnect();
                                        break Err(e);
                                    }
                                    match outcome {
                                        AckOutcome::LeaseRenewed { buffered_events, .. } => {
                                            // Merge any already-queued `out_rx` events with buffered
                                            // events before flushing so higher-seq buffered frames
                                            // never overtake lower-seq `out_rx` frames.
                                            if !buffered_events.is_empty() {
                                                let mut to_flush =
                                                    self.take_sendable_out_rx_events(&mut out_rx);
                                                to_flush.extend(buffered_events);
                                                if let Err(e) = self
                                                    .flush_buffered_events(
                                                        link,
                                                        to_flush,
                                                        Some(&mut out_rx),
                                                    )
                                                    .await
                                                {
                                                    drained_on_disconnect = true;
                                                    break Err(e);
                                                }
                                            }
                                        }
                                        AckOutcome::EpochRevoked {
                                            old_epoch,
                                            stale_reports,
                                            git_targets,
                                            buffered_events,
                                            ..
                                        } => {
                                            // U: Clean up managed lanes, starting lanes, RunCommands & bridges!
                                            self.inner.cleanup_revoked_lanes(old_epoch);
                                            if !buffered_events.is_empty() {
                                                let mut to_flush =
                                                    self.take_sendable_out_rx_events(&mut out_rx);
                                                to_flush.extend(buffered_events);
                                                if let Err(e) = self
                                                    .flush_buffered_events(
                                                        link,
                                                        to_flush,
                                                        Some(&mut out_rx),
                                                    )
                                                    .await
                                                {
                                                    drained_on_disconnect = true;
                                                    break Err(e);
                                                }
                                            }
                                            let hydrated = populate_stale_git_info_async(stale_reports, git_targets).await;
                                            let mut stale_err = None;
                                            for sr in hydrated {
                                                if let Err(e) = link.send_frame(&NodeFrame::StaleReport(sr)).await {
                                                    self.inner
                                                        .seat
                                                        .lock()
                                                        .unwrap_or_else(|p| p.into_inner())
                                                        .on_disconnect();
                                                    stale_err = Some(e);
                                                    break;
                                                }
                                            }
                                            if let Some(e) = stale_err {
                                                break Err(e);
                                            }
                                        }
                                    }
                                    if reconcile_after_ack {
                                        let mut to_flush = self.take_sendable_out_rx_events(&mut out_rx);
                                        let buffered_events = self
                                            .inner
                                            .seat
                                            .lock()
                                            .unwrap_or_else(|p| p.into_inner())
                                            .take_buffered_events();
                                        to_flush.extend(buffered_events);
                                        if let Err(e) = self
                                            .flush_buffered_events(link, to_flush, Some(&mut out_rx))
                                            .await
                                        {
                                            drained_on_disconnect = true;
                                            break Err(e);
                                        }
                                        if let Err(e) = self.send_reconciliation(link).await {
                                            self.inner
                                                .seat
                                                .lock()
                                                .unwrap_or_else(|p| p.into_inner())
                                                .on_disconnect();
                                            break Err(e);
                                        }
                                        reconcile_after_ack = false;
                                    }
                                }
                                HubToNode::Command(cmd) => {
                                    // 必修 1: Inline control commands + ordered StartSession cancellation handle.
                                    self.inner.handle_incoming_command(cmd);
                                }
                                HubToNode::McpResult(res) => {
                                    self.inner.handle_mcp_result(res);
                                }
                                HubToNode::Blob(chunk) => {
                                    self.inner.handle_blob_chunk(chunk);
                                }
                                HubToNode::Refused(r) => {
                                    self.inner.seat.lock().unwrap_or_else(|p| p.into_inner()).on_disconnect();
                                    // 低: Shut down all active lanes/commands before returning Refused.
                                    self.inner.shutdown_all_inner().await;
                                    break Err(LinkError::Refused(r));
                                }
                                HubToNode::Challenge(_)
                                | HubToNode::Welcome(_)
                                | HubToNode::PairResult(_)
                                | HubToNode::BlobAck { .. } => {}
                            }
                        }
                        Err(e) => {
                            self.inner.seat.lock().unwrap_or_else(|p| p.into_inner()).on_disconnect();
                            break Err(e);
                        }
                    }
                }
            }
        };

        // 同批 5: If we exited due to disconnect (and did not already drain into the seat buffer
        // ahead of re-queued unsent events), transfer remaining `out_rx` events now.
        if !drained_on_disconnect
            && !self
                .inner
                .seat
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_connected()
        {
            self.drain_out_rx_events_into_seat(&mut out_rx, None);
        }

        self.inner.clear_link_ephemeral_state();

        self.out_rx = Some(out_rx);
        #[cfg(unix)]
        {
            self.mcp_rx = Some(mcp_rx);
        }
        result
    }
}

async fn read_bounded<R: AsyncRead + Unpin>(mut reader: R, max_bytes: usize) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out.len() < max_bytes {
                    let take = (max_bytes - out.len()).min(n);
                    out.extend_from_slice(&buf[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
        }
    }
    (out, truncated)
}

impl Drop for NodeRuntime {
    fn drop(&mut self) {
        self.lease_stop.notify_waiters();
        let _ = self.probe_stop.send(true);
    }
}

/// Retries failed probes on their backoff schedule and reports each pass ([`crate::probes`]). Holds the
/// runtime weakly: it ends with the runtime or on `stop`.
fn spawn_probe_retries(
    inner: std::sync::Weak<RuntimeInner>,
    wake: Arc<Notify>,
    mut stop: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        loop {
            if *stop.borrow() {
                return;
            }
            let next = match inner.upgrade() {
                Some(i) => i
                    .probe_book
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .next_retry_at(),
                None => return,
            };
            let woke_for_retry = match next {
                Some(at) => tokio::select! {
                    _ = tokio::time::sleep_until(at.into()) => true,
                    _ = wake.notified() => false,
                    _ = stop.changed() => return,
                },
                None => tokio::select! {
                    _ = wake.notified() => false,
                    _ = stop.changed() => return,
                },
            };
            if !woke_for_retry {
                continue;
            }
            let Some(i) = inner.upgrade() else { return };
            let due = i
                .probe_book
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .due_retries(Instant::now());
            if !due.is_empty() {
                i.probe_agents(&due).await;
                i.report_probes();
            }
        }
    });
}

fn kill_pid_group(pid: u32) {
    // `kill -- -0` would signal our own process group (R3-L3); callers check too, this is the backstop.
    if pid == 0 {
        return;
    }
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    let _ = pid;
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

async fn is_git_repo_async(path: PathBuf) -> bool {
    tokio::task::spawn_blocking(move || is_git_repo(&path))
        .await
        .unwrap_or(false)
}

/// Ensure buffered events sharing the same `(lane, run, attempt, epoch)` fence are ordered by
/// ascending `seq` while preserving relative positions across distinct fences.
fn order_events_per_fence_by_seq(events: &mut [AgentEventFrame]) {
    if events.len() < 2 {
        return;
    }
    let mut slots_by_fence: HashMap<(String, String, u32, Option<Epoch>), Vec<usize>> =
        HashMap::new();
    for (idx, ev) in events.iter().enumerate() {
        slots_by_fence
            .entry((
                ev.fence.lane.0.clone(),
                ev.fence.run.0.clone(),
                ev.fence.attempt,
                ev.fence.epoch,
            ))
            .or_default()
            .push(idx);
    }
    for indices in slots_by_fence.into_values() {
        if indices.len() < 2 {
            continue;
        }
        let already_sorted = indices
            .windows(2)
            .all(|w| events[w[0]].seq <= events[w[1]].seq);
        if already_sorted {
            continue;
        }
        let mut group: Vec<AgentEventFrame> = indices.iter().map(|&i| events[i].clone()).collect();
        group.sort_by_key(|ev| ev.seq);
        for (&slot, ev) in indices.iter().zip(group) {
            events[slot] = ev;
        }
    }
}

/// The agent's own output (what the owner waits for), by kind, for the timing log.
fn output_kind(ev: &AgentEvent) -> Option<&'static str> {
    match ev {
        AgentEvent::MessageChunk { .. } | AgentEvent::MessageDone { .. } => Some("message"),
        AgentEvent::ThoughtChunk { .. } => Some("thought"),
        AgentEvent::ToolCall { .. } => Some("tool"),
        AgentEvent::Plan { .. } => Some("plan"),
        _ => None,
    }
}

fn now_ms() -> TsMs {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as TsMs)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use ut_protocol::api::types::{AgentSlot, AgentSpec, HandoffId, RunId};
    use ut_protocol::node::SeatGrant;

    fn test_runtime(tmp: &TempDir) -> NodeRuntime {
        NodeRuntime::new(NodeConfig {
            platform: "macos".into(),
            home_dir: tmp.path().join("home"),
            cache_dir: tmp.path().join("cache"),
            node_exe: PathBuf::from("/bin/true"),
            expect_hub: None,
            headless: false,
            agents: HashMap::new(),
            supervisor: SupervisorConfig::default(),
            rollover: RolloverConfig::default(),
            run_command_timeout: DEFAULT_RUN_COMMAND_TIMEOUT,
            run_command_max_output_bytes: DEFAULT_RUN_COMMAND_MAX_OUTPUT_BYTES,
            probe_on_connect: false,
            probe: crate::probes::ProbeOptions::default(),
        })
    }

    fn ev_frame(lane: &str, run: &str, epoch: Option<Epoch>, seq: u64) -> AgentEventFrame {
        AgentEventFrame {
            fence: Fence {
                lane: LaneId(lane.into()),
                run: RunId(run.into()),
                attempt: 1,
                epoch,
            },
            seq,
            ts: seq as i64,
            event: AgentEvent::MessageChunk {
                item: "m1".into(),
                text: format!("seq-{seq}"),
            },
        }
    }

    #[tokio::test]
    async fn drain_rejects_new_work_but_keeps_control_commands_and_records_deadline() {
        let tmp = TempDir::new().unwrap();
        let mut rt = test_runtime(&tmp);
        let deadline = now_ms() + 10_000;
        let drain = NodeCommand {
            id: "drain-1".into(),
            cmd: NodeCmd::Drain { deadline },
        };
        assert_eq!(rt.handle_command(drain).await.outcome, CommandOutcome::Ok);
        assert!(rt.inner.draining.load(Ordering::SeqCst));
        assert_eq!(
            rt.inner.drain_deadline_ms.load(Ordering::SeqCst),
            deadline as u64
        );

        let rejected = rt
            .handle_command(NodeCommand {
                id: "probe-1".into(),
                cmd: NodeCmd::Probe {
                    agent: AgentSpec {
                        agent: AgentId("missing".into()),
                        model: None,
                        thinking: None,
                    },
                },
            })
            .await;
        assert!(
            matches!(rejected.outcome, CommandOutcome::Rejected { ref reason } if reason == "node is draining")
        );

        let control = rt
            .handle_command(NodeCommand {
                id: "cancel-1".into(),
                cmd: NodeCmd::Cancel {
                    fence: Fence {
                        lane: LaneId("console:main".into()),
                        run: RunId("run-1".into()),
                        attempt: 1,
                        epoch: None,
                    },
                },
            })
            .await;
        assert_eq!(control.outcome, CommandOutcome::Ok);

        rt.inner.update_drain_state(deadline + 1);
        assert!(rt.inner.drain_timed_out());
        rt.shutdown_all().await;
    }

    #[tokio::test]
    async fn late_heartbeat_ack_merges_out_rx_and_buffered_events_in_seq_order() {
        let tmp = TempDir::new().unwrap();
        let mut rt = test_runtime(&tmp);
        let mut out_rx = rt.out_rx.take().unwrap();
        let t0 = Instant::now();

        // Grant seat epoch 1 with a short lease.
        {
            let mut seat = rt.inner.seat.lock().unwrap();
            seat.on_reconnect(
                100,
                Some(1),
                Some(SeatGrant {
                    epoch: 1,
                    slot: AgentSlot::Primary,
                    agent: AgentSpec {
                        agent: AgentId("agy".into()),
                        model: None,
                        thinking: None,
                    },
                    handoff: HandoffId("ho-1".into()),
                }),
                t0,
            );
        }

        // Simulate pre-expiry seq=10 sitting in out_rx, non-event frame sitting in out_rx,
        // and post-expiry seq=11 buffered in seat.
        rt.inner
            .out_tx
            .send(NodeFrame::Event(ev_frame(
                "console:main",
                "r1",
                Some(1),
                10,
            )))
            .unwrap();
        rt.inner
            .out_tx
            .send(NodeFrame::Result(CommandResult {
                id: "keep-me".into(),
                outcome: CommandOutcome::Ok,
            }))
            .unwrap();
        {
            let mut seat = rt.inner.seat.lock().unwrap();
            seat.buffer_event(ev_frame("console:main", "r1", Some(1), 11));
        }

        // Late HeartbeatAck arrives before out_rx is drained, AND a live seq=12 lands in out_rx.
        let buffered_events = match rt
            .inner
            .seat
            .lock()
            .unwrap()
            .on_heartbeat_ack(1, Instant::now())
        {
            AckOutcome::LeaseRenewed {
                buffered_events, ..
            } => buffered_events,
            other => panic!("expected LeaseRenewed: {other:?}"),
        };
        rt.inner
            .out_tx
            .send(NodeFrame::Event(ev_frame(
                "console:main",
                "r1",
                Some(1),
                12,
            )))
            .unwrap();

        let mut to_flush = rt.take_sendable_out_rx_events(&mut out_rx);
        to_flush.extend(buffered_events);
        order_events_per_fence_by_seq(&mut to_flush);
        let seqs: Vec<u64> = to_flush.iter().map(|e| e.seq).collect();
        assert_eq!(
            seqs,
            vec![10, 11, 12],
            "late HeartbeatAck must never let buffered seq=11 overtake out_rx seq=10"
        );

        // Non-event frame must have been preserved in out_rx.
        let preserved = out_rx.try_recv().expect("non-event frame must remain");
        assert!(matches!(preserved, NodeFrame::Result(r) if r.id == "keep-me"));

        // EpochRevoked via HeartbeatAck: stale seat event in out_rx must be dropped while
        // non-seat out_rx seq=1 + buffered seq=2 + live out_rx seq=3 stay in strict ascending order.
        rt.inner
            .out_tx
            .send(NodeFrame::Event(ev_frame(
                "console:main",
                "r1",
                Some(1),
                99,
            )))
            .unwrap();
        rt.inner
            .out_tx
            .send(NodeFrame::Event(ev_frame("patrol:1", "p1", None, 1)))
            .unwrap();
        {
            let mut seat = rt.inner.seat.lock().unwrap();
            seat.buffer_event(ev_frame("console:main", "r1", Some(1), 100));
            seat.buffer_event(ev_frame("patrol:1", "p1", None, 2));
        }
        let non_seat_buffered = match rt
            .inner
            .seat
            .lock()
            .unwrap()
            .on_heartbeat_ack(2, Instant::now())
        {
            AckOutcome::EpochRevoked {
                buffered_events, ..
            } => buffered_events,
            other => panic!("expected EpochRevoked: {other:?}"),
        };
        rt.inner
            .out_tx
            .send(NodeFrame::Event(ev_frame("patrol:1", "p1", None, 3)))
            .unwrap();

        let mut to_flush_revoked = rt.take_sendable_out_rx_events(&mut out_rx);
        to_flush_revoked.extend(non_seat_buffered);
        order_events_per_fence_by_seq(&mut to_flush_revoked);
        assert!(
            to_flush_revoked.iter().all(|e| e.fence.epoch.is_none()),
            "stale seat events must be dropped on EpochRevoked: {to_flush_revoked:?}"
        );
        let patrol_seqs: Vec<u64> = to_flush_revoked.iter().map(|e| e.seq).collect();
        assert_eq!(patrol_seqs, vec![1, 2, 3]);

        // L1 + L4: `clear_link_ephemeral_state` drops pending MCP reply channels (failing fast)
        // and clears partial in-flight blobs.
        let (mcp_tx, mcp_rx) = oneshot::channel();
        rt.inner.pending_mcp.lock().unwrap().insert(
            "call-disconnect".into(),
            PendingMcp {
                lane: LaneId("console:main".into()),
                tool: "untread.send".into(),
                args: serde_json::json!({}),
                reply: mcp_tx,
            },
        );
        let blob_ref = BlobRef("blob:0000".into());
        let rec = BlobReceiver::new_in(blob_ref.clone(), &tmp.path().join("blobs")).unwrap();
        rt.inner
            .blob_in_flight
            .lock()
            .unwrap()
            .insert(blob_ref, rec);
        rt.inner.clear_link_ephemeral_state();
        assert!(rt.inner.pending_mcp.lock().unwrap().is_empty());
        assert!(rt.inner.blob_in_flight.lock().unwrap().is_empty());
        assert!(
            mcp_rx.await.is_err(),
            "pending MCP oneshot must fail immediately on disconnect"
        );

        rt.out_rx = Some(out_rx);
        rt.shutdown_all().await;
    }

    /// Live test 12-10 F1 (reproduced): this node outlived a hub restart and the new hub reused an id
    /// the old one had sent. The cache answered the new `StartSession` with the old command's `Ok`,
    /// nothing started, and the hub dropped the run two heartbeats later. A resend (same id, same
    /// body) still gets the cached answer; another command under that id runs.
    #[tokio::test]
    async fn a_reused_command_id_with_another_body_runs_instead_of_replaying() {
        use ut_protocol::api::types::RoleName;
        use ut_protocol::node::{BridgeGrant, Injection, TurnInput, WorkdirSpec};

        let tmp = TempDir::new().unwrap();
        let mut rt = test_runtime(&tmp);
        let fence = Fence {
            lane: LaneId("console:main".into()),
            run: RunId("r-old".into()),
            attempt: 1,
            epoch: None,
        };
        let old = NodeCommand {
            id: "c1".into(),
            cmd: NodeCmd::Cancel {
                fence: fence.clone(),
            },
        };
        assert_eq!(
            rt.handle_command(old.clone()).await.outcome,
            CommandOutcome::Ok
        );
        // A resend of the same command: answered from the cache.
        assert_eq!(rt.handle_command(old).await.outcome, CommandOutcome::Ok);

        // The restarted hub's first command, same id. Not connected here, so a real start is refused.
        let start = NodeCommand {
            id: "c1".into(),
            cmd: NodeCmd::StartSession(Box::new(StartSession {
                fence: Fence {
                    run: RunId("r-new".into()),
                    ..fence
                },
                role: RoleName::Main,
                agent: AgentSpec {
                    agent: AgentId("agy".into()),
                    model: None,
                    thinking: None,
                },
                mode: SessionMode::Widest,
                workdir: WorkdirSpec {
                    path: None,
                    remote: None,
                    branch: None,
                    worktree: false,
                },
                resume: None,
                injection: Injection {
                    system: "test".into(),
                    resume_context: None,
                    progress: None,
                },
                bridge: BridgeGrant {
                    token: SecretToken("ut1.test.fake".into()),
                    expires_at: 9_999_999_999_000,
                },
                input: TurnInput {
                    text: "hello".into(),
                    attachments: vec![],
                    inputs: vec![],
                },
                headless: false,
            })),
        };
        let res = rt.handle_command(start).await;
        assert_eq!(res.id, "c1");
        assert!(
            !matches!(res.outcome, CommandOutcome::Ok),
            "the new command must run, not replay the old answer: {:?}",
            res.outcome
        );
        rt.shutdown_all().await;
    }

    #[test]
    fn browser_mcp_opt_in_is_refused_in_read_only_and_group_lanes() {
        let cfg = BrowserMcpConfig {
            name: "playwright".into(),
            command: PathBuf::from("/usr/local/bin/playwright-mcp"),
            args: vec!["--headless".into()],
        };
        let main_lane = LaneId("console:main".into());
        let group_lane = LaneId("feishu:chat:12345".into());
        let other_dm = LaneId("feishu:dm:guest".into());
        let unknown_lane = LaneId("external:webhook:1".into());
        let thread_lane = LaneId("th_demo123".into());

        assert!(
            cfg.to_acp_server(SessionMode::ReadOnly, &main_lane)
                .is_none()
        );
        assert!(
            cfg.to_acp_server(SessionMode::Widest, &group_lane)
                .is_none()
        );
        assert!(cfg.to_acp_server(SessionMode::Widest, &other_dm).is_none());
        assert!(
            cfg.to_acp_server(SessionMode::Widest, &unknown_lane)
                .is_none()
        );

        let srv = cfg
            .to_acp_server(SessionMode::Widest, &thread_lane)
            .expect("owner thread in writable mode should receive opt-in browser MCP");
        match srv {
            McpServer::Stdio(s) => {
                assert_eq!(s.name, "playwright");
                assert_eq!(s.command, PathBuf::from("/usr/local/bin/playwright-mcp"));
                assert_eq!(s.args, vec!["--headless".to_owned()]);
            }
            other => panic!("expected Stdio MCP server, got {other:?}"),
        }
    }
}
