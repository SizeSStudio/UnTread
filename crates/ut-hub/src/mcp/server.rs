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

use super::life as life_tools;
use super::outbound::{SendContext, check_reply_to, record_sighting, resolve_target};
use super::outbox::{
    EnqueueOutboxRequest, EnqueueOutboxResult, OutboxPort, OutboxPortError, OutboxTarget,
    short_idem_key,
};
use super::policy::{
    ToolAccess, ToolId, allowed_memory_visibilities, audit_self_access, evaluate_tool,
    is_private_memory_path, memory_visibility, normalize_rel_path, scoped_summary, scoped_title,
};
use super::redact::SecretRegistry;
use super::token::{
    TokenAuthority, TokenError, VerifiedRun, ensure_run_live, origin_to_str, scope_to_str,
    venue_to_str,
};
use super::tools;
use crate::config::roles::RolesHandle;
use crate::kb::{KbRouter, KbScope, LegacyKbBridge, evaluate_kb_scope};
use crate::memory::repo::{WriteBase, content_hash};
use crate::memory::{LONG_TERM_RULES_PATH, MemoryRepo, render_managed_block};
use crate::store::{Store, StoreError};

const DEFAULT_MEMORY_MAX_CHARS: usize = 12_000;

/// Hub-side `untread` MCP service shared across all active run sessions and `/node/v1` bridges.
#[derive(Clone)]
pub struct UntreadMcp {
    store: Store,
    tokens: TokenAuthority,
    roles: RolesHandle,
    outbox: Arc<dyn OutboxPort>,
    secrets: Arc<SecretRegistry>,
    memory: Option<Arc<MemoryRepo>>,
    kb: Option<Arc<KbRouter>>,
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
            memory: None,
            kb: None,
        }
    }

    /// Attaches the hub's `agent-home` [`MemoryRepo`] backend (`gix` + FTS5 + §4.3 managed rules).
    pub fn with_memory(mut self, memory: Arc<MemoryRepo>) -> Self {
        self.memory = Some(memory);
        self
    }

    pub fn memory(&self) -> Option<&Arc<MemoryRepo>> {
        self.memory.as_ref()
    }

    pub fn with_legacy_kb(mut self, bridge: Arc<LegacyKbBridge>) -> Self {
        self.kb = Some(Arc::new(KbRouter::new(None, Some((*bridge).clone()))));
        self
    }

    pub fn with_kb(mut self, router: Arc<KbRouter>) -> Self {
        self.kb = Some(router);
        self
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
        let mut tools: Vec<Tool> = visible_tools(&verified).map(tool_definition).collect();
        if self.kb.is_some() && kb_ceiling(&verified).is_ok() {
            tools.extend(KB_TOOL_NAMES.into_iter().map(tool_definition_kb));
        }
        Ok(tools)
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
        let run = match self.verify_for(token, Some(caller), now_override_ms).await {
            Ok(run) => run,
            // A warm session lists what an owner run on its lane would see; it can call nothing.
            Err(e) => self
                .tokens
                .verify_warm_list(token, caller, now_override_ms)
                .await
                .map_err(|_| e)?,
        };
        let tools: Vec<ToolSpec> = visible_tools(&run).map(ToolId::spec).collect();
        // The node bridge's shared protocol schema is intentionally kept stable. KB names are
        // accepted by dispatch and published through the direct rmcp session, while legacy nodes
        // continue to parse every advertised item as `ut_protocol::mcp::McpTool`.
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

        if let Some(kb_name) = kb_tool_name(raw_tool_name) {
            return self.dispatch_kb(&run, kb_name, args).await;
        }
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

            ToolId::SelfProfile => self.exec_self_profile(run, access).await,
            ToolId::SelfRead => self.exec_self_read(run, access, args).await,
            ToolId::SelfWrite => self.exec_self_write(run, access, args).await,
            ToolId::SelfList => self.exec_self_list(run, access).await,
            ToolId::MemoryRead => self.exec_memory_read(run, access, args).await,
            ToolId::MemoryWrite => self.exec_memory_write(run, access, args).await,
            ToolId::MemorySearch => self.exec_memory_search(run, args).await,
            ToolId::RulesRead => self.exec_rules_read().await,
            ToolId::RulesWrite => self.exec_rules_write(run, args).await,

            ToolId::ProgressUpdate => {
                let params: ut_protocol::mcp::ProgressUpdateArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                tools::exec_progress_update(
                    &self.store,
                    run,
                    params.goal,
                    params.done,
                    params.next,
                    params.constraints,
                )
                .await
            }
            ToolId::ProgressGet => {
                let params: ut_protocol::mcp::ProgressGetArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                tools::exec_progress_get(&self.store, run, &access, params.lane).await
            }
            ToolId::EventsQuery => {
                let params: ut_protocol::mcp::EventsQueryArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                tools::exec_events_query(
                    &self.store,
                    access,
                    params.days,
                    params.source,
                    params.level,
                    params.state,
                    params.query,
                    params.limit,
                )
                .await
            }
            ToolId::MessagesSearch => {
                let params: ut_protocol::mcp::MessagesSearchArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                tools::exec_messages_search(
                    &self.store,
                    &access,
                    params.query,
                    params.surface,
                    params.limit,
                )
                .await
            }
            ToolId::ProjectEventAdd => {
                let params: ut_protocol::mcp::ProjectEventAddArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                tools::exec_project_event_add(&self.store, run, &access, params).await
            }
            ToolId::WaitingList => {
                let params: ut_protocol::mcp::WaitingListArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                tools::exec_waiting_list(&self.store, run, &access, params.limit).await
            }
            ToolId::ProjectsList => tools::exec_projects_list(&self.store).await,
            ToolId::ProjectCreate => {
                let params: ut_protocol::mcp::ProjectCreateArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                tools::exec_project_create(&self.store, run, params).await
            }
            ToolId::ProjectUpdate => {
                let params: ut_protocol::mcp::ProjectUpdateArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                tools::exec_project_update(&self.store, run, params).await
            }
            ToolId::ThreadLaunch => {
                let params: ut_protocol::mcp::ThreadLaunchArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                tools::exec_thread_launch(&self.store, run, &access, params, call_id).await
            }
            ToolId::ThreadList => {
                let params: ut_protocol::mcp::ThreadListArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                tools::exec_thread_list(&self.store, &access, params).await
            }
            ToolId::ThreadRead => {
                let params: ut_protocol::mcp::ThreadReadArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                tools::exec_thread_read(&self.store, run, &access, params).await
            }
            ToolId::ThreadSend => {
                let params: ut_protocol::mcp::ThreadSendArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                tools::exec_thread_send(&self.store, run, &access, params, call_id).await
            }
            ToolId::LifeWorkbenchGet => {
                let params: ut_protocol::mcp::LifeWorkbenchGetArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                life_tools::exec_life_workbench_get(&self.store, run, &access, params).await
            }
            ToolId::LifeNoteAdd => {
                let params: ut_protocol::mcp::LifeNoteAddArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                life_tools::exec_life_note_add(&self.store, run, &access, params).await
            }
            ToolId::BodyLogAdd => {
                let params: ut_protocol::mcp::BodyLogAddArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                life_tools::exec_body_log_add(&self.store, run, &access, params).await
            }
            ToolId::OutlookSubmit => {
                let params: ut_protocol::mcp::OutlookSubmitArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                life_tools::exec_outlook_submit(
                    &self.store,
                    self.memory.as_ref(),
                    run,
                    &access,
                    params,
                )
                .await
            }
            ToolId::OutlookRevisit => {
                let params: ut_protocol::mcp::OutlookRevisitArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                life_tools::exec_outlook_revisit(&self.store, run, &access, params).await
            }
            ToolId::ReviewSubmit => {
                let params: ut_protocol::mcp::ReviewSubmitArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                life_tools::exec_review_submit(&self.store, run, &access, params).await
            }
            ToolId::SelfItemSave => {
                let params: ut_protocol::mcp::SelfItemSaveArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                life_tools::exec_self_item_save(&self.store, run, &access, params).await
            }
            ToolId::NoticingRecord => {
                let params: ut_protocol::mcp::NoticingRecordArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                life_tools::exec_noticing_record(
                    &self.store,
                    self.memory.as_ref(),
                    run,
                    &access,
                    params,
                )
                .await
            }
            ToolId::LensCast => {
                let params: ut_protocol::mcp::LensCastArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                life_tools::exec_lens_cast(&self.store, run, &access, params).await
            }
            ToolId::ReadingRevisit => {
                let params: ut_protocol::mcp::ReadingRevisitArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                life_tools::exec_reading_revisit(&self.store, run, &access, params).await
            }
            ToolId::CrosscheckCreate => {
                let params: ut_protocol::mcp::CrosscheckCreateArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                life_tools::exec_crosscheck_create(&self.store, run, &access, params).await
            }
            ToolId::CrosscheckRevisit => {
                let params: ut_protocol::mcp::CrosscheckRevisitArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                life_tools::exec_crosscheck_revisit(&self.store, run, &access, params).await
            }
            ToolId::FollowupSet => {
                let params: ut_protocol::mcp::FollowupSetArgs =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                life_tools::exec_followup_set(&self.store, run, &access, params).await
            }
        }
    }

    async fn dispatch_kb(
        &self,
        run: &VerifiedRun,
        name: &str,
        args: Value,
    ) -> Result<Value, String> {
        let ceiling = kb_ceiling(run)?;
        let requested = KbScope::parse(args.get("scope").and_then(Value::as_str))?;
        if !ceiling.allows(requested) {
            return Err("denied: requested KB scope exceeds caller scope ceiling".into());
        }
        let Some(router) = &self.kb else {
            return Ok(json!({
                "offline": true,
                "reason": "native ut-kb and legacy KB are unavailable",
                "provenance": {"source":"offline","freshness":"offline","last_updated_at":null,"migration_epoch":"rust-v030","scope":requested.as_str(),"capture_queue_pending":0}
            }));
        };
        router.call(requested, name, &args)
    }

    fn require_memory(&self) -> Result<&Arc<MemoryRepo>, String> {
        self.memory
            .as_ref()
            .ok_or_else(|| "memory backend is not attached to UntreadMcp".to_owned())
    }

    /// Birth info / chart profile. The matrix lets only `Owner + Full` get here.
    async fn exec_self_profile(
        &self,
        run: &VerifiedRun,
        access: ToolAccess,
    ) -> Result<Value, String> {
        let mem = self.require_memory()?;
        if access != ToolAccess::Full {
            return Err("denied: self_profile needs owner DM or client".to_owned());
        }
        audit_self_access(
            &self.store,
            run,
            ToolId::SelfProfile.name(),
            "self.yaml",
            access.grant_label(),
            None,
        )
        .await?;
        match mem.read_self_profile().await.map_err(|e| e.to_string())? {
            Some(doc) => Ok(json!({
                "found": true,
                "path": doc.path,
                "parsed": doc.parsed,
                "raw_yaml": doc.raw_yaml,
                "history": doc.history,
            })),
            None => Ok(json!({ "found": false })),
        }
    }

    /// Owner-private path for `self_read` / `self_write`: bare names live under `self/`.
    fn self_path(raw: &str) -> Result<String, String> {
        let raw = raw.trim();
        let prefixed = if raw.starts_with("self/") || raw == "self.yaml" || raw == "VOICE.md" {
            raw.to_owned()
        } else {
            format!("self/{raw}")
        };
        let rel = normalize_rel_path(&prefixed)
            .ok_or_else(|| "invalid path: must be relative under self/".to_owned())?;
        if !is_private_memory_path(&rel) {
            return Err("self_read / self_write only touch private self/ paths".to_owned());
        }
        Ok(rel)
    }

    /// `Full`: the text. `Scoped`: file name, size and the explicit `ut_summary:` field only — the same
    /// rule as `self_list`, and nothing at all beyond title/size for birth/profile files, so
    /// `self_read` cannot be used to get round `self_profile` (review #3).
    async fn exec_self_read(
        &self,
        run: &VerifiedRun,
        access: ToolAccess,
        args: Value,
    ) -> Result<Value, String> {
        let mem = self.require_memory()?;
        let params: ut_protocol::mcp::PathReadArgs =
            serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
        let rel = Self::self_path(&params.path)?;
        if let ToolAccess::Deny(r) = access {
            return Err(format!("denied: {r}"));
        }
        audit_self_access(
            &self.store,
            run,
            ToolId::SelfRead.name(),
            &rel,
            access.grant_label(),
            None,
        )
        .await?;
        let Some(page) = mem.read_page(&rel).await.map_err(|e| e.to_string())? else {
            return Err(format!("not found: {rel}"));
        };
        // ※ Round 3 new finding 6: outside `Full` the title is the file name, never a body line.
        let title = if access == ToolAccess::Full {
            page.title.clone()
        } else {
            scoped_title(&page.path)
        };
        let mut out = json!({
            "path": page.path,
            "title": title,
            "grant": access.grant_label(),
            "bytes": page.bytes,
        });
        if access == ToolAccess::Full {
            out["content_hash"] = json!(content_hash(page.content.as_bytes()));
            out["content"] = json!(slice_chars(
                &page.content,
                params.offset.unwrap_or(0),
                params.max_chars.unwrap_or(DEFAULT_MEMORY_MAX_CHARS),
            ));
        } else {
            out["summary"] = json!(scoped_summary(&page.path, &page.content));
            out["note"] = json!("只给标题和摘要字段：这一轮读不了整份");
        }
        Ok(out)
    }

    async fn exec_self_write(
        &self,
        run: &VerifiedRun,
        access: ToolAccess,
        args: Value,
    ) -> Result<Value, String> {
        let mem = self.require_memory()?;
        let params: ut_protocol::mcp::PathWriteArgs =
            serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
        let rel = Self::self_path(&params.path)?;
        if access != ToolAccess::Full {
            return Err("denied: self_write needs owner DM or client".to_owned());
        }
        audit_self_access(
            &self.store,
            run,
            ToolId::SelfWrite.name(),
            &rel,
            access.grant_label(),
            None,
        )
        .await?;
        let msg = params
            .commit_message
            .unwrap_or_else(|| format!("self: update {rel}"));
        let res = mem
            .write_with_base(
                &rel,
                &params.content,
                &msg,
                WriteBase::Match(params.expected_content_hash),
                Some(live_run_guard(run)),
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok(json!({
            "path": res.path,
            "commit_sha": res.commit_sha,
            "content_hash": res.content_hash,
            "bytes": res.bytes,
        }))
    }

    async fn exec_self_list(&self, run: &VerifiedRun, access: ToolAccess) -> Result<Value, String> {
        let mem = self.require_memory()?;
        audit_self_access(
            &self.store,
            run,
            ToolId::SelfList.name(),
            "self/",
            access.grant_label(),
            None,
        )
        .await?;
        let mut items = mem.list_prefix("self").await.map_err(|e| e.to_string())?;
        if let Some(p) = mem
            .read_page("self.yaml")
            .await
            .map_err(|e| e.to_string())?
        {
            items.insert(
                0,
                crate::memory::MemoryListItem {
                    path: p.path,
                    title: p.title,
                    visibility: p.visibility,
                    bytes: p.bytes,
                    summary: None,
                },
            );
        }
        // ※ Round 3 new finding 6: an H1 can carry birth data (`# 1990-01-01 …`); outside `Full`
        // owner-private entries show only their file name (summary only from `ut_summary:`).
        if access != ToolAccess::Full {
            for item in items
                .iter_mut()
                .filter(|i| i.visibility == crate::memory::MemoryVisibility::Owner)
            {
                item.title = scoped_title(&item.path);
            }
        }
        Ok(json!({
            "grant": access.grant_label(),
            "items": items,
        }))
    }

    /// Visibility was already checked in `dispatch_raw` before anything was read.
    async fn exec_memory_read(
        &self,
        run: &VerifiedRun,
        access: ToolAccess,
        args: Value,
    ) -> Result<Value, String> {
        let mem = self.require_memory()?;
        let params: ut_protocol::mcp::PathReadArgs =
            serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
        let rel = normalize_rel_path(&params.path)
            .ok_or_else(|| "invalid path: must be relative inside agent-home".to_owned())?;
        let vis = memory_visibility(&rel);
        if !allowed_memory_visibilities(run.origin_kind, run.self_scope).contains(&vis) {
            return Err("denied: this memory path is owner-only".to_owned());
        }
        if vis == "owner" {
            audit_self_access(
                &self.store,
                run,
                ToolId::MemoryRead.name(),
                &rel,
                access.grant_label(),
                None,
            )
            .await?;
        }
        let Some(page) = mem.read_page(&rel).await.map_err(|e| e.to_string())? else {
            return Err(format!("not found: {rel}"));
        };
        Ok(json!({
            "path": page.path,
            "title": page.title,
            "visibility": page.visibility,
            "bytes": page.bytes,
            "content_hash": content_hash(page.content.as_bytes()),
            "content": slice_chars(
                &page.content,
                params.offset.unwrap_or(0),
                params.max_chars.unwrap_or(DEFAULT_MEMORY_MAX_CHARS),
            ),
        }))
    }

    async fn exec_memory_write(
        &self,
        run: &VerifiedRun,
        access: ToolAccess,
        args: Value,
    ) -> Result<Value, String> {
        let mem = self.require_memory()?;
        let params: ut_protocol::mcp::PathWriteArgs =
            serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
        let rel = normalize_rel_path(&params.path)
            .ok_or_else(|| "invalid path: must be relative inside agent-home".to_owned())?;
        // Only `rules.md` itself goes through the rules channel (same gate as
        // `untread.rules_write`); `rules/…` is an ordinary path with ordinary visibility (N13).
        if rel == LONG_TERM_RULES_PATH {
            if access != ToolAccess::Full {
                return Err(
                    "denied: writing long-term rules requires owner DM or client session"
                        .to_owned(),
                );
            }
            let (res, managed) = mem
                .write_rules_with_base(
                    &params.content,
                    params.commit_message.as_deref(),
                    WriteBase::Match(params.expected_content_hash),
                    Some(live_run_guard(run)),
                )
                .await
                .map_err(|e| e.to_string())?;
            return Ok(json!({
                "path": res.path,
                "commit_sha": res.commit_sha,
                "content_hash": res.content_hash,
                "bytes": res.bytes,
                "managed_rules": managed,
            }));
        }
        let vis = memory_visibility(&rel);
        if !allowed_memory_visibilities(run.origin_kind, run.self_scope).contains(&vis) {
            return Err(format!(
                "denied: cannot write visibility '{vis}' in this session"
            ));
        }
        if vis == "owner" {
            audit_self_access(
                &self.store,
                run,
                ToolId::MemoryWrite.name(),
                &rel,
                access.grant_label(),
                None,
            )
            .await?;
        }
        let msg = params
            .commit_message
            .unwrap_or_else(|| format!("memory: update {rel}"));
        let res = mem
            .write_with_base(
                &rel,
                &params.content,
                &msg,
                WriteBase::Match(params.expected_content_hash),
                Some(live_run_guard(run)),
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok(json!({
            "path": res.path,
            "commit_sha": res.commit_sha,
            "content_hash": res.content_hash,
            "bytes": res.bytes,
            "visibility": res.visibility,
        }))
    }

    async fn exec_memory_search(&self, run: &VerifiedRun, args: Value) -> Result<Value, String> {
        let mem = self.require_memory()?;
        let params: ut_protocol::mcp::MemorySearchArgs =
            serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
        let vis = allowed_memory_visibilities(run.origin_kind, run.self_scope);
        let search = mem
            .search_with_coverage(&params.query, vis, params.limit.unwrap_or(20))
            .await
            .map_err(|e| e.to_string())?;
        let hits = &search.hits;
        // N9: a `Full` search that returns owner-private snippets is a `self/` read like any other;
        // no audit row, no result.
        for hit in hits.iter().filter(|h| h.visibility == "owner") {
            audit_self_access(
                &self.store,
                run,
                ToolId::MemorySearch.name(),
                &hit.path,
                ToolAccess::Full.grant_label(),
                None,
            )
            .await?;
        }
        Ok(json!({
            "source": "agent_home",
            "visibilities": vis,
            "hits": hits,
            "coverage": search.coverage,
        }))
    }

    async fn exec_rules_read(&self) -> Result<Value, String> {
        let mem = self.require_memory()?;
        let (managed, hash) = mem
            .read_rules_with_hash()
            .await
            .map_err(|e| e.to_string())?;
        let block = render_managed_block(&managed);
        Ok(json!({
            "path": LONG_TERM_RULES_PATH,
            "content_hash": hash,
            "managed_rules": managed,
            "managed_block": block,
        }))
    }

    async fn exec_rules_write(&self, run: &VerifiedRun, args: Value) -> Result<Value, String> {
        let mem = self.require_memory()?;
        let params: ut_protocol::mcp::RulesWriteArgs =
            serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
        let (res, managed) = mem
            .write_rules_with_base(
                &params.content,
                params.commit_message.as_deref(),
                WriteBase::Match(params.expected_content_hash),
                Some(live_run_guard(run)),
            )
            .await
            .map_err(|e| e.to_string())?;
        let block = render_managed_block(&managed);
        Ok(json!({
            "path": res.path,
            "commit_sha": res.commit_sha,
            "content_hash": res.content_hash,
            "bytes": res.bytes,
            "managed_rules": managed,
            "managed_block": block,
        }))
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

        let (enqueued, replayed, sighting_cards_changed) = self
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
                    allow_bot_whitelist: identity == Identity::Bot
                        && params.confirm_required != Some(true)
                        && run.origin_kind != ut_protocol::api::types::OriginKind::Other,
                    owner_ref: outbox.owner_ref().map(str::to_owned),
                };
                let target =
                    resolve_target(tx, &params, identity, &ctx).map_err(SendError::Refused)?;
                let sighting_cards_changed = record_sighting(tx, &run.lane, &target)?;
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
                    return Ok((existing, true, sighting_cards_changed));
                }
                let hint_kind = crate::outbox::names_kind(req.channel);
                // The lane's own project, not a caller-supplied one: the hint must not read across projects.
                let hint_project = ctx.lane_project.clone();
                // The outbox counts the side effect (`note_side_effect`) exactly once.
                let enqueued = match outbox.enqueue_tx(tx, req) {
                    Err(OutboxPortError::UnknownTarget(msg)) => {
                        return Err(SendError::Refused(unknown_target_message(
                            tx,
                            &msg,
                            hint_kind,
                            hint_project.as_ref(),
                            ctx.full,
                        )?));
                    }
                    other => other?,
                };
                Ok::<(EnqueueOutboxResult, bool, bool), SendError>((
                    enqueued,
                    false,
                    sighting_cards_changed,
                ))
            })
            .await
            .map_err(|e| e.to_string())?;
        if sighting_cards_changed || !enqueued.confirm_required {
            self.outbox.notify_cards_changed();
        }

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

/// N10: a memory write lands only if the run is still live (and its seat epoch unchanged) in the
/// same `ut.db` transaction that indexes it; otherwise the commit is rolled back.
fn live_run_guard(run: &VerifiedRun) -> crate::memory::WriteGuard {
    let run = run.clone();
    Box::new(move |tx| ensure_run_live(tx, &run).map_err(|e| format!("run no longer live: {e}")))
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

/// How many names an unresolved send lists back: enough to pick from, short enough to read.
const KNOWN_NAMES_HINT: usize = 12;

/// The outbox's "cannot resolve" plus the names this run may use (a live run in r3 spent 15 calls
/// guessing). Outside owner DM/client only the lane's project bindings are listed: the name cache spans
/// the owner's own chats.
fn unknown_target_message(
    tx: &crate::store::WriteTx<'_>,
    msg: &str,
    kind: Option<&str>,
    project: Option<&ProjectId>,
    full: bool,
) -> Result<String, StoreError> {
    let Some(kind) = kind else {
        return Ok(msg.to_owned());
    };
    let names = crate::outbox::known_target_names(
        tx,
        kind,
        project.map(|p| p.0.as_str()),
        full,
        KNOWN_NAMES_HINT,
    )?;
    Ok(if names.is_empty() {
        format!("{msg} No {kind} names are known to this run yet.")
    } else {
        let list: Vec<String> = names.iter().map(|n| format!("「{n}」")).collect();
        format!("{msg} Known {kind}s: {}", list.join(" "))
    })
}

/// Tools the verified run may call, in canonical order (`tools/list` on both entrypoints).
fn visible_tools(run: &VerifiedRun) -> impl Iterator<Item = ToolId> + '_ {
    ToolId::ALL
        .into_iter()
        .filter(|&tool| evaluate_tool(run.origin_kind, run.self_scope, tool).is_allowed())
}

const KB_TOOL_NAMES: [&str; 10] = [
    "kb_overview",
    "kb_search",
    "kb_browse",
    "kb_outline",
    "kb_read_chunk",
    "kb_claims",
    "kb_evidence_bundle",
    "kb_entity",
    "kb_graph",
    "kb_people",
];

fn kb_tool_name(raw: &str) -> Option<&'static str> {
    let bare = raw.trim().strip_prefix("untread.").unwrap_or(raw.trim());
    KB_TOOL_NAMES.iter().copied().find(|name| *name == bare)
}

fn kb_ceiling(run: &VerifiedRun) -> Result<KbScope, String> {
    let origin = origin_to_str(run.origin_kind);
    let self_scope = scope_to_str(run.self_scope);
    let lane_domain = if matches!(origin, "job" | "system") {
        "work"
    } else {
        "owner"
    };
    evaluate_kb_scope(origin, lane_domain, self_scope)
}

fn kb_schema(name: &str) -> Value {
    let mut props = serde_json::Map::new();
    props.insert(
        "scope".into(),
        json!({"type":"string","enum":["owner","non_sensitive","work_only"]}),
    );
    match name {
        "kb_search" => {
            props.insert("query".into(), json!({"type":"string"}));
            props.insert("domain".into(), json!({"type":"string"}));
            props.insert(
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":50}),
            );
            props.insert("token_budget".into(), json!({"type":"integer","minimum":1}));
        }
        "kb_browse" => {
            for key in ["entity_id", "domain", "kind", "lifecycle"] {
                props.insert(key.into(), json!({"type":"string"}));
            }
            props.insert(
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":100}),
            );
        }
        "kb_outline" | "kb_read_chunk" => {
            props.insert("artifact_id".into(), json!({"type":"string"}));
            props.insert(
                "expected_version".into(),
                json!({"type":"string","description":"Use the version from the kb_search hit (search.version) to read the same revision."}),
            );
            if name == "kb_read_chunk" {
                props.insert("chunk_id".into(), json!({"type":"integer"}));
            }
        }
        "kb_claims" => {
            props.insert("entity_id".into(), json!({"type":"string"}));
            props.insert("artifact_id".into(), json!({"type":"string"}));
            props.insert(
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":200}),
            );
        }
        "kb_evidence_bundle" => {
            props.insert("entity_id".into(), json!({"type":"string"}));
            props.insert(
                "max_docs".into(),
                json!({"type":"integer","minimum":1,"maximum":50}),
            );
        }
        "kb_entity" => {
            props.insert("entity_id".into(), json!({"type":"string"}));
            props.insert("query".into(), json!({"type":"string"}));
            props.insert("include_inferred".into(), json!({"type":"boolean"}));
            props.insert(
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":100}),
            );
        }
        "kb_graph" => {
            props.insert("entity_id".into(), json!({"type":"string"}));
            props.insert("query".into(), json!({"type":"string"}));
            props.insert("target_entity_id".into(), json!({"type":"string"}));
            props.insert(
                "depth".into(),
                json!({"type":"integer","minimum":1,"maximum":2}),
            );
            props.insert(
                "rel_types".into(),
                json!({"type":"array","items":{"type":"string"}}),
            );
            props.insert("include_inferred".into(), json!({"type":"boolean"}));
            props.insert(
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":120}),
            );
        }
        "kb_people" => {
            props.insert("query".into(), json!({"type":"string"}));
            props.insert(
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":100}),
            );
        }
        _ => {}
    }
    json!({"type":"object","properties":props,"additionalProperties":false})
}

fn tool_definition_kb(name: &str) -> Tool {
    let mut tool = Tool::new(
        Cow::Owned(name.to_owned()),
        Cow::Borrowed(
            "Read-only KB query, native Rust first with legacy fallback. For kb_outline and kb_read_chunk, pass the kb_search hit's version as expected_version.",
        ),
        Arc::new(match kb_schema(name) {
            Value::Object(m) => m,
            _ => Default::default(),
        }),
    );
    tool.annotations = Some(ToolAnnotations::new().read_only(true));
    tool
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
                "UnTread hub MCP server. Outbound messages via the send tool always return queued_unsent and are not delivered until approved.",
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

/// Slices `text` by Unicode char count, prepending an explicit truncation header if cut (never silent).
fn slice_chars(text: &str, offset: usize, max_chars: usize) -> String {
    let total = text.chars().count();
    let max_chars = max_chars.max(1);
    let part: String = text.chars().skip(offset).take(max_chars).collect();
    let end = offset.saturating_add(part.chars().count()).min(total);
    if offset > 0 || end < total {
        let next_hint = if end < total {
            format!("，接着读用 offset={end}")
        } else {
            String::new()
        };
        format!("（读到 {end} / 共 {total} 字{next_hint}）\n{part}")
    } else {
        part
    }
}
