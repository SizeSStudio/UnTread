//! Read-only queries. Each runs in one read transaction (consistent snapshot); `Bootstrap` reads its
//! `seq` in the same snapshot so the client can subscribe from exactly there.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use ut_protocol::api::types::DeviceId;
use ut_protocol::api::views::NodeView;
use ut_protocol::api::views::{
    ApprovalStatus, ApprovalsPage, ExternalSourceStatusView, HubDiagnosticsView, OutboxPage,
    ProjectEventsReply, ProjectsPage, ReviewsPage, SourcesStatusReply, TasksPage, ThreadsPage,
    TodayBriefingReply,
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
                    Ok(c.prepare_cached("SELECT root_path FROM projects WHERE id = ?1")?
                        .query_row([&p.0], |r| r.get(0))
                        .optional()?)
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
        Ok(result) => Reply::Ok { result },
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
    let cfg_res = tokio::task::spawn_blocking(move || crate::sources::SourcesConfig::load(&home_for_cfg))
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
        .opts()
        .active_tz
        .clone()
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
        // The live workdir diff needs the node (`NodeCmd::GitDiff`); until that is wired, answer with
        // the tool-edit diffs the hub recorded, so the `活页 · Diff` is never a hard error.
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
                && let Some(kb_db) = api.kb().and_then(|k| k.native_path())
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
        Query::TodayBriefing => QueryResult::TodayBriefing(TodayBriefingReply {
            briefing: views::today_briefing(c)?,
        }),
        Query::KbOverview => QueryResult::KbOverview(kb_overview(api)?),
        Query::KbSearch {
            query,
            domain,
            limit: l,
        } => QueryResult::KbSearch(kb_search(api, &query, domain.as_deref(), limit(l))?),
        Query::ProjectList { archived } => QueryResult::ProjectList(ProjectsPage {
            projects: views::projects_by_archived(c, archived)?,
        }),
        // Handled before the read transaction.
        Query::BlobRead { .. }
        | Query::SkillsList { .. }
        | Query::SourcesStatus
        | Query::HubDiagnostics => {
            return Err(QErr::Api(Box::new(api_error(
                ErrorCode::BadRequest,
                "unexpected",
            ))));
        }
    })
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
    let waiting = views::waiting(c)?;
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
