// Diagnostics, Problems, Backups, MCP Connectivity Test & Thread Context Compaction on /api/v1 (v0.27).
// All diagnostic outputs and bundles are scrubbed before leaving the Hub: zero secrets, tokens, or raw self/ content.
import { z } from "zod";

const ms = z.number().int();
const int = z.number().int();
const text = z.string();
const sha256 = z.string().regex(/^[0-9a-f]{64}$/);

export const DiagnosticsLogLevel = z.enum(["debug", "info", "warn", "error"]);
export type DiagnosticsLogLevel = z.infer<typeof DiagnosticsLogLevel>;

/** GET /api/v1/diagnostics/logs?level=&source=&q=&fingerprint=&since=&before=&before_id=&limit= */
export const DiagnosticsLogsQuery = z.object({
  level: DiagnosticsLogLevel.optional(),
  source: z.string().max(100).optional(),
  q: z.string().max(200).optional(),
  fingerprint: z.string().max(120).optional(),
  since: z.coerce.number().int().nonnegative().optional(),
  before: z.coerce.number().int().nonnegative().optional(),
  before_id: z.coerce.number().int().positive().optional(),
  limit: z.coerce.number().int().min(1).max(500).optional(),
});
export type DiagnosticsLogsQuery = z.infer<typeof DiagnosticsLogsQuery>;

export const DiagnosticsLogEntry = z.object({
  id: z.string().optional(),
  ts: ms,
  level: z.string(),
  source: z.string(),
  message: text,
  detail: text.nullable().optional(),
  fingerprint: z.string().nullable().optional(),
  meta: z.record(z.string(), z.unknown()).nullable().optional(),
});
export type DiagnosticsLogEntry = z.infer<typeof DiagnosticsLogEntry>;

export const DiagnosticsLogsRes = z.object({
  entries: z.array(DiagnosticsLogEntry),
  total: int.nonnegative().optional(),
  has_more: z.boolean().optional(),
});
export type DiagnosticsLogsRes = z.infer<typeof DiagnosticsLogsRes>;

export const DiagnosticsProblemSeverity = z.enum(["info", "warn", "error"]);
export type DiagnosticsProblemSeverity = z.infer<typeof DiagnosticsProblemSeverity>;

export const DiagnosticsProblem = z.object({
  id: z.string(),
  severity: DiagnosticsProblemSeverity,
  category: z.string(),
  title: text,
  detail: text,
  fingerprint: z.string().nullable().optional(),
  source: z.string().nullable().optional(),
  sample_message: text.nullable().optional(),
  action_hint: z.string().nullable().optional(),
  count: int.nonnegative().optional(),
  first_ts: ms.nullable().optional(),
  last_ts: ms.nullable().optional(),
});
export type DiagnosticsProblem = z.infer<typeof DiagnosticsProblem>;

/** GET /api/v1/diagnostics/problems — grouped actionable problems from logs.sqlite & host checks. */
export const DiagnosticsProblemsRes = z.object({
  problems: z.array(DiagnosticsProblem),
  error_count: int.nonnegative(),
  warn_count: int.nonnegative(),
});
export type DiagnosticsProblemsRes = z.infer<typeof DiagnosticsProblemsRes>;

export const DiagnosticsBackupInfo = z.object({
  name: z.string(),
  path: z.string().optional(),
  bytes: int.nonnegative(),
  mtime: ms,
  schema_version: int.nullable().optional(),
});
export type DiagnosticsBackupInfo = z.infer<typeof DiagnosticsBackupInfo>;

export const DiagnosticsCheck = z.object({
  name: z.string(),
  ok: z.boolean(),
  detail: text.nullable().optional(),
});
export type DiagnosticsCheck = z.infer<typeof DiagnosticsCheck>;

/** GET /api/v1/diagnostics/overview — host health, DB & backup state, 24h error summary, and checks. */
export const DiagnosticsOverviewRes = z.object({
  version: z.string(),
  db_version: int.nonnegative(),
  uptime_ms: int.nonnegative(),
  db_bytes: int.nonnegative(),
  blob_bytes: int.nonnegative().optional(),
  logs_bytes: int.nonnegative().optional(),
  log_errors_24h: int.nonnegative(),
  log_warns_24h: int.nonnegative().optional(),
  problem_count: int.nonnegative(),
  unclean_shutdown: z.boolean().optional(),
  backups: z.array(DiagnosticsBackupInfo),
  problems: z.array(DiagnosticsProblem).optional(),
  checks: z.array(DiagnosticsCheck).optional(),
});
export type DiagnosticsOverviewRes = z.infer<typeof DiagnosticsOverviewRes>;

/** POST /api/v1/diagnostics/bundle — generate a one-click scrubbed JSON diagnostics bundle. */
export const DiagnosticsBundleReq = z.object({
  include_logs: z.boolean().optional(),
  include_traces: z.boolean().optional(),
  hours: int.min(1).max(168).optional(),
});
export type DiagnosticsBundleReq = z.infer<typeof DiagnosticsBundleReq>;

export const DiagnosticsBundleRes = z.object({
  ok: z.boolean(),
  filename: z.string(),
  generated_at: ms,
  size: int.nonnegative(),
  redacted: z.literal(true),
  content: text.optional(),
  blob_sha: sha256.optional(),
  summary: text.optional(),
});
export type DiagnosticsBundleRes = z.infer<typeof DiagnosticsBundleRes>;

// ── MCP One-Shot Connectivity Test ──────────────────────────────────────────────────────────────────────────────

/** POST /api/v1/mcp/test — read-only initialize + tools/list probe against a configured external MCP server. */
export const McpTestReq = z.object({
  server_id: z.string().trim().min(1).max(100),
  timeout_ms: int.min(500).max(30_000).optional(),
});
export type McpTestReq = z.infer<typeof McpTestReq>;

export const McpTestRes = z.object({
  ok: z.boolean(),
  server_id: z.string(),
  tool_count: int.nonnegative(),
  tools: z.array(z.string()).optional(),
  latency_ms: int.nonnegative(),
  error: text.nullable().optional(),
  stage: z.string().nullable().optional(),
});
export type McpTestRes = z.infer<typeof McpTestRes>;

// ── Thread Context Usage & Manual Compaction ────────────────────────────────────────────────────────────────────

/** GET /api/v1/threads/:id/context — live context window usage for a thread's lane. */
export const ContextUsageRes = z.object({
  lane: z.string(),
  used: int.nonnegative(),
  window: int.nonnegative(),
  pct: z.number().min(0).max(100),
  compacting: z.boolean(),
  source: z.string(),
});
export type ContextUsageRes = z.infer<typeof ContextUsageRes>;

/** POST /api/v1/threads/:id/compact — trigger manual context compaction on a thread's lane. */
export const CompactReq = z.object({
  instructions: z.string().max(4000).optional(),
  keep_recent: int.min(1).max(100).optional(),
});
export type CompactReq = z.infer<typeof CompactReq>;

export const CompactRes = z.object({
  ok: z.boolean(),
  lane: z.string(),
  before_tokens: int.nonnegative().optional(),
  after_tokens: int.nonnegative().optional(),
  summary: text.optional(),
  error: text.nullable().optional(),
});
export type CompactRes = z.infer<typeof CompactRes>;
