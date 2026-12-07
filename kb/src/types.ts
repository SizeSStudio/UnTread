import type { DatabaseSync } from "node:sqlite";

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
] as const;

export type KbToolName = (typeof KB_TOOLS)[number];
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
  agentLogSources: { kind: "claude" | "codex" | "pi" | "antigravity"; path: string }[];
  onlineSources?: KbOnlineSourceConfig[];
  benchCases?: KbBenchCase[];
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
}
