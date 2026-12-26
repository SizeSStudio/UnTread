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
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|h| Self::new(Path::new(&h).join(".config").join("ut")))?;
        // A bare `ut` on a machine whose real home lives elsewhere used to read an empty default
        // silently ("offline"); say which home was picked so nobody mistakes it for the real KB.
        if let Some(hint) = home.implicit_default_hint() {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| eprintln!("{hint}"));
        }
        Some(home)
    }

    /// Hint for an implicit (no `UT_HOME`, no `--home`) default home that holds no KB.
    pub fn implicit_default_hint(&self) -> Option<String> {
        (!self.root.join("ut-kb.sqlite").exists()).then(|| {
            format!(
                "ut: UT_HOME is not set; using default home {} (no ut-kb.sqlite there). \
                 Set UT_HOME or pass --home to use your real home.",
                self.root.display()
            )
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Creates `$UT_HOME` as 0700, or tightens it to 0700: it holds `ut.db` (message text), the agent-home
    /// with `self/`, and the hub's keys. The unit's `UMask=0077` covers the VPS; this covers a Mac with
    /// the default umask.
    pub fn ensure_private_root(&self) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.root)?;
            let meta = std::fs::metadata(&self.root)?;
            if meta.permissions().mode() & 0o077 != 0 {
                std::fs::set_permissions(&self.root, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(&self.root)?;
        Ok(())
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

    /// Optional external project routing & alias overlay (`$UT_HOME/config/project-aliases.yaml`).
    pub fn project_aliases_yaml(&self) -> PathBuf {
        self.config_dir().join("project-aliases.yaml")
    }

    /// The hub's Noise static keypair (0600); `hub_id` is derived from its public half (G5).
    pub fn hub_key(&self) -> PathBuf {
        self.root.join("hub.key")
    }

    /// Token this hub registers with on the relay (`/v1/hub`), one line, 0600. Written by the owner.
    pub fn relay_token(&self) -> PathBuf {
        self.config_dir().join("relay.token")
    }

    /// The current pairing link made on this machine (0600, one line).
    pub fn pair_link(&self) -> PathBuf {
        self.root.join("pair-link")
    }

    /// `ut pair-link` drops this (body: `client` / `node`); the running hub answers with a fresh link.
    pub fn pair_link_request(&self) -> PathBuf {
        self.root.join("pair-link.request")
    }

    /// The hub's own credentials (`KEY=VALUE`, 0600, owned by the hub account). Read once at start
    /// ([`crate::boot::secrets`]); never handed to anything else.
    pub fn secrets_env(&self) -> PathBuf {
        self.root.join("secrets.env")
    }

    /// Content-addressed large payloads (`blob:<sha256>`, schema.md「大载荷」).
    pub fn blobs(&self) -> PathBuf {
        self.root.join("blobs")
    }

    /// The memory git repo (`agent-home`: memory pages, `self/`, `rules.md`), created on first start.
    pub fn agent_home(&self) -> PathBuf {
        self.root.join("agent-home")
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn implicit_default_hint_only_when_kb_missing() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = super::UtHome::new(dir.path());
        assert!(
            home.implicit_default_hint()
                .unwrap()
                .contains("UT_HOME is not set")
        );
        std::fs::write(dir.path().join("ut-kb.sqlite"), b"").unwrap();
        assert!(home.implicit_default_hint().is_none());
    }
}
