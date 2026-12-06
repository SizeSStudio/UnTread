import { mkdirSync } from "node:fs";
import { dirname } from "node:path";
import { DatabaseSync } from "node:sqlite";
import type { SensitivityLevel } from "./types.ts";

interface TableInfoRow {
  name: string;
}

interface SqlMasterRow {
  sql?: string | null;
}

interface CountRow {
  n: number;
}

export function domainDefaultSensitivity(domain: string): SensitivityLevel {
  if (domain.startsWith("work:")) return "public_work";
  if (domain === "study:personal") return "private_self";
  return "standard";
}

const dbWriteLocks = new WeakMap<DatabaseSync, Promise<void>>();
const dbIngestLocks = new WeakMap<DatabaseSync, Promise<void>>();

function runSerialized<T>(
  map: WeakMap<DatabaseSync, Promise<void>>,
  db: DatabaseSync,
  fn: () => Promise<T> | T,
): Promise<T> {
  const prev = map.get(db) ?? Promise.resolve();
  let release!: () => void;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  const tail = prev.then(() => gate);
  map.set(db, tail);

  return prev.then(async () => {
    try {
      return await fn();
    } finally {
      release();
      if (map.get(db) === tail) map.delete(db);
    }
  });
}

/** Serialize short DB write operations sharing one DatabaseSync connection so transactions never nest. */
export function withDbWriteLock<T>(db: DatabaseSync, fn: () => Promise<T> | T): Promise<T> {
  return runSerialized(dbWriteLocks, db, fn);
}

/** Serialize full ingest runs sharing one DatabaseSync connection without holding SQLite tx across async fetch. */
export function withDbIngestLock<T>(db: DatabaseSync, fn: () => Promise<T> | T): Promise<T> {
  return runSerialized(dbIngestLocks, db, fn);
}

function isQueryOnlyDb(db: DatabaseSync): boolean {
  try {
    const row = db.prepare("PRAGMA query_only").get() as { query_only?: number } | undefined;
    return Number(row?.query_only ?? 0) === 1;
  } catch {
    return false;
  }
}

function isReadOnlySqliteError(err: unknown): boolean {
  if (!err || typeof err !== "object") return false;
  const code = (err as { errcode?: unknown }).errcode;
  if (code === 8) return true; // SQLITE_READONLY
  const msg = err instanceof Error ? err.message : String(err);
  return /readonly database|attempt to write a readonly/i.test(msg);
}

/** Read-only probe checking whether any row across artifacts/events/claims/views needs sensitivity alignment. */
export function needsSensitivitySync(db: DatabaseSync): boolean {
  const row = db
    .prepare(`
      SELECT (
        EXISTS (
          SELECT 1 FROM artifacts
          WHERE (kind = 'feishu_dm' AND sensitivity != 'private_self')
             OR (domain LIKE 'work:%' AND sensitivity = 'standard' AND kind != 'feishu_dm')
             OR (domain = 'study:personal' AND sensitivity != 'private_self')
             OR (domain NOT LIKE 'work:%' AND domain != 'study:personal' AND sensitivity = 'public_work')
        )
        OR EXISTS (
          SELECT 1 FROM events
          WHERE (
            sensitivity != 'private_self'
            AND (
              kind = 'feishu_dm'
              OR artifact_id IN (SELECT id FROM artifacts WHERE kind = 'feishu_dm')
              OR event_key LIKE '%feishu:dm:%'
              OR event_key LIKE '%feishu_dm%'
              OR artifact_id LIKE '%feishu:dm:%'
              OR artifact_id LIKE '%feishu_dm%'
            )
          )
          OR (
            domain LIKE 'work:%' AND sensitivity = 'standard'
            AND kind != 'feishu_dm'
            AND (artifact_id IS NULL OR artifact_id NOT IN (SELECT id FROM artifacts WHERE kind = 'feishu_dm'))
          )
          OR (domain = 'study:personal' AND sensitivity != 'private_self')
          OR (domain NOT LIKE 'work:%' AND domain != 'study:personal' AND sensitivity = 'public_work')
        )
        OR EXISTS (
          SELECT 1 FROM claims
          WHERE (sensitivity != 'private_self' AND source_artifact IN (SELECT id FROM artifacts WHERE kind = 'feishu_dm'))
             OR (domain LIKE 'work:%' AND sensitivity = 'standard')
             OR (domain = 'study:personal' AND sensitivity != 'private_self')
             OR (domain NOT LIKE 'work:%' AND domain != 'study:personal' AND sensitivity = 'public_work')
        )
        OR EXISTS (
          SELECT 1 FROM views
          WHERE (sensitivity != 'private_self' AND source_artifact IN (SELECT id FROM artifacts WHERE kind = 'feishu_dm'))
             OR (domain LIKE 'work:%' AND sensitivity = 'standard')
             OR (domain = 'study:personal' AND sensitivity != 'private_self')
             OR (domain NOT LIKE 'work:%' AND domain != 'study:personal' AND sensitivity = 'public_work')
        )
      ) AS needed
    `)
    .get() as { needed?: number } | undefined;
  return Number(row?.needed ?? 0) === 1;
}

/**
 * Align sensitivity columns with domain & DM redlines only when out-of-sync rows exist.
 * Skips all writes on read-only / query_only DBs or when no rows need updating.
 * Returns true if UPDATE statements were executed, false if skipped.
 */
export function syncSensitivityByDomain(db: DatabaseSync): boolean {
  if (isQueryOnlyDb(db)) return false;
  if (!needsSensitivitySync(db)) return false;

  const ownTx = !db.isTransaction;
  try {
    if (ownTx) db.exec("BEGIN IMMEDIATE;");
    // 1. CRITICAL: Private Feishu DMs (feishu_dm) are ALWAYS private_self, even when domain starts with work:
    db.exec(`
      UPDATE artifacts SET sensitivity = 'private_self'
        WHERE kind = 'feishu_dm' AND sensitivity != 'private_self';
      UPDATE events SET sensitivity = 'private_self'
        WHERE sensitivity != 'private_self'
          AND (
            kind = 'feishu_dm'
            OR artifact_id IN (SELECT id FROM artifacts WHERE kind = 'feishu_dm')
            OR event_key LIKE '%feishu:dm:%'
            OR event_key LIKE '%feishu_dm%'
            OR artifact_id LIKE '%feishu:dm:%'
            OR artifact_id LIKE '%feishu_dm%'
          );
      UPDATE claims SET sensitivity = 'private_self'
        WHERE sensitivity != 'private_self'
          AND source_artifact IN (SELECT id FROM artifacts WHERE kind = 'feishu_dm');
      UPDATE views SET sensitivity = 'private_self'
        WHERE sensitivity != 'private_self'
          AND source_artifact IN (SELECT id FROM artifacts WHERE kind = 'feishu_dm');
    `);

    // 2. Align row-level sensitivity with domain boundaries across all 4 tables:
    //   work:* -> public_work (NEVER overwrites explicit private_self or feishu_dm)
    //   study:personal -> private_self
    //   study:tradition / study:ai / ref:external / archive:legacy -> standard
    db.exec(`
      UPDATE artifacts SET sensitivity = 'public_work'
        WHERE domain LIKE 'work:%' AND sensitivity = 'standard' AND kind != 'feishu_dm';
      UPDATE events SET sensitivity = 'public_work'
        WHERE domain LIKE 'work:%' AND sensitivity = 'standard'
          AND kind != 'feishu_dm'
          AND (artifact_id IS NULL OR artifact_id NOT IN (SELECT id FROM artifacts WHERE kind = 'feishu_dm'));
      UPDATE claims SET sensitivity = 'public_work'
        WHERE domain LIKE 'work:%' AND sensitivity = 'standard';
      UPDATE views SET sensitivity = 'public_work'
        WHERE domain LIKE 'work:%' AND sensitivity = 'standard';
    `);
    for (const tbl of ["artifacts", "events", "claims", "views"]) {
      db.exec(`
        UPDATE ${tbl} SET sensitivity = 'private_self'
          WHERE domain = 'study:personal' AND sensitivity != 'private_self';
        UPDATE ${tbl} SET sensitivity = 'standard'
          WHERE domain NOT LIKE 'work:%' AND domain != 'study:personal' AND sensitivity = 'public_work';
      `);
    }
    if (ownTx && db.isTransaction) db.exec("COMMIT;");
    return true;
  } catch (err) {
    if (ownTx && db.isTransaction) {
      try { db.exec("ROLLBACK;"); } catch { /* ignore */ }
    }
    if (isReadOnlySqliteError(err)) return false;
    throw err;
  }
}

export function openDb(dbPath: string, opts?: { readOnly?: boolean }): DatabaseSync {
  if (opts?.readOnly) {
    const db = new DatabaseSync(dbPath, { readOnly: true });
    db.exec("PRAGMA busy_timeout = 2500; PRAGMA query_only = ON;");
    return db;
  }
  if (dbPath !== ":memory:") {
    mkdirSync(dirname(dbPath), { recursive: true });
  }
  const db = new DatabaseSync(dbPath);
  db.exec("PRAGMA busy_timeout = 15000;");
  if (dbPath !== ":memory:") {
    db.exec("PRAGMA journal_mode = WAL;");
    db.exec("PRAGMA synchronous = NORMAL;");
  }
  initSchema(db);
  return db;
}

export function initSchema(db: DatabaseSync): void {
  if (isQueryOnlyDb(db)) return;
  db.exec(`
    CREATE TABLE IF NOT EXISTS meta(
      key TEXT PRIMARY KEY,
      val TEXT NOT NULL
    );

    -- Primitive 1: Persistent Entity Registry (person | org | repo | project | topic | domain)
    CREATE TABLE IF NOT EXISTS entities(
      id TEXT PRIMARY KEY,
      kind TEXT NOT NULL,
      domain TEXT NOT NULL,
      name TEXT NOT NULL,
      summary TEXT NOT NULL DEFAULT '',
      aliases_json TEXT NOT NULL DEFAULT '[]',
      meta_json TEXT NOT NULL DEFAULT '{}',
      source TEXT NOT NULL DEFAULT 'auto',
      updated_at TEXT NOT NULL DEFAULT ''
    );

    -- Primitive 2: Incremental Federated Artifacts (with content sha256 dedup)
    CREATE TABLE IF NOT EXISTS artifacts(
      id TEXT PRIMARY KEY,
      kind TEXT NOT NULL,
      category TEXT NOT NULL DEFAULT 'repo_doc',
      domain TEXT NOT NULL,
      entity_id TEXT,
      mount_id TEXT NOT NULL,
      uri TEXT NOT NULL,
      title TEXT NOT NULL,
      summary TEXT NOT NULL DEFAULT '',
      mtime INTEGER NOT NULL DEFAULT 0,
      bytes INTEGER NOT NULL DEFAULT 0,
      parsed_chars INTEGER NOT NULL DEFAULT 0,
      headings_json TEXT NOT NULL DEFAULT '[]',
      parse_status TEXT NOT NULL DEFAULT 'ok',
      parse_note TEXT NOT NULL DEFAULT '',
      content_sha256 TEXT NOT NULL DEFAULT '',
      duplicate_of TEXT,
      last_seen_run TEXT NOT NULL DEFAULT '',
      sensitivity TEXT NOT NULL DEFAULT 'standard'
    );
    CREATE INDEX IF NOT EXISTS idx_artifacts_domain ON artifacts(domain);
    CREATE INDEX IF NOT EXISTS idx_artifacts_entity ON artifacts(entity_id);
    CREATE INDEX IF NOT EXISTS idx_artifacts_mtime ON artifacts(mtime DESC);
    CREATE INDEX IF NOT EXISTS idx_artifacts_uri ON artifacts(uri);

    -- Primitive 3: Append-Only Event & Decision Ledger
    CREATE TABLE IF NOT EXISTS events(
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      event_key TEXT UNIQUE,
      kind TEXT NOT NULL,
      domain TEXT NOT NULL,
      entity_id TEXT,
      ts TEXT NOT NULL,
      agent TEXT NOT NULL DEFAULT '',
      summary TEXT NOT NULL,
      artifact_id TEXT,
      decision_cues INTEGER NOT NULL DEFAULT 0,
      sensitivity TEXT NOT NULL DEFAULT 'standard'
    );
    CREATE INDEX IF NOT EXISTS idx_events_entity ON events(entity_id);
    CREATE INDEX IF NOT EXISTS idx_events_ts ON events(ts DESC);

    -- Primitive 4: Persistent Temporal Claims (active | rejected | superseded | disputed | hypothesis)
    CREATE TABLE IF NOT EXISTS claims(
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      claim_key TEXT UNIQUE,
      domain TEXT NOT NULL,
      entity_id TEXT,
      topic TEXT NOT NULL,
      text TEXT NOT NULL,
      status TEXT NOT NULL DEFAULT 'active',
      superseded_by TEXT,
      source_artifact TEXT,
      doc_date TEXT NOT NULL DEFAULT '',
      confidence REAL NOT NULL DEFAULT 0.8,
      human_locked INTEGER NOT NULL DEFAULT 0,
      updated_at TEXT NOT NULL DEFAULT '',
      sensitivity TEXT NOT NULL DEFAULT 'standard'
    );
    CREATE INDEX IF NOT EXISTS idx_claims_status ON claims(status);
    CREATE INDEX IF NOT EXISTS idx_claims_entity ON claims(entity_id);

    -- Primitive 5: Quarantined Views (never mixed into primary claims)
    CREATE TABLE IF NOT EXISTS views(
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      view_key TEXT UNIQUE,
      domain TEXT NOT NULL,
      entity_id TEXT,
      observer TEXT NOT NULL,
      topic TEXT NOT NULL,
      text TEXT NOT NULL,
      source_artifact TEXT,
      sensitivity TEXT NOT NULL DEFAULT 'standard'
    );

    -- Ontology & Wikilink Graph
    CREATE TABLE IF NOT EXISTS graph_edges(
      src TEXT NOT NULL,
      dst TEXT NOT NULL,
      rel TEXT NOT NULL,
      weight REAL NOT NULL DEFAULT 1.0,
      PRIMARY KEY (src, dst, rel)
    );
    CREATE INDEX IF NOT EXISTS idx_edges_dst ON graph_edges(dst);

    -- Section-aware L2 chunks
    CREATE TABLE IF NOT EXISTS chunks(
      cid INTEGER PRIMARY KEY AUTOINCREMENT,
      artifact_id TEXT NOT NULL,
      domain TEXT NOT NULL,
      entity_id TEXT,
      ord INTEGER NOT NULL DEFAULT 0,
      heading TEXT NOT NULL DEFAULT '',
      raw_text TEXT NOT NULL,
      est_tokens INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX IF NOT EXISTS idx_chunks_art ON chunks(artifact_id);

    CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
      heading_tok,
      body_tok,
      content='',
      contentless_delete=1,
      tokenize='unicode61'
    );

    -- Optional embedding vectors (populated when UNTREAD_EMBED_URL is configured)
    CREATE TABLE IF NOT EXISTS chunk_vectors(
      cid INTEGER PRIMARY KEY,
      model TEXT NOT NULL,
      dims INTEGER NOT NULL,
      vec BLOB NOT NULL
    );

    -- Persistent binary/HTML/OCR parse cache keyed by (uri, mtime, bytes), gzip-compressed
    CREATE TABLE IF NOT EXISTS parse_cache(
      uri TEXT PRIMARY KEY,
      mtime INTEGER NOT NULL,
      bytes INTEGER NOT NULL,
      text TEXT NOT NULL DEFAULT '',
      text_gz BLOB,
      headings_json TEXT NOT NULL DEFAULT '[]',
      parse_status TEXT NOT NULL DEFAULT 'ok',
      parse_note TEXT NOT NULL DEFAULT ''
    );

    -- Persistent Human Overrides (writeback from Console / MCP; governs search, entity routing, claims)
    CREATE TABLE IF NOT EXISTS human_overrides(
      target_key TEXT PRIMARY KEY,
      target_kind TEXT NOT NULL,
      verdict TEXT NOT NULL,
      reassign_entity TEXT,
      reassign_domain TEXT,
      claim_status TEXT,
      note TEXT NOT NULL DEFAULT '',
      updated_at TEXT NOT NULL
    );

    -- Persistent MCP / Node KB query observation & telemetry log
    CREATE TABLE IF NOT EXISTS mcp_calls(
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      ts TEXT NOT NULL,
      client TEXT NOT NULL DEFAULT 'unknown',
      tool TEXT NOT NULL,
      args_json TEXT NOT NULL DEFAULT '{}',
      latency_ms REAL NOT NULL DEFAULT 0,
      hit_count INTEGER NOT NULL DEFAULT 0,
      returned_tokens INTEGER NOT NULL DEFAULT 0,
      full_docs_tokens INTEGER NOT NULL DEFAULT 0,
      saved_tokens INTEGER NOT NULL DEFAULT 0,
      routed_domains TEXT NOT NULL DEFAULT '',
      top_titles TEXT NOT NULL DEFAULT '',
      is_zero_hit INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX IF NOT EXISTS idx_mcp_calls_ts ON mcp_calls(ts DESC);
  `);

  // Safe migrations for existing databases
  const ensureCol = (table: string, col: string, ddl: string) => {
    const cols = db.prepare(`PRAGMA table_info(${table})`).all() as unknown as TableInfoRow[];
    if (!cols.some((c) => c.name === col)) db.exec(`ALTER TABLE ${table} ADD COLUMN ${ddl};`);
  };
  ensureCol("entities", "source", "source TEXT NOT NULL DEFAULT 'auto'");
  ensureCol("entities", "updated_at", "updated_at TEXT NOT NULL DEFAULT ''");
  ensureCol("artifacts", "category", "category TEXT NOT NULL DEFAULT 'repo_doc'");
  ensureCol("artifacts", "content_sha256", "content_sha256 TEXT NOT NULL DEFAULT ''");
  ensureCol("artifacts", "duplicate_of", "duplicate_of TEXT");
  ensureCol("artifacts", "last_seen_run", "last_seen_run TEXT NOT NULL DEFAULT ''");
  ensureCol("events", "event_key", "event_key TEXT");
  ensureCol("claims", "claim_key", "claim_key TEXT");
  ensureCol("claims", "doc_date", "doc_date TEXT NOT NULL DEFAULT ''");
  ensureCol("claims", "confidence", "confidence REAL NOT NULL DEFAULT 0.8");
  ensureCol("claims", "human_locked", "human_locked INTEGER NOT NULL DEFAULT 0");
  ensureCol("views", "view_key", "view_key TEXT");
  ensureCol("artifacts", "sensitivity", "sensitivity TEXT NOT NULL DEFAULT 'standard'");
  ensureCol("events", "sensitivity", "sensitivity TEXT NOT NULL DEFAULT 'standard'");
  ensureCol("claims", "sensitivity", "sensitivity TEXT NOT NULL DEFAULT 'standard'");
  ensureCol("views", "sensitivity", "sensitivity TEXT NOT NULL DEFAULT 'standard'");
  ensureCol("parse_cache", "text_gz", "text_gz BLOB");

  // Migrate legacy content-bearing chunks_fts to contentless_delete=1 FTS5
  const ftsRow = db
    .prepare("SELECT sql FROM sqlite_master WHERE type='table' AND name='chunks_fts'")
    .get() as unknown as SqlMasterRow | undefined;
  if (ftsRow?.sql && !String(ftsRow.sql).includes("contentless_delete")) {
    db.exec(`
      DROP TABLE chunks_fts;
      CREATE VIRTUAL TABLE chunks_fts USING fts5(
        heading_tok,
        body_tok,
        content='',
        contentless_delete=1,
        tokenize='unicode61'
      );
    `);
  }

  syncSensitivityByDomain(db);

  const nullClaimRow = db
    .prepare("SELECT COUNT(*) AS n FROM claims WHERE claim_key IS NULL")
    .get() as unknown as CountRow | undefined;
  if (Number(nullClaimRow?.n ?? 0) > 0) {
    db.exec("DELETE FROM claims WHERE claim_key IS NULL AND human_locked = 0;");
  }
  const nullViewRow = db
    .prepare("SELECT COUNT(*) AS n FROM views WHERE view_key IS NULL")
    .get() as unknown as CountRow | undefined;
  if (Number(nullViewRow?.n ?? 0) > 0) {
    db.exec("DELETE FROM views WHERE view_key IS NULL;");
  }
  db.exec(`CREATE UNIQUE INDEX IF NOT EXISTS idx_events_key ON events(event_key) WHERE event_key IS NOT NULL;`);
  db.exec(`CREATE UNIQUE INDEX IF NOT EXISTS idx_claims_key ON claims(claim_key) WHERE claim_key IS NOT NULL;`);
  db.exec(`CREATE UNIQUE INDEX IF NOT EXISTS idx_views_key ON views(view_key) WHERE view_key IS NOT NULL;`);
  // Ingest deletes claims/views/events by source artifact for every re-indexed or vanished artifact; without these
  // each of those deletes was a full table scan (#93).
  db.exec(`
    CREATE INDEX IF NOT EXISTS idx_claims_source ON claims(source_artifact);
    CREATE INDEX IF NOT EXISTS idx_views_source ON views(source_artifact);
    CREATE INDEX IF NOT EXISTS idx_events_artifact ON events(artifact_id);
  `);
}

export function deleteArtifactAndChunks(db: DatabaseSync, artifactId: string): void {
  const cids = db.prepare("SELECT cid FROM chunks WHERE artifact_id = ?").all(artifactId) as unknown as {
    cid: number;
  }[];
  const delFts = db.prepare("DELETE FROM chunks_fts WHERE rowid = ?");
  const delVec = db.prepare("DELETE FROM chunk_vectors WHERE cid = ?");
  for (const r of cids) {
    delFts.run(r.cid);
    delVec.run(r.cid);
  }
  db.prepare("DELETE FROM chunks WHERE artifact_id = ?").run(artifactId);
  db.prepare("DELETE FROM graph_edges WHERE src = ? OR dst = ?").run(artifactId, artifactId);
  db.prepare("DELETE FROM artifacts WHERE id = ?").run(artifactId);
}

export function compactDb(db: DatabaseSync): void {
  syncSensitivityByDomain(db);
  try {
    db.exec("INSERT INTO chunks_fts(chunks_fts) VALUES('optimize');");
  } catch {
    // ignore
  }
  try {
    db.exec("PRAGMA wal_checkpoint(TRUNCATE);");
  } catch {
    // ignore
  }
  db.exec("VACUUM;");
  try {
    db.exec("PRAGMA wal_checkpoint(TRUNCATE);");
  } catch {
    // ignore
  }
}
