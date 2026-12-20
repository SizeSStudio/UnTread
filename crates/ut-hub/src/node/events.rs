//! Node → hub frames. Agent events go through the fence (`accept_event`) in the same transaction that
//! applies them, and must come from the node the run was placed on; anything from an old epoch or an old
//! attempt is dropped and changes nothing (S2), and the node is told once to stop that run.
//!
//! Streaming chunks don't get a write transaction each: the first chunk of an item creates its row, later
//! ones are checked against the placed run in memory, go out as deltas at once, and are appended to the
//! row in batches (every `flush_ms`, and before the run's next slow-path event). A batch moves
//! `runs.last_event_seq` up to the newest chunk it holds, in the same transaction, so the cursor the
//! node gets (and the strict `last + 1` check) always matches what is in the database.
//!
//! Seq contract (`ut_protocol::node`): contiguous per `(run, attempt)` from 1; a gap is refused and
//! re-acked; `NodeFrame::EventsLost` (or a gap open past `GAP_GIVE_UP_BEATS` heartbeats) records a
//! visible "events lost" notice on the run and moves the cursor past it.

use rusqlite::{OptionalExtension, params};
use tokio::sync::mpsc;
use ut_protocol::api::stream::Delta;
use ut_protocol::api::types::{
    AgentProbe, AgentSpec, DeviceId, ErrorClass, ItemId, RunId, TsMs, VersionReport,
};
use ut_protocol::api::views::{
    ApprovalOption, ApprovalOptionKind, EntityKind, RunStatus, ToolCallView,
};
use ut_protocol::node::{
    AgentEvent, AgentEventFrame, CommandOutcome, CommandResult, EventsLost, EventsLostReason,
    Fence, HubToNode, McpResult, NodeCmd, NodeFrame, StaleReport, StopReason, WaitOption,
};

use super::launch::{apply_stale, give_back, not_applied, store_err};
use super::{EVENTS_LOST_MAX_SPAN, GAP_GIVE_UP_BEATS, NodeHub, Pending, lock, seat};
use crate::lane::{
    Accept, LaneError, RunEnd, StaleWhy, accept_event, check_fence, end_run, finish_run,
    interject_result, set_session_ref, wire_str,
};
use crate::store::{ChangeOp, StoreError, WriteTx, ids, now_ms};

/// Streaming text not yet in `run_items` for one (run, node item).
#[derive(Debug, Clone)]
pub(super) struct StreamBuf {
    fence: Fence,
    pub(super) row: i64,
    pub(super) pending: String,
    since: TsMs,
}

pub(super) fn record_version(
    tx: &WriteTx<'_>,
    device: &DeviceId,
    v: &VersionReport,
) -> rusqlite::Result<()> {
    let _ = crate::deliveries::record_version_and_settle_in_tx(tx, &device.0, v)?;
    Ok(())
}

pub(super) async fn handle(
    hub: &NodeHub,
    device: &DeviceId,
    out: &mpsc::Sender<HubToNode>,
    frame: NodeFrame,
) {
    match frame {
        NodeFrame::Heartbeat(hb) => {
            let (lost, finished) = hub.heartbeat(device, hb.sessions);
            for run in lost {
                tracing::info!(run = %run, node = %device, "node no longer lists the run; carrying it over");
                if let Err(e) = hub
                    .lose_run(
                        &run,
                        RunStatus::Failed,
                        "node_dropped_run",
                        "its node stopped reporting it",
                    )
                    .await
                {
                    tracing::warn!(error = %e, "carrying a dropped run over failed");
                }
            }
            for run in finished {
                tracing::info!(run = %run, node = %device, "session idle but run open; closing it");
                close_idle(hub, &run).await;
            }
            hub.ack(device, out).await;
            hub.inner.poke.notify_one();
        }
        NodeFrame::Event(ev) => event(hub, device, out, ev).await,
        NodeFrame::Result(r) => result(hub, r).await,
        NodeFrame::StaleReport(r) => stale(hub, device, r).await,
        NodeFrame::Version(v) => {
            let d = device.clone();
            let _ = hub
                .store()
                .write(move |tx| record_version(tx, &d, &v).map_err(StoreError::from))
                .await;
        }
        // Fresh results after connect, after a `NodeCmd::Probe`, or from the node's own retries: the
        // one-shot picker and the seat machine read `probes_json`, so an agent that comes up later is
        // usable at once.
        NodeFrame::Probes { agents } => {
            // The hello carries the node's cached probes, empty on its first connect; the real ones
            // arrive here. Placement and warming read the link's copy.
            if let Some(l) = lock(&hub.inner.links).get_mut(device) {
                l.agents = agents.clone();
            }
            let d = device.clone();
            let _ = hub
                .store()
                .write(move |tx| {
                    let old: Option<String> = tx
                        .query_row(
                            "SELECT probes_json FROM devices WHERE id = ?1",
                            [&d.0],
                            |r| r.get(0),
                        )
                        .optional()?
                        .flatten();
                    let probes = merge_probes(old.as_deref(), agents.clone());
                    tx.execute(
                        "UPDATE devices SET probes_json = ?2 WHERE id = ?1",
                        params![d.0, probes],
                    )?;
                    for probe in &agents {
                        tx.execute(
                            "INSERT INTO agent_health(node_id, agent, state, since, last_probe_at, last_probe_ok, updated_at)
                             VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?4)
                             ON CONFLICT(node_id, agent) DO UPDATE SET state = excluded.state,
                                since = CASE WHEN excluded.state = 'ok' THEN excluded.since ELSE agent_health.since END,
                                last_probe_at = excluded.last_probe_at, last_probe_ok = excluded.last_probe_ok,
                                updated_at = excluded.updated_at, retry_at = CASE WHEN excluded.state = 'ok' THEN NULL ELSE agent_health.retry_at END",
                            params![
                                d.0,
                                probe.agent.0,
                                if probe.ready { "ok" } else { "degraded" },
                                tx.now(),
                                probe.ready,
                            ],
                        )?;
                    }
                    tx.emit(EntityKind::Node, &d.0, ChangeOp::Upsert)?;
                    Ok::<_, StoreError>(())
                })
                .await;
            hub.inner.poke.notify_one();
        }
        NodeFrame::McpCall(call) => {
            let result = match hub.mcp() {
                // Its own task: a slow tool must not hold up this node's event stream.
                Some(mcp) => {
                    let (mcp, dev, out) = (mcp.clone(), device.clone(), out.clone());
                    tokio::spawn(async move {
                        let res = mcp.handle_node_call(&dev, call).await;
                        let _ = out.send(HubToNode::McpResult(res)).await;
                    });
                    return;
                }
                None => McpResult {
                    call_id: call.call_id,
                    ok: false,
                    result: serde_json::json!({ "error": "untread MCP is not available on this hub" }),
                },
            };
            let _ = out.send(HubToNode::McpResult(result)).await;
        }
        NodeFrame::BlobGet { blob, offset } => {
            let Some(dir) = hub.api().map(|a| a.opts().blobs_dir.clone()) else {
                return;
            };
            if let Ok(Ok(chunk)) = tokio::task::spawn_blocking(move || {
                crate::api::blobs::read_chunk(&dir, &blob, offset)
            })
            .await
            {
                let _ = out.send(HubToNode::Blob(chunk)).await;
            }
        }
        NodeFrame::BlobPut(chunk) => {
            let Some(dir) = hub.api().map(|a| a.opts().blobs_dir.clone()) else {
                return;
            };
            let spools = hub.inner.blob_spools.clone();
            let node = device.clone();
            let blob = chunk.blob.clone();
            let (next_offset, complete) = tokio::task::spawn_blocking(move || {
                super::blob_in::put(&dir, &spools, &node, &chunk)
            })
            .await
            .unwrap_or((0, false));
            let _ = out
                .send(HubToNode::BlobAck {
                    blob,
                    next_offset,
                    complete,
                })
                .await;
        }
        NodeFrame::ProjectFile(p) => {
            let node = device.clone();
            let source_node = node.0.clone();
            let capture = hub.capture();
            let capture_payload = serde_json::json!({
                "root_path": p.root_path.clone(),
                "config_path": p.config_path.clone(),
                "hash": p.hash.clone(),
                "has_text": p.text.is_some(),
                "error": p.error.clone(),
            });
            let capture_id = format!(
                "project-file:{}:{}:{}",
                node.0,
                capture_payload["root_path"]
                    .as_str()
                    .unwrap_or("unknown-project"),
                capture_payload["hash"].as_str().unwrap_or("missing")
            );
            let source_identity = capture_payload["root_path"]
                .as_str()
                .unwrap_or("unknown-project")
                .to_owned();
            let result = hub.store().write(move |tx| {
                let parsed = p.text.as_deref().map(crate::config::project::parse_project);
                let (config_json, config_error, name, hash) = match parsed {
                    Some(Ok(parsed)) => (
                        Some(serde_json::to_string(&parsed.file)?), None, parsed.file.name, p.hash,
                    ),
                    Some(Err(error)) => (
                        None,
                        Some(serde_json::to_string(&error.issues()).unwrap_or_else(|_| "[]".into())),
                        p.root_path.clone(),
                        p.hash,
                    ),
                    None => (None, p.error.clone(), p.root_path.clone(), p.hash),
                };
                let updated = tx.execute(
                    "UPDATE projects SET node_id = ?2, config_path = ?3, config_hash = ?4,
                            config_json = ?5, config_error = ?6, name = COALESCE(NULLIF(?7, ''), name), updated_at = ?8
                     WHERE root_path = ?1 AND archived_at IS NULL",
                    params![p.root_path, node.0, p.config_path, hash, config_json, config_error, name, tx.now()],
                )?;
                if updated > 0 {
                    let id: String = tx.query_row("SELECT id FROM projects WHERE root_path = ?1 AND archived_at IS NULL", [&p.root_path], |r| r.get(0))?;
                    // The file's Feishu chats become the project's chat bindings.
                    crate::config::bindings::sync_project(tx, &id)?;
                    // Reconcile stored outbound confirmations so retargeted/tightened entries
                    // immediately invalidate stale `outbound_confirmed:*` rows and glance cards.
                    let _ = crate::mcp::reconcile_outbound_confirmations(
                        tx,
                        &ut_protocol::api::types::ProjectId(id.clone()),
                    )?;
                    tx.emit(EntityKind::Project, &id, ChangeOp::Upsert)?;
                }
                Ok::<_, StoreError>(())
            }).await;
            if let Err(e) = result {
                tracing::warn!(error = %e, "project file update failed");
            }
            if let Some(capture) = capture {
                let payload =
                    serde_json::to_string(&capture_payload).unwrap_or_else(|_| "{}".into());
                tokio::spawn(async move {
                    let capture = tokio::task::spawn_blocking(move || {
                        capture.append_payload(
                            &capture_id,
                            &source_identity,
                            "project_file",
                            &source_node,
                            crate::store::now_ms(),
                            "ut-hub-v030",
                            "rust-v030",
                            &payload,
                        )
                    })
                    .await;
                    match capture {
                        Ok(Ok(_)) => {}
                        Ok(Err(e)) => {
                            tracing::warn!(error = %e, "project file migration capture failed");
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "project file migration capture task failed");
                        }
                    }
                });
            }
        }
        NodeFrame::EventsLost(l) => events_lost(hub, device, out, l).await,
        NodeFrame::Hello(_) | NodeFrame::Auth(_) | NodeFrame::Pair(_) => {}
    }
}

fn queue_capture(
    hub: &NodeHub,
    capture_id: String,
    source_identity: String,
    source_kind: &'static str,
    source_node: String,
    payload: serde_json::Value,
) {
    let Some(queue) = hub.capture() else {
        return;
    };
    let payload = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
    tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(move || {
            queue.append_payload(
                &capture_id,
                &source_identity,
                source_kind,
                &source_node,
                crate::store::now_ms(),
                "ut-hub-v030",
                "rust-v030",
                &payload,
            )
        })
        .await;
        match result {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::warn!(error = %e, "migration capture failed"),
            Err(e) => tracing::warn!(error = %e, "migration capture task failed"),
        }
    });
}

fn stop_status(s: StopReason) -> RunStatus {
    match s {
        StopReason::EndTurn | StopReason::MaxTokens | StopReason::Refusal => RunStatus::Done,
        StopReason::Cancelled => RunStatus::Stopped,
        // `Fenced` is handled by `carry_over` before this is asked.
        StopReason::Error | StopReason::Fenced => RunStatus::Failed,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErrorMarker {
    FallbackRecommended,
    QuotaWait,
    EscalateCard { immediate: bool },
    Other,
}

fn parse_error_marker(message: &str) -> ErrorMarker {
    if message.contains("[fallback_recommended]") {
        ErrorMarker::FallbackRecommended
    } else if message.contains("[quota_wait]") {
        ErrorMarker::QuotaWait
    } else if let Some(rest) = message.strip_prefix("[escalate_card ") {
        ErrorMarker::EscalateCard {
            immediate: rest
                .split(']')
                .next()
                .is_some_and(|fields| fields.contains("immediate_fallback=true")),
        }
    } else {
        ErrorMarker::Other
    }
}

fn option_kind(kind: &str) -> ApprovalOptionKind {
    if kind.starts_with("allow") {
        ApprovalOptionKind::AllowOnce
    } else {
        ApprovalOptionKind::Reject
    }
}

fn options(opts: &[WaitOption]) -> Vec<ApprovalOption> {
    opts.iter()
        .map(|o| ApprovalOption {
            id: o.id.clone(),
            label: o.label.clone(),
            kind: option_kind(&o.kind),
        })
        .collect()
}

/// What to do after the commit.
#[derive(Default)]
struct After {
    delta: Option<Delta>,
    /// A chunk created (or found) this item's row: later chunks append in memory.
    row: Option<(String, i64)>,
    ended: bool,
    patrol_finished: bool,
}

/// One timeline write for an agent item.
struct Item<'a> {
    node_item: &'a str,
    kind: &'a str,
    text: Option<&'a str>,
    /// Streaming chunk: append to the text instead of replacing it.
    append: bool,
    done: bool,
    tool: Option<&'a ToolCallView>,
}

impl<'a> Item<'a> {
    fn new(node_item: &'a str, kind: &'a str) -> Self {
        Self {
            node_item,
            kind,
            text: None,
            append: false,
            done: false,
            tool: None,
        }
    }
}

/// Maximum inline unified diff retained directly on a `run_items.tool_json` row when no blob is attached.
const INLINE_TOOL_DIFF_MAX_BYTES: usize = 16 * 1024;

fn upsert_item(
    tx: &WriteTx<'_>,
    ev: &AgentEventFrame,
    it: Item<'_>,
) -> Result<(i64, bool), LaneError> {
    let Item {
        node_item,
        kind,
        text,
        append,
        done,
        tool,
    } = it;
    let existed: Option<i64> = tx
        .query_row(
            "SELECT id FROM run_items WHERE run_id = ?1 AND node_item = ?2",
            params![ev.fence.run.0, node_item],
            |r| r.get(0),
        )
        .optional()?;
    let author: Option<String> = tx
        .query_row(
            "SELECT agent_json FROM runs WHERE id = ?1",
            [&ev.fence.run.0],
            |r| r.get(0),
        )
        .optional()?;
    let tool_json = tool.map(serde_json::to_string).transpose()?;
    let status = if done { "done" } else { "streaming" };
    let sql = if append {
        "INSERT INTO run_items(lane, run_id, node_item, kind, status, ts, author_json, text, tool_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(run_id, node_item) DO UPDATE SET text = COALESCE(text, '') || COALESCE(excluded.text, ''),
                                                      status = excluded.status"
    } else {
        "INSERT INTO run_items(lane, run_id, node_item, kind, status, ts, author_json, text, tool_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(run_id, node_item) DO UPDATE SET text = COALESCE(excluded.text, text),
                                                      tool_json = COALESCE(excluded.tool_json, tool_json),
                                                      status = excluded.status"
    };
    tx.execute(
        sql,
        params![
            ev.fence.lane.0,
            ev.fence.run.0,
            node_item,
            kind,
            status,
            ev.ts,
            author,
            text,
            tool_json
        ],
    )?;
    if done {
        tx.execute(
            "UPDATE run_items SET ended_at = ?3 WHERE run_id = ?1 AND node_item = ?2",
            params![ev.fence.run.0, node_item, ev.ts],
        )?;
    }
    tx.execute(
        "UPDATE lanes SET last_item_at = ?2 WHERE id = ?1",
        params![ev.fence.lane.0, ev.ts],
    )?;
    let id = match existed {
        Some(id) => id,
        None => tx.query_row(
            "SELECT id FROM run_items WHERE run_id = ?1 AND node_item = ?2",
            params![ev.fence.run.0, node_item],
            |r| r.get(0),
        )?,
    };
    Ok((id, existed.is_none()))
}

/// Result of applying one event in its transaction.
enum Applied {
    Done(After),
    Duplicate,
    /// Refused: this seq is expected next.
    Gap(u64),
    Stale(StaleWhy),
}

fn apply(
    tx: &WriteTx<'_>,
    device: &DeviceId,
    ev: &AgentEventFrame,
    chunk_seq: &mut dyn FnMut(&str) -> u32,
) -> Result<Applied, LaneError> {
    // Only the node the run was placed on may write to it.
    let owner: Option<Option<String>> = tx
        .query_row(
            "SELECT node_id FROM runs WHERE id = ?1",
            [&ev.fence.run.0],
            |r| r.get(0),
        )
        .optional()?;
    match owner {
        Some(Some(n)) if n != device.0 => {
            tracing::warn!(run = %ev.fence.run, node = %device, "event for a run placed on another node");
            return Ok(Applied::Stale(StaleWhy::LaneMismatch));
        }
        None => return Ok(Applied::Stale(StaleWhy::UnknownRun)),
        _ => {}
    }
    match accept_event(tx, &ev.fence, ev.seq)? {
        Accept::Fresh => {}
        Accept::Duplicate => return Ok(Applied::Duplicate),
        Accept::Gap { expected } => return Ok(Applied::Gap(expected)),
        Accept::Stale(why) => {
            tracing::info!(run = %ev.fence.run, ?why, "dropping stale node event");
            return Ok(Applied::Stale(why));
        }
    }
    let mut after = After::default();
    match &ev.event {
        AgentEvent::SessionStarted {
            session_ref,
            resolved_cwd,
            agent,
            config_status,
            ..
        } => {
            set_session_ref(tx, &ev.fence, session_ref, resolved_cwd.as_deref())?;
            if let Some(agent) = agent {
                tx.execute(
                    "UPDATE lane_sessions SET agent_json = ?3
                     WHERE lane = ?1 AND attempt = ?2 AND closed_at IS NULL",
                    params![
                        ev.fence.lane.0,
                        ev.fence.attempt,
                        serde_json::to_string(agent)?
                    ],
                )?;
            }
            if agent.is_some() || config_status.is_some() {
                if let Some(agent) = agent {
                    tx.execute(
                        "UPDATE runs SET effective_agent_json = ?2 WHERE id = ?1",
                        params![ev.fence.run.0, serde_json::to_string(agent)?],
                    )?;
                }
                if let Some(config_status) = config_status {
                    tx.execute(
                        "UPDATE runs SET config_status = ?2 WHERE id = ?1",
                        params![ev.fence.run.0, config_status],
                    )?;
                }
                tx.emit(EntityKind::Run, &ev.fence.run.0, ChangeOp::Upsert)?;
            }
        }
        AgentEvent::MessageChunk { item, text } => {
            let (id, created_new) = upsert_item(
                tx,
                ev,
                Item {
                    text: Some(text),
                    append: true,
                    ..Item::new(item, "assistant")
                },
            )?;
            // Initial insert already emits `Durable(EntityView::Item)` carrying chunk 1's text;
            // only slow-path appends to an existing row need a live `Delta` increment.
            if !created_new {
                after.delta = Some(Delta {
                    run: ev.fence.run.clone(),
                    item: ItemId(id.to_string()),
                    chunk_seq: chunk_seq(item),
                    text: text.clone(),
                });
            }
            after.row = Some((item.clone(), id));
        }
        AgentEvent::ThoughtChunk { item, text } => {
            let (id, created_new) = upsert_item(
                tx,
                ev,
                Item {
                    text: Some(text),
                    append: true,
                    ..Item::new(item, "thought")
                },
            )?;
            if !created_new {
                after.delta = Some(Delta {
                    run: ev.fence.run.clone(),
                    item: ItemId(id.to_string()),
                    chunk_seq: chunk_seq(item),
                    text: text.clone(),
                });
            }
            after.row = Some((item.clone(), id));
        }
        AgentEvent::MessageDone { item, text } => {
            upsert_item(
                tx,
                ev,
                Item {
                    text: Some(text),
                    done: true,
                    ..Item::new(item, "assistant")
                },
            )?;
        }
        AgentEvent::ToolCall {
            item,
            title,
            kind,
            input_summary,
            locations,
        } => {
            let tool = ToolCallView {
                title: title.clone(),
                kind: kind.clone(),
                input_summary: input_summary.clone(),
                output_summary: None,
                locations: locations.clone(),
                diff: None,
            };
            upsert_item(
                tx,
                ev,
                Item {
                    tool: Some(&tool),
                    ..Item::new(item, "tool")
                },
            )?;
        }
        AgentEvent::ToolUpdate {
            item,
            status,
            output_summary,
            diff,
        } => {
            let prev: Option<String> = tx
                .query_row(
                    "SELECT tool_json FROM run_items WHERE run_id = ?1 AND node_item = ?2",
                    params![ev.fence.run.0, item],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            let mut tool: ToolCallView = prev
                .and_then(|p| serde_json::from_str(&p).ok())
                .unwrap_or(ToolCallView {
                    title: item.clone(),
                    kind: None,
                    input_summary: None,
                    output_summary: None,
                    locations: Vec::new(),
                    diff: None,
                });
            if output_summary.is_some() {
                tool.output_summary = output_summary.clone();
            }
            if let Some(d) = diff {
                // Keep bounded inline unified diffs when no blob is attached so `活页 · Diff`
                // renders live tool edits instead of coming back empty.
                let unified = if d.blob.is_some() {
                    None
                } else {
                    d.unified.as_deref().and_then(|u| {
                        if u.is_empty() {
                            None
                        } else if u.len() <= INLINE_TOOL_DIFF_MAX_BYTES {
                            Some(u.to_owned())
                        } else {
                            let mut end = INLINE_TOOL_DIFF_MAX_BYTES;
                            while end > 0 && !u.is_char_boundary(end) {
                                end -= 1;
                            }
                            Some(u[..end].to_owned())
                        }
                    })
                };
                tool.diff = Some(ut_protocol::api::views::DiffPayload {
                    files: d.files.clone(),
                    unified,
                    blob: d.blob.clone(),
                });
            }
            let done = matches!(
                status,
                ut_protocol::node::ToolStatus::Completed | ut_protocol::node::ToolStatus::Failed
            );
            upsert_item(
                tx,
                ev,
                Item {
                    done,
                    tool: Some(&tool),
                    ..Item::new(item, "tool")
                },
            )?;
            if matches!(status, ut_protocol::node::ToolStatus::Failed) {
                tx.execute(
                    "UPDATE run_items SET status = 'failed' WHERE run_id = ?1 AND node_item = ?2",
                    params![ev.fence.run.0, item],
                )?;
            }
        }
        AgentEvent::Plan { entries } => {
            let text = entries
                .iter()
                .map(|e| format!("- [{}] {}", e.status, e.content))
                .collect::<Vec<_>>()
                .join("\n");
            upsert_item(
                tx,
                ev,
                Item {
                    text: Some(&text),
                    done: true,
                    ..Item::new("plan", "plan")
                },
            )?;
        }
        AgentEvent::PermissionRequest {
            request_id,
            title,
            detail,
            options: opts,
            class,
        } => {
            let mut o = options(opts);
            if class.is_some() {
                o.push(ApprovalOption {
                    id: "allow_class".into(),
                    label: "本任务允许同类".into(),
                    kind: ApprovalOptionKind::AllowClassInTask,
                });
            }
            card(
                tx,
                ev,
                "glance",
                request_id,
                title,
                detail,
                &o,
                class.as_deref(),
            )?;
        }
        AgentEvent::Ask {
            request_id,
            question,
            options: opts,
        } => {
            let mut o = options(opts);
            o.push(ApprovalOption {
                id: "reply".into(),
                label: "回复".into(),
                kind: ApprovalOptionKind::Reply,
            });
            card(tx, ev, "ask", request_id, question, question, &o, None)?;
        }
        AgentEvent::InterjectResult { input, applied } => {
            let _ = interject_result(tx, &ev.fence, input, *applied)?;
        }
        AgentEvent::Error {
            class,
            fingerprint,
            message,
            retry_at,
        } => {
            tracing::warn!(run = %ev.fence.run, ?class, fingerprint, message, "agent error");
            let marker = parse_error_marker(message);
            let agent: AgentSpec = tx
                .query_row(
                    "SELECT agent_json FROM runs WHERE id = ?1",
                    [&ev.fence.run.0],
                    |r| r.get::<_, String>(0),
                )
                .ok()
                .and_then(|json| serde_json::from_str(&json).ok())
                .unwrap_or(AgentSpec {
                    agent: "agy".into(),
                    model: None,
                    thinking: None,
                });
            let unavailable = matches!(marker, ErrorMarker::FallbackRecommended)
                || matches!(marker, ErrorMarker::EscalateCard { immediate: true })
                || matches!(class, ErrorClass::Quota | ErrorClass::NoCapacity);
            let health = if unavailable {
                "unavailable"
            } else {
                "degraded"
            };
            tx.execute(
                "INSERT INTO agent_health(node_id, agent, state, class, since, retry_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?5)
                 ON CONFLICT(node_id, agent) DO UPDATE SET state = excluded.state, class = excluded.class,
                    retry_at = excluded.retry_at, updated_at = excluded.updated_at",
                params![
                    device.0,
                    agent.agent.0,
                    health,
                    wire_str(class),
                    ev.ts,
                    retry_at,
                ],
            )?;
            tx.emit(EntityKind::Seat, "seat:main", ChangeOp::Upsert)?;
            let reason = match marker {
                ErrorMarker::FallbackRecommended => "fallback_recommended",
                ErrorMarker::QuotaWait => "quota_wait",
                ErrorMarker::EscalateCard { .. } => "escalate_card",
                ErrorMarker::Other
                    if matches!(class, ErrorClass::Quota | ErrorClass::NoCapacity) =>
                {
                    if *class == ErrorClass::Quota {
                        "quota_wait"
                    } else {
                        "no_capacity"
                    }
                }
                ErrorMarker::Other => "agent_error",
            };
            if matches!(marker, ErrorMarker::FallbackRecommended)
                || matches!(marker, ErrorMarker::EscalateCard { immediate: true })
            {
                tx.execute(
                    "UPDATE seat SET phase = 'active', blocked_on_json = '[]', updated_at = ?1 WHERE role = 'main'",
                    [ev.ts],
                )?;
            } else if matches!(class, ErrorClass::Quota | ErrorClass::NoCapacity) {
                tx.execute(
                    "UPDATE seat SET phase = 'blocked', blocked_on_json = ?1, updated_at = ?2 WHERE role = 'main'",
                    params![serde_json::json!([{"kind": reason, "retry_at": retry_at, "message": "上游暂不可用，等待恢复或接管"}]).to_string(), ev.ts],
                )?;
                tx.emit(EntityKind::Waiting, "seat:main", ChangeOp::Upsert)?;
            }
            if matches!(marker, ErrorMarker::EscalateCard { .. }) {
                card(
                    tx,
                    ev,
                    "ask",
                    &format!("agent-error:{}", ev.seq),
                    "需要你确认 agent 错误",
                    message,
                    &[ApprovalOption {
                        id: "ack".into(),
                        label: "知道了".into(),
                        kind: ApprovalOptionKind::Ack,
                    }],
                    None,
                )?;
            }
            // Record a timeline notice without queuing a lane input, so an error never appears as
            // a user bubble or wakes a bogus follow-up agent turn once the current run ends.
            let notice = format!(
                "当前会话遇到 {reason}，已记录并暂停当前轮次。{}",
                retry_at
                    .map(|t| format!("预计恢复时间：{t}"))
                    .unwrap_or_default()
            );
            tx.execute(
                "INSERT INTO run_items(lane, run_id, node_item, kind, status, ts, ended_at, text)
                 VALUES (?1, ?2, ?3, 'notice', 'done', ?4, ?4, ?5)
                 ON CONFLICT(run_id, node_item) DO NOTHING",
                params![
                    ev.fence.lane.0,
                    ev.fence.run.0,
                    format!("ut:agent_error:{}:{}", ev.fence.attempt, ev.seq),
                    ev.ts,
                    notice,
                ],
            )?;
            tx.execute(
                "UPDATE lanes SET last_item_at = ?2 WHERE id = ?1",
                params![ev.fence.lane.0, ev.ts],
            )?;
        }
        AgentEvent::Usage {
            input_tokens,
            output_tokens,
            cost_usd,
            used,
            size,
        } => {
            // Spend and context occupancy travel in one variant; only spend is booked as usage.
            if input_tokens.is_some() || output_tokens.is_some() || cost_usd.is_some() {
                tx.execute(
                    "INSERT INTO usage(ts, run_id, lane, agent_json, input_tokens, output_tokens, cost_usd)
                     SELECT ?1, id, lane, agent_json, ?2, ?3, ?4 FROM runs WHERE id = ?5",
                    params![
                        ev.ts,
                        input_tokens.map(|v| v as i64),
                        output_tokens.map(|v| v as i64),
                        cost_usd,
                        ev.fence.run.0
                    ],
                )?;
            }
            if used.is_some() || size.is_some() {
                set_lane_context(tx, &ev.fence.lane.0, *used, *size, None)?;
            }
        }
        AgentEvent::Commands { commands } => {
            set_lane_context(tx, &ev.fence.lane.0, None, None, Some(commands.as_slice()))?;
        }
        AgentEvent::CommandOutput { text, exit_code } => {
            let body = match exit_code {
                Some(c) => format!("{text}\n(exit {c})"),
                None => text.clone(),
            };
            let key = format!("cmd:{}", ev.seq);
            upsert_item(
                tx,
                ev,
                Item {
                    text: Some(&body),
                    done: true,
                    ..Item::new(&key, "notice")
                },
            )?;
        }
        AgentEvent::TurnEnded {
            stop_reason,
            snapshot,
            head,
            changed_during_review,
        } => {
            // The fence was checked by `accept_event` above in this transaction.
            if let (Some(h), Some(epoch)) = (head, ev.fence.epoch) {
                seat::note_head(tx, &ev.fence.lane, epoch, h)?;
            }
            if let Some(h) = head {
                tx.execute(
                    "UPDATE runs SET head_json = ?2 WHERE id = ?1",
                    params![ev.fence.run.0, serde_json::to_string(h)?],
                )?;
            }
            let ended = if *stop_reason == StopReason::Fenced {
                // The node stopped itself on a lost lease and the epoch did not change: an upstream
                // interruption. The turn continues as a "continue" input, not a re-run of the request
                // (§5「断连节点不再写」, §4.1).
                seat::carry_over(
                    tx,
                    &ev.fence.run,
                    RunStatus::Failed,
                    "fenced",
                    "its node lost the lease mid-turn",
                )?
            } else {
                let end = RunEnd {
                    status: stop_status(*stop_reason),
                    stop_reason: Some(wire_str(stop_reason)),
                    snapshot: snapshot.clone(),
                    head: head.clone(),
                    requeue: None,
                };
                finish_run(tx, &ev.fence, &end)?.is_ok()
            };
            if ended {
                // Items still streaming when the turn ends are closed out.
                tx.execute(
                    "UPDATE run_items SET status = 'done', ended_at = ?2 WHERE run_id = ?1 AND status = 'streaming'",
                    params![ev.fence.run.0, ev.ts],
                )?;
                // A review task's run: verdict, changed files, card (D23).
                super::review::on_turn_ended(tx, &ev.fence, *stop_reason, changed_during_review)?;
                after.patrol_finished = finish_patrol(tx, &ev.fence.run, *stop_reason, ev.ts)?;
                after.ended = true;
            }
        }
    }
    Ok(Applied::Done(after))
}

/// Latest context occupancy / slash commands of a lane (`None` = keep what is there). Written only
/// when it changes: the `cl_lanes_u` trigger turns every write into a thread change for clients.
pub(crate) fn set_lane_context(
    tx: &WriteTx<'_>,
    lane: &str,
    used: Option<u64>,
    size: Option<u64>,
    commands: Option<&[String]>,
) -> rusqlite::Result<bool> {
    let commands = commands.map(|c| serde_json::to_string(c).unwrap_or_else(|_| "[]".into()));
    let used = used.map(|v| i64::try_from(v).unwrap_or(i64::MAX));
    let size = size.map(|v| i64::try_from(v).unwrap_or(i64::MAX));
    let n = tx
        .prepare_cached(
            "UPDATE lanes SET context_used = COALESCE(?2, context_used),
                              context_size = COALESCE(?3, context_size),
                              available_commands_json = COALESCE(?4, available_commands_json)
             WHERE id = ?1
               AND (context_used IS NOT COALESCE(?2, context_used)
                    OR context_size IS NOT COALESCE(?3, context_size)
                    OR available_commands_json IS NOT COALESCE(?4, available_commands_json))",
        )?
        .execute(params![lane, used, size, commands])?;
    Ok(n > 0)
}

#[allow(clippy::too_many_arguments)]
fn card(
    tx: &WriteTx<'_>,
    ev: &AgentEventFrame,
    kind: &str,
    request_id: &str,
    title: &str,
    detail: &str,
    opts: &[ApprovalOption],
    class: Option<&str>,
) -> Result<(), LaneError> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM approvals WHERE run_id = ?1 AND request_id = ?2)",
        params![ev.fence.run.0, request_id],
        |r| r.get(0),
    )?;
    if exists {
        return Ok(());
    }
    let ap_id = ids::new_id("ap");
    let clipped_title: String = title.chars().take(200).collect();
    tx.execute(
        "INSERT INTO approvals(id, kind, status, origin_lane, run_id, request_id, attempt, title, detail,
                               options_json, class, created_at)
         VALUES (?1, ?2, 'pending', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            ap_id,
            kind,
            ev.fence.lane.0,
            ev.fence.run.0,
            request_id,
            ev.fence.attempt,
            clipped_title,
            detail,
            serde_json::to_string(opts)?,
            class,
            tx.now()
        ],
    )?;
    let _ = crate::lane::notify_delegate_parent_approval_in_tx(
        tx,
        &ev.fence.lane.0,
        &ap_id,
        &clipped_title,
    );
    Ok(())
}

fn finish_patrol(
    tx: &WriteTx<'_>,
    run: &RunId,
    stop: StopReason,
    ended_at: TsMs,
) -> Result<bool, LaneError> {
    let row: Option<(i64, String, String)> = tx
        .query_row(
            "SELECT id, status, project_id FROM patrols WHERE run_id = ?1 ORDER BY id DESC LIMIT 1",
            [&run.0],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((patrol, status, project)) = row else {
        return Ok(false);
    };
    if status != "running" {
        return Ok(false);
    }
    let page: Option<String> = tx
        .query_row(
            "SELECT text FROM run_items WHERE run_id = ?1 AND kind = 'assistant' AND text IS NOT NULL ORDER BY id DESC LIMIT 1",
            [&run.0],
            |r| r.get(0),
        )
        .optional()?
        .map(|text: String| text.trim().to_owned())
        .filter(|text| !text.is_empty());
    let successful = matches!(stop, StopReason::EndTurn) && page.is_some();
    let (next, error) = if successful {
        ("ok", None)
    } else {
        (
            "failed",
            Some(if page.is_none() {
                format!("巡检未生成有效状态页（{:?}）", stop)
            } else {
                format!("巡检 run ended with {:?}", stop)
            }),
        )
    };
    tx.execute(
        "UPDATE patrols SET status = ?2, page_md = CASE WHEN ?2 = 'ok' THEN ?3 ELSE page_md END, sources_read_json = CASE WHEN ?2 = 'ok' THEN COALESCE((SELECT json_extract(payload_json, '$.data.sources_read') FROM inputs WHERE run_id = ?1 ORDER BY id LIMIT 1), '[]') ELSE sources_read_json END, error = ?4, ended_at = ?5 WHERE id = ?6",
        params![run.0, next, page, error, ended_at, patrol],
    )?;
    tx.emit(EntityKind::Project, &project, ChangeOp::Upsert)?;
    Ok(true)
}

fn is_chunk(e: &AgentEvent) -> Option<(&str, &str, bool)> {
    match e {
        AgentEvent::MessageChunk { item, text } => Some((item, text, true)),
        AgentEvent::ThoughtChunk { item, text } => Some((item, text, false)),
        _ => None,
    }
}

/// Fast path for a chunk whose item row exists: memory checks only. `None` = take the slow path.
fn chunk_in_memory(hub: &NodeHub, device: &DeviceId, ev: &AgentEventFrame) -> Option<bool> {
    let (item, text, _message) = is_chunk(&ev.event)?;
    let key = (ev.fence.run.clone(), item.to_owned());
    let mut streams = lock(&hub.inner.streams);
    let buf = streams.get_mut(&key)?;
    let mut runs = lock(&hub.inner.runs);
    let placed = runs.get_mut(&ev.fence.run)?;
    let current_epoch = ev.fence.epoch.is_none() || ev.fence.epoch == Some(hub.current_epoch());
    if placed.node != *device || placed.fence != ev.fence || buf.fence != ev.fence || !current_epoch
    {
        return None;
    }
    if ev.seq <= placed.seen {
        return Some(true); // duplicate
    }
    if ev.seq != placed.seen + 1 {
        return None; // a gap: the slow path drops it and re-acks
    }
    placed.seen = ev.seq;
    placed.acked = true;
    if buf.pending.is_empty() {
        buf.since = now_ms();
    }
    buf.pending.push_str(text);
    let row = buf.row;
    drop(runs);
    drop(streams);
    if let Some(api) = hub.api() {
        let n = {
            let mut chunks = lock(&hub.inner.chunks);
            let n = chunks
                .entry((ev.fence.run.0.clone(), item.to_owned()))
                .or_insert(0);
            *n += 1;
            *n
        };
        api.publish_delta(Delta {
            run: ev.fence.run.clone(),
            item: ItemId(row.to_string()),
            chunk_seq: n,
            text: text.to_owned(),
        });
    }
    Some(true)
}

/// One run's share of a flush: its fence, the cursor to persist, and `(row, text)` appends.
type RunFlush = (Fence, u64, Vec<(i64, String)>);

/// Writes buffered streaming text and moves each run's database cursor up to the newest chunk taken:
/// every run with text due (`flush_ms`), or just `run` (before its next slow-path event). A run's buffers go together, with the `seen` read under the same locks, so
/// the cursor never covers text that isn't written. Each run re-checks its fence in the transaction (S2).
pub(super) async fn flush_streams(hub: &NodeHub, run: Option<&RunId>) {
    let due_before = now_ms() - hub.inner.opts.flush_ms;
    let todo: Vec<RunFlush> = {
        let mut streams = lock(&hub.inner.streams);
        let runs = lock(&hub.inner.runs);
        let mut picked: Vec<RunId> = Vec::new();
        for ((r, _), b) in streams.iter() {
            let due = !b.pending.is_empty() && b.since <= due_before;
            if (run.is_some_and(|x| x == r) || due) && !picked.contains(r) {
                picked.push(r.clone());
            }
        }
        // Before a slow-path event the run's cursor catches up even with no text pending (chunks
        // with empty text); the periodic pass only follows due text, to keep the batching.
        if let Some(r) = run
            && runs.get(r).is_some_and(|p| p.seen > p.persisted)
            && !picked.contains(r)
        {
            picked.push(r.clone());
        }
        let mut out = Vec::new();
        for r in picked {
            let Some(p) = runs.get(&r) else { continue };
            let texts: Vec<(i64, String)> = streams
                .iter_mut()
                .filter(|((sr, _), b)| sr == &r && !b.pending.is_empty())
                .map(|(_, b)| (b.row, std::mem::take(&mut b.pending)))
                .collect();
            if texts.is_empty() && p.seen <= p.persisted {
                continue;
            }
            out.push((p.fence.clone(), p.seen, texts));
        }
        out
    };
    if todo.is_empty() {
        return;
    }
    let res = hub
        .store()
        .write(move |tx| {
            let mut done = Vec::new();
            for (fence, upto, texts) in &todo {
                if check_fence(tx, fence).map_err(store_err)?.is_err() {
                    continue;
                }
                for (row, text) in texts {
                    tx.execute(
                        "UPDATE run_items SET text = COALESCE(text, '') || ?2 WHERE id = ?1",
                        params![row, text],
                    )?;
                }
                tx.execute(
                    "UPDATE runs SET last_event_seq = ?2 WHERE id = ?1 AND last_event_seq < ?2",
                    params![fence.run.0, *upto as i64],
                )?;
                done.push((fence.run.clone(), *upto));
            }
            Ok::<_, StoreError>(done)
        })
        .await;
    match res {
        Ok(done) => {
            let mut runs = lock(&hub.inner.runs);
            for (r, upto) in done {
                if let Some(p) = runs.get_mut(&r) {
                    p.persisted = p.persisted.max(upto);
                }
            }
        }
        Err(e) => tracing::warn!(error = %e, "flushing streamed text failed"),
    }
}

/// Drops everything held in memory for a run that is over.
pub(super) fn forget_run(hub: &NodeHub, run: &RunId) {
    lock(&hub.inner.chunks).retain(|(r, _), _| r != &run.0);
    lock(&hub.inner.streams).retain(|(r, _), _| r != run);
}

async fn event(
    hub: &NodeHub,
    device: &DeviceId,
    out: &mpsc::Sender<HubToNode>,
    ev: AgentEventFrame,
) {
    if chunk_in_memory(hub, device, &ev).is_some() {
        return;
    }
    // Buffered text goes in before anything else from this run, so the timeline keeps its order, and
    // the database cursor catches up with the chunks taken in memory (else `last + 1` refuses this).
    flush_streams(hub, Some(&ev.fence.run)).await;
    // A gap the node never filled (an old node, or a bug): past the limit, record it and move on.
    let give_up = {
        let limit = GAP_GIVE_UP_BEATS * i64::from(hub.inner.opts.heartbeat_ms);
        lock(&hub.inner.runs)
            .get(&ev.fence.run)
            .and_then(|p| p.gap)
            .filter(|(expected, since)| ev.seq > *expected && now_ms() - since >= limit)
            .map(|(expected, _)| expected)
    };
    // Delta chunk numbers are per item, in memory: a gap only makes the client wait for a snapshot.
    let mut seqs = {
        let chunks = lock(&hub.inner.chunks);
        let key_item = match &ev.event {
            AgentEvent::MessageChunk { item, .. } => Some(item.clone()),
            _ => None,
        };
        key_item.map(|i| {
            let k = (ev.fence.run.0.clone(), i);
            let n = chunks.get(&k).copied().unwrap_or(0) + 1;
            (k, n)
        })
    };
    let next = seqs.as_ref().map_or(0, |s| s.1);
    let run = ev.fence.run.clone();
    let fence = ev.fence.clone();
    let seq = ev.seq;
    let note = SessionNote::of(&ev.event);
    let dev = device.clone();
    let res = hub
        .store()
        .write(move |tx| {
            // Only for the run's own node under a current fence, and from the database cursor: an
            // event from another node or an old attempt must not move the cursor (#374 round 2 N1).
            if give_up.is_some()
                && let Some(last) = owned_cursor(tx, &dev, &ev.fence).map_err(store_err)?
                && last + 1 < ev.seq
            {
                tracing::warn!(run = %ev.fence.run, from = last + 1, to = ev.seq - 1, "node never filled a gap; recording it as lost");
                mark_lost(tx, &ev.fence, last + 1, ev.seq - 1, None).map_err(store_err)?;
            }
            apply(tx, &dev, &ev, &mut |_| next).map_err(store_err)
        })
        .await;
    match res {
        Ok(Applied::Done(after)) => {
            if let Some(p) = lock(&hub.inner.runs).get_mut(&run) {
                p.seen = p.seen.max(seq);
                p.persisted = p.persisted.max(seq);
                p.gap = None;
            }
            hub.acked(&run);
            log_timing(hub, &run, &note, after.ended);
            match &note {
                SessionNote::Started(r) => hub.note_session(device, &fence, Some(r), false, false),
                SessionNote::Ended { reusable: true } if after.ended => {
                    hub.note_session(device, &fence, None, true, false)
                }
                _ => {}
            }
            if let Some((item, row)) = after.row {
                lock(&hub.inner.streams)
                    .entry((run.clone(), item))
                    .or_insert_with(|| StreamBuf {
                        fence: fence.clone(),
                        row,
                        pending: String::new(),
                        since: now_ms(),
                    });
            }
            if let (Some(d), Some(api)) = (after.delta, hub.api()) {
                if let Some((k, n)) = seqs.take() {
                    lock(&hub.inner.chunks).insert(k, n);
                }
                api.publish_delta(d);
            }
            if after.ended {
                queue_capture(
                    hub,
                    format!("session-turn:{}:{}", run.0, seq),
                    format!("run:{}", run.0),
                    "session_turn",
                    device.0.clone(),
                    serde_json::json!({"run_id": run.0, "event_seq": seq, "event": "turn_ended"}),
                );
            }
            if after.patrol_finished {
                queue_capture(
                    hub,
                    format!("patrol:{}", run.0),
                    format!("run:{}", run.0),
                    "patrol",
                    device.0.clone(),
                    serde_json::json!({"run_id": run.0, "completed": true}),
                );
            }
            if after.ended {
                lock(&hub.inner.runs).remove(&run);
                forget_run(hub, &run);
                hub.inner.poke.notify_one();
                hub.inner.lanes.wake();
            }
        }
        Ok(Applied::Duplicate) => {}
        // Something before this event was lost (relay drop, link re-registration): tell the node
        // where we are now instead of at the next heartbeat.
        Ok(Applied::Gap(expected)) => {
            if let Some(p) = lock(&hub.inner.runs).get_mut(&run)
                && p.gap.is_none_or(|(e, _)| e != expected)
            {
                p.gap = Some((expected, now_ms()));
            }
            hub.ack_after_gap(device, out).await;
        }
        Ok(Applied::Stale(why)) => stop_stale(hub, device, out, fence, why).await,
        Err(e) => tracing::warn!(node = %device, error = %e, "applying node event failed"),
    }
}

/// What an applied event says about the run's session and timing.
enum SessionNote {
    Started(String),
    /// `reusable`: the turn ended cleanly and the session is still there to take the next prompt.
    Ended {
        reusable: bool,
    },
    Output(&'static str),
    Other,
}

impl SessionNote {
    fn of(ev: &AgentEvent) -> Self {
        match ev {
            AgentEvent::SessionStarted { session_ref, .. } => Self::Started(session_ref.clone()),
            AgentEvent::TurnEnded { stop_reason, .. } => Self::Ended {
                reusable: matches!(
                    stop_reason,
                    StopReason::EndTurn
                        | StopReason::MaxTokens
                        | StopReason::Refusal
                        | StopReason::Cancelled
                ),
            },
            AgentEvent::MessageChunk { .. } => Self::Output("message"),
            AgentEvent::ThoughtChunk { .. } => Self::Output("thought"),
            AgentEvent::ToolCall { .. } => Self::Output("tool"),
            AgentEvent::Plan { .. } => Self::Output("plan"),
            _ => Self::Other,
        }
    }
}

/// Info-level timing per run, no content: when the agent's session was ready, its first output, the end
/// (ms since the hub sent the command). Read with the node's own lines to split session start from model.
fn log_timing(hub: &NodeHub, run: &RunId, note: &SessionNote, ended: bool) {
    let mut runs = lock(&hub.inner.runs);
    let Some(p) = runs.get_mut(run) else {
        return;
    };
    let ms = p.sent_at.elapsed().as_millis() as u64;
    match note {
        SessionNote::Started(_) => {
            tracing::info!(run = %run, lane = %p.fence.lane.0, ms, "timing: agent session ready");
        }
        SessionNote::Output(kind) if !p.first_output => {
            p.first_output = true;
            tracing::info!(run = %run, lane = %p.fence.lane.0, ms, kind, "timing: first agent output");
        }
        SessionNote::Ended { .. } if ended => {
            tracing::info!(run = %run, lane = %p.fence.lane.0, ms, "timing: turn ended");
        }
        _ => {}
    }
}

/// The node can't resend `from_seq..=to_seq`. Taken only when it starts at or before the next seq the
/// hub expects and reaches past it; anything still missing before it is resent first.
async fn events_lost(
    hub: &NodeHub,
    device: &DeviceId,
    out: &mpsc::Sender<HubToNode>,
    l: EventsLost,
) {
    if l.to_seq < l.from_seq || l.to_seq - l.from_seq >= EVENTS_LOST_MAX_SPAN {
        return;
    }
    flush_streams(hub, Some(&l.fence.run)).await;
    let dev = device.clone();
    let lost = l.clone();
    let res = hub
        .store()
        .write(move |tx| {
            let Some(last) = owned_cursor(tx, &dev, &lost.fence).map_err(store_err)? else {
                return Ok::<_, StoreError>(None);
            };
            if lost.to_seq <= last {
                return Ok(Some(true)); // already past it
            }
            if lost.from_seq > last + 1 {
                return Ok(Some(false)); // something before it is missing: resend first
            }
            mark_lost(tx, &lost.fence, last + 1, lost.to_seq, Some(lost.reason))
                .map_err(store_err)?;
            Ok(Some(true))
        })
        .await;
    match res {
        Ok(Some(true)) => {
            if let Some(p) = lock(&hub.inner.runs).get_mut(&l.fence.run) {
                p.seen = p.seen.max(l.to_seq);
                p.persisted = p.persisted.max(l.to_seq);
                p.gap = None;
            }
            hub.acked(&l.fence.run);
            // Tell the node at once so it sends what follows the lost range.
            hub.ack_after_gap(device, out).await;
        }
        Ok(Some(false)) => hub.ack_after_gap(device, out).await,
        Ok(None) => {}
        Err(e) => tracing::warn!(node = %device, error = %e, "recording lost events failed"),
    }
}

/// The run's database cursor, if `device` owns the run and `fence` is current; else `None`.
fn owned_cursor(
    tx: &WriteTx<'_>,
    device: &DeviceId,
    fence: &Fence,
) -> Result<Option<u64>, LaneError> {
    let owner: Option<Option<String>> = tx
        .query_row(
            "SELECT node_id FROM runs WHERE id = ?1",
            [&fence.run.0],
            |r| r.get(0),
        )
        .optional()?;
    if !matches!(owner, Some(Some(ref n)) if *n == device.0) {
        return Ok(None);
    }
    Ok(check_fence(tx, fence)?.ok())
}

/// Records `from..=to` of a run as lost: a `notice` item the timeline shows, and the cursor moved to
/// `to`. `reason = None`: the hub gave up waiting for a resend.
fn mark_lost(
    tx: &WriteTx<'_>,
    fence: &Fence,
    from: u64,
    to: u64,
    reason: Option<EventsLostReason>,
) -> Result<(), LaneError> {
    let n = to - from + 1;
    let why = match reason {
        Some(EventsLostReason::BufferFull) => "节点断线缓冲满了",
        Some(EventsLostReason::JournalFull) => "节点未确认日志满了",
        Some(EventsLostReason::Other) => "节点补不出",
        None => "节点一直没补上",
    };
    tracing::warn!(run = %fence.run, from, to, why, "node events lost");
    tx.execute(
        "INSERT INTO run_items(lane, run_id, node_item, kind, status, ts, ended_at, text)
         VALUES (?1, ?2, ?3, 'notice', 'done', ?4, ?4, ?5)
         ON CONFLICT(run_id, node_item) DO NOTHING",
        params![
            fence.lane.0,
            fence.run.0,
            format!("ut:events_lost:{}:{from}", fence.attempt),
            tx.now(),
            format!("丢了 {n} 条事件（第 {from}–{to} 条，{why}），这段输出可能不完整。"),
        ],
    )?;
    tx.execute(
        "UPDATE lanes SET last_item_at = ?2 WHERE id = ?1",
        params![fence.lane.0, tx.now()],
    )?;
    tx.prepare_cached("UPDATE runs SET last_event_seq = ?2 WHERE id = ?1 AND last_event_seq < ?2")?
        .execute(params![fence.run.0, to as i64])?;
    tx.prepare_cached("UPDATE runs SET status = 'running' WHERE id = ?1 AND status = 'starting'")?
        .execute([&fence.run.0])?;
    Ok(())
}

/// The node is still producing for a run the hub dropped (ended, older attempt or epoch): tell it once
/// to stop, so it doesn't keep working for nobody.
async fn stop_stale(
    hub: &NodeHub,
    device: &DeviceId,
    out: &mpsc::Sender<HubToNode>,
    fence: Fence,
    why: StaleWhy,
) {
    if !matches!(
        why,
        StaleWhy::RunEnded(_) | StaleWhy::OldAttempt { .. } | StaleWhy::OldEpoch { .. }
    ) {
        return;
    }
    {
        let mut done = lock(&hub.inner.cancelled);
        if done.len() > 4096 {
            done.clear();
        }
        if !done.insert((fence.run.clone(), fence.attempt)) {
            return;
        }
    }
    let id = hub.next_cmd_id();
    tracing::info!(run = %fence.run, node = %device, ?why, "telling the node to stop a stale run");
    let _ = out
        .send(HubToNode::Command(ut_protocol::node::NodeCommand {
            id,
            cmd: NodeCmd::Cancel { fence },
        }))
        .await;
}

/// The session sat idle for two heartbeats while its run stayed open: the turn is over on the node and
/// its `TurnEnded` was lost (the resend cursor did not bring it back). Close the run as done.
async fn close_idle(hub: &NodeHub, run: &RunId) {
    lock(&hub.inner.runs).remove(run);
    flush_streams(hub, Some(run)).await;
    forget_run(hub, run);
    let r = run.clone();
    let res = hub
        .store()
        .write(move |tx| {
            let ended = end_run(
                tx,
                &r,
                &RunEnd {
                    stop_reason: Some("turn_end_lost".into()),
                    ..RunEnd::new(RunStatus::Done)
                },
            )
            .map_err(store_err)?;
            if ended {
                tx.execute(
                    "UPDATE run_items SET status = 'done', ended_at = ?2 WHERE run_id = ?1 AND status = 'streaming'",
                    params![r.0, tx.now()],
                )?;
            }
            Ok::<_, StoreError>(())
        })
        .await;
    if let Err(e) = res {
        tracing::warn!(run = %run, error = %e, "closing an idle run failed");
    }
    hub.inner.lanes.wake();
}

async fn result(hub: &NodeHub, r: CommandResult) {
    let Some(pending) = lock(&hub.inner.pending).remove(&r.id) else {
        return;
    };
    if let Pending::OneShot { call_id, .. } = &pending.what {
        hub.one_shot_answered(call_id, r.outcome);
        return;
    }
    if let Pending::Warm(fence) = &pending.what {
        super::warm::answered(hub, &pending.node, fence, &r.outcome).await;
        return;
    }
    if let Pending::Compact { lane, .. } = &pending.what {
        compacted(hub, lane, r.outcome).await;
        return;
    }
    if let Pending::Answer {
        approval_id,
        delivery_attempt,
        ..
    } = &pending.what
    {
        let (status, error) = match r.outcome {
            CommandOutcome::Ok => ("delivered", "".to_owned()),
            CommandOutcome::Rejected { reason } => {
                ("failed", format!("node rejected answer: {reason}"))
            }
            CommandOutcome::Failed { message, .. } => {
                ("failed", format!("node failed to answer: {message}"))
            }
            other => (
                "failed",
                format!("node returned unexpected answer result: {other:?}"),
            ),
        };
        let id = approval_id.clone();
        let attempt = *delivery_attempt;
        let store = hub.store().clone();
        let status = status.to_owned();
        tokio::spawn(async move {
            let _ = store
                .write(move |tx| {
                    tx.execute(
                        "UPDATE approvals SET answer_delivery_status = ?2, answer_delivery_error = ?3,
                                answer_delivery_updated_at = ?4
                         WHERE id = ?1 AND answer_delivery_status = 'sending'
                           AND answer_delivery_attempts = ?5",
                        params![id, status, (!error.is_empty()).then_some(error), tx.now(), attempt],
                    )?;
                    Ok::<_, StoreError>(())
                })
                .await;
        });
        return;
    }
    let failed = match &r.outcome {
        CommandOutcome::Rejected { reason } => Some(format!("rejected: {reason}")),
        CommandOutcome::Failed { class, message } => Some(format!("failed ({class:?}): {message}")),
        // A node that does not know the command (older build, or one still answering `Rejected` for
        // unknown commands): it can't do it here; the run goes back to the queue either way.
        CommandOutcome::Unsupported { reason } => Some(format!(
            "unsupported: {}",
            reason
                .as_deref()
                .unwrap_or("command not known to this node")
        )),
        _ => None,
    };
    match (pending.what, failed) {
        (Pending::Run(run), Some(why)) => {
            tracing::info!(run = %run, why, "node did not take the run; re-queued");
            give_back(hub, &run, "node_refused").await;
        }
        (Pending::Run(run), None) => {
            hub.acked(&run);
            if let CommandOutcome::OneShot {
                native_tools_unrestricted: true,
                ..
            } = &r.outcome
            {
                mark_native_tools_open(hub, &run).await;
            }
        }
        (Pending::Interject(req), Some(_)) => not_applied(hub, &req).await,
        (Pending::Other(what), Some(why)) => tracing::info!(what, why, "node command not done"),
        _ => {}
    }
}

/// The node's answer to the owner's `/compact`: the context left goes onto the thread.
async fn compacted(hub: &NodeHub, lane: &ut_protocol::api::types::LaneId, outcome: CommandOutcome) {
    match outcome {
        CommandOutcome::Compacted {
            context_used,
            context_size,
            commands,
            via,
        } => {
            tracing::info!(lane = %lane.0, ?via, ?context_used, "lane compacted");
            let l = lane.0.clone();
            let res = hub
                .store()
                .write(move |tx| {
                    let commands = (!commands.is_empty()).then_some(commands);
                    set_lane_context(tx, &l, context_used, context_size, commands.as_deref())
                        .map_err(StoreError::from)
                })
                .await;
            if let Err(e) = res {
                tracing::warn!(lane = %lane.0, error = %e, "recording compaction failed");
            }
        }
        CommandOutcome::Ok => tracing::info!(lane = %lane.0, "lane compacted (older node)"),
        other => tracing::info!(lane = %lane.0, outcome = ?other, "compaction not done"),
    }
}

/// D22: the node ran this light call with the agent's native tools on (it can't switch them off). Allowed;
/// recorded on the run so the run and role views show it, and logged for the audit trail.
async fn mark_native_tools_open(hub: &NodeHub, run: &RunId) {
    tracing::info!(run = %run, "light run ran with native tools on (D22)");
    let r = run.clone();
    let res = hub
        .store()
        .write(move |tx| {
            tx.execute(
                "UPDATE runs SET native_tools_open = 1 WHERE id = ?1 AND native_tools_open = 0",
                [&r.0],
            )?;
            Ok::<_, StoreError>(())
        })
        .await;
    if let Err(e) = res {
        tracing::warn!(error = %e, "recording the native-tools mark failed");
    }
}

/// A node that lost the seat hands back what it finished; it only annotates the handoff (§5). Accepted
/// only from the node that held that epoch; a repeat replaces the earlier report for the same lane.
async fn stale(hub: &NodeHub, device: &DeviceId, r: StaleReport) {
    if r.epoch >= hub.current_epoch() {
        tracing::debug!(node = %device, epoch = r.epoch, "stale report for the current epoch ignored");
        return;
    }
    let dev = device.clone();
    let res = hub
        .store()
        .write(move |tx| {
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT id, stale_json FROM seat_handoffs WHERE from_epoch = ?1 AND from_node = ?2",
                    params![r.epoch as i64, dev.0],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((handoff, json)) = row else {
                tracing::info!(node = %dev, epoch = r.epoch, "stale report from a node that did not hold that epoch");
                return Ok::<_, StoreError>(());
            };
            let mut all: Vec<StaleReport> = serde_json::from_str(&json).unwrap_or_default();
            all.retain(|x| !(x.lane == r.lane && x.epoch == r.epoch));
            all.push(r.clone());
            tx.execute(
                "UPDATE seat_handoffs SET stale_json = ?2 WHERE id = ?1",
                params![handoff, serde_json::to_string(&all)?],
            )?;
            apply_stale(tx, &handoff, &r)?;
            Ok(())
        })
        .await;
    if let Err(e) = res {
        tracing::warn!(error = %e, "attaching stale report failed");
    }
}

/// `Probes` replaces the entries of the agents it lists and keeps the rest (an older node sends one
/// agent after `NodeCmd::Probe`); `NodeHello` replaces the whole list.
pub(super) fn merge_probes(old: Option<&str>, fresh: Vec<AgentProbe>) -> String {
    let mut all: Vec<AgentProbe> = old
        .and_then(|o| serde_json::from_str(o).ok())
        .unwrap_or_default();
    all.retain(|p| !fresh.iter().any(|f| f.agent == p.agent));
    all.extend(fresh);
    all.sort_by(|a, b| a.agent.cmp(&b.agent));
    serde_json::to_string(&all).unwrap_or_else(|_| "[]".into())
}
