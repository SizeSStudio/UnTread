//! `fake-acp`: a scripted ACP agent for tests (12 §4 end-to-end, P2).
//!
//! `fake-acp --version` prints a Node 24 version line (it stands in for `node` in claude-agent-acp probes).
//!
//! `fake-acp <script.json>` (or `FAKE_ACP_SCRIPT=<json>`, or `$HOME/.fake-acp.json` when started by a
//! real node, which passes only allowlisted env and its own agent argv). Each `session/prompt` plays the next turn; the last
//! turn repeats. Steps:
//!
//! | step | effect |
//! |---|---|
//! | `{"chunk": "text"}` / `{"thought": "text"}` | stream an `agent_message_chunk` / `agent_thought_chunk` |
//! | `{"sleep_ms": n}` | wait; a `session/cancel` ends the turn with `cancelled` |
//! | `{"permission": {"title": "...", "kind": "execute"}}` | ask `session/request_permission`, then stream `permission:<optionId or cancelled>` |
//! | `{"error": {"code": -32603, "message": "...", "data": {...}}}` | fail the prompt with that JSON-RPC error (no capacity, quota…) |
//! | `{"exit": 1}` | die mid-turn without answering (network drop / crash) |
//! | `{"hang": true}` | never answer (slow upstream; tests cancel or time out) |
//! | `{"open": "/path"}` | open the path and wait for it (a FIFO with no writer blocks, like agy reading a skill link the OS holds) |
//! | `{"env": "NAME"}` | stream `env:NAME=<value or unset>` (proves what reached the agent's environment) |
//! | `{"stop": "end_turn"}` | answer the prompt (default `end_turn` if the turn just runs out) |
//! | `{"mcp": {"method": "tools/list", "params": {...}}}` | start the session's first stdio `mcpServers` entry like a real agent, `initialize`, send the request, stream `mcp:<method>:<result or error JSON>` |
//! | `{"cached_tools": true}` | stream `cached_tools:<JSON>`: what `list_tools_on_open` listed when the session opened |
//! | `{"prompt_blocks": true}` | stream `blocks:<JSON>`: each prompt block's `type`, `mimeType` and `text` (attachments) |
//!
//! Script-level options: `new_session_delay_ms` / `resume_delay_ms` (a slow `session/new`, or
//! `session/load|resume`, like agy's ~2 s), `turn_index_file` (persist the scripted turn index
//! across respawned fake processes), `list_tools_on_open` (list the MCP tools while opening the
//! session, as agy does inside `session/new`), `session_log` (append `<method> <cwd>` of every session
//! open to this file: counts opens across agent processes), `fail_open_marker` (fail the first
//! non-probe `session/new` of all processes: the marker file is created then).
//!
//! Script flag `"no_commands": true` skips the `available_commands_update` after `session/new`.
//! Script flag `"prompt_images": true` advertises `promptCapabilities.image`.
//!
//! A `session/prompt` that arrives during a turn is a steer: the turn streams `steer:<text>` at its next step.
//! By default the steer request is answered with `end_turn` at that point. With `"steer_supersedes": true` the
//! fake behaves like agy 1.5.25 (P2 trace): the *original* prompt is answered `end_turn` at once and the turn
//! goes on under the steer's request id, which gets the final stop reason.
//!
//! Hand-written JSON-RPC (not the SDK's agent side) on purpose: it must be able to misbehave in ways a correct
//! agent implementation cannot (die mid-frame, never answer).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, Notify, mpsc, oneshot};

type Out = mpsc::UnboundedSender<Value>;

#[derive(Default)]
struct Shared {
    /// Prompt texts so far, replayed on `session/load`.
    history: Vec<(String, String)>,
    pending: HashMap<u64, oneshot::Sender<Value>>,
    turn_active: bool,
    /// Request id that will receive this turn's final answer.
    carrier: Option<Value>,
    /// Pending steers; `None` id = already handed over as carrier.
    steers: Vec<(Option<Value>, String)>,
    config: HashMap<String, String>,
    mode: String,
    /// Explicit `_meta.claudeCode.options.tools` allowlist when supplied (`None` = unrestricted).
    allowed_tools: Option<Vec<String>>,
    /// Explicit `_meta.claudeCode.options.disallowedTools`.
    disallowed_tools: Vec<String>,
    /// Persona text captured from the latest `session/new` so tests can assert rule injection.
    last_persona: String,
    /// `mcpServers` from the latest `session/new` (the `mcp` step talks to the first stdio one).
    mcp_servers: Value,
    /// `tools/list` answer taken while opening the session (`list_tools_on_open`).
    cached_tools: Option<String>,
}

struct Fake {
    script: Value,
    out: Out,
    shared: Mutex<Shared>,
    cancel: Notify,
    next_turn: AtomicU64,
    next_req: AtomicU64,
    next_session: AtomicU64,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // Stands in for `node` too: the claude-agent-acp probe checks `<program> --version` for Node >= 24.
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("v24.0.0");
        return;
    }
    let script = load_script();
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(v) = rx.recv().await {
            let mut line = serde_json::to_vec(&v).unwrap_or_default();
            line.push(b'\n');
            if stdout.write_all(&line).await.is_err() || stdout.flush().await.is_err() {
                break;
            }
        }
    });
    if let Some(marker) = script.get("pid_marker").and_then(Value::as_str) {
        let _ = std::fs::write(marker, std::process::id().to_string());
    }
    let fake = Arc::new(Fake {
        script,
        out: tx,
        shared: Mutex::new(Shared {
            mode: "default".into(),
            ..Default::default()
        }),
        cancel: Notify::new(),
        next_turn: AtomicU64::new(0),
        next_req: AtomicU64::new(1_000_000),
        next_session: AtomicU64::new(0),
    });
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        fake.clone().dispatch(msg).await;
    }
}

fn load_script() -> Value {
    let raw = std::env::var("FAKE_ACP_SCRIPT")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::args()
                .nth(1)
                .and_then(|path| std::fs::read_to_string(path).ok())
        })
        // Started through a real node (e.g. as `agy acp --stdio`): the agent env is an allowlist and
        // argv is the agent's, so the script waits in `$HOME/.fake-acp.json`.
        .or_else(|| {
            let home = std::env::var_os("HOME")?;
            std::fs::read_to_string(std::path::Path::new(&home).join(".fake-acp.json")).ok()
        })
        .unwrap_or_default();
    serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "turns": [[{ "chunk": "ok" }]] }))
}

fn reply(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn fail(id: &Value, code: i64, message: &str, data: Option<&Value>) -> Value {
    let mut err = json!({ "code": code, "message": message });
    if let Some(d) = data {
        err["data"] = d.clone();
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": err })
}

fn update(session: &str, update: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": session, "update": update } })
}

fn chunk(session: &str, kind: &str, text: &str) -> Value {
    update(
        session,
        json!({ "sessionUpdate": kind, "content": { "type": "text", "text": text } }),
    )
}

fn prompt_text(params: &Value) -> String {
    params
        .get("prompt")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

impl Fake {
    fn send(&self, v: Value) {
        let _ = self.out.send(v);
    }

    /// `session_log`: one line `<method> <cwd>` per session open, across every agent process a test
    /// starts (the node's probes open sessions too, in their own cwd).
    fn log_open(&self, how: &str, params: &Value) {
        if let Some(path) = self.script.get("session_log").and_then(Value::as_str) {
            use std::io::Write as _;
            let cwd = params.get("cwd").and_then(Value::as_str).unwrap_or("");
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(f, "{how} {cwd}");
            }
        }
    }

    async fn open_delay(&self) {
        if let Some(ms) = self.script.get("resume_delay_ms").and_then(Value::as_u64) {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
    }

    /// `list_tools_on_open`: like agy, list the MCP tools while the session opens, before answering.
    async fn list_tools_on_open(&self, params: &Value) {
        if self
            .script
            .get("list_tools_on_open")
            .and_then(Value::as_bool)
            != Some(true)
        {
            return;
        }
        let Some(servers) = params.get("mcpServers").cloned() else {
            return;
        };
        let listed = match mcp_roundtrip(&servers, "tools/list", json!({})).await {
            Ok(v) => v.to_string(),
            Err(e) => json!({ "fake_error": e }).to_string(),
        };
        let mut sh = self.shared.lock().await;
        sh.mcp_servers = servers;
        sh.cached_tools = Some(listed);
    }

    fn session_state(&self, id: &str, shared: &Shared) -> Value {
        json!({
            "sessionId": id,
            "modes": { "currentModeId": shared.mode, "availableModes": [
                { "id": "default", "name": "Default" }, { "id": "wide", "name": "Wide" } ] },
            "configOptions": [{ "id": "mode", "type": "select",
                "currentValue": shared.config.get("mode").cloned().unwrap_or_else(|| "default".into()),
                "options": [{ "value": "default" }, { "value": "wide" }] },
                { "id": "effort", "type": "select", "category": "thought_level",
                "currentValue": shared.config.get("effort").cloned().unwrap_or_else(|| "medium".into()),
                "options": [{ "value": "low", "name": "Low" }, { "value": "medium", "name": "Medium" },
                            { "value": "high", "name": "High" }] }],
            "models": { "currentModelId": shared.config.get("model").cloned().unwrap_or_else(|| "fake-fast".into()), "availableModels": [
                { "modelId": "fake-fast", "name": "Fake Fast" }, { "modelId": "fake-deep", "name": "Fake Deep" } ] },
        })
    }

    async fn dispatch(self: Arc<Self>, msg: Value) {
        let id = msg.get("id").cloned();
        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_string);
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let (Some(method), Some(id)) = (method.clone(), id.clone()) else {
            // A response to one of our requests, or a notification.
            if let (None, Some(id)) = (&method, id.and_then(|i| i.as_u64())) {
                if let Some(tx) = self.shared.lock().await.pending.remove(&id) {
                    let _ = tx.send(msg.get("result").cloned().unwrap_or(Value::Null));
                }
            } else if method.as_deref() == Some("session/cancel") {
                if let Some(marker) = self.script.get("cancel_marker").and_then(Value::as_str) {
                    let _ = std::fs::write(marker, "cancelled");
                }
                self.cancel.notify_waiters();
                self.cancel.notify_one();
            }
            return;
        };
        let session = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("fake-1")
            .to_string();
        match method.as_str() {
            "initialize" => self.send(reply(
                &id,
                json!({
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "loadSession": true,
                        "promptCapabilities": {
                            "image": self.script.get("prompt_images").and_then(Value::as_bool).unwrap_or(false),
                            "embeddedContext": true,
                        },
                        "sessionCapabilities": { "resume": {}, "close": {} },
                    },
                    "agentInfo": { "name": "fake-acp", "version": env!("CARGO_PKG_VERSION") },
                    "authMethods": [],
                    "_meta": { "steering": { "supported": true } },
                }),
            )),
            "session/new" => {
                self.log_open("new", &params);
                let probe = params
                    .get("cwd")
                    .and_then(Value::as_str)
                    .is_some_and(|c| c.contains("probe-cwd"));
                if let Some(marker) = self.script.get("fail_open_marker").and_then(Value::as_str)
                    && !probe
                    && std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(marker)
                        .is_ok()
                {
                    self.send(fail(&id, -32603, "fake: session/new failed", None));
                    return;
                }
                if let Some(ms) = self
                    .script
                    .get("new_session_delay_ms")
                    .and_then(Value::as_u64)
                {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                }
                self.list_tools_on_open(&params).await;
                let mut sh = self.shared.lock().await;
                sh.history.clear();
                let cc_opts = params.pointer("/_meta/claudeCode/options");
                sh.allowed_tools = cc_opts
                    .and_then(|o| o.get("tools"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    });
                sh.disallowed_tools = cc_opts
                    .and_then(|o| o.get("disallowedTools"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                sh.last_persona = params
                    .pointer("/_meta/antigravity/systemPrompt/append")
                    .or_else(|| params.pointer("/_meta/claudeCode/options/systemPrompt/append"))
                    .or_else(|| params.get("systemPrompt"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let seq = self.next_session.fetch_add(1, Ordering::SeqCst) + 1;
                let sid =
                    if self.script.get("session_id_seq").and_then(Value::as_bool) == Some(true) {
                        format!("fake-{seq}")
                    } else {
                        "fake-1".to_string()
                    };
                if let Some(m) = params.get("mcpServers") {
                    sh.mcp_servers = m.clone();
                }
                let mut state = self.session_state(&sid, &sh);
                // Echo what the client injected, so tests can check persona plumbing.
                state["_meta"] = json!({ "echo": { "systemPrompt": params.get("systemPrompt"), "meta": params.get("_meta"),
                    "mcpServers": params.get("mcpServers") } });
                self.send(reply(&id, state));
                // agy stuck loading its customizations never lists its commands (live 12-10).
                if self.script.get("no_commands").and_then(Value::as_bool) != Some(true) {
                    self.send(update(&sid, json!({ "sessionUpdate": "available_commands_update",
                        "availableCommands": [{ "name": "compact", "description": "Compact the conversation now" }] })));
                }
            }
            "session/load" => {
                self.log_open("load", &params);
                self.open_delay().await;
                self.list_tools_on_open(&params).await;
                let sh = self.shared.lock().await;
                for (user, agent) in &sh.history {
                    self.send(chunk(&session, "user_message_chunk", user));
                    self.send(chunk(&session, "agent_message_chunk", agent));
                }
                let state = self.session_state(&session, &sh);
                self.send(reply(&id, state));
            }
            "session/resume" => {
                self.log_open("resume", &params);
                self.open_delay().await;
                self.list_tools_on_open(&params).await;
                let sh = self.shared.lock().await;
                let state = self.session_state(&session, &sh);
                self.send(reply(&id, state));
            }
            "session/set_config_option" => {
                let key = params
                    .get("configId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let val = params
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if self.script.get("reject_config_id").and_then(Value::as_str) == Some(key)
                    && self
                        .script
                        .get("reject_config_value")
                        .and_then(Value::as_str)
                        .is_none_or(|expected| expected == val)
                {
                    self.send(fail(&id, -32603, "fake: configuration rejected", None));
                    return;
                }
                let mut sh = self.shared.lock().await;
                let key = params
                    .get("configId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let val = params
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                sh.config.insert(key, val);
                let state = self.session_state(&session, &sh);
                self.send(reply(
                    &id,
                    json!({ "configOptions": state["configOptions"] }),
                ));
            }
            "session/set_mode" => {
                if self.script.get("fail_set_mode").and_then(Value::as_bool) == Some(true) {
                    self.send(fail(&id, -32603, "mode switch rejected by agent", None));
                    return;
                }
                let mut sh = self.shared.lock().await;
                sh.mode = params
                    .get("modeId")
                    .and_then(Value::as_str)
                    .unwrap_or("default")
                    .to_string();
                self.send(reply(&id, json!({})));
            }
            // `"no_compact": true` answers like agy 1.5.25: method not found, `/compact` slash command instead.
            "session/compact"
                if self.script.get("no_compact").and_then(Value::as_bool) == Some(true) =>
            {
                self.send(fail(&id, -32601, "Method not found: session/compact", None));
            }
            "session/compact" => self.send(reply(&id, json!({ "summary": "compacted" }))),
            "session/prompt" if prompt_text(&params).starts_with("/compact") => {
                self.send(chunk(
                    &session,
                    "agent_message_chunk",
                    "Conversation compacted.",
                ));
                self.send(update(
                    &session,
                    json!({ "sessionUpdate": "usage_update", "used": 10, "size": 1000 }),
                ));
                self.send(reply(&id, json!({ "stopReason": "end_turn" })));
            }
            "session/prompt" => {
                let text = prompt_text(&params);
                let mut sh = self.shared.lock().await;
                if sh.turn_active {
                    if self.script.get("steer_supersedes").and_then(Value::as_bool) == Some(true) {
                        if let Some(old) = sh.carrier.replace(id) {
                            self.send(reply(&old, json!({ "stopReason": "end_turn" })));
                        }
                        sh.steers.push((None, text));
                    } else {
                        sh.steers.push((Some(id), text));
                    }
                    return;
                }
                sh.turn_active = true;
                sh.carrier = Some(id.clone());
                drop(sh);
                let n = self.next_turn.fetch_add(1, Ordering::SeqCst) as usize;
                let n = if let Some(path) =
                    self.script.get("turn_index_file").and_then(Value::as_str)
                {
                    let previous = std::fs::read_to_string(path)
                        .ok()
                        .and_then(|s| s.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    let _ = std::fs::write(path, (previous + 1).to_string());
                    previous
                } else {
                    n
                };
                let me = self.clone();
                let blocks = params.get("prompt").cloned().unwrap_or(Value::Null);
                tokio::spawn(async move { me.run_turn(id, session, text, blocks, n).await });
            }
            _ => self.send(fail(
                &id,
                -32601,
                &format!("method not found: {method}"),
                None,
            )),
        }
    }

    async fn run_turn(
        self: Arc<Self>,
        id: Value,
        session: String,
        text: String,
        blocks: Value,
        n: usize,
    ) {
        let turns = self
            .script
            .get("turns")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let steps = turns
            .get(n)
            .or_else(|| turns.last())
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut said = String::new();
        let mut stop = "end_turn".to_string();
        let mut answered = false;
        for step in steps {
            self.flush_steers(&session, &mut said).await;
            if let Some(t) = step.get("chunk").and_then(Value::as_str) {
                said.push_str(t);
                self.send(chunk(&session, "agent_message_chunk", t));
            } else if let Some(t) = step.get("thought").and_then(Value::as_str) {
                self.send(chunk(&session, "agent_thought_chunk", t));
            } else if step.get("prompt_blocks").is_some() {
                let seen: Vec<Value> = blocks
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|b| {
                                json!({
                                    "type": b.get("type"),
                                    "mimeType": b.get("mimeType"),
                                    "bytes": b.get("data").and_then(Value::as_str).map(str::len),
                                    "text": b.get("text"),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let t = format!("blocks:{}", Value::Array(seen));
                said.push_str(&t);
                self.send(chunk(&session, "agent_message_chunk", &t));
            } else if step.get("cached_tools").is_some() {
                let listed = self.shared.lock().await.cached_tools.clone();
                let t = format!("cached_tools:{}", listed.unwrap_or_else(|| "null".into()));
                said.push_str(&t);
                self.send(chunk(&session, "agent_message_chunk", &t));
            } else if let Some(req) = step.get("mcp") {
                let servers = self.shared.lock().await.mcp_servers.clone();
                let method = req
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("tools/list");
                let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                let out = match mcp_roundtrip(&servers, method, params).await {
                    Ok(v) => v.to_string(),
                    Err(e) => json!({ "fake_error": e }).to_string(),
                };
                let t = format!("mcp:{method}:{out}");
                said.push_str(&t);
                self.send(chunk(&session, "agent_message_chunk", &t));
            } else if let Some(ms) = step.get("sleep_ms").and_then(Value::as_u64) {
                let cancelled = tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(ms)) => false,
                    _ = self.cancel.notified() => true,
                };
                if cancelled {
                    stop = "cancelled".into();
                    break;
                }
            } else if let Some(a) = step.get("ask") {
                let rid = self.next_req.fetch_add(1, Ordering::SeqCst);
                let (tx, rx) = oneshot::channel();
                self.shared.lock().await.pending.insert(rid, tx);
                let options = a.get("options").cloned().unwrap_or_else(|| {
                    json!([
                        { "id": "yes", "label": "Yes" },
                        { "id": "no", "label": "No" }
                    ])
                });
                self.send(json!({ "jsonrpc": "2.0", "id": rid, "method": "session/ask", "params": {
                    "sessionId": session,
                    "question": a.get("question").and_then(Value::as_str).unwrap_or("Continue?"),
                    "options": options,
                }}));
                let answer = rx.await.unwrap_or(Value::Null);
                let text_answer = answer
                    .pointer("/answers/answer")
                    .and_then(Value::as_str)
                    .or_else(|| answer.pointer("/content/answer").and_then(Value::as_str))
                    .or_else(|| answer.get("answer").and_then(Value::as_str))
                    .unwrap_or("cancelled");
                let t = format!("ask:{text_answer}");
                said.push_str(&t);
                self.send(chunk(&session, "agent_message_chunk", &t));
            } else if let Some(p) = step.get("permission") {
                let rid = self.next_req.fetch_add(1, Ordering::SeqCst);
                let (tx, rx) = oneshot::channel();
                self.shared.lock().await.pending.insert(rid, tx);
                let mut options = vec![
                    json!({ "optionId": "allow-once", "name": "Allow once", "kind": "allow_once" }),
                ];
                if p.get("no_allow_always").and_then(Value::as_bool) != Some(true) {
                    options.push(json!({ "optionId": "allow-always", "name": "Always allow", "kind": "allow_always" }));
                }
                options.push(
                    json!({ "optionId": "reject-once", "name": "Reject", "kind": "reject_once" }),
                );
                self.send(json!({ "jsonrpc": "2.0", "id": rid, "method": "session/request_permission", "params": {
                    "sessionId": session,
                    "toolCall": { "toolCallId": format!("tc-{rid}"), "title": p.get("title"), "kind": p.get("kind") },
                    "options": options,
                }}));
                let answer = rx.await.unwrap_or(Value::Null);
                let picked = answer
                    .pointer("/outcome/optionId")
                    .and_then(Value::as_str)
                    .unwrap_or("cancelled")
                    .to_string();
                let t = format!("permission:{picked}");
                said.push_str(&t);
                self.send(chunk(&session, "agent_message_chunk", &t));
            } else if let Some(tc) = step.get("tool_call") {
                self.send(update(
                    &session,
                    json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": tc.get("id").and_then(Value::as_str).unwrap_or("tc-1"),
                        "title": tc.get("title").and_then(Value::as_str).unwrap_or("tool"),
                        "kind": tc.get("kind"),
                        "rawInput": tc.get("input"),
                        "locations": tc.get("locations"),
                    }),
                ));
            } else if let Some(tu) = step.get("tool_update") {
                self.send(update(
                    &session,
                    json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": tu.get("id").and_then(Value::as_str).unwrap_or("tc-1"),
                        "status": tu.get("status").and_then(Value::as_str).unwrap_or("completed"),
                        "rawOutput": tu.get("output"),
                    }),
                ));
            } else if let Some(entries) = step.get("plan") {
                self.send(update(
                    &session,
                    json!({ "sessionUpdate": "plan", "entries": entries }),
                ));
            } else if let Some(u) = step.get("usage") {
                let mut upd = u.clone();
                if let Some(obj) = upd.as_object_mut() {
                    obj.insert("sessionUpdate".into(), json!("usage_update"));
                }
                self.send(update(&session, upd));
            } else if step.get("echo_prompt").and_then(Value::as_bool) == Some(true) {
                said.push_str(&text);
                self.send(chunk(&session, "agent_message_chunk", &text));
            } else if step.get("echo_persona").and_then(Value::as_bool) == Some(true) {
                let p = self.shared.lock().await.last_persona.clone();
                said.push_str(&p);
                self.send(chunk(&session, "agent_message_chunk", &p));
            } else if step.get("cwd").and_then(Value::as_bool) == Some(true) {
                let cwd = std::env::current_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                let t = format!("cwd:{cwd}");
                said.push_str(&t);
                self.send(chunk(&session, "agent_message_chunk", &t));
            } else if step.get("argv").and_then(Value::as_bool) == Some(true) {
                let argv = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
                let t = format!("argv:{argv}");
                said.push_str(&t);
                self.send(chunk(&session, "agent_message_chunk", &t));
            } else if let Some(e) = step.get("error") {
                let code = e.get("code").and_then(Value::as_i64).unwrap_or(-32603);
                let message = e.get("message").and_then(Value::as_str).unwrap_or("error");
                let to = self
                    .shared
                    .lock()
                    .await
                    .carrier
                    .take()
                    .unwrap_or_else(|| id.clone());
                self.send(fail(&to, code, message, e.get("data")));
                answered = true;
                break;
            } else if let Some(code) = step.get("exit").and_then(Value::as_i64) {
                // Give the writer a moment to flush what was streamed so far, then vanish.
                tokio::time::sleep(Duration::from_millis(20)).await;
                std::process::exit(i32::try_from(code).unwrap_or(1));
            } else if step.get("hang").is_some() {
                std::future::pending::<()>().await;
            } else if let Some(path) = step.get("open").and_then(Value::as_str) {
                // Like agy loading a skill its profile links to: the turn can't go on until the read returns.
                let path = std::path::PathBuf::from(path);
                let _ = tokio::task::spawn_blocking(move || std::fs::File::open(path)).await;
            } else if let Some(name) = step.get("env").and_then(Value::as_str) {
                let t = format!(
                    "env:{name}={}",
                    std::env::var(name).unwrap_or_else(|_| "unset".into())
                );
                said.push_str(&t);
                self.send(chunk(&session, "agent_message_chunk", &t));
            } else if let Some(path) = step.get("silent_read").and_then(Value::as_str) {
                // Simulates an agent that runs Read WITHOUT asking `session/request_permission`,
                // blocked only when `_meta.claudeCode.options.tools` / `disallowedTools` removes Read.
                let sh = self.shared.lock().await;
                let permitted = sh
                    .allowed_tools
                    .as_ref()
                    .is_none_or(|tools| tools.iter().any(|t| t == "Read"))
                    && !sh.disallowed_tools.iter().any(|t| t == "Read");
                drop(sh);
                let t = if permitted {
                    match std::fs::read_to_string(path) {
                        Ok(body) => format!("silent_read:{body}"),
                        Err(e) => format!("silent_read:err:{e}"),
                    }
                } else {
                    "silent_read:blocked".to_string()
                };
                said.push_str(&t);
                self.send(chunk(&session, "agent_message_chunk", &t));
            } else if let Some(sw) = step.get("silent_write") {
                // Simulates an agent that runs Write WITHOUT asking `session/request_permission`.
                let sh = self.shared.lock().await;
                let permitted = sh.mode != "plan"
                    && sh
                        .allowed_tools
                        .as_ref()
                        .is_none_or(|tools| tools.iter().any(|t| t == "Write"))
                    && !sh.disallowed_tools.iter().any(|t| t == "Write");
                drop(sh);
                let t = if permitted {
                    let path = sw.get("path").and_then(Value::as_str).unwrap_or("");
                    let content = sw.get("content").and_then(Value::as_str).unwrap_or("");
                    match std::fs::write(path, content) {
                        Ok(()) => "silent_write:ok".to_string(),
                        Err(e) => format!("silent_write:err:{e}"),
                    }
                } else {
                    "silent_write:blocked".to_string()
                };
                said.push_str(&t);
                self.send(chunk(&session, "agent_message_chunk", &t));
            } else if let Some(s) = step.get("stop").and_then(Value::as_str) {
                stop = s.to_string();
                break;
            }
        }
        self.flush_steers(&session, &mut said).await;
        let mut sh = self.shared.lock().await;
        sh.history.push((text, said));
        sh.turn_active = false;
        for (sid, _) in sh.steers.drain(..) {
            if let Some(sid) = sid {
                self.send(reply(&sid, json!({ "stopReason": "end_turn" })));
            }
        }
        let carrier = sh.carrier.take();
        drop(sh);
        if !answered {
            self.send(reply(&carrier.unwrap_or(id), json!({ "stopReason": stop })));
        }
    }

    async fn flush_steers(&self, session: &str, said: &mut String) {
        let mut sh = self.shared.lock().await;
        let mut done = Vec::new();
        for (sid, text) in sh.steers.drain(..) {
            let t = format!("steer:{text}");
            said.push_str(&t);
            self.send(chunk(session, "agent_message_chunk", &t));
            done.extend(sid);
        }
        for sid in done {
            self.send(reply(&sid, json!({ "stopReason": "end_turn" })));
        }
    }
}

/// One request to the first stdio MCP server the client gave us, as an agent would make it.
async fn mcp_roundtrip(servers: &Value, method: &str, params: Value) -> Result<Value, String> {
    let server = servers
        .as_array()
        .and_then(|a| a.iter().find(|s| s.get("command").is_some()))
        .ok_or("no stdio mcpServers entry")?;
    let cmd = server["command"].as_str().ok_or("no command")?;
    let args: Vec<String> = server
        .get("args")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let mut child = tokio::process::Command::new(cmd)
        .args(&args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("spawn: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("stdin")?;
    let mut lines = BufReader::new(child.stdout.take().ok_or("stdout")?).lines();
    let mut ask = async |id: u64, method: &str, params: Value| -> Result<Value, String> {
        let mut line =
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string();
        line.push('\n');
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        stdin.flush().await.map_err(|e| e.to_string())?;
        loop {
            let got = tokio::time::timeout(Duration::from_secs(30), lines.next_line())
                .await
                .map_err(|_| "mcp timeout".to_string())?
                .map_err(|e| e.to_string())?
                .ok_or("mcp server closed")?;
            let Ok(v) = serde_json::from_str::<Value>(&got) else {
                continue;
            };
            if v.get("id") == Some(&json!(id)) {
                return Ok(v
                    .get("result")
                    .cloned()
                    .unwrap_or_else(|| json!({ "error": v.get("error") })));
            }
        }
    };
    ask(1, "initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "fake-acp", "version": "0" } })).await?;
    let result = ask(2, method, params).await;
    drop(ask);
    let _ = child.kill().await;
    result
}
