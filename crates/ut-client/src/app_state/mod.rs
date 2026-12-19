//! UI-independent desktop workbench controller backed by [`ClientSession`] and `/api/v1` types
//! (`docs/tech/12-rust-migration.md` §5.1).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read as _;
use std::path::{Component as PathComponent, Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use ut_protocol::api::project::{ActionNodeKeyword, ActionNodeSel};
use ut_protocol::api::types::{
    ActionId, AgentId, AgentSlot, AgentSpec, ApprovalId, BlobRef, ClientOpId, DeviceId, DeviceRole,
    HandshakeRefusal, HubId, InputId, ItemId, LaneId, OutboxId, ProjectId, RefusalReason, RoleName,
    Seq, TsMs,
};
use ut_protocol::api::views::{
    ApprovalKind, ApprovalStatus, ApprovalView, BriefingView, BrowserMcpStatusView, ChannelKind,
    ComponentState, EntityView, FeishuCardSpec, FiveRingsView, HubDiagnosticsView, HubSettingsView, Identity,
    KbHitView, KbOverviewView, KbSearchReply, OutboxStatus, OutboxView, OwnerChartView,
    PatrolStatus, ProjectEventCategory, ProjectEventView, ProjectStatusSnapshot, ProjectView,
    ReviewStatus, ReviewVerdict, RuleCandidateView, SeatPhase, SeatView, SeatWait,
    SelfPageContentView, SkillEntry, SourceRead, SourceView, SourcesStatusReply, ThreadKind,
    ThreadStatus, ThreadView, WaitingKind, WaitingView,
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
use crate::store::{HubCacheStore, PendingActionKind, PendingActionSnapshot};
use crate::workbench::{AttachmentMeta, ComposerState, DEMO_STREAM_CHUNKS, DiffViewMode};
use crate::write_queue::{QueuedWriteStatus, WriteOutcome};

/// Default timeline day-bucketing offset (UTC+8, see `DesktopAppState::timeline_utc_offset_minutes`).
pub const DEFAULT_TIMELINE_UTC_OFFSET_MINUTES: i32 = 8 * 60;

/// Unassigned events loaded for the `今日` folio.
pub const UNASSIGNED_EVENTS_LIMIT: u32 = 50;

/// Events loaded per project dossier timeline.
pub const PROJECT_EVENTS_LIMIT: u32 = 100;

/// Minimum `⌘K` query length (in chars) before searching `ut-kb`.
pub const KB_SEARCH_MIN_CHARS: usize = 2;

/// Default TTL (10 minutes) for an approval clicked while offline before it expires without auto-send.
pub const DEFAULT_OFFLINE_APPROVAL_TTL_MS: i64 = 10 * 60 * 1_000;

/// Maximum number of 64 KiB `BlobPut` chunks transmitted within a single [`DesktopAppState::poll_events`]
/// call so large uploads never monopolize a single UI event loop tick (Round 4 #1 / N7).
pub const MAX_UPLOAD_CHUNKS_PER_POLL: usize = 4;

/// Maximum local HTML artifact size (64 MiB) permitted in the right-hand `活页` WebView (Issue #483).
/// Files larger than [`INLINE_HTML_FALLBACK_MAX_BYTES`] are served directly from disk by the
/// loopback static server without loading their bytes into `DesktopAppState` RAM.
pub const MAX_HTML_PREVIEW_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum local HTML size kept inline as a fallback `String` when no local server URL is used.
const INLINE_HTML_FALLBACK_MAX_BYTES: u64 = 256 * 1024;

/// Group label assigned to pinned projects shown at the top of the sidebar.
pub const PINNED_PROJECT_LABEL: &str = "已置顶";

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

/// What the project route shows (Direction A v8): the single-column narrative dossier, or the
/// workbench of one of its threads. The old `档案 | 线程 | 发件箱 | 动作` tab bar is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProjectMode {
    #[default]
    Dossier,
    Thread,
}

/// In-memory form state for the centered `新建项目` modal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateProjectModalState {
    pub open: bool,
    pub name: String,
    pub group: Option<String>,
    pub creating_new_group: bool,
    pub new_group_name: String,
    pub path: String,
    pub summary: String,
    pub error: Option<String>,
}

/// Top-level route active in the desktop main pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopRoute {
    /// Pure decision & cross-project overview board without a bottom chat composer (D26).
    Today,
    /// Global main conversation (`console:main`).
    MainChat,
    /// A project: its narrative dossier, or one of its threads.
    Project {
        project_id: ProjectId,
        mode: ProjectMode,
    },
    /// Global waiting queue (`等你 N`).
    Waiting,
    /// Global seat & node status overview.
    Seat,
    /// Pairing, identity keystore, connected devices, and G5 connection status.
    Pairing,
    /// Dedicated T3 Code-style Settings workspace.
    Settings(SettingsSection),
    /// S3 read-only Knowledge Base Explorer (`ut-kb`).
    Knowledge,
    /// S3 cross-project 5-column Kanban board.
    Board,
    /// S3 Five-Ring (`办 / 读 / 参 / 觉 / 改`) operational overview.
    FiveRings,
    /// S3 owner-only chart & `self/` workspace.
    Chart,
}

/// Width preset for the on-demand right-hand `活页` (Inspector) pane: its share of the stage
/// (`½` = 55%, `⅔` = 70%, as in the Direction A v8 prototype).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InspectorWidthPreset {
    #[default]
    Half,
    TwoThirds,
}

/// Sidebar drag range and default (pt).
pub const SIDEBAR_MIN_WIDTH: f32 = 200.0;
pub const SIDEBAR_MAX_WIDTH: f32 = 440.0;
pub const SIDEBAR_DEFAULT_WIDTH: f32 = 276.0;
/// `活页` drag range: at least this many pt, at most this share of the stage.
pub const INSPECTOR_MIN_WIDTH: f32 = 320.0;
pub const INSPECTOR_MAX_FRACTION: f32 = 0.78;

/// Clamps a dragged `活页` width to `[INSPECTOR_MIN_WIDTH, INSPECTOR_MAX_FRACTION × stage]`.
pub fn clamp_inspector_width(width: f32, stage_width: f32) -> f32 {
    let max = (stage_width * INSPECTOR_MAX_FRACTION).max(INSPECTOR_MIN_WIDTH);
    width.clamp(INSPECTOR_MIN_WIDTH, max)
}

impl InspectorWidthPreset {
    /// Fraction of the stage (main column + inspector) taken by the inspector.
    pub const fn fraction(self) -> f32 {
        match self {
            Self::Half => 0.55,
            Self::TwoThirds => 0.70,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Half => "½",
            Self::TwoThirds => "⅔",
        }
    }
}

/// Active thread artifact tab rendered inside the right-hand `活页` (Inspector) (D26).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadArtifactTab {
    HtmlPreview {
        path: String,
        /// Optional `?query` / `#fragment` preserved from `file://` or Markdown links (Issue #483).
        url_suffix: Option<String>,
        html: Option<String>,
        error: Option<String>,
    },
    Diff,
    Progress,
    /// `产物与文件`: the thread's artifacts, the project directory, and a preview (default tab).
    Files,
}

/// On-demand right-hand contextual `活页` (Inspector) target (D26).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InspectorState {
    Outbox(OutboxId),
    Approval(ApprovalId),
    ThreadArtifact(ThreadArtifactTab),
    /// A project timeline (or unassigned) event, read-only evidence card.
    Event(ProjectEventView),
    /// A `⌘K` knowledge-base hit, read-only quote card.
    KbHit(KbHitView),
    /// A declarative project view (`ut-project.yaml views:`, Issue #464): static HTML or loopback app.
    ProjectView {
        project_id: ProjectId,
        view_id: String,
    },
}

/// Project board tab on the `今日` folio (Direction A v8: `需关注 | 今日有动静 | 全部项目 | 按分组`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TodayProjectTab {
    #[default]
    Attention,
    ActiveToday,
    All,
    ByGroup,
}

impl TodayProjectTab {
    pub const ALL: [Self; 4] = [Self::Attention, Self::ActiveToday, Self::All, Self::ByGroup];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Attention => "需关注",
            Self::ActiveToday => "今日有动静",
            Self::All => "全部项目",
            Self::ByGroup => "按分组",
        }
    }

    pub const fn test_id(self) -> &'static str {
        match self {
            Self::Attention => "board-tab-attention",
            Self::ActiveToday => "board-tab-today",
            Self::All => "board-tab-all",
            Self::ByGroup => "board-tab-grouped",
        }
    }
}

/// Filter pills on the dossier event timeline (`全部 | 卡点 | 决定与推进`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProjectTimelineFilter {
    #[default]
    All,
    Blockers,
    DecisionsAndProgress,
}

impl ProjectTimelineFilter {
    pub const ALL: [Self; 3] = [Self::All, Self::Blockers, Self::DecisionsAndProgress];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Blockers => "卡点",
            Self::DecisionsAndProgress => "决定与推进",
        }
    }

    pub const fn test_id(self) -> &'static str {
        match self {
            Self::All => "tl-filter-all",
            Self::Blockers => "tl-filter-blockers",
            Self::DecisionsAndProgress => "tl-filter-decisions",
        }
    }

    pub fn matches(self, category: ProjectEventCategory) -> bool {
        match self {
            Self::All => true,
            Self::Blockers => category == ProjectEventCategory::Blocker,
            Self::DecisionsAndProgress => matches!(
                category,
                ProjectEventCategory::Decision | ProjectEventCategory::Progress
            ),
        }
    }
}

/// Tab of the centered `席位 · 配对 · 规则 · 技能` modal (Direction A v8 `renderSeatModal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SeatModalTab {
    #[default]
    Seat,
    Pairing,
    Rules,
    /// Local skills and configured MCP servers (`Query::SkillsList`).
    Skills,
}

impl SeatModalTab {
    pub const ALL: [Self; 4] = [Self::Seat, Self::Pairing, Self::Rules, Self::Skills];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Seat => "席位与探针",
            Self::Pairing => "配对与设备",
            Self::Rules => "长期规则",
            Self::Skills => "技能与 MCP",
        }
    }

    pub const fn test_id(self) -> &'static str {
        match self {
            Self::Seat => "seat-modal-tab-seat",
            Self::Pairing => "seat-modal-tab-pairing",
            Self::Rules => "seat-modal-tab-rules",
            Self::Skills => "seat-modal-tab-skills",
        }
    }
}

/// One entry of the composer's agent / model picker. `agent: None` follows the role default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentPreset {
    /// Stable picker value.
    pub value: &'static str,
    /// Picker section.
    pub group: &'static str,
    /// Row title.
    pub label: &'static str,
    pub agent: Option<&'static str>,
    /// Passed to the agent as is; `None` keeps the agent's own default.
    pub model: Option<&'static str>,
}

/// Picker value of the role-default entry.
pub const AGENT_PRESET_DEFAULT: &str = "default";

/// Agent / model presets for one thread (`Command::ThreadSetAgent`). Only names the agents accept
/// as they are (Claude Code's model aliases); agy keeps its own model choice.
pub const AGENT_PRESETS: [AgentPreset; 6] = [
    AgentPreset {
        value: AGENT_PRESET_DEFAULT,
        group: "角色",
        label: "默认（跟随角色）",
        agent: None,
        model: None,
    },
    AgentPreset {
        value: "agy",
        group: "agy",
        label: "agy",
        agent: Some("agy"),
        model: None,
    },
    AgentPreset {
        value: "claude-agent-acp",
        group: "Claude Code",
        label: "claude-agent-acp",
        agent: Some("claude-agent-acp"),
        model: None,
    },
    AgentPreset {
        value: "claude-agent-acp:opus",
        group: "Claude Code",
        label: "claude-agent-acp · opus",
        agent: Some("claude-agent-acp"),
        model: Some("opus"),
    },
    AgentPreset {
        value: "claude-agent-acp:sonnet",
        group: "Claude Code",
        label: "claude-agent-acp · sonnet",
        agent: Some("claude-agent-acp"),
        model: Some("sonnet"),
    },
    AgentPreset {
        value: "claude-agent-acp:haiku",
        group: "Claude Code",
        label: "claude-agent-acp · haiku",
        agent: Some("claude-agent-acp"),
        model: Some("haiku"),
    },
];

/// Picker value for an agent override: `agent` or `agent:model`.
pub fn agent_spec_value(spec: Option<&AgentSpec>) -> String {
    match spec {
        None => AGENT_PRESET_DEFAULT.to_owned(),
        Some(s) => match s.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            Some(m) => format!("{}:{m}", s.agent.0),
            None => s.agent.0.clone(),
        },
    }
}

/// Short pill label for an agent override (`默认` when the role decides).
pub fn agent_spec_label(spec: Option<&AgentSpec>) -> String {
    match spec {
        None => "默认".to_owned(),
        Some(s) => {
            let mut label = match s.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
                Some(m) => format!("{} · {m}", s.agent.0),
                None => s.agent.0.clone(),
            };
            if let Some(t) = s.thinking.as_deref().filter(|t| !t.trim().is_empty()) {
                label.push_str(&format!(" · 思考{}", thinking_label(t)));
            }
            label
        }
    }
}

/// Parses a picker value back into an override (`None` = role default).
pub fn agent_spec_from_value(value: &str) -> Option<AgentSpec> {
    let value = value.trim();
    if value.is_empty() || value == AGENT_PRESET_DEFAULT {
        return None;
    }
    let (agent, model) = match value.split_once(':') {
        Some((a, m)) => (a, Some(m.to_owned()).filter(|m| !m.is_empty())),
        None => (value, None),
    };
    Some(AgentSpec {
        agent: AgentId::from(agent),
        model,
        thinking: None,
    })
}

/// One-click `今日进展同步` prompt from the dossier: drafts only, the send goes through approval.
pub fn progress_sync_prompt(project_name: &str) -> String {
    format!(
        "起草「{project_name}」今日进展同步：汇总今天的推进、决定与卡点，写成一条待批的同步草稿，不要直接发出。"
    )
}

/// Title for a thread dispatched from a prompt: its first line, at most 28 chars.
pub fn thread_title_from_prompt(prompt: &str) -> String {
    let line = prompt.trim().lines().next().unwrap_or("").trim();
    let mut title: String = line.chars().take(28).collect();
    if line.chars().count() > 28 {
        title.push('…');
    }
    title
}

/// Intent of the dossier's bottom floating composer (`派活开线程` | `记一笔决定`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DossierComposerMode {
    #[default]
    SpawnThread,
    RecordNote {
        category: ProjectEventCategory,
    },
}

/// Categories a user can pick when recording a note on the dossier timeline.
pub const NOTE_CATEGORIES: [ProjectEventCategory; 4] = [
    ProjectEventCategory::Decision,
    ProjectEventCategory::Blocker,
    ProjectEventCategory::Progress,
    ProjectEventCategory::Note,
];

/// One calendar day of the dossier timeline (`今天` / `昨天` / `YYYY-MM-DD`), newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineDayGroup {
    /// Days since the Unix epoch in the timeline's local offset (stable key).
    pub day: i64,
    pub label: String,
    pub events: Vec<ProjectEventView>,
}

/// What a project row signals on the `今日` board ([`DesktopAppState::project_signal`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectSignal {
    /// Patrol failed or the project file does not parse.
    Danger,
    /// Something waits on me: approvals, pending outbox, a blocker in the patrol summary.
    Attention,
    /// A thread is running or awaiting review, or a patrol is under way.
    Running,
    /// Nothing to say: no dot.
    Idle,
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

/// How long a transient toast stays up; failures linger longer so they can be read.
pub const TOAST_TTL_MS: i64 = 2_800;
/// How long a [`ToastTone::Danger`] toast stays up before it clears itself.
pub const TOAST_DANGER_TTL_MS: i64 = 6_000;

impl ToastTone {
    /// Lifetime of a toast with this tone.
    pub const fn ttl_ms(self) -> i64 {
        match self {
            Self::Danger => TOAST_DANGER_TTL_MS,
            Self::Neutral | Self::Positive | Self::Pending => TOAST_TTL_MS,
        }
    }
}

/// Single-slot in-place toast notice surfaced in the workbench chrome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastNotice {
    pub id: u64,
    pub text: String,
    pub tone: ToastTone,
    /// Wall-clock ms after which the event pump clears it (`None` = stays until dismissed).
    pub expires_at: Option<TsMs>,
}

/// Navigation target returned by `⌘K` command palette search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteTarget {
    Today,
    MainChat,
    Seat,
    Knowledge,
    Board,
    FiveRings,
    Chart,
    Terminal,
    Project(ProjectId),
    Thread(LaneId),
    WaitingItem(String),
    /// A locally loaded thread message hit from `⌘K` (opens the thread and highlights in `⌘F`).
    ThreadMessage {
        lane: LaneId,
        query: String,
    },
    /// A live `ut-kb` search hit, opened read-only in the `活页`.
    KbHit(KbHitView),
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

/// A paragraph-sized AI revision awaiting the user's explicit accept/reject decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftHunk {
    pub id: usize,
    pub before: String,
    pub after: String,
    pub accepted: Option<bool>,
}

/// Filter for compact source stacks shown below evidence and answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SourceFilter {
    #[default]
    All,
    KnowledgeBase,
    Messages,
    Files,
}

impl SourceFilter {
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::KnowledgeBase => "KB",
            Self::Messages => "消息",
            Self::Files => "文件",
        }
    }
}

/// One source entry rendered by a collapsed source stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceStackItem {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub detail: String,
}

/// One visible bucket in the unified approval and delivery queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalQueueGroup {
    pub id: &'static str,
    pub title: &'static str,
    pub count: usize,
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
    /// Server Feishu card spec at `base_version` (when present).
    pub base_card: Option<FeishuCardSpec>,
    /// Current edited Feishu card spec (when present).
    pub card: Option<FeishuCardSpec>,
    /// Server controlled `@mention` display names at `base_version`.
    pub base_mentions: Vec<String>,
    /// Current edited `@mention` display names.
    pub mentions: Vec<String>,
}

impl OutboxDraftBuffer {
    pub fn from_outbox(ob: &OutboxView) -> Self {
        Self {
            base_version: ob.draft_version,
            base_text: ob.text.clone(),
            text: ob.text.clone(),
            base_card: ob.meta.feishu_card.as_deref().cloned(),
            card: ob.meta.feishu_card.as_deref().cloned(),
            base_mentions: ob.meta.mentions.clone(),
            mentions: ob.meta.mentions.clone(),
        }
    }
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
    OpenCreatedThread(Box<assist::ThreadRequest>),
    OpenActionThread,
    OpenAddedProject,
    PatrolProject {
        project_id: ProjectId,
    },
    RunProjectAutomation,
    ToggleProjectAutomation {
        enabled: bool,
    },
    SendMessage {
        lane: LaneId,
        text: String,
        attachments: Vec<AttachmentMeta>,
        /// The bubble shown at send time; resolved to `in:<input>` on the receipt.
        optimistic: Option<ItemId>,
    },
    SetThreadAgent {
        agent_id: Option<String>,
    },
    StopRun,
    ResumeRun,
    ArchiveThread {
        lane: LaneId,
        archived: bool,
    },
    CompactThread,
    HandoffThread,
    ReorderQueue {
        lane: LaneId,
    },
    RewindThread {
        lane: LaneId,
        restore_files: bool,
    },
    ForkThread,
    ReleaseThread,
    AttachExternalSession,
    SaveOutboxEdit {
        outbox_id: OutboxId,
        base_version: u32,
        submitted_text: String,
        submitted_card: Option<FeishuCardSpec>,
        submitted_mentions: Option<Vec<String>>,
    },
    PreflightOutbox {
        outbox_id: OutboxId,
        draft_version: u32,
        auto_approve_after_preflight: Option<ApprovalId>,
        allow_future_bot: bool,
    },
    AiReviseOutbox {
        outbox_id: OutboxId,
        base_version: u32,
    },
    RestoreOutboxRevision {
        outbox_id: OutboxId,
        restore_version: u32,
    },
    WaterLevelSet {
        rest: bool,
    },
    WaitingSnooze,
    DreamRollback {
        run_id: String,
    },
    MemoryForget {
        path: String,
    },
    LearnedVeto {
        id: String,
    },
    LifeCastLiuyao,
    LifeRevisit,
    LifeCrosscheckCreate,
    LifeOutlookCreate,
    LifeReviewSubmit,
    LifeSelfItemSave,
    LifeNoticingRecord,
    LifeNoteAdd,
    LifeBodyEntryAdd,
    RuleDecision {
        id: String,
    },
    SetProjectGroup {
        group: Option<String>,
    },
    SetProjectPinned {
        pinned: bool,
    },
    RefreshBriefing,
    SaveProjectDefinition {
        project_id: ProjectId,
    },
    AddProjectNote {
        project_id: ProjectId,
    },
    AssignMiscEvent {
        event_id: String,
        project_id: ProjectId,
    },
    DismissMiscEvent {
        event_id: String,
    },
    ResolveMailEvent {
        event_id: i64,
        state: String,
    },
    PromoteEventProject {
        event_id: i64,
        name: String,
    },
    RetryOutbox {
        outbox_id: OutboxId,
    },
    DiscardOutbox {
        outbox_id: OutboxId,
    },
    DecideApproval {
        approval_id: ApprovalId,
        is_send_approve: bool,
        allow_future_bot: bool,
    },
    ShowInviteLink,
    RemoveDevice,
    ArchiveProject {
        project_id: ProjectId,
        archived: bool,
    },
    SyncSources,
    SaveOwnerSelfProfile,
    UpdateHubSettings,
    UpdateBotOutboundRules {
        notice: &'static str,
    },
    ToggleJob {
        name: String,
        enabled: bool,
    },
    RunJobNow {
        name: String,
    },
    UpdateRoleBinding {
        role: RoleName,
    },
    UpdateNodeSettings {
        device: DeviceId,
    },
    SetDevicePushToken {
        clearing: bool,
    },
}

/// Tracks an acknowledged `OutboxEdit` whose `Durable` event has not arrived yet (N4 split batch).
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingSaveSync {
    expected_version: u32,
    submitted_text: String,
    submitted_card: Option<FeishuCardSpec>,
    submitted_mentions: Option<Vec<String>>,
    ack_seq: Seq,
}

/// Tracks an acknowledged `OutboxAiRevise` whose `Durable` event has not arrived yet (split batch).
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingAiReviseSync {
    restored_from: Option<u32>,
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
    mode: Option<ut_protocol::api::types::SendMode>,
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
    pub inspector_width: InspectorWidthPreset,
    /// `产物与文件` browser: root, directory, filter, preview.
    pub artifact_browser: ArtifactBrowser,
    /// Width (pt) the owner dragged the `活页` to; `None` = the preset's share of the stage.
    pub inspector_custom_width: Option<f32>,
    /// Left sidebar width (pt), dragged between [`SIDEBAR_MIN_WIDTH`] and [`SIDEBAR_MAX_WIDTH`].
    pub sidebar_width: f32,
    /// Sidebar folded to a thin rail (`⌘B`).
    pub sidebar_collapsed: bool,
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
    /// The centered `席位 · 配对 · 规则` modal floats over the current route (which stays put).
    pub seat_modal_open: bool,
    pub seat_modal_tab: SeatModalTab,
    /// Centered `新建项目` modal (allows creating a new business line or importing an existing dir).
    pub create_project_modal: CreateProjectModalState,
    /// Active tab on the `今日` cross-project overview board.
    pub today_board_tab: TodayProjectTab,
    /// Latest `今日` briefing (`Query::TodayBriefing`); `None` until the hub has generated one.
    pub today_briefing: Option<BriefingView>,
    /// `true` while a `BriefingRefresh` is in flight.
    pub briefing_refreshing: bool,
    /// Dossier timelines (`Query::ProjectEvents { project: Some(..) }`), newest first.
    pub project_events: BTreeMap<ProjectId, Vec<ProjectEventView>>,
    /// Calm operational/engineering status snapshots per project (e.g. SDLC / site-ops snapshots).
    pub project_status_snapshots: BTreeMap<ProjectId, Vec<ProjectStatusSnapshot>>,
    /// Events the patrol did not assign to a project (`Query::ProjectEvents { project: None }`).
    pub unassigned_events: Vec<ProjectEventView>,
    /// Read-only knowledge-base overview (`Query::KbOverview`).
    pub kb_overview: Option<KbOverviewView>,
    /// Query last sent to `ut-kb` from `⌘K` (trimmed).
    pub kb_search_query: String,
    /// Reply for `kb_search_query`; stale replies for older queries are dropped.
    pub kb_search_reply: Option<KbSearchReply>,
    pub kb_search_loading: bool,
    pub kb_search_error: Option<String>,
    /// Active filter pill on the dossier timeline.
    pub timeline_filter: ProjectTimelineFilter,
    /// Intent of the dossier's floating composer.
    pub dossier_composer_mode: DossierComposerMode,
    /// UTC offset used to bucket the timeline into calendar days. The hub sends instants only and
    /// the UI copy is zh-CN, so it defaults to UTC+8; a device setting can override it.
    pub timeline_utc_offset_minutes: i32,
    /// Whether the `⌘K` global command palette is open.
    pub command_palette_open: bool,
    /// Current search query inside the `⌘K` global command palette.
    pub command_palette_query: String,
    /// Keyboard-highlighted `⌘K` row: an index into [`DesktopAppState::palette_targets`].
    pub command_palette_selected: usize,
    /// Single-slot in-place toast notice.
    pub toast: Option<ToastNotice>,
    /// Per-outbox inline AI revision instruction input buffers.
    pub outbox_ai_instructions: BTreeMap<OutboxId, String>,
    /// Paragraph-level AI revision hunks awaiting explicit user decisions.
    pub outbox_ai_hunks: BTreeMap<OutboxId, Vec<DraftHunk>>,
    /// Source stack expansion and type filter for evidence blocks.
    pub source_stack_expanded: bool,
    pub source_filter: SourceFilter,
    /// Outbox IDs currently awaiting an in-flight `OutboxAiRevise` write.
    pub outbox_ai_pending: BTreeSet<OutboxId>,
    /// Per-lane draft attachments preserved in memory across thread switches (never in `cache.json`).
    draft_attachments: BTreeMap<LaneId, Vec<AttachmentMeta>>,
    /// Standalone failed unsent entries per lane (never mixed into a newer draft or another lane).
    failed_unsent_by_lane: BTreeMap<LaneId, Vec<FailedUnsentMessage>>,
    next_unsent_id: u64,
    /// Optimistic owner bubbles still waiting for the hub: `(lane, sent text, item id)`.
    optimistic_sends: Vec<(LaneId, String, ItemId)>,
    next_optimistic_id: u64,
    next_toast_id: u64,
    pending_actions: HashMap<ClientOpId, PendingWriteAction>,
    created_threads: BTreeMap<LaneId, Box<assist::ThreadRequest>>,
    pending_save_syncs: BTreeMap<OutboxId, PendingSaveSync>,
    pending_ai_revise_syncs: BTreeMap<OutboxId, PendingAiReviseSync>,
    active_uploads: Vec<PendingMessageUpload>,
    /// `/` and `@` popovers, mention chips, skills, context meter, dossier branch / worktree.
    pub assist: ComposerAssistState,
    /// Background OS-keychain lookup on live startup so a Keychain prompt never freezes Frame 1.
    pending_key_load: Option<PendingKeyLoad>,
    /// Device-local non-secret preferences (`preferences.json`).
    pub preferences: crate::preferences::UserPreferences,
    preferences_store: Option<crate::preferences::PreferencesStore>,
    /// Active category in `DesktopRoute::Settings`.
    pub settings_section: SettingsSection,
    /// Live search query inside the Settings sidebar.
    pub settings_search: String,
    /// Route to return to when closing Settings (`Esc` / `⌘,`).
    pub route_before_settings: Option<DesktopRoute>,
    /// Latest `Query::SourcesStatus` / `Command::SourcesSync` snapshot.
    pub sources_status: Option<SourcesStatusReply>,
    pub sources_loading: bool,
    pub sources_syncing: bool,
    pub sources_error: Option<String>,
    /// Latest `Query::HubDiagnostics` snapshot.
    pub hub_diagnostics: Option<HubDiagnosticsView>,
    pub diagnostics_loading: bool,
    /// Latest `Query::HubSettings` / `WriteResult::HubSettings` hot-reload operational settings.
    pub hub_settings: Option<HubSettingsView>,
    pub hub_settings_loading: bool,
    pub hub_settings_saving: bool,
    pub hub_settings_error: Option<String>,
    /// Owner-managed Bot auto-send outbound rules (`Query::BotOutboundRules`).
    pub bot_outbound_rules: Vec<ut_protocol::api::views::BotOutboundRuleView>,
    pub bot_outbound_rules_loading: bool,
    pub bot_outbound_rules_saving: bool,
    pub bot_outbound_rules_error: Option<String>,
    /// Global `jobs.yaml` task names currently awaiting an in-flight `JobRunNow`.
    pub job_running: BTreeSet<String>,
    /// Role currently awaiting an in-flight `RoleBindingUpdate`.
    pub role_saving: Option<RoleName>,
    /// Nodes currently awaiting an in-flight `NodeSettings` save.
    pub node_settings_saving: BTreeSet<DeviceId>,
    /// Archived projects loaded for Settings -> 已归档.
    pub archived_projects: Vec<ProjectView>,
    pub archived_loading: bool,
    /// Active domain filter in the S3 Knowledge Base Explorer (`None` = all domains).
    pub kb_domain_filter: Option<String>,
    /// Dedicated S3 Knowledge Base Explorer search state (isolated from `⌘K` palette `kb_search_*`).
    pub kb_explorer_query: String,
    pub kb_explorer_reply: Option<KbSearchReply>,
    pub kb_explorer_loading: bool,
    pub kb_explorer_error: Option<String>,
    /// S3 owner-only chart & `self/` index (`Query::OwnerChart`).
    pub owner_chart: Option<OwnerChartView>,
    pub owner_chart_loading: bool,
    pub owner_chart_saving: bool,
    pub owner_chart_error: Option<String>,
    /// Incremented only on a confirmed `SaveOwnerSelfProfile` ack (never on error / `OutcomeUnknown`).
    pub owner_chart_save_seq: u64,
    /// Explicit tab intent for `chart_view` (`"bazi"` or `"self"`), updated atomically by `open_chart*`.
    pub chart_tab_target: &'static str,
    pub chart_tab_seq: u64,
    /// S3 currently opened `self/*.md` page (`Query::OwnerSelfPage`).
    pub owner_self_page: Option<SelfPageContentView>,
    pub owner_self_page_loading: bool,
    pub owner_self_page_error: Option<String>,
    /// S3 live five-ring overview (`Query::FiveRingsSummary`).
    pub five_rings: Option<FiveRingsView>,
    pub five_rings_loading: bool,
    pub five_rings_error: Option<String>,
    /// S3 browser MCP availability & opt-in status (`Query::BrowserMcpStatus`).
    pub browser_mcp_status: Option<BrowserMcpStatusView>,
    pub browser_mcp_loading: bool,
    /// S3 collapsible bottom embedded PTY terminal drawer (`⌘J`).
    pub terminal_open: bool,
    /// Wave D: pending shell handoff command & cwd queued by the Native CLI Escape Hatch.
    pub terminal_launch_nonce: u64,
    pub terminal_pending_cwd: Option<std::path::PathBuf>,
    pub terminal_pending_command: Option<String>,
    /// Wave D: opt-in external native CLI session discovery & attach sheet.
    pub external_sessions_open: bool,
    pub external_sessions: Vec<ut_protocol::api::views::ExternalSessionSummary>,
    pub external_sessions_loading: bool,
    pub external_sessions_error: Option<String>,
    /// Wave D: 2-pane split stage (secondary conversation pane side-by-side with primary stage).
    pub secondary_lane: Option<LaneId>,
    pub split_ratio: f32,
    pub secondary_composer_draft: String,
    /// Issue #464: loaded HTML content for the currently inspected `html_file` project view.
    pub project_view_content: Option<ut_protocol::api::views::ProjectViewContentView>,
    pub project_view_loading: bool,
    pub project_view_error: Option<String>,
    /// Issue #464: cached loopback health probes keyed by `(project_id, view_id)`.
    pub project_view_health:
        HashMap<(ProjectId, String), ut_protocol::api::views::ProjectViewHealthView>,
    pub project_view_health_loading: BTreeSet<(ProjectId, String)>,
    /// Wave 2: soul status (water level, latest dream diff, active learned count, push cap).
    pub soul_status: Option<ut_protocol::api::views::SoulStatusView>,
    pub soul_loading: bool,
    /// S28 daily owner-only rule candidates. Kept in memory; never persisted or sent externally.
    pub rule_candidates: Vec<RuleCandidateView>,
    pub rule_candidates_loading: bool,
    pub learned_items: Vec<ut_protocol::api::views::LearnedItemView>,
    pub learned_loading: bool,
    pub dream_history: Vec<ut_protocol::api::views::DreamRunView>,
    pub dream_loading: bool,
    /// Wave 3: owner-only five-rings life workbench (参/觉/改, 随手记, 身体, 周度办事体检).
    pub life_workbench: Option<ut_protocol::api::views::LifeWorkbenchView>,
    pub life_workbench_loading: bool,
    pub last_liuyao_cast: Option<ut_protocol::api::views::LiuyaoCastView>,
    /// Wave 4 Android S2: hub-reported FCM enablement & this device's push token registration state.
    pub fcm_server_enabled: Option<bool>,
    pub fcm_token_registered: bool,
    pub fcm_token_updating: bool,
    /// Wave 4 Android S2: in-memory draft received via system share (`ACTION_SEND`, never cached on disk).
    pub shared_ingress_draft: Option<String>,
    /// Set once the user navigates explicitly after startup so late Bootstrap does not jump them.
    pub(crate) user_navigated_since_startup: bool,
    /// T3 Code-style local `main`-tracking auto-updater snapshot (`$UT_HOME/run/local-update.json`).
    pub local_update: Option<crate::local_updater::LocalUpdateSnapshot>,
    /// True when this host has a local updater state file or script installed.
    pub local_update_available: bool,
    /// Target commit SHA deferred via "稍后" in the sidebar update popover (resurfaces on newer SHA).
    pub dismissed_update_sha: Option<String>,
    local_updater: Option<crate::local_updater::LocalUpdaterClient>,
    last_observed_lane_running: BTreeMap<LaneId, bool>,
    run_started_at: BTreeMap<LaneId, TsMs>,
    run_last_activity: BTreeMap<LaneId, (usize, usize, TsMs)>,
    /// Empty-composer `↑`/`↓` sent-prompt history cursor (0 = latest sent prompt).
    pub composer_history_cursor: Option<usize>,
    composer_history_saved_draft: Option<String>,
    /// In-thread transcript search bar (`⌘F`, pure in-memory).
    pub transcript_find_open: bool,
    pub transcript_find_query: String,
    pub transcript_find_index: usize,
    pub transcript_find_only_matches: bool,
    /// Centered keyboard shortcuts reference overlay (`⌘/`).
    pub shortcuts_sheet_open: bool,
}

struct PendingKeyLoad {
    hub_id: HubId,
    device: DeviceId,
    rx: mpsc::Receiver<Result<DeviceKeypair, String>>,
    started_at: Instant,
}

/// Live pairing over the network: invite exchange plus the hub's answer.
const LIVE_PAIRING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Prevent a blocked native keychain lookup from leaving the client in an endless reconnect state.
const KEYCHAIN_LOAD_TIMEOUT: Duration = Duration::from_secs(10);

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

mod approvals;
mod assist;
pub use assist::{AssistTarget, ComposerAssistState, GitBranches, workdir_pill_label};
pub mod board;
pub use board::{BoardCard, BoardCardTarget, BoardColumn, BoardColumnKind};
pub mod composer_assist;
mod folio;
pub use folio::{
    civil_from_days, event_category_slug, event_distinct_summary, event_follow_up_prompt,
    event_headline, event_kind_label, format_clock, format_day_label, format_event_category,
    format_event_source, format_kb_engine, format_kb_freshness, format_kb_updated_at,
    format_role_binding, format_role_name, local_day,
};
mod interactions;
pub use interactions::{
    LanePromptQueue, QueuedPromptItem, RUN_QUIET_STALL_SECS, RunActivitySnapshot,
    TranscriptFindHit, format_duration_short,
};
mod artifacts;
pub use artifacts::{
    ArtifactBrowser, FileEntry, FileKind, FilePreview, HtmlViewport, PREVIEW_TEXT_LIMIT,
    PreviewBody, extract_path_mentions, list_dir, normalize_file_target, read_preview,
    resolve_mention,
};
mod model_catalog;
pub use model_catalog::{
    AgentModelGroup, ModelChoice, THINKING_DEFAULT, agent_display_name, model_catalog,
    thinking_label, thinking_levels_for,
};
mod outbox;
pub use outbox::outbox_mentions_attachment;
mod persistence;
mod s3;
mod settings;
pub use settings::{
    DESKTOP_SHORTCUTS, KB_DOMAIN_FILTERS, SettingsGroup, SettingsSection, ShortcutItem,
};
mod waiting;
mod workbench;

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

/// Safely validates a local `.html` / `.htm` file for in-app right-hand `活页` WebView rendering
/// (Issue #483):
/// - Rejects URL schemes, UNC/device paths, relative paths, control chars, and `..` traversal.
/// - Requires `.html` / `.htm` extension on BOTH the raw path and canonicalized target (blocks
///   symlinks pointing at sensitive config/key/db files).
/// - Requires a regular file (`is_file()`) and caps size at [`MAX_HTML_PREVIEW_BYTES`] (64 MiB).
/// - For small files (≤ 256 KiB), returns UTF-8 HTML for inline fallback; for larger files (> 256 KiB,
///   e.g. single-file reports with embedded base64 images), validates UTF-8 header bytes without
///   loading megabytes into `DesktopAppState` RAM (the loopback HTTP server streams directly from disk).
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
        let mib = MAX_HTML_PREVIEW_BYTES / (1024 * 1024);
        return Err(format!(
            "HTML 文件大小 {} 字节超过 {mib} MiB 预览上限，请改用系统浏览器打开",
            meta.len()
        ));
    }

    if meta.len() <= INLINE_HTML_FALLBACK_MAX_BYTES {
        let mut buf = Vec::with_capacity(meta.len() as usize);
        file.take(INLINE_HTML_FALLBACK_MAX_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|err| format!("读取 HTML 文件失败：{err}"))?;
        return String::from_utf8(buf)
            .map_err(|_| "HTML 文件不是有效的 UTF-8 编码，无法在活页预览".to_owned());
    }

    // Large HTML (>256 KiB ..= 64 MiB): probe leading bytes for UTF-8 validity and let the
    // loopback static server stream the full file directly from disk without duplicating RAM.
    let mut probe = Vec::with_capacity(8192);
    file.take(8192)
        .read_to_end(&mut probe)
        .map_err(|err| format!("读取 HTML 文件失败：{err}"))?;
    if let Err(err) = std::str::from_utf8(&probe) {
        // Ignore an incomplete multi-byte character right at the 8192-byte cut boundary.
        if err.error_len().is_some() {
            return Err("HTML 文件不是有效的 UTF-8 编码，无法在活页预览".to_owned());
        }
    }
    Ok(String::new())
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
fn source_kind_matches(kind: &str, filter: SourceFilter) -> bool {
    match filter {
        SourceFilter::All => true,
        SourceFilter::KnowledgeBase => {
            kind.contains("kb")
                || kind.contains("github")
                || kind.contains("gitlab")
                || kind == "gh"
                || kind.ends_with("-gh")
        }
        SourceFilter::Messages => {
            kind.contains("message")
                || kind.contains("feishu")
                || kind.contains("chat")
                || kind == "team"
        }
        SourceFilter::Files => {
            kind.contains("file")
                || kind.contains("email")
                || kind.contains("path")
                || kind.contains("vendor")
        }
    }
}

fn source_read_stack_item(source: &SourceRead) -> SourceStackItem {
    SourceStackItem {
        id: source.source.0.clone(),
        title: source.display.clone(),
        kind: source.source.0.clone(),
        detail: format!("{} 条", source.items),
    }
}

fn source_view_stack_item(source: &SourceView) -> SourceStackItem {
    SourceStackItem {
        id: source.id.0.clone(),
        title: source.display.clone(),
        kind: source.kind.clone(),
        detail: "可打开查看".to_owned(),
    }
}

fn split_draft_hunks(before: &str, after: &str) -> Vec<DraftHunk> {
    let old = before.split("\n\n").collect::<Vec<_>>();
    let new = after.split("\n\n").collect::<Vec<_>>();
    let len = old.len().max(new.len());
    (0..len)
        .map(|id| {
            let before = old.get(id).copied().unwrap_or("");
            let after = new.get(id).copied().unwrap_or("");
            DraftHunk {
                id,
                before: before.to_owned(),
                after: after.to_owned(),
                accepted: (before == after).then_some(false),
            }
        })
        .collect()
}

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
        WaitingKind::MailDeadline => "强时效邮件",
    }
}

/// Formats a human-readable countdown badge for a deadline timestamp (`due_at` in Unix ms).
pub fn format_deadline_countdown(due_at: i64, now_ms: i64, silent_consent: bool) -> String {
    const HOUR_MS: i64 = 3_600_000;
    const DAY_MS: i64 = 86_400_000;
    let diff = due_at - now_ms;
    let time_part = if diff <= 0 {
        let past_h = (-diff) / HOUR_MS;
        if past_h >= 24 {
            format!("已超期 {} 天", past_h / 24)
        } else if past_h >= 1 {
            format!("已超期 {}h", past_h)
        } else {
            "已到截止".to_owned()
        }
    } else if diff < HOUR_MS {
        format!("剩 {} 分钟", (diff / 60_000).max(1))
    } else if diff < 48 * HOUR_MS {
        format!("剩 {}h", diff / HOUR_MS)
    } else {
        format!("剩 {} 天 {}h", diff / DAY_MS, (diff % DAY_MS) / HOUR_MS)
    };
    if silent_consent {
        format!("{time_part} · 超期视为无异议")
    } else {
        time_part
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
    include!("tests.rs");
}
