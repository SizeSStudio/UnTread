import { loadKbConfig, resolveKbConfigPath } from "./config.ts";
import { openDb } from "./db.ts";
import type { OpenedKb } from "./types.ts";

export { ACCESS_SCOPES, isAccessScope, KB_TOOLS, KB_VERSION } from "./types.ts";
export type {
  AccessScope,
  ArtifactKind,
  ClaimStatus,
  DocCategory,
  EntityKind,
  EventKind,
  KbBenchCase,
  KbConfig,
  KbOwnerConfig,
  KbRepoOverride,
  KbRoutingRule,
  KbRoutingRules,
  KbSeedEntity,
  KbStatus,
  KbToolName,
  KbToolResult,
  LoadedKbConfig,
  OpenedKb,
  SearchHit,
  SensitivityLevel,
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
  getDocumentOutline,
  getFullDocument,
  getMcpTelemetry,
  getOverview,
  getPeople,
  getRecentDocs,
  getTimeline,
  listEntities,
  mergeEntities,
  queryClaims,
  queryViews,
  readChunk,
  safeJsonObject,
  safeJsonParse,
  safeJsonStringArray,
  saveHumanOverride,
  scopeClause,
  searchKb,
} from "./query.ts";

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
