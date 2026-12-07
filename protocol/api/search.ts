// Global Full-Text Search & Read-Only Workspace File Browser on /api/v1 (v0.27).
// Owner-only client routes; Hub enforces canonical path boundaries and never exposes secrets.env or private keys.
import { z } from "zod";

const ms = z.number().int();
const int = z.number().int();
const text = z.string();

export const SearchScope = z.enum(["all", "messages", "pages", "tasks", "matters", "rooms", "kb"]);
export type SearchScope = z.infer<typeof SearchScope>;

/** GET /api/v1/search?q=&scope=&limit=&include_legacy= — cross-entity full-text search (Cmd+K / global search). */
export const SearchQuery = z.object({
  q: z.string().trim().min(1).max(200),
  scope: SearchScope.optional(),
  limit: z.coerce.number().int().min(1).max(100).optional(),
  include_legacy: z.enum(["0", "1", "true", "false"]).optional(),
});
export type SearchQuery = z.infer<typeof SearchQuery>;

export const SearchHit = z.object({
  /** message | page | task | matter | room | room_message */
  kind: z.string(),
  id: z.string(),
  title: text,
  snippet: text,
  /** navigation ref, e.g. thread:<id>, page:<path>, task:<id>, matter:<id>, room:<id> */
  ref: z.string(),
  lane: z.string().nullable().optional(),
  ts: ms.nullable().optional(),
});
export type SearchHit = z.infer<typeof SearchHit>;

export const SearchRes = z.object({
  q: text,
  scope: SearchScope,
  hits: z.array(SearchHit),
  total: int.nonnegative().optional(),
  truncated: z.boolean().optional(),
});
export type SearchRes = z.infer<typeof SearchRes>;

// ── Read-Only Workspace Files ───────────────────────────────────────────────────────────────────────────────────

/** GET /api/v1/workspace/files?path=&root= — list entries inside an allowed workspace root. */
export const WorkspaceListQuery = z.object({
  path: z.string().max(1000).optional(),
  root: z.string().max(200).optional(),
});
export type WorkspaceListQuery = z.infer<typeof WorkspaceListQuery>;

export const WorkspaceEntryKind = z.enum(["dir", "file"]);
export type WorkspaceEntryKind = z.infer<typeof WorkspaceEntryKind>;

export const WorkspaceEntry = z.object({
  name: text,
  path: z.string(),
  kind: WorkspaceEntryKind,
  size: int.nonnegative().nullable().optional(),
  mtime: ms.nullable().optional(),
});
export type WorkspaceEntry = z.infer<typeof WorkspaceEntry>;

export const WorkspaceRootInfo = z.object({
  id: z.string(),
  label: text,
  path: z.string().optional(),
});
export type WorkspaceRootInfo = z.infer<typeof WorkspaceRootInfo>;

export const WorkspaceListRes = z.object({
  root: z.string(),
  path: z.string(),
  entries: z.array(WorkspaceEntry),
  roots: z.array(WorkspaceRootInfo).optional(),
});
export type WorkspaceListRes = z.infer<typeof WorkspaceListRes>;

/** GET /api/v1/workspace/file?path=&root=&line=&max_bytes= — read a text/preview slice of a workspace file. */
export const WorkspaceReadQuery = z.object({
  path: z.string().min(1).max(1000),
  root: z.string().max(200).optional(),
  line: z.coerce.number().int().positive().optional(),
  max_bytes: z.coerce.number().int().min(1).max(524_288).optional(),
});
export type WorkspaceReadQuery = z.infer<typeof WorkspaceReadQuery>;

export const WorkspaceReadRes = z.object({
  root: z.string(),
  path: z.string(),
  size: int.nonnegative(),
  mtime: ms.nullable().optional(),
  mime: z.string().optional(),
  binary: z.boolean().optional(),
  truncated: z.boolean(),
  content: text,
  total_lines: int.nonnegative().optional(),
  start_line: int.positive().optional(),
});
export type WorkspaceReadRes = z.infer<typeof WorkspaceReadRes>;
