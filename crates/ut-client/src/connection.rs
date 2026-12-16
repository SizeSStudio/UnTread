//! Connection state machine for `/api/v1` over loopback or `ut-relay` Noise NK (12 §5.1, §7.2 G5).
//!
//! Pure sans-IO state machine: emits [`ClientFrame`]s, consumes [`HubFrame`]s, enforces G5
//! `hub_id` binding (never silently falls back to another hub), and tolerates unknown future
//! server frame variants without crashing.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::warn;
use url::Url;
use ut_protocol::PROTOCOL_VERSION;
use ut_protocol::api::stream::{Beat, Delta, Durable, Snapshot};
use ut_protocol::api::types::{
    AuthChallenge, AuthProof, ChannelHello, DeviceId, DeviceRole, HandshakeRefusal, HubId,
    RefusalReason, Seq, VersionReport,
};
use ut_protocol::api::{
    ApiError, Bootstrap, ClientFrame, ErrorCode, HubFrame, Query, QueryResult, Reply, WriteAck,
    WriteResult,
};

use crate::HubProfileKind;

const BASE_BACKOFF_MS: u64 = 1_000;
const MAX_BACKOFF_MS: u64 = 30_000;
/// Default cap on consecutive unrecognized handshake refusal codes before escalating to terminal
/// `UpgradeRequired` so an outdated client never reconnect-loops forever (Round 4 #4).
pub const DEFAULT_MAX_CONSECUTIVE_UNKNOWN_REFUSALS: u32 = 5;

/// Transport endpoint for reaching a hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HubEndpoint {
    /// Local loopback WebSocket (`ws://127.0.0.1:<port>/...` or `ws://localhost:<port>/...`).
    Loopback { url: String },
    /// Noise NK WebSocket carrying encrypted envelopes (`wss://` relay, loopback `ws://`, or
    /// Tailscale direct `ws://`, 12 §0 D28).
    Relay {
        url: String,
        /// 32-byte X25519 responder static public key of the hub (trust anchor from pairing).
        hub_static_pub: [u8; 32],
    },
}

/// Errors validating an endpoint or advancing the connection state machine.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConnectionError {
    #[error("无效的连接地址：{0}")]
    InvalidUrl(String),
    #[error("非本机或 Tailscale 地址只允许 wss://：{0}")]
    InsecureRemoteUrl(String),
    #[error("本机直连只允许回环地址（127.0.0.1 / ::1 / localhost）：{0}")]
    NonLoopbackDirectUrl(String),
    #[error("挑战签名失败：{0}")]
    AuthSignFailed(String),
}

impl HubEndpoint {
    /// Validates scheme and host rules: `ws://` is permitted only on loopback or Tailscale
    /// addresses/MagicDNS FQDNs (`12 §0 D28`, always under Noise NK + Ed25519); public/LAN hosts
    /// must use `wss://`. Userinfo (`user@host`) is always rejected.
    pub fn validate(&self) -> Result<(), ConnectionError> {
        match self {
            Self::Loopback { url } => {
                let parsed =
                    Url::parse(url).map_err(|e| ConnectionError::InvalidUrl(e.to_string()))?;
                if !matches!(parsed.scheme(), "ws" | "wss")
                    || !parsed.username().is_empty()
                    || parsed.password().is_some()
                {
                    return Err(ConnectionError::InvalidUrl(url.clone()));
                }
                if !is_loopback_host(parsed.host_str()) {
                    return Err(ConnectionError::NonLoopbackDirectUrl(url.clone()));
                }
                Ok(())
            }
            Self::Relay { url, .. } => {
                let parsed =
                    Url::parse(url).map_err(|e| ConnectionError::InvalidUrl(e.to_string()))?;
                if !parsed.username().is_empty() || parsed.password().is_some() {
                    return Err(ConnectionError::InvalidUrl(url.clone()));
                }
                match parsed.scheme() {
                    "wss" => Ok(()),
                    "ws" if is_loopback_or_tailscale_host(parsed.host_str()) => Ok(()),
                    "ws" => Err(ConnectionError::InsecureRemoteUrl(url.clone())),
                    _ => Err(ConnectionError::InvalidUrl(url.clone())),
                }
            }
        }
    }

    /// Returns the underlying URL string.
    pub fn url(&self) -> &str {
        match self {
            Self::Loopback { url } | Self::Relay { url, .. } => url,
        }
    }
}

pub use ut_protocol::relay_deploy::dial::{
    is_loopback_host, is_loopback_or_tailscale_host, is_tailscale_host,
};

/// Persisted connection profile bound to one explicit `hub_id` (12 §7.2 G5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubProfile {
    pub hub_id: HubId,
    pub label: String,
    pub kind: HubProfileKind,
    pub endpoint: HubEndpoint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<DeviceId>,
}

/// Lifecycle state of the client ↔ hub connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    Disconnected {
        reason: Option<String>,
    },
    Connecting {
        attempt: u32,
    },
    Handshaking {
        expected_hub: HubId,
    },
    Bootstrapping {
        hub_id: HubId,
        device_id: DeviceId,
        role: DeviceRole,
    },
    Connected {
        hub_id: HubId,
        device_id: DeviceId,
        role: DeviceRole,
        last_seq: Seq,
    },
    Reconnecting {
        attempt: u32,
        next_backoff_ms: u64,
        reason: String,
    },
    /// Terminal refusal (wrong hub / upgrade required / device revoked / auth failed).
    /// Must never auto-reconnect or silently switch hubs (G5).
    Refused(HandshakeRefusal),
    /// Terminal unpaired state after the user explicitly unpaired this device.
    /// Must never auto-reconnect until the user pairs again.
    Unpaired {
        reason: String,
    },
}

impl ConnectionState {
    /// Returns `true` when bootstrapped and receiving live events.
    pub const fn is_connected(&self) -> bool {
        matches!(self, Self::Connected { .. })
    }

    /// Returns `true` when handshake was explicitly refused by hub or G5 guard.
    pub const fn is_refused(&self) -> bool {
        matches!(self, Self::Refused(_))
    }

    /// Returns `true` when this device has been explicitly unpaired from the hub.
    pub const fn is_unpaired(&self) -> bool {
        matches!(self, Self::Unpaired { .. })
    }

    /// Returns `true` when the connection is in a terminal state that must never auto-reconnect.
    pub const fn is_terminal(&self) -> bool {
        matches!(self, Self::Refused(_) | Self::Unpaired { .. })
    }

    /// Short human-readable status label (plain factual copy, no metaphors).
    pub fn status_label(&self) -> String {
        match self {
            Self::Disconnected { .. } => "未连接".to_owned(),
            Self::Connecting { .. } => "连接中".to_owned(),
            Self::Handshaking { .. } => "握手中".to_owned(),
            Self::Bootstrapping { .. } => "同步中".to_owned(),
            Self::Connected { .. } => "已连接".to_owned(),
            Self::Reconnecting { attempt, .. } => format!("重连中（第 {attempt} 次）"),
            Self::Refused(r) => match &r.reason {
                RefusalReason::WrongHub { .. } => "主不匹配".to_owned(),
                RefusalReason::UpgradeRequired { .. } => "需要升级".to_owned(),
                RefusalReason::DeviceRevoked => "设备已吊销".to_owned(),
                RefusalReason::AuthFailed => "认证失败".to_owned(),
            },
            Self::Unpaired { .. } => "已解除配对".to_owned(),
        }
    }
}

/// High-level events produced by [`ConnectionMachine::on_hub_frame`].
#[derive(Debug, Clone, PartialEq)]
pub enum ConnectionEvent {
    Bootstrapped(Box<Bootstrap>),
    Reply { id: u64, reply: Box<Reply> },
    Durable(Durable),
    Delta(Delta),
    Snapshot(Snapshot),
    Beat(Beat),
    Refused(HandshakeRefusal),
    ResetRequested,
}

/// Result of feeding one incoming [`HubFrame`] into [`ConnectionMachine`].
#[derive(Debug, Default)]
pub struct ConnectionStep {
    pub outgoing: Vec<ClientFrame>,
    pub events: Vec<ConnectionEvent>,
    /// True if the transport should immediately close the socket (e.g. G5 `WrongHub` refusal).
    pub should_close: bool,
}

/// Sans-IO connection state machine enforcing handshake, G5 `hub_id` binding, and cursor resync.
#[derive(Debug)]
pub struct ConnectionMachine {
    profile: HubProfile,
    version: VersionReport,
    state: ConnectionState,
    cursor: Option<Seq>,
    reconnect_attempt: u32,
    consecutive_unknown_refusals: u32,
    max_unknown_refusals: u32,
    next_req_id: u64,
    pending_bootstrap_id: Option<u64>,
    /// The Beat seq we last re-subscribed for (see the `Beat` arm of `on_hub_frame`).
    resubscribed_for: Option<Seq>,
}

impl ConnectionMachine {
    /// Creates a new state machine bound to `profile` (validated on connect).
    pub fn new(profile: HubProfile, version: VersionReport, initial_cursor: Option<Seq>) -> Self {
        Self::new_with_start_req_id(profile, version, initial_cursor, 1)
    }

    /// Creates a state machine starting request ids at `start_req_id` (>= 1) so restored
    /// sessions never collide with pre-restart wire request ids.
    pub fn new_with_start_req_id(
        profile: HubProfile,
        version: VersionReport,
        initial_cursor: Option<Seq>,
        start_req_id: u64,
    ) -> Self {
        Self {
            profile,
            version,
            state: ConnectionState::Disconnected { reason: None },
            cursor: initial_cursor,
            reconnect_attempt: 0,
            consecutive_unknown_refusals: 0,
            max_unknown_refusals: DEFAULT_MAX_CONSECUTIVE_UNKNOWN_REFUSALS,
            next_req_id: start_req_id.max(1),
            pending_bootstrap_id: None,
            resubscribed_for: None,
        }
    }

    /// Configures the consecutive unknown-refusal retry cap (>= 1) before escalating to terminal
    /// `UpgradeRequired` ("需要升级客户端").
    pub fn set_max_unknown_refusals(&mut self, max: u32) {
        self.max_unknown_refusals = max.max(1);
    }

    /// Returns the configured consecutive unknown-refusal cap.
    pub const fn max_unknown_refusals(&self) -> u32 {
        self.max_unknown_refusals
    }

    /// Returns the current consecutive unknown-refusal streak count.
    pub const fn consecutive_unknown_refusals(&self) -> u32 {
        self.consecutive_unknown_refusals
    }

    pub fn profile(&self) -> &HubProfile {
        &self.profile
    }

    pub fn state(&self) -> &ConnectionState {
        &self.state
    }

    pub fn cursor(&self) -> Option<Seq> {
        self.cursor
    }

    /// Allocates the next client-side request id for `Query` or `Write` frames.
    pub fn alloc_request_id(&mut self) -> u64 {
        let id = self.next_req_id;
        self.next_req_id += 1;
        id
    }

    /// Validates the endpoint and begins a connection attempt, returning the initial `Hello` frame.
    ///
    /// Refuses to start if the machine is in a terminal state (`Refused` or `Unpaired`) until
    /// the user explicitly switches or resets the profile (G5).
    pub fn begin_connect(&mut self) -> Result<Vec<ClientFrame>, ConnectionError> {
        self.profile.endpoint.validate()?;
        if self.state.is_terminal() {
            return Ok(Vec::new());
        }
        self.pending_bootstrap_id = None;
        self.state = ConnectionState::Handshaking {
            expected_hub: self.profile.hub_id.clone(),
        };
        Ok(vec![ClientFrame::Hello(ChannelHello {
            protocol: PROTOCOL_VERSION,
            version: self.version.clone(),
            expect_hub: Some(self.profile.hub_id.clone()),
        })])
    }

    /// Processes an incoming [`HubFrame`], returning frames to send and events to deliver.
    ///
    /// In terminal states (`Refused` / `Unpaired`), every incoming frame is dropped immediately
    /// without invoking `sign_challenge` and `should_close` is set to `true` (N9 / G5).
    pub fn on_hub_frame<F>(
        &mut self,
        frame: HubFrame,
        sign_challenge: F,
    ) -> Result<ConnectionStep, ConnectionError>
    where
        F: FnOnce(&AuthChallenge) -> Result<AuthProof, String>,
    {
        if self.state.is_terminal() {
            return Ok(ConnectionStep {
                outgoing: Vec::new(),
                events: Vec::new(),
                should_close: true,
            });
        }
        let mut step = ConnectionStep::default();
        match frame {
            HubFrame::Challenge(challenge) => {
                // G5 guard: verify the responder's claimed hub_id matches our pinned profile before signing.
                if challenge.hub_id != self.profile.hub_id {
                    let refusal = HandshakeRefusal {
                        reason: RefusalReason::WrongHub {
                            hub_id: challenge.hub_id.clone(),
                        },
                        message: format!(
                            "目标主标识不匹配（期望 {}，对方 {}）；已断开且不会自动切换",
                            self.profile.hub_id, challenge.hub_id
                        ),
                    };
                    self.state = ConnectionState::Refused(refusal.clone());
                    step.events.push(ConnectionEvent::Refused(refusal));
                    step.should_close = true;
                    return Ok(step);
                }
                let proof = sign_challenge(&challenge).map_err(ConnectionError::AuthSignFailed)?;
                step.outgoing.push(ClientFrame::Auth(proof));
            }
            HubFrame::Welcome(welcome) => {
                if welcome.hub.hub_id != self.profile.hub_id {
                    let refusal = HandshakeRefusal {
                        reason: RefusalReason::WrongHub {
                            hub_id: welcome.hub.hub_id.clone(),
                        },
                        message: format!(
                            "欢迎帧主标识不匹配（期望 {}，对方 {}）；已断开",
                            self.profile.hub_id, welcome.hub.hub_id
                        ),
                    };
                    self.state = ConnectionState::Refused(refusal.clone());
                    step.events.push(ConnectionEvent::Refused(refusal));
                    step.should_close = true;
                    return Ok(step);
                }
                self.profile.device_id = Some(welcome.device_id.clone());
                // The handshake was accepted: unknown refusals no longer count. The redial backoff is
                // reset only once Bootstrap succeeds: a hub that welcomes and then fails (undecodable
                // Bootstrap, drop) must not turn into a 1 Hz redial loop.
                self.consecutive_unknown_refusals = 0;
                self.state = ConnectionState::Bootstrapping {
                    hub_id: welcome.hub.hub_id,
                    device_id: welcome.device_id,
                    role: welcome.role,
                };
                let req_id = self.alloc_request_id();
                self.pending_bootstrap_id = Some(req_id);
                step.outgoing.push(ClientFrame::Query {
                    id: req_id,
                    query: Query::Bootstrap,
                });
            }
            HubFrame::Refused(refusal) => {
                self.pending_bootstrap_id = None;
                self.state = ConnectionState::Refused(refusal.clone());
                step.events.push(ConnectionEvent::Refused(refusal));
                step.should_close = true;
            }
            HubFrame::Reply { id, reply } => {
                if self.pending_bootstrap_id == Some(id) {
                    self.pending_bootstrap_id = None;
                    match *reply {
                        Reply::Ok {
                            result: QueryResult::Bootstrap(boot),
                        } => {
                            if boot.hub.hub_id != self.profile.hub_id {
                                let refusal = HandshakeRefusal {
                                    reason: RefusalReason::WrongHub {
                                        hub_id: boot.hub.hub_id.clone(),
                                    },
                                    message: format!(
                                        "Bootstrap 主标识不匹配（期望 {}，对方 {}）；已断开且不会自动切换",
                                        self.profile.hub_id, boot.hub.hub_id
                                    ),
                                };
                                self.state = ConnectionState::Refused(refusal.clone());
                                step.events.push(ConnectionEvent::Refused(refusal));
                                step.should_close = true;
                                return Ok(step);
                            }
                            let seq = boot.seq;
                            self.cursor = Some(seq);
                            self.reconnect_attempt = 0;
                            self.resubscribed_for = None;
                            if let ConnectionState::Bootstrapping {
                                hub_id,
                                device_id,
                                role,
                            } = self.state.clone()
                            {
                                self.state = ConnectionState::Connected {
                                    hub_id,
                                    device_id,
                                    role,
                                    last_seq: seq,
                                };
                            }
                            step.outgoing
                                .push(ClientFrame::Subscribe { after: Some(seq) });
                            step.events.push(ConnectionEvent::Bootstrapped(boot));
                        }
                        other => {
                            step.events.push(ConnectionEvent::Reply {
                                id,
                                reply: Box::new(other),
                            });
                        }
                    }
                } else {
                    step.events.push(ConnectionEvent::Reply { id, reply });
                }
            }
            HubFrame::Durable(durable) => {
                self.advance_cursor(durable.seq);
                step.events.push(ConnectionEvent::Durable(durable));
            }
            HubFrame::Delta(delta) => {
                step.events.push(ConnectionEvent::Delta(delta));
            }
            HubFrame::Snapshot(snapshot) => {
                step.events.push(ConnectionEvent::Snapshot(snapshot));
            }
            HubFrame::Beat(mut beat) => {
                // Relay contract (*Loss and reconciliation*): a Beat ahead of our cursor means events
                // were lost on the way. Subscribe again from our cursor instead of jumping over them.
                // If the next Beat still names the same seq after that replay, what remains above
                // our cursor isn't for us: catch up then.
                if let (true, Some(cur)) = (self.state.is_connected(), self.cursor)
                    && beat.seq > cur
                {
                    if self.resubscribed_for == Some(beat.seq) {
                        self.resubscribed_for = None;
                        self.advance_cursor(beat.seq);
                    } else {
                        self.resubscribed_for = Some(beat.seq);
                        step.outgoing
                            .push(ClientFrame::Subscribe { after: Some(cur) });
                    }
                }
                // Consumers only see the seq we actually hold (the write queue and cache key off it).
                if let Some(cur) = self.cursor {
                    beat.seq = beat.seq.min(cur);
                }
                step.events.push(ConnectionEvent::Beat(beat));
            }
            HubFrame::Reset => {
                // Cursor fell behind hub retention; re-bootstrap on the same hub.
                let req_id = self.alloc_request_id();
                self.pending_bootstrap_id = Some(req_id);
                if let ConnectionState::Connected {
                    hub_id,
                    device_id,
                    role,
                    ..
                } = self.state.clone()
                {
                    self.state = ConnectionState::Bootstrapping {
                        hub_id,
                        device_id,
                        role,
                    };
                }
                step.outgoing.push(ClientFrame::Query {
                    id: req_id,
                    query: Query::Bootstrap,
                });
                step.events.push(ConnectionEvent::ResetRequested);
            }
            HubFrame::PairResult(_) => {
                // Pairing responses are handled by the dedicated pairing flow.
            }
        }
        Ok(step)
    }

    /// Records a transport disconnect and returns the next reconnect delay, or `None` if terminal.
    pub fn on_disconnected(&mut self, reason: impl Into<String>) -> Option<Duration> {
        if self.state.is_terminal() {
            // Never auto-retry or switch hubs after an explicit refusal or unpair (G5).
            return None;
        }
        self.pending_bootstrap_id = None;
        self.reconnect_attempt = self.reconnect_attempt.saturating_add(1);
        let shift = (self.reconnect_attempt.saturating_sub(1)).min(5);
        let backoff_ms = (BASE_BACKOFF_MS.saturating_mul(1u64 << shift)).min(MAX_BACKOFF_MS);
        let reason = reason.into();
        self.state = ConnectionState::Reconnecting {
            attempt: self.reconnect_attempt,
            next_backoff_ms: backoff_ms,
            reason,
        };
        Some(Duration::from_millis(backoff_ms))
    }

    /// Handles a truly unrecognized future handshake refusal code as a retryable disconnect up to
    /// `max_unknown_refusals` consecutive times (default 5); once the cap is reached, transitions
    /// to terminal `Refused(UpgradeRequired)` prompting the user to upgrade the client (Round 4 #4).
    pub fn on_unknown_refusal(&mut self, code: &str, message: &str) -> Option<Duration> {
        if self.state.is_terminal() {
            return None;
        }
        self.consecutive_unknown_refusals = self.consecutive_unknown_refusals.saturating_add(1);
        if self.consecutive_unknown_refusals >= self.max_unknown_refusals {
            self.pending_bootstrap_id = None;
            let refusal = HandshakeRefusal {
                reason: RefusalReason::UpgradeRequired {
                    min_protocol: PROTOCOL_VERSION.saturating_add(1),
                    min_version: None,
                },
                message: format!(
                    "连续 {} 次收到主返回的未知拒绝原因（`{code}`：{message}），需要升级客户端",
                    self.consecutive_unknown_refusals
                ),
            };
            self.state = ConnectionState::Refused(refusal);
            return None;
        }
        self.on_disconnected(format!("连接被主拒绝（{code}）：{message}"))
    }

    /// Transitions the connection to a terminal `Unpaired` state so it never auto-reconnects.
    pub fn mark_unpaired(&mut self, reason: impl Into<String>) {
        self.pending_bootstrap_id = None;
        self.reconnect_attempt = 0;
        self.consecutive_unknown_refusals = 0;
        self.cursor = None;
        self.state = ConnectionState::Unpaired {
            reason: reason.into(),
        };
    }

    /// Explicitly clears a terminal refusal or switches to a user-chosen hub profile (G5).
    pub fn switch_profile(&mut self, profile: HubProfile, initial_cursor: Option<Seq>) {
        self.profile = profile;
        self.cursor = initial_cursor;
        self.reconnect_attempt = 0;
        self.consecutive_unknown_refusals = 0;
        self.pending_bootstrap_id = None;
        self.state = ConnectionState::Disconnected { reason: None };
    }

    /// The relay resumed the session: frames may have been lost both ways. Returns what to send to
    /// reconcile (`Subscribe` from our cursor when live, the `Bootstrap` query again while
    /// bootstrapping), or `None` when the handshake itself may have lost a frame and only a new
    /// session can recover.
    pub fn on_resumed(&mut self) -> Option<Vec<ClientFrame>> {
        match &self.state {
            ConnectionState::Connected { .. } => {
                self.resubscribed_for = None;
                Some(vec![ClientFrame::Subscribe { after: self.cursor }])
            }
            ConnectionState::Bootstrapping { .. } => Some(
                self.pending_bootstrap_id
                    .map(|id| {
                        vec![ClientFrame::Query {
                            id,
                            query: Query::Bootstrap,
                        }]
                    })
                    .unwrap_or_default(),
            ),
            ConnectionState::Connecting { .. } | ConnectionState::Handshaking { .. } => None,
            _ => Some(Vec::new()),
        }
    }

    fn advance_cursor(&mut self, seq: Seq) {
        let next = self.cursor.map_or(seq, |cur| cur.max(seq));
        self.cursor = Some(next);
        if let ConnectionState::Connected { last_seq, .. } = &mut self.state {
            *last_seq = next;
        }
    }
}

/// Forward-compatible wrapper for display enums so an older client renders unknown future
/// hub enum values as `"未知（<raw>）"` instead of failing deserialization or crashing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KnownOrUnknown<T> {
    Known(T),
    Unknown(String),
}

impl<T> KnownOrUnknown<T> {
    /// Formats a known variant with `known_label`, or falls back to `"未知（<raw>）"`.
    pub fn display_with(&self, known_label: impl FnOnce(&T) -> &'static str) -> String {
        match self {
            Self::Known(v) => known_label(v).to_owned(),
            Self::Unknown(raw) => format!("未知（{raw}）"),
        }
    }
}

impl<'de, T> Deserialize<'de> for KnownOrUnknown<T>
where
    T: serde::de::DeserializeOwned,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        if let Ok(known) = serde_json::from_value::<T>(value.clone()) {
            return Ok(Self::Known(known));
        }
        let raw = match value {
            serde_json::Value::String(s) => s,
            other => other.to_string(),
        };
        Ok(Self::Unknown(raw))
    }
}

impl<T: Serialize> Serialize for KnownOrUnknown<T> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Known(v) => v.serialize(serializer),
            Self::Unknown(raw) => serializer.serialize_str(raw),
        }
    }
}

/// Errors raised while decoding a raw [`HubFrame`] payload.
#[derive(Debug, Error)]
pub enum FrameDecodeError {
    #[error("JSON 解码失败：{0}")]
    Json(#[from] serde_json::Error),
    #[error("收到无法解码的 `{frame}` 帧，需要升级客户端以兼容新版主：{detail}")]
    UpgradeRequired { frame: String, detail: String },
    #[error("连接被主暂时拒绝（未知原因 `{code}`，将自动重连）：{message}")]
    UnknownRefusal { code: String, message: String },
}

/// Decodes a [`HubFrame`] from JSON bytes while tolerating forward-compatible schema evolution
/// (`v030/README.md`: hub may upgrade before older desktop clients).
///
/// - Unknown top-level `t` tags, unknown future `durable` entity/enum variants, and undecodable
///   ephemeral `delta`/`snapshot` frames are logged and skipped (`Ok(None)`).
/// - `beat`: filters unrecognized `status.components` entries and retries; if still undecodable,
///   preserves `seq` with `status: None` so cursor progression and liveness never break.
/// - `refused`: unknown future refusal codes return [`FrameDecodeError::UnknownRefusal`] so the
///   caller treats them as a retryable generic refusal rather than a terminal `AuthFailed`.
/// - `reply`:
///   - First filters undecodable elements out of `Bootstrap` / list arrays with a warning so the
///     client still connects and syncs all recognized entities.
///   - If a `Bootstrap` reply still fails to decode, returns [`FrameDecodeError::UpgradeRequired`]
///     (never swallowed).
///   - If a write reply carries `status: "written"` and a valid `seq` whose `result` variant is
///     unrecognized, treats it as `Reply::Written(WriteAck { seq, result: WriteResult::Done })`
///     so the client never reports failure and risks duplicate resends.
///   - If any other awaited `reply` carrying a numeric `id` fails to decode, synthesizes a generic
///     `Reply::Error` for that `id` so the caller fails cleanly instead of hanging forever.
/// - `welcome` / `challenge` / `pair_result` that fail to decode return
///   [`FrameDecodeError::UpgradeRequired`] prompting the user to upgrade the client.
/// - Malformed non-JSON or frames lacking a string `t` discriminator return [`FrameDecodeError::Json`].
pub fn decode_hub_frame_tolerant(raw: &[u8]) -> Result<Option<HubFrame>, FrameDecodeError> {
    match serde_json::from_slice::<HubFrame>(raw) {
        Ok(frame) => Ok(Some(frame)),
        Err(err) => {
            let mut value: serde_json::Value = serde_json::from_slice(raw)?;
            let Some(tag) = value
                .get("t")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
            else {
                return Err(FrameDecodeError::Json(err));
            };

            match tag.as_str() {
                "refused" => {
                    let reason_obj = value.get("reason");
                    let code_opt = reason_obj
                        .and_then(|r| r.get("code"))
                        .and_then(serde_json::Value::as_str);
                    let message = value
                        .get("message")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("连接被主拒绝（客户端版本较旧，无法完整解析拒绝详情）")
                        .to_owned();
                    // Round 4 #4: if `reason.code` is one of the known terminal refusal codes whose
                    // outer/inner fields failed strict deserialization, preserve its terminal
                    // `RefusalReason` instead of downgrading to a retryable `UnknownRefusal`.
                    match code_opt {
                        Some("wrong_hub") => {
                            let hub_id = reason_obj
                                .and_then(|r| r.get("hub_id"))
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("unknown")
                                .to_owned();
                            warn!(
                                code = "wrong_hub",
                                error = %err,
                                "malformed/evolved known refusal code preserved as terminal WrongHub"
                            );
                            Ok(Some(HubFrame::Refused(HandshakeRefusal {
                                reason: RefusalReason::WrongHub {
                                    hub_id: HubId(hub_id),
                                },
                                message,
                            })))
                        }
                        Some("upgrade_required") => {
                            let min_protocol = reason_obj
                                .and_then(|r| r.get("min_protocol"))
                                .and_then(serde_json::Value::as_u64)
                                .and_then(|n| u32::try_from(n).ok())
                                .unwrap_or_else(|| PROTOCOL_VERSION.saturating_add(1));
                            let min_version = reason_obj
                                .and_then(|r| r.get("min_version"))
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned);
                            warn!(
                                code = "upgrade_required",
                                error = %err,
                                "malformed/evolved known refusal code preserved as terminal UpgradeRequired"
                            );
                            Ok(Some(HubFrame::Refused(HandshakeRefusal {
                                reason: RefusalReason::UpgradeRequired {
                                    min_protocol,
                                    min_version,
                                },
                                message,
                            })))
                        }
                        Some("device_revoked") => {
                            warn!(
                                code = "device_revoked",
                                error = %err,
                                "malformed/evolved known refusal code preserved as terminal DeviceRevoked"
                            );
                            Ok(Some(HubFrame::Refused(HandshakeRefusal {
                                reason: RefusalReason::DeviceRevoked,
                                message,
                            })))
                        }
                        Some("auth_failed") => {
                            warn!(
                                code = "auth_failed",
                                error = %err,
                                "malformed/evolved known refusal code preserved as terminal AuthFailed"
                            );
                            Ok(Some(HubFrame::Refused(HandshakeRefusal {
                                reason: RefusalReason::AuthFailed,
                                message,
                            })))
                        }
                        other => {
                            let code = other.unwrap_or("unknown").to_owned();
                            warn!(
                                tag = tag.as_str(),
                                code = code.as_str(),
                                error = %err,
                                "unknown RefusalReason surfaced as retryable UnknownRefusal (not terminal AuthFailed)"
                            );
                            Err(FrameDecodeError::UnknownRefusal { code, message })
                        }
                    }
                }
                "welcome" | "challenge" | "pair_result" => Err(FrameDecodeError::UpgradeRequired {
                    frame: tag,
                    detail: err.to_string(),
                }),
                "reply" => {
                    if sanitize_reply_frame_lists(&mut value)
                        && let Ok(frame) = serde_json::from_value::<HubFrame>(value.clone())
                    {
                        return Ok(Some(frame));
                    }
                    let is_bootstrap = value
                        .get("reply")
                        .and_then(|r| r.get("result"))
                        .and_then(|res| res.get("q"))
                        .and_then(serde_json::Value::as_str)
                        == Some("bootstrap");
                    if is_bootstrap {
                        return Err(FrameDecodeError::UpgradeRequired {
                            frame: "bootstrap".to_owned(),
                            detail: err.to_string(),
                        });
                    }
                    if let Some(id) = value.get("id").and_then(serde_json::Value::as_u64) {
                        if let Some(reply_obj) = value.get("reply")
                            && reply_obj.get("status").and_then(serde_json::Value::as_str)
                                == Some("written")
                            && let Some(seq) =
                                reply_obj.get("seq").and_then(serde_json::Value::as_i64)
                        {
                            warn!(
                                id = id,
                                seq = seq,
                                error = %err,
                                "treating written reply with unrecognized future result as WriteResult::Done"
                            );
                            return Ok(Some(HubFrame::Reply {
                                id,
                                reply: Box::new(Reply::Written(WriteAck {
                                    seq,
                                    result: WriteResult::Done,
                                })),
                            }));
                        }
                        warn!(
                            id = id,
                            error = %err,
                            "synthesizing generic error reply for undecodable awaited reply frame"
                        );
                        return Ok(Some(HubFrame::Reply {
                            id,
                            reply: Box::new(Reply::Error(ApiError {
                                code: ErrorCode::Internal,
                                message: format!("收到无法解析的回执结果，需要升级客户端：{err}"),
                                latest: None,
                            })),
                        }));
                    }
                    Err(FrameDecodeError::UpgradeRequired {
                        frame: "reply".to_owned(),
                        detail: err.to_string(),
                    })
                }
                "durable" => {
                    warn!(
                        tag = tag.as_str(),
                        error = %err,
                        "skipping undecodable Durable frame (possible newer hub schema)"
                    );
                    Ok(None)
                }
                "beat" => {
                    use ut_protocol::api::views::ComponentStatus;
                    if let Some(status) = value
                        .get_mut("status")
                        .and_then(serde_json::Value::as_object_mut)
                        && filter_array_by_type::<ComponentStatus>(status, "components")
                        && let Ok(frame) = serde_json::from_value::<HubFrame>(value.clone())
                    {
                        return Ok(Some(frame));
                    }
                    if let Some(seq) = value.get("seq").and_then(serde_json::Value::as_i64) {
                        warn!(
                            seq = seq,
                            error = %err,
                            "falling back to seq-only Beat after undecodable status payload"
                        );
                        return Ok(Some(HubFrame::Beat(Beat { seq, status: None })));
                    }
                    Err(FrameDecodeError::Json(err))
                }
                "delta" | "snapshot" => {
                    warn!(
                        tag = tag.as_str(),
                        error = %err,
                        "skipping undecodable ephemeral Delta/Snapshot frame (subsequent snapshot will recover)"
                    );
                    Ok(None)
                }
                "reset" => Err(FrameDecodeError::UpgradeRequired {
                    frame: tag,
                    detail: err.to_string(),
                }),
                _ => {
                    warn!(
                        tag = tag.as_str(),
                        error = %err,
                        "skipping unknown top-level HubFrame tag (possible newer hub schema)"
                    );
                    Ok(None)
                }
            }
        }
    }
}

fn filter_array_by_type<T: serde::de::DeserializeOwned>(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> bool {
    let Some(arr) = obj.get_mut(field).and_then(serde_json::Value::as_array_mut) else {
        return false;
    };
    let before = arr.len();
    arr.retain(|item| match serde_json::from_value::<T>(item.clone()) {
        Ok(_) => true,
        Err(err) => {
            warn!(
                field = field,
                error = %err,
                "dropping unrecognized future item while decoding reply array"
            );
            false
        }
    });
    arr.len() != before
}

fn sanitize_reply_frame_lists(frame: &mut serde_json::Value) -> bool {
    use ut_protocol::api::views::{
        ApprovalView, ComponentStatus, DeviceView, NodeView, OutboxView, ProjectView, ReviewView,
        RunView, TaskView, ThreadView, TimelineItem, WaitingView,
    };

    let Some(result) = frame
        .get_mut("reply")
        .and_then(|r| r.get_mut("result"))
        .and_then(serde_json::Value::as_object_mut)
    else {
        return false;
    };

    let mut changed = false;
    let q_tag = result
        .get("q")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();

    match q_tag.as_str() {
        "bootstrap" => {
            changed |= filter_array_by_type::<ThreadView>(result, "threads");
            changed |= filter_array_by_type::<RunView>(result, "active_runs");
            changed |= filter_array_by_type::<ProjectView>(result, "projects");
            changed |= filter_array_by_type::<WaitingView>(result, "waiting");
            changed |= filter_array_by_type::<ApprovalView>(result, "approvals");
            changed |= filter_array_by_type::<OutboxView>(result, "outbox");
            changed |= filter_array_by_type::<TaskView>(result, "tasks");
            changed |= filter_array_by_type::<ReviewView>(result, "reviews");
            changed |= filter_array_by_type::<DeviceView>(result, "devices");
            changed |= filter_array_by_type::<NodeView>(result, "nodes");
            if let Some(status) = result
                .get_mut("status")
                .and_then(serde_json::Value::as_object_mut)
            {
                changed |= filter_array_by_type::<ComponentStatus>(status, "components");
            }
        }
        "thread_items" => {
            changed |= filter_array_by_type::<TimelineItem>(result, "items");
        }
        "thread_list" => {
            changed |= filter_array_by_type::<ThreadView>(result, "threads");
        }
        "approval_list" => {
            changed |= filter_array_by_type::<ApprovalView>(result, "approvals");
        }
        "outbox_list" => {
            changed |= filter_array_by_type::<OutboxView>(result, "outbox");
        }
        "task_list" => {
            changed |= filter_array_by_type::<TaskView>(result, "tasks");
        }
        "review_list" => {
            changed |= filter_array_by_type::<ReviewView>(result, "reviews");
        }
        _ => {}
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use ut_protocol::api::types::Component;
    use ut_protocol::api::views::WaitingKind;

    fn sample_version() -> VersionReport {
        VersionReport {
            component: Component::Desktop,
            version: "0.30.0".to_owned(),
            commit: "0000000".to_owned(),
            build_seq: None,
            built_at: None,
            target: Some("aarch64-apple-darwin".to_owned()),
            externals: Vec::new(),
        }
    }

    fn loopback_profile(hub_id: &str) -> HubProfile {
        HubProfile {
            hub_id: HubId::from(hub_id),
            label: "本机主".to_owned(),
            kind: HubProfileKind::LocalSelfHosted,
            endpoint: HubEndpoint::Loopback {
                url: "ws://127.0.0.1:7840/v1/api".to_owned(),
            },
            device_id: Some(DeviceId::from("dev-desktop-1")),
        }
    }

    #[test]
    fn endpoint_validation_enforces_loopback_and_wss() {
        assert!(
            HubEndpoint::Loopback {
                url: "ws://127.0.0.1:7840/v1/api".to_owned()
            }
            .validate()
            .is_ok()
        );
        assert!(matches!(
            HubEndpoint::Loopback {
                url: "ws://192.168.1.9:7840/v1/api".to_owned()
            }
            .validate(),
            Err(ConnectionError::NonLoopbackDirectUrl(_))
        ));
        assert!(
            HubEndpoint::Relay {
                url: "wss://relay.example.invalid/v1/channel/00".to_owned(),
                hub_static_pub: [1u8; 32],
            }
            .validate()
            .is_ok()
        );
        assert!(matches!(
            HubEndpoint::Relay {
                url: "ws://relay.example.invalid/v1/channel/00".to_owned(),
                hub_static_pub: [1u8; 32],
            }
            .validate(),
            Err(ConnectionError::InsecureRemoteUrl(_))
        ));
        assert!(
            HubEndpoint::Relay {
                url: "ws://127.0.0.1:7840/v1/channel/00".to_owned(),
                hub_static_pub: [1u8; 32],
            }
            .validate()
            .is_ok()
        );
        // Tailscale direct endpoints (Noise NK over ws://) are permitted on HubEndpoint::Relay.
        let ts_fqdn_url = format!("ws://hub-01.example.{}.{}:17860/v1/api", "ts", "net");
        for ok_ts in [
            "ws://100.64.0.10:17860/v1/api",
            "ws://[fd7a:115c:a1e0::1]:17860/v1/api",
            ts_fqdn_url.as_str(),
        ] {
            assert!(
                HubEndpoint::Relay {
                    url: ok_ts.to_owned(),
                    hub_static_pub: [1u8; 32],
                }
                .validate()
                .is_ok(),
                "expected valid Tailscale endpoint: {ok_ts}"
            );
        }
        // HubEndpoint::Loopback remains strictly loopback-only even for Tailscale IPs.
        assert!(matches!(
            HubEndpoint::Loopback {
                url: "ws://100.64.0.10:17860/v1/api".to_owned()
            }
            .validate(),
            Err(ConnectionError::NonLoopbackDirectUrl(_))
        ));
        // LAN, non-Tailscale CGNAT neighbors, Quad100 VIP, spoofed .ts.net and userinfo must fail.
        for bad_remote in [
            "ws://192.168.1.9:17860/v1/api",
            "ws://100.63.255.255:17860/v1/api",
            "ws://100.100.100.100:17860/v1/api",
            "ws://100.128.0.1:17860/v1/api",
            "ws://evil-ts.net:17860/v1/api",
            "ws://onlytwo.ts.net:17860/v1/api",
        ] {
            assert!(
                matches!(
                    HubEndpoint::Relay {
                        url: bad_remote.to_owned(),
                        hub_static_pub: [1u8; 32],
                    }
                    .validate(),
                    Err(ConnectionError::InsecureRemoteUrl(_))
                ),
                "must reject insecure ws:// {bad_remote}"
            );
        }
        let spoof_userinfo = format!("ws://100.64.0.10{}evil.invalid:17860/v1/api", '@');
        assert!(matches!(
            HubEndpoint::Relay {
                url: spoof_userinfo,
                hub_static_pub: [1u8; 32],
            }
            .validate(),
            Err(ConnectionError::InvalidUrl(_))
        ));
        let ts_userinfo = format!("ws://user{}100.64.0.10:17860/v1/api", '@');
        assert!(matches!(
            HubEndpoint::Relay {
                url: ts_userinfo,
                hub_static_pub: [1u8; 32],
            }
            .validate(),
            Err(ConnectionError::InvalidUrl(_))
        ));
    }

    #[test]
    fn wrong_hub_challenge_refuses_and_blocks_auto_reconnect_g5() {
        let mut sm = ConnectionMachine::new(
            loopback_profile("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            sample_version(),
            None,
        );
        let hello = sm.begin_connect().expect("begin");
        assert_eq!(hello.len(), 1);

        let step = sm
            .on_hub_frame(
                HubFrame::Challenge(AuthChallenge {
                    hub_id: HubId::from("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
                    nonce: "AAAA".to_owned(),
                }),
                |_| panic!("must not sign challenge from wrong hub"),
            )
            .expect("step");

        assert!(step.should_close);
        assert!(step.outgoing.is_empty());
        assert!(matches!(
            sm.state(),
            ConnectionState::Refused(HandshakeRefusal {
                reason: RefusalReason::WrongHub { hub_id },
                ..
            }) if hub_id.0 == "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        ));
        // Auto-reconnect must stay disabled after G5 refusal.
        assert!(sm.on_disconnected("socket closed").is_none());
        assert!(sm.begin_connect().expect("refused noop").is_empty());
    }

    /// Wiring ④ M3: a Welcome alone doesn't reset the redial backoff (only a good Bootstrap does).
    #[test]
    fn welcome_without_bootstrap_keeps_backing_off() {
        let hub_id = HubId::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let mut sm = ConnectionMachine::new(loopback_profile(&hub_id.0), sample_version(), None);
        let first = sm.on_disconnected("drop").expect("retry");
        let second = sm.on_disconnected("drop").expect("retry");
        assert!(second > first);
        let _ = sm.begin_connect().expect("begin");
        let _ = sm
            .on_hub_frame(
                HubFrame::Welcome(ut_protocol::api::Welcome {
                    hub: ut_protocol::api::views::HubInfo {
                        hub_id: hub_id.clone(),
                        protocol: PROTOCOL_VERSION,
                        version: sample_version(),
                    },
                    device_id: DeviceId::from("dev-1"),
                    role: DeviceRole::Client,
                }),
                |_| unreachable!(),
            )
            .expect("welcome");
        let third = sm.on_disconnected("bootstrap failed").expect("retry");
        assert!(third > second, "{third:?} after {second:?}");
    }

    #[test]
    fn reconnect_backoff_caps_at_thirty_seconds() {
        let mut sm = ConnectionMachine::new(
            loopback_profile("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            sample_version(),
            None,
        );
        let delays: Vec<u64> = (0..8)
            .map(|_| sm.on_disconnected("eof").expect("backoff").as_millis() as u64)
            .collect();
        assert_eq!(
            delays,
            vec![1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000]
        );
    }

    #[test]
    fn tolerant_decoder_skips_unknown_top_level_and_known_tag_future_inner_variants() {
        // 1. Unknown top-level frame tag -> skipped cleanly.
        let future_json = br#"{"t":"future_metrics_v2","value":42}"#;
        let decoded = decode_hub_frame_tolerant(future_json).expect("should skip unknown tag");
        assert!(decoded.is_none());

        // 2. Known `t: "durable"` carrying an unknown future entity variant -> logged & skipped.
        let future_durable = br#"{"t":"durable","seq":99,"ts":1765000000,"change":{"op":"upsert","data":{"entity":"future_widget","id":"w1"}}}"#;
        assert_eq!(
            decode_hub_frame_tolerant(future_durable).expect("should skip future durable"),
            None
        );

        // 3. Known `t: "durable"` with known entity `"waiting"` but unknown future `kind` -> skipped.
        let future_waiting = br#"{"t":"durable","seq":100,"ts":1765000000,"change":{"op":"upsert","data":{"entity":"waiting","id":"w_new","kind":"future_kind","title":"future","target":{"entity":"approval","id":"a1"},"since":1,"rank":10}}}"#;
        assert_eq!(
            decode_hub_frame_tolerant(future_waiting).expect("should skip future waiting kind"),
            None
        );

        // 4. Known `t: "reply"` with Bootstrap containing one unknown future waiting item alongside
        //    valid items -> filters out the unknown item so older clients still connect cleanly!
        let mut fake = crate::fake_hub::FakeHub::demo();
        let reply_frame = fake
            .handle_frame(ClientFrame::Query {
                id: 1,
                query: Query::Bootstrap,
            })
            .into_iter()
            .next()
            .expect("bootstrap reply");
        let mut val = serde_json::to_value(&reply_frame).expect("to_value");
        val["reply"]["result"]["waiting"]
            .as_array_mut()
            .expect("waiting array")
            .push(serde_json::json!({
                "id": "future:1",
                "kind": "future_alert_v2",
                "title": "新版本提醒",
                "target": { "entity": "approval", "id": "x" },
                "since": 1,
                "rank": 1
            }));
        let bytes = serde_json::to_vec(&val).expect("to_vec");
        let decoded_boot = decode_hub_frame_tolerant(&bytes)
            .expect("bootstrap with future waiting item must still decode")
            .expect("must not drop bootstrap");
        match decoded_boot {
            HubFrame::Reply { id: 1, reply } => match *reply {
                Reply::Ok {
                    result: QueryResult::Bootstrap(boot),
                } => {
                    assert_eq!(boot.waiting.len(), 5);
                    assert!(boot.waiting.iter().all(|w| w.id != "future:1"));
                }
                other => panic!("unexpected reply: {other:?}"),
            },
            other => panic!("unexpected frame: {other:?}"),
        }

        // 5. Known `t: "refused"` with an unknown future refusal code returns retryable UnknownRefusal
        //    (NOT mapped into terminal AuthFailed!).
        let future_refused =
            r#"{"t":"refused","reason":{"code":"future_policy_block"},"message":"需要新策略"}"#
                .as_bytes();
        let refused_err = decode_hub_frame_tolerant(future_refused)
            .expect_err("unknown refusal code must return UnknownRefusal");
        assert!(matches!(
            refused_err,
            FrameDecodeError::UnknownRefusal { ref code, ref message }
                if code == "future_policy_block" && message == "需要新策略"
        ));
        let mut sm = ConnectionMachine::new(
            loopback_profile("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            sample_version(),
            None,
        );
        assert!(
            sm.on_unknown_refusal("future_policy_block", "需要新策略")
                .is_some()
        );
        assert!(!sm.state().is_terminal());
        assert!(matches!(
            sm.state(),
            ConnectionState::Reconnecting { reason, .. }
                if reason.contains("future_policy_block") && reason.contains("需要新策略")
        ));

        // 6. Corrupt non-JSON still returns an error.
        assert!(decode_hub_frame_tolerant(b"{not-json").is_err());

        // 7. KnownOrUnknown display fallback parses future enum strings cleanly.
        let known: KnownOrUnknown<WaitingKind> =
            serde_json::from_str(r#""approval""#).expect("known");
        assert_eq!(known, KnownOrUnknown::Known(WaitingKind::Approval));
        let unknown: KnownOrUnknown<WaitingKind> =
            serde_json::from_str(r#""future_alert_v2""#).expect("unknown");
        assert_eq!(unknown.display_with(|_| "已知"), "未知（future_alert_v2）");

        let reset_json = br#"{"t":"reset"}"#;
        let decoded = decode_hub_frame_tolerant(reset_json).expect("reset decodes");
        assert_eq!(decoded, Some(HubFrame::Reset));
    }

    /// Regression N5 + Round 3 #10: awaited frames (`reply`, `welcome`, `challenge`, `bootstrap`)
    /// MUST NEVER be silently swallowed; written replies carrying `status: written` + `seq` with
    /// an unrecognized future result treat the write as succeeded to prevent duplicate resends.
    #[test]
    fn tolerant_decoder_never_swallows_awaited_write_replies_or_handshake_frames_n5() {
        // 1a. Undecodable written reply carrying status=written & seq -> WriteResult::Done (no duplicate resend).
        let future_write_reply = br#"{"t":"reply","id":77,"reply":{"status":"written","seq":12,"result":{"kind":"future_write_result_v2","extra":1}}}"#;
        let decoded = decode_hub_frame_tolerant(future_write_reply)
            .expect("written reply with unknown result must still succeed")
            .expect("must not swallow write reply");
        match decoded {
            HubFrame::Reply { id: 77, reply } => match *reply {
                Reply::Written(WriteAck {
                    seq: 12,
                    result: WriteResult::Done,
                }) => {}
                other => panic!("expected synthetic Reply::Written(Done), got {other:?}"),
            },
            other => panic!("expected HubFrame::Reply, got {other:?}"),
        }

        // 1b. Non-written undecodable reply carrying numeric `id` synthesizes generic Reply::Error.
        let future_query_reply = br#"{"t":"reply","id":78,"reply":{"status":"ok","result":{"q":"future_query_v2","extra":1}}}"#;
        let decoded_q = decode_hub_frame_tolerant(future_query_reply)
            .expect("undecodable query reply with id must synthesize error")
            .expect("must not swallow query reply");
        match decoded_q {
            HubFrame::Reply { id: 78, reply } => match *reply {
                Reply::Error(err) => {
                    assert_eq!(err.code, ErrorCode::Internal);
                    assert!(err.message.contains("需要升级客户端"));
                }
                other => panic!("expected synthetic Reply::Error, got {other:?}"),
            },
            other => panic!("expected HubFrame::Reply, got {other:?}"),
        }

        // 2. Undecodable `welcome`, `challenge`, and incompatible `bootstrap` return UpgradeRequired.
        let bad_welcome = br#"{"t":"welcome","hub":{"id":"a"},"role":"future_role"}"#;
        let err_welcome = decode_hub_frame_tolerant(bad_welcome).expect_err("welcome must error");
        assert!(matches!(
            err_welcome,
            FrameDecodeError::UpgradeRequired { ref frame, .. } if frame == "welcome"
        ));
        assert!(err_welcome.to_string().contains("需要升级客户端"));

        let bad_challenge = br#"{"t":"challenge","hub_id":123}"#;
        let err_challenge =
            decode_hub_frame_tolerant(bad_challenge).expect_err("challenge must error");
        assert!(matches!(
            err_challenge,
            FrameDecodeError::UpgradeRequired { ref frame, .. } if frame == "challenge"
        ));
        assert!(err_challenge.to_string().contains("需要升级客户端"));

        let bad_bootstrap =
            br#"{"t":"reply","id":1,"reply":{"status":"ok","result":{"q":"bootstrap","seq":"bad"}}}"#;
        let err_boot = decode_hub_frame_tolerant(bad_bootstrap).expect_err("bootstrap must error");
        assert!(matches!(
            err_boot,
            FrameDecodeError::UpgradeRequired { ref frame, .. } if frame == "bootstrap"
        ));
        assert!(err_boot.to_string().contains("需要升级客户端"));
    }

    /// Regression Round 3 #4: `beat` carrying a new future `ComponentState` MUST filter unknown
    /// components and keep valid ones (or fall back to seq-only Beat), never returning UpgradeRequired;
    /// undecodable `delta` and `snapshot` frames are skipped cleanly.
    #[test]
    fn beat_with_unknown_component_state_filters_or_keeps_seq_and_skips_bad_delta_snapshot() {
        // 1. Beat with one valid component and one unknown ComponentState -> filters unknown, keeps valid + seq.
        let beat_future_comp = br#"{
            "t": "beat",
            "seq": 55,
            "status": {
                "components": [
                    {"name": "ut-hub", "state": "ok", "detail": "healthy", "version": "0.30.0"},
                    {"name": "feishu-v2", "state": "warming_up", "detail": "new state"}
                ],
                "waiting": 3
            }
        }"#;
        let decoded = decode_hub_frame_tolerant(beat_future_comp)
            .expect("beat with future ComponentState must not fail")
            .expect("beat must not be dropped");
        match decoded {
            HubFrame::Beat(beat) => {
                assert_eq!(beat.seq, 55);
                let status = beat.status.expect("status preserved");
                assert_eq!(status.components.len(), 1);
                assert_eq!(status.components[0].name, "ut-hub");
            }
            other => panic!("expected HubFrame::Beat, got {other:?}"),
        }

        // 2. Beat whose `status` has a completely incompatible future shape -> falls back to seq-only Beat.
        let beat_bad_status = br#"{"t":"beat","seq":56,"status":{"components":"map_v2"}}"#;
        let decoded_seq = decode_hub_frame_tolerant(beat_bad_status)
            .expect("beat with incompatible status must fall back to seq")
            .expect("beat must not be dropped");
        assert_eq!(
            decoded_seq,
            HubFrame::Beat(Beat {
                seq: 56,
                status: None
            })
        );

        // 3. Undecodable ephemeral `delta` and `snapshot` frames skip cleanly (never UpgradeRequired).
        let bad_delta = br#"{"t":"delta","run":"r1","item":"i1","chunk_seq":"v2","text":"x"}"#;
        assert_eq!(
            decode_hub_frame_tolerant(bad_delta).expect("bad delta skips"),
            None
        );
        let bad_snapshot = br#"{"t":"snapshot","run":"r1","item":"i1","chunk_seq":"v2"}"#;
        assert_eq!(
            decode_hub_frame_tolerant(bad_snapshot).expect("bad snapshot skips"),
            None
        );
    }

    /// Regression Round 3 #1 (N9): terminal states (`Unpaired` and `Refused`) MUST drop all
    /// incoming frames (including handshake `Challenge` / `Welcome`), set `should_close = true`,
    /// never invoke `sign_challenge`, and never transition back to connected/bootstrapping.
    #[test]
    fn terminal_state_drops_all_frames_sets_should_close_and_never_signs_challenge() {
        let hub_id = HubId::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let mut sm = ConnectionMachine::new(loopback_profile(&hub_id.0), sample_version(), None);
        let _ = sm.begin_connect().expect("begin");
        sm.mark_unpaired("用户已解除配对");

        let step = sm
            .on_hub_frame(
                HubFrame::Challenge(AuthChallenge {
                    hub_id: hub_id.clone(),
                    nonce: "AAAA".to_owned(),
                }),
                |_| panic!("must NEVER sign challenge once terminal"),
            )
            .expect("drop cleanly");
        assert!(step.should_close);
        assert!(step.outgoing.is_empty());
        assert!(step.events.is_empty());
        assert!(sm.state().is_unpaired());

        let step2 = sm
            .on_hub_frame(
                HubFrame::Welcome(ut_protocol::api::Welcome {
                    hub: ut_protocol::api::views::HubInfo {
                        hub_id: hub_id.clone(),
                        protocol: PROTOCOL_VERSION,
                        version: sample_version(),
                    },
                    device_id: DeviceId::from("dev-1"),
                    role: DeviceRole::Client,
                }),
                |_| panic!("must NEVER sign"),
            )
            .expect("drop cleanly");
        assert!(step2.should_close);
        assert!(step2.outgoing.is_empty());
        assert!(step2.events.is_empty());
        assert!(sm.state().is_unpaired());
    }

    /// Regression Round 4 #4: known refusal codes whose payload fails strict decoding MUST still
    /// become their respective terminal `HubFrame::Refused` (never retryable `UnknownRefusal`);
    /// truly unknown codes retry up to `max_unknown_refusals - 1` times then escalate to terminal
    /// `UpgradeRequired` ("需要升级客户端"), and a successful `Welcome` resets the counter.
    #[test]
    fn known_refusal_decode_failure_stays_terminal_and_unknown_refusal_caps_to_upgrade_required() {
        // 1. Known refusal codes with malformed/evolved fields decode to their terminal RefusalReason.
        type RefusalCase<'a> = (&'a [u8], fn(&RefusalReason) -> bool);
        let cases: &[RefusalCase<'_>] = &[
            (
                r#"{"t":"refused","reason":{"code":"wrong_hub"},"message":"连错主"}"#.as_bytes(),
                |r| matches!(r, RefusalReason::WrongHub { .. }),
            ),
            (
                r#"{"t":"refused","reason":{"code":"upgrade_required","min_protocol":"v2"},"message":"请升级"}"#.as_bytes(),
                |r| matches!(r, RefusalReason::UpgradeRequired { .. }),
            ),
            (
                br#"{"t":"refused","reason":{"code":"device_revoked"}}"#,
                |r| matches!(r, RefusalReason::DeviceRevoked),
            ),
            (
                br#"{"t":"refused","reason":{"code":"auth_failed"},"message":null}"#,
                |r| matches!(r, RefusalReason::AuthFailed),
            ),
        ];
        for (raw, check) in cases {
            let frame = decode_hub_frame_tolerant(raw)
                .expect("known refusal code must not return UnknownRefusal")
                .expect("must not drop refused frame");
            match frame {
                HubFrame::Refused(refusal) => {
                    assert!(
                        check(&refusal.reason),
                        "unexpected refusal reason: {:?}",
                        refusal.reason
                    );
                    let mut sm = ConnectionMachine::new(
                        loopback_profile("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
                        sample_version(),
                        None,
                    );
                    let step = sm
                        .on_hub_frame(HubFrame::Refused(refusal), |_| unreachable!())
                        .expect("apply refusal");
                    assert!(step.should_close);
                    assert!(sm.state().is_terminal());
                }
                other => panic!("expected HubFrame::Refused, got {other:?}"),
            }
        }

        // 2. Truly unknown code retries N-1 times, then escalates to terminal UpgradeRequired on Nth.
        let hub_id = HubId::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let mut sm = ConnectionMachine::new(loopback_profile(&hub_id.0), sample_version(), None);
        assert_eq!(
            sm.max_unknown_refusals(),
            DEFAULT_MAX_CONSECUTIVE_UNKNOWN_REFUSALS
        );
        sm.set_max_unknown_refusals(3);

        assert!(sm.on_unknown_refusal("future_gate", "暂不可用").is_some());
        assert_eq!(sm.consecutive_unknown_refusals(), 1);
        assert!(!sm.state().is_terminal());

        // A successful Welcome resets the consecutive counter.
        let _ = sm.begin_connect().expect("begin");
        let _ = sm
            .on_hub_frame(
                HubFrame::Welcome(ut_protocol::api::Welcome {
                    hub: ut_protocol::api::views::HubInfo {
                        hub_id: hub_id.clone(),
                        protocol: PROTOCOL_VERSION,
                        version: sample_version(),
                    },
                    device_id: DeviceId::from("dev-1"),
                    role: DeviceRole::Client,
                }),
                |_| unreachable!(),
            )
            .expect("welcome");
        assert_eq!(sm.consecutive_unknown_refusals(), 0);

        // Now hit 3 consecutive unknown refusals -> 1st & 2nd retry, 3rd escalates to terminal UpgradeRequired.
        assert!(sm.on_unknown_refusal("future_gate", "暂不可用").is_some());
        assert!(sm.on_unknown_refusal("future_gate", "暂不可用").is_some());
        assert!(!sm.state().is_terminal());
        assert!(sm.on_unknown_refusal("future_gate", "暂不可用").is_none());
        assert!(sm.state().is_terminal());
        match sm.state() {
            ConnectionState::Refused(r) => {
                assert!(matches!(r.reason, RefusalReason::UpgradeRequired { .. }));
                assert!(
                    r.message.contains("需要升级客户端"),
                    "expected upgrade prompt, got: {}",
                    r.message
                );
            }
            other => panic!("expected terminal Refused(UpgradeRequired), got {other:?}"),
        }
        // Further calls while terminal stay None.
        assert!(sm.on_unknown_refusal("future_gate", "暂不可用").is_none());
    }
}
