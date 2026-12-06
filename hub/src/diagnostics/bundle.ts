// One-click sanitized diagnostics bundle builder, usable both online (Hub API) and offline (`ut diagnose --bundle`).
// Includes runtime/build version, store overview, grouped problems, latest 2,000 scrubbed log entries, ut.db
// PRAGMA user_version, data-directory disk usage breakdown, recent action_traces summary, and macOS .ips crash names.
// Replaces $HOME with `~` everywhere; NEVER includes ut.db conversation content, secrets.env, or raw config values.
import { existsSync, lstatSync, readdirSync, readFileSync } from "node:fs";
import { homedir, release as osRelease } from "node:os";
import { dirname, join, resolve } from "node:path";
import process from "node:process";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";
import { scanDirSafe } from "../storage.ts";
import { listMacCrashReports } from "./pulse.ts";
import {
  openDiagnosticsReadOnly,
  scrubDiagnosticText,
  type DiagnosticsLogEntry,
  type DiagnosticsOverview,
  type DiagnosticsProblem,
  type DiagnosticsStore,
} from "./store.ts";

const MAX_BUNDLE_LOGS = 2000;
const MAX_BUNDLE_PROBLEMS = 200;
const MAX_BUNDLE_TRACES = 50;

const HERE = dirname(fileURLToPath(import.meta.url));
const HUB_DIR = resolve(HERE, "..", "..");
const REPO_DIR = resolve(HUB_DIR, "..");

export interface DiagnosticsBundleInput {
  dataDir: string;
  /** Optional live DiagnosticsStore (online mode). When omitted, opens `<dataDir>/logs.sqlite` read-only. */
  store?: DiagnosticsStore;
  /** Optional explicit path to `ut.db` (defaults to `<dataDir>/db/ut.db`, falling back to `sbot.db`). */
  dbPath?: string;
  /** Optional app/release root for reading `REVISION` and `hub/package.json`. */
  appDir?: string;
  /** Override current timestamp (for deterministic tests). */
  now?: number;
  /** Override platform (for macOS crash report tests). */
  platform?: NodeJS.Platform;
  /** Override macOS DiagnosticReports directory (for tests). */
  crashReportsDir?: string;
  /** Override `$HOME` directory to sanitize (defaults to `os.homedir()`). */
  homeDir?: string;
  /** Whether to include scrubbed log entries (default: true). */
  includeLogs?: boolean;
  /** Whether to include recent action_traces summary (default: true). */
  includeTraces?: boolean;
  /** Optional lookback hours filter for logs and problems. */
  hours?: number;
}

export interface BundleRuntimeInfo {
  hub_version: string;
  hub_sha: string;
  node: string;
  platform: NodeJS.Platform;
  arch: string;
  os_release: string;
  uptime_s: number;
}

export interface BundleDatabaseInfo {
  exists: boolean;
  path: string;
  user_version: number | null;
  bytes: number;
  wal_bytes: number;
  shm_bytes: number;
  db_mark: string | null;
  error?: string;
}

export interface BundleDiskEntry {
  name: string;
  bytes: number;
  files: number;
  truncated: boolean;
}

export interface BundleDiskUsage {
  data_dir: string;
  total_bytes: number;
  entries: BundleDiskEntry[];
}

export interface BundleTraceItem {
  trace_id: string;
  category: string;
  stage: string;
  status: string;
  summary: string;
  blocker_reason: string | null;
  action_hint: string | null;
  duration_ms: number | null;
  ts: number;
}

export interface BundleActionTracesSummary {
  available: boolean;
  counts: {
    total: number;
    queued: number;
    running: number;
    blocked: number;
    done: number;
    failed: number;
    by_category: Record<string, number>;
  };
  recent: BundleTraceItem[];
  error?: string;
}

export interface DiagnosticsBundle {
  schema_version: 1;
  generated_at: string;
  runtime: BundleRuntimeInfo;
  overview: DiagnosticsOverview;
  problems: DiagnosticsProblem[];
  logs: DiagnosticsLogEntry[];
  database: BundleDatabaseInfo;
  disk_usage: BundleDiskUsage;
  action_traces: BundleActionTracesSummary;
  crash_reports: string[];
}

export interface DiagnosticsBundleOutput {
  filename: string;
  json: string;
  bytes: number;
  bundle: DiagnosticsBundle;
}

function readRuntimeInfo(appDir: string, platform: NodeJS.Platform): BundleRuntimeInfo {
  let hubVersion = "0.0.0";
  for (const candidate of [join(appDir, "hub", "package.json"), join(HUB_DIR, "package.json")]) {
    if (!existsSync(candidate)) continue;
    try {
      const parsed = JSON.parse(readFileSync(candidate, "utf8")) as { version?: unknown };
      if (typeof parsed.version === "string" && parsed.version) {
        hubVersion = parsed.version;
        break;
      }
    } catch {
      // keep default
    }
  }

  let hubSha = "dev";
  const revFile = join(appDir, "REVISION");
  if (existsSync(revFile)) {
    try {
      const firstLine = readFileSync(revFile, "utf8").trim().split("\n")[0]?.trim();
      if (firstLine) hubSha = firstLine;
    } catch {
      // keep "dev"
    }
  }

  return {
    hub_version: hubVersion,
    hub_sha: hubSha,
    node: process.version,
    platform,
    arch: process.arch,
    os_release: osRelease(),
    uptime_s: Math.max(0, Math.round(process.uptime())),
  };
}

function resolveDbPath(dataDir: string, explicit?: string): string {
  if (explicit) return explicit;
  const utDb = join(dataDir, "db", "ut.db");
  if (existsSync(utDb)) return utDb;
  const sbotDb = join(dataDir, "db", "sbot.db");
  if (existsSync(sbotDb)) return sbotDb;
  return utDb;
}

function fileSizeSafe(path: string): number {
  try {
    const st = lstatSync(path);
    return st.isFile() ? st.size : 0;
  } catch {
    return 0;
  }
}

function inspectDatabaseAndTraces(dbPath: string): {
  database: BundleDatabaseInfo;
  action_traces: BundleActionTracesSummary;
} {
  const emptyCounts = () => ({
    total: 0,
    queued: 0,
    running: 0,
    blocked: 0,
    done: 0,
    failed: 0,
    by_category: {} as Record<string, number>,
  });

  if (!existsSync(dbPath)) {
    return {
      database: {
        exists: false,
        path: dbPath,
        user_version: null,
        bytes: 0,
        wal_bytes: 0,
        shm_bytes: 0,
        db_mark: null,
      },
      action_traces: {
        available: false,
        counts: emptyCounts(),
        recent: [],
      },
    };
  }

  const baseInfo: BundleDatabaseInfo = {
    exists: true,
    path: dbPath,
    user_version: null,
    bytes: fileSizeSafe(dbPath),
    wal_bytes: fileSizeSafe(`${dbPath}-wal`),
    shm_bytes: fileSizeSafe(`${dbPath}-shm`),
    db_mark: null,
  };

  let db: DatabaseSync | null = null;
  try {
    db = new DatabaseSync(dbPath, { readOnly: true });
    db.exec("PRAGMA busy_timeout = 1000;");

    const verRow = db.prepare("PRAGMA user_version").get() as { user_version?: number } | undefined;
    baseInfo.user_version = verRow?.user_version !== undefined ? Number(verRow.user_version) : null;

    // Optional WAL mark counter from kv (metadata counter only, never user data or secrets)
    const hasKv = db
      .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'kv'")
      .get() as { name?: string } | undefined;
    if (hasKv?.name === "kv") {
      const markRow = db.prepare("SELECT v FROM kv WHERE k = 'db.mark'").get() as { v?: string } | undefined;
      if (typeof markRow?.v === "string") baseInfo.db_mark = markRow.v;
    }

    const hasTraces = db
      .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'action_traces'")
      .get() as { name?: string } | undefined;
    if (hasTraces?.name !== "action_traces") {
      return {
        database: baseInfo,
        action_traces: { available: false, counts: emptyCounts(), recent: [] },
      };
    }

    const counts = emptyCounts();
    const countRows = db
      .prepare(
        `SELECT status, category, COUNT(*) AS n
           FROM action_traces
          WHERE id IN (SELECT MAX(id) FROM action_traces GROUP BY trace_id)
          GROUP BY status, category`,
      )
      .all() as unknown as Array<{ status: string; category: string; n: number }>;

    for (const r of countRows) {
      const n = Number(r.n ?? 0);
      const st = String(r.status);
      const cat = String(r.category);
      counts.total += n;
      counts.by_category[cat] = (counts.by_category[cat] ?? 0) + n;
      if (st === "queued") counts.queued += n;
      else if (st === "running") counts.running += n;
      else if (st === "blocked") counts.blocked += n;
      else if (st === "done") counts.done += n;
      else if (st === "failed") counts.failed += n;
    }

    const recentRows = db
      .prepare(
        `SELECT trace_id, category, stage, status, summary, blocker_reason, action_hint, duration_ms, ts
           FROM action_traces
          WHERE id IN (SELECT MAX(id) FROM action_traces GROUP BY trace_id)
          ORDER BY ts DESC, id DESC
          LIMIT ?`,
      )
      .all(MAX_BUNDLE_TRACES) as unknown as Array<{
      trace_id: string;
      category: string;
      stage: string;
      status: string;
      summary: string;
      blocker_reason: string | null;
      action_hint: string | null;
      duration_ms: number | null;
      ts: number;
    }>;

    const recent: BundleTraceItem[] = recentRows.map((r) => ({
      trace_id: scrubDiagnosticText(String(r.trace_id)),
      category: String(r.category),
      stage: scrubDiagnosticText(String(r.stage)),
      status: String(r.status),
      summary: scrubDiagnosticText(String(r.summary)).slice(0, 300),
      blocker_reason: r.blocker_reason === null ? null : scrubDiagnosticText(String(r.blocker_reason)).slice(0, 300),
      action_hint: r.action_hint === null ? null : scrubDiagnosticText(String(r.action_hint)).slice(0, 120),
      duration_ms: r.duration_ms === null ? null : Number(r.duration_ms),
      ts: Number(r.ts),
    }));

    return {
      database: baseInfo,
      action_traces: { available: true, counts, recent },
    };
  } catch (err) {
    const msg = scrubDiagnosticText(err instanceof Error ? err.message : String(err));
    return {
      database: { ...baseInfo, error: msg },
      action_traces: { available: false, counts: emptyCounts(), recent: [], error: msg },
    };
  } finally {
    if (db) {
      try {
        db.close();
      } catch {
        // ignore close errors
      }
    }
  }
}

function inspectDiskUsage(dataDir: string): BundleDiskUsage {
  if (!existsSync(dataDir)) {
    return { data_dir: dataDir, total_bytes: 0, entries: [] };
  }
  let names: string[];
  try {
    names = readdirSync(dataDir);
  } catch {
    return { data_dir: dataDir, total_bytes: 0, entries: [] };
  }

  const entries: BundleDiskEntry[] = [];
  for (const name of names) {
    const full = join(dataDir, name);
    try {
      const st = lstatSync(full);
      if (st.isSymbolicLink()) continue;
      if (st.isFile()) {
        entries.push({ name, bytes: st.size, files: 1, truncated: false });
      } else if (st.isDirectory()) {
        const scan = scanDirSafe(full, { maxEntries: 25_000, maxDepth: 12, deadlineMs: Date.now() + 800 });
        entries.push({ name, bytes: scan.bytes, files: scan.files, truncated: scan.truncated });
      }
    } catch {
      // skip unreadable entries
    }
  }

  entries.sort((a, b) => b.bytes - a.bytes || a.name.localeCompare(b.name));
  const totalBytes = entries.reduce((sum, item) => sum + item.bytes, 0);
  return { data_dir: dataDir, total_bytes: totalBytes, entries };
}

function collectHomePrefixes(explicitHome?: string): string[] {
  const candidates = new Set<string>();
  for (const raw of [explicitHome, homedir(), process.env.HOME, process.env.USERPROFILE]) {
    if (!raw) continue;
    const trimmed = raw.replace(/[\\/]+$/, "");
    if (trimmed.length > 1) {
      candidates.add(trimmed);
      // Also include posix-normalized variant on Windows if applicable
      const posix = trimmed.replaceAll("\\", "/");
      if (posix.length > 1) candidates.add(posix);
    }
  }
  return [...candidates].sort((a, b) => b.length - a.length);
}

/** Replace all occurrences of `$HOME` with `~` and scrub any accidental secret patterns. */
export function sanitizeBundleString(text: string, homePrefixes: readonly string[]): string {
  let out = scrubDiagnosticText(text);
  for (const prefix of homePrefixes) {
    if (out.includes(prefix)) out = out.split(prefix).join("~");
  }
  return out;
}

/** Deeply sanitize `$HOME` and secret patterns in both keys and string values of a JSON-compatible object. */
export function sanitizeBundleValue<T>(value: T, homePrefixes: readonly string[]): T {
  if (typeof value === "string") {
    return sanitizeBundleString(value, homePrefixes) as T;
  }
  if (Array.isArray(value)) {
    return value.map((item) => sanitizeBundleValue(item, homePrefixes)) as T;
  }
  if (value !== null && typeof value === "object") {
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
      out[sanitizeBundleString(k, homePrefixes)] = sanitizeBundleValue(v, homePrefixes);
    }
    return out as T;
  }
  return value;
}

/** Build a sanitized JSON diagnostics bundle usable online (Hub API) or offline (`ut diagnose --bundle`). */
export function buildDiagnosticsBundle(input: DiagnosticsBundleInput): DiagnosticsBundleOutput {
  const now = input.now ?? Date.now();
  const platform = input.platform ?? process.platform;
  const appDir = input.appDir ?? REPO_DIR;
  const homePrefixes = collectHomePrefixes(input.homeDir);

  const ownsStore = input.store === undefined;
  const store = input.store ?? openDiagnosticsReadOnly(input.dataDir, { now: () => now });

  try {
    const sinceTs =
      input.hours !== undefined && Number.isFinite(input.hours) && input.hours > 0
        ? now - Math.round(input.hours * 3_600_000)
        : undefined;
    const overview = store.overview();
    const problems = store.listProblems({
      limit: MAX_BUNDLE_PROBLEMS,
      ...(input.hours !== undefined ? { hours: input.hours } : {}),
    });
    const logs =
      input.includeLogs === false
        ? []
        : store.queryLogs({
            limit: MAX_BUNDLE_LOGS,
            ...(sinceTs !== undefined ? { since: sinceTs } : {}),
          }).entries;
    const dbPath = resolveDbPath(input.dataDir, input.dbPath);
    const inspected = inspectDatabaseAndTraces(dbPath);
    const database = inspected.database;
    const action_traces: BundleActionTracesSummary =
      input.includeTraces === false
        ? {
            available: false,
            counts: { total: 0, queued: 0, running: 0, blocked: 0, done: 0, failed: 0, by_category: {} },
            recent: [],
          }
        : inspected.action_traces;
    const disk_usage = inspectDiskUsage(input.dataDir);
    const crash_reports = listMacCrashReports({
      dir: input.crashReportsDir,
      platform,
      now,
      limit: 10,
    });

    const rawBundle: DiagnosticsBundle = {
      schema_version: 1,
      generated_at: new Date(now).toISOString(),
      runtime: readRuntimeInfo(appDir, platform),
      overview,
      problems,
      logs,
      database,
      disk_usage,
      action_traces,
      crash_reports,
    };

    const bundle = sanitizeBundleValue(rawBundle, homePrefixes);
    const json = `${JSON.stringify(bundle, null, 2)}\n`;
    const stamp = new Date(now).toISOString().replace(/[-:]|\.\d+/g, "");
    const filename = `untread-diagnose-${stamp}.json`;

    return {
      filename,
      json,
      bytes: Buffer.byteLength(json, "utf8"),
      bundle,
    };
  } finally {
    if (ownsStore) {
      store.close();
    }
  }
}

/** Format a concise human-readable health summary for `ut diagnose` CLI output. */
export function formatDiagnoseSummary(bundle: DiagnosticsBundle): string {
  const fmtBytes = (n: number): string => {
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
    if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
    return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`;
  };

  const ov = bundle.overview;
  const db = bundle.database;
  const rt = bundle.runtime;
  const lines: string[] = [
    `UnTread 诊断摘要 (${bundle.generated_at})`,
    `  运行环境  hub ${rt.hub_version} (${rt.hub_sha}) · Node ${rt.node} · ${rt.platform}/${rt.arch}`,
    `  数据目录  ${bundle.disk_usage.data_dir}（总计 ${fmtBytes(bundle.disk_usage.total_bytes)}）`,
    `  主数据库  ${db.exists ? `v${db.user_version ?? "?"} · ${fmtBytes(db.bytes)}${db.wal_bytes ? ` (+WAL ${fmtBytes(db.wal_bytes)})` : ""}` : "不存在"}${db.error ? ` · 错误: ${db.error}` : ""}`,
    `  诊断日志  ${ov.mode} · ${ov.total_entries} 条 · ${fmtBytes(ov.db_bytes)} · 近 24h: ${ov.errors_24h} 错误 / ${ov.warns_24h} 警告 / ${ov.problems_24h} 类问题`,
    `  上次退出  ${
      ov.unclean_exit.detected
        ? `异常退出（prev_pid=${ov.unclean_exit.prev_pid ?? "?"}${ov.unclean_exit.prev_alive_ts ? `, last_alive=${new Date(ov.unclean_exit.prev_alive_ts).toISOString()}` : ""}）`
        : ov.host.clean_stop_at
          ? `正常停止（${new Date(ov.host.clean_stop_at).toISOString()}）`
          : "无异常记录"
    }`,
  ];

  if (bundle.action_traces.available) {
    const c = bundle.action_traces.counts;
    lines.push(
      `  动作追踪  总计 ${c.total}（blocked ${c.blocked}, failed ${c.failed}, running ${c.running}, queued ${c.queued}）`,
    );
  }

  if (bundle.crash_reports.length > 0) {
    lines.push(`  崩溃报告  ${bundle.crash_reports.join(", ")}`);
  }

  if (ov.latest_pulse_events.length > 0) {
    lines.push("  最近 Pulse 事件:");
    for (const ev of ov.latest_pulse_events.slice(0, 5)) {
      lines.push(`    - [${new Date(ev.ts).toISOString()}] ${ev.level.toUpperCase()} (${ev.kind}) ${ev.message}`);
    }
  }

  if (bundle.problems.length > 0) {
    lines.push("  高频问题 (Top 5):");
    for (const p of bundle.problems.slice(0, 5)) {
      lines.push(`    - [${p.level.toUpperCase()} x${p.count}] (${p.source}) ${p.sample_message.slice(0, 120)}`);
    }
  }

  return lines.join("\n");
}
