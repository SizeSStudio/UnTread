//! Content-addressed original storage and UTEV1 validation.

use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use thiserror::Error;

const MAX_DECOMPRESSED_BLOB_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultNamespace {
    Work,
    Personal,
}
impl VaultNamespace {
    fn as_str(self) -> &'static str {
        match self {
            Self::Work => "work",
            Self::Personal => "personal",
        }
    }
}
#[derive(Debug, Error)]
pub enum VaultError {
    #[error("invalid sha256")]
    InvalidHash,
    #[error("blob hash mismatch: expected {expected}, got {actual}")]
    HashMismatch { expected: String, actual: String },
    #[error("invalid UTEV1 header")]
    InvalidHeader,
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// Decode a legacy vault file when needed and verify its content-addressed hash.
///
/// Legacy vault files may be gzip-compressed while their database hash names the
/// uncompressed content. The decompressed size cap keeps malformed archives from
/// making verification allocate without bound.
pub fn verify_blob_bytes(raw: &[u8], expected_sha256: &str) -> Result<Vec<u8>, VaultError> {
    let expected = expected_sha256.to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(VaultError::InvalidHash);
    }

    let raw_actual = hex::encode(Sha256::digest(raw));
    if raw_actual == expected {
        return Ok(raw.to_vec());
    }

    if raw.starts_with(&[0x1f, 0x8b])
        && let Ok(decoded) = decode_gzip(raw)
    {
        let decoded_actual = hex::encode(Sha256::digest(&decoded));
        if decoded_actual == expected {
            return Ok(decoded);
        }
        return Err(VaultError::HashMismatch {
            expected,
            actual: decoded_actual,
        });
    }

    Err(VaultError::HashMismatch {
        expected,
        actual: raw_actual,
    })
}

fn decode_gzip(raw: &[u8]) -> Result<Vec<u8>, ()> {
    let mut decoder = GzDecoder::new(raw);
    let mut decoded = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let count = decoder.read(&mut buffer).map_err(|_| ())?;
        if count == 0 {
            return Ok(decoded);
        }
        let new_len = decoded.len().checked_add(count).ok_or(())?;
        if new_len > MAX_DECOMPRESSED_BLOB_BYTES {
            return Err(());
        }
        decoded.extend_from_slice(&buffer[..count]);
    }
}

#[derive(Debug, Clone)]
pub struct FileBlobStore {
    root: PathBuf,
}

/// Compatibility name for callers that refer to the content-addressed store as a vault.
pub type Vault = FileBlobStore;

impl FileBlobStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
    pub fn path_for(&self, namespace: VaultNamespace, sha256: &str) -> Result<PathBuf, VaultError> {
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(VaultError::InvalidHash);
        };
        Ok(self
            .root
            .join(namespace.as_str())
            .join(&sha256[..2])
            .join(sha256))
    }
    pub fn put(&self, namespace: VaultNamespace, data: &[u8]) -> Result<String, VaultError> {
        let hash = hex::encode(Sha256::digest(data));
        let path = self.path_for(namespace, &hash)?;
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        if !path.exists() {
            std::fs::write(&path, data)?;
        }
        self.verify(namespace, &hash)?;
        Ok(hash)
    }
    pub fn verify(&self, namespace: VaultNamespace, sha256: &str) -> Result<(), VaultError> {
        let path = self.path_for(namespace, sha256)?;
        let data = std::fs::read(path)?;
        verify_blob_bytes(&data, sha256).map(|_| ())
    }
    pub fn get(&self, namespace: VaultNamespace, sha256: &str) -> Result<Vec<u8>, VaultError> {
        let path = self.path_for(namespace, sha256)?;
        let data = std::fs::read(path)?;
        verify_blob_bytes(&data, sha256)
    }
    pub fn read_utev1(
        &self,
        namespace: VaultNamespace,
        sha256: &str,
    ) -> Result<Vec<u8>, VaultError> {
        let path = self.path_for(namespace, sha256)?;
        let data = std::fs::read(path)?;
        if data.len() < 5 || &data[..5] != b"UTEV1" {
            return Err(VaultError::InvalidHeader);
        };
        self.verify(namespace, sha256)?;
        Ok(data)
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn content_addressed_and_namespaced() {
        let d = tempfile::TempDir::new().unwrap();
        let s = FileBlobStore::new(d.path());
        let h = s.put(VaultNamespace::Work, b"UTEV1 data").unwrap();
        assert!(s.verify(VaultNamespace::Work, &h).is_ok());
        assert!(s.verify(VaultNamespace::Personal, &h).is_err());
        assert!(s.read_utev1(VaultNamespace::Work, &h).is_ok());
        assert_eq!(s.get(VaultNamespace::Work, &h).unwrap(), b"UTEV1 data");
    }

    #[test]
    fn gzip_blob_is_verified_and_returned_decompressed() {
        let d = tempfile::TempDir::new().unwrap();
        let s = FileBlobStore::new(d.path());
        let plaintext = b"legacy gzip blob";
        let hash = hex::encode(Sha256::digest(plaintext));
        let path = s.path_for(VaultNamespace::Work, &hash).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, gzip(plaintext)).unwrap();

        assert!(s.verify(VaultNamespace::Work, &hash).is_ok());
        assert_eq!(s.get(VaultNamespace::Work, &hash).unwrap(), plaintext);
    }

    #[test]
    fn corrupt_or_wrong_gzip_fails_closed() {
        let d = tempfile::TempDir::new().unwrap();
        let s = FileBlobStore::new(d.path());
        let expected = hex::encode(Sha256::digest(b"expected plaintext"));
        let path = s.path_for(VaultNamespace::Work, &expected).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, gzip(b"wrong plaintext")).unwrap();
        assert!(matches!(
            s.get(VaultNamespace::Work, &expected),
            Err(VaultError::HashMismatch { .. })
        ));

        std::fs::write(path, b"\x1f\x8bcorrupt").unwrap();
        assert!(matches!(
            s.get(VaultNamespace::Work, &expected),
            Err(VaultError::HashMismatch { .. })
        ));
    }

    #[test]
    fn expected_hash_is_normalized_and_validated() {
        let data = b"hash input";
        let lower = hex::encode(Sha256::digest(data));
        assert_eq!(
            verify_blob_bytes(data, &lower.to_ascii_uppercase()).unwrap(),
            data
        );
        assert!(matches!(
            verify_blob_bytes(data, "not-a-hash"),
            Err(VaultError::InvalidHash)
        ));
    }
}
