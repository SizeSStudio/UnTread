//! `$UT_HOME` layout (12 §9.2: `UT_HOME`, default `~/.config/ut`; `/srv/ut` on the VPS via the unit's env).

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UtHome {
    root: PathBuf,
}

impl UtHome {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// `$UT_HOME`, else `$HOME/.config/ut`. `None` only if neither is set.
    pub fn from_env() -> Option<Self> {
        if let Some(p) = std::env::var_os("UT_HOME").filter(|v| !v.is_empty()) {
            return Some(Self::new(p));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|h| Self::new(Path::new(&h).join(".config").join("ut")))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn db(&self) -> PathBuf {
        self.root.join("ut.db")
    }

    /// Instance config (not in the repo): `roles.yaml`, `jobs.yaml`, …
    pub fn config_dir(&self) -> PathBuf {
        self.root.join("config")
    }

    pub fn roles_yaml(&self) -> PathBuf {
        self.config_dir().join("roles.yaml")
    }

    /// Content-addressed large payloads (`blob:<sha256>`, schema.md「大载荷」).
    pub fn blobs(&self) -> PathBuf {
        self.root.join("blobs")
    }
}
