//! One agent process + one ACP session: the lane the node keeps warm (12 §1, §2.2).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    CancelNotification, ClientCapabilities, ContentBlock, FileSystemCapabilities, Implementation,
    InitializeRequest, LoadSessionRequest, McpServer, NewSessionRequest, PromptRequest,
    ResumeSessionRequest, SetSessionConfigOptionRequest, SetSessionModeRequest, TextContent,
};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinSet;
use ut_protocol::api::types::AgentCapabilities;
use ut_protocol::node::{AgentEvent, SessionMode, StopReason, WaitOption};

use super::patch::{AgentPatch, SessionCaps, ToolPolicy, WidestMode};
use super::translate::TurnTranslator;
use super::{AcpConn, AcpError, ConnHandle, ErrorClass, Inbound, Responder};
use crate::redact::Redactor;

const INIT_TIMEOUT: Duration = Duration::from_secs(30);
const SESSION_TIMEOUT: Duration = Duration::from_secs(60);
const CONFIG_TIMEOUT: Duration = Duration::from_secs(15);
/// Idle silence ceiling for one `session/prompt` (reset on every inbound ACP update or steer).
/// A generous hard wall-clock cap (`PROMPT_HARD_CAP_MULTIPLIER * timeout`) still bounds runaway loops.
pub const PROMPT_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const PROMPT_HARD_CAP_MULTIPLIER: u32 = 16;
const COMPACT_TIMEOUT: Duration = Duration::from_secs(180);
/// Notifications that raced the prompt's response are still drained this long after it.
const DRAIN_QUIET: Duration = Duration::from_millis(60);

/// What to do with an agent's residual `session/request_permission` (12 §3.1, D21).
///
/// Under D21, widest-mode sessions use `AutoAllowAlways` (selects `allow_always`, falling back to
/// `allow_once`, and writes a single structured audit log line instead of opening a card).
/// When the node's lease expires (`seat-state-machine.md` §5), the policy flips to `Reject`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PermissionPolicy {
    /// D21 default: auto-select `allow_always` (fallback `allow_once`) + audit log line, no card.
    AutoAllowAlways = 0,
    /// `review` / `patrol` read-only sessions: allow read/search/fetch/think, reject mutations.
    ReadOnly = 1,
    /// Allow only this single call (`allow_once`); used by P2 probes and explicit tests.
    AllowOnce = 2,
    /// Reject with `reject_once` (used when fenced / lease expired, or one-shot light calls).
    Reject = 3,
    /// Cancel the permission prompt without choosing an option.
    Cancel = 4,
}

impl PermissionPolicy {
    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::AutoAllowAlways,
            1 => Self::ReadOnly,
            2 => Self::AllowOnce,
            3 => Self::Reject,
            _ => Self::Cancel,
        }
    }
}

/// Atomically updatable permission policy shared between a running turn and the seat lease fence.
#[derive(Debug, Clone)]
pub struct SharedPermissionPolicy {
    inner: Arc<AtomicU8>,
}

impl SharedPermissionPolicy {
    pub fn new(initial: PermissionPolicy) -> Self {
        Self {
            inner: Arc::new(AtomicU8::new(initial as u8)),
        }
    }

    pub fn get(&self) -> PermissionPolicy {
        PermissionPolicy::from_u8(self.inner.load(Ordering::SeqCst))
    }

    pub fn set(&self, policy: PermissionPolicy) {
        self.inner.store(policy as u8, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone)]
pub struct PermissionRecord {
    pub at: Duration,
    pub title: String,
    pub kind: String,
    pub options: Vec<(String, String)>,
    pub answered: String,
    /// `true` when answered via D21 auto-allow (`AutoAllowAlways`).
    pub auto_allowed: bool,
    /// Single-line structured audit record also emitted via `tracing::info!(target: "ut_node::audit", ...)`.
    pub audit_line: String,
}

/// Session setup shared by new / load / resume.
#[derive(Debug, Clone, Default)]
pub struct SessionSpec {
    pub cwd: PathBuf,
    pub mcp_servers: Vec<McpServer>,
    pub persona: Option<String>,
}

#[derive(Debug, Default)]
pub struct TurnOutcome {
    pub stop_reason: Option<String>,
    pub error: Option<AcpError>,
    pub text: String,
    /// `(since prompt sent, chunk)` for every `agent_message_chunk`.
    pub chunks: Vec<(Duration, String)>,
    /// First update of any kind that shows the agent is producing (text or thought).
    pub first_activity: Option<Duration>,
    pub first_text: Option<Duration>,
    pub elapsed: Duration,
    pub updates: Vec<(Duration, Value)>,
    pub permissions: Vec<PermissionRecord>,
    pub usage: Option<Value>,
    pub steers: Vec<SteerRecord>,
}

/// One mid-turn `session/prompt`.
#[derive(Debug, Clone)]
pub struct SteerRecord {
    pub text: String,
    /// Since the turn's prompt was sent.
    pub sent: Duration,
    pub answered: Option<Duration>,
    pub stop_reason: Option<String>,
}

type SteerReply = oneshot::Sender<Result<Value, AcpError>>;

struct SteerRequest {
    text: String,
    /// Signaled immediately once the steer `session/prompt` is dispatched into the running turn.
    dispatched: Option<oneshot::Sender<Result<(), AcpError>>>,
    /// Signaled when the steer's `session/prompt` RPC resolves (on agy: at end of the whole turn).
    reply: Option<SteerReply>,
}

impl TurnOutcome {
    /// §4.1 class of how this turn failed, if it failed.
    pub fn error_class(&self) -> Option<&ErrorClass> {
        self.error.as_ref().map(|e| &e.class)
    }

    /// When `needle` first showed up in the streamed text.
    pub fn text_seen_at(&self, needle: &str) -> Option<Duration> {
        let mut acc = String::new();
        for (at, c) in &self.chunks {
            acc.push_str(c);
            if acc.contains(needle) {
                return Some(*at);
            }
        }
        None
    }

    pub fn tool_calls(&self) -> Vec<&Value> {
        self.updates
            .iter()
            .filter(|(_, u)| u.get("sessionUpdate").and_then(Value::as_str) == Some("tool_call"))
            .map(|(_, u)| u)
            .collect()
    }
}

/// A connected agent with at most one active session.
#[derive(Debug, Clone)]
pub struct PendingWait {
    pub request_id: String,
    pub session_id: String,
    pub method: String,
    pub question: String,
    pub options: Vec<(String, String)>,
    /// Form fields from an ACP `requestedSchema`; the first field receives the single UT answer.
    pub response_keys: Vec<String>,
}

struct WaitEntry {
    meta: PendingWait,
    responder: Option<Box<Responder>>,
}

#[derive(Default)]
pub struct WaitRegistry {
    entries: HashMap<String, WaitEntry>,
    changed: Arc<Notify>,
}

impl WaitRegistry {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            changed: Arc::new(Notify::new()),
        }
    }

    fn register(&mut self, meta: PendingWait, responder: Box<Responder>) -> bool {
        let id = meta.request_id.clone();
        if self.entries.contains_key(&id) {
            return false;
        }
        self.entries.insert(
            id,
            WaitEntry {
                meta,
                responder: Some(responder),
            },
        );
        self.changed.notify_waiters();
        true
    }

    fn take(&mut self, request_id: &str) -> Option<WaitEntry> {
        let entry = self.entries.remove(request_id);
        if entry.is_some() {
            self.changed.notify_waiters();
        }
        entry
    }

    fn cancel_all(&mut self, error: agent_client_protocol::Error) {
        let had_entries = !self.entries.is_empty();
        for (_, entry) in self.entries.drain() {
            if let Some(responder) = entry.responder {
                let _ = responder.respond_with_error(error.clone());
            }
        }
        if had_entries {
            self.changed.notify_waiters();
        }
    }

    pub fn pending(&self) -> Vec<PendingWait> {
        self.entries
            .values()
            .map(|entry| entry.meta.clone())
            .collect()
    }

    pub fn is_pending(&self) -> bool {
        !self.entries.is_empty()
    }
}

/// Shared answer registry. It is intentionally independent from the async lane mutex: a prompt
/// owns `Lane` while waiting for the agent, but the hub must still answer it inline.
#[derive(Clone)]
pub struct WaitHandle {
    inner: Arc<StdMutex<WaitRegistry>>,
}

impl WaitHandle {
    pub fn pending(&self) -> Vec<PendingWait> {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending()
    }

    pub fn is_pending(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_pending()
    }

    pub fn answer(
        &self,
        request_id: &str,
        answer: &ut_protocol::node::WaitAnswer,
    ) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(mut entry) = guard.take(request_id) else {
            return Err(format!("unknown or already answered request: {request_id}"));
        };
        let responder = entry
            .responder
            .take()
            .ok_or_else(|| format!("request already answered: {request_id}"))?;
        let response = response_for_wait(&entry.meta, answer);
        if let Err(e) = responder.respond(response) {
            // The SDK responder is one-shot and cannot be retried after it was consumed. Keep the
            // registry honest by returning a delivery failure, while the ACP drop guard has already
            // emitted the transport error to the agent when possible.
            return Err(format!("send ACP answer: {e}"));
        }
        Ok(())
    }

    pub fn reject(
        &self,
        request_id: &str,
        error: agent_client_protocol::Error,
    ) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(mut entry) = guard.take(request_id) else {
            return Err(format!("unknown or already answered request: {request_id}"));
        };
        let responder = entry
            .responder
            .take()
            .ok_or_else(|| format!("request already answered: {request_id}"))?;
        responder
            .respond_with_error(error)
            .map_err(|e| format!("send ACP error: {e}"))
    }

    fn register(&self, meta: PendingWait, responder: Box<Responder>) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .register(meta, responder)
    }

    fn register_request(&self, meta: PendingWait, responder: Box<Responder>) -> bool {
        self.register(meta, responder)
    }

    fn changed(&self) -> Arc<Notify> {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .changed
            .clone()
    }
}

pub struct Lane {
    conn: AcpConn,
    inbound: mpsc::UnboundedReceiver<Inbound>,
    pub patch: AgentPatch,
    pub init: Value,
    pub caps: SessionCaps,
    pub session_id: String,
    /// Raw `session/new` / `load` / `resume` result (modes, configOptions, models, `_meta`).
    pub session_info: Value,
    /// Updates that arrived outside a turn (history replay on load, available commands, titles).
    pub idle_updates: Vec<Value>,
    pub closed: Option<String>,
    /// Latest `usage_update.used` (context tokens), when the agent reports it.
    pub context_used: Option<u64>,
    /// Latest `usage_update.size` (context window limit), when the agent reports it.
    pub context_size: Option<u64>,
    /// Slash commands from the latest `available_commands_update`.
    pub commands: Vec<String>,
    /// Thinking strength last applied ([`Lane::apply_thinking`]); a respawned or rolled-over lane
    /// re-applies it so a mid-turn reconnect keeps the owner's choice.
    pub thinking: Option<String>,
    /// Base model id last requested via [`Lane::apply_model`], used to resolve suffixed model
    /// variants (`gemini-4-neon` + `xhigh` → `gemini-4-neon-xhigh`) when thinking changes.
    pub requested_model: Option<String>,
    /// Active turn steer channel: `Some(tx)` only while a turn is running. Checking and enqueueing
    /// under this mutex guarantees a steer racing turn-end never lingers into the next turn.
    active_steer_tx: Arc<StdMutex<Option<mpsc::UnboundedSender<SteerRequest>>>>,
    waits: Arc<StdMutex<WaitRegistry>>,
}

/// Cloneable steer/cancel side of a lane, usable while `Lane::prompt` holds the lane.
#[derive(Clone)]
pub struct LaneHandle {
    conn: ConnHandle,
    session_id: String,
    steers_mid_turn: bool,
    active_steer_tx: Arc<StdMutex<Option<mpsc::UnboundedSender<SteerRequest>>>>,
    waits: Arc<StdMutex<WaitRegistry>>,
}

impl LaneHandle {
    /// The session this handle currently drives (updated on every swap).
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Whether this agent supports mid-turn `session/prompt` steering.
    pub fn steers_mid_turn(&self) -> bool {
        self.steers_mid_turn
    }

    pub fn waits(&self) -> WaitHandle {
        WaitHandle {
            inner: self.waits.clone(),
        }
    }

    pub fn clear_waits(&self) {
        self.waits
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .cancel_all(agent_client_protocol::Error::request_cancelled());
    }

    pub fn answer_wait(
        &self,
        request_id: &str,
        answer: &ut_protocol::node::WaitAnswer,
    ) -> Result<(), String> {
        self.waits().answer(request_id, answer)
    }

    pub fn pending_waits(&self) -> Vec<PendingWait> {
        self.waits().pending()
    }

    fn enqueue_steer(&self, req: SteerRequest) -> Result<(), AcpError> {
        let guard = self
            .active_steer_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let Some(tx) = guard.as_ref() else {
            return Err(AcpError::new(
                None,
                "turn ended before the steer was sent",
                None,
            ));
        };
        tx.send(req)
            .map_err(|_| AcpError::new(None, "turn ended before the steer was sent", None))
    }

    /// Steer the running turn and wait for the steer `session/prompt` response.
    /// Note: on `agy`, the steer request carries the remainder of the turn and only resolves at turn
    /// end; event-loop callers that must not block should use [`Self::send_steer`] instead.
    pub async fn steer(&self, text: &str) -> Result<Value, AcpError> {
        let (tx, rx) = oneshot::channel();
        self.enqueue_steer(SteerRequest {
            text: text.to_string(),
            dispatched: None,
            reply: Some(tx),
        })?;
        rx.await.unwrap_or_else(|_| {
            Err(AcpError::new(
                None,
                "turn ended before the steer was sent",
                None,
            ))
        })
    }

    /// Dispatch a mid-turn steer and confirm as soon as it is accepted into the active turn,
    /// without waiting for the steer `session/prompt` response (which on agy waits for turn end).
    pub async fn send_steer(&self, text: &str) -> Result<(), AcpError> {
        let (tx, rx) = oneshot::channel();
        self.enqueue_steer(SteerRequest {
            text: text.to_string(),
            dispatched: Some(tx),
            reply: None,
        })?;
        rx.await.unwrap_or_else(|_| {
            Err(AcpError::new(
                None,
                "turn ended before the steer was sent",
                None,
            ))
        })
    }

    pub fn cancel(&self) -> Result<(), AcpError> {
        self.clear_waits();
        let n = CancelNotification::new(self.session_id.clone());
        let v = serde_json::to_value(n).map_err(|e| AcpError::new(None, e.to_string(), None))?;
        self.conn.notify("session/cancel", v)
    }
}

fn text_block(text: &str) -> ContentBlock {
    ContentBlock::Text(TextContent::new(text))
}

impl Lane {
    /// Start the agent and run `initialize`.
    pub async fn connect(patch: AgentPatch, cwd: &Path) -> Result<Self, AcpError> {
        let mut conn = AcpConn::spawn(&patch.command(cwd)).await?;
        let inbound = conn
            .take_inbound()
            .ok_or_else(|| AcpError::transport("inbound already taken"))?;
        // We declare no fs/terminal: the agent uses its own native tools (12 §1).
        let req = InitializeRequest::new(ProtocolVersion::V1)
            .client_capabilities(
                ClientCapabilities::new()
                    .fs(FileSystemCapabilities::new()
                        .read_text_file(false)
                        .write_text_file(false))
                    .terminal(false),
            )
            .client_info(Implementation::new("ut-node", env!("CARGO_PKG_VERSION")));
        let init = match conn.request_typed("initialize", &req, INIT_TIMEOUT).await {
            Ok(v) => v,
            Err(mut e) => {
                e.message = format!("{} | stderr: {}", e.message, conn.stderr_tail());
                return Err(e);
            }
        };
        let caps = SessionCaps::from_initialize(&init);
        Ok(Self {
            conn,
            inbound,
            patch,
            init,
            caps,
            session_id: String::new(),
            session_info: Value::Null,
            idle_updates: vec![],
            closed: None,
            context_used: None,
            context_size: None,
            commands: vec![],
            thinking: None,
            requested_model: None,
            active_steer_tx: Arc::new(StdMutex::new(None)),
            waits: Arc::new(StdMutex::new(WaitRegistry::new())),
        })
    }

    pub fn handle(&self) -> LaneHandle {
        LaneHandle {
            conn: self.conn.handle(),
            session_id: self.session_id.clone(),
            steers_mid_turn: self.patch.steers_mid_turn(&self.init),
            active_steer_tx: self.active_steer_tx.clone(),
            waits: self.waits.clone(),
        }
    }

    pub fn pid(&self) -> Option<u32> {
        self.conn.pid()
    }

    pub fn stderr_tail(&self) -> String {
        self.conn.stderr_tail()
    }

    pub async fn new_session(&mut self, spec: &SessionSpec) -> Result<&Value, AcpError> {
        let mut req =
            NewSessionRequest::new(spec.cwd.clone()).mcp_servers(spec.mcp_servers.clone());
        let (sp, meta) = self.patch.merge_session_meta(spec.persona.as_deref());
        req = req.system_prompt(sp).meta(meta);
        let v = self
            .conn
            .request_typed("session/new", &req, SESSION_TIMEOUT)
            .await?;
        let id = v.get("sessionId").and_then(Value::as_str).ok_or_else(|| {
            AcpError::new(None, "session/new returned no sessionId", Some(v.clone()))
        })?;
        self.session_id = id.to_string();
        self.session_info = v;
        self.drain_idle().await;
        Ok(&self.session_info)
    }

    /// `session/load`: the agent replays history as `session/update`s (collected in `idle_updates`).
    pub async fn load_session(&mut self, id: &str, spec: &SessionSpec) -> Result<&Value, AcpError> {
        let mut req = LoadSessionRequest::new(id.to_string(), spec.cwd.clone())
            .mcp_servers(spec.mcp_servers.clone());
        if let Some(meta) = self.patch.session_meta() {
            req = req.meta(Some(meta));
        }
        self.idle_updates.clear();
        let v = self
            .conn
            .request_typed("session/load", &req, SESSION_TIMEOUT)
            .await?;
        self.session_id = id.to_string();
        self.session_info = v;
        self.drain_idle().await;
        Ok(&self.session_info)
    }

    /// `session/resume`: reattach without replay. Persona goes in again: a resumed session must not lose it (§4.3).
    pub async fn resume_session(
        &mut self,
        id: &str,
        spec: &SessionSpec,
    ) -> Result<&Value, AcpError> {
        let mut req = ResumeSessionRequest::new(id.to_string(), spec.cwd.clone())
            .mcp_servers(spec.mcp_servers.clone());
        let (sp, meta) = self.patch.merge_session_meta(spec.persona.as_deref());
        req = req.system_prompt(sp).meta(meta);
        self.idle_updates.clear();
        let v = self
            .conn
            .request_typed("session/resume", &req, SESSION_TIMEOUT)
            .await?;
        self.session_id = id.to_string();
        self.session_info = v;
        self.drain_idle().await;
        Ok(&self.session_info)
    }

    pub async fn set_config_option(
        &mut self,
        config_id: &str,
        value: &str,
    ) -> Result<Value, AcpError> {
        let req = SetSessionConfigOptionRequest::new(
            self.session_id.clone(),
            config_id.to_string(),
            agent_client_protocol::v1::schema::SessionConfigOptionValue::value_id(
                value.to_string(),
            ),
        );
        let result: Value = self
            .conn
            .request_typed("session/set_config_option", &req, CONFIG_TIMEOUT)
            .await?;
        // ACP returns the authoritative option values in this response. Keep them with the session
        // so a later report reflects what the agent accepted, including a provider default model.
        if let Some(options) = result.get("configOptions") {
            self.session_info["configOptions"] = options.clone();
        }
        if config_id == "model"
            && let Some(model) = self
                .session_info
                .pointer("/models/currentModelId")
                .and_then(Value::as_str)
        {
            self.requested_model = Some(model.to_owned());
        }
        Ok(result)
    }

    pub fn effective_model(&self) -> Option<String> {
        self.session_info
            .get("configOptions")
            .and_then(Value::as_array)
            .and_then(|options| {
                options.iter().find(|o| {
                    o.get("id").and_then(Value::as_str) == Some("model")
                        || o.get("category").and_then(Value::as_str) == Some("model")
                })
            })
            .and_then(|o| o.get("currentValue").and_then(Value::as_str))
            .or_else(|| {
                self.session_info
                    .pointer("/models/currentModelId")
                    .and_then(Value::as_str)
            })
            .map(str::to_owned)
    }

    pub async fn set_mode(&mut self, mode: &str) -> Result<Value, AcpError> {
        let req = SetSessionModeRequest::new(self.session_id.clone(), mode.to_string());
        self.conn
            .request_typed("session/set_mode", &req, CONFIG_TIMEOUT)
            .await
    }

    /// Put the session in the agent's widest mode (patch decides how). Returns what was applied.
    pub async fn apply_widest_mode(&mut self) -> Result<WidestMode, AcpError> {
        let widest = self.patch.widest_mode();
        self.apply_mode_spec(&widest).await?;
        Ok(widest)
    }

    /// Apply a protocol [`SessionMode`] (`Widest` or `ReadOnly`) using this agent's patch.
    ///
    /// For `SessionMode::ReadOnly`, the patch must have been prepared via `AgentPatch::for_read_only()`:
    /// - `ToolPolicy::ReadOnly` (`claude-agent-acp`): enforces a concrete read-only mode (`plan`) and
    ///   fails loudly on mode-switch error.
    /// - `ToolPolicy::ReadOnlyAudit` (`agy` / `pi` / `generic`, D23): runs in normal widest mode with
    ///   before/after workspace diff auditing.
    pub async fn apply_session_mode(&mut self, mode: SessionMode) -> Result<WidestMode, AcpError> {
        let spec = match mode {
            SessionMode::Widest => self.patch.widest_mode(),
            SessionMode::ReadOnly => match self.patch.tool_policy {
                ToolPolicy::ReadOnly => {
                    let ro = self.patch.read_only_mode();
                    if ro == WidestMode::None {
                        return Err(AcpError::new(
                            None,
                            format!(
                                "agent {} does not support an enforced read-only mode",
                                self.patch.kind.canonical_id()
                            ),
                            None,
                        ));
                    }
                    ro
                }
                ToolPolicy::ReadOnlyAudit => self.patch.read_only_mode(),
                _ => {
                    return Err(AcpError::new(
                        None,
                        format!(
                            "agent {} lane was not initialized with AgentPatch::for_read_only()",
                            self.patch.kind.canonical_id()
                        ),
                        None,
                    ));
                }
            },
        };
        self.apply_mode_spec(&spec).await?;
        Ok(spec)
    }

    pub async fn apply_mode_spec(&mut self, spec: &WidestMode) -> Result<(), AcpError> {
        match spec {
            WidestMode::ConfigOption { config_id, value } => {
                self.set_config_option(config_id, value).await?;
            }
            WidestMode::Mode(m) => {
                self.set_mode(m).await?;
            }
            WidestMode::None => {}
        }
        Ok(())
    }

    /// Apply an explicit model override via `session/set_config_option("model", ...)` if provided.
    pub async fn apply_model(&mut self, model: Option<&str>) -> Result<(), AcpError> {
        let trimmed = model.map(str::trim).filter(|s| !s.is_empty());
        if let Some(m) = trimmed {
            let resolved = super::models::resolve_model_for_session(
                &self.session_info,
                m,
                self.thinking.as_deref(),
            );
            self.set_config_option("model", &resolved).await?;
            self.requested_model = Some(m.to_owned());
        } else {
            self.requested_model = None;
        }
        Ok(())
    }

    /// Apply a thinking-strength override (`AgentSpec.thinking`) via `session/set_config_option`.
    ///
    /// For agents whose `availableModels` encode thinking strength in the model id (e.g. `agy`'s
    /// `gemini-4-neon-xhigh`), also updates the resolved model id so the turn actually runs at the
    /// chosen level. A rejected change returns an error so callers cannot report the request as effective.
    pub async fn apply_thinking(&mut self, thinking: Option<&str>) -> Result<(), AcpError> {
        let Some(level) = thinking
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"))
        else {
            if let Some(base) = self.requested_model.clone() {
                let resolved =
                    super::models::resolve_model_for_session(&self.session_info, &base, None);
                self.set_config_option("model", &resolved).await?;
            }
            self.thinking = None;
            return Ok(());
        };
        let agent = self.patch.kind.canonical_id();
        let previous_thinking = self.thinking.clone();
        let previous_model = self.requested_model.clone();
        let resolved_model = previous_model.as_deref().map(|base| {
            super::models::resolve_model_for_session(&self.session_info, base, Some(level))
        });
        let model_changed = resolved_model
            .as_deref()
            .zip(previous_model.as_deref())
            .is_some_and(|(resolved, previous)| resolved != previous);
        if let Some(resolved) = resolved_model.as_deref()
            && model_changed
        {
            self.set_config_option("model", resolved).await?;
        }
        let apply_result = match super::models::thinking_config_id(&self.session_info, agent) {
            Some(config_id) => self.set_config_option(&config_id, level).await,
            None => Err(AcpError::new(
                None,
                format!("agent {agent} has no thinking-strength option for {level}"),
                None,
            )),
        };
        if let Err(err) = apply_result {
            if model_changed
                && let Some(previous) = previous_model.as_deref()
                && let Err(rollback_err) = self.set_config_option("model", previous).await
            {
                let message = format!("{err}; ACP model rollback failed: {rollback_err}");
                tracing::error!(error = %rollback_err, "ACP model rollback failed after thinking switch");
                self.thinking = previous_thinking;
                return Err(AcpError::new(err.code, message, None));
            }
            self.thinking = previous_thinking;
            return Err(err);
        }
        self.thinking = Some(level.to_string());
        Ok(())
    }

    /// Model + thinking options this session advertises (for `AgentProbe.models`).
    pub fn model_options(&self) -> Vec<ut_protocol::api::types::AgentModelOption> {
        super::models::parse_model_options(&self.session_info)
    }

    /// Capabilities reported by this connected agent for `/node/v1` `AgentProbe`.
    pub fn capabilities(&self, headless: bool) -> AgentCapabilities {
        self.patch.to_capabilities(&self.init, headless)
    }

    /// Compact the context between turns. Tries the raw `session/compact` first (the frozen TS runner's call);
    /// agy 1.5.25 answers it with -32601, so when the agent lists a `compact` slash command we send `/compact` as
    /// a prompt instead (§8 fallback). Result: `{ via, stopReason?, usedBefore, usedAfter }`.
    pub async fn compact(&mut self, instructions: Option<&str>) -> Result<Value, AcpError> {
        let mut params = json!({ "sessionId": self.session_id });
        if let Some(i) = instructions {
            params["instructions"] = json!(i);
        }
        let before = self.context_used;
        match self
            .conn
            .request("session/compact", params, COMPACT_TIMEOUT)
            .await
        {
            Ok(v) => {
                self.drain_idle().await;
                Ok(
                    json!({ "via": "session/compact", "result": v, "usedBefore": before, "usedAfter": self.context_used }),
                )
            }
            Err(e) if e.code == Some(-32601) && self.has_command("compact") => {
                let text = match instructions {
                    Some(i) => format!("/compact {i}"),
                    None => "/compact".to_string(),
                };
                let out = self
                    .prompt_blocks(
                        vec![text_block(&text)],
                        PermissionPolicy::Cancel,
                        COMPACT_TIMEOUT,
                    )
                    .await;
                if let Some(e) = out.error {
                    return Err(e);
                }
                Ok(
                    json!({ "via": "/compact", "stopReason": out.stop_reason, "usedBefore": before, "usedAfter": self.context_used }),
                )
            }
            Err(e) => Err(e),
        }
    }

    /// Whether the agent advertised a slash command (`available_commands_update`).
    pub fn has_command(&self, name: &str) -> bool {
        self.commands.iter().any(|c| c == name)
    }

    /// Session state carried by updates whether or not a turn is running.
    fn track(&mut self, u: &Value) {
        match u.get("sessionUpdate").and_then(Value::as_str) {
            Some("usage_update") => {
                self.context_used = u.get("used").and_then(Value::as_u64).or(self.context_used);
                self.context_size = u.get("size").and_then(Value::as_u64).or(self.context_size);
            }
            Some("available_commands_update") => {
                if let Some(a) = u.get("availableCommands").and_then(Value::as_array) {
                    self.commands = a
                        .iter()
                        .filter_map(|c| c.get("name").and_then(Value::as_str).map(str::to_string))
                        .collect();
                }
            }
            _ => {}
        }
    }

    pub async fn prompt(&mut self, text: &str, policy: PermissionPolicy) -> TurnOutcome {
        self.prompt_blocks(vec![text_block(text)], policy, PROMPT_TIMEOUT)
            .await
    }

    pub async fn prompt_blocks(
        &mut self,
        blocks: Vec<ContentBlock>,
        policy: PermissionPolicy,
        timeout: Duration,
    ) -> TurnOutcome {
        let shared_policy = SharedPermissionPolicy::new(policy);
        let redactor = Redactor::new();
        self.prompt_streamed(blocks, &shared_policy, timeout, None, &redactor)
            .await
    }

    /// Run one prompt turn while streaming translated, redacted [`AgentEvent`]s in real time.
    ///
    /// Uses a [`SharedPermissionPolicy`] so an external seat lease fence can flip residual
    /// permission handling to `Reject` mid-turn (`seat-state-machine.md` §5).
    pub async fn prompt_streamed(
        &mut self,
        blocks: Vec<ContentBlock>,
        policy: &SharedPermissionPolicy,
        timeout: Duration,
        event_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
        redactor: &Redactor,
    ) -> TurnOutcome {
        self.prompt_streamed_controlled(blocks, policy, timeout, event_tx, redactor, None)
            .await
    }

    /// Prompt with an external cancellation/fence boundary. The boundary kills the ACP process
    /// group and waits for its leader, rather than merely cancelling the Rust request future.
    pub async fn prompt_streamed_controlled(
        &mut self,
        blocks: Vec<ContentBlock>,
        policy: &SharedPermissionPolicy,
        timeout: Duration,
        event_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
        redactor: &Redactor,
        control: Option<&crate::supervisor::TurnControl>,
    ) -> TurnOutcome {
        let req = PromptRequest::new(self.session_id.clone(), blocks);
        let started = Instant::now();
        let mut out = TurnOutcome::default();
        let mut translator = TurnTranslator::new();
        let handle = self.conn.handle();
        let main_handle = handle.clone();
        let fut = async move {
            main_handle
                .request_typed_unbounded("session/prompt", &req)
                .await
        };
        tokio::pin!(fut);
        // Idle deadline resets whenever ACP sends an update or a steer arrives/completes, so long
        // active turns (builds, multi-step tools) are never killed while making progress.
        let idle_deadline = tokio::time::sleep(timeout);
        tokio::pin!(idle_deadline);
        let hard_cap = timeout.saturating_mul(PROMPT_HARD_CAP_MULTIPLIER);
        let hard_deadline = tokio::time::sleep(hard_cap);
        tokio::pin!(hard_deadline);
        let waits = WaitHandle {
            inner: self.waits.clone(),
        };
        let waits_notify = waits.changed();
        let mut waits_changed = Box::pin(waits_notify.notified());
        let stop_fut = async {
            if let Some(c) = control {
                c.wait_for_stop().await
            } else {
                std::future::pending::<StopReason>().await
            }
        };
        tokio::pin!(stop_fut);
        let mut interrupted = None;
        // Per-turn steer channel installed under the mutex so steers racing turn-end never leak
        // into a subsequent turn.
        let (steer_tx, mut steer_rx) = mpsc::unbounded_channel::<SteerRequest>();
        *self
            .active_steer_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(steer_tx);
        // Every prompt request of this turn (the original and any steers) must resolve before the turn is over.
        let mut steers: JoinSet<(usize, Result<Value, AcpError>, Option<SteerReply>)> =
            JoinSet::new();
        let mut main: Option<Result<Value, AcpError>> = None;
        let mut last: Option<Value> = None;
        loop {
            if main.is_some() && steers.is_empty() && !waits.is_pending() {
                break;
            }
            tokio::select! {
                reason = &mut stop_fut, if control.is_some() => {
                    interrupted = Some(reason);
                    self.conn.abort().await;
                    main = Some(Err(AcpError::new(None, "ACP prompt interrupted", None)));
                    steers.abort_all();
                    break;
                }
                () = &mut idle_deadline, if !waits.is_pending() => {
                    let _ = self.handle().cancel();
                    if main.is_none() {
                        main = Some(Err(AcpError::timeout("session/prompt", timeout)));
                    }
                    steers.abort_all();
                    break;
                }
                () = &mut waits_changed => {
                    if !waits.is_pending() {
                        idle_deadline.as_mut().reset(tokio::time::Instant::now() + timeout);
                        hard_deadline.as_mut().reset(tokio::time::Instant::now() + hard_cap);
                    }
                    waits_changed.as_mut().set(waits_notify.notified());
                }
                () = &mut hard_deadline, if !waits.is_pending() => {
                    let _ = self.handle().cancel();
                    if main.is_none() {
                        main = Some(Err(AcpError::timeout("session/prompt", hard_cap)));
                    }
                    steers.abort_all();
                    break;
                }
                r = &mut fut, if main.is_none() => {
                    idle_deadline.as_mut().reset(tokio::time::Instant::now() + timeout);
                    if let Err(ref e) = r
                        && e.is_timeout
                    {
                        let _ = self.handle().cancel();
                    }
                    if let Ok(v) = &r {
                        last = Some(v.clone());
                    }
                    main = Some(r);
                }
                Some(sreq) = steer_rx.recv() => {
                    idle_deadline.as_mut().reset(tokio::time::Instant::now() + timeout);
                    let idx = out.steers.len();
                    out.steers.push(SteerRecord { text: sreq.text.clone(), sent: started.elapsed(), answered: None, stop_reason: None });
                    let h = handle.clone();
                    let sid = self.session_id.clone();
                    let text = sreq.text;
                    let dispatched = sreq.dispatched;
                    let reply = sreq.reply;
                    steers.spawn(async move {
                        let req = PromptRequest::new(sid, vec![text_block(&text)]);
                        let fut = h.request_typed_unbounded("session/prompt", &req);
                        tokio::pin!(fut);
                        let res = if let Some(ack) = dispatched {
                            // Agents that reject concurrent `session/prompt` reply with a JSON-RPC
                            // error immediately, whereas `agy` keeps an accepted steer open until
                            // turn end. Confirm acceptance only after a brief rejection window.
                            tokio::select! {
                                r = &mut fut => {
                                    let outcome = match &r {
                                        Ok(_) => Ok(()),
                                        Err(e) => Err(AcpError::new(
                                            e.code,
                                            e.message.clone(),
                                            e.data.as_deref().cloned(),
                                        )),
                                    };
                                    let _ = ack.send(outcome);
                                    r
                                }
                                _ = tokio::time::sleep(Duration::from_millis(80)) => {
                                    let _ = ack.send(Ok(()));
                                    fut.await
                                }
                            }
                        } else {
                            fut.await
                        };
                        (idx, res, reply)
                    });
                }
                Some(done) = steers.join_next(), if !steers.is_empty() => {
                    idle_deadline.as_mut().reset(tokio::time::Instant::now() + timeout);
                    if let Ok((idx, r, reply)) = done {
                        if let Err(ref e) = r
                            && e.is_timeout
                        {
                            let _ = self.handle().cancel();
                        }
                        if let Some(rec) = out.steers.get_mut(idx) {
                            rec.answered = Some(started.elapsed());
                            rec.stop_reason = r.as_ref().ok().and_then(|v| v.get("stopReason")).and_then(Value::as_str).map(str::to_string);
                        }
                        if let Ok(v) = &r {
                            last = Some(v.clone());
                        }
                        if let Some(tx) = reply {
                            let _ = tx.send(r);
                        }
                    }
                }
                ev = self.inbound.recv() => match ev {
                    Some(ev) => {
                        idle_deadline.as_mut().reset(tokio::time::Instant::now() + timeout);
                        self.on_inbound(ev, started, policy.get(), &mut out, &mut translator, event_tx, redactor, &waits);
                    }
                    None => {
                        self.closed.get_or_insert_with(|| "inbound ended".into());
                        if main.is_none() {
                            // The SDK will fail the request too; don't spin on a closed channel meanwhile.
                            main = Some(
                                tokio::time::timeout(Duration::from_secs(5), fut.as_mut())
                                    .await
                                    .unwrap_or_else(|_| Err(AcpError::transport("inbound ended"))),
                            );
                        }
                        steers.abort_all();
                        break;
                    }
                },
            }
        }
        // Detach this turn's steer sender atomically before draining, so any concurrent `send_steer`
        // either landed in this `steer_rx` (rejected below) or immediately sees `None`.
        *self
            .active_steer_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        while let Ok(sreq) = steer_rx.try_recv() {
            if let Some(ack) = sreq.dispatched {
                let _ = ack.send(Err(AcpError::new(
                    None,
                    "turn ended before the steer was sent",
                    None,
                )));
            }
            if let Some(reply) = sreq.reply {
                let _ = reply.send(Err(AcpError::new(
                    None,
                    "turn ended before the steer was sent",
                    None,
                )));
            }
        }
        // A stopped attempt has no valid tail. The child was killed and any queued updates belong
        // to the cancelled ACP request, so do not drain or translate them into late node events.
        if interrupted.is_none() {
            // Updates that raced the response.
            while let Ok(Some(ev)) = tokio::time::timeout(DRAIN_QUIET, self.inbound.recv()).await {
                self.on_inbound(
                    ev,
                    started,
                    policy.get(),
                    &mut out,
                    &mut translator,
                    event_tx,
                    redactor,
                    &waits,
                );
            }
            if let Some(tx) = event_tx {
                for ev in translator.finish(redactor) {
                    let _ = tx.send(ev);
                }
            }
        }
        out.elapsed = started.elapsed();
        let result = match main {
            Some(Ok(_)) => Ok(last.unwrap_or(Value::Null)),
            Some(Err(e)) => Err(e),
            None => Err(AcpError::transport("turn ended without a response")),
        };
        if let Some(reason) = interrupted {
            out.stop_reason = Some(
                match reason {
                    StopReason::Fenced => "fenced",
                    StopReason::Cancelled => "cancelled",
                    _ => "cancelled",
                }
                .to_string(),
            );
            out.error = None;
            return out;
        }
        match result {
            Ok(v) => {
                // The last response to arrive speaks for the whole turn (agy: the steer's carries stop and usage).
                out.stop_reason = v
                    .get("stopReason")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                out.usage = v.get("usage").cloned();
                if let Some(tx) = event_tx {
                    let mut emitted = false;
                    if let Some(u) = &out.usage {
                        let input_tokens = u.get("inputTokens").and_then(Value::as_u64);
                        let output_tokens = u.get("outputTokens").and_then(Value::as_u64);
                        let cost_usd = u
                            .pointer("/cost/amount")
                            .or_else(|| u.get("costUsd"))
                            .and_then(Value::as_f64);
                        if input_tokens.is_some() || output_tokens.is_some() || cost_usd.is_some() {
                            let _ = tx.send(AgentEvent::Usage {
                                input_tokens,
                                output_tokens,
                                cost_usd,
                                used: None,
                                size: None,
                            });
                            emitted = true;
                        }
                    }
                    if !emitted && let Some(ev) = translator.take_fallback_usage() {
                        let _ = tx.send(ev);
                    }
                }
            }
            Err(mut e) => {
                if let Some(reason) = &self.closed {
                    e.class = ErrorClass::Network;
                    e.message = format!("{} | {reason}", e.message);
                }
                let tail = self.conn.stderr_tail();
                if !tail.is_empty() {
                    // Agents print the upstream error on stderr; let it refine an unclassified failure.
                    if e.class == ErrorClass::Other {
                        e.class = super::classify(e.code, &tail, e.data.as_deref());
                    }
                    e.message = format!("{} | stderr: {}", e.message, last_chars(&tail, 400));
                }
                out.error = Some(e);
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn on_inbound(
        &mut self,
        ev: Inbound,
        started: Instant,
        policy: PermissionPolicy,
        out: &mut TurnOutcome,
        translator: &mut TurnTranslator,
        event_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
        redactor: &Redactor,
        waits: &WaitHandle,
    ) {
        let at = started.elapsed();
        match ev {
            Inbound::Notification { method, params } => {
                if method != "session/update" {
                    return;
                }
                let Some(update) = params.get("update").cloned() else {
                    return;
                };
                let kind = update
                    .get("sessionUpdate")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                self.track(&update);
                if let Some(tx) = event_tx {
                    for wire_ev in translator.translate(&update, redactor) {
                        let _ = tx.send(wire_ev);
                    }
                }
                match kind {
                    "agent_message_chunk" => {
                        if let Some(t) = update.pointer("/content/text").and_then(Value::as_str) {
                            out.first_activity.get_or_insert(at);
                            out.first_text.get_or_insert(at);
                            out.text.push_str(t);
                            out.chunks.push((at, t.to_string()));
                        }
                    }
                    "agent_thought_chunk" | "tool_call" | "plan" => {
                        out.first_activity.get_or_insert(at);
                    }
                    _ => {}
                }
                out.updates.push((at, update));
            }
            Inbound::Request {
                method,
                params,
                responder,
            } => {
                if method == "session/request_permission" {
                    let rec = answer_permission(
                        &self.session_id,
                        self.patch.kind.canonical_id(),
                        &params,
                        policy,
                        responder,
                        at,
                        redactor,
                    );
                    out.permissions.push(rec);
                } else if is_ask_method(&method) {
                    let request_id = responder.raw_id().to_string();
                    if request_id == "null" {
                        let _ = responder
                            .respond_with_error(agent_client_protocol::Error::invalid_request());
                        return;
                    }
                    let Some((question, options, response_keys)) = parse_ask(&params) else {
                        let _ = responder
                            .respond_with_error(agent_client_protocol::Error::invalid_params());
                        return;
                    };
                    let meta = PendingWait {
                        request_id: request_id.clone(),
                        session_id: self.session_id.clone(),
                        method: method.clone(),
                        question: question.clone(),
                        options: options.clone(),
                        response_keys,
                    };
                    if !waits.register_request(meta, responder) {
                        return;
                    }
                    if let Some(tx) = event_tx {
                        let _ = tx.send(AgentEvent::Ask {
                            request_id,
                            question,
                            options: options
                                .into_iter()
                                .map(|(id, label)| WaitOption {
                                    id,
                                    label,
                                    kind: "choice".into(),
                                })
                                .collect(),
                        });
                    }
                } else {
                    // We advertise no fs/terminal; anything else is not ours to serve.
                    let _ = responder
                        .respond_with_error(agent_client_protocol::Error::method_not_found());
                }
            }
            Inbound::Closed { reason } => {
                self.closed = Some(reason);
            }
        }
    }

    /// Collect updates that arrive outside a turn (load replay, command lists, titles).
    async fn drain_idle(&mut self) {
        while let Ok(Some(ev)) =
            tokio::time::timeout(Duration::from_millis(150), self.inbound.recv()).await
        {
            match ev {
                Inbound::Notification { method, params } if method == "session/update" => {
                    if let Some(u) = params.get("update") {
                        self.track(u);
                        self.idle_updates.push(u.clone());
                    }
                }
                Inbound::Notification { .. } => {}
                Inbound::Request { responder, .. } => {
                    // Outside a turn nobody can answer: refuse rather than leave the agent hanging.
                    let _ = responder
                        .respond_with_error(agent_client_protocol::Error::method_not_found());
                }
                Inbound::Closed { reason } => {
                    self.closed = Some(reason);
                    break;
                }
            }
        }
    }

    /// Abort an uncertain session after a partial configuration update. The supervisor will treat
    /// the closed lane as a transport failure and establish a fresh session before retrying.
    pub async fn abort(&mut self) {
        self.conn.abort().await;
        self.closed = Some("session aborted after configuration rollback failure".to_owned());
    }

    pub async fn shutdown(self) {
        self.conn.shutdown().await;
    }
}

fn is_ask_method(method: &str) -> bool {
    matches!(
        method,
        "elicitation/create"
            | "item/tool/requestUserInput"
            | "mcpServer/elicitation/request"
            | "session/request_input"
            | "session/ask"
    )
}

type AskShape = (String, Vec<(String, String)>, Vec<String>);

fn parse_ask(params: &Value) -> Option<AskShape> {
    let question = params
        .get("message")
        .or_else(|| params.get("question"))
        .or_else(|| params.get("prompt"))
        .and_then(Value::as_str)
        .or_else(|| {
            params
                .pointer("/questions/0/question")
                .and_then(Value::as_str)
        })
        .or_else(|| params.pointer("/toolCall/title").and_then(Value::as_str))?
        .to_owned();
    let options = params
        .get("options")
        .or_else(|| params.pointer("/questions/0/options"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let id = item
                        .get("id")
                        .or_else(|| item.get("optionId"))
                        .or_else(|| item.get("label"))?
                        .as_str()?
                        .to_owned();
                    let label = item
                        .get("label")
                        .or_else(|| item.get("title"))
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)?
                        .to_owned();
                    Some((id, label))
                })
                .collect()
        })
        .unwrap_or_default();
    let response_keys = params
        .pointer("/requestedSchema/properties")
        .and_then(Value::as_object)
        .map(|properties| properties.keys().cloned().collect())
        .unwrap_or_default();
    Some((question, options, response_keys))
}

fn response_for_wait(meta: &PendingWait, answer: &ut_protocol::node::WaitAnswer) -> Value {
    match meta.method.as_str() {
        "elicitation/create" => match answer {
            ut_protocol::node::WaitAnswer::Reply { text }
            | ut_protocol::node::WaitAnswer::Option { option: text } => {
                let key = meta
                    .response_keys
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "question_0".to_owned());
                let mut content = serde_json::Map::new();
                content.insert(key, Value::String(text.clone()));
                json!({ "action": "accept", "content": content })
            }
            ut_protocol::node::WaitAnswer::Reject => json!({ "action": "cancel" }),
            ut_protocol::node::WaitAnswer::AllowClass { .. } => json!({ "action": "cancel" }),
        },
        _ => match answer {
            ut_protocol::node::WaitAnswer::Reply { text } => {
                json!({ "answers": { "answer": text } })
            }
            ut_protocol::node::WaitAnswer::Option { option } => {
                json!({ "answers": { "answer": option } })
            }
            ut_protocol::node::WaitAnswer::Reject => {
                json!({ "outcome": { "outcome": "cancelled" } })
            }
            ut_protocol::node::WaitAnswer::AllowClass { .. } => {
                json!({ "outcome": { "outcome": "cancelled" } })
            }
        },
    }
}

fn is_read_only_tool_kind(kind: &str) -> bool {
    matches!(
        kind.to_ascii_lowercase().as_str(),
        "read" | "search" | "fetch" | "think"
    )
}

fn answer_permission(
    session_id: &str,
    agent: &str,
    params: &Value,
    policy: PermissionPolicy,
    responder: Box<super::Responder>,
    at: Duration,
    redactor: &Redactor,
) -> PermissionRecord {
    let tc = params.get("toolCall").unwrap_or(&Value::Null);
    let title = tc
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let kind = tc
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let options: Vec<(String, String)> = params
        .get("options")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|o| {
                    (
                        o.get("optionId")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        o.get("kind")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();

    let pick = |kinds: &[&str]| -> Option<String> {
        for want in kinds {
            if let Some((id, _)) = options.iter().find(|(_, k)| k == want) {
                return Some(id.clone());
            }
        }
        None
    };

    // D21: AutoAllowAlways selects `allow_always` first (fallback `allow_once`) and writes one audit log line.
    let (chosen, auto_allowed) = match policy {
        PermissionPolicy::AutoAllowAlways => (pick(&["allow_always", "allow_once"]), true),
        PermissionPolicy::ReadOnly => {
            if is_read_only_tool_kind(&kind) {
                (pick(&["allow_once"]), false)
            } else {
                (pick(&["reject_once"]), false)
            }
        }
        PermissionPolicy::AllowOnce => (pick(&["allow_once"]), false),
        PermissionPolicy::Reject => (pick(&["reject_once"]), false),
        PermissionPolicy::Cancel => (None, false),
    };

    let (response, answered) = match chosen {
        Some(id) => (
            json!({ "outcome": { "outcome": "selected", "optionId": id } }),
            id,
        ),
        None => (
            json!({ "outcome": { "outcome": "cancelled" } }),
            "cancelled".to_string(),
        ),
    };
    let _ = responder.respond(response);

    // D21 single-line audit trail: redacted title so secrets in tool commands never enter logs.
    let safe_title = redactor.redact(&title);
    let audit_line = format!(
        "audit=request_permission agent={agent} session={session_id} policy={policy:?} kind={kind} answered={answered} auto_allowed={auto_allowed} title={safe_title:?}"
    );
    tracing::info!(
        target: "ut_node::audit",
        agent = agent,
        session_id = session_id,
        policy = ?policy,
        tool_kind = %kind,
        tool_title = %safe_title,
        answered = %answered,
        auto_allowed = auto_allowed,
        "{audit_line}"
    );

    PermissionRecord {
        at,
        title: safe_title,
        kind,
        options,
        answered,
        auto_allowed,
        audit_line,
    }
}

fn last_chars(s: &str, n: usize) -> &str {
    let start = s.char_indices().rev().nth(n).map(|(i, _)| i).unwrap_or(0);
    &s[start..]
}
