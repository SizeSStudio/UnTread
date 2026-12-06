// Event-loop block & host sleep detector + 30s alive heartbeat (ported from Eta's diagnostics/pulse.ts).
// Separates CPU-bound event-loop stalls (>= 2s delay with >= 20% CPU busy -> warn) from host sleep /
// OS scheduling starvation (>= 10s delay with idle CPU -> info), and detects unclean previous shutdowns.
import { readdirSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import process from "node:process";
import type { BeginResult, DiagnosticsStore, LogInput, LogLevel } from "./store.ts";

export const ALIVE_INTERVAL_MS = 30_000;
export const TICK_INTERVAL_MS = 500;
/** Delay >= 2s with >= 20% CPU busy: JS/native work inside this process held the event loop. */
export const BLOCKED_THRESHOLD_MS = 2_000;
/** Delay >= 10s with idle CPU: machine slept or the OS stopped scheduling this process. */
export const IDLE_THRESHOLD_MS = 10_000;
export const BUSY_CPU_RATIO = 0.2;

const DAY_MS = 24 * 60 * 60 * 1000;
const CRASH_LOOKBACK_DAYS = 14;
const CRASH_SLACK_MS = 60_000;
const MAX_CRASH_REPORTS = 10;

export interface PulseStallEvent {
  kind: "event_loop_block" | "host_sleep";
  level: LogLevel;
  source: "pulse";
  message: string;
  detail: {
    event: "event_loop_block" | "host_sleep";
    late_ms: number;
    cpu_ms: number;
    cpu_ratio: number;
  };
}

export interface CrashReportQueryOpts {
  dir?: string;
  platform?: NodeJS.Platform;
  sinceMs?: number;
  now?: number;
  limit?: number;
}

export interface StartPulseOpts {
  /** Check for missing clean-stop mark on startup (default: true). */
  checkUnclean?: boolean;
  aliveIntervalMs?: number;
  tickIntervalMs?: number;
  crashReportsDir?: string;
  platform?: NodeJS.Platform;
}

export interface PulseHandle {
  /** Startup unclean-shutdown check result. */
  startup: BeginResult;
  /** Manually update the alive heartbeat immediately. */
  beatNow(): void;
  /** Mark a clean shutdown in host_state. */
  markCleanStop(): void;
  /** Stop timers (by default also marks clean shutdown unless `{ clean: false }` is passed). */
  stop(opts?: { clean?: boolean }): void;
}

/**
 * Classify a delayed 500ms timer tick using measured wall-clock delay (`lateMs`) and
 * process CPU time consumed during that interval (`cpuMs`).
 */
export function classifyPulseStall(lateMs: number, cpuMs: number): PulseStallEvent | undefined {
  if (!Number.isFinite(lateMs) || !Number.isFinite(cpuMs) || lateMs <= 0) return undefined;
  const safeCpu = Math.max(0, cpuMs);
  const seconds = (lateMs / 1000).toFixed(1);
  const cpuRatio = Number((safeCpu / Math.max(lateMs, 1)).toFixed(3));
  const detailBase = {
    late_ms: Math.round(lateMs),
    cpu_ms: Math.round(safeCpu),
    cpu_ratio: cpuRatio,
  };

  if (safeCpu >= lateMs * BUSY_CPU_RATIO) {
    if (lateMs < BLOCKED_THRESHOLD_MS) return undefined;
    return {
      kind: "event_loop_block",
      level: "warn",
      source: "pulse",
      message: `event loop blocked for ${seconds}s (cpu ${Math.round(safeCpu)}ms)`,
      detail: {
        event: "event_loop_block",
        ...detailBase,
      },
    };
  }

  if (lateMs < IDLE_THRESHOLD_MS) return undefined;
  return {
    kind: "host_sleep",
    level: "info",
    source: "pulse",
    message: `host did not run for ${seconds}s (sleep or starvation; cpu ${Math.round(safeCpu)}ms)`,
    detail: {
      event: "host_sleep",
      ...detailBase,
    },
  };
}

/** Alias returning a LogInput directly for callers following Eta's `stallOf(lateMs, cpuMs)` signature. */
export function stallOf(lateMs: number, cpuMs: number): LogInput | undefined {
  const ev = classifyPulseStall(lateMs, cpuMs);
  if (!ev) return undefined;
  return {
    level: ev.level,
    source: ev.source,
    message: ev.message,
    detail: ev.detail,
  };
}

/**
 * List recent macOS `.ips` crash report filenames from `~/Library/Logs/DiagnosticReports`
 * (filenames only, never paths or raw crash contents). Returns `[]` on non-macOS platforms.
 */
export function listMacCrashReports(opts: CrashReportQueryOpts = {}): string[] {
  if ((opts.platform ?? process.platform) !== "darwin") return [];
  const dir = opts.dir ?? join(homedir(), "Library", "Logs", "DiagnosticReports");
  const now = opts.now ?? Date.now();
  const sinceMs = opts.sinceMs ?? now - CRASH_LOOKBACK_DAYS * DAY_MS;
  const limit = Math.max(1, opts.limit ?? MAX_CRASH_REPORTS);

  try {
    return readdirSync(dir)
      .filter((name) => name.endsWith(".ips"))
      .map((name) => {
        try {
          return { name, mtimeMs: statSync(join(dir, name)).mtimeMs };
        } catch {
          return null;
        }
      })
      .filter((item): item is { name: string; mtimeMs: number } => item !== null && item.mtimeMs >= sinceMs)
      .sort((a, b) => b.mtimeMs - a.mtimeMs)
      .slice(0, limit)
      .map((item) => item.name);
  } catch {
    return [];
  }
}

/**
 * Start the diagnostics pulse on `store`:
 * 1) Checks `host_state` for missing clean-stop mark and emits `unclean_shutdown` if detected.
 * 2) Updates PID + RSS in `host_state` immediately and every 30s (`unref`d).
 * 3) Runs a 500ms event-loop lag + `process.cpuUsage()` detector (`unref`d).
 */
export function startPulse(store: DiagnosticsStore, opts: StartPulseOpts = {}): PulseHandle {
  const aliveIntervalMs = Math.max(100, opts.aliveIntervalMs ?? ALIVE_INTERVAL_MS);
  const tickIntervalMs = Math.max(20, opts.tickIntervalMs ?? TICK_INTERVAL_MS);

  const startup: BeginResult =
    opts.checkUnclean === false
      ? { unclean: false, prev_pid: null, prev_alive_ts: null, prev_rss: null, crash_reports: [] }
      : store.begin({
          crashReports: ({ aliveAt }) =>
            listMacCrashReports({
              dir: opts.crashReportsDir,
              platform: opts.platform,
              sinceMs: aliveAt !== null ? aliveAt - CRASH_SLACK_MS : undefined,
            }),
        });

  const beatNow = (): void => {
    store.alive(process.memoryUsage.rss(), process.pid);
  };
  beatNow();

  const beatTimer = setInterval(beatNow, aliveIntervalMs);
  beatTimer.unref();

  let last = performance.now();
  let prevCpu = process.cpuUsage();
  const tickTimer = setInterval(() => {
    const now = performance.now();
    const diff = process.cpuUsage(prevCpu);
    prevCpu = process.cpuUsage();
    const lateMs = now - last - tickIntervalMs;
    last = now;
    const cpuMs = (diff.user + diff.system) / 1000;
    const stall = classifyPulseStall(lateMs, cpuMs);
    if (stall !== undefined) {
      store.log({
        level: stall.level,
        source: stall.source,
        message: stall.message,
        detail: stall.detail,
      });
    }
  }, tickIntervalMs);
  tickTimer.unref();

  let stopped = false;
  return {
    startup,
    beatNow,
    markCleanStop(): void {
      store.end();
    },
    stop(stopOpts?: { clean?: boolean }): void {
      if (stopped) return;
      stopped = true;
      clearInterval(beatTimer);
      clearInterval(tickTimer);
      if (stopOpts?.clean !== false) {
        store.end();
      }
    },
  };
}
