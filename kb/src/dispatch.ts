import { appendFileSync, mkdirSync } from "node:fs";
import { dirname } from "node:path";
import type { DatabaseSync } from "node:sqlite";
import {
  browseTarget,
  formatLifecyclePrefix,
  getDocumentOutline,
  getEntityEvidenceBundle,
  getOverview,
  getPeople,
  getRecentDocs,
  getTimeline,
  listEntities,
  queryClaims,
  queryViews,
  readChunk,
  searchKb,
} from "./query.ts";
import { isAccessScope, KB_TOOLS, KB_VERSION } from "./types.ts";
import type { AccessScope, KbStatus, KbToolName, KbToolResult } from "./types.ts";

const READ_HINT = { readOnlyHint: true, idempotentHint: true, destructiveHint: false };

export interface KbToolDefinition {
  name: KbToolName;
  description: string;
  annotations: typeof READ_HINT;
  inputSchema: Record<string, unknown>;
}

export const KB_TOOL_DEFINITIONS: KbToolDefinition[] = [
  {
    name: "kb_overview",
    description: "L0 总览（约 1k tokens）：先看全部域、本地项目仓库与人物实体统计（默认仅统计现行 canonical 原件），不加载全文，极大节省 token。",
    annotations: READ_HINT,
    inputSchema: {
      type: "object",
      properties: {
        include_legacy: { type: "boolean", description: "可选：是否包含历史归档 legacy（默认 false）" },
        include_superseded: { type: "boolean", description: "可选：是否包含被替代旧版 superseded（默认 false）" },
        include_drafts: { type: "boolean", description: "可选：是否包含草稿 draft（默认 false）" },
      },
    },
  },
  {
    name: "kb_recent",
    description: "按时间倒序看最近 N 天本地新增/修改的知识文档（默认仅返回现行 canonical 原件）。",
    annotations: READ_HINT,
    inputSchema: {
      type: "object",
      properties: {
        days: { type: "number", description: "回看天数，默认 7" },
        category: {
          type: "string",
          description: "可选：ai_output | repo_doc | office_doc | wiki_note | research_writing | online_source",
        },
        domain: { type: "string", description: "可选：限定域" },
        entity_id: { type: "string", description: "可选：限定实体 ID" },
        scope: { type: "string", description: "可选权限域收窄：owner | non_sensitive | work_only" },
        include_legacy: { type: "boolean", description: "可选：是否包含历史归档 legacy（默认 false）" },
        include_superseded: { type: "boolean", description: "可选：是否包含被替代旧版 superseded（默认 false）" },
        include_drafts: { type: "boolean", description: "可选：是否包含草稿 draft（默认 false）" },
        limit: { type: "number", description: "条数，默认 20" },
      },
    },
  },
  {
    name: "kb_timeline",
    description: "按时间倒序查全局只追加事件与决策时间线（默认排除指向 legacy/superseded/draft 原件的事件）。",
    annotations: READ_HINT,
    inputSchema: {
      type: "object",
      properties: {
        kind: { type: "string", description: "可选：decision | agent_session | git_commit | handoff" },
        agent: { type: "string", description: "可选：claude | codex | pi | antigravity | git | human" },
        domain: { type: "string", description: "可选：限定域" },
        entity_id: { type: "string", description: "可选：限定实体 ID" },
        decisions_only: { type: "boolean", description: "是否仅看决策事件" },
        query: { type: "string", description: "关键词筛选" },
        include_legacy: { type: "boolean", description: "可选：是否包含历史归档 legacy（默认 false）" },
        include_superseded: { type: "boolean", description: "可选：是否包含被替代旧版 superseded（默认 false）" },
        include_drafts: { type: "boolean", description: "可选：是否包含草稿 draft（默认 false）" },
        limit: { type: "number", description: "条数，默认 40" },
      },
    },
  },
  {
    name: "kb_browse",
    description: "L1 浏览某一个域或实体（如 ent:repo:app、work:main），返回其现行权威原件列表、近期事件、主张和隔离视角。",
    annotations: READ_HINT,
    inputSchema: {
      type: "object",
      properties: {
        target: { type: "string", description: "实体 ID、名称或域名" },
        include_legacy: { type: "boolean", description: "可选：是否包含历史归档 legacy（默认 false）" },
        include_superseded: { type: "boolean", description: "可选：是否包含被替代旧版 superseded（默认 false）" },
        include_drafts: { type: "boolean", description: "可选：是否包含草稿 draft（默认 false）" },
      },
      required: ["target"],
    },
  },
  {
    name: "kb_search",
    description: "省 Token 双通道 RRF + 软域加权检索：默认硬排除 legacy/superseded/draft，支持同义词扩展、隐私域闸门、返回最相关章节摘要、完整度说明与 1 跳图谱关联。",
    annotations: READ_HINT,
    inputSchema: {
      type: "object",
      properties: {
        query: { type: "string" },
        domain: { type: "string", description: "可选，限定域" },
        entity_id: { type: "string", description: "可选，限定实体 ID" },
        scope: { type: "string", description: "可选权限域收窄：owner | non_sensitive | work_only" },
        include_legacy: { type: "boolean", description: "可选：是否包含历史归档 legacy（默认 false）" },
        include_superseded: { type: "boolean", description: "可选：是否包含被替代旧版 superseded（默认 false）" },
        include_drafts: { type: "boolean", description: "可选：是否包含草稿 draft（默认 false）" },
        limit: { type: "number", description: "返回篇数，默认 8" },
      },
      required: ["query"],
    },
  },
  {
    name: "kb_outline",
    description: "PageIndex 风格长文档结构大纲树：先看长文档的逻辑目录树和各节 chunk_id，再精准钻取，避免读整篇浪费 token。",
    annotations: READ_HINT,
    inputSchema: {
      type: "object",
      properties: { artifact_id: { type: "string", description: "原件 ID" } },
      required: ["artifact_id"],
    },
  },
  {
    name: "kb_read_chunk",
    description: "L2 精准按节读取：只读命中的 chunk 或指定原件前两节，避免整篇塞入上下文。",
    annotations: READ_HINT,
    inputSchema: {
      type: "object",
      properties: { artifact_id: { type: "string" }, chunk_id: { type: "number" } },
      required: ["artifact_id"],
    },
  },
  {
    name: "kb_claims",
    description: "查时态与认识论主张（默认仅含现行 canonical 原件的主张，明确区分 ACTIVE 现行决定 vs REJECTED / SUPERSEDED / DISPUTED 历史演化）。",
    annotations: READ_HINT,
    inputSchema: {
      type: "object",
      properties: {
        topic: { type: "string" },
        status: { type: "string", description: "可选：active | disputed | superseded | rejected | hypothesis" },
        include_rejected: { type: "boolean" },
        include_legacy: { type: "boolean", description: "可选：是否包含历史归档 legacy 原件的主张（默认 false）" },
        include_superseded: { type: "boolean", description: "可选：是否包含被替代旧版 superseded 原件的主张（默认 false）" },
        include_drafts: { type: "boolean", description: "可选：是否包含草稿 draft 原件的主张（默认 false）" },
        entity_id: { type: "string", description: "可选：限定实体 ID" },
      },
      required: ["topic"],
    },
  },
  {
    name: "kb_people",
    description: "查自动识别的协作者/人物实体及其关联项目与文档。",
    annotations: READ_HINT,
    inputSchema: { type: "object", properties: { query: { type: "string" } } },
  },
  {
    name: "kb_views",
    description: "单独查看被隔离的视角/他派参考/AI 盲审（不混入主线事实）。",
    annotations: READ_HINT,
    inputSchema: { type: "object", properties: { topic: { type: "string" }, observer: { type: "string" } } },
  },
  {
    name: "kb_evidence_bundle",
    description: "获取单个实体的现行权威（canonical）证据包（硬排除 legacy/superseded/draft、private_self 及群聊/私聊/邮件），用于实体 Wiki 编译与事实核验。",
    annotations: READ_HINT,
    inputSchema: {
      type: "object",
      properties: {
        entity_id: { type: "string", description: "目标实体 ID" },
        max_docs: { type: "number", description: "最多返回文档数，默认 16" },
        max_chars: { type: "number", description: "最大摘录总字符预算，默认 24000" },
      },
      required: ["entity_id"],
    },
  },
];

const SCOPE_RANK: Record<AccessScope, number> = {
  work_only: 0,
  non_sensitive: 1,
  owner: 2,
};

/**
 * Strictly narrow scope; callers can NEVER widen beyond the caller-supplied ceilingScope.
 * Any unrecognized/invalid ceilingScope or explicit reqScope fails closed to "work_only".
 */
export function resolveEffectiveScope(ceilingScope: AccessScope, reqScope?: string): AccessScope {
  if (!isAccessScope(ceilingScope)) return "work_only";
  if (reqScope === undefined) return ceilingScope;
  if (!isAccessScope(reqScope)) return "work_only";
  return SCOPE_RANK[reqScope] < SCOPE_RANK[ceilingScope] ? reqScope : ceilingScope;
}

function recordTrace(
  db: DatabaseSync,
  logPath: string | undefined,
  rec: {
    client: string;
    tool: string;
    args: Record<string, unknown>;
    latencyMs: number;
    hitCount: number;
    returnedTokens: number;
    fullDocsTokens: number;
    routedDomains: string[];
    topTitles: string[];
    isZeroHit: boolean;
  },
): void {
  const ts = new Date().toISOString();
  const saved = Math.max(0, rec.fullDocsTokens - rec.returnedTokens);
  try {
    db.prepare(`
      INSERT INTO mcp_calls(ts, client, tool, args_json, latency_ms, hit_count, returned_tokens, full_docs_tokens, saved_tokens, routed_domains, top_titles, is_zero_hit)
      VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    `).run(
      ts,
      rec.client,
      rec.tool,
      JSON.stringify(rec.args),
      Math.round(rec.latencyMs * 10) / 10,
      rec.hitCount,
      rec.returnedTokens,
      rec.fullDocsTokens,
      saved,
      rec.routedDomains.join(", "),
      rec.topTitles.slice(0, 3).join(" | "),
      rec.isZeroHit ? 1 : 0,
    );
  } catch {
    // ignore telemetry write failures
  }
  if (logPath) {
    try {
      mkdirSync(dirname(logPath), { recursive: true });
      appendFileSync(logPath, JSON.stringify({ ts, ...rec, savedTokens: saved }) + "\n");
    } catch {
      // ignore jsonl write failures
    }
  }
}

function strArg(args: Record<string, unknown>, key: string): string | undefined {
  const v = args[key];
  return typeof v === "string" && v.length > 0 ? v : undefined;
}

function numArg(args: Record<string, unknown>, key: string): number | undefined {
  const v = args[key];
  return typeof v === "number" && Number.isFinite(v) ? v : undefined;
}

function boolArg(args: Record<string, unknown>, key: string): boolean {
  const v = args[key];
  return v === true || v === 1 || v === "true" || v === "1";
}

function lifecycleArgs(args: Record<string, unknown>) {
  return {
    includeLegacy: boolArg(args, "include_legacy"),
    includeSuperseded: boolArg(args, "include_superseded"),
    includeDrafts: boolArg(args, "include_drafts"),
  };
}

export function isKbToolName(name: string): name is KbToolName {
  return (KB_TOOLS as readonly string[]).includes(name);
}

/**
 * Single shared read-only KB tool dispatcher used by MCP (`kb/src/mcp.ts`),
 * UnTread node API (`POST /node/v1/kb/query`), and Hub in-process local read-only queries.
 */
export function dispatchKbTool(
  db: DatabaseSync,
  tool: KbToolName,
  args: Record<string, unknown>,
  opts: { scope: AccessScope; client?: string; logPath?: string; domainLabels?: Record<string, string>; readOnly?: boolean },
): KbToolResult {
  const t0 = performance.now();
  const rawReqScope =
    args.scope === undefined ? undefined : typeof args.scope === "string" ? args.scope : "__invalid__";
  const scope = resolveEffectiveScope(opts.scope, rawReqScope);
  const client = opts.client || "kb-client";

  let text = "";
  let hitCount = 0;
  let returnedTokens = 0;
  let fullDocsTokens = 0;
  let routedDomains: string[] = [];
  let topTitles: string[] = [];
  let isZeroHit = false;
  // Structured rows only when asked (`rows: true`): the hub's matter timeline needs them, LLM tool calls don't (#107)
  const wantRows = args.rows === true;
  let rows: Record<string, unknown>[] | undefined;

  try {
    const life = lifecycleArgs(args);
    if (tool === "kb_overview") {
      const ov = getOverview(db, scope, opts.domainLabels, life);
      text = `${ov.markdown}\n\n---\n权限域: \`${scope}\` · L0 约 ${ov.estTokens} tokens（相对扁平目录 ${ov.flatIndexEstTokens} tokens 省 ${ov.savingsPct}%）`;
      hitCount = ov.domains.length;
      returnedTokens = ov.estTokens;
      fullDocsTokens = ov.flatIndexEstTokens;
      if (wantRows) rows = listEntities(db, scope) as unknown as Record<string, unknown>[];
    } else if (tool === "kb_recent") {
      const rec = getRecentDocs(db, {
        days: numArg(args, "days") ?? 7,
        category: strArg(args, "category"),
        domain: strArg(args, "domain"),
        entityId: strArg(args, "entity_id"),
        limit: numArg(args, "limit") ?? 20,
        scope,
        ...life,
      });
      if (wantRows) rows = rec.rows as unknown as Record<string, unknown>[];
      text = `${rec.markdown}\n\n---\n权限域: \`${scope}\` · 约 ${rec.estTokens} tokens`;
      hitCount = rec.rows.length;
      returnedTokens = rec.estTokens;
      fullDocsTokens = rec.rows.reduce((s, r) => s + Math.ceil((r.parsed_chars || 0) * 0.62), 0);
      topTitles = rec.rows.slice(0, 3).map((r) => String(r.title));
      isZeroHit = rec.rows.length === 0;
    } else if (tool === "kb_timeline") {
      const tl = getTimeline(db, {
        kind: strArg(args, "kind"),
        agent: strArg(args, "agent"),
        domain: strArg(args, "domain"),
        entityId: strArg(args, "entity_id"),
        decisionsOnly: Boolean(args.decisions_only),
        // the hub's kb_timeline tool sends `q`, MCP clients send `query`
        q: strArg(args, "query") ?? strArg(args, "q"),
        limit: numArg(args, "limit") ?? 40,
        scope,
        ...life,
      });
      if (wantRows) rows = tl.items as unknown as Record<string, unknown>[];
      text = `${tl.markdown}\n\n---\n权限域: \`${scope}\` · 约 ${tl.estTokens} tokens`;
      hitCount = tl.items.length;
      returnedTokens = tl.estTokens;
      fullDocsTokens = tl.estTokens * 4;
      topTitles = tl.items.slice(0, 3).map((ev) => String(ev.summary).slice(0, 40));
      isZeroHit = tl.items.length === 0;
    } else if (tool === "kb_browse") {
      const target = String(args.target ?? "");
      const b = browseTarget(db, target, scope, life);
      text = `${b.markdown}\n\n---\n权限域: \`${scope}\` · L1 约 ${b.estTokens} tokens`;
      hitCount = b.artifacts.length;
      returnedTokens = b.estTokens;
      fullDocsTokens = b.artifacts.reduce((s, r) => s + Math.ceil((r.parsed_chars || 0) * 0.62), 0);
      topTitles = b.entity ? [String(b.entity.name)] : [target];
      isZeroHit = !b.entity && b.artifacts.length === 0;
    } else if (tool === "kb_search") {
      const r = searchKb(db, String(args.query ?? ""), {
        domain: strArg(args, "domain"),
        entityId: strArg(args, "entity_id"),
        limit: numArg(args, "limit") ?? 8,
        scope,
        ...life,
      });
      const lines = [
        `状态: ${r.completeness} | 权限域: ${scope} | 耗时 ${r.elapsedMs}ms | 返回 ~${r.returnedTokens} tokens (整文需 ~${r.fullDocsTokens} tokens)`,
        r.routedDomains.length ? `软路由加权域: ${r.routedDomains.join(", ")}` : "",
        r.expandedTerms.length ? `同义扩展词: ${r.expandedTerms.join(", ")}` : "",
        "",
        ...r.hits.map(
          (h, i) =>
            `${i + 1}. ${formatLifecyclePrefix(h.lifecycle_status, h.canonical_title, h.superseded_by)}[${h.domain}/${h.category}/${h.kind}] **${h.title}** (\`${h.artifact_id}\` chunk#${h.chunk_id})\n   节: ${h.heading}\n   摘: ${h.snippet}`,
        ),
        r.relatedNodes.length
          ? `\n1跳图谱关联: ${r.relatedNodes.map((n) => `${n.title} (\`${n.id}\`)`).join(" · ")}`
          : "",
      ].filter(Boolean);
      text = lines.join("\n");
      hitCount = r.totalMatchedDocs;
      returnedTokens = r.returnedTokens;
      fullDocsTokens = r.fullDocsTokens;
      routedDomains = r.routedDomains;
      topTitles = r.hits.slice(0, 3).map((h) => h.title);
      isZeroHit = r.hits.length === 0;
    } else if (tool === "kb_outline") {
      const ol = getDocumentOutline(db, String(args.artifact_id ?? ""), scope);
      text = ol.markdown;
      hitCount = ol.sections.length;
      returnedTokens = ol.estTokens;
      fullDocsTokens = ol.fullDocTokens;
      isZeroHit = !ol.found;
    } else if (tool === "kb_read_chunk") {
      const aid = String(args.artifact_id ?? "");
      const c = readChunk(db, aid, numArg(args, "chunk_id"), scope);
      text = `${c.markdown}\n\n---\nL2 约 ${c.estTokens} tokens（整文约 ${c.fullDocTokens} tokens）`;
      hitCount = c.fullDocTokens > 0 ? 1 : 0;
      returnedTokens = c.estTokens;
      fullDocsTokens = c.fullDocTokens;
      topTitles = [aid];
      isZeroHit = c.fullDocTokens === 0;
    } else if (tool === "kb_claims") {
      const cs = queryClaims(db, String(args.topic ?? ""), args.include_rejected !== false, {
        status: strArg(args, "status"),
        domain: strArg(args, "domain"),
        entityId: strArg(args, "entity_id"),
        limit: numArg(args, "limit"),
        scope,
        ...life,
      });
      if (wantRows) rows = cs as unknown as Record<string, unknown>[];
      text = cs.length
        ? cs
            .map(
              (c) =>
                `- [${String(c.status).toUpperCase()}] **${c.topic}** (${c.entity_name ?? c.domain}, ${c.doc_date || "-"}): ${c.text}${c.superseded_by ? ` → _${c.superseded_by}_` : ""}`,
            )
            .join("\n")
        : "未找到匹配主张。";
      hitCount = cs.length;
      returnedTokens = Math.ceil(text.length * 0.65);
      fullDocsTokens = returnedTokens;
      topTitles = cs.slice(0, 3).map((c) => String(c.topic));
      isZeroHit = cs.length === 0;
    } else if (tool === "kb_people") {
      const ps = getPeople(db, strArg(args, "query"), scope);
      text = ps.length
        ? ps
            .map(
              (p) =>
                `- **${p.name}** (\`${p.id}\`, ${p.domain}) — ${p.summary} · 关联: ${p.related.map((r) => r.label).join("、")}`,
            )
            .join("\n")
        : "未找到匹配人物实体。";
      hitCount = ps.length;
      returnedTokens = Math.ceil(text.length * 0.65);
      fullDocsTokens = returnedTokens;
      isZeroHit = ps.length === 0;
    } else if (tool === "kb_views") {
      const vs = queryViews(db, strArg(args, "topic"), {
        observer: strArg(args, "observer"),
        scope,
      });
      text = vs.length ? vs.map((v) => `- [${v.observer}] **${v.topic}**: ${v.text}`).join("\n") : "未找到匹配隔离视角。";
      hitCount = vs.length;
      returnedTokens = Math.ceil(text.length * 0.65);
      fullDocsTokens = returnedTokens;
      isZeroHit = vs.length === 0;
    } else if (tool === "kb_evidence_bundle") {
      const bundle = getEntityEvidenceBundle(db, strArg(args, "entity_id") ?? "", scope, {
        maxDocs: numArg(args, "max_docs"),
        maxChars: numArg(args, "max_chars"),
      });
      if (wantRows) rows = bundle.docs as unknown as Record<string, unknown>[];
      text = `${bundle.markdown}\n\n---\n权限域: \`${scope}\` · 约 ${bundle.estTokens} tokens`;
      hitCount = bundle.docs.length;
      returnedTokens = bundle.estTokens;
      fullDocsTokens = bundle.estTokens;
      topTitles = bundle.docs.slice(0, 3).map((d) => d.title);
      isZeroHit = bundle.docs.length === 0;
    } else {
      const latencyMs = Math.round((performance.now() - t0) * 10) / 10;
      return {
        ok: false,
        text: "",
        hitCount: 0,
        returnedTokens: 0,
        fullDocsTokens: 0,
        scope,
        latencyMs,
        error: `Unknown tool: ${String(tool)}`,
      };
    }

    const latencyMs = Math.round((performance.now() - t0) * 10) / 10;
    if (!opts.readOnly) {
      recordTrace(db, opts.logPath, {
        client,
        tool,
        args,
        latencyMs,
        hitCount,
        returnedTokens,
        fullDocsTokens,
        routedDomains,
        topTitles,
        isZeroHit,
      });
    }
    return { ok: true, text, hitCount, returnedTokens, fullDocsTokens, scope, latencyMs, ...(rows ? { rows } : {}) };
  } catch (err) {
    const latencyMs = Math.round((performance.now() - t0) * 10) / 10;
    const message = err instanceof Error ? err.message : String(err);
    return {
      ok: false,
      text: "",
      hitCount: 0,
      returnedTokens: 0,
      fullDocsTokens: 0,
      scope,
      latencyMs,
      error: message,
    };
  }
}

interface CountRow {
  n: number;
}

interface MetaRow {
  val: string;
}

export function getKbStatus(db: DatabaseSync): KbStatus {
  try {
    const count = (tbl: string) =>
      Number((db.prepare(`SELECT COUNT(*) AS n FROM ${tbl}`).get() as unknown as CountRow | undefined)?.n ?? 0);
    const lastIngestAt = String(
      (db.prepare("SELECT val FROM meta WHERE key = 'last_ingest_at'").get() as unknown as MetaRow | undefined)?.val ?? "",
    );
    const artifacts = count("artifacts");
    const entities = count("entities");
    const claims = count("claims");
    const events = count("events");
    const views = count("views");
    let canonical_artifacts: number | undefined;
    let inbox_pending: number | undefined;
    let vault_ready: boolean | undefined;
    try {
      canonical_artifacts = Number(
        (
          db
            .prepare("SELECT COUNT(*) AS n FROM artifacts WHERE lifecycle_status = 'canonical'")
            .get() as unknown as CountRow | undefined
        )?.n ?? 0,
      );
      inbox_pending = Number(
        (
          db
            .prepare("SELECT COUNT(*) AS n FROM artifacts WHERE inbox_state = 'pending'")
            .get() as unknown as CountRow | undefined
        )?.n ?? 0,
      );
      vault_ready =
        Number(
          (
            db
              .prepare("SELECT EXISTS(SELECT 1 FROM artifacts WHERE vault_status = 'stored') AS n")
              .get() as unknown as CountRow | undefined
          )?.n ?? 0,
        ) === 1;
    } catch {
      // Pre-Wave-1 schema without curation/vault columns
    }
    return {
      ready: artifacts > 0 || entities > 0,
      version: KB_VERSION,
      artifacts,
      entities,
      claims,
      events,
      views,
      lastIngestAt,
      tools: [...KB_TOOLS],
      ...(canonical_artifacts !== undefined ? { canonical_artifacts } : {}),
      ...(inbox_pending !== undefined ? { inbox_pending } : {}),
      ...(vault_ready !== undefined ? { vault_ready } : {}),
    };
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    if (/no such table/i.test(msg)) {
      return {
        ready: false,
        version: KB_VERSION,
        artifacts: 0,
        entities: 0,
        claims: 0,
        events: 0,
        views: 0,
        lastIngestAt: "",
        tools: [...KB_TOOLS],
      };
    }
    throw err;
  }
}
