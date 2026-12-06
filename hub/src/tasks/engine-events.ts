// Task event ingestion, permission/ask card lifecycle, MCP tool call routing, and push notifications.
import type { Db, Row } from "../db/db.ts";
import type { Out } from "../api/index.ts";
import {
  AgentEvent, PermissionAnswerRes, PermissionPost, TaskEvents, ToolCall,
  type PermissionAnswer, type ToolCallRes,
} from "../../../protocol/node/v1.ts";
import { normalizePlanSteps } from "../../../protocol/plan.ts";
import { itemEnd, itemStart } from "../items.ts";
import { getBlob, putBlob } from "../blobs.ts";
import { ingest } from "../inbox.ts";
import { submitApproval, voidTaskCards } from "../approvals.ts";
import { redact, redactDeep, StreamRedactor } from "../tools/redact.ts";
import { log } from "../log.ts";
import { enqueue } from "../push/queue.ts";
import { callNodeTool } from "./tools.ts";
import { recordTrace } from "../audit/traces.ts";
import {
  addTaskNotice, errText, expectNodeResponse, getTask, lane, parseJson, profileOf, runId, scheduleTaskTimer,
  setTaskStatus, TIMES, type EngineContext,
} from "./engine-types.ts";

/** #94: the task's worker policy, when it was started with one (kv `task.permission:<id>`). */
export function permissionOf(db: Db, id: string): "strict" | "workspace-auto" | undefined {
  const v = db.kvGet(`task.permission:${id}`);
  return v === "strict" || v === "workspace-auto" ? v : undefined;
}

/**
 * The answer the node gets for a decided card (fail closed): rejected → the chosen option if it is a reject kind,
 * else the agent's first reject option, else `reject`; approved → the chosen option unless it is a reject kind, else
 * the first allow option. An ask carries user text / answers.
 */
export function answerFor(a: Row): { option_id?: string; text?: string; answers?: Record<string, string> } {
  const opts = (() => { try { return JSON.parse(String(a.options_json ?? "[]")) as { id: string; kind?: string }[]; } catch { return []; } })();
  const ans = parseJson(a.answer_json) as { option_id?: string; text?: string; answers?: Record<string, string> };
  const isReject = (o?: { id: string; kind?: string }) => !!o && (o.kind ? /^(reject|deny)/.test(o.kind) : /^(reject|deny)/.test(o.id));
  const picked = opts.find((o) => o.id === ans.option_id);
  const extra = { ...(ans.text ? { text: ans.text } : {}), ...(ans.answers ? { answers: ans.answers } : {}) };
  if (a.status === "rejected") {
    const o = isReject(picked) ? picked : opts.find((x) => isReject(x));
    return { option_id: o?.id ?? "reject" };
  }
  if (a.kind === "ask" && !picked) return extra;
  // what the user picked goes as it is, a reject option too; only a bare approve (no pick) means the first allow option
  const o = picked ?? opts.find((x) => !isReject(x));
  return { ...(o ? { option_id: o.id } : {}), ...extra };
}

/** A line for push (push/queue.ts decides presence, night, quota from the route table). Once per ref. */
export function pushNotice(db: Db, ref: string, ln: string, text: string, cat = "notice") {
  enqueue(db, { cat, ref, lane: ln, domain: "work", text: redact(text).slice(0, 300) });
}

export interface TaskEventHooks {
  onTurnEnd: (t: Row, attempt: number, stop: string, error?: string) => void;
  onEvents: () => void;
}

/** POST /node/v1/tasks/:id/events. Idempotent on task:attempt:seq; an old attempt is dropped whole. */
export function handleTaskEvents(
  ctx: EngineContext,
  device: string,
  id: string,
  body: unknown,
  hooks: TaskEventHooks,
): Out {
  const { db } = ctx.d;
  const b = TaskEvents.safeParse(body);
  if (!b.success) return { status: 400, body: { error: "bad events" } };
  const t = getTask(db, id);
  if (!t || t.node !== device) return { status: 403, body: { error: "这个任务不在这台节点上" } };
  const last = b.data.from_seq + b.data.events.length - 1;
  if (b.data.attempt < Number(t.attempt)) return { status: 200, body: { acked: Math.max(last, 0), dropped: true } };
  if (b.data.attempt > Number(t.attempt)) return { status: 409, body: { error: "attempt 比主上的新" } };
  const key = `task.ev:${id}:${b.data.attempt}`;
  let acked = Number(db.kvGet(key) ?? "-1");
  if (b.data.from_seq > acked + 1) {
    return {
      status: 409,
      body: { error: "事件序号不连续（存在空洞）", expected_from_seq: acked + 1 },
    };
  }
  const now = Date.now();
  let appliedCount = 0;
  let seqMismatchAtStart = false;
  db.tx(() => {
    for (const [i, ne] of b.data.events.entries()) {
      const seq = b.data.from_seq + i;
      if (ne.seq !== seq) {
        if (i === 0 && acked < 0) seqMismatchAtStart = true;
        break;          // stop at first non-contiguous seq so later events cannot skip a gap
      }
      if (seq <= acked) continue;
      if (seq !== acked + 1) break;
      const e = AgentEvent.safeParse(ne.e);
      if (e.success) applyAgentEvent(ctx, device, t, b.data.attempt, e.data, hooks.onTurnEnd);   // unknown kinds skip that event only (05)
      acked = seq;
      appliedCount++;
    }
    if (seqMismatchAtStart) return;
    db.kvSet(key, String(acked));
    // last_output_at makes no event of its own (04 §10.1); the steps do
    db.run("UPDATE tasks SET last_output_at = ? WHERE id = ?", now, id);
    db.run("UPDATE task_sessions SET last_output_at = ? WHERE task_id = ? AND node = ? AND session_ref = ?", now, id, device, String(getTask(db, id)?.session_ref ?? ""));
  });
  if (seqMismatchAtStart) {
    return {
      status: 409,
      body: { error: "事件序号不连续（存在空洞）", expected_from_seq: acked + 1 },
    };
  }
  if (appliedCount > 0) hooks.onEvents();
  return { status: 200, body: { acked: Math.max(acked, 0) } };
}

/** One unified event, inside handleTaskEvents()'s transaction. `t` is the row as the batch began. */
function applyAgentEvent(
  ctx: EngineContext,
  device: string,
  t: Row,
  attempt: number,
  e: AgentEvent,
  onTurnEnd: (t: Row, attempt: number, stop: string, error?: string) => void,
) {
  const { db, h } = ctx.d;
  const id = String(t.id), ln = lane(id);
  const cur = getTask(db, id)!;
  const run = runId(id, attempt, Number(cur.turn));
  const tk = (item: string) => `${id}:${attempt}:${item}`;
  // a profile task (lens): its text and tool payloads stay out of the lane (TaskProfile); the steps' names stay
  if (db.kvGet(`task.profile:${id}`)) {
    if (e.k === "text" || e.k === "message") return;
    if (e.k === "tool_start") { itemStart(db, h.blobs, { lane: ln, run_id: run, kind: "tool", name: e.name.slice(0, 100), call_id: e.item.slice(0, 200), body: {} }); return; }
    if (e.k === "tool_end") {
      const it = db.one<{ id: number }>("SELECT id FROM run_items WHERE run_id = ? AND call_id = ? ORDER BY id DESC LIMIT 1", run, e.item.slice(0, 200));
      if (it) itemEnd(db, h.blobs, it.id, e.ok ? "done" : "error", {});
      return;
    }
    if (e.k === "diff" || e.k === "progress" || e.k === "pr" || e.k === "plan") return;
  }
  switch (e.k) {
    case "text": {
      let s = ctx.text.get(tk(e.item));
      if (!s) {
        const red = new StreamRedactor((text) => ctx.d.onItem?.(run, ln, { k: "delta", text }));
        ctx.text.set(tk(e.item), (s = { text: "", red }));
      }
      s.text += e.delta;
      s.red.push(e.delta);
      return;
    }
    case "message": {
      const s = ctx.text.get(tk(e.item));
      s?.red.flush();
      ctx.text.delete(tk(e.item));
      itemStart(db, h.blobs, { lane: ln, run_id: run, kind: "assistant", body: { text: e.text }, status: "done" });
      ctx.d.onItem?.(run, ln, { k: "message", text: redact(e.text) });
      return;
    }
    case "tool_start":
      itemStart(db, h.blobs, { lane: ln, run_id: run, kind: "tool", name: e.name.slice(0, 100), call_id: e.item.slice(0, 200), body: { args: e.args } });
      return;
    case "tool_end": {
      const it = db.one<{ id: number; name: string | null; body_json: string | null }>("SELECT id, name, body_json FROM run_items WHERE run_id = ? AND call_id = ? ORDER BY id DESC LIMIT 1", run, e.item.slice(0, 200));
      const v = { args: it ? parseJson(it.body_json).args : undefined, ...(e.result !== undefined ? { result: e.result } : {}), ...(e.diff ? { diff: e.diff } : {}) };
      if (it) itemEnd(db, h.blobs, it.id, e.ok ? "done" : "error", v);
      else itemStart(db, h.blobs, { lane: ln, run_id: run, kind: "tool", call_id: e.item.slice(0, 200), body: v, status: e.ok ? "done" : "error" });
      if (!e.ok) {
        recordTrace(db, {
          trace_id: `task:${id}`,
          category: "task",
          actor: `${String(cur.agent ?? "worker")}@${device}`,
          stage: "tool",
          status: "running",
          summary: `任务 ${id} 工具调用报错：${String(it?.name ?? "tool")}`,
          reason: "节点工具返回错误，任务继续处理",
          refs: [`task:${id}`],
        });
      }
      return;
    }
    case "permission": case "ask":
      return;   // the card comes from POST /node/v1/permissions (it waits for the answer); the event is only a mirror
    case "turn_end": return onTurnEnd(t, attempt, e.stop, e.error);
    case "usage":
      // usage.source = node: the node's own subscription, never through the proxy (§办3.2)
      db.run("INSERT INTO usage(ts, source, device_id, run_id, task_id, model, input_tokens, output_tokens, ms) VALUES (?, 'node', ?,?,?,?,?,?,?)",
        Date.now(), device, run, id, e.model?.slice(0, 100) ?? null, e.input_tokens ?? null, e.output_tokens ?? null, e.ms ?? null);
      return;
    case "quota": {
      const until = e.resets_at && e.resets_at > Date.now() ? e.resets_at : Date.now() + TIMES.quotaRetryMs;
      db.run("UPDATE tasks SET status = 'queued', quota_until = ? WHERE id = ?", until, id);
      db.run("UPDATE timers SET status = 'cancelled' WHERE task_id = ? AND kind = 'task' AND status = 'pending' AND json_extract(payload_json, '$.op') = 'resume'", id);
      scheduleTaskTimer(db, id, until, { op: "resume" });
      const when = new Date(until).toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit", hour12: false });
      addTaskNotice(ctx.d, id, run, "task", `额度用完了，${e.resets_at ? `${when} 恢复，到点接着跑` : `恢复时间没报，${when} 再试`}`);
      pushNotice(db, `task:${id}:quota:${until}`, ln, `任务 ${id} 额度用完，${when} 接着跑`);
      recordTrace(db, {
        trace_id: `task:${id}`,
        category: "task",
        actor: `${String(cur.agent ?? "worker")}@${device}`,
        stage: "quota",
        status: "blocked",
        summary: `任务 ${id} 触发执行器额度上限，预计 ${when} 自动续跑`,
        blocker_reason: `执行器订阅额度已耗尽，已排期 ${when} 恢复后自动续跑`,
        action_hint: "settings:models",
        refs: [`task:${id}`],
      });
      return;
    }
    case "progress":
      itemStart(db, h.blobs, { lane: ln, run_id: run, kind: "notice", name: "progress", body: { text: e.text }, status: "done" });
      return;
    case "session":
      if (e.ref === cur.session_ref) return;
      db.run("UPDATE tasks SET session_ref = ? WHERE id = ?", e.ref, id);
      db.run(`INSERT INTO task_sessions(task_id, node, agent, session_ref, workdir, proc, last_attempt, opened_at) VALUES (?,?,?,?,?, 'live', ?, ?)
              ON CONFLICT(task_id, node, session_ref) DO UPDATE SET proc = 'live', last_attempt = excluded.last_attempt`,
        id, device, String(cur.agent ?? ""), e.ref, cur.workdir as string | null, attempt, Date.now());
      return;
    case "diff": {
      let ref: string | null = null;
      // only a blob the node really uploaded; its text is the node's, so it is redacted into a blob of our own
      if (e.blob) { const raw = getBlob(h.blobs, e.blob); ref = raw ? putBlob(h.blobs, redact(raw.toString("utf8"))) : null; }
      else if (e.text) ref = putBlob(h.blobs, redact(e.text));
      if (!ref) return;
      if (!e.item) db.run("UPDATE tasks SET diff_ref = ? WHERE id = ?", ref, id);
      else itemStart(db, h.blobs, { lane: ln, run_id: run, kind: "notice", name: "diff", body: { item: e.item, diff_ref: ref, stat: e.stat ?? null }, status: "done" });
      return;
    }
    case "pr": {
      const r = db.run("INSERT OR IGNORE INTO task_prs(task_id, node, url, repo, number, branch, opened_at) VALUES (?,?,?,?,?,?,?)",
        id, device, e.url, e.repo ?? null, e.number ?? null, e.branch ?? null, Date.now());
      if (Number(r.changes) === 0) return;
      const pr = Number(r.lastInsertRowid);
      db.emit("task", id);
      addTaskNotice(ctx.d, id, run, "task", `开了 PR：${e.url}，CI 我盯着`);
      scheduleTaskTimer(db, id, Date.now() + TIMES.ciFirstMs, { op: "ci", pr_id: pr });
      recordTrace(db, {
        trace_id: `task:${id}`,
        category: "task",
        actor: `${String(cur.agent ?? "worker")}@${device}`,
        stage: "pr",
        status: "running",
        summary: `任务 ${id} 已提交 PR${e.number ? ` #${e.number}` : ""}`,
        refs: [`task:${id}`, `pr:${e.url}`],
        detail: { repo: e.repo ?? null, number: e.number ?? null, branch: e.branch ?? null },
      });
      return;
    }
    case "plan": {
      const steps = normalizePlanSteps(e.steps).map((s) => ({ title: redact(s.title), status: s.status }));
      const nextJson = steps.length > 0 ? JSON.stringify(steps) : null;
      const prevJson = typeof cur.steps_json === "string" ? cur.steps_json : null;
      if (nextJson !== prevJson) {
        db.run("UPDATE tasks SET steps_json = ? WHERE id = ?", nextJson, id);
        db.emit("task", id);
      }
      return;
    }
  }
}

/** POST /node/v1/permissions → a glance / ask card (§办3.3). Idempotent on the request id; waits without a timeout. */
export function handlePermissionPost(ctx: EngineContext, device: string, body: unknown): Out {
  const { db } = ctx.d;
  const b = PermissionPost.safeParse(body);
  if (!b.success) return { status: 400, body: { error: "bad permission request" } };
  const p = b.data, t = getTask(db, p.task_id);
  if (!t || t.node !== device) return { status: 403, body: { error: "这个任务不在这台节点上" } };
  if (p.attempt !== Number(t.attempt) || t.status === "cancelled") return { status: 200, body: { stale: true } };
  const kind = p.kind === "ask" ? "ask" : "glance";
  const id = db.tx(() => {
    const had = db.one<{ id: number }>("SELECT id FROM approvals WHERE task_id = ? AND attempt = ? AND tool_use_id = ? AND kind IN ('glance','ask')", p.task_id, p.attempt, p.request_id);
    if (had) return had.id;
    const detail = p.detail && typeof p.detail === "object" && !Array.isArray(p.detail) ? (p.detail as Record<string, unknown>) : { detail: p.detail };
    const a = submitApproval(db, {
      kind, title: p.title || (kind === "ask" ? "它在问你" : "它要权限"), origin_lane: lane(p.task_id), requester: `node:${device}`,
      request: redactDeep(detail), options: p.options.map((o) => ({ id: o.id, label: redact(o.label), ...(o.kind ? { kind: o.kind } : {}) })),
      task_id: p.task_id, attempt: p.attempt, session_ref: p.session_ref ?? (t.session_ref as string | null) ?? undefined, tool_use_id: p.request_id,
    });
    db.run("UPDATE tasks SET status = 'waiting' WHERE id = ? AND status IN ('running','waiting')", p.task_id);
    recordTrace(db, {
      trace_id: `task:${p.task_id}`,
      category: "task",
      actor: `node:${device}`,
      stage: "gate",
      status: "blocked",
      summary: `任务 ${p.task_id} 等待用户处理${kind === "ask" ? "提问" : "权限审批"}（#${a}）`,
      blocker_reason: `节点请求「${redact(p.title || (kind === "ask" ? "等待回答" : "等待权限确认")).slice(0, 120)}」（审批 #${a}）`,
      refs: [`task:${p.task_id}`, `approval:${a}`],
    });
    return a;
  });
  log("tasks", "card", { task: p.task_id, approval: id, kind });
  return { status: 200, body: { approval_id: id } };
}

/** POST /node/v1/tool-calls: the sbot MCP (02 Y2). tools.ts holds the gate; here only who may call for which task. */
export async function handleToolCall(ctx: EngineContext, device: string, body: unknown, mcpOpen: boolean): Promise<Out> {
  const { db, h } = ctx.d;
  const b = ToolCall.safeParse(body);
  if (!b.success) return { status: 400, body: { error: "bad tool call" } };
  const c = b.data;
  if (!c.task_id) {
    // an agent started outside the hub (05 反向开放): off unless console.yaml mcp_open (turning it on is a widening)
    if (!mcpOpen) {
      return {
        status: 403,
        body: {
          error: device === "local"
            ? "本机 MCP 入口没开：到 设置 › 外部入口 打开「本机 MCP 入口」（console.yaml mcp_local: true），本机的 agent 就能调"
            : "MCP 入口没开（console.yaml mcp_open）",
        },
      };
    }
    return { status: 200, body: await callNodeTool(db, h, { device, call: c }) };
  }
  const t = getTask(db, c.task_id);
  if (!t || t.node !== device) return { status: 403, body: { error: "这个任务不在这台节点上" } };
  if (c.attempt !== undefined && c.attempt !== Number(t.attempt)) return { status: 200, body: { text: "error: 这次调用属于旧的一次 session，没执行", is_error: true } };
  if (db.kvGet(`task.profile:${c.task_id}`)) {
    // a profile task's tools are its own; never the sbot MCP's (an unregistered profile gets nothing)
    const p = profileOf(ctx, c.task_id);
    if (!p) return { status: 200, body: { text: "error: 这种任务的工具现在不在", is_error: true } };
    const key = `task.tc:${c.task_id}:${Number(t.attempt)}:${c.tool_call_id}`;
    const had = db.kvGet(key);
    if (had) { try { return { status: 200, body: JSON.parse(had) as ToolCallRes }; } catch { /* run it again */ } }
    let res: ToolCallRes;
    try { res = await p.call(t, c); } catch (e) { res = { text: `error: ${errText(e)}`, is_error: true }; }
    if (p.cache?.(c.name) ?? true) db.kvSet(key, JSON.stringify(res));
    return { status: 200, body: res };
  }
  return { status: 200, body: await callNodeTool(db, h, { device, call: c, task: t, run_id: runId(String(t.id), Number(t.attempt), Number(t.turn)) }) };
}

/**
 * User answer on a card → PermissionAnswer to the node. The decision is the authority: a rejected card always goes
 * out as a reject option, an approved one never as a reject (fail closed). An MCP `ask` (no request on the node)
 * is answered as a message into the session.
 */
export async function deliverApprovalAnswer(
  ctx: EngineContext,
  t: Row,
  approvalId: number,
  done: (s?: string) => void,
) {
  const { db, nodes } = ctx.d;
  const a = db.one<Row>("SELECT * FROM approvals WHERE id = ?", approvalId);
  if (!a || a.task_id !== t.id || !["approved", "rejected"].includes(String(a.status))) return done("dropped");
  if (Number(a.attempt) !== Number(t.attempt)) return done("dropped");     // 04: an answer for an old attempt isn't sent
  const ans = answerFor(a);
  const reqId = String(a.tool_use_id ?? "");
  if (reqId.startsWith("mcp:")) {
    // the agent asked through the sbot MCP `ask`; the answer is the next message in that session
    ingest(db, {
      lane: lane(String(t.id)), kind: "task", source: "approval", source_msg_id: `${approvalId}:turn`,
      payload: { op: "turn", text: `（你问的「${String(a.title ?? "")}」，我的回答：${ans.text ?? ans.option_id ?? (a.status === "approved" ? "可以" : "不行")}）` },
    });
    if (t.status === "waiting") {
      const live = db.one("SELECT 1 FROM runs WHERE task_id = ? AND status = 'running'", String(t.id));
      setTaskStatus(db, String(t.id), live ? "running" : "done");
    }
    return done();
  }
  if (!nodes.online(String(t.node))) return;      // stays received; sent when the node is back
  const res = await expectNodeResponse(
    nodes.request(
      String(t.node),
      "POST",
      `/node/v1/permissions/${encodeURIComponent(reqId)}`,
      { task_id: String(t.id), attempt: Number(t.attempt), ...ans } satisfies PermissionAnswer,
    ),
    PermissionAnswerRes,
    "回答权限",
  );
  done();
  const open = db.one("SELECT 1 FROM approvals WHERE task_id = ? AND attempt = ? AND status = 'pending' AND kind IN ('glance','ask')", String(t.id), Number(t.attempt));
  if (res.gone) {
    // the node lost the request (restarted): resume the same session and let it ask again (§办3.3)
    const changed = db.tx(() => {
      const r = db.run(
        "UPDATE tasks SET status = 'interrupted' WHERE id = ? AND status NOT IN ('cancelled','done','failed')",
        String(t.id),
      );
      if (Number(r.changes) === 1) db.emit("task", String(t.id));
      return Number(r.changes);
    });
    if (changed === 1) {
      ingest(db, {
        lane: lane(String(t.id)), kind: "task", source: "approval", source_msg_id: `${approvalId}:reask`,
        payload: { op: "turn", text: `（刚才的请求「${String(a.title ?? "")}」在你那边没了；我的回答是「${a.status === "approved" ? "可以" : "不行"}」，需要的话再问一次）` },
      });
    }
    return;
  }
  if (!open) {
    db.tx(() => {
      const r = db.run("UPDATE tasks SET status = 'running' WHERE id = ? AND status = 'waiting'", String(t.id));
      if (Number(r.changes) === 1) db.emit("task", String(t.id));
    });
  }
}

/** Refuse this task's open cards (§办3.4: user message while it waits), telling the node each was refused. */
export async function refuseOpenCards(ctx: EngineContext, t: Row, why: "owner_message" | "stopped") {
  const { db, nodes } = ctx.d;
  const rows = voidTaskCards(db, String(t.id), { attempt: Number(t.attempt), status: "rejected", by: `code:${why}` });
  for (const a of rows) {
    if (String(a.tool_use_id ?? "").startsWith("mcp:") || !nodes.online(String(t.node))) continue;
    const ans = answerFor({ ...a, status: "rejected" });
    try {
      await nodes.request(String(t.node), "POST", `/node/v1/permissions/${encodeURIComponent(String(a.tool_use_id))}`, { task_id: String(t.id), attempt: Number(t.attempt), ...ans });
    } catch (e) {
      log("tasks", "refuse card failed", { task: String(t.id), err: errText(e) });
    }
  }
  db.tx(() => db.run("UPDATE tasks SET status = 'running' WHERE id = ? AND status = 'waiting'", String(t.id)));
}
