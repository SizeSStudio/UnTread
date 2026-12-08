//! `/api/v1` 与 `/node/v1` 共用的基础类型。
//!
//! id 在线上一律是不透明字符串：库里有的是 INTEGER（高频表），有的是带前缀的 TEXT，
//! 客户端和节点都不解析它，只原样带回（`docs/tech/v030/schema.md`「id」）。

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// 毫秒 Unix 时间。
pub type TsMs = i64;
/// 事件流序号（`change_log.seq`），提交顺序即序号顺序。
pub type Seq = i64;
/// 席位 epoch：主发、单调加一，只认当前值的写（seat-state-machine.md）。
pub type Epoch = u64;
/// 任务或 lane 会话的 attempt：每开一次 session 加一，旧值晚到丢弃。
pub type Attempt = u32;

macro_rules! id_type {
    ($($(#[$meta:meta])* $name:ident;)+) => {$(
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    )+};
}

id_type! {
    /// `hub.key` 公钥指纹派生（G5）；客户端缓存、草稿、游标按它隔离。
    HubId;
    /// lane = 线程。`console:main`、`th_…`、`task:t12`、`feishu:dm:owner`。
    LaneId;
    /// 一个 run（lane 上跑的一轮）。
    RunId;
    /// 任务，`t<n>`。任务本身也是一条 lane（`task:<id>`）。
    TaskId;
    /// 审批 / 看一眼 / 问我 / 复核结论卡。
    ApprovalId;
    /// 发件箱一条外发。
    OutboxId;
    /// 项目。
    ProjectId;
    /// 设备 = 公钥 hash；节点也是设备（role = node）。
    DeviceId;
    /// 时间线条目（`run_items`）。
    ItemId;
    /// 进队的一条输入（`inputs`）。
    InputId;
    /// 客户端写操作的幂等键，同设备内唯一（§触6.4）。
    ClientOpId;
    /// 席位交接记录。
    HandoffId;
    /// 复核任务。
    ReviewId;
    /// `ut-project.yaml` 里一键动作的 id。
    ActionId;
    /// `ut-project.yaml` 里外部源的 id。
    SourceId;
    /// `ut-project.yaml` 里外发渠道的 id。
    OutboundId;
    /// agent 的标识，节点探测上报的名字：`agy`、`claude-agent-acp`、`pi` …
    AgentId;
    /// 内容寻址的大载荷：`blob:<sha256>`。
    BlobRef;
}

/// 只写不读的口令（桥令牌、配对一次性密钥）。`Debug` 打码，防止误入日志。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct SecretToken(pub String);

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretToken(***)")
    }
}

/// 谁触发的：跟 run 走，不跟插话走（12 §3.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OriginKind {
    /// 我亲手发的。
    Owner,
    /// 定时、巡检。
    Job,
    /// 系统、任务回告、审批结果。
    System,
    /// 他人。
    Other,
}

/// 来源标签，如 `owner@desktop`、`job@patrol`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Origin {
    pub kind: OriginKind,
    /// `@` 后面那段：surface 或任务名。
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Domain {
    Work,
    Personal,
}

/// 角色名（12 §2.1）。`patrol` 是 S0 推出来的 ※，见 README 待拍板。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RoleName {
    Main,
    Fallback,
    Review,
    Triage,
    Draft,
    CommitCheck,
    LensRead,
    Dream,
    Title,
    Patrol,
}

/// 一个具体的 agent（可附模型）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentSpec {
    pub agent: AgentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// 席位上跑的是主 agent 还是兜底 agent。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentSlot {
    /// `main`（agy）。
    Primary,
    /// `fallback`（Claude Code）。
    Fallback,
}

/// 会话监工的错误分类（12 §4.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    Network,
    Upstream5xx,
    NoCapacity,
    Quota,
    AuthExpired,
    Banned,
    Other,
}

/// 一段 git 范围。复核取 `base..head`；`head` 为空表示还在进行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CommitRange {
    /// 仓库标识：远端 URL 去掉凭据，或本机路径。
    pub repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

/// 上报版本的组件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Component {
    Hub,
    Node,
    Desktop,
    Android,
    Relay,
}

/// 启动和更新后上报（12 §4.4）：「修好了」以设备报出的 commit 为准。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VersionReport {
    pub component: Component,
    /// 语义版本，如 `0.30.0`。
    pub version: String,
    /// 构建所用的完整提交 SHA。
    pub commit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built_at: Option<TsMs>,
    /// 目标三元组，如 `aarch64-apple-darwin`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// 节点上锁版本的外部 CLI（12 §4.5）；客户端为空。
    #[serde(default)]
    pub externals: Vec<ExternalVersion>,
}

/// 外部 CLI 的锁定版本与实测状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExternalVersion {
    /// `agy`、`claude`、`claude-agent-acp`、`node`、`pi`、`lark-cli`。
    pub name: String,
    pub version: String,
    /// 是锁定版本；false 表示探针没过、退回了上一版。
    pub pinned: bool,
    /// 状态灯只认实测（握手、探针），不认配置开关。
    pub probe: ProbeState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProbeState {
    Ok,
    Failed,
    Unknown,
}

/// agent 的能力；主和客户端只看能力，不认名字（§办3.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct AgentCapabilities {
    /// 会话中再发 prompt 当插话。
    #[serde(default)]
    pub interject: bool,
    /// `session/load` 或 `session/resume`。
    #[serde(default)]
    pub resume: bool,
    /// `session/compact`。
    #[serde(default)]
    pub compact: bool,
    /// 会发 `request_permission`。
    #[serde(default)]
    pub permission_request: bool,
    /// 会主动提问（如 `AskUserQuestion`）。
    #[serde(default)]
    pub ask: bool,
    /// 能跑无界面模式（VPS 接手的前提，D19）。
    #[serde(default)]
    pub headless: bool,
}

/// 节点对一个 agent 的探测结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentProbe {
    pub agent: AgentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub ready: bool,
    pub capabilities: AgentCapabilities,
    /// 不可用时的原因，照原话显示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// 设备角色。`node` 批不了审批、答不了看一眼（§触6.7）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeviceRole {
    Client,
    Node,
}

/// 通道握手后的第一帧（客户端和节点共用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChannelHello {
    /// 本端说的协议主版本（`PROTOCOL_VERSION`）。
    pub protocol: u32,
    pub version: VersionReport,
    /// 客户端缓存的 `hub_id`；对不上时主拒绝，客户端绝不静默改连（G5）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_hub: Option<HubId>,
}

/// 主给的一次性挑战（Noise 握手之后，§触6.7）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuthChallenge {
    pub hub_id: HubId,
    /// base64，32 字节随机数。
    pub nonce: String,
}

/// 设备用自己的 Ed25519 私钥签挑战。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuthProof {
    pub device_id: DeviceId,
    /// base64 Ed25519 签名，签的是 `hub_id || nonce`。
    pub signature: String,
}

/// 用配对码配一台新设备。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PairRequest {
    /// 配对码里的一次性密钥；当密码对待。
    pub invite_secret: SecretToken,
    /// base64 Ed25519 公钥；`device_id` 由主按它算。
    pub public_key: String,
    /// 自称的名字，界面上标「自称」。
    pub name: String,
    /// `macos`、`windows`、`linux`、`android`。
    pub platform: String,
    pub role: DeviceRole,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PairResult {
    Paired { device_id: DeviceId, hub_id: HubId },
    Rejected { reason: String },
}
