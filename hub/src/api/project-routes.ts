// Lightweight Project container routes on /api/v1/projects (PD-08 M1, #307).
// Every write runs inside withOp's transaction (client_ops idempotency) and emits `change_log(entity='project')`.
// Privacy red line (§读5.1):
// - `domain === 'personal'` Projects may NEVER bind `feishu_chat_ids`.
// - `domain === 'personal'` Projects, their threads, and their tasks MUST NEVER be exposed to Feishu groups
//   (`feishu:wb:*`, `feishu:group:*`) or `others` conversations.
import { randomBytes } from "node:crypto";
import type { z } from "zod";
import {
  ArchiveProjectReq,
  CreateProjectReq,
  PatchProjectReq,
  ProjectsQuery,
  type Project,
  type ProjectRes,
  type ProjectsRes,
} from "../../../protocol/api/projects.ts";
import type { Conflict } from "../../../protocol/api/write.ts";
import type { Req } from "../../../protocol/frames.ts";
import type { Db, Row } from "../db/db.ts";
import { redact } from "../tools/redact.ts";
import { seesPersonal, type Col } from "../turn.ts";
import type { Caller } from "./authz.ts";
import { withOp, type Out } from "./ops.ts";
import { headSeq, projectView } from "./views.ts";

type H = (req: Req, c: Caller, m: RegExpExecArray) => Out;
export interface ProjectRoute {
  method: Req["method"];
  path: string;
  fn: H;
}

const bad = (error: string, status = 400): Out => ({ status, body: { error } });
const conflict = (project: Project, error: string): Out => ({
  status: 409,
  body: { error, project } satisfies Conflict,
});

function parse<T extends z.ZodType>(s: T, v: unknown): z.infer<T> | undefined {
  const r = s.safeParse(v ?? {});
  return r.success ? r.data : undefined;
}

function normalizeChatIds(ids: readonly string[] | undefined): string[] {
  if (!ids) return [];
  const seen = new Set<string>();
  const out: string[] = [];
  for (const raw of ids) {
    const trimmed = raw.trim();
    if (!trimmed || seen.has(trimmed)) continue;
    seen.add(trimmed);
    out.push(trimmed);
  }
  return out;
}

export const newProjectId = (now = Date.now()): string =>
  `prj_${now.toString(36)}${randomBytes(3).toString("hex")}`;

/** True for Feishu workbench / group lanes where personal projects MUST NEVER appear (§读5.1). */
export function isFeishuGroupOrSharedLane(lane: string): boolean {
  return lane.startsWith("feishu:wb:") || lane.startsWith("feishu:group:");
}

/**
 * §读5.1 hard boundary for personal Projects:
 * Only owner-typed turns in private console or owner Feishu DM (never Feishu workbench/groups,
 * never `system`, never `others`, and never a work-domain specialist) may view or bind a personal Project.
 */
export function canSeePersonalProject(
  col: Col,
  lane: string,
  specialistDomain?: "work" | "personal",
): boolean {
  if (col !== "typed") return false;
  if (specialistDomain === "work") return false;
  if (isFeishuGroupOrSharedLane(lane)) return false;
  return seesPersonal(lane);
}

/** List projects visible to a specific conversation lane/column, strictly filtering `personal` per §读5.1. */
export function listProjectsForLane(
  db: Db,
  col: Col,
  lane: string,
  opts: { status?: "active" | "archived" | "all"; specialistDomain?: "work" | "personal" } = {},
): Project[] {
  if (col === "others") return [];
  const status = opts.status ?? "active";
  const allowPersonal = canSeePersonalProject(col, lane, opts.specialistDomain);
  const where: string[] = [];
  const params: (string | number)[] = [];
  if (status !== "all") {
    where.push("status = ?");
    params.push(status);
  }
  if (!allowPersonal) {
    where.push("domain != 'personal'");
  }
  const sql = `SELECT * FROM projects ${where.length ? `WHERE ${where.join(" AND ")}` : ""} ORDER BY sort_order ASC, updated_at DESC, created_at ASC`;
  return db.all<Row>(sql, ...params).map(projectView);
}

/** Look up an active work-domain Project bound to a Feishu group chat_id; personal projects are never matched (§读5.1). */
export function findProjectByFeishuChatId(db: Db, chatId: string): Project | undefined {
  const target = chatId.trim();
  if (!target) return undefined;
  const rows = db.all<Row>(
    "SELECT * FROM projects WHERE status = 'active' AND domain = 'work' ORDER BY sort_order ASC, updated_at DESC, created_at ASC",
  );
  for (const r of rows) {
    const p = projectView(r);
    if (p.feishu_chat_ids.includes(target)) return p;
  }
  return undefined;
}

const PROJECT_ID = "([A-Za-z0-9_-]{1,100})";

export function projectRoutes(d: { db: Db }): ProjectRoute[] {
  const { db } = d;
  const client = (fn: H): H => (req, c, m) =>
    c.role === "client" ? fn(req, c, m) : bad("only a client device", 403);
  const byId = (id: string) => db.one<Row>("SELECT * FROM projects WHERE id = ?", id);

  return [
    {
      method: "GET",
      path: "/api/v1/projects",
      fn: client((req) => {
        const q = parse(ProjectsQuery, req.query);
        if (!q) return bad("status is active, archived or all");
        const st = q.status ?? "active";
        return db.tx(() => {
          const rows = st === "all"
            ? db.all<Row>("SELECT * FROM projects ORDER BY sort_order ASC, updated_at DESC, created_at ASC")
            : db.all<Row>(
                "SELECT * FROM projects WHERE status = ? ORDER BY sort_order ASC, updated_at DESC, created_at ASC",
                st,
              );
          const body: ProjectsRes = { seq: headSeq(db), projects: rows.map(projectView) };
          return { status: 200, body };
        });
      }),
    },

    {
      method: "POST",
      path: "/api/v1/projects",
      fn: client((req, c) =>
        withOp(db, c, req, "project.create", () => {
          const b = parse(CreateProjectReq, req.body);
          if (!b) {
            return bad(
              "body: { name, domain?: work|personal, workspace_path?, node_id?, default_executor?, feishu_chat_ids?, sort_order? }",
            );
          }
          const name = redact(b.name.trim());
          if (!name) return bad("项目名称不能为空");
          const domain = b.domain ?? "work";
          const feishuChatIds = normalizeChatIds(b.feishu_chat_ids);
          if (domain === "personal" && feishuChatIds.length > 0) {
            return bad("私人域项目不可绑定飞书群（§读5.1）", 409);
          }
          const now = Date.now();
          const id = newProjectId(now);
          db.run(
            `INSERT INTO projects(id, name, domain, workspace_path, node_id, default_executor, feishu_chat_ids_json, sort_order, status, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'active', ?, ?)`,
            id,
            name,
            domain,
            b.workspace_path ?? null,
            b.node_id ?? null,
            b.default_executor ?? null,
            JSON.stringify(feishuChatIds),
            b.sort_order ?? 0,
            now,
            now,
          );
          db.emit("project", id);
          const body: ProjectRes = { project: projectView(byId(id)!) };
          return { status: 200, body };
        }),
      ),
    },

    {
      method: "PATCH",
      path: `/api/v1/projects/${PROJECT_ID}`,
      fn: client((req, c, m) =>
        withOp(db, c, req, "project.patch", () => {
          const b = parse(PatchProjectReq, req.body);
          if (!b) {
            return bad(
              "body: { name?, domain?: work|personal, workspace_path?, node_id?, default_executor?, feishu_chat_ids?, sort_order?, status?: active|archived }",
            );
          }
          const curRow = byId(m[1]!);
          if (!curRow) return bad("no such project", 404);
          const cur = projectView(curRow);

          const nextDomain = b.domain ?? cur.domain;
          const nextChats = b.feishu_chat_ids !== undefined ? normalizeChatIds(b.feishu_chat_ids) : cur.feishu_chat_ids;
          if (nextDomain === "personal" && nextChats.length > 0) {
            return conflict(cur, "私人域项目不可绑定飞书群（§读5.1）");
          }

          if (b.domain !== undefined && b.domain !== cur.domain) {
            if (b.domain === "personal") {
              const hasFeishu = db.one<{ n: number }>(
                "SELECT COUNT(*) AS n FROM threads WHERE project_id = ? AND (kind = 'feishu' OR lane LIKE 'feishu:%')",
                cur.id,
              )!.n;
              if (hasFeishu > 0) {
                return conflict(cur, "该项目已关联飞书线程，不可切换为私人域（§读5.1）");
              }
              const hasWork = db.one<{ n: number }>(
                "SELECT COUNT(*) AS n FROM threads WHERE project_id = ? AND domain != 'personal'",
                cur.id,
              )!.n;
              if (hasWork > 0) {
                return conflict(cur, "该项目下已有工作域对话，请先解绑后再切换为私人域");
              }
            } else {
              const hasPersonal = db.one<{ n: number }>(
                "SELECT COUNT(*) AS n FROM threads WHERE project_id = ? AND domain = 'personal'",
                cur.id,
              )!.n;
              if (hasPersonal > 0) {
                return conflict(cur, "该项目下已有私人域对话，不可放宽为工作域（§读5.1）");
              }
            }
          }

          const sets: string[] = [];
          const params: (string | number | null)[] = [];
          if (b.name !== undefined) {
            const name = redact(b.name.trim());
            if (!name) return bad("项目名称不能为空");
            sets.push("name = ?");
            params.push(name);
          }
          if (b.domain !== undefined) {
            sets.push("domain = ?");
            params.push(b.domain);
          }
          if (b.workspace_path !== undefined) {
            sets.push("workspace_path = ?");
            params.push(b.workspace_path);
          }
          if (b.node_id !== undefined) {
            sets.push("node_id = ?");
            params.push(b.node_id);
          }
          if (b.default_executor !== undefined) {
            sets.push("default_executor = ?");
            params.push(b.default_executor);
          }
          if (b.feishu_chat_ids !== undefined) {
            sets.push("feishu_chat_ids_json = ?");
            params.push(JSON.stringify(nextChats));
          }
          if (b.sort_order !== undefined) {
            sets.push("sort_order = ?");
            params.push(b.sort_order);
          }
          if (b.status !== undefined) {
            sets.push("status = ?");
            params.push(b.status);
          }

          if (sets.length > 0) {
            const now = Date.now();
            sets.push("updated_at = ?");
            params.push(now);
            db.run(`UPDATE projects SET ${sets.join(", ")} WHERE id = ?`, ...params, cur.id);
            db.emit("project", cur.id);
          }

          const body: ProjectRes = { project: projectView(byId(cur.id)!) };
          return { status: 200, body };
        }),
      ),
    },

    {
      method: "POST",
      path: `/api/v1/projects/${PROJECT_ID}/archive`,
      fn: client((req, c, m) =>
        withOp(db, c, req, "project.archive", () => {
          const b = parse(ArchiveProjectReq, req.body);
          if (!b) return bad("body: {}");
          const curRow = byId(m[1]!);
          if (!curRow) return bad("no such project", 404);
          const cur = projectView(curRow);
          if (cur.status !== "archived") {
            const now = Date.now();
            db.run("UPDATE projects SET status = 'archived', updated_at = ? WHERE id = ?", now, cur.id);
            db.emit("project", cur.id);
          }
          const body: ProjectRes = { project: projectView(byId(cur.id)!) };
          return { status: 200, body };
        }),
      ),
    },
  ];
}
