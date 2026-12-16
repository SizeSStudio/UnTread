//! Pairing links made on the hub's own machine (§触6.7): the first device has nobody to invite it, and
//! the owner on the server may want one without a client at hand.
//!
//! - The link only ever goes to `$UT_HOME/pair-link` (0600, written whole via a temp file + rename),
//!   never to stdout or the journal.
//! - While no client is paired the hub keeps a valid client link there: an expired one is replaced.
//! - `ut pair-link [--node]` drops `pair-link.request`; the hub answers with a fresh link of that role.
//!   The CLI never opens `ut.db` for writing.
//! - A link that was used or expired is deleted.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ut_protocol::api::types::{DeviceRole, SecretToken};

use crate::api::Api;
use crate::home::UtHome;
use crate::store::StoreError;

/// How often the hub looks at the request file and the current link.
pub const POLL: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
pub enum PairLinkError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("store: {0}")]
    Store(#[from] StoreError),
}

/// What one [`PairLinks::step`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// A new link is in the file (`requested` = the owner asked with `ut pair-link`).
    Wrote {
        role: DeviceRole,
        requested: bool,
    },
    /// The link in the file was used or expired; the file is gone.
    Removed,
    /// No pairing address is configured (no relay, no loopback), so no link can be made.
    Unavailable,
}

/// The hub side. Holds the link it last wrote, in memory only.
pub struct PairLinks {
    api: Api,
    home: UtHome,
    current: Option<SecretToken>,
}

impl PairLinks {
    /// Adopts a link a previous run left in the file if it is still usable; removes it otherwise.
    pub async fn new(api: Api, home: UtHome) -> Result<Self, PairLinkError> {
        let mut me = Self {
            api,
            home,
            current: None,
        };
        let path = me.home.pair_link();
        if let Ok(raw) = std::fs::read_to_string(&path) {
            let link = SecretToken(raw.trim().to_owned());
            if me.api.invite_open(&link).await? {
                me.current = Some(link);
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
        Ok(me)
    }

    /// Runs [`step`](Self::step) every [`POLL`] until aborted.
    pub fn spawn(mut self) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(POLL).await;
                match self.step().await {
                    Ok(Step::Wrote { role, .. }) => tracing::info!(
                        path = %self.home.pair_link().display(),
                        role = ?role,
                        "pairing link written (10 min, single use)"
                    ),
                    Ok(Step::Removed) => tracing::info!("pairing link used or expired; removed"),
                    Ok(_) => {}
                    Err(e) => tracing::warn!(error = %e, "pairing link upkeep failed"),
                }
            }
        })
    }

    /// One pass: answer a request, retire a used / expired link, keep one for an unpaired hub.
    pub async fn step(&mut self) -> Result<Step, PairLinkError> {
        let req = self.home.pair_link_request();
        if let Ok(body) = std::fs::read_to_string(&req) {
            let _ = std::fs::remove_file(&req);
            let role = if body.trim() == "node" {
                DeviceRole::Node
            } else {
                DeviceRole::Client
            };
            return self.write(role, true).await;
        }
        if let Some(link) = &self.current
            && !self.api.invite_open(link).await?
        {
            self.current = None;
            let _ = std::fs::remove_file(self.home.pair_link());
            if self.clients().await? > 0 {
                return Ok(Step::Removed);
            }
        }
        if self.current.is_none() && self.clients().await? == 0 {
            return self.write(DeviceRole::Client, false).await;
        }
        Ok(Step::Nothing)
    }

    async fn clients(&self) -> Result<i64, StoreError> {
        self.api
            .store()
            .read(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM devices WHERE role = 'client' AND removed_at IS NULL",
                    [],
                    |r| r.get(0),
                )
                .map_err(StoreError::from)
            })
            .await
    }

    async fn write(&mut self, role: DeviceRole, requested: bool) -> Result<Step, PairLinkError> {
        let Some((link, _expires)) = self.api.invite(role).await? else {
            return Ok(Step::Unavailable);
        };
        write_private(&self.home.pair_link(), link.0.as_bytes())?;
        self.current = Some(link);
        Ok(Step::Wrote { role, requested })
    }
}

/// `body` into `path`, mode 0600, appearing whole (temp file in the same directory, then rename).
fn write_private(path: &Path, body: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = tmp_name(path);
    let res = (|| {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(body)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

fn tmp_name(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.{}.tmp", std::process::id()))
}

/// `ut pair-link`: asks the running hub for a link and waits for it. Returns the file it is in; never
/// reads or prints the link itself. A request nobody answered is withdrawn.
pub fn request(
    home: &UtHome,
    role: DeviceRole,
    wait: Duration,
) -> std::io::Result<Option<PathBuf>> {
    let link = home.pair_link();
    let before = std::fs::metadata(&link).and_then(|m| m.modified()).ok();
    let req = home.pair_link_request();
    let body = match role {
        DeviceRole::Node => b"node".as_slice(),
        _ => b"client".as_slice(),
    };
    write_private(&req, body)?;
    let deadline = std::time::Instant::now() + wait;
    while std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
        let now = std::fs::metadata(&link).and_then(|m| m.modified()).ok();
        if !req.exists() && now.is_some() && now != before {
            return Ok(Some(link));
        }
    }
    let _ = std::fs::remove_file(&req);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{ApiOptions, HubKeys};
    use crate::config::roles::{RoleTable, RolesHandle};
    use crate::lane::{LaneSpec, Lanes};
    use crate::store::{Store, StoreOptions};

    async fn setup(dir: &tempfile::TempDir) -> (Api, UtHome) {
        let home = UtHome::new(dir.path());
        let store = Store::open(home.db(), StoreOptions::default()).unwrap();
        let lanes = Lanes::new(store.clone());
        lanes.ensure(LaneSpec::main()).await.unwrap();
        let mut opts = ApiOptions::new(home.blobs());
        opts.invite_url = Some("ws://127.0.0.1:7840/v1/api".into());
        let api = Api::builder(
            store,
            lanes,
            RolesHandle::fixed(RoleTable::defaults()),
            HubKeys::generate().unwrap(),
            opts,
        )
        .build();
        (api, home)
    }

    async fn exec(api: &Api, sql: &'static str) {
        api.store()
            .write(move |tx| {
                tx.execute_batch(sql)?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn keeps_a_link_while_unpaired_and_replaces_an_expired_one() {
        let dir = tempfile::TempDir::new().unwrap();
        let (api, home) = setup(&dir).await;
        let mut links = PairLinks::new(api.clone(), home.clone()).await.unwrap();
        assert_eq!(
            links.step().await.unwrap(),
            Step::Wrote {
                role: DeviceRole::Client,
                requested: false
            }
        );
        let first = std::fs::read_to_string(home.pair_link()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(home.pair_link())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(links.step().await.unwrap(), Step::Nothing);
        // Expired, nobody paired: a new one replaces it.
        exec(&api, "UPDATE device_invites SET expires_at = 0").await;
        assert!(matches!(links.step().await.unwrap(), Step::Wrote { .. }));
        let second = std::fs::read_to_string(home.pair_link()).unwrap();
        assert_ne!(first, second);
        // A restarted hub adopts the still-valid link instead of minting another.
        let mut again = PairLinks::new(api.clone(), home.clone()).await.unwrap();
        assert_eq!(again.step().await.unwrap(), Step::Nothing);
        // No temp files left.
        let stray = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(stray, 0);
    }

    #[tokio::test]
    async fn used_links_are_removed_and_requests_answered() {
        let dir = tempfile::TempDir::new().unwrap();
        let (api, home) = setup(&dir).await;
        let mut links = PairLinks::new(api.clone(), home.clone()).await.unwrap();
        links.step().await.unwrap();
        // The link is used: a client exists now, so the file goes and nothing replaces it.
        exec(
            &api,
            "UPDATE device_invites SET used_by = 'dev_x', used_at = 1;
             INSERT INTO devices(id, public_key, name, platform, role, created_at)
             VALUES ('dev_x', 'pk', 'Test laptop', 'macos', 'client', 0);",
        )
        .await;
        assert_eq!(links.step().await.unwrap(), Step::Removed);
        assert!(!home.pair_link().exists());
        assert_eq!(links.step().await.unwrap(), Step::Nothing);
        // `ut pair-link --node` while the hub runs.
        let h2 = home.clone();
        let waiter =
            std::thread::spawn(move || request(&h2, DeviceRole::Node, Duration::from_secs(5)));
        let wrote = loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            match links.step().await.unwrap() {
                Step::Nothing => continue,
                other => break other,
            }
        };
        assert_eq!(
            wrote,
            Step::Wrote {
                role: DeviceRole::Node,
                requested: true
            }
        );
        assert_eq!(waiter.join().unwrap().unwrap(), Some(home.pair_link()));
        assert!(!home.pair_link_request().exists());
    }

    #[test]
    fn an_unanswered_request_is_withdrawn() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = UtHome::new(dir.path());
        assert_eq!(
            request(&home, DeviceRole::Client, Duration::from_millis(300)).unwrap(),
            None
        );
        assert!(!home.pair_link_request().exists());
    }
}
