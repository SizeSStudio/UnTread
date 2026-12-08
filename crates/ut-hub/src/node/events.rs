//! Node → hub frames. Agent events go through the fence (`accept_event`) in the same transaction that
//! applies them; anything from an old epoch or an old attempt is dropped and changes nothing (S2).

use rusqlite::{OptionalExtension, params};
use tokio::sync::mpsc;
use ut_protocol::api::stream::Delta;
use ut_protocol::api::types::{DeviceId, ItemId, VersionReport};
use ut_protocol::api::views::{
    ApprovalOption, ApprovalOptionKind, EntityKind, RunStatus, ToolCallView,
};
use ut_protocol::node::{
    AgentEvent, AgentEventFrame, CommandOutcome, CommandResult, HubToNode, McpResult, NodeFrame,
    StaleReport, StopReason, WaitOption,
};

use super::launch::{give_back, not_applied, revoke_run_tokens};
use super::{NodeHub, Pending, lock};
use crate::lane::{
    Accept, LaneError, RunEnd, accept_event, finish_run, interject_result, set_session_ref,
    wire_str,
};
use crate::store::{ChangeOp, StoreError, WriteTx, ids, now_ms};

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
            hub.heartbeat(device, hb.sessions);
            let _ = out
                .send(HubToNode::HeartbeatAck {
                    ts: now_ms(),
                    epoch: hub.current_epoch(),
                })
                .await;
            hub.inner.poke.notify_one();
        }
        NodeFrame::Event(ev) => event(hub, device, ev).await,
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
            let Some(sha) = chunk.blob.0.strip_prefix("blob:").map(str::to_owned) else {
                return;
            };
            let (offset, total, data, blob) = (chunk.offset, chunk.total, chunk.data, chunk.blob);
            let len = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &data)
                .map(|d| d.len() as u64)
                .unwrap_or(0);
            let res = tokio::task::spawn_blocking(move || {
                crate::api::blobs::put_chunk(&dir, &sha, offset, total, &data)
            })
            .await;
            let (next, complete) = match res {
                Ok(Ok((_, complete))) => (offset + len, complete),
                _ => (offset, false),
            };
            let _ = out
                .send(HubToNode::BlobAck {
                    blob,
                    next_offset: next,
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

fn stop_status(s: StopReason) -> (RunStatus, Option<Option<i64>>) {
    match s {
        StopReason::EndTurn | StopReason::MaxTokens | StopReason::Refusal => {
            (RunStatus::Done, None)
        }
        StopReason::Cancelled => (RunStatus::Stopped, None),
        StopReason::Error => (RunStatus::Failed, None),
        // The node stopped itself on a lost lease and the epoch did not change: treat it as an upstream
        // interruption and let the turn continue (§5「断连节点不再写」).
        StopReason::Fenced => (RunStatus::Failed, Some(None)),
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

fn apply(
    tx: &WriteTx<'_>,
    ev: &AgentEventFrame,
    chunk_seq: &mut dyn FnMut(&str) -> u32,
) -> Result<Option<After>, LaneError> {
    match accept_event(tx, &ev.fence, ev.seq)? {
        Accept::Fresh => {}
        Accept::Duplicate => return Ok(Some(After::default())),
        Accept::Stale(why) => {
            tracing::info!(run = %ev.fence.run, ?why, "dropping stale node event");
            return Ok(None);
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
        }
        AgentEvent::ThoughtChunk { item, text } => {
            upsert_item(
                tx,
                ev,
                Item {
                    text: Some(text),
                    append: true,
                    ..Item::new(item, "thought")
                },
            )?;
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
        } => {
            let (status, requeue) = stop_status(*stop_reason);
            let end = RunEnd {
                status,
                stop_reason: Some(wire_str(stop_reason)),
                snapshot: snapshot.clone(),
                head: head.clone(),
                requeue,
            };
            if finish_run(tx, &ev.fence, &end)?.is_ok() {
                revoke_run_tokens(tx, &ev.fence.run.0, tx.now())?;
                // Items still streaming when the turn ends are closed out.
                tx.execute(
                    "UPDATE run_items SET status = 'done', ended_at = ?2 WHERE run_id = ?1 AND status = 'streaming'",
                    params![ev.fence.run.0, ev.ts],
                )?;
                after.ended = true;
            }
        }
    }
    Ok(Some(after))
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

async fn event(hub: &NodeHub, device: &DeviceId, ev: AgentEventFrame) {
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
    let res = hub
        .store()
        .write(move |tx| {
            apply(tx, &ev, &mut |_| next).map_err(|e| match e {
                LaneError::Store(s) => s,
                other => StoreError::Io(std::io::Error::other(other.to_string())),
            })
        })
        .await;
    match res {
        Ok(Some(after)) => {
            if let (Some(d), Some(api)) = (after.delta, hub.api()) {
                if let Some((k, n)) = seqs.take() {
                    lock(&hub.inner.chunks).insert(k, n);
                }
                api.publish_delta(d);
            }
            if after.ended {
                lock(&hub.inner.runs).remove(&run);
                lock(&hub.inner.chunks).retain(|(r, _), _| r != &run.0);
                hub.inner.poke.notify_one();
            }
        }
        Ok(None) => {}
        Err(e) => tracing::warn!(node = %device, error = %e, "applying node event failed"),
    }
}

async fn result(hub: &NodeHub, r: CommandResult) {
    let Some(pending) = lock(&hub.inner.pending).remove(&r.id) else {
        return;
    };
    let failed = match &r.outcome {
        CommandOutcome::Rejected { reason } => Some(format!("rejected: {reason}")),
        CommandOutcome::Failed { class, message } => Some(format!("failed ({class:?}): {message}")),
        // An older node that does not know the command: it can't do it, don't resend (cross-end rule).
        CommandOutcome::Unsupported { reason } => Some(format!(
            "unsupported: {}",
            reason
                .as_deref()
                .unwrap_or("command not known to this node")
        )),
        _ => None,
    };
    match (pending, failed) {
        (Pending::Run(run), Some(why)) => {
            tracing::info!(run = %run, why, "node did not take the run; re-queued");
            give_back(hub, &run, "node_refused").await;
        }
        (Pending::Interject(req), Some(_)) => not_applied(hub, &req).await,
        (Pending::Other(what), Some(why)) => tracing::info!(what, why, "node command not done"),
        _ => {}
    }
}

/// A node that lost the seat hands back what it finished; it only annotates the handoff (§5).
async fn stale(hub: &NodeHub, device: &DeviceId, r: StaleReport) {
    if r.epoch >= hub.current_epoch() {
        tracing::debug!(node = %device, epoch = r.epoch, "stale report for the current epoch ignored");
        return;
    }
    let json = serde_json::to_string(&r).unwrap_or_default();
    let epoch = r.epoch as i64;
    let res = hub
        .store()
        .write(move |tx| {
            tx.execute(
                "UPDATE seat_handoffs SET stale_json = json_insert(stale_json, '$[#]', json(?1))
                 WHERE from_epoch = ?2",
                params![json, epoch],
            )?;
            Ok::<_, StoreError>(())
        })
        .await;
    if let Err(e) = res {
        tracing::warn!(error = %e, "attaching stale report failed");
    }
}
