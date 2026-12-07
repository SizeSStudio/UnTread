// 3-phase ingest orchestrator:
//   Phase 0: Acquire cross-process SQLite ingest_lease CAS lock + start 15s heartbeat renewal.
//   Phase 1: Lock-free async discovery, online fetch, batched async Python extraction, text preload & streaming JSONL parse.
//   Phase 2: Single unbroken BEGIN IMMEDIATE ... COMMIT transaction with epoch fencing, completedScopes pruning & 30% breaker.
//   Phase 3: Outside transaction — optional opt-in legacy wiki-view + WAL/FTS/parse_cache maintenance, then conditional lease release.
import { randomBytes } from "node:crypto";
import { dirname, join } from "node:path";
import type { DatabaseSync } from "node:sqlite";
import {
  acquireIngestLease,
  assertLeaseHeldInTx,
  compactDb,
  DEFAULT_HEARTBEAT_INTERVAL_MS,
  DEFAULT_LEASE_TTL_MS,
  IngestLeaseBusyError,
  IngestLeaseLostError,
  releaseIngestLease,
  renewIngestLease,
  runPostIngestMaintenance,
  withDbIngestLock,
  withDbWriteLock,
  type IngestLease,
} from "./db.ts";
import { beginTx, commitTx, createIngestContext, rollbackTx } from "./ingest/context.ts";
import {
  indexPendingFiles,
  prepareFilePayloads,
  type Phase1FileCandidate,
  type PreparedFilePayloads,
} from "./ingest/files.ts";
import { finishRun, linkAndEvolveClaims, pruneVanished, registerPeople } from "./ingest/finalize.ts";
import { compileRouting, loadAliasMatchers, makeAliasResolver, makeSessionRouter } from "./ingest/routing.ts";
import {
  applyDiscoveredAiArtifacts,
  applyDiscoveredExtraRootFiles,
  applyDiscoveredFolderMounts,
  applyDiscoveredProjectHubs,
  applyDiscoveredWikiMounts,
  discoverMounts,
  type DiscoveredMountsResult,
} from "./ingest/sources/mounts.ts";
import { applyOnlineSources, fetchOnlineSources, type FetchedOnlineSource } from "./ingest/sources/online.ts";
import { applyDiscoveredRepos, discoverRepos, type DiscoveredReposResult } from "./ingest/sources/repos.ts";
import {
  applyDiscoveredSessions,
  discoverSessions,
  type DiscoveredSessionSource,
} from "./ingest/sources/sessions.ts";
import type { ExistingArtifactRow, IngestOptions, IngestStats, ParseCacheRow } from "./ingest/types.ts";
import { BINARY_OR_HTML } from "./ingest/util.ts";
import { seedEntities } from "./ingest/writer.ts";
import type { KbConfig } from "./types.ts";
import { buildGitWikiView } from "./wiki-view.ts";

export { expandHome } from "./config.ts";
export type { IngestOptions, IngestStats, PruneCircuitBreakerTrip } from "./ingest/types.ts";

// Page cache for the duration of a run only (KiB, SQLite's negative form). Ingest rewrites chunk/FTS/claim pages in
// bulk and the 2 MB default keeps evicting them; the connection's own setting is restored afterwards.
const INGEST_CACHE_KIB = 32_768;

interface Phase1Artifacts {
  fetchedOnline: FetchedOnlineSource[];
  discoveredRepos: DiscoveredReposResult;
  discoveredMounts: DiscoveredMountsResult;
  preparedFiles: PreparedFilePayloads;
  discoveredSessions: DiscoveredSessionSource[];
}

export function runIngest(
  db: DatabaseSync,
  cfg: KbConfig,
  rootDir: string,
  opts: IngestOptions = {},
): Promise<IngestStats> {
  return withDbIngestLock(db, async () => {
    const t0 = performance.now();
    const runId = `run_${Date.now().toString(36)}_${randomBytes(4).toString("hex")}`;
    const ttlMs = Math.max(100, opts.leaseTtlMs ?? DEFAULT_LEASE_TTL_MS);
    const heartbeatMs = Math.max(
      50,
      Math.min(opts.heartbeatIntervalMs ?? DEFAULT_HEARTBEAT_INTERVAL_MS, Math.floor(ttlMs / 3)),
    );

    // Phase 0: Cross-process CAS lease acquisition
    const acq = await withDbWriteLock(db, () => acquireIngestLease(db, runId, { ttlMs }));
    if (!acq.acquired) throw new IngestLeaseBusyError(acq.holder);
    const lease = acq.lease;

    let leaseLost = false;
    let heartbeatStopped = false;
    let heartbeatTimer: ReturnType<typeof setInterval> | null = null;
    const stopHeartbeat = () => {
      heartbeatStopped = true;
      if (heartbeatTimer) {
        clearInterval(heartbeatTimer);
        heartbeatTimer = null;
      }
    };
    heartbeatTimer = setInterval(() => {
      if (heartbeatStopped) return;
      void withDbWriteLock(db, () => {
        if (heartbeatStopped) return;
        try {
          if (!renewIngestLease(db, lease, ttlMs)) {
            leaseLost = true;
            stopHeartbeat();
          }
        } catch {
          // Transient SQLITE_BUSY or closed handle; Phase 2 fencing is authoritative.
        }
      });
    }, heartbeatMs);
    heartbeatTimer.unref();

    const shouldAbort = () => leaseLost;
    const assertNotLost = () => {
      if (leaseLost) throw new IngestLeaseLostError(lease);
    };

    try {
      // Phase 1: Lock-free async fetch, filesystem discovery, Python extraction, text preload & session streaming
      const phase1NowMs = Date.now();
      const routing = compileRouting(cfg);
      const preExisting = await withDbWriteLock(db, () => {
        const map = new Map<string, ExistingArtifactRow>();
        for (const r of db
          .prepare(
            "SELECT id, uri, mtime, bytes, entity_id, domain, mount_id, parsed_chars, content_sha256, parse_status, parse_note, sensitivity FROM artifacts",
          )
          .all() as unknown as ExistingArtifactRow[]) {
          map.set(String(r.id), r);
        }
        return map;
      });

      const fetchedOnline = await fetchOnlineSources(cfg, rootDir, opts);
      assertNotLost();

      const discoveredRepos = await discoverRepos(cfg, routing, { shouldAbort });
      assertNotLost();

      const discoveredMounts = discoverMounts(cfg, routing);
      assertNotLost();

      const repoOverrides = cfg.repoOverrides ?? {};
      const allFileCandidates: Phase1FileCandidate[] = [
        ...discoveredRepos.repos.flatMap((r) => {
          const override = repoOverrides[r.relPath] ?? repoOverrides[r.key];
          const cat = override?.category ?? (override?.domain === "archive:legacy" ? "archive" : "repo_doc");
          return r.files.map((f) => ({
            id: f.id,
            uri: f.uri,
            category: cat,
            mtime: f.mtime,
            bytes: f.bytes,
            ext: f.ext,
          }));
        }),
        ...discoveredMounts.projectHubs.flatMap((h) => [
          ...h.flatFiles,
          ...h.subdirs.flatMap((s) => s.files),
        ]),
        ...discoveredMounts.extraRootFiles.flatMap((e) => e.files),
        ...discoveredMounts.wikiMounts.flatMap((w) => w.files),
        ...discoveredMounts.aiArtifacts.flatMap((a) => a.files),
        ...discoveredMounts.folderMounts.flatMap((f) => f.files),
      ];

      // Snapshot parse_cache entries for discovered binaries under the write lock before spawning Python lock-free.
      const binaryUris = [...new Set(allFileCandidates.filter((c) => BINARY_OR_HTML.has(c.ext)).map((c) => c.uri))];
      const cacheSnapshot =
        binaryUris.length > 0
          ? await withDbWriteLock(db, () => {
              const map = new Map<string, ParseCacheRow>();
              const stmt = db.prepare(
                "SELECT mtime, bytes, text, text_gz, headings_json, parse_status, parse_note, cached_at FROM parse_cache WHERE uri = ?",
              );
              for (const uri of binaryUris) {
                const row = stmt.get(uri) as unknown as ParseCacheRow | undefined;
                if (row) map.set(uri, row);
              }
              return map;
            })
          : new Map<string, ParseCacheRow>();

      const preparedFiles = await prepareFilePayloads(
        (uri) => cacheSnapshot.get(uri),
        allFileCandidates,
        preExisting,
        cfg,
        rootDir,
        opts,
        phase1NowMs,
        shouldAbort,
      );
      assertNotLost();

      const discoveredSessions = await discoverSessions(cfg, routing, preExisting, opts, shouldAbort);
      assertNotLost();

      // Phase 2: Single unbroken atomic BEGIN IMMEDIATE ... COMMIT transaction with epoch fencing
      stopHeartbeat();
      const stats = await withDbWriteLock(db, () => {
        assertNotLost();
        const prevCache = Number((db.prepare("PRAGMA cache_size").get() as { cache_size?: number } | undefined)?.cache_size);
        db.exec(`PRAGMA cache_size = -${INGEST_CACHE_KIB}`);
        try {
          return commitIngestPhase2(db, cfg, rootDir, opts, lease, ttlMs, t0, phase1NowMs, {
            fetchedOnline,
            discoveredRepos,
            discoveredMounts,
            preparedFiles,
            discoveredSessions,
          });
        } finally {
          if (Number.isFinite(prevCache)) db.exec(`PRAGMA cache_size = ${prevCache}`);
        }
      });

      // Phase 3: Outside transaction — optional opt-in legacy wiki-view + WAL/FTS/parse_cache maintenance.
      // Re-verify & renew lease ownership before any post-commit write/maintenance so a slow Phase 2 or
      // buildGitWikiView never clobbers another writer that reclaimed an expired lease.
      let phase3LeaseHeld = true;
      const enableWikiView = opts.enableLegacyWikiView ?? cfg.enableLegacyWikiView ?? false;
      if (enableWikiView) {
        const wikiViewDir = cfg.wikiViewDir || join(dirname(cfg.dbPath), "wiki-view");
        const viewRes = await withDbWriteLock(db, () => {
          if (!renewIngestLease(db, lease, ttlMs)) {
            phase3LeaseHeld = false;
            return null;
          }
          return buildGitWikiView(db, wikiViewDir);
        });
        if (viewRes) {
          stats.wikiViewPages = viewRes.pagesWritten;
          stats.wikiViewCommit = viewRes.commitSha;
          await withDbWriteLock(db, () => {
            const ownTx = !db.isTransaction;
            if (ownTx) db.exec("BEGIN IMMEDIATE;");
            try {
              if (!renewIngestLease(db, lease, ttlMs)) {
                if (ownTx && db.isTransaction) db.exec("ROLLBACK;");
                phase3LeaseHeld = false;
                return;
              }
              db.prepare("INSERT OR REPLACE INTO meta(key, val) VALUES('last_stats', ?)").run(JSON.stringify(stats));
              if (ownTx && db.isTransaction) db.exec("COMMIT;");
            } catch (err) {
              if (ownTx && db.isTransaction) {
                try { db.exec("ROLLBACK;"); } catch { /* ignore */ }
              }
              throw err;
            }
          });
        }
      }

      if (phase3LeaseHeld && !opts.skipMaintenance) {
        await withDbWriteLock(db, () => {
          if (!renewIngestLease(db, lease, ttlMs)) {
            phase3LeaseHeld = false;
            return;
          }
          if (opts.forceReindex) compactDb(db);
          else runPostIngestMaintenance(db);
        });
      }

      if (!phase3LeaseHeld) {
        console.warn(
          `[kb-ingest] lease lost before Phase 3 (run=${lease.runId}, epoch=${lease.epoch}); skipped post-commit writes/maintenance.`,
        );
      }

      return stats;
    } finally {
      stopHeartbeat();
      await withDbWriteLock(db, () => {
        try { releaseIngestLease(db, lease); } catch { /* ignore */ }
      });
    }
  });
}

function commitIngestPhase2(
  db: DatabaseSync,
  cfg: KbConfig,
  rootDir: string,
  opts: IngestOptions,
  lease: IngestLease,
  ttlMs: number,
  t0: number,
  nowMs: number,
  phase1: Phase1Artifacts,
): IngestStats {
  // Open the single BEGIN IMMEDIATE transaction FIRST, fence epoch immediately, then snapshot overrides/existingById atomically.
  let txStarted = false;
  if (!db.isTransaction) {
    db.exec("BEGIN IMMEDIATE;");
    txStarted = true;
  }
  if (!assertLeaseHeldInTx(db, lease, ttlMs)) {
    if (txStarted && db.isTransaction) {
      try { db.exec("ROLLBACK;"); } catch { /* ignore */ }
    }
    throw new IngestLeaseLostError(lease);
  }

  const ctx = createIngestContext(db, cfg, rootDir, opts, { runId: lease.runId, t0, nowMs });
  ctx.inTx = txStarted;
  beginTx(ctx);

  try {
    seedEntities(ctx);
    db.exec("DELETE FROM events WHERE event_key IS NULL AND agent != 'human';");

    applyDiscoveredRepos(ctx, phase1.discoveredRepos);
    applyDiscoveredProjectHubs(ctx, phase1.discoveredMounts.projectHubs);
    applyDiscoveredExtraRootFiles(ctx, phase1.discoveredMounts.extraRootFiles);
    // Build data-driven alias matchers AFTER all repos & projects are registered (filtered to human + current run)
    const aliases = makeAliasResolver(ctx.routing, loadAliasMatchers(db, ctx.nowIso, ctx.canonicalEntity));
    applyDiscoveredWikiMounts(ctx, phase1.discoveredMounts.wikiMounts);
    applyDiscoveredAiArtifacts(ctx, phase1.discoveredMounts.aiArtifacts, aliases);
    applyDiscoveredFolderMounts(ctx, phase1.discoveredMounts.folderMounts, aliases);
    indexPendingFiles(ctx, phase1.preparedFiles);
    applyDiscoveredSessions(
      ctx,
      phase1.discoveredSessions,
      makeSessionRouter(ctx.routing, ctx.repoCanonicalByName, aliases),
    );
    applyOnlineSources(ctx, phase1.fetchedOnline, aliases);
    registerPeople(ctx);
    const pruneRes = pruneVanished(ctx);
    linkAndEvolveClaims(ctx);
    // Record meta stats (last_ingest_at, last_stats, online_sources_status) inside the same transaction so commit is atomic.
    const stats = finishRun(ctx, pruneRes);
    commitTx(ctx);
    return stats;
  } catch (e) {
    rollbackTx(ctx);
    throw e;
  }
}
