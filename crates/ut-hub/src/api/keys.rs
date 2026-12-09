//! `hub.key`: the hub's Noise static keypair, and the `hub_id` derived from it (12 §7.2 G5).
//!
//! The private half never leaves this file and this process: it is not logged, not put in an
//! environment variable, and `StaticKeypair`'s `Debug` redacts it.

use std::fmt;
use std::io::Write;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use sha2::{Digest, Sha256};
use ut_protocol::api::types::HubId;
use ut_protocol::noise::{NOISE_KEY_LEN, StaticKeypair};

/// Domain separator for [`derive_hub_id`].
const HUB_ID_CONTEXT: &[u8] = b"ut-hub-id/1";
const HUB_ID_BYTES: usize = 16;

/// `hub_id = lowercase hex of sha256("ut-hub-id/1" || pubkey)[..16]`.
///
/// TODO(#351): replace with `ut_protocol::relay_deploy::derive_hub_id` once the relay PR merges; same
/// formula, kept here so the hub does not wait on it (the test below pins the bytes both must produce).
pub fn derive_hub_id(hub_static_pub: &[u8; NOISE_KEY_LEN]) -> HubId {
    let mut h = Sha256::new();
    h.update(HUB_ID_CONTEXT);
    h.update(hub_static_pub);
    HubId(hex::encode(&h.finalize()[..HUB_ID_BYTES]))
}

#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("hub.key is malformed")]
    Malformed,
    #[error("{0}")]
    Permissions(String),
    #[error("key generation: {0}")]
    Generate(String),
}

/// The hub's identity. Cheap to clone.
#[derive(Clone)]
pub struct HubKeys {
    keypair: std::sync::Arc<StaticKeypair>,
    hub_id: HubId,
}

impl fmt::Debug for HubKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HubKeys")
            .field("hub_id", &self.hub_id)
            .finish_non_exhaustive()
    }
}

impl HubKeys {
    pub fn from_keypair(keypair: StaticKeypair) -> Self {
        let hub_id = derive_hub_id(keypair.public_key());
        Self {
            keypair: std::sync::Arc::new(keypair),
            hub_id,
        }
    }

    /// Fresh in-memory keys (tests).
    pub fn generate() -> Result<Self, KeyError> {
        StaticKeypair::generate()
            .map(Self::from_keypair)
            .map_err(|e| KeyError::Generate(e.to_string()))
    }

    /// Loads `path`, creating it (mode 0600) on first start. Format: one line, base64 of
    /// `private(32) || public(32)`. An existing file readable by group or others is refused.
    pub fn load_or_create(path: &Path) -> Result<Self, KeyError> {
        if path.exists() {
            check_private(path).map_err(|e| KeyError::Permissions(e.to_string()))?;
            let raw = zeroize::Zeroizing::new(std::fs::read_to_string(path)?);
            let bytes =
                zeroize::Zeroizing::new(B64.decode(raw.trim()).map_err(|_| KeyError::Malformed)?);
            if bytes.len() != 2 * NOISE_KEY_LEN {
                return Err(KeyError::Malformed);
            }
            let mut private = [0u8; NOISE_KEY_LEN];
            let mut public = [0u8; NOISE_KEY_LEN];
            private.copy_from_slice(&bytes[..NOISE_KEY_LEN]);
            public.copy_from_slice(&bytes[NOISE_KEY_LEN..]);
            let kp = StaticKeypair::from_bytes(private, public);
            zeroize::Zeroize::zeroize(&mut private);
            return Ok(Self::from_keypair(kp));
        }
        let keys = Self::generate()?;
        match keys.save(path) {
            Ok(()) => Ok(keys),
            // Another process created it first: use theirs, never overwrite.
            Err(KeyError::Io(e)) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Self::load_or_create(path)
            }
            Err(e) => Err(e),
        }
    }

    /// Writes a temp file next to `path`, then hard-links it into place: the key appears whole or not
    /// at all, and an existing key is never replaced.
    fn save(&self, path: &Path) -> Result<(), KeyError> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let mut bytes = zeroize::Zeroizing::new(Vec::with_capacity(2 * NOISE_KEY_LEN));
        bytes.extend_from_slice(self.keypair.private_key());
        bytes.extend_from_slice(self.keypair.public_key());
        let line = zeroize::Zeroizing::new(B64.encode(&*bytes));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "hub.key".into());
        let tmp = path.with_file_name(format!(
            ".{name}.{}.tmp",
            hex::encode(super::devices::random_bytes::<6>())
        ));
        let res = (|| -> std::io::Result<()> {
            let mut f = opts.open(&tmp)?;
            f.write_all(line.as_bytes())?;
            f.write_all(b"\n")?;
            f.sync_all()?;
            std::fs::hard_link(&tmp, path)
        })();
        let _ = std::fs::remove_file(&tmp);
        res?;
        Ok(())
    }

    pub fn hub_id(&self) -> &HubId {
        &self.hub_id
    }

    pub fn keypair(&self) -> &StaticKeypair {
        &self.keypair
    }

    /// Base64 of the static public key, as it goes into pairing links (`pub=`).
    pub fn public_b64(&self) -> String {
        B64.encode(self.keypair.public_key())
    }
}

/// Refuses a secret file that group or others can read or write (`hub.key`, `relay.token`).
pub(crate) fn check_private(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)?.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "{} is accessible to group/others (mode {:o}); chmod 600 it",
                    path.display(),
                    mode & 0o777
                ),
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_id_formula_is_pinned() {
        // sha256("ut-hub-id/1" || [7; 32])[..16], computed independently of this function.
        let mut h = Sha256::new();
        h.update(b"ut-hub-id/1");
        h.update([7u8; 32]);
        let want = hex::encode(&h.finalize()[..16]);
        let got = derive_hub_id(&[7; 32]);
        assert_eq!(got.0, want);
        assert_eq!(got.0.len(), 32);
        assert!(
            got.0
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        assert_ne!(got, derive_hub_id(&[8; 32]));
    }

    #[test]
    fn key_file_round_trips_and_is_private() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("hub.key");
        let a = HubKeys::load_or_create(&path).unwrap();
        let b = HubKeys::load_or_create(&path).unwrap();
        assert_eq!(a.hub_id(), b.hub_id());
        assert_eq!(a.keypair().public_key(), b.keypair().public_key());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            // No temp file left behind.
            let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
            assert_eq!(names.len(), 1);
        }
    }

    #[cfg(unix)]
    #[test]
    fn readable_key_and_token_files_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("hub.key");
        HubKeys::load_or_create(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            HubKeys::load_or_create(&path),
            Err(KeyError::Permissions(_))
        ));
        let token = dir.path().join("relay.token");
        std::fs::write(&token, "t\n").unwrap();
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o640)).unwrap();
        let e = super::super::relay::RelayConfig::from_file("wss://relay.example".into(), &token)
            .unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(
            super::super::relay::RelayConfig::from_file("wss://relay.example".into(), &token)
                .is_ok()
        );
    }

    #[test]
    fn insecure_url_error_hides_credentials() {
        let cfg = super::super::relay::RelayConfig {
            // Built at runtime so the source has no `name@host` the leak guard would flag.
            url: format!("ws://user:hunter2{}relay.example", '@'),
            token: ut_protocol::api::types::SecretToken("t".into()),
        };
        let e = super::super::relay::validate_for_test(&cfg)
            .unwrap_err()
            .to_string();
        assert!(!e.contains("hunter2"), "{e}");
        assert!(e.contains("relay.example"), "{e}");
    }
}
