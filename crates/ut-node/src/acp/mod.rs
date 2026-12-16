//! Generic ACP client over an agent child's stdio (12 §2.2).
//!
//! Transport, framing and request/response matching are the official SDK's (`agent-client-protocol`, v1
//! connection). Every request goes out as an `UntypedMessage` built from the SDK's typed request where the
//! schema has one, so one code path covers typed methods and the ones the schema lacks (`session/compact`, a
//! second `session/prompt` mid-turn as steer), and agent-specific response fields (`configOptions`, `_meta`)
//! are never dropped by a typed decoder.

pub mod errors;
pub mod models;
pub mod patch;
pub mod provider_env;
pub mod session;
pub mod translate;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::{self as sdk, UntypedMessage};
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

pub use errors::{ErrorClass, classify};

/// The SDK's v1 connection to the agent.
pub type Conn = sdk::v1::ConnectionTo<sdk::Agent>;
/// Answer handle for a request the agent sent us.
pub type Responder = sdk::v1::Responder<Value>;

const STDERR_TAIL_LINES: usize = 60;

/// Environment keys an agent child inherits. Allowlist, not denylist, so UT's own secrets and the bridge token
/// can never ride along (12 §3.1, §3.2). Same list as the frozen TS `buildAgyChildEnv`.
const ENV_ALLOW: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "LANG",
    "TZ",
    "TERM",
    "NO_COLOR",
    "COLORTERM",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "all_proxy",
    "SSL_CERT_FILE",
    "NODE_EXTRA_CA_CERTS",
    "SSH_AUTH_SOCK",
    "GNUPGHOME",
];

fn env_allowed(key: &str, extra: &[String]) -> bool {
    ENV_ALLOW.contains(&key)
        || key.starts_with("LC_")
        || key.starts_with("XDG_")
        || extra.iter().any(|k| k == key)
}

/// How to start an agent.
#[derive(Debug, Clone)]
pub struct AgentCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// Extra inherited keys beyond [`ENV_ALLOW`] (per-agent patch).
    pub extra_env_keys: Vec<String>,
    /// Values set explicitly (never secrets).
    pub set_env: Vec<(String, String)>,
    /// The agent's own provider login (`claude-agent-acp` only). Set on this child alone, after the
    /// allowlist; `Debug` shows key names only.
    pub provider_env: provider_env::ProviderEnv,
}

/// A JSON-RPC error or a transport failure, with its §4.1 class.
#[derive(Debug, Clone)]
pub struct AcpError {
    pub code: Option<i64>,
    pub message: String,
    /// Boxed: keeps `Result<_, AcpError>` small (clippy `result_large_err`).
    pub data: Option<Box<Value>>,
    pub class: ErrorClass,
    /// `true` when this error came from a local request timeout (so callers can send `session/cancel`).
    pub is_timeout: bool,
}

impl AcpError {
    pub fn new(code: Option<i64>, message: impl Into<String>, data: Option<Value>) -> Self {
        let message = message.into();
        let class = classify(code, &message, data.as_ref());
        let data = data.map(Box::new);
        Self {
            code,
            message,
            data,
            class,
            is_timeout: false,
        }
    }

    pub(crate) fn transport(message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            code: None,
            class: ErrorClass::Network,
            message: format!("transport closed: {message}"),
            data: None,
            is_timeout: false,
        }
    }

    pub(crate) fn timeout(method: &str, after: Duration) -> Self {
        Self {
            code: None,
            class: ErrorClass::Network,
            message: format!("{method} timed out after {}s", after.as_secs()),
            data: None,
            is_timeout: true,
        }
    }

    /// Stable circuit-breaker fingerprint computed before any appended stderr tail.
    pub fn fingerprint(&self) -> String {
        self.class.fingerprint(self.code, &self.message)
    }
}

impl std::fmt::Display for AcpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.code {
            Some(code) => write!(f, "[{code}] {} ({:?})", self.message, self.class),
            None => write!(f, "{} ({:?})", self.message, self.class),
        }
    }
}

impl std::error::Error for AcpError {}

impl From<sdk::Error> for AcpError {
    fn from(e: sdk::Error) -> Self {
        let code = i64::from(i32::from(e.code));
        // The SDK reports a dead peer as an internal error; keep the class honest.
        let dead = sdk::is_connection_terminated(&e) || sdk::is_incoming_transport_closed(&e);
        let mut err = AcpError::new(Some(code), e.message, e.data);
        if dead {
            err.class = ErrorClass::Network;
        }
        err
    }
}

/// Something the agent sent us.
#[derive(Debug)]
pub enum Inbound {
    Notification {
        method: String,
        params: Value,
    },
    Request {
        method: String,
        params: Value,
        responder: Box<Responder>,
    },
    /// The connection ended (process exit, closed pipe).
    Closed {
        reason: String,
    },
}

/// A live connection to one agent process.
pub struct AcpConn {
    conn: Conn,
    child: Child,
    inbound: Option<mpsc::UnboundedReceiver<Inbound>>,
    stderr: Arc<Mutex<VecDeque<String>>>,
    shutdown: Option<oneshot::Sender<()>>,
    pid: Option<u32>,
}

impl AcpConn {
    /// Start the agent and connect the SDK client to its stdio.
    pub async fn spawn(cmd: &AgentCommand) -> Result<Self, AcpError> {
        let mut command = Command::new(&cmd.program);
        command
            .args(&cmd.args)
            .current_dir(&cmd.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env_clear();
        for (k, v) in std::env::vars() {
            if env_allowed(&k, &cmd.extra_env_keys) {
                command.env(k, v);
            }
        }
        for (k, v) in &cmd.set_env {
            command.env(k, v);
        }
        for (k, v) in cmd.provider_env.iter() {
            command.env(k, v);
        }
        // Own process group, so dropping the lane also takes the agent's helpers (claude-agent-acp runs `claude`).
        #[cfg(unix)]
        command.process_group(0);

        let mut child = command
            .spawn()
            .map_err(|e| AcpError::transport(format!("spawn {}: {e}", cmd.program.display())))?;
        let pid = child.id();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AcpError::transport("no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AcpError::transport("no stdout"))?;
        let stderr_pipe = child
            .stderr
            .take()
            .ok_or_else(|| AcpError::transport("no stderr"))?;

        let stderr = Arc::new(Mutex::new(VecDeque::new()));
        let tail = stderr.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr_pipe).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut t = tail.lock().unwrap_or_else(|p| p.into_inner());
                if t.len() >= STDERR_TAIL_LINES {
                    t.pop_front();
                }
                t.push_back(line);
            }
        });

        let (tx, rx) = mpsc::unbounded_channel::<Inbound>();
        let (conn_tx, conn_rx) = oneshot::channel::<Conn>();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let transport = sdk::ByteStreams::new(stdin.compat_write(), stdout.compat());
        let notify_tx = tx.clone();
        let request_tx = tx.clone();
        let closed_tx = tx;

        tokio::spawn(async move {
            let result = sdk::Client
                .v1()
                .name("ut-node")
                .on_receive_notification(
                    async move |n: UntypedMessage, _cx| {
                        let _ = notify_tx.send(Inbound::Notification {
                            method: n.method,
                            params: n.params,
                        });
                        Ok(())
                    },
                    sdk::on_receive_notification!(),
                )
                .on_receive_request(
                    // Never answer inside the dispatch loop: hand the responder out and return.
                    async move |r: UntypedMessage, responder: Responder, _cx| {
                        let _ = request_tx.send(Inbound::Request {
                            method: r.method,
                            params: r.params,
                            responder: Box::new(responder),
                        });
                        Ok(())
                    },
                    sdk::on_receive_request!(),
                )
                .connect_with(transport, async move |cx: Conn| {
                    let _ = conn_tx.send(cx);
                    let _ = shutdown_rx.await;
                    Ok(())
                })
                .await;
            let reason = match result {
                Ok(()) => "closed".to_string(),
                Err(e) => e.message,
            };
            let _ = closed_tx.send(Inbound::Closed { reason });
        });

        let conn = conn_rx
            .await
            .map_err(|_| AcpError::transport("agent exited before the connection was up"))?;
        Ok(Self {
            conn,
            child,
            inbound: Some(rx),
            stderr,
            shutdown: Some(shutdown_tx),
            pid,
        })
    }

    /// A cloneable handle for concurrent requests (steer, cancel) while a turn is in flight.
    pub fn handle(&self) -> ConnHandle {
        ConnHandle {
            conn: self.conn.clone(),
        }
    }

    /// The inbound stream; taken once by the session driver.
    pub fn take_inbound(&mut self) -> Option<mpsc::UnboundedReceiver<Inbound>> {
        self.inbound.take()
    }

    pub fn stderr_tail(&self) -> String {
        let t = self.stderr.lock().unwrap_or_else(|p| p.into_inner());
        t.iter().cloned().collect::<Vec<_>>().join("\n")
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, AcpError> {
        self.handle().request(method, params, timeout).await
    }

    pub async fn request_typed<P: Serialize>(
        &self,
        method: &str,
        params: &P,
        timeout: Duration,
    ) -> Result<Value, AcpError> {
        self.handle().request_typed(method, params, timeout).await
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), AcpError> {
        self.handle().notify(method, params)
    }

    /// Terminate the agent immediately and wait for the process group leader to exit.
    ///
    /// This is deliberately separate from graceful shutdown: a cancelled/fenced turn must not
    /// leave the ACP request future or a helper process running after the caller has returned.
    pub async fn abort(&mut self) {
        if let Some(s) = self.shutdown.take() {
            let _ = s.send(());
        }
        kill_group(self.pid, "-KILL");
        let _ = tokio::time::timeout(Duration::from_secs(3), self.child.wait()).await;
        self.pid = None;
    }

    /// Close the connection and stop the agent with its process group.
    pub async fn shutdown(mut self) {
        if let Some(s) = self.shutdown.take() {
            let _ = s.send(());
        }
        kill_group(self.pid, "-TERM");
        if tokio::time::timeout(Duration::from_secs(3), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
            let _ = self.child.wait().await;
        }
        // Always send -KILL to the entire process group even if the leader exited first,
        // so helper grandchildren cannot survive as orphans.
        kill_group(self.pid, "-KILL");
        self.pid = None;
    }
}

impl Drop for AcpConn {
    fn drop(&mut self) {
        if let Some(s) = self.shutdown.take() {
            let _ = s.send(());
        }
        // `kill_on_drop` takes the direct child; the group signal takes its helpers.
        kill_group(self.pid, "-KILL");
    }
}

/// Signal the agent's process group via `kill(1)`: avoids an `unsafe` libc call (workspace denies `unsafe`).
fn kill_group(pid: Option<u32>, signal: &str) {
    // `kill -- -0` would signal our own process group (R3-L3).
    let pid = pid.filter(|p| *p != 0);
    #[cfg(unix)]
    if let Some(pid) = pid {
        let _ = std::process::Command::new("kill")
            .args([signal, "--", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    let _ = (pid, signal);
}

/// Cloneable request side of a connection.
#[derive(Clone)]
pub struct ConnHandle {
    conn: Conn,
}

impl ConnHandle {
    pub async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, AcpError> {
        let msg = UntypedMessage::new(method, params).map_err(AcpError::from)?;
        let sent = self.conn.send_request(msg);
        match tokio::time::timeout(timeout, sent.block_task()).await {
            Ok(r) => r.map_err(AcpError::from),
            Err(_) => Err(AcpError::timeout(method, timeout)),
        }
    }

    pub async fn request_typed<P: Serialize>(
        &self,
        method: &str,
        params: &P,
        timeout: Duration,
    ) -> Result<Value, AcpError> {
        let v =
            serde_json::to_value(params).map_err(|e| AcpError::new(None, e.to_string(), None))?;
        self.request(method, v, timeout).await
    }

    /// Sends a typed JSON-RPC request without an internal wall-clock timeout; the caller enforces
    /// an activity/idle deadline in its own `select!` loop (used by `session/prompt`).
    pub(crate) async fn request_typed_unbounded<P: Serialize>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<Value, AcpError> {
        let v =
            serde_json::to_value(params).map_err(|e| AcpError::new(None, e.to_string(), None))?;
        let msg = UntypedMessage::new(method, v).map_err(AcpError::from)?;
        let sent = self.conn.send_request(msg);
        sent.block_task().await.map_err(AcpError::from)
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), AcpError> {
        let msg = UntypedMessage::new(method, params).map_err(AcpError::from)?;
        self.conn.send_notification(msg).map_err(AcpError::from)
    }
}
