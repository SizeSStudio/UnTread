// Shared state for one ingest run: config-derived routing, prior DB snapshot, prepared statements, counters and tx.
import type { DatabaseSync } from "node:sqlite";
import type { KbConfig } from "../types.ts";
import { compileRouting, type Routing } from "./routing.ts";
import type {
  ExistingArtifactRow,
  IngestOptions,
  OnlineSourceStatus,
  OverrideRow,
  PendingFile,
  PersonRecord,
} from "./types.ts";

export type IngestStatements = ReturnType<typeof prepareStatements>;

// Every statement ingest runs is prepared once per run; several used to be re-prepared inside per-row loops.
export function prepareStatements(db: DatabaseSync) {
  const upsertEntity = db.prepare(`
    INSERT INTO entities(id, kind, domain, name, summary, aliases_json, meta_json, source, updated_at)
    VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?)
    ON CONFLICT(id) DO UPDATE SET
      domain = CASE WHEN entities.source = 'human' THEN entities.domain ELSE excluded.domain END,
      name = CASE WHEN entities.source = 'human' THEN entities.name ELSE excluded.name END,
      summary = CASE WHEN entities.source = 'human' THEN entities.summary ELSE excluded.summary END,
      aliases_json = CASE WHEN entities.source = 'human' THEN entities.aliases_json ELSE excluded.aliases_json END,
      meta_json = excluded.meta_json,
      updated_at = excluded.updated_at
  `);
  const insertArtifact = db.prepare(`
    INSERT OR REPLACE INTO artifacts(id, kind, category, domain, entity_id, mount_id, uri, title, summary, mtime, bytes, parsed_chars, headings_json, parse_status, parse_note, content_sha256, duplicate_of, last_seen_run, sensitivity)
    VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
  `);
  const touchSeen = db.prepare("UPDATE artifacts SET last_seen_run = ?, entity_id = ?, domain = ?, sensitivity = ? WHERE id = ?");
  const insertEvent = db.prepare(`
    INSERT INTO events(event_key, kind, domain, entity_id, ts, agent, summary, artifact_id, decision_cues, sensitivity)
    VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    ON CONFLICT(event_key) WHERE event_key IS NOT NULL DO UPDATE SET
      domain = excluded.domain,
      entity_id = excluded.entity_id,
      ts = excluded.ts,
      summary = excluded.summary,
      sensitivity = excluded.sensitivity
  `);
  const upsertClaim = db.prepare(`
    INSERT INTO claims(claim_key, domain, entity_id, topic, text, status, superseded_by, source_artifact, doc_date, confidence, human_locked, updated_at, sensitivity)
    VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?)
    ON CONFLICT(claim_key) WHERE claim_key IS NOT NULL DO UPDATE SET
      domain = excluded.domain,
      entity_id = excluded.entity_id,
      sensitivity = excluded.sensitivity,
      text = CASE WHEN claims.human_locked = 1 THEN claims.text ELSE excluded.text END,
      status = CASE WHEN claims.human_locked = 1 THEN claims.status ELSE excluded.status END,
      doc_date = CASE WHEN excluded.doc_date != '' THEN excluded.doc_date ELSE claims.doc_date END,
      updated_at = excluded.updated_at
  `);
  const upsertView = db.prepare(`
    INSERT INTO views(view_key, domain, entity_id, observer, topic, text, source_artifact, sensitivity)
    VALUES(?, ?, ?, ?, ?, ?, ?, ?)
    ON CONFLICT(view_key) WHERE view_key IS NOT NULL DO UPDATE SET
      domain = excluded.domain,
      entity_id = excluded.entity_id,
      observer = excluded.observer,
      topic = excluded.topic,
      text = excluded.text,
      source_artifact = excluded.source_artifact,
      sensitivity = excluded.sensitivity
  `);
  const insertEdge = db.prepare(`INSERT OR REPLACE INTO graph_edges(src, dst, rel, weight) VALUES(?, ?, ?, ?)`);
  const delStaleDomainEdges = db.prepare("DELETE FROM graph_edges WHERE dst = ? AND rel = 'contains' AND src LIKE 'dom:%' AND src != ?");
  const delUnlockedClaimsByArt = db.prepare("DELETE FROM claims WHERE source_artifact = ? AND human_locked = 0");
  const delViewsByArt = db.prepare("DELETE FROM views WHERE source_artifact = ?");
  const delFeishuEventsByArt = db.prepare("DELETE FROM events WHERE artifact_id = ? AND kind IN ('feishu_chat', 'feishu_dm', 'feishu_mail')");
  const insertChunk = db.prepare(`
    INSERT INTO chunks(artifact_id, domain, entity_id, ord, heading, raw_text, est_tokens)
    VALUES(?, ?, ?, ?, ?, ?, ?)
  `);
  const insertFts = db.prepare(`
    INSERT INTO chunks_fts(rowid, heading_tok, body_tok)
    VALUES(?, ?, ?)
  `);
  const getChunkIds = db.prepare("SELECT cid FROM chunks WHERE artifact_id = ?");
  const delFtsByRowid = db.prepare("DELETE FROM chunks_fts WHERE rowid = ?");
  const delChunksByArt = db.prepare("DELETE FROM chunks WHERE artifact_id = ?");
  const getCache = db.prepare(
    "SELECT mtime, bytes, text, text_gz, headings_json, parse_status, parse_note, cached_at FROM parse_cache WHERE uri = ?",
  );
  const putCache = db.prepare(`
    INSERT OR REPLACE INTO parse_cache(uri, mtime, bytes, text, text_gz, headings_json, parse_status, parse_note, cached_at)
    VALUES(?, ?, ?, '', ?, ?, ?, ?, ?)
  `);
  const getEntityDomain = db.prepare("SELECT domain FROM entities WHERE id = ?");
  const getEntityInfo = db.prepare("SELECT kind, domain, source, updated_at FROM entities WHERE id = ?");
  const getChunksTextByArt = db.prepare("SELECT raw_text FROM chunks WHERE artifact_id = ? ORDER BY ord ASC");
  const delOwnsRepoEdge = db.prepare("DELETE FROM graph_edges WHERE src = ? AND dst = ? AND rel = 'owns_repo'");
  const moveEdgeSrc = db.prepare("UPDATE OR IGNORE graph_edges SET src = ? WHERE src = ?");
  const delEdgesBySrc = db.prepare("DELETE FROM graph_edges WHERE src = ?");
  const moveEdgeDst = db.prepare("UPDATE OR IGNORE graph_edges SET dst = ? WHERE dst = ?");
  const delEdgesByDst = db.prepare("DELETE FROM graph_edges WHERE dst = ?");
  const delNonHumanEntity = db.prepare("DELETE FROM entities WHERE id = ? AND source != 'human'");
  const delEdgesTouching = db.prepare("DELETE FROM graph_edges WHERE src = ? OR dst = ?");
  const delEntity = db.prepare("DELETE FROM entities WHERE id = ?");
  const countArtifactsByEntity = db.prepare("SELECT COUNT(*) AS n FROM artifacts WHERE entity_id = ?");
  const countLockedClaimsByEntity = db.prepare("SELECT COUNT(*) AS n FROM claims WHERE entity_id = ? AND human_locked = 1");
  const countOverridesByEntity = db.prepare("SELECT COUNT(*) AS n FROM human_overrides WHERE reassign_entity = ?");
  const repointEventsEntity = db.prepare("UPDATE events SET entity_id = ? WHERE entity_id = ?");
  const repointClaimsEntity = db.prepare("UPDATE claims SET entity_id = ? WHERE entity_id = ?");
  const repointViewsEntity = db.prepare("UPDATE views SET entity_id = ? WHERE entity_id = ?");
  return {
    upsertEntity,
    insertArtifact,
    touchSeen,
    insertEvent,
    upsertClaim,
    upsertView,
    insertEdge,
    delStaleDomainEdges,
    delUnlockedClaimsByArt,
    delViewsByArt,
    delFeishuEventsByArt,
    insertChunk,
    insertFts,
    getChunkIds,
    delFtsByRowid,
    delChunksByArt,
    getCache,
    putCache,
    getEntityDomain,
    getEntityInfo,
    getChunksTextByArt,
    delOwnsRepoEdge,
    moveEdgeSrc,
    delEdgesBySrc,
    moveEdgeDst,
    delEdgesByDst,
    delNonHumanEntity,
    delEdgesTouching,
    delEntity,
    countArtifactsByEntity,
    countLockedClaimsByEntity,
    countOverridesByEntity,
    repointEventsEntity,
    repointClaimsEntity,
    repointViewsEntity,
  };
}

export interface IngestCounters {
  incrementalSkipped: number;
  incrementalUpdated: number;
  duplicatesDetected: number;
  reposDiscovered: number;
  projectsDiscovered: number;
  officeParsed: number;
  officeCacheHits: number;
  ocrUsedCount: number;
  officeErrors: number;
  aiArtifactsIndexed: number;
  onlineSourcesIndexed: number;
  sessionRawBytes: number;
  sessionDistilledBytes: number;
  subagentsDropped: number;
  handoffsTagged: number;
  worktreesMerged: number;
}

export interface IngestContext {
  db: DatabaseSync;
  cfg: KbConfig;
  rootDir: string;
  opts: IngestOptions;
  t0: number;
  runId: string;
  nowMs: number;
  nowIso: string;
  routing: Routing;
  overrides: Map<string, OverrideRow>;
  existingById: Map<string, ExistingArtifactRow>;
  shaOwner: Map<string, string>;
  st: IngestStatements;
  canonicalEntity: (id: string) => string;
  peopleSeen: Map<string, PersonRecord>;
  repoCanonicalByName: Map<string, { entityId: string; domain: string }>;
  titleIndexForLinks: Map<string, string>;
  pendingLinks: { srcArt: string; target: string }[];
  seenUris: Set<string>;
  pendingFiles: PendingFile[];
  completedScopes: Set<string>;
  completedRepoRoots: string[];
  allOnlineSucceeded: boolean;
  n: IngestCounters;
  onlineStatuses: OnlineSourceStatus[];
  chunksCleared: boolean;
  inTx: boolean;
}

export function createIngestContext(
  db: DatabaseSync,
  cfg: KbConfig,
  rootDir: string,
  opts: IngestOptions,
  extra?: { runId?: string; t0?: number; nowMs?: number },
): IngestContext {
  const t0 = extra?.t0 ?? performance.now();
  const nowMs = extra?.nowMs ?? Date.now();
  const runId = extra?.runId ?? `run_${nowMs.toString(36)}`;
  const nowIso = new Date(nowMs).toISOString();
  const routing = compileRouting(cfg);

  // Load human overrides first so manual entity reassignments & locked verdicts ALWAYS win
  const overrides = new Map<string, OverrideRow>();
  for (const r of db.prepare("SELECT target_key, reassign_entity, reassign_domain FROM human_overrides").all() as unknown as OverrideRow[]) {
    overrides.set(String(r.target_key), r);
  }

  const existingById = new Map<string, ExistingArtifactRow>();
  for (const r of db
    .prepare("SELECT id, uri, mtime, bytes, entity_id, domain, mount_id, parsed_chars, content_sha256, parse_status, parse_note, sensitivity FROM artifacts")
    .all() as unknown as ExistingArtifactRow[]) {
    existingById.set(String(r.id), r);
  }
  const shaOwner = new Map<string, string>();
  if (!opts.forceReindex) {
    for (const r of existingById.values()) {
      if (r.content_sha256 && !shaOwner.has(r.content_sha256)) shaOwner.set(r.content_sha256, r.id);
    }
  }

  const st = prepareStatements(db);

  // Resolve persistent cross-platform entity merge redirects
  const entityRedirects = new Map<string, string>();
  for (const [k, ov] of overrides.entries()) {
    if (k.startsWith("merge:") && ov.reassign_entity) entityRedirects.set(k.slice(6), String(ov.reassign_entity));
  }
  const canonicalEntity = (id: string): string => {
    let cur = id;
    for (let i = 0; i < 4 && entityRedirects.has(cur); i++) {
      const next = entityRedirects.get(cur);
      if (!next) break;
      cur = next;
    }
    return cur;
  };

  return {
    db,
    cfg,
    rootDir,
    opts,
    t0,
    runId,
    nowMs,
    nowIso,
    routing,
    overrides,
    existingById,
    shaOwner,
    st,
    canonicalEntity,
    peopleSeen: new Map(),
    repoCanonicalByName: new Map(),
    titleIndexForLinks: new Map(),
    pendingLinks: [],
    seenUris: new Set(),
    pendingFiles: [],
    completedScopes: new Set(),
    completedRepoRoots: [],
    allOnlineSucceeded: !opts.skipOnline,
    n: {
      incrementalSkipped: 0,
      incrementalUpdated: 0,
      duplicatesDetected: 0,
      reposDiscovered: 0,
      projectsDiscovered: 0,
      officeParsed: 0,
      officeCacheHits: 0,
      ocrUsedCount: 0,
      officeErrors: 0,
      aiArtifactsIndexed: 0,
      onlineSourcesIndexed: 0,
      sessionRawBytes: 0,
      sessionDistilledBytes: 0,
      subagentsDropped: 0,
      handoffsTagged: 0,
      worktreesMerged: 0,
    },
    onlineStatuses: [],
    chunksCleared: false,
    inTx: false,
  };
}

export function beginTx(ctx: IngestContext): void {
  if (!ctx.inTx && !ctx.db.isTransaction) {
    ctx.db.exec("BEGIN IMMEDIATE;");
    ctx.inTx = true;
  }
}

export function commitTx(ctx: IngestContext): void {
  if (ctx.inTx) {
    if (ctx.db.isTransaction) ctx.db.exec("COMMIT;");
    ctx.inTx = false;
  }
}

export function rollbackTx(ctx: IngestContext): void {
  if (ctx.inTx || ctx.db.isTransaction) {
    try { ctx.db.exec("ROLLBACK;"); } catch { /* ignore */ }
    ctx.inTx = false;
  }
}
