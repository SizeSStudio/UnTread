//! `untread` MCP 工具的线上约定（12 §3.2、§3.3）：工具名、参数 schema、`tools/list` 的应答形状。
//!
//! 主是唯一真源：节点桥收到 agent 的 `tools/list` 原样转给主（`McpCall.tool = "tools/list"`），
//! 主按令牌的来源和 scope 回可见工具和它们的 JSON Schema。节点不再自带一份工具表，
//! 两边对参数名的理解就不会再分叉（评审 #13：节点曾公布 `channel/target/text`，主曾要 `target_ref/body`；现在统一为 `target/body`）。
//! `untread.send` 只收「目标名 + 正文」：显示名、名字→ID、`reply_to` 归发件箱解析（第二轮分工），
//! agent 不传显示名，也不传内部 ID。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::types::{OutboundId, ProjectId, TsMs};
use crate::api::views::{ChannelKind, Identity, OutboxMeta};

/// `McpCall.tool` 取这个值时，主回 [`ToolsListResult`]，不执行任何工具。
pub const TOOLS_LIST: &str = "tools/list";

/// 主的 `untread` MCP 暴露的全部工具。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum McpTool {
    Whoami,
    Send,
    SelfProfile,
    SelfRead,
    SelfWrite,
    SelfList,
    MemoryRead,
    MemoryWrite,
    MemorySearch,
    RulesRead,
    RulesWrite,
    ProgressUpdate,
    ProgressGet,
    EventsQuery,
    MessagesSearch,
    WaitingList,
    RolesList,
}

impl McpTool {
    /// 固定的列出顺序。
    pub const ALL: [McpTool; 17] = [
        Self::Whoami,
        Self::Send,
        Self::SelfProfile,
        Self::SelfRead,
        Self::SelfWrite,
        Self::SelfList,
        Self::MemoryRead,
        Self::MemoryWrite,
        Self::MemorySearch,
        Self::RulesRead,
        Self::RulesWrite,
        Self::ProgressUpdate,
        Self::ProgressGet,
        Self::EventsQuery,
        Self::MessagesSearch,
        Self::WaitingList,
        Self::RolesList,
    ];

    /// `tools/list` 里公布的名字。
    pub fn name(self) -> &'static str {
        match self {
            Self::Whoami => "untread.whoami",
            Self::Send => "untread.send",
            Self::SelfProfile => "untread.self_profile",
            Self::SelfRead => "untread.self_read",
            Self::SelfWrite => "untread.self_write",
            Self::SelfList => "untread.self_list",
            Self::MemoryRead => "untread.memory_read",
            Self::MemoryWrite => "untread.memory_write",
            Self::MemorySearch => "untread.memory_search",
            Self::RulesRead => "untread.rules_read",
            Self::RulesWrite => "untread.rules_write",
            Self::ProgressUpdate => "untread.progress_update",
            Self::ProgressGet => "untread.progress_get",
            Self::EventsQuery => "untread.events_query",
            Self::MessagesSearch => "untread.messages_search",
            Self::WaitingList => "untread.waiting_list",
            Self::RolesList => "untread.roles_list",
        }
    }

    /// 认 `untread.<名>` 和不带前缀的别名（`self_profile`、`send`、`ut_whoami`……）。
    pub fn from_name(raw: &str) -> Option<Self> {
        let normalized = raw.trim();
        let bare = normalized.strip_prefix("untread.").unwrap_or(normalized);
        match bare {
            "whoami" | "ut_whoami" => Some(Self::Whoami),
            "send" => Some(Self::Send),
            "self_profile" => Some(Self::SelfProfile),
            "self_read" | "self_page" => Some(Self::SelfRead),
            "self_write" => Some(Self::SelfWrite),
            "self_list" => Some(Self::SelfList),
            "memory_read" => Some(Self::MemoryRead),
            "memory_write" => Some(Self::MemoryWrite),
            "memory_search" => Some(Self::MemorySearch),
            "rules_read" => Some(Self::RulesRead),
            "rules_write" => Some(Self::RulesWrite),
            "progress_update" => Some(Self::ProgressUpdate),
            "progress_get" => Some(Self::ProgressGet),
            "events_query" => Some(Self::EventsQuery),
            "messages_search" => Some(Self::MessagesSearch),
            "waiting_list" => Some(Self::WaitingList),
            "roles_list" => Some(Self::RolesList),
            _ => None,
        }
    }

    /// 碰 `self/`、出生信息、命盘的工具：每次调用都要进 `self_access`。
    pub fn is_self_tool(self) -> bool {
        matches!(
            self,
            Self::SelfProfile | Self::SelfRead | Self::SelfWrite | Self::SelfList
        )
    }

    pub fn read_only(self) -> bool {
        !matches!(
            self,
            Self::Send
                | Self::SelfWrite
                | Self::MemoryWrite
                | Self::RulesWrite
                | Self::ProgressUpdate
        )
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Whoami => {
                "Report the bound UnTread lane, run, origin, venue, and self_scope (never reveals tokens)."
            }
            Self::Send => {
                "Enqueue an outbound message draft into the hub outbox. Always returns queued_unsent; owner sends and targets not registered in ut-project.yaml require approval."
            }
            Self::SelfProfile => {
                "Read the owner's full birth info and natal chart profile (owner DM/client only)."
            }
            Self::SelfRead => {
                "Read a page under self/ (full in owner DM/client; elsewhere only its title, size and explicit summary field)."
            }
            Self::SelfWrite => "Write and commit a page under self/ (owner DM/client only).",
            Self::SelfList => {
                "List items under self/ (elsewhere only titles, sizes and explicit summary fields)."
            }
            Self::MemoryRead => {
                "Read a page from agent-home memory (only work/, projects/ and rules.md outside owner DM/client)."
            }
            Self::MemoryWrite => "Write and commit a page into agent-home memory git repo.",
            Self::MemorySearch => {
                "Full-text search agent-home memory filtered by caller visibility."
            }
            Self::RulesRead => {
                "Read the single-source-of-truth long-term rules (§4.3) and its managed hash."
            }
            Self::RulesWrite => {
                "Update and commit the long-term rules (§4.3; owner DM/client only; rejects secrets)."
            }
            Self::ProgressUpdate => {
                "Append a new versioned progress record (goal, done, next, constraints) for this lane (§4.7)."
            }
            Self::ProgressGet => {
                "Fetch the latest progress record for the current lane (other lanes need owner DM/client) (§4.7)."
            }
            Self::EventsQuery => {
                "Query tracked events/matters from ut.db (scoped to work domain outside owner DM/client)."
            }
            Self::MessagesSearch => {
                "Search ingested messages (outside owner DM/client only project chats registered in ut-project.yaml)."
            }
            Self::WaitingList => {
                "List items currently waiting on the owner (outside owner DM/client only this lane and work items)."
            }
            Self::RolesList => "Inspect the hub's resolved role -> agent table.",
        }
    }

    /// 参数的 JSON Schema（`tools/list` 的 `inputSchema`）。
    pub fn input_schema(self) -> Value {
        match self {
            Self::Whoami
            | Self::SelfProfile
            | Self::SelfList
            | Self::RulesRead
            | Self::RolesList => schema_of::<EmptyArgs>(),
            Self::Send => schema_of::<SendArgs>(),
            Self::SelfRead | Self::MemoryRead => schema_of::<PathReadArgs>(),
            Self::SelfWrite | Self::MemoryWrite => schema_of::<PathWriteArgs>(),
            Self::MemorySearch => schema_of::<MemorySearchArgs>(),
            Self::RulesWrite => schema_of::<RulesWriteArgs>(),
            Self::ProgressUpdate => schema_of::<ProgressUpdateArgs>(),
            Self::ProgressGet => schema_of::<ProgressGetArgs>(),
            Self::EventsQuery => schema_of::<EventsQueryArgs>(),
            Self::MessagesSearch => schema_of::<MessagesSearchArgs>(),
            Self::WaitingList => schema_of::<WaitingListArgs>(),
        }
    }

    pub fn spec(self) -> ToolSpec {
        ToolSpec {
            name: self.name().to_owned(),
            description: self.description().to_owned(),
            input_schema: self.input_schema(),
            read_only: self.read_only(),
        }
    }
}

fn schema_of<T: JsonSchema>() -> Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap_or(Value::Null)
}

/// `tools/list` 里的一项。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub read_only: bool,
}

/// `McpCall { tool: "tools/list" }` 的应答（`McpResult.result`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ToolsListResult {
    pub tools: Vec<ToolSpec>,
}

// ---------------------------------------------------------------- 参数

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EmptyArgs {}

/// `untread.send`。拒收未知字段：去掉的 `target_display` / `target_ref` 再传就报错，不静默忽略。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SendArgs {
    /// Outbound channel: `feishu_chat`, `feishu_dm`, `email`, `github_comment`, `gitlab_comment`.
    pub channel: ChannelKind,
    /// Who to send to, by the name the owner knows (a person or chat name), or `<repo>#<number>` for a
    /// comment. Never an internal id: the outbox resolves names and shows its own display name on the
    /// card. For a registered `outbound_id` omit it (ut-project.yaml fixes the target); if given it
    /// must name that target.
    #[serde(default)]
    pub target: Option<String>,
    /// Message body to draft into the outbox.
    pub body: String,
    /// Sending identity: `owner` (always requires approval) or `bot` (default `bot`).
    #[serde(default)]
    pub identity: Option<Identity>,
    /// Can only tighten: `true` asks for confirmation even where ut-project.yaml says it is not needed.
    #[serde(default)]
    pub confirm_required: Option<bool>,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    /// Outbound channel id from ut-project.yaml; decides whether a bot send needs confirmation.
    #[serde(default)]
    pub outbound_id: Option<OutboundId>,
    #[serde(default)]
    pub meta: Option<OutboxMeta>,
    #[serde(default)]
    pub send_by: Option<TsMs>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PathReadArgs {
    /// Path relative to `agent-home` (e.g. `self/habits.md` or `work/notes.md`).
    pub path: String,
    #[serde(default)]
    pub offset: Option<usize>,
    #[serde(default)]
    pub max_chars: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PathWriteArgs {
    /// Path relative to `agent-home`.
    pub path: String,
    /// Full UTF-8 content to write and commit.
    pub content: String,
    /// Short git commit message describing why this change was made.
    #[serde(default)]
    pub commit_message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemorySearchArgs {
    pub query: String,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RulesWriteArgs {
    /// Full Markdown body for the single-source-of-truth long-term rules (§4.3).
    pub content: String,
    #[serde(default)]
    pub commit_message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProgressUpdateArgs {
    pub goal: String,
    pub done: String,
    pub next: String,
    #[serde(default)]
    pub constraints: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProgressGetArgs {
    /// Optional lane id; defaults to the current run's lane. Other lanes need owner DM/client.
    #[serde(default)]
    pub lane: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventsQueryArgs {
    #[serde(default)]
    pub days: Option<u32>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessagesSearchArgs {
    pub query: String,
    #[serde(default)]
    pub surface: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WaitingListArgs {
    #[serde(default)]
    pub limit: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_aliases_resolve() {
        for t in McpTool::ALL {
            assert_eq!(McpTool::from_name(t.name()), Some(t));
        }
        assert_eq!(McpTool::from_name("ut_whoami"), Some(McpTool::Whoami));
        assert_eq!(McpTool::from_name("send"), Some(McpTool::Send));
        assert_eq!(McpTool::from_name(TOOLS_LIST), None);
    }

    #[test]
    fn send_schema_takes_a_target_name_and_body() {
        let s = McpTool::Send.input_schema().to_string();
        assert!(s.contains("\"target\""));
        assert!(s.contains("\"body\""));
        assert!(!s.contains("\"text\""));
        // 显示名和内部 ID 归发件箱：agent 不再能填（第二轮 N3）。
        assert!(!s.contains("\"target_display\""));
        assert!(!s.contains("\"target_ref\""));
        let required = McpTool::Send.input_schema()["required"].clone();
        let req: Vec<&str> = required
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(req.contains(&"channel") && req.contains(&"body"));
        assert!(!req.contains(&"target"));
    }
}
