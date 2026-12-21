//! Real-time external sources (Wave 6): work/personal mail via `lark-cli`, GitHub/GitLab via `gh`/`glab`,
//! local project `git log`, and generic read-only NDJSON plugins. Configured in `$UT_HOME/sources.yaml`
//! ([`config`]); everything lands through one writer ([`kb_writer`]) into `ut-kb.sqlite` and, for work
//! items tied to a project, that project's timeline. Run state lives in `ut.db` `kv`
//! (`source.<kind>[.<id>].status`, `source.plugin.<id>.cursor`) — counts, times and redacted errors only.
//!
//! The hub runs [`spawn_loop`] when any source is enabled; `ut sources sync` runs [`sync_once`]. A source
//! that fails, hangs or is missing its CLI records that in its status and never blocks the others.

pub mod config;
pub mod digest;
pub mod event_sink;
pub(crate) mod exec;
pub mod git;
pub mod hubdb;
pub mod kb_writer;
pub mod mail;
pub mod mail_lifecycle;
pub mod plugin;
#[cfg(test)]
pub(crate) mod testutil;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::Instant;

pub use config::{
    EventSinkConfig, ExternalPluginConfig, GitSourcesConfig, GitlabRepoConfig, MailAccountConfig,
    MailAccountKind, MailSourcesConfig, SourceDomain, SourcesConfig, SourcesConfigError,
};
pub use hubdb::HubDb;
pub use kb_writer::{
    SourceItem, WriteReport, upsert_source_record, upsert_source_record_with_sink,
    upsert_source_records, upsert_source_records_with_sink,
};

use crate::feishu::redact::Redactor;
use crate::store::{Store, StoreError, now_ms};

/// Shortest interval the loop honours (a typo like `interval_secs: 1` must not hammer a mail server).
const MIN_INTERVAL: Duration = Duration::from_secs(30);
/// First pass after the hub starts: late enough not to compete with startup.
const INITIAL_DELAY: Duration = Duration::from_secs(20);
/// Error text kept in a status.
const ERROR_KEEP: usize = 300;

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("kb: {0}")]
    Kb(#[from] ut_kb::store::StoreError),
    #[error("ut.db: {0}")]
    Hub(#[from] StoreError),
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("{0}")]
    Other(String),
}

/// What a sync pass needs: where the KB and `ut.db` are, and where `lark-cli` keeps its login.
#[derive(Debug, Clone)]
pub struct SourcesContext {
    pub home: PathBuf,
    pub kb_db: PathBuf,
    /// `None`: no `ut.db` (CLI before the hub ever ran): items still reach the KB, unattributed, and
    /// no status is kept.
    pub hub: Option<HubDb>,
    pub lark_cli_home: PathBuf,
    /// Optional "Single Capture, Dual Consumers" sink applied after KB upserts commit.
    pub event_sink: Option<EventSinkConfig>,
}

impl SourcesContext {
    /// `UT_KB_DB` or `<home>/ut-kb.sqlite`, the same KB the hub's router reads.
    pub fn kb_path(home: &Path) -> PathBuf {
        std::env::var_os("UT_KB_DB")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("ut-kb.sqlite"))
    }

    pub fn for_hub(home: &Path, store: Store, lark_cli_home: PathBuf) -> Self {
        Self {
            home: home.to_path_buf(),
            kb_db: Self::kb_path(home),
            hub: Some(HubDb::Store(store)),
            lark_cli_home,
            event_sink: None,
        }
    }

    pub fn for_cli(home: &Path, lark_cli_home: PathBuf) -> Self {
        Self {
            home: home.to_path_buf(),
            kb_db: Self::kb_path(home),
            hub: HubDb::existing(home),
            lark_cli_home,
            event_sink: None,
        }
    }

    pub fn with_event_sink(mut self, event_sink: Option<EventSinkConfig>) -> Self {
        self.event_sink = event_sink;
        self
    }

    async fn apply(&self, items: Vec<SourceItem>) -> Result<WriteReport, SourceError> {
        let kb = self.kb_db.clone();
        let hub = self.hub.clone();
        let event_sink = self.event_sink.clone();
        tokio::task::spawn_blocking(move || {
            upsert_source_records_with_sink(&kb, hub.as_ref(), &items, event_sink.as_ref())
        })
        .await
        .map_err(|e| SourceError::Other(format!("writer task: {e}")))?
    }

    async fn kv_get(&self, key: &str) -> Option<String> {
        let hub = self.hub.clone()?;
        let key = key.to_owned();
        tokio::task::spawn_blocking(move || hub.read(|c| kv_get(c, &key)).ok().flatten())
            .await
            .ok()
            .flatten()
    }

    async fn kv_set(&self, key: &str, value_json: String) {
        let Some(hub) = self.hub.clone() else {
            return;
        };
        let key = key.to_owned();
        let res = tokio::task::spawn_blocking(move || {
            hub.write(move |c, now| {
                c.execute(
                    "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json,
                                                    updated_at = excluded.updated_at",
                    params![key, value_json, now],
                )
            })
        })
        .await;
        if !matches!(res, Ok(Ok(_))) {
            tracing::warn!("saving a source status to ut.db failed");
        }
    }

    async fn save_status(&self, key: &str, status: &SourceStatus) {
        let mut s = status.clone();
        if let Some(prev) = self
            .kv_get(key)
            .await
            .and_then(|v| serde_json::from_str::<SourceStatus>(&v).ok())
        {
            if !s.ok {
                s.last_ok_at = prev.last_ok_at;
            }
            s.total_written = prev.total_written + s.added + s.updated;
        } else {
            s.total_written = s.added + s.updated;
        }
        if let Ok(v) = serde_json::to_string(&s) {
            self.kv_set(key, v).await;
        }
    }
}

pub(crate) fn kv_get(c: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    c.query_row("SELECT value_json FROM kv WHERE key = ?1", [key], |r| {
        r.get(0)
    })
    .optional()
}

/// One source's last run, as stored in `kv` and printed by `ut sources status`. No secrets, no ids of
/// people: counts, times and a redacted error.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceStatus {
    pub last_run_at: i64,
    pub ok: bool,
    /// Items the source returned this run.
    pub fetched: u64,
    pub added: u64,
    pub updated: u64,
    pub unchanged: u64,
    /// Lines, repos or messages left out (excluded sender, already ingested, malformed line, …).
    pub skipped: u64,
    pub project_events: u64,
    pub error: Option<String>,
    pub last_ok_at: Option<i64>,
    /// Items written (added + updated) over all runs.
    pub total_written: u64,
}

impl SourceStatus {
    fn started() -> Self {
        Self {
            last_run_at: now_ms(),
            ..Self::default()
        }
    }

    fn written(&mut self, r: &WriteReport) {
        self.added += r.added;
        self.updated += r.updated;
        self.unchanged += r.unchanged;
        self.project_events += r.project_events;
    }

    fn finish(mut self, errors: &[String]) -> Self {
        self.ok = errors.is_empty();
        if self.ok {
            self.last_ok_at = Some(self.last_run_at);
            self.error = None;
        } else {
            self.error = Some(clean_error(&errors.join("; ")));
        }
        self
    }
}

/// Redacted (tokens, ids, emails) and shortened.
pub(crate) fn clean_error(raw: &str) -> String {
    clean_error_with(raw, &Redactor::new(Vec::<String>::new()))
}

pub(crate) fn clean_error_with(raw: &str, redactor: &Redactor) -> String {
    let one_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let red = redactor.redact(&one_line);
    if red.chars().count() <= ERROR_KEEP {
        red
    } else {
        let mut s: String = red.chars().take(ERROR_KEEP).collect();
        s.push('…');
        s
    }
}

pub fn mail_status_key(id: &str) -> String {
    format!("source.mail.{id}.status")
}
pub const GIT_STATUS_KEY: &str = "source.git.status";
pub fn plugin_status_key(id: &str) -> String {
    format!("source.plugin.{id}.status")
}
pub fn plugin_cursor_key(id: &str) -> String {
    format!("source.plugin.{id}.cursor")
}

/// One row of a sync summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncLine {
    /// `mail:<id>`, `git`, `plugin:<id>`.
    pub source: String,
    pub status: SourceStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Only {
    Mail,
    Git,
    Plugins,
}

impl std::str::FromStr for Only {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "mail" => Ok(Self::Mail),
            "git" => Ok(Self::Git),
            "plugins" | "plugin" => Ok(Self::Plugins),
            other => Err(format!("unknown source `{other}` (mail|git|plugins)")),
        }
    }
}

/// One pass over every enabled source (or only `only`), in order: mail, git, plugins.
pub async fn sync_once(
    ctx: &SourcesContext,
    cfg: &SourcesConfig,
    only: Option<Only>,
) -> Vec<SyncLine> {
    let ctx = if ctx.event_sink.is_some() {
        ctx.clone()
    } else {
        ctx.clone().with_event_sink(cfg.event_sink.clone())
    };
    let mut out = Vec::new();
    let want = |o: Only| only.is_none_or(|x| x == o);
    if want(Only::Mail) {
        for a in cfg.mail_accounts() {
            out.push(mail::run_account(&ctx, a).await);
        }
    }
    if want(Only::Git) && cfg.git.enabled {
        out.push(git::run(&ctx, &cfg.git).await);
    }
    if want(Only::Plugins) {
        for p in cfg.active_plugins() {
            out.push(plugin::run(&ctx, p).await);
        }
    }
    out
}

#[derive(Debug, Clone)]
enum Unit {
    Mail(MailAccountConfig, Duration),
    Git(GitSourcesConfig),
    Plugin(ExternalPluginConfig),
}

impl Unit {
    fn key(&self) -> String {
        match self {
            Self::Mail(a, _) => format!("mail:{}", a.id),
            Self::Git(_) => "git".to_owned(),
            Self::Plugin(p) => format!("plugin:{}", p.id),
        }
    }

    fn interval(&self) -> Duration {
        let secs = match self {
            Self::Mail(_, every) => return (*every).max(MIN_INTERVAL),
            Self::Git(g) => g.interval_secs,
            Self::Plugin(p) => p.interval_secs,
        };
        Duration::from_secs(secs).max(MIN_INTERVAL)
    }

    async fn run(&self, ctx: &SourcesContext) -> SyncLine {
        match self {
            Self::Mail(a, _) => mail::run_account(ctx, a).await,
            Self::Git(g) => git::run(ctx, g).await,
            Self::Plugin(p) => plugin::run(ctx, p).await,
        }
    }
}

/// The hub's background loop: each source on its own interval, one at a time, stopping at `shutdown`.
/// Never blocks startup (first pass after [`INITIAL_DELAY`]).
pub fn spawn_loop(
    ctx: SourcesContext,
    cfg: SourcesConfig,
    shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    spawn_loop_with(ctx, cfg, shutdown, INITIAL_DELAY)
}

/// Hot-reloading external sources loop: reloads `$UT_HOME/sources.yaml` whenever
/// `RuntimeSettings::sources_revision` increments (staggering newly enabled units without restart).
pub fn spawn_loop_with_reload(
    ctx: SourcesContext,
    mut rt_rx: watch::Receiver<crate::boot::runtime_settings::RuntimeSettings>,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_rev = rt_rx.borrow().sources_revision;
        let load_cfg = |home: &Path| -> Option<(Vec<Unit>, Option<EventSinkConfig>)> {
            match SourcesConfig::load(home) {
                Ok(Some(cfg)) => {
                    for p in cfg.problems() {
                        tracing::warn!("sources.yaml: {p}");
                    }
                    Some((units(&cfg), cfg.event_sink.clone()))
                }
                Ok(None) => Some((Vec::new(), None)),
                Err(e) => {
                    tracing::warn!(error = %e, "sources.yaml reload failed; keeping previous schedule");
                    None
                }
            }
        };
        let initial_start = Instant::now() + INITIAL_DELAY;
        let (initial_units, initial_sink) = load_cfg(&ctx.home).unwrap_or_default();
        let mut active_ctx = ctx.clone().with_event_sink(initial_sink);
        let mut due: Vec<(Unit, Instant, u32)> = initial_units
            .into_iter()
            .enumerate()
            .map(|(i, u)| (u, initial_start + Duration::from_secs(5 * i as u64), 0))
            .collect();

        let rebuild_due =
            |old: Vec<(Unit, Instant, u32)>, fresh: Vec<Unit>| -> Vec<(Unit, Instant, u32)> {
                let mut prev: BTreeMap<String, (Instant, u32)> = old
                    .into_iter()
                    .map(|(u, at, fails)| (u.key(), (at, fails)))
                    .collect();
                let now = Instant::now();
                fresh
                    .into_iter()
                    .enumerate()
                    .map(|(i, u)| {
                        if let Some((at, fails)) = prev.remove(&u.key()) {
                            let capped = at.min(now + u.interval());
                            (u, capped, fails)
                        } else {
                            (u, now + Duration::from_secs(2 + 3 * i as u64), 0)
                        }
                    })
                    .collect()
            };

        loop {
            if *shutdown.borrow() {
                return;
            }
            let cur_rev = rt_rx.borrow_and_update().sources_revision;
            if cur_rev != last_rev {
                last_rev = cur_rev;
                if let Some((fresh, sink)) = load_cfg(&ctx.home) {
                    active_ctx = ctx.clone().with_event_sink(sink);
                    due = rebuild_due(due, fresh);
                    tracing::info!(
                        units = due.len(),
                        rev = last_rev,
                        "sources.yaml hot-reloaded"
                    );
                }
            }
            let Some((idx, at)) = due
                .iter()
                .enumerate()
                .min_by_key(|(_, (_, at, _))| *at)
                .map(|(i, (_, at, _))| (i, *at))
            else {
                tokio::select! {
                    res = rt_rx.changed() => {
                        if res.is_err() {
                            return;
                        }
                    }
                    _ = shutdown.changed() => return,
                }
                continue;
            };
            tokio::select! {
                () = tokio::time::sleep_until(at) => {}
                res = rt_rx.changed() => {
                    if res.is_err() {
                        return;
                    }
                    continue;
                }
                _ = shutdown.changed() => return,
            }
            let unit = due[idx].0.clone();
            let line = tokio::select! {
                l = unit.run(&active_ctx) => l,
                _ = shutdown.changed() => return,
            };
            if let Some(err) = &line.status.error {
                due[idx].2 = due[idx].2.saturating_add(1);
                let retry_in = next_run_delay(unit.interval(), due[idx].2);
                tracing::warn!(
                    source = %line.source,
                    error = %err,
                    consecutive_failures = due[idx].2,
                    retry_secs = retry_in.as_secs(),
                    "source sync failed; scheduling retry"
                );
                due[idx].1 = Instant::now() + retry_in;
            } else {
                due[idx].2 = 0;
                if line.status.added + line.status.updated > 0 {
                    tracing::info!(
                        source = %line.source,
                        added = line.status.added,
                        updated = line.status.updated,
                        project_events = line.status.project_events,
                        "source sync"
                    );
                }
                due[idx].1 = Instant::now() + unit.interval();
            }
        }
    })
}

fn units(cfg: &SourcesConfig) -> Vec<Unit> {
    let mut units: Vec<Unit> = cfg
        .mail_accounts()
        .into_iter()
        .map(|a| Unit::Mail(a.clone(), Duration::from_secs(cfg.mail.interval_secs)))
        .collect();
    if cfg.git.enabled {
        units.push(Unit::Git(cfg.git.clone()));
    }
    units.extend(cfg.active_plugins().into_iter().cloned().map(Unit::Plugin));
    units
}

/// Initial retry delay after a transient source failure (e.g. laptop wake before Wi-Fi/VPN comes up).
/// Doubles on consecutive failures (`90s -> 180s -> 360s -> 720s`) and returns to the source's
/// configured interval once failures persist beyond the transient window so permanent faults
/// (e.g. expired credentials) do not spin faster than the normal schedule.
const FAILURE_RETRY_BASE: Duration = Duration::from_secs(90);
const FAILURE_FAST_RETRY_STEPS: u32 = 4;

fn next_run_delay(interval: Duration, consecutive_failures: u32) -> Duration {
    if consecutive_failures == 0 || consecutive_failures > FAILURE_FAST_RETRY_STEPS {
        return interval;
    }
    let shift = consecutive_failures - 1;
    let backoff = FAILURE_RETRY_BASE.saturating_mul(1u32 << shift);
    backoff.min(interval).max(MIN_INTERVAL)
}

fn spawn_loop_with(
    ctx: SourcesContext,
    cfg: SourcesConfig,
    mut shutdown: watch::Receiver<bool>,
    initial_delay: Duration,
) -> tokio::task::JoinHandle<()> {
    let ctx = if ctx.event_sink.is_some() {
        ctx
    } else {
        ctx.with_event_sink(cfg.event_sink.clone())
    };
    tokio::spawn(async move {
        let start = Instant::now() + initial_delay;
        // Staggered so the first passes do not all start together.
        let mut due: Vec<(Unit, Instant, u32)> = units(&cfg)
            .into_iter()
            .enumerate()
            .map(|(i, u)| (u, start + Duration::from_secs(5 * i as u64), 0))
            .collect();
        if due.is_empty() {
            return;
        }
        loop {
            if *shutdown.borrow() {
                return;
            }
            let Some((idx, at)) = due
                .iter()
                .enumerate()
                .min_by_key(|(_, (_, at, _))| *at)
                .map(|(i, (_, at, _))| (i, *at))
            else {
                return;
            };
            tokio::select! {
                () = tokio::time::sleep_until(at) => {}
                _ = shutdown.changed() => return,
            }
            let unit = due[idx].0.clone();
            let line = tokio::select! {
                l = unit.run(&ctx) => l,
                _ = shutdown.changed() => return,
            };
            if let Some(err) = &line.status.error {
                due[idx].2 = due[idx].2.saturating_add(1);
                let retry_in = next_run_delay(unit.interval(), due[idx].2);
                tracing::warn!(
                    source = %line.source,
                    error = %err,
                    consecutive_failures = due[idx].2,
                    retry_secs = retry_in.as_secs(),
                    "source sync failed; scheduling retry"
                );
                due[idx].1 = Instant::now() + retry_in;
            } else {
                due[idx].2 = 0;
                if line.status.added + line.status.updated > 0 {
                    tracing::info!(
                        source = %line.source,
                        added = line.status.added,
                        updated = line.status.updated,
                        project_events = line.status.project_events,
                        "source sync"
                    );
                }
                due[idx].1 = Instant::now() + unit.interval();
            }
        }
    })
}

/// All stored source statuses, by `kv` key.
pub fn read_statuses(c: &Connection) -> rusqlite::Result<BTreeMap<String, SourceStatus>> {
    let mut st = c.prepare(
        "SELECT key, value_json FROM kv WHERE key LIKE 'source.%' AND key LIKE '%.status' ORDER BY key",
    )?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(k, v)| serde_json::from_str(&v).ok().map(|s| (k, s)))
        .collect())
}

/// Compact `ut status` line: `off`, or what is configured plus the newest run and any failing source.
pub fn status_summary(
    cfg: Option<&SourcesConfig>,
    statuses: &BTreeMap<String, SourceStatus>,
    now: i64,
) -> String {
    let Some(cfg) = cfg.filter(|c| c.any_enabled()) else {
        return "off".into();
    };
    let mut parts = Vec::new();
    let mail = cfg.mail_accounts().len();
    if mail > 0 {
        parts.push(format!("mail {mail}"));
    }
    if cfg.git.enabled {
        parts.push("git".to_owned());
    }
    let plugins = cfg.active_plugins().len();
    if plugins > 0 {
        parts.push(format!("plugins {plugins}"));
    }
    let mut line = parts.join(", ");
    match statuses.values().map(|s| s.last_run_at).max() {
        Some(t) if t > 0 => line.push_str(&format!(" · last run {} ago", ago(now - t))),
        _ => line.push_str(" · not run yet"),
    }
    let failing = statuses
        .values()
        .filter(|s| !s.ok && s.last_run_at > 0)
        .count();
    if failing > 0 {
        line.push_str(&format!(" · {failing} failing (ut sources status)"));
    }
    line
}

pub fn ago(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    if s < 120 {
        format!("{s} s")
    } else if s < 7200 {
        format!("{} min", s / 60)
    } else if s < 172_800 {
        format!("{} h", s / 3600)
    } else {
        format!("{} d", s / 86_400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_line_is_off_without_config_and_counts_failures() {
        assert_eq!(status_summary(None, &BTreeMap::new(), 0), "off");
        let cfg = SourcesConfig::parse(
            "git:\n  enabled: true\nplugins:\n  - id: t\n    command: [echo]\n",
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            status_summary(Some(&cfg), &BTreeMap::new(), 0),
            "git, plugins 1 · not run yet"
        );
        let mut st = BTreeMap::new();
        st.insert(
            GIT_STATUS_KEY.to_owned(),
            SourceStatus {
                last_run_at: 1_000,
                ok: false,
                error: Some("gh not installed".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            status_summary(Some(&cfg), &st, 181_000),
            "git, plugins 1 · last run 3 min ago · 1 failing (ut sources status)"
        );
    }

    #[test]
    fn errors_are_redacted_and_short() {
        let addr = concat!("alice", "@", "example.test");
        let e = clean_error(&format!(
            "token=abc123secretvalue for {addr} {}",
            "x".repeat(500)
        ));
        assert!(!e.contains(addr), "{e}");
        assert!(e.chars().count() <= ERROR_KEEP + 1);
    }

    #[test]
    fn failure_retry_backoff_heals_fast_and_returns_to_interval() {
        let long_interval = Duration::from_secs(1800);
        assert_eq!(next_run_delay(long_interval, 0), long_interval);
        assert_eq!(next_run_delay(long_interval, 1), Duration::from_secs(90));
        assert_eq!(next_run_delay(long_interval, 2), Duration::from_secs(180));
        assert_eq!(next_run_delay(long_interval, 3), Duration::from_secs(360));
        assert_eq!(next_run_delay(long_interval, 4), Duration::from_secs(720));
        // After transient fast-retry window, fall back to the configured interval.
        assert_eq!(next_run_delay(long_interval, 5), long_interval);
        assert_eq!(next_run_delay(long_interval, 10), long_interval);

        let daily = Duration::from_secs(86_400);
        assert_eq!(next_run_delay(daily, 1), Duration::from_secs(90));
        assert_eq!(next_run_delay(daily, 5), daily);

        let short_interval = Duration::from_secs(60);
        assert_eq!(next_run_delay(short_interval, 1), Duration::from_secs(60));
    }

    #[tokio::test]
    async fn loop_stops_on_shutdown_and_noops_without_units() {
        let d = tempfile::TempDir::new().unwrap();
        let ctx = SourcesContext::for_cli(d.path(), d.path().join("lark"));
        let (tx, rx) = watch::channel(false);
        let h = spawn_loop_with(ctx.clone(), SourcesConfig::default(), rx, Duration::ZERO);
        tokio::time::timeout(Duration::from_secs(2), h)
            .await
            .unwrap()
            .unwrap();
        let cfg =
            SourcesConfig::parse("plugins:\n  - id: t\n    command: [/bin/sh, -c, 'sleep 30']\n")
                .unwrap()
                .unwrap();
        let (tx2, rx2) = watch::channel(false);
        let h = spawn_loop_with(ctx, cfg, rx2, Duration::from_millis(10));
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = tx2.send(true);
        tokio::time::timeout(Duration::from_secs(2), h)
            .await
            .unwrap()
            .unwrap();
        drop(tx);
    }
}
