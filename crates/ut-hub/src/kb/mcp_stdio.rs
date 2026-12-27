//! Standalone OS-read-only stdio MCP server for native Rust `ut-kb` (`ut kb mcp`).
//!
//! Reuses the workspace's pinned `rmcp` SDK (`transport-async-rw`) and [`NativeKbBridge`] so
//! desktop/CLI clients (Antigravity, Claude Code, Codex, Alma/herdr) query `ut-kb.sqlite` and
//! `ut-decisions.sqlite` strictly over OS-level read-only handles per call with fail-closed scope
//! narrowing.
//!
//! When explicitly enabled (`--allow-decision-inbox`) under `KbScope::Owner`, `ut_record_decision`
//! performs ONLY a bounded `O_APPEND` write to `$UT_HOME/decisions/inbox.ndjson` (never opening
//! SQLite for write).

use std::borrow::Cow;
use std::sync::Arc;

use rmcp::ErrorData as McpError;
use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    ToolAnnotations,
};
use rmcp::service::{RequestContext, RoleServer};
use serde_json::{Value, json};
use ut_kb::decisions::{DecisionInput, append_inbox_proposal};

use super::{KbScope, NativeKbBridge};

/// Canonical read-only KB + Personal Context MCP tools (13 original `kb_*` + 3 high-level primitives).
pub const KB_MCP_TOOL_NAMES: [&str; 16] = [
    "kb_overview",
    "kb_recent",
    "kb_timeline",
    "kb_browse",
    "kb_search",
    "kb_outline",
    "kb_read_chunk",
    "kb_claims",
    "kb_people",
    "kb_views",
    "kb_evidence_bundle",
    "kb_entity",
    "kb_graph",
    "ut_context_pack",
    "ut_decision_recall",
    "ut_pending_replies",
];

/// Controlled inbox-append decision tool (exposed ONLY under `KbScope::Owner` + `--allow-decision-inbox`).
pub const UT_RECORD_DECISION_TOOL: &str = "ut_record_decision";

/// Parses a scope string strictly (`owner | owner_full | non_sensitive | work_only`).
pub fn parse_kb_scope(raw: &str) -> Result<KbScope, String> {
    match raw.trim() {
        "owner" | "owner_full" => Ok(KbScope::Owner),
        "non_sensitive" => Ok(KbScope::NonSensitive),
        "work_only" => Ok(KbScope::WorkOnly),
        other => Err(format!(
            "invalid KB scope {other:?} (expected owner, owner_full, non_sensitive, or work_only)"
        )),
    }
}

/// Strictly narrows `requested` within `ceiling`; callers can never widen beyond `ceiling`.
pub fn narrow_scope(ceiling: KbScope, requested: Option<&str>) -> Result<KbScope, String> {
    let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(ceiling);
    };
    let req = parse_kb_scope(raw)?;
    if ceiling.allows(req) {
        Ok(req)
    } else {
        Err(format!(
            "requested scope '{}' exceeds server ceiling '{}'",
            req.as_str(),
            ceiling.as_str()
        ))
    }
}

pub fn kb_tool_description(name: &str) -> &'static str {
    match name {
        "kb_overview" => {
            "L0 overview of native ut-kb: counts of domains, entities, canonical artifacts, chunks, events, and claims."
        }
        "kb_recent" => {
            "List recently added or modified canonical artifacts in the last N days (normalized across ms/s timestamps)."
        }
        "kb_timeline" => {
            "Chronological append-only timeline of events and decisions, excluding noise and non-canonical artifacts by default."
        }
        "kb_browse" => {
            "L1 browse artifacts by target (entity ID, entity name, or domain), or by explicit entity_id/domain/kind/lifecycle."
        }
        "kb_search" => {
            "Read-only FTS5 search over canonical chunks with scope gate, token budget, and completeness metadata."
        }
        "kb_outline" => {
            "Document outline tree with chunk IDs, headings, and token estimates. Pass expected_version from kb_search to pin revision."
        }
        "kb_read_chunk" => {
            "L2 precision chunk read for a specific artifact_id (and optional chunk_id / expected_version)."
        }
        "kb_claims" => {
            "Query temporal/epistemic claims by topic, status, entity_id, artifact_id, or domain."
        }
        "kb_people" => {
            "Directory of collaborator/person entities with work roster profiles, staffing workload (FTE/locks/next 8 weeks), and filters (status: idle|overloaded|on_leave|active|offboarded, tag, project, org)."
        }
        "kb_views" => {
            "Inspect isolated observer viewpoints/external references separated from canonical facts."
        }
        "kb_evidence_bundle" => {
            "Canonical evidence bundle for an entity (excludes private_self and chat/mail noise)."
        }
        "kb_entity" => {
            "Ontology entity card with aliases, linked artifacts, relations, and owner-only private profile when available."
        }
        "kb_graph" => {
            "Ontology neighborhood / shortest-path graph view starting from an entity_id or query."
        }
        "ut_context_pack" => {
            "One-shot deterministic Personal Context pack: anchor entity, related historical decisions & calibration lessons, active claims, time-decayed facts, and timeline within strict token budget."
        }
        "ut_decision_recall" => {
            "Read-only recall of historical decisions (including current optimistic-lock version) and calibration lessons (prioritizing verified miss/partial pitfalls) under strict scope isolation."
        }
        "ut_pending_replies" => {
            "Deterministic 0-LLM pending-reply scanner over IM/chat conversations (feishu_dm, wechat_dm, and active key groups) whose latest effective message was not sent by the owner, strictly gated by ScopeFilter."
        }
        "ut_record_decision" => {
            "Owner-only controlled proposal append to decisions inbox.ndjson with optional optimistic-lock expected_version pre-check (never opens SQLite for write; synced serially by ut kb decision sync)."
        }
        _ => "Read-only native Rust ut-kb query tool.",
    }
}

pub fn kb_tool_schema(name: &str) -> Value {
    let mut props = serde_json::Map::new();
    if name != UT_RECORD_DECISION_TOOL {
        props.insert(
            "scope".into(),
            json!({"type":"string","enum":["owner","owner_full","non_sensitive","work_only"]}),
        );
    }
    let mut required: Vec<&str> = Vec::new();
    match name {
        "kb_overview" => {
            for key in ["include_legacy", "include_superseded", "include_drafts"] {
                props.insert(key.into(), json!({"type":"boolean"}));
            }
        }
        "kb_recent" => {
            props.insert(
                "days".into(),
                json!({"type":"integer","minimum":1,"maximum":365,"description":"Lookback window in days (default 7)."}),
            );
            props.insert("category".into(), json!({"type":"string"}));
            props.insert("domain".into(), json!({"type":"string"}));
            props.insert("entity_id".into(), json!({"type":"string"}));
            for key in ["include_legacy", "include_superseded", "include_drafts"] {
                props.insert(key.into(), json!({"type":"boolean"}));
            }
            props.insert(
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":100}),
            );
        }
        "kb_timeline" => {
            for key in ["kind", "agent", "domain", "entity_id", "query", "q"] {
                props.insert(key.into(), json!({"type":"string"}));
            }
            props.insert("decisions_only".into(), json!({"type":"boolean"}));
            for key in ["include_legacy", "include_superseded", "include_drafts"] {
                props.insert(key.into(), json!({"type":"boolean"}));
            }
            props.insert(
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":500}),
            );
        }
        "kb_search" => {
            props.insert("query".into(), json!({"type":"string"}));
            props.insert("domain".into(), json!({"type":"string"}));
            props.insert("entity_id".into(), json!({"type":"string"}));
            for key in ["include_legacy", "include_superseded", "include_drafts"] {
                props.insert(key.into(), json!({"type":"boolean"}));
            }
            props.insert(
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":50}),
            );
            props.insert("token_budget".into(), json!({"type":"integer","minimum":1}));
            required.push("query");
        }
        "kb_browse" => {
            for key in ["target", "entity_id", "domain", "kind", "lifecycle"] {
                props.insert(key.into(), json!({"type":"string"}));
            }
            for key in ["include_legacy", "include_superseded", "include_drafts"] {
                props.insert(key.into(), json!({"type":"boolean"}));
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
                json!({"type":"string","description":"Use the version from kb_search/kb_recent hit to read the same revision."}),
            );
            if name == "kb_read_chunk" {
                props.insert("chunk_id".into(), json!({"type":"integer"}));
            }
            required.push("artifact_id");
        }
        "kb_claims" => {
            for key in ["topic", "status", "domain", "entity_id", "artifact_id"] {
                props.insert(key.into(), json!({"type":"string"}));
            }
            props.insert("include_rejected".into(), json!({"type":"boolean"}));
            for key in ["include_legacy", "include_superseded", "include_drafts"] {
                props.insert(key.into(), json!({"type":"boolean"}));
            }
            props.insert(
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":200}),
            );
        }
        "kb_views" => {
            for key in ["topic", "observer", "domain"] {
                props.insert(key.into(), json!({"type":"string"}));
            }
            props.insert(
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":300}),
            );
        }
        "kb_evidence_bundle" => {
            props.insert("entity_id".into(), json!({"type":"string"}));
            props.insert(
                "max_docs".into(),
                json!({"type":"integer","minimum":1,"maximum":50}),
            );
            props.insert("max_chars".into(), json!({"type":"integer","minimum":1}));
            required.push("entity_id");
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
                "status".into(),
                json!({"type":"string","enum":["idle","overloaded","on_leave","active","offboarded"]}),
            );
            props.insert("tag".into(), json!({"type":"string"}));
            props.insert("project".into(), json!({"type":"string"}));
            props.insert("org".into(), json!({"type":"string"}));
            props.insert(
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":100}),
            );
        }
        "ut_context_pack" => {
            props.insert(
                "topic".into(),
                json!({"type":"string","minLength":1,"maxLength":240}),
            );
            props.insert("entity_id".into(), json!({"type":"string","maxLength":120}));
            props.insert("domain".into(), json!({"type":"string","maxLength":120}));
            props.insert(
                "lookback_days".into(),
                json!({"type":"integer","minimum":1,"maximum":90,"default":14}),
            );
            props.insert(
                "token_budget".into(),
                json!({"type":"integer","minimum":400,"maximum":6000}),
            );
            props.insert(
                "include_decisions".into(),
                json!({"type":"boolean","default":true}),
            );
            required.push("topic");
        }
        "ut_decision_recall" => {
            props.insert("query".into(), json!({"type":"string","maxLength":200}));
            props.insert("entity_id".into(), json!({"type":"string","maxLength":120}));
            props.insert("domain".into(), json!({"type":"string","maxLength":120}));
            props.insert(
                "status".into(),
                json!({"type":"string","enum":["proposed","open","calibrated","superseded","dropped","all"]}),
            );
            props.insert(
                "verdict".into(),
                json!({"type":"string","enum":["pending_owner","hit","partial","miss","inconclusive"]}),
            );
            props.insert(
                "due_before".into(),
                json!({"type":"string","pattern":"^\\d{4}-\\d{2}-\\d{2}$"}),
            );
            props.insert(
                "include_proposed".into(),
                json!({"type":"boolean","default":false}),
            );
            props.insert(
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":30,"default":10}),
            );
        }
        "ut_pending_replies" => {
            props.insert(
                "min_age_mins".into(),
                json!({"type":"integer","minimum":0,"default":0,"description":"Only include conversations waiting at least this many minutes."}),
            );
            props.insert(
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":100,"default":20}),
            );
            props.insert(
                "lookback_days".into(),
                json!({"type":"integer","minimum":1,"maximum":365,"default":30}),
            );
            props.insert(
                "include_groups".into(),
                json!({"type":"boolean","default":true,"description":"Include active/mentioned group chats at lower priority than 1:1 DMs."}),
            );
        }
        UT_RECORD_DECISION_TOOL => {
            props.insert(
                "decision_key".into(),
                json!({"type":"string","pattern":"^[a-zA-Z0-9:._-]{3,80}$"}),
            );
            props.insert(
                "topic".into(),
                json!({"type":"string","minLength":2,"maxLength":120}),
            );
            props.insert(
                "decision_text".into(),
                json!({"type":"string","minLength":4,"maxLength":800}),
            );
            props.insert(
                "visibility".into(),
                json!({"type":"string","enum":["work","private"]}),
            );
            props.insert("domain".into(), json!({"type":"string","maxLength":120}));
            props.insert("entity_id".into(), json!({"type":"string","maxLength":120}));
            props.insert(
                "kind".into(),
                json!({"type":"string","enum":["decision","commitment","counsel","forecast"],"default":"decision"}),
            );
            props.insert(
                "context_summary".into(),
                json!({"type":"string","maxLength":600}),
            );
            props.insert("rationale".into(), json!({"type":"string","maxLength":600}));
            props.insert(
                "expected_outcome".into(),
                json!({"type":"string","maxLength":500}),
            );
            props.insert(
                "confidence".into(),
                json!({"type":"number","minimum":0.0,"maximum":1.0,"default":0.7}),
            );
            props.insert(
                "revisit_at".into(),
                json!({"type":"string","pattern":"^\\d{4}-\\d{2}-\\d{2}$"}),
            );
            props.insert(
                "source_agent".into(),
                json!({"type":"string","maxLength":64}),
            );
            props.insert(
                "source_artifact".into(),
                json!({"type":"string","maxLength":128}),
            );
            props.insert(
                "source_ref".into(),
                json!({"type":"string","maxLength":200}),
            );
            props.insert(
                "supersedes_key".into(),
                json!({"type":"string","maxLength":80}),
            );
            props.insert(
                "expected_version".into(),
                json!({"type":"integer","minimum":0,"description":"Optional optimistic-lock version from ut_decision_recall (0 = create-if-absent; N >= 1 = update existing decision_key at version N)."}),
            );
            required.extend(["topic", "decision_text", "visibility"]);
        }
        _ => {}
    }
    let mut schema = json!({"type":"object","properties":props,"additionalProperties":false});
    if !required.is_empty()
        && let Some(obj) = schema.as_object_mut()
    {
        obj.insert("required".into(), json!(required));
    }
    schema
}

pub fn kb_tool_definition(name: &str) -> Tool {
    let mut tool = Tool::new(
        Cow::Owned(name.to_owned()),
        Cow::Borrowed(kb_tool_description(name)),
        Arc::new(match kb_tool_schema(name) {
            Value::Object(m) => m,
            _ => Default::default(),
        }),
    );
    let is_read_only = name != UT_RECORD_DECISION_TOOL;
    tool.annotations = Some(
        ToolAnnotations::new()
            .read_only(is_read_only)
            .idempotent(is_read_only)
            .destructive(false),
    );
    tool
}

/// Standalone `rmcp::ServerHandler` exposing the read-only native Rust `ut-kb` tools
/// (plus optional owner-only inbox append `ut_record_decision`).
#[derive(Debug, Clone)]
pub struct KbMcpServer {
    bridge: NativeKbBridge,
    ceiling: KbScope,
    allow_decision_inbox: bool,
}

impl KbMcpServer {
    pub fn new(bridge: NativeKbBridge, ceiling: KbScope) -> Self {
        Self {
            bridge,
            ceiling,
            allow_decision_inbox: false,
        }
    }

    /// Enables `ut_record_decision` inbox append ONLY when `ceiling == KbScope::Owner`.
    /// Silently clamped to `false` for `NonSensitive` and `WorkOnly` ceilings.
    pub fn with_decision_inbox(mut self, allow: bool) -> Self {
        self.allow_decision_inbox = allow && self.ceiling == KbScope::Owner;
        self
    }

    fn exposes_record_decision(&self) -> bool {
        self.ceiling == KbScope::Owner && self.allow_decision_inbox
    }
}

impl ServerHandler for KbMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("untread-kb", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "OS-read-only native Rust UnTread Personal Context & KB (ut-kb.sqlite + ut-decisions.sqlite). Start with ut_context_pack or kb_overview, recall decisions with ut_decision_recall, and drill down via kb_search / kb_outline / kb_read_chunk.",
            )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let mut tools: Vec<Tool> = KB_MCP_TOOL_NAMES
            .into_iter()
            .map(kb_tool_definition)
            .collect();
        if self.exposes_record_decision() {
            tools.push(kb_tool_definition(UT_RECORD_DECISION_TOOL));
        }
        Ok(ListToolsResult {
            tools,
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let raw_name = request.name.trim();
        let name = raw_name.strip_prefix("untread.").unwrap_or(raw_name);
        let args = request
            .arguments
            .map(Value::Object)
            .unwrap_or_else(|| json!({}));

        if name == UT_RECORD_DECISION_TOOL {
            if !self.exposes_record_decision() {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "ut_record_decision is disabled (requires --scope owner and --allow-decision-inbox)",
                )])
                .into());
            }
            let bridge = self.bridge.clone();
            let outcome = tokio::task::spawn_blocking(move || -> Result<Value, String> {
                let home = bridge
                    .home()
                    .or_else(|| bridge.path().parent())
                    .ok_or("ut_record_decision requires home directory")?;
                let input: DecisionInput =
                    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
                let pool = bridge.read_pool().ok();
                let res = append_inbox_proposal(
                    home,
                    pool.as_ref(),
                    bridge.policy(),
                    bridge.runtime_config(),
                    &input,
                )
                .map_err(|e| e.to_string())?;
                serde_json::to_value(res).map_err(|e| e.to_string())
            })
            .await;
            let result = match outcome {
                Ok(Ok(val)) => {
                    let text = serde_json::to_string(&val).unwrap_or_else(|_| "{}".to_owned());
                    CallToolResult::success(vec![ContentBlock::text(text)])
                }
                Ok(Err(err)) => CallToolResult::error(vec![ContentBlock::text(err)]),
                Err(join_err) => CallToolResult::error(vec![ContentBlock::text(format!(
                    "decision inbox task failed: {join_err}"
                ))]),
            };
            return Ok(result.into());
        }

        if !KB_MCP_TOOL_NAMES.contains(&name) {
            return Ok(
                CallToolResult::error(vec![ContentBlock::text(format!(
                    "unknown KB tool: {raw_name}"
                ))])
                .into(),
            );
        }

        let requested_scope = match args.get("scope") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "invalid KB scope: expected string (owner, owner_full, non_sensitive, or work_only)",
                )])
                .into());
            }
        };
        let scope = match narrow_scope(self.ceiling, requested_scope) {
            Ok(scope) => scope,
            Err(err) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(err)]).into());
            }
        };
        let bridge = self.bridge.clone();
        let tool_name = name.to_owned();
        let outcome =
            tokio::task::spawn_blocking(move || bridge.call(scope, &tool_name, &args)).await;
        let result = match outcome {
            Ok(Ok(val)) => {
                let text = serde_json::to_string(&val).unwrap_or_else(|_| "{}".to_owned());
                CallToolResult::success(vec![ContentBlock::text(text)])
            }
            Ok(Err(err)) => CallToolResult::error(vec![ContentBlock::text(err)]),
            Err(join_err) => CallToolResult::error(vec![ContentBlock::text(format!(
                "kb task failed: {join_err}"
            ))]),
        };
        Ok(result.into())
    }
}

/// Runs the read-only `untread-kb` MCP server over stdio until EOF.
pub async fn serve_stdio(bridge: NativeKbBridge, ceiling: KbScope) -> Result<(), String> {
    serve_stdio_with_options(bridge, ceiling, false).await
}

/// Runs the `untread-kb` MCP server over stdio with explicit inbox option.
pub async fn serve_stdio_with_options(
    bridge: NativeKbBridge,
    ceiling: KbScope,
    allow_decision_inbox: bool,
) -> Result<(), String> {
    let server = KbMcpServer::new(bridge, ceiling).with_decision_inbox(allow_decision_inbox);
    let running = rmcp::serve_server(server, (tokio::io::stdin(), tokio::io::stdout()))
        .await
        .map_err(|e| format!("ut kb mcp: failed to start stdio server: {e}"))?;
    running
        .waiting()
        .await
        .map_err(|e| format!("ut kb mcp: server loop failed: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::CallToolRequestParams;
    use rmcp::service::ServiceExt;
    use rusqlite::params;
    use ut_kb::decisions::{DecisionInput, record_decision_direct};
    use ut_kb::policy::{ScopePolicy, WorkOnlyRules};
    use ut_kb::runtime_config::UtRuntimeConfig;
    use ut_kb::Store;

    fn seed_kb() -> (tempfile::TempDir, NativeKbBridge) {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let now_ms = now_secs * 1000;
        store
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES('ent:demo','project','work:demo','Demo Project','Demo summary','[]','2026-12-21')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('art:sec','sdlc_item','external_source','work:demo','ent:demo','source:sdlc_item','source://sdlc/1','Seconds Timestamp Doc','Native Rust doc',?,'public_work','status','canonical','source','sha-sec')",
                    params![now_secs - 60],
                )?;
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('art:ms','markdown','repo_doc','work:demo','ent:demo','repo:demo','file:///demo.md','Millis Timestamp Doc','Imported repo doc',?,'public_work','note','canonical','legacy_import','sha-ms')",
                    params![now_ms - 120_000],
                )?;
                tx.execute(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256)
                     VALUES('art:priv','markdown','wiki_note','study:personal',NULL,'personal-wiki','file:///priv.md','Private Secret','Hidden from work_only',?,'private_self','note','canonical','legacy_import','sha-priv')",
                    params![now_ms - 30_000],
                )?;
                tx.execute(
                    "INSERT INTO events(id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity,source_version)
                     VALUES(1,'ev:1','decision','work:demo','ent:demo','2026-12-21T02:00:00Z','claude','Decided to ship Rust MCP','art:sec','public_work','sha-sec')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO views(id,view_key,domain,entity_id,observer,topic,text,source_artifact,sensitivity)
                     VALUES(1,'vw:1','work:demo','ent:demo','reviewer','architecture','Isolated review note','art:sec','public_work')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO claims(id,claim_key,domain,entity_id,topic,text,status,source_artifact,doc_date,confidence,sensitivity,source_version)
                     VALUES(1,'cl:1','work:demo','ent:demo','mcp','Cut over to Rust ut kb mcp','active','art:sec','2026-12-21',0.95,'public_work','sha-sec')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        let bridge = NativeKbBridge::new(db_path).with_home(dir.path());
        (dir, bridge)
    }

    #[tokio::test]
    async fn stdio_mcp_lists_15_readonly_tools_and_executes_recent_timeline_views() {
        let (_dir, bridge) = seed_kb();
        let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
        let server = KbMcpServer::new(bridge, KbScope::Owner);
        let server_task = tokio::spawn(async move {
            let running = rmcp::serve_server(server, server_stream).await.unwrap();
            let _ = running.waiting().await;
        });

        let client = ().serve(client_stream).await.unwrap();
        let tools = client.list_all_tools().await.unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
        assert_eq!(names, KB_MCP_TOOL_NAMES);

        // kb_recent normalizes both seconds and milliseconds timestamps
        let recent_res = client
            .call_tool(CallToolRequestParams::new("kb_recent").with_arguments(
                json!({"days": 7, "limit": 10}).as_object().unwrap().clone(),
            ))
            .await
            .unwrap();
        assert_ne!(recent_res.is_error, Some(true));
        let recent_json: Value =
            serde_json::from_str(recent_res.content[0].as_text().unwrap().text.as_str()).unwrap();
        let items = recent_json["data"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["id"], "art:priv");
        assert_eq!(items[1]["id"], "art:sec");
        assert_eq!(items[2]["id"], "art:ms");

        // Scope narrowing works (owner ceiling narrowed to work_only hides art:priv)
        let work_res = client
            .call_tool(CallToolRequestParams::new("kb_recent").with_arguments(
                json!({"days": 7, "scope": "work_only"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ))
            .await
            .unwrap();
        let work_json: Value =
            serde_json::from_str(work_res.content[0].as_text().unwrap().text.as_str()).unwrap();
        let work_ids: Vec<&str> = work_json["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["id"].as_str())
            .collect();
        assert_eq!(work_ids, vec!["art:sec", "art:ms"]);

        // kb_timeline returns decision events
        let tl_res = client
            .call_tool(CallToolRequestParams::new("kb_timeline").with_arguments(
                json!({"decisions_only": true, "query": "Rust MCP"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ))
            .await
            .unwrap();
        let tl_json: Value =
            serde_json::from_str(tl_res.content[0].as_text().unwrap().text.as_str()).unwrap();
        assert_eq!(tl_json["data"]["total"], 1);
        assert_eq!(tl_json["data"]["items"][0]["event_key"], "ev:1");

        // kb_views returns isolated view
        let vw_res = client
            .call_tool(CallToolRequestParams::new("kb_views").with_arguments(
                json!({"topic": "architecture"}).as_object().unwrap().clone(),
            ))
            .await
            .unwrap();
        let vw_json: Value =
            serde_json::from_str(vw_res.content[0].as_text().unwrap().text.as_str()).unwrap();
        assert_eq!(vw_json["data"].as_array().unwrap().len(), 1);
        assert_eq!(vw_json["data"][0]["observer"], "reviewer");

        // kb_browse supports legacy `target` parameter
        let br_res = client
            .call_tool(CallToolRequestParams::new("kb_browse").with_arguments(
                json!({"target": "Demo Project"}).as_object().unwrap().clone(),
            ))
            .await
            .unwrap();
        let br_json: Value =
            serde_json::from_str(br_res.content[0].as_text().unwrap().text.as_str()).unwrap();
        assert_eq!(br_json["data"].as_array().unwrap().len(), 2);

        // Non-string scope fails closed instead of silently falling back to ceiling
        let bad_scope = client
            .call_tool(CallToolRequestParams::new("kb_recent").with_arguments(
                json!({"days": 7, "scope": 123}).as_object().unwrap().clone(),
            ))
            .await
            .unwrap();
        assert_eq!(bad_scope.is_error, Some(true));

        let _ = client.cancel().await;
        server_task.abort();
    }

    #[test]
    fn narrow_scope_rejects_escalation_and_accepts_owner_full() {
        assert_eq!(narrow_scope(KbScope::Owner, None).unwrap(), KbScope::Owner);
        assert_eq!(
            narrow_scope(KbScope::Owner, Some("owner_full")).unwrap(),
            KbScope::Owner
        );
        assert_eq!(
            narrow_scope(KbScope::Owner, Some("work_only")).unwrap(),
            KbScope::WorkOnly
        );
        assert!(narrow_scope(KbScope::WorkOnly, Some("owner")).is_err());
        assert!(narrow_scope(KbScope::WorkOnly, Some("owner_full")).is_err());
        assert!(narrow_scope(KbScope::Owner, Some("bogus")).is_err());
    }

    #[tokio::test]
    async fn work_only_privacy_zero_leak_matrix_across_all_15_tools() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path();
        let db_path = home.join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        store
            .transaction(|tx| {
                tx.execute_batch(&format!(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:person:owner','person','work:main','Owner','Owner','[]','2026-12-26'),
                       ('ent:person:colleague','person','work:main','Sam Lin','Architect','[]','2026-12-26'),
                       ('ent:proj:alpha','project','work:project:alpha','Alpha Corp','Corp work','[]','2026-12-26'),
                       ('ent:proj:side','project','work:personal-dev','Side Repo','Personal side hack','[]','2026-12-26'),
                       ('ent:person:life:kin','person','personal:life','Jordan Lee','Family contact','[]','2026-12-26');
                     INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,lifecycle,lifecycle_source,content_sha256) VALUES
                       ('art:work_ok','markdown','repo_doc','work','ent:proj:alpha','repo:alpha','file:///work/ok.md','Alpha Work Spec','Clean work spec',{now_secs},'public_work','spec','canonical','source','sha-ok'),
                       ('art:banned_dom','markdown','repo_doc','work:personal-dev','ent:proj:side','repo:side','file:///personal/side.md','Alpha Side Hack','Side leak',{now_secs},'public_work','spec','canonical','source','sha-side'),
                       ('art:dm_leak','feishu_dm','external_source','work:project:alpha','ent:proj:alpha','source:feishu_dm','source://dm/1','Alpha DM Secret','DM leak',{now_secs},'standard','note','canonical','source','sha-dm'),
                       ('art:priv_self','markdown','wiki_note','study:personal',NULL,'personal-wiki','file:///priv.md','Alpha Private Secret','Private leak',{now_secs},'private_self','note','canonical','source','sha-priv');
                     INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                       (1,'art:work_ok','work','ent:proj:alpha',0,'Spec','Alpha work specification public ok',10),
                       (2,'art:banned_dom','work:personal-dev','ent:proj:side',0,'Side','Alpha secret personal-dev leak',10),
                       (3,'art:dm_leak','work:project:alpha','ent:proj:alpha',0,'DM','Alpha secret feishu_dm leak',10),
                       (4,'art:priv_self','study:personal',NULL,0,'Priv','Alpha secret private_self leak',10);
                     INSERT INTO relations(src,dst,rel,weight,confidence,evidence_quote,meta_json,first_seen,last_seen) VALUES
                       ('ent:person:owner','ent:person:colleague','collaborates_with',1.0,'curated','Work sync','{{\"curated\":true,\"visibility\":\"standard\"}}','2026-12-26','2026-12-26'),
                       ('ent:person:owner','ent:person:life:kin','family_of',1.0,'curated','Family','{{\"curated\":true,\"visibility\":\"private_self\"}}','2026-12-26','2026-12-26');"
                ))?;
                ut_kb::store::rebuild_fts(tx)?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let policy = ScopePolicy {
            version: 1,
            work_only: WorkOnlyRules {
                allowed_domain_prefixes: vec![],
                banned_domains: vec!["work:personal-dev".into()],
                banned_kinds: vec![],
                banned_mount_prefixes: vec!["repo:side".into()],
                banned_entity_ids: vec!["ent:proj:side".into()],
                banned_entity_prefixes: vec!["ent:person:life:".into()],
                banned_id_substrings: vec![],
                banned_uri_substrings: vec!["/personal/".into()],
                offline_export_sentinels: vec!["side_sentinel_secret".into()],
            },
        };
        let cfg = UtRuntimeConfig::default();

        // Seed 3 decisions: 1 work confirmed, 1 private confirmed, 1 work agent_proposed
        record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:work-ok".into()),
                topic: "Alpha Work Decision".into(),
                decision_text: "Ship Alpha v1 on Friday".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                entity_id: Some("ent:proj:alpha".into()),
                kind: Some("decision".into()),
                context_summary: None,
                rationale: None,
                expected_outcome: Some("Clean launch".into()),
                confidence: Some(0.9),
                revisit_at: Some("2026-12-30".into()),
                source_agent: Some("owner".into()),
                source_artifact: Some("art:work_ok".into()),
                source_ref: None,
                supersedes_key: None,
            expected_version: None,
            },
            true,
        )
        .unwrap();
        record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:priv-secret".into()),
                topic: "Alpha Private Decision".into(),
                decision_text: "Private secret plan never for work_only".into(),
                visibility: "private".into(),
                domain: Some("personal:context".into()),
                entity_id: None,
                kind: Some("counsel".into()),
                context_summary: None,
                rationale: None,
                expected_outcome: None,
                confidence: Some(0.8),
                revisit_at: None,
                source_agent: Some("owner".into()),
                source_artifact: None,
                source_ref: None,
                supersedes_key: None,
            expected_version: None,
            },
            true,
        )
        .unwrap();
        record_decision_direct(
            home,
            None,
            &policy,
            &cfg,
            &DecisionInput {
                decision_key: Some("dec:work-unconfirmed".into()),
                topic: "Alpha Proposed Unconfirmed".into(),
                decision_text: "Unconfirmed proposal must stay hidden in work_only".into(),
                visibility: "work".into(),
                domain: Some("work".into()),
                entity_id: Some("ent:proj:alpha".into()),
                kind: Some("decision".into()),
                context_summary: None,
                rationale: None,
                expected_outcome: None,
                confidence: Some(0.6),
                revisit_at: None,
                source_agent: Some("agent".into()),
                source_artifact: None,
                source_ref: None,
                supersedes_key: None,
            expected_version: None,
            },
            false,
        )
        .unwrap();

        let bridge = NativeKbBridge::new(&db_path)
            .with_home(home)
            .with_policy(policy)
            .with_runtime_config(cfg);
        let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
        // Even if someone passes true to with_decision_inbox, WorkOnly clamps it to false!
        let server = KbMcpServer::new(bridge, KbScope::WorkOnly).with_decision_inbox(true);
        let server_task = tokio::spawn(async move {
            let running = rmcp::serve_server(server, server_stream).await.unwrap();
            let _ = running.waiting().await;
        });
        let client = ().serve(client_stream).await.unwrap();

        // 1. Only 16 read-only tools exposed; ut_record_decision physically hidden & rejected
        let tools = client.list_all_tools().await.unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
        assert_eq!(names.len(), 16);
        assert!(!names.contains(&UT_RECORD_DECISION_TOOL));
        assert!(names.contains(&"ut_pending_replies"));
        let rec_attempt = client
            .call_tool(CallToolRequestParams::new(UT_RECORD_DECISION_TOOL).with_arguments(
                json!({"topic":"Hack","decision_text":"Injected","visibility":"work"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ))
            .await
            .unwrap();
        assert_eq!(rec_attempt.is_error, Some(true));

        // 2. Check every read tool returns ZERO private / banned / unconfirmed items
        let forbidden = [
            "art:banned_dom",
            "art:dm_leak",
            "art:priv_self",
            "ent:proj:side",
            "ent:person:life:kin",
            "Jordan Lee",
            "family_of",
            "dec:priv-secret",
            "dec:work-unconfirmed",
        ];
        for (tool_name, args) in [
            ("kb_overview", json!({})),
            ("kb_recent", json!({"days": 7, "limit": 50})),
            ("kb_search", json!({"query": "Alpha", "limit": 20})),
            ("kb_browse", json!({"domain": "work", "limit": 20})),
            ("kb_people", json!({"limit": 50})),
            ("kb_entity", json!({"entity_id": "ent:person:owner"})),
            ("kb_graph", json!({"entity_id": "ent:person:owner", "depth": 2})),
            ("ut_context_pack", json!({"topic": "Alpha"})),
            ("ut_decision_recall", json!({"query": "Alpha", "include_proposed": true})),
            ("ut_pending_replies", json!({"limit": 50})),
        ] {
            let res = client
                .call_tool(
                    CallToolRequestParams::new(tool_name)
                        .with_arguments(args.as_object().unwrap().clone()),
                )
                .await
                .unwrap();
            assert_ne!(res.is_error, Some(true), "{tool_name} errored");
            let txt = res.content[0].as_text().unwrap().text.as_str();
            for bad in forbidden {
                assert!(!txt.contains(bad), "{tool_name} leaked {bad} in: {txt}");
            }
        }

        // Exact 'work' domain doc & work confirmed decision ARE visible!
        let pack_res = client
            .call_tool(CallToolRequestParams::new("ut_context_pack").with_arguments(
                json!({"topic": "Alpha"}).as_object().unwrap().clone(),
            ))
            .await
            .unwrap();
        let pack_txt = pack_res.content[0].as_text().unwrap().text.as_str();
        assert!(pack_txt.contains("art:work_ok"));
        assert!(pack_txt.contains("dec:work-ok"));

        let _ = client.cancel().await;
        server_task.abort();
    }

    #[tokio::test]
    async fn owner_mcp_with_decision_inbox_appends_and_recalls_overlay() {
        let (_dir, bridge) = seed_kb();
        let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
        let server = KbMcpServer::new(bridge, KbScope::Owner).with_decision_inbox(true);
        let server_task = tokio::spawn(async move {
            let running = rmcp::serve_server(server, server_stream).await.unwrap();
            let _ = running.waiting().await;
        });
        let client = ().serve(client_stream).await.unwrap();

        let tools = client.list_all_tools().await.unwrap();
        assert_eq!(tools.len(), 17);

        let rec = client
            .call_tool(CallToolRequestParams::new(UT_RECORD_DECISION_TOOL).with_arguments(
                json!({
                    "decision_key": "dec:mcp:readonly-lock",
                    "topic": "MCP Inbox Test",
                    "decision_text": "Keep MCP SQLite handles strictly read-only",
                    "visibility": "work",
                    "domain": "work:demo",
                    "revisit_at": "2026-12-30",
                    "expected_version": 0
                })
                .as_object()
                .unwrap()
                .clone(),
            ))
            .await
            .unwrap();
        assert_ne!(rec.is_error, Some(true));
        let rec_json: Value =
            serde_json::from_str(rec.content[0].as_text().unwrap().text.as_str()).unwrap();
        assert_eq!(rec_json["status"], "queued");
        assert_eq!(rec_json["trust"], "agent_proposed");
        assert_eq!(rec_json["version"], 1);

        // Stale expected_version on non-committed key fails pre-write check cleanly
        let stale_rec = client
            .call_tool(CallToolRequestParams::new(UT_RECORD_DECISION_TOOL).with_arguments(
                json!({
                    "decision_key": "dec:mcp:readonly-lock",
                    "topic": "MCP Inbox Test",
                    "decision_text": "Stale version must fail pre-write check",
                    "visibility": "work",
                    "domain": "work:demo",
                    "expected_version": 99
                })
                .as_object()
                .unwrap()
                .clone(),
            ))
            .await
            .unwrap();
        assert_eq!(stale_rec.is_error, Some(true));
        let stale_msg = stale_rec.content[0].as_text().unwrap().text.as_str();
        assert!(stale_msg.contains("version conflict"), "got={stale_msg}");

        let recalled = client
            .call_tool(CallToolRequestParams::new("ut_decision_recall").with_arguments(
                json!({"query": "read-only", "include_proposed": true})
                    .as_object()
                    .unwrap()
                    .clone(),
            ))
            .await
            .unwrap();
        assert_ne!(recalled.is_error, Some(true));
        let txt = recalled.content[0].as_text().unwrap().text.as_str();
        assert!(txt.contains("MCP Inbox Test"));
        assert!(txt.contains("\"unconfirmed_proposal\":true"));
        assert!(txt.contains("\"version\":1"));

        // Read-only ut_pending_replies works via MCP under Owner scope
        let pending_res = client
            .call_tool(CallToolRequestParams::new("ut_pending_replies").with_arguments(
                json!({"min_age_mins": 0, "limit": 10})
                    .as_object()
                    .unwrap()
                    .clone(),
            ))
            .await
            .unwrap();
        assert_ne!(pending_res.is_error, Some(true));
        let pending_json: Value =
            serde_json::from_str(pending_res.content[0].as_text().unwrap().text.as_str()).unwrap();
        assert_eq!(pending_json["data"]["scope"], "owner");

        let _ = client.cancel().await;
        server_task.abort();
    }
}
