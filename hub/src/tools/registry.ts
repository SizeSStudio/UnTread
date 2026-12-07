// The tool registry (03 tools): declared once, three columns (§底3.1 is the only source), readOnly for §底4.3's
// "only read-only tools used → safe to run again". callTool's order is fixed:
//   column → zod → guards → gate (L2 writes an approval and returns at once) → side effect count → exec → redact → run_items.
// Every failure becomes an `error: …` string for the model; nothing is thrown at the runner.
import type { z } from "zod";
import type { Db, Row } from "../db/db.ts";
import type { Home } from "../home.ts";
import { privacyCol, type Col, type TurnContext } from "../turn.ts";
import type { ExecRes, Hello } from "../../../protocol/node/hello.ts";
import type { KbCapability } from "../../../protocol/node/kb.ts";
import type { CommitChecker } from "../commit-check.ts";
import { submitApproval, type ApprovalSpec } from "../approvals.ts";
import { itemEnd, itemStart } from "../items.ts";
import { guardCheck, recordGuardTrace, selfGuard } from "./guard.ts";
import { redact } from "./redact.ts";
import { log } from "../log.ts";

/** The local node as tools see it (node-link.ts implements it). */
export interface NodeClient {
  connected(): boolean;
  /** the node's default directory (its hello); relative paths are resolved against it on the hub, before the guards */
  defaultCwd(): string | undefined;
  exec(o: { cmd: string; cwd: string; env?: Record<string, string>; stdin?: string }, signal?: AbortSignal): Promise<ExecRes>;
  readFile(path: string, o?: { offset?: number; len?: number }): Promise<{ data: Buffer; total: number }>;
  writeFile(path: string, data: Buffer, append?: boolean): Promise<void>;
}

/** The node registry subset KB tools need (tasks/nodes.ts implements it). */
export interface KbNodeTransport {
  kbNode(): { deviceId: string; kb: KbCapability } | undefined;
  request(device: string, method: "POST", path: string, body: unknown, timeoutMs?: number): Promise<{ status: number; body?: unknown }>;
}

/** #189 (PD-05): runtime metadata for a Specialist Profile attached to a task or direct-chat run. */
export interface SpecialistRunMeta {
  id: string;
  name: string;
  domain: "work" | "personal";
  readonly: boolean;
  mcp_servers: string[];
}

/** The task engine subset main-agent task_* tools need (tasks/engine.ts implements it). */
export interface TaskToolEngine {
  start(o: {
    goal: string;
    context?: string;
    node?: string;
    agent?: string;
    repo?: string;
    cwd?: string;
    mode?: string;
    origin_lane?: string;
    origin_turn?: TurnContext;
    permission?: "strict" | "workspace-auto";
    matter_id?: number;
    project_id?: string | null;
    specialist?: SpecialistRunMeta;
    parent_id?: string;
    depends_on?: Array<{ task_id: string; require_done: boolean }>;
    base_branch?: string;
    room_id?: string;
  }): Row;
  steer(
    id: string,
    text: string,
    o?: { device_id?: string; source?: string; msg_id?: string; refuseWaiting?: boolean },
  ): Promise<{ applied: boolean; queued: boolean }>;
  stopTurn(id: string): Promise<Row>;
  cancel(id: string): Promise<Row>;
}

/** Read-only node presence subset task_* tools and liveTasksSection need (tasks/nodes.ts implements it). */
export interface TaskNodeView {
  online(device: string): boolean;
  acceptsWork(device: string): boolean;
  helloOf(device: string): Hello | undefined;
  name(device: string): string;
  defaultNode(): string;
}

export interface ToolCtx {
  db: Db; h: Home; run_id: string; lane: string; src: string; col: Col; turn: TurnContext;
  node?: NodeClient; kbNodes?: KbNodeTransport; tasks?: TaskToolEngine; taskNodes?: TaskNodeView; signal?: AbortSignal; call_id?: string;
  /** replies queued by this run (the dispatcher sends the final text only when there were none) */
  replies: number;
  /** §底3.4: the others column's commitment check; missing = every reply there goes to approval (fail closed) */
  commitCheck?: CommitChecker;
  /** #189 (PD-05): active specialist profile constraints for direct-chat specialist threads */
  specialist?: SpecialistRunMeta;
}

export interface ToolDef<S extends z.ZodObject = z.ZodObject> {
  name: string;
  description: string;
  schema: S;
  level: "L0" | "L1" | "L2";
  /** §底3.1 three columns: typed (I typed it), system (timers, approvals, tasks, system events), others (others' conversations) */
  cols: { typed: boolean; system: boolean | "self-items"; others: boolean | "scoped" };
  /** true = changes nothing; the side-effect count and §底4.3 reruns rely on it */
  readOnly: boolean;
  /** #162 (AR-07): allow this read-only tool in Hub-internal triage-draft runs (`draft:*`), while keeping `cols.others === false`. */
  allowInDraft?: boolean;
  /** Paths and commands this call would touch, for the guards. Read paths also go through selfGuard. */
  touches?: (args: z.infer<S>, ctx: ToolCtx) => { read?: string[]; write?: string[]; cmd?: string; cwd?: string };
  /** L2: the approval to file instead of running */
  approval?: (args: z.infer<S>, ctx: ToolCtx) => ApprovalSpec;
  exec?: (args: z.infer<S>, ctx: ToolCtx) => Promise<string>;
}

const registry = new Map<string, ToolDef>();

export function registerTool<S extends z.ZodObject>(def: ToolDef<S>) {
  if (registry.has(def.name)) throw new Error(`tool ${def.name} registered twice`);
  if (def.level === "L2" ? !def.approval : !def.exec) throw new Error(`tool ${def.name}: ${def.level} needs ${def.level === "L2" ? "approval()" : "exec()"}`);
  registry.set(def.name, def as unknown as ToolDef);
}
export const allTools = (): ToolDef[] => [...registry.values()];
export const toolNamed = (name: string) => registry.get(name);

/** This round's tools = column ∩ domain rules (domain rules join with the ledgers in W1e). */
export function toolsFor(col: Col): ToolDef[] {
  return allTools().filter((t) => !!t.cols[col]);
}

/**
 * Tools for Hub-internal triage-draft runs (`draft:*` lane, output never sent directly — always L2 approval card):
 * read-only `others` tools plus explicitly marked read-only `allowInDraft` tools (Hub `kb_*`, locked to `work_only`).
 * Real external `others` chats continue to use `toolsFor("others")` and NEVER receive `allowInDraft` tools.
 */
export function toolsForDraft(col: Col): ToolDef[] {
  return allTools().filter((t) => t.readOnly && (!!t.cols[col] || t.allowInDraft === true));
}

/** Tools strictly bound to personal self/, body, lenses, reviews, or life notes (§读5.1); hidden from work-domain specialists. */
export const WORK_SPECIALIST_FORBIDDEN_TOOLS = new Set([
  "self_list", "self_mark", "self_candidate", "self_profile", "self_page",
  "body_note", "note_add", "ease_set",
  "lens_reading", "readings_query", "reading_revisit",
  "crosscheck_submit", "crosscheck_revisit",
  "outlook_submit", "outlook_revisit", "review_submit",
]);

/**
 * Tools for a direct-chat Specialist thread (#189, PD-05):
 * - `readonly: true`: strictly read-only tools only (never write/send/delete/bash/task_start);
 * - `domain: "work"`: excludes all personal self/body/lens/review tools to guarantee §读5.1 isolation.
 */
export function toolsForSpecialist(
  col: Col,
  spec: Pick<SpecialistRunMeta, "readonly" | "domain">,
): ToolDef[] {
  return toolsFor(col).filter((t) => {
    if (spec.readonly && !t.readOnly) return false;
    if (spec.domain === "work" && WORK_SPECIALIST_FORBIDDEN_TOOLS.has(t.name)) return false;
    return true;
  });
}

const bump = (db: Db, run_id: string) => db.run("UPDATE runs SET side_effects = side_effects + 1 WHERE id = ?", run_id);

export async function callTool(def: ToolDef, rawArgs: unknown, ctx: ToolCtx): Promise<string> {
  const { db, h } = ctx;
  const item = (status: "running" | "done" | "error", result?: string) =>
    itemStart(db, h.blobs, { lane: ctx.lane, run_id: ctx.run_id, kind: "tool", name: def.name, call_id: ctx.call_id, body: { args: rawArgs, ...(result !== undefined ? { result } : {}) }, status });
  const refuse = (why: string) => { const out = `error: ${why}`; item("error", out); return out; };

  const traceId = `guard:${ctx.run_id}:${ctx.call_id ?? `${def.name}_${Date.now().toString(36)}`}`;

  // 1 column (#162: Hub-internal `draft:*` runs may invoke read-only `allowInDraft` tools; real external chats remain blocked)
  const draftAllowed = ctx.col === "others" && ctx.lane.startsWith("draft:") && def.readOnly && def.allowInDraft === true;
  if (!def.cols[ctx.col] && !draftAllowed) {
    const why = `${def.name} 在这一轮不可用（来源 ${ctx.src}）`;
    recordGuardTrace(db, {
      traceId, actor: "tool-column", tool: def.name, runId: ctx.run_id, col: ctx.col,
      blocked: true, layer: "column", rule: ctx.col, reason: why,
    });
    return refuse(why);
  }
  // 1b #189 (PD-05): defense-in-depth enforcement for specialist runs
  if (ctx.specialist) {
    if (ctx.specialist.readonly && !def.readOnly) {
      const why = `专项幕僚「${ctx.specialist.name}」处于只读模式，不可调用写入或外发工具 ${def.name}`;
      recordGuardTrace(db, {
        traceId, actor: "tool-column", tool: def.name, runId: ctx.run_id, col: ctx.col,
        blocked: true, layer: "specialist", rule: "readonly", writeAttempt: true, reason: why,
      });
      return refuse(why);
    }
    if (ctx.specialist.domain === "work" && WORK_SPECIALIST_FORBIDDEN_TOOLS.has(def.name)) {
      const why = `专项幕僚「${ctx.specialist.name}」处于工作域（§读5.1），不可调用私人/self 工具 ${def.name}`;
      recordGuardTrace(db, {
        traceId, actor: "tool-column", tool: def.name, runId: ctx.run_id, col: ctx.col,
        blocked: true, layer: "self", rule: "specialist_work_domain", reason: why,
      });
      return refuse(why);
    }
  }
  // 2 schema
  const parsed = def.schema.safeParse(rawArgs);
  if (!parsed.success) return refuse(`参数不对：${parsed.error.issues.slice(0, 4).map((i) => `${i.path.join(".") || "(根)"} ${i.message}`).join("；")}`);
  const args = parsed.data;
  // 3 guards: where it goes, never what it writes
  let t: ReturnType<NonNullable<ToolDef["touches"]>>;
  try { t = def.touches?.(args, ctx) ?? {}; } catch (e) { return refuse(String((e as Error)?.message ?? e).slice(0, 300)); }
  // a turn I typed in a shared place (workbench, admin chat) or a work-domain specialist thread reads self/ like a system turn (§读5.1)
  const basePc = privacyCol(ctx.col, ctx.lane);
  const pc = ctx.specialist?.domain === "work" && basePc === "typed" ? "system" : basePc;
  const shared = pc !== ctx.col;
  // #94: only a turn I typed in a private place may read the hub's own state (config/, db/, logs) to troubleshoot;
  // the hard red line (secrets, keys, credentials) holds for it too
  const ownerRead = pc === "typed";
  let checkedTouch = false;
  for (const p of t.read ?? []) {
    checkedTouch = true;
    const priv = selfGuard(p, pc, h.agentHome, shared);
    if (priv) {
      recordGuardTrace(db, {
        traceId, actor: "selfGuard", tool: def.name, runId: ctx.run_id, col: pc,
        blocked: true, layer: "self", rule: "self_isolation", access: "read", reason: priv,
      });
      return refuse(priv);
    }
    const hit = guardCheck(p, { sbotHome: h.root, ownerRead, access: "read" });
    if (hit) {
      recordGuardTrace(db, {
        traceId, actor: "commandGuard", tool: def.name, runId: ctx.run_id, col: pc,
        blocked: true, layer: hit.layer, rule: hit.name, access: hit.access, writeAttempt: hit.writeAttempt, sweep: hit.sweep, reason: hit.reason,
      });
      return refuse(hit.reason);
    }
  }
  for (const p of t.write ?? []) {
    checkedTouch = true;
    const priv = selfGuard(p, pc, h.agentHome, shared);
    if (priv) {
      recordGuardTrace(db, {
        traceId, actor: "selfGuard", tool: def.name, runId: ctx.run_id, col: pc,
        blocked: true, layer: "self", rule: "self_isolation", access: "write", writeAttempt: true, reason: priv,
      });
      return refuse(priv);
    }
    const hit = guardCheck(p, { sbotHome: h.root, ownerRead, access: "write" });
    if (hit) {
      recordGuardTrace(db, {
        traceId, actor: "commandGuard", tool: def.name, runId: ctx.run_id, col: pc,
        blocked: true, layer: hit.layer, rule: hit.name, access: hit.access, writeAttempt: hit.writeAttempt, sweep: hit.sweep, reason: hit.reason,
      });
      return refuse(hit.reason);
    }
  }
  if (t.cmd) {
    checkedTouch = true;
    const hit = guardCheck(t.cmd, { sbotHome: h.root, ownerRead, access: "cmd", ...(t.cwd ? { cwd: t.cwd } : {}) });
    if (hit) {
      recordGuardTrace(db, {
        traceId, actor: "commandGuard", tool: def.name, runId: ctx.run_id, col: pc,
        blocked: true, layer: hit.layer, rule: hit.name, access: hit.access, writeAttempt: hit.writeAttempt, sweep: hit.sweep, reason: hit.reason,
      });
      return refuse(hit.reason);
    }
  }
  if (checkedTouch) {
    recordGuardTrace(db, {
      traceId, actor: "commandGuard", tool: def.name, runId: ctx.run_id, col: pc,
      blocked: false, access: t.cmd ? "cmd" : (t.write?.length ? "write" : "read"),
    });
  }
  // 4 gate
  if (def.level === "L2") {
    try {
      const id = db.tx(() => { bump(db, ctx.run_id); return submitApproval(db, { origin_lane: ctx.lane, run_id: ctx.run_id, requester: ctx.src, ...def.approval!(args, ctx) }); });
      const out = `已提交审批 #${id}。批了才会执行；不用等，也别说已经做了。`;
      item("done", out);
      return out;
    } catch (e) {
      return refuse(`提交审批失败：${String((e as Error)?.message ?? e).slice(0, 300)}`);
    }
  }
  // 5 side effects are counted before they can happen, so a crash in exec still counts (§底1.2)
  if (!def.readOnly) bump(db, ctx.run_id);
  const id = item("running");
  try {
    const out = redact(await def.exec!(args, ctx));
    itemEnd(db, h.blobs, id, "done", { args: rawArgs, result: out });
    return out;
  } catch (e) {
    const out = `error: ${redact(String((e as Error)?.message ?? e)).slice(0, 1000)}`;
    itemEnd(db, h.blobs, id, "error", { args: rawArgs, result: out });
    log("tools", "tool failed", { tool: def.name, run: ctx.run_id });
    return out;
  }
}
