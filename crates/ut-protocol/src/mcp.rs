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

use sha2::{Digest, Sha256};

use crate::api::types::{AgentSpec, OutboundId, ProjectId, RoleName, TsMs};
use crate::api::views::{ChannelKind, Identity, OutboxMeta};
use crate::node::ManagedRules;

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
    ProjectEventAdd,
    ProjectsList,
    ProjectCreate,
    ProjectUpdate,
    ThreadLaunch,
    ThreadList,
    ThreadRead,
    ThreadSend,
}

impl McpTool {
    /// 固定的列出顺序。
    pub const ALL: [McpTool; 25] = [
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
        Self::ProjectEventAdd,
        Self::ProjectsList,
        Self::ProjectCreate,
        Self::ProjectUpdate,
        Self::ThreadLaunch,
        Self::ThreadList,
        Self::ThreadRead,
        Self::ThreadSend,
    ];

    /// `tools/list` 里公布的名字：不带前缀。服务器本身叫 `untread`，客户端按服务器名加命名空间
    /// （Claude Code 显示为 `mcp__untread__send`）。公布带点的 `untread.whoami` 时，agy 照名字调会被它自己
    /// 拒掉（`not enabled for server untread`），改调 `whoami` 才通（实测 r1 F5）。调用时两种写法都认
    /// （[`Self::from_name`]），旧节点、旧提示词不受影响。
    pub fn name(self) -> &'static str {
        match self {
            Self::Whoami => "whoami",
            Self::Send => "send",
            Self::SelfProfile => "self_profile",
            Self::SelfRead => "self_read",
            Self::SelfWrite => "self_write",
            Self::SelfList => "self_list",
            Self::MemoryRead => "memory_read",
            Self::MemoryWrite => "memory_write",
            Self::MemorySearch => "memory_search",
            Self::RulesRead => "rules_read",
            Self::RulesWrite => "rules_write",
            Self::ProgressUpdate => "progress_update",
            Self::ProgressGet => "progress_get",
            Self::EventsQuery => "events_query",
            Self::MessagesSearch => "messages_search",
            Self::WaitingList => "waiting_list",
            Self::RolesList => "roles_list",
            Self::ProjectEventAdd => "project_event_add",
            Self::ProjectsList => "projects_list",
            Self::ProjectCreate => "project_create",
            Self::ProjectUpdate => "project_update",
            Self::ThreadLaunch => "thread_launch",
            Self::ThreadList => "thread_list",
            Self::ThreadRead => "thread_read",
            Self::ThreadSend => "thread_send",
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
            "project_event_add" => Some(Self::ProjectEventAdd),
            "projects_list" => Some(Self::ProjectsList),
            "project_create" => Some(Self::ProjectCreate),
            "project_update" => Some(Self::ProjectUpdate),
            "thread_launch" | "thread_create" => Some(Self::ThreadLaunch),
            "thread_list" => Some(Self::ThreadList),
            "thread_read" => Some(Self::ThreadRead),
            "thread_send" => Some(Self::ThreadSend),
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
                | Self::ProjectEventAdd
                | Self::ProjectCreate
                | Self::ProjectUpdate
                | Self::ThreadLaunch
                | Self::ThreadSend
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
                "Search the agent-home text index only. Check coverage and each hit's revision. For partial results, narrow the query or read the current page before relying on the snippet."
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
            Self::ProjectEventAdd => {
                "Record a project timeline event (decision, blocker, progress, milestone, note, other) on a work project."
            }
            Self::ProjectsList => {
                "List active work projects (id, slug, name, group, root_path, default_role, node_id, aliases) for targeting threads or project events."
            }
            Self::ProjectCreate => {
                "Create a new active work project (name, optional group, summary, root_path, aliases). Loads ut-project.yaml when root_path contains one. Owner sessions only."
            }
            Self::ProjectUpdate => {
                "Update an existing active work project's metadata (name, group, summary, root_path, aliases). Pass empty string to clear group/summary/root_path or [] to clear aliases. Owner sessions only."
            }
            Self::ThreadLaunch => {
                "Create a new top-level ACP thread/process under a project (or inherit this thread's project) and optionally send an initial message to start its run immediately. Reuse client_request_id on retry for idempotency. Owner sessions only."
            }
            Self::ThreadList => {
                "List threads newest first, optionally filtered by project (id, slug, or name). Outside owner DM/client, returns work-domain threads only."
            }
            Self::ThreadRead => {
                "Read a thread's status and recent timeline items (user prompts, agent replies, notices). Outside owner DM/client, work-domain threads only."
            }
            Self::ThreadSend => {
                "Send a prompt message to an existing thread and wake its ACP run. Refuses Feishu mirrors and console:main; outside owner DM/client, work-domain threads only. Owner sessions only."
            }
        }
    }

    /// 参数的 JSON Schema（`tools/list` 的 `inputSchema`）。
    pub fn input_schema(self) -> Value {
        match self {
            Self::Whoami
            | Self::SelfProfile
            | Self::SelfList
            | Self::RulesRead
            | Self::RolesList
            | Self::ProjectsList => schema_of::<EmptyArgs>(),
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
            Self::ProjectEventAdd => schema_of::<ProjectEventAddArgs>(),
            Self::ProjectCreate => schema_of::<ProjectCreateArgs>(),
            Self::ProjectUpdate => schema_of::<ProjectUpdateArgs>(),
            Self::ThreadLaunch => schema_of::<ThreadLaunchArgs>(),
            Self::ThreadList => schema_of::<ThreadListArgs>(),
            Self::ThreadRead => schema_of::<ThreadReadArgs>(),
            Self::ThreadSend => schema_of::<ThreadSendArgs>(),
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

/// `untread` 服务器的 `send`。拒收未知字段：去掉的 `target_display` / `target_ref` 再传就报错，不静默忽略。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SendArgs {
    /// Outbound channel: `feishu_chat`, `feishu_dm`, `email`, `github_comment`, `gitlab_comment`.
    pub channel: ChannelKind,
    /// Who to send to: a person's or chat's Feishu display name, `owner` for the owner (`feishu_dm`), or
    /// `<repo>#<number>` for a comment. A Feishu id is accepted only if the hub has already seen it in a
    /// message; the card always shows the outbox's own display name. An unknown target is refused with
    /// the names this run may use. For a registered `outbound_id` omit it (ut-project.yaml fixes the
    /// target); if given it must name that target.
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
    /// Raw file SHA-256 (`content_hash` from memory_read or full self_read). Omit only to create. On conflict, re-read and merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_content_hash: Option<String>,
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
    /// Raw file `content_hash` from rules_read (distinct from managed_rules.hash). Omit only to create. On conflict, re-read and merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_content_hash: Option<String>,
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

/// `project_event_add`：往一个工作项目的时间线记一条事件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectEventAddArgs {
    pub project_id: ProjectId,
    /// `decision`, `blocker`, `progress`, `milestone`, `note` or `other`.
    pub category: String,
    pub title: String,
    #[serde(default)]
    pub summary: Option<String>,
    /// Verbatim source text, if any.
    #[serde(default)]
    pub quote: Option<String>,
    /// Unix ms; defaults to now.
    #[serde(default)]
    pub occurred_at: Option<TsMs>,
}

/// `project_create`：新建一个活跃工作项目（仅 owner 会话可调）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectCreateArgs {
    /// Display name of the project (max 120 chars; required unless `root_path` is provided).
    #[serde(default)]
    pub name: Option<String>,
    /// Optional sidebar group name (max 48 chars).
    #[serde(default)]
    pub group: Option<String>,
    /// Optional project summary / definition (max 20,000 chars).
    #[serde(default)]
    pub summary: Option<String>,
    /// Optional local workspace directory path (loads `ut-project.yaml` when present).
    #[serde(default)]
    pub root_path: Option<String>,
    /// Optional display-name aliases used by triage and KB matching (no internal Feishu IDs).
    #[serde(default)]
    pub aliases: Option<Vec<String>>,
}

/// `project_update`：更新已有活跃工作项目的元数据（仅 owner 会话可调）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectUpdateArgs {
    /// Target project id, slug, or display name (from `projects_list`).
    pub project: String,
    /// Optional new display name (max 120 chars; must be non-empty when set).
    #[serde(default)]
    pub name: Option<String>,
    /// Optional sidebar group name (max 48 chars; pass `""` to clear).
    #[serde(default)]
    pub group: Option<String>,
    /// Optional project summary / definition (max 20,000 chars; pass `""` to clear).
    #[serde(default)]
    pub summary: Option<String>,
    /// Optional local workspace directory path (pass `""` to clear; loads `ut-project.yaml` when present).
    #[serde(default)]
    pub root_path: Option<String>,
    /// Optional replacement list of display-name aliases (pass `[]` to clear; no internal Feishu IDs).
    #[serde(default)]
    pub aliases: Option<Vec<String>>,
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

/// `thread_launch`：在指定项目下创建新顶级 ACP 线程并可选立即发首条消息启动运行（参考 t3-code `t3_thread_launch`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadLaunchArgs {
    /// Target project id, slug, or display name. Omit to inherit the caller thread's project.
    #[serde(default)]
    pub project: Option<String>,
    /// Short thread title (max 200 chars).
    pub title: String,
    /// Optional initial prompt; when provided, queues immediately and starts the thread's ACP run.
    #[serde(default)]
    pub message: Option<String>,
    /// Optional session role (`main`, `fallback`, `review`, `patrol`); defaults to project's `default_role` or `main`.
    #[serde(default)]
    pub role: Option<RoleName>,
    /// Optional agent override for this thread (`{ "agent": "claude", "model": "..." }`).
    #[serde(default)]
    pub agent: Option<AgentSpec>,
    /// Optional working directory override; defaults to the project's `root_path`.
    #[serde(default)]
    pub workdir: Option<String>,
    /// Optional git branch; defaults to the project's configured branch for that workdir.
    #[serde(default)]
    pub branch: Option<String>,
    /// Create an isolated git worktree checkout for this thread.
    #[serde(default)]
    pub worktree: bool,
    /// Optional idempotency key; retrying with the same key from the same lane returns the same thread.
    #[serde(default)]
    pub client_request_id: Option<String>,
}

/// `thread_list`：列出线程，按最近活动倒序。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadListArgs {
    /// Optional project filter (id, slug, or display name).
    #[serde(default)]
    pub project: Option<String>,
    /// Include archived threads (default false).
    #[serde(default)]
    pub include_archived: bool,
    /// Max results (default 20, max 100).
    #[serde(default)]
    pub limit: Option<u32>,
}

/// `thread_read`：读取单个线程状态及最近时间线消息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadReadArgs {
    /// Target thread lane id (e.g. `th_...`).
    pub lane: String,
    /// Optional pagination cursor (`in:<id>` or item id) to read older entries.
    #[serde(default)]
    pub before: Option<String>,
    /// Max timeline items to return (default 20, max 100).
    #[serde(default)]
    pub limit: Option<u32>,
}

/// `thread_send`：向已有线程追加一条指令并唤醒其 ACP 进程。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadSendArgs {
    /// Target thread lane id (e.g. `th_...`).
    pub lane: String,
    /// Prompt text to enqueue on the target thread.
    pub message: String,
    /// Optional idempotency key to prevent duplicate enqueue on retry.
    #[serde(default)]
    pub client_request_id: Option<String>,
}

// ---------------------------------------------------------------- §4.3 托管段

/// 用户级规则文件里 UT 管理的那一段：`START{hash}SUFFIX\n正文\nEND`。主和节点都用这几个函数渲染、
/// 拼接、取哈希，格式只有一份（评审 #15）。
pub const MANAGED_START_PREFIX: &str = "<!-- UT:MANAGED:START hash=";
pub const MANAGED_START_SUFFIX: &str = " -->";
pub const MANAGED_END_MARKER: &str = "<!-- UT:MANAGED:END -->";

/// 规则原文的规范形：CRLF 变 LF、去行尾空白、去首尾空行。哈希按它算，两边写法不同也算同一份。
pub fn normalize_rules_text(raw: &str) -> String {
    let lf = raw.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = lf.lines().map(str::trim_end).collect();
    let start = lines
        .iter()
        .position(|l| !l.is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|l| !l.is_empty())
        .map(|i| i + 1)
        .unwrap_or(start);
    if start >= end {
        String::new()
    } else {
        lines[start..end].join("\n")
    }
}

/// 规范形正文的 sha256（小写十六进制）。
pub fn hash_rules_text(text: &str) -> String {
    let digest = Sha256::digest(normalize_rules_text(text).as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// 从原文得到要下发的 [`ManagedRules`]（正文已规范化，哈希按规范形）。
pub fn managed_rules(raw: &str) -> ManagedRules {
    let text = normalize_rules_text(raw);
    let hash = hash_rules_text(&text);
    ManagedRules { hash, text }
}

/// 带标记的整段，不带结尾换行。
pub fn render_managed_block(rules: &ManagedRules) -> String {
    format!(
        "{MANAGED_START_PREFIX}{}{MANAGED_START_SUFFIX}\n{}\n{MANAGED_END_MARKER}",
        rules.hash,
        rules.text.trim()
    )
}

/// 只替换 `existing` 里的托管段，段外原样保留；没有就追加到末尾（空一行）。结果以换行结尾。
pub fn splice_managed_section(existing: &str, rules: &ManagedRules) -> String {
    let block = render_managed_block(rules);
    if let Some(start) = existing.find(MANAGED_START_PREFIX)
        && let Some(end_rel) = existing[start..].find(MANAGED_END_MARKER)
    {
        let end = start + end_rel + MANAGED_END_MARKER.len();
        let mut out = format!("{}{block}{}", &existing[..start], &existing[end..]);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        return out;
    }
    let trimmed = existing.trim_end_matches('\n');
    if trimmed.is_empty() {
        format!("{block}\n")
    } else {
        format!("{trimmed}\n\n{block}\n")
    }
}

/// 现有托管段的哈希（段不完整时 `None`）。
pub fn extract_managed_hash(content: &str) -> Option<String> {
    let start = content.find(MANAGED_START_PREFIX)?;
    let after = &content[start + MANAGED_START_PREFIX.len()..];
    let end = after.find(MANAGED_START_SUFFIX)?;
    let hash = after[..end].trim();
    if hash.is_empty() || !content[start..].contains(MANAGED_END_MARKER) {
        return None;
    }
    Some(hash.to_owned())
}

/// 现有托管段的正文（不含标记，去首尾空白）。
pub fn extract_managed_text(content: &str) -> Option<String> {
    let start = content.find(MANAGED_START_PREFIX)?;
    let header_end = content[start..].find(MANAGED_START_SUFFIX)?;
    let body_start = start + header_end + MANAGED_START_SUFFIX.len();
    let end_rel = content[body_start..].find(MANAGED_END_MARKER)?;
    Some(content[body_start..body_start + end_rel].trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_aliases_resolve() {
        for t in McpTool::ALL {
            assert_eq!(McpTool::from_name(t.name()), Some(t));
            // Published bare (agy refuses a dotted name it lists, r1 F5); the old prefixed form still calls.
            assert!(
                t.name()
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'_'),
                "{}",
                t.name()
            );
            assert_eq!(
                McpTool::from_name(&format!("untread.{}", t.name())),
                Some(t)
            );
        }
        assert_eq!(McpTool::from_name("ut_whoami"), Some(McpTool::Whoami));
        assert_eq!(McpTool::from_name("send"), Some(McpTool::Send));
        assert_eq!(McpTool::from_name(TOOLS_LIST), None);
    }

    #[test]
    fn managed_section_render_splice_hash_round_trip() {
        let r = managed_rules("\r\n\n# Rules  \r\n- be terse\n\n");
        assert_eq!(r.text, "# Rules\n- be terse");
        assert_eq!(r.hash, hash_rules_text("# Rules\n- be terse\n"));
        assert_eq!(r.hash.len(), 64);

        let user = "my own line\n";
        let once = splice_managed_section(user, &r);
        assert!(once.starts_with("my own line\n\n<!-- UT:MANAGED:START hash="));
        assert!(once.ends_with("<!-- UT:MANAGED:END -->\n"));
        assert_eq!(
            extract_managed_hash(&once).as_deref(),
            Some(r.hash.as_str())
        );
        assert_eq!(
            extract_managed_text(&once).as_deref(),
            Some(r.text.as_str())
        );
        // Idempotent, and a new version replaces only the managed part.
        assert_eq!(splice_managed_section(&once, &r), once);
        let r2 = managed_rules("- be kind");
        let twice = splice_managed_section(&once, &r2);
        assert!(twice.starts_with("my own line\n\n"));
        assert_eq!(extract_managed_text(&twice).as_deref(), Some("- be kind"));
        assert_eq!(twice.matches(MANAGED_START_PREFIX).count(), 1);
        assert_eq!(
            splice_managed_section("", &r2),
            format!("{}\n", render_managed_block(&r2))
        );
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

    #[test]
    fn project_create_and_update_schemas_expose_expected_fields() {
        assert!(!McpTool::ProjectCreate.read_only());
        assert!(!McpTool::ProjectUpdate.read_only());

        let create = McpTool::ProjectCreate.input_schema();
        let create_props = create["properties"].as_object().unwrap();
        for key in ["name", "group", "summary", "root_path", "aliases"] {
            assert!(create_props.contains_key(key), "project_create missing `{key}`");
        }

        let update = McpTool::ProjectUpdate.input_schema();
        let update_props = update["properties"].as_object().unwrap();
        for key in ["project", "name", "group", "summary", "root_path", "aliases"] {
            assert!(update_props.contains_key(key), "project_update missing `{key}`");
        }
        let req: Vec<&str> = update["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(req, vec!["project"]);
    }
}
