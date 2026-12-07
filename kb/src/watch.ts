import { existsSync, watch } from "node:fs";
import type { DatabaseSync } from "node:sqlite";
import { expandHome } from "./config.ts";
import { IngestLeaseBusyError, openDb, withDbWriteLock } from "./db.ts";
import { runIngest } from "./ingest.ts";
import { exportStandaloneHtml } from "./server.ts";
import type { KbConfig } from "./types.ts";

export interface LocalWatcherOptions {
  debounceMs?: number;
  runIngestFn?: typeof runIngest;
}

/**
 * Real-time debounced filesystem watcher (macOS FSEvents via node:fs watch recursive).
 * Watches directories declared in `cfg.watchDirs` (or falls back to configured mount paths).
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

  const dirs = [...new Set(configuredDirs.map(expandHome))].filter((d) => existsSync(d));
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
  for (const d of dirs) {
    try {
      const w = watch(d, { recursive: true }, (_ev, fn) => {
        if (
          closed ||
          !fn ||
          fn.startsWith(".") ||
          fn.includes("node_modules") ||
          fn.includes(".git/") ||
          fn.includes(".system_generated")
        ) {
          return;
        }
        if (!/\.(md|pdf|docx|xlsx|pptx|html|txt)$/i.test(fn)) return;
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
