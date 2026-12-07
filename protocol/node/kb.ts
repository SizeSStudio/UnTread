// Node-local Knowledge Base (/node/v1/kb/query) & Hello.kb capability (strictly read-only, additive).
// The hub computes `scope` from DESIGN §读5.1 (hub/src/memory/self-guard.ts) and sends it as a hard ceiling;
// the node must never widen `scope` from tool args.
import { z } from "zod";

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
