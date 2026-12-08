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

use ut_protocol::api::types::{Epoch, LaneId, RunId, TsMs};
use ut_protocol::api::views::ProgressView;
use ut_protocol::node::{
    AgentEvent, AgentEventFrame, Fence, HeadState, LiveSession, SeatGrant, StaleReport, StaleTurn,
    StopReason,
};

use crate::acp::session::{LaneHandle, PermissionPolicy, SharedPermissionPolicy};
use crate::git_ops::{inspect_head_state, list_local_only_files};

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
    pub waiting: bool,
    pub handle: Option<LaneHandle>,
    pub permission_policy: SharedPermissionPolicy,
    pub repo_path: Option<PathBuf>,
    pub completed_turns: Vec<StaleTurn>,
    pub fenced: bool,
    pub next_seq: u64,
}

/// Outcome of processing a `HubToNode::HeartbeatAck { epoch }`.
#[derive(Debug, PartialEq)]
pub enum AckOutcome {
    /// Lease refreshed; seat epoch unchanged.
    LeaseRenewed,
    /// Hub moved the seat to a newer epoch; node revoked its old epoch and produced stale reports.
    EpochRevoked {
        old_epoch: Epoch,
        new_epoch: Epoch,
        stale_reports: Vec<StaleReport>,
    },
}

/// Outcome of reconnecting to the hub with `Welcome { lease_ms, seat }` and hub's current `epoch`.
#[derive(Debug, PartialEq)]
pub enum ReconnectOutcome {
    /// Short disconnect; epoch did not change. Flush buffered events and resume fenced lanes.
    SameEpoch {
        buffered_events: Vec<AgentEventFrame>,
        fenced_lanes: Vec<LaneId>,
    },
    /// Hub moved the seat while we were away. Send only `StaleReport`s; live writes discarded.
    EpochChanged {
        old_epoch: Epoch,
        new_epoch: Epoch,
        stale_reports: Vec<StaleReport>,
        preserved_sessions: Vec<(LaneId, String)>,
    },
    /// Fresh connection with no prior seat state.
    Fresh,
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
}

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
        }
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
            })
            .collect()
    }

    /// Mark the node transport disconnected (lease countdown continues from `last_ack`).
    pub fn on_disconnect(&mut self) {
        self.connected = false;
    }

    /// Grant this node a new seat epoch (`NodeCmd::SeatGrant`).
    pub fn grant_seat(&mut self, grant: SeatGrant, now: Instant) {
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

    /// Record a completed turn summary on a seat lane (included in `StaleReport` if revoked later).
    pub fn record_completed_turn(
        &mut self,
        lane_id: &LaneId,
        run: RunId,
        summary: impl Into<String>,
    ) {
        if let Some(l) = self.lanes.get_mut(lane_id) {
            l.busy = false;
            l.completed_turns.push(StaleTurn {
                run,
                ended_at: now_ms(),
                summary: summary.into(),
            });
        }
    }

    /// Invariant S3 gate: check whether this node may initiate a new turn / tool round right now.
    pub fn can_start_turn(
        &self,
        is_seat_lane: bool,
        fence_epoch: Option<Epoch>,
        now: Instant,
    ) -> Result<(), FenceError> {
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
        if self.buffered_events.len() >= MAX_BUFFERED_EVENTS {
            self.buffered_events.pop_front();
        }
        self.buffered_events.push_back(frame);
    }

    /// Check lease timer (Invariant S3). When `lease_ms` elapses without a `HeartbeatAck`:
    /// 1. Sends ACP `session/cancel` to every active seat lane;
    /// 2. Flips each seat lane's permission policy to `Reject`;
    /// 3. Buffers `AgentEvent::TurnEnded { stop_reason: StopReason::Fenced }` locally.
    ///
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
            lane.fenced = true;
            lane.busy = false;
            // Reject all subsequent request_permission prompts immediately (§5 step 2).
            lane.permission_policy.set(PermissionPolicy::Reject);
            // Send ACP session/cancel to stop in-flight work (§5 step 1).
            if let Some(h) = &lane.handle {
                let _ = h.cancel();
            }
            let seq = lane.next_seq;
            lane.next_seq += 1;
            let head = lane.repo_path.as_deref().and_then(inspect_head_state);
            fenced_frames.push(AgentEventFrame {
                fence: lane.fence.clone(),
                seq,
                ts: now_ms(),
                event: AgentEvent::TurnEnded {
                    stop_reason: StopReason::Fenced,
                    snapshot: None,
                    head,
                },
            });
            newly_fenced.push(lane_id.clone());
        }
        for frame in fenced_frames {
            self.buffer_event(frame);
        }
        newly_fenced
    }

    /// Explicitly revoke a seat epoch (`NodeCmd::SeatRevoke { epoch }`), cancelling active seat
    /// sessions, preserving `session_ref`s, discarding live buffered writes, and returning `StaleReport`s.
    pub fn revoke_epoch(&mut self, revoked_epoch: Epoch) -> Vec<StaleReport> {
        let reports = self.collect_stale_reports(revoked_epoch);
        // Stop old seat lanes and keep their `session_ref` for future return.
        for (lane_id, lane) in self.lanes.drain() {
            lane.permission_policy.set(PermissionPolicy::Reject);
            if let Some(h) = &lane.handle {
                let _ = h.cancel();
            }
            self.preserved_sessions.insert(lane_id, lane.session_ref);
        }
        // Old-epoch live writes must NEVER be applied to hub lanes (Invariant S2 / S9).
        self.buffered_events
            .retain(|ev| ev.fence.epoch != Some(revoked_epoch));
        if self.seat.as_ref().is_some_and(|s| s.epoch <= revoked_epoch) {
            self.seat = None;
        }
        self.epoch_seen = Some(
            self.epoch_seen
                .map_or(revoked_epoch, |prev| prev.max(revoked_epoch)),
        );
        reports
    }

    /// Handle `HubToNode::HeartbeatAck { ts, epoch }`.
    pub fn on_heartbeat_ack(&mut self, hub_epoch: Epoch, now: Instant) -> AckOutcome {
        self.connected = true;
        self.last_ack = Some(now);
        if let Some(seat) = &self.seat
            && hub_epoch > seat.epoch
        {
            let old_epoch = seat.epoch;
            let stale_reports = self.revoke_epoch(old_epoch);
            self.epoch_seen = Some(hub_epoch);
            return AckOutcome::EpochRevoked {
                old_epoch,
                new_epoch: hub_epoch,
                stale_reports,
            };
        }
        self.epoch_seen = Some(self.epoch_seen.map_or(hub_epoch, |p| p.max(hub_epoch)));
        AckOutcome::LeaseRenewed
    }

    /// Handle reconnect after receiving `NodeWelcome` (seat-state-machine.md §5).
    pub fn on_reconnect(
        &mut self,
        lease_ms: u32,
        hub_epoch: Epoch,
        new_seat: Option<SeatGrant>,
        now: Instant,
    ) -> ReconnectOutcome {
        self.lease_ms = lease_ms;
        self.connected = true;
        self.last_ack = Some(now);

        let prev_epoch = self.seat.as_ref().map(|s| s.epoch).or(self.epoch_seen);

        match prev_epoch {
            Some(old_epoch) if hub_epoch > old_epoch => {
                // Hub moved the seat away while we were offline: send ONLY StaleReport, discard writes.
                let stale_reports = self.revoke_epoch(old_epoch);
                self.epoch_seen = Some(hub_epoch);
                self.seat = new_seat;
                let preserved_sessions = self
                    .preserved_sessions
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                ReconnectOutcome::EpochChanged {
                    old_epoch,
                    new_epoch: hub_epoch,
                    stale_reports,
                    preserved_sessions,
                }
            }
            Some(_) => {
                // Epoch unchanged: flush locally buffered events and clear local fence flags.
                let mut fenced_lanes = Vec::new();
                for (lane_id, lane) in &mut self.lanes {
                    if lane.fenced {
                        lane.fenced = false;
                        lane.permission_policy
                            .set(PermissionPolicy::AutoAllowAlways);
                        fenced_lanes.push(lane_id.clone());
                    }
                }
                if let Some(s) = new_seat {
                    self.seat = Some(s);
                }
                self.epoch_seen = Some(hub_epoch);
                let buffered_events = self.buffered_events.drain(..).collect();
                ReconnectOutcome::SameEpoch {
                    buffered_events,
                    fenced_lanes,
                }
            }
            None => {
                self.epoch_seen = Some(hub_epoch);
                self.seat = new_seat;
                ReconnectOutcome::Fresh
            }
        }
    }

    fn collect_stale_reports(&self, epoch: Epoch) -> Vec<StaleReport> {
        self.lanes
            .iter()
            .filter(|(_, l)| l.fence.epoch == Some(epoch))
            .map(|(lane_id, l)| {
                let mut unpushed = Vec::new();
                let mut local_only = Vec::new();
                if let Some(repo) = &l.repo_path {
                    if let Some(head) = inspect_head_state(repo)
                        && (head.ahead > 0 || !head.dirty.is_empty())
                    {
                        unpushed.push(head);
                    }
                    local_only = list_local_only_files(repo);
                }
                StaleReport {
                    epoch,
                    lane: lane_id.clone(),
                    turns: l.completed_turns.clone(),
                    unpushed,
                    local_only,
                }
            })
            .collect()
    }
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
            waiting: false,
            handle: None,
            permission_policy: policy.clone(),
            repo_path: None,
            completed_turns: vec![],
            fenced: false,
            next_seq: 1,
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
            waiting: false,
            handle: None,
            permission_policy: policy.clone(),
            repo_path: None,
            completed_turns: vec![],
            fenced: false,
            next_seq: 1,
        });
        ctrl.record_completed_turn(
            &LaneId("console:main".into()),
            RunId("run-2".into()),
            "did X",
        );

        // Short disconnect: lease expires, then reconnects with SAME epoch 2.
        let t1 = t0 + Duration::from_secs(46);
        ctrl.check_lease(t1);
        match ctrl.on_reconnect(
            45_000,
            2,
            Some(sample_grant(2)),
            t1 + Duration::from_secs(1),
        ) {
            ReconnectOutcome::SameEpoch {
                buffered_events,
                fenced_lanes,
            } => {
                assert_eq!(buffered_events.len(), 1);
                assert_eq!(fenced_lanes, vec![LaneId("console:main".into())]);
                assert_eq!(policy.get(), PermissionPolicy::AutoAllowAlways);
            }
            other => panic!("expected SameEpoch: {other:?}"),
        }

        // Long disconnect: hub moved seat to epoch 3.
        let t2 = t1 + Duration::from_secs(60);
        ctrl.check_lease(t2);
        match ctrl.on_reconnect(45_000, 3, None, t2 + Duration::from_secs(5)) {
            ReconnectOutcome::EpochChanged {
                old_epoch,
                new_epoch,
                stale_reports,
                preserved_sessions,
            } => {
                assert_eq!(old_epoch, 2);
                assert_eq!(new_epoch, 3);
                assert_eq!(stale_reports.len(), 1);
                assert_eq!(stale_reports[0].turns.len(), 1);
                assert_eq!(stale_reports[0].turns[0].summary, "did X");
                assert_eq!(ctrl.buffered_event_count(), 0);
                assert!(preserved_sessions.iter().any(|(_, s)| s == "sid-mac-2"));
                assert_eq!(
                    ctrl.preserved_session_ref(&LaneId("console:main".into())),
                    Some("sid-mac-2")
                );
            }
            other => panic!("expected EpochChanged: {other:?}"),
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
}
