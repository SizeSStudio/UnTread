//! Node → hub frames. Agent events go through the fence (`accept_event`) in the same transaction that
//! applies them, and must come from the node the run was placed on; anything from an old epoch or an old
//! attempt is dropped and changes nothing (S2), and the node is told once to stop that run.
//!
//! Streaming chunks don't get a write transaction each: the first chunk of an item creates its row, later
//! ones are checked against the placed run in memory, go out as deltas at once, and are appended to the
//! row in batches (every `flush_ms`, and before the item's next non-chunk event).

use rusqlite::{OptionalExtension, params};
use tokio::sync::mpsc;
use ut_protocol::api::stream::Delta;
use ut_protocol::api::types::{DeviceId, ItemId, RunId, TsMs, VersionReport};
use ut_protocol::api::views::{
    ApprovalOption, ApprovalOptionKind, EntityKind, RunStatus, ToolCallView,
};
use ut_protocol::node::{
    AgentEvent, AgentEventFrame, CommandOutcome, CommandResult, Fence, HubToNode, McpResult,
    NodeCmd, NodeFrame, StaleReport, StopReason, WaitOption,
};

use super::launch::{apply_stale, give_back, not_applied, store_err};
use super::{NodeHub, Pending, lock, seat};
use crate::lane::{
    Accept, LaneError, RunEnd, StaleWhy, accept_event, check_fence, end_run, finish_run,
    interject_result, set_session_ref, wire_str,
};
use crate::store::{ChangeOp, StoreError, WriteTx, ids, now_ms};

/// Streaming text not yet in `run_items` for one (run, node item).
#[derive(Debug, Clone)]
pub(super) struct StreamBuf {
    fence: Fence,
    row: i64,
    pending: String,
    since: TsMs,
}

pub(super) fn record_version(
    tx: &WriteTx<'_>,
    device: &DeviceId,
    v: &VersionReport,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO version_reports(device_id, component, commit_sha, version, build_seq, target, built_at,
                                     externals_json, reported_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(device_id, component, commit_sha) DO UPDATE SET
           version = excluded.version, build_seq = excluded.build_seq, target = excluded.target,
           built_at = excluded.built_at, externals_json = excluded.externals_json,
           reported_at = excluded.reported_at",
        params![
            device.0,
            wire_str(&v.component),
            v.commit,
            v.version,
            v.build_seq.map(|b| b as i64),
            v.target,
            v.built_at,
            serde_json::to_string(&v.externals).unwrap_or_else(|_| "[]".into()),
            tx.now()
        ],
    )?;
    tx.emit(EntityKind::Device, &device.0, ChangeOp::Upsert)?;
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
        NodeFrame::Probes { agents } => {
            let d = device.clone();
            let probes = serde_json::to_string(&agents).unwrap_or_else(|_| "[]".into());
            let _ = hub
                .store()
                .write(move |tx| {
                    tx.execute(
                        "UPDATE devices SET probes_json = ?2 WHERE id = ?1",
                        params![d.0, probes],
                    )?;
                    tx.emit(EntityKind::Node, &d.0, ChangeOp::Upsert)?;
                    Ok::<_, StoreError>(())
                })
                .await;
            hub.inner.poke.notify_one();
        }
        NodeFrame::McpCall(call) => {
            // The untread MCP server is its own package; until it plugs in, every call is refused.
            let _ = out
                .send(HubToNode::McpResult(McpResult {
                    call_id: call.call_id,
                    ok: false,
                    result: serde_json::json!({ "error": "untread MCP is not available on this hub yet" }),
                }))
                .await;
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
            tracing::debug!(node = %device, root = %p.root_path, "project file report (projects not wired yet)");
        }
        NodeFrame::Hello(_) | NodeFrame::Auth(_) | NodeFrame::Pair(_) => {}
    }
}

fn stop_status(s: StopReason) -> RunStatus {
    match s {
        StopReason::EndTurn | StopReason::MaxTokens | StopReason::Refusal => RunStatus::Done,
        StopReason::Cancelled => RunStatus::Stopped,
        // `Fenced` is handled by `carry_over` before this is asked.
        StopReason::Error | StopReason::Fenced => RunStatus::Failed,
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

fn upsert_item(tx: &WriteTx<'_>, ev: &AgentEventFrame, it: Item<'_>) -> Result<i64, LaneError> {
    let Item {
        node_item,
        kind,
        text,
        append,
        done,
        tool,
    } = it;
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
    Ok(tx.query_row(
        "SELECT id FROM run_items WHERE run_id = ?1 AND node_item = ?2",
        params![ev.fence.run.0, node_item],
        |r| r.get(0),
    )?)
}

/// Result of applying one event in its transaction.
enum Applied {
    Done(After),
    Duplicate,
    Gap,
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
        Accept::Gap { .. } => return Ok(Applied::Gap),
        Accept::Stale(why) => {
            tracing::info!(run = %ev.fence.run, ?why, "dropping stale node event");
            return Ok(Applied::Stale(why));
        }
    }
    let mut after = After::default();
    match &ev.event {
        AgentEvent::SessionStarted { session_ref, .. } => {
            set_session_ref(tx, &ev.fence, session_ref)?;
        }
        AgentEvent::MessageChunk { item, text } => {
            let id = upsert_item(
                tx,
                ev,
                Item {
                    text: Some(text),
                    append: true,
                    ..Item::new(item, "assistant")
                },
            )?;
            after.delta = Some(Delta {
                run: ev.fence.run.clone(),
                item: ItemId(id.to_string()),
                chunk_seq: chunk_seq(item),
                text: text.clone(),
            });
            after.row = Some((item.clone(), id));
        }
        AgentEvent::ThoughtChunk { item, text } => {
            let id = upsert_item(
                tx,
                ev,
                Item {
                    text: Some(text),
                    append: true,
                    ..Item::new(item, "thought")
                },
            )?;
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
                // Only stats in the row; the full diff lives in a blob (schema.md run_items).
                tool.diff = Some(ut_protocol::api::views::DiffPayload {
                    files: d.files.clone(),
                    unified: None,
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
            card(tx, ev, "glance", request_id, title, detail, &o)?;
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
            card(tx, ev, "ask", request_id, question, question, &o)?;
        }
        AgentEvent::InterjectResult { input, applied } => {
            let _ = interject_result(tx, &ev.fence, input, *applied)?;
        }
        AgentEvent::Error {
            class,
            fingerprint,
            message,
            ..
        } => {
            // The session supervisor (E4) consumes these; until then they are logged, not acted on.
            tracing::info!(run = %ev.fence.run, ?class, fingerprint, message, "agent error");
        }
        AgentEvent::Usage {
            input_tokens,
            output_tokens,
            cost_usd,
        } => {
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
                after.ended = true;
            }
        }
    }
    Ok(Applied::Done(after))
}

fn card(
    tx: &WriteTx<'_>,
    ev: &AgentEventFrame,
    kind: &str,
    request_id: &str,
    title: &str,
    detail: &str,
    opts: &[ApprovalOption],
) -> Result<(), LaneError> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM approvals WHERE run_id = ?1 AND request_id = ?2)",
        params![ev.fence.run.0, request_id],
        |r| r.get(0),
    )?;
    if exists {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO approvals(id, kind, status, origin_lane, run_id, request_id, attempt, title, detail,
                               options_json, created_at)
         VALUES (?1, ?2, 'pending', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            ids::new_id("ap"),
            kind,
            ev.fence.lane.0,
            ev.fence.run.0,
            request_id,
            ev.fence.attempt,
            title.chars().take(200).collect::<String>(),
            detail,
            serde_json::to_string(opts)?,
            tx.now()
        ],
    )?;
    Ok(())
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
    let (item, text, message) = is_chunk(&ev.event)?;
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
    if message && let Some(api) = hub.api() {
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

/// Writes buffered streaming text: everything due (`flush_ms`), or all of one run's before its next
/// non-chunk event. Each buffer re-checks its fence in the transaction (S2).
pub(super) async fn flush_streams(hub: &NodeHub, run: Option<&RunId>) {
    let due_before = now_ms() - hub.inner.opts.flush_ms;
    let todo: Vec<(Fence, i64, String)> = {
        let mut streams = lock(&hub.inner.streams);
        streams
            .iter_mut()
            .filter(|((r, _), b)| {
                !b.pending.is_empty() && (run.is_some_and(|x| x == r) || b.since <= due_before)
            })
            .map(|(_, b)| (b.fence.clone(), b.row, std::mem::take(&mut b.pending)))
            .collect()
    };
    if todo.is_empty() {
        return;
    }
    let res = hub
        .store()
        .write(move |tx| {
            for (fence, row, text) in &todo {
                if check_fence(tx, fence).map_err(store_err)?.is_err() {
                    continue;
                }
                tx.execute(
                    "UPDATE run_items SET text = COALESCE(text, '') || ?2 WHERE id = ?1",
                    params![row, text],
                )?;
            }
            Ok::<_, StoreError>(())
        })
        .await;
    if let Err(e) = res {
        tracing::warn!(error = %e, "flushing streamed text failed");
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
    // Buffered text goes in before anything else from this run, so the timeline keeps its order.
    if is_chunk(&ev.event).is_none() {
        flush_streams(hub, Some(&ev.fence.run)).await;
    }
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
    let dev = device.clone();
    let res = hub
        .store()
        .write(move |tx| apply(tx, &dev, &ev, &mut |_| next).map_err(store_err))
        .await;
    match res {
        Ok(Applied::Done(after)) => {
            if let Some(p) = lock(&hub.inner.runs).get_mut(&run) {
                p.seen = p.seen.max(seq);
            }
            hub.acked(&run);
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
                lock(&hub.inner.runs).remove(&run);
                forget_run(hub, &run);
                hub.inner.poke.notify_one();
                hub.inner.lanes.wake();
            }
        }
        Ok(Applied::Duplicate) => {}
        // Something before this event was lost (relay drop, link re-registration): tell the node
        // where we are now instead of at the next heartbeat.
        Ok(Applied::Gap) => hub.ack_after_gap(device, out).await,
        Ok(Applied::Stale(why)) => stop_stale(hub, device, out, fence, why).await,
        Err(e) => tracing::warn!(node = %device, error = %e, "applying node event failed"),
    }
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
    let id = format!(
        "c{}",
        hub.inner
            .next_cmd
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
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
