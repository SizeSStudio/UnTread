//! Feishu application long-connection WebSocket client.
//!
//! Mirrors `@larksuiteoapi/node-sdk`'s `WSClient` lifecycle:
//! 1. `POST {domain}/callback/ws/endpoint` to obtain a signed WS URL and server `ClientConfig`.
//! 2. Connect via `tokio-tungstenite` and run `pbbp2.Frame` binary framing.
//! 3. Maintain keepalive with periodic `ping` frames, dynamic `pong` config updates, and a pong
//!    liveness watchdog to detect half-open connections.
//! 4. Reassemble fragmented data frames (`sum`, `seq`, `message_id`), dispatch typed events, and
//!    return an ack `pbbp2.Frame` within the 3-second gateway deadline.
//! 5. Auto-reconnect using server-supplied parameters and invoke [`ReconnectBackfillHook`] once a
//!    reconnect succeeds (never on the initial connect).

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime};

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, error, info, trace, warn};
use url::Url;

use crate::feishu::FeishuError;
use crate::feishu::event::{EventHandler, FeishuEvent};
use crate::feishu::fragment::{DEFAULT_FRAGMENT_TTL, FragmentAssembler, FragmentMeta};
use crate::feishu::proto::{AckPayload, Frame, FrameMethod, header_key, message_type};
use crate::feishu::redact::{Redactor, SecretString};

/// Default Feishu Open Platform base domain.
pub const DEFAULT_FEISHU_DOMAIN: &str = "https://open.feishu.cn";

/// Endpoint path for discovering the WS gateway URL and initial `ClientConfig`.
pub const WS_ENDPOINT_PATH: &str = "/callback/ws/endpoint";

/// Default handler budget before sending a 500 ack so the wire ack stays inside Feishu's 3s SLA.
pub const DEFAULT_ACK_TIMEOUT: Duration = Duration::from_millis(2_500);

/// Default HTTP timeout for `POST /callback/ws/endpoint`.
pub const DEFAULT_ENDPOINT_TIMEOUT: Duration = Duration::from_secs(15);

/// Default WebSocket TCP/TLS/HTTP-Upgrade handshake timeout.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Default pong liveness watchdog timeout after sending a ping frame.
pub const DEFAULT_PING_TIMEOUT: Duration = Duration::from_secs(10);

/// Feishu endpoint error codes from `@larksuiteoapi/node-sdk`.
pub mod endpoint_code {
    pub const OK: i64 = 0;
    pub const SYSTEM_BUSY: i64 = 1;
    pub const FORBIDDEN: i64 = 403;
    pub const AUTH_FAILED: i64 = 514;
    pub const INTERNAL_ERROR: i64 = 1_000_040_343;
    pub const EXCEED_CONN_LIMIT: i64 = 1_000_040_350;
}

/// Server-provided keepalive and reconnect parameters (in `ClientConfig` and `pong` frames).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerClientConfig {
    /// Maximum consecutive reconnect attempts (`< 0` means infinite retries).
    #[serde(rename = "ReconnectCount", default = "default_reconnect_count")]
    pub reconnect_count: i32,
    /// Interval between reconnect attempts (in seconds in Feishu protocol).
    #[serde(
        rename = "ReconnectInterval",
        default = "default_reconnect_interval_secs"
    )]
    pub reconnect_interval_secs: u64,
    /// Random jitter upper bound before the first reconnect attempt (in seconds).
    #[serde(rename = "ReconnectNonce", default = "default_reconnect_nonce_secs")]
    pub reconnect_nonce_secs: u64,
    /// Interval between control `ping` frames (in seconds).
    #[serde(rename = "PingInterval", default = "default_ping_interval_secs")]
    pub ping_interval_secs: u64,
}

fn default_reconnect_count() -> i32 {
    -1
}

fn default_reconnect_interval_secs() -> u64 {
    120
}

fn default_reconnect_nonce_secs() -> u64 {
    30
}

fn default_ping_interval_secs() -> u64 {
    120
}

impl Default for ServerClientConfig {
    fn default() -> Self {
        Self {
            reconnect_count: default_reconnect_count(),
            reconnect_interval_secs: default_reconnect_interval_secs(),
            reconnect_nonce_secs: default_reconnect_nonce_secs(),
            ping_interval_secs: default_ping_interval_secs(),
        }
    }
}

/// Lifecycle state exposed by [`FeishuWsHandle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionState {
    Idle,
    Connecting,
    Connected,
    Reconnecting,
    Closed,
    Failed,
}

/// Configuration for [`FeishuWsClient`].
#[derive(Clone)]
pub struct FeishuWsConfig {
    pub app_id: String,
    pub app_secret: SecretString,
    /// Base HTTP(S) domain, e.g. `https://open.feishu.cn` or a local mock server URL in tests.
    pub domain: String,
    pub auto_reconnect: bool,
    pub endpoint_timeout: Duration,
    pub handshake_timeout: Duration,
    pub ping_timeout: Duration,
    pub ack_timeout: Duration,
    pub fragment_ttl: Duration,
    /// Unit multiplied against server-supplied `PingInterval` / `ReconnectInterval` /
    /// `ReconnectNonce` values. Defaults to `1s` (Feishu wire protocol); tests may shrink this to
    /// exercise real integer server configs rapidly.
    pub timing_unit: Duration,
}

impl fmt::Debug for FeishuWsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FeishuWsConfig")
            .field("app_id", &"[REDACTED]")
            .field("app_secret", &self.app_secret)
            .field("domain", &self.domain)
            .field("auto_reconnect", &self.auto_reconnect)
            .field("endpoint_timeout", &self.endpoint_timeout)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("ping_timeout", &self.ping_timeout)
            .field("ack_timeout", &self.ack_timeout)
            .field("fragment_ttl", &self.fragment_ttl)
            .field("timing_unit", &self.timing_unit)
            .finish()
    }
}

impl FeishuWsConfig {
    /// Creates a configuration with production defaults targeting `https://open.feishu.cn`.
    pub fn new(app_id: impl Into<String>, app_secret: impl Into<SecretString>) -> Self {
        Self {
            app_id: app_id.into(),
            app_secret: app_secret.into(),
            domain: DEFAULT_FEISHU_DOMAIN.to_owned(),
            auto_reconnect: true,
            endpoint_timeout: DEFAULT_ENDPOINT_TIMEOUT,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            ping_timeout: DEFAULT_PING_TIMEOUT,
            ack_timeout: DEFAULT_ACK_TIMEOUT,
            fragment_ttl: DEFAULT_FRAGMENT_TTL,
            timing_unit: Duration::from_secs(1),
        }
    }

    fn endpoint_url(&self) -> String {
        format!("{}{}", self.domain.trim_end_matches('/'), WS_ENDPOINT_PATH)
    }

    fn scale_server_secs(&self, secs: u64) -> Duration {
        let clamped = secs.max(1);
        self.timing_unit
            .saturating_mul(clamped.min(u32::MAX as u64) as u32)
    }

    fn scale_server_nonce(&self, secs: u64) -> Duration {
        if secs == 0 {
            return Duration::ZERO;
        }
        let max_ms = self
            .timing_unit
            .saturating_mul(secs.min(u32::MAX as u64) as u32)
            .as_millis() as u64;
        if max_ms == 0 {
            return Duration::ZERO;
        }
        Duration::from_millis(fastrand::u64(0..=max_ms))
    }
}

/// Context passed to [`ReconnectBackfillHook::on_reconnected`] after a disconnect recovers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectContext {
    /// Monotonic counter of successful recoveries (`1` for the first reconnect).
    pub reconnect_sequence: u64,
    /// Wall-clock timestamp when the previous healthy connection dropped.
    pub disconnected_at: SystemTime,
    /// Wall-clock timestamp when the new WebSocket handshake succeeded.
    pub reconnected_at: SystemTime,
    /// Measured outage duration (`reconnected_at - disconnected_at`).
    pub downtime: Duration,
}

/// Recovery hook invoked after a Feishu WebSocket reconnect succeeds so S1 can backfill messages
/// missed during the outage and re-push pending approval cards (`docs/tech/12-rust-migration.md` §6).
pub trait ReconnectBackfillHook: Send + Sync {
    fn on_reconnected(
        &self,
        ctx: ReconnectContext,
    ) -> Pin<Box<dyn Future<Output = Result<(), FeishuError>> + Send + '_>>;
}

/// Default no-op [`ReconnectBackfillHook`] used when S1 backfill is not wired yet.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopBackfillHook;

impl ReconnectBackfillHook for NoopBackfillHook {
    fn on_reconnected(
        &self,
        _ctx: ReconnectContext,
    ) -> Pin<Box<dyn Future<Output = Result<(), FeishuError>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }
}

/// Parsed response from `POST /callback/ws/endpoint`.
#[derive(Clone)]
pub struct EndpointTicket {
    pub connect_url: String,
    pub service_id: i32,
    pub device_id: Option<String>,
    pub client_config: ServerClientConfig,
}

impl fmt::Debug for EndpointTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EndpointTicket")
            .field("connect_url", &"[REDACTED]")
            .field("service_id", &self.service_id)
            .field("device_id", &self.device_id.as_ref().map(|_| "[REDACTED]"))
            .field("client_config", &self.client_config)
            .finish()
    }
}

#[derive(Serialize)]
struct EndpointRequest<'a> {
    #[serde(rename = "AppID")]
    app_id: &'a str,
    #[serde(rename = "AppSecret")]
    app_secret: &'a str,
}

#[derive(Deserialize)]
struct EndpointResponseEnvelope {
    code: i64,
    #[serde(default)]
    msg: String,
    #[serde(default)]
    data: Option<EndpointResponseData>,
}

#[derive(Deserialize)]
struct EndpointResponseData {
    #[serde(rename = "URL")]
    url: String,
    #[serde(rename = "ClientConfig", default)]
    client_config: ServerClientConfig,
}

enum PullOutcome {
    Ok(EndpointTicket),
    Retryable(FeishuError),
    Fatal(FeishuError),
}

/// Handle to a running [`FeishuWsClient`] background task.
pub struct FeishuWsHandle {
    shutdown_tx: watch::Sender<bool>,
    state_rx: watch::Receiver<ConnectionState>,
    server_cfg: Arc<RwLock<ServerClientConfig>>,
    task: JoinHandle<Result<(), FeishuError>>,
}

impl FeishuWsHandle {
    /// Returns the latest observed [`ConnectionState`].
    pub fn state(&self) -> ConnectionState {
        *self.state_rx.borrow()
    }

    /// Subscribes to [`ConnectionState`] transitions.
    pub fn subscribe_state(&self) -> watch::Receiver<ConnectionState> {
        self.state_rx.clone()
    }

    /// Returns the latest [`ServerClientConfig`] received from endpoint discovery or `pong` frames.
    pub fn server_config(&self) -> ServerClientConfig {
        self.server_cfg
            .read()
            .expect("server_cfg lock not poisoned")
            .clone()
    }

    /// Signals the WebSocket client loop to close cleanly and stop reconnecting.
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Signals shutdown and awaits the background task's exit.
    pub async fn close(self) -> Result<(), FeishuError> {
        self.shutdown();
        self.join().await
    }

    /// Awaits the background task without triggering shutdown first.
    pub async fn join(self) -> Result<(), FeishuError> {
        self.task
            .await
            .map_err(|e| FeishuError::Internal(format!("ws task join failed: {e}")))?
    }
}

/// Feishu application WebSocket long-connection client.
pub struct FeishuWsClient {
    config: FeishuWsConfig,
    http: reqwest::Client,
    redactor: Redactor,
    handler: Arc<dyn EventHandler>,
    backfill_hook: Arc<dyn ReconnectBackfillHook>,
}

impl FeishuWsClient {
    /// Constructs a new [`FeishuWsClient`] with the given config, event handler, and backfill hook.
    pub fn new(
        config: FeishuWsConfig,
        handler: Arc<dyn EventHandler>,
        backfill_hook: Arc<dyn ReconnectBackfillHook>,
    ) -> Result<Self, FeishuError> {
        if config.app_id.trim().is_empty() {
            return Err(FeishuError::Config("app_id must not be empty".to_owned()));
        }
        if config.app_secret.is_empty() {
            return Err(FeishuError::Config(
                "app_secret must not be empty".to_owned(),
            ));
        }

        let redactor = Redactor::new([config.app_secret.expose(), config.app_id.as_str()]);
        let http = reqwest::Client::builder()
            .timeout(config.endpoint_timeout)
            .build()
            .map_err(|e| FeishuError::Config(redactor.redact(&e.to_string())))?;

        Ok(Self {
            config,
            http,
            redactor,
            handler,
            backfill_hook,
        })
    }

    /// Starts the WebSocket connection loop on the Tokio runtime and returns a control handle.
    pub fn start(self) -> FeishuWsHandle {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (state_tx, state_rx) = watch::channel(ConnectionState::Idle);
        let server_cfg = Arc::new(RwLock::new(ServerClientConfig::default()));
        let server_cfg_clone = Arc::clone(&server_cfg);

        let task =
            tokio::spawn(
                async move { self.run_loop(shutdown_rx, state_tx, server_cfg_clone).await },
            );

        FeishuWsHandle {
            shutdown_tx,
            state_rx,
            server_cfg,
            task,
        }
    }

    /// Calls `POST /callback/ws/endpoint` to retrieve the WS connect URL and server `ClientConfig`.
    pub async fn pull_connect_config(&self) -> Result<EndpointTicket, FeishuError> {
        match self.pull_connect_config_inner().await {
            PullOutcome::Ok(ticket) => Ok(ticket),
            PullOutcome::Retryable(err) | PullOutcome::Fatal(err) => Err(err),
        }
    }

    async fn pull_connect_config_inner(&self) -> PullOutcome {
        let url = self.config.endpoint_url();
        let req_body = EndpointRequest {
            app_id: &self.config.app_id,
            app_secret: self.config.app_secret.expose(),
        };

        let response = match self
            .http
            .post(&url)
            .header("locale", "zh")
            .header(
                reqwest::header::USER_AGENT,
                format!("ut-hub/{}", env!("CARGO_PKG_VERSION")),
            )
            .json(&req_body)
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                let msg = self.redactor.redact(&err.to_string());
                warn!(
                    endpoint = %self.redactor.redact_url(&url),
                    error = %msg,
                    "feishu ws endpoint HTTP request failed"
                );
                return PullOutcome::Retryable(FeishuError::Endpoint(msg));
            }
        };

        let status = response.status();
        if !status.is_success() {
            let msg = format!("endpoint HTTP status {}", status.as_u16());
            warn!(
                endpoint = %self.redactor.redact_url(&url),
                status = status.as_u16(),
                "feishu ws endpoint returned non-2xx HTTP status"
            );
            return if status.is_server_error() || status.as_u16() == 429 {
                PullOutcome::Retryable(FeishuError::Endpoint(msg))
            } else {
                PullOutcome::Fatal(FeishuError::Endpoint(msg))
            };
        }

        let envelope: EndpointResponseEnvelope = match response.json().await {
            Ok(parsed) => parsed,
            Err(err) => {
                let msg = self.redactor.redact(&err.to_string());
                warn!(error = %msg, "feishu ws endpoint returned invalid JSON");
                return PullOutcome::Retryable(FeishuError::Endpoint(msg));
            }
        };

        if envelope.code != endpoint_code::OK {
            let safe_msg = self.redactor.redact(&envelope.msg);
            warn!(
                code = envelope.code,
                msg = %safe_msg,
                "feishu ws endpoint returned error code"
            );
            let err = FeishuError::EndpointCode {
                code: envelope.code,
                msg: safe_msg,
            };
            return match envelope.code {
                endpoint_code::FORBIDDEN | endpoint_code::AUTH_FAILED => PullOutcome::Fatal(err),
                // Treat system_busy, internal_error, exceed_conn_limit, and unknown transient codes
                // as retryable so a temporary gateway hiccup does not leave the hub permanently deaf.
                _ => PullOutcome::Retryable(err),
            };
        }

        let Some(data) = envelope.data else {
            return PullOutcome::Retryable(FeishuError::Endpoint(
                "endpoint response missing data field".to_owned(),
            ));
        };

        let parsed_url = match Url::parse(&data.url) {
            Ok(u) => u,
            Err(err) => {
                let msg = self.redactor.redact(&err.to_string());
                return PullOutcome::Fatal(FeishuError::Endpoint(format!(
                    "invalid ws connect url: {msg}"
                )));
            }
        };

        let mut service_id: Option<i32> = None;
        let mut device_id: Option<String> = None;
        for (k, v) in parsed_url.query_pairs() {
            match k.as_ref() {
                "service_id" => {
                    service_id = v.parse::<i32>().ok();
                }
                "device_id" => {
                    device_id = Some(v.into_owned());
                }
                _ => {}
            }
        }

        let Some(service_id) = service_id else {
            return PullOutcome::Fatal(FeishuError::Endpoint(
                "ws connect url missing numeric service_id query parameter".to_owned(),
            ));
        };

        debug!(
            ws_url = %self.redactor.redact_url(&data.url),
            service_id,
            ping_interval_secs = data.client_config.ping_interval_secs,
            reconnect_interval_secs = data.client_config.reconnect_interval_secs,
            reconnect_nonce_secs = data.client_config.reconnect_nonce_secs,
            reconnect_count = data.client_config.reconnect_count,
            "fetched feishu ws endpoint config"
        );

        PullOutcome::Ok(EndpointTicket {
            connect_url: data.url,
            service_id,
            device_id,
            client_config: data.client_config,
        })
    }

    async fn run_loop(
        self,
        mut shutdown_rx: watch::Receiver<bool>,
        state_tx: watch::Sender<ConnectionState>,
        server_cfg_store: Arc<RwLock<ServerClientConfig>>,
    ) -> Result<(), FeishuError> {
        let mut has_ever_connected = false;
        let mut reconnect_sequence: u64 = 0;
        let mut disconnected_at: Option<SystemTime> = None;
        let mut consecutive_attempts: i32 = 0;

        loop {
            if *shutdown_rx.borrow() {
                let _ = state_tx.send(ConnectionState::Closed);
                return Ok(());
            }

            let next_state = if has_ever_connected {
                ConnectionState::Reconnecting
            } else {
                ConnectionState::Connecting
            };
            let _ = state_tx.send(next_state);

            let ticket = match self.pull_connect_config_inner().await {
                PullOutcome::Ok(t) => {
                    *server_cfg_store
                        .write()
                        .expect("server_cfg lock not poisoned") = t.client_config.clone();
                    t
                }
                PullOutcome::Fatal(err) => {
                    let _ = state_tx.send(ConnectionState::Failed);
                    error!(error = %self.redactor.redact(&err.to_string()), "feishu ws terminal endpoint error");
                    return Err(err);
                }
                PullOutcome::Retryable(err) => {
                    if !self.config.auto_reconnect {
                        let _ = state_tx.send(ConnectionState::Failed);
                        return Err(err);
                    }
                    let cfg = server_cfg_store
                        .read()
                        .expect("server_cfg lock not poisoned")
                        .clone();
                    if !self
                        .wait_before_retry(&mut consecutive_attempts, &cfg, &mut shutdown_rx)
                        .await?
                    {
                        let _ = state_tx.send(ConnectionState::Closed);
                        return Ok(());
                    }
                    continue;
                }
            };

            let ws_stream = match tokio::time::timeout(
                self.config.handshake_timeout,
                tokio_tungstenite::connect_async(&ticket.connect_url),
            )
            .await
            {
                Ok(Ok((stream, _resp))) => stream,
                Ok(Err(err)) => {
                    let msg = self.redactor.redact(&err.to_string());
                    warn!(
                        ws_url = %self.redactor.redact_url(&ticket.connect_url),
                        error = %msg,
                        "feishu ws handshake failed"
                    );
                    if !self.config.auto_reconnect {
                        let _ = state_tx.send(ConnectionState::Failed);
                        return Err(FeishuError::Transport(msg));
                    }
                    let cfg = server_cfg_store
                        .read()
                        .expect("server_cfg lock not poisoned")
                        .clone();
                    if !self
                        .wait_before_retry(&mut consecutive_attempts, &cfg, &mut shutdown_rx)
                        .await?
                    {
                        let _ = state_tx.send(ConnectionState::Closed);
                        return Ok(());
                    }
                    continue;
                }
                Err(_) => {
                    warn!(
                        ws_url = %self.redactor.redact_url(&ticket.connect_url),
                        timeout_ms = self.config.handshake_timeout.as_millis() as u64,
                        "feishu ws handshake timed out"
                    );
                    if !self.config.auto_reconnect {
                        let _ = state_tx.send(ConnectionState::Failed);
                        return Err(FeishuError::HandshakeTimeout);
                    }
                    let cfg = server_cfg_store
                        .read()
                        .expect("server_cfg lock not poisoned")
                        .clone();
                    if !self
                        .wait_before_retry(&mut consecutive_attempts, &cfg, &mut shutdown_rx)
                        .await?
                    {
                        let _ = state_tx.send(ConnectionState::Closed);
                        return Ok(());
                    }
                    continue;
                }
            };

            // Connected! Reset consecutive failure counter.
            consecutive_attempts = 0;
            let _ = state_tx.send(ConnectionState::Connected);
            info!(
                ws_url = %self.redactor.redact_url(&ticket.connect_url),
                service_id = ticket.service_id,
                reconnected = has_ever_connected,
                "feishu ws connected"
            );

            if has_ever_connected {
                reconnect_sequence += 1;
                let reconnected_at = SystemTime::now();
                let disc_at = disconnected_at.unwrap_or(reconnected_at);
                let downtime = reconnected_at
                    .duration_since(disc_at)
                    .unwrap_or(Duration::ZERO);
                let ctx = ReconnectContext {
                    reconnect_sequence,
                    disconnected_at: disc_at,
                    reconnected_at,
                    downtime,
                };
                let hook = Arc::clone(&self.backfill_hook);
                let redactor = self.redactor.clone();
                // Spawn backfill off the WS loop so HTTP catch-up never delays pings or 3s acks.
                tokio::spawn(async move {
                    if let Err(err) = hook.on_reconnected(ctx).await {
                        warn!(
                            error = %redactor.redact(&err.to_string()),
                            "feishu reconnect backfill hook failed"
                        );
                    }
                });
            } else {
                has_ever_connected = true;
            }

            let exit = self
                .run_session(
                    ws_stream,
                    ticket.service_id,
                    &server_cfg_store,
                    &mut shutdown_rx,
                )
                .await;

            match exit {
                SessionExit::Shutdown => {
                    let _ = state_tx.send(ConnectionState::Closed);
                    info!("feishu ws closed cleanly on shutdown");
                    return Ok(());
                }
                SessionExit::Disconnected => {
                    disconnected_at = Some(SystemTime::now());
                    if !self.config.auto_reconnect {
                        let _ = state_tx.send(ConnectionState::Closed);
                        return Ok(());
                    }
                    let _ = state_tx.send(ConnectionState::Reconnecting);
                    let cfg = server_cfg_store
                        .read()
                        .expect("server_cfg lock not poisoned")
                        .clone();
                    // Apply server ReconnectNonce jitter before the first reconnect attempt.
                    let nonce_delay = self.config.scale_server_nonce(cfg.reconnect_nonce_secs);
                    if !nonce_delay.is_zero()
                        && !sleep_or_shutdown(nonce_delay, &mut shutdown_rx).await
                    {
                        let _ = state_tx.send(ConnectionState::Closed);
                        return Ok(());
                    }
                }
            }
        }
    }

    async fn wait_before_retry(
        &self,
        consecutive_attempts: &mut i32,
        cfg: &ServerClientConfig,
        shutdown_rx: &mut watch::Receiver<bool>,
    ) -> Result<bool, FeishuError> {
        *consecutive_attempts += 1;
        if cfg.reconnect_count >= 0 && *consecutive_attempts >= cfg.reconnect_count {
            return Err(FeishuError::ReconnectExhausted {
                attempts: *consecutive_attempts,
            });
        }
        let delay = self.config.scale_server_secs(cfg.reconnect_interval_secs);
        debug!(
            attempt = *consecutive_attempts,
            delay_ms = delay.as_millis() as u64,
            "scheduling feishu ws reconnect attempt"
        );
        Ok(sleep_or_shutdown(delay, shutdown_rx).await)
    }

    async fn run_session<S>(
        &self,
        mut ws: tokio_tungstenite::WebSocketStream<S>,
        service_id: i32,
        server_cfg_store: &Arc<RwLock<ServerClientConfig>>,
        shutdown_rx: &mut watch::Receiver<bool>,
    ) -> SessionExit
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let mut assembler = FragmentAssembler::new(self.config.fragment_ttl);
        let initial_ping_interval = {
            let cfg = server_cfg_store
                .read()
                .expect("server_cfg lock not poisoned");
            self.config.scale_server_secs(cfg.ping_interval_secs)
        };

        // Match Node SDK: send an initial ping right after opening to fetch live pong ClientConfig.
        let mut liveness_deadline: Option<tokio::time::Instant> = None;
        if let Err(err) = self.send_ping(&mut ws, service_id).await {
            warn!(
                error = %self.redactor.redact(&err.to_string()),
                "feishu ws initial ping failed"
            );
            return SessionExit::Disconnected;
        }
        if !self.config.ping_timeout.is_zero() {
            liveness_deadline = Some(tokio::time::Instant::now() + self.config.ping_timeout);
        }

        let ping_sleep = tokio::time::sleep(initial_ping_interval);
        tokio::pin!(ping_sleep);

        let sweep_period =
            (self.config.fragment_ttl / 2).clamp(Duration::from_millis(25), Duration::from_secs(5));
        let mut sweep_interval = tokio::time::interval(sweep_period);
        sweep_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        // Data frames are handled off this loop (#379 MF-3): one slow store write or card decision must
        // not hold the next frame's 3 s ack, nor pongs. Acks come back over this channel. Messages of one
        // chat still run in arrival order (each waits for the one before it); different chats and card
        // clicks run side by side.
        let (ack_tx, mut ack_rx) = tokio::sync::mpsc::channel::<Frame>(256);
        let mut order: std::collections::HashMap<String, tokio::sync::oneshot::Receiver<()>> =
            std::collections::HashMap::new();

        loop {
            let liveness_fut = async {
                match liveness_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };

            tokio::select! {
                biased;

                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        let _ = ws.close(None).await;
                        assembler.clear();
                        return SessionExit::Shutdown;
                    }
                }

                _ = liveness_fut => {
                    warn!(
                        ping_timeout_ms = self.config.ping_timeout.as_millis() as u64,
                        "feishu ws pong liveness watchdog expired; reconnecting"
                    );
                    let _ = ws.close(None).await;
                    assembler.clear();
                    return SessionExit::Disconnected;
                }

                _ = &mut ping_sleep => {
                    if let Err(err) = self.send_ping(&mut ws, service_id).await {
                        warn!(
                            error = %self.redactor.redact(&err.to_string()),
                            "feishu ws ping send failed"
                        );
                        assembler.clear();
                        return SessionExit::Disconnected;
                    }
                    // Only arm the watchdog if no earlier ping is already awaiting a reply;
                    // resetting it on every ping would mask a dead peer whenever ping_interval < ping_timeout.
                    if !self.config.ping_timeout.is_zero() && liveness_deadline.is_none() {
                        liveness_deadline = Some(tokio::time::Instant::now() + self.config.ping_timeout);
                    }
                    let next_interval = {
                        let cfg = server_cfg_store
                            .read()
                            .expect("server_cfg lock not poisoned");
                        self.config.scale_server_secs(cfg.ping_interval_secs)
                    };
                    ping_sleep.as_mut().reset(tokio::time::Instant::now() + next_interval);
                }

                _ = sweep_interval.tick() => {
                    assembler.purge_expired(Instant::now(), &self.redactor);
                    // Forget chats whose last message is done.
                    order.retain(|_, rx| matches!(rx.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
                }

                Some(ack_frame) = ack_rx.recv() => {
                    let encoded = ack_frame.encode_to_bytes();
                    if let Err(err) = ws.send(Message::Binary(encoded.into())).await {
                        warn!(
                            error = %self.redactor.redact(&err.to_string()),
                            "feishu ws failed to send ack frame"
                        );
                        assembler.clear();
                        return SessionExit::Disconnected;
                    }
                }

                maybe_msg = ws.next() => {
                    match maybe_msg {
                        Some(Ok(Message::Binary(bytes))) => {
                            // Any inbound frame proves liveness; cancel watchdog until next ping.
                            liveness_deadline = None;
                            match Frame::decode_from_bytes(&bytes) {
                                Ok(frame) => {
                                    match frame.frame_method() {
                                        Some(FrameMethod::Control) => {
                                            if let Some(updated_ping) = self.handle_control_frame(&frame, server_cfg_store) {
                                                ping_sleep.as_mut().reset(tokio::time::Instant::now() + updated_ping);
                                            }
                                        }
                                        Some(FrameMethod::Data) => {
                                            self.dispatch_data_frame(frame, &mut assembler, &mut order, &ack_tx);
                                        }
                                        None => {
                                            warn!(method = frame.method, "ignoring feishu ws frame with unknown method");
                                        }
                                    }
                                }
                                Err(err) => {
                                    warn!(
                                        error = %self.redactor.redact(&err.to_string()),
                                        "failed to decode inbound pbbp2.Frame"
                                    );
                                }
                            }
                        }
                        Some(Ok(Message::Ping(data))) => {
                            liveness_deadline = None;
                            if let Err(err) = ws.send(Message::Pong(data)).await {
                                warn!(
                                    error = %self.redactor.redact(&err.to_string()),
                                    "failed to reply to websocket ping"
                                );
                                assembler.clear();
                                return SessionExit::Disconnected;
                            }
                        }
                        Some(Ok(Message::Pong(_))) => {
                            liveness_deadline = None;
                        }
                        Some(Ok(Message::Text(_))) => {
                            liveness_deadline = None;
                            debug!("ignoring unexpected text websocket message");
                        }
                        Some(Ok(Message::Frame(_))) => {
                            liveness_deadline = None;
                        }
                        Some(Ok(Message::Close(_))) => {
                            info!("feishu ws peer closed connection");
                            assembler.clear();
                            return SessionExit::Disconnected;
                        }
                        Some(Err(err)) => {
                            warn!(
                                error = %self.redactor.redact(&err.to_string()),
                                "feishu ws stream error"
                            );
                            assembler.clear();
                            return SessionExit::Disconnected;
                        }
                        None => {
                            info!("feishu ws stream ended");
                            assembler.clear();
                            return SessionExit::Disconnected;
                        }
                    }
                }
            }
        }
    }

    async fn send_ping<S>(
        &self,
        ws: &mut tokio_tungstenite::WebSocketStream<S>,
        service_id: i32,
    ) -> Result<(), tokio_tungstenite::tungstenite::Error>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let frame = Frame::new_ping(service_id);
        let bytes = frame.encode_to_bytes();
        ws.send(Message::Binary(bytes.into())).await?;
        trace!(service_id, "sent feishu ws control ping frame");
        Ok(())
    }

    fn handle_control_frame(
        &self,
        frame: &Frame,
        server_cfg_store: &Arc<RwLock<ServerClientConfig>>,
    ) -> Option<Duration> {
        let msg_type = frame.header(header_key::TYPE).unwrap_or("");
        if msg_type == message_type::PING {
            return None;
        }
        if msg_type != message_type::PONG {
            debug!(msg_type, "ignoring unknown feishu control frame type");
            return None;
        }
        let Some(payload) = frame.payload.as_deref() else {
            trace!("received feishu pong frame without config payload");
            return None;
        };
        if payload.is_empty() {
            return None;
        }
        match serde_json::from_slice::<ServerClientConfig>(payload) {
            Ok(updated) => {
                let next_ping = self.config.scale_server_secs(updated.ping_interval_secs);
                trace!(
                    ping_interval_secs = updated.ping_interval_secs,
                    reconnect_interval_secs = updated.reconnect_interval_secs,
                    reconnect_nonce_secs = updated.reconnect_nonce_secs,
                    reconnect_count = updated.reconnect_count,
                    "updated feishu ws client config from pong frame"
                );
                *server_cfg_store
                    .write()
                    .expect("server_cfg lock not poisoned") = updated;
                Some(next_ping)
            }
            Err(err) => {
                warn!(
                    error = %self.redactor.redact(&err.to_string()),
                    "invalid json in feishu pong payload"
                );
                None
            }
        }
    }

    /// Reassembles one data frame and starts handling the event it completes, off the read loop. Its
    /// ack is sent through `acks` when the handler is done, at the latest `ack_timeout` after now.
    fn dispatch_data_frame(
        &self,
        frame: Frame,
        assembler: &mut FragmentAssembler,
        order: &mut std::collections::HashMap<String, tokio::sync::oneshot::Receiver<()>>,
        acks: &tokio::sync::mpsc::Sender<Frame>,
    ) {
        let started = Instant::now();
        let Some(assembled) = self.assemble_data_frame(&frame, assembler) else {
            return;
        };
        let event = match FeishuEvent::from_json_bytes(&assembled) {
            Ok(ev) => ev,
            Err(err) => {
                warn!(
                    error = %self.redactor.redact(&err.to_string()),
                    "failed to parse feishu event json payload"
                );
                let ack = AckPayload::internal_error();
                if let Ok(f) = Frame::new_ack(&frame, started.elapsed().as_millis(), &ack) {
                    let _ = acks.try_send(f);
                }
                return;
            }
        };
        debug!(
            event_type = event.event_type(),
            event_id = %self.redactor.redact(event.event_id()),
            "dispatching feishu ws event"
        );
        // Same chat = same order as received; the chain link is made here, synchronously.
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        let prev = match &event {
            FeishuEvent::ImMessageReceiveV1 { event: e, .. } => {
                order.insert(e.message.chat_id.clone(), done_rx)
            }
            _ => None,
        };
        let handler = Arc::clone(&self.handler);
        let redactor = self.redactor.clone();
        let deadline = tokio::time::Instant::from_std(started) + self.config.ack_timeout;
        let ack_timeout = self.config.ack_timeout;
        let acks = acks.clone();
        tokio::spawn(async move {
            let handled = tokio::time::timeout_at(deadline, async {
                if let Some(prev) = prev {
                    // Err = the earlier one was dropped (timed out): it is over either way.
                    let _ = prev.await;
                }
                handler.handle(event).await
            })
            .await;
            drop(done_tx);
            let ack_payload = match handled {
                Ok(Ok(response_body)) => match AckPayload::ok(response_body.as_ref()) {
                    Ok(ack) => ack,
                    Err(err) => {
                        warn!(
                            error = %redactor.redact(&err.to_string()),
                            "failed to serialize feishu event handler ack body"
                        );
                        AckPayload::internal_error()
                    }
                },
                Ok(Err(err)) => {
                    warn!(
                        error = %redactor.redact(&err.to_string()),
                        "feishu event handler returned error"
                    );
                    AckPayload::internal_error()
                }
                Err(_) => {
                    warn!(
                        ack_timeout_ms = ack_timeout.as_millis() as u64,
                        "feishu event handler exceeded ack timeout; replying 500 to meet 3s gateway SLA"
                    );
                    AckPayload::internal_error()
                }
            };
            match Frame::new_ack(&frame, started.elapsed().as_millis(), &ack_payload) {
                // A closed channel = the session ended; that connection can't carry the ack anyway.
                Ok(ack_frame) => {
                    let _ = acks.send(ack_frame).await;
                }
                Err(err) => warn!(
                    error = %redactor.redact(&err.to_string()),
                    "failed to build feishu ack frame"
                ),
            }
        });
    }

    /// The complete payload once the last fragment of an event or card frame arrived.
    fn assemble_data_frame(
        &self,
        frame: &Frame,
        assembler: &mut FragmentAssembler,
    ) -> Option<Vec<u8>> {
        let msg_type = frame.header(header_key::TYPE).unwrap_or("");
        if msg_type != message_type::EVENT && msg_type != message_type::CARD {
            warn!(msg_type, "dropping unsupported feishu ws data frame type");
            return None;
        }

        let (sum, seq) = match (frame.header(header_key::SUM), frame.header(header_key::SEQ)) {
            (None, None) => (1usize, 0usize),
            (Some(sum_raw), Some(seq_raw)) => {
                match (sum_raw.parse::<usize>(), seq_raw.parse::<usize>()) {
                    (Ok(s), Ok(q)) => (s, q),
                    _ => {
                        warn!(
                            sum = sum_raw,
                            seq = seq_raw,
                            "invalid numeric sum/seq header on feishu ws data frame"
                        );
                        return None;
                    }
                }
            }
            _ => {
                warn!("partial sum/seq header pair on feishu ws data frame");
                return None;
            }
        };

        let meta = FragmentMeta {
            message_id: frame
                .header(header_key::MESSAGE_ID)
                .unwrap_or("")
                .to_owned(),
            trace_id: frame.header(header_key::TRACE_ID).map(str::to_owned),
            sum,
            seq,
        };
        let payload = frame.payload.clone().unwrap_or_default();

        match assembler.push(meta, payload, Instant::now(), &self.redactor) {
            Ok(Some(bytes)) => Some(bytes),
            Ok(None) => None,
            Err(err) => {
                warn!(
                    error = %self.redactor.redact(&err.to_string()),
                    "failed to reassemble feishu ws fragment"
                );
                None
            }
        }
    }
}

enum SessionExit {
    Shutdown,
    Disconnected,
}

async fn sleep_or_shutdown(delay: Duration, shutdown_rx: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        biased;
        changed = shutdown_rx.changed() => {
            !(changed.is_err() || *shutdown_rx.borrow())
        }
        _ = tokio::time::sleep(delay) => true,
    }
}
