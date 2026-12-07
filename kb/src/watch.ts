import { existsSync, statSync, watch } from "node:fs";
import { extname } from "node:path";
import type { DatabaseSync } from "node:sqlite";
import { expandHome } from "./config.ts";
import { IngestLeaseBusyError, openDb, withDbWriteLock } from "./db.ts";
import { runIngest } from "./ingest.ts";
import { exportStandaloneHtml } from "./server.ts";
import type { KbConfig } from "./types.ts";

export const WATCH_EXTS = new Set([
  ".md",
  ".pdf",
  ".docx",
  ".xlsx",
  ".pptx",
  ".html",
  ".htm",
  ".txt",
  ".csv",
]);

export const SESSION_WATCH_EXTS = new Set([".jsonl"]);

export interface LocalWatcherOptions {
  debounceMs?: number;
  runIngestFn?: typeof runIngest;
}

/** Decide whether a relative path event from fs.watch should trigger incremental ingest. */
export function isWatchedFilename(
  fn: string,
  opts: { allowDocs: boolean; allowSessions: boolean },
): boolean {
  if (!fn) return false;
  const norm = fn.replace(/\\/g, "/");
  if (norm.includes("node_modules") || norm.includes(".git/") || norm === ".git") return false;
  const ext = extname(norm).toLowerCase();

  if (opts.allowSessions && SESSION_WATCH_EXTS.has(ext)) {
    // Allow Antigravity `<cid>/.system_generated/logs/transcript.jsonl` while ignoring subagents and dotfiles at root.
    if (norm.includes("/subagents/") || norm.startsWith("subagents/")) return false;
    const baseName = norm.split("/").pop() ?? "";
    if (baseName.startsWith(".")) return false;
    return true;
  }

  if (opts.allowDocs && WATCH_EXTS.has(ext)) {
    if (norm.startsWith(".") || norm.includes("/.") || norm.includes(".system_generated")) return false;
    return true;
  }

  return false;
}

function isExistingDir(p: string): boolean {
  if (!p || !existsSync(p)) return false;
  try {
    return statSync(p).isDirectory();
  } catch {
    return false;
  }
}

/**
 * Real-time debounced filesystem watcher (macOS FSEvents via node:fs watch recursive).
 * Watches directories declared in `cfg.watchDirs` (or configured mounts) plus `cfg.agentLogSources` roots
 * (`.jsonl` transcripts, including Antigravity `brainDir`) to satisfy the 10s local sync SLA.
 * When passed a `dbPath` string, opens a writable SQLite handle only during active ingest runs and closes
 * it in finally so an idle daemon holds zero open DB/WAL file descriptors.
 */
export function startLocalWatchers(
  dbOrPath: DatabaseSync | string,
  cfg: KbConfig,
  kbRoot: string,
  tplPath?: string,
  snapshotOut?: string,
  onSync?: (summary: string) => void,
  opts?: LocalWatcherOptions,
): { close: () => void; watchedCount: number } {
  const configuredDirs =
    cfg.watchDirs && cfg.watchDirs.length > 0
      ? cfg.watchDirs
      : [
          ...(cfg.folderMounts ?? []).map((m) => m.path),
          ...(cfg.wikiMounts ?? []).map((m) => m.path),
          ...(cfg.aiArtifactMounts ?? []).map((m) => m.path),
          ...(cfg.projectHubMounts ?? []).map((m) => m.path),
        ];

  const watchTargets = new Map<string, { allowDocs: boolean; allowSessions: boolean }>();
  for (const rawDir of configuredDirs) {
    const d = expandHome(rawDir);
    if (!isExistingDir(d)) continue;
    const cur = watchTargets.get(d) ?? { allowDocs: false, allowSessions: false };
    cur.allowDocs = true;
    watchTargets.set(d, cur);
  }
  for (const src of cfg.agentLogSources ?? []) {
    const candidate = src.kind === "antigravity" ? src.brainDir : src.path;
    if (!candidate) continue;
    const d = expandHome(candidate);
    if (!isExistingDir(d)) continue;
    const cur = watchTargets.get(d) ?? { allowDocs: false, allowSessions: false };
    cur.allowSessions = true;
    watchTargets.set(d, cur);
  }

  const debounceMs = Math.max(0, opts?.debounceMs ?? 5000);
  const runSync = opts?.runIngestFn ?? runIngest;

  let timer: ReturnType<typeof setTimeout> | null = null;
  let running = false;
  let pendingRerun = false;
  let closed = false;
  const changedFiles = new Set<string>();

  const schedule = (delayMs: number) => {
    if (closed) return;
    if (timer) clearTimeout(timer);
    timer = setTimeout(() => {
      timer = null;
      void trigger();
    }, delayMs);
  };

  const trigger = async () => {
    if (closed) return;
    if (running) {
      pendingRerun = true;
      return;
    }
    running = true;
    pendingRerun = false;
    const sample = [...changedFiles].slice(0, 3).join(", ");
    changedFiles.clear();
    let ownedDb: DatabaseSync | null = null;
    try {
      ownedDb = typeof dbOrPath === "string" ? openDb(dbOrPath) : null;
      const db = ownedDb ?? (dbOrPath as DatabaseSync);
      const st = await runSync(db, cfg, kbRoot, { skipOnline: true });
      if (!closed && tplPath && snapshotOut && existsSync(tplPath)) {
        await withDbWriteLock(db, () => exportStandaloneHtml(db, tplPath, snapshotOut, cfg));
      }
      const msg = `[watch] incremental sync (${sample}) -> ${st.artifacts} arts, ${st.claims} claims in ${st.elapsedMs}ms`;
      console.log(msg);
      onSync?.(msg);
    } catch (e) {
      if (e instanceof IngestLeaseBusyError) {
        console.log(`[watch] skipped sync (${sample}): ingest lease held by pid=${e.holder.ownerPid}`);
      } else {
        const message = e instanceof Error ? e.message : String(e);
        console.error("[watch] sync error:", message);
      }
    } finally {
      if (ownedDb) {
        try { ownedDb.close(); } catch { /* ignore */ }
      }
      running = false;
      // Re-trigger immediately if file changes arrived while this ingest was running.
      if (!closed && (pendingRerun || changedFiles.size > 0)) {
        pendingRerun = false;
        schedule(0);
      }
    }
  };

  const closers: (() => void)[] = [];
  for (const [d, flags] of watchTargets.entries()) {
    try {
      const w = watch(d, { recursive: true }, (_ev, fn) => {
        if (closed || !fn || !isWatchedFilename(fn, flags)) return;
        changedFiles.add(fn);
        if (running) {
          pendingRerun = true;
          return;
        }
        schedule(debounceMs);
      });
      closers.push(() => w.close());
    } catch {
      // ignore unwatched dir
    }
  }
  console.log(`[watch] listening on ${closers.length} live directories (${debounceMs}ms debounce)`);
  return {
    watchedCount: closers.length,
    close: () => {
      closed = true;
      pendingRerun = false;
      if (timer) {
        clearTimeout(timer);
        timer = null;
      }
      for (const c of closers) c();
    },
  };
}
