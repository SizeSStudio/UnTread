//! Read-only queries. Each runs in one read transaction (consistent snapshot); `Bootstrap` reads its
//! `seq` in the same snapshot so the client can subscribe from exactly there.

use rusqlite::Connection;
use serde_json::Value;
use ut_protocol::api::types::DeviceId;
use ut_protocol::api::views::NodeView;
use ut_protocol::api::views::{
    ApprovalStatus, ApprovalsPage, OutboxPage, ProjectEventsReply, ReviewsPage, TasksPage,
    ThreadsPage, TodayBriefingReply,
};
use ut_protocol::api::{ApiError, Bootstrap, ErrorCode, ItemsPage, Query, QueryResult, Reply};

use super::views::{self, NodeLive};
use super::{Api, api_error, blobs, internal};
use crate::config::roles::RoleTable;
use crate::store::StoreError;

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
            QueryResult::ProjectEvents(ProjectEventsReply {
                events: views::project_events(c, project.as_ref().map(|p| p.0.as_str()), limit(l))?,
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
        // Handled before the read transaction.
        Query::BlobRead { .. } => {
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
}
