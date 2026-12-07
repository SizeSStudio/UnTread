// 它自己's read-mostly routes (W5b; protocol/api/itself.ts, §触6.9 P5): usage, runs and the request trace, the status
// overview, sources, jobs, dream's numbers, the weekly 体检 numbers, memory (agent-home), models, groups. Each is
// computed on read; the few writes here (run a source / job now, undo a memory commit) go through client_ops.
// The caller is already a client device or the CLI, i.e. me (authz.ts). Nothing here returns a secret value: models
// and sources name a key and say whether it is set, never what it holds. Free text from runs, outbox and Sentinel is
// redacted on the way out, like views.ts; page and diff text is mine (agent-home) and goes out as data.
import { existsSync, readFileSync, realpathSync, statSync } from "node:fs";
import type { z } from "zod";
import * as P from "../../../protocol/api/itself.ts";
import {
  FeishuQrStartReq, HealthQuery, MemoryKbQueryQuery, MemoryLogQuery, MemoryPageQuery, MemoryPagesQuery, MemoryRollbackReq, MemorySearchQuery, ModelProbeReq, RunsQuery, UsageQuery,
  DreamRes as DreamResSchema,
} from "../../../protocol/api/itself.ts";
import { KbCapability, KbQueryRes, type KbQueryReq } from "../../../protocol/node/kb.ts";
import type { KbNodeTransport } from "../tools/registry.ts";
import { feishuAuthFlows } from "../channels/feishu/auth-flow.ts";
import { probeModelEndpoint } from "../models-probe.ts";
import type { Req } from "../../../protocol/frames.ts";
import { putBlob } from "../blobs.ts";
import { alertLines, cached, dreamConf, executorsConf, gateConf, groupsConf, harnessConf, sourcesConf, TIERS, type Activation, type ModelsConf } from "../config/load.ts";
import { getCachedAgyDetection, refreshAgyDetection, type AgyDetection } from "../runner/agy-acp.ts";
import { readConfigFile } from "../config/write.ts";
import type { Db, Row } from "../db/db.ts";
import { home, type Home } from "../home.ts";
import { inspectStorage, pruneStorage } from "../storage.ts";
import { HEALTH_METRICS, metricsWindow } from "../improve/metrics.ts";
import { log } from "../log.ts";
import { git, repoQueue } from "../memory/repo.ts";
import { safePath } from "../memory/pages.ts";
import { syncPages, visibilityOf } from "../memory/wiki.ts";
import { usedToday } from "../push/queue.ts";
import { secret } from "../secrets.ts";
import { everyMs } from "../sources/index.ts";
import { localMidnight, localStamp } from "../time.ts";
import { redact } from "../tools/redact.ts";
import type { Caller } from "./authz.ts";
import { withOp, withOpAsync, type Out } from "./ops.ts";
import { headSeq, itemView, runView } from "./views.ts";

// the protocol exports most of these as schemas only; the answer types, here rather than as additions to protocol/
type I<K extends keyof typeof P> = (typeof P)[K] extends z.ZodType ? z.infer<(typeof P)[K]> : never;
type UsageRes = I<"UsageRes">; type RunsRes = I<"RunsRes">; type RunRes = I<"RunRes">; type RunRequestsRes = I<"RunRequestsRes">;
type OverviewRes = I<"OverviewRes">; type SourcesRes = I<"SourcesRes">; type RunNowRes = I<"RunNowRes">; type JobsRes = I<"JobsRes">;
type DreamRes = I<"DreamRes">; type HealthRes = I<"HealthRes">; type GroupsRes = I<"GroupsRes">; type ModelsRes = I<"ModelsRes">;
type MemoryLogRes = I<"MemoryLogRes">; type MemoryPage = I<"MemoryPage">; type MemoryPagesRes = I<"MemoryPagesRes">;
type MemoryPageRes = I<"MemoryPageRes">; type MemorySearchRes = I<"MemorySearchRes">; type MemoryCommitRes = I<"MemoryCommitRes">;
type MemoryRollbackRes = I<"MemoryRollbackRes">; type MemoryKbStatusRes = I<"MemoryKbStatusRes">;

export interface StatusDeps {
  db: Db;
  blobs: string;
  /** poll a source now (sources/index.ts runSourceNow); missing: run-now answers queued:false */
  runSource?: (id: string) => boolean | Promise<boolean>;
  /** start a jobs.yaml job now; missing: queued:false */
  runJob?: (name: string) => boolean | Promise<boolean>;
  /** agent-home; default home().agentHome */
  memoryDir?: () => string;
  /** home directory layout for storage inspection & safe cache pruning; default home() */
  home?: () => Home;
  /** KB transport (local read-only kb.sqlite + remote node fallback) for /api/v1/memory/kb-status and kb-query */
  kbNodes?: KbNodeTransport;
  /** one line per channel plugin / relay, from whoever owns them (main.ts) */
  channelHealth?: () => { name: string; ok: boolean; detail: string | null; at: number | null }[];
  now?: () => number;
}

type H = (req: Req, c: Caller, m: RegExpExecArray) => Out | Promise<Out>;
const DAY = 86400_000;
const RUNS_PAGE = 100, LOG_PAGE = 50, PAGES_MAX = 500, HITS_MAX = 50;
/** a frame is at most 1 MiB after Noise reassembly (02); bigger text goes out cut, bigger diffs as a blob */
const PAGE_CHARS = 400_000, DIFF_INLINE = 256 * 1024;
const SHA = /^[0-9a-f]{7,64}$/;

const bad = (error: string, status = 400): Out => ({ status, body: { error } });
const ok = (body: unknown): Out => ({ status: 200, body });
function parse<T extends z.ZodType>(s: T, v: unknown): z.infer<T> | undefined {
  const r = s.safeParse(v ?? {});
  return r.success ? r.data : undefined;
}
const json = (v: unknown): unknown => {
  if (typeof v !== "string" || !v) return null;
  try { return JSON.parse(v); } catch { return null; }
};
const red = (v: unknown): string | null => (v === null || v === undefined ? null : redact(String(v)));
const isObj = (v: unknown): v is Record<string, any> => !!v && typeof v === "object" && !Array.isArray(v);
/** a config file that doesn't parse shouldn't take the status page down with it */
function safe<T>(f: () => T, d: T): T { try { return f(); } catch { return d; } }
const models = (): ModelsConf | undefined => safe(() => { const m = cached("models.yaml"); return isObj(m) ? (m as ModelsConf) : undefined; }, undefined);
const dailyBudget = (): number | null => safe(() => alertLines().daily_cost ?? null, null);
/** scheme + host only: a base_url may carry a path or query token */
const maskUrl = (u: unknown): string | null => { try { return new URL(String(u)).origin; } catch { return null; } };

// ───────── usage ─────────

type Sum = UsageRes["by_source"][string];
const zero = (): Sum => ({ calls: 0, input_tokens: 0, output_tokens: 0, cache_read: 0, cost: 0, unpriced: 0 });
function add(s: Sum, r: Row) {
  s.calls++;
  s.input_tokens += Number(r.input_tokens ?? 0);
  s.output_tokens += Number(r.output_tokens ?? 0);
  s.cache_read += Number(r.cache_read ?? 0);
  // a node agent on its own subscription often can't say what a call cost: counted apart, not as $0
  if (r.cost === null || r.cost === undefined) s.unpriced++; else s.cost += Number(r.cost);
}
const into = (m: Record<string, Sum>, k: string, r: Row) => add(m[k] ??= zero(), r);

function usage(db: Db, days: number, now: number): UsageRes {
  const today = localMidnight(now);
  const from = localMidnight(today - (days - 1) * DAY + 12 * 3600_000);
  // grouped in JS: the local day needs my timezone, which SQLite doesn't know
  const rows = db.all<Row>("SELECT ts, source, device_id, tier, model, requester_id, input_tokens, output_tokens, cache_read, cost FROM usage WHERE ts >= ?", from);
  const byDay = new Map<string, Sum & { date: string; tier: string | null }>();
  const by_source: Record<string, Sum> = {}, by_model: Record<string, Sum> = {}, by_requester: Record<string, Sum> = {}, by_device: Record<string, Sum> = {};
  let todayCost = 0;
  for (const r of rows) {
    const date = localStamp(Number(r.ts)).slice(0, 10), tier = r.tier == null ? null : String(r.tier);
    const k = `${date}\0${tier ?? ""}`;
    let d = byDay.get(k);
    if (!d) byDay.set(k, d = { ...zero(), date, tier });
    add(d, r);
    into(by_source, String(r.source ?? "proxy"), r);
    into(by_model, String(r.model ?? "?"), r);
    into(by_requester, String(r.requester_id ?? "?"), r);
    into(by_device, String(r.device_id ?? "hub"), r);
    if (Number(r.ts) >= today && r.cost != null) todayCost += Number(r.cost);
  }
  const quotas: Record<string, unknown> = {};
  for (const n of db.all<Row>("SELECT device_id, quota_json FROM nodes")) { const q = json(n.quota_json); if (q) quotas[String(n.device_id)] = q; }
  return {
    days: [...byDay.values()].sort((a, b) => a.date.localeCompare(b.date) || String(a.tier).localeCompare(String(b.tier))),
    by_source, by_model, by_requester, by_device,
    today: { cost: todayCost, budget: dailyBudget() },
    quotas,
  };
}

// ───────── runs and the request trace ─────────

const RUN_CURSOR = /^(\d{1,15})\.([A-Za-z0-9_:-]{1,80})$/;

function runs(db: Db, lane: string | undefined, before: string | undefined): Out {
  let cur: [number, string] = [Number.MAX_SAFE_INTEGER, "~"];
  if (before !== undefined) {
    const m = RUN_CURSOR.exec(before);
    if (!m) return bad("before is a cursor from next_before");
    cur = [Number(m[1]), m[2]!];
  }
  return db.tx(() => {
    const where = ["(COALESCE(started, 0), id) < (?, ?)"], args: (string | number)[] = [cur[0], cur[1]];
    if (lane) { where.push("lane = ?"); args.push(lane); }
    const rows = db.all<Row>(`SELECT * FROM runs WHERE ${where.join(" AND ")} ORDER BY COALESCE(started, 0) DESC, id DESC LIMIT ?`, ...args, RUNS_PAGE + 1);
    const page = rows.slice(0, RUNS_PAGE), last = page[page.length - 1];
    const body: RunsRes = {
      seq: headSeq(db), runs: page.map((r) => runView(r, db)),
      next_before: rows.length > RUNS_PAGE && last ? `${Number(last.started ?? 0)}.${String(last.id)}` : null,
    };
    return ok(body);
  });
}

function oneRun(db: Db, blobs: string, id: string): Out {
  return db.tx(() => {
    const r = db.one<Row>("SELECT * FROM runs WHERE id = ?", id);
    if (!r) return bad("no such run", 404);
    const body: RunRes = { seq: headSeq(db), run: runView(r, db), items: db.all<Row>("SELECT * FROM run_items WHERE run_id = ? ORDER BY id", id).map((i) => itemView(db, blobs, i)) };
    return ok(body);
  });
}

/** {model, tuning: {<file>: <ver>}} → {model, <file>: <ver>}; other nested objects as <key>.<sub> */
function flatVersions(v: unknown): Record<string, string> {
  const out: Record<string, string> = {};
  if (!isObj(v)) return out;
  for (const [k, x] of Object.entries(v)) {
    if (isObj(x)) { for (const [s, y] of Object.entries(x)) if (y != null && typeof y !== "object") out[k === "tuning" ? s : `${k}.${s}`] = String(y); }
    else if (x != null && typeof x !== "object") out[k] = String(x);
  }
  return out;
}

function runRequests(db: Db, id: string): Out {
  const r = db.one<Row>("SELECT versions_json FROM runs WHERE id = ?", id);
  if (!r) return bad("no such run", 404);
  const versions = flatVersions(json(r.versions_json));
  // sub-calls carry the run id as a prefix (<run>_<n>, improve's replays), so they count as this run's requests
  const sub = `${id.replace(/[\\%_]/g, (c) => `\\${c}`)}\\_%`;
  const used = db.all<Row>(`SELECT u.*, q.body_ref AS q_ref FROM usage u LEFT JOIN requests q ON q.usage_id = u.id
    WHERE u.run_id = ? OR u.run_id LIKE ? ESCAPE '\\' ORDER BY u.ts, u.id`, id, sub);
  const orphans = db.all<Row>(`SELECT * FROM requests WHERE (run_id = ? OR run_id LIKE ? ESCAPE '\\')
    AND (usage_id IS NULL OR usage_id NOT IN (SELECT id FROM usage)) ORDER BY ts, id`, id, sub);
  const num = (v: unknown) => (v === null || v === undefined ? null : Number(v));
  const body: RunRequestsRes = {
    requests: [
      ...used.map((u) => ({
        id: String(u.id), ts: Number(u.ts), run_id: u.run_id == null ? null : String(u.run_id), tier: u.tier == null ? null : String(u.tier),
        model: u.model == null ? null : String(u.model), input_tokens: num(u.input_tokens), output_tokens: num(u.output_tokens),
        cache_read: num(u.cache_read), cache_write: num(u.cache_write), cost: num(u.cost), status: num(u.status), ms: num(u.ms),
        versions, body_ref: u.q_ref == null ? null : String(u.q_ref),
      })),
      ...orphans.map((q) => ({
        id: `req:${q.id}`, ts: Number(q.ts), run_id: q.run_id == null ? null : String(q.run_id), tier: q.tier == null ? null : String(q.tier),
        model: q.model == null ? null : String(q.model), input_tokens: null, output_tokens: null, cache_read: null, cache_write: null,
        cost: null, status: null, ms: null, versions, body_ref: String(q.body_ref),
      })),
    ].sort((a, b) => a.ts - b.ts),
  };
  return ok(body);
}

// ───────── overview ─────────

const lastCommit = async (dir: string, ...paths: string[]): Promise<{ sha: string; at: number; subject: string } | null> => {
  if (!existsSync(`${dir}/.git`)) return null;
  try {
    const out = (await git(dir, "log", "-1", "--format=%H%x1f%at%x1f%s", ...(paths.length ? ["--", ...paths] : []))).trim();
    if (!out) return null;
    const [sha = "", at = "0", subject = ""] = out.split("\x1f");
    return { sha, at: Number(at) * 1000, subject };
  } catch { return null; }
};

const UNDELIVERED = "('failed','unknown','unrouted','expired')";

async function overview(d: StatusDeps, now: number): Promise<OverviewRes> {
  const { db } = d;
  const today = localMidnight(now);
  const health: OverviewRes["health"] = [...safe(() => d.channelHealth?.() ?? [], [])];
  for (const s of safe(() => sourcesConf().sources, [])) {
    if (s.enabled === false) continue;
    const st = json(db.kvGet(`source.${s.id}.last`)) as { at?: number; ok?: boolean; err?: string } | null;
    health.push({ name: `source:${s.id}`, ok: st?.ok !== false, detail: st?.err ? redact(st.err) : null, at: st?.at ?? null });
  }
  const stuck = Number(db.one<{ n: number }>("SELECT COUNT(*) n FROM inbox WHERE status = 'failed' AND ts >= ?", now - DAY)?.n ?? 0);
  health.push({ name: "inbox", ok: stuck === 0, detail: stuck ? `24 小时内 ${stuck} 条没处理成` : null, at: null });
  const bad24 = Number(db.one<{ n: number }>(`SELECT COUNT(*) n FROM outbox WHERE status IN ${UNDELIVERED} AND ts >= ?`, now - DAY)?.n ?? 0);
  health.push({ name: "outbox", ok: bad24 === 0, detail: bad24 ? `24 小时内 ${bad24} 条没发出去` : null, at: null });
  const sLast = Number(db.kvGet("sentinel.last") ?? 0);
  // Sentinel ticks every 5 minutes; three missed ticks means it isn't running
  health.push({ name: "sentinel", ok: sLast > 0 && now - sLast < 15 * 60_000, detail: sLast ? null : "还没巡检过", at: sLast || null });

  const findings = json(db.kvGet("sentinel.findings"));
  const alerts: OverviewRes["alerts"] = (Array.isArray(findings) ? findings : [])
    .filter(isObj).map((f) => ({ ts: Number(f.since ?? 0), kind: String(f.key ?? "?"), text: redact(String(f.text ?? "")) }));

  const undelivered = db.all<Row>(`SELECT id, ts, target_json, error, approval_id FROM outbox WHERE status IN ${UNDELIVERED} AND ts >= ? ORDER BY id DESC LIMIT 50`, now - 7 * DAY)
    .map((o) => {
      const t = json(o.target_json) as Record<string, unknown> | null;
      const to = t ? [t.surface, t.chat_id].filter((x) => typeof x === "string").join(" ") || null : null;
      return { id: String(o.id), ts: Number(o.ts ?? 0), to, error: red(o.error), approval_id: o.approval_id == null ? null : String(o.approval_id) };
    });

  const usedT = db.one<{ c: number | null; n: number }>("SELECT SUM(cost) c, COUNT(*) n FROM usage WHERE ts >= ?", today);
  const mem = d.memoryDir?.() ?? safe(() => home().agentHome, "");
  return {
    seq: headSeq(db),
    today: {
      cost: Number(usedT?.c ?? 0), budget: dailyBudget(), calls: Number(usedT?.n ?? 0),
      approvals_pending: Number(db.one<{ n: number }>("SELECT COUNT(*) n FROM approvals WHERE status = 'pending'")?.n ?? 0),
      proactive: usedToday(db, now), proactive_cap: safe(() => gateConf().proactive_daily_cap, null),
    },
    running: {
      runs: Number(db.one<{ n: number }>("SELECT COUNT(*) n FROM runs WHERE status = 'running'")?.n ?? 0),
      tasks: Number(db.one<{ n: number }>("SELECT COUNT(*) n FROM tasks WHERE status IN ('running','waiting','waiting_node')")?.n ?? 0),
    },
    health, undelivered, alerts,
    memory: { pages: Number(db.one<{ n: number }>("SELECT COUNT(*) n FROM pages")?.n ?? 0), last_commit: mem ? await lastCommit(mem) : null },
  };
}

// ───────── sources, jobs, dream ─────────

function sources(db: Db, now: number): SourcesRes {
  return {
    sources: safe(() => sourcesConf().sources, []).map((s) => {
      const last = json(db.kvGet(`source.${s.id}.last`)) as { at: number; ok: boolean; n: number; err?: string } | null;
      const enabled = s.enabled !== false;
      return {
        id: s.id, kind: s.kind, title: typeof s.title === "string" ? s.title : null, enabled, every: s.every ?? "30m",
        last: last && typeof last.at === "number"
          ? { at: last.at, ok: last.ok !== false, n: Number(last.n ?? 0), ...(last.err ? { err: redact(String(last.err)) } : {}) } : null,
        next: enabled ? Math.max(now, (last?.at ?? 0) + everyMs(s.every)) : null,
        // names only (§底3.6): which of the keys it reads from secrets.env aren't set
        missing: (Array.isArray(s.env) ? s.env : []).filter((n): n is string => typeof n === "string" && !secret(n)),
      };
    }),
  };
}

/** outcomes (timers/schedule.ts #last) that mean this round didn't do its work; skipped_by_check is "nothing to do" ※ */
const FAILING = new Set(["failed", "gave_up", "missed", "skipped"]);
const WEEKDAY = ["日", "一", "二", "三", "四", "五", "六"];
function whenOf(j: Record<string, any>): string | null {
  if (typeof j.at !== "string") return null;
  if (j.every === "week") return `每周${WEEKDAY[Number(j.weekday ?? 1) % 7]} ${j.at}`;
  if (j.every === "month") return `每月 ${Number(j.day ?? 1)} 日 ${j.at}`;
  return `每天 ${j.at}`;
}
// jobs.yaml as written, disabled lines included (jobsConf() drops them; the page lists them greyed out)
const allJobs = (): Record<string, Record<string, any>> => safe(() => {
  const j = cached("jobs.yaml");
  return isObj(j) ? Object.fromEntries(Object.entries(j).filter(([, v]) => isObj(v))) as Record<string, Record<string, any>> : {};
}, {});

function jobs(db: Db): JobsRes {
  return {
    jobs: Object.entries(allJobs()).map(([name, j]) => {
      const enabled = j.enabled !== false;
      const t = db.one<{ due_at: number }>("SELECT due_at FROM timers WHERE kind = 'schedule' AND job = ? AND status = 'pending' ORDER BY due_at LIMIT 1", name);
      const l = json(db.kvGet(`job.${name}.last`)) as { at?: number; outcome?: string; err?: unknown } | null;
      const last = l && typeof l.at === "number"
        ? { at: l.at, outcome: String(l.outcome ?? "?"), ...(l.err ? { err: redact(String(l.err)) } : {}) } : null;
      return { name, when: whenOf(j), enabled, next: enabled && t ? Number(t.due_at) : null, last, failing: !!last && FAILING.has(last.outcome) };
    }),
  };
}

/** dream's port records its last night as kv dream.last in DreamRes.last's shape ※; anything else reads as null */
function dream(db: Db): DreamRes {
  const limits = safe(() => dreamConf(), { max_delete: 0, max_add: 0, archive_days: 0 });
  const last = DreamResSchema.shape.last.safeParse(json(db.kvGet("dream.last")));
  return { limits, last: last.success ? last.data : null };
}

// ───────── health (体检) ─────────

function health(db: Db, weeks: number, now: number): HealthRes {
  // weeks start on Monday 00:00 local; the current week is partial
  const dow = (ms: number) => (new Date(`${localStamp(ms).slice(0, 10)}T00:00:00Z`).getUTCDay() + 6) % 7;
  const today = localMidnight(now);
  const thisWeek = localMidnight(today - dow(today) * DAY + 12 * 3600_000);
  const out: HealthRes["weeks"] = [];
  for (let k = weeks - 1; k >= 0; k--) {
    const from = localMidnight(thisWeek - k * 7 * DAY + 12 * 3600_000);
    const to = k === 0 ? now : localMidnight(thisWeek - (k - 1) * 7 * DAY + 12 * 3600_000);
    const m = metricsWindow(db, from, to);
    out.push({ week: localStamp(from).slice(0, 10), values: Object.fromEntries(HEALTH_METRICS.map((x) => [x.key, x.of(m)])) });
  }
  return { metrics: HEALTH_METRICS.map(({ key, label, better }) => ({ key, label, better })), weeks: out };
}

// ───────── memory (agent-home) ─────────

/** commit subjects say who through "(via <source>)" (config/write.ts, memory writes) */
const byOf = (subject: string) => /\(via ([\w@:.-]{1,40})\)/.exec(subject)?.[1] ?? null;

async function memoryLog(dir: string, before: string | undefined): Promise<MemoryLogRes> {
  if (!existsSync(`${dir}/.git`)) return { commits: [], next_before: null };
  let out = "";
  try {
    out = await git(dir, "-c", "core.quotepath=false", "log", "-n", String(LOG_PAGE + 1), "--name-only", "--format=%x1e%H%x1f%at%x1f%s", ...(before ? [`${before}^`] : []), "--");
  } catch { return { commits: [], next_before: null }; }   // an empty repo, or `before` was the first commit
  const commits = out.split("\x1e").map((c) => c.trim()).filter(Boolean).map((c) => {
    const [head = "", ...files] = c.split("\n");
    const [sha = "", at = "0", subject = ""] = head.split("\x1f");
    return { sha, at: Number(at) * 1000, subject, files: files.map((f) => f.trim()).filter(Boolean), by: byOf(subject) };
  });
  const page = commits.slice(0, LOG_PAGE);
  return { commits: page, next_before: commits.length > LOG_PAGE ? page[page.length - 1]!.sha : null };
}

/** the file behind a page path, refusing anything that resolves outside agent-home (../, symlinks) */
function pageFile(dir: string, rel: string): string | null {
  let f: string;
  try { f = safePath(rel, "owner"); } catch { return null; }
  if (!existsSync(f)) return f;
  const root = realpathSync(dir), real = realpathSync(f);
  return real.startsWith(`${root}/`) ? real : null;
}
const pageOf = (db: Db, rel: string): MemoryPage | undefined => {
  const r = db.one<Row>("SELECT * FROM pages WHERE path = ?", rel);
  return r ? { path: String(r.path), title: r.title == null ? null : String(r.title), summary: r.summary == null ? null : String(r.summary), visibility: r.visibility == null ? null : String(r.visibility), mtime: r.mtime == null ? null : Number(r.mtime), bytes: r.bytes == null ? null : Number(r.bytes) } : undefined;
};
/** pages / pages_fts follow the files by mtime; refresh before a read so a page written a moment ago shows */
const refresh = () => { try { syncPages(); } catch (e) { log("api", "page sync failed", { err: String((e as Error)?.message ?? e).slice(0, 200) }); } };

function memorySearch(db: Db, q: string): MemorySearchRes {
  // same split as wiki.ts searchWiki: trigram FTS for terms of 3+ characters, LIKE for shorter ones
  const terms = q.split(/\s+/).filter(Boolean);
  const long = terms.filter((t) => [...t].length >= 3), short = terms.filter((t) => [...t].length < 3);
  const where: string[] = [], args: string[] = [];
  if (long.length) { where.push("pages_fts MATCH ?"); args.push(long.map((t) => `"${t.replace(/"/g, '""')}"`).join(" AND ")); }
  for (const t of short) { where.push("(body LIKE ? ESCAPE '\\' OR title LIKE ? ESCAPE '\\')"); const p = `%${t.replace(/[\\%_]/g, (c) => `\\${c}`)}%`; args.push(p, p); }
  if (!where.length) return { hits: [] };
  const rows = db.all<Row>(`SELECT path, title, snippet(pages_fts, 2, '', '', '…', 16) AS snip, body FROM pages_fts WHERE ${where.join(" AND ")}
    ${long.length ? "ORDER BY rank" : "ORDER BY path"} LIMIT ?`, ...args, HITS_MAX);
  return {
    hits: rows.map((r) => {
      let snippet = String(r.snip ?? "");
      if (!long.length) {   // snippet() needs a MATCH; for LIKE-only queries take the first line that has a term
        const low = short.map((t) => t.toLowerCase());
        snippet = String(r.body ?? "").split("\n").find((l) => low.some((t) => l.toLowerCase().includes(t)))?.trim().slice(0, 200) ?? "";
      }
      return { path: String(r.path), title: r.title == null ? null : String(r.title), snippet };
    }),
  };
}

async function memoryCommit(dir: string, blobs: string, sha: string): Promise<Out> {
  if (!SHA.test(sha)) return bad("not a commit sha");
  if (!existsSync(`${dir}/.git`)) return bad("no such commit", 404);
  let head: string, diff: string;
  try {
    head = (await git(dir, "show", "-s", "--format=%H%x1f%at%x1f%s", `${sha}^{commit}`, "--")).trim();
    diff = await git(dir, "-c", "core.quotepath=false", "show", "--format=", "--no-color", "--no-ext-diff", `${sha}^{commit}`, "--");
  } catch { return bad("no such commit", 404); }
  const [full = "", at = "0", subject = ""] = head.split("\x1f");
  const big = Buffer.byteLength(diff) > DIFF_INLINE;
  const body: MemoryCommitRes = { sha: full, at: Number(at) * 1000, subject, diff: big ? null : diff, diff_ref: big ? putBlob(blobs, diff) : null };
  return ok(body);
}

/** undo one commit with a new revert commit, in the agent-home write queue so it can't interleave with other writes */
async function memoryRollback(dir: string, sha: string): Promise<Out> {
  if (!existsSync(`${dir}/.git`)) return bad("no such commit", 404);
  let full: string;
  try { full = (await git(dir, "rev-parse", "--verify", `${sha}^{commit}`)).trim(); } catch { return bad("no such commit", 404); }
  try {
    const { result } = await repoQueue(dir).write(async (): Promise<Out> => {
      try { await git(dir, "revert", "--no-edit", full); } catch (e) {
        await git(dir, "revert", "--abort").catch(() => undefined);
        log("api", "memory revert refused", { sha: full.slice(0, 12), err: String((e as Error)?.message ?? e).slice(0, 200) });
        return { status: 409, body: { error: "这次提交之后同一处又改过，没法直接撤销" } };
      }
      const now = (await git(dir, "rev-parse", "HEAD")).trim();
      return { status: 200, body: { sha: now, reverted: full } satisfies MemoryRollbackRes };
    }, () => null);   // revert made its own commit
    if (result.status === 200) refresh();
    return result;
  } catch (e) {
    log("api", "memory rollback failed", { err: String((e as Error)?.message ?? e).slice(0, 200) });
    return bad("internal error", 500);
  }
}

/** Built-in Knowledge Base status: prefers ready local read-only kb.sqlite when transport supports it, then online nodes. */
export function memoryKbStatus(db: Db, kbNodes?: KbNodeTransport): MemoryKbStatusRes {
  const localCap = (kbNodes as { localStatus?: () => KbCapability | undefined } | undefined)?.localStatus?.();
  if (localCap?.ready) {
    const localRow = db.one<Row>("SELECT status FROM nodes WHERE device_id = 'local'");
    const nodeName = String(localRow?.status ?? "") === "online" ? "本机节点" : "本机知识库";
    return { connected: true, nodeId: "local", nodeName, kb: localCap };
  }
  const rows = db.all<Row>(
    `SELECT n.device_id, n.status, n.extra_json, d.name AS device_name
     FROM nodes n LEFT JOIN devices d ON d.id = n.device_id
     ORDER BY CASE WHEN n.device_id = 'local' THEN 0 ELSE 1 END, n.status_at DESC`,
  );
  let fallback: MemoryKbStatusRes | null = null;
  for (const r of rows) {
    const extra = json(r.extra_json);
    if (!isObj(extra) || !extra.kb) continue;
    const parsed = KbCapability.safeParse(extra.kb);
    if (!parsed.success) continue;
    const nodeId = String(r.device_id);
    const nodeName = nodeId === "local" ? "本机节点" : (r.device_name ? String(r.device_name) : nodeId.slice(0, 8));
    if (String(r.status) === "online" && parsed.data.ready) {
      return { connected: true, nodeId, nodeName, kb: parsed.data };
    }
    if (!fallback) fallback = { connected: false, nodeId, nodeName, kb: parsed.data };
  }
  const target = kbNodes?.kbNode();
  if (target?.kb.ready) {
    return {
      connected: true,
      nodeId: target.deviceId,
      nodeName: target.deviceId === "local" ? "本机知识库" : target.deviceId.slice(0, 8),
      kb: target.kb,
    };
  }
  if (fallback) return fallback;
  if (localCap) return { connected: false, nodeId: "local", nodeName: "本机知识库", kb: localCap };
  return { connected: false, nodeId: null, nodeName: null, kb: null };
}

// ───────── models, groups ─────────

function modelsView(db: Db, now: number, detOverride?: AgyDetection): ModelsRes {
  const m = models();
  const h = harnessConf();
  const det = detOverride ?? getCachedAgyDetection(h.binary);
  const today = localMidnight(now);
  const cost = new Map(db.all<{ tier: string; c: number | null }>("SELECT tier, SUM(cost) c FROM usage WHERE ts >= ? GROUP BY tier", today).map((r) => [String(r.tier), Number(r.c ?? 0)]));
  return {
    tiers: TIERS.map((name) => {
      const t = m?.tiers?.[name];
      return { name, endpoint: t?.endpoint ?? null, model: t?.model ?? null, price: t?.price ?? null, today: cost.get(name) ?? 0 };
    }),
    endpoints: Object.entries(m?.endpoints ?? {}).map(([name, e]) => ({
      name, auth: e.auth ?? null, key_ref: e.key_ref ?? null, key_set: !!(e.key_ref && secret(e.key_ref)), base_url: maskUrl(e.base_url),
    })),
    budgets: safe(() => alertLines(), null),
    hash: safe(() => readConfigFile("models.yaml").hash, ""),
    harness: {
      kind: h.kind,
      binary: h.binary,
      model: h.model,
      thought_level: h.thought_level,
      tier_models: { ...h.tier_models } as Record<string, string>,
      triage_via_harness: h.triage_via_harness,
      triage_model: h.triage_model,
      sandbox: h.sandbox,
      include_default_customizations: h.include_default_customizations,
      agy_available: det.available,
      agy_version: det.version,
      agy_models: det.models,
    },
    executors: executorsConf(),
  };
}

/**
 * groups.yaml activation → the page's three modes ※: disabled → off, when_mentioned → mention, always → always;
 * digest (reads for the brief, never answers) passes through as "digest" — the write takes only the three.
 * Same default rules as channels/feishu/observer.ts activationOf, with the db passed in.
 */
const MODE: Record<Activation, string> = { disabled: "off", when_mentioned: "mention", always: "always", digest: "digest" };

/** A chat's activation under groups.yaml `conf` (the config writes' widening check compares two of these). */
export function activationIn(db: Db, id: string, conf: { default?: string; groups?: Record<string, { activation?: string; name?: string } | undefined> }): Activation {
  const set = conf.groups?.[id]?.activation;
  if (set) return set as Activation;
  const c = db.one<Row>("SELECT * FROM chats WHERE chat_id = ?", id);
  const name = String(c?.name || conf.groups?.[id]?.name || id).toLowerCase();
  const words = safe(() => gateConf().sensitive_words, [] as string[]);
  if (words.some((w) => name.includes(w.toLowerCase()))) return "disabled";
  if (c?.external || c?.muted) return "digest";
  return (conf.default ?? "always") as Activation;
}

function groups(db: Db): GroupsRes {
  const g = safe(() => groupsConf(), {});
  const words = safe(() => gateConf().sensitive_words, [] as string[]);
  const chats = db.all<Row>("SELECT * FROM chats WHERE COALESCE(chat_mode, '') <> 'p2p' ORDER BY name");
  const ids = new Set(chats.map((c) => String(c.chat_id)));
  for (const id of Object.keys(g.groups ?? {})) if (!ids.has(id)) chats.push({ chat_id: id, channel: "feishu", name: g.groups?.[id]?.name ?? null, external: 0, muted: 0 });
  return {
    groups: chats.map((c) => {
      const id = String(c.chat_id), name = String(c.name || g.groups?.[id]?.name || id);
      const sensitive = words.some((w) => name.toLowerCase().includes(w.toLowerCase()));
      const act: Activation = g.groups?.[id]?.activation ?? (sensitive ? "disabled" : c.external || c.muted ? "digest" : g.default ?? "always");
      const last = db.one<{ t: number | null }>("SELECT MAX(ts) t FROM messages WHERE chat_id = ?", id)?.t;
      return { id, channel: String(c.channel ?? "feishu"), name, mode: MODE[act], external: Number(c.external) === 1, sensitive, last_msg_at: last == null ? null : Number(last) };
    }),
  };
}

// ───────── routes ─────────

export function itselfStatusRoutes(d: StatusDeps): { method: Req["method"]; path: string; fn: H }[] {
  const { db, blobs } = d;
  const now = () => d.now?.() ?? Date.now();
  const mem = () => d.memoryDir?.() ?? home().agentHome;
  const resolveHome = () => d.home?.() ?? home();
  const via = (c: Caller) => (c.device_id === "cli" ? "cli" : `device:${c.device_id}`);
  const kick = (what: string, f: (() => boolean | Promise<boolean>) | undefined) => () => {
    if (!f) return;
    Promise.resolve().then(f).catch((e) => log("api", `${what} failed`, { err: String((e as Error)?.message ?? e).slice(0, 200) }));
  };
  const parseOptBool = (v: unknown): boolean | undefined => {
    if (typeof v === "boolean") return v;
    if (v === "1" || v === "true") return true;
    if (v === "0" || v === "false") return false;
    return undefined;
  };
  const runMemoryKbQuery = async (rawInput: unknown): Promise<Out> => {
    const q = parse(MemoryKbQueryQuery, rawInput);
    if (!q) return bad("tool must be one of kb_overview|kb_search|kb_claims|kb_recent|kb_browse|kb_people|kb_read_chunk|kb_outline");
    if ((q.tool === "kb_read_chunk" || q.tool === "kb_outline") && !q.artifact_id?.trim()) return bad(`${q.tool} 要 artifact_id`);
    const target = d.kbNodes?.kbNode();
    if (!d.kbNodes || !target) {
      return ok({ ok: false, connected: false, nodeId: null, error: "本机知识库节点暂未连接" });
    }
    const args: Record<string, unknown> = {};
    if (q.q?.trim()) {
      const trimmed = q.q.trim();
      if (q.tool === "kb_search" || q.tool === "kb_people") args.query = trimmed;
      else if (q.tool === "kb_claims") args.topic = trimmed;
      else if (q.tool === "kb_browse") args.target = trimmed;
      else args.q = trimmed;
    }
    if (q.tool === "kb_claims") {
      if (q.status && q.status !== "all") args.status = q.status;
      else args.include_rejected = true;
    } else if (q.status && q.status !== "all") {
      args.status = q.status;
    }
    if (q.domain?.trim()) args.domain = q.domain.trim();
    if (q.limit !== undefined) args.limit = q.limit;
    if (q.tool === "kb_read_chunk" || q.tool === "kb_outline") args.artifact_id = q.artifact_id!.trim();
    if (q.chunk_id !== undefined) args.chunk_id = q.chunk_id;
    if (q.entity_id?.trim()) args.entity_id = q.entity_id.trim();
    const incLegacy = parseOptBool(q.include_legacy);
    const incSuperseded = parseOptBool(q.include_superseded);
    const incDrafts = parseOptBool(q.include_drafts);
    if (incLegacy !== undefined) args.include_legacy = incLegacy;
    if (incSuperseded !== undefined) args.include_superseded = incSuperseded;
    if (incDrafts !== undefined) args.include_drafts = incDrafts;
    const kbReq: KbQueryReq = { tool: q.tool, args, scope: "owner", client: "untread-client" };
    try {
      const res = await d.kbNodes.request(target.deviceId, "POST", "/node/v1/kb/query", kbReq, 12_000);
      if (res.status === 503) {
        return ok({ ok: false, connected: false, nodeId: null, error: "本机知识库节点暂未连接" });
      }
      if (res.status !== 200) {
        const msg = (res.body as { error?: string } | undefined)?.error ?? `HTTP ${res.status}`;
        return ok({ ok: false, connected: true, nodeId: target.deviceId, error: msg });
      }
      const parsed = KbQueryRes.safeParse(res.body);
      if (!parsed.success) {
        return ok({ ok: false, connected: true, nodeId: target.deviceId, error: "知识库节点返回格式异常" });
      }
      return ok({
        ok: parsed.data.ok,
        connected: true,
        nodeId: target.deviceId,
        hitCount: parsed.data.hitCount,
        text: parsed.data.text,
        ...(parsed.data.error ? { error: parsed.data.error } : {}),
      });
    } catch (e) {
      return ok({ ok: false, connected: false, nodeId: target.deviceId, error: String((e as Error)?.message ?? e).slice(0, 200) });
    }
  };
  return [
    { method: "GET", path: "/api/v1/usage", fn: (req) => {
      const q = parse(UsageQuery, req.query);
      if (!q) return bad("days is a number");
      return ok(usage(db, Math.min(Math.max(Number(q.days ?? 14), 1), 92), now()));
    } },

    { method: "GET", path: "/api/v1/runs", fn: (req) => {
      const q = parse(RunsQuery, req.query);
      return q ? runs(db, q.lane, q.before) : bad("lane is a lane; before a cursor from next_before");
    } },
    { method: "GET", path: "/api/v1/runs/([A-Za-z0-9_:-]{1,80})", fn: (_q, _c, m) => oneRun(db, blobs, m[1]!) },
    { method: "GET", path: "/api/v1/runs/([A-Za-z0-9_:-]{1,80})/requests", fn: (_q, _c, m) => runRequests(db, m[1]!) },

    { method: "GET", path: "/api/v1/overview", fn: async () => ok(await overview(d, now())) },

    // #145: local storage breakdown & whitelisted cache pruning
    { method: "GET", path: "/api/v1/system/storage", fn: () => ok(inspectStorage(db, resolveHome(), now())) },
    { method: "POST", path: "/api/v1/system/storage/prune", fn: (req, c) => withOp(db, c, req, "system.storage.prune", () => {
      const res = pruneStorage(db, resolveHome(), { now: now(), actor: via(c) });
      return { status: 200, body: res };
    }) },

    { method: "GET", path: "/api/v1/sources", fn: () => ok(sources(db, now())) },
    { method: "POST", path: "/api/v1/sources/([A-Za-z0-9][A-Za-z0-9_-]{0,63})/run", fn: (req, c, m) => withOp(db, c, req, "source.run", () => {
      const id = m[1]!;
      if (!safe(() => sourcesConf().sources, []).some((s) => s.id === id)) return bad("sources.yaml 里没有这个源", 404);
      const body: RunNowRes = { queued: !!d.runSource, at: now() };
      return { status: 200, body, after: kick(`source ${id}`, d.runSource && (() => d.runSource!(id))) };
    }) },

    { method: "GET", path: "/api/v1/jobs", fn: () => ok(jobs(db)) },
    { method: "POST", path: "/api/v1/jobs/([A-Za-z0-9_-]{1,64})/run", fn: (req, c, m) => withOp(db, c, req, "job.run", () => {
      const name = m[1]!;
      if (!Object.hasOwn(allJobs(), name)) return bad("jobs.yaml 里没有这个任务", 404);
      const body: RunNowRes = { queued: !!d.runJob, at: now() };
      return { status: 200, body, after: kick(`job ${name}`, d.runJob && (() => d.runJob!(name))) };
    }) },

    { method: "GET", path: "/api/v1/dream", fn: () => ok(dream(db)) },

    { method: "GET", path: "/api/v1/health", fn: (req) => {
      const q = parse(HealthQuery, req.query);
      if (!q) return bad("weeks is a number");
      return ok(health(db, Math.min(Math.max(Number(q.weeks ?? 8), 1), 52), now()));
    } },

    { method: "GET", path: "/api/v1/memory/log", fn: async (req) => {
      const q = parse(MemoryLogQuery, req.query);
      if (!q || (q.before !== undefined && !SHA.test(q.before))) return bad("before is a commit sha from next_before");
      return ok(await memoryLog(mem(), q.before));
    } },
    { method: "GET", path: "/api/v1/memory/pages", fn: (req) => {
      const q = parse(MemoryPagesQuery, req.query);
      if (!q) return bad("q is text");
      refresh();
      const like = q.q ? `%${q.q.replace(/[\\%_]/g, (ch) => `\\${ch}`)}%` : null;
      const rows = like
        ? db.all<Row>("SELECT path FROM pages WHERE path LIKE ? ESCAPE '\\' OR title LIKE ? ESCAPE '\\' ORDER BY path LIMIT ?", like, like, PAGES_MAX)
        : db.all<Row>("SELECT path FROM pages ORDER BY path LIMIT ?", PAGES_MAX);
      const body: MemoryPagesRes = { pages: rows.map((r) => pageOf(db, String(r.path))!).filter(Boolean) };
      return ok(body);
    } },
    { method: "GET", path: "/api/v1/memory/page", fn: (req) => {
      const q = parse(MemoryPageQuery, req.query);
      if (!q) return bad("path is a page path");
      const f = pageFile(mem(), q.path);
      if (!f) return bad("not a page path (a .md file inside agent-home)");
      if (!existsSync(f)) return bad("no such page", 404);
      const full = readFileSync(f, "utf8"), st = statSync(f);
      const rel = q.path.replace(/^\/+/, "");
      const page = pageOf(db, rel) ?? { path: rel, title: null, summary: null, visibility: visibilityOf(rel, full), mtime: Math.floor(st.mtimeMs), bytes: full.length };
      const text = full.length > PAGE_CHARS ? `${full.slice(0, PAGE_CHARS)}\n…（太长，只显示前 ${PAGE_CHARS} 字 / 共 ${full.length} 字）` : full;
      return ok({ page, text } satisfies MemoryPageRes);
    } },
    { method: "GET", path: "/api/v1/memory/search", fn: (req) => {
      const q = parse(MemorySearchQuery, req.query);
      if (!q) return bad("q is 1–200 characters");
      refresh();
      return ok(memorySearch(db, q.q));
    } },
    { method: "GET", path: "/api/v1/memory/kb-status", fn: () => ok(memoryKbStatus(db, d.kbNodes)) },
    { method: "GET", path: "/api/v1/memory/kb-query", fn: (req) => runMemoryKbQuery(req.query) },
    { method: "POST", path: "/api/v1/memory/kb-query", fn: (req) => runMemoryKbQuery(req.body ?? req.query) },
    { method: "GET", path: "/api/v1/memory/commits/([0-9a-f]{7,64})", fn: (_q, _c, m) => memoryCommit(mem(), blobs, m[1]!) },
    { method: "POST", path: "/api/v1/memory/rollback", fn: (req, c) => withOpAsync(db, c, req, "memory.rollback", async () => {
      const b = parse(MemoryRollbackReq, req.body);
      return b ? memoryRollback(mem(), b.sha) : bad("body: { sha }");
    }) },

    { method: "GET", path: "/api/v1/models", fn: async (req) => {
      const freshDet = req.query?.refresh === "1"
        ? await refreshAgyDetection(harnessConf().binary).catch(() => undefined)
        : undefined;
      return ok(modelsView(db, now(), freshDet));
    } },
    { method: "POST", path: "/api/v1/models/probe", fn: async (req) => {
      const b = parse(ModelProbeReq, req.body);
      if (!b) return bad("body: { endpoint?, base_url?, auth?, key_ref?, api_key? }");
      const r = await probeModelEndpoint(b);
      if (!r.ok && r.path === null && r.status === 403) return { status: 403, body: r };
      return ok(r);
    } },
    { method: "GET", path: "/api/v1/groups", fn: () => ok(groups(db)) },

    // ── connectors: Feishu status & QR flow (read-only poll never returns secrets) ──
    { method: "GET", path: "/api/v1/connectors/feishu/status", fn: async () => ok(await feishuAuthFlows.status()) },
    { method: "POST", path: "/api/v1/connectors/feishu/qr/start", fn: async (req) => {
      const b = parse(FeishuQrStartReq, req.body);
      if (!b) return bad("body: { mode?: lark-login | app-register }");
      const r = await feishuAuthFlows.startQr(b.mode);
      return r.ok ? ok(r.res) : bad(r.error, r.status);
    } },
    { method: "GET", path: "/api/v1/connectors/feishu/qr/([A-Za-z0-9_-]{4,64})", fn: (_q, _c, m) => {
      const r = feishuAuthFlows.pollQr(m[1]!);
      return r ? ok(r) : bad("没有这个扫码流程（可能已过期或服务已重启）", 404);
    } },
  ];
}
