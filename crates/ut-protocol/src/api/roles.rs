//! `roles.yaml`：角色 → agent（12 §2.1）。`docs/tech/v030/roles.schema.json` 由这里生成。
//!
//! 一条记录只有 `{ agent, model?, node? }`：没有档位、端点、Key 池（D5）。
//! 原生工具开不开、用哪个权限模式不在文件里，按角色写死在代码：
//! 这份文件 agent 也能代写，放进来就等于 agent 能给自己放宽。

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::project::NodeSel;
use super::types::{AgentId, RoleName};

/// `roles.yaml` 的根。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RolesFile {
    /// 文件格式版本，现在是 1。
    pub version: u32,
    /// 没写的角色用代码里的默认（README「角色默认」）。
    pub roles: BTreeMap<RoleName, RoleBinding>,
}

/// 一个角色绑哪个 agent。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoleBinding {
    pub agent: AgentChoice,
    /// 交给 agent 的模型名，原样传；空 = agent 自己的默认。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 在哪跑。`lens_read`、`dream` 只能是 `hub`，写别的主拒绝加载。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeSel>,
    /// 怎么定下来的（如「2026-12 init 比测胜出」），给人看。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 固定一个 agent，或「和产出方不同的那家」（`review` 用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum AgentChoice {
    Fixed(AgentId),
    OtherThanProducer(OtherThanProducer),
}

/// 按顺序取第一个和产出方不同的 agent。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OtherThanProducer {
    pub other_than_producer: Vec<AgentId>,
}
