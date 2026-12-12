//! Content-addressed original storage and UTEV1 validation.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use thiserror::Error;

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
#[derive(Debug, Clone)]
pub struct FileBlobStore {
    root: PathBuf,
}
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
        let actual = hex::encode(Sha256::digest(data));
        if actual != sha256.to_lowercase() {
            return Err(VaultError::HashMismatch {
                expected: sha256.into(),
                actual,
            });
        }
        Ok(())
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
    #[test]
    fn content_addressed_and_namespaced() {
        let d = tempfile::TempDir::new().unwrap();
        let s = FileBlobStore::new(d.path());
        let h = s.put(VaultNamespace::Work, b"UTEV1 data").unwrap();
        assert!(s.verify(VaultNamespace::Work, &h).is_ok());
        assert!(s.verify(VaultNamespace::Personal, &h).is_err());
        assert!(s.read_utev1(VaultNamespace::Work, &h).is_ok());
    }
}
