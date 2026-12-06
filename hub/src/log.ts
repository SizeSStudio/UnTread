// One JSON object per line (docs/tech/01 「日志」). Callers pass names and counts, never secret values; the shared
// redact() from tools (W1d) is wired in here once it exists.
// The import also makes `node --check` (CI) see a module: it strips types only from files it detects as ESM.
import process from "node:process";

type Fields = Record<string, unknown>;

export type LogLevel = "debug" | "info" | "warn" | "error";

export interface DiagnosticsSinkEntry {
  ts: number;
  level: LogLevel;
  source: string;
  message: string;
  fields: Fields;
}

export type DiagnosticsSink = (entry: DiagnosticsSinkEntry) => void;

let redact = (s: string) => s;
export function setRedactor(fn: (s: string) => string) { redact = fn; }

let quiet = (process.env.UT_LOG ?? process.env.SBOT_LOG) === "off";
export function setQuiet(q: boolean) { quiet = q; }

let diagnosticsSink: DiagnosticsSink | null = null;
let inDiagnosticsSink = false;

/**
 * Attach (or clear with `null`) a diagnostics sink fed by every `log(mod, msg, fields)` call.
 * Returns a detach callback. Recursion-guarded and non-throwing so sink failures never loop or break logging.
 */
export function attachDiagnosticsSink(fn: DiagnosticsSink | null): () => void {
  diagnosticsSink = fn;
  return () => {
    if (diagnosticsSink === fn) diagnosticsSink = null;
  };
}

function inferLevel(msg: string, fields: Fields): LogLevel {
  const explicit = fields.level;
  if (explicit === "debug" || explicit === "info" || explicit === "warn" || explicit === "error") return explicit;
  if (fields.err !== undefined || fields.error !== undefined) return "error";
  const low = msg.toLowerCase();
  if (/\b(?:error|failed|fatal|crash|unreachable|exception|refused)\b/.test(low)) return "error";
  if (/\b(?:warn|warning|retry|timeout|timed out|skipped|missing|expired|blocked|alert|unclean|unmapped)\b/.test(low)) return "warn";
  return "info";
}

export function log(mod: string, msg: string, fields: Fields = {}) {
  const ts = Date.now();
  if (!quiet) {
    process.stderr.write(redact(JSON.stringify({ t: new Date(ts).toISOString(), mod, msg, ...fields })) + "\n");
  }
  const sink = diagnosticsSink;
  if (sink && !inDiagnosticsSink) {
    inDiagnosticsSink = true;
    try {
      sink({ ts, level: inferLevel(msg, fields), source: mod, message: msg, fields });
    } catch {
      // Never throw or recurse from a diagnostics sink error.
    } finally {
      inDiagnosticsSink = false;
    }
  }
}
