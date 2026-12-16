//! `config/jobs.yaml` (TS format, copied unchanged at the cutover) → `job:<name>` timers, and the handlers
//! for timer kinds that are not posted to a lane.
//!
//! A job fires as a `timer` input on its `lane` (default the main lane) at its local time (`UT_TZ`); the
//! agent on that lane does the work (`do` names it, `text` is what it reads). Missed fires are caught up
//! once and flagged (12 §6 acceptance 6, `timers`). Jobs removed from the file or `enabled: false` are
//! cancelled. `check` / `quota` / `retry_hours` and the dream limits are TS-only and ignored ※.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tokio::sync::Notify;
use ut_protocol::api::types::{LaneId, Origin, OriginKind};

use crate::lane::{InputKind, InputPayload, LaneEvent, Lanes, MAIN_LANE, post_in_tx};
use crate::node::NodeHub;
use crate::push::{PushCategory, PushDecision};
use crate::soul::rhythm::{self, CompanionJobKind, RhythmDeps};
use crate::store::{StoreError, WriteTx};
use crate::timers::{
    Cadence, Fired, Handlers, TimerAlert, TimerClock, TimerHandler, TimerKind, TimerSpec,
    cancel_in_tx, upsert_in_tx,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Every {
    Day,
    Week,
    Month,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Job {
    pub every: Every,
    pub at: String,
    #[serde(default)]
    pub weekday: Option<u8>,
    #[serde(default)]
    pub day: Option<u8>,
    #[serde(rename = "do")]
    pub what: String,
    #[serde(default)]
    pub lane: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

impl Job {
    /// Five-field cron in the clock's zone.
    pub fn cron(&self) -> Result<String, String> {
        let (h, m) = self
            .at
            .split_once(':')
            .and_then(|(h, m)| Some((h.parse::<u8>().ok()?, m.parse::<u8>().ok()?)))
            .filter(|(h, m)| *h < 24 && *m < 60)
            .ok_or_else(|| format!("at must be HH:MM, got {:?}", self.at))?;
        Ok(match self.every {
            Every::Day => format!("{m} {h} * * *"),
            Every::Week => {
                let w = self.weekday.unwrap_or(0);
                if w > 6 {
                    return Err("weekday must be 0–6".into());
                }
                format!("{m} {h} * * {w}")
            }
            Every::Month => {
                let d = self.day.unwrap_or(1);
                if !(1..=31).contains(&d) {
                    return Err("day must be 1–31".into());
                }
                format!("{m} {h} {d} * *")
            }
        })
    }

    /// Human-readable Chinese schedule summary for Settings UI.
    pub fn schedule_label(&self) -> String {
        match self.every {
            Every::Day => format!("每天 {}", self.at),
            Every::Week => {
                let day = match self.weekday.unwrap_or(0) {
                    0 => "周日",
                    1 => "周一",
                    2 => "周二",
                    3 => "周三",
                    4 => "周四",
                    5 => "周五",
                    6 => "周六",
                    _ => "每周",
                };
                format!("每{day} {}", self.at)
            }
            Every::Month => format!("每月 {} 日 {}", self.day.unwrap_or(1), self.at),
        }
    }

    /// Resolved target lane for this job.
    pub fn target_lane(&self) -> String {
        job_route(&self.what, self.lane.as_deref()).lane
    }
}

/// Builds the exact `LaneEvent` used when firing a `jobs.yaml` entry on demand (`Command::JobRunNow`).
pub fn build_job_event(name: &str, job: &Job, source_msg_id: String) -> LaneEvent {
    let route = job_route(&job.what, job.lane.as_deref());
    let text = route.text(
        job.text
            .clone()
            .unwrap_or_else(|| format!("定时任务：{}", job.what)),
    );
    LaneEvent {
        lane: LaneId(route.lane.clone()),
        kind: InputKind::Timer,
        source: "timer".into(),
        source_msg_id,
        origin: Origin {
            kind: OriginKind::Job,
            label: format!("定时·{name}"),
        },
        device: None,
        payload: InputPayload {
            text,
            data: json!({
                "id": format!("job:{name}"),
                "do": job.what,
                "route": route.kind,
                "context": route.context,
                "manual": true,
            }),
            ..InputPayload::default()
        },
        not_before: None,
    }
}

/// Parses `jobs.yaml`. Missing or empty file = no jobs. Bad entries are reported and skipped, never fatal.
pub fn read_jobs(path: &Path) -> (BTreeMap<String, Job>, Vec<String>) {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return (BTreeMap::new(), Vec::new()),
    };
    let raw: Option<BTreeMap<String, serde_yaml_ng::Value>> = match serde_yaml_ng::from_str(&text) {
        Ok(v) => v,
        Err(e) => return (BTreeMap::new(), vec![format!("jobs.yaml: {e}")]),
    };
    let mut jobs = BTreeMap::new();
    let mut problems = Vec::new();
    for (name, v) in raw.unwrap_or_default() {
        if !name.starts_with(|c: char| c.is_ascii_lowercase())
            || !name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            problems.push(format!("jobs.yaml: bad job name {name:?}"));
            continue;
        }
        match serde_yaml_ng::from_value::<Job>(v) {
            Ok(j) => match j.cron() {
                Ok(_) => {
                    jobs.insert(name, j);
                }
                Err(e) => problems.push(format!("jobs.yaml {name}: {e}")),
            },
            Err(e) => problems.push(format!("jobs.yaml {name}: {e}")),
        }
    }
    (jobs, problems)
}

/// Upserts enabled jobs, cancels `job:*` timers no longer in the file. Returns how many are active.
pub fn sync_jobs_in_tx(
    tx: &WriteTx<'_>,
    jobs: &BTreeMap<String, Job>,
    clock: &TimerClock,
) -> Result<usize, StoreError> {
    let mut keep = HashSet::new();
    for (name, j) in jobs {
        if j.enabled == Some(false) {
            continue;
        }
        let Ok(cron) = j.cron() else { continue };
        let id = format!("job:{name}");
        let route = job_route(&j.what, j.lane.as_deref());
        let spec = TimerSpec {
            id: id.clone(),
            kind: TimerKind::Schedule,
            lane: Some(LaneId(route.lane.clone())),
            project_id: None,
            cadence: Cadence::Cron(cron),
            first_due: None,
            payload: json!({
                "text": route.text(j.text.clone().unwrap_or_else(|| format!("定时任务：{}", j.what))),
                "label": format!("定时·{name}"),
                "do": j.what,
                "route": route.kind,
                "context": route.context,
            }),
            created_by: "jobs.yaml".into(),
        };
        upsert_in_tx(tx, &spec, clock)
            .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
        keep.insert(id);
    }
    let existing: Vec<String> = tx
        .prepare("SELECT id FROM timers WHERE id LIKE 'job:%' AND status = 'active'")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in existing.into_iter().filter(|id| !keep.contains(id)) {
        cancel_in_tx(tx, &id).map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
    }
    Ok(keep.len())
}

struct JobRoute {
    lane: String,
    kind: &'static str,
    context: serde_json::Value,
}

impl JobRoute {
    fn text(&self, text: String) -> String {
        if self.kind == "main" {
            return text;
        }
        format!("{}\n结构化任务上下文：{}", text, self.context)
    }
}

fn job_route(what: &str, explicit_lane: Option<&str>) -> JobRoute {
    let normalized = what.trim().to_ascii_lowercase();
    if normalized == "triage" || normalized == "triage_digest" {
        return JobRoute {
            lane: "task:triage".into(),
            kind: "triage",
            context: json!({"digest": true, "user_visible": true}),
        };
    }
    if normalized == "patrol" || normalized.starts_with("patrol_") {
        return JobRoute {
            lane: explicit_lane.unwrap_or(MAIN_LANE).into(),
            kind: "patrol",
            context: json!({"project_patrol": true, "read_only": true}),
        };
    }
    if normalized == "dream" || normalized == "nightly_dream" {
        return JobRoute {
            lane: explicit_lane.unwrap_or(MAIN_LANE).into(),
            kind: "dream",
            context: json!({"dream": true, "limits": {"max_delete_ratio": 0.2, "max_net_add": 6}}),
        };
    }
    if matches!(
        normalized.as_str(),
        "morning_briefing" | "evening_wrap" | "weekly_review"
    ) {
        return JobRoute {
            lane: explicit_lane.unwrap_or(MAIN_LANE).into(),
            kind: "structured_review",
            context: json!({"job": normalized, "include": ["tasks", "events", "open_matters"]}),
        };
    }
    JobRoute {
        lane: explicit_lane.unwrap_or(MAIN_LANE).into(),
        kind: "main",
        context: json!({"job": what}),
    }
}

/// Lane-less schedule / followup timers: delivered to the main lane, like a job without `lane`.
struct ToMainLane;

impl TimerHandler for ToMainLane {
    fn fire(&self, tx: &WriteTx<'_>, t: &Fired) -> Result<(), StoreError> {
        crate::lane::ensure_main_lane(tx)
            .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
        let text = t
            .payload
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        let ev = LaneEvent {
            lane: t
                .lane
                .clone()
                .unwrap_or_else(|| LaneId(MAIN_LANE.to_owned())),
            kind: InputKind::Timer,
            source: "timer".into(),
            source_msg_id: format!("{}:{}", t.id, t.due_at),
            origin: Origin {
                kind: OriginKind::Job,
                label: t
                    .payload
                    .get("label")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&t.id)
                    .to_owned(),
            },
            device: None,
            payload: InputPayload {
                text,
                data: serde_json::to_value(t)?,
                ..InputPayload::default()
            },
            not_before: None,
        };
        post_in_tx(tx, &ev).map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
        Ok(())
    }
}

/// Runs `wake` on the runtime shortly after the firing transaction commits (handlers run on the store's
/// writer thread, inside the transaction: waking now could look before the commit).
struct Wake {
    rt: tokio::runtime::Handle,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl TimerHandler for Wake {
    fn fire(&self, _tx: &WriteTx<'_>, t: &Fired) -> Result<(), StoreError> {
        tracing::debug!(timer = %t.id, kind = ?t.kind, "timer woke its service");
        let wake = self.wake.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            wake();
        });
        Ok(())
    }
}

/// Schedule handler: routes known companion rhythm jobs (`dream`, `lens_*`, `morning_briefing`,
/// `evening_wrap`, `weekly_review`, `monthly_review`) through [`crate::soul::rhythm`] and falls
/// back to [`ToMainLane`] for all other custom jobs.
struct CompanionScheduleHandler {
    rt: tokio::runtime::Handle,
    rhythm: RhythmDeps,
}

impl TimerHandler for CompanionScheduleHandler {
    fn fire(&self, tx: &WriteTx<'_>, t: &Fired) -> Result<(), StoreError> {
        let what = t
            .payload
            .get("do")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let Some(kind) = CompanionJobKind::parse(what) else {
            return ToMainLane.fire(tx, t);
        };
        if kind == CompanionJobKind::Dream {
            let deps = self.rhythm.clone();
            self.rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                match rhythm::run_dream_job(&deps, false).await {
                    Ok(out) => tracing::info!(?out, "scheduled nightly dream finished"),
                    Err(e) => tracing::warn!(error = %e, "scheduled nightly dream failed"),
                }
            });
            return Ok(());
        }
        let tz = self.rhythm.timezone();
        let source_msg_id = format!("{}:{}", t.id, t.due_at);
        let outcome = rhythm::run_sync_companion_job_in_tx(tx, kind, &tz, source_msg_id, false)?;
        tracing::info!(timer = %t.id, ?kind, ?outcome, "companion schedule job handled");
        Ok(())
    }
}

/// Follow-up handler: evaluates [`PushCategory::OwnerFollowup`] vs [`PushCategory::AgentFollowup`]
/// through the unified push gate before posting to the target lane (`DESIGN §触1.1`, `§寸6`).
struct GatedFollowupHandler {
    rhythm: RhythmDeps,
}

impl TimerHandler for GatedFollowupHandler {
    fn fire(&self, tx: &WriteTx<'_>, t: &Fired) -> Result<(), StoreError> {
        let owner_scheduled = t
            .payload
            .get("owner_scheduled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let category = if owner_scheduled {
            PushCategory::OwnerFollowup
        } else {
            PushCategory::AgentFollowup
        };
        let text = t
            .payload
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("跟进提醒");
        let tz = self.rhythm.timezone();
        let fcm = crate::soul::has_active_fcm_token(tx);
        let target_lane = t.lane.as_ref().map(|l| l.0.as_str()).unwrap_or(MAIN_LANE);
        let (_pq, decision) = crate::soul::evaluate_and_record_push_in_tx(
            tx,
            category,
            Some(&format!("timer:{}", t.id)),
            "跟进提醒",
            text,
            Some(target_lane),
            None,
            None,
            fcm,
            &tz,
        )?;
        match decision {
            PushDecision::Deliver { .. } | PushDecision::AppCountOnly => ToMainLane.fire(tx, t),
            other => {
                tracing::info!(timer = %t.id, ?category, ?other, "followup gated by push policy");
                Ok(())
            }
        }
    }
}

/// Handlers for every non-lane kind: outbox deadlines kick the sender (it expires and resends), probe /
/// retry / release re-run the node tick and the dispatcher, schedule / followup go to the main lane.
pub fn handlers(sender_kick: Option<Arc<Notify>>, nodes: NodeHub, lanes: Lanes) -> Handlers {
    handlers_with_rhythm(sender_kick, nodes, lanes, None)
}

/// Same as [`handlers`], wiring real companion rhythm handlers (`dream`, `lens_*`,
/// `morning_briefing`, `*_review`) and push-gated follow-ups when `rhythm` is provided.
pub fn handlers_with_rhythm(
    sender_kick: Option<Arc<Notify>>,
    nodes: NodeHub,
    lanes: Lanes,
    rhythm: Option<RhythmDeps>,
) -> Handlers {
    let rt = tokio::runtime::Handle::current();
    let mut h: Handlers = Handlers::new();
    // Shadow mode has no sender: outbox deadlines are acknowledged (nothing is sent in shadow), not
    // reported as undeliverable five times and then as a failure on the main lane.
    let outbox_wake: Arc<dyn Fn() + Send + Sync> = match sender_kick {
        Some(kick) => Arc::new(move || kick.notify_one()),
        None => Arc::new(|| tracing::debug!("outbox timer in shadow mode: nothing to send")),
    };
    h.insert(
        TimerKind::Outbox,
        Arc::new(Wake {
            rt: rt.clone(),
            wake: outbox_wake,
        }),
    );
    let rt2 = rt.clone();
    let node_wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        lanes.wake();
        let nodes = nodes.clone();
        rt2.spawn(async move {
            if let Err(e) = nodes.tick_once().await {
                tracing::warn!(error = %e, "node tick after a timer failed");
            }
        });
    });
    for kind in [TimerKind::Probe, TimerKind::Retry, TimerKind::Release] {
        h.insert(
            kind,
            Arc::new(Wake {
                rt: rt.clone(),
                wake: node_wake.clone(),
            }),
        );
    }
    if let Some(deps) = rhythm {
        h.insert(
            TimerKind::Schedule,
            Arc::new(CompanionScheduleHandler {
                rt: rt.clone(),
                rhythm: deps.clone(),
            }),
        );
        h.insert(
            TimerKind::Followup,
            Arc::new(GatedFollowupHandler { rhythm: deps }),
        );
    } else {
        h.insert(TimerKind::Schedule, Arc::new(ToMainLane));
        h.insert(TimerKind::Followup, Arc::new(ToMainLane));
    }
    // A patrol timer without a lane would otherwise be undeliverable; the owner sees it on the main lane.
    h.insert(TimerKind::Patrol, Arc::new(ToMainLane));
    h
}

/// Timer alerts reach the owner as a system note on the main lane (and the error log).
pub fn alert_sink(lanes: Lanes) -> impl Fn(TimerAlert) + Send + Sync + 'static {
    move |a: TimerAlert| {
        let lanes = lanes.clone();
        tokio::spawn(async move {
            let text = if a.gave_up {
                format!("定时 {} 连续失败 {} 次，已停止重试。", a.id, a.failures)
            } else {
                format!("定时 {} 连续失败 {} 次。", a.id, a.failures)
            };
            let ev = LaneEvent {
                lane: LaneId(MAIN_LANE.to_owned()),
                kind: InputKind::System,
                source: "timer_alert".into(),
                source_msg_id: format!("{}:{}:{}", a.id, a.failures, crate::store::now_ms()),
                origin: Origin {
                    kind: OriginKind::System,
                    label: "定时告警".into(),
                },
                device: None,
                payload: InputPayload {
                    text,
                    ..InputPayload::default()
                },
                not_before: None,
            };
            if let Err(e) = lanes.post(ev).await {
                tracing::warn!(error = %e, "timer alert not posted");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_production_job_domains_without_upgrading_unknown_jobs() {
        assert_eq!(job_route("triage", None).lane, "task:triage");
        assert_eq!(job_route("patrol", Some("patrol:project")).kind, "patrol");
        assert_eq!(
            job_route("morning_briefing", None).context["job"],
            "morning_briefing"
        );
        assert_eq!(job_route("custom", None).lane, MAIN_LANE);
    }

    #[test]
    fn ts_jobs_become_cron() {
        let dir = tempfile::TempDir::new().unwrap();
        let p = dir.path().join("jobs.yaml");
        std::fs::write(
            &p,
            "lens_day: { every: day, at: \"07:50\", do: lens_day }\n\
             lens_week: { every: week, weekday: 0, at: \"19:30\", do: lens_week }\n\
             lens_month: { every: month, day: 1, at: \"06:00\", do: lens_month, quota: true }\n\
             off: { every: day, at: \"01:00\", do: x, enabled: false }\n\
             bad: { every: day, at: \"25:00\", do: x }\n\
             Bad_Name: { every: day, at: \"01:00\", do: x }\n",
        )
        .unwrap();
        let (jobs, problems) = read_jobs(&p);
        assert_eq!(jobs["lens_day"].cron().unwrap(), "50 7 * * *");
        assert_eq!(jobs["lens_week"].cron().unwrap(), "30 19 * * 0");
        assert_eq!(jobs["lens_month"].cron().unwrap(), "0 6 1 * *");
        assert!(jobs.contains_key("off"));
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(read_jobs(&dir.path().join("none.yaml")).0.is_empty());
    }

    #[tokio::test]
    async fn sync_upserts_enabled_jobs_and_cancels_dropped_ones() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = crate::store::Store::open(
            dir.path().join("ut.db"),
            crate::store::StoreOptions::default(),
        )
        .unwrap();
        let p = dir.path().join("jobs.yaml");
        std::fs::write(
            &p,
            "a: { every: day, at: \"07:00\", do: a }\nb: { every: day, at: \"08:00\", do: b }\n",
        )
        .unwrap();
        let clock = TimerClock::default();
        let active = |store: &crate::store::Store| {
            let store = store.clone();
            async move {
                store
                    .read(|c| {
                        let mut st = c.prepare(
                            "SELECT id, lane, cron FROM timers WHERE status = 'active' ORDER BY id",
                        )?;
                        Ok::<_, StoreError>(
                            st.query_map([], |r| {
                                Ok((
                                    r.get::<_, String>(0)?,
                                    r.get::<_, String>(1)?,
                                    r.get::<_, String>(2)?,
                                ))
                            })?
                            .collect::<rusqlite::Result<Vec<_>>>()?,
                        )
                    })
                    .await
                    .unwrap()
            }
        };
        let (jobs, _) = read_jobs(&p);
        let c = clock.clone();
        let n = store
            .write(move |tx| sync_jobs_in_tx(tx, &jobs, &c))
            .await
            .unwrap();
        assert_eq!(n, 2);
        let rows = active(&store).await;
        assert_eq!(
            rows[0],
            ("job:a".into(), MAIN_LANE.into(), "0 7 * * *".into())
        );
        std::fs::write(&p, "b: { every: day, at: \"09:30\", do: b }\n").unwrap();
        let (jobs, _) = read_jobs(&p);
        store
            .write(move |tx| sync_jobs_in_tx(tx, &jobs, &clock))
            .await
            .unwrap();
        let rows = active(&store).await;
        assert_eq!(
            rows,
            vec![("job:b".into(), MAIN_LANE.into(), "30 9 * * *".into())]
        );
    }
}
