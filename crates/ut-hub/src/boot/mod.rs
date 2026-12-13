//! Composition of the whole hub (hub-boot). `bin/ut_hub.rs` opens the store, roles, node link and
//! `/api/v1`; everything else the product needs is started here so the binary stays a few lines:
//!
//! 1. [`Boot::load`], before anything opens: `secrets.env` (refuse to start on a loose or foreign file)
//!    and `config/` settings. Secrets (and the relay token) go into the process's one [`SecretRegistry`]
//!    at once; the binary builds `UntreadMcp` with that same registry.
//! 2. [`Boot::start`], after the API is built: the outbox, its sender and approval cards, the Feishu long
//!    connection with backfill, triage, CardKit streaming of DM replies, the "on it" reaction on the
//!    owner's DM, `jobs.yaml` and the timers with their handlers. Returns [`Services`], which owns every task; dropping it stops them.
//!
//! Layout and key names: `docs/tech/v030/ut-home.md`.

pub mod agent_home;
pub mod feishu_in;
pub mod feishu_out;
pub mod jobs;
mod private_file;
pub mod secrets;
pub mod settings;
pub mod status;
pub mod stream;
pub mod triage;

use std::sync::Arc;

use crate::api::Api;
use crate::config::roles::RolesHandle;
use crate::feishu::client::ConnectionState;
use crate::feishu::ingest::NoopCardSink;
use crate::home::UtHome;
use crate::lane::Lanes;
use crate::mcp::redact::SecretRegistry;
use crate::node::NodeHub;
use crate::outbox::Outbox;
use crate::store::{Store, StoreError};
use crate::timers::Timers;

pub use feishu_in::{FeishuApp, FeishuIn, FeishuOff};
pub use feishu_out::FeishuOut;
pub use secrets::{Secrets, SecretsError};
pub use settings::{FeishuMode, Settings, SettingsError};

#[derive(Debug, thiserror::Error)]
pub enum BootError {
    #[error(transparent)]
    Secrets(#[from] SecretsError),
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error("agent-home: {0}")]
    AgentHome(#[from] crate::memory::MemoryError),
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

/// What the whole process shares and must exist before `/api/v1` and the `untread` MCP service are built
/// ([`Boot::open`], right after `ut.db`): there is exactly one of each, and every user of it gets this one.
#[derive(Clone)]
pub struct Core {
    /// The hub's one outbox: the MCP `OutboxPort`, the client command hooks, the sender and the approval
    /// cards all use it, so a write on any path wakes the same card loop and sender.
    pub outbox: Outbox,
    /// `agent-home` (memory git, `self/`), write-locked for this process. Opened exactly once.
    pub memory: Arc<crate::memory::MemoryRepo>,
}

impl Core {
    /// `/api/v1` command hooks: outbox (`OutboxRetry`, `ApprovalDecide`, `OutboxEdit`,
    /// `OutboxPreflight`, `OutboxAiRevise` wake-ups) + projects (`ProjectAdd`, `ProjectGroupSet`,
    /// `ProjectPatrolNow`, `ActionRun`).
    pub fn api_hooks(&self) -> Arc<dyn crate::api::CommandHooks> {
        Arc::new(crate::api::CompositeHooks::new(vec![
            Arc::new(crate::outbox::OutboxHooks::new(self.outbox.clone())),
            Arc::new(crate::config::hooks::ProjectHooks::default()),
        ]))
    }

    /// Same as [`Self::api_hooks`], wired with the hub's [`Lanes`] handle so `ProjectPatrolNow`
    /// and `ActionRun` also call `lanes.wake()` immediately after commit.
    pub fn api_hooks_with_lanes(&self, lanes: Lanes) -> Arc<dyn crate::api::CommandHooks> {
        self.api_hooks_with_lanes_and_capture(lanes, None)
    }

    pub fn api_hooks_with_lanes_and_capture(
        &self,
        lanes: Lanes,
        capture: Option<Arc<crate::kb::CaptureQueue>>,
    ) -> Arc<dyn crate::api::CommandHooks> {
        let project_hooks = crate::config::hooks::ProjectHooks::new(lanes);
        let project_hooks =
            capture.map_or(project_hooks.clone(), |q| project_hooks.with_capture(q));
        Arc::new(crate::api::CompositeHooks::new(vec![
            Arc::new(crate::outbox::OutboxHooks::new(self.outbox.clone())),
            Arc::new(project_hooks),
        ]))
    }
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
    /// The hub's one outbox (the MCP layer's `OutboxPort` must be this instance: cards watch its signal).
    pub outbox: Outbox,
    /// Sender and approval cards; `None` in shadow mode.
    pub out: Option<FeishuOut>,
    /// `Err` = why Feishu is not running.
    pub feishu: Result<FeishuIn, FeishuOff>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    home: UtHome,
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

impl Services {
    /// Orderly stop on SIGTERM, bounded by `grace`:
    /// 1. the Feishu long connection sends its close frame (Feishu then stops routing events to this
    ///    connection; a hard drop would split events between it and the next hub for a while, log.md P3);
    /// 2. the sender finishes the pass it is in (no send is cut off mid-call and left `unknown`);
    /// 3. `run/status.json` is removed, so `ut status` says "not running" at once;
    /// 4. every other task is stopped (drop).
    pub async fn shutdown(mut self, grace: std::time::Duration) {
        let deadline = tokio::time::Instant::now() + grace;
        // Status first: from now on the hub is going away, whatever else takes time.
        for t in &self.tasks {
            t.abort();
        }
        status::remove(&status::path(&self.home));
        if let Ok(f) = &self.feishu {
            let mut st = f.handle.subscribe_state();
            f.handle.shutdown();
            let closed = tokio::time::timeout_at(
                deadline,
                st.wait_for(|s| matches!(s, ConnectionState::Closed | ConnectionState::Failed)),
            )
            .await;
            if closed.is_err() {
                tracing::warn!("feishu long connection did not close in time");
            }
        }
        if let Some(out) = self.out.take()
            && tokio::time::timeout_at(deadline, out.quiesce())
                .await
                .is_err()
        {
            tracing::warn!("outbox sender was still in a pass at shutdown");
        }
        // Again: an aborted status writer may still have finished a write in flight.
        status::remove(&status::path(&self.home));
        tracing::info!("services stopped");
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

    /// The process-wide instances ([`Core`]); call once, right after the store opens and before the seat
    /// ticker, the dispatcher or any connection: the agent-home lock refuses a second hub on the same home
    /// before it has done anything else.
    pub async fn open(&self, store: &Store) -> Result<Core, BootError> {
        let memory = agent_home::open(&self.home, store.clone(), self.registry.clone()).await?;
        // The owner is addressable (`owner`, their name) from the first send on, even on a fresh
        // database where no Feishu message has named anyone yet.
        if let Some(open_id) = self.settings.owner_feishu.clone() {
            let name = self.settings.owner_name.clone();
            store
                .write(move |tx| {
                    crate::outbox::seed_owner_name(tx, &open_id, name.as_deref())
                        .map_err(StoreError::from)
                })
                .await
                .map_err(|e| BootError::Start(format!("seeding the owner's name: {e}")))?;
        }
        Ok(Core {
            outbox: Outbox::new(store.clone()).with_owner(self.settings.owner_feishu.clone()),
            memory,
        })
    }

    /// The `untread` MCP service over this process's own instances: [`Core::outbox`], the locked
    /// [`Core::memory`] and the registry filled from `secrets.env` and the relay token. The token
    /// authority is the caller's (node link key). Build it once: the node link keeps the first.
    pub fn mcp(
        &self,
        core: &Core,
        store: Store,
        roles: RolesHandle,
        tokens: crate::mcp::TokenAuthority,
    ) -> crate::mcp::UntreadMcp {
        crate::mcp::UntreadMcp::new(
            store,
            tokens,
            roles,
            Arc::new(core.outbox.clone()),
            self.registry.clone(),
        )
        .with_memory(core.memory.clone())
        .with_kb(Arc::new(crate::kb::router_from_home(self.home.root())))
    }

    pub async fn start(&self, deps: Deps, core: &Core) -> Result<Services, BootError> {
        let settings = &self.settings;
        let shadow = settings.feishu_mode == FeishuMode::Shadow;
        let mut tasks = Vec::new();
        // One zone for the whole hub (timers, triage): `UT_TZ` > hub.yaml `tz` > system zone.
        let clock = settings.timer_clock();
        let outbox = core.outbox.clone();
        let app =
            FeishuApp::from_boot(settings, self.secrets.feishu_app(), self.secrets.redactor())?;

        // Out first: the long connection hands card clicks to the approval cards.
        let out = (!shadow).then(|| {
            let mut out = FeishuOut::build(&outbox, settings, app.as_ref().ok(), None);
            out.run(settings);
            out
        });
        if shadow {
            tracing::info!("outbox sender and approval cards off (shadow mode)");
        }

        let feishu = match &app {
            Ok(app) => {
                let (cards, updater, hooks) = match &out {
                    Some(o) => (o.card_sink(), o.updater(), o.reconnect_hooks()),
                    None => (None, None, Vec::new()),
                };
                Ok(FeishuIn::start(
                    app,
                    settings,
                    deps.store.clone(),
                    cards.unwrap_or_else(|| Arc::new(NoopCardSink)),
                    updater,
                    hooks,
                )?)
            }
            Err(off) => {
                tracing::info!("feishu {}", off.as_str());
                Err(*off)
            }
        };
        if let Ok(app) = &app {
            if settings.hub.triage.enabled != Some(false) {
                tasks.push(triage::spawn_loop(
                    deps.store.clone(),
                    deps.lanes.clone(),
                    Arc::new(deps.nodes.clone()),
                    deps.roles.clone(),
                    settings.triage(&clock),
                    settings.triage_interval(),
                ));
            }
            if let Some(cfg) = settings.ack_reaction() {
                tasks.push(crate::feishu::reaction::spawn(
                    deps.store.clone(),
                    Arc::new(app.api.clone()),
                    cfg,
                ));
            }
            if settings.hub.feishu.stream_replies != Some(false) {
                tasks.push(stream::spawn(
                    deps.api.clone(),
                    deps.store.clone(),
                    Arc::new(app.api.clone()),
                    settings.cardkit(),
                ));
            }
        }

        let timers = Timers::new(deps.store.clone(), clock.clone());
        let (jobs, problems) = jobs::read_jobs(&settings.config_dir.join("jobs.yaml"));
        for p in &problems {
            tracing::warn!("{p}");
        }
        let clock = timers.clock().clone();
        let active = deps
            .store
            .write(move |tx| jobs::sync_jobs_in_tx(tx, &jobs, &clock))
            .await
            .map_err(|e: StoreError| BootError::Start(format!("jobs.yaml: {e}")))?;
        tracing::info!(active, "jobs.yaml loaded");
        let handlers = jobs::handlers(
            out.as_ref().map(|o| o.kicker()),
            deps.nodes.clone(),
            deps.lanes.clone(),
        );
        tasks.push(timers.spawn_with_alerts(handlers, jobs::alert_sink(deps.lanes.clone())));

        // What only memory knows, for `ut status` (no secrets in it).
        let cards = out.as_ref().is_some_and(|o| o.cards.is_some());
        let feishu_on = feishu.is_ok();
        tasks.push(status::spawn(status::Sources {
            home: self.home.clone(),
            api: deps.api.clone(),
            nodes: deps.nodes.clone(),
            store: deps.store.clone(),
            feishu: feishu.as_ref().map(|f| f.state()).map_err(|o| *o),
            flags: [
                out.is_some(),
                cards,
                feishu_on && settings.hub.triage.enabled != Some(false),
                feishu_on && settings.hub.feishu.stream_replies != Some(false),
                true,
            ],
        }));
        Ok(Services {
            timers,
            outbox,
            out,
            feishu,
            tasks,
            home: self.home.clone(),
        })
    }
}
