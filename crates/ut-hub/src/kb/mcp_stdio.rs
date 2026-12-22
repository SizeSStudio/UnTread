//! Standalone read-only stdio MCP server for native Rust `ut-kb` (`ut kb mcp`).
//!
//! Reuses the workspace's pinned `rmcp` SDK (`transport-async-rw`) and [`NativeKbBridge`] so
//! desktop/CLI clients (Antigravity, Claude Code, Codex) query `ut-kb.sqlite` directly over stdio
//! with short-lived read-only SQLite handles per call and strict scope narrowing.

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

use super::{KbScope, NativeKbBridge};

/// Canonical read-only KB MCP tools (all 11 legacy TS tools + 2 Rust ontology tools).
pub const KB_MCP_TOOL_NAMES: [&str; 13] = [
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
];

/// Parses a scope string strictly (`owner | non_sensitive | work_only`).
pub fn parse_kb_scope(raw: &str) -> Result<KbScope, String> {
    match raw.trim() {
        "owner" => Ok(KbScope::Owner),
        "non_sensitive" => Ok(KbScope::NonSensitive),
        "work_only" => Ok(KbScope::WorkOnly),
        other => Err(format!(
            "invalid KB scope {other:?} (expected owner, non_sensitive, or work_only)"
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
            "Directory of recognized collaborator/person entities and their linked summaries."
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
        _ => "Read-only native Rust ut-kb query tool.",
    }
}

pub fn kb_tool_schema(name: &str) -> Value {
    let mut props = serde_json::Map::new();
    props.insert(
        "scope".into(),
        json!({"type":"string","enum":["owner","non_sensitive","work_only"]}),
    );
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
                "limit".into(),
                json!({"type":"integer","minimum":1,"maximum":100}),
            );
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
    tool.annotations = Some(
        ToolAnnotations::new()
            .read_only(true)
            .idempotent(true)
            .destructive(false),
    );
    tool
}

/// Standalone `rmcp::ServerHandler` exposing the 13 read-only native Rust `ut-kb` tools.
#[derive(Debug, Clone)]
pub struct KbMcpServer {
    bridge: NativeKbBridge,
    ceiling: KbScope,
}

impl KbMcpServer {
    pub fn new(bridge: NativeKbBridge, ceiling: KbScope) -> Self {
        Self { bridge, ceiling }
    }
}

impl ServerHandler for KbMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("untread-kb", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Read-only native Rust UnTread knowledge base (ut-kb.sqlite). Start with kb_overview or kb_recent, search with kb_search, and drill down via kb_outline + kb_read_chunk.",
            )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let tools = KB_MCP_TOOL_NAMES
            .into_iter()
            .map(kb_tool_definition)
            .collect();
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
        if !KB_MCP_TOOL_NAMES.contains(&name) {
            return Ok(
                CallToolResult::error(vec![ContentBlock::text(format!(
                    "unknown KB tool: {raw_name}"
                ))])
                .into(),
            );
        }
        let args = request
            .arguments
            .map(Value::Object)
            .unwrap_or_else(|| json!({}));
        let requested_scope = match args.get("scope") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "invalid KB scope: expected string (owner, non_sensitive, or work_only)",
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
            Err(join_err) => {
                CallToolResult::error(vec![ContentBlock::text(format!("kb task failed: {join_err}"))])
            }
        };
        Ok(result.into())
    }
}

/// Runs the read-only `untread-kb` MCP server over stdio until EOF.
pub async fn serve_stdio(bridge: NativeKbBridge, ceiling: KbScope) -> Result<(), String> {
    let server = KbMcpServer::new(bridge, ceiling);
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
                     VALUES('art:ms','session_digest','ai_output','work:demo','ent:demo','sessions:antigravity','conversation://1','Millis Timestamp Doc','Imported session doc',?,'public_work','note','canonical','legacy_import','sha-ms')",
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
        (dir, NativeKbBridge::new(db_path))
    }

    #[tokio::test]
    async fn stdio_mcp_lists_all_13_tools_and_executes_recent_timeline_views() {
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
        // Private (-30s) -> Seconds (-60s) -> Millis (-120s)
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
    fn narrow_scope_rejects_escalation_and_unknown_values() {
        assert_eq!(narrow_scope(KbScope::Owner, None).unwrap(), KbScope::Owner);
        assert_eq!(
            narrow_scope(KbScope::Owner, Some("work_only")).unwrap(),
            KbScope::WorkOnly
        );
        assert!(narrow_scope(KbScope::WorkOnly, Some("owner")).is_err());
        assert!(narrow_scope(KbScope::Owner, Some("bogus")).is_err());
    }

    #[tokio::test]
    async fn work_only_mcp_leaks_zero_family_or_private_self_macro_relations() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("ut-kb.sqlite");
        let store = Store::create(&db_path).unwrap();
        store
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:person:owner','person','work:main','Owner','Owner','[]','2026-12-21'),
                       ('ent:person:colleague','person','work:main','Sam Lin','Principal Architect','[]','2026-12-21'),
                       ('ent:person:advisor','person','work:main','Quiet Advisor','External coach','[]','2026-12-21'),
                       ('ent:person:kin','person','personal:life','Jordan Lee','Family contact','[]','2026-12-21');
                     INSERT INTO relations(src,dst,rel,weight,confidence,evidence_quote,meta_json,first_seen,last_seen) VALUES
                       ('ent:person:owner','ent:person:colleague','collaborates_with',1.0,'curated','Work sync','{\"curated\":true,\"visibility\":\"standard\"}','2026-12-21','2026-12-21'),
                       ('ent:person:owner','ent:person:advisor','advises',1.0,'curated','Private coaching','{\"curated\":true,\"visibility\":\"private_self\"}','2026-12-21','2026-12-21'),
                       ('ent:person:owner','ent:person:kin','family_of',1.0,'curated','Family','{\"curated\":true,\"visibility\":\"private_self\"}','2026-12-21','2026-12-21');",
                )?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let bridge = NativeKbBridge::new(&db_path);
        let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
        let server = KbMcpServer::new(bridge.clone(), KbScope::WorkOnly);
        let server_task = tokio::spawn(async move {
            let running = rmcp::serve_server(server, server_stream).await.unwrap();
            let _ = running.waiting().await;
        });

        let client = ().serve(client_stream).await.unwrap();

        let ent_res = client
            .call_tool(CallToolRequestParams::new("kb_entity").with_arguments(
                json!({"entity_id": "ent:person:owner"}).as_object().unwrap().clone(),
            ))
            .await
            .unwrap();
        let ent_json: Value =
            serde_json::from_str(ent_res.content[0].as_text().unwrap().text.as_str()).unwrap();
        let outgoing = ent_json["data"]["outgoing"].as_array().unwrap();
        assert_eq!(outgoing.len(), 1);
        assert_eq!(outgoing[0]["rel"], "collaborates_with");
        assert_eq!(outgoing[0]["peer_id"], "ent:person:colleague");

        let graph_res = client
            .call_tool(CallToolRequestParams::new("kb_graph").with_arguments(
                json!({"entity_id": "ent:person:owner", "depth": 2})
                    .as_object()
                    .unwrap()
                    .clone(),
            ))
            .await
            .unwrap();
        let graph_text = graph_res.content[0].as_text().unwrap().text.as_str();
        assert!(!graph_text.contains("family_of"));
        assert!(!graph_text.contains("ent:person:kin"));
        assert!(!graph_text.contains("ent:person:advisor"));

        let people_res = client
            .call_tool(CallToolRequestParams::new("kb_people").with_arguments(
                json!({"limit": 50}).as_object().unwrap().clone(),
            ))
            .await
            .unwrap();
        let people_text = people_res.content[0].as_text().unwrap().text.as_str();
        assert!(!people_text.contains("ent:person:kin"));
        assert!(!people_text.contains("Jordan Lee"));

        // Direct lookup of personal:* entity returns null under work_only.
        let kin_res = client
            .call_tool(CallToolRequestParams::new("kb_entity").with_arguments(
                json!({"entity_id": "ent:person:kin"}).as_object().unwrap().clone(),
            ))
            .await
            .unwrap();
        let kin_json: Value =
            serde_json::from_str(kin_res.content[0].as_text().unwrap().text.as_str()).unwrap();
        assert!(kin_json["data"].is_null());

        let _ = client.cancel().await;
        server_task.abort();
    }
}
