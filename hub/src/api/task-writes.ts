// The task writes of /api/v1 (W4a; protocol/api/tasks.ts, WRITES in protocol/api/write.ts): 派活, 插话, 停, 取消,
// 换机器 / 换家, 清理 a worktree. Served like the other writes (writes.ts): over the relay and on hub-admin.sock, each
// with its client_op_id. 派活 only writes the db, so it runs inside withOp's transaction; the others wait on the
// node, so they go through withOpAsync (ops.ts) and are safe to run again: steer dedupes on the inbox key (source
// device:<id>, source_msg_id = client_op_id, like messages), stop / cancel / move / cleanup look at the state first.
// authorize() already ran: the caller is a client device or the CLI (a node gets 403 for all of /api/v1); the role
// is checked once more here.
import type { z } from "zod";
import type { Req } from "../../../protocol/frames.ts";
import {
  TaskMove,
  TaskPatchReq,
  TaskStart,
  TaskSteer,
  TaskWatchReq,
  WorktreeCleanupReq,
  type TaskWatchRes,
} from "../../../protocol/api/tasks.ts";
import { specialistById } from "../config/load.ts";
import { resolveSpecialistInstructions } from "../config/specialists.ts";
import type { Db, Row } from "../db/db.ts";
import { TaskError, type ExternalWatchSpec, type TaskEngine } from "../tasks/engine.ts";
import type { SpecialistRunMeta } from "../tools/registry.ts";
import type { Caller } from "./authz.ts";
import { withOp, withOpAsync, type Out } from "./ops.ts";
import { taskView, worktreeView } from "./views.ts";

export type TaskWrites = Pick<TaskEngine, "start" | "steer" | "stopTurn" | "cancel" | "move" | "cleanupWorktree"> &
  Partial<Pick<TaskEngine, "patchTask" | "setWatch" | "clearWatch">>;

const bad = (error: string, status = 400): Out => ({ status, body: { error } });
function parse<T extends z.ZodType>(s: T, v: unknown): z.infer<T> | undefined {
  const r = s.safeParse(v ?? {});
  return r.success ? r.data : undefined;
}
const caught = (e: unknown): Out => { if (e instanceof TaskError) return bad(e.message, e.status); throw e; };

function buildSpecialistContext(
  specialistId: string,
  baseContext: string | undefined,
  agentHome: string | undefined,
): { meta: SpecialistRunMeta; context: string; defaultAgent?: string; forceStrict: boolean } | Out {
  const sp = specialistById(specialistId);
  if (!sp) return bad(`没有找到专项幕僚：${specialistId}`, 404);
  if (!sp.enabled) return bad(`专项幕僚「${sp.name}」当前已停用`, 409);

  const instructions = agentHome ? resolveSpecialistInstructions(sp, agentHome).text : sp.instructions;
  const banner = [
    `# 专项幕僚身份：${sp.name}（${sp.id}）`,
    `- 职责：${sp.description}`,
    `- 作用域：${sp.domain === "personal" ? "私人域" : "工作域（严禁读取、修改或引用 self/、命盘与私生活信息）"}`,
    sp.readonly
      ? "- 权限硬约束（只读模式）：本次任务为严格只读审校/分析模式。严禁修改、新建或删除任何文件，严禁改仓库、提交或推送，严禁执行有副作用的写命令；仅做阅读、核查并输出结论。"
      : "- 权限约束：用户已显式允许该专项幕僚执行非只读操作；仍须严守密钥只写不读与对外发送走 L2 审批卡红线。",
    "",
    "## 专项规范与审校清单",
    instructions,
  ].join("\n");

  const context = baseContext?.trim()
    ? `${banner}\n\n## 本次任务背景与要求\n${baseContext.trim()}`
    : banner;

  return {
    meta: {
      id: sp.id,
      name: sp.name,
      domain: sp.domain,
      readonly: sp.readonly,
      mcp_servers: [...sp.mcp_servers],
    },
    context,
    ...(sp.agent && sp.agent !== "auto" ? { defaultAgent: sp.agent } : {}),
    forceStrict: sp.readonly,
  };
}

function isExplicitWatchSpec(raw: unknown): raw is ExternalWatchSpec {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return false;
  const r = raw as Record<string, unknown>;
  return (
    (r.kind === "github_pr" || r.kind === "http") &&
    typeof r.target === "string" &&
    typeof r.initial === "string" &&
    typeof r.states === "object" &&
    r.states !== null
  );
}

function buildWatchSpecFromReq(db: Db, taskId: string, req: TaskWatchReq, rawBody: unknown): ExternalWatchSpec {
  const rawObj = rawBody && typeof rawBody === "object" && !Array.isArray(rawBody)
    ? (rawBody as Record<string, unknown>)
    : undefined;
  if (rawObj && isExplicitWatchSpec(rawObj.spec)) {
    return rawObj.spec;
  }
  if (isExplicitWatchSpec(rawObj)) {
    return rawObj;
  }

  const task = db.one<Row>("SELECT id, repo, base_branch FROM tasks WHERE id = ?", taskId);
  const pr = db.one<{ url: string; repo: string | null }>(
    "SELECT url, repo FROM task_prs WHERE task_id = ? AND state = 'open' ORDER BY id DESC LIMIT 1",
    taskId,
  );
  const intervalMs = Math.max(30, req.interval_sec ?? 120) * 1000;
  const states: ExternalWatchSpec["states"] = {
    watching: {
      label: "监听外部状态",
      interval_ms: intervalMs,
    },
  };
  if (req.on_pr_ci !== false) {
    states.ci_settled = {
      label: "CI 检查已出结果",
      interval_ms: intervalMs,
      wake: true,
      match: { path: "ci", in: ["green", "red"] },
    };
  }
  if (req.on_comment !== false) {
    states.reviewed = {
      label: "PR 评审意见已更新",
      interval_ms: intervalMs,
      wake: true,
      match: { path: "reviewDecision", in: ["APPROVED", "CHANGES_REQUESTED"] },
    };
  }
  states.closed = {
    label: "PR 已合并或关闭",
    interval_ms: intervalMs,
    wake: true,
    match: { path: "state", in: ["MERGED", "CLOSED"] },
  };

  return {
    kind: "github_pr",
    target: pr?.url ?? (task?.base_branch ? String(task.base_branch) : taskId),
    ...(pr?.repo ? { repo: pr.repo } : {}),
    initial: "watching",
    states,
    timeout_ms: 24 * 60 * 60 * 1000,
    max_probe_failures: 5,
    handoff: req.note?.trim() || "外部 PR / CI 监听已触发，请检查最新状态并继续处理任务。",
  };
}

type H = (req: Req, c: Caller, m: RegExpExecArray) => Out | Promise<Out>;

export function taskWriteRoutes(d: { db: Db; blobs: string; engine: TaskWrites; agentHome?: string }): { method: Req["method"]; path: string; fn: H }[] {
  const { db, engine } = d;
  const view = (r: Row) => taskView(d.blobs, r, db, { detail: true });
  const client = (fn: H): H => (req, c, m) => (c.role === "client" ? fn(req, c, m) : bad("only a client device", 403));
  // a node call that throws a TaskError is that error's status; anything else is the dispatcher's 500 (not stored)
  const op = (name: string, fn: (req: Req, c: Caller, m: RegExpExecArray) => Promise<Out>): H =>
    client((req, c, m) => withOpAsync(db, c, req, name, () => fn(req, c, m).catch(caught)));
  const T = "/api/v1/tasks/(t\\d{1,15})";

  return [
    { method: "POST", path: "/api/v1/tasks", fn: client((req, c) => withOp(db, c, req, "task.start", () => {
      const b = parse(TaskStart, req.body);
      if (!b) return bad("body: { goal, context?, node?, agent?, repo?, cwd?, mode?, origin_lane?, matter_id?, project_id?, parent_id?, depends_on?, base_branch?, room_id?, specialist_id? }");
      let specialist: SpecialistRunMeta | undefined;
      let context = b.context;
      let agent = b.agent;
      let permission = b.permission;
      if (b.specialist_id) {
        const resolved = buildSpecialistContext(b.specialist_id, b.context, d.agentHome);
        if ("status" in resolved) return resolved;
        if (resolved.meta.domain === "work" && b.matter_id != null) {
          const mt = db.one<{ domain: string | null }>("SELECT domain FROM matters WHERE id = ?", b.matter_id);
          if (mt?.domain === "personal") {
            return bad(`工作域专项幕僚「${resolved.meta.name}」不可关联私人事项 #${b.matter_id}`, 409);
          }
        }
        if (resolved.meta.domain === "work" && b.project_id != null) {
          const prj = db.one<{ domain: string }>("SELECT domain FROM projects WHERE id = ?", b.project_id);
          if (prj?.domain === "personal") {
            return bad(`工作域专项幕僚「${resolved.meta.name}」不可关联私人项目（§读5.1）`, 409);
          }
        }
        specialist = resolved.meta;
        context = resolved.context;
        if (!agent && resolved.defaultAgent) agent = resolved.defaultAgent;
        if (resolved.forceStrict) permission = "strict";
      }
      try {
        return {
          status: 200,
          body: {
            task: view(
              engine.start({
                ...b,
                ...(context !== undefined ? { context } : {}),
                ...(agent !== undefined ? { agent } : {}),
                ...(permission !== undefined ? { permission } : {}),
                ...(specialist ? { specialist } : {}),
                device_id: c.device_id,
              }),
            ),
          },
        };
      } catch (e) {
        return caught(e);
      }
    })) },

    { method: "PATCH", path: T, fn: op("task.patch", async (req, _c, m) => {
      const b = parse(TaskPatchReq, req.body);
      if (!b) return bad("body: { status?, review_state?, depends_on?, parent_id?, base_branch?, room_id?, project_id?, comment?, wake_worker? }");
      if (!engine.patchTask) return bad("当前任务引擎不支持更新任务属性", 501);
      const updated = await engine.patchTask(m[1]!, b);
      return { status: 200, body: { task: view(updated) } };
    }) },

    { method: "POST", path: `${T}/watch`, fn: op("task.watch", async (req, _c, m) => {
      const b = parse(TaskWatchReq, req.body);
      if (!b) return bad("body: { enabled?, on_pr_ci?, on_comment?, interval_sec?, note? }");
      const taskId = m[1]!;
      const existing = db.one<Row>("SELECT * FROM tasks WHERE id = ?", taskId);
      if (!existing) return bad("没有这个任务", 404);
      if (b.enabled === false) {
        if (!engine.clearWatch) return bad("当前任务引擎不支持取消外部监听", 501);
        engine.clearWatch(taskId);
        const after = db.one<Row>("SELECT * FROM tasks WHERE id = ?", taskId)!;
        const body: TaskWatchRes = { task: view(after), watching: false };
        return { status: 200, body };
      }
      if (!engine.setWatch) return bad("当前任务引擎不支持配置外部监听", 501);
      const spec = buildWatchSpecFromReq(db, taskId, b, req.body);
      await engine.setWatch(taskId, spec);
      const after = db.one<Row>("SELECT * FROM tasks WHERE id = ?", taskId)!;
      const body: TaskWatchRes = { task: view(after), watching: true };
      return { status: 200, body };
    }) },

    { method: "POST", path: `${T}/steer`, fn: op("task.steer", async (req, c, m) => {
      const b = parse(TaskSteer, req.body);
      if (!b) return bad("body: { text }");
      return { status: 200, body: await engine.steer(m[1]!, b.text, { device_id: c.device_id, source: `device:${c.device_id}`, msg_id: String(req.client_op_id) }) };
    }) },

    { method: "POST", path: `${T}/stop`, fn: op("task.stop", async (_req, _c, m) => ({ status: 200, body: { task: view(await engine.stopTurn(m[1]!)) } })) },

    { method: "POST", path: `${T}/cancel`, fn: op("task.cancel", async (_req, _c, m) => ({ status: 200, body: { task: view(await engine.cancel(m[1]!)) } })) },

    { method: "POST", path: `${T}/move`, fn: op("task.move", async (req, _c, m) => {
      const b = parse(TaskMove, req.body);
      if (!b || (!b.node && !b.agent)) return bad("body: { node?, agent? }（至少一个）");
      return { status: 200, body: { task: view(await engine.move(m[1]!, b)) } };
    }) },

    { method: "POST", path: "/api/v1/nodes/([A-Za-z0-9_-]{1,100})/worktrees/cleanup", fn: op("worktree.cleanup", async (req, c, m) => {
      const b = parse(WorktreeCleanupReq, req.body);
      if (!b) return bad("body: { path }");
      return { status: 200, body: { worktree: worktreeView(await engine.cleanupWorktree(m[1]!, b.path, `device:${c.device_id}`)) } };
    }) },
  ];
}
