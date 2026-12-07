import type { DatabaseSync } from "node:sqlite";
import type { BlobEncoding, PayloadEncoding, VaultConfig, VaultS3Config } from "./vault/types.ts";

export type { BlobEncoding, PayloadEncoding, VaultConfig, VaultS3Config };

export const KB_VERSION = "0.5.0";

export const KB_TOOLS = [
  "kb_overview",
  "kb_recent",
  "kb_timeline",
  "kb_browse",
  "kb_search",
  "kb_outline",
  "kb_read_chunk",
  "kb_claims",
  "kb_people",
  "kb_views",
  "kb_evidence_bundle",
] as const;

export type KbToolName = (typeof KB_TOOLS)[number];

export const DOC_CLASSES = [
  "decision_final",
  "proposal_deck",
  "tech_spec",
  "research_ref",
  "comms_log",
  "data_ledger",
  "code_pr",
  "draft_scratch",
] as const;
export type DocClass = (typeof DOC_CLASSES)[number];

export const LIFECYCLE_STATUSES = ["canonical", "draft", "superseded", "legacy"] as const;
export type LifecycleStatus = (typeof LIFECYCLE_STATUSES)[number];

export const LIFECYCLE_SOURCES = ["auto", "human"] as const;
export type LifecycleSource = (typeof LIFECYCLE_SOURCES)[number];

export const CLASSIFICATION_SOURCES = ["l1_human", "l2_rule", "l3_llm", "inbox"] as const;
export type ClassificationSource = (typeof CLASSIFICATION_SOURCES)[number];

export const INBOX_STATES = ["none", "pending", "resolved"] as const;
export type InboxState = (typeof INBOX_STATES)[number];

export const VAULT_STATUSES = ["none", "pending", "stored", "failed"] as const;
export type VaultStatus = (typeof VAULT_STATUSES)[number];

export const RULE_MATCH_FIELDS = ["path_prefix", "filename_kw", "feishu_space", "repo_url"] as const;
export type RuleMatchField = (typeof RULE_MATCH_FIELDS)[number];

export interface KbSyncConfig {
  mode: "authority" | "edge"; // VPS: "authority"; Mac post-cutover: "edge"
  nodeId: string;             // "vps" on VPS; device_id on edge; default "local"
  batchSize?: number;         // default 100
  pushDebounceMs?: number;    // default 5000
  outboxDbPath?: string;      // default "<dbDir>/edge-outbox.sqlite"
}
export type EntityKind = "domain" | "repo" | "project" | "org" | "topic" | "person";
export type ArtifactKind =
  | "markdown"
  | "repo_card"
  | "pdf"
  | "docx"
  | "xlsx"
  | "pptx"
  | "csv"
  | "html"
  | "txt"
  | "session_digest"
  | "ai_artifact"
  | "feishu_wiki"
  | "feishu_doc"
  | "feishu_chat"
  | "feishu_dm"
  | "feishu_mail"
  | "git_pr"
  | "git_issue"
  | "git_mr"
  | "sdlc_item"
  | "jira_issue";
export type DocCategory =
  | "ai_output"
  | "repo_doc"
  | "office_doc"
  | "wiki_note"
  | "research_writing"
  | "online_source"
  | "archive";
export type EventKind =
  | "agent_session"
  | "git_commit"
  | "decision"
  | "handoff"
  | "feishu_chat"
  | "feishu_dm"
  | "feishu_mail";
export type ClaimStatus = "active" | "rejected" | "superseded" | "disputed" | "hypothesis";
export type SensitivityLevel = "public_work" | "standard" | "private_self";
export const ACCESS_SCOPES = ["owner", "non_sensitive", "work_only"] as const;
export type AccessScope = (typeof ACCESS_SCOPES)[number];

export function isAccessScope(value: unknown): value is AccessScope {
  return value === "owner" || value === "non_sensitive" || value === "work_only";
}

export interface SearchHit {
  artifact_id: string;
  title: string;
  kind: string;
  category: string;
  domain: string;
  entity_id: string | null;
  entity_name: string | null;
  uri: string;
  heading: string;
  snippet: string;
  score: number;
  boosted: boolean;
  chunk_id: number;
  est_tokens: number;
}

export interface KbOwnerConfig {
  name: string;
  aliases?: string[];
  legacyIds?: string[];
  emails?: string[];
  workEmailDomains?: string[];
  defaultWorkDomain?: string;
  entityId?: string;
}

export interface KbSeedEntity {
  id: string;
  kind: EntityKind;
  domain: string;
  name: string;
  summary: string;
  aliases?: string[];
}

export interface KbRepoOverride {
  domain: string;
  entityId?: string;
  displayName?: string;
  category?: DocCategory;
  aliases?: string[];
  parentEntityId?: string;
}

export interface KbRoutingRule {
  pattern: string;
  domain: string;
  entityId?: string;
  matchWorkspace?: boolean;
  resolveByAlias?: boolean;
  /** "high" (default) runs before discovered-repo matching; "fallback" only after it, for broad parent-dir catch-alls. */
  priority?: "high" | "fallback";
}

export interface KbWikiSubdirRule {
  pattern: string;
  domain: string;
  entityId?: string;
  mountIds?: string[];
}

export interface KbExtraRootFilesMount {
  id: string;
  path: string;
  domain: string;
  entityId?: string;
  category?: DocCategory;
  extensions?: string[];
}

export interface KbRoutingRules {
  defaultWorkDomain?: string;
  defaultWorkEntityId?: string;
  /** Additional catch-all entity IDs (besides defaultWorkEntityId) eligible for L3 refinement without overwriting prior L3 upgrades. */
  catchAllEntityIds?: string[];
  /** Deterministic Feishu space_id -> entity_id bindings (L2). */
  feishuSpaceBindings?: Record<string, string>;
  nonWorkBrandGuardPattern?: string;
  personalToolingPattern?: string;
  traditionHintPattern?: string;
  traditionRules?: KbRoutingRule[];
  sessionRules?: KbRoutingRule[];
  wikiSubdirRules?: KbWikiSubdirRule[];
  extraRootFiles?: KbExtraRootFilesMount[];
  domainLabels?: Record<string, string>;
  workOnlyLeakProbes?: string[];
}

export interface KbBenchCase {
  id: string;
  label: string;
  query: string;
  expectAny: string[];
  forbidTop1?: string[];
}

export interface KbOnlineSourceConfig {
  id: string;
  name: string;
  script: string;
  enabled: boolean;
  timeoutMs?: number;
  args?: Record<string, unknown>;
  /** Explicit non-secret parent env var names forwarded to this plugin (forbidden core secrets are always stripped). */
  allowEnv?: string[];
  note?: string;
}

export interface KbConfig {
  dbPath: string;
  snapshotHtmlPath: string;
  mcpLogPath: string;
  wikiViewDir?: string;
  /** Opt-in flag for legacy static Git wiki-view/ markdown generation (default false). */
  enableLegacyWikiView?: boolean;
  ocrBinaryPath?: string;
  watchDirs?: string[];
  sessionLookbackDays: number;
  maxFileBytes: number;
  excludePatterns: string[];
  owner?: KbOwnerConfig;
  seedEntities?: KbSeedEntity[];
  ownedRemotePatterns?: string[];
  repoOverrides?: Record<string, KbRepoOverride>;
  routingRules?: KbRoutingRules;
  repoRoots: {
    path: string;
    domain: string;
    org: string;
    excludeDirs?: string[];
    parentEntityId?: string;
    /** How deep to look for repos (default 1). Doc-less non-git group dirs are descended into up to this depth. */
    maxDepth?: number;
  }[];
  projectHubMounts?: {
    id: string;
    path: string;
    domain: string;
    org: string;
    category: DocCategory;
    flatEntityId?: string;
    parentEntityId?: string;
    /** Kind for entities this mount creates (default "project"); e.g. "topic" for capability/method folders. */
    entityKind?: EntityKind;
    /** Subdirectory name → existing entity id; wins over date-prefix stripping and auto-creation. */
    dirBindings?: Record<string, string>;
  }[];
  wikiMounts: {
    id: string;
    path: string;
    defaultDomain: string;
    defaultEntityId?: string;
    category?: DocCategory;
  }[];
  aiArtifactMounts?: { id: string; path: string; maxDepth: number; defaultDomain?: string; defaultEntityId?: string }[];
  folderMounts?: {
    id: string;
    path: string;
    domain: string;
    defaultEntityId?: string;
    category: DocCategory;
    maxDepth: number;
    excludeDirs?: string[];
    extensions: string[];
  }[];
  agentLogSources: { kind: "claude" | "codex" | "pi" | "antigravity"; path: string; brainDir?: string }[];
  onlineSources?: KbOnlineSourceConfig[];
  benchCases?: KbBenchCase[];
  vault?: VaultConfig;
  sync?: KbSyncConfig;
}

export interface LoadedKbConfig {
  cfg: KbConfig;
  configPath: string;
  configDir: string;
  kbRoot: string;
}

export interface OpenedKb extends LoadedKbConfig {
  db: DatabaseSync;
  close: () => void;
}

export interface KbToolResult {
  ok: boolean;
  text: string;
  hitCount: number;
  returnedTokens: number;
  fullDocsTokens: number;
  scope: AccessScope;
  latencyMs: number;
  error?: string;
  /** structured rows, only when the call asked for them with `rows: true` */
  rows?: Record<string, unknown>[];
}

export interface KbStatus {
  ready: boolean;
  version: string;
  artifacts: number;
  entities: number;
  claims: number;
  events: number;
  views: number;
  lastIngestAt: string;
  tools: KbToolName[];
  vault_ready?: boolean;
  canonical_artifacts?: number;
  inbox_pending?: number;
}

export interface KbDocSummaryRow {
  id: string;
  entity_id: string | null;
  domain: string;
  kind: string;
  title: string;
  uri: string;
  doc_class: DocClass;
  lifecycle_status: LifecycleStatus;
  lifecycle_source: LifecycleSource;
  superseded_by: string | null;
  doc_family_id: string;
  version_label: string;
  version_count: number;
  pin_canonical: boolean;
  inbox_state: InboxState;
  classification_source: ClassificationSource;
  entity_confidence: number;
  vault_status: VaultStatus;
  blob_mime: string;
  original_bytes: number;
  mtime: number;
}

export interface KbDocDetailRow extends KbDocSummaryRow {
  category: string;
  mount_id: string;
  summary: string;
  parse_status: string;
  parse_note: string;
  sensitivity: string;
  origin_node: string;
}

export interface KbOutlineSectionRow {
  cid: number;
  ord: number;
  heading: string;
  est_tokens: number;
  preview: string;
}

export interface KbDocVersionRow {
  source: "in_place" | "family_sibling";
  artifact_id: string;
  version_no: number | null;
  version_label: string;
  lifecycle_status: LifecycleStatus;
  blob_sha256: string;
  blob_bytes: number;
  original_bytes: number;
  mtime: number;
  title: string;
  pinned: boolean;
}

export interface KbDocRelationEdge {
  id: string;
  rel_type: string;
  title: string;
  kind?: string;
  domain?: string;
  lifecycle_status?: LifecycleStatus;
  meta?: Record<string, unknown>;
}
