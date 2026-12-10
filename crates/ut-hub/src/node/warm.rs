//! Warming the main lane's session (`NodeCmd::WarmSession`, #392 "not done" 1).
//!
//! After a hub start, a node (re)connect or a seat grant, the seat holder has no session for
//! `console:main`, and the owner's first message would pay a cold agent start: ~2 s of `session/new`
//! plus up to ~13 s of agy's MCP warm-up (#392). So the hub opens that session ahead of time, without a
//! run, and the first real run takes it over through the usual reuse check in [`launch::start`].
//!
//! - **When:** each seat tick, once per node link and epoch, if the holder has the grant, lists no
//!   session for the lane, and the lane has no active run and no queued input that could start one
//!   ([`warm_target`], read in the same write transaction that opens the session generation, so a claim
//!   cannot race it). At most one warm per lane. An old node answers `Unsupported`; it is not asked again.
//! - **Identity:** the command is the `StartSession` a run would get ([`launch::start_session`]): same
//!   fence (lane, a new attempt, the seat epoch), agent, mode, workdir, injection, resume target. Only
//!   `fence.run` is a placeholder (`warm:<attempt>`), and the input is empty.
//! - **Bridge token:** a run token can't exist before its run, so the warm session gets a *warm
//!   token*: signed like a run's, row in `bridge_tokens` with `run_id = warm:<attempt>` and the
//!   lane's owner identity. Its only use is `tools/list` (agy lists tools inside `session/new`, and an
//!   empty list there could stick for the session): [`TokenAuthority::verify_warm_list`] accepts it only
//!   while its session generation is the lane's open, current one on that node and epoch. Every
//!   `tools/call` with it is refused (there is no live run). Its TTL is a run token's; it is revoked
//!   the moment a run binds the session (`revoke_reason = 'bound'`), and the node swaps in the run's
//!   own token before the first prompt reaches the agent. So no token can do more, or live longer,
//!   than a run's.
//! - **Race with the first message:** the run claimed after the warm opened carries the warm's attempt;
//!   [`wait`] holds its launch (bounded by [`WARM_WAIT`]) until the warm is ready or failed, then the run
//!   reuses it with a `Prompt`. A run claimed first makes the warm a no-op. Either way one session.
//! - **Failure:** logged; the entry clears and the next run opens its own session exactly as before.
//!
//! [`launch::start`]: super::launch::start
//! [`launch::start_session`]: super::launch::start_session
//! [`TokenAuthority::verify_warm_list`]: crate::mcp::TokenAuthority::verify_warm_list

use std::time::{Duration, Instant};

use rusqlite::{OptionalExtension, params};
use tokio::sync::watch;
use ut_protocol::api::policy::MAIN_LANE_ID;
use ut_protocol::api::types::{AgentId, AgentSlot, DeviceId, Epoch, LaneId, OriginKind, RunId};
use ut_protocol::node::{CommandOutcome, Fence, NodeCmd, StartSession, TurnInput};

use super::launch::{issue_bridge, resume_ref, start_session, store_err};
use super::{NodeHub, Pending, lock};
use crate::config::roles::RoleTable;
use crate::lane::{LaneError, open_warm_session, warm_target, wire_parse};
use crate::mcp::RunTokenFacts;
use crate::mcp::token::WARM_RUN_PREFIX;
use crate::store::{StoreError, WriteTx};

/// Longest a run waits for its lane's warm session before it opens its own (which replaces the warm
/// start on the node). A warm start in flight is normally as far along as a new one would get.
pub(super) const WARM_WAIT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WarmPhase {
    Opening,
    Ready,
    Failed,
}

/// A warm in flight for one lane (`Inner::warm`); gone once it is ready or failed.
pub(super) struct Warm {
    node: DeviceId,
    /// Set once the session generation is open (the command went out).
    fence: Option<Fence>,
    phase: watch::Sender<WarmPhase>,
}

/// Starts warming the main lane on the seat holder if it needs it (see the module docs for when).
pub(super) fn maybe_warm(hub: &NodeHub, holder: Option<&DeviceId>) {
    if !hub.inner.opts.warm_main_lane {
        return;
    }
    let Some(node) = holder else {
        return;
    };
    let epoch = hub.current_epoch();
    let lane = LaneId(MAIN_LANE_ID.to_owned());
    if lock(&hub.inner.warm).contains_key(&lane)
        || lock(&hub.inner.runs).values().any(|p| p.fence.lane == lane)
    {
        return;
    }
    let ready: Vec<AgentId> = {
        let mut links = lock(&hub.inner.links);
        let Some(l) = links.get_mut(node) else {
            return;
        };
        // No ready agent yet: the node's first hello has no probes; they follow in a `Probes` frame.
        if l.granted != Some(epoch)
            || l.warm_unsupported
            || l.warm_tried == Some(epoch)
            || l.sessions.iter().any(|s| s.fence.lane == lane)
            || !l.agents.iter().any(|p| p.ready)
        {
            return;
        }
        l.warm_tried = Some(epoch);
        l.agents
            .iter()
            .filter(|p| p.ready)
            .map(|p| p.agent.clone())
            .collect()
    };
    // In the map before the transaction: a run claimed right after it commits must find it and wait.
    let (phase, _) = watch::channel(WarmPhase::Opening);
    lock(&hub.inner.warm).insert(
        lane.clone(),
        Warm {
            node: node.clone(),
            fence: None,
            phase,
        },
    );
    tokio::spawn(open(hub.clone(), node.clone(), epoch, ready));
}

async fn open(hub: NodeHub, node: DeviceId, epoch: Epoch, ready: Vec<AgentId>) {
    let lane = LaneId(MAIN_LANE_ID.to_owned());
    let roles = hub.inner.roles.current();
    let ttl = hub.inner.opts.bridge_ttl_ms;
    let tokens = hub.mcp().map(|m| m.tokens().clone());
    let n = node.clone();
    let prepared = hub
        .store()
        .write(move |tx| {
            prepare(tx, &roles, &n, epoch, &ready, ttl, tokens.as_ref()).map_err(store_err)
        })
        .await;
    let start = match prepared {
        Ok(Some(start)) => start,
        Ok(None) => {
            tracing::debug!(lane = %lane.0, node = %node, "nothing to warm");
            settle(&hub, &lane, WarmPhase::Failed);
            return;
        }
        Err(e) => {
            tracing::warn!(lane = %lane.0, node = %node, error = %e, "warming the main lane failed; the next run starts its own session");
            settle(&hub, &lane, WarmPhase::Failed);
            return;
        }
    };
    let fence = start.fence.clone();
    if let Some(w) = lock(&hub.inner.warm).get_mut(&lane) {
        w.fence = Some(fence.clone());
    }
    tracing::info!(
        lane = %lane.0,
        node = %node,
        attempt = fence.attempt,
        agent = %start.agent.agent.0,
        resume = start.resume.is_some(),
        "warming the main lane's session"
    );
    if !hub.send_cmd(
        &node,
        NodeCmd::WarmSession(Box::new(start)),
        Pending::Warm(fence),
    ) {
        tracing::info!(lane = %lane.0, node = %node, "warm command not sent (node gone); the next run starts its own session");
        fail(&hub, &lane).await;
    }
}

/// In one transaction: the seat is still the node's at `epoch`, nothing waits on the lane, open the
/// session generation, sign the warm token, build the command.
fn prepare(
    tx: &WriteTx<'_>,
    roles: &RoleTable,
    node: &DeviceId,
    epoch: Epoch,
    ready: &[AgentId],
    ttl: i64,
    tokens: Option<&crate::mcp::TokenAuthority>,
) -> Result<Option<StartSession>, LaneError> {
    let seat: Option<(i64, String, Option<String>, String)> = tx
        .query_row(
            "SELECT epoch, phase, holder_node, slot FROM seat WHERE role = 'main'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((seat_epoch, phase, Some(holder), slot)) = seat else {
        return Ok(None);
    };
    if seat_epoch as Epoch != epoch || phase != "active" || holder != node.0 {
        return Ok(None);
    }
    let Some(target) = warm_target(tx, tx.now(), roles, MAIN_LANE_ID)? else {
        return Ok(None);
    };
    if !target.info.seat_lane || !ready.contains(&target.agent.agent) {
        return Ok(None);
    }
    let slot = wire_parse(&slot).unwrap_or(AgentSlot::Primary);
    let lane = target.info.id.clone();
    let attempt = open_warm_session(tx, &lane.0, Some(epoch), node, &target.agent, slot)?;
    let fence = Fence {
        lane: lane.clone(),
        run: RunId(format!("{WARM_RUN_PREFIX}{attempt}")),
        attempt,
        epoch: Some(epoch),
    };
    // The lane's owner identity: what a run started by the owner's own message would list.
    let bridge = issue_bridge(
        tx,
        tokens,
        &RunTokenFacts {
            lane: &lane,
            run: &fence.run,
            origin_kind: OriginKind::Owner,
            venue: target.info.venue(),
            epoch: Some(epoch),
            attempt,
            node,
        },
        ttl,
    )?;
    let agent_json = serde_json::to_string(&target.agent)?;
    let resume = resume_ref(tx, &lane, node, attempt, &agent_json)?;
    Ok(Some(start_session(
        tx,
        fence,
        target.info.role,
        &target.agent,
        node,
        resume,
        bridge,
        TurnInput {
            text: String::new(),
            attachments: Vec::new(),
            inputs: Vec::new(),
        },
    )?))
}

/// Ends the warm entry for `lane` with `phase` and wakes any run waiting on it.
fn settle(hub: &NodeHub, lane: &LaneId, phase: WarmPhase) -> Option<Warm> {
    let w = lock(&hub.inner.warm).remove(lane)?;
    w.phase.send_replace(phase);
    Some(w)
}

/// A failed warm: entry gone, its token revoked (it would fail verification anyway once the lane
/// moves on; this ends it now).
async fn fail(hub: &NodeHub, lane: &LaneId) {
    let Some(w) = settle(hub, lane, WarmPhase::Failed) else {
        return;
    };
    let Some(fence) = w.fence else {
        return;
    };
    let res = hub
        .store()
        .write(move |tx| {
            tx.execute(
                "UPDATE bridge_tokens SET revoked_at = ?3, revoke_reason = 'warm_failed'
                 WHERE lane = ?1 AND run_id = ?2 AND revoked_at IS NULL",
                params![fence.lane.0, fence.run.0, tx.now()],
            )?;
            Ok::<_, StoreError>(())
        })
        .await;
    if let Err(e) = res {
        tracing::warn!(error = %e, "revoking a failed warm's token failed");
    }
}

/// The node's answer to a `WarmSession`.
pub(super) async fn answered(
    hub: &NodeHub,
    node: &DeviceId,
    fence: &Fence,
    outcome: &CommandOutcome,
) {
    match outcome {
        CommandOutcome::Ok => {
            // Listed at once (warm, idle), so a run claimed before the next heartbeat reuses it.
            hub.note_session(node, fence, None, true, true);
            tracing::info!(lane = %fence.lane.0, node = %node, attempt = fence.attempt, "main lane session warm");
            settle(hub, &fence.lane, WarmPhase::Ready);
        }
        other => {
            if matches!(other, CommandOutcome::Unsupported { .. })
                && let Some(l) = lock(&hub.inner.links).get_mut(node)
            {
                l.warm_unsupported = true;
            }
            tracing::info!(lane = %fence.lane.0, node = %node, outcome = ?other, "warming the main lane failed; the next run starts its own session");
            fail(hub, &fence.lane).await;
        }
    }
}

/// The warm command was never answered (`ack_ms`), or its node went away.
pub(super) async fn lost(hub: &NodeHub, fence: &Fence) {
    tracing::info!(lane = %fence.lane.0, attempt = fence.attempt, "warm command unanswered; the next run starts its own session");
    fail(hub, &fence.lane).await;
}

/// Warms in flight on `node` (its link dropped): the commands won't be answered on this link.
pub(super) fn on_node_gone(hub: &NodeHub, node: &DeviceId) {
    let fences: Vec<Fence> = lock(&hub.inner.warm)
        .values()
        .filter(|w| &w.node == node)
        .filter_map(|w| w.fence.clone())
        .collect();
    if fences.is_empty() {
        return;
    }
    lock(&hub.inner.pending)
        .retain(|_, p| !matches!(&p.what, Pending::Warm(f) if fences.contains(f)));
    let hub = hub.clone();
    tokio::spawn(async move {
        for f in fences {
            lost(&hub, &f).await;
        }
    });
}

/// Holds a run's launch while `lane` is being warmed on `node`, up to [`WARM_WAIT`]. Returns at once
/// when nothing is warming there.
pub(super) async fn wait(hub: &NodeHub, lane: &LaneId, node: &DeviceId) {
    let mut rx = {
        let warm = lock(&hub.inner.warm);
        match warm.get(lane) {
            Some(w) if &w.node == node => w.phase.subscribe(),
            _ => return,
        }
    };
    let at = Instant::now();
    let phase =
        match tokio::time::timeout(WARM_WAIT, rx.wait_for(|p| *p != WarmPhase::Opening)).await {
            Ok(Ok(p)) => *p,
            // Sender gone without a final phase: treat as failed.
            Ok(Err(_)) => WarmPhase::Failed,
            Err(_) => WarmPhase::Opening,
        };
    tracing::info!(
        lane = %lane.0,
        node = %node,
        waited_ms = at.elapsed().as_millis() as u64,
        phase = ?phase,
        "timing: run waited for the warm session"
    );
}
