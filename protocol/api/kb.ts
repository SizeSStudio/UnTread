// Knowledge Base 1.0 read/write/original & real-time event contracts on /api/v1/kb/* (Wave 1-C, pure additive).
// Every route passes IDs strictly in query params or JSON body (never path params) so IDs containing `/` or `%`
// never trip hub/src/link/roles.ts. All GET query codecs are string-compatible because Req.query is Record<string, string>.
import { z } from "zod";

const seq = z.number().int().nonnegative();
const int = z.number().int();
const ms = z.number().int();
const qBool = z.enum(["0", "1", "true", "false"]);
const qUint = z.coerce.number().int().min(0);
const qLimit = z.coerce.number().int().min(1).max(200);

export const DocClassSchema = z.enum([
  "decision_final",
  "proposal_deck",
  "tech_spec",
  "research_ref",
  "comms_log",
  "data_ledger",
  "code_pr",
  "draft_scratch",
]);
export type DocClass = z.infer<typeof DocClassSchema>;

export const LifecycleStatusSchema = z.enum(["canonical", "draft", "superseded", "legacy"]);
export type LifecycleStatus = z.infer<typeof LifecycleStatusSchema>;

export const InboxStateSchema = z.enum(["none", "pending", "resolved"]);
export type InboxState = z.infer<typeof InboxStateSchema>;

export const VaultStatusSchema = z.enum(["none", "pending", "stored", "failed"]);
export type VaultStatus = z.infer<typeof VaultStatusSchema>;

export const RuleMatchFieldSchema = z.enum(["path_prefix", "filename_kw", "feishu_space", "repo_url"]);
export type RuleMatchField = z.infer<typeof RuleMatchFieldSchema>;

export const BlobEncodingSchema = z.enum(["identity", "gzip", "aes256gcm", "gzip+aes256gcm"]);
export type BlobEncoding = z.infer<typeof BlobEncodingSchema>;

export const PayloadEncodingSchema = z.enum(["identity", "gzip"]);
export type PayloadEncoding = z.infer<typeof PayloadEncodingSchema>;

export const KbDocSummary = z.object({
  id: z.string(),
  entity_id: z.string().nullable(),
  domain: z.string(),
  kind: z.string(),
  title: z.string(),
  uri: z.string(),
  doc_class: DocClassSchema,
  lifecycle_status: LifecycleStatusSchema,
  lifecycle_source: z.enum(["auto", "human"]),
  superseded_by: z.string().nullable(),
  doc_family_id: z.string(),
  version_label: z.string(),
  version_count: int.min(1),
  pin_canonical: z.boolean(),
  inbox_state: InboxStateSchema,
  classification_source: z.enum(["l1_human", "l2_rule", "l3_llm", "inbox"]),
  entity_confidence: z.number(),
  vault_status: VaultStatusSchema,
  blob_mime: z.string(),
  original_bytes: int.nonnegative(),
  mtime: int,
});
export type KbDocSummary = z.infer<typeof KbDocSummary>;

export const KbOutlineSection = z.object({
  cid: int,
  ord: int,
  heading: z.string(),
  est_tokens: int,
  preview: z.string(),
});
export type KbOutlineSection = z.infer<typeof KbOutlineSection>;

export const KbDocVersion = z.object({
  source: z.enum(["in_place", "family_sibling"]),
  artifact_id: z.string(),
  version_no: int.nullable(),
  version_label: z.string(),
  lifecycle_status: LifecycleStatusSchema,
  blob_sha256: z.string(),
  blob_bytes: int.nonnegative(),
  original_bytes: int.nonnegative(),
  mtime: int,
  title: z.string(),
  pinned: z.boolean(),
});
export type KbDocVersion = z.infer<typeof KbDocVersion>;

export const KbDocDetail = KbDocSummary.extend({
  category: z.string(),
  mount_id: z.string(),
  summary: z.string(),
  parse_status: z.string(),
  parse_note: z.string(),
  sensitivity: z.string(),
  origin_node: z.string(),
});
export type KbDocDetail = z.infer<typeof KbDocDetail>;

/** Noise real-time event payload (`kb_doc`, PRIVACY "row", visible strictly to role==="client"). */
export const KbDocEvent = z.object({
  id: z.string(),
  entity_id: z.string().nullable(),
  domain: z.string(),
  title: z.string(),
  doc_class: DocClassSchema,
  lifecycle_status: LifecycleStatusSchema,
  doc_family_id: z.string(),
  inbox_state: InboxStateSchema,
  vault_status: VaultStatusSchema,
  version_label: z.string(),
  version_count: int.min(1),
  mtime: int,
  ts: ms,
});
export type KbDocEvent = z.infer<typeof KbDocEvent>;

/** Noise real-time event payload (`wiki_entity`, PK is `id` = entity_id for store indexing). */
export const WikiEntityEvent = z.object({
  id: z.string(),
  path: z.string(),
  title: z.string(),
  visibility: z.enum(["work", "owner"]),
  compiled_at: z.string().nullable(),
  dirty: z.boolean(),
  commit_sha: z.string().nullable(),
  ts: ms,
});
export type WikiEntityEvent = z.infer<typeof WikiEntityEvent>;

export const KbDocsQuery = z.object({
  entity_id: z.string().max(240).optional(),
  domain: z.string().max(80).optional(),
  doc_class: DocClassSchema.optional(),
  lifecycle: z.union([LifecycleStatusSchema, z.literal("all")]).optional(),
  kind: z.string().max(64).optional(),
  inbox: qBool.optional(),
  q: z.string().max(200).optional(),
  grouped: qBool.optional(),
  sort: z.enum(["mtime", "title", "class"]).optional(),
  limit: qLimit.optional(),
  cursor: z.string().max(500).optional(),
});
export type KbDocsQuery = z.infer<typeof KbDocsQuery>;

export const KbDocsCounts = z.object({
  canonical: int.nonnegative(),
  draft: int.nonnegative(),
  superseded: int.nonnegative(),
  legacy: int.nonnegative(),
  inbox_pending: int.nonnegative(),
});
export type KbDocsCounts = z.infer<typeof KbDocsCounts>;

export const KbDocsRes = z.object({
  seq,
  connected: z.boolean(),
  items: z.array(KbDocSummary),
  total: int.nonnegative(),
  next_cursor: z.string().nullable(),
  counts: KbDocsCounts,
});
export type KbDocsRes = z.infer<typeof KbDocsRes>;

export const KbDocQuery = z.object({
  artifact_id: z.string().min(1).max(500),
});
export type KbDocQuery = z.infer<typeof KbDocQuery>;

export const KbDocRelation = z.object({
  id: z.string(),
  rel_type: z.string(),
  title: z.string(),
  kind: z.string().optional(),
  domain: z.string().optional(),
  lifecycle_status: LifecycleStatusSchema.optional(),
  meta: z.record(z.string(), z.unknown()).optional(),
});
export type KbDocRelation = z.infer<typeof KbDocRelation>;

export const KbWikiRef = z.object({
  path: z.string(),
  title: z.string().nullable(),
  visibility: z.string().nullable(),
  rel_type: z.literal("cites_wiki"),
});
export type KbWikiRef = z.infer<typeof KbWikiRef>;

export const KbMatterRef = z.object({
  id: z.string(),
  title: z.string().nullable(),
  status: z.string(),
  domain: z.string().nullable(),
  rel_type: z.literal("supports_matter"),
});
export type KbMatterRef = z.infer<typeof KbMatterRef>;

export const KbDocRes = z.object({
  seq,
  doc: KbDocDetail,
  outline: z.array(KbOutlineSection),
  preview_text: z.string(),
  preview_truncated: z.boolean(),
  versions: z.array(KbDocVersion),
  relations: z.object({
    wiki_refs: z.array(KbWikiRef),
    matters: z.array(KbMatterRef),
    family_and_exports: z.array(KbDocRelation),
    people_and_repos: z.array(KbDocRelation),
  }),
  classification: z.object({
    source: z.enum(["l1_human", "l2_rule", "l3_llm", "inbox"]),
    entity_confidence: z.number(),
    doc_class_confidence: z.number(),
    reason: z.string(),
    inbox_state: InboxStateSchema,
  }),
  vault: z.object({
    stored: z.boolean(),
    blob_key: z.string(),
    blob_sha256: z.string(),
    blob_encoding: BlobEncodingSchema,
    original_bytes: int.nonnegative(),
    blob_bytes: int.nonnegative(),
    mime: z.string(),
  }),
});
export type KbDocRes = z.infer<typeof KbDocRes>;

export const KbDocMetaReq = z.object({
  artifact_id: z.string().min(1).max(500),
  entity_id: z.string().min(1).max(240).nullable().optional(),
  doc_class: DocClassSchema.optional(),
  lifecycle_status: LifecycleStatusSchema.optional(),
  pin_canonical: z.boolean().optional(),
  note: z.string().max(500).optional(),
  remember_rule: z.object({
    match_field: RuleMatchFieldSchema,
    pattern: z.string().trim().min(3).max(160),
  }).optional(),
});
export type KbDocMetaReq = z.infer<typeof KbDocMetaReq>;

export const KbDocMetaRes = z.object({
  ok: z.literal(true),
  seq,
  doc: KbDocSummary,
  affected_ids: z.array(z.string()),
  rule_applied_count: int.nonnegative(),
  wiki_queued: z.boolean(),
});
export type KbDocMetaRes = z.infer<typeof KbDocMetaRes>;

export const KbOriginalQuery = z.object({
  artifact_id: z.string().min(1).max(500),
  sha: z.string().regex(/^[0-9a-f]{64}$/).optional(),
  offset: qUint.optional(),
  len: qUint.optional(),
  decompress: qBool.optional(),
  preview: z.enum(["pdf"]).optional(),
});
export type KbOriginalQuery = z.infer<typeof KbOriginalQuery>;

export const KbOriginalRes = z.object({
  data_b64: z.string(),
  total: int.nonnegative().nullable(),
  next_offset: int.nonnegative().nullable(),
  mime: z.string(),
  filename: z.string(),
  content_encoding: PayloadEncodingSchema,
  sha256: z.string(),
  lifecycle_status: LifecycleStatusSchema,
  etag: z.string(),
});
export type KbOriginalRes = z.infer<typeof KbOriginalRes>;
