//! Composition of the whole hub (hub-boot). `bin/ut_hub.rs` opens the store, roles, node link and
//! `/api/v1`; everything else the product needs is started here so the binary stays a few lines:
//!
//! 1. [`Boot::load`], before anything opens: `secrets.env` (refuse to start on a loose or foreign file)
//!    and `config/` settings. Secrets go into the MCP [`SecretRegistry`] at once.
//! 2. [`Boot::start`], after the API is built: timers with their handlers, and the services added by the
//!    later hub-boot PRs. Returns [`Services`], which owns every task; dropping it stops them.
//!
//! Layout and key names: `docs/tech/v030/ut-home.md`.

pub mod secrets;
pub mod settings;

use std::collections::HashMap;
use std::sync::Arc;

use crate::api::Api;
use crate::config::roles::RolesHandle;
use crate::home::UtHome;
use crate::lane::Lanes;
use crate::mcp::redact::SecretRegistry;
use crate::node::NodeHub;
use crate::store::Store;
use crate::timers::{TimerClock, Timers};

pub use secrets::{Secrets, SecretsError};
pub use settings::{FeishuMode, Settings, SettingsError};

#[derive(Debug, thiserror::Error)]
pub enum BootError {
    #[error(transparent)]
    Secrets(#[from] SecretsError),
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error("{0}")]
    Start(String),
}

/// What [`Boot::load`] read. `Debug` shows key names only.
#[derive(Debug)]
pub struct Boot {
    pub home: UtHome,
    pub secrets: Secrets,
    pub settings: Settings,
    /// Every secret value, for the MCP layer's scrubbing (shared with `UntreadMcp`).
    pub registry: Arc<SecretRegistry>,
}

/// What the hub binary already opened.
#[derive(Clone)]
pub struct Deps {
    pub store: Store,
    pub lanes: Lanes,
    pub roles: RolesHandle,
    pub api: Api,
    pub nodes: NodeHub,
}

/// Running services. Dropping it aborts their tasks.
pub struct Services {
    pub timers: Timers,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Services {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

impl Boot {
    pub fn load(home: &UtHome) -> Result<Self, BootError> {
        let secrets = Secrets::load(&home.secrets_env())?;
        let settings = Settings::load(home)?;
        let registry = Arc::new(SecretRegistry::new());
        secrets.register(&registry);
        if !secrets.skipped_lines().is_empty() {
            tracing::warn!(lines = ?secrets.skipped_lines(), "secrets.env: lines that are not KEY=VALUE were skipped");
        }
        let names: Vec<&str> = secrets.key_names().collect();
        tracing::info!(count = names.len(), keys = ?names, "secrets.env loaded");
        Ok(Self {
            home: home.clone(),
            secrets,
            settings,
            registry,
        })
    }

    pub async fn start(&self, deps: Deps) -> Result<Services, BootError> {
        let timers = Timers::new(deps.store.clone(), TimerClock::from_env());
        let tasks = vec![timers.spawn(HashMap::new())];
        Ok(Services { timers, tasks })
    }
}
