//! `$UT_HOME/run/status.json`: what only the running hub's memory knows (Feishu connection, relay link,
//! which nodes are online), for `ut status`. Rewritten every [`EVERY`] (atomic rename, 0600 in a 0700
//! dir); a file older than [`STALE_MS`] means the hub is not running. It holds states and names only —
//! never a secret, token or Feishu id.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use ut_protocol::api::types::DeviceId;

use crate::api::{Api, LinkState, NodeEntry};
use crate::feishu::client::ConnectionState;
use crate::home::UtHome;
use crate::node::NodeHub;
use crate::store::{Store, StoreError, now_ms};

use super::feishu_in::FeishuOff;

pub const EVERY: Duration = Duration::from_secs(2);
/// Older than this = the hub is not running (missed several rewrites).
pub const STALE_MS: i64 = 10_000;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeStatus {
    pub name: String,
    pub online: bool,
    pub running_sessions: u32,
    /// Opened ahead of a run, idle (the warmed main lane).
    #[serde(default)]
    pub warm_sessions: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StatusFile {
    pub pid: u32,
    pub version: String,
    pub started_at: i64,
    pub updated_at: i64,
    /// `connected`, `reconnecting`, … or `off (…why…)`.
    pub feishu: String,
    pub relay: String,
    /// Active Tailscale direct `/v1/api` URL (`ws://<ts_ip>:<port>/v1/api`), when bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct: Option<String>,
    pub nodes: Vec<NodeStatus>,
    pub outbox_sender: bool,
    pub approval_cards: bool,
    pub triage: bool,
    pub card_stream: bool,
    pub agent_home: bool,
    #[serde(default)]
    pub kb_engine: String,
    #[serde(default)]
    pub kb_capture_queue_pending: u64,
}

impl StatusFile {
    /// Rewritten within [`STALE_MS`]. A file "from the future" (the clock went back) is not fresh.
    pub fn is_fresh(&self, now: i64) -> bool {
        (0..=STALE_MS).contains(&(now - self.updated_at))
    }

    /// The process that wrote it still exists (Unix; elsewhere assumed). A hub stopped with SIGKILL
    /// leaves its file behind; this keeps `ut status` from saying `running` for the next 10 s.
    pub fn pid_alive(&self) -> bool {
        #[cfg(unix)]
        {
            let Some(pid) = i32::try_from(self.pid)
                .ok()
                .and_then(rustix::process::Pid::from_raw)
            else {
                return false;
            };
            match rustix::process::test_kill_process(pid) {
                Ok(()) => true,
                // Exists, but another user's (not ours to signal): alive.
                Err(rustix::io::Errno::PERM) => true,
                Err(_) => false,
            }
        }
        #[cfg(not(unix))]
        {
            true
        }
    }
}

/// Removes the file at shutdown (the hub is going away; `ut status` says so at once).
pub fn remove(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!(error = %e, "removing run/status.json failed"),
    }
}

pub fn path(home: &UtHome) -> PathBuf {
    home.root().join("run").join("status.json")
}

pub fn feishu_text(state: Result<ConnectionState, FeishuOff>) -> String {
    match state {
        Ok(ConnectionState::Connected) => "connected".into(),
        Ok(ConnectionState::Connecting | ConnectionState::Idle) => "connecting".into(),
        Ok(ConnectionState::Reconnecting) => "reconnecting".into(),
        Ok(ConnectionState::Closed) => "closed".into(),
        Ok(ConnectionState::Failed) => "failed (gave up; see the hub log)".into(),
        Err(off) => off.as_str().into(),
    }
}

pub fn relay_text(s: LinkState) -> String {
    match s {
        LinkState::Off => "off (no UT_RELAY_URL)",
        LinkState::Connecting => "connecting",
        LinkState::Up => "up",
        LinkState::Down => "down (reconnecting)",
        LinkState::Stopped => "stopped (token refused or replaced; see the hub log)",
    }
    .into()
}

pub fn write(path: &Path, s: &StatusFile) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let tmp = dir.join(".status.json.tmp");
    // A leftover temp file keeps its old mode (`mode()` only applies on create): start fresh.
    match std::fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(&serde_json::to_vec_pretty(s).map_err(std::io::Error::other)?)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

pub fn read(path: &Path) -> Option<StatusFile> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Everything the writer samples.
pub struct Sources {
    pub home: UtHome,
    pub api: Api,
    pub nodes: NodeHub,
    pub store: Store,
    pub feishu: Result<watch::Receiver<ConnectionState>, FeishuOff>,
    /// Fixed for the hub's life: sender, cards, triage, card stream, agent-home.
    pub flags: [bool; 5],
}

/// Bound how long status sampling waits on SQLite so a saturated read pool can never freeze
/// `run/status.json` heartbeats.
const STATUS_DB_READ_TIMEOUT: Duration = Duration::from_millis(800);

async fn sample(
    src: &Sources,
    started_at: i64,
    cached_devices: &mut Vec<(String, String)>,
) -> StatusFile {
    let read_fut = src.store.read(|c| {
        let mut st = c.prepare(
            "SELECT id, name FROM devices WHERE role = 'node' AND removed_at IS NULL ORDER BY name",
        )?;
        Ok::<_, StoreError>(
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        )
    });
    if let Ok(Ok(fresh)) = tokio::time::timeout(STATUS_DB_READ_TIMEOUT, read_fut).await {
        *cached_devices = fresh;
    }
    let nodes = cached_devices
        .iter()
        .map(|(id, name)| {
            let live = src.nodes.live(&DeviceId(id.clone()));
            NodeStatus {
                name: name.clone(),
                online: live.online,
                running_sessions: live.running_sessions,
                warm_sessions: live.warm_sessions,
            }
        })
        .collect();
    let [
        outbox_sender,
        approval_cards,
        triage,
        card_stream,
        agent_home,
    ] = src.flags;
    let feishu = feishu_text(src.feishu.as_ref().map(|rx| *rx.borrow()).map_err(|o| *o));
    src.api.set_feishu_state(&feishu);
    StatusFile {
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").into(),
        started_at,
        updated_at: now_ms(),
        feishu,
        relay: relay_text(src.api.relay_state()),
        direct: src.api.direct_url(),
        nodes,
        outbox_sender,
        approval_cards,
        triage,
        card_stream,
        agent_home,
        kb_engine: kb_engine_name(&src.home),
        kb_capture_queue_pending: crate::kb::count_pending_capture(src.home.root()),
    }
}

fn kb_engine_name(home: &UtHome) -> String {
    let native = std::env::var_os("UT_KB_DB")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.root().join("ut-kb.sqlite"));
    if crate::kb::NativeKbBridge::new(&native)
        .status(crate::kb::KbScope::Owner)
        .available
    {
        return "native_ut_kb".into();
    }
    let legacy = std::env::var_os("UT_LEGACY_KB_DB")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.root().join("legacy-kb").join("kb.sqlite"));
    if crate::kb::LegacyKbBridge::new(&legacy)
        .status(crate::kb::KbScope::Owner)
        .available
    {
        "legacy_bridge".into()
    } else {
        "offline".into()
    }
}

/// `ut status`'s `sources` line: `off` without `sources.yaml`, else what is configured, the newest run and
/// how many sources are failing. `db` is a read-only `ut.db` connection (run state lives in `kv`).
pub fn sources_line(home: &Path, db: Option<&rusqlite::Connection>) -> String {
    let cfg = match crate::sources::SourcesConfig::load(home) {
        Ok(c) => c,
        Err(e) => return format!("error ({e})"),
    };
    let statuses = db
        .and_then(|c| crate::sources::read_statuses(c).ok())
        .unwrap_or_default();
    crate::sources::status_summary(cfg.as_ref(), &statuses, now_ms())
}

pub fn spawn(src: Sources) -> tokio::task::JoinHandle<()> {
    let started_at = now_ms();
    tokio::spawn(async move {
        let file = path(&src.home);
        let mut warned = false;
        let mut feishu_rx = src.feishu.as_ref().ok().cloned();
        let mut direct_rx = src.api.subscribe_direct_url();
        let mut direct_open = true;
        let mut cached_devices: Vec<(String, String)> = Vec::new();
        loop {
            let s = sample(&src, started_at, &mut cached_devices).await;
            let f = file.clone();
            match tokio::task::spawn_blocking(move || write(&f, &s)).await {
                Ok(Ok(())) => warned = false,
                Ok(Err(e)) if !warned => {
                    tracing::warn!(error = %e, "writing run/status.json failed; `ut status` will say the hub is down");
                    warned = true;
                }
                _ => {}
            }
            // Also rewrite at once when the Feishu link or Tailscale direct listener changes,
            // so `ut status` is never a period behind.
            match feishu_rx.as_mut() {
                Some(rx) => {
                    tokio::select! {
                        _ = rx.changed() => {}
                        res = direct_rx.changed(), if direct_open => {
                            if res.is_err() {
                                direct_open = false;
                            }
                        }
                        () = tokio::time::sleep(EVERY) => {}
                    }
                }
                None => {
                    tokio::select! {
                        res = direct_rx.changed(), if direct_open => {
                            if res.is_err() {
                                direct_open = false;
                            }
                        }
                        () = tokio::time::sleep(EVERY) => {}
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_0600_in_a_0700_dir_and_read_back() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = UtHome::new(dir.path());
        let p = path(&home);
        // Above any pid_max (Linux ≤ 2^22, macOS 99 999): never a live process. A small pid like 7 is a
        // real process on a CI container and broke this test there.
        let s = StatusFile {
            pid: i32::MAX as u32,
            updated_at: now_ms(),
            feishu: feishu_text(Err(FeishuOff::NoCredentials)),
            relay: relay_text(LinkState::Off),
            ..StatusFile::default()
        };
        write(&p, &s).unwrap();
        assert_eq!(read(&p).unwrap(), s);
        assert!(s.is_fresh(now_ms()));
        assert!(!s.is_fresh(now_ms() + STALE_MS + 1));
        assert!(!s.is_fresh(now_ms() - 60_000), "clock went back: not fresh");
        assert!(!s.pid_alive(), "an impossible pid is not alive");
        let me = StatusFile {
            pid: std::process::id(),
            ..s.clone()
        };
        assert!(me.pid_alive());
        // A leftover temp file with a loose mode does not loosen the next write.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let tmp = p.parent().unwrap().join(".status.json.tmp");
            std::fs::write(&tmp, "x").unwrap();
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
            write(&p, &s).unwrap();
        }
        remove(&p);
        assert!(read(&p).is_none());
        write(&p, &s).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&p), 0o600);
            assert_eq!(mode(p.parent().unwrap()), 0o700);
        }
    }
}
