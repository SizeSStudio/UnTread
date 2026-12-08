//! The dispatcher: queued inputs → runs (12 §7.3 `DispatcherInbox`, `docs/formal/DispatcherInbox.tla`).
//!
//! Invariants (tested in `proptests.rs`):
//! - **One run per lane.** A lane with a `starting`/`running` run gets no new run; `runs_one_active`
//!   backs it in the database.
//! - **No lost wake-up.** The loop wakes on every commit that touched `input`/`run`/`seat`/`node`/`device`
//!   in `change_log` (a `watch` channel always holds the newest seq, so a commit during a tick is seen on
//!   the next turn), on [`Lanes::wake`](super::Lanes::wake), and at the earliest `not_before`. A tick is
//!   idempotent; extra wake-ups cost one read.
//! - **Barriers hold.** An exclusive input waits until every earlier input on its lane is finished, runs
//!   alone, and nothing posted after it starts or interjects before it is done.
//! - **Origin doesn't mix.** A batch only takes inputs with the first input's origin kind, so the run's
//!   origin (and `self/` scope) is the origin of everything in it (12 §3.2).
//! - **Pre-start failures settle.** The claim (run row + inputs → `processing`) commits in one
//!   transaction; a launcher that cannot go on ends the run through [`end_run`](super::end_run), and a
//!   restart recovers runs no node still holds ([`recover_runs`]).
//!
//! The dispatcher decides and records; a [`RunLauncher`] (the node link, PR ④) carries runs to nodes.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::{OptionalExtension, params};
use ut_protocol::api::policy::is_seat_lane;
use ut_protocol::api::roles::AgentChoice;
use ut_protocol::api::types::{
    AgentSpec, Attempt, DeviceId, Epoch, InputId, LaneId, Origin, OriginKind, ProjectId, RoleName,
    RunId, TsMs,
};
use ut_protocol::api::views::{RunStatus, ThreadKind};
use ut_protocol::node::Fence;

use super::runs::{RunEnd, current_attempt, end_run};
use super::{InputKind, InputPayload, LaneError, Lanes, MAX_BATCH, wire_parse, wire_str};
use crate::config::roles::{RoleTable, RolesHandle};
use crate::store::{WriteTx, ids, now_ms};

/// What the launcher needs to know about a lane to decide whether it can take a run.
#[derive(Debug, Clone, PartialEq)]
pub struct LaneInfo {
    pub id: LaneId,
    pub kind: ThreadKind,
    pub role: RoleName,
    pub project_id: Option<ProjectId>,
    /// `policy::is_seat_lane`: runs on the seat holder with the seat epoch.
    pub seat_lane: bool,
}

/// One input handed to a run.
#[derive(Debug, Clone, PartialEq)]
pub struct StartInput {
    pub id: InputId,
    pub kind: InputKind,
    pub origin: Origin,
    pub device: Option<DeviceId>,
    pub payload: InputPayload,
    pub ts: TsMs,
}

/// A claimed run, ready for a node.
#[derive(Debug, Clone, PartialEq)]
pub struct RunStart {
    pub run: RunId,
    pub lane: LaneInfo,
    /// The lane's current session generation. Opening a new session for this run bumps it
    /// ([`open_session`](super::open_session)); reusing the live one keeps it.
    pub attempt: Attempt,
    /// Seat epoch at claim time (seat lanes only).
    pub epoch: Option<Epoch>,
    /// Seat holder for seat lanes; the launcher picks for others.
    pub node: Option<DeviceId>,
    /// Lane override, else the role's binding. For `other_than_producer` this is the first candidate;
    /// the launcher may replace it when it opens the session.
    pub agent: AgentSpec,
    pub roles_snapshot_id: Option<String>,
    pub origin: Origin,
    pub inputs: Vec<StartInput>,
}

impl RunStart {
    pub fn fence(&self) -> Fence {
        Fence {
            lane: self.lane.id.clone(),
            run: self.run.clone(),
            attempt: self.attempt,
            epoch: self.epoch,
        }
    }
}

/// Owner input offered to a running turn. The node answers per input with `InterjectResult`
/// ([`interject_result`](super::interject_result)); until then the input counts as not yet applied.
#[derive(Debug, Clone, PartialEq)]
pub struct InterjectRequest {
    pub fence: Fence,
    pub inputs: Vec<StartInput>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Start(Box<RunStart>),
    Interject(InterjectRequest),
}

/// Carries runs to nodes. Calls are made after the claim committed and must not block.
pub trait RunLauncher: Send + Sync + 'static {
    /// Whether a run on this lane could be started now (a node for it is connected, under its
    /// `max_parallel` …). Seat gating is already done by the dispatcher in the claim transaction.
    fn can_start(&self, _lane: &LaneInfo) -> bool {
        true
    }

    /// Takes over a claimed run. Must eventually end it ([`finish_run`](super::finish_run) on the node's
    /// `TurnEnded`, or [`end_run`](super::end_run) if it cannot be delivered).
    fn start(&self, run: RunStart);

    /// Offers owner input to a running turn. A launcher whose agent cannot interject answers
    /// `applied = false` for each input.
    fn interject(&self, req: InterjectRequest);

    /// Whether a node still holds this run (asked once, after the restart grace, for runs that were
    /// active when the hub started).
    fn is_live(&self, _run: &RunId) -> bool {
        false
    }
}

/// What one tick decided.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TickOutcome {
    pub actions: Vec<Action>,
    /// Earliest future `not_before` among queued inputs: tick again then.
    pub next_wake: Option<TsMs>,
}

struct Pending {
    id: i64,
    kind: InputKind,
    origin: Origin,
    device: Option<String>,
    payload: InputPayload,
    interject_applied: Option<i64>,
    not_before: Option<TsMs>,
    ts: TsMs,
}

impl Pending {
    fn eligible(&self, now: TsMs) -> bool {
        self.not_before.is_none_or(|t| t <= now)
    }

    fn to_start(&self) -> StartInput {
        StartInput {
            id: InputId(self.id.to_string()),
            kind: self.kind,
            origin: self.origin.clone(),
            device: self.device.clone().map(DeviceId),
            payload: self.payload.clone(),
            ts: self.ts,
        }
    }
}

/// One dispatch pass in the caller's write transaction. Pure apart from the database and
/// `can_start`, so tests drive it step by step.
pub fn tick(
    tx: &WriteTx<'_>,
    now: TsMs,
    roles: &RoleTable,
    can_start: &dyn Fn(&LaneInfo) -> bool,
) -> Result<TickOutcome, LaneError> {
    let lanes: Vec<String> = tx
        .prepare_cached(
            "SELECT DISTINCT lane FROM inputs
             WHERE status = 'received' AND (not_before IS NULL OR not_before <= ?1)",
        )?
        .query_map([now], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut out = TickOutcome::default();
    for lane in lanes {
        if let Some(action) = tick_lane(tx, now, roles, can_start, &lane)? {
            out.actions.push(action);
        }
    }
    out.next_wake = tx
        .prepare_cached(
            "SELECT MIN(not_before) FROM inputs WHERE status = 'received' AND not_before > ?1",
        )?
        .query_row([now], |r| r.get(0))?;
    Ok(out)
}

struct LaneRow {
    info: LaneInfo,
    agent_override: Option<AgentSpec>,
}

fn lane_row(tx: &WriteTx<'_>, lane: &str) -> Result<Option<LaneRow>, LaneError> {
    let row: Option<(String, String, Option<String>, Option<String>)> = tx
        .prepare_cached(
            "SELECT kind, role, agent_override_json, project_id FROM lanes WHERE id = ?1",
        )?
        .query_row([lane], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .optional()?;
    let Some((kind, role, over, project)) = row else {
        return Ok(None);
    };
    let (Some(kind), Some(role)) = (
        wire_parse::<ThreadKind>(&kind),
        wire_parse::<RoleName>(&role),
    ) else {
        tracing::warn!(
            lane,
            kind,
            role,
            "lane with unknown kind/role; not dispatching"
        );
        return Ok(None);
    };
    let agent_override = over.as_deref().map(serde_json::from_str).transpose()?;
    Ok(Some(LaneRow {
        info: LaneInfo {
            id: LaneId(lane.to_owned()),
            kind,
            role,
            project_id: project.map(ProjectId),
            seat_lane: is_seat_lane(kind, role),
        },
        agent_override,
    }))
}

fn pending(tx: &WriteTx<'_>, lane: &str) -> Result<Vec<Pending>, LaneError> {
    let mut stmt = tx.prepare_cached(
        "SELECT id, kind, origin_kind, origin_label, device_id, payload_json, interject_applied,
                not_before, ts
         FROM inputs WHERE lane = ?1 AND status = 'received' ORDER BY id LIMIT 256",
    )?;
    let rows = stmt.query_map([lane], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, Option<i64>>(6)?,
            r.get::<_, Option<i64>>(7)?,
            r.get::<_, i64>(8)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, kind, ok, label, device, payload, ia, nb, ts) = row?;
        out.push(Pending {
            id,
            // Unknown kinds/origins from a newer build: treat as the least privileged.
            kind: wire_parse(&kind).unwrap_or(InputKind::System),
            origin: Origin {
                kind: wire_parse(&ok).unwrap_or(OriginKind::Other),
                label,
            },
            device,
            payload: serde_json::from_str(&payload)?,
            interject_applied: ia,
            not_before: nb,
            ts,
        });
    }
    Ok(out)
}

fn tick_lane(
    tx: &WriteTx<'_>,
    now: TsMs,
    roles: &RoleTable,
    can_start: &dyn Fn(&LaneInfo) -> bool,
    lane: &str,
) -> Result<Option<Action>, LaneError> {
    let Some(row) = lane_row(tx, lane)? else {
        return Ok(None);
    };
    let queue = pending(tx, lane)?;
    // Nothing at or after the first exclusive input may run or interject until it is done.
    let barrier = queue
        .iter()
        .find(|p| p.payload.exclusive)
        .map(|p| p.id)
        .unwrap_or(i64::MAX);

    let active: Option<(String, String, Attempt, Option<i64>)> = tx
        .prepare_cached(
            "SELECT id, status, attempt, epoch FROM runs
             WHERE lane = ?1 AND status IN ('starting', 'running')",
        )?
        .query_row([lane], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .optional()?;

    if let Some((run, status, attempt, epoch)) = active {
        // Interject only into a turn that is actually running (the session exists).
        if status != "running" {
            return Ok(None);
        }
        let offer: Vec<&Pending> = queue
            .iter()
            .filter(|p| {
                p.id < barrier
                    && p.eligible(now)
                    && p.kind.interjects()
                    && p.interject_applied.is_none()
            })
            .collect();
        if offer.is_empty() {
            return Ok(None);
        }
        // 0 = offered, no answer yet: settles back to the queue if the run ends first (runs.rs).
        let mut mark = tx.prepare_cached(
            "UPDATE inputs SET status = 'processing', run_id = ?2, interject_applied = 0 WHERE id = ?1",
        )?;
        for p in &offer {
            mark.execute(params![p.id, run])?;
        }
        return Ok(Some(Action::Interject(InterjectRequest {
            fence: Fence {
                lane: row.info.id.clone(),
                run: RunId(run),
                attempt,
                epoch: epoch.map(|e| e as Epoch),
            },
            inputs: offer.iter().map(|p| p.to_start()).collect(),
        })));
    }

    let batch = choose_batch(&queue, barrier, now);
    if batch.is_empty() {
        return Ok(None);
    }

    // Seat lanes run only while the seat is active (vacant / draining / blocked: inputs stay queued,
    // seat-state-machine.md S12). Read here, in the claim transaction, so a seat change is never raced.
    let (epoch, node) = if row.info.seat_lane {
        let seat: Option<(i64, String, Option<String>)> = tx
            .prepare_cached("SELECT epoch, phase, holder_node FROM seat WHERE role = 'main'")?
            .query_row([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        match seat {
            Some((epoch, phase, Some(holder))) if phase == "active" => {
                (Some(epoch as Epoch), Some(DeviceId(holder)))
            }
            _ => return Ok(None),
        }
    } else {
        (None, None)
    };
    if !can_start(&row.info) {
        return Ok(None);
    }

    let resolved = roles.resolve(row.info.role);
    let agent = row.agent_override.clone().unwrap_or_else(|| AgentSpec {
        agent: match &resolved.agent {
            AgentChoice::Fixed(a) => a.clone(),
            AgentChoice::OtherThanProducer(o) => o
                .other_than_producer
                .first()
                .cloned()
                .unwrap_or_else(|| "agy".into()),
        },
        model: resolved.model.clone(),
    });
    let attempt = current_attempt(tx, lane)?;
    let origin = batch[0].origin.clone();
    let run = RunId(ids::new_run_id());
    tx.prepare_cached(
        "INSERT INTO runs(id, lane, attempt, epoch, origin_kind, origin_label, role, agent_json, node_id,
                          roles_snapshot_id, status, started_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'starting', ?11)",
    )?
    .execute(params![
        run.0,
        lane,
        attempt,
        epoch.map(|e| e as i64),
        wire_str(&origin.kind),
        origin.label,
        wire_str(&row.info.role),
        serde_json::to_string(&agent)?,
        node.as_ref().map(|n| n.0.as_str()),
        roles.snapshot_id,
        now,
    ])?;
    let mut take = tx.prepare_cached(
        "UPDATE inputs SET status = 'processing', run_id = ?2, interject_applied = NULL WHERE id = ?1",
    )?;
    for p in &batch {
        take.execute(params![p.id, run.0])?;
    }
    Ok(Some(Action::Start(Box::new(RunStart {
        run,
        lane: row.info,
        attempt,
        epoch,
        node,
        agent,
        roles_snapshot_id: roles.snapshot_id.clone(),
        origin,
        inputs: batch.iter().map(|p| p.to_start()).collect(),
    }))))
}

/// Picks the next run's inputs from a lane's queue (ordered by id).
///
/// - An exclusive input at the head (nothing earlier still queued, deferred ones included) runs alone.
/// - Otherwise: eligible inputs before the first exclusive one, in order, sharing the first one's origin
///   kind; deferred (`not_before` in the future) ones are skipped, not waited for.
fn choose_batch(queue: &[Pending], barrier: i64, now: TsMs) -> Vec<&Pending> {
    let Some(first) = queue.iter().find(|p| p.eligible(now)) else {
        return Vec::new();
    };
    if first.id > barrier {
        return Vec::new();
    }
    if first.payload.exclusive {
        // `first.id == barrier`; anything before it is deferred and must finish first.
        return if queue[0].id == first.id {
            vec![first]
        } else {
            Vec::new()
        };
    }
    queue
        .iter()
        .filter(|p| p.id < barrier && p.eligible(now))
        .take_while(|p| p.origin.kind == first.origin.kind)
        .take(MAX_BATCH)
        .collect()
}

/// After a restart: ends runs that were active when the hub started and that no node holds any more.
/// With side effects → `interrupted` (waits for the owner's "continue"); without → `failed` and the inputs
/// queue again so they re-run on their own.
pub fn recover_runs(
    tx: &WriteTx<'_>,
    started_before: TsMs,
    is_live: &dyn Fn(&RunId) -> bool,
) -> Result<Vec<RunId>, LaneError> {
    let runs: Vec<(String, i64)> = tx
        .prepare_cached(
            "SELECT id, side_effects FROM runs
             WHERE status IN ('starting', 'running') AND started_at < ?1",
        )?
        .query_map([started_before], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut ended = Vec::new();
    for (id, side_effects) in runs {
        let run = RunId(id);
        if is_live(&run) {
            continue;
        }
        let end = if side_effects > 0 {
            RunEnd {
                stop_reason: Some("hub_restart".into()),
                ..RunEnd::new(RunStatus::Interrupted)
            }
        } else {
            RunEnd {
                stop_reason: Some("hub_restart".into()),
                requeue: Some(None),
                ..RunEnd::new(RunStatus::Failed)
            }
        };
        if end_run(tx, &run, &end)? {
            ended.push(run);
        }
    }
    Ok(ended)
}

/// Loop timing.
#[derive(Debug, Clone)]
pub struct DispatcherOptions {
    /// How long after start a node may take to re-attach to runs it still holds before
    /// [`recover_runs`] ends them (seat-state-machine.md T11: the holder gets the takeover window).
    pub restart_grace: Duration,
    /// Safety net: tick at least this often even with no signal.
    pub idle_tick: Duration,
}

impl Default for DispatcherOptions {
    fn default() -> Self {
        Self {
            restart_grace: Duration::from_secs(60),
            idle_tick: Duration::from_secs(30),
        }
    }
}

/// The async loop around [`tick`].
pub struct Dispatcher {
    lanes: Lanes,
    roles: RolesHandle,
    launcher: Arc<dyn RunLauncher>,
    opts: DispatcherOptions,
}

/// `change_log.entity` values that can make a lane dispatchable.
const WAKE_ENTITIES: &str = "'input', 'run', 'seat', 'node', 'device'";

impl Dispatcher {
    pub fn new(
        lanes: Lanes,
        roles: RolesHandle,
        launcher: Arc<dyn RunLauncher>,
        opts: DispatcherOptions,
    ) -> Self {
        Self {
            lanes,
            roles,
            launcher,
            opts,
        }
    }

    /// Runs until the store closes. Abort the handle to stop earlier.
    pub fn spawn(self) -> tokio::task::JoinHandle<()> {
        tokio::spawn(self.run())
    }

    async fn run(self) {
        let store = self.lanes.store().clone();
        let wake = self.lanes.wake_handle();
        let boot = now_ms();
        let recover_at = tokio::time::Instant::now() + self.opts.restart_grace;
        let mut recovered = false;
        let mut seq_rx = store.subscribe_seq();
        let mut seen = *seq_rx.borrow_and_update();

        loop {
            if !recovered && tokio::time::Instant::now() >= recover_at {
                let launcher = self.launcher.clone();
                match store
                    .write(move |tx| recover_runs(tx, boot, &|r| launcher.is_live(r)))
                    .await
                {
                    Ok(ended) if !ended.is_empty() => {
                        tracing::info!(count = ended.len(), "recovered runs after restart");
                    }
                    Ok(_) => {}
                    Err(LaneError::Store(crate::store::StoreError::Closed)) => return,
                    Err(e) => tracing::warn!(error = %e, "run recovery failed"),
                }
                recovered = true;
            }

            let roles = self.roles.current();
            let launcher = self.launcher.clone();
            let outcome = store
                .write(move |tx| tick(tx, now_ms(), &roles, &|l| launcher.can_start(l)))
                .await;
            let next_wake = match outcome {
                Ok(out) => {
                    for action in out.actions {
                        match action {
                            Action::Start(run) => self.launcher.start(*run),
                            Action::Interject(req) => self.launcher.interject(req),
                        }
                    }
                    out.next_wake
                }
                Err(LaneError::Store(crate::store::StoreError::Closed)) => return,
                Err(e) => {
                    tracing::warn!(error = %e, "dispatch tick failed; retrying");
                    Some(now_ms() + 1_000)
                }
            };

            let mut deadline = tokio::time::Instant::now() + self.opts.idle_tick;
            if let Some(at) = next_wake {
                let ms = (at - now_ms()).max(0) as u64;
                deadline = deadline.min(tokio::time::Instant::now() + Duration::from_millis(ms));
            }
            if !recovered {
                deadline = deadline.min(recover_at);
            }
            // Wait for a relevant signal. Our own claim commits also wake us once; that tick finds
            // nothing new and writes nothing, so the loop settles.
            loop {
                tokio::select! {
                    changed = seq_rx.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let newest = *seq_rx.borrow_and_update();
                        let from = seen;
                        seen = newest;
                        let relevant = store
                            .read(move |c| {
                                c.query_row(
                                    &format!(
                                        "SELECT EXISTS(SELECT 1 FROM change_log
                                         WHERE seq > ?1 AND seq <= ?2 AND entity IN ({WAKE_ENTITIES}))"
                                    ),
                                    params![from, newest],
                                    |r| r.get::<_, bool>(0),
                                )
                                .map_err(LaneError::from)
                            })
                            .await
                            // On a read error, tick anyway: a spurious tick is harmless.
                            .unwrap_or(true);
                        if relevant {
                            break;
                        }
                    }
                    _ = wake.notified() => break,
                    _ = tokio::time::sleep_until(deadline) => break,
                }
            }
        }
    }
}
