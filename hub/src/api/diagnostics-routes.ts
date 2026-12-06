// Diagnostics, Problems, Scrubbed Bundles, MCP Connectivity Test, and Thread Context Compaction routes on /api/v1 (v0.27).
// Schemas: `protocol/api/diagnostics.ts`. Every diagnostic output is scrubbed before leaving the Hub.
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import type { z } from "zod";
import {
  CompactReq,
  DiagnosticsBundleReq,
  DiagnosticsLogsQuery,
  McpTestReq,
  type CompactRes,
  type ContextUsageRes,
  type DiagnosticsBackupInfo,
  type DiagnosticsBundleRes,
  type DiagnosticsCheck,
  type DiagnosticsLogEntry as ApiDiagnosticsLogEntry,
  type DiagnosticsLogsRes,
  type DiagnosticsOverviewRes,
  type DiagnosticsProblem as ApiDiagnosticsProblem,
  type DiagnosticsProblemsRes,
  type McpTestRes,
} from "../../../protocol/api/diagnostics.ts";
import type { Req } from "../../../protocol/frames.ts";
import { BACKUP_RE } from "../backup.ts";
import { putBlob } from "../blobs.ts";
import { mcpConf, tierConf, TIERS, type Tier } from "../config/load.ts";
import type { Db, Row } from "../db/db.ts";
import {
  buildDiagnosticsBundle,
  formatDiagnoseSummary,
  type DiagnosticsProblem as StoreProblem,
  type DiagnosticsRuntime,
} from "../diagnostics/index.ts";
import type { CompactResult, ContextUsage } from "../runner/compaction.ts";
import { testMcpServer, type McpTestEntry, type McpTestOpts, type McpTestResult } from "../runner/mcp-test.ts";
import { scanDirSafe } from "../storage.ts";
import { redact } from "../tools/redact.ts";
import type { Caller } from "./authz.ts";
import type { LocalImageHomeDeps } from "./local-image.ts";
import { withOpAsync, type Out } from "./ops.ts";

export interface ContextRuns {
  contextUsage?: (lane: string) => ContextUsage | null;
  compactLane?: (lane: string, instructions?: string) => Promise<CompactResult>;
}

export interface DiagnosticsRouteDeps {
  db: Db;
  blobs: string;
  home?: LocalImageHomeDeps;
  diagnostics?: DiagnosticsRuntime;
  runs?: ContextRuns;
  startedAt?: number;
  version?: string;
  /** Optional override for MCP test runner (used by unit tests). */
  mcpTester?: (entry: McpTestEntry, opts?: McpTestOpts) => Promise<McpTestResult>;
}

type H = (req: Req, c: Caller, m: RegExpExecArray) => Out | Promise<Out>;
export interface DiagnosticsRoute {
  method: Req["method"];
  path: string;
  fn: H;
}

const BUNDLE_INLINE_MAX_BYTES = 600 * 1024;
const DEFAULT_CONTEXT_WINDOW = 128_000;
const PRE_MIGRATE_RE = /^pre-migrate-v(\d+)-/;

const HERE = dirname(fileURLToPath(import.meta.url));
const HUB_PKG = resolve(HERE, "..", "..", "package.json");

let cachedPkgVersion: string | undefined;
function hubVersion(): string {
  if (cachedPkgVersion) return cachedPkgVersion;
  try {
    const parsed = JSON.parse(readFileSync(HUB_PKG, "utf8")) as { version?: unknown };
    if (typeof parsed.version === "string" && parsed.version) {
      cachedPkgVersion = parsed.version;
      return cachedPkgVersion;
    }
  } catch {
    // fallback
  }
  return "0.0.0";
}

const bad = (error: string, status = 400): Out => ({ status, body: { error } });

function parse<T extends z.ZodType>(s: T, v: unknown): z.infer<T> | undefined {
  const r = s.safeParse(v ?? {});
  return r.success ? r.data : undefined;
}

function parseJsonRecord(raw: string | null): Record<string, unknown> | null {
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}

function actionHintForSource(source: string): string | null {
  const lower = source.toLowerCase();
  if (lower.includes("feishu") || lower.includes("lark") || lower.includes("channel")) return "settings:connectors";
  if (lower.includes("mcp")) return "settings:connectors";
  if (lower.includes("proxy") || lower.includes("model") || lower.includes("runner") || lower.includes("agy")) {
    return "settings:models";
  }
  if (lower.includes("backup") || lower.includes("storage")) return "settings:system";
  return null;
}

function mapProblem(p: StoreProblem): ApiDiagnosticsProblem {
  return {
    id: p.fingerprint,
    severity: p.level === "error" ? "error" : p.level === "warn" ? "warn" : "info",
    category: p.source,
    title: p.sample_message.slice(0, 140),
    detail: p.sample_message,
    fingerprint: p.fingerprint,
    source: p.source,
    sample_message: p.sample_message,
    action_hint: actionHintForSource(p.source),
    count: p.count,
    first_ts: p.first_ts,
    last_ts: p.last_ts,
  };
}

function dbBytesOf(db: Db, dbPath?: string): number {
  if (dbPath && dbPath !== ":memory:" && existsSync(dbPath)) {
    let total = 0;
    for (const p of [dbPath, `${dbPath}-wal`, `${dbPath}-shm`]) {
      try {
        if (existsSync(p)) total += statSync(p).size;
      } catch {
        // ignore stat errors
      }
    }
    return total;
  }
  try {
    const row = db.one<{ n?: number }>(
      `SELECT (pages.page_count - free.freelist_count) * size.page_size AS n
         FROM pragma_page_count pages, pragma_freelist_count free, pragma_page_size size`,
    );
    return Math.max(0, Number(row?.n ?? 0));
  } catch {
    return 0;
  }
}

function collectBackups(home?: LocalImageHomeDeps): DiagnosticsBackupInfo[] {
  const out: DiagnosticsBackupInfo[] = [];

  if (home?.staging && existsSync(home.staging)) {
    try {
      for (const name of readdirSync(home.staging)) {
        if (!BACKUP_RE.test(name)) continue;
        const full = join(home.staging, name);
        try {
          const st = statSync(full);
          if (!st.isFile()) continue;
          out.push({
            name,
            bytes: st.size,
            mtime: Math.trunc(st.mtimeMs),
            schema_version: null,
          });
        } catch {
          // ignore
        }
      }
    } catch {
      // ignore
    }
  }

  const dbDir = home?.db ? dirname(home.db) : home?.root ? join(home.root, "db") : undefined;
  if (dbDir && existsSync(dbDir)) {
    try {
      for (const name of readdirSync(dbDir)) {
        const m = PRE_MIGRATE_RE.exec(name);
        if (!m || !name.endsWith(".db")) continue;
        const full = join(dbDir, name);
        try {
          const st = statSync(full);
          if (!st.isFile()) continue;
          out.push({
            name,
            bytes: st.size,
            mtime: Math.trunc(st.mtimeMs),
            schema_version: Number(m[1]),
          });
        } catch {
          // ignore
        }
      }
    } catch {
      // ignore
    }
  }

  out.sort((a, b) => b.mtime - a.mtime || a.name.localeCompare(b.name));
  return out.slice(0, 50);
}

function parseInlineMcpEntry(serverId: string, rawBody: unknown): McpTestEntry | undefined {
  if (!rawBody || typeof rawBody !== "object" || Array.isArray(rawBody)) return undefined;
  const rec = rawBody as Record<string, unknown>;
  const transport = rec.transport;
  if (transport !== "stdio" && transport !== "http" && transport !== "sse") return undefined;

  const strRecord = (v: unknown): Record<string, string> | undefined => {
    if (!v || typeof v !== "object" || Array.isArray(v)) return undefined;
    const out: Record<string, string> = {};
    for (const [k, val] of Object.entries(v as Record<string, unknown>)) {
      if (typeof val === "string") out[k] = val;
    }
    return Object.keys(out).length > 0 ? out : undefined;
  };
  const strList = (v: unknown): string[] | undefined =>
    Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : undefined;

  return {
    id: serverId,
    transport,
    ...(typeof rec.command === "string" ? { command: rec.command } : {}),
    ...(strList(rec.args) ? { args: strList(rec.args) } : {}),
    ...(strRecord(rec.env) ? { env: strRecord(rec.env) } : {}),
    ...(typeof rec.url === "string" ? { url: rec.url } : {}),
    ...(strRecord(rec.headers) ? { headers: strRecord(rec.headers) } : {}),
    ...(typeof rec.bearer_secret === "string" ? { bearer_secret: rec.bearer_secret } : {}),
    ...(typeof rec.bearer_token === "string" ? { bearer_token: rec.bearer_token } : {}),
    ...(strList(rec.secret_env) ? { secret_env: strList(rec.secret_env) } : {}),
    ...(strRecord(rec.secret_env_map) ? { secret_env_map: strRecord(rec.secret_env_map) } : {}),
    ...(strList(rec.host_env_refs) ? { host_env_refs: strList(rec.host_env_refs) } : {}),
  };
}

function fallbackContextUsage(db: Db, lane: string): { used: number; window: number; source: string } {
  const sess = db.one<{ tier: string | null }>("SELECT tier FROM sessions WHERE key = ?", lane);
  const tier: Tier = sess?.tier && TIERS.includes(sess.tier as Tier) ? (sess.tier as Tier) : "chat";
  let window = DEFAULT_CONTEXT_WINDOW;
  try {
    const tc = tierConf(tier);
    if (typeof tc.context === "number" && tc.context > 0) window = tc.context;
  } catch {
    // config may not exist in minimal tests
  }

  // Prefer the latest run's recorded input+cache tokens when available.
  const latestUsage = db.one<{ inp: number | null; cr: number | null }>(
    `SELECT u.input_tokens AS inp, u.cache_read AS cr
       FROM usage u
       JOIN runs r ON r.id = u.run_id
      WHERE r.lane = ?
      ORDER BY u.ts DESC, u.id DESC
      LIMIT 1`,
    lane,
  );
  if (latestUsage && (Number(latestUsage.inp ?? 0) > 0 || Number(latestUsage.cr ?? 0) > 0)) {
    const used = Math.max(0, Math.round(Number(latestUsage.inp ?? 0) + Number(latestUsage.cr ?? 0)));
    return { used, window, source: "usage" };
  }

  // Fallback to a conservative chars/4 estimate over recent run_items + inbox rows on this lane.
  const itemChars = Number(
    db.one<{ n: number }>(
      "SELECT COALESCE(SUM(length(COALESCE(body_json, ''))), 0) AS n FROM run_items WHERE lane = ?",
      lane,
    )?.n ?? 0,
  );
  const inboxChars = Number(
    db.one<{ n: number }>(
      "SELECT COALESCE(SUM(length(COALESCE(payload_json, ''))), 0) AS n FROM inbox WHERE lane = ? AND kind = 'user'",
      lane,
    )?.n ?? 0,
  );
  const est = Math.ceil((itemChars + inboxChars) / 4);
  return { used: Math.max(0, est), window, source: "estimate" };
}

export function diagnosticsRoutes(d: DiagnosticsRouteDeps): DiagnosticsRoute[] {
  const { db, blobs } = d;
  const startedAt = d.startedAt ?? Date.now();
  const version = d.version ?? hubVersion();
  const compactingLanes = new Set<string>();
  const runMcpTest = d.mcpTester ?? testMcpServer;

  const client = (fn: H): H => (req, c, m) =>
    c.role === "client" ? fn(req, c, m) : bad("only a client device", 403);

  return [
    {
      method: "GET",
      path: "/api/v1/diagnostics/overview",
      fn: client(() => {
        const store = d.diagnostics?.store;
        const ov = store?.overview();
        const dbPath = d.home?.db ?? (db.file && db.file !== ":memory:" ? db.file : undefined);
        const dbBytes = dbBytesOf(db, dbPath);
        const blobBytes = existsSync(blobs)
          ? scanDirSafe(blobs, { maxEntries: 20_000, maxDepth: 4, deadlineMs: Date.now() + 400 }).bytes
          : 0;
        const backups = collectBackups(d.home);
        const problems = store ? store.listProblems({ hours: 24, limit: 20 }).map(mapProblem) : [];
        const checks: DiagnosticsCheck[] = [
          {
            name: "db_schema",
            ok: db.userVersion() >= 6,
            detail: `SQLite schema v${db.userVersion()}`,
          },
          {
            name: "diagnostics_store",
            ok: Boolean(store),
            detail: store ? `mode=${ov?.mode ?? "sqlite"} (${ov?.total_entries ?? 0} entries)` : "未启用持久化诊断存储",
          },
          {
            name: "unclean_shutdown",
            ok: !ov?.unclean_exit.detected,
            detail: ov?.unclean_exit.detected
              ? `上次异常退出（prev_pid=${ov.unclean_exit.prev_pid ?? "?"}）`
              : "上次正常关闭或首次启动",
          },
          {
            name: "backups",
            ok: true,
            detail: backups.length > 0 ? `已发现 ${backups.length} 份本地备份/迁移快照` : "暂无本地备份快照",
          },
        ];

        const body: DiagnosticsOverviewRes = {
          version,
          db_version: db.userVersion(),
          uptime_ms: Math.max(0, Date.now() - startedAt),
          db_bytes: dbBytes,
          blob_bytes: blobBytes,
          logs_bytes: ov?.db_bytes ?? 0,
          log_errors_24h: ov?.errors_24h ?? 0,
          log_warns_24h: ov?.warns_24h ?? 0,
          problem_count: ov?.problems_24h ?? problems.length,
          unclean_shutdown: ov?.unclean_exit.detected ?? false,
          backups,
          problems,
          checks,
        };
        return { status: 200, body };
      }),
    },

    {
      method: "GET",
      path: "/api/v1/diagnostics/logs",
      fn: client((req) => {
        const q = parse(DiagnosticsLogsQuery, req.query);
        if (!q) return bad("invalid diagnostics logs query");
        const store = d.diagnostics?.store;
        if (!store) {
          const empty: DiagnosticsLogsRes = { entries: [], total: 0, has_more: false };
          return { status: 200, body: empty };
        }
        const page = store.queryLogs({
          level: q.level,
          source: q.source,
          q: q.q,
          fingerprint: q.fingerprint,
          since: q.since,
          before: q.before,
          before_id: q.before_id,
          limit: q.limit,
        });
        const entries: ApiDiagnosticsLogEntry[] = page.entries.map((e) => ({
          id: String(e.id),
          ts: e.ts,
          level: e.level,
          source: e.source,
          message: e.message,
          detail: e.detail_json,
          fingerprint: e.fingerprint,
          meta: parseJsonRecord(e.detail_json),
        }));
        const body: DiagnosticsLogsRes = {
          entries,
          total: entries.length,
          has_more: page.has_more,
        };
        return { status: 200, body };
      }),
    },

    {
      method: "GET",
      path: "/api/v1/diagnostics/problems",
      fn: client(() => {
        const store = d.diagnostics?.store;
        const problems: ApiDiagnosticsProblem[] = store
          ? store.listProblems({ hours: 168, limit: 100 }).map(mapProblem)
          : [];
        const errorCount = problems.filter((p) => p.severity === "error").length;
        const warnCount = problems.filter((p) => p.severity === "warn").length;
        const body: DiagnosticsProblemsRes = {
          problems,
          error_count: errorCount,
          warn_count: warnCount,
        };
        return { status: 200, body };
      }),
    },

    {
      method: "POST",
      path: "/api/v1/diagnostics/bundle",
      fn: client((req) => {
        const b = parse(DiagnosticsBundleReq, req.body);
        if (!b) return bad("body: { include_logs?, include_traces?, hours?: 1..168 }");
        const dataDir = d.home?.root ?? dirname(blobs);
        const dbPath = d.home?.db ?? (db.file && db.file !== ":memory:" ? db.file : undefined);
        const bundleOpts = {
          includeLogs: b.include_logs !== false,
          includeTraces: b.include_traces !== false,
          ...(b.hours !== undefined ? { hours: b.hours } : {}),
        };
        const out = d.diagnostics
          ? d.diagnostics.bundle(bundleOpts)
          : buildDiagnosticsBundle({ dataDir, dbPath, ...bundleOpts });

        let blobSha: string | undefined;
        let content: string | undefined;
        if (out.bytes <= BUNDLE_INLINE_MAX_BYTES) {
          content = out.json;
        } else {
          const ref = putBlob(blobs, out.json);
          blobSha = ref.slice("blob:".length);
        }

        const body: DiagnosticsBundleRes = {
          ok: true,
          filename: out.filename,
          generated_at: Date.now(),
          size: out.bytes,
          redacted: true,
          ...(content !== undefined ? { content } : {}),
          ...(blobSha !== undefined ? { blob_sha: blobSha } : {}),
          summary: formatDiagnoseSummary(out.bundle),
        };
        return { status: 200, body };
      }),
    },

    {
      method: "POST",
      path: "/api/v1/mcp/test",
      fn: client(async (req) => {
        const b = parse(McpTestReq, req.body);
        if (!b) return bad("body: { server_id, timeout_ms?: 500..30000 }");

        let entry = parseInlineMcpEntry(b.server_id, req.body);
        if (!entry) {
          let servers: ReturnType<typeof mcpConf>["servers"] = [];
          try {
            servers = mcpConf().servers;
          } catch {
            servers = [];
          }
          const found = servers.find((s) => s.id === b.server_id);
          if (!found) {
            const notFound: McpTestRes = {
              ok: false,
              server_id: b.server_id,
              tool_count: 0,
              tools: [],
              latency_ms: 0,
              stage: "validate",
              error: `mcp.yaml 中未找到 MCP 服务：${b.server_id}`,
            };
            return { status: 404, body: notFound };
          }
          entry = {
            id: found.id,
            transport: found.transport,
            ...(found.command ? { command: found.command } : {}),
            ...(found.args ? { args: found.args } : {}),
            ...(found.env ? { env: found.env } : {}),
            ...(found.url ? { url: found.url } : {}),
            ...(found.headers ? { headers: found.headers } : {}),
            ...(found.bearer_secret ? { bearer_secret: found.bearer_secret } : {}),
            ...(found.secret_env ? { secret_env: found.secret_env } : {}),
            ...(found.secret_env_map ? { secret_env_map: found.secret_env_map } : {}),
            ...(found.host_env_refs ? { host_env_refs: found.host_env_refs } : {}),
          };
        }

        const res = await runMcpTest(entry, {
          ...(b.timeout_ms !== undefined ? { timeoutMs: b.timeout_ms } : {}),
        });
        const body: McpTestRes = {
          ok: res.ok,
          server_id: res.server_id,
          tool_count: res.tool_count,
          tools: res.tools,
          latency_ms: res.latency_ms,
          error: res.error ?? null,
          stage: res.stage,
        };
        return { status: 200, body };
      }),
    },

    {
      method: "GET",
      path: "/api/v1/threads/([^/]{1,80})/context",
      fn: client((_req, _c, m) => {
        const threadId = m[1]!;
        const th = db.one<Row>("SELECT id, lane FROM threads WHERE id = ?", threadId);
        if (!th) return bad("no such thread", 404);
        const lane = String(th.lane);

        const live = d.runs?.contextUsage?.(lane) ?? null;
        let used: number;
        let window: number;
        let source: string;
        if (live && live.used !== null && live.window !== null) {
          used = Math.max(0, Math.round(live.used));
          window = Math.max(0, Math.round(live.window));
          source = live.source;
        } else {
          const fb = fallbackContextUsage(db, lane);
          used = live?.used !== null && live?.used !== undefined ? Math.max(0, Math.round(live.used)) : fb.used;
          window = live?.window !== null && live?.window !== undefined ? Math.max(0, Math.round(live.window)) : fb.window;
          source = live?.source ?? fb.source;
        }

        const rawPct =
          live?.percent !== null && live?.percent !== undefined
            ? live.percent
            : window > 0
              ? (used / window) * 100
              : 0;
        const pct = Math.min(100, Math.max(0, Math.round(rawPct * 10) / 10));

        const body: ContextUsageRes = {
          lane,
          used,
          window,
          pct,
          compacting: compactingLanes.has(lane),
          source,
        };
        return { status: 200, body };
      }),
    },

    {
      method: "POST",
      path: "/api/v1/threads/([^/]{1,80})/compact",
      fn: client((req, c, m) =>
        withOpAsync(db, c, req, "thread.compact", async () => {
          const b = parse(CompactReq, req.body);
          if (!b) return bad("body: { instructions?, keep_recent? }");
          const threadId = m[1]!;
          const th = db.one<Row>("SELECT id, lane FROM threads WHERE id = ?", threadId);
          if (!th) return bad("no such thread", 404);
          const lane = String(th.lane);

          if (!d.runs?.compactLane) {
            const unsupported: CompactRes = {
              ok: false,
              lane,
              error: "当前运行引擎未启用手动上下文压缩",
            };
            return { status: 200, body: unsupported };
          }

          compactingLanes.add(lane);
          try {
            const res = await d.runs.compactLane(lane, b.instructions);
            const body: CompactRes = {
              ok: res.ok,
              lane,
              ...(res.tokensBefore !== undefined ? { before_tokens: Math.max(0, Math.round(res.tokensBefore)) } : {}),
              ...(res.tokensAfter !== undefined ? { after_tokens: Math.max(0, Math.round(res.tokensAfter)) } : {}),
              ...(res.summary ? { summary: redact(res.summary) } : res.message ? { summary: redact(res.message) } : {}),
              error: res.ok ? null : redact(res.message),
            };
            return { status: 200, body };
          } finally {
            compactingLanes.delete(lane);
          }
        }),
      ),
    },
  ];
}
