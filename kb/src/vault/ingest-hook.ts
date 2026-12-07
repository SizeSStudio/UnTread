// Vault ingest & Phase 3 maintenance hook facade.
// Wave 1-0 compilable no-op stubs — completed in w1-vault without touching kb/src/ingest.ts.
import type { DatabaseSync } from "node:sqlite";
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
import type { BlobStore } from "./types.ts";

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

/** Resolve the Vault BlobStore for an ingest run (Wave 1-0 stub uses opts.blobStore only; w1-vault wires cfg.vault). */
export function resolveIngestBlobStore(
  _cfg: KbConfig,
  opts?: IngestOptions,
): ResolvedIngestBlobStore | null {
  if (opts?.blobStore) return { store: opts.blobStore, owned: false };
  return null;
}

/** Phase 1A async hook: serialize & archive online source snapshots to Vault (outside SQLite tx). */
export async function archiveOnlineSnapshots(
  _params: ArchiveOnlineSnapshotsParams,
): Promise<VaultPhase1Result> {
  return { byArtifactId: new Map(), pendingUploads: [] };
}

/** Phase 1B async hook: archive changed local files & lossless .jsonl.gz sessions to Vault (outside SQLite tx). */
export async function archivePendingFilesAndSessions(
  _params: ArchivePendingFilesAndSessionsParams,
): Promise<VaultPhase1Result> {
  return { byArtifactId: new Map(), pendingUploads: [] };
}

/** Drain pending rows in `vault_upload_queue` outside any long SQLite tx (called from Phase 3 & node 60s timer). */
export async function drainVaultUploadQueue(
  _db: DatabaseSync,
  _blobStore: BlobStore,
  _opts?: DrainVaultQueueOpts,
): Promise<DrainVaultQueueResult> {
  return { processed: 0, uploaded: 0, retried: 0, failed: 0, droppedStale: 0 };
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
  const queue = await drainVaultUploadQueue(params.db, params.blobStore, { nowMs: params.nowMs });
  return { queue, abortedStaleUploads: 0 };
}
