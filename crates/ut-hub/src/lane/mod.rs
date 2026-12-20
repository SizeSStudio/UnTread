//! Lanes, the inbox, and the dispatcher (12 §1「收件箱和 lane」, §7.3 `DispatcherInbox`; schema.md `lanes`,
//! `inputs`, `runs`, `lane_sessions`).
//!
//! - **Posting** ([`post_in_tx`] / [`Lanes::post`]) is the one entry other modules (Feishu, MCP, outbox,
//!   timers, `/api/v1`) use to put an event on a lane. The row lands in `inputs` before anyone acks the
//!   source (§底1.2); `(source, source_msg_id)` dedupes replays.
//! - **Dispatching** ([`dispatch`]) turns queued inputs into runs: one run per lane at a time (the
//!   `runs_one_active` index backs it in the database), inputs never jump an exclusive one, and wake-ups
//!   come from `change_log` commits so a post from any transaction can't be missed.
//! - **Fencing** ([`runs`]) is the hub half of `TaskLifecycle`: `attempt` only grows, and node reports
//!   for an old attempt, an old epoch or an ended run are dropped.
//!
//! The posting API only grows (the Feishu and MCP packages build on it).
//!
//! ## Posting conventions (Feishu, MCP, outbox, timers)
//!
//! - The owner's own words are `kind = user` with `origin.kind = owner`, whatever the channel: their
//!   Feishu DM routed to a lane is `user` (source `feishu`), not `feishu`. Only `user` + `owner` may
//!   interject into a running turn; [`post_in_tx`] refuses `user` from any other origin
//!   ([`LaneError::UserFromNonOwner`]) because an owner run can read all of `self/`.
//! - Poster-specific data goes in [`InputPayload::data`] (message row, timer fire, outbox id …), never as
//!   extra top-level payload keys.
//! - Status the agent need not act on (an outbox message approved or sent) is posted
//!   [`passive`](InputPayload::passive): on the lane and in its timeline, taken by the next run, but it
//!   starts none. Only `origin = system` may post one.
//! - **Every poster goes through [`post_in_tx`]**, never a raw `INSERT INTO inputs`: the checks here live
//!   there. Known offenders to move over: the Feishu ingest's owner-DM insert (#359) and the Feishu
//!   outbox events of #364 (which also put their data at the top level instead of in `data`).
//! - The venue (and so the `self/` scope) is the lane's, never the input's
//!   ([`policy::venue_for_lane`](ut_protocol::api::policy::venue_for_lane)): the owner's Feishu DM routed
//!   to `console:main` runs as `Client`. Group-sourced input ([`GROUP_SOURCE`]) is refused on anything but
//!   a group mirror lane ([`LaneError::GroupInputOffMirror`]); to bring group content to another lane,
//!   post a summary under the poster's own source (`kind = system` / `feishu`, `origin = job`).
//! - A run that ended `interrupted` waits for the owner: [`Lanes::resume_run`] re-queues its inputs,
//!   [`Lanes::abandon_run`] drops them; either clears its `needs_you` item.
//! - No wake call is needed: the dispatcher sees every committed insert through `change_log` (the Feishu
//!   ingest and the outbox post this way; their old `LaneWake` is gone).
//! - `console:main` must exist before anything is posted to it: call [`ensure_main_lane`] (or
//!   [`Lanes::ensure_main`]) at startup, else posts fail with [`LaneError::UnknownLane`].

pub mod dispatch;
pub mod runs;

mod inbox;

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use ut_protocol::api::types::{
    BlobRef, DeviceId, Domain, InputId, LaneId, Origin, OriginKind, ProjectId, RoleName, RunId,
    TaskId, TsMs,
};
use ut_protocol::api::views::{ThreadKind, WorkdirView};

use crate::store::{Store, StoreError, WriteTx};

pub use dispatch::{
    Action, Dispatcher, DispatcherOptions, InterjectRequest, LaneInfo, RunLauncher, RunStart,
    StartInput, TickOutcome, WarmTarget, active_runs, recover_runs, sweep_orphans, tick,
    warm_target,
};
pub use inbox::{
    abandon_run_in_tx, edit_input_in_tx, interrupted_waiting, post_in_tx, promote_input_in_tx,
    reorder_input_in_tx, resume_interrupted_in_tx, resume_run_in_tx, set_queue_paused_in_tx,
    withdraw_in_tx,
};
pub(crate) use runs::notify_delegate_parent_approval_in_tx;
pub use runs::{
    Accept, RunEnd, StaleWhy, accept_event, check_fence, close_session, end_run, finish_run,
    interject_result, note_side_effect, open_session, open_warm_session, set_session_ref,
};

/// The owner's main conversation (`console:main`, schema.md `lanes.id`).
pub const MAIN_LANE: &str = ut_protocol::api::policy::MAIN_LANE_ID;

/// `inputs.source` for anything said in a Feishu group: only accepted on a group mirror lane
/// (`feishu:chat:*`), see [`post_in_tx`].
pub const GROUP_SOURCE: &str = "feishu_group";

/// Most inputs one run takes in a batch; the rest wait for the next run.
pub const MAX_BATCH: usize = 32;

/// `inputs.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputKind {
    /// Something the owner typed (client, or their Feishu DM routed to a lane). The only kind that can
    /// interject into a running turn.
    User,
    Timer,
    TaskDone,
    Approval,
    Outbox,
    Review,
    Patrol,
    System,
    Feishu,
}

impl InputKind {
    pub fn as_str(self) -> String {
        wire_str(&self)
    }

    /// Only the owner's own words go into a running turn; timer and system events wait for their own run
    /// so a run's origin (and so its `self/` scope) never changes mid-run (12 §3.2). Both the kind and the
    /// origin are checked: a `user` input from anyone else must never ride on an owner run.
    pub fn interjects(self, origin: OriginKind) -> bool {
        matches!(self, Self::User) && origin == OriginKind::Owner
    }
}

/// What a lane is. Creating is idempotent ([`ensure_lane`]); existing rows are not touched.
#[derive(Debug, Clone, PartialEq)]
pub struct LaneSpec {
    pub id: LaneId,
    pub kind: ThreadKind,
    pub domain: Domain,
    pub role: RoleName,
    pub title: Option<String>,
    pub project_id: Option<ProjectId>,
    pub task_id: Option<TaskId>,
    pub workdir: Option<WorkdirView>,
    pub created_by_device: Option<DeviceId>,
}

impl LaneSpec {
    pub fn new(id: impl Into<String>, kind: ThreadKind, domain: Domain, role: RoleName) -> Self {
        Self {
            id: LaneId(id.into()),
            kind,
            domain,
            role,
            title: None,
            project_id: None,
            task_id: None,
            workdir: None,
            created_by_device: None,
        }
    }

    /// `console:main`: personal domain, role `main` (a seat lane).
    pub fn main() -> Self {
        Self::new(
            MAIN_LANE,
            ThreadKind::Main,
            Domain::Personal,
            RoleName::Main,
        )
    }
}

/// `inputs.payload_json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InputPayload {
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<BlobRef>,
    /// Runs alone, and nothing posted after it runs or interjects before it finishes (a barrier such as
    /// "continue after interruption" or a forwarded answer). Earlier inputs finish first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exclusive: bool,
    /// A record, not a request: never starts a run on its own or interjects, rides along with the next run
    /// the lane starts for another reason (12 §3.3「下一个 run 看得到」). For routine status the agent need
    /// not act on (an approved or sent outbox message): waking an agent turn per status cost ~16 s of a
    /// busy main lane each (live 12-10). Only the hub's own `origin = system` notes may be passive, never
    /// exclusive ([`LaneError::BadPassive`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub passive: bool,
    /// When true (`SendMode::Queue`), never interjects into an active run; stays queued for the next turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queue_only: bool,
    /// Poster-specific context (timer id, outbox id, Feishu message refs …). Opaque to the dispatcher.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub data: serde_json::Value,
}

/// One event for a lane.
#[derive(Debug, Clone, PartialEq)]
pub struct LaneEvent {
    pub lane: LaneId,
    pub kind: InputKind,
    /// `console`, `feishu`, `timer`, `task`, `outbox` …
    pub source: String,
    /// Dedupe key within `source`: `<device>:<client_op_id>`, `<timer_id>:<due_at>`, a Feishu message ref.
    pub source_msg_id: String,
    /// Who it is from. The run that takes it inherits the first input's origin (12 §3.2).
    pub origin: Origin,
    pub device: Option<DeviceId>,
    pub payload: InputPayload,
    /// Not taken before this time (waiting for an upstream to recover, §底4.3).
    pub not_before: Option<TsMs>,
}

/// Result of a post.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Posted {
    pub input: InputId,
    /// Same `(source, source_msg_id)` was already posted; `input` is the earlier row.
    pub duplicate: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum LaneError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("unknown lane {0}")]
    UnknownLane(LaneId),
    #[error("unknown run {0}")]
    UnknownRun(RunId),
    #[error("run {0} is not active")]
    RunNotActive(RunId),
    /// `kind = user` is reserved for the owner's own words (it can interject into owner runs).
    #[error("kind=user input from origin {0:?}; only the owner posts kind=user")]
    UserFromNonOwner(OriginKind),
    /// `source = feishu_group` posted to a lane that is not a group mirror (`feishu:chat:*`): it would run
    /// under that lane's venue, wider than a group's.
    #[error("group-sourced input posted to {0}, which is not a group mirror lane")]
    GroupInputOffMirror(LaneId),
    /// A passive input from anything but `origin = system`, or one marked exclusive: passive notes join
    /// runs of any origin, so only the hub's own status lines may be one.
    #[error("passive input must be origin=system and not exclusive (got {0:?})")]
    BadPassive(OriginKind),
    /// A permanently cancelled delegated task cannot receive or resume more work.
    #[error("delegated task lane {0} is cancelled")]
    TaskCancelled(LaneId),
}

impl From<rusqlite::Error> for LaneError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Store(StoreError::Sqlite(e))
    }
}

impl From<serde_json::Error> for LaneError {
    fn from(e: serde_json::Error) -> Self {
        Self::Store(StoreError::Json(e))
    }
}

/// Creates the lane if missing. Returns `true` when it was created.
pub fn ensure_lane(tx: &WriteTx<'_>, spec: &LaneSpec) -> Result<bool, LaneError> {
    let workdir = spec
        .workdir
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let n = tx
        .prepare_cached(
            "INSERT OR IGNORE INTO lanes(id, kind, domain, title, project_id, role, workdir_json, task_id,
                                         created_by_device, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?
        .execute(rusqlite::params![
            spec.id.0,
            wire_str(&spec.kind),
            wire_str(&spec.domain),
            spec.title,
            spec.project_id.as_ref().map(|p| p.0.as_str()),
            wire_str(&spec.role),
            workdir,
            spec.task_id.as_ref().map(|t| t.0.as_str()),
            spec.created_by_device.as_ref().map(|d| d.0.as_str()),
            tx.now(),
        ])?;
    Ok(n == 1)
}

/// Creates `console:main` if missing. Call once at hub start, before any poster runs.
pub fn ensure_main_lane(tx: &WriteTx<'_>) -> Result<bool, LaneError> {
    ensure_lane(tx, &LaneSpec::main())
}

/// Async handle over the store for posters outside a write transaction. Cheap to clone.
///
/// Posters inside their own transaction call [`post_in_tx`] directly: the dispatcher wakes on the
/// commit's `change_log` row either way, so there is no separate "remember to wake" step to forget.
#[derive(Clone, Debug)]
pub struct Lanes {
    store: Store,
    wake: Arc<Notify>,
}

impl Lanes {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            wake: Arc::new(Notify::new()),
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub async fn ensure(&self, spec: LaneSpec) -> Result<bool, LaneError> {
        self.store.write(move |tx| ensure_lane(tx, &spec)).await
    }

    /// [`ensure_main_lane`] for startup wiring.
    pub async fn ensure_main(&self) -> Result<bool, LaneError> {
        self.store.write(ensure_main_lane).await
    }

    pub async fn post(&self, ev: LaneEvent) -> Result<Posted, LaneError> {
        self.store.write(move |tx| post_in_tx(tx, &ev)).await
    }

    /// Owner withdrew a queued input. `false` if it was already taken by a run.
    pub async fn withdraw(&self, input: InputId) -> Result<bool, LaneError> {
        self.store.write(move |tx| withdraw_in_tx(tx, &input)).await
    }

    /// "Continue" on a lane: the inputs of its most recently interrupted run queue again.
    pub async fn resume_interrupted(&self, lane: LaneId) -> Result<usize, LaneError> {
        self.store
            .write(move |tx| resume_interrupted_in_tx(tx, &lane))
            .await
    }

    /// "Continue" on one interrupted run (the `needs_you` item names it): its inputs queue again.
    pub async fn resume_run(&self, run: RunId) -> Result<usize, LaneError> {
        self.store.write(move |tx| resume_run_in_tx(tx, &run)).await
    }

    /// "Don't continue" on one interrupted run: its inputs are dropped and the `needs_you` item goes.
    pub async fn abandon_run(&self, run: RunId) -> Result<usize, LaneError> {
        self.store
            .write(move |tx| abandon_run_in_tx(tx, &run))
            .await
    }

    /// Re-check lanes now for reasons the database does not record (a launcher gained capacity, a node
    /// came online in memory). Stored as a permit, so a wake sent while the dispatcher is busy still lands.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    pub(crate) fn wake_handle(&self) -> Arc<Notify> {
        self.wake.clone()
    }
}

/// Serde name of a unit enum (the `snake_case` text stored in enum columns, schema.md「枚举」).
pub(crate) fn wire_str<T: Serialize>(v: &T) -> String {
    match serde_json::to_value(v) {
        Ok(serde_json::Value::String(s)) => s,
        other => panic!("expected a unit enum, got {other:?}"),
    }
}

/// Inverse of [`wire_str`]; `None` for values this build does not know.
pub(crate) fn wire_parse<T: DeserializeOwned>(s: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(s.to_owned())).ok()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod proptests;
