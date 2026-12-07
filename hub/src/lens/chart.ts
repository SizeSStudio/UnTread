// 确定性脚本排盘 (DESIGN §参3): the chart / cast scripts of the read-only lens plugin (deploy/lens) run here as child
// processes before the lens session, so no model computes a chart and the session needs no shell. Birth data reaches
// a script on stdin — a small wrapper sets argv inside the child — never on a command line that other accounts on the
// machine can read in /proc ※. The child gets a bare environment (PATH, a scratch HOME) and a scratch cwd.
// No plugin, or a script that fails: the reading fails with that reason (a model never stands in for the script).
import { execFile } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, statSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { birthReady, type Birth } from "../config/birth.ts";
import { localStamp } from "../time.ts";
import {
  buildBaziChart,
  buildZiweiChart,
  buildZiweiZhanbu,
  castLiuyao,
  type ChartData,
  type LiuyaoCastMethod,
  type LiuyaoChartData,
  type ZiweiChartData,
} from "./engines/index.ts";
import type { LensJob } from "./lens.ts";

const SCRIPTS = {
  liuyao: "skills/liuyao-guanxiang/scripts/qigua.mjs",
  ziwei: "skills/ziwei-chart/dist/src/cli/ziwei-chart.js",
} as const;
const USER_SKILL_ROOTS = [".agents", ".claude", ".gemini", ".codex"] as const;
const VALID_CAST_METHODS = new Set<LiuyaoCastMethod>(["dayan", "coins", "time", "random"]);
const DATE_ONLY_RE = /^\d{4}-\d{2}-\d{2}$/;
const MONTH_ONLY_RE = /^\d{4}-\d{2}$/;
const YEAR_ONLY_RE = /^\d{4}$/;
const TIMEOUT_MS = 60_000;
const FILE_MAX = 2_000_000;
const KB_FILE_LIMIT = 120;

const hasAnyLensScript = (dir: string): boolean => Object.values(SCRIPTS).some((rel) => existsSync(join(dir, rel)));

/** Normalize date-only "YYYY-MM-DD" strings to noon ("YYYY-MM-DD 12:00") for engines expecting datetime strings. */
export function normalizeLensTimestamp(input?: string | Date): string | Date | undefined {
  if (input instanceof Date) return input;
  if (typeof input !== "string") return undefined;
  const s = input.trim();
  if (!s) return undefined;
  return DATE_ONLY_RE.test(s) ? `${s} 12:00` : s;
}

/** Normalize optional targetDate ("YYYY-MM" -> "YYYY-MM-15", "YYYY" -> "YYYY-06-15") for Bazi / Ziwei chart engines. */
function normalizeTargetDate(input?: string | Date): string | Date | undefined {
  if (input instanceof Date) return input;
  if (typeof input !== "string") return undefined;
  const s = input.trim();
  if (!s) return undefined;
  if (MONTH_ONLY_RE.test(s)) return `${s}-15`;
  if (YEAR_ONLY_RE.test(s)) return `${s}-06-15`;
  return s;
}

export interface ComputeLensChartOptions {
  lens: string;
  method?: string;
  birth?: Birth | null;
  question?: string;
  castMethod?: string;
  targetDate?: string | Date;
  seed?: string | number;
  now?: number;
  /** Optional directory to persist frozen natal chart.txt / chart.json / README.md when not already frozen. */
  freezeDir?: string;
  /** Relative chart_ref string returned when freezeDir is provided (e.g. self/charts/bazi/<ver>). */
  chartRefPath?: string;
  /** Optional reading id & lens display name for README.md metadata. */
  readingId?: number;
  lensLabel?: string;
  profileVersion?: string;
}

export interface ComputedLensChart {
  text: string;
  chartData: ChartData;
  chartRef?: string;
  source: "plugin" | "builtin";
}

function toCastMethod(raw?: string): LiuyaoCastMethod {
  return raw && VALID_CAST_METHODS.has(raw as LiuyaoCastMethod) ? (raw as LiuyaoCastMethod) : "dayan";
}

/**
 * Unified synchronous deterministic chart computation backed by UnTread's built-in engines
 * (Bazi, Ziwei/Zhanbu, Liuyao). Zero network, zero subprocess.
 */
export function computeLensChart(opts: ComputeLensChartOptions): ComputedLensChart {
  const lens = opts.lens;
  const method = opts.method ?? (lens === "bazi" ? "natal" : lens === "ziwei" ? "zhanbu" : "cast");
  const nowDate = opts.now != null ? new Date(opts.now) : new Date();
  let text: string;
  let chartData: ChartData;

  if (lens === "bazi") {
    if (!birthReady(opts.birth)) throw new ChartError("出生信息不全，排不了八字盘");
    const out = buildBaziChart(opts.birth, { targetDate: normalizeTargetDate(opts.targetDate) ?? nowDate });
    text = out.text;
    chartData = out.chartData;
  } else if (lens === "ziwei") {
    if (method === "zhanbu") {
      const ts = opts.targetDate !== undefined
        ? normalizeLensTimestamp(opts.targetDate)
        : opts.now != null
          ? localStamp(opts.now).slice(0, 16)
          : undefined;
      const out = buildZiweiZhanbu({
        timestamp: ts,
        seed: opts.seed,
        longitude: opts.birth?.longitude,
        timezone: opts.birth?.timezone,
        place: opts.birth?.place,
      });
      text = out.text;
      chartData = out.chartData;
    } else {
      if (!birthReady(opts.birth)) throw new ChartError("出生信息不全，排不了紫微命盘");
      const out = buildZiweiChart(opts.birth, {
        mode: method === "month" ? "month" : "natal",
        targetDate: normalizeTargetDate(opts.targetDate) ?? nowDate,
      });
      text = out.text;
      chartData = out.chartData;
    }
  } else if (lens === "liuyao") {
    const ts = opts.targetDate !== undefined
      ? normalizeLensTimestamp(opts.targetDate)
      : opts.now != null
        ? localStamp(opts.now).slice(0, 16)
        : undefined;
    const out = castLiuyao({
      method: toCastMethod(opts.castMethod),
      question: opts.question,
      timestamp: ts,
      seed: opts.seed,
      longitude: opts.birth?.longitude,
      timezone: opts.birth?.timezone,
    });
    text = out.text;
    chartData = out.chartData;
  } else {
    throw new ChartError(`不支持的内置排盘镜头：${lens}`);
  }

  let chartRef: string | undefined;
  if (opts.freezeDir && opts.chartRefPath) {
    if (!existsSync(opts.freezeDir)) {
      mkdirSync(opts.freezeDir, { recursive: true });
      writeFileSync(join(opts.freezeDir, "chart.txt"), text);
      writeFileSync(join(opts.freezeDir, "chart.json"), JSON.stringify(chartData, null, 2));
      const label = opts.lensLabel ?? lens;
      const ver = opts.profileVersion ?? "";
      const fromNote = opts.readingId != null ? `来自解读 #${opts.readingId}。` : "";
      writeFileSync(
        join(opts.freezeDir, "README.md"),
        `---\nvisibility: owner\n---\n# ${label} 事实盘 ${ver}\n\n冻结版本：排盘参数或出生信息变了会生成新版本，这里不改。${fromNote}\n`,
      );
    }
    chartRef = opts.chartRefPath;
  }

  return { text, chartData, ...(chartRef ? { chartRef } : {}), source: "builtin" };
}

/**
 * Candidate plugin / local skill roots in priority order:
 *   1) Explicit UT_LENS_PLUGIN / SBOT_LENS_PLUGIN
 *   2) Read-only system plugin dirs (/opt/ut/plugins/ut-lens, /opt/sbot/plugins/sbot-lens)
 *   3) Hub home plugin dirs ($UT_HOME/plugins/ut-lens, $SBOT_HOME/plugins/sbot-lens)
 *   4) User-installed local agent skill roots (~/.agents, ~/.claude, ~/.gemini, ~/.codex)
 */
export function pluginCandidates(env: NodeJS.ProcessEnv = process.env): string[] {
  const out: string[] = [];
  const add = (p?: string) => { if (p && !out.includes(p)) out.push(p); };
  add(env.UT_LENS_PLUGIN);
  add(env.SBOT_LENS_PLUGIN);
  add("/opt/ut/plugins/ut-lens");
  add("/opt/sbot/plugins/sbot-lens");
  if (env.UT_HOME) add(join(env.UT_HOME, "plugins", "ut-lens"));
  if (env.SBOT_HOME) add(join(env.SBOT_HOME, "plugins", "sbot-lens"));
  const userHome = env.HOME || (env === process.env ? homedir() : "");
  if (userHome) {
    for (const sub of USER_SKILL_ROOTS) add(join(userHome, sub));
  }
  return out;
}

export const pluginDir = (env: NodeJS.ProcessEnv = process.env): string => {
  if (env.UT_LENS_PLUGIN) return env.UT_LENS_PLUGIN;
  if (env.SBOT_LENS_PLUGIN) return env.SBOT_LENS_PLUGIN;
  for (const dir of pluginCandidates(env)) {
    if (hasAnyLensScript(dir)) return dir;
  }
  return existsSync("/opt/ut/plugins/ut-lens") ? "/opt/ut/plugins/ut-lens" : "/opt/sbot/plugins/sbot-lens";
};

export function pluginVersion(dir = pluginDir()): string {
  try {
    const v = JSON.parse(readFileSync(join(dir, ".claude-plugin", "plugin.json"), "utf8")).version;
    if (v) return String(v);
  } catch {}
  try {
    const v = JSON.parse(readFileSync(join(dir, "skills", "ziwei-chart", "package.json"), "utf8")).version;
    if (v) return `local-${v}`;
  } catch {}
  return hasAnyLensScript(dir) ? "local" : "?";
}

function resolveScript(lens: keyof typeof SCRIPTS, explicitPlugin?: string, env: NodeJS.ProcessEnv = process.env): string | null {
  const rel = SCRIPTS[lens];
  const roots = explicitPlugin ? [explicitPlugin] : pluginCandidates(env);
  for (const root of roots) {
    const p = join(root, rel);
    if (existsSync(p)) return p;
  }
  return null;
}

// reads {script, args} from stdin, then runs the script as if started with those args. An ES module script (qigua.mjs)
// runs on import; a CommonJS one (ziwei-chart.js) only runs under `require.main === module`, so its runCli is called.
const WRAP = `const c=[];for await(const x of process.stdin)c.push(x);const{script,args}=JSON.parse(Buffer.concat(c).toString("utf8"));`
  + `process.argv=[process.argv[0],script,...args];const{pathToFileURL}=await import("node:url");const m=await import(pathToFileURL(script).href);`
  + `const cli=m.runCli??m.default?.runCli;if(typeof cli==="function"){try{process.exitCode=(await cli(args))??0}catch(e){console.error(String(e?.message??e));process.exitCode=1}}`;

export class ChartError extends Error {}

function runScript(script: string, args: string[], cwd: string): Promise<string> {
  return new Promise((ok, bad) => {
    const child = execFile(process.execPath, ["--input-type=module", "-e", WRAP], {
      cwd, timeout: TIMEOUT_MS, maxBuffer: 4 * 1024 * 1024, encoding: "utf8",
      env: { PATH: process.env.PATH ?? "/usr/bin:/bin", HOME: cwd, LANG: "C.UTF-8", TZ: process.env.TZ ?? "Asia/Shanghai" },
    }, (err, stdout, stderr) => {
      if (err) return bad(new ChartError(`排盘脚本出错：${String(stderr || err.message).trim().slice(0, 300)}`));
      ok(stdout);
    });
    child.stdin?.end(JSON.stringify({ script, args }));
  });
}

/** text files the script left in its out dir (charts), plain names only */
function outFiles(dir: string, prefix: string): Record<string, string> {
  const out: Record<string, string> = {};
  if (!existsSync(dir)) return out;
  for (const f of readdirSync(dir)) {
    const p = join(dir, f);
    // text and json only: the html rendering is for people, the session reads chart.txt / chart.json
    if (!statSync(p).isFile() || statSync(p).size > FILE_MAX || !/\.(json|md|txt)$/i.test(f)) continue;
    out[`${prefix}${f.replace(/[\/\\]/g, "_")}`] = readFileSync(p, "utf8");
  }
  return out;
}

function birthFromJobSelfYaml(raw?: string): Birth | null {
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as {
      birth?: Birth;
      chart_input?: { datetime?: string; longitude?: number; gender?: "male" | "female"; timezone?: number; place?: string };
    } | null;
    if (birthReady(parsed?.birth)) return parsed.birth;
    const ci = parsed?.chart_input;
    if (ci?.datetime && typeof ci.longitude === "number" && (ci.gender === "male" || ci.gender === "female")) {
      const m = /^(\d{4}-\d{2}-\d{2})[ T](\d{2}:\d{2})/.exec(ci.datetime);
      if (m) {
        const synthesized: Birth = {
          calendar: "solar",
          date: m[1]!,
          time: m[2]!,
          gender: ci.gender,
          longitude: ci.longitude,
          ...(ci.timezone != null ? { timezone: ci.timezone } : {}),
          ...(ci.place ? { place: ci.place } : {}),
        };
        if (birthReady(synthesized)) return synthesized;
      }
    }
  } catch { /* ignore */ }
  return null;
}

function targetDateForJob(job: LensJob, now?: number): string | Date | undefined {
  const period = typeof job.reading?.period === "string" ? job.reading.period : "";
  if (/^\d{4}-\d{2}-\d{2}$/.test(period)) return period;
  if (/^\d{4}-\d{2}$/.test(period)) return `${period}-15`;
  if (/^\d{4}$/.test(period)) return `${period}-06-15`;
  return now != null ? new Date(now) : undefined;
}

function builtinChartFiles(
  job: LensJob,
  o: { cast?: string; now?: number } = {},
): { files: Record<string, string>; charts: Record<string, string> } {
  const hasFrozen = Object.keys(job.files).some((k) => k.startsWith("charts/"));
  if (job.lens === "liuyao") {
    // Reuse precomputed lines + castTime when requestReading already persisted chart_data_json so the offline LLM
    // interprets the exact same hexagram rendered in the UI.
    let existing: LiuyaoChartData | undefined;
    if (typeof job.reading?.chart_data_json === "string" && job.reading.chart_data_json) {
      try {
        const parsed = JSON.parse(job.reading.chart_data_json) as LiuyaoChartData;
        if (parsed?.kind === "liuyao" && Array.isArray(parsed.lines) && parsed.lines.length === 6) existing = parsed;
      } catch { /* ignore */ }
    }
    const out = existing
      ? castLiuyao({
          method: toCastMethod(existing.castMethod),
          question: String(job.reading.question ?? existing.question ?? "").slice(0, 500),
          timestamp: normalizeLensTimestamp(existing.castTime),
          lines: existing.lines.map((l) => l.value),
        })
      : computeLensChart({
          lens: "liuyao",
          method: job.method,
          question: String(job.reading.question ?? "").slice(0, 500),
          castMethod: o.cast ?? job.cast ?? "dayan",
          now: o.now,
        });
    const chartJson = JSON.stringify(out.chartData, null, 2);
    return { files: { "cast.txt": out.text, "cast.json": chartJson }, charts: {} };
  }

  if (job.lens === "ziwei" && job.method === "zhanbu") {
    const readingTs = typeof job.reading?.ts === "number" && Number.isFinite(job.reading.ts)
      ? localStamp(job.reading.ts).slice(0, 16)
      : undefined;
    let existingTime: string | undefined;
    if (!readingTs && typeof job.reading?.chart_data_json === "string" && job.reading.chart_data_json) {
      try {
        const parsed = JSON.parse(job.reading.chart_data_json) as ZiweiChartData;
        if (parsed?.kind === "ziwei" && parsed.trueSolarTime) existingTime = parsed.trueSolarTime;
      } catch { /* ignore */ }
    }
    const out = computeLensChart({
      lens: "ziwei",
      method: "zhanbu",
      targetDate: readingTs ?? existingTime ?? (o.now != null ? localStamp(o.now).slice(0, 16) : undefined),
      now: o.now,
    });
    return { files: { "event/chart.txt": out.text, "event/chart.json": JSON.stringify(out.chartData, null, 2) }, charts: {} };
  }

  if (hasFrozen) return { files: {}, charts: {} };
  const birth = birthFromJobSelfYaml(job.files["self.yaml"]);
  if (!birth) throw new ChartError("出生信息不全，排不了盘");
  const out = computeLensChart({
    lens: job.lens,
    method: job.method,
    birth,
    targetDate: targetDateForJob(job, o.now),
    now: o.now,
  });
  const charts = { "chart.txt": out.text, "chart.json": JSON.stringify(out.chartData, null, 2) };
  return { files: { "charts/chart.txt": charts["chart.txt"], "charts/chart.json": charts["chart.json"] }, charts };
}

/**
 * The deterministic part of one lens job: what external plugin scripts (when installed) or built-in engines computed, as kb files.
 *   bazi (birth, no frozen)      → charts/* (built-in Bazi engine; frozen by lens.ts for this version)
 *   liuyao (every method)        → cast.txt (external qigua.mjs or built-in Liuyao engine)
 *   ziwei with birth, no frozen  → charts/* (external ziwei-chart or built-in Ziwei engine; frozen per version)
 *   ziwei zhanbu                 → event/* (external ziwei-chart or built-in Ziwei Zhanbu engine)
 */
export async function chartFiles(
  job: LensJob,
  o: { plugin?: string; cast?: string; now?: number; env?: NodeJS.ProcessEnv; allowBuiltinFallback?: boolean } = {},
): Promise<{ files: Record<string, string>; charts: Record<string, string> }> {
  if (job.lens === "bazi") {
    return builtinChartFiles(job, { cast: o.cast, now: o.now });
  }
  const lens = job.lens as keyof typeof SCRIPTS;
  const rel = SCRIPTS[lens];
  if (!rel) return { files: {}, charts: {} };
  const found = resolveScript(lens, o.plugin, o.env);
  if (!found) {
    // Explicit plugin dir stays strictly isolated unless caller opts into built-in fallback (lens-chart.test.ts contract).
    if (o.plugin && !o.allowBuiltinFallback) {
      throw new ChartError(`这台主上没有排盘脚本（${rel}）：未找到镜头插件（deploy/lens / UT_LENS_PLUGIN）或本机 ~/.agents/skills/`);
    }
    return builtinChartFiles(job, { cast: o.cast, now: o.now });
  }
  // Resolve symlinks so ESM CLI guards (`fileURLToPath(import.meta.url) === process.argv[1]`) match under ~/.agents/skills/*.
  const script = realpathSync(found);
  const scratch = mkdtempSync(join(tmpdir(), "sbot-chart-"));
  try {
    if (lens === "liuyao") {
      const cast = o.cast ?? job.cast ?? "dayan";
      const text = await runScript(script, [cast, "--q", String(job.reading.question ?? "").slice(0, 500), "--hu", "--text"], scratch);
      if (!text.trim()) throw new ChartError("起卦脚本没有输出");
      return { files: { "cast.txt": text }, charts: {} };
    }
    const hasFrozen = Object.keys(job.files).some((k) => k.startsWith("charts/"));
    if (job.method === "zhanbu") {
      const out = join(scratch, "event");
      await runScript(script, ["build", "--datetime", localStamp(o.now).slice(0, 16), "--profile", "random-event", "--gender", "male", "--out-dir", out], scratch);
      const files = outFiles(out, "event/");
      if (!Object.keys(files).length) throw new ChartError("紫占的盘没排出来");
      return { files, charts: {} };
    }
    if (hasFrozen) return { files: {}, charts: {} };
    const self = JSON.parse(job.files["self.yaml"] ?? "null") as { chart_input?: { datetime: string; longitude: number; gender: string; timezone?: number } } | null;
    const ci = self?.chart_input;
    if (!ci) throw new ChartError("出生信息不全，排不了盘");
    const out = join(scratch, "charts");
    await runScript(script, ["build", "--datetime", ci.datetime, "--longitude", String(ci.longitude), "--gender", ci.gender,
      ...(ci.timezone != null && ci.timezone !== 8 ? ["--timezone", String(ci.timezone)] : []), "--out-dir", out], scratch);
    const charts = outFiles(out, "");
    if (!Object.keys(charts).length) throw new ChartError("命盘没排出来");
    return { files: Object.fromEntries(Object.entries(charts).map(([k, v]) => [`charts/${k}`, v])), charts };
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
}

/** the lens skills' own text (SKILL.md, references, templates) as kb files skills/<name>/… — read-only, small text only */
export function skillFiles(skills: string[], explicitPlugin?: string, env: NodeJS.ProcessEnv = process.env): Record<string, string> {
  const out: Record<string, string> = {};
  const roots = explicitPlugin ? [explicitPlugin] : pluginCandidates(env);
  for (const s of skills) {
    const name = s.split(":").pop()!;
    let base: string | null = null;
    for (const root of roots) {
      const cand = join(root, "skills", name);
      if (existsSync(cand)) { base = cand; break; }
    }
    if (!base) continue;
    const walk = (dir: string, rel: string, depth: number) => {
      for (const f of readdirSync(dir)) {
        const p = join(dir, f), r = rel ? `${rel}/${f}` : f;
        const st = statSync(p);
        if (st.isDirectory()) { if (depth < 2 && ["references", "templates"].includes(rel ? rel.split("/")[0]! : f)) walk(p, r, depth + 1); continue; }
        if (/\.(md|txt)$/i.test(f) && st.size <= 200_000) out[`skills/${name}/${r}`] = readFileSync(p, "utf8");
      }
    };
    walk(base, "", 0);
  }
  return out;
}

/**
 * Optional read-only KB markdown files (`kb/...`) exposed to offline `lens_read` sessions for lenses that consult
 * reference pages (e.g. ziwei star/palace/method docs). Skips dotfiles and `_reference`; stays isolated when
 * `explicitPlugin` is supplied.
 */
export function kbFiles(lens: string, explicitPlugin?: string, env: NodeJS.ProcessEnv = process.env): Record<string, string> {
  if (lens !== "ziwei") return {};
  const kbRoots: string[] = [];
  const add = (p?: string) => { if (p && !kbRoots.includes(p)) kbRoots.push(p); };
  if (explicitPlugin) {
    add(join(explicitPlugin, "kb"));
  } else {
    add(env.UT_LENS_KB);
    add(env.SBOT_LENS_KB);
    for (const root of pluginCandidates(env)) add(join(root, "kb"));
  }
  const base = kbRoots.find((d) => existsSync(d));
  if (!base) return {};
  const out: Record<string, string> = {};
  let count = 0;
  const walk = (dir: string, rel: string, depth: number) => {
    if (count >= KB_FILE_LIMIT) return;
    for (const f of readdirSync(dir)) {
      if (count >= KB_FILE_LIMIT) return;
      if (f.startsWith(".") || f === "_reference") continue;
      const p = join(dir, f), r = rel ? `${rel}/${f}` : f;
      const st = statSync(p);
      if (st.isDirectory()) { if (depth < 4) walk(p, r, depth + 1); continue; }
      if (/\.(md|txt)$/i.test(f) && st.size <= 200_000) {
        out[`kb/${r}`] = readFileSync(p, "utf8");
        count++;
      }
    }
  };
  walk(base, "", 0);
  return out;
}
