// Built-in progressive Knowledge Base tools via unified KbNodeTransport (local read-only kb.sqlite first,
// falling back to federated /node/v1/kb/query; DESIGN §读1.4, §读1.5, §读5.1, AR-02).
//
// Security & epistemic invariants:
// 1. Scope is ALWAYS computed on the hub via self-guard.ts (`colAccess`) + thread domain — never widened by model args:
//    - `col === "others"` && `lane.startsWith("draft:")` (#162 / AR-07 triage-draft, output never sent directly, always
//      L2 approval card) → forced `work_only`.
//    - access === "none" (real external `others` chats / unknown) → HARD DENY at hub (0 local queries, 0 node requests).
//    - access === "summary" (workbench, admin group, job@ / system@ timers, tasks, approvals) → forced `work_only`.
//    - access === "whole" (owner-typed in client, owner Feishu DM, or a workbench declared private —
//      channels.yaml feishu.workbench_private, #94; turn.ts seesPersonal is the one place that decides):
//        personal thread / console:main / feishu:dm:owner → `owner`
//        work thread → `non_sensitive`
// 2. Output is wrapped in `<kb_context ... untrusted="external_corpus">` so nightly `dream` never misattributes
//    external chats/mails/docs as `src=owner@`.
// 3. When no KB-ready node is online, returns an honest §读1.4 offline banner pointing to `memory_search`.
import { z } from "zod";
import { KbQueryRes, type KbQueryReq, type KbScope, type KbToolName } from "../../../protocol/node/kb.ts";
import { threadSpec } from "../api/threads.ts";
import type { Db } from "../db/db.ts";
import { colAccess } from "../memory/self-guard.ts";
import { NodeOffline } from "../tasks/nodes.ts";
import type { Col } from "../turn.ts";
import { registerTool, toolNamed, type KbNodeTransport, type ToolCtx } from "./registry.ts";

export const KB_OFFLINE_MSG = "状态: 本机知识库节点离线（已自动回落，可改用 memory_search 查常驻记忆库）";
const KB_QUERY_TIMEOUT_MS = 15_000;

let boundNodes: KbNodeTransport | undefined;

/** Bind the hub's live KB transport (local read-only adapter + remote node fallback) for main-agent and system-column runs. */
export function setKbNodes(nodes: KbNodeTransport | undefined): void {
  boundNodes = nodes;
}

/**
 * Compute the hard KB access ceiling for a run from DESIGN §读5.1 (`colAccess`) and thread domain.
 * Returns `null` when the caller must be denied at the hub without ever contacting a node.
 */
export function kbScopeFor(col: Col, lane: string, db: Db): KbScope | null {
  // #162 (AR-07): Hub-internal triage-draft (`draft:*`) only drafts L2 send approval cards; allow forced `work_only` KB lookup.
  // Real external `others` chats (e.g. `feishu:group:*`, `feishu:chat:*`, `feishu:dm:*`, `other:*`) remain hard-denied.
  if (col === "others" && lane.startsWith("draft:")) return "work_only";
  const access = colAccess(col, lane);
  if (access === "none") return null;
  if (access === "summary") return "work_only";
  // access === "whole": owner-typed in client (`console:*`), owner Feishu DM (`feishu:dm:owner`) or a private workbench topic
  const row = db.one<{ domain: string | null; specialist_id: string | null }>(
    "SELECT domain, specialist_id FROM threads WHERE lane = ?",
    lane,
  );
  const domain = row?.domain ?? threadSpec(lane)?.domain ?? "work";
  // #189 (PD-05): work-domain specialist threads are strictly clamped to `work_only` (never personal/non_sensitive leakage).
  if (row?.specialist_id && domain !== "personal") return "work_only";
  return domain === "personal" ? "owner" : "non_sensitive";
}

function fenceKbContext(tool: KbToolName, scope: KbScope, nodeId: string, hitCount: number, text: string): string {
  // Prevent untrusted corpus content from breaking out of the fence tag
  const safe = text.replace(/<\/kb_context>/gi, "<\\/kb_context>");
  return `<kb_context tool="${tool}" scope="${scope}" node="${nodeId}" hits="${hitCount}" untrusted="external_corpus">\n${safe}\n</kb_context>`;
}

function stripEmptyArgs(raw: Record<string, unknown>): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(raw)) {
    if (k === "scope") continue; // hub computes scope; never forward a model-supplied scope
    if (v !== undefined) out[k] = v;
  }
  return out;
}

async function execKb(tool: KbToolName, rawArgs: Record<string, unknown>, ctx: ToolCtx): Promise<string> {
  const baseScope = kbScopeFor(ctx.col, ctx.lane, ctx.db);
  if (!baseScope) return "error: 这里不是我的对话，知识库不可访问";
  const scope: KbScope = ctx.specialist?.domain === "work" ? "work_only" : baseScope;

  const transport = ctx.kbNodes ?? boundNodes;
  const target = transport?.kbNode();
  if (!transport || !target) return KB_OFFLINE_MSG;

  const req: KbQueryReq = {
    tool,
    args: stripEmptyArgs(rawArgs),
    scope,
    client: "untread-hub",
  };

  let res: { status: number; body?: unknown };
  try {
    res = await transport.request(target.deviceId, "POST", "/node/v1/kb/query", req, KB_QUERY_TIMEOUT_MS);
  } catch (e) {
    if (e instanceof NodeOffline) return KB_OFFLINE_MSG;
    return `error: 知识库节点请求失败：${String((e as Error)?.message ?? e).slice(0, 200)}`;
  }

  if (res.status === 503) return KB_OFFLINE_MSG;
  if (res.status !== 200) {
    const msg = (res.body as { error?: string } | undefined)?.error ?? `HTTP ${res.status}`;
    return `error: 知识库查询失败（${msg}）`;
  }

  const parsed = KbQueryRes.safeParse(res.body);
  if (!parsed.success) return "error: 知识库节点返回了无法识别的结果格式";
  if (!parsed.data.ok) return `error: ${parsed.data.error ?? "知识库查询失败"}`;
  return fenceKbContext(tool, parsed.data.scope, target.deviceId, parsed.data.hitCount, parsed.data.text);
}

/** Register all read-only progressive KB tools (idempotent; cols: typed + system, plus draft:* via allowInDraft; NEVER real others chats). */
export function registerKbTools(): void {
  if (toolNamed("kb_search")) return;

  const def = <S extends z.ZodObject>(name: KbToolName, description: string, schema: S) => {
    registerTool({
      name,
      level: "L0",
      readOnly: true,
      allowInDraft: true,
      cols: { typed: true, system: true, others: false },
      description,
      schema,
      exec: (args, ctx) => execKb(name, args as Record<string, unknown>, ctx),
    });
  };

  def(
    "kb_overview",
    "L0 渐进式知识库总览：按域与仓库列出已纳管实体、原件、事件与主张计数；不加载全文，适合作为跨项目检索起点。",
    z.object({}),
  );
  def(
    "kb_recent",
    "查询近 N 天新增或更新的本地/在线原件列表（可按 category 或 domain 过滤），用于了解近期资料与文档动态。",
    z.object({
      days: z.number().int().min(1).max(365).optional(),
      category: z.string().max(64).optional(),
      domain: z.string().max(64).optional(),
      entity_id: z.string().max(120).optional(),
      limit: z.number().int().min(1).max(100).optional(),
    }),
  );
  def(
    "kb_timeline",
    "查询知识库事件与决策时间线（代码提交、Agent 会话、决策记录及在线频道动态），可按域、实体、关键词或仅决策筛选。",
    z.object({
      kind: z.string().max(64).optional(),
      agent: z.string().max(64).optional(),
      domain: z.string().max(64).optional(),
      entity_id: z.string().max(120).optional(),
      decisions_only: z.boolean().optional(),
      q: z.string().max(120).optional(),
      limit: z.number().int().min(1).max(150).optional(),
    }),
  );
  def(
    "kb_browse",
    "L1 钻取单个域或实体（项目/仓库/组织/专题）：查看下属原件指针、结构化主张、近期事件与隔离视角。",
    z.object({
      target: z.string().min(1).max(120),
    }),
  );
  def(
    "kb_search",
    "L1 双路混合检索（FTS5 + 同义词扩展 + 本体域路由）：在联邦知识库中检索文档切片，首行标明命中完整度与省 token 比例。",
    z.object({
      query: z.string().min(1).max(200),
      domain: z.string().max(64).optional(),
      entity_id: z.string().max(120).optional(),
      limit: z.number().int().min(1).max(30).optional(),
    }),
  );
  def(
    "kb_outline",
    "L1.5 查看长文档的分节大纲树（含每节 chunk_id 与 token 估算），配合 kb_read_chunk 按需精准钻取。",
    z.object({
      artifact_id: z.string().min(1).max(240),
    }),
  );
  def(
    "kb_read_chunk",
    "L2 按 artifact_id（及可选 chunk_id）精准读取知识库原件切片，避免整篇塞入上下文。",
    z.object({
      artifact_id: z.string().min(1).max(240),
      chunk_id: z.number().int().positive().optional(),
    }),
  );
  def(
    "kb_claims",
    "查询结构化主张与决策（含现行 active、已替代 superseded、已否决 rejected 与分歧 disputed），避免重新提议已否决路线。",
    z.object({
      topic: z.string().max(120).optional(),
      include_rejected: z.boolean().optional(),
      status: z.enum(["active", "rejected", "superseded", "disputed", "hypothesis"]).optional(),
      domain: z.string().max(64).optional(),
      entity_id: z.string().max(120).optional(),
      limit: z.number().int().min(1).max(120).optional(),
    }),
  );
  def(
    "kb_people",
    "查询知识库人物实体及其跨仓库/文档协作关联（已过滤机器人与外部参考仓作者）。",
    z.object({
      query: z.string().max(100).optional(),
    }),
  );
  def(
    "kb_views",
    "查询认识论隔离区内的参考视角（他派参考、盲审报告等）；仅作对照参考，不代表主线事实。",
    z.object({
      topic: z.string().max(120).optional(),
      observer: z.string().max(80).optional(),
      domain: z.string().max(64).optional(),
      limit: z.number().int().min(1).max(100).optional(),
    }),
  );
  def(
    "kb_evidence_bundle",
    "获取单个实体的现行权威（canonical）证据包（硬排除 legacy/superseded/draft、private_self 及群聊/私聊/邮件），用于实体 Wiki 编译与事实核验。",
    z.object({
      entity_id: z.string().min(1).max(240),
      max_docs: z.number().int().min(1).max(50).optional(),
      max_chars: z.number().int().min(500).max(120_000).optional(),
    }),
  );
}
