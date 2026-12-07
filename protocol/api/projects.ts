// Lightweight Project container model on /api/v1 (PD-08 M1, #307).
// Projects are user-created / claimed long-lived containers (5-15 active projects) separate from
// auto-triaged Matters. A Project may bind a local workspace_path, node_id, default_executor,
// and work-domain feishu_chat_ids.
//
// Privacy invariant (§读5.1): a `personal` Project, its threads, and its tasks MUST NEVER bind
// Feishu group chats (`feishu_chat_ids`) or be exposed to Feishu groups (`feishu:wb:*`) or `others`.
// All text fields are untrusted data rendered as text by clients (§触6.8).
import { z } from "zod";

const seq = z.number().int().nonnegative();
const ms = z.number().int();
const int = z.number().int();
const text = z.string();

export const ProjectDomain = z.enum(["work", "personal"]);
export type ProjectDomain = z.infer<typeof ProjectDomain>;

export const ProjectStatus = z.enum(["active", "archived"]);
export type ProjectStatus = z.infer<typeof ProjectStatus>;

/** projects (v8, PD-08 M1): user-managed project container for threads & background agent tasks. */
export const Project = z.object({
  id: z.string(),
  name: text,
  /** work | personal (§读5.1: personal projects stay client/owner-DM only, never in Feishu groups or others) */
  domain: ProjectDomain,
  workspace_path: z.string().nullable(),
  node_id: z.string().nullable(),
  default_executor: z.string().nullable(),
  feishu_chat_ids: z.array(z.string()),
  sort_order: int,
  /** active | archived */
  status: ProjectStatus,
  created_at: ms,
  updated_at: ms,
});
export type Project = z.infer<typeof Project>;

/** GET /api/v1/projects?status=active|archived|all (default active). */
export const ProjectsQuery = z.object({
  status: z.enum(["active", "archived", "all"]).optional(),
});
export type ProjectsQuery = z.infer<typeof ProjectsQuery>;

export const ProjectsRes = z.object({
  seq,
  projects: z.array(Project),
});
export type ProjectsRes = z.infer<typeof ProjectsRes>;

export const ProjectRes = z.object({
  seq: seq.optional(),
  project: Project,
});
export type ProjectRes = z.infer<typeof ProjectRes>;

/** POST /api/v1/projects — create a Project container (domain defaults to "work"). */
export const CreateProjectReq = z.object({
  name: z.string().trim().min(1).max(200),
  domain: ProjectDomain.optional(),
  workspace_path: z.string().trim().min(1).max(1000).nullable().optional(),
  node_id: z.string().trim().min(1).max(100).nullable().optional(),
  default_executor: z.string().trim().min(1).max(100).nullable().optional(),
  feishu_chat_ids: z.array(z.string().trim().min(1).max(120)).max(50).optional(),
  sort_order: int.optional(),
});
export type CreateProjectReq = z.infer<typeof CreateProjectReq>;

/** PATCH /api/v1/projects/:id — update Project fields or archive/reopen via status. */
export const PatchProjectReq = z.object({
  name: z.string().trim().min(1).max(200).optional(),
  domain: ProjectDomain.optional(),
  workspace_path: z.string().trim().min(1).max(1000).nullable().optional(),
  node_id: z.string().trim().min(1).max(100).nullable().optional(),
  default_executor: z.string().trim().min(1).max(100).nullable().optional(),
  feishu_chat_ids: z.array(z.string().trim().min(1).max(120)).max(50).optional(),
  sort_order: int.optional(),
  status: ProjectStatus.optional(),
});
export type PatchProjectReq = z.infer<typeof PatchProjectReq>;

/** POST /api/v1/projects/:id/archive — archive a Project container. */
export const ArchiveProjectReq = z.object({});
export type ArchiveProjectReq = z.infer<typeof ArchiveProjectReq>;
