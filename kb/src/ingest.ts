// Ingest orchestrator. The phases live in ./ingest/ (sources/*, files, parse-*, writer, finalize); this file only
// fixes their order, which matters: aliases are built after repos/projects register, files index before sessions
// route against the discovered repos, and pruning runs after every source has touched what it still sees.
import type { DatabaseSync } from "node:sqlite";
import { compactDb, withDbIngestLock, withDbWriteLock } from "./db.ts";
import { beginTx, commitTx, createIngestContext, rollbackTx } from "./ingest/context.ts";
import { indexPendingFiles } from "./ingest/files.ts";
import { finishRun, linkAndEvolveClaims, pruneVanished, registerPeople } from "./ingest/finalize.ts";
import { loadAliasMatchers, makeAliasResolver, makeSessionRouter } from "./ingest/routing.ts";
import {
  ingestAiArtifacts,
  ingestExtraRootFiles,
  ingestFolderMounts,
  ingestProjectHubs,
  ingestWikiMounts,
} from "./ingest/sources/mounts.ts";
import { applyOnlineSources, fetchOnlineSources, type FetchedOnlineSource } from "./ingest/sources/online.ts";
import { ingestRepos } from "./ingest/sources/repos.ts";
import { ingestSessions } from "./ingest/sources/sessions.ts";
import type { IngestOptions, IngestStats } from "./ingest/types.ts";
import { seedEntities } from "./ingest/writer.ts";
import type { KbConfig } from "./types.ts";

export { expandHome } from "./config.ts";
export type { IngestOptions, IngestStats } from "./ingest/types.ts";

// Page cache for the duration of a run only (KiB, SQLite's negative form). Ingest rewrites chunk/FTS/claim pages in
// bulk and the 2 MB default keeps evicting them; the connection's own setting is restored afterwards.
const INGEST_CACHE_KIB = 32_768;

export function runIngest(
  db: DatabaseSync,
  cfg: KbConfig,
  rootDir: string,
  opts: IngestOptions = {},
): Promise<IngestStats> {
  return withDbIngestLock(db, async () => {
    // Phase 1: Fetch online source plugins asynchronously BEFORE acquiring any SQLite write lock or transaction.
    const fetchedOnline = await fetchOnlineSources(cfg, rootDir, opts);

    // Phase 2: Execute all DB mutations synchronously under the shared per-connection write mutex (zero await inside tx).
    return withDbWriteLock(db, () => {
      const prevCache = Number((db.prepare("PRAGMA cache_size").get() as { cache_size?: number } | undefined)?.cache_size);
      db.exec(`PRAGMA cache_size = -${INGEST_CACHE_KIB}`);
      try {
        return ingestSyncPhases(db, cfg, rootDir, opts, fetchedOnline);
      } finally {
        if (Number.isFinite(prevCache)) db.exec(`PRAGMA cache_size = ${prevCache}`);
      }
    });
  });
}

function ingestSyncPhases(
  db: DatabaseSync,
  cfg: KbConfig,
  rootDir: string,
  opts: IngestOptions,
  fetchedOnline: FetchedOnlineSource[],
): IngestStats {
  const ctx = createIngestContext(db, cfg, rootDir, opts);

  beginTx(ctx);
  try {
    seedEntities(ctx);
    if (opts.forceReindex) {
      db.exec("DELETE FROM chunks_fts; DELETE FROM chunks; DELETE FROM claims WHERE human_locked = 0;");
      if (opts.skipOnline) {
        db.exec("DELETE FROM views WHERE source_artifact IS NULL OR source_artifact NOT LIKE 'art:online:%';");
      } else {
        db.exec("DELETE FROM views;");
      }
      ctx.chunksCleared = true;
    }
    db.exec("DELETE FROM events WHERE event_key IS NULL AND agent != 'human';");

    ingestRepos(ctx);
    ingestProjectHubs(ctx);
    ingestExtraRootFiles(ctx);
    // Build data-driven alias matchers AFTER all repos & projects are registered
    const aliases = makeAliasResolver(ctx.routing, loadAliasMatchers(db));
    ingestWikiMounts(ctx);
    ingestAiArtifacts(ctx, aliases);
    ingestFolderMounts(ctx, aliases);
    indexPendingFiles(ctx);
    ingestSessions(ctx, makeSessionRouter(ctx.routing, ctx.repoCanonicalByName, aliases));
    applyOnlineSources(ctx, fetchedOnline, aliases);
    registerPeople(ctx);
    const prunedVanished = pruneVanished(ctx);
    linkAndEvolveClaims(ctx);
    // Record meta stats (last_ingest_at, last_stats, online_sources_status) inside the same transaction so commit is atomic.
    const stats = finishRun(ctx, prunedVanished);
    commitTx(ctx);
    if (opts.forceReindex) compactDb(db);
    return stats;
  } catch (e) {
    rollbackTx(ctx);
    throw e;
  }
}
