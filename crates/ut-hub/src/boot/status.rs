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
    pub nodes: Vec<NodeStatus>,
    pub outbox_sender: bool,
    pub approval_cards: bool,
    pub triage: bool,
    pub card_stream: bool,
    pub agent_home: bool,
}

impl StatusFile {
    pub fn is_fresh(&self, now: i64) -> bool {
        now - self.updated_at <= STALE_MS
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
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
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

async fn sample(src: &Sources, started_at: i64) -> StatusFile {
    let devices: Vec<(String, String)> = src
        .store
        .read(|c| {
            let mut st = c.prepare(
                "SELECT id, name FROM devices WHERE role = 'node' AND removed_at IS NULL ORDER BY name",
            )?;
            Ok::<_, StoreError>(
                st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            )
        })
        .await
        .unwrap_or_default();
    let nodes = devices
        .into_iter()
        .map(|(id, name)| {
            let live = src.nodes.live(&DeviceId(id));
            NodeStatus {
                name,
                online: live.online,
                running_sessions: live.running_sessions,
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
    StatusFile {
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").into(),
        started_at,
        updated_at: now_ms(),
        feishu: feishu_text(src.feishu.as_ref().map(|rx| *rx.borrow()).map_err(|o| *o)),
        relay: relay_text(src.api.relay_state()),
        nodes,
        outbox_sender,
        approval_cards,
        triage,
        card_stream,
        agent_home,
    }
}

pub fn spawn(src: Sources) -> tokio::task::JoinHandle<()> {
    let started_at = now_ms();
    tokio::spawn(async move {
        let file = path(&src.home);
        let mut warned = false;
        let mut feishu_rx = src.feishu.as_ref().ok().cloned();
        loop {
            let s = sample(&src, started_at).await;
            let f = file.clone();
            match tokio::task::spawn_blocking(move || write(&f, &s)).await {
                Ok(Ok(())) => warned = false,
                Ok(Err(e)) if !warned => {
                    tracing::warn!(error = %e, "writing run/status.json failed; `ut status` will say the hub is down");
                    warned = true;
                }
                _ => {}
            }
            // Also rewrite at once when the Feishu link changes, so `ut status` is never a period behind.
            match feishu_rx.as_mut() {
                Some(rx) => {
                    tokio::select! {
                        _ = rx.changed() => {}
                        () = tokio::time::sleep(EVERY) => {}
                    }
                }
                None => tokio::time::sleep(EVERY).await,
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
        let s = StatusFile {
            pid: 7,
            updated_at: now_ms(),
            feishu: feishu_text(Err(FeishuOff::NoCredentials)),
            relay: relay_text(LinkState::Off),
            ..StatusFile::default()
        };
        write(&p, &s).unwrap();
        assert_eq!(read(&p).unwrap(), s);
        assert!(s.is_fresh(now_ms()));
        assert!(!s.is_fresh(now_ms() + STALE_MS + 1));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&p), 0o600);
            assert_eq!(mode(p.parent().unwrap()), 0o700);
        }
    }
}
