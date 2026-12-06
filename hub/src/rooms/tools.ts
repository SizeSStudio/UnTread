// Multi-Agent War Room tools (`room_mention`, `room_decision`, `room_escalate`) ready to wire into Hub tool registry.
// Strictly work-domain (§读5.1): never exposes personal/self data, never auto-adds strangers, enforces WAKE_BUDGET.
import { z } from "zod";
import { registerTool, toolNamed, type ToolCtx } from "../tools/registry.ts";
import type { RoomService } from "./service.ts";

export const ROOM_TOOL_NAMES = ["room_mention", "room_decision", "room_escalate"] as const;

let boundRoomService: RoomService | undefined;

/** Bind the live Hub RoomService for room_* tools (mirrors `setTaskRuntime`). */
export function setRoomRuntime(service: RoomService | undefined): void {
  boundRoomService = service;
}

function serviceOf(): RoomService {
  if (!boundRoomService) {
    throw new Error("作战室服务尚未就绪，暂时无法调用作战室工具");
  }
  return boundRoomService;
}

function inferRoomId(explicit: string | undefined, ctx: ToolCtx): string {
  if (explicit && explicit.trim()) return explicit.trim();
  if (ctx.lane.startsWith("room:")) {
    const rest = ctx.lane.slice(5).split(":")[0]?.trim();
    if (rest) return rest;
  }
  throw new Error("请提供 room_id（当前不在作战室会话中）");
}

function inferAgentId(explicit: string | undefined, ctx: ToolCtx): string {
  if (explicit && explicit.trim()) return explicit.trim();
  if (ctx.specialist?.id) return `specialist:${ctx.specialist.id}`;
  return "main";
}

/** Register War Room collaboration tools (`room_mention`, `room_decision`, `room_escalate`). Idempotent. */
export function registerRoomTools(): void {
  if (toolNamed("room_mention")) return;

  registerTool({
    name: "room_mention",
    level: "L1",
    readOnly: false,
    cols: { typed: true, system: true, others: false },
    description:
      "在多人协同作战室（War Room）中向其他在场成员发消息并唤醒他们处理（受房间 WAKE_BUDGET 防循环预算保护，绝不自动拉陌生人入房，也不唤醒自己）。",
    schema: z.object({
      room_id: z.string().trim().min(1).max(100).optional().describe("作战室 ID（如 rm_1）；在 room:<id> 会话中可省略"),
      targets: z.array(z.string().trim().min(1).max(100)).min(1).max(20).describe("要唤醒的成员 agent_id 或显示名称列表"),
      message: z.string().trim().min(1).max(20_000).describe("要传达给目标成员的具体问题、分工或交付信息"),
      from_agent_id: z.string().trim().min(1).max(100).optional().describe("发言者 agent_id（默认自动推导为当前主体/幕僚）"),
    }),
    async exec(args, ctx) {
      const svc = serviceOf();
      const roomId = inferRoomId(args.room_id, ctx);
      const fromAgentId = inferAgentId(args.from_agent_id, ctx);
      const res = svc.mention({
        roomId,
        fromAgentId,
        targets: args.targets,
        text: args.message,
      });
      if (!res.ok) throw new Error(res.text);
      return res.text;
    },
  });

  registerTool({
    name: "room_decision",
    level: "L1",
    readOnly: false,
    cols: { typed: true, system: true, others: false },
    description:
      "在作战室时间线中记录一条正式决议（kind='decision'），供后续成员增量简报与关联后台任务自动继承（不消耗成员唤醒预算）。",
    schema: z.object({
      room_id: z.string().trim().min(1).max(100).optional().describe("作战室 ID（如 rm_1）；在 room:<id> 会话中可省略"),
      decision: z.string().trim().min(1).max(20_000).describe("明确达成的结论或方案决定"),
      title: z.string().trim().max(200).optional().describe("可选决议短标题"),
      rationale: z.string().max(10_000).optional().describe("可选依据或取舍说明"),
      author_id: z.string().trim().min(1).max(100).optional().describe("记录人 agent_id"),
      author_label: z.string().trim().min(1).max(120).optional().describe("记录人显示名称"),
    }),
    async exec(args, ctx) {
      const svc = serviceOf();
      const roomId = inferRoomId(args.room_id, ctx);
      const authorId = inferAgentId(args.author_id, ctx);
      const bodyParts = [
        args.title ? `**${args.title}**：${args.decision}` : args.decision,
        ...(args.rationale?.trim() ? [`依据：${args.rationale.trim()}`] : []),
      ];
      const msg = svc.recordDecision(
        roomId,
        {
          author_id: authorId,
          ...(args.author_label ? { author_label: args.author_label } : {}),
        },
        bodyParts.join("\n"),
        {
          ...(args.title ? { title: args.title } : {}),
          ...(args.rationale ? { rationale: args.rationale } : {}),
        },
      );
      return `已记录作战室决议 #${msg.seq}（${msg.id}）：${msg.text.slice(0, 200)}`;
    },
  });

  registerTool({
    name: "room_escalate",
    level: "L1",
    readOnly: false,
    cols: { typed: true, system: true, others: false },
    description:
      "当作战室内出现卡点、意见分歧、越权风险或唤醒预算耗尽时，向用户（Owner）升级汇报并请求裁决（写入升级记录，不触发智能体间循环唤醒）。",
    schema: z.object({
      room_id: z.string().trim().min(1).max(100).optional().describe("作战室 ID（如 rm_1）；在 room:<id> 会话中可省略"),
      summary: z.string().trim().min(1).max(20_000).describe("需要用户拍板或介入的问题摘要与建议选项"),
      reason: z.string().max(5_000).optional().describe("触发升级的具体原因（如分歧点/阻塞依赖/预算耗尽）"),
      urgency: z.enum(["normal", "high"]).optional().describe("紧急程度：normal（默认）或 high"),
      task_id: z.string().trim().min(1).max(100).optional().describe("可选关联任务 ID"),
      from_agent_id: z.string().trim().min(1).max(100).optional().describe("汇报者 agent_id"),
    }),
    async exec(args, ctx) {
      const svc = serviceOf();
      const roomId = inferRoomId(args.room_id, ctx);
      const fromAgentId = inferAgentId(args.from_agent_id, ctx);
      const msg = svc.escalate(roomId, fromAgentId, args.summary, {
        ...(args.reason ? { reason: args.reason } : {}),
        ...(args.urgency ? { urgency: args.urgency } : {}),
        ...(args.task_id ? { task_id: args.task_id } : {}),
      });
      return `已向作战室用户提交升级请示 #${msg.seq}（${msg.id}），等待用户回复裁决。`;
    },
  });
}
