// Worker agent resolution, node-wire external MCP assembly (#145), handoff assembly, session open, and turn dispatch.
import type { Db, Row } from "../db/db.ts";
import type { Hello } from "../../../protocol/node/hello.ts";
import { SessionOpenRes, type SessionOpen } from "../../../protocol/node/v1.ts";
import { putBlob } from "../blobs.ts";
import { redact } from "../tools/redact.ts";
import { executorsConf, harnessConf, type ExecutorChoice, type HarnessKind } from "../config/load.ts";
import { log } from "../log.ts";
import { NodeOffline } from "./nodes.ts";
import { recordTrace } from "../audit/traces.ts";
import { compileMcpForNode, recordMcpInjectTrace, type CompiledMcpBundle } from "../runner/mcp-inject.ts";
import type { SpecialistRunMeta } from "../tools/registry.ts";
import { permissionOf } from "./engine-events.ts";
import { handleNodeReconcile, notifyFailedDependents, notifyOriginLaneOnTaskEnd } from "./engine-finish.ts";
import { loadTaskGraph } from "./graph.ts";
import {
  errText, expectNodeResponse, getTask, HANDOFF_MAX, insertRunRow, isOrphanProfile, lane, mustTask, parseJson, profileOf,
  runId, TIMES, type EngineContext, type OpenSessionOpts,
} from "./engine-types.ts";

/**
 * Pick which executor (`agy | claude | codex | pi | acp:*`) should run a task on `hello`, honoring:
 *   1) per-task override `requested` (if non-empty and not "auto"),
 *   2) `models.yaml executors.worker` (explicit executor or "auto"),
 *   3) deterministic fallback order (`agy-acp` harness prefers `agy`, else `claude` → `agy` → `codex` → `pi` → node's first).
 * When an explicit or configured executor is unavailable on an online node, returns a readable error carrying the
 * node's `agent_probes` reason and available alternatives instead of failing silently.
 */
export function resolveWorkerAgent(
  requested: string | undefined | null,
  hello: Hello | undefined,
  cfg?: { worker?: ExecutorChoice; harnessKind?: HarnessKind },
): { agent: string | null; error?: string } {
  const rawReq = typeof requested === "string" ? requested.trim() : "";
  const req = rawReq && rawReq !== "auto" ? rawReq : undefined;
  const configured: ExecutorChoice = cfg?.worker ?? executorsConf().worker;
  const harnessKind: HarnessKind = cfg?.harnessKind ?? harnessConf().kind;

  // Node offline: preserve explicit/configured choice so it validates once the node comes online.
  if (!hello) {
    return { agent: req ?? (configured !== "auto" ? configured : null) };
  }

  const avail = hello.agents.map((a) => a.kind);
  const availSet = new Set(avail);
  const probeByKind = new Map((hello.agent_probes ?? []).map((p) => [p.kind, p]));

  const unavailableMsg = (kind: string, label: string): string => {
    const probe = probeByKind.get(kind);
    const why = probe?.reason ? `：${probe.reason}` : "";
    const alt = avail.length > 0
      ? `。当前节点可用执行器：${avail.join("、")}，可单次指定或在「设置 › 模型与路由」切换。`
      : "。当前节点暂无可用执行器，请安装并登录 agy / claude / codex / pi 后重试。";
    return `${label}「${kind}」在目标节点不可用${why}${alt}`;
  };

  if (req) {
    if (availSet.has(req)) return { agent: req };
    return { agent: null, error: unavailableMsg(req, "指定的执行器") };
  }

  if (configured !== "auto") {
    if (availSet.has(configured)) return { agent: configured };
    return { agent: null, error: unavailableMsg(configured, "默认任务执行器") };
  }

  const order = harnessKind === "agy-acp"
    ? ["agy", "claude", "codex", "pi"]
    : ["claude", "agy", "codex", "pi"];
  const picked = order.find((k) => availSet.has(k)) ?? avail[0] ?? null;
  if (picked) return { agent: picked };

  const reasons = (hello.agent_probes ?? [])
    .filter((p) => !p.available && p.reason)
    .map((p) => `${p.kind}：${p.reason}`);
  return {
    agent: null,
    error: reasons.length
      ? `这台节点暂无可用执行器（${reasons.join("；")}）`
      : "这台节点没报有哪个 agent",
  };
}

export interface NodeExternalMcpsWire {
  mcp_servers?: SessionOpen["mcp_servers"];
  mcp_conflict_policy?: SessionOpen["mcp_conflict_policy"];
  inject_untread_mcp?: SessionOpen["inject_untread_mcp"];
  review_patterns?: SessionOpen["review_patterns"];
}

/** #189: read specialist runtime policy persisted on a task (kv `task.specialist:<id>`). */
export function taskSpecialistOf(db: Db, id: string): SpecialistRunMeta | undefined {
  const raw = db.kvGet(`task.specialist:${id}`);
  if (!raw) return undefined;
  try {
    const o = JSON.parse(raw) as Partial<SpecialistRunMeta>;
    if (!o || typeof o !== "object" || typeof o.id !== "string" || !o.id) return undefined;
    return {
      id: o.id,
      name: typeof o.name === "string" && o.name ? o.name : o.id,
      domain: o.domain === "personal" ? "personal" : "work",
      readonly: o.readonly !== false,
      mcp_servers: Array.isArray(o.mcp_servers) ? o.mcp_servers.filter((x): x is string => typeof x === "string") : [],
    };
  } catch {
    return undefined;
  }
}

/**
 * #145: compile external MCP specs + harness review_patterns for node-wire dispatch.
 * NEVER sends Hub secrets.env across `/node/v1`; offline (lens) sessions receive zero external MCPs.
 * #189: when `specialist` is set, strictly filters external MCPs to `specialist.mcp_servers` (and excludes `write_capable` when `readonly`).
 */
export function buildNodeExternalMcps(opts: {
  agent: string;
  offline: boolean;
  ownToolCount: number;
  specialist?: SpecialistRunMeta;
}): { bundle?: CompiledMcpBundle; wire: NodeExternalMcpsWire } {
  if (opts.offline) return { wire: {} };
  const bundle = compileMcpForNode({
    agent: opts.agent,
    offline: false,
    ownToolCount: opts.ownToolCount,
    ...(opts.specialist
      ? { allowServerIds: opts.specialist.mcp_servers, readonlyOnly: opts.specialist.readonly }
      : {}),
  });
  const reviewPatterns = harnessConf().review_patterns;
  return {
    bundle,
    wire: {
      ...(bundle.servers.length ? { mcp_servers: bundle.servers } : {}),
      mcp_conflict_policy: bundle.conflictPolicy,
      inject_untread_mcp: bundle.injectUntread,
      ...(reviewPatterns.length ? { review_patterns: reviewPatterns } : {}),
    },
  };
}

/**
 * §办3.4 交接: by budget, from the record — first request, the latest turns, command results, progress.md — with
 * what was left out said so. No model writes it.
 */
export function buildTaskHandoff(db: Db, t: Row): string {
  const id = String(t.id);
  const parts: string[] = [`这是接着做的任务 ${id}（换了 session）。第一条要求：\n${String(t.goal)}${t.context ? `\n\n${String(t.context)}` : ""}`];
  const progress = db.one<{ body_json: string }>("SELECT body_json FROM run_items WHERE lane = ? AND kind = 'notice' AND name = 'progress' ORDER BY id DESC LIMIT 1", lane(id));
  if (progress) parts.push(`progress.md 最新：\n${String(parseJson(progress.body_json).text ?? "")}`);
  const rows = db.all<Row>("SELECT kind, name, body_json, status FROM run_items WHERE lane = ? AND kind IN ('assistant','tool') ORDER BY id DESC LIMIT 40", lane(id)).reverse();
  const lines = rows.map((r) => {
    const b = parseJson(r.body_json);
    if (r.kind === "assistant") return `[它] ${String(b.text ?? "")}`;
    const res = typeof b.result === "string" ? b.result : JSON.stringify(b.result ?? "");
    return `[${String(r.name ?? "工具")}${r.status === "error" ? " 出错" : ""}] ${JSON.stringify(b.args ?? "").slice(0, 300)} → ${res.slice(0, 600)}`;
  });
  const total = db.one<{ n: number }>("SELECT COUNT(*) AS n FROM run_items WHERE lane = ? AND kind IN ('assistant','tool')", lane(id))!.n;
  let out = parts.join("\n\n"), kept = 0;
  const body: string[] = [];
  for (let i = lines.length - 1; i >= 0; i--) {
    if (out.length + body.join("\n").length + lines[i]!.length > HANDOFF_MAX) break;
    body.unshift(lines[i]!);
    kept++;
  }
  if (body.length) out += `\n\n最近几步：\n${body.join("\n")}`;
  if (total > kept) out += `\n\n（更早的 ${total - kept} 步省掉了；要看可以让我把记录发给你）`;
  return redact(out);
}

/**
 * Open (or resume) the task's session: attempt + 1, turn 1. `resume`: the session_ref to resume; `handoff`: write
 * a handoff (moved machine or agent). The node's answer gives session_ref, the workdir and a worktree it made.
 */
export async function openTaskSession(ctx: EngineContext, id: string, o: OpenSessionOpts = {}): Promise<boolean> {
  const { db, nodes, h } = ctx.d;
  if (ctx.inFlightOps.has(id)) return false;
  const t = mustTask(db, id);
  if (t.status === "cancelled") return false;

  const reopenPayload = JSON.stringify({
    ...(o.resume ? { resume: o.resume } : {}),
    ...(o.prompt ? { prompt: o.prompt } : {}),
    ...(o.handoff ? { handoff: true } : {}),
  });

  // v0.27 DAG gate: a fresh queued task waits until all direct + ancestor dependencies are resolved.
  let effectiveBaseBranch = t.base_branch ? String(t.base_branch) : undefined;
  if (t.status === "queued" && Number(t.attempt) === 0 && !o.resume) {
    const graph = loadTaskGraph(db);
    const gate = graph.gate(id);
    if (gate.state !== "resolved") {
      const blocking = gate.state === "broken"
        ? [...gate.cancelled.map((x) => x.id), ...gate.failed.map((x) => x.id), ...gate.missing]
        : gate.waiting_on.map((x) => x.id);
      db.kvSet(`task.waiting_deps:${id}`, JSON.stringify(blocking));
      return false;
    }
    db.run("DELETE FROM kv WHERE k IN (?, ?)", `task.waiting_deps:${id}`, `task.broken_deps:${id}`);
    if (!effectiveBaseBranch) {
      const chained = graph.chainedBaseBranch(id);
      if (chained.kind === "branch") {
        effectiveBaseBranch = chained.branch;
        db.tx(() => {
          db.run("UPDATE tasks SET base_branch = ? WHERE id = ? AND base_branch IS NULL", chained.branch, id);
          db.emit("task", id);
        });
      }
    }
  }

  const node = String(t.node);
  if (!nodes.online(node) || !nodes.acceptsWork(node)) {
    const why = !nodes.online(node)
      ? `目标节点「${nodes.name(node)}」当前离线，任务等待节点上线后自动启动`
      : `目标节点「${nodes.name(node)}」版本过旧，请先升级节点程序`;
    db.tx(() => {
      db.run("UPDATE tasks SET status = 'waiting_node' WHERE id = ? AND status = 'queued'", id);
      if (!o.fromInbox && (o.resume || o.handoff || o.prompt || Number(t.attempt) > 0)) {
        db.kvSet(`task.reopen:${id}`, reopenPayload);
      }
    });
    recordTrace(db, {
      trace_id: `task:${id}`,
      category: "task",
      actor: node,
      stage: "waiting_node",
      status: "blocked",
      summary: `任务 ${id} 等待节点「${nodes.name(node)}」就绪`,
      blocker_reason: why,
      action_hint: "settings:devices",
      refs: [`task:${id}`],
    });
    return false;
  }
  const attempt = Number(t.attempt) + 1, now = Date.now();
  if (isOrphanProfile(ctx, id)) {
    db.tx(() => { db.run("UPDATE tasks SET status = 'failed', error = ?, ended = ? WHERE id = ?", "这种任务的运行器不在了", now, id); db.emit("task", id); });
    recordTrace(db, {
      trace_id: `task:${id}`,
      category: "task",
      actor: node,
      stage: "dispatch",
      status: "failed",
      summary: `任务 ${id} 启动失败：专属运行器未注册`,
      blocker_reason: "这种任务的运行器不在了",
      action_hint: "settings:devices",
      refs: [`task:${id}`],
    });
    notifyFailedDependents(ctx, id);
    return false;
  }
  const prof = profileOf(ctx, id);
  const hello = nodes.helloOf(node);
  const picked = resolveWorkerAgent(t.agent ? String(t.agent) : undefined, hello);
  const agent = picked.agent ?? "";
  if (!agent || picked.error) {
    const msg = redact(picked.error ?? "这台节点没报有哪个 agent").slice(0, 2000);
    db.tx(() => { db.run("UPDATE tasks SET status = 'failed', error = ?, ended = ? WHERE id = ?", msg, now, id); db.emit("task", id); });
    recordTrace(db, {
      trace_id: `task:${id}`,
      category: "task",
      actor: node,
      stage: "dispatch",
      status: "failed",
      summary: `任务 ${id} 启动失败：节点无可用执行器`,
      blocker_reason: msg.slice(0, 300),
      action_hint: "settings:models",
      refs: [`task:${id}`],
    });
    if (prof) prof.ended(mustTask(db, id), "error", msg);
    else notifyOriginLaneOnTaskEnd(ctx, id, attempt, 1, "failed", msg);
    notifyFailedDependents(ctx, id);
    return false;
  }
  // a second task in the same repo on the same node gets a worktree (§办3.4)
  const busy = t.repo && !o.resume ? db.one("SELECT 1 FROM tasks WHERE node = ? AND repo = ? AND id != ? AND status IN ('running','waiting','waiting_node','interrupted')", node, String(t.repo), id) : undefined;
  const handoff = o.handoff || o.resume ? buildTaskHandoff(db, t) : undefined;
  const handoffRef = handoff ? putBlob(h.blobs, handoff) : null;
  let prompt = o.prompt ?? (t.context ? `${String(t.goal)}\n\n${String(t.context)}` : String(t.goal));
  // Include room context and base branch on initial session open (including reconnect retries before any session_ref existed).
  if (!o.prompt && (Number(t.attempt) === 0 || (!t.session_ref && !o.resume && !o.handoff))) {
    if (t.room_id && ctx.d.rooms) {
      const roomCtx = ctx.d.rooms.roomContextForTask(String(t.room_id));
      if (roomCtx?.promptBlock && !prompt.includes(roomCtx.promptBlock)) {
        prompt = `${roomCtx.promptBlock}\n\n${prompt}`;
      }
    }
    if (effectiveBaseBranch) {
      prompt = `${prompt}\n\n[Base Branch: ${effectiveBaseBranch}]`;
    }
  }
  const cwd = String(t.workdir ?? t.repo ?? nodes.helloOf(node)?.cwd ?? "");
  db.tx(() => {
    db.run("UPDATE tasks SET status = 'running', attempt = ?, turn = 1, agent = ?, started = COALESCE(started, ?), ended = NULL, quota_until = NULL WHERE id = ?", attempt, agent, now, id);
    insertRunRow(db, id, attempt, 1, agent);
  });
  const isOffline = prof?.offline === true;
  const specialist = taskSpecialistOf(db, id);
  const externalMcps = buildNodeExternalMcps({
    agent,
    offline: isOffline,
    ownToolCount: prof ? prof.tools().length : 12,
    specialist,
  });
  if (
    externalMcps.bundle
    && (externalMcps.bundle.servers.length > 0
      || externalMcps.bundle.skippedForbiddenSecrets.length > 0
      || externalMcps.bundle.skippedHubSecrets.length > 0
      || externalMcps.bundle.softLimitExceeded)
  ) {
    recordMcpInjectTrace(db, {
      traceId: `task:${id}`,
      bundle: externalMcps.bundle,
      refs: [`task:${id}`],
    });
  }
  // #295: a task started without a policy gets the settings default (models.executors.worker_permission), read at each
  // open so a switch in settings applies to the next attempt; a readonly specialist is always strict
  const perm = specialist?.readonly ? "strict" : permissionOf(db, id) ?? executorsConf().worker_permission;
  const req: SessionOpen = {
    task_id: id, attempt, agent, cwd, prompt: redact(prompt), ...(t.mode ? { mode: String(t.mode) } : {}),
    ...(perm ? { permission: perm } : {}),
    ...(prof ? { tools: prof.tools(), ...(prof.offline ? { offline: true } : {}) } : {}),
    ...externalMcps.wire,
    ...(busy ? { worktree: { repo: String(t.repo), branch: `sbot/${id}` } } : {}),
    ...(o.resume ? { resume_ref: o.resume } : {}),
    // ※ also on a resume: the node uses it only when the old session can't be resumed (res.fresh)
    ...(handoff ? { handoff } : {}),
  };
  let r: SessionOpenRes;
  let cancelledInFlight = false;
  let offlineDuringOpen = false;
  let reopenOnReconnect = false;
  ctx.inFlightOps.add(id);
  try {
    try {
      r = await expectNodeResponse(nodes.request(node, "POST", "/node/v1/sessions", req, TIMES.openTimeoutMs), SessionOpenRes, "开 session");
    } catch (e) {
      const off = e instanceof NodeOffline;
      const err = redact(errText(e));
      db.tx(() => {
        db.run("UPDATE runs SET status = 'failed', error = ?, ended = ? WHERE id = ? AND status = 'running'", err, Date.now(), runId(id, attempt, 1));
        if (off) {
          const upd = db.run("UPDATE tasks SET status = 'waiting_node' WHERE id = ? AND status IN ('running', 'waiting_node')", id);
          if (Number(upd.changes) === 1) {
            offlineDuringOpen = true;
            // L-1: persist task.reopen even for initial open (o={}) so attempt>=1 with session_ref=NULL is automatically reopened on reconnect.
            if (!o.fromInbox) {
              db.kvSet(`task.reopen:${id}`, reopenPayload);
              reopenOnReconnect = true;
            }
          }
        } else {
          db.run("UPDATE tasks SET status = 'failed', error = ?, ended = ? WHERE id = ? AND status IN ('running', 'waiting_node')", err, Date.now(), id);
        }
      });
      recordTrace(db, {
        trace_id: `task:${id}`,
        category: "task",
        actor: `${agent}@${node}`,
        stage: off ? "waiting_node" : "open_session",
        status: off ? "blocked" : "failed",
        summary: off ? `任务 ${id} 打开会话时节点断连，转入等待节点` : `任务 ${id} 打开执行会话失败`,
        blocker_reason: off ? `打开会话时节点「${nodes.name(node)}」断连，等待重连` : `打开执行会话失败：${err}`,
        action_hint: "settings:devices",
        duration_ms: Date.now() - now,
        refs: [`task:${id}`],
      });
      log("tasks", "open failed", { task: id, err: errText(e) });
      if (prof && !off) prof.ended(mustTask(db, id), "error", errText(e));
      else if (!prof && !off) notifyOriginLaneOnTaskEnd(ctx, id, attempt, 1, "failed", err);
      if (!off) notifyFailedDependents(ctx, id);
      return false;
    }
    const doneAt = Date.now();
    db.tx(() => {
      const latest = getTask(db, id);
      if (!latest || latest.status === "cancelled") {
        // BUG-01: cancelled while POST /node/v1/sessions was in flight; keep cancelled, mark session released & worktree kept
        cancelledInFlight = true;
        db.run("UPDATE tasks SET session_ref = ?, workdir = ? WHERE id = ?", r.session_ref, r.workdir, id);
        db.run(
          `INSERT INTO task_sessions(task_id, node, agent, session_ref, workdir, proc, last_attempt, handoff_ref, opened_at, released_at) VALUES (?,?,?,?,?, 'released', ?,?,?,?)
           ON CONFLICT(task_id, node, session_ref) DO UPDATE SET proc = 'released', last_attempt = excluded.last_attempt, released_at = excluded.released_at,
             handoff_ref = COALESCE(excluded.handoff_ref, task_sessions.handoff_ref)`,
          id, node, agent, r.session_ref, r.workdir, attempt, o.handoff || r.fresh ? handoffRef : null, doneAt, doneAt,
        );
        if (r.worktree) {
          db.run(
            "INSERT OR IGNORE INTO worktrees(node, path, task_id, repo, branch, state, created_at) VALUES (?,?,?,?,?, 'kept', ?)",
            node, r.worktree.path, id, r.worktree.repo, r.worktree.branch, doneAt,
          );
        }
        db.run("UPDATE runs SET status = 'aborted', stop_reason = 'cancelled', ended = COALESCE(ended, ?) WHERE id = ? AND status = 'running'", doneAt, runId(id, attempt, 1));
        db.emit("task", id);
        return;
      }
      db.run("UPDATE tasks SET session_ref = ?, workdir = ? WHERE id = ?", r.session_ref, r.workdir, id);
      db.run(`INSERT INTO task_sessions(task_id, node, agent, session_ref, workdir, proc, last_attempt, handoff_ref, opened_at) VALUES (?,?,?,?,?, 'live', ?,?,?)
              ON CONFLICT(task_id, node, session_ref) DO UPDATE SET proc = 'live', last_attempt = excluded.last_attempt, released_at = NULL,
                handoff_ref = COALESCE(excluded.handoff_ref, task_sessions.handoff_ref)`,
        id, node, agent, r.session_ref, r.workdir, attempt, o.handoff || r.fresh ? handoffRef : null, doneAt);
      if (r.worktree) {
        db.run("INSERT OR IGNORE INTO worktrees(node, path, task_id, repo, branch, created_at) VALUES (?,?,?,?,?,?)", node, r.worktree.path, id, r.worktree.repo, r.worktree.branch, doneAt);
      }
      db.emit("task", id);
    });
  } finally {
    ctx.inFlightOps.delete(id);
    // If the node already reconnected while the old RPC was rejecting with NodeOffline, recover immediately
    // because handleNodeReconcile skipped this task while it was in inFlightOps.
    if (offlineDuringOpen && nodes.online(node) && nodes.acceptsWork(node)) {
      if (reopenOnReconnect) {
        db.tx(() => {
          db.run("UPDATE tasks SET status = 'queued' WHERE id = ? AND status = 'waiting_node'", id);
        });
        queueMicrotask(() => reopenPendingTasks(ctx, node));
      } else if (o.fromInbox) {
        const latestHello = nodes.helloOf(node);
        if (latestHello) {
          queueMicrotask(() => {
            handleNodeReconcile(ctx, node, latestHello);
            ctx.onKick?.();
          });
        }
      }
    }
  }
  if (cancelledInFlight) {
    const enc = encodeURIComponent(r.session_ref);
    await nodes.request(node, "POST", `/node/v1/sessions/${enc}/interrupt`, {}).catch(() => {});
    await nodes.request(node, "DELETE", `/node/v1/sessions/${enc}`, undefined).catch(() => {});
    log("tasks", "session open cancelled in flight", { task: id, attempt });
    return false;
  }
  recordTrace(db, {
    trace_id: `task:${id}`,
    category: "task",
    actor: `${agent}@${node}`,
    stage: "execute",
    status: "running",
    summary: `任务 ${id} 会话已启动（${agent} @ ${nodes.name(node)}，attempt #${attempt}）`,
    duration_ms: Date.now() - now,
    refs: [`task:${id}`],
    detail: { node, agent, attempt, fresh: !!r.fresh, worktree: r.worktree?.branch ?? null },
  });
  log("tasks", "session open", { task: id, attempt, fresh: !!r.fresh });
  return true;
}

/** One turn into the current session (user message, CI wake-up, quota resume). */
export async function sendTaskTurn(
  ctx: EngineContext,
  t: Row,
  text: string,
  opts?: { rollbackStatus?: string },
): Promise<boolean> {
  const { db, nodes } = ctx.d;
  const id = String(t.id), turn = Number(t.turn) + 1, attempt = Number(t.attempt);
  db.tx(() => {
    db.run("UPDATE tasks SET status = 'running', turn = ?, ended = NULL, error = NULL WHERE id = ?", turn, id);
    insertRunRow(db, id, attempt, turn, String(t.agent ?? ""));
    db.run("UPDATE timers SET status = 'cancelled' WHERE task_id = ? AND kind = 'task' AND status = 'pending' AND json_extract(payload_json, '$.op') = 'release'", id);
  });
  ctx.inFlightOps.add(id);
  try {
    const prof = profileOf(ctx, id);
    const specialist = taskSpecialistOf(db, id);
    const externalMcps = buildNodeExternalMcps({
      agent: String(t.agent ?? ""),
      offline: prof?.offline === true,
      ownToolCount: prof ? prof.tools().length : 12,
      specialist,
    });
    const r = await nodes.request(String(t.node), "POST", `/node/v1/sessions/${encodeURIComponent(String(t.session_ref))}/turns`, {
      text: redact(text),
      attempt,
      ...externalMcps.wire,
    });
    if (r.status === 200) return true;
    throw new Error(`节点回 ${r.status}`);
  } catch (e) {
    // back to where it was; guard status so cancelled/done tasks are never resurrected (BUG-02/04/05B)
    const off = e instanceof NodeOffline;
    const rollback = off && !nodes.online(String(t.node))
      ? "waiting_node"
      : (opts?.rollbackStatus ?? String(t.status));
    db.tx(() => {
      db.run(
        "UPDATE tasks SET status = ?, turn = ? WHERE id = ? AND status IN ('running', 'waiting_node')",
        rollback, Number(t.turn), id,
      );
      db.run("DELETE FROM runs WHERE id = ? AND status = 'running'", runId(id, attempt, turn));
    });
    log("tasks", "turn failed", { task: id, err: errText(e) });
    return false;
  } finally {
    ctx.inFlightOps.delete(id);
  }
}

/** Deliver queued user/turn inbox rows into the task's session, resuming if interrupted or unattached. */
export async function deliverTaskTurn(ctx: EngineContext, t: Row): Promise<boolean> {
  const { db, nodes } = ctx.d;
  const id = String(t.id), st = String(t.status), node = String(t.node);
  if (!nodes.online(node)) return false;
  if (ctx.inFlightOps.has(id)) return false;
  if (st === "running" || st === "waiting" || st === "waiting_node") return false;   // next turn
  if (st === "queued" && (t.quota_until != null || Number(t.attempt) === 0)) return false;
  // every message waiting now goes in one turn, in order
  const all = db.all<Row>("SELECT * FROM inbox WHERE lane = ? AND status = 'received' AND (kind = 'user' OR (kind = 'task' AND json_extract(payload_json, '$.op') = 'turn')) ORDER BY id", lane(id));
  if (all.length === 0) return false;
  const text = all.map((x) => String(parseJson(x.payload_json).text ?? "")).filter(Boolean).join("\n\n");
  if (st === "interrupted" || !t.session_ref) {
    // 「我再答时续上」(§办3.3): mark inbox done ONLY after openTaskSession actually accepts & opens the session (L-10).
    const opened = await openTaskSession(ctx, id, {
      resume: t.session_ref ? String(t.session_ref) : undefined,
      prompt: text,
      handoff: !t.session_ref,
      fromInbox: true,
    });
    if (!opened) return false;
    for (const x of all) db.run("UPDATE inbox SET status = 'done' WHERE id = ? AND status = 'received'", Number(x.id));
    return true;
  }
  if (!(await sendTaskTurn(ctx, t, text))) return false;
  for (const x of all) db.run("UPDATE inbox SET status = 'done' WHERE id = ? AND status = 'received'", Number(x.id));
  return true;
}

/** A reopen that waited for the node (move / resume / initial open offline): done when it says hello (online → kick). */
export function reopenPendingTasks(ctx: EngineContext, device: string) {
  const { db } = ctx.d;
  const graph = loadTaskGraph(db);
  for (const t of db.all<{ id: string }>("SELECT id FROM tasks WHERE node = ? AND status = 'queued' AND quota_until IS NULL", device)) {
    const k = `task.reopen:${t.id}`, v = db.kvGet(k);
    if (!v) continue;
    const cur = mustTask(db, t.id);
    const o = parseJson(v);
    const isInitialOpen = !cur.session_ref && o.handoff !== true && typeof o.resume !== "string";
    if ((Number(cur.attempt) === 0 || isInitialOpen) && !graph.isReady(t.id)) continue;
    db.run("DELETE FROM kv WHERE k = ?", k);
    if (o.quota && cur.session_ref) {
      void sendTaskTurn(ctx, cur, "（额度恢复了，接着做刚才没做完的）", { rollbackStatus: "interrupted" });
      continue;
    }
    void openTaskSession(ctx, t.id, {
      resume: typeof o.resume === "string" ? o.resume : undefined,
      prompt: typeof o.prompt === "string" ? o.prompt : undefined,
      handoff: o.handoff === true,
    });
  }
}

/**
 * Unblock queued unopened tasks (`status = 'queued'`, `attempt = 0`, `quota_until IS NULL`)
 * whose direct and ancestor-inherited dependencies are now all satisfied.
 */
export function unblockReadyTasks(ctx: EngineContext, triggerTaskId?: string): string[] {
  const { db } = ctx.d;
  const candidates = db.all<{ id: string }>(
    "SELECT id FROM tasks WHERE status = 'queued' AND attempt = 0 AND quota_until IS NULL ORDER BY ts ASC",
  );
  if (candidates.length === 0) return [];

  const graph = loadTaskGraph(db);
  const unblocked: string[] = [];

  for (const cand of candidates) {
    if (ctx.inFlightOps.has(cand.id)) continue;
    const waitingKey = `task.waiting_deps:${cand.id}`;
    const wasWaiting = db.kvGet(waitingKey) !== undefined;
    const hasDeps = graph.heldBy(cand.id).length > 0;
    if (!wasWaiting && !hasDeps) continue;
    if (!graph.isReady(cand.id)) continue;

    db.run("DELETE FROM kv WHERE k IN (?, ?)", waitingKey, `task.broken_deps:${cand.id}`);
    recordTrace(db, {
      trace_id: `task:${cand.id}`,
      category: "task",
      actor: triggerTaskId ? `task:${triggerTaskId}` : "dag",
      stage: "dispatch",
      status: "queued",
      summary: `任务 ${cand.id} 前置依赖已全部满足，自动解锁启动`,
      refs: [`task:${cand.id}`, ...(triggerTaskId ? [`task:${triggerTaskId}`] : [])],
    });
    unblocked.push(cand.id);
    void openTaskSession(ctx, cand.id).catch((e) => log("tasks", "unblock open failed", { task: cand.id, err: errText(e) }));
  }

  return unblocked;
}
