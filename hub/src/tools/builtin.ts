// The tools W1d brings: reply, memory_read, bash / read_file / write_file (through the local node), send (L2).
// W1e registers its own (memory_search, self_list, ledgers, …) through the same registerTool().
import { existsSync, readFileSync, statSync } from "node:fs";
import { isAbsolute, normalize, relative, resolve } from "node:path";
import { z } from "zod";
import { replyGated } from "../reply.ts";
import { registerTool, toolNamed, type ToolCtx } from "./registry.ts";
import { relToAgentHome } from "./guard.ts";
import { colAccess, isPrivatePath } from "../memory/self-guard.ts";
import { searchWiki } from "../memory/wiki.ts";
import { setEase } from "../push/queue.ts";
import { isPrivateWorkbench } from "../turn.ts";

// queueReply lives in reply.ts now (the others column needs the commitment check next to it)
export { queueReply } from "../reply.ts";
export { registerArtifactTools } from "../artifacts/widget.ts";

const MEMORY_MAX = 12_000;

export function registerBuiltinTools() {
  if (toolNamed("reply")) return;
  registerTool({
    name: "reply", level: "L1", readOnly: false,
    cols: { typed: true, system: true, others: "scoped" },
    description: "先发一句或分几条发给这一轮的来源。你的最终回答会自动发出；只有要先说一句再干活、或者要分条发时才用它。",
    schema: z.object({ text: z.string().min(1).max(8000) }),
    async exec({ text }, ctx) {
      // callTool already counted it; in someone else's conversation the commitment check decides (§底3.4)
      const r = await replyGated(ctx, text, false);
      ctx.replies++;
      return "sent" in r ? "已排进发件箱"
        : `这句要我先过目（${r.hits.join("；")}），已转审批 #${r.approval}；对方先收到一句固定的回复。别重发，也别说已经答应了。`;
    },
  });

  registerTool({
    name: "memory_read", level: "L0", readOnly: true,
    cols: { typed: true, system: true, others: "scoped" },
    description: "按相对 agent-home 的路径读一页记忆，比如 journal/2026-11-17.md。长的会截断，第一行说读到多少。",
    schema: z.object({ path: z.string().min(1), offset: z.number().int().nonnegative().optional() }),
    touches: ({ path }) => ({ read: [path] }),
    async exec({ path, offset }, ctx) {
      const rel = relToAgentHome(path, ctx.h.agentHome);
      const f = resolve(ctx.h.agentHome, rel);
      const inside = relative(ctx.h.agentHome, f);
      if (inside.startsWith("..") || isAbsolute(inside)) return "error: 只能读 agent-home 里的页";
      if (!existsSync(f) || !statSync(f).isFile()) return `error: 没有这一页：${rel}`;
      const text = readFileSync(f, "utf8"), from = offset ?? 0, part = text.slice(from, from + MEMORY_MAX);
      // R7: a cut is said on the first line, never silent
      const head = from + part.length < text.length || from > 0 ? `（读到 ${from + part.length} / 共 ${text.length} 字${from + part.length < text.length ? `，接着读用 offset=${from + part.length}` : ""}）\n` : "";
      return head + part;
    },
  });

  // Always-on FTS5 fallback over $SBOT_HOME/agent-home/ (§读1.4, §读1.5, §读5.1); works even when remote KB node is offline
  registerTool({
    name: "memory_search", level: "L0", readOnly: true,
    cols: { typed: true, system: true, others: "scoped" },
    description: "全文检索常驻记忆库（agent-home 下的页面，FTS5 索引），返回「路径:行号: 内容」并在首行标明命中完整度；即使远端本机知识库节点离线也始终可用。",
    schema: z.object({
      query: z.string().min(1).max(200),
      offset: z.number().int().min(0).optional(),
      pages: z.number().int().min(1).max(50).optional(),
    }),
    async exec({ query, offset, pages }, ctx) {
      const access = ctx.specialist?.domain === "work" ? "summary" : colAccess(ctx.col, ctx.lane);
      const who = access === "whole" ? "owner" : access === "summary" ? "work" : "other";
      const raw = searchWiki(query, who, { offset, pages, db: ctx.db, agentHome: ctx.h.agentHome });
      if (access === "whole") return raw;
      // Defense in depth (R1 §读5.1): non-whole turns and work-domain specialists never see private self/body/timeline hits
      return raw.split("\n")
        .filter((l, i) => i === 0 || !isPrivatePath(l.split(":")[0] ?? "", ctx.h.agentHome))
        .join("\n");
    },
  });

  /**
   * A path on the node, made absolute here so the guards judge exactly what the node will touch: absolute as given;
   * relative against `base`, else the node's default directory (its account's home or SBOT_NODE_CWD, from its hello).
   */
  const onNode = (ctx: ToolCtx, p: string, base?: string): string => {
    if (isAbsolute(p)) return normalize(p);
    const b = base ?? ctx.node?.defaultCwd();
    if (!b) throw new Error("本机节点没连上（或没报它的默认目录），相对路径定不了位；连上再试，或者写绝对路径");
    return resolve(b, p);
  };
  const cwdOf = (ctx: ToolCtx, cwd?: string) => onNode(ctx, cwd ?? ".");
  const needNode = (ctx: ToolCtx) => { if (!ctx.node?.connected()) throw new Error("本机节点没连上，bash 和读写文件暂时用不了"); return ctx.node; };

  registerTool({
    name: "bash", level: "L1", readOnly: false,
    cols: { typed: true, system: false, others: false },
    description: "在本机节点上以节点账号跑一条 bash 命令（bash -lc），返回退出码、stdout、stderr。不给 cwd 就在节点的默认目录（节点账号的 home）跑。不设时长；我说停会杀掉整个进程组。",
    schema: z.object({ cmd: z.string().min(1), cwd: z.string().optional() }),
    // the guard matches cmd and cwd together; only cmd is judged for being read-only (guard.ts)
    touches: ({ cmd, cwd }, ctx) => ({ cmd, cwd: cwdOf(ctx, cwd) }),
    async exec({ cmd, cwd }, ctx) {
      const r = await needNode(ctx).exec({ cmd, cwd: cwdOf(ctx, cwd) }, ctx.signal);
      return [`exit ${r.code ?? `signal ${r.signal}`}`, r.stdout && `stdout:\n${r.stdout}`, r.stderr && `stderr:\n${r.stderr}`].filter(Boolean).join("\n");
    },
  });

  registerTool({
    name: "read_file", level: "L0", readOnly: true,
    cols: { typed: true, system: false, others: false },
    description: "经本机节点读一个文件（UTF-8）。相对路径从节点的默认目录（节点账号的 home）算。长的分段读：offset、len 按字节。",
    schema: z.object({ path: z.string().min(1), offset: z.number().int().nonnegative().optional(), len: z.number().int().positive().max(1_000_000).optional() }),
    touches: ({ path }, ctx) => ({ read: [onNode(ctx, path)] }),
    async exec({ path, offset, len }, ctx) {
      const r = await needNode(ctx).readFile(onNode(ctx, path), { offset, len: len ?? 200_000 });
      const end = (offset ?? 0) + r.data.length;
      return (end < r.total || (offset ?? 0) > 0 ? `（读到第 ${end} 字节 / 共 ${r.total}）\n` : "") + r.data.toString("utf8");
    },
  });

  registerTool({
    name: "write_file", level: "L1", readOnly: false,
    cols: { typed: true, system: false, others: false },
    description: "经本机节点写一个文件（整份覆盖，append=true 时追加）。相对路径从节点的默认目录（节点账号的 home）算。",
    schema: z.object({ path: z.string().min(1), text: z.string(), append: z.boolean().optional() }),
    touches: ({ path }, ctx) => ({ write: [onNode(ctx, path)] }),
    async exec({ path, text, append }, ctx) {
      const abs = onNode(ctx, path);
      await needNode(ctx).writeFile(abs, Buffer.from(text, "utf8"), append);
      return `已写入 ${abs}（${Buffer.byteLength(text)} 字节）`;
    },
  });

  registerTool({
    name: "send", level: "L2", readOnly: false,
    cols: { typed: true, system: true, others: false },
    description: "以 bot 或我的身份给别人发一条消息。永远先进审批卡片，我点了才原样发出；工具立刻返回，不要等，也别说已经发了。",
    schema: z.object({
      channel: z.string().min(1), to: z.string().min(1).describe("渠道里的会话 id"),
      to_name: z.string().min(1).max(80).optional().describe("接收方的群名或人名（如「Huye」「王犇骏」），供审批卡展示"),
      text: z.string().min(1).max(8000),
      as: z.enum(["bot", "user"]).default("bot"), thread: z.string().optional(),
    }),
    approval: ({ channel, to, to_name, text, as, thread }) => ({
      kind: "send", title: to_name ? `发给 ${to_name}` : `发给 ${to}`, draft: text, channel, as_identity: as,
      target: { chat: to, to, ...(to_name ? { name: to_name } : {}), ...(thread ? { thread } : {}), surface: `${channel}:send` },
    }),
  });

  // §寸6: 省心 switches only in a turn I typed myself, in my own conversation (DM or console:main); never by itself
  registerTool({
    name: "ease_set", level: "L1", readOnly: false,
    cols: { typed: true, system: false, others: false },
    description: "切省心（on=true）或回常态（on=false）。只在我这一轮亲口说了（比如「这几天省心点」「回常态」）时用；省心只收窄推送，别的都不变。",
    schema: z.object({ on: z.boolean() }),
    async exec({ on }, ctx) {
      if (ctx.lane !== "console:main" && ctx.lane !== "feishu:dm:owner" && !isPrivateWorkbench(ctx.lane)) return "error: 省心只在我的私聊、主对话或只有我的工作台里切";
      const e = setEase(ctx.db, on, { actor: `run:${ctx.run_id}`, source: "chat" });
      return e.on ? `省心开了（第 ${e.day} 天）。只收窄推送；等我回的、审批、任务里程碑、我设的提醒、告警照推。` : "回常态了。";
    },
  });
}
