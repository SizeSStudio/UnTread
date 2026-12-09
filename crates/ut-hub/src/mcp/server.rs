//! `untread` MCP server built on the official `rmcp` SDK (12 §3.2, §7.1).
//!
//! Exposes two entrypoints that share the exact same token verification, capability matrix,
//! `self_access` audit logging, and secret redaction:
//! 1. [`UntreadMcpSession`]: implements [`rmcp::ServerHandler`] for direct MCP transports
//!    (stdio, Unix socket, in-process duplex, bridge pipes).
//! 2. [`UntreadMcp::handle_node_call`]: handles `/node/v1` [`McpCall`] frames from a node bridge
//!    and returns [`McpResult`]. `tool = "tools/list"` answers with the visible tools and their JSON
//!    Schemas (`ut_protocol::mcp`), the single source the node bridge forwards (review #13).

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
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use ut_protocol::api::types::{DeviceId, ProjectId, SecretToken, SelfScope, TsMs};
use ut_protocol::api::views::Identity;
use ut_protocol::mcp::{SendArgs, TOOLS_LIST, ToolSpec, ToolsListResult};
use ut_protocol::node::{McpCall, McpResult};

use super::outbound::{SendContext, check_reply_to, record_sighting, resolve_target};
use super::outbox::{
    EnqueueOutboxRequest, EnqueueOutboxResult, OutboxPort, OutboxPortError, OutboxTarget,
    short_idem_key,
};
use super::policy::{
    ToolAccess, ToolId, allowed_memory_visibilities, audit_self_access, evaluate_tool,
    memory_visibility, normalize_rel_path,
};
use super::redact::SecretRegistry;
use super::token::{
    TokenAuthority, TokenError, VerifiedRun, origin_to_str, scope_to_str, venue_to_str,
};
use crate::config::roles::RolesHandle;
use crate::store::{Store, StoreError};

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
    /// Invalid/expired/revoked tokens receive an error (callers fail closed with zero tools).
    pub async fn list_tools_for_token(
        &self,
        token: &SecretToken,
        now_override_ms: Option<TsMs>,
    ) -> Result<Vec<Tool>, TokenError> {
        let verified = self.tokens.verify(token, now_override_ms).await?;
        Ok(visible_tools(&verified).map(tool_definition).collect())
    }

    /// Handles a `/node/v1` [`McpCall`] frame from the node `caller` (the authenticated device on
    /// the Noise channel) and returns [`McpResult`]. The token must be bound to `caller`
    /// (review #10). Never logs `call.token` or raw secret values.
    pub async fn handle_node_call(&self, caller: &DeviceId, call: McpCall) -> McpResult {
        self.handle_node_call_at(caller, call, None).await
    }

    /// Same as [`Self::handle_node_call`] with an optional clock override for deterministic tests.
    pub async fn handle_node_call_at(
        &self,
        caller: &DeviceId,
        call: McpCall,
        now_override_ms: Option<TsMs>,
    ) -> McpResult {
        let outcome = if call.tool.trim() == TOOLS_LIST {
            self.node_tools_list(caller, &call.token, now_override_ms)
                .await
        } else {
            self.dispatch_raw(
                &call.token,
                &call.tool,
                call.args,
                Some(call.call_id.as_str()),
                Some(caller),
                now_override_ms,
            )
            .await
        };
        match outcome {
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

    async fn node_tools_list(
        &self,
        caller: &DeviceId,
        token: &SecretToken,
        now_override_ms: Option<TsMs>,
    ) -> Result<Value, String> {
        let run = self
            .verify_for(token, Some(caller), now_override_ms)
            .await?;
        let tools: Vec<ToolSpec> = visible_tools(&run).map(ToolId::spec).collect();
        serde_json::to_value(ToolsListResult { tools }).map_err(|e| e.to_string())
    }

    async fn verify_for(
        &self,
        token: &SecretToken,
        caller: Option<&DeviceId>,
        now_override_ms: Option<TsMs>,
    ) -> Result<VerifiedRun, String> {
        let run = self
            .tokens
            .verify(token, now_override_ms)
            .await
            .map_err(|e| format!("unauthorized: {e}"))?;
        if caller.is_some_and(|c| *c != run.node_id) {
            return Err("unauthorized: bridge token is bound to another node".to_owned());
        }
        Ok(run)
    }

    /// Core auth + capability check + tool execution shared by `rmcp::ServerHandler` and `/node/v1`.
    /// `call_id` keys idempotency of side-effecting tools; `caller` is the node on `/node/v1`.
    async fn dispatch_raw(
        &self,
        token: &SecretToken,
        raw_tool_name: &str,
        args: Value,
        call_id: Option<&str>,
        caller: Option<&DeviceId>,
        now_override_ms: Option<TsMs>,
    ) -> Result<Value, String> {
        let run = self.verify_for(token, caller, now_override_ms).await?;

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
                audit_self_access(
                    &self.store,
                    &run,
                    tool.name(),
                    &target,
                    "denied",
                    Some(reason),
                )
                .await?;
            }
            return Err(format!("denied: {reason}"));
        }

        // Defense in depth for path-based memory tools, before anything reads or writes disk: the
        // path's visibility (closed by default, review #5) must be one this run may see.
        if matches!(tool, ToolId::MemoryRead | ToolId::MemoryWrite)
            && let Some(raw_path) = args.get("path").and_then(Value::as_str)
        {
            let Some(rel) = normalize_rel_path(raw_path) else {
                return Err("invalid path: must be relative inside agent-home".to_owned());
            };
            let vis = memory_visibility(&rel);
            if !allowed_memory_visibilities(run.origin_kind, run.self_scope).contains(&vis) {
                let reason = "this memory path is owner-only (needs owner DM or client session)";
                if vis == "owner" {
                    audit_self_access(&self.store, &run, tool.name(), &rel, "denied", Some(reason))
                        .await?;
                }
                return Err(format!("denied: {reason}"));
            }
        }

        self.execute_tool(&run, tool, access, args, call_id).await
    }

    async fn execute_tool(
        &self,
        run: &VerifiedRun,
        tool: ToolId,
        access: ToolAccess,
        args: Value,
        call_id: Option<&str>,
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

            ToolId::Send => self.exec_send(run, args, call_id).await,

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
                audit_self_access(
                    &self.store,
                    run,
                    tool.name(),
                    &target,
                    access.grant_label(),
                    Some("memory backend not yet attached"),
                )
                .await?;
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

    /// Queues an outbound draft. In one `ut.db` transaction: return the row already queued for this
    /// call (retry), else hand "target + body + idempotency key" to the outbox, which resolves
    /// names, counts the run's side effect and inserts (review #12, round 2 division of work).
    /// Confirmation comes from `ut-project.yaml` once the owner confirmed it (※ review #11, N2, N5).
    pub(super) async fn exec_send(
        &self,
        run: &VerifiedRun,
        args: Value,
        call_id: Option<&str>,
    ) -> Result<Value, String> {
        let params: SendArgs =
            serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
        let identity = params.identity.unwrap_or(Identity::Bot);
        // Without a caller-supplied id there is nothing to dedupe on: give each call its own key.
        let call_key = match call_id {
            Some(id) => id.to_owned(),
            None => {
                let mut b = [0u8; 16];
                getrandom::fill(&mut b).map_err(|e| e.to_string())?;
                hex::encode(b)
            }
        };
        let run = run.clone();
        let outbox = Arc::clone(&self.outbox);

        let (enqueued, replayed) = self
            .store
            .write(move |tx| {
                // Round 3 #6 (N10): the seat may have moved since the token was verified; check it
                // in this transaction (`note_side_effect` in the outbox covers the run itself).
                if let Some(epoch) = run.epoch {
                    let seat: Option<i64> = tx
                        .query_row("SELECT epoch FROM seat WHERE role = 'main'", [], |r| {
                            r.get(0)
                        })
                        .optional()
                        .map_err(StoreError::from)?;
                    if seat != Some(epoch as i64) {
                        return Err(SendError::Refused(
                            "seat epoch changed; nothing was queued".to_owned(),
                        ));
                    }
                }
                let lane_project: Option<String> = tx
                    .query_row(
                        "SELECT project_id FROM lanes WHERE id = ?1",
                        [&run.lane.0],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(StoreError::from)?
                    .flatten();
                let ctx = SendContext {
                    lane_project: lane_project.map(ProjectId),
                    full: run.self_scope == SelfScope::Full,
                };
                let target =
                    resolve_target(tx, &params, identity, &ctx).map_err(SendError::Refused)?;
                record_sighting(tx, &run.lane, &target)?;
                let meta = params.meta.unwrap_or_default();
                // Round 2 N4 / round 3 new finding 8: a send that skips confirmation may only reply
                // inside its own target (DM: a p2p message from the target person).
                // TODO(#364): the outbox checks this itself; drop this call once it is merged.
                if !target.confirm_required
                    && let (Some(reply_to), OutboxTarget::Ref(target_ref)) =
                        (meta.reply_to.as_deref(), &target.target)
                {
                    check_reply_to(tx, params.channel, reply_to, target_ref)
                        .map_err(SendError::Refused)?;
                }
                let mut req = EnqueueOutboxRequest {
                    project_id: target.project_id,
                    origin_lane: run.lane.clone(),
                    origin_run: run.run_id.clone(),
                    origin_kind: run.origin_kind,
                    origin_label: format!(
                        "{}@{}",
                        origin_to_str(run.origin_kind),
                        venue_to_str(run.venue)
                    ),
                    outbound_id: target.outbound_id,
                    channel: params.channel,
                    target: target.target,
                    identity,
                    confirm_required: target.confirm_required,
                    body: params.body,
                    meta,
                    send_by: params.send_by,
                    idem_key: String::new(),
                };
                // The request is part of the key: request ids restart per bridge connection, so a
                // reused id with different content must not swallow a new message. Hashed and cut
                // to the channel's 50-character limit on this side (round 2).
                let mut raw = format!("{}\n{call_key}\n", run.run_id.0).into_bytes();
                raw.extend_from_slice(&req.request_preimage());
                req.idem_key = short_idem_key("mcp:", &raw);
                req.validate()?;
                if let Some(existing) = outbox.find_tx(tx, &req.idem_key)? {
                    return Ok((existing, true));
                }
                // The outbox counts the side effect (`note_side_effect`) exactly once.
                let enqueued = outbox.enqueue_tx(tx, req)?;
                Ok::<(EnqueueOutboxResult, bool), SendError>((enqueued, false))
            })
            .await
            .map_err(|e| e.to_string())?;

        Ok(json!({
            "outbox_id": enqueued.outbox_id,
            "status": enqueued.status,
            "approval_id": enqueued.approval_id,
            "content_hash": enqueued.content_hash,
            "confirm_required": enqueued.confirm_required,
            "replayed": replayed,
            "note": "Queued in outbox (queued_unsent). The message has NOT been sent yet; do not tell the user it was sent.",
        }))
    }
}

/// Error inside the `untread.send` write transaction (any `Err` rolls it back).
#[derive(Debug, thiserror::Error)]
enum SendError {
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Outbox(#[from] OutboxPortError),
    #[error("store: {0}")]
    Store(#[from] StoreError),
}

/// Tools the verified run may call, in canonical order (`tools/list` on both entrypoints).
fn visible_tools(run: &VerifiedRun) -> impl Iterator<Item = ToolId> + '_ {
    ToolId::ALL
        .into_iter()
        .filter(|&tool| evaluate_tool(run.origin_kind, run.self_scope, tool).is_allowed())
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
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let args = request
            .arguments
            .map(Value::Object)
            .unwrap_or_else(|| json!({}));
        let call_id = context.id.to_string();
        let result = match self
            .mcp
            .dispatch_raw(
                &self.token,
                &request.name,
                args,
                Some(call_id.as_str()),
                None,
                self.now_override_ms,
            )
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

// ---------------------------------------------------------------- Tool definitions

/// rmcp `Tool` from the shared spec in `ut_protocol::mcp` (same names and schemas the node sees).
fn tool_definition(tool: ToolId) -> Tool {
    let schema: JsonObject = match tool.input_schema() {
        Value::Object(m) => m,
        _ => JsonObject::new(),
    };
    let mut def = Tool::new(
        Cow::Borrowed(tool.name()),
        Cow::Borrowed(tool.description()),
        Arc::new(schema),
    );
    def.annotations = Some(ToolAnnotations::new().read_only(tool.read_only()));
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
