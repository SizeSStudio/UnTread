//! Hub-side end-to-end tests of the `untread` MCP service (12 §3.2, §3.3, §4.3, §4.7).
//!
//! 1. `/node/v1` full path through [`UntreadMcp::handle_node_call`]: `tools/list` → call
//!    `untread.send` with arguments built from the listed JSON Schema → `queued_unsent`; an owner
//!    interjection into a running Job run keeps the Job token, and `self/` stays refused.
//! 2. A 0700 Unix-socket `rmcp` bridge (what `ut-node`'s bridge does, minus the node) carrying the
//!    real `rmcp` client ↔ `UntreadMcpSession`.
//!
//! Not here (review #18): driving S0's `fake-acp` through the real `ut-node` bridge. `ut-hub` must
//! not depend on `ut-node`, so that test lives in the cross-package integration PR; nothing in this
//! file is skipped silently.

#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use rmcp::model::CallToolRequestParams;
use rmcp::service::ServiceExt;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::net::{UnixListener, UnixStream};
use ut_hub::config::roles::{RoleTable, RolesHandle};
use ut_hub::mcp::{
    IssueTokenRequest, SecretRegistry, StubOutboxPort, TokenAuthority, TokenSigner, UntreadMcp,
};
use ut_hub::memory::MemoryRepo;
use ut_hub::store::rusqlite::params;
use ut_hub::store::{Store, StoreError, StoreOptions};
use ut_protocol::api::types::{DeviceId, LaneId, OriginKind, RunId, SecretToken};
use ut_protocol::mcp::{McpTool, ToolsListResult};
use ut_protocol::node::{McpCall, McpResult};

const NODE: &str = "node-mac-e2e";

struct Hub {
    _work: TempDir,
    store: Store,
    tokens: TokenAuthority,
    outbox: Arc<StubOutboxPort>,
    memory: Arc<MemoryRepo>,
    mcp: UntreadMcp,
}

impl Hub {
    async fn new() -> Self {
        let work = TempDir::new().unwrap();
        let store = Store::open(work.path().join("ut.db"), StoreOptions::default()).unwrap();
        let secrets = Arc::new(SecretRegistry::new());
        let memory = Arc::new(
            MemoryRepo::open(
                work.path().join("agent-home"),
                store.clone(),
                secrets.clone(),
            )
            .await
            .unwrap(),
        );
        let signer =
            TokenSigner::load_or_create(&TokenSigner::key_path(&work.path().join("home"))).unwrap();
        let tokens = TokenAuthority::new(store.clone(), signer);
        let outbox = Arc::new(StubOutboxPort::new());
        let mcp = UntreadMcp::new(
            store.clone(),
            tokens.clone(),
            RolesHandle::fixed(RoleTable::defaults()),
            outbox.clone(),
            secrets,
        )
        .with_memory(memory.clone());
        Self {
            _work: work,
            store,
            tokens,
            outbox,
            memory,
            mcp,
        }
    }

    /// What the lane dispatcher does before a run starts: lane row + claimed run (#361).
    async fn start_run(&self, lane: &str, kind: &str, domain: &str, run: &str, origin: &str) {
        let (lane, kind, domain, run, origin) = (
            lane.to_owned(),
            kind.to_owned(),
            domain.to_owned(),
            run.to_owned(),
            origin.to_owned(),
        );
        self.store
            .write(move |tx| {
                let now = tx.now();
                tx.execute(
                    "INSERT OR IGNORE INTO lanes(id, kind, domain, role, created_at)
                     VALUES (?1, ?2, ?3, 'main', ?4)",
                    params![lane, kind, domain, now],
                )?;
                tx.execute(
                    "INSERT INTO runs(id, lane, attempt, origin_kind, origin_label, role, agent_json,
                                      node_id, status, started_at)
                     VALUES (?1, ?2, 1, ?3, 'e2e', 'main', '{}', ?4, 'running', ?5)",
                    params![run, lane, origin, NODE, now],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
    }

    async fn token(&self, lane: &str, run: &str, origin: OriginKind) -> SecretToken {
        self.tokens
            .issue(IssueTokenRequest {
                lane: LaneId::from(lane),
                run_id: RunId::from(run),
                origin_kind: origin,
                venue: None,
                epoch: None,
                attempt: 1,
                node_id: DeviceId::from(NODE),
                ttl_ms: None,
            })
            .await
            .unwrap()
            .token
    }

    async fn node_call(&self, token: &SecretToken, tool: &str, args: Value) -> McpResult {
        self.mcp
            .handle_node_call(
                &DeviceId::from(NODE),
                McpCall {
                    call_id: format!("e2e-{tool}-{}", fastrand::u32(..)),
                    token: token.clone(),
                    tool: tool.to_owned(),
                    args,
                },
            )
            .await
    }

    async fn seed_owner_data(&self) {
        self.memory
            .write_page(
                "self.yaml",
                "birth:\n  year: 1991\n  city: TestHarbor\n",
                "seed profile",
            )
            .await
            .unwrap();
        self.memory
            .write_page(
                "self/focus.md",
                "---\nut_summary: keep priorities sharp\n---\n# Focus\nPrivate detail line 3.\n",
                "seed focus",
            )
            .await
            .unwrap();
        // The name the outbox resolves the agent's target with (round 2: agents give names only).
        self.store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO names(kind, ref, display, updated_at)
                     VALUES ('chat', 'chat_e2e_demo', 'E2E Demo Group', 0)",
                    [],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
    }
}

/// Builds arguments for `tool` from its listed schema: every required property gets a value from
/// `values`, so a renamed or missing parameter on either side fails here (review #13).
fn args_from_schema(list: &ToolsListResult, tool: &str, values: &Value) -> Value {
    let spec = list
        .tools
        .iter()
        .find(|t| t.name == tool)
        .unwrap_or_else(|| panic!("{tool} not listed"));
    let props = spec.input_schema["properties"].as_object().unwrap();
    let mut out = Map::new();
    for (k, v) in values.as_object().unwrap() {
        assert!(props.contains_key(k), "{tool} has no parameter `{k}`");
        out.insert(k.clone(), v.clone());
    }
    for req in spec.input_schema["required"].as_array().unwrap() {
        let req = req.as_str().unwrap();
        assert!(out.contains_key(req), "{tool} requires `{req}`");
    }
    Value::Object(out)
}

#[tokio::test]
async fn node_call_full_path_tools_list_send_and_interjected_job_still_denied_self() {
    let hub = Hub::new().await;
    hub.seed_owner_data().await;

    // A timer run on the owner's DM lane: origin is Job, so self_scope is Item whatever the lane.
    hub.start_run(
        "feishu:dm:owner",
        "feishu",
        "personal",
        "r_e2e_timer",
        "job",
    )
    .await;
    let job = hub
        .token("feishu:dm:owner", "r_e2e_timer", OriginKind::Job)
        .await;

    // 1. tools/list from the hub is the single source (the node forwards it, cross-package PR).
    let listed = hub.node_call(&job, "tools/list", json!({})).await;
    assert!(listed.ok, "{listed:?}");
    let list: ToolsListResult = serde_json::from_value(listed.result).unwrap();
    let names: Vec<&str> = list.tools.iter().map(|t| t.name.as_str()).collect();
    assert!(names.contains(&"untread.send"));
    assert!(!names.contains(&"untread.self_profile") && !names.contains(&"untread.self_read"));
    for spec in &list.tools {
        let tool = McpTool::from_name(&spec.name).unwrap();
        assert_eq!(spec.input_schema, tool.input_schema(), "{}", spec.name);
    }

    // 2. untread.send with arguments shaped by the listed schema.
    let send_args = args_from_schema(
        &list,
        "untread.send",
        &json!({
            "channel": "feishu_chat",
            "target": "E2E Demo Group",
            "body": "E2E outbox draft",
        }),
    );
    let sent = hub.node_call(&job, "untread.send", send_args).await;
    assert!(sent.ok, "{sent:?}");
    assert_eq!(sent.result["status"], "queued_unsent");
    assert_eq!(sent.result["confirm_required"], true, "unregistered target");
    assert_eq!(hub.outbox.recorded().len(), 1);
    let side_effects: i64 = hub
        .store
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT side_effects FROM runs WHERE id = 'r_e2e_timer'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(side_effects, 1);

    // 3. The owner interjects into the running Job run. Pending #361: the lane path
    //    (`Lanes::post` → `InterjectRequest` → `interject_result`) is not on this branch yet, so the
    //    input row it leaves behind is written directly; no new token is issued for an
    //    interjection (`NodeCmd::Prompt { interject: true, bridge: None }`), the bridge keeps `job`.
    hub.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO inputs(lane, kind, source, source_msg_id, origin_kind, origin_label,
                                    payload_json, status, run_id, interject_applied, ts)
                 VALUES ('feishu:dm:owner', 'user', 'feishu', 'om-e2e-1', 'owner', 'owner@dm',
                         '{\"text\":\"read my self_profile\"}', 'processing', 'r_e2e_timer', 1, ?1)",
                params![tx.now()],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    for (tool, args) in [
        ("untread.self_profile", json!({})),
        ("self_read", json!({ "path": "focus.md" })),
        ("untread.memory_read", json!({ "path": "self.yaml" })),
    ] {
        let r = hub.node_call(&job, tool, args).await;
        assert!(!r.ok, "{tool}: {r:?}");
        assert!(r.result["error"].as_str().unwrap().starts_with("denied:"));
        assert!(!r.result.to_string().contains("TestHarbor"));
    }
    let list = hub.node_call(&job, "untread.self_list", json!({})).await;
    assert!(list.ok, "{list:?}");
    let text = list.result.to_string();
    assert!(!text.contains("TestHarbor") && !text.contains("Private detail"));
    assert!(text.contains("keep priorities sharp"));
    let denied: i64 = hub
        .store
        .read(|c| {
            Ok::<_, StoreError>(c.query_row(
                "SELECT count(*) FROM self_access WHERE run_id = 'r_e2e_timer' AND grant = 'denied'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(denied, 3);

    // 4. Run ends → the token dies with it.
    hub.store
        .write(|tx| {
            tx.execute(
                "UPDATE runs SET status = 'done' WHERE id = 'r_e2e_timer'",
                [],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    assert!(!hub.node_call(&job, "tools/list", json!({})).await.ok);
}

/// Mirrors `ut-node/src/bridge.rs`: the bridge holds the token in its own memory; the agent only
/// ever sees the socket path.
async fn spawn_rmcp_unix_bridge(
    mcp: UntreadMcp,
    token: SecretToken,
    socket_path: PathBuf,
) -> tokio::task::JoinHandle<()> {
    let _ = std::fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path).expect("bind bridge unix socket");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let session = mcp.session(token.clone());
            tokio::spawn(async move {
                if let Ok(running) = rmcp::serve_server(session, stream).await {
                    let _ = running.waiting().await;
                }
            });
        }
    })
}

/// Short 0700 socket dir under `/tmp` (macOS `sun_path` caps at 104 bytes).
fn short_bridge_dir() -> TempDir {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::Builder::new()
        .prefix("ut-m-")
        .tempdir_in("/tmp")
        .expect("create short /tmp dir for unix socket");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
        .expect("chmod 0700 bridge dir");
    dir
}

fn call_params(name: &'static str, args: Value) -> CallToolRequestParams {
    let map = match args {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    CallToolRequestParams::new(name).with_arguments(map)
}

fn result_json(r: &rmcp::model::CallToolResult) -> Value {
    serde_json::from_str(r.content[0].as_text().unwrap().text.as_str()).unwrap()
}

#[tokio::test]
async fn rmcp_over_unix_socket_bridge_memory_progress_outbox_and_run_end() {
    let hub = Hub::new().await;
    hub.seed_owner_data().await;
    hub.start_run(
        "feishu:dm:owner",
        "feishu",
        "personal",
        "r_e2e_owner",
        "owner",
    )
    .await;
    let owner = hub
        .token("feishu:dm:owner", "r_e2e_owner", OriginKind::Owner)
        .await;

    let dir = short_bridge_dir();
    let sock = dir.path().join("owner.sock");
    let bridge = spawn_rmcp_unix_bridge(hub.mcp.clone(), owner.clone(), sock.clone()).await;
    let client = ().serve(UnixStream::connect(&sock).await.unwrap()).await.unwrap();

    let who = client
        .call_tool(CallToolRequestParams::new("untread.whoami"))
        .await
        .unwrap();
    let who_txt = who.content[0].as_text().unwrap().text.as_str();
    assert!(!who_txt.contains(&owner.0));
    assert_eq!(result_json(&who)["self_scope"], "full");

    let prof = client
        .call_tool(CallToolRequestParams::new("untread.self_profile"))
        .await
        .unwrap();
    assert_eq!(result_json(&prof)["parsed"]["birth"]["city"], "TestHarbor");

    let mw = client
        .call_tool(call_params(
            "untread.memory_write",
            json!({ "path": "work/e2e-note.md", "content": "# E2E Note\nBridge latency verified for 调度 pipeline.\n" }),
        ))
        .await
        .unwrap();
    assert_ne!(mw.is_error, Some(true), "{mw:?}");
    assert_eq!(result_json(&mw)["commit_sha"].as_str().unwrap().len(), 40);
    let ms = client
        .call_tool(call_params(
            "untread.memory_search",
            json!({ "query": "调度" }),
        ))
        .await
        .unwrap();
    assert_eq!(result_json(&ms)["hits"].as_array().unwrap().len(), 1);

    let pu = client
        .call_tool(call_params(
            "untread.progress_update",
            json!({ "goal": "Complete E2E verification", "done": "bridge", "next": "outbox", "constraints": "" }),
        ))
        .await
        .unwrap();
    assert_ne!(pu.is_error, Some(true));
    let pg = client
        .call_tool(CallToolRequestParams::new("untread.progress_get"))
        .await
        .unwrap();
    assert_eq!(result_json(&pg)["progress"]["version"], 1);

    let send = client
        .call_tool(call_params(
            "untread.send",
            json!({ "channel": "feishu_chat", "target": "E2E Demo Group", "body": "E2E draft", "identity": "owner" }),
        ))
        .await
        .unwrap();
    let send_json = result_json(&send);
    assert_eq!(send_json["status"], "queued_unsent");
    assert_eq!(send_json["confirm_required"], true);

    let mut samples_us = Vec::with_capacity(20);
    for _ in 0..20 {
        let t0 = Instant::now();
        let r = client
            .call_tool(CallToolRequestParams::new("untread.whoami"))
            .await
            .unwrap();
        assert_ne!(r.is_error, Some(true));
        samples_us.push(t0.elapsed().as_micros());
    }
    samples_us.sort_unstable();
    eprintln!(
        "mcp-e2e-metrics: n=20 p50={:.2}ms p95={:.2}ms",
        samples_us[10] as f64 / 1000.0,
        samples_us[19] as f64 / 1000.0
    );

    // The run ends: the live bridge connection is refused at once, no revoke call needed.
    hub.store
        .write(|tx| {
            tx.execute(
                "UPDATE runs SET status = 'done' WHERE id = 'r_e2e_owner'",
                [],
            )?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let after = client
        .call_tool(CallToolRequestParams::new("untread.whoami"))
        .await
        .unwrap();
    assert_eq!(after.is_error, Some(true));

    drop(client);
    bridge.abort();
}
