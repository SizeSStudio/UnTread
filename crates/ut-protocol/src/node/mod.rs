//! `/node/v1`：节点 ↔ 主（§办3、12 §1、§2.2、§4）。
//!
//! 主是唯一调度器：节点不存定时状态，只上报、照指令做（§底4.1）。
//! ACP 的原始消息留在节点里，翻成下面这组 [`AgentEvent`] 再上来：
//! 官方 SDK 两周 5 个版本，把它的类型放进快照等于让上游替我们决定什么算「减」。
//!
//! 写入防线：每条带 [`Fence`]。主只认当前 `epoch`（席位 lane）和当前 `attempt`
//! （每条 lane 的 session 代数），旧的晚到直接丢（`TaskLifecycle`，seat-state-machine.md）。
//!
//! 丢帧补法（中继续接、主链路重注册都会两头丢在途帧，`relay_deploy` 模块文档）：
//! ① 主对没回执的 [`NodeCommand`] 原样重发；节点收到见过的命令 id：已有结果的立刻回已存的
//! [`CommandResult`]，还在跑的不重跑、跑完照常回。已存回执至少保留一个可配置下限（默认最近 1024 条
//! 或 10 分钟，取大者），清掉之后重发会重跑。② 节点 → 主的 `Event` 由主带每个 run 的 `last_event_seq`
//! （主已**落库**的最后一个 `seq`）在 `HeartbeatAck` / `Welcome` 里告诉节点，节点从它之后补发
//! （字段由 hub-core #368 加，同名）。编号契约（S1 接线 ②）：每个 `(run, attempt)` 的 `seq` 从 1 起
//! **连续**；主只收 `last + 1`，跳号的不应用、游标不动并立即回 `HeartbeatAck` 让节点补发；节点补不出
//! 的一段（缓冲或日志满了丢掉的）发 [`NodeFrame::EventsLost`]，主在 run 上记一条看得见的「丢了 N 条」，
//! 把游标推过去接着收——不卡住，也不静默丢。③ `StaleReport`、`ProjectFile`、`Version`、`Probes` 没有回执，
//! 重连后节点重发最新一份即可（幂等覆盖）；`McpCall` 丢了由桥超时后 agent 重试，主按 `call_id` 幂等。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::api::BlobChunk;
use crate::api::types::*;
use crate::api::views::{DiffPayload, ExternalSessionSummary, FileLocation, ProgressView};

// ---------------------------------------------------------------- 帧

/// 节点 → 主。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum NodeFrame {
    Hello(NodeHello),
    Auth(AuthProof),
    Pair(PairRequest),
    Heartbeat(Heartbeat),
    /// agent 会话里发生的事，按 run 内 `seq` 去重。
    Event(AgentEventFrame),
    /// 对一条 [`NodeCommand`] 的回执。
    Result(CommandResult),
    /// `untread` MCP 桥转上来的一次工具调用。
    McpCall(McpCall),
    /// 失去席位后交回已完成的结果和没推的改动；只附进交接记录，不改 lane 状态。
    StaleReport(StaleReport),
    /// 升级或锁版本变化后重报。
    Version(VersionReport),
    /// 新的探针结果：连上后、`NodeCmd::Probe` 后、节点自己重测没通的 agent 后各发一次。主只替换其中列出的
    /// agent（`NodeHello.agents` 才整份替换），轻活选节点和席位「可接」随即用上。
    Probes {
        agents: Vec<AgentProbe>,
    },
    /// 向主要一段 blob（附件、交接文本），主回 `HubToNode::Blob`。
    BlobGet {
        blob: BlobRef,
        #[serde(default)]
        offset: u64,
    },
    /// 往主传一段 blob（截图、大 diff、日志），一段一条消息、封成一个信封，按 sha256 幂等；主回 `BlobAck`。
    BlobPut(BlobChunk),
    /// 节点发现 `ut-project.yaml` 变了（含新建、删除、解析不了），推原文给主解析。
    ProjectFile(ProjectFileReport),
    /// 一段补不出的事件（S1 接线 ②，只做加法）：主在 run 上记「丢了 N 条」，游标推到 `to_seq`。
    EventsLost(EventsLost),
}

/// 主 → 节点。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum HubToNode {
    Challenge(AuthChallenge),
    Welcome(NodeWelcome),
    PairResult(PairResult),
    HeartbeatAck {
        ts: TsMs,
        /// 主眼里的当前席位 epoch，节点据此自查是否已被换下。
        epoch: Epoch,
        /// 这台节点上主还在跟的每个 run 已收到的最后事件序号。节点把 `seq` 更大的缓存事件重发
        /// （链路换过、中继重注册后丢在路上的）。中继提示可能丢帧时主会立即补发一次。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        runs: Vec<RunCursor>,
    },
    Command(NodeCommand),
    McpResult(McpResult),
    /// 握手阶段拒绝（连错主、要升级、设备已吊销），发完断开。
    Refused(HandshakeRefusal),
    /// 回 `BlobGet` 的一段。
    Blob(BlobChunk),
    /// 回 `BlobPut`：下一段从 `next_offset` 起；`complete` = 收齐且哈希对上。
    BlobAck {
        blob: BlobRef,
        next_offset: u64,
        complete: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NodeHello {
    #[serde(flatten)]
    pub hello: ChannelHello,
    pub platform: String,
    pub agents: Vec<AgentProbe>,
    /// 节点重连时还活着的 session（主据此决定续接还是作废）。
    #[serde(default)]
    pub sessions: Vec<LiveSession>,
    /// 节点最后一次知道的席位 epoch。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch_seen: Option<Epoch>,
    /// 节点上 UT 管理的那段长期规则的哈希；和主的不同就发 `RulesSync`（12 §4.3）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NodeWelcome {
    pub hub_id: HubId,
    pub protocol: u32,
    pub device_id: DeviceId,
    /// 心跳间隔。
    pub heartbeat_ms: u32,
    /// 自我隔离时限：这么久没收到 `HeartbeatAck` 就不再发起新的工具轮。
    /// 必须小于主判定掉线的时限（seat-state-machine.md 不变量 S3）。
    pub lease_ms: u32,
    /// 这台节点当前持有的席位；没有 = 不是席位节点。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat: Option<SeatGrant>,
    /// 主眼里的全局席位 epoch（不论这台持不持有）。节点据此判重连后是同 epoch 还是已换人：
    /// 同 epoch 照旧上报缓存事件，变了只发 `StaleReport`（seat-state-machine.md §5）。
    /// 旧主没有这个字段时节点等首个 `HeartbeatAck` 再放行。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<Epoch>,
    /// 同 `HeartbeatAck.runs`：主还在跟的、这台节点上的 run 已收到的最后事件序号，节点从它之后补发。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<RunCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Heartbeat {
    pub ts: TsMs,
    #[serde(default)]
    pub sessions: Vec<LiveSession>,
}

/// 节点上一条活着的会话。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LiveSession {
    pub fence: Fence,
    pub session_ref: String,
    /// 正在跑一轮。
    pub busy: bool,
    /// 停在等待点上（看一眼、问我）。
    #[serde(default)]
    pub waiting: bool,
    /// 预热的会话（[`NodeCmd::WarmSession`]）：开好了、还没有 run 绑上来。第一轮 `Prompt` 绑上后清掉。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub warm: bool,
    /// 该会话当前加载的 agent/model/thinking，用于主判断是否可直接复用或需原地切换模型/思考深度。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentSpec>,
}

/// 写入防线：节点上来的每一条都带。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Fence {
    pub lane: LaneId,
    pub run: RunId,
    pub attempt: Attempt,
    /// 席位 lane 才有；任务 lane 为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<Epoch>,
}

// ---------------------------------------------------------------- 派活

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NodeCommand {
    /// 主生成，回执原样带回；重发同一个 id 节点只做一次。
    pub id: String,
    pub cmd: NodeCmd,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum NodeCmd {
    /// 开（或续接）一个 session 并发第一条。
    StartSession(Box<StartSession>),
    /// 预热（只做加法）：照 `StartSession` 开好 session，但不发第一条、不出事件；回 `Ok` = 开好了。
    /// `fence.run` 是占位（`warm:<attempt>`，不是 run），`input` 为空，`bridge` 是只能列工具、不能调用的预热令牌。
    /// 第一轮 `Prompt`（`interject = false`，带新 run 的令牌）把真 run 绑上：节点换令牌，先补发
    /// `SessionStarted`，再照常跑这一轮。不认识它的旧节点回 `Unsupported`，主不再发。
    WarmSession(Box<StartSession>),
    /// 往活着的 session 发一轮；`interject` = 会话中插话。
    ///
    /// 桥令牌绑 run（12 §3.2）：新 run（`interject = false`）必须带新签发的 `bridge`，
    /// 节点换给桥进程，上一个 run 的令牌随之作废；插话（`interject = true`）不带，
    /// 沿用当前 run 的令牌和来源，所以定时 run 里我插话不会把它升级成 `owner`。
    Prompt {
        fence: Fence,
        input: TurnInput,
        #[serde(default)]
        interject: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bridge: Option<BridgeGrant>,
        /// 复用活会话时下发的最新 `AgentSpec`（同 agent 换 model / thinking 时由节点原地切换）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<Box<AgentSpec>>,
    },
    Cancel {
        fence: Fence,
    },
    /// 回答等待点，原样回到同一个 session。
    Answer {
        fence: Fence,
        request_id: String,
        answer: WaitAnswer,
    },
    /// 空闲释放进程，session 留着下次续接。
    Release {
        fence: Fence,
    },
    /// 压缩会话上下文；回 `CommandOutcome::Compacted`（旧节点回 `Ok`）。
    Compact {
        fence: Fence,
        /// 给 agent 的压缩说明（`session/compact.instructions` 或 `/compact <说明>`）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<String>,
    },
    /// 一次性调用（轻活）：关原生工具、空临时目录、只给需要的数据。
    OneShot(OneShot),
    /// 授予席位：从此只认这个 epoch。
    SeatGrant(SeatGrant),
    /// 收回席位：停掉这个 epoch 的全部席位 lane，交回 `StaleReport`。
    SeatRevoke {
        epoch: Epoch,
    },
    /// 起一个最小会话问一句，判 agent 是否恢复（12 §4.2）。
    Probe {
        agent: AgentSpec,
    },
    /// 升级前排空：不接新活，等当前轮结束，超过 `deadline` 按重启处理。
    Drain {
        deadline: TsMs,
    },
    /// 跑项目的一键动作命令，输出按 `Event` 回到 `fence.lane`。
    RunCommand {
        fence: Fence,
        command: String,
        cwd: String,
    },
    /// 我点了才删的 worktree。
    WorktreeRemove {
        path: String,
    },
    /// 算一个工作目录的 diff（供 `Query::Diff`），回 `CommandOutcome::Diff`。
    GitDiff(DiffRequest),
    /// 还原工作目录到指定 `refs/ut/snap/...` 快照（还原前自动先拍一份备份快照），回 `CommandOutcome::SnapshotRestored`。
    RestoreSnapshot {
        path: String,
        lane: LaneId,
        snapshot_ref: String,
    },
    /// 读一个项目目录的 `ut-project.yaml` 并开始盯着它，回 `CommandOutcome::ProjectFile`；
    /// 之后有变化由节点主动推 `NodeFrame::ProjectFile`。
    ProjectWatch {
        root_path: String,
    },
    ProjectUnwatch {
        root_path: String,
    },
    /// 把长期规则写进各 agent 用户级规则文件里 UT 管理的那一段（标记包住，只改这一段；12 §4.3）。
    RulesSync(ManagedRules),
    /// 只读发现节点本地原生 CLI 会话列表（脱敏摘要，绝不读取凭证），回 `CommandOutcome::ExternalSessions`。
    ListExternalSessions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<AgentId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
}

/// `GitDiff` 的参数。`base` 为空 = 相对 HEAD 的工作区改动；`head` 为空 = 工作区。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffRequest {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// 统一 diff 超过这么多字节就只给统计，全文走 `BlobPut`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_inline_bytes: Option<u32>,
}

/// 节点读到的 `ut-project.yaml`。原文交给主解析（主存 `projects.config_json` / `config_error`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectFileReport {
    pub root_path: String,
    /// 文件路径；没有这份文件时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    /// 原文的 sha256；没文件时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// 原文；超过 1 MiB 拒读，填 `error`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// 读不了（权限、太大）时的原话。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// UT 管理的长期规则段：原文在主的 `agent-home`，一份（12 §4.3）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ManagedRules {
    pub hash: String,
    /// 写进标记段的正文（Markdown）。不含密钥、`self/` 内容。
    pub text: String,
}

/// 一个规则文件的同步结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RuleFileState {
    /// 如 `~/.claude/CLAUDE.md`、`~/.gemini/GEMINI.md`。
    pub path: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 权限模式：按角色写死在主的代码里，不来自任何配置文件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    /// agent 自己最宽的模式（agy 最宽档、Claude 跳过权限确认）。
    Widest,
    /// 只读（复核）。
    ReadOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkdirSpec {
    /// 本机路径；VPS 接手时为空，用 `remote` 拉。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 仓库远端（不含凭据），VPS 接手时从这里拉（D19）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// 同仓库已有线程在动时开 worktree（§4.6）。
    #[serde(default)]
    pub worktree: bool,
}

/// 会话级注入（12 §4.3）：不写用户级文件之外的任何地方，不碰仓库。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Injection {
    /// 人设和 lane 上下文。
    pub system: String,
    /// 目标 + 进度 + 交接文本（新会话、压缩后、换席位时）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_context: Option<String>,
    /// 结构化任务进度（12 §4.7）；节点优先读取此字段，缺失时兼容解析 `resume_context` 文本块。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<ProgressView>,
}

/// 节点补不出的一段事件 `from_seq..=to_seq`（同一 `(run, attempt)`）。主只在 `from_seq ≤ last + 1 ≤ to_seq`
/// 时接受：记一条可见的通知条目，`last_event_seq` 推到 `to_seq`；在它前面还缺事件的先不收（节点按游标补发后重报）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventsLost {
    pub fence: Fence,
    pub from_seq: u64,
    pub to_seq: u64,
    pub reason: EventsLostReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventsLostReason {
    /// 断线期间本地缓冲满了，丢了最早的。
    BufferFull,
    /// 发出去还没确认的日志满了，丢了最早的。
    JournalFull,
    /// 以后加的原因；老的一方按「别的」显示。
    #[serde(other)]
    Other,
}

/// 一个 run 在主这边的事件水位（`HeartbeatAck.runs`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunCursor {
    pub run: RunId,
    pub last_event_seq: u64,
}

/// 给 MCP 桥的令牌。节点只经桥自己的管道交给桥进程，
/// 不进 agent 环境变量、`mcpServers` 文本或任何规则文件（12 §3.2）。
///
/// 一个 run 一张：主签发时把来源和 `self_scope` 算死存进 `bridge_tokens`（`policy::self_scope`），
/// 节点不需要知道它们，也改不了。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BridgeGrant {
    pub token: SecretToken,
    pub expires_at: TsMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnInput {
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<BlobRef>,
    /// 合批的输入 id，结果回告时对上。
    #[serde(default)]
    pub inputs: Vec<InputId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StartSession {
    pub fence: Fence,
    pub role: RoleName,
    pub agent: AgentSpec,
    pub mode: SessionMode,
    pub workdir: WorkdirSpec,
    /// 有值 = 先试 `session/load` / `session/resume`，接不上再开新的。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<String>,
    pub injection: Injection,
    pub bridge: BridgeGrant,
    pub input: TurnInput,
    /// 无界面模式（VPS 接手）。
    #[serde(default)]
    pub headless: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum WaitAnswer {
    /// 选 agent 给的某个选项（不转「总是允许」一类）。
    Option {
        option: String,
    },
    /// 本任务允许同类：节点记在这次 attempt 上，按风险类，不交给 agent。
    AllowClass {
        class: String,
    },
    Reject,
    Reply {
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OneShot {
    pub call_id: String,
    pub role: RoleName,
    pub agent: AgentSpec,
    pub prompt: String,
    #[serde(default)]
    pub data: Vec<BlobRef>,
    /// 要求的输出 JSON Schema；空 = 自由文本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SeatGrant {
    pub epoch: Epoch,
    pub slot: AgentSlot,
    pub agent: AgentSpec,
    pub handoff: HandoffId,
}

// ---------------------------------------------------------------- 回传

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentEventFrame {
    pub fence: Fence,
    /// 每个 `(run, attempt)` 从 1 起连续（见模块文档的编号契约）；主按 `(run, attempt, seq)` 去重，
    /// 跳号的拒收待补，补不出的由 [`NodeFrame::EventsLost`] 跳过。
    pub seq: u64,
    pub ts: TsMs,
    pub event: AgentEvent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Pending,
    Running,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    Cancelled,
    MaxTokens,
    Refusal,
    Error,
    /// 节点自我隔离（连不上主）时主动停的。
    Fenced,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlanEntry {
    pub content: String,
    /// `pending`、`in_progress`、`completed`，未知照原样。
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WaitOption {
    pub id: String,
    pub label: String,
    /// ACP 的 option kind（`allow_once`、`reject_once` …）。节点已滤掉「总是允许」。
    pub kind: String,
}

/// 每家 agent 的翻译层都转成这一组事件，不丢、不乱序（§办3.2）。
/// 文本在节点上先打码再上来（「密钥只写不读」守在进 `run_items` 之前）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "ev", rename_all = "snake_case")]
pub enum AgentEvent {
    SessionStarted {
        session_ref: String,
        /// true = 续接上了旧 session；false = 开了新的。
        resumed: bool,
        /// 节点实际启动/续接会话的工作目录（含 worktree 路径，用于原生 CLI 逃生舱）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolved_cwd: Option<String>,
        /// ACP session actually accepted configuration, distinct from the requested run spec.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<AgentSpec>,
        /// Result of the latest requested model/thinking update on a reused session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config_status: Option<String>,
    },
    MessageChunk {
        item: String,
        text: String,
    },
    MessageDone {
        item: String,
        text: String,
    },
    ThoughtChunk {
        item: String,
        text: String,
    },
    ToolCall {
        item: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_summary: Option<String>,
        #[serde(default)]
        locations: Vec<FileLocation>,
    },
    ToolUpdate {
        item: String,
        status: ToolStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<DiffPayload>,
    },
    Plan {
        entries: Vec<PlanEntry>,
    },
    /// agent 的 `request_permission` → 看一眼卡。等的时候占着进程，不设超时。
    PermissionRequest {
        request_id: String,
        title: String,
        /// 命令、路径、参数，完整不截断。
        detail: String,
        options: Vec<WaitOption>,
        /// 风险类（`delete`、`outside_workdir` …）；碰密钥路径的为空，不给「本任务允许同类」。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        class: Option<String>,
    },
    Ask {
        request_id: String,
        question: String,
        #[serde(default)]
        options: Vec<WaitOption>,
    },
    InterjectResult {
        input: InputId,
        applied: bool,
    },
    /// 会话监工的原料：主按 `fingerprint` 计数熔断（12 §4.1）。
    Error {
        class: ErrorClass,
        fingerprint: String,
        message: String,
        /// 额度类：上游报的恢复时间。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_at: Option<TsMs>,
    },
    Usage {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
        /// 上下文已用 token（ACP `usage_update.used`，累计占用，不是本轮花费）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        used: Option<u64>,
        /// 上下文窗口上限（`usage_update.size`）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u64>,
    },
    /// agent 公布的斜杠命令（ACP `available_commands_update`），整份替换。
    Commands {
        #[serde(default)]
        commands: Vec<String>,
    },
    /// 一轮结束。节点已提交本地快照 `refs/ut/snap/<lane>/<epoch>/<n>`（不推远端，§4.6）。
    TurnEnded {
        stop_reason: StopReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot: Option<SnapshotRef>,
        /// 当前分支 HEAD 与是否已推送，交接和复核取 `base..head` 用。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head: Option<HeadState>,
        /// D23：复核或只读巡检期间如果工作区/HEAD 发生改动，列出变更文件（不判失败、不回滚）。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        changed_during_review: Vec<String>,
    },
    /// 一键动作命令的输出与退出码。
    CommandOutput {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotRef {
    pub git_ref: String,
    pub commit: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HeadState {
    pub repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub commit: String,
    /// 本地领先远端的提交数；0 = 已推。
    pub ahead: u32,
    /// 未提交的文件。
    #[serde(default)]
    pub dirty: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommandResult {
    pub id: String,
    pub outcome: CommandOutcome,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CommandOutcome {
    Ok,
    /// 节点拒绝（epoch 已过期、排空中、同时数满）。
    Rejected {
        reason: String,
    },
    Failed {
        class: ErrorClass,
        message: String,
    },
    OneShot {
        call_id: String,
        output: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
        /// D22: true when the selected agent cannot disable native tools (e.g. `agy`, `pi`).
        #[serde(default)]
        native_tools_unrestricted: bool,
    },
    Probe {
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        class: Option<ErrorClass>,
    },
    Diff(DiffPayload),
    SnapshotRestored {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backup_ref: Option<String>,
    },
    ProjectFile(ProjectFileReport),
    RulesSynced {
        hash: String,
        files: Vec<RuleFileState>,
    },
    /// 回 `NodeCmd::Compact`：压缩后的上下文占用和命令表（会话不在一轮里，所以不走 `Event`）。
    Compacted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_used: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_size: Option<u64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        commands: Vec<String>,
        /// `session/compact`、`/compact` 或 `rollover`（开新会话接着做）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<String>,
    },
    /// 回 `NodeCmd::ListExternalSessions`：节点本地发现的外部原生 CLI 会话摘要。
    ExternalSessions {
        #[serde(default)]
        sessions: Vec<ExternalSessionSummary>,
    },
    /// 节点不认识这条命令（比它新的主发来的新变体）；主按「这台做不了」处理，不重发。
    Unsupported {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

/// MCP 调用：令牌每次都带，主无状态地校验（哈希比对、到期、绑定的 lane / run / epoch）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct McpCall {
    pub call_id: String,
    pub token: SecretToken,
    pub tool: String,
    pub args: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct McpResult {
    pub call_id: String,
    pub ok: bool,
    pub result: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StaleTurn {
    pub run: RunId,
    pub ended_at: TsMs,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StaleReport {
    pub epoch: Epoch,
    pub lane: LaneId,
    #[serde(default)]
    pub turns: Vec<StaleTurn>,
    /// Mac 上没推的改动，列进交接文本。
    #[serde(default)]
    pub unpushed: Vec<HeadState>,
    /// 只在本机、不在 git 里的文件，界面标「等 Mac」。
    #[serde(default)]
    pub local_only: Vec<String>,
}
