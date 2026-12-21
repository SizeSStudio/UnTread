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
pub mod automations;
pub mod feishu_in;
pub mod feishu_out;
pub mod jobs;
pub mod mail_watch;
pub(crate) mod private_file;
pub mod runtime_settings;
pub mod secrets;
pub mod settings;
pub mod status;
pub mod stream;
pub mod triage;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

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
    /// Project-level recurring automation script runner.
    pub automations: Arc<automations::AutomationRunner>,
}

impl Core {
    /// `/api/v1` command hooks: outbox (`OutboxRetry`, `ApprovalDecide`, `OutboxEdit`,
    /// `OutboxPreflight`, `OutboxAiRevise` wake-ups) + projects (`ProjectAdd`, `ProjectGroupSet`,
    /// `ProjectPatrolNow`, `ActionRun`, `ProjectAutomationRun`, `ProjectAutomationToggle`).
    pub fn api_hooks(&self) -> Arc<dyn crate::api::CommandHooks> {
        Arc::new(crate::api::CompositeHooks::new(vec![
            Arc::new(crate::outbox::OutboxHooks::new(self.outbox.clone())),
            Arc::new(
                crate::config::hooks::ProjectHooks::default()
                    .with_automations(self.automations.clone()),
            ),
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
        self.api_hooks_with_lanes_and_capture_and_nodes(lanes, capture, None)
    }

    pub fn api_hooks_with_lanes_and_capture_and_nodes(
        &self,
        lanes: Lanes,
        capture: Option<Arc<crate::kb::CaptureQueue>>,
        nodes: Option<NodeHub>,
    ) -> Arc<dyn crate::api::CommandHooks> {
        let store = lanes.store().clone();
        let project_hooks = crate::config::hooks::ProjectHooks::new(lanes)
            .with_automations(self.automations.clone());
        let project_hooks =
            capture.map_or(project_hooks.clone(), |q| project_hooks.with_capture(q));
        Arc::new(crate::api::CompositeHooks::new(vec![
            Arc::new(if let Some(nodes) = nodes {
                crate::outbox::OutboxHooks::new(self.outbox.clone())
                    .with_answer_dispatch(store.clone(), nodes)
            } else {
                crate::outbox::OutboxHooks::new(self.outbox.clone())
            }),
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
    shutdown: watch::Sender<bool>,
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
        let _ = self.shutdown.send(true);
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
        let _ = self.shutdown.send(true);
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
        // Read-only KB queries may precede the first ingest, including on hubs with sync off.
        let kb_path = native_kb_db_path(self.home.root());
        if kb_path.is_file()
            && !matches!(
                tokio::task::spawn_blocking(move || upgrade_native_kb(&kb_path)).await,
                Ok(Ok(()))
            )
        {
            tracing::warn!("native KB upgrade unavailable; hub startup continues");
        }
        // The owner is addressable (`owner`, their name) from the first send on, even on a fresh
        // database where no Feishu message has named anyone yet.
        if let Some(open_id) = self.settings.owner_feishu.clone() {
            let name = self.settings.owner_name.clone();
            let name_for_kv = name.clone();
            store
                .write(move |tx| {
                    crate::outbox::seed_owner_name(tx, &open_id, name.as_deref())
                        .map_err(StoreError::from)?;
                    if let Some(n) = name_for_kv
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && let Ok(val) = serde_json::to_string(n)
                    {
                        tx.execute(
                            "INSERT INTO kv(key, value_json, updated_at) VALUES ('owner.display_name', ?1, ?2)
                             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
                            rusqlite::params![val, tx.now()],
                        )?;
                    }
                    Ok::<_, StoreError>(())
                })
                .await
                .map_err(|e| BootError::Start(format!("seeding the owner's name: {e}")))?;
        }
        // 12 §4.4: record this hub binary's running build into `version_reports` and settle any
        // pending `hub` deliveries whose commit / build_seq is now installed.
        let hub_ver = crate::api::hub_version();
        if let Err(e) = store
            .write(move |tx| {
                crate::deliveries::record_version_and_settle_in_tx(
                    tx,
                    crate::deliveries::HUB_VERSION_DEVICE_ID,
                    &hub_ver,
                )
                .map(|_| ())
                .map_err(StoreError::from)
            })
            .await
        {
            tracing::warn!(error = %e, "recording hub self version report failed");
        }
        let outbox = Outbox::new(store.clone()).with_owner(self.settings.owner_feishu.clone());
        Ok(Core {
            automations: Arc::new(
                automations::AutomationRunner::new(store.clone(), self.home.root().to_path_buf())
                    .with_outbox(outbox.clone()),
            ),
            outbox,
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
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let rt_handle = runtime_settings::RuntimeSettingsHandle::new(
            self.home.clone(),
            settings,
            deps.store.clone(),
            deps.lanes.clone(),
            deps.roles.clone(),
            feishu.is_ok(),
        );
        deps.api.attach_runtime_settings(rt_handle.clone());

        let observer_on = if settings.feishu_observer_can_spawn() {
            let obs_cfg = settings.feishu_observer_base(&clock);
            let observer = Arc::new(crate::feishu::observer::FeishuUserObserver::new(
                deps.store.clone(),
                Some(deps.lanes.clone()),
                obs_cfg,
                self.secrets.redactor(),
            ));
            tasks
                .push(observer.spawn_with_settings(rt_handle.subscribe(), shutdown_tx.subscribe()));
            let active = settings.feishu_observer_available(feishu.is_ok())
                && (settings.feishu_observe || settings.feishu_dm);
            tracing::info!(
                available = settings.feishu_observer_available(feishu.is_ok()),
                observe_groups = settings.feishu_observe,
                observe_dm = settings.feishu_dm,
                muted = settings.feishu_mute_chats.len(),
                "feishu user observer ready (hot-reload)"
            );
            active
        } else {
            false
        };

        if let Ok(app) = &app {
            tasks.push(crate::feishu::reaction::spawn_with_settings(
                deps.store.clone(),
                Arc::new(app.api.clone()),
                rt_handle.subscribe(),
                shutdown_tx.subscribe(),
            ));
            tasks.push(stream::spawn_with_settings(
                deps.api.clone(),
                deps.store.clone(),
                Arc::new(app.api.clone()),
                settings.cardkit(),
                rt_handle.subscribe(),
                shutdown_tx.subscribe(),
            ));
        }

        let timers = Timers::new(deps.store.clone(), clock.clone());
        rt_handle.attach_timers(timers.clone());
        let (jobs, problems) = jobs::read_jobs(&settings.config_dir.join("jobs.yaml"));
        for p in &problems {
            tracing::warn!("{p}");
        }
        let clock = timers.clock();
        let clock_jobs = clock.clone();
        let clock_auto = clock.clone();
        let active = deps
            .store
            .write(move |tx| jobs::sync_jobs_in_tx(tx, &jobs, &clock_jobs))
            .await
            .map_err(|e: StoreError| BootError::Start(format!("jobs.yaml: {e}")))?;
        let auto_active = deps
            .store
            .write(move |tx| {
                let _ = automations::clear_stale_running_in_tx(tx)?;
                automations::sync_automations_in_tx(tx, &clock_auto)
            })
            .await
            .map_err(|e: StoreError| BootError::Start(format!("project automations: {e}")))?;
        tracing::info!(active, auto_active, "timers synced");
        let rhythm_deps = crate::soul::rhythm::RhythmDeps {
            store: deps.store.clone(),
            lanes: deps.lanes.clone(),
            nodes: Arc::new(deps.nodes.clone()),
            roles: deps.roles.clone(),
            memory: deps.api.memory().cloned(),
            secrets: self.registry.clone(),
            rt_rx: rt_handle.subscribe(),
        };
        rt_handle.attach_rhythm(rhythm_deps.clone());
        let mut handlers = jobs::handlers_with_rhythm(
            out.as_ref().map(|o| o.kicker()),
            deps.nodes.clone(),
            deps.lanes.clone(),
            Some(rhythm_deps),
        );
        core.automations
            .attach_runtime(tokio::runtime::Handle::current());
        handlers.insert(
            crate::timers::TimerKind::Automation,
            core.automations.timer_handler(),
        );
        tasks.push(timers.spawn_with_alerts(handlers, jobs::alert_sink(deps.lanes.clone())));

        // Lightweight non-blocking incremental KB sync (capture drain + project_events).
        if let Some(interval) = parse_kb_sync_secs(std::env::var("UT_KB_SYNC_SECS").ok().as_deref())
        {
            let home_root = self.home.root().to_path_buf();
            let kb_db = native_kb_db_path(&home_root);
            let initial_delay = KB_SYNC_INITIAL_DELAY.min(interval);
            tasks.push(spawn_kb_sync_loop(
                home_root,
                kb_db,
                initial_delay,
                interval,
                shutdown_rx,
            ));
        }

        // External sources (`sources.yaml`): always spawn the hot-reloading scheduler so enabling
        // mail/git/plugins from Settings takes effect immediately without restarting `ut-hub`.
        let sources_on = match crate::sources::SourcesConfig::load(self.home.root()) {
            Ok(Some(cfg)) => {
                for p in cfg.problems() {
                    tracing::warn!("sources.yaml: {p}");
                }
                cfg.any_enabled()
            }
            Ok(None) => false,
            Err(e) => {
                tracing::warn!(error = %e, "sources.yaml not loaded; external sources start idle");
                false
            }
        };
        let src_ctx = crate::sources::SourcesContext::for_hub(
            self.home.root(),
            deps.store.clone(),
            settings.lark_cli_home(),
        );
        tasks.push(crate::sources::spawn_loop_with_reload(
            src_ctx,
            rt_handle.subscribe(),
            shutdown_tx.subscribe(),
        ));
        tasks.push(mail_watch::spawn_with_settings(
            deps.store.clone(),
            deps.lanes.clone(),
            native_kb_db_path(self.home.root()),
            rt_handle.subscribe(),
            shutdown_tx.subscribe(),
        ));
        tasks.push(crate::rule_review::spawn(
            deps.store.clone(),
            self.registry.clone(),
            rt_handle.subscribe(),
            shutdown_tx.subscribe(),
        ));
        tasks.push(crate::soul::spawn_soul_wake_loop(
            deps.store.clone(),
            rt_handle.subscribe(),
            shutdown_tx.subscribe(),
        ));
        if sources_on {
            tracing::info!("external sources on (sources.yaml, hot-reload)");
        }

        // Unified semantic triage loop (hot-reload: sits idle when `triage.enabled == false`).
        let triage_on = settings.hub.triage.enabled != Some(false)
            && (feishu.is_ok() || observer_on || sources_on);
        tasks.push(triage::spawn_loop_with_settings(
            deps.store.clone(),
            deps.lanes.clone(),
            Arc::new(deps.nodes.clone()),
            deps.roles.clone(),
            settings.triage(&clock),
            rt_handle.subscribe(),
            shutdown_tx.subscribe(),
        ));
        if let Some(l3_interval) =
            crate::kb::ontology_l3::parse_kb_l3_secs(std::env::var("UT_KB_L3_SECS").ok().as_deref())
        {
            tasks.push(crate::kb::ontology_l3::spawn_kb_l3_loop(
                deps.store.clone(),
                native_kb_db_path(self.home.root()),
                Arc::new(deps.nodes.clone()),
                deps.roles.clone(),
                l3_interval,
                shutdown_tx.subscribe(),
            ));
        }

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
                triage_on,
                feishu_on && settings.hub.feishu.stream_replies != Some(false),
                true,
            ],
        }));
        Ok(Services {
            timers,
            outbox,
            out,
            feishu,
            shutdown: shutdown_tx,
            tasks,
            home: self.home.clone(),
        })
    }
}

const DEFAULT_KB_SYNC_SECS: u64 = 300;
const KB_SYNC_INITIAL_DELAY: Duration = Duration::from_secs(15);

fn parse_kb_sync_secs(raw: Option<&str>) -> Option<Duration> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty());
    let Some(val) = trimmed else {
        return Some(Duration::from_secs(DEFAULT_KB_SYNC_SECS));
    };
    match val.parse::<u64>() {
        Ok(0) => None,
        Ok(secs) => Some(Duration::from_secs(secs)),
        Err(_) => {
            tracing::warn!(
                value = val,
                default_secs = DEFAULT_KB_SYNC_SECS,
                "UT_KB_SYNC_SECS is invalid; falling back to default"
            );
            Some(Duration::from_secs(DEFAULT_KB_SYNC_SECS))
        }
    }
}

fn upgrade_native_kb(path: &Path) -> Result<(), ut_kb::StoreError> {
    // Check the native layout read-only before opening a writer. A legacy KB is never a target.
    let conn = ut_kb::ReadPool::open(path)?.connection()?;
    let version: String = conn.query_row(
        "SELECT value FROM meta WHERE key='schema_version'
         AND EXISTS(SELECT 1 FROM pragma_table_info('artifacts') WHERE name='lifecycle')
         AND EXISTS(SELECT 1 FROM pragma_table_info('chunks') WHERE name='ordinal')",
        [],
        |r| r.get(0),
    )?;
    match version.as_str() {
        "1" | "2" | "3" | "4" => {
            drop(conn);
            ut_kb::Store::open(path)?;
            Ok(())
        }
        "5" => Ok(()),
        _ => Err(ut_kb::StoreError::Invalid("unsupported KB schema".into())),
    }
}

fn native_kb_db_path(home: &Path) -> PathBuf {
    std::env::var_os("UT_KB_DB")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("ut-kb.sqlite"))
}

fn spawn_kb_sync_loop(
    home: PathBuf,
    kb_db: PathBuf,
    initial_delay: Duration,
    interval: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if *shutdown.borrow() {
            return;
        }
        tokio::select! {
            () = tokio::time::sleep(initial_delay) => {}
            _ = shutdown.changed() => return,
        }
        loop {
            if *shutdown.borrow() {
                break;
            }
            if kb_db.is_file() {
                let home_dir = home.clone();
                let kb_path = kb_db.clone();
                let outcome = tokio::task::spawn_blocking(move || {
                    let capture = crate::kb::drain_capture_into_kb(&home_dir, &kb_path);
                    let events = crate::kb::sync_project_events_into_kb(&home_dir, &kb_path);
                    let ontology = crate::kb::sync_ontology_skeleton_if_needed(&kb_path);
                    (capture, events, ontology)
                })
                .await;
                match outcome {
                    Ok((capture_res, events_res, ontology_res)) => {
                        let capture_drained = match capture_res {
                            Ok(report) => report.drained,
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    "background KB capture drain failed; continuing"
                                );
                                0
                            }
                        };
                        let events_synced = match events_res {
                            Ok(report) => report.synced,
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    "background KB project events sync failed; continuing"
                                );
                                0
                            }
                        };
                        let ontology_updated = match ontology_res {
                            Ok(Some(report)) => {
                                tracing::info!(
                                    belongs_to = report.belongs_to_edges,
                                    participates_in = report.participates_in_edges,
                                    interacts_with = report.interacts_with_edges,
                                    owns_workstream = report.workstream_edges,
                                    "background KB ontology skeleton refreshed"
                                );
                                true
                            }
                            Ok(None) => false,
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    "background KB ontology refresh failed; continuing"
                                );
                                false
                            }
                        };
                        if capture_drained > 0 || events_synced > 0 || ontology_updated {
                            tracing::info!(
                                capture_drained,
                                events_synced,
                                ontology_updated,
                                "background KB incremental sync complete"
                            );
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "background KB sync blocking task failed; continuing"
                        );
                    }
                }
            }
            tokio::select! {
                () = tokio::time::sleep(interval) => {}
                _ = shutdown.changed() => break,
            }
        }
    })
}

#[cfg(test)]
mod kb_sync_tests {
    use super::*;
    use crate::kb::{CaptureQueue, count_pending_capture};
    use crate::store::{Store as HubStore, StoreError as HubStoreError, StoreOptions};
    use tempfile::TempDir;
    use ut_kb::model::AccessScope;
    use ut_kb::search;
    use ut_kb::store::{ReadPool, Store as KbStore};

    #[test]
    fn native_kb_upgrade_before_first_query_preserves_legacy_and_missing_dbs() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("index");
        assert!(upgrade_native_kb(&path).is_err());
        assert!(!path.exists());
        let db = KbStore::create(&path).unwrap();
        db.transaction(|tx| {
            tx.execute("UPDATE meta SET value='1' WHERE key='schema_version'", [])?;
            Ok(())
        })
        .unwrap();
        drop(db);
        upgrade_native_kb(&path).unwrap();
        let conn = ReadPool::open(&path).unwrap().connection().unwrap();
        let version: String = conn
            .query_row(
                "SELECT value FROM meta WHERE key='schema_version'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(version, "5");
        let legacy = dir.path().join("legacy");
        rusqlite::Connection::open(&legacy).unwrap().execute_batch(
            "CREATE TABLE meta(key TEXT,value TEXT); INSERT INTO meta VALUES('schema_version','1');
             CREATE TABLE artifacts(lifecycle_status TEXT); CREATE TABLE chunks(ord INTEGER);"
        ).unwrap();
        let before = std::fs::read(&legacy).unwrap();
        assert!(upgrade_native_kb(&legacy).is_err());
        assert_eq!(std::fs::read(&legacy).unwrap(), before);
    }

    #[test]
    fn parse_kb_sync_secs_defaults_disables_and_recovers() {
        assert_eq!(parse_kb_sync_secs(None), Some(Duration::from_secs(300)));
        assert_eq!(parse_kb_sync_secs(Some("")), Some(Duration::from_secs(300)));
        assert_eq!(parse_kb_sync_secs(Some("0")), None);
        assert_eq!(
            parse_kb_sync_secs(Some("45")),
            Some(Duration::from_secs(45))
        );
        assert_eq!(
            parse_kb_sync_secs(Some("not-a-number")),
            Some(Duration::from_secs(300))
        );
    }

    #[tokio::test]
    async fn background_kb_sync_skips_missing_kb_and_drains_when_present() {
        let dir = TempDir::new().unwrap();
        let kb_db = dir.path().join("ut-kb.sqlite");
        let queue = CaptureQueue::from_home(dir.path()).unwrap();
        queue
            .append_payload(
                "bg-cap-1",
                "owner@desktop",
                "project_event",
                "hub",
                1_765_000_000_000,
                "v1",
                "rust-v030",
                r#"{"title":"后台同步检查","text":"定时增量导入正常工作"}"#,
            )
            .unwrap();

        // 1. Without ut-kb.sqlite, background sync skips quietly and never creates it.
        let (tx, rx) = watch::channel(false);
        let handle = spawn_kb_sync_loop(
            dir.path().to_path_buf(),
            kb_db.clone(),
            Duration::from_millis(10),
            Duration::from_millis(20),
            rx,
        );
        tokio::time::sleep(Duration::from_millis(60)).await;
        let _ = tx.send(true);
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .unwrap()
            .unwrap();
        assert!(!kb_db.exists());
        assert_eq!(count_pending_capture(dir.path()), 1);

        // 2. With ut-kb.sqlite and a project_event, background sync drains both and stops cleanly.
        KbStore::create(&kb_db).unwrap();
        let hub_store = HubStore::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        hub_store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO project_events(id, project_id, category, title, summary, source, occurred_at, created_at)
                     VALUES ('pe_bg_1', NULL, 'progress', '后台事件同步', '新进展已写入原生库', 'owner', 1765000001000, 1765000001000)",
                    [],
                )?;
                Ok::<_, HubStoreError>(())
            })
            .await
            .unwrap();

        let (tx2, rx2) = watch::channel(false);
        let handle2 = spawn_kb_sync_loop(
            dir.path().to_path_buf(),
            kb_db.clone(),
            Duration::from_millis(10),
            Duration::from_millis(25),
            rx2,
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if count_pending_capture(dir.path()) == 0 {
                let pool = ReadPool::open(&kb_db).unwrap();
                let ev_hits =
                    search::search(&pool, AccessScope::WorkOnly, "新进展已写入", None, 10, 0)
                        .unwrap();
                if !ev_hits.hits.is_empty() {
                    break;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for background KB sync"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let _ = tx2.send(true);
        tokio::time::timeout(Duration::from_secs(2), handle2)
            .await
            .unwrap()
            .unwrap();
        let pool = ReadPool::open(&kb_db).unwrap();
        let fp: String = pool
            .connection()
            .unwrap()
            .query_row(
                "SELECT value FROM meta WHERE key = 'ontology_skeleton_fp'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(fp.starts_with("v2:"));
    }
}
