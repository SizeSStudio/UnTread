// Standalone diagnostics log store (<dataDir>/logs.sqlite), separate from ut.db so high-frequency logs never bloat
// the primary database or encrypted backups. Falls back to a bounded in-memory ring buffer if disk open fails, and
// strictly guards against re-entrant writes so logging errors can never loop.
import { createHash, randomUUID } from "node:crypto";
import { existsSync, mkdirSync, statSync } from "node:fs";
import { join } from "node:path";
import process from "node:process";
import { DatabaseSync, type SQLInputValue } from "node:sqlite";
import { redact } from "../tools/redact.ts";

export const KEEP_DAYS = 14;
const DAY_MS = 24 * 60 * 60 * 1000;
export const MAX_ROWS = 50_000;
const DEFAULT_PRUNE_EVERY = 500;
const MAX_MESSAGE = 4000;
const MAX_DETAIL = 16_000;
/** Look at more than is kept before scrubbing so credentials near the clip boundary are not cut in half. */
const MAX_RAW = 2 * MAX_DETAIL;
const DEFAULT_PAGE_LIMIT = 100;
const MAX_PAGE_LIMIT = 2000;
const MIN_SECRET_LEN = 8;
const REDACTED = "[redacted]";

export const LOG_LEVELS = ["debug", "info", "warn", "error"] as const;
export type LogLevel = (typeof LOG_LEVELS)[number];

export interface LogInput {
  level?: LogLevel;
  source: string;
  message: string;
  detail?: unknown;
  ts?: number;
}

export interface DiagnosticsLogEntry {
  id: number;
  ts: number;
  level: LogLevel;
  source: string;
  message: string;
  detail_json: string | null;
  fingerprint: string;
}

export interface DiagnosticsLogsQuery {
  level?: LogLevel | "all";
  source?: string;
  q?: string;
  fingerprint?: string;
  limit?: number;
  before_id?: number;
  before?: number;
  since?: number;
}

export interface DiagnosticsLogsPage {
  entries: DiagnosticsLogEntry[];
  has_more: boolean;
  next_before_id: number | null;
}

export interface DiagnosticsProblem {
  fingerprint: string;
  level: LogLevel;
  source: string;
  sample_message: string;
  count: number;
  first_ts: number;
  last_ts: number;
}

export interface PulseEventSummary {
  id: number;
  ts: number;
  level: LogLevel;
  kind: string;
  message: string;
  detail: Record<string, unknown> | null;
}

export interface UncleanExitInfo {
  detected: boolean;
  ts: number | null;
  prev_pid: number | null;
  prev_alive_ts: number | null;
  prev_rss: number | null;
  crash_reports: string[];
}

export interface DiagnosticsOverview {
  mode: "sqlite" | "memory";
  db_path: string | null;
  db_bytes: number;
  total_entries: number;
  errors_24h: number;
  warns_24h: number;
  problems_24h: number;
  keep_days: number;
  max_rows: number;
  host: {
    pid: number;
    rss_bytes: number;
    started_at: number | null;
    last_alive_ts: number | null;
    clean_stop_at: number | null;
  };
  unclean_exit: UncleanExitInfo;
  latest_pulse_events: PulseEventSummary[];
  sources: string[];
}

export interface BeginResult {
  unclean: boolean;
  prev_pid: number | null;
  prev_alive_ts: number | null;
  prev_rss: number | null;
  crash_reports: string[];
}

export interface DiagnosticsStoreOptions {
  now?: () => number;
  keepDays?: number;
  maxRows?: number;
  pruneEvery?: number;
  readOnly?: boolean;
  forceMemoryFallback?: boolean;
}

interface AliveState {
  pid: number;
  ts: number;
  rss: number;
}

interface StoredUncleanState {
  ts: number;
  prev_pid: number | null;
  prev_alive_ts: number | null;
  prev_rss: number | null;
  crash_reports: string[];
}

interface RawLogRow {
  id: number;
  ts: number;
  level: string;
  source: string;
  message: string;
  detail_json: string | null;
  fingerprint: string;
}

const SCHEMA = `
CREATE TABLE IF NOT EXISTS log_entries (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ts INTEGER NOT NULL,
  level TEXT NOT NULL,
  source TEXT NOT NULL,
  message TEXT NOT NULL,
  detail_json TEXT,
  fingerprint TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_log_entries_ts ON log_entries(ts);
CREATE INDEX IF NOT EXISTS idx_log_entries_fp_id ON log_entries(fingerprint, id);
CREATE INDEX IF NOT EXISTS idx_log_entries_level_ts ON log_entries(level, ts);
CREATE INDEX IF NOT EXISTS idx_log_entries_source_id ON log_entries(source, id);
CREATE TABLE IF NOT EXISTS host_state (
  k TEXT PRIMARY KEY,
  v TEXT NOT NULL
) STRICT;
`;

// Bounded regexes for scrub-on-ingest (ReDoS-safe: every quantifier has an upper bound).
const BOUNDED_SECRET_SHAPES: readonly [RegExp, string][] = [
  // Authorization / Cookie headers
  [
    /\b((?:proxy-)?authorization|(?:set-)?cookie)(["']?\s{0,4}[:=]\s{0,4}["']?)(?!\[redacted\]|\[已打码\])[^"'\r\n]{4,4000}/gi,
    `$1$2${REDACTED}`,
  ],
  // Bearer / Basic credentials
  [/\b(bearer|basic)\s{1,4}(?!\[redacted\]|\[已打码\])[\w.~+/=-]{6,4000}/gi, `$1 ${REDACTED}`],
  // URL embedded credentials: scheme://user:pass@host
  [/(\b[a-z][a-z\d+.-]{0,30}:\/\/)(?!\[redacted\]@|\[已打码\]@)[^\s/?#"']{1,500}@/gi, `$1${REDACTED}@`],
  // Named key/value secrets in query strings, headers, logs, or JSON
  [
    /(api[_-]?key|access[_-]?key|access[_-]?token|refresh[_-]?token|auth[_-]?token|client[_-]?secret|app[_-]?secret|private[_-]?key|passw(?:or)?d|secret|token)(["']?\s{0,4}[:=]\s{0,4}["']?)(?!\[redacted\]|\[已打码\])[^\s"',;&}]{4,4000}/gi,
    `$1$2${REDACTED}`,
  ],
  // Sensitive query string parameters
  [/([?&](?:code|key|sig|signature|token|access_token)=)(?!\[redacted\]|\[已打码\])[^\s&#"']{1,4000}/gi, `$1${REDACTED}`],
  // Common provider key shapes (OpenAI/Anthropic sk-..., Slack, GitHub, Stripe)
  [/\b(?:sk|pk|rk|ak|xox[abprs]|gh[pousr]|github_pat)[-_][A-Za-z0-9_-]{12,500}/g, REDACTED],
  // Google API keys
  [/\bAIza[A-Za-z0-9_-]{30,60}/g, REDACTED],
  // JWTs (header.payload.signature)
  [/\beyJ[A-Za-z0-9_-]{8,4000}\.[A-Za-z0-9_-]{8,4000}\.[A-Za-z0-9_-]{0,4000}/g, REDACTED],
];

const LEVEL_RANK: Record<LogLevel, number> = {
  debug: 0,
  info: 1,
  warn: 2,
  error: 3,
};

function normalizeLevel(v: unknown): LogLevel {
  if (v === "debug" || v === "info" || v === "warn" || v === "error") return v;
  return "info";
}

function levelsAtOrAbove(level: LogLevel | "all" | undefined): readonly LogLevel[] | null {
  if (!level || level === "all" || level === "debug") return null;
  if (level === "info") return ["info", "warn", "error"];
  if (level === "warn") return ["warn", "error"];
  return ["error"];
}

function clip(text: string, max: number): string {
  return text.length > max ? `${text.slice(0, max)}…` : text;
}

/**
 * Scrub secrets from text before persistence:
 * 1) caller-provided dynamic secret values (longest first)
 * 2) UnTread's shared `redact()` (secrets.env + keys/ + standard key formats)
 * 3) bounded patterns for Bearer, Basic, sk-..., token=, URL credentials, JWTs, headers.
 */
export function scrubDiagnosticText(text: string, extraSecrets: readonly string[] = []): string {
  if (!text) return text;
  let out = clip(text, MAX_RAW);
  if (extraSecrets.length > 0) {
    const sorted = [...extraSecrets]
      .filter((s) => typeof s === "string" && s.length >= MIN_SECRET_LEN)
      .sort((a, b) => b.length - a.length);
    for (const s of sorted) {
      if (out.includes(s)) out = out.split(s).join(REDACTED);
    }
  }
  out = redact(out);
  for (const [pattern, replacement] of BOUNDED_SECRET_SHAPES) {
    out = out.replace(pattern, replacement);
  }
  return out;
}

/** Recursively scrub strings inside a structured detail value with cycle & depth protection. */
export function scrubDiagnosticValue(
  value: unknown,
  extraSecrets: readonly string[] = [],
  depth = 0,
  seen = new WeakSet<object>(),
): unknown {
  if (value === null || value === undefined) return null;
  if (typeof value === "string") return scrubDiagnosticText(value, extraSecrets);
  if (typeof value === "number") return Number.isFinite(value) ? value : null;
  if (typeof value === "boolean") return value;
  if (typeof value === "bigint") return value.toString();
  if (value instanceof Error) {
    return {
      name: scrubDiagnosticText(value.name, extraSecrets),
      message: scrubDiagnosticText(value.message, extraSecrets),
      ...(value.stack ? { stack: clip(scrubDiagnosticText(value.stack, extraSecrets), 2000) } : {}),
    };
  }
  if (depth >= 6) return "[truncated]";
  if (typeof value === "object") {
    if (seen.has(value)) return "[circular]";
    seen.add(value);
    if (Array.isArray(value)) {
      return value.slice(0, 64).map((item) => scrubDiagnosticValue(item, extraSecrets, depth + 1, seen));
    }
    const entries = Object.entries(value as Record<string, unknown>).slice(0, 64);
    const out: Record<string, unknown> = {};
    for (const [k, v] of entries) {
      out[k] = scrubDiagnosticValue(v, extraSecrets, depth + 1, seen);
    }
    return out;
  }
  return scrubDiagnosticText(String(value), extraSecrets);
}

function serializeDetail(detail: unknown, extraSecrets: readonly string[]): string | null {
  if (detail === undefined || detail === null) return null;
  const cleaned = scrubDiagnosticValue(detail, extraSecrets);
  if (cleaned === null) return null;
  if (typeof cleaned === "object" && !Array.isArray(cleaned) && Object.keys(cleaned as Record<string, unknown>).length === 0) {
    return null;
  }
  let raw: string;
  try {
    raw = JSON.stringify(cleaned);
  } catch {
    raw = JSON.stringify({ text: clip(scrubDiagnosticText(String(detail), extraSecrets), 1000) });
  }
  if (raw.length <= MAX_DETAIL) return raw;
  return JSON.stringify({
    _truncated: true,
    preview: clip(scrubDiagnosticText(raw, extraSecrets), MAX_DETAIL - 64),
  });
}

/**
 * Compute a stable error fingerprint by normalizing variable tokens (URLs, ISO timestamps, UUIDs,
 * IPv4/IPv6 addresses, quoted strings, file paths, long IDs, and numbers) so noisy duplicates
 * collapse into a single Problem group.
 */
export function fingerprintOf(level: LogLevel, source: string, message: string): string {
  const shape = message
    .replace(/https?:\/\/[^\s"'`)]+/gi, "<url>")
    .replace(/\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?\b/g, "<ts>")
    .replace(/\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gi, "<uuid>")
    .replace(/\b(?:\d{1,3}\.){3}\d{1,3}(?::\d{1,5})?\b/g, "<ip>")
    .replace(/\[[0-9a-f:]+\](?::\d{1,5})?|\b(?:[0-9a-f]{1,4}:){3,7}[0-9a-f]{1,4}\b|::1\b/gi, "<ip>")
    .replace(/"(?:\\.|[^"\\])*"|`(?:\\.|[^`\\])*`|(?<!\w)'(?:\\.|[^'\\])*'/g, "<str>")
    .replace(/(?:~|[A-Za-z]:)?(?:[\\/][\w.@~+-]+){2,}/g, "<path>")
    .replace(/\b(?=[a-z_-]*\d)[a-z0-9_-]{12,}\b/gi, "<id>")
    .replace(/\d+(?:\.\d+)?/g, "<n>")
    .replace(/\s+/g, " ")
    .trim();
  return createHash("sha256").update(`${level}\n${source}\n${shape}`).digest("hex").slice(0, 16);
}

function parseJsonObject(raw: string | null): Record<string, unknown> | null {
  if (!raw) return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}

function rowToEntry(row: RawLogRow): DiagnosticsLogEntry {
  return {
    id: Number(row.id),
    ts: Number(row.ts),
    level: normalizeLevel(row.level),
    source: String(row.source),
    message: String(row.message),
    detail_json: row.detail_json === null ? null : String(row.detail_json),
    fingerprint: String(row.fingerprint),
  };
}

function clampLimit(asked: number | undefined, fallback: number, max: number): number {
  if (asked === undefined || !Number.isFinite(asked)) return fallback;
  return Math.min(Math.max(Math.trunc(asked), 1), max);
}

function iso(ts: number): string {
  return new Date(ts).toISOString();
}

export class DiagnosticsStore {
  readonly mode: "sqlite" | "memory";
  readonly filePath: string | null;
  readonly #db: DatabaseSync | null;
  readonly #readOnly: boolean;
  readonly #now: () => number;
  readonly #keepDays: number;
  readonly #maxRows: number;
  readonly #pruneEvery: number;
  readonly #listeners = new Set<() => void>();

  // In-memory ring buffer fallback state (used only when mode === "memory")
  #memEntries: DiagnosticsLogEntry[] = [];
  #memNextId = 1;
  readonly #memState = new Map<string, string>();

  #readSecrets: () => readonly string[] = () => [];
  #knownSecrets: readonly string[] = [];
  #writing = false;
  #sincePrune = 0;
  #complained = false;
  #closed = false;
  #processToken: string | undefined;

  constructor(filePath: string, opts: DiagnosticsStoreOptions = {}) {
    this.#now = opts.now ?? Date.now;
    this.#keepDays = Math.max(1, opts.keepDays ?? KEEP_DAYS);
    this.#maxRows = Math.max(10, opts.maxRows ?? MAX_ROWS);
    this.#pruneEvery = Math.max(1, opts.pruneEvery ?? DEFAULT_PRUNE_EVERY);
    this.#readOnly = opts.readOnly === true;

    if (opts.forceMemoryFallback) {
      this.mode = "memory";
      this.filePath = null;
      this.#db = null;
      return;
    }

    this.mode = "sqlite";
    this.filePath = filePath === ":memory:" ? null : filePath;
    this.#db = this.#readOnly
      ? new DatabaseSync(filePath, { readOnly: true })
      : new DatabaseSync(filePath);
    try {
      this.#db.exec("PRAGMA busy_timeout = 1000;");
      if (!this.#readOnly) {
        if (filePath !== ":memory:") {
          this.#db.exec("PRAGMA journal_mode = WAL;");
        }
        this.#db.exec("PRAGMA synchronous = NORMAL;");
        this.#db.exec(SCHEMA);
        this.prune();
      }
    } catch (err) {
      try {
        this.#db.close();
      } catch {
        // ignore close failure on partial init
      }
      throw err;
    }
  }

  /** Provide dynamic secret values to scrub from every log entry on ingest. */
  setSecrets(fn: () => readonly string[]): void {
    this.#readSecrets = fn;
  }

  /** Subscribe to write / clear notifications. */
  onChange(listener: () => void): () => void {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  }

  /** Scrub arbitrary text with the same secret-redaction pipeline used on ingest. */
  scrub(text: string): string {
    return scrubDiagnosticText(text, this.#secrets());
  }

  /** Record a single log entry. Never throws; recursion-guarded so logging errors cannot loop. */
  log(input: LogInput): void {
    if (this.#closed || this.#readOnly || this.#writing) return;
    this.#writing = true;
    try {
      this.#guard(() => {
        const secrets = this.#secrets();
        const level = normalizeLevel(input.level);
        const source = clip(scrubDiagnosticText(String(input.source || "hub"), secrets), 120);
        const cleanMessage = clip(scrubDiagnosticText(String(input.message ?? ""), secrets).trim(), MAX_MESSAGE);
        const detailJson = serializeDetail(input.detail, secrets);
        const ts = Math.round(input.ts ?? this.#now());
        const fp = fingerprintOf(level, source, cleanMessage);

        if (this.#db) {
          this.#db
            .prepare(
              "INSERT INTO log_entries(ts, level, source, message, detail_json, fingerprint) VALUES (?, ?, ?, ?, ?, ?)",
            )
            .run(ts, level, source, cleanMessage, detailJson, fp);
        } else {
          this.#memEntries.push({
            id: this.#memNextId++,
            ts,
            level,
            source,
            message: cleanMessage,
            detail_json: detailJson,
            fingerprint: fp,
          });
        }

        this.#sincePrune += 1;
        if (this.#sincePrune >= this.#pruneEvery) {
          this.#sincePrune = 0;
          this.prune();
        }
        this.#notify();
      });
    } finally {
      this.#writing = false;
    }
  }

  /**
   * Mark a Hub process startup in `host_state`.
   * If a previous run left an active process token (or heartbeat without a clean-stop mark),
   * records an `unclean_shutdown` warning entry and persists the details in `host_state`.
   */
  begin(opts: { crashReports?: (info: { pid: number | null; aliveAt: number | null }) => string[] } = {}): BeginResult {
    const empty: BeginResult = {
      unclean: false,
      prev_pid: null,
      prev_alive_ts: null,
      prev_rss: null,
      crash_reports: [],
    };
    if (this.#closed || this.#readOnly) return empty;

    let result: BeginResult = empty;
    this.#guard(() => {
      const now = this.#now();
      const prevToken = this.getHostState("process");
      const prevClean = this.getHostState("clean_stop");
      const prevAlive = this.#readAlive();
      const prevStarted = this.getHostState("started_at");

      const hadPreviousRun = prevToken !== undefined || prevAlive !== undefined || prevStarted !== undefined;
      const unclean = prevToken !== undefined || (hadPreviousRun && prevClean !== "1");

      this.#processToken = randomUUID();
      this.setHostState("process", this.#processToken);
      this.setHostState("clean_stop", "0");
      this.setHostState("started_at", String(now));
      if (!this.getHostState("instance_id")) {
        this.setHostState("instance_id", randomUUID());
      }

      if (unclean) {
        const lastLogTs = this.#latestLogTs();
        const prevPid = prevAlive?.pid ?? null;
        const prevAliveTs = prevAlive?.ts ?? lastLogTs;
        const prevRss = prevAlive?.rss ?? null;
        const crashReports = opts.crashReports
          ? opts.crashReports({ pid: prevPid, aliveAt: prevAliveTs })
          : [];

        const stored: StoredUncleanState = {
          ts: now,
          prev_pid: prevPid,
          prev_alive_ts: prevAliveTs,
          prev_rss: prevRss,
          crash_reports: crashReports,
        };
        this.setHostState("last_unclean", JSON.stringify(stored));

        const parts = ["unclean_shutdown: previous host process did not stop cleanly"];
        if (prevPid !== null) parts.push(`pid=${prevPid}`);
        if (prevAliveTs !== null) parts.push(`last_alive=${iso(prevAliveTs)}`);
        if (prevRss !== null) parts.push(`rss_mb=${Math.round(prevRss / (1024 * 1024))}`);
        if (crashReports.length > 0) parts.push(`crash_reports=${crashReports.join(",")}`);

        this.log({
          level: "warn",
          source: "host",
          message: parts.join("; "),
          detail: {
            event: "unclean_shutdown",
            prev_pid: prevPid,
            prev_alive_ts: prevAliveTs,
            prev_rss: prevRss,
            prev_rss_mb: prevRss === null ? null : Math.round(prevRss / (1024 * 1024)),
            last_log_ts: lastLogTs,
            crash_reports: crashReports,
          },
          ts: now,
        });

        result = {
          unclean: true,
          prev_pid: prevPid,
          prev_alive_ts: prevAliveTs,
          prev_rss: prevRss,
          crash_reports: crashReports,
        };
      }
    });
    return result;
  }

  /** Record current process PID + RSS memory + timestamp in `host_state` (single overwritten row). */
  alive(rss = process.memoryUsage.rss(), pid = process.pid): void {
    if (this.#closed || this.#readOnly) return;
    this.#guard(() => {
      const note: AliveState = { pid, ts: this.#now(), rss: Math.max(0, Math.round(rss)) };
      this.setHostState("alive", JSON.stringify(note));
    });
  }

  /** Mark clean shutdown so the next startup knows this host exited normally. */
  end(): void {
    if (this.#closed || this.#readOnly) return;
    this.#guard(() => {
      if (this.#processToken !== undefined) {
        const current = this.getHostState("process");
        if (current === this.#processToken) {
          this.deleteHostState("process");
        }
        this.#processToken = undefined;
      } else {
        this.deleteHostState("process");
      }
      this.setHostState("clean_stop", "1");
      this.setHostState("clean_stop_at", String(this.#now()));
    });
  }

  queryLogs(query: DiagnosticsLogsQuery = {}): DiagnosticsLogsPage {
    const limit = clampLimit(query.limit, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT);
    const levels = levelsAtOrAbove(query.level);
    const search = query.q?.trim().toLowerCase() || undefined;

    if (!this.#db) {
      let filtered = this.#memEntries;
      if (levels) {
        const set = new Set<string>(levels);
        filtered = filtered.filter((e) => set.has(e.level));
      }
      if (query.source !== undefined && query.source !== "") {
        filtered = filtered.filter((e) => e.source === query.source);
      }
      if (query.fingerprint !== undefined && query.fingerprint !== "") {
        filtered = filtered.filter((e) => e.fingerprint === query.fingerprint);
      }
      if (query.since !== undefined) {
        filtered = filtered.filter((e) => e.ts >= query.since!);
      }
      if (query.before !== undefined) {
        filtered = filtered.filter((e) => e.ts < query.before!);
      }
      if (query.before_id !== undefined) {
        filtered = filtered.filter((e) => e.id < query.before_id!);
      }
      if (search) {
        filtered = filtered.filter((e) =>
          `${e.source}\n${e.message}\n${e.detail_json ?? ""}`.toLowerCase().includes(search),
        );
      }
      const desc = [...filtered].reverse();
      const entries = desc.slice(0, limit);
      const hasMore = desc.length > limit;
      return {
        entries,
        has_more: hasMore,
        next_before_id: hasMore && entries.length > 0 ? entries[entries.length - 1]!.id : null,
      };
    }

    if (!this.#hasTable("log_entries")) {
      return { entries: [], has_more: false, next_before_id: null };
    }

    const where: string[] = [];
    const params: SQLInputValue[] = [];
    if (levels) {
      where.push(`level IN (${levels.map(() => "?").join(", ")})`);
      params.push(...levels);
    }
    if (query.source !== undefined && query.source !== "") {
      where.push("source = ?");
      params.push(query.source);
    }
    if (query.fingerprint !== undefined && query.fingerprint !== "") {
      where.push("fingerprint = ?");
      params.push(query.fingerprint);
    }
    if (query.since !== undefined) {
      where.push("ts >= ?");
      params.push(query.since);
    }
    if (query.before !== undefined) {
      where.push("ts < ?");
      params.push(query.before);
    }
    if (query.before_id !== undefined) {
      where.push("id < ?");
      params.push(query.before_id);
    }
    if (search) {
      where.push("instr(lower(source || char(10) || message || char(10) || coalesce(detail_json, '')), ?) > 0");
      params.push(search);
    }

    const whereClause = where.length > 0 ? `WHERE ${where.join(" AND ")}` : "";
    const rows = this.#db
      .prepare(`SELECT id, ts, level, source, message, detail_json, fingerprint FROM log_entries ${whereClause} ORDER BY id DESC LIMIT ?`)
      .all(...params, limit + 1) as unknown as RawLogRow[];

    const hasMore = rows.length > limit;
    const entries = rows.slice(0, limit).map(rowToEntry);
    return {
      entries,
      has_more: hasMore,
      next_before_id: hasMore && entries.length > 0 ? entries[entries.length - 1]!.id : null,
    };
  }

  /** Group duplicate warnings and errors by fingerprint into actionable Problems. */
  listProblems(opts: { hours?: number; limit?: number } = {}): DiagnosticsProblem[] {
    const limit = clampLimit(opts.limit, 100, 500);
    const sinceTs =
      opts.hours !== undefined && Number.isFinite(opts.hours) && opts.hours > 0
        ? this.#now() - Math.round(opts.hours * 3_600_000)
        : 0;

    if (!this.#db) {
      const groups = new Map<
        string,
        { latest: DiagnosticsLogEntry; count: number; first_ts: number; last_ts: number }
      >();
      for (const e of this.#memEntries) {
        if (LEVEL_RANK[e.level] < LEVEL_RANK.warn || e.ts < sinceTs) continue;
        const g = groups.get(e.fingerprint);
        if (!g) {
          groups.set(e.fingerprint, { latest: e, count: 1, first_ts: e.ts, last_ts: e.ts });
        } else {
          g.count += 1;
          if (e.ts < g.first_ts) g.first_ts = e.ts;
          if (e.ts > g.last_ts) g.last_ts = e.ts;
          if (e.id > g.latest.id) g.latest = e;
        }
      }
      return [...groups.values()]
        .sort((a, b) => b.last_ts - a.last_ts || b.count - a.count)
        .slice(0, limit)
        .map((g) => ({
          fingerprint: g.latest.fingerprint,
          level: g.latest.level,
          source: g.latest.source,
          sample_message: g.latest.message,
          count: g.count,
          first_ts: g.first_ts,
          last_ts: g.last_ts,
        }));
    }

    if (!this.#hasTable("log_entries")) return [];

    const rows = this.#db
      .prepare(
        `SELECT e.fingerprint, e.level, e.source, e.message AS sample_message, g.cnt AS count, g.first_ts, g.last_ts
           FROM log_entries e
           JOIN (
             SELECT fingerprint, MAX(id) AS latest_id, COUNT(*) AS cnt, MIN(ts) AS first_ts, MAX(ts) AS last_ts
               FROM log_entries
              WHERE level IN ('warn', 'error') AND ts >= ?
              GROUP BY fingerprint
           ) g ON e.id = g.latest_id
          ORDER BY g.last_ts DESC, g.cnt DESC
          LIMIT ?`,
      )
      .all(sinceTs, limit) as unknown as Array<{
      fingerprint: string;
      level: string;
      source: string;
      sample_message: string;
      count: number;
      first_ts: number;
      last_ts: number;
    }>;

    return rows.map((r) => ({
      fingerprint: String(r.fingerprint),
      level: normalizeLevel(r.level),
      source: String(r.source),
      sample_message: String(r.sample_message),
      count: Number(r.count),
      first_ts: Number(r.first_ts),
      last_ts: Number(r.last_ts),
    }));
  }

  sources(): string[] {
    if (!this.#db) {
      const counts = new Map<string, number>();
      for (const e of this.#memEntries) counts.set(e.source, (counts.get(e.source) ?? 0) + 1);
      return [...counts.entries()].sort((a, b) => b[1] - a[1]).map(([s]) => s);
    }
    if (!this.#hasTable("log_entries")) return [];
    const rows = this.#db
      .prepare("SELECT source FROM log_entries GROUP BY source ORDER BY COUNT(*) DESC")
      .all() as unknown as Array<{ source: string }>;
    return rows.map((r) => String(r.source));
  }

  bytes(): number {
    if (!this.#db) {
      let total = 0;
      for (const e of this.#memEntries) {
        total += e.message.length + (e.detail_json?.length ?? 0) + e.source.length + 64;
      }
      return total;
    }
    let pragmaBytes = 0;
    try {
      const row = this.#db
        .prepare(
          `SELECT (pages.page_count - free.freelist_count) * size.page_size AS n
             FROM pragma_page_count pages, pragma_freelist_count free, pragma_page_size size`,
        )
        .get() as { n?: number } | undefined;
      pragmaBytes = Number(row?.n ?? 0);
    } catch {
      pragmaBytes = 0;
    }
    if (this.filePath && existsSync(this.filePath)) {
      try {
        const diskBytes = statSync(this.filePath).size;
        return Math.max(pragmaBytes, diskBytes);
      } catch {
        // ignore stat errors
      }
    }
    return pragmaBytes;
  }

  overview(): DiagnosticsOverview {
    const now = this.#now();
    const since24h = now - DAY_MS;

    let totalEntries = 0;
    let errors24h = 0;
    let warns24h = 0;
    let problems24h = 0;
    let pulseRows: DiagnosticsLogEntry[] = [];

    if (!this.#db) {
      totalEntries = this.#memEntries.length;
      const fpSet = new Set<string>();
      for (const e of this.#memEntries) {
        if (e.ts >= since24h) {
          if (e.level === "error") {
            errors24h += 1;
            fpSet.add(e.fingerprint);
          } else if (e.level === "warn") {
            warns24h += 1;
            fpSet.add(e.fingerprint);
          }
        }
      }
      problems24h = fpSet.size;
      pulseRows = [...this.#memEntries]
        .reverse()
        .filter((e) => e.source === "pulse" || (e.source === "host" && e.message.includes("unclean_shutdown")))
        .slice(0, 10);
    } else if (this.#hasTable("log_entries")) {
      const counts = this.#db
        .prepare(
          `SELECT
             (SELECT COUNT(*) FROM log_entries) AS total,
             (SELECT COUNT(*) FROM log_entries WHERE ts >= ? AND level = 'error') AS errs,
             (SELECT COUNT(*) FROM log_entries WHERE ts >= ? AND level = 'warn') AS warns,
             (SELECT COUNT(DISTINCT fingerprint) FROM log_entries WHERE ts >= ? AND level IN ('warn', 'error')) AS probs`,
        )
        .get(since24h, since24h, since24h) as
        | { total?: number; errs?: number; warns?: number; probs?: number }
        | undefined;
      totalEntries = Number(counts?.total ?? 0);
      errors24h = Number(counts?.errs ?? 0);
      warns24h = Number(counts?.warns ?? 0);
      problems24h = Number(counts?.probs ?? 0);

      const rawPulse = this.#db
        .prepare(
          `SELECT id, ts, level, source, message, detail_json, fingerprint
             FROM log_entries
            WHERE source = 'pulse' OR (source = 'host' AND message LIKE 'unclean_shutdown%')
            ORDER BY id DESC
            LIMIT 10`,
        )
        .all() as unknown as RawLogRow[];
      pulseRows = rawPulse.map(rowToEntry);
    }

    const alive = this.#readAlive();
    const startedRaw = this.getHostState("started_at");
    const cleanStopRaw = this.getHostState("clean_stop_at");
    const unclean = this.#readUnclean();

    const latestPulseEvents: PulseEventSummary[] = pulseRows.map((entry) => {
      const detail = parseJsonObject(entry.detail_json);
      const kind = typeof detail?.event === "string" ? detail.event : entry.source;
      return {
        id: entry.id,
        ts: entry.ts,
        level: entry.level,
        kind,
        message: entry.message,
        detail,
      };
    });

    return {
      mode: this.mode,
      db_path: this.filePath,
      db_bytes: this.bytes(),
      total_entries: totalEntries,
      errors_24h: errors24h,
      warns_24h: warns24h,
      problems_24h: problems24h,
      keep_days: this.#keepDays,
      max_rows: this.#maxRows,
      host: {
        pid: alive?.pid ?? process.pid,
        rss_bytes: alive?.rss ?? process.memoryUsage.rss(),
        started_at: startedRaw !== undefined && Number.isFinite(Number(startedRaw)) ? Number(startedRaw) : null,
        last_alive_ts: alive?.ts ?? null,
        clean_stop_at: cleanStopRaw !== undefined && Number.isFinite(Number(cleanStopRaw)) ? Number(cleanStopRaw) : null,
      },
      unclean_exit: unclean
        ? {
            detected: true,
            ts: unclean.ts,
            prev_pid: unclean.prev_pid,
            prev_alive_ts: unclean.prev_alive_ts,
            prev_rss: unclean.prev_rss,
            crash_reports: unclean.crash_reports,
          }
        : {
            detected: false,
            ts: null,
            prev_pid: null,
            prev_alive_ts: null,
            prev_rss: null,
            crash_reports: [],
          },
      latest_pulse_events: latestPulseEvents,
      sources: this.sources(),
    };
  }

  getHostState(k: string): string | undefined {
    if (!this.#db) return this.#memState.get(k);
    if (!this.#hasTable("host_state")) return undefined;
    const row = this.#db.prepare("SELECT v FROM host_state WHERE k = ?").get(k) as { v?: string } | undefined;
    return row?.v;
  }

  setHostState(k: string, v: string): void {
    if (this.#closed || this.#readOnly) return;
    if (!this.#db) {
      this.#memState.set(k, v);
      return;
    }
    this.#db
      .prepare("INSERT INTO host_state(k, v) VALUES (?, ?) ON CONFLICT(k) DO UPDATE SET v = excluded.v")
      .run(k, v);
  }

  deleteHostState(k: string): void {
    if (this.#closed || this.#readOnly) return;
    if (!this.#db) {
      this.#memState.delete(k);
      return;
    }
    this.#db.prepare("DELETE FROM host_state WHERE k = ?").run(k);
  }

  /** Enforce 14-day retention and 50,000-row cap. */
  prune(): void {
    if (this.#closed || this.#readOnly) return;
    const cutoffTs = this.#now() - this.#keepDays * DAY_MS;
    if (!this.#db) {
      this.#memEntries = this.#memEntries.filter((e) => e.ts >= cutoffTs);
      if (this.#memEntries.length > this.#maxRows) {
        this.#memEntries = this.#memEntries.slice(this.#memEntries.length - this.#maxRows);
      }
      return;
    }
    this.#db.prepare("DELETE FROM log_entries WHERE ts < ?").run(cutoffTs);
    const cut = this.#db
      .prepare("SELECT id FROM log_entries ORDER BY id DESC LIMIT 1 OFFSET ?")
      .get(this.#maxRows) as { id?: number } | undefined;
    if (cut?.id !== undefined) {
      this.#db.prepare("DELETE FROM log_entries WHERE id <= ?").run(cut.id);
    }
  }

  /** Remove all log entries (preserves `host_state` so the running host is not marked unclean). */
  clear(): void {
    if (this.#closed || this.#readOnly) return;
    this.#guard(() => {
      if (!this.#db) {
        this.#memEntries = [];
      } else {
        this.#db.exec("DELETE FROM log_entries;");
        try {
          this.#db.exec("VACUUM;");
        } catch {
          // ignore VACUUM failure if a concurrent reader holds a lock
        }
      }
      this.#notify();
    });
  }

  close(): void {
    if (this.#closed) return;
    this.#closed = true;
    this.#listeners.clear();
    if (this.#db) {
      try {
        this.#db.close();
      } catch {
        // ignore close errors
      }
    }
  }

  #secrets(): readonly string[] {
    try {
      this.#knownSecrets = this.#readSecrets();
    } catch {
      // Keep last known secrets if lookup fails during shutdown
    }
    return this.#knownSecrets;
  }

  #hasTable(name: string): boolean {
    if (!this.#db) return false;
    try {
      const row = this.#db
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?")
        .get(name) as { name?: string } | undefined;
      return row?.name === name;
    } catch {
      return false;
    }
  }

  #latestLogTs(): number | null {
    if (!this.#db) {
      const last = this.#memEntries[this.#memEntries.length - 1];
      return last ? last.ts : null;
    }
    if (!this.#hasTable("log_entries")) return null;
    const row = this.#db.prepare("SELECT ts FROM log_entries ORDER BY id DESC LIMIT 1").get() as
      | { ts?: number }
      | undefined;
    return row?.ts === undefined ? null : Number(row.ts);
  }

  #readAlive(): AliveState | undefined {
    const raw = this.getHostState("alive");
    if (!raw) return undefined;
    try {
      const parsed = JSON.parse(raw) as Partial<AliveState>;
      if (typeof parsed.pid === "number" && typeof parsed.ts === "number" && typeof parsed.rss === "number") {
        return { pid: parsed.pid, ts: parsed.ts, rss: parsed.rss };
      }
    } catch {
      // ignore malformed host_state
    }
    return undefined;
  }

  #readUnclean(): StoredUncleanState | undefined {
    const raw = this.getHostState("last_unclean");
    if (!raw) return undefined;
    try {
      const parsed = JSON.parse(raw) as Partial<StoredUncleanState>;
      if (typeof parsed.ts === "number") {
        return {
          ts: parsed.ts,
          prev_pid: typeof parsed.prev_pid === "number" ? parsed.prev_pid : null,
          prev_alive_ts: typeof parsed.prev_alive_ts === "number" ? parsed.prev_alive_ts : null,
          prev_rss: typeof parsed.prev_rss === "number" ? parsed.prev_rss : null,
          crash_reports: Array.isArray(parsed.crash_reports)
            ? parsed.crash_reports.filter((x): x is string => typeof x === "string")
            : [],
        };
      }
    } catch {
      // ignore malformed host_state
    }
    return undefined;
  }

  #notify(): void {
    for (const listener of this.#listeners) {
      try {
        listener();
      } catch {
        // listener errors must never break diagnostics writes
      }
    }
  }

  #guard(work: () => void): void {
    if (this.#closed) return;
    try {
      work();
    } catch (error) {
      if (this.#complained) return;
      this.#complained = true;
      process.stderr.write(`[untread-diagnostics] store write error (suppressed): ${String(error)}\n`);
    }
  }
}

/**
 * Open `<dataDir>/logs.sqlite`. If disk open fails (corrupted DB, unwritable directory, etc.),
 * reports once on stderr and falls back to an in-memory ring buffer so Hub startup is never blocked.
 */
export function openDiagnostics(dataDir: string, opts: DiagnosticsStoreOptions = {}): DiagnosticsStore {
  const dbPath = join(dataDir, "logs.sqlite");
  try {
    mkdirSync(dataDir, { recursive: true });
    return new DiagnosticsStore(dbPath, opts);
  } catch (error) {
    process.stderr.write(
      `[untread-diagnostics] failed to open ${dbPath}; falling back to in-memory ring buffer: ${String(error)}\n`,
    );
    return new DiagnosticsStore(":memory:", { ...opts, forceMemoryFallback: true });
  }
}

/**
 * Open `<dataDir>/logs.sqlite` read-only for offline inspection (never creates files on disk).
 * Falls back to an empty in-memory store if the file does not exist or cannot be opened.
 */
export function openDiagnosticsReadOnly(dataDir: string, opts: DiagnosticsStoreOptions = {}): DiagnosticsStore {
  const dbPath = join(dataDir, "logs.sqlite");
  if (!existsSync(dbPath)) {
    return new DiagnosticsStore(":memory:", { ...opts, forceMemoryFallback: true });
  }
  try {
    return new DiagnosticsStore(dbPath, { ...opts, readOnly: true });
  } catch {
    return new DiagnosticsStore(":memory:", { ...opts, forceMemoryFallback: true });
  }
}
