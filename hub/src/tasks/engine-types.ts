// Shared types, constants, context state, and low-level DB/wire helpers for the task engine.
import type { Db, Row } from "../db/db.ts";
import type { Home } from "../home.ts";
import type { HelloRes } from "../../../protocol/node/hello.ts";
import type { ToolCall, ToolCallRes } from "../../../protocol/node/v1.ts";
import type { ItemEvent } from "../runner/types.ts";
import { itemStart } from "../items.ts";
import { redact, type StreamRedactor } from "../tools/redact.ts";
import type { NodeRegistry } from "./nodes.ts";

const MIN = 60_000;
/** ※ constants until they get config keys (§办3.4 says 「可改」): */
export const TIMES = {
  /** opening a session starts an agent process */
  openTimeoutMs: 120_000,
  /** a quota with no reset time: try again every 30 minutes (05 认出额度上限, §底4.3) */
  quotaRetryMs: 30 * MIN,
  /** idle release (§办3.4: default 1 hour) */
  releaseAfterMs: 60 * MIN,
  /** CI: first look after a PR is reported, then while pending, then while open and settled */
  ciFirstMs: 2 * MIN, ciPendingMs: 3 * MIN, ciSettledMs: 10 * MIN,
  /** an answer or message the node couldn't take (not a refusal): try again */
  retryMs: 30_000,
};
/** §办3.4: the 3rd red in a row on the same PR → a notification, not a stop (04 §14 第 3 条) ※ constant */
export const CI_RED_NOTIFY = 3;
export const FAILED_LOG_MAX = 20_000;
export const HANDOFF_MAX = 12_000;

/** Minimal bridge interface implemented by RoomService for Room ↔ Task bidirectional integration (Eta #1079). */
export interface RoomTaskBridge {
  roomContextForTask(roomId: string): { promptBlock: string; steward_id?: string } | undefined;
  postTaskUpdate(roomId: string, taskId: string, text: string, mentions?: readonly string[]): unknown;
}

export interface EngineDeps {
  db: Db; h: Home; nodes: NodeRegistry;
  /** live assistant text to the event pump (api.pump.onItem); already redacted */
  onItem?: (run: string, lane: string, e: ItemEvent) => void;
  /** Optional War Room bridge for read-only room context injection and task→room completion updates. */
  rooms?: RoomTaskBridge;
  /** Optional sibling-completion coalescing window in ms (0 disables; defaults to 0 for standalone tasks and 30ms for parent-grouped tasks). */
  coalesceWindowMs?: number;
  /** Optional custom probe for TaskWatcher (e.g. deterministic tests). */
  watchProbe?: (
    spec: import("./watcher.ts").ExternalWatchSpec,
    signal: AbortSignal,
  ) => Promise<import("./watcher.ts").WatchProbeResult>;
  /** Optional clock override (used by TaskWatcher). */
  now?: () => number;
}

/**
 * A kind of task with its own tools (W5d: the lens run, lens/runner.ts). Its session gets only `tools()` — with
 * `offline` the node runs nothing else (node adapters/offline.ts) — its calls are answered by `call`, never through
 * the sbot MCP's columns, and the lane keeps no text or tool payloads of it (its material is owner-level and its
 * result has its own ledger). Which profile a task has is kv `task.profile:<id>` (no column for it ※).
 */
export interface TaskProfile {
  offline: boolean;
  tools(): NonNullable<HelloRes["tools"]>;
  call(task: Row, call: ToolCall): Promise<ToolCallRes>;
  /** the turn ended: done | interrupted | error (cancel ends it as interrupted too) */
  ended(task: Row, stop: string, error?: string): void;
  /**
   * May this call's answer be kept for a retry (kv task.tc:*, never cleaned)? Default yes. Read-only calls whose
   * answer holds owner-level material (lens kb_read: birth methods, charts) say no, so no copy stays in the db.
   */
  cache?(name: string): boolean;
}

export class TaskError extends Error {
  readonly status: number;
  constructor(status: number, msg: string) { super(msg); this.status = status; }
}

export interface LiveText {
  text: string;
  red: StreamRedactor;
}

export interface CoalesceEntry {
  taskId: string;
  attempt: number;
  turn: number;
  status: "done" | "failed";
  error?: string;
}

export interface CoalesceBucket {
  originLane: string;
  parentId: string | null;
  entries: CoalesceEntry[];
  timer: ReturnType<typeof setTimeout>;
}

/** Shared mutable runtime state passed from TaskEngine facade to internal sub-modules. */
export interface EngineContext {
  readonly d: EngineDeps;
  /** tasks the user asked to stop this turn: their `turn_end: interrupted` is intentional, not a restart */
  readonly stopping: Set<string>;
  /** tasks awaiting an in-flight openSession or sendTurn RPC; skipped by handleNodeReconcile */
  readonly inFlightOps: Set<string>;
  /** live assistant text per (task, attempt, item) */
  readonly text: Map<string, LiveText>;
  readonly profiles: Map<string, TaskProfile>;
  /** Optional declarative external watcher instance owned by TaskEngine. */
  readonly watcher?: import("./watcher.ts").TaskWatcher;
  /** Optional sibling-completion coalescing buckets keyed by `${originLane}::${parentId ?? ""}`. */
  readonly coalesce?: Map<string, CoalesceBucket>;
  /** Optional kick hook invoked when watch wake-up or DAG unblock enqueues work. */
  readonly onKick?: () => void;
}

export interface OpenSessionOpts {
  resume?: string;
  prompt?: string;
  handoff?: boolean;
  /** True when invoked by deliverTaskTurn with queued inbox rows that remain pending until open succeeds. */
  fromInbox?: boolean;
}

export const lane = (id: string) => `task:${id}`;
export const runId = (id: string, attempt: number, turn: number) => `tr_${id}_${attempt}_${turn}`;
export const errText = (e: unknown) => String((e as Error)?.message ?? e).slice(0, 300);

export const parseJson = (v: unknown): Record<string, unknown> => {
  try {
    const o = typeof v === "string" ? JSON.parse(v) : null;
    return o && typeof o === "object" ? (o as Record<string, unknown>) : {};
  } catch {
    return {};
  }
};

/** The node's reply with a schema, or a TaskError (the node said no, or said something we can't read). */
export async function expectNodeResponse<T>(
  p: Promise<{ status: number; body?: unknown }>,
  schema: { safeParse(v: unknown): { success: true; data: T } | { success: false } },
  what: string,
): Promise<T> {
  const r = await p;
  if (r.status !== 200) {
    throw new TaskError(r.status === 409 ? 409 : 502, `${what}：节点回 ${r.status} ${redact(JSON.stringify(r.body ?? "")).slice(0, 200)}`);
  }
  const v = schema.safeParse(r.body);
  if (!v.success) throw new TaskError(502, `${what}：节点的回复读不懂`);
  return v.data;
}

export function getTask(db: Db, id: string): Row | undefined {
  return db.one("SELECT * FROM tasks WHERE id = ?", id);
}

export function mustTask(db: Db, id: string): Row {
  const t = getTask(db, id);
  if (!t) throw new TaskError(404, "没有这个任务");
  return t;
}

export function profileOf(ctx: EngineContext, id: string): TaskProfile | undefined {
  const n = ctx.d.db.kvGet(`task.profile:${id}`);
  return n ? ctx.profiles.get(n) : undefined;
}

/** a profile task whose profile isn't registered (any more) never runs with the default tools */
export function isOrphanProfile(ctx: EngineContext, id: string): boolean {
  return !!ctx.d.db.kvGet(`task.profile:${id}`) && !profileOf(ctx, id);
}

export function setTaskStatus(db: Db, id: string, status: string) {
  db.tx(() => db.run("UPDATE tasks SET status = ? WHERE id = ?", status, id));
}

export function addTaskNotice(d: EngineDeps, id: string, run: string, name: string, text: string) {
  itemStart(d.db, d.h.blobs, { lane: lane(id), run_id: run, kind: "notice", name, body: { text, ref: `task:${id}` }, status: "done" });
}

export function scheduleTaskTimer(db: Db, id: string, due: number, payload: Record<string, unknown>) {
  db.run(
    "INSERT INTO timers(kind, lane, due_at, payload_json, status, created_by, task_id, ts) VALUES ('task', ?, ?, ?, 'pending', 'code', ?, ?)",
    lane(id), Math.round(due), JSON.stringify(payload), id, Date.now(),
  );
}

export function insertRunRow(db: Db, id: string, attempt: number, turn: number, agent: string) {
  db.run(
    "INSERT OR IGNORE INTO runs(id, lane, role, status, task_id, versions_json, started) VALUES (?,?, 'task', 'running', ?,?,?)",
    runId(id, attempt, turn), lane(id), id, JSON.stringify({ agent }), Date.now(),
  );
}
