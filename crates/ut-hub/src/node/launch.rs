//! `RunLauncher`: claimed runs → nodes. Picks the node, opens (or reuses) the lane's session, issues the
//! run's bridge token, and sends `StartSession` / `Prompt`.
//!
//! - A run that cannot be delivered goes back to the queue with a per-lane exponential backoff; after
//!   `retry_limit` tries in a row it ends `interrupted` with a「等你」item instead of looping forever.
//! - From `start()` until the run is placed (or given back) it is held as "starting", so the dispatcher's
//!   liveness check never mistakes a run in delivery for a lost one.
//! - Seat runs make sure their lane has an exec segment for the epoch ([`seat::ensure_segment`]): a lane
//!   that first runs inside a fallback period is reviewed like the others.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};
use ut_protocol::api::policy::{Venue, self_scope};
use ut_protocol::api::types::{
    AgentProbe, AgentSlot, AgentSpec, Attempt, DeviceId, Epoch, HandoffId, LaneId, RoleName, RunId,
    SecretToken,
};
use ut_protocol::api::views::{RunStatus, WorkdirView};
use ut_protocol::node::{
    BridgeGrant, Fence, HeadState, HubToNode, Injection, NodeCmd, SeatGrant, SessionMode,
    StaleReport, StartSession, TurnInput, WorkdirSpec,
};

use super::{NodeHub, Pending, Placed, lock, seat};
use crate::config::roles::{RoleMode, role_mode, run_native_tools_open};
use crate::lane::{
    InterjectRequest, LaneError, RunEnd, RunStart, StartInput, end_run, interject_result,
    open_session, wire_parse, wire_str,
};
use crate::mcp::RunTokenFacts;
use crate::store::{StoreError, WriteTx, now_ms};

/// Budget for the handoff / resume text (code-assembled, not model-summarised; 12 §1).
const HANDOFF_BUDGET: usize = 8 * 1024;

type SeatRow = (i64, String, Option<String>, String, String, Option<String>);
type NodeRow = (String, Option<i64>, Option<i64>, Option<String>);
type SegRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    String,
);

/// `(epoch, grant)` for a node registering now.
pub(super) fn seat_grant_for(
    tx: &WriteTx<'_>,
    node: &DeviceId,
) -> Result<(Epoch, Option<SeatGrant>), StoreError> {
    let row: Option<SeatRow> = tx
        .query_row(
            "SELECT epoch, phase, holder_node, slot, agent_json, last_handoff_id FROM seat WHERE role = 'main'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let Some((epoch, phase, holder, slot, agent, handoff)) = row else {
        return Ok((0, None));
    };
    let holds = holder.as_deref() == Some(node.0.as_str())
        && matches!(phase.as_str(), "active" | "draining");
    let grant = match (holds, serde_json::from_str(&agent), handoff) {
        (true, Ok(agent), Some(h)) => Some(SeatGrant {
            epoch: epoch as Epoch,
            slot: wire_parse(&slot).unwrap_or(AgentSlot::Primary),
            agent,
            handoff: HandoffId(h),
        }),
        _ => None,
    };
    Ok((epoch as Epoch, grant))
}

fn joined(inputs: &[StartInput]) -> TurnInput {
    let text = inputs
        .iter()
        .map(|i| i.payload.text.as_str())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    TurnInput {
        text,
        attachments: inputs
            .iter()
            .flat_map(|i| i.payload.attachments.clone())
            .collect(),
        inputs: inputs.iter().map(|i| i.id.clone()).collect(),
    }
}

/// Node for a non-seat run: connected, has the agent ready, under `max_parallel`; best `seat_rank` first.
async fn pick_node(hub: &NodeHub, run: &RunStart) -> Option<DeviceId> {
    pick_node_for(hub, &run.agent).await
}

/// The online node with `agent` ready, lowest seat rank first, then the least busy.
pub(super) async fn pick_node_for(hub: &NodeHub, agent: &AgentSpec) -> Option<DeviceId> {
    let rows: Vec<NodeRow> = hub
        .store()
        .read(|c| {
            c.prepare_cached(
                "SELECT id, seat_rank, max_parallel, probes_json FROM devices WHERE role = 'node' AND removed_at IS NULL",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
        })
        .await
        .ok()?;
    let candidates: Vec<(DeviceId, usize)> = {
        let links = lock(&hub.inner.links);
        let runs = lock(&hub.inner.runs);
        links
            .keys()
            .map(|d| (d.clone(), runs.values().filter(|p| &p.node == d).count()))
            .collect()
    };
    let mut best: Option<(i64, usize, DeviceId)> = None;
    for (id, rank, maxp, probes) in rows {
        let Some((dev, running)) = candidates.iter().find(|(d, _)| d.0 == id) else {
            continue;
        };
        if maxp.is_some_and(|m| *running as i64 >= m) {
            continue;
        }
        let probes: Vec<AgentProbe> = probes
            .and_then(|p| serde_json::from_str(&p).ok())
            .unwrap_or_default();
        if !probes.iter().any(|p| p.agent == agent.agent && p.ready) {
            continue;
        }
        let key = (rank.unwrap_or(i64::MAX), *running, dev.clone());
        if best
            .as_ref()
            .is_none_or(|b| (b.0, b.1, &b.2.0) > (key.0, key.1, &key.2.0))
        {
            best = Some(key);
        }
    }
    best.map(|b| b.2)
}

pub(super) fn store_err(e: LaneError) -> StoreError {
    match e {
        LaneError::Store(s) => s,
        other => StoreError::Io(std::io::Error::other(other.to_string())),
    }
}

/// Ends a run that could not be delivered. Its inputs queue again after a per-lane backoff
/// (`retry_base_ms`, doubling, capped); after `retry_limit` failures in a row the run ends `interrupted`
/// and waits for the owner (「等你」) instead of retrying forever.
pub(super) async fn give_back(hub: &NodeHub, run: &RunId, why: &str) {
    lock(&hub.inner.starting).remove(run);
    lock(&hub.inner.runs).remove(run);
    let r = run.clone();
    let lane: Option<String> = hub
        .store()
        .read(move |c| {
            c.query_row("SELECT lane FROM runs WHERE id = ?1", [&r.0], |row| {
                row.get(0)
            })
            .optional()
            .map_err(StoreError::from)
        })
        .await
        .ok()
        .flatten();
    let opts = &hub.inner.opts;
    let tries = match &lane {
        Some(l) => {
            let mut retries = lock(&hub.inner.retries);
            let n = retries.entry(LaneId(l.clone())).or_insert(0);
            *n += 1;
            *n
        }
        None => 1,
    };
    let end = if tries > opts.retry_limit {
        if let Some(l) = &lane {
            lock(&hub.inner.retries).remove(&LaneId(l.clone()));
        }
        tracing::warn!(run = %run, why, tries, "run could not be placed; waiting for the owner");
        RunEnd {
            stop_reason: Some(format!("{why}; gave up after {} tries", tries - 1)),
            ..RunEnd::new(RunStatus::Interrupted)
        }
    } else {
        let delay = opts
            .retry_base_ms
            .saturating_mul(1i64 << (tries - 1).min(20))
            .min(opts.retry_cap_ms);
        RunEnd {
            stop_reason: Some(why.to_owned()),
            requeue: Some(Some(now_ms() + delay)),
            ..RunEnd::new(RunStatus::Failed)
        }
    };
    let r = run.clone();
    let res = hub
        .store()
        .write(move |tx| end_run(tx, &r, &end).map_err(store_err))
        .await;
    if let Err(e) = res {
        tracing::warn!(run = %run, error = %e, "giving a run back failed");
    }
}

pub(super) async fn start(hub: NodeHub, run: RunStart) {
    // Held until placed or given back, so `is_live` never reports a run in delivery as lost.
    lock(&hub.inner.starting).insert(run.run.clone());
    let node = match run.node.clone() {
        Some(n) => Some(n),
        None => pick_node(&hub, &run).await,
    };
    let Some(node) = node.filter(|n| hub.online(n)) else {
        give_back(&hub, &run.run, "no_node").await;
        return;
    };
    // A session being warmed for this lane on this node is about as far along as a new one would get,
    // so wait for it (bounded) and reuse it instead of opening a second one.
    if run.lane.seat_lane {
        super::warm::wait(&hub, &run.lane.id, &node).await;
    }
    // Reuse the node's live session for this lane if it is the lane's current one. Seat lanes only:
    // nodes now list task-type sessions too (so heartbeats don't drop their runs), but those runs
    // pick their agent per run (`other_than_producer`) and each start their own session as before.
    // DESIGN §读5.1: non-owner runs (jobs, timers, system notices) on a personal lane must NEVER
    // reuse or resume an owner seat session once Full-scope `self/` anchors entered that session.
    let session_has_anchors = lock(&hub.inner.last_anchor_hash)
        .keys()
        .any(|(l, _)| l == &run.lane.id);
    let isolate_personal_non_owner = run.lane.domain == ut_protocol::api::types::Domain::Personal
        && run.origin.kind != ut_protocol::api::types::OriginKind::Owner
        && session_has_anchors;
    // Reuse idle live sessions for both seat lanes and interactive `General` threads (e.g. coder /
    // research) when the underlying agent binary still matches; switching model/thinking reuses
    // the warm session and updates in-place via `NodeCmd::Prompt.agent`, while switching agent
    // binary forces a fresh session.
    let reusable_kind = matches!(
        run.lane.kind,
        ut_protocol::api::views::ThreadKind::Main | ut_protocol::api::views::ThreadKind::General
    );
    let live = !isolate_personal_non_owner
        && reusable_kind
        && lock(&hub.inner.links).get(&node).is_some_and(|l| {
            run.attempt > 0
                && l.sessions.iter().any(|s| {
                    s.fence.lane == run.lane.id
                        && s.fence.attempt == run.attempt
                        && !s.busy
                        && s.agent
                            .as_ref()
                            .is_none_or(|a| a.agent == run.agent.agent)
                })
        });
    let ttl = hub.inner.opts.bridge_ttl_ms;
    let tokens = hub.mcp().map(|m| m.tokens().clone());
    let turn_prefix = build_turn_context_prefix(&hub, &run, live).await;
    let anchor_hash = turn_prefix.as_ref().map(|(_, h)| h.clone());
    let prefix_text = turn_prefix.map(|(t, _)| t);
    let prefix_applied =
        prefix_text.is_some() && !joined(&run.inputs).text.trim_start().starts_with('/');
    let r = run.clone();
    let n = node.clone();
    let prepared = hub
        .store()
        .write(move |tx| {
            prepare(
                tx,
                &r,
                &n,
                live,
                isolate_personal_non_owner,
                ttl,
                tokens.as_ref(),
                prefix_text.as_deref(),
            )
            .map_err(store_err)
        })
        .await;
    let (fence, cmd, last_seq) = match prepared {
        Ok(Some(x)) => x,
        // The run ended meanwhile (stopped, fenced): nothing to deliver.
        Ok(None) => {
            lock(&hub.inner.starting).remove(&run.run);
            return;
        }
        Err(e) => {
            tracing::warn!(run = %run.run, error = %e, "preparing run failed");
            give_back(&hub, &run.run, "prepare_failed").await;
            return;
        }
    };
    if prefix_applied && let Some(hash) = anchor_hash {
        let mut cache = lock(&hub.inner.last_anchor_hash);
        cache.retain(|(l, _), _| l != &fence.lane);
        cache.insert((fence.lane.clone(), fence.attempt), hash);
    }
    let new_session = matches!(cmd, NodeCmd::StartSession(_));
    // Attachments go first, on the same ordered link, so the node has them when the command lands.
    match push_attachments(&hub, &node, cmd_attachments(&cmd)).await {
        Ok(()) => {}
        Err(PushError::Unreachable) => {
            give_back(&hub, &run.run, "node_unreachable").await;
            return;
        }
        Err(PushError::Missing(why)) => {
            tracing::warn!(run = %run.run, why, "attachment missing from the blob store; run failed");
            fail_run(&hub, &run.run, &why).await;
            return;
        }
    }
    lock(&hub.inner.runs).insert(run.run.clone(), Placed::new(node.clone(), fence, last_seq));
    lock(&hub.inner.starting).remove(&run.run);
    if !hub.send_cmd(&node, cmd, Pending::Run(run.run.clone())) {
        give_back(&hub, &run.run, "node_unreachable").await;
        return;
    }
    // Timing, no content: how long the oldest input waited, and whether this turn pays a session start.
    let oldest = run.inputs.iter().map(|i| i.ts).min().unwrap_or_else(now_ms);
    tracing::info!(
        run = %run.run,
        lane = %run.lane.id.0,
        node = %node,
        inputs = run.inputs.len(),
        queued_ms = now_ms().saturating_sub(oldest),
        new_session,
        "timing: run sent to node"
    );
}

/// Compact live status block of direct delegated child threads for an owner lane (≤ 8 rows,
/// budget-capped), so the steward (`console:main` or a parent project thread) immediately sees
/// running, waiting, failed, and recently-finished delegated work without wasting a tool call.
pub(crate) fn load_live_delegates_block(c: &rusqlite::Connection, parent_lane: &str, now: i64) -> Option<String> {
    const RECENT_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
    const MAX_ROWS: usize = 8;
    const MAX_BYTES: usize = 1200;

    let mut stmt = c
        .prepare_cached(
            "SELECT l.id, COALESCE(NULLIF(trim(l.title), ''), l.id), ds.state,
                    (SELECT CASE WHEN trim(p.done) <> '' THEN p.done ELSE p.next END
                     FROM progress p WHERE p.lane = l.id ORDER BY p.version DESC LIMIT 1),
                    COALESCE(l.last_item_at, l.created_at) AS ts
             FROM lanes l
             JOIN delegate_states ds ON ds.lane = l.id
             WHERE l.parent_lane = ?1 AND l.relationship = 'delegate' AND l.archived = 0
               AND (ds.state IN ('waiting', 'interrupted', 'running', 'queued', 'failed')
                    OR COALESCE(l.last_item_at, l.created_at) >= ?2)
             ORDER BY CASE ds.state
                 WHEN 'waiting' THEN 0
                 WHEN 'interrupted' THEN 1
                 WHEN 'failed' THEN 2
                 WHEN 'running' THEN 3
                 WHEN 'queued' THEN 4
                 ELSE 5
             END, ts DESC
             LIMIT ?3",
        )
        .ok()?;
    let rows: Vec<(String, String, String, Option<String>)> = stmt
        .query_map(
            params![parent_lane, now - RECENT_WINDOW_MS, MAX_ROWS as i64],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .ok()?
        .filter_map(Result::ok)
        .collect();
    if rows.is_empty() {
        return None;
    }
    let mut out = String::from("【当前委派子任务态势】\n");
    for (lane, title, state, hint) in rows {
        let state_zh = match state.as_str() {
            "waiting" => "等你确认",
            "interrupted" => "已中断",
            "failed" => "失败",
            "running" => "运行中",
            "queued" => "排队中",
            "done" => "已完成",
            "stopped" => "已停止",
            other => other,
        };
        let hint_str = hint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                let compact: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
                let clipped: String = compact.chars().take(80).collect();
                format!(" · {clipped}")
            })
            .unwrap_or_default();
        let line = format!("- [{state_zh}] {title} ({lane}){hint_str}\n");
        if out.len() + line.len() > MAX_BYTES {
            break;
        }
        out.push_str(&line);
    }
    Some(out.trim_end().to_owned())
}

/// Builds optional per-turn owner context prefix (never `system`, DESIGN §读1.2 / §读1.3):
/// - Owner personal anchors (`self/practice.md`, `VOICE.md`, outlooks, rest-day line, dream diff)
///   STRICTLY when `self_scope == Full` AND `Domain::Personal` (never for work lanes, timers, tasks,
///   approvals, or other people).
/// - Live delegated child-task status summary (`【当前委派子任务态势】`) for any owner-typed turn
///   whose lane has active or recent delegated children.
///
/// Deduplicated per `(lane, attempt)` while reusing a live session so unchanged prefixes cost 0 B.
async fn build_turn_context_prefix(
    hub: &NodeHub,
    run: &RunStart,
    reuse_live: bool,
) -> Option<(String, String)> {
    use ut_protocol::api::types::{Domain, OriginKind, SelfScope};

    if run.origin.kind != OriginKind::Owner {
        return None;
    }
    let scope = self_scope(run.origin.kind, run.venue);
    let include_personal_anchors = scope == SelfScope::Full && run.lane.domain == Domain::Personal;
    let now = now_ms();
    let lane_id = run.lane.id.0.clone();

    let mut sections: Vec<String> = Vec::new();
    let delegate_block: Option<String>;

    if include_personal_anchors {
        if let Some(memory) = hub.mcp().and_then(|m| m.memory().cloned()) {
            let tz = hub
                .api()
                .map(crate::api::Api::timezone)
                .unwrap_or_else(crate::soul::owner_timezone);
            let (water_level, latest_dream, live_anchors, delegates) = hub
                .store()
                .read(move |c| {
                    Ok::<_, crate::store::StoreError>((
                        crate::soul::get_water_level(c),
                        crate::soul::latest_active_dream_diff(c, now),
                        crate::memory::anchors::load_live_owner_anchors(c),
                        load_live_delegates_block(c, &lane_id, now),
                    ))
                })
                .await
                .unwrap_or((
                    crate::push::WaterLevel::Normal,
                    None,
                    crate::memory::anchors::LiveOwnerAnchors::default(),
                    None,
                ));
            delegate_block = delegates;
            match crate::memory::anchors::build_owner_anchors_live(
                &memory,
                crate::memory::anchors::AnchorScope::OwnerPersonal,
                &water_level,
                latest_dream.as_ref(),
                Some(&live_anchors),
                now,
                &tz,
                &crate::memory::anchors::AnchorLimits::default(),
            )
            .await
            {
                Ok(Some(b)) if !b.trim().is_empty() => sections.push(b),
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(run = %run.run, error = %e, "building owner anchors failed");
                }
            }
        } else {
            delegate_block = hub
                .store()
                .read(move |c| {
                    Ok::<_, crate::store::StoreError>(load_live_delegates_block(c, &lane_id, now))
                })
                .await
                .ok()
                .flatten();
        }
    } else {
        delegate_block = hub
            .store()
            .read(move |c| {
                Ok::<_, crate::store::StoreError>(load_live_delegates_block(c, &lane_id, now))
            })
            .await
            .ok()
            .flatten();
    }

    if let Some(d) = delegate_block {
        sections.push(d);
    }
    if sections.is_empty() {
        return None;
    }
    let block = sections.join("\n\n");
    let hash = hex::encode(Sha256::digest(block.as_bytes()));
    if reuse_live {
        let cache = lock(&hub.inner.last_anchor_hash);
        if cache
            .get(&(run.lane.id.clone(), run.attempt))
            .map(String::as_str)
            == Some(hash.as_str())
        {
            return None;
        }
    }
    Some((block, hash))
}

/// In one transaction: session (new or reused), bridge token, exec segment, and the command to send.
/// Also returns the run's `last_event_seq` (the resend cursor).
#[allow(clippy::too_many_arguments)]
fn prepare(
    tx: &WriteTx<'_>,
    run: &RunStart,
    node: &DeviceId,
    reuse: bool,
    isolate_personal_non_owner: bool,
    ttl: i64,
    tokens: Option<&crate::mcp::TokenAuthority>,
    turn_prefix: Option<&str>,
) -> Result<Option<(Fence, NodeCmd, u64)>, LaneError> {
    let last_seq: Option<i64> = tx
        .query_row(
            "SELECT last_event_seq FROM runs WHERE id = ?1 AND status IN ('starting', 'running')",
            [&run.run.0],
            |r| r.get(0),
        )
        .optional()?;
    let Some(last_seq) = last_seq else {
        return Ok(None);
    };
    let slot = if run.lane.seat_lane {
        tx.query_row("SELECT slot FROM seat WHERE role = 'main'", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .and_then(|s| wire_parse(&s))
        .unwrap_or(AgentSlot::Primary)
    } else {
        AgentSlot::Primary
    };
    let agent_json = serde_json::to_string(&run.agent)?;
    // D22: an agent that can't switch its native tools off runs with them on, in sessions as in light
    // calls; the run is marked either way.
    if run_native_tools_open(&run.agent.agent) {
        tracing::info!(run = %run.run, agent = %run.agent.agent.0, role = ?run.lane.role, "run with native tools on (D22)");
        tx.execute(
            "UPDATE runs SET native_tools_open = 1 WHERE id = ?1",
            [&run.run.0],
        )?;
    }
    // Even if an older node omitted `LiveSession.agent`, verify the recorded `lane_sessions` row
    // uses the same underlying agent binary before reusing it.
    let reuse = reuse
        && tx
            .query_row(
                "SELECT json_extract(agent_json, '$.agent') FROM lane_sessions
                 WHERE lane = ?1 AND attempt = ?2",
                params![run.lane.id.0, run.attempt],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .is_none_or(|recorded| recorded == run.agent.agent.0);
    let (attempt, resume) = if reuse {
        tx.execute(
            "UPDATE runs SET node_id = ?2 WHERE id = ?1",
            params![run.run.0, node.0],
        )?;
        tx.execute(
            "UPDATE lane_sessions SET agent_json = ?3 WHERE lane = ?1 AND attempt = ?2",
            params![run.lane.id.0, run.attempt, agent_json],
        )?;
        (run.attempt, None)
    } else {
        let attempt = open_session(tx, &run.run, node, &run.agent, slot, "released")?;
        let resume = if isolate_personal_non_owner {
            None
        } else {
            resume_ref(tx, &run.lane.id, node, attempt, &agent_json)?
        };
        (attempt, resume)
    };
    if run.lane.seat_lane
        && let Some(epoch) = run.epoch
    {
        seat::ensure_segment(tx, &run.lane.id, epoch, node, slot, &run.agent, attempt)?;
    }
    let fence = Fence {
        lane: run.lane.id.clone(),
        run: run.run.clone(),
        attempt,
        epoch: run.epoch,
    };

    // The one venue rule (`policy::venue_for_lane`), computed by the dispatcher for this lane.
    let bridge = issue_bridge(
        tx,
        tokens,
        &RunTokenFacts {
            lane: &run.lane.id,
            run: &run.run,
            origin_kind: run.origin.kind,
            venue: run.venue,
            epoch: run.epoch,
            attempt,
            node,
        },
        ttl,
    )?;
    let mut input = joined(&run.inputs);
    if let Some(prefix) = turn_prefix.map(str::trim).filter(|s| !s.is_empty()) {
        // Never prepend context ahead of a slash command (`/review`, `/clear`, skill invocation)
        // because CLI agents parse slash commands strictly from column 0.
        if !input.text.trim_start().starts_with('/') {
            if input.text.trim().is_empty() {
                input.text = prefix.to_owned();
            } else {
                input.text = format!("{prefix}\n\n---\n\n{}", input.text);
            }
        }
    }
    if reuse {
        // A warm session's list-only token ends here: from now on the bridge carries this run's.
        tx.execute(
            "UPDATE bridge_tokens SET revoked_at = ?3, revoke_reason = 'bound'
             WHERE lane = ?1 AND attempt = ?2 AND run_id LIKE 'warm:%' AND revoked_at IS NULL",
            params![run.lane.id.0, attempt, tx.now()],
        )?;
        return Ok(Some((
            fence.clone(),
            NodeCmd::Prompt {
                fence,
                input,
                interject: false,
                bridge: Some(bridge),
                agent: Some(Box::new(run.agent.clone())),
            },
            last_seq as u64,
        )));
    }
    let start = start_session(
        tx,
        fence.clone(),
        run.lane.role,
        &run.agent,
        node,
        resume,
        bridge,
        input,
    )?;
    Ok(Some((
        fence,
        NodeCmd::StartSession(Box::new(start)),
        last_seq as u64,
    )))
}

/// The newest session this node had for the lane with the same agent, before `attempt` (§5: the Mac
/// resumes its own generation). Another agent's session id means nothing to this one.
pub(crate) fn resume_ref(
    tx: &WriteTx<'_>,
    lane: &LaneId,
    node: &DeviceId,
    attempt: Attempt,
    agent_json: &str,
) -> rusqlite::Result<Option<String>> {
    tx.query_row(
        "SELECT session_ref FROM lane_sessions
         WHERE lane = ?1 AND node_id = ?2 AND session_ref IS NOT NULL AND attempt < ?3
           AND attempt > COALESCE(
               (SELECT MAX(attempt) FROM lane_sessions WHERE lane = ?1 AND close_reason = 'rewound'),
               0
           )
           AND json_extract(agent_json, '$.agent') = json_extract(?4, '$.agent')
         ORDER BY attempt DESC LIMIT 1",
        params![lane.0, node.0, attempt, agent_json],
        |r| r.get(0),
    )
    .optional()
}

/// Signs a bridge token for `facts` and records its row in `bridge_tokens` (only the hash).
pub(super) fn issue_bridge(
    tx: &WriteTx<'_>,
    tokens: Option<&crate::mcp::TokenAuthority>,
    facts: &RunTokenFacts<'_>,
    ttl: i64,
) -> Result<BridgeGrant, LaneError> {
    let scope = self_scope(facts.origin_kind, facts.venue);
    // Signed by the MCP authority when there is one, so the service verifies it; the row below is
    // what it checks the live run against. A hub without MCP still records an (unusable) token.
    let (secret, token_hash, expires_at) = match tokens {
        Some(auth) => {
            let signed = auth.sign(facts, tx.now(), ttl).map_err(|e| {
                // Only the OS RNG or JSON can fail here; the run backs off and retries.
                LaneError::Store(crate::store::StoreError::Io(std::io::Error::other(
                    format!("bridge token: {e}"),
                )))
            })?;
            (signed.token, signed.token_hash, signed.expires_at)
        }
        None => {
            let secret = SecretToken(B64URL.encode(crate::api::random_secret()));
            let hash = hex::encode(Sha256::digest(secret.0.as_bytes()));
            (secret, hash, tx.now() + ttl)
        }
    };
    tx.execute(
        "INSERT INTO bridge_tokens(token_hash, lane, run_id, origin_kind, venue, self_scope, epoch, attempt,
                                   node_id, issued_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            token_hash,
            facts.lane.0,
            facts.run.0,
            wire_str(&facts.origin_kind),
            venue_str(facts.venue),
            wire_str(&scope),
            facts.epoch.map(|e| e as i64),
            facts.attempt,
            facts.node.0,
            tx.now(),
            expires_at
        ],
    )?;
    Ok(BridgeGrant {
        token: secret,
        expires_at,
    })
}

/// The `StartSession` for a new session on `fence.lane`: workdir, mode, persona, handoff text and
/// progress as the lane has them now. A warm session (`NodeCmd::WarmSession`) is built the same way,
/// so the run that later takes it over finds what it would have opened itself.
#[allow(clippy::too_many_arguments)]
pub(super) fn start_session(
    tx: &WriteTx<'_>,
    fence: Fence,
    role: RoleName,
    agent: &AgentSpec,
    node: &DeviceId,
    resume: Option<String>,
    bridge: BridgeGrant,
    input: TurnInput,
) -> Result<StartSession, LaneError> {
    let lane = fence.lane.0.clone();
    let workdir: Option<String> = tx.query_row(
        "SELECT workdir_json FROM lanes WHERE id = ?1",
        [&lane],
        |r| r.get(0),
    )?;
    let workdir: Option<WorkdirView> = workdir.and_then(|w| serde_json::from_str(&w).ok());
    let preferred = is_preferred(tx, node)?;
    let mode = match role_mode(role) {
        RoleMode::Session(m) => m,
        RoleMode::OneShot => SessionMode::ReadOnly,
    };
    let head = last_head(tx, &lane)?;
    Ok(StartSession {
        fence,
        role,
        agent: agent.clone(),
        mode,
        workdir: WorkdirSpec {
            // A node other than the one holding the directory pulls from the remote (D19).
            path: workdir
                .as_ref()
                .filter(|w| w.node.as_ref().is_none_or(|n| n == node))
                .map(|w| w.path.clone()),
            remote: head.as_ref().and_then(|h| remote_of(&h.repo)),
            branch: workdir
                .as_ref()
                .and_then(|w| w.branch.clone())
                .or_else(|| head.as_ref().and_then(|h| h.branch.clone())),
            worktree: workdir.as_ref().is_some_and(|w| w.worktree),
        },
        resume,
        injection: Injection {
            system: persona(role, &lane),
            resume_context: handoff_text(tx, &lane)?,
            // TODO(node-rules-progress): field as on that branch; drop this note once it merges.
            progress: crate::api::views::progress(tx, &lane)?,
        },
        bridge,
        input,
        headless: !preferred,
    })
}

fn venue_str(v: Venue) -> &'static str {
    match v {
        Venue::Client => "client",
        Venue::Dm => "dm",
        Venue::Group => "group",
        Venue::Workbench => "workbench",
    }
}

/// `HeadState.repo` is the sanitised `origin` URL when the repo has one, else a local path; only the
/// former is something another machine can clone (D19).
fn remote_of(repo: &str) -> Option<String> {
    let looks_remote = repo.contains("://")
        || (!repo.starts_with('/') && !repo.starts_with('.') && repo.contains(':'));
    looks_remote.then(|| repo.to_owned())
}

fn last_head(tx: &WriteTx<'_>, lane: &str) -> rusqlite::Result<Option<HeadState>> {
    Ok(tx
        .prepare_cached(
            "SELECT head_json FROM runs WHERE lane = ?1 AND head_json IS NOT NULL
             ORDER BY COALESCE(ended_at, started_at) DESC, rowid DESC LIMIT 1",
        )?
        .query_row([lane], |r| r.get::<_, String>(0))
        .optional()?
        .and_then(|h| serde_json::from_str(&h).ok()))
}

/// The best-ranked seat node is "preferred"; everyone else runs headless (D19).
fn is_preferred(tx: &WriteTx<'_>, node: &DeviceId) -> rusqlite::Result<bool> {
    let first: Option<String> = tx
        .query_row(
            "SELECT id FROM devices WHERE role = 'node' AND removed_at IS NULL AND seat_rank IS NOT NULL
             ORDER BY seat_rank, id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(first.as_deref() == Some(node.0.as_str()))
}

fn persona(role: RoleName, lane: &str) -> String {
    if lane == crate::lane::MAIN_LANE && role == RoleName::Main {
        return "UnTread lane console:main, role main (owner steward & companion). \
                You can do work directly or delegate parallel/isolated subtasks via untread MCP \
                `thread_launch` (`delegate: true`), inspect them with `thread_list`/`thread_read`, \
                and steer them with `thread_send`; completed or waiting delegates report back passively. \
                Messages to other people go through the untread MCP `send` tool; they queue for approval \
                and are not sent yet when it returns."
            .to_owned();
    }
    format!(
        "UnTread lane {lane}, role {}. Messages to other people go through the untread MCP `send` tool; \
         they queue for approval and are not sent yet when it returns.",
        wire_str(&role)
    )
}

/// Goal + progress + branch and commit ranges + unpushed changes + files only on the old holder (from
/// its `StaleReport`), within a fixed budget. Code-built, so a model never summarises away the goal
/// (12 §1, §4.7). The structured progress also goes out as `Injection.progress`; this text is the
/// fallback for nodes that only read `resume_context`.
pub(crate) fn handoff_text(tx: &WriteTx<'_>, lane: &str) -> rusqlite::Result<Option<String>> {
    let mut out = String::new();
    if let Some((goal, done, next, constraints)) = tx
        .query_row(
            "SELECT goal, done, next, constraints FROM progress WHERE lane = ?1 ORDER BY version DESC LIMIT 1",
            [lane],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)),
        )
        .optional()?
    {
        out.push_str(&format!(
            "## Goal\n{goal}\n## Done\n{done}\n## Next\n{next}\n## Constraints\n{constraints}\n"
        ));
    }
    let segs: Vec<SegRow> = tx
        .prepare_cached(
            "SELECT node_id, slot, repo, branch, base_commit, head_commit, unpushed_json, local_only_json
             FROM exec_segments WHERE lane = ?1 ORDER BY started_at DESC, id DESC LIMIT 4",
        )?
        .query_map([lane], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    if !segs.is_empty() {
        out.push_str("## Segments (newest first)\n");
        for (node, slot, repo, branch, base, head, unpushed, local_only) in segs {
            out.push_str(&format!(
                "- {node} ({slot}) {} {} {}..{}\n",
                repo.unwrap_or_default(),
                branch.unwrap_or_default(),
                base.unwrap_or_default(),
                head.unwrap_or_default()
            ));
            let unpushed: Vec<HeadState> = serde_json::from_str(&unpushed).unwrap_or_default();
            for h in unpushed {
                out.push_str(&format!(
                    "  - not pushed on the previous holder: {} {} ahead {}, dirty {}\n",
                    h.repo,
                    h.branch.unwrap_or_default(),
                    h.ahead,
                    h.dirty.len()
                ));
            }
            let local: Vec<String> = serde_json::from_str(&local_only).unwrap_or_default();
            for f in local {
                out.push_str(&format!(
                    "  - only on the previous holder, not in git (waiting for that machine / 等 Mac): {f}\n"
                ));
            }
        }
    }
    if out.is_empty() {
        return Ok(None);
    }
    if out.len() > HANDOFF_BUDGET {
        let mut cut = HANDOFF_BUDGET;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    Ok(Some(out))
}

/// A verified `StaleReport` lands on the segments the handoff opened for its lane: what was not pushed
/// and what exists only on the old holder show up in the next handoff text, marked「等 Mac」.
pub(super) fn apply_stale(
    tx: &WriteTx<'_>,
    handoff: &str,
    r: &StaleReport,
) -> rusqlite::Result<()> {
    if r.unpushed.is_empty() && r.local_only.is_empty() {
        return Ok(());
    }
    tx.execute(
        "UPDATE exec_segments
         SET unpushed_json = CASE WHEN ?3 = '[]' THEN unpushed_json ELSE ?3 END,
             local_only_json = CASE WHEN ?4 = '[]' THEN local_only_json ELSE ?4 END
         WHERE handoff_id = ?1 AND lane = ?2",
        params![
            handoff,
            r.lane.0,
            serde_json::to_string(&r.unpushed).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(&r.local_only).unwrap_or_else(|_| "[]".into())
        ],
    )?;
    Ok(())
}

pub(super) async fn interject(hub: NodeHub, req: InterjectRequest) {
    let placed = lock(&hub.inner.runs).get(&req.fence.run).cloned();
    let input = joined(&req.inputs);
    let sent = match placed {
        Some(p) => {
            push_attachments(&hub, &p.node, &input.attachments)
                .await
                .is_ok()
                && hub.send_cmd(
                    &p.node,
                    NodeCmd::Prompt {
                        fence: req.fence.clone(),
                        input,
                        interject: true,
                        bridge: None,
                        agent: None,
                    },
                    Pending::Interject(req.clone()),
                )
        }
        None => false,
    };
    if !sent {
        not_applied(&hub, &req).await;
    }
}

/// Why a turn's attachments could not be sent ahead of it.
#[derive(Debug)]
pub(super) enum PushError {
    /// The node's link is gone or closed: try again later like any undelivered run.
    Unreachable,
    /// The blob is not (or no longer) in the hub's store: retrying can't help.
    Missing(String),
}

fn cmd_attachments(cmd: &NodeCmd) -> &[ut_protocol::api::types::BlobRef] {
    match cmd {
        NodeCmd::StartSession(s) => &s.input.attachments,
        NodeCmd::Prompt { input, .. } => &input.attachments,
        _ => &[],
    }
}

/// Streams each distinct blob in `blobs` from the hub store to `node` as `HubToNode::Blob` chunks
/// (G3: one chunk per message), in order, before the command that names them. The node keeps
/// unrequested chunks in `received_blobs`, where the turn picks them up.
pub(super) async fn push_attachments(
    hub: &NodeHub,
    node: &DeviceId,
    blobs: &[ut_protocol::api::types::BlobRef],
) -> Result<(), PushError> {
    if blobs.is_empty() {
        return Ok(());
    }
    let Some(dir) = hub.api().map(|a| a.opts().blobs_dir.clone()) else {
        return Err(PushError::Missing("this hub has no blob store".into()));
    };
    let out = lock(&hub.inner.links).get(node).map(|l| l.out.clone());
    let Some(out) = out else {
        return Err(PushError::Unreachable);
    };
    let mut sent: Vec<&ut_protocol::api::types::BlobRef> = Vec::new();
    for blob in blobs {
        if sent.contains(&blob) {
            continue;
        }
        sent.push(blob);
        let mut offset = 0;
        loop {
            let (d, b) = (dir.clone(), blob.clone());
            let chunk =
                tokio::task::spawn_blocking(move || crate::api::blobs::read_chunk(&d, &b, offset))
                    .await
                    .map_err(|e| PushError::Missing(format!("reading {blob}: {e}")))?
                    .map_err(|e| PushError::Missing(format!("attachment {blob}: {}", e.message)))?;
            let done = chunk.done;
            offset = (chunk.offset + ut_protocol::STREAM_CHUNK_BYTES as u64).min(chunk.total);
            out.send(HubToNode::Blob(chunk))
                .await
                .map_err(|_| PushError::Unreachable)?;
            if done {
                break;
            }
        }
    }
    Ok(())
}

/// Ends a run that can never be delivered (its attachment is gone): failed, inputs closed, and the
/// reason on the run for the timeline.
async fn fail_run(hub: &NodeHub, run: &RunId, why: &str) {
    lock(&hub.inner.starting).remove(run);
    lock(&hub.inner.runs).remove(run);
    let (r, why) = (run.clone(), why.to_owned());
    let res = hub
        .store()
        .write(move |tx| {
            end_run(
                tx,
                &r,
                &RunEnd {
                    stop_reason: Some(why),
                    ..RunEnd::new(RunStatus::Failed)
                },
            )
            .map_err(store_err)
        })
        .await;
    if let Err(e) = res {
        tracing::warn!(run = %run, error = %e, "failing an undeliverable run failed");
    }
}

/// The node can't take the interjection: each input queues for the next run ("下一轮带上").
pub(super) async fn not_applied(hub: &NodeHub, req: &InterjectRequest) {
    let req = req.clone();
    let res = hub
        .store()
        .write(move |tx| {
            for i in &req.inputs {
                let _ = interject_result(tx, &req.fence, &i.id, false).map_err(store_err)?;
            }
            Ok::<_, StoreError>(())
        })
        .await;
    if let Err(e) = res {
        tracing::warn!(error = %e, "settling interjection failed");
    }
}
