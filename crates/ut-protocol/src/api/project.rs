//! `ut-project.yaml`：项目目录里的一份声明（12 §5.1），agent 可代写。
//! `docs/tech/v030/ut-project.schema.json` 由这里生成。
//!
//! 文件放在公开仓库里也不能泄露实例数据：群、人只写显示名，
//! 由主解析成内部 ID 存进 `ut.db`（`project_bindings`），文件里永远不出现 `oc_`、`ou_`。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::types::{ActionId, OutboundId, RoleName, SourceId};

/// 在哪台机器上跑。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum NodeSel {
    Keyword(NodeKeyword),
    Named(NamedNode),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NodeKeyword {
    /// 主账号下，原生工具关、空临时目录（含 `self/` 的轻活只能在这）。
    Hub,
    /// 跟着主 agent 席位走（Mac 优先，VPS 兜底）。
    Seat,
    /// 任一在线、装了这个 agent 的节点。
    Any,
}

/// 一键动作在哪跑。没有 `hub`：项目动作不得在主账号下跑命令或带工具的 agent（12 §3.1，
/// 主账号下只跑关工具的轻活），所以单列一个不含 `hub` 的枚举，文件里写了直接解析失败。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ActionNodeSel {
    Keyword(ActionNodeKeyword),
    Named(NamedNode),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActionNodeKeyword {
    /// 跟着主 agent 席位走。
    Seat,
    /// 任一在线节点。
    Any,
}

/// 指定一台节点，按配对时起的名字。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NamedNode {
    pub node: String,
}

/// `ut-project.yaml` 的根。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectFile {
    /// 文件格式版本，现在是 1。
    pub version: u32,
    pub name: String,
    /// 稳定的短名；空 = 由 `name` 派生。改了算新项目。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// 项目分组（可选；用于桌面端高并发分组折叠）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// 别名：内部项目代号、交付物编号前缀、简称（如 `PRJ-9001`）。分拣按它把没绑群的消息归到项目，
    /// 项目时间线按它从知识库里找历史事件。只写显示用的文字，不写 `oc_` 这类内部 ID。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// 项目包含的目录，相对这份文件；空 = 只有文件所在目录。
    #[serde(default)]
    pub dirs: Vec<DirSpec>,
    #[serde(default)]
    pub sources: Vec<SourceSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patrol: Option<PatrolSpec>,
    #[serde(default)]
    pub actions: Vec<ActionSpec>,
    /// 项目级长运行机制（定时脚本/守护任务），由 hub `timers` 调度并在项目卷宗呈现。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub automations: Vec<AutomationSpec>,
    /// 项目级高密度可视化视图（静态 HTML 看板或本地回环 Web 台，Issue #464）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub views: Vec<ProjectViewSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roles: Option<ProjectRoles>,
    #[serde(default)]
    pub outbound: Vec<OutboundSpec>,
    /// 群内无人值守协作者配置（Issue #507）：显式 opt-in，经 owner 一次性 `glance` 确认后才激活。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_agents: Vec<GroupAgentSpec>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DirKind {
    #[default]
    Repo,
    Docs,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DirSpec {
    pub path: String,
    #[serde(default)]
    pub kind: DirKind,
    /// 在这个目录开线程 / worktree 时默认基于的分支；空 = 由节点按仓库默认分支定。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

/// 外部源。巡检读它们，事实留在源里，UT 不手工维护待办。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SourceSpec {
    Github {
        id: SourceId,
        /// `owner/name`。
        repo: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        issues: Option<ItemFilter>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pulls: Option<ItemFilter>,
    },
    Gitlab {
        id: SourceId,
        /// 自建实例的主机名；空 = gitlab.com。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        /// `group/name`。
        project: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        issues: Option<ItemFilter>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        merge_requests: Option<ItemFilter>,
    },
    FeishuChat {
        id: SourceId,
        /// 群的显示名。
        chat: String,
    },
    EmailLabel {
        id: SourceId,
        label: String,
        /// 多个邮箱时指哪个，写显示名或别名。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    #[default]
    Open,
    Closed,
    All,
}

/// issue / PR / MR 的筛选；写 `{}` 表示全部打开的。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemFilter {
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub state: ItemState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
}

/// 巡检节奏：`every` 与 `cron` 二选一（主加载时检查）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PatrolSpec {
    /// 间隔，如 `30m`、`2h`、`1d`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every: Option<String>,
    /// 五段 cron，按我的时区。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// 读哪些源；空 = 全部。
    #[serde(default)]
    pub sources: Vec<SourceId>,
    /// 给巡检 agent 的额外说明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// 一键动作：点了在节点上跑，输出进一条线程。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActionSpec {
    pub id: ActionId,
    pub title: String,
    pub run: ActionRun,
    /// 空 = `seat`。不能写 `hub`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<ActionNodeSel>,
    /// 相对项目根；空 = 第一个 `dirs`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// 点了先问一句再跑。
    #[serde(default)]
    pub confirm: bool,
}

/// 项目级长运行机制：按间隔或 cron 持续运行（如 PR 巡检、定时同步），状态与日志直呈项目卷宗。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationSpec {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 间隔，如 `5m`、`30m`、`2h`、`1d`（最低 `1m`）。与 `cron` 二选一。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every: Option<String>,
    /// 五段 cron，按我的时区。与 `every` 二选一。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// 确定性命令（由 hub 用最小清理环境执行，零 LLM 消耗）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// 相对项目根或绝对工作目录；空 = 项目根。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// 单次执行超时秒数（默认 120，上限 600）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// 默认启用；UI 里暂停/恢复会覆写 `timers.status`。
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// 项目级受控高密度视图（Issue #464）：零 JS 桥、零宿主凭证注入。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProjectViewSpec {
    /// 项目产出的静态 HTML 文件（相对项目根目录，禁止路径穿越）。
    HtmlFile {
        id: String,
        title: String,
        path: String,
        /// 可选：视图顶部一键触发的刷新动作（`actions[].id` 或 `automations[].id`）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refresh_action: Option<String>,
    },
    /// 项目自带的本机回环 Web 控制台（仅允许 `http://127.0.0.1` / `http://localhost` / `http://[::1]`）。
    LoopbackApp {
        id: String,
        title: String,
        url: String,
        /// 可选：健康探测相对路径（如 `/api/health`）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        health_path: Option<String>,
        /// 可选：未启动时一键拉起的动作（`actions[].id` 或 `automations[].id`）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_action: Option<String>,
    },
}

/// 直接跑命令，或交给一个 agent 按说明干。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ActionRun {
    Command(CommandRun),
    Agent(AgentRun),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommandRun {
    /// 在登录 shell 里跑。
    pub command: String,
}

/// 交给 agent 干。要写发件箱、状态页这类经 `untread` MCP 的事，角色得是开会话的
/// （`main`、`patrol` …）；`draft`、`triage` 这类一次性调用关工具、没有 MCP，只能出一段文字。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentRun {
    pub prompt: String,
    /// 空 = 项目的默认角色。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<RoleName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectRoles {
    /// 项目里新开线程默认用的角色；空 = `main`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<RoleName>,
    /// 巡检用的角色；空 = `patrol`。只能选只读角色：这份文件 agent 也能代写，
    /// 放开就等于 agent 能把巡检改成可写（README Q1）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patrol: Option<ReadOnlyRole>,
}

/// 只读模式的角色（`SessionMode::ReadOnly`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReadOnlyRole {
    Patrol,
    Review,
}

impl From<ReadOnlyRole> for RoleName {
    fn from(r: ReadOnlyRole) -> Self {
        match r {
            ReadOnlyRole::Patrol => RoleName::Patrol,
            ReadOnlyRole::Review => RoleName::Review,
        }
    }
}

/// 外发渠道。以我名义的没有 `confirm` 字段：底线 1 不能在文件里关掉。
/// 机器人名义只能用 [`BotChannelSpec`]：没有机器人邮箱，`as: bot` 写邮件在 schema 层就过不去（README Q13）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "as", rename_all = "snake_case", deny_unknown_fields)]
pub enum OutboundSpec {
    Owner {
        id: OutboundId,
        channel: ChannelSpec,
    },
    Bot {
        id: OutboundId,
        channel: BotChannelSpec,
        /// 默认 true（照 kickoff 先确认）；false = 直接发 ※。
        #[serde(default = "default_true")]
        confirm: bool,
    },
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChannelSpec {
    FeishuChat {
        /// 群的显示名。
        chat: String,
    },
    FeishuDm {
        /// 人的显示名或 `people.yaml` 里的键。
        person: String,
    },
    Email {
        /// 收件人；可写 `people.yaml` 里的键。
        to: Vec<String>,
        #[serde(default)]
        cc: Vec<String>,
    },
    GithubComment {
        /// 指向 `sources` 里的 github 源。
        source: SourceId,
    },
    GitlabComment {
        source: SourceId,
    },
}

/// 机器人名义能用的渠道：[`ChannelSpec`] 去掉 `email`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BotChannelSpec {
    FeishuChat {
        /// 群的显示名。
        chat: String,
    },
    FeishuDm {
        /// 人的显示名或 `people.yaml` 里的键。
        person: String,
    },
    GithubComment {
        /// 指向 `sources` 里的 github 源。
        source: SourceId,
    },
    GitlabComment {
        source: SourceId,
    },
}

/// 群内无人值守协作者的触发方式（Issue #507）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GroupAgentTrigger {
    /// 仅当消息明确 `@机器人` 时触发（默认，最安静）。
    #[default]
    OnMention,
    /// 白名单成员在群内发言即触发（配防抖合并短时连发）。
    All,
}

/// 群内无人值守协作者声明（Issue #507）：放在 `ut-project.yaml` 中，agent 可代写，
/// 但主在未收到 owner 的一次性 `glance` 确认前不会激活；修改群名/白名单/触发模式/渠道后须重审。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupAgentSpec {
    pub id: String,
    /// 绑定的飞书群显示名（不写 `oc_` 内部 ID）。
    pub chat: String,
    /// 触发模式：默认 `on_mention`。
    #[serde(default)]
    pub trigger: GroupAgentTrigger,
    /// 允许唤醒干活的发言人显示名白名单（必填非空；不写 `ou_` 内部 ID）。
    pub allowed_senders: Vec<String>,
    /// 绑定的机器人外发渠道 id（须为同群 `as: bot` 的 `outbound[].id`）。
    pub outbound: OutboundId,
    /// 可选：相对项目根的工作目录（空 = 项目根；禁止路径穿越）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// 短时连发合并防抖秒数（默认 8，上限 60）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debounce_secs: Option<u32>,
    /// 单群每小时最多触发 run 次数（默认 12，上限 60）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs_per_hour: Option<u32>,
    /// 给群协作者的附加工作守则与背景说明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// 默认启用；设为 false 时暂停实时唤醒。
    #[serde(default = "default_true")]
    pub enabled: bool,
}
