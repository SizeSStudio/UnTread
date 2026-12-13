//! The live link to `ut-hub` (#356 wiring acceptance items):
//!
//! - [`RelayHubTransport`]: the synchronous, non-blocking [`HubTransport`] the session and UI expect,
//!   over an async [`NoiseWsTransport`] owned by a background task. `poll` only drains a channel, so
//!   the UI thread never waits on the network; [`HubTransport::close`] really closes the socket.
//! - [`DesktopTransport`]: the in-memory demo hub or the live link, behind one type.
//! - [`Reconnector`]: drives a session over the live link. A read/write failure goes to
//!   [`ClientSession::on_disconnected`] (in-flight writes back to `Pending`, exponential backoff); an
//!   unknown refusal code goes to `ConnectionMachine::on_unknown_refusal` (5 in a row → terminal
//!   `UpgradeRequired`); terminal states (refused, unpaired) never redial.
//! - [`PairingTask`]: pairing over the live link on a worker thread, polled from the UI.

use std::collections::VecDeque;
use std::io::Read as _;
use std::path::Path;
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};
use ut_protocol::PROTOCOL_VERSION;
use ut_protocol::api::types::{HandshakeRefusal, HubId, RefusalReason};
use ut_protocol::api::{ClientFrame, HubFrame};
use zeroize::{Zeroize as _, Zeroizing};

use crate::connection::{FrameDecodeError, HubEndpoint, HubProfile};
use crate::keystore::DeviceKeyStore;
use crate::pairing::{
    PairedDevice, PairingError, ParsedInviteLink, execute_pairing_with_timeout, parse_invite_link,
};
use crate::profile_store::PairedProfileStore;
use crate::session::{ClientSession, FakeHubTransport, HubTransport};
use crate::transport::{NoiseWsTransport, TransportError, TransportTimeouts};

enum Inbound {
    Frame(HubFrame),
    UnknownRefusal {
        code: String,
        message: String,
    },
    /// The relay resumed the session (`x-ut-resume`): frames may have been lost both ways.
    Resumed,
    Ended(String),
}

/// [`HubTransport`] over a live Noise NK session (relay or the hub's loopback entry).
pub struct RelayHubTransport {
    out_tx: Option<mpsc::UnboundedSender<ClientFrame>>,
    in_rx: std_mpsc::Receiver<Inbound>,
    stash: VecDeque<Inbound>,
    hash: [u8; 32],
    ended: Option<String>,
    unknown_refusal: Option<(String, String)>,
    resumed: bool,
}

impl RelayHubTransport {
    /// Opens a new session to `hub_id` (see [`NoiseWsTransport::connect_peer_with_timeouts`]) and
    /// starts its I/O task on the current runtime.
    pub async fn connect(
        endpoint: &HubEndpoint,
        hub_id: &HubId,
        timeouts: TransportTimeouts,
    ) -> Result<Self, TransportError> {
        let t = NoiseWsTransport::connect_peer_with_timeouts(endpoint, hub_id, timeouts).await?;
        Ok(Self::spawn(t))
    }

    /// Hands a connected transport to a background task on the current runtime.
    pub fn spawn(t: NoiseWsTransport) -> Self {
        let hash = *t.handshake_hash();
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let (in_tx, in_rx) = std_mpsc::channel();
        tokio::spawn(io_task(t, out_rx, in_tx));
        Self {
            out_tx: Some(out_tx),
            in_rx,
            stash: VecDeque::new(),
            hash,
            ended: None,
            unknown_refusal: None,
            resumed: false,
        }
    }

    /// The unknown refusal that ended this session, once (for `on_unknown_refusal`).
    pub fn take_unknown_refusal(&mut self) -> Option<(String, String)> {
        self.unknown_refusal.take()
    }

    /// Why the session ended, once it has.
    pub fn ended(&self) -> Option<&str> {
        self.ended.as_deref()
    }

    fn next(&mut self) -> Option<Inbound> {
        self.stash
            .pop_front()
            .or_else(|| self.in_rx.try_recv().ok())
    }
}

async fn io_task(
    mut t: NoiseWsTransport,
    mut out_rx: mpsc::UnboundedReceiver<ClientFrame>,
    in_tx: std_mpsc::Sender<Inbound>,
) {
    let mut resumes = t.resumes();
    let end = loop {
        tokio::select! {
            out = out_rx.recv() => match out {
                Some(frame) => {
                    if let Err(e) = t.send_frame(&frame).await {
                        break Inbound::Ended(e.to_string());
                    }
                }
                // `close()` dropped the sender: close the socket and stop.
                None => {
                    t.close().await;
                    return;
                }
            },
            got = t.recv_frame() => {
                // A resume happened under us: say so before the frames after it, so the session
                // reconciles (re-send in-flight work, subscribe from its cursor).
                if t.resumes() != resumes {
                    resumes = t.resumes();
                    if in_tx.send(Inbound::Resumed).is_err() {
                        t.close().await;
                        return;
                    }
                }
                match got {
                    Ok(frame) => {
                        if in_tx.send(Inbound::Frame(frame)).is_err() {
                            t.close().await;
                            return;
                        }
                    }
                    Err(TransportError::Decode(FrameDecodeError::UnknownRefusal { code, message })) => {
                        break Inbound::UnknownRefusal { code, message };
                    }
                    // Terminal: this hub speaks something this build can't read. Hand the session
                    // a refusal so it stops redialling and asks for an upgrade.
                    Err(TransportError::Decode(FrameDecodeError::UpgradeRequired { frame, detail })) => {
                        let refusal = HubFrame::Refused(HandshakeRefusal {
                            reason: RefusalReason::UpgradeRequired {
                                min_protocol: PROTOCOL_VERSION.saturating_add(1),
                                min_version: None,
                            },
                            message: format!("主发来的 {frame} 本版本读不懂（{detail}），请升级客户端"),
                        });
                        let _ = in_tx.send(Inbound::Frame(refusal));
                        break Inbound::Ended("需要升级客户端".to_owned());
                    }
                    Err(e) => break Inbound::Ended(e.to_string()),
                }
            }
        }
    };
    let _ = in_tx.send(end);
    t.close().await;
}

impl HubTransport for RelayHubTransport {
    fn send(&mut self, frame: ClientFrame) -> Result<(), String> {
        if let Some(why) = &self.ended {
            return Err(why.clone());
        }
        let Some(tx) = &self.out_tx else {
            return Err("传输已关闭".to_owned());
        };
        tx.send(frame).map_err(|_| "连接已断开".to_owned())
    }

    /// Frames that arrived so far. Once the session has ended (after any frames before the end) every
    /// call returns `Err` with the reason.
    fn poll(&mut self) -> Result<Vec<HubFrame>, String> {
        if let Some(why) = &self.ended {
            return Err(why.clone());
        }
        if self.out_tx.is_none() {
            return Ok(Vec::new());
        }
        let mut frames = Vec::new();
        while let Some(ev) = self.next() {
            match ev {
                Inbound::Frame(f) => frames.push(f),
                Inbound::Resumed => {
                    if frames.is_empty() {
                        self.resumed = true;
                    } else {
                        // Frames before the resume go first; the notice waits for the next poll.
                        self.stash.push_front(Inbound::Resumed);
                        break;
                    }
                }
                Inbound::UnknownRefusal { code, message } => {
                    self.ended = Some(format!("连接被主拒绝（{code}）：{message}"));
                    self.unknown_refusal = Some((code, message));
                    break;
                }
                Inbound::Ended(why) => {
                    self.ended = Some(why);
                    break;
                }
            }
        }
        match (&self.ended, frames.is_empty()) {
            (Some(why), true) => Err(why.clone()),
            _ => Ok(frames),
        }
    }

    fn close(&mut self) {
        // Dropping the sender ends the I/O task, which closes the WebSocket.
        self.out_tx = None;
        self.stash.clear();
        while self.in_rx.try_recv().is_ok() {}
    }

    fn handshake_hash(&self) -> [u8; 32] {
        self.hash
    }

    fn take_resumed(&mut self) -> bool {
        std::mem::take(&mut self.resumed)
    }

    fn wait_for_activity(&mut self, max: Duration) {
        if self.stash.is_empty()
            && let Ok(ev) = self.in_rx.recv_timeout(max)
        {
            self.stash.push_back(ev);
        }
    }
}

const OFFLINE: &str = "尚未连上主";

/// The demo hub or the live link.
pub enum DesktopTransport {
    /// Boxed: the in-memory hub is large and only the demo uses it.
    Fake(Box<FakeHubTransport>),
    Relay(RelayHubTransport),
    /// A live profile with no socket yet (startup, before the [`Reconnector`]'s first dial lands).
    Offline,
}

impl DesktopTransport {
    /// The in-memory demo hub, when that is what this is (demo controls only).
    pub fn fake_mut(&mut self) -> Option<&mut FakeHubTransport> {
        match self {
            Self::Fake(f) => Some(f.as_mut()),
            Self::Relay(_) | Self::Offline => None,
        }
    }

    /// `true` for the in-process demo hub, whose replies never go through serde.
    pub const fn is_in_process(&self) -> bool {
        matches!(self, Self::Fake(_))
    }

    /// The in-memory demo hub's clock: the demo's fixed fictional timeline is anchored to it, not
    /// to the host clock, so `今天` / `昨天` stay meaningful in demo mode.
    pub fn fake_clock_ms(&self) -> Option<ut_protocol::api::types::TsMs> {
        match self {
            Self::Fake(f) => Some(f.hub.now_ms),
            Self::Relay(_) | Self::Offline => None,
        }
    }

    /// See [`RelayHubTransport::take_unknown_refusal`].
    pub fn take_unknown_refusal(&mut self) -> Option<(String, String)> {
        match self {
            Self::Fake(_) | Self::Offline => None,
            Self::Relay(r) => r.take_unknown_refusal(),
        }
    }

    /// The demo hub; panics on a live link. Tests only.
    #[cfg(test)]
    pub(crate) fn expect_fake(&mut self) -> &mut FakeHubTransport {
        self.fake_mut().expect("demo transport")
    }
}

impl From<FakeHubTransport> for DesktopTransport {
    fn from(t: FakeHubTransport) -> Self {
        Self::Fake(Box::new(t))
    }
}

impl From<RelayHubTransport> for DesktopTransport {
    fn from(t: RelayHubTransport) -> Self {
        Self::Relay(t)
    }
}

impl HubTransport for DesktopTransport {
    fn send(&mut self, frame: ClientFrame) -> Result<(), String> {
        match self {
            Self::Fake(t) => t.send(frame),
            Self::Relay(t) => t.send(frame),
            Self::Offline => Err(OFFLINE.to_owned()),
        }
    }

    fn poll(&mut self) -> Result<Vec<HubFrame>, String> {
        match self {
            Self::Fake(t) => t.poll(),
            Self::Relay(t) => t.poll(),
            Self::Offline => Err(OFFLINE.to_owned()),
        }
    }

    fn close(&mut self) {
        match self {
            Self::Fake(t) => t.close(),
            Self::Relay(t) => t.close(),
            Self::Offline => {}
        }
    }

    fn handshake_hash(&self) -> [u8; 32] {
        match self {
            Self::Fake(t) => t.handshake_hash(),
            Self::Relay(t) => t.handshake_hash(),
            // Never signed for: there is no session to bind to (signing needs a Challenge first).
            Self::Offline => [0; 32],
        }
    }

    fn wait_for_activity(&mut self, max: Duration) {
        match self {
            Self::Fake(t) => t.wait_for_activity(max),
            Self::Relay(t) => t.wait_for_activity(max),
            Self::Offline => std::thread::sleep(max.min(Duration::from_millis(50))),
        }
    }

    fn take_resumed(&mut self) -> bool {
        match self {
            Self::Fake(t) => t.take_resumed(),
            Self::Relay(t) => t.take_resumed(),
            Self::Offline => false,
        }
    }
}

/// A transport the [`Reconnector`] can tell an unknown refusal from a plain drop on.
pub trait LiveTransport: HubTransport + From<RelayHubTransport> {
    fn take_unknown_refusal(&mut self) -> Option<(String, String)>;
}

impl LiveTransport for RelayHubTransport {
    fn take_unknown_refusal(&mut self) -> Option<(String, String)> {
        RelayHubTransport::take_unknown_refusal(self)
    }
}

impl LiveTransport for DesktopTransport {
    fn take_unknown_refusal(&mut self) -> Option<(String, String)> {
        DesktopTransport::take_unknown_refusal(self)
    }
}

/// What one [`Reconnector::pump`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pumped {
    /// This many hub frames were handled.
    Frames(usize),
    /// The session dropped; redialling after this delay.
    Dropped(Duration),
    /// A redial is due or in flight.
    Redialling,
    /// Refused, unpaired, or upgrade required: no more redials.
    Terminal,
}

/// Keeps a session on the live link: handles drops and refusals, redials with the machine's backoff.
pub struct Reconnector {
    rt: Handle,
    endpoint: HubEndpoint,
    hub_id: HubId,
    timeouts: TransportTimeouts,
    next_dial: Option<Instant>,
    dialling: Option<oneshot::Receiver<Result<RelayHubTransport, String>>>,
}

impl Reconnector {
    pub fn new(
        rt: Handle,
        endpoint: HubEndpoint,
        hub_id: HubId,
        timeouts: TransportTimeouts,
    ) -> Self {
        Self {
            rt,
            endpoint,
            hub_id,
            timeouts,
            next_dial: None,
            dialling: None,
        }
    }

    /// Dial on the next [`Self::pump`] (startup with a saved profile: the session has no socket yet).
    pub fn dial_now(&mut self) {
        self.next_dial = Some(Instant::now());
    }

    /// One non-blocking step; call it from the UI pump.
    pub fn pump<T: LiveTransport>(&mut self, session: &mut ClientSession<T>) -> Pumped {
        if session.connection.state().is_terminal() {
            self.next_dial = None;
            self.dialling = None;
            return Pumped::Terminal;
        }
        if let Some(rx) = &mut self.dialling {
            match rx.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => return Pumped::Redialling,
                Err(oneshot::error::TryRecvError::Closed) | Ok(Err(_)) => {
                    self.dialling = None;
                    return self.dropped(session, "重连失败".to_owned(), None);
                }
                Ok(Ok(t)) => {
                    self.dialling = None;
                    session.transport = T::from(t);
                    if session.begin_connect().is_err() {
                        return self.dropped(session, "重连握手失败".to_owned(), None);
                    }
                }
            }
        }
        if let Some(at) = self.next_dial {
            if Instant::now() < at {
                return Pumped::Redialling;
            }
            self.next_dial = None;
            self.dial();
            return Pumped::Redialling;
        }
        match session.drive_to_idle() {
            Ok(n) => Pumped::Frames(n),
            Err(e) => {
                let refusal = session.transport.take_unknown_refusal();
                self.dropped(session, e.to_string(), refusal)
            }
        }
    }

    fn dropped<T: LiveTransport>(
        &mut self,
        session: &mut ClientSession<T>,
        reason: String,
        refusal: Option<(String, String)>,
    ) -> Pumped {
        session.transport.close();
        let delay = match refusal {
            Some((code, message)) => session.on_unknown_refusal(&code, &message),
            None => session.on_disconnected(reason),
        };
        match delay {
            Some(d) => {
                self.next_dial = Some(Instant::now() + d);
                Pumped::Dropped(d)
            }
            None => Pumped::Terminal,
        }
    }

    fn dial(&mut self) {
        let (tx, rx) = oneshot::channel();
        let (endpoint, hub_id, timeouts) =
            (self.endpoint.clone(), self.hub_id.clone(), self.timeouts);
        self.rt.spawn(async move {
            let r = RelayHubTransport::connect(&endpoint, &hub_id, timeouts)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(r);
        });
        self.dialling = Some(rx);
    }
}

/// Pairing over the live link, off the UI thread. Poll [`Self::try_take`] from the UI pump.
pub struct PairingTask {
    rx: std_mpsc::Receiver<Result<PairedDevice, PairingError>>,
}

impl PairingTask {
    /// Dials the invite's endpoint and runs [`execute_pairing_with_timeout`] on a worker thread.
    pub fn start(
        rt: &Handle,
        invite: ParsedInviteLink,
        device_name: String,
        platform: String,
        key_store: DeviceKeyStore,
        timeout: Duration,
    ) -> Self {
        let (tx, rx) = std_mpsc::channel();
        let handle = rt.clone();
        rt.spawn_blocking(move || {
            let dialled = handle.block_on(RelayHubTransport::connect(
                &invite.endpoint,
                &invite.hub_id,
                TransportTimeouts::default(),
            ));
            let result = match dialled {
                Ok(mut t) => {
                    let r = execute_pairing_with_timeout(
                        invite,
                        device_name,
                        platform,
                        &key_store,
                        &mut t,
                        timeout,
                    );
                    t.close();
                    r
                }
                Err(e) => Err(PairingError::Transport(e.to_string())),
            };
            let _ = tx.send(result);
        });
        Self { rx }
    }

    /// The outcome once pairing has finished; `None` while it runs.
    pub fn try_take(&self) -> Option<Result<PairedDevice, PairingError>> {
        self.rx.try_recv().ok()
    }
}

const MAX_PAIR_LINK_FILE_BYTES: u64 = 4096;

fn sanitize_parse_error(err: &PairingError) -> String {
    match err {
        PairingError::InvalidLink(_) => "配对链接格式无效".to_owned(),
        PairingError::MissingSecret => "配对链接缺少 `#` 后的一次性配对密钥".to_owned(),
        PairingError::MissingHubId => "配对链接缺少 `hub` 主标识".to_owned(),
        PairingError::InvalidHubId(_) => {
            "配对链接中的 `hub` 标识非法（期望 32 位小写十六进制）".to_owned()
        }
        PairingError::MissingEndpoint => "配对链接缺少 `relay` 或 `url` 连接地址".to_owned(),
        PairingError::MissingHubPublicKey => "配对链接缺少必填的 `pub` 主静态公钥".to_owned(),
        PairingError::InvalidHubPublicKey(_) => {
            "配对链接中的主静态公钥无效（期望 32 字节 base64）".to_owned()
        }
        PairingError::Endpoint(_) => "配对链接中的连接地址不合法或不安全".to_owned(),
        _ => "配对链接解析失败".to_owned(),
    }
}

/// Reads a one-time pairing invite link from a restricted local file (`0600`, `<= 4 KiB`),
/// completes live Noise NK pairing via [`PairingTask::start`], persists the resulting
/// [`HubProfile`] to `profile_store`, and best-effort deletes the one-time link file.
///
/// Raw invite links and `#secret` fragments are held in `Zeroizing` memory and never appear
/// in returned error strings or logs.
pub fn pair_from_link_file(
    path: &Path,
    device_name: Option<String>,
    profile_store: &PairedProfileStore,
    key_store: &DeviceKeyStore,
    timeout: Duration,
) -> Result<HubProfile, String> {
    let lmeta =
        std::fs::symlink_metadata(path).map_err(|e| format!("无法读取配对链接文件信息：{e}"))?;
    if lmeta.file_type().is_symlink() {
        return Err("配对链接路径不能是符号链接".to_owned());
    }
    if !lmeta.file_type().is_file() {
        return Err("配对链接路径必须是常规文件".to_owned());
    }

    let file = std::fs::File::open(path).map_err(|e| format!("无法打开配对链接文件：{e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("无法获取配对链接文件元数据：{e}"))?;
    if !meta.is_file() {
        return Err("配对链接路径必须是常规文件".to_owned());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if meta.ino() != lmeta.ino() || meta.dev() != lmeta.dev() {
            return Err("配对链接文件在读取期间发生变化，拒绝继续".to_owned());
        }
        let mode = meta.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(format!(
                "配对链接文件权限过宽（当前 {:04o}），要求 0600（仅本用户可读写）",
                mode & 0o777
            ));
        }
    }

    if meta.len() == 0 {
        return Err("配对链接文件为空".to_owned());
    }
    if meta.len() > MAX_PAIR_LINK_FILE_BYTES {
        return Err(format!(
            "配对链接文件超过大小上限（最大 {MAX_PAIR_LINK_FILE_BYTES} 字节）"
        ));
    }

    let mut raw_bytes = Zeroizing::new(Vec::new());
    file.take(MAX_PAIR_LINK_FILE_BYTES + 1)
        .read_to_end(&mut raw_bytes)
        .map_err(|e| format!("读取配对链接文件失败：{e}"))?;
    if raw_bytes.is_empty() {
        return Err("配对链接文件为空".to_owned());
    }
    if raw_bytes.len() as u64 > MAX_PAIR_LINK_FILE_BYTES {
        return Err(format!(
            "配对链接文件超过大小上限（最大 {MAX_PAIR_LINK_FILE_BYTES} 字节）"
        ));
    }
    let bytes = std::mem::take(&mut *raw_bytes);
    let raw_link = match String::from_utf8(bytes) {
        Ok(s) => Zeroizing::new(s),
        Err(err) => {
            let mut bad = err.into_bytes();
            bad.zeroize();
            return Err("配对链接文件包含无效的 UTF-8 字节".to_owned());
        }
    };
    let trimmed = raw_link.trim();
    if trimmed.is_empty() {
        return Err("配对链接文件为空".to_owned());
    }

    let invite = parse_invite_link(trimmed).map_err(|err| sanitize_parse_error(&err))?;
    drop(raw_link);

    // Single worker thread so `PairingTask::start` (`spawn_blocking` + `handle.block_on` + spawned
    // `io_task`) makes continuous progress without deadlocking a `current_thread` runtime.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(|e| format!("创建配对运行时失败：{e}"))?;

    let name = device_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("桌面设备")
        .to_owned();
    let platform = std::env::consts::OS.to_owned();

    let task = PairingTask::start(
        rt.handle(),
        invite,
        name,
        platform,
        key_store.clone(),
        timeout,
    );
    let paired = task
        .rx
        .recv()
        .map_err(|_| "配对后台任务意外中止".to_owned())?
        .map_err(|err| err.to_string())?;

    profile_store
        .save(&paired.profile)
        .map_err(|e| format!("保存配对配置失败：{e}"))?;
    let _ = std::fs::remove_file(path);
    Ok(paired.profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::KeystoreBackend;

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }

    #[cfg(unix)]
    #[test]
    fn pair_from_link_file_rejects_permissive_mode_without_leaking_secret() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let profile_store = PairedProfileStore::new(dir.path().join("profile"));
        let key_store =
            DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("mock keystore");

        let secret = "super-secret-token-0644-never-leak";
        let link_path = dir.path().join("pair.link");
        std::fs::write(
            &link_path,
            format!(
                "untread://pair?hub=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa&relay=ws://127.0.0.1:7840/v1/api&pub=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=#{secret}\n"
            ),
        )
        .expect("write link file");
        set_mode(&link_path, 0o644);

        let err = pair_from_link_file(
            &link_path,
            None,
            &profile_store,
            &key_store,
            Duration::from_secs(2),
        )
        .expect_err("0644 link file must be rejected");
        assert!(
            err.contains("0600"),
            "expected 0600 requirement, got: {err}"
        );
        assert!(!err.contains(secret), "secret leaked in error: {err}");
        assert!(link_path.exists(), "rejected file must not be deleted");
        assert!(profile_store.load().is_none());

        // Symlink pointing to a 0600 file must also be rejected without leaking secret.
        set_mode(&link_path, 0o600);
        let symlink_path = dir.path().join("pair-symlink.link");
        std::os::unix::fs::symlink(&link_path, &symlink_path).expect("symlink");
        let sym_err = pair_from_link_file(
            &symlink_path,
            None,
            &profile_store,
            &key_store,
            Duration::from_secs(2),
        )
        .expect_err("symlink link file must be rejected");
        assert!(
            !sym_err.contains(secret),
            "secret leaked in error: {sym_err}"
        );
    }

    #[test]
    fn pair_from_link_file_rejects_empty_oversized_and_malformed_files_without_leaking_secret() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let profile_store = PairedProfileStore::new(dir.path().join("profile"));
        let key_store =
            DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("mock keystore");

        // 1. Empty and whitespace-only files.
        let empty_path = dir.path().join("empty.link");
        std::fs::write(&empty_path, "").expect("write empty");
        #[cfg(unix)]
        set_mode(&empty_path, 0o600);
        let err = pair_from_link_file(
            &empty_path,
            None,
            &profile_store,
            &key_store,
            Duration::from_secs(2),
        )
        .expect_err("empty file must fail");
        assert!(err.contains("为空"), "expected empty error, got: {err}");

        let blank_path = dir.path().join("blank.link");
        std::fs::write(&blank_path, "   \n\t  ").expect("write blank");
        #[cfg(unix)]
        set_mode(&blank_path, 0o600);
        let err = pair_from_link_file(
            &blank_path,
            None,
            &profile_store,
            &key_store,
            Duration::from_secs(2),
        )
        .expect_err("whitespace-only file must fail");
        assert!(err.contains("为空"), "expected empty error, got: {err}");

        // 2. Oversized file (> 4 KiB) with secret sentinel.
        let oversized_secret = "oversized-secret-sentinel-9999";
        let oversized_path = dir.path().join("oversized.link");
        let mut oversized = "a".repeat((MAX_PAIR_LINK_FILE_BYTES as usize) + 64);
        oversized.push('#');
        oversized.push_str(oversized_secret);
        std::fs::write(&oversized_path, &oversized).expect("write oversized");
        #[cfg(unix)]
        set_mode(&oversized_path, 0o600);
        let err = pair_from_link_file(
            &oversized_path,
            None,
            &profile_store,
            &key_store,
            Duration::from_secs(2),
        )
        .expect_err("oversized file must fail");
        assert!(err.contains("4096"), "expected 4096 limit, got: {err}");
        assert!(
            !err.contains(oversized_secret),
            "secret leaked in oversized error: {err}"
        );

        // 3. Malformed invite links carrying `#secret` and sensitive query values.
        let malformed_secret = "malformed-secret-sentinel-7777";
        let malformed_path = dir.path().join("malformed.link");
        std::fs::write(
            &malformed_path,
            format!(
                "untread://pair?hub=not-hex-hub-value&relay=ws://evil.invalid/v1/api&pub=bad#{malformed_secret}"
            ),
        )
        .expect("write malformed");
        #[cfg(unix)]
        set_mode(&malformed_path, 0o600);
        let err = pair_from_link_file(
            &malformed_path,
            None,
            &profile_store,
            &key_store,
            Duration::from_secs(2),
        )
        .expect_err("malformed invite must fail");
        assert!(
            !err.contains(malformed_secret),
            "secret leaked in malformed error: {err}"
        );
        assert!(
            !err.contains("not-hex-hub-value"),
            "raw link content leaked in malformed error: {err}"
        );

        // 4. Directory path instead of a regular file.
        let err = pair_from_link_file(
            dir.path(),
            None,
            &profile_store,
            &key_store,
            Duration::from_secs(2),
        )
        .expect_err("directory path must fail");
        assert!(
            err.contains("常规文件"),
            "expected regular file error, got: {err}"
        );
    }
}
