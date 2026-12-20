//! 实体视图：bootstrap 快照和持久事件里「这个实体现在长这样」（§触6.4）。
//!
//! 视图由主的同一组视图函数算出，事件和查询返回的是同一个形状。

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::project::ActionNodeSel;
use super::roles::RoleBinding;
use super::types::*;

/// 实体类型，用在删除事件和引用里。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    Thread,
    Run,
    Input,
    Item,
    Approval,
    Outbox,
    Task,
    Project,
    Seat,
    Device,
    Node,
    Waiting,
    Progress,
    Review,
}

/// 跨实体引用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntityRef {
    pub entity: EntityKind,
    pub id: String,
}

/// 持久事件和查询里带的实体内容，按 `entity` 区分。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "entity", rename_all = "snake_case")]
pub enum EntityView {
    Thread(ThreadView),
    Run(RunView),
    Input(InputView),
    Item(TimelineItem),
    Approval(ApprovalView),
    Outbox(OutboxView),
    Task(TaskView),
    Project(ProjectView),
    Seat(SeatView),
    Device(DeviceView),
    Node(NodeView),
    Waiting(WaitingView),
    Progress(ProgressView),
    Review(ReviewView),
}

// ---------------------------------------------------------------- 线程、run、输入

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadKind {
    /// 主对话 `console:main`。
    Main,
    /// 我开的一般线程。
    General,
    /// 任务 lane。
    Task,
    /// 一键动作的输出线程。
    Action,
    /// 飞书私聊 / 群的镜像（先只读）。
    Feishu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    Idle,
    Queued,
    Running,
    /// 有等待点（看一眼、问我）。
    Waiting,
    /// 主重启时有副作用的 run 被打断，等我说继续。
    Interrupted,
    Archived,
}

/// Only explicit delegation creates lineage; ordinary threads omit it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadRelation {
    Delegate,
}

/// Direct children only. An idle lane with no known outcome is not a success.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ChildrenSummary {
    pub total: u32,
    pub queued: u32,
    pub running: u32,
    pub waiting: u32,
    pub interrupted: u32,
    pub done: u32,
    pub failed: u32,
    pub stopped: u32,
    pub cancelled: u32,
    pub idle: u32,
}

impl ChildrenSummary {
    pub fn active(&self) -> u32 {
        self.queued + self.running + self.waiting
    }
}

/// 线程在哪台机器、哪个目录干活。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkdirView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<DeviceId>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// 是自动开的 worktree（§4.6）。
    #[serde(default)]
    pub worktree: bool,
}

/// 线程 = lane（一条线程一条 lane，一一对应，不另设 thread id）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relation: Option<ThreadRelation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_lane: Option<LaneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub children_summary: Option<ChildrenSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_status: Option<RunStatus>,
    /// Bootstrap omits terminal tasks, so the thread also carries their actual outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegate_status: Option<TaskStatus>,
    /// Agent recorded on the most recent delegated run, not the current role default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegate_agent: Option<AgentSpec>,
    pub id: LaneId,
    pub kind: ThreadKind,
    pub domain: Domain,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    pub role: RoleName,
    /// 我当场换的 agent，只对这条线程生效。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_override: Option<AgentSpec>,
    pub status: ThreadStatus,
    #[serde(default)]
    pub pinned: bool,
    pub created_at: TsMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_item_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<TaskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<WorkdirView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_run: Option<RunId>,
    /// 排着没被读到的输入数。
    #[serde(default)]
    pub queued_inputs: u32,
    /// 上下文已用 token（agent 的 ACP `usage_update.used`；不报的 agent 为空）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_used: Option<u64>,
    /// 上下文窗口上限（`usage_update.size`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_size: Option<u64>,
    /// agent 最近一次公布的斜杠命令（`available_commands_update`，不带 `/`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_commands: Vec<String>,
    /// 线程待发队列是否处于暂停状态（手动停本轮后自动暂停，等确认继续发送）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queue_paused: bool,
    /// 最近一次未回退的外部 agent session id（用于原生 CLI 逃生舱 `--resume` 接管）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_ref: Option<String>,
    /// 持有上述 `session_ref` 的节点设备 id。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_node: Option<DeviceId>,
    /// 上述 `session_ref` 对应的 agent id（`agy` / `claude` / `codex` 等）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_agent: Option<AgentId>,
    /// 该 session 实际运行的工作目录（对 worktree 线程为真实的 worktree 路径）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_cwd: Option<String>,
}

/// 节点上发现的外部原生 CLI 会话摘要（只读扫描且已脱敏，供主人按需导入接管）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExternalSessionSummary {
    pub agent: AgentId,
    pub session_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<TsMs>,
    /// 发现来源（如 `claude_jsonl` / `codex_jsonl` / `acp_list`）。
    pub source: String,
    /// 所属节点（主填充）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<DeviceId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Starting,
    Running,
    Done,
    Failed,
    /// 我停的（ACP `session/cancel`）。
    Stopped,
    /// 主重启时有副作用，不自动重跑。
    Interrupted,
    /// 席位 epoch 变了，这一轮的后续写不再认。
    Fenced,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunView {
    pub id: RunId,
    pub lane: LaneId,
    pub status: RunStatus,
    pub origin: Origin,
    /// The configuration requested when this run was created. `agent` remains as a
    /// compatibility alias for older clients.
    pub agent: AgentSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_agent: Option<AgentSpec>,
    /// The configuration the node confirmed as applied, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_agent: Option<AgentSpec>,
    /// `applied`, `pending`, or `rejected` when the node reported configuration state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_agent_status: Option<String>,
    /// Where the effective configuration came from (for example `acp_confirmed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_agent_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<DeviceId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<Epoch>,
    pub attempt: Attempt,
    pub started_at: TsMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    /// D22：这一轮的 agent 关不掉原生工具（agy、pi 跑轻活），界面标「原生工具未关」。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native_tools_unrestricted: bool,
    /// 本轮结束时的本地快照 ref（`refs/ut/snap/...`），用于一键回退与分叉。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_ref: Option<String>,
    /// 本轮快照对应的 commit SHA。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_commit: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InputStatus {
    Received,
    Processing,
    Done,
    Failed,
    Dropped,
    /// 我撤回了。
    Withdrawn,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InputView {
    pub id: InputId,
    pub lane: LaneId,
    pub origin: Origin,
    pub status: InputStatus,
    pub ts: TsMs,
    /// 开头一段，给排队条看。
    pub preview: String,
    /// 插话：`Some(false)` = 插不进，「下一轮带上」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interject_applied: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// 完整原文（排队态供客户端撤回/编辑用，不受 120 字 `preview` 截断）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// 发送模式（`queue` 表示不打断当前轮，仅在结束后顺序执行）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SendMode>,
    /// 随输入附带的附件 blob 引用。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<BlobRef>,
}

// ---------------------------------------------------------------- 时间线

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// 我（或其他来源）发进来的一条输入；`ThreadItems` 把 `inputs` 和 `run_items` 按时间合在一起。
    User,
    Assistant,
    Thought,
    Tool,
    Plan,
    /// 通知：不拦人、不用我答（§触1.1）。
    Notice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    Streaming,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileLocation {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffFileStat {
    pub path: String,
    pub added: u32,
    pub removed: u32,
}

/// 统一 diff。事件里只带统计，点开再拉全文（`TaskDiff`、`ItemGet`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffPayload {
    pub files: Vec<DiffFileStat>,
    /// 统一 diff 文本；太大时为空，全文在 `blob`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<BlobRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ToolCallView {
    pub title: String,
    /// ACP 的 tool kind（read、edit、execute …），未知照原样。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_summary: Option<String>,
    #[serde(default)]
    pub locations: Vec<FileLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<DiffPayload>,
}

/// 一条时间线条目。正文进表前已打码；超过 16 KB 只给预览，`ItemGet` 拉全文。
///
/// `kind = user` 的条目来自 `inputs`：`id` 是 `in:<input id>`，`input` 指回那条输入，
/// `origin` 说明是谁发的（我、定时、他人），`attachments` 是附件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TimelineItem {
    pub id: ItemId,
    pub lane: LaneId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    pub kind: ItemKind,
    pub status: ItemStatus,
    pub ts: TsMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<TsMs>,
    /// 这段是谁干的（兜底期标出来，12 §4.2）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<AgentSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<ToolCallView>,
    /// 输入条目：来源。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// 输入条目：对应的 `inputs` 行。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<InputId>,
    #[serde(default)]
    pub attachments: Vec<BlobRef>,
    /// 关联子线程（例如委派子任务完工/失败/待确认被动回流到父线程时的目标 lane）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_lane: Option<LaneId>,
    /// 关联子线程当时的状态标签（`done` | `failed` | `interrupted` | `waiting`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_status: Option<String>,
}

// ---------------------------------------------------------------- 审批与发件箱

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    /// 外发确认：以我名义的是底线 1 的审批卡；以机器人名义且要先确认的也走这里。
    Send,
    /// 看一眼：agent 自己来问的权限请求。
    Glance,
    /// agent 问我一个问题。
    Ask,
    /// 计划类审批，批了往原 lane 投事件。
    Plan,
    /// 兜底复核结论，要我看一眼。
    Review,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Rejected,
    Expired,
    /// 同一来源有了新稿。
    Superseded,
    /// 我已亲自回复、触发消息被撤回。
    Invalidated,
    /// 节点或 agent 进程重启，等待点作废（§办3.3）。
    Voided,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalOptionKind {
    Approve,
    Reject,
    AllowOnce,
    /// 本任务允许同类：记在节点这次 session 上，不转给 agent 当规则。
    AllowClassInTask,
    Reply,
    Ack,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalOption {
    pub id: String,
    pub label: String,
    pub kind: ApprovalOptionKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalView {
    pub id: ApprovalId,
    pub kind: ApprovalKind,
    pub status: ApprovalStatus,
    pub origin_lane: LaneId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<TaskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbox_id: Option<OutboxId>,
    /// `kind = send` 时以谁的名义发；卡上标明身份（README Q8）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_id: Option<ReviewId>,
    /// 席位切走后仍可答的卡：答案作为新输入进新 session，不回旧 session（seat-state-machine.md §5）。
    #[serde(default)]
    pub forwarded: bool,
    /// 乐观锁：决定必须带上当前版本，过期版本的点击不生效。
    pub draft_version: u32,
    pub created_at: TsMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<TsMs>,
    pub title: String,
    /// 要批的命令、路径、参数，完整不截断；客户端折叠显示。
    pub detail: String,
    pub options: Vec<ApprovalOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<TsMs>,
    /// 在哪批的：`desktop`、`android`、`feishu`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_via: Option<String>,
    /// ACP 等待点回答的投递状态。普通审批没有此字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_delivery_status: Option<String>,
    /// ACP 回答未送达时的人可读原因。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_delivery_error: Option<String>,
}

/// 外发渠道（与 `ut-project.yaml` 的 `channel.kind` 同名）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    FeishuChat,
    FeishuDm,
    Email,
    GithubComment,
    GitlabComment,
}

/// 以谁的名义发。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Identity {
    /// 以我名义：一律过审批卡（底线 1）。
    Owner,
    /// 机器人名义：默认也先确认，项目可改成直接发。
    Bot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutboxStatus {
    /// 已排队、还没发出；`untread.send` 返回的就是它（12 §3.3）。
    QueuedUnsent,
    /// 批了，等发送器取。
    Approved,
    Rejected,
    Sending,
    Sent,
    Failed,
    /// 授权过期或缺失，什么都没发；恢复后用原行原哈希补发一次。
    AwaitingAuth,
    /// 到了 `send_by` 还没发出。
    Expired,
    /// 发了但不知道成没成；绝不自动重发。
    Unknown,
    /// 我已在原处亲自回复、触发消息撤回。
    Invalidated,
}

/// 发给谁。只给显示名，内部 ID（`oc_`、`ou_`）不出主（§6 验收 2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TargetView {
    pub display: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreflightCheck {
    /// `target_resolved`、`identity_ready`、`content_safe`、`dry_run` …
    pub name: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// 预检（dry-run）结果；只对 `content_hash` 那一版有效。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Preflight {
    pub ok: bool,
    pub at: TsMs,
    pub content_hash: String,
    pub checks: Vec<PreflightCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeliveryError {
    pub reason: String,
    /// 去哪修：如 `settings:connectors`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_hint: Option<String>,
}

/// 飞书结构化卡片的一个键值字段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FeishuCardField {
    pub label: String,
    pub value: String,
}

/// 飞书 Card 2.0 顶部/中段的多列指标卡条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FeishuCardMetric {
    pub label: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<String>,
}

/// 飞书 Card 2.0 分组 Markdown 内容块（可带小标题与语义底色）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FeishuCardSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub markdown: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<String>,
}

/// 飞书结构化卡片的动作按钮描述（`url` 仅允许 `https://` / `http://`，发往飞书映射为 Card 2.0 `open_url`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FeishuCardAction {
    pub label: String,
    #[serde(default)]
    pub primary: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// 飞书结构化卡片元数据（仅飞书渠道使用，自动参与 `outbox_preimage_v2` 哈希锁）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct FeishuCardSpec {
    pub header: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metrics: Vec<FeishuCardMetric>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FeishuCardField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<FeishuCardSection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<FeishuCardAction>,
}

/// 外发的附加信息，和正文一起进 `content_hash`（`policy::outbox_preimage`）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct OutboxMeta {
    /// 邮件主题。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// 抄送，显示名。
    #[serde(default)]
    pub cc: Vec<String>,
    /// 回复哪条（群消息、邮件、评论）；内部定位，不显示给人。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// 飞书结构化卡片元数据（仅飞书渠道使用；`None` 时跳过序列化以保持既有哈希字节一致）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feishu_card: Option<Box<FeishuCardSpec>>,
    /// 飞书受控真 `@人` 提醒名单（仅放人类显示名，禁止内部 ID 与 `@all`；实发时由 `ut-hub` 安全映射为 `<at id="ou_xxx">`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<String>,
}

/// 发件箱历史修订版本快照（`outbox_revisions` 表，支持活页回看与一键恢复）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutboxRevisionView {
    pub draft_version: u32,
    pub text: String,
    pub content_hash: String,
    pub by_kind: String,
    pub ts: TsMs,
}

/// 一条外发。`OutboxEdit` 在同一行原地升版：`draft_version` 加一、重算 `content_hash`、
/// 清掉预检和 `send_by`；已批的回到 `queued_unsent`。审批卡换一张新卡（新的 approval id，不带旧卡的过期时间），
/// 旧卡标 `superseded`，旧卡上的点击不生效：一个 approval id 只对应一版文本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutboxView {
    pub id: OutboxId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    pub origin_lane: LaneId,
    pub origin: Origin,
    pub channel: ChannelKind,
    pub target: TargetView,
    pub identity: Identity,
    pub text: String,
    #[serde(default)]
    pub meta: OutboxMeta,
    pub draft_version: u32,
    /// `sha256(policy::outbox_preimage(identity, channel, target, meta, text))`；批准锁的就是它，发出的必须等于它。
    pub content_hash: String,
    pub status: OutboxStatus,
    pub confirm_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preflight: Option<Preflight>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<ApprovalId>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_by: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<DeliveryError>,
    /// 最近修订快照（倒序，最多 20 条）；用于活页对比与一键恢复为新版草稿。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revisions: Vec<OutboxRevisionView>,
    pub created_at: TsMs,
    pub updated_at: TsMs,
}

// ---------------------------------------------------------------- 任务、复核、进度

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    Running,
    /// 等我（看一眼、问我）。
    Waiting,
    /// 等这台机器。
    WaitingNode,
    /// 卡住、等待点作废、续接不上，进「等你」。
    NeedsYou,
    Done,
    Failed,
    Cancelled,
}

/// 一段执行：哪个 agent 在哪台机器上干了 `base..head`（12 §4.2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExecSegment {
    pub agent: AgentSpec,
    pub node: DeviceId,
    pub slot: AgentSlot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<Epoch>,
    pub attempt: Attempt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<CommitRange>,
    pub started_at: TsMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<TsMs>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relation: Option<ThreadRelation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_lane: Option<LaneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub children_summary: Option<ChildrenSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task: Option<TaskId>,
    pub id: TaskId,
    pub lane: LaneId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_lane: Option<LaneId>,
    pub goal: String,
    pub status: TaskStatus,
    pub attempt: Attempt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<DeviceId>,
    pub agent: AgentSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<WorkdirView>,
    #[serde(default)]
    pub segments: Vec<ExecSegment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_id: Option<ReviewId>,
    pub created_at: TsMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    Pending,
    Running,
    /// agy 又没容量：暂停等它，不触发兜底（12 §4.2）。
    Paused,
    Done,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Ok,
    Issues,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewView {
    pub id: ReviewId,
    /// 进入兜底那次交接；一个兜底期、一条 lane、一个仓库一条复核。
    pub handoff_id: HandoffId,
    /// 兜底期里在这个仓库上干活的席位 lane。
    pub lane: LaneId,
    pub range: CommitRange,
    pub status: ReviewStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<ReviewVerdict>,
    /// 有问题时的位置与说明（md）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub findings: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<TaskId>,
    pub created_at: TsMs,
    /// D23：复核期间工作区或 HEAD 被改了的文件（节点前后比对）。只列出，不判失败、不回滚。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_during_review: Vec<String>,
    /// 结论卡（`approvals.kind = review`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<ApprovalId>,
}

/// 进度记录（12 §4.7）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProgressView {
    pub lane: LaneId,
    pub version: u32,
    pub goal: String,
    pub done: String,
    pub next: String,
    pub constraints: String,
    pub updated_at: TsMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<RunId>,
}

// ---------------------------------------------------------------- 项目

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectDirView {
    pub path: String,
    /// 目录在哪台节点上；主读不到时由那台节点代读。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<DeviceId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectConfigState {
    /// `ut-project.yaml` 的路径；没有这份文件时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// 解析错误照原话给，项目照样能开线程。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PatrolStatus {
    Never,
    Running,
    Ok,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatrolView {
    pub status: PatrolStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_due_at: Option<TsMs>,
    /// 状态页的一句话摘要；全文用 `ProjectStatus` 拉。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionView {
    pub id: ActionId,
    pub title: String,
    pub node: ActionNodeSel,
    /// 是让 agent 干的（prompt），不是直接跑命令。
    pub agent: bool,
    pub confirm: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceView {
    pub id: SourceId,
    /// `github`、`gitlab`、`feishu_chat`、`email_label`。
    pub kind: String,
    pub display: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectAutomationKind {
    Script,
    Patrol,
    Source,
    Agent,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectAutomationStatus {
    Active,
    Running,
    Paused,
    Failing,
    #[serde(other)]
    Other,
}

/// 项目内正在持续运行的机制（定时脚本、周期巡检等），用于项目卷宗的「运行机制」区块。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectAutomationView {
    pub id: String,
    pub title: String,
    pub kind: ProjectAutomationKind,
    pub cadence: String,
    pub status: ProjectAutomationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_due_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    #[serde(default)]
    pub failures: u32,
    #[serde(default)]
    pub controllable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectViewKind {
    HtmlFile,
    LoopbackApp,
}

/// 项目卷宗里声明的高密度视图入口（`ut-project.yaml views:`，Issue #464）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectViewEntry {
    pub id: String,
    pub title: String,
    pub kind: ProjectViewKind,
    /// 相对路径（`html_file`）或回环 URL（`loopback_app`）。
    pub target: String,
    /// 主端解析后的绝对路径（仅 `html_file` 且存在时填写，供系统浏览器打开）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_action: Option<String>,
}

/// `Query::ProjectViewContent` 的响应：经过防穿越与大小校验的静态 HTML 视图内容。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectViewContentView {
    pub project_id: ProjectId,
    pub view_id: String,
    pub title: String,
    pub resolved_path: String,
    pub html: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime_ms: Option<TsMs>,
}

/// `Query::ProjectViewHealth` 的响应：回环 Web 应用的轻量健康探测结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectViewHealthView {
    pub project_id: ProjectId,
    pub view_id: String,
    pub url: String,
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub checked_at: TsMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectView {
    pub id: ProjectId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub dirs: Vec<ProjectDirView>,
    pub config: ProjectConfigState,
    pub patrol: PatrolView,
    #[serde(default)]
    pub actions: Vec<ActionView>,
    #[serde(default)]
    pub sources: Vec<SourceView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub automations: Vec<ProjectAutomationView>,
    /// 声明式项目高密度视图（Issue #464）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub views: Vec<ProjectViewEntry>,
    pub default_role: RoleName,
    #[serde(default)]
    pub outbox_pending: u32,
    /// User-maintained project definition/background.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Event activity counts for the seven most recent days, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub activity_7d: Vec<u16>,
    /// Business activity only; patrol execution is deliberately not included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub business_activity_7d: Vec<u16>,
    /// When the last successful status page was generated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_successful_status_at: Option<TsMs>,
    /// Whether this project has been archived (hidden from the active sidebar; restorable in Settings).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// Whether this project is pinned to the top of the sidebar (stays visible even under `仅看活跃`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectEventCategory {
    Blocker,
    Decision,
    Progress,
    Outbox,
    Patrol,
    Note,
    External,
    Milestone,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectEventView {
    #[serde(default)]
    pub can_reassign: bool,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    pub category: ProjectEventCategory,
    pub title: String,
    pub summary: String,
    pub source: String,
    pub occurred_at: TsMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<LaneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbox_id: Option<OutboxId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    /// Local archived lossless source file (`$UT_HOME/sources-archive/.../*.md`) for one-click inspection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    /// Original external URL (PR/Issue/board) when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
}

/// Latest state snapshot for a project (e.g. 8580 SDLC / Jira / Site-Ops status), separated from
/// chronological timeline events so scorecards act as calm current-state data in `现状判断`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectStatusSnapshot {
    pub id: String,
    pub label: String,
    pub summary: String,
    pub source: String,
    pub updated_at: TsMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectEventsReply {
    #[serde(default)]
    pub events: Vec<ProjectEventView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub status_snapshots: Vec<ProjectStatusSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BriefingView {
    pub date_label: String,
    pub generated_at: TsMs,
    pub verdict: String,
    pub must_reply_count: u32,
    pub source_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whisper: Option<String>,
    /// 当前水位（常态 / 省心中 · 第 N 天，DESIGN §寸6）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub water_level: Option<WaterLevelView>,
    /// 最近一次夜间 dream 记忆变动摘要（可一键回滚，DESIGN §读1.3）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dream_diff: Option<DreamRunView>,
    /// 夜间或超限攒入今早的推送条数（DESIGN §寸2 / §触1.1）。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub buffered_night_count: u32,
    /// 最近学到的起草风格与偏好条目（可在「学到的」面板一键否决，DESIGN §进3.2）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub learned_recent: Vec<LearnedItemView>,
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TodayBriefingReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub briefing: Option<BriefingView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KbOverviewView {
    pub engine: String,
    pub freshness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_updated_at: Option<String>,
    pub entities: u64,
    pub documents: u64,
    pub chunks: u64,
    pub events: u64,
    pub claims: u64,
    pub capture_pending: u64,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KbHitView {
    pub artifact_id: String,
    pub title: String,
    pub kind: String,
    pub domain: String,
    pub heading: String,
    pub snippet: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KbSearchReply {
    pub hits: Vec<KbHitView>,
    pub source: String,
    pub freshness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_updated_at: Option<String>,
}

/// 一个本地 skill（`<dir>/SKILL.md`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillEntry {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// `project` 或 `global`。
    pub scope: String,
    /// `SKILL.md` 所在目录。
    pub path: String,
    /// 来自哪一处：`project`、`agents`、`claude`、`antigravity`、`codex`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// 一个已配置的 MCP 服务器。只有名字、传输和开关：不带地址、环境变量、令牌、请求头。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpServerSummary {
    pub name: String,
    /// `stdio`、`http`、`sse`、`bridge` ……
    pub transport: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct SkillsListReply {
    #[serde(default)]
    pub skills: Vec<SkillEntry>,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceRead {
    pub source: SourceId,
    pub display: String,
    pub items: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<TsMs>,
}

/// 巡检写的状态页：进展、卡点、差异、待拍板，每条附出处（12 §5.1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectStatusPage {
    pub project_id: ProjectId,
    pub generated_at: TsMs,
    pub markdown: String,
    /// 这次读了哪些源（§6 验收 4）。
    pub sources_read: Vec<SourceRead>,
    pub agent: AgentSpec,
}

// ---------------------------------------------------------------- 席位、设备、节点

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SeatPhase {
    /// 没有可用节点；消息排队。
    Vacant,
    Active,
    /// 已决定切换，等当前轮结束。
    Draining,
    /// 持有方在，但主 agent 不可用且没有能接的兜底：主对话可读不可写，标「等 Mac / 等 agy」。
    Blocked,
}

/// `blocked` 时在等什么；任一项满足就解除。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SeatWait {
    /// 等首选节点（Mac）上线，它装了兜底 agent。
    PreferredNode,
    /// 等主 agent（agy）探针通过。
    PrimaryAgent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SeatTarget {
    pub node: DeviceId,
    pub slot: AgentSlot,
    pub reason: String,
}

/// 主 agent 在哪台机器、谁在干、是不是兜底期（12 §5.1「全局」）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SeatView {
    pub epoch: Epoch,
    pub phase: SeatPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<DeviceId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_name: Option<String>,
    /// 席位在首选机器（Mac）上。
    pub on_preferred: bool,
    pub slot: AgentSlot,
    pub agent: AgentSpec,
    pub since: TsMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<SeatTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_handoff: Option<HandoffId>,
    /// 只在 Mac 本机、不在 git 里的文件，界面标「等 Mac」。
    #[serde(default)]
    pub waiting_on_preferred: Vec<String>,
    /// `phase = blocked` 时在等什么。
    #[serde(default)]
    pub blocked_on: Vec<SeatWait>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeviceView {
    pub id: DeviceId,
    pub name: String,
    pub platform: String,
    pub role: DeviceRole,
    pub created_at: TsMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_masked: Option<String>,
    #[serde(default)]
    pub versions: Vec<VersionReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NodeView {
    pub device_id: DeviceId,
    pub name: String,
    pub online: bool,
    /// 席位优先级，小的优先；空 = 不接席位。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat_rank: Option<u32>,
    #[serde(default)]
    pub agents: Vec<AgentProbe>,
    #[serde(default)]
    pub running_sessions: u32,
    /// 预热好、还没接活的会话数（主 lane 重启后先开好的那个）。
    #[serde(default)]
    pub warm_sessions: u32,
    /// 我给这台设的同时数；空 = 不限。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_heartbeat: Option<TsMs>,
}

// ---------------------------------------------------------------- 等你、角色、主状态

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WaitingKind {
    Approval,
    Glance,
    Ask,
    OutboxConfirm,
    AwaitingAuth,
    ReviewVerdict,
    /// 修复还没出现在我正在用的设备上（12 §4.4）。
    NotInstalled,
    NeedsYou,
    SeatAlert,
    /// 强时效邮件 / 合同预评审待回复或待定夺。
    MailDeadline,
}

/// 「等你 N」的一条。主算，桌面、安卓、飞书、托盘看到同一个 N（README Q7）。
///
/// 去重：一条要确认的外发只算一条——有 `approvals(kind = send)` 时算那张卡（`kind = outbox_confirm`），
/// 不再为同一条 `outbox` 另算；`awaiting_auth` 是发送侧的事，单独一条。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WaitingView {
    /// `<entity>:<id>`。
    pub id: String,
    pub kind: WaitingKind,
    pub title: String,
    pub target: EntityRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<LaneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    pub since: TsMs,
    /// 排序键，大的先：按该谁动、多急由主算。
    pub rank: i32,
    /// 硬截止时间（如合同预评审回复截止时间）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at: Option<TsMs>,
    /// 超期未回复是否视为无异议 / 自动同意。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub silent_consent: bool,
    /// 未匹配到现有项目时，建议一键新建的项目名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_project: Option<String>,
    /// 简短补充摘要（发件人、附件、当前阶段、同事回复动态等）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// 本地无损归档原文路径（用于一键查看原件）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    /// 若已暂缓，记录恢复提醒的时间戳（DESIGN §触1.1）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until: Option<TsMs>,
    /// 当前可用的 3 档暂缓选项（今晚 / 明早 / 下周一，自动裁掉晚于截止时间的档）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snooze_options: Vec<SnoozeOptionView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RolesView {
    pub snapshot_id: String,
    pub hash: String,
    pub loaded_at: TsMs,
    pub roles: BTreeMap<RoleName, RoleBinding>,
    /// 文件有错时照原话列出，仍沿用上一份快照。
    #[serde(default)]
    pub errors: Vec<String>,
    /// D22：跑轻活、但绑的 agent 关不掉原生工具的角色（带着工具跑），界面标「此角色原生工具未关」。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub native_tools_open: Vec<RoleName>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ComponentState {
    Ok,
    Degraded,
    Down,
    Unknown,
}

/// 组件灯：只认实测（12 §4.5）。坏了写清是哪个依赖、哪个版本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ComponentStatus {
    pub name: String,
    pub state: ComponentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HubStatus {
    pub components: Vec<ComponentStatus>,
    pub waiting: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HubInfo {
    pub hub_id: HubId,
    pub protocol: u32,
    pub version: VersionReport,
}

// ---------------------------------------------------------------- 列表页

/// 列表查询的一页，从新到旧；`next` 非空 = 还有更早的，原样带回 `before`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadsPage {
    pub threads: Vec<ThreadView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalsPage {
    pub approvals: Vec<ApprovalView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutboxPage {
    pub outbox: Vec<OutboxView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TasksPage {
    pub tasks: Vec<TaskView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewsPage {
    pub reviews: Vec<ReviewView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

/// 项目列表查询页（含归档视图）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectsPage {
    pub projects: Vec<ProjectView>,
}

/// 单个外部数据源（邮件、Git、插件）的最近同步健康状态（不含密钥与原始邮箱）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExternalSourceStatusView {
    /// 稳定标识（`mail:<id>`、`git`、`plugin:<id>`）。
    pub id: String,
    /// 数据源类型（`mail`、`git`、`plugin`）。
    pub kind: String,
    /// 展示名（人可读，不含密钥或内部 ID）。
    pub label: String,
    /// 配置的同步间隔（秒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ok_at: Option<TsMs>,
    #[serde(default)]
    pub fetched: u64,
    #[serde(default)]
    pub added: u64,
    #[serde(default)]
    pub updated: u64,
    #[serde(default)]
    pub unchanged: u64,
    #[serde(default)]
    pub skipped: u64,
    #[serde(default)]
    pub project_events: u64,
    #[serde(default)]
    pub total_written: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `Query::SourcesStatus` 与 `Command::SourcesSync` 的返回体。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourcesStatusReply {
    #[serde(default)]
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
    #[serde(default)]
    pub sources: Vec<ExternalSourceStatusView>,
}

/// `Query::HubDiagnostics`：供设置页「诊断与关于」展示的非敏感运行摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HubDiagnosticsView {
    pub hub_version: String,
    pub protocol_version: u32,
    pub schema_version: u32,
    #[serde(default)]
    pub uptime_secs: u64,
    #[serde(default)]
    pub active_tz: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_display: Option<String>,
    #[serde(default)]
    pub db_size_bytes: u64,
    #[serde(default)]
    pub kb_size_bytes: u64,
    #[serde(default)]
    pub kb_engine: String,
    #[serde(default)]
    pub sources_enabled: u32,
    #[serde(default)]
    pub sources_failing: u32,
    #[serde(default)]
    pub relay_state: String,
    #[serde(default)]
    pub feishu_state: String,
}

// ---------------------------------------------------------------- S3: 命盘 / 五环 / 浏览器 MCP

/// 八字四柱中的单柱（年/月/日/时）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChartPillarView {
    /// 柱名（年柱 / 月柱 / 日柱 / 时柱）。
    pub label: String,
    pub stem: String,
    pub branch: String,
    pub gan_zhi: String,
    pub nayin: String,
    /// 相对日主的十神（日柱为「日主」）。
    pub ten_god: String,
    /// 地支藏干。
    #[serde(default)]
    pub hidden_stems: Vec<String>,
    /// 天干五行。
    pub stem_element: String,
    /// 地支五行。
    pub branch_element: String,
}

/// 五行计数与占比（木 / 火 / 土 / 金 / 水）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ElementCountView {
    pub element: String,
    pub count: u32,
    pub percent: u32,
}

/// 大运单步。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecadeLuckView {
    pub start_age: u32,
    pub end_age: u32,
    pub start_year: i32,
    pub gan_zhi: String,
    pub ten_god: String,
}

/// 十二宫单宫摘要（基于农历与命宫/身宫排布）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PalaceSummaryView {
    /// 宫名（命宫 / 兄弟 / 夫妻 / 子女 / 财帛 / 疾厄 / 迁移 / 交友 / 官禄 / 田宅 / 福德 / 父母）。
    pub name: String,
    /// 该宫地支与天干（五虎遁月起宫干）。
    pub gan_zhi: String,
    pub branch: String,
    #[serde(default)]
    pub is_life_palace: bool,
    #[serde(default)]
    pub is_body_palace: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 四柱八字与十二宫结构化排盘（纯 Rust `tyme4rs` 计算 + SVG 图）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BaziChartView {
    pub solar_text: String,
    pub lunar_text: String,
    pub zodiac: String,
    pub solar_term: String,
    pub day_master: String,
    pub day_master_element: String,
    pub life_palace: String,
    pub body_palace: String,
    pub fetal_origin: String,
    #[serde(default)]
    pub pillars: Vec<ChartPillarView>,
    #[serde(default)]
    pub elements: Vec<ElementCountView>,
    #[serde(default)]
    pub decades: Vec<DecadeLuckView>,
    #[serde(default)]
    pub palaces: Vec<PalaceSummaryView>,
    /// 四柱与五行 SVG 矢量图（单色克制语义，可由 `resvg` 栅格化或导出）。
    pub svg_markup: String,
    /// 十二宫方盘 SVG 矢量图。
    pub palace_svg_markup: String,
}

/// `self/` 目录下单篇复盘/前瞻/卦象页面索引（仅客户端本人会话可见）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelfPageSummaryView {
    /// 相对路径（如 `self/reviews/2026-12.md`）。
    pub path: String,
    /// 分类（`review` / `outlook` / `chart` / `note`）。
    pub category: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub size_bytes: u64,
}

/// `Query::OwnerChart` / `Command::OwnerSelfProfileSave` 返回：仅本人客户端可见的命盘与 `self/` 复盘索引。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OwnerChartView {
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub birth_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub birth_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gender: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bazi: Option<BaziChartView>,
    #[serde(default)]
    pub self_pages: Vec<SelfPageSummaryView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// `Query::OwnerSelfPage` 返回：`self/` 下单篇文档全文（仅本人客户端可见）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelfPageContentView {
    pub path: String,
    pub title: String,
    pub content: String,
}

/// 五环视图中单环内的一条真实高亮项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RingHighlightView {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// 点击跳往的视图提示（`today` / `board` / `knowledge` / `chart` / `settings` / `project:<id>` / `thread:<lane>` / `self:<path>`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// 五环视图中的单环（办 / 读 / 参 / 觉 / 改）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FiveRingSlotView {
    /// 环标识（`do` / `read` / `cross` / `aware` / `change`）。
    pub id: String,
    /// 中文名（办 / 读 / 参 / 觉 / 改）。
    pub name: String,
    /// 一句话状态摘要。
    pub summary: String,
    /// 核心计数指标（如「待定夺 2」「知识库 2154 篇」）。
    pub metric_label: String,
    pub metric_value: u64,
    #[serde(default)]
    pub highlights: Vec<RingHighlightView>,
}

/// `Query::FiveRingsSummary` 返回：按 DESIGN §0.8 五环组织的全局实时视图。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FiveRingsView {
    pub generated_at: TsMs,
    pub rings: Vec<FiveRingSlotView>,
}

/// 单个浏览器 MCP / 浏览器自动化工具的可用性摘要（绝不含命令参数、地址、令牌或环境变量）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BrowserMcpEntryView {
    pub name: String,
    /// `mcp` / `cli` / `node_opt_in`。
    pub kind: String,
    pub transport: String,
    pub installed: bool,
    pub enabled: bool,
    pub status_label: String,
}

/// `Query::BrowserMcpStatus` 返回：浏览器 MCP 接入与检测状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BrowserMcpStatusView {
    pub ready_count: u32,
    pub opt_in_note: String,
    #[serde(default)]
    pub entries: Vec<BrowserMcpEntryView>,
}

// ---------------------------------------------------------------- 主端热生效运营设置

/// 飞书本人观察者最近一次同步状态（不含密钥、令牌或消息原文）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FeishuObserverStatusView {
    #[serde(default)]
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ok_at: Option<TsMs>,
    #[serde(default)]
    pub fetched: u64,
    #[serde(default)]
    pub inserted: u64,
    #[serde(default)]
    pub enriched_chats: u64,
    #[serde(default)]
    pub uat_expired: bool,
    #[serde(default)]
    pub consecutive_failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 近期观察到的飞书群/私聊候选项（用于一键静音/取消静音；UI 仅展示 `name`，不直接暴露内部 ID）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KnownFeishuChatView {
    /// 静音匹配键（优先人类可读群名或稳定引用键）。
    pub key: String,
    /// 人类可读展示名。
    pub name: String,
    /// `group` | `p2p`。
    #[serde(default)]
    pub chat_type: String,
    #[serde(default)]
    pub muted: bool,
}

/// 飞书观察与互动设置（热生效；绝不含 AppSecret / lark_cli 路径 / feishu.domain / owner open_id）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FeishuSettingsView {
    /// 主端已配置飞书且本机/宿主机可调用 `lark-cli`。
    #[serde(default)]
    pub observer_available: bool,
    /// `channels.yaml` 是否处于 `shadow` 模式（演练模式不连长连接也不发消息）。
    #[serde(default)]
    pub shadow_mode: bool,
    #[serde(default)]
    pub observe_groups: bool,
    #[serde(default)]
    pub observe_dm: bool,
    #[serde(default)]
    pub mute_chats: Vec<String>,
    #[serde(default)]
    pub observer_interval_s: u64,
    #[serde(default)]
    pub stream_replies: bool,
    #[serde(default)]
    pub ack_reaction_enabled: bool,
    #[serde(default)]
    pub ack_emoji: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_done_emoji: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observer_status: Option<FeishuObserverStatusView>,
    #[serde(default)]
    pub known_chats: Vec<KnownFeishuChatView>,
}

/// 语义消息分拣（Triage）运行设置。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TriageSettingsView {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub interval_s: u64,
    #[serde(default)]
    pub batch: u32,
}

/// 单个邮箱数据源的可编辑运营参数（不含 CLI 路径与登录目录）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MailSourceSettingView {
    pub id: String,
    pub kind: String,
    pub domain: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub interval_secs: u64,
    #[serde(default)]
    pub max_fetch: u32,
}

/// GitLab 仓库配置项（`host` 可空）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitlabRepoView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub project: String,
}

/// Git 数据源可编辑运营参数（不含 `gh_bin` / `glab_bin` 可执行路径）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitSourceSettingView {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub scan_local_projects: bool,
    #[serde(default)]
    pub interval_secs: u64,
    #[serde(default)]
    pub lookback_days: u32,
    #[serde(default)]
    pub github_repos: Vec<String>,
    #[serde(default)]
    pub gitlab_repos: Vec<GitlabRepoView>,
}

/// 单个只读外部插件的启停与节奏（绝不含 `command` 与 `env`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginSourceSettingView {
    pub id: String,
    pub domain: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub interval_secs: u64,
}

/// `sources.yaml` 的可编辑运营视图。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourcesSettingsView {
    #[serde(default)]
    pub mail_enabled: bool,
    #[serde(default)]
    pub mail_interval_secs: u64,
    #[serde(default)]
    pub mail_accounts: Vec<MailSourceSettingView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<GitSourceSettingView>,
    #[serde(default)]
    pub plugins: Vec<PluginSourceSettingView>,
}

/// 全局定时任务（`jobs.yaml` + `timers` 运行态）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduledJobView {
    pub name: String,
    /// 人可读日程描述（如「每天 08:30」「每周一 09:00」）。
    pub schedule_label: String,
    /// `do` 字段对应的任务标识。
    pub action: String,
    pub lane: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// `Query::HubSettings` / `WriteResult::HubSettings` 返回：主端全部可热生效运营设置（严格不含密钥与命令路径）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HubSettingsView {
    /// 主端当前生效的 IANA 时区名（用于定时任务与分拣）。
    #[serde(default)]
    pub tz: String,
    /// 若宿主机设置了 `UT_TZ` 环境变量会覆盖 `hub.yaml` 的 `tz`，界面需提示。
    #[serde(default)]
    pub tz_overridden_by_env: bool,
    #[serde(default)]
    pub feishu: FeishuSettingsView,
    #[serde(default)]
    pub triage: TriageSettingsView,
    #[serde(default)]
    pub sources: SourcesSettingsView,
    #[serde(default)]
    pub jobs: Vec<ScheduledJobView>,
}

/// 更新单个邮箱账号的增量补丁。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MailAccountPatch {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_fetch: Option<u32>,
}

/// 更新 Git 数据源的增量补丁。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitSourcePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_local_projects: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lookback_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_repos: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gitlab_repos: Option<Vec<GitlabRepoView>>,
}

/// 更新单个只读插件启停与节奏的增量补丁（不可修改命令或环境变量）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginSourcePatch {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
}

/// `Command::HubSettingsUpdate` 载荷：所有字段可选，仅改动提供的项并热生效。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HubSettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tz: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feishu_observe: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feishu_dm: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feishu_mute_chats: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feishu_observer_interval_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feishu_stream_replies: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feishu_ack_reaction_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feishu_ack_emoji: Option<String>,
    /// `Some("DONE")` = 设定完成表情；`Some("")` = 清空完成表情；`None` = 不改。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feishu_ack_done_emoji: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triage_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triage_interval_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triage_batch: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail_interval_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mail_accounts: Vec<MailAccountPatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<GitSourcePatch>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<PluginSourcePatch>,
}

/// 省心/常态水位（DESIGN §寸6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WaterLevelMode {
    Normal,
    Rest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WaterLevelView {
    pub mode: WaterLevelMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<TsMs>,
    /// 省心中第 N 天（常态为 0）。
    #[serde(default)]
    pub days_in_rest: u32,
}

/// 「等你」卡片 3 档暂缓预设（DESIGN §触1.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SnoozePresetKind {
    Tonight,
    TomorrowMorning,
    NextMonday,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnoozeOptionView {
    pub preset: SnoozePresetKind,
    pub label: String,
    pub until_ms: TsMs,
}

/// 夜间 `dream` 单文件变动摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DreamFileDiffSummary {
    pub path: String,
    pub added_count: u32,
    pub removed_count: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added_lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_lines: Vec<String>,
}

/// 一次夜间 `dream` 沉淀记录（可按编号回滚，DESIGN §读1.3）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DreamRunView {
    pub run_id: String,
    pub ts_ms: TsMs,
    pub summary_line: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<DreamFileDiffSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub archive_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolled_back_at: Option<TsMs>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LearnedKindView {
    Memory,
    StyleNote,
    FewShotExample,
    Insight,
    ReminderPref,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LearningDomainView {
    Work,
    Personal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LearnedStatusView {
    Active,
    Vetoed,
}

/// 「学到的」清单单条（DESIGN §进2.2 / §进3.2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LearnedItemView {
    pub id: String,
    pub kind: LearnedKindView,
    pub domain: LearningDomainView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_key: Option<String>,
    pub summary: String,
    pub content: String,
    pub provenance: String,
    pub created_at: TsMs,
    pub status: LearnedStatusView,
}

/// Wave 2 魂层状态总览（水位、最近一次 dream 变动、学到的条数、今日推送配额）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SoulStatusView {
    pub water_level: WaterLevelView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_dream: Option<DreamRunView>,
    #[serde(default)]
    pub active_learned_count: u32,
    #[serde(default)]
    pub buffered_morning_count: u32,
    #[serde(default)]
    pub proactive_sent_today: u32,
    pub daily_cap: u32,
    /// 切至省心时翻出的 1–2 条本人认可的「养」条目（DESIGN §寸6）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rest_nourish_titles: Vec<String>,
}

// ---- Wave 3 五环后三环（参 / 觉 / 改）与生活深化（仅限本人，DESIGN §参 / §觉 / §改 / §读5.2-5.3） ----

/// 冻结解读 / 互参 / 前瞻的追加回看体感（以本人原话为准，DESIGN §参1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RevisitFeelingView {
    Resonant,
    Neutral,
    NotYet,
}

/// 单次回看追加记录（只追加不覆盖历史，DESIGN §参1 / §觉2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RevisitEntryView {
    pub id: String,
    pub feeling: RevisitFeelingView,
    pub owner_words: String,
    pub revisited_at: TsMs,
}

/// 单门镜头解读账本条目（写入即冻结，之后只能追加回看，DESIGN §参1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReadingView {
    pub id: String,
    pub ts: TsMs,
    pub lens: String,
    pub method: String,
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading_ref: Option<String>,
    pub claim: String,
    #[serde(default)]
    pub look_for: String,
    pub frozen_hash: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feeling: Option<RevisitFeelingView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_words: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revisit_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revisited_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revisits: Vec<RevisitEntryView>,
}

/// 六爻单爻明细（自下而上 1..=6 爻）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LiuyaoLineView {
    pub index: u8,
    pub yao_kind: String,
    pub moving: bool,
    pub stem_branch: String,
    pub six_relative: String,
    pub six_god: String,
    pub is_shi: bool,
    pub is_ying: bool,
}

/// 内置离线确定性六爻排盘结果（零外网，DESIGN §参1 / 12 §7.1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LiuyaoCastView {
    pub primary_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transformed_name: Option<String>,
    pub palace: String,
    pub element: String,
    pub month_branch: String,
    pub day_stem_branch: String,
    pub void_branches: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moving_lines: Vec<u8>,
    pub lines: Vec<LiuyaoLineView>,
    pub summary: String,
}

/// 互参 6 处可选视角槽位（手头有什么参什么，不硬凑，DESIGN §参2）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CrosscheckSourcesView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facts: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reading_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub others_words: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_words: Option<String>,
}

/// 独立互参账本条目（写入即冻结，高亮对不上的地方，DESIGN §参2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CrosscheckView {
    pub id: String,
    pub ts: TsMs,
    pub kind: String,
    pub question: String,
    pub sources: CrosscheckSourcesView,
    #[serde(default)]
    pub agreements: String,
    #[serde(default)]
    pub divergences: String,
    #[serde(default)]
    pub blind_spots: String,
    #[serde(default)]
    pub suggestion: String,
    pub frozen_hash: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feeling: Option<RevisitFeelingView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_words: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revisited_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revisits: Vec<RevisitEntryView>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutlookHorizonView {
    Month,
    Week,
    Day,
}

/// 前瞻单条建议（月/周 ≤ 3 条，日 ≤ 1 条，写入即冻结，回看只追加，DESIGN §觉2 / §寸1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutlookItemView {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub why_refs: Vec<String>,
    #[serde(default)]
    pub look_for: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revisit_at: Option<TsMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_words: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feeling: Option<RevisitFeelingView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revisits: Vec<RevisitEntryView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutlookView {
    pub id: String,
    pub horizon: OutlookHorizonView,
    pub period: String,
    #[serde(default)]
    pub intention_words: String,
    pub items: Vec<OutlookItemView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reading_ids: Vec<String>,
    pub frozen_hash: String,
    pub status: String,
    pub created_at: TsMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revisited_at: Option<TsMs>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PersonalReviewKindView {
    Matter,
    Daily,
    Weekly,
    Monthly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PersonalReviewStatusView {
    Drafted,
    InDialogue,
    Done,
    NotDiscussed,
}

/// 个人复盘记录（未聊到期由代码写 `not_discussed`，绝不由 AI 代写，DESIGN §觉4）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PersonalReviewView {
    pub id: String,
    pub kind: PersonalReviewKindView,
    pub period: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matter_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outlook_id: Option<String>,
    #[serde(default)]
    pub draft_facts: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_reflection: Option<String>,
    pub status: PersonalReviewStatusView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at: Option<TsMs>,
    pub started_at: TsMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<TsMs>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SelfItemKindView {
    Habit,
    Rhythm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SelfItemPolarityView {
    Drain,
    Nourish,
    Neutral,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SelfItemStatusView {
    Candidate,
    Confirmed,
    SeeOff,
    Conflicted,
    Faded,
    Dropped,
}

/// 习气与节律条目（耗 / 养，只描述行为与时间，不贴标签，DESIGN §改1 / §寸3 / §寸4）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelfItemView {
    pub id: String,
    pub kind: SelfItemKindView,
    pub polarity: SelfItemPolarityView,
    pub title: String,
    #[serde(default)]
    pub detail: String,
    pub status: SelfItemStatusView,
    #[serde(default)]
    pub evidence_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_words: Option<String>,
    #[serde(default)]
    pub owner_first_count: u32,
    #[serde(default)]
    pub agent_first_count: u32,
    pub last_evidence_at: TsMs,
    pub updated_at: TsMs,
}

/// 「谁先看见」记录（只作镜子，不作 KPI，DESIGN §寸3）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoticingView {
    pub id: String,
    pub ts: TsMs,
    pub self_item_id: String,
    pub kind: SelfItemKindView,
    pub first_by: String,
    pub prompted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_words: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_note: Option<String>,
}

/// 3 秒随手记条目（仅限本人，DESIGN §读5.3）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LifeNoteView {
    pub id: String,
    pub ts: TsMs,
    pub surface: String,
    pub text: String,
    pub domain: LearningDomainView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matter_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BodyEntryKindView {
    DailySummary,
    Checkup,
    Symptom,
    Note,
}

/// 身体档案条目（与 `self/` 同级隔离，不进 `events` 或 `ut-kb`，DESIGN §读5.2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BodyEntryView {
    pub id: String,
    pub ts: TsMs,
    pub date: String,
    pub kind: BodyEntryKindView,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sleep_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub energy_level: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<u32>,
    pub source: String,
    pub confirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 统一本人生活时间线条目（DESIGN §读5.3 / 09-base）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PersonalTimelineItemView {
    pub ts: TsMs,
    pub kind: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub ref_id: String,
}

/// 周度办事体检卡（只呈指标，不出自动提案，DESIGN §进2.4）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WeeklyWorkCheckupView {
    pub period_label: String,
    pub generated_at: TsMs,
    pub tasks_done: u32,
    pub outbox_approved: u32,
    pub outbox_edited: u32,
    pub outbox_rejected: u32,
    pub open_risks: u32,
    pub waiting_pending: u32,
    pub proactive_sent_today: u32,
    pub daily_cap: u32,
    pub summary_line: String,
}

/// 五环后三环与生活深化聚合工作台视图（严格仅限本人客户端，DESIGN §参 / §觉 / §改 / §读5）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LifeWorkbenchView {
    pub readings: Vec<ReadingView>,
    pub crosschecks: Vec<CrosscheckView>,
    pub outlooks: Vec<OutlookView>,
    pub personal_reviews: Vec<PersonalReviewView>,
    pub self_items: Vec<SelfItemView>,
    pub noticings_month_owner_first: u32,
    pub noticings_month_total: u32,
    pub life_notes: Vec<LifeNoteView>,
    pub body_entries: Vec<BodyEntryView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_decline_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rest_nourish_cards: Vec<SelfItemView>,
    pub timeline: Vec<PersonalTimelineItemView>,
    pub weekly_checkup: WeeklyWorkCheckupView,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RuleSourceView {
    pub input_id: i64,
    pub lane: String,
    pub ts_ms: TsMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RuleCandidateView {
    pub id: String,
    pub text: String,
    pub sources: Vec<RuleSourceView>,
    pub accepted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RuleCandidatesReply {
    pub items: Vec<RuleCandidateView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RuleDecision {
    Accept,
    Rewrite { text: String },
    Reject,
    Undo,
}
