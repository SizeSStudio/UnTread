//! `RunLauncher`: claimed runs → nodes. Picks the node, opens (or reuses) the lane's session, issues the
//! run's bridge token, and sends `StartSession` / `Prompt`. A run that cannot be delivered is ended with
//! its inputs re-queued, so nothing is lost (DispatcherInbox bug09).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};
use ut_protocol::api::policy::{Venue, self_scope};
use ut_protocol::api::types::{
    AgentProbe, AgentSlot, DeviceId, Domain, Epoch, HandoffId, RoleName, SecretToken, TsMs,
};
use ut_protocol::api::views::{RunStatus, ThreadKind, WorkdirView};
use ut_protocol::node::{
    BridgeGrant, Fence, HeadState, Injection, NodeCmd, SeatGrant, SessionMode, StartSession,
    TurnInput, WorkdirSpec,
};

use super::{NodeHub, Pending, Placed, lock};
use crate::config::roles::{RoleMode, role_mode};
use crate::lane::{
    InterjectRequest, LaneError, RunEnd, RunStart, StartInput, end_run, interject_result,
    open_session, wire_parse, wire_str,
};
use crate::store::{StoreError, WriteTx, now_ms};

/// Retry delay for a run no node could take.
const RETRY_MS: i64 = 10_000;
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
        if !probes.iter().any(|p| p.agent == run.agent.agent && p.ready) {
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

fn store_err(e: LaneError) -> StoreError {
    match e {
        LaneError::Store(s) => s,
        other => StoreError::Io(std::io::Error::other(other.to_string())),
    }
}

/// Ends a run that could not be delivered; its inputs queue again after `RETRY_MS`.
pub(super) async fn give_back(hub: &NodeHub, run: &ut_protocol::api::types::RunId, why: &str) {
    let r = run.clone();
    let why = why.to_owned();
    let res = hub
        .store()
        .write(move |tx| {
            end_run(
                tx,
                &r,
                &RunEnd {
                    stop_reason: Some(why),
                    requeue: Some(Some(now_ms() + RETRY_MS)),
                    ..RunEnd::new(RunStatus::Failed)
                },
            )
            .map_err(store_err)
        })
        .await;
    if let Err(e) = res {
        tracing::warn!(run = %run, error = %e, "giving a run back failed");
    }
    lock(&hub.inner.runs).remove(run);
}

pub(super) async fn start(hub: NodeHub, run: RunStart) {
    let node = match run.node.clone() {
        Some(n) => Some(n),
        None => pick_node(&hub, &run).await,
    };
    let Some(node) = node.filter(|n| hub.online(n)) else {
        give_back(&hub, &run.run, "no_node").await;
        return;
    };
    // Reuse the node's live session for this lane if it is the lane's current one.
    let live = lock(&hub.inner.links).get(&node).is_some_and(|l| {
        run.attempt > 0
            && l.sessions
                .iter()
                .any(|s| s.fence.lane == run.lane.id && s.fence.attempt == run.attempt && !s.busy)
    });
    let ttl = hub.inner.opts.bridge_ttl_ms;
    let r = run.clone();
    let n = node.clone();
    let prepared = hub
        .store()
        .write(move |tx| prepare(tx, &r, &n, live, ttl).map_err(store_err))
        .await;
    let (fence, cmd) = match prepared {
        Ok(Some(x)) => x,
        // The run ended meanwhile (stopped, fenced): nothing to deliver.
        Ok(None) => return,
        Err(e) => {
            tracing::warn!(run = %run.run, error = %e, "preparing run failed");
            give_back(&hub, &run.run, "prepare_failed").await;
            return;
        }
    };
    lock(&hub.inner.runs).insert(
        run.run.clone(),
        Placed {
            node: node.clone(),
            fence,
        },
    );
    if !hub.send_cmd(&node, cmd, Pending::Run(run.run.clone())) {
        give_back(&hub, &run.run, "node_unreachable").await;
    }
}

fn venue(kind: ThreadKind, domain: Domain, project: bool) -> Venue {
    match kind {
        ThreadKind::Feishu => Venue::Dm,
        _ if project || domain == Domain::Work => Venue::Workbench,
        _ => Venue::Client,
    }
}

/// In one transaction: session (new or reused), bridge token, and the command to send.
fn prepare(
    tx: &WriteTx<'_>,
    run: &RunStart,
    node: &DeviceId,
    reuse: bool,
    ttl: i64,
) -> Result<Option<(Fence, NodeCmd)>, LaneError> {
    let active: Option<String> = tx
        .query_row(
            "SELECT status FROM runs WHERE id = ?1 AND status IN ('starting', 'running')",
            [&run.run.0],
            |r| r.get(0),
        )
        .optional()?;
    if active.is_none() {
        return Ok(None);
    }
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
    let (attempt, resume) = if reuse {
        tx.execute(
            "UPDATE runs SET node_id = ?2 WHERE id = ?1",
            params![run.run.0, node.0],
        )?;
        (run.attempt, None)
    } else {
        let attempt = open_session(tx, &run.run, node, &run.agent, slot, "released")?;
        // Resume the newest session this node had for the lane (§5: Mac resumes its own generation).
        let resume: Option<String> = tx
            .query_row(
                "SELECT session_ref FROM lane_sessions
                 WHERE lane = ?1 AND node_id = ?2 AND session_ref IS NOT NULL AND attempt < ?3
                 ORDER BY attempt DESC LIMIT 1",
                params![run.lane.id.0, node.0, attempt],
                |r| r.get(0),
            )
            .optional()?;
        (attempt, resume)
    };
    let fence = Fence {
        lane: run.lane.id.clone(),
        run: run.run.clone(),
        attempt,
        epoch: run.epoch,
    };

    let (domain, workdir): (String, Option<String>) = tx.query_row(
        "SELECT domain, workdir_json FROM lanes WHERE id = ?1",
        [&run.lane.id.0],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let domain: Domain = wire_parse(&domain).unwrap_or(Domain::Work);
    let venue = venue(run.lane.kind, domain, run.lane.project_id.is_some());
    let scope = self_scope(run.origin.kind, venue);
    let secret = SecretToken(B64URL.encode(crate::api::random_secret()));
    let expires_at = tx.now() + ttl;
    tx.execute(
        "INSERT INTO bridge_tokens(token_hash, lane, run_id, origin_kind, venue, self_scope, epoch, attempt,
                                   node_id, issued_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            hex::encode(Sha256::digest(secret.0.as_bytes())),
            run.lane.id.0,
            run.run.0,
            wire_str(&run.origin.kind),
            venue_str(venue),
            wire_str(&scope),
            run.epoch.map(|e| e as i64),
            attempt,
            node.0,
            tx.now(),
            expires_at
        ],
    )?;
    let bridge = BridgeGrant {
        token: secret,
        expires_at,
    };
    let input = joined(&run.inputs);
    if reuse {
        return Ok(Some((
            fence.clone(),
            NodeCmd::Prompt {
                fence,
                input,
                interject: false,
                bridge: Some(bridge),
            },
        )));
    }
    let workdir: Option<WorkdirView> = workdir.and_then(|w| serde_json::from_str(&w).ok());
    let preferred = is_preferred(tx, node)?;
    let mode = match role_mode(run.lane.role) {
        RoleMode::Session(m) => m,
        RoleMode::OneShot => SessionMode::ReadOnly,
    };
    let cmd = NodeCmd::StartSession(Box::new(StartSession {
        fence: fence.clone(),
        role: run.lane.role,
        agent: run.agent.clone(),
        mode,
        workdir: WorkdirSpec {
            // A node other than the one holding the directory pulls from the remote (D19).
            path: workdir
                .as_ref()
                .filter(|w| w.node.as_ref().is_none_or(|n| n == node))
                .map(|w| w.path.clone()),
            remote: None,
            branch: workdir.as_ref().and_then(|w| w.branch.clone()),
            worktree: workdir.as_ref().is_some_and(|w| w.worktree),
        },
        resume,
        injection: Injection {
            system: persona(run.lane.role, &run.lane.id.0),
            resume_context: handoff_text(tx, &run.lane.id.0)?,
        },
        bridge,
        input,
        headless: !preferred,
    }));
    Ok(Some((fence, cmd)))
}

fn venue_str(v: Venue) -> &'static str {
    match v {
        Venue::Client => "client",
        Venue::Dm => "dm",
        Venue::Group => "group",
        Venue::Workbench => "workbench",
    }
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
    format!(
        "UnTread lane {lane}, role {}. Messages to other people go through the untread MCP `send` tool; \
         they queue for approval and are not sent yet when it returns.",
        wire_str(&role)
    )
}

/// Goal + progress + branch and commit ranges + unpushed changes, within a fixed budget. Code-built,
/// so a model never summarises away the goal (12 §1, §4.7).
fn handoff_text(tx: &WriteTx<'_>, lane: &str) -> rusqlite::Result<Option<String>> {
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
            "SELECT node_id, slot, repo, branch, base_commit, head_commit, unpushed_json FROM exec_segments
             WHERE lane = ?1 ORDER BY started_at DESC LIMIT 4",
        )?
        .query_map([lane], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
        })?
        .collect::<Result<_, _>>()?;
    if !segs.is_empty() {
        out.push_str("## Segments (newest first)\n");
        for (node, slot, repo, branch, base, head, unpushed) in segs {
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
                    "  - not pushed on that node: {} {} ahead {}, dirty {}\n",
                    h.repo,
                    h.branch.unwrap_or_default(),
                    h.ahead,
                    h.dirty.len()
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

pub(super) async fn interject(hub: NodeHub, req: InterjectRequest) {
    let placed = lock(&hub.inner.runs).get(&req.fence.run).cloned();
    let sent = placed.is_some_and(|p| {
        hub.send_cmd(
            &p.node,
            NodeCmd::Prompt {
                fence: req.fence.clone(),
                input: joined(&req.inputs),
                interject: true,
                bridge: None,
            },
            Pending::Interject(req.clone()),
        )
    });
    if !sent {
        not_applied(&hub, &req).await;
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

/// Exposed for the event side (`TurnEnded`): the run's tokens die with it.
pub(super) fn revoke_run_tokens(tx: &WriteTx<'_>, run: &str, now: TsMs) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE bridge_tokens SET revoked_at = ?2, revoke_reason = 'run_ended'
         WHERE run_id = ?1 AND revoked_at IS NULL",
        params![run, now],
    )?;
    Ok(())
}
