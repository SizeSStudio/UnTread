//! In-memory `/api/v1` fake hub for `ut-client` tests and `ut-app` desktop/Headless development.
//!
//! Implements the exact `ut-protocol::api` wire contract (handshake, G5 hub_id verification,
//! idempotent `client_op_id`, optimistic locking on `draft_version`, `outbox_preimage_v2` hashing,
//! streaming `Delta`/`Snapshot`, seat transitions) using strictly fictitious data.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use ed25519_dalek::{Signature, SigningKey, Verifier, VerifyingKey};
use sha2::{Digest, Sha256};
use ut_protocol::api::policy;
use ut_protocol::api::project::{
    ActionNodeKeyword, ActionNodeSel, NamedNode, NodeKeyword, NodeSel,
};
use ut_protocol::api::roles::{AgentChoice, OtherThanProducer, RoleBinding};
use ut_protocol::api::stream::{Beat, Change, Delta, Durable, Snapshot};
use ut_protocol::api::types::{
    ActionId, AgentCapabilities, AgentId, AgentProbe, AgentSlot, AgentSpec, ApprovalId,
    AuthChallenge, ClientOpId, CommitRange, Component, DeviceId, DeviceRole, Domain,
    HandshakeRefusal, HubId, InputId, ItemId, LaneId, Origin, OriginKind, OutboxId, PairResult,
    ProjectId, RefusalReason, ReviewId, RoleName, RunId, SecretToken, SendMode, Seq, SourceId,
    TaskId, TsMs, VersionReport, auth_transcript,
};
use ut_protocol::api::views::{
    ActionView, ApprovalKind, ApprovalOption, ApprovalOptionKind, ApprovalStatus, ApprovalView,
    ApprovalsPage, BaziChartView, BriefingView, BrowserMcpEntryView, BrowserMcpStatusView,
    ChannelKind, ChartPillarView, ComponentState, ComponentStatus, DecadeLuckView, DeliveryError,
    DeviceView, DiffFileStat, DiffPayload, ElementCountView, EntityKind, EntityRef, EntityView,
    ExecSegment, ExternalSourceStatusView, FeishuObserverStatusView, FeishuSettingsView,
    FileLocation, FiveRingSlotView, FiveRingsView, GitSourceSettingView, HubDiagnosticsView,
    HubInfo, HubSettingsView, HubStatus, Identity, InputStatus, InputView, ItemKind, ItemStatus,
    KbHitView,
    KnownFeishuChatView, MailSourceSettingView, McpServerSummary, NodeView, OutboxMeta, OutboxPage,
    OutboxStatus, OutboxView, OwnerChartView, PalaceSummaryView, PatrolStatus, PatrolView,
    PluginSourceSettingView, Preflight, PreflightCheck, ProgressView, ProjectAutomationKind,
    ProjectAutomationStatus, ProjectAutomationView, ProjectConfigState, ProjectDirView,
    ProjectEventCategory, ProjectEventView, ProjectEventsReply, ProjectStatusPage,
    ProjectStatusSnapshot, ProjectView, ProjectsPage, ReviewStatus, ReviewVerdict, ReviewView,
    ReviewsPage, RingHighlightView, RolesView, RuleCandidateView, RuleCandidatesReply,
    RuleDecision, RuleSourceView, RunStatus, RunView, ScheduledJobView, SeatPhase, SeatTarget,
    SeatView,
    SeatWait, SelfPageContentView, SelfPageSummaryView, SkillEntry, SkillsListReply, SourceRead,
    SourceView, SourcesSettingsView, SourcesStatusReply, TargetView, TaskStatus, TaskView,
    TasksPage, ThreadKind, ThreadStatus, ThreadView, ThreadsPage, TimelineItem, TodayBriefingReply,
    ToolCallView, TriageSettingsView, WaitingKind, WaitingView, WorkdirView,
};
use ut_protocol::api::{
    ApiError, Bootstrap, ClientFrame, Command, Decision, ErrorCode, HubFrame, ItemsPage, Query,
    QueryResult, Reply, Welcome, WriteAck, WriteResult,
};
use ut_protocol::{PROTOCOL_VERSION, STREAM_CHUNK_BYTES};

/// Canonical 32-char lowercase hex hub_id used by [`FakeHub::demo()`] (fictitious test data).
pub const DEMO_HUB_ID: &str = "0123456789abcdef0123456789abcdef";

/// Fictitious 32-byte X25519 static public key embedded in [`FakeHub::demo()`] invite links.
pub const DEMO_HUB_STATIC_PUB: [u8; 32] = [0x42u8; 32];

/// Fictitious deterministic Ed25519 seed for the pre-paired `dev-desktop-main` demo device.
/// The fake hub's stand-in Noise handshake hash: fixed and non-zero, so a proof signed over an
/// all-zero hash (the old placeholder) is refused like on a real hub.
pub const TEST_HANDSHAKE_HASH: [u8; 32] = [0x5a; 32];

pub const DEMO_DEVICE_SEED: [u8; 32] = [0x17u8; 32];

/// Configured terminal outcome when [`FakeHub::step_outbox_delivery`] finishes sending an outbox item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboxDeliveryOutcome {
    Sent,
    Failed(String),
    AwaitingAuth(String),
    Unknown(String),
}

/// Default maximum attachment blob size accepted by [`FakeHub`] (16 MiB).
pub const DEFAULT_FAKE_HUB_MAX_BLOB_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
struct FakeBlobUpload {
    total: u64,
    data: Vec<u8>,
}

#[derive(Debug, Clone)]
struct RecordedOp {
    command_hash: String,
    ack: WriteAck,
}

/// In-memory `/api/v1` hub implementation for offline development and end-to-end UI tests.
#[derive(Debug, Clone)]
pub struct FakeHub {
    pub hub_id: HubId,
    pub hub_static_pub: [u8; 32],
    pub seq: Seq,
    pub now_ms: TsMs,
    pub projects: BTreeMap<ProjectId, ProjectView>,
    pub status_pages: BTreeMap<ProjectId, ProjectStatusPage>,
    pub threads: BTreeMap<LaneId, ThreadView>,
    pub runs: BTreeMap<RunId, RunView>,
    pub items_by_lane: BTreeMap<LaneId, Vec<TimelineItem>>,
    pub queued_inputs: BTreeMap<LaneId, Vec<InputView>>,
    pub diffs_by_lane: BTreeMap<LaneId, DiffPayload>,
    pub progress_by_lane: BTreeMap<LaneId, ProgressView>,
    pub approvals: BTreeMap<ApprovalId, ApprovalView>,
    pub outbox: BTreeMap<OutboxId, OutboxView>,
    pub tasks: BTreeMap<TaskId, TaskView>,
    pub reviews: BTreeMap<ReviewId, ReviewView>,
    pub waiting: BTreeMap<String, WaitingView>,
    pub seat: SeatView,
    pub devices: BTreeMap<DeviceId, DeviceView>,
    pub nodes: BTreeMap<DeviceId, NodeView>,
    pub roles: RolesView,
    pub hub_settings: HubSettingsView,
    pub bot_outbound_rules: Vec<ut_protocol::api::views::BotOutboundRuleView>,
    pub components: Vec<ComponentStatus>,
    /// Project timelines and unassigned events (`project_id == None`), Direction A v8 folio.
    pub project_events: Vec<ProjectEventView>,
    /// Calm engineering/site-ops status snapshots per project.
    pub project_status_snapshots: BTreeMap<ProjectId, Vec<ProjectStatusSnapshot>>,
    /// Latest `今日` briefing (`None` = not generated yet).
    pub briefing: Option<BriefingView>,
    /// Read-only knowledge-base corpus answering `Query::KbSearch`.
    pub kb_docs: Vec<KbHitView>,
    /// Valid one-time invite secrets (`secret -> role`).
    pub active_invites: HashMap<String, DeviceRole>,
    /// Revoked device ids rejected during auth.
    pub revoked_devices: Vec<DeviceId>,
    /// Registered Ed25519 base64 public keys per device (`AuthProof` signature verification).
    pub device_public_keys: HashMap<DeviceId, String>,
    /// Noise NK handshake hash bound into `auth_transcript` (zeroes for loopback/in-memory).
    pub handshake_hash: [u8; 32],
    /// Outstanding challenge issued on the latest `Hello` frame.
    pending_challenge: Option<AuthChallenge>,
    /// Optional delivery outcome overrides per outbox item (default: `Sent`).
    pub outbox_delivery_outcomes: HashMap<OutboxId, OutboxDeliveryOutcome>,
    /// Maximum single blob size accepted by `Command::BlobPut`.
    pub max_blob_bytes: u64,
    /// Completed content-addressed blobs keyed by 64-char lowercase hex sha256.
    pub blobs: HashMap<String, Vec<u8>>,
    /// In-progress chunked blob uploads keyed by expected sha256.
    blob_uploads: HashMap<String, FakeBlobUpload>,
    /// Event history emitted as durable frames (used for `Subscribe { after }` catch-up).
    durable_log: Vec<Durable>,
    /// Idempotency table per `client_op_id`.
    client_ops: HashMap<ClientOpId, RecordedOp>,
    /// Wave 2 soul demo state.
    pub water_level: ut_protocol::api::views::WaterLevelView,
    pub dream_runs: Vec<ut_protocol::api::views::DreamRunView>,
    pub learned_items: Vec<ut_protocol::api::views::LearnedItemView>,
    pub rule_candidates: Vec<RuleCandidateView>,
    pub snoozed_approvals: HashMap<ApprovalId, TsMs>,
    /// Wave 3 five-rings life demo state (fictional data only).
    pub life_workbench: ut_protocol::api::views::LifeWorkbenchView,
    noticing_history: HashMap<String, Vec<bool>>,
    /// Wave 4 Android S2: demo hub FCM enablement flag (strictly `false` by default).
    pub fcm_enabled: bool,
    /// Wave 4 Android S2: whether this demo device registered a push token.
    pub device_push_token_registered: bool,
    next_id: u64,
}

impl FakeHub {
    /// Creates a pre-populated fictitious hub modeled after `docs/tech/v030/ut-project.example.yaml`.
    pub fn demo() -> Self {
        let base_ts: TsMs = 1_765_000_000_000;
        let hub_id = HubId::from(DEMO_HUB_ID);
        let mac_node = DeviceId::from("node-mac-main");
        let vps_node = DeviceId::from("node-vps-fallback");
        let desktop_dev = DeviceId::from("dev-desktop-main");

        let proj_harbor = ProjectId::from("proj-harbor-roster");
        let proj_handbook = ProjectId::from("proj-ops-handbook");

        let lane_main = LaneId::from("console:main");
        let lane_harbor_sched = LaneId::from("th_harbor_sched");
        let lane_harbor_api = LaneId::from("th_harbor_api");
        let lane_handbook_sync = LaneId::from("th_handbook_sync");

        let outbox_team = OutboxId::from("ob_harbor_team_1");
        let outbox_vendor = OutboxId::from("ob_harbor_vendor_2");
        let outbox_auth = OutboxId::from("ob_harbor_auth_3");
        let outbox_unknown = OutboxId::from("ob_harbor_unknown_4");

        let appr_send_owner = ApprovalId::from("ap_send_vendor");
        let appr_send_bot = ApprovalId::from("ap_send_team");
        let appr_send_auth = ApprovalId::from("ap_send_auth");
        let appr_ask = ApprovalId::from("ap_ask_shift");
        let appr_review = ApprovalId::from("ap_review_fallback");
        let review_id = ReviewId::from("rev_fallback_1");

        let mut projects = BTreeMap::new();
        projects.insert(
            proj_harbor.clone(),
            ProjectView {
                id: proj_harbor.clone(),
                name: "港口排班助手".to_owned(),
                group: None,
                dirs: vec![
                    ProjectDirView {
                        path: "/workspace/harbor-roster".to_owned(),
                        node: Some(mac_node.clone()),
                    },
                    ProjectDirView {
                        path: "/workspace/harbor-roster-docs".to_owned(),
                        node: Some(mac_node.clone()),
                    },
                ],
                config: ProjectConfigState {
                    path: Some("/workspace/harbor-roster/ut-project.yaml".to_owned()),
                    hash: Some("sha256:harbor-v1".to_owned()),
                    error: None,
                },
                patrol: PatrolView {
                    status: PatrolStatus::Ok,
                    last_at: Some(base_ts - 18 * 60_000),
                    next_due_at: Some(base_ts + 102 * 60_000),
                    summary: Some("2 个阻塞项待拍板；3 条催办草稿已入发件箱".to_owned()),
                },
                actions: vec![
                    ActionView {
                        id: ActionId::from("test"),
                        title: "跑测试".to_owned(),
                        node: ActionNodeSel::Keyword(ActionNodeKeyword::Seat),
                        agent: false,
                        confirm: false,
                    },
                    ActionView {
                        id: ActionId::from("sync-docs"),
                        title: "同步文档站".to_owned(),
                        node: ActionNodeSel::Named(NamedNode {
                            node: "build-box".to_owned(),
                        }),
                        agent: false,
                        confirm: true,
                    },
                    ActionView {
                        id: ActionId::from("nudge"),
                        title: "生成催办".to_owned(),
                        node: ActionNodeSel::Keyword(ActionNodeKeyword::Seat),
                        agent: true,
                        confirm: false,
                    },
                ],
                sources: vec![
                    SourceView {
                        id: SourceId::from("gh"),
                        kind: "github".to_owned(),
                        display: "example-org/harbor-roster".to_owned(),
                    },
                    SourceView {
                        id: SourceId::from("team"),
                        kind: "feishu_chat".to_owned(),
                        display: "排班助手项目群".to_owned(),
                    },
                    SourceView {
                        id: SourceId::from("vendor-mail"),
                        kind: "email_label".to_owned(),
                        display: "Projects/Roster".to_owned(),
                    },
                ],
                default_role: RoleName::Main,
                outbox_pending: 3,
                summary: Some("排班助手的工作背景与当前边界。".to_owned()),
                activity_7d: vec![1, 2, 1, 0, 3, 2, 4],
                archived: false,
                pinned: false,
                automations: vec![ProjectAutomationView {
                    id: "pr-autopilot".to_owned(),
                    title: "PR 自动巡检与合入".to_owned(),
                    kind: ProjectAutomationKind::Script,
                    cadence: "每 5 分钟".to_owned(),
                    status: ProjectAutomationStatus::Active,
                    description: Some(
                        "每 5 分钟检查 open PR：非敏感且 CI 全绿自动合并，异常写进时间线"
                            .to_owned(),
                    ),
                    last_at: Some(base_ts - 4 * 60_000),
                    next_due_at: Some(base_ts + 60_000),
                    last_summary: Some("正常（无待处理 PR）".to_owned()),
                    log_path: None,
                    failures: 0,
                    controllable: true,
                }],
                views: vec![
                    ut_protocol::api::views::ProjectViewEntry {
                        id: "overview".to_owned(),
                        title: "总览看板".to_owned(),
                        kind: ut_protocol::api::views::ProjectViewKind::HtmlFile,
                        target: "site/index.html".to_owned(),
                        resolved_path: Some("/workspace/harbor-roster/site/index.html".to_owned()),
                        health_path: None,
                        refresh_action: Some("test".to_owned()),
                        start_action: None,
                    },
                    ut_protocol::api::views::ProjectViewEntry {
                        id: "ops_console".to_owned(),
                        title: "本地运维台".to_owned(),
                        kind: ut_protocol::api::views::ProjectViewKind::LoopbackApp,
                        target: "http://127.0.0.1:18765".to_owned(),
                        resolved_path: None,
                        health_path: Some("/api/health".to_owned()),
                        refresh_action: None,
                        start_action: Some("test".to_owned()),
                    },
                ],
            },
        );
        projects.insert(
            proj_handbook.clone(),
            ProjectView {
                id: proj_handbook.clone(),
                name: "巡检文档库".to_owned(),
                group: None,
                dirs: vec![ProjectDirView {
                    path: "/workspace/ops-handbook".to_owned(),
                    node: Some(mac_node.clone()),
                }],
                config: ProjectConfigState {
                    path: Some("/workspace/ops-handbook/ut-project.yaml".to_owned()),
                    hash: Some("sha256:handbook-v1".to_owned()),
                    error: None,
                },
                patrol: PatrolView {
                    status: PatrolStatus::Ok,
                    last_at: Some(base_ts - 45 * 60_000),
                    next_due_at: Some(base_ts + 75 * 60_000),
                    summary: Some("本周无卡点；1 份发布说明待校对".to_owned()),
                },
                actions: vec![ActionView {
                    id: ActionId::from("rebuild-index"),
                    title: "重建目录".to_owned(),
                    node: ActionNodeSel::Keyword(ActionNodeKeyword::Any),
                    agent: false,
                    confirm: false,
                }],
                sources: vec![SourceView {
                    id: SourceId::from("docs-gh"),
                    kind: "github".to_owned(),
                    display: "example-org/ops-handbook".to_owned(),
                }],
                default_role: RoleName::Main,
                outbox_pending: 0,
                summary: Some("运维手册与发布校对工作区。".to_owned()),
                activity_7d: vec![0, 1, 0, 2, 1, 0, 1],
                archived: false,
                pinned: false,
                automations: Vec::new(),
                views: Vec::new(),
            },
        );

        let mut status_pages = BTreeMap::new();
        status_pages.insert(
            proj_harbor.clone(),
            ProjectStatusPage {
                project_id: proj_harbor.clone(),
                generated_at: base_ts - 18 * 60_000,
                markdown: concat!(
                    "## 进展\n",
                    "- 班次冲突检测补齐边界单测（来源：`gh#41`）。\n",
                    "- 值班导出脚本已合并到 `main`（来源：`gh#39`）。\n\n",
                    "## 卡点\n",
                    "- **排班接口字段变更**：等供应商确认下周切换窗口（来源：`vendor-mail`）。\n",
                    "- **夜班津贴口径**：项目群里两位负责人意见不一致（来源：`排班助手项目群`）。\n\n",
                    "## 待拍板\n",
                    "- 是否先发确认邮件给供应商联系人（发件箱 `ob_harbor_vendor_2`）。\n"
                )
                .to_owned(),
                sources_read: vec![
                    SourceRead {
                        source: SourceId::from("gh"),
                        display: "example-org/harbor-roster".to_owned(),
                        items: 14,
                        since: Some(base_ts - 86_400_000),
                    },
                    SourceRead {
                        source: SourceId::from("team"),
                        display: "排班助手项目群".to_owned(),
                        items: 27,
                        since: Some(base_ts - 86_400_000),
                    },
                    SourceRead {
                        source: SourceId::from("vendor-mail"),
                        display: "Projects/Roster".to_owned(),
                        items: 4,
                        since: Some(base_ts - 86_400_000),
                    },
                ],
                agent: AgentSpec {
                    agent: AgentId::from("agy"),
                    model: None,
                    thinking: None,
                },
            },
        );
        status_pages.insert(
            proj_handbook.clone(),
            ProjectStatusPage {
                project_id: proj_handbook.clone(),
                generated_at: base_ts - 45 * 60_000,
                markdown: "## 进展\n- 巡检索引已更新（来源：`docs-gh#12`）。\n\n## 卡点\n- 无。\n"
                    .to_owned(),
                sources_read: vec![SourceRead {
                    source: SourceId::from("docs-gh"),
                    display: "example-org/ops-handbook".to_owned(),
                    items: 5,
                    since: Some(base_ts - 86_400_000),
                }],
                agent: AgentSpec {
                    agent: AgentId::from("agy"),
                    model: None,
                    thinking: None,
                },
            },
        );

        let mut threads = BTreeMap::new();
        threads.insert(
            lane_main.clone(),
            ThreadView {
                relation: None,
                parent_lane: None,
                parent_run: None,
                children_summary: None,
                last_run_status: None,
                delegate_status: None,
                delegate_agent: None,
                id: lane_main.clone(),
                kind: ThreadKind::Main,
                domain: Domain::Personal,
                title: Some("主对话".to_owned()),
                project_id: None,
                role: RoleName::Main,
                agent_override: None,
                status: ThreadStatus::Idle,
                pinned: true,
                created_at: base_ts - 86_400_000,
                last_item_at: Some(base_ts - 300_000),
                task_id: None,
                workdir: None,
                current_run: None,
                queued_inputs: 0,
                context_used: None,
                context_size: None,
                available_commands: vec![],
                queue_paused: false,
                session_ref: Some("sess_demo_main_1".to_owned()),
                session_node: Some(mac_node.clone()),
                session_agent: Some(AgentId::from("agy")),
                resolved_cwd: Some("/workspace/harbor-roster".to_owned()),
            },
        );
        threads.insert(
            lane_harbor_sched.clone(),
            ThreadView {
                relation: None,
                parent_lane: None,
                parent_run: None,
                children_summary: None,
                last_run_status: None,
                delegate_status: None,
                delegate_agent: None,
                id: lane_harbor_sched.clone(),
                kind: ThreadKind::General,
                domain: Domain::Work,
                title: Some("修复夜班跨日排班冲突".to_owned()),
                project_id: Some(proj_harbor.clone()),
                role: RoleName::Main,
                agent_override: None,
                status: ThreadStatus::Waiting,
                pinned: true,
                created_at: base_ts - 7_200_000,
                last_item_at: Some(base_ts - 120_000),
                task_id: None,
                workdir: Some(WorkdirView {
                    node: Some(mac_node.clone()),
                    path: "/workspace/harbor-roster".to_owned(),
                    branch: Some("fix/overnight-shift".to_owned()),
                    worktree: true,
                }),
                current_run: None,
                queued_inputs: 0,
                // A thread deep into its window, whose agent announced its own commands.
                context_used: Some(168_000),
                context_size: Some(200_000),
                available_commands: vec![
                    "review".to_owned(),
                    "compact".to_owned(),
                    "init".to_owned(),
                ],
                queue_paused: false,
                session_ref: Some("sess_demo_harbor_sched".to_owned()),
                session_node: Some(mac_node.clone()),
                session_agent: Some(AgentId::from("claude")),
                resolved_cwd: Some("/workspace/harbor-roster/.ut-worktrees/fix-overnight-shift".to_owned()),
            },
        );
        threads.insert(
            lane_harbor_api.clone(),
            ThreadView {
                relation: None,
                parent_lane: None,
                parent_run: None,
                children_summary: None,
                last_run_status: None,
                delegate_status: None,
                delegate_agent: None,
                id: lane_harbor_api.clone(),
                kind: ThreadKind::General,
                domain: Domain::Work,
                title: Some("对接供应商字段变更".to_owned()),
                project_id: Some(proj_harbor.clone()),
                role: RoleName::Main,
                agent_override: Some(AgentSpec {
                    agent: AgentId::from("claude-agent-acp"),
                    model: None,
                    thinking: None,
                }),
                status: ThreadStatus::Idle,
                pinned: false,
                created_at: base_ts - 5_400_000,
                last_item_at: Some(base_ts - 600_000),
                task_id: None,
                workdir: Some(WorkdirView {
                    node: Some(mac_node.clone()),
                    path: "/workspace/harbor-roster".to_owned(),
                    branch: Some("feat/vendor-schema-v2".to_owned()),
                    worktree: true,
                }),
                current_run: None,
                queued_inputs: 0,
                context_used: None,
                context_size: None,
                available_commands: vec![],
                queue_paused: false,
                session_ref: Some("sess_demo_harbor_api".to_owned()),
                session_node: Some(mac_node.clone()),
                session_agent: Some(AgentId::from("claude")),
                resolved_cwd: Some("/workspace/harbor-roster/.ut-worktrees/vendor-v2".to_owned()),
            },
        );
        threads.insert(
            lane_handbook_sync.clone(),
            ThreadView {
                relation: None,
                parent_lane: None,
                parent_run: None,
                children_summary: None,
                last_run_status: None,
                delegate_status: None,
                delegate_agent: None,
                id: lane_handbook_sync.clone(),
                kind: ThreadKind::General,
                domain: Domain::Work,
                title: Some("核对发布说明清单".to_owned()),
                project_id: Some(proj_handbook.clone()),
                role: RoleName::Main,
                agent_override: None,
                status: ThreadStatus::Idle,
                pinned: false,
                created_at: base_ts - 3_600_000,
                last_item_at: Some(base_ts - 900_000),
                task_id: None,
                workdir: Some(WorkdirView {
                    node: Some(mac_node.clone()),
                    path: "/workspace/ops-handbook".to_owned(),
                    branch: Some("main".to_owned()),
                    worktree: false,
                }),
                current_run: None,
                queued_inputs: 0,
                context_used: None,
                context_size: None,
                available_commands: vec![],
                queue_paused: false,
                session_ref: None,
                session_node: None,
                session_agent: None,
                resolved_cwd: None,
            },
        );

        let mut items_by_lane = BTreeMap::new();
        items_by_lane.insert(
            lane_main.clone(),
            vec![
                TimelineItem {
                    id: ItemId::from("it_main_1"),
                    lane: lane_main.clone(),
                    run_id: None,
                    kind: ItemKind::User,
                    status: ItemStatus::Done,
                    ts: base_ts - 400_000,
                    ended_at: Some(base_ts - 400_000),
                    author: None,
                    text: Some("今天有哪些事在等我处理？".to_owned()),
                    truncated: false,
                    tool: None,
                    origin: Some(Origin {
                        kind: OriginKind::Owner,
                        label: "desktop".to_owned(),
                    }),
                    input: Some(InputId::from("in_main_1")),
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                },
                TimelineItem {
                    id: ItemId::from("it_main_2"),
                    lane: lane_main.clone(),
                    run_id: Some(RunId::from("run_main_1")),
                    kind: ItemKind::Assistant,
                    status: ItemStatus::Done,
                    ts: base_ts - 300_000,
                    ended_at: Some(base_ts - 295_000),
                    author: Some(AgentSpec {
                        agent: AgentId::from("agy"),
                        model: None,
                        thinking: None,
                    }),
                    text: Some(
                        "当前共 6 项等你：\n1. 1 封以你名义发给供应商联系人的确认邮件待批。\n2. 1 条机器人发往排班助手项目群的进度催办待确认。\n3. 1 条授权过期外发待重试。\n4. 1 个夜班口径问题等你回复。\n5. 1 份兜底期代码复核结论待确认。\n6. 1 条 GitHub 评论需要核实是否发出。".to_owned(),
                    ),
                    truncated: false,
                    tool: None,
                    origin: Some(Origin {
                        kind: OriginKind::Owner,
                        label: "desktop".to_owned(),
                    }),
                    input: None,
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                },
            ],
        );

        let sched_diff = DiffPayload {
            files: vec![
                DiffFileStat {
                    path: "src/scheduler/overnight.rs".to_owned(),
                    added: 14,
                    removed: 4,
                },
                DiffFileStat {
                    path: "tests/overnight_test.rs".to_owned(),
                    added: 22,
                    removed: 0,
                },
            ],
            unified: Some(
                concat!(
                    "--- a/src/scheduler/overnight.rs\n",
                    "+++ b/src/scheduler/overnight.rs\n",
                    "@@ -12,6 +12,16 @@\n",
                    " pub fn spans_midnight(start_min: u16, end_min: u16) -> bool {\n",
                    "-    end_min < start_min\n",
                    "+    end_min <= start_min\n",
                    "+}\n",
                    "+\n",
                    "+pub fn overlap_minutes(a_start: u16, a_end: u16, b_start: u16, b_end: u16) -> u16 {\n",
                    "+    let a_hi = if a_end <= a_start { a_end + 1440 } else { a_end };\n",
                    "+    let b_hi = if b_end <= b_start { b_end + 1440 } else { b_end };\n",
                    "+    a_hi.min(b_hi).saturating_sub(a_start.max(b_start))\n",
                    " }\n"
                )
                .to_owned(),
            ),
            blob: None,
        };

        items_by_lane.insert(
            lane_harbor_sched.clone(),
            vec![
                TimelineItem {
                    id: ItemId::from("it_sched_1"),
                    lane: lane_harbor_sched.clone(),
                    run_id: None,
                    kind: ItemKind::User,
                    status: ItemStatus::Done,
                    ts: base_ts - 260_000,
                    ended_at: Some(base_ts - 260_000),
                    author: None,
                    text: Some("修掉 22:00-06:00 跨日班次和早班重叠的漏判，并生成报告。".to_owned()),
                    truncated: false,
                    tool: None,
                    origin: Some(Origin {
                        kind: OriginKind::Owner,
                        label: "desktop".to_owned(),
                    }),
                    input: Some(InputId::from("in_sched_1")),
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                },
                TimelineItem {
                    id: ItemId::from("it_sched_1t"),
                    lane: lane_harbor_sched.clone(),
                    run_id: Some(RunId::from("run_sched_1")),
                    kind: ItemKind::Thought,
                    status: ItemStatus::Done,
                    ts: base_ts - 230_000,
                    ended_at: Some(base_ts - 228_000),
                    author: Some(AgentSpec {
                        agent: AgentId::from("agy"),
                        model: None,
                        thinking: None,
                    }),
                    text: Some(
                        "先确认跨日班次的结束时间是否按次日折算，再比较与早班的重叠分钟数。"
                            .to_owned(),
                    ),
                    truncated: false,
                    tool: None,
                    origin: None,
                    input: None,
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                },
                TimelineItem {
                    id: ItemId::from("it_sched_2"),
                    lane: lane_harbor_sched.clone(),
                    run_id: Some(RunId::from("run_sched_1")),
                    kind: ItemKind::Tool,
                    status: ItemStatus::Done,
                    ts: base_ts - 200_000,
                    ended_at: Some(base_ts - 190_000),
                    author: Some(AgentSpec {
                        agent: AgentId::from("agy"),
                        model: None,
                        thinking: None,
                    }),
                    text: None,
                    truncated: false,
                    tool: Some(ToolCallView {
                        title: "编辑 src/scheduler/overnight.rs".to_owned(),
                        kind: Some("edit".to_owned()),
                        input_summary: Some("补齐跨日时间折算与重叠计算".to_owned()),
                        output_summary: Some("已修改 2 个文件（+36 / -4）".to_owned()),
                        locations: vec![FileLocation {
                            path: "src/scheduler/overnight.rs".to_owned(),
                            line: Some(15),
                        }],
                        diff: Some(sched_diff.clone()),
                    }),
                    origin: None,
                    input: None,
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                },
                TimelineItem {
                    id: ItemId::from("it_sched_3"),
                    lane: lane_harbor_sched.clone(),
                    run_id: Some(RunId::from("run_sched_1")),
                    kind: ItemKind::Assistant,
                    status: ItemStatus::Done,
                    ts: base_ts - 120_000,
                    ended_at: Some(base_ts - 118_000),
                    author: Some(AgentSpec {
                        agent: AgentId::from("agy"),
                        model: None,
                        thinking: None,
                    }),
                    text: Some(
                        "已修复跨日重叠漏判，测试全部通过。明细导出见 `/workspace/harbor-roster/reports/shift-audit.html`（用系统浏览器打开）。".to_owned(),
                    ),
                    truncated: false,
                    tool: None,
                    origin: None,
                    input: None,
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                },
            ],
        );

        items_by_lane.insert(
            lane_harbor_api.clone(),
            vec![TimelineItem {
                id: ItemId::from("it_api_1"),
                lane: lane_harbor_api.clone(),
                run_id: Some(RunId::from("run_api_1")),
                kind: ItemKind::Assistant,
                status: ItemStatus::Done,
                ts: base_ts - 600_000,
                ended_at: Some(base_ts - 595_000),
                author: Some(AgentSpec {
                    agent: AgentId::from("claude-agent-acp"),
                    model: None,
                    thinking: None,
                }),
                text: Some("已完成供应商字段 v2 兼容适配草稿，等待确认切换窗口。".to_owned()),
                truncated: false,
                tool: None,
                origin: None,
                input: None,
                attachments: Vec::new(),
                linked_lane: None,
                linked_status: None,
            }],
        );

        items_by_lane.insert(
            lane_handbook_sync.clone(),
            vec![TimelineItem {
                id: ItemId::from("it_hb_1"),
                lane: lane_handbook_sync.clone(),
                run_id: Some(RunId::from("run_hb_1")),
                kind: ItemKind::Assistant,
                status: ItemStatus::Done,
                ts: base_ts - 900_000,
                ended_at: Some(base_ts - 895_000),
                author: Some(AgentSpec {
                    agent: AgentId::from("agy"),
                    model: None,
                    thinking: None,
                }),
                text: Some("已对照最新巡检日志核对 6 条发布说明，均与现状一致。".to_owned()),
                truncated: false,
                tool: None,
                origin: None,
                input: None,
                attachments: Vec::new(),
                linked_lane: None,
                linked_status: None,
            }],
        );

        let mut diffs_by_lane = BTreeMap::new();
        diffs_by_lane.insert(lane_harbor_sched.clone(), sched_diff);

        let mut progress_by_lane = BTreeMap::new();
        progress_by_lane.insert(
            lane_harbor_sched.clone(),
            ProgressView {
                lane: lane_harbor_sched.clone(),
                version: 2,
                goal: "修复跨日夜班重叠漏判并补齐测试".to_owned(),
                done: "更新 spans_midnight 与 overlap_minutes，新增 3 条边界单测".to_owned(),
                next: "等待确认夜班津贴口径后提交 PR".to_owned(),
                constraints: "不改动历史排班导出格式".to_owned(),
                updated_at: base_ts - 120_000,
                updated_by: Some(RunId::from("run_sched_1")),
            },
        );

        let vendor_meta = OutboxMeta {
            subject: Some("排班接口 v2 切换窗口确认".to_owned()),
            cc: vec!["项目经理".to_owned()],
            reply_to: None,
            feishu_card: None,
            mentions: Vec::new(),
        };
        let vendor_body = "您好，下周三 14:00 切换排班接口 v2 字段是否可行？请确认回执。";
        let vendor_hash = compute_outbox_hash(
            Identity::Owner,
            ChannelKind::Email,
            "供应商联系人",
            &vendor_meta,
            vendor_body,
        );

        let team_meta = OutboxMeta {
            feishu_card: Some(Box::new(ut_protocol::api::views::FeishuCardSpec {
                header: "排班助手 · 巡检与交付同步".to_owned(),
                subtitle: Some("Week 16 跨日夜班修复节点".to_owned()),
                tag: Some("待确认".to_owned()),
                tone: Some("blue".to_owned()),
                metrics: vec![
                    ut_protocol::api::views::FeishuCardMetric {
                        label: "单测通过率".to_owned(),
                        value: "100%".to_owned(),
                        hint: Some("新增 3 条跨日边界".to_owned()),
                        tone: Some("green".to_owned()),
                    },
                    ut_protocol::api::views::FeishuCardMetric {
                        label: "待拍板项".to_owned(),
                        value: "1 项".to_owned(),
                        hint: Some("夜班津贴口径".to_owned()),
                        tone: Some("orange".to_owned()),
                    },
                ],
                fields: vec![
                    ut_protocol::api::views::FeishuCardField {
                        label: "关联变更".to_owned(),
                        value: "**gh#41** 跨日夜班重叠修复".to_owned(),
                    },
                    ut_protocol::api::views::FeishuCardField {
                        label: "截止时间".to_owned(),
                        value: "今天 **18:00** 前".to_owned(),
                    },
                ],
                sections: vec![ut_protocol::api::views::FeishuCardSection {
                    title: Some("需重点核对".to_owned()),
                    markdown: "- 请 @林小羽 确认夜班津贴计算口径\n- 确认后直接合并 PR 并触发夜间回归"
                        .to_owned(),
                    tone: Some("blue".to_owned()),
                }],
                note: Some("由 UnTread 发件箱核对后以机器人身份发出".to_owned()),
                actions: vec![
                    ut_protocol::api::views::FeishuCardAction {
                        label: "查看 PR #41".to_owned(),
                        primary: true,
                        url: Some("https://github.com/example-org/harbor-roster/pull/41".to_owned()),
                    },
                    ut_protocol::api::views::FeishuCardAction {
                        label: "交付清单".to_owned(),
                        primary: false,
                        url: Some("https://docs.example.com/harbor-delivery".to_owned()),
                    },
                ],
            })),
            mentions: vec!["林小羽".to_owned(), "陈远航".to_owned()],
            ..OutboxMeta::default()
        };
        let team_body = "巡检同步：gh#41 跨日班次单测已过，请 @林小羽 @陈远航 今天 18:00 前确认夜班津贴口径。";
        let team_hash = compute_outbox_hash(
            Identity::Bot,
            ChannelKind::FeishuChat,
            "排班助手项目群",
            &team_meta,
            team_body,
        );

        let auth_body = "已整理本周巡检差异，请查阅排班仓库最新状态页。";
        let auth_hash = compute_outbox_hash(
            Identity::Owner,
            ChannelKind::FeishuDm,
            "值班主管",
            &OutboxMeta::default(),
            auth_body,
        );

        let unknown_body = "测试环境同步完成，等待复查。";
        let unknown_hash = compute_outbox_hash(
            Identity::Bot,
            ChannelKind::GithubComment,
            "example-org/harbor-roster#41",
            &OutboxMeta::default(),
            unknown_body,
        );

        let mut outbox = BTreeMap::new();
        outbox.insert(
            outbox_vendor.clone(),
            OutboxView {
                id: outbox_vendor.clone(),
                project_id: Some(proj_harbor.clone()),
                origin_lane: lane_harbor_api.clone(),
                origin: Origin {
                    kind: OriginKind::Job,
                    label: "patrol".to_owned(),
                },
                channel: ChannelKind::Email,
                target: TargetView {
                    display: "供应商联系人".to_owned(),
                    detail: Some("ut@localhost".to_owned()),
                },
                identity: Identity::Owner,
                text: vendor_body.to_owned(),
                meta: vendor_meta,
                draft_version: 1,
                content_hash: vendor_hash.clone(),
                status: OutboxStatus::QueuedUnsent,
                confirm_required: true,
                preflight: None,
                approval_id: Some(appr_send_owner.clone()),
                attempts: 0,
                send_by: Some(base_ts + 7_200_000),
                sent_at: None,
                error: None,
                revisions: vec![ut_protocol::api::views::OutboxRevisionView {
                    draft_version: 1,
                    text: vendor_body.to_owned(),
                    content_hash: vendor_hash,
                    by_kind: "patrol".to_owned(),
                    ts: base_ts - 900_000,
                }],
                created_at: base_ts - 900_000,
                updated_at: base_ts - 900_000,
            },
        );
        outbox.insert(
            outbox_team.clone(),
            OutboxView {
                id: outbox_team.clone(),
                project_id: Some(proj_harbor.clone()),
                origin_lane: lane_harbor_sched.clone(),
                origin: Origin {
                    kind: OriginKind::Job,
                    label: "patrol".to_owned(),
                },
                channel: ChannelKind::FeishuChat,
                target: TargetView {
                    display: "排班助手项目群".to_owned(),
                    detail: None,
                },
                identity: Identity::Bot,
                text: team_body.to_owned(),
                meta: team_meta,
                draft_version: 1,
                content_hash: team_hash.clone(),
                status: OutboxStatus::QueuedUnsent,
                confirm_required: true,
                preflight: None,
                approval_id: Some(appr_send_bot.clone()),
                attempts: 0,
                send_by: None,
                sent_at: None,
                error: None,
                revisions: vec![ut_protocol::api::views::OutboxRevisionView {
                    draft_version: 1,
                    text: team_body.to_owned(),
                    content_hash: team_hash,
                    by_kind: "patrol".to_owned(),
                    ts: base_ts - 600_000,
                }],
                created_at: base_ts - 600_000,
                updated_at: base_ts - 600_000,
            },
        );
        outbox.insert(
            outbox_auth.clone(),
            OutboxView {
                id: outbox_auth.clone(),
                project_id: Some(proj_harbor.clone()),
                origin_lane: lane_harbor_sched.clone(),
                origin: Origin {
                    kind: OriginKind::Owner,
                    label: "desktop".to_owned(),
                },
                channel: ChannelKind::FeishuDm,
                target: TargetView {
                    display: "值班主管".to_owned(),
                    detail: None,
                },
                identity: Identity::Owner,
                text: auth_body.to_owned(),
                meta: OutboxMeta::default(),
                draft_version: 1,
                content_hash: auth_hash.clone(),
                status: OutboxStatus::AwaitingAuth,
                confirm_required: true,
                preflight: None,
                approval_id: Some(appr_send_auth.clone()),
                attempts: 1,
                send_by: None,
                sent_at: None,
                error: Some(ut_protocol::api::views::DeliveryError {
                    reason: "飞书 user 令牌已过期".to_owned(),
                    action_hint: Some("settings:connectors".to_owned()),
                }),
                revisions: vec![ut_protocol::api::views::OutboxRevisionView {
                    draft_version: 1,
                    text: auth_body.to_owned(),
                    content_hash: auth_hash,
                    by_kind: "owner".to_owned(),
                    ts: base_ts - 1_500_000,
                }],
                created_at: base_ts - 1_500_000,
                updated_at: base_ts - 1_400_000,
            },
        );
        outbox.insert(
            outbox_unknown.clone(),
            OutboxView {
                id: outbox_unknown.clone(),
                project_id: Some(proj_harbor.clone()),
                origin_lane: lane_harbor_sched.clone(),
                origin: Origin {
                    kind: OriginKind::Job,
                    label: "patrol".to_owned(),
                },
                channel: ChannelKind::GithubComment,
                target: TargetView {
                    display: "example-org/harbor-roster#41".to_owned(),
                    detail: None,
                },
                identity: Identity::Bot,
                text: unknown_body.to_owned(),
                meta: OutboxMeta::default(),
                draft_version: 1,
                content_hash: unknown_hash.clone(),
                status: OutboxStatus::Unknown,
                confirm_required: false,
                preflight: None,
                approval_id: None,
                attempts: 1,
                send_by: None,
                sent_at: None,
                error: Some(ut_protocol::api::views::DeliveryError {
                    reason: "请求超时，无法确认对方是否已收到；禁止自动重发".to_owned(),
                    action_hint: None,
                }),
                revisions: vec![ut_protocol::api::views::OutboxRevisionView {
                    draft_version: 1,
                    text: unknown_body.to_owned(),
                    content_hash: unknown_hash,
                    by_kind: "patrol".to_owned(),
                    ts: base_ts - 2_000_000,
                }],
                created_at: base_ts - 2_000_000,
                updated_at: base_ts - 1_900_000,
            },
        );

        let mut approvals = BTreeMap::new();
        approvals.insert(
            appr_send_owner.clone(),
            ApprovalView {
                id: appr_send_owner.clone(),
                kind: ApprovalKind::Send,
                status: ApprovalStatus::Pending,
                origin_lane: lane_harbor_api.clone(),
                task_id: None,
                outbox_id: Some(outbox_vendor.clone()),
                identity: Some(Identity::Owner),
                review_id: None,
                forwarded: false,
                draft_version: 1,
                created_at: base_ts - 900_000,
                expires_at: Some(base_ts + 7_200_000),
                title: "以我名义发送邮件给 供应商联系人".to_owned(),
                detail: vendor_body.to_owned(),
                options: vec![
                    ApprovalOption {
                        id: "approve".to_owned(),
                        label: "批准发送".to_owned(),
                        kind: ApprovalOptionKind::Approve,
                    },
                    ApprovalOption {
                        id: "reject".to_owned(),
                        label: "拒绝".to_owned(),
                        kind: ApprovalOptionKind::Reject,
                    },
                ],
                decided_at: None,
                decided_via: None,
            },
        );
        approvals.insert(
            appr_send_bot.clone(),
            ApprovalView {
                id: appr_send_bot.clone(),
                kind: ApprovalKind::Send,
                status: ApprovalStatus::Pending,
                origin_lane: lane_harbor_sched.clone(),
                task_id: None,
                outbox_id: Some(outbox_team.clone()),
                identity: Some(Identity::Bot),
                review_id: None,
                forwarded: false,
                draft_version: 1,
                created_at: base_ts - 600_000,
                expires_at: None,
                title: "以机器人名义发送至 排班助手项目群".to_owned(),
                detail: team_body.to_owned(),
                options: vec![
                    ApprovalOption {
                        id: "approve".to_owned(),
                        label: "确认发送".to_owned(),
                        kind: ApprovalOptionKind::Approve,
                    },
                    ApprovalOption {
                        id: "reject".to_owned(),
                        label: "拒绝".to_owned(),
                        kind: ApprovalOptionKind::Reject,
                    },
                ],
                decided_at: None,
                decided_via: None,
            },
        );
        approvals.insert(
            appr_send_auth.clone(),
            ApprovalView {
                id: appr_send_auth,
                kind: ApprovalKind::Send,
                status: ApprovalStatus::Approved,
                origin_lane: lane_harbor_sched.clone(),
                task_id: None,
                outbox_id: Some(outbox_auth),
                identity: Some(Identity::Owner),
                review_id: None,
                forwarded: false,
                draft_version: 1,
                created_at: base_ts - 1_500_000,
                expires_at: None,
                title: "以我名义发送私聊给 值班主管".to_owned(),
                detail: auth_body.to_owned(),
                options: vec![
                    ApprovalOption {
                        id: "approve".to_owned(),
                        label: "批准发送".to_owned(),
                        kind: ApprovalOptionKind::Approve,
                    },
                    ApprovalOption {
                        id: "reject".to_owned(),
                        label: "拒绝".to_owned(),
                        kind: ApprovalOptionKind::Reject,
                    },
                ],
                decided_at: Some(base_ts - 1_450_000),
                decided_via: Some("desktop".to_owned()),
            },
        );
        approvals.insert(
            appr_ask.clone(),
            ApprovalView {
                id: appr_ask.clone(),
                kind: ApprovalKind::Ask,
                status: ApprovalStatus::Pending,
                origin_lane: lane_harbor_sched.clone(),
                task_id: None,
                outbox_id: None,
                identity: None,
                review_id: None,
                forwarded: false,
                draft_version: 1,
                created_at: base_ts - 300_000,
                expires_at: None,
                title: "夜班跨日津贴按起算日还是结束日归属？".to_owned(),
                detail: "22:00-06:00 跨日班次在统计月报时，请明确归属到起算日还是结束日。"
                    .to_owned(),
                options: vec![ApprovalOption {
                    id: "reply".to_owned(),
                    label: "回复".to_owned(),
                    kind: ApprovalOptionKind::Reply,
                }],
                decided_at: None,
                decided_via: None,
            },
        );
        approvals.insert(
            appr_review.clone(),
            ApprovalView {
                id: appr_review.clone(),
                kind: ApprovalKind::Review,
                status: ApprovalStatus::Pending,
                origin_lane: lane_harbor_api.clone(),
                task_id: None,
                outbox_id: None,
                identity: None,
                review_id: Some(review_id.clone()),
                forwarded: false,
                draft_version: 1,
                created_at: base_ts - 200_000,
                expires_at: None,
                title: "兜底复核结论：harbor-roster（a1b2c3..d4e5f6）".to_owned(),
                detail:
                    "agy 只读复核 Claude Code 兜底期改动：1 处边界提醒，详见 src/vendor.rs:48。"
                        .to_owned(),
                options: vec![ApprovalOption {
                    id: "ack".to_owned(),
                    label: "知道了".to_owned(),
                    kind: ApprovalOptionKind::Ack,
                }],
                decided_at: None,
                decided_via: None,
            },
        );

        let mut reviews = BTreeMap::new();
        reviews.insert(
            review_id.clone(),
            ReviewView {
                id: review_id.clone(),
                handoff_id: ut_protocol::api::types::HandoffId::from("ho_1"),
                lane: lane_harbor_api.clone(),
                range: CommitRange {
                    repo: "example-org/harbor-roster".to_owned(),
                    branch: Some("feat/vendor-schema-v2".to_owned()),
                    base: Some("a1b2c3d".to_owned()),
                    head: Some("d4e5f6a".to_owned()),
                },
                status: ReviewStatus::Done,
                verdict: Some(ReviewVerdict::Issues),
                findings: Some(
                    "- `src/vendor.rs:48`：空字符串字段未按缺失值回退，建议补单测。".to_owned(),
                ),
                task_id: None,
                created_at: base_ts - 210_000,
                changed_during_review: Vec::new(),
                approval_id: None,
            },
        );

        let mut tasks = BTreeMap::new();
        tasks.insert(
            TaskId::from("t1"),
            TaskView {
                relation: None,
                parent_lane: None,
                parent_run: None,
                children_summary: None,
                parent_task: None,
                id: TaskId::from("t1"),
                lane: lane_harbor_api.clone(),
                origin_lane: Some(lane_main.clone()),
                goal: "适配供应商字段 v2 并补齐单测".to_owned(),
                status: TaskStatus::Done,
                attempt: 1,
                node: Some(vps_node.clone()),
                agent: AgentSpec {
                    agent: AgentId::from("claude-agent-acp"),
                    model: None,
                    thinking: None,
                },
                workdir: Some(WorkdirView {
                    node: Some(vps_node.clone()),
                    path: "/workspace/harbor-roster".to_owned(),
                    branch: Some("feat/vendor-schema-v2".to_owned()),
                    worktree: true,
                }),
                segments: vec![ExecSegment {
                    agent: AgentSpec {
                        agent: AgentId::from("claude-agent-acp"),
                        model: None,
                        thinking: None,
                    },
                    node: vps_node.clone(),
                    slot: AgentSlot::Fallback,
                    epoch: Some(2),
                    attempt: 1,
                    range: Some(CommitRange {
                        repo: "example-org/harbor-roster".to_owned(),
                        branch: Some("feat/vendor-schema-v2".to_owned()),
                        base: Some("a1b2c3d".to_owned()),
                        head: Some("d4e5f6a".to_owned()),
                    }),
                    started_at: base_ts - 1_200_000,
                    ended_at: Some(base_ts - 600_000),
                }],
                review_id: Some(review_id.clone()),
                created_at: base_ts - 1_200_000,
                ended_at: Some(base_ts - 600_000),
                result_summary: Some("已提交 2 个 commit，复核有 1 条边界提醒".to_owned()),
            },
        );

        let mut devices = BTreeMap::new();
        devices.insert(
            desktop_dev.clone(),
            DeviceView {
                id: desktop_dev.clone(),
                name: "我的 MacBook 桌面端".to_owned(),
                platform: "macos".to_owned(),
                role: DeviceRole::Client,
                created_at: base_ts - 86_400_000,
                last_seen: Some(base_ts),
                ip_masked: Some("127.0.0.1".to_owned()),
                versions: vec![VersionReport {
                    component: Component::Desktop,
                    version: "0.30.0".to_owned(),
                    commit: "dev-local".to_owned(),
                    build_seq: None,
                    built_at: None,
                    target: Some("aarch64-apple-darwin".to_owned()),
                    externals: Vec::new(),
                }],
            },
        );
        devices.insert(
            mac_node.clone(),
            DeviceView {
                id: mac_node.clone(),
                name: "Mac 节点".to_owned(),
                platform: "macos".to_owned(),
                role: DeviceRole::Node,
                created_at: base_ts - 86_400_000,
                last_seen: Some(base_ts - 2_000),
                ip_masked: Some("10.0.0.*".to_owned()),
                versions: Vec::new(),
            },
        );
        devices.insert(
            vps_node.clone(),
            DeviceView {
                id: vps_node.clone(),
                name: "VPS 兜底节点".to_owned(),
                platform: "linux".to_owned(),
                role: DeviceRole::Node,
                created_at: base_ts - 86_400_000,
                last_seen: Some(base_ts - 4_000),
                ip_masked: Some("127.0.0.1".to_owned()),
                versions: Vec::new(),
            },
        );

        let mut nodes = BTreeMap::new();
        nodes.insert(
            mac_node.clone(),
            NodeView {
                device_id: mac_node.clone(),
                name: "Mac 节点".to_owned(),
                online: true,
                seat_rank: Some(0),
                agents: vec![
                    AgentProbe {
                        agent: AgentId::from("agy"),
                        version: Some("1.5.25".to_owned()),
                        ready: true,
                        capabilities: AgentCapabilities {
                            interject: true,
                            resume: true,
                            compact: false,
                            permission_request: true,
                            ask: true,
                            headless: true,
                        },
                        reason: None,
                        models: Vec::new(),
                    },
                    AgentProbe {
                        agent: AgentId::from("claude-agent-acp"),
                        version: Some("0.115.1".to_owned()),
                        ready: true,
                        capabilities: AgentCapabilities {
                            interject: true,
                            resume: true,
                            compact: false,
                            permission_request: false,
                            ask: true,
                            headless: true,
                        },
                        reason: None,
                        models: Vec::new(),
                    },
                ],
                running_sessions: 1,
                warm_sessions: 0,
                max_parallel: Some(4),
                last_heartbeat: Some(base_ts - 2_000),
            },
        );
        nodes.insert(
            vps_node.clone(),
            NodeView {
                device_id: vps_node.clone(),
                name: "VPS 兜底节点".to_owned(),
                online: true,
                seat_rank: Some(1),
                agents: vec![AgentProbe {
                    agent: AgentId::from("claude-agent-acp"),
                    version: Some("0.115.1".to_owned()),
                    ready: true,
                    capabilities: AgentCapabilities {
                        interject: true,
                        resume: true,
                        compact: false,
                        permission_request: false,
                        ask: true,
                        headless: true,
                    },
                    reason: None,
                    models: Vec::new(),
                }],
                running_sessions: 0,
                warm_sessions: 1,
                max_parallel: Some(2),
                last_heartbeat: Some(base_ts - 4_000),
            },
        );

        let seat = SeatView {
            epoch: 3,
            phase: SeatPhase::Active,
            holder: Some(mac_node.clone()),
            holder_name: Some("Mac 节点".to_owned()),
            on_preferred: true,
            slot: AgentSlot::Primary,
            agent: AgentSpec {
                agent: AgentId::from("agy"),
                model: None,
                thinking: None,
            },
            since: base_ts - 1_800_000,
            target: None,
            last_handoff: Some(ut_protocol::api::types::HandoffId::from("ho_1")),
            waiting_on_preferred: Vec::new(),
            blocked_on: Vec::new(),
        };

        let mut role_map = BTreeMap::new();
        role_map.insert(
            RoleName::Main,
            RoleBinding {
                agent: AgentChoice::Fixed(AgentId::from("agy")),
                model: None,
                node: None,
                note: Some("默认主席位".to_owned()),
            },
        );
        role_map.insert(
            RoleName::Fallback,
            RoleBinding {
                agent: AgentChoice::Fixed(AgentId::from("claude-agent-acp")),
                model: None,
                node: None,
                note: Some("兜底席位".to_owned()),
            },
        );
        role_map.insert(
            RoleName::Patrol,
            RoleBinding {
                agent: AgentChoice::Fixed(AgentId::from("agy")),
                model: None,
                node: None,
                note: Some("只读巡检".to_owned()),
            },
        );

        let roles = RolesView {
            snapshot_id: "roles-v1".to_owned(),
            hash: "sha256:roles-demo".to_owned(),
            loaded_at: base_ts - 86_400_000,
            roles: role_map,
            errors: Vec::new(),
            native_tools_open: Vec::new(),
        };

        let components = vec![
            ComponentStatus {
                name: "ut-hub".to_owned(),
                state: ComponentState::Ok,
                detail: Some("假主内存模式".to_owned()),
                version: Some("0.30.0".to_owned()),
            },
            ComponentStatus {
                name: "agy".to_owned(),
                state: ComponentState::Ok,
                detail: Some("探针通过".to_owned()),
                version: Some("1.5.25".to_owned()),
            },
            ComponentStatus {
                name: "claude-agent-acp".to_owned(),
                state: ComponentState::Ok,
                detail: Some("探针通过".to_owned()),
                version: Some("0.115.1".to_owned()),
            },
            ComponentStatus {
                name: "feishu-user".to_owned(),
                state: ComponentState::Degraded,
                detail: Some("令牌过期，1 条外发等待授权".to_owned()),
                version: Some("lark-cli".to_owned()),
            },
        ];

        let mut active_invites = HashMap::new();
        active_invites.insert("demo-invite-secret-01".to_owned(), DeviceRole::Client);

        let demo_pub = BASE64.encode(
            SigningKey::from_bytes(&DEMO_DEVICE_SEED)
                .verifying_key()
                .to_bytes(),
        );
        let mut device_public_keys = HashMap::new();
        device_public_keys.insert(desktop_dev, demo_pub);

        let project_events =
            crate::fake_hub_folio::demo_project_events(base_ts, &proj_harbor, &proj_handbook);
        let project_status_snapshots =
            crate::fake_hub_folio::demo_project_status_snapshots(base_ts, &proj_harbor);
        let briefing = Some(crate::fake_hub_folio::demo_briefing(base_ts));
        let kb_docs = crate::fake_hub_folio::demo_kb_docs();

        let hub_settings = HubSettingsView {
            tz: "Asia/Shanghai".to_owned(),
            tz_overridden_by_env: false,
            feishu: FeishuSettingsView {
                observer_available: true,
                shadow_mode: false,
                observe_groups: true,
                observe_dm: false,
                mute_chats: vec!["闲聊测试群".to_owned()],
                observer_interval_s: 120,
                stream_replies: true,
                ack_reaction_enabled: true,
                ack_emoji: "OnIt".to_owned(),
                ack_done_emoji: None,
                observer_status: Some(FeishuObserverStatusView {
                    ok: true,
                    last_run_at: Some(base_ts - 45_000),
                    last_ok_at: Some(base_ts - 45_000),
                    fetched: 18,
                    inserted: 4,
                    enriched_chats: 3,
                    uat_expired: false,
                    consecutive_failures: 0,
                    error: None,
                }),
                known_chats: vec![
                    KnownFeishuChatView {
                        key: "港湾交付群".to_owned(),
                        name: "港湾交付群".to_owned(),
                        chat_type: "group".to_owned(),
                        muted: false,
                    },
                    KnownFeishuChatView {
                        key: "产品评审群".to_owned(),
                        name: "产品评审群".to_owned(),
                        chat_type: "group".to_owned(),
                        muted: false,
                    },
                    KnownFeishuChatView {
                        key: "闲聊测试群".to_owned(),
                        name: "闲聊测试群".to_owned(),
                        chat_type: "group".to_owned(),
                        muted: true,
                    },
                ],
            },
            triage: TriageSettingsView {
                enabled: true,
                interval_s: 60,
                batch: 50,
            },
            sources: SourcesSettingsView {
                mail_enabled: true,
                mail_interval_secs: 300,
                mail_accounts: vec![MailSourceSettingView {
                    id: "work".to_owned(),
                    kind: "lark_cli".to_owned(),
                    domain: "work".to_owned(),
                    enabled: true,
                    interval_secs: 300,
                    max_fetch: 30,
                }],
                git: Some(GitSourceSettingView {
                    enabled: true,
                    scan_local_projects: true,
                    interval_secs: 600,
                    lookback_days: 7,
                    github_repos: vec!["example-org/harbor-web".to_owned()],
                    gitlab_repos: Vec::new(),
                }),
                plugins: vec![PluginSourceSettingView {
                    id: "daily-metrics".to_owned(),
                    domain: "work".to_owned(),
                    enabled: true,
                    interval_secs: 1800,
                }],
            },
            jobs: vec![
                ScheduledJobView {
                    name: "morning_brief".to_owned(),
                    schedule_label: "每天 08:30".to_owned(),
                    action: "today_briefing".to_owned(),
                    lane: "console:main".to_owned(),
                    enabled: true,
                    next_run_at: Some(base_ts + 3_600_000),
                    last_run_at: Some(base_ts - 82_800_000),
                    last_error: None,
                },
                ScheduledJobView {
                    name: "weekly_review".to_owned(),
                    schedule_label: "每周一 09:00".to_owned(),
                    action: "weekly_review".to_owned(),
                    lane: "console:main".to_owned(),
                    enabled: true,
                    next_run_at: Some(base_ts + 86_400_000),
                    last_run_at: Some(base_ts - 604_800_000),
                    last_error: None,
                },
                ScheduledJobView {
                    name: "night_cleanup".to_owned(),
                    schedule_label: "每天 03:00".to_owned(),
                    action: "cleanup".to_owned(),
                    lane: "task:cleanup".to_owned(),
                    enabled: false,
                    next_run_at: None,
                    last_run_at: None,
                    last_error: None,
                },
            ],
        };

        let mut hub = Self {
            hub_id,
            hub_static_pub: DEMO_HUB_STATIC_PUB,
            seq: 10,
            now_ms: base_ts,
            projects,
            status_pages,
            threads,
            runs: BTreeMap::new(),
            items_by_lane,
            queued_inputs: BTreeMap::new(),
            diffs_by_lane,
            progress_by_lane,
            approvals,
            outbox,
            tasks,
            reviews,
            waiting: BTreeMap::new(),
            seat,
            devices,
            nodes,
            roles,
            hub_settings,
            bot_outbound_rules: vec![ut_protocol::api::views::BotOutboundRuleView {
                id: "bot_0102030405060708".to_owned(),
                channel: ChannelKind::FeishuChat,
                target_display: "巡检同步群".to_owned(),
                enabled: true,
                granted_via: "approval_card".to_owned(),
                updated_at: base_ts - 3_600_000,
                blocked_missing_bot_creds: false,
            }],
            components,
            project_events,
            project_status_snapshots,
            briefing,
            kb_docs,
            active_invites,
            revoked_devices: Vec::new(),
            device_public_keys,
            handshake_hash: TEST_HANDSHAKE_HASH,
            pending_challenge: None,
            outbox_delivery_outcomes: HashMap::new(),
            max_blob_bytes: DEFAULT_FAKE_HUB_MAX_BLOB_BYTES,
            blobs: HashMap::new(),
            blob_uploads: HashMap::new(),
            durable_log: Vec::new(),
            client_ops: HashMap::new(),
            water_level: ut_protocol::api::views::WaterLevelView {
                mode: ut_protocol::api::views::WaterLevelMode::Normal,
                since_ms: None,
                days_in_rest: 0,
            },
            dream_runs: vec![ut_protocol::api::views::DreamRunView {
                run_id: "dream_demo_1".to_owned(),
                ts_ms: base_ts - 5 * 3_600_000,
                summary_line: "昨晚记忆改了 1 处：USER.md +1".to_owned(),
                files: vec![ut_protocol::api::views::DreamFileDiffSummary {
                    path: "USER.md".to_owned(),
                    added_count: 1,
                    removed_count: 0,
                    added_lines: vec!["- 2026-12-06 给外部供应商发邮件倾向先给结论再列要点".to_owned()],
                    removed_lines: vec![],
                }],
                archive_paths: vec![],
                rolled_back_at: None,
            }],
            learned_items: vec![ut_protocol::api::views::LearnedItemView {
                id: "ln_demo_style_1".to_owned(),
                kind: ut_protocol::api::views::LearnedKindView::StyleNote,
                domain: ut_protocol::api::views::LearningDomainView::Work,
                recipient_key: Some("供应商接口人".to_owned()),
                summary: "对外邮件先亮结论，少用客套铺垫".to_owned(),
                content: "对外邮件先亮结论，少用客套铺垫".to_owned(),
                provenance: "ob_harbor_vendor_2".to_owned(),
                created_at: base_ts - 2 * 3_600_000,
                status: ut_protocol::api::views::LearnedStatusView::Active,
            }],
            rule_candidates: vec![RuleCandidateView {
                id: "rule_demo".to_owned(),
                text: "排班变动先列出受影响的班次。".to_owned(),
                accepted: false,
                sources: vec![
                    RuleSourceView {
                        input_id: 71,
                        lane: "console:main".to_owned(),
                        ts_ms: base_ts - 29 * 3_600_000,
                    },
                    RuleSourceView {
                        input_id: 72,
                        lane: "th_harbor_sched".to_owned(),
                        ts_ms: base_ts - 26 * 3_600_000,
                    },
                ],
            }],
            snoozed_approvals: HashMap::new(),
            life_workbench: demo_life_workbench(base_ts),
            noticing_history: HashMap::new(),
            fcm_enabled: false,
            device_push_token_registered: false,
            next_id: 100,
        };
        hub.rebuild_waiting();
        hub
    }

    /// Registers a device's base64-encoded 32-byte Ed25519 public key for `AuthProof` verification.
    pub fn register_device_key(&mut self, device_id: DeviceId, public_key_b64: String) {
        self.device_public_keys.insert(device_id, public_key_b64);
    }

    /// Sets the channel binding Noise handshake hash expected during `AuthProof` verification.
    pub fn set_handshake_hash(&mut self, hash: [u8; 32]) {
        self.handshake_hash = hash;
    }

    /// Configures the delivery outcome for `outbox_id` when [`Self::step_outbox_delivery`] finishes.
    pub fn set_outbox_delivery_outcome(
        &mut self,
        outbox_id: OutboxId,
        outcome: OutboxDeliveryOutcome,
    ) {
        self.outbox_delivery_outcomes.insert(outbox_id, outcome);
    }

    /// Advances an outbox item by one delivery stage:
    /// `Approved -> Sending`, then `Sending -> Sent | Failed | AwaitingAuth | Unknown`.
    pub fn step_outbox_delivery(&mut self, outbox_id: &OutboxId) -> Vec<HubFrame> {
        let Some(ob) = self.outbox.get_mut(outbox_id) else {
            return Vec::new();
        };
        let ts = self.now_ms + 1_000;
        let next_state = match ob.status {
            OutboxStatus::Approved => {
                ob.status = OutboxStatus::Sending;
                ob.attempts += 1;
                ob.updated_at = ts;
                Some(ob.clone())
            }
            OutboxStatus::Sending => {
                let outcome = self
                    .outbox_delivery_outcomes
                    .get(outbox_id)
                    .cloned()
                    .unwrap_or(OutboxDeliveryOutcome::Sent);
                match outcome {
                    OutboxDeliveryOutcome::Sent => {
                        ob.status = OutboxStatus::Sent;
                        ob.sent_at = Some(ts);
                        ob.error = None;
                    }
                    OutboxDeliveryOutcome::Failed(reason) => {
                        ob.status = OutboxStatus::Failed;
                        ob.error = Some(DeliveryError {
                            reason,
                            action_hint: None,
                        });
                    }
                    OutboxDeliveryOutcome::AwaitingAuth(reason) => {
                        ob.status = OutboxStatus::AwaitingAuth;
                        ob.error = Some(DeliveryError {
                            reason,
                            action_hint: Some("settings:connectors".to_owned()),
                        });
                    }
                    OutboxDeliveryOutcome::Unknown(reason) => {
                        ob.status = OutboxStatus::Unknown;
                        ob.error = Some(DeliveryError {
                            reason,
                            action_hint: None,
                        });
                    }
                }
                ob.updated_at = ts;
                Some(ob.clone())
            }
            _ => None,
        };
        let Some(cloned) = next_state else {
            return Vec::new();
        };
        self.now_ms = ts;
        let mut frames = vec![self.emit_durable(Change::Upsert {
            data: Box::new(EntityView::Outbox(cloned)),
        })];
        frames.extend(self.sync_waiting_events());
        frames
    }

    /// Advances all `Approved` / `Sending` outbox items by one delivery stage.
    pub fn step_all_outbox_deliveries(&mut self) -> Vec<HubFrame> {
        let ids: Vec<OutboxId> = self
            .outbox
            .iter()
            .filter(|(_, o)| matches!(o.status, OutboxStatus::Approved | OutboxStatus::Sending))
            .map(|(id, _)| id.clone())
            .collect();
        let mut frames = Vec::new();
        for id in ids {
            frames.extend(self.step_outbox_delivery(&id));
        }
        frames
    }

    fn sync_fake_queue_count(&mut self, lane: &LaneId, events: &mut Vec<HubFrame>) {
        let qlen = self
            .queued_inputs
            .get(lane)
            .map(|q| {
                q.iter()
                    .filter(|i| i.status == InputStatus::Received)
                    .count() as u32
            })
            .unwrap_or(0);
        if let Some(t) = self.threads.get_mut(lane) {
            t.queued_inputs = qlen;
            let tc = t.clone();
            events.push(self.emit_durable(Change::Upsert {
                data: Box::new(EntityView::Thread(tc)),
            }));
        }
    }

    fn execute_fake_turn(
        &mut self,
        lane: &LaneId,
        input_id: InputId,
        text: String,
        attachments: Vec<ut_protocol::api::types::BlobRef>,
        events: &mut Vec<HubFrame>,
    ) {
        let Some(thread) = self.threads.get(lane).cloned() else {
            return;
        };
        let was_running = thread.status == ThreadStatus::Running || thread.current_run.is_some();
        let ts = self.tick();
        let user_item = TimelineItem {
            id: ItemId(format!("in:{input_id}")),
            lane: lane.clone(),
            run_id: None,
            kind: ItemKind::User,
            status: ItemStatus::Done,
            ts,
            ended_at: Some(ts),
            author: None,
            text: Some(text.clone()),
            truncated: false,
            tool: None,
            origin: Some(Origin {
                kind: OriginKind::Owner,
                label: "desktop".to_owned(),
            }),
            input: Some(input_id),
            attachments,
            linked_lane: None,
            linked_status: None,
        };
        self.items_by_lane
            .entry(lane.clone())
            .or_default()
            .push(user_item.clone());
        events.push(self.emit_durable(Change::Upsert {
            data: Box::new(EntityView::Item(user_item)),
        }));

        let reply_text = format!(
            "已收到：「{text}」。当前由 {} 处理完成。",
            self.seat.agent.agent
        );
        let run_seq = self.alloc_id();
        let run_id = RunId(format!("run_{run_seq}"));
        let agent_spec = thread
            .agent_override
            .clone()
            .unwrap_or_else(|| self.seat.agent.clone());
        let reply_ts = self.tick();
        let run_view = RunView {
            id: run_id.clone(),
            lane: lane.clone(),
            status: RunStatus::Done,
            origin: Origin {
                kind: OriginKind::Owner,
                label: "desktop".to_owned(),
            },
            agent: agent_spec.clone(),
            node: self.seat.holder.clone(),
            epoch: Some(self.seat.epoch),
            attempt: 1,
            started_at: ts,
            ended_at: Some(reply_ts),
            stop_reason: Some("end_turn".to_owned()),
            native_tools_unrestricted: false,
            snapshot_ref: Some(format!("refs/ut/snap/{}/0/{run_seq}", lane.0)),
            snapshot_commit: Some(format!("{run_seq:040x}")),
        };
        self.runs.insert(run_id.clone(), run_view.clone());
        let reply_item = TimelineItem {
            id: ItemId(format!("it_{}", self.alloc_id())),
            lane: lane.clone(),
            run_id: Some(run_id),
            kind: ItemKind::Assistant,
            status: ItemStatus::Done,
            ts: reply_ts,
            ended_at: Some(reply_ts),
            author: Some(agent_spec),
            text: Some(reply_text),
            truncated: false,
            tool: None,
            origin: None,
            input: None,
            attachments: Vec::new(),
            linked_lane: None,
            linked_status: None,
        };
        self.items_by_lane
            .entry(lane.clone())
            .or_default()
            .push(reply_item.clone());
        events.push(self.emit_durable(Change::Upsert {
            data: Box::new(EntityView::Run(run_view)),
        }));
        if let Some(t) = self.threads.get_mut(lane) {
            t.last_item_at = Some(reply_ts);
            t.queue_paused = false;
            if !was_running {
                t.status = ThreadStatus::Idle;
                t.current_run = None;
            }
            let t_clone = t.clone();
            events.push(self.emit_durable(Change::Upsert {
                data: Box::new(EntityView::Thread(t_clone)),
            }));
        }
        events.push(self.emit_durable(Change::Upsert {
            data: Box::new(EntityView::Item(reply_item)),
        }));
    }

    /// Simulates a running turn ending normally on `FakeHub`, auto-dispatching the next queued
    /// prompt if the lane's queue is not paused (mirroring real `ut-hub::lane::dispatch`).
    pub fn complete_running_turn(&mut self, lane: &LaneId) -> Vec<HubFrame> {
        let mut events = Vec::new();
        let paused = if let Some(t) = self.threads.get_mut(lane) {
            t.status = ThreadStatus::Idle;
            t.current_run = None;
            let p = t.queue_paused;
            let tc = t.clone();
            events.push(self.emit_durable(Change::Upsert {
                data: Box::new(EntityView::Thread(tc)),
            }));
            p
        } else {
            return events;
        };
        if !paused {
            let next = self.queued_inputs.get_mut(lane).and_then(|q| {
                q.iter()
                    .position(|i| i.status == InputStatus::Received)
                    .map(|pos| {
                        let mut it = q.remove(pos);
                        it.status = InputStatus::Done;
                        it
                    })
            });
            if let Some(inp) = next {
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Input(inp.clone())),
                }));
                let text = inp.text.unwrap_or(inp.preview);
                self.execute_fake_turn(lane, inp.id, text, inp.attachments, &mut events);
                self.sync_fake_queue_count(lane, &mut events);
            }
        }
        events
    }

    /// Processes a single [`ClientFrame`] and returns all resulting [`HubFrame`]s.
    pub fn handle_frame(&mut self, frame: ClientFrame) -> Vec<HubFrame> {
        match frame {
            ClientFrame::Hello(hello) => {
                if hello.protocol < PROTOCOL_VERSION {
                    return vec![HubFrame::Refused(HandshakeRefusal {
                        reason: RefusalReason::UpgradeRequired {
                            min_protocol: PROTOCOL_VERSION,
                            min_version: Some("0.30.0".to_owned()),
                        },
                        message: "客户端协议过旧，请升级".to_owned(),
                    })];
                }
                if let Some(expect) = hello.expect_hub
                    && expect != self.hub_id
                {
                    return vec![HubFrame::Refused(HandshakeRefusal {
                        reason: RefusalReason::WrongHub {
                            hub_id: self.hub_id.clone(),
                        },
                        message: format!("主标识不匹配（本主 {}）", self.hub_id),
                    })];
                }
                let nonce_seq = self.alloc_id();
                let mut nonce = [0u8; 32];
                nonce[..8].copy_from_slice(&nonce_seq.to_le_bytes());
                nonce[8..16].copy_from_slice(&self.now_ms.to_le_bytes());
                let challenge = AuthChallenge {
                    hub_id: self.hub_id.clone(),
                    nonce: BASE64.encode(nonce),
                };
                self.pending_challenge = Some(challenge.clone());
                vec![HubFrame::Challenge(challenge)]
            }
            ClientFrame::Auth(proof) => {
                if self.revoked_devices.contains(&proof.device_id) {
                    return vec![HubFrame::Refused(HandshakeRefusal {
                        reason: RefusalReason::DeviceRevoked,
                        message: "设备已被吊销，请重新配对".to_owned(),
                    })];
                }
                let Some(challenge) = self.pending_challenge.take() else {
                    return vec![HubFrame::Refused(HandshakeRefusal {
                        reason: RefusalReason::AuthFailed,
                        message: "未收到有效握手挑战".to_owned(),
                    })];
                };
                let Some(pub_b64) = self.device_public_keys.get(&proof.device_id) else {
                    return vec![HubFrame::Refused(HandshakeRefusal {
                        reason: RefusalReason::AuthFailed,
                        message: "设备公钥未注册".to_owned(),
                    })];
                };
                if let Err(reason) = verify_ed25519_proof(
                    pub_b64,
                    &self.handshake_hash,
                    &challenge,
                    &proof.signature,
                ) {
                    return vec![HubFrame::Refused(HandshakeRefusal {
                        reason: RefusalReason::AuthFailed,
                        message: format!("签名校验失败：{reason}"),
                    })];
                }
                let role = self
                    .devices
                    .get(&proof.device_id)
                    .map_or(DeviceRole::Client, |d| d.role);
                vec![HubFrame::Welcome(Welcome {
                    hub: self.hub_info(),
                    device_id: proof.device_id,
                    role,
                })]
            }
            ClientFrame::Pair(req) => {
                if decode_verifying_key(&req.public_key).is_err() {
                    return vec![HubFrame::PairResult(PairResult::Rejected {
                        reason: "设备公钥格式非法（期望 32 字节 Ed25519 base64）".to_owned(),
                    })];
                }
                if let Some(role) = self.active_invites.remove(&req.invite_secret.0) {
                    let device_id = DeviceId(format!("dev_{}", short_sha256(&req.public_key)));
                    let created_at = self.tick();
                    self.device_public_keys
                        .insert(device_id.clone(), req.public_key);
                    self.devices.insert(
                        device_id.clone(),
                        DeviceView {
                            id: device_id.clone(),
                            name: req.name,
                            platform: req.platform,
                            role,
                            created_at,
                            last_seen: Some(created_at),
                            ip_masked: Some("127.0.0.1".to_owned()),
                            versions: Vec::new(),
                        },
                    );
                    vec![HubFrame::PairResult(PairResult::Paired {
                        device_id,
                        hub_id: self.hub_id.clone(),
                        role,
                    })]
                } else {
                    vec![HubFrame::PairResult(PairResult::Rejected {
                        reason: "配对码无效或已过期".to_owned(),
                    })]
                }
            }
            ClientFrame::Query { id, query } => vec![HubFrame::Reply {
                id,
                reply: Box::new(self.handle_query(query)),
            }],
            ClientFrame::Write {
                id,
                client_op_id,
                command,
            } => self.handle_write(id, client_op_id, command),
            ClientFrame::Subscribe { after } => {
                let after_seq = after.unwrap_or(0);
                let mut frames: Vec<HubFrame> = self
                    .durable_log
                    .iter()
                    .filter(|d| d.seq > after_seq)
                    .cloned()
                    .map(HubFrame::Durable)
                    .collect();
                frames.push(HubFrame::Beat(Beat {
                    seq: self.seq,
                    status: Some(self.hub_status()),
                }));
                frames
            }
            ClientFrame::Expand { .. } => Vec::new(),
        }
    }

    /// Simulates a seat transition (e.g. fallback to VPS or blocked) and emits durable `Seat` + `Waiting` frames.
    pub fn set_seat_state(
        &mut self,
        phase: SeatPhase,
        slot: AgentSlot,
        holder: Option<(&str, &str, bool)>,
        target: Option<SeatTarget>,
        blocked_on: Vec<SeatWait>,
        waiting_on_preferred: Vec<String>,
    ) -> Vec<HubFrame> {
        let mut out = Vec::new();
        self.seat.epoch += 1;
        self.seat.phase = phase;
        self.seat.slot = slot;
        self.seat.agent = match slot {
            AgentSlot::Primary => AgentSpec {
                agent: AgentId::from("agy"),
                model: None,
                thinking: None,
            },
            AgentSlot::Fallback => AgentSpec {
                agent: AgentId::from("claude-agent-acp"),
                model: None,
                thinking: None,
            },
        };
        if let Some((id, name, on_pref)) = holder {
            self.seat.holder = Some(DeviceId::from(id));
            self.seat.holder_name = Some(name.to_owned());
            self.seat.on_preferred = on_pref;
        } else {
            self.seat.holder = None;
            self.seat.holder_name = None;
            self.seat.on_preferred = false;
        }
        self.seat.target = target;
        self.seat.blocked_on = blocked_on;
        self.seat.waiting_on_preferred = waiting_on_preferred;
        self.seat.since = self.tick();

        out.push(self.emit_durable(Change::Upsert {
            data: Box::new(EntityView::Seat(self.seat.clone())),
        }));
        out.extend(self.sync_waiting_events());
        out
    }

    /// Simulates an external edit to an outbox draft (e.g. from Feishu or another device) so
    /// tests can exercise optimistic-lock `Conflict` handling cleanly.
    pub fn simulate_external_outbox_edit(
        &mut self,
        outbox_id: &OutboxId,
        new_text: &str,
    ) -> Vec<HubFrame> {
        let mut out = Vec::new();
        let Some(ob) = self.outbox.get_mut(outbox_id) else {
            return out;
        };
        ob.draft_version += 1;
        ob.text = new_text.to_owned();
        ob.content_hash = compute_outbox_hash(
            ob.identity,
            ob.channel,
            &ob.target.display,
            &ob.meta,
            &ob.text,
        );
        ob.preflight = None;
        ob.status = OutboxStatus::QueuedUnsent;
        ob.updated_at = self.now_ms + 1;
        let ob_clone = ob.clone();
        let appr_id = ob.approval_id.clone();

        out.push(self.emit_durable(Change::Upsert {
            data: Box::new(EntityView::Outbox(ob_clone.clone())),
        }));
        if let Some(aid) = appr_id
            && let Some(appr) = self.approvals.get_mut(&aid)
        {
            appr.draft_version = ob_clone.draft_version;
            appr.detail = ob_clone.text;
            let appr_clone = appr.clone();
            out.push(self.emit_durable(Change::Upsert {
                data: Box::new(EntityView::Approval(appr_clone)),
            }));
        }
        out
    }

    /// Marks `lane`'s turn as cut off by a hub restart (`ThreadStatus::Interrupted`), as a demo
    /// of the `继续本轮` path.
    pub fn simulate_interrupted_turn(&mut self, lane: &LaneId) -> Vec<HubFrame> {
        let Some(thread) = self.threads.get_mut(lane) else {
            return Vec::new();
        };
        thread.status = ThreadStatus::Interrupted;
        thread.current_run = None;
        let updated = thread.clone();
        vec![self.emit_durable(Change::Upsert {
            data: Box::new(EntityView::Thread(updated)),
        })]
    }

    /// Emits a sequence of streaming `Delta` frames and a final `Done` durable `Item` on `lane`.
    pub fn emit_simulated_stream(&mut self, lane: &LaneId, chunks: &[&str]) -> Vec<HubFrame> {
        let run_id = RunId(format!("run_{}", self.alloc_id()));
        let item_id = ItemId(format!("it_{}", self.alloc_id()));
        let ts = self.tick();
        let author = self
            .threads
            .get(lane)
            .and_then(|t| t.agent_override.clone())
            .unwrap_or_else(|| self.seat.agent.clone());

        let mut frames = Vec::new();
        let mut item = TimelineItem {
            id: item_id.clone(),
            lane: lane.clone(),
            run_id: Some(run_id.clone()),
            kind: ItemKind::Assistant,
            status: ItemStatus::Streaming,
            ts,
            ended_at: None,
            author: Some(author),
            text: Some(String::new()),
            truncated: false,
            tool: None,
            origin: None,
            input: None,
            attachments: Vec::new(),
            linked_lane: None,
            linked_status: None,
        };
        frames.push(self.emit_durable(Change::Upsert {
            data: Box::new(EntityView::Item(item.clone())),
        }));

        let mut full = String::new();
        for (idx, chunk) in chunks.iter().enumerate() {
            full.push_str(chunk);
            frames.push(HubFrame::Delta(Delta {
                run: run_id.clone(),
                item: item_id.clone(),
                chunk_seq: (idx + 1) as u32,
                text: (*chunk).to_owned(),
            }));
        }
        frames.push(HubFrame::Snapshot(Snapshot {
            run: run_id,
            item: item_id,
            text: full.clone(),
            tool: None,
            chunk_seq: chunks.len() as u32,
        }));

        item.text = Some(full);
        item.status = ItemStatus::Done;
        item.ended_at = Some(self.tick());
        self.items_by_lane
            .entry(lane.clone())
            .or_default()
            .push(item.clone());
        frames.push(self.emit_durable(Change::Upsert {
            data: Box::new(EntityView::Item(item)),
        }));
        frames
    }

    fn handle_query(&self, query: Query) -> Reply {
        match query {
            Query::Bootstrap => Reply::Ok {
                result: QueryResult::Bootstrap(Box::new(Bootstrap {
                    hub: self.hub_info(),
                    seq: self.seq,
                    threads: self.threads.values().cloned().collect(),
                    active_runs: self.runs.values().cloned().collect(),
                    projects: self
                        .projects
                        .values()
                        .filter(|p| !p.archived)
                        .cloned()
                        .collect(),
                    waiting: self.waiting.values().cloned().collect(),
                    approvals: self
                        .approvals
                        .values()
                        .filter(|a| a.status == ApprovalStatus::Pending)
                        .cloned()
                        .collect(),
                    outbox: self.outbox.values().cloned().collect(),
                    tasks: self.tasks.values().cloned().collect(),
                    reviews: self.reviews.values().cloned().collect(),
                    seat: self.seat.clone(),
                    devices: self.devices.values().cloned().collect(),
                    nodes: self.nodes.values().cloned().collect(),
                    roles: self.roles.clone(),
                    status: self.hub_status(),
                    queued_inputs: self
                        .queued_inputs
                        .values()
                        .flatten()
                        .filter(|i| i.status == InputStatus::Received)
                        .cloned()
                        .collect(),
                })),
            },
            Query::ThreadItems { lane, limit, .. } => {
                let mut items = self.items_by_lane.get(&lane).cloned().unwrap_or_default();
                if let Some(lim) = limit
                    && items.len() > lim as usize
                {
                    items = items.split_off(items.len() - lim as usize);
                }
                Reply::Ok {
                    result: QueryResult::ThreadItems(ItemsPage { items, more: false }),
                }
            }
            Query::ItemGet { item } => self
                .items_by_lane
                .values()
                .flatten()
                .find(|i| i.id == item)
                .cloned()
                .map_or_else(
                    || not_found("找不到该时间线条目"),
                    |found| Reply::Ok {
                        result: QueryResult::ItemGet(found),
                    },
                ),
            Query::ProjectStatus { project } => {
                self.status_pages.get(&project).cloned().map_or_else(
                    || not_found("该项目尚无巡检状态页"),
                    |page| Reply::Ok {
                        result: QueryResult::ProjectStatus(page),
                    },
                )
            }
            Query::OutboxGet { outbox } => self.outbox.get(&outbox).cloned().map_or_else(
                || not_found("找不到该发件箱草稿"),
                |ob| Reply::Ok {
                    result: QueryResult::OutboxGet(ob),
                },
            ),
            Query::Diff { lane } => {
                let diff = self
                    .diffs_by_lane
                    .get(&lane)
                    .cloned()
                    .unwrap_or(DiffPayload {
                        files: Vec::new(),
                        unified: None,
                        blob: None,
                    });
                Reply::Ok {
                    result: QueryResult::Diff(diff),
                }
            }
            Query::Progress { lane } => self.progress_by_lane.get(&lane).cloned().map_or_else(
                || not_found("该线程暂无进度记录"),
                |progress| Reply::Ok {
                    result: QueryResult::Progress(progress),
                },
            ),
            Query::BlobRead { blob, offset } => {
                let sha = blob.0.strip_prefix("blob:").unwrap_or(blob.0.as_str());
                let Some(bytes) = self.blobs.get(sha) else {
                    return not_found("找不到该附件对象");
                };
                let total = bytes.len() as u64;
                let start = (offset as usize).min(bytes.len());
                let end = (start + STREAM_CHUNK_BYTES).min(bytes.len());
                let slice = &bytes[start..end];
                Reply::Ok {
                    result: QueryResult::BlobRead(ut_protocol::api::BlobChunk {
                        blob,
                        offset,
                        total,
                        data: BASE64.encode(slice),
                        done: (end as u64) >= total,
                    }),
                }
            }
            Query::ThreadList {
                project, archived, ..
            } => {
                let threads = self
                    .threads
                    .values()
                    .filter(|t| {
                        project
                            .as_ref()
                            .is_none_or(|p| t.project_id.as_ref() == Some(p))
                            && (t.status == ThreadStatus::Archived) == archived
                    })
                    .cloned()
                    .collect();
                Reply::Ok {
                    result: QueryResult::ThreadList(ThreadsPage {
                        threads,
                        next: None,
                    }),
                }
            }
            Query::ThreadGet { lane } => self.threads.get(&lane).cloned().map_or_else(
                || not_found("找不到该线程"),
                |t| Reply::Ok {
                    result: QueryResult::ThreadGet(t),
                },
            ),
            Query::ApprovalList { status, lane, .. } => {
                let approvals = self
                    .approvals
                    .values()
                    .filter(|a| status.is_none_or(|s| a.status == s))
                    .filter(|a| lane.as_ref().is_none_or(|l| &a.origin_lane == l))
                    .cloned()
                    .collect();
                Reply::Ok {
                    result: QueryResult::ApprovalList(ApprovalsPage {
                        approvals,
                        next: None,
                    }),
                }
            }
            Query::ApprovalGet { approval } => self.approvals.get(&approval).cloned().map_or_else(
                || not_found("找不到该审批卡"),
                |a| Reply::Ok {
                    result: QueryResult::ApprovalGet(a),
                },
            ),
            Query::OutboxList {
                project, status, ..
            } => {
                let outbox = self
                    .outbox
                    .values()
                    .filter(|o| {
                        project
                            .as_ref()
                            .is_none_or(|p| o.project_id.as_ref() == Some(p))
                    })
                    .filter(|o| status.is_none_or(|s| o.status == s))
                    .cloned()
                    .collect();
                Reply::Ok {
                    result: QueryResult::OutboxList(OutboxPage { outbox, next: None }),
                }
            }
            Query::TaskList { status, .. } => {
                let tasks = self
                    .tasks
                    .values()
                    .filter(|t| status.is_none_or(|s| t.status == s))
                    .cloned()
                    .collect();
                Reply::Ok {
                    result: QueryResult::TaskList(TasksPage { tasks, next: None }),
                }
            }
            Query::TaskGet { task } => self.tasks.get(&task).cloned().map_or_else(
                || not_found("找不到该任务"),
                |t| Reply::Ok {
                    result: QueryResult::TaskGet(t),
                },
            ),
            Query::ReviewList { status, .. } => {
                let reviews = self
                    .reviews
                    .values()
                    .filter(|r| status.is_none_or(|s| r.status == s))
                    .cloned()
                    .collect();
                Reply::Ok {
                    result: QueryResult::ReviewList(ReviewsPage {
                        reviews,
                        next: None,
                    }),
                }
            }
            Query::ReviewGet { review } => self.reviews.get(&review).cloned().map_or_else(
                || not_found("找不到该复核记录"),
                |r| Reply::Ok {
                    result: QueryResult::ReviewGet(r),
                },
            ),
            Query::ProjectEvents { project, limit } => {
                if let Some(pid) = &project
                    && !self.projects.contains_key(pid)
                {
                    return not_found("找不到该项目");
                }
                let mut events: Vec<ProjectEventView> = self
                    .project_events
                    .iter()
                    .filter(|e| e.project_id == project)
                    .cloned()
                    .collect();
                // Same order as the hub: newest first.
                events.sort_by(|a, b| {
                    b.occurred_at
                        .cmp(&a.occurred_at)
                        .then_with(|| b.id.cmp(&a.id))
                });
                events.truncate(limit.map_or(100, |l| l as usize));
                let status_snapshots = project
                    .as_ref()
                    .and_then(|pid| self.project_status_snapshots.get(pid))
                    .cloned()
                    .unwrap_or_default();
                Reply::Ok {
                    result: QueryResult::ProjectEvents(ProjectEventsReply {
                        events,
                        status_snapshots,
                    }),
                }
            }
            Query::TodayBriefing => Reply::Ok {
                result: QueryResult::TodayBriefing(TodayBriefingReply {
                    briefing: self.briefing.clone(),
                }),
            },
            Query::KbOverview => Reply::Ok {
                result: QueryResult::KbOverview(crate::fake_hub_folio::demo_kb_overview(
                    self.kb_docs.len(),
                )),
            },
            Query::SkillsList { .. } => Reply::Ok {
                result: QueryResult::SkillsList(SkillsListReply {
                    skills: vec![
                        SkillEntry {
                            name: "roster-audit".to_owned(),
                            description: "核对排班表与考勤口径是否一致".to_owned(),
                            scope: "project".to_owned(),
                            path: "/workspace/harbor-roster/.claude/skills/roster-audit".to_owned(),
                            source: Some("project".to_owned()),
                        },
                        SkillEntry {
                            name: "release-notes".to_owned(),
                            description: "Drafts release notes from merged changes.".to_owned(),
                            scope: "global".to_owned(),
                            path: "/home/demo/.agents/skills/release-notes".to_owned(),
                            source: Some("agents".to_owned()),
                        },
                        SkillEntry {
                            name: "weekly-report".to_owned(),
                            description: "汇总本周进展写成周报草稿".to_owned(),
                            scope: "global".to_owned(),
                            path: "/home/demo/.claude/skills/weekly-report".to_owned(),
                            source: Some("claude".to_owned()),
                        },
                    ],
                    mcp_servers: vec![
                        McpServerSummary {
                            name: "untread".to_owned(),
                            transport: "bridge".to_owned(),
                            enabled: true,
                        },
                        McpServerSummary {
                            name: "docs-search".to_owned(),
                            transport: "http".to_owned(),
                            enabled: false,
                        },
                    ],
                }),
            },
            Query::KbSearch {
                query,
                domain,
                limit,
            } => Reply::Ok {
                result: QueryResult::KbSearch(crate::fake_hub_folio::search_kb_docs(
                    &self.kb_docs,
                    &query,
                    domain.as_deref(),
                    limit,
                )),
            },
            Query::ProjectList { archived } => Reply::Ok {
                result: QueryResult::ProjectList(ProjectsPage {
                    projects: self
                        .projects
                        .values()
                        .filter(|p| p.archived == archived)
                        .cloned()
                        .collect(),
                }),
            },
            Query::SourcesStatus => Reply::Ok {
                result: QueryResult::SourcesStatus(self.demo_sources_status()),
            },
            Query::HubDiagnostics => Reply::Ok {
                result: QueryResult::HubDiagnostics(HubDiagnosticsView {
                    hub_version: "0.30.0-demo".to_owned(),
                    protocol_version: PROTOCOL_VERSION,
                    schema_version: 11,
                    uptime_secs: 3_600,
                    active_tz: self.hub_settings.tz.clone(),
                    home_display: Some("~/.local/share/ut-rs/home (demo)".to_owned()),
                    db_size_bytes: 262_144,
                    kb_size_bytes: 524_288,
                    kb_engine: "native_ut_kb".to_owned(),
                    sources_enabled: 3,
                    sources_failing: 0,
                    relay_state: "off (demo)".to_owned(),
                    feishu_state: "connected (demo)".to_owned(),
                }),
            },
            Query::OwnerChart => Reply::Ok {
                result: QueryResult::OwnerChart(Box::new(self.demo_owner_chart(
                    "1992-08-15",
                    "10:30",
                    "male",
                ))),
            },
            Query::OwnerSelfPage { path } => {
                let normalized = path.trim().trim_start_matches('/');
                if !normalized.starts_with("self/")
                    || normalized.contains("..")
                    || !normalized.ends_with(".md")
                {
                    Reply::Error(ApiError {
                        code: ErrorCode::BadRequest,
                        message: "仅支持读取 self/ 目录下的 Markdown 页面".to_owned(),
                        latest: None,
                    })
                } else {
                    Reply::Ok {
                        result: QueryResult::OwnerSelfPage(SelfPageContentView {
                            path: normalized.to_owned(),
                            title: "2026-12 月度复盘（演示）".to_owned(),
                            content: "# 2026-12 月度复盘（演示）\n\n- 节奏：重点收口核心工作流与稳定性。\n- 观察：先验证真实运行链路，再推进新模块。\n".to_owned(),
                        }),
                    }
                }
            }
            Query::FiveRingsSummary => Reply::Ok {
                result: QueryResult::FiveRingsSummary(self.demo_five_rings()),
            },
            Query::BrowserMcpStatus => Reply::Ok {
                result: QueryResult::BrowserMcpStatus(BrowserMcpStatusView {
                    ready_count: 1,
                    opt_in_note: "节点浏览器 MCP 注入默认关闭；启动节点时可显式传入 --browser-mcp-cmd 开启。".to_owned(),
                    entries: vec![
                        BrowserMcpEntryView {
                            name: "ego-browser".to_owned(),
                            kind: "cli".to_owned(),
                            transport: "cli".to_owned(),
                            installed: true,
                            enabled: true,
                            status_label: "本机已安装（演示）".to_owned(),
                        },
                        BrowserMcpEntryView {
                            name: "playwright-mcp".to_owned(),
                            kind: "node_opt_in".to_owned(),
                            transport: "stdio".to_owned(),
                            installed: false,
                            enabled: false,
                            status_label: "未安装".to_owned(),
                        },
                    ],
                }),
            },
            Query::HubSettings => Reply::Ok {
                result: QueryResult::HubSettings(Box::new(self.hub_settings.clone())),
            },
            Query::BotOutboundRules => Reply::Ok {
                result: QueryResult::BotOutboundRules(
                    ut_protocol::api::views::BotOutboundRulesReply {
                        rules: self.bot_outbound_rules.clone(),
                    },
                ),
            },
            Query::ProjectViewContent { project, view_id } => {
                let Some(proj) = self.projects.get(&project) else {
                    return Reply::Error(*api_err(ErrorCode::NotFound, "找不到项目"));
                };
                let Some(v) = proj.views.iter().find(|v| {
                    v.id == view_id
                        && v.kind == ut_protocol::api::views::ProjectViewKind::HtmlFile
                }) else {
                    return Reply::Error(*api_err(ErrorCode::NotFound, "找不到项目静态视图"));
                };
                let html = format!(
                    "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title></head><body><h1>{}</h1><p>项目演示总览视图（{}）</p></body></html>",
                    v.title, v.title, v.target
                );
                Reply::Ok {
                    result: QueryResult::ProjectViewContent(
                        ut_protocol::api::views::ProjectViewContentView {
                            project_id: project,
                            view_id,
                            title: v.title.clone(),
                            resolved_path: v
                                .resolved_path
                                .clone()
                                .unwrap_or_else(|| v.target.clone()),
                            sha256: format!("demo-sha-{}", html.len()),
                            mtime_ms: Some(self.now_ms),
                            html,
                        },
                    ),
                }
            }
            Query::ProjectViewHealth { project, view_id } => {
                let Some(proj) = self.projects.get(&project) else {
                    return Reply::Error(*api_err(ErrorCode::NotFound, "找不到项目"));
                };
                let Some(v) = proj.views.iter().find(|v| {
                    v.id == view_id
                        && v.kind == ut_protocol::api::views::ProjectViewKind::LoopbackApp
                }) else {
                    return Reply::Error(*api_err(ErrorCode::NotFound, "找不到项目本地回环视图"));
                };
                Reply::Ok {
                    result: QueryResult::ProjectViewHealth(
                        ut_protocol::api::views::ProjectViewHealthView {
                            project_id: project,
                            view_id,
                            url: v.target.clone(),
                            online: true,
                            status_code: Some(200),
                            detail: Some("本地服务在线（HTTP 200 · 演示）".to_owned()),
                            checked_at: self.now_ms,
                        },
                    ),
                }
            }
            Query::SoulStatus => {
                let active_learned_count = self
                    .learned_items
                    .iter()
                    .filter(|i| i.status == ut_protocol::api::views::LearnedStatusView::Active)
                    .count() as u32;
                let rest_nourish_titles = if self.water_level.mode
                    == ut_protocol::api::views::WaterLevelMode::Rest
                {
                    self.life_workbench
                        .self_items
                        .iter()
                        .filter(|i| {
                            i.status == ut_protocol::api::views::SelfItemStatusView::Confirmed
                                && i.polarity
                                    == ut_protocol::api::views::SelfItemPolarityView::Nourish
                        })
                        .take(2)
                        .map(|i| i.title.clone())
                        .collect()
                } else {
                    Vec::new()
                };
                Reply::Ok {
                    result: QueryResult::SoulStatus(Box::new(
                        ut_protocol::api::views::SoulStatusView {
                            water_level: self.water_level.clone(),
                            latest_dream: self.dream_runs.first().cloned(),
                            active_learned_count,
                            buffered_morning_count: 1,
                            proactive_sent_today: 2,
                            daily_cap: 6,
                            rest_nourish_titles,
                        },
                    )),
                }
            }
            Query::RuleCandidates => Reply::Ok {
                result: QueryResult::RuleCandidates(RuleCandidatesReply {
                    items: self.rule_candidates.clone(),
                }),
            },
            Query::LearnedList {
                domain,
                include_vetoed,
            } => {
                let items = self
                    .learned_items
                    .iter()
                    .filter(|i| {
                        include_vetoed
                            || i.status == ut_protocol::api::views::LearnedStatusView::Active
                    })
                    .filter(|i| domain.is_none_or(|d| i.domain == d))
                    .cloned()
                    .collect();
                Reply::Ok {
                    result: QueryResult::LearnedList(items),
                }
            }
            Query::DreamHistory { limit } => {
                let cap = limit.unwrap_or(20).clamp(1, 100) as usize;
                Reply::Ok {
                    result: QueryResult::DreamHistory(
                        self.dream_runs.iter().take(cap).cloned().collect(),
                    ),
                }
            }
            Query::LifeWorkbench { limit } => {
                let cap = limit.unwrap_or(30).clamp(5, 100) as usize;
                let mut wb = self.life_workbench.clone();
                wb.readings.truncate(cap);
                wb.crosschecks.truncate(cap);
                wb.outlooks.truncate(cap);
                wb.personal_reviews.truncate(cap);
                wb.self_items.truncate(cap);
                wb.life_notes.truncate(cap);
                wb.body_entries.truncate(cap);
                wb.timeline.truncate(cap);
                Reply::Ok {
                    result: QueryResult::LifeWorkbench(Box::new(wb)),
                }
            }
            Query::WeeklyWorkCheckup => Reply::Ok {
                result: QueryResult::WeeklyWorkCheckup(self.life_workbench.weekly_checkup.clone()),
            },
            Query::LaneInputs { lane } => Reply::Ok {
                result: QueryResult::LaneInputs(ut_protocol::api::LaneInputsReply {
                    inputs: self
                        .queued_inputs
                        .get(&lane)
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|i| i.status == InputStatus::Received)
                        .collect(),
                }),
            },
            Query::LaneRuns { lane, limit } => {
                let cap = limit.unwrap_or(50).clamp(1, 200) as usize;
                let mut runs: Vec<RunView> = self
                    .runs
                    .values()
                    .filter(|r| r.lane == lane)
                    .cloned()
                    .collect();
                runs.sort_by(|a, b| b.started_at.cmp(&a.started_at).then_with(|| b.id.cmp(&a.id)));
                runs.truncate(cap);
                Reply::Ok {
                    result: QueryResult::LaneRuns(ut_protocol::api::LaneRunsReply { runs }),
                }
            }
            Query::NodeExternalSessions {
                node,
                agent,
                cwd,
                limit,
            } => {
                let cap = limit.unwrap_or(30).clamp(1, 100) as usize;
                let mut sessions = vec![
                    ut_protocol::api::views::ExternalSessionSummary {
                        agent: AgentId::from("claude"),
                        session_ref: "ext-claude-demo-01".to_owned(),
                        cwd: Some("/workspace/harbor-roster".to_owned()),
                        title: Some("排查夜班排班边界条件并补充单测".to_owned()),
                        updated_at: Some(self.now_ms - 180_000),
                        source: "claude_jsonl".to_owned(),
                        node: Some(DeviceId::from("node_mac_studio")),
                    },
                    ut_protocol::api::views::ExternalSessionSummary {
                        agent: AgentId::from("codex"),
                        session_ref: "ext-codex-demo-02".to_owned(),
                        cwd: Some("/workspace/ops-handbook".to_owned()),
                        title: Some("整理 Q4 发布回滚演练清单".to_owned()),
                        updated_at: Some(self.now_ms - 900_000),
                        source: "codex_jsonl".to_owned(),
                        node: Some(DeviceId::from("node_mac_studio")),
                    },
                ];
                if let Some(ref n) = node {
                    sessions.retain(|s| s.node.as_ref() == Some(n));
                }
                if let Some(ref a) = agent {
                    sessions.retain(|s| s.agent.0.eq_ignore_ascii_case(&a.0));
                }
                if let Some(ref c) = cwd {
                    let norm = c.trim().trim_end_matches('/');
                    if !norm.is_empty() {
                        sessions.retain(|s| {
                            s.cwd
                                .as_deref()
                                .is_some_and(|p| p == norm || p.starts_with(&format!("{norm}/")))
                        });
                    }
                }
                sessions.truncate(cap);
                Reply::Ok {
                    result: QueryResult::NodeExternalSessions(
                        ut_protocol::api::ExternalSessionsReply { sessions },
                    ),
                }
            }
        }
    }

    fn demo_owner_chart(&self, date: &str, time: &str, gender: &str) -> OwnerChartView {
        let gender_cn = if gender == "female" { "女" } else { "男" };
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="760" height="220" viewBox="0 0 760 220"><rect x="0" y="0" width="760" height="220" rx="12" fill="#FAF9F7" stroke="#E5E2DC"/><text x="28" y="42" font-size="16" font-weight="600" fill="#1F1E1C">四柱八字 · 演示虚构盘</text><text x="28" y="72" font-size="13" fill="#6F6D68">壬申 · 戊申 · 己巳 · 己巳</text></svg>"##.to_owned();
        let palace_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="760" height="220" viewBox="0 0 760 220"><rect x="0" y="0" width="760" height="220" rx="12" fill="#FAF9F7" stroke="#E5E2DC"/><text x="28" y="42" font-size="16" font-weight="600" fill="#1F1E1C">十二宫盘 · 演示虚构盘</text></svg>"##.to_owned();
        OwnerChartView {
            configured: true,
            profile_summary: Some(format!("公历 {date} {time} · {gender_cn}（演示虚构）")),
            birth_date: Some(date.to_owned()),
            birth_time: Some(time.to_owned()),
            gender: Some(gender.to_owned()),
            timezone: Some("Asia/Shanghai".to_owned()),
            place: Some("示例城".to_owned()),
            bazi: Some(BaziChartView {
                solar_text: format!("{date} {time}"),
                lunar_text: "壬申年七月十七 巳时".to_owned(),
                zodiac: "猴".to_owned(),
                solar_term: "立秋".to_owned(),
                day_master: "己".to_owned(),
                day_master_element: "土".to_owned(),
                life_palace: "乙巳".to_owned(),
                body_palace: "辛亥".to_owned(),
                fetal_origin: "己亥".to_owned(),
                pillars: vec![
                    ChartPillarView {
                        label: "年柱".into(),
                        stem: "壬".into(),
                        branch: "申".into(),
                        gan_zhi: "壬申".into(),
                        nayin: "剑锋金".into(),
                        ten_god: "正财".into(),
                        hidden_stems: vec!["庚".into(), "壬".into(), "戊".into()],
                        stem_element: "水".into(),
                        branch_element: "金".into(),
                    },
                    ChartPillarView {
                        label: "月柱".into(),
                        stem: "戊".into(),
                        branch: "申".into(),
                        gan_zhi: "戊申".into(),
                        nayin: "大驿土".into(),
                        ten_god: "劫财".into(),
                        hidden_stems: vec!["庚".into(), "壬".into(), "戊".into()],
                        stem_element: "土".into(),
                        branch_element: "金".into(),
                    },
                    ChartPillarView {
                        label: "日柱".into(),
                        stem: "己".into(),
                        branch: "巳".into(),
                        gan_zhi: "己巳".into(),
                        nayin: "大林木".into(),
                        ten_god: "日主".into(),
                        hidden_stems: vec!["丙".into(), "庚".into(), "戊".into()],
                        stem_element: "土".into(),
                        branch_element: "火".into(),
                    },
                    ChartPillarView {
                        label: "时柱".into(),
                        stem: "己".into(),
                        branch: "巳".into(),
                        gan_zhi: "己巳".into(),
                        nayin: "大林木".into(),
                        ten_god: "比肩".into(),
                        hidden_stems: vec!["丙".into(), "庚".into(), "戊".into()],
                        stem_element: "土".into(),
                        branch_element: "火".into(),
                    },
                ],
                elements: vec![
                    ElementCountView { element: "木".into(), count: 0, percent: 0 },
                    ElementCountView { element: "火".into(), count: 2, percent: 25 },
                    ElementCountView { element: "土".into(), count: 3, percent: 38 },
                    ElementCountView { element: "金".into(), count: 2, percent: 25 },
                    ElementCountView { element: "水".into(), count: 1, percent: 13 },
                ],
                decades: vec![
                    DecadeLuckView { start_age: 3, end_age: 12, start_year: 1995, gan_zhi: "己酉".into(), ten_god: "比肩".into() },
                    DecadeLuckView { start_age: 13, end_age: 22, start_year: 2005, gan_zhi: "庚戌".into(), ten_god: "伤官".into() },
                    DecadeLuckView { start_age: 23, end_age: 32, start_year: 2015, gan_zhi: "辛亥".into(), ten_god: "食神".into() },
                    DecadeLuckView { start_age: 33, end_age: 42, start_year: 2025, gan_zhi: "壬子".into(), ten_god: "正财".into() },
                ],
                palaces: vec![
                    PalaceSummaryView { name: "命宫".into(), gan_zhi: "乙巳".into(), branch: "巳".into(), is_life_palace: true, is_body_palace: false, note: Some("立命之宫".into()) },
                    PalaceSummaryView { name: "兄弟".into(), gan_zhi: "甲辰".into(), branch: "辰".into(), is_life_palace: false, is_body_palace: false, note: None },
                    PalaceSummaryView { name: "夫妻".into(), gan_zhi: "癸卯".into(), branch: "卯".into(), is_life_palace: false, is_body_palace: false, note: None },
                    PalaceSummaryView { name: "子女".into(), gan_zhi: "壬寅".into(), branch: "寅".into(), is_life_palace: false, is_body_palace: false, note: None },
                    PalaceSummaryView { name: "财帛".into(), gan_zhi: "癸丑".into(), branch: "丑".into(), is_life_palace: false, is_body_palace: false, note: None },
                    PalaceSummaryView { name: "疾厄".into(), gan_zhi: "壬子".into(), branch: "子".into(), is_life_palace: false, is_body_palace: false, note: None },
                    PalaceSummaryView { name: "迁移".into(), gan_zhi: "辛亥".into(), branch: "亥".into(), is_life_palace: false, is_body_palace: true, note: Some("身宫所在".into()) },
                    PalaceSummaryView { name: "交友".into(), gan_zhi: "庚戌".into(), branch: "戌".into(), is_life_palace: false, is_body_palace: false, note: None },
                    PalaceSummaryView { name: "官禄".into(), gan_zhi: "己酉".into(), branch: "酉".into(), is_life_palace: false, is_body_palace: false, note: None },
                    PalaceSummaryView { name: "田宅".into(), gan_zhi: "戊申".into(), branch: "申".into(), is_life_palace: false, is_body_palace: false, note: None },
                    PalaceSummaryView { name: "福德".into(), gan_zhi: "丁未".into(), branch: "未".into(), is_life_palace: false, is_body_palace: false, note: None },
                    PalaceSummaryView { name: "父母".into(), gan_zhi: "丙午".into(), branch: "午".into(), is_life_palace: false, is_body_palace: false, note: None },
                ],
                svg_markup: svg,
                palace_svg_markup: palace_svg,
            }),
            self_pages: vec![SelfPageSummaryView {
                path: "self/reviews/2026-12.md".to_owned(),
                category: "review".to_owned(),
                title: "2026-12 月度复盘（演示）".to_owned(),
                summary: Some("演示复盘摘要：先收口稳定性，再推进 S3 能力。".to_owned()),
                size_bytes: 180,
            }],
            notice: None,
        }
    }

    fn demo_five_rings(&self) -> FiveRingsView {
        let projects = self.projects.values().filter(|p| !p.archived).count() as u64;
        let waiting = self
            .approvals
            .values()
            .filter(|a| a.status == ApprovalStatus::Pending)
            .count() as u64;
        FiveRingsView {
            generated_at: self.now_ms,
            rings: vec![
                FiveRingSlotView {
                    id: "do".into(),
                    name: "办".into(),
                    summary: format!("{projects} 个活跃项目 · {waiting} 项待定夺"),
                    metric_label: "待定夺".into(),
                    metric_value: waiting,
                    highlights: vec![RingHighlightView {
                        title: format!("当前 {waiting} 项待定夺"),
                        detail: Some("点击进入跨项目看板".into()),
                        target: Some("board".into()),
                    }],
                },
                FiveRingSlotView {
                    id: "read".into(),
                    name: "读".into(),
                    summary: "本地知识库与多源同步已接入".into(),
                    metric_label: "知识库".into(),
                    metric_value: 42,
                    highlights: vec![RingHighlightView {
                        title: "浏览本地知识库".into(),
                        detail: Some("支持全文检索与来源筛选".into()),
                        target: Some("knowledge".into()),
                    }],
                },
                FiveRingSlotView {
                    id: "cross".into(),
                    name: "参".into(),
                    summary: "多源脉络与个人命盘互参就绪".into(),
                    metric_label: "7 日脉络".into(),
                    metric_value: 14,
                    highlights: vec![RingHighlightView {
                        title: "查看四柱与十二宫盘".into(),
                        detail: Some("仅本人客户端可见".into()),
                        target: Some("chart".into()),
                    }],
                },
                FiveRingSlotView {
                    id: "aware".into(),
                    name: "觉".into(),
                    summary: "1 篇复盘档案已归档".into(),
                    metric_label: "复盘档案".into(),
                    metric_value: 1,
                    highlights: vec![RingHighlightView {
                        title: "2026-12 月度复盘（演示）".into(),
                        detail: Some("self/reviews/2026-12.md".into()),
                        target: Some("self:self/reviews/2026-12.md".into()),
                    }],
                },
                FiveRingSlotView {
                    id: "change".into(),
                    name: "改".into(),
                    summary: "规则与定时节律正常运行".into(),
                    metric_label: "演化记录".into(),
                    metric_value: 3,
                    highlights: vec![RingHighlightView {
                        title: "查看数据源与系统设置".into(),
                        detail: Some("调整默认模型、快捷键与外部同步".into()),
                        target: Some("settings".into()),
                    }],
                },
            ],
        }
    }

    fn demo_sources_status(&self) -> SourcesStatusReply {
        SourcesStatusReply {
            configured: true,
            config_error: None,
            sources: vec![
                ExternalSourceStatusView {
                    id: "mail:demo_work".to_owned(),
                    kind: "mail".to_owned(),
                    label: "邮件 · 工作邮箱".to_owned(),
                    interval_secs: Some(300),
                    enabled: true,
                    ok: true,
                    last_run_at: Some(self.now_ms - 120_000),
                    last_ok_at: Some(self.now_ms - 120_000),
                    fetched: 12,
                    added: 1,
                    updated: 0,
                    unchanged: 11,
                    skipped: 0,
                    project_events: 1,
                    total_written: 48,
                    error: None,
                },
                ExternalSourceStatusView {
                    id: "git".to_owned(),
                    kind: "git".to_owned(),
                    label: "Git 仓库与提交".to_owned(),
                    interval_secs: Some(300),
                    enabled: true,
                    ok: true,
                    last_run_at: Some(self.now_ms - 180_000),
                    last_ok_at: Some(self.now_ms - 180_000),
                    fetched: 24,
                    added: 0,
                    updated: 0,
                    unchanged: 24,
                    skipped: 0,
                    project_events: 0,
                    total_written: 120,
                    error: None,
                },
            ],
        }
    }

    fn handle_write(
        &mut self,
        req_id: u64,
        client_op_id: ClientOpId,
        command: Command,
    ) -> Vec<HubFrame> {
        let cmd_hash = short_sha256(&serde_json::to_string(&command).unwrap_or_default());
        if let Some(prev) = self.client_ops.get(&client_op_id) {
            if prev.command_hash != cmd_hash {
                return vec![HubFrame::Reply {
                    id: req_id,
                    reply: Box::new(Reply::Error(ApiError {
                        code: ErrorCode::ClientOpReused,
                        message: "同一 client_op_id 不可用于不同写操作".to_owned(),
                        latest: None,
                    })),
                }];
            }
            return vec![HubFrame::Reply {
                id: req_id,
                reply: Box::new(Reply::Written(prev.ack.clone())),
            }];
        }

        let mut events = Vec::new();
        let outcome = self.execute_command(command, &mut events);
        match outcome {
            Ok((result, stored_override)) => {
                let ack = WriteAck {
                    seq: self.seq,
                    result,
                };
                let recorded = WriteAck {
                    seq: ack.seq,
                    result: stored_override.unwrap_or_else(|| ack.result.clone()),
                };
                self.client_ops.insert(
                    client_op_id,
                    RecordedOp {
                        command_hash: cmd_hash,
                        ack: recorded,
                    },
                );
                let mut frames = vec![HubFrame::Reply {
                    id: req_id,
                    reply: Box::new(Reply::Written(ack)),
                }];
                frames.extend(events);
                frames
            }
            Err(err) => vec![HubFrame::Reply {
                id: req_id,
                reply: Box::new(Reply::Error(*err)),
            }],
        }
    }

    fn execute_command(
        &mut self,
        command: Command,
        events: &mut Vec<HubFrame>,
    ) -> Result<(WriteResult, Option<WriteResult>), Box<ApiError>> {
        match command {
            Command::ThreadCreate {
                project,
                title,
                role,
                agent,
                workdir,
                branch,
                worktree,
            } => {
                let lane = LaneId(format!("th_{}", self.alloc_id()));
                let ts = self.tick();
                let resolved_dir = workdir.or_else(|| {
                    project
                        .as_ref()
                        .and_then(|pid| self.projects.get(pid))
                        .and_then(|p| p.dirs.first())
                        .map(|d| d.path.clone())
                });
                let thread = ThreadView {
                    relation: None,
                    parent_lane: None,
                    parent_run: None,
                    children_summary: None,
                    last_run_status: None,
                    delegate_status: None,
                    delegate_agent: None,
                    id: lane.clone(),
                    kind: ThreadKind::General,
                    domain: if project.is_some() {
                        Domain::Work
                    } else {
                        Domain::Personal
                    },
                    title: Some(title.unwrap_or_else(|| "新线程".to_owned())),
                    project_id: project,
                    role: role.unwrap_or(RoleName::Main),
                    agent_override: agent,
                    status: ThreadStatus::Idle,
                    pinned: false,
                    created_at: ts,
                    last_item_at: Some(ts),
                    task_id: None,
                    workdir: resolved_dir.map(|path| {
                        // A requested branch is honoured as the hub does; otherwise the fake's demo default.
                        let branch = branch
                            .as_deref()
                            .map(str::trim)
                            .filter(|b| !b.is_empty())
                            .map(str::to_owned);
                        let requested = branch.is_some() || worktree;
                        WorkdirView {
                            node: self.seat.holder.clone(),
                            path,
                            worktree: if requested { worktree } else { true },
                            branch: branch.or_else(|| (!requested).then(|| "main".to_owned())),
                        }
                    }),
                    current_run: None,
                    queued_inputs: 0,
                    context_used: None,
                    context_size: None,
                    available_commands: vec![],
                    queue_paused: false,
                    session_ref: None,
                    session_node: None,
                    session_agent: None,
                    resolved_cwd: None,
                };
                self.threads.insert(lane.clone(), thread.clone());
                self.items_by_lane.entry(lane.clone()).or_default();
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Thread(thread)),
                }));
                Ok((WriteResult::ThreadCreated { lane }, None))
            }
            Command::ThreadSend {
                lane,
                text,
                attachments,
                mode,
            } => {
                let Some(thread) = self.threads.get(&lane).cloned() else {
                    return Err(api_err(ErrorCode::NotFound, "找不到目标线程"));
                };
                if self.seat.phase == SeatPhase::Blocked
                    && policy::is_seat_lane(thread.kind, thread.role)
                {
                    return Err(api_err(
                        ErrorCode::Unavailable,
                        "席位受阻（主对话当前只读），待恢复后再发送",
                    ));
                }
                let send_mode = mode.unwrap_or(SendMode::Auto);
                let ts = self.tick();
                let input_id = InputId(format!("in_{}", self.alloc_id()));
                let should_stay_queued = send_mode == SendMode::Queue
                    && (thread.status == ThreadStatus::Running
                        || thread.current_run.is_some()
                        || thread.queue_paused
                        || self
                            .queued_inputs
                            .get(&lane)
                            .is_some_and(|q| q.iter().any(|i| i.status == InputStatus::Received)));
                if should_stay_queued {
                    let preview: String = text.chars().take(120).collect();
                    let view = InputView {
                        id: input_id.clone(),
                        lane: lane.clone(),
                        origin: Origin {
                            kind: OriginKind::Owner,
                            label: "desktop".to_owned(),
                        },
                        status: InputStatus::Received,
                        ts,
                        preview,
                        interject_applied: None,
                        run_id: None,
                        text: Some(text),
                        mode: Some(SendMode::Queue),
                        attachments,
                    };
                    let q = self.queued_inputs.entry(lane.clone()).or_default();
                    q.push(view.clone());
                    let qlen = q
                        .iter()
                        .filter(|i| i.status == InputStatus::Received)
                        .count() as u32;
                    events.push(self.emit_durable(Change::Upsert {
                        data: Box::new(EntityView::Input(view)),
                    }));
                    if let Some(t) = self.threads.get_mut(&lane) {
                        t.queued_inputs = qlen;
                        let tc = t.clone();
                        events.push(self.emit_durable(Change::Upsert {
                            data: Box::new(EntityView::Thread(tc)),
                        }));
                    }
                    return Ok((
                        WriteResult::InputQueued {
                            input: input_id,
                            interjected: false,
                        },
                        None,
                    ));
                }
                let interjected = thread.status == ThreadStatus::Running
                    && send_mode != SendMode::StopAndRun;
                self.execute_fake_turn(&lane, input_id.clone(), text, attachments, events);
                Ok((
                    WriteResult::InputQueued {
                        input: input_id,
                        interjected,
                    },
                    None,
                ))
            }
            Command::ThreadUpdate {
                lane,
                title,
                pinned,
                archived,
            } => {
                let Some(thread) = self.threads.get_mut(&lane) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到目标线程"));
                };
                if archived == Some(true) {
                    match thread.kind {
                        ThreadKind::Main => {
                            return Err(api_err(ErrorCode::Forbidden, "主对话不能归档"));
                        }
                        ThreadKind::Feishu => {
                            return Err(api_err(ErrorCode::Forbidden, "飞书镜像线程不能归档"));
                        }
                        _ => {}
                    }
                    if thread.current_run.is_some() || thread.status == ThreadStatus::Running {
                        return Err(api_err(ErrorCode::Conflict, "这一轮还在跑，结束后再归档"));
                    }
                }
                if let Some(t) = title {
                    thread.title = Some(t);
                }
                if let Some(p) = pinned {
                    thread.pinned = p;
                }
                match archived {
                    Some(true) => {
                        thread.status = ThreadStatus::Archived;
                    }
                    Some(false) if thread.status == ThreadStatus::Archived => {
                        thread.status = ThreadStatus::Idle;
                    }
                    _ => {}
                }
                let updated = thread.clone();
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Thread(updated)),
                }));
                Ok((WriteResult::Done, None))
            }
            Command::ThreadCompact { lane, .. } => {
                let Some(thread) = self.threads.get_mut(&lane) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到目标线程"));
                };
                if thread.current_run.is_some() {
                    return Err(api_err(ErrorCode::Conflict, "这一轮还在跑，结束后再压缩"));
                }
                // The fake has a session for every idle thread: compaction leaves a tenth of the context.
                thread.context_used = Some(thread.context_used.map_or(1_000, |u| u / 10));
                let updated = thread.clone();
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Thread(updated)),
                }));
                Ok((WriteResult::Done, None))
            }
            Command::ThreadHandoff { lane, title } => {
                let Some(src) = self.threads.get(&lane).cloned() else {
                    return Err(api_err(ErrorCode::NotFound, "找不到目标线程"));
                };
                let new_lane = LaneId(format!("th_{}", self.alloc_id()));
                let ts = self.tick();
                let base = src.title.clone().unwrap_or_else(|| "线程".to_owned());
                let thread = ThreadView {
                    relation: None,
                    parent_lane: None,
                    parent_run: None,
                    children_summary: None,
                    last_run_status: None,
                    delegate_status: None,
                    delegate_agent: None,
                    id: new_lane.clone(),
                    kind: ThreadKind::General,
                    title: Some(
                        title
                            .filter(|t| !t.trim().is_empty())
                            .unwrap_or_else(|| format!("{base} · 交接")),
                    ),
                    status: ThreadStatus::Idle,
                    pinned: false,
                    created_at: ts,
                    last_item_at: Some(ts),
                    task_id: None,
                    current_run: None,
                    queued_inputs: 0,
                    context_used: None,
                    context_size: src.context_size,
                    available_commands: Vec::new(),
                    queue_paused: false,
                    session_ref: None,
                    session_node: None,
                    session_agent: None,
                    resolved_cwd: None,
                    ..src
                };
                let item = TimelineItem {
                    id: ItemId(format!("it_{}", self.alloc_id())),
                    lane: new_lane.clone(),
                    run_id: None,
                    kind: ItemKind::Assistant,
                    status: ItemStatus::Done,
                    ts,
                    ended_at: Some(ts),
                    author: None,
                    text: Some(format!("交接自「{base}」")),
                    truncated: false,
                    tool: None,
                    origin: None,
                    input: None,
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                };
                self.threads.insert(new_lane.clone(), thread.clone());
                self.items_by_lane
                    .entry(new_lane.clone())
                    .or_default()
                    .push(item.clone());
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Thread(thread)),
                }));
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Item(item)),
                }));
                Ok((WriteResult::ThreadCreated { lane: new_lane }, None))
            }
            Command::ThreadSetAgent { lane, agent } => {
                let Some(thread) = self.threads.get_mut(&lane) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到目标线程"));
                };
                thread.agent_override = agent;
                let updated = thread.clone();
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Thread(updated)),
                }));
                Ok((WriteResult::Done, None))
            }
            Command::RunStop { lane } => {
                let has_queued = self
                    .queued_inputs
                    .get(&lane)
                    .is_some_and(|q| q.iter().any(|i| i.status == InputStatus::Received));
                let Some(thread) = self.threads.get_mut(&lane) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到目标线程"));
                };
                thread.status = ThreadStatus::Idle;
                thread.current_run = None;
                if has_queued {
                    thread.queue_paused = true;
                }
                let updated = thread.clone();
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Thread(updated)),
                }));
                Ok((WriteResult::Done, None))
            }
            Command::RunResume { lane } => {
                let Some(thread) = self.threads.get_mut(&lane) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到目标线程"));
                };
                thread.status = ThreadStatus::Running;
                let updated = thread.clone();
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Thread(updated)),
                }));
                Ok((WriteResult::Done, None))
            }
            Command::InputWithdraw { input } => {
                let mut found_lane = None;
                let mut updated_input = None;
                for (lane, q) in &mut self.queued_inputs {
                    if let Some(it) = q
                        .iter_mut()
                        .find(|i| i.id == input && i.status == InputStatus::Received)
                    {
                        it.status = InputStatus::Withdrawn;
                        updated_input = Some(it.clone());
                        found_lane = Some(lane.clone());
                        break;
                    }
                }
                if let (Some(lane), Some(inp)) = (found_lane, updated_input) {
                    events.push(self.emit_durable(Change::Upsert {
                        data: Box::new(EntityView::Input(inp)),
                    }));
                    self.sync_fake_queue_count(&lane, events);
                } else {
                    self.seq += 1;
                }
                Ok((WriteResult::Done, None))
            }
            Command::InputEdit { input, text } => {
                let mut found = None;
                for (lane, q) in &mut self.queued_inputs {
                    if let Some(it) = q
                        .iter_mut()
                        .find(|i| i.id == input && i.status == InputStatus::Received)
                    {
                        it.text = Some(text.clone());
                        it.preview = text.chars().take(120).collect();
                        found = Some((lane.clone(), it.clone()));
                        break;
                    }
                }
                let Some((_, inp)) = found else {
                    return Err(api_err(ErrorCode::Conflict, "该条输入已被取出"));
                };
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Input(inp)),
                }));
                Ok((WriteResult::Done, None))
            }
            Command::InputReorder { lane, input, delta } => {
                let Some(q) = self.queued_inputs.get_mut(&lane) else {
                    return Err(api_err(ErrorCode::Conflict, "队列为空"));
                };
                let mut received: Vec<InputView> = q
                    .iter()
                    .filter(|i| i.status == InputStatus::Received)
                    .cloned()
                    .collect();
                let Some(pos) = received.iter().position(|i| i.id == input) else {
                    return Err(api_err(ErrorCode::Conflict, "找不到对应排队输入"));
                };
                let next_pos = (pos as isize + delta as isize)
                    .clamp(0, received.len().saturating_sub(1) as isize)
                    as usize;
                let moved = received.remove(pos);
                received.insert(next_pos, moved);
                *q = received.clone();
                for inp in received {
                    events.push(self.emit_durable(Change::Upsert {
                        data: Box::new(EntityView::Input(inp)),
                    }));
                }
                self.sync_fake_queue_count(&lane, events);
                Ok((WriteResult::Done, None))
            }
            Command::InputPromote { input, mode } => {
                let mut extracted = None;
                for (lane, q) in &mut self.queued_inputs {
                    if let Some(pos) = q
                        .iter()
                        .position(|i| i.id == input && i.status == InputStatus::Received)
                    {
                        let mut inp = q.remove(pos);
                        inp.status = InputStatus::Done;
                        extracted = Some((lane.clone(), inp));
                        break;
                    }
                }
                let Some((lane, inp)) = extracted else {
                    return Err(api_err(ErrorCode::Conflict, "找不到对应排队输入"));
                };
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Input(inp.clone())),
                }));
                if mode == SendMode::StopAndRun
                    && let Some(t) = self.threads.get_mut(&lane)
                {
                    t.queue_paused = false;
                }
                let full_text = inp.text.unwrap_or(inp.preview);
                self.execute_fake_turn(&lane, inp.id, full_text, inp.attachments, events);
                self.sync_fake_queue_count(&lane, events);
                Ok((WriteResult::Done, None))
            }
            Command::LaneQueueSetPaused { lane, paused } => {
                let Some(thread) = self.threads.get_mut(&lane) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到目标线程"));
                };
                thread.queue_paused = paused;
                let running = thread.status == ThreadStatus::Running || thread.current_run.is_some();
                let tc = thread.clone();
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Thread(tc)),
                }));
                if !paused && !running {
                    let next = self.queued_inputs.get_mut(&lane).and_then(|q| {
                        q.iter()
                            .position(|i| i.status == InputStatus::Received)
                            .map(|pos| {
                                let mut it = q.remove(pos);
                                it.status = InputStatus::Done;
                                it
                            })
                    });
                    if let Some(inp) = next {
                        events.push(self.emit_durable(Change::Upsert {
                            data: Box::new(EntityView::Input(inp.clone())),
                        }));
                        let text = inp.text.unwrap_or(inp.preview);
                        self.execute_fake_turn(&lane, inp.id, text, inp.attachments, events);
                        self.sync_fake_queue_count(&lane, events);
                    }
                }
                Ok((WriteResult::Done, None))
            }
            Command::ThreadRewind {
                lane,
                run,
                restore_files,
            } => {
                let Some(target_run) = self.runs.get(&run).cloned() else {
                    return Err(api_err(ErrorCode::NotFound, "找不到目标轮次"));
                };
                let cutoff = target_run.ended_at.unwrap_or(target_run.started_at);
                let items = self.items_by_lane.entry(lane.clone()).or_default();
                let before = items.len();
                items.retain(|it| it.ts <= cutoff);
                let truncated_items = (before.saturating_sub(items.len())) as u32;
                let backup_ref = restore_files
                    .then(|| format!("refs/ut/snap/{}/pre-rewind/{}", lane.0, self.tick()));
                if let Some(t) = self.threads.get(&lane).cloned() {
                    events.push(self.emit_durable(Change::Upsert {
                        data: Box::new(EntityView::Thread(t)),
                    }));
                }
                Ok((
                    WriteResult::ThreadRewound {
                        backup_ref,
                        truncated_items,
                    },
                    None,
                ))
            }
            Command::ThreadFork {
                lane,
                run,
                title,
                worktree,
            } => {
                let Some(src) = self.threads.get(&lane).cloned() else {
                    return Err(api_err(ErrorCode::NotFound, "找不到目标线程"));
                };
                let new_lane = LaneId(format!("th_{}", self.alloc_id()));
                let ts = self.tick();
                let base = src.title.clone().unwrap_or_else(|| "线程".to_owned());
                let mut wd = src.workdir.clone();
                if worktree && let Some(w) = wd.as_mut() {
                    w.worktree = true;
                    if let Some(ref r) = run
                        && let Some(commit) = self.runs.get(r).and_then(|rv| rv.snapshot_commit.clone())
                    {
                        w.branch = Some(commit);
                    }
                }
                let thread = ThreadView {
                    relation: None,
                    parent_lane: None,
                    parent_run: None,
                    children_summary: None,
                    last_run_status: None,
                    delegate_status: None,
                    delegate_agent: None,
                    id: new_lane.clone(),
                    kind: ThreadKind::General,
                    title: Some(
                        title
                            .filter(|t| !t.trim().is_empty())
                            .unwrap_or_else(|| format!("{base} · 分叉")),
                    ),
                    status: ThreadStatus::Idle,
                    pinned: false,
                    created_at: ts,
                    last_item_at: Some(ts),
                    task_id: None,
                    workdir: wd,
                    current_run: None,
                    queued_inputs: 0,
                    context_used: None,
                    context_size: src.context_size,
                    available_commands: Vec::new(),
                    queue_paused: false,
                    session_ref: None,
                    session_node: None,
                    session_agent: None,
                    resolved_cwd: None,
                    ..src
                };
                let item = TimelineItem {
                    id: ItemId(format!("it_{}", self.alloc_id())),
                    lane: new_lane.clone(),
                    run_id: None,
                    kind: ItemKind::Assistant,
                    status: ItemStatus::Done,
                    ts,
                    ended_at: Some(ts),
                    author: None,
                    text: Some(format!("分叉自「{base}」")),
                    truncated: false,
                    tool: None,
                    origin: None,
                    input: None,
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                };
                self.threads.insert(new_lane.clone(), thread.clone());
                self.items_by_lane
                    .entry(new_lane.clone())
                    .or_default()
                    .push(item.clone());
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Thread(thread)),
                }));
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Item(item)),
                }));
                Ok((WriteResult::ThreadCreated { lane: new_lane }, None))
            }
            Command::ThreadRelease { lane } => {
                let Some(thread) = self.threads.get(&lane) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到目标线程"));
                };
                if thread.current_run.is_some() || thread.status == ThreadStatus::Running {
                    return Err(api_err(
                        ErrorCode::Conflict,
                        "这一轮还在跑，请先停止后再释放进程",
                    ));
                }
                Ok((WriteResult::Done, None))
            }
            Command::ThreadAttachSession {
                project,
                title,
                agent,
                session_ref,
                workdir,
                node,
            } => {
                let trimmed_ref = session_ref.trim();
                if trimmed_ref.is_empty() {
                    return Err(api_err(ErrorCode::BadRequest, "session_ref 不能为空"));
                }
                let lane = LaneId(format!("th_{}", self.alloc_id()));
                let ts = self.tick();
                let target_node = node
                    .or_else(|| self.seat.holder.clone())
                    .unwrap_or_else(|| DeviceId::from("node_mac_studio"));
                let resolved_path = workdir
                    .filter(|w| !w.trim().is_empty())
                    .or_else(|| {
                        project
                            .as_ref()
                            .and_then(|pid| self.projects.get(pid))
                            .and_then(|p| p.dirs.first())
                            .map(|d| d.path.clone())
                    });
                let thread = ThreadView {
                    relation: None,
                    parent_lane: None,
                    parent_run: None,
                    children_summary: None,
                    last_run_status: None,
                    delegate_status: None,
                    delegate_agent: None,
                    id: lane.clone(),
                    kind: ThreadKind::General,
                    domain: if project.is_some() {
                        Domain::Work
                    } else {
                        Domain::Personal
                    },
                    title: Some(
                        title
                            .filter(|t| !t.trim().is_empty())
                            .unwrap_or_else(|| format!("外部会话 · {}", agent.agent.0)),
                    ),
                    project_id: project,
                    role: RoleName::Main,
                    agent_override: Some(agent.clone()),
                    status: ThreadStatus::Idle,
                    pinned: false,
                    created_at: ts,
                    last_item_at: Some(ts),
                    task_id: None,
                    workdir: resolved_path.clone().map(|path| WorkdirView {
                        node: Some(target_node.clone()),
                        path,
                        branch: None,
                        worktree: false,
                    }),
                    current_run: None,
                    queued_inputs: 0,
                    context_used: None,
                    context_size: None,
                    available_commands: vec![],
                    queue_paused: false,
                    session_ref: Some(trimmed_ref.to_owned()),
                    session_node: Some(target_node),
                    session_agent: Some(agent.agent.clone()),
                    resolved_cwd: resolved_path,
                };
                let item = TimelineItem {
                    id: ItemId(format!("it_{}", self.alloc_id())),
                    lane: lane.clone(),
                    run_id: None,
                    kind: ItemKind::Notice,
                    status: ItemStatus::Done,
                    ts,
                    ended_at: Some(ts),
                    author: None,
                    text: Some(format!(
                        "已导入外部 {} 会话（{}）；发送下一条消息即可直接续接。",
                        agent.agent.0, trimmed_ref
                    )),
                    truncated: false,
                    tool: None,
                    origin: None,
                    input: None,
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                };
                self.threads.insert(lane.clone(), thread.clone());
                self.items_by_lane
                    .entry(lane.clone())
                    .or_default()
                    .push(item.clone());
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Thread(thread)),
                }));
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Item(item)),
                }));
                Ok((WriteResult::ThreadCreated { lane }, None))
            }
            Command::TaskCancel { .. } => {
                self.seq += 1;
                Ok((WriteResult::Done, None))
            }
            Command::ApprovalDecide {
                approval,
                draft_version,
                decision,
            } => {
                let Some(appr) = self.approvals.get(&approval).cloned() else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该审批卡"));
                };
                if appr.status != ApprovalStatus::Pending {
                    return Err(Box::new(ApiError {
                        code: ErrorCode::Conflict,
                        message: format!(
                            "该审批卡已处理（当前状态：{:?}），禁止重复审批",
                            appr.status
                        ),
                        latest: Some(EntityView::Approval(appr)),
                    }));
                }
                if appr.draft_version != draft_version {
                    return Err(Box::new(ApiError {
                        code: ErrorCode::Conflict,
                        message: format!(
                            "草稿版本已更新（当前 v{}，提交 v{}）",
                            appr.draft_version, draft_version
                        ),
                        latest: Some(EntityView::Approval(appr)),
                    }));
                }
                let ts = self.tick();
                let mut updated = appr;
                updated.decided_at = Some(ts);
                updated.decided_via = Some("desktop".to_owned());

                let allow_bot = decision.allows_future_bot();
                match decision {
                    Decision::Approve { text } | Decision::ApproveAndAllowBot { text } => {
                        if allow_bot {
                            let is_bot_send = updated.kind == ApprovalKind::Send
                                && updated
                                    .outbox_id
                                    .as_ref()
                                    .and_then(|id| self.outbox.get(id))
                                    .is_some_and(|o| o.identity == Identity::Bot);
                            if !is_bot_send {
                                return Err(api_err(
                                    ErrorCode::BadRequest,
                                    "仅以机器人名义发出的外发审批卡支持加入免批白名单",
                                ));
                            }
                        }
                        updated.status = ApprovalStatus::Approved;
                        let mut granted_bot: Option<(ChannelKind, String)> = None;
                        if let Some(ob_id) = updated.outbox_id.clone()
                            && let Some(ob) = self.outbox.get_mut(&ob_id)
                        {
                            if let Some(edited) = text {
                                ob.draft_version += 1;
                                ob.text = edited;
                                ob.content_hash = compute_outbox_hash(
                                    ob.identity,
                                    ob.channel,
                                    &ob.target.display,
                                    &ob.meta,
                                    &ob.text,
                                );
                                updated.draft_version = ob.draft_version;
                                updated.detail = ob.text.clone();
                            }
                            if allow_bot && ob.identity == Identity::Bot {
                                granted_bot = Some((ob.channel, ob.target.display.clone()));
                            }
                            // Transition to Approved (NOT Sent): real delivery runs
                            // Approved -> Sending -> Sent/Failed/Unknown via step_outbox_delivery.
                            ob.status = OutboxStatus::Approved;
                            ob.updated_at = ts;
                            let ob_clone = ob.clone();
                            events.push(self.emit_durable(Change::Upsert {
                                data: Box::new(EntityView::Outbox(ob_clone)),
                            }));
                        }
                        if let Some((channel, display)) = granted_bot {
                            self.upsert_bot_outbound_rule(channel, &display, "approval_card", ts);
                        }
                    }
                    Decision::Reject { .. } => {
                        updated.status = ApprovalStatus::Rejected;
                        if let Some(ob_id) = updated.outbox_id.clone()
                            && let Some(ob) = self.outbox.get_mut(&ob_id)
                        {
                            ob.status = OutboxStatus::Rejected;
                            ob.updated_at = ts;
                            let ob_clone = ob.clone();
                            events.push(self.emit_durable(Change::Upsert {
                                data: Box::new(EntityView::Outbox(ob_clone)),
                            }));
                        }
                    }
                    Decision::Choose { .. } | Decision::Reply { .. } | Decision::Ack => {
                        updated.status = ApprovalStatus::Approved;
                    }
                }
                self.approvals.insert(approval, updated.clone());
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Approval(updated)),
                }));
                events.extend(self.sync_waiting_events());
                Ok((WriteResult::Done, None))
            }
            Command::OutboxEdit {
                outbox,
                draft_version,
                text,
                feishu_card,
                mentions,
            } => {
                let Some(ob) = self.outbox.get(&outbox).cloned() else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该发件箱草稿"));
                };
                if matches!(
                    ob.status,
                    OutboxStatus::Sending
                        | OutboxStatus::Sent
                        | OutboxStatus::Rejected
                        | OutboxStatus::Expired
                        | OutboxStatus::Unknown
                        | OutboxStatus::Invalidated
                ) {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        format!("当前状态（{:?}）禁止修改发件箱草稿", ob.status),
                    ));
                }
                if ob.draft_version != draft_version {
                    return Err(Box::new(ApiError {
                        code: ErrorCode::Conflict,
                        message: format!(
                            "发件箱草稿版本冲突（当前 v{}，提交 v{}）",
                            ob.draft_version, draft_version
                        ),
                        latest: Some(EntityView::Outbox(ob)),
                    }));
                }
                let ts = self.tick();
                let mut updated = ob;
                if let Some(card) = feishu_card {
                    if !matches!(
                        updated.channel,
                        ChannelKind::FeishuChat | ChannelKind::FeishuDm
                    ) {
                        return Err(api_err(
                            ErrorCode::Forbidden,
                            "feishu_card 仅允许用于飞书群聊或飞书私聊渠道",
                        ));
                    }
                    if card.header.trim().is_empty() {
                        return Err(api_err(ErrorCode::BadRequest, "飞书卡片标题不能为空"));
                    }
                    updated.meta.feishu_card = Some(card);
                }
                if let Some(list) = mentions {
                    let cleaned: Vec<String> = list
                        .into_iter()
                        .map(|m| m.trim().trim_start_matches('@').trim().to_owned())
                        .filter(|m| !m.is_empty())
                        .collect();
                    if !cleaned.is_empty()
                        && !matches!(
                            updated.channel,
                            ChannelKind::FeishuChat | ChannelKind::FeishuDm
                        )
                    {
                        return Err(api_err(
                            ErrorCode::Forbidden,
                            "mentions 仅允许用于飞书群聊或飞书私聊渠道",
                        ));
                    }
                    if updated.channel != ChannelKind::FeishuChat
                        && cleaned.iter().any(|m| is_forbidden_broadcast_mention(m))
                    {
                        return Err(api_err(
                            ErrorCode::Forbidden,
                            "私聊不支持 @all / @所有人 全体提醒",
                        ));
                    }
                    updated.meta.mentions = cleaned;
                }
                if outbox_meta_contains_internal_id(&updated.meta)
                    || text_contains_internal_id(&text)
                {
                    return Err(api_err(
                        ErrorCode::Forbidden,
                        "内容包含未解析的内部 ID，已硬拦截",
                    ));
                }
                updated.draft_version += 1;
                updated.text = text;
                updated.content_hash = compute_outbox_hash(
                    updated.identity,
                    updated.channel,
                    &updated.target.display,
                    &updated.meta,
                    &updated.text,
                );
                updated.preflight = None;
                if matches!(
                    updated.status,
                    OutboxStatus::Approved | OutboxStatus::Failed | OutboxStatus::AwaitingAuth
                ) && (updated.confirm_required || updated.approval_id.is_some())
                {
                    updated.status = OutboxStatus::QueuedUnsent;
                }
                updated.updated_at = ts;
                updated.revisions.insert(
                    0,
                    ut_protocol::api::views::OutboxRevisionView {
                        draft_version: updated.draft_version,
                        text: updated.text.clone(),
                        content_hash: updated.content_hash.clone(),
                        by_kind: "owner".to_owned(),
                        ts,
                    },
                );
                updated.revisions.truncate(20);
                let appr_id = updated.approval_id.clone();
                self.outbox.insert(outbox, updated.clone());
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Outbox(updated.clone())),
                }));
                if let Some(aid) = appr_id
                    && let Some(appr) = self.approvals.get_mut(&aid)
                {
                    appr.draft_version = updated.draft_version;
                    appr.detail = updated.text;
                    appr.status = ApprovalStatus::Pending;
                    let appr_clone = appr.clone();
                    events.push(self.emit_durable(Change::Upsert {
                        data: Box::new(EntityView::Approval(appr_clone)),
                    }));
                }
                events.extend(self.sync_waiting_events());
                Ok((WriteResult::Done, None))
            }
            Command::OutboxPreflight {
                outbox,
                draft_version,
            } => {
                let Some(ob) = self.outbox.get(&outbox).cloned() else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该发件箱草稿"));
                };
                if ob.draft_version != draft_version {
                    return Err(Box::new(ApiError {
                        code: ErrorCode::Conflict,
                        message: "草稿已更新，请基于最新版预检".to_owned(),
                        latest: Some(EntityView::Outbox(ob)),
                    }));
                }
                let ts = self.tick();
                let target_ok = !ob.target.display.trim().is_empty()
                    && !text_contains_internal_id(&ob.target.display);
                let identity_ok = ob.status != OutboxStatus::AwaitingAuth;
                let body_ok = !ob.text.trim().is_empty();
                let no_internal_ids_ok = !text_contains_internal_id(&ob.text)
                    && !outbox_meta_contains_internal_id(&ob.meta);
                let expected_hash = compute_outbox_hash(
                    ob.identity,
                    ob.channel,
                    &ob.target.display,
                    &ob.meta,
                    &ob.text,
                );
                let hash_ok = ob.content_hash == expected_hash;
                let mut checks = vec![
                    PreflightCheck {
                        name: "target_resolved".to_owned(),
                        ok: target_ok,
                        detail: Some(if target_ok {
                            format!("目标已解析：{}", ob.target.display)
                        } else {
                            "目标为空或包含内部 ID".to_owned()
                        }),
                    },
                    PreflightCheck {
                        name: "identity_ready".to_owned(),
                        ok: identity_ok,
                        detail: Some(if identity_ok {
                            "发送凭证有效".to_owned()
                        } else {
                            "授权过期，需先续期".to_owned()
                        }),
                    },
                    PreflightCheck {
                        name: "body_non_empty".to_owned(),
                        ok: body_ok,
                        detail: Some(if body_ok {
                            "正文非空".to_owned()
                        } else {
                            "正文为空".to_owned()
                        }),
                    },
                    PreflightCheck {
                        name: "no_internal_ids".to_owned(),
                        ok: no_internal_ids_ok,
                        detail: Some(if no_internal_ids_ok {
                            "未发现内部 ID 泄漏".to_owned()
                        } else {
                            "内容包含未解析的内部 ID（ou_/oc_/om_）".to_owned()
                        }),
                    },
                    PreflightCheck {
                        name: "hash_locked".to_owned(),
                        ok: hash_ok,
                        detail: Some(if hash_ok {
                            "outbox_preimage_v2 哈希锁校验一致".to_owned()
                        } else {
                            "草稿内容与哈希锁不一致".to_owned()
                        }),
                    },
                ];
                if let Some(card) = &ob.meta.feishu_card {
                    let compat_ok =
                        matches!(ob.channel, ChannelKind::FeishuChat | ChannelKind::FeishuDm)
                            && !card.header.trim().is_empty();
                    checks.push(PreflightCheck {
                        name: "channel_card_compat".to_owned(),
                        ok: compat_ok,
                        detail: Some(
                            if !matches!(
                                ob.channel,
                                ChannelKind::FeishuChat | ChannelKind::FeishuDm
                            ) {
                                "feishu_card 仅允许用于飞书群聊或飞书私聊渠道".to_owned()
                            } else if card.header.trim().is_empty() {
                                "飞书卡片标题不能为空".to_owned()
                            } else {
                                "飞书结构化卡片与当前渠道兼容".to_owned()
                            },
                        ),
                    });
                }
                if !ob.meta.mentions.is_empty() {
                    let feishu_ok = matches!(
                        ob.channel,
                        ChannelKind::FeishuChat | ChannelKind::FeishuDm
                    );
                    let safe_ok = !ob.meta.mentions.iter().any(|m| {
                        text_contains_internal_id(m)
                            || (ob.channel != ChannelKind::FeishuChat
                                && is_forbidden_broadcast_mention(m))
                    });
                    let ok = feishu_ok && safe_ok;
                    checks.push(PreflightCheck {
                        name: "mentions_resolved".to_owned(),
                        ok,
                        detail: Some(if !feishu_ok {
                            "mentions 仅允许用于飞书群聊或飞书私聊渠道".to_owned()
                        } else if !safe_ok {
                            "mentions 包含内部 ID 或私聊不支持的 @all".to_owned()
                        } else {
                            let names: Vec<String> = ob
                                .meta
                                .mentions
                                .iter()
                                .map(|m| format!("@{m}"))
                                .collect();
                            format!("将真实 @ 提醒：{}（已解析 {} 人）", names.join("、"), names.len())
                        }),
                    });
                }
                let ok = checks.iter().all(|c| c.ok);
                let preflight = Preflight {
                    ok,
                    at: ts,
                    content_hash: ob.content_hash.clone(),
                    checks,
                };
                if let Some(slot) = self.outbox.get_mut(&outbox) {
                    slot.preflight = Some(preflight.clone());
                    slot.updated_at = ts;
                    let cloned = slot.clone();
                    events.push(self.emit_durable(Change::Upsert {
                        data: Box::new(EntityView::Outbox(cloned)),
                    }));
                }
                Ok((WriteResult::Preflight(preflight), None))
            }
            Command::OutboxAiRevise {
                outbox,
                draft_version,
                instruction,
            } => {
                let instruction: String = instruction.trim().chars().take(500).collect();
                if instruction.is_empty() {
                    return Err(api_err(ErrorCode::BadRequest, "改稿指令不能为空"));
                }
                let Some(ob) = self.outbox.get(&outbox).cloned() else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该发件箱草稿"));
                };
                if matches!(
                    ob.status,
                    OutboxStatus::Sending
                        | OutboxStatus::Sent
                        | OutboxStatus::Rejected
                        | OutboxStatus::Unknown
                        | OutboxStatus::Invalidated
                ) {
                    return Err(Box::new(ApiError {
                        code: ErrorCode::Conflict,
                        message: format!("当前状态（{:?}）禁止 AI 改稿", ob.status),
                        latest: Some(EntityView::Outbox(ob)),
                    }));
                }
                if ob.draft_version != draft_version {
                    return Err(Box::new(ApiError {
                        code: ErrorCode::Conflict,
                        message: format!(
                            "发件箱草稿版本冲突（当前 v{}，提交 v{}）",
                            ob.draft_version, draft_version
                        ),
                        latest: Some(EntityView::Outbox(ob)),
                    }));
                }
                let revised = revise_draft_text_deterministic(&ob.text, &instruction);
                if revised.trim().is_empty() {
                    return Err(api_err(ErrorCode::Unavailable, "AI 改稿返回了空正文"));
                }
                if text_contains_internal_id(&revised) {
                    return Err(api_err(
                        ErrorCode::Forbidden,
                        "AI 改稿结果包含未解析的内部 ID（ou_/oc_/om_），已拒绝写入",
                    ));
                }
                let ts = self.tick();
                let mut updated = ob;
                updated.draft_version += 1;
                updated.text = revised;
                updated.content_hash = compute_outbox_hash(
                    updated.identity,
                    updated.channel,
                    &updated.target.display,
                    &updated.meta,
                    &updated.text,
                );
                updated.preflight = None;
                if updated.confirm_required || updated.approval_id.is_some() {
                    updated.status = OutboxStatus::QueuedUnsent;
                }
                updated.updated_at = ts;
                updated.revisions.insert(
                    0,
                    ut_protocol::api::views::OutboxRevisionView {
                        draft_version: updated.draft_version,
                        text: updated.text.clone(),
                        content_hash: updated.content_hash.clone(),
                        by_kind: "agent".to_owned(),
                        ts,
                    },
                );
                updated.revisions.truncate(20);
                let next_version = updated.draft_version;
                let appr_id = updated.approval_id.clone();
                self.outbox.insert(outbox.clone(), updated.clone());
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Outbox(updated.clone())),
                }));
                if let Some(aid) = appr_id
                    && let Some(appr) = self.approvals.get_mut(&aid)
                {
                    appr.draft_version = updated.draft_version;
                    appr.detail = updated.text;
                    appr.status = ApprovalStatus::Pending;
                    let appr_clone = appr.clone();
                    events.push(self.emit_durable(Change::Upsert {
                        data: Box::new(EntityView::Approval(appr_clone)),
                    }));
                }
                events.extend(self.sync_waiting_events());
                Ok((
                    WriteResult::OutboxRevised {
                        outbox,
                        draft_version: next_version,
                    },
                    None,
                ))
            }
            Command::OutboxRestoreRevision {
                outbox,
                draft_version,
                restore_version,
            } => {
                let Some(ob) = self.outbox.get(&outbox).cloned() else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该发件箱草稿"));
                };
                if !matches!(
                    ob.status,
                    OutboxStatus::QueuedUnsent
                        | OutboxStatus::Approved
                        | OutboxStatus::Failed
                        | OutboxStatus::AwaitingAuth
                ) {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        format!("当前状态（{:?}）不可恢复历史版本", ob.status),
                    ));
                }
                if ob.draft_version != draft_version {
                    return Err(Box::new(ApiError {
                        code: ErrorCode::Conflict,
                        message: format!(
                            "发件箱草稿版本冲突（当前 v{}，提交 v{}）",
                            ob.draft_version, draft_version
                        ),
                        latest: Some(EntityView::Outbox(ob)),
                    }));
                }
                let Some(target_rev) = ob
                    .revisions
                    .iter()
                    .find(|r| r.draft_version == restore_version)
                    .cloned()
                else {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        format!("找不到历史版本 v{restore_version}"),
                    ));
                };
                let ts = self.tick();
                let mut updated = ob;
                updated.draft_version += 1;
                updated.text = target_rev.text;
                updated.content_hash = compute_outbox_hash(
                    updated.identity,
                    updated.channel,
                    &updated.target.display,
                    &updated.meta,
                    &updated.text,
                );
                updated.preflight = None;
                if updated.confirm_required || updated.approval_id.is_some() {
                    updated.status = OutboxStatus::QueuedUnsent;
                }
                updated.updated_at = ts;
                updated.revisions.insert(
                    0,
                    ut_protocol::api::views::OutboxRevisionView {
                        draft_version: updated.draft_version,
                        text: updated.text.clone(),
                        content_hash: updated.content_hash.clone(),
                        by_kind: "restore".to_owned(),
                        ts,
                    },
                );
                updated.revisions.truncate(20);
                let appr_id = updated.approval_id.clone();
                self.outbox.insert(outbox, updated.clone());
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Outbox(updated.clone())),
                }));
                if let Some(aid) = appr_id
                    && let Some(appr) = self.approvals.get_mut(&aid)
                {
                    appr.draft_version = updated.draft_version;
                    appr.detail = updated.text;
                    appr.status = ApprovalStatus::Pending;
                    let appr_clone = appr.clone();
                    events.push(self.emit_durable(Change::Upsert {
                        data: Box::new(EntityView::Approval(appr_clone)),
                    }));
                }
                events.extend(self.sync_waiting_events());
                Ok((WriteResult::Done, None))
            }
            Command::OutboxRetry {
                outbox,
                draft_version,
                confirm_maybe_sent,
            } => {
                let Some(expected_version) = draft_version else {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        "缺少 draft_version，旧客户端不允许直接重试发送，请升级后重试",
                    ));
                };
                let Some(ob_snap) = self.outbox.get(&outbox).cloned() else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该发件箱草稿"));
                };
                if !ut_protocol::api::policy::outbox_retryable(ob_snap.status) {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        "只有 failed / expired / awaiting_auth / unknown 状态可手动重试",
                    ));
                }
                if ob_snap.status == OutboxStatus::Unknown && confirm_maybe_sent != Some(true) {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        "状态为 unknown（可能已发出），必须核实并携带 confirm_maybe_sent = true 才能重试",
                    ));
                }
                if ob_snap.draft_version != expected_version {
                    return Err(Box::new(ApiError {
                        code: ErrorCode::Conflict,
                        message: format!(
                            "发件箱草稿版本已更新（当前 v{}，提交 v{}），请先查看最新版",
                            ob_snap.draft_version, expected_version
                        ),
                        latest: Some(EntityView::Outbox(ob_snap)),
                    }));
                }
                // N3: hub MUST refuse retry unless the current draft version is already approved.
                if ob_snap.confirm_required || ob_snap.approval_id.is_some() {
                    let is_approved_current = ob_snap
                        .approval_id
                        .as_ref()
                        .and_then(|aid| self.approvals.get(aid))
                        .is_some_and(|a| {
                            a.status == ApprovalStatus::Approved
                                && a.draft_version == ob_snap.draft_version
                        });
                    if !is_approved_current {
                        return Err(Box::new(ApiError {
                            code: ErrorCode::Conflict,
                            message: "当前版本草稿尚未获批，禁止直接重试发送".to_owned(),
                            latest: Some(EntityView::Outbox(ob_snap)),
                        }));
                    }
                }
                let ts = self.now_ms + 1;
                let Some(ob) = self.outbox.get_mut(&outbox) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该发件箱草稿"));
                };
                // Retry re-queues into Approved so real delivery steps Approved -> Sending -> final.
                ob.status = OutboxStatus::Approved;
                ob.error = None;
                ob.updated_at = ts;
                let cloned = ob.clone();
                self.now_ms = ts;
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Outbox(cloned)),
                }));
                events.extend(self.sync_waiting_events());
                Ok((WriteResult::Done, None))
            }
            Command::OutboxDiscard { outbox } => {
                let Some(ob_snap) = self.outbox.get(&outbox).cloned() else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该发件箱草稿"));
                };
                if matches!(ob_snap.status, OutboxStatus::Sent | OutboxStatus::Sending) {
                    return Err(Box::new(ApiError {
                        code: ErrorCode::Conflict,
                        message: "该消息已在发送或已发出，无法删除".to_owned(),
                        latest: Some(EntityView::Outbox(ob_snap)),
                    }));
                }
                if ob_snap.status == OutboxStatus::Rejected {
                    return Ok((WriteResult::Done, None));
                }
                let ts = self.now_ms + 1;
                self.now_ms = ts;
                if let Some(ob) = self.outbox.get_mut(&outbox) {
                    ob.status = OutboxStatus::Rejected;
                    ob.error = Some(DeliveryError {
                        reason: "本人删除待发消息".to_owned(),
                        action_hint: None,
                    });
                    ob.updated_at = ts;
                    let cloned = ob.clone();
                    events.push(self.emit_durable(Change::Upsert {
                        data: Box::new(EntityView::Outbox(cloned)),
                    }));
                }
                let linked_approvals: Vec<ApprovalId> = self
                    .approvals
                    .values()
                    .filter(|a| {
                        a.status == ApprovalStatus::Pending
                            && (a.outbox_id.as_ref() == Some(&outbox)
                                || ob_snap.approval_id.as_ref() == Some(&a.id))
                    })
                    .map(|a| a.id.clone())
                    .collect();
                for aid in linked_approvals {
                    if let Some(ap) = self.approvals.get_mut(&aid) {
                        ap.status = ApprovalStatus::Rejected;
                        ap.decided_at = Some(ts);
                        let cloned = ap.clone();
                        events.push(self.emit_durable(Change::Upsert {
                            data: Box::new(EntityView::Approval(cloned)),
                        }));
                    }
                }
                events.extend(self.sync_waiting_events());
                Ok((WriteResult::Done, None))
            }
            Command::ProjectAdd {
                path,
                node,
                name,
                group,
                summary,
            } => {
                let id = ProjectId(format!("proj_{}", self.alloc_id()));
                let fallback_name = path
                    .rsplit(['/', '\\'])
                    .find(|s| !s.is_empty())
                    .unwrap_or("新项目")
                    .to_owned();
                let name = name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or(fallback_name);
                let group = group
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let summary = summary
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let project = ProjectView {
                    id: id.clone(),
                    name,
                    group,
                    dirs: vec![ProjectDirView { path, node }],
                    config: ProjectConfigState {
                        path: None,
                        hash: None,
                        error: None,
                    },
                    patrol: PatrolView {
                        status: PatrolStatus::Never,
                        last_at: None,
                        next_due_at: None,
                        summary: Some("尚未巡检".to_owned()),
                    },
                    actions: Vec::new(),
                    sources: Vec::new(),
                    default_role: RoleName::Main,
                    outbox_pending: 0,
                    summary,
                    activity_7d: Vec::new(),
                    archived: false,
                    pinned: false,
                    automations: Vec::new(),
                    views: Vec::new(),
                };
                self.projects.insert(id.clone(), project.clone());
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Project(project)),
                }));
                Ok((WriteResult::ProjectAdded { project: id }, None))
            }
            Command::ProjectGroupSet { project, group } => {
                let Some(proj) = self.projects.get_mut(&project) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该项目"));
                };
                proj.group = group
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.chars().take(48).collect());
                let cloned = proj.clone();
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Project(cloned)),
                }));
                Ok((WriteResult::Done, None))
            }
            Command::ProjectPatrolNow { project } => {
                let Some(proj) = self.projects.get_mut(&project) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该项目"));
                };
                let ts = self.now_ms + 1000;
                self.now_ms = ts;
                proj.patrol = PatrolView {
                    status: PatrolStatus::Ok,
                    last_at: Some(ts),
                    next_due_at: Some(ts + 7_200_000),
                    summary: Some("刚完成手动巡检，状态页已更新".to_owned()),
                };
                let proj_clone = proj.clone();
                let page = ProjectStatusPage {
                    project_id: project.clone(),
                    generated_at: ts,
                    markdown: format!(
                        "## 最新巡检（手动触发）\n- 项目 `{}` 已完成全源刷新。\n- 事实保留在项目源中，待确认草稿已同步至发件箱。\n",
                        proj_clone.name
                    ),
                    sources_read: proj_clone
                        .sources
                        .iter()
                        .map(|s| SourceRead {
                            source: s.id.clone(),
                            display: s.display.clone(),
                            items: 6,
                            since: Some(ts - 3_600_000),
                        })
                        .collect(),
                    agent: self.seat.agent.clone(),
                };
                self.status_pages.insert(project, page);
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Project(proj_clone)),
                }));
                Ok((WriteResult::Done, None))
            }
            Command::ProjectAutomationRun {
                project,
                automation_id,
            } => {
                let Some(proj) = self.projects.get_mut(&project) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该项目"));
                };
                let ts = self.now_ms + 1000;
                self.now_ms = ts;
                let Some(auto) = proj
                    .automations
                    .iter_mut()
                    .find(|a| a.id == automation_id)
                else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该运行机制"));
                };
                auto.last_at = Some(ts);
                auto.last_summary = Some("手动触发完成".to_owned());
                if auto.status == ProjectAutomationStatus::Failing {
                    auto.status = ProjectAutomationStatus::Active;
                }
                auto.failures = 0;
                let proj_clone = proj.clone();
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Project(proj_clone)),
                }));
                Ok((WriteResult::Done, None))
            }
            Command::ProjectAutomationToggle {
                project,
                automation_id,
                enabled,
            } => {
                let Some(proj) = self.projects.get_mut(&project) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该项目"));
                };
                let Some(auto) = proj
                    .automations
                    .iter_mut()
                    .find(|a| a.id == automation_id)
                else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该运行机制"));
                };
                auto.status = if enabled {
                    ProjectAutomationStatus::Active
                } else {
                    ProjectAutomationStatus::Paused
                };
                let proj_clone = proj.clone();
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Project(proj_clone)),
                }));
                Ok((WriteResult::Done, None))
            }
            Command::ActionRun { project, action } => {
                let Some(proj) = self.projects.get(&project).cloned() else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该项目"));
                };
                let Some(spec) = proj.actions.iter().find(|a| a.id == action) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该一键动作"));
                };
                let lane = LaneId(format!("act_{}", self.alloc_id()));
                let ts = self.tick();
                let thread = ThreadView {
                    relation: None,
                    parent_lane: None,
                    parent_run: None,
                    children_summary: None,
                    last_run_status: None,
                    delegate_status: None,
                    delegate_agent: None,
                    id: lane.clone(),
                    kind: ThreadKind::Action,
                    domain: Domain::Work,
                    title: Some(format!("动作：{}", spec.title)),
                    project_id: Some(project),
                    role: RoleName::Main,
                    agent_override: None,
                    status: ThreadStatus::Idle,
                    pinned: false,
                    created_at: ts,
                    last_item_at: Some(ts),
                    task_id: None,
                    workdir: proj.dirs.first().map(|d| WorkdirView {
                        node: d.node.clone(),
                        path: d.path.clone(),
                        branch: Some("main".to_owned()),
                        worktree: false,
                    }),
                    current_run: None,
                    queued_inputs: 0,
                    context_used: None,
                    context_size: None,
                    available_commands: vec![],
                    queue_paused: false,
                    session_ref: None,
                    session_node: None,
                    session_agent: None,
                    resolved_cwd: None,
                };
                let item = TimelineItem {
                    id: ItemId(format!("it_{}", self.alloc_id())),
                    lane: lane.clone(),
                    run_id: Some(RunId(format!("run_{}", self.alloc_id()))),
                    kind: ItemKind::Assistant,
                    status: ItemStatus::Done,
                    ts,
                    ended_at: Some(ts),
                    author: Some(self.seat.agent.clone()),
                    text: Some(format!(
                        "已在目标节点执行一键动作「{}」：退出码 0，无报错。",
                        spec.title
                    )),
                    truncated: false,
                    tool: None,
                    origin: Some(Origin {
                        kind: OriginKind::Owner,
                        label: "desktop".to_owned(),
                    }),
                    input: None,
                    attachments: Vec::new(),
                    linked_lane: None,
                    linked_status: None,
                };
                self.threads.insert(lane.clone(), thread.clone());
                self.items_by_lane.insert(lane.clone(), vec![item.clone()]);
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Thread(thread)),
                }));
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Item(item)),
                }));
                Ok((WriteResult::ActionStarted { lane }, None))
            }
            Command::DeviceRename { device, name } => {
                let Some(dev) = self.devices.get_mut(&device) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该设备"));
                };
                dev.name = name;
                let cloned = dev.clone();
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Device(cloned)),
                }));
                Ok((WriteResult::Done, None))
            }
            Command::DeviceRemove { device } => {
                self.devices.remove(&device);
                self.revoked_devices.push(device.clone());
                events.push(self.emit_durable(Change::Delete {
                    entity: EntityKind::Device,
                    id: device.0,
                }));
                Ok((WriteResult::Done, None))
            }
            Command::PairInvite { role } => {
                let secret = format!("invite-secret-{}", self.alloc_id());
                let expires_at = self.tick() + 600_000;
                self.active_invites.insert(secret.clone(), role);
                self.seq += 1;
                let pub_b64 = BASE64.encode(self.hub_static_pub);
                let link = format!(
                    "untread://pair?hub={}&relay=ws://127.0.0.1:7840/v1/channel/00000000000000000000000000000000&pub={pub_b64}#{}",
                    self.hub_id, secret
                );
                Ok((
                    WriteResult::Invite {
                        link: SecretToken(link),
                        expires_at,
                    },
                    Some(WriteResult::InviteAlreadyIssued { expires_at }),
                ))
            }
            Command::NodeSettings {
                device,
                max_parallel,
                seat_rank,
            } => {
                let Some(node) = self.nodes.get_mut(&device) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该节点"));
                };
                node.max_parallel = max_parallel;
                node.seat_rank = seat_rank;
                let cloned = node.clone();
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Node(cloned)),
                }));
                Ok((WriteResult::Done, None))
            }
            Command::ProjectDefinitionSet { project, summary } => {
                let Some(proj) = self.projects.get_mut(&project) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该项目"));
                };
                proj.summary = Some(summary);
                let cloned = proj.clone();
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Project(cloned)),
                }));
                Ok((WriteResult::Done, None))
            }
            Command::ProjectNoteAdd {
                project,
                text,
                category,
            } => {
                let text = text.trim().to_owned();
                if text.is_empty() {
                    return Err(api_err(ErrorCode::BadRequest, "备注不能为空"));
                }
                if !self.projects.contains_key(&project) {
                    return Err(api_err(ErrorCode::NotFound, "找不到该项目"));
                }
                let id = format!("ev_note_{}", self.alloc_id());
                let occurred_at = self.tick();
                let title: String = text.lines().next().unwrap_or("").chars().take(40).collect();
                self.project_events.push(ProjectEventView {
                    id,
                    project_id: Some(project.clone()),
                    category,
                    title,
                    summary: text,
                    source: "手记".to_owned(),
                    occurred_at,
                    thread_id: None,
                    outbox_id: None,
                    quote: None,
                    source_path: None,
                    source_url: None,
                });
                if let Some(proj) = self.projects.get_mut(&project) {
                    if proj.activity_7d.is_empty() {
                        proj.activity_7d = vec![0; 7];
                    }
                    if let Some(today) = proj.activity_7d.last_mut() {
                        *today = today.saturating_add(1);
                    }
                    let cloned = proj.clone();
                    events.push(self.emit_durable(Change::Upsert {
                        data: Box::new(EntityView::Project(cloned)),
                    }));
                }
                Ok((WriteResult::Done, None))
            }
            Command::MiscEventAssign { event_id, project } => {
                if !self.projects.contains_key(&project) {
                    return Err(api_err(ErrorCode::NotFound, "找不到该项目"));
                }
                let Some(ev) = self
                    .project_events
                    .iter_mut()
                    .find(|e| e.id == event_id && e.project_id.is_none())
                else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该未归项事件"));
                };
                ev.project_id = Some(project);
                Ok((WriteResult::Done, None))
            }
            Command::MiscEventDismiss { event_id } => {
                let Some(pos) = self
                    .project_events
                    .iter()
                    .position(|e| e.id == event_id && e.project_id.is_none())
                else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该未归项事件"));
                };
                self.project_events.remove(pos);
                Ok((WriteResult::Done, None))
            }
            Command::EventResolve { event_id, .. } => {
                let wid = format!("event:{event_id}");
                self.waiting.remove(&wid);
                Ok((WriteResult::Done, None))
            }
            Command::EventPromoteProject { event_id, name, group } => {
                let pid = ProjectId(format!("pj_ev_{event_id}"));
                let view = ProjectView {
                    id: pid.clone(),
                    name: name.trim().to_owned(),
                    group,
                    dirs: Vec::new(),
                    config: ProjectConfigState {
                        path: None,
                        hash: None,
                        error: None,
                    },
                    patrol: PatrolView {
                        status: PatrolStatus::Never,
                        last_at: None,
                        next_due_at: None,
                        summary: Some("尚未巡检".to_owned()),
                    },
                    actions: Vec::new(),
                    sources: Vec::new(),
                    automations: Vec::new(),
                    views: Vec::new(),
                    default_role: RoleName::Main,
                    outbox_pending: 0,
                    summary: None,
                    activity_7d: Vec::new(),
                    archived: false,
                    pinned: false,
                };
                self.projects.insert(pid.clone(), view.clone());
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Project(view)),
                }));
                Ok((WriteResult::ProjectAdded { project: pid }, None))
            }
            Command::ProjectArchive { project, archived } => {
                let Some(entry) = self.projects.get_mut(&project) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到目标项目"));
                };
                entry.archived = archived;
                let updated = entry.clone();
                if archived {
                    events.push(self.emit_durable(Change::Delete {
                        entity: EntityKind::Project,
                        id: project.0,
                    }));
                } else {
                    events.push(self.emit_durable(Change::Upsert {
                        data: Box::new(EntityView::Project(updated)),
                    }));
                }
                Ok((WriteResult::Done, None))
            }
            Command::ProjectPin { project, pinned } => {
                let Some(entry) = self.projects.get_mut(&project) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到目标项目"));
                };
                if entry.archived {
                    return Err(api_err(ErrorCode::NotFound, "找不到目标项目"));
                }
                entry.pinned = pinned;
                let updated = entry.clone();
                events.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Project(updated)),
                }));
                Ok((WriteResult::Done, None))
            }
            Command::SourcesSync { .. } => {
                self.tick();
                let reply = self.demo_sources_status();
                Ok((WriteResult::SourcesSynced(reply), None))
            }
            Command::OwnerSelfProfileSave {
                birth_date,
                birth_time,
                gender,
                ..
            } => {
                let d_parts: Vec<&str> = birth_date.trim().split('-').collect();
                let valid_date = d_parts.len() == 3
                    && d_parts[0].len() == 4
                    && d_parts[1].len() == 2
                    && d_parts[2].len() == 2
                    && d_parts[0].parse::<i32>().is_ok_and(|y| (1900..=2100).contains(&y))
                    && d_parts[1].parse::<u32>().is_ok_and(|m| (1..=12).contains(&m))
                    && d_parts[2].parse::<u32>().is_ok_and(|d| (1..=31).contains(&d));
                let t_parts: Vec<&str> = birth_time.trim().split(':').collect();
                let valid_time = (t_parts.len() == 2 || t_parts.len() == 3)
                    && t_parts[0].parse::<u32>().is_ok_and(|h| h <= 23)
                    && t_parts[1].parse::<u32>().is_ok_and(|m| m <= 59);
                if !valid_date {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        "出生日期格式应为 YYYY-MM-DD（如 1990-05-18）",
                    ));
                }
                if !valid_time {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        "出生时间格式应为 HH:MM（如 08:30）",
                    ));
                }
                if !matches!(gender.trim(), "male" | "female") {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        "性别仅支持 male 或 female",
                    ));
                }
                self.tick();
                let view = self.demo_owner_chart(&birth_date, &birth_time, &gender);
                Ok((WriteResult::OwnerChart(Box::new(view)), None))
            }
            Command::HubSettingsUpdate { patch } => {
                if let Some(tz) = &patch.tz {
                    let t = tz.trim();
                    if t.is_empty() || !t.contains('/') && t != "UTC" {
                        return Err(api_err(ErrorCode::BadRequest, format!("无效的 IANA 时区：{t}")));
                    }
                    self.hub_settings.tz = t.to_owned();
                }
                if let Some(v) = patch.feishu_observe {
                    self.hub_settings.feishu.observe_groups = v;
                }
                if let Some(v) = patch.feishu_dm {
                    self.hub_settings.feishu.observe_dm = v;
                }
                if let Some(list) = &patch.feishu_mute_chats {
                    let clean: Vec<String> = list
                        .iter()
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect();
                    let set: BTreeSet<&str> = clean.iter().map(String::as_str).collect();
                    for chat in &mut self.hub_settings.feishu.known_chats {
                        chat.muted = set.contains(chat.key.as_str()) || set.contains(chat.name.as_str());
                    }
                    self.hub_settings.feishu.mute_chats = clean;
                }
                if let Some(s) = patch.feishu_observer_interval_s {
                    if !(10..=86_400).contains(&s) {
                        return Err(api_err(ErrorCode::BadRequest, "飞书观察轮询间隔需在 10–86400 秒之间"));
                    }
                    self.hub_settings.feishu.observer_interval_s = s;
                }
                if let Some(v) = patch.feishu_stream_replies {
                    self.hub_settings.feishu.stream_replies = v;
                }
                if let Some(v) = patch.feishu_ack_reaction_enabled {
                    self.hub_settings.feishu.ack_reaction_enabled = v;
                }
                if let Some(emoji) = &patch.feishu_ack_emoji {
                    let e = emoji.trim();
                    if e.is_empty() {
                        return Err(api_err(ErrorCode::BadRequest, "进行中表情不能为空"));
                    }
                    self.hub_settings.feishu.ack_emoji = e.to_owned();
                }
                if let Some(done) = &patch.feishu_ack_done_emoji {
                    let t = done.trim();
                    self.hub_settings.feishu.ack_done_emoji = (!t.is_empty()).then(|| t.to_owned());
                }
                if let Some(v) = patch.triage_enabled {
                    self.hub_settings.triage.enabled = v;
                }
                if let Some(s) = patch.triage_interval_s {
                    if !(10..=86_400).contains(&s) {
                        return Err(api_err(ErrorCode::BadRequest, "语义分拣周期需在 10–86400 秒之间"));
                    }
                    self.hub_settings.triage.interval_s = s;
                }
                if let Some(b) = patch.triage_batch {
                    if !(1..=200).contains(&b) {
                        return Err(api_err(ErrorCode::BadRequest, "语义分拣单批条数需在 1–200 之间"));
                    }
                    self.hub_settings.triage.batch = b;
                }
                if let Some(v) = patch.mail_enabled {
                    self.hub_settings.sources.mail_enabled = v;
                    for a in &mut self.hub_settings.sources.mail_accounts {
                        a.enabled = v;
                    }
                }
                if let Some(s) = patch.mail_interval_secs {
                    if !(60..=86_400).contains(&s) {
                        return Err(api_err(ErrorCode::BadRequest, "邮件同步间隔需在 60–86400 秒之间"));
                    }
                    self.hub_settings.sources.mail_interval_secs = s;
                    for a in &mut self.hub_settings.sources.mail_accounts {
                        a.interval_secs = s;
                    }
                }
                for mp in &patch.mail_accounts {
                    let Some(acc) = self
                        .hub_settings
                        .sources
                        .mail_accounts
                        .iter_mut()
                        .find(|a| a.id == mp.id)
                    else {
                        return Err(api_err(ErrorCode::NotFound, format!("找不到邮箱数据源：{}", mp.id)));
                    };
                    if let Some(mf) = mp.max_fetch {
                        acc.max_fetch = mf.clamp(1, 200);
                    }
                }
                if let Some(gp) = &patch.git {
                    let git = self
                        .hub_settings
                        .sources
                        .git
                        .get_or_insert_with(GitSourceSettingView::default);
                    if let Some(v) = gp.enabled {
                        git.enabled = v;
                    }
                    if let Some(v) = gp.scan_local_projects {
                        git.scan_local_projects = v;
                    }
                    if let Some(s) = gp.interval_secs {
                        git.interval_secs = s.clamp(60, 86_400);
                    }
                    if let Some(ld) = gp.lookback_days {
                        git.lookback_days = ld.clamp(1, 90);
                    }
                    if let Some(repos) = &gp.github_repos {
                        git.github_repos = repos.clone();
                    }
                    if let Some(repos) = &gp.gitlab_repos {
                        git.gitlab_repos = repos.clone();
                    }
                }
                for pp in &patch.plugins {
                    let Some(pl) = self
                        .hub_settings
                        .sources
                        .plugins
                        .iter_mut()
                        .find(|p| p.id == pp.id)
                    else {
                        return Err(api_err(
                            ErrorCode::NotFound,
                            format!("找不到只读插件数据源：{}", pp.id),
                        ));
                    };
                    if let Some(v) = pp.enabled {
                        pl.enabled = v;
                    }
                    if let Some(s) = pp.interval_secs {
                        pl.interval_secs = s.clamp(60, 86_400);
                    }
                }
                self.tick();
                Ok((
                    WriteResult::HubSettings(Box::new(self.hub_settings.clone())),
                    None,
                ))
            }
            Command::BotOutboundRuleAdd { channel, target } => {
                if channel == ChannelKind::Email {
                    return Err(api_err(
                        ErrorCode::Forbidden,
                        "机器人名义不支持发送邮件，请改用飞书或 Git 评论渠道",
                    ));
                }
                let trimmed = target.trim();
                if trimmed.is_empty() {
                    return Err(api_err(ErrorCode::BadRequest, "目标名称不能为空"));
                }
                let ts = self.tick();
                self.upsert_bot_outbound_rule(channel, trimmed, "settings", ts);
                Ok((
                    WriteResult::BotOutboundRules(
                        ut_protocol::api::views::BotOutboundRulesReply {
                            rules: self.bot_outbound_rules.clone(),
                        },
                    ),
                    None,
                ))
            }
            Command::BotOutboundRuleToggle { rule_id, enabled } => {
                let ts = self.tick();
                let Some(rule) = self
                    .bot_outbound_rules
                    .iter_mut()
                    .find(|r| r.id == rule_id)
                else {
                    return Err(api_err(ErrorCode::NotFound, format!("找不到规则：{rule_id}")));
                };
                rule.enabled = enabled;
                rule.updated_at = ts;
                Ok((
                    WriteResult::BotOutboundRules(
                        ut_protocol::api::views::BotOutboundRulesReply {
                            rules: self.bot_outbound_rules.clone(),
                        },
                    ),
                    None,
                ))
            }
            Command::BotOutboundRuleDelete { rule_id } => {
                let before = self.bot_outbound_rules.len();
                self.bot_outbound_rules.retain(|r| r.id != rule_id);
                if self.bot_outbound_rules.len() == before {
                    return Err(api_err(ErrorCode::NotFound, format!("找不到规则：{rule_id}")));
                }
                self.tick();
                Ok((
                    WriteResult::BotOutboundRules(
                        ut_protocol::api::views::BotOutboundRulesReply {
                            rules: self.bot_outbound_rules.clone(),
                        },
                    ),
                    None,
                ))
            }
            Command::JobToggle { name, enabled } => {
                let now = self.tick();
                let Some(job) = self.hub_settings.jobs.iter_mut().find(|j| j.name == name) else {
                    return Err(api_err(ErrorCode::NotFound, format!("找不到定时任务：{name}")));
                };
                job.enabled = enabled;
                job.next_run_at = enabled.then_some(now + 3_600_000);
                Ok((
                    WriteResult::HubSettings(Box::new(self.hub_settings.clone())),
                    None,
                ))
            }
            Command::JobRunNow { name } => {
                let now = self.tick();
                let Some(job) = self.hub_settings.jobs.iter_mut().find(|j| j.name == name) else {
                    return Err(api_err(ErrorCode::NotFound, format!("找不到定时任务：{name}")));
                };
                job.last_run_at = Some(now);
                job.last_error = None;
                Ok((WriteResult::Done, None))
            }
            Command::RoleBindingUpdate {
                role,
                agent,
                model,
                node,
            } => {
                let agent_t = agent.trim();
                if agent_t.is_empty() {
                    return Err(api_err(ErrorCode::BadRequest, "智能体标识不能为空"));
                }
                let hub_only = matches!(role, RoleName::LensRead | RoleName::Dream);
                let parsed_node = match node.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    None => None,
                    Some("seat") => Some(NodeSel::Keyword(NodeKeyword::Seat)),
                    Some("any") => Some(NodeSel::Keyword(NodeKeyword::Any)),
                    Some("hub") => Some(NodeSel::Keyword(NodeKeyword::Hub)),
                    Some(_) => {
                        return Err(api_err(ErrorCode::BadRequest, "节点策略仅支持 seat、any 或 hub"));
                    }
                };
                if hub_only && !matches!(parsed_node, None | Some(NodeSel::Keyword(NodeKeyword::Hub))) {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        "该角色会读取 self/ 个人档案，只能运行在主端节点（hub）",
                    ));
                }
                let session_role = matches!(
                    role,
                    RoleName::Main | RoleName::Fallback | RoleName::Review | RoleName::Patrol
                );
                if session_role && matches!(parsed_node, Some(NodeSel::Keyword(NodeKeyword::Hub))) {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        "会话型角色不能运行在主端节点（hub），请选择 seat 或 any",
                    ));
                }
                let choice = if agent_t == "other_than_producer" {
                    if role != RoleName::Review {
                        return Err(api_err(
                            ErrorCode::BadRequest,
                            "仅 review 角色支持 other_than_producer",
                        ));
                    }
                    AgentChoice::OtherThanProducer(OtherThanProducer {
                        other_than_producer: vec!["agy".into(), "claude-agent-acp".into()],
                    })
                } else {
                    AgentChoice::Fixed(AgentId(agent_t.to_owned()))
                };
                let existing_note = self.roles.roles.get(&role).and_then(|b| b.note.clone());
                self.roles.roles.insert(
                    role,
                    RoleBinding {
                        agent: choice,
                        model: model
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned),
                        node: if hub_only {
                            Some(NodeSel::Keyword(NodeKeyword::Hub))
                        } else {
                            parsed_node
                        },
                        note: existing_note,
                    },
                );
                let now = self.tick();
                let next_snap = self.alloc_id();
                self.roles.snapshot_id = format!("snap_{next_snap}");
                self.roles.loaded_at = now;
                Ok((WriteResult::Roles(Box::new(self.roles.clone())), None))
            }
            Command::BriefingRefresh => {
                let now = self.tick();
                let open_blockers = self
                    .project_events
                    .iter()
                    .filter(|e| {
                        e.project_id.is_some() && e.category == ProjectEventCategory::Blocker
                    })
                    .count();
                let must_reply = self
                    .outbox
                    .values()
                    .filter(|o| o.status == OutboxStatus::QueuedUnsent)
                    .count() as u32;
                let date_label = self
                    .briefing
                    .as_ref()
                    .map(|b| b.date_label.clone())
                    .unwrap_or_else(|| "今日".to_owned());
                self.briefing = Some(crate::fake_hub_folio::refreshed_briefing(
                    now,
                    date_label,
                    self.waiting.len()
                        + crate::store::unlisted_failures(
                            &self.waiting,
                            &self.approvals,
                            &self.outbox,
                        )
                        .count(),
                    open_blockers,
                    must_reply,
                ));
                Ok((WriteResult::Done, None))
            }
            Command::BlobPut {
                sha256,
                offset,
                total,
                data,
            } => {
                if sha256.len() != 64
                    || !sha256
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        "blob sha256 格式非法（期望 64 位小写十六进制）",
                    ));
                }
                if total > self.max_blob_bytes {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        format!("附件大小 {total} 字节超过上限 {} 字节", self.max_blob_bytes),
                    ));
                }
                let chunk = BASE64.decode(data.as_bytes()).map_err(|e| {
                    api_err(ErrorCode::BadRequest, format!("附件分片 base64 非法：{e}"))
                })?;
                if chunk.len() > STREAM_CHUNK_BYTES {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        format!(
                            "单个分片大小 {} 超过上限 {} 字节",
                            chunk.len(),
                            STREAM_CHUNK_BYTES
                        ),
                    ));
                }
                let end = offset
                    .checked_add(chunk.len() as u64)
                    .ok_or_else(|| api_err(ErrorCode::BadRequest, "分片偏移溢出"))?;
                if end > total {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        format!("分片区间 {offset}..{end} 超出总大小 {total}"),
                    ));
                }
                let blob_ref = ut_protocol::api::types::BlobRef(format!("blob:{sha256}"));
                if let Some(existing) = self.blobs.get(&sha256) {
                    if existing.len() as u64 != total {
                        return Err(api_err(
                            ErrorCode::BadRequest,
                            "已存在的 blob 大小与 total 不一致",
                        ));
                    }
                    self.seq += 1;
                    return Ok((
                        WriteResult::BlobStored {
                            blob: blob_ref,
                            complete: true,
                        },
                        None,
                    ));
                }

                let upload =
                    self.blob_uploads
                        .entry(sha256.clone())
                        .or_insert_with(|| FakeBlobUpload {
                            total,
                            data: Vec::new(),
                        });
                if upload.total != total {
                    self.blob_uploads.remove(&sha256);
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        "分片 total 与先前分片不一致",
                    ));
                }
                let current_len = upload.data.len() as u64;
                if offset == current_len {
                    upload.data.extend_from_slice(&chunk);
                } else if end <= current_len {
                    // Idempotent replay of an already-received slice: verify bytes match.
                    if upload.data[offset as usize..end as usize] != chunk[..] {
                        return Err(api_err(
                            ErrorCode::BadRequest,
                            "重复分片内容与已接收数据不一致",
                        ));
                    }
                } else {
                    return Err(api_err(
                        ErrorCode::BadRequest,
                        format!("分片偏移不连续（期望 {current_len}，实际 {offset}）"),
                    ));
                }

                let complete = (upload.data.len() as u64) == total;
                if complete {
                    let finished = self
                        .blob_uploads
                        .remove(&sha256)
                        .map(|u| u.data)
                        .unwrap_or_default();
                    let actual = sha256_hex(&finished);
                    if actual != sha256 {
                        return Err(api_err(
                            ErrorCode::BadRequest,
                            format!("附件 sha256 校验失败（期望 {sha256}，实际 {actual}）"),
                        ));
                    }
                    self.blobs.insert(sha256, finished);
                }
                self.seq += 1;
                Ok((
                    WriteResult::BlobStored {
                        blob: blob_ref,
                        complete,
                    },
                    None,
                ))
            }
            Command::WaterLevelSet { rest } => {
                let ts = self.tick();
                self.water_level = if rest {
                    ut_protocol::api::views::WaterLevelView {
                        mode: ut_protocol::api::views::WaterLevelMode::Rest,
                        since_ms: Some(ts),
                        days_in_rest: 1,
                    }
                } else {
                    ut_protocol::api::views::WaterLevelView {
                        mode: ut_protocol::api::views::WaterLevelMode::Normal,
                        since_ms: None,
                        days_in_rest: 0,
                    }
                };
                if let Some(b) = self.briefing.as_mut() {
                    b.water_level = Some(self.water_level.clone());
                }
                self.seq += 1;
                Ok((WriteResult::WaterLevelUpdated(self.water_level.clone()), None))
            }
            Command::WaitingSnooze { approval, preset } => {
                let Some(appr) = self.approvals.get(&approval) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该审批卡片"));
                };
                if appr.status != ApprovalStatus::Pending {
                    return Err(api_err(ErrorCode::BadRequest, "该审批已处理，无需暂缓"));
                }
                let offset_ms = match preset {
                    ut_protocol::api::views::SnoozePresetKind::Tonight => 4 * 3_600_000,
                    ut_protocol::api::views::SnoozePresetKind::TomorrowMorning => 18 * 3_600_000,
                    ut_protocol::api::views::SnoozePresetKind::NextMonday => 3 * 86_400_000,
                };
                let until_ms = self.tick() + offset_ms;
                self.snoozed_approvals.insert(approval.clone(), until_ms);
                events.extend(self.sync_waiting_events());
                self.seq += 1;
                Ok((WriteResult::WaitingSnoozed { approval, until_ms }, None))
            }
            Command::PresenceHeartbeat { .. } => Ok((WriteResult::PresenceAck, None)),
            Command::DevicePushTokenSet { token } => match token {
                None => {
                    self.device_push_token_registered = false;
                    Ok((
                        WriteResult::DevicePushTokenUpdated {
                            fcm_enabled: self.fcm_enabled,
                            registered: false,
                        },
                        None,
                    ))
                }
                Some(raw) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty()
                        || trimmed.len() > 4096
                        || trimmed.chars().any(char::is_control)
                    {
                        return Err(api_err(ErrorCode::BadRequest, "无效的推送令牌格式"));
                    }
                    if !self.fcm_enabled {
                        return Err(api_err(
                            ErrorCode::Unavailable,
                            "主端尚未启用 FCM 推送（hub.yaml fcm.enabled 默认关闭）",
                        ));
                    }
                    self.device_push_token_registered = true;
                    Ok((
                        WriteResult::DevicePushTokenUpdated {
                            fcm_enabled: true,
                            registered: true,
                        },
                        None,
                    ))
                }
            },
            Command::RuleDecision { id, decision } => {
                let Some(index) = self.rule_candidates.iter().position(|item| item.id == id) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该条规则候选"));
                };
                if self.rule_candidates[index].accepted != matches!(decision, RuleDecision::Undo) {
                    return Err(api_err(ErrorCode::Conflict, "规则候选状态已改变"));
                }
                match decision {
                    RuleDecision::Accept => self.rule_candidates[index].accepted = true,
                    RuleDecision::Rewrite { text } => {
                        let text = text.trim().to_owned();
                        if text.is_empty() {
                            return Err(api_err(ErrorCode::BadRequest, "改写后的规则不能为空"));
                        }
                        self.rule_candidates[index].text = text;
                        self.rule_candidates[index].accepted = true;
                    }
                    RuleDecision::Reject | RuleDecision::Undo => {
                        self.rule_candidates.remove(index);
                    }
                }
                Ok((WriteResult::Done, None))
            }
            Command::DreamRollback { run_id } => {
                let ts = self.tick();
                let Some(run) = self.dream_runs.iter_mut().find(|r| r.run_id == run_id) else {
                    return Err(api_err(ErrorCode::BadRequest, "找不到该记忆沉淀记录"));
                };
                if run.rolled_back_at.is_some() {
                    return Err(api_err(ErrorCode::BadRequest, "该记忆沉淀已回滚"));
                }
                run.rolled_back_at = Some(ts);
                if let Some(b) = self.briefing.as_mut()
                    && b.dream_diff.as_ref().is_some_and(|d| d.run_id == run_id)
                {
                    b.dream_diff = None;
                }
                self.seq += 1;
                Ok((
                    WriteResult::DreamRolledBack {
                        run_id,
                        commits: vec!["demo_rollback_sha".to_owned()],
                    },
                    None,
                ))
            }
            Command::MemoryForget { path, .. } => {
                self.seq += 1;
                Ok((
                    WriteResult::MemoryForgotten {
                        archive_path: format!(".archive/2026-12-06/{}", path.replace('/', "-")),
                        path,
                    },
                    None,
                ))
            }
            Command::LearnedVeto { id, .. } => {
                let Some(item) = self.learned_items.iter_mut().find(|i| i.id == id) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到该条已学习记录"));
                };
                item.status = ut_protocol::api::views::LearnedStatusView::Vetoed;
                if let Some(b) = self.briefing.as_mut() {
                    b.learned_recent.retain(|i| i.id != id);
                }
                self.seq += 1;
                Ok((WriteResult::LearnedVetoed { id }, None))
            }
            Command::ReadingCastLiuyao {
                question, method, ..
            } => {
                let q = question.trim();
                if q.is_empty() {
                    return Err(api_err(ErrorCode::BadRequest, "请先写清楚这次想看的问题"));
                }
                self.next_id += 1;
                let id = format!("rd_demo_{}", self.next_id);
                let now = self.now_ms;
                let cast = ut_protocol::api::views::LiuyaoCastView {
                    primary_name: "地天泰".to_owned(),
                    transformed_name: Some("地泽临".to_owned()),
                    palace: "坤宫".to_owned(),
                    element: "土".to_owned(),
                    month_branch: "子".to_owned(),
                    day_stem_branch: "甲午".to_owned(),
                    void_branches: "辰巳".to_owned(),
                    moving_lines: vec![3],
                    lines: vec![
                        ut_protocol::api::views::LiuyaoLineView {
                            index: 1,
                            yao_kind: "少阳".to_owned(),
                            moving: false,
                            stem_branch: "甲子".to_owned(),
                            six_relative: "妻财".to_owned(),
                            six_god: "青龙".to_owned(),
                            is_shi: false,
                            is_ying: false,
                        },
                        ut_protocol::api::views::LiuyaoLineView {
                            index: 2,
                            yao_kind: "少阳".to_owned(),
                            moving: false,
                            stem_branch: "甲寅".to_owned(),
                            six_relative: "官鬼".to_owned(),
                            six_god: "朱雀".to_owned(),
                            is_shi: false,
                            is_ying: false,
                        },
                        ut_protocol::api::views::LiuyaoLineView {
                            index: 3,
                            yao_kind: "老阳".to_owned(),
                            moving: true,
                            stem_branch: "甲辰".to_owned(),
                            six_relative: "兄弟".to_owned(),
                            six_god: "勾陈".to_owned(),
                            is_shi: true,
                            is_ying: false,
                        },
                        ut_protocol::api::views::LiuyaoLineView {
                            index: 4,
                            yao_kind: "少阴".to_owned(),
                            moving: false,
                            stem_branch: "癸丑".to_owned(),
                            six_relative: "兄弟".to_owned(),
                            six_god: "腾蛇".to_owned(),
                            is_shi: false,
                            is_ying: false,
                        },
                        ut_protocol::api::views::LiuyaoLineView {
                            index: 5,
                            yao_kind: "少阴".to_owned(),
                            moving: false,
                            stem_branch: "癸亥".to_owned(),
                            six_relative: "妻财".to_owned(),
                            six_god: "白虎".to_owned(),
                            is_shi: false,
                            is_ying: false,
                        },
                        ut_protocol::api::views::LiuyaoLineView {
                            index: 6,
                            yao_kind: "少阴".to_owned(),
                            moving: false,
                            stem_branch: "癸酉".to_owned(),
                            six_relative: "子孙".to_owned(),
                            six_god: "玄武".to_owned(),
                            is_shi: false,
                            is_ying: true,
                        },
                    ],
                    summary: format!("问「{q}」得 地天泰 之 地泽临（坤宫·土，子月 甲午日，旬空辰巳，动爻：第 3 爻）。"),
                };
                let reading = ut_protocol::api::views::ReadingView {
                    id,
                    ts: now,
                    lens: "liuyao".to_owned(),
                    method,
                    question: q.to_owned(),
                    reading_ref: Some("地天泰→地泽临 (甲午)".to_owned()),
                    claim: cast.summary.clone(),
                    look_for: "留意一周内实际推进与沟通顺畅度对照".to_owned(),
                    frozen_hash: format!("demo-hash-{}", self.next_id),
                    status: "frozen".to_owned(),
                    feeling: None,
                    owner_words: None,
                    revisit_at: Some(now + 7 * 86_400_000),
                    revisited_at: None,
                    revisits: Vec::new(),
                };
                self.life_workbench.readings.insert(0, reading.clone());
                self.seq += 1;
                Ok((
                    WriteResult::ReadingCreated {
                        reading: Box::new(reading),
                        cast: Box::new(cast),
                    },
                    None,
                ))
            }
            Command::ReadingRevisit {
                id,
                feeling,
                owner_words,
            } => {
                let words = owner_words.trim();
                if words.is_empty() {
                    return Err(api_err(ErrorCode::BadRequest, "回看请写一句你自己的真实感受或事实对照"));
                }
                let now = self.now_ms;
                self.next_id += 1;
                let rv_id = format!("rv_demo_{}", self.next_id);
                let Some(r) = self.life_workbench.readings.iter_mut().find(|r| r.id == id) else {
                    return Err(api_err(ErrorCode::NotFound, "找不到解读记录"));
                };
                r.status = "revisited".to_owned();
                r.feeling = Some(feeling);
                r.owner_words = Some(words.to_owned());
                r.revisited_at = Some(now);
                r.revisits.push(ut_protocol::api::views::RevisitEntryView {
                    id: rv_id,
                    feeling,
                    owner_words: words.to_owned(),
                    revisited_at: now,
                });
                let out = r.clone();
                self.seq += 1;
                Ok((
                    WriteResult::ReadingRevisited {
                        reading: Box::new(out),
                    },
                    None,
                ))
            }
            Command::CrosscheckCreate {
                kind,
                question,
                sources,
                agreements,
                divergences,
                blind_spots,
                suggestion,
            } => {
                let q = question.trim();
                if q.is_empty() {
                    return Err(api_err(ErrorCode::BadRequest, "互参问题不能为空"));
                }
                self.next_id += 1;
                let now = self.now_ms;
                let xc = ut_protocol::api::views::CrosscheckView {
                    id: format!("xc_demo_{}", self.next_id),
                    ts: now,
                    kind,
                    question: q.to_owned(),
                    sources,
                    agreements,
                    divergences,
                    blind_spots,
                    suggestion,
                    frozen_hash: format!("demo-xc-{}", self.next_id),
                    status: "frozen".to_owned(),
                    feeling: None,
                    owner_words: None,
                    revisited_at: None,
                    revisits: Vec::new(),
                };
                self.life_workbench.crosschecks.insert(0, xc.clone());
                self.seq += 1;
                Ok((
                    WriteResult::CrosscheckCreated {
                        crosscheck: Box::new(xc),
                    },
                    None,
                ))
            }
            Command::CrosscheckRevisit {
                id,
                feeling,
                owner_words,
            } => {
                let words = owner_words.trim();
                if words.is_empty() {
                    return Err(api_err(ErrorCode::BadRequest, "回看请写一句你自己的判断或事实"));
                }
                let now = self.now_ms;
                self.next_id += 1;
                let rv_id = format!("rv_demo_{}", self.next_id);
                let Some(xc) = self
                    .life_workbench
                    .crosschecks
                    .iter_mut()
                    .find(|x| x.id == id)
                else {
                    return Err(api_err(ErrorCode::NotFound, "找不到互参记录"));
                };
                xc.status = "revisited".to_owned();
                xc.feeling = Some(feeling);
                xc.owner_words = Some(words.to_owned());
                xc.revisited_at = Some(now);
                xc.revisits.push(ut_protocol::api::views::RevisitEntryView {
                    id: rv_id,
                    feeling,
                    owner_words: words.to_owned(),
                    revisited_at: now,
                });
                let out = xc.clone();
                self.seq += 1;
                Ok((
                    WriteResult::CrosscheckRevisited {
                        crosscheck: Box::new(out),
                    },
                    None,
                ))
            }
            Command::OutlookCreate {
                horizon,
                period,
                intention_words,
                items,
                reading_ids,
            } => {
                let max_items = match horizon {
                    ut_protocol::api::views::OutlookHorizonView::Day => 1,
                    _ => 3,
                };
                let existing_count: usize = self
                    .life_workbench
                    .outlooks
                    .iter()
                    .filter(|o| o.horizon == horizon && o.period == period.trim())
                    .map(|o| o.items.len())
                    .sum();
                if items.is_empty() || existing_count + items.len() > max_items {
                    return Err(api_err(ErrorCode::BadRequest, "前瞻条数超出分寸上限"));
                }
                self.next_id += 1;
                let now = self.now_ms;
                let ol = ut_protocol::api::views::OutlookView {
                    id: format!("ol_demo_{}", self.next_id),
                    horizon,
                    period: period.trim().to_owned(),
                    intention_words,
                    items,
                    reading_ids,
                    frozen_hash: format!("demo-ol-{}", self.next_id),
                    status: "drafted".to_owned(),
                    created_at: now,
                    revisited_at: None,
                };
                self.life_workbench.outlooks.insert(0, ol.clone());
                self.seq += 1;
                Ok((
                    WriteResult::OutlookCreated {
                        outlook: Box::new(ol),
                    },
                    None,
                ))
            }
            Command::OutlookRevisit {
                id,
                item_index,
                feeling,
                owner_words,
            } => {
                let words = owner_words.trim();
                if words.is_empty() {
                    return Err(api_err(ErrorCode::BadRequest, "回看内容不能为空"));
                }
                let now = self.now_ms;
                self.next_id += 1;
                let rv_id = format!("rv_demo_{}", self.next_id);
                let Some(ol) = self
                    .life_workbench
                    .outlooks
                    .iter_mut()
                    .find(|o| o.id == id)
                else {
                    return Err(api_err(ErrorCode::NotFound, "找不到前瞻记录"));
                };
                let idx = item_index.unwrap_or(0) as usize;
                let Some(it) = ol.items.get_mut(idx) else {
                    return Err(api_err(ErrorCode::BadRequest, "前瞻条目索引超出范围"));
                };
                it.feeling = Some(feeling);
                it.owner_words = Some(words.to_owned());
                it.revisits.push(ut_protocol::api::views::RevisitEntryView {
                    id: rv_id,
                    feeling,
                    owner_words: words.to_owned(),
                    revisited_at: now,
                });
                ol.status = "revisited".to_owned();
                ol.revisited_at = Some(now);
                let out = ol.clone();
                self.seq += 1;
                Ok((
                    WriteResult::OutlookRevisited {
                        outlook: Box::new(out),
                    },
                    None,
                ))
            }
            Command::PersonalReviewSubmit {
                id,
                kind,
                period,
                draft_facts,
                owner_reflection,
                status,
            } => {
                let now = self.now_ms;
                let refl_clean = owner_reflection
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let saved = if let Some(eid) = id.as_deref()
                    && let Some(prev) = self
                        .life_workbench
                        .personal_reviews
                        .iter_mut()
                        .find(|r| r.id == eid)
                {
                    if let Some(f) = draft_facts {
                        prev.draft_facts = f;
                    }
                    if let Some(r) = refl_clean {
                        prev.owner_reflection = Some(r);
                    }
                    let next_status = status.unwrap_or_else(|| {
                        if prev.owner_reflection.is_some() {
                            ut_protocol::api::views::PersonalReviewStatusView::Done
                        } else {
                            ut_protocol::api::views::PersonalReviewStatusView::InDialogue
                        }
                    });
                    prev.status = next_status;
                    prev.ended_at = matches!(
                        next_status,
                        ut_protocol::api::views::PersonalReviewStatusView::Done
                            | ut_protocol::api::views::PersonalReviewStatusView::NotDiscussed
                    )
                    .then_some(now);
                    prev.clone()
                } else {
                    self.next_id += 1;
                    let next_status = status.unwrap_or_else(|| {
                        if refl_clean.is_some() {
                            ut_protocol::api::views::PersonalReviewStatusView::Done
                        } else {
                            ut_protocol::api::views::PersonalReviewStatusView::Drafted
                        }
                    });
                    let pr = ut_protocol::api::views::PersonalReviewView {
                        id: format!("pr_demo_{}", self.next_id),
                        kind,
                        period,
                        matter_id: None,
                        outlook_id: None,
                        draft_facts: draft_facts.unwrap_or_default(),
                        owner_reflection: refl_clean.clone(),
                        status: next_status,
                        delivery: Some(
                            if refl_clean.is_some() { "replied" } else { "sent" }.to_owned(),
                        ),
                        deadline_at: (kind
                            != ut_protocol::api::views::PersonalReviewKindView::Matter
                            && matches!(
                                next_status,
                                ut_protocol::api::views::PersonalReviewStatusView::Drafted
                                    | ut_protocol::api::views::PersonalReviewStatusView::InDialogue
                            ))
                        .then_some(now + 86_400_000),
                        started_at: now,
                        ended_at: matches!(
                            next_status,
                            ut_protocol::api::views::PersonalReviewStatusView::Done
                                | ut_protocol::api::views::PersonalReviewStatusView::NotDiscussed
                        )
                        .then_some(now),
                    };
                    self.life_workbench.personal_reviews.insert(0, pr.clone());
                    pr
                };
                self.seq += 1;
                Ok((
                    WriteResult::PersonalReviewSaved {
                        review: Box::new(saved),
                    },
                    None,
                ))
            }
            Command::SelfItemSave {
                id,
                kind,
                polarity,
                title,
                detail,
                status,
                owner_words,
            } => {
                let now = self.now_ms;
                let saved = if let Some(eid) = id.as_deref()
                    && let Some(prev) = self
                        .life_workbench
                        .self_items
                        .iter_mut()
                        .find(|s| s.id == eid)
                {
                    let was_see_off =
                        prev.status == ut_protocol::api::views::SelfItemStatusView::SeeOff;
                    prev.kind = kind;
                    prev.polarity = polarity;
                    prev.title = title;
                    prev.detail = detail;
                    if let Some(st) = status {
                        prev.status = st;
                        if was_see_off
                            && matches!(
                                st,
                                ut_protocol::api::views::SelfItemStatusView::Confirmed
                                    | ut_protocol::api::views::SelfItemStatusView::Candidate
                            )
                        {
                            self.noticing_history.remove(eid);
                        }
                    }
                    if owner_words.is_some() {
                        prev.owner_words = owner_words;
                    }
                    prev.updated_at = now;
                    prev.clone()
                } else {
                    self.next_id += 1;
                    let si = ut_protocol::api::views::SelfItemView {
                        id: format!("si_demo_{}", self.next_id),
                        kind,
                        polarity,
                        title,
                        detail,
                        status: status
                            .unwrap_or(ut_protocol::api::views::SelfItemStatusView::Confirmed),
                        evidence_count: 1,
                        owner_words,
                        owner_first_count: 0,
                        agent_first_count: 0,
                        last_evidence_at: now,
                        updated_at: now,
                    };
                    self.life_workbench.self_items.insert(0, si.clone());
                    si
                };
                self.seq += 1;
                Ok((
                    WriteResult::SelfItemSaved {
                        item: Box::new(saved),
                    },
                    None,
                ))
            }
            Command::NoticingRecord {
                self_item_id,
                first_by_owner,
                prompted,
                has_new_facts: _,
                owner_words,
                ref_note,
            } => {
                let now = self.now_ms;
                let Some(item) = self
                    .life_workbench
                    .self_items
                    .iter_mut()
                    .find(|s| s.id == self_item_id)
                else {
                    return Err(api_err(ErrorCode::NotFound, "找不到对应的习气或节律"));
                };
                if first_by_owner {
                    item.owner_first_count += 1;
                    self.life_workbench.noticings_month_owner_first += 1;
                } else {
                    item.agent_first_count += 1;
                }
                self.life_workbench.noticings_month_total += 1;
                let hist = self
                    .noticing_history
                    .entry(self_item_id.clone())
                    .or_default();
                hist.push(first_by_owner);
                if item.kind == ut_protocol::api::views::SelfItemKindView::Habit
                    && item.status == ut_protocol::api::views::SelfItemStatusView::Confirmed
                    && hist.len() >= 3
                    && hist[hist.len() - 3..].iter().all(|&o| o)
                {
                    item.status = ut_protocol::api::views::SelfItemStatusView::SeeOff;
                    hist.clear();
                } else if item.kind == ut_protocol::api::views::SelfItemKindView::Habit
                    && item.status == ut_protocol::api::views::SelfItemStatusView::SeeOff
                    && hist.len() >= 2
                    && hist[hist.len() - 2..].iter().all(|&o| !o)
                {
                    item.status = ut_protocol::api::views::SelfItemStatusView::Confirmed;
                    hist.clear();
                }
                let item_status = item.status;
                let item_kind = item.kind;
                self.next_id += 1;
                let noticing = ut_protocol::api::views::NoticingView {
                    id: format!("nt_demo_{}", self.next_id),
                    ts: now,
                    self_item_id,
                    kind: item_kind,
                    first_by: if first_by_owner { "owner" } else { "agent" }.to_owned(),
                    prompted,
                    review_id: None,
                    owner_words,
                    ref_note,
                };
                self.seq += 1;
                Ok((
                    WriteResult::NoticingRecorded {
                        noticing: Box::new(noticing),
                        item_status,
                    },
                    None,
                ))
            }
            Command::LifeNoteAdd {
                text,
                domain,
                surface,
                matter_id,
            } => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    return Err(api_err(ErrorCode::BadRequest, "随手记内容不能为空"));
                }
                self.next_id += 1;
                let now = self.now_ms;
                let note = ut_protocol::api::views::LifeNoteView {
                    id: format!("lnote_demo_{}", self.next_id),
                    ts: now,
                    surface: surface.unwrap_or_else(|| "desktop".to_owned()),
                    text: trimmed.to_owned(),
                    domain: domain.unwrap_or(ut_protocol::api::views::LearningDomainView::Personal),
                    matter_id,
                };
                self.life_workbench.life_notes.insert(0, note.clone());
                self.life_workbench.timeline.insert(
                    0,
                    ut_protocol::api::views::PersonalTimelineItemView {
                        ts: now,
                        kind: "随手记".to_owned(),
                        title: note.text.clone(),
                        detail: Some(note.surface.clone()),
                        ref_id: note.id.clone(),
                    },
                );
                self.seq += 1;
                Ok((
                    WriteResult::LifeNoteAdded {
                        note: Box::new(note),
                    },
                    None,
                ))
            }
            Command::BodyEntryAdd {
                date,
                kind,
                summary,
                sleep_minutes,
                energy_level,
                steps,
                note,
            } => {
                let summary = summary.trim();
                if summary.is_empty() {
                    return Err(api_err(ErrorCode::BadRequest, "身体记录摘要不能为空"));
                }
                self.next_id += 1;
                let now = self.now_ms;
                let entry = ut_protocol::api::views::BodyEntryView {
                    id: format!("body_demo_{}", self.next_id),
                    ts: now,
                    date: date.unwrap_or_else(|| "2026-12-15".to_owned()),
                    kind,
                    summary: summary.to_owned(),
                    sleep_minutes,
                    energy_level,
                    steps,
                    source: "owner_chat".to_owned(),
                    confirmed: true,
                    note,
                };
                self.life_workbench.body_entries.insert(0, entry.clone());
                self.life_workbench.timeline.insert(
                    0,
                    ut_protocol::api::views::PersonalTimelineItemView {
                        ts: now,
                        kind: "身体".to_owned(),
                        title: format!("{} · {}", entry.date, entry.summary),
                        detail: entry.note.clone(),
                        ref_id: entry.id.clone(),
                    },
                );
                self.seq += 1;
                Ok((
                    WriteResult::BodyEntryAdded {
                        entry: Box::new(entry),
                    },
                    None,
                ))
            }
        }
    }

    fn sync_waiting_events(&mut self) -> Vec<HubFrame> {
        let old = self.waiting.clone();
        self.rebuild_waiting();
        let mut out = Vec::new();
        for id in old.keys() {
            if !self.waiting.contains_key(id) {
                out.push(self.emit_durable(Change::Delete {
                    entity: EntityKind::Waiting,
                    id: id.clone(),
                }));
            }
        }
        for (id, w) in self.waiting.clone() {
            if old.get(&id) != Some(&w) {
                out.push(self.emit_durable(Change::Upsert {
                    data: Box::new(EntityView::Waiting(w)),
                }));
            }
        }
        out
    }

    fn rebuild_waiting(&mut self) {
        let mut next = BTreeMap::new();
        for appr in self
            .approvals
            .values()
            .filter(|a| a.status == ApprovalStatus::Pending)
        {
            let (kind, rank) = match appr.kind {
                ApprovalKind::Send => {
                    let r = if appr.identity == Some(Identity::Owner) {
                        100
                    } else {
                        85
                    };
                    (WaitingKind::OutboxConfirm, r)
                }
                ApprovalKind::Glance => (WaitingKind::Glance, 90),
                ApprovalKind::Ask => (WaitingKind::Ask, 80),
                ApprovalKind::Plan => (WaitingKind::Approval, 75),
                ApprovalKind::Review => (WaitingKind::ReviewVerdict, 60),
            };
            let project_id = self
                .threads
                .get(&appr.origin_lane)
                .and_then(|t| t.project_id.clone());
            let id = format!("approval:{}", appr.id);
            next.insert(
                id.clone(),
                WaitingView {
                    id,
                    kind,
                    title: appr.title.clone(),
                    target: EntityRef {
                        entity: EntityKind::Approval,
                        id: appr.id.0.clone(),
                    },
                    lane: Some(appr.origin_lane.clone()),
                    project_id,
                    since: appr.created_at,
                    rank,
                    due_at: None,
                    silent_consent: false,
                    suggested_project: None,
                    detail: None,
                    source_path: None,
                    snoozed_until: self.snoozed_approvals.get(&appr.id).copied(),
                    snooze_options: vec![
                        ut_protocol::api::views::SnoozeOptionView {
                            preset: ut_protocol::api::views::SnoozePresetKind::Tonight,
                            label: "今晚 20:00".to_owned(),
                            until_ms: self.now_ms + 4 * 3_600_000,
                        },
                        ut_protocol::api::views::SnoozeOptionView {
                            preset: ut_protocol::api::views::SnoozePresetKind::TomorrowMorning,
                            label: "明早 08:30".to_owned(),
                            until_ms: self.now_ms + 18 * 3_600_000,
                        },
                        ut_protocol::api::views::SnoozeOptionView {
                            preset: ut_protocol::api::views::SnoozePresetKind::NextMonday,
                            label: "下周一 08:30".to_owned(),
                            until_ms: self.now_ms + 3 * 86_400_000,
                        },
                    ],
                },
            );
        }
        for ob in self
            .outbox
            .values()
            .filter(|o| o.status == OutboxStatus::AwaitingAuth)
        {
            let id = format!("outbox:{}", ob.id);
            next.insert(
                id.clone(),
                WaitingView {
                    id,
                    kind: WaitingKind::AwaitingAuth,
                    title: format!("授权过期待续期：发给 {}", ob.target.display),
                    target: EntityRef {
                        entity: EntityKind::Outbox,
                        id: ob.id.0.clone(),
                    },
                    lane: Some(ob.origin_lane.clone()),
                    project_id: ob.project_id.clone(),
                    since: ob.updated_at,
                    rank: 95,
                    due_at: None,
                    silent_consent: false,
                    suggested_project: None,
                    detail: None,
                    source_path: None,
                    snoozed_until: None,
                    snooze_options: Vec::new(),
                },
            );
        }
        if matches!(self.seat.phase, SeatPhase::Blocked | SeatPhase::Vacant) {
            let id = "seat:main".to_owned();
            next.insert(
                id.clone(),
                WaitingView {
                    id,
                    kind: WaitingKind::SeatAlert,
                    title: if self.seat.phase == SeatPhase::Blocked {
                        "主席位受阻，等待节点或 agent 恢复".to_owned()
                    } else {
                        "无在线节点，席位空置".to_owned()
                    },
                    target: EntityRef {
                        entity: EntityKind::Seat,
                        id: "main".to_owned(),
                    },
                    lane: None,
                    project_id: None,
                    since: self.seat.since,
                    rank: 110,
                    due_at: None,
                    silent_consent: false,
                    suggested_project: None,
                    detail: None,
                    source_path: None,
                    snoozed_until: None,
                    snooze_options: Vec::new(),
                },
            );
        }
        // Keep ProjectView.outbox_pending in sync.
        for proj in self.projects.values_mut() {
            proj.outbox_pending = self
                .outbox
                .values()
                .filter(|o| {
                    o.project_id.as_ref() == Some(&proj.id)
                        && matches!(
                            o.status,
                            OutboxStatus::QueuedUnsent
                                | OutboxStatus::Approved
                                | OutboxStatus::AwaitingAuth
                                | OutboxStatus::Failed
                        )
                })
                .count() as u32;
        }
        self.waiting = next;
    }

    fn emit_durable(&mut self, change: Change) -> HubFrame {
        self.seq += 1;
        let durable = Durable {
            seq: self.seq,
            ts: self.now_ms,
            change,
        };
        self.durable_log.push(durable.clone());
        HubFrame::Durable(durable)
    }

    fn hub_info(&self) -> HubInfo {
        HubInfo {
            hub_id: self.hub_id.clone(),
            protocol: PROTOCOL_VERSION,
            version: VersionReport {
                component: Component::Hub,
                version: "0.30.0-fake".to_owned(),
                commit: "fake-hub".to_owned(),
                build_seq: None,
                built_at: None,
                target: None,
                externals: Vec::new(),
            },
        }
    }

    fn hub_status(&self) -> HubStatus {
        HubStatus {
            components: self.components.clone(),
            waiting: self.waiting.len() as u32,
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn tick(&mut self) -> TsMs {
        self.now_ms += 1_000;
        self.now_ms
    }

    fn upsert_bot_outbound_rule(
        &mut self,
        channel: ChannelKind,
        target: &str,
        granted_via: &str,
        ts: TsMs,
    ) {
        let normalized = match channel {
            ChannelKind::GithubComment | ChannelKind::GitlabComment => {
                let without_hash = target.trim().split_once('#').map_or(target.trim(), |(l, _)| l);
                without_hash
                    .split_once('!')
                    .map_or(without_hash, |(l, _)| l)
                    .trim()
                    .trim_end_matches('/')
                    .to_ascii_lowercase()
            }
            _ => target.trim().to_owned(),
        };
        if let Some(existing) = self
            .bot_outbound_rules
            .iter_mut()
            .find(|r| r.channel == channel && r.target_display == normalized)
        {
            existing.enabled = true;
            existing.granted_via = granted_via.to_owned();
            existing.updated_at = ts;
            return;
        }
        let mut h = Sha256::new();
        h.update(format!("{channel:?}\n{normalized}").as_bytes());
        let digest = h.finalize();
        let mut hex_prefix = String::with_capacity(16);
        for b in &digest[..8] {
            use std::fmt::Write as _;
            let _ = write!(&mut hex_prefix, "{b:02x}");
        }
        let id = format!("bot_{hex_prefix}");
        let blocked_missing_bot_creds = matches!(
            channel,
            ChannelKind::GithubComment | ChannelKind::GitlabComment
        );
        self.bot_outbound_rules.insert(
            0,
            ut_protocol::api::views::BotOutboundRuleView {
                id,
                channel,
                target_display: normalized,
                enabled: true,
                granted_via: granted_via.to_owned(),
                updated_at: ts,
                blocked_missing_bot_creds,
            },
        );
    }
}

fn decode_verifying_key(public_key_b64: &str) -> Result<VerifyingKey, String> {
    let pk_bytes = BASE64
        .decode(public_key_b64.as_bytes())
        .map_err(|e| e.to_string())?;
    let pk_arr: [u8; 32] = pk_bytes
        .try_into()
        .map_err(|_| "public key must be 32 bytes".to_owned())?;
    VerifyingKey::from_bytes(&pk_arr).map_err(|e| e.to_string())
}

fn verify_ed25519_proof(
    public_key_b64: &str,
    handshake_hash: &[u8; 32],
    challenge: &AuthChallenge,
    signature_b64: &str,
) -> Result<(), String> {
    let verifying = decode_verifying_key(public_key_b64)?;
    let sig_bytes = BASE64
        .decode(signature_b64.as_bytes())
        .map_err(|e| e.to_string())?;
    let sig = Signature::from_slice(&sig_bytes).map_err(|e| e.to_string())?;
    let nonce_bytes = BASE64
        .decode(challenge.nonce.as_bytes())
        .map_err(|e| e.to_string())?;
    let transcript = auth_transcript(handshake_hash, &challenge.hub_id, &nonce_bytes);
    verifying
        .verify(&transcript, &sig)
        .map_err(|e| e.to_string())
}

/// Signs an [`AuthChallenge`] with an Ed25519 32-byte seed over `auth_transcript`.
pub fn sign_challenge_with_seed(
    device_id: DeviceId,
    seed: &[u8; 32],
    handshake_hash: &[u8; 32],
    challenge: &AuthChallenge,
) -> Result<ut_protocol::api::types::AuthProof, String> {
    use ed25519_dalek::Signer;
    let nonce_bytes = BASE64
        .decode(challenge.nonce.as_bytes())
        .map_err(|e| e.to_string())?;
    let transcript = auth_transcript(handshake_hash, &challenge.hub_id, &nonce_bytes);
    let signing = SigningKey::from_bytes(seed);
    let sig = signing.sign(&transcript);
    Ok(ut_protocol::api::types::AuthProof {
        device_id,
        signature: BASE64.encode(sig.to_bytes()),
    })
}

/// Computes `sha256(policy::outbox_preimage_v2(...))` as lowercase hex.
pub fn compute_outbox_hash_v2(
    identity: Identity,
    channel: ChannelKind,
    target_ref: &str,
    target_display: &str,
    meta: &OutboxMeta,
    body: &str,
) -> String {
    let preimage =
        policy::outbox_preimage_v2(identity, channel, target_ref, target_display, meta, body);
    let digest = Sha256::digest(&preimage);
    hex_lower(&digest)
}

/// Computes `sha256(policy::outbox_preimage_v2(...))` when `target_ref == target_display`
/// (demo `FakeHub` and non-Feishu channels).
pub fn compute_outbox_hash(
    identity: Identity,
    channel: ChannelKind,
    target_ref: &str,
    meta: &OutboxMeta,
    body: &str,
) -> String {
    compute_outbox_hash_v2(identity, channel, target_ref, target_ref, meta, body)
}

/// Returns `true` if `text` contains an unresolved Feishu internal ID token (`oc_`, `ou_`, `om_`,
/// `on_`, `omt_`) at a word boundary (12 §6 acceptance 2).
pub fn text_contains_internal_id(text: &str) -> bool {
    const PREFIXES: [&str; 5] = ["oc_", "ou_", "om_", "on_", "omt_"];
    let is_id_char = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let at_word_start = i == 0 || !text[..i].chars().next_back().is_some_and(is_id_char);
        if at_word_start && let Some(p) = PREFIXES.iter().find(|p| text[i..].starts_with(**p)) {
            let rest = &text[i + p.len()..];
            let count = rest.chars().take_while(|c| is_id_char(*c)).count();
            if count >= 3 {
                return true;
            }
        }
        i += text[i..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// Returns `true` if a mention entry attempts a broadcast `@all` / `@所有人` ping.
pub fn is_forbidden_broadcast_mention(raw: &str) -> bool {
    let norm = raw.trim().trim_start_matches('@').trim().to_ascii_lowercase();
    matches!(
        norm.as_str(),
        "all" | "everyone" | "here" | "channel" | "所有人" | "全体成员" | "全体"
    )
}

/// Returns `true` if free text contains a standalone `@all` / `@everyone` / `@所有人` / `@全体成员`
/// mention (without false-positiving on email addresses whose domain starts with `all`).
pub fn text_contains_broadcast_mention(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    for (idx, _) in lower.match_indices('@') {
        let prev_is_email_local = lower[..idx]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '+' | '-'));
        if prev_is_email_local {
            continue;
        }
        let rest = &lower[idx + 1..];
        for kw in ["all", "everyone", "here", "channel"] {
            if let Some(after) = rest.strip_prefix(kw) {
                let boundary = after
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '.' | '-'));
                if boundary {
                    return true;
                }
            }
        }
        for zh in ["所有人", "全体成员"] {
            if rest.starts_with(zh) {
                return true;
            }
        }
    }
    false
}

/// Returns `true` if any user-visible field of `meta` (subject, cc, mentions, or `feishu_card`)
/// contains an unresolved Feishu internal ID.
pub fn outbox_meta_contains_internal_id(meta: &OutboxMeta) -> bool {
    if meta
        .subject
        .as_deref()
        .is_some_and(text_contains_internal_id)
    {
        return true;
    }
    if meta.cc.iter().any(|c| text_contains_internal_id(c)) {
        return true;
    }
    if meta.mentions.iter().any(|m| text_contains_internal_id(m)) {
        return true;
    }
    if let Some(card) = &meta.feishu_card {
        if text_contains_internal_id(&card.header)
            || card
                .subtitle
                .as_deref()
                .is_some_and(text_contains_internal_id)
            || card.tag.as_deref().is_some_and(text_contains_internal_id)
            || card.tone.as_deref().is_some_and(text_contains_internal_id)
            || card.note.as_deref().is_some_and(text_contains_internal_id)
        {
            return true;
        }
        if card.metrics.iter().any(|m| {
            text_contains_internal_id(&m.label)
                || text_contains_internal_id(&m.value)
                || m.hint.as_deref().is_some_and(text_contains_internal_id)
                || m.tone.as_deref().is_some_and(text_contains_internal_id)
        }) {
            return true;
        }
        if card
            .fields
            .iter()
            .any(|f| text_contains_internal_id(&f.label) || text_contains_internal_id(&f.value))
        {
            return true;
        }
        if card.sections.iter().any(|s| {
            s.title.as_deref().is_some_and(text_contains_internal_id)
                || text_contains_internal_id(&s.markdown)
                || s.tone.as_deref().is_some_and(text_contains_internal_id)
        }) {
            return true;
        }
        if card.actions.iter().any(|a| {
            text_contains_internal_id(&a.label)
                || a.url.as_deref().is_some_and(text_contains_internal_id)
        }) {
            return true;
        }
    }
    false
}

fn split_markdown_list_line(line: &str) -> Option<(&str, &str)> {
    let trimmed_start = line.trim_start_matches([' ', '\t']);
    let indent_len = line.len() - trimmed_start.len();
    let bytes = trimmed_start.as_bytes();
    if bytes.len() >= 2
        && matches!(bytes[0], b'-' | b'*' | b'+')
        && matches!(bytes[1], b' ' | b'\t')
    {
        let marker_end = indent_len + 2;
        return Some((&line[..marker_end], &line[marker_end..]));
    }
    let digit_len = trimmed_start.bytes().take_while(u8::is_ascii_digit).count();
    if digit_len > 0
        && trimmed_start.as_bytes().get(digit_len) == Some(&b'.')
        && matches!(
            trimmed_start.as_bytes().get(digit_len + 1),
            Some(b' ' | b'\t')
        )
    {
        let marker_end = indent_len + digit_len + 2;
        return Some((&line[..marker_end], &line[marker_end..]));
    }
    None
}

fn append_closing_clause(text: &str, clause: &str) -> String {
    let trimmed = text.trim_end();
    if trimmed.is_empty() {
        return clause.to_owned();
    }
    let last_line = trimmed.rsplit('\n').next().unwrap_or("");
    if split_markdown_list_line(last_line).is_some() {
        return format!("{trimmed}\n\n{clause}");
    }
    let ends_punct = trimmed
        .chars()
        .next_back()
        .is_some_and(|c| matches!(c, '。' | '！' | '？' | '；' | '…' | '）' | '》' | '」'));
    if ends_punct {
        format!("{trimmed}{clause}")
    } else {
        format!("{trimmed}。{clause}")
    }
}

fn strip_short_parentheticals(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open) = rest.find('（') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + '（'.len_utf8()..];
        if let Some(close) = after_open.find('）') {
            let inner = &after_open[..close];
            if inner.chars().count() <= 40 {
                rest = &after_open[close + '）'.len_utf8()..];
                continue;
            }
        }
        out.push('（');
        rest = after_open;
    }
    out.push_str(rest);
    out
}

/// Deterministic offline AI draft revision for `FakeHub` demo and headless tests, preserving
/// Markdown list line breaks and paragraph structure.
pub fn revise_draft_text_deterministic(text: &str, instruction: &str) -> String {
    let mut revised = text.replace("\r\n", "\n");
    let ins_lower = instruction.to_ascii_lowercase();
    let mut applied = false;

    if ["简短", "精简", "短一点", "压缩"]
        .iter()
        .any(|k| instruction.contains(k))
    {
        let mut lines = Vec::new();
        for line in revised.split('\n') {
            if line.trim().is_empty() {
                lines.push(String::new());
                continue;
            }
            if let Some((prefix, body)) = split_markdown_list_line(line) {
                let compact = strip_short_parentheticals(body)
                    .replace("，便于我们排期", "")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                lines.push(format!("{prefix}{}", compact.trim()));
            } else {
                let compact = strip_short_parentheticals(line)
                    .replace("，便于我们排期", "")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                lines.push(compact.trim().to_owned());
            }
        }
        let joined = lines.join("\n");
        let mut collapsed = String::with_capacity(joined.len());
        let mut newline_run = 0usize;
        for ch in joined.chars() {
            if ch == '\n' {
                newline_run += 1;
                if newline_run <= 2 {
                    collapsed.push(ch);
                }
            } else {
                newline_run = 0;
                collapsed.push(ch);
            }
        }
        revised = collapsed;
        applied = true;
    }

    if ["委婉", "缓和", "客气", "温和", "语气"]
        .iter()
        .any(|k| instruction.contains(k))
    {
        revised = revised
            .replace("不走", "暂不考虑")
            .replace("需按", "希望能按")
            .replace("必须", "希望")
            .replace("请确认回执", "烦请方便时确认回执");
        if !revised.contains("随时") {
            revised = append_closing_clause(&revised, "如有顾虑也欢迎随时沟通。");
        }
        applied = true;
    }

    if ["截止", "周五", "期限"]
        .iter()
        .any(|k| instruction.contains(k))
        || ins_lower.contains("deadline")
    {
        if !revised.contains("周五") {
            revised = append_closing_clause(&revised, "烦请周五 18:00 前答复，便于我们排期。");
        }
        applied = true;
    }

    if !applied {
        let short_inst: String = instruction.chars().take(18).collect();
        revised = append_closing_clause(&revised, &format!("（已按「{short_inst}」调整措辞）"));
    }

    revised.replace("。。", "。")
}

fn short_sha256(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    hex_lower(&digest[..8])
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_lower(&digest)
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn api_err(code: ErrorCode, msg: impl Into<String>) -> Box<ApiError> {
    Box::new(ApiError {
        code,
        message: msg.into(),
        latest: None,
    })
}

fn not_found(msg: &str) -> Reply {
    Reply::Error(*api_err(ErrorCode::NotFound, msg))
}

fn demo_life_workbench(base_ts: TsMs) -> ut_protocol::api::views::LifeWorkbenchView {
    use ut_protocol::api::views::*;
    let reading = ReadingView {
        id: "rd_demo_1".to_owned(),
        ts: base_ts - 2 * 86_400_000,
        lens: "liuyao".to_owned(),
        method: "time".to_owned(),
        question: "本月排班系统灰度推进节奏".to_owned(),
        reading_ref: Some("地天泰→地泽临 (甲午)".to_owned()),
        claim: "问「本月排班系统灰度推进节奏」得 地天泰 之 地泽临（坤宫·土，子月 甲午日，旬空辰巳，动爻：第 3 爻）。".to_owned(),
        look_for: "留意一周内跨团队接口沟通是否顺畅".to_owned(),
        frozen_hash: "demo-hash-rd1".to_owned(),
        status: "frozen".to_owned(),
        feeling: None,
        owner_words: None,
        revisit_at: Some(base_ts + 5 * 86_400_000),
        revisited_at: None,
        revisits: Vec::new(),
    };
    let crosscheck = CrosscheckView {
        id: "xc_demo_1".to_owned(),
        ts: base_ts - 86_400_000,
        kind: "matter".to_owned(),
        question: "本周是否提前切入灰度放量".to_owned(),
        sources: CrosscheckSourcesView {
            facts: Some("主流程测试已绿，回滚脚本待复测".to_owned()),
            ai_reasoning: Some("小步灰度能提前暴露边界输入".to_owned()),
            reading_ids: vec!["rd_demo_1".to_owned()],
            body: Some("近两日睡眠 7.5 小时，精力稳".to_owned()),
            others_words: None,
            owner_words: Some("倾向先灰度 10% 观察两天".to_owned()),
        },
        agreements: "事实与本人体感都支持先小步验证".to_owned(),
        divergences: "排期紧与留足观测窗口之间有张力".to_owned(),
        blind_spots: "需先验证回滚脚本耗时".to_owned(),
        suggestion: "先演练回滚，再按 10% 放量".to_owned(),
        frozen_hash: "demo-hash-xc1".to_owned(),
        status: "frozen".to_owned(),
        feeling: None,
        owner_words: None,
        revisited_at: None,
        revisits: Vec::new(),
    };
    let outlook = OutlookView {
        id: "ol_demo_1".to_owned(),
        horizon: OutlookHorizonView::Week,
        period: "2026-W50".to_owned(),
        intention_words: "稳住节奏，不接临时加项".to_owned(),
        items: vec![OutlookItemView {
            text: "周三前完成接口冻结，新需求统一放进下周池".to_owned(),
            why_refs: vec!["rd_demo_1".to_owned()],
            look_for: "周三下班前是否守住范围".to_owned(),
            revisit_at: Some(base_ts + 3 * 86_400_000),
            owner_words: None,
            feeling: None,
            revisits: Vec::new(),
        }],
        reading_ids: vec!["rd_demo_1".to_owned()],
        frozen_hash: "demo-hash-ol1".to_owned(),
        status: "sent".to_owned(),
        created_at: base_ts - 3 * 86_400_000,
        revisited_at: None,
    };
    let review = PersonalReviewView {
        id: "pr_demo_1".to_owned(),
        kind: PersonalReviewKindView::Weekly,
        period: "2026-W49".to_owned(),
        matter_id: None,
        outlook_id: Some("ol_demo_1".to_owned()),
        draft_facts: "上周推进了 3 个重点项目，挡回 2 次临期插单。".to_owned(),
        owner_reflection: Some("提前把边界讲清，反而省下了反复拉扯的精力。".to_owned()),
        status: PersonalReviewStatusView::Done,
        delivery: Some("replied".to_owned()),
        deadline_at: None,
        started_at: base_ts - 4 * 86_400_000,
        ended_at: Some(base_ts - 4 * 86_400_000 + 600_000),
    };
    let nourish = SelfItemView {
        id: "si_demo_nourish_1".to_owned(),
        kind: SelfItemKindView::Rhythm,
        polarity: SelfItemPolarityView::Nourish,
        title: "午后散步 20 分钟不带手机".to_owned(),
        detail: "散完步下午专注度明显回升".to_owned(),
        status: SelfItemStatusView::Confirmed,
        evidence_count: 3,
        owner_words: Some("这招对我最管用".to_owned()),
        owner_first_count: 2,
        agent_first_count: 0,
        last_evidence_at: base_ts - 86_400_000,
        updated_at: base_ts - 86_400_000,
    };
    let drain = SelfItemView {
        id: "si_demo_drain_1".to_owned(),
        kind: SelfItemKindView::Habit,
        polarity: SelfItemPolarityView::Drain,
        title: "连轴开会超过 3 小时后容易急躁".to_owned(),
        detail: "下午 3 点后若无 10 分钟空档，回复语气容易变硬".to_owned(),
        status: SelfItemStatusView::Confirmed,
        evidence_count: 2,
        owner_words: None,
        owner_first_count: 2,
        agent_first_count: 1,
        last_evidence_at: base_ts - 2 * 86_400_000,
        updated_at: base_ts - 2 * 86_400_000,
    };
    let note = LifeNoteView {
        id: "lnote_demo_1".to_owned(),
        ts: base_ts - 3_600_000,
        surface: "desktop".to_owned(),
        text: "今天先把关键接口边界说透，其余留到明天晨报".to_owned(),
        domain: LearningDomainView::Personal,
        matter_id: None,
    };
    let body = BodyEntryView {
        id: "body_demo_1".to_owned(),
        ts: base_ts - 7_200_000,
        date: "2026-12-06".to_owned(),
        kind: BodyEntryKindView::DailySummary,
        summary: "昨晚睡得稳，上午思路清晰".to_owned(),
        sleep_minutes: Some(450),
        energy_level: Some(4),
        steps: Some(8200),
        source: "owner_chat".to_owned(),
        confirmed: true,
        note: None,
    };
    let timeline = vec![
        PersonalTimelineItemView {
            ts: note.ts,
            kind: "随手记".to_owned(),
            title: note.text.clone(),
            detail: Some("desktop".to_owned()),
            ref_id: note.id.clone(),
        },
        PersonalTimelineItemView {
            ts: body.ts,
            kind: "身体".to_owned(),
            title: format!("{} · {}", body.date, body.summary),
            detail: None,
            ref_id: body.id.clone(),
        },
        PersonalTimelineItemView {
            ts: crosscheck.ts,
            kind: "多视角互参".to_owned(),
            title: crosscheck.question.clone(),
            detail: Some(format!("分歧：{}", crosscheck.divergences)),
            ref_id: crosscheck.id.clone(),
        },
    ];
    let weekly_checkup = WeeklyWorkCheckupView {
        period_label: "2026-11-30 – 2026-12-06".to_owned(),
        generated_at: base_ts,
        tasks_done: 7,
        outbox_approved: 5,
        outbox_edited: 2,
        outbox_rejected: 1,
        open_risks: 1,
        waiting_pending: 2,
        proactive_sent_today: 2,
        daily_cap: 6,
        summary_line: "近 7 天完成任务 7 项；外发批准 5（本人改稿 2、拒绝 1）；未结风险 1 项；待处理 2 项。".to_owned(),
    };
    LifeWorkbenchView {
        readings: vec![reading],
        crosschecks: vec![crosscheck],
        outlooks: vec![outlook],
        personal_reviews: vec![review],
        self_items: vec![nourish.clone(), drain],
        noticings_month_owner_first: 4,
        noticings_month_total: 5,
        life_notes: vec![note],
        body_entries: vec![body],
        body_decline_hint: None,
        rest_nourish_cards: vec![nourish],
        timeline,
        weekly_checkup,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply_of(frames: &[HubFrame]) -> Reply {
        frames
            .iter()
            .find_map(|f| match f {
                HubFrame::Reply { reply, .. } => Some((**reply).clone()),
                _ => None,
            })
            .expect("a reply")
    }

    #[test]
    fn fake_hub_answers_wave5_compact_handoff_branch_and_skills() {
        let mut hub = FakeHub::demo();
        let lane = LaneId::from("th_harbor_api");
        let compact = hub.handle_frame(ClientFrame::Write {
            id: 1,
            client_op_id: ClientOpId::from("op-w5-compact"),
            command: Command::ThreadCompact {
                lane: lane.clone(),
                instructions: Some("keep decisions".into()),
            },
        });
        assert!(matches!(reply_of(&compact), Reply::Written(_)));
        assert!(hub.threads[&lane].context_used.is_some());

        let handoff = hub.handle_frame(ClientFrame::Write {
            id: 2,
            client_op_id: ClientOpId::from("op-w5-handoff"),
            command: Command::ThreadHandoff {
                lane: lane.clone(),
                title: None,
            },
        });
        let Reply::Written(ack) = reply_of(&handoff) else {
            panic!("handoff failed");
        };
        let WriteResult::ThreadCreated { lane: new_lane } = ack.result else {
            panic!("{ack:?}");
        };
        let t = &hub.threads[&new_lane];
        assert_eq!(t.title.as_deref(), Some("对接供应商字段变更 · 交接"));
        assert_eq!(t.project_id, hub.threads[&lane].project_id);
        assert_eq!(t.workdir, hub.threads[&lane].workdir);
        assert!(
            hub.items_by_lane[&new_lane][0]
                .text
                .as_deref()
                .is_some_and(|x| x.starts_with("交接自"))
        );

        let created = hub.handle_frame(ClientFrame::Write {
            id: 3,
            client_op_id: ClientOpId::from("op-w5-branch"),
            command: Command::ThreadCreate {
                project: Some(ProjectId::from("proj-harbor-roster")),
                title: None,
                role: None,
                agent: None,
                workdir: None,
                branch: Some("feat/demo".into()),
                worktree: true,
            },
        });
        let Reply::Written(ack) = reply_of(&created) else {
            panic!("create failed");
        };
        let WriteResult::ThreadCreated { lane: b } = ack.result else {
            panic!("{ack:?}");
        };
        let wd = hub.threads[&b].workdir.clone().expect("workdir");
        assert_eq!(
            (wd.branch.as_deref(), wd.worktree),
            (Some("feat/demo"), true)
        );

        let skills = hub.handle_frame(ClientFrame::Query {
            id: 4,
            query: Query::SkillsList { project: None },
        });
        assert!(matches!(
            reply_of(&skills),
            Reply::Ok {
                result: QueryResult::SkillsList(r)
            } if !r.skills.is_empty() && r.mcp_servers.iter().any(|m| m.name == "untread")
        ));
    }

    #[test]
    fn fake_hub_enforces_idempotency_and_reused_client_op_id() {
        let mut hub = FakeHub::demo();
        let op = ClientOpId::from("op-test-1");
        let cmd1 = Command::ThreadCreate {
            project: Some(ProjectId::from("proj-harbor-roster")),
            title: Some("幂等线程".to_owned()),
            role: None,
            agent: None,
            workdir: None,
            branch: None,
            worktree: false,
        };
        let r1 = hub.handle_frame(ClientFrame::Write {
            id: 1,
            client_op_id: op.clone(),
            command: cmd1.clone(),
        });
        let r2 = hub.handle_frame(ClientFrame::Write {
            id: 2,
            client_op_id: op.clone(),
            command: cmd1,
        });
        let ack1 = match &r1[0] {
            HubFrame::Reply { reply, .. } => reply.clone(),
            other => panic!("unexpected {other:?}"),
        };
        let ack2 = match &r2[0] {
            HubFrame::Reply { reply, .. } => reply.clone(),
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(ack1, ack2);

        // Same client_op_id with different command -> ClientOpReused.
        let r3 = hub.handle_frame(ClientFrame::Write {
            id: 3,
            client_op_id: op,
            command: Command::RunStop {
                lane: LaneId::from("console:main"),
            },
        });
        assert!(matches!(
            &r3[0],
            HubFrame::Reply { reply, .. }
            if matches!(reply.as_ref(), Reply::Error(ApiError { code: ErrorCode::ClientOpReused, .. }))
        ));
    }

    #[test]
    fn fake_hub_enforces_outbox_version_lock_and_unknown_retry_block() {
        let mut hub = FakeHub::demo();
        // Edit outbox -> bumps draft_version to 2 and bumps bound approval card too.
        let edit_frames = hub.handle_frame(ClientFrame::Write {
            id: 10,
            client_op_id: ClientOpId::from("op-edit-1"),
            command: Command::OutboxEdit {
                outbox: OutboxId::from("ob_harbor_vendor_2"),
                draft_version: 1,
                text: "改稿后：周四 10:00 切换是否可行？".to_owned(),
                feishu_card: None,
                mentions: None,
            },
        });
        assert!(matches!(
            &edit_frames[0],
            HubFrame::Reply { reply, .. } if matches!(reply.as_ref(), Reply::Written(_))
        ));

        // Approving with stale version 1 must return Conflict with latest approval view.
        let stale = hub.handle_frame(ClientFrame::Write {
            id: 11,
            client_op_id: ClientOpId::from("op-stale-approve"),
            command: Command::ApprovalDecide {
                approval: ApprovalId::from("ap_send_vendor"),
                draft_version: 1,
                decision: Decision::Approve { text: None },
            },
        });
        assert!(matches!(
            &stale[0],
            HubFrame::Reply { reply, .. }
            if matches!(
                reply.as_ref(),
                Reply::Error(ApiError {
                    code: ErrorCode::Conflict,
                    latest: Some(EntityView::Approval(_)),
                    ..
                })
            )
        ));

        // Non-retryable `QueuedUnsent` is rejected; `Unknown` with explicit `draft_version`
        // follows `policy::outbox_retryable` (manual user retry allowed; never auto-resent).
        let retry_unsent = hub.handle_frame(ClientFrame::Write {
            id: 12,
            client_op_id: ClientOpId::from("op-retry-unsent"),
            command: Command::OutboxRetry {
                outbox: OutboxId::from("ob_harbor_team_1"),
                draft_version: Some(1),
                confirm_maybe_sent: None,
            },
        });
        assert!(matches!(
            &retry_unsent[0],
            HubFrame::Reply { reply, .. }
            if matches!(reply.as_ref(), Reply::Error(ApiError { code: ErrorCode::BadRequest, .. }))
        ));

        let retry_unknown_unconfirmed = hub.handle_frame(ClientFrame::Write {
            id: 13,
            client_op_id: ClientOpId::from("op-retry-unknown-unconfirmed"),
            command: Command::OutboxRetry {
                outbox: OutboxId::from("ob_harbor_unknown_4"),
                draft_version: Some(1),
                confirm_maybe_sent: None,
            },
        });
        assert!(matches!(
            &retry_unknown_unconfirmed[0],
            HubFrame::Reply { reply, .. }
            if matches!(reply.as_ref(), Reply::Error(ApiError { code: ErrorCode::BadRequest, .. }))
        ));

        let retry_unknown = hub.handle_frame(ClientFrame::Write {
            id: 14,
            client_op_id: ClientOpId::from("op-retry-unknown"),
            command: Command::OutboxRetry {
                outbox: OutboxId::from("ob_harbor_unknown_4"),
                draft_version: Some(1),
                confirm_maybe_sent: Some(true),
            },
        });
        assert!(matches!(
            &retry_unknown[0],
            HubFrame::Reply { reply, .. }
            if matches!(reply.as_ref(), Reply::Written(_))
        ));
    }

    #[test]
    fn fake_hub_verifies_ed25519_auth_signature_and_rejects_forged_proofs() {
        let mut hub = FakeHub::demo();
        let hello = ClientFrame::Hello(ut_protocol::api::types::ChannelHello {
            protocol: PROTOCOL_VERSION,
            version: hub.hub_info().version,
            expect_hub: Some(hub.hub_id.clone()),
        });
        let challenge = match hub.handle_frame(hello.clone()).into_iter().next().unwrap() {
            HubFrame::Challenge(ch) => ch,
            other => panic!("expected challenge, got {other:?}"),
        };

        // Non-empty forged signature must be rejected with AuthFailed.
        let forged = hub.handle_frame(ClientFrame::Auth(ut_protocol::api::types::AuthProof {
            device_id: DeviceId::from("dev-desktop-main"),
            signature: "stub-sig:forged".to_owned(),
        }));
        assert!(matches!(
            &forged[0],
            HubFrame::Refused(HandshakeRefusal {
                reason: RefusalReason::AuthFailed,
                ..
            })
        ));

        // Fresh challenge + real Ed25519 signature succeeds.
        let challenge2 = match hub.handle_frame(hello).into_iter().next().unwrap() {
            HubFrame::Challenge(ch) => ch,
            other => panic!("expected challenge, got {other:?}"),
        };
        assert_ne!(challenge.nonce, challenge2.nonce);
        let valid_proof = sign_challenge_with_seed(
            DeviceId::from("dev-desktop-main"),
            &DEMO_DEVICE_SEED,
            &hub.handshake_hash,
            &challenge2,
        )
        .expect("sign");
        let welcome = hub.handle_frame(ClientFrame::Auth(valid_proof));
        assert!(matches!(&welcome[0], HubFrame::Welcome(_)));
    }

    #[test]
    fn fake_hub_rejects_duplicate_approval_and_steps_outbox_through_approved_sending_terminal() {
        let mut hub = FakeHub::demo();
        let appr_id = ApprovalId::from("ap_send_vendor");
        let ob_id = OutboxId::from("ob_harbor_vendor_2");

        // Approve moves outbox to Approved (NOT immediately Sent).
        let r1 = hub.handle_frame(ClientFrame::Write {
            id: 20,
            client_op_id: ClientOpId::from("op-approve-once"),
            command: Command::ApprovalDecide {
                approval: appr_id.clone(),
                draft_version: 1,
                decision: Decision::Approve { text: None },
            },
        });
        assert!(matches!(
            &r1[0],
            HubFrame::Reply { reply, .. } if matches!(reply.as_ref(), Reply::Written(_))
        ));
        assert_eq!(hub.outbox[&ob_id].status, OutboxStatus::Approved);

        // Second approval with a new client_op_id on an already-decided card MUST fail with Conflict.
        let r2 = hub.handle_frame(ClientFrame::Write {
            id: 21,
            client_op_id: ClientOpId::from("op-approve-twice"),
            command: Command::ApprovalDecide {
                approval: appr_id,
                draft_version: 1,
                decision: Decision::Approve { text: None },
            },
        });
        assert!(matches!(
            &r2[0],
            HubFrame::Reply { reply, .. }
            if matches!(
                reply.as_ref(),
                Reply::Error(ApiError {
                    code: ErrorCode::Conflict,
                    latest: Some(EntityView::Approval(_)),
                    ..
                })
            )
        ));

        // Step 1: Approved -> Sending.
        let step1 = hub.step_outbox_delivery(&ob_id);
        assert!(!step1.is_empty());
        assert_eq!(hub.outbox[&ob_id].status, OutboxStatus::Sending);

        // Step 2: Sending -> Failed (configured outcome), then OutboxRetry -> Approved -> Sending -> Unknown.
        hub.set_outbox_delivery_outcome(
            ob_id.clone(),
            OutboxDeliveryOutcome::Failed("临时网络错误".to_owned()),
        );
        let _ = hub.step_outbox_delivery(&ob_id);
        assert_eq!(hub.outbox[&ob_id].status, OutboxStatus::Failed);

        let retry = hub.handle_frame(ClientFrame::Write {
            id: 22,
            client_op_id: ClientOpId::from("op-retry-1"),
            command: Command::OutboxRetry {
                outbox: ob_id.clone(),
                draft_version: Some(1),
                confirm_maybe_sent: None,
            },
        });
        assert!(matches!(
            &retry[0],
            HubFrame::Reply { reply, .. } if matches!(reply.as_ref(), Reply::Written(_))
        ));
        assert_eq!(hub.outbox[&ob_id].status, OutboxStatus::Approved);

        hub.set_outbox_delivery_outcome(
            ob_id.clone(),
            OutboxDeliveryOutcome::Unknown("网关超时，结果不明".to_owned()),
        );
        let _ = hub.step_outbox_delivery(&ob_id);
        assert_eq!(hub.outbox[&ob_id].status, OutboxStatus::Sending);
        let _ = hub.step_outbox_delivery(&ob_id);
        assert_eq!(hub.outbox[&ob_id].status, OutboxStatus::Unknown);
    }

    #[test]
    fn outbox_edit_rejects_sending_and_sent_states() {
        let mut hub = FakeHub::demo();
        let ob_id = OutboxId::from("ob_harbor_vendor_2");
        let appr_id = ApprovalId::from("ap_send_vendor");

        let _ = hub.handle_frame(ClientFrame::Write {
            id: 30,
            client_op_id: ClientOpId::from("op-appr-edit-guard"),
            command: Command::ApprovalDecide {
                approval: appr_id,
                draft_version: 1,
                decision: Decision::Approve { text: None },
            },
        });
        let _ = hub.step_outbox_delivery(&ob_id);
        assert_eq!(hub.outbox[&ob_id].status, OutboxStatus::Sending);

        let edit_sending = hub.handle_frame(ClientFrame::Write {
            id: 31,
            client_op_id: ClientOpId::from("op-edit-sending"),
            command: Command::OutboxEdit {
                outbox: ob_id.clone(),
                draft_version: 1,
                text: "发送中试图修改".to_owned(),
                feishu_card: None,
                mentions: None,
            },
        });
        assert!(matches!(
            &edit_sending[0],
            HubFrame::Reply { reply, .. }
            if matches!(reply.as_ref(), Reply::Error(ApiError { code: ErrorCode::BadRequest, .. }))
        ));

        let _ = hub.step_outbox_delivery(&ob_id);
        assert_eq!(hub.outbox[&ob_id].status, OutboxStatus::Sent);

        let edit_sent = hub.handle_frame(ClientFrame::Write {
            id: 32,
            client_op_id: ClientOpId::from("op-edit-sent"),
            command: Command::OutboxEdit {
                outbox: ob_id,
                draft_version: 1,
                text: "已发出后试图修改".to_owned(),
                feishu_card: None,
                mentions: None,
            },
        });
        assert!(matches!(
            &edit_sent[0],
            HubFrame::Reply { reply, .. }
            if matches!(reply.as_ref(), Reply::Error(ApiError { code: ErrorCode::BadRequest, .. }))
        ));
    }

    #[test]
    fn blob_put_validates_offset_total_data_and_sha256_before_marking_complete() {
        let mut hub = FakeHub::demo();
        let payload = vec![0xABu8; STREAM_CHUNK_BYTES + 512];
        let digest = sha256_hex(&payload);
        let total = payload.len() as u64;

        // Out-of-order offset must be rejected.
        let bad_off = hub.handle_frame(ClientFrame::Write {
            id: 40,
            client_op_id: ClientOpId::from("op-blob-bad-off"),
            command: Command::BlobPut {
                sha256: digest.clone(),
                offset: 1024,
                total,
                data: BASE64.encode(&payload[..16]),
            },
        });
        assert!(matches!(
            &bad_off[0],
            HubFrame::Reply { reply, .. }
            if matches!(reply.as_ref(), Reply::Error(ApiError { code: ErrorCode::BadRequest, .. }))
        ));

        // Chunk 1 returns complete == false.
        let c1 = hub.handle_frame(ClientFrame::Write {
            id: 41,
            client_op_id: ClientOpId::from("op-blob-c1"),
            command: Command::BlobPut {
                sha256: digest.clone(),
                offset: 0,
                total,
                data: BASE64.encode(&payload[..STREAM_CHUNK_BYTES]),
            },
        });
        assert!(matches!(
            &c1[0],
            HubFrame::Reply { reply, .. }
            if matches!(
                reply.as_ref(),
                Reply::Written(WriteAck {
                    result: WriteResult::BlobStored { complete: false, .. },
                    ..
                })
            )
        ));
        assert!(!hub.blobs.contains_key(&digest));

        // Chunk 2 completes upload and verifies sha256 -> complete == true.
        let c2 = hub.handle_frame(ClientFrame::Write {
            id: 42,
            client_op_id: ClientOpId::from("op-blob-c2"),
            command: Command::BlobPut {
                sha256: digest.clone(),
                offset: STREAM_CHUNK_BYTES as u64,
                total,
                data: BASE64.encode(&payload[STREAM_CHUNK_BYTES..]),
            },
        });
        assert!(matches!(
            &c2[0],
            HubFrame::Reply { reply, .. }
            if matches!(
                reply.as_ref(),
                Reply::Written(WriteAck {
                    result: WriteResult::BlobStored { complete: true, .. },
                    ..
                })
            )
        ));
        assert_eq!(hub.blobs.get(&digest).map(Vec::len), Some(payload.len()));

        // Bad sha256 on final chunk must be rejected.
        let bad_sha = "0".repeat(64);
        let bad_hash = hub.handle_frame(ClientFrame::Write {
            id: 43,
            client_op_id: ClientOpId::from("op-blob-bad-hash"),
            command: Command::BlobPut {
                sha256: bad_sha,
                offset: 0,
                total: 4,
                data: BASE64.encode(b"abcd"),
            },
        });
        assert!(matches!(
            &bad_hash[0],
            HubFrame::Reply { reply, .. }
            if matches!(reply.as_ref(), Reply::Error(ApiError { code: ErrorCode::BadRequest, .. }))
        ));
    }

    #[test]
    fn fake_hub_ai_revise_preserves_markdown_lists_updates_v2_hash_and_approval_version() {
        use ut_protocol::api::views::{FeishuCardAction, FeishuCardField, FeishuCardSpec};

        let mut hub = FakeHub::demo();
        let ob_id = OutboxId::from("ob_harbor_team_1");
        let appr_id = ApprovalId::from("ap_send_team");

        // Replace body with a Markdown bullet list and a FeishuCardSpec on FeishuChat.
        let list_body = "本周进展：\n- 排班冲突修复已完成\n- 单元测试全部通过";
        let card = FeishuCardSpec {
            header: "排班项目周报".to_owned(),
            subtitle: None,
            tag: Some("同步".to_owned()),
            tone: Some("blue".to_owned()),
            metrics: Vec::new(),
            fields: vec![FeishuCardField {
                label: "状态".to_owned(),
                value: "正常".to_owned(),
            }],
            sections: Vec::new(),
            note: Some("详情见状态页".to_owned()),
            actions: vec![FeishuCardAction {
                label: "查看".to_owned(),
                primary: true,
                url: None,
            }],
        };
        {
            let ob = hub.outbox.get_mut(&ob_id).unwrap();
            ob.text = list_body.to_owned();
            ob.meta.feishu_card = Some(Box::new(card));
            ob.content_hash = compute_outbox_hash_v2(
                ob.identity,
                ob.channel,
                &ob.target.display,
                &ob.target.display,
                &ob.meta,
                &ob.text,
            );
        }

        // Preflight passes with valid v2 hash and Feishu channel compatibility.
        let pf_frames = hub.handle_frame(ClientFrame::Write {
            id: 50,
            client_op_id: ClientOpId::from("op-pf-team"),
            command: Command::OutboxPreflight {
                outbox: ob_id.clone(),
                draft_version: 1,
            },
        });
        assert!(matches!(
            &pf_frames[0],
            HubFrame::Reply { reply, .. }
            if matches!(
                reply.as_ref(),
                Reply::Written(WriteAck {
                    result: WriteResult::Preflight(pf),
                    ..
                }) if pf.ok && pf.checks.iter().any(|c| c.name == "channel_card_compat" && c.ok)
            )
        ));

        // AI revise with deadline instruction must preserve Markdown list line breaks, bump version,
        // recompute outbox_preimage_v2 hash, clear preflight, and sync approval draft_version.
        let rev_frames = hub.handle_frame(ClientFrame::Write {
            id: 51,
            client_op_id: ClientOpId::from("op-ai-rev-team"),
            command: Command::OutboxAiRevise {
                outbox: ob_id.clone(),
                draft_version: 1,
                instruction: "补上截止时间".to_owned(),
            },
        });
        assert!(matches!(
            &rev_frames[0],
            HubFrame::Reply { reply, .. }
            if matches!(
                reply.as_ref(),
                Reply::Written(WriteAck {
                    result: WriteResult::OutboxRevised { draft_version: 2, .. },
                    ..
                })
            )
        ));
        let updated = &hub.outbox[&ob_id];
        assert_eq!(updated.draft_version, 2);
        assert!(updated.preflight.is_none());
        assert!(
            updated
                .text
                .starts_with("本周进展：\n- 排班冲突修复已完成\n- 单元测试全部通过\n\n"),
            "Markdown list newline structure must be preserved: {:?}",
            updated.text
        );
        let expected_v2 = compute_outbox_hash_v2(
            updated.identity,
            updated.channel,
            &updated.target.display,
            &updated.target.display,
            &updated.meta,
            &updated.text,
        );
        assert_eq!(updated.content_hash, expected_v2);
        assert_eq!(hub.approvals[&appr_id].draft_version, 2);
        assert_eq!(hub.approvals[&appr_id].detail, updated.text);

        // ProjectGroupSet updates and clears project.group cleanly.
        let proj = ProjectId::from("proj-harbor-roster");
        let grp_set = hub.handle_frame(ClientFrame::Write {
            id: 52,
            client_op_id: ClientOpId::from("op-group-set"),
            command: Command::ProjectGroupSet {
                project: proj.clone(),
                group: Some("  核心交付  ".to_owned()),
            },
        });
        assert!(matches!(
            &grp_set[0],
            HubFrame::Reply { reply, .. } if matches!(reply.as_ref(), Reply::Written(_))
        ));
        assert_eq!(hub.projects[&proj].group.as_deref(), Some("核心交付"));

        let grp_clear = hub.handle_frame(ClientFrame::Write {
            id: 53,
            client_op_id: ClientOpId::from("op-group-clear"),
            command: Command::ProjectGroupSet {
                project: proj.clone(),
                group: Some("   ".to_owned()),
            },
        });
        assert!(matches!(
            &grp_clear[0],
            HubFrame::Reply { reply, .. } if matches!(reply.as_ref(), Reply::Written(_))
        ));
        assert_eq!(hub.projects[&proj].group, None);
    }

    #[test]
    fn fake_hub_preflight_catches_internal_ids_tampered_hash_and_card_channel_mismatch() {
        use ut_protocol::api::views::FeishuCardSpec;

        let mut hub = FakeHub::demo();
        let ob_id = OutboxId::from("ob_harbor_vendor_2"); // Email channel
        {
            let ob = hub.outbox.get_mut(&ob_id).unwrap();
            ob.text = "请联系 ou_fake_alex 确认排班".to_owned();
            ob.meta.feishu_card = Some(Box::new(FeishuCardSpec {
                header: "非法邮件卡片".to_owned(),
                ..Default::default()
            }));
            // Keep old content_hash -> also fails hash_locked!
        }
        let frames = hub.handle_frame(ClientFrame::Write {
            id: 60,
            client_op_id: ClientOpId::from("op-pf-bad"),
            command: Command::OutboxPreflight {
                outbox: ob_id,
                draft_version: 1,
            },
        });
        let pf = match &frames[0] {
            HubFrame::Reply { reply, .. } => match reply.as_ref() {
                Reply::Written(WriteAck {
                    result: WriteResult::Preflight(pf),
                    ..
                }) => pf.clone(),
                other => panic!("unexpected reply: {other:?}"),
            },
            other => panic!("unexpected frame: {other:?}"),
        };
        assert!(!pf.ok);
        assert!(
            pf.checks
                .iter()
                .any(|c| c.name == "no_internal_ids" && !c.ok)
        );
        assert!(pf.checks.iter().any(|c| c.name == "hash_locked" && !c.ok));
        assert!(
            pf.checks
                .iter()
                .any(|c| c.name == "channel_card_compat" && !c.ok)
        );
    }
}
