import { existsSync, mkdirSync, statSync } from "node:fs";
import { hostname } from "node:os";
import { dirname } from "node:path";
import { DatabaseSync, type SQLInputValue } from "node:sqlite";
import type { SensitivityLevel } from "./types.ts";

export const WAL_JOURNAL_SIZE_LIMIT_BYTES = 64 * 1024 * 1024; // 64 MiB
export const DEFAULT_LEASE_TTL_MS = 60_000;
export const DEFAULT_HEARTBEAT_INTERVAL_MS = 15_000;
export const PARSE_CACHE_RETENTION_MS = 7 * 86_400_000;
export const SQLITE_READONLY_RECOVERY = 264;

export interface IngestLeaseHolder {
  ownerRunId: string;
  ownerPid: number;
  ownerHost: string;
  epoch: number;
  acquiredAt: number;
  heartbeatAt: number;
  leaseUntil: number;
}

export interface IngestLease {
  runId: string;
  pid: number;
  host: string;
  epoch: number;
  leaseUntil: number;
}

export class IngestLeaseBusyError extends Error {
  readonly code = "INGEST_LEASE_BUSY";
  readonly holder: IngestLeaseHolder;
  constructor(holder: IngestLeaseHolder) {
    super(
      `KB ingest lease is currently held by run=${holder.ownerRunId} (pid=${holder.ownerPid}, host=${holder.ownerHost}, epoch=${holder.epoch}, lease_until=${new Date(holder.leaseUntil).toISOString()})`,
    );
    this.name = "IngestLeaseBusyError";
    this.holder = holder;
  }
}

export class IngestLeaseLostError extends Error {
  readonly code = "INGEST_LEASE_LOST";
  readonly lease: IngestLease;
  constructor(lease: IngestLease) {
    super(
      `KB ingest lease was lost before commit (run=${lease.runId}, pid=${lease.pid}, epoch=${lease.epoch}); transaction aborted without modifying DB.`,
    );
    this.name = "IngestLeaseLostError";
    this.lease = lease;
  }
}

export class KbReadOnlyRecoveryError extends Error {
  readonly errcode = SQLITE_READONLY_RECOVERY;
  readonly dbPath: string;
  constructor(dbPath: string, cause?: unknown) {
    super(
      `KB SQLite requires WAL recovery (SQLITE_READONLY_RECOVERY / 264) for ${dbPath}; read-only handles will not switch to read-write. Run "ut kb recover" (or "npm run kb -- recover") or wait for the single writer.`,
    );
    this.name = "KbReadOnlyRecoveryError";
    this.dbPath = dbPath;
    if (cause !== undefined) (this as { cause?: unknown }).cause = cause;
  }
}

export function isLocalPidAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  if (pid === process.pid) return true;
  try {
    process.kill(pid, 0);
    return true;
  } catch (err) {
    const code = (err as NodeJS.ErrnoException)?.code;
    return code === "EPERM";
  }
}

/** True when a crash left a non-empty -wal without its -shm index; RO readers must not recover/write it. */
export function hasUnrecoveredWalWithoutShm(dbPath: string): boolean {
  if (!dbPath || dbPath === ":memory:") return false;
  const walPath = `${dbPath}-wal`;
  const shmPath = `${dbPath}-shm`;
  if (!existsSync(walPath) || existsSync(shmPath)) return false;
  try {
    return statSync(walPath).size > 0;
  } catch {
    return false;
  }
}

export function isReadOnlyRecoveryError(err: unknown, dbPath?: string): boolean {
  if (err instanceof KbReadOnlyRecoveryError) return true;
  if (!err || typeof err !== "object") return false;
  const e = err as { errcode?: unknown; errstr?: unknown; message?: unknown };
  const code = Number(e.errcode);
  if (code === SQLITE_READONLY_RECOVERY) return true;
  const text = `${String(e.errstr ?? "")} ${String(e.message ?? "")}`;
  if (/readonly.*recovery|SQLITE_READONLY_RECOVERY|unable to open.*shm/i.test(text)) return true;
  if ((code === 8 || code === 14) && dbPath && existsSync(`${dbPath}-wal`)) return true;
  return false;
}

export function withReadOnlyDb<T>(dbPath: string, fn: (db: DatabaseSync) => T): T {
  if (!dbPath || dbPath === ":memory:" || !existsSync(dbPath)) {
    throw new Error(`KB database not found: ${dbPath}`);
  }
  if (hasUnrecoveredWalWithoutShm(dbPath)) {
    throw new KbReadOnlyRecoveryError(dbPath);
  }
  let db: DatabaseSync | null = null;
  try {
    db = openDb(dbPath, { readOnly: true });
    return fn(db);
  } catch (err) {
    if (isReadOnlyRecoveryError(err, dbPath)) {
      throw new KbReadOnlyRecoveryError(dbPath, err);
    }
    throw err;
  } finally {
    if (db) {
      try { db.close(); } catch { /* ignore */ }
    }
  }
}

function getMainDbFilePath(db: DatabaseSync): string {
  try {
    const rows = db.prepare("PRAGMA database_list").all() as unknown as { name?: string; file?: string }[];
    const main = rows.find((r) => r.name === "main");
    return typeof main?.file === "string" ? main.file : "";
  } catch {
    return "";
  }
}

function readWalSizeBytes(dbFile: string): number {
  if (!dbFile) return 0;
  try {
    const walPath = `${dbFile}-wal`;
    return existsSync(walPath) ? statSync(walPath).size : 0;
  } catch {
    return 0;
  }
}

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
    if (hasUnrecoveredWalWithoutShm(dbPath)) {
      throw new KbReadOnlyRecoveryError(dbPath);
    }
    let db: DatabaseSync | null = null;
    try {
      db = new DatabaseSync(dbPath, { readOnly: true });
      db.exec("PRAGMA busy_timeout = 2500; PRAGMA query_only = ON;");
      return db;
    } catch (err) {
      if (db) {
        try { db.close(); } catch { /* ignore */ }
      }
      if (isReadOnlyRecoveryError(err, dbPath)) {
        throw new KbReadOnlyRecoveryError(dbPath, err);
      }
      throw err;
    }
  }
  if (dbPath !== ":memory:") {
    mkdirSync(dirname(dbPath), { recursive: true });
  }
  const db = new DatabaseSync(dbPath);
  try {
    db.exec("PRAGMA busy_timeout = 15000;");
    if (dbPath !== ":memory:") {
      try {
        const pc = Number((db.prepare("PRAGMA page_count").get() as { page_count?: number } | undefined)?.page_count ?? 0);
        if (pc === 0) db.exec("PRAGMA auto_vacuum = INCREMENTAL;");
      } catch {
        // ignore on older or busy DBs; compactDb will switch auto_vacuum on VACUUM
      }
      db.exec("PRAGMA journal_mode = WAL;");
      db.exec("PRAGMA synchronous = NORMAL;");
      db.exec(`PRAGMA journal_size_limit = ${WAL_JOURNAL_SIZE_LIMIT_BYTES};`);
      db.exec("PRAGMA wal_autocheckpoint = 1000;");
    }
    initSchema(db);
    return db;
  } catch (err) {
    try { db.close(); } catch { /* ignore */ }
    throw err;
  }
}

export function initSchema(db: DatabaseSync): void {
  if (isQueryOnlyDb(db)) return;
  db.exec(`
    CREATE TABLE IF NOT EXISTS meta(
      key TEXT PRIMARY KEY,
      val TEXT NOT NULL
    );

    -- Cross-process single-writer CAS lease for KB ingest / compact / recover
    CREATE TABLE IF NOT EXISTS ingest_lease(
      id INTEGER PRIMARY KEY CHECK (id = 1),
      owner_run_id TEXT NOT NULL DEFAULT '',
      owner_pid INTEGER NOT NULL DEFAULT 0,
      owner_host TEXT NOT NULL DEFAULT '',
      epoch INTEGER NOT NULL DEFAULT 0,
      acquired_at INTEGER NOT NULL DEFAULT 0,
      heartbeat_at INTEGER NOT NULL DEFAULT 0,
      lease_until INTEGER NOT NULL DEFAULT 0
    );
    INSERT OR IGNORE INTO ingest_lease(id) VALUES (1);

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

    -- Primitive 2: Incremental Federated Artifacts (with content sha256 dedup, Wave 1 curation & Vault metadata)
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
      sensitivity TEXT NOT NULL DEFAULT 'standard',
      doc_class TEXT NOT NULL DEFAULT 'research_ref',
      doc_class_confidence REAL NOT NULL DEFAULT 1.0,
      entity_confidence REAL NOT NULL DEFAULT 1.0,
      classification_source TEXT NOT NULL DEFAULT 'l2_rule',
      classification_reason TEXT NOT NULL DEFAULT '',
      inbox_state TEXT NOT NULL DEFAULT 'none',
      doc_family_id TEXT NOT NULL DEFAULT '',
      version_rank TEXT NOT NULL DEFAULT '{}',
      version_label TEXT NOT NULL DEFAULT '',
      lifecycle_status TEXT NOT NULL DEFAULT 'canonical',
      lifecycle_source TEXT NOT NULL DEFAULT 'auto',
      superseded_by TEXT,
      blob_key TEXT NOT NULL DEFAULT '',
      blob_sha256 TEXT NOT NULL DEFAULT '',
      blob_encoding TEXT NOT NULL DEFAULT 'identity',
      blob_bytes INTEGER NOT NULL DEFAULT 0,
      original_bytes INTEGER NOT NULL DEFAULT 0,
      blob_mime TEXT NOT NULL DEFAULT '',
      vault_status TEXT NOT NULL DEFAULT 'none',
      origin_node TEXT NOT NULL DEFAULT 'local'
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
      parse_note TEXT NOT NULL DEFAULT '',
      cached_at INTEGER NOT NULL DEFAULT 0
    );

    -- Persistent Human Overrides (writeback from Console / MCP; governs search, entity routing, claims, curation)
    CREATE TABLE IF NOT EXISTS human_overrides(
      target_key TEXT PRIMARY KEY,
      target_kind TEXT NOT NULL,
      verdict TEXT NOT NULL,
      reassign_entity TEXT,
      reassign_domain TEXT,
      claim_status TEXT,
      note TEXT NOT NULL DEFAULT '',
      updated_at TEXT NOT NULL,
      reassign_doc_class TEXT,
      override_lifecycle TEXT,
      pin_canonical INTEGER NOT NULL DEFAULT 0,
      rule_pattern TEXT,
      rule_match_field TEXT
    );

    -- Wave 1: In-place revision history per artifact (capped at 20 unpinned rows in SQLite; Vault blobs stay immutable)
    CREATE TABLE IF NOT EXISTS artifact_versions(
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      artifact_id TEXT NOT NULL,
      version_no INTEGER NOT NULL,
      blob_key TEXT NOT NULL,
      blob_sha256 TEXT NOT NULL,
      blob_encoding TEXT NOT NULL DEFAULT 'identity',
      blob_bytes INTEGER NOT NULL DEFAULT 0,
      original_bytes INTEGER NOT NULL DEFAULT 0,
      mtime INTEGER NOT NULL DEFAULT 0,
      title TEXT NOT NULL DEFAULT '',
      parse_note TEXT NOT NULL DEFAULT '',
      pinned INTEGER NOT NULL DEFAULT 0,
      created_at TEXT NOT NULL,
      UNIQUE(artifact_id, blob_sha256)
    );
    CREATE INDEX IF NOT EXISTS idx_artver_art ON artifact_versions(artifact_id, version_no DESC);
    CREATE INDEX IF NOT EXISTS idx_artver_sha ON artifact_versions(blob_sha256);

    -- Wave 1: Materialized document relation graph (family, cross-format export, people, repos, wikilinks)
    CREATE TABLE IF NOT EXISTS doc_relations(
      src_id TEXT NOT NULL,
      dst_id TEXT NOT NULL,
      rel_type TEXT NOT NULL,
      weight REAL NOT NULL DEFAULT 1.0,
      meta_json TEXT NOT NULL DEFAULT '{}',
      updated_at TEXT NOT NULL DEFAULT '',
      PRIMARY KEY (src_id, dst_id, rel_type)
    );
    CREATE INDEX IF NOT EXISTS idx_docrel_dst ON doc_relations(dst_id, rel_type);
    CREATE INDEX IF NOT EXISTS idx_docrel_src_type ON doc_relations(src_id, rel_type);

    -- Wave 1: Deterministic L3 LLM classification cache
    CREATE TABLE IF NOT EXISTS doc_classification_cache(
      cache_key TEXT PRIMARY KEY,
      content_sha256 TEXT NOT NULL,
      taxonomy_version TEXT NOT NULL,
      model TEXT NOT NULL DEFAULT '',
      entity_id TEXT,
      doc_class TEXT NOT NULL,
      confidence REAL NOT NULL,
      reason TEXT NOT NULL DEFAULT '',
      raw_json TEXT NOT NULL DEFAULT '{}',
      created_at TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_cls_cache_sha ON doc_classification_cache(content_sha256);

    -- Wave 1/2: Dirty entity queue driving incremental Layer 1 Wiki compilation
    CREATE TABLE IF NOT EXISTS dirty_entities(
      entity_id TEXT PRIMARY KEY,
      domain TEXT NOT NULL,
      reason TEXT NOT NULL DEFAULT '',
      dirty_since TEXT NOT NULL,
      last_touch_at TEXT NOT NULL,
      change_count INTEGER NOT NULL DEFAULT 1,
      last_compiled_at TEXT
    );
    CREATE INDEX IF NOT EXISTS idx_dirty_domain ON dirty_entities(domain, last_touch_at DESC);

    -- Wave 1: Offline/transient Vault upload retry queue
    CREATE TABLE IF NOT EXISTS vault_upload_queue(
      blob_key TEXT PRIMARY KEY,
      artifact_id TEXT NOT NULL,
      source_path TEXT NOT NULL,
      is_spool INTEGER NOT NULL DEFAULT 0,
      original_sha256 TEXT NOT NULL,
      encoding TEXT NOT NULL,
      sensitivity TEXT NOT NULL,
      attempts INTEGER NOT NULL DEFAULT 0,
      next_retry_at INTEGER NOT NULL DEFAULT 0,
      last_error TEXT NOT NULL DEFAULT '',
      created_at TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_vault_q_retry ON vault_upload_queue(next_retry_at);

    -- Wave 3: Idempotent edge-to-authority delta sync batch log
    CREATE TABLE IF NOT EXISTS kb_delta_log(
      batch_id TEXT PRIMARY KEY,
      origin_node TEXT NOT NULL,
      item_count INTEGER NOT NULL DEFAULT 0,
      applied_at TEXT NOT NULL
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
  ensureCol("parse_cache", "cached_at", "cached_at INTEGER NOT NULL DEFAULT 0");

  // Wave 1 additive columns on artifacts (idempotent migration for existing DBs)
  ensureCol("artifacts", "doc_class", "doc_class TEXT NOT NULL DEFAULT 'research_ref'");
  ensureCol("artifacts", "doc_class_confidence", "doc_class_confidence REAL NOT NULL DEFAULT 1.0");
  ensureCol("artifacts", "entity_confidence", "entity_confidence REAL NOT NULL DEFAULT 1.0");
  ensureCol("artifacts", "classification_source", "classification_source TEXT NOT NULL DEFAULT 'l2_rule'");
  ensureCol("artifacts", "classification_reason", "classification_reason TEXT NOT NULL DEFAULT ''");
  ensureCol("artifacts", "inbox_state", "inbox_state TEXT NOT NULL DEFAULT 'none'");
  ensureCol("artifacts", "doc_family_id", "doc_family_id TEXT NOT NULL DEFAULT ''");
  ensureCol("artifacts", "version_rank", "version_rank TEXT NOT NULL DEFAULT '{}'");
  ensureCol("artifacts", "version_label", "version_label TEXT NOT NULL DEFAULT ''");
  ensureCol("artifacts", "lifecycle_status", "lifecycle_status TEXT NOT NULL DEFAULT 'canonical'");
  ensureCol("artifacts", "lifecycle_source", "lifecycle_source TEXT NOT NULL DEFAULT 'auto'");
  ensureCol("artifacts", "superseded_by", "superseded_by TEXT");
  ensureCol("artifacts", "blob_key", "blob_key TEXT NOT NULL DEFAULT ''");
  ensureCol("artifacts", "blob_sha256", "blob_sha256 TEXT NOT NULL DEFAULT ''");
  ensureCol("artifacts", "blob_encoding", "blob_encoding TEXT NOT NULL DEFAULT 'identity'");
  ensureCol("artifacts", "blob_bytes", "blob_bytes INTEGER NOT NULL DEFAULT 0");
  ensureCol("artifacts", "original_bytes", "original_bytes INTEGER NOT NULL DEFAULT 0");
  ensureCol("artifacts", "blob_mime", "blob_mime TEXT NOT NULL DEFAULT ''");
  ensureCol("artifacts", "vault_status", "vault_status TEXT NOT NULL DEFAULT 'none'");
  ensureCol("artifacts", "origin_node", "origin_node TEXT NOT NULL DEFAULT 'local'");

  // Wave 1 additive columns on human_overrides
  ensureCol("human_overrides", "reassign_doc_class", "reassign_doc_class TEXT");
  ensureCol("human_overrides", "override_lifecycle", "override_lifecycle TEXT");
  ensureCol("human_overrides", "pin_canonical", "pin_canonical INTEGER NOT NULL DEFAULT 0");
  ensureCol("human_overrides", "rule_pattern", "rule_pattern TEXT");
  ensureCol("human_overrides", "rule_match_field", "rule_match_field TEXT");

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
    CREATE INDEX IF NOT EXISTS idx_artifacts_mount ON artifacts(mount_id);
    CREATE INDEX IF NOT EXISTS idx_artifacts_lifecycle ON artifacts(lifecycle_status);
    CREATE INDEX IF NOT EXISTS idx_artifacts_family ON artifacts(doc_family_id);
    CREATE INDEX IF NOT EXISTS idx_artifacts_class ON artifacts(doc_class);
    CREATE INDEX IF NOT EXISTS idx_artifacts_inbox ON artifacts(inbox_state) WHERE inbox_state = 'pending';
    CREATE INDEX IF NOT EXISTS idx_artifacts_entity_life ON artifacts(entity_id, lifecycle_status, doc_class, mtime DESC);
    CREATE INDEX IF NOT EXISTS idx_artifacts_blob_sha ON artifacts(blob_sha256) WHERE blob_sha256 != '';
    CREATE INDEX IF NOT EXISTS idx_artifacts_origin ON artifacts(origin_node, last_seen_run);
  `);
}

interface LeaseRow {
  owner_run_id: string;
  owner_pid: number;
  owner_host: string;
  epoch: number;
  acquired_at: number;
  heartbeat_at: number;
  lease_until: number;
}

/**
 * Atomically acquire the cross-process single-writer ingest lease via CAS on singleton row id=1.
 * Reclaims automatically when unlocked, expired (`now > lease_until`), or same-host PID is dead.
 */
export function acquireIngestLease(
  db: DatabaseSync,
  runId: string,
  opts?: { ttlMs?: number; pid?: number; host?: string; nowMs?: number },
): { acquired: true; lease: IngestLease } | { acquired: false; holder: IngestLeaseHolder } {
  const ttlMs = Math.max(100, opts?.ttlMs ?? DEFAULT_LEASE_TTL_MS);
  const pid = opts?.pid ?? process.pid;
  const host = opts?.host ?? hostname();
  const now = opts?.nowMs ?? Date.now();
  const ownTx = !db.isTransaction;

  try {
    if (ownTx) db.exec("BEGIN IMMEDIATE;");
    db.exec("INSERT OR IGNORE INTO ingest_lease(id) VALUES (1);");
    const row = db
      .prepare(
        "SELECT owner_run_id, owner_pid, owner_host, epoch, acquired_at, heartbeat_at, lease_until FROM ingest_lease WHERE id = 1",
      )
      .get() as unknown as LeaseRow | undefined;
    const ownerRunId = String(row?.owner_run_id ?? "");
    const ownerPid = Number(row?.owner_pid ?? 0);
    const ownerHost = String(row?.owner_host ?? "");
    const currentEpoch = Number(row?.epoch ?? 0);
    const acquiredAt = Number(row?.acquired_at ?? 0);
    const heartbeatAt = Number(row?.heartbeat_at ?? 0);
    const leaseUntil = Number(row?.lease_until ?? 0);

    const isUnlocked = ownerRunId === "";
    const isExpired = now > leaseUntil;
    const isDeadLocalHolder = ownerHost === host && ownerPid > 0 && !isLocalPidAlive(ownerPid);

    if (!isUnlocked && !isExpired && !isDeadLocalHolder) {
      if (ownTx && db.isTransaction) db.exec("COMMIT;");
      return {
        acquired: false,
        holder: {
          ownerRunId,
          ownerPid,
          ownerHost,
          epoch: currentEpoch,
          acquiredAt,
          heartbeatAt,
          leaseUntil,
        },
      };
    }

    const nextEpoch = currentEpoch + 1;
    const nextUntil = now + ttlMs;
    const res = db
      .prepare(`
        UPDATE ingest_lease
        SET owner_run_id = ?, owner_pid = ?, owner_host = ?, epoch = ?, acquired_at = ?, heartbeat_at = ?, lease_until = ?
        WHERE id = 1 AND epoch = ?
      `)
      .run(runId, pid, host, nextEpoch, now, now, nextUntil, currentEpoch);
    if (Number(res.changes) !== 1) {
      if (ownTx && db.isTransaction) db.exec("ROLLBACK;");
      const fresh = db
        .prepare(
          "SELECT owner_run_id, owner_pid, owner_host, epoch, acquired_at, heartbeat_at, lease_until FROM ingest_lease WHERE id = 1",
        )
        .get() as unknown as LeaseRow | undefined;
      return {
        acquired: false,
        holder: {
          ownerRunId: String(fresh?.owner_run_id ?? ""),
          ownerPid: Number(fresh?.owner_pid ?? 0),
          ownerHost: String(fresh?.owner_host ?? ""),
          epoch: Number(fresh?.epoch ?? nextEpoch),
          acquiredAt: Number(fresh?.acquired_at ?? 0),
          heartbeatAt: Number(fresh?.heartbeat_at ?? 0),
          leaseUntil: Number(fresh?.lease_until ?? 0),
        },
      };
    }
    if (ownTx && db.isTransaction) db.exec("COMMIT;");
    return {
      acquired: true,
      lease: { runId, pid, host, epoch: nextEpoch, leaseUntil: nextUntil },
    };
  } catch (err) {
    if (ownTx && db.isTransaction) {
      try { db.exec("ROLLBACK;"); } catch { /* ignore */ }
    }
    throw err;
  }
}

/** Renew lease heartbeat; returns false if lease was preempted by another writer. */
export function renewIngestLease(
  db: DatabaseSync,
  lease: IngestLease,
  ttlMs: number = DEFAULT_LEASE_TTL_MS,
  nowMs?: number,
): boolean {
  const now = nowMs ?? Date.now();
  const nextUntil = now + Math.max(100, ttlMs);
  const res = db
    .prepare(`
      UPDATE ingest_lease
      SET heartbeat_at = ?, lease_until = ?
      WHERE id = 1 AND owner_run_id = ? AND epoch = ?
    `)
    .run(now, nextUntil, lease.runId, lease.epoch);
  if (Number(res.changes) === 1) {
    lease.leaseUntil = nextUntil;
    return true;
  }
  return false;
}

/**
 * Epoch fencing guard: run as the first statement inside Phase 2's BEGIN IMMEDIATE transaction.
 * Because SQLite holds the exclusive writer lock until COMMIT/ROLLBACK, returning true guarantees
 * no other writer can modify the DB before this transaction finishes.
 */
export function assertLeaseHeldInTx(
  db: DatabaseSync,
  lease: IngestLease,
  ttlMs: number = DEFAULT_LEASE_TTL_MS,
  nowMs?: number,
): boolean {
  return renewIngestLease(db, lease, ttlMs, nowMs);
}

/** Zero-TOCTOU conditional release: clears owner fields only if runId and epoch still match, keeping epoch monotonic. */
export function releaseIngestLease(db: DatabaseSync, lease: IngestLease): boolean {
  const res = db
    .prepare(`
      UPDATE ingest_lease
      SET owner_run_id = '', owner_pid = 0, owner_host = '', lease_until = 0
      WHERE id = 1 AND owner_run_id = ? AND epoch = ?
    `)
    .run(lease.runId, lease.epoch);
  return Number(res.changes) === 1;
}

/**
 * Reset SQLite's connection-level `last_insert_rowid()` back to a JS-safe integer (1) via a zero-disk-I/O
 * `temp` table. FTS5 (`contentless_delete=1`) writes 64-bit segment IDs (`> Number.MAX_SAFE_INTEGER`) into
 * `chunks_fts_data`, poisoning `sqlite3_last_insert_rowid(db)` so any subsequent `DELETE`/`UPDATE`
 * `StatementSync.run()` on Node >= 26 throws `ERR_OUT_OF_RANGE` unless `last_insert_rowid()` is reset.
 */
export function resetSafeLastInsertRowid(db: DatabaseSync): void {
  db.exec("CREATE TEMP TABLE IF NOT EXISTS _ut_rowid_reset(x INTEGER);");
  const st = db.prepare("INSERT OR REPLACE INTO temp._ut_rowid_reset(rowid, x) VALUES (1, 1)");
  st.setReadBigInts(true);
  st.run();
}

/**
 * Prepare a write statement against an FTS5 table (`chunks_fts`) that safely handles 64-bit FTS5 internal
 * shadow-table rowids AND immediately resets `sqlite3_last_insert_rowid(db)` back to 1.
 */
export function prepareFts5Write(db: DatabaseSync, sql: string): { run: (...params: SQLInputValue[]) => void } {
  const stmt = db.prepare(sql);
  stmt.setReadBigInts(true);
  db.exec("CREATE TEMP TABLE IF NOT EXISTS _ut_rowid_reset(x INTEGER);");
  const reset = db.prepare("INSERT OR REPLACE INTO temp._ut_rowid_reset(rowid, x) VALUES (1, 1)");
  reset.setReadBigInts(true);
  return {
    run(...params: SQLInputValue[]): void {
      stmt.run(...params);
      reset.run();
    },
  };
}

export function deleteArtifactAndChunks(db: DatabaseSync, artifactId: string): void {
  const cids = db.prepare("SELECT cid FROM chunks WHERE artifact_id = ?").all(artifactId) as unknown as {
    cid: number;
  }[];
  const delFts = prepareFts5Write(db, "DELETE FROM chunks_fts WHERE rowid = ?");
  const delVec = db.prepare("DELETE FROM chunk_vectors WHERE cid = ?");
  for (const r of cids) {
    delFts.run(r.cid);
    delVec.run(r.cid);
  }
  db.prepare("DELETE FROM chunks WHERE artifact_id = ?").run(artifactId);
  db.prepare("DELETE FROM graph_edges WHERE src = ? OR dst = ?").run(artifactId, artifactId);
  try {
    db.prepare("DELETE FROM doc_relations WHERE src_id = ? OR dst_id = ?").run(artifactId, artifactId);
    db.prepare("DELETE FROM vault_upload_queue WHERE artifact_id = ?").run(artifactId);
  } catch {
    // ignore on minimal schemas without Wave 1 tables
  }
  db.prepare("DELETE FROM artifacts WHERE id = ?").run(artifactId);
}

export interface PostIngestMaintenanceResult {
  parseCachePruned: number;
  walBusy: number;
  walLog: number;
  walCheckpointed: number;
  walBytesAfter: number;
}

/**
 * Phase 3 post-commit maintenance (must run outside any transaction):
 * orphan parse_cache 7d GC, bounded FTS5 merge, 64 MiB journal limit, WAL TRUNCATE checkpoint, incremental_vacuum.
 */
export function runPostIngestMaintenance(
  db: DatabaseSync,
  opts?: { parseCacheRetentionMs?: number; nowMs?: number },
): PostIngestMaintenanceResult {
  if (db.isTransaction || isQueryOnlyDb(db)) {
    return { parseCachePruned: 0, walBusy: 0, walLog: 0, walCheckpointed: 0, walBytesAfter: 0 };
  }
  const retentionMs = Math.max(0, opts?.parseCacheRetentionMs ?? PARSE_CACHE_RETENTION_MS);
  const cutoff = (opts?.nowMs ?? Date.now()) - retentionMs;

  let parseCachePruned = 0;
  try {
    const gcRes = db
      .prepare(`
        DELETE FROM parse_cache
        WHERE uri NOT IN (SELECT uri FROM artifacts)
          AND (cached_at = 0 OR cached_at < ?)
      `)
      .run(cutoff);
    parseCachePruned = Number(gcRes.changes ?? 0);
  } catch {
    // ignore GC failures on minimal/test schemas
  }

  try {
    db.exec("INSERT INTO chunks_fts(chunks_fts, rank) VALUES('merge', -8);");
    resetSafeLastInsertRowid(db);
  } catch {
    // ignore FTS merge failures
  }

  const dbFile = getMainDbFilePath(db);
  if (!dbFile) {
    return { parseCachePruned, walBusy: 0, walLog: 0, walCheckpointed: 0, walBytesAfter: 0 };
  }

  let walBusy = 0;
  let walLog = 0;
  let walCheckpointed = 0;
  try {
    db.exec(`PRAGMA journal_size_limit = ${WAL_JOURNAL_SIZE_LIMIT_BYTES};`);
  } catch {
    // ignore
  }
  try {
    const ck = db.prepare("PRAGMA wal_checkpoint(TRUNCATE);").get() as
      | { busy?: number; log?: number; checkpointed?: number }
      | undefined;
    walBusy = Number(ck?.busy ?? 0);
    walLog = Number(ck?.log ?? 0);
    walCheckpointed = Number(ck?.checkpointed ?? 0);
  } catch {
    // ignore
  }
  try {
    db.exec("PRAGMA incremental_vacuum(2000);");
  } catch {
    // ignore
  }
  return {
    parseCachePruned,
    walBusy,
    walLog,
    walCheckpointed,
    walBytesAfter: readWalSizeBytes(dbFile),
  };
}

export interface CompactDbResult {
  walBusy: number;
  walLog: number;
  walCheckpointed: number;
  walBytesAfter: number;
  dbBytesAfter: number;
}

export function compactDb(db: DatabaseSync): CompactDbResult {
  syncSensitivityByDomain(db);
  const dbFile = getMainDbFilePath(db);
  if (dbFile) {
    try {
      db.exec(`PRAGMA journal_size_limit = ${WAL_JOURNAL_SIZE_LIMIT_BYTES};`);
    } catch {
      // ignore
    }
  }
  try {
    db.exec("INSERT INTO chunks_fts(chunks_fts) VALUES('optimize');");
    resetSafeLastInsertRowid(db);
  } catch {
    // ignore
  }
  try {
    db.exec("PRAGMA wal_checkpoint(TRUNCATE);");
  } catch {
    // ignore
  }
  if (dbFile) {
    try {
      db.exec("PRAGMA auto_vacuum = INCREMENTAL;");
    } catch {
      // ignore
    }
  }
  db.exec("VACUUM;");
  let walBusy = 0;
  let walLog = 0;
  let walCheckpointed = 0;
  if (dbFile) {
    try {
      const ck = db.prepare("PRAGMA wal_checkpoint(TRUNCATE);").get() as
        | { busy?: number; log?: number; checkpointed?: number }
        | undefined;
      walBusy = Number(ck?.busy ?? 0);
      walLog = Number(ck?.log ?? 0);
      walCheckpointed = Number(ck?.checkpointed ?? 0);
    } catch {
      // ignore
    }
  }
  const dbBytesAfter = dbFile && existsSync(dbFile) ? statSync(dbFile).size : 0;
  return {
    walBusy,
    walLog,
    walCheckpointed,
    walBytesAfter: readWalSizeBytes(dbFile),
    dbBytesAfter,
  };
}

export interface RecoverDbResult {
  dbPath: string;
  quickCheck: string;
  walBusy: number;
  walLog: number;
  walCheckpointed: number;
  walBytesAfter: number;
}

/**
 * Single-writer WAL recovery (e.g. after a crash left -wal without -shm and RO readers returned SQLITE_READONLY_RECOVERY).
 * Acquires ingest_lease so it never races an active writer, checkpoints WAL to 0 bytes, and runs quick_check.
 */
export function recoverDb(dbPath: string, opts?: { leaseTtlMs?: number }): RecoverDbResult {
  if (!dbPath || dbPath === ":memory:" || !existsSync(dbPath)) {
    throw new Error(`KB database not found: ${dbPath}`);
  }
  const db = openDb(dbPath);
  const runId = `recover_${Date.now().toString(36)}_${process.pid}`;
  let acquiredLease: IngestLease | null = null;
  try {
    const res = acquireIngestLease(db, runId, { ttlMs: opts?.leaseTtlMs ?? DEFAULT_LEASE_TTL_MS });
    if (!res.acquired) throw new IngestLeaseBusyError(res.holder);
    acquiredLease = res.lease;
    db.exec(`PRAGMA journal_size_limit = ${WAL_JOURNAL_SIZE_LIMIT_BYTES};`);
    const ck = db.prepare("PRAGMA wal_checkpoint(TRUNCATE);").get() as
      | { busy?: number; log?: number; checkpointed?: number }
      | undefined;
    const qcRow = db.prepare("PRAGMA quick_check;").get() as { quick_check?: string } | undefined;
    const quickCheck = String(qcRow?.quick_check ?? "unknown");
    return {
      dbPath,
      quickCheck,
      walBusy: Number(ck?.busy ?? 0),
      walLog: Number(ck?.log ?? 0),
      walCheckpointed: Number(ck?.checkpointed ?? 0),
      walBytesAfter: readWalSizeBytes(dbPath),
    };
  } finally {
    if (acquiredLease) {
      try { releaseIngestLease(db, acquiredLease); } catch { /* ignore */ }
    }
    try { db.close(); } catch { /* ignore */ }
  }
}
