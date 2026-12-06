// Scheduler (§底4.1, 03 「timers 和 Sentinel」), ported from core/src/timers.ts. One table, three kinds:
//   - followup: one-off, set by the main agent; when due a `timer` event goes into its lane, then it is done
//   - schedule: one row per jobs.yaml entry (hot-reloaded); when due it fires and moves to the next time. Fell due while
//     the hub was down (> GRACE late): the latest period is caught up once, marked 补发, if it is under CATCHUP_MS old;
//     older periods and anything staler are recorded `missed`, not run; previous firing still going → `skipped`
//   - task: written by the task engine (W2); fired the same way as followups, as `task` inbox rows
// A timer never runs a model itself: it writes inbox rows (deduped `timer_id:due_at`) or calls a code handler.
//
// New: the `check` contract. A job with `check: <cmd>` runs it first (on the local node, /node/v1/exec, injected):
//   exit 0 + empty stdout → nothing to do, `skipped_by_check`, no model; exit 0 + output → stdout goes into the run;
//   any other exit → the run happens anyway with the exit code and the first 2 KB of stderr, plus an ops alert ※.
import { gateConf, jobsConf, type JobSpec } from "../config/load.ts";
import { all, db, kvGet, kvSet, one, run, tx } from "../db/ambient.ts";
import { ingest } from "../inbox.ts";
import { log } from "../log.ts";
import * as notify from "../notify.ts";
import { inNightWindow, lastOwnerTs, OWNER_LANES } from "../push/queue.ts";
import { localStamp, parseLocal, wallTime } from "../time.ts";
import type { TurnContext } from "../turn.ts";
import { OWNER_DM_KEY, OWNER_DM_LANE } from "../channels/feishu/state.ts";
import { classifyUpstream, failureText, nextAttempt, retryDeadline } from "../retry.ts";
import { redact } from "../tools/redact.ts";
import { recordTraceAmbient } from "../audit/traces.ts";

const TICK_MS = 30_000;
const MIN = 60_000;
const GRACE_MS = 15 * MIN;
/** S4: how stale a period may be and still be caught up on recovery (the morning push after the Mac slept overnight) */
const CATCHUP_MS = 12 * 60 * MIN;
const RECENT_TOPIC_MS = 30 * MIN;
export const OWNER_LANE = OWNER_DM_LANE;
export const CONSOLE_MAIN_LANE = "console:main";
const CHECK_STDERR = 2048;
const BROKE = "出错了，这一轮没跑成";

export interface DeferredState {
  orig_due: number;
  deferred_until: number;
  count: number;
  reason: string;
  lane: string;
  last_active: number;
  /** S4: set when this run is a catch-up; the quiet-window ceiling counts from here, not from the long-gone due time */
  catchup_at?: number;
}

const deferredKey = (name: string) => `job.${name}.deferred`;
const isUrgentJob = (j: JobSpec) => j.urgent === true;

function readDeferred(name: string): DeferredState | undefined {
  const raw = kvGet(deferredKey(name));
  if (!raw) return undefined;
  try {
    const v = JSON.parse(raw) as Partial<DeferredState> | null;
    if (!v || typeof v.orig_due !== "number" || typeof v.deferred_until !== "number" || typeof v.count !== "number") return undefined;
    return {
      orig_due: v.orig_due,
      deferred_until: v.deferred_until,
      count: v.count,
      reason: typeof v.reason === "string" ? v.reason : "",
      lane: typeof v.lane === "string" ? v.lane : OWNER_LANE,
      last_active: typeof v.last_active === "number" ? v.last_active : 0,
      ...(typeof v.catchup_at === "number" && Number.isFinite(v.catchup_at) ? { catchup_at: v.catchup_at } : {}),
    };
  } catch {
    return undefined;
  }
}

function buildTopicBoundaryNote(o: {
  deferred?: DeferredState;
  maxDelayReached?: boolean;
  targetLastActive: number;
  now: number;
}): { note?: string; meta?: Record<string, unknown> } {
  const recentOnTarget = o.targetLastActive > 0 && o.now - o.targetLastActive <= RECENT_TOPIC_MS;
  if (!o.deferred && !o.maxDelayReached && !recentOnTarget) return {};
  const origLabel = o.deferred ? localStamp(o.deferred.orig_due).slice(11, 16) : undefined;
  let note: string;
  if (o.maxDelayReached) {
    note = `【话题边界提示：用户近期会话持续活跃，本定时任务${origLabel ? `原定 ${origLabel}，` : ""}已达最大推迟上限于现在触发。请用清晰轻巧的话题切换另起一段，不要延续或混入刚才的对话内容，避免串台。】`;
  } else if (o.deferred) {
    note = `【话题边界提示：用户刚结束另一段对话，本定时任务原定 ${origLabel}，已顺延至安静窗口后触发。请另起自然过渡开启本话题，不要延续或混入刚才的对话内容，避免串台。】`;
  } else {
    note = "【话题边界提示：用户近期刚在这条会话聊过另一段内容，目前已安静满窗口。请另起自然过渡开启本定时话题，不要延续或混入刚才的对话内容，避免串台。】";
  }
  const meta: Record<string, unknown> = {
    deferred: !!o.deferred,
    ...(o.deferred ? { orig_due: o.deferred.orig_due, deferred_count: o.deferred.count } : {}),
    ...(o.maxDelayReached ? { max_delay_reached: true } : {}),
    ...(o.targetLastActive > 0 ? { last_active: o.targetLastActive } : {}),
  };
  return { note, meta };
}

/** what the jobs page and Sentinel show of an error: one line, no keys */
const errLine = (e: unknown) => redact(String((e as Error)?.message ?? e)).split("\n")[0]!.slice(0, 200);

/** Extended job schedule spec supporting hourly (`every: "hour"` / `interval_hours`), 5-field `cron`, `no_news`, and `handoff`. */
export interface ScheduleJobSpec {
  every?: "hour" | "day" | "week" | "month";
  at?: string;
  weekday?: number;
  day?: number;
  interval_hours?: number;
  minute?: number;
  cron?: string;
  do: string;
  lane?: string;
  text?: string;
  quota?: boolean;
  urgent?: boolean;
  retry_hours?: number;
  enabled?: boolean;
  check?: string;
  no_news?: boolean;
  handoff?: boolean;
  [k: string]: unknown;
}

export const NO_NEWS_TOKEN = "NO_NEWS";
const NO_NEWS_RE = /^(?:\[?NO_NEWS\]?|无新动态|无新增|无更新|暂无新动态|暂无更新|nothing\s+new|no\s+news)[。!！.\s]*$/i;
const HANDOFF_MAX_CHARS = 4_000;

/** Per-job private `kv` key storing structured handoff notes between scheduled runs. */
export const handoffKey = (name: string) => `job.${name}.handoff`;

/** Read a job's private handoff note from `kv` (if any). */
export function getJobHandoff(name: string): string | undefined {
  const v = kvGet(handoffKey(name));
  return v && v.trim() ? v : undefined;
}

/** Save (or clear when empty/null) a job's private handoff note in `kv` (redacted & bounded). */
export function setJobHandoff(name: string, note: string | null | undefined): void {
  const key = handoffKey(name);
  if (note == null || !note.trim()) {
    run("DELETE FROM kv WHERE k=?", key);
    return;
  }
  const clean = redact(note.trim()).slice(0, HANDOFF_MAX_CHARS);
  kvSet(key, clean);
}

/** Clear a job's private handoff note from `kv`. */
export function clearJobHandoff(name: string): void {
  run("DELETE FROM kv WHERE k=?", handoffKey(name));
}

/** True when text represents a "nothing new / no news" signal that should suppress user disturbance. */
export function isNoNews(text: string | undefined | null): boolean {
  if (text == null) return true;
  const trimmed = text.trim();
  if (!trimmed) return true;
  return NO_NEWS_RE.test(trimmed);
}

const whyNot = (outcome: string) =>
  outcome === "no_news" ? "无新动态，已静默跳过"
    : outcome === "nothing to say" ? "没有要说的"
      : outcome === "failed" ? BROKE
        : "还不知道主会话";

interface CronField {
  any: boolean;
  values: Set<number>;
}

export interface ParsedCron {
  minute: CronField;
  hour: CronField;
  dom: CronField;
  month: CronField;
  dow: CronField;
}

const MONTH_NAMES: Record<string, number> = {
  jan: 1, feb: 2, mar: 3, apr: 4, may: 5, jun: 6,
  jul: 7, aug: 8, sep: 9, oct: 10, nov: 11, dec: 12,
};
const DOW_NAMES: Record<string, number> = {
  sun: 0, mon: 1, tue: 2, wed: 3, thu: 4, fri: 5, sat: 6,
};

function parseCronField(
  raw: string,
  min: number,
  max: number,
  names?: Record<string, number>,
  mapSevenToZero = false,
): CronField | undefined {
  const trimmed = raw.trim().toLowerCase();
  if (!trimmed) return undefined;
  const values = new Set<number>();
  let any = false;

  const parseAtom = (tok: string): number | undefined => {
    if (names && tok in names) return names[tok]!;
    if (!/^\d+$/.test(tok)) return undefined;
    let n = Number(tok);
    if (mapSevenToZero && n === 7) n = 0;
    if (n < min || n > max) return undefined;
    return n;
  };

  for (const part of trimmed.split(",")) {
    if (!part) return undefined;
    const pieces = part.split("/");
    if (pieces.length > 2) return undefined;
    const [rangeStr, stepStr] = pieces as [string, string | undefined];
    let step = 1;
    if (stepStr !== undefined) {
      if (!/^\d+$/.test(stepStr)) return undefined;
      step = Number(stepStr);
      if (step <= 0) return undefined;
    }

    if (rangeStr === "*") {
      if (step === 1 && trimmed === "*") any = true;
      for (let v = min; v <= max; v += step) values.add(v);
      continue;
    }

    if (rangeStr.includes("-")) {
      const bounds = rangeStr.split("-");
      if (bounds.length !== 2) return undefined;
      const start = parseAtom(bounds[0]!);
      let end = parseAtom(bounds[1]!);
      if (start === undefined || end === undefined) return undefined;
      if (mapSevenToZero && bounds[1] === "7") end = 7;
      if (start > end) return undefined;
      for (let v = start; v <= end; v += step) {
        values.add(mapSevenToZero && v === 7 ? 0 : v);
      }
      continue;
    }

    const single = parseAtom(rangeStr);
    if (single === undefined) return undefined;
    if (stepStr !== undefined) {
      for (let v = single; v <= max; v += step) {
        values.add(mapSevenToZero && v === 7 ? 0 : v);
      }
    } else {
      values.add(single);
    }
  }

  return values.size > 0 ? { any, values } : undefined;
}

/** Parse a standard 5-field cron expression (`min hour dom month dow`). */
export function parseCron(expr: string): ParsedCron | undefined {
  const parts = expr.trim().split(/\s+/);
  if (parts.length !== 5) return undefined;
  const minute = parseCronField(parts[0]!, 0, 59);
  const hour = parseCronField(parts[1]!, 0, 23);
  const dom = parseCronField(parts[2]!, 1, 31);
  const month = parseCronField(parts[3]!, 1, 12, MONTH_NAMES);
  const dow = parseCronField(parts[4]!, 0, 6, DOW_NAMES, true);
  if (!minute || !hour || !dom || !month || !dow) return undefined;
  return { minute, hour, dom, month, dow };
}

function daysInMonth(y: number, mo: number): number {
  return new Date(Date.UTC(y, mo, 0)).getUTCDate();
}

function weekdayOf(y: number, mo: number, d: number): number {
  return new Date(Date.UTC(y, mo - 1, d, 12, 0)).getUTCDay();
}

function firstAtOrAfter(sorted: readonly number[], target: number): number | undefined {
  for (const v of sorted) if (v >= target) return v;
  return undefined;
}

/** Next firing strictly after `after` for a 5-field cron expression in local timezone `TZ`. */
export function nextCronDue(expr: string, after = Date.now()): number | undefined {
  const cron = parseCron(expr);
  if (!cron) return undefined;
  const sortedMin = [...cron.minute.values].sort((a, b) => a - b);
  const sortedHour = [...cron.hour.values].sort((a, b) => a - b);

  const startMs = Math.floor(after / 60_000) * 60_000 + 60_000;
  const stamp = localStamp(startMs);
  let y = Number(stamp.slice(0, 4));
  let mo = Number(stamp.slice(5, 7));
  let d = Number(stamp.slice(8, 10));
  let h = Number(stamp.slice(11, 13));
  let mi = Number(stamp.slice(14, 16));
  const maxYear = y + 5;

  const advanceMonth = () => {
    mo += 1;
    if (mo > 12) { mo = 1; y += 1; }
    d = 1; h = 0; mi = 0;
  };
  const advanceDay = () => {
    d += 1;
    if (d > daysInMonth(y, mo)) advanceMonth();
    else { h = 0; mi = 0; }
  };

  while (y <= maxYear) {
    if (!cron.month.values.has(mo)) { advanceMonth(); continue; }
    if (d > daysInMonth(y, mo)) { advanceMonth(); continue; }
    const domMatch = cron.dom.values.has(d);
    const dowMatch = cron.dow.values.has(weekdayOf(y, mo, d));
    const dayOk = (!cron.dom.any && !cron.dow.any) ? (domMatch || dowMatch) : (domMatch && dowMatch);
    if (!dayOk) { advanceDay(); continue; }

    const hHit = firstAtOrAfter(sortedHour, h);
    if (hHit === undefined) { advanceDay(); continue; }
    if (hHit > h) { h = hHit; mi = 0; }

    const mHit = firstAtOrAfter(sortedMin, mi);
    if (mHit === undefined) {
      h += 1; mi = 0;
      if (h >= 24) advanceDay();
      continue;
    }

    const ts = wallTime(y, mo, d, h, mHit);
    if (ts > after) return ts;
    mi = mHit + 1;
    if (mi >= 60) {
      h += 1; mi = 0;
      if (h >= 24) advanceDay();
    }
  }
  return undefined;
}

function nextHourlyDue(j: ScheduleJobSpec, after: number): number | undefined {
  const rawStep = j.interval_hours ?? 1;
  if (typeof rawStep !== "number" || !Number.isFinite(rawStep) || rawStep < 1) return undefined;
  const stepHours = Math.floor(rawStep);

  let targetMin = 0;
  let anchorHour = 0;
  if (typeof j.minute === "number" && Number.isInteger(j.minute) && j.minute >= 0 && j.minute <= 59) {
    targetMin = j.minute;
  } else if (typeof j.at === "string" && j.at.trim()) {
    const at = j.at.trim();
    const minOnly = /^:([0-5]\d)$/.exec(at);
    const fullHm = /^([01]?\d|2[0-3]):([0-5]\d)$/.exec(at);
    if (minOnly) {
      targetMin = Number(minOnly[1]);
    } else if (fullHm) {
      anchorHour = Number(fullHm[1]) % stepHours;
      targetMin = Number(fullHm[2]);
    } else {
      return undefined;
    }
  }

  const stamp = localStamp(after);
  const y = Number(stamp.slice(0, 4));
  const mo = Number(stamp.slice(5, 7));
  const d = Number(stamp.slice(8, 10));
  const h = Number(stamp.slice(11, 13));
  const baseHourMs = wallTime(y, mo, d, h, 0);
  const maxSteps = stepHours * 48 + 48;

  for (let delta = 0; delta <= maxSteps; delta++) {
    const probe = localStamp(baseHourMs + delta * 3600_000);
    const hh = Number(probe.slice(11, 13));
    if (stepHours > 1 && (((hh - anchorHour) % stepHours) + stepHours) % stepHours !== 0) continue;
    const ts = parseLocal(`${probe.slice(0, 10)} ${String(hh).padStart(2, "0")}:${String(targetMin).padStart(2, "0")}`);
    if (ts && ts > after) return ts;
  }
  return undefined;
}

/** next firing strictly after `after`, in my timezone (supports 5-field `cron`, `every: "hour"` / `interval_hours`, and `day`/`week`/`month`) */
export function nextDue(j: ScheduleJobSpec, after = Date.now()): number | undefined {
  if (typeof j.cron === "string" && j.cron.trim()) {
    return nextCronDue(j.cron, after);
  }
  if (j.every === "hour" || (typeof j.interval_hours === "number" && j.interval_hours > 0)) {
    return nextHourlyDue(j, after);
  }
  if (!/^\d{1,2}:\d{2}$/.test(String(j.at ?? ""))) return undefined;
  for (let d = 0; d <= 62; d++) {
    const date = localStamp(after + d * 86400_000).slice(0, 10);
    const wd = new Date(`${date}T12:00:00Z`).getUTCDay(), md = Number(date.slice(8));
    if (j.every === "week" && wd !== Number(j.weekday ?? 0)) continue;
    if (j.every === "month" && md !== Number(j.day ?? 1)) continue;
    const t = parseLocal(`${date} ${j.at}`);
    if (t && t > after) return t;
  }
  return undefined;
}

/** S4: the latest due time of a job at or before `now`, starting from `due` (a period that already fell due) */
export function latestDue(j: ScheduleJobSpec, due: number, now: number): number {
  let latest = due;
  for (let i = 0; i < 5000; i++) {
    const n = nextDue(j, latest);
    if (!n || n > now) break;
    latest = n;
  }
  return latest;
}

/**
 * Where my scheduled things land: Feishu bot DM once Feishu has told us its chat id,
 * otherwise automatically fall back to the desktop main thread (`console:main`) so
 * morning reports and daily/weekly reviews always run out of the box without Feishu.
 */
export function ownerTurn(src: string): TurnContext {
  const dm = kvGet(OWNER_DM_KEY);
  return dm
    ? { channel: "feishu", lane: OWNER_LANE, surface: "feishu:dm", chat: dm, src }
    : { channel: "console", lane: CONSOLE_MAIN_LANE, surface: "console:chat", src };
}

export function addFollowup(o: { lane: string; turn: TurnContext; due: number; note: string; matterId?: number; by: "owner" | "agent"; runId?: string }) {
  const turn = { ...o.turn, msg_id: undefined };   // a reminder starts a new message, it doesn't quote the old one
  const r = run("INSERT INTO timers(kind, lane, turn_json, due_at, note, matter_id, created_by, run_id, ts) VALUES(?,?,?,?,?,?,?,?,?)",
    "followup", o.lane, JSON.stringify(turn), o.due, o.note, o.matterId ?? null, o.by, o.runId ?? null, Date.now());
  return Number(r.lastInsertRowid);
}

export const listFollowups = (lane?: string) =>
  all(`SELECT * FROM timers WHERE kind='followup' AND status='pending' ${lane ? "AND lane=?" : ""} ORDER BY due_at`, ...(lane ? [lane] : []));

export const cancelFollowup = (id: number) => run("UPDATE timers SET status='cancelled' WHERE id=? AND kind='followup' AND status='pending'", id).changes > 0;

/** code handlers for jobs (do: <name>); `event` and `morning` are built in */
export type JobHandler = (name: string, job: JobSpec) => Promise<void>;
/** builds a job's event text (e.g. the morning report's facts); registered by main to avoid import cycles */
export type EventText = (name: string, job: JobSpec) => string | undefined;
/** runs a job's `check` on the local node (W1d/W2: /node/v1/exec) */
export type CheckRunner = (cmd: string) => Promise<{ code: number; stdout: string; stderr: string }>;

export interface SchedulerHooks {
  /** start of every tick, before anything fires (a review past its deadline is filed before the morning report) */
  beforeTick?: () => void;
  /** an event job is going into its lane; the result is merged into the event's payload */
  opened?: (name: string, job: JobSpec, key: string) => Record<string, unknown> | undefined;
  /** an event job did not go out at all */
  notRun?: (name: string, job: JobSpec, due: number, why: string) => void;
}

export interface SchedulerOpts {
  onFire?: () => void;
  handlers?: Record<string, JobHandler>;
  texts?: Record<string, EventText>;
  hooks?: SchedulerHooks;
  check?: CheckRunner;
  /** whether a lane currently has an active run in memory (Dispatcher.activeRun); DB runs.status='running' is also checked */
  replying?: (lane: string) => boolean;
  /** wall-clock override for deterministic tests; defaults to Date.now */
  now?: () => number;
}

const enabledJobs = () => Object.fromEntries(Object.entries(jobsConf()).filter(([, j]) => j.enabled !== false));

export class Scheduler {
  #timer?: NodeJS.Timeout;
  #o: SchedulerOpts;
  #busy = new Set<string>();
  #synced = "";

  constructor(o: SchedulerOpts = {}) { this.#o = o; }
  start() { this.#timer = setInterval(() => this.tick(), TICK_MS); this.tick(); }
  stop() { clearInterval(this.#timer); }

  #now() { return this.#o.now?.() ?? Date.now(); }

  /** the hooks are bookkeeping: they must not stop a job, and a throw inside the interval would take the hub down */
  #hook<T>(what: string, f: () => T): T | undefined {
    try { return f(); } catch (e) { log("timer", `${what} hook failed`, { err: String((e as Error)?.message ?? e).slice(0, 300) }); return undefined; }
  }
  #notRun(name: string, j: JobSpec, due: number, why: string) { this.#hook("notRun", () => this.#o.hooks?.notRun?.(name, j, due, why)); }

  /** jobs.yaml → one pending `schedule` row per job; a changed spec gets a new due time; removed jobs are cancelled */
  syncJobs() {
    const jobs = enabledJobs();
    const sig = JSON.stringify(jobs);
    if (sig === this.#synced) return;
    this.#synced = sig;
    const now = this.#now();
    tx(() => {
      const rows = all("SELECT * FROM timers WHERE kind='schedule' AND status='pending'");
      for (const r of rows) {
        if (!jobs[r.job]) {
          run("UPDATE timers SET status='cancelled' WHERE id=?", r.id);
          run("DELETE FROM kv WHERE k=?", deferredKey(String(r.job)));
        }
      }
      for (const [name, j] of Object.entries(jobs)) {
        const spec = JSON.stringify(j);
        const cur = rows.find((r) => r.job === name);
        if (cur && cur.cron === spec) continue;
        run("DELETE FROM kv WHERE k=?", deferredKey(name));
        const due = nextDue(j, now);
        if (!due) { log("timer", "bad job spec, ignored", { job: name }); if (cur) run("UPDATE timers SET status='cancelled' WHERE id=?", cur.id); continue; }
        if (cur) run("UPDATE timers SET cron=?, due_at=? WHERE id=?", spec, due, cur.id);
        else run("INSERT INTO timers(kind, lane, cron, job, due_at, created_by, ts) VALUES(?,?,?,?,?,?,?)", "schedule", j.lane ?? OWNER_LANE, spec, name, due, "jobs.yaml", now);
      }
    });
    log("timer", "jobs synced", { jobs: Object.keys(jobs).length });
  }

  tick() {
    try { this.syncJobs(); } catch (e) { log("timer", "jobs.yaml sync failed", { err: String((e as Error)?.message ?? e) }); }
    this.#hook("beforeTick", () => this.#o.hooks?.beforeTick?.());
    const now = this.#now();
    const due = all("SELECT * FROM timers WHERE status='pending' AND due_at<=? ORDER BY due_at LIMIT 50", now);
    // §底4.3: events waiting out an upstream failure, and code jobs doing the same
    let fired = !!one("SELECT 1 FROM inbox WHERE status='received' AND not_before IS NOT NULL AND not_before<=? LIMIT 1", now);
    this.#retryJobs(now);
    for (const t of due) {
      if (t.kind === "schedule") { fired = this.#fireJob(t, now) || fired; continue; }
      this.#fireOneOff(t, now);
      fired = true;
    }
    if (fired) this.#o.onFire?.();
  }

  #fireOneOff(t: Record<string, any>, now: number) {
    tx(() => {
      if (t.kind === "task") {
        ingest(db(), { lane: t.lane ?? `task:${t.task_id}`, kind: "task", source: "timer", source_msg_id: `${t.id}:${t.due_at}`,
          payload: { ...JSON.parse(t.payload_json ?? "{}"), task_id: t.task_id, ts: now }, ts: now });
      } else {
        const late = now - t.due_at > 10 * 60_000 ? `（本该 ${localStamp(t.due_at).slice(5)} 提醒，主当时不在线，晚了）` : "";
        ingest(db(), { lane: t.lane, kind: "timer", source: "timer", source_msg_id: `${t.id}:${t.due_at}`,
          turn: t.turn_json ? JSON.parse(t.turn_json) : undefined,
          payload: { text: `【到点了：follow-up #${t.id}，${localStamp(t.ts).slice(5)} 设的${late}】${t.note}${t.matter_id ? `（事 #${t.matter_id}）` : ""}`, ts: now, quota: true }, ts: now });
      }
      run("UPDATE timers SET status='done', fired_at=? WHERE id=?", now, t.id);
    });
    log("timer", "fired", { id: t.id, kind: t.kind });
  }

  #last(name: string, o: Record<string, unknown>) { kvSet(`job.${name}.last`, JSON.stringify(o)); }

  /**
   * Inspect live activity on the target lane and owner main lanes (§触1.1 / #119):
   * - `busy`: any running run in memory (`replying`) or DB (`runs.status='running'`)
   * - `lastActive`: most recent owner turn (inbox/messages) or finished run across target + owner main lanes
   * - `targetLastActive`: most recent owner turn or finished run specifically on the target lane (for topic boundary hints)
   */
  #laneActivity(lane: string, now: number): { busy: boolean; lastActive: number; targetLastActive: number } {
    const lanes = [...new Set([lane, ...OWNER_LANES])];
    const qs = lanes.map(() => "?").join(",");
    const busy = (this.#o.replying ? lanes.some((l) => this.#o.replying!(l)) : false)
      || !!one(`SELECT 1 FROM runs WHERE status='running' AND lane IN (${qs}) LIMIT 1`, ...lanes);
    const lastInboxOwner = lastOwnerTs(db(), now);
    const lastOwnerMsg = Number(one(`SELECT MAX(ts) AS t FROM messages WHERE lane IN (${qs}) AND sender_kind='owner' AND ts<=?`, ...lanes, now)?.t ?? 0);
    const lastRunEnded = Number(one(`SELECT MAX(ended) AS t FROM runs WHERE lane IN (${qs}) AND status!='running' AND ended IS NOT NULL AND ended<=?`, ...lanes, now)?.t ?? 0);
    const lastActive = Math.max(lastInboxOwner, lastOwnerMsg, lastRunEnded);

    const targetInboxOwner = Number(one(
      `SELECT MAX(ts) AS t FROM inbox WHERE lane=? AND kind IN ('user','command') AND status!='dropped' AND ts<=?
         AND ((device_id IS NOT NULL AND device_id != '') OR json_extract(payload_json, '$.owner') = 1)`,
      lane, now,
    )?.t ?? 0);
    const targetOwnerMsg = Number(one("SELECT MAX(ts) AS t FROM messages WHERE lane=? AND sender_kind='owner' AND ts<=?", lane, now)?.t ?? 0);
    const targetRunEnded = Number(one("SELECT MAX(ended) AS t FROM runs WHERE lane=? AND status!='running' AND ended IS NOT NULL AND ended<=?", lane, now)?.t ?? 0);
    const targetLastActive = Math.max(targetInboxOwner, targetOwnerMsg, targetRunEnded);
    return { busy, lastActive, targetLastActive };
  }

  #fireJob(t: Record<string, any>, now: number): boolean {
    const j: JobSpec = JSON.parse(t.cron);
    const name = t.job as string;
    const rawDeferred = readDeferred(name);
    const deferred = rawDeferred && rawDeferred.deferred_until === t.due_at ? rawDeferred : undefined;
    if (rawDeferred && !deferred) run("DELETE FROM kv WHERE k=?", deferredKey(name));
    let origDue = deferred ? deferred.orig_due : Number(t.due_at);
    // S4: the hub was down / the Mac asleep. Only the latest period that fell due counts (older ones stay missed), and
    // it is caught up once — keyed to its own due time, so the same period never goes out twice — while it is fresh.
    let catchupAt = deferred?.catchup_at;
    if (!deferred && now - origDue > GRACE_MS) {
      const latest = latestDue(j, origDue, now);
      if (latest > origDue) log("timer", "job missed", { job: name, due: localStamp(origDue), later_period: localStamp(latest) });
      origDue = latest;
      if (now - origDue > GRACE_MS && now - origDue <= CATCHUP_MS) catchupAt = now;
      // a push that would only arrive inside the night quiet window (§触1.1) stays missed instead of waking him
      const talks = j.do === "event" || j.do === "morning" || !!this.#o.texts?.[j.do];
      if (catchupAt && talks && !isUrgentJob(j) && !inNightWindow(origDue) && inNightWindow(now)) catchupAt = undefined;
    }
    const catchupNote = catchupAt ? `【补发：本该 ${localStamp(origDue).slice(5, 16)} 发，当时不在线】` : undefined;
    const next = nextDue(j, Math.max(now, origDue));
    const pushCfg = gateConf().push;
    const quietMs = Math.max(0, pushCfg.quiet_minutes) * MIN;
    const maxDelayMs = Math.max(0, pushCfg.max_delay_minutes) * MIN;

    const advance = (outcome: string, more: Record<string, unknown> = {}, logExtra: Record<string, unknown> = {}) => {
      run("DELETE FROM kv WHERE k=?", deferredKey(name));
      run("UPDATE timers SET due_at=?, fired_at=? WHERE id=?", next ?? now + 86400_000, now, t.id);
      this.#last(name, { at: now, due: origDue, outcome, ...(catchupAt ? { catchup: true } : {}), ...more });
      log("timer", `job ${outcome}`, { job: name, next: next ? localStamp(next) : null, ...logExtra });
    };

    // Active quiet-window deferrals must not be falsely dropped as `missed` when total deferral exceeds GRACE_MS (15m).
    const base = catchupAt ?? origDue;
    const isMissed = deferred
      ? now - t.due_at > GRACE_MS && now > base + maxDelayMs + GRACE_MS
      : now - origDue > GRACE_MS && !catchupAt;
    if (isMissed) {
      advance("missed", deferred ? { orig_due: origDue, deferred_count: deferred.count } : {});
      this.#notRun(name, j, origDue, "主当时不在线，错过了");
      return false;
    }

    const texts = this.#o.texts ?? {}, h = this.#o.handlers?.[j.do];
    const isEvent = j.do === "event" || j.do === "morning" || !!texts[j.do];
    if (!isEvent && !h) { advance(`no handler for do: ${j.do}`); return false; }
    if (this.#busy.has(name) || (isEvent && one("SELECT 1 FROM inbox WHERE source='job' AND source_msg_id LIKE ? AND status IN ('received','processing')", `${name}:%`))) {
      advance("skipped");
      this.#notRun(name, j, origDue, "上一轮还没结束，这一轮跳过了");
      return false;
    }

    let topicHint: string | undefined;
    const eventExtra: Record<string, unknown> = {};
    const auditMore: Record<string, unknown> = {};

    if (isEvent && !isUrgentJob(j)) {
      const turn = ownerTurn(`job@${name}`);
      const lane = j.lane ?? turn.lane ?? CONSOLE_MAIN_LANE;
      const deadline = base + maxDelayMs;

      // Crossed into the night quiet window due to deferral (§触1.1): record clearly and skip this cycle.
      if (deferred && !inNightWindow(origDue) && inNightWindow(now)) {
        const reason = `因会话活跃推迟后已跨入夜间静默（${pushCfg.night.from}），本轮跳过`;
        advance(
          "deferred_night",
          { orig_due: origDue, deferred_count: deferred.count, reason },
          { lane, orig_due: localStamp(origDue), deferred_count: deferred.count, reason },
        );
        recordTraceAmbient({
          trace_id: `push:schedule:${name}:${origDue}`,
          category: "push",
          actor: "scheduler",
          stage: "quiet_defer",
          status: "blocked",
          summary: `定时任务「${name}」顺延后跨入夜间静默，本轮跳过`,
          blocker_reason: reason,
          action_hint: "settings:jobs",
          refs: [`job:${name}`],
          detail: { job: name, lane, deferred_count: deferred.count },
          ts: now,
        });
        this.#notRun(name, j, origDue, reason);
        return false;
      }

      const { busy, lastActive, targetLastActive } = this.#laneActivity(lane, now);
      const inQuietWait = busy || (quietMs > 0 && lastActive > 0 && now - lastActive < quietMs);
      let maxDelayReached = false;

      if (inQuietWait) {
        if (now < deadline) {
          const rawTarget = busy
            ? Math.max(now, lastActive) + Math.max(quietMs, TICK_MS)
            : lastActive + quietMs;
          const deferredUntil = Math.min(rawTarget, deadline);
          const count = (deferred?.count ?? 0) + 1;
          const hhmm = localStamp(deferredUntil).slice(11, 16);
          const reason = busy
            ? `因会话正在进行中，推迟至 ${hhmm} 触发`
            : `因会话刚活跃，推迟至 ${hhmm} 触发`;
          const state: DeferredState = {
            orig_due: origDue,
            deferred_until: deferredUntil,
            count,
            reason,
            lane,
            last_active: lastActive || now,
            ...(catchupAt ? { catchup_at: catchupAt } : {}),
          };
          kvSet(deferredKey(name), JSON.stringify(state));
          run("UPDATE timers SET due_at=? WHERE id=?", deferredUntil, t.id);
          this.#last(name, {
            at: now,
            due: origDue,
            orig_due: origDue,
            outcome: "deferred",
            deferred_until: deferredUntil,
            deferred_count: count,
            reason,
          });
          recordTraceAmbient({
            trace_id: `push:schedule:${name}:${origDue}`,
            category: "push",
            actor: "scheduler",
            stage: "quiet_defer",
            status: "queued",
            summary: `定时任务「${name}」静默窗顺延（第 ${count} 次）`,
            reason,
            blocker_reason: reason,
            action_hint: "settings:jobs",
            refs: [`job:${name}`],
            detail: { job: name, lane, busy, deferred_count: count, deferred_until: deferredUntil },
            ts: now,
          });
          log("timer", "job deferred", {
            job: name,
            lane,
            busy,
            orig_due: localStamp(origDue),
            deferred_until: localStamp(deferredUntil),
            deferred_count: count,
            reason,
          });
          return false;
        }
        // Reached max_delay_minutes ceiling:
        // - If a run is still actively executing on the lane, avoid colliding and close deterministically.
        // - If no run is currently executing, fire at the ceiling with a clear topic-switch boundary note so the job isn't lost.
        if (busy) {
          const reason = "已达最大推迟上限且会话仍在进行中，本轮跳过";
          advance(
            "deferred_expired",
            { orig_due: origDue, deferred_count: deferred?.count ?? 0, max_delay_reached: true, reason },
            { lane, orig_due: localStamp(origDue), deferred_count: deferred?.count ?? 0, reason },
          );
          recordTraceAmbient({
            trace_id: `push:schedule:${name}:${origDue}`,
            category: "push",
            actor: "scheduler",
            stage: "quiet_defer",
            status: "blocked",
            summary: `定时任务「${name}」达最大推迟上限仍活跃，本轮跳过`,
            blocker_reason: reason,
            action_hint: "settings:jobs",
            refs: [`job:${name}`],
            detail: { job: name, lane, deferred_count: deferred?.count ?? 0 },
            ts: now,
          });
          this.#notRun(name, j, origDue, reason);
          return false;
        }
        maxDelayReached = true;
      }

      const boundary = buildTopicBoundaryNote({ deferred, maxDelayReached, targetLastActive, now });
      if (boundary.note) topicHint = boundary.note;
      if (boundary.meta) eventExtra.topic_boundary = boundary.meta;
      if (deferred || maxDelayReached) {
        auditMore.orig_due = origDue;
        if (deferred) {
          auditMore.deferred_count = deferred.count;
          auditMore.deferred_ms = Math.max(0, now - origDue);
        }
        if (maxDelayReached) {
          auditMore.max_delay_reached = true;
          auditMore.reason = "已达最大推迟上限，按上限补发";
        }
      }
    }

    if (catchupNote) {
      topicHint = topicHint ? `${catchupNote}\n${topicHint}` : catchupNote;
      eventExtra.catchup = { orig_due: origDue };
      auditMore.catchup = true;
    }

    if (j.check) {
      advance("checking", auditMore);
      void this.#checkThenFire(name, j, origDue, next, eventExtra, topicHint, auditMore);
      return false;
    }
    if (!isEvent) {
      advance("started");
      this.#startHandler(name, j, h!, origDue, now, 0, retryDeadline(origDue, next, j.retry_hours), catchupAt ? { catchup: true } : {});
      return false;
    }
    const { outcome, ...more } = this.#tryEvent(name, j, `${name}:${origDue}`, now, j.quota ?? (j.do === "event"), eventExtra, topicHint);
    advance(outcome, { ...auditMore, ...more }, deferred ? { orig_due: localStamp(origDue), deferred_count: deferred.count } : {});
    if (deferred) {
      recordTraceAmbient({
        trace_id: `push:schedule:${name}:${origDue}`,
        category: "push",
        actor: "scheduler",
        stage: "deliver",
        status: outcome === "fired" || outcome === "no_news" ? "done" : "failed",
        summary: outcome === "fired"
          ? `定时任务「${name}」静默窗结束后已补发投递`
          : outcome === "no_news"
            ? `定时任务「${name}」无新动态，已静默跳过`
            : `定时任务「${name}」静默窗结束后未能触发（${outcome}）`,
        ...(outcome !== "fired" && outcome !== "no_news"
          ? { blocker_reason: whyNot(outcome), action_hint: "settings:jobs" }
          : { reason: outcome === "no_news" ? "无新动态，已静默跳过" : String(auditMore.reason ?? "静默窗口已满，已按话题边界补发") }),
        duration_ms: Math.max(0, now - origDue),
        refs: [`job:${name}`],
        ts: now,
      });
    }
    if (outcome !== "fired" && outcome !== "no_news") this.#notRun(name, j, origDue, whyNot(outcome));
    return outcome === "fired";
  }

  #failed(name: string, e: unknown): string {
    const err = errLine(e);
    log("timer", "job failed", { job: name, err });
    return err;
  }

  /** #putEvent with a throw (building the text, say) as the outcome `failed`: out of the tick it would take the hub down, and the jobs page has to show it */
  #tryEvent(name: string, j: ScheduleJobSpec, key: string, now: number, quota: boolean, extra: Record<string, unknown> = {}, topicHint?: string): { outcome: string; err?: string } {
    try { return { outcome: this.#putEvent(name, j, key, now, quota, extra, topicHint) }; }
    catch (e) { return { outcome: "failed", err: this.#failed(name, e) }; }
  }

  /** an event job's inbox row; returns the outcome */
  #putEvent(name: string, j: ScheduleJobSpec, key: string, now: number, quota: boolean, extra: Record<string, unknown> = {}, topicHint?: string): string {
    const texts = this.#o.texts ?? {};
    const rawText = texts[j.do] ? texts[j.do]!(name, j as JobSpec) : j.text;
    const turn = ownerTurn(`job@${name}`);
    if (!rawText) return "nothing to say";
    if (j.no_news !== false && isNoNews(rawText)) return "no_news";
    const handoff = getJobHandoff(name);
    const parts: string[] = [];
    if (topicHint) parts.push(topicHint);
    parts.push(rawText);
    if (handoff) parts.push(`【上次交接（${handoffKey(name)}）】\n${handoff}`);
    const text = parts.join("\n\n");
    const lane = j.lane ?? turn.lane ?? CONSOLE_MAIN_LANE;
    const opened = this.#hook("opened", () => this.#o.hooks?.opened?.(name, j as JobSpec, key));
    ingest(db(), {
      lane,
      kind: "timer",
      source: "job",
      source_msg_id: key,
      turn: { ...turn, lane },
      payload: {
        text,
        ts: now,
        job: name,
        quota,
        ...(j.no_news === true ? { no_news: true } : {}),
        ...(handoff ? { handoff } : {}),
        ...extra,
        ...opened,
      },
      ts: now,
    });
    return "fired";
  }

  async #checkThenFire(
    name: string,
    j: JobSpec,
    due: number,
    next: number | undefined,
    eventExtra: Record<string, unknown> = {},
    topicHint?: string,
    lastExtra: Record<string, unknown> = {},
  ) {
    this.#busy.add(name);
    let extra: Record<string, unknown>;
    try {
      const r = this.#o.check ? await this.#o.check(j.check!) : { code: -1, stdout: "", stderr: "本机节点没接上，check 没法跑" };
      if (r.code === 0 && !r.stdout.trim()) { this.#last(name, { at: this.#now(), due, ...lastExtra, outcome: "skipped_by_check" }); return; }
      if (r.code === 0) extra = { ...eventExtra, check: { out: r.stdout } };
      else {
        extra = { ...eventExtra, check: { broken: true, code: r.code, stderr: r.stderr.slice(0, CHECK_STDERR) } };
        void notify.admin(`**定时任务的 check 坏了**：${name}（退出码 ${r.code}）。这一轮照常跑了，把错误带进去了。`);
      }
    } catch (e) {
      extra = { ...eventExtra, check: { broken: true, code: -1, stderr: String((e as Error)?.message ?? e).slice(0, CHECK_STDERR) } };
      void notify.admin(`**定时任务的 check 坏了**：${name}（没跑起来）。这一轮照常跑了。`);
    } finally { this.#busy.delete(name); }
    const h = this.#o.handlers?.[j.do];
    if (h && !(j.do === "event" || j.do === "morning" || this.#o.texts?.[j.do])) {
      this.#startHandler(name, j, h, due, this.#now(), 0, retryDeadline(due, next, j.retry_hours), lastExtra.catchup ? { catchup: true } : {});
      return;
    }
    const now = this.#now();
    const r = this.#tryEvent(name, j, `${name}:${due}`, now, j.quota ?? (j.do === "event"), extra, topicHint);
    this.#last(name, { at: now, due, ...lastExtra, ...r });
    if (r.outcome === "fired") this.#o.onFire?.();
    else if (r.outcome !== "no_news") this.#notRun(name, j, due, whyNot(r.outcome));
  }

  #startHandler(name: string, j: JobSpec, h: JobHandler, due: number, at: number, tries: number, deadline: number, mark: Record<string, unknown> = {}) {
    this.#busy.add(name);
    const last = (o: Record<string, unknown>) => this.#last(name, { at, due, ...mark, ...o });
    void h(name, j)
      .then(() => { run("DELETE FROM kv WHERE k=?", `job.${name}.retry`); last({ outcome: "done", ended: Date.now() }); })
      .catch((e) => {
        const f = classifyUpstream(String(e?.message ?? e)), err = this.#failed(name, e);
        run("DELETE FROM kv WHERE k=?", `job.${name}.retry`);
        if (!f) return last({ outcome: "failed", err });
        const n = tries + 1, again = nextAttempt(f, n, deadline);
        if (again) { kvSet(`job.${name}.retry`, JSON.stringify({ at: again, due, n, deadline })); return last({ outcome: `retrying (${n})` }); }
        last({ outcome: "gave_up", err });   // not "failed": this notice is the one alert, Sentinel needn't repeat it
        void notify.admin(`**定时任务没跑成**：${name}（${localStamp(due).slice(5, 16)}）试了 ${n} 次，到 ${localStamp(deadline).slice(5, 16)} 还不行，这一轮放弃，不再补。\n${failureText(f, err, (ms) => localStamp(ms).slice(5, 16))}`);
      })
      .finally(() => this.#busy.delete(name));
  }

  /** code jobs that failed on the upstream (§底4.3); the plan lives in kv so a restart doesn't lose it */
  #retryJobs(now: number) {
    for (const r of all("SELECT k, v FROM kv WHERE k LIKE 'job.%.retry'")) {
      const name = String(r.k).slice(4, -6), v = JSON.parse(r.v), j = jobsConf()[name], h = j && this.#o.handlers?.[j.do];
      if (!h) { run("DELETE FROM kv WHERE k=?", r.k); continue; }
      if (v.at <= now && !this.#busy.has(name)) this.#startHandler(name, j, h, v.due, now, v.n, v.deadline);
    }
  }

  /**
   * Run a job now (my command), regardless of its schedule. Recorded like a scheduled firing: the caller was already
   * answered "queued", so a failure shows on the jobs page and in the admin outlet or nowhere.
   */
  async runNow(name: string): Promise<string> {
    const j = jobsConf()[name];
    if (!j) return `没有这个定时任务：${name}`;
    const h = this.#o.handlers?.[j.do];
    if (h && this.#busy.has(name)) return `${name} 正在跑`;
    const at = Date.now();
    const last = (o: Record<string, unknown>) => this.#last(name, { at, ...o });
    let r: { outcome: string; err?: string };
    if (h) {
      this.#busy.add(name);
      last({ outcome: "started" });
      try { await h(name, j); r = { outcome: "done" }; }
      catch (e) { r = { outcome: "failed", err: this.#failed(name, e) }; }
      finally { this.#busy.delete(name); }
    } else if (j.do === "event" || j.do === "morning" || this.#o.texts?.[j.do]) {
      r = this.#tryEvent(name, j, `${name}:manual:${at}`, at, false);
    } else r = { outcome: "failed", err: this.#failed(name, `no handler for do: ${j.do}`) };

    if (r.outcome === "failed") {
      // `told`: Sentinel counts this notice as its alert. No error text here, it can quote what only I may see (§读5.1)
      last({ ...r, ended: Date.now(), told: at });
      void notify.admin(`**定时任务没跑成**：${name}（手动跑的）。原因看「它自己 › 定时」。`);
      return `${name} 没跑成：${r.err}`;
    }
    last({ ...r, ended: Date.now() });
    if (r.outcome === "done") return `${name} 跑完了`;
    if (r.outcome === "no_news") return "无新动态，已静默跳过";
    if (r.outcome !== "fired") return "没有可发的内容，或者还不知道私聊会话";
    this.#o.onFire?.();
    return `${name} 已投进会话`;
  }
}
