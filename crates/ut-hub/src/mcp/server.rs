//! `untread` MCP server built on the official `rmcp` SDK (12 §3.2, §7.1).
//!
//! Exposes two entrypoints that share the exact same token verification, capability matrix,
//! `self_access` audit logging, and secret redaction:
//! 1. [`UntreadMcpSession`]: implements [`rmcp::ServerHandler`] for direct MCP transports
//!    (stdio, Unix socket, in-process duplex, bridge pipes).
//! 2. [`UntreadMcp::handle_node_call`]: handles `/node/v1` [`McpCall`] frames from a node bridge
//!    and returns [`McpResult`].

use std::borrow::Cow;
use std::sync::Arc;

use rmcp::ErrorData as McpError;
use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    ToolAnnotations,
};
use rmcp::service::{RequestContext, RoleServer};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ut_protocol::api::types::{OutboundId, ProjectId, SecretToken, TsMs};
use ut_protocol::api::views::{ChannelKind, Identity, OutboxMeta};
use ut_protocol::node::{McpCall, McpResult};

use super::outbox::{EnqueueOutboxRequest, OutboxPort};
use super::policy::{
    ToolAccess, ToolId, evaluate_tool, is_private_memory_path, normalize_rel_path,
    record_self_access,
};
use super::redact::SecretRegistry;
use super::token::{
    TokenAuthority, TokenError, VerifiedRun, origin_to_str, scope_to_str, venue_to_str,
};
use crate::config::roles::RolesHandle;
use crate::store::Store;

/// Hub-side `untread` MCP service shared across all active run sessions and `/node/v1` bridges.
#[derive(Clone)]
pub struct UntreadMcp {
    store: Store,
    tokens: TokenAuthority,
    roles: RolesHandle,
    outbox: Arc<dyn OutboxPort>,
    secrets: Arc<SecretRegistry>,
}

impl std::fmt::Debug for UntreadMcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UntreadMcp")
            .field("store", &self.store)
            .field("tokens", &self.tokens)
            .field("secrets", &self.secrets)
            .finish_non_exhaustive()
    }
}

impl UntreadMcp {
    pub fn new(
        store: Store,
        tokens: TokenAuthority,
        roles: RolesHandle,
        outbox: Arc<dyn OutboxPort>,
        secrets: Arc<SecretRegistry>,
    ) -> Self {
        Self {
            store,
            tokens,
            roles,
            outbox,
            secrets,
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn tokens(&self) -> &TokenAuthority {
        &self.tokens
    }

    pub fn roles(&self) -> &RolesHandle {
        &self.roles
    }

    pub fn outbox(&self) -> &Arc<dyn OutboxPort> {
        &self.outbox
    }

    pub fn secrets(&self) -> &Arc<SecretRegistry> {
        &self.secrets
    }

    /// Creates an [`rmcp::ServerHandler`] bound to a single run's [`SecretToken`].
    /// Every `tools/list` and `tools/call` re-verifies the token against [`TokenAuthority`].
    pub fn session(&self, token: SecretToken) -> UntreadMcpSession {
        UntreadMcpSession {
            mcp: self.clone(),
            token,
            now_override_ms: None,
        }
    }

    /// Lists only the tools permitted for the verified run's `(origin_kind, self_scope)`.
    /// Invalid/expired/revoked tokens receive an empty tool list (fail closed).
    pub async fn list_tools_for_token(
        &self,
        token: &SecretToken,
        now_override_ms: Option<TsMs>,
    ) -> Result<Vec<Tool>, TokenError> {
        let verified = self.tokens.verify(token, now_override_ms).await?;
        Ok(ToolId::ALL
            .into_iter()
            .filter(|&tool| {
                evaluate_tool(verified.origin_kind, verified.self_scope, tool).is_allowed()
            })
            .map(tool_definition)
            .collect())
    }

    /// Handles a `/node/v1` [`McpCall`] frame from a node bridge and returns [`McpResult`].
    /// Never logs `call.token` or raw secret values.
    pub async fn handle_node_call(&self, call: McpCall) -> McpResult {
        self.handle_node_call_at(call, None).await
    }

    /// Same as [`Self::handle_node_call`] with an optional clock override for deterministic tests.
    pub async fn handle_node_call_at(
        &self,
        call: McpCall,
        now_override_ms: Option<TsMs>,
    ) -> McpResult {
        match self
            .dispatch_raw(&call.token, &call.tool, call.args, now_override_ms)
            .await
        {
            Ok(payload) => McpResult {
                call_id: call.call_id,
                ok: true,
                result: self.secrets.redact_json(&payload),
            },
            Err(err_msg) => McpResult {
                call_id: call.call_id,
                ok: false,
                result: json!({ "error": self.secrets.redact(&err_msg) }),
            },
        }
    }

    /// Core auth + capability check + tool execution shared by `rmcp::ServerHandler` and `/node/v1`.
    async fn dispatch_raw(
        &self,
        token: &SecretToken,
        raw_tool_name: &str,
        args: Value,
        now_override_ms: Option<TsMs>,
    ) -> Result<Value, String> {
        let run = self
            .tokens
            .verify(token, now_override_ms)
            .await
            .map_err(|e| format!("unauthorized: {e}"))?;

        let Some(tool) = ToolId::from_name(raw_tool_name) else {
            return Err(format!("unknown tool: {raw_tool_name}"));
        };

        let access = evaluate_tool(run.origin_kind, run.self_scope, tool);
        tracing::debug!(
            run_id = %run.run_id,
            lane = %run.lane,
            origin = origin_to_str(run.origin_kind),
            scope = scope_to_str(run.self_scope),
            tool = tool.name(),
            grant = access.grant_label(),
            "mcp tool dispatch"
        );

        if let ToolAccess::Deny(reason) = access {
            if tool.is_self_tool() {
                let target = extract_target_hint(tool, &args);
                let _ = record_self_access(
                    &self.store,
                    &run,
                    tool.name(),
                    &target,
                    "denied",
                    Some(reason),
                )
                .await;
            }
            return Err(format!("denied: {reason}"));
        }

        // Defense in depth for path-based memory tools: private paths (`self/`, `VOICE.md`, `self.yaml`,
        // `birth*`, `body/`, `studies/`, `timeline*`) require `ToolAccess::Full` (`Owner + Full`).
        if matches!(tool, ToolId::MemoryRead | ToolId::MemoryWrite)
            && let Some(raw_path) = args.get("path").and_then(Value::as_str)
        {
            let Some(rel) = normalize_rel_path(raw_path) else {
                return Err("invalid path: must be relative inside agent-home".to_owned());
            };
            if is_private_memory_path(&rel) && access != ToolAccess::Full {
                let reason =
                    "private self/ path requires owner DM or client session (SelfScope::Full)";
                let _ = record_self_access(
                    &self.store,
                    &run,
                    tool.name(),
                    &rel,
                    "denied",
                    Some(reason),
                )
                .await;
                return Err(format!("denied: {reason}"));
            }
        }

        self.execute_tool(&run, tool, access, args).await
    }

    async fn execute_tool(
        &self,
        run: &VerifiedRun,
        tool: ToolId,
        access: ToolAccess,
        args: Value,
    ) -> Result<Value, String> {
        match tool {
            ToolId::Whoami => Ok(json!({
                "lane": run.lane,
                "run": run.run_id,
                "origin": origin_to_str(run.origin_kind),
                "venue": venue_to_str(run.venue),
                "self_scope": scope_to_str(run.self_scope),
                "attempt": run.attempt,
                "epoch": run.epoch,
                "node": run.node_id,
            })),

            ToolId::Send => self.exec_send(run, args).await,

            ToolId::RolesList => {
                let table = self.roles.current();
                let roles: Vec<Value> = table
                    .all()
                    .into_iter()
                    .map(|r| {
                        json!({
                            "role": r.role,
                            "agent": r.agent,
                            "model": r.model,
                            "node": r.node,
                            "defaulted": r.defaulted,
                        })
                    })
                    .collect();
                Ok(json!({
                    "snapshot_id": table.snapshot_id,
                    "roles": roles,
                }))
            }

            // Wired in PR ② (`memory` + `gix` + §4.3 managed rules) and PR ③ (progress/events/messages/waiting).
            ToolId::SelfProfile | ToolId::SelfRead | ToolId::SelfWrite | ToolId::SelfList => {
                let target = extract_target_hint(tool, &args);
                let _ = record_self_access(
                    &self.store,
                    run,
                    tool.name(),
                    &target,
                    access.grant_label(),
                    Some("memory backend not yet attached"),
                )
                .await;
                Err(format!(
                    "tool {} authorized (grant={}), but memory backend is not attached yet",
                    tool.name(),
                    access.grant_label()
                ))
            }

            ToolId::MemoryRead
            | ToolId::MemoryWrite
            | ToolId::MemorySearch
            | ToolId::RulesRead
            | ToolId::RulesWrite
            | ToolId::ProgressUpdate
            | ToolId::ProgressGet
            | ToolId::EventsQuery
            | ToolId::MessagesSearch
            | ToolId::WaitingList => Err(format!(
                "tool {} authorized (grant={}), implementation pending in follow-up PR",
                tool.name(),
                access.grant_label()
            )),
        }
    }

    async fn exec_send(&self, run: &VerifiedRun, args: Value) -> Result<Value, String> {
        let params: SendArgs =
            serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;

        let identity = params.identity.unwrap_or(Identity::Bot);
        // Baseline 1: sends as owner ALWAYS require confirmation regardless of caller flags.
        let confirm_required = match identity {
            Identity::Owner => true,
            Identity::Bot => params.confirm_required.unwrap_or(true),
        };
        let target_display = params
            .target_display
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| params.target_ref.clone());

        let req = EnqueueOutboxRequest {
            project_id: params.project_id,
            origin_lane: run.lane.clone(),
            origin_run: run.run_id.clone(),
            origin_kind: run.origin_kind,
            origin_label: format!(
                "{}@{}",
                origin_to_str(run.origin_kind),
                venue_to_str(run.venue)
            ),
            outbound_id: params.outbound_id,
            channel: params.channel,
            target_ref: params.target_ref,
            target_display,
            identity,
            confirm_required,
            body: params.body,
            meta: params.meta.unwrap_or_default(),
            send_by: params.send_by,
        };
        req.validate().map_err(|e| e.to_string())?;

        let enqueued = self.outbox.enqueue(req).await.map_err(|e| e.to_string())?;

        Ok(json!({
            "outbox_id": enqueued.outbox_id,
            "status": enqueued.status,
            "approval_id": enqueued.approval_id,
            "content_hash": enqueued.content_hash,
            "confirm_required": enqueued.confirm_required,
            "note": "Queued in outbox (queued_unsent). The message has NOT been sent yet; do not tell the user it was sent.",
        }))
    }
}

/// An [`rmcp::ServerHandler`] session bound to one run's [`SecretToken`].
#[derive(Clone)]
pub struct UntreadMcpSession {
    mcp: UntreadMcp,
    token: SecretToken,
    now_override_ms: Option<TsMs>,
}

impl std::fmt::Debug for UntreadMcpSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UntreadMcpSession")
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl UntreadMcpSession {
    /// Overrides the wall clock for deterministic expiry testing.
    pub fn with_now_override(mut self, now_ms: TsMs) -> Self {
        self.now_override_ms = Some(now_ms);
        self
    }
}

impl ServerHandler for UntreadMcpSession {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("untread", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "UnTread hub MCP server. Outbound messages via untread.send always return queued_unsent and are not delivered until approved.",
            )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        match self
            .mcp
            .list_tools_for_token(&self.token, self.now_override_ms)
            .await
        {
            Ok(tools) => Ok(ListToolsResult {
                tools,
                ..Default::default()
            }),
            Err(_) => {
                // Fail closed: an invalid/expired/revoked token sees zero tools.
                Ok(ListToolsResult::default())
            }
        }
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let args = request
            .arguments
            .map(Value::Object)
            .unwrap_or_else(|| json!({}));
        let result = match self
            .mcp
            .dispatch_raw(&self.token, &request.name, args, self.now_override_ms)
            .await
        {
            Ok(val) => {
                let redacted = self.mcp.secrets.redact_json(&val);
                let text = serde_json::to_string(&redacted).unwrap_or_else(|_| "{}".to_owned());
                CallToolResult::success(vec![ContentBlock::text(text)])
            }
            Err(err_msg) => {
                let redacted = self.mcp.secrets.redact(&err_msg);
                CallToolResult::error(vec![ContentBlock::text(redacted)])
            }
        };
        Ok(result.into())
    }
}

// ---------------------------------------------------------------- Tool parameter schemas

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
struct EmptyArgs {}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct SendArgs {
    /// Outbound channel: `feishu_chat`, `feishu_dm`, `email`, `github_comment`, `gitlab_comment`.
    channel: ChannelKind,
    /// Target identifier in the channel.
    target_ref: String,
    /// Human-readable target display name shown on approval cards (no raw internal IDs).
    #[serde(default)]
    target_display: Option<String>,
    /// Message body to draft into the outbox.
    body: String,
    /// Sending identity: `owner` (always requires approval) or `bot` (default `bot`).
    #[serde(default)]
    identity: Option<Identity>,
    /// Confirmation flag for `bot` sends (ignored and forced `true` for `owner` sends).
    #[serde(default)]
    confirm_required: Option<bool>,
    #[serde(default)]
    project_id: Option<ProjectId>,
    #[serde(default)]
    outbound_id: Option<OutboundId>,
    #[serde(default)]
    meta: Option<OutboxMeta>,
    #[serde(default)]
    send_by: Option<TsMs>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct PathReadArgs {
    /// Path relative to `agent-home` (e.g. `self/habits.md` or `work/notes.md`).
    path: String,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    max_chars: Option<usize>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct PathWriteArgs {
    /// Path relative to `agent-home`.
    path: String,
    /// Full UTF-8 content to write and commit.
    content: String,
    /// Short git commit message describing why this change was made.
    #[serde(default)]
    commit_message: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct MemorySearchArgs {
    query: String,
    #[serde(default)]
    limit: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct RulesWriteArgs {
    /// Full Markdown body for the single-source-of-truth long-term rules (§4.3).
    content: String,
    #[serde(default)]
    commit_message: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ProgressUpdateArgs {
    goal: String,
    done: String,
    next: String,
    #[serde(default)]
    constraints: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ProgressGetArgs {
    /// Optional lane id; defaults to the current run's lane.
    #[serde(default)]
    lane: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct EventsQueryArgs {
    #[serde(default)]
    days: Option<u32>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    level: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct MessagesSearchArgs {
    query: String,
    #[serde(default)]
    surface: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct WaitingListArgs {
    #[serde(default)]
    limit: Option<u32>,
}

fn schema_for<T: JsonSchema>() -> Arc<JsonObject> {
    let root = schemars::schema_for!(T);
    let obj = serde_json::to_value(root)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    Arc::new(obj)
}

fn tool_definition(tool: ToolId) -> Tool {
    let (description, input_schema, read_only) = match tool {
        ToolId::Whoami => (
            "Report the bound UnTread lane, run, origin, venue, and self_scope (never reveals tokens).",
            schema_for::<EmptyArgs>(),
            true,
        ),
        ToolId::Send => (
            "Enqueue an outbound message draft into the hub outbox. Always returns queued_unsent; owner sends require approval.",
            schema_for::<SendArgs>(),
            false,
        ),
        ToolId::SelfProfile => (
            "Read the owner's full birth info and natal chart profile (owner DM/client only).",
            schema_for::<EmptyArgs>(),
            true,
        ),
        ToolId::SelfRead => (
            "Read a page under self/ (full in owner DM/client; capped 1-2 line summary in group/workbench).",
            schema_for::<PathReadArgs>(),
            true,
        ),
        ToolId::SelfWrite => (
            "Write and commit a page under self/ (owner DM/client only).",
            schema_for::<PathWriteArgs>(),
            false,
        ),
        ToolId::SelfList => (
            "List items under self/ with brief summaries (item-level for scoped runs).",
            schema_for::<EmptyArgs>(),
            true,
        ),
        ToolId::MemoryRead => (
            "Read a page from agent-home memory (private self/ paths require owner DM/client).",
            schema_for::<PathReadArgs>(),
            true,
        ),
        ToolId::MemoryWrite => (
            "Write and commit a page into agent-home memory git repo.",
            schema_for::<PathWriteArgs>(),
            false,
        ),
        ToolId::MemorySearch => (
            "Full-text search agent-home memory filtered by caller visibility.",
            schema_for::<MemorySearchArgs>(),
            true,
        ),
        ToolId::RulesRead => (
            "Read the single-source-of-truth long-term rules (§4.3) and its managed hash.",
            schema_for::<EmptyArgs>(),
            true,
        ),
        ToolId::RulesWrite => (
            "Update and commit the long-term rules (§4.3; owner DM/client only; rejects secrets).",
            schema_for::<RulesWriteArgs>(),
            false,
        ),
        ToolId::ProgressUpdate => (
            "Append a new versioned progress record (goal, done, next, constraints) for this lane (§4.7).",
            schema_for::<ProgressUpdateArgs>(),
            false,
        ),
        ToolId::ProgressGet => (
            "Fetch the latest progress record for the current (or specified) lane (§4.7).",
            schema_for::<ProgressGetArgs>(),
            true,
        ),
        ToolId::EventsQuery => (
            "Query tracked events/matters from ut.db (scoped to work domain outside owner DM/client).",
            schema_for::<EventsQueryArgs>(),
            true,
        ),
        ToolId::MessagesSearch => (
            "Search ingested messages via FTS5/LIKE with internal IDs resolved to display names.",
            schema_for::<MessagesSearchArgs>(),
            true,
        ),
        ToolId::WaitingList => (
            "List items currently waiting on the owner (approvals, awaiting_auth outbox, deliveries, tasks).",
            schema_for::<WaitingListArgs>(),
            true,
        ),
        ToolId::RolesList => (
            "Inspect the hub's resolved role -> agent table.",
            schema_for::<EmptyArgs>(),
            true,
        ),
    };

    let mut def = Tool::new(
        Cow::Borrowed(tool.name()),
        Cow::Borrowed(description),
        input_schema,
    );
    def.annotations = Some(ToolAnnotations::new().read_only(read_only));
    def
}

fn extract_target_hint(tool: ToolId, args: &Value) -> String {
    if let Some(path) = args.get("path").and_then(Value::as_str) {
        return normalize_rel_path(path).unwrap_or_else(|| "<invalid-path>".to_owned());
    }
    match tool {
        ToolId::SelfProfile => "self.yaml".to_owned(),
        ToolId::SelfList => "self/".to_owned(),
        _ => tool.name().to_owned(),
    }
}
