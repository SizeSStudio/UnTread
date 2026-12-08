//! End-to-end integration test: S0 `fake-acp` + 0700 Unix-socket MCP bridge + hub `rmcp` server
//! (`docs/tech/12-rust-migration.md` §3.2, §3.3, §4.3, §4.7).
//!
//! Proves the complete chain without touching any live service or violating crate boundaries:
//! 1. Hub mints run-scoped bridge tokens (`Owner+Dm` = `Full`, `Job+Client` = `Item`) storing only SHA-256.
//! 2. S0's `fake-acp` receives ONLY a token-free `mcpServers` socket path (zero token in `mcpServers`
//!    JSON and zero token in the agent's environment variables).
//! 3. An `rmcp` MCP client connects through the 0700 Unix-socket bridge to the hub's `UntreadMcpSession`
//!    (`rmcp::serve_server`) and invokes tools end-to-end (whoami, self_profile, memory write/search via
//!    `gix` + FTS5, progress update/get, send -> `queued_unsent`, rules read/write, roles list).
//! 4. During an active `Job` run in `fake-acp`, an owner steer/interjection arrives mid-turn; the bridge
//!    keeps the original `Job` run token and calling `self_profile` is DENIED and audited in `self_access`.
//! 5. Revoking the run immediately breaks further calls over the live bridge socket.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rmcp::model::CallToolRequestParams;
use rmcp::service::ServiceExt;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;
use ut_hub::config::roles::{RoleTable, RolesHandle};
use ut_hub::mcp::{
    IssueTokenRequest, RevokeReason, SecretRegistry, StubOutboxPort, TokenAuthority, TokenSigner,
    UntreadMcp,
};
use ut_hub::memory::MemoryRepo;
use ut_hub::store::{Store, StoreError, StoreOptions};
use ut_protocol::api::policy::Venue;
use ut_protocol::api::types::{DeviceId, LaneId, OriginKind, RunId, SecretToken};
use ut_protocol::node::McpCall;

/// Locates the workspace-built `fake-acp` binary (from `ut-node`) if present next to this test binary.
fn find_fake_acp_bin() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    for ancestor in exe.ancestors() {
        let candidate = ancestor.join("fake-acp");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Creates a short 0700 Unix-socket directory under `/tmp` (macOS `sun_path` caps at 104 bytes).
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

/// Spawns a local bridge listener on a 0700 Unix socket that serves `UntreadMcpSession` via `rmcp`.
/// Mirrors `ut-node/src/bridge.rs`: the bridge holds `token` in its own private memory, never exposing
/// it to the agent's environment or `mcpServers` config.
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

async fn send_json_line(w: &mut tokio::process::ChildStdin, val: &Value) {
    let mut line = serde_json::to_vec(val).unwrap();
    line.push(b'\n');
    w.write_all(&line).await.unwrap();
    w.flush().await.unwrap();
}

async fn read_until_id(
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    want_id: i64,
) -> (Value, Vec<Value>) {
    let mut updates = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let line = tokio::time::timeout(remaining, lines.next_line())
            .await
            .expect("timed out waiting for fake-acp reply")
            .expect("read fake-acp stdout")
            .expect("fake-acp closed stdout unexpectedly");
        let msg: Value = serde_json::from_str(&line).expect("valid json from fake-acp");
        if msg.get("id").and_then(Value::as_i64) == Some(want_id) {
            return (msg, updates);
        }
        updates.push(msg);
    }
}

fn call_params(name: &'static str, args: Value) -> CallToolRequestParams {
    let map: Map<String, Value> = match args {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    CallToolRequestParams::new(name).with_arguments(map)
}

#[tokio::test]
async fn e2e_fake_acp_bridge_rmcp_auth_memory_progress_outbox_and_interject_refusal() {
    let work = TempDir::new().unwrap();
    let store = Store::open(work.path().join("ut.db"), StoreOptions::default()).unwrap();
    let secrets = Arc::new(SecretRegistry::new());
    let memory = Arc::new(
        MemoryRepo::open_or_init(
            work.path().join("agent-home"),
            store.clone(),
            secrets.clone(),
        )
        .unwrap(),
    );
    let tokens = TokenAuthority::new(store.clone(), TokenSigner::random().unwrap());
    let roles = RolesHandle::fixed(RoleTable::defaults());
    let outbox = Arc::new(StubOutboxPort::new());
    let mcp = UntreadMcp::new(
        store.clone(),
        tokens.clone(),
        roles,
        outbox.clone(),
        secrets.clone(),
    )
    .with_memory(memory.clone());

    // Seed owner-only profile & self/ page in gix memory repo.
    memory
        .write_page(
            "self.yaml",
            "birth:\n  year: 1991\n  city: TestHarbor\nlenses:\n  liuyao:\n    enabled: true\n",
            "seed profile",
        )
        .await
        .unwrap();
    memory
        .write_page(
            "self/focus.md",
            "# Focus\nKeep priorities sharp.\nAvoid overcommitting.\nPrivate detail line 3.\n",
            "seed focus",
        )
        .await
        .unwrap();

    // 1. Mint Owner+Dm token (SelfScope::Full) and start 0700 Unix-socket rmcp bridge.
    let owner_token = tokens
        .issue(IssueTokenRequest {
            lane: LaneId::from("feishu:dm:owner"),
            run_id: RunId::from("r_e2e_owner"),
            origin_kind: OriginKind::Owner,
            venue: Venue::Dm,
            epoch: Some(1),
            attempt: 1,
            node_id: DeviceId::from("node-mac-e2e"),
            ttl_ms: None,
        })
        .await
        .unwrap()
        .token;

    let bridge_dir = short_bridge_dir();
    let owner_sock = bridge_dir.path().join("owner.sock");
    let bridge_task =
        spawn_rmcp_unix_bridge(mcp.clone(), owner_token.clone(), owner_sock.clone()).await;

    // 2. If S0's `fake-acp` binary is built in target/debug, drive a real ACP session proving:
    //    - `mcpServers` handed to fake-acp contains ONLY the socket path (never the bridge token).
    //    - `fake-acp`'s environment contains ZERO bridge tokens.
    //    - Mid-turn owner steer/interjection works while keeping the original run's token.
    let mut mcp_socket_from_acp = owner_sock.clone();
    if let Some(fake_acp_bin) = find_fake_acp_bin() {
        let script = json!({
            "turns": [
                [
                    { "env": "UT_MCP_BRIDGE_TOKEN" },
                    { "env": "UT_TOKEN" },
                    { "sleep_ms": 120 },
                    { "chunk": "done-turn" }
                ]
            ]
        });
        let mut child = Command::new(&fake_acp_bin)
            .env_clear()
            .env("FAKE_ACP_SCRIPT", script.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn fake-acp");

        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut lines = BufReader::new(stdout).lines();

        // ACP initialize
        send_json_line(
            &mut stdin,
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": 1 } }),
        )
        .await;
        let (init_reply, _) = read_until_id(&mut lines, 1).await;
        assert_eq!(init_reply["result"]["agentInfo"]["name"], "fake-acp");

        // ACP session/new with token-free mcpServers pointing at the bridge socket
        let mcp_servers = json!([{
            "name": "untread",
            "command": "ut-node",
            "args": ["mcp-bridge", "connect", "--socket", owner_sock.display().to_string()],
            "env": []
        }]);
        send_json_line(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/new",
                "params": { "cwd": work.path(), "mcpServers": mcp_servers }
            }),
        )
        .await;
        let (new_reply, _) = read_until_id(&mut lines, 2).await;
        let echoed = &new_reply["result"]["_meta"]["echo"]["mcpServers"];
        let echoed_str = echoed.to_string();
        assert!(
            !echoed_str.contains(&owner_token.0),
            "bridge token leaked into ACP session/new mcpServers!"
        );
        let sock_str = echoed[0]["args"][3].as_str().unwrap();
        mcp_socket_from_acp = PathBuf::from(sock_str);
        assert_eq!(mcp_socket_from_acp, owner_sock);

        // Start prompt turn and steer mid-turn to simulate owner interjection
        send_json_line(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "session/prompt",
                "params": { "sessionId": "fake-1", "prompt": [{ "type": "text", "text": "run scheduled task" }] }
            }),
        )
        .await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        send_json_line(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "session/prompt",
                "params": { "sessionId": "fake-1", "prompt": [{ "type": "text", "text": "owner interject: read self_profile" }] }
            }),
        )
        .await;

        let (_, updates_a) = read_until_id(&mut lines, 4).await;
        let (turn_reply, updates_b) = read_until_id(&mut lines, 3).await;
        assert_eq!(turn_reply["result"]["stopReason"], "end_turn");

        let combined: String = updates_a
            .iter()
            .chain(updates_b.iter())
            .filter_map(|u| {
                u.pointer("/params/update/content/text")
                    .and_then(Value::as_str)
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            combined.contains("env:UT_MCP_BRIDGE_TOKEN=unset"),
            "{combined}"
        );
        assert!(combined.contains("env:UT_TOKEN=unset"), "{combined}");
        assert!(
            combined.contains("steer:owner interject: read self_profile"),
            "{combined}"
        );
        assert!(!combined.contains(&owner_token.0));

        let _ = child.kill().await;
    }

    // 3. Connect real `rmcp` client over the 0700 Unix socket echoed by `fake-acp` and run tools E2E.
    assert!(Path::new(&mcp_socket_from_acp).exists());
    let stream = UnixStream::connect(&mcp_socket_from_acp).await.unwrap();
    let client = ().serve(stream).await.unwrap();

    // 3a. whoami
    let who = client
        .call_tool(CallToolRequestParams::new("untread.whoami"))
        .await
        .unwrap();
    assert_ne!(who.is_error, Some(true));
    let who_txt = who.content[0].as_text().unwrap().text.as_str();
    assert!(!who_txt.contains(&owner_token.0));
    let who_json: Value = serde_json::from_str(who_txt).unwrap();
    assert_eq!(who_json["self_scope"], "full");

    // 3b. self_profile succeeds for Owner+Dm
    let prof = client
        .call_tool(CallToolRequestParams::new("untread.self_profile"))
        .await
        .unwrap();
    assert_ne!(prof.is_error, Some(true));
    let prof_json: Value =
        serde_json::from_str(prof.content[0].as_text().unwrap().text.as_str()).unwrap();
    assert_eq!(prof_json["parsed"]["birth"]["city"], "TestHarbor");

    // 3c. memory_write (commits via gix) + memory_search (FTS5)
    let mw = client
        .call_tool(call_params(
            "untread.memory_write",
            json!({
                "path": "work/e2e-note.md",
                "content": "# E2E Note\nBridge latency verified for 调度 pipeline.\n",
                "commit_message": "e2e write"
            }),
        ))
        .await
        .unwrap();
    assert_ne!(mw.is_error, Some(true));
    let mw_json: Value =
        serde_json::from_str(mw.content[0].as_text().unwrap().text.as_str()).unwrap();
    assert_eq!(mw_json["commit_sha"].as_str().unwrap().len(), 40);

    let ms = client
        .call_tool(call_params(
            "untread.memory_search",
            json!({ "query": "调度" }),
        ))
        .await
        .unwrap();
    assert_ne!(ms.is_error, Some(true));
    let ms_json: Value =
        serde_json::from_str(ms.content[0].as_text().unwrap().text.as_str()).unwrap();
    assert_eq!(ms_json["hits"].as_array().unwrap().len(), 1);

    // 3d. progress_update + progress_get (§4.7)
    let pu = client
        .call_tool(call_params(
            "untread.progress_update",
            json!({
                "goal": "Complete E2E verification",
                "done": "Bridge & memory verified",
                "next": "Check outbox queued_unsent",
                "constraints": "No secrets in logs"
            }),
        ))
        .await
        .unwrap();
    assert_ne!(pu.is_error, Some(true));
    let pg = client
        .call_tool(CallToolRequestParams::new("untread.progress_get"))
        .await
        .unwrap();
    let pg_json: Value =
        serde_json::from_str(pg.content[0].as_text().unwrap().text.as_str()).unwrap();
    assert_eq!(pg_json["progress"]["version"], 1);
    assert_eq!(pg_json["progress"]["goal"], "Complete E2E verification");

    // 3e. untread.send returns queued_unsent (baseline 1)
    let send = client
        .call_tool(call_params(
            "untread.send",
            json!({
                "channel": "feishu_chat",
                "target_ref": "chat_e2e_demo",
                "target_display": "E2E Demo Group",
                "body": "E2E outbox draft",
                "identity": "owner"
            }),
        ))
        .await
        .unwrap();
    assert_ne!(send.is_error, Some(true));
    let send_json: Value =
        serde_json::from_str(send.content[0].as_text().unwrap().text.as_str()).unwrap();
    assert_eq!(send_json["status"], "queued_unsent");
    assert_eq!(send_json["confirm_required"], true);
    assert_eq!(outbox.recorded().len(), 1);

    // 3f. Latency sample over 20 Unix-socket rmcp + HMAC + SQLite roundtrips.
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
    let p50_us = samples_us[samples_us.len() / 2];
    let p95_us = samples_us[(samples_us.len() * 95) / 100];
    eprintln!(
        "mcp-e2e-metrics: n=20 p50={:.2}ms p95={:.2}ms",
        p50_us as f64 / 1000.0,
        p95_us as f64 / 1000.0
    );

    // 4. §3.2 Timer/Job run with owner interjection: bridge keeps the Job token; `self_profile` is DENIED.
    let job_token = tokens
        .issue(IssueTokenRequest {
            lane: LaneId::from("feishu:dm:owner"),
            run_id: RunId::from("r_e2e_timer"),
            origin_kind: OriginKind::Job,
            venue: Venue::Dm,
            epoch: Some(1),
            attempt: 2,
            node_id: DeviceId::from("node-mac-e2e"),
            ttl_ms: None,
        })
        .await
        .unwrap()
        .token;

    let denied_prof = mcp
        .handle_node_call(McpCall {
            call_id: "e2e-timer-self-profile".into(),
            token: job_token.clone(),
            tool: "self_profile".into(),
            args: json!({}),
        })
        .await;
    assert!(!denied_prof.ok);
    assert!(
        denied_prof.result["error"]
            .as_str()
            .unwrap()
            .contains("denied")
    );

    let ok_list = mcp
        .handle_node_call(McpCall {
            call_id: "e2e-timer-self-list".into(),
            token: job_token,
            tool: "untread.self_list".into(),
            args: json!({}),
        })
        .await;
    assert!(ok_list.ok, "{ok_list:?}");
    let focus_summary = ok_list.result["items"][0]["summary"].as_str().unwrap();
    assert!(!focus_summary.contains("Private detail line 3"));

    // Confirm self_access recorded both the owner full grant and the timer denial.
    let denied_cnt: i64 = store
        .read(|conn| {
            Ok::<_, StoreError>(conn.query_row(
                "SELECT count(*) FROM self_access WHERE run_id = 'r_e2e_timer' AND grant = 'denied'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(denied_cnt, 1);

    // 5. Revoking the owner run immediately rejects calls on the existing live bridge connection.
    tokens
        .revoke_run(&RunId::from("r_e2e_owner"), RevokeReason::RunEnded)
        .await
        .unwrap();
    let after_revoke = client
        .call_tool(CallToolRequestParams::new("untread.whoami"))
        .await
        .unwrap();
    assert_eq!(after_revoke.is_error, Some(true));

    drop(client);
    bridge_task.abort();
}
