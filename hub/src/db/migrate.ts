// Versioned migrations (04 「约定」): PRAGMA user_version starts at 1 and only grows, each step an addition (tables,
// columns, indexes). One file per version, applied in its own transaction.
import { chmodSync, existsSync, readdirSync, readFileSync, statSync, unlinkSync } from "node:fs";
import { dirname, join } from "node:path";
import type { Db } from "./db.ts";

const sql = (name: string) => readFileSync(new URL(name, import.meta.url), "utf8");
const PRE_MIGRATE_RE = /^pre-migrate-v\d+-\d+(?:-\d+)?\.db$/;
const PRE_MIGRATE_KEEP = 3;

export const MIGRATIONS: { version: number; file: string }[] = [
  { version: 1, file: "v1.sql" },
  { version: 2, file: "v2.sql" },
  { version: 3, file: "v3.sql" },
  { version: 4, file: "v4.sql" },
  { version: 5, file: "v5.sql" },
  { version: 6, file: "v6.sql" },
  { version: 7, file: "v7.sql" },
  { version: 8, file: "v8.sql" },
  { version: 9, file: "v9.sql" },
];
export const LATEST = MIGRATIONS[MIGRATIONS.length - 1]!.version;

/**
 * Best-effort pre-migration snapshot via `VACUUM INTO` for existing file-backed DBs (`from > 0`).
 * Folds WAL into a self-contained `.db` beside the live database and keeps the latest 3 snapshots.
 */
function snapshotBeforeMigrate(db: Db, from: number): void {
  const file = db.file;
  if (from <= 0 || !file || file === ":memory:") return;
  try {
    const dir = dirname(file);
    const ts = Date.now();
    let snap = join(dir, `pre-migrate-v${from}-${ts}.db`);
    for (let i = 1; existsSync(snap); i++) snap = join(dir, `pre-migrate-v${from}-${ts}-${i}.db`);
    db.raw.exec(`VACUUM INTO '${snap.replace(/'/g, "''")}'`);
    try { chmodSync(snap, 0o600); } catch { /* best-effort */ }
    const existing = readdirSync(dir)
      .filter((name) => PRE_MIGRATE_RE.test(name))
      .map((name) => {
        const p = join(dir, name);
        let mtime = 0;
        try { mtime = statSync(p).mtimeMs; } catch { /* ignore */ }
        return { name, p, mtime };
      })
      .sort((a, b) => b.mtime - a.mtime || b.name.localeCompare(a.name));
    for (const old of existing.slice(PRE_MIGRATE_KEEP)) {
      try { unlinkSync(old.p); } catch { /* best-effort */ }
    }
  } catch {
    // Best-effort: never abort a valid migration if snapshot creation or cleanup fails
  }
}

export function migrate(db: Db): { from: number; to: number } {
  const from = db.userVersion();
  // a DB written by newer code: refuse rather than run against columns we don't know
  if (from > LATEST) throw new Error(`database is at schema ${from}, this hub knows up to ${LATEST}; upgrade the hub`);
  const pending = MIGRATIONS.filter((m) => m.version > from);
  if (pending.length > 0) snapshotBeforeMigrate(db, from);
  for (const m of pending) {
    db.tx(() => {
      db.raw.exec(sql(m.file));
      db.raw.exec(`PRAGMA user_version = ${m.version}`);
    });
  }
  return { from, to: db.userVersion() };
}

/** All migration SQL in order, for the test that compares it with docs/tech/04. */
export const allSql = () => MIGRATIONS.map((m) => sql(m.file)).join("\n");
