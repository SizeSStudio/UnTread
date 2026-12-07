import type { DocCategory } from "../types.ts";
import type { ArchivedBlobMeta, BlobEncoding, BlobStore, PayloadEncoding } from "../vault/types.ts";

export interface PruneCircuitBreakerTrip {
  scope: string;
  priorCount: number;
  vanishedCount: number;
  ratio: number;
}

export interface IngestStats {
  elapsedMs: number;
  incrementalSkipped: number;
  incrementalUpdated: number;
  prunedVanished: number;
  pruneCircuitBreakers: PruneCircuitBreakerTrip[];
  duplicatesDetected: number;
  entities: number;
  peopleDiscovered: number;
  artifacts: number;
  events: number;
  claims: number;
  claimsSuperseded: number;
  claimsDisputed: number;
  views: number;
  edges: number;
  chunks: number;
  totalParsedChars: number;
  sessionRawBytes: number;
  sessionDistilledBytes: number;
  subagentsDropped: number;
  handoffsTagged: number;
  worktreesMerged: number;
  officeParsed: number;
  officeCacheHits: number;
  ocrUsedCount: number;
  officeErrors: number;
  reposDiscovered: number;
  projectsDiscovered: number;
  aiArtifactsIndexed: number;
  archiveIndexed: number;
  onlineSourcesIndexed: number;
  wikiViewPages: number;
  wikiViewCommit: string;
}

export interface IngestOptions {
  skipOnline?: boolean;
  forceReindex?: boolean;
  /** Opt-in flag to generate legacy static wiki-view/ markdown files (default false). */
  enableLegacyWikiView?: boolean;
  /** Allow pruning when vanished items exceed maxPruneRatio (default false; mass-prune circuit breaker). */
  allowMassPrune?: boolean;
  /** Maximum allowed vanished ratio per non-empty scope before refusing prune (default 0.30). */
  maxPruneRatio?: number;
  /** Cross-process SQLite ingest_lease TTL in ms (default 60_000). */
  leaseTtlMs?: number;
  /** Lease heartbeat renewal interval in ms during Phase 1 (default 15_000). */
  heartbeatIntervalMs?: number;
  /** Maximum OCR extraction attempts for an unchanged low-text PDF (default 3). */
  ocrMaxAttempts?: number;
  /** Backoff delays in ms between OCR retry attempts (default [60_000, 300_000, 1_800_000]). */
  ocrRetryBackoffMs?: number[];
  /** Skip Phase 3 post-commit maintenance (default false). */
  skipMaintenance?: boolean;
  /** Optional Vault blob store override (default resolved from cfg.vault by vault/ingest-hook). */
  blobStore?: BlobStore;
  /** Optional explicit origin_node override (default cfg.sync?.nodeId || "local"). */
  originNode?: string;
}

export interface PendingFile {
  id: string;
  uri: string;
  mountId: string;
  domain: string;
  entityId: string | null;
  category: DocCategory;
  mtime: number;
  bytes: number;
  ext: string;
  parseNoteExtra?: string;
  /** Set when file exceeds 500 MiB Vault cap (metadata-only indexing). */
  skipVaultReason?: string;
}

export interface OverrideRow {
  target_key: string;
  target_kind?: string;
  verdict?: string;
  reassign_entity: string | null;
  reassign_domain: string | null;
  reassign_doc_class?: string | null;
  override_lifecycle?: string | null;
  pin_canonical?: number;
  rule_pattern?: string | null;
  rule_match_field?: string | null;
}

export interface ExistingArtifactRow {
  id: string;
  uri: string;
  mtime: number;
  bytes: number;
  entity_id: string | null;
  domain: string;
  mount_id: string;
  parsed_chars: number;
  content_sha256: string;
  parse_status: string;
  parse_note: string;
  sensitivity: string;
  doc_class: string;
  doc_class_confidence: number;
  entity_confidence: number;
  classification_source: string;
  classification_reason: string;
  inbox_state: string;
  doc_family_id: string;
  version_rank: string;
  version_label: string;
  lifecycle_status: string;
  lifecycle_source: string;
  superseded_by: string | null;
  blob_key: string;
  blob_sha256: string;
  blob_encoding: string;
  blob_bytes: number;
  original_bytes: number;
  blob_mime: string;
  vault_status: string;
  origin_node: string;
}

export interface PendingVaultUpload {
  blobKey: string;
  artifactId: string;
  sourcePath: string;
  isSpool: 0 | 1;
  originalSha256: string;
  encoding: PayloadEncoding | BlobEncoding;
  sensitivity: string;
  lastError?: string;
}

export interface VaultPhase1Result {
  byArtifactId: Map<string, ArchivedBlobMeta>;
  pendingUploads: PendingVaultUpload[];
}

export interface ParseCacheRow {
  mtime: number;
  bytes: number;
  text: string;
  text_gz: Uint8Array | null;
  headings_json: string;
  parse_status: "ok" | "partial" | "error";
  parse_note: string;
  cached_at?: number;
}

export interface CountRow {
  n: number;
}

export interface SumRow {
  s: number;
}

export interface OnlineSourceStatus {
  id: string;
  name: string;
  enabled: boolean;
  status: string;
  count: number;
  elapsedMs: number;
  note: string;
}

export interface PersonRecord {
  name: string;
  domain: string;
  aliases: Set<string>;
  sources: Set<string>;
  isOwner?: boolean;
}

export interface Route {
  domain: string;
  entityId: string | null;
}
