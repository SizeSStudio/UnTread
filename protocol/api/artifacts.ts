// In-App HTML Artifacts & Inline Generative UI Widgets on /api/v1 (v0.27).
// Rendered inside Electron's isolated `ut-artifact://` origin (no preload, no nodeIntegration, no contextBridge),
// separate from `ut-app://app/`. External network access defaults to enabled and is toggleable per artifact.
import { z } from "zod";

const seq = z.number().int().nonnegative();
const ms = z.number().int();
const int = z.number().int();
const text = z.string();
const uint = z.string().regex(/^\d{1,15}$/);
const sha256 = z.string().regex(/^[0-9a-f]{64}$/);

export const ArtifactKind = z.enum(["site", "widget", "file"]);
export type ArtifactKind = z.infer<typeof ArtifactKind>;

export const ArtifactFile = z.object({
  path: z.string().min(1).max(500),
  size: int.nonnegative(),
  mime: z.string().min(1).max(160),
  blob_sha: sha256,
});
export type ArtifactFile = z.infer<typeof ArtifactFile>;

export const Artifact = z.object({
  id: z.string(),
  kind: ArtifactKind,
  name: text,
  title: text.nullable().optional(),
  version: int.positive(),
  entry: z.string(),
  blob_sha: sha256,
  size: int.nonnegative(),
  files: z.array(ArtifactFile).optional(),
  allow_network: z.boolean(),
  thread_id: z.string().nullable().optional(),
  room_id: z.string().nullable().optional(),
  task_id: z.string().nullable().optional(),
  ts: ms,
});
export type Artifact = z.infer<typeof Artifact>;

/** GET /api/v1/artifacts?kind=&thread_id=&room_id=&task_id=&name=&limit= — list published artifacts, newest first. */
export const ArtifactsQuery = z.object({
  kind: ArtifactKind.optional(),
  thread_id: z.string().max(100).optional(),
  room_id: z.string().max(100).optional(),
  task_id: z.string().max(100).optional(),
  name: z.string().max(200).optional(),
  limit: uint.optional(),
});
export type ArtifactsQuery = z.infer<typeof ArtifactsQuery>;

export const ArtifactsRes = z.object({
  seq,
  artifacts: z.array(Artifact),
});
export type ArtifactsRes = z.infer<typeof ArtifactsRes>;

export const ArtifactCreateFile = z.object({
  path: z.string().trim().min(1).max(500),
  mime: z.string().trim().min(1).max(160).optional(),
  content: z.string().max(700_000).optional(),
  data_b64: z.string().max(900_000).optional(),
  blob_sha: sha256.optional(),
});
export type ArtifactCreateFile = z.infer<typeof ArtifactCreateFile>;

/**
 * POST /api/v1/artifacts — publish a versioned site, inline widget, or file artifact into Hub blobs.
 * Callers provide either single-entry (`html` / `content` / `data_b64` / `blob_sha`) or a multi-file `files` manifest.
 */
export const ArtifactCreateReq = z.object({
  kind: ArtifactKind,
  name: z.string().trim().min(1).max(200),
  title: z.string().trim().min(1).max(300).optional(),
  entry: z.string().trim().min(1).max(500).optional(),
  html: z.string().max(700_000).optional(),
  content: z.string().max(700_000).optional(),
  data_b64: z.string().max(900_000).optional(),
  blob_sha: sha256.optional(),
  files: z.array(ArtifactCreateFile).max(100).optional(),
  allow_network: z.boolean().optional(),
  thread_id: z.string().max(100).optional(),
  room_id: z.string().max(100).optional(),
  task_id: z.string().max(100).optional(),
});
export type ArtifactCreateReq = z.infer<typeof ArtifactCreateReq>;

export const ArtifactRes = z.object({
  seq: seq.optional(),
  artifact: Artifact,
});
export type ArtifactRes = z.infer<typeof ArtifactRes>;

/** PATCH /api/v1/artifacts/:id — toggle per-artifact network policy or update title. */
export const ArtifactPatchReq = z.object({
  allow_network: z.boolean().optional(),
  title: z.string().trim().min(1).max(300).nullable().optional(),
});
export type ArtifactPatchReq = z.infer<typeof ArtifactPatchReq>;

/** GET /api/v1/artifacts/:id/bundle — fetch staged payload(s) for isolated client preview. */
export const ArtifactBundleQuery = z.object({
  file: z.string().max(500).optional(),
});
export type ArtifactBundleQuery = z.infer<typeof ArtifactBundleQuery>;

export const ArtifactBundleFile = z.object({
  path: z.string(),
  mime: z.string(),
  size: int.nonnegative(),
  data_b64: z.string(),
});
export type ArtifactBundleFile = z.infer<typeof ArtifactBundleFile>;

export const ArtifactBundleRes = z.object({
  artifact: Artifact,
  entry: z.string(),
  html: z.string().optional(),
  files: z.array(ArtifactBundleFile),
  csp: z.string().optional(),
});
export type ArtifactBundleRes = z.infer<typeof ArtifactBundleRes>;
