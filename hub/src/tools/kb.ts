// Built-in progressive Knowledge Base 6-tool family (`kb_brief`, `kb_search`, `kb_doc`, `kb_curate`, `kb_timeline`,
// `kb_views`) plus legacy aliases (`kb_overview`, `kb_recent`, `kb_browse`, `kb_outline`, `kb_read_chunk`, `kb_claims`,
// `kb_people`, `kb_evidence_bundle`) via unified KbNodeTransport (DESIGN §读1.4, §读1.5, §读5.1, Rev 3 §3.2).
//
// Security & epistemic invariants:
// 1. Scope is ALWAYS computed on the hub via self-guard.ts (`colAccess`) + thread domain — never widened by model args:
//    - `col === "others"` && `lane.startsWith("draft:")` (#162 / AR-07 triage-draft, output never sent directly, always
//      L2 approval card) → forced `work_only` (read-only tools only; NEVER `kb_curate`).
//    - access === "none" (real external `others` chats / unknown) → HARD DENY at hub (0 local queries, 0 node requests).
//    - access === "summary" (workbench, admin group, job@ / system@ timers, tasks, approvals) → forced `work_only`.
//    - access === "whole" (owner-typed in client, owner Feishu DM, or a workbench declared private —
//      channels.yaml feishu.workbench_private, #94; turn.ts seesPersonal is the one place that decides):
//        personal thread / console:main / feishu:dm:owner → `owner`
//        work thread → `non_sensitive`
// 2. Output is wrapped in `<kb_context ... untrusted="external_corpus">` (and `<wiki_pinned authority="owner">` for
//    Zone A in `kb_brief`) so nightly `dream` never misattributes external corpus text as `src=owner@`.
// 3. `kb_curate` hard permission matrix: HARD DENY `col !== "typed"`, `ctx.specialist?.readonly`, War Rooms (`room:*`),
//    and `self/`/`USER.md`/`MEMORY.md`/`VOICE.md`; `studies/*` requires owner DM or personal thread + non-work specialist.
// 4. When no KB-ready node is online, returns an honest §读1.4 offline banner pointing to `memory_search`.
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { z } from "zod";
import { KbQueryRes, type KbQueryReq, type KbScope, type KbToolName } from "../../../protocol/node/kb.ts";
import { threadSpec } from "../api/threads.ts";
import type { Db } from "../db/db.ts";
import {
  LocalKbRecoveryNeeded,
  LocalKbUnavailable,
  type LocalKbTransport,
} from "../kb/local-transport.ts";
import { colAccess } from "../memory/self-guard.ts";
import {
  curateEntityZoneA,
  isForbiddenWikiPath,
  loadKbEntityById,
  parseWikiPage,
  resolveWikiTarget,
  WikiForbiddenTargetError,
  WikiInvalidContentError,
  WIKI_ZONE_A_MAX_CHARS,
} from "../memory/wiki-compiler.ts";
import { NodeOffline } from "../tasks/nodes.ts";
import { seesPersonal, type Col } from "../turn.ts";
import { registerTool, toolNamed, type KbNodeTransport, type ToolCtx } from "./registry.ts";

export const KB_OFFLINE_MSG = "状态: 本机知识库节点离线（已自动回落，可改用 memory_search 查常驻记忆库）";
const KB_QUERY_TIMEOUT_MS = 15_000;

let boundNodes: KbNodeTransport | undefined;

/** Bind the hub's live KB transport (local read-only adapter + remote node fallback) for main-agent and system-column runs. */
export function setKbNodes(nodes: KbNodeTransport | undefined): void {
  boundNodes = nodes;
}

function asLocalKbTransport(kbNodes?: KbNodeTransport): LocalKbTransport | undefined {
  if (!kbNodes) return undefined;
  const cand = kbNodes as Partial<LocalKbTransport>;
  if (typeof cand.withLocalDb === "function" && typeof cand.loadedConfig === "function") {
    return cand as LocalKbTransport;
  }
  return undefined;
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

function escAttr(raw: string): string {
  return String(raw).replace(/["\r\n<>]/g, (c) => (c === "\"" ? "&quot;" : " "));
}

function fenceKbContext(tool: string, scope: KbScope, nodeId: string, hitCount: number, text: string): string {
  // Prevent untrusted corpus content from breaking out of the fence tag
  const safe = text.replace(/<\/kb_context>/gi, "<\\/kb_context>");
  return `<kb_context tool="${escAttr(tool)}" scope="${escAttr(scope)}" node="${escAttr(nodeId)}" hits="${hitCount}" untrusted="external_corpus">\n${safe}\n</kb_context>`;
}

function fenceWikiPinned(entityId: string, path: string, zoneA: string): string {
  const safe = zoneA.replace(/<\/wiki_pinned>/gi, "<\\/wiki_pinned>");
  return `<wiki_pinned authority="owner" entity_id="${escAttr(entityId)}" path="${escAttr(path)}">\n${safe}\n</wiki_pinned>`;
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

/** Check whether the caller's turn may access/curate owner-only `studies/*` pages. */
function canAccessOwnerStudies(ctx: ToolCtx): boolean {
  if (ctx.col !== "typed") return false;
  if (ctx.lane.startsWith("room:")) return false;
  if (ctx.specialist?.domain === "work") return false;
  if (!seesPersonal(ctx.lane)) return false;
  const row = ctx.db.one<{ domain: string | null }>("SELECT domain FROM threads WHERE lane = ?", ctx.lane);
  const threadDomain = row?.domain ?? threadSpec(ctx.lane)?.domain ?? "work";
  return ctx.lane === "feishu:dm:owner" || threadDomain === "personal";
}

async function execKbBrief(
  args: {
    entity_id?: string;
    target?: string;
    include_legacy?: boolean;
    include_superseded?: boolean;
    include_drafts?: boolean;
  },
  ctx: ToolCtx,
): Promise<string> {
  const baseScope = kbScopeFor(ctx.col, ctx.lane, ctx.db);
  if (!baseScope) return "error: 这里不是我的对话，知识库不可访问";
  const scope: KbScope = ctx.specialist?.domain === "work" ? "work_only" : baseScope;

  const lookupKey = (args.entity_id ?? args.target ?? "").trim();
  const lifecycleFlags = {
    ...(args.include_legacy !== undefined ? { include_legacy: args.include_legacy } : {}),
    ...(args.include_superseded !== undefined ? { include_superseded: args.include_superseded } : {}),
    ...(args.include_drafts !== undefined ? { include_drafts: args.include_drafts } : {}),
  };

  if (!lookupKey) {
    return execKb("kb_overview", lifecycleFlags, ctx);
  }

  const transport = ctx.kbNodes ?? boundNodes;
  const localKb = asLocalKbTransport(transport);

  if (localKb) {
    let matched: ReturnType<typeof loadKbEntityById> | undefined;
    try {
      matched = localKb.withLocalDb((kbDb) => {
        const exact = loadKbEntityById(kbDb, lookupKey);
        if (exact) return exact;
        const byName = kbDb
          .prepare("SELECT id FROM entities WHERE LOWER(name) = LOWER(?) LIMIT 1")
          .get(lookupKey) as { id?: string } | undefined;
        return byName?.id ? loadKbEntityById(kbDb, byName.id) : null;
      });
    } catch {
      // Fall back to execKb("kb_browse", ...) which handles remote fallback or KB_OFFLINE_MSG cleanly
      matched = undefined;
    }

    if (matched) {
      const targetRes = resolveWikiTarget(matched);
      if (targetRes.ok) {
        const { target } = targetRes;
        if (target.visibility === "owner" && !canAccessOwnerStudies(ctx)) {
          return "error: 当前会话无权读取个人研习简报（studies/），请切到本人私聊或个人线程";
        }
        const abs = join(ctx.h.agentHome, target.path);
        if (existsSync(abs)) {
          let parsed: ReturnType<typeof parseWikiPage> | undefined;
          try {
            parsed = parseWikiPage(readFileSync(abs, "utf8"));
          } catch {
            parsed = undefined;
          }
          if (parsed) {
            const parts: string[] = [];
            if (parsed.zoneA.trim()) {
              parts.push(fenceWikiPinned(matched.id, target.path, parsed.zoneA.trim()));
            }
            const zoneBBody = [
              `# ${matched.name} (\`${matched.id}\` · ${target.path})`,
              `- 现行权威文档：${matched.canonical_doc_count} 篇${parsed.frontmatter.compiled_at ? ` · 最近编译：${parsed.frontmatter.compiled_at}` : ""}`,
              "",
              parsed.zoneB.trim() || "（尚未生成自动编译简报，可用 kb_search 或 kb_doc 查阅原件）",
            ].join("\n");
            parts.push(fenceKbContext("kb_brief", scope, "local", matched.canonical_doc_count, zoneBBody));

            if (args.include_legacy || args.include_superseded || args.include_drafts) {
              parts.push(await execKb("kb_browse", { target: matched.id, ...lifecycleFlags }, ctx));
            }
            return parts.join("\n\n");
          }
        }
      }
    }
  }

  return execKb("kb_browse", { target: lookupKey, ...lifecycleFlags }, ctx);
}

async function execKbCurate(
  args: { entity_id: string; content: string; mode?: "append" | "replace"; reason?: string },
  ctx: ToolCtx,
): Promise<string> {
  // Hard Permission Matrix (Rev 3 §3.2 #3)
  if (ctx.col !== "typed") {
    return "error: kb_curate 仅限用户本人亲手发起的对话调用（定时任务、系统事件与他人会话禁止调用）";
  }
  if (ctx.specialist?.readonly) {
    return `error: 专项幕僚「${ctx.specialist.name}」处于只读模式，禁止调用 kb_curate`;
  }
  if (ctx.lane.startsWith("room:")) {
    return "error: 作战室（room:*）内禁止调用 kb_curate 写入实体 Wiki 人工定论";
  }
  const rawEntityId = args.entity_id.trim();
  if (!rawEntityId || isForbiddenWikiPath(rawEntityId)) {
    return "error: 禁止通过 kb_curate 写入受保护路径（self/、USER.md、MEMORY.md、VOICE.md）";
  }

  const transport = ctx.kbNodes ?? boundNodes;
  const localKb = asLocalKbTransport(transport);
  if (!localKb) return KB_OFFLINE_MSG;

  let ent: ReturnType<typeof loadKbEntityById> | undefined;
  try {
    ent = localKb.withLocalDb((kbDb) => loadKbEntityById(kbDb, rawEntityId));
  } catch (err) {
    if (err instanceof LocalKbRecoveryNeeded) return `error: ${err.message}`;
    if (err instanceof LocalKbUnavailable) return KB_OFFLINE_MSG;
    return `error: 知识库读取失败：${String((err as Error)?.message ?? err).slice(0, 200)}`;
  }
  if (ent === undefined) return KB_OFFLINE_MSG;
  if (ent === null) return `error: 未找到目标实体：${rawEntityId}`;

  const targetRes = resolveWikiTarget(ent);
  if (!targetRes.ok) return `error: ${targetRes.reason}`;
  const { target } = targetRes;

  if (isForbiddenWikiPath(target.path)) {
    return "error: 禁止通过 kb_curate 写入受保护路径";
  }

  if (target.path.startsWith("studies/") || target.visibility === "owner") {
    if (!canAccessOwnerStudies(ctx)) {
      return "error: studies/* 仅限本人在私聊（feishu:dm:owner）或个人会话中且非工作专项幕僚时调用 kb_curate";
    }
  }

  try {
    const saved = await curateEntityZoneA({
      db: ctx.db,
      agentHome: ctx.h.agentHome,
      entity: {
        id: ent.id,
        kind: ent.kind,
        domain: ent.domain,
        name: ent.name,
        summary: ent.summary,
      },
      zoneA: args.content,
      mode: args.mode ?? "append",
      reason: args.reason,
      actor: ctx.src,
    });
    return `已更新实体「${ent.name}」的人工定论区（Zone A）：${saved.path}${saved.commit_sha ? `（commit ${saved.commit_sha.slice(0, 7)}，可随时回滚）` : ""}`;
  } catch (err) {
    if (err instanceof WikiForbiddenTargetError || err instanceof WikiInvalidContentError) {
      return `error: ${err.message}`;
    }
    return `error: 写入实体人工定论失败：${String((err as Error)?.message ?? err).slice(0, 200)}`;
  }
}

const lifecycleSchemaFields = {
  include_legacy: z.boolean().optional(),
  include_superseded: z.boolean().optional(),
  include_drafts: z.boolean().optional(),
};

/** Register the Hub 6-tool family (`kb_brief`, `kb_search`, `kb_doc`, `kb_curate`, `kb_timeline`, `kb_views`) + legacy aliases (idempotent). */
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

  // ── Hub 6-Tool Primary Family ──

  registerTool({
    name: "kb_brief",
    level: "L0",
    readOnly: true,
    allowInDraft: true,
    cols: { typed: true, system: true, others: false },
    description: "优先读取实体的 Layer 1 活简报（Zone A 人工定论 + Zone B 现行权威态势，双围栏输出）；未传 entity_id/target 时返回全库总览，未编译时自动回落至现行文档浏览。",
    schema: z.object({
      entity_id: z.string().min(1).max(240).optional(),
      target: z.string().min(1).max(240).optional(),
      ...lifecycleSchemaFields,
    }),
    exec: (args, ctx) => execKbBrief(args, ctx),
  });

  def(
    "kb_search",
    "L1 双路混合检索（FTS5 + 同义词扩展 + 本体域路由）：默认硬排除 legacy/superseded/draft，在联邦知识库中检索现行权威切片，首行标明命中完整度与省 token 比例。",
    z.object({
      query: z.string().min(1).max(200),
      domain: z.string().max(64).optional(),
      entity_id: z.string().max(120).optional(),
      limit: z.number().int().min(1).max(30).optional(),
      ...lifecycleSchemaFields,
    }),
  );

  registerTool({
    name: "kb_doc",
    level: "L0",
    readOnly: true,
    allowInDraft: true,
    cols: { typed: true, system: true, others: false },
    description: "渐进式文档阅读器：默认返回长文档分节大纲树（mode=outline），传入 chunk_id 或 mode=chunk 时精准读取对应章节切片，自动标记旧版/Legacy 前缀。",
    schema: z.object({
      artifact_id: z.string().min(1).max(500),
      mode: z.enum(["outline", "chunk"]).optional(),
      chunk_id: z.number().int().positive().optional(),
    }),
    exec: (args, ctx) => {
      if (args.mode === "chunk" || args.chunk_id !== undefined) {
        return execKb(
          "kb_read_chunk",
          {
            artifact_id: args.artifact_id,
            ...(args.chunk_id !== undefined ? { chunk_id: args.chunk_id } : {}),
          },
          ctx,
        );
      }
      return execKb("kb_outline", { artifact_id: args.artifact_id }, ctx);
    },
  });

  registerTool({
    name: "kb_curate",
    level: "L1",
    readOnly: false,
    allowInDraft: false,
    cols: { typed: true, system: false, others: false },
    description: "写入实体 Wiki 的人工定论区（Zone A，编译器永不覆盖，每次写入生成独立 Git 提交可回滚）。仅限本人亲手对话调用；禁止在作战室、只读幕僚或系统轮次调用；禁止写 self/、USER.md、MEMORY.md、VOICE.md。",
    schema: z.object({
      entity_id: z.string().min(1).max(240),
      content: z.string().min(1).max(WIKI_ZONE_A_MAX_CHARS),
      mode: z.enum(["append", "replace"]).optional(),
      reason: z.string().max(200).optional(),
    }),
    exec: (args, ctx) => execKbCurate(args, ctx),
  });

  def(
    "kb_timeline",
    "查询知识库事件与决策时间线（默认仅含现行 canonical 原件事件），可按域、实体、关键词或仅决策筛选。",
    z.object({
      kind: z.string().max(64).optional(),
      agent: z.string().max(64).optional(),
      domain: z.string().max(64).optional(),
      entity_id: z.string().max(120).optional(),
      decisions_only: z.boolean().optional(),
      q: z.string().max(120).optional(),
      limit: z.number().int().min(1).max(150).optional(),
      ...lifecycleSchemaFields,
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

  // ── Legacy & Low-Level Aliases (preserved for backward compatibility & nodeTools KB_TOOLS parity) ──

  def(
    "kb_overview",
    "L0 渐进式知识库总览（kb_brief 无参别名）：按域与仓库列出已纳管实体、现行原件、事件与主张计数。",
    z.object({
      ...lifecycleSchemaFields,
    }),
  );
  def(
    "kb_recent",
    "查询近 N 天新增或更新的本地/在线原件列表（默认仅现行 canonical，可按 category 或 domain 过滤）。",
    z.object({
      days: z.number().int().min(1).max(365).optional(),
      category: z.string().max(64).optional(),
      domain: z.string().max(64).optional(),
      entity_id: z.string().max(120).optional(),
      limit: z.number().int().min(1).max(100).optional(),
      ...lifecycleSchemaFields,
    }),
  );
  def(
    "kb_browse",
    "L1 钻取单个域或实体（kb_brief 回落别名）：查看下属现行原件指针、结构化主张、近期事件与隔离视角。",
    z.object({
      target: z.string().min(1).max(120),
      ...lifecycleSchemaFields,
    }),
  );
  def(
    "kb_outline",
    "L1.5 查看长文档的分节大纲树（kb_doc outline 别名，含每节 chunk_id 与 token 估算）。",
    z.object({
      artifact_id: z.string().min(1).max(240),
    }),
  );
  def(
    "kb_read_chunk",
    "L2 按 artifact_id（及可选 chunk_id）精准读取知识库原件切片（kb_doc chunk 别名）。",
    z.object({
      artifact_id: z.string().min(1).max(240),
      chunk_id: z.number().int().positive().optional(),
    }),
  );
  def(
    "kb_claims",
    "查询结构化主张与决策（默认仅含现行 canonical 原件，含 active、superseded、rejected 与 disputed）。",
    z.object({
      topic: z.string().max(120).optional(),
      include_rejected: z.boolean().optional(),
      status: z.enum(["active", "rejected", "superseded", "disputed", "hypothesis"]).optional(),
      domain: z.string().max(64).optional(),
      entity_id: z.string().max(120).optional(),
      limit: z.number().int().min(1).max(120).optional(),
      ...lifecycleSchemaFields,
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
    "kb_evidence_bundle",
    "获取单个实体的现行权威（canonical）证据包（硬排除 legacy/superseded/draft、private_self 及群聊/私聊/邮件），用于实体 Wiki 编译与事实核验。",
    z.object({
      entity_id: z.string().min(1).max(240),
      max_docs: z.number().int().min(1).max(50).optional(),
      max_chars: z.number().int().min(500).max(120_000).optional(),
    }),
  );
}
