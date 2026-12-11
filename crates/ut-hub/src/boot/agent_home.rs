//! `agent-home` (memory git, `self/`) at `$UT_HOME/agent-home` (`docs/tech/v030/ut-home.md`).
//!
//! - Opened (or `git init`ed) once per process, by [`super::Boot::open`] right after `ut.db` and before
//!   the seat ticker, the dispatcher or anything that connects. It holds the cross-process write lock: a
//!   second hub on the same home fails here, before it has touched anything else. The `untread` MCP
//!   service gets this same instance ([`super::Boot::mcp`]); nothing else opens the repo.
//! - `self.yaml` lives at `agent-home/self.yaml` (what `MemoryRepo::read_self_profile` reads). The cutover
//!   copies the TS `self.yaml` to `$UT_HOME/` or `config/`. If the repo has neither `self.yaml` nor
//!   `self/profile.yaml`, the first start commits that copy once and renames the original to
//!   `self.yaml.imported` ※, so an owner who later deletes it from the repo does not see it come back.
//!   Import problems are warnings: the hub starts without it. Nothing of its content is logged.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::home::UtHome;
use crate::mcp::redact::SecretRegistry;
use crate::memory::{MemoryError, MemoryRepo};
use crate::store::Store;

/// The repo path for the owner's birth info and lens settings.
pub const SELF_YAML: &str = "self.yaml";
/// The older layout's profile; either one present means the repo already has a profile.
const SELF_PROFILE: &str = "self/profile.yaml";
/// What an imported original is renamed to.
pub const IMPORTED_SUFFIX: &str = ".imported";

/// Where a cutover copy of `self.yaml` may sit, in order.
pub fn self_yaml_sources(home: &UtHome) -> [PathBuf; 2] {
    [
        home.root().join(SELF_YAML),
        home.config_dir().join(SELF_YAML),
    ]
}

pub async fn open(
    home: &UtHome,
    store: Store,
    secrets: Arc<SecretRegistry>,
) -> Result<Arc<MemoryRepo>, MemoryError> {
    let repo = MemoryRepo::open(home.agent_home(), store, secrets).await?;
    if let Err(e) = import_self_yaml(&repo, &self_yaml_sources(home)).await {
        tracing::warn!(error = %e, "importing self.yaml into agent-home failed; starting without it");
    }
    let has_self = has_profile(&repo).await.unwrap_or(false);
    tracing::info!(path = %repo.root().display(), self_profile = has_self, "agent-home open");
    Ok(Arc::new(repo))
}

async fn has_profile(repo: &MemoryRepo) -> Result<bool, MemoryError> {
    Ok(repo.read_page(SELF_YAML).await?.is_some() || repo.read_page(SELF_PROFILE).await?.is_some())
}

async fn import_self_yaml(repo: &MemoryRepo, sources: &[PathBuf]) -> Result<(), MemoryError> {
    if has_profile(repo).await? {
        for src in sources.iter().filter(|s| s.exists()) {
            tracing::info!(path = %src.display(), "agent-home already has a profile; this copy is not imported (delete it)");
        }
        return Ok(());
    }
    for src in sources {
        let Some(text) = read_source(src) else {
            continue;
        };
        repo.write_page(
            SELF_YAML,
            &text,
            "import self.yaml at first start (cutover)",
        )
        .await?;
        let mut done = src.as_os_str().to_owned();
        done.push(IMPORTED_SUFFIX);
        match std::fs::rename(src, &done) {
            Ok(()) => {
                tracing::info!(from = %src.display(), "self.yaml imported into agent-home; the original was renamed to *.imported, delete it when you have checked")
            }
            Err(e) => {
                tracing::warn!(from = %src.display(), error = %e, "self.yaml imported, but renaming the original failed; delete it by hand")
            }
        }
        return Ok(());
    }
    Ok(())
}

/// The file's text, or `None` with a warning saying why it is skipped (never its content).
fn read_source(p: &Path) -> Option<String> {
    let meta = match std::fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!(path = %p.display(), error = %e, "self.yaml copy not readable; not imported");
            return None;
        }
    };
    if !meta.file_type().is_file() {
        tracing::warn!(path = %p.display(), "self.yaml copy is not a regular file (symlink?); not imported");
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            tracing::warn!(path = %p.display(), mode = format!("{mode:o}"), "self.yaml copy is readable by others; chmod 600 it (imported anyway)");
        }
    }
    match std::fs::read_to_string(p) {
        Ok(t) if !t.trim().is_empty() => Some(t),
        Ok(_) => {
            tracing::warn!(path = %p.display(), "self.yaml copy is empty; not imported");
            None
        }
        Err(e) => {
            tracing::warn!(path = %p.display(), error = %e, "self.yaml copy not readable; not imported");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::StoreOptions;

    const FAKE: &str = "birth:\n  date: 2000-01-01\n  place: Nowhere\n";

    fn home() -> (tempfile::TempDir, UtHome, Store) {
        let dir = tempfile::TempDir::new().unwrap();
        let home = UtHome::new(dir.path());
        std::fs::create_dir_all(home.config_dir()).unwrap();
        let store = Store::open(home.db(), StoreOptions::default()).unwrap();
        (dir, home, store)
    }

    #[tokio::test]
    async fn imports_once_renames_the_original_and_a_deletion_stays_deleted() {
        let (_d, home, store) = home();
        let src = home.config_dir().join(SELF_YAML);
        std::fs::write(&src, FAKE).unwrap();
        let repo = open(&home, store.clone(), Arc::new(SecretRegistry::new()))
            .await
            .unwrap();
        assert_eq!(
            repo.read_page(SELF_YAML).await.unwrap().unwrap().content,
            FAKE
        );
        assert!(repo.read_self_profile().await.unwrap().is_some());
        assert!(!src.exists());
        assert!(home.config_dir().join("self.yaml.imported").exists());

        // The owner deletes it from the repo by hand (`git rm` + commit); the next start does not bring
        // it back.
        drop(repo);
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(home.agent_home())
                    .args(args)
                    .status()
                    .unwrap()
                    .success(),
                "git {args:?}"
            );
        };
        git(&["rm", "-q", SELF_YAML]);
        git(&["commit", "-q", "-m", "owner removed it"]);
        let repo = open(&home, store, Arc::new(SecretRegistry::new()))
            .await
            .unwrap();
        assert!(repo.read_page(SELF_YAML).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn an_existing_profile_is_never_overwritten_by_a_stale_copy() {
        let (_d, home, store) = home();
        let repo = open(&home, store.clone(), Arc::new(SecretRegistry::new()))
            .await
            .unwrap();
        repo.write_page(SELF_PROFILE, "birth: {}\n", "newer")
            .await
            .unwrap();
        drop(repo);
        std::fs::write(home.root().join(SELF_YAML), FAKE).unwrap();
        let repo = open(&home, store, Arc::new(SecretRegistry::new()))
            .await
            .unwrap();
        assert!(repo.read_page(SELF_YAML).await.unwrap().is_none());
        assert!(home.root().join(SELF_YAML).exists(), "left alone, logged");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_symlinked_copy_is_skipped_and_the_hub_still_starts() {
        let (d, home, store) = home();
        let elsewhere = d.path().join("elsewhere.yaml");
        std::fs::write(&elsewhere, FAKE).unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.root().join(SELF_YAML)).unwrap();
        let repo = open(&home, store, Arc::new(SecretRegistry::new()))
            .await
            .unwrap();
        assert!(repo.read_page(SELF_YAML).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_second_hub_on_the_same_home_is_refused() {
        let (_d, home, store) = home();
        let _first = open(&home, store.clone(), Arc::new(SecretRegistry::new()))
            .await
            .unwrap();
        let second = open(&home, store, Arc::new(SecretRegistry::new())).await;
        assert!(matches!(second, Err(MemoryError::Locked)));
    }
}
