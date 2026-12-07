// Vault ingest & Phase 3 maintenance hook facade.
// Wires FileBlobStore / S3BlobStore, Phase 1 lossless archival, vault_upload_queue drain, and daily orphan sweep.
import { dirname, join } from "node:path";
import type { DatabaseSync } from "node:sqlite";
import { withDbWriteLock } from "../db.ts";
import type { Phase1FileCandidate } from "../ingest/files.ts";
import type { Routing } from "../ingest/routing.ts";
import type { DiscoveredMountsResult } from "../ingest/sources/mounts.ts";
import type { FetchedOnlineSource } from "../ingest/sources/online.ts";
import type { DiscoveredReposResult } from "../ingest/sources/repos.ts";
import type { DiscoveredSessionSource } from "../ingest/sources/sessions.ts";
import type {
  ExistingArtifactRow,
  IngestOptions,
  OverrideRow,
  VaultPhase1Result,
} from "../ingest/types.ts";
import type { KbConfig } from "../types.ts";
import { archiveOnlineSnapshotsImpl, archivePendingFilesAndSessionsImpl } from "./archive.ts";
import { drainVaultUploadQueueImpl } from "./queue.ts";
import { createBlobStore } from "./store.ts";
import type { BlobStore, BlobStoreFactoryOpts, VaultConfig } from "./types.ts";

export const ORPHAN_SWEEP_INTERVAL_MS = 86_400_000; // 24h
export const META_LAST_ORPHAN_SWEEP_KEY = "vault_last_orphan_sweep_ms";

export interface ResolvedIngestBlobStore {
  store: BlobStore;
  owned: boolean;
}

export interface ArchiveOnlineSnapshotsParams {
  cfg: KbConfig;
  rootDir: string;
  opts: IngestOptions;
  blobStore: BlobStore | null;
  fetchedOnline: FetchedOnlineSource[];
  preExisting: Map<string, ExistingArtifactRow>;
  preOverrides: Map<string, OverrideRow>;
  shouldAbort?: () => boolean;
}

export interface ArchivePendingFilesAndSessionsParams {
  cfg: KbConfig;
  rootDir: string;
  opts: IngestOptions;
  routing: Routing;
  blobStore: BlobStore | null;
  discoveredRepos: DiscoveredReposResult;
  discoveredMounts: DiscoveredMountsResult;
  allFileCandidates: Phase1FileCandidate[];
  discoveredSessions: DiscoveredSessionSource[];
  preExisting: Map<string, ExistingArtifactRow>;
  preOverrides: Map<string, OverrideRow>;
  shouldAbort?: () => boolean;
}

export interface VaultMaintenanceParams {
  db: DatabaseSync;
  cfg: KbConfig;
  blobStore: BlobStore | null;
  nowMs?: number;
  shouldAbort?: () => boolean;
}

export interface DrainVaultQueueOpts {
  maxItems?: number;
  nowMs?: number;
  signal?: AbortSignal;
}

export interface DrainVaultQueueResult {
  processed: number;
  uploaded: number;
  retried: number;
  failed: number;
  droppedStale: number;
}

export interface VaultMaintenanceResult {
  queue: DrainVaultQueueResult;
  abortedStaleUploads: number;
}

/** Resolve the Vault BlobStore for an ingest run from opts.blobStore or cfg.vault (accepting getSecret in opts or factoryOpts). */
export function resolveIngestBlobStore(
  cfg: KbConfig,
  opts?: IngestOptions & BlobStoreFactoryOpts,
  factoryOpts?: BlobStoreFactoryOpts,
): ResolvedIngestBlobStore | null {
  if (opts?.blobStore) return { store: opts.blobStore, owned: false };
  if (!cfg.vault) return null;
  const dbDir = cfg.dbPath && cfg.dbPath !== ":memory:" ? dirname(cfg.dbPath) : process.cwd();
  const resolvedCfg: VaultConfig = {
    ...cfg.vault,
    localDir: cfg.vault.localDir || join(dbDir, "vault"),
    spoolDir: cfg.vault.spoolDir || join(dbDir, "vault-spool"),
  };
  const getSecret = factoryOpts?.getSecret ?? opts?.getSecret;
  return {
    store: createBlobStore(resolvedCfg, getSecret ? { getSecret } : undefined),
    owned: true,
  };
}

/** Phase 1A async hook: serialize & archive online source snapshots to Vault (outside SQLite tx). */
export async function archiveOnlineSnapshots(
  params: ArchiveOnlineSnapshotsParams,
): Promise<VaultPhase1Result> {
  return archiveOnlineSnapshotsImpl(params);
}

/** Phase 1B async hook: archive changed local files & lossless .jsonl.gz sessions to Vault (outside SQLite tx). */
export async function archivePendingFilesAndSessions(
  params: ArchivePendingFilesAndSessionsParams,
): Promise<VaultPhase1Result> {
  return archivePendingFilesAndSessionsImpl(params);
}

/** Drain pending rows in `vault_upload_queue` outside any long SQLite tx (called from Phase 3 & node 60s timer). */
export async function drainVaultUploadQueue(
  db: DatabaseSync,
  blobStore: BlobStore,
  opts?: DrainVaultQueueOpts,
): Promise<DrainVaultQueueResult> {
  return drainVaultUploadQueueImpl(db, blobStore, opts);
}

/** Phase 3 async hook: drain `vault_upload_queue` and run daily `abortStaleUploads(86_400_000)`. */
export async function runVaultMaintenance(
  params: VaultMaintenanceParams,
): Promise<VaultMaintenanceResult> {
  if (!params.blobStore) {
    return {
      queue: { processed: 0, uploaded: 0, retried: 0, failed: 0, droppedStale: 0 },
      abortedStaleUploads: 0,
    };
  }
  const nowMs = params.nowMs ?? Date.now();
  const queue = await drainVaultUploadQueue(params.db, params.blobStore, { nowMs });

  let abortedStaleUploads = 0;
  if (params.blobStore.abortStaleUploads && !params.shouldAbort?.()) {
    const lastSweepMs = await withDbWriteLock(params.db, () => {
      const row = params.db
        .prepare("SELECT val FROM meta WHERE key = ?")
        .get(META_LAST_ORPHAN_SWEEP_KEY) as { val?: string } | undefined;
      const n = Number(row?.val ?? 0);
      return Number.isFinite(n) ? n : 0;
    });
    if (nowMs - lastSweepMs >= ORPHAN_SWEEP_INTERVAL_MS) {
      try {
        abortedStaleUploads = await params.blobStore.abortStaleUploads(ORPHAN_SWEEP_INTERVAL_MS);
        await withDbWriteLock(params.db, () => {
          params.db
            .prepare("INSERT OR REPLACE INTO meta(key, val) VALUES(?, ?)")
            .run(META_LAST_ORPHAN_SWEEP_KEY, String(nowMs));
        });
      } catch (err) {
        console.warn(
          `[kb-vault] daily abortStaleUploads sweep failed: ${err instanceof Error ? err.message : String(err)}`,
        );
      }
    }
  }

  return { queue, abortedStaleUploads };
}
