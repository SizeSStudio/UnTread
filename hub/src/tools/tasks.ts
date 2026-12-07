// Main-agent task orchestration tools (PD-04, #186, DESIGN §办1.2, §办1.3, §办3.3, §底3.1):
//   - task_start / task_steer / task_stop / task_cancel: `typed` ONLY (system & others hard-denied)
//   - task_list: read-only (`typed` + `system`, NEVER `others` or triage-draft)
//
// Security invariants:
// 1. Never widens worker default permission (`permission` stays omitted unless explicitly requested).
// 2. `task_steer` passes `refuseWaiting: false` so the main agent can NEVER refuse or answer a user's
//    pending permission/ask card (§办3.3, §办3.4).
// 3. `lens` profile tasks stay isolated from task_list and task_steer/stop/cancel; personal matters
//    are never bound from shared places or exposed to non-private turns (§读5.1).
import { z } from "zod";
import { TaskDep } from "../../../protocol/api/entities.ts";
import type { TaskPatchReq } from "../../../protocol/api/tasks.ts";
import { enabledSpecialists, specialistById } from "../config/load.ts";
import { resolveSpecialistInstructions } from "../config/specialists.ts";
import type { Db, Row } from "../db/db.ts";
import { extractTaskSummary, formatTaskDuration } from "../tasks/engine-finish.ts";
import { parseWatchState, type ExternalWatchSpec, type TaskWatchState } from "../tasks/watcher.ts";
import { canSeePersonalProject } from "../api/project-routes.ts";
import { privacyCol, seesPersonal, type TurnContext } from "../turn.ts";
import { redact } from "./redact.ts";
import { registerTool, toolNamed, type SpecialistRunMeta, type TaskNodeView, type TaskToolEngine, type ToolCtx } from "./registry.ts";

interface TaskToolEngineExt extends TaskToolEngine {
  start(o: Parameters<TaskToolEngine["start"]>[0] & {
    parent_id?: string;
    depends_on?: Array<{ task_id: string; require_done: boolean }>;
    base_branch?: string;
    room_id?: string;
  }): Row;
  patchTask?(id: string, patch: TaskPatchReq): Promise<Row>;
  setWatch?(id: string, spec: ExternalWatchSpec): Promise<TaskWatchState>;
  clearWatch?(id: string): void;
}

export interface TaskToolRuntime {
  tasks: TaskToolEngine;
  nodes?: TaskNodeView;
}

let boundRuntime: TaskToolRuntime | undefined;

/** Bind the hub's live TaskEngine + NodeRegistry for main-agent task_* tools. */
export function setTaskRuntime(rt: TaskToolRuntime | undefined): void {
  boundRuntime = rt;
}

const STATUS_ZH: Record<string, string> = {
  queued: "排队中",
  running: "运行中",
  waiting: "等待用户处理",
  waiting_node: "等待节点上线",
  interrupted: "已中断（待续）",
  done: "已完成",
  failed: "失败",
  cancelled: "已取消",
};

const OPEN_STATUSES = ["queued", "running", "waiting", "waiting_node", "interrupted"] as const;

function engineOf(ctx: ToolCtx): TaskToolEngineExt {
  const eng = ctx.tasks ?? boundRuntime?.tasks;
  if (!eng) throw new Error("任务引擎尚未就绪，暂时无法操作后台任务");
  return eng as TaskToolEngineExt;
}

function nodeLabelOf(db: Db, nodes: TaskNodeView | undefined, nodeId: string): string {
  if (nodes) {
    const label = nodes.name(nodeId);
    return nodeId === "local" ? `${label} (local)` : `${label} (${nodeId.slice(0, 8)})`;
  }
  if (nodeId === "local") return "本机 (local)";
  const dev = db.one<{ name: string }>("SELECT name FROM devices WHERE id = ?", nodeId);
  return dev?.name ? `${dev.name} (${nodeId.slice(0, 8)})` : nodeId.slice(0, 8);
}

function sanitizeOriginTurn(turn: TurnContext): TurnContext {
  return {
    channel: turn.channel,
    surface: turn.surface,
    ...(turn.lane ? { lane: turn.lane } : {}),
    ...(turn.chat ? { chat: turn.chat } : {}),
    ...(turn.thread ? { thread: turn.thread } : {}),
    ...(turn.msg_id ? { msg_id: turn.msg_id } : {}),
    ...(turn.device_id ? { device_id: turn.device_id } : {}),
  };
}

function assertNotLensTask(db: Db, taskId: string): void {
  if (db.kvGet(`task.profile:${taskId}`) === "lens") {
    throw new Error(`任务 ${taskId} 是镜头解读内部任务，不支持通过后台任务工具操作`);
  }
}

/** Register main-agent task_* orchestration tools (idempotent). */
export function registerTaskTools(): void {
  if (toolNamed("task_start")) return;

  registerTool({
    name: "task_start",
    level: "L1",
    readOnly: false,
    cols: { typed: true, system: false, others: false },
    description:
      "派发一个后台 Worker 任务去执行耗时工作（写/改代码、跑测试、深度调研、批处理、跨仓库/跨机或多线并行）。支持同一轮并行调用多次、指定 DAG 父子层级与前置依赖（parent_id / depends_on / base_branch）以及绑定作战室（room_id）；自动绑定当前对话为回告目标并继承关联事项，立刻返回 task_id 不阻塞主对话。",
    schema: z.object({
      goal: z.string().trim().min(1).max(20_000).describe("清晰的任务目标与验收标准"),
      context: z.string().max(100_000).optional().describe("完整背景上下文（讨论结论、约束、参考路径/文档、不做项）"),
      repo: z.string().max(1_000).optional().describe("目标节点上的代码仓库或工作目录绝对路径"),
      node: z.string().max(100).optional().describe("指定执行节点 ID（默认本机 local）"),
      agent: z.string().max(100).optional().describe("指定执行器（如 agy / claude / codex / pi；默认按配置自动选择）"),
      matter_id: z.number().int().positive().optional().describe("关联事项 ID（省略时自动继承当前对话绑定的 matter_id）"),
      project_id: z.string().trim().min(1).max(100).optional().describe("关联项目 ID（省略时自动继承当前对话绑定的 project_id 及项目默认工作目录/节点/执行器）"),
      permission: z.enum(["strict", "workspace-auto"]).optional().describe("可选任务权限策略；不填沿用节点默认策略，绝不主动放宽"),
      specialist: z.string().trim().min(1).max(64).optional().describe("可选：点将已启用的专项幕僚 ID（如 compliance-auditor），自动注入角色规范、只读约束、默认执行器与 MCP 白名单"),
      parent_id: z.string().trim().min(1).max(100).optional().describe("可选：父任务 ID（建立任务树层级，子任务自动继承父任务依赖）"),
      depends_on: z.array(TaskDep).max(50).optional().describe("可选：前置依赖列表 [{task_id, require_done}]；require_done=false 在上游进 in_review 时即可解锁"),
      base_branch: z.string().trim().min(1).max(200).optional().describe("可选：显式指定起始分支（省略且仅有单个同仓未完成 worktree 依赖时自动推导）"),
      room_id: z.string().trim().min(1).max(100).optional().describe("可选：绑定的作战室 ID（只读注入作战室决议并在完工时回告房间）"),
    }),
    async exec(args, ctx) {
      const engine = engineOf(ctx);
      const nodes = ctx.taskNodes ?? boundRuntime?.nodes;
      const canPersonal = seesPersonal(ctx.lane);

      let specMeta: SpecialistRunMeta | undefined;
      let finalContext = args.context;
      let chosenAgent = args.agent;
      let chosenPermission = args.permission;

      if (args.specialist) {
        const sp = specialistById(args.specialist);
        if (!sp || !sp.enabled) {
          const avail = enabledSpecialists().map((s) => `${s.id}（${s.name}）`).join("、");
          throw new Error(
            sp && !sp.enabled
              ? `专项幕僚「${sp.name} (${sp.id})」当前已停用；如需启用请在设置中编辑 specialists.yaml`
              : `没有找到专项幕僚「${args.specialist}」${avail ? `；当前已启用：${avail}` : "（当前尚未配置专项幕僚）"}`,
          );
        }
        if (sp.domain === "personal" && !canPersonal) {
          throw new Error(`当前是共享场所，不可点将私人域专项幕僚「${sp.name}」（§读5.1）`);
        }
        const resolved = resolveSpecialistInstructions(sp, ctx.h.agentHome);
        const bannerLines = [
          `# 专项幕僚身份：${sp.name}（${sp.id}）`,
          `- 职责：${sp.description}`,
          `- 作用域：${sp.domain === "personal" ? "私人域" : "工作域（严禁读取、修改或引用 self/、命盘与私生活信息）"}`,
          sp.readonly
            ? "- 权限硬约束（只读模式）：本次任务为严格只读审校/分析模式。严禁修改、新建或删除任何文件，严禁改仓库、提交或推送，严禁执行有副作用的写命令；仅做阅读、核查并输出结论。"
            : "- 权限约束：用户已显式允许该专项幕僚执行非只读操作；仍须严守密钥只写不读与对外发送走 L2 审批卡红线。",
          "",
          "## 专项规范与审校清单",
          resolved.text,
        ];
        const banner = bannerLines.join("\n");
        finalContext = args.context?.trim()
          ? `${banner}\n\n## 本次任务背景与要求\n${args.context.trim()}`
          : banner;
        if (!chosenAgent && sp.agent && sp.agent !== "auto") {
          chosenAgent = sp.agent;
        }
        // Security invariant: readonly specialist ALWAYS forces strict permission and never widens.
        if (sp.readonly) {
          chosenPermission = "strict";
        }
        specMeta = {
          id: sp.id,
          name: sp.name,
          domain: sp.domain,
          readonly: sp.readonly,
          mcp_servers: [...sp.mcp_servers],
        };
      }

      const allowPersonalMatter = canPersonal && specMeta?.domain !== "work";
      const allowPersonalProject = canSeePersonalProject(ctx.col, ctx.lane, specMeta?.domain);
      let matterId: number | undefined = args.matter_id;
      if (matterId !== undefined) {
        const m = ctx.db.one<{ id: number; domain: string | null }>("SELECT id, domain FROM matters WHERE id = ?", matterId);
        if (!m) throw new Error(`没有找到事项 #${matterId}`);
        if (m.domain === "personal" && !allowPersonalMatter) {
          throw new Error(
            specMeta?.domain === "work"
              ? `专项幕僚「${specMeta.name}」属于工作域，不可关联私人事项 #${matterId}（§读5.1）`
              : `当前是共享场所，不可将后台任务关联到私人事项 #${matterId}（§读5.1）`,
          );
        }
      } else {
        const th = ctx.db.one<{ matter_id: number | null }>("SELECT matter_id FROM threads WHERE lane = ?", ctx.lane);
        if (th?.matter_id != null) {
          const mid = Number(th.matter_id);
          if (Number.isFinite(mid) && mid > 0) {
            const m = ctx.db.one<{ domain: string | null }>("SELECT domain FROM matters WHERE id = ?", mid);
            if (m && (m.domain !== "personal" || allowPersonalMatter)) matterId = mid;
          }
        }
      }

      let projectId: string | undefined = args.project_id;
      let projectName: string | undefined;
      if (projectId !== undefined) {
        const prj = ctx.db.one<{ id: string; name: string; domain: string; status: string }>(
          "SELECT id, name, domain, status FROM projects WHERE id = ?",
          projectId,
        );
        if (!prj) throw new Error(`没有找到项目 ${projectId}`);
        if (prj.status === "archived") throw new Error(`项目「${prj.name}」已归档，不能派发新任务`);
        if (prj.domain === "personal" && !allowPersonalProject) {
          throw new Error(
            specMeta?.domain === "work"
              ? `专项幕僚「${specMeta.name}」属于工作域，不可关联私人项目「${prj.name}」（§读5.1）`
              : `当前是共享场所或飞书群，不可将后台任务关联到私人项目「${prj.name}」（§读5.1）`,
          );
        }
        projectName = prj.name;
      } else {
        const th = ctx.db.one<{ project_id: string | null }>("SELECT project_id FROM threads WHERE lane = ?", ctx.lane);
        if (th?.project_id) {
          const prj = ctx.db.one<{ id: string; name: string; domain: string; status: string }>(
            "SELECT id, name, domain, status FROM projects WHERE id = ?",
            th.project_id,
          );
          if (prj && prj.status === "active" && (prj.domain !== "personal" || allowPersonalProject)) {
            projectId = prj.id;
            projectName = prj.name;
          }
        }
      }

      const row = engine.start({
        goal: args.goal,
        ...(finalContext !== undefined ? { context: finalContext } : {}),
        ...(args.repo !== undefined ? { repo: args.repo } : {}),
        ...(args.node !== undefined ? { node: args.node } : {}),
        ...(chosenAgent !== undefined ? { agent: chosenAgent } : {}),
        ...(matterId !== undefined ? { matter_id: matterId } : {}),
        ...(projectId !== undefined ? { project_id: projectId } : {}),
        ...(chosenPermission !== undefined ? { permission: chosenPermission } : {}),
        ...(specMeta ? { specialist: specMeta } : {}),
        ...(args.parent_id !== undefined ? { parent_id: args.parent_id } : {}),
        ...(args.depends_on !== undefined ? { depends_on: args.depends_on } : {}),
        ...(args.base_branch !== undefined ? { base_branch: args.base_branch } : {}),
        ...(args.room_id !== undefined ? { room_id: args.room_id } : {}),
        origin_lane: ctx.lane,
        origin_turn: sanitizeOriginTurn(ctx.turn),
      });

      const id = String(row.id);
      const nodeId = String(row.node ?? nodes?.defaultNode() ?? "local");
      const nodeLabel = nodeLabelOf(ctx.db, nodes, nodeId);
      const agentLabel = row.agent ? String(row.agent) : "自动选择";
      const status = String(row.status ?? "queued");
      const nodeOnline = nodes ? nodes.online(nodeId) : undefined;
      const waitingDepsRaw = ctx.db.kvGet(`task.waiting_deps:${id}`);

      const lines = [
        `已派发后台任务 ${id}`,
        ...(specMeta
          ? [`- 专项幕僚：${specMeta.name} (${specMeta.id} · ${specMeta.readonly ? "只读" : "可写"} · ${specMeta.domain === "personal" ? "私人域" : "工作域"})`]
          : []),
        `- 状态：${STATUS_ZH[status] ?? status} (${status})${waitingDepsRaw ? `（等待前置依赖 ${waitingDepsRaw} 完成后自动启动）` : nodeOnline === false ? "（目标节点当前离线，上线后自动启动）" : ""}`,
        `- 节点 / 执行器：${nodeLabel} / ${agentLabel}`,
        ...(row.repo ? [`- 仓库目录：${String(row.repo)}`] : []),
        ...(row.parent_id ? [`- 父任务：${String(row.parent_id)}`] : []),
        ...(args.depends_on?.length ? [`- 前置依赖：${args.depends_on.map((d) => `${d.task_id}(${d.require_done ? "done" : "in_review"})`).join("、")}`] : []),
        ...(row.base_branch ? [`- 基线分支：${String(row.base_branch)}`] : []),
        ...(row.room_id ? [`- 作战室：${String(row.room_id)}`] : []),
        ...(row.project_id ? [`- 关联项目：${projectName ? `${projectName} (${String(row.project_id)})` : String(row.project_id)}`] : []),
        ...(row.matter_id != null ? [`- 关联事项：#${Number(row.matter_id)}`] : []),
        `- 回告会话：${ctx.lane}`,
        `任务已在后台异步启动，无需轮询等待；完工或失败会自动回告本对话，可立即回复用户并继续讨论。`,
      ];
      return lines.join("\n");
    },
  });

  registerTool({
    name: "task_list",
    level: "L0",
    readOnly: true,
    cols: { typed: true, system: true, others: false },
    description:
      "只读查询当前运行中、等待用户处理及近期完成的后台任务列表，返回任务 ID、状态、节点/执行器、耗时、待处理审批卡、关联 PR 链接与交付摘要。",
    schema: z.object({
      status: z
        .enum(["open", "running", "waiting", "queued", "waiting_node", "interrupted", "done", "failed", "cancelled", "all"])
        .optional()
        .describe("按状态筛选：open（仅进行中/等待中）、具体状态，或 all（默认，活跃任务优先 + 近期完成）"),
      limit: z.number().int().min(1).max(50).optional().describe("最多返回条数，默认 15"),
    }),
    async exec(args, ctx) {
      const nodes = ctx.taskNodes ?? boundRuntime?.nodes;
      const limit = args.limit ?? 15;
      const status = args.status ?? "all";
      const privateAllowed = privacyCol(ctx.col, ctx.lane) === "typed" && ctx.specialist?.domain !== "work";
      const privateProjectAllowed = canSeePersonalProject(ctx.col, ctx.lane, ctx.specialist?.domain);
      const now = Date.now();

      const where: string[] = [
        "NOT EXISTS (SELECT 1 FROM kv WHERE k = 'task.profile:' || tasks.id AND v = 'lens')",
      ];
      const params: (string | number)[] = [];

      if (!privateAllowed) {
        where.push(
          "(tasks.matter_id IS NULL OR NOT EXISTS (SELECT 1 FROM matters m WHERE m.id = tasks.matter_id AND m.domain = 'personal'))",
        );
      }
      if (!privateProjectAllowed) {
        where.push(
          "(tasks.project_id IS NULL OR NOT EXISTS (SELECT 1 FROM projects p WHERE p.id = tasks.project_id AND p.domain = 'personal'))",
        );
      }

      if (status === "open") {
        where.push(`tasks.status IN (${OPEN_STATUSES.map(() => "?").join(",")})`);
        params.push(...OPEN_STATUSES);
      } else if (status !== "all") {
        where.push("tasks.status = ?");
        params.push(status);
      }

      const rows = ctx.db.all<Row>(
        `SELECT * FROM tasks
          WHERE ${where.join(" AND ")}
          ORDER BY
            CASE tasks.status
              WHEN 'waiting' THEN 0
              WHEN 'interrupted' THEN 1
              WHEN 'running' THEN 2
              WHEN 'queued' THEN 3
              WHEN 'waiting_node' THEN 4
              ELSE 5
            END,
            COALESCE(tasks.ended, tasks.started, tasks.ts) DESC
          LIMIT ?`,
        ...params,
        limit,
      );

      if (!rows.length) {
        return status === "open" ? "当前没有进行中或待处理的后台任务。" : `没有符合条件（status=${status}）的后台任务。`;
      }

      const blocks = rows.map((r) => {
        const id = String(r.id);
        const st = String(r.status);
        const nodeId = String(r.node ?? "local");
        const nodeLabel = nodeLabelOf(ctx.db, nodes, nodeId);
        const agentLabel = r.agent ? String(r.agent) : "自动";
        const baseTs = r.started != null ? Number(r.started) : Number(r.ts);
        const endTs = r.ended != null ? Number(r.ended) : now;
        const elapsed = formatTaskDuration(Math.max(0, endTs - baseTs));
        const goal = redact(String(r.goal ?? "")).replace(/\s+/g, " ").slice(0, 160);

        const lines: string[] = [
          `- **${id}** [${STATUS_ZH[st] ?? st} (${st})] · ${nodeLabel} / ${agentLabel} · 耗时 ${elapsed}`,
          `  目标：${goal}`,
        ];
        if (r.repo) lines.push(`  仓库：${redact(String(r.repo))}`);
        if (r.project_id) lines.push(`  项目：${String(r.project_id)}`);
        if (r.matter_id != null) lines.push(`  事项：#${Number(r.matter_id)}`);
        if (r.parent_id) lines.push(`  父任务：${String(r.parent_id)}`);
        const deps = ctx.db.all<{ depends_on_task_id: string; require_done: number }>(
          "SELECT depends_on_task_id, require_done FROM task_deps WHERE task_id = ? ORDER BY created_at ASC",
          id,
        );
        if (deps.length) {
          lines.push(`  前置依赖：${deps.map((d) => `${d.depends_on_task_id}(${d.require_done ? "done" : "in_review"})`).join("、")}`);
        }
        if (r.review_state && r.review_state !== "none") lines.push(`  评审状态：${String(r.review_state)}`);
        if (r.room_id) lines.push(`  作战室：${String(r.room_id)}`);
        const watch = parseWatchState(r.watch_json);
        if (watch?.active) {
          const stLabel = watch.spec.states[watch.current_state]?.label ?? watch.current_state;
          lines.push(`  外部监听：${watch.spec.kind} · ${stLabel} (${watch.current_state})`);
        }

        if (st === "waiting") {
          const card = ctx.db.one<{ id: number; kind: string; title: string | null }>(
            "SELECT id, kind, title FROM approvals WHERE task_id = ? AND attempt = ? AND status = 'pending' AND kind IN ('glance','ask') ORDER BY id LIMIT 1",
            id,
            Number(r.attempt ?? 0),
          );
          if (card) {
            const cardType = card.kind === "ask" ? "提问卡" : "权限卡";
            lines.push(`  待用户处理：${cardType} #${card.id}${card.title ? `「${redact(card.title).slice(0, 80)}」` : ""}`);
          }
        }

        const { summary, prs } = extractTaskSummary(ctx.db, ctx.h.blobs, r);
        if (prs.length) {
          lines.push(`  PR：${prs.map((p) => `${p.number != null ? `#${p.number} ` : ""}${p.url} (${p.state}${p.ci ? ` / CI:${p.ci}` : ""})`).join("；")}`);
        }
        if (st === "done" || st === "failed") {
          const shortSummary = summary.replace(/\s+/g, " ").slice(0, 260);
          lines.push(`  ${st === "failed" ? "错误" : "摘要"}：${shortSummary}`);
        }
        return lines.join("\n");
      });

      return `共 ${rows.length} 个后台任务（筛选：${status}）：\n${blocks.join("\n")}`;
    },
  });

  registerTool({
    name: "task_steer",
    level: "L1",
    readOnly: false,
    cols: { typed: true, system: false, others: false },
    description:
      "向指定后台任务补充指令或调整方向（复用 TaskEngine.steer）。若任务正在等待用户处理权限或提问卡，不会代答或拒掉卡片，而是排队等用户处理完卡片后生效。",
    schema: z.object({
      task_id: z.string().trim().min(1).max(40).describe("任务 ID，如 t12"),
      message: z.string().trim().min(1).max(20_000).describe("要传达给该后台任务的新要求或补充信息"),
    }),
    async exec({ task_id, message }, ctx) {
      const engine = engineOf(ctx);
      assertNotLensTask(ctx.db, task_id);

      const before = ctx.db.one<{ status: string; attempt: number }>("SELECT status, attempt FROM tasks WHERE id = ?", task_id);
      const pendingCard = before?.status === "waiting"
        ? ctx.db.one<{ id: number; kind: string }>(
            "SELECT id, kind FROM approvals WHERE task_id = ? AND attempt = ? AND status = 'pending' AND kind IN ('glance','ask') ORDER BY id LIMIT 1",
            task_id,
            Number(before.attempt ?? 0),
          )
        : undefined;

      const msgId = `agent:${ctx.run_id}:${ctx.call_id ?? Date.now().toString(36)}:${Math.random().toString(36).slice(2, 6)}`;
      const res = await engine.steer(task_id, message, {
        source: `agent:${ctx.run_id}`,
        msg_id: msgId,
        refuseWaiting: false,
      });

      if (pendingCard) {
        const label = pendingCard.kind === "ask" ? "提问卡" : "权限卡";
        return `任务 ${task_id} 当前正等待用户亲自处理${label} #${pendingCard.id}（主 Agent 不可代答或拒掉卡片）。你的补充指令已排队，待用户处理完卡片后会自动带入下一轮。`;
      }
      if (res.applied) {
        return `已将补充指令实时插话送入任务 ${task_id} 当前运行轮次。`;
      }
      return `已将补充指令排入任务 ${task_id} 的下一轮队列（待当前轮次结束或唤醒后执行）。`;
    },
  });

  registerTool({
    name: "task_stop",
    level: "L1",
    readOnly: false,
    cols: { typed: true, system: false, others: false },
    description: "停下指定后台任务当前正在运行的这一轮（复用 TaskEngine.stopTurn），任务本身和会话保留，后续仍可继续补充指令。",
    schema: z.object({
      task_id: z.string().trim().min(1).max(40).describe("任务 ID，如 t12"),
    }),
    async exec({ task_id }, ctx) {
      const engine = engineOf(ctx);
      assertNotLensTask(ctx.db, task_id);
      const row = await engine.stopTurn(task_id);
      const st = String(row.status);
      return `已停止任务 ${task_id} 当前轮次（当前状态：${STATUS_ZH[st] ?? st} (${st})）。任务会话已保留，需要时可继续用 task_steer 接着推进。`;
    },
  });

  registerTool({
    name: "task_cancel",
    level: "L1",
    readOnly: false,
    cols: { typed: true, system: false, others: false },
    description: "彻底取消指定后台任务（复用 TaskEngine.cancel），清空未处理输入并标记关联 worktree 为可清理（仍需用户手动确认删除）。",
    schema: z.object({
      task_id: z.string().trim().min(1).max(40).describe("任务 ID，如 t12"),
    }),
    async exec({ task_id }, ctx) {
      const engine = engineOf(ctx);
      assertNotLensTask(ctx.db, task_id);
      await engine.cancel(task_id);
      return `已取消任务 ${task_id}。如该任务创建了独立 worktree，已标记为可清理（需用户确认后手动清理）。`;
    },
  });

  registerTool({
    name: "task_patch",
    level: "L1",
    readOnly: false,
    cols: { typed: true, system: false, others: false },
    description:
      "更新后台任务的状态、评审态（in_review / approved / changes_requested）、DAG 父任务与前置依赖（自动做循环检测），或附加评审备注（默认不唤醒执行器；请求返工或显式 wake_worker=true 时唤醒）。",
    schema: z.object({
      task_id: z.string().trim().min(1).max(40).describe("任务 ID，如 t12"),
      status: z.enum(["queued", "running", "waiting", "waiting_node", "interrupted", "done", "failed", "cancelled"]).optional(),
      review_state: z.enum(["none", "in_review", "changes_requested", "approved"]).nullable().optional(),
      parent_id: z.string().max(100).nullable().optional(),
      depends_on: z.array(TaskDep).max(50).optional(),
      base_branch: z.string().max(200).nullable().optional(),
      room_id: z.string().max(100).nullable().optional(),
      project_id: z.string().trim().min(1).max(100).nullable().optional(),
      comment: z.string().trim().min(1).max(20_000).optional().describe("评审意见或补充备注"),
      wake_worker: z.boolean().optional().describe("是否唤醒 Worker 执行；仅留备注时默认 false，changes_requested 时默认 true"),
    }),
    async exec(args, ctx) {
      const engine = engineOf(ctx);
      assertNotLensTask(ctx.db, args.task_id);
      if (args.project_id) {
        const prj = ctx.db.one<{ name: string; domain: string }>("SELECT name, domain FROM projects WHERE id = ?", args.project_id);
        if (prj?.domain === "personal" && !canSeePersonalProject(ctx.col, ctx.lane, ctx.specialist?.domain)) {
          throw new Error(`当前是共享场所或飞书群，不可将后台任务关联到私人项目「${prj.name}」（§读5.1）`);
        }
      }
      if (typeof engine.patchTask !== "function") {
        throw new Error("当前任务引擎不支持 task_patch");
      }
      const { task_id, ...patch } = args;
      const row = await engine.patchTask(task_id, patch);
      const st = String(row.status);
      const rev = row.review_state ? ` · review=${String(row.review_state)}` : "";
      return `已更新任务 ${task_id}（状态：${STATUS_ZH[st] ?? st} (${st})${rev}）。`;
    },
  });
}
