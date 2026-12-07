import { loadKbConfig, resolveKbConfigPath } from "./config.ts";
import { openDb } from "./db.ts";
import type { OpenedKb } from "./types.ts";

export {
  ACCESS_SCOPES,
  CLASSIFICATION_SOURCES,
  DOC_CLASSES,
  INBOX_STATES,
  isAccessScope,
  KB_TOOLS,
  KB_VERSION,
  LIFECYCLE_SOURCES,
  LIFECYCLE_STATUSES,
  RULE_MATCH_FIELDS,
  VAULT_STATUSES,
} from "./types.ts";
export type {
  AccessScope,
  ArtifactKind,
  BlobEncoding,
  ClaimStatus,
  ClassificationSource,
  DocCategory,
  DocClass,
  EntityKind,
  EventKind,
  InboxState,
  KbBenchCase,
  KbConfig,
  KbDocDetailRow,
  KbDocRelationEdge,
  KbDocSummaryRow,
  KbDocVersionRow,
  KbOutlineSectionRow,
  KbOwnerConfig,
  KbRepoOverride,
  KbRoutingRule,
  KbRoutingRules,
  KbSeedEntity,
  KbStatus,
  KbSyncConfig,
  KbToolName,
  KbToolResult,
  LifecycleSource,
  LifecycleStatus,
  LoadedKbConfig,
  OpenedKb,
  PayloadEncoding,
  RuleMatchField,
  SearchHit,
  SensitivityLevel,
  VaultConfig,
  VaultS3Config,
  VaultStatus,
} from "./types.ts";

export { expandHome, KB_ROOT, loadKbConfig, resolveKbConfigPath, resolvePluginScriptPath } from "./config.ts";
export {
  acquireIngestLease,
  assertLeaseHeldInTx,
  compactDb,
  DEFAULT_HEARTBEAT_INTERVAL_MS,
  DEFAULT_LEASE_TTL_MS,
  deleteArtifactAndChunks,
  domainDefaultSensitivity,
  hasUnrecoveredWalWithoutShm,
  IngestLeaseBusyError,
  IngestLeaseLostError,
  initSchema,
  isLocalPidAlive,
  isReadOnlyRecoveryError,
  KbReadOnlyRecoveryError,
  needsSensitivitySync,
  openDb,
  PARSE_CACHE_RETENTION_MS,
  recoverDb,
  releaseIngestLease,
  renewIngestLease,
  runPostIngestMaintenance,
  SQLITE_READONLY_RECOVERY,
  syncSensitivityByDomain,
  WAL_JOURNAL_SIZE_LIMIT_BYTES,
  withDbIngestLock,
  withDbWriteLock,
  withReadOnlyDb,
} from "./db.ts";
export type {
  CompactDbResult,
  IngestLease,
  IngestLeaseHolder,
  PostIngestMaintenanceResult,
  RecoverDbResult,
} from "./db.ts";
export { dispatchKbTool, getKbStatus, isKbToolName, KB_TOOL_DEFINITIONS, resolveEffectiveScope } from "./dispatch.ts";
export { runIngest } from "./ingest.ts";
export { runBench, runHygieneGate } from "./bench.ts";
export type { BenchReport, HygieneCheck, HygieneReport } from "./bench.ts";
export { resolveMcpEnvScope, startMcpServer } from "./mcp.ts";
export { buildSnapshotPayload, exportStandaloneHtml, startInspectorServer } from "./server.ts";
export { startLocalWatchers } from "./watch.ts";
export type { LocalWatcherOptions } from "./watch.ts";
export {
  addEntityAlias,
  browseTarget,
  deleteHumanOverride,
  entityScopeClause,
  formatLifecyclePrefix,
  getDocumentOutline,
  getEntityEvidenceBundle,
  getFullDocument,
  getKbDocDetail,
  getKbDocSummaryById,
  getL3Candidates,
  getMcpTelemetry,
  getOverview,
  getPeople,
  getRecentDocs,
  getTimeline,
  lifecycleClause,
  listEntities,
  mergeEntities,
  queryClaims,
  queryKbDocs,
  queryViews,
  readChunk,
  resolveArtifactBlob,
  safeJsonObject,
  safeJsonParse,
  safeJsonStringArray,
  saveHumanOverride,
  scopeClause,
  searchKb,
} from "./query.ts";
export type {
  EntityEvidenceBundle,
  EvidenceBundleClaim,
  EvidenceBundleDoc,
  EvidenceBundleEvent,
  KbDocDetailResult,
  L3CandidateItem,
  L3CandidateLaneBatch,
  L3CatalogEntity,
  LifecycleFilterOpts,
  QueryKbDocsCounts,
  QueryKbDocsOpts,
  QueryKbDocsResult,
  ResolvedArtifactBlob,
  SearchHitWithLifecycle,
} from "./query.ts";
export { classifyDocClassL2, isValidDocClass } from "./curation/doc-class.ts";
export type { DocClassInput, DocClassResult } from "./curation/doc-class.ts";
export {
  computeFamilyMeta,
  defaultVersionTokens,
  formatGroupForKind,
  formatVersionLabel,
  GENERIC_STEMS,
  normalizeStemAndExtractTokens,
  parseVersionTokens,
  PERIODIC_DOC_RE,
  SINGLETON_KINDS,
} from "./curation/family.ts";
export type { FamilyMeta, FamilyMetaInput, FormatGroup, NormalizedStemResult, VersionTokens } from "./curation/family.ts";
export {
  compareUnversioned,
  compareVersioned,
  detectLifecycleBase,
  electFamilyCanonical,
  isValidLifecycleStatus,
  LIVING_TRUNK_GRACE_MS,
  recomputeAllFamilies,
  recomputeFamily,
} from "./curation/lifecycle.ts";
export type {
  BaseLifecycleState,
  FamilyElectionCandidate,
  FamilyElectionOutcome,
  LifecycleBaseInput,
  LifecycleBaseResult,
  LifecycleOverrideHint,
} from "./curation/lifecycle.ts";
export {
  computeInboxState,
  computeL3CacheKey,
  domainLaneOf,
  enforcePrivacyEscalationBlob,
  extractFeishuSpaceId,
  isEligibleForL3Base,
  L3_CONFIDENCE_THRESHOLD,
  L3_PROMPT_VERSION,
  L3_TAXONOMY_VERSION,
  loadL1Overrides,
  matchesRoutingRule,
  resolveEntityFunnel,
  sanitizeL3Text,
} from "./curation/funnel.ts";
export { cleanupOrphanDocRelations, rebuildAllDocRelations, syncDocRelations, touchDirtyEntity } from "./curation/relations.ts";
export { CURATION_V1_META_KEY, migrateCurationV1 } from "./curation/migrate.ts";
export { isCatchAllOrNull, runCurationPhase2 } from "./curation/ingest-hook.ts";
export type { CurationPhase2Result } from "./curation/ingest-hook.ts";
export { applyDocMetaOverride, DocMetaError } from "./curation/override.ts";
export type { ApplyDocMetaInput, ApplyDocMetaResult, ApplyDocMetaRule, DocMetaErrorCode } from "./curation/override.ts";
export { applyL3Results } from "./curation/llm-classify.ts";
export type { ApplyL3Item, ApplyL3Result } from "./curation/llm-classify.ts";
export {
  ApplyDeltaError,
  applyDeltaInTx,
  CommitBlobError,
  commitStagedBlob,
  DELTA_ONLINE_KINDS,
  isDeltaBatchApplied,
  isForbiddenOnlineDeltaDelete,
  isForbiddenOnlineDeltaUpsert,
  MAX_NOTIFY_DOCS,
  SHA256_HEX_RE,
  STAGING_ID_RE,
  vaultKeyMatchesOriginalSha,
  VERIFY_BLOBS_CONCURRENCY,
  verifyDeltaBlobsBeforeTx,
} from "./sync/apply-delta.ts";
export type {
  ApplyDeltaErrorCode,
  ApplyDeltaInput,
  ApplyDeltaTxResult,
  CommitBlobErrorCode,
  CommitStagedBlobInput,
  CommitStagedBlobResult,
  DeltaChunkInput,
  DeltaDeleteItem,
  DeltaUpsertItem,
  VerifiedBlobInfo,
  VerifyDeltaBlobsResult,
} from "./sync/apply-delta.ts";

export function openKb(configPath?: string, opts?: { fallbackExample?: boolean; readOnly?: boolean }): OpenedKb {
  const loaded = loadKbConfig(configPath, opts);
  if (!loaded) {
    throw new Error(
      "KB config not found. Set UNTREAD_KB_CONFIG, place kb.json in $UT_HOME or ~/.config/ut/kb.json, or pass --config <path>.",
    );
  }
  const db = openDb(loaded.cfg.dbPath, opts?.readOnly ? { readOnly: true } : undefined);
  return {
    ...loaded,
    db,
    close: () => db.close(),
  };
}
