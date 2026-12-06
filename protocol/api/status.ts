// GET /api/v1/status (docs/tech/03 「cli」: `sbot status`). Fields are added as the waves bring them; the hub's
// public key fingerprint is null until the hub has a static key (W2, 06); since W2a it always has one.
import { z } from "zod";

export const StatusRes = z.object({
  version: z.string(),
  hub_sha: z.string(),
  protocol: z.object({ current: z.number().int(), min: z.number().int() }),
  /** hex sha256 of the hub's static Noise public key; null = no key yet */
  hub_key_fingerprint: z.string().nullable(),
  /** W2a: the public key itself, base64url — relay.yaml's hub_pk; not a secret (every pairing code carries it) */
  hub_pk: z.string().optional(),
  started_at: z.number().int(),
  /** W2a: is the link to the relay on (console.yaml relay.enabled) and up right now */
  relay: z.object({
    enabled: z.boolean(), connected: z.boolean(),
    /** S7-M2: the second, remote relay (console.yaml relay.remote) — for phones while the main one is loopback */
    remote: z.object({ enabled: z.boolean(), connected: z.boolean() }).optional(),
  }).optional(),
  db_version: z.number().int(),
  /** #117: active blocked / failed glue-layer action traces (optional additive summary) */
  trace_summary: z.object({
    blocked: z.number().int().nonnegative(),
    failed: z.number().int().nonnegative(),
  }).optional(),
});
export type StatusRes = z.infer<typeof StatusRes>;

// ── #145: local storage breakdown & safe cache pruning (GET /api/v1/system/storage, POST /api/v1/system/storage/prune) ──

export const StorageTier = z.enum(["sovereign", "reconstructible", "archive"]);
export type StorageTier = z.infer<typeof StorageTier>;

export const StorageItemKey = z.enum([
  "ut_db", "agent_home", "config", "blobs", "backups", "kb_sqlite", "runtime_cache",
]);
export type StorageItemKey = z.infer<typeof StorageItemKey>;

export const StorageItem = z.object({
  key: StorageItemKey,
  label: z.string(),
  hint: z.string(),
  tier: StorageTier,
  bytes: z.number().int().nonnegative(),
  wal_bytes: z.number().int().nonnegative().optional(),
  files: z.number().int().nonnegative(),
  exists: z.boolean(),
  reclaimable_bytes: z.number().int().nonnegative(),
  truncated: z.boolean().optional(),
  detail: z.string().nullable().optional(),
});
export type StorageItem = z.infer<typeof StorageItem>;

export const StorageRes = z.object({
  measured_at: z.number().int(),
  total_bytes: z.number().int().nonnegative(),
  /** ut_db + agent_home + config + (blobs - reclaimable_blobs): core data required when migrating to a VPS */
  sovereign_bytes: z.number().int().nonnegative(),
  /** kb_sqlite + runtime_cache + reclaimable_blobs: local reconstructible index and cache footprint */
  reconstructible_bytes: z.number().int().nonnegative(),
  /** backups: local encrypted archive snapshots */
  archive_bytes: z.number().int().nonnegative(),
  /** estimated bytes safely reclaimable right now via POST /api/v1/system/storage/prune */
  reclaimable_bytes: z.number().int().nonnegative(),
  items: z.array(StorageItem),
  kb_parse_cache: z.object({
    available: z.boolean(),
    rows: z.number().int().nonnegative(),
    est_bytes: z.number().int().nonnegative(),
  }),
});
export type StorageRes = z.infer<typeof StorageRes>;

export const StoragePruneReq = z.object({});
export type StoragePruneReq = z.infer<typeof StoragePruneReq>;

export const StoragePruneRes = z.object({
  pruned_at: z.number().int(),
  freed_bytes: z.number().int().nonnegative(),
  deleted: z.object({
    orphan_blobs: z.number().int().nonnegative(),
    stale_tmp_files: z.number().int().nonnegative(),
    expired_backups: z.number().int().nonnegative(),
    lane_attachments: z.number().int().nonnegative(),
    kb_parse_cache_rows: z.number().int().nonnegative(),
  }),
  storage: StorageRes,
});
export type StoragePruneRes = z.infer<typeof StoragePruneRes>;
