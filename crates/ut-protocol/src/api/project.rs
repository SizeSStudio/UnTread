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
    /// 项目包含的目录，相对这份文件；空 = 只有文件所在目录。
    #[serde(default)]
    pub dirs: Vec<DirSpec>,
    #[serde(default)]
    pub sources: Vec<SourceSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patrol: Option<PatrolSpec>,
    #[serde(default)]
    pub actions: Vec<ActionSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roles: Option<ProjectRoles>,
    #[serde(default)]
    pub outbound: Vec<OutboundSpec>,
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
    /// 空 = `seat`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeSel>,
    /// 相对项目根；空 = 第一个 `dirs`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// 点了先问一句再跑。
    #[serde(default)]
    pub confirm: bool,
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
    /// 巡检用的角色；空 = `patrol`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patrol: Option<RoleName>,
}

/// 外发渠道。以我名义的没有 `confirm` 字段：底线 1 不能在文件里关掉。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "as", rename_all = "snake_case", deny_unknown_fields)]
pub enum OutboundSpec {
    Owner {
        id: OutboundId,
        channel: ChannelSpec,
    },
    Bot {
        id: OutboundId,
        channel: ChannelSpec,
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
