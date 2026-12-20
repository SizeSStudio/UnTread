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
//!   alone, and nothing posted after it starts or interjects before it is done: while a run's batch holds
//!   an exclusive input, nothing is offered to it at all.
//! - **Only the owner interjects.** An input is offered to a running turn only if it is `kind = user`
//!   *and* `origin = owner` ([`InputKind::interjects`](super::InputKind::interjects)).
//! - **Origin doesn't mix.** A batch only takes inputs with the first input's origin kind, so the run's
//!   origin (and `self/` scope) is the origin of everything in it (12 §3.2). The one exception is passive
//!   notes (hub-authored `system` status lines such as "sent"): they never start a run and ride along with
//!   the next one whatever its origin.
//! - **Pre-start failures settle.** The claim (run row + inputs → `processing`) commits in one
//!   transaction; a launcher that cannot go on ends the run through [`end_run`](super::end_run), and a
//!   restart recovers runs no node still holds ([`recover_runs`]): only a run that never got a node event
//!   re-runs on its own; anything further along ends `interrupted` and waits for the owner. After that a
//!   periodic sweep ([`sweep_orphans`]) applies the same rules to runs whose node vanished mid-life.
//! - **Bad rows fail alone.** An unreadable input payload is settled `failed`; a corrupt lane override
//!   falls back to the role. Neither stops other inputs or lanes.
//! - **Venue is the lane's** ([`LaneInfo::venue`] → `policy::venue_for_lane`), never an input's.
//!
//! The dispatcher decides and records; a [`RunLauncher`] (the node link, PR ④) carries runs to nodes.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::{OptionalExtension, params};
use ut_protocol::api::policy::{Venue, is_seat_lane, venue_for_lane};
use ut_protocol::api::roles::AgentChoice;
use ut_protocol::api::types::{
    AgentSpec, Attempt, DeviceId, Domain, Epoch, InputId, LaneId, Origin, OriginKind, ProjectId,
    RoleName, RunId, TsMs,
};
use ut_protocol::api::views::{EntityKind, RunStatus, ThreadKind};
use ut_protocol::node::Fence;

use super::runs::{RunEnd, current_attempt, end_run};
use super::{InputKind, InputPayload, LaneError, Lanes, MAX_BATCH, wire_parse, wire_str};
use crate::config::roles::{RoleTable, RolesHandle};
use crate::store::{ChangeOp, WriteTx, ids, now_ms};

/// What the launcher needs to know about a lane to decide whether it can take a run.
#[derive(Debug, Clone, PartialEq)]
pub struct LaneInfo {
    pub id: LaneId,
    pub kind: ThreadKind,
    pub domain: Domain,
    pub role: RoleName,
    pub project_id: Option<ProjectId>,
    /// `policy::is_seat_lane`: runs on the seat holder with the seat epoch.
    pub seat_lane: bool,
}

impl LaneInfo {
    /// Where runs on this lane happen: [`policy::venue_for_lane`](venue_for_lane), the one rule every
    /// package uses. A function of the lane only, so no input (first, interjected, group or DM) moves it.
    pub fn venue(&self) -> Venue {
        venue_for_lane(&self.id, self.kind, self.domain, self.project_id.as_ref())
    }
}

/// One input handed to a run.
#[derive(Debug, Clone, PartialEq)]
pub struct StartInput {
    pub id: InputId,
    pub kind: InputKind,
    /// `inputs.source` (`console`, `feishu`, `timer` …).
    pub source: String,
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
    /// Where the run happens ([`LaneInfo::venue`], i.e. `policy::venue_for_lane`): with `origin` this
    /// fixes the bridge token's `policy::self_scope` when the MCP package signs it.
    pub venue: Venue,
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

    /// Takes over a claimed run. Must eventually end it: [`finish_run`](super::finish_run) on the node's
    /// `TurnEnded`, or [`end_run`](super::end_run) when it cannot be delivered **or the node holding it is
    /// lost** (link dropped past its grace, node revoked). The dispatcher's orphan sweep
    /// ([`DispatcherOptions::orphan_sweep`]) is only a safety net for a launcher that missed one.
    fn start(&self, run: RunStart);

    /// Offers owner input to a running turn. A launcher whose agent cannot interject answers
    /// `applied = false` for each input.
    fn interject(&self, req: InterjectRequest);

    /// Whether this launcher is still responsible for the run: queued for a node, held by one, or within
    /// the node's reconnect grace. Asked after the restart grace for runs that were active when the hub
    /// started (one `false` ends the run, [`recover_runs`]), and by the periodic orphan sweep (two `false`
    /// answers at consecutive sweeps end it, [`sweep_orphans`]). The default
    /// (`false`) only suits launchers that never hold runs across a sweep (tests).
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
    /// Lanes that have queued inputs but no `lanes` row: those inputs wait until the lane is created.
    pub unknown_lanes: Vec<LaneId>,
}

struct Pending {
    id: i64,
    sort_key: i64,
    kind: InputKind,
    source: String,
    origin: Origin,
    device: Option<String>,
    payload: InputPayload,
    interject_applied: Option<i64>,
    not_before: Option<TsMs>,
    ts: TsMs,
}

impl Pending {
    fn order_key(&self) -> (i64, i64) {
        (self.sort_key, self.id)
    }

    fn eligible(&self, now: TsMs) -> bool {
        self.not_before.is_none_or(|t| t <= now)
    }

    fn to_start(&self) -> StartInput {
        StartInput {
            id: InputId(self.id.to_string()),
            kind: self.kind,
            source: self.source.clone(),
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
             WHERE status = 'received' AND rewound_at IS NULL
               AND (not_before IS NULL OR not_before <= ?1)
               AND CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.passive') END IS NOT 1",
        )?
        .query_map([now], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut out = TickOutcome::default();
    for lane in lanes {
        if let Some(action) = tick_lane(tx, now, roles, can_start, &lane, &mut out)? {
            out.actions.push(action);
        }
    }
    out.next_wake = tx
        .prepare_cached(
            "SELECT MIN(not_before) FROM inputs WHERE status = 'received' AND rewound_at IS NULL AND not_before > ?1
               AND CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.passive') END IS NOT 1",
        )?
        .query_row([now], |r| r.get(0))?;
    Ok(out)
}

struct LaneRow {
    info: LaneInfo,
    agent_override: Option<AgentSpec>,
}

enum Lookup {
    Found(Box<LaneRow>),
    Missing,
    Unreadable,
}

fn lane_row(tx: &WriteTx<'_>, lane: &str) -> Result<Lookup, LaneError> {
    type Row = (String, String, String, Option<String>, Option<String>);
    let row: Option<Row> = tx
        .prepare_cached(
            "SELECT kind, domain, role, agent_override_json, project_id FROM lanes WHERE id = ?1",
        )?
        .query_row([lane], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()?;
    let Some((kind, domain, role, over, project)) = row else {
        return Ok(Lookup::Missing);
    };
    let (Some(kind), Some(domain), Some(role)) = (
        wire_parse::<ThreadKind>(&kind),
        wire_parse::<Domain>(&domain),
        wire_parse::<RoleName>(&role),
    ) else {
        tracing::warn!(
            lane,
            kind,
            domain,
            role,
            "lane with unknown kind/domain/role; not dispatching"
        );
        return Ok(Lookup::Unreadable);
    };
    // A corrupt override must not stop dispatch everywhere (one bad row used to fail every tick): the
    // lane falls back to its role's binding and says so.
    let agent_override = over.as_deref().and_then(|j| match serde_json::from_str(j) {
        Ok(a) => Some(a),
        Err(e) => {
            tracing::warn!(lane, error = %e, "unreadable agent_override_json; using the role's binding");
            None
        }
    });
    Ok(Lookup::Found(Box::new(LaneRow {
        info: LaneInfo {
            id: LaneId(lane.to_owned()),
            kind,
            domain,
            role,
            project_id: project.map(ProjectId),
            seat_lane: is_seat_lane(kind, role),
        },
        agent_override,
    })))
}

/// A lane the node link may open a session for ahead of its first run (warming, `NodeCmd::WarmSession`):
/// its info and the agent a run claimed now would get (the same rule as [`tick_lane`]).
#[derive(Debug, Clone)]
pub struct WarmTarget {
    pub info: LaneInfo,
    pub agent: AgentSpec,
}

/// `Some` only when nothing waits on `lane`: no active run and no queued input that could start one now.
/// A queued input means a run is about to be claimed and opens its own session as before (warming must
/// never stand in a real turn's way). Read in the caller's write transaction, so a claim can't race it.
pub fn warm_target(
    tx: &WriteTx<'_>,
    now: TsMs,
    roles: &RoleTable,
    lane: &str,
) -> Result<Option<WarmTarget>, LaneError> {
    let Lookup::Found(row) = lane_row(tx, lane)? else {
        return Ok(None);
    };
    let active: bool = tx
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM runs WHERE lane = ?1 AND status IN ('starting', 'running'))",
        )?
        .query_row([lane], |r| r.get(0))?;
    if active {
        return Ok(None);
    }
    if pending(tx, lane)?
        .iter()
        .any(|p| !p.payload.passive && p.eligible(now))
    {
        return Ok(None);
    }
    let agent = lane_agent(&row, roles);
    Ok(Some(WarmTarget {
        info: row.info,
        agent,
    }))
}

/// Lane override, else the role's binding. Review candidates avoid the main producer.
fn lane_agent(row: &LaneRow, roles: &RoleTable) -> AgentSpec {
    let resolved = roles.resolve(row.info.role);
    let producer = match roles.resolve(RoleName::Main).agent {
        AgentChoice::Fixed(a) => Some(a),
        AgentChoice::OtherThanProducer(_) => None,
    };
    row.agent_override.clone().unwrap_or_else(|| AgentSpec {
        agent: match &resolved.agent {
            AgentChoice::Fixed(a) => a.clone(),
            AgentChoice::OtherThanProducer(o) => o
                .other_than_producer
                .iter()
                .find(|candidate| producer.as_ref() != Some(candidate))
                .cloned()
                .or_else(|| o.other_than_producer.first().cloned())
                .unwrap_or_else(|| "agy".into()),
        },
        model: resolved.model.clone(),
        thinking: None,
    })
}

fn pending(tx: &WriteTx<'_>, lane: &str) -> Result<Vec<Pending>, LaneError> {
    let mut stmt = tx.prepare_cached(
        "SELECT id, COALESCE(sort_key, id), kind, origin_kind, origin_label, device_id, payload_json, interject_applied,
                not_before, ts, source
         FROM inputs WHERE lane = ?1 AND status = 'received' AND rewound_at IS NULL
         ORDER BY COALESCE(sort_key, id) ASC, id ASC LIMIT 256",
    )?;
    let rows = stmt.query_map([lane], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, Option<i64>>(7)?,
            r.get::<_, Option<i64>>(8)?,
            r.get::<_, i64>(9)?,
            r.get::<_, String>(10)?,
        ))
    })?;
    let mut out = Vec::new();
    let mut corrupt = Vec::new();
    for row in rows {
        let (id, sort_key, kind, ok, label, device, payload, ia, nb, ts, source) = row?;
        let payload = match serde_json::from_str(&payload) {
            Ok(p) => p,
            Err(e) => {
                corrupt.push((id, e));
                continue;
            }
        };
        out.push(Pending {
            id,
            sort_key,
            // Unknown kinds/origins from a newer build: treat as the least privileged.
            kind: wire_parse(&kind).unwrap_or(InputKind::System),
            source,
            origin: Origin {
                kind: wire_parse(&ok).unwrap_or(OriginKind::Other),
                label,
            },
            device,
            payload,
            interject_applied: ia,
            not_before: nb,
            ts,
        });
    }
    drop(stmt);
    // One unreadable row fails alone: it is settled `failed` (visible, never retried) and the rest of the
    // lane and every other lane go on. It used to abort the whole tick, every tick.
    for (id, e) in corrupt {
        tracing::warn!(lane, input = id, error = %e, "unreadable input payload; marking it failed");
        tx.prepare_cached(
            "UPDATE inputs SET status = 'failed' WHERE id = ?1 AND status = 'received'",
        )?
        .execute([id])?;
    }
    Ok(out)
}

fn tick_lane(
    tx: &WriteTx<'_>,
    now: TsMs,
    roles: &RoleTable,
    can_start: &dyn Fn(&LaneInfo) -> bool,
    lane: &str,
    out: &mut TickOutcome,
) -> Result<Option<Action>, LaneError> {
    let row = match lane_row(tx, lane)? {
        Lookup::Found(row) => row,
        Lookup::Missing => {
            out.unknown_lanes.push(LaneId(lane.to_owned()));
            return Ok(None);
        }
        Lookup::Unreadable => return Ok(None),
    };
    if row.info.kind == ThreadKind::Task && super::inbox::cancelled_delegate(tx, lane)? {
        return Ok(None);
    }
    let queue = pending(tx, lane)?;
    // Nothing at or after the first exclusive input may run or interject until it is done.
    let barrier = queue
        .iter()
        .find(|p| p.payload.exclusive)
        .map(Pending::order_key)
        .unwrap_or((i64::MAX, i64::MAX));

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
        // An exclusive input being processed is still a barrier: nothing joins its run.
        let exclusive_running: bool = tx
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM inputs WHERE run_id = ?1 AND status = 'processing'
                                AND json_extract(payload_json, '$.exclusive') = 1)",
            )?
            .query_row([&run], |r| r.get(0))?;
        if exclusive_running {
            return Ok(None);
        }
        let offer: Vec<&Pending> = queue
            .iter()
            .filter(|p| {
                p.order_key() < barrier
                    && p.eligible(now)
                    && !p.payload.passive
                    && !p.payload.queue_only
                    && p.kind.interjects(p.origin.kind)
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

    let queue_paused: bool = tx
        .prepare_cached("SELECT COALESCE(queue_paused, 0) FROM lanes WHERE id = ?1")?
        .query_row([lane], |r| r.get::<_, i64>(0))
        .optional()?
        .unwrap_or(0)
        != 0;
    if queue_paused {
        return Ok(None);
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

    let agent = lane_agent(&row, roles);
    let attempt = current_attempt(tx, lane)?;
    // The run's origin is its first trigger's: passive notes (`system`) ride along, they never set it.
    let origin = batch
        .iter()
        .find(|p| !p.payload.passive)
        .unwrap_or(&batch[0])
        .origin
        .clone();
    let venue = row.info.venue();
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
    // Patrol completion is written from the authoritative run row and its final assistant item;
    // the lane payload keeps the patrol id/project id for this join.
    if row.info.role == RoleName::Patrol {
        tx.execute(
            "UPDATE patrols SET run_id = ?2 WHERE id = json_extract((SELECT payload_json FROM inputs WHERE id = ?1), '$.data.patrol_id')",
            params![batch[0].id, run.0],
        )?;
    }
    let mut take = tx.prepare_cached(
        "UPDATE inputs SET status = 'processing', run_id = ?2, interject_applied = NULL WHERE id = ?1",
    )?;
    for p in &batch {
        take.execute(params![p.id, run.0])?;
    }
    // `ThreadView` carries derived `current_run`, `status` and `queued_inputs`; emit a thread
    // change alongside the run row so live clients update running state without re-bootstrapping.
    tx.emit(EntityKind::Thread, lane, ChangeOp::Upsert)?;
    Ok(Some(Action::Start(Box::new(RunStart {
        run,
        lane: row.info.clone(),
        attempt,
        epoch,
        node,
        agent,
        roles_snapshot_id: roles.snapshot_id.clone(),
        origin,
        venue,
        inputs: batch.iter().map(|p| p.to_start()).collect(),
    }))))
}

/// Picks the next run's inputs from a lane's queue (ordered by id).
///
/// Only non-passive inputs ("triggers") decide whether a run starts and with which origin:
/// - An exclusive trigger at the head (no earlier trigger still queued, deferred ones included) runs alone.
/// - Otherwise: eligible triggers before the first exclusive one, in order, sharing the first one's origin
///   kind; deferred (`not_before` in the future) ones are skipped, not waited for.
///
/// Passive notes ([`InputPayload::passive`](super::InputPayload::passive), hub-authored `system` records)
/// never start a run; eligible ones before the barrier ride along with a non-exclusive batch, in id order,
/// in whatever room `MAX_BATCH` leaves.
fn choose_batch(queue: &[Pending], barrier: (i64, i64), now: TsMs) -> Vec<&Pending> {
    let triggers: Vec<&Pending> = queue.iter().filter(|p| !p.payload.passive).collect();
    let Some(first) = triggers.iter().copied().find(|p| p.eligible(now)) else {
        return Vec::new();
    };
    if first.order_key() > barrier {
        return Vec::new();
    }
    if first.payload.exclusive {
        // `first.order_key() == barrier`; any trigger before it is deferred and must finish first.
        return if triggers[0].id == first.id {
            vec![first]
        } else {
            Vec::new()
        };
    }
    // Explicitly queued prompts (`queue_only`) run one turn at a time in user-chosen order so later
    // queued items remain editable, reorderable, and pausable while the head prompt executes.
    let mut batch: Vec<&Pending> = if first.payload.queue_only {
        vec![first]
    } else {
        triggers
            .iter()
            .copied()
            .filter(|p| p.order_key() < barrier && p.eligible(now))
            .take_while(|p| p.origin.kind == first.origin.kind && !p.payload.queue_only)
            .take(MAX_BATCH)
            .collect()
    };
    let room = MAX_BATCH - batch.len();
    batch.extend(
        queue
            .iter()
            .filter(|p| p.payload.passive && p.order_key() < barrier && p.eligible(now))
            .take(room),
    );
    batch.sort_by_key(|p| p.order_key());
    batch
}

/// Runs that are active right now. The dispatcher takes this set once at start, before its first claim,
/// and recovers exactly these: no comparison against a wall-clock boot time, which a clock step would
/// break.
pub fn active_runs(conn: &rusqlite::Connection) -> Result<Vec<RunId>, LaneError> {
    Ok(conn
        .prepare_cached("SELECT id FROM runs WHERE status IN ('starting', 'running') ORDER BY id")?
        .query_map([], |r| r.get(0).map(RunId))?
        .collect::<Result<_, _>>()?)
}

/// After a restart: ends the `candidates` (runs active when the hub started, [`active_runs`]) that no
/// node holds any more.
///
/// - Still `starting`, no node event yet and nothing noted ([`note_side_effect`](super::note_side_effect)):
///   the agent never got going, so `failed` and the inputs queue again (re-runs on its own).
/// - Anything further along (`running`, or any event or side effect): `interrupted`, whatever the
///   run's origin. The agent may already have acted outside the hub, so it waits for the owner's
///   "continue" as a `needs_you` item ([`interrupted_waiting`](super::interrupted_waiting)).
///
/// Candidates that already ended are skipped. Returns the runs it ended.
pub fn recover_runs(
    tx: &WriteTx<'_>,
    candidates: &[RunId],
    is_live: &dyn Fn(&RunId) -> bool,
) -> Result<Vec<RunId>, LaneError> {
    end_unheld(tx, candidates, is_live, "hub_restart")
}

/// [`recover_runs`] with the `stop_reason` to record, so a run ended by the sweep reads `node_lost`, not
/// `hub_restart`.
fn end_unheld(
    tx: &WriteTx<'_>,
    candidates: &[RunId],
    is_live: &dyn Fn(&RunId) -> bool,
    reason: &str,
) -> Result<Vec<RunId>, LaneError> {
    let mut ended = Vec::new();
    for run in candidates {
        let row: Option<(String, i64, i64)> = tx
            .prepare_cached(
                "SELECT status, last_event_seq, side_effects FROM runs
                 WHERE id = ?1 AND status IN ('starting', 'running')",
            )?
            .query_row([&run.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        let Some((status, last_seq, side_effects)) = row else {
            continue;
        };
        if is_live(run) {
            continue;
        }
        let fresh = status == "starting" && last_seq == 0 && side_effects == 0;
        let end = if fresh {
            RunEnd {
                stop_reason: Some(reason.into()),
                requeue: Some(None),
                ..RunEnd::new(RunStatus::Failed)
            }
        } else {
            RunEnd {
                stop_reason: Some(reason.into()),
                ..RunEnd::new(RunStatus::Interrupted)
            }
        };
        if end_run(tx, run, &end)? {
            ended.push(run.clone());
        }
    }
    Ok(ended)
}

/// Periodic safety net for runs a launcher lost track of (its node vanished and nobody called
/// [`end_run`]): ends, by the same rules as [`recover_runs`] (recorded as `node_lost`), the active runs
/// that [`RunLauncher::is_live`] denied at this sweep **and** at the `previous` one.
///
/// Two denials in a row, a period apart, so neither a run claimed a moment ago (its launcher may not have
/// registered it yet) nor a run whose node is mid-reconnect is ended on one unlucky answer. Returns
/// `(ended, suspects)`; pass `suspects` (active, denied now, not ended) as `previous` next time.
pub fn sweep_orphans(
    tx: &WriteTx<'_>,
    previous: &[RunId],
    is_live: &dyn Fn(&RunId) -> bool,
) -> Result<(Vec<RunId>, Vec<RunId>), LaneError> {
    let active = active_runs(tx)?;
    let prev: HashSet<&RunId> = previous.iter().collect();
    let candidates: Vec<RunId> = active
        .iter()
        .filter(|r| prev.contains(r))
        .cloned()
        .collect();
    let ended = end_unheld(tx, &candidates, is_live, "node_lost")?;
    let gone: HashSet<&RunId> = ended.iter().collect();
    let suspects: Vec<RunId> = active
        .iter()
        .filter(|r| !gone.contains(r) && !is_live(r))
        .cloned()
        .collect();
    Ok((ended, suspects))
}

/// Loop timing.
#[derive(Debug, Clone)]
pub struct DispatcherOptions {
    /// How long after start a node may take to re-attach to runs it still holds before
    /// [`recover_runs`] ends them (seat-state-machine.md T11: the holder gets the takeover window).
    pub restart_grace: Duration,
    /// Safety net: tick at least this often even with no signal.
    pub idle_tick: Duration,
    /// ※ How often [`sweep_orphans`] runs after the restart recovery (a lost run is ended within about
    /// two periods). `None` turns it off.
    pub orphan_sweep: Option<Duration>,
}

impl Default for DispatcherOptions {
    fn default() -> Self {
        Self {
            restart_grace: Duration::from_secs(60),
            idle_tick: Duration::from_secs(30),
            orphan_sweep: Some(Duration::from_secs(300)),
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
        // The runs to recover, taken before our first claim so none of ours can be in it.
        let boot_runs = loop {
            match store.write(|tx| active_runs(tx)).await {
                Ok(runs) => break Arc::new(runs),
                Err(LaneError::Store(crate::store::StoreError::Closed)) => return,
                Err(e) => {
                    tracing::warn!(error = %e, "reading active runs failed; retrying");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        };
        let mut recover_at = tokio::time::Instant::now() + self.opts.restart_grace;
        let mut recovered = boot_runs.is_empty();
        let mut warned_lanes: HashSet<LaneId> = HashSet::new();
        // Starts once restart recovery is done; runs seen at the last sweep (the next sweep's candidates).
        let mut sweep_at: Option<tokio::time::Instant> = None;
        let mut sweep_prev: Arc<Vec<RunId>> = Arc::new(Vec::new());
        let mut seq_rx = store.subscribe_seq();
        let mut seen = *seq_rx.borrow_and_update();

        loop {
            if !recovered && tokio::time::Instant::now() >= recover_at {
                let launcher = self.launcher.clone();
                let runs = boot_runs.clone();
                match store
                    .write(move |tx| recover_runs(tx, &runs, &|r| launcher.is_live(r)))
                    .await
                {
                    Ok(ended) => {
                        if !ended.is_empty() {
                            tracing::info!(count = ended.len(), "recovered runs after restart");
                        }
                        recovered = true;
                    }
                    Err(LaneError::Store(crate::store::StoreError::Closed)) => return,
                    Err(e) => {
                        // Retry: a lane whose run is never recovered stays blocked for good.
                        tracing::warn!(error = %e, "run recovery failed; retrying");
                        recover_at = tokio::time::Instant::now() + Duration::from_secs(1);
                    }
                }
            }

            if recovered && sweep_at.is_none() {
                sweep_at = self
                    .opts
                    .orphan_sweep
                    .map(|p| tokio::time::Instant::now() + p);
            }
            if let (Some(at), Some(period)) = (sweep_at, self.opts.orphan_sweep)
                && tokio::time::Instant::now() >= at
            {
                let launcher = self.launcher.clone();
                let prev = sweep_prev.clone();
                match store
                    .write(move |tx| sweep_orphans(tx, &prev, &|r| launcher.is_live(r)))
                    .await
                {
                    Ok((ended, suspects)) => {
                        if !ended.is_empty() {
                            tracing::warn!(
                                count = ended.len(),
                                "ended runs no node holds any more"
                            );
                        }
                        sweep_prev = Arc::new(suspects);
                    }
                    Err(LaneError::Store(crate::store::StoreError::Closed)) => return,
                    Err(e) => tracing::warn!(error = %e, "orphan sweep failed; trying next period"),
                }
                sweep_at = Some(tokio::time::Instant::now() + period);
            }

            let roles = self.roles.current();
            let launcher = self.launcher.clone();
            let outcome = store
                .write(move |tx| tick(tx, now_ms(), &roles, &|l| launcher.can_start(l)))
                .await;
            let next_wake = match outcome {
                Ok(out) => {
                    for lane in &out.unknown_lanes {
                        if warned_lanes.insert(lane.clone()) {
                            tracing::warn!(lane = %lane, "inputs queued for a lane that does not exist; they wait until it is created");
                        }
                    }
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
            if let Some(at) = sweep_at {
                deadline = deadline.min(at);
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
