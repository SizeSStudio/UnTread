//! Local stdio MCP bridge for the `untread` tools (12 §2.2, §3.2).
//!
//! The run's short-lived bridge token must not reach the agent: not its environment, not the `mcpServers` text
//! (agy persists `session/new` params in its conversation DB, TS `agy-acp.ts`), not a rules file. So:
//!
//! ```text
//! ut-node ──stdin pipe: token──▶ `ut-node mcp-bridge serve`  (holds the token, listens on a 0700 unix socket)
//!                                        ▲
//! agent ──spawns per mcpServers──▶ `ut-node mcp-bridge connect --socket P`  (dumb stdio⇄socket pump, no token)
//! ```
//!
//! `serve` answers MCP itself in S0: it stands in for the hub's `untread` MCP (rmcp, in `ut-hub`), with one tool,
//! `ut_whoami`, that reports the lane/run/source the token is bound to, so a probe can prove the token arrived
//! without anyone printing it. In S1 `serve` forwards each frame to the hub with the token attached; the hub
//! verifies signature and expiry. Hand-written (≈100 lines of JSON-RPC) rather than rmcp because this side
//! only pumps frames; the real MCP server is the hub's.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_client_protocol::v1::schema::{McpServer, McpServerStdio};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use ut_protocol::api::types::{LaneId, SecretToken};
use ut_protocol::mcp::{TOOLS_LIST, ToolSpec, ToolsListResult};
use ut_protocol::node::{McpCall, McpResult};

/// What a bridge token is bound to (12 §3.2). The hub signs it; S0 carries the claims only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenClaims {
    pub lane: String,
    pub run: String,
    /// `owner` / `job` / `system` / `other`.
    pub source: String,
    /// Unix seconds.
    pub exp: u64,
}

const TOKEN_PREFIX: &str = "ut1";

/// Mint an S0 token: `ut1.<hex(json claims)>.<sig>`; `sig` is whatever the hub signs (opaque here).
pub fn mint_token(claims: &TokenClaims, sig: &str) -> String {
    let json = serde_json::to_vec(claims).unwrap_or_default();
    format!("{TOKEN_PREFIX}.{}.{sig}", hex(&json))
}

pub fn parse_token(token: &str) -> Option<TokenClaims> {
    let mut parts = token.trim().split('.');
    if parts.next()? != TOKEN_PREFIX {
        return None;
    }
    let body = unhex(parts.next()?)?;
    parts.next()?;
    serde_json::from_slice(&body).ok()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A running `serve` process for one run.
pub struct Bridge {
    child: Child,
    pub socket: PathBuf,
    dir: PathBuf,
    exe: PathBuf,
}

impl Bridge {
    /// Start `serve` and hand it the token over its stdin. Its stdin stays open: when this node process dies the
    /// bridge sees EOF and exits, so a bridge never outlives its run's owner.
    pub async fn start(exe: &Path, token: &str) -> std::io::Result<Self> {
        let dir = private_dir()?;
        let socket = dir.join("b.sock");
        let mut child = Command::new(exe)
            .args(["mcp-bridge", "serve", "--socket"])
            .arg(&socket)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("no stdin"))?;
        stdin.write_all(token.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;
        // Keep the write end alive for the bridge's lifetime (EOF = owner gone).
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("no stdout"))?;
        let mut ready = String::new();
        BufReader::new(stdout).read_line(&mut ready).await?;
        if ready.trim() != "ready" {
            return Err(std::io::Error::other(format!(
                "bridge did not start: {ready:?}"
            )));
        }
        tokio::spawn(async move {
            // Hold stdin open until the task is dropped with the runtime.
            let _keep = stdin;
            std::future::pending::<()>().await;
        });
        Ok(Self {
            child,
            socket,
            dir,
            exe: exe.to_path_buf(),
        })
    }

    /// The `mcpServers` entry handed to the agent: no env, no token, only the socket path.
    pub fn mcp_server(&self, name: &str) -> McpServer {
        McpServer::Stdio(
            McpServerStdio::new(name.to_string(), self.exe.clone()).args(vec![
                "mcp-bridge".into(),
                "connect".into(),
                "--socket".into(),
                self.socket.display().to_string(),
            ]),
        )
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    pub async fn stop(mut self) {
        let _ = self.child.kill().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Short path (unix sockets cap at ~104 bytes on macOS), owner-only.
/// Name = pid + per-process counter + clock; the counter keeps parallel bridges in one process apart
/// (clock alone collided in CI), and `create` failing on an existing dir retries instead of reusing it.
fn private_dir() -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    for _ in 0..16 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!(
            "/tmp/ut-b-{}-{seq:x}-{nanos:x}",
            std::process::id()
        ));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no free bridge socket dir",
    ))
}

/// `ut-node mcp-bridge serve --socket P`: read the token from stdin, then serve MCP on the socket.
pub async fn serve(socket: &Path) -> std::io::Result<()> {
    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut token = String::new();
    stdin.read_line(&mut token).await?;
    let token = token.trim().to_string();
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    let mut out = tokio::io::stdout();
    out.write_all(b"ready\n").await?;
    out.flush().await?;
    // Owner gone (stdin EOF): stop.
    let (gone_tx, mut gone) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let mut sink = String::new();
        while matches!(stdin.read_line(&mut sink).await, Ok(n) if n > 0) {
            sink.clear();
        }
        let _ = gone_tx.send(());
    });
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let token = token.clone();
                tokio::spawn(async move {
                    let (r, w) = stream.into_split();
                    let _ = serve_mcp(r, w, &token).await;
                });
            }
            _ = &mut gone => {
                let _ = std::fs::remove_file(socket);
                return Ok(());
            }
        }
    }
}

/// `ut-node mcp-bridge connect --socket P`: what the agent runs. Pumps stdio to the socket and back.
pub async fn connect(socket: &Path) -> std::io::Result<()> {
    let stream = UnixStream::connect(socket).await?;
    let (mut sr, mut sw) = stream.into_split();
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let up = async {
        tokio::io::copy(&mut stdin, &mut sw).await?;
        sw.shutdown().await
    };
    let down = async {
        tokio::io::copy(&mut sr, &mut stdout).await?;
        stdout.flush().await
    };
    tokio::select! {
        r = up => r,
        r = down => r,
    }
}

async fn serve_mcp<R, W>(r: R, mut w: W, token: &str) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut lines = BufReader::new(r).lines();
    while let Some(line) = lines.next_line().await? {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = msg.get("id").cloned() else {
            continue; // notifications (initialized, cancelled)
        };
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let reply = match handle_mcp(method, msg.get("params").unwrap_or(&Value::Null), token) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, message)) => {
                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
            }
        };
        let mut bytes = serde_json::to_vec(&reply).unwrap_or_default();
        bytes.push(b'\n');
        w.write_all(&bytes).await?;
        w.flush().await?;
    }
    Ok(())
}

fn handle_mcp(method: &str, params: &Value, token: &str) -> Result<Value, (i64, String)> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": params.get("protocolVersion").cloned().unwrap_or(json!("2025-06-18")),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "untread", "version": env!("CARGO_PKG_VERSION") },
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": [{
            "name": "ut_whoami",
            "description": "Report which UnTread lane and run this session belongs to.",
            "inputSchema": { "type": "object", "properties": {} },
        }]})),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if name != "ut_whoami" {
                return Err((-32602, format!("unknown tool {name}")));
            }
            // Bad or expired token: refuse (12 §3.2). The tool never echoes the token.
            let (text, is_error) = match parse_token(token) {
                Some(c) if c.exp > now_secs() => (
                    json!({ "lane": c.lane, "run": c.run, "source": c.source }).to_string(),
                    false,
                ),
                Some(_) => ("bridge token expired".to_string(), true),
                None => ("no valid bridge token".to_string(), true),
            };
            Ok(json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }))
        }
        _ => Err((-32601, format!("method not found: {method}"))),
    }
}

/// Request forwarded from [`HubMcpBridge`] to the node's `/node/v1` hub link.
pub struct ForwardedMcpCall {
    pub lane: LaneId,
    pub call: McpCall,
    pub reply: oneshot::Sender<McpResult>,
}

/// S1 in-process Unix-socket MCP bridge that forwards `tools/list` and `tools/call` to `ut-hub` via
/// `NodeFrame::McpCall` with the current run's [`SecretToken`] attached (12 §3.2).
///
/// The agent still spawns `ut-node mcp-bridge connect --socket <path>` with zero environment
/// variables and no token in `mcpServers`. New runs rotate the token in-place via
/// [`Self::rotate_token`]; interjections do NOT rotate it; [`Self::clear_token`] invalidates the
/// token between runs so late calls from a previous run can never borrow the next run's token.
pub struct HubMcpBridge {
    pub socket: PathBuf,
    dir: PathBuf,
    exe: PathBuf,
    token: Arc<RwLock<Option<SecretToken>>>,
    shutdown: Option<oneshot::Sender<()>>,
}

impl HubMcpBridge {
    pub async fn start(
        exe: &Path,
        lane: LaneId,
        initial_token: SecretToken,
        forward_tx: mpsc::UnboundedSender<ForwardedMcpCall>,
    ) -> std::io::Result<Self> {
        let dir = private_dir()?;
        let socket = dir.join("b.sock");
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket)?;
        let token = Arc::new(RwLock::new(Some(initial_token)));
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

        let token_srv = token.clone();
        let socket_path = socket.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break };
                        let token_c = token_srv.clone();
                        let forward_c = forward_tx.clone();
                        let lane_c = lane.clone();
                        tokio::spawn(async move {
                            let (r, w) = stream.into_split();
                            let _ = serve_forwarding_mcp(r, w, lane_c, token_c, forward_c).await;
                        });
                    }
                    _ = &mut shutdown_rx => {
                        let _ = std::fs::remove_file(&socket_path);
                        break;
                    }
                }
            }
        });

        Ok(Self {
            socket,
            dir,
            exe: exe.to_path_buf(),
            token,
            shutdown: Some(shutdown_tx),
        })
    }

    /// Rotate the run bridge token in-place when a new run starts (`interject = false`, 12 §3.2).
    pub fn rotate_token(&self, new_token: SecretToken) {
        if let Ok(mut guard) = self.token.write() {
            *guard = Some(new_token);
        }
    }

    /// Clear the active run token when a run ends or a seat is revoked so late tool calls cannot
    /// execute under an expired or next-run identity (12 §3.2).
    pub fn clear_token(&self) {
        if let Ok(mut guard) = self.token.write() {
            *guard = None;
        }
    }

    /// The `mcpServers` entry handed to the agent: no env, no token, only the socket path.
    pub fn mcp_server(&self, name: &str) -> McpServer {
        McpServer::Stdio(
            McpServerStdio::new(name.to_string(), self.exe.clone()).args(vec![
                "mcp-bridge".into(),
                "connect".into(),
                "--socket".into(),
                self.socket.display().to_string(),
            ]),
        )
    }

    pub fn stop(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Drop for HubMcpBridge {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Protocol tool specs → MCP `tools/list` entries.
fn mcp_tools(specs: &[ToolSpec]) -> Vec<Value> {
    specs
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": t.input_schema,
                "annotations": { "readOnlyHint": t.read_only },
            })
        })
        .collect()
}

/// Call ids for forwarded calls, unique per node process.
static CALL_SEQ: AtomicU64 = AtomicU64::new(1);

/// How long a forwarded `tools/list` may take before the bridge answers with an error.
const LIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Forward one call to the hub with the run's current token and wait for its result.
async fn forward_to_hub(
    forward_tx: &mpsc::UnboundedSender<ForwardedMcpCall>,
    lane: &LaneId,
    token: &RwLock<Option<SecretToken>>,
    tool: &str,
    args: Value,
    limit: std::time::Duration,
) -> Option<McpResult> {
    let token = token.read().ok().and_then(|g| g.clone())?;
    let (tx, rx) = oneshot::channel();
    forward_tx
        .send(ForwardedMcpCall {
            lane: lane.clone(),
            call: McpCall {
                call_id: format!("mcp-{}", CALL_SEQ.fetch_add(1, Ordering::Relaxed)),
                token,
                tool: tool.to_owned(),
                args,
            },
            reply: tx,
        })
        .ok()?;
    tokio::time::timeout(limit, rx).await.ok()?.ok()
}

async fn serve_forwarding_mcp<R, W>(
    r: R,
    mut w: W,
    lane: LaneId,
    token: Arc<RwLock<Option<SecretToken>>>,
    forward_tx: mpsc::UnboundedSender<ForwardedMcpCall>,
) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut lines = BufReader::new(r).lines();
    while let Some(line) = lines.next_line().await? {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = msg.get("id").cloned() else {
            continue;
        };
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").unwrap_or(&Value::Null);
        let reply = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": params.get("protocolVersion").cloned().unwrap_or(json!("2025-06-18")),
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "untread", "version": env!("CARGO_PKG_VERSION") },
                }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => {
                // The hub is the source (12 §3.2): it lists only what this run's origin may call.
                let listed = forward_to_hub(
                    &forward_tx,
                    &lane,
                    &token,
                    TOOLS_LIST,
                    json!({}),
                    LIST_TIMEOUT,
                )
                .await
                .map(|r| {
                    if r.ok {
                        serde_json::from_value::<ToolsListResult>(r.result)
                            .map(|l| mcp_tools(&l.tools))
                            .ok()
                    } else {
                        // A refusal (token expired, run over, no MCP) lists nothing.
                        Some(Vec::new())
                    }
                });
                // Fail closed (12 §3.2): never a local full list, which would show `self_*` /
                // `rules_write` to origins that may not see them. No token lists nothing; no answer
                // is an error, so the agent asks again instead of caching a list.
                let listed = if token.read().ok().is_some_and(|g| g.is_none()) {
                    Some(Some(Vec::new()))
                } else {
                    listed
                };
                match listed {
                    Some(Some(tools)) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "tools": tools }
                    }),
                    Some(None) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32603, "message": "hub sent an unreadable tools/list" }
                    }),
                    None => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32603, "message": "hub unavailable for tools/list" }
                    }),
                }
            }
            "tools/call" => {
                let tool = params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let call_id = format!("mcp-{}", CALL_SEQ.fetch_add(1, Ordering::Relaxed));
                let cur_token = token.read().ok().and_then(|g| g.clone());
                let Some(cur_token) = cur_token else {
                    let reply = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "content": [{ "type": "text", "text": "no active run bridge token" }], "isError": true }
                    });
                    let mut bytes = serde_json::to_vec(&reply).unwrap_or_default();
                    bytes.push(b'\n');
                    w.write_all(&bytes).await?;
                    w.flush().await?;
                    continue;
                };
                let (tx, rx) = oneshot::channel();
                let sent = forward_tx.send(ForwardedMcpCall {
                    lane: lane.clone(),
                    call: McpCall {
                        call_id,
                        token: cur_token,
                        tool,
                        args,
                    },
                    reply: tx,
                });
                if sent.is_err() {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "content": [{ "type": "text", "text": "hub link disconnected" }], "isError": true }
                    })
                } else {
                    match tokio::time::timeout(std::time::Duration::from_secs(60), rx).await {
                        Ok(Ok(res)) => {
                            let text = match &res.result {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            };
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "content": [{ "type": "text", "text": text }], "isError": !res.ok }
                            })
                        }
                        Ok(Err(_)) => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "content": [{ "type": "text", "text": "hub link disconnected" }], "isError": true }
                        }),
                        Err(_) => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "content": [{ "type": "text", "text": "hub MCP call timed out" }], "isError": true }
                        }),
                    }
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("method not found: {method}") }
            }),
        };
        let mut bytes = serde_json::to_vec(&reply).unwrap_or_default();
        bytes.push(b'\n');
        w.write_all(&bytes).await?;
        w.flush().await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ut_protocol::mcp::McpTool;

    #[derive(Clone, Copy, PartialEq)]
    enum Hub {
        Lists,
        Refuses,
        Silent,
    }

    async fn ask_list(token: Option<SecretToken>, hub: Hub) -> Value {
        let (client, server) = tokio::io::duplex(64 * 1024);
        let (sr, sw) = tokio::io::split(server);
        let (fwd_tx, mut fwd_rx) = mpsc::unbounded_channel::<ForwardedMcpCall>();
        let hub_task = tokio::spawn(async move {
            while let Some(f) = fwd_rx.recv().await {
                assert_eq!(f.call.tool, TOOLS_LIST);
                let reply = match hub {
                    Hub::Lists => McpResult {
                        call_id: f.call.call_id,
                        ok: true,
                        result: serde_json::to_value(ToolsListResult {
                            tools: vec![McpTool::ALL[0].spec()],
                        })
                        .unwrap(),
                    },
                    Hub::Refuses => McpResult {
                        call_id: f.call.call_id,
                        ok: false,
                        result: json!({ "error": "unauthorized: run ended" }),
                    },
                    // Dropping the reply sender = the link went away mid-call.
                    Hub::Silent => continue,
                };
                let _ = f.reply.send(reply);
            }
        });
        let serve = tokio::spawn(serve_forwarding_mcp(
            sr,
            sw,
            LaneId("lane:t".into()),
            Arc::new(RwLock::new(token)),
            fwd_tx,
        ));
        let (cr, mut cw) = tokio::io::split(client);
        cw.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n")
            .await
            .unwrap();
        let mut lines = BufReader::new(cr).lines();
        let line = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        drop(cw);
        serve.abort();
        hub_task.abort();
        serde_json::from_str(&line).unwrap()
    }

    fn names(reply: &Value) -> Vec<String> {
        reply
            .pointer("/result/tools")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|t| t["name"].as_str().unwrap_or("").to_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn tools_list_comes_from_the_hub_and_fails_closed() {
        let from_hub = ask_list(Some(SecretToken("tok".into())), Hub::Lists).await;
        let tools = from_hub
            .pointer("/result/tools")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(tools.len(), 1);
        let spec = McpTool::ALL[0].spec();
        assert_eq!(tools[0]["name"], json!(spec.name));
        assert_eq!(tools[0]["inputSchema"], spec.input_schema);
        assert_eq!(
            tools[0]["annotations"]["readOnlyHint"],
            json!(spec.read_only)
        );

        // No run token, or the hub refuses: nothing listed (never the full protocol set).
        for reply in [
            ask_list(None, Hub::Lists).await,
            ask_list(Some(SecretToken("tok".into())), Hub::Refuses).await,
        ] {
            assert!(reply.pointer("/result/tools").is_some(), "{reply}");
            assert_eq!(names(&reply), Vec::<String>::new(), "{reply}");
        }
        // The hub never answers: an error, so the agent doesn't cache a list.
        let silent = ask_list(Some(SecretToken("tok".into())), Hub::Silent).await;
        assert_eq!(silent.pointer("/error/code"), Some(&json!(-32603)));
        assert!(silent.pointer("/result").is_none());
    }

    #[test]
    fn token_roundtrip_and_tool_answers() {
        let c = TokenClaims {
            lane: "lane-x".into(),
            run: "run-1".into(),
            source: "owner".into(),
            exp: now_secs() + 600,
        };
        let t = mint_token(&c, "sig");
        assert_eq!(parse_token(&t), Some(c));
        let r = handle_mcp("tools/call", &json!({"name": "ut_whoami"}), &t).unwrap();
        let text = r
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .unwrap();
        assert!(text.contains("run-1") && !text.contains(&t));

        let expired = mint_token(
            &TokenClaims {
                exp: 1,
                ..parse_token(&t).unwrap()
            },
            "sig",
        );
        let r = handle_mcp("tools/call", &json!({"name": "ut_whoami"}), &expired).unwrap();
        assert_eq!(r["isError"], json!(true));
        let r = handle_mcp("tools/call", &json!({"name": "ut_whoami"}), "forged").unwrap();
        assert_eq!(r["isError"], json!(true));
    }
}
