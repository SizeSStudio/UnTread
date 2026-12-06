// SQLite WAL silent-rollback guard (ported from Eta's database-mark.ts).
// SQLite silently truncates a damaged write-ahead log from its first bad frame without raising an error,
// and an older DB copy can also replace the live file on disk. Keeping a monotonic mark in `kv` (`db.mark`)
// and beside the DB file (`mark.json`), written DB-first then atomic 0600 sidecar, ensures any silent
// rollback is detected on next startup and the raw `-wal` is preserved before SQLite truncates it.
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { dirname, join } from "node:path";
import { DatabaseSync } from "node:sqlite";

export interface DatabaseMark {
  count: number;
  /** Epoch milliseconds when this mark was recorded. */
  at: number;
}

export interface RollbackInfo {
  /** The mark found inside the SQLite database (undefined if absent). */
  found: DatabaseMark | undefined;
  /** The higher mark recorded in the sidecar `mark.json` beside the DB file. */
  expected: DatabaseMark;
  /** Path where the raw `-wal` file was backed up before truncation, if a `-wal` existed. */
  walBackupPath?: string;
  /** Epoch milliseconds when the rollback was detected. */
  detectedAt: number;
}

export const DB_MARK_KEY = "db.mark";
export const DB_MARK_FILE = "mark.json";
export const DEFAULT_MARK_INTERVAL_MS = 60_000;

/** Sidecar `mark.json` path next to the SQLite database file. */
export const markFilePath = (dbFile: string): string => join(dirname(dbFile), DB_MARK_FILE);

/** Backup directory alongside the SQLite database file where rolled-back `-wal` copies are stored. */
export const walBackupDir = (dbFile: string): string => join(dirname(dbFile), "backups");

function isMark(value: unknown): value is DatabaseMark {
  return (
    typeof value === "object" &&
    value !== null &&
    Number.isSafeInteger((value as DatabaseMark).count) &&
    (value as DatabaseMark).count >= 0 &&
    typeof (value as DatabaseMark).at === "number" &&
    Number.isFinite((value as DatabaseMark).at)
  );
}

function hasKvTable(raw: DatabaseSync): boolean {
  const row = raw.prepare("SELECT 1 AS ok FROM sqlite_master WHERE type = 'table' AND name = 'kv'").get();
  return row !== undefined;
}

/** Read the monotonic mark stored in `kv` (`db.mark`); undefined if absent or `kv` table does not exist yet. */
export function markOf(raw: DatabaseSync): DatabaseMark | undefined {
  if (!hasKvTable(raw)) return undefined;
  const row = raw.prepare("SELECT v FROM kv WHERE k = ?").get(DB_MARK_KEY) as { v?: unknown } | undefined;
  if (!row || typeof row.v !== "string") return undefined;
  try {
    const parsed: unknown = JSON.parse(row.v);
    return isMark(parsed) ? parsed : undefined;
  } catch {
    return undefined;
  }
}

/** Read the sidecar `mark.json` next to `dbFile`; undefined if missing or unreadable. */
export function readMarkFile(dbFile: string): DatabaseMark | undefined {
  const path = markFilePath(dbFile);
  if (!existsSync(path)) return undefined;
  try {
    const parsed: unknown = JSON.parse(readFileSync(path, "utf8"));
    return isMark(parsed) ? parsed : undefined;
  } catch {
    return undefined;
  }
}

/** Atomically write `mark.json` with `0600` permissions via a temp `.part` file + rename. */
export function writeMarkFile(dbFile: string, mark: DatabaseMark): void {
  const path = markFilePath(dbFile);
  mkdirSync(dirname(path), { recursive: true });
  const tmp = `${path}.part.${process.pid}`;
  writeFileSync(tmp, `${JSON.stringify(mark)}\n`, { mode: 0o600 });
  renameSync(tmp, path);
}

/**
 * Advance the monotonic database mark: write and commit to SQLite FIRST, then atomically update `mark.json`.
 * Using a savepoint lets callers invoke this safely whether or not an outer transaction is active.
 */
export function advanceMark(
  raw: DatabaseSync,
  dbFile: string,
  opts: { now?: number; floor?: number } = {},
): DatabaseMark {
  const now = opts.now ?? Date.now();
  const floor = opts.floor ?? 0;
  let next: DatabaseMark;
  raw.exec("SAVEPOINT ut_db_mark");
  try {
    const current = markOf(raw)?.count ?? 0;
    const count = Math.max(current, floor, 0) + 1;
    next = { count, at: now };
    raw.prepare("INSERT INTO kv(k, v) VALUES (?, ?) ON CONFLICT(k) DO UPDATE SET v = excluded.v")
      .run(DB_MARK_KEY, JSON.stringify(next));
    raw.exec("RELEASE SAVEPOINT ut_db_mark");
  } catch (e) {
    try { raw.exec("ROLLBACK TO SAVEPOINT ut_db_mark"); } catch { /* ignore */ }
    try { raw.exec("RELEASE SAVEPOINT ut_db_mark"); } catch { /* ignore */ }
    throw e;
  }
  writeMarkFile(dbFile, next);
  return next;
}

/**
 * Compare the sidecar `mark.json` against the mark committed in SQLite.
 * Returns `{ found, expected }` when the database is behind the sidecar (silent WAL truncation or stale restore).
 */
export function rollbackOf(
  raw: DatabaseSync,
  dbFile: string,
): { found: DatabaseMark | undefined; expected: DatabaseMark } | undefined {
  const expected = readMarkFile(dbFile);
  if (expected === undefined) return undefined;
  const found = markOf(raw);
  if (found !== undefined && found.count >= expected.count) return undefined;
  return { found, expected };
}

/**
 * Preserve the raw `-wal` file into `backups/rolledback-<count>.sqlite-wal` BEFORE WAL truncation/checkpointing
 * can overwrite or drop unrecovered frames. Returns the backup path if a `-wal` existed.
 */
export function keepRolledBackWal(
  dbFile: string,
  expected: DatabaseMark,
): string | undefined {
  const wal = `${dbFile}-wal`;
  if (!existsSync(wal)) return undefined;
  const dir = walBackupDir(dbFile);
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  const kept = join(dir, `rolledback-${expected.count}.sqlite-wal`);
  if (!existsSync(kept)) {
    copyFileSync(wal, kept);
  }
  return kept;
}

/**
 * After an intentional DB restore (e.g. deploy rollback), stamp a fresh mark strictly above any previous
 * sidecar count so the restored DB opens cleanly as the new authoritative timeline.
 */
export function stampRestoredDb(dbFile: string, now = Date.now()): DatabaseMark | undefined {
  const floor = readMarkFile(dbFile)?.count ?? 0;
  const raw = new DatabaseSync(dbFile);
  try {
    if (!hasKvTable(raw)) {
      rmSync(markFilePath(dbFile), { force: true });
      return undefined;
    }
    return advanceMark(raw, dbFile, { now, floor });
  } finally {
    raw.close();
  }
}

function totalChangesOf(raw: DatabaseSync): number {
  const row = raw.prepare("SELECT total_changes() AS n").get() as { n?: number } | undefined;
  return Number(row?.n ?? 0);
}

export interface MarkKeeper {
  /** Immediately flush a mark if writes occurred since the last mark. */
  flush: () => boolean;
  /** Stop the periodic timer and perform a final flush before closing the DB. */
  close: () => void;
}

/**
 * Keep advancing the DB mark every `everyMs` (default 60s) whenever SQLite `total_changes()` moved,
 * and flush once more on `close()`.
 */
export function keepMarking(
  raw: DatabaseSync,
  dbFile: string,
  opts: { everyMs?: number; onError?: (err: unknown) => void } = {},
): MarkKeeper {
  const everyMs = opts.everyMs ?? DEFAULT_MARK_INTERVAL_MS;
  let seen = totalChangesOf(raw);
  let closed = false;

  const flush = (): boolean => {
    if (closed) return false;
    try {
      const cur = totalChangesOf(raw);
      if (cur === seen) return false;
      advanceMark(raw, dbFile, { now: Date.now() });
      seen = totalChangesOf(raw);
      return true;
    } catch (err) {
      opts.onError?.(err);
      return false;
    }
  };

  const timer = setInterval(() => { flush(); }, everyMs);
  timer.unref();

  return {
    flush,
    close() {
      if (closed) return;
      clearInterval(timer);
      flush();
      closed = true;
    },
  };
}
