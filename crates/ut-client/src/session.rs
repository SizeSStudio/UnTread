//! High-level UI-independent client session combining [`ConnectionMachine`], [`WriteQueue`],
//! [`ClientStore`], and an async event-driven [`HubTransport`] (backed by [`FakeHub`] in
//! offline/UI tests).

use std::collections::{HashMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

use thiserror::Error;
use ut_protocol::api::stream::Change;
use ut_protocol::api::types::{
    ApprovalId, AuthChallenge, AuthProof, BlobRef, ClientOpId, Component, DeviceId, LaneId,
    OutboxId, ProjectId, TsMs, VersionReport,
};
use ut_protocol::api::views::{ApprovalStatus, EntityKind, EntityView, OutboxStatus};
use ut_protocol::api::{
    ApiError, ClientFrame, Command, ErrorCode, HubFrame, Query, QueryResult, Reply, WriteResult,
};

use crate::HubProfileKind;
use crate::connection::{
    ConnectionError, ConnectionEvent, ConnectionMachine, ConnectionState, HubEndpoint, HubProfile,
};
use crate::fake_hub::{DEMO_DEVICE_SEED, FakeHub, sign_challenge_with_seed};
use crate::store::{ClientStore, HubCacheStore, PendingActionSnapshot};
use crate::write_queue::{WriteOutcome, WriteQueue};

/// Callback used to sign [`AuthChallenge`] frames with the device's Ed25519 private key. The second
/// argument is the transport's Noise handshake hash (`h`), which the proof binds to; it comes from the
/// live transport at signing time, never a constant.
pub type ChallengeSigner =
    Box<dyn Fn(&AuthChallenge, &[u8; 32]) -> Result<AuthProof, String> + Send + Sync>;

/// Non-blocking, event-driven frame transport between [`ClientSession`] and a hub
/// (in-memory fake or async Noise NK WebSocket channel).
pub trait HubTransport {
    /// Enqueues one outbound client frame for asynchronous transmission (never waits for replies).
    fn send(&mut self, frame: ClientFrame) -> Result<(), String>;

    /// Drains any inbound hub frames that have arrived so far (non-blocking).
    fn poll(&mut self) -> Result<Vec<HubFrame>, String>;

    /// Closes the underlying transport and drops buffered frames (e.g. on terminal `Unpaired` or `Refused`).
    fn close(&mut self);

    /// The Noise handshake hash of the session this transport carries (`AuthProof` binds to it).
    fn handshake_hash(&self) -> [u8; 32];

    /// Blocks until a frame may have arrived or `max` has passed, whichever is first. For waits off
    /// the UI thread (pairing); the UI pump uses [`Self::poll`] only.
    fn wait_for_activity(&mut self, max: std::time::Duration);

    /// `true` once after the relay resumed this session (`x-ut-resume`): frames in flight may have
    /// been lost both ways and the session reconciles. Transports without resume never say so.
    fn take_resumed(&mut self) -> bool {
        false
    }
}

/// In-memory [`HubTransport`] wrapping [`FakeHub`] for tests and offline desktop runs.
///
/// Supports:
/// - immediate queuing (`deferred = false`, default for interactive demo UI),
/// - explicit delayed delivery (`deferred = true`, for testing late asynchronous replies), and
/// - split reply/event batches (`split_reply_and_events = true`, delivering `HubFrame::Reply`
///   first and holding trailing `Durable` events until [`Self::deliver_held_events`] is called).
#[derive(Debug, Clone)]
pub struct FakeHubTransport {
    pub hub: FakeHub,
    outbound_pending: VecDeque<ClientFrame>,
    inbound_ready: VecDeque<HubFrame>,
    held_events: VecDeque<HubFrame>,
    deferred: bool,
    split_reply_and_events: bool,
    closed: bool,
}

impl FakeHubTransport {
    pub fn new(hub: FakeHub) -> Self {
        Self {
            hub,
            outbound_pending: VecDeque::new(),
            inbound_ready: VecDeque::new(),
            held_events: VecDeque::new(),
            deferred: false,
            split_reply_and_events: false,
            closed: false,
        }
    }

    /// Creates a transport that holds outbound frames until [`Self::deliver_next`] or
    /// [`Self::deliver_all`] is explicitly invoked, simulating asynchronous network latency.
    pub fn new_deferred(hub: FakeHub) -> Self {
        Self {
            hub,
            outbound_pending: VecDeque::new(),
            inbound_ready: VecDeque::new(),
            held_events: VecDeque::new(),
            deferred: true,
            split_reply_and_events: false,
            closed: false,
        }
    }

    pub fn demo() -> Self {
        Self::new(FakeHub::demo())
    }

    /// Toggles deferred delivery mode at runtime (e.g. after bootstrapping, to delay writes).
    pub fn set_deferred(&mut self, deferred: bool) {
        self.deferred = deferred;
    }

    /// Returns whether deferred delivery mode is enabled.
    pub const fn is_deferred(&self) -> bool {
        self.deferred
    }

    /// Toggles split-batch mode: write replies arrive in batch 1 while trailing `Durable` events
    /// are held in batch 2 until [`Self::deliver_held_events`] is called (tests N4 timing).
    pub fn set_split_reply_and_events(&mut self, split: bool) {
        self.split_reply_and_events = split;
    }

    /// Returns whether split reply/event delivery mode is enabled.
    pub const fn is_split_reply_and_events(&self) -> bool {
        self.split_reply_and_events
    }

    /// Number of client frames queued outbound awaiting hub processing in deferred mode.
    pub fn pending_outbound_count(&self) -> usize {
        self.outbound_pending.len()
    }

    /// Number of server events currently held in batch 2 awaiting [`Self::deliver_held_events`].
    pub fn held_event_count(&self) -> usize {
        self.held_events.len()
    }

    /// Releases all held batch-2 server events into the inbound queue for the next `poll()`.
    pub fn deliver_held_events(&mut self) -> usize {
        let count = self.held_events.len();
        self.inbound_ready.extend(self.held_events.drain(..));
        count
    }

    fn enqueue_hub_responses(&mut self, is_write: bool, responses: Vec<HubFrame>) {
        if self.split_reply_and_events && is_write {
            for frame in responses {
                if matches!(frame, HubFrame::Reply { .. }) {
                    self.inbound_ready.push_back(frame);
                } else {
                    self.held_events.push_back(frame);
                }
            }
        } else {
            self.inbound_ready.extend(responses);
        }
    }

    /// Processes the next pending outbound client frame through `self.hub` into the inbound queue.
    pub fn deliver_next(&mut self) -> bool {
        let Some(frame) = self.outbound_pending.pop_front() else {
            return false;
        };
        let is_write = matches!(frame, ClientFrame::Write { .. });
        let responses = self.hub.handle_frame(frame);
        self.enqueue_hub_responses(is_write, responses);
        true
    }

    /// Processes all pending outbound client frames through `self.hub` into the inbound queue.
    pub fn deliver_all(&mut self) -> usize {
        let mut count = 0;
        while self.deliver_next() {
            count += 1;
        }
        count
    }

    /// Returns whether this fake transport has been closed.
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// Injects server-pushed frames (e.g. streaming deltas or seat transitions) to be delivered on next poll.
    pub fn push_server_frames(&mut self, frames: Vec<HubFrame>) {
        if !self.closed {
            self.inbound_ready.extend(frames);
        }
    }
}

impl HubTransport for FakeHubTransport {
    fn send(&mut self, frame: ClientFrame) -> Result<(), String> {
        if self.closed {
            return Err("传输已关闭".to_owned());
        }
        if self.deferred {
            self.outbound_pending.push_back(frame);
        } else {
            let is_write = matches!(frame, ClientFrame::Write { .. });
            let responses = self.hub.handle_frame(frame);
            self.enqueue_hub_responses(is_write, responses);
        }
        Ok(())
    }

    fn poll(&mut self) -> Result<Vec<HubFrame>, String> {
        if self.closed {
            return Ok(Vec::new());
        }
        Ok(self.inbound_ready.drain(..).collect())
    }

    fn close(&mut self) {
        self.closed = true;
        self.outbound_pending.clear();
        self.inbound_ready.clear();
        self.held_events.clear();
    }

    fn handshake_hash(&self) -> [u8; 32] {
        self.hub.handshake_hash
    }

    fn wait_for_activity(&mut self, max: std::time::Duration) {
        // In-memory: replies are queued synchronously on `send`; a short nap stands in for latency.
        if self.inbound_ready.is_empty() {
            std::thread::sleep(max.min(std::time::Duration::from_millis(5)));
        }
    }
}

/// Outcome of a single non-persistent `Command::BlobPut` chunk upload on the ephemeral blob channel.
#[derive(Debug, Clone, PartialEq)]
pub enum BlobPutOutcome {
    Stored {
        req_id: u64,
        blob: BlobRef,
        complete: bool,
    },
    Failed {
        req_id: u64,
        error: Box<ApiError>,
    },
}

/// Errors surfaced by [`ClientSession`] operations.
#[derive(Debug, Error)]
pub enum SessionError {
    #[error(transparent)]
    Connection(#[from] ConnectionError),
    #[error("传输错误：{0}")]
    Transport(String),
    #[error("接口错误：{0}")]
    Api(String),
    #[error("本机已解除配对，拒绝入队和持久化操作，请重新配对后再试")]
    Unpaired,
    #[error("连接已被主拒绝（{0}），禁止继续发送、入队或落盘")]
    Refused(String),
}

/// A reply to a read-only view query that [`ClientStore`] does not cache (Direction A v8 folio:
/// project events, today briefing, KB overview/search). The app layer drains these with
/// [`ClientSession::take_view_replies`] and keeps them as UI view state, keyed by the query.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewReply {
    Ok { query: Query, result: QueryResult },
    Err { query: Query, error: ApiError },
}

/// `true` for queries whose replies go to [`ViewReply`] instead of the entity store.
pub const fn is_view_query(query: &Query) -> bool {
    matches!(
        query,
        Query::ProjectEvents { .. }
            | Query::TodayBriefing
            | Query::KbOverview
            | Query::KbSearch { .. }
            | Query::SkillsList { .. }
            | Query::ProjectList { .. }
            | Query::SourcesStatus
            | Query::HubDiagnostics
            | Query::OwnerChart
            | Query::OwnerSelfPage { .. }
            | Query::FiveRingsSummary
            | Query::BrowserMcpStatus
            | Query::NodeExternalSessions { .. }
            | Query::HubSettings
            | Query::BotOutboundRules
            | Query::ProjectViewContent { .. }
            | Query::ProjectViewHealth { .. }
            | Query::SoulStatus
            | Query::RuleCandidates
            | Query::LearnedList { .. }
            | Query::DreamHistory { .. }
            | Query::LifeWorkbench { .. }
            | Query::WeeklyWorkCheckup
    )
}

/// Stateful client session that owns connection lifecycle, idempotent writes, and synchronized store.
pub struct ClientSession<T: HubTransport = FakeHubTransport> {
    pub connection: ConnectionMachine,
    pub write_queue: WriteQueue,
    pub store: ClientStore,
    pub transport: T,
    challenge_signer: ChallengeSigner,
    pending_queries: HashMap<u64, Query>,
    /// Replies to view queries not cached by the store, waiting for the app layer.
    view_replies: Vec<ViewReply>,
    /// In-flight `BlobPut` chunks by request id, kept to re-send after a resume.
    pending_blob_puts: HashMap<u64, ClientFrame>,
    blob_put_outcomes: Vec<BlobPutOutcome>,
    last_write_outcomes: Vec<WriteOutcome>,
    last_api_error: Option<ApiError>,
    /// Last cache load/save failure. It is retained for the UI instead of being swallowed.
    last_cache_error: Option<String>,
    /// Pending UI intents restored from the cache for the app layer to validate and resume.
    restored_pending_actions: Vec<PendingActionSnapshot>,
    /// Last active `(project_id, thread_id)` persisted for Peak-End seamless restart restore.
    cached_active_project_id: Option<ProjectId>,
    cached_active_thread_id: Option<LaneId>,
    restored_active_location: Option<(Option<ProjectId>, Option<LaneId>)>,
    cache_store: Option<HubCacheStore>,
    cache_writer: Option<crate::store::AsyncCacheWriter>,
    bootstrapped_since_poll: bool,
}

impl ClientSession<FakeHubTransport> {
    /// Creates a ready-to-connect desktop session talking to [`FakeHub::demo()`].
    pub fn demo_fake() -> Self {
        let transport = FakeHubTransport::demo();
        let hub_id = transport.hub.hub_id.clone();
        let profile = HubProfile {
            hub_id,
            label: "演示模式（本机内存假主）".to_owned(),
            kind: HubProfileKind::LocalSelfHosted,
            endpoint: HubEndpoint::Loopback {
                url: "ws://127.0.0.1:7840/v1/api".to_owned(),
            },
            device_id: Some(DeviceId::from("dev-desktop-main")),
        };
        let mut session = Self::new(profile, default_desktop_version(), transport, None);
        session.challenge_signer = Box::new(move |ch: &AuthChallenge, h: &[u8; 32]| {
            sign_challenge_with_seed(DeviceId::from("dev-desktop-main"), &DEMO_DEVICE_SEED, h, ch)
        });
        session
    }
}

impl<T: HubTransport> ClientSession<T> {
    /// Creates a new session bound to `profile`, restoring G5-isolated cache if `cache_store` is given.
    ///
    /// Any persisted `InFlight` writes are immediately reverted to `Pending` and `ConnectionMachine`
    /// starts request ids past any previously persisted `req_id` so restarts never lose or mismatch writes.
    pub fn new(
        profile: HubProfile,
        version: VersionReport,
        transport: T,
        cache_store: Option<HubCacheStore>,
    ) -> Self {
        let hub_id = profile.hub_id.clone();
        let device_id = profile
            .device_id
            .clone()
            .unwrap_or_else(|| DeviceId::from("dev-desktop-main"));
        let mut store = ClientStore::new(hub_id.clone());
        let mut write_queue = WriteQueue::new(hub_id.clone());
        let mut initial_cursor = None;
        let mut last_cache_error = None;
        let mut restored_pending_actions = Vec::new();
        let mut cached_active_project_id = None;
        let mut cached_active_thread_id = None;

        if let Some(cache) = &cache_store {
            match cache.load(&hub_id) {
                Ok(Some(snap)) => {
                    if let Err(err) = store.restore_cache(&snap) {
                        last_cache_error = Some(err.to_string());
                    } else {
                        initial_cursor = Some(snap.last_seq);
                        write_queue = snap.write_queue;
                        restored_pending_actions = snap.pending_actions;
                        cached_active_project_id = snap.active_project_id;
                        cached_active_thread_id = snap.active_thread_id;
                        write_queue.recover_after_load();
                    }
                }
                Ok(None) => {}
                Err(err) => last_cache_error = Some(err.to_string()),
            }
        }
        let restored_active_location =
            if cached_active_project_id.is_some() || cached_active_thread_id.is_some() {
                Some((
                    cached_active_project_id.clone(),
                    cached_active_thread_id.clone(),
                ))
            } else {
                None
            };

        let start_req_id = write_queue.next_safe_req_id();
        let connection = ConnectionMachine::new_with_start_req_id(
            profile,
            version,
            initial_cursor,
            start_req_id,
        );
        // Production construction starts fail-closed. Tests may use the in-memory fake hub, but
        // the demo seed is never reachable from a production build of this constructor.
        #[cfg(test)]
        let challenge_signer: ChallengeSigner = Box::new(move |ch, h| {
            sign_challenge_with_seed(device_id.clone(), &DEMO_DEVICE_SEED, h, ch)
        });
        #[cfg(not(test))]
        let challenge_signer: ChallengeSigner = Box::new(move |_ch, _h| {
            let _ = &device_id;
            Err("本机未配对，拒绝使用演示设备密钥签名认证挑战".to_owned())
        });

        let cache_writer = cache_store.clone().map(crate::store::AsyncCacheWriter::new);
        Self {
            connection,
            write_queue,
            store,
            transport,
            challenge_signer,
            pending_queries: HashMap::new(),
            view_replies: Vec::new(),
            pending_blob_puts: HashMap::new(),
            blob_put_outcomes: Vec::new(),
            last_write_outcomes: Vec::new(),
            last_api_error: None,
            last_cache_error,
            restored_pending_actions,
            cached_active_project_id,
            cached_active_thread_id,
            restored_active_location,
            cache_store,
            cache_writer,
            bootstrapped_since_poll: false,
        }
    }

    /// Replaces the Ed25519 challenge signer (e.g. backed by OS keychain + Noise handshake hash).
    pub fn set_challenge_signer(&mut self, signer: ChallengeSigner) {
        self.challenge_signer = signer;
    }

    /// Returns the configured G5 cache store, if any.
    pub fn cache_store(&self) -> Option<&HubCacheStore> {
        self.cache_store.as_ref()
    }

    /// Returns the last cache load/save diagnostic, if one occurred.
    pub fn last_cache_error(&self) -> Option<&str> {
        self.last_cache_error.as_deref()
    }

    /// Takes and clears the cache diagnostic after the UI has displayed it.
    pub fn take_cache_error(&mut self) -> Option<String> {
        self.last_cache_error.take()
    }

    /// Returns pending UI intents restored from the durable snapshot.
    pub fn restored_pending_actions(&self) -> &[PendingActionSnapshot] {
        &self.restored_pending_actions
    }

    /// Takes pending UI intents restored from the durable snapshot.
    pub fn take_restored_pending_actions(&mut self) -> Vec<PendingActionSnapshot> {
        std::mem::take(&mut self.restored_pending_actions)
    }

    /// Replaces pending UI intents that should be included in the next cache snapshot.
    pub fn set_pending_actions(&mut self, actions: Vec<PendingActionSnapshot>) {
        self.restored_pending_actions = actions;
    }

    /// Drops restored intents after the app has validated or explicitly rejected them.
    pub fn clear_restored_pending_actions(&mut self) {
        self.restored_pending_actions.clear();
    }

    /// Begins a connection attempt by sending the initial `Hello` frame asynchronously.
    pub fn begin_connect(&mut self) -> Result<(), SessionError> {
        let initial = self.connection.begin_connect()?;
        self.send_frames(initial)
    }

    /// Initiates connection and pumps any immediately available handshake/bootstrap frames.
    pub fn connect_and_bootstrap(&mut self) -> Result<&ConnectionState, SessionError> {
        self.begin_connect()?;
        let _ = self.drive_to_idle()?;
        Ok(self.connection.state())
    }

    /// Ensures the session has not entered a terminal state (`Unpaired` or `Refused`).
    fn ensure_not_terminal(&self) -> Result<(), SessionError> {
        match self.connection.state() {
            ConnectionState::Unpaired { .. } => Err(SessionError::Unpaired),
            ConnectionState::Refused(r) => Err(SessionError::Refused(r.message.clone())),
            _ => Ok(()),
        }
    }

    /// Sends a read query asynchronously and pumps any immediately available replies.
    pub fn query(&mut self, query: Query) -> Result<(), SessionError> {
        self.ensure_not_terminal()?;
        let id = self.connection.alloc_request_id();
        self.pending_queries.insert(id, query.clone());
        if let Err(err) = self.send_frames(vec![ClientFrame::Query { id, query }]) {
            self.pending_queries.remove(&id);
            return Err(err);
        }
        let _ = self.drive_to_idle()?;
        Ok(())
    }

    /// Returns `true` once after a `Bootstrap` frame has been applied to `self.store`.
    pub fn take_bootstrapped(&mut self) -> bool {
        std::mem::replace(&mut self.bootstrapped_since_poll, false)
    }

    /// Loads timeline items for `lane` into `store.items_by_lane`.
    pub fn load_thread(&mut self, lane: LaneId) -> Result<(), SessionError> {
        self.query(Query::ThreadItems {
            lane,
            before: None,
            limit: Some(100),
        })
    }

    /// Loads durable queued inputs for `lane` in server dispatch order.
    pub fn load_lane_inputs(&mut self, lane: LaneId) -> Result<(), SessionError> {
        self.query(Query::LaneInputs { lane })
    }

    /// Loads recent run checkpoints (with `snapshot_ref` / `snapshot_commit`) for `lane`.
    pub fn load_lane_runs(&mut self, lane: LaneId, limit: Option<u32>) -> Result<(), SessionError> {
        self.query(Query::LaneRuns { lane, limit })
    }

    /// Discovers read-only redacted local native CLI sessions on connected node(s).
    pub fn load_external_sessions(
        &mut self,
        node: Option<DeviceId>,
        agent: Option<ut_protocol::api::types::AgentId>,
        cwd: Option<String>,
        limit: Option<u32>,
    ) -> Result<(), SessionError> {
        self.query(Query::NodeExternalSessions {
            node,
            agent,
            cwd,
            limit,
        })
    }

    /// Loads the latest patrol status page for `project`.
    pub fn load_project_status(&mut self, project: ProjectId) -> Result<(), SessionError> {
        self.query(Query::ProjectStatus { project })
    }

    /// Loads the diff payload for `lane`.
    pub fn load_diff(&mut self, lane: LaneId) -> Result<(), SessionError> {
        self.query(Query::Diff { lane })
    }

    /// Loads the progress record for `lane`.
    pub fn load_progress(&mut self, lane: LaneId) -> Result<(), SessionError> {
        self.query(Query::Progress { lane })
    }

    /// Loads archived threads (all or scoped to one project) into `store.threads`.
    pub fn load_archived_threads(
        &mut self,
        project: Option<ProjectId>,
    ) -> Result<(), SessionError> {
        self.query(Query::ThreadList {
            project,
            archived: true,
            before: None,
            limit: Some(50),
        })
    }

    /// Loads archived projects (`Query::ProjectList { archived: true }`).
    pub fn load_archived_projects(&mut self) -> Result<(), SessionError> {
        self.query(Query::ProjectList { archived: true })
    }

    /// Loads configured external source statuses (`Query::SourcesStatus`).
    pub fn load_sources_status(&mut self) -> Result<(), SessionError> {
        self.query(Query::SourcesStatus)
    }

    /// Loads non-secret hub diagnostics (`Query::HubDiagnostics`).
    pub fn load_hub_diagnostics(&mut self) -> Result<(), SessionError> {
        self.query(Query::HubDiagnostics)
    }

    /// Loads owner-only chart and `self/` page index (`Query::OwnerChart`).
    pub fn load_owner_chart(&mut self) -> Result<(), SessionError> {
        self.query(Query::OwnerChart)
    }

    /// Loads a single `self/*.md` page (`Query::OwnerSelfPage`).
    pub fn load_owner_self_page(&mut self, path: String) -> Result<(), SessionError> {
        self.query(Query::OwnerSelfPage { path })
    }

    /// Loads live five-ring overview (`Query::FiveRingsSummary`).
    pub fn load_five_rings_summary(&mut self) -> Result<(), SessionError> {
        self.query(Query::FiveRingsSummary)
    }

    /// Loads browser MCP discovery & availability status (`Query::BrowserMcpStatus`).
    pub fn load_browser_mcp_status(&mut self) -> Result<(), SessionError> {
        self.query(Query::BrowserMcpStatus)
    }

    /// Loads hot-reloading hub operational settings (`Query::HubSettings`).
    pub fn load_hub_settings(&mut self) -> Result<(), SessionError> {
        self.query(Query::HubSettings)
    }

    /// Loads owner-managed Bot auto-send outbound rules (`Query::BotOutboundRules`).
    pub fn load_bot_outbound_rules(&mut self) -> Result<(), SessionError> {
        self.query(Query::BotOutboundRules)
    }

    /// Loads HTML content for a project's declarative `html_file` view (`Query::ProjectViewContent`).
    pub fn load_project_view_content(
        &mut self,
        project: ProjectId,
        view_id: String,
    ) -> Result<(), SessionError> {
        self.query(Query::ProjectViewContent { project, view_id })
    }

    /// Probes loopback health for a project's declarative `loopback_app` view (`Query::ProjectViewHealth`).
    pub fn load_project_view_health(
        &mut self,
        project: ProjectId,
        view_id: String,
    ) -> Result<(), SessionError> {
        self.query(Query::ProjectViewHealth { project, view_id })
    }

    /// Queries Wave 2 soul status (`Query::SoulStatus`).
    pub fn load_soul_status(&mut self) -> Result<(), SessionError> {
        self.query(Query::SoulStatus)
    }

    /// Queries learned style notes & examples (`Query::LearnedList`).
    pub fn load_learned_list(
        &mut self,
        domain: Option<ut_protocol::api::views::LearningDomainView>,
        include_vetoed: bool,
    ) -> Result<(), SessionError> {
        self.query(Query::LearnedList {
            domain,
            include_vetoed,
        })
    }

    /// Queries nightly `dream` run history (`Query::DreamHistory`).
    pub fn load_dream_history(&mut self, limit: Option<u32>) -> Result<(), SessionError> {
        self.query(Query::DreamHistory { limit })
    }

    /// Queries the Wave 3 owner-only five-rings life workbench bundle (`Query::LifeWorkbench`).
    pub fn load_life_workbench(&mut self, limit: Option<u32>) -> Result<(), SessionError> {
        self.query(Query::LifeWorkbench { limit })
    }

    /// Queries the weekly work health checkup card (`Query::WeeklyWorkCheckup`).
    pub fn load_weekly_work_checkup(&mut self) -> Result<(), SessionError> {
        self.query(Query::WeeklyWorkCheckup)
    }

    /// Takes the `(active_project_id, active_thread_id)` restored from `cache.json` once.
    pub fn take_restored_active_location(&mut self) -> Option<(Option<ProjectId>, Option<LaneId>)> {
        self.restored_active_location.take()
    }

    /// Records the user's current active project & thread for seamless restart restoration and saves.
    pub fn set_cached_active_location(
        &mut self,
        project: Option<ProjectId>,
        thread: Option<LaneId>,
    ) {
        if self.cached_active_project_id == project && self.cached_active_thread_id == thread {
            return;
        }
        self.cached_active_project_id = project;
        self.cached_active_thread_id = thread;
        self.persist_cache();
    }

    /// Enqueues a write command with a stable `ClientOpId`, sends if connected, and pumps any
    /// immediately available frames without assuming a synchronous reply.
    pub fn send_command(&mut self, command: Command) -> Result<ClientOpId, SessionError> {
        self.send_command_with_expiry(command, None)
    }

    /// Enqueues a write command with an optional expiry timestamp (ms since epoch).
    ///
    /// N9 / Round 4 #2: refuses to enqueue or persist in any terminal state (`Unpaired` or `Refused`).
    pub fn send_command_with_expiry(
        &mut self,
        command: Command,
        expires_at: Option<TsMs>,
    ) -> Result<ClientOpId, SessionError> {
        self.ensure_not_terminal()?;
        let op_id = self
            .write_queue
            .enqueue_with_expiry(command, now_ms(), expires_at);
        if self.connection.state().is_connected() {
            // A transport drop racing right before or during a write is recoverable: the command
            // is already durably enqueued in `write_queue`, and the next `reconnector.pump()` will
            // observe the closed transport, revert `InFlight` to `Pending`, redial, and replay it.
            match self.flush_writes() {
                Ok(()) => {
                    if let Err(err) = self.drive_to_idle()
                        && !matches!(err, SessionError::Transport(_))
                    {
                        self.persist_cache();
                        return Err(err);
                    }
                }
                Err(SessionError::Transport(_)) => {}
                Err(err) => {
                    self.persist_cache();
                    return Err(err);
                }
            }
        }
        self.persist_cache();
        Ok(op_id)
    }

    /// Sends a single `Command::BlobPut` chunk over an ephemeral, non-persistent upload channel
    /// (G3 / N7): NEVER enters `WriteQueue` and NEVER persists attachment payloads into `cache.json`.
    pub fn send_blob_chunk(
        &mut self,
        sha256: String,
        offset: u64,
        total: u64,
        data: String,
    ) -> Result<u64, SessionError> {
        self.ensure_not_terminal()?;
        if !self.connection.state().is_connected() {
            return Err(SessionError::Api("当前未连接，无法上传附件分片".to_owned()));
        }
        let req_id = self.connection.alloc_request_id();
        let prefix = &sha256[..sha256.len().min(16)];
        let client_op_id = ClientOpId(format!("blob_{prefix}_{offset}"));
        let frame = ClientFrame::Write {
            id: req_id,
            client_op_id,
            command: Command::BlobPut {
                sha256,
                offset,
                total,
                data,
            },
        };
        self.pending_blob_puts.insert(req_id, frame.clone());
        self.send_frames(vec![frame])?;
        Ok(req_id)
    }

    /// Sends an ephemeral foreground presence heartbeat without entering `WriteQueue` or
    /// persisting to `cache.json` (never replayed stale after reconnect).
    pub fn send_ephemeral_heartbeat(
        &mut self,
        viewing_ref: Option<String>,
    ) -> Result<(), SessionError> {
        self.ensure_not_terminal()?;
        if !self.connection.state().is_connected() {
            return Ok(());
        }
        let req_id = self.connection.alloc_request_id();
        let frame = ClientFrame::Write {
            id: req_id,
            client_op_id: ClientOpId(format!("hb_{}_{}", now_ms(), req_id)),
            command: Command::PresenceHeartbeat { viewing_ref },
        };
        self.send_frames(vec![frame])?;
        let _ = self.drive_to_idle();
        Ok(())
    }

    /// Takes ephemeral `BlobPut` chunk outcomes accumulated since the last call.
    pub fn take_blob_put_outcomes(&mut self) -> Vec<BlobPutOutcome> {
        std::mem::take(&mut self.blob_put_outcomes)
    }

    /// Number of in-flight ephemeral `BlobPut` chunk uploads currently awaiting a hub reply.
    pub fn pending_blob_put_count(&self) -> usize {
        self.pending_blob_puts.len()
    }

    /// Expires stale pending writes and flushes remaining `Pending` writes onto the transport.
    pub fn flush_writes(&mut self) -> Result<(), SessionError> {
        if self.connection.state().is_terminal() {
            return Ok(());
        }
        self.expire_stale_writes(now_ms());
        if !self.connection.state().is_connected() {
            return Ok(());
        }
        let frames = self
            .write_queue
            .drain_sendable(|| self.connection.alloc_request_id());
        self.send_frames(frames)?;
        self.persist_cache();
        Ok(())
    }

    /// Expires any pending writes whose deadline has passed at `now`.
    pub fn expire_stale_writes(&mut self, now: TsMs) {
        let expired = self.write_queue.expire_stale(now);
        for outcome in expired {
            if let WriteOutcome::Failed { error, .. } = &outcome {
                self.last_api_error = Some((**error).clone());
            }
            self.last_write_outcomes.push(outcome);
        }
    }

    /// Drains one round of inbound frames from `transport.poll()`, advancing connection, store,
    /// and write queue, and transmitting any resulting outbound frames.
    pub fn poll_events(&mut self) -> Result<usize, SessionError> {
        let frames = self.transport.poll().map_err(SessionError::Transport)?;
        if self.transport.take_resumed()
            && let Err(err) = self.on_resumed()
        {
            self.transport.close();
            return Err(err);
        }
        let count = frames.len();
        let mut should_persist = false;
        for frame in frames {
            // Streaming text (Delta / Snapshot), heartbeats (Beat), and blob chunk replies don't
            // need to rewrite cache.json.
            let transient = matches!(
                &frame,
                HubFrame::Delta(_) | HubFrame::Snapshot(_) | HubFrame::Beat(_)
            ) || matches!(&frame, HubFrame::Reply { id, .. } if self.pending_blob_puts.contains_key(id));
            if !transient {
                should_persist = true;
            }
            let outgoing = self.ingest_hub_frame(frame)?;
            self.send_frames(outgoing)?;
            if self.connection.state().is_connected() {
                self.flush_writes()?;
            }
        }
        if should_persist {
            self.schedule_persist_cache();
        } else if let Some(writer) = &self.cache_writer
            && let Some(err) = writer.last_error()
        {
            self.last_cache_error = Some(err);
        }
        Ok(count)
    }

    /// Pumps `poll_events()` until the transport has no immediately ready inbound frames.
    ///
    /// Non-blocking: returns immediately on async transports when no frames are queued.
    pub fn drive_to_idle(&mut self) -> Result<usize, SessionError> {
        let mut total = 0;
        for _ in 0..64 {
            let n = self.poll_events()?;
            if n == 0 {
                break;
            }
            total += n;
        }
        Ok(total)
    }

    /// Handles a disconnect, moving in-flight writes back to `Pending` with the same `ClientOpId`
    /// and failing any in-flight ephemeral `BlobPut` chunks so uploads restore composer state.
    ///
    /// N9: no-op once the session has entered terminal `Unpaired` (never persists cache).
    ///
    /// Returns the delay before the next redial, or `None` when the session must not redial.
    pub fn on_disconnected(&mut self, reason: impl Into<String>) -> Option<std::time::Duration> {
        if self.connection.state().is_terminal() {
            return None;
        }
        let reason = reason.into();
        self.revert_in_flight(&reason);
        let delay = self.connection.on_disconnected(reason);
        self.persist_cache();
        delay
    }

    /// Like [`Self::on_disconnected`] for a refusal code this build doesn't know: retried with backoff
    /// up to the machine's cap (default 5 in a row), then terminal `UpgradeRequired` (`None`).
    pub fn on_unknown_refusal(&mut self, code: &str, message: &str) -> Option<std::time::Duration> {
        if self.connection.state().is_terminal() {
            return None;
        }
        self.revert_in_flight(&format!("连接被主拒绝（{code}）"));
        let delay = self.connection.on_unknown_refusal(code, message);
        self.persist_cache();
        delay
    }

    /// The relay resumed the session (relay contract, *Loss and reconciliation*): anything in
    /// flight may be lost both ways. Subscribe again from the durable cursor (or re-ask for the
    /// Bootstrap), re-send unanswered queries and blob chunks under their ids (the hub answers a
    /// repeated write id from `client_ops`), and put in-flight writes back to `Pending` so they go
    /// out again with the same `ClientOpId`. A resume mid-handshake can't be reconciled: `Err`, and
    /// the caller starts a new session.
    pub fn on_resumed(&mut self) -> Result<(), SessionError> {
        let Some(mut frames) = self.connection.on_resumed() else {
            return Err(SessionError::Transport(
                "会话续接时握手尚未完成，重新连接".to_owned(),
            ));
        };
        let mut queries: Vec<(u64, Query)> = self
            .pending_queries
            .iter()
            .map(|(id, q)| (*id, q.clone()))
            .collect();
        queries.sort_by_key(|(id, _)| *id);
        frames.extend(
            queries
                .into_iter()
                .map(|(id, query)| ClientFrame::Query { id, query }),
        );
        let mut blobs: Vec<(u64, ClientFrame)> = self
            .pending_blob_puts
            .iter()
            .map(|(id, f)| (*id, f.clone()))
            .collect();
        blobs.sort_by_key(|(id, _)| *id);
        frames.extend(blobs.into_iter().map(|(_, f)| f));
        self.write_queue.on_disconnect();
        self.send_frames(frames)?;
        self.flush_writes()?;
        Ok(())
    }

    /// In-flight writes back to `Pending` (same `ClientOpId`), in-flight queries and blob chunks cleared.
    fn revert_in_flight(&mut self, reason: &str) {
        self.pending_queries.clear();
        for (req_id, _) in self.pending_blob_puts.drain() {
            self.blob_put_outcomes.push(BlobPutOutcome::Failed {
                req_id,
                error: Box::new(ApiError {
                    code: ErrorCode::Unavailable,
                    message: format!("附件上传途中断开连接：{reason}"),
                    latest: None,
                }),
            });
        }
        self.write_queue.on_disconnect();
    }

    /// Transitions the session into a terminal unpaired state (never auto-reconnects, clears queue,
    /// replaces signer with an always-refusing stub, closes transport, wipes any configured disk
    /// cache, and blocks all further enqueues/persistence per N9).
    /// Cancels any debounced background cache save and joins the writer thread before wiping disk.
    pub fn cancel_pending_cache_writes(&mut self) {
        if let Some(mut writer) = self.cache_writer.take() {
            writer.cancel_and_stop();
        }
    }

    pub fn mark_unpaired(&mut self, reason: impl Into<String>) {
        self.cancel_pending_cache_writes();
        let hub_id = self.store.hub_id.clone();
        self.pending_queries.clear();
        self.view_replies.clear();
        self.pending_blob_puts.clear();
        self.blob_put_outcomes.clear();
        self.last_write_outcomes.clear();
        self.last_api_error = None;
        self.write_queue = WriteQueue::new(hub_id.clone());
        self.store = ClientStore::new(hub_id.clone());
        self.challenge_signer = Box::new(|_ch: &AuthChallenge, _h: &[u8; 32]| {
            Err("本机已解除配对，拒绝签名任何认证挑战".to_owned())
        });
        self.connection.mark_unpaired(reason);
        self.transport.close();
        if let Some(cache) = &self.cache_store {
            let _ = cache.remove(&hub_id);
        }
    }

    /// Takes view-query replies (events, briefing, KB) accumulated since the last call.
    pub fn take_view_replies(&mut self) -> Vec<ViewReply> {
        std::mem::take(&mut self.view_replies)
    }

    /// `true` while a view query matching `pred` is still awaiting its reply.
    pub fn has_pending_query(&self, pred: impl Fn(&Query) -> bool) -> bool {
        self.pending_queries.values().any(pred)
    }

    /// Takes write outcomes accumulated since the last call.
    pub fn take_write_outcomes(&mut self) -> Vec<WriteOutcome> {
        std::mem::take(&mut self.last_write_outcomes)
    }

    /// Returns the most recent API error (if any).
    pub fn last_api_error(&self) -> Option<&ApiError> {
        self.last_api_error.as_ref()
    }

    /// Clears the stored last API error.
    pub fn clear_api_error(&mut self) {
        self.last_api_error = None;
    }

    /// Queues a debounced off-UI-thread cache persistence so `poll_events` never stalls on `fsync`.
    pub fn schedule_persist_cache(&mut self) {
        if self.connection.state().is_terminal() {
            return;
        }
        if let Some(writer) = &self.cache_writer {
            let snap = self.store.export_cache_with_pending_actions(
                self.cached_active_project_id.clone(),
                self.cached_active_thread_id.clone(),
                self.write_queue.without_sensitive_commands(),
                self.restored_pending_actions.clone(),
            );
            writer.schedule(snap);
            if let Some(err) = writer.last_error() {
                self.last_cache_error = Some(err);
            }
        }
    }

    /// Persists the G5-isolated cache snapshot synchronously (flushed through the background writer
    /// when configured) so callers/tests reading disk immediately see the latest state.
    ///
    /// N9 / Round 4 #2: never persists after entering any terminal state (`Unpaired` or `Refused`).
    /// The atomic store preserves the previous snapshot, while failures remain observable through
    /// [`Self::last_cache_error`].
    pub fn persist_cache(&mut self) {
        if self.connection.state().is_terminal() {
            return;
        }
        if self.cache_store.is_none() {
            return;
        }
        let snap = self.store.export_cache_with_pending_actions(
            self.cached_active_project_id.clone(),
            self.cached_active_thread_id.clone(),
            self.write_queue.without_sensitive_commands(),
            self.restored_pending_actions.clone(),
        );
        if let Some(writer) = &self.cache_writer {
            self.last_cache_error = writer.flush_now(snap);
        } else if let Some(cache) = &self.cache_store {
            match cache.save(&snap) {
                Ok(()) => self.last_cache_error = None,
                Err(err) => self.last_cache_error = Some(err.to_string()),
            }
        }
    }

    fn send_frames(&mut self, frames: Vec<ClientFrame>) -> Result<(), SessionError> {
        if frames.is_empty() {
            return Ok(());
        }
        self.ensure_not_terminal()?;
        for frame in frames {
            self.transport
                .send(frame)
                .map_err(SessionError::Transport)?;
        }
        Ok(())
    }

    fn ingest_hub_frame(&mut self, frame: HubFrame) -> Result<Vec<ClientFrame>, SessionError> {
        let signer = &self.challenge_signer;
        let hash = self.transport.handshake_hash();
        let step = self
            .connection
            .on_hub_frame(frame, |ch: &AuthChallenge| signer(ch, &hash))?;
        if step.should_close {
            self.transport.close();
        }

        for event in step.events {
            match event {
                ConnectionEvent::Bootstrapped(boot) => {
                    if let Err(err) = self.store.apply_bootstrap(*boot) {
                        return Err(SessionError::Api(err.to_string()));
                    }
                    self.write_queue.on_seq_advanced(self.store.last_seq);
                    self.prune_terminal_entity_failures();
                    self.bootstrapped_since_poll = true;
                }
                ConnectionEvent::Reply { id, reply } => {
                    if let Some(query) = self.pending_queries.remove(&id) {
                        match *reply {
                            Reply::Ok { result } if is_view_query(&query) => {
                                self.view_replies.push(ViewReply::Ok { query, result });
                            }
                            Reply::Ok { result } => {
                                if let Err(err) = self.store.apply_query_result(&query, result) {
                                    return Err(SessionError::Api(err.to_string()));
                                }
                            }
                            Reply::Error(err) if is_view_query(&query) => {
                                self.view_replies.push(ViewReply::Err { query, error: err });
                            }
                            Reply::Error(err) => {
                                self.last_api_error = Some(err);
                            }
                            Reply::Written(_) => {}
                        }
                    } else if self.pending_blob_puts.remove(&id).is_some() {
                        match *reply {
                            Reply::Written(ack) => {
                                if let WriteResult::BlobStored { blob, complete } = ack.result {
                                    self.blob_put_outcomes.push(BlobPutOutcome::Stored {
                                        req_id: id,
                                        blob,
                                        complete,
                                    });
                                } else {
                                    self.blob_put_outcomes.push(BlobPutOutcome::Failed {
                                        req_id: id,
                                        error: Box::new(ApiError {
                                            code: ut_protocol::api::ErrorCode::Internal,
                                            message: "附件上传返回了非预期的写回执".to_owned(),
                                            latest: None,
                                        }),
                                    });
                                }
                            }
                            Reply::Error(err) => {
                                self.last_api_error = Some(err.clone());
                                self.blob_put_outcomes.push(BlobPutOutcome::Failed {
                                    req_id: id,
                                    error: Box::new(err),
                                });
                            }
                            Reply::Ok { .. } => {}
                        }
                    } else if let Some(outcome) =
                        self.write_queue.on_reply(id, *reply, self.store.last_seq)
                    {
                        if let WriteOutcome::Failed { error, .. } = &outcome {
                            self.last_api_error = Some((**error).clone());
                        }
                        self.last_write_outcomes.push(outcome);
                    }
                }
                ConnectionEvent::Durable(durable) => {
                    let cleanup = match &durable.change {
                        Change::Upsert { data } => match data.as_ref() {
                            EntityView::Approval(a) if a.status != ApprovalStatus::Pending => {
                                Some((Some(a.id.clone()), None))
                            }
                            EntityView::Outbox(o)
                                if matches!(
                                    o.status,
                                    OutboxStatus::Approved
                                        | OutboxStatus::Sending
                                        | OutboxStatus::Sent
                                        | OutboxStatus::Rejected
                                        | OutboxStatus::Invalidated
                                ) =>
                            {
                                Some((None, Some(o.id.clone())))
                            }
                            _ => None,
                        },
                        Change::Delete { entity, id } => match entity {
                            EntityKind::Approval => Some((Some(ApprovalId(id.clone())), None)),
                            EntityKind::Outbox => Some((None, Some(OutboxId(id.clone())))),
                            _ => None,
                        },
                    };
                    self.store.apply_durable(durable);
                    self.write_queue.on_seq_advanced(self.store.last_seq);
                    if let Some((aid, oid)) = cleanup {
                        if let Some(id) = aid {
                            self.write_queue.clear_failed_or_unknown_for_approval(&id);
                        }
                        if let Some(id) = oid {
                            self.write_queue.clear_failed_or_unknown_for_outbox(&id);
                        }
                    }
                }
                ConnectionEvent::Delta(delta) => {
                    let _ = self.store.apply_delta(delta);
                }
                ConnectionEvent::Snapshot(snapshot) => {
                    self.store.apply_snapshot(snapshot);
                }
                ConnectionEvent::Beat(beat) => {
                    self.store.apply_beat(beat);
                    self.write_queue.on_seq_advanced(self.store.last_seq);
                }
                ConnectionEvent::Refused(_) | ConnectionEvent::ResetRequested => {}
            }
        }
        Ok(step.outgoing)
    }

    fn prune_terminal_entity_failures(&mut self) {
        let terminal_approvals: Vec<ApprovalId> = self
            .write_queue
            .entries()
            .iter()
            .filter_map(|entry| entry.approval_id())
            .filter(|id| self.store.approvals.get(*id).is_none_or(|a| a.status != ApprovalStatus::Pending))
            .cloned()
            .collect();
        for aid in terminal_approvals {
            self.write_queue.clear_failed_or_unknown_for_approval(&aid);
        }

        let terminal_outboxes: Vec<OutboxId> = self
            .write_queue
            .entries()
            .iter()
            .filter_map(|e| match &e.command {
                Command::OutboxRetry { outbox, .. }
                | Command::OutboxDiscard { outbox }
                | Command::OutboxEdit { outbox, .. }
                | Command::OutboxPreflight { outbox, .. }
                | Command::OutboxAiRevise { outbox, .. }
                | Command::OutboxRestoreRevision { outbox, .. }
                    if self.store.outbox.get(outbox).is_none_or(|o| {
                        matches!(
                            o.status,
                            OutboxStatus::Approved
                                | OutboxStatus::Sending
                                | OutboxStatus::Sent
                                | OutboxStatus::Rejected
                                | OutboxStatus::Invalidated
                        )
                    }) =>
                {
                    Some(outbox.clone())
                }
                _ => None,
            })
            .collect();
        for oid in terminal_outboxes {
            self.write_queue.clear_failed_or_unknown_for_outbox(&oid);
        }
    }
}

/// Default client `VersionReport` reported on `ChannelHello` (Desktop or Android).
pub fn default_desktop_version() -> VersionReport {
    VersionReport {
        component: if cfg!(target_os = "android") {
            Component::Android
        } else {
            Component::Desktop
        },
        version: env!("CARGO_PKG_VERSION").to_owned(),
        commit: option_env!("UT_GIT_SHA").unwrap_or("unknown").to_owned(),
        build_seq: option_env!("UT_BUILD_SEQ")
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse().ok()),
        built_at: option_env!("UT_BUILT_AT")
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse().ok()),
        target: Some(format!(
            "{}-{}",
            std::env::consts::ARCH,
            std::env::consts::OS
        )),
        externals: Vec::new(),
    }
}

fn now_ms() -> TsMs {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_hub::DEMO_HUB_ID;
    use crate::write_queue::QueuedWriteStatus;
    use tempfile::TempDir;
    use ut_protocol::api::types::{ActionId, ApprovalId, HubId, OutboxId};
    use ut_protocol::api::views::{OutboxStatus, SeatPhase};
    use ut_protocol::api::{Decision, ErrorCode, WriteAck, WriteResult};

    #[test]
    fn production_constructor_does_not_use_demo_seed_signer() {
        let profile = HubProfile {
            hub_id: HubId::from(DEMO_HUB_ID),
            label: "未配对测试".to_owned(),
            kind: HubProfileKind::LocalSelfHosted,
            endpoint: HubEndpoint::Loopback {
                url: "ws://127.0.0.1:7840/v1/api".to_owned(),
            },
            device_id: Some(DeviceId::from("dev-desktop-main")),
        };
        let mut session = ClientSession::new(
            profile,
            default_desktop_version(),
            FakeHubTransport::demo(),
            None,
        );
        session.begin_connect().expect("hello can be queued");
        let _ = session.poll_events();
        assert!(matches!(
            session.connection.state(),
            ConnectionState::Refused(_) | ConnectionState::Handshaking { .. }
        ));
        assert!(session.last_api_error().is_none());
    }

    #[test]
    fn demo_session_bootstraps_loads_project_and_runs_action_end_to_end() {
        let mut session = ClientSession::demo_fake();
        let state = session.connect_and_bootstrap().expect("connect");
        assert!(state.is_connected());
        assert_eq!(session.store.projects.len(), 2);
        assert_eq!(session.store.waiting_count(), 5);

        let proj_id = ProjectId::from("proj-harbor-roster");
        session
            .load_project_status(proj_id.clone())
            .expect("status");
        assert!(session.store.status_pages.contains_key(&proj_id));

        let lane_sched = LaneId::from("th_harbor_sched");
        session.load_thread(lane_sched.clone()).expect("thread");
        session.load_diff(lane_sched.clone()).expect("diff");
        assert!(session.store.items_for_lane(&lane_sched).len() >= 3);
        assert_eq!(session.store.diffs_by_lane[&lane_sched].files.len(), 2);

        // Run a one-click action -> creates an Action thread.
        session
            .send_command(Command::ActionRun {
                project: proj_id,
                action: ActionId::from("test"),
            })
            .expect("action");
        let outcomes = session.take_write_outcomes();
        let action_lane = outcomes.into_iter().find_map(|o| match o {
            WriteOutcome::Committed { ack, .. } | WriteOutcome::AckedPendingStream { ack, .. } => {
                match ack.result {
                    WriteResult::ActionStarted { lane } => Some(lane),
                    _ => None,
                }
            }
            WriteOutcome::Failed { .. } | WriteOutcome::OutcomeUnknown { .. } => None,
        });
        let action_lane = action_lane.expect("action should return started lane");
        assert!(session.store.threads.contains_key(&action_lane));
    }

    #[test]
    fn queued_write_survives_disconnect_and_persists_in_hub_isolated_cache() {
        let dir = TempDir::new().expect("tempdir");
        let cache = HubCacheStore::new(dir.path());
        let transport = FakeHubTransport::demo();
        let profile = HubProfile {
            hub_id: transport.hub.hub_id.clone(),
            label: "假主".to_owned(),
            kind: HubProfileKind::LocalSelfHosted,
            endpoint: HubEndpoint::Loopback {
                url: "ws://127.0.0.1:7840/v1/api".to_owned(),
            },
            device_id: Some(DeviceId::from("dev-desktop-main")),
        };

        let mut session = ClientSession::new(
            profile,
            default_desktop_version(),
            transport,
            Some(cache.clone()),
        );
        session.set_challenge_signer(Box::new(|ch, h| {
            sign_challenge_with_seed(DeviceId::from("dev-desktop-main"), &DEMO_DEVICE_SEED, h, ch)
        }));
        session.connect_and_bootstrap().expect("connect");
        session.on_disconnected("network drop");

        // Enqueue while offline: stays in write queue & saved to cache.
        session
            .send_command(Command::ThreadSend {
                lane: LaneId::from("console:main"),
                text: "离线排队发送".to_owned(),
                attachments: Vec::new(),
                mode: None,
            })
            .expect("enqueue offline");
        assert_eq!(session.write_queue.active_count(), 1);
        let saved = cache
            .load(&HubId::from(DEMO_HUB_ID))
            .expect("load")
            .expect("saved");
        assert_eq!(saved.write_queue.active_count(), 1);

        // Reconnect flushes the queued write automatically.
        session.connect_and_bootstrap().expect("reconnect");
        assert_eq!(session.write_queue.active_count(), 0);
        session
            .load_thread(LaneId::from("console:main"))
            .expect("items");
        assert!(
            session
                .store
                .items_for_lane(&LaneId::from("console:main"))
                .iter()
                .any(|i| i.text.as_deref() == Some("离线排队发送"))
        );
    }

    #[test]
    fn restart_recovers_persisted_inflight_write_without_dropping_or_req_id_mismatch() {
        let dir = TempDir::new().expect("tempdir");
        let cache = HubCacheStore::new(dir.path());
        let profile = HubProfile {
            hub_id: HubId::from(DEMO_HUB_ID),
            label: "假主".to_owned(),
            kind: HubProfileKind::LocalSelfHosted,
            endpoint: HubEndpoint::Loopback {
                url: "ws://127.0.0.1:7840/v1/api".to_owned(),
            },
            device_id: Some(DeviceId::from("dev-desktop-main")),
        };

        // Session 1: connect, switch transport to deferred so write stays InFlight when persisted.
        let mut session1 = ClientSession::new(
            profile.clone(),
            default_desktop_version(),
            FakeHubTransport::demo(),
            Some(cache.clone()),
        );
        session1.set_challenge_signer(Box::new(|ch, h| {
            sign_challenge_with_seed(DeviceId::from("dev-desktop-main"), &DEMO_DEVICE_SEED, h, ch)
        }));
        session1.connect_and_bootstrap().expect("connect 1");
        session1.transport.set_deferred(true);

        let op1 = session1
            .send_command(Command::ThreadSend {
                lane: LaneId::from("console:main"),
                text: "重启前在途写".to_owned(),
                attachments: Vec::new(),
                mode: None,
            })
            .expect("enqueue inflight");
        assert!(matches!(
            session1.write_queue.entries()[0].status,
            QueuedWriteStatus::InFlight { .. }
        ));
        drop(session1);

        // Session 2: cold restart from disk cache -> InFlight must revert to Pending immediately.
        let mut session2 = ClientSession::new(
            profile,
            default_desktop_version(),
            FakeHubTransport::demo(),
            Some(cache),
        );
        session2.set_challenge_signer(Box::new(|ch, h| {
            sign_challenge_with_seed(DeviceId::from("dev-desktop-main"), &DEMO_DEVICE_SEED, h, ch)
        }));
        assert_eq!(session2.write_queue.entries().len(), 1);
        assert_eq!(session2.write_queue.entries()[0].op_id, op1);
        assert!(matches!(
            session2.write_queue.entries()[0].status,
            QueuedWriteStatus::Pending
        ));

        // Enqueue a second write before reconnecting; reconnect must replay BOTH cleanly.
        let op2 = session2
            .send_command(Command::ThreadSend {
                lane: LaneId::from("console:main"),
                text: "重启后新写".to_owned(),
                attachments: Vec::new(),
                mode: None,
            })
            .expect("enqueue op2");
        session2.connect_and_bootstrap().expect("reconnect 2");
        let outcomes = session2.take_write_outcomes();
        assert_eq!(outcomes.len(), 2);
        assert!(
            outcomes
                .iter()
                .any(|o| matches!(o, WriteOutcome::Committed { op_id, .. } | WriteOutcome::AckedPendingStream { op_id, .. } if op_id == &op1))
        );
        assert!(
            outcomes
                .iter()
                .any(|o| matches!(o, WriteOutcome::Committed { op_id, .. } | WriteOutcome::AckedPendingStream { op_id, .. } if op_id == &op2))
        );
        assert_eq!(session2.write_queue.active_count(), 0);
        session2
            .load_thread(LaneId::from("console:main"))
            .expect("items");
        let texts: Vec<&str> = session2
            .store
            .items_for_lane(&LaneId::from("console:main"))
            .iter()
            .filter_map(|i| i.text.as_deref())
            .collect();
        assert!(texts.contains(&"重启前在途写"));
        assert!(texts.contains(&"重启后新写"));
    }

    #[test]
    fn async_deferred_transport_delivers_late_write_reply_via_poll_events() {
        let mut session = ClientSession::demo_fake();
        session.connect_and_bootstrap().expect("connect");
        session.transport.set_deferred(true);

        let op_id = session
            .send_command(Command::ThreadCreate {
                project: Some(ProjectId::from("proj-harbor-roster")),
                title: Some("晚到回执线程".to_owned()),
                role: None,
                agent: None,
                workdir: None,
                branch: None,
                worktree: false,
            })
            .expect("send deferred");
        // No synchronous reply has arrived yet.
        assert!(session.take_write_outcomes().is_empty());
        assert_eq!(session.transport.pending_outbound_count(), 1);

        // Deliver asynchronously later and poll.
        assert_eq!(session.transport.deliver_all(), 1);
        assert!(session.poll_events().expect("poll") >= 2);
        let outcomes = session.take_write_outcomes();
        assert_eq!(outcomes.len(), 1);
        assert!(matches!(
            &outcomes[0],
            WriteOutcome::Committed {
                op_id: id,
                ack: WriteAck {
                    result: WriteResult::ThreadCreated { .. },
                    ..
                },
                ..
            } | WriteOutcome::AckedPendingStream {
                op_id: id,
                ack: WriteAck {
                    result: WriteResult::ThreadCreated { .. },
                    ..
                },
                ..
            } if id == &op_id
        ));
    }

    #[test]
    fn approval_outbox_and_blocked_seat_flows_sync_through_events() {
        let mut session = ClientSession::demo_fake();
        session.connect_and_bootstrap().expect("connect");

        // Preflight then approve outbox send card.
        let ob_id = OutboxId::from("ob_harbor_vendor_2");
        session
            .send_command(Command::OutboxPreflight {
                outbox: ob_id.clone(),
                draft_version: 1,
            })
            .expect("preflight");
        assert!(
            session.store.outbox[&ob_id]
                .preflight
                .as_ref()
                .is_some_and(|p| p.ok)
        );

        session
            .send_command(Command::ApprovalDecide {
                approval: ApprovalId::from("ap_send_vendor"),
                draft_version: 1,
                decision: Decision::Approve { text: None },
            })
            .expect("approve");
        // Approve transitions to Approved (NOT immediately Sent).
        assert_eq!(session.store.outbox[&ob_id].status, OutboxStatus::Approved);
        assert_eq!(session.store.waiting_count(), 4);

        // Delivery steps Approved -> Sending -> Sent via durable events.
        let f1 = session.transport.hub.step_outbox_delivery(&ob_id);
        session.transport.push_server_frames(f1);
        session.poll_events().expect("poll sending");
        assert_eq!(session.store.outbox[&ob_id].status, OutboxStatus::Sending);

        let f2 = session.transport.hub.step_outbox_delivery(&ob_id);
        session.transport.push_server_frames(f2);
        session.poll_events().expect("poll sent");
        assert_eq!(session.store.outbox[&ob_id].status, OutboxStatus::Sent);

        // Push a seat Blocked transition -> seat lanes reject ThreadSend with Unavailable.
        let frames = session.transport.hub.set_seat_state(
            SeatPhase::Blocked,
            ut_protocol::api::types::AgentSlot::Primary,
            Some(("node-mac-main", "Mac 节点", true)),
            None,
            vec![ut_protocol::api::views::SeatWait::PrimaryAgent],
            Vec::new(),
        );
        session.transport.push_server_frames(frames);
        session.poll_events().expect("poll seat");
        assert!(session.store.is_seat_blocked());
        assert!(
            !session
                .store
                .can_send_to_lane(&LaneId::from("console:main"))
        );

        session
            .send_command(Command::ThreadSend {
                lane: LaneId::from("console:main"),
                text: "受阻期间发送".to_owned(),
                attachments: Vec::new(),
                mode: None,
            })
            .expect("send returns ok but hub replies unavailable");
        assert_eq!(
            session.last_api_error().map(|e| e.code),
            Some(ErrorCode::Unavailable)
        );
    }

    #[test]
    fn split_reply_and_events_mode_delivers_reply_before_durable() {
        let mut session = ClientSession::demo_fake();
        session.connect_and_bootstrap().expect("connect");
        session.transport.set_split_reply_and_events(true);

        let ob_id = OutboxId::from("ob_harbor_vendor_2");
        let _ = session
            .send_command(Command::OutboxEdit {
                outbox: ob_id.clone(),
                draft_version: 1,
                text: "拆批测试新草稿".to_owned(),
                feishu_card: None,
                mentions: None,
            })
            .expect("send edit");

        // Batch 1 delivered Reply only: write outcome arrived, but store is still on v1 until batch 2.
        let outcomes = session.take_write_outcomes();
        assert_eq!(outcomes.len(), 1);
        assert!(matches!(
            outcomes[0],
            WriteOutcome::AckedPendingStream { .. }
        ));
        assert_eq!(session.store.outbox[&ob_id].draft_version, 1);
        assert!(session.transport.held_event_count() >= 1);

        // Batch 2 delivers Durable events -> store catches up to v2 and write queue retires.
        assert!(session.transport.deliver_held_events() >= 1);
        session.drive_to_idle().expect("drive batch 2");
        assert_eq!(session.store.outbox[&ob_id].draft_version, 2);
        assert_eq!(session.store.outbox[&ob_id].text, "拆批测试新草稿");
        assert_eq!(session.write_queue.active_count(), 0);
    }

    /// Regression Round 3 #2: disconnecting mid-upload MUST emit `BlobPutOutcome::Failed` for
    /// every in-flight chunk and clear `pending_blob_puts` so uploads never stall forever.
    #[test]
    fn disconnect_fails_in_flight_blob_puts_and_clears_pending_set() {
        let mut session = ClientSession::demo_fake();
        session.connect_and_bootstrap().expect("connect");
        session.transport.set_deferred(true);

        let req_id = session
            .send_blob_chunk("a".repeat(64), 0, 1024, "AAAA".to_owned())
            .expect("send blob chunk");
        assert_eq!(session.pending_blob_put_count(), 1);

        session.on_disconnected("wifi dropped");
        assert_eq!(session.pending_blob_put_count(), 0);
        let outcomes = session.take_blob_put_outcomes();
        assert_eq!(outcomes.len(), 1);
        assert!(matches!(
            &outcomes[0],
            BlobPutOutcome::Failed { req_id: id, error }
                if *id == req_id && error.message.contains("wifi dropped")
        ));
    }

    /// Regression Round 3 #1 (N9): unpairing mid-handshake MUST replace the signer with a
    /// permanently refusing stub, close the transport, drop any racing `Challenge`, keep
    /// `Unpaired` terminal state, and never recreate disk cache.
    #[test]
    fn mark_unpaired_mid_handshake_closes_transport_replaces_signer_and_drops_racing_challenge() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct RacingTransport {
            inbound: VecDeque<HubFrame>,
            closed: bool,
            sent: usize,
        }
        impl HubTransport for RacingTransport {
            fn send(&mut self, _frame: ClientFrame) -> Result<(), String> {
                self.sent += 1;
                Ok(())
            }
            fn poll(&mut self) -> Result<Vec<HubFrame>, String> {
                Ok(self.inbound.drain(..).collect())
            }
            fn close(&mut self) {
                self.closed = true;
            }
            fn handshake_hash(&self) -> [u8; 32] {
                crate::fake_hub::TEST_HANDSHAKE_HASH
            }
            fn wait_for_activity(&mut self, _max: std::time::Duration) {}
        }

        let dir = TempDir::new().expect("tempdir");
        let cache = HubCacheStore::new(dir.path());
        let hub_id = HubId::from(DEMO_HUB_ID);
        let profile = HubProfile {
            hub_id: hub_id.clone(),
            label: "N9 测试".to_owned(),
            kind: HubProfileKind::LocalSelfHosted,
            endpoint: HubEndpoint::Loopback {
                url: "ws://127.0.0.1:7840/v1/api".to_owned(),
            },
            device_id: Some(DeviceId::from("dev-desktop-main")),
        };
        let transport = RacingTransport {
            inbound: VecDeque::new(),
            closed: false,
            sent: 0,
        };
        let mut session = ClientSession::new(
            profile,
            default_desktop_version(),
            transport,
            Some(cache.clone()),
        );
        let sign_calls = Arc::new(AtomicUsize::new(0));
        let sign_calls_clone = Arc::clone(&sign_calls);
        session.set_challenge_signer(Box::new(move |ch, h| {
            sign_calls_clone.fetch_add(1, Ordering::SeqCst);
            sign_challenge_with_seed(DeviceId::from("dev-desktop-main"), &DEMO_DEVICE_SEED, h, ch)
        }));

        // Start reconnect handshake (sends Hello), then unpair BEFORE Challenge arrives.
        session.begin_connect().expect("begin");
        assert_eq!(session.transport.sent, 1);
        session.mark_unpaired("用户解除配对");
        assert!(session.transport.closed);
        assert!(session.connection.state().is_unpaired());

        // Even if a racing Challenge slips in from the transport after unpair, it MUST be dropped
        // without calling the original signer, without sending Auth, without becoming Connected,
        // and without writing cache.json!
        session
            .transport
            .inbound
            .push_back(HubFrame::Challenge(AuthChallenge {
                hub_id: hub_id.clone(),
                nonce: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned(),
            }));
        let _ = session.poll_events().expect("poll racing challenge");
        assert_eq!(sign_calls.load(Ordering::SeqCst), 0);
        assert_eq!(session.transport.sent, 1);
        assert!(session.connection.state().is_unpaired());
        assert!(!cache.cache_path(&hub_id).expect("path").exists());
    }

    /// Regression Round 4 #2: once a session enters terminal `Refused` (e.g. `DeviceRevoked`),
    /// `query()`, `send_command_with_expiry()`, `send_blob_chunk()`, and `persist_cache()` MUST all
    /// refuse to send, enqueue, or persist cache, and the transport MUST be closed.
    #[test]
    fn refused_device_revoked_blocks_query_writes_blob_and_persist_cache() {
        use ut_protocol::api::types::{HandshakeRefusal, RefusalReason};

        let dir = TempDir::new().expect("tempdir");
        let cache = HubCacheStore::new(dir.path());
        let transport = FakeHubTransport::new_deferred(FakeHub::demo());
        let hub_id = transport.hub.hub_id.clone();
        let profile = HubProfile {
            hub_id: hub_id.clone(),
            label: "Refused 终态测试".to_owned(),
            kind: HubProfileKind::LocalSelfHosted,
            endpoint: HubEndpoint::Loopback {
                url: "ws://127.0.0.1:7840/v1/api".to_owned(),
            },
            device_id: Some(DeviceId::from("dev-desktop-main")),
        };
        let mut session = ClientSession::new(
            profile,
            default_desktop_version(),
            transport,
            Some(cache.clone()),
        );
        session.begin_connect().expect("begin");
        session
            .transport
            .push_server_frames(vec![HubFrame::Refused(HandshakeRefusal {
                reason: RefusalReason::DeviceRevoked,
                message: "设备已被吊销，请重新配对".to_owned(),
            })]);
        let _ = session.poll_events().expect("poll refused");

        assert!(session.connection.state().is_refused());
        assert!(session.connection.state().is_terminal());
        assert!(session.transport.is_closed());
        assert!(
            !cache.cache_path(&hub_id).expect("path").exists(),
            "Refused terminal state must not persist cache.json"
        );

        let q_err = session
            .query(Query::Bootstrap)
            .expect_err("query must fail in Refused terminal state");
        assert!(matches!(q_err, SessionError::Refused(_)));

        let w_err = session
            .send_command_with_expiry(
                Command::ThreadSend {
                    lane: LaneId::from("console:main"),
                    text: "吊销后不应发送".to_owned(),
                    attachments: Vec::new(),
                    mode: None,
                },
                None,
            )
            .expect_err("send_command_with_expiry must fail in Refused terminal state");
        assert!(matches!(w_err, SessionError::Refused(_)));
        assert!(session.write_queue.entries().is_empty());

        let b_err = session
            .send_blob_chunk("a".repeat(64), 0, 4, "AAAA".to_owned())
            .expect_err("send_blob_chunk must fail in Refused terminal state");
        assert!(matches!(b_err, SessionError::Refused(_)));

        session.persist_cache();
        assert!(
            !cache.cache_path(&hub_id).expect("path").exists(),
            "explicit persist_cache() must be a no-op in Refused terminal state"
        );
    }

    #[test]
    fn failed_query_and_disconnect_do_not_leak_pending_queries() {
        let mut offline = ClientSession::new(
            HubProfile {
                hub_id: HubId::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
                label: "offline".into(),
                kind: crate::HubProfileKind::LocalSelfHosted,
                endpoint: HubEndpoint::Loopback {
                    url: "ws://127.0.0.1:1/v1/api".into(),
                },
                device_id: Some(DeviceId::from("dev-1")),
            },
            default_desktop_version(),
            crate::hub_link::DesktopTransport::Offline,
            None,
        );
        assert!(offline.load_thread(LaneId::from("console:main")).is_err());
        assert!(
            offline.pending_queries.is_empty(),
            "failed send must roll back pending_queries"
        );

        let mut live = ClientSession::demo_fake();
        live.connect_and_bootstrap().expect("connect");
        live.transport.set_deferred(true);
        live.load_thread(LaneId::from("console:main"))
            .expect("enqueue query");
        assert_eq!(live.pending_queries.len(), 1);
        live.on_disconnected("drop");
        assert!(
            live.pending_queries.is_empty(),
            "disconnect must clear pending_queries"
        );
    }
}
