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
    /// `private(32) || public(32)`.
    pub fn load_or_create(path: &Path) -> Result<Self, KeyError> {
        if path.exists() {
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
        keys.save(path)?;
        Ok(keys)
    }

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
        let mut f = opts.open(path)?;
        f.write_all(line.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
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
        }
    }
}
