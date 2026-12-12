//! Seat state machine, hub side (`docs/tech/v030/seat-state-machine.md`).
//!
//! - The hub is the only writer: [`tick`] runs in one write transaction and returns the grants and
//!   revokes to send after the commit (§2).
//! - Implemented transitions: T1 (vacant → filled: preferred node first, then the slot it can run), T2 /
//!   T3 (holder lost, 60 s without heartbeat; a new holder that has agy ready goes back to `primary`), T4
//!   (preferred node stable for `return_stable_ms` → draining, or straight to T6 when idle), a minimal T5
//!   (holding `fallback` while some node's agy probes ready → draining towards `primary`), T6 (switch at
//!   the turn boundary with the reverse handoff), T7 (draining target dropped or no longer able), T11
//!   (restart: state from the row, "online since" from live connections only). E4 / E8 (the session
//!   supervisor's health verdicts) feed T8–T10 and T13–T17 and are not wired yet; E5 here is only the
//!   probe result the node reports.
//! - Runs cut off by a handoff are carried over ([`carry_over`]): one that never produced an event re-runs
//!   its inputs; one that did (or had side effects) gets an exclusive "continue" input with the handoff
//!   text instead, so the new holder picks the work up rather than starting it again (§4.1 / §4.2).
//! - Every epoch change goes through [`handoff`], which also does the fallback-period bookkeeping (S13):
//!   one code path for every transition.

use rusqlite::{OptionalExtension, params};
use ut_protocol::api::types::{
    AgentId, AgentProbe, AgentSlot, AgentSpec, DeviceId, Epoch, LaneId, Origin, OriginKind, RunId,
    TsMs,
};
use ut_protocol::api::views::RunStatus;
use ut_protocol::node::{HeadState, SeatGrant};

use crate::lane::{
    InputKind, InputPayload, LaneError, LaneEvent, RunEnd, end_run, post_in_tx, wire_parse,
    wire_str,
};
use crate::store::{WriteTx, ids};

/// Longest original request quoted into a "continue" input.
const CONTINUE_QUOTE_BUDGET: usize = 4 * 1024;

/// Timings (README Q6; ※ defaults).
#[derive(Debug, Clone)]
pub struct SeatConfig {
    /// E1: holder silent this long → take the seat away.
    pub takeover_ms: i64,
    /// E3 base: preferred node online this long → switch back.
    pub return_stable_ms: i64,
    /// Backoff cap for `return_stable_ms`.
    pub return_stable_cap_ms: i64,
    /// A lane parked on a glance / ask card this long counts as idle for E6.
    pub drain_wait_ms: i64,
    /// Window and count of preferred-node losses that double `return_stable_ms` (Q3).
    pub loss_window_ms: i64,
    pub loss_count: usize,
    /// Stable this long on the preferred node → backoff resets.
    pub backoff_reset_ms: i64,
}

impl Default for SeatConfig {
    fn default() -> Self {
        Self {
            takeover_ms: 60_000,
            return_stable_ms: 120_000,
            return_stable_cap_ms: 900_000,
            drain_wait_ms: 300_000,
            loss_window_ms: 30 * 60_000,
            loss_count: 3,
            backoff_reset_ms: 2 * 60 * 60_000,
        }
    }
}

/// What the hub knows about one paired node right now.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeFact {
    pub id: DeviceId,
    pub online: bool,
    /// Last heartbeat (or connect, or hub start for nodes not seen since).
    pub last_heartbeat: TsMs,
    /// Start of the current connection; `None` while offline.
    pub online_since: Option<TsMs>,
    pub seat_rank: Option<u32>,
    pub probes: Vec<AgentProbe>,
}

/// Agents the two slots run (roles `main` / `fallback`).
#[derive(Debug, Clone, PartialEq)]
pub struct SlotAgents {
    pub primary: AgentSpec,
    pub fallback: AgentSpec,
}

impl SlotAgents {
    pub fn get(&self, slot: AgentSlot) -> &AgentSpec {
        match slot {
            AgentSlot::Primary => &self.primary,
            AgentSlot::Fallback => &self.fallback,
        }
    }
}

/// Sent after the commit.
#[derive(Debug, Clone, PartialEq)]
pub enum SeatOut {
    Revoke { node: DeviceId, epoch: Epoch },
    Grant { node: DeviceId, grant: SeatGrant },
}

#[derive(Debug, Clone)]
struct Row {
    epoch: Epoch,
    phase: String,
    holder: Option<DeviceId>,
    slot: AgentSlot,
    since: TsMs,
    target: Option<(DeviceId, AgentSlot)>,
    preferred_online_since: Option<TsMs>,
    return_stable_ms: i64,
    losses: Vec<TsMs>,
    fallback_handoff: Option<String>,
}

/// Creates the seat row (vacant, epoch 0) if missing.
pub fn ensure_row(tx: &WriteTx<'_>, agents: &SlotAgents, cfg: &SeatConfig) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "INSERT OR IGNORE INTO seat(role, epoch, phase, slot, agent_json, since, return_stable_ms, updated_at)
         VALUES ('main', 0, 'vacant', 'primary', ?1, ?2, ?3, ?2)",
    )?
    .execute(params![
        serde_json::to_string(&agents.primary).unwrap_or_default(),
        tx.now(),
        cfg.return_stable_ms
    ])?;
    Ok(())
}

fn load(tx: &WriteTx<'_>) -> rusqlite::Result<Row> {
    tx.query_row(
        "SELECT epoch, phase, holder_node, slot, since, target_node, target_slot, preferred_online_since,
                return_stable_ms, preferred_losses_json, fallback_handoff_id
         FROM seat WHERE role = 'main'",
        [],
        |r| {
            let target = match (r.get::<_, Option<String>>(5)?, r.get::<_, Option<String>>(6)?) {
                (Some(n), Some(s)) => Some((DeviceId(n), wire_parse(&s).unwrap_or(AgentSlot::Primary))),
                _ => None,
            };
            Ok(Row {
                epoch: r.get::<_, i64>(0)? as Epoch,
                phase: r.get(1)?,
                holder: r.get::<_, Option<String>>(2)?.map(DeviceId),
                slot: wire_parse(&r.get::<_, String>(3)?).unwrap_or(AgentSlot::Primary),
                since: r.get(4)?,
                target,
                preferred_online_since: r.get(7)?,
                return_stable_ms: r.get(8)?,
                losses: serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default(),
                fallback_handoff: r.get(10)?,
            })
        },
    )
}

fn unavailable(tx: &WriteTx<'_>, node: &DeviceId, agent: &AgentId) -> rusqlite::Result<bool> {
    Ok(tx
        .prepare_cached("SELECT state FROM agent_health WHERE node_id = ?1 AND agent = ?2")?
        .query_row(params![node.0, agent.0], |r| r.get::<_, String>(0))
        .optional()?
        .is_some_and(|s| s == "unavailable"))
}

/// 「可接」for a slot (§1): online, ranked, agent probed ready and not unavailable; non-preferred nodes
/// must also run headless (D19).
fn can_take(
    tx: &WriteTx<'_>,
    n: &NodeFact,
    slot: AgentSlot,
    preferred: bool,
    agents: &SlotAgents,
) -> rusqlite::Result<bool> {
    if !n.online || n.seat_rank.is_none() {
        return Ok(false);
    }
    let agent = &agents.get(slot).agent;
    let Some(p) = n.probes.iter().find(|p| &p.agent == agent && p.ready) else {
        return Ok(false);
    };
    if !preferred && !p.capabilities.headless {
        return Ok(false);
    }
    Ok(!unavailable(tx, &n.id, agent)?)
}

/// Seat nodes in preference order (`seat_rank`, then id — Q12).
fn ranked(facts: &[NodeFact]) -> Vec<&NodeFact> {
    let mut v: Vec<&NodeFact> = facts.iter().filter(|n| n.seat_rank.is_some()).collect();
    v.sort_by(|a, b| (a.seat_rank, &a.id.0).cmp(&(b.seat_rank, &b.id.0)));
    v
}

/// The preferred node: the best-ranked node that can take some slot.
fn preferred<'a>(
    tx: &WriteTx<'_>,
    facts: &'a [NodeFact],
    agents: &SlotAgents,
) -> rusqlite::Result<Option<&'a NodeFact>> {
    for n in ranked(facts) {
        if can_take(tx, n, AgentSlot::Primary, true, agents)?
            || can_take(tx, n, AgentSlot::Fallback, true, agents)?
        {
            return Ok(Some(n));
        }
    }
    Ok(None)
}

/// Best node that can take `slot`, skipping `exclude`.
fn pick(
    tx: &WriteTx<'_>,
    facts: &[NodeFact],
    slot: AgentSlot,
    pref: Option<&DeviceId>,
    exclude: Option<&DeviceId>,
    agents: &SlotAgents,
) -> rusqlite::Result<Option<DeviceId>> {
    for n in ranked(facts) {
        if Some(&n.id) == exclude {
            continue;
        }
        if can_take(tx, n, slot, Some(&n.id) == pref, agents)? {
            return Ok(Some(n.id.clone()));
        }
    }
    Ok(None)
}

/// E6: no seat lane is mid-turn (a turn parked on a card for `drain_wait_ms` counts as idle).
pub fn seat_idle(tx: &WriteTx<'_>, now: TsMs, cfg: &SeatConfig) -> rusqlite::Result<bool> {
    let busy: i64 = tx.query_row(
        "SELECT COUNT(*) FROM runs r JOIN lanes l ON l.id = r.lane
         WHERE r.status IN ('starting', 'running') AND r.epoch IS NOT NULL
           AND l.kind IN ('main', 'general') AND l.role IN ('main', 'fallback')
           AND NOT EXISTS (SELECT 1 FROM approvals a
                           WHERE a.run_id = r.id AND a.status = 'pending' AND a.kind IN ('glance', 'ask')
                             AND a.created_at <= ?1)",
        [now - cfg.drain_wait_ms],
        |r| r.get(0),
    )?;
    Ok(busy == 0)
}

/// One pass of the state machine. Returns what to tell nodes after the commit.
pub fn tick(
    tx: &WriteTx<'_>,
    now: TsMs,
    facts: &[NodeFact],
    agents: &SlotAgents,
    cfg: &SeatConfig,
) -> Result<Vec<SeatOut>, LaneError> {
    ensure_row(tx, agents, cfg)?;
    let mut row = load(tx)?;
    // A node silent past the takeover time can't take anything, even if its link has not dropped yet:
    // otherwise the seat E1 just moved away would be handed straight back to it.
    let fresh: Vec<NodeFact> = facts
        .iter()
        .map(|n| {
            let mut n = n.clone();
            if now - n.last_heartbeat > cfg.takeover_ms {
                n.online = false;
                n.online_since = None;
            }
            n
        })
        .collect();
    let silent_of = |id: &DeviceId| {
        facts
            .iter()
            .find(|n| &n.id == id)
            .is_none_or(|n| now - n.last_heartbeat > cfg.takeover_ms)
    };
    let facts = &fresh[..];
    let pref = preferred(tx, facts, agents)?;
    let pref_id = pref.map(|p| p.id.clone());
    let best_rank_id = ranked(facts).first().map(|n| n.id.clone());

    // Mirror "preferred online since" for the UI; it comes from the live connection, so a disconnect
    // or a hub restart starts the count again (T11, Q3).
    let pos = pref
        .filter(|p| Some(&p.id) != row.holder.as_ref())
        .and_then(|p| p.online_since);
    if pos != row.preferred_online_since {
        tx.execute(
            "UPDATE seat SET preferred_online_since = ?1, updated_at = ?2 WHERE role = 'main'",
            params![pos, now],
        )?;
        row.preferred_online_since = pos;
    }

    // E1: the holder went silent.
    if let Some(holder) = row.holder.clone()
        && silent_of(&holder)
    {
        if Some(&holder) == best_rank_id.as_ref() {
            note_preferred_loss(tx, &mut row, now, cfg)?;
        }
        let same = pick(tx, facts, row.slot, pref_id.as_ref(), Some(&holder), agents)?;
        let other_slot = flip(row.slot);
        let to = match same {
            // Slot kept if it can be (§4 T2), except that a new holder with agy ready ends the
            // fallback period rather than carrying it on.
            Some(n) => {
                let back = row.slot == AgentSlot::Fallback
                    && facts.iter().find(|f| f.id == n).is_some_and(|f| {
                        can_take(
                            tx,
                            f,
                            AgentSlot::Primary,
                            Some(&f.id) == pref_id.as_ref(),
                            agents,
                        )
                        .unwrap_or(false)
                    });
                Some((n, if back { AgentSlot::Primary } else { row.slot }))
            }
            None => pick(
                tx,
                facts,
                other_slot,
                pref_id.as_ref(),
                Some(&holder),
                agents,
            )?
            .map(|n| (n, other_slot)),
        };
        // T2 with a node, T3 without: either way the old epoch is fenced off.
        return handoff(tx, &row, to, "holder_lost", true, agents, now);
    }

    match row.phase.as_str() {
        "vacant" => {
            // T1 (§4): the preferred node first, then the slot — `primary` if agy can run there, else
            // `fallback` (which starts a fallback period).
            if let Some(p) = pref {
                let slot = if can_take(tx, p, AgentSlot::Primary, true, agents)? {
                    AgentSlot::Primary
                } else {
                    AgentSlot::Fallback
                };
                return handoff(
                    tx,
                    &row,
                    Some((p.id.clone(), slot)),
                    "vacant_filled",
                    false,
                    agents,
                    now,
                );
            }
        }
        "active" => {
            backoff_reset(tx, &mut row, pref_id.as_ref(), now, cfg)?;
            // E4: a real turn can mark the primary agent unavailable. Move to the fallback
            // slot at the next safe boundary, using the same epoch-changing path as node loss.
            if row.slot == AgentSlot::Primary
                && row.holder.as_ref().is_some_and(|holder| {
                    unavailable(tx, holder, &agents.primary.agent).unwrap_or(false)
                })
            {
                if let Some(n) = pick(
                    tx,
                    facts,
                    AgentSlot::Fallback,
                    pref_id.as_ref(),
                    None,
                    agents,
                )? {
                    return handoff(
                        tx,
                        &row,
                        Some((n, AgentSlot::Fallback)),
                        "primary_down",
                        false,
                        agents,
                        now,
                    );
                }
                tx.execute(
                    "UPDATE seat SET phase = 'blocked', blocked_on_json = ?1, updated_at = ?2
                     WHERE role = 'main'",
                    params![
                        serde_json::json!([{"kind":"primary_agent"}]).to_string(),
                        now
                    ],
                )?;
                return Ok(Vec::new());
            }
            // E5 → T5 (probe-only): holding `fallback` while some node can run agy → back to `primary`
            // at the turn boundary. Picked by rank, so when T4 would also fire this is the same target.
            if row.slot == AgentSlot::Fallback
                && let Some(n) = pick(
                    tx,
                    facts,
                    AgentSlot::Primary,
                    pref_id.as_ref(),
                    None,
                    agents,
                )?
            {
                if seat_idle(tx, now, cfg)? {
                    return handoff(
                        tx,
                        &row,
                        Some((n, AgentSlot::Primary)),
                        "primary_back",
                        false,
                        agents,
                        now,
                    );
                }
                tx.execute(
                    "UPDATE seat SET phase = 'draining', target_node = ?1, target_slot = 'primary',
                                     target_reason = 'primary_back', updated_at = ?2
                     WHERE role = 'main'",
                    params![n.0, now],
                )?;
                return Ok(Vec::new());
            }
            // E3 → T4: the preferred node has been back long enough and can take the current slot.
            if let Some(p) = pref
                && Some(&p.id) != row.holder.as_ref()
                && p.online_since
                    .is_some_and(|s| now - s >= row.return_stable_ms)
                && can_take(tx, p, row.slot, true, agents)?
            {
                if seat_idle(tx, now, cfg)? {
                    // Holder idle: no need to drain (T4 → T6 at once).
                    return handoff(
                        tx,
                        &row,
                        Some((p.id.clone(), row.slot)),
                        "preferred_back",
                        false,
                        agents,
                        now,
                    );
                }
                tx.execute(
                    "UPDATE seat SET phase = 'draining', target_node = ?1, target_slot = ?2,
                                     target_reason = 'preferred_back', updated_at = ?3
                     WHERE role = 'main'",
                    params![p.id.0, wire_str(&row.slot), now],
                )?;
            }
        }
        "draining" => {
            let Some((target, slot)) = row.target.clone() else {
                clear_target(tx, now)?;
                return Ok(Vec::new());
            };
            let tfact = facts.iter().find(|n| n.id == target);
            let still = match tfact {
                Some(t) => can_take(tx, t, slot, Some(&t.id) == pref_id.as_ref(), agents)?,
                None => false,
            };
            if !still {
                // T7: target dropped (or can no longer take it): stay where we are.
                clear_target(tx, now)?;
            } else if seat_idle(tx, now, cfg)? {
                // E6 → T6: turn boundary reached.
                let reason = if slot == AgentSlot::Primary && row.slot == AgentSlot::Fallback {
                    "primary_back"
                } else {
                    "preferred_back"
                };
                // T6 itself waits for E6 (S5): only `seat_idle` gets us here.
                return handoff(tx, &row, Some((target, slot)), reason, false, agents, now);
            }
        }
        // `blocked` is entered only through E4 (not wired); E1 above still applies.
        _ => {}
    }
    Ok(Vec::new())
}

fn flip(s: AgentSlot) -> AgentSlot {
    match s {
        AgentSlot::Primary => AgentSlot::Fallback,
        AgentSlot::Fallback => AgentSlot::Primary,
    }
}

fn clear_target(tx: &WriteTx<'_>, now: TsMs) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE seat SET phase = 'active', target_node = NULL, target_slot = NULL, target_reason = NULL,
                         updated_at = ?1
         WHERE role = 'main'",
        [now],
    )?;
    Ok(())
}

/// Q3 backoff: 3 losses of the preferred node within 30 min double the stable time (cap 15 min).
fn note_preferred_loss(
    tx: &WriteTx<'_>,
    row: &mut Row,
    now: TsMs,
    cfg: &SeatConfig,
) -> rusqlite::Result<()> {
    row.losses.retain(|t| now - t < cfg.loss_window_ms);
    row.losses.push(now);
    if row.losses.len() >= cfg.loss_count {
        row.return_stable_ms = (row.return_stable_ms * 2).min(cfg.return_stable_cap_ms);
        row.losses.clear();
    }
    tx.execute(
        "UPDATE seat SET preferred_losses_json = ?1, return_stable_ms = ?2 WHERE role = 'main'",
        params![
            serde_json::to_string(&row.losses).unwrap_or_default(),
            row.return_stable_ms
        ],
    )?;
    Ok(())
}

fn backoff_reset(
    tx: &WriteTx<'_>,
    row: &mut Row,
    pref: Option<&DeviceId>,
    now: TsMs,
    cfg: &SeatConfig,
) -> rusqlite::Result<()> {
    if row.return_stable_ms > cfg.return_stable_ms
        && row.holder.as_ref() == pref
        && now - row.since >= cfg.backoff_reset_ms
    {
        row.return_stable_ms = cfg.return_stable_ms;
        row.losses.clear();
        tx.execute(
            "UPDATE seat SET return_stable_ms = ?1, preferred_losses_json = '[]' WHERE role = 'main'",
            [row.return_stable_ms],
        )?;
    }
    Ok(())
}

/// Seat lanes (`policy::is_seat_lane`) that are not archived.
fn seat_lanes(tx: &WriteTx<'_>) -> rusqlite::Result<Vec<String>> {
    tx.prepare_cached(
        "SELECT id FROM lanes WHERE kind IN ('main', 'general') AND role IN ('main', 'fallback')
                              AND archived = 0",
    )?
    .query_map([], |r| r.get(0))?
    .collect()
}

/// Newest reported HEAD on a lane (`runs.head_json` from `TurnEnded`).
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

/// The one place an epoch changes (§2): seat row, handoff record, fencing, token revocation, cards,
/// new exec segments, and the fallback-period bookkeeping (S13), all in the caller's transaction.
fn handoff(
    tx: &WriteTx<'_>,
    row: &Row,
    to: Option<(DeviceId, AgentSlot)>,
    reason: &str,
    immediate: bool,
    agents: &SlotAgents,
    now: TsMs,
) -> Result<Vec<SeatOut>, LaneError> {
    let old = row.epoch;
    let epoch = old + 1;
    let id = ids::new_id("ho");
    let to_slot = to.as_ref().map_or(row.slot, |t| t.1);
    let agent = agents.get(to_slot).clone();
    tx.execute(
        "UPDATE seat SET epoch = ?1, phase = ?2, holder_node = ?3, slot = ?4, agent_json = ?5, since = ?6,
                         target_node = NULL, target_slot = NULL, target_reason = NULL,
                         blocked_on_json = '[]', last_handoff_id = ?7, updated_at = ?6
         WHERE role = 'main'",
        params![
            epoch as i64,
            if to.is_some() { "active" } else { "vacant" },
            to.as_ref().map(|t| t.0 .0.as_str()),
            wire_str(&to_slot),
            serde_json::to_string(&agent)?,
            now,
            id
        ],
    )?;
    tx.execute(
        "INSERT INTO seat_handoffs(id, from_epoch, to_epoch, reason, from_node, to_node, from_slot, to_slot,
                                   created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            id,
            old as i64,
            epoch as i64,
            reason,
            row.holder.as_ref().map(|h| h.0.as_str()),
            to.as_ref().map(|t| t.0 .0.as_str()),
            wire_str(&row.slot),
            wire_str(&to_slot),
            now
        ],
    )?;

    // Old-epoch runs: fenced, and carried over to the new holder (see `carry_over`).
    let runs: Vec<String> = tx
        .prepare_cached(
            "SELECT id FROM runs WHERE status IN ('starting', 'running') AND epoch = ?1",
        )?
        .query_map([old as i64], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for run in &runs {
        // Cards first: immediate switch → void (nobody left to answer); boundary → forwarded (§5, S10).
        let sql = if immediate {
            "UPDATE approvals SET status = 'voided' WHERE run_id = ?1 AND status = 'pending'
                                                     AND kind IN ('glance', 'ask')"
        } else {
            "UPDATE approvals SET forwarded = 1 WHERE run_id = ?1 AND status = 'pending'
                                                AND kind IN ('glance', 'ask')"
        };
        tx.execute(sql, [run])?;
        carry_over(
            tx,
            &RunId(run.clone()),
            RunStatus::Fenced,
            "epoch_changed",
            "the seat moved to another node or agent",
        )?;
    }
    // S9: old-epoch bridge tokens die with the epoch.
    tx.execute(
        "UPDATE bridge_tokens SET revoked_at = ?1, revoke_reason = 'epoch_changed'
         WHERE epoch = ?2 AND revoked_at IS NULL",
        params![now, old as i64],
    )?;

    // Exec segments: close the old epoch's, open one per seat lane on the new holder.
    tx.execute(
        "UPDATE exec_segments SET ended_at = ?1 WHERE ended_at IS NULL AND epoch = ?2",
        params![now, old as i64],
    )?;
    if let Some((node, slot)) = &to {
        for lane in seat_lanes(tx)? {
            let head = last_head(tx, &lane)?;
            let attempt = crate::lane::runs::current_attempt(tx, &lane)?;
            let unpushed: Vec<HeadState> = head
                .iter()
                .filter(|h| h.ahead > 0 || !h.dirty.is_empty())
                .cloned()
                .collect();
            tx.execute(
                "INSERT INTO exec_segments(lane, attempt, epoch, slot, agent_json, node_id, repo, branch,
                                           base_commit, handoff_id, unpushed_json, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    lane,
                    attempt,
                    epoch as i64,
                    wire_str(slot),
                    serde_json::to_string(agents.get(*slot))?,
                    node.0,
                    head.as_ref().map(|h| h.repo.as_str()),
                    head.as_ref().and_then(|h| h.branch.as_deref()),
                    head.as_ref().map(|h| h.commit.as_str()),
                    id,
                    serde_json::to_string(&unpushed)?,
                    now
                ],
            )?;
        }
    }

    // S13 bookkeeping, shared by every transition.
    let entering_fallback = to_slot == AgentSlot::Fallback
        && to.is_some()
        && (row.slot != AgentSlot::Fallback || row.holder.is_none())
        && row.fallback_handoff.is_none();
    if entering_fallback {
        tx.execute(
            "UPDATE seat SET fallback_handoff_id = ?1 WHERE role = 'main'",
            [&id],
        )?;
    } else if to_slot == AgentSlot::Primary
        && to.is_some()
        && let Some(period) = &row.fallback_handoff
    {
        create_reviews(tx, period, now)?;
        // D23: each new review becomes a task for the primary agent, in this same transaction.
        super::review::start_tasks(tx, period, agents.get(AgentSlot::Primary))?;
        tx.execute(
            "UPDATE seat SET fallback_handoff_id = NULL WHERE role = 'main'",
            [],
        )?;
    }

    let mut out = Vec::new();
    if let Some(h) = &row.holder {
        out.push(SeatOut::Revoke {
            node: h.clone(),
            epoch: old,
        });
    }
    if let Some((node, slot)) = to {
        out.push(SeatOut::Grant {
            node,
            grant: SeatGrant {
                epoch,
                slot,
                agent,
                handoff: ut_protocol::api::types::HandoffId(id),
            },
        });
    }
    Ok(out)
}

/// One review per (lane, repo) the fallback slot touched during the period (S6): every fallback segment
/// from the period's first epoch on counts, including segments the launcher opened for lanes that first
/// ran inside the period ([`ensure_segment`]) and repos only `TurnEnded.head` revealed ([`note_head`]).
/// Base = the earliest known base in the period, head = the newest head. The unique key makes a repeated
/// recovery signal a no-op.
fn create_reviews(tx: &WriteTx<'_>, period: &str, now: TsMs) -> rusqlite::Result<()> {
    let start: Option<i64> = tx
        .query_row(
            "SELECT to_epoch FROM seat_handoffs WHERE id = ?1",
            [period],
            |r| r.get(0),
        )
        .optional()?;
    let Some(start) = start else {
        return Ok(());
    };
    type Touched = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let touched: Vec<Touched> = tx
        .prepare_cached(
            "SELECT s.lane, s.repo,
                    (SELECT f.branch FROM exec_segments f WHERE f.lane = s.lane AND f.repo = s.repo
                       AND f.slot = 'fallback' AND f.epoch >= ?1 AND f.branch IS NOT NULL
                     ORDER BY f.id DESC LIMIT 1),
                    (SELECT f.base_commit FROM exec_segments f WHERE f.lane = s.lane AND f.repo = s.repo
                       AND f.slot = 'fallback' AND f.epoch >= ?1 AND f.base_commit IS NOT NULL
                     ORDER BY f.id LIMIT 1),
                    (SELECT f.head_commit FROM exec_segments f WHERE f.lane = s.lane AND f.repo = s.repo
                       AND f.slot = 'fallback' AND f.epoch >= ?1 AND f.head_commit IS NOT NULL
                     ORDER BY f.id DESC LIMIT 1)
             FROM exec_segments s
             WHERE s.slot = 'fallback' AND s.epoch >= ?1 AND s.repo IS NOT NULL
             GROUP BY s.lane, s.repo",
        )?
        .query_map([start], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;
    for (lane, repo, branch, base, head) in touched {
        // A segment that never reported a head: the lane's newest head on that repo.
        let head = head.or_else(|| {
            last_head(tx, &lane)
                .ok()
                .flatten()
                .filter(|h| h.repo == repo)
                .map(|h| h.commit)
        });
        let (Some(base), Some(head)) = (base, head) else {
            continue;
        };
        if base == head {
            continue;
        }
        tx.execute(
            "INSERT OR IGNORE INTO reviews(id, handoff_id, lane, repo, branch, base_commit, head_commit, status,
                                           created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8)",
            params![ids::new_id("rv"), period, lane, repo, branch, base, head, now],
        )?;
    }
    Ok(())
}

/// The launcher is about to run a seat lane under `epoch`: make sure the lane has an open segment for it.
/// Handoffs open one per seat lane that existed then; a lane created (or first run) later in the epoch
/// gets its segment here, so work in a fallback period on a new thread is still reviewed (S6).
pub(crate) fn ensure_segment(
    tx: &WriteTx<'_>,
    lane: &LaneId,
    epoch: Epoch,
    node: &DeviceId,
    slot: AgentSlot,
    agent: &AgentSpec,
    attempt: ut_protocol::api::types::Attempt,
) -> Result<(), LaneError> {
    let open: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM exec_segments WHERE lane = ?1 AND epoch = ?2 AND ended_at IS NULL)",
        params![lane.0, epoch as i64],
        |r| r.get(0),
    )?;
    if open {
        return Ok(());
    }
    let head = last_head(tx, &lane.0)?;
    let handoff: Option<String> = tx
        .query_row(
            "SELECT id FROM seat_handoffs WHERE to_epoch = ?1",
            [epoch as i64],
            |r| r.get(0),
        )
        .optional()?;
    tx.execute(
        "INSERT INTO exec_segments(lane, attempt, epoch, slot, agent_json, node_id, repo, branch, base_commit,
                                   handoff_id, started_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            lane.0,
            i64::from(attempt),
            epoch as i64,
            wire_str(&slot),
            serde_json::to_string(agent)?,
            node.0,
            head.as_ref().map(|h| h.repo.as_str()),
            head.as_ref().and_then(|h| h.branch.as_deref()),
            head.as_ref().map(|h| h.commit.as_str()),
            handoff,
            tx.now()
        ],
    )?;
    Ok(())
}

/// `TurnEnded.head` on a seat lane: the open segment learns its repo, branch and head. A segment that
/// started without a known base (a new lane) takes `head~ahead` — the last pushed commit, i.e. where this
/// work branched off the remote — so its review still has a range. If the turn moved to another repo,
/// a new segment for that repo opens next to it.
pub(crate) fn note_head(
    tx: &WriteTx<'_>,
    lane: &LaneId,
    epoch: Epoch,
    head: &HeadState,
) -> Result<(), LaneError> {
    let seg: Option<(i64, Option<String>)> = tx
        .query_row(
            "SELECT id, repo FROM exec_segments WHERE lane = ?1 AND epoch = ?2 AND ended_at IS NULL
             ORDER BY id DESC LIMIT 1",
            params![lane.0, epoch as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((id, repo)) = seg else {
        return Ok(());
    };
    let guessed_base = if head.ahead > 0 {
        format!("{}~{}", head.commit, head.ahead)
    } else {
        head.commit.clone()
    };
    match repo {
        Some(r) if r != head.repo => {
            tx.execute(
                "INSERT INTO exec_segments(lane, attempt, epoch, slot, agent_json, node_id, repo, branch,
                                           base_commit, head_commit, handoff_id, started_at)
                 SELECT lane, attempt, epoch, slot, agent_json, node_id, ?2, ?3, ?4, ?5, handoff_id, ?6
                 FROM exec_segments WHERE id = ?1",
                params![id, head.repo, head.branch, guessed_base, head.commit, tx.now()],
            )?;
        }
        _ => {
            tx.execute(
                "UPDATE exec_segments SET repo = ?2, branch = COALESCE(?3, branch),
                                          base_commit = COALESCE(base_commit, ?4), head_commit = ?5
                 WHERE id = ?1",
                params![id, head.repo, head.branch, guessed_base, head.commit],
            )?;
        }
    }
    Ok(())
}

/// Ends a run the hub had to cut off (seat moved, node lost the run, a fenced turn) and decides how the
/// work goes on:
///
/// - no event yet and nothing noted → the agent never got going: its inputs simply queue again;
/// - otherwise it may already have done things (in the repo, outside the hub) → its inputs close, and
///   one exclusive "continue" input carries the original request plus the handoff text, so whoever runs
///   next continues instead of redoing (§4.1 / §4.2 long-task resilience). Same origin as the run, so its
///   `self/` scope can't change.
///
/// Returns `false` when the run had already ended.
pub(crate) fn carry_over(
    tx: &WriteTx<'_>,
    run: &RunId,
    status: RunStatus,
    stop_reason: &str,
    why: &str,
) -> Result<bool, LaneError> {
    type Row = (String, i64, i64, String, String);
    let row: Option<Row> = tx
        .query_row(
            "SELECT lane, last_event_seq, side_effects, origin_kind, origin_label FROM runs
             WHERE id = ?1 AND status IN ('starting', 'running')",
            [&run.0],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((lane, last_seq, side_effects, origin_kind, origin_label)) = row else {
        return Ok(false);
    };
    if last_seq == 0 && side_effects == 0 {
        return end_run(
            tx,
            run,
            &RunEnd {
                stop_reason: Some(stop_reason.into()),
                requeue: Some(None),
                ..RunEnd::new(status)
            },
        );
    }
    let asked: Vec<String> = tx
        .prepare_cached(
            "SELECT json_extract(payload_json, '$.text') FROM inputs
             WHERE run_id = ?1 AND status = 'processing' ORDER BY id",
        )?
        .query_map([&run.0], |r| r.get::<_, Option<String>>(0))?
        .filter_map(|t| t.transpose())
        .collect::<Result<_, _>>()?;
    let inputs: Vec<i64> = tx
        .prepare_cached("SELECT id FROM inputs WHERE run_id = ?1 AND status = 'processing'")?
        .query_map([&run.0], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let ended = end_run(
        tx,
        run,
        &RunEnd {
            stop_reason: Some(stop_reason.into()),
            ..RunEnd::new(status)
        },
    )?;
    if !ended {
        return Ok(false);
    }
    // The agent had them; the work goes on in the "continue" input, so they are not failures.
    for id in inputs {
        tx.prepare_cached("UPDATE inputs SET status = 'done' WHERE id = ?1")?
            .execute([id])?;
    }
    let mut text = format!(
        "[UnTread] The previous turn on this thread was cut off ({why}). Continue the same task from \
         where it stopped: check the progress record, the handoff notes and the repository state first, \
         and do not redo steps that are already done.\n"
    );
    let mut quoted = asked.join("\n\n");
    if quoted.len() > CONTINUE_QUOTE_BUDGET {
        let mut cut = CONTINUE_QUOTE_BUDGET;
        while !quoted.is_char_boundary(cut) {
            cut -= 1;
        }
        quoted.truncate(cut);
        quoted.push('…');
    }
    if !quoted.is_empty() {
        text.push_str("\n## Original request\n");
        text.push_str(&quoted);
        text.push('\n');
    }
    if let Some(h) = super::launch::handoff_text(tx, &lane)? {
        text.push_str("\n## Handoff\n");
        text.push_str(&h);
    }
    post_in_tx(
        tx,
        &LaneEvent {
            lane: LaneId(lane),
            kind: InputKind::System,
            source: "hub".into(),
            source_msg_id: format!("continue:{}", run.0),
            origin: Origin {
                kind: wire_parse::<OriginKind>(&origin_kind).unwrap_or(OriginKind::System),
                label: origin_label,
            },
            device: None,
            payload: InputPayload {
                text,
                exclusive: true,
                data: serde_json::json!({ "continues": run.0 }),
                ..InputPayload::default()
            },
            not_before: None,
        },
    )?;
    Ok(true)
}
