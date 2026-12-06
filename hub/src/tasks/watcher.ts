// Declarative External Watcher for tasks (v0.27, inspired by Eta #1285 `wait_external` — zero VM).
//
// Lets a task release its live node session (0 active node slots!) while waiting for an external
// GitHub PR or HTTP JSON signal. Driven purely by UnTread's `timers` table (`op: "watch"`) and a
// declarative JSON condition tree (`evaluateMatch` + `stepWatch`).
//
// Security invariants:
// - Strictly declarative matching (zero eval / Function / VM).
// - HTTP probe strictly read-only GET, bounded to 16 KiB response body, with `AbortSignal.timeout`.
// - GitHub PR probe uses `execFile("gh", ...)` (no shell interpolation, strictly read-only `pr view`).
// - All persisted probe payloads and handoff texts are redacted before storage or wake injection.
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import type { Db, Row } from "../db/db.ts";
import { redact, redactDeep } from "../tools/redact.ts";
import { log } from "../log.ts";
import { recordTrace } from "../audit/traces.ts";
import type { NodeRegistry } from "./nodes.ts";
import {
  addTaskNotice,
  errText,
  getTask,
  mustTask,
  runId,
  scheduleTaskTimer,
  TaskError,
} from "./engine-types.ts";

const execFileAsync = promisify(execFile);

/** Hard upper bound on HTTP/CLI probe response payloads (16 KiB). */
export const MAX_WATCH_PROBE_BYTES = 16 * 1024;
export const DEFAULT_WATCH_PROBE_TIMEOUT_MS = 10_000;

/** Declarative JSON match condition tree (zero eval/VM). */
export type JsonMatchSpec =
  | { all: readonly JsonMatchSpec[] }
  | { any: readonly JsonMatchSpec[] }
  | { not: JsonMatchSpec }
  | {
      path: string;
      eq?: unknown;
      neq?: unknown;
      in?: readonly unknown[];
      contains?: unknown;
      gt?: number;
      lt?: number;
    };

export interface ExternalWatchStateSpec {
  label: string;
  interval_ms: number;
  wake?: boolean;
  match?: JsonMatchSpec;
}

export interface ExternalWatchSpec {
  kind: "github_pr" | "http";
  /** Target URL (for `http`) or PR URL / `owner/repo#number` (for `github_pr`). */
  target: string;
  /** Initial state key (must exist in `states`). */
  initial: string;
  /** Declarative state definitions checked in declaration order. */
  states: Record<string, ExternalWatchStateSpec>;
  /** Maximum watch duration from registration in milliseconds. */
  timeout_ms: number;
  /** Wake the task with an error handoff after this many consecutive probe failures. */
  max_probe_failures: number;
  /** Structured handoff payload injected when the watch wakes the task. */
  handoff: Record<string, unknown> | string;
  /** Optional read-only HTTP headers (never Hub secrets). */
  headers?: Record<string, string>;
  /** Optional `owner/repo` hint for `github_pr` when `target` is a PR number. */
  repo?: string;
}

export type WatchProbeResult =
  | { ok: true; data: unknown; status?: number }
  | { ok: false; error: string; status?: number };

export type WatchWakeReason =
  | "matched_wake"
  | "state_changed"
  | "unchanged"
  | "probe_failed"
  | "max_probe_failures"
  | "timeout";

export interface StepWatchResult {
  nextState: string;
  changed: boolean;
  wake: boolean;
  reason: WatchWakeReason;
  consecutiveFailures: number;
  error?: string;
}

export interface TaskWatchState {
  active: boolean;
  spec: ExternalWatchSpec;
  current_state: string;
  started_at: number;
  last_checked_at: number | null;
  consecutive_failures: number;
  last_error: string | null;
  last_data: unknown | null;
  woken_at: number | null;
  wake_reason: WatchWakeReason | null;
}

export interface WatchPollOutcome {
  active: boolean;
  woken: boolean;
  step?: StepWatchResult;
  state?: TaskWatchState;
  handoffPrompt?: string;
}

export type WatchProbeFn = (spec: ExternalWatchSpec, signal: AbortSignal) => Promise<WatchProbeResult>;

export interface TaskWatcherOpts {
  db: Db;
  nodes?: NodeRegistry;
  probe?: WatchProbeFn;
  probeTimeoutMs?: number;
  now?: () => number;
}

const FORBIDDEN_PATH_KEYS = new Set(["__proto__", "constructor", "prototype"]);

/** Safe dotted-path lookup over parsed JSON data (supports array indices like `checks.0.state`). */
export function lookupPath(data: unknown, path: string): unknown {
  if (!path) return data;
  const parts = path.split(".").filter((p) => p.length > 0);
  let cur: unknown = data;
  for (const seg of parts) {
    if (FORBIDDEN_PATH_KEYS.has(seg)) return undefined;
    if (cur === null || cur === undefined) return undefined;
    if (Array.isArray(cur)) {
      if (!/^\d+$/.test(seg)) return undefined;
      cur = cur[Number(seg)];
      continue;
    }
    if (typeof cur === "object") {
      if (!Object.prototype.hasOwnProperty.call(cur, seg)) return undefined;
      cur = (cur as Record<string, unknown>)[seg];
      continue;
    }
    return undefined;
  }
  return cur;
}

function deepEqual(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== typeof b || a === null || b === null) return false;
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    return a.every((v, i) => deepEqual(v, b[i]));
  }
  if (typeof a === "object" && typeof b === "object") {
    const ka = Object.keys(a as Record<string, unknown>);
    const kb = Object.keys(b as Record<string, unknown>);
    if (ka.length !== kb.length) return false;
    return ka.every(
      (k) =>
        Object.prototype.hasOwnProperty.call(b, k) &&
        deepEqual((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k]),
    );
  }
  return false;
}

/**
 * Pure declarative JSON condition tree evaluator (zero eval/VM).
 * Supports `all`, `any`, `not`, dotted `path` lookup, and operators `eq`, `neq`, `in`, `contains`, `gt`, `lt`.
 */
export function evaluateMatch(data: unknown, match: JsonMatchSpec): boolean {
  if ("all" in match) {
    return Array.isArray(match.all) && match.all.length > 0 && match.all.every((sub) => evaluateMatch(data, sub));
  }
  if ("any" in match) {
    return Array.isArray(match.any) && match.any.length > 0 && match.any.some((sub) => evaluateMatch(data, sub));
  }
  if ("not" in match) {
    return !evaluateMatch(data, match.not);
  }

  const val = lookupPath(data, match.path);
  let checkedAny = false;

  if ("eq" in match && match.eq !== undefined) {
    checkedAny = true;
    if (!deepEqual(val, match.eq)) return false;
  }
  if ("neq" in match && match.neq !== undefined) {
    checkedAny = true;
    if (deepEqual(val, match.neq)) return false;
  }
  if ("in" in match && match.in !== undefined) {
    checkedAny = true;
    if (!match.in.some((item) => deepEqual(val, item))) return false;
  }
  if ("contains" in match && match.contains !== undefined) {
    checkedAny = true;
    if (typeof val === "string" && typeof match.contains === "string") {
      if (!val.includes(match.contains)) return false;
    } else if (Array.isArray(val)) {
      if (!val.some((item) => deepEqual(item, match.contains))) return false;
    } else {
      return false;
    }
  }
  if ("gt" in match && match.gt !== undefined) {
    checkedAny = true;
    if (typeof val !== "number" || !Number.isFinite(val) || !(val > match.gt)) return false;
  }
  if ("lt" in match && match.lt !== undefined) {
    checkedAny = true;
    if (typeof val !== "number" || !Number.isFinite(val) || !(val < match.lt)) return false;
  }

  return checkedAny ? true : val !== undefined && val !== null;
}

/**
 * Pure state-transition evaluator for an `ExternalWatchSpec`.
 * Wakes ONLY on:
 * 1. Timeout (`now - startedAt >= spec.timeout_ms`),
 * 2. Reaching `spec.max_probe_failures` consecutive probe failures,
 * 3. A state transition (`nextState !== currentState`) into a state marked `wake: true`.
 */
export function stepWatch(
  spec: ExternalWatchSpec,
  currentState: string,
  probeResult: WatchProbeResult,
  opts: { consecutiveFailures?: number; startedAt?: number; now?: number } = {},
): StepWatchResult {
  const prevFailures = opts.consecutiveFailures ?? 0;

  if (
    opts.startedAt !== undefined &&
    opts.now !== undefined &&
    spec.timeout_ms > 0 &&
    opts.now - opts.startedAt >= spec.timeout_ms
  ) {
    return {
      nextState: currentState,
      changed: false,
      wake: true,
      reason: "timeout",
      consecutiveFailures: prevFailures,
    };
  }

  if (!probeResult.ok) {
    const failures = prevFailures + 1;
    const limit = Math.max(1, spec.max_probe_failures);
    if (failures >= limit) {
      return {
        nextState: currentState,
        changed: false,
        wake: true,
        reason: "max_probe_failures",
        consecutiveFailures: failures,
        error: probeResult.error,
      };
    }
    return {
      nextState: currentState,
      changed: false,
      wake: false,
      reason: "probe_failed",
      consecutiveFailures: failures,
      error: probeResult.error,
    };
  }

  let matchedState: string | undefined;
  for (const [stateName, def] of Object.entries(spec.states)) {
    if (!def.match) continue;
    if (evaluateMatch(probeResult.data, def.match)) {
      matchedState = stateName;
      break;
    }
  }

  const nextState = matchedState ?? currentState;
  const changed = nextState !== currentState;
  const targetDef = spec.states[nextState];
  const wake = Boolean(changed && targetDef?.wake === true);

  return {
    nextState,
    changed,
    wake,
    reason: wake ? "matched_wake" : changed ? "state_changed" : "unchanged",
    consecutiveFailures: 0,
  };
}

const MAX_MATCH_DEPTH = 16;

function validateMatchSpec(match: unknown, stateName: string, depth = 0): void {
  if (depth > MAX_MATCH_DEPTH) {
    throw new TaskError(400, `外部监听状态 ${stateName} 的 match 嵌套层数过多`);
  }
  if (!match || typeof match !== "object" || Array.isArray(match)) {
    throw new TaskError(400, `外部监听状态 ${stateName} 的 match 必须是对象`);
  }
  const m = match as Record<string, unknown>;
  if ("all" in m) {
    if (!Array.isArray(m.all) || m.all.length === 0) {
      throw new TaskError(400, `外部监听状态 ${stateName} 的 match.all 必须是非空数组`);
    }
    for (const sub of m.all) validateMatchSpec(sub, stateName, depth + 1);
    return;
  }
  if ("any" in m) {
    if (!Array.isArray(m.any) || m.any.length === 0) {
      throw new TaskError(400, `外部监听状态 ${stateName} 的 match.any 必须是非空数组`);
    }
    for (const sub of m.any) validateMatchSpec(sub, stateName, depth + 1);
    return;
  }
  if ("not" in m) {
    validateMatchSpec(m.not, stateName, depth + 1);
    return;
  }
  if (typeof m.path !== "string" || !m.path.trim()) {
    throw new TaskError(400, `外部监听状态 ${stateName} 的 match 缺少有效的 path / all / any / not`);
  }
  if ("in" in m && m.in !== undefined && !Array.isArray(m.in)) {
    throw new TaskError(400, `外部监听状态 ${stateName} 的 match.in 必须是数组`);
  }
  if ("gt" in m && m.gt !== undefined && (typeof m.gt !== "number" || !Number.isFinite(m.gt))) {
    throw new TaskError(400, `外部监听状态 ${stateName} 的 match.gt 必须是有限数字`);
  }
  if ("lt" in m && m.lt !== undefined && (typeof m.lt !== "number" || !Number.isFinite(m.lt))) {
    throw new TaskError(400, `外部监听状态 ${stateName} 的 match.lt 必须是有限数字`);
  }
}

/** Validate an `ExternalWatchSpec` before persisting or scheduling timers. */
export function validateWatchSpec(spec: ExternalWatchSpec): void {
  if (!spec || typeof spec !== "object") {
    throw new TaskError(400, "外部监听配置无效");
  }
  if (spec.kind !== "github_pr" && spec.kind !== "http") {
    throw new TaskError(400, `不支持的外部监听类型：${String((spec as { kind?: unknown }).kind)}`);
  }
  if (typeof spec.target !== "string" || !spec.target.trim()) {
    throw new TaskError(400, "外部监听 target 不能为空");
  }
  if (spec.kind === "http") {
    let url: URL;
    try {
      url = new URL(spec.target);
    } catch {
      throw new TaskError(400, `HTTP 监听 target 不是合法 URL：${spec.target}`);
    }
    if (url.protocol !== "http:" && url.protocol !== "https:") {
      throw new TaskError(400, `HTTP 监听仅支持 http/https 协议：${url.protocol}`);
    }
  }
  if (!spec.states || typeof spec.states !== "object" || Object.keys(spec.states).length === 0) {
    throw new TaskError(400, "外部监听 states 不能为空");
  }
  if (!Object.prototype.hasOwnProperty.call(spec.states, spec.initial)) {
    throw new TaskError(400, `外部监听初始状态 ${spec.initial} 不在 states 定义中`);
  }
  for (const [name, st] of Object.entries(spec.states)) {
    if (!st || typeof st.label !== "string" || !st.label.trim()) {
      throw new TaskError(400, `外部监听状态 ${name} 缺少 label`);
    }
    if (typeof st.interval_ms !== "number" || !Number.isFinite(st.interval_ms) || st.interval_ms <= 0) {
      throw new TaskError(400, `外部监听状态 ${name} 的 interval_ms 必须大于 0`);
    }
    if (st.match !== undefined) {
      validateMatchSpec(st.match, name);
    }
  }
  if (typeof spec.timeout_ms !== "number" || !Number.isFinite(spec.timeout_ms) || spec.timeout_ms <= 0) {
    throw new TaskError(400, "外部监听 timeout_ms 必须大于 0");
  }
  if (
    typeof spec.max_probe_failures !== "number" ||
    !Number.isFinite(spec.max_probe_failures) ||
    spec.max_probe_failures < 1
  ) {
    throw new TaskError(400, "外部监听 max_probe_failures 必须 >= 1");
  }
}

/** Parse persisted `tasks.watch_json` if it holds a valid `TaskWatchState`. */
export function parseWatchState(raw: unknown): TaskWatchState | undefined {
  if (typeof raw !== "string" || !raw) return undefined;
  try {
    const parsed = JSON.parse(raw) as Partial<TaskWatchState>;
    if (
      !parsed ||
      typeof parsed !== "object" ||
      typeof parsed.active !== "boolean" ||
      !parsed.spec ||
      typeof parsed.current_state !== "string"
    ) {
      return undefined;
    }
    return parsed as TaskWatchState;
  } catch {
    return undefined;
  }
}

/** Whether a task row currently has an active external watch registered. */
export function hasActiveWatch(taskRow: Row | undefined): boolean {
  if (!taskRow) return false;
  return parseWatchState(taskRow.watch_json)?.active === true;
}

/** Bounded read-only HTTP JSON probe (GET only, <= 16 KiB body, AbortSignal timeout). */
export async function probeHttpJson(
  spec: ExternalWatchSpec,
  signal: AbortSignal,
): Promise<WatchProbeResult> {
  try {
    const res = await fetch(spec.target, {
      method: "GET",
      headers: {
        Accept: "application/json",
        ...(spec.headers ?? {}),
      },
      signal,
    });
    if (!res.ok) {
      // Cancel body without buffering on error responses.
      await res.body?.cancel().catch(() => {});
      return { ok: false, status: res.status, error: `HTTP ${res.status}` };
    }
    const reader = res.body?.getReader();
    if (!reader) {
      return { ok: false, status: res.status, error: "empty HTTP response body" };
    }
    const chunks: Uint8Array[] = [];
    let total = 0;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      if (value) {
        total += value.byteLength;
        if (total > MAX_WATCH_PROBE_BYTES) {
          await reader.cancel().catch(() => {});
          return {
            ok: false,
            status: res.status,
            error: `HTTP probe response exceeded ${MAX_WATCH_PROBE_BYTES} bytes limit`,
          };
        }
        chunks.push(value);
      }
    }
    const text = Buffer.concat(chunks).toString("utf8");
    try {
      const data = JSON.parse(text) as unknown;
      return { ok: true, status: res.status, data };
    } catch {
      return { ok: false, status: res.status, error: "HTTP probe response is not valid JSON" };
    }
  } catch (err) {
    return { ok: false, error: redact(errText(err)) };
  }
}

const CI_RED_CONCLUSIONS = new Set([
  "FAILURE",
  "TIMED_OUT",
  "CANCELLED",
  "ACTION_REQUIRED",
  "ERROR",
  "STARTUP_FAILURE",
]);
const CI_GREEN_CONCLUSIONS = new Set(["SUCCESS", "NEUTRAL", "SKIPPED"]);
const CI_DONE_STATUSES = new Set(["COMPLETED"]);

export function summarizeCiRollup(rollup: unknown): "green" | "red" | "pending" | "none" {
  if (!Array.isArray(rollup) || rollup.length === 0) return "none";
  let recognizedChecks = 0;
  let hasPending = false;
  let hasMalformed = false;
  for (const item of rollup) {
    if (!item || typeof item !== "object" || Array.isArray(item)) {
      hasMalformed = true;
      continue;
    }
    const rec = item as Record<string, unknown>;
    const rawConclusion = rec.conclusion ?? rec.state;
    const rawStatus = rec.status;
    const conclusion = typeof rawConclusion === "string" ? rawConclusion.trim().toUpperCase() : "";
    const status = typeof rawStatus === "string" ? rawStatus.trim().toUpperCase() : "";
    if (!conclusion && !status) {
      hasMalformed = true;
      continue;
    }
    recognizedChecks++;
    if (CI_RED_CONCLUSIONS.has(conclusion)) {
      return "red";
    }
    if (status && !CI_DONE_STATUSES.has(status)) {
      hasPending = true;
      continue;
    }
    if (CI_GREEN_CONCLUSIONS.has(conclusion)) {
      continue;
    }
    // Missing conclusion on COMPLETED, explicit pending states, or unrecognized conclusion/status -> pending (never vacuously green).
    hasPending = true;
  }
  if (recognizedChecks === 0) return "none";
  return hasPending || hasMalformed ? "pending" : "green";
}

/** Bounded read-only GitHub PR probe via `gh pr view --json` (no shell interpolation). */
export async function probeGithubPr(
  spec: ExternalWatchSpec,
  signal: AbortSignal,
): Promise<WatchProbeResult> {
  const args = [
    "pr",
    "view",
    spec.target,
    ...(spec.repo ? ["--repo", spec.repo] : []),
    "--json",
    "number,state,isDraft,mergeable,reviewDecision,headRefOid,statusCheckRollup,url,title",
  ];
  try {
    const { stdout } = await execFileAsync("gh", args, {
      signal,
      maxBuffer: MAX_WATCH_PROBE_BYTES * 4,
      encoding: "utf8",
    });
    const parsed = JSON.parse(stdout) as Record<string, unknown>;
    const ci = summarizeCiRollup(parsed.statusCheckRollup);
    return {
      ok: true,
      data: {
        ...parsed,
        ci,
      },
    };
  } catch (err) {
    return { ok: false, error: redact(errText(err)) };
  }
}

export async function runWatchProbe(
  spec: ExternalWatchSpec,
  timeoutMs = DEFAULT_WATCH_PROBE_TIMEOUT_MS,
): Promise<WatchProbeResult> {
  const signal = AbortSignal.timeout(timeoutMs);
  if (spec.kind === "http") return probeHttpJson(spec, signal);
  return probeGithubPr(spec, signal);
}

function buildWatchHandoffPrompt(
  taskId: string,
  prevState: string,
  state: TaskWatchState,
  step: StepWatchResult,
): string {
  const spec = state.spec;
  const stateLabel = spec.states[step.nextState]?.label ?? step.nextState;
  const reasonText =
    step.reason === "matched_wake"
      ? `外部状态迁移：${prevState} → ${step.nextState}（${stateLabel}）`
      : step.reason === "timeout"
        ? `外部监听超时（超过 ${spec.timeout_ms}ms，当前仍处于 ${step.nextState}）`
        : `外部探测连续失败 ${step.consecutiveFailures}/${spec.max_probe_failures} 次（${step.error ?? "未知错误"}）`;

  const handoffText =
    typeof spec.handoff === "string"
      ? redact(spec.handoff)
      : JSON.stringify(redactDeep(spec.handoff), null, 2);

  const lines: string[] = [
    `【外部监听唤醒】任务 ${taskId} 的外部事件监听已触发。`,
    `- 监听类型 / 目标：${spec.kind} · ${redact(spec.target)}`,
    `- 触发原因：${reasonText}`,
  ];
  if (state.last_data !== null && state.last_data !== undefined) {
    lines.push(`- 最新探测快照：\n${redact(JSON.stringify(state.last_data)).slice(0, 2000)}`);
  }
  lines.push(`- 交接指令（handoff）：\n${handoffText}`);
  return redact(lines.join("\n"));
}

/**
 * TaskWatcher manages declarative external watches stored in `tasks.watch_json` and driven by `timers`
 * rows (`kind = 'task'`, `payload_json.op = 'watch'`). Releases live node sessions to 0 active slots
 * while waiting, and wakes the task strictly on `wake: true` transition, timeout, or failure limit.
 */
export class TaskWatcher {
  readonly #db: Db;
  readonly #nodes?: NodeRegistry;
  readonly #probe?: WatchProbeFn;
  readonly #probeTimeoutMs: number;
  readonly #now: () => number;

  constructor(opts: TaskWatcherOpts) {
    this.#db = opts.db;
    this.#nodes = opts.nodes;
    this.#probe = opts.probe;
    this.#probeTimeoutMs = opts.probeTimeoutMs ?? DEFAULT_WATCH_PROBE_TIMEOUT_MS;
    this.#now = opts.now ?? Date.now;
  }

  /**
   * Register an external watch on `taskId`:
   * 1. Validates spec and task state.
   * 2. Releases any live node session to 0 slots (`DELETE /node/v1/sessions/:ref`).
   * 3. Persists `TaskWatchState` on `tasks.watch_json`, sets task status to `waiting`,
   *    and schedules a `timers` row (`op: "watch"`).
   */
  async register(taskId: string, spec: ExternalWatchSpec): Promise<TaskWatchState> {
    validateWatchSpec(spec);
    const task = mustTask(this.#db, taskId);
    if (task.status === "cancelled") {
      throw new TaskError(409, "已取消的任务不能注册外部监听");
    }

    const now = this.#now();
    const initialDef = spec.states[spec.initial]!;

    // Release live node session so waiting tasks consume 0 active execution slots.
    if (task.session_ref && task.node && this.#nodes?.online(String(task.node))) {
      const node = String(task.node);
      const sessionRef = String(task.session_ref);
      try {
        const res = await this.#nodes.request(
          node,
          "DELETE",
          `/node/v1/sessions/${encodeURIComponent(sessionRef)}`,
          undefined,
        );
        if (res.status === 200) {
          this.#db.tx(() => {
            this.#db.run(
              "UPDATE task_sessions SET proc = 'released', released_at = ? WHERE task_id = ? AND node = ? AND session_ref = ?",
              now,
              taskId,
              node,
              sessionRef,
            );
          });
        }
      } catch (err) {
        log("tasks", "watch: release live session failed", { task: taskId, err: errText(err) });
      }
    }

    const state: TaskWatchState = {
      active: true,
      spec,
      current_state: spec.initial,
      started_at: now,
      last_checked_at: null,
      consecutive_failures: 0,
      last_error: null,
      last_data: null,
      woken_at: null,
      wake_reason: null,
    };

    const registered = this.#db.tx(() => {
      const upd = this.#db.run(
        "UPDATE tasks SET status = 'waiting', watch_json = ? WHERE id = ? AND status != 'cancelled'",
        JSON.stringify(state),
        taskId,
      );
      if (Number(upd.changes) !== 1) return false;
      this.#db.run(
        "UPDATE timers SET status = 'cancelled' WHERE task_id = ? AND kind = 'task' AND status = 'pending' AND json_extract(payload_json, '$.op') IN ('watch', 'release')",
        taskId,
      );
      scheduleTaskTimer(this.#db, taskId, now + initialDef.interval_ms, { op: "watch" });
      this.#db.emit("task", taskId);
      recordTrace(this.#db, {
        trace_id: `task:${taskId}`,
        category: "task",
        actor: "watch",
        stage: "watch",
        status: "running",
        summary: `任务 ${taskId} 进入外部监听（${spec.kind} · ${initialDef.label}），已释放节点会话槽位`,
        refs: [`task:${taskId}`],
        detail: { kind: spec.kind, target: redact(spec.target), initial: spec.initial },
        ts: now,
      });
      return true;
    });
    if (!registered) {
      throw new TaskError(409, "已取消的任务不能注册外部监听");
    }

    return state;
  }

  /** Cancel an active external watch on `taskId` and its pending `watch` timers. */
  clear(taskId: string): void {
    const task = getTask(this.#db, taskId);
    if (!task) return;
    const state = parseWatchState(task.watch_json);
    this.#db.tx(() => {
      this.#db.run(
        "UPDATE timers SET status = 'cancelled' WHERE task_id = ? AND kind = 'task' AND status = 'pending' AND json_extract(payload_json, '$.op') = 'watch'",
        taskId,
      );
      if (state) {
        const next: TaskWatchState = { ...state, active: false };
        this.#db.run("UPDATE tasks SET watch_json = ? WHERE id = ?", JSON.stringify(next), taskId);
      } else {
        this.#db.run("UPDATE tasks SET watch_json = NULL WHERE id = ?", taskId);
      }
      this.#db.emit("task", taskId);
    });
  }

  /**
   * Run one watch probe cycle (invoked by `handleTimerOp` for `op === "watch"`).
   * Reschedules the next timer when staying asleep, or deactivates the watch and produces a
   * structured `handoffPrompt` when waking the task.
   */
  async poll(taskId: string): Promise<WatchPollOutcome> {
    const task = getTask(this.#db, taskId);
    if (!task || task.status === "cancelled") {
      return { active: false, woken: false };
    }
    const watch = parseWatchState(task.watch_json);
    if (!watch || !watch.active) {
      return { active: false, woken: false };
    }

    const now = this.#now();
    const timedOut = watch.spec.timeout_ms > 0 && now - watch.started_at >= watch.spec.timeout_ms;

    let probeResult: WatchProbeResult;
    if (timedOut) {
      probeResult = { ok: false, error: "timeout" };
    } else if (this.#probe) {
      const signal = AbortSignal.timeout(this.#probeTimeoutMs);
      try {
        probeResult = await this.#probe(watch.spec, signal);
      } catch (err) {
        probeResult = { ok: false, error: redact(errText(err)) };
      }
    } else {
      probeResult = await runWatchProbe(watch.spec, this.#probeTimeoutMs);
    }

    const prevState = watch.current_state;
    const step = stepWatch(watch.spec, prevState, probeResult, {
      consecutiveFailures: watch.consecutive_failures,
      startedAt: watch.started_at,
      now,
    });

    const nextWatch: TaskWatchState = {
      ...watch,
      active: !step.wake,
      current_state: step.nextState,
      last_checked_at: now,
      consecutive_failures: step.consecutiveFailures,
      last_error: step.error ? redact(step.error) : null,
      last_data: probeResult.ok ? redactDeep(probeResult.data) : watch.last_data,
      woken_at: step.wake ? now : null,
      wake_reason: step.wake ? step.reason : null,
    };

    const isStillCurrentWatch = (): boolean => {
      const latest = getTask(this.#db, taskId);
      if (!latest || latest.status === "cancelled") return false;
      const latestWatch = parseWatchState(latest.watch_json);
      return !!latestWatch && latestWatch.active && latestWatch.started_at === watch.started_at;
    };

    if (!step.wake) {
      const stateDef = watch.spec.states[step.nextState] ?? watch.spec.states[watch.spec.initial]!;
      const persisted = this.#db.tx(() => {
        if (!isStillCurrentWatch()) return false;
        const upd = this.#db.run(
          "UPDATE tasks SET watch_json = ? WHERE id = ? AND status != 'cancelled'",
          JSON.stringify(nextWatch),
          taskId,
        );
        if (Number(upd.changes) !== 1) return false;
        scheduleTaskTimer(this.#db, taskId, now + stateDef.interval_ms, { op: "watch" });
        if (step.changed || step.reason === "probe_failed") {
          this.#db.emit("task", taskId);
        }
        return true;
      });
      if (!persisted) return { active: false, woken: false };
      return { active: true, woken: false, step, state: nextWatch };
    }

    const handoffPrompt = buildWatchHandoffPrompt(taskId, prevState, nextWatch, step);
    const attempt = Number(task.attempt ?? 0);
    const turn = Number(task.turn ?? 0);

    const woken = this.#db.tx(() => {
      if (!isStillCurrentWatch()) return false;
      this.#db.run(
        "UPDATE timers SET status = 'cancelled' WHERE task_id = ? AND kind = 'task' AND status = 'pending' AND json_extract(payload_json, '$.op') = 'watch'",
        taskId,
      );
      const upd = this.#db.run(
        "UPDATE tasks SET watch_json = ?, status = CASE WHEN status = 'waiting' THEN 'interrupted' ELSE status END WHERE id = ? AND status != 'cancelled'",
        JSON.stringify(nextWatch),
        taskId,
      );
      if (Number(upd.changes) !== 1) return false;
      this.#db.emit("task", taskId);
      recordTrace(this.#db, {
        trace_id: `task:${taskId}`,
        category: "task",
        actor: "watch",
        stage: "watch",
        status: step.reason === "matched_wake" ? "running" : "blocked",
        summary: `外部监听唤醒任务 ${taskId}（${step.reason}：${prevState} → ${step.nextState}）`,
        refs: [`task:${taskId}`],
        detail: {
          reason: step.reason,
          from: prevState,
          to: step.nextState,
          failures: step.consecutiveFailures,
        },
        ts: now,
      });
      return true;
    });
    if (!woken) return { active: false, woken: false };

    // Optional notice in task lane if a run exists (does not depend on blobs if watcher used standalone).
    if (attempt > 0 && turn > 0) {
      const curTask = getTask(this.#db, taskId);
      if (curTask) {
        log("tasks", "watch woke task", { task: taskId, reason: step.reason, state: step.nextState });
      }
    }

    return {
      active: false,
      woken: true,
      step,
      state: nextWatch,
      handoffPrompt,
    };
  }
}

/** Helper to attach a watch notice on a task's lane when EngineDeps (with blobs) is available. */
export function recordWatchNotice(
  d: Parameters<typeof addTaskNotice>[0],
  task: Row,
  text: string,
): void {
  const id = String(task.id);
  const run = runId(id, Math.max(1, Number(task.attempt ?? 1)), Math.max(1, Number(task.turn ?? 1)));
  addTaskNotice(d, id, run, "watch", redact(text));
}
