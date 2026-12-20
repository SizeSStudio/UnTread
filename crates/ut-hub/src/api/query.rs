//! Read-only queries. Each runs in one read transaction (consistent snapshot); `Bootstrap` reads its
//! `seq` in the same snapshot so the client can subscribe from exactly there.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use ut_protocol::api::types::{DeviceId, ProjectId};
use ut_protocol::api::views::NodeView;
use ut_protocol::api::views::{
    ApprovalStatus, ApprovalsPage, BrowserMcpStatusView, ExternalSourceStatusView,
    FiveRingSlotView, FiveRingsView, HubDiagnosticsView, OutboxPage, OwnerChartView,
    ProjectEventsReply, ProjectViewContentView, ProjectViewHealthView, ProjectsPage, ReviewsPage,
    RingHighlightView, SelfPageContentView, SelfPageSummaryView, SourcesStatusReply, TasksPage,
    ThreadsPage, TodayBriefingReply,
};
use ut_protocol::api::{ApiError, Bootstrap, ErrorCode, ItemsPage, Query, QueryResult, Reply};

use super::views::{self, NodeLive};
use super::{Api, api_error, blobs, internal};
use crate::config::roles::RoleTable;
use crate::store::StoreError;

/// Upper bound on local filesystem skills/MCP discovery so a wedged mount can never hang a query.
const SKILLS_DISCOVER_TIMEOUT: Duration = Duration::from_secs(3);

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;

fn limit(l: Option<u32>) -> u32 {
    l.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
}

fn not_found(what: &str) -> ApiError {
    api_error(ErrorCode::NotFound, format!("no such {what}"))
}

#[derive(Debug)]
enum QErr {
    Api(Box<ApiError>),
    Store(StoreError),
}

impl From<StoreError> for QErr {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<rusqlite::Error> for QErr {
    fn from(e: rusqlite::Error) -> Self {
        Self::Store(StoreError::Sqlite(e))
    }
}

pub(crate) async fn query(api: &Api, q: Query) -> Reply {
    if let Query::BlobRead { blob, offset } = q {
        let dir = api.opts().blobs_dir.clone();
        return match tokio::task::spawn_blocking(move || blobs::read_chunk(&dir, &blob, offset))
            .await
        {
            Ok(Ok(chunk)) => Reply::Ok {
                result: QueryResult::BlobRead(chunk),
            },
            Ok(Err(e)) => Reply::Error(*e),
            Err(e) => Reply::Error(internal(e)),
        };
    }
    // Never run filesystem walks (`skills::discover`) while holding a SQLite ReadPool connection:
    // resolve only the optional project's root_path first, drop the reader, then walk in a bounded
    // blocking task.
    if let Query::SkillsList { project } = q {
        let root: Option<String> = match project {
            Some(p) => match api
                .store()
                .read(move |c| -> Result<Option<String>, QErr> {
                    Ok(
                        c.prepare_cached("SELECT root_path FROM projects WHERE id = ?1")?
                            .query_row([&p.0], |r| r.get(0))
                            .optional()?,
                    )
                })
                .await
            {
                Ok(Some(path)) => Some(path),
                Ok(None) => return Reply::Error(not_found("project")),
                Err(QErr::Api(e)) => return Reply::Error(*e),
                Err(QErr::Store(e)) => return Reply::Error(internal(e)),
            },
            None => None,
        };
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let task = tokio::task::spawn_blocking(move || {
            crate::skills::discover(home.as_deref(), root.as_deref().map(Path::new))
        });
        return match tokio::time::timeout(SKILLS_DISCOVER_TIMEOUT, task).await {
            Ok(Ok(reply)) => Reply::Ok {
                result: QueryResult::SkillsList(reply),
            },
            Ok(Err(e)) => Reply::Error(internal(e)),
            Err(_) => {
                tracing::warn!("Query::SkillsList timed out after {SKILLS_DISCOVER_TIMEOUT:?}");
                Reply::Ok {
                    result: QueryResult::SkillsList(ut_protocol::api::views::SkillsListReply {
                        skills: Vec::new(),
                        mcp_servers: vec![ut_protocol::api::views::McpServerSummary {
                            name: "untread".into(),
                            transport: "bridge".into(),
                            enabled: true,
                        }],
                    }),
                }
            }
        };
    }
    if let Query::Diff { lane } = q {
        type DiffLookup = (
            Option<ut_protocol::api::views::WorkdirView>,
            Option<DeviceId>,
            ut_protocol::api::views::DiffPayload,
        );
        let lane_id = lane.0.clone();
        let meta = api
            .store()
            .read(move |c| -> Result<Option<DiffLookup>, QErr> {
                if views::lane_kind(c, &lane_id)?.is_none() {
                    return Ok(None);
                }
                let workdir: Option<ut_protocol::api::views::WorkdirView> = c
                    .prepare_cached("SELECT workdir_json FROM lanes WHERE id = ?1")?
                    .query_row([&lane_id], |r| r.get::<_, Option<String>>(0))
                    .optional()?
                    .flatten()
                    .and_then(|raw| serde_json::from_str(&raw).ok());
                let last_node: Option<DeviceId> = c
                    .prepare_cached(
                        "SELECT node_id FROM runs WHERE lane = ?1 AND node_id IS NOT NULL
                         ORDER BY started_at DESC, rowid DESC LIMIT 1",
                    )?
                    .query_row([&lane_id], |r| r.get::<_, Option<String>>(0))
                    .optional()?
                    .flatten()
                    .map(DeviceId);
                let tool_diff = views::lane_tool_diff(c, &lane_id)?;
                Ok(Some((workdir, last_node, tool_diff)))
            })
            .await;
        let (workdir, last_node, tool_diff) = match meta {
            Ok(Some(v)) => v,
            Ok(None) => return Reply::Error(not_found("thread")),
            Err(QErr::Api(e)) => return Reply::Error(*e),
            Err(QErr::Store(e)) => return Reply::Error(internal(e)),
        };
        if let Some(wd) = workdir
            && !wd.path.trim().is_empty()
        {
            let target_node = wd.node.or(last_node);
            if let Some(live_diff) = api
                .nodes()
                .git_diff(
                    target_node,
                    ut_protocol::node::DiffRequest {
                        path: wd.path,
                        base: None,
                        head: None,
                        max_inline_bytes: Some(128 * 1024),
                    },
                    Duration::from_secs(5),
                )
                .await
                && (!live_diff.files.is_empty()
                    || live_diff.unified.as_deref().is_some_and(|u| !u.is_empty()))
            {
                return Reply::Ok {
                    result: QueryResult::Diff(live_diff),
                };
            }
        }
        return Reply::Ok {
            result: QueryResult::Diff(tool_diff),
        };
    }
    if let Query::NodeExternalSessions {
        node,
        agent,
        cwd,
        limit: lim,
    } = q
    {
        return match api
            .nodes()
            .list_external_sessions(node, agent, cwd, lim, Duration::from_secs(5))
            .await
        {
            Ok(sessions) => Reply::Ok {
                result: QueryResult::NodeExternalSessions(
                    ut_protocol::api::ExternalSessionsReply { sessions },
                ),
            },
            Err(msg) => Reply::Error(api_error(ErrorCode::Unavailable, msg)),
        };
    }
    if matches!(q, Query::SourcesStatus) {
        return Reply::Ok {
            result: QueryResult::SourcesStatus(sources_status_reply(api).await),
        };
    }
    if matches!(q, Query::HubDiagnostics) {
        return Reply::Ok {
            result: QueryResult::HubDiagnostics(hub_diagnostics_reply(api).await),
        };
    }
    if matches!(q, Query::OwnerChart) {
        return Reply::Ok {
            result: QueryResult::OwnerChart(Box::new(owner_chart_reply(api).await)),
        };
    }
    if let Query::OwnerSelfPage { path } = q {
        return owner_self_page_reply(api, &path).await;
    }
    if matches!(q, Query::FiveRingsSummary) {
        return Reply::Ok {
            result: QueryResult::FiveRingsSummary(five_rings_reply(api).await),
        };
    }
    if matches!(q, Query::BrowserMcpStatus) {
        return Reply::Ok {
            result: QueryResult::BrowserMcpStatus(browser_mcp_status_reply().await),
        };
    }
    if matches!(q, Query::HubSettings) {
        return match api.runtime_settings_handle() {
            Some(rt) => match rt.view().await {
                Ok(v) => Reply::Ok {
                    result: QueryResult::HubSettings(Box::new(v)),
                },
                Err(e) => Reply::Error(*e),
            },
            None => Reply::Error(api_error(
                ErrorCode::Unavailable,
                "hub home directory is not configured for hub settings",
            )),
        };
    }
    if let Query::ProjectViewContent { project, view_id } = q {
        return project_view_content_reply(api, &project, &view_id).await;
    }
    if let Query::ProjectViewHealth { project, view_id } = q {
        return project_view_health_reply(api, &project, &view_id).await;
    }
    let roles = api.roles().current();
    let nodes = api.nodes().clone();
    let api2 = api.clone();
    let res = api
        .store()
        .read(move |c| {
            let live = |d: &DeviceId| nodes.live(d);
            run(c, &api2, &roles, &live, q)
        })
        .await;
    match res {
        Ok(result) => {
            // One-shot latches (DESIGN §寸6): consume staged Rest-entry nourish flip and
            // 3-consecutive-day body decline prompt once surfaced so polls never re-nag.
            match &result {
                QueryResult::SoulStatus(st) if !st.rest_nourish_titles.is_empty() => {
                    let _ = api
                        .store()
                        .write(crate::life::consume_rest_nourish_flip_in_tx)
                        .await;
                }
                QueryResult::LifeWorkbench(wb) if wb.body_decline_hint.is_some() => {
                    let _ = api
                        .store()
                        .write(crate::life::consume_body_decline_hint_in_tx)
                        .await;
                }
                _ => {}
            }
            Reply::Ok { result }
        }
        Err(QErr::Api(e)) => Reply::Error(*e),
        Err(QErr::Store(e)) => Reply::Error(internal(e)),
    }
}

pub(crate) async fn sources_status_reply(api: &Api) -> SourcesStatusReply {
    let Some(home) = api.opts().resolved_home_dir() else {
        return SourcesStatusReply {
            configured: false,
            config_error: None,
            sources: Vec::new(),
        };
    };
    let home_for_cfg = home.clone();
    let cfg_res =
        tokio::task::spawn_blocking(move || crate::sources::SourcesConfig::load(&home_for_cfg))
            .await
            .ok();
    let statuses = api
        .store()
        .read(|c| crate::sources::read_statuses(c).map_err(StoreError::from))
        .await
        .unwrap_or_default();
    match cfg_res {
        Some(Ok(Some(cfg))) => {
            let mut sources = Vec::new();
            for acc in &cfg.mail.accounts {
                let key = crate::sources::mail_status_key(&acc.id);
                let st = statuses.get(&key);
                sources.push(source_view_row(
                    format!("mail:{}", acc.id),
                    "mail",
                    format!("邮件 · {}", acc.id),
                    Some(cfg.mail.interval_secs),
                    cfg.mail.enabled,
                    st,
                ));
            }
            if cfg.git.enabled
                || !cfg.git.github_repos.is_empty()
                || !cfg.git.gitlab_repos.is_empty()
                || statuses.contains_key(crate::sources::GIT_STATUS_KEY)
            {
                let st = statuses.get(crate::sources::GIT_STATUS_KEY);
                sources.push(source_view_row(
                    "git".into(),
                    "git",
                    "Git 仓库与提交".into(),
                    Some(cfg.git.interval_secs),
                    cfg.git.enabled,
                    st,
                ));
            }
            for p in &cfg.plugins {
                let key = crate::sources::plugin_status_key(&p.id);
                let st = statuses.get(&key);
                sources.push(source_view_row(
                    format!("plugin:{}", p.id),
                    "plugin",
                    format!("插件 · {}", p.id),
                    Some(p.interval_secs),
                    p.enabled,
                    st,
                ));
            }
            let problems = cfg.problems();
            let config_error = (!problems.is_empty()).then(|| problems.join("; "));
            SourcesStatusReply {
                configured: cfg.any_enabled() || !sources.is_empty(),
                config_error,
                sources,
            }
        }
        Some(Ok(None)) => SourcesStatusReply {
            configured: false,
            config_error: None,
            sources: Vec::new(),
        },
        Some(Err(e)) => SourcesStatusReply {
            configured: false,
            config_error: Some(e.to_string()),
            sources: Vec::new(),
        },
        None => SourcesStatusReply {
            configured: false,
            config_error: Some("failed to read sources configuration".into()),
            sources: Vec::new(),
        },
    }
}

fn source_view_row(
    id: String,
    kind: &str,
    label: String,
    interval_secs: Option<u64>,
    enabled: bool,
    st: Option<&crate::sources::SourceStatus>,
) -> ExternalSourceStatusView {
    match st {
        Some(s) => ExternalSourceStatusView {
            id,
            kind: kind.to_owned(),
            label,
            interval_secs,
            enabled,
            ok: s.ok,
            last_run_at: (s.last_run_at > 0).then_some(s.last_run_at),
            last_ok_at: s.last_ok_at.filter(|&t| t > 0),
            fetched: s.fetched,
            added: s.added,
            updated: s.updated,
            unchanged: s.unchanged,
            skipped: s.skipped,
            project_events: s.project_events,
            total_written: s.total_written,
            error: s.error.clone(),
        },
        None => ExternalSourceStatusView {
            id,
            kind: kind.to_owned(),
            label,
            interval_secs,
            enabled,
            ok: false,
            last_run_at: None,
            last_ok_at: None,
            fetched: 0,
            added: 0,
            updated: 0,
            unchanged: 0,
            skipped: 0,
            project_events: 0,
            total_written: 0,
            error: None,
        },
    }
}

fn shorten_home(path: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from)
        && let Ok(rel) = path.strip_prefix(&home)
    {
        return format!("~/{}", rel.display());
    }
    path.display().to_string()
}

async fn hub_diagnostics_reply(api: &Api) -> HubDiagnosticsView {
    let home = api.opts().resolved_home_dir();
    let home_display = home.as_deref().map(shorten_home);
    let (db_size_bytes, kb_size_bytes, kb_engine) = match home.clone() {
        Some(h) => tokio::task::spawn_blocking(move || {
            let db_size = std::fs::metadata(h.join("ut.db"))
                .map(|m| m.len())
                .unwrap_or(0);
            let kb_path = crate::sources::SourcesContext::kb_path(&h);
            let kb_size = std::fs::metadata(&kb_path).map(|m| m.len()).unwrap_or(0);
            let kb_engine = if kb_size > 0 {
                "native_ut_kb".to_owned()
            } else {
                "offline".to_owned()
            };
            (db_size, kb_size, kb_engine)
        })
        .await
        .unwrap_or_else(|_| (0, 0, "offline".to_owned())),
        None => (0, 0, "offline".to_owned()),
    };
    let sources = sources_status_reply(api).await;
    let sources_enabled = sources.sources.iter().filter(|s| s.enabled).count() as u32;
    let sources_failing = sources
        .sources
        .iter()
        .filter(|s| s.enabled && s.last_run_at.is_some() && !s.ok)
        .count() as u32;
    let active_tz = api
        .attached_runtime_settings()
        .map(|rt| rt.current().tz_name())
        .or_else(|| api.opts().active_tz.clone())
        .unwrap_or_else(|| crate::timers::TimerClock::from_env().zone_name());
    HubDiagnosticsView {
        hub_version: api.info().version.version.clone(),
        protocol_version: api.info().protocol,
        schema_version: crate::store::SCHEMA_VERSION,
        uptime_secs: api.uptime_secs(),
        active_tz,
        home_display,
        db_size_bytes,
        kb_size_bytes,
        kb_engine,
        sources_enabled,
        sources_failing,
        relay_state: crate::boot::status::relay_text(api.relay_state()),
        feishu_state: api.feishu_state(),
    }
}

fn classify_self_page(path: &str) -> &'static str {
    if path == "VOICE.md" {
        "voice"
    } else if path == "self/practice.md" {
        "practice"
    } else if path.starts_with("self/reviews/") {
        "review"
    } else if path.starts_with("self/outlooks/") {
        "outlook"
    } else if path.starts_with("self/charts/") {
        "chart"
    } else {
        "note"
    }
}

pub(crate) async fn owner_chart_reply(api: &Api) -> OwnerChartView {
    let Some(mem) = api.memory() else {
        return crate::chart::build_owner_chart(
            None,
            Vec::new(),
            Some("个人记忆仓库尚未挂载，请完成主端初始化后再查看。".into()),
        );
    };
    let mut notice = None;
    let profile = match mem.read_self_profile().await {
        Ok(Some(doc)) => match crate::chart::parse_self_yaml(&doc.raw_yaml) {
            Ok(p) => p,
            Err(e) => {
                notice = Some(e);
                None
            }
        },
        Ok(None) => None,
        Err(_) => {
            notice = Some("读取 self.yaml 失败。".into());
            None
        }
    };
    let mut self_pages: Vec<SelfPageSummaryView> = Vec::new();
    if let Ok(Some(voice)) = mem.read_page("VOICE.md").await {
        let title = voice
            .content
            .lines()
            .find_map(|l| l.trim().strip_prefix("# "))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "口吻约定".to_owned());
        self_pages.push(SelfPageSummaryView {
            category: "voice".to_owned(),
            title,
            summary: Some("口吻 · 说话风格".to_owned()),
            size_bytes: voice.bytes as u64,
            path: "VOICE.md".to_owned(),
        });
    }
    let mut nested: Vec<SelfPageSummaryView> = mem
        .list_prefix("self")
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|it| it.path.ends_with(".md"))
        .map(|it| SelfPageSummaryView {
            category: classify_self_page(&it.path).to_owned(),
            title: if it.title.trim().is_empty() {
                it.path.clone()
            } else {
                it.title
            },
            summary: it.summary,
            size_bytes: it.bytes as u64,
            path: it.path,
        })
        .collect();
    // Surface `self/practice.md` right behind `VOICE.md` so the owner's current focus is always easy to reach.
    nested.sort_by_key(|p| if p.path == "self/practice.md" { 0 } else { 1 });
    self_pages.extend(nested);
    crate::chart::build_owner_chart(profile.as_ref(), self_pages, notice)
}

async fn owner_self_page_reply(api: &Api, raw_path: &str) -> Reply {
    let path = raw_path.trim().trim_start_matches('/');
    let allowed = path == "VOICE.md" || (path.starts_with("self/") && path.ends_with(".md"));
    if !allowed || path.contains("..") {
        return Reply::Error(api_error(
            ErrorCode::BadRequest,
            "仅支持读取 self/ 目录下的 Markdown 页面或 VOICE.md",
        ));
    }
    let Some(mem) = api.memory() else {
        return Reply::Error(api_error(ErrorCode::Unavailable, "记忆仓库尚未挂载"));
    };
    match mem.read_page(path).await {
        Ok(Some(page)) => {
            let title = page
                .content
                .lines()
                .find_map(|l| l.trim().strip_prefix("# "))
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| page.path.clone());
            Reply::Ok {
                result: QueryResult::OwnerSelfPage(SelfPageContentView {
                    path: page.path,
                    title,
                    content: page.content,
                }),
            }
        }
        Ok(None) => Reply::Error(not_found("self page")),
        Err(e) => Reply::Error(api_error(ErrorCode::BadRequest, e.to_string())),
    }
}

async fn browser_mcp_status_reply() -> BrowserMcpStatusView {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let task = tokio::task::spawn_blocking(move || {
        crate::skills::discover_browser_mcp(home.as_deref(), None)
    });
    match tokio::time::timeout(SKILLS_DISCOVER_TIMEOUT, task).await {
        Ok(Ok(v)) => v,
        _ => BrowserMcpStatusView {
            ready_count: 0,
            opt_in_note: "检测浏览器 MCP 超时，请稍后重试。".into(),
            entries: Vec::new(),
        },
    }
}

async fn five_rings_reply(api: &Api) -> FiveRingsView {
    let now = crate::store::now_ms();
    // 1. SQLite summary counts & highlights
    let (
        active_projects,
        running_runs,
        pending_approvals,
        pending_outbox,
        waiting_items,
        active_timers,
        recent_events_7d,
        top_do_highlights,
    ) = api
        .store()
        .read(move |c| -> Result<_, StoreError> {
            let count_u64 = |sql: &str| -> rusqlite::Result<u64> {
                c.query_row(sql, [], |r| r.get::<_, i64>(0))
                    .map(|v| v.max(0) as u64)
            };
            let active_projects =
                count_u64("SELECT COUNT(*) FROM projects WHERE archived_at IS NULL")?;
            let running_runs = count_u64(
                "SELECT COUNT(*) FROM runs WHERE status IN ('starting', 'running')",
            )?;
            let pending_approvals =
                count_u64("SELECT COUNT(*) FROM approvals WHERE status = 'pending'")?;
            let pending_outbox = count_u64(
                "SELECT COUNT(*) FROM outbox WHERE status IN ('queued_unsent', 'approved', 'awaiting_auth')",
            )?;
            let waiting_items: u64 = views::waiting(c)
                .map(|w| w.len() as u64)
                .unwrap_or(pending_approvals + pending_outbox);
            let active_timers = count_u64("SELECT COUNT(*) FROM timers WHERE status = 'active'")?;
            let week_ago = now - 7 * 24 * 3600 * 1000;
            let recent_project_events: u64 = c
                .query_row(
                    "SELECT COUNT(*) FROM project_events WHERE dismissed_at IS NULL AND occurred_at >= ?1",
                    [week_ago],
                    |r| r.get::<_, i64>(0),
                )
                .map(|v| v.max(0) as u64)?;
            let recent_triage_events: u64 = c
                .query_row(
                    "SELECT COUNT(*) FROM events WHERE state IN ('open', 'seen', 'done') AND created_at >= ?1",
                    [week_ago],
                    |r| r.get::<_, i64>(0),
                )
                .map(|v| v.max(0) as u64)?;
            let recent_events_7d = recent_project_events + recent_triage_events;

            let mut highlights = Vec::new();
            let mut st = c.prepare(
                "SELECT id, name FROM projects WHERE archived_at IS NULL ORDER BY updated_at DESC LIMIT 3",
            )?;
            for (id, name) in st
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .flatten()
            {
                highlights.push(RingHighlightView {
                    title: name,
                    detail: Some("活跃项目".into()),
                    target: Some(format!("project:{id}")),
                });
            }
            Ok((
                active_projects,
                running_runs,
                pending_approvals,
                pending_outbox,
                waiting_items,
                active_timers,
                recent_events_7d,
                highlights,
            ))
        })
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "FiveRingsSummary store query failed");
            (0, 0, 0, 0, 0, 0, 0, Vec::new())
        });

    // 2. KB (run in spawn_blocking so Tokio workers never block on ut-kb.sqlite) & sources & memory
    let api_kb = api.clone();
    let kb_docs = tokio::task::spawn_blocking(move || {
        kb_overview(&api_kb).ok().map(|k| k.documents).unwrap_or(0)
    })
    .await
    .unwrap_or(0);
    let sources = sources_status_reply(api).await;
    let enabled_sources = sources.sources.iter().filter(|s| s.enabled).count() as u64;
    let failing_sources = sources
        .sources
        .iter()
        .filter(|s| s.enabled && s.last_run_at.is_some() && !s.ok)
        .count() as u64;

    let (memory_pages, self_pages, recent_commits, chart_configured, day_master_summary) =
        if let Some(mem) = api.memory() {
            let all_pages = mem.list_prefix("").await.unwrap_or_default();
            let self_list: Vec<_> = all_pages
                .iter()
                .filter(|p| p.path.starts_with("self/") && p.path.ends_with(".md"))
                .cloned()
                .collect();
            let commits = mem.history(5).await.unwrap_or_default();
            let profile = mem
                .read_self_profile()
                .await
                .ok()
                .flatten()
                .and_then(|d| crate::chart::parse_self_yaml(&d.raw_yaml).ok().flatten());
            let dm = profile.as_ref().map(|p| {
                let b = crate::chart::compute_bazi(p);
                format!(
                    "日主 {}（{}）· 命宫 {}",
                    b.day_master, b.day_master_element, b.life_palace
                )
            });
            (
                all_pages.len() as u64,
                self_list,
                commits,
                profile.is_some(),
                dm,
            )
        } else {
            (0, Vec::new(), Vec::new(), false, None)
        };

    let review_pages: Vec<_> = self_pages
        .iter()
        .filter(|p| p.path.starts_with("self/reviews/") || p.path.starts_with("self/outlooks/"))
        .collect();

    let mut do_highlights = vec![RingHighlightView {
        title: if waiting_items > 0 {
            format!(
                "待你定夺 {waiting_items} 项（审批 {pending_approvals} · 外发 {pending_outbox}）"
            )
        } else {
            "当前无阻塞待决项".into()
        },
        detail: Some(format!(
            "运行中 {running_runs} 条 · 活跃项目 {active_projects} 个"
        )),
        target: Some("board".into()),
    }];
    do_highlights.extend(top_do_highlights);

    let mut read_highlights = vec![
        RingHighlightView {
            title: format!("本地知识库 {kb_docs} 篇已索引"),
            detail: Some(if failing_sources > 0 {
                format!("外部来源 {enabled_sources} 个（{failing_sources} 个异常）")
            } else {
                format!("外部来源 {enabled_sources} 个同步正常")
            }),
            target: Some("knowledge".into()),
        },
        RingHighlightView {
            title: format!("长期记忆与笔记 {memory_pages} 篇"),
            detail: Some(format!("其中 self/ 私人页 {} 篇", self_pages.len())),
            target: Some("chart".into()),
        },
    ];
    for s in sources.sources.iter().take(2) {
        read_highlights.push(RingHighlightView {
            title: s.label.clone(),
            detail: Some(if s.ok {
                format!("已写入 {} 条", s.total_written)
            } else if let Some(err) = &s.error {
                err.clone()
            } else {
                "尚未运行".into()
            }),
            target: Some("settings".into()),
        });
    }

    let mut cross_highlights = vec![RingHighlightView {
        title: if chart_configured {
            "本命盘已就绪（仅本人客户端可见）".into()
        } else {
            "尚未配置出生信息，点击进入命盘配置".into()
        },
        detail: day_master_summary.or_else(|| Some("四柱八字 · 十二宫 · 复盘互参".into())),
        target: Some("chart".into()),
    }];
    cross_highlights.push(RingHighlightView {
        title: format!("近 7 天跨来源事件 {recent_events_7d} 条"),
        detail: Some("聚合邮件、Git 与巡检多视角脉络".into()),
        target: Some("today".into()),
    });

    let mut aware_highlights: Vec<RingHighlightView> = review_pages
        .iter()
        .take(3)
        .map(|p| RingHighlightView {
            title: if p.title.trim().is_empty() {
                p.path.clone()
            } else {
                p.title.clone()
            },
            detail: p.summary.clone().or_else(|| Some(p.path.clone())),
            target: Some(format!("self:{}", p.path)),
        })
        .collect();
    if aware_highlights.is_empty() {
        aware_highlights.push(RingHighlightView {
            title: "暂无落档复盘或前瞻".into(),
            detail: Some("可在主对话发起月度/项目复盘，自动归档到 self/reviews/".into()),
            target: Some("chart".into()),
        });
    }

    let mut change_highlights: Vec<RingHighlightView> = recent_commits
        .iter()
        .take(3)
        .map(|c| RingHighlightView {
            title: c.summary.clone(),
            detail: Some(format!("提交 {}", &c.sha[..c.sha.len().min(7)])),
            target: Some("settings".into()),
        })
        .collect();
    if change_highlights.is_empty() {
        change_highlights.push(RingHighlightView {
            title: format!("已启用 {active_timers} 项定时巡检与自动化"),
            detail: Some("可在设置中调整规则、数据源与默认偏好".into()),
            target: Some("settings".into()),
        });
    }

    // Wave 3 real counts for rear 3 rings (参/觉/改) & life notes.
    let (readings_cnt, crosschecks_cnt, outlooks_cnt, reviews_cnt, self_items_cnt, life_notes_cnt) =
        api.store()
            .read(|c| -> Result<_, StoreError> {
                let q = |sql: &str| -> u64 {
                    c.query_row(sql, [], |r| r.get::<_, i64>(0))
                        .map(|v| v.max(0) as u64)
                        .unwrap_or(0)
                };
                Ok((
                    q("SELECT COUNT(*) FROM readings"),
                    q("SELECT COUNT(*) FROM crosschecks"),
                    q("SELECT COUNT(*) FROM outlooks"),
                    q("SELECT COUNT(*) FROM personal_reviews"),
                    q("SELECT COUNT(*) FROM self_items WHERE status IN ('confirmed', 'see_off', 'candidate')"),
                    q("SELECT COUNT(*) FROM life_notes"),
                ))
            })
            .await
            .unwrap_or((0, 0, 0, 0, 0, 0));

    FiveRingsView {
        generated_at: now,
        rings: vec![
            FiveRingSlotView {
                id: "do".into(),
                name: "办".into(),
                summary: format!(
                    "{active_projects} 个活跃项目 · {running_runs} 条在跑 · {waiting_items} 项待决"
                ),
                metric_label: "待定夺".into(),
                metric_value: waiting_items,
                highlights: do_highlights,
            },
            FiveRingSlotView {
                id: "read".into(),
                name: "读".into(),
                summary: format!(
                    "知识库 {kb_docs} 篇 · 外部来源 {enabled_sources} 路 · 记忆 {memory_pages} 篇 · 随手记 {life_notes_cnt} 条"
                ),
                metric_label: "知识库".into(),
                metric_value: kb_docs,
                highlights: read_highlights,
            },
            FiveRingSlotView {
                id: "cross".into(),
                name: "参".into(),
                summary: if readings_cnt + crosschecks_cnt > 0 {
                    format!("{readings_cnt} 条单门解读 · {crosschecks_cnt} 次多视角互参")
                } else if chart_configured {
                    "多源事件与个人命盘已接入，支持交叉对照".into()
                } else {
                    format!("近 7 天汇总 {recent_events_7d} 条多源事件，可补充本命盘与六爻视角")
                },
                metric_label: "解读与互参".into(),
                metric_value: (readings_cnt + crosschecks_cnt).max(recent_events_7d),
                highlights: cross_highlights,
            },
            FiveRingSlotView {
                id: "aware".into(),
                name: "觉".into(),
                summary: format!(
                    "{outlooks_cnt} 份前瞻 · {} 篇复盘 · {active_timers} 项定时节律",
                    reviews_cnt + review_pages.len() as u64
                ),
                metric_label: "前瞻与复盘".into(),
                metric_value: outlooks_cnt + reviews_cnt + review_pages.len() as u64,
                highlights: aware_highlights,
            },
            FiveRingSlotView {
                id: "change".into(),
                name: "改".into(),
                summary: format!(
                    "{self_items_cnt} 条习气/节律 · 最近 {} 条记忆演化",
                    recent_commits.len()
                ),
                metric_label: "习气与演化".into(),
                metric_value: self_items_cnt + recent_commits.len() as u64,
                highlights: change_highlights,
            },
        ],
    }
}

fn run(
    c: &Connection,
    api: &Api,
    roles: &RoleTable,
    live: &dyn Fn(&DeviceId) -> NodeLive,
    q: Query,
) -> Result<QueryResult, QErr> {
    Ok(match q {
        Query::Bootstrap => QueryResult::Bootstrap(Box::new(bootstrap(c, api, roles, live)?)),
        Query::ThreadItems {
            lane,
            before,
            limit: l,
        } => {
            if views::lane_kind(c, &lane.0)?.is_none() {
                return Err(QErr::Api(Box::new(not_found("thread"))));
            }
            let (items, more) =
                views::thread_items(c, &lane.0, before.as_ref().map(|b| b.0.as_str()), limit(l))?;
            QueryResult::ThreadItems(ItemsPage { items, more })
        }
        Query::ItemGet { item } => QueryResult::ItemGet(
            views::item(c, &item.0)?.ok_or_else(|| QErr::Api(Box::new(not_found("item"))))?,
        ),
        Query::ProjectStatus { project } => QueryResult::ProjectStatus(
            views::project_status(c, &project.0, roles)?
                .ok_or_else(|| QErr::Api(Box::new(not_found("status page"))))?,
        ),
        Query::OutboxGet { outbox } => QueryResult::OutboxGet(
            views::outbox(c, &outbox.0)?
                .ok_or_else(|| QErr::Api(Box::new(not_found("outbox entry"))))?,
        ),
        Query::Diff { lane } => {
            if views::lane_kind(c, &lane.0)?.is_none() {
                return Err(QErr::Api(Box::new(not_found("thread"))));
            }
            QueryResult::Diff(views::lane_tool_diff(c, &lane.0)?)
        }
        Query::Progress { lane } => QueryResult::Progress(
            views::progress(c, &lane.0)?
                .ok_or_else(|| QErr::Api(Box::new(not_found("progress"))))?,
        ),
        Query::ThreadList {
            project,
            archived,
            before,
            limit: l,
        } => {
            let (threads, next) = views::threads(
                c,
                project.as_ref().map(|p| p.0.as_str()),
                Some(archived),
                before.as_deref(),
                limit(l),
            )?;
            QueryResult::ThreadList(ThreadsPage { threads, next })
        }
        Query::ThreadGet { lane } => QueryResult::ThreadGet(
            views::thread(c, &lane.0)?.ok_or_else(|| QErr::Api(Box::new(not_found("thread"))))?,
        ),
        Query::ApprovalList {
            status,
            lane,
            before,
            limit: l,
        } => {
            let (approvals, next) = views::approvals(
                c,
                status,
                lane.as_ref().map(|x| x.0.as_str()),
                before.as_deref(),
                limit(l),
            )?;
            QueryResult::ApprovalList(ApprovalsPage { approvals, next })
        }
        Query::ApprovalGet { approval } => QueryResult::ApprovalGet(
            views::approval(c, &approval.0)?
                .ok_or_else(|| QErr::Api(Box::new(not_found("approval"))))?,
        ),
        Query::OutboxList {
            project,
            status,
            before,
            limit: l,
        } => {
            let (outbox, next) = views::outbox_page(
                c,
                project.as_ref().map(|p| p.0.as_str()),
                status,
                false,
                before.as_deref(),
                limit(l),
            )?;
            QueryResult::OutboxList(OutboxPage { outbox, next })
        }
        Query::TaskList {
            status,
            before,
            limit: l,
        } => {
            let (tasks, next) = views::tasks(c, roles, status, false, before.as_deref(), limit(l))?;
            QueryResult::TaskList(TasksPage { tasks, next })
        }
        Query::TaskGet { task } => QueryResult::TaskGet(
            views::task(c, &task.0, roles)?
                .ok_or_else(|| QErr::Api(Box::new(not_found("task"))))?,
        ),
        Query::ReviewList {
            status,
            before,
            limit: l,
        } => {
            let (reviews, next) = views::reviews(c, status, false, before.as_deref(), limit(l))?;
            QueryResult::ReviewList(ReviewsPage { reviews, next })
        }
        Query::ReviewGet { review } => QueryResult::ReviewGet(
            views::review(c, &review.0)?.ok_or_else(|| QErr::Api(Box::new(not_found("review"))))?,
        ),
        Query::ProjectEvents { project, limit: l } => {
            let limit = limit(l);
            let mut events =
                views::project_events(c, project.as_ref().map(|p| p.0.as_str()), limit)?;
            let mut status_snapshots = Vec::new();
            // A project's older history and calm status snapshots live in the KB (work scope only);
            // unassigned events don't.
            if let Some(p) = &project
                && let Some(kb_db) = api
                    .kb()
                    .and_then(|k| k.readable_native_path(crate::kb::KbScope::WorkOnly))
                && let Some(keys) = views::project_kb_keys(c, &p.0)?
            {
                let kb = crate::kb::timeline::project_events(kb_db, &keys, limit);
                views::merge_kb_events(&mut events, &p.0, kb, limit);
                status_snapshots = crate::kb::timeline::project_status_snapshots(kb_db, &keys, 6);
            }
            QueryResult::ProjectEvents(ProjectEventsReply {
                events,
                status_snapshots,
            })
        }
        Query::TodayBriefing => {
            let tz = api.timezone();
            QueryResult::TodayBriefing(TodayBriefingReply {
                briefing: views::today_briefing_in_tz(c, &tz)?,
            })
        }
        Query::KbOverview => QueryResult::KbOverview(kb_overview(api)?),
        Query::KbSearch {
            query,
            domain,
            limit: l,
        } => QueryResult::KbSearch(kb_search(api, &query, domain.as_deref(), limit(l))?),
        Query::ProjectList { archived } => QueryResult::ProjectList(ProjectsPage {
            projects: views::projects_by_archived(c, archived)?,
        }),
        Query::RuleCandidates => QueryResult::RuleCandidates(crate::rule_review::list(c)?),
        Query::SoulStatus => {
            let tz = api.timezone();
            QueryResult::SoulStatus(Box::new(crate::soul::soul_status_view(
                c,
                crate::store::now_ms(),
                &tz,
            )))
        }
        Query::LearnedList {
            domain,
            include_vetoed,
        } => QueryResult::LearnedList(crate::soul::list_learned_items(
            c,
            domain,
            include_vetoed,
            200,
        )?),
        Query::DreamHistory { limit: l } => {
            let cap = l.unwrap_or(20).clamp(1, 100) as usize;
            QueryResult::DreamHistory(crate::soul::list_dream_runs(c, cap)?)
        }
        Query::LifeWorkbench { limit: l } => {
            let tz = api.timezone();
            let cap = l.unwrap_or(30).clamp(5, 100) as usize;
            QueryResult::LifeWorkbench(Box::new(crate::life::life_workbench_view(
                c,
                crate::store::now_ms(),
                &tz,
                cap,
            )?))
        }
        Query::WeeklyWorkCheckup => {
            let tz = api.timezone();
            QueryResult::WeeklyWorkCheckup(crate::life::weekly_work_checkup(
                c,
                crate::store::now_ms(),
                &tz,
            ))
        }
        Query::LaneInputs { lane } => {
            if views::lane_kind(c, &lane.0)?.is_none() {
                return Err(QErr::Api(Box::new(not_found("thread"))));
            }
            QueryResult::LaneInputs(ut_protocol::api::LaneInputsReply {
                inputs: views::queued_inputs(c, Some(&lane.0))?,
            })
        }
        Query::LaneRuns { lane, limit: lim } => {
            if views::lane_kind(c, &lane.0)?.is_none() {
                return Err(QErr::Api(Box::new(not_found("thread"))));
            }
            QueryResult::LaneRuns(ut_protocol::api::LaneRunsReply {
                runs: views::lane_runs(c, &lane.0, limit(lim))?,
            })
        }
        // Handled before the read transaction.
        Query::BlobRead { .. }
        | Query::SkillsList { .. }
        | Query::SourcesStatus
        | Query::HubDiagnostics
        | Query::OwnerChart
        | Query::OwnerSelfPage { .. }
        | Query::FiveRingsSummary
        | Query::BrowserMcpStatus
        | Query::HubSettings
        | Query::ProjectViewContent { .. }
        | Query::ProjectViewHealth { .. }
        | Query::NodeExternalSessions { .. } => {
            return Err(QErr::Api(Box::new(api_error(
                ErrorCode::BadRequest,
                "unexpected",
            ))));
        }
    })
}

const MAX_PROJECT_VIEW_HTML_BYTES: u64 = 4 * 1024 * 1024;
const PROJECT_VIEW_HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

static LOOPBACK_HEALTH_CLIENT: std::sync::LazyLock<Result<reqwest::Client, String>> =
    std::sync::LazyLock::new(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .resolve(
                "localhost",
                std::net::SocketAddr::V4(std::net::SocketAddrV4::new(
                    std::net::Ipv4Addr::LOCALHOST,
                    0,
                )),
            )
            .timeout(PROJECT_VIEW_HEALTH_TIMEOUT)
            .build()
            .map_err(|e| e.to_string())
    });

async fn project_view_content_reply(api: &Api, project: &ProjectId, view_id: &str) -> Reply {
    type ProjectViewMetaRow = (String, String, Option<String>, Option<String>);
    let pid = project.0.clone();
    let vid = view_id.to_owned();
    let loaded = api
        .store()
        .read(move |c| -> Result<Option<ProjectViewMetaRow>, StoreError> {
                c.prepare_cached(
                    "SELECT root_path, name, summary, config_json FROM projects WHERE id = ?1 AND archived_at IS NULL",
                )?
                .query_row([&pid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .optional()
                .map_err(StoreError::from)
            },
        )
        .await;
    let (root_path, project_name, project_summary, config_json) = match loaded {
        Ok(Some(v)) => v,
        Ok(None) => return Reply::Error(not_found("project")),
        Err(e) => return Reply::Error(internal(e)),
    };

    // Built-in dynamic KB ontology & source-artifact view for Project Home (`活页`).
    if vid == crate::kb::ontology_view::KB_ONTOLOGY_VIEW_ID {
        let Some(kb_db) = api
            .kb()
            .and_then(|k| k.native_path().map(Path::to_path_buf))
            .or_else(|| {
                api.opts()
                    .resolved_home_dir()
                    .map(|h| h.join("ut-kb.sqlite"))
            })
            .filter(|p| p.is_file())
        else {
            return Reply::Error(api_error(
                ErrorCode::Unavailable,
                "原生知识库 ut-kb.sqlite 尚未就绪",
            ));
        };
        let home_dir = api.opts().resolved_home_dir();
        let aliases: Vec<String> = config_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<ut_protocol::api::project::ProjectFile>(s).ok())
            .map(|f| f.aliases)
            .unwrap_or_default();
        let project_id = project.clone();
        let pid_str = project.0.clone();
        let rendered = tokio::task::spawn_blocking(move || {
            let html = crate::kb::ontology_view::render_project_ontology_html(
                home_dir.as_deref(),
                &kb_db,
                &pid_str,
                &project_name,
                project_summary.as_deref(),
                &aliases,
            )?;
            use sha2::{Digest as _, Sha256};
            let sha256 = hex::encode(Sha256::digest(html.as_bytes()));
            let mtime_ms = std::fs::metadata(&kb_db)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as i64);
            Ok::<_, String>(ProjectViewContentView {
                project_id,
                view_id: crate::kb::ontology_view::KB_ONTOLOGY_VIEW_ID.into(),
                title: crate::kb::ontology_view::KB_ONTOLOGY_VIEW_TITLE.into(),
                resolved_path: kb_db.to_string_lossy().into_owned(),
                html,
                sha256,
                mtime_ms: Some(mtime_ms),
            })
        })
        .await;
        return match rendered {
            Ok(Ok(view)) => Reply::Ok {
                result: QueryResult::ProjectViewContent(view),
            },
            Ok(Err(msg)) => Reply::Error(api_error(ErrorCode::NotFound, msg)),
            Err(e) => Reply::Error(internal(e)),
        };
    }

    let Some(file) = config_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<ut_protocol::api::project::ProjectFile>(s).ok())
    else {
        return Reply::Error(not_found("project view"));
    };
    let Some((title, rel_path)) = file.views.iter().find_map(|v| match v {
        ut_protocol::api::project::ProjectViewSpec::HtmlFile {
            id, title, path, ..
        } if id == &vid => Some((title.clone(), path.clone())),
        _ => None,
    }) else {
        return Reply::Error(not_found("html_file project view"));
    };
    if let Err(reason) = crate::config::project::validate_html_view_path(&rel_path) {
        return Reply::Error(api_error(ErrorCode::Forbidden, reason));
    }

    let project_id = project.clone();
    let view_id_owned = vid.clone();
    let task =
        tokio::task::spawn_blocking(move || -> Result<ProjectViewContentView, Box<ApiError>> {
            let root = std::fs::canonicalize(&root_path).map_err(|_| {
                Box::new(api_error(
                    ErrorCode::NotFound,
                    "项目根目录在当前主端主机上不可访问",
                ))
            })?;
            let candidate = root.join(rel_path.trim());
            let canonical = std::fs::canonicalize(&candidate).map_err(|_| {
                Box::new(api_error(
                    ErrorCode::NotFound,
                    format!("视图文件尚未生成或不存在：{rel_path}"),
                ))
            })?;
            if !canonical.starts_with(&root) {
                return Err(Box::new(api_error(
                    ErrorCode::Forbidden,
                    "视图文件超出项目根目录边界（已拦截符号链接逃逸）",
                )));
            }
            let canon_ext = canonical
                .extension()
                .and_then(|s| s.to_str())
                .map(str::to_ascii_lowercase);
            if !matches!(canon_ext.as_deref(), Some("html" | "htm")) {
                return Err(Box::new(api_error(
                    ErrorCode::Forbidden,
                    "视图目标文件必须为 .html 或 .htm",
                )));
            }
            let file = match crate::boot::private_file::read_regular_bounded(
                &canonical,
                MAX_PROJECT_VIEW_HTML_BYTES,
            ) {
                Ok(Some(v)) => v,
                Ok(None) => {
                    return Err(Box::new(api_error(
                        ErrorCode::NotFound,
                        format!("视图文件尚未生成或不存在：{rel_path}"),
                    )));
                }
                Err(crate::boot::private_file::FileError::NotAFile { .. }) => {
                    return Err(Box::new(api_error(
                        ErrorCode::BadRequest,
                        "视图路径不是常规文件（禁止符号链接或管道）",
                    )));
                }
                Err(crate::boot::private_file::FileError::TooLarge { .. }) => {
                    return Err(Box::new(api_error(
                        ErrorCode::BadRequest,
                        "视图 HTML 超过 4 MiB 限制，请改用系统浏览器打开",
                    )));
                }
                Err(e) => {
                    return Err(Box::new(api_error(
                        ErrorCode::Unavailable,
                        format!("读取视图失败：{e}"),
                    )));
                }
            };
            let mtime_ms = file.mtime_ms;
            let html = String::from_utf8(file.bytes).map_err(|_| {
                Box::new(api_error(
                    ErrorCode::BadRequest,
                    "视图文件不是有效的 UTF-8 文本",
                ))
            })?;
            use sha2::{Digest as _, Sha256};
            let sha256 = hex::encode(Sha256::digest(html.as_bytes()));
            Ok(ProjectViewContentView {
                project_id,
                view_id: view_id_owned,
                title,
                resolved_path: canonical.to_string_lossy().into_owned(),
                html,
                sha256,
                mtime_ms,
            })
        });

    match task.await {
        Ok(Ok(view)) => Reply::Ok {
            result: QueryResult::ProjectViewContent(view),
        },
        Ok(Err(e)) => Reply::Error(*e),
        Err(e) => Reply::Error(internal(e)),
    }
}

async fn project_view_health_reply(api: &Api, project: &ProjectId, view_id: &str) -> Reply {
    let pid = project.0.clone();
    let vid = view_id.to_owned();
    let loaded = api
        .store()
        .read(move |c| -> Result<Option<Option<String>>, StoreError> {
            c.prepare_cached(
                "SELECT config_json FROM projects WHERE id = ?1 AND archived_at IS NULL",
            )?
            .query_row([&pid], |r| r.get(0))
            .optional()
            .map_err(StoreError::from)
        })
        .await;
    let config_json = match loaded {
        Ok(Some(v)) => v,
        Ok(None) => return Reply::Error(not_found("project")),
        Err(e) => return Reply::Error(internal(e)),
    };
    let Some(file) = config_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<ut_protocol::api::project::ProjectFile>(s).ok())
    else {
        return Reply::Error(not_found("project view"));
    };
    let Some((base_url, health_path)) = file.views.iter().find_map(|v| match v {
        ut_protocol::api::project::ProjectViewSpec::LoopbackApp {
            id,
            url,
            health_path,
            ..
        } if id == &vid => Some((url.clone(), health_path.clone())),
        _ => None,
    }) else {
        return Reply::Error(not_found("loopback_app project view"));
    };
    let mut probe_url = match crate::config::project::validate_loopback_view_url(&base_url) {
        Ok(u) => u,
        Err(reason) => return Reply::Error(api_error(ErrorCode::Forbidden, reason)),
    };
    if let Some(hp) = health_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Err(reason) = crate::config::project::validate_loopback_health_path(hp) {
            return Reply::Error(api_error(ErrorCode::Forbidden, reason));
        }
        let joined = match probe_url.join(hp) {
            Ok(u) => u,
            Err(e) => {
                return Reply::Error(api_error(
                    ErrorCode::Forbidden,
                    format!("health_path 拼接无效：{e}"),
                ));
            }
        };
        // Re-check host & scheme after join; fail closed if it ever escapes loopback.
        if let Err(reason) = crate::config::project::validate_loopback_view_url(joined.as_str()) {
            return Reply::Error(api_error(ErrorCode::Forbidden, reason));
        }
        probe_url = joined;
    }

    let checked_at = crate::store::now_ms();
    let client = match LOOPBACK_HEALTH_CLIENT.as_ref() {
        Ok(c) => c,
        Err(e) => {
            return Reply::Ok {
                result: QueryResult::ProjectViewHealth(ProjectViewHealthView {
                    project_id: project.clone(),
                    view_id: vid,
                    url: base_url,
                    online: false,
                    status_code: None,
                    detail: Some(format!("健康探测初始化失败：{e}")),
                    checked_at,
                }),
            };
        }
    };

    let (online, status_code, detail) = match client.get(probe_url).send().await {
        Ok(resp) => {
            let code = resp.status().as_u16();
            let ok = resp.status().is_success() || resp.status().is_redirection();
            let msg = if ok {
                format!("本地服务在线（HTTP {code}）")
            } else {
                format!("本地服务返回 HTTP {code}")
            };
            (ok, Some(code), Some(msg))
        }
        Err(e) => {
            let msg = if e.is_connect() {
                "本地服务未启动或仅在目标节点本机可用".to_owned()
            } else if e.is_timeout() {
                "本地服务探测超时（2 秒）".to_owned()
            } else {
                "无法连接本地回环服务".to_owned()
            };
            (false, None, Some(msg))
        }
    };

    Reply::Ok {
        result: QueryResult::ProjectViewHealth(ProjectViewHealthView {
            project_id: project.clone(),
            view_id: vid,
            url: base_url,
            online,
            status_code,
            detail,
            checked_at,
        }),
    }
}

fn kb_overview(api: &Api) -> Result<ut_protocol::api::views::KbOverviewView, QErr> {
    let value = api.kb().map_or_else(
        || Ok(serde_json::json!({"offline": true, "provenance": {"source": "offline", "freshness": "offline", "last_updated_at": null, "capture_queue_pending": 0}, "data": {}})),
        |kb| kb.call(crate::kb::KbScope::Owner, "kb_overview", &Value::Object(Default::default()))
            .map_err(|e| QErr::Api(Box::new(api_error(ErrorCode::Unavailable, e)))),
    )?;
    let provenance = value.get("provenance").cloned().unwrap_or_default();
    let data = value.get("data").cloned().unwrap_or_default();
    let capture_pending = api
        .kb()
        .and_then(|kb| kb.home())
        .map(crate::kb::count_pending_capture)
        .unwrap_or_else(|| {
            provenance
                .get("capture_queue_pending")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        });
    Ok(ut_protocol::api::views::KbOverviewView {
        engine: provenance
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("offline")
            .to_owned(),
        source: provenance
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("offline")
            .to_owned(),
        freshness: provenance
            .get("freshness")
            .and_then(Value::as_str)
            .unwrap_or("offline")
            .to_owned(),
        last_updated_at: provenance
            .get("last_updated_at")
            .and_then(Value::as_str)
            .map(str::to_owned),
        entities: data.get("entities").and_then(Value::as_u64).unwrap_or(0),
        documents: data
            .get("documents")
            .or_else(|| data.get("artifacts"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        chunks: data.get("chunks").and_then(Value::as_u64).unwrap_or(0),
        events: data.get("events").and_then(Value::as_u64).unwrap_or(0),
        claims: data.get("claims").and_then(Value::as_u64).unwrap_or(0),
        capture_pending,
    })
}

fn kb_search(
    api: &Api,
    query: &str,
    domain: Option<&str>,
    limit: u32,
) -> Result<ut_protocol::api::views::KbSearchReply, QErr> {
    let args = serde_json::json!({"query": query, "domain": domain, "limit": limit});
    let value = api.kb().map_or_else(
        || Ok(serde_json::json!({"offline": true, "provenance": {"source": "offline", "freshness": "offline", "last_updated_at": null}, "data": {"hits": []}})),
        |kb| kb.call(crate::kb::KbScope::Owner, "kb_search", &args)
            .map_err(|e| QErr::Api(Box::new(api_error(ErrorCode::Unavailable, e)))),
    )?;
    let provenance = value.get("provenance").cloned().unwrap_or_default();
    let data = value.get("data").cloned().unwrap_or_default();
    let hits = data
        .get("hits")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|hit| ut_protocol::api::views::KbHitView {
            artifact_id: hit
                .get("artifact_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
            title: hit
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
            kind: hit
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
            domain: hit
                .get("domain")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
            heading: hit
                .get("heading")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
            snippet: hit
                .get("snippet")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
            updated_at: hit
                .get("updated_at")
                .and_then(Value::as_str)
                .or_else(|| provenance.get("last_updated_at").and_then(Value::as_str))
                .unwrap_or_default()
                .into(),
        })
        .collect();
    Ok(ut_protocol::api::views::KbSearchReply {
        hits,
        source: provenance
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("offline")
            .into(),
        freshness: provenance
            .get("freshness")
            .and_then(Value::as_str)
            .unwrap_or("offline")
            .into(),
        last_updated_at: provenance
            .get("last_updated_at")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

fn bootstrap(
    c: &Connection,
    api: &Api,
    roles: &RoleTable,
    live: &dyn Fn(&DeviceId) -> NodeLive,
) -> Result<Bootstrap, QErr> {
    // Same snapshot as everything below, so subscribing `after = seq` misses nothing and repeats nothing.
    let seq: i64 = c.query_row("SELECT COALESCE(MAX(seq), 0) FROM change_log", [], |r| {
        r.get(0)
    })?;
    let (threads, _) = views::threads(c, None, Some(false), None, MAX_LIMIT)?;
    let tz = api.timezone();
    let waiting = views::waiting_in_tz(c, &tz)?;
    let (approvals, _) = views::approvals(c, Some(ApprovalStatus::Pending), None, None, MAX_LIMIT)?;
    let (outbox, _) = views::outbox_page(c, None, None, true, None, MAX_LIMIT)?;
    let (tasks, _) = views::tasks(c, roles, None, true, None, MAX_LIMIT)?;
    let (reviews, _) = views::reviews(c, None, true, None, MAX_LIMIT)?;
    let nodes: Vec<NodeView> = views::nodes(c, live)?;
    Ok(Bootstrap {
        hub: api.info().clone(),
        seq,
        threads,
        active_runs: views::active_runs(c)?,
        projects: views::projects(c)?,
        status: api.status(waiting.len() as u32),
        waiting,
        approvals,
        outbox,
        tasks,
        reviews,
        seat: views::seat(c, roles, live)?,
        devices: views::devices(c)?,
        nodes,
        roles: views::roles_view(c, roles)?,
        queued_inputs: views::queued_inputs(c, None)?,
    })
}

#[cfg(test)]
mod kb_overview_tests {
    use std::sync::Arc;

    use tempfile::TempDir;
    use ut_kb::store::Store as KbStore;
    use ut_protocol::api::types::ProjectId;
    use ut_protocol::api::views::ProjectEventCategory;
    use ut_protocol::api::{Query, QueryResult, Reply};

    use super::*;
    use crate::api::{ApiOptions, HubKeys};
    use crate::config::roles::{RoleTable, RolesHandle};
    use crate::kb::{CaptureQueue, drain_capture_into_kb, router_from_home};
    use crate::lane::Lanes;
    use crate::store::{Store, StoreOptions};

    #[tokio::test]
    async fn kb_overview_tracks_undrained_capture_pending_live() {
        let home = TempDir::new().unwrap();
        let kb_db = home.path().join("ut-kb.sqlite");
        KbStore::create(&kb_db).unwrap();
        let queue = CaptureQueue::from_home(home.path()).unwrap();
        queue
            .append_payload(
                "ov-cap-1",
                "owner@desktop",
                "project_event",
                "hub",
                1_765_000_000_000,
                "v1",
                "rust-v030",
                r#"{"title":"概览计数测试","text":"未消费前计数应当非零"}"#,
            )
            .unwrap();

        let store = Store::open(home.path().join("ut.db"), StoreOptions::default()).unwrap();
        let api = Api::builder(
            store.clone(),
            Lanes::new(store),
            RolesHandle::fixed(RoleTable::defaults()),
            HubKeys::generate().unwrap(),
            ApiOptions::new(home.path().join("blobs")),
        )
        .with_kb(Arc::new(router_from_home(home.path())))
        .build();

        let Reply::Ok {
            result: QueryResult::KbOverview(before),
        } = query(&api, Query::KbOverview).await
        else {
            panic!("expected KbOverview before drain");
        };
        assert_eq!(before.engine, "ut_kb");
        assert_eq!(before.capture_pending, 1);

        let drained = drain_capture_into_kb(home.path(), &kb_db).unwrap();
        assert_eq!(drained.drained, 1);

        let Reply::Ok {
            result: QueryResult::KbOverview(after),
        } = query(&api, Query::KbOverview).await
        else {
            panic!("expected KbOverview after drain");
        };
        assert_eq!(after.capture_pending, 0);
        assert!(after.documents >= 1);
    }

    /// A project's timeline federates its KB history, work scope only: a `private_self` row and a
    /// personal-domain row filed under the same entity never show; an event the hub already has
    /// (same time and title, or a KB copy of a hub event) shows once.
    #[tokio::test]
    async fn project_events_federate_work_kb_history_but_never_private_self() {
        let home = TempDir::new().unwrap();
        let kb_db = home.path().join("ut-kb.sqlite");
        KbStore::create(&kb_db).unwrap();
        {
            let c = rusqlite::Connection::open(&kb_db).unwrap();
            c.execute_batch(
                "INSERT INTO entities(id, kind, domain, name, aliases_json)
                   VALUES ('project:harbor-roster', 'project', 'work:project:harbor-roster', 'Harbor Roster', '[\"harbor\"]');
                 INSERT INTO events(event_key, kind, domain, entity_id, ts, summary, sensitivity) VALUES
                   ('legacy:1', 'decision', 'work:project:harbor-roster', 'project:harbor-roster',
                    '2025-11-02T09:00:00Z', '决定排班表按周发布。', 'standard'),
                   ('legacy:2', 'progress', 'work:harbor-roster', NULL,
                    '1762300000000', '导出模块完成联调', 'standard'),
                   ('legacy:3', 'note', 'work:project:harbor-roster', 'project:harbor-roster',
                    '2025-11-03T09:00:00Z', 'PRIVATE-CANARY 本人作息记录', 'private_self'),
                   ('legacy:4', 'note', 'personal:diary', 'project:harbor-roster',
                    '2025-11-04T09:00:00Z', 'PERSONAL-CANARY 周末安排', 'standard'),
                   ('legacy:5', 'decision', 'work:project:other-team', NULL,
                    '2025-11-05T09:00:00Z', 'OTHER-CANARY 别的项目', 'standard'),
                   ('hub:project_events:pe_hub', 'decision', 'work:project:harbor-roster', NULL,
                    '2025-11-06T09:00:00Z', '确定周五发布窗口', 'standard'),
                   ('legacy:6', 'decision', 'work:project:harbor-roster', NULL,
                    '1762419600000', '确定周五发布窗口', 'standard');",
            )
            .unwrap();
        }
        let store = Store::open(home.path().join("ut.db"), StoreOptions::default()).unwrap();
        store
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO projects(id, slug, name, root_path, default_role, created_at, updated_at)
                       VALUES ('pj_hr', 'harbor-roster', 'Harbor Roster', '/work/harbor-roster', 'main', 1, 1);
                     INSERT INTO project_events(id, project_id, category, title, summary, source, occurred_at, created_at)
                       VALUES ('pe_hub', 'pj_hr', 'decision', '确定周五发布窗口', '确定周五发布窗口', 'owner', 1762419600000, 1);",
                )?;
                Ok::<_, crate::store::StoreError>(())
            })
            .await
            .unwrap();
        let api = Api::builder(
            store.clone(),
            Lanes::new(store),
            RolesHandle::fixed(RoleTable::defaults()),
            HubKeys::generate().unwrap(),
            ApiOptions::new(home.path().join("blobs")),
        )
        .with_kb(Arc::new(router_from_home(home.path())))
        .build();

        let Reply::Ok {
            result: QueryResult::ProjectEvents(r),
        } = query(
            &api,
            Query::ProjectEvents {
                project: Some(ProjectId("pj_hr".into())),
                limit: Some(20),
            },
        )
        .await
        else {
            panic!("project events failed");
        };
        let wire = serde_json::to_string(&r).unwrap();
        for canary in ["PRIVATE-CANARY", "PERSONAL-CANARY", "OTHER-CANARY"] {
            assert!(!wire.contains(canary), "{canary} leaked: {wire}");
        }
        let got: Vec<(&str, &str)> = r
            .events
            .iter()
            .map(|e| (e.id.as_str(), e.source.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("pe_hub", "owner"),
                ("kb:legacy:2", "kb"),
                ("kb:legacy:1", "kb"),
            ],
            "newest first, the hub's own event once"
        );
        assert_eq!(r.events[1].category, ProjectEventCategory::Progress);
        assert_eq!(r.events[2].category, ProjectEventCategory::Decision);
        assert_eq!(r.events[2].title, "决定排班表按周发布");

        // `limit` counts the merged list.
        let Reply::Ok {
            result: QueryResult::ProjectEvents(one),
        } = query(
            &api,
            Query::ProjectEvents {
                project: Some(ProjectId("pj_hr".into())),
                limit: Some(1),
            },
        )
        .await
        else {
            panic!();
        };
        assert_eq!(one.events.len(), 1);

        // Unassigned events never pull KB history.
        let Reply::Ok {
            result: QueryResult::ProjectEvents(misc),
        } = query(
            &api,
            Query::ProjectEvents {
                project: None,
                limit: Some(20),
            },
        )
        .await
        else {
            panic!();
        };
        assert!(misc.events.iter().all(|e| !e.id.starts_with("kb:")));
    }
}
