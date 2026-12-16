//! The paired hub, remembered across restarts (#378): the [`HubProfile`] (hub id, endpoint with the
//! pinned hub key, device id) as one owner-only JSON file. No secret goes here: the device's private
//! key stays in the OS keychain ([`crate::keystore::DeviceKeyStore`], #356).

use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::connection::HubProfile;

const FILE: &str = "paired-hub.json";

/// Where the desktop keeps its paired profile and per-hub caches.
#[derive(Debug, Clone)]
pub struct PairedProfileStore {
    dir: PathBuf,
}

impl PairedProfileStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// `UT_DESKTOP_HOME`, else the platform's per-user app data dir. `None` without a home.
    ///
    /// Panics in test builds (`cfg(test)` or feature `test-guard`) so tests can never touch the
    /// host's real desktop profile directory.
    pub fn default_dir() -> Option<PathBuf> {
        if cfg!(any(test, feature = "test-guard")) {
            panic!(
                "tests must never read the real desktop profile dir; inject PairedProfileStore::new(tempdir.path())"
            );
        }
        if let Some(d) = std::env::var_os("UT_DESKTOP_HOME") {
            return Some(PathBuf::from(d));
        }
        #[cfg(target_os = "windows")]
        {
            std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("UnTread").join("desktop"))
        }
        #[cfg(target_os = "macos")]
        {
            std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join("Library/Application Support/UnTread/desktop"))
        }
        #[cfg(target_os = "android")]
        {
            crate::ffi::android_app_files_dir().map(|d| d.join("untread"))
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "android")))]
        {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/ut/desktop"))
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The per-hub cache root next to the profile.
    pub fn cache_dir(&self) -> PathBuf {
        self.dir.join("cache")
    }

    /// Device-local non-secret preferences store next to `paired-hub.json`.
    pub fn preferences_store(&self) -> crate::preferences::PreferencesStore {
        crate::preferences::PreferencesStore::new(self.dir.clone())
    }

    /// The saved profile; `None` if there is none or it doesn't parse (treated as unpaired).
    pub fn load(&self) -> Option<HubProfile> {
        let raw = std::fs::read(self.dir.join(FILE)).ok()?;
        serde_json::from_slice(&raw).ok()
    }

    /// Saves `profile` (owner-only directory and file, written to a temp file and renamed).
    pub fn save(&self, profile: &HubProfile) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let body = serde_json::to_vec_pretty(profile).map_err(std::io::Error::other)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)?;
        tmp.write_all(&body)?;
        tmp.as_file().sync_all()?;
        // NamedTempFile is created 0600 on unix.
        tmp.persist(self.dir.join(FILE)).map_err(|e| e.error)?;
        Ok(())
    }

    /// Forgets the paired hub (unpair).
    pub fn clear(&self) -> std::io::Result<()> {
        match std::fs::remove_file(self.dir.join(FILE)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HubProfileKind;
    use crate::connection::HubEndpoint;
    use ut_protocol::api::types::{DeviceId, HubId};

    #[test]
    fn saves_loads_and_clears_without_secrets() {
        let dir = tempfile::TempDir::new().unwrap();
        let s = PairedProfileStore::new(dir.path());
        assert!(s.load().is_none());
        let p = HubProfile {
            hub_id: HubId::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            label: "test hub".into(),
            kind: HubProfileKind::LocalSelfHosted,
            endpoint: HubEndpoint::Relay {
                url: "wss://relay.example.invalid".into(),
                hub_static_pub: [7; 32],
            },
            device_id: Some(DeviceId::from("dev-1")),
        };
        s.save(&p).unwrap();
        assert_eq!(s.load(), Some(p));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
            assert_eq!(dir_mode & 0o077, 0, "profile dir must be owner-only (0700)");
            let mode = std::fs::metadata(dir.path().join(FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "owner-only");
        }
        s.clear().unwrap();
        assert!(s.load().is_none());
    }

    #[test]
    #[should_panic(expected = "real desktop profile dir")]
    fn default_dir_is_blocked_in_test_builds() {
        let _ = PairedProfileStore::default_dir();
    }
}
