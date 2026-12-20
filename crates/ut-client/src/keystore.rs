//! Device Ed25519 identity keys stored exclusively in OS-encrypted keychains via `keyring-core`
//! (`docs/tech/12-rust-migration.md` §5.1, §7.1, §7.2 G5).
//!
//! Security invariants:
//! - Device private seeds NEVER leave the device, NEVER serialize to plaintext disk, and NEVER
//!   appear in `Debug` output or logs.
//! - `KeystoreBackend::PlaintextOrUnavailable` is strictly refused.
//! - Unpairing deletes the private seed from the OS keychain immediately.

use std::fmt;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use keyring_core::CredentialStore;
use thiserror::Error;
use ut_protocol::api::types::{AuthChallenge, AuthProof, DeviceId, HubId, auth_transcript};
use zeroize::Zeroizing;

use crate::platform::KeystoreBackend;

/// Keychain service identifier under which UnTread stores per-hub Ed25519 device seeds.
pub const KEYCHAIN_SERVICE: &str = "com.untread.device-key";

/// Errors raised during device key generation, OS keychain I/O, or challenge signing.
#[derive(Debug, Error)]
pub enum KeystoreError {
    #[error("系统钥匙串不可用，拒绝明文落盘保存设备私钥")]
    UnavailableBackend,
    #[error("随机数生成失败：{0}")]
    Randomness(String),
    #[error("钥匙串访问失败：{0}")]
    Keyring(String),
    #[error("钥匙串中未找到该主的设备私钥")]
    KeyNotFound,
    #[error("钥匙串中已存在该主的设备私钥，请先解除配对后再重新配对")]
    KeyAlreadyExists,
    #[error("钥匙串中的私钥长度非法（期望 32 字节，实际 {0} 字节）")]
    InvalidKeyLength(usize),
    #[error("挑战 nonce 解码失败：{0}")]
    InvalidNonce(String),
    #[error("签名校验失败：{0}")]
    InvalidSignature(String),
}

/// Device Ed25519 keypair whose 32-byte private seed is zeroized on drop and redacted in `Debug`.
pub struct DeviceKeypair {
    seed: Zeroizing<[u8; 32]>,
    public_key: [u8; 32],
}

impl DeviceKeypair {
    /// Generates a fresh Ed25519 keypair from the OS CSPRNG.
    pub fn generate() -> Result<Self, KeystoreError> {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).map_err(|e| KeystoreError::Randomness(e.to_string()))?;
        Ok(Self::from_seed(seed))
    }

    /// Reconstructs the keypair from a 32-byte Ed25519 seed (takes ownership and wraps in `Zeroizing`).
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let signing = SigningKey::from_bytes(&seed);
        let public_key = signing.verifying_key().to_bytes();
        Self {
            seed: Zeroizing::new(seed),
            public_key,
        }
    }

    /// Returns the raw 32-byte Ed25519 public key.
    pub const fn public_key_bytes(&self) -> &[u8; 32] {
        &self.public_key
    }

    /// Returns the base64-encoded Ed25519 public key sent in `PairRequest.public_key`.
    pub fn public_key_base64(&self) -> String {
        BASE64.encode(self.public_key)
    }

    /// Signs a hub [`AuthChallenge`] bound to the Noise NK `handshake_hash` (`auth_transcript`).
    pub fn sign_challenge(
        &self,
        device_id: DeviceId,
        handshake_hash: &[u8; 32],
        challenge: &AuthChallenge,
    ) -> Result<AuthProof, KeystoreError> {
        let nonce_bytes = BASE64
            .decode(challenge.nonce.as_bytes())
            .map_err(|e| KeystoreError::InvalidNonce(e.to_string()))?;
        let transcript = auth_transcript(handshake_hash, &challenge.hub_id, &nonce_bytes);
        let signing = SigningKey::from_bytes(&self.seed);
        let sig: Signature = signing.sign(&transcript);
        Ok(AuthProof {
            device_id,
            signature: BASE64.encode(sig.to_bytes()),
        })
    }

    fn seed_bytes(&self) -> &[u8; 32] {
        &self.seed
    }
}

impl fmt::Debug for DeviceKeypair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceKeypair")
            .field("public_key", &self.public_key_base64())
            .field("seed", &"[REDACTED]")
            .finish()
    }
}

/// Verifies an [`AuthProof`] against `public_key_b64`, `handshake_hash`, and `challenge`.
pub fn verify_auth_proof(
    public_key_b64: &str,
    handshake_hash: &[u8; 32],
    challenge: &AuthChallenge,
    proof: &AuthProof,
) -> Result<(), KeystoreError> {
    let pk_bytes = BASE64
        .decode(public_key_b64.as_bytes())
        .map_err(|e| KeystoreError::InvalidSignature(e.to_string()))?;
    let pk_arr: [u8; 32] = pk_bytes
        .try_into()
        .map_err(|_| KeystoreError::InvalidSignature("bad public key length".to_owned()))?;
    let verifying = VerifyingKey::from_bytes(&pk_arr)
        .map_err(|e| KeystoreError::InvalidSignature(e.to_string()))?;

    let sig_bytes = BASE64
        .decode(proof.signature.as_bytes())
        .map_err(|e| KeystoreError::InvalidSignature(e.to_string()))?;
    let sig = Signature::from_slice(&sig_bytes)
        .map_err(|e| KeystoreError::InvalidSignature(e.to_string()))?;

    let nonce_bytes = BASE64
        .decode(challenge.nonce.as_bytes())
        .map_err(|e| KeystoreError::InvalidNonce(e.to_string()))?;
    let transcript = auth_transcript(handshake_hash, &challenge.hub_id, &nonce_bytes);
    verifying
        .verify(&transcript, &sig)
        .map_err(|e| KeystoreError::InvalidSignature(e.to_string()))
}

/// OS keychain wrapper holding per-`hub_id` Ed25519 device private keys via `keyring-core`.
#[derive(Clone)]
pub struct DeviceKeyStore {
    backend: KeystoreBackend,
    is_mock: bool,
    fail_writes: bool,
    store: Arc<CredentialStore>,
}

impl fmt::Debug for DeviceKeyStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceKeyStore")
            .field("backend", &self.backend)
            .field("is_mock", &self.is_mock)
            .finish()
    }
}

impl DeviceKeyStore {
    /// Opens the platform's native OS keychain store (macOS Keychain / Windows DPAPI / Linux Secret Service).
    ///
    /// Strictly refuses to fall back to plaintext disk storage.
    /// Panics in test builds (`cfg(test)` or feature `test-guard`) so tests can never touch the
    /// host's real OS keychain.
    pub fn open_native() -> Result<Self, KeystoreError> {
        if cfg!(any(test, feature = "test-guard")) {
            panic!(
                "tests must never open the real OS keychain; inject DeviceKeyStore::new_mock(...)"
            );
        }
        #[cfg(target_os = "macos")]
        {
            let store = apple_native_keyring_store::keychain::Store::new()
                .map_err(|e| KeystoreError::Keyring(e.to_string()))?;
            Ok(Self {
                backend: KeystoreBackend::MacOsKeychain,
                is_mock: false,
                fail_writes: false,
                store,
            })
        }
        #[cfg(target_os = "windows")]
        {
            let store = windows_native_keyring_store::Store::new()
                .map_err(|e| KeystoreError::Keyring(e.to_string()))?;
            Ok(Self {
                backend: KeystoreBackend::WindowsDpapi,
                is_mock: false,
                fail_writes: false,
                store,
            })
        }
        #[cfg(target_os = "linux")]
        {
            let store = dbus_secret_service_keyring_store::Store::new()
                .map_err(|e| KeystoreError::Keyring(e.to_string()))?;
            Ok(Self {
                backend: KeystoreBackend::LinuxSecretService,
                is_mock: false,
                fail_writes: false,
                store,
            })
        }
        #[cfg(target_os = "android")]
        {
            let store = crate::ffi::open_android_keystore_store()
                .map_err(KeystoreError::Keyring)?;
            Ok(Self {
                backend: KeystoreBackend::AndroidHardwareKeystore,
                is_mock: false,
                fail_writes: false,
                store,
            })
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "android"
        )))]
        {
            Err(KeystoreError::UnavailableBackend)
        }
    }

    /// Creates an in-memory mock `keyring-core` store for automated unit/Headless tests
    /// (never touches the host's real OS Keychain during `cargo test`).
    pub fn new_mock(backend: KeystoreBackend) -> Result<Self, KeystoreError> {
        if !backend.can_hold_device_key() {
            return Err(KeystoreError::UnavailableBackend);
        }
        let store =
            keyring_core::mock::Store::new().map_err(|e| KeystoreError::Keyring(e.to_string()))?;
        Ok(Self {
            backend,
            is_mock: true,
            fail_writes: false,
            store,
        })
    }

    /// Creates an in-memory mock store whose `set_secret` always fails (tests N6 rollback/revocation).
    #[cfg(test)]
    pub(crate) fn new_mock_failing_writes(backend: KeystoreBackend) -> Result<Self, KeystoreError> {
        let mut s = Self::new_mock(backend)?;
        s.fail_writes = true;
        Ok(s)
    }

    pub const fn backend(&self) -> KeystoreBackend {
        self.backend
    }

    /// Returns `true` if this store is backed by an in-memory mock rather than the OS keychain.
    pub const fn is_mock(&self) -> bool {
        self.is_mock
    }

    /// Persists an already-generated [`DeviceKeypair`] for `hub_id` ONLY if no key currently
    /// exists for `hub_id`, preventing silent overwrites of existing paired identities.
    pub fn store_if_absent(
        &self,
        hub_id: &HubId,
        keypair: &DeviceKeypair,
    ) -> Result<(), KeystoreError> {
        if !self.backend.can_hold_device_key() {
            return Err(KeystoreError::UnavailableBackend);
        }
        match self.load(hub_id) {
            Ok(_) => return Err(KeystoreError::KeyAlreadyExists),
            Err(KeystoreError::KeyNotFound) => {}
            Err(err) => return Err(err),
        }
        if self.fail_writes {
            return Err(KeystoreError::Keyring(
                "simulated OS keychain write failure".to_owned(),
            ));
        }
        let entry = self
            .store
            .build(KEYCHAIN_SERVICE, &account_name(hub_id), None)
            .map_err(|e| KeystoreError::Keyring(e.to_string()))?;
        entry
            .set_secret(keypair.seed_bytes())
            .map_err(|e| KeystoreError::Keyring(e.to_string()))?;
        Ok(())
    }

    /// Generates a brand new Ed25519 keypair for `hub_id` and persists the seed in the OS keychain.
    pub fn generate_and_store(&self, hub_id: &HubId) -> Result<DeviceKeypair, KeystoreError> {
        if !self.backend.can_hold_device_key() {
            return Err(KeystoreError::UnavailableBackend);
        }
        let keypair = DeviceKeypair::generate()?;
        let entry = self
            .store
            .build(KEYCHAIN_SERVICE, &account_name(hub_id), None)
            .map_err(|e| KeystoreError::Keyring(e.to_string()))?;
        entry
            .set_secret(keypair.seed_bytes())
            .map_err(|e| KeystoreError::Keyring(e.to_string()))?;
        Ok(keypair)
    }

    /// Loads an existing Ed25519 keypair for `hub_id` from the OS keychain.
    pub fn load(&self, hub_id: &HubId) -> Result<DeviceKeypair, KeystoreError> {
        if !self.backend.can_hold_device_key() {
            return Err(KeystoreError::UnavailableBackend);
        }
        let entry = self
            .store
            .build(KEYCHAIN_SERVICE, &account_name(hub_id), None)
            .map_err(|e| KeystoreError::Keyring(e.to_string()))?;
        let raw = match entry.get_secret() {
            Ok(bytes) => Zeroizing::new(bytes),
            Err(keyring_core::Error::NoEntry) => return Err(KeystoreError::KeyNotFound),
            Err(err) => return Err(KeystoreError::Keyring(err.to_string())),
        };
        let seed: [u8; 32] = raw
            .as_slice()
            .try_into()
            .map_err(|_| KeystoreError::InvalidKeyLength(raw.len()))?;
        Ok(DeviceKeypair::from_seed(seed))
    }

    /// Deletes the device private key for `hub_id` from the OS keychain (called on unpair).
    pub fn delete(&self, hub_id: &HubId) -> Result<(), KeystoreError> {
        let entry = self
            .store
            .build(KEYCHAIN_SERVICE, &account_name(hub_id), None)
            .map_err(|e| KeystoreError::Keyring(e.to_string()))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(err) => Err(KeystoreError::Keyring(err.to_string())),
        }
    }
}

fn account_name(hub_id: &HubId) -> String {
    format!("hub:{}", hub_id.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plaintext_backend_is_strictly_rejected() {
        assert!(matches!(
            DeviceKeyStore::new_mock(KeystoreBackend::PlaintextOrUnavailable),
            Err(KeystoreError::UnavailableBackend)
        ));
    }

    #[test]
    #[should_panic(expected = "real OS keychain")]
    fn open_native_is_blocked_in_test_builds() {
        let _ = DeviceKeyStore::open_native();
    }

    #[test]
    fn keypair_debug_redacts_seed_and_signs_auth_transcript_bound_to_noise_hash() {
        let store = DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("mock store");
        let hub_id = HubId::from("hub-test-01");
        let kp = store.generate_and_store(&hub_id).expect("gen+store");

        let debug_str = format!("{kp:?}");
        assert!(debug_str.contains("[REDACTED]"));

        let loaded = store.load(&hub_id).expect("load");
        assert_eq!(loaded.public_key_bytes(), kp.public_key_bytes());

        let h1 = [0x11u8; 32];
        let h2 = [0x22u8; 32];
        let challenge = AuthChallenge {
            hub_id: hub_id.clone(),
            nonce: BASE64.encode([0x55u8; 32]),
        };
        let proof = loaded
            .sign_challenge(DeviceId::from("dev-1"), &h1, &challenge)
            .expect("sign");

        assert!(verify_auth_proof(&loaded.public_key_base64(), &h1, &challenge, &proof).is_ok());
        // Signature must not verify under a different Noise handshake hash (channel binding).
        assert!(verify_auth_proof(&loaded.public_key_base64(), &h2, &challenge, &proof).is_err());

        // Unpair deletes key completely.
        store.delete(&hub_id).expect("delete");
        assert!(matches!(
            store.load(&hub_id),
            Err(KeystoreError::KeyNotFound)
        ));
    }
}
