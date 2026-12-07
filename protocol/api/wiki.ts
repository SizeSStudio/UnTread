// Layer 1 Entity Wiki HTTP/Noise contracts on /api/v1/wiki/* (Wave 2-A/2-B, pure additive).
// Every route passes entity_id strictly in query params or JSON body (never path params) so IDs containing `:` / `/` / `%`
// never trip hub/src/link/roles.ts. All GET query codecs are string-compatible because Req.query is Record<string, string>.
import { z } from "zod";
import { KbDocsCounts, WikiEntityEvent } from "./kb.ts";

export { WikiEntityEvent };

const seq = z.number().int().nonnegative();
const int = z.number().int();
const qBool = z.enum(["0", "1", "true", "false"]);

/** Visibility tier for a compiled Layer 1 Entity Wiki page (`studies/*` is strictly `owner`). */
export const WikiVisibilitySchema = z.enum(["work", "owner"]);
export type WikiVisibility = z.infer<typeof WikiVisibilitySchema>;

/** Entity Wiki summary card (PK is `id` = entity_id so clients/shared store indexes rows by row.id). */
export const WikiEntityCard = z.object({
  id: z.string(),
  kind: z.string(),
  domain: z.string(),
  name: z.string(),
  path: z.string(),
  visibility: WikiVisibilitySchema,
  exists: z.boolean(),
  dirty: z.boolean(),
  compiled_at: z.string().nullable(),
  commit_sha: z.string().nullable(),
  canonical_doc_count: int.nonnegative(),
  last_doc_mtime: int,
});
export type WikiEntityCard = z.infer<typeof WikiEntityCard>;

export const WikiEntityMatterRef = z.object({
  id: z.string(),
  title: z.string().nullable(),
  status: z.string(),
  domain: z.string().nullable(),
});
export type WikiEntityMatterRef = z.infer<typeof WikiEntityMatterRef>;

export const WikiEntitiesQuery = z.object({
  domain: z.string().max(80).optional(),
  kind: z.string().max(64).optional(),
  include_studies: qBool.optional(),
  q: z.string().max(200).optional(),
});
export type WikiEntitiesQuery = z.infer<typeof WikiEntitiesQuery>;

export const WikiEntitiesRes = z.object({
  seq,
  entities: z.array(WikiEntityCard),
  inbox_pending: int.nonnegative(),
});
export type WikiEntitiesRes = z.infer<typeof WikiEntitiesRes>;

export const WikiEntityQuery = z.object({
  entity_id: z.string().min(1).max(240),
});
export type WikiEntityQuery = z.infer<typeof WikiEntityQuery>;

export const WikiEntityRes = z.object({
  seq,
  entity: WikiEntityCard,
  path: z.string(),
  exists: z.boolean(),
  zone_a: z.string(),
  zone_b: z.string(),
  raw_md: z.string(),
  hash: z.string(),
  commit_sha: z.string().nullable(),
  compiled_at: z.string().nullable(),
  matters: z.array(WikiEntityMatterRef),
  doc_counts: KbDocsCounts,
});
export type WikiEntityRes = z.infer<typeof WikiEntityRes>;

export const WikiCurateReq = z.object({
  entity_id: z.string().min(1).max(240),
  zone_a: z.string().max(16_000),
  hash: z.string().max(128).optional(),
  reason: z.string().max(200).optional(),
});
export type WikiCurateReq = z.infer<typeof WikiCurateReq>;

export const WikiCurateRes = z.object({
  ok: z.literal(true),
  seq,
  path: z.string(),
  hash: z.string(),
  commit_sha: z.string().nullable(),
});
export type WikiCurateRes = z.infer<typeof WikiCurateRes>;

export const WikiCompileReq = z.object({
  entity_id: z.string().min(1).max(240).optional(),
  force: z.boolean().optional(),
});
export type WikiCompileReq = z.infer<typeof WikiCompileReq>;

export const WikiCompileItem = z.object({
  entity_id: z.string(),
  path: z.string(),
  commit_sha: z.string().nullable(),
  skipped_reason: z.string().optional(),
});
export type WikiCompileItem = z.infer<typeof WikiCompileItem>;

export const WikiCompileRes = z.object({
  ok: z.literal(true),
  seq: seq.optional(),
  compiled: z.array(WikiCompileItem),
  budget_used_tokens: int.nonnegative(),
});
export type WikiCompileRes = z.infer<typeof WikiCompileRes>;
