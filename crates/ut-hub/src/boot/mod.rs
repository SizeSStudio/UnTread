//! Composition of the whole hub (hub-boot). `bin/ut_hub.rs` opens the store, roles, node link and
//! `/api/v1`; everything else the product needs is started here so the binary stays a few lines:
//!
//! 1. [`Boot::load`], before anything opens: `secrets.env` (refuse to start on a loose or foreign file)
//!    and `config/` settings. Secrets (and the relay token) go into the process's one [`SecretRegistry`]
//!    at once; the binary builds `UntreadMcp` with that same registry.
//! 2. [`Boot::start`], after the API is built: timers with their handlers, and the services added by the
//!    later hub-boot PRs. Returns [`Services`], which owns every task; dropping it stops them.
//!
//! Layout and key names: `docs/tech/v030/ut-home.md`.

pub mod feishu_in;
mod private_file;
pub mod secrets;
pub mod settings;
pub mod triage;

use std::collections::HashMap;
use std::sync::Arc;

use crate::api::Api;
use crate::config::roles::RolesHandle;
use crate::feishu::client::ConnectionState;
use crate::feishu::ingest::NoopCardSink;
use crate::home::UtHome;
use crate::lane::Lanes;
use crate::mcp::redact::SecretRegistry;
use crate::node::NodeHub;
use crate::store::Store;
use crate::timers::{TimerClock, Timers};

pub use feishu_in::{FeishuApp, FeishuIn, FeishuOff};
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
    /// `Err` = why Feishu is not running.
    pub feishu: Result<FeishuIn, FeishuOff>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Services {
    /// Feishu long-connection state, or why it is off.
    pub fn feishu_state(&self) -> Result<ConnectionState, FeishuOff> {
        self.feishu
            .as_ref()
            .map(|f| f.handle.state())
            .map_err(|o| *o)
    }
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
        // The one registry of the process: `UntreadMcp` scrubs tool output with it (bin/ut_hub.rs).
        let registry = Arc::new(SecretRegistry::new());
        secrets.register(&registry);
        // The relay token has no fixed prefix either: only masked if registered. The relay uses the
        // file's first line (`api::relay::RelayConfig::from_file`), so register line by line: the
        // whole multi-line file would never match the token that is actually sent (#378 round 2).
        if let Ok(t) = std::fs::read_to_string(home.relay_token()) {
            let t = zeroize::Zeroizing::new(t);
            for line in t.lines().map(str::trim).filter(|l| !l.is_empty()) {
                registry.register(line);
            }
        }
        if !secrets.skipped_lines().is_empty() {
            tracing::warn!(lines = ?secrets.skipped_lines(), "secrets.env: lines that are not KEY=VALUE were skipped");
        }
        // Known names only: an unknown "key" may be a piece of a value split across lines.
        let names: Vec<&str> = secrets.known_key_names().collect();
        tracing::info!(count = names.len(), others = secrets.other_key_count(), keys = ?names, "secrets.env loaded");
        Ok(Self {
            home: home.clone(),
            secrets,
            settings,
            registry,
        })
    }

    pub async fn start(&self, deps: Deps) -> Result<Services, BootError> {
        let mut tasks = Vec::new();
        let app = FeishuApp::from_boot(
            &self.settings,
            self.secrets.feishu_app(),
            self.secrets.redactor(),
        )?;
        let feishu = match &app {
            Ok(app) => Ok(FeishuIn::start(
                app,
                &self.settings,
                deps.store.clone(),
                Arc::new(NoopCardSink),
                None,
                Vec::new(),
            )?),
            Err(off) => {
                tracing::info!("feishu {}", off.as_str());
                Err(*off)
            }
        };
        if feishu.is_ok() && self.settings.hub.triage.enabled != Some(false) {
            tasks.push(triage::spawn_loop(
                deps.store.clone(),
                deps.lanes.clone(),
                Arc::new(deps.nodes.clone()),
                deps.roles.clone(),
                self.settings.triage(),
                self.settings.triage_interval(),
            ));
        }

        let timers = Timers::new(deps.store.clone(), TimerClock::from_env());
        tasks.push(timers.spawn(HashMap::new()));
        Ok(Services {
            timers,
            feishu,
            tasks,
        })
    }
}
