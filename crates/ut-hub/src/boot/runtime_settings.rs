//! Hot-reloading operational hub settings (`Query::HubSettings`, `Command::HubSettingsUpdate`,
//! `Command::JobToggle`, `Command::JobRunNow`, `Command::RoleBindingUpdate`).
//!
//! Security boundary (`AGENTS.md` / `DESIGN §读2.2` / `§底1`):
//! - Never reads, exposes, or writes `secrets.env`, `feishu.domain`, `owner.ids.feishu`,
//!   `channels.yaml` `feishu.mode`, `lark_cli.bin`, `lark_cli.home`, `git.gh_bin`, `git.glab_bin`,
//!   or `sources.yaml` `plugins[*].command` / `plugins[*].env`.
//! - Every YAML write refuses symlinks, validates the full target schema before touching disk,
//!   writes to a sibling temp file with `0644` permissions (`fsync` + atomic `rename`), and pushes
//!   a live [`RuntimeSettings`] snapshot onto a `watch` channel so background services hot-reload
//!   immediately without restarting `ut-hub`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use jiff::tz::TimeZone;
use rusqlite::OptionalExtension;
use tokio::sync::{Mutex, watch};
use ut_protocol::api::project::{NodeKeyword, NodeSel};
use ut_protocol::api::roles::{AgentChoice, OtherThanProducer, RoleBinding};
use ut_protocol::api::types::{AgentId, Domain, RoleName};
use ut_protocol::api::views::{
    FeishuObserverStatusView, FeishuSettingsView, GitSourceSettingView, GitlabRepoView,
    HubSettingsPatch, HubSettingsView, KnownFeishuChatView, MailSourceSettingView,
    PluginSourceSettingView, RolesView, ScheduledJobView, SourcesSettingsView, TriageSettingsView,
};
use ut_protocol::api::{ApiError, ErrorCode};

use crate::api::{api_error, views as api_views};
use crate::boot::automations;
use crate::boot::jobs;
use crate::boot::private_file::{FileError, Strictness, read_checked};
use crate::boot::settings::{FeishuMode, HubFile, Settings, cli_bin_available};
use crate::config::roles::{
    RolesHandle, SnapshotSource, hub_only, load_and_record, validate_roles,
};
use crate::feishu::internal_id::{contains_internal_id, replace_internal_ids};
use crate::feishu::observer::STATUS_KV_KEY as OBSERVER_STATUS_KV_KEY;
use crate::feishu::reaction::{DEFAULT_WORKING_EMOJI, ReactionConfig};
use crate::feishu::redact::Redactor;
use crate::home::UtHome;
use crate::lane::{LaneSpec, Lanes, MAIN_LANE, ensure_lane, ensure_main_lane, post_in_tx};
use crate::sources::config::{GitlabRepoConfig, MailAccountKind, SourceDomain, SourcesConfig};
use crate::store::{Store, StoreError};
use crate::timers::{TimerClock, Timers, recompute_cron_dues_in_tx};

const MAX_CONFIG_BYTES: u64 = 256 * 1024;

fn err(code: ErrorCode, msg: impl Into<String>) -> Box<ApiError> {
    Box::new(api_error(code, msg))
}

fn redact_err_text(raw: &str) -> String {
    let redactor = Redactor::new(Vec::<String>::new());
    let clean = redactor.redact(raw);
    replace_internal_ids(&clean, |_| None, "[id]")
}

/// Live hot-reloaded operational settings broadcast to hub background tasks.
#[derive(Debug, Clone)]
pub struct RuntimeSettings {
    pub tz: TimeZone,
    pub tz_overridden_by_env: bool,
    pub feishu_mode: FeishuMode,
    pub feishu_observer_available: bool,
    pub feishu_observe: bool,
    pub feishu_dm: bool,
    pub feishu_mute_chats: BTreeSet<String>,
    pub feishu_observer_interval: Duration,
    pub feishu_stream_replies: bool,
    pub feishu_ack_reaction: Option<ReactionConfig>,
    pub triage_enabled: bool,
    pub triage_interval: Duration,
    pub triage_batch: usize,
    pub triage_tz_offset_min: Option<i32>,
    /// Incremented whenever `sources.yaml` is saved so `sources::spawn_loop_with_reload` refreshes.
    pub sources_revision: u64,
}

impl RuntimeSettings {
    pub fn from_settings(s: &Settings, feishu_bot_on: bool, sources_revision: u64) -> Self {
        let env_tz = std::env::var("UT_TZ")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let tz_overridden_by_env = env_tz
            .as_deref()
            .is_some_and(|name| TimeZone::get(name).is_ok());
        let clock = s.timer_clock();
        Self {
            tz: clock.tz,
            tz_overridden_by_env,
            feishu_mode: s.feishu_mode,
            feishu_observer_available: s.feishu_observer_available(feishu_bot_on),
            feishu_observe: s.feishu_observe,
            feishu_dm: s.feishu_dm,
            feishu_mute_chats: s.feishu_mute_chats.clone(),
            feishu_observer_interval: Duration::from_secs(
                s.hub.feishu.observer_interval_s.unwrap_or(120).max(10),
            ),
            feishu_stream_replies: s.hub.feishu.stream_replies != Some(false),
            feishu_ack_reaction: s.ack_reaction(),
            triage_enabled: s.hub.triage.enabled != Some(false),
            triage_interval: s.triage_interval(),
            triage_batch: s.hub.triage.batch.unwrap_or(50).clamp(1, 200),
            triage_tz_offset_min: s.hub.triage.tz_offset_min,
            sources_revision,
        }
    }

    pub fn effective_tz_offset_min(&self) -> i32 {
        self.triage_tz_offset_min
            .unwrap_or_else(|| self.tz.to_offset(jiff::Timestamp::now()).seconds() / 60)
    }

    pub fn tz_name(&self) -> String {
        TimerClock {
            tz: self.tz.clone(),
            ..TimerClock::default()
        }
        .zone_name()
    }
}

/// Process-wide handle owned by `Boot` and attached to `Api` for live Settings reads & hot updates.
pub struct RuntimeSettingsHandle {
    home: UtHome,
    store: Store,
    lanes: Lanes,
    roles: RolesHandle,
    timers: std::sync::OnceLock<Timers>,
    rhythm: std::sync::OnceLock<crate::soul::rhythm::RhythmDeps>,
    feishu_bot_on: bool,
    write_lock: Mutex<()>,
    sources_rev: AtomicU64,
    tx: watch::Sender<RuntimeSettings>,
    rx: watch::Receiver<RuntimeSettings>,
}

impl RuntimeSettingsHandle {
    pub fn new(
        home: UtHome,
        settings: &Settings,
        store: Store,
        lanes: Lanes,
        roles: RolesHandle,
        feishu_bot_on: bool,
    ) -> Arc<Self> {
        let initial = RuntimeSettings::from_settings(settings, feishu_bot_on, 0);
        let (tx, rx) = watch::channel(initial);
        Arc::new(Self {
            home,
            store,
            lanes,
            roles,
            timers: std::sync::OnceLock::new(),
            rhythm: std::sync::OnceLock::new(),
            feishu_bot_on,
            write_lock: Mutex::new(()),
            sources_rev: AtomicU64::new(0),
            tx,
            rx,
        })
    }

    pub fn attach_timers(&self, timers: Timers) {
        let _ = self.timers.set(timers);
    }

    pub fn attach_rhythm(&self, deps: crate::soul::rhythm::RhythmDeps) {
        let _ = self.rhythm.set(deps);
    }

    /// Standalone fallback for API tests that configure `ApiOptions::home_dir` without `Boot::start`.
    pub fn standalone(
        home_root: PathBuf,
        store: Store,
        lanes: Lanes,
        roles: RolesHandle,
    ) -> Option<Arc<Self>> {
        let home = UtHome::new(home_root);
        let settings = Settings::load(&home).ok()?;
        Some(Self::new(home, &settings, store, lanes, roles, false))
    }

    pub fn subscribe(&self) -> watch::Receiver<RuntimeSettings> {
        self.rx.clone()
    }

    pub fn current(&self) -> RuntimeSettings {
        self.rx.borrow().clone()
    }

    /// Reads the current operational hub settings + live observer/timer/chat status for Settings UI.
    pub async fn view(&self) -> Result<HubSettingsView, Box<ApiError>> {
        let home = self.home.clone();
        let feishu_bot_on = self.feishu_bot_on;
        let (settings, sources_cfg, jobs_map) = tokio::task::spawn_blocking(move || {
            let s =
                Settings::load(&home).map_err(|e| err(ErrorCode::Unavailable, e.to_string()))?;
            let src = SourcesConfig::load(home.root())
                .ok()
                .flatten()
                .unwrap_or_default();
            let (jobs_map, _problems) = jobs::read_jobs(&home.config_dir().join("jobs.yaml"));
            Ok::<_, Box<ApiError>>((s, src, jobs_map))
        })
        .await
        .map_err(|e| err(ErrorCode::Internal, e.to_string()))??;

        let rt = RuntimeSettings::from_settings(
            &settings,
            feishu_bot_on,
            self.sources_rev.load(Ordering::Acquire),
        );
        let muted = rt.feishu_mute_chats.clone();
        let (observer_status, known_chats, resolved_mute_chats, timer_rows) = self
            .store
            .read(move |c| {
                let status = read_observer_status(c)?;
                let chats = read_known_feishu_chats(c, &muted)?;
                let clean_muted = resolve_display_mute_chats(c, &muted)?;
                let timers = read_job_timers(c)?;
                Ok::<_, StoreError>((status, chats, clean_muted, timers))
            })
            .await
            .map_err(|e| err(ErrorCode::Internal, e.to_string()))?;

        let ack = &settings.hub.feishu.ack_reaction;
        let ack_emoji = ack
            .emoji
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_WORKING_EMOJI)
            .to_owned();
        let ack_done_emoji = ack
            .done_emoji
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let feishu = FeishuSettingsView {
            observer_available: settings.feishu_observer_available(feishu_bot_on),
            shadow_mode: settings.feishu_mode == FeishuMode::Shadow,
            observe_groups: settings.feishu_observe,
            observe_dm: settings.feishu_dm,
            mute_chats: resolved_mute_chats,
            observer_interval_s: settings
                .hub
                .feishu
                .observer_interval_s
                .unwrap_or(120)
                .max(10),
            stream_replies: settings.hub.feishu.stream_replies != Some(false),
            ack_reaction_enabled: ack.enabled != Some(false),
            ack_emoji,
            ack_done_emoji,
            observer_status,
            known_chats,
        };

        let triage = TriageSettingsView {
            enabled: settings.hub.triage.enabled != Some(false),
            interval_s: settings.hub.triage.interval_s.unwrap_or(60).max(1),
            batch: settings.hub.triage.batch.unwrap_or(50).clamp(1, 200) as u32,
        };

        let sources = build_sources_view(&sources_cfg);

        let jobs = jobs_map
            .iter()
            .map(|(name, job)| {
                let timer_id = format!("job:{name}");
                let (next_run_at, last_run_at, last_error) = timer_rows
                    .get(&timer_id)
                    .cloned()
                    .unwrap_or((None, None, None));
                ScheduledJobView {
                    name: name.clone(),
                    schedule_label: job.schedule_label(),
                    action: job.what.clone(),
                    lane: replace_internal_ids(&job.target_lane(), |_| None, "[id]"),
                    enabled: job.enabled != Some(false),
                    next_run_at,
                    last_run_at,
                    last_error,
                }
            })
            .collect();

        Ok(HubSettingsView {
            tz: rt.tz_name(),
            tz_overridden_by_env: rt.tz_overridden_by_env,
            feishu,
            triage,
            sources,
            jobs,
        })
    }

    /// Validates and persists safe operational changes to `hub.yaml` / `sources.yaml` and pushes
    /// the updated [`RuntimeSettings`] snapshot so running services reload immediately.
    ///
    /// Both target YAML documents are built and schema-validated in memory BEFORE either file is
    /// written to disk so a validation/lookup error in `sources.yaml` never leaves a half-applied
    /// `hub.yaml` write behind.
    pub async fn apply_patch(
        &self,
        patch: &HubSettingsPatch,
    ) -> Result<HubSettingsView, Box<ApiError>> {
        let _guard = self.write_lock.lock().await;
        validate_patch(patch)?;

        let chat_names: BTreeMap<String, String> = if patch.feishu_mute_chats.is_some() {
            self.store
                .read(|c| {
                    let mut out = BTreeMap::new();
                    let mut st =
                        c.prepare_cached("SELECT ref, display FROM names WHERE kind = 'chat'")?;
                    for row in
                        st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                    {
                        let (k, v) = row?;
                        let clean = v.trim();
                        if !clean.is_empty() && !contains_internal_id(clean) {
                            out.insert(k, clean.to_owned());
                        }
                    }
                    Ok::<_, StoreError>(out)
                })
                .await
                .map_err(|e| err(ErrorCode::Internal, e.to_string()))?
        } else {
            BTreeMap::new()
        };

        let home = self.home.clone();
        let patch_clone = patch.clone();
        let current_rt = self.current();
        let prev_tz = current_rt.tz_name();
        let tz_overridden_by_env = current_rt.tz_overridden_by_env;

        let (new_settings, touched_sources) = tokio::task::spawn_blocking(move || {
            let hub_path = home.config_dir().join("hub.yaml");
            let sources_path = home.root().join(crate::sources::config::FILE_NAME);

            // Phase 1: Prepare & schema-validate ALL affected YAML documents before touching disk.
            let prepared_hub =
                prepare_hub_yaml_patch(&hub_path, &patch_clone, &chat_names, tz_overridden_by_env)?;
            let want_sources = patch_clone.mail_enabled.is_some()
                || patch_clone.mail_interval_secs.is_some()
                || !patch_clone.mail_accounts.is_empty()
                || patch_clone.git.is_some()
                || !patch_clone.plugins.is_empty();
            let prepared_sources = if want_sources {
                Some(prepare_sources_yaml_patch(&home, &patch_clone)?)
            } else {
                None
            };

            // Phase 2: Atomic writes with strict permission preservation (`sources.yaml` always 0600).
            if let Some(hub_yaml) = prepared_hub {
                write_yaml_atomic(&hub_path, &hub_yaml, false)?;
            }
            if let Some(sources_yaml) = prepared_sources {
                write_yaml_atomic(&sources_path, &sources_yaml, true)?;
            }

            let reloaded = Settings::load(&home).map_err(|e| {
                err(
                    ErrorCode::Internal,
                    format!("reload settings: {}", redact_err_text(&e.to_string())),
                )
            })?;
            Ok::<_, Box<ApiError>>((reloaded, want_sources))
        })
        .await
        .map_err(|e| err(ErrorCode::Internal, e.to_string()))??;

        let rev = if touched_sources {
            self.sources_rev.fetch_add(1, Ordering::AcqRel) + 1
        } else {
            self.sources_rev.load(Ordering::Acquire)
        };
        let next_rt = RuntimeSettings::from_settings(&new_settings, self.feishu_bot_on, rev);
        let tz_changed = next_rt.tz_name() != prev_tz;
        if tz_changed && let Some(t) = self.timers.get() {
            t.set_tz(next_rt.tz.clone());
        }
        let _ = self.tx.send(next_rt.clone());

        if tz_changed && let Err(e) = self.resync_timers(&next_rt.tz).await {
            tracing::warn!(error = %e.message, "resync_timers failed after timezone update; scheduler tz already updated");
        }

        self.view().await
    }

    /// Toggles `enabled` on an existing entry in `jobs.yaml` and resyncs SQLite `timers` immediately.
    pub async fn toggle_job(
        &self,
        name: &str,
        enabled: bool,
    ) -> Result<HubSettingsView, Box<ApiError>> {
        let _guard = self.write_lock.lock().await;
        validate_job_name(name)?;
        let home = self.home.clone();
        let name_owned = name.to_owned();
        let jobs_map = tokio::task::spawn_blocking(move || {
            let path = home.config_dir().join("jobs.yaml");
            let Some(raw_text) = read_yaml_checked(&path)? else {
                return Err(err(ErrorCode::NotFound, "jobs.yaml 不存在"));
            };
            let mut root: serde_yaml_ng::Mapping =
                serde_yaml_ng::from_str::<Option<serde_yaml_ng::Mapping>>(&raw_text)
                    .map_err(|e| {
                        err(
                            ErrorCode::BadRequest,
                            format!("jobs.yaml 格式无效：{}", redact_err_text(&e.to_string())),
                        )
                    })?
                    .unwrap_or_default();
            let key = serde_yaml_ng::Value::String(name_owned.clone());
            let Some(entry) = root
                .get_mut(&key)
                .and_then(serde_yaml_ng::Value::as_mapping_mut)
            else {
                return Err(err(
                    ErrorCode::NotFound,
                    format!("找不到定时任务：{name_owned}"),
                ));
            };
            entry.insert(
                serde_yaml_ng::Value::String("enabled".into()),
                serde_yaml_ng::Value::Bool(enabled),
            );
            let yaml = serde_yaml_ng::to_string(&root)
                .map_err(|e| err(ErrorCode::Internal, format!("serialize jobs.yaml: {e}")))?;
            write_yaml_atomic(&path, &yaml, false)?;
            let (jobs_map, _problems) = jobs::read_jobs(&path);
            Ok::<_, Box<ApiError>>(jobs_map)
        })
        .await
        .map_err(|e| err(ErrorCode::Internal, e.to_string()))??;

        let clock = TimerClock {
            tz: self.current().tz,
            ..TimerClock::default()
        };
        self.store
            .write(move |tx| jobs::sync_jobs_in_tx(tx, &jobs_map, &clock))
            .await
            .map_err(|e| err(ErrorCode::Internal, e.to_string()))?;
        if let Some(t) = self.timers.get() {
            t.wake();
        }

        self.view().await
    }

    /// Triggers one existing `jobs.yaml` task immediately (idempotent on `client_op_id`).
    pub async fn run_job_now(&self, name: &str, client_op_id: &str) -> Result<(), Box<ApiError>> {
        validate_job_name(name)?;
        let path = self.home.config_dir().join("jobs.yaml");
        let name_owned = name.to_owned();
        let job = tokio::task::spawn_blocking(move || {
            let (jobs_map, _) = jobs::read_jobs(&path);
            jobs_map.get(&name_owned).cloned()
        })
        .await
        .map_err(|e| err(ErrorCode::Internal, e.to_string()))?
        .ok_or_else(|| err(ErrorCode::NotFound, format!("找不到定时任务：{name}")))?;

        if let Some(kind) = crate::soul::rhythm::CompanionJobKind::parse(&job.what)
            && let Some(rhythm_deps) = self.rhythm.get().cloned()
        {
            if kind == crate::soul::rhythm::CompanionJobKind::Dream {
                tokio::spawn(async move {
                    match crate::soul::rhythm::run_dream_job(&rhythm_deps, true).await {
                        Ok(out) => tracing::info!(?out, "on-demand dream finished"),
                        Err(e) => tracing::warn!(error = %e, "on-demand dream failed"),
                    }
                });
                return Ok(());
            }
            let tz = rhythm_deps.timezone();
            let src_id = format!("job-now:{name}:{client_op_id}");
            self.store
                .write(move |tx| {
                    crate::soul::rhythm::run_sync_companion_job_in_tx(tx, kind, &tz, src_id, true)
                })
                .await
                .map_err(|e| err(ErrorCode::Internal, e.to_string()))?;
            self.lanes.wake();
            return Ok(());
        }

        let ev = jobs::build_job_event(name, &job, format!("job-now:{name}:{client_op_id}"));
        let write_res: Result<(), Box<ApiError>> = self
            .store
            .write(move |tx| -> Result<Result<(), Box<ApiError>>, StoreError> {
                if ev.lane.0 == MAIN_LANE {
                    if let Err(e) = ensure_main_lane(tx) {
                        return Ok(Err(err(ErrorCode::Internal, e.to_string())));
                    }
                } else if ev.lane.0 == crate::boot::triage::TRIAGE_LANE {
                    let mut spec = LaneSpec::new(
                        ev.lane.0.clone(),
                        ut_protocol::api::views::ThreadKind::Task,
                        Domain::Work,
                        RoleName::Triage,
                    );
                    spec.title = Some("分拣".to_owned());
                    if let Err(e) = ensure_lane(tx, &spec) {
                        return Ok(Err(err(ErrorCode::Internal, e.to_string())));
                    }
                }
                match post_in_tx(tx, &ev) {
                    Ok(_) => Ok(Ok(())),
                    Err(crate::lane::LaneError::UnknownLane(_)) => Ok(Err(err(
                        ErrorCode::NotFound,
                        "目标线程不存在，请先创建对应线程",
                    ))),
                    Err(other) => Ok(Err(err(ErrorCode::Internal, other.to_string()))),
                }
            })
            .await
            .map_err(|e| err(ErrorCode::Internal, e.to_string()))?;
        write_res?;
        self.lanes.wake();
        Ok(())
    }

    /// Updates one role binding in `roles.yaml`, enforces `hub_only` and schema invariants,
    /// records an owner snapshot in `roles_snapshots`, and hot-swaps [`RolesHandle`] immediately.
    pub async fn update_role_binding(
        &self,
        role: RoleName,
        agent: &str,
        model: Option<&str>,
        node: Option<&str>,
    ) -> Result<RolesView, Box<ApiError>> {
        let _guard = self.write_lock.lock().await;
        let agent_trimmed = agent.trim();
        if agent_trimmed.is_empty()
            || agent_trimmed.len() > 80
            || !agent_trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'/'))
        {
            return Err(err(ErrorCode::BadRequest, "智能体标识格式无效"));
        }

        let clean_model = match model.map(str::trim).filter(|s| !s.is_empty()) {
            Some(m) => {
                if m.len() > 120 || m.chars().any(|c| c.is_control() || c.is_whitespace()) {
                    return Err(err(ErrorCode::BadRequest, "模型名称格式无效"));
                }
                Some(m.to_owned())
            }
            None => None,
        };

        let parsed_node = match node.map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some("seat") => Some(NodeSel::Keyword(NodeKeyword::Seat)),
            Some("any") => Some(NodeSel::Keyword(NodeKeyword::Any)),
            Some("hub") => Some(NodeSel::Keyword(NodeKeyword::Hub)),
            Some(_) => {
                return Err(err(
                    ErrorCode::BadRequest,
                    "节点策略仅支持 seat、any 或 hub",
                ));
            }
        };

        // Hard privacy guardrail: `self/`-reading roles (`LensRead` / `Dream`) MUST stay on `hub`.
        if hub_only(role) && !matches!(parsed_node, None | Some(NodeSel::Keyword(NodeKeyword::Hub)))
        {
            return Err(err(
                ErrorCode::BadRequest,
                "该角色会读取 self/ 个人档案，按安全红线只能运行在主端节点（hub）",
            ));
        }

        if agent_trimmed == "other_than_producer" && role != RoleName::Review {
            return Err(err(
                ErrorCode::BadRequest,
                "仅 review 角色支持 other_than_producer 交叉复核策略",
            ));
        }

        let roles_path = self.home.config_dir().join("roles.yaml");
        let existing_table = self.roles.current();
        let agent_owned = agent_trimmed.to_owned();
        let yaml = tokio::task::spawn_blocking(move || {
            let mut file = match read_yaml_checked(&roles_path)? {
                Some(raw) => serde_yaml_ng::from_str::<Option<_>>(&raw)
                    .map_err(|e| {
                        err(
                            ErrorCode::BadRequest,
                            format!("roles.yaml 格式无效：{}", redact_err_text(&e.to_string())),
                        )
                    })?
                    .unwrap_or_else(|| existing_table.file.clone()),
                None => existing_table.file.clone(),
            };
            let existing_binding = file.roles.get(&role).cloned();
            let choice = if agent_owned == "other_than_producer" {
                match existing_binding.as_ref().map(|b| &b.agent) {
                    Some(AgentChoice::OtherThanProducer(prev))
                        if !prev.other_than_producer.is_empty() =>
                    {
                        AgentChoice::OtherThanProducer(prev.clone())
                    }
                    _ => AgentChoice::OtherThanProducer(OtherThanProducer {
                        other_than_producer: vec!["agy".into(), "claude-agent-acp".into()],
                    }),
                }
            } else {
                AgentChoice::Fixed(AgentId(agent_owned))
            };
            let existing_note = existing_binding.and_then(|b| b.note);
            let final_node = if hub_only(role) {
                Some(NodeSel::Keyword(NodeKeyword::Hub))
            } else {
                parsed_node
            };
            file.roles.insert(
                role,
                RoleBinding {
                    agent: choice,
                    model: clean_model,
                    node: final_node,
                    note: existing_note,
                },
            );
            validate_roles(&file).map_err(|e| err(ErrorCode::BadRequest, e.to_string()))?;
            let yaml = serde_yaml_ng::to_string(&file)
                .map_err(|e| err(ErrorCode::Internal, format!("serialize roles.yaml: {e}")))?;
            write_yaml_atomic(&roles_path, &yaml, false)?;
            Ok::<_, Box<ApiError>>(yaml)
        })
        .await
        .map_err(|e| err(ErrorCode::Internal, e.to_string()))??;

        let table = load_and_record(&self.store, yaml, SnapshotSource::Owner)
            .await
            .map_err(|e| err(ErrorCode::Internal, e.to_string()))?
            .map_err(|e| err(ErrorCode::BadRequest, e.to_string()))?;
        self.roles.push(Arc::new(table));

        let roles_table = self.roles.current();
        let view = self
            .store
            .read(move |c| api_views::roles_view(c, &roles_table).map_err(StoreError::from))
            .await
            .map_err(|e| err(ErrorCode::Internal, e.to_string()))?;
        Ok(view)
    }

    async fn resync_timers(&self, tz: &TimeZone) -> Result<(), Box<ApiError>> {
        let jobs_path = self.home.config_dir().join("jobs.yaml");
        let jobs_map = tokio::task::spawn_blocking(move || jobs::read_jobs(&jobs_path).0)
            .await
            .map_err(|e| err(ErrorCode::Internal, e.to_string()))?;
        let clock = TimerClock {
            tz: tz.clone(),
            ..TimerClock::default()
        };
        let clock_auto = clock.clone();
        let tz_recompute = tz.clone();
        self.store
            .write(move |tx| {
                jobs::sync_jobs_in_tx(tx, &jobs_map, &clock)?;
                automations::sync_automations_in_tx(tx, &clock_auto)?;
                let _ = recompute_cron_dues_in_tx(tx, &tz_recompute)
                    .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
                Ok::<_, StoreError>(())
            })
            .await
            .map_err(|e| err(ErrorCode::Internal, e.to_string()))?;
        if let Some(t) = self.timers.get() {
            t.set_tz(tz.clone());
        }
        Ok(())
    }
}

/// Validates every field of a [`HubSettingsPatch`] before any file is touched.
fn validate_patch(p: &HubSettingsPatch) -> Result<(), Box<ApiError>> {
    if let Some(tz) = &p.tz {
        let t = tz.trim();
        if t.is_empty() || TimeZone::get(t).is_err() {
            return Err(err(ErrorCode::BadRequest, format!("无效的 IANA 时区：{t}")));
        }
    }
    if let Some(s) = p.feishu_observer_interval_s
        && !(10..=86_400).contains(&s)
    {
        return Err(err(
            ErrorCode::BadRequest,
            "飞书观察轮询间隔需在 10–86400 秒之间",
        ));
    }
    if let Some(emoji) = &p.feishu_ack_emoji {
        validate_emoji(emoji, "进行中表情")?;
    }
    if let Some(done) = &p.feishu_ack_done_emoji
        && !done.trim().is_empty()
    {
        validate_emoji(done, "完成表情")?;
    }
    if let Some(list) = &p.feishu_mute_chats {
        if list.len() > 200 {
            return Err(err(ErrorCode::BadRequest, "静音群聊列表最多 200 项"));
        }
        for item in list {
            let t = item.trim();
            if t.chars().count() > 120 || t.chars().any(char::is_control) {
                return Err(err(ErrorCode::BadRequest, "静音群聊名称格式无效"));
            }
        }
    }
    if let Some(s) = p.triage_interval_s
        && !(10..=86_400).contains(&s)
    {
        return Err(err(
            ErrorCode::BadRequest,
            "语义分拣周期需在 10–86400 秒之间",
        ));
    }
    if let Some(b) = p.triage_batch
        && !(1..=200).contains(&b)
    {
        return Err(err(
            ErrorCode::BadRequest,
            "语义分拣单批条数需在 1–200 之间",
        ));
    }
    if let Some(s) = p.mail_interval_secs
        && !(60..=86_400).contains(&s)
    {
        return Err(err(
            ErrorCode::BadRequest,
            "邮件同步间隔需在 60–86400 秒之间",
        ));
    }
    for m in &p.mail_accounts {
        if m.id.trim().is_empty() {
            return Err(err(ErrorCode::BadRequest, "邮箱账号 ID 不能为空"));
        }
        if let Some(mf) = m.max_fetch
            && !(1..=200).contains(&mf)
        {
            return Err(err(
                ErrorCode::BadRequest,
                "邮件单次拉取条数需在 1–200 之间",
            ));
        }
    }
    if let Some(g) = &p.git {
        if let Some(s) = g.interval_secs
            && !(60..=86_400).contains(&s)
        {
            return Err(err(
                ErrorCode::BadRequest,
                "Git 同步间隔需在 60–86400 秒之间",
            ));
        }
        if let Some(ld) = g.lookback_days
            && !(1..=90).contains(&ld)
        {
            return Err(err(ErrorCode::BadRequest, "Git 回看天数需在 1–90 天之间"));
        }
        if let Some(repos) = &g.github_repos {
            if repos.len() > 100 {
                return Err(err(ErrorCode::BadRequest, "GitHub 仓库列表最多 100 项"));
            }
            for r in repos {
                validate_repo_slug(r, "GitHub 仓库")?;
            }
        }
        if let Some(repos) = &g.gitlab_repos {
            if repos.len() > 100 {
                return Err(err(ErrorCode::BadRequest, "GitLab 仓库列表最多 100 项"));
            }
            for r in repos {
                validate_repo_slug(&r.project, "GitLab 项目")?;
                if let Some(h) = r.host.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    && (h.len() > 120
                        || h.starts_with('-')
                        || h.starts_with('.')
                        || h.contains("://")
                        || h.contains('/')
                        || !h
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':')))
                {
                    return Err(err(ErrorCode::BadRequest, "GitLab host 格式无效"));
                }
            }
        }
    }
    for pl in &p.plugins {
        if pl.id.trim().is_empty() {
            return Err(err(ErrorCode::BadRequest, "插件 ID 不能为空"));
        }
        if let Some(s) = pl.interval_secs
            && !(60..=86_400).contains(&s)
        {
            return Err(err(
                ErrorCode::BadRequest,
                "插件同步间隔需在 60–86400 秒之间",
            ));
        }
    }
    Ok(())
}

fn validate_emoji(raw: &str, field: &str) -> Result<(), Box<ApiError>> {
    let t = raw.trim();
    if t.is_empty()
        || t.len() > 48
        || !t
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(err(
            ErrorCode::BadRequest,
            format!("{field}需为 1–48 位 ASCII 飞书表情标识（如 OnIt / DONE）"),
        ));
    }
    Ok(())
}

fn validate_repo_slug(raw: &str, label: &str) -> Result<(), Box<ApiError>> {
    let t = raw.trim();
    let Some((a, b)) = t.split_once('/') else {
        return Err(err(
            ErrorCode::BadRequest,
            format!("{label}格式需为 owner/repo：{t}"),
        ));
    };
    let ok_part = |s: &str| {
        !s.is_empty()
            && !s.starts_with('.')
            && !s.starts_with('-')
            && !s.contains("..")
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'/'))
    };
    if t.len() > 160 || !ok_part(a) || !ok_part(b) {
        return Err(err(ErrorCode::BadRequest, format!("{label}格式无效：{t}")));
    }
    Ok(())
}

fn validate_job_name(name: &str) -> Result<(), Box<ApiError>> {
    if !name.starts_with(|c: char| c.is_ascii_lowercase())
        || !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(err(ErrorCode::BadRequest, "定时任务名称格式无效"));
    }
    Ok(())
}

fn yaml_key(s: &str) -> serde_yaml_ng::Value {
    serde_yaml_ng::Value::String(s.to_owned())
}

fn ensure_mapping<'a>(
    parent: &'a mut serde_yaml_ng::Mapping,
    key: &str,
) -> &'a mut serde_yaml_ng::Mapping {
    let k = yaml_key(key);
    if !parent.get(&k).is_some_and(serde_yaml_ng::Value::is_mapping) {
        parent.insert(
            k.clone(),
            serde_yaml_ng::Value::Mapping(serde_yaml_ng::Mapping::new()),
        );
    }
    parent
        .get_mut(&k)
        .and_then(serde_yaml_ng::Value::as_mapping_mut)
        .expect("inserted mapping")
}

/// Prepares and validates an allowlisted `hub.yaml` patch in memory without writing to disk.
///
/// Preserves untouched sensitive/advanced fields (`feishu.domain`, `lark_cli`, `cardkit`, `outbox`,
/// unknown keys), as well as any existing internal-ID `mute_chats` entries that were either
/// unresolvable in `names` (hidden from UI) or whose display name remains muted (rename-safe).
fn prepare_hub_yaml_patch(
    path: &Path,
    patch: &HubSettingsPatch,
    chat_names: &BTreeMap<String, String>,
    tz_overridden_by_env: bool,
) -> Result<Option<String>, Box<ApiError>> {
    let wants_hub = patch.tz.is_some()
        || patch.feishu_observe.is_some()
        || patch.feishu_dm.is_some()
        || patch.feishu_mute_chats.is_some()
        || patch.feishu_observer_interval_s.is_some()
        || patch.feishu_stream_replies.is_some()
        || patch.feishu_ack_reaction_enabled.is_some()
        || patch.feishu_ack_emoji.is_some()
        || patch.feishu_ack_done_emoji.is_some()
        || patch.triage_enabled.is_some()
        || patch.triage_interval_s.is_some()
        || patch.triage_batch.is_some();
    if !wants_hub {
        return Ok(None);
    }

    let mut root: serde_yaml_ng::Mapping = match read_yaml_checked(path)? {
        Some(raw) => serde_yaml_ng::from_str::<Option<serde_yaml_ng::Mapping>>(&raw)
            .map_err(|e| {
                err(
                    ErrorCode::BadRequest,
                    format!("hub.yaml 格式无效：{}", redact_err_text(&e.to_string())),
                )
            })?
            .unwrap_or_default(),
        None => serde_yaml_ng::Mapping::new(),
    };

    if let Some(tz) = &patch.tz {
        root.insert(
            yaml_key("tz"),
            serde_yaml_ng::Value::String(tz.trim().to_owned()),
        );
        if !tz_overridden_by_env
            && let Some(triage) = root
                .get_mut(yaml_key("triage"))
                .and_then(serde_yaml_ng::Value::as_mapping_mut)
        {
            triage.remove(yaml_key("tz_offset_min"));
        }
    }

    let wants_feishu = patch.feishu_observe.is_some()
        || patch.feishu_dm.is_some()
        || patch.feishu_mute_chats.is_some()
        || patch.feishu_observer_interval_s.is_some()
        || patch.feishu_stream_replies.is_some()
        || patch.feishu_ack_reaction_enabled.is_some()
        || patch.feishu_ack_emoji.is_some()
        || patch.feishu_ack_done_emoji.is_some();
    if wants_feishu {
        let feishu = ensure_mapping(&mut root, "feishu");
        if let Some(v) = patch.feishu_observe {
            feishu.insert(yaml_key("observe"), serde_yaml_ng::Value::Bool(v));
        }
        if let Some(v) = patch.feishu_dm {
            feishu.insert(yaml_key("dm"), serde_yaml_ng::Value::Bool(v));
        }
        if let Some(list) = &patch.feishu_mute_chats {
            let requested: BTreeSet<String> = list
                .iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            let existing_raw: Vec<String> = feishu
                .get(yaml_key("mute_chats"))
                .and_then(serde_yaml_ng::Value::as_sequence)
                .map(|seq| {
                    seq.iter()
                        .filter_map(serde_yaml_ng::Value::as_str)
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();

            let mut final_mutes: BTreeSet<String> = BTreeSet::new();
            let mut covered_display_names: BTreeSet<String> = BTreeSet::new();
            for entry in &existing_raw {
                if contains_internal_id(entry) {
                    match chat_names.get(entry) {
                        None => {
                            // Unresolvable internal ID was hidden from the UI view: preserve it so
                            // saving other edits from the UI never silently un-mutes that chat.
                            final_mutes.insert(entry.clone());
                        }
                        Some(display) if requested.contains(display) => {
                            // Still muted: keep the stable internal ID so chat renames don't break it.
                            final_mutes.insert(entry.clone());
                            covered_display_names.insert(display.clone());
                        }
                        Some(_) => {
                            // Explicitly unmuted by the user via its resolved display name.
                        }
                    }
                }
            }
            for item in &requested {
                if !covered_display_names.contains(item) {
                    final_mutes.insert(item.clone());
                }
            }

            let cleaned: Vec<serde_yaml_ng::Value> = final_mutes
                .into_iter()
                .map(serde_yaml_ng::Value::String)
                .collect();
            feishu.insert(
                yaml_key("mute_chats"),
                serde_yaml_ng::Value::Sequence(cleaned),
            );
        }
        if let Some(v) = patch.feishu_observer_interval_s {
            feishu.insert(
                yaml_key("observer_interval_s"),
                serde_yaml_ng::Value::from(v),
            );
        }
        if let Some(v) = patch.feishu_stream_replies {
            feishu.insert(yaml_key("stream_replies"), serde_yaml_ng::Value::Bool(v));
        }
        if patch.feishu_ack_reaction_enabled.is_some()
            || patch.feishu_ack_emoji.is_some()
            || patch.feishu_ack_done_emoji.is_some()
        {
            let ack = ensure_mapping(feishu, "ack_reaction");
            if let Some(v) = patch.feishu_ack_reaction_enabled {
                ack.insert(yaml_key("enabled"), serde_yaml_ng::Value::Bool(v));
            }
            if let Some(emoji) = &patch.feishu_ack_emoji {
                ack.insert(
                    yaml_key("emoji"),
                    serde_yaml_ng::Value::String(emoji.trim().to_owned()),
                );
            }
            if let Some(done) = &patch.feishu_ack_done_emoji {
                let t = done.trim();
                if t.is_empty() {
                    ack.remove(yaml_key("done_emoji"));
                } else {
                    ack.insert(
                        yaml_key("done_emoji"),
                        serde_yaml_ng::Value::String(t.to_owned()),
                    );
                }
            }
        }
    }

    if patch.triage_enabled.is_some()
        || patch.triage_interval_s.is_some()
        || patch.triage_batch.is_some()
    {
        let triage = ensure_mapping(&mut root, "triage");
        if let Some(v) = patch.triage_enabled {
            triage.insert(yaml_key("enabled"), serde_yaml_ng::Value::Bool(v));
        }
        if let Some(v) = patch.triage_interval_s {
            triage.insert(yaml_key("interval_s"), serde_yaml_ng::Value::from(v));
        }
        if let Some(v) = patch.triage_batch {
            triage.insert(yaml_key("batch"), serde_yaml_ng::Value::from(v));
        }
    }

    let yaml = serde_yaml_ng::to_string(&root)
        .map_err(|e| err(ErrorCode::Internal, format!("serialize hub.yaml: {e}")))?;
    // Schema validation before touching disk.
    let _: HubFile = serde_yaml_ng::from_str(&yaml).map_err(|e| {
        err(
            ErrorCode::BadRequest,
            format!("hub.yaml 校验失败：{}", redact_err_text(&e.to_string())),
        )
    })?;
    Ok(Some(yaml))
}

fn prepare_sources_yaml_patch(
    home: &UtHome,
    patch: &HubSettingsPatch,
) -> Result<String, Box<ApiError>> {
    let mut cfg = SourcesConfig::load(home.root())
        .map_err(|e| err(ErrorCode::BadRequest, format!("sources.yaml: {e}")))?
        .unwrap_or_default();

    if let Some(v) = patch.mail_enabled {
        cfg.mail.enabled = v;
    }
    if let Some(v) = patch.mail_interval_secs {
        cfg.mail.interval_secs = v;
    }
    for mp in &patch.mail_accounts {
        let Some(acc) = cfg.mail.accounts.iter_mut().find(|a| a.id == mp.id) else {
            return Err(err(
                ErrorCode::NotFound,
                format!("找不到邮箱数据源：{}", mp.id),
            ));
        };
        if let Some(mf) = mp.max_fetch {
            acc.max_fetch = Some(mf);
        }
    }
    if let Some(gp) = &patch.git {
        if let Some(v) = gp.enabled {
            cfg.git.enabled = v;
        }
        if let Some(v) = gp.scan_local_projects {
            cfg.git.scan_local_projects = v;
        }
        if let Some(v) = gp.interval_secs {
            cfg.git.interval_secs = v;
        }
        if let Some(v) = gp.lookback_days {
            cfg.git.lookback_days = v;
        }
        if let Some(repos) = &gp.github_repos {
            cfg.git.github_repos = repos
                .iter()
                .map(|r| r.trim().to_owned())
                .filter(|r| !r.is_empty())
                .collect();
        }
        if let Some(repos) = &gp.gitlab_repos {
            cfg.git.gitlab_repos = repos
                .iter()
                .map(|r| GitlabRepoConfig {
                    host: r
                        .host
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    project: r.project.trim().to_owned(),
                })
                .collect();
        }
    }
    for pp in &patch.plugins {
        let Some(pl) = cfg.plugins.iter_mut().find(|p| p.id == pp.id) else {
            return Err(err(
                ErrorCode::NotFound,
                format!("找不到只读插件数据源：{}", pp.id),
            ));
        };
        if let Some(v) = pp.enabled {
            pl.enabled = v;
        }
        if let Some(v) = pp.interval_secs {
            pl.interval_secs = v;
        }
    }

    let yaml = serde_yaml_ng::to_string(&cfg)
        .map_err(|e| err(ErrorCode::Internal, format!("serialize sources.yaml: {e}")))?;
    let _ = SourcesConfig::parse(&yaml)
        .map_err(|e| err(ErrorCode::BadRequest, format!("sources.yaml 校验失败：{e}")))?;
    Ok(yaml)
}

fn build_sources_view(cfg: &SourcesConfig) -> SourcesSettingsView {
    let mail_accounts = cfg
        .mail
        .accounts
        .iter()
        .map(|a| MailSourceSettingView {
            id: a.id.clone(),
            kind: match a.kind {
                MailAccountKind::LarkCli => "lark_cli".to_owned(),
                MailAccountKind::Imap => "imap".to_owned(),
                MailAccountKind::Gmail => "gmail".to_owned(),
            },
            domain: match a.domain {
                SourceDomain::Work => "work".to_owned(),
                SourceDomain::Personal => "personal".to_owned(),
            },
            enabled: cfg.mail.enabled,
            interval_secs: cfg.mail.interval_secs,
            max_fetch: a.max_fetch(),
        })
        .collect();

    let git = Some(GitSourceSettingView {
        enabled: cfg.git.enabled,
        scan_local_projects: cfg.git.scan_local_projects,
        interval_secs: cfg.git.interval_secs,
        lookback_days: cfg.git.lookback_days,
        github_repos: cfg.git.github_repos.clone(),
        gitlab_repos: cfg
            .git
            .gitlab_repos
            .iter()
            .map(|r| GitlabRepoView {
                host: r.host.clone(),
                project: r.project.clone(),
            })
            .collect(),
    });

    // Intentionally omit `command` and `env` from PluginSourceSettingView (security boundary).
    let plugins = cfg
        .plugins
        .iter()
        .map(|p| PluginSourceSettingView {
            id: p.id.clone(),
            domain: match p.domain {
                SourceDomain::Work => "work".to_owned(),
                SourceDomain::Personal => "personal".to_owned(),
            },
            enabled: p.enabled,
            interval_secs: p.interval_secs,
        })
        .collect();

    SourcesSettingsView {
        mail_enabled: cfg.mail.enabled,
        mail_interval_secs: cfg.mail.interval_secs,
        mail_accounts,
        git,
        plugins,
    }
}

fn read_observer_status(
    c: &rusqlite::Connection,
) -> rusqlite::Result<Option<FeishuObserverStatusView>> {
    let raw: Option<String> = c
        .query_row(
            "SELECT value_json FROM kv WHERE key = ?1",
            [OBSERVER_STATUS_KV_KEY],
            |r| r.get(0),
        )
        .optional()?;
    let Some(s) = raw else {
        return Ok(None);
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) else {
        return Ok(None);
    };
    Ok(Some(FeishuObserverStatusView {
        ok: v
            .get("ok")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        last_run_at: v
            .get("last_run_at")
            .and_then(serde_json::Value::as_i64)
            .filter(|&t| t > 0),
        last_ok_at: v
            .get("last_ok_at")
            .and_then(serde_json::Value::as_i64)
            .filter(|&t| t > 0),
        fetched: v
            .get("fetched")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0),
        inserted: v
            .get("inserted")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0),
        enriched_chats: v
            .get("enriched_chats")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0),
        uat_expired: v
            .get("uat_expired")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        consecutive_failures: v
            .get("consecutive_failures")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as u32,
        error: v
            .get("error")
            .and_then(serde_json::Value::as_str)
            .map(redact_err_text),
    }))
}

fn read_known_feishu_chats(
    c: &rusqlite::Connection,
    muted: &BTreeSet<String>,
) -> rusqlite::Result<Vec<KnownFeishuChatView>> {
    let mut stmt = c.prepare_cached(
        "SELECT m.chat_ref, n.display, COALESCE(json_extract(m.media_json, '$.chat_type'), 'group') AS chat_type,
                MAX(m.ts) AS latest_ts
         FROM messages m
         JOIN names n ON n.kind = 'chat' AND n.ref = m.chat_ref
         WHERE m.surface = 'feishu'
         GROUP BY m.chat_ref, n.display
         ORDER BY latest_ts DESC
         LIMIT 40",
    )?;
    let mut seen_names = BTreeSet::new();
    let mut out = Vec::new();
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (chat_ref, name, chat_type) = row?;
        let clean_name = name.trim();
        if clean_name.is_empty() || contains_internal_id(clean_name) {
            continue;
        }
        if !seen_names.insert(clean_name.to_owned()) {
            continue;
        }
        let is_muted = muted.contains(clean_name) || muted.contains(&chat_ref);
        // Key by human-readable name so mute lists stored in `hub.yaml` stay readable and D11-safe.
        out.push(KnownFeishuChatView {
            key: clean_name.to_owned(),
            name: clean_name.to_owned(),
            chat_type,
            muted: is_muted,
        });
    }
    Ok(out)
}

type JobTimerMap = BTreeMap<String, (Option<i64>, Option<i64>, Option<String>)>;

fn read_job_timers(c: &rusqlite::Connection) -> rusqlite::Result<JobTimerMap> {
    let mut stmt = c.prepare_cached(
        "SELECT id, due_at, status, last_fired_at, last_result
         FROM timers WHERE id LIKE 'job:%'",
    )?;
    let mut out = BTreeMap::new();
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<i64>>(3)?,
            r.get::<_, Option<String>>(4)?,
        ))
    })? {
        let (id, due_at, status, last_fired_at, last_result) = row?;
        let next_run_at = (status == "active" && due_at > 0).then_some(due_at);
        let last_error = match last_result.as_deref() {
            Some("gave_up") => Some("连续执行失败".to_owned()),
            Some("missed") => Some("曾错过调度窗口".to_owned()),
            _ => None,
        };
        out.insert(id, (next_run_at, last_fired_at, last_error));
    }
    Ok(out)
}

fn resolve_display_mute_chats(
    c: &rusqlite::Connection,
    muted: &BTreeSet<String>,
) -> rusqlite::Result<Vec<String>> {
    let mut out = BTreeSet::new();
    let mut lookup =
        c.prepare_cached("SELECT display FROM names WHERE kind = 'chat' AND ref = ?1")?;
    for entry in muted {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        if contains_internal_id(trimmed) {
            if let Some(display) = lookup
                .query_row([trimmed], |r| r.get::<_, String>(0))
                .optional()?
            {
                let clean = display.trim();
                if !clean.is_empty() && !contains_internal_id(clean) {
                    out.insert(clean.to_owned());
                }
            }
            continue;
        }
        out.insert(trimmed.to_owned());
    }
    Ok(out.into_iter().collect())
}

/// Reads a hub YAML config safely through `private_file::read_checked` (`O_NOFOLLOW`, owner,
/// non-foreign-write mode check, size cap — eliminating check-then-read TOCTOU).
fn read_yaml_checked(path: &Path) -> Result<Option<String>, Box<ApiError>> {
    match read_checked(path, MAX_CONFIG_BYTES, Strictness::NoForeignWrite) {
        Ok(Some(bytes)) => String::from_utf8(bytes.to_vec())
            .map(Some)
            .map_err(|_| err(ErrorCode::BadRequest, "配置文件不是有效的 UTF-8 文本")),
        Ok(None) => Ok(None),
        Err(FileError::NotAFile { .. } | FileError::Owner { .. } | FileError::Mode { .. }) => {
            Err(err(
                ErrorCode::Forbidden,
                format!("拒绝读取不安全或符号链接配置文件：{}", path.display()),
            ))
        }
        Err(FileError::TooLarge { .. }) => Err(err(
            ErrorCode::BadRequest,
            format!("配置文件超过大小上限：{}", path.display()),
        )),
        Err(FileError::Io { source, .. }) => Err(err(
            ErrorCode::Unavailable,
            format!("reading {}: {source}", path.display()),
        )),
    }
}

fn ensure_not_symlink(path: &Path) -> Result<Option<u32>, Box<ApiError>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(err(
                    ErrorCode::Forbidden,
                    format!("拒绝写入符号链接配置文件：{}", path.display()),
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                Ok(Some(meta.permissions().mode() & 0o644))
            }
            #[cfg(not(unix))]
            {
                Ok(None)
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(err(
            ErrorCode::Unavailable,
            format!("inspect config {}: {e}", path.display()),
        )),
    }
}

/// Atomically writes a config YAML file (refusing symlinks, preserving tight permissions or
/// defaulting to `0600`; when `private_only` is true, always writes `0600`), then fsyncs the
/// parent directory.
fn write_yaml_atomic(path: &Path, yaml: &str, private_only: bool) -> Result<(), Box<ApiError>> {
    let existing_mode = ensure_not_symlink(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| err(ErrorCode::Internal, "config path has no parent directory"))?;
    std::fs::create_dir_all(parent)
        .map_err(|e| err(ErrorCode::Unavailable, format!("create config dir: {e}")))?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.yaml");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(".{file_name}.tmp.{}.{nonce}", std::process::id()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        let mode = if private_only {
            0o600
        } else {
            existing_mode.unwrap_or(0o600) | 0o600
        };
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, mode);
    }
    #[cfg(not(unix))]
    let _ = (existing_mode, private_only);
    let mut f = opts
        .open(&tmp)
        .map_err(|e| err(ErrorCode::Unavailable, format!("open temp config: {e}")))?;
    if let Err(e) = f.write_all(yaml.as_bytes()).and_then(|()| f.sync_all()) {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        return Err(err(
            ErrorCode::Unavailable,
            format!("write temp config: {e}"),
        ));
    }
    drop(f);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err(ErrorCode::Unavailable, format!("replace config: {e}")));
    }
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    let _ = cli_bin_available; // keep visibility check clean across targets
    Ok(())
}
