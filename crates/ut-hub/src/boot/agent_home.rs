//! `agent-home` (memory git, `self/`) at `$UT_HOME/agent-home` (`docs/tech/v030/ut-home.md`).
//!
//! - Opened (or `git init`ed) at start, reconciled with `ut.db`, holding the cross-process write lock: a
//!   second hub on the same home fails here instead of corrupting the repo.
//! - `self.yaml` lives at `agent-home/self.yaml` (what `MemoryRepo::read_self_profile` reads). The cutover
//!   copies the TS `self.yaml` next to `config/` or into it; if the repo has none yet, the first start
//!   commits that copy into the repo once ※ and leaves the original where it was. Nothing of its content
//!   is logged.
//! - Agents reach all of it only through the `untread` MCP (12 §3.1); [`super::McpParts`] carries it there.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::home::UtHome;
use crate::mcp::redact::SecretRegistry;
use crate::memory::{MemoryError, MemoryRepo};
use crate::store::Store;

/// The repo path for the owner's birth info and lens settings.
pub const SELF_YAML: &str = "self.yaml";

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
    import_self_yaml(&repo, &self_yaml_sources(home)).await?;
    let has_self = repo.read_page(SELF_YAML).await?.is_some()
        || repo.read_page("self/profile.yaml").await?.is_some();
    tracing::info!(path = %repo.root().display(), self_profile = has_self, "agent-home open");
    Ok(Arc::new(repo))
}

async fn import_self_yaml(repo: &MemoryRepo, sources: &[PathBuf]) -> Result<(), MemoryError> {
    if repo.read_page(SELF_YAML).await?.is_some() {
        return Ok(());
    }
    for src in sources {
        let Some(text) = read_if_file(src) else {
            continue;
        };
        repo.write_page(
            SELF_YAML,
            &text,
            "import self.yaml at first start (cutover)",
        )
        .await?;
        tracing::info!(from = %src.display(), "self.yaml imported into agent-home");
        return Ok(());
    }
    Ok(())
}

fn read_if_file(p: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(p).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    std::fs::read_to_string(p)
        .ok()
        .filter(|t| !t.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::StoreOptions;

    #[tokio::test]
    async fn imports_a_cutover_self_yaml_once_and_keeps_the_original() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = UtHome::new(dir.path());
        std::fs::create_dir_all(home.config_dir()).unwrap();
        let fake = "birth:\n  date: 2000-01-01\n  place: Nowhere\n";
        std::fs::write(home.config_dir().join(SELF_YAML), fake).unwrap();
        let store = Store::open(home.db(), StoreOptions::default()).unwrap();
        let repo = open(&home, store.clone(), Arc::new(SecretRegistry::new()))
            .await
            .unwrap();
        let page = repo.read_page(SELF_YAML).await.unwrap().unwrap();
        assert_eq!(page.content, fake);
        assert!(home.config_dir().join(SELF_YAML).exists());
        assert!(repo.read_self_profile().await.unwrap().is_some());

        // A later edit in the repo wins over the old copy on the next start.
        repo.write_page(SELF_YAML, "birth: {}\n", "edit")
            .await
            .unwrap();
        drop(repo);
        let repo = open(&home, store, Arc::new(SecretRegistry::new()))
            .await
            .unwrap();
        assert_eq!(
            repo.read_page(SELF_YAML).await.unwrap().unwrap().content,
            "birth: {}\n"
        );
    }

    #[tokio::test]
    async fn a_second_hub_on_the_same_home_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = UtHome::new(dir.path());
        let store = Store::open(home.db(), StoreOptions::default()).unwrap();
        let _first = open(&home, store.clone(), Arc::new(SecretRegistry::new()))
            .await
            .unwrap();
        let second = open(&home, store, Arc::new(SecretRegistry::new())).await;
        assert!(matches!(second, Err(MemoryError::Locked)));
    }
}
