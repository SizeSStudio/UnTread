// Public facade for UnTread diagnostics: standalone logs.sqlite store, pulse detector, sanitized bundle export,
// and one-call Hub startup helper wiring `hub/src/log.ts` -> `DiagnosticsStore` + `startPulse`.
import { attachDiagnosticsSink } from "../log.ts";
import { secretValues } from "../secrets.ts";
import {
  buildDiagnosticsBundle,
  formatDiagnoseSummary,
  sanitizeBundleString,
  sanitizeBundleValue,
  type BundleActionTracesSummary,
  type BundleDatabaseInfo,
  type BundleDiskEntry,
  type BundleDiskUsage,
  type BundleRuntimeInfo,
  type BundleTraceItem,
  type DiagnosticsBundle,
  type DiagnosticsBundleInput,
  type DiagnosticsBundleOutput,
} from "./bundle.ts";
import {
  ALIVE_INTERVAL_MS,
  BLOCKED_THRESHOLD_MS,
  BUSY_CPU_RATIO,
  IDLE_THRESHOLD_MS,
  TICK_INTERVAL_MS,
  classifyPulseStall,
  listMacCrashReports,
  stallOf,
  startPulse,
  type CrashReportQueryOpts,
  type PulseHandle,
  type PulseStallEvent,
  type StartPulseOpts,
} from "./pulse.ts";
import {
  DiagnosticsStore,
  KEEP_DAYS,
  LOG_LEVELS,
  MAX_ROWS,
  fingerprintOf,
  openDiagnostics,
  openDiagnosticsReadOnly,
  scrubDiagnosticText,
  scrubDiagnosticValue,
  type BeginResult,
  type DiagnosticsLogEntry,
  type DiagnosticsLogsPage,
  type DiagnosticsLogsQuery,
  type DiagnosticsOverview,
  type DiagnosticsProblem,
  type DiagnosticsStoreOptions,
  type LogInput,
  type LogLevel,
  type PulseEventSummary,
  type UncleanExitInfo,
} from "./store.ts";

export {
  ALIVE_INTERVAL_MS,
  BLOCKED_THRESHOLD_MS,
  BUSY_CPU_RATIO,
  DiagnosticsStore,
  IDLE_THRESHOLD_MS,
  KEEP_DAYS,
  LOG_LEVELS,
  MAX_ROWS,
  TICK_INTERVAL_MS,
  buildDiagnosticsBundle,
  classifyPulseStall,
  fingerprintOf,
  formatDiagnoseSummary,
  listMacCrashReports,
  openDiagnostics,
  openDiagnosticsReadOnly,
  sanitizeBundleString,
  sanitizeBundleValue,
  scrubDiagnosticText,
  scrubDiagnosticValue,
  stallOf,
  startPulse,
};

export type {
  BeginResult,
  BundleActionTracesSummary,
  BundleDatabaseInfo,
  BundleDiskEntry,
  BundleDiskUsage,
  BundleRuntimeInfo,
  BundleTraceItem,
  CrashReportQueryOpts,
  DiagnosticsBundle,
  DiagnosticsBundleInput,
  DiagnosticsBundleOutput,
  DiagnosticsLogEntry,
  DiagnosticsLogsPage,
  DiagnosticsLogsQuery,
  DiagnosticsOverview,
  DiagnosticsProblem,
  DiagnosticsStoreOptions,
  LogInput,
  LogLevel,
  PulseEventSummary,
  PulseHandle,
  PulseStallEvent,
  StartPulseOpts,
  UncleanExitInfo,
};

export interface DiagnosticsRuntime {
  store: DiagnosticsStore;
  pulse: PulseHandle;
  /** Build an online sanitized bundle using this live store. */
  bundle(opts?: Omit<DiagnosticsBundleInput, "dataDir" | "store">): DiagnosticsBundleOutput;
  /** Detach log sink, stop pulse (marking clean shutdown unless `{ clean: false }`), and close store. */
  close(opts?: { clean?: boolean }): void;
}

/** Wire `hub/src/log.ts` calls into `store` and return a detach callback. */
export function attachStoreToLog(store: DiagnosticsStore): () => void {
  return attachDiagnosticsSink((entry) => {
    store.log({
      ts: entry.ts,
      level: entry.level,
      source: entry.source,
      message: entry.message,
      detail: Object.keys(entry.fields).length > 0 ? entry.fields : undefined,
    });
  });
}

/**
 * Convenience startup facade for Hub (`main.ts` in Wave 2):
 * opens `<dataDir>/logs.sqlite` (with ring-buffer fallback), wires dynamic secret scrubbing,
 * attaches the `hub/src/log.ts` sink, and starts the event-loop / sleep pulse detector.
 */
export function startDiagnostics(
  dataDir: string,
  opts: {
    dbPath?: string;
    store?: DiagnosticsStoreOptions;
    pulse?: StartPulseOpts;
  } = {},
): DiagnosticsRuntime {
  const store = openDiagnostics(dataDir, opts.store);
  store.setSecrets(secretValues);
  const detachLog = attachStoreToLog(store);
  const pulse = startPulse(store, opts.pulse);
  let closed = false;

  return {
    store,
    pulse,
    bundle(bundleOpts) {
      return buildDiagnosticsBundle({
        dataDir,
        store,
        dbPath: opts.dbPath,
        ...bundleOpts,
      });
    },
    close(closeOpts) {
      if (closed) return;
      closed = true;
      detachLog();
      pulse.stop(closeOpts);
      store.close();
    },
  };
}
