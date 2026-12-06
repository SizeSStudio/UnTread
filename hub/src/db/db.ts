// The hub's one SQLite connection (docs/tech/04 「约定」). Synchronous writes, nestable tx() whose outer level is
// BEGIN IMMEDIATE, so change_log seq order is commit order. Cross-module state changes go only through the DB + emit (03).
import { DatabaseSync, type SQLInputValue } from "node:sqlite";
import { existsSync, mkdirSync, statSync } from "node:fs";
import { dirname } from "node:path";
import { migrate } from "./migrate.ts";
import {
  advanceMark,
  keepMarking,
  keepRolledBackWal,
  markOf,
  readMarkFile,
  rollbackOf,
  type MarkKeeper,
  type RollbackInfo,
} from "./database-mark.ts";

export type Row = Record<string, unknown>;
export type Op = "upsert" | "delete";

export interface QuickCheckResult {
  ok: boolean;
  messages: string[];
  checkedAt: number;
}

export interface OpenDbOpts {
  /** Heartbeat interval for monotonic DB mark persistence (default 60s; file-backed DBs only). */
  markIntervalMs?: number;
}

function isMemoryFile(file: string): boolean {
  return file === ":memory:" || file.startsWith("file::memory:");
}

export class Db {
  readonly raw: DatabaseSync;
  readonly file: string;
  readonly rollbackInfo?: RollbackInfo;
  readonly quickCheckResult?: QuickCheckResult;
  #depth = 0;
  #markKeeper?: MarkKeeper;
  #closed = false;

  constructor(file: string) {
    this.file = file;
    const fileBacked = !isMemoryFile(file);
    let hadUncleanWal = false;
    if (fileBacked) {
      mkdirSync(dirname(file), { recursive: true });
      const walPath = `${file}-wal`;
      if (existsSync(walPath)) {
        try { hadUncleanWal = statSync(walPath).size > 0; } catch { hadUncleanWal = false; }
      }
    }
    this.raw = new DatabaseSync(file);
    this.raw.exec("PRAGMA busy_timeout=5000; PRAGMA foreign_keys=OFF;");
    if (fileBacked) {
      // Check for silent WAL truncation / rollback BEFORE any write or checkpoint can truncate `-wal`.
      const rb = rollbackOf(this.raw, file);
      if (rb) {
        const walBackupPath = keepRolledBackWal(file, rb.expected);
        this.rollbackInfo = {
          found: rb.found,
          expected: rb.expected,
          ...(walBackupPath ? { walBackupPath } : {}),
          detectedAt: Date.now(),
        };
      }
    }
    this.raw.exec("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;");
    if (fileBacked && (hadUncleanWal || this.rollbackInfo)) {
      const rows = this.raw.prepare("PRAGMA quick_check").all() as Array<{ quick_check?: unknown }>;
      const messages = rows.map((r) => String(r.quick_check ?? "")).filter(Boolean);
      const ok = messages.length === 1 && messages[0] === "ok";
      this.quickCheckResult = { ok, messages, checkedAt: Date.now() };
    }
  }

  /** Enable monotonic DB mark tracking for file-backed databases after schema migration completes. */
  startMarkGuard(everyMs?: number): void {
    if (isMemoryFile(this.file) || this.#closed || this.#markKeeper) return;
    const dbMark = markOf(this.raw);
    const fileMark = readMarkFile(this.file);
    if (!dbMark || !fileMark || this.rollbackInfo) {
      advanceMark(this.raw, this.file, {
        now: Date.now(),
        floor: Math.max(this.rollbackInfo?.expected.count ?? 0, fileMark?.count ?? 0),
      });
    }
    this.#markKeeper = keepMarking(this.raw, this.file, { everyMs });
  }

  /** Force an immediate mark flush if writes occurred since the last mark (no-op for :memory:). */
  flushMark(): boolean {
    return this.#markKeeper?.flush() ?? false;
  }

  /** Nestable transaction; only the outermost level commits. A throw anywhere rolls the whole thing back. */
  tx<T>(fn: () => T): T {
    if (this.#depth > 0) {
      this.#depth++;
      try { return fn(); } finally { this.#depth--; }
    }
    this.raw.exec("BEGIN IMMEDIATE");
    this.#depth = 1;
    try {
      const out = fn();
      if (out instanceof Promise) throw new Error("tx() takes a synchronous function");
      this.raw.exec("COMMIT");
      return out;
    } catch (e) {
      try { this.raw.exec("ROLLBACK"); } catch { /* already rolled back */ }
      throw e;
    } finally {
      this.#depth = 0;
    }
  }

  one<T = Row>(sql: string, ...args: SQLInputValue[]): T | undefined { return this.raw.prepare(sql).get(...args) as T | undefined; }
  all<T = Row>(sql: string, ...args: SQLInputValue[]): T[] { return this.raw.prepare(sql).all(...args) as T[]; }
  run(sql: string, ...args: SQLInputValue[]) { return this.raw.prepare(sql).run(...args); }

  /** Explicit change_log entry (04 §10.1 「显式」): call it inside the same tx() as the write it reports. */
  emit(entity: string, ref: string | number, op: Op = "upsert") {
    this.run("INSERT INTO change_log(entity, ref, op) VALUES (?, ?, ?)", entity, String(ref), op);
  }

  kvGet(k: string): string | undefined { return this.one<{ v: string }>("SELECT v FROM kv WHERE k = ?", k)?.v; }
  kvSet(k: string, v: string) { this.run("INSERT INTO kv(k, v) VALUES (?, ?) ON CONFLICT(k) DO UPDATE SET v = excluded.v", k, v); }

  userVersion(): number { return Number(this.one<{ user_version: number }>("PRAGMA user_version")?.user_version ?? 0); }

  close() {
    if (this.#closed) return;
    this.#closed = true;
    try { this.#markKeeper?.close(); } finally {
      this.#markKeeper = undefined;
      this.raw.close();
    }
  }
}

/** Open (creating if needed) and bring the schema up to date. */
export function openDb(file: string, opts: OpenDbOpts = {}): Db {
  const db = new Db(file);
  try {
    migrate(db);
    db.startMarkGuard(opts.markIntervalMs);
  } catch (e) {
    db.close();
    throw e;
  }
  return db;
}

/**
 * 04 §10.4: should a client that has seen everything up to `after` get a `reset` instead of a replay? True when it is
 * behind and the rows it would need were already cleaned up.
 */
export function needsReset(db: Db, after: number): boolean {
  const r = db.one<{ lo: number | null; hi: number | null }>(
    "SELECT (SELECT MIN(seq) FROM change_log) AS lo, (SELECT seq FROM sqlite_sequence WHERE name = 'change_log') AS hi");
  const lo = r?.lo ?? null, hi = r?.hi ?? 0;
  return after < hi && (lo === null || after + 1 < lo);
}
