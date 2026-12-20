//! `/node/v1`, hub side (12 §1, §4; seat-state-machine.md). Nodes only report facts and do what they
//! are told; the hub is the only scheduler and the only writer of seat, runs and timeline.
//!
//! - [`NodeHub`] is the [`NodeEntry`](crate::api::NodeEntry) the shared `/api/v1` entries hand
//!   authenticated nodes to, and the [`RunLauncher`](crate::lane::RunLauncher) the dispatcher gives runs.
//! - Registration: `NodeWelcome` always carries the global seat epoch, so a reconnecting node knows
//!   whether to replay its cached events (same epoch) or send only `StaleReport` (changed). The link is
//!   registered for commands only after the `Welcome` went out.
//! - Heartbeats are acked with the epoch and, per run the hub still follows on that node, the last event
//!   seq it has (`HeartbeatAck.runs`): the node re-sends anything after it. A relay resync notice sends
//!   one at once.
//! - Seat grants and revokes are reconciled every tick (what each link was last told vs. what the seat
//!   row says), so one that could not be queued is simply sent again.
//! - Nothing waits forever on a node: a run command needs a result or a first event within `ack_ms`; a
//!   run missing from two heartbeats in a row is carried over; a session idle for two heartbeats while
//!   its run is still open closes the run (the `TurnEnded` was lost).
//! - Every node event passes the `Fence` check (`lane::accept_event`) and must come from the node the run
//!   was placed on: an old epoch or an old attempt is dropped and changes nothing (S2), and the node is
//!   told once to stop it.

pub mod seat;

pub(crate) mod blob_in;
mod events;
pub(crate) mod launch;
mod oneshot;
mod review;
mod warm;

pub use oneshot::{OneShotError, OneShotReply};

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rusqlite::{OptionalExtension, params};
use tokio::sync::{Notify, mpsc};
use ut_protocol::api::types::{AgentProbe, DeviceId, Epoch, LaneId, RunId, TsMs};
use ut_protocol::api::views::{EntityKind, RunStatus};
use ut_protocol::node::{
    Fence, HubToNode, LiveSession, NodeCmd, NodeCommand, NodeWelcome, RunCursor, SeatGrant,
};

use crate::api::{Api, NodeConn, NodeEntry, NodeLive, views};
use crate::config::roles::RolesHandle;
use crate::lane::{InterjectRequest, LaneInfo, Lanes, RunLauncher, RunStart};
use crate::store::{ChangeOp, Store, StoreError, now_ms};

use self::seat::{NodeFact, SeatConfig, SeatOut, SlotAgents};

/// Shortest spacing between two gap re-acks to one node (a burst past one gap draws one ack).
const GAP_ACK_MS: TsMs = 250;
/// A gap still open after this many heartbeat periods (10 min at the default 15 s) is recorded as lost
/// by the hub and skipped: an old node, or a bug, must not stall the run. Long on purpose: a node
/// replaying a big backlog over a slow relay still has the events (#374 round 2 N2); a node that
/// really can't resend says so at once with `EventsLost`.
const GAP_GIVE_UP_BEATS: i64 = 40;
/// Largest range one `EventsLost` may cover: a bogus `to_seq` (`u64::MAX`) must not push the
/// cursor out of `i64` or past anything the node could have produced.
const EVENTS_LOST_MAX_SPAN: u64 = 1 << 20;

/// Node link timings (README Q6). The lease must stay under the takeover time (S3).
#[derive(Debug, Clone)]
pub struct NodeOptions {
    pub heartbeat_ms: u32,
    pub lease_ms: u32,
    pub seat: SeatConfig,
    /// Safety-net period of the seat ticker (it also runs on every connect / disconnect / heartbeat).
    pub tick: Duration,
    /// A run whose node stays away this long is ended and carried over; until then it counts as live.
    pub orphan_ms: i64,
    /// Bridge tokens live this long at most (they also die with the run or the epoch).
    pub bridge_ttl_ms: i64,
    /// A run command must be answered (result or first event) within this, else the run goes back.
    pub ack_ms: i64,
    /// Backoff for runs no node could take: first delay, cap, and tries before「等你」.
    pub retry_base_ms: i64,
    pub retry_cap_ms: i64,
    pub retry_limit: u32,
    /// Streaming text reaches the timeline table at most this often (deltas go out at once).
    pub flush_ms: i64,
    /// Open the main lane's session on the seat holder ahead of the first run after a hub start, node
    /// (re)connect or seat grant ([`warm`]). `UT_WARM_MAIN_LANE=off` turns it off.
    pub warm_main_lane: bool,
}

impl Default for NodeOptions {
    fn default() -> Self {
        Self {
            heartbeat_ms: 15_000,
            lease_ms: 45_000,
            seat: SeatConfig::default(),
            tick: Duration::from_secs(1),
            orphan_ms: 60_000,
            bridge_ttl_ms: 12 * 60 * 60_000,
            ack_ms: 60_000,
            retry_base_ms: 10_000,
            retry_cap_ms: 10 * 60_000,
            retry_limit: 6,
            flush_ms: 1_500,
            warm_main_lane: true,
        }
    }
}

struct Link {
    conn: u64,
    out: mpsc::Sender<HubToNode>,
    online_since: TsMs,
    last_heartbeat: TsMs,
    sessions: Vec<LiveSession>,
    agents: Vec<AgentProbe>,
    /// The seat epoch this node was last told it holds (`Welcome.seat` / `SeatGrant`); `None` = told it
    /// holds nothing. Reconciled against the seat row every tick.
    granted: Option<Epoch>,
    /// The epoch this link last warmed the main lane for ([`warm`]): once per link and epoch.
    warm_tried: Option<Epoch>,
    /// The node answered `WarmSession` with `Unsupported` (older build): never asked again on this link.
    warm_unsupported: bool,
}

/// Where a run went, for stop / interject / liveness / resend.
#[derive(Debug, Clone)]
struct Placed {
    node: DeviceId,
    fence: Fence,
    /// A result or an event came back for it.
    acked: bool,
    /// Newest event seq taken (memory; streaming chunks reach the database in batches).
    seen: u64,
    /// Newest seq in the database (`runs.last_event_seq`). The resend cursor the node gets: it may
    /// prune only what survives a hub restart.
    persisted: u64,
    /// A gap the node has not filled: `(expected seq, first refused at)`. Past
    /// [`GAP_GIVE_UP_BEATS`] heartbeats the hub records the loss itself and moves on, but only for
    /// the node that owns the run under a current fence.
    gap: Option<(u64, TsMs)>,
    /// Consecutive heartbeats from its node that did not list it / listed its session idle.
    missing: u8,
    idle: u8,
    /// When the command went to the node, and whether the agent has said anything yet: timing logs only
    /// (where a slow reply spends its time: session start vs the model).
    sent_at: std::time::Instant,
    first_output: bool,
}

impl Placed {
    fn new(node: DeviceId, fence: Fence, seen: u64) -> Self {
        Self {
            node,
            fence,
            acked: false,
            seen,
            persisted: seen,
            gap: None,
            missing: 0,
            idle: 0,
            sent_at: std::time::Instant::now(),
            first_output: false,
        }
    }
}

/// What a command was for, so its `Result` (or its silence) can be acted on.
#[derive(Debug, Clone)]
enum Pending {
    Run(RunId),
    Interject(InterjectRequest),
    Other(&'static str),
    /// A light-role call ([`NodeHub::one_shot`]); answered by its result, not within `ack_ms`.
    OneShot {
        call_id: String,
        deadline: TsMs,
    },
    /// `WarmSession` for this (placeholder) fence ([`warm`]).
    Warm(Fence),
    /// The owner's `/compact` on this lane; answered by `CommandOutcome::Compacted`. Compaction can
    /// take minutes, so it has its own deadline instead of `ack_ms`.
    Compact {
        lane: LaneId,
        deadline: TsMs,
    },
    Answer {
        approval_id: String,
        /// The durable delivery claim this command belongs to. A late result from an older command
        /// must not change the state of a newer retry.
        delivery_attempt: i64,
        deadline: TsMs,
    },
}

/// How long the hub keeps waiting for a `Compact` answer (the node's own compaction budget is 3 min).
const COMPACT_WAIT_MS: TsMs = 5 * 60_000;

#[derive(Debug, Clone)]
struct PendingCmd {
    what: Pending,
    sent_at: TsMs,
    node: DeviceId,
    /// Kept to re-send after a relay resync: the node answers a repeated id with the stored result.
    cmd: NodeCmd,
}

/// The hub side of `/node/v1`. Cheap to clone.
#[derive(Clone)]
pub struct NodeHub {
    inner: Arc<Inner>,
}

struct Inner {
    store: Store,
    lanes: Lanes,
    roles: RolesHandle,
    opts: NodeOptions,
    api: OnceLock<Api>,
    /// The `untread` MCP service (12 §3.2): node `McpCall`s go to it, and run tokens are signed by
    /// its authority so the service accepts them. Without it every call is refused.
    mcp: OnceLock<crate::mcp::UntreadMcp>,
    /// Independent migration capture sink. It is optional so a queue failure never blocks hub writes.
    capture: OnceLock<Arc<crate::kb::CaptureQueue>>,
    boot: TsMs,
    links: Mutex<HashMap<DeviceId, Link>>,
    /// Last heartbeat of nodes that dropped (E1 counts from it, not from the disconnect).
    last_seen: Mutex<HashMap<DeviceId, TsMs>>,
    runs: Mutex<HashMap<RunId, Placed>>,
    /// Runs between `start()` and placement.
    starting: Mutex<HashSet<RunId>>,
    pending: Mutex<HashMap<String, PendingCmd>>,
    chunks: Mutex<HashMap<(String, String), u32>>,
    streams: Mutex<HashMap<(RunId, String), events::StreamBuf>>,
    /// Delivery failures in a row per lane (backoff, then「等你」).
    retries: Mutex<HashMap<LaneId, u32>>,
    /// `(run, attempt)` already told to stop after a stale event.
    cancelled: Mutex<HashSet<(RunId, ut_protocol::api::types::Attempt)>>,
    epoch: AtomicU64,
    holder: Mutex<Option<DeviceId>>,
    next_conn: AtomicU64,
    next_cmd: AtomicU64,
    /// Command ids are `c<n>.<cmd_tag>`, the tag fresh each boot. A node outlives hub restarts and
    /// answers a repeated id from its cache, so a bare `c<n>` reused by the next hub got the old
    /// command's answer for a command it never ran (live test 12-10 F1).
    cmd_tag: String,
    poke: Notify,
    /// Last gap re-ack per node ([`NodeHub::ack_after_gap`]).
    gap_acks: Mutex<HashMap<DeviceId, TsMs>>,
    /// Node → hub uploads in progress (G3, [`blob_in`]).
    blob_spools: blob_in::Spools,
    /// Callers waiting on a one-shot result, by `call_id`.
    one_shots:
        Mutex<HashMap<String, tokio::sync::oneshot::Sender<ut_protocol::node::CommandOutcome>>>,
    /// Warms in flight, by lane ([`warm`]).
    warm: Mutex<HashMap<LaneId, warm::Warm>>,
    /// SHA-256 of the last owner anchor block sent on `(lane, attempt)` so consecutive owner turns
    /// in the same reused session don't re-send identical ~2 KB anchor text.
    last_anchor_hash: Mutex<HashMap<(LaneId, ut_protocol::api::types::Attempt), String>>,
}

/// `n` of a `c<n>.<tag>` command id.
fn cmd_seq(id: &str) -> u64 {
    id.strip_prefix('c')
        .and_then(|rest| rest.split('.').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(u64::MAX)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // A panic while holding one of these maps must not wedge every node link.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl NodeHub {
    pub fn new(store: Store, lanes: Lanes, roles: RolesHandle, opts: NodeOptions) -> Self {
        let boot = now_ms();
        Self {
            inner: Arc::new(Inner {
                store,
                lanes,
                roles,
                opts,
                api: OnceLock::new(),
                mcp: OnceLock::new(),
                capture: OnceLock::new(),
                boot,
                links: Mutex::default(),
                last_seen: Mutex::default(),
                runs: Mutex::default(),
                starting: Mutex::default(),
                pending: Mutex::default(),
                chunks: Mutex::default(),
                streams: Mutex::default(),
                retries: Mutex::default(),
                cancelled: Mutex::default(),
                epoch: AtomicU64::new(0),
                holder: Mutex::default(),
                next_conn: AtomicU64::new(1),
                next_cmd: AtomicU64::new(1),
                cmd_tag: format!("{}{:04x}", crate::store::ids::ms36(boot), fastrand::u16(..)),
                poke: Notify::new(),
                blob_spools: blob_in::Spools::default(),
                gap_acks: Mutex::default(),
                one_shots: Mutex::default(),
                warm: Mutex::default(),
                last_anchor_hash: Mutex::default(),
            }),
        }
    }

    /// Gives the hub its `/api/v1` server (deltas to expanded items, blobs dir). Call once, before serving.
    pub fn attach(&self, api: Api) {
        let _ = self.inner.api.set(api);
    }

    pub fn options(&self) -> &NodeOptions {
        &self.inner.opts
    }

    fn api(&self) -> Option<&Api> {
        self.inner.api.get()
    }

    pub(crate) fn store(&self) -> &Store {
        &self.inner.store
    }

    pub(crate) fn lanes(&self) -> &Lanes {
        &self.inner.lanes
    }

    pub fn current_epoch(&self) -> Epoch {
        self.inner.epoch.load(Ordering::Relaxed)
    }

    fn agents(&self) -> SlotAgents {
        let roles = self.inner.roles.current();
        SlotAgents {
            primary: views::role_agent(&roles, ut_protocol::api::types::RoleName::Main),
            fallback: views::role_agent(&roles, ut_protocol::api::types::RoleName::Fallback),
        }
    }

    /// A command id no earlier hub on this database used (see [`Inner::cmd_tag`]).
    fn next_cmd_id(&self) -> String {
        let n = self.inner.next_cmd.fetch_add(1, Ordering::Relaxed);
        format!("c{n}.{}", self.inner.cmd_tag)
    }

    /// Queues a command; `false` if the node is not connected or its queue is full (callers retry or give
    /// the work back).
    pub(crate) fn send_answer(
        &self,
        approval_id: String,
        delivery_attempt: i64,
        request_id: String,
        fence: Fence,
        answer: ut_protocol::node::WaitAnswer,
    ) -> bool {
        let Some((node, session)) = self.lane_session(&fence.lane) else {
            return false;
        };
        if session.fence != fence {
            return false;
        }
        self.send_cmd(
            &node,
            NodeCmd::Answer {
                fence,
                request_id,
                answer,
            },
            Pending::Answer {
                approval_id,
                delivery_attempt,
                deadline: now_ms() + self.inner.opts.ack_ms * 4,
            },
        )
    }

    fn send_cmd(&self, node: &DeviceId, cmd: NodeCmd, pending: Pending) -> bool {
        let id = self.next_cmd_id();
        let out = lock(&self.inner.links).get(node).map(|l| l.out.clone());
        let Some(out) = out else {
            return false;
        };
        lock(&self.inner.pending).insert(
            id.clone(),
            PendingCmd {
                what: pending,
                sent_at: now_ms(),
                node: node.clone(),
                cmd: cmd.clone(),
            },
        );
        if out
            .try_send(HubToNode::Command(NodeCommand {
                id: id.clone(),
                cmd,
            }))
            .is_err()
        {
            lock(&self.inner.pending).remove(&id);
            return false;
        }
        true
    }

    /// The connected node holding a session for `lane` (from its last heartbeat) and that session.
    fn lane_session(&self, lane: &LaneId) -> Option<(DeviceId, LiveSession)> {
        lock(&self.inner.links).iter().find_map(|(dev, l)| {
            l.sessions
                .iter()
                .filter(|s| &s.fence.lane == lane && !s.warm)
                .max_by_key(|s| s.fence.attempt)
                .map(|s| (dev.clone(), s.clone()))
        })
    }

    fn online(&self, node: &DeviceId) -> bool {
        lock(&self.inner.links).contains_key(node)
    }

    /// Runs the seat ticker until aborted.
    pub fn spawn_ticker(&self) -> tokio::task::JoinHandle<()> {
        let hub = self.clone();
        tokio::spawn(async move {
            loop {
                if let Err(e) = hub.tick_once().await {
                    if matches!(e, StoreError::Closed) {
                        return;
                    }
                    tracing::warn!(error = %e, "seat tick failed");
                }
                tokio::select! {
                    _ = tokio::time::sleep(hub.inner.opts.tick) => {}
                    _ = hub.inner.poke.notified() => {}
                }
            }
        })
    }

    /// Plugs in the `untread` MCP service, once. A second call is a wiring bug (two services would mean
    /// two outboxes or registries): it is refused loudly, and the first service stays. With a memory
    /// repo, every change to `rules.md` is pushed to the linked nodes as `RulesSync` (12 §4.3).
    pub fn attach_capture(&self, capture: Arc<crate::kb::CaptureQueue>) {
        if self.inner.capture.set(capture).is_err() {
            tracing::error!("a second migration capture queue was attached; ignored (wiring bug)");
            debug_assert!(false, "attach_capture called twice");
        }
    }

    pub fn attach_mcp(&self, mcp: crate::mcp::UntreadMcp) {
        let rules = mcp.memory().map(|m| m.subscribe_rules());
        if self.inner.mcp.set(mcp).is_err() {
            tracing::error!("a second untread MCP service was attached; ignored (wiring bug)");
            debug_assert!(false, "attach_mcp called twice");
            return;
        }
        if let Some(mut rx) = rules {
            let hub = self.clone();
            tokio::spawn(async move {
                while rx.changed().await.is_ok() {
                    let Some(rules) = rx.borrow_and_update().clone() else {
                        continue;
                    };
                    let nodes: Vec<DeviceId> = lock(&hub.inner.links).keys().cloned().collect();
                    for node in nodes {
                        hub.send_cmd(
                            &node,
                            NodeCmd::RulesSync(rules.clone()),
                            Pending::Other("rules_sync"),
                        );
                    }
                }
            });
        }
    }

    /// The managed rules when `node_hash` differs from them (`None` = nothing to send).
    async fn rules_for(&self, node_hash: Option<&str>) -> Option<ut_protocol::node::ManagedRules> {
        let mem = self.mcp()?.memory()?;
        let rules = mem.read_managed_rules().await.ok()?;
        // Nothing to manage yet and the node has no block: don't create empty blocks in its files.
        if rules.text.trim().is_empty() && node_hash.is_none() {
            return None;
        }
        (node_hash != Some(rules.hash.as_str())).then_some(rules)
    }

    pub(crate) fn mcp(&self) -> Option<&crate::mcp::UntreadMcp> {
        self.inner.mcp.get()
    }

    pub(crate) fn capture(&self) -> Option<Arc<crate::kb::CaptureQueue>> {
        self.inner.capture.get().cloned()
    }

    /// Facts for the seat machine: paired seat nodes from the database, liveness from memory.
    async fn facts(&self) -> Result<Vec<NodeFact>, StoreError> {
        let rows: Vec<(String, Option<i64>, Option<String>)> = self
            .store()
            .read(|c| {
                c.prepare_cached(
                    "SELECT id, seat_rank, probes_json FROM devices WHERE role = 'node' AND removed_at IS NULL",
                )?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(StoreError::from)
            })
            .await?;
        let links = lock(&self.inner.links);
        let seen = lock(&self.inner.last_seen);
        Ok(rows
            .into_iter()
            .map(|(id, rank, probes)| {
                let id = DeviceId(id);
                let link = links.get(&id);
                NodeFact {
                    online: link.is_some(),
                    last_heartbeat: link
                        .map(|l| l.last_heartbeat)
                        .or_else(|| seen.get(&id).copied())
                        // Not seen since start: give it the takeover window from the restart (T11).
                        .unwrap_or(self.inner.boot),
                    online_since: link.map(|l| l.online_since),
                    seat_rank: rank.map(|r| r as u32),
                    probes: probes
                        .and_then(|p| serde_json::from_str::<Vec<AgentProbe>>(&p).ok())
                        .unwrap_or_default(),
                    id,
                }
            })
            .collect())
    }

    /// One seat pass, grant reconciliation, command deadlines, stream flush and orphan sweep.
    pub async fn tick_once(&self) -> Result<(), StoreError> {
        let facts = self.facts().await?;
        let agents = self.agents();
        let cfg = self.inner.opts.seat.clone();
        let (outs, epoch, holder, grant) = self
            .store()
            .write(move |tx| {
                let outs =
                    seat::tick(tx, now_ms(), &facts, &agents, &cfg).map_err(launch::store_err)?;
                let holder: Option<String> = tx.query_row(
                    "SELECT holder_node FROM seat WHERE role = 'main'",
                    [],
                    |r| r.get(0),
                )?;
                let holder = holder.map(DeviceId);
                let (epoch, grant) = match &holder {
                    Some(h) => launch::seat_grant_for(tx, h)?,
                    None => launch::seat_grant_for(tx, &DeviceId(String::new()))?,
                };
                Ok::<_, StoreError>((outs, epoch, holder, grant))
            })
            .await?;
        self.inner.epoch.store(epoch, Ordering::Relaxed);
        *lock(&self.inner.holder) = holder.clone();
        let changed = !outs.is_empty();
        for out in &outs {
            if let SeatOut::Revoke { epoch, .. } = out {
                // Runs placed under the old epoch are fenced in the database already.
                lock(&self.inner.runs).retain(|_, p| p.fence.epoch != Some(*epoch));
            }
        }
        self.reconcile_grants(holder.as_ref(), grant.as_ref());
        warm::maybe_warm(self, holder.as_ref());
        self.expire_commands().await;
        crate::outbox::hooks::retry_answer_deliveries(self.clone()).await;
        events::flush_streams(self, None).await;
        self.sweep_orphans().await?;
        if changed {
            self.inner.lanes.wake();
        }
        Ok(())
    }

    /// Tells each connected node what it holds, until what it was told matches the seat row. A grant or
    /// revoke that could not be queued is retried on the next tick (a node that is not connected learns
    /// from its `Welcome`).
    fn reconcile_grants(&self, holder: Option<&DeviceId>, grant: Option<&SeatGrant>) {
        let todo: Vec<(DeviceId, Option<Epoch>, Option<SeatGrant>)> = lock(&self.inner.links)
            .iter()
            .filter_map(|(id, l)| {
                let want = (Some(id) == holder).then(|| grant.cloned()).flatten();
                let want_epoch = want.as_ref().map(|g| g.epoch);
                (l.granted != want_epoch).then(|| (id.clone(), l.granted, want))
            })
            .collect();
        for (node, had, want) in todo {
            let mut told = had;
            if let Some(old) = had
                && want.as_ref().map(|g| g.epoch) != Some(old)
            {
                if !self.send_cmd(
                    &node,
                    NodeCmd::SeatRevoke { epoch: old },
                    Pending::Other("seat_revoke"),
                ) {
                    continue;
                }
                told = None;
            }
            if let Some(g) = want
                && self.send_cmd(
                    &node,
                    NodeCmd::SeatGrant(g.clone()),
                    Pending::Other("seat_grant"),
                )
            {
                told = Some(g.epoch);
            }
            if let Some(l) = lock(&self.inner.links).get_mut(&node) {
                l.granted = told;
            }
        }
    }

    /// Commands nobody answered within `ack_ms`: a run goes back (backoff), an interjection queues for the
    /// next run, anything else is forgotten.
    async fn expire_commands(&self) {
        let now = now_ms();
        let ack_ms = self.inner.opts.ack_ms;
        let expired: Vec<PendingCmd> = {
            let mut pending = lock(&self.inner.pending);
            let ids: Vec<String> = pending
                .iter()
                .filter(|(_, p)| match &p.what {
                    // A one-shot runs a whole agent turn; its caller sets how long it waits.
                    Pending::OneShot { deadline, .. }
                    | Pending::Compact { deadline, .. }
                    | Pending::Answer { deadline, .. } => now > *deadline,
                    _ => now - p.sent_at > ack_ms,
                })
                .map(|(id, _)| id.clone())
                .collect();
            ids.iter().filter_map(|id| pending.remove(id)).collect()
        };
        for p in expired {
            match p.what {
                Pending::Run(run) => {
                    let unanswered = lock(&self.inner.runs).get(&run).is_some_and(|pl| !pl.acked);
                    if unanswered {
                        tracing::info!(run = %run, "node never answered the run command; giving it back");
                        launch::give_back(self, &run, "no_answer").await;
                    }
                }
                Pending::Interject(req) => launch::not_applied(self, &req).await,
                Pending::Warm(fence) => warm::lost(self, &fence).await,
                Pending::Other(_) => {}
                Pending::Answer {
                    approval_id,
                    delivery_attempt,
                    ..
                } => {
                    tracing::warn!(approval = %approval_id, delivery_attempt, "node answer command timed out");
                    let id = approval_id.clone();
                    let store = self.store().clone();
                    tokio::spawn(async move {
                        let _ = store
                            .write(move |tx| {
                                tx.execute(
                                    "UPDATE approvals SET answer_delivery_status = 'retry',
                                            answer_delivery_error = 'node answer command timed out',
                                            answer_delivery_updated_at = ?2
                                     WHERE id = ?1 AND answer_delivery_status = 'sending'
                                       AND answer_delivery_attempts = ?3",
                                    rusqlite::params![id, tx.now(), delivery_attempt],
                                )?;
                                Ok::<_, StoreError>(())
                            })
                            .await;
                    });
                }
                Pending::Compact { lane, .. } => {
                    tracing::info!(lane = %lane.0, "node never answered a compaction");
                }
                // Dropping the waiter tells the caller.
                Pending::OneShot { call_id, .. } => {
                    lock(&self.inner.one_shots).remove(&call_id);
                }
            }
        }
    }

    /// Runs whose node has been away past `orphan_ms` are carried over (inputs re-run if the agent never
    /// got going, else a "continue" input). Seat runs are handled by the seat machine (E1).
    async fn sweep_orphans(&self) -> Result<(), StoreError> {
        let now = now_ms();
        let orphan_ms = self.inner.opts.orphan_ms;
        let stale: Vec<RunId> = {
            let links = lock(&self.inner.links);
            let seen = lock(&self.inner.last_seen);
            lock(&self.inner.runs)
                .iter()
                .filter(|(_, p)| p.fence.epoch.is_none() && !links.contains_key(&p.node))
                .filter(|(_, p)| {
                    now - seen.get(&p.node).copied().unwrap_or(self.inner.boot) > orphan_ms
                })
                .map(|(r, _)| r.clone())
                .collect()
        };
        for run in stale {
            self.lose_run(&run, RunStatus::Failed, "node_lost", "its node went away")
                .await?;
        }
        Ok(())
    }

    /// Ends a run the hub can no longer follow and carries the work over ([`seat::carry_over`]).
    async fn lose_run(
        &self,
        run: &RunId,
        status: RunStatus,
        stop: &'static str,
        why: &'static str,
    ) -> Result<(), StoreError> {
        lock(&self.inner.runs).remove(run);
        events::forget_run(self, run);
        let r = run.clone();
        self.store()
            .write(move |tx| seat::carry_over(tx, &r, status, stop, why).map_err(launch::store_err))
            .await?;
        self.inner.lanes.wake();
        Ok(())
    }

    async fn serve_node(self, mut conn: NodeConn) {
        let device = conn.device.clone();
        let conn_id = self.inner.next_conn.fetch_add(1, Ordering::Relaxed);
        let probes = serde_json::to_string(&conn.hello.agents).unwrap_or_else(|_| "[]".into());
        let version = conn.hello.hello.version.clone();
        let dev = device.clone();
        let claimed = conn.hello.sessions.clone();
        // Every session the node says it has, warm or idle ones included: the run launcher reuses an
        // idle one and warming skips a lane that has one (the first heartbeat would list them anyway).
        let listed = conn.hello.sessions.clone();
        let reg = self
            .store()
            .write(move |tx| {
                tx.execute(
                    "UPDATE devices SET probes_json = ?2, last_seen = ?3 WHERE id = ?1",
                    params![dev.0, probes, tx.now()],
                )?;
                events::record_version(tx, &dev, &version)?;
                tx.emit(EntityKind::Node, &dev.0, ChangeOp::Upsert)?;
                // Every open run placed on this node gets followed again (a restarted hub only has the
                // database), so its cursor is listed and the node keeps its journal for it.
                let mut open_runs: Vec<(Fence, u64)> = Vec::new();
                {
                    let mut st = tx.prepare_cached(
                        "SELECT id, lane, attempt, epoch, last_event_seq FROM runs
                         WHERE node_id = ?1 AND status IN ('starting', 'running')",
                    )?;
                    let rows = st.query_map([&dev.0], |r| {
                        Ok((
                            Fence {
                                run: RunId(r.get(0)?),
                                lane: LaneId(r.get(1)?),
                                attempt: r.get(2)?,
                                epoch: r.get::<_, Option<i64>>(3)?.map(|e| e as Epoch),
                            },
                            r.get::<_, i64>(4)? as u64,
                        ))
                    })?;
                    for row in rows {
                        open_runs.push(row?);
                    }
                }
                // Only sessions of runs that are still open and were placed on this node are taken back.
                let mut ours = Vec::new();
                for s in claimed {
                    let seq: Option<i64> = tx
                        .query_row(
                            "SELECT last_event_seq FROM runs
                             WHERE id = ?1 AND node_id = ?2 AND status IN ('starting', 'running')",
                            params![s.fence.run.0, dev.0],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if let Some(seq) = seq {
                        ours.push((s, seq as u64));
                    }
                }
                let (epoch, grant) = launch::seat_grant_for(tx, &dev)?;
                Ok::<_, StoreError>((epoch, grant, ours, open_runs))
            })
            .await;
        let (epoch, grant, ours, open_runs) = match reg {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!(error = %e, node = %device, "node registration failed");
                return;
            }
        };
        // The epoch only grows; the database is the truth after a restart.
        self.inner.epoch.fetch_max(epoch, Ordering::Relaxed);
        let api = self.api().cloned();
        let welcome = NodeWelcome {
            hub_id: api
                .as_ref()
                .map(|a| a.keys().hub_id().clone())
                .unwrap_or_else(|| ut_protocol::api::types::HubId(String::new())),
            protocol: ut_protocol::PROTOCOL_VERSION,
            device_id: device.clone(),
            heartbeat_ms: self.inner.opts.heartbeat_ms,
            lease_ms: self.inner.opts.lease_ms,
            seat: grant.clone(),
            epoch: Some(epoch),
            runs: Vec::new(),
        };
        // Runs it still holds are taken back first, so the Welcome carries their resend cursors.
        {
            let mut runs = lock(&self.inner.runs);
            for (s, seq) in &ours {
                let p = runs
                    .entry(s.fence.run.clone())
                    .or_insert_with(|| Placed::new(device.clone(), s.fence.clone(), *seq));
                p.acked = true;
            }
            for (fence, seq) in open_runs {
                let p = runs
                    .entry(fence.run.clone())
                    .or_insert_with(|| Placed::new(device.clone(), fence, seq));
                p.acked = true;
            }
        }
        let welcome = NodeWelcome {
            runs: self.cursors(&device),
            ..welcome
        };
        if conn.out.send(HubToNode::Welcome(welcome)).await.is_err() {
            return;
        }
        // Commands may go out only now that the node has its Welcome.
        let now = now_ms();
        lock(&self.inner.links).insert(
            device.clone(),
            Link {
                conn: conn_id,
                out: conn.out.clone(),
                online_since: now,
                last_heartbeat: now,
                sessions: listed,
                agents: conn.hello.agents.clone(),
                granted: grant.map(|g| g.epoch),
                warm_tried: None,
                warm_unsupported: false,
            },
        );
        self.inner.poke.notify_one();
        self.inner.lanes.wake();
        let nodes = self.clone();
        tokio::spawn(async move {
            crate::outbox::hooks::retry_answer_deliveries(nodes).await;
        });
        // Its user-level rule files are behind the hub's (or missing): bring them up to date.
        if let Some(rules) = self.rules_for(conn.hello.rules_hash.as_deref()).await {
            self.send_cmd(
                &device,
                NodeCmd::RulesSync(rules),
                Pending::Other("rules_sync"),
            );
        }

        loop {
            tokio::select! {
                f = conn.frames.recv() => {
                    let Some(frame) = f else { break };
                    events::handle(&self, &device, &conn.out, frame).await;
                }
                r = conn.resync.recv() => {
                    if r.is_none() {
                        // The transport never resyncs (or is gone); keep serving frames.
                        while let Some(frame) = conn.frames.recv().await {
                            events::handle(&self, &device, &conn.out, frame).await;
                        }
                        break;
                    }
                    // Frames may be lost on the relay: tell the node where we are so it re-sends, and
                    // re-send every command it has not answered (relay contract, *Loss and
                    // reconciliation*; the node answers a repeated id with its stored result).
                    self.ack(&device, &conn.out).await;
                    self.resend_pending(&device, &conn.out).await;
                }
            }
        }
        self.drop_link(&device, conn_id);
    }

    /// An event arrived past a gap: re-ack at once (at most every [`GAP_ACK_MS`] per node) so the
    /// node re-sends from the cursor.
    async fn ack_after_gap(&self, node: &DeviceId, out: &mpsc::Sender<HubToNode>) {
        let now = now_ms();
        {
            let mut last = lock(&self.inner.gap_acks);
            if last.get(node).is_some_and(|t| now - t < GAP_ACK_MS) {
                return;
            }
            last.insert(node.clone(), now);
        }
        self.ack(node, out).await;
    }

    /// `HeartbeatAck` with the epoch and the resend cursors for this node's runs.
    async fn ack(&self, node: &DeviceId, out: &mpsc::Sender<HubToNode>) {
        let runs = self.cursors(node);
        let _ = out
            .send(HubToNode::HeartbeatAck {
                ts: now_ms(),
                epoch: self.current_epoch(),
                runs,
            })
            .await;
    }

    async fn resend_pending(&self, node: &DeviceId, out: &mpsc::Sender<HubToNode>) {
        let mut todo: Vec<(String, NodeCmd)> = lock(&self.inner.pending)
            .iter()
            .filter(|(_, p)| &p.node == node)
            .map(|(id, p)| (id.clone(), p.cmd.clone()))
            .collect();
        // Ids are `c<n>.<tag>`, one tag per hub: oldest first keeps the original order.
        todo.sort_by_key(|(id, _)| cmd_seq(id));
        for (id, cmd) in todo {
            if out
                .send(HubToNode::Command(NodeCommand { id, cmd }))
                .await
                .is_err()
            {
                return;
            }
        }
    }

    fn cursors(&self, node: &DeviceId) -> Vec<RunCursor> {
        let mut v: Vec<RunCursor> = lock(&self.inner.runs)
            .iter()
            .filter(|(_, p)| &p.node == node)
            .map(|(r, p)| RunCursor {
                run: r.clone(),
                last_event_seq: p.persisted,
            })
            .collect();
        v.sort_by(|a, b| a.run.0.cmp(&b.run.0));
        v
    }

    fn drop_link(&self, device: &DeviceId, conn: u64) {
        let mut links = lock(&self.inner.links);
        if links.get(device).is_some_and(|l| l.conn == conn) {
            if let Some(l) = links.remove(device) {
                lock(&self.inner.last_seen).insert(device.clone(), l.last_heartbeat);
            }
            blob_in::forget_node(&self.inner.blob_spools, device);
            drop(links);
            warm::on_node_gone(self, device);
            let store = self.store().clone();
            let dev = device.clone();
            tokio::spawn(async move {
                let _ = store
                    .write(move |tx| {
                        tx.emit(EntityKind::Node, &dev.0, ChangeOp::Upsert)?;
                        Ok::<_, StoreError>(())
                    })
                    .await;
            });
            self.inner.poke.notify_one();
        }
    }

    /// Keeps the node's session list current between heartbeats, so the next run on the lane reuses the
    /// session ([`launch::start`] checks it). Heartbeats come every 15 s; live 12-10 a queued input
    /// started 1 ms after the previous turn ended, still saw the session `busy` from the last beat, and
    /// opened a new agy session: a cold start (spawn, `session/load`, agy's MCP warm-up) of ~8 s more to
    /// the first output than the warm turns before it. `idle = false`: a session just started (busy);
    /// `true`: its turn ended cleanly. `warm`: opened ahead of a run ([`warm`]), no run bound yet. The
    /// next heartbeat overwrites this either way.
    fn note_session(
        &self,
        node: &DeviceId,
        fence: &Fence,
        session_ref: Option<&str>,
        idle: bool,
        warm: bool,
    ) {
        let mut links = lock(&self.inner.links);
        let Some(l) = links.get_mut(node) else {
            return;
        };
        let same = |s: &LiveSession| s.fence.lane == fence.lane && s.fence.attempt == fence.attempt;
        match l.sessions.iter_mut().find(|s| same(s)) {
            Some(s) => {
                s.fence = fence.clone();
                s.busy = !idle;
                s.warm = warm;
                if let Some(r) = session_ref {
                    s.session_ref = r.to_owned();
                }
            }
            None => {
                // A newer generation on the lane replaces the older one (the node keeps one per lane).
                l.sessions.retain(|s| s.fence.lane != fence.lane);
                l.sessions.push(LiveSession {
                    fence: fence.clone(),
                    session_ref: session_ref.unwrap_or_default().to_owned(),
                    busy: !idle,
                    waiting: false,
                    warm,
                    agent: None,
                });
            }
        }
    }

    /// Records a heartbeat and checks this node's runs against the sessions it lists. Returns
    /// `(lost, finished)`: runs missing from two heartbeats in a row, and runs whose session sat idle for
    /// two heartbeats while the run stayed open (its `TurnEnded` never arrived).
    fn heartbeat(&self, node: &DeviceId, sessions: Vec<LiveSession>) -> (Vec<RunId>, Vec<RunId>) {
        let now = now_ms();
        // A run the node hasn't answered yet isn't judged by heartbeats: the node lists a session only
        // once it has started (agy's cold start with MCP can take several beats), and an unanswered
        // command already has its own `ack_ms` deadline (live test 12-10: a 1 s beat dropped the first
        // turn of a real agy as "no longer listed" and re-ran it).
        let mut lost = Vec::new();
        let mut finished = Vec::new();
        {
            let mut runs = lock(&self.inner.runs);
            for (run, p) in runs.iter_mut().filter(|(_, p)| &p.node == node) {
                if !p.acked {
                    continue;
                }
                match sessions.iter().find(|s| &s.fence.run == run) {
                    None => {
                        p.missing += 1;
                        p.idle = 0;
                    }
                    Some(s) if !s.busy && !s.waiting => {
                        p.idle += 1;
                        p.missing = 0;
                    }
                    Some(_) => {
                        p.missing = 0;
                        p.idle = 0;
                    }
                }
                if p.missing >= 2 {
                    lost.push(run.clone());
                } else if p.idle >= 2 {
                    finished.push(run.clone());
                }
            }
        }
        if let Some(l) = lock(&self.inner.links).get_mut(node) {
            l.last_heartbeat = now;
            l.sessions = sessions;
        }
        (lost, finished)
    }

    /// A run's command was answered or its first event arrived: stop the deadline, reset the lane's
    /// delivery backoff.
    fn acked(&self, run: &RunId) {
        let lane = {
            let mut runs = lock(&self.inner.runs);
            match runs.get_mut(run) {
                Some(p) if !p.acked => {
                    p.acked = true;
                    Some(p.fence.lane.clone())
                }
                _ => None,
            }
        };
        if let Some(lane) = lane {
            lock(&self.inner.pending)
                .retain(|_, c| !matches!(&c.what, Pending::Run(r) if r == run));
            lock(&self.inner.retries).remove(&lane);
        }
    }
}

impl NodeEntry for NodeHub {
    fn serve(&self, conn: NodeConn) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(self.clone().serve_node(conn))
    }

    fn live(&self, device: &DeviceId) -> NodeLive {
        match lock(&self.inner.links).get(device) {
            Some(l) => NodeLive {
                online: true,
                running_sessions: l.sessions.iter().filter(|s| s.busy).count() as u32,
                warm_sessions: l.sessions.iter().filter(|s| s.warm && !s.busy).count() as u32,
                last_heartbeat: Some(l.last_heartbeat),
            },
            None => NodeLive {
                online: false,
                running_sessions: 0,
                warm_sessions: 0,
                last_heartbeat: lock(&self.inner.last_seen).get(device).copied(),
            },
        }
    }

    fn stop_run(&self, run: &RunId) -> bool {
        let placed = lock(&self.inner.runs).get(run).cloned();
        match placed {
            Some(p) => self.send_cmd(
                &p.node,
                NodeCmd::Cancel { fence: p.fence },
                Pending::Other("cancel"),
            ),
            None => false,
        }
    }

    fn lane_session_busy(&self, lane: &LaneId) -> Option<bool> {
        self.lane_session(lane).map(|(_, s)| s.busy || s.waiting)
    }

    fn compact_lane(&self, lane: &LaneId, instructions: Option<String>) -> bool {
        let Some((node, session)) = self.lane_session(lane) else {
            return false;
        };
        self.send_cmd(
            &node,
            NodeCmd::Compact {
                fence: session.fence,
                instructions,
            },
            Pending::Compact {
                lane: lane.clone(),
                deadline: now_ms() + COMPACT_WAIT_MS,
            },
        )
    }

    fn release_lane(&self, lane: &LaneId) -> bool {
        let Some((node, session)) = self.lane_session(lane) else {
            return false;
        };
        self.send_cmd(
            &node,
            NodeCmd::Release {
                fence: session.fence,
            },
            Pending::Other("release"),
        )
    }

    fn restore_snapshot(
        &self,
        node: Option<DeviceId>,
        path: String,
        lane: LaneId,
        snapshot_ref: String,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send>> {
        let hub = self.clone();
        Box::pin(async move {
            NodeHub::restore_snapshot(&hub, node, path, lane, snapshot_ref, timeout).await
        })
    }

    fn list_external_sessions(
        &self,
        node: Option<DeviceId>,
        agent: Option<ut_protocol::api::types::AgentId>,
        cwd: Option<String>,
        limit: Option<u32>,
        timeout: Duration,
    ) -> Pin<
        Box<
            dyn Future<
                    Output = Result<Vec<ut_protocol::api::views::ExternalSessionSummary>, String>,
                > + Send,
        >,
    > {
        let hub = self.clone();
        Box::pin(async move {
            NodeHub::list_external_sessions(&hub, node, agent, cwd, limit, timeout).await
        })
    }

    fn kick(&self, device: &DeviceId) {
        if let Some(l) = lock(&self.inner.links).remove(device) {
            lock(&self.inner.last_seen).insert(device.clone(), l.last_heartbeat);
        }
        self.inner.poke.notify_one();
    }

    fn one_shot(
        &self,
        role: ut_protocol::api::types::RoleName,
        agent: ut_protocol::api::types::AgentSpec,
        prompt: String,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<OneShotReply, OneShotError>> + Send>> {
        let hub = self.clone();
        Box::pin(async move { NodeHub::one_shot(&hub, role, agent, prompt, None, timeout).await })
    }

    fn git_diff(
        &self,
        node: Option<DeviceId>,
        req: ut_protocol::node::DiffRequest,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Option<ut_protocol::api::views::DiffPayload>> + Send>> {
        let hub = self.clone();
        Box::pin(async move { NodeHub::git_diff(&hub, node, req, timeout).await })
    }

    fn stream_snapshot_state(&self, run: &RunId, item_row_id: &str) -> Option<(u32, String)> {
        let row_num: i64 = item_row_id.parse().ok()?;
        let streams = lock(&self.inner.streams);
        let ((_, node_item), buf) = streams
            .iter()
            .find(|((r, _), b)| r == run && b.row == row_num)?;
        let pending = buf.pending.clone();
        let node_item = node_item.clone();
        drop(streams);
        let seq = lock(&self.inner.chunks)
            .get(&(run.0.clone(), node_item))
            .copied()
            .unwrap_or(0);
        Some((seq, pending))
    }
}

impl RunLauncher for NodeHub {
    fn can_start(&self, lane: &LaneInfo) -> bool {
        if lane.seat_lane {
            // The dispatcher already checked `seat.phase = active`; the holder must be connected.
            return lock(&self.inner.holder)
                .as_ref()
                .is_some_and(|h| self.online(h));
        }
        // Some connected node can run an agent at all. The exact agent (role binding or lane override)
        // is matched when placing; a lane nobody can take backs off and ends in「等你」(launch::give_back).
        lock(&self.inner.links)
            .values()
            .any(|l| l.agents.iter().any(|p| p.ready))
    }

    fn start(&self, run: RunStart) {
        tokio::spawn(launch::start(self.clone(), run));
    }

    fn interject(&self, req: InterjectRequest) {
        tokio::spawn(launch::interject(self.clone(), req));
    }

    fn is_live(&self, run: &RunId) -> bool {
        if lock(&self.inner.starting).contains(run) {
            return true;
        }
        let Some(node) = lock(&self.inner.runs).get(run).map(|p| p.node.clone()) else {
            return false;
        };
        if self.online(&node) {
            return true;
        }
        // Inside the reconnect grace the node may still come back with it (`orphan_ms`).
        let last = lock(&self.inner.last_seen)
            .get(&node)
            .copied()
            .unwrap_or(self.inner.boot);
        now_ms() - last <= self.inner.opts.orphan_ms
    }
}
