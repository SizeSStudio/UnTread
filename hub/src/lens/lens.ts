// Lenses and the 解读账本 (DESIGN §参1, §参3), ported from core/src/lens.ts. A lens is a view to be felt against life:
// no scoring, no hit rate. The ledger half moved over as is (requestReading's checks, 渎则不告, version freezing,
// revisits, periods). The engine half didn't: core ran the Claude Agent SDK as a sandboxed worker on the hub; docs/tech/10
// says 排盘脚本子进程 + a lens run through the local node's Claude Code with no network. That runner is injected
// (setLensRunner; W5d: lens/runner.ts, a task on the local node). Without one, or while it isn't ready (node away),
// readings wait in `queued` and GET /api/v1/lenses says why.
//
//   queued ─► running ─┬─ runner answers ─► done (frozen_hash) ─► event into the origin lane (job: silent)
//                      └─ error / timeout ─► failed (a job's upstream error retries) ─► short notice
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { Lens as LensInfo, LensExecutorStatus } from "../../../protocol/api/ledgers.ts";
import { all, db, emit, one, run } from "../db/ambient.ts";
import { selfLensConf } from "../config/load.ts";
import { birthReady, chartInput, type Birth } from "../config/birth.ts";
import { home } from "../home.ts";
import { ingest, kickInbox } from "../inbox.ts";
import { log } from "../log.ts";
import { appendJournal } from "../memory/pages.ts";
import { localNow, localStamp } from "../time.ts";
import { seesPersonal } from "../turn.ts";
import { guardText } from "../memory/self-guard.ts";
import { addFollowup, OWNER_LANE, ownerTurn } from "../timers/schedule.ts";
import { inNightWindow, nightEnd } from "../push/queue.ts";
import { isoWeek, monthOf, periodOk, today } from "../ledgers/life.ts";
import { ownerName } from "../ledgers/conf.ts";
import { setLensMethodNames, setLensNames } from "../api/ledger-views.ts";
import { latestTraceStep, recordTraceAmbient } from "../audit/traces.ts";
import { computeLensChart } from "./chart.ts";
import { interpretChart, type LiuyaoChartData } from "./engines/index.ts";

type Row = Record<string, any>;
const JOB_RETRY_HOURS = 12, RETRY_MS = 30 * 60_000;

interface LensMethodDef { label: string; zh: string; birth: boolean; horizon?: "day" | "week" | "month" | "year" }
interface LensDef { zh: string; builtin: boolean; skills: string[]; methods: Record<string, LensMethodDef> }
export const LENSES: Record<string, LensDef> = {
  bazi: {
    zh: "八字", builtin: true, skills: ["sbot-lens:bazi-chart"],
    methods: {
      natal: { label: "四柱本命", zh: "四柱本命：看原局底色、五行平衡与当前大运", birth: true },
      year: { label: "流年运势", zh: "流年运势：看这一年的干支互动与主线节奏", birth: true, horizon: "year" },
      month: { label: "流月运势", zh: "流月运势：看当月节气切换后的短期节奏", birth: true, horizon: "month" },
      day: { label: "日运", zh: "日运：结合原局看今天的节奏留意", birth: true, horizon: "day" },
    },
  },
  ziwei: {
    zh: "紫微", builtin: true, skills: ["sbot-lens:ziwei-chart", "sbot-lens:ziwei-natal", "sbot-lens:ziwei-zhanbu"],
    methods: {
      natal: { label: "本命盘", zh: "本命盘：围绕一个问题看本命", birth: true },
      month: { label: "流月盘", zh: "流月：这个月的留意点（月前瞻用）", birth: true, horizon: "month" },
      zhanbu: { label: "紫占", zh: "紫占：用起念时间看一件具体的事", birth: false },
    },
  },
  liuyao: {
    zh: "六爻", builtin: true, skills: ["sbot-lens:liuyao-guanxiang"],
    methods: {
      cast: { label: "观象系辞", zh: "观象系辞：为一件具体的事起卦", birth: false },
      day: { label: "日运", zh: "日运：为这一天起一卦", birth: false, horizon: "day" },
      week: { label: "周运", zh: "周运：为这一周起一卦", birth: false, horizon: "week" },
      month: { label: "月运", zh: "月运：为这个月起一卦", birth: false, horizon: "month" },
    },
  },
};
setLensNames((id) => LENSES[id]?.zh ?? (id === "agent" ? "只看事实" : null));
setLensMethodNames((lens, method) => LENSES[lens]?.methods[method]?.label ?? null);

/** how the 六爻 script may cast (methods that need nothing from me); dayan is the skill's own default */
export const CAST_METHODS: Record<string, string> = { dayan: "大衍筮法", coins: "三钱法", time: "时间起卦", random: "程序随机" };
const HORIZON_ZH: Record<string, string> = { day: "当日", week: "本周", month: "本月", year: "本年" };
/** 渎则不告: one per matter unless the matter itself changed. Routine period casts have their own one-per-period rule. */
const ONE_PER_MATTER = new Set(["liuyao:cast", "ziwei:zhanbu"]);
/** the method a lens uses when asked without one: the per-matter / per-question one */
const DEFAULT_METHOD: Record<string, string> = { bazi: "natal", ziwei: "zhanbu", liuyao: "cast" };

// ───────────── the runner (injected) ─────────────

export interface LensJob {
  reading: Row;
  lens: string; method: string; skills: string[];
  prompt: string;
  /** how 六爻 casts (CAST_METHODS key), from the lens profile; the script casts, not the model */
  cast?: string;
  /** the task dir's files: self.yaml slice (birth methods only), lens-notes.md, charts/* of this profile version */
  files: Record<string, string>;
}
export interface LensAnswer {
  reading: string;
  notice?: string[];
  claims?: { claim: string; revisit_at?: string; look_for?: string }[];
  /** chart files worth freezing for this profile version (birth methods only, first time) */
  keep_files?: Record<string, string>;
  /** Which deep interpretation pathway answered (defaults to "offline_llm"). */
  interpretation_mode?: string;
}
export type LensRunner = (job: LensJob) => Promise<LensAnswer>;

let runner: LensRunner | undefined;
let pluginVersion = "?";
/** why the runner can't take a reading now (null = it can); readings wait meanwhile */
let notReady: () => string | null = () => null;
let statusFn: (() => LensExecutorStatus) | undefined;
export function setLensRunner(r: LensRunner | undefined, version = "?", ready?: () => string | null, status?: () => LensExecutorStatus) {
  runner = r; pluginVersion = version; notReady = ready ?? (() => null); statusFn = status;
}
export const lensRunnerReady = () => !!runner && notReady() == null;
export function lensExecutorStatus(): LensExecutorStatus | undefined {
  if (statusFn) return statusFn();
  if (!runner) return undefined;
  const reason = notReady();
  return { configured: "auto", active: null, ready: reason == null, reason };
}

/** §参1 版本冻结: chart parameters (and the birth data they use) → a new version; the ledger is split by it */
export function profileVersion(lens: string, method: string): string {
  const { birth, lenses } = selfLensConf();
  const needs = LENSES[lens]?.methods[method]?.birth;
  const h = createHash("sha256").update(JSON.stringify({ lens, profile: lenses[lens]?.profile ?? {}, birth: needs ? birth ?? null : null, plugin: pluginVersion })).digest("hex");
  return `${lens}-${h.slice(0, 10)}`;
}

export type ReadingMode = "auto" | "llm" | "instant";

export interface ReadingRequest {
  lens: string; method?: string; question: string; horizon?: string | null; period?: string | null; matterId?: number | null;
  castMethod?: string; mode?: ReadingMode; revisitAt?: string;
  changedBecause?: string; originLane?: string; originTurn?: string | null; requestedBy: "job" | "owner" | "agent";
}

/** A user-facing refusal (400 on the api, the tool's answer to the model). */
export class LensRefused extends Error {}

const DATE = /^\d{4}-\d{2}-\d{2}$/;
const YEAR_PERIOD = /^\d{4}$/;
const validHorizonPeriod = (horizon: string, period: string) =>
  horizon === "year" ? YEAR_PERIOD.test(period) : periodOk(horizon, period);

function targetDateForPeriod(horizon: string | null, period: string | null): string | undefined {
  if (!period) return undefined;
  if (horizon === "day" && DATE.test(period)) return period;
  if (horizon === "month" && /^\d{4}-\d{2}$/.test(period)) return `${period}-15`;
  if (horizon === "year" && YEAR_PERIOD.test(period)) return `${period}-06-15`;
  return undefined;
}

export function requestReading(r: ReadingRequest): number {
  const def = LENSES[r.lens];
  if (!def) throw new LensRefused(`没有这门镜头：${r.lens}（有：${Object.keys(LENSES).join("、")}）`);
  const method = r.method ?? (r.horizon && r.horizon !== "matter" ? Object.keys(def.methods).find((k) => def.methods[k]!.horizon === r.horizon) : undefined) ?? DEFAULT_METHOD[r.lens]!;
  const m = def.methods[method];
  if (!m) throw new LensRefused(`${def.zh}没有 ${method}（有：${Object.entries(def.methods).map(([k, v]) => `${k}=${v.zh}`).join("；")}）`);
  if (r.castMethod !== undefined && !CAST_METHODS[r.castMethod]) {
    throw new LensRefused(`不支持的起卦方式：${r.castMethod}（有：${Object.keys(CAST_METHODS).join("、")}）`);
  }
  if (r.mode !== undefined && r.mode !== "auto" && r.mode !== "llm" && r.mode !== "instant") {
    throw new LensRefused("mode 只能是 auto、llm 或 instant");
  }
  if (r.revisitAt !== undefined && r.revisitAt !== "" && !DATE.test(r.revisitAt)) {
    throw new LensRefused("revisit_at 要写成 YYYY-MM-DD");
  }
  const { birth, lenses } = selfLensConf();
  if (lenses[r.lens]?.enabled === false) throw new LensRefused(`${def.zh}在 self.yaml 里关掉了`);
  if (m.birth && !birthReady(birth)) throw new LensRefused("出生信息还没填全（要日期、时间、性别、出生地经度）。在私聊里说，或者在客户端的出生信息页填。不需要生辰的六爻、紫占现在就能看。");
  const horizon = m.horizon ?? (r.horizon && r.horizon !== "matter" ? r.horizon : null);
  const period = horizon ? r.period ?? periodFor(horizon as "day" | "week" | "month" | "year") : r.period ?? (r.matterId ? `matter:${r.matterId}` : null);
  if (horizon && !validHorizonPeriod(horizon, period ?? "")) {
    throw new LensRefused(`${HORIZON_ZH[horizon] ?? horizon}看法的 period 不对，要像 ${{ day: "2026-12-03", week: "2026-W49", month: "2026-12", year: "2026" }[horizon] ?? "2026-12"}`);
  }
  const version = profileVersion(r.lens, method);
  // per version: after a corrected birth time the old month view must not block the new chart's (§参1)
  if (horizon && !r.changedBecause && one("SELECT id FROM readings WHERE lens=? AND method=? AND horizon=? AND period=? AND profile_version=? AND status!='failed'", r.lens, method, horizon, period, version))
    throw new LensRefused(`${def.zh} ${period} 的看法已经有了（写下后不改，回看用 reading_revisit）。这段时间里事情本身变了才再看，在 changed_because 里写清楚。`);
  if (r.matterId && ONE_PER_MATTER.has(`${r.lens}:${method}`) && !r.changedBecause) {
    const prev = one("SELECT id FROM readings WHERE lens=? AND method=? AND matter_id=? AND status!='failed'", r.lens, method, r.matterId);
    if (prev) throw new LensRefused(`这件事已经看过一次（解读 #${prev.id}），以第一次为准（渎则不告）。只有事情本身变了才再看，并写清楚变在哪。`);
  }

  const now = Date.now();
  const profileCast = lenses[r.lens]?.profile?.cast;
  const castMethod = r.castMethod ?? (profileCast && CAST_METHODS[profileCast] ? profileCast : "dayan");
  const computed = computeLensChart({
    lens: r.lens,
    method,
    birth: m.birth ? (birth as Birth) : (birthReady(birth) ? (birth as Birth) : null),
    question: r.question,
    castMethod,
    targetDate: targetDateForPeriod(horizon, period),
    now,
  });
  const chartDataJson = JSON.stringify(computed.chartData);
  const questionText = r.question + (r.changedBecause ? `\n（再看的原因：${r.changedBecause}）` : "");
  const effectiveHorizon = horizon ?? (r.matterId ? "matter" : null);
  // Direct internal / job callers omitting `mode` preserve offline-runner queueing; API / tool owner calls pass mode="auto".
  const mode: ReadingMode = r.mode ?? "llm";
  const useLocal = mode === "instant" || (mode === "auto" && !lensRunnerReady());

  if (useLocal) {
    const interp = interpretChart(computed.chartData, {
      method,
      question: r.question,
      period: period ?? undefined,
      revisitAt: r.revisitAt || undefined,
      now: new Date(now),
    });
    const notice = (interp.notice ?? []).map(String).filter((x) => x.trim()).slice(0, 5).map((x) => x.slice(0, 300));
    const claims = (interp.claims ?? [])
      .filter((c) => c && typeof c.claim === "string")
      .slice(0, 6)
      .map((c) => ({
        claim: c.claim.slice(0, 500),
        ...(c.revisit_at && DATE.test(c.revisit_at) ? { revisit_at: c.revisit_at } : {}),
        ...(c.look_for ? { look_for: String(c.look_for).slice(0, 300) } : {}),
      }));
    const charts = chartsDir(r.lens, version);
    const chartRef: string | null = m.birth ? `self/charts/${r.lens}/${version}` : null;
    const reading = interp.reading.slice(0, 6000);
    const nj = JSON.stringify(notice);
    const cj = JSON.stringify(claims);
    const frozen = createHash("sha256").update([reading, nj, cj, chartRef ?? ""].join("\u0000")).digest("hex");

    const id = Number(run(
      `INSERT INTO readings(ts, lens, method, profile_version, question, horizon, period, matter_id, reading, notice_json, claims_json, chart_ref, chart_data_json, interpretation_mode, frozen_hash, status, origin_lane, origin_turn_json, requested_by, done_at)
       VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)`,
      now, r.lens, method, version, questionText, effectiveHorizon, period, r.matterId ?? null,
      reading, nj, cj, chartRef, chartDataJson, "local_engine", frozen, "done",
      r.originLane ?? OWNER_LANE, r.originTurn ?? null, r.requestedBy, now,
    ).lastInsertRowid);

    if (m.birth && !existsSync(charts)) {
      mkdirSync(charts, { recursive: true });
      writeFileSync(join(charts, "chart.txt"), computed.text);
      writeFileSync(join(charts, "chart.json"), JSON.stringify(computed.chartData, null, 2));
      writeFileSync(
        join(charts, "README.md"),
        `---\nvisibility: owner\n---\n# ${def.zh} 事实盘 ${version}\n\n冻结版本：排盘参数或出生信息变了会生成新版本，这里不改。来自解读 #${id}。\n`,
      );
    }

    run("INSERT INTO signals(ts, kind, role, value_json, src) VALUES(?,?,?,?,?)",
      now, "reading_done", "lens", JSON.stringify({ reading: id, lens: r.lens, method, interpretation_mode: "local_engine" }), "model");
    emit("reading", id);
    recordTraceAmbient({
      trace_id: `lens:${id}`,
      category: "lens",
      actor: "local_engine",
      stage: "finish",
      status: "done",
      summary: `镜头解读 #${id}（${def.zh} · ${method}${period ? ` · ${period}` : ""}）已完成本地初解并落账（${claims.length} 条回看点）`,
      duration_ms: 0,
      refs: [`reading:${id}`, ...(r.matterId ? [`matter:${r.matterId}`] : [])],
      detail: { lens: r.lens, method, period: period ?? null, requested_by: r.requestedBy, interpretation_mode: "local_engine", claims_count: claims.length, notice_count: notice.length, frozen: true },
    });
    void appendJournal(`解读 #${id}（${def.zh} ${method}${period ? ` ${period}` : ""}，本地初解）写下：${notice.join("；") || reading.slice(0, 120)}`, { src: "lens" });
    log("lens", "done", { id, lens: r.lens, method, mode: "local_engine", claims: claims.length });
    return id;
  }

  const existingChartRef = m.birth && existsSync(chartsDir(r.lens, version)) ? `self/charts/${r.lens}/${version}` : null;
  const id = Number(run(`INSERT INTO readings(ts, lens, method, profile_version, question, horizon, period, matter_id, chart_ref, chart_data_json, status, origin_lane, origin_turn_json, requested_by)
    VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)`, now, r.lens, method, version, questionText,
    effectiveHorizon, period, r.matterId ?? null, existingChartRef, chartDataJson, "queued", r.originLane ?? OWNER_LANE, r.originTurn ?? null, r.requestedBy).lastInsertRowid);
  emit("reading", id);
  recordTraceAmbient({
    trace_id: `lens:${id}`,
    category: "lens",
    actor: r.requestedBy,
    stage: "enqueue",
    status: "queued",
    summary: `镜头解读 #${id}（${def.zh} · ${method}${period ? ` · ${period}` : ""}）已入队`,
    blocker_reason: "等待本机受限断网镜头执行器接单",
    refs: [`reading:${id}`, ...(r.matterId ? [`matter:${r.matterId}`] : [])],
    detail: { lens: r.lens, method, period: period ?? null, requested_by: r.requestedBy },
  });
  log("lens", "queued", { id, lens: r.lens, method, by: r.requestedBy });
  queueMicrotask(() => { void kickLens(); });
  return id;
}

// ───────────── the ledger, as text for the agent ─────────────

interface Claim { claim: string; revisit_at?: string; look_for?: string }
const parse = <T>(s: unknown, d: T): T => { try { return (typeof s === "string" && s ? JSON.parse(s) : d) ?? d; } catch { return d; } };

export function readingText(r: Row, full = true): string {
  const def = LENSES[r.lens];
  const claims: Claim[] = parse(r.claims_json, []), notice: string[] = parse(r.notice_json, []);
  const rv = all("SELECT claim_idx, text, ts FROM reading_revisits WHERE reading_id=? ORDER BY id", r.id);
  const head = `解读 #${r.id} · ${def?.zh ?? r.lens} ${def?.methods[r.method]?.zh ?? r.method}${r.period ? ` · ${r.period}` : ""}${r.matter_id ? ` · 事 #${r.matter_id}` : ""} · ${localStamp(r.ts).slice(0, 10)} 写下`;
  if (r.status !== "done") return `${head}（${r.status === "queued" ? "排着" : r.status}${r.error ? `：${r.error}` : ""}）`;
  return [head, `问：${r.question}`,
    full ? `看法：${r.reading}` : `看法（摘）：${String(r.reading ?? "").slice(0, 200)}…`,
    notice.length ? `留意：${notice.join("；")}` : "",
    claims.length ? `到时回看：\n${claims.map((c, i) => `  [${i}] ${c.claim}${c.revisit_at ? `（${c.revisit_at}）` : ""}${c.look_for ? `，留意：${c.look_for}` : ""}`).join("\n")}` : "",
    rv.length ? `回看时我说：\n${rv.map((x) => `  ${localStamp(x.ts).slice(0, 10)}${x.claim_idx != null ? ` [${x.claim_idx}]` : ""}：${x.text}`).join("\n")}` : "",
  ].filter(Boolean).join("\n");
}

/** readings to bring out in a review: those for this period / matter, and claims whose revisit date falls in [from, to) */
export function readingsForReview(o: { period?: string; matterId?: number; from?: number; to?: number }): string {
  const rows = new Map<number, Row>();
  if (o.period) for (const r of all("SELECT * FROM readings WHERE period=? AND status='done'", o.period)) rows.set(r.id, r);
  if (o.matterId) for (const r of all("SELECT * FROM readings WHERE matter_id=? AND status='done'", o.matterId)) rows.set(r.id, r);
  if (o.from != null && o.to != null) {
    const a = localStamp(o.from).slice(0, 10), b = localStamp(o.to).slice(0, 10);
    // routine day / week views come back in their own period's review; by date they would flood the bigger ones
    for (const r of all("SELECT * FROM readings WHERE status='done' AND claims_json IS NOT NULL AND (horizon IS NULL OR horizon NOT IN ('day','week'))")) {
      if (parse<Claim[]>(r.claims_json, []).some((c) => c.revisit_at && c.revisit_at >= a && c.revisit_at < b)) rows.set(r.id, r);
    }
  }
  return [...rows.values()].sort((x, y) => x.id - y.id).map((r) => readingText(r)).join("\n\n") || "（没有）";
}

/** every view for one period, whatever state it is in, so the morning report can say one failed or isn't out yet */
export function periodReadingsText(period: string): string | undefined {
  const rows = all("SELECT * FROM readings WHERE period=? ORDER BY id", period);
  return rows.length ? rows.map((r) => readingText(r)).join("\n\n") : undefined;
}

export function readingsQuery(o: { lens?: string; period?: string; matterId?: number; limit?: number; full?: boolean }): string {
  const where = ["1=1"], args: unknown[] = [];
  if (o.lens) { where.push("lens=?"); args.push(o.lens); }
  if (o.period) { where.push("period=?"); args.push(o.period); }
  if (o.matterId) { where.push("matter_id=?"); args.push(o.matterId); }
  const rows = all(`SELECT * FROM readings WHERE ${where.join(" AND ")} ORDER BY id DESC LIMIT ?`, ...args, Math.min(o.limit ?? 10, 30));
  return rows.map((r) => readingText(r, o.full || rows.length <= 3)).join("\n\n") || "（没有）";
}

/** Append-only: what I said looking back at a reading or one of its claims. Returns the revisit id. */
export function revisitReading(id: number, o: { claimIdx?: number | null; text: string; feeling?: string; src: string; runId?: string }): number {
  const r = one("SELECT * FROM readings WHERE id=?", id);
  if (!r) throw new LensRefused(`没有解读 #${id}`);
  if (r.status !== "done") throw new LensRefused(`解读 #${id} 还没出结果（${r.status}）`);
  const n = parse<Claim[]>(r.claims_json, []).length;
  if (o.claimIdx != null && (o.claimIdx < 0 || o.claimIdx >= n)) throw new LensRefused(`解读 #${id} 只有 ${n} 条回看点（0～${Math.max(0, n - 1)}）`);
  const rid = Number(run("INSERT INTO reading_revisits(reading_id, claim_idx, ts, text, feeling, src, run_id) VALUES(?,?,?,?,?,?,?)",
    id, o.claimIdx ?? null, Date.now(), o.text.trim(), o.feeling ?? null, o.src, o.runId ?? null).lastInsertRowid);
  run("INSERT INTO signals(ts, kind, role, run_id, value_json, src) VALUES(?,?,?,?,?,?)", Date.now(), "reading_revisit", "lens", o.runId ?? null,
    JSON.stringify({ reading: id, lens: r.lens, claim: o.claimIdx ?? null }), o.src.startsWith("owner@") ? "owner" : "model");
  emit("reading", id);
  void appendJournal(`回看解读 #${id}（${LENSES[r.lens]?.zh ?? r.lens}${o.claimIdx != null ? ` [${o.claimIdx}]` : ""}）我说：${o.text}`, { src: o.src, run: o.runId });
  return rid;
}

// ───────────── the queue ─────────────

let busy = false;

/** take the next queued reading to the runner; nothing happens without one (they wait, with explicit blocked trace) */
export async function kickLens(): Promise<void> {
  if (busy) return;
  let r: Row | undefined;
  try {
    r = one("SELECT * FROM readings WHERE status='queued' AND COALESCE(not_before,0)<=? ORDER BY id LIMIT 1", Date.now());
  } catch {
    return;
  }
  if (!r) return;
  const waitWhy = !runner ? "镜头运行器尚未挂载（需要本机节点接入）" : notReady();
  if (waitWhy != null) {
    const st = lensExecutorStatus();
    const blocker = st?.reason ?? waitWhy;
    const traceId = `lens:${r.id}`;
    const prev = latestTraceStep(db(), traceId);
    if (prev?.status !== "blocked" || prev.blocker_reason !== blocker) {
      recordTraceAmbient({
        trace_id: traceId,
        category: "lens",
        actor: st?.configured ? `lens:${st.configured}` : "lens-runner",
        stage: "ready_check",
        status: "blocked",
        summary: `镜头解读 #${r.id}（${LENSES[r.lens]?.zh ?? r.lens} · ${r.method}）阻塞：执行器未就绪`,
        blocker_reason: blocker,
        action_hint: "settings:models",
        refs: [`reading:${r.id}`, ...(r.matter_id ? [`matter:${r.matter_id}`] : [])],
        detail: { lens: r.lens, method: r.method, configured: st?.configured ?? "auto", active: st?.active ?? null },
      });
    }
    return;
  }
  busy = true;
  const startedAt = Date.now();
  const st = lensExecutorStatus();
  run("UPDATE readings SET status='running' WHERE id=?", r.id);
  emit("reading", r.id);
  recordTraceAmbient({
    trace_id: `lens:${r.id}`,
    category: "lens",
    actor: st?.active ?? "lens-runner",
    stage: "execute",
    status: "running",
    summary: `镜头解读 #${r.id}（${LENSES[r.lens]?.zh ?? r.lens} · ${r.method}）开始运行`,
    refs: [`reading:${r.id}`, ...(r.matter_id ? [`matter:${r.matter_id}`] : [])],
    detail: { lens: r.lens, method: r.method, executor: st?.active ?? null },
  });
  try { await runOne(r, startedAt, st?.active ?? null); } catch (e) { fail(r, String((e as Error)?.message ?? e), startedAt, st?.active ?? null); }
  finally { busy = false; }
  void kickLens();
}

/** at boot: a reading the last process left running goes back in the queue */
export function recoverLens() { for (const r of all("SELECT id FROM readings WHERE status='running'")) { run("UPDATE readings SET status='queued' WHERE id=?", r.id); emit("reading", r.id); } }

function fail(r: Row, err: string, startedAt?: number, executor?: string | null) {
  log("lens", "failed", { id: r.id, err: err.slice(0, 300) });
  const elapsed = startedAt != null ? Date.now() - startedAt : null;
  const refs = [`reading:${r.id}`, ...(r.matter_id ? [`matter:${r.matter_id}`] : [])];
  if (r.requested_by === "job") {
    const n = Number(r.retries ?? 0) + 1, at = Date.now() + RETRY_MS * n;
    if (at < Number(r.ts) + JOB_RETRY_HOURS * 3600_000) {
      run("UPDATE readings SET status='queued', not_before=?, retries=?, error=? WHERE id=?", at, n, err.slice(0, 500), r.id);
      emit("reading", r.id);
      recordTraceAmbient({
        trace_id: `lens:${r.id}`,
        category: "lens",
        actor: executor ?? "lens-runner",
        stage: "retry",
        status: "queued",
        summary: `镜头解读 #${r.id} 失败，已排期第 ${n} 次重试`,
        blocker_reason: `执行出错，等待重试（第 ${n} 次）：${err.slice(0, 240)}`,
        action_hint: "settings:models",
        duration_ms: elapsed,
        refs,
      });
      return;
    }
  }
  run("UPDATE readings SET status='failed', error=?, done_at=? WHERE id=?", err.slice(0, 500), Date.now(), r.id);
  emit("reading", r.id);
  recordTraceAmbient({
    trace_id: `lens:${r.id}`,
    category: "lens",
    actor: executor ?? "lens-runner",
    stage: "finish",
    status: "failed",
    summary: `镜头解读 #${r.id}（${LENSES[r.lens]?.zh ?? r.lens} · ${r.method}）执行失败`,
    blocker_reason: err.slice(0, 300),
    action_hint: "settings:models",
    duration_ms: elapsed,
    refs,
  });
  if (r.requested_by !== "job") notify(r, `【镜头没看成：解读 #${r.id}】${LENSES[r.lens]?.zh ?? r.lens} ${r.method}：${err.slice(0, 200)}\n简单说一声就好。`, "failed");
}

export const chartsDir = (lens: string, version: string) => join(home().agentHome, "self", "charts", lens, version);

function jobOf(r: Row): LensJob {
  const def = LENSES[r.lens]!, m = def.methods[r.method]!;
  const { birth, lenses } = selfLensConf();
  const profile = lenses[r.lens]?.profile ?? {};
  const files: Record<string, string> = {};
  if (m.birth) {
    if (!birthReady(birth)) throw new Error("出生信息不全");
    files["self.yaml"] = JSON.stringify({ birth, chart_input: chartInput(birth as Birth), profile }, null, 2);
  }
  const notes = join(home().agentHome, "self", "lens-notes", `${r.lens}.md`);
  files["lens-notes.md"] = existsSync(notes) ? readFileSync(notes, "utf8") : "（还没有笔记）\n";
  const charts = chartsDir(r.lens, r.profile_version);
  if (existsSync(charts)) for (const f of readdirSync(charts)) files[`charts/${f}`] = readFileSync(join(charts, f), "utf8");
  const matter = r.matter_id ? one("SELECT title FROM matters WHERE id=?", r.matter_id) : undefined;
  const savedCast = (() => {
    if (r.lens !== "liuyao" || typeof r.chart_data_json !== "string") return undefined;
    const parsed = parse<LiuyaoChartData | null>(r.chart_data_json, null);
    return parsed?.kind === "liuyao" && CAST_METHODS[parsed.castMethod] ? parsed.castMethod : undefined;
  })();
  const cast = savedCast ?? (profile.cast && CAST_METHODS[profile.cast] ? profile.cast : "dayan");
  const routine = !!m.horizon && !m.birth;
  const prompt = [
    `现在 ${localNow()}。你是${ownerName()}的「${def.zh}」镜头。用对应的 skill（${def.skills.join("、")}）按它的方法看，最后按要求的格式交回。`,
    `方法：${m.zh}（${r.method}）`,
    r.horizon && r.horizon !== "matter" ? `这是${HORIZON_ZH[r.horizon] ?? r.horizon}看法，时间段：${r.period}。留意点和回看日期都落在这个时间段里。` : "",
    routine ? `这是按时间段的例行起卦：所问之事就是这段时间本身，不用收窄问题。只起一卦，用 ${cast}，不重起。` : "",
    r.lens === "liuyao" && !routine ? `没有别的说法时用 ${cast} 起卦。` : "",
    r.horizon === "day" && r.lens === "liuyao"
      ? [
          "这是每天单独推送给他的【每日一卦 · 周易精读】，他希望借此系统学一点周易知识。看法写到 800～1400 字（留意点 1～2 条，回看点 1 条），按以下 5 块展开：",
          "1. 卦象总览：写清本卦、之卦、互卦、动爻与天/人/地层位，用画面把上下卦及动变过程立起来；",
          "2. 观象拆解：讲透本卦、互卦、之卦各自的卦象含义和过渡逻辑；",
          "3. 原文辞句与白话精讲：引用本卦卦辞、之卦卦辞及关键动爻爻辞原文，逐句白话拆解，并讲清楚按先秦观象系辞规则（静卦/单动/多动贞悔合看/大象校正）为何这样取辞；",
          "4. 落到今天：结合工作、家庭、身体、心，给出一句落地的今日断语与具体留意；",
          "5. 今日周易小课：挑 1 个与本卦直接相关的可迁移周易基础知识（如卦序承接、互卦取法、三才层位、大象辞或常见易学概念），讲透讲活。",
        ].join("\n")
      : r.horizon === "day" ? "写短：看法 300 字以内，留意点 1 条，回看点最多 1 条。" : r.horizon === "week" ? "看法 600 字以内，留意点最多 2 条，回看点最多 2 条。" : "",
    profile.notes ? `对这门镜头的要求：${profile.notes}` : "",
    `问题：${r.question}`,
    matter ? `这是一件事：#${r.matter_id}「${matter.title}」。` : "",
    // W5d: the runner's scripts chart before the session (lens/chart.ts); the session only reads
    m.birth ? "出生信息在 self.yaml。charts/ 里是这个版本的盘（排盘脚本按 chart_input 排的），直接用，不要重排，也不要自己换算。" : "",
    r.lens === "liuyao" ? "卦已经由起卦脚本起好，在 cast.txt 里，按它看，不重起。" : "",
    r.lens === "ziwei" && r.method === "zhanbu" ? "event/ 里是起念此刻的事件盘（脚本排的），按它看。" : "",
    "lens-notes.md 是以前回看这门镜头时的感受笔记，参考它决定怎么说、说多少。",
    "立场：这是一种看法，给人结合生活去感受，不是判决，不打分。写清楚依据。没有网络，也不需要网络。",
  ].filter(Boolean).join("\n");
  return { reading: r, lens: r.lens, method: r.method, skills: def.skills, prompt, files, ...(r.lens === "liuyao" ? { cast } : {}) };
}

async function runOne(r: Row, startedAt?: number, executor?: string | null) {
  if (!LENSES[r.lens]?.methods[r.method]) throw new Error(`没有这门镜头或方法：${r.lens} ${r.method}`);
  const job = jobOf(r);
  const a = await runner!(job);
  if (!a || typeof a.reading !== "string" || a.reading.trim().length < 20) throw new Error("没有交回结果");
  const notice = (a.notice ?? []).map(String).filter((x) => x.trim()).slice(0, 5).map((x) => x.slice(0, 300));
  const claims = (a.claims ?? []).filter((c) => c && typeof c.claim === "string").slice(0, 6)
    .map((c) => ({ claim: c.claim.slice(0, 500), ...(c.revisit_at && DATE.test(c.revisit_at) ? { revisit_at: c.revisit_at } : {}), ...(c.look_for ? { look_for: String(c.look_for).slice(0, 300) } : {}) }));
  const m = LENSES[r.lens]!.methods[r.method]!;
  const charts = chartsDir(r.lens, r.profile_version);
  // frozen chart for this profile_version: only the first time, plain file names only
  let chartRef: string | null = existsSync(charts) ? `self/charts/${r.lens}/${r.profile_version}` : null;
  if (!chartRef && m.birth && a.keep_files && Object.keys(a.keep_files).length) {
    mkdirSync(charts, { recursive: true });
    for (const [name, text] of Object.entries(a.keep_files).slice(0, 8)) {
      if (typeof text !== "string" || text.length > 2_000_000) continue;
      writeFileSync(join(charts, name.replace(/[\/\\]/g, "_").replace(/^\.+/, "_")), text);
    }
    writeFileSync(join(charts, "README.md"), `---\nvisibility: owner\n---\n# ${LENSES[r.lens]!.zh} 事实盘 ${r.profile_version}\n\n冻结版本：排盘参数或出生信息变了会生成新版本，这里不改。来自解读 #${r.id}。\n`);
    chartRef = `self/charts/${r.lens}/${r.profile_version}`;
  }
  const reading = a.reading.slice(0, 6000), nj = JSON.stringify(notice), cj = JSON.stringify(claims);
  const frozen = createHash("sha256").update([reading, nj, cj, chartRef ?? ""].join("\u0000")).digest("hex");
  const interpMode = typeof a.interpretation_mode === "string" && a.interpretation_mode.trim()
    ? a.interpretation_mode.trim()
    : "offline_llm";
  run("UPDATE readings SET status='done', reading=?, notice_json=?, claims_json=?, chart_ref=?, interpretation_mode=?, frozen_hash=?, error=NULL, done_at=? WHERE id=?",
    reading, nj, cj, chartRef, interpMode, frozen, Date.now(), r.id);
  run("INSERT INTO signals(ts, kind, role, value_json, src) VALUES(?,?,?,?,?)", Date.now(), "reading_done", "lens", JSON.stringify({ reading: r.id, lens: r.lens, method: r.method, interpretation_mode: interpMode }), "model");
  emit("reading", r.id);
  recordTraceAmbient({
    trace_id: `lens:${r.id}`,
    category: "lens",
    actor: executor ?? "lens-runner",
    stage: "finish",
    status: "done",
    summary: `镜头解读 #${r.id}（${LENSES[r.lens]!.zh} · ${r.method}）已完成并落账（${claims.length} 条回看点）`,
    duration_ms: startedAt != null ? Date.now() - startedAt : null,
    refs: [`reading:${r.id}`, ...(r.matter_id ? [`matter:${r.matter_id}`] : [])],
    detail: { lens: r.lens, method: r.method, interpretation_mode: interpMode, claims_count: claims.length, notice_count: notice.length, frozen: true },
  });
  void appendJournal(`解读 #${r.id}（${LENSES[r.lens]!.zh} ${r.method}${r.period ? ` ${r.period}` : ""}）写下：${notice.join("；") || reading.slice(0, 120)}`, { src: "lens" });
  log("lens", "done", { id: r.id, mode: interpMode, claims: claims.length });
  if (r.requested_by !== "job") {
    const done = one("SELECT * FROM readings WHERE id=?", r.id);
    const lane = String(r.origin_lane ?? OWNER_LANE);
    // R1 (§读5.1): the whole view only where I read alone; elsewhere a line or two, the rest waits for my DM / a client
    const body = seesPersonal(lane) ? readingText(done) : guardText("summary", readingText(done));
    notify(r, `【镜头结果：解读 #${r.id}】下面是${LENSES[r.lens]!.zh}的看法，已经写进解读账本（写下后不改）。\n\n${body}\n\n怎么说：这是一种看法，结合生活去感受，不是结论。${seesPersonal(lane) ? "这里是私聊或客户端，可以直接给看。" : "这里不是私聊：只说一两句留意点，全文请到私聊或客户端看。"}到了回看日期，复盘时会拿出来。`, "done");
  } else if (r.horizon === "day" && r.lens === "liuyao") {
    const done = one("SELECT * FROM readings WHERE id=?", r.id);
    const turn = ownerTurn("job@lens");
    const lane = turn.lane ?? OWNER_LANE;
    const body = seesPersonal(lane) ? readingText(done) : guardText("summary", readingText(done));
    const msg = `【每日一卦 · 周易精读：解读 #${r.id}（${r.period ?? today()}）】下面是今早单独推送的${LENSES[r.lens]!.zh}深度解读，已经写进解读账本（写下后不改）。\n\n${body}\n\n怎么说：把上面的卦象总览、观象拆解、原文辞句与白话精讲、今日留意以及「今日周易小课」完整、有层次地直接发给用户，不要过度压缩；结尾简短注明这是一种看法，结合生活去感受，不打分。`;
    const now = Date.now();
    if (inNightWindow(now)) {
      addFollowup({ lane, turn, due: nightEnd(now), note: msg, by: "agent" });
    } else {
      ingest(db(), { lane, kind: "timer", source: "lens", source_msg_id: `${r.id}:done`, turn, payload: { text: msg, ts: now, quota: false }, ts: now });
      kickInbox();
    }
  }
}

function notify(r: Row, text: string, state: string) {
  ingest(db(), { lane: r.origin_lane ?? OWNER_LANE, kind: "timer", source: "lens", source_msg_id: `${r.id}:${state}`,
    turn: parse(r.origin_turn_json, undefined), payload: { text, ts: Date.now(), quota: false }, ts: Date.now() });
  kickInbox();
}

// ───────────── periods and the routine jobs ─────────────

const PERIOD_ASK: Record<string, (p: string) => string> = {
  day: (p) => `${p} 这一天最该留意什么（工作、家庭、身体、心）`,
  week: (p) => `${p} 这一周最该留意什么（工作、家庭、身体、心）`,
  month: (p) => `${p} 这个月整体的留意点（工作、家庭、身体、心）`,
  year: (p) => `${p} 这一年整体的主线节奏与留意点（工作、家庭、身体、心）`,
};
/** which period a job firing now is about. On Sunday the week job looks at the coming week, like the Sunday review. */
export function periodFor(horizon: "day" | "week" | "month" | "year", now = Date.now()): string {
  if (horizon === "day") return today(now);
  if (horizon === "month") return monthOf(now);
  if (horizon === "year") return today(now).slice(0, 4);
  return isoWeek(new Date(`${today(now)}T12:00:00Z`).getUTCDay() === 0 ? now + 2 * 86400_000 : now);
}

/** jobs lens_day / lens_week / lens_month: every lens with a method for this horizon and the data it needs; silent */
export function queueHorizonReadings(horizon: "day" | "week" | "month", now = Date.now()): number[] {
  const period = periodFor(horizon, now), ids: number[] = [];
  const { birth, lenses } = selfLensConf();
  for (const [lens, def] of Object.entries(LENSES)) for (const [method, m] of Object.entries(def.methods)) {
    if (m.horizon !== horizon || lenses[lens]?.enabled === false || (m.birth && !birthReady(birth))) continue;
    // mode: "auto" uses a ready deep runner when available, or completes immediately via local_engine out-of-the-box
    try { ids.push(requestReading({ lens, method, question: PERIOD_ASK[horizon]!(period), period, mode: "auto", requestedBy: "job" })); }
    catch (e) { log("lens", "period reading skipped", { lens, method, err: String((e as Error)?.message ?? e).slice(0, 120) }); }
  }
  return ids;
}

/** GET /api/v1/lenses */
export function lensList(): LensInfo[] {
  const { birth, lenses } = selfLensConf();
  const ready = birthReady(birth);
  return Object.entries(LENSES).map(([id, d]) => {
    const methodList = Object.values(d.methods);
    const needs = methodList.some((m) => m.birth);
    const allNeedBirth = methodList.every((m) => m.birth);
    const on = lenses[id]?.enabled !== false;
    let why: string | null = null;
    if (!on) {
      why = "在出生信息页关掉了";
    } else if (d.builtin) {
      // Built-in deterministic engines + calm local baseline interpreter always work out of the box;
      // only lenses whose methods ALL require birth data wait for birth info.
      why = allNeedBirth && !ready ? "填写出生信息后即可排盘" : null;
    } else {
      const wait = runner ? notReady() : null;
      why = !runner ? "镜头的运行环境还没接上（解读会排着，接上后才出结果）"
        : wait ? `${wait}（解读会排着，好了再出结果）`
        : needs && !ready ? "填写出生信息后即可排盘" : null;
    }
    return {
      id,
      name: d.zh,
      on,
      needs_birth: needs,
      methods: Object.keys(d.methods),
      unavailable: why,
      builtin: d.builtin,
      methods_meta: Object.entries(d.methods).map(([mid, m]) => ({
        id: mid,
        label: m.label,
        needs_birth: m.birth,
        description: m.zh,
      })),
    };
  });
}
