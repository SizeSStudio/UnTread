//! `/api/v1` server and event stream (§触6.4, §触6.7; types in `ut_protocol::api`).
//!
//! - **Two entries, one session driver.** Loopback ([`loopback`]: a WebSocket on 127.0.0.1, one
//!   connection = one session) and the relay ([`relay`]: the hub's single `/v1/hub` link, sessions
//!   multiplexed by `channel_id`). Both carry the same Noise NK envelopes into [`session`], so the
//!   handshake, device auth and frame handling exist once.
//! - **Auth.** Noise NK proves the hub to the device (the pairing code carries `hub.key`'s public half);
//!   the device proves itself by signing [`auth_transcript`](ut_protocol::api::types::auth_transcript),
//!   which binds the Noise handshake hash. The hub stores only device public keys.
//! - **Writes** are idempotent per `(device, client_op_id)` through `client_ops`, in the same transaction
//!   as the change. **Events** replay `change_log` after the client's cursor, then follow
//!   [`Store::subscribe_seq`](crate::store::Store::subscribe_seq); views are read at send time.
//! - Node devices authenticate here too and are handed to a [`NodeEntry`] (the `/node/v1` side).

pub mod keys;
pub mod link;
pub mod loopback;
pub mod relay;
pub mod views;

pub(crate) mod blobs;
mod devices;
mod query;
mod session;
mod stream;
pub(crate) mod write;

#[cfg(test)]
mod tests;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::{broadcast, mpsc};
use ut_protocol::api::stream::Delta;
use ut_protocol::api::types::{
    AgentSpec, ClientOpId, Component, DeviceId, DeviceRole, LaneId, RoleName, RunId, SecretToken,
    VersionReport,
};
use ut_protocol::api::views::{ComponentState, ComponentStatus, EntityView, HubInfo, HubStatus};
use ut_protocol::api::{ApiError, Command, ErrorCode, WriteResult};
use ut_protocol::node::{HubToNode, NodeFrame, NodeHello};

use crate::config::roles::RolesHandle;
use crate::kb::KbRouter;
use crate::lane::Lanes;
use crate::node::{OneShotError, OneShotReply};
use crate::store::{Store, StoreError, WriteTx};

pub use devices::{INVITE_TTL_MS, device_id_for};
pub use keys::{HubKeys, derive_hub_id};
pub use views::NodeLive;

/// Beat interval (§触6.4: 20 s, carries the newest `seq`).
pub const BEAT: Duration = Duration::from_secs(20);

/// An authenticated node connection, handed to [`NodeEntry::serve`]. The entry sends the `Welcome`
/// itself (it knows the seat and its epoch).
pub struct NodeConn {
    pub device: DeviceId,
    pub hello: NodeHello,
    /// Frames from the node, in order. Closed when the transport drops.
    pub frames: mpsc::Receiver<NodeFrame>,
    /// Frames to the node. Dropping every clone closes the session.
    pub out: mpsc::Sender<HubToNode>,
    /// Fires when the relay may have lost frames in either direction (peer resumed, link
    /// re-registered): the entry re-sends what the node needs to catch up (`last_event_seq`).
    pub resync: mpsc::Receiver<()>,
}

/// The `/node/v1` side, plugged into the shared entries. The default refuses nodes.
pub trait NodeEntry: Send + Sync + 'static {
    /// Owns the connection until the returned future ends.
    fn serve(&self, conn: NodeConn) -> Pin<Box<dyn Future<Output = ()> + Send>>;

    /// What only memory knows about a node (online, sessions, last heartbeat).
    fn live(&self, _device: &DeviceId) -> NodeLive {
        NodeLive::default()
    }

    /// Owner pressed stop (`RunStop`): cancel the run on its node. `false` = no node holds it.
    fn stop_run(&self, _run: &RunId) -> bool {
        false
    }

    /// The device was removed: drop its link now.
    fn kick(&self, _device: &DeviceId) {}

    /// A node holds a live session for `lane`: `Some(busy)`; `None` = no session anywhere.
    fn lane_session_busy(&self, _lane: &LaneId) -> Option<bool> {
        None
    }

    /// Ask the node holding `lane`'s session to compact it. `false` = no session or the node is gone.
    fn compact_lane(&self, _lane: &LaneId, _instructions: Option<String>) -> bool {
        false
    }

    /// Ask the node holding `lane`'s live session to release its agent process (e.g. before rewind
    /// or native CLI handoff).
    fn release_lane(&self, _lane: &LaneId) -> bool {
        false
    }

    /// Ask a node to restore a working directory to a local `refs/ut/snap/...` snapshot.
    fn restore_snapshot(
        &self,
        _node: Option<DeviceId>,
        _path: String,
        _lane: LaneId,
        _snapshot_ref: String,
        _timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send>> {
        Box::pin(async { Err("当前主端未连接节点".to_owned()) })
    }

    /// Ask connected node(s) for read-only redacted summaries of local native CLI sessions.
    fn list_external_sessions(
        &self,
        _node: Option<DeviceId>,
        _agent: Option<ut_protocol::api::types::AgentId>,
        _cwd: Option<String>,
        _limit: Option<u32>,
        _timeout: Duration,
    ) -> Pin<
        Box<
            dyn Future<
                    Output = Result<Vec<ut_protocol::api::views::ExternalSessionSummary>, String>,
                > + Send,
        >,
    > {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Runs a light-role one-shot prompt on the best online node (used by `OutboxAiRevise`).
    fn one_shot(
        &self,
        _role: RoleName,
        agent: AgentSpec,
        _prompt: String,
        _timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<OneShotReply, OneShotError>> + Send>> {
        Box::pin(async move { Err(OneShotError::NoNode(agent.agent.0)) })
    }

    /// Asks a connected node to compute the live git diff of a lane's working directory.
    fn git_diff(
        &self,
        _node: Option<DeviceId>,
        _req: ut_protocol::node::DiffRequest,
        _timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Option<ut_protocol::api::views::DiffPayload>> + Send>> {
        Box::pin(async { None })
    }

    /// Returns `(current_chunk_seq, pending_unflushed_text)` for an active streaming item row,
    /// so reconnecting clients receive an accurate `Snapshot` without dropping subsequent `Delta`s.
    fn stream_snapshot_state(&self, _run: &RunId, _item_row_id: &str) -> Option<(u32, String)> {
        None
    }
}

/// Refuses every node (`/api/v1` alone, tests).
#[derive(Debug, Default)]
pub struct NoNodes;

impl NodeEntry for NoNodes {
    fn serve(&self, conn: NodeConn) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async move {
            let _ = conn
                .out
                .send(HubToNode::Refused(
                    ut_protocol::api::types::HandshakeRefusal {
                        reason: ut_protocol::api::types::RefusalReason::AuthFailed,
                        message: "this hub does not accept nodes".into(),
                    },
                ))
                .await;
        })
    }
}

/// Who is writing, for commands handled outside this module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteCtx {
    pub device: DeviceId,
    pub client_op_id: ClientOpId,
    /// `desktop`, `android`: the origin label's surface and `decided_via`.
    pub surface: String,
}

/// Commands owned by other packages (approvals and outbox, projects and actions). Runs inside the write
/// transaction that also records `client_ops`, so a retry gets the same answer. `None` = not handled
/// (the server answers `unavailable`).
pub trait CommandHooks: Send + Sync + 'static {
    fn write_in_tx(
        &self,
        _tx: &WriteTx<'_>,
        _ctx: &WriteCtx,
        _cmd: &Command,
    ) -> Option<Result<WriteResult, Box<ApiError>>> {
        None
    }

    /// After a write committed (also a replayed one: its first wake-up may have died with the process).
    /// Wake whatever acts on what was written; never fails.
    fn after_commit(&self, _cmd: &Command) {}
}

#[derive(Debug, Default)]
pub struct NoHooks;
impl CommandHooks for NoHooks {}

/// Chains multiple [`CommandHooks`] in order: the first hook returning `Some(..)` handles the write,
/// and `after_commit` notifies every registered hook.
#[derive(Default)]
pub struct CompositeHooks {
    hooks: Vec<Arc<dyn CommandHooks>>,
}

impl CompositeHooks {
    pub fn new(hooks: Vec<Arc<dyn CommandHooks>>) -> Self {
        Self { hooks }
    }
}

impl CommandHooks for CompositeHooks {
    fn write_in_tx(
        &self,
        tx: &WriteTx<'_>,
        ctx: &WriteCtx,
        cmd: &Command,
    ) -> Option<Result<WriteResult, Box<ApiError>>> {
        for hook in &self.hooks {
            if let Some(res) = hook.write_in_tx(tx, ctx, cmd) {
                return Some(res);
            }
        }
        None
    }

    fn after_commit(&self, cmd: &Command) {
        for hook in &self.hooks {
            hook.after_commit(cmd);
        }
    }
}

/// Server settings.
#[derive(Debug, Clone)]
pub struct ApiOptions {
    pub beat: Duration,
    /// Base for pairing links (`relay=` in `untread://pair?...`): the relay's `wss://` URL,
    /// the Tailscale direct `ws://<ts_ip>:<port>/v1/api` URL, or the loopback
    /// `ws://127.0.0.1:<port>/v1/api` when neither relay nor Tailscale is active.
    pub invite_url: Option<String>,
    /// Active Tailscale direct `/v1/api` URL (e.g. `ws://100.64.x.y:7840/v1/api`), when bound.
    pub direct_url: Option<String>,
    /// Content-addressed blobs (`$UT_HOME/blobs`).
    pub blobs_dir: PathBuf,
    /// Hub home directory (`$UT_HOME`), used for `Query::SourcesStatus`, `Command::SourcesSync`,
    /// and `Query::HubDiagnostics` (defaults to `blobs_dir.parent()` when unset).
    pub home_dir: Option<PathBuf>,
    /// Directory holding `lark-cli` login credentials for external mail sync.
    pub lark_cli_home: Option<PathBuf>,
    /// Active hub timezone name (for `Query::HubDiagnostics`).
    pub active_tz: Option<String>,
    /// Whether FCM mobile push is explicitly enabled (`hub.yaml fcm.enabled: true` + `secrets.env`
    /// FCM credentials). Strictly `false` by default (DESIGN §底线).
    pub fcm_enabled: bool,
}

impl ApiOptions {
    pub fn new(blobs_dir: impl Into<PathBuf>) -> Self {
        Self {
            beat: BEAT,
            invite_url: None,
            direct_url: None,
            blobs_dir: blobs_dir.into(),
            home_dir: None,
            lark_cli_home: None,
            active_tz: None,
            fcm_enabled: false,
        }
    }

    pub fn resolved_home_dir(&self) -> Option<PathBuf> {
        self.home_dir
            .clone()
            .or_else(|| self.blobs_dir.parent().map(PathBuf::from))
    }
}

/// Relay link state for the component lights (`HubStatus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LinkState {
    Off = 0,
    Connecting = 1,
    Up = 2,
    Down = 3,
    /// Gave up reconnecting (replaced by another hub, token refused): red until the owner acts.
    Stopped = 4,
}

/// The server. Cheap to clone.
#[derive(Clone)]
pub struct Api {
    inner: Arc<Inner>,
}

struct Inner {
    store: Store,
    lanes: Lanes,
    roles: RolesHandle,
    keys: HubKeys,
    info: HubInfo,
    opts: ApiOptions,
    nodes: Arc<dyn NodeEntry>,
    hooks: Arc<dyn CommandHooks>,
    kb: Option<Arc<KbRouter>>,
    memory: Option<Arc<crate::memory::MemoryRepo>>,
    deltas: broadcast::Sender<Delta>,
    kicks: broadcast::Sender<DeviceId>,
    relay: AtomicU8,
    relay_detail: std::sync::Mutex<Option<String>>,
    auth_failures: devices::FailureLimiter,
    /// Client uploads in progress, isolated per `(device, session_id, blob)` (G3) with a
    /// per-device concurrent cap; a session's spools drop when that session ends.
    blob_spools: crate::node::blob_in::Spools,
    next_session_id: AtomicU64,
    started_at: std::time::Instant,
    feishu_state: std::sync::Mutex<String>,
    invite_url: std::sync::RwLock<Option<String>>,
    direct_url: tokio::sync::watch::Sender<Option<String>>,
    /// Serializes on-demand `Command::SourcesSync` runs so concurrent button clicks never pile up.
    sources_sync_lock: tokio::sync::Mutex<()>,
    /// Live hot-reloading hub settings handle (attached by `Boot::start`, or lazily built for standalone tests).
    runtime_settings:
        std::sync::RwLock<Option<Arc<crate::boot::runtime_settings::RuntimeSettingsHandle>>>,
}

impl std::fmt::Debug for Api {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Api")
            .field("hub_id", self.inner.keys.hub_id())
            .finish_non_exhaustive()
    }
}

/// Builds an [`Api`].
pub struct ApiBuilder {
    store: Store,
    lanes: Lanes,
    roles: RolesHandle,
    keys: HubKeys,
    opts: ApiOptions,
    nodes: Arc<dyn NodeEntry>,
    hooks: Arc<dyn CommandHooks>,
    kb: Option<Arc<KbRouter>>,
    memory: Option<Arc<crate::memory::MemoryRepo>>,
}

impl ApiBuilder {
    pub fn nodes(mut self, nodes: Arc<dyn NodeEntry>) -> Self {
        self.nodes = nodes;
        self
    }

    pub fn hooks(mut self, hooks: Arc<dyn CommandHooks>) -> Self {
        self.hooks = hooks;
        self
    }

    pub fn with_kb(mut self, kb: Arc<KbRouter>) -> Self {
        self.kb = Some(kb);
        self
    }

    pub fn with_memory(mut self, memory: Arc<crate::memory::MemoryRepo>) -> Self {
        self.memory = Some(memory);
        self
    }

    pub fn build(self) -> Api {
        let (deltas, _) = broadcast::channel(1024);
        let (kicks, _) = broadcast::channel(64);
        let info = HubInfo {
            hub_id: self.keys.hub_id().clone(),
            protocol: ut_protocol::PROTOCOL_VERSION,
            version: hub_version(),
        };
        let initial_invite = self.opts.invite_url.clone();
        let (direct_url, _) = tokio::sync::watch::channel(self.opts.direct_url.clone());
        Api {
            inner: Arc::new(Inner {
                store: self.store,
                lanes: self.lanes,
                roles: self.roles,
                keys: self.keys,
                info,
                opts: self.opts,
                nodes: self.nodes,
                hooks: self.hooks,
                kb: self.kb,
                memory: self.memory,
                deltas,
                kicks,
                relay: AtomicU8::new(LinkState::Off as u8),
                relay_detail: std::sync::Mutex::new(None),
                auth_failures: devices::FailureLimiter::default(),
                blob_spools: crate::node::blob_in::Spools::default(),
                next_session_id: AtomicU64::new(1),
                started_at: std::time::Instant::now(),
                feishu_state: std::sync::Mutex::new("off".to_owned()),
                invite_url: std::sync::RwLock::new(initial_invite),
                direct_url,
                sources_sync_lock: tokio::sync::Mutex::new(()),
                runtime_settings: std::sync::RwLock::new(None),
            }),
        }
    }
}

/// This build's version report (`build.rs` embeds `UT_BUILD_COMMIT` / `UT_BUILD_SEQ` / `UT_BUILT_AT`).
pub fn hub_version() -> VersionReport {
    VersionReport {
        component: Component::Hub,
        version: env!("CARGO_PKG_VERSION").into(),
        commit: option_env!("UT_BUILD_COMMIT").unwrap_or("unknown").into(),
        build_seq: option_env!("UT_BUILD_SEQ")
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse().ok()),
        built_at: option_env!("UT_BUILT_AT")
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse().ok()),
        target: option_env!("UT_BUILD_TARGET")
            .filter(|s| !s.is_empty() && *s != "unknown")
            .map(str::to_owned),
        externals: Vec::new(),
    }
}

impl Api {
    pub fn builder(
        store: Store,
        lanes: Lanes,
        roles: RolesHandle,
        keys: HubKeys,
        opts: ApiOptions,
    ) -> ApiBuilder {
        ApiBuilder {
            store,
            lanes,
            roles,
            keys,
            opts,
            nodes: Arc::new(NoNodes),
            hooks: Arc::new(NoHooks),
            kb: None,
            memory: None,
        }
    }

    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    pub fn keys(&self) -> &HubKeys {
        &self.inner.keys
    }

    pub fn info(&self) -> &HubInfo {
        &self.inner.info
    }

    pub fn lanes(&self) -> &Lanes {
        &self.inner.lanes
    }

    pub fn roles(&self) -> &RolesHandle {
        &self.inner.roles
    }

    /// A pairing link made on the hub's own machine (the first device has nobody to invite it).
    /// `None` when no relay, Tailscale, or loopback address is configured for links. The link is shown once.
    pub async fn invite(&self, role: DeviceRole) -> Result<Option<(SecretToken, i64)>, StoreError> {
        let Some(url) = self.invite_url() else {
            return Ok(None);
        };
        let keys = self.inner.keys.clone();
        self.inner
            .store
            .write(move |tx| {
                let (secret, expires) =
                    devices::create_invite(tx, role, &DeviceId("local".into()))?;
                let link = devices::invite_link(keys.hub_id(), &url, &keys.public_b64(), &secret);
                Ok::<_, StoreError>(Some((link, expires)))
            })
            .await
    }

    /// Whether a link from [`invite`](Self::invite) can still pair a device (unused, unexpired).
    pub async fn invite_open(&self, link: &SecretToken) -> Result<bool, StoreError> {
        let link = link.clone();
        self.inner
            .store
            .read(move |c| {
                devices::invite_open(c, &link, crate::store::now_ms()).map_err(StoreError::from)
            })
            .await
    }

    /// Token increments for expanded items (the node link publishes `MessageChunk`s here).
    pub fn publish_delta(&self, delta: Delta) {
        let _ = self.inner.deltas.send(delta);
    }

    pub(crate) fn subscribe_deltas(&self) -> broadcast::Receiver<Delta> {
        self.inner.deltas.subscribe()
    }

    /// Closes every session of `device` (removed, or revoked).
    pub fn kick(&self, device: &DeviceId) {
        let _ = self.inner.kicks.send(device.clone());
        self.inner.nodes.kick(device);
    }

    pub(crate) fn blob_spools(&self) -> &crate::node::blob_in::Spools {
        &self.inner.blob_spools
    }

    pub(crate) fn next_session_id(&self) -> u64 {
        self.inner.next_session_id.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn subscribe_kicks(&self) -> broadcast::Receiver<DeviceId> {
        self.inner.kicks.subscribe()
    }

    pub(crate) fn nodes(&self) -> &Arc<dyn NodeEntry> {
        &self.inner.nodes
    }

    pub(crate) fn hooks(&self) -> &Arc<dyn CommandHooks> {
        &self.inner.hooks
    }

    pub(crate) fn opts(&self) -> &ApiOptions {
        &self.inner.opts
    }

    pub(crate) fn kb(&self) -> Option<&Arc<KbRouter>> {
        self.inner.kb.as_ref()
    }

    pub(crate) fn memory(&self) -> Option<&Arc<crate::memory::MemoryRepo>> {
        self.inner.memory.as_ref()
    }

    pub(crate) fn set_relay_state(&self, s: LinkState, detail: Option<String>) {
        if let Ok(mut d) = self.inner.relay_detail.lock() {
            *d = detail;
        }
        self.inner.relay.store(s as u8, Ordering::Relaxed);
    }

    pub fn relay_state(&self) -> LinkState {
        match self.inner.relay.load(Ordering::Relaxed) {
            1 => LinkState::Connecting,
            2 => LinkState::Up,
            3 => LinkState::Down,
            4 => LinkState::Stopped,
            _ => LinkState::Off,
        }
    }

    pub fn invite_url(&self) -> Option<String> {
        self.inner
            .invite_url
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn set_invite_url(&self, url: Option<String>) {
        let mut guard = self
            .inner
            .invite_url
            .write()
            .unwrap_or_else(|p| p.into_inner());
        *guard = url;
    }

    pub fn direct_url(&self) -> Option<String> {
        self.inner.direct_url.borrow().clone()
    }

    pub fn set_direct_url(&self, url: Option<String>) {
        // `send_replace` stores the value even when no `watch::Receiver` is currently subscribed.
        let _ = self.inner.direct_url.send_replace(url);
    }

    pub fn subscribe_direct_url(&self) -> tokio::sync::watch::Receiver<Option<String>> {
        self.inner.direct_url.subscribe()
    }

    pub fn set_feishu_state(&self, state: &str) {
        if let Ok(mut guard) = self.inner.feishu_state.lock() {
            *guard = state.to_owned();
        }
    }

    pub fn feishu_state(&self) -> String {
        self.inner
            .feishu_state
            .lock()
            .ok()
            .map(|g| g.clone())
            .unwrap_or_else(|| "off".to_owned())
    }

    pub fn uptime_secs(&self) -> u64 {
        self.inner.started_at.elapsed().as_secs()
    }

    pub(crate) fn sources_sync_lock(&self) -> &tokio::sync::Mutex<()> {
        &self.inner.sources_sync_lock
    }

    pub fn attach_runtime_settings(
        &self,
        handle: Arc<crate::boot::runtime_settings::RuntimeSettingsHandle>,
    ) {
        let mut guard = self
            .inner
            .runtime_settings
            .write()
            .unwrap_or_else(|p| p.into_inner());
        *guard = Some(handle);
    }

    /// Returns the live runtime settings handle only if already attached (or initialized by a
    /// `HubSettings` request), without eagerly reading disk defaults that might override `opts.active_tz`.
    pub(crate) fn attached_runtime_settings(
        &self,
    ) -> Option<Arc<crate::boot::runtime_settings::RuntimeSettingsHandle>> {
        self.inner
            .runtime_settings
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Resolves the live hub timezone (`UT_TZ` > hot-reloaded `hub.yaml tz` > `opts.active_tz` > system).
    pub(crate) fn timezone(&self) -> jiff::tz::TimeZone {
        let configured = self
            .attached_runtime_settings()
            .map(|rt| rt.current().tz_name())
            .or_else(|| self.inner.opts.active_tz.clone());
        crate::soul::resolve_timezone(configured.as_deref())
    }

    pub(crate) fn runtime_settings_handle(
        &self,
    ) -> Option<Arc<crate::boot::runtime_settings::RuntimeSettingsHandle>> {
        if let Some(h) = self.attached_runtime_settings() {
            return Some(h);
        }
        let home = self.inner.opts.resolved_home_dir()?;
        let built = crate::boot::runtime_settings::RuntimeSettingsHandle::standalone(
            home,
            self.inner.store.clone(),
            self.inner.lanes.clone(),
            self.inner.roles.clone(),
        )?;
        let mut guard = self
            .inner
            .runtime_settings
            .write()
            .unwrap_or_else(|p| p.into_inner());
        if guard.is_none() {
            *guard = Some(built);
        }
        guard.clone()
    }

    pub(crate) fn auth_failures(&self) -> &devices::FailureLimiter {
        &self.inner.auth_failures
    }

    /// `true` when `device` is paired and not removed (the write path and kick fallbacks ask this).
    pub(crate) async fn device_active(&self, device: &DeviceId) -> bool {
        let d = device.0.clone();
        self.inner
            .store
            .read(move |c| devices::is_active(c, &d).map_err(StoreError::from))
            .await
            .unwrap_or(false)
    }

    /// Component lights; only measured facts (12 §4.5).
    pub(crate) fn status(&self, waiting: u32) -> HubStatus {
        let relay = match self.relay_state() {
            LinkState::Off => None,
            LinkState::Up => Some(ComponentState::Ok),
            LinkState::Connecting => Some(ComponentState::Degraded),
            LinkState::Down | LinkState::Stopped => Some(ComponentState::Down),
        };
        let detail = self.inner.relay_detail.lock().ok().and_then(|d| d.clone());
        let mut components = vec![ComponentStatus {
            name: "hub".into(),
            state: ComponentState::Ok,
            detail: None,
            version: Some(self.inner.info.version.version.clone()),
        }];
        if let Some(state) = relay {
            components.push(ComponentStatus {
                name: "relay".into(),
                state,
                detail,
                version: None,
            });
        }
        if self.direct_url().is_some() {
            components.push(ComponentStatus {
                name: "tailscale".into(),
                state: ComponentState::Ok,
                detail: Some("Tailscale 直连（Noise NK）".into()),
                version: None,
            });
        }
        HubStatus {
            components,
            waiting,
        }
    }
}

/// 32 bytes from the OS CSPRNG (bridge tokens, invite secrets, nonces).
/// A write as `device` without a client session (tests in other modules: the node link, MCP).
#[cfg(test)]
pub(crate) async fn write_as(
    api: &Api,
    device: &str,
    op: &str,
    cmd: ut_protocol::api::Command,
) -> ut_protocol::api::Reply {
    let ctx = WriteCtx {
        device: DeviceId(device.into()),
        client_op_id: ClientOpId(op.into()),
        surface: "desktop".into(),
    };
    write::write(api, ctx, 1, cmd).await
}

/// A query without a client session (tests in other modules).
#[cfg(test)]
pub(crate) async fn query_as(api: &Api, q: ut_protocol::api::Query) -> ut_protocol::api::Reply {
    query::query(api, q).await
}

pub(crate) fn random_secret() -> [u8; 32] {
    devices::random_bytes::<32>()
}

pub(crate) fn api_error(code: ErrorCode, message: impl Into<String>) -> ApiError {
    ApiError {
        code,
        message: message.into(),
        latest: None,
    }
}

pub(crate) fn conflict(message: impl Into<String>, latest: Option<EntityView>) -> ApiError {
    ApiError {
        code: ErrorCode::Conflict,
        message: message.into(),
        latest,
    }
}

/// Maps store failures to `internal` without leaking SQL text to clients.
pub(crate) fn internal<E: std::fmt::Display>(e: E) -> ApiError {
    tracing::warn!(error = %e, "api request failed");
    api_error(ErrorCode::Internal, "internal error")
}
