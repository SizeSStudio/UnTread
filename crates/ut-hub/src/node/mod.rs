//! `/node/v1`, hub side (12 §1, §4; seat-state-machine.md). Nodes only report facts and do what they
//! are told; the hub is the only scheduler and the only writer of seat, runs and timeline.
//!
//! - [`NodeHub`] is the [`NodeEntry`](crate::api::NodeEntry) the shared `/api/v1` entries hand
//!   authenticated nodes to, and the [`RunLauncher`](crate::lane::RunLauncher) the dispatcher gives runs.
//! - Registration: `NodeWelcome` always carries the global seat epoch, so a reconnecting node knows
//!   whether to replay its cached events (same epoch) or send only `StaleReport` (changed).
//! - Heartbeats are acked with the epoch; the ticker runs the [`seat`] state machine on the facts
//!   (who is online since when, who last beat when) and sends grants and revokes after each commit.
//! - Every node event passes the `Fence` check (`lane::accept_event`): an old epoch or an old attempt is
//!   dropped and changes nothing (S2).

pub mod seat;

mod events;
mod launch;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rusqlite::params;
use tokio::sync::{Notify, mpsc};
use ut_protocol::api::types::{AgentProbe, DeviceId, Epoch, RunId, TsMs};
use ut_protocol::api::views::EntityKind;
use ut_protocol::node::{Fence, HubToNode, LiveSession, NodeCmd, NodeCommand, NodeWelcome};

use crate::api::{Api, NodeConn, NodeEntry, NodeLive, views};
use crate::config::roles::RolesHandle;
use crate::lane::{InterjectRequest, LaneInfo, Lanes, RunLauncher, RunStart};
use crate::store::{ChangeOp, Store, StoreError, now_ms};

use self::seat::{NodeFact, SeatConfig, SeatOut, SlotAgents};

/// Node link timings (README Q6). The lease must stay under the takeover time (S3).
#[derive(Debug, Clone)]
pub struct NodeOptions {
    pub heartbeat_ms: u32,
    pub lease_ms: u32,
    pub seat: SeatConfig,
    /// Safety-net period of the seat ticker (it also runs on every connect / disconnect / heartbeat).
    pub tick: Duration,
    /// A non-seat run whose node stays away this long is ended and its inputs re-queued.
    pub orphan_ms: i64,
    /// Bridge tokens live this long at most (they also die with the run or the epoch).
    pub bridge_ttl_ms: i64,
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
        }
    }
}

struct Link {
    conn: u64,
    out: mpsc::Sender<HubToNode>,
    online_since: TsMs,
    last_heartbeat: TsMs,
    sessions: Vec<LiveSession>,
}

/// Where a run went, for stop / interject / liveness.
#[derive(Debug, Clone)]
struct Placed {
    node: DeviceId,
    fence: Fence,
}

/// What a command was for, so its `Result` can be acted on.
#[derive(Debug, Clone)]
enum Pending {
    Run(RunId),
    Interject(InterjectRequest),
    Other(&'static str),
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
    boot: TsMs,
    links: Mutex<HashMap<DeviceId, Link>>,
    /// Last heartbeat of nodes that dropped (E1 counts from it, not from the disconnect).
    last_seen: Mutex<HashMap<DeviceId, TsMs>>,
    runs: Mutex<HashMap<RunId, Placed>>,
    pending: Mutex<HashMap<String, Pending>>,
    chunks: Mutex<HashMap<(String, String), u32>>,
    epoch: AtomicU64,
    holder: Mutex<Option<DeviceId>>,
    next_conn: AtomicU64,
    next_cmd: AtomicU64,
    poke: Notify,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // A panic while holding one of these maps must not wedge every node link.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl NodeHub {
    pub fn new(store: Store, lanes: Lanes, roles: RolesHandle, opts: NodeOptions) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                lanes,
                roles,
                opts,
                api: OnceLock::new(),
                boot: now_ms(),
                links: Mutex::default(),
                last_seen: Mutex::default(),
                runs: Mutex::default(),
                pending: Mutex::default(),
                chunks: Mutex::default(),
                epoch: AtomicU64::new(0),
                holder: Mutex::default(),
                next_conn: AtomicU64::new(1),
                next_cmd: AtomicU64::new(1),
                poke: Notify::new(),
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

    fn store(&self) -> &Store {
        &self.inner.store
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

    /// Sends a command; `false` if the node is not connected.
    fn send_cmd(&self, node: &DeviceId, cmd: NodeCmd, pending: Pending) -> bool {
        let id = format!("c{}", self.inner.next_cmd.fetch_add(1, Ordering::Relaxed));
        let out = lock(&self.inner.links).get(node).map(|l| l.out.clone());
        let Some(out) = out else {
            return false;
        };
        lock(&self.inner.pending).insert(id.clone(), pending);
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

    /// One seat pass + orphan sweep; sends grants and revokes after the commit.
    pub async fn tick_once(&self) -> Result<(), StoreError> {
        let facts = self.facts().await?;
        let agents = self.agents();
        let cfg = self.inner.opts.seat.clone();
        let (outs, epoch, holder) = self
            .store()
            .write(move |tx| {
                let outs =
                    seat::tick(tx, now_ms(), &facts, &agents, &cfg).map_err(|e| match e {
                        crate::lane::LaneError::Store(s) => s,
                        other => StoreError::Io(std::io::Error::other(other.to_string())),
                    })?;
                let (epoch, holder): (i64, Option<String>) = tx.query_row(
                    "SELECT epoch, holder_node FROM seat WHERE role = 'main'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                Ok::<_, StoreError>((outs, epoch as Epoch, holder.map(DeviceId)))
            })
            .await?;
        self.inner.epoch.store(epoch, Ordering::Relaxed);
        *lock(&self.inner.holder) = holder;
        let changed = !outs.is_empty();
        for out in outs {
            match out {
                SeatOut::Revoke { node, epoch } => {
                    self.send_cmd(
                        &node,
                        NodeCmd::SeatRevoke { epoch },
                        Pending::Other("seat_revoke"),
                    );
                    // Runs placed under the old epoch are fenced in the database already.
                    lock(&self.inner.runs).retain(|_, p| p.fence.epoch != Some(epoch));
                }
                SeatOut::Grant { node, grant } => {
                    self.send_cmd(
                        &node,
                        NodeCmd::SeatGrant(grant),
                        Pending::Other("seat_grant"),
                    );
                }
            }
        }
        self.sweep_orphans().await?;
        if changed {
            self.inner.lanes.wake();
        }
        Ok(())
    }

    /// Non-seat runs whose node has been away past `orphan_ms` go back to the queue.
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
            lock(&self.inner.runs).remove(&run);
            let r = run.clone();
            self.store()
                .write(move |tx| {
                    crate::lane::end_run(
                        tx,
                        &r,
                        &crate::lane::RunEnd {
                            stop_reason: Some("node_lost".into()),
                            requeue: Some(None),
                            ..crate::lane::RunEnd::new(ut_protocol::api::views::RunStatus::Failed)
                        },
                    )
                    .map_err(|e| match e {
                        crate::lane::LaneError::Store(s) => s,
                        other => StoreError::Io(std::io::Error::other(other.to_string())),
                    })
                })
                .await?;
        }
        Ok(())
    }

    async fn serve_node(self, mut conn: NodeConn) {
        let device = conn.device.clone();
        let conn_id = self.inner.next_conn.fetch_add(1, Ordering::Relaxed);
        let now = now_ms();
        // A newer connection from the same node replaces the old one (dropping its sender closes it).
        lock(&self.inner.links).insert(
            device.clone(),
            Link {
                conn: conn_id,
                out: conn.out.clone(),
                online_since: now,
                last_heartbeat: now,
                sessions: conn.hello.sessions.clone(),
            },
        );
        self.remember_sessions(&device, &conn.hello.sessions);

        let probes = serde_json::to_string(&conn.hello.agents).unwrap_or_else(|_| "[]".into());
        let version = conn.hello.hello.version.clone();
        let dev = device.clone();
        let seat = self
            .store()
            .write(move |tx| {
                tx.execute(
                    "UPDATE devices SET probes_json = ?2, last_seen = ?3 WHERE id = ?1",
                    params![dev.0, probes, tx.now()],
                )?;
                events::record_version(tx, &dev, &version)?;
                tx.emit(EntityKind::Node, &dev.0, ChangeOp::Upsert)?;
                launch::seat_grant_for(tx, &dev)
            })
            .await;
        let (epoch, grant) = match seat {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!(error = %e, node = %device, "node registration failed");
                self.drop_link(&device, conn_id);
                return;
            }
        };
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
            seat: grant,
            epoch: Some(epoch),
        };
        if conn.out.send(HubToNode::Welcome(welcome)).await.is_err() {
            self.drop_link(&device, conn_id);
            return;
        }
        self.inner.poke.notify_one();
        self.inner.lanes.wake();

        while let Some(frame) = conn.frames.recv().await {
            events::handle(&self, &device, &conn.out, frame).await;
        }
        self.drop_link(&device, conn_id);
    }

    fn remember_sessions(&self, node: &DeviceId, sessions: &[LiveSession]) {
        let mut runs = lock(&self.inner.runs);
        for s in sessions {
            runs.entry(s.fence.run.clone()).or_insert(Placed {
                node: node.clone(),
                fence: s.fence.clone(),
            });
        }
    }

    fn drop_link(&self, device: &DeviceId, conn: u64) {
        let mut links = lock(&self.inner.links);
        if links.get(device).is_some_and(|l| l.conn == conn) {
            if let Some(l) = links.remove(device) {
                lock(&self.inner.last_seen).insert(device.clone(), l.last_heartbeat);
            }
            drop(links);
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

    fn heartbeat(&self, node: &DeviceId, sessions: Vec<LiveSession>) {
        if let Some(l) = lock(&self.inner.links).get_mut(node) {
            l.last_heartbeat = now_ms();
            l.sessions = sessions;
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
                last_heartbeat: Some(l.last_heartbeat),
            },
            None => NodeLive {
                online: false,
                running_sessions: 0,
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

    fn kick(&self, device: &DeviceId) {
        if let Some(l) = lock(&self.inner.links).remove(device) {
            lock(&self.inner.last_seen).insert(device.clone(), l.last_heartbeat);
        }
        self.inner.poke.notify_one();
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
        !lock(&self.inner.links).is_empty()
    }

    fn start(&self, run: RunStart) {
        tokio::spawn(launch::start(self.clone(), run));
    }

    fn interject(&self, req: InterjectRequest) {
        tokio::spawn(launch::interject(self.clone(), req));
    }

    fn is_live(&self, run: &RunId) -> bool {
        lock(&self.inner.runs)
            .get(run)
            .is_some_and(|p| self.online(&p.node))
    }
}
