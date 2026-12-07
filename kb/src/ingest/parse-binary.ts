// Binary/HTML parser: office/PDF/HTML text comes from the Python extractor via non-blocking async spawn;
// results are cached gzipped in parse_cache.
import { spawn, spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { gunzipSync, gzipSync } from "node:zlib";
import type { ParseCacheRow } from "./types.ts";

export const DEFAULT_EXTRACT_BATCH_SIZE = 10;
export const DEFAULT_EXTRACT_TIMEOUT_MS = 45_000;
const MAX_EXTRACT_STDOUT_BYTES = 64 * 1024 * 1024;
const SIGKILL_GRACE_MS = 1_500;

export interface ExtractedDoc {
  path: string;
  ok: boolean;
  text: string;
  headings: string[];
  meta: Record<string, unknown>;
  error?: string;
}

function runPythonBatchAsync(
  scriptPath: string,
  slice: string[],
  env: NodeJS.ProcessEnv,
  timeoutMs: number,
): Promise<{ docs: ExtractedDoc[]; error?: string }> {
  return new Promise((resolve) => {
    let child: ReturnType<typeof spawn>;
    try {
      child = spawn("python3", [scriptPath], {
        env,
        stdio: ["pipe", "pipe", "pipe"],
      });
    } catch (err) {
      resolve({ docs: [], error: err instanceof Error ? err.message : String(err) });
      return;
    }

    const outChunks: Buffer[] = [];
    const errChunks: Buffer[] = [];
    let outBytes = 0;
    let errBytes = 0;
    let timedOut = false;
    let truncated = false;
    let settled = false;
    let killTimer: ReturnType<typeof setTimeout> | null = null;

    const terminate = () => {
      try { child.kill("SIGTERM"); } catch { /* already exited */ }
      if (!killTimer) {
        killTimer = setTimeout(() => {
          try { child.kill("SIGKILL"); } catch { /* already exited */ }
        }, SIGKILL_GRACE_MS);
        killTimer.unref();
      }
    };

    const timer = setTimeout(() => {
      timedOut = true;
      terminate();
    }, timeoutMs);
    timer.unref();

    const finish = (code: number | null, signal: NodeJS.Signals | null, spawnError?: string) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (killTimer) clearTimeout(killTimer);
      if (spawnError) {
        resolve({ docs: [], error: spawnError });
        return;
      }
      if (timedOut) {
        resolve({ docs: [], error: `extractor timeout (${timeoutMs}ms)` });
        return;
      }
      if (truncated) {
        resolve({ docs: [], error: "extractor output exceeded buffer limit" });
        return;
      }
      if (code !== 0 || signal) {
        const stderr = Buffer.concat(errChunks).toString("utf8").trim().slice(0, 160);
        resolve({ docs: [], error: stderr || `extractor exited (${code ?? signal ?? "unknown"})` });
        return;
      }
      const stdout = Buffer.concat(outChunks).toString("utf8");
      if (!stdout) {
        resolve({ docs: [], error: "empty extractor output" });
        return;
      }
      try {
        const arr = JSON.parse(stdout) as ExtractedDoc[];
        resolve({ docs: Array.isArray(arr) ? arr : [] });
      } catch {
        resolve({ docs: [], error: "malformed extractor JSON" });
      }
    };

    child.stdout?.on("data", (chunk: Buffer) => {
      if (truncated) return;
      const remain = MAX_EXTRACT_STDOUT_BYTES - outBytes;
      if (chunk.length <= remain) {
        outChunks.push(chunk);
        outBytes += chunk.length;
      } else {
        truncated = true;
        terminate();
      }
    });

    child.stderr?.on("data", (chunk: Buffer) => {
      const remain = 16_384 - errBytes;
      if (remain <= 0) return;
      errChunks.push(chunk.length <= remain ? chunk : chunk.subarray(0, remain));
      errBytes += Math.min(chunk.length, remain);
    });

    child.once("error", (err) => finish(null, null, err instanceof Error ? err.message : String(err)));
    child.once("close", (code, signal) => finish(code, signal));

    child.stdin?.on("error", () => {
      // ignore EPIPE if child exits before reading stdin
    });
    try {
      child.stdin?.end(JSON.stringify(slice), "utf8");
    } catch {
      // ignore stdin write error
    }
  });
}

/** Non-blocking batched Python document extraction for Phase 1 (BATCH=10, 45s timeout per batch). */
export async function batchExtractPythonAsync(
  scriptPath: string,
  files: string[],
  ocrBinaryPath?: string,
  opts?: { batchSize?: number; timeoutMs?: number; shouldAbort?: () => boolean },
): Promise<Map<string, ExtractedDoc>> {
  const out = new Map<string, ExtractedDoc>();
  if (!files.length || !existsSync(scriptPath)) return out;
  const batchSize = Math.max(1, opts?.batchSize ?? DEFAULT_EXTRACT_BATCH_SIZE);
  const timeoutMs = Math.max(200, opts?.timeoutMs ?? DEFAULT_EXTRACT_TIMEOUT_MS);
  const env = ocrBinaryPath ? { ...process.env, UNTREAD_KB_OCR_BIN: ocrBinaryPath } : process.env;
  for (let i = 0; i < files.length; i += batchSize) {
    if (opts?.shouldAbort?.()) break;
    const slice = files.slice(i, i + batchSize);
    const { docs, error } = await runPythonBatchAsync(scriptPath, slice, env, timeoutMs);
    for (const item of docs) out.set(item.path, item);
    if (error) {
      for (const fp of slice) {
        if (!out.has(fp)) {
          out.set(fp, { path: fp, ok: false, text: "", headings: [], meta: {}, error });
        }
      }
    }
  }
  return out;
}

/** Legacy synchronous wrapper retained for direct callers; ingest uses batchExtractPythonAsync in Phase 1. */
export function batchExtractPython(
  scriptPath: string,
  files: string[],
  ocrBinaryPath?: string,
): Map<string, ExtractedDoc> {
  const out = new Map<string, ExtractedDoc>();
  if (!files.length || !existsSync(scriptPath)) return out;
  const env = ocrBinaryPath ? { ...process.env, UNTREAD_KB_OCR_BIN: ocrBinaryPath } : process.env;
  for (let i = 0; i < files.length; i += DEFAULT_EXTRACT_BATCH_SIZE) {
    const slice = files.slice(i, i + DEFAULT_EXTRACT_BATCH_SIZE);
    const res = spawnSync("python3", [scriptPath], {
      input: JSON.stringify(slice),
      encoding: "utf8",
      maxBuffer: MAX_EXTRACT_STDOUT_BYTES,
      timeout: DEFAULT_EXTRACT_TIMEOUT_MS,
      env,
    });
    if (res.status !== 0 || !res.stdout) continue;
    try {
      const arr = JSON.parse(res.stdout) as ExtractedDoc[];
      for (const item of arr) out.set(item.path, item);
    } catch {
      // ignore malformed extractor output
    }
  }
  return out;
}

export const gz = (s: string) => (s ? gzipSync(Buffer.from(s, "utf8")) : null);

export const ungz = (row: ParseCacheRow | undefined): string => {
  if (row?.text_gz) {
    try {
      return gunzipSync(Buffer.from(row.text_gz)).toString("utf8");
    } catch {
      // fallback to plain text column
    }
  }
  return String(row?.text || "");
};
