//! `/api/v1`：客户端 ↔ 主，跑在 Noise 通道里（§触6.4、§触6.7）。
//!
//! 通道里不再套 HTTP 路由：读、写、订阅各是一种帧，用带标签的枚举表达，
//! 这样快照能覆盖全部操作，主那边 `match` 也是穷尽的。
//! 写帧把 `client_op_id` 放在类型里，没有它的写在反序列化时就过不去。
//!
//! 只加不减（`snapshot.json`）：新字段一律可选或带默认，新操作加变体；
//! 读的一方要容忍不认识的变体（`ut-client` 按「未知」显示，不崩）。

pub mod policy;
pub mod project;
pub mod roles;
pub mod snapshot;
pub mod stream;
pub mod types;
pub mod views;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use self::stream::{Beat, Delta, Durable, Snapshot};
use self::types::*;
use self::views::*;

// ---------------------------------------------------------------- 帧

/// 客户端 → 主。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientFrame {
    Hello(ChannelHello),
    Auth(AuthProof),
    Pair(PairRequest),
    /// 只读查询。
    Query {
        id: u64,
        query: Query,
    },
    /// 写操作；同设备同 `client_op_id` 重试拿到同一个结果，换了内容回 `client_op_reused`。
    Write {
        id: u64,
        client_op_id: ClientOpId,
        command: Command,
    },
    /// 订阅事件流：先补 `seq > after`，再发运行中条目的快照，再转实时。
    Subscribe {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<Seq>,
    },
    /// 展开 / 折上一项：只有展开的连接收这一项的增量。
    Expand {
        item: ItemId,
        expanded: bool,
    },
}

/// 主 → 客户端。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum HubFrame {
    Challenge(AuthChallenge),
    Welcome(Welcome),
    PairResult(PairResult),
    /// 握手阶段拒绝（连错主、要升级、设备已吊销），发完断开。
    Refused(HandshakeRefusal),
    Reply {
        id: u64,
        reply: Box<Reply>,
    },
    Durable(Durable),
    Delta(Delta),
    Snapshot(Snapshot),
    Beat(Beat),
    /// 游标比保留期还旧：重新 bootstrap。
    Reset,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Welcome {
    pub hub: HubInfo,
    pub device_id: DeviceId,
    pub role: DeviceRole,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Reply {
    Ok { result: QueryResult },
    Written(WriteAck),
    Error(ApiError),
}

// ---------------------------------------------------------------- 读

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "q", rename_all = "snake_case")]
pub enum Query {
    /// 快照 + 当时的 `seq`（一次同步读，内容和 seq 一致）。
    Bootstrap,
    /// 翻历史，从新到旧；我发的输入以 `kind = user` 的条目合在里面。
    ThreadItems {
        lane: LaneId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<ItemId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// 拉一条的全文（事件里只推摘要）。
    ItemGet {
        item: ItemId,
    },
    ProjectStatus {
        project: ProjectId,
    },
    OutboxGet {
        outbox: OutboxId,
    },
    /// 任务（或线程工作目录）当前的 diff。
    Diff {
        lane: LaneId,
    },
    Progress {
        lane: LaneId,
    },
    /// 从 `offset` 起分片读一个 blob（G3）：每片一条 `BlobChunk`，发端保证一条消息封成一个信封。
    BlobRead {
        blob: BlobRef,
        #[serde(default)]
        offset: u64,
    },
    /// 线程列表（含归档），从新到旧；`before` 是上一页的 `next`。
    ThreadList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<ProjectId>,
        #[serde(default)]
        archived: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    ThreadGet {
        lane: LaneId,
    },
    /// 审批卡列表；`status` 为空 = 全部。
    ApprovalList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<ApprovalStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lane: Option<LaneId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    ApprovalGet {
        approval: ApprovalId,
    },
    OutboxList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<ProjectId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<OutboxStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    TaskList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<TaskStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    TaskGet {
        task: TaskId,
    },
    ReviewList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<ReviewStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    ReviewGet {
        review: ReviewId,
    },
    /// Project event timeline. `None` selects events not assigned to a project.
    ProjectEvents {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<ProjectId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// Latest generated or on-demand today briefing.
    TodayBriefing,
    /// Read-only knowledge-base overview.
    KbOverview,
    /// Read-only knowledge-base search.
    KbSearch {
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        domain: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// 本机可见的 skills（项目级 + 用户级）和已配置的 MCP 服务器（只给名字、传输、开关）。
    SkillsList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<ProjectId>,
    },
    /// 项目列表（`archived = true` 时返回已归档项目，供设置页「已归档」恢复）。
    ProjectList {
        #[serde(default)]
        archived: bool,
    },
    /// 外部数据源（邮件、Git、插件）的配置与最近同步状态。
    SourcesStatus,
    /// 非敏感主端诊断摘要（版本、运行时长、库体积、时区、数据源概览）。
    HubDiagnostics,
    /// S3 命盘与 `self/` 复盘索引（仅本人客户端会话可见，不进知识库或工作台）。
    OwnerChart,
    /// S3 读取 `self/` 下单篇复盘/前瞻/记录（仅本人客户端会话可见）。
    OwnerSelfPage {
        path: String,
    },
    /// S3 五环视图实时聚合（办 / 读 / 参 / 觉 / 改，DESIGN §0.8）。
    FiveRingsSummary,
    /// S3 浏览器 MCP 接入与可用性摘要（不含密钥与原始命令参数）。
    BrowserMcpStatus,
    /// 主端热生效运营设置（飞书观察、Triage、外部数据源、定时任务、主端时区；不含密钥与命令路径）。
    HubSettings,
    /// 读取项目声明式 `html_file` 视图的内容（防路径穿越与符号链接逃逸，Issue #464）。
    ProjectViewContent {
        project: ProjectId,
        view_id: String,
    },
    /// 探测项目声明式 `loopback_app` 视图的本机回环健康态（仅允许 127.0.0.1 / localhost / ::1，Issue #464）。
    ProjectViewHealth {
        project: ProjectId,
        view_id: String,
    },
    /// Wave 2 魂层总览（水位、最近 dream 变动、学到的数量、今日主动推送配额）。
    SoulStatus,
    RuleCandidates,
    /// 读取「学到的」清单（可按域过滤与决定是否包含已否决条目，DESIGN §进3.2）。
    LearnedList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        domain: Option<LearningDomainView>,
        #[serde(default)]
        include_vetoed: bool,
    },
    /// 读取夜间 `dream` 历史沉淀记录（DESIGN §读1.3）。
    DreamHistory {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// Wave 3 五环后三环与生活深化聚合工作台（仅限本人客户端，DESIGN §参 / §觉 / §改 / §读5）。
    LifeWorkbench {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// 周度办事体检卡（纯指标，不含提案，DESIGN §进2.4）。
    WeeklyWorkCheckup,
    /// 读取线程当前仍在排队的非被动输入（按实际调度顺序，含完整文本供编辑/重排）。
    LaneInputs {
        lane: LaneId,
    },
    /// 读取线程最近若干轮 run（含快照引用，供逐轮回退/分叉检查点）。
    LaneRuns {
        lane: LaneId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// 只读列出节点上可导入的外部原生 CLI 会话（主人显式触发，不自动入库）。
    NodeExternalSessions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<DeviceId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<AgentId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// 列出主人已配置的「Bot 名义免批外发」目标规则（不含渠道内部 ID）。
    BotOutboundRules,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "q", rename_all = "snake_case")]
pub enum QueryResult {
    Bootstrap(Box<Bootstrap>),
    ThreadItems(ItemsPage),
    ItemGet(TimelineItem),
    ProjectStatus(ProjectStatusPage),
    OutboxGet(OutboxView),
    Diff(DiffPayload),
    Progress(ProgressView),
    BlobRead(BlobChunk),
    ThreadList(ThreadsPage),
    ThreadGet(ThreadView),
    ApprovalList(ApprovalsPage),
    ApprovalGet(ApprovalView),
    OutboxList(OutboxPage),
    TaskList(TasksPage),
    TaskGet(TaskView),
    ReviewList(ReviewsPage),
    ReviewGet(ReviewView),
    ProjectEvents(ProjectEventsReply),
    TodayBriefing(TodayBriefingReply),
    KbOverview(KbOverviewView),
    KbSearch(KbSearchReply),
    SkillsList(SkillsListReply),
    ProjectList(ProjectsPage),
    SourcesStatus(SourcesStatusReply),
    HubDiagnostics(HubDiagnosticsView),
    OwnerChart(Box<OwnerChartView>),
    OwnerSelfPage(SelfPageContentView),
    FiveRingsSummary(FiveRingsView),
    BrowserMcpStatus(BrowserMcpStatusView),
    HubSettings(Box<HubSettingsView>),
    ProjectViewContent(ProjectViewContentView),
    ProjectViewHealth(ProjectViewHealthView),
    SoulStatus(Box<SoulStatusView>),
    RuleCandidates(RuleCandidatesReply),
    LearnedList(Vec<LearnedItemView>),
    DreamHistory(Vec<DreamRunView>),
    LifeWorkbench(Box<LifeWorkbenchView>),
    WeeklyWorkCheckup(WeeklyWorkCheckupView),
    LaneInputs(LaneInputsReply),
    LaneRuns(LaneRunsReply),
    NodeExternalSessions(ExternalSessionsReply),
    BotOutboundRules(BotOutboundRulesReply),
}

/// 节点上发现的外部原生 CLI 会话列表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExternalSessionsReply {
    #[serde(default)]
    pub sessions: Vec<ExternalSessionSummary>,
}

/// 线程当前排队的输入列表。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LaneInputsReply {
    #[serde(default)]
    pub inputs: Vec<InputView>,
}

/// 线程最近若干轮 run（含快照引用）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LaneRunsReply {
    #[serde(default)]
    pub runs: Vec<RunView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Bootstrap {
    pub hub: HubInfo,
    pub seq: Seq,
    pub threads: Vec<ThreadView>,
    pub active_runs: Vec<RunView>,
    pub projects: Vec<ProjectView>,
    pub waiting: Vec<WaitingView>,
    /// 未决的卡（`pending`）。
    #[serde(default)]
    pub approvals: Vec<ApprovalView>,
    /// 没到终态的外发（未发、已批、发送中、等授权、失败、不明）。
    #[serde(default)]
    pub outbox: Vec<OutboxView>,
    /// 没结束的任务。
    #[serde(default)]
    pub tasks: Vec<TaskView>,
    /// 没结束的复核。
    #[serde(default)]
    pub reviews: Vec<ReviewView>,
    pub seat: SeatView,
    pub devices: Vec<DeviceView>,
    pub nodes: Vec<NodeView>,
    pub roles: RolesView,
    pub status: HubStatus,
    /// 所有线程当前尚未被取走的排队输入（服务端权威队列，重启/跨设备同步）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued_inputs: Vec<InputView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ItemsPage {
    pub items: Vec<TimelineItem>,
    /// 还有更早的。
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BlobChunk {
    pub blob: BlobRef,
    pub offset: u64,
    pub total: u64,
    /// base64。发端保证一条 blob 消息封成一个信封；收端接受原文最多 `STREAM_CHUNK_BYTES`。
    pub data: String,
    pub done: bool,
}

// ---------------------------------------------------------------- 写

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    /// 开线程；`project` 为空 = 不属于项目。
    ThreadCreate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<ProjectId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<RoleName>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<AgentSpec>,
        /// 工作目录；空 = 项目第一个目录。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workdir: Option<String>,
        /// 这条线程自己的 git 分支（空 = 不切分支，用工作目录当前分支）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        /// 在节点上为这条线程开独立 worktree（同仓库并行不互相踩）。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        worktree: bool,
    },
    /// 发消息。run 进行中按能力插话，插不进排到下一轮。
    /// 席位 `blocked` 时发往席位 lane 回 `unavailable`（主对话可读不可写）；`vacant` / `draining` 照收排队。
    ThreadSend {
        lane: LaneId,
        text: String,
        #[serde(default)]
        attachments: Vec<BlobRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<SendMode>,
    },
    ThreadUpdate {
        lane: LaneId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pinned: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        archived: Option<bool>,
    },
    /// 当场换 agent，只对这条线程生效；`agent` 为空 = 回到角色默认。
    ThreadSetAgent {
        lane: LaneId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<AgentSpec>,
    },
    /// 压缩线程上下文（节点上活着的会话执行 ACP `session/compact` 或 `/compact`）；
    /// 线程没有活会话回 `unavailable`。
    ThreadCompact {
        lane: LaneId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<String>,
    },
    /// 结构化交接（S21）：按代码拼的摘要开一条同项目、同目录、同 agent 的新线程，回 `thread_created`。
    ThreadHandoff {
        lane: LaneId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// 停这一轮（ACP `session/cancel`），线程留着能接着说。
    RunStop {
        lane: LaneId,
    },
    /// 有副作用被打断的 run，我说「继续」。
    RunResume {
        lane: LaneId,
    },
    InputWithdraw {
        input: InputId,
    },
    /// 原地修改一条仍在排队（`received`）的输入正文。
    InputEdit {
        input: InputId,
        text: String,
    },
    /// 调整线程排队输入的顺序（`delta < 0` 上移、`delta > 0` 下移）。
    InputReorder {
        lane: LaneId,
        input: InputId,
        delta: i32,
    },
    /// 将排队输入提权为即时插话（`steer`）或停本轮并立即运行（`stop_and_run`）。
    InputPromote {
        input: InputId,
        mode: SendMode,
    },
    /// 显式暂停或恢复线程的待发队列。
    LaneQueueSetPaused {
        lane: LaneId,
        paused: bool,
    },
    /// 非破坏性回退线程到指定 `run` 检查点（软隐藏该轮之后的条目，可选同步还原工作区 `refs/ut/snap` 快照）。
    ThreadRewind {
        lane: LaneId,
        run: RunId,
        #[serde(default)]
        restore_files: bool,
    },
    /// 从当前线程（或指定 `run` 检查点）分叉出一条新线程（可选创建独立 worktree）。
    ThreadFork {
        lane: LaneId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<RunId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default)]
        worktree: bool,
    },
    TaskCancel {
        task: TaskId,
    },
    /// 回答审批、看一眼、问我、复核卡。要带当前 `draft_version`，过期回 `conflict`。
    ApprovalDecide {
        approval: ApprovalId,
        draft_version: u32,
        decision: Decision,
    },
    /// 改稿：同一行原地升版（`draft_version` 加一、写 `outbox_revisions`、重算哈希、清预检）；
    /// 已批的回到 `queued_unsent`，绑定的审批卡原地升版、要重新批，旧版本上的点击不生效。
    /// 可选同步更新飞书卡片结构（`feishu_card`）与受控真 `@人` 名单（`mentions`）；省略则保持原值。
    OutboxEdit {
        outbox: OutboxId,
        draft_version: u32,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feishu_card: Option<Box<views::FeishuCardSpec>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mentions: Option<Vec<String>>,
    },
    OutboxPreflight {
        outbox: OutboxId,
        draft_version: u32,
    },
    /// 发件箱内联 AI 改稿：由 `draft` 角色按指令改写正文，原地升版并清空既有批准与预检。
    OutboxAiRevise {
        outbox: OutboxId,
        draft_version: u32,
        instruction: String,
    },
    /// 从历史修订版本一键恢复为新版草稿（递增 `draft_version`、重算哈希锁、作废旧审批卡）。
    OutboxRestoreRevision {
        outbox: OutboxId,
        draft_version: u32,
        restore_version: u32,
    },
    /// 允许手动重试的状态由 [`policy::outbox_retryable`] 唯一定义（`failed | expired | awaiting_auth | unknown`；
    /// `unknown` 绝不自动重发，仅允许用户核实卡片上「可能已发出」提示后手动重试）。
    /// 客户端必须携带当前确认过的 `draft_version`；旧客户端不带（`None`）时主侧按拒绝处理。
    /// 要确认的行只有当前版已获批才能重试（没批的过期行先改稿，开新卡）；`unknown` 的重试必须带
    /// `confirm_maybe_sent = true`（本人核实过「可能已发出」），缺省 `false` 时主侧拒绝。
    OutboxRetry {
        outbox: OutboxId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draft_version: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confirm_maybe_sent: Option<bool>,
    },
    /// 删除/丢弃一条尚未发出的发件箱草稿（`queued_unsent | approved | awaiting_auth | failed | expired | unknown | invalidated`）：
    /// 置为 `rejected` 并同步关闭其绑定的待决审批卡；已发出或发送中的返回 `conflict`，已为 `rejected` 时幂等返回 `done`。
    OutboxDiscard {
        outbox: OutboxId,
    },
    /// 把一个目录加成项目；目录在哪台节点上由 `node` 指。`name`/`group`/`summary` 可选覆盖默认推导。
    ProjectAdd {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<DeviceId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// 设置或清除项目分组（`group` 为 `None` 或空白串时清除分组）。
    ProjectGroupSet {
        project: ProjectId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<String>,
    },
    ProjectPatrolNow {
        project: ProjectId,
    },
    /// 点一键动作；输出进一条新线程，回执里给它的 lane。
    ActionRun {
        project: ProjectId,
        action: ActionId,
    },
    /// 立即触发一次项目级长运行机制（如定时巡检脚本）。
    ProjectAutomationRun {
        project: ProjectId,
        automation_id: String,
    },
    /// 暂停或恢复项目级长运行机制。
    ProjectAutomationToggle {
        project: ProjectId,
        automation_id: String,
        enabled: bool,
    },
    DeviceRename {
        device: DeviceId,
        name: String,
    },
    /// 删立刻生效：当场断通道、排队输入作废、它发起的 run 停掉。
    DeviceRemove {
        device: DeviceId,
    },
    /// 本设备登记或清除手机推送令牌（FCM，12 §5.2；`token: None` 兼作探测 `fcm_enabled` 与清除令牌）。
    /// 令牌仅用于当前已认证设备，绝不进 `client_ops`、数据库明文或日志。
    DevicePushTokenSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
    },
    /// 生成配对邀请。明文链接只在这一次回执里出现，不持久化：`client_ops` 只存
    /// `invite_already_issued`，同一个 `client_op_id` 重试拿到的是它（请重新生成），不是原链接。
    PairInvite {
        role: DeviceRole,
    },
    /// 节点设置，整份覆盖：两项都按这次的值写，空 = 不限 / 不接席位。
    /// 只改一项时客户端先读 `NodeView` 把另一项原样带上；不存在「空 = 不改」。
    NodeSettings {
        device: DeviceId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_parallel: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seat_rank: Option<u32>,
    },
    /// 分片上传（截图粘贴、拖文件）。按 sha256 幂等。
    BlobPut {
        sha256: String,
        offset: u64,
        total: u64,
        data: String,
    },
    /// Set the user-maintained project definition.
    ProjectDefinitionSet {
        project: ProjectId,
        summary: String,
    },
    /// Add a user-authored project timeline note.
    ProjectNoteAdd {
        project: ProjectId,
        text: String,
        category: ProjectEventCategory,
    },
    /// Assign an unassigned event to a project.
    MiscEventAssign {
        event_id: String,
        project: ProjectId,
    },
    /// Dismiss an unassigned event as belonging to no project (hides it from the unassigned list
    /// without deleting the underlying ledger record).
    MiscEventDismiss {
        event_id: String,
    },
    /// Regenerate and persist the current briefing.
    BriefingRefresh,
    /// Resolve or dismiss a tracked event (e.g. mark a deadline mail as done/dropped).
    EventResolve {
        event_id: i64,
        /// `done` | `dropped` | `seen`
        state: String,
    },
    /// Promote a tracked event (such as a contract review email) into a new Project and link its
    /// thread/timeline records.
    EventPromoteProject {
        event_id: i64,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<String>,
    },
    /// 归档或恢复归档项目（`archived = true` 隐藏于侧栏，可在设置「已归档」恢复）。
    ProjectArchive {
        project: ProjectId,
        archived: bool,
    },
    /// 置顶或取消置顶项目（置顶项目显示在侧栏顶部，且在「仅看活跃」筛选下保持可见）。
    ProjectPin {
        project: ProjectId,
        pinned: bool,
    },
    /// 立即触发一次外部数据源同步（`only` 可选：`mail` | `git` | `plugins`）。
    SourcesSync {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        only: Option<String>,
    },
    /// 保存本人出生信息到 `agent-home/self.yaml` 并重算命盘（仅本人客户端，不进日志/KB/工作台）。
    OwnerSelfProfileSave {
        /// 公历出生日期 `YYYY-MM-DD`。
        birth_date: String,
        /// 出生时间 `HH:MM`。
        birth_time: String,
        /// 性别（`male` | `female`）。
        gender: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        place: Option<String>,
    },
    /// 热更新主端运营设置（落盘 `hub.yaml` / `sources.yaml` 并立即生效，无需重启 `ut-hub`）。
    HubSettingsUpdate {
        patch: Box<HubSettingsPatch>,
    },
    /// 启停一条全局定时任务（`jobs.yaml` 并立即同步 `timers`）。
    JobToggle {
        name: String,
        enabled: bool,
    },
    /// 立即运行一次全局定时任务（按 `jobs.yaml` 投递 `timer` 输入，幂等去重）。
    JobRunNow {
        name: String,
    },
    /// 热更新单条 `roles.yaml` 角色映射（保持 `LensRead` / `Dream` 锁定主端节点等安全护栏）。
    RoleBindingUpdate {
        role: RoleName,
        /// 智能体 ID（如 `agy`、`claude-agent-acp`）或 `other_than_producer`（仅 `Review` 支持）。
        agent: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// 目标节点策略：`seat` | `any` | `hub`（空 = 回到角色默认）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<String>,
    },
    /// 本人切换常态 / 省心水位（仅本人客户端或私聊可切，DESIGN §寸6）。
    WaterLevelSet {
        rest: bool,
    },
    /// 暂缓一张「等你」审批卡（今晚 / 明早 / 下周一，DESIGN §触1.1）。
    WaitingSnooze {
        approval: ApprovalId,
        preset: SnoozePresetKind,
    },
    /// 上报前台在场心跳与正在查看的实体引用（用于分寸总闸门在场抑制，DESIGN §触1.1）。
    PresenceHeartbeat {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        viewing_ref: Option<String>,
    },
    /// 只由本人客户端决定是否修改同步给各节点的长期规则。
    RuleDecision {
        id: String,
        decision: views::RuleDecision,
    },
    /// 按编号回滚一次夜间 `dream` 记忆改动（若本人之后手改过文件则拒绝覆盖，DESIGN §读1.3）。
    DreamRollback {
        run_id: String,
    },
    /// 本人显式遗忘一条记忆（无 20% 上限，原文归档至 `.archive/` 或 `self/.archive/`，DESIGN §读1.3）。
    MemoryForget {
        path: String,
        line: String,
        #[serde(default)]
        reason: String,
    },
    /// 本人否决一条「学到的」偏好/示例（立即停用并永久记入 `dismissals`，DESIGN §进3.2）。
    LearnedVeto {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Wave 3：内置确定性六爻起卦并写入冻结解读账本（仅限本人，DESIGN §参1）。
    ReadingCastLiuyao {
        question: String,
        /// `time` | `numbers` | `coins`
        method: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        numbers: Option<Vec<u32>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coins: Option<Vec<u8>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        matter_id: Option<String>,
    },
    /// Wave 3：对冻结的单门解读追加回看体感与本人原话（DESIGN §参1）。
    ReadingRevisit {
        id: String,
        feeling: RevisitFeelingView,
        owner_words: String,
    },
    /// Wave 3：写入冻结的多视角互参账本（DESIGN §参2）。
    CrosscheckCreate {
        kind: String,
        question: String,
        sources: CrosscheckSourcesView,
        #[serde(default)]
        agreements: String,
        #[serde(default)]
        divergences: String,
        #[serde(default)]
        blind_spots: String,
        #[serde(default)]
        suggestion: String,
    },
    /// Wave 3：对冻结互参记录追加回看体感与本人原话（DESIGN §参2）。
    CrosscheckRevisit {
        id: String,
        feeling: RevisitFeelingView,
        owner_words: String,
    },
    /// Wave 3：写入冻结月/周/日前瞻（月/周 ≤ 3 条，日 ≤ 1 条，DESIGN §觉2 / §寸1）。
    OutlookCreate {
        horizon: OutlookHorizonView,
        period: String,
        #[serde(default)]
        intention_words: String,
        items: Vec<OutlookItemView>,
        #[serde(default)]
        reading_ids: Vec<String>,
    },
    /// Wave 3：对冻结前瞻条目追加回看（DESIGN §觉2）。
    OutlookRevisit {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item_index: Option<u32>,
        feeling: RevisitFeelingView,
        owner_words: String,
    },
    /// Wave 3：创建或提交本人个人复盘（DESIGN §觉4）。
    PersonalReviewSubmit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        kind: PersonalReviewKindView,
        period: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draft_facts: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_reflection: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<PersonalReviewStatusView>,
    },
    /// Wave 3：新建或调整习气/节律条目（耗 / 养，认可 / 放下 / 对不上，DESIGN §改1 / §寸4）。
    SelfItemSave {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        kind: SelfItemKindView,
        polarity: SelfItemPolarityView,
        title: String,
        #[serde(default)]
        detail: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<SelfItemStatusView>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_words: Option<String>,
    },
    /// Wave 3：记录一条「谁先看见」（本人连续 3 次先看见自动进入「送一程」，DESIGN §寸3）。
    NoticingRecord {
        self_item_id: String,
        first_by_owner: bool,
        #[serde(default)]
        prompted: bool,
        /// 本条是否为带新事实的证据（`first_by_owner == false` 时默认不重置 180 天淡化计时，DESIGN §寸4）。
        #[serde(default)]
        has_new_facts: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_words: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ref_note: Option<String>,
    },
    /// Wave 3：3 秒随手记（仅限本人，不落客户端缓存盘，DESIGN §读5.3）。
    LifeNoteAdd {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        domain: Option<LearningDomainView>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        surface: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        matter_id: Option<String>,
    },
    /// Wave 3：身体档案录入（与 `self/` 同级隔离，DESIGN §读5.2）。
    BodyEntryAdd {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        date: Option<String>,
        kind: BodyEntryKindView,
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sleep_minutes: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        energy_level: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        steps: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// 释放线程在节点上的活 ACP 进程（保留 `session_ref`），便于用户在原生 CLI / 内置终端安全接管。
    ThreadRelease {
        lane: LaneId,
    },
    /// 主人显式导入一条节点上已有的外部原生 CLI 会话为新线程（后续发消息直接续接该 session）。
    ThreadAttachSession {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<ProjectId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        agent: AgentSpec,
        session_ref: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workdir: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<DeviceId>,
    },
    /// 在设置页新增一条「Bot 名义免批外发」目标规则（仅配对的主人设备可调，Agent 不可写）。
    BotOutboundRuleAdd {
        channel: ChannelKind,
        /// 可读目标名（飞书群名/人名、邮箱地址或 `owner/repo`）。
        target: String,
    },
    /// 启停一条「Bot 名义免批外发」目标规则。
    BotOutboundRuleToggle {
        rule_id: String,
        enabled: bool,
    },
    /// 删除一条「Bot 名义免批外发」目标规则。
    BotOutboundRuleDelete {
        rule_id: String,
    },
}

/// 对一张卡的回答。卡上给了哪些选项，就只能答哪些。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    /// 批准；`text` 非空 = 改稿后批（等于先 `OutboxEdit` 再批，版本加一）。
    Approve {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    /// 批准本次外发，同时将该目标加入「Bot 免批白名单」（仅限 `Identity::Bot` 外发卡；`Identity::Owner` 卡拒绝）。
    ApproveAndAllowBot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    Reject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// 选卡上的某个选项（看一眼的「允许本次」「本任务允许同类」等）。
    Choose {
        option: String,
    },
    /// 回答 agent 的问题。
    Reply {
        text: String,
    },
    Ack,
}

impl Decision {
    /// 是否为批准类决策（`Approve` 或 `ApproveAndAllowBot`）。
    pub fn is_approve(&self) -> bool {
        matches!(self, Self::Approve { .. } | Self::ApproveAndAllowBot { .. })
    }

    /// 若为批准且带改稿正文，返回该正文。
    pub fn approve_text(&self) -> Option<&str> {
        match self {
            Self::Approve { text } | Self::ApproveAndAllowBot { text } => text.as_deref(),
            _ => None,
        }
    }

    /// 是否附带「此后以 Bot 直发此目标」放宽意图。
    pub fn allows_future_bot(&self) -> bool {
        matches!(self, Self::ApproveAndAllowBot { .. })
    }
}

/// 写的回执：`seq` 是这次写入对应的序号，客户端追到它再去掉乐观层。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WriteAck {
    pub seq: Seq,
    pub result: WriteResult,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WriteResult {
    Done,
    ThreadCreated {
        lane: LaneId,
    },
    InputQueued {
        input: InputId,
        /// 插进了正在跑的一轮；false = 下一轮带上。
        interjected: bool,
    },
    Preflight(Preflight),
    OutboxRevised {
        outbox: OutboxId,
        draft_version: u32,
    },
    ActionStarted {
        lane: LaneId,
    },
    ProjectAdded {
        project: ProjectId,
    },
    Invite {
        /// 配对链接，一次性密钥在 `#` 后面；10 分钟过期，用一次失效。不进 `client_ops`。
        link: SecretToken,
        expires_at: TsMs,
    },
    /// 重试 `PairInvite` 时的回执：邀请已签发过，明文没留，请重新生成。
    InviteAlreadyIssued {
        expires_at: TsMs,
    },
    BlobStored {
        blob: BlobRef,
        complete: bool,
    },
    /// `Command::SourcesSync` 完成后的最新数据源状态快照。
    SourcesSynced(SourcesStatusReply),
    /// `Command::OwnerSelfProfileSave` 保存并重算后的命盘结果。
    OwnerChart(Box<OwnerChartView>),
    /// `Command::HubSettingsUpdate` / `Command::JobToggle` 后的最新主端设置快照。
    HubSettings(Box<HubSettingsView>),
    /// `Command::RoleBindingUpdate` 后的最新角色映射快照。
    Roles(Box<RolesView>),
    /// `Command::WaterLevelSet` 后的最新水位。
    WaterLevelUpdated(WaterLevelView),
    /// `Command::WaitingSnooze` 后的恢复提醒时间。
    WaitingSnoozed {
        approval: ApprovalId,
        until_ms: TsMs,
    },
    /// `Command::PresenceHeartbeat` 确认。
    PresenceAck,
    /// `Command::DreamRollback` 产生的回滚提交哈希。
    DreamRolledBack {
        run_id: String,
        commits: Vec<String>,
    },
    /// `Command::MemoryForget` 产生的归档路径。
    MemoryForgotten {
        path: String,
        archive_path: String,
    },
    /// `Command::LearnedVeto` 确认。
    LearnedVetoed {
        id: String,
    },
    /// Wave 3 写回执（均用命名字段包装，避免内嵌视图的 `kind` 字段与外层 `#[serde(tag = "kind")]` 冲突）。
    ReadingCreated {
        reading: Box<ReadingView>,
        cast: Box<LiuyaoCastView>,
    },
    ReadingRevisited {
        reading: Box<ReadingView>,
    },
    CrosscheckCreated {
        crosscheck: Box<CrosscheckView>,
    },
    CrosscheckRevisited {
        crosscheck: Box<CrosscheckView>,
    },
    OutlookCreated {
        outlook: Box<OutlookView>,
    },
    OutlookRevisited {
        outlook: Box<OutlookView>,
    },
    PersonalReviewSaved {
        review: Box<PersonalReviewView>,
    },
    SelfItemSaved {
        item: Box<SelfItemView>,
    },
    NoticingRecorded {
        noticing: Box<NoticingView>,
        item_status: SelfItemStatusView,
    },
    LifeNoteAdded {
        note: Box<LifeNoteView>,
    },
    BodyEntryAdded {
        entry: Box<BodyEntryView>,
    },
    /// `Command::DevicePushTokenSet` 回执（不回显令牌原文）。
    DevicePushTokenUpdated {
        fcm_enabled: bool,
        registered: bool,
    },
    /// `Command::ThreadRewind` 回执（含回退前自动备份快照引用与软隐藏条目数）。
    ThreadRewound {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backup_ref: Option<String>,
        truncated_items: u32,
    },
    /// `Command::BotOutboundRule*` 变更后的最新 Bot 免批白名单快照。
    BotOutboundRules(BotOutboundRulesReply),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    NotFound,
    /// 乐观锁冲突，`latest` 带最新内容。
    Conflict,
    /// 同一个 `client_op_id` 换了内容。
    ClientOpReused,
    /// 这个角色做不了（如 `node` 批审批）。
    Forbidden,
    /// 协议太旧，要升级。
    Upgrade,
    /// 连的不是缓存里那个主（G5）。
    WrongHub,
    Unavailable,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<EntityView>,
}
