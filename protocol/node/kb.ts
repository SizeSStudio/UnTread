// Node-local Knowledge Base (/node/v1/kb/*) & Hello.kb capability (pure additive).
// The hub computes `scope` from DESIGN §读5.1 (hub/src/memory/self-guard.ts) and sends it as a hard ceiling;
// the node must never widen `scope` from tool args.
import { z } from "zod";
import {
  BlobEncodingSchema,
  DocClassSchema,
  KbDocEvent,
  KbDocMetaReq,
  KbDocSummary,
  PayloadEncodingSchema,
  WikiEntityEvent,
} from "../api/kb.ts";

export const VAULT_KEY_RE =
  /^(?:work|personal)\/[0-9a-f]{2}\/[0-9a-f]{64}$|^sessions\/[0-9a-f]{2}\/[0-9a-f]{64}\.jsonl\.gz$|^preview\/[0-9a-f]{64}\.pdf$/;

/** On-demand Office→PDF preview Vault keys (non-private `preview/<2hex>/<sha>.pdf` or UTEV1-encrypted `personal/preview/<2hex>/<sha>.pdf`). */
export const VAULT_PREVIEW_KEY_RE =
  /^(?:personal\/)?preview\/[0-9a-f]{2}\/[0-9a-f]{64}\.pdf$/;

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

export const KbToolName = z.enum(KB_TOOLS);
export type KbToolName = z.infer<typeof KbToolName>;

export const KB_SCOPES = ["owner", "non_sensitive", "work_only"] as const;
export const KbScope = z.enum(KB_SCOPES);
export type KbScope = z.infer<typeof KbScope>;

export const KbCapability = z.object({
  version: z.string().min(1).max(64),
  ready: z.boolean(),
  artifacts: z.number().int().nonnegative(),
  entities: z.number().int().nonnegative(),
  claims: z.number().int().nonnegative(),
  events: z.number().int().nonnegative().optional(),
  views: z.number().int().nonnegative().optional(),
  lastIngestAt: z.string().max(64),
  tools: z.array(z.string().min(1).max(64)).max(32),
  vault_ready: z.boolean().optional(),
  canonical_artifacts: z.number().int().nonnegative().optional(),
  inbox_pending: z.number().int().nonnegative().optional(),
});
export type KbCapability = z.infer<typeof KbCapability>;

export const KbQueryReq = z.object({
  tool: KbToolName,
  args: z.record(z.string(), z.unknown()).optional(),
  scope: KbScope,
  client: z.string().min(1).max(80).optional(),
});
export type KbQueryReq = z.infer<typeof KbQueryReq>;

export const KbQueryRes = z.object({
  ok: z.boolean(),
  text: z.string(),
  hitCount: z.number().int().nonnegative(),
  returnedTokens: z.number().int().nonnegative(),
  fullDocsTokens: z.number().int().nonnegative(),
  scope: KbScope,
  latencyMs: z.number().nonnegative(),
  error: z.string().optional(),
  /** structured rows when the request's args carried `rows: true` (kb_overview / kb_recent / kb_timeline / kb_claims; #107) */
  rows: z.array(z.record(z.string(), z.unknown())).max(500).optional(),
});
export type KbQueryRes = z.infer<typeof KbQueryRes>;

// ── KB 1.0 L3 Classification & Node Write RPCs ──────────────────────────────────────────────────

export const L3ResultItem = z.object({
  index: z.number().int().min(1).max(12),
  entity_id: z.string().nullable(),
  doc_class: DocClassSchema,
  confidence: z.number().min(0).max(1),
  reason: z.string().max(160),
});
export type L3ResultItem = z.infer<typeof L3ResultItem>;

export const L3BatchResponse = z.object({
  items: z.array(L3ResultItem).max(12),
});
export type L3BatchResponse = z.infer<typeof L3BatchResponse>;

export const KbApplyMetaReq = KbDocMetaReq;
export type KbApplyMetaReq = z.infer<typeof KbApplyMetaReq>;

export const KbApplyMetaRes = z.object({
  ok: z.literal(true),
  doc: KbDocSummary,
  affected_docs: z.array(KbDocSummary),
  rule_applied_count: z.number().int().nonnegative(),
  wiki_queued: z.boolean(),
});
export type KbApplyMetaRes = z.infer<typeof KbApplyMetaRes>;

export const KbApplyL3Req = z.object({
  items: z.array(z.object({
    artifact_id: z.string().min(1).max(500),
    expected_content_sha256: z.string().max(64),
    expected_blob_sha256: z.string().max(64),
    cache_key: z.string().regex(/^[0-9a-f]{64}$/),
    taxonomy_version: z.string().max(32),
    model: z.string().max(120),
    entity_id: z.string().nullable(),
    doc_class: DocClassSchema,
    confidence: z.number().min(0).max(1),
    reason: z.string().max(160),
  })).min(1).max(60),
});
export type KbApplyL3Req = z.infer<typeof KbApplyL3Req>;

export const KbApplyL3Res = z.object({
  ok: z.literal(true),
  applied: z.number().int().nonnegative(),
  skipped_stale: z.number().int().nonnegative(),
  updated_docs: z.array(KbDocSummary),
});
export type KbApplyL3Res = z.infer<typeof KbApplyL3Res>;

export const KbNotifyReq = z.object({
  docs: z.array(KbDocEvent).max(200).optional(),
  entities: z.array(WikiEntityEvent).max(200).optional(),
});
export type KbNotifyReq = z.infer<typeof KbNotifyReq>;

export const KbNotifyRes = z.object({
  ok: z.literal(true),
  docs: z.number().int().nonnegative(),
  entities: z.number().int().nonnegative(),
});
export type KbNotifyRes = z.infer<typeof KbNotifyRes>;

// ── Wave 3 Edge Sync Wire Contracts (pre-registered additively per Rev 3 §3.1.A) ────────────────

export const KbMissingBlobsReq = z.object({
  items: z.array(z.object({
    blob_key: z.string().regex(VAULT_KEY_RE),
    original_sha256: z.string().regex(/^[0-9a-f]{64}$/),
    payload_bytes: z.number().int().nonnegative(),
    payload_encoding: PayloadEncodingSchema,
  })).min(1).max(500),
});
export type KbMissingBlobsReq = z.infer<typeof KbMissingBlobsReq>;

export const KbMissingBlobsRes = z.object({
  missing: z.array(z.string()),
});
export type KbMissingBlobsRes = z.infer<typeof KbMissingBlobsRes>;

export const KbCommitBlobReq = z.object({
  staging_id: z.string().regex(/^[0-9a-f]{12}-[0-9a-f]{64}$/),
  vault_key: z.string().regex(VAULT_KEY_RE),
  transfer_sha256: z.string().regex(/^[0-9a-f]{64}$/),
  original_sha256: z.string().regex(/^[0-9a-f]{64}$/),
  payload_bytes: z.number().int().nonnegative(),
  payload_encoding: PayloadEncodingSchema,
});
export type KbCommitBlobReq = z.infer<typeof KbCommitBlobReq>;

export const KbCommitBlobRes = z.object({
  ok: z.literal(true),
  vault_key: z.string(),
  stored_bytes: z.number().int().nonnegative(),
  blob_encoding: BlobEncodingSchema,
  skipped_duplicate: z.boolean(),
});
export type KbCommitBlobRes = z.infer<typeof KbCommitBlobRes>;

export const KbDeltaUpsertItem = z.object({
  artifact_id: z.string().min(1).max(500),
  kind: z.string().min(1).max(64),
  category: z.string().min(1).max(64),
  domain: z.string().min(1).max(80),
  entity_id: z.string().max(240).nullable(),
  mount_id: z.string().min(1).max(200),
  uri: z.string().min(1).max(2048),
  title: z.string().max(500),
  summary: z.string().max(2000),
  mtime: z.number().int(),
  bytes: z.number().int().nonnegative(),
  headings: z.array(z.string().max(200)).max(50),
  parse_status: z.enum(["ok", "partial", "error"]),
  parse_note: z.string().max(500),
  content_sha256: z.string().max(64),
  sensitivity: z.string().max(32),
  blob_key: z.string().max(200),
  blob_sha256: z.string().max(64),
  original_bytes: z.number().int().nonnegative(),
  payload_bytes: z.number().int().nonnegative(),
  payload_encoding: PayloadEncodingSchema,
  blob_mime: z.string().max(120),
  chunks: z.array(z.object({
    ord: z.number().int().nonnegative(),
    heading: z.string(),
    raw_text: z.string(),
    est_tokens: z.number().int().nonnegative(),
  })).max(500),
  links: z.array(z.string().max(300)).max(100).optional(),
});
export type KbDeltaUpsertItem = z.infer<typeof KbDeltaUpsertItem>;

export const KbPushDeltaReq = z.object({
  batch_id: z.string().uuid(),
  upserts: z.array(KbDeltaUpsertItem).max(100),
  deletes: z.array(z.object({
    artifact_id: z.string().min(1).max(500),
    mount_id: z.string().min(1).max(200),
  })).max(200),
});
export type KbPushDeltaReq = z.infer<typeof KbPushDeltaReq>;

export const KbPushDeltaRes = z.object({
  ok: z.literal(true),
  duplicate: z.boolean(),
  applied: z.number().int().nonnegative(),
  deleted: z.number().int().nonnegative(),
  skipped_conflicts: z.array(z.string()),
});
export type KbPushDeltaRes = z.infer<typeof KbPushDeltaRes>;

// ── Wave 4-B On-Demand Headless LibreOffice Office→PDF Preview RPC (pure additive) ──────────────

export const KbRenderPreviewReq = z.object({
  artifact_id: z.string().min(1).max(500),
  sha: z.string().regex(/^[0-9a-f]{64}$/).optional(),
  scope: KbScope,
});
export type KbRenderPreviewReq = z.infer<typeof KbRenderPreviewReq>;

export const KbRenderPreviewRes = z.object({
  ok: z.literal(true),
  preview_key: z.string().regex(VAULT_PREVIEW_KEY_RE),
  stored_bytes: z.number().int().nonnegative(),
  blob_encoding: BlobEncodingSchema,
  cached: z.boolean(),
});
export type KbRenderPreviewRes = z.infer<typeof KbRenderPreviewRes>;
