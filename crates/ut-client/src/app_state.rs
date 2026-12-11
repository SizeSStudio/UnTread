//! UI-independent desktop workbench controller backed by [`ClientSession`] and `/api/v1` types
//! (`docs/tech/12-rust-migration.md` §5.1).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read as _;
use std::path::{Component as PathComponent, Path, PathBuf};
use std::sync::mpsc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use ut_protocol::api::project::{ActionNodeKeyword, ActionNodeSel};
use ut_protocol::api::types::{
    ActionId, AgentId, AgentSlot, AgentSpec, ApprovalId, BlobRef, ClientOpId, DeviceId, DeviceRole,
    HandshakeRefusal, HubId, ItemId, LaneId, OutboxId, ProjectId, RefusalReason, Seq, TsMs,
};
use ut_protocol::api::views::{
    ApprovalKind, ApprovalStatus, ApprovalView, ChannelKind, ComponentState, EntityView, Identity,
    OutboxStatus, OutboxView, PatrolStatus, ProjectView, ReviewStatus, ReviewVerdict, SeatPhase,
    SeatView, SeatWait, ThreadStatus, ThreadView, WaitingKind, WaitingView,
};
use ut_protocol::api::{Command, Decision, ErrorCode, HubFrame, WriteResult};
use zeroize::{Zeroize, Zeroizing};

use crate::blob_spool::{
    ChunkReader, DEFAULT_MAX_ATTACHMENT_BYTES, SpoolWriter, SpooledBlob, UploadWakeup,
};
use crate::connection::ConnectionState;
use crate::diff_parser::{ParsedFileDiff, parse_diff_payload};
use crate::fake_hub::{
    DEMO_DEVICE_SEED, DEMO_HUB_ID, FakeHub, compute_outbox_hash, outbox_meta_contains_internal_id,
    text_contains_internal_id,
};
use crate::hub_link::DesktopTransport;
use crate::keystore::{DeviceKeyStore, DeviceKeypair, KeystoreError};
use crate::pairing::{PairingError, execute_pairing, parse_invite_link, unpair_hub};
use crate::platform::{self, KeystoreBackend};
use crate::session::{BlobPutOutcome, ClientSession, FakeHubTransport, default_desktop_version};
use crate::store::HubCacheStore;
use crate::workbench::{AttachmentMeta, ComposerState, DEMO_STREAM_CHUNKS, DiffViewMode};
use crate::write_queue::{QueuedWriteStatus, WriteOutcome};

/// Default TTL (10 minutes) for an approval clicked while offline before it expires without auto-send.
pub const DEFAULT_OFFLINE_APPROVAL_TTL_MS: i64 = 10 * 60 * 1_000;

/// Maximum number of 64 KiB `BlobPut` chunks transmitted within a single [`DesktopAppState::poll_events`]
/// call so large uploads never monopolize a single UI event loop tick (Round 4 #1 / N7).
pub const MAX_UPLOAD_CHUNKS_PER_POLL: usize = 4;

/// Maximum local HTML artifact size (2 MiB) loaded directly into the right-hand `活页` WebView (D26).
pub const MAX_HTML_PREVIEW_BYTES: u64 = 2 * 1024 * 1024;

/// Group label assigned to projects without an explicit `project.group`.
pub const UNGROUPED_PROJECT_LABEL: &str = "未分组";

/// A failed message (upload or send failure) preserved as a standalone unsent item in its owning
/// thread when the user has already switched threads or started typing a new message (Round 4 #3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedUnsentMessage {
    pub id: u64,
    pub lane: LaneId,
    pub text: String,
    pub attachments: Vec<AttachmentMeta>,
    pub error: String,
}

/// Second fictitious 32-char lowercase hex hub_id pre-registered in demo mode for hub-switch pairing tests.
pub const DEMO_SECOND_HUB_ID: &str = "11111111111111111111111111111111";

/// Loopback endpoint URL for the second fictitious demo hub.
pub const DEMO_SECOND_HUB_URL: &str = "ws://127.0.0.1:7841/v1/api";

/// Four project workbench tabs defined in 12 §5.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProjectTab {
    #[default]
    Threads,
    Status,
    Outbox,
    Actions,
}

impl ProjectTab {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Threads => "线程",
            Self::Status => "状态",
            Self::Outbox => "发件箱",
            Self::Actions => "动作",
        }
    }

    pub const fn test_id(self) -> &'static str {
        match self {
            Self::Threads => "tab-threads",
            Self::Status => "tab-status",
            Self::Outbox => "tab-outbox",
            Self::Actions => "tab-actions",
        }
    }
}

/// Top-level route active in the desktop main pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopRoute {
    /// Pure decision & cross-project overview board without a bottom chat composer (D26).
    Today,
    /// Global main conversation (`console:main`).
    MainChat,
    /// Project workbench with its 4 operational tabs.
    Project {
        project_id: ProjectId,
        tab: ProjectTab,
    },
    /// Global waiting queue (`等你 N`).
    Waiting,
    /// Global seat & node status overview.
    Seat,
    /// Pairing, identity keystore, connected devices, and G5 connection status.
    Pairing,
}

/// Width preset for the on-demand right-hand `活页` (Inspector) pane (D26).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InspectorWidth {
    #[default]
    Half,
    TwoThirds,
}

/// Active thread artifact tab rendered inside the right-hand `活页` (Inspector) (D26).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadArtifactTab {
    HtmlPreview {
        path: String,
        html: Option<String>,
        error: Option<String>,
    },
    Diff,
    Progress,
}

/// On-demand right-hand contextual `活页` (Inspector) target (D26).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InspectorState {
    Outbox(OutboxId),
    Approval(ApprovalId),
    ThreadArtifact(ThreadArtifactTab),
}

/// Filter/grouping tab on the `今日` cross-project overview board (D26).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TodayBoardTab {
    #[default]
    Attention,
    All,
    Grouped,
}

impl TodayBoardTab {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Attention => "需关注",
            Self::All => "全部项目",
            Self::Grouped => "按分组",
        }
    }

    pub const fn test_id(self) -> &'static str {
        match self {
            Self::Attention => "today-tab-attention",
            Self::All => "today-tab-all",
            Self::Grouped => "today-tab-grouped",
        }
    }
}

/// Semantic tone for single-slot in-place toast notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToastTone {
    #[default]
    Neutral,
    Positive,
    Pending,
    Danger,
}

/// Single-slot in-place toast notice surfaced in the workbench chrome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastNotice {
    pub id: u64,
    pub text: String,
    pub tone: ToastTone,
}

/// Navigation target returned by `⌘K` command palette search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteTarget {
    Today,
    MainChat,
    Seat,
    Project(ProjectId),
    Thread(LaneId),
    WaitingItem(String),
}

/// One searchable entry returned by [`DesktopAppState::command_palette_results`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteItem {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub category: &'static str,
    pub target: PaletteTarget,
}

/// Filter buckets for the global `等你 N` queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WaitingFilter {
    #[default]
    All,
    ApprovalsAndOutbox,
    AsksAndGlances,
    ReviewsAndDeliveries,
    SeatAndTasks,
}

impl WaitingFilter {
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::ApprovalsAndOutbox => "审批与外发",
            Self::AsksAndGlances => "询问与看一眼",
            Self::ReviewsAndDeliveries => "复核与版本",
            Self::SeatAndTasks => "席位与任务",
        }
    }

    pub const fn test_id(self) -> &'static str {
        match self {
            Self::All => "waiting-filter-all",
            Self::ApprovalsAndOutbox => "waiting-filter-approvals",
            Self::AsksAndGlances => "waiting-filter-asks",
            Self::ReviewsAndDeliveries => "waiting-filter-reviews",
            Self::SeatAndTasks => "waiting-filter-seat",
        }
    }
}

/// Optimistic-lock conflict record surfaced when approving/editing a stale `draft_version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictNotice {
    pub approval_id: ApprovalId,
    pub server_version: u32,
    pub server_text: String,
}

/// Local outbox draft editor buffer pinned to the exact server `draft_version` the user viewed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxDraftBuffer {
    /// Exact server `draft_version` that this buffer was loaded from.
    pub base_version: u32,
    /// Server text at `base_version`.
    pub base_text: String,
    /// Current text displayed in the editor box.
    pub text: String,
}

/// Exact `(draft_version, detail)` snapshot rendered on an approval card in `等你 N`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewedApprovalSnapshot {
    pub version: u32,
    pub detail: String,
}

/// Follow-up UI transition triggered asynchronously when a write command's reply arrives.
#[derive(Debug, Clone)]
enum PendingWriteAction {
    OpenCreatedThread,
    OpenActionThread,
    OpenAddedProject,
    PatrolProject {
        project_id: ProjectId,
    },
    SendMessage {
        lane: LaneId,
        text: String,
        attachments: Vec<AttachmentMeta>,
    },
    SetThreadAgent {
        agent_id: Option<String>,
    },
    StopRun,
    ResumeRun,
    SaveOutboxEdit {
        outbox_id: OutboxId,
        base_version: u32,
        submitted_text: String,
    },
    PreflightOutbox {
        outbox_id: OutboxId,
        draft_version: u32,
        auto_approve_after_preflight: Option<ApprovalId>,
    },
    AiReviseOutbox {
        outbox_id: OutboxId,
        base_version: u32,
    },
    SetProjectGroup {
        group: Option<String>,
    },
    RetryOutbox {
        outbox_id: OutboxId,
    },
    DecideApproval {
        approval_id: ApprovalId,
        is_send_approve: bool,
    },
    ShowInviteLink,
    RemoveDevice,
}

/// Tracks an acknowledged `OutboxEdit` whose `Durable` event has not arrived yet (N4 split batch).
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingSaveSync {
    expected_version: u32,
    submitted_text: String,
    ack_seq: Seq,
}

/// Tracks an acknowledged `OutboxAiRevise` whose `Durable` event has not arrived yet (split batch).
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingAiReviseSync {
    expected_version: u32,
    ack_seq: Seq,
}

enum AttachmentSource {
    File(PathBuf),
    Bytes(Vec<u8>),
}

enum UploadStage {
    Spooling {
        rx: mpsc::Receiver<Result<Vec<SpooledBlob>, String>>,
        wakeup: UploadWakeup,
    },
    Streaming {
        blobs: Vec<SpooledBlob>,
        current_idx: usize,
        reader: Option<ChunkReader>,
        awaiting_req_id: Option<u64>,
        completed_refs: Vec<BlobRef>,
    },
}

struct PendingMessageUpload {
    lane: LaneId,
    text: String,
    attachments: Vec<AttachmentMeta>,
    skipped_empty: usize,
    stage: UploadStage,
}

/// Complete desktop application state (pure Rust, zero nsh dependency).
pub struct DesktopAppState {
    pub session: ClientSession<DesktopTransport>,
    /// True when connected to the built-in in-memory `FakeHub` demo instead of a live hub.
    pub is_demo_mode: bool,
    /// When `true`, exposes debug/demo simulation controls (hidden from normal UI by default).
    pub show_demo_controls: bool,
    /// Device id of this local machine's paired node (used when adding local directories via `rfd`).
    pub local_node_id: Option<DeviceId>,
    /// Configurable per-attachment upload size limit in bytes (default: 16 MiB).
    pub max_attachment_bytes: u64,
    /// Configurable TTL (ms) for approval decisions before they expire unsent / unknown.
    pub offline_approval_ttl_ms: i64,
    /// Optional G5 `hub_id`-isolated filesystem cache shared across hub switches & unpair.
    pub cache_store: Option<HubCacheStore>,
    /// Registered demo hub endpoints keyed by URL so pairing opens a dedicated connection to the
    /// invite's own endpoint instead of reusing the current session's transport.
    pub hub_endpoints: BTreeMap<String, FakeHub>,
    pub route: DesktopRoute,
    pub active_lane: LaneId,
    /// Open concurrent threads pinned in the multi-thread tab strip (12 §5.1).
    pub open_threads: Vec<LaneId>,
    /// Drives the session over a live link (drops, refusals, redials); `None` in demo mode.
    pub reconnector: Option<crate::hub_link::Reconnector>,
    /// Runs the live link's I/O (`None` in the pure demo and in tests that don't need it).
    runtime: Option<std::sync::Arc<LiveRuntime>>,
    /// Where the paired hub is remembered (#378); `None` = nothing is saved.
    profile_store: Option<crate::profile_store::PairedProfileStore>,
    /// The OS keychain for live hubs (#356); the demo keeps its in-memory store in `key_store`.
    live_keys: Option<DeviceKeyStore>,
    /// Error captured if opening the native/injected keychain failed at startup (never swallowed).
    live_keys_error: Option<String>,
    /// Hub id of a saved/colliding live hub whose startup failed or key already exists in `live_keys`,
    /// remembered so `unpair_current_hub` can clear `paired-hub.json` + leftover keychain entry.
    stale_saved_hub_id: Option<HubId>,
    /// Pairing over the live link, in flight.
    pairing: Option<crate::hub_link::PairingTask>,
    /// Hub id targeted by the in-flight live pairing task (used to unblock `KeyAlreadyExists`).
    pairing_target_hub_id: Option<HubId>,
    /// Whether the right-side Diff inspector is currently open on the thread screen.
    pub show_diff: bool,
    /// Currently selected file path inside the Diff inspector.
    pub selected_diff_file: Option<String>,
    /// Whether the collapsible Progress record (`Query::Progress`) is open.
    pub show_progress: bool,
    /// Tool call items expanded to show full input/locations/diff action.
    pub expanded_tools: HashSet<ItemId>,
    /// Last HTML artifact handed off to the OS browser (never embedded in app).
    pub last_opened_html: Option<String>,
    pub diff_mode: DiffViewMode,
    pub composer: ComposerState,
    /// Active filter bucket in the `等你 N` view.
    pub waiting_filter: WaitingFilter,
    /// Currently selected `WaitingView.id` in the `等你 N` view.
    pub selected_waiting_id: Option<String>,
    /// Inline free-text reply drafts for `Ask` cards (keyed by `ApprovalId`).
    pub approval_reply_drafts: BTreeMap<ApprovalId, String>,
    /// Optional user-typed rejection reasons for `Send`/`Plan` cards (never hardcoded).
    pub approval_reject_reasons: BTreeMap<ApprovalId, String>,
    /// Exact rendered version & detail last viewed by the user on each approval card.
    pub viewed_approvals: BTreeMap<ApprovalId, ViewedApprovalSnapshot>,
    /// Exact version & detail pinned in the non-conflict stale banner when it first appeared
    /// (Round 3 #8: prevents stale banner confirmation from silently acknowledging a newer v3).
    pub stale_approval_banners: BTreeMap<ApprovalId, ViewedApprovalSnapshot>,
    /// Inline draft editor buffers for `OutboxView` items pinned to their viewed `base_version`.
    pub outbox_drafts: BTreeMap<OutboxId, OutboxDraftBuffer>,
    /// Active optimistic-lock conflict waiting for explicit user acknowledgement.
    pub conflict_notice: Option<ConflictNotice>,
    /// Keychain store holding per-hub Ed25519 private keys (mock in tests/demo, native OS on desktop).
    pub key_store: DeviceKeyStore,
    /// Pairing link input buffer on the Pairing screen.
    /// Holds the link's `#secret`: wiped on every change, clear and drop.
    pub pairing_link_input: Zeroizing<String>,
    /// Self-declared device name submitted during pairing.
    pub pairing_device_name: String,
    /// One-time invite link returned by `Command::PairInvite` (shown once, never persisted).
    /// The one-time link (secret fragment included): zeroized when dropped.
    pub generated_invite_link: Option<ut_protocol::api::types::SecretToken>,
    /// Action waiting for explicit user confirmation (`action.confirm == true`).
    pub confirming_action: Option<(ProjectId, ActionId)>,
    /// Short factual feedback notice shown at top of workspace.
    pub notice: Option<String>,
    /// On-demand right-hand `活页` (Inspector) state (D26, pure in-memory).
    pub inspector: Option<InspectorState>,
    /// Current width preset for the right-hand `活页` (Inspector).
    pub inspector_width: InspectorWidth,
    /// Dark monochrome graphite theme flag (pure in-memory, not persisted to `cache.json`).
    pub theme_dark: bool,
    /// Left sidebar keyword filter matching project name, group name, or thread title.
    pub sidebar_filter: String,
    /// When true, left sidebar retains only projects with active threads or pending items.
    pub sidebar_active_only: bool,
    /// Sidebar group headers currently collapsed.
    pub collapsed_groups: BTreeSet<String>,
    /// Projects independently expanded in the left sidebar tree.
    pub expanded_projects: BTreeSet<ProjectId>,
    /// Projects whose thread list is expanded beyond the default 4-thread fold threshold.
    pub show_all_threads: BTreeSet<ProjectId>,
    /// Whether the sidebar top running/review quick-jump popover is open.
    pub running_popover_open: bool,
    /// Active tab on the `今日` cross-project overview board.
    pub today_board_tab: TodayBoardTab,
    /// Whether the `⌘K` global command palette is open.
    pub command_palette_open: bool,
    /// Current search query inside the `⌘K` global command palette.
    pub command_palette_query: String,
    /// Single-slot in-place toast notice.
    pub toast: Option<ToastNotice>,
    /// Per-outbox inline AI revision instruction input buffers.
    pub outbox_ai_instructions: BTreeMap<OutboxId, String>,
    /// Outbox IDs currently awaiting an in-flight `OutboxAiRevise` write.
    pub outbox_ai_pending: BTreeSet<OutboxId>,
    /// Per-lane draft attachments preserved in memory across thread switches (never in `cache.json`).
    draft_attachments: BTreeMap<LaneId, Vec<AttachmentMeta>>,
    /// Standalone failed unsent entries per lane (never mixed into a newer draft or another lane).
    failed_unsent_by_lane: BTreeMap<LaneId, Vec<FailedUnsentMessage>>,
    next_unsent_id: u64,
    next_toast_id: u64,
    pending_actions: HashMap<ClientOpId, PendingWriteAction>,
    pending_save_syncs: BTreeMap<OutboxId, PendingSaveSync>,
    pending_ai_revise_syncs: BTreeMap<OutboxId, PendingAiReviseSync>,
    active_uploads: Vec<PendingMessageUpload>,
}

/// Live pairing over the network: invite exchange plus the hub's answer.
const LIVE_PAIRING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The tokio runtime behind the live link. Shut down in the background on drop, so dropping the
/// app state never blocks (or panics inside another runtime, as in async tests).
pub struct LiveRuntime(Option<tokio::runtime::Runtime>);

impl LiveRuntime {
    fn new() -> Option<Self> {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("ut-hub-link")
            .enable_all()
            .build()
            .ok()
            .map(|rt| Self(Some(rt)))
    }

    fn handle(&self) -> tokio::runtime::Handle {
        self.0
            .as_ref()
            .map(|rt| rt.handle().clone())
            .expect("runtime present until drop")
    }
}

impl Drop for LiveRuntime {
    fn drop(&mut self) {
        if let Some(rt) = self.0.take() {
            rt.shutdown_background();
        }
    }
}

impl DesktopAppState {
    /// Connects to the in-memory `/api/v1` `FakeHub` and loads initial global + project views.
    pub fn new_connected_demo() -> Self {
        Self::new_connected_demo_inner(None)
    }

    /// Creates a demo desktop state backed by an explicit G5-isolated [`HubCacheStore`].
    pub fn new_connected_demo_with_cache(cache_store: HubCacheStore) -> Self {
        Self::new_connected_demo_inner(Some(cache_store))
    }

    fn new_connected_demo_inner(cache_store: Option<HubCacheStore>) -> Self {
        let transport = FakeHubTransport::demo();
        let hub_id = transport.hub.hub_id.clone();
        let profile = crate::connection::HubProfile {
            hub_id: hub_id.clone(),
            label: "演示模式（本机内存假主）".to_owned(),
            kind: crate::HubProfileKind::LocalSelfHosted,
            endpoint: crate::connection::HubEndpoint::Loopback {
                url: "ws://127.0.0.1:7840/v1/api".to_owned(),
            },
            device_id: Some(DeviceId::from("dev-desktop-main")),
        };
        let mut session = ClientSession::new(
            profile,
            default_desktop_version(),
            DesktopTransport::from(transport),
            cache_store.clone(),
        );
        let _ = session.connect_and_bootstrap();

        let key_store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain)
            .expect("in-memory mock keyring must initialize");
        let demo_kp = DeviceKeypair::from_seed(DEMO_DEVICE_SEED);
        let _ = key_store.store_if_absent(&hub_id, &demo_kp);

        // Pre-register a second fictitious demo hub endpoint so pairing switches hubs over a
        // dedicated connection without reusing the current session's transport.
        let mut hub_b = FakeHub::demo();
        hub_b.hub_id = HubId::from(DEMO_SECOND_HUB_ID);
        hub_b
            .active_invites
            .insert("demo-invite-secret-02".to_owned(), DeviceRole::Client);
        let mut hub_endpoints = BTreeMap::new();
        hub_endpoints.insert(DEMO_SECOND_HUB_URL.to_owned(), hub_b);

        let mut app = Self {
            session,
            is_demo_mode: true,
            show_demo_controls: false,
            local_node_id: Some(DeviceId::from("node-mac-main")),
            max_attachment_bytes: DEFAULT_MAX_ATTACHMENT_BYTES,
            offline_approval_ttl_ms: DEFAULT_OFFLINE_APPROVAL_TTL_MS,
            cache_store,
            hub_endpoints,
            route: DesktopRoute::MainChat,
            active_lane: LaneId::from("console:main"),
            open_threads: Vec::new(),
            reconnector: None,
            runtime: None,
            profile_store: None,
            live_keys: None,
            live_keys_error: None,
            stale_saved_hub_id: None,
            pairing: None,
            pairing_target_hub_id: None,
            show_diff: false,
            selected_diff_file: None,
            show_progress: false,
            expanded_tools: HashSet::new(),
            last_opened_html: None,
            diff_mode: DiffViewMode::Split,
            composer: ComposerState::default(),
            waiting_filter: WaitingFilter::All,
            selected_waiting_id: None,
            approval_reply_drafts: BTreeMap::new(),
            approval_reject_reasons: BTreeMap::new(),
            viewed_approvals: BTreeMap::new(),
            stale_approval_banners: BTreeMap::new(),
            outbox_drafts: BTreeMap::new(),
            conflict_notice: None,
            key_store,
            pairing_link_input: Zeroizing::new(String::new()),
            pairing_device_name: "我的桌面设备".to_owned(),
            generated_invite_link: None,
            confirming_action: None,
            notice: None,
            inspector: None,
            inspector_width: InspectorWidth::Half,
            theme_dark: false,
            sidebar_filter: String::new(),
            sidebar_active_only: false,
            collapsed_groups: BTreeSet::new(),
            expanded_projects: BTreeSet::new(),
            show_all_threads: BTreeSet::new(),
            running_popover_open: false,
            today_board_tab: TodayBoardTab::Attention,
            command_palette_open: false,
            command_palette_query: String::new(),
            toast: None,
            outbox_ai_instructions: BTreeMap::new(),
            outbox_ai_pending: BTreeSet::new(),
            draft_attachments: BTreeMap::new(),
            failed_unsent_by_lane: BTreeMap::new(),
            next_unsent_id: 1,
            next_toast_id: 1,
            pending_actions: HashMap::new(),
            pending_save_syncs: BTreeMap::new(),
            pending_ai_revise_syncs: BTreeMap::new(),
            active_uploads: Vec::new(),
        };
        app.hydrate_initial_views_from_session();
        app
    }

    /// Desktop startup (#378): the saved paired hub, connected live (keys from the OS keychain);
    /// the in-memory demo only while nothing is paired.
    pub fn startup() -> Self {
        let store = crate::profile_store::PairedProfileStore::default_dir()
            .map(crate::profile_store::PairedProfileStore::new);
        Self::startup_with(store, DeviceKeyStore::open_native())
    }

    /// [`Self::startup`] with an explicit profile dir and keychain backend (tests inject a
    /// `TempDir` profile store and an in-memory mock keychain, or a simulated `KeystoreError`).
    pub fn startup_with(
        store: Option<crate::profile_store::PairedProfileStore>,
        live_keys: Result<DeviceKeyStore, KeystoreError>,
    ) -> Self {
        let mut app = Self::new_connected_demo_inner(None);
        app.runtime = LiveRuntime::new().map(std::sync::Arc::new);
        match live_keys {
            Ok(keys) => {
                app.live_keys = Some(keys);
                app.live_keys_error = None;
            }
            Err(err) => {
                app.live_keys = None;
                app.live_keys_error = Some(err.to_string());
            }
        }
        let saved = store.as_ref().and_then(|s| s.load());
        app.profile_store = store;
        // A saved hub that can't be used falls back cleanly to demo/unpaired mode, remembers
        // `stale_saved_hub_id` so unpair can clear both paired-hub.json and any leftover key,
        // and explains why (never leaving a deadlock).
        if let Some(profile) = saved {
            let saved_hub_id = profile.hub_id.clone();
            if let Err(e) = app.go_live(profile) {
                app.is_demo_mode = true;
                app.reconnector = None;
                app.stale_saved_hub_id = Some(saved_hub_id);
                app.notice = Some(format!("已保存的主无法使用：{e}"));
            }
        }
        app
    }

    /// Switches to the live link for `profile`: a session over a socketless transport whose
    /// reconnector dials at once (offline at startup just means redialling with backoff).
    fn go_live(&mut self, profile: crate::connection::HubProfile) -> Result<(), String> {
        let rt = self.runtime.clone().ok_or("后台网络运行时没起来")?;
        let keys = self
            .live_keys
            .clone()
            .ok_or_else(|| match &self.live_keys_error {
                Some(err) => format!("系统钥匙串不可用（{err}）"),
                None => "系统钥匙串不可用".to_owned(),
            })?;
        let kp = keys
            .load(&profile.hub_id)
            .map_err(|e| format!("钥匙串里没有这台主的设备私钥（{e}），请重新配对"))?;
        let device = profile
            .device_id
            .clone()
            .ok_or("配对档案缺设备号，请重新配对")?;
        if !matches!(
            profile.endpoint,
            crate::connection::HubEndpoint::Relay { .. }
        ) {
            return Err("配对档案没有中继地址和主公钥，请重新配对".to_owned());
        }
        let cache = self
            .profile_store
            .as_ref()
            .map(|s| HubCacheStore::new(s.cache_dir()));
        let mut session = ClientSession::new(
            profile.clone(),
            default_desktop_version(),
            DesktopTransport::Offline,
            cache.clone(),
        );
        session.set_challenge_signer(Box::new(move |ch, h| {
            kp.sign_challenge(device.clone(), h, ch)
                .map_err(|e| e.to_string())
        }));
        let mut rec = crate::hub_link::Reconnector::new(
            rt.handle(),
            profile.endpoint,
            profile.hub_id,
            crate::transport::TransportTimeouts::default(),
        );
        rec.dial_now();
        self.cache_store = cache;
        self.key_store = keys;
        self.stale_saved_hub_id = None;
        self.hub_endpoints.clear();
        self.attach_live(session, rec);
        Ok(())
    }

    /// `true` while a live pairing is in flight.
    pub fn is_pairing(&self) -> bool {
        self.pairing.is_some()
    }

    /// `true` when there is a stale saved hub / orphaned keychain entry that `unpair_current_hub`
    /// can clear even if the demo session itself is already unpaired.
    pub fn has_pending_unpair_cleanup(&self) -> bool {
        self.stale_saved_hub_id.is_some()
    }

    /// A finished live pairing: save the profile, go live on it.
    fn take_pairing_result(&mut self) -> bool {
        let Some(result) = self.pairing.as_ref().and_then(|t| t.try_take()) else {
            return false;
        };
        self.pairing = None;
        let target_hub = self.pairing_target_hub_id.take();
        match result {
            Ok(paired) => {
                self.pairing_link_input.zeroize();
                let hub_id = paired.profile.hub_id.clone();
                let saved = self.profile_store.as_ref().map(|s| s.save(&paired.profile));
                let device = paired.device_id.clone();
                match self.go_live(paired.profile) {
                    Ok(()) => {
                        self.notice = Some(match saved {
                            Some(Err(e)) => format!(
                                "配对成功（设备 {device}），但没能保存配对档案（{e}），下次启动要重新配对"
                            ),
                            _ => format!("配对成功（设备 {device}，私钥已存入系统钥匙串）"),
                        });
                    }
                    Err(e) => {
                        self.stale_saved_hub_id = Some(hub_id);
                        self.notice = Some(format!("配对成功但连接失败：{e}"));
                    }
                }
            }
            Err(e) => {
                if matches!(e, PairingError::Keystore(KeystoreError::KeyAlreadyExists)) {
                    self.stale_saved_hub_id = target_hub;
                }
                self.notice = Some(e.to_string());
            }
        }
        true
    }

    /// Registers a fictitious target hub endpoint URL for pairing / hub-switch flows.
    pub fn register_demo_hub_endpoint(&mut self, url: impl Into<String>, hub: FakeHub) {
        self.hub_endpoints.insert(url.into(), hub);
    }

    fn hydrate_initial_views_from_session(&mut self) {
        let _ = self.session.take_bootstrapped();
        let main_lane = self
            .session
            .store
            .main_thread()
            .map(|t| t.id.clone())
            .unwrap_or_else(|| LaneId::from("console:main"));
        if self.session.connection.state().is_connected() {
            let _ = self.session.load_thread(main_lane.clone());
        }
        self.active_lane = main_lane;

        self.open_threads.clear();
        let first_project = self
            .session
            .store
            .projects_sorted()
            .first()
            .map(|p| p.id.clone());
        if let Some(pid) = &first_project {
            if self.session.connection.state().is_connected() {
                let _ = self.session.load_project_status(pid.clone());
            }
            let initial_lanes: Vec<LaneId> = self
                .session
                .store
                .threads_for_project(pid)
                .into_iter()
                .take(2)
                .map(|t| t.id.clone())
                .collect();
            for lid in initial_lanes {
                if self.session.connection.state().is_connected() {
                    let _ = self.session.load_thread(lid.clone());
                    let _ = self.session.load_diff(lid.clone());
                    let _ = self.session.load_progress(lid.clone());
                }
                self.open_threads.push(lid);
            }
        }

        self.selected_waiting_id = self
            .session
            .store
            .waiting_sorted()
            .first()
            .map(|w| w.id.clone());
        self.outbox_drafts = self
            .session
            .store
            .outbox
            .iter()
            .map(|(id, o)| {
                (
                    id.clone(),
                    OutboxDraftBuffer {
                        base_version: o.draft_version,
                        base_text: o.text.clone(),
                        text: o.text.clone(),
                    },
                )
            })
            .collect();
        self.viewed_approvals = self
            .session
            .store
            .approvals
            .iter()
            .map(|(id, a)| {
                (
                    id.clone(),
                    ViewedApprovalSnapshot {
                        version: a.draft_version,
                        detail: a.detail.clone(),
                    },
                )
            })
            .collect();
        self.stale_approval_banners.clear();
        let restored_draft = self
            .session
            .store
            .draft_for_lane(&self.active_lane)
            .to_owned();
        self.composer = ComposerState::default();
        self.composer.set_draft(restored_draft);
    }

    /// Hydrates the active thread timeline and initial project views once a live `Bootstrap` lands
    /// (live startup initially attaches `DesktopTransport::Offline` before the first dial succeeds).
    fn hydrate_views_after_bootstrap(&mut self) {
        if !self.session.connection.state().is_connected() {
            return;
        }
        let main_lane = self
            .session
            .store
            .main_thread()
            .map(|t| t.id.clone())
            .unwrap_or_else(|| LaneId::from("console:main"));
        if self.active_lane.0.is_empty() {
            self.active_lane = main_lane.clone();
        }
        let _ = self.session.load_thread(self.active_lane.clone());
        if self.active_lane != main_lane {
            let _ = self.session.load_thread(main_lane);
        }
        if self.open_threads.is_empty()
            && let Some(pid) = self
                .session
                .store
                .projects_sorted()
                .first()
                .map(|p| p.id.clone())
        {
            let _ = self.session.load_project_status(pid.clone());
            let initial_lanes: Vec<LaneId> = self
                .session
                .store
                .threads_for_project(&pid)
                .into_iter()
                .take(2)
                .map(|t| t.id.clone())
                .collect();
            for lid in initial_lanes {
                let _ = self.session.load_thread(lid.clone());
                let _ = self.session.load_diff(lid.clone());
                let _ = self.session.load_progress(lid.clone());
                self.open_threads.push(lid);
            }
        }
        if self.selected_waiting_id.is_none() {
            self.selected_waiting_id = self
                .session
                .store
                .waiting_sorted()
                .first()
                .map(|w| w.id.clone());
        }
    }

    /// Returns standalone failed unsent messages preserved for `lane` (Round 4 #3).
    pub fn failed_unsent_for_lane(&self, lane: &LaneId) -> &[FailedUnsentMessage] {
        self.failed_unsent_by_lane
            .get(lane)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Retries a standalone failed unsent message in `lane` without touching the active composer.
    pub fn retry_failed_unsent(&mut self, lane: &LaneId, entry_id: u64) -> bool {
        if self.is_unpaired() {
            self.notice = Some("本机已解除配对，请重新配对后再发送".to_owned());
            return false;
        }
        if !self.session.store.can_send_to_lane(lane) {
            self.notice = Some("席位受阻，当前线程只读".to_owned());
            return false;
        }
        let Some(list) = self.failed_unsent_by_lane.get_mut(lane) else {
            return false;
        };
        let Some(pos) = list.iter().position(|e| e.id == entry_id) else {
            return false;
        };
        let entry = list.remove(pos);
        if list.is_empty() {
            self.failed_unsent_by_lane.remove(lane);
        }
        self.submit_payload_to_lane(entry.lane, entry.text, entry.attachments, false)
    }

    /// Discards a standalone failed unsent message in `lane`.
    pub fn discard_failed_unsent(&mut self, lane: &LaneId, entry_id: u64) -> bool {
        let Some(list) = self.failed_unsent_by_lane.get_mut(lane) else {
            return false;
        };
        let before = list.len();
        list.retain(|e| e.id != entry_id);
        let removed = list.len() != before;
        if list.is_empty() {
            self.failed_unsent_by_lane.remove(lane);
        }
        if removed {
            self.notice = Some("已放弃未发出的消息".to_owned());
        }
        removed
    }

    /// Returns `true` while any attachment spooling/chunked upload is in progress.
    pub fn has_active_uploads(&self) -> bool {
        !self.active_uploads.is_empty()
    }

    /// Returns a wakeup handle for the earliest spooling upload so UI async tasks can await it.
    pub fn active_upload_wakeup(&self) -> Option<UploadWakeup> {
        self.active_uploads.iter().find_map(|u| match &u.stage {
            UploadStage::Spooling { wakeup, .. } => Some(wakeup.clone()),
            UploadStage::Streaming { .. } => None,
        })
    }

    /// Switches to a live hub: `session` runs over a [`crate::hub_link::RelayHubTransport`] and
    /// `reconnector` keeps it connected. The demo hub and its controls are left behind.
    pub fn attach_live(
        &mut self,
        session: ClientSession<DesktopTransport>,
        reconnector: crate::hub_link::Reconnector,
    ) {
        self.save_active_draft();
        self.session.persist_cache();
        self.session = session;
        self.reconnector = Some(reconnector);
        self.is_demo_mode = false;
        self.show_demo_controls = false;
        self.reset_per_hub_ui_state();
        self.hydrate_initial_views_from_session();
    }

    /// Polls any pending asynchronous transport frames, background G3 attachment uploads, and
    /// write outcomes.
    ///
    /// Caps upload chunks sent per call to [`MAX_UPLOAD_CHUNKS_PER_POLL`] so large attachments
    /// never monopolize a single UI tick.
    ///
    /// Returns `true` if any frame, upload step, or write outcome was processed.
    pub fn poll_events(&mut self) -> bool {
        let mut chunk_budget = MAX_UPLOAD_CHUNKS_PER_POLL;
        let paired = self.take_pairing_result();
        let mut progressed = self.advance_uploads(&mut chunk_budget) || paired;
        let frames = match &mut self.reconnector {
            // Live: a transport error is a drop (writes back to Pending, backoff, redial), not lost.
            Some(r) => match r.pump(&mut self.session) {
                crate::hub_link::Pumped::Frames(n) => n,
                crate::hub_link::Pumped::Dropped(_) => 1,
                crate::hub_link::Pumped::Redialling | crate::hub_link::Pumped::Terminal => 0,
            },
            None => self.session.drive_to_idle().unwrap_or(0),
        };
        if frames > 0 {
            progressed = true;
        }
        if self.reconnector.is_some() && self.session.take_bootstrapped() {
            self.hydrate_views_after_bootstrap();
            progressed = true;
        }
        if self.advance_uploads(&mut chunk_budget) {
            progressed = true;
        }
        let outcomes = self.session.take_write_outcomes();
        let had_outcomes = !outcomes.is_empty();
        for outcome in outcomes {
            self.handle_write_outcome(outcome);
        }
        if self.resolve_pending_save_syncs() {
            progressed = true;
        }
        if self.resolve_pending_ai_revise_syncs() {
            progressed = true;
        }
        // Populate initial snapshots for brand-new outbox/approval entities without overwriting
        // already-viewed versions (so external Durable updates surface as stale conflicts!).
        for (id, ob) in &self.session.store.outbox {
            self.outbox_drafts
                .entry(id.clone())
                .or_insert_with(|| OutboxDraftBuffer {
                    base_version: ob.draft_version,
                    base_text: ob.text.clone(),
                    text: ob.text.clone(),
                });
        }
        for (id, appr) in &self.session.store.approvals {
            self.viewed_approvals
                .entry(id.clone())
                .or_insert_with(|| ViewedApprovalSnapshot {
                    version: appr.draft_version,
                    detail: appr.detail.clone(),
                });
            let is_stale = appr.status == ApprovalStatus::Pending
                && self
                    .viewed_approvals
                    .get(id)
                    .is_some_and(|v| v.version != appr.draft_version);
            if is_stale {
                // Pin the banner version & detail when stale first surfaces so a subsequent
                // Durable v3 cannot silently change what "我已看过最新版" confirms (Round 3 #8).
                self.stale_approval_banners
                    .entry(id.clone())
                    .or_insert_with(|| ViewedApprovalSnapshot {
                        version: appr.draft_version,
                        detail: appr.detail.clone(),
                    });
            } else {
                self.stale_approval_banners.remove(id);
            }
        }
        if progressed || had_outcomes {
            self.ensure_waiting_selection();
        }
        progressed || had_outcomes
    }

    /// Opens the global `今日` decision & cross-project overview board (no bottom chat composer).
    pub fn open_today(&mut self) {
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::Today;
    }

    /// Switches to the global `主对话` lane (`console:main`).
    pub fn open_main_chat(&mut self) {
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::MainChat;
        let main_lane = self
            .session
            .store
            .main_thread()
            .map(|t| t.id.clone())
            .unwrap_or_else(|| LaneId::from("console:main"));
        self.switch_active_lane(main_lane);
    }

    // ---------------------------------------------------------------- Right-hand `活页` (Inspector)

    /// Opens an outbox draft in the right-hand `活页` inspector, initializing its draft buffer and
    /// linked `viewed_approvals` snapshot if not yet tracked.
    pub fn open_outbox_inspector(&mut self, id: OutboxId) {
        if let Some(ob) = self.session.store.outbox.get(&id).cloned() {
            self.outbox_drafts
                .entry(id.clone())
                .or_insert_with(|| OutboxDraftBuffer {
                    base_version: ob.draft_version,
                    base_text: ob.text.clone(),
                    text: ob.text.clone(),
                });
            if let Some(aid) = ob.approval_id
                && let Some(appr) = self.session.store.approvals.get(&aid)
            {
                self.viewed_approvals
                    .entry(aid)
                    .or_insert_with(|| ViewedApprovalSnapshot {
                        version: appr.draft_version,
                        detail: appr.detail.clone(),
                    });
            }
        }
        self.inspector = Some(InspectorState::Outbox(id));
    }

    /// Opens an approval card in the right-hand `活页` inspector, recording its `viewed_approvals`
    /// snapshot (and linked outbox buffer when present).
    pub fn open_approval_inspector(&mut self, id: ApprovalId) {
        if let Some(appr) = self.session.store.approvals.get(&id).cloned() {
            self.viewed_approvals
                .entry(id.clone())
                .or_insert_with(|| ViewedApprovalSnapshot {
                    version: appr.draft_version,
                    detail: appr.detail.clone(),
                });
            if let Some(ob_id) = appr.outbox_id
                && let Some(ob) = self.session.store.outbox.get(&ob_id)
            {
                self.outbox_drafts
                    .entry(ob_id)
                    .or_insert_with(|| OutboxDraftBuffer {
                        base_version: ob.draft_version,
                        base_text: ob.text.clone(),
                        text: ob.text.clone(),
                    });
            }
        }
        self.inspector = Some(InspectorState::Approval(id));
    }

    /// Safely reads a local standalone `.html`/`.htm` artifact (regular file, ≤ 2 MiB, no traversal,
    /// no symlink target outside `.html`/`.htm`, no JS bridge injection) into the right-hand `活页`
    /// inspector for `nsh_core::element::host::web_view_html` rendering (D26).
    pub fn open_html_artifact_inspector(&mut self, path: String) {
        let tab = match read_local_html_preview(&path) {
            Ok(html) => ThreadArtifactTab::HtmlPreview {
                path,
                html: Some(html),
                error: None,
            },
            Err(err) => {
                self.push_toast(err.clone(), ToastTone::Danger);
                ThreadArtifactTab::HtmlPreview {
                    path,
                    html: None,
                    error: Some(err),
                }
            }
        };
        self.inspector = Some(InspectorState::ThreadArtifact(tab));
    }

    /// Opens the Diff tab inside the right-hand `活页` inspector (optionally focusing `file`).
    pub fn open_diff_inspector(&mut self, file: Option<String>) {
        self.open_diff_for_file(file);
        self.inspector = Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Diff));
    }

    /// Opens the Progress tab inside the right-hand `活页` inspector.
    pub fn open_progress_inspector(&mut self) {
        self.show_progress = true;
        let _ = self.session.load_progress(self.active_lane.clone());
        self.inspector = Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Progress));
    }

    /// Closes the right-hand `活页` inspector.
    pub fn close_inspector(&mut self) {
        match self.inspector.take() {
            Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Diff)) => {
                self.show_diff = false;
            }
            Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Progress)) => {
                self.show_progress = false;
            }
            _ => {}
        }
    }

    /// Sets the right-hand `活页` inspector width preset (`Half` or `TwoThirds`).
    pub fn set_inspector_width(&mut self, width: InspectorWidth) {
        self.inspector_width = width;
    }

    // ---------------------------------------------------------------- High-concurrency UI & ⌘K

    /// Toggles dark / light graphite theme (in-memory only).
    pub fn toggle_theme(&mut self) {
        self.theme_dark = !self.theme_dark;
    }

    /// Updates the left sidebar filter query (matches project name, group name, or thread title).
    pub fn set_sidebar_filter(&mut self, filter: impl Into<String>) {
        self.sidebar_filter = filter.into();
    }

    /// Toggles the left sidebar「仅看活跃」filter.
    pub fn toggle_sidebar_active_only(&mut self) {
        self.sidebar_active_only = !self.sidebar_active_only;
    }

    /// Collapses or expands a project group header in the left sidebar.
    pub fn toggle_group_collapsed(&mut self, group: impl Into<String>) {
        let group = group.into();
        if !self.collapsed_groups.remove(&group) {
            self.collapsed_groups.insert(group);
        }
    }

    /// Independently toggles thread-tree expansion for a project in the left sidebar.
    pub fn toggle_project_expanded(&mut self, project_id: ProjectId) {
        if !self.expanded_projects.remove(&project_id) {
            self.expanded_projects.insert(project_id);
        }
    }

    /// Toggles showing all threads (> 4 fold threshold) under `project_id`.
    pub fn toggle_show_all_threads(&mut self, project_id: ProjectId) {
        if !self.show_all_threads.remove(&project_id) {
            self.show_all_threads.insert(project_id);
        }
    }

    /// Toggles the sidebar running/pending-review quick-jump popover.
    pub fn toggle_running_popover(&mut self) {
        self.running_popover_open = !self.running_popover_open;
    }

    /// Switches the active tab on the `今日` cross-project overview board.
    pub fn set_today_board_tab(&mut self, tab: TodayBoardTab) {
        self.today_board_tab = tab;
    }

    /// Opens the `⌘K` global command palette.
    pub fn open_command_palette(&mut self) {
        self.command_palette_open = true;
    }

    /// Closes the `⌘K` global command palette and clears its search query.
    pub fn close_command_palette(&mut self) {
        self.command_palette_open = false;
        self.command_palette_query.clear();
    }

    /// Toggles the `⌘K` global command palette.
    pub fn toggle_command_palette(&mut self) {
        if self.command_palette_open {
            self.close_command_palette();
        } else {
            self.open_command_palette();
        }
    }

    /// Updates the `⌘K` global command palette search query.
    pub fn set_command_palette_query(&mut self, query: impl Into<String>) {
        self.command_palette_query = query.into();
    }

    /// Navigates to a selected `⌘K` command palette target and closes the palette.
    pub fn select_palette_item(&mut self, target: PaletteTarget) {
        self.close_command_palette();
        match target {
            PaletteTarget::Today => self.open_today(),
            PaletteTarget::MainChat => self.open_main_chat(),
            PaletteTarget::Seat => self.open_seat(),
            PaletteTarget::Project(project_id) => {
                self.open_project(project_id, ProjectTab::Threads);
            }
            PaletteTarget::Thread(lane) => self.select_thread(lane),
            PaletteTarget::WaitingItem(waiting_id) => self.select_waiting_item(waiting_id),
        }
    }

    /// Replaces the single-slot toast notice in place (also mirrors into `self.notice`).
    pub fn push_toast(&mut self, text: impl Into<String>, tone: ToastTone) -> u64 {
        let id = self.next_toast_id;
        self.next_toast_id = self.next_toast_id.saturating_add(1);
        let text = text.into();
        self.notice = Some(text.clone());
        self.toast = Some(ToastNotice { id, text, tone });
        id
    }

    /// Dismisses the active toast notice.
    pub fn dismiss_toast(&mut self) {
        self.toast = None;
    }

    /// Projects grouped by `project.group` (empty/blank grouped under `"未分组"`, placed last),
    /// filtered by `sidebar_filter` (case-insensitive match on project name, group name, or any
    /// thread title in the project) and `sidebar_active_only` (running/review threads, pending
    /// outbox, waiting items, or active patrol).
    pub fn grouped_projects(&self) -> Vec<(String, Vec<&ProjectView>)> {
        let query = self.sidebar_filter.trim().to_lowercase();
        let mut named: BTreeMap<String, Vec<&ProjectView>> = BTreeMap::new();
        let mut ungrouped: Vec<&ProjectView> = Vec::new();

        for project in self.session.store.projects_sorted() {
            if self.sidebar_active_only && !self.project_is_active(project) {
                continue;
            }
            let group_label = normalized_group_label(project.group.as_deref());
            if !query.is_empty() && !self.project_matches_filter(project, group_label, &query) {
                continue;
            }
            if group_label == UNGROUPED_PROJECT_LABEL {
                ungrouped.push(project);
            } else {
                named
                    .entry(group_label.to_owned())
                    .or_default()
                    .push(project);
            }
        }

        let mut result: Vec<(String, Vec<&ProjectView>)> = named.into_iter().collect();
        if !ungrouped.is_empty() {
            result.push((UNGROUPED_PROJECT_LABEL.to_owned(), ungrouped));
        }
        result
    }

    /// Projects displayed on the `今日` cross-project overview board, filtered and ordered by
    /// `self.today_board_tab`.
    pub fn today_board_projects(&self) -> Vec<&ProjectView> {
        let mut list: Vec<&ProjectView> = match self.today_board_tab {
            TodayBoardTab::Attention => self
                .session
                .store
                .projects_sorted()
                .into_iter()
                .filter(|p| self.project_needs_attention(p))
                .collect(),
            TodayBoardTab::All | TodayBoardTab::Grouped => self.session.store.projects_sorted(),
        };

        match self.today_board_tab {
            TodayBoardTab::Attention | TodayBoardTab::All => {
                list.sort_by(|a, b| {
                    self.project_attention_sort_key(b)
                        .cmp(&self.project_attention_sort_key(a))
                        .then_with(|| a.name.cmp(&b.name))
                        .then_with(|| a.id.cmp(&b.id))
                });
            }
            TodayBoardTab::Grouped => {
                list.sort_by(|a, b| {
                    let ga = normalized_group_label(a.group.as_deref());
                    let gb = normalized_group_label(b.group.as_deref());
                    let a_ungrouped = ga == UNGROUPED_PROJECT_LABEL;
                    let b_ungrouped = gb == UNGROUPED_PROJECT_LABEL;
                    a_ungrouped
                        .cmp(&b_ungrouped)
                        .then_with(|| ga.cmp(gb))
                        .then_with(|| {
                            self.project_attention_sort_key(b)
                                .cmp(&self.project_attention_sort_key(a))
                        })
                        .then_with(|| a.name.cmp(&b.name))
                        .then_with(|| a.id.cmp(&b.id))
                });
            }
        }
        list
    }

    /// All threads across the workspace that currently have an active run (`current_run.is_some()`
    /// or `status == ThreadStatus::Running`) or a pending review (`ReviewView`), ordered with
    /// running threads first then most recently active.
    pub fn running_and_review_threads(&self) -> Vec<&ThreadView> {
        let mut threads: Vec<&ThreadView> = self
            .session
            .store
            .threads
            .values()
            .filter(|t| self.thread_is_running(t) || self.thread_has_pending_review(&t.id))
            .collect();
        threads.sort_by(|a, b| {
            self.thread_is_running(b)
                .cmp(&self.thread_is_running(a))
                .then_with(|| {
                    let ta = a.last_item_at.unwrap_or(a.created_at);
                    let tb = b.last_item_at.unwrap_or(b.created_at);
                    tb.cmp(&ta)
                })
                .then_with(|| a.id.cmp(&b.id))
        });
        threads
    }

    /// Search results for the `⌘K` global command palette covering fixed routes (`今日`, `主对话`,
    /// `席位与连接`), all projects, all threads, and all waiting items (`WaitingView`).
    pub fn command_palette_results(&self) -> Vec<PaletteItem> {
        let tokens: Vec<String> = self
            .command_palette_query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let matches = |haystack: &str| -> bool {
            if tokens.is_empty() {
                return true;
            }
            let lower = haystack.to_lowercase();
            tokens.iter().all(|tok| lower.contains(tok))
        };

        let mut out = Vec::new();

        // 1. Fixed global entries.
        let fixed = [
            (
                "route:today",
                "今日",
                format!("待定夺 {} 项 · 跨项目总览", self.waiting_count()),
                PaletteTarget::Today,
                "今日 today 总览 待定夺",
            ),
            (
                "route:main_chat",
                "主对话",
                format_seat_badge(self.session.store.seat.as_ref()),
                PaletteTarget::MainChat,
                "主对话 main chat console:main 对话",
            ),
            (
                "route:seat",
                "席位与连接",
                format!(
                    "{} · {}",
                    format_seat_badge(self.session.store.seat.as_ref()),
                    self.connection_status_label()
                ),
                PaletteTarget::Seat,
                "席位与连接 席位 节点 连接 配对 seat pairing",
            ),
        ];
        for (id, title, subtitle, target, extra) in fixed {
            let haystack = format!("{title} {subtitle} {extra}");
            if matches(&haystack) {
                out.push(PaletteItem {
                    id: id.to_owned(),
                    title: title.to_owned(),
                    subtitle,
                    category: "入口",
                    target,
                });
            }
        }

        // 2. All projects.
        for proj in self.session.store.projects_sorted() {
            let group_label = normalized_group_label(proj.group.as_deref());
            let subtitle = match &proj.patrol.summary {
                Some(sum) if !sum.is_empty() => format!("{group_label} · {sum}"),
                _ => group_label.to_owned(),
            };
            let haystack = format!("{} {} {} {}", proj.name, group_label, proj.id.0, subtitle);
            if matches(&haystack) {
                out.push(PaletteItem {
                    id: format!("project:{}", proj.id.0),
                    title: proj.name.clone(),
                    subtitle,
                    category: "项目",
                    target: PaletteTarget::Project(proj.id.clone()),
                });
            }
        }

        // 3. All threads.
        let mut threads: Vec<&ThreadView> = self.session.store.threads.values().collect();
        threads.sort_by(|a, b| {
            (a.status == ThreadStatus::Archived)
                .cmp(&(b.status == ThreadStatus::Archived))
                .then_with(|| b.pinned.cmp(&a.pinned))
                .then_with(|| {
                    let ta = a.last_item_at.unwrap_or(a.created_at);
                    let tb = b.last_item_at.unwrap_or(b.created_at);
                    tb.cmp(&ta)
                })
                .then_with(|| a.id.cmp(&b.id))
        });
        for thread in threads {
            let title = thread.title.clone().unwrap_or_else(|| thread.id.0.clone());
            let proj_name = thread
                .project_id
                .as_ref()
                .and_then(|pid| self.session.store.projects.get(pid))
                .map(|p| p.name.as_str())
                .unwrap_or("全局");
            let subtitle = format!("{} · {}", proj_name, format_thread_status(thread.status));
            let haystack = format!("{title} {subtitle} {}", thread.id.0);
            if matches(&haystack) {
                out.push(PaletteItem {
                    id: format!("thread:{}", thread.id.0),
                    title,
                    subtitle,
                    category: "线程",
                    target: PaletteTarget::Thread(thread.id.clone()),
                });
            }
        }

        // 4. All waiting items (`WaitingView`).
        for waiting in self.session.store.waiting_sorted() {
            let kind_label = format_waiting_kind(waiting.kind);
            let proj_label = waiting
                .project_id
                .as_ref()
                .and_then(|pid| self.session.store.projects.get(pid))
                .map(|p| p.name.as_str());
            let subtitle = match proj_label {
                Some(name) => format!("{kind_label} · {name}"),
                None => kind_label.to_owned(),
            };
            let haystack = format!("{} {subtitle} {}", waiting.title, waiting.id);
            if matches(&haystack) {
                out.push(PaletteItem {
                    id: format!("waiting:{}", waiting.id),
                    title: waiting.title.clone(),
                    subtitle,
                    category: "待定夺",
                    target: PaletteTarget::WaitingItem(waiting.id.clone()),
                });
            }
        }

        out
    }

    fn thread_is_running(&self, thread: &ThreadView) -> bool {
        thread.current_run.is_some() || thread.status == ThreadStatus::Running
    }

    fn thread_has_pending_review(&self, lane: &LaneId) -> bool {
        let has_review =
            self.session.store.reviews.values().any(|r| {
                if &r.lane != lane {
                    return false;
                }
                if matches!(
                    r.status,
                    ReviewStatus::Pending | ReviewStatus::Running | ReviewStatus::Paused
                ) {
                    return true;
                }
                if let Some(aid) = &r.approval_id
                    && self
                        .session
                        .store
                        .approvals
                        .get(aid)
                        .is_some_and(|a| a.status == ApprovalStatus::Pending)
                {
                    return true;
                }
                self.session.store.approvals.values().any(|a| {
                    a.status == ApprovalStatus::Pending && a.review_id.as_ref() == Some(&r.id)
                })
            });
        if has_review {
            return true;
        }
        self.session.store.approvals.values().any(|a| {
            &a.origin_lane == lane
                && a.kind == ApprovalKind::Review
                && a.status == ApprovalStatus::Pending
        })
    }

    fn project_has_pending_outbox(&self, project: &ProjectView) -> bool {
        project.outbox_pending > 0
            || self
                .session
                .store
                .outbox_for_project(&project.id)
                .into_iter()
                .any(|o| {
                    matches!(
                        o.status,
                        OutboxStatus::QueuedUnsent
                            | OutboxStatus::Approved
                            | OutboxStatus::AwaitingAuth
                            | OutboxStatus::Failed
                            | OutboxStatus::Unknown
                    )
                })
    }

    fn project_running_or_review_count(&self, project_id: &ProjectId) -> usize {
        self.session
            .store
            .threads_for_project(project_id)
            .into_iter()
            .filter(|t| self.thread_is_running(t) || self.thread_has_pending_review(&t.id))
            .count()
    }

    fn project_is_active(&self, project: &ProjectView) -> bool {
        self.project_running_or_review_count(&project.id) > 0
            || self.project_has_pending_outbox(project)
            || !self
                .session
                .store
                .waiting_for_project(&project.id)
                .is_empty()
            || project.patrol.status == PatrolStatus::Running
    }

    fn project_needs_attention(&self, project: &ProjectView) -> bool {
        self.project_is_active(project)
            || project.patrol.status == PatrolStatus::Failed
            || project.config.error.is_some()
            || project
                .patrol
                .summary
                .as_deref()
                .is_some_and(summary_has_blocker_hint)
    }

    fn project_attention_sort_key(&self, project: &ProjectView) -> (u8, usize, u32, usize, u8) {
        let has_error = u8::from(
            project.patrol.status == PatrolStatus::Failed || project.config.error.is_some(),
        );
        let waiting_cnt = self.session.store.waiting_for_project(&project.id).len();
        let active_threads = self.project_running_or_review_count(&project.id);
        let blocker_hint = u8::from(
            project
                .patrol
                .summary
                .as_deref()
                .is_some_and(summary_has_blocker_hint),
        );
        (
            has_error,
            waiting_cnt,
            project.outbox_pending,
            active_threads,
            blocker_hint,
        )
    }

    fn project_matches_filter(
        &self,
        project: &ProjectView,
        group_label: &str,
        query_lower: &str,
    ) -> bool {
        if project.name.to_lowercase().contains(query_lower)
            || group_label.to_lowercase().contains(query_lower)
        {
            return true;
        }
        self.session
            .store
            .threads_for_project(&project.id)
            .into_iter()
            .any(|t| {
                t.title
                    .as_deref()
                    .is_some_and(|title| title.to_lowercase().contains(query_lower))
            })
    }

    /// Opens a project at a specific tab, preloading status or thread items as needed.
    pub fn open_project(&mut self, project_id: ProjectId, tab: ProjectTab) {
        if !self.session.store.projects.contains_key(&project_id) {
            return;
        }
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::Project {
            project_id: project_id.clone(),
            tab,
        };
        match tab {
            ProjectTab::Threads => {
                let belongs = self
                    .session
                    .store
                    .threads
                    .get(&self.active_lane)
                    .is_some_and(|t| t.project_id.as_ref() == Some(&project_id));
                if !belongs
                    && let Some(first) = self
                        .session
                        .store
                        .threads_for_project(&project_id)
                        .first()
                        .map(|t| t.id.clone())
                {
                    self.switch_active_lane(first);
                } else {
                    let _ = self.session.load_thread(self.active_lane.clone());
                }
            }
            ProjectTab::Status => {
                let _ = self.session.load_project_status(project_id);
            }
            ProjectTab::Outbox | ProjectTab::Actions => {}
        }
    }

    /// Changes the active tab within the current project.
    pub fn select_project_tab(&mut self, tab: ProjectTab) {
        if let DesktopRoute::Project { project_id, .. } = self.route.clone() {
            self.open_project(project_id, tab);
        }
    }

    /// Selects a thread directly, syncing route and loading timeline/diff/progress.
    pub fn select_thread(&mut self, lane: LaneId) {
        let Some(thread) = self.session.store.threads.get(&lane).cloned() else {
            return;
        };
        self.save_active_draft();
        self.confirming_action = None;
        if let Some(pid) = thread.project_id {
            self.route = DesktopRoute::Project {
                project_id: pid,
                tab: ProjectTab::Threads,
            };
        } else {
            self.route = DesktopRoute::MainChat;
        }
        self.switch_active_lane(lane);
    }

    /// Opens the global `等你 N` route.
    pub fn open_waiting(&mut self) {
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::Waiting;
    }

    /// Opens the global seat status route.
    pub fn open_seat(&mut self) {
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::Seat;
    }

    /// Opens the Pairing, Keystore & Devices route.
    pub fn open_pairing(&mut self) {
        self.save_active_draft();
        self.confirming_action = None;
        self.route = DesktopRoute::Pairing;
    }

    /// Updates the pasted pairing link input buffer.
    pub fn set_pairing_link_input(&mut self, value: String) {
        self.pairing_link_input.zeroize();
        self.pairing_link_input = Zeroizing::new(value);
    }

    /// Updates the device name input buffer for pairing.
    pub fn set_pairing_device_name(&mut self, value: String) {
        self.pairing_device_name = value;
    }

    /// Parses `pairing_link_input`, opens a dedicated pairing transport to the invite's own
    /// endpoint (never reusing the active session's transport), executes pairing, and on success
    /// rebuilds `ClientSession` and clears all per-hub state strictly isolated to the new `hub_id` (G5).
    pub fn submit_pairing_link(&mut self) -> bool {
        let invite = match parse_invite_link(&self.pairing_link_input) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.notice = Some(err.to_string());
                return false;
            }
        };
        let target_url = invite.endpoint.url().to_owned();
        // A real link (not one of the demo's in-memory hubs): pair over the live link off the UI
        // thread; `poll_events` picks up the result, saves the profile and connects.
        if !self.hub_endpoints.contains_key(&target_url) {
            if let (Some(rt), Some(keys)) = (self.runtime.clone(), self.live_keys.clone()) {
                if self.pairing.is_some() {
                    self.notice = Some("正在配对，请稍候".to_owned());
                    return false;
                }
                let name = if self.pairing_device_name.trim().is_empty() {
                    "桌面设备".to_owned()
                } else {
                    self.pairing_device_name.trim().to_owned()
                };
                self.pairing_target_hub_id = Some(invite.hub_id.clone());
                self.pairing = Some(crate::hub_link::PairingTask::start(
                    &rt.handle(),
                    invite,
                    name,
                    std::env::consts::OS.to_owned(),
                    keys,
                    LIVE_PAIRING_TIMEOUT,
                ));
                self.notice = Some("正在配对…".to_owned());
                return true;
            }
            if self.live_keys_error.is_some() || self.runtime.is_some() {
                if self.live_keys.is_none() {
                    let detail = self
                        .live_keys_error
                        .as_deref()
                        .unwrap_or("未初始化系统钥匙串");
                    self.notice = Some(format!(
                        "系统钥匙串不可用（{detail}），拒绝明文落盘保存设备私钥，无法配对真主"
                    ));
                } else {
                    self.notice = Some("后台网络运行时不可用，无法配对真主".to_owned());
                }
                return false;
            }
        }
        let Some(target_hub) = self.hub_endpoints.get(&target_url).cloned() else {
            self.notice = Some(format!(
                "无法连接配对链接中的目标地址（未注册该演示端点）：{target_url}"
            ));
            return false;
        };

        let name = if self.pairing_device_name.trim().is_empty() {
            "桌面设备".to_owned()
        } else {
            self.pairing_device_name.trim().to_owned()
        };

        let mut pair_transport = FakeHubTransport::new(target_hub);
        match execute_pairing(
            invite,
            name,
            std::env::consts::OS.to_owned(),
            &self.key_store,
            &mut pair_transport,
        ) {
            Ok(paired) => {
                // Persist the old hub's state strictly under its own G5 cache dir before switching.
                self.save_active_draft();
                self.session.persist_cache();

                // Update registered endpoint state (preserving consumed invite & registered device key).
                self.hub_endpoints
                    .insert(target_url, pair_transport.hub.clone());

                // Build a brand-new ClientSession isolated to `paired.profile.hub_id` (fresh Store + WriteQueue).
                let new_hub_id = paired.profile.hub_id.clone();
                let new_device_id = paired.device_id.clone();
                let mut new_session = ClientSession::new(
                    paired.profile,
                    default_desktop_version(),
                    DesktopTransport::from(pair_transport),
                    self.cache_store.clone(),
                );
                if let Ok(kp) = self.key_store.load(&new_hub_id) {
                    let dev_id = new_device_id.clone();
                    new_session.set_challenge_signer(Box::new(move |ch, h| {
                        kp.sign_challenge(dev_id.clone(), h, ch)
                            .map_err(|e| e.to_string())
                    }));
                }
                let _ = new_session.connect_and_bootstrap();

                // Swap session and wipe all per-hub UI buffers so nothing from Hub A leaks to Hub B.
                self.session = new_session;
                self.pairing_link_input.zeroize();
                self.reset_per_hub_ui_state();
                self.hydrate_initial_views_from_session();

                self.notice = Some(if self.key_store.is_mock() {
                    format!(
                        "配对成功（演示模式 · 设备 {}，私钥存于内存模拟存储）",
                        new_device_id
                    )
                } else {
                    format!("配对成功（设备 {}，私钥已存入系统钥匙串）", new_device_id)
                });
                true
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    /// Requests a one-time pairing invite link from the hub (`Command::PairInvite`).
    pub fn generate_pair_invite(&mut self) {
        match self.session.send_command(Command::PairInvite {
            role: DeviceRole::Client,
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::ShowInviteLink);
                self.poll_events();
            }
            Err(err) => {
                self.notice = Some(err.to_string());
            }
        }
    }

    /// Revokes/removes a paired device on the hub (`Command::DeviceRemove`).
    pub fn remove_device(&mut self, device: DeviceId) {
        match self.session.send_command(Command::DeviceRemove { device }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::RemoveDevice);
                self.poll_events();
            }
            Err(err) => {
                self.notice = Some(err.to_string());
            }
        }
    }

    /// Unpairs this desktop client from the current hub: deletes `paired-hub.json`, private key(s)
    /// (including any stale saved hub / orphaned live key), and G5 cache directory, stops live
    /// reconnection, clears in-memory state, and moves connection into terminal `Unpaired`.
    pub fn unpair_current_hub(&mut self) {
        let hub_id = self.session.store.hub_id.clone();
        let stale_hub = self.stale_saved_hub_id.take();
        let had_stale = stale_hub.is_some();
        self.reconnector = None;
        self.pairing = None;
        self.pairing_target_hub_id = None;

        let mut errors: Vec<String> = Vec::new();
        if let Err(err) = unpair_hub(&hub_id, &self.key_store, self.session.cache_store()) {
            errors.push(err.to_string());
        }
        if let Some(stale_id) = stale_hub {
            if let Some(live) = &self.live_keys {
                let cache = self
                    .profile_store
                    .as_ref()
                    .map(|s| HubCacheStore::new(s.cache_dir()));
                if let Err(err) = unpair_hub(&stale_id, live, cache.as_ref()) {
                    errors.push(err.to_string());
                }
            }
        } else if !self.is_demo_mode
            && let Some(live) = &self.live_keys
            && let Err(err) = live.delete(&hub_id)
        {
            errors.push(err.to_string());
        }
        if let Some(store) = &self.profile_store
            && let Err(err) = store.clear()
        {
            errors.push(format!("清除配对档案失败：{err}"));
        }

        self.session.mark_unpaired("已解除本机配对");
        self.reset_per_hub_ui_state();
        if errors.is_empty() {
            self.notice = Some(if !had_stale && self.key_store.is_mock() {
                "已解除配对并清除本机演示密钥与缓存".to_owned()
            } else if had_stale {
                "已解除配对并清除残留配对档案、本机私钥与缓存".to_owned()
            } else {
                "已解除配对并从钥匙串删除本机私钥与缓存".to_owned()
            });
        } else {
            self.notice = Some(errors.join("；"));
        }
    }

    /// Simulates a G5 `WrongHub` refusal from the transport so UI & Headless tests verify that
    /// the client stops immediately and never silently switches hubs.
    pub fn simulate_wrong_hub_refusal(&mut self) {
        let refusal = HandshakeRefusal {
            reason: RefusalReason::WrongHub {
                hub_id: HubId::from("99999999999999999999999999999999"),
            },
            message: format!(
                "目标主标识不匹配（期望 {DEMO_HUB_ID}，对方 99999999999999999999999999999999）；已断开且不会自动切换"
            ),
        };
        let _ = self
            .session
            .connection
            .on_hub_frame(HubFrame::Refused(refusal), |_| unreachable!());
        self.notice = Some("G5 防脑裂触发：主不匹配，已断开连接".to_owned());
    }

    /// Returns whether the current connection is blocked by a G5 refusal.
    pub fn is_connection_refused(&self) -> bool {
        self.session.connection.state().is_refused()
    }

    /// Returns whether this desktop client is in terminal `Unpaired` state (N9).
    pub fn is_unpaired(&self) -> bool {
        self.session.connection.state().is_unpaired()
    }

    /// Human-readable label for the active keystore backend (never claims OS keychain for mock).
    pub fn keystore_label(&self) -> &'static str {
        if self.key_store.is_mock() {
            return "演示模式（内存模拟存储，未写入系统钥匙串）";
        }
        match self.key_store.backend() {
            KeystoreBackend::MacOsKeychain => "macOS 系统钥匙串（keyring-core）",
            KeystoreBackend::WindowsDpapi => "Windows DPAPI 凭据库（keyring-core）",
            KeystoreBackend::LinuxSecretService => "Linux Secret Service（keyring-core）",
            KeystoreBackend::AndroidHardwareKeystore => "Android Keystore",
            KeystoreBackend::PlaintextOrUnavailable => "不可用（拒绝明文）",
        }
    }

    /// Current connection state label.
    pub fn connection_status_label(&self) -> String {
        self.session.connection.state().status_label()
    }

    /// Refusal detail message when in [`ConnectionState::Refused`].
    pub fn refusal_message(&self) -> Option<String> {
        match self.session.connection.state() {
            ConnectionState::Refused(r) => Some(r.message.clone()),
            _ => None,
        }
    }

    fn reset_per_hub_ui_state(&mut self) {
        self.open_threads.clear();
        self.inspector = None;
        self.show_diff = false;
        self.selected_diff_file = None;
        self.show_progress = false;
        self.expanded_tools.clear();
        self.sidebar_filter.clear();
        self.sidebar_active_only = false;
        self.collapsed_groups.clear();
        self.expanded_projects.clear();
        self.show_all_threads.clear();
        self.running_popover_open = false;
        self.command_palette_open = false;
        self.command_palette_query.clear();
        self.toast = None;
        self.composer = ComposerState::default();
        self.selected_waiting_id = None;
        self.approval_reply_drafts.clear();
        self.approval_reject_reasons.clear();
        self.viewed_approvals.clear();
        self.stale_approval_banners.clear();
        self.outbox_drafts.clear();
        self.outbox_ai_instructions.clear();
        self.outbox_ai_pending.clear();
        self.draft_attachments.clear();
        self.failed_unsent_by_lane.clear();
        self.conflict_notice = None;
        self.generated_invite_link = None;
        self.confirming_action = None;
        self.pending_actions.clear();
        self.pending_save_syncs.clear();
        self.pending_ai_revise_syncs.clear();
        self.active_uploads.clear();
    }

    /// Creates a new thread inside the currently active project and focuses it once confirmed.
    pub fn create_thread_in_active_project(&mut self, title: Option<String>) -> Option<LaneId> {
        let project_id = self.active_project_id()?;
        let prev_lane = self.active_lane.clone();
        if let Ok(op_id) = self.session.send_command(Command::ThreadCreate {
            project: Some(project_id),
            title,
            role: None,
            agent: None,
            workdir: None,
        }) {
            self.pending_actions
                .insert(op_id, PendingWriteAction::OpenCreatedThread);
            self.poll_events();
        }
        if self.active_lane != prev_lane {
            Some(self.active_lane.clone())
        } else {
            None
        }
    }

    /// Submits the current composer draft and any attachments to `active_lane`.
    ///
    /// - Enforces `max_attachment_bytes` up front.
    /// - Spools & incrementally hashes attachments on a background thread (never blocking the UI
    ///   thread), then streams 64 KiB `Command::BlobPut` chunks over the ephemeral non-persistent
    ///   channel (never entering `WriteQueue` or `cache.json`) and only emits `Command::ThreadSend`
    ///   after every attachment receives `WriteResult::BlobStored { complete: true, blob }`.
    /// - On failure, restores into the composer only if the user is still on the same lane with
    ///   an empty composer; otherwise preserves the message + attachments as a standalone unsent
    ///   entry in that thread (Round 4 #3).
    pub fn submit_composer(&mut self) -> bool {
        if self.is_unpaired() {
            self.notice = Some("本机已解除配对，输入已禁用，请先重新配对".to_owned());
            return false;
        }
        if !self.can_send_active_lane() {
            self.notice = Some("席位受阻，当前线程只读".to_owned());
            return false;
        }
        let Some(submission) = self.composer.take_submission() else {
            return false;
        };
        let lane = self.active_lane.clone();
        self.session.store.set_draft(lane.clone(), String::new());
        self.draft_attachments.remove(&lane);
        self.submit_payload_to_lane(lane, submission.text, submission.attachments, true)
    }

    fn submit_payload_to_lane(
        &mut self,
        lane: LaneId,
        text: String,
        attachments: Vec<AttachmentMeta>,
        from_composer: bool,
    ) -> bool {
        let mut sources = Vec::new();
        let mut skipped_empty = 0usize;
        for att in &attachments {
            let effective_len = if let Some(path) = &att.path {
                match std::fs::metadata(path) {
                    Ok(m) => m.len(),
                    Err(err) => {
                        let name = att.name.clone();
                        let msg = format!("无法读取附件「{name}」：{err}");
                        if from_composer {
                            self.restore_into_active_composer_exact(&lane, text, attachments);
                            self.notice = Some(msg);
                        } else {
                            self.record_failed_unsent(lane, text, attachments, msg.clone());
                            self.notice = Some(msg);
                        }
                        return false;
                    }
                }
            } else {
                att.bytes.len() as u64
            };
            if effective_len == 0 {
                skipped_empty += 1;
                continue;
            }
            if effective_len > self.max_attachment_bytes {
                let limit_mb = (self.max_attachment_bytes as f64) / (1024.0 * 1024.0);
                let name = att.name.clone();
                let msg = format!(
                    "附件「{name}」大小 {effective_len} 字节超过上限（{limit_mb:.1} MiB），未发送"
                );
                if from_composer {
                    self.restore_into_active_composer_exact(&lane, text, attachments);
                    self.notice = Some(msg);
                } else {
                    self.record_failed_unsent(lane, text, attachments, msg.clone());
                    self.notice = Some(msg);
                }
                return false;
            }
            if let Some(path) = &att.path {
                sources.push(AttachmentSource::File(path.clone()));
            } else {
                sources.push(AttachmentSource::Bytes(att.bytes.clone()));
            }
        }

        if text.is_empty() && sources.is_empty() {
            let msg = if skipped_empty > 0 {
                "未能读取附件内容，未发送消息".to_owned()
            } else {
                "消息为空，未发送".to_owned()
            };
            if from_composer {
                self.restore_into_active_composer_exact(&lane, text, attachments);
            } else {
                self.record_failed_unsent(lane, text, attachments, msg.clone());
            }
            self.notice = Some(msg);
            return false;
        }

        if sources.is_empty() {
            return self.send_thread_message(lane, text, Vec::new(), attachments, skipped_empty);
        }

        // G3: run 64 KiB file spooling + incremental SHA-256 off the UI thread.
        let max_bytes = self.max_attachment_bytes;
        let count = sources.len();
        let (tx, rx) = mpsc::channel();
        let wakeup = UploadWakeup::new();
        let wake_bg = wakeup.clone();
        std::thread::spawn(move || {
            let mut spooled = Vec::with_capacity(sources.len());
            for src in sources {
                let res = match src {
                    AttachmentSource::File(p) => SpoolWriter::spool_from_path(&p, max_bytes),
                    AttachmentSource::Bytes(b) => SpoolWriter::spool_from_bytes(&b, max_bytes),
                };
                match res {
                    Ok(blob) => spooled.push(blob),
                    Err(err) => {
                        let _ = tx.send(Err(err.to_string()));
                        wake_bg.notify();
                        return;
                    }
                }
            }
            let _ = tx.send(Ok(spooled));
            wake_bg.notify();
        });

        // Keep only lightweight restore metadata (strip large byte vecs if path-backed, keep bytes
        // for clipboard restore only if upload fails).
        self.active_uploads.push(PendingMessageUpload {
            lane,
            text,
            attachments,
            skipped_empty,
            stage: UploadStage::Spooling { rx, wakeup },
        });
        self.notice = Some(format!("正在后台分片上传 {count} 个附件…"));
        true
    }

    fn send_thread_message(
        &mut self,
        lane: LaneId,
        text: String,
        blob_refs: Vec<BlobRef>,
        restore_attachments: Vec<AttachmentMeta>,
        skipped_empty: usize,
    ) -> bool {
        self.session
            .write_queue
            .clear_failed_or_unknown_for_lane(&lane);
        match self.session.send_command(Command::ThreadSend {
            lane: lane.clone(),
            text: text.clone(),
            attachments: blob_refs,
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::SendMessage {
                        lane,
                        text,
                        attachments: restore_attachments,
                    },
                );
                if skipped_empty > 0 {
                    self.notice = Some(format!("有 {skipped_empty} 个未读取到内容的附件未附带"));
                }
                self.poll_events();
                // If an immediate failure occurred, handle_write_outcome set notice containing error.message.
                !self.session.last_api_error().is_some_and(|e| {
                    self.notice
                        .as_deref()
                        .is_some_and(|n| n.contains(e.message.as_str()))
                })
            }
            Err(err) => {
                self.handle_failed_submission(
                    &lane,
                    text,
                    restore_attachments,
                    "消息发送失败",
                    err.to_string(),
                );
                false
            }
        }
    }

    /// Triggers a manual patrol run on `project_id` and refreshes its status page on success.
    pub fn trigger_patrol(&mut self, project_id: ProjectId) {
        match self.session.send_command(Command::ProjectPatrolNow {
            project: project_id.clone(),
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::PatrolProject { project_id });
                self.notice = Some("已提交巡检请求…".to_owned());
                self.poll_events();
            }
            Err(err) => {
                self.notice = Some(format!("巡检请求失败：{err}"));
            }
        }
    }

    /// Invokes a project one-click action; asks for confirmation first when `action.confirm == true`.
    pub fn request_action(&mut self, project_id: ProjectId, action_id: ActionId) {
        let needs_confirm = self
            .session
            .store
            .projects
            .get(&project_id)
            .and_then(|p| p.actions.iter().find(|a| a.id == action_id))
            .is_some_and(|a| a.confirm);

        if needs_confirm {
            self.confirming_action = Some((project_id, action_id));
            return;
        }
        self.execute_action_now(project_id, action_id);
    }

    /// Confirms and executes the currently pending `confirm: true` action.
    pub fn confirm_pending_action(&mut self) {
        if let Some((project_id, action_id)) = self.confirming_action.take() {
            self.execute_action_now(project_id, action_id);
        }
    }

    /// Cancels a pending action confirmation prompt.
    pub fn cancel_pending_action(&mut self) {
        self.confirming_action = None;
    }

    /// Adds a local workspace directory as a new project (`Command::ProjectAdd`) bound to the
    /// local machine's node (never the remote seat holder).
    pub fn add_project_directory(&mut self, path: String) -> Option<ProjectId> {
        let before: HashSet<ProjectId> = self.session.store.projects.keys().cloned().collect();
        let node = self.local_node_id.clone();
        if let Ok(op_id) = self
            .session
            .send_command(Command::ProjectAdd { path, node })
        {
            self.pending_actions
                .insert(op_id, PendingWriteAction::OpenAddedProject);
            self.poll_events();
        }
        self.active_project_id().filter(|pid| !before.contains(pid))
    }

    /// Currently active project id if on a project route.
    pub fn active_project_id(&self) -> Option<ProjectId> {
        match &self.route {
            DesktopRoute::Project { project_id, .. } => Some(project_id.clone()),
            _ => None,
        }
    }

    /// Currently active [`ProjectView`] if on a project route.
    pub fn active_project(&self) -> Option<&ProjectView> {
        let id = self.active_project_id()?;
        self.session.store.projects.get(&id)
    }

    /// Currently active [`ThreadView`].
    pub fn active_thread(&self) -> Option<&ThreadView> {
        self.session.store.threads.get(&self.active_lane)
    }

    /// Total waiting count for sidebar badge and tray.
    pub fn waiting_count(&self) -> usize {
        self.session.store.waiting_count()
    }

    /// Whether the active lane currently accepts new user messages.
    pub fn can_send_active_lane(&self) -> bool {
        !self.is_unpaired() && self.session.store.can_send_to_lane(&self.active_lane)
    }

    /// Closes an open tab in the parallel multi-thread strip and focuses a neighbor if needed.
    pub fn close_open_thread(&mut self, lane: &LaneId) {
        self.open_threads.retain(|id| id != lane);
        if &self.active_lane == lane {
            if let Some(next) = self.open_threads.first().cloned() {
                self.select_thread(next);
            } else {
                self.open_main_chat();
            }
        }
    }

    /// Toggles the right-hand Diff inspector panel on the active thread.
    pub fn toggle_diff_panel(&mut self) {
        self.show_diff = !self.show_diff;
        if self.show_diff {
            let _ = self.session.load_diff(self.active_lane.clone());
            self.sync_selected_diff_file();
        }
    }

    /// Opens the Diff inspector focused on a specific file path (or first changed file).
    pub fn open_diff_for_file(&mut self, file: Option<String>) {
        self.show_diff = true;
        let _ = self.session.load_diff(self.active_lane.clone());
        if file.is_some() {
            self.selected_diff_file = file;
        } else {
            self.sync_selected_diff_file();
        }
    }

    /// Toggles `DiffView` between Split and Unified layouts.
    pub fn toggle_diff_mode(&mut self) {
        self.diff_mode = match self.diff_mode {
            DiffViewMode::Split => DiffViewMode::Unified,
            DiffViewMode::Unified => DiffViewMode::Split,
        };
    }

    /// Selects a specific file in the Diff inspector.
    pub fn select_diff_file(&mut self, path: String) {
        self.selected_diff_file = Some(path);
    }

    /// Returns parsed per-file diffs for the active lane.
    pub fn active_lane_diffs(&self) -> Vec<ParsedFileDiff> {
        self.session
            .store
            .diffs_by_lane
            .get(&self.active_lane)
            .map(parse_diff_payload)
            .unwrap_or_default()
    }

    /// Returns the currently selected parsed file diff for `DiffView`.
    pub fn selected_parsed_diff(&self) -> Option<ParsedFileDiff> {
        let diffs = self.active_lane_diffs();
        if let Some(target) = &self.selected_diff_file
            && let Some(found) = diffs.iter().find(|d| &d.path == target)
        {
            return Some(found.clone());
        }
        diffs.into_iter().next()
    }

    /// Toggles the collapsible Progress panel (`Query::Progress`).
    pub fn toggle_progress(&mut self) {
        self.show_progress = !self.show_progress;
        if self.show_progress {
            let _ = self.session.load_progress(self.active_lane.clone());
        }
    }

    /// Toggles expansion of a tool call item in the timeline.
    pub fn toggle_tool_expanded(&mut self, item_id: &ItemId) {
        if !self.expanded_tools.remove(item_id) {
            self.expanded_tools.insert(item_id.clone());
        }
    }

    /// Switches the agent for the active thread only (`None` resets to role default).
    pub fn set_active_thread_agent(&mut self, agent_id: Option<&str>) {
        let agent = agent_id.map(|id| AgentSpec {
            agent: AgentId::from(id),
            model: None,
        });
        match self.session.send_command(Command::ThreadSetAgent {
            lane: self.active_lane.clone(),
            agent,
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::SetThreadAgent {
                        agent_id: agent_id.map(str::to_owned),
                    },
                );
                self.poll_events();
            }
            Err(err) => {
                self.notice = Some(err.to_string());
            }
        }
    }

    /// Stops the active run on the current thread (`Command::RunStop`).
    pub fn stop_active_run(&mut self) {
        match self.session.send_command(Command::RunStop {
            lane: self.active_lane.clone(),
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::StopRun);
                self.poll_events();
            }
            Err(err) => {
                self.notice = Some(err.to_string());
            }
        }
    }

    /// Resumes an interrupted run on the current thread (`Command::RunResume`).
    pub fn resume_active_run(&mut self) {
        match self.session.send_command(Command::RunResume {
            lane: self.active_lane.clone(),
        }) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::ResumeRun);
                self.poll_events();
            }
            Err(err) => {
                self.notice = Some(err.to_string());
            }
        }
    }

    /// Feeds simulated streaming `Delta`/`Snapshot` frames on the active lane through `FakeHub`.
    pub fn simulate_live_stream_on_active_lane(&mut self) {
        // Demo controls drive the in-memory hub; a live link has none.
        let Some(fake) = self.session.transport.fake_mut() else {
            return;
        };
        let lane = self.active_lane.clone();
        let frames = fake.hub.emit_simulated_stream(&lane, DEMO_STREAM_CHUNKS);
        fake.push_server_frames(frames);
        let _ = self.poll_events();
    }

    /// Hands a local `.html`/`.htm` artifact off to the OS default browser (never embeds HTML).
    ///
    /// Targets with a URL scheme or `://` are routed through [`Self::open_external_url`] so D3's
    /// external URL whitelist always applies (N10). Local paths must be absolute, `.html`/`.htm`,
    /// and exist on disk.
    pub fn open_html_artifact(&mut self, path: &str, spawn_os_process: bool) -> bool {
        if platform::has_url_scheme(path) {
            return self.open_external_url(path, spawn_os_process);
        }
        let p = Path::new(path);
        let target = match platform::validate_html_file_target(p) {
            Ok(t) => t,
            Err(err) => {
                self.notice = Some(err.to_string());
                return false;
            }
        };
        if spawn_os_process {
            if let Err(err) = platform::open_html_file_in_os_browser(p) {
                self.notice = Some(err.to_string());
                return false;
            }
            self.last_opened_html = Some(target.clone());
            self.notice = Some(format!("已交由系统浏览器打开：{target}"));
        } else {
            self.last_opened_html = Some(target.clone());
            self.notice = Some(format!(
                "已交由系统浏览器打开：{target}（测试模式未启动进程）"
            ));
        }
        true
    }

    /// Opens an external URL (`https://`, `http://`, `mailto:`) directly in the OS browser (D3).
    pub fn open_external_url(&mut self, url: &str, spawn_os_process: bool) -> bool {
        let target = match platform::validate_opener_target(url) {
            Ok(t) if platform::can_open_in_os_browser(t) => t.to_owned(),
            Ok(_) => {
                self.notice = Some(format!("不允许打开不安全的链接：{url}"));
                return false;
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                return false;
            }
        };
        if spawn_os_process {
            if let Err(err) = platform::open_in_os_browser(&target) {
                self.notice = Some(err.to_string());
                return false;
            }
            self.notice = Some(format!("已用系统浏览器打开：{target}"));
        } else {
            self.notice = Some(format!(
                "已用系统浏览器打开：{target}（测试模式未启动进程）"
            ));
        }
        true
    }

    // ---------------------------------------------------------------- Waiting, approvals, outbox, seat

    /// Returns waiting items matching `self.waiting_filter`, ordered by priority (`rank DESC, since ASC`).
    pub fn filtered_waiting(&self) -> Vec<&WaitingView> {
        let groups = self.session.store.waiting_groups();
        match self.waiting_filter {
            WaitingFilter::All => self.session.store.waiting_sorted(),
            WaitingFilter::ApprovalsAndOutbox => groups.approvals_and_outbox,
            WaitingFilter::AsksAndGlances => groups.asks_and_glances,
            WaitingFilter::ReviewsAndDeliveries => groups.reviews_and_deliveries,
            WaitingFilter::SeatAndTasks => groups.seat_and_tasks,
        }
    }

    /// Sets the active filter bucket in `等你 N` and ensures a valid selection.
    pub fn set_waiting_filter(&mut self, filter: WaitingFilter) {
        self.waiting_filter = filter;
        self.ensure_waiting_selection();
    }

    /// Selects a waiting item by id and opens `等你 N`.
    pub fn select_waiting_item(&mut self, id: String) {
        self.save_active_draft();
        self.route = DesktopRoute::Waiting;
        self.selected_waiting_id = Some(id);
        self.conflict_notice = None;
    }

    /// Returns the currently selected [`WaitingView`] (falling back to the first filtered item).
    pub fn selected_waiting(&self) -> Option<&WaitingView> {
        let filtered = self.filtered_waiting();
        if let Some(sel) = &self.selected_waiting_id
            && let Some(found) = filtered.iter().find(|w| &w.id == sel)
        {
            return Some(*found);
        }
        filtered.into_iter().next()
    }

    /// Pending approval/ask cards linked to `lane` (rendered inline inside the thread header).
    pub fn pending_approvals_for_lane(&self, lane: &LaneId) -> Vec<&ApprovalView> {
        self.session
            .store
            .approvals_pending()
            .into_iter()
            .filter(|a| &a.origin_lane == lane)
            .collect()
    }

    /// Updates the inline reply text for an `Ask` card.
    pub fn set_approval_reply_draft(&mut self, id: ApprovalId, text: String) {
        self.approval_reply_drafts.insert(id, text);
    }

    /// Updates the optional user-provided rejection reason for a `Send`/`Plan` card.
    pub fn set_approval_reject_reason(&mut self, id: ApprovalId, text: String) {
        self.approval_reject_reasons.insert(id, text);
    }

    /// Returns the exact `draft_version` rendered on screen for `approval_id`.
    pub fn approval_rendered_version(&self, id: &ApprovalId) -> Option<u32> {
        self.viewed_approvals
            .get(id)
            .map(|v| v.version)
            .or_else(|| {
                self.session
                    .store
                    .approvals
                    .get(id)
                    .map(|a| a.draft_version)
            })
    }

    /// Returns the exact detail text rendered on screen for `approval_id`.
    pub fn approval_rendered_detail(&self, id: &ApprovalId) -> String {
        self.viewed_approvals
            .get(id)
            .map(|v| v.detail.clone())
            .or_else(|| {
                self.session
                    .store
                    .approvals
                    .get(id)
                    .map(|a| a.detail.clone())
            })
            .unwrap_or_default()
    }

    /// True if an external `Durable` update bumped a still-pending `approval_id`'s `draft_version`
    /// past what is currently rendered on screen.
    pub fn approval_is_stale(&self, id: &ApprovalId) -> bool {
        let Some(server) = self.session.store.approvals.get(id) else {
            return false;
        };
        if server.status != ApprovalStatus::Pending {
            return false;
        }
        self.viewed_approvals
            .get(id)
            .is_some_and(|v| v.version != server.draft_version)
    }

    /// Returns the exact `(version, detail, is_conflict)` currently pinned in the conflict/stale
    /// banner for `id` (N2 + Round 3 #8: never falls back blindly to live `store.draft_version`).
    pub fn approval_banner_snapshot(&self, id: &ApprovalId) -> Option<(u32, String, bool)> {
        if let Some(c) = &self.conflict_notice
            && &c.approval_id == id
        {
            return Some((c.server_version, c.server_text.clone(), true));
        }
        if self.approval_is_stale(id)
            && let Some(b) = self.stale_approval_banners.get(id)
        {
            return Some((b.version, b.detail.clone(), false));
        }
        None
    }

    /// Returns the exact server `draft_version` currently displayed in the conflict/stale banner
    /// for `id` (N2 + Round 3 #8: confirmation checks that the store version still equals this
    /// pinned banner version).
    pub fn approval_banner_version(&self, id: &ApprovalId) -> Option<u32> {
        self.approval_banner_snapshot(id).map(|(v, _, _)| v)
    }

    /// True if an approval decision for `id` is currently waiting in the offline write queue.
    pub fn is_approval_queued_offline(&self, id: &ApprovalId) -> bool {
        self.session.write_queue.has_pending_approval(id)
    }

    /// True if an approval decision for `id` is currently in flight awaiting hub reply/stream (N8).
    pub fn is_approval_in_flight(&self, id: &ApprovalId) -> bool {
        self.session.write_queue.has_in_flight_approval(id)
    }

    /// True if an approval decision for `id` is either queued offline or in flight (N8: disables clicks).
    pub fn is_approval_busy(&self, id: &ApprovalId) -> bool {
        self.session.write_queue.has_active_approval(id)
    }

    /// True if an approval decision for `id` was sent once, lost its reply, and expired unknown (N8).
    pub fn is_approval_outcome_unknown(&self, id: &ApprovalId) -> bool {
        self.session.write_queue.has_unknown_approval(id)
    }

    /// True if an `OutboxRetry` for `id` is currently waiting in the offline write queue (Round 3 #3).
    pub fn is_outbox_retry_queued_offline(&self, id: &OutboxId) -> bool {
        self.session.write_queue.has_pending_outbox_retry(id)
    }

    /// True if an `OutboxRetry` for `id` is currently in flight awaiting hub reply/stream (Round 3 #3).
    pub fn is_outbox_retry_in_flight(&self, id: &OutboxId) -> bool {
        self.session.write_queue.has_in_flight_outbox_retry(id)
    }

    /// True if an `OutboxRetry` for `id` is either queued offline or in flight (Round 3 #3).
    pub fn is_outbox_retry_busy(&self, id: &OutboxId) -> bool {
        self.session.write_queue.has_active_outbox_retry(id)
    }

    /// True if an `OutboxRetry` for `id` was sent once, lost its reply, and expired unknown.
    pub fn is_outbox_retry_outcome_unknown(&self, id: &OutboxId) -> bool {
        self.session.write_queue.has_unknown_outbox_retry(id)
    }

    /// Returns `(op_id, is_unknown, message)` for the latest `Failed` or `OutcomeUnknown` write
    /// targeting `approval_id`, if any (Round 3 #6: surfaced to UI with dismiss action).
    pub fn failed_or_unknown_write_for_approval(
        &self,
        id: &ApprovalId,
    ) -> Option<(ClientOpId, bool, String)> {
        let entry = self
            .session
            .write_queue
            .latest_failed_or_unknown_for_approval(id)?;
        match &entry.status {
            QueuedWriteStatus::OutcomeUnknown { message, .. } => {
                Some((entry.op_id.clone(), true, message.clone()))
            }
            QueuedWriteStatus::Failed { error } => {
                Some((entry.op_id.clone(), false, error.message.clone()))
            }
            _ => None,
        }
    }

    /// Returns `(op_id, is_unknown, message)` for the latest `Failed` or `OutcomeUnknown` write
    /// targeting `outbox_id`, if any (Round 3 #6: surfaced to UI with dismiss action).
    pub fn failed_or_unknown_write_for_outbox(
        &self,
        id: &OutboxId,
    ) -> Option<(ClientOpId, bool, String)> {
        let entry = self
            .session
            .write_queue
            .latest_failed_or_unknown_for_outbox(id)?;
        match &entry.status {
            QueuedWriteStatus::OutcomeUnknown { message, .. } => {
                Some((entry.op_id.clone(), true, message.clone()))
            }
            QueuedWriteStatus::Failed { error } => {
                Some((entry.op_id.clone(), false, error.message.clone()))
            }
            _ => None,
        }
    }

    /// Dismisses a `Failed` or `OutcomeUnknown` write queue entry from the UI (Round 3 #6).
    pub fn dismiss_failed_write(&mut self, op_id: &ClientOpId) -> bool {
        let removed = self.session.write_queue.dismiss_failed(op_id);
        if removed {
            self.session.persist_cache();
            self.notice = Some("已清除操作失败/结果不明提示".to_owned());
        }
        removed
    }

    /// Updates the inline outbox draft editor buffer while preserving its viewed `base_version`.
    pub fn set_outbox_draft(&mut self, id: OutboxId, text: String) {
        if let Some(buf) = self.outbox_drafts.get_mut(&id) {
            buf.text = text;
        } else if let Some(server) = self.session.store.outbox.get(&id) {
            self.outbox_drafts.insert(
                id,
                OutboxDraftBuffer {
                    base_version: server.draft_version,
                    base_text: server.text.clone(),
                    text,
                },
            );
        }
    }

    /// Returns the current editor buffer text for an outbox item.
    pub fn outbox_draft_text(&self, id: &OutboxId) -> String {
        self.outbox_drafts
            .get(id)
            .map(|b| b.text.clone())
            .or_else(|| self.session.store.outbox.get(id).map(|o| o.text.clone()))
            .unwrap_or_default()
    }

    /// Returns the exact `draft_version` that the outbox editor box is based on.
    pub fn outbox_rendered_version(&self, id: &OutboxId) -> Option<u32> {
        self.outbox_drafts
            .get(id)
            .map(|b| b.base_version)
            .or_else(|| self.session.store.outbox.get(id).map(|o| o.draft_version))
    }

    /// True when the user edited text in the outbox editor box without saving yet (Case A).
    pub fn outbox_has_unsaved_edits(&self, id: &OutboxId) -> bool {
        let Some(buf) = self.outbox_drafts.get(id) else {
            return false;
        };
        let server_text = self
            .session
            .store
            .outbox
            .get(id)
            .map(|o| o.text.as_str())
            .unwrap_or(&buf.base_text);
        buf.text != buf.base_text || buf.text != server_text
    }

    /// True when an external `Durable` updated `id` to a newer version than what the editor shows (Case B).
    pub fn outbox_is_stale(&self, id: &OutboxId) -> bool {
        let Some(server) = self.session.store.outbox.get(id) else {
            return false;
        };
        self.outbox_drafts
            .get(id)
            .is_some_and(|b| b.base_version != server.draft_version)
    }

    /// True only when approving `id` guarantees the exact draft currently displayed on screen
    /// matches the server's version (blocks Case A unsaved edits, Case B stale versions, pending
    /// save syncs, and in-flight/queued approvals).
    pub fn can_approve_outbox(&self, id: &OutboxId) -> bool {
        if self.is_unpaired() {
            return false;
        }
        let Some(ob) = self.session.store.outbox.get(id) else {
            return false;
        };
        let Some(aid) = &ob.approval_id else {
            return false;
        };
        matches!(ob.status, OutboxStatus::QueuedUnsent)
            && !self.outbox_has_unsaved_edits(id)
            && !self.outbox_is_stale(id)
            && !self.pending_save_syncs.contains_key(id)
            && !self.is_approval_busy(aid)
    }

    /// True only when retrying `id` is safe (N3 + Round 3 #3 + `policy::outbox_retryable`):
    /// status is in `outbox_retryable` (`failed | expired | awaiting_auth | unknown`), no active
    /// retry is already queued/in-flight, no unsaved local edits, buffer version matches server,
    /// and any cached linked approval is approved at the current version.
    pub fn can_retry_outbox(&self, id: &OutboxId) -> bool {
        if self.is_unpaired() {
            return false;
        }
        let Some(ob) = self.session.store.outbox.get(id) else {
            return false;
        };
        if !ut_protocol::api::policy::outbox_retryable(ob.status) {
            return false;
        }
        if self.is_outbox_retry_busy(id) {
            return false;
        }
        if self.outbox_has_unsaved_edits(id)
            || self.outbox_is_stale(id)
            || self.pending_save_syncs.contains_key(id)
        {
            return false;
        }
        if let Some(aid) = &ob.approval_id
            && let Some(appr) = self.session.store.approvals.get(aid)
            && (appr.status != ApprovalStatus::Approved || appr.draft_version != ob.draft_version)
        {
            return false;
        }
        true
    }

    /// Explicitly reloads the server's latest version of `id` into the editor buffer.
    pub fn sync_outbox_to_latest(&mut self, id: &OutboxId) {
        let Some(server) = self.session.store.outbox.get(id).cloned() else {
            return;
        };
        self.pending_save_syncs.remove(id);
        self.outbox_drafts.insert(
            id.clone(),
            OutboxDraftBuffer {
                base_version: server.draft_version,
                base_text: server.text.clone(),
                text: server.text.clone(),
            },
        );
        if let Some(aid) = &server.approval_id {
            if let Some(appr) = self.session.store.approvals.get(aid)
                && appr.draft_version == server.draft_version
            {
                self.viewed_approvals.insert(
                    aid.clone(),
                    ViewedApprovalSnapshot {
                        version: appr.draft_version,
                        detail: appr.detail.clone(),
                    },
                );
            }
            if self
                .conflict_notice
                .as_ref()
                .is_some_and(|c| &c.approval_id == aid && c.server_version == server.draft_version)
            {
                self.conflict_notice = None;
            }
            self.stale_approval_banners.remove(aid);
        }
        self.notice = Some(format!(
            "已加载最新版草稿 v{}，请核对内容后再批准",
            server.draft_version
        ));
    }

    /// Saves an edited outbox draft (`Command::OutboxEdit`) using the buffer's `base_version`
    /// so external edits are NEVER silently overwritten.
    pub fn save_outbox_edit(&mut self, outbox_id: OutboxId) {
        let Some(base_version) = self.outbox_rendered_version(&outbox_id) else {
            return;
        };
        self.session
            .write_queue
            .clear_failed_or_unknown_for_outbox(&outbox_id);
        let text = self.outbox_draft_text(&outbox_id);
        match self.session.send_command(Command::OutboxEdit {
            outbox: outbox_id.clone(),
            draft_version: base_version,
            text: text.clone(),
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::SaveOutboxEdit {
                        outbox_id,
                        base_version,
                        submitted_text: text,
                    },
                );
                self.poll_events();
            }
            Err(err) => {
                self.notice = Some(err.to_string());
            }
        }
    }

    /// Runs dry-run preflight on an outbox draft (`Command::OutboxPreflight`) at its viewed version.
    pub fn run_outbox_preflight(&mut self, outbox_id: OutboxId) {
        let Some(base_version) = self.outbox_rendered_version(&outbox_id) else {
            return;
        };
        self.session
            .write_queue
            .clear_failed_or_unknown_for_outbox(&outbox_id);
        match self.session.send_command(Command::OutboxPreflight {
            outbox: outbox_id.clone(),
            draft_version: base_version,
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::PreflightOutbox {
                        outbox_id,
                        draft_version: base_version,
                        auto_approve_after_preflight: None,
                    },
                );
                self.poll_events();
            }
            Err(err) => {
                self.push_toast(err.to_string(), ToastTone::Danger);
            }
        }
    }

    /// Updates the inline AI revision instruction buffer for an outbox item.
    pub fn set_outbox_ai_instruction(&mut self, id: OutboxId, text: String) {
        self.outbox_ai_instructions.insert(id, text);
    }

    /// Requests inline AI draft revision (`Command::OutboxAiRevise`) on `id` at its viewed
    /// `draft_version`.
    ///
    /// Never silently discards unsaved manual edits: if the local buffer has unsaved edits,
    /// preserves both the manual draft and the AI instruction, prompts the user to save first,
    /// and returns `false`.
    pub fn revise_outbox_with_ai(&mut self, id: OutboxId, instruction: String) -> bool {
        if self.is_unpaired() {
            self.push_toast("本机已解除配对，请重新配对后再操作", ToastTone::Danger);
            return false;
        }
        let trimmed = instruction.trim().to_owned();
        self.outbox_ai_instructions.insert(id.clone(), instruction);
        if trimmed.is_empty() {
            self.push_toast("请输入 AI 改稿指令", ToastTone::Danger);
            return false;
        }
        if self.outbox_ai_pending.contains(&id) {
            self.push_toast("AI 正在改稿中，请稍候", ToastTone::Pending);
            return false;
        }
        let Some(ob) = self.session.store.outbox.get(&id).cloned() else {
            self.push_toast("找不到该发件箱草稿", ToastTone::Danger);
            return false;
        };
        if matches!(
            ob.status,
            OutboxStatus::Sending
                | OutboxStatus::Sent
                | OutboxStatus::Rejected
                | OutboxStatus::Unknown
                | OutboxStatus::Invalidated
        ) {
            self.push_toast(
                format!(
                    "当前状态（{}）不支持 AI 改稿",
                    format_outbox_status(ob.status)
                ),
                ToastTone::Danger,
            );
            return false;
        }
        if self.outbox_is_stale(&id) {
            self.push_toast(
                "草稿已被外部更新，请先「加载最新版」后再让 AI 改稿",
                ToastTone::Danger,
            );
            return false;
        }
        if self.outbox_has_unsaved_edits(&id) {
            self.push_toast(
                "当前编辑框有未保存的手工改稿，请先「保存改稿」后再让 AI 改稿",
                ToastTone::Danger,
            );
            return false;
        }
        let Some(base_version) = self.outbox_rendered_version(&id) else {
            return false;
        };
        self.session
            .write_queue
            .clear_failed_or_unknown_for_outbox(&id);
        self.outbox_ai_pending.insert(id.clone());
        match self.session.send_command(Command::OutboxAiRevise {
            outbox: id.clone(),
            draft_version: base_version,
            instruction: trimmed,
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id.clone(),
                    PendingWriteAction::AiReviseOutbox {
                        outbox_id: id.clone(),
                        base_version,
                    },
                );
                self.push_toast("正在让 AI 改稿…", ToastTone::Pending);
                self.poll_events();
                let failed_now = self
                    .session
                    .write_queue
                    .latest_failed_or_unknown_for_outbox(&id)
                    .is_some_and(|e| e.op_id == op_id);
                !failed_now
            }
            Err(err) => {
                self.outbox_ai_pending.remove(&id);
                self.push_toast(err.to_string(), ToastTone::Danger);
                false
            }
        }
    }

    /// Sets or clears a project's sidebar group (`Command::ProjectGroupSet`) via `WriteQueue`.
    pub fn set_project_group(&mut self, project: ProjectId, group: Option<String>) -> bool {
        if self.is_unpaired() {
            self.push_toast("本机已解除配对，请重新配对后再操作", ToastTone::Danger);
            return false;
        }
        if !self.session.store.projects.contains_key(&project) {
            self.push_toast("找不到目标项目", ToastTone::Danger);
            return false;
        }
        let normalized = group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(48).collect::<String>());
        match self.session.send_command(Command::ProjectGroupSet {
            project: project.clone(),
            group: normalized.clone(),
        }) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id.clone(),
                    PendingWriteAction::SetProjectGroup { group: normalized },
                );
                self.poll_events();
                // Entityless command errors are dequeued immediately and surface a Danger toast.
                !self.toast.as_ref().is_some_and(|t| {
                    t.tone == ToastTone::Danger && t.text.starts_with("设置项目分组失败")
                })
            }
            Err(err) => {
                self.push_toast(format!("设置项目分组失败：{err}"), ToastTone::Danger);
                false
            }
        }
    }

    /// Direction A v8 one-click preflight + hash-lock check + approve/send flow (D26):
    /// 1. Ensures the local draft buffer matches the server version with no unsaved manual edits
    ///    (if unsaved manual edits exist, saves them via `OutboxEdit` first and prompts before send).
    /// 2. Verifies `policy::outbox_preimage_v2` content hash integrity and fast local safety guards
    ///    (non-empty body, no unresolved `ou_`/`oc_`/`om_` IDs, `feishu_card` only on Feishu).
    /// 3. If the current draft version already passed preflight for this `content_hash`, sends
    ///    `Command::ApprovalDecide(Approve)` directly.
    /// 4. Otherwise runs `Command::OutboxPreflight` with `auto_approve_after_preflight` so a clean
    ///    dry-run automatically chains into `ApprovalDecide(Approve)` on one user click, while any
    ///    failed check blocks sending and surfaces the failing items via toast.
    pub fn one_click_send_outbox(&mut self, outbox_id: OutboxId) -> bool {
        if self.is_unpaired() {
            self.push_toast("本机已解除配对，请重新配对后再发送", ToastTone::Danger);
            return false;
        }
        let Some(ob) = self.session.store.outbox.get(&outbox_id).cloned() else {
            self.push_toast("找不到该发件箱草稿", ToastTone::Danger);
            return false;
        };
        if ob.status != OutboxStatus::QueuedUnsent {
            self.push_toast(
                format!(
                    "当前外发状态为「{}」，无法一键发送",
                    format_outbox_status(ob.status)
                ),
                ToastTone::Danger,
            );
            return false;
        }
        if self.outbox_ai_pending.contains(&outbox_id) {
            self.push_toast("AI 正在改稿中，请等改稿完成后再发出", ToastTone::Pending);
            return false;
        }
        if self.pending_save_syncs.contains_key(&outbox_id)
            || self.pending_ai_revise_syncs.contains_key(&outbox_id)
        {
            self.push_toast("草稿正在同步最新版本，请稍候再发出", ToastTone::Pending);
            return false;
        }
        let Some(approval_id) = ob.approval_id.clone() else {
            self.push_toast(
                "该外发草稿没有待决审批卡，无法直接批准发出",
                ToastTone::Danger,
            );
            return false;
        };
        if self.is_approval_busy(&approval_id) {
            self.push_toast("该外发审批正在提交中，请勿重复点击", ToastTone::Pending);
            return false;
        }
        if let Some(appr) = self.session.store.approvals.get(&approval_id) {
            if appr.status != ApprovalStatus::Pending {
                self.push_toast(
                    format!(
                        "该审批卡已处理（{}），无需重复发送",
                        format_approval_status(appr.status)
                    ),
                    ToastTone::Neutral,
                );
                return false;
            }
            if self.approval_is_stale(&approval_id) {
                self.push_toast(
                    "审批草稿已被外部更新，请先确认最新版后再发出",
                    ToastTone::Danger,
                );
                return false;
            }
        }
        if self.outbox_is_stale(&outbox_id) {
            self.push_toast(
                "草稿已被外部更新，请先「加载最新版」核对后再发出",
                ToastTone::Danger,
            );
            return false;
        }
        // Step 1: unsaved local edits -> save via OutboxEdit first and prompt for confirmation.
        if self.outbox_has_unsaved_edits(&outbox_id) {
            let draft_text = self.outbox_draft_text(&outbox_id);
            if draft_text.trim().is_empty() {
                self.push_toast("发件箱正文为空，已阻断保存与发出", ToastTone::Danger);
                return false;
            }
            if text_contains_internal_id(&draft_text) {
                self.push_toast(
                    "检测到未解析的内部 ID（ou_/oc_/om_），已阻断保存与发出",
                    ToastTone::Danger,
                );
                return false;
            }
            self.save_outbox_edit(outbox_id.clone());
            if !self.outbox_has_unsaved_edits(&outbox_id)
                || self.pending_save_syncs.contains_key(&outbox_id)
            {
                let ver = self
                    .outbox_rendered_version(&outbox_id)
                    .unwrap_or(ob.draft_version + 1);
                self.push_toast(
                    format!("已先保存手工改稿（v{ver}），请核对新哈希锁后再次点击发出"),
                    ToastTone::Neutral,
                );
            }
            return false;
        }

        // Step 2: fast local defensive checks + policy::outbox_preimage_v2 hash lock check.
        if let Err(reason) = self.validate_outbox_before_send(&ob) {
            self.push_toast(reason, ToastTone::Danger);
            return false;
        }

        let rendered_version = self
            .outbox_rendered_version(&outbox_id)
            .unwrap_or(ob.draft_version);
        if rendered_version != ob.draft_version {
            self.push_toast(
                "本地视图版本与服务端不一致，请先加载最新版后再发出",
                ToastTone::Danger,
            );
            return false;
        }

        // Step 3: already preflighted and passed for this exact `content_hash` -> approve directly.
        if ob
            .preflight
            .as_ref()
            .is_some_and(|p| p.ok && p.content_hash == ob.content_hash)
        {
            self.decide_approval(
                approval_id.clone(),
                Decision::Approve { text: None },
                Some(rendered_version),
            );
            return self.conflict_notice.is_none()
                && (self.is_approval_busy(&approval_id)
                    || self
                        .session
                        .store
                        .outbox
                        .get(&outbox_id)
                        .is_some_and(|o| o.status != OutboxStatus::QueuedUnsent));
        }

        // Step 4: not preflighted yet -> run dry-run preflight and auto-chain ApprovalDecide on ok.
        self.session
            .write_queue
            .clear_failed_or_unknown_for_outbox(&outbox_id);
        let is_offline = !self.session.connection.state().is_connected();
        let expires_at = Some(now_ms() + self.offline_approval_ttl_ms);
        match self.session.send_command_with_expiry(
            Command::OutboxPreflight {
                outbox: outbox_id.clone(),
                draft_version: rendered_version,
            },
            expires_at,
        ) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id.clone(),
                    PendingWriteAction::PreflightOutbox {
                        outbox_id: outbox_id.clone(),
                        draft_version: rendered_version,
                        auto_approve_after_preflight: Some(approval_id.clone()),
                    },
                );
                if is_offline {
                    self.push_toast(
                        "当前离线，已排队预检与发送，待联网后校验发出（超时自动失效）",
                        ToastTone::Pending,
                    );
                    true
                } else {
                    self.push_toast("正在执行发前预检与哈希锁校验…", ToastTone::Pending);
                    self.poll_events();
                    self.pending_actions.contains_key(&op_id)
                        || self.is_approval_busy(&approval_id)
                        || (self.conflict_notice.is_none()
                            && self
                                .session
                                .store
                                .outbox
                                .get(&outbox_id)
                                .is_some_and(|o| o.status != OutboxStatus::QueuedUnsent))
                }
            }
            Err(err) => {
                self.push_toast(err.to_string(), ToastTone::Danger);
                false
            }
        }
    }

    fn validate_outbox_before_send(&self, ob: &OutboxView) -> Result<(), String> {
        if ob.text.trim().is_empty() {
            return Err("发件箱正文为空，已阻断发出".to_owned());
        }
        if ob.target.display.trim().is_empty() || text_contains_internal_id(&ob.target.display) {
            return Err("发送目标为空或包含未解析的内部 ID，已阻断发出".to_owned());
        }
        if text_contains_internal_id(&ob.text) || outbox_meta_contains_internal_id(&ob.meta) {
            return Err("检测到未解析的内部 ID（ou_/oc_/om_），已阻断发出".to_owned());
        }
        if let Some(card) = &ob.meta.feishu_card {
            if !matches!(ob.channel, ChannelKind::FeishuChat | ChannelKind::FeishuDm) {
                return Err("非飞书渠道不得包含 feishu_card 结构化卡片，已阻断发出".to_owned());
            }
            if card.header.trim().is_empty() {
                return Err("飞书结构化卡片标题为空，已阻断发出".to_owned());
            }
        }
        if !is_valid_sha256_hex(&ob.content_hash) {
            return Err("草稿哈希锁格式非法，已阻断发出".to_owned());
        }
        // In demo mode (FakeHub) and for non-Feishu channels (where target_ref == target_display on
        // ut-hub), verify the exact `policy::outbox_preimage_v2` hash locally. For live Feishu
        // sends, `target_ref` (`oc_`/`ou_`) never leaves ut-hub by design (12 §6 acceptance 2), so
        // the hub enforces v2 hash lock during `OutboxPreflight` + `ApprovalDecide` + `Sender`.
        let can_verify_v2_locally = self.is_demo_mode
            || !matches!(ob.channel, ChannelKind::FeishuChat | ChannelKind::FeishuDm);
        if can_verify_v2_locally {
            let expected = compute_outbox_hash(
                ob.identity,
                ob.channel,
                &ob.target.display,
                &ob.meta,
                &ob.text,
            );
            if expected != ob.content_hash {
                return Err(
                    "草稿内容与 outbox_preimage_v2 哈希锁不一致，已阻断发出，请先刷新核对"
                        .to_owned(),
                );
            }
        }
        Ok(())
    }

    /// Approves an outbox card using the EXACT version displayed in its editor buffer.
    pub fn approve_outbox(&mut self, outbox_id: &OutboxId) -> bool {
        if self.outbox_has_unsaved_edits(outbox_id) && !self.outbox_is_stale(outbox_id) {
            self.notice = Some("当前编辑框有未保存的改稿，请先「保存改稿」后再批准发送".to_owned());
            return false;
        }
        let Some(aid) = self
            .session
            .store
            .outbox
            .get(outbox_id)
            .and_then(|o| o.approval_id.clone())
        else {
            return false;
        };
        let Some(rendered_version) = self.outbox_rendered_version(outbox_id) else {
            return false;
        };
        self.decide_approval(
            aid,
            Decision::Approve { text: None },
            Some(rendered_version),
        );
        self.conflict_notice.is_none()
            && self
                .session
                .store
                .outbox
                .get(outbox_id)
                .is_some_and(|o| o.status != OutboxStatus::QueuedUnsent)
    }

    /// Retries sending an outbox item whose status satisfies [`ut_protocol::api::policy::outbox_retryable`]
    /// pinned to its viewed `draft_version` (N3 + Round 3 #3):
    /// - Blocks duplicate clicks while a retry is already queued offline or in flight.
    /// - Blocks unsaved local edits, stale buffers, and unapproved current versions.
    /// - ALWAYS attaches a deadline (`offline_approval_ttl_ms`) regardless of online/offline status,
    ///   surfaces "待联网后发出" when queued offline, and clears prior failed/unknown queue entries.
    pub fn retry_outbox(&mut self, outbox_id: OutboxId) -> bool {
        if self.is_outbox_retry_busy(&outbox_id) {
            self.notice = Some("该重试正在提交中，请勿重复点击".to_owned());
            return false;
        }
        if self.outbox_has_unsaved_edits(&outbox_id) && !self.outbox_is_stale(&outbox_id) {
            self.notice =
                Some("当前编辑框有未保存改动，请先「保存改稿」并重新审批后再发送".to_owned());
            return false;
        }
        if self.outbox_is_stale(&outbox_id) {
            self.notice = Some("草稿已被外部更新，请先「查看并同步最新版」确认后再试".to_owned());
            return false;
        }
        if !self.can_retry_outbox(&outbox_id) {
            self.notice = Some("当前草稿尚未获批或状态不可重试，无法直接重发".to_owned());
            return false;
        }
        let Some(rendered_version) = self.outbox_rendered_version(&outbox_id) else {
            return false;
        };
        let confirm_maybe_sent = self
            .session
            .store
            .outbox
            .get(&outbox_id)
            .is_some_and(|ob| ob.status == OutboxStatus::Unknown)
            .then_some(true);
        self.session
            .write_queue
            .clear_failed_or_unknown_for_outbox(&outbox_id);
        let is_offline = !self.session.connection.state().is_connected();
        let expires_at = Some(now_ms() + self.offline_approval_ttl_ms);
        match self.session.send_command_with_expiry(
            Command::OutboxRetry {
                outbox: outbox_id.clone(),
                draft_version: Some(rendered_version),
                confirm_maybe_sent,
            },
            expires_at,
        ) {
            Ok(op_id) => {
                self.pending_actions
                    .insert(op_id, PendingWriteAction::RetryOutbox { outbox_id });
                if is_offline {
                    self.notice =
                        Some("当前离线，重试已排队，待联网后发出（超时自动失效）".to_owned());
                } else {
                    self.poll_events();
                }
                true
            }
            Err(err) => {
                self.notice = Some(err.to_string());
                false
            }
        }
    }

    /// Submits a decision on an approval/glance/ask/review card pinned to `rendered_version`.
    ///
    /// - N8: blocks duplicate clicks while a decision is already in flight or queued offline.
    /// - N8: ALWAYS attaches a deadline (`offline_approval_ttl_ms`) regardless of online/offline
    ///   status so a lost-reply approval never silently replays after expiry.
    pub fn decide_approval(
        &mut self,
        approval_id: ApprovalId,
        decision: Decision,
        rendered_version: Option<u32>,
    ) {
        if self.is_approval_busy(&approval_id) {
            self.notice = Some("该审批正在提交中，请勿重复点击".to_owned());
            return;
        }
        let Some(version) =
            rendered_version.or_else(|| self.approval_rendered_version(&approval_id))
        else {
            return;
        };
        let is_send_approve = matches!(decision, Decision::Approve { .. })
            && self
                .session
                .store
                .approvals
                .get(&approval_id)
                .is_some_and(|a| a.outbox_id.is_some());
        let is_offline = !self.session.connection.state().is_connected();
        self.session
            .write_queue
            .clear_failed_or_unknown_for_approval(&approval_id);
        // N8: ALL ApprovalDecide commands carry an expiry deadline (not only when detected offline).
        let expires_at = Some(now_ms() + self.offline_approval_ttl_ms);

        match self.session.send_command_with_expiry(
            Command::ApprovalDecide {
                approval: approval_id.clone(),
                draft_version: version,
                decision,
            },
            expires_at,
        ) {
            Ok(op_id) => {
                self.pending_actions.insert(
                    op_id,
                    PendingWriteAction::DecideApproval {
                        approval_id,
                        is_send_approve,
                    },
                );
                if is_offline {
                    self.notice = Some("当前离线，已排队，待联网后发出（超时自动失效）".to_owned());
                } else {
                    self.poll_events();
                }
            }
            Err(err) => {
                self.notice = Some(err.to_string());
            }
        }
    }

    /// Acknowledges an optimistic-lock conflict or external update on `approval_id`, verifying
    /// the store version still equals the banner version before allowing approval (N2).
    pub fn acknowledge_conflict(&mut self) -> bool {
        let target_id = self
            .conflict_notice
            .as_ref()
            .map(|c| c.approval_id.clone())
            .or_else(|| {
                self.selected_waiting().and_then(|w| {
                    (w.target.entity == ut_protocol::api::views::EntityKind::Approval)
                        .then(|| ApprovalId(w.target.id.clone()))
                })
            });
        if let Some(aid) = target_id {
            self.acknowledge_approval_latest(&aid)
        } else {
            self.conflict_notice = None;
            self.notice = Some("已确认最新版草稿，可以继续审批".to_owned());
            true
        }
    }

    /// Syncs `viewed_approvals` using the currently displayed banner version for `approval_id`.
    /// Returns `false` and refreshes the banner if the store moved to a newer version (N2).
    pub fn acknowledge_approval_latest(&mut self, approval_id: &ApprovalId) -> bool {
        let Some(banner_version) = self.approval_banner_version(approval_id) else {
            return false;
        };
        self.acknowledge_approval_version(approval_id, banner_version)
    }

    /// Confirms that the user reviewed `expected_banner_version` of `approval_id` (N2):
    /// - If `store.approvals[approval_id].draft_version != expected_banner_version` (or disagrees
    ///   with `conflict_notice.server_version`), refreshes `conflict_notice` to the store's newer
    ///   version, leaves `viewed_approvals` untouched (blocking approval), and returns `false`.
    /// - Otherwise updates `viewed_approvals` (and matching linked `outbox_drafts`), clears
    ///   `conflict_notice`, and returns `true`.
    pub fn acknowledge_approval_version(
        &mut self,
        approval_id: &ApprovalId,
        expected_banner_version: u32,
    ) -> bool {
        let Some(appr) = self.session.store.approvals.get(approval_id).cloned() else {
            return false;
        };
        let banner_mismatch = appr.draft_version != expected_banner_version
            || self.conflict_notice.as_ref().is_some_and(|c| {
                &c.approval_id == approval_id && c.server_version != appr.draft_version
            })
            || self
                .stale_approval_banners
                .get(approval_id)
                .is_some_and(|b| b.version != appr.draft_version);
        if banner_mismatch {
            if self
                .conflict_notice
                .as_ref()
                .is_some_and(|c| &c.approval_id == approval_id)
            {
                self.conflict_notice = Some(ConflictNotice {
                    approval_id: approval_id.clone(),
                    server_version: appr.draft_version,
                    server_text: appr.detail.clone(),
                });
            }
            self.stale_approval_banners.insert(
                approval_id.clone(),
                ViewedApprovalSnapshot {
                    version: appr.draft_version,
                    detail: appr.detail,
                },
            );
            self.notice = Some(format!(
                "草稿在确认前已更新至 v{}，已刷新横幅，请先核对新内容后再确认",
                appr.draft_version
            ));
            return false;
        }

        self.viewed_approvals.insert(
            approval_id.clone(),
            ViewedApprovalSnapshot {
                version: appr.draft_version,
                detail: appr.detail.clone(),
            },
        );
        self.stale_approval_banners.remove(approval_id);
        if let Some(ob_id) = appr.outbox_id
            && let Some(ob) = self.session.store.outbox.get(&ob_id)
            && ob.draft_version == appr.draft_version
        {
            self.pending_save_syncs.remove(&ob_id);
            self.outbox_drafts.insert(
                ob_id,
                OutboxDraftBuffer {
                    base_version: ob.draft_version,
                    base_text: ob.text.clone(),
                    text: ob.text.clone(),
                },
            );
        }
        if self
            .conflict_notice
            .as_ref()
            .is_some_and(|c| &c.approval_id == approval_id)
        {
            self.conflict_notice = None;
        }
        self.notice = Some(format!(
            "已确认最新版草稿 v{}，可以继续审批",
            appr.draft_version
        ));
        true
    }

    /// Simulates an external draft edit on `outbox_id` WITHOUT pushing the durable update first.
    pub fn simulate_stale_conflict_on_outbox(&mut self, outbox_id: &OutboxId) {
        // Demo controls drive the in-memory hub; a live link has none.
        let Some(fake) = self.session.transport.fake_mut() else {
            return;
        };
        let _ = fake
            .hub
            .simulate_external_outbox_edit(outbox_id, "外部更新版本：周四 16:00 切换排班接口 v2。");
    }

    /// Simulates switching the main agent seat to the VPS fallback node (`claude-agent-acp`).
    pub fn simulate_seat_fallback(&mut self) {
        // Demo controls drive the in-memory hub; a live link has none.
        let Some(fake) = self.session.transport.fake_mut() else {
            return;
        };
        let frames = fake.hub.set_seat_state(
            SeatPhase::Active,
            AgentSlot::Fallback,
            Some(("node-vps-fallback", "VPS 兜底节点", false)),
            None,
            Vec::new(),
            vec!["local-notes/shift-private.md".to_owned()],
        );
        fake.push_server_frames(frames);
        let _ = self.poll_events();
        self.notice = Some("席位已切换至 VPS 兜底期（claude-agent-acp）".to_owned());
    }

    /// Simulates seat `Blocked` (no available fallback) -> seat lanes become read-only.
    pub fn simulate_seat_blocked(&mut self) {
        // Demo controls drive the in-memory hub; a live link has none.
        let Some(fake) = self.session.transport.fake_mut() else {
            return;
        };
        let frames = fake.hub.set_seat_state(
            SeatPhase::Blocked,
            AgentSlot::Primary,
            Some(("node-mac-main", "Mac 节点", true)),
            None,
            vec![SeatWait::PrimaryAgent, SeatWait::PreferredNode],
            Vec::new(),
        );
        fake.push_server_frames(frames);
        let _ = self.poll_events();
        self.notice = Some("席位受阻：等 agy / 等 Mac，主对话只读".to_owned());
    }

    /// Restores the main agent seat to preferred Mac primary (`agy`).
    pub fn simulate_seat_restore_primary(&mut self) {
        // Demo controls drive the in-memory hub; a live link has none.
        let Some(fake) = self.session.transport.fake_mut() else {
            return;
        };
        let frames = fake.hub.set_seat_state(
            SeatPhase::Active,
            AgentSlot::Primary,
            Some(("node-mac-main", "Mac 节点", true)),
            None,
            Vec::new(),
            Vec::new(),
        );
        fake.push_server_frames(frames);
        let _ = self.poll_events();
        self.notice = Some("席位已切回首选 Mac 节点（agy）".to_owned());
    }

    fn ensure_waiting_selection(&mut self) {
        let valid = self
            .selected_waiting_id
            .as_ref()
            .is_some_and(|sel| self.filtered_waiting().iter().any(|w| &w.id == sel));
        if !valid {
            self.selected_waiting_id = self.filtered_waiting().first().map(|w| w.id.clone());
        }
    }

    fn advance_uploads(&mut self, chunk_budget: &mut usize) -> bool {
        if self.active_uploads.is_empty() {
            return false;
        }
        let mut progressed = false;

        // Loop bounded by `chunk_budget` (`MAX_UPLOAD_CHUNKS_PER_POLL`) so no single `poll_events()`
        // call can run an entire large attachment synchronously on the UI thread (Round 4 #1 / N7).
        for _ in 0..=MAX_UPLOAD_CHUNKS_PER_POLL {
            let mut step_did_work = false;
            let outcomes = self.session.take_blob_put_outcomes();
            if !outcomes.is_empty() {
                step_did_work = true;
            }

            struct ReadyThreadUpload {
                lane: LaneId,
                text: String,
                refs: Vec<BlobRef>,
                attachments: Vec<AttachmentMeta>,
                skipped_empty: usize,
            }
            struct FailedThreadUpload {
                lane: LaneId,
                text: String,
                attachments: Vec<AttachmentMeta>,
                error: String,
            }

            let mut ready_to_send: Vec<ReadyThreadUpload> = Vec::new();
            let mut failed_uploads: Vec<FailedThreadUpload> = Vec::new();
            let mut remaining = Vec::with_capacity(self.active_uploads.len());

            for mut upload in std::mem::take(&mut self.active_uploads) {
                let mut outcome_error: Option<String> = None;

                // 1. Transition Spooling -> Streaming once background thread finishes.
                if let UploadStage::Spooling { rx, .. } = &upload.stage {
                    match rx.try_recv() {
                        Ok(Ok(blobs)) => {
                            upload.stage = UploadStage::Streaming {
                                blobs,
                                current_idx: 0,
                                reader: None,
                                awaiting_req_id: None,
                                completed_refs: Vec::new(),
                            };
                            step_did_work = true;
                        }
                        Ok(Err(err)) => {
                            outcome_error = Some(err);
                            step_did_work = true;
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            outcome_error = Some("后台附件准备线程意外中止".to_owned());
                            step_did_work = true;
                        }
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                }

                // 2. Apply any matching BlobPutOutcome (using server-returned `blob` and `complete`).
                if outcome_error.is_none()
                    && let UploadStage::Streaming {
                        current_idx,
                        reader,
                        awaiting_req_id,
                        completed_refs,
                        ..
                    } = &mut upload.stage
                    && let Some(req_id) = *awaiting_req_id
                {
                    for out in &outcomes {
                        match out {
                            BlobPutOutcome::Stored {
                                req_id: id,
                                blob,
                                complete,
                            } if *id == req_id => {
                                *awaiting_req_id = None;
                                if *complete {
                                    completed_refs.push(blob.clone());
                                    *current_idx += 1;
                                    *reader = None;
                                }
                                step_did_work = true;
                                break;
                            }
                            BlobPutOutcome::Failed { req_id: id, error } if *id == req_id => {
                                *awaiting_req_id = None;
                                outcome_error = Some(error.message.clone());
                                step_did_work = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                    let conn_state = self.session.connection.state();
                    let connection_lost =
                        matches!(conn_state, ConnectionState::Reconnecting { .. })
                            || conn_state.is_terminal();
                    if outcome_error.is_none() && awaiting_req_id.is_some() && connection_lost {
                        *awaiting_req_id = None;
                        outcome_error = Some("附件上传途中断开连接".to_owned());
                        step_did_work = true;
                    }
                }

                // 3. If idle in Streaming, either finalize ThreadSend or transmit next 64 KiB chunk
                //    (respecting per-poll `chunk_budget` so UI ticks stay responsive).
                let mut finished_refs: Option<Vec<BlobRef>> = None;
                if outcome_error.is_none()
                    && let UploadStage::Streaming {
                        blobs,
                        current_idx,
                        reader,
                        awaiting_req_id,
                        completed_refs,
                    } = &mut upload.stage
                    && awaiting_req_id.is_none()
                {
                    if *current_idx >= blobs.len() {
                        finished_refs = Some(std::mem::take(completed_refs));
                        step_did_work = true;
                    } else if *chunk_budget > 0 {
                        let blob = &blobs[*current_idx];
                        if reader.is_none() {
                            match blob.open_reader() {
                                Ok(r) => *reader = Some(r),
                                Err(err) => {
                                    outcome_error = Some(format!("打开临时附件分片失败：{err}"));
                                }
                            }
                        }
                        if outcome_error.is_none()
                            && let Some(r) = reader.as_mut()
                        {
                            match r.next_chunk() {
                                Ok(Some((offset, chunk))) => {
                                    let encoded = BASE64.encode(&chunk);
                                    match self.session.send_blob_chunk(
                                        blob.sha256.clone(),
                                        offset,
                                        blob.total,
                                        encoded,
                                    ) {
                                        Ok(req_id) => {
                                            *awaiting_req_id = Some(req_id);
                                            *chunk_budget = chunk_budget.saturating_sub(1);
                                            step_did_work = true;
                                        }
                                        Err(err) => {
                                            outcome_error = Some(err.to_string());
                                        }
                                    }
                                }
                                Ok(None) => {
                                    outcome_error =
                                        Some("附件已读完但主尚未确认 complete=true".to_owned());
                                }
                                Err(err) => {
                                    outcome_error = Some(format!("读取附件分片失败：{err}"));
                                }
                            }
                        }
                    }
                }

                if let Some(error) = outcome_error {
                    failed_uploads.push(FailedThreadUpload {
                        lane: upload.lane,
                        text: upload.text,
                        attachments: upload.attachments,
                        error,
                    });
                } else if let Some(refs) = finished_refs {
                    ready_to_send.push(ReadyThreadUpload {
                        lane: upload.lane,
                        text: upload.text,
                        refs,
                        attachments: upload.attachments,
                        skipped_empty: upload.skipped_empty,
                    });
                } else {
                    remaining.push(upload);
                }
            }
            self.active_uploads = remaining;

            for failed in failed_uploads {
                self.handle_failed_submission(
                    &failed.lane,
                    failed.text,
                    failed.attachments,
                    "附件上传失败",
                    failed.error,
                );
                step_did_work = true;
            }
            for ready in ready_to_send {
                self.notice = None;
                let _ = self.send_thread_message(
                    ready.lane,
                    ready.text,
                    ready.refs,
                    ready.attachments,
                    ready.skipped_empty,
                );
                step_did_work = true;
            }

            if step_did_work {
                progressed = true;
                let n = self.session.drive_to_idle().unwrap_or(0);
                if n == 0 && self.active_uploads.is_empty() {
                    break;
                }
                if *chunk_budget == 0 {
                    break;
                }
                if n == 0
                    && self.active_uploads.iter().all(|u| {
                        matches!(
                            &u.stage,
                            UploadStage::Spooling { .. }
                                | UploadStage::Streaming {
                                    awaiting_req_id: Some(_),
                                    ..
                                }
                        )
                    })
                {
                    break;
                }
            } else {
                break;
            }
        }
        progressed
    }

    fn handle_write_outcome(&mut self, outcome: WriteOutcome) {
        let op_id = match &outcome {
            WriteOutcome::Committed { op_id, .. }
            | WriteOutcome::AckedPendingStream { op_id, .. }
            | WriteOutcome::Failed { op_id, .. }
            | WriteOutcome::OutcomeUnknown { op_id, .. } => op_id.clone(),
        };
        let action = self.pending_actions.remove(&op_id);
        match outcome {
            WriteOutcome::Committed { ack, .. } | WriteOutcome::AckedPendingStream { ack, .. } => {
                match (action, ack.result) {
                    (
                        Some(PendingWriteAction::OpenCreatedThread),
                        WriteResult::ThreadCreated { lane },
                    ) => {
                        self.select_thread(lane);
                        self.notice = Some("已新建线程".to_owned());
                    }
                    (
                        Some(PendingWriteAction::OpenActionThread),
                        WriteResult::ActionStarted { lane },
                    ) => {
                        self.select_thread(lane);
                        self.notice = Some("动作已运行，输出已打开".to_owned());
                    }
                    (
                        Some(PendingWriteAction::OpenAddedProject),
                        WriteResult::ProjectAdded { project },
                    ) => {
                        self.open_project(project, ProjectTab::Threads);
                        self.notice = Some("已添加项目".to_owned());
                    }
                    (Some(PendingWriteAction::PatrolProject { project_id }), _) => {
                        let _ = self.session.load_project_status(project_id);
                        self.notice = Some("已完成巡检并刷新状态页".to_owned());
                    }
                    (Some(PendingWriteAction::SetThreadAgent { agent_id }), _) => {
                        self.notice = Some(match agent_id {
                            Some(id) => format!("当前线程已切换 agent 为 {id}"),
                            None => "当前线程已恢复角色默认 agent".to_owned(),
                        });
                    }
                    (Some(PendingWriteAction::StopRun), _) => {
                        self.notice = Some("已发送停止指令".to_owned());
                    }
                    (Some(PendingWriteAction::ResumeRun), _) => {
                        self.notice = Some("已继续当前线程".to_owned());
                    }
                    (
                        Some(PendingWriteAction::SaveOutboxEdit {
                            outbox_id,
                            base_version,
                            submitted_text,
                        }),
                        _,
                    ) => {
                        self.apply_saved_outbox_sync(
                            outbox_id,
                            base_version + 1,
                            submitted_text,
                            ack.seq,
                        );
                    }
                    (
                        Some(PendingWriteAction::PreflightOutbox {
                            outbox_id,
                            draft_version,
                            auto_approve_after_preflight,
                        }),
                        WriteResult::Preflight(pf),
                    ) => {
                        if pf.ok {
                            if let Some(aid) = auto_approve_after_preflight {
                                let store_matches =
                                    self.session.store.outbox.get(&outbox_id).is_some_and(|o| {
                                        o.draft_version == draft_version
                                            && o.content_hash == pf.content_hash
                                    });
                                if !store_matches {
                                    self.push_toast(
                                        "预检返回时草稿版本或哈希锁已变化，已阻断发出，请重新核对",
                                        ToastTone::Danger,
                                    );
                                } else if self.outbox_has_unsaved_edits(&outbox_id)
                                    || self.outbox_is_stale(&outbox_id)
                                {
                                    self.push_toast(
                                        "预检期间编辑框内容已改动，已取消自动发出",
                                        ToastTone::Danger,
                                    );
                                } else {
                                    self.decide_approval(
                                        aid,
                                        Decision::Approve { text: None },
                                        Some(draft_version),
                                    );
                                }
                            } else {
                                self.push_toast("预检通过，可批准发送", ToastTone::Positive);
                            }
                        } else if auto_approve_after_preflight.is_some() {
                            let reasons: Vec<String> = pf
                                .checks
                                .iter()
                                .filter(|c| !c.ok)
                                .map(|c| c.detail.clone().unwrap_or_else(|| c.name.clone()))
                                .collect();
                            let detail = if reasons.is_empty() {
                                "请查看检查项".to_owned()
                            } else {
                                reasons.join("；")
                            };
                            self.push_toast(
                                format!("预检未通过，已阻断发出：{detail}"),
                                ToastTone::Danger,
                            );
                        } else {
                            self.push_toast("预检未通过，请查看下方检查项", ToastTone::Danger);
                        }
                    }
                    (
                        Some(PendingWriteAction::AiReviseOutbox {
                            outbox_id,
                            base_version,
                        }),
                        result,
                    ) => {
                        self.outbox_ai_pending.remove(&outbox_id);
                        let expected_version = match result {
                            WriteResult::OutboxRevised { draft_version, .. } => draft_version,
                            _ => base_version + 1,
                        };
                        self.apply_ai_revised_outbox_sync(outbox_id, expected_version, ack.seq);
                    }
                    (Some(PendingWriteAction::SetProjectGroup { group }), _) => {
                        let msg = match group {
                            Some(g) => format!("项目分组已设为「{g}」"),
                            None => format!("项目已移入「{UNGROUPED_PROJECT_LABEL}」"),
                        };
                        self.push_toast(msg, ToastTone::Positive);
                    }
                    (Some(PendingWriteAction::RetryOutbox { outbox_id }), _) => {
                        let status = self.session.store.outbox.get(&outbox_id).map(|o| o.status);
                        self.notice = Some(match status {
                            Some(OutboxStatus::Sent) => "已发出".to_owned(),
                            Some(OutboxStatus::Sending) => "已提交重试，发送中".to_owned(),
                            Some(OutboxStatus::Failed) => "重试发送失败".to_owned(),
                            Some(OutboxStatus::Unknown) => {
                                "结果不明（unknown），请先核实对方是否收到".to_owned()
                            }
                            _ => "已提交重试，等待发送".to_owned(),
                        });
                    }
                    (
                        Some(PendingWriteAction::DecideApproval {
                            approval_id,
                            is_send_approve,
                        }),
                        _,
                    ) => {
                        self.conflict_notice = None;
                        self.stale_approval_banners.remove(&approval_id);
                        self.approval_reply_drafts.remove(&approval_id);
                        self.approval_reject_reasons.remove(&approval_id);
                        self.push_toast(
                            if is_send_approve {
                                "已批准，等待发送"
                            } else {
                                "已处理该卡"
                            },
                            ToastTone::Positive,
                        );
                    }
                    (
                        Some(PendingWriteAction::ShowInviteLink),
                        WriteResult::Invite { link, .. },
                    ) => {
                        self.generated_invite_link = Some(link.clone());
                        self.notice =
                            Some("已生成一次性配对链接（10 分钟有效，用一次作废）".to_owned());
                    }
                    (
                        Some(PendingWriteAction::ShowInviteLink),
                        WriteResult::InviteAlreadyIssued { .. },
                    ) => {
                        self.notice = Some("该邀请已签发过，请重新生成".to_owned());
                    }
                    (Some(PendingWriteAction::RemoveDevice), _) => {
                        self.notice = Some("已移除并吊销该设备".to_owned());
                    }
                    (Some(PendingWriteAction::SendMessage { .. }), _) => {}
                    _ => {}
                }
            }
            WriteOutcome::Failed { error, .. } => match action {
                Some(PendingWriteAction::SendMessage {
                    lane,
                    text,
                    attachments,
                }) => {
                    self.handle_failed_submission(
                        &lane,
                        text,
                        attachments,
                        "消息发送失败",
                        error.message,
                    );
                }
                Some(PendingWriteAction::PatrolProject { .. }) => {
                    self.notice = Some(format!("巡检失败：{}", error.message));
                }
                Some(PendingWriteAction::SaveOutboxEdit { .. }) => {
                    if error.code == ErrorCode::Conflict
                        && let Some(EntityView::Outbox(latest)) = error.latest
                    {
                        let ob_id = latest.id.clone();
                        let existing = self.session.store.outbox.get(&ob_id);
                        if should_apply_conflict_outbox(existing, &latest) {
                            self.session.store.outbox.insert(ob_id.clone(), latest);
                        }
                        let v = self
                            .session
                            .store
                            .outbox
                            .get(&ob_id)
                            .map(|o| o.draft_version)
                            .unwrap_or(0);
                        self.notice = Some(format!(
                            "草稿已被外部更新至 v{v}，未覆盖他人改动，请先加载最新版再编辑"
                        ));
                    } else {
                        self.notice = Some(error.message);
                    }
                }
                Some(PendingWriteAction::RetryOutbox { .. }) => {
                    if error.code == ErrorCode::Conflict
                        && let Some(EntityView::Outbox(latest)) = error.latest
                    {
                        let ob_id = latest.id.clone();
                        let existing = self.session.store.outbox.get(&ob_id);
                        if should_apply_conflict_outbox(existing, &latest) {
                            self.session.store.outbox.insert(ob_id.clone(), latest);
                        }
                        let v = self
                            .session
                            .store
                            .outbox
                            .get(&ob_id)
                            .map(|o| o.draft_version)
                            .unwrap_or(0);
                        self.notice = Some(format!(
                            "无法重试发送：草稿已变更为 v{v} 或尚未获批，请先查看最新版"
                        ));
                    } else {
                        self.notice = Some(error.message);
                    }
                }
                Some(PendingWriteAction::DecideApproval { .. }) => {
                    if error.code == ErrorCode::Conflict
                        && let Some(EntityView::Approval(latest)) = error.latest
                    {
                        let aid = latest.id.clone();
                        let existing = self.session.store.approvals.get(&aid);
                        if should_apply_conflict_approval(existing, &latest) {
                            self.session
                                .store
                                .approvals
                                .insert(aid.clone(), latest.clone());
                        }
                        let effective = self
                            .session
                            .store
                            .approvals
                            .get(&aid)
                            .cloned()
                            .unwrap_or(latest);
                        let status = effective.status;
                        if status != ApprovalStatus::Pending {
                            // N8: already decided elsewhere — do NOT treat as a draft-version drift.
                            if self
                                .conflict_notice
                                .as_ref()
                                .is_some_and(|c| c.approval_id == aid)
                            {
                                self.conflict_notice = None;
                            }
                            self.stale_approval_banners.remove(&aid);
                            self.session
                                .write_queue
                                .clear_failed_or_unknown_for_approval(&aid);
                            self.viewed_approvals.insert(
                                aid,
                                ViewedApprovalSnapshot {
                                    version: effective.draft_version,
                                    detail: effective.detail,
                                },
                            );
                            self.notice = Some(format!(
                                "该审批卡已在别处处理（当前状态：{}），无需重复操作",
                                format_approval_status(status)
                            ));
                        } else {
                            self.conflict_notice = Some(ConflictNotice {
                                approval_id: aid,
                                server_version: effective.draft_version,
                                server_text: effective.detail,
                            });
                            self.notice = Some("草稿已被外部更新，请先确认最新版后再批".to_owned());
                        }
                    } else {
                        self.notice = Some(error.message);
                    }
                }
                Some(PendingWriteAction::PreflightOutbox { .. }) => {
                    if error.code == ErrorCode::Conflict
                        && let Some(EntityView::Outbox(latest)) = error.latest
                    {
                        let ob_id = latest.id.clone();
                        let existing = self.session.store.outbox.get(&ob_id);
                        if should_apply_conflict_outbox(existing, &latest) {
                            self.session.store.outbox.insert(ob_id.clone(), latest);
                        }
                        let v = self
                            .session
                            .store
                            .outbox
                            .get(&ob_id)
                            .map(|o| o.draft_version)
                            .unwrap_or(0);
                        self.push_toast(
                            format!("预检失败：草稿已被外部更新至 v{v}，请先加载最新版"),
                            ToastTone::Danger,
                        );
                    } else {
                        self.push_toast(format!("预检失败：{}", error.message), ToastTone::Danger);
                    }
                }
                Some(PendingWriteAction::AiReviseOutbox { outbox_id, .. }) => {
                    self.outbox_ai_pending.remove(&outbox_id);
                    if error.code == ErrorCode::Conflict
                        && let Some(EntityView::Outbox(latest)) = error.latest
                    {
                        let ob_id = latest.id.clone();
                        let existing = self.session.store.outbox.get(&ob_id);
                        if should_apply_conflict_outbox(existing, &latest) {
                            self.session.store.outbox.insert(ob_id.clone(), latest);
                        }
                        let v = self
                            .session
                            .store
                            .outbox
                            .get(&ob_id)
                            .map(|o| o.draft_version)
                            .unwrap_or(0);
                        self.push_toast(
                            format!("AI 改稿冲突：草稿已被外部更新至 v{v}，请先加载最新版"),
                            ToastTone::Danger,
                        );
                    } else {
                        self.push_toast(
                            format!("AI 改稿失败：{}", error.message),
                            ToastTone::Danger,
                        );
                    }
                }
                Some(PendingWriteAction::SetProjectGroup { .. }) => {
                    self.push_toast(
                        format!("设置项目分组失败：{}", error.message),
                        ToastTone::Danger,
                    );
                }
                Some(PendingWriteAction::RemoveDevice) => {
                    self.notice = Some(format!("移除设备失败：{}", error.message));
                }
                _ => {
                    self.notice = Some(error.message);
                }
            },
            WriteOutcome::OutcomeUnknown { message, .. } => {
                if let Some(PendingWriteAction::AiReviseOutbox { outbox_id, .. }) = action {
                    self.outbox_ai_pending.remove(&outbox_id);
                }
                self.push_toast(message, ToastTone::Danger);
            }
        }
    }

    /// Reconciles an acknowledged `OutboxEdit` reply against `self.session.store` (N1 + N4):
    /// - Syncs editor buffer & viewed approval snapshot ONLY when `store.draft_version == expected`
    ///   AND `store.text == submitted_text`.
    /// - When `store.draft_version < expected` (reply arrived before Durable in split mode),
    ///   preserves the editor buffer and defers reconciliation until Durable catches up.
    /// - When `store` already holds someone else's newer draft (e.g. v3), leaves the buffer intact
    ///   so the stale-version banner triggers instead of adopting another user's draft.
    fn apply_saved_outbox_sync(
        &mut self,
        outbox_id: OutboxId,
        expected_version: u32,
        submitted_text: String,
        ack_seq: Seq,
    ) {
        let Some(ob) = self.session.store.outbox.get(&outbox_id).cloned() else {
            return;
        };
        if ob.draft_version == expected_version && ob.text == submitted_text {
            self.pending_save_syncs.remove(&outbox_id);
            let next_text = self
                .outbox_drafts
                .get(&outbox_id)
                .map(|b| b.text.clone())
                .filter(|cur| cur != &submitted_text)
                .unwrap_or_else(|| submitted_text.clone());
            self.outbox_drafts.insert(
                outbox_id,
                OutboxDraftBuffer {
                    base_version: expected_version,
                    base_text: submitted_text.clone(),
                    text: next_text,
                },
            );
            if let Some(aid) = ob.approval_id
                && let Some(appr) = self.session.store.approvals.get(&aid)
                && appr.draft_version == expected_version
                && appr.detail == submitted_text
            {
                self.viewed_approvals.insert(
                    aid,
                    ViewedApprovalSnapshot {
                        version: appr.draft_version,
                        detail: appr.detail.clone(),
                    },
                );
            }
            self.notice = Some("已保存改稿并重算哈希，请重新预检".to_owned());
        } else if ob.draft_version < expected_version {
            // N4: reply arrived ahead of Durable — keep editor buffer intact until Durable arrives!
            self.pending_save_syncs.insert(
                outbox_id,
                PendingSaveSync {
                    expected_version,
                    submitted_text,
                    ack_seq,
                },
            );
            self.notice = Some("已保存改稿，等待状态同步…".to_owned());
        } else {
            // N1: someone else updated the draft (e.g. v3) — never adopt their draft as ours!
            self.pending_save_syncs.remove(&outbox_id);
            self.notice = Some(format!(
                "草稿已被外部更新至 v{}，已保留你的编辑内容，请先查看最新版",
                ob.draft_version
            ));
        }
    }

    fn resolve_pending_save_syncs(&mut self) -> bool {
        if self.pending_save_syncs.is_empty() {
            return false;
        }
        let store_seq = self.session.store.last_seq;
        let ready_ids: Vec<OutboxId> = self
            .pending_save_syncs
            .iter()
            .filter(|(ob_id, sync)| {
                store_seq >= sync.ack_seq
                    || self
                        .session
                        .store
                        .outbox
                        .get(*ob_id)
                        .is_some_and(|o| o.draft_version >= sync.expected_version)
            })
            .map(|(id, _)| id.clone())
            .collect();
        if ready_ids.is_empty() {
            return false;
        }
        for ob_id in ready_ids {
            if let Some(sync) = self.pending_save_syncs.remove(&ob_id) {
                self.apply_saved_outbox_sync(
                    ob_id,
                    sync.expected_version,
                    sync.submitted_text,
                    sync.ack_seq,
                );
            }
        }
        true
    }

    fn apply_ai_revised_outbox_sync(
        &mut self,
        outbox_id: OutboxId,
        expected_version: u32,
        ack_seq: Seq,
    ) {
        let Some(ob) = self.session.store.outbox.get(&outbox_id).cloned() else {
            return;
        };
        if ob.draft_version == expected_version {
            self.pending_ai_revise_syncs.remove(&outbox_id);
            self.outbox_drafts.insert(
                outbox_id.clone(),
                OutboxDraftBuffer {
                    base_version: ob.draft_version,
                    base_text: ob.text.clone(),
                    text: ob.text.clone(),
                },
            );
            self.outbox_ai_instructions.remove(&outbox_id);
            if let Some(aid) = ob.approval_id
                && let Some(appr) = self.session.store.approvals.get(&aid)
                && appr.draft_version == expected_version
            {
                self.viewed_approvals.insert(
                    aid.clone(),
                    ViewedApprovalSnapshot {
                        version: appr.draft_version,
                        detail: appr.detail.clone(),
                    },
                );
                self.stale_approval_banners.remove(&aid);
            }
            self.push_toast(
                format!("AI 已完成改稿（v{expected_version}），请核对后发出"),
                ToastTone::Positive,
            );
        } else if ob.draft_version < expected_version {
            self.pending_ai_revise_syncs.insert(
                outbox_id,
                PendingAiReviseSync {
                    expected_version,
                    ack_seq,
                },
            );
            self.push_toast("AI 改稿已完成，等待状态同步…", ToastTone::Pending);
        } else {
            self.pending_ai_revise_syncs.remove(&outbox_id);
            self.push_toast(
                format!(
                    "草稿已被外部更新至 v{}，请先加载最新版核对",
                    ob.draft_version
                ),
                ToastTone::Neutral,
            );
        }
    }

    fn resolve_pending_ai_revise_syncs(&mut self) -> bool {
        if self.pending_ai_revise_syncs.is_empty() {
            return false;
        }
        let store_seq = self.session.store.last_seq;
        let ready_ids: Vec<OutboxId> = self
            .pending_ai_revise_syncs
            .iter()
            .filter(|(ob_id, sync)| {
                store_seq >= sync.ack_seq
                    || self
                        .session
                        .store
                        .outbox
                        .get(*ob_id)
                        .is_some_and(|o| o.draft_version >= sync.expected_version)
            })
            .map(|(id, _)| id.clone())
            .collect();
        if ready_ids.is_empty() {
            return false;
        }
        for ob_id in ready_ids {
            if let Some(sync) = self.pending_ai_revise_syncs.remove(&ob_id) {
                self.apply_ai_revised_outbox_sync(ob_id, sync.expected_version, sync.ack_seq);
            }
        }
        true
    }

    fn load_attachments_into_composer(&mut self, attachments: Vec<AttachmentMeta>) {
        self.composer.attachments.clear();
        for att in attachments {
            if let Some(path) = att.path {
                self.composer
                    .add_attachment_from_path(att.name, att.mime, path);
            } else {
                self.composer.add_attachment_with_bytes(
                    att.name,
                    att.mime,
                    att.size_bytes,
                    att.bytes,
                );
            }
        }
    }

    fn restore_into_active_composer_exact(
        &mut self,
        lane: &LaneId,
        text: String,
        attachments: Vec<AttachmentMeta>,
    ) {
        self.composer.set_draft(text.clone());
        self.load_attachments_into_composer(attachments);
        self.session.store.set_draft(lane.clone(), text);
        if self.composer.attachments.is_empty() {
            self.draft_attachments.remove(lane);
        } else {
            self.draft_attachments
                .insert(lane.clone(), self.composer.attachments.clone());
        }
    }

    fn record_failed_unsent(
        &mut self,
        lane: LaneId,
        text: String,
        attachments: Vec<AttachmentMeta>,
        error: String,
    ) {
        let id = self.next_unsent_id;
        self.next_unsent_id += 1;
        self.failed_unsent_by_lane
            .entry(lane.clone())
            .or_default()
            .push(FailedUnsentMessage {
                id,
                lane,
                text,
                attachments,
                error,
            });
    }

    /// Handles a failed attachment upload or `ThreadSend` (Round 4 #3):
    /// - If the user is still on `lane` AND the composer is completely empty (no text and no
    ///   attachments), restores both text and attachments into the active composer.
    /// - If the user switched to another thread OR has already started composing a new message,
    ///   preserves the failed payload as a standalone `FailedUnsentMessage` in `lane` without
    ///   overwriting drafts or mixing attachments into the current input, and writes a factual notice.
    fn handle_failed_submission(
        &mut self,
        lane: &LaneId,
        text: String,
        attachments: Vec<AttachmentMeta>,
        kind_label: &str,
        error: String,
    ) {
        let same_lane = &self.active_lane == lane;
        let composer_empty = self.composer.draft.is_empty() && self.composer.attachments.is_empty();
        if same_lane && composer_empty {
            self.restore_into_active_composer_exact(lane, text, attachments);
            self.notice = Some(format!("{kind_label}，已恢复到当前输入框：{error}"));
            return;
        }
        self.record_failed_unsent(lane.clone(), text, attachments, error.clone());
        if !same_lane {
            let thread_name = self
                .session
                .store
                .threads
                .get(lane)
                .and_then(|t| t.title.as_deref())
                .unwrap_or(&lane.0);
            self.notice = Some(format!(
                "线程「{thread_name}」{kind_label}（{error}），已保留为该线程的「未发出」条目，可切回重发或放弃"
            ));
        } else {
            self.notice = Some(format!(
                "{kind_label}（{error}），因当前输入框已有新内容，已单独保留为「未发出」条目，可重发或放弃"
            ));
        }
    }

    fn sync_selected_diff_file(&mut self) {
        let diffs = self.active_lane_diffs();
        let valid = self
            .selected_diff_file
            .as_ref()
            .is_some_and(|sel| diffs.iter().any(|d| &d.path == sel));
        if !valid {
            self.selected_diff_file = diffs.first().map(|d| d.path.clone());
        }
    }

    fn execute_action_now(&mut self, project_id: ProjectId, action_id: ActionId) {
        if let Ok(op_id) = self.session.send_command(Command::ActionRun {
            project: project_id,
            action: action_id,
        }) {
            self.pending_actions
                .insert(op_id, PendingWriteAction::OpenActionThread);
            self.poll_events();
        }
    }

    fn save_active_draft(&mut self) {
        if self.is_unpaired() {
            return;
        }
        self.session
            .store
            .set_draft(self.active_lane.clone(), self.composer.draft.clone());
        if self.composer.attachments.is_empty() {
            self.draft_attachments.remove(&self.active_lane);
        } else {
            self.draft_attachments
                .insert(self.active_lane.clone(), self.composer.attachments.clone());
        }
    }

    fn switch_active_lane(&mut self, lane: LaneId) {
        self.active_lane = lane.clone();
        if self
            .session
            .store
            .threads
            .get(&lane)
            .is_some_and(|t| t.project_id.is_some())
            && !self.open_threads.contains(&lane)
        {
            self.open_threads.push(lane.clone());
        }
        let restored = self.session.store.draft_for_lane(&lane).to_owned();
        self.composer.set_draft(restored);
        let restored_atts = self
            .draft_attachments
            .get(&lane)
            .cloned()
            .unwrap_or_default();
        self.load_attachments_into_composer(restored_atts);
        self.composer.set_composition(false, "");
        let _ = self.session.load_thread(lane.clone());
        let _ = self.session.load_diff(lane.clone());
        let _ = self.session.load_progress(lane);
        self.sync_selected_diff_file();
    }
}

fn now_ms() -> TsMs {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn normalized_group_label(group: Option<&str>) -> &str {
    group
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNGROUPED_PROJECT_LABEL)
}

fn is_valid_sha256_hex(raw: &str) -> bool {
    raw.len() == 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn summary_has_blocker_hint(summary: &str) -> bool {
    let sanitized = summary
        .replace("无卡点", "")
        .replace("没有卡点", "")
        .replace("暂无卡点", "")
        .replace("0 个卡点", "")
        .replace("0个卡点", "")
        .replace("无阻塞", "")
        .replace("没有阻塞", "")
        .replace("暂无阻塞", "")
        .replace("0 个阻塞", "")
        .replace("0个阻塞", "");
    let lower = sanitized.to_lowercase();
    [
        "卡点",
        "阻塞",
        "失败",
        "报错",
        "告警",
        "异常",
        "待拍板",
        "blocker",
        "failed",
        "error",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn has_html_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"))
}

/// Safely loads a standalone local `.html` / `.htm` file for in-app right-hand `活页` WebView
/// rendering (D26):
/// - Rejects URL schemes, UNC/device paths, relative paths, control chars, and `..` traversal.
/// - Requires `.html` / `.htm` extension on BOTH the raw path and canonicalized target (blocks
///   symlinks pointing at sensitive config/key/db files).
/// - Requires a regular file (`is_file()`) and caps reads at [`MAX_HTML_PREVIEW_BYTES`] (2 MiB).
/// - Returns raw UTF-8 HTML verbatim with zero JS bridge injection.
fn read_local_html_preview(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.chars().any(char::is_control) {
        return Err("HTML 路径非法（不能为空、以 `-` 开头或包含控制字符）".to_owned());
    }
    if platform::has_url_scheme(trimmed) || platform::is_rejected_unc_path(trimmed) {
        return Err("仅允许预览本地常规 HTML 文件，不支持 URL 或网络共享路径".to_owned());
    }
    let raw_path = Path::new(trimmed);
    if !raw_path.is_absolute() {
        return Err(format!("本地 HTML 产物路径必须是绝对路径：{trimmed}"));
    }
    if raw_path
        .components()
        .any(|c| matches!(c, PathComponent::ParentDir))
    {
        return Err("路径包含越界父目录段（..），已拒绝读取".to_owned());
    }
    if !has_html_extension(raw_path) {
        return Err("仅允许预览 .html / .htm 常规文件，已拒绝读取非 HTML 或敏感文件".to_owned());
    }
    let sym_meta = std::fs::symlink_metadata(raw_path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            format!("本地 HTML 文件不存在：{trimmed}")
        } else {
            format!("无法访问本地 HTML 文件：{err}")
        }
    })?;
    if sym_meta.is_dir() {
        return Err("目标路径是目录而非常规 HTML 文件，已拒绝读取".to_owned());
    }

    let canonical = std::fs::canonicalize(raw_path)
        .map_err(|err| format!("无法解析本地 HTML 文件真实路径：{err}"))?;
    let canonical_str = canonical.to_string_lossy();
    if platform::is_rejected_unc_path(&canonical_str) {
        return Err("解析后的目标位于网络共享路径，已拒绝读取".to_owned());
    }
    if !has_html_extension(&canonical) {
        return Err("符号链接指向非 .html / .htm 文件，已拒绝读取敏感文件".to_owned());
    }

    let file =
        std::fs::File::open(&canonical).map_err(|err| format!("无法打开 HTML 文件：{err}"))?;
    let meta = file
        .metadata()
        .map_err(|err| format!("无法读取 HTML 文件元数据：{err}"))?;
    if meta.is_dir() {
        return Err("目标路径是目录而非常规 HTML 文件，已拒绝读取".to_owned());
    }
    if !meta.is_file() {
        return Err("目标路径不是常规文件，已拒绝读取".to_owned());
    }
    if meta.len() > MAX_HTML_PREVIEW_BYTES {
        return Err(format!(
            "HTML 文件大小 {} 字节超过 2 MiB 预览上限，请改用系统浏览器打开",
            meta.len()
        ));
    }

    let mut buf = Vec::with_capacity((meta.len() as usize).min(MAX_HTML_PREVIEW_BYTES as usize));
    file.take(MAX_HTML_PREVIEW_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|err| format!("读取 HTML 文件失败：{err}"))?;
    if (buf.len() as u64) > MAX_HTML_PREVIEW_BYTES {
        return Err("HTML 文件超过 2 MiB 预览上限，请改用系统浏览器打开".to_owned());
    }
    String::from_utf8(buf).map_err(|_| "HTML 文件不是有效的 UTF-8 编码，无法在活页预览".to_owned())
}

// ---------------------------------------------------------------- Plain factual display formatters

const fn outbox_is_final(status: OutboxStatus) -> bool {
    matches!(
        status,
        OutboxStatus::Sent | OutboxStatus::Rejected | OutboxStatus::Invalidated
    )
}

const fn outbox_status_rank(status: OutboxStatus) -> u8 {
    match status {
        OutboxStatus::QueuedUnsent => 0,
        OutboxStatus::Approved => 1,
        OutboxStatus::Sending => 2,
        OutboxStatus::Failed
        | OutboxStatus::AwaitingAuth
        | OutboxStatus::Expired
        | OutboxStatus::Unknown => 3,
        OutboxStatus::Sent | OutboxStatus::Rejected | OutboxStatus::Invalidated => 4,
    }
}

/// Returns `true` iff a `Conflict` reply's `latest` outbox view is strictly newer than `existing`
/// by `draft_version`, or on the same `draft_version` advances lifecycle progression without ever
/// regressing a terminal or later-attempt state (Round 4 #7).
fn should_apply_conflict_outbox(existing: Option<&OutboxView>, latest: &OutboxView) -> bool {
    let Some(cur) = existing else {
        return true;
    };
    if latest.draft_version != cur.draft_version {
        return latest.draft_version > cur.draft_version;
    }
    if outbox_is_final(cur.status) {
        return false;
    }
    if outbox_is_final(latest.status) {
        return true;
    }
    (latest.attempts, outbox_status_rank(latest.status))
        > (cur.attempts, outbox_status_rank(cur.status))
}

const fn approval_status_rank(status: ApprovalStatus) -> u8 {
    match status {
        ApprovalStatus::Pending => 0,
        ApprovalStatus::Approved
        | ApprovalStatus::Rejected
        | ApprovalStatus::Expired
        | ApprovalStatus::Superseded
        | ApprovalStatus::Invalidated
        | ApprovalStatus::Voided => 1,
    }
}

/// Returns `true` iff a `Conflict` reply's `latest` approval view is strictly newer than `existing`
/// by `draft_version`, or on the same `draft_version` advances from `Pending` to a decided state
/// (never regressing a decided approval back to `Pending`, Round 4 #7).
fn should_apply_conflict_approval(existing: Option<&ApprovalView>, latest: &ApprovalView) -> bool {
    let Some(cur) = existing else {
        return true;
    };
    if latest.draft_version != cur.draft_version {
        return latest.draft_version > cur.draft_version;
    }
    approval_status_rank(latest.status) > approval_status_rank(cur.status)
}

/// Short factual summary of the main agent seat for the persistent header/sidebar badge.
pub fn format_seat_badge(seat: Option<&SeatView>) -> String {
    let Some(s) = seat else {
        return "席位未知".to_owned();
    };
    let host = s.holder_name.as_deref().unwrap_or("无节点");
    let slot = match s.slot {
        AgentSlot::Primary => "主",
        AgentSlot::Fallback => "兜底",
    };
    match s.phase {
        SeatPhase::Active => format!("{host} · {slot} {}", s.agent.agent),
        SeatPhase::Draining => format!("{host} · 切换中"),
        SeatPhase::Blocked => format!("{host} · 受阻"),
        SeatPhase::Vacant => "无在线节点".to_owned(),
    }
}

pub fn format_patrol_status(status: PatrolStatus) -> &'static str {
    match status {
        PatrolStatus::Never => "未巡检",
        PatrolStatus::Running => "巡检中",
        PatrolStatus::Ok => "正常",
        PatrolStatus::Failed => "失败",
    }
}

pub fn format_thread_status(status: ThreadStatus) -> &'static str {
    match status {
        ThreadStatus::Idle => "空闲",
        ThreadStatus::Queued => "排队",
        ThreadStatus::Running => "运行中",
        ThreadStatus::Waiting => "等你",
        ThreadStatus::Interrupted => "已中断",
        ThreadStatus::Archived => "已归档",
    }
}

pub fn format_action_node(sel: &ActionNodeSel) -> String {
    match sel {
        ActionNodeSel::Keyword(ActionNodeKeyword::Seat) => "跟随席位".to_owned(),
        ActionNodeSel::Keyword(ActionNodeKeyword::Any) => "任一在线节点".to_owned(),
        ActionNodeSel::Named(n) => format!("节点 {}", n.node),
    }
}

pub fn format_channel(ch: ChannelKind) -> &'static str {
    match ch {
        ChannelKind::FeishuChat => "飞书群",
        ChannelKind::FeishuDm => "飞书私聊",
        ChannelKind::Email => "邮件",
        ChannelKind::GithubComment => "GitHub 评论",
        ChannelKind::GitlabComment => "GitLab 评论",
    }
}

pub fn format_identity(id: Identity) -> &'static str {
    match id {
        Identity::Owner => "以我名义",
        Identity::Bot => "机器人名义",
    }
}

pub fn format_outbox_status(status: OutboxStatus) -> &'static str {
    match status {
        OutboxStatus::QueuedUnsent => "待确认",
        OutboxStatus::Approved => "已批待发",
        OutboxStatus::Rejected => "已拒绝",
        OutboxStatus::Sending => "发送中",
        OutboxStatus::Sent => "已发出",
        OutboxStatus::Failed => "发送失败",
        OutboxStatus::AwaitingAuth => "等待授权",
        OutboxStatus::Expired => "已过期",
        OutboxStatus::Unknown => "结果不明（可能已发出）",
        OutboxStatus::Invalidated => "已失效",
    }
}

pub fn format_waiting_kind(kind: WaitingKind) -> &'static str {
    match kind {
        WaitingKind::Approval => "审批",
        WaitingKind::Glance => "看一眼",
        WaitingKind::Ask => "问我",
        WaitingKind::OutboxConfirm => "外发确认",
        WaitingKind::AwaitingAuth => "等待授权",
        WaitingKind::ReviewVerdict => "复核结论",
        WaitingKind::NotInstalled => "还没装上",
        WaitingKind::NeedsYou => "等你介入",
        WaitingKind::SeatAlert => "席位告警",
    }
}

pub fn format_seat_phase(phase: SeatPhase) -> &'static str {
    match phase {
        SeatPhase::Vacant => "空置",
        SeatPhase::Active => "运行中",
        SeatPhase::Draining => "切换中",
        SeatPhase::Blocked => "受阻（只读）",
    }
}

pub fn format_seat_wait(wait: SeatWait) -> &'static str {
    match wait {
        SeatWait::PreferredNode => "等 Mac",
        SeatWait::PrimaryAgent => "等 agy",
    }
}

pub fn format_component_state(state: ComponentState) -> &'static str {
    match state {
        ComponentState::Ok => "正常",
        ComponentState::Degraded => "降级",
        ComponentState::Down => "不可用",
        ComponentState::Unknown => "未知",
    }
}

pub fn format_review_verdict(verdict: Option<ReviewVerdict>) -> &'static str {
    match verdict {
        Some(ReviewVerdict::Ok) => "无问题",
        Some(ReviewVerdict::Issues) => "发现问题",
        None => "进行中",
    }
}

pub fn format_approval_status(status: ApprovalStatus) -> &'static str {
    match status {
        ApprovalStatus::Pending => "待处理",
        ApprovalStatus::Approved => "已批准",
        ApprovalStatus::Rejected => "已拒绝",
        ApprovalStatus::Expired => "已过期",
        ApprovalStatus::Superseded => "已替代",
        ApprovalStatus::Invalidated => "已失效",
        ApprovalStatus::Voided => "已作废",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_hub::DEMO_HUB_STATIC_PUB;
    use tempfile::TempDir;

    #[test]
    fn switching_threads_preserves_per_lane_composer_drafts() {
        let mut app = DesktopAppState::new_connected_demo();
        app.composer.set_draft("主对话未发草稿");
        app.composer.add_attachment_with_bytes(
            "main-note.png".to_owned(),
            "image/png".to_owned(),
            4,
            vec![1, 2, 3, 4],
        );
        app.open_project(ProjectId::from("proj-harbor-roster"), ProjectTab::Threads);
        assert!(app.composer.draft.is_empty());
        assert!(app.composer.attachments.is_empty());

        app.composer.set_draft("项目线程草稿");
        app.composer.add_attachment_with_bytes(
            "proj-spec.bin".to_owned(),
            "application/octet-stream".to_owned(),
            3,
            vec![9, 8, 7],
        );
        app.open_main_chat();
        assert_eq!(app.composer.draft, "主对话未发草稿");
        assert_eq!(app.composer.attachments.len(), 1);
        assert_eq!(app.composer.attachments[0].name, "main-note.png");

        app.open_project(ProjectId::from("proj-harbor-roster"), ProjectTab::Threads);
        assert_eq!(app.composer.draft, "项目线程草稿");
        assert_eq!(app.composer.attachments.len(), 1);
        assert_eq!(app.composer.attachments[0].name, "proj-spec.bin");
    }

    #[test]
    fn confirm_action_waits_for_confirmation_before_creating_action_thread() {
        let mut app = DesktopAppState::new_connected_demo();
        let pid = ProjectId::from("proj-harbor-roster");
        app.open_project(pid.clone(), ProjectTab::Actions);

        let before_threads = app.session.store.threads.len();
        app.request_action(pid.clone(), ActionId::from("sync-docs"));
        assert!(app.confirming_action.is_some());
        assert_eq!(app.session.store.threads.len(), before_threads);

        app.confirm_pending_action();
        assert!(app.confirming_action.is_none());
        assert_eq!(app.session.store.threads.len(), before_threads + 1);
        assert_eq!(
            app.route,
            DesktopRoute::Project {
                project_id: pid,
                tab: ProjectTab::Threads
            }
        );
    }

    #[test]
    fn deferred_thread_create_navigates_when_late_reply_arrives() {
        let mut app = DesktopAppState::new_connected_demo();
        let pid = ProjectId::from("proj-harbor-roster");
        app.open_project(pid, ProjectTab::Threads);
        let original_lane = app.active_lane.clone();

        app.session.transport.expect_fake().set_deferred(true);
        assert!(
            app.create_thread_in_active_project(Some("异步新线程".to_owned()))
                .is_none()
        );
        assert_eq!(app.active_lane, original_lane);

        app.session.transport.expect_fake().deliver_all();
        assert!(app.poll_events());
        assert_ne!(app.active_lane, original_lane);
        assert_eq!(
            app.active_thread().and_then(|t| t.title.as_deref()),
            Some("异步新线程")
        );
    }

    #[test]
    fn deferred_pair_invite_shows_link_when_late_reply_arrives() {
        let mut app = DesktopAppState::new_connected_demo();
        app.session.transport.expect_fake().set_deferred(true);
        app.generate_pair_invite();
        assert!(app.generated_invite_link.is_none());

        app.session.transport.expect_fake().deliver_all();
        assert!(app.poll_events());
        assert!(
            app.generated_invite_link
                .as_ref()
                .map(|l| l.0.as_str())
                .is_some_and(|l| l.contains(DEMO_HUB_ID) && l.contains("&pub="))
        );
    }

    #[test]
    fn submit_composer_uploads_real_blob_attachments_and_restores_draft_on_failure() {
        let mut app = DesktopAppState::new_connected_demo();
        let payload = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A];
        app.composer.add_attachment_with_bytes(
            "shot.png".to_owned(),
            "image/png".to_owned(),
            payload.len() as u64,
            payload,
        );
        assert!(app.submit_composer());
        for _ in 0..200 {
            app.poll_events();
            if !app.has_active_uploads() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!app.has_active_uploads());
        let user_item = app
            .session
            .store
            .items_for_lane(&LaneId::from("console:main"))
            .iter()
            .rev()
            .find(|i| i.kind == ut_protocol::api::views::ItemKind::User)
            .expect("user item");
        assert_eq!(user_item.attachments.len(), 1);
        assert!(user_item.attachments[0].0.starts_with("blob:"));

        let _ = app.session.transport.expect_fake().hub.set_seat_state(
            SeatPhase::Blocked,
            AgentSlot::Primary,
            Some(("node-mac-main", "Mac 节点", true)),
            None,
            vec![SeatWait::PrimaryAgent],
            Vec::new(),
        );
        app.composer.set_draft("发送失败必须保留的文字");
        assert!(!app.submit_composer());
        assert_eq!(app.composer.draft, "发送失败必须保留的文字");
        assert!(app.notice.as_deref().is_some_and(|n| n.contains("只读")));
    }

    /// Regression N7 + Round 4 #1: a >= 4 MiB file attachment MUST spool & hash off the UI thread,
    /// NEVER enter `WriteQueue` or `cache.json`, bound the chunks advanced per `poll_events()` call
    /// (verified deterministically with zero flaky wall-clock thresholds), and only emit `ThreadSend`
    /// after `WriteResult::BlobStored { complete: true }`.
    #[test]
    fn large_4mib_attachment_streams_off_ui_thread_never_bloats_cache_and_waits_for_complete_n7() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let cache = crate::store::HubCacheStore::new(dir.path().join("cache"));
        let transport = FakeHubTransport::demo();
        let hub_id = transport.hub.hub_id.clone();
        let profile = crate::connection::HubProfile {
            hub_id: hub_id.clone(),
            label: "N7 测试主".to_owned(),
            kind: crate::HubProfileKind::LocalSelfHosted,
            endpoint: crate::connection::HubEndpoint::Loopback {
                url: "ws://127.0.0.1:7840/v1/api".to_owned(),
            },
            device_id: Some(DeviceId::from("dev-desktop-main")),
        };
        let mut session = ClientSession::new(
            profile,
            crate::session::default_desktop_version(),
            DesktopTransport::from(transport),
            Some(cache.clone()),
        );
        session.connect_and_bootstrap().expect("connect");

        let mut app = DesktopAppState::new_connected_demo();
        app.session = session;
        app.active_lane = LaneId::from("console:main");

        // Write a real 4 MiB + 321 bytes file on disk (65 x 64 KiB chunks).
        let file_path = dir.path().join("large-4mib.bin");
        let total_size = 4 * 1024 * 1024 + 321;
        let raw: Vec<u8> = (0..total_size).map(|i| (i % 251) as u8).collect();
        std::fs::write(&file_path, &raw).expect("write 4 MiB file");

        app.composer.add_attachment_from_path(
            "large-4mib.bin".to_owned(),
            "application/octet-stream".to_owned(),
            file_path,
        );
        app.composer.set_draft("请查收 4 MiB 日志包");

        // Enable deferred transport so we deterministically verify off-UI-thread spooling and
        // per-poll chunk pacing without any machine-speed / wall-clock assertions.
        app.session.transport.expect_fake().set_deferred(true);
        assert!(app.submit_composer());
        assert!(app.has_active_uploads());
        // Spooling happens on a background thread, so zero BlobPut frames were sent synchronously.
        assert_eq!(
            app.session.transport.expect_fake().pending_outbound_count(),
            0
        );

        // Wait for the background spool thread to finish and enqueue chunk 1 only.
        for _ in 0..20_000 {
            app.poll_events();
            if app.session.transport.expect_fake().pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(
            app.session.transport.expect_fake().pending_outbound_count(),
            1,
            "first poll after spool must enqueue only chunk 1, never all 65 chunks"
        );
        assert!(app.session.transport.expect_fake().hub.blobs.is_empty());

        // Deliver chunk 1 (complete=false) -> poll advances only to chunk 2; blob still incomplete.
        assert!(app.session.transport.expect_fake().deliver_next());
        assert!(app.poll_events());
        assert!(app.has_active_uploads());
        assert_eq!(
            app.session.transport.expect_fake().pending_outbound_count(),
            1
        );
        assert!(app.session.transport.expect_fake().hub.blobs.is_empty());

        // Deliver chunk 2 and switch to immediate delivery to verify the per-poll chunk budget
        // (`MAX_UPLOAD_CHUNKS_PER_POLL`): remaining 63 chunks MUST span multiple poll_events() calls.
        assert!(app.session.transport.expect_fake().deliver_next());
        app.session.transport.expect_fake().set_deferred(false);
        let mut streaming_polls = 0usize;
        while app.has_active_uploads() {
            assert!(
                streaming_polls < 1000,
                "4 MiB streaming did not finish within 1000 bounded polls"
            );
            assert!(app.poll_events());
            streaming_polls += 1;
        }
        // Remaining 63 chunks / MAX_UPLOAD_CHUNKS_PER_POLL (4) requires at least 16 polls.
        let expected_min_polls = 63usize.div_ceil(MAX_UPLOAD_CHUNKS_PER_POLL);
        assert!(
            streaming_polls >= expected_min_polls,
            "single poll_events() exceeded per-poll chunk budget: finished 63 chunks in {streaming_polls} polls (expected >= {expected_min_polls})"
        );

        // Verify FakeHub received the exact 4 MiB blob and ThreadSend carries its BlobRef.
        assert_eq!(app.session.transport.expect_fake().hub.blobs.len(), 1);
        let (stored_sha, stored_bytes) = app
            .session
            .transport
            .expect_fake()
            .hub
            .blobs
            .iter()
            .next()
            .expect("blob stored");
        assert_eq!(stored_bytes.len(), total_size);
        let user_item = app
            .session
            .store
            .items_for_lane(&LaneId::from("console:main"))
            .iter()
            .rev()
            .find(|i| i.kind == ut_protocol::api::views::ItemKind::User)
            .expect("user item");
        assert_eq!(
            user_item.attachments,
            vec![BlobRef(format!("blob:{stored_sha}"))]
        );

        // Verify cache.json NEVER stored attachment chunks or BlobPut entries.
        let cache_path = cache.cache_path(&hub_id).expect("cache path");
        let cache_bytes = std::fs::read(&cache_path).expect("read cache.json");
        assert!(
            cache_bytes.len() < 256 * 1024,
            "cache.json unexpectedly bloated to {} bytes",
            cache_bytes.len()
        );
        let cache_text = String::from_utf8_lossy(&cache_bytes);
        assert!(!cache_text.contains("blob_put"));
    }

    /// Regression N7: deferred multi-chunk upload must NOT send ThreadSend until `complete: true`,
    /// and oversized attachments are rejected up front without losing draft text.
    #[test]
    fn deferred_blob_upload_waits_for_complete_and_enforces_size_limit_n7() {
        let mut app = DesktopAppState::new_connected_demo();
        app.max_attachment_bytes = 256 * 1024;

        // 1. Oversized attachment is rejected immediately while preserving composer draft.
        app.composer.set_draft("超限附件草稿");
        app.composer.add_attachment_with_bytes(
            "too-big.bin".to_owned(),
            "application/octet-stream".to_owned(),
            300 * 1024,
            vec![0x11; 300 * 1024],
        );
        assert!(!app.submit_composer());
        assert_eq!(app.composer.draft, "超限附件草稿");
        assert_eq!(app.composer.attachments.len(), 1);
        assert!(app.notice.as_deref().is_some_and(|n| n.contains("上限")));
        app.composer.attachments.clear();

        // 2. Multi-chunk deferred upload (150 KiB = 3 chunks): ThreadSend only fires after chunk 3.
        app.session.transport.expect_fake().set_deferred(true);
        let payload = vec![0x5Au8; 150 * 1024];
        app.composer.set_draft("分片上传测试");
        app.composer.add_attachment_with_bytes(
            "parted.bin".to_owned(),
            "application/octet-stream".to_owned(),
            payload.len() as u64,
            payload,
        );
        assert!(app.submit_composer());
        // Wait for background spooling thread to finish and enqueue chunk 1.
        for _ in 0..200 {
            app.poll_events();
            if app.session.transport.expect_fake().pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let user_count_before = app
            .session
            .store
            .items_for_lane(&LaneId::from("console:main"))
            .iter()
            .filter(|i| i.kind == ut_protocol::api::views::ItemKind::User)
            .count();

        // Chunk 1 -> complete == false -> ThreadSend NOT sent yet.
        assert!(app.session.transport.expect_fake().deliver_next());
        app.poll_events();
        assert!(app.has_active_uploads());
        assert_eq!(
            app.session
                .store
                .items_for_lane(&LaneId::from("console:main"))
                .iter()
                .filter(|i| i.kind == ut_protocol::api::views::ItemKind::User)
                .count(),
            user_count_before
        );

        // Chunk 2 -> complete == false -> still waiting.
        assert!(app.session.transport.expect_fake().deliver_next());
        app.poll_events();
        assert!(app.has_active_uploads());

        // Chunk 3 -> complete == true -> ThreadSend enqueued and delivered.
        assert!(app.session.transport.expect_fake().deliver_next());
        app.poll_events();
        assert!(!app.has_active_uploads());
        assert!(app.session.transport.expect_fake().deliver_all() >= 1);
        app.poll_events();
        assert_eq!(
            app.session
                .store
                .items_for_lane(&LaneId::from("console:main"))
                .iter()
                .filter(|i| i.kind == ut_protocol::api::views::ItemKind::User)
                .count(),
            user_count_before + 1
        );
    }

    #[test]
    fn add_project_directory_registers_local_node_not_remote_seat_holder() {
        let mut app = DesktopAppState::new_connected_demo();
        app.simulate_seat_fallback();
        let added = app
            .add_project_directory("/Users/demo/local-project".to_owned())
            .expect("project added");
        let proj = &app.session.store.projects[&added];
        assert_eq!(
            proj.dirs[0].node.as_ref(),
            Some(&DeviceId::from("node-mac-main"))
        );
    }

    /// Regression Round 3 #2: disconnecting mid-upload while a `BlobPut` chunk is in flight MUST
    /// fail the in-flight chunk, clear `pending_blob_puts`, restore composer text + attachments,
    /// and never emit `ThreadSend` or leave the upload stuck forever.
    #[test]
    fn upload_disconnect_mid_stream_fails_in_flight_chunks_and_restores_composer() {
        let mut app = DesktopAppState::new_connected_demo();
        app.session.transport.expect_fake().set_deferred(true);

        let payload = vec![0x7Bu8; 150 * 1024]; // 3 x 64 KiB chunks
        app.composer.set_draft("断线后必须恢复的消息正文");
        app.composer.add_attachment_with_bytes(
            "report.bin".to_owned(),
            "application/octet-stream".to_owned(),
            payload.len() as u64,
            payload,
        );
        let user_count_before = app
            .session
            .store
            .items_for_lane(&LaneId::from("console:main"))
            .iter()
            .filter(|i| i.kind == ut_protocol::api::views::ItemKind::User)
            .count();

        assert!(app.submit_composer());
        // Wait for background spooling to enqueue chunk 1.
        for _ in 0..200 {
            app.poll_events();
            if app.session.transport.expect_fake().pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(app.session.pending_blob_put_count(), 1);

        // Deliver chunk 1 (complete=false) -> app sends chunk 2 which stays in-flight.
        assert!(app.session.transport.expect_fake().deliver_next());
        app.poll_events();
        assert!(app.has_active_uploads());
        assert_eq!(app.session.pending_blob_put_count(), 1);

        // Disconnect while chunk 2 is in flight -> pending_blob_puts cleared & failure emitted.
        app.session.on_disconnected("网络中断");
        assert_eq!(app.session.pending_blob_put_count(), 0);

        // Next poll_events() processes failure, clears active_uploads, and restores composer!
        assert!(app.poll_events());
        assert!(!app.has_active_uploads());
        assert_eq!(app.composer.draft, "断线后必须恢复的消息正文");
        assert_eq!(app.composer.attachments.len(), 1);
        assert_eq!(app.composer.attachments[0].name, "report.bin");
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|n| n.contains("附件上传失败") && n.contains("网络中断")),
            "unexpected notice: {:?}",
            app.notice
        );
        // No ThreadSend was emitted or queued.
        assert_eq!(app.session.write_queue.active_count(), 0);
        assert_eq!(
            app.session
                .store
                .items_for_lane(&LaneId::from("console:main"))
                .iter()
                .filter(|i| i.kind == ut_protocol::api::views::ItemKind::User)
                .count(),
            user_count_before
        );
    }

    #[test]
    fn trigger_patrol_failure_reports_error_instead_of_claiming_success() {
        let mut app = DesktopAppState::new_connected_demo();
        app.trigger_patrol(ProjectId::from("proj-does-not-exist"));
        let notice = app.notice.as_deref().unwrap_or("");
        assert!(notice.contains("失败"), "unexpected notice: {notice}");
        assert!(!notice.contains("已完成巡检"));
        assert!(
            app.session.write_queue.entries().is_empty(),
            "entityless patrol failure must be dequeued immediately after notice"
        );
    }

    /// Regression Round 4 #3 (case 1: switch away then disconnect): if the user switches to
    /// another thread before an in-flight upload fails, the failed message + attachments MUST be
    /// preserved as a standalone「未发出」entry in the original thread (with one-click retry and
    /// discard), NEVER overwriting the active thread's composer or falsely claiming composer restore.
    #[test]
    fn upload_disconnect_after_switching_lane_keeps_unsent_entry_without_corrupting_active_composer()
     {
        let mut app = DesktopAppState::new_connected_demo();
        let lane_a = LaneId::from("console:main");
        app.session.transport.expect_fake().set_deferred(true);

        let payload = vec![0x33u8; 150 * 1024];
        app.composer.set_draft("线程A带附件消息");
        app.composer.add_attachment_with_bytes(
            "lane-a.bin".to_owned(),
            "application/octet-stream".to_owned(),
            payload.len() as u64,
            payload,
        );
        assert!(app.submit_composer());
        for _ in 0..2000 {
            app.poll_events();
            if app.session.transport.expect_fake().pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(app.session.pending_blob_put_count(), 1);

        // User switches away to a project thread and types an unrelated draft there.
        app.open_project(ProjectId::from("proj-harbor-roster"), ProjectTab::Threads);
        let lane_b = app.active_lane.clone();
        assert_ne!(lane_a, lane_b);
        app.composer.set_draft("线程B的新输入");

        // Disconnect mid-upload!
        app.session.on_disconnected("切走后断线");
        assert!(app.poll_events());
        assert!(!app.has_active_uploads());

        // Active lane B composer is completely untouched.
        assert_eq!(app.active_lane, lane_b);
        assert_eq!(app.composer.draft, "线程B的新输入");
        assert!(app.composer.attachments.is_empty());

        // Lane A's own draft was NOT overwritten; instead a standalone「未发出」entry holds text + attachment.
        assert!(app.session.store.draft_for_lane(&lane_a).is_empty());
        let unsent = app.failed_unsent_for_lane(&lane_a);
        assert_eq!(unsent.len(), 1);
        assert_eq!(unsent[0].text, "线程A带附件消息");
        assert_eq!(unsent[0].attachments.len(), 1);
        assert_eq!(unsent[0].attachments[0].name, "lane-a.bin");
        let entry_id = unsent[0].id;

        // Notice accurately states「未发出」instead of falsely claiming composer restore.
        let notice = app.notice.as_deref().unwrap_or("");
        assert!(notice.contains("未发出"), "unexpected notice: {notice}");
        assert!(!notice.contains("已恢复到当前输入框"));

        // Reconnect and one-click retry the unsent entry -> succeeds and leaves lane B composer untouched.
        app.session.transport.expect_fake().set_deferred(false);
        app.session.connect_and_bootstrap().expect("reconnect");
        assert!(app.retry_failed_unsent(&lane_a, entry_id));
        assert!(app.failed_unsent_for_lane(&lane_a).is_empty());
        for _ in 0..2000 {
            app.poll_events();
            if !app.has_active_uploads() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(!app.has_active_uploads());
        assert_eq!(app.composer.draft, "线程B的新输入");
        let sent_item = app
            .session
            .store
            .items_for_lane(&lane_a)
            .iter()
            .rev()
            .find(|i| i.kind == ut_protocol::api::views::ItemKind::User)
            .expect("retried user item");
        assert_eq!(sent_item.text.as_deref(), Some("线程A带附件消息"));
        assert_eq!(sent_item.attachments.len(), 1);
    }

    /// Regression Round 4 #3 (case 2: type next message then disconnect): if the user starts typing
    /// a new message in the same thread before the previous upload fails, the failed attachment MUST
    /// NEVER be attached to the new draft; it becomes a standalone「未发出」entry that can be
    /// retried or discarded independently.
    #[test]
    fn upload_disconnect_after_typing_next_message_keeps_unsent_entry_without_mixing() {
        let mut app = DesktopAppState::new_connected_demo();
        let lane = LaneId::from("console:main");
        app.session.transport.expect_fake().set_deferred(true);

        let payload = vec![0x44u8; 150 * 1024];
        app.composer.set_draft("第一条带附件消息");
        app.composer.add_attachment_with_bytes(
            "first-only.bin".to_owned(),
            "application/octet-stream".to_owned(),
            payload.len() as u64,
            payload,
        );
        assert!(app.submit_composer());
        for _ in 0..2000 {
            app.poll_events();
            if app.session.transport.expect_fake().pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        // Stay on the same lane and start typing a second message (no attachments).
        app.composer.set_draft("第二条纯文字消息");

        // Disconnect mid-upload!
        app.session.on_disconnected("输入下一条后断线");
        assert!(app.poll_events());
        assert!(!app.has_active_uploads());

        // Second message in composer MUST remain untouched with ZERO mixed-in attachments!
        assert_eq!(app.composer.draft, "第二条纯文字消息");
        assert!(
            app.composer.attachments.is_empty(),
            "failed attachment from first message must NEVER mix into second message"
        );

        // First message + attachment is preserved as a standalone「未发出」entry.
        let unsent = app.failed_unsent_for_lane(&lane);
        assert_eq!(unsent.len(), 1);
        assert_eq!(unsent[0].text, "第一条带附件消息");
        assert_eq!(unsent[0].attachments.len(), 1);
        assert_eq!(unsent[0].attachments[0].name, "first-only.bin");
        let entry_id = unsent[0].id;

        let notice = app.notice.as_deref().unwrap_or("");
        assert!(notice.contains("未发出"), "unexpected notice: {notice}");
        assert!(!notice.contains("已恢复到当前输入框"));

        // Discard works cleanly without touching the second message.
        assert!(app.discard_failed_unsent(&lane, entry_id));
        assert!(app.failed_unsent_for_lane(&lane).is_empty());
        assert_eq!(app.composer.draft, "第二条纯文字消息");
    }

    /// Regression Round 4 #6: the connection-state fallback in `advance_uploads` MUST NOT treat
    /// `HubFrame::Reset` (`Bootstrapping`) as a disconnect, AND MUST fire on `Reconnecting` or
    /// terminal `Refused` even when `session.on_disconnected()` was not invoked (deleting the
    /// fallback block makes part 2 of this test fail).
    #[test]
    fn upload_fallback_survives_reset_and_fires_on_terminal_refusal_without_disconnect_r4_6() {
        use ut_protocol::api::HubFrame;
        use ut_protocol::api::types::{HandshakeRefusal, RefusalReason};

        // Part 1: HubFrame::Reset (Connected -> Bootstrapping) must NOT abort an in-flight upload.
        let mut app = DesktopAppState::new_connected_demo();
        app.session.transport.expect_fake().set_deferred(true);
        let payload = vec![0x61u8; 100 * 1024]; // 2 chunks
        app.composer.set_draft("Reset 后应继续上传");
        app.composer.add_attachment_with_bytes(
            "survive-reset.bin".to_owned(),
            "application/octet-stream".to_owned(),
            payload.len() as u64,
            payload,
        );
        assert!(app.submit_composer());
        for _ in 0..2000 {
            app.poll_events();
            if app.session.transport.expect_fake().pending_outbound_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(app.session.pending_blob_put_count(), 1);

        // Hub sends Reset -> connection enters Bootstrapping (NOT connected, NOT reconnecting/terminal).
        app.session
            .transport
            .expect_fake()
            .push_server_frames(vec![HubFrame::Reset]);
        app.poll_events();
        assert!(matches!(
            app.session.connection.state(),
            ConnectionState::Bootstrapping { .. }
        ));
        assert!(
            app.has_active_uploads(),
            "Reset resync (Bootstrapping) must NOT falsely abort an active upload"
        );
        assert!(app.composer.draft.is_empty());

        // Deliver Bootstrap + remaining upload chunks -> completes cleanly!
        app.session.transport.expect_fake().set_deferred(false);
        app.session.transport.expect_fake().deliver_all();
        for _ in 0..2000 {
            app.poll_events();
            if !app.has_active_uploads() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(!app.has_active_uploads());
        assert_eq!(app.session.transport.expect_fake().hub.blobs.len(), 1);

        // Part 2 (mutation guard): Hub sends Refused(DeviceRevoked) mid-upload WITHOUT calling
        // `session.on_disconnected()`, so `blob_put_outcomes` is empty. Only the connection-state
        // fallback in `advance_uploads` can fail & exit this upload!
        let mut app2 = DesktopAppState::new_connected_demo();
        app2.session.transport.expect_fake().set_deferred(true);
        let payload2 = vec![0x62u8; 100 * 1024];
        app2.composer.set_draft("终态兜底必须触发");
        app2.composer.add_attachment_with_bytes(
            "refused-mid.bin".to_owned(),
            "application/octet-stream".to_owned(),
            payload2.len() as u64,
            payload2,
        );
        assert!(app2.submit_composer());
        for _ in 0..2000 {
            app2.poll_events();
            if app2
                .session
                .transport
                .expect_fake()
                .pending_outbound_count()
                > 0
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(app2.session.pending_blob_put_count(), 1);

        app2.session
            .transport
            .expect_fake()
            .push_server_frames(vec![HubFrame::Refused(HandshakeRefusal {
                reason: RefusalReason::DeviceRevoked,
                message: "设备已吊销".to_owned(),
            })]);
        app2.poll_events();
        assert!(app2.session.connection.state().is_terminal());
        assert!(
            !app2.has_active_uploads(),
            "connection-state fallback must abort active upload on terminal Refused even without BlobPutOutcome"
        );
        assert_eq!(app2.composer.draft, "终态兜底必须触发");
        assert_eq!(app2.composer.attachments.len(), 1);
    }

    #[test]
    fn external_url_and_html_openers_enforce_d3_rules_and_reject_leading_dash() {
        let mut app = DesktopAppState::new_connected_demo();
        assert!(app.open_external_url("https://example.invalid/docs", false));
        assert!(!app.open_external_url("javascript:alert(1)", false));
        assert!(!app.open_external_url("file:///etc/passwd", false));
        assert!(!app.open_external_url("-a https://example.invalid", false));

        assert!(!app.open_html_artifact("-evil.html", false));
        assert!(!app.open_html_artifact("file:///tmp/x.html", false));
        assert!(!app.open_html_artifact("smb://evil.invalid/a.html", false));
        assert!(!app.open_html_artifact("relative/audit.html", false));
        assert!(!app.open_html_artifact("/nonexistent/audit.html", false));
        // Scheme URL with https:// routes through external URL D3 whitelist cleanly.
        assert!(app.open_html_artifact("https://example.invalid/audit.html", false));

        // Real existing absolute .html file passes local validation.
        let dir = tempfile::TempDir::new().expect("tempdir");
        let real_html = dir.path().join("audit.html");
        std::fs::write(&real_html, "<html><body>ok</body></html>").expect("write html");
        let real_path = real_html.display().to_string();
        assert!(app.open_html_artifact(&real_path, false));
        assert_eq!(app.last_opened_html.as_deref(), Some(real_path.as_str()));
    }

    /// Helper: delivers any held batch-2 Durable events when running in split mode.
    fn flush_split_events(app: &mut DesktopAppState) {
        if app.session.transport.expect_fake().held_event_count() > 0 {
            app.session.transport.expect_fake().deliver_held_events();
            app.poll_events();
        }
    }

    /// Regression 3A (both combined & split reply/events modes): editing an outbox draft without
    /// saving MUST block approval instead of silently approving the old server text.
    #[test]
    fn outbox_unsaved_edit_blocks_approval_of_old_server_draft_3a() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            assert!(app.can_approve_outbox(&ob_id));

            app.set_outbox_draft(ob_id.clone(), "我刚改过但还没保存的新正文".to_owned());
            assert!(app.outbox_has_unsaved_edits(&ob_id));
            assert!(!app.can_approve_outbox(&ob_id));

            assert!(!app.approve_outbox(&ob_id));
            flush_split_events(&mut app);
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::QueuedUnsent
            );
        }
    }

    /// Regression 3B (both combined & split modes): when another surface edits the draft to v2 and
    /// Durable arrives on the client, the outbox editor AND waiting card still show v1 -> approving
    /// or saving MUST hit Conflict and NEVER approve unseen v2 or silently overwrite v2!
    #[test]
    fn outbox_and_waiting_external_durable_v2_prevents_unseen_approval_and_silent_overwrite_3b() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");

            let frames = app
                .session
                .transport
                .expect_fake()
                .hub
                .simulate_external_outbox_edit(&ob_id, "别处改的 v2 正文（我还没看过）");
            app.session
                .transport
                .expect_fake()
                .push_server_frames(frames);
            app.poll_events();

            assert_eq!(app.session.store.outbox[&ob_id].draft_version, 2);
            assert_eq!(app.outbox_rendered_version(&ob_id), Some(1));
            assert!(app.outbox_is_stale(&ob_id));
            assert!(!app.can_approve_outbox(&ob_id));
            assert!(app.approval_is_stale(&appr_id));
            assert_eq!(app.approval_rendered_version(&appr_id), Some(1));

            app.set_outbox_draft(ob_id.clone(), "我基于 v1 的改稿".to_owned());
            app.save_outbox_edit(ob_id.clone());
            flush_split_events(&mut app);
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].text,
                "别处改的 v2 正文（我还没看过）"
            );
            assert_eq!(app.outbox_draft_text(&ob_id), "我基于 v1 的改稿");

            assert!(!app.approve_outbox(&ob_id));
            flush_split_events(&mut app);
            assert!(app.conflict_notice.is_some());
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::QueuedUnsent
            );

            app.decide_approval(
                appr_id.clone(),
                Decision::Approve { text: None },
                app.approval_rendered_version(&appr_id),
            );
            flush_split_events(&mut app);
            assert!(app.conflict_notice.is_some());
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::QueuedUnsent
            );

            app.sync_outbox_to_latest(&ob_id);
            assert!(!app.outbox_is_stale(&ob_id));
            assert!(!app.approval_is_stale(&appr_id));
            assert!(app.can_approve_outbox(&ob_id));
            assert_eq!(
                app.outbox_draft_text(&ob_id),
                "别处改的 v2 正文（我还没看过）"
            );
            let _ = app.approve_outbox(&ob_id);
            flush_split_events(&mut app);
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::Approved
            );
        }
    }

    /// Regression N1 (both combined & split modes): when my save (v1->v2) succeeds on hub, then
    /// another device immediately edits v2->v3 and v3 reaches my store before/when my save reply
    /// is processed, my save reply MUST NOT adopt v3 as my saved draft!
    #[test]
    fn n1_save_reply_never_adopts_external_v3_as_my_saved_draft() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");

            app.session.transport.expect_fake().set_deferred(true);
            app.set_outbox_draft(ob_id.clone(), "我提交的 v2 文本".to_owned());
            app.save_outbox_edit(ob_id.clone());

            // Hub processes my v1->v2 edit, THEN before I finish syncing the durable stream,
            // someone else edits v2->v3 on the hub!
            assert_eq!(app.session.transport.expect_fake().deliver_all(), 1);
            let v3_frames = app
                .session
                .transport
                .expect_fake()
                .hub
                .simulate_external_outbox_edit(&ob_id, "别人紧接着改的 v3 文本（我没看过）");
            if split {
                // Batch 1: Reply(v2) arrives before any Durable -> editor keeps my v2 text.
                app.poll_events();
                assert_eq!(app.outbox_draft_text(&ob_id), "我提交的 v2 文本");
                // Batch 2: Durable(v2) followed in order by Durable(v3) arrive together.
                app.session.transport.expect_fake().deliver_held_events();
                app.session
                    .transport
                    .expect_fake()
                    .push_server_frames(v3_frames);
                app.poll_events();
            } else {
                // Combined batch: Reply(v2), Durable(v2), and Durable(v3) arrive before outcome runs.
                app.session
                    .transport
                    .expect_fake()
                    .push_server_frames(v3_frames);
                app.poll_events();
            }

            // Store is at v3, but my editor buffer MUST still hold my v2 text & stay stale (not v3!),
            // and viewed_approvals MUST NOT jump to v3.
            assert_eq!(app.session.store.outbox[&ob_id].draft_version, 3);
            assert_eq!(app.outbox_draft_text(&ob_id), "我提交的 v2 文本");
            assert_eq!(app.outbox_rendered_version(&ob_id), Some(1));
            assert!(app.outbox_is_stale(&ob_id));
            assert!(!app.can_approve_outbox(&ob_id));
            assert_eq!(app.approval_rendered_version(&appr_id), Some(1));
            assert!(app.approval_is_stale(&appr_id));
        }
    }

    /// Regression N4: when Reply arrives in batch 1 BEFORE Durable arrives in batch 2, the editor
    /// MUST NOT snap back to old v1 text; once batch 2 Durable(v2) arrives, buffer & approval sync
    /// cleanly to v2.
    #[test]
    fn n4_split_batch_save_reply_before_durable_never_snaps_editor_back_to_v1() {
        let mut app = DesktopAppState::new_connected_demo();
        app.session
            .transport
            .expect_fake()
            .set_split_reply_and_events(true);
        let ob_id = OutboxId::from("ob_harbor_vendor_2");
        let appr_id = ApprovalId::from("ap_send_vendor");

        app.set_outbox_draft(ob_id.clone(), "我修改后的 v2 正式稿".to_owned());
        app.save_outbox_edit(ob_id.clone());

        // Batch 1 delivered Reply ONLY; Durable v2 is still held in batch 2.
        assert_eq!(app.session.store.outbox[&ob_id].draft_version, 1);
        assert!(app.session.transport.expect_fake().held_event_count() >= 1);
        // Editor MUST keep my v2 text (NOT snap back to old v1!) and block approval until synced.
        assert_eq!(app.outbox_draft_text(&ob_id), "我修改后的 v2 正式稿");
        assert!(!app.can_approve_outbox(&ob_id));

        // Batch 2 arrives with Durable v2 -> editor and viewed approval snapshot sync to v2.
        flush_split_events(&mut app);
        assert_eq!(app.session.store.outbox[&ob_id].draft_version, 2);
        assert_eq!(app.outbox_rendered_version(&ob_id), Some(2));
        assert_eq!(app.outbox_draft_text(&ob_id), "我修改后的 v2 正式稿");
        assert!(!app.outbox_has_unsaved_edits(&ob_id));
        assert!(!app.outbox_is_stale(&ob_id));
        assert_eq!(app.approval_rendered_version(&appr_id), Some(2));
        assert!(app.can_approve_outbox(&ob_id));
    }

    /// Regression N2 (both combined & split modes): when the conflict banner displays v2 and a
    /// Durable v3 arrives before the user clicks confirm, confirmation MUST refuse to acknowledge
    /// v3, refresh the banner to v3, and keep approval blocked until the user confirms v3!
    #[test]
    fn n2_conflict_banner_v2_confirm_refuses_to_ack_v3_and_refreshes_banner() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");

            // External edit v1 -> v2 (without pushing Durable), user clicks approve v1 -> Conflict v2 banner.
            app.simulate_stale_conflict_on_outbox(&ob_id);
            app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(1));
            flush_split_events(&mut app);
            assert_eq!(
                app.conflict_notice.as_ref().map(|c| c.server_version),
                Some(2)
            );
            assert_eq!(app.approval_banner_version(&appr_id), Some(2));

            // Before user clicks confirm, another external edit v2 -> v3 Durable arrives!
            let v3_frames = app
                .session
                .transport
                .expect_fake()
                .hub
                .simulate_external_outbox_edit(&ob_id, "外部再次修改 v3 正文（我尚未看过）");
            app.session
                .transport
                .expect_fake()
                .push_server_frames(v3_frames);
            app.poll_events();
            assert_eq!(app.session.store.approvals[&appr_id].draft_version, 3);

            // User clicks confirm on the v2 banner -> MUST NOT confirm v3; refreshes banner to v3!
            assert!(!app.acknowledge_approval_version(&appr_id, 2));
            assert_eq!(app.approval_rendered_version(&appr_id), Some(1));
            assert!(app.approval_is_stale(&appr_id));
            assert_eq!(
                app.conflict_notice.as_ref().map(|c| c.server_version),
                Some(3)
            );
            assert_eq!(
                app.conflict_notice.as_ref().map(|c| c.server_text.as_str()),
                Some("外部再次修改 v3 正文（我尚未看过）")
            );

            // Only after viewing the refreshed v3 banner and confirming v3 is approval unblocked.
            assert!(app.acknowledge_approval_version(&appr_id, 3));
            assert_eq!(app.approval_rendered_version(&appr_id), Some(3));
            assert!(app.conflict_notice.is_none());
            assert!(!app.approval_is_stale(&appr_id));

            // Now approve v3 and assert split-batch window invariants BEFORE Durable arrives!
            app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(3));
            if split {
                assert!(app.session.transport.expect_fake().held_event_count() >= 1);
                assert_eq!(
                    app.session.store.approvals[&appr_id].status,
                    ApprovalStatus::Pending
                );
                assert!(app.is_approval_in_flight(&appr_id));
                assert!(app.is_approval_busy(&appr_id));
                assert!(!app.can_approve_outbox(&ob_id));
            }
            flush_split_events(&mut app);
            assert_eq!(
                app.session.store.approvals[&appr_id].status,
                ApprovalStatus::Approved
            );
            assert!(!app.is_approval_busy(&appr_id));
        }
    }

    /// Regression N2 + Round 3 #8 (both combined & split modes): on the non-conflict STALE banner
    /// path (Durable v2 arrives -> banner shows v2 -> Durable v3 arrives before user clicks confirm),
    /// confirming via either `acknowledge_approval_latest` or the rendered banner version MUST refuse
    /// to confirm v3, keep approval stale/blocked, and refresh the banner to v3!
    #[test]
    fn n2_stale_banner_path_v2_confirm_refuses_to_ack_v3_and_refreshes_banner() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");

            // External Durable v2 arrives directly (NO ConflictNotice — pure stale-banner path!).
            let v2_frames = app
                .session
                .transport
                .expect_fake()
                .hub
                .simulate_external_outbox_edit(&ob_id, "外部更新 v2（过期横幅路径）");
            app.session
                .transport
                .expect_fake()
                .push_server_frames(v2_frames);
            app.poll_events();
            assert!(app.conflict_notice.is_none());
            assert!(app.approval_is_stale(&appr_id));
            assert_eq!(app.approval_rendered_version(&appr_id), Some(1));
            assert_eq!(app.approval_banner_version(&appr_id), Some(2));
            let rendered_v2 = app
                .approval_banner_version(&appr_id)
                .expect("banner pinned at v2");

            // Before user clicks confirm, external Durable v3 arrives!
            let v3_frames = app
                .session
                .transport
                .expect_fake()
                .hub
                .simulate_external_outbox_edit(&ob_id, "外部更新 v3（用户未看过）");
            app.session
                .transport
                .expect_fake()
                .push_server_frames(v3_frames);
            app.poll_events();
            assert_eq!(app.session.store.approvals[&appr_id].draft_version, 3);
            // Pinned banner MUST STILL report v2 (NOT silently jump to v3!).
            assert_eq!(app.approval_banner_version(&appr_id), Some(2));

            // Clicking confirm with either the rendered v2 OR `acknowledge_approval_latest` MUST fail!
            assert!(!app.acknowledge_approval_version(&appr_id, rendered_v2));
            assert_eq!(app.approval_rendered_version(&appr_id), Some(1));
            assert!(app.approval_is_stale(&appr_id));
            assert_eq!(app.approval_banner_version(&appr_id), Some(3));

            // Confirming the refreshed v3 banner succeeds and unblocks approval.
            assert!(app.acknowledge_approval_latest(&appr_id));
            assert_eq!(app.approval_rendered_version(&appr_id), Some(3));
            assert!(!app.approval_is_stale(&appr_id));
            assert!(app.approval_banner_version(&appr_id).is_none());
        }
    }

    /// Regression N3a & N3b (both combined & split modes):
    /// - N3a: retry is disabled when buffer has unsaved edits or is stale; sends `draft_version`.
    /// - N3b: FakeHub rejects retry when `draft_version` is missing (`None`), stale, or when the
    ///   current draft version is NOT approved.
    #[test]
    fn n3_retry_checks_buffer_sends_draft_version_and_hub_enforces_approved_current_version() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_auth_3");

            // Initially ob_harbor_auth_3 is AwaitingAuth at approved v1 -> retryable.
            assert!(app.can_retry_outbox(&ob_id));

            // N3a-1: unsaved local edit disables retry and refuses to send old v1!
            app.set_outbox_draft(ob_id.clone(), "我改了字但还没保存".to_owned());
            assert!(!app.can_retry_outbox(&ob_id));
            assert!(!app.retry_outbox(ob_id.clone()));
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::AwaitingAuth
            );

            // Revert unsaved edit -> retryable again.
            app.sync_outbox_to_latest(&ob_id);
            assert!(app.can_retry_outbox(&ob_id));

            // N3b-1: FakeHub rejects old client omitting draft_version (`None`).
            let no_ver = app.session.transport.expect_fake().hub.handle_frame(
                ut_protocol::api::ClientFrame::Write {
                    id: 901,
                    client_op_id: ClientOpId::from("op-n3-no-ver"),
                    command: Command::OutboxRetry {
                        outbox: ob_id.clone(),
                        draft_version: None,
                        confirm_maybe_sent: None,
                    },
                },
            );
            assert!(matches!(
                &no_ver[0],
                ut_protocol::api::HubFrame::Reply { reply, .. }
                if matches!(
                    reply.as_ref(),
                    ut_protocol::api::Reply::Error(ut_protocol::api::ApiError {
                        code: ErrorCode::BadRequest,
                        ..
                    })
                )
            ));

            // N3a-2: external edit bumps server to v2 (approval now Pending, unapproved!) -> stale.
            let v2_frames = app
                .session
                .transport
                .expect_fake()
                .hub
                .simulate_external_outbox_edit(&ob_id, "外部更新 v2 未获批");
            // Simulate a server card whose status is Failed at v2 while approval is Pending v2.
            if let Some(ob) = app
                .session
                .transport
                .expect_fake()
                .hub
                .outbox
                .get_mut(&ob_id)
            {
                ob.status = OutboxStatus::Failed;
            }
            if let Some(appr) = app
                .session
                .transport
                .expect_fake()
                .hub
                .approvals
                .get_mut(&ApprovalId::from("ap_send_auth"))
            {
                appr.status = ApprovalStatus::Pending;
            }
            app.session
                .transport
                .expect_fake()
                .push_server_frames(v2_frames);
            app.poll_events();

            assert!(app.outbox_is_stale(&ob_id));
            assert!(!app.can_retry_outbox(&ob_id));
            assert!(!app.retry_outbox(ob_id.clone()));

            // N3b-2: even if a client directly sends OutboxRetry with draft_version=Some(2),
            // FakeHub MUST reject because v2 is NOT approved!
            let unapproved_retry = app.session.transport.expect_fake().hub.handle_frame(
                ut_protocol::api::ClientFrame::Write {
                    id: 902,
                    client_op_id: ClientOpId::from("op-n3-unapproved"),
                    command: Command::OutboxRetry {
                        outbox: ob_id.clone(),
                        draft_version: Some(2),
                        confirm_maybe_sent: None,
                    },
                },
            );
            assert!(matches!(
                &unapproved_retry[0],
                ut_protocol::api::HubFrame::Reply { reply, .. }
                if matches!(
                    reply.as_ref(),
                    ut_protocol::api::Reply::Error(ut_protocol::api::ApiError {
                        code: ErrorCode::Conflict,
                        ..
                    })
                )
            ));

            // Now approve v2 properly, fail delivery once, and retry v2 -> succeeds cleanly!
            let approve_v2 = app.session.transport.expect_fake().hub.handle_frame(
                ut_protocol::api::ClientFrame::Write {
                    id: 903,
                    client_op_id: ClientOpId::from("op-n3-approve-v2"),
                    command: Command::ApprovalDecide {
                        approval: ApprovalId::from("ap_send_auth"),
                        draft_version: 2,
                        decision: Decision::Approve { text: None },
                    },
                },
            );
            app.session
                .transport
                .expect_fake()
                .push_server_frames(approve_v2);
            app.session
                .transport
                .expect_fake()
                .hub
                .set_outbox_delivery_outcome(
                    ob_id.clone(),
                    crate::fake_hub::OutboxDeliveryOutcome::Failed("临时故障".to_owned()),
                );
            let s1 = app
                .session
                .transport
                .expect_fake()
                .hub
                .step_outbox_delivery(&ob_id);
            let s2 = app
                .session
                .transport
                .expect_fake()
                .hub
                .step_outbox_delivery(&ob_id);
            app.session.transport.expect_fake().push_server_frames(s1);
            app.session.transport.expect_fake().push_server_frames(s2);
            app.poll_events();
            app.sync_outbox_to_latest(&ob_id);

            assert!(app.can_retry_outbox(&ob_id));
            assert!(app.retry_outbox(ob_id.clone()));
            if split {
                // Split-batch window: Reply arrived before Durable -> store still shows Failed,
                // retry stays busy/in-flight (AckedWaitingStream) and blocks duplicate clicks!
                assert!(app.session.transport.expect_fake().held_event_count() >= 1);
                assert_eq!(
                    app.session.store.outbox[&ob_id].status,
                    OutboxStatus::Failed
                );
                assert!(app.is_outbox_retry_in_flight(&ob_id));
                assert!(app.is_outbox_retry_busy(&ob_id));
                assert!(!app.can_retry_outbox(&ob_id));
                assert!(!app.retry_outbox(ob_id.clone()));
            }
            flush_split_events(&mut app);
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::Approved
            );
            assert_eq!(
                app.session.store.outbox[&ob_id].status,
                OutboxStatus::Approved
            );
            assert!(!app.is_outbox_retry_busy(&ob_id));
        }
    }

    /// Regression N8 (both combined & split modes):
    /// 1. In-flight approval counts as busy (blocks duplicate clicks).
    /// 2. Conflict on an already-decided approval is reported as "已在别处处理" (not version drift).
    /// 3. Online ApprovalDecide ALSO carries a deadline; if sent once, reply lost, and expired,
    ///    it marks "结果不明", never resends, and never claims "未发出".
    #[test]
    fn n8_in_flight_approval_busy_already_decided_distinction_and_sent_once_expiry_unknown() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let appr_id = ApprovalId::from("ap_send_vendor");
            let ob_id = OutboxId::from("ob_harbor_vendor_2");

            // 1. In-flight approval marks busy and rejects duplicate click.
            app.session.transport.expect_fake().set_deferred(true);
            app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(1));
            assert!(app.is_approval_in_flight(&appr_id));
            assert!(app.is_approval_busy(&appr_id));
            assert!(!app.can_approve_outbox(&ob_id));
            assert_eq!(
                app.session.transport.expect_fake().pending_outbound_count(),
                1
            );

            // Second click while in flight is ignored (no second outbound frame!).
            app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(1));
            assert_eq!(
                app.session.transport.expect_fake().pending_outbound_count(),
                1
            );

            // 2. While in flight, someone else decides the card on Feishu -> our reply gets
            //    Conflict with status=Approved -> reported as "已在别处处理" (no ConflictNotice!).
            let _ = app.session.transport.expect_fake().hub.handle_frame(
                ut_protocol::api::ClientFrame::Write {
                    id: 950,
                    client_op_id: ClientOpId::from("op-other-device"),
                    command: Command::ApprovalDecide {
                        approval: appr_id.clone(),
                        draft_version: 1,
                        decision: Decision::Approve { text: None },
                    },
                },
            );
            assert_eq!(app.session.transport.expect_fake().deliver_all(), 1);
            app.poll_events();
            if split {
                // Split-batch window: Conflict reply already arrived before any trailing events,
                // so "已在别处处理" is immediately surfaced with no ConflictNotice!
                assert!(app.conflict_notice.is_none());
                assert!(
                    app.notice
                        .as_deref()
                        .is_some_and(|n| n.contains("已在别处处理"))
                );
            }
            flush_split_events(&mut app);
            assert!(app.conflict_notice.is_none());
            assert!(
                app.notice
                    .as_deref()
                    .is_some_and(|n| n.contains("已在别处处理"))
            );

            // 2b. Verify a successful approval in split-batch mode stays busy during the window
            //     between batch-1 Reply and batch-2 Durable, blocking duplicate clicks.
            let ask_id = ApprovalId::from("ap_ask_shift");
            app.session.transport.expect_fake().set_deferred(false);
            app.decide_approval(
                ask_id.clone(),
                Decision::Reply {
                    text: "按起算日".to_owned(),
                },
                Some(1),
            );
            if split {
                assert!(app.session.transport.expect_fake().held_event_count() >= 1);
                assert_eq!(
                    app.session.store.approvals[&ask_id].status,
                    ApprovalStatus::Pending
                );
                assert!(app.is_approval_in_flight(&ask_id));
                assert!(app.is_approval_busy(&ask_id));
                // Duplicate click during window is rejected!
                app.decide_approval(
                    ask_id.clone(),
                    Decision::Reply {
                        text: "重复点击".to_owned(),
                    },
                    Some(1),
                );
                assert!(
                    app.notice
                        .as_deref()
                        .is_some_and(|n| n.contains("请勿重复点击"))
                );
            }
            flush_split_events(&mut app);
            assert_eq!(
                app.session.store.approvals[&ask_id].status,
                ApprovalStatus::Approved
            );
            assert!(!app.is_approval_busy(&ask_id));

            // 3. Online ApprovalDecide ALSO carries a deadline -> sent once, disconnect loses reply,
            //    TTL expires -> marked "结果不明" and NOT resent on reconnect.
            let appr2 = ApprovalId::from("ap_send_team");
            let ob2 = OutboxId::from("ob_harbor_team_1");
            app.offline_approval_ttl_ms = 5_000;
            app.session.transport.expect_fake().set_deferred(true);
            app.decide_approval(appr2.clone(), Decision::Approve { text: None }, Some(1));
            assert!(app.is_approval_in_flight(&appr2));
            // Verify online write carries an explicit expires_at deadline.
            let queued = app
                .session
                .write_queue
                .entries()
                .iter()
                .find(|e| {
                    matches!(
                        &e.command,
                        Command::ApprovalDecide { approval, .. } if approval == &appr2
                    )
                })
                .expect("queued approval");
            assert!(queued.expires_at.is_some());
            assert!(queued.sent_once);

            // Simulate socket drop before reply returns, then deadline passes before reconnect.
            app.session.on_disconnected("socket dropped mid-flight");
            app.session
                .expire_stale_writes(now_ms() + app.offline_approval_ttl_ms + 1_000);
            app.poll_events();
            assert!(app.is_approval_outcome_unknown(&appr2));
            assert!(
                app.notice
                    .as_deref()
                    .is_some_and(|n| n.contains("结果不明") && !n.contains("未自动发出"))
            );
            // Reconnect must NOT resend the expired sent-once approval.
            app.session.transport.expect_fake().set_deferred(false);
            let _ = app.session.connect_and_bootstrap();
            app.poll_events();
            flush_split_events(&mut app);
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob2].status,
                OutboxStatus::QueuedUnsent
            );
        }
    }

    #[test]
    fn deferred_conflict_reply_surfaces_conflict_notice_asynchronously() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");
            app.simulate_stale_conflict_on_outbox(&ob_id);

            app.session.transport.expect_fake().set_deferred(true);
            app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(1));
            assert!(app.conflict_notice.is_none());

            app.session.transport.expect_fake().deliver_all();
            assert!(app.poll_events());
            flush_split_events(&mut app);
            assert!(
                app.conflict_notice
                    .as_ref()
                    .is_some_and(|c| c.approval_id == appr_id && c.server_version == 2)
            );
        }
    }

    #[test]
    fn offline_approval_queues_with_ttl_and_expires_instead_of_auto_sending_after_deadline() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let appr_id = ApprovalId::from("ap_send_vendor");
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            app.offline_approval_ttl_ms = 5_000;

            app.session.on_disconnected("offline");
            app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(1));
            assert!(app.is_approval_queued_offline(&appr_id));
            assert!(
                app.notice
                    .as_deref()
                    .is_some_and(|n| n.contains("待联网后发出"))
            );

            // Expire past TTL before reconnect: must fail locally and NOT approve on reconnect.
            app.session
                .expire_stale_writes(now_ms() + app.offline_approval_ttl_ms + 1_000);
            assert!(!app.is_approval_queued_offline(&appr_id));
            let _ = app.session.connect_and_bootstrap();
            app.poll_events();
            flush_split_events(&mut app);
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::QueuedUnsent
            );
        }
    }

    /// Regression Round 3 #3: `retry_outbox` MUST carry a deadline (`expires_at`), mark in-flight
    /// busy (blocking double clicks), queue offline with "待联网后发出", and not resend after TTL.
    #[test]
    fn retry_outbox_enforces_deadline_in_flight_busy_and_offline_queue_r3_3() {
        for split in [false, true] {
            // 1. Offline click retry: queues with deadline + "待联网后发出", blocks second click,
            //    and does NOT resend once expired before reconnect.
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_auth_3");
            app.offline_approval_ttl_ms = 5_000;

            app.session.on_disconnected("offline");
            assert!(app.retry_outbox(ob_id.clone()));
            assert!(app.is_outbox_retry_queued_offline(&ob_id));
            assert!(app.is_outbox_retry_busy(&ob_id));
            assert!(!app.can_retry_outbox(&ob_id));
            assert!(
                app.notice
                    .as_deref()
                    .is_some_and(|n| n.contains("待联网后发出"))
            );
            // Second click while queued offline is rejected.
            assert!(!app.retry_outbox(ob_id.clone()));
            let queued = app
                .session
                .write_queue
                .entries()
                .iter()
                .find(|e| matches!(&e.command, Command::OutboxRetry { outbox, .. } if outbox == &ob_id))
                .expect("queued retry");
            assert!(queued.expires_at.is_some());

            // Expire before reconnect -> must NOT send on reconnect.
            app.session
                .expire_stale_writes(now_ms() + app.offline_approval_ttl_ms + 1_000);
            app.poll_events();
            assert!(!app.is_outbox_retry_queued_offline(&ob_id));
            let _ = app.session.connect_and_bootstrap();
            app.poll_events();
            flush_split_events(&mut app);
            assert_eq!(
                app.session.transport.expect_fake().hub.outbox[&ob_id].status,
                OutboxStatus::AwaitingAuth
            );

            // 2. Online double-click while in flight (deferred): only 1 outbound frame emitted,
            //    button disabled while in flight, deadline attached.
            let mut app2 = DesktopAppState::new_connected_demo();
            app2.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            app2.session.transport.expect_fake().set_deferred(true);
            assert!(app2.retry_outbox(ob_id.clone()));
            assert!(app2.is_outbox_retry_in_flight(&ob_id));
            assert!(app2.is_outbox_retry_busy(&ob_id));
            assert!(!app2.can_retry_outbox(&ob_id));
            assert_eq!(
                app2.session
                    .transport
                    .expect_fake()
                    .pending_outbound_count(),
                1
            );

            // Second click ignored while in flight!
            assert!(!app2.retry_outbox(ob_id.clone()));
            assert_eq!(
                app2.session
                    .transport
                    .expect_fake()
                    .pending_outbound_count(),
                1
            );

            // Deliver reply -> succeeds cleanly.
            assert_eq!(app2.session.transport.expect_fake().deliver_all(), 1);
            app2.poll_events();
            flush_split_events(&mut app2);
            assert_eq!(
                app2.session.store.outbox[&ob_id].status,
                OutboxStatus::Approved
            );
            assert!(!app2.is_outbox_retry_busy(&ob_id));
        }
    }

    /// Regression Round 3 #5: a late `Conflict` reply carrying an older `latest` version (v2)
    /// MUST NEVER overwrite a store already holding v3 (for SaveOutboxEdit, RetryOutbox, and DecideApproval).
    #[test]
    fn conflict_reply_with_older_latest_never_regresses_store_r3_5() {
        let mut app = DesktopAppState::new_connected_demo();
        let ob_id = OutboxId::from("ob_harbor_vendor_2");
        let appr_id = ApprovalId::from("ap_send_vendor");

        // Bump hub to v2 (capture v2 snapshot), then bump hub to v3 and sync v3 to client store.
        let _ = app
            .session
            .transport
            .expect_fake()
            .hub
            .simulate_external_outbox_edit(&ob_id, "v2 正文");
        let ob_v2 = app.session.transport.expect_fake().hub.outbox[&ob_id].clone();
        let appr_v2 = app.session.transport.expect_fake().hub.approvals[&appr_id].clone();
        let v3_frames = app
            .session
            .transport
            .expect_fake()
            .hub
            .simulate_external_outbox_edit(&ob_id, "v3 最新正文");
        app.session
            .transport
            .expect_fake()
            .push_server_frames(v3_frames);
        app.poll_events();
        assert_eq!(app.session.store.outbox[&ob_id].draft_version, 3);
        assert_eq!(app.session.store.approvals[&appr_id].draft_version, 3);

        // 1. Late SaveOutboxEdit Conflict carrying v2 must keep store at v3.
        let op1 = ClientOpId::from("op-r3-5-save");
        app.pending_actions.insert(
            op1.clone(),
            PendingWriteAction::SaveOutboxEdit {
                outbox_id: ob_id.clone(),
                base_version: 1,
                submitted_text: "old".to_owned(),
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op1,
            command: Command::OutboxEdit {
                outbox: ob_id.clone(),
                draft_version: 1,
                text: "old".to_owned(),
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "stale".to_owned(),
                latest: Some(EntityView::Outbox(ob_v2.clone())),
            }),
        });
        assert_eq!(app.session.store.outbox[&ob_id].draft_version, 3);
        assert_eq!(app.session.store.outbox[&ob_id].text, "v3 最新正文");

        // 2. Late RetryOutbox Conflict carrying v2 must keep store at v3.
        let op2 = ClientOpId::from("op-r3-5-retry");
        app.pending_actions.insert(
            op2.clone(),
            PendingWriteAction::RetryOutbox {
                outbox_id: ob_id.clone(),
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op2,
            command: Command::OutboxRetry {
                outbox: ob_id.clone(),
                draft_version: Some(1),
                confirm_maybe_sent: None,
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "stale".to_owned(),
                latest: Some(EntityView::Outbox(ob_v2)),
            }),
        });
        assert_eq!(app.session.store.outbox[&ob_id].draft_version, 3);
        assert_eq!(app.session.store.outbox[&ob_id].text, "v3 最新正文");

        // 3. Late DecideApproval Conflict carrying v2 must keep store & conflict_notice at v3!
        let op3 = ClientOpId::from("op-r3-5-appr");
        app.pending_actions.insert(
            op3.clone(),
            PendingWriteAction::DecideApproval {
                approval_id: appr_id.clone(),
                is_send_approve: true,
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op3,
            command: Command::ApprovalDecide {
                approval: appr_id.clone(),
                draft_version: 1,
                decision: Decision::Approve { text: None },
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "stale".to_owned(),
                latest: Some(EntityView::Approval(appr_v2)),
            }),
        });
        assert_eq!(app.session.store.approvals[&appr_id].draft_version, 3);
        assert_eq!(
            app.conflict_notice.as_ref().map(|c| c.server_version),
            Some(3)
        );
    }

    /// Regression Round 3 #6: `OutcomeUnknown` and `Failed` entries MUST clear via:
    /// (a) UI `dismiss_failed_write`, (b) user acting again, and (c) entity reaching terminal state.
    #[test]
    fn failed_and_unknown_queue_entries_clear_on_terminal_entity_reaction_or_dismiss_r3_6() {
        // (a) Dismiss clears OutcomeUnknown cleanly.
        let mut app = DesktopAppState::new_connected_demo();
        let appr_id = ApprovalId::from("ap_send_team");
        app.offline_approval_ttl_ms = 5_000;
        app.session.transport.expect_fake().set_deferred(true);
        app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(1));
        app.session.on_disconnected("drop");
        app.session
            .expire_stale_writes(now_ms() + app.offline_approval_ttl_ms + 1_000);
        app.poll_events();
        let (op_id, is_unknown, _) = app
            .failed_or_unknown_write_for_approval(&appr_id)
            .expect("unknown entry visible to UI");
        assert!(is_unknown);
        assert!(app.dismiss_failed_write(&op_id));
        assert!(app.failed_or_unknown_write_for_approval(&appr_id).is_none());

        // (b) Acting again clears prior OutcomeUnknown entry automatically.
        app.session.transport.expect_fake().set_deferred(false);
        let _ = app.session.connect_and_bootstrap();
        app.session.transport.expect_fake().set_deferred(true);
        app.decide_approval(appr_id.clone(), Decision::Approve { text: None }, Some(1));
        app.session.on_disconnected("drop2");
        app.session
            .expire_stale_writes(now_ms() + app.offline_approval_ttl_ms + 1_000);
        app.poll_events();
        assert!(app.is_approval_outcome_unknown(&appr_id));
        app.session.transport.expect_fake().set_deferred(false);
        let _ = app.session.connect_and_bootstrap();
        app.decide_approval(
            appr_id.clone(),
            Decision::Reject {
                reason: Some("改期".to_owned()),
            },
            Some(1),
        );
        assert!(!app.is_approval_outcome_unknown(&appr_id));
        assert!(app.failed_or_unknown_write_for_approval(&appr_id).is_none());

        // (c) Entity reaching terminal state via Durable clears OutcomeUnknown automatically.
        let appr2 = ApprovalId::from("ap_send_vendor");
        app.session.transport.expect_fake().set_deferred(true);
        app.decide_approval(appr2.clone(), Decision::Approve { text: None }, Some(1));
        app.session.on_disconnected("drop3");
        app.session
            .expire_stale_writes(now_ms() + app.offline_approval_ttl_ms + 1_000);
        app.poll_events();
        assert!(app.is_approval_outcome_unknown(&appr2));
        app.session.transport.expect_fake().set_deferred(false);
        let _ = app.session.connect_and_bootstrap();
        // Someone else approves appr2 -> Durable pushes Approved -> OutcomeUnknown cleared!
        let frames = app.session.transport.expect_fake().hub.handle_frame(
            ut_protocol::api::ClientFrame::Write {
                id: 999,
                client_op_id: ClientOpId::from("op-other-clears-unknown"),
                command: Command::ApprovalDecide {
                    approval: appr2.clone(),
                    draft_version: 1,
                    decision: Decision::Approve { text: None },
                },
            },
        );
        app.session
            .transport
            .expect_fake()
            .push_server_frames(frames);
        app.poll_events();
        assert!(!app.is_approval_outcome_unknown(&appr2));
        assert!(app.failed_or_unknown_write_for_approval(&appr2).is_none());
    }

    /// Regression Round 4 #7: a `Conflict` reply carrying the SAME `draft_version` with an older
    /// lifecycle status MUST NOT overwrite a newer status already in `store` (e.g. `Sent` vs
    /// `QueuedUnsent`, `Sending` vs `Approved`, `Approved` vs `Pending`), while a strictly newer
    /// status on the same version (e.g. `Pending` -> `Approved`) IS applied.
    #[test]
    fn conflict_reply_same_version_older_status_never_regresses_store_r4_7() {
        let mut app = DesktopAppState::new_connected_demo();
        let ob_id = OutboxId::from("ob_harbor_vendor_2");
        let appr_id = ApprovalId::from("ap_send_vendor");

        // 1. Outbox is at v1, status = Sent (attempts = 1); late Conflict carries v1 QueuedUnsent.
        let mut ob_sent = app.session.store.outbox[&ob_id].clone();
        ob_sent.draft_version = 1;
        ob_sent.status = OutboxStatus::Sent;
        ob_sent.attempts = 1;
        app.session
            .store
            .outbox
            .insert(ob_id.clone(), ob_sent.clone());

        let mut ob_stale_same_v = ob_sent.clone();
        ob_stale_same_v.status = OutboxStatus::QueuedUnsent;
        ob_stale_same_v.attempts = 0;

        let op1 = ClientOpId::from("op-r4-7-ob-edit");
        app.pending_actions.insert(
            op1.clone(),
            PendingWriteAction::SaveOutboxEdit {
                outbox_id: ob_id.clone(),
                base_version: 1,
                submitted_text: "edit".to_owned(),
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op1,
            command: Command::OutboxEdit {
                outbox: ob_id.clone(),
                draft_version: 1,
                text: "edit".to_owned(),
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "stale".to_owned(),
                latest: Some(EntityView::Outbox(ob_stale_same_v.clone())),
            }),
        });
        assert_eq!(app.session.store.outbox[&ob_id].status, OutboxStatus::Sent);

        // Same for RetryOutbox conflict: must not regress Sending (attempts=1) back to Approved.
        let mut ob_sending = ob_sent.clone();
        ob_sending.status = OutboxStatus::Sending;
        ob_sending.attempts = 1;
        app.session
            .store
            .outbox
            .insert(ob_id.clone(), ob_sending.clone());
        let mut ob_approved = ob_sent.clone();
        ob_approved.status = OutboxStatus::Approved;
        ob_approved.attempts = 0;
        let op2 = ClientOpId::from("op-r4-7-ob-retry");
        app.pending_actions.insert(
            op2.clone(),
            PendingWriteAction::RetryOutbox {
                outbox_id: ob_id.clone(),
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op2,
            command: Command::OutboxRetry {
                outbox: ob_id.clone(),
                draft_version: Some(1),
                confirm_maybe_sent: None,
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "stale".to_owned(),
                latest: Some(EntityView::Outbox(ob_approved)),
            }),
        });
        assert_eq!(
            app.session.store.outbox[&ob_id].status,
            OutboxStatus::Sending
        );

        // Newer status on the same version (Sending -> Sent) DOES advance store.
        let op2b = ClientOpId::from("op-r4-7-ob-advance");
        app.pending_actions.insert(
            op2b.clone(),
            PendingWriteAction::RetryOutbox {
                outbox_id: ob_id.clone(),
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op2b,
            command: Command::OutboxRetry {
                outbox: ob_id.clone(),
                draft_version: Some(1),
                confirm_maybe_sent: None,
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "already sent".to_owned(),
                latest: Some(EntityView::Outbox(ob_sent)),
            }),
        });
        assert_eq!(app.session.store.outbox[&ob_id].status, OutboxStatus::Sent);

        // 2. Approval is at v1 Approved; late Conflict carrying v1 Pending must NOT regress it.
        let mut appr_approved = app.session.store.approvals[&appr_id].clone();
        appr_approved.draft_version = 1;
        appr_approved.status = ApprovalStatus::Approved;
        app.session
            .store
            .approvals
            .insert(appr_id.clone(), appr_approved.clone());
        let mut appr_pending = appr_approved.clone();
        appr_pending.status = ApprovalStatus::Pending;

        let op3 = ClientOpId::from("op-r4-7-appr-regress");
        app.pending_actions.insert(
            op3.clone(),
            PendingWriteAction::DecideApproval {
                approval_id: appr_id.clone(),
                is_send_approve: true,
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op3,
            command: Command::ApprovalDecide {
                approval: appr_id.clone(),
                draft_version: 1,
                decision: Decision::Approve { text: None },
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "stale".to_owned(),
                latest: Some(EntityView::Approval(appr_pending)),
            }),
        });
        assert_eq!(
            app.session.store.approvals[&appr_id].status,
            ApprovalStatus::Approved
        );

        // Conversely, store Pending + Conflict v1 Approved DOES advance store to Approved!
        let mut appr_pending2 = appr_approved.clone();
        appr_pending2.status = ApprovalStatus::Pending;
        app.session
            .store
            .approvals
            .insert(appr_id.clone(), appr_pending2);
        let op4 = ClientOpId::from("op-r4-7-appr-advance");
        app.pending_actions.insert(
            op4.clone(),
            PendingWriteAction::DecideApproval {
                approval_id: appr_id.clone(),
                is_send_approve: true,
            },
        );
        app.handle_write_outcome(WriteOutcome::Failed {
            op_id: op4,
            command: Command::ApprovalDecide {
                approval: appr_id.clone(),
                draft_version: 1,
                decision: Decision::Approve { text: None },
            },
            error: Box::new(ut_protocol::api::ApiError {
                code: ErrorCode::Conflict,
                message: "already approved".to_owned(),
                latest: Some(EntityView::Approval(appr_approved)),
            }),
        });
        assert_eq!(
            app.session.store.approvals[&appr_id].status,
            ApprovalStatus::Approved
        );
    }

    /// Regression #6: pairing with Hub B MUST connect to Hub B's own endpoint and rebuild
    /// ClientSession/WriteQueue/Store so offline writes and drafts queued for Hub A NEVER leak to Hub B.
    #[test]
    fn switching_hub_via_pairing_rebuilds_session_and_never_leaks_hub_a_writes_or_drafts_to_hub_b()
    {
        let dir = TempDir::new().expect("tempdir");
        let cache = HubCacheStore::new(dir.path());
        let mut app = DesktopAppState::new_connected_demo_with_cache(cache.clone());
        let hub_a_id = HubId::from(DEMO_HUB_ID);
        let hub_b_id = HubId::from(DEMO_SECOND_HUB_ID);

        // Disconnect Hub A, queue an offline write and type a composer draft for Hub A.
        app.session.on_disconnected("hub A offline");
        app.composer.set_draft("主 A 的未发送草稿");
        let _ = app.session.send_command(Command::ThreadSend {
            lane: LaneId::from("console:main"),
            text: "仅发给主 A 的离线私密消息".to_owned(),
            attachments: Vec::new(),
        });
        assert_eq!(app.session.write_queue.active_count(), 1);

        // Pair with Hub B at DEMO_SECOND_HUB_URL.
        let pub_b64 = BASE64.encode(DEMO_HUB_STATIC_PUB);
        app.set_pairing_link_input(format!(
            "untread://pair?hub={DEMO_SECOND_HUB_ID}&relay={DEMO_SECOND_HUB_URL}&pub={pub_b64}#demo-invite-secret-02"
        ));
        assert!(app.submit_pairing_link());

        // Session must now be strictly bound to Hub B with a fresh WriteQueue and empty composer.
        assert_eq!(app.session.store.hub_id, hub_b_id);
        assert_eq!(app.session.write_queue.hub_id(), &hub_b_id);
        assert_eq!(app.session.write_queue.active_count(), 0);
        assert!(app.composer.draft.is_empty());
        assert!(app.session.connection.state().is_connected());

        // Hub B must NEVER have received Hub A's offline message!
        let hub_b_texts: Vec<&str> = app
            .session
            .transport
            .expect_fake()
            .hub
            .items_by_lane
            .values()
            .flatten()
            .filter_map(|i| i.text.as_deref())
            .collect();
        assert!(!hub_b_texts.contains(&"仅发给主 A 的离线私密消息"));

        // Hub A's offline write & draft remain safely isolated in Hub A's cache directory.
        let saved_a = cache.load(&hub_a_id).expect("load A").expect("saved A");
        assert_eq!(saved_a.write_queue.active_count(), 1);
        assert_eq!(
            saved_a
                .drafts
                .get(&LaneId::from("console:main"))
                .map(String::as_str),
            Some("主 A 的未发送草稿")
        );
    }

    /// Regression #9: unpairing wipes the G5 cache directory on disk, deletes the private key,
    /// and puts ConnectionMachine into a terminal Unpaired state that never auto-reconnects.
    #[test]
    fn unpair_wipes_disk_cache_deletes_key_and_enters_terminal_state_without_auto_reconnect() {
        let dir = TempDir::new().expect("tempdir");
        let cache = HubCacheStore::new(dir.path());
        let mut app = DesktopAppState::new_connected_demo_with_cache(cache.clone());
        let hub_id = HubId::from(DEMO_HUB_ID);

        app.composer.set_draft("待清理草稿");
        app.save_active_draft();
        app.session.persist_cache();
        assert!(cache.cache_path(&hub_id).expect("path").exists());

        app.unpair_current_hub();
        assert!(app.is_unpaired());
        assert!(!app.can_send_active_lane());
        assert!(!cache.hub_dir(&hub_id).expect("dir").exists());
        assert!(app.key_store.load(&hub_id).is_err());
        assert!(matches!(
            app.session.connection.state(),
            ConnectionState::Unpaired { .. }
        ));
        assert!(app.session.connection.on_disconnected("eof").is_none());
        assert!(
            app.session
                .connection
                .begin_connect()
                .expect("noop")
                .is_empty()
        );

        // N9: after unpair, terminal state MUST reject command enqueueing, composer submission,
        // and disk cache persistence (never recreate cache.json!).
        assert!(matches!(
            app.session.send_command(Command::ThreadSend {
                lane: LaneId::from("console:main"),
                text: "解绑后禁止入队".to_owned(),
                attachments: Vec::new(),
            }),
            Err(crate::session::SessionError::Unpaired)
        ));
        assert!(app.session.write_queue.entries().is_empty());

        app.composer.set_draft("解绑后试图发送");
        assert!(!app.submit_composer());
        assert!(app.session.write_queue.entries().is_empty());

        app.session.on_disconnected("eof after unpair");
        app.session.persist_cache();
        assert!(!cache.cache_path(&hub_id).expect("path").exists());
        assert!(!cache.hub_dir(&hub_id).expect("dir").exists());
    }

    /// Regression Round 3 #1 (N9): unpairing in the middle of a reconnect handshake (after Hello,
    /// before Challenge is processed) MUST NOT sign any subsequent Challenge, MUST keep terminal
    /// `Unpaired` (never returning to Connected), MUST close the transport, and MUST NOT write
    /// any cache back to disk.
    #[test]
    fn unpair_during_reconnect_handshake_drops_challenge_never_signs_reconnects_or_persists_n9() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use ut_protocol::api::HubFrame;
        use ut_protocol::api::types::AuthChallenge;

        let dir = TempDir::new().expect("tempdir");
        let cache = HubCacheStore::new(dir.path());
        let mut app = DesktopAppState::new_connected_demo_with_cache(cache.clone());
        let hub_id = HubId::from(DEMO_HUB_ID);

        let sign_calls = Arc::new(AtomicUsize::new(0));
        let sign_calls_clone = Arc::clone(&sign_calls);
        app.session.set_challenge_signer(Box::new(move |ch, h| {
            sign_calls_clone.fetch_add(1, Ordering::SeqCst);
            crate::fake_hub::sign_challenge_with_seed(
                DeviceId::from("dev-desktop-main"),
                &crate::fake_hub::DEMO_DEVICE_SEED,
                h,
                ch,
            )
        }));

        // Drop connection and begin a deferred reconnect handshake (Hello sent, Challenge waiting).
        app.session.on_disconnected("temporary drop");
        app.session.transport.expect_fake().set_deferred(true);
        app.session.begin_connect().expect("send hello");
        assert!(matches!(
            app.session.connection.state(),
            ConnectionState::Handshaking { .. }
        ));
        assert!(app.session.transport.expect_fake().deliver_next());

        // User unpairs mid-handshake BEFORE polling the incoming Challenge!
        app.unpair_current_hub();
        assert!(app.is_unpaired());
        assert!(app.session.transport.expect_fake().is_closed());
        assert!(app.key_store.load(&hub_id).is_err());
        assert!(!cache.hub_dir(&hub_id).expect("dir").exists());

        // Polling after unpair must NOT sign, must NOT transition to Connected, must NOT write cache.
        app.poll_events();
        assert_eq!(sign_calls.load(Ordering::SeqCst), 0);
        assert!(app.is_unpaired());
        assert!(!cache.cache_path(&hub_id).expect("path").exists());

        // Even feeding a raw Challenge directly into ConnectionMachine MUST drop it with should_close.
        let step = app
            .session
            .connection
            .on_hub_frame(
                HubFrame::Challenge(AuthChallenge {
                    hub_id: hub_id.clone(),
                    nonce: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned(),
                }),
                |_| {
                    sign_calls.fetch_add(1, Ordering::SeqCst);
                    Err("must never be called".to_owned())
                },
            )
            .expect("terminal drops frame");
        assert!(step.should_close);
        assert!(step.outgoing.is_empty());
        assert_eq!(sign_calls.load(Ordering::SeqCst), 0);
        assert!(app.is_unpaired());
        assert!(!cache.cache_path(&hub_id).expect("path").exists());
    }

    // ---------------------------------------------------------------- Direction A v8 state machine tests

    #[test]
    fn today_route_and_inspector_lifecycle_syncs_buffers_and_widths() {
        let mut app = DesktopAppState::new_connected_demo();
        assert_eq!(app.route, DesktopRoute::MainChat);
        assert!(app.inspector.is_none());
        assert_eq!(app.inspector_width, InspectorWidth::Half);

        app.open_today();
        assert_eq!(app.route, DesktopRoute::Today);

        // Existing routes remain intact.
        app.open_waiting();
        assert_eq!(app.route, DesktopRoute::Waiting);
        app.open_seat();
        assert_eq!(app.route, DesktopRoute::Seat);
        app.open_pairing();
        assert_eq!(app.route, DesktopRoute::Pairing);
        app.open_today();
        assert_eq!(app.route, DesktopRoute::Today);

        // Clear cached buffers first to prove open_outbox_inspector & open_approval_inspector
        // synchronously initialize `outbox_drafts` and `viewed_approvals`.
        let ob_id = OutboxId::from("ob_harbor_vendor_2");
        let appr_id = ApprovalId::from("ap_send_vendor");
        app.outbox_drafts.clear();
        app.viewed_approvals.clear();

        app.open_outbox_inspector(ob_id.clone());
        assert_eq!(app.inspector, Some(InspectorState::Outbox(ob_id.clone())));
        assert_eq!(app.outbox_drafts[&ob_id].base_version, 1);
        assert_eq!(app.viewed_approvals[&appr_id].version, 1);

        let ask_id = ApprovalId::from("ap_ask_shift");
        app.open_approval_inspector(ask_id.clone());
        assert_eq!(
            app.inspector,
            Some(InspectorState::Approval(ask_id.clone()))
        );
        assert_eq!(app.viewed_approvals[&ask_id].version, 1);

        app.set_inspector_width(InspectorWidth::TwoThirds);
        assert_eq!(app.inspector_width, InspectorWidth::TwoThirds);

        app.select_thread(LaneId::from("th_harbor_sched"));
        app.open_diff_inspector(Some("src/scheduler/overnight.rs".to_owned()));
        assert_eq!(
            app.inspector,
            Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Diff))
        );
        assert!(app.show_diff);
        assert_eq!(
            app.selected_diff_file.as_deref(),
            Some("src/scheduler/overnight.rs")
        );

        app.open_progress_inspector();
        assert_eq!(
            app.inspector,
            Some(InspectorState::ThreadArtifact(ThreadArtifactTab::Progress))
        );
        assert!(app.show_progress);

        app.close_inspector();
        assert!(app.inspector.is_none());
        assert!(!app.show_progress);
    }

    #[test]
    fn html_artifact_inspector_reads_safe_html_and_rejects_traversal_non_html_dirs_and_oversize() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let mut app = DesktopAppState::new_connected_demo();

        // 1. Valid .html regular file loads verbatim with zero JS bridge injection.
        let valid_html_path = dir.path().join("report.html");
        let body = "<!doctype html><html><body><h1>周报</h1></body></html>";
        std::fs::write(&valid_html_path, body).expect("write html");
        let valid_str = valid_html_path.to_string_lossy().into_owned();
        app.open_html_artifact_inspector(valid_str.clone());
        assert_eq!(
            app.inspector,
            Some(InspectorState::ThreadArtifact(
                ThreadArtifactTab::HtmlPreview {
                    path: valid_str,
                    html: Some(body.to_owned()),
                    error: None,
                }
            ))
        );

        // 2. Valid .HTM (uppercase extension) also works.
        let htm_path = dir.path().join("brief.HTM");
        std::fs::write(&htm_path, "<p>ok</p>").expect("write htm");
        let htm_str = htm_path.to_string_lossy().into_owned();
        app.open_html_artifact_inspector(htm_str);
        assert!(matches!(
            &app.inspector,
            Some(InspectorState::ThreadArtifact(
                ThreadArtifactTab::HtmlPreview {
                    html: Some(h),
                    error: None,
                    ..
                }
            )) if h == "<p>ok</p>"
        ));

        // 3. Reject relative path, parent traversal (`..`), URL schemes, UNC paths.
        for bad in [
            "relative/report.html".to_owned(),
            format!("{}/../report.html", dir.path().display()),
            "https://example.com/report.html".to_owned(),
            "javascript:alert(1)".to_owned(),
            "//server/share/report.html".to_owned(),
            "-flag.html".to_owned(),
        ] {
            app.open_html_artifact_inspector(bad);
            assert!(matches!(
                &app.inspector,
                Some(InspectorState::ThreadArtifact(
                    ThreadArtifactTab::HtmlPreview {
                        html: None,
                        error: Some(_),
                        ..
                    }
                ))
            ));
        }

        // 4. Reject non-HTML sensitive config file.
        let secret_path = dir.path().join("secrets.env");
        std::fs::write(&secret_path, "TOKEN=fake-secret").expect("write env");
        app.open_html_artifact_inspector(secret_path.to_string_lossy().into_owned());
        assert!(matches!(
            &app.inspector,
            Some(InspectorState::ThreadArtifact(
                ThreadArtifactTab::HtmlPreview {
                    html: None,
                    error: Some(e),
                    ..
                }
            )) if e.contains(".html")
        ));

        // 5. Reject directory even if named `.html`.
        let html_dir = dir.path().join("folder.html");
        std::fs::create_dir(&html_dir).expect("mkdir");
        app.open_html_artifact_inspector(html_dir.to_string_lossy().into_owned());
        assert!(matches!(
            &app.inspector,
            Some(InspectorState::ThreadArtifact(
                ThreadArtifactTab::HtmlPreview {
                    html: None,
                    error: Some(e),
                    ..
                }
            )) if e.contains("目录")
        ));

        // 6. Reject file exceeding 2 MiB limit.
        let big_html = dir.path().join("huge.html");
        let big_bytes = vec![b'a'; (MAX_HTML_PREVIEW_BYTES as usize) + 1];
        std::fs::write(&big_html, &big_bytes).expect("write huge");
        app.open_html_artifact_inspector(big_html.to_string_lossy().into_owned());
        assert!(matches!(
            &app.inspector,
            Some(InspectorState::ThreadArtifact(
                ThreadArtifactTab::HtmlPreview {
                    html: None,
                    error: Some(e),
                    ..
                }
            )) if e.contains("2 MiB")
        ));

        // 7. Reject invalid UTF-8 .html file.
        let bad_utf8 = dir.path().join("binary.html");
        std::fs::write(&bad_utf8, [0xFFu8, 0xFE, 0x00, 0x01]).expect("write bin");
        app.open_html_artifact_inspector(bad_utf8.to_string_lossy().into_owned());
        assert!(matches!(
            &app.inspector,
            Some(InspectorState::ThreadArtifact(
                ThreadArtifactTab::HtmlPreview {
                    html: None,
                    error: Some(e),
                    ..
                }
            )) if e.contains("UTF-8")
        ));

        // 8. On Unix, reject a `.html` symlink pointing to a sensitive `.env` file!
        #[cfg(unix)]
        {
            let link_path = dir.path().join("sneaky.html");
            std::os::unix::fs::symlink(&secret_path, &link_path).expect("symlink");
            app.open_html_artifact_inspector(link_path.to_string_lossy().into_owned());
            assert!(matches!(
                &app.inspector,
                Some(InspectorState::ThreadArtifact(
                    ThreadArtifactTab::HtmlPreview {
                        html: None,
                        error: Some(e),
                        ..
                    }
                )) if e.contains("符号链接") || e.contains("敏感")
            ));
        }
    }

    #[test]
    fn high_concurrency_sidebar_today_board_running_popover_palette_and_toast() {
        use ut_protocol::api::types::{Domain, RoleName, RunId};
        use ut_protocol::api::views::{PatrolView, ProjectConfigState, ThreadKind};

        let cache_dir = tempfile::TempDir::new().expect("tempdir");
        let cache = HubCacheStore::new(cache_dir.path());
        let mut app = DesktopAppState::new_connected_demo_with_cache(cache.clone());

        // Add 10 extra projects (12 total) across multiple groups + blank group.
        for i in 0..10 {
            let pid = ProjectId(format!("proj-extra-{i:02}"));
            let group = match i % 3 {
                0 => Some("客户交付".to_owned()),
                1 => Some("基础设施".to_owned()),
                _ => Some("   ".to_owned()), // blank -> must bucket into "未分组"
            };
            let patrol_status = if i == 1 {
                PatrolStatus::Failed
            } else {
                PatrolStatus::Ok
            };
            let summary = if i == 2 {
                Some("卡点：等待上游接口文档".to_owned())
            } else {
                Some("本周无卡点".to_owned())
            };
            app.session.store.projects.insert(
                pid.clone(),
                ProjectView {
                    id: pid.clone(),
                    name: format!("扩展项目 {i:02}"),
                    group,
                    dirs: Vec::new(),
                    config: ProjectConfigState {
                        path: None,
                        hash: None,
                        error: None,
                    },
                    patrol: PatrolView {
                        status: patrol_status,
                        last_at: None,
                        next_due_at: None,
                        summary,
                    },
                    actions: Vec::new(),
                    sources: Vec::new(),
                    default_role: RoleName::Main,
                    outbox_pending: 0,
                },
            );
            if i == 0 {
                // Active running thread under proj-extra-00 with searchable title.
                let lid = LaneId::from("th_extra_running");
                app.session.store.threads.insert(
                    lid.clone(),
                    ThreadView {
                        id: lid,
                        kind: ThreadKind::General,
                        domain: Domain::Work,
                        title: Some("排查支付回调超时".to_owned()),
                        project_id: Some(pid),
                        role: RoleName::Main,
                        agent_override: None,
                        status: ThreadStatus::Running,
                        pinned: false,
                        created_at: 1_765_000_000_000,
                        last_item_at: Some(1_765_000_100_000),
                        task_id: None,
                        workdir: None,
                        current_run: Some(RunId::from("run_live_1")),
                        queued_inputs: 0,
                    },
                );
            }
        }

        // Group `proj-harbor-roster` into "基础设施".
        assert!(app.set_project_group(
            ProjectId::from("proj-harbor-roster"),
            Some("基础设施".to_owned())
        ));

        // 1. Grouping order: named groups sorted alphabetically, "未分组" always last.
        let grouped = app.grouped_projects();
        let group_names: Vec<&str> = grouped.iter().map(|(g, _)| g.as_str()).collect();
        assert_eq!(
            group_names,
            vec!["基础设施", "客户交付", UNGROUPED_PROJECT_LABEL]
        );
        let total_grouped: usize = grouped.iter().map(|(_, ps)| ps.len()).sum();
        assert_eq!(total_grouped, 12);

        // 2. Sidebar keyword filter matches group name, project name, AND child thread title (case-insensitive).
        app.set_sidebar_filter("支付回调");
        let by_thread = app.grouped_projects();
        assert_eq!(by_thread.len(), 1);
        assert_eq!(by_thread[0].0, "客户交付");
        assert_eq!(by_thread[0].1.len(), 1);
        assert_eq!(by_thread[0].1[0].id, ProjectId::from("proj-extra-00"));

        app.set_sidebar_filter("客户交付");
        let by_group = app.grouped_projects();
        assert_eq!(by_group.len(), 1);
        assert_eq!(by_group[0].0, "客户交付");
        assert_eq!(by_group[0].1.len(), 4);

        // 3. `sidebar_active_only` retains only projects with running/review threads or pending outbox/waiting.
        app.set_sidebar_filter("");
        app.toggle_sidebar_active_only();
        assert!(app.sidebar_active_only);
        let active_ids: Vec<ProjectId> = app
            .grouped_projects()
            .into_iter()
            .flat_map(|(_, ps)| ps)
            .map(|p| p.id.clone())
            .collect();
        assert!(active_ids.contains(&ProjectId::from("proj-harbor-roster")));
        assert!(active_ids.contains(&ProjectId::from("proj-extra-00")));
        assert!(!active_ids.contains(&ProjectId::from("proj-ops-handbook")));
        app.toggle_sidebar_active_only();

        // 4. Independent UI toggles (theme, collapse, multi-project expand, >4 thread fold, popover).
        assert!(!app.theme_dark);
        app.toggle_theme();
        assert!(app.theme_dark);
        app.toggle_group_collapsed("客户交付");
        assert!(app.collapsed_groups.contains("客户交付"));
        app.toggle_group_collapsed("客户交付");
        assert!(!app.collapsed_groups.contains("客户交付"));

        app.toggle_project_expanded(ProjectId::from("proj-harbor-roster"));
        app.toggle_project_expanded(ProjectId::from("proj-ops-handbook"));
        assert_eq!(app.expanded_projects.len(), 2);

        app.toggle_show_all_threads(ProjectId::from("proj-harbor-roster"));
        assert!(
            app.show_all_threads
                .contains(&ProjectId::from("proj-harbor-roster"))
        );

        app.toggle_running_popover();
        assert!(app.running_popover_open);

        // 5. `today_board_projects`: Attention excludes "本周无卡点" idle projects, includes
        //    pending outbox (`proj-harbor-roster`), running (`proj-extra-00`), failed patrol (`proj-extra-01`),
        //    and blocker hint (`proj-extra-02`).
        app.set_today_board_tab(TodayBoardTab::Attention);
        let attention_ids: Vec<ProjectId> = app
            .today_board_projects()
            .into_iter()
            .map(|p| p.id.clone())
            .collect();
        assert!(attention_ids.contains(&ProjectId::from("proj-harbor-roster")));
        assert!(attention_ids.contains(&ProjectId::from("proj-extra-00")));
        assert!(attention_ids.contains(&ProjectId::from("proj-extra-01")));
        assert!(attention_ids.contains(&ProjectId::from("proj-extra-02")));
        assert!(!attention_ids.contains(&ProjectId::from("proj-ops-handbook")));
        assert!(!attention_ids.contains(&ProjectId::from("proj-extra-03")));

        app.set_today_board_tab(TodayBoardTab::All);
        assert_eq!(app.today_board_projects().len(), 12);
        app.set_today_board_tab(TodayBoardTab::Grouped);
        assert_eq!(app.today_board_projects().len(), 12);

        // 6. `running_and_review_threads`: running thread comes first, followed by pending-review thread.
        let active_threads = app.running_and_review_threads();
        let active_lanes: Vec<&str> = active_threads.iter().map(|t| t.id.0.as_str()).collect();
        assert_eq!(active_lanes, vec!["th_extra_running", "th_harbor_api"]);

        // 7. `command_palette_results`: includes fixed entries (`今日`, `主对话`, `席位与连接`),
        //    all projects, all threads, and all waiting items.
        app.open_command_palette();
        assert!(app.command_palette_open);
        let all_palette = app.command_palette_results();
        assert!(all_palette.iter().any(|p| p.title == "今日"));
        assert!(all_palette.iter().any(|p| p.title == "主对话"));
        assert!(all_palette.iter().any(|p| p.title == "席位与连接"));
        assert!(all_palette.iter().any(|p| p.category == "项目"));
        assert!(all_palette.iter().any(|p| p.category == "线程"));
        assert!(all_palette.iter().any(|p| p.category == "待定夺"));

        app.set_command_palette_query("支付回调");
        let filtered_palette = app.command_palette_results();
        assert_eq!(filtered_palette.len(), 1);
        assert_eq!(
            filtered_palette[0].target,
            PaletteTarget::Thread(LaneId::from("th_extra_running"))
        );
        let target = filtered_palette[0].target.clone();
        app.select_palette_item(target);
        assert!(!app.command_palette_open);
        assert!(app.command_palette_query.is_empty());
        assert_eq!(app.active_lane, LaneId::from("th_extra_running"));

        // 8. Single-slot in-place toast replacement & dismiss.
        let id1 = app.push_toast("第一条提示", ToastTone::Neutral);
        let id2 = app.push_toast("第二条替换提示", ToastTone::Positive);
        assert!(id2 > id1);
        assert_eq!(
            app.toast,
            Some(ToastNotice {
                id: id2,
                text: "第二条替换提示".to_owned(),
                tone: ToastTone::Positive,
            })
        );
        app.dismiss_toast();
        assert!(app.toast.is_none());

        // 9. Pure in-memory UI fields must NEVER pollute `cache.json` (`HubCacheSnapshot`).
        app.session.persist_cache();
        let hub_id = app.session.store.hub_id.clone();
        let raw_cache = std::fs::read_to_string(cache.cache_path(&hub_id).expect("path"))
            .expect("read cache.json");
        for forbidden in [
            "theme_dark",
            "sidebar_filter",
            "collapsed_groups",
            "expanded_projects",
            "command_palette",
            "today_board_tab",
            "inspector",
        ] {
            assert!(
                !raw_cache.contains(forbidden),
                "cache.json must stay clean of in-memory UI state `{forbidden}`"
            );
        }
    }

    #[test]
    fn outbox_ai_revise_updates_buffer_version_approval_and_protects_unsaved_manual_edits() {
        for split in [false, true] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");

            // 1. Unsaved manual edits MUST block AI revise without discarding manual text.
            let manual_edit = "我手工改过的草稿内容，绝对不能丢失。".to_owned();
            app.set_outbox_draft(ob_id.clone(), manual_edit.clone());
            app.set_outbox_ai_instruction(ob_id.clone(), "语气更委婉一点".to_owned());
            assert!(!app.revise_outbox_with_ai(ob_id.clone(), "语气更委婉一点".to_owned()));
            assert_eq!(app.outbox_draft_text(&ob_id), manual_edit);
            assert_eq!(
                app.outbox_ai_instructions.get(&ob_id).map(String::as_str),
                Some("语气更委婉一点")
            );
            assert!(!app.outbox_ai_pending.contains(&ob_id));
            assert_eq!(app.session.store.outbox[&ob_id].draft_version, 1);
            assert_eq!(app.toast.as_ref().map(|t| t.tone), Some(ToastTone::Danger));

            // Save manual edit first -> moves to v2 cleanly.
            app.save_outbox_edit(ob_id.clone());
            flush_split_events(&mut app);
            assert_eq!(app.session.store.outbox[&ob_id].draft_version, 2);
            assert!(!app.outbox_has_unsaved_edits(&ob_id));

            // 2. Empty instruction is rejected cleanly.
            assert!(!app.revise_outbox_with_ai(ob_id.clone(), "   ".to_owned()));
            assert!(!app.outbox_ai_pending.contains(&ob_id));

            // 3. Deferred AI revise marks `outbox_ai_pending`, then updates draft buffer & approval on reply.
            app.session.transport.expect_fake().set_deferred(true);
            assert!(app.revise_outbox_with_ai(ob_id.clone(), "语气更委婉一点".to_owned()));
            assert!(app.outbox_ai_pending.contains(&ob_id));
            // Duplicate click while pending is ignored.
            assert!(!app.revise_outbox_with_ai(ob_id.clone(), "再改一遍".to_owned()));

            app.session.transport.expect_fake().deliver_all();
            app.poll_events();
            flush_split_events(&mut app);
            assert!(!app.outbox_ai_pending.contains(&ob_id));
            assert_eq!(app.session.store.outbox[&ob_id].draft_version, 3);
            assert_eq!(app.outbox_drafts[&ob_id].base_version, 3);
            assert_eq!(
                app.outbox_draft_text(&ob_id),
                app.session.store.outbox[&ob_id].text
            );
            assert!(
                app.outbox_draft_text(&ob_id)
                    .contains("我手工改过的草稿内容")
            );
            assert!(app.outbox_draft_text(&ob_id).contains("随时沟通"));
            assert_eq!(app.viewed_approvals[&appr_id].version, 3);
            assert!(!app.outbox_ai_instructions.contains_key(&ob_id));
            assert_eq!(
                app.toast.as_ref().map(|t| t.tone),
                Some(ToastTone::Positive)
            );
        }
    }

    #[test]
    fn project_group_set_updates_store_via_write_queue_and_clears_to_ungrouped() {
        let mut app = DesktopAppState::new_connected_demo();
        let pid = ProjectId::from("proj-ops-handbook");
        assert_eq!(app.session.store.projects[&pid].group, None);

        // Deferred delivery verifies `ProjectGroupSet` flows through `WriteQueue`.
        app.session.transport.expect_fake().set_deferred(true);
        assert!(app.set_project_group(pid.clone(), Some("  知识运维  ".to_owned())));
        assert_eq!(app.session.write_queue.active_count(), 1);
        app.session.transport.expect_fake().deliver_all();
        app.poll_events();
        assert_eq!(app.session.write_queue.active_count(), 0);
        assert_eq!(
            app.session.store.projects[&pid].group.as_deref(),
            Some("知识运维")
        );
        assert_eq!(
            app.toast.as_ref().map(|t| t.tone),
            Some(ToastTone::Positive)
        );
        assert!(
            app.grouped_projects()
                .iter()
                .any(|(g, ps)| { g == "知识运维" && ps.iter().any(|p| p.id == pid) })
        );

        // Clearing group returns project to "未分组".
        app.session.transport.expect_fake().set_deferred(false);
        assert!(app.set_project_group(pid.clone(), None));
        assert_eq!(app.session.store.projects[&pid].group, None);
        assert!(
            app.grouped_projects()
                .iter()
                .any(|(g, ps)| { g == UNGROUPED_PROJECT_LABEL && ps.iter().any(|p| p.id == pid) })
        );
    }

    #[test]
    fn one_click_send_outbox_chains_preflight_and_approve_and_blocks_unsafe_or_failed_drafts() {
        use ut_protocol::api::views::FeishuCardSpec;

        // 1. Unpreflighted outbox -> one click chains OutboxPreflight -> ApprovalDecide(Approve)
        //    in immediate, deferred, AND split-batch modes!
        for (deferred, split) in [(false, false), (true, false), (true, true)] {
            let mut app = DesktopAppState::new_connected_demo();
            app.session
                .transport
                .expect_fake()
                .set_split_reply_and_events(split);
            app.session.transport.expect_fake().set_deferred(deferred);
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");
            assert!(app.session.store.outbox[&ob_id].preflight.is_none());

            assert!(app.one_click_send_outbox(ob_id.clone()));
            if deferred {
                // Step 1: deliver OutboxPreflight -> auto-chains ApprovalDecide.
                assert_eq!(app.session.transport.expect_fake().deliver_all(), 1);
                app.poll_events();
                flush_split_events(&mut app);
                // Step 2: deliver the chained ApprovalDecide.
                assert_eq!(app.session.transport.expect_fake().deliver_all(), 1);
                app.poll_events();
                flush_split_events(&mut app);
            }
            assert!(
                app.session.store.outbox[&ob_id]
                    .preflight
                    .as_ref()
                    .is_some_and(|p| p.ok)
            );
            assert_eq!(
                app.session.store.outbox[&ob_id].status,
                OutboxStatus::Approved
            );
            assert_eq!(
                app.session.store.approvals[&appr_id].status,
                ApprovalStatus::Approved
            );
        }

        // 2. Already-preflighted outbox -> approves directly without re-running preflight.
        {
            let mut app = DesktopAppState::new_connected_demo();
            let ob_id = OutboxId::from("ob_harbor_team_1");
            let appr_id = ApprovalId::from("ap_send_team");
            app.run_outbox_preflight(ob_id.clone());
            assert!(
                app.session.store.outbox[&ob_id]
                    .preflight
                    .as_ref()
                    .is_some_and(|p| p.ok)
            );
            app.session.transport.expect_fake().set_deferred(true);
            assert!(app.one_click_send_outbox(ob_id.clone()));
            // Exactly 1 outbound command (ApprovalDecide directly, no redundant OutboxPreflight).
            assert_eq!(
                app.session.transport.expect_fake().pending_outbound_count(),
                1
            );
            app.session.transport.expect_fake().deliver_all();
            app.poll_events();
            assert_eq!(
                app.session.store.outbox[&ob_id].status,
                OutboxStatus::Approved
            );
            assert_eq!(
                app.session.store.approvals[&appr_id].status,
                ApprovalStatus::Approved
            );
        }

        // 3. Unsaved manual edits -> saves via OutboxEdit first and stops to prompt review.
        {
            let mut app = DesktopAppState::new_connected_demo();
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            app.set_outbox_draft(ob_id.clone(), "手动修订后的邮件正文。".to_owned());
            assert!(!app.one_click_send_outbox(ob_id.clone()));
            assert_eq!(app.session.store.outbox[&ob_id].draft_version, 2);
            assert_eq!(
                app.session.store.outbox[&ob_id].status,
                OutboxStatus::QueuedUnsent
            );
            assert!(!app.outbox_has_unsaved_edits(&ob_id));
            // Clicking a second time now sends v2 cleanly!
            assert!(app.one_click_send_outbox(ob_id.clone()));
            assert_eq!(
                app.session.store.outbox[&ob_id].status,
                OutboxStatus::Approved
            );
        }

        // 4. Local defensive blocks: hash mismatch, empty body, internal ID, non-Feishu feishu_card.
        {
            // 4a. Hash mismatch
            let mut app = DesktopAppState::new_connected_demo();
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            app.session
                .store
                .outbox
                .get_mut(&ob_id)
                .unwrap()
                .content_hash = "0".repeat(64);
            assert!(!app.one_click_send_outbox(ob_id.clone()));
            assert_eq!(
                app.session.store.outbox[&ob_id].status,
                OutboxStatus::QueuedUnsent
            );
            assert!(
                app.toast
                    .as_ref()
                    .is_some_and(|t| t.tone == ToastTone::Danger && t.text.contains("哈希锁"))
            );

            // 4b. Unresolved internal ID (`ou_` / `oc_` / `om_`)
            let mut app = DesktopAppState::new_connected_demo();
            let ob_id = OutboxId::from("ob_harbor_team_1");
            {
                let ob = app.session.store.outbox.get_mut(&ob_id).unwrap();
                ob.text = "请找 ou_fake_alex 确认".to_owned();
                ob.content_hash = compute_outbox_hash(
                    ob.identity,
                    ob.channel,
                    &ob.target.display,
                    &ob.meta,
                    &ob.text,
                );
            }
            app.sync_outbox_to_latest(&ob_id);
            assert!(!app.one_click_send_outbox(ob_id.clone()));
            assert!(
                app.toast
                    .as_ref()
                    .is_some_and(|t| t.tone == ToastTone::Danger && t.text.contains("内部 ID"))
            );

            // 4c. Non-Feishu channel with `feishu_card`
            let mut app = DesktopAppState::new_connected_demo();
            let ob_id = OutboxId::from("ob_harbor_vendor_2"); // Email
            {
                let ob = app.session.store.outbox.get_mut(&ob_id).unwrap();
                ob.meta.feishu_card = Some(FeishuCardSpec {
                    header: "不应发到邮件的卡片".to_owned(),
                    tag: None,
                    tone: None,
                    fields: Vec::new(),
                    note: None,
                    actions: Vec::new(),
                });
                ob.content_hash = compute_outbox_hash(
                    ob.identity,
                    ob.channel,
                    &ob.target.display,
                    &ob.meta,
                    &ob.text,
                );
            }
            app.sync_outbox_to_latest(&ob_id);
            assert!(!app.one_click_send_outbox(ob_id.clone()));
            assert!(
                app.toast
                    .as_ref()
                    .is_some_and(|t| t.tone == ToastTone::Danger && t.text.contains("feishu_card"))
            );

            // 4d. Server preflight returns `ok == false` -> blocks auto-approve and surfaces failed checks.
            let mut app = DesktopAppState::new_connected_demo();
            let ob_id = OutboxId::from("ob_harbor_vendor_2");
            let appr_id = ApprovalId::from("ap_send_vendor");
            // Corrupt hub-side hash (client store still holds valid v2 hash) so hub preflight fails.
            app.session
                .transport
                .expect_fake()
                .hub
                .outbox
                .get_mut(&ob_id)
                .unwrap()
                .content_hash = "f".repeat(64);
            assert!(!app.one_click_send_outbox(ob_id.clone()));
            assert_eq!(
                app.session.store.approvals[&appr_id].status,
                ApprovalStatus::Pending
            );
            assert!(app.toast.as_ref().is_some_and(|t| {
                t.tone == ToastTone::Danger && t.text.contains("预检未通过，已阻断发出")
            }));
        }
    }
}
