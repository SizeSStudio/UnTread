//! Node-side main-agent seat fencing & lease state (`docs/tech/v030/seat-state-machine.md`).
//!
//! Only the hub writes authoritative seat state (`ut-hub` write Actor). The node enforces
//! **Invariant S3** and the §5 disconnect protocol:
//! - Lease `lease_ms` (default 45 s) < hub takeover (60 s): if no `HeartbeatAck` arrives within
//!   `lease_ms`, the node cancels active seat sessions (`StopReason::Fenced`), flips their
//!   permission policy to `Reject`, refuses to start new tool rounds, and buffers events locally.
//! - On reconnect (`Hello { epoch_seen }`):
//!   - Same epoch: flushes locally buffered events so the hub can §4.1 auto-continue fenced turns.
//!   - Advanced epoch: discards stale live writes, emits [`StaleReport`] (completed turns,
//!     unpushed commits, local-only files), closes old seat processes, and preserves `session_ref`
//!     so the seat can resume when it returns to this machine.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ut_protocol::api::types::{Attempt, Epoch, LaneId, RunId, TsMs};
use ut_protocol::api::views::ProgressView;
use ut_protocol::node::{
    AgentEvent, AgentEventFrame, EventsLostReason, Fence, HeadState, LiveSession, SeatGrant,
    StaleReport, StaleTurn, StopReason,
};

use crate::acp::session::{LaneHandle, PermissionPolicy, SharedPermissionPolicy};
use crate::git_ops::{inspect_head_state, list_local_only_files};
use crate::supervisor::TurnControl;

/// Default node self-fence lease (45 s < hub 60 s takeover, Invariant S3).
pub const DEFAULT_LEASE_MS: u32 = 45_000;

/// Maximum buffered events kept locally while disconnected from the hub.
const MAX_BUFFERED_EVENTS: usize = 2048;

/// Why a node refused to start a new turn.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FenceError {
    #[error("node is disconnected from hub; refusing new tool round")]
    Disconnected,
    #[error("seat lease expired ({elapsed_ms}ms >= {lease_ms}ms); refusing new tool round")]
    LeaseExpired { elapsed_ms: u64, lease_ms: u32 },
    #[error("node does not hold the seat")]
    NoSeat,
    #[error("stale seat epoch: local={local}, requested={requested}")]
    EpochMismatch { local: Epoch, requested: Epoch },
    #[error("seat lane is fenced pending reconnect")]
    Fenced,
}

/// Live seat lane tracked by [`SeatController`].
pub struct ActiveSeatLane {
    pub fence: Fence,
    pub session_ref: String,
    pub busy: bool,
    /// Opened by `WarmSession`, no run bound yet (reported as `LiveSession.warm`).
    pub warm: bool,
    pub waiting: bool,
    pub handle: Option<LaneHandle>,
    pub permission_policy: SharedPermissionPolicy,
    /// Policy to restore when a same-epoch reconnect / late `HeartbeatAck` clears fencing.
    pub normal_policy: PermissionPolicy,
    /// Live turn control signal; when present, `check_lease` fences it so the running turn task
    /// emits `TurnEnded { stop_reason: StopReason::Fenced }` on its own unified seq stream.
    pub turn_control: Option<TurnControl>,
    pub repo_path: Option<PathBuf>,
    /// Last known git HEAD state (updated outside the seat lock; avoids running git under lock).
    pub last_head: Option<HeadState>,
    pub completed_turns: Vec<StaleTurn>,
    pub fenced: bool,
}

/// Outcome of processing a `HubToNode::HeartbeatAck { epoch }`.
#[derive(Debug, PartialEq)]
pub enum AckOutcome {
    /// Lease refreshed; seat epoch unchanged. Any previously fenced lanes are cleared and any
    /// locally buffered events are returned for flushing to the hub.
    LeaseRenewed {
        unfenced_lanes: Vec<LaneId>,
        buffered_events: Vec<AgentEventFrame>,
    },
    /// Hub moved the seat to a newer epoch; node revoked its old epoch and produced stale reports.
    /// Call [`populate_stale_git_info_async`] with `git_targets` outside the seat lock before sending.
    /// Any surviving non-seat buffered events (`fence.epoch == None`) are returned in `buffered_events`
    /// so they are flushed before live non-seat events can overtake them.
    EpochRevoked {
        old_epoch: Epoch,
        new_epoch: Epoch,
        stale_reports: Vec<StaleReport>,
        git_targets: Vec<(LaneId, PathBuf)>,
        buffered_events: Vec<AgentEventFrame>,
    },
}

/// Outcome of reconnecting to the hub with `Welcome { lease_ms, seat }` and optional hub `epoch`.
#[derive(Debug, PartialEq)]
pub enum ReconnectOutcome {
    /// Short disconnect; epoch did not change. Flush buffered events and resume fenced lanes.
    SameEpoch {
        buffered_events: Vec<AgentEventFrame>,
        fenced_lanes: Vec<LaneId>,
    },
    /// Hub moved the seat while we were away. Send `StaleReport`s and flush surviving non-seat
    /// buffered events (`fence.epoch == None`); stale-epoch seat writes are discarded.
    /// Call [`populate_stale_git_info_async`] with `git_targets` outside the seat lock before sending.
    EpochChanged {
        old_epoch: Epoch,
        new_epoch: Epoch,
        stale_reports: Vec<StaleReport>,
        git_targets: Vec<(LaneId, PathBuf)>,
        preserved_sessions: Vec<(LaneId, String)>,
        buffered_events: Vec<AgentEventFrame>,
    },
    /// Reconnected with prior seat state, but `NodeWelcome` did not carry a global epoch
    /// (`seat: None`). Keep seat lanes fenced and seat events buffered until the first
    /// `HeartbeatAck { epoch }`, while flushing any non-seat buffered events (`fence.epoch == None`).
    AwaitingEpoch {
        buffered_events: Vec<AgentEventFrame>,
    },
    /// Fresh connection with no prior seat state; flush any non-seat buffered events accumulated
    /// while disconnected.
    Fresh {
        buffered_events: Vec<AgentEventFrame>,
    },
}

/// Node-side seat & lease state machine (Invariant S3).
pub struct SeatController {
    lease_ms: u32,
    connected: bool,
    last_ack: Option<Instant>,
    seat: Option<SeatGrant>,
    epoch_seen: Option<Epoch>,
    lanes: HashMap<LaneId, ActiveSeatLane>,
    /// Preserved `session_ref`s for lanes whose seat moved away, so Mac can resume on return (§5).
    preserved_sessions: HashMap<LaneId, String>,
    /// Events buffered locally while disconnected or fenced.
    buffered_events: VecDeque<AgentEventFrame>,
    /// Reconnected with prior seat state but no hub epoch yet: seat lanes stay fenced until the
    /// first `HeartbeatAck` says whether the epoch moved, even with no seat lane registered (R3-L1).
    awaiting_epoch: bool,
    /// Next event `seq` per `(run, attempt)`, with the tick it was last used. Every event is numbered
    /// here, at emission, so the stream the hub sees is contiguous from 1 and a cursor gap means a
    /// lost frame.
    next_seq: HashMap<(RunId, Attempt), (u64, u64)>,
    /// Use counter for [`Self::next_seq`] eviction (least recently used goes first).
    seq_tick: u64,
    /// Numbered events dropped from the full buffer: reported to the hub as `EventsLost` (the
    /// daemon moves them into the journal) instead of leaving a gap it would wait on.
    lost: Vec<(Fence, u64, EventsLostReason)>,
}

/// `(run, attempt)` seq counters kept; older runs are forgotten past this.
const MAX_SEQ_COUNTERS: usize = 4096;

impl Default for SeatController {
    fn default() -> Self {
        Self::new(DEFAULT_LEASE_MS)
    }
}

impl SeatController {
    pub fn new(lease_ms: u32) -> Self {
        Self {
            lease_ms,
            connected: false,
            last_ack: None,
            seat: None,
            epoch_seen: None,
            lanes: HashMap::new(),
            preserved_sessions: HashMap::new(),
            buffered_events: VecDeque::new(),
            awaiting_epoch: false,
            next_seq: HashMap::new(),
            seq_tick: 0,
            lost: Vec::new(),
        }
    }

    /// Give `frame` the next `seq` of its `(run, attempt)` (1, 2, 3, …). A run's counter goes with its
    /// `TurnEnded`; past [`MAX_SEQ_COUNTERS`] the least recently used one goes, never a busy run's.
    pub fn stamp(&mut self, frame: &mut AgentEventFrame) {
        let key = (frame.fence.run.clone(), frame.fence.attempt);
        self.seq_tick += 1;
        if !self.next_seq.contains_key(&key) {
            // A newer attempt restarts the run's numbering; the old attempt's events are stale.
            self.next_seq
                .retain(|(run, attempt), _| run != &key.0 || *attempt > key.1);
            if self.next_seq.len() >= MAX_SEQ_COUNTERS
                && let Some(oldest) = self
                    .next_seq
                    .iter()
                    .min_by_key(|(_, (_, tick))| *tick)
                    .map(|(k, _)| k.clone())
            {
                self.next_seq.remove(&oldest);
            }
        }
        let tick = self.seq_tick;
        let entry = self.next_seq.entry(key.clone()).or_insert((1, tick));
        frame.seq = entry.0;
        entry.0 += 1;
        entry.1 = tick;
        if matches!(frame.event, AgentEvent::TurnEnded { .. }) {
            self.next_seq.remove(&key);
        }
    }

    /// Numbered events the full buffer dropped since the last call (see [`Self::lost`]).
    pub fn take_lost(&mut self) -> Vec<(Fence, u64, EventsLostReason)> {
        std::mem::take(&mut self.lost)
    }

    /// `true` while seat lanes wait for the first `HeartbeatAck` after a reconnect.
    pub fn awaiting_epoch(&self) -> bool {
        self.awaiting_epoch
    }

    pub fn lease_duration(&self) -> Duration {
        Duration::from_millis(u64::from(self.lease_ms))
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    pub fn current_seat(&self) -> Option<&SeatGrant> {
        self.seat.as_ref()
    }

    pub fn epoch_seen(&self) -> Option<Epoch> {
        self.epoch_seen
    }

    pub fn preserved_session_ref(&self, lane: &LaneId) -> Option<&str> {
        self.preserved_sessions.get(lane).map(String::as_str)
    }

    pub fn buffered_event_count(&self) -> usize {
        self.buffered_events.len()
    }

    /// Snapshot live sessions for `NodeHello` / `Heartbeat`.
    pub fn live_sessions(&self) -> Vec<LiveSession> {
        self.lanes
            .values()
            .map(|l| LiveSession {
                fence: l.fence.clone(),
                session_ref: l.session_ref.clone(),
                busy: l.busy,
                waiting: l.waiting,
                warm: l.warm && !l.busy,
                agent: None,
            })
            .collect()
    }

    /// Mark the node transport disconnected (lease countdown continues from `last_ack`).
    pub fn on_disconnect(&mut self) {
        self.connected = false;
    }

    /// Grant this node a new seat epoch (`NodeCmd::SeatGrant`).
    pub fn grant_seat(&mut self, grant: SeatGrant, now: Instant) {
        self.awaiting_epoch = false;
        self.epoch_seen = Some(
            self.epoch_seen
                .map_or(grant.epoch, |prev| prev.max(grant.epoch)),
        );
        self.seat = Some(grant);
        self.last_ack = Some(now);
        self.connected = true;
    }

    /// Register or update an active seat lane session.
    pub fn register_lane(&mut self, lane: ActiveSeatLane) {
        self.preserved_sessions
            .insert(lane.fence.lane.clone(), lane.session_ref.clone());
        self.lanes.insert(lane.fence.lane.clone(), lane);
    }

    /// Update a lane's `LaneHandle` and `session_ref` after a reconnect or context rollover swap.
    pub fn update_lane_handle(
        &mut self,
        lane_id: &LaneId,
        handle: LaneHandle,
        session_ref: String,
    ) {
        self.preserved_sessions
            .insert(lane_id.clone(), session_ref.clone());
        if let Some(l) = self.lanes.get_mut(lane_id) {
            l.handle = Some(handle);
            l.session_ref = session_ref;
        }
    }

    /// Mark a seat lane busy on a new prompt run, updating its live `fence` and `TurnControl`.
    pub fn begin_turn(&mut self, lane_id: &LaneId, fence: Fence, control: TurnControl) {
        if let Some(l) = self.lanes.get_mut(lane_id) {
            l.fence = fence;
            l.busy = true;
            l.warm = false;
            l.turn_control = Some(control);
        }
    }

    /// Clear `busy` and `turn_control` when a turn finishes.
    pub fn finish_turn(&mut self, lane_id: &LaneId) {
        if let Some(l) = self.lanes.get_mut(lane_id) {
            l.busy = false;
            l.turn_control = None;
            l.waiting = false;
        }
    }

    pub fn set_waiting_if_fence(&mut self, lane_id: &LaneId, fence: &Fence, waiting: bool) {
        if let Some(l) = self.lanes.get_mut(lane_id)
            && &l.fence == fence
        {
            l.waiting = waiting;
        }
    }

    /// Clear `busy` and `turn_control` only when the lane's active fence matches `fence`, so an
    /// old replaced turn finishing late never clears a newer session's live state.
    pub fn finish_turn_if_fence(&mut self, lane_id: &LaneId, fence: &Fence) {
        if let Some(l) = self.lanes.get_mut(lane_id)
            && &l.fence == fence
        {
            l.busy = false;
            l.turn_control = None;
        }
    }

    /// Update the cached git HEAD state for a lane (computed outside the seat lock).
    pub fn update_lane_head(&mut self, lane_id: &LaneId, head: HeadState) {
        if let Some(l) = self.lanes.get_mut(lane_id) {
            l.last_head = Some(head);
        }
    }

    /// Remove a lane from active tracking (e.g. on `Release`).
    pub fn remove_lane(&mut self, lane_id: &LaneId) {
        self.lanes.remove(lane_id);
    }

    /// Record a completed turn summary on a seat lane (included in `StaleReport` if revoked later).
    pub fn record_completed_turn(
        &mut self,
        lane_id: &LaneId,
        run: RunId,
        summary: impl Into<String>,
    ) {
        if let Some(l) = self.lanes.get_mut(lane_id) {
            if l.fence.run == run {
                l.busy = false;
                l.turn_control = None;
            }
            l.completed_turns.push(StaleTurn {
                run,
                ended_at: now_ms(),
                summary: summary.into(),
            });
        }
    }

    /// Record a completed turn summary only if the lane belongs to the same epoch, clearing
    /// `busy` / `turn_control` only when the full [`Fence`] matches.
    pub fn record_completed_turn_for_fence(
        &mut self,
        lane_id: &LaneId,
        fence: &Fence,
        summary: impl Into<String>,
    ) {
        if let Some(l) = self.lanes.get_mut(lane_id) {
            if &l.fence == fence {
                l.busy = false;
                l.turn_control = None;
            }
            if l.fence.epoch == fence.epoch {
                l.completed_turns.push(StaleTurn {
                    run: fence.run.clone(),
                    ended_at: now_ms(),
                    summary: summary.into(),
                });
            }
        }
    }

    /// Invariant S3 gate: check whether this node may initiate a new turn / tool round right now.
    pub fn can_start_turn(
        &self,
        is_seat_lane: bool,
        fence_epoch: Option<Epoch>,
        now: Instant,
    ) -> Result<(), FenceError> {
        // A transport outage fences only seat authority. Task and one-shot lanes have no lease or
        // epoch, so they may keep producing into the local outbox and reconcile after reconnect.
        if !is_seat_lane {
            return Ok(());
        }
        if !self.connected {
            return Err(FenceError::Disconnected);
        }
        let Some(last) = self.last_ack else {
            return Err(FenceError::LeaseExpired {
                elapsed_ms: u64::from(self.lease_ms),
                lease_ms: self.lease_ms,
            });
        };
        let elapsed = now.saturating_duration_since(last);
        if elapsed >= self.lease_duration() {
            return Err(FenceError::LeaseExpired {
                elapsed_ms: elapsed.as_millis() as u64,
                lease_ms: self.lease_ms,
            });
        }
        if is_seat_lane {
            if self.awaiting_epoch {
                return Err(FenceError::Fenced);
            }
            let seat = self.seat.as_ref().ok_or(FenceError::NoSeat)?;
            let req_epoch = fence_epoch.ok_or(FenceError::NoSeat)?;
            if seat.epoch != req_epoch {
                return Err(FenceError::EpochMismatch {
                    local: seat.epoch,
                    requested: req_epoch,
                });
            }
            if self.lanes.values().any(|l| l.fenced) {
                return Err(FenceError::Fenced);
            }
        }
        Ok(())
    }

    /// Buffer an event locally when disconnected or fenced (never dropped silently until epoch changes).
    pub fn buffer_event(&mut self, frame: AgentEventFrame) {
        if self.buffered_events.len() >= MAX_BUFFERED_EVENTS
            && let Some(old) = self.buffered_events.pop_front()
        {
            self.lost
                .push((old.fence, old.seq, EventsLostReason::BufferFull));
        }
        self.buffered_events.push_back(frame);
    }

    /// Re-insert unsent events at the front of the local buffer in their original order
    /// (used when a flush or drain fails mid-disconnect so sequence order is preserved).
    pub fn requeue_buffered_events_front(&mut self, events: Vec<AgentEventFrame>) {
        for frame in events.into_iter().rev() {
            if self.buffered_events.len() >= MAX_BUFFERED_EVENTS
                && let Some(old) = self.buffered_events.pop_back()
            {
                self.lost
                    .push((old.fence, old.seq, EventsLostReason::BufferFull));
            }
            self.buffered_events.push_front(frame);
        }
    }

    /// Remove and return all buffered events in original order.
    pub fn take_buffered_events(&mut self) -> Vec<AgentEventFrame> {
        self.buffered_events.drain(..).collect()
    }

    /// Drain buffered events belonging to non-seat lanes (`fence.epoch == None`) in original order,
    /// leaving any seat-lane buffered events (`fence.epoch.is_some()`) untouched in the buffer.
    pub fn drain_non_seat_buffered_events(&mut self) -> Vec<AgentEventFrame> {
        let mut non_seat = Vec::new();
        let mut remaining = VecDeque::with_capacity(self.buffered_events.len());
        while let Some(ev) = self.buffered_events.pop_front() {
            if ev.fence.epoch.is_none() {
                non_seat.push(ev);
            } else {
                remaining.push_back(ev);
            }
        }
        self.buffered_events = remaining;
        non_seat
    }

    /// Check lease timer (Invariant S3). When `lease_ms` elapses without a `HeartbeatAck`:
    /// 1. Signals each active lane's `TurnControl` (`fence()`) and sends ACP `session/cancel`;
    /// 2. Flips each seat lane's permission policy to `Reject`;
    /// 3. For **busy** lanes without an attached `TurnControl`, buffers a synthetic
    ///    `AgentEvent::TurnEnded { stop_reason: StopReason::Fenced }` locally (idle lanes are
    ///    marked `fenced` without synthesizing a bogus `TurnEnded`; when a `TurnControl` is
    ///    attached, the turn task itself emits `TurnEnded { Fenced }` on its unified seq stream).
    ///
    /// Never spawns git subprocesses while holding the seat lock.
    /// Returns the list of lanes that were newly fenced on this tick.
    pub fn check_lease(&mut self, now: Instant) -> Vec<LaneId> {
        let Some(last) = self.last_ack else {
            return vec![];
        };
        if now.saturating_duration_since(last) < self.lease_duration() {
            return vec![];
        }
        let mut newly_fenced = Vec::new();
        let mut fenced_frames = Vec::new();
        for (lane_id, lane) in &mut self.lanes {
            if lane.fenced {
                continue;
            }
            let was_busy = lane.busy;
            lane.fenced = true;
            lane.busy = false;
            // Reject all subsequent request_permission prompts immediately (§5 step 2).
            lane.permission_policy.set(PermissionPolicy::Reject);
            // Signal supervisor / turn task so it stops retries and reports StopReason::Fenced.
            let has_turn_task = if let Some(ctrl) = &lane.turn_control {
                ctrl.fence();
                true
            } else {
                false
            };
            // Send ACP session/cancel to stop in-flight work (§5 step 1).
            if let Some(h) = &lane.handle {
                let _ = h.cancel();
            }
            if !has_turn_task && was_busy {
                fenced_frames.push(AgentEventFrame {
                    fence: lane.fence.clone(),
                    seq: 0,
                    ts: now_ms(),
                    event: AgentEvent::TurnEnded {
                        stop_reason: StopReason::Fenced,
                        snapshot: None,
                        head: lane.last_head.clone(),
                        changed_during_review: vec![],
                    },
                });
            }
            newly_fenced.push(lane_id.clone());
        }
        for mut frame in fenced_frames {
            self.stamp(&mut frame);
            self.buffer_event(frame);
        }
        newly_fenced
    }

    /// Explicitly revoke all seat lanes with `epoch <= revoked_epoch` (`NodeCmd::SeatRevoke { epoch }`),
    /// cancelling active seat sessions, preserving `session_ref`s, discarding live buffered writes,
    /// and returning `(stale_reports, git_targets)`.
    ///
    /// Does NOT run git subprocesses while holding the seat lock; callers should hydrate
    /// `unpushed`/`local_only` via [`populate_stale_git_info_async`] after dropping the lock.
    pub fn revoke_epoch(
        &mut self,
        revoked_epoch: Epoch,
    ) -> (Vec<StaleReport>, Vec<(LaneId, PathBuf)>) {
        self.awaiting_epoch = false;
        let (reports, git_targets) = self.collect_stale_reports(revoked_epoch);
        // Stop old seat lanes (`epoch <= revoked_epoch`) and keep their `session_ref` for return.
        let to_remove: Vec<LaneId> = self
            .lanes
            .iter()
            .filter(|(_, l)| l.fence.epoch.is_some_and(|ep| ep <= revoked_epoch))
            .map(|(id, _)| id.clone())
            .collect();
        for lane_id in to_remove {
            if let Some(lane) = self.lanes.remove(&lane_id) {
                lane.permission_policy.set(PermissionPolicy::Reject);
                if let Some(ctrl) = &lane.turn_control {
                    ctrl.fence();
                }
                if let Some(h) = &lane.handle {
                    let _ = h.cancel();
                }
                self.preserved_sessions.insert(lane_id, lane.session_ref);
            }
        }
        // Old-epoch live writes must NEVER be applied to hub lanes (Invariant S2 / S9).
        self.buffered_events
            .retain(|ev| !ev.fence.epoch.is_some_and(|ep| ep <= revoked_epoch));
        if self.seat.as_ref().is_some_and(|s| s.epoch <= revoked_epoch) {
            self.seat = None;
        }
        self.epoch_seen = Some(
            self.epoch_seen
                .map_or(revoked_epoch, |prev| prev.max(revoked_epoch)),
        );
        (reports, git_targets)
    }

    /// Handle `HubToNode::HeartbeatAck { ts, epoch }`.
    ///
    /// If the hub epoch did not advance, refreshes the lease, clears any local fencing (e.g. from a
    /// delayed ack > `lease_ms` or an `AwaitingEpoch` reconnect), restores each lane's normal
    /// permission policy, and drains buffered events for delivery.
    pub fn on_heartbeat_ack(&mut self, hub_epoch: Epoch, now: Instant) -> AckOutcome {
        self.awaiting_epoch = false;
        self.connected = true;
        self.last_ack = Some(now);
        let prev_epoch = self.seat.as_ref().map(|s| s.epoch).or(self.epoch_seen);
        if let Some(old_epoch) = prev_epoch
            && hub_epoch > old_epoch
        {
            let (stale_reports, git_targets) = self.revoke_epoch(old_epoch);
            self.epoch_seen = Some(hub_epoch);
            let buffered_events = self.drain_non_seat_buffered_events();
            return AckOutcome::EpochRevoked {
                old_epoch,
                new_epoch: hub_epoch,
                stale_reports,
                git_targets,
                buffered_events,
            };
        }
        self.epoch_seen = Some(self.epoch_seen.map_or(hub_epoch, |p| p.max(hub_epoch)));
        let mut unfenced_lanes = Vec::new();
        for (lane_id, lane) in &mut self.lanes {
            if lane.fenced {
                lane.fenced = false;
                lane.permission_policy.set(lane.normal_policy);
                unfenced_lanes.push(lane_id.clone());
            }
        }
        let buffered_events = self.buffered_events.drain(..).collect();
        AckOutcome::LeaseRenewed {
            unfenced_lanes,
            buffered_events,
        }
    }

    /// Handle reconnect after receiving `NodeWelcome` (seat-state-machine.md §5).
    ///
    /// Pass `hub_epoch = None` when `NodeWelcome.seat` is `None` and the hub did not include a
    /// global epoch; if this node had prior seat state, it stays fenced in
    /// [`ReconnectOutcome::AwaitingEpoch`] until the first `HeartbeatAck { epoch }` confirms
    /// whether the epoch stayed the same or advanced.
    pub fn on_reconnect(
        &mut self,
        lease_ms: u32,
        hub_epoch: Option<Epoch>,
        new_seat: Option<SeatGrant>,
        now: Instant,
    ) -> ReconnectOutcome {
        self.lease_ms = lease_ms;
        self.connected = true;
        self.last_ack = Some(now);
        self.awaiting_epoch = false;

        let prev_epoch = self.seat.as_ref().map(|s| s.epoch).or(self.epoch_seen);
        let resolved_epoch = hub_epoch.or_else(|| new_seat.as_ref().map(|s| s.epoch));

        match (prev_epoch, resolved_epoch) {
            (Some(_), None) => {
                // Prior seat existed, but Welcome had no epoch: keep seat lanes fenced & policy
                // Reject until the first HeartbeatAck reveals the authoritative hub epoch, while
                // flushing any buffered non-seat events (`fence.epoch == None`).
                self.awaiting_epoch = true;
                for lane in self.lanes.values_mut() {
                    lane.fenced = true;
                    lane.permission_policy.set(PermissionPolicy::Reject);
                }
                let buffered_events = self.drain_non_seat_buffered_events();
                ReconnectOutcome::AwaitingEpoch { buffered_events }
            }
            (Some(old_epoch), Some(h_epoch)) if h_epoch > old_epoch => {
                // Hub moved the seat away while we were offline: discard stale seat writes, emit
                // StaleReport, and flush surviving non-seat buffered events (`fence.epoch == None`).
                let (stale_reports, git_targets) = self.revoke_epoch(old_epoch);
                self.epoch_seen = Some(h_epoch);
                self.seat = new_seat;
                let preserved_sessions = self
                    .preserved_sessions
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                let buffered_events = self.drain_non_seat_buffered_events();
                ReconnectOutcome::EpochChanged {
                    old_epoch,
                    new_epoch: h_epoch,
                    stale_reports,
                    git_targets,
                    preserved_sessions,
                    buffered_events,
                }
            }
            (Some(old_epoch), Some(h_epoch)) => {
                // Epoch unchanged: flush locally buffered events and clear local fence flags.
                let mut fenced_lanes = Vec::new();
                for (lane_id, lane) in &mut self.lanes {
                    if lane.fenced {
                        lane.fenced = false;
                        lane.permission_policy.set(lane.normal_policy);
                        fenced_lanes.push(lane_id.clone());
                    }
                }
                if let Some(s) = new_seat {
                    self.seat = Some(s);
                }
                self.epoch_seen = Some(old_epoch.max(h_epoch));
                let buffered_events = self.buffered_events.drain(..).collect();
                ReconnectOutcome::SameEpoch {
                    buffered_events,
                    fenced_lanes,
                }
            }
            (None, Some(h_epoch)) => {
                self.epoch_seen = Some(h_epoch);
                self.seat = new_seat;
                let buffered_events = self.drain_non_seat_buffered_events();
                ReconnectOutcome::Fresh { buffered_events }
            }
            (None, None) => {
                self.seat = new_seat;
                let buffered_events = self.drain_non_seat_buffered_events();
                ReconnectOutcome::Fresh { buffered_events }
            }
        }
    }

    fn collect_stale_reports(
        &self,
        revoked_epoch: Epoch,
    ) -> (Vec<StaleReport>, Vec<(LaneId, PathBuf)>) {
        let mut reports = Vec::new();
        let mut git_targets = Vec::new();
        for (lane_id, l) in &self.lanes {
            let Some(ep) = l.fence.epoch else {
                continue;
            };
            if ep > revoked_epoch {
                continue;
            }
            if let Some(repo) = &l.repo_path {
                git_targets.push((lane_id.clone(), repo.clone()));
            }
            reports.push(StaleReport {
                epoch: ep,
                lane: lane_id.clone(),
                turns: l.completed_turns.clone(),
                unpushed: vec![],
                local_only: vec![],
            });
        }
        (reports, git_targets)
    }
}

/// Populate `unpushed` and `local_only` on revoked [`StaleReport`]s outside the seat mutex.
pub fn populate_stale_git_info(reports: &mut [StaleReport], targets: &[(LaneId, PathBuf)]) {
    let by_lane: HashMap<&LaneId, &PathBuf> = targets.iter().map(|(l, p)| (l, p)).collect();
    for report in reports {
        if let Some(repo) = by_lane.get(&report.lane) {
            if let Some(head) = inspect_head_state(repo)
                && (head.ahead > 0 || !head.dirty.is_empty())
            {
                report.unpushed.push(head);
            }
            report.local_only = list_local_only_files(repo);
        }
    }
}

/// Async (`spawn_blocking`) helper to populate git state on [`StaleReport`]s outside the seat lock.
pub async fn populate_stale_git_info_async(
    mut reports: Vec<StaleReport>,
    targets: Vec<(LaneId, PathBuf)>,
) -> Vec<StaleReport> {
    if targets.is_empty() {
        return reports;
    }
    tokio::task::spawn_blocking(move || {
        populate_stale_git_info(&mut reports, &targets);
        reports
    })
    .await
    .unwrap_or_default()
}

/// Inputs for deterministic code-assembled handoff text (12 §1, `seat-state-machine.md` §5).
#[derive(Debug, Clone, Default)]
pub struct HandoffContextInput {
    pub reason: String,
    pub rules_summary: Option<String>,
    pub progress: Option<ProgressView>,
    pub branch: Option<String>,
    pub base_commit: Option<String>,
    pub head_commit: Option<String>,
    pub unpushed: Vec<HeadState>,
    pub local_only: Vec<String>,
    pub pending_todos: Vec<String>,
    pub max_bytes: usize,
}

/// Deterministically assemble a budgeted handoff context string (never asks a model to summarize).
pub fn build_handoff_text(input: &HandoffContextInput) -> String {
    let budget = if input.max_bytes == 0 {
        8 * 1024
    } else {
        input.max_bytes
    };
    let mut sections = Vec::new();
    sections.push(format!("# Seat Handoff ({})", input.reason));

    if let Some(rules) = input
        .rules_summary
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        sections.push(format!("## Long-term Rules\n{}", rules.trim()));
    }

    if let Some(p) = &input.progress {
        sections.push(format!(
            "## Progress (v{})\n- Goal: {}\n- Done: {}\n- Next: {}\n- Constraints: {}",
            p.version, p.goal, p.done, p.next, p.constraints
        ));
    }

    if input.branch.is_some() || input.base_commit.is_some() || input.head_commit.is_some() {
        let br = input.branch.as_deref().unwrap_or("(detached)");
        let range = match (&input.base_commit, &input.head_commit) {
            (Some(b), Some(h)) => format!("{b}..{h}"),
            (Some(b), None) => format!("{b}..HEAD"),
            (None, Some(h)) => h.clone(),
            (None, None) => "HEAD".to_string(),
        };
        sections.push(format!("## Git State\n- Branch: {br}\n- Range: {range}"));
    }

    if !input.unpushed.is_empty() {
        let mut lines = vec!["## Unpushed Changes (not reachable from remote)".to_string()];
        for h in &input.unpushed {
            lines.push(format!(
                "- {} (branch={:?}, commit={}, ahead={}, dirty={:?})",
                h.repo, h.branch, h.commit, h.ahead, h.dirty
            ));
        }
        sections.push(lines.join("\n"));
    }

    if !input.local_only.is_empty() {
        let mut lines = vec!["## Local-Only Files (Waiting on Preferred Node / Mac)".to_string()];
        for f in &input.local_only {
            lines.push(format!("- {f}"));
        }
        sections.push(lines.join("\n"));
    }

    if !input.pending_todos.is_empty() {
        let mut lines = vec!["## Remaining Todos".to_string()];
        for t in &input.pending_todos {
            lines.push(format!("- {t}"));
        }
        sections.push(lines.join("\n"));
    }

    let joined = sections.join("\n\n");
    if joined.len() <= budget {
        return joined;
    }
    let mut end = budget.saturating_sub(24);
    while end > 0 && !joined.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n\n[truncated to budget]", &joined[..end])
}

fn now_ms() -> TsMs {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as TsMs)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ut_protocol::api::types::{AgentId, AgentSlot, AgentSpec, HandoffId};

    fn sample_grant(epoch: Epoch) -> SeatGrant {
        SeatGrant {
            epoch,
            slot: AgentSlot::Primary,
            agent: AgentSpec {
                agent: AgentId("agy".into()),
                model: None,
                thinking: None,
            },
            handoff: HandoffId(format!("ho-{epoch}")),
        }
    }

    #[test]
    fn lease_expiry_fences_and_refuses_new_turns_invariant_s3() {
        let t0 = Instant::now();
        let mut ctrl = SeatController::new(45_000);
        ctrl.grant_seat(sample_grant(1), t0);

        let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);
        ctrl.register_lane(ActiveSeatLane {
            fence: Fence {
                lane: LaneId("console:main".into()),
                run: RunId("run-1".into()),
                attempt: 1,
                epoch: Some(1),
            },
            session_ref: "sid-mac-1".into(),
            busy: true,
            warm: false,
            waiting: false,
            handle: None,
            permission_policy: policy.clone(),
            normal_policy: PermissionPolicy::AutoAllowAlways,
            turn_control: None,
            repo_path: None,
            last_head: None,
            completed_turns: vec![],
            fenced: false,
        });

        assert!(
            ctrl.can_start_turn(true, Some(1), t0 + Duration::from_secs(44))
                .is_ok()
        );

        // At 45s without HeartbeatAck, lease expires!
        let t_exp = t0 + Duration::from_secs(45);
        assert!(matches!(
            ctrl.can_start_turn(true, Some(1), t_exp),
            Err(FenceError::LeaseExpired { .. })
        ));
        let fenced = ctrl.check_lease(t_exp);
        assert_eq!(fenced, vec![LaneId("console:main".into())]);
        assert_eq!(policy.get(), PermissionPolicy::Reject);
        assert_eq!(ctrl.buffered_event_count(), 1);

        // Delayed HeartbeatAck with SAME epoch unfences the lane and returns buffered events.
        let t_late = t_exp + Duration::from_secs(2);
        match ctrl.on_heartbeat_ack(1, t_late) {
            AckOutcome::LeaseRenewed {
                unfenced_lanes,
                buffered_events,
            } => {
                assert_eq!(unfenced_lanes, vec![LaneId("console:main".into())]);
                assert_eq!(buffered_events.len(), 1);
                assert!(matches!(
                    buffered_events[0].event,
                    AgentEvent::TurnEnded {
                        stop_reason: StopReason::Fenced,
                        ..
                    }
                ));
            }
            other => panic!("expected LeaseRenewed unfencing: {other:?}"),
        }
        assert_eq!(policy.get(), PermissionPolicy::AutoAllowAlways);
        assert!(ctrl.can_start_turn(true, Some(1), t_late).is_ok());
    }

    #[test]
    fn reconnect_same_epoch_flushes_whereas_newer_epoch_emits_stale_report_only() {
        let t0 = Instant::now();
        let mut ctrl = SeatController::new(45_000);
        ctrl.grant_seat(sample_grant(2), t0);

        let policy = SharedPermissionPolicy::new(PermissionPolicy::AutoAllowAlways);
        ctrl.register_lane(ActiveSeatLane {
            fence: Fence {
                lane: LaneId("console:main".into()),
                run: RunId("run-2".into()),
                attempt: 1,
                epoch: Some(2),
            },
            session_ref: "sid-mac-2".into(),
            busy: true,
            warm: false,
            waiting: false,
            handle: None,
            permission_policy: policy.clone(),
            normal_policy: PermissionPolicy::AutoAllowAlways,
            turn_control: None,
            repo_path: None,
            last_head: None,
            completed_turns: vec![],
            fenced: false,
        });
        ctrl.record_completed_turn(
            &LaneId("console:main".into()),
            RunId("run-2".into()),
            "did X",
        );

        // Short disconnect while lane is IDLE (busy == false): check_lease fences the lane
        // without synthesizing a bogus TurnEnded { Fenced }!
        let t1 = t0 + Duration::from_secs(46);
        let newly_fenced = ctrl.check_lease(t1);
        assert_eq!(newly_fenced, vec![LaneId("console:main".into())]);
        assert_eq!(
            ctrl.buffered_event_count(),
            0,
            "idle lane lease expiry must NOT synthesize TurnEnded{{Fenced}}"
        );
        match ctrl.on_reconnect(
            45_000,
            Some(2),
            Some(sample_grant(2)),
            t1 + Duration::from_secs(1),
        ) {
            ReconnectOutcome::SameEpoch {
                buffered_events,
                fenced_lanes,
            } => {
                assert!(buffered_events.is_empty());
                assert_eq!(fenced_lanes, vec![LaneId("console:main".into())]);
                assert_eq!(policy.get(), PermissionPolicy::AutoAllowAlways);
            }
            other => panic!("expected SameEpoch: {other:?}"),
        }

        // Reconnect with `seat: None` and unknown epoch stays fenced (`AwaitingEpoch`) until HeartbeatAck.
        let t2 = t1 + Duration::from_secs(60);
        ctrl.check_lease(t2);
        assert_eq!(
            ctrl.on_reconnect(45_000, None, None, t2 + Duration::from_secs(2)),
            ReconnectOutcome::AwaitingEpoch {
                buffered_events: vec![]
            }
        );
        assert_eq!(policy.get(), PermissionPolicy::Reject);
        assert_eq!(ctrl.epoch_seen(), Some(2), "epoch_seen must never regress");
        assert!(matches!(
            ctrl.can_start_turn(true, Some(2), t2 + Duration::from_secs(3)),
            Err(FenceError::Fenced)
        ));

        // First HeartbeatAck reveals hub moved seat to epoch 3 -> revokes & emits StaleReport.
        match ctrl.on_heartbeat_ack(3, t2 + Duration::from_secs(5)) {
            AckOutcome::EpochRevoked {
                old_epoch,
                new_epoch,
                stale_reports,
                ..
            } => {
                assert_eq!(old_epoch, 2);
                assert_eq!(new_epoch, 3);
                assert_eq!(stale_reports.len(), 1);
                assert_eq!(stale_reports[0].turns.len(), 1);
                assert_eq!(stale_reports[0].turns[0].summary, "did X");
                assert_eq!(ctrl.buffered_event_count(), 0);
                assert_eq!(
                    ctrl.preserved_session_ref(&LaneId("console:main".into())),
                    Some("sid-mac-2")
                );
            }
            other => panic!("expected EpochRevoked: {other:?}"),
        }
    }

    #[test]
    fn handoff_text_includes_progress_git_unpushed_and_respects_budget() {
        let text = build_handoff_text(&HandoffContextInput {
            reason: "primary_down".into(),
            rules_summary: Some("be concise".into()),
            progress: Some(ProgressView {
                lane: LaneId("console:main".into()),
                version: 3,
                goal: "ship S1".into(),
                done: "PR 1-2".into(),
                next: "PR 3".into(),
                constraints: "no unsafe".into(),
                updated_at: 1000,
                updated_by: None,
            }),
            branch: Some("s1/node".into()),
            base_commit: Some("aaa".into()),
            head_commit: Some("bbb".into()),
            unpushed: vec![],
            local_only: vec!["notes.local".into()],
            pending_todos: vec!["run tests".into()],
            max_bytes: 2048,
        });
        assert!(text.contains("ship S1"));
        assert!(text.contains("aaa..bbb"));
        assert!(text.contains("notes.local"));
        assert!(text.contains("run tests"));
    }

    fn make_event(lane: &str, epoch: Option<Epoch>, seq: u64) -> AgentEventFrame {
        AgentEventFrame {
            fence: Fence {
                lane: LaneId(lane.into()),
                run: RunId(format!("run-{lane}")),
                attempt: 1,
                epoch,
            },
            seq,
            ts: seq as i64,
            event: AgentEvent::MessageChunk {
                item: "m1".into(),
                text: format!("ev-{seq}"),
            },
        }
    }

    #[test]
    fn awaiting_epoch_fences_seat_turns_even_without_registered_lanes() {
        let t0 = Instant::now();
        let mut ctrl = SeatController::new(45_000);
        ctrl.grant_seat(sample_grant(4), t0);
        ctrl.on_disconnect();
        // Old hub: Welcome without an epoch and without a seat. No seat lane is registered.
        assert!(matches!(
            ctrl.on_reconnect(45_000, None, None, t0),
            ReconnectOutcome::AwaitingEpoch { .. }
        ));
        assert!(ctrl.awaiting_epoch());
        assert_eq!(
            ctrl.can_start_turn(true, Some(4), t0),
            Err(FenceError::Fenced)
        );
        // Non-seat lanes are not held back.
        assert_eq!(ctrl.can_start_turn(false, None, t0), Ok(()));
        let _ = ctrl.on_heartbeat_ack(4, t0);
        assert!(!ctrl.awaiting_epoch());
        assert_eq!(ctrl.can_start_turn(true, Some(4), t0), Ok(()));
    }

    #[test]
    fn events_are_numbered_per_run_and_attempt_from_one() {
        let mut ctrl = SeatController::new(45_000);
        let mut stamped = |run: &str, attempt: u32| {
            let mut ev = make_event("task:1", None, 999);
            ev.fence.run = RunId(run.into());
            ev.fence.attempt = attempt;
            ctrl.stamp(&mut ev);
            ev.seq
        };
        assert_eq!(stamped("r1", 1), 1);
        assert_eq!(stamped("r1", 1), 2);
        assert_eq!(stamped("r2", 1), 1);
        assert_eq!(stamped("r1", 2), 1, "a new attempt restarts at 1");
        assert_eq!(stamped("r1", 2), 2);
    }

    /// Wiring ② F1: a full counter table drops the least recently used counter, never a busy run's,
    /// and a run's counter goes with its `TurnEnded`.
    #[test]
    fn seq_counters_evict_lru_and_end_with_the_turn() {
        let mut ctrl = SeatController::new(45_000);
        let stamp = |ctrl: &mut SeatController, run: &str, event: AgentEvent| {
            let mut ev = make_event("task:1", None, 0);
            ev.fence.run = RunId(run.into());
            ev.event = event;
            ctrl.stamp(&mut ev);
            ev.seq
        };
        let chunk = || AgentEvent::MessageChunk {
            item: "m".into(),
            text: "x".into(),
        };
        assert_eq!(stamp(&mut ctrl, "busy", chunk()), 1);
        for i in 0..MAX_SEQ_COUNTERS {
            stamp(&mut ctrl, &format!("old{i}"), chunk());
            if i % 512 == 0 {
                // The busy run keeps emitting, so it is never the oldest.
                stamp(&mut ctrl, "busy", chunk());
            }
        }
        let next = stamp(&mut ctrl, "busy", chunk());
        assert!(next > 2, "busy run kept its counter (got {next})");
        let end = AgentEvent::TurnEnded {
            stop_reason: StopReason::EndTurn,
            snapshot: None,
            head: None,
            changed_during_review: vec![],
        };
        assert_eq!(stamp(&mut ctrl, "busy", end), next + 1);
        assert!(!ctrl.next_seq.keys().any(|(r, _)| r.0 == "busy"));
    }

    /// Wiring ② M2: an event the full buffer drops is remembered as lost, not silently gone.
    #[test]
    fn a_full_buffer_reports_what_it_drops() {
        let mut ctrl = SeatController::new(45_000);
        for seq in 1..=(MAX_BUFFERED_EVENTS as u64 + 2) {
            ctrl.buffer_event(make_event("task:1", None, seq));
        }
        let lost: Vec<u64> = ctrl.take_lost().into_iter().map(|(_, s, _)| s).collect();
        assert_eq!(lost, vec![1, 2]);
        assert!(ctrl.take_lost().is_empty());
    }

    #[test]
    fn non_seat_buffered_events_flushed_on_fresh_epoch_changed_awaiting_and_revoked() {
        let t0 = Instant::now();

        // 1. Fresh reconnect (node never held a seat): non-seat buffered events must drain.
        let mut fresh_ctrl = SeatController::new(45_000);
        fresh_ctrl.buffer_event(make_event("task:1", None, 1));
        fresh_ctrl.buffer_event(make_event("task:1", None, 2));
        match fresh_ctrl.on_reconnect(45_000, None, None, t0) {
            ReconnectOutcome::Fresh { buffered_events } => {
                let seqs: Vec<u64> = buffered_events.iter().map(|e| e.seq).collect();
                assert_eq!(seqs, vec![1, 2]);
            }
            other => panic!("expected Fresh: {other:?}"),
        }
        assert_eq!(fresh_ctrl.buffered_event_count(), 0);

        // 2. AwaitingEpoch: non-seat events drain immediately while seat events stay buffered;
        //    then HeartbeatAck(EpochRevoked) discards stale seat events and drains new non-seat events.
        let mut ctrl = SeatController::new(45_000);
        ctrl.grant_seat(sample_grant(1), t0);
        ctrl.on_disconnect();
        ctrl.buffer_event(make_event("console:main", Some(1), 10));
        ctrl.buffer_event(make_event("patrol:1", None, 1));
        ctrl.buffer_event(make_event("patrol:1", None, 2));

        match ctrl.on_reconnect(45_000, None, None, t0 + Duration::from_secs(5)) {
            ReconnectOutcome::AwaitingEpoch { buffered_events } => {
                let seqs: Vec<u64> = buffered_events.iter().map(|e| e.seq).collect();
                assert_eq!(seqs, vec![1, 2]);
            }
            other => panic!("expected AwaitingEpoch: {other:?}"),
        }
        // Seat event must still be buffered awaiting epoch confirmation.
        assert_eq!(ctrl.buffered_event_count(), 1);

        // Buffer another non-seat event (e.g. lease expired before HeartbeatAck arrived).
        ctrl.buffer_event(make_event("patrol:1", None, 3));
        match ctrl.on_heartbeat_ack(2, t0 + Duration::from_secs(6)) {
            AckOutcome::EpochRevoked {
                old_epoch,
                new_epoch,
                buffered_events,
                ..
            } => {
                assert_eq!(old_epoch, 1);
                assert_eq!(new_epoch, 2);
                let seqs: Vec<u64> = buffered_events.iter().map(|e| e.seq).collect();
                assert_eq!(seqs, vec![3]);
            }
            other => panic!("expected EpochRevoked: {other:?}"),
        }
        assert_eq!(ctrl.buffered_event_count(), 0);

        // 3. EpochChanged on reconnect: discards old-epoch seat events and drains non-seat events.
        ctrl.on_disconnect();
        ctrl.buffer_event(make_event("console:main", Some(2), 20));
        ctrl.buffer_event(make_event("review:1", None, 5));
        ctrl.buffer_event(make_event("review:1", None, 6));
        match ctrl.on_reconnect(45_000, Some(3), None, t0 + Duration::from_secs(10)) {
            ReconnectOutcome::EpochChanged {
                old_epoch,
                new_epoch,
                buffered_events,
                ..
            } => {
                assert_eq!(old_epoch, 2);
                assert_eq!(new_epoch, 3);
                let seqs: Vec<u64> = buffered_events.iter().map(|e| e.seq).collect();
                assert_eq!(seqs, vec![5, 6]);
            }
            other => panic!("expected EpochChanged: {other:?}"),
        }
        assert_eq!(ctrl.buffered_event_count(), 0);
    }
}
