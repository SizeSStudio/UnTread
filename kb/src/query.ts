import type { DatabaseSync, SQLInputValue } from "node:sqlite";
import {
  computeL3CacheKey,
  domainLaneOf,
  extractL3DirHint,
  extractL3Filename,
  isEligibleForL3Base,
  L3_PROMPT_VERSION,
  L3_TAXONOMY_VERSION,
  sanitizeL3Text,
} from "./curation/funnel.ts";
import { domainDefaultSensitivity } from "./db.ts";
import { estimateTokens, uniqueQueryTokens } from "./tokenize.ts";
import { isAccessScope } from "./types.ts";
import type {
  AccessScope,
  BlobEncoding,
  ClassificationSource,
  DocClass,
  InboxState,
  KbConfig,
  KbDocDetailRow,
  KbDocRelationEdge,
  KbDocSummaryRow,
  KbDocVersionRow,
  KbOutlineSectionRow,
  LifecycleSource,
  LifecycleStatus,
  SearchHit,
  VaultStatus,
} from "./types.ts";

export type {
  KbDocDetailRow,
  KbDocRelationEdge,
  KbDocSummaryRow,
  KbDocVersionRow,
  KbOutlineSectionRow,
};

export function safeJsonParse<T>(raw: unknown, fallback: T): T {
  if (typeof raw !== "string" || !raw.trim()) return fallback;
  try {
    return JSON.parse(raw) as T;
  } catch {
    return fallback;
  }
}

export function safeJsonObject(raw: unknown): Record<string, unknown> {
  const parsed = safeJsonParse<unknown>(raw, null);
  return parsed !== null && typeof parsed === "object" && !Array.isArray(parsed)
    ? (parsed as Record<string, unknown>)
    : {};
}

export function safeJsonStringArray(raw: unknown): string[] {
  const parsed = safeJsonParse<unknown>(raw, null);
  return Array.isArray(parsed) ? parsed.filter((x): x is string => typeof x === "string") : [];
}

function normalizeQueryScope(scope: unknown): AccessScope {
  if (scope === undefined) return "owner";
  return isAccessScope(scope) ? scope : "work_only";
}

export function scopeClause(alias: string, scope: AccessScope = "owner"): string {
  const p = alias ? `${alias}.` : "";
  if (scope === "owner") return "1=1";
  if (scope === "non_sensitive") return `(${p}sensitivity != 'private_self')`;
  // Fail-closed to strictest work_only isolation on "work_only" or any invalid/unrecognized scope.
  return `(${p}domain LIKE 'work:%' AND ${p}sensitivity != 'private_self')`;
}

export function entityScopeClause(alias: string, scope: AccessScope = "owner"): string {
  const p = alias ? `${alias}.` : "";
  if (scope === "owner") return "1=1";
  if (scope === "non_sensitive") return `(${p}domain != 'study:personal')`;
  // Fail-closed to strictest work_only isolation on "work_only" or any invalid/unrecognized scope.
  return `(${p}domain LIKE 'work:%')`;
}

export interface LifecycleFilterOpts {
  includeLegacy?: boolean;
  includeSuperseded?: boolean;
  includeDrafts?: boolean;
}

/**
 * Gate 2 anti-pollution lifecycle SQL filter.
 * Defaults to `lifecycle_status IN ('canonical')` so legacy, superseded, and draft docs never pollute retrieval
 * unless explicitly requested via `includeLegacy` / `includeSuperseded` / `includeDrafts`.
 */
export function lifecycleClause(alias: string, opts: LifecycleFilterOpts = {}): string {
  const p = alias ? `${alias}.` : "";
  const allowed = ["'canonical'"];
  if (opts.includeLegacy) allowed.push("'legacy'");
  if (opts.includeSuperseded) allowed.push("'superseded'");
  if (opts.includeDrafts) allowed.push("'draft'");
  return `(${p}lifecycle_status IN (${allowed.join(", ")}))`;
}

function optionalArtifactLifecycleClause(fkCol: string, alias: string, opts: LifecycleFilterOpts = {}): string {
  return `(NULLIF(${fkCol}, '') IS NULL OR ${lifecycleClause(alias, opts)})`;
}

/**
 * Mandatory Gate 2 display prefix injected on every non-canonical artifact hit across KB tools.
 */
export function formatLifecyclePrefix(
  status: string | null | undefined,
  canonicalTitle?: string | null,
  supersededBy?: string | null,
): string {
  if (status === "legacy") return "[LEGACY / 历史归档] ";
  if (status === "superseded") {
    const target = String(canonicalTitle || supersededBy || "现行版").trim();
    return `[旧版 · 已由「${target}」替代] `;
  }
  if (status === "draft") return "[草稿 / 未定稿] ";
  return "";
}

const DEFAULT_DOMAIN_LABELS: Record<string, string> = {
  "work:main": "工作主域",
  "work:untread": "工作·UnTread",
  "work:workspace": "工作·工作区",
  "work:personal-dev": "个人开发",
  "study:ai": "学习·AI研究",
  "study:tradition": "学习·个人研习",
  "study:personal": "私密·个人",
  "ref:external": "外部参照仓·检索降权",
  "archive:legacy": "历史归档·检索降权",
};

function labelForDomain(domain: string, customLabels?: Record<string, string>): string {
  if (customLabels?.[domain]) return customLabels[domain];
  if (DEFAULT_DOMAIN_LABELS[domain]) return DEFAULT_DOMAIN_LABELS[domain];
  if (domain.startsWith("work:")) return `工作域·${domain.slice(5)}`;
  if (domain.startsWith("study:")) return `学习域·${domain.slice(6)}`;
  return "";
}

function aliasMatchesQuery(ql: string, alias: string): boolean {
  const al = alias.trim().toLowerCase();
  if (al.length < 2) return false;
  if (/^[a-z0-9._\-\s]+$/.test(al)) {
    const esc = al.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    return new RegExp(`(?<![a-z0-9])${esc}(?![a-z0-9])`, "i").test(ql);
  }
  return ql.includes(al);
}

function buildFtsQuery(query: string): string {
  const s = query.toLowerCase();
  const clauses: string[] = [];
  for (const m of s.matchAll(/[a-z0-9][a-z0-9_\-.]{1,}|[\u4e00-\u9fff]+/g)) {
    const tok = m[0];
    if (!tok) continue;
    if (/^[\u4e00-\u9fff]+$/.test(tok)) {
      if (tok.length === 1) {
        clauses.push(`"${tok}"`);
      } else if (tok.length <= 5) {
        const bgs: string[] = [];
        for (let i = 0; i < tok.length - 1; i++) bgs.push(tok.slice(i, i + 2));
        clauses.push(`"${bgs.join(" ")}"`);
      } else {
        const bgs: string[] = [];
        for (let i = 0; i < tok.length - 1; i++) bgs.push(`"${tok.slice(i, i + 2)}"`);
        const uniq = [...new Set(bgs)].slice(0, 28);
        clauses.push(`(${uniq.join(" OR ")})`);
      }
    } else {
      clauses.push(`"${tok.replace(/"/g, '""')}"`);
    }
  }
  return [...new Set(clauses)].slice(0, 28).join(" OR ");
}

// Lightweight bilingual semantic synonym table for zero-model Tier 0+ RRF expansion
const SYNONYM_GROUPS: string[][] = [
  ["知识库", "kb", "wiki", "llm-wiki", "pkb", "知识工程", "memory", "记忆"],
  ["向量", "vector", "embedding", "语义", "重排", "rerank", "qmd", "rag"],
  ["本体", "ontology", "图谱", "graph", "实体", "entity", "主张", "claim"],
  ["网页端", "web", "app", "客户端", "electron", "expo", "桌面端"],
  ["中继", "relay", "noise", "加密", "配对", "隧道", "tunnel"],
  ["港口", "码头", "港航", "航运", "集装箱", "装卸船", "port", "terminal"],
  ["审批", "approval", "闸门", "gate", "权限", "permission"],
  ["节律", "rhythm", "反思", "habit", "习惯"],
  ["夜间整理", "dream", "记忆整理", "journal"],
  ["逆向", "reverse", "decompile"],
  ["安全", "合规", "cybersecurity", "compliance", "audit"],
];

function expandQuerySynonyms(query: string): string[] {
  const ql = query.toLowerCase();
  const extra = new Set<string>();
  for (const grp of SYNONYM_GROUPS) {
    if (grp.some((w) => ql.includes(w.toLowerCase()))) {
      for (const w of grp) if (!ql.includes(w.toLowerCase())) extra.add(w);
    }
  }
  return [...extra].slice(0, 10);
}

interface OverviewDomainRow {
  domain: string;
  entities: number;
  artifacts: number;
  events: number;
  claims: number;
  chars: number | null;
}

interface RepoRow {
  id: string;
  domain: string;
  name: string;
  summary: string;
}

interface CountRow {
  n: number;
}

interface SumRow {
  s: number | null;
}

export interface OverviewResult {
  markdown: string;
  estTokens: number;
  flatIndexEstTokens: number;
  savingsPct: number;
  domains: { domain: string; entities: number; artifacts: number; events: number; claims: number }[];
}

export function getOverview(
  db: DatabaseSync,
  scope: AccessScope = "owner",
  domainLabels?: Record<string, string>,
  opts: LifecycleFilterOpts = {},
): OverviewResult {
  const effScope = normalizeQueryScope(scope);
  const artScope = scopeClause("a", effScope);
  const artLife = lifecycleClause("a", opts);
  const entScope = entityScopeClause("e", effScope);
  const evScope = scopeClause("ev", effScope);
  const evLife = optionalArtifactLifecycleClause("ev.artifact_id", "eva", opts);
  const claimScope = scopeClause("c", effScope);
  const claimLife = optionalArtifactLifecycleClause("c.source_artifact", "ca", opts);

  const doms = db
    .prepare(`
      SELECT a.domain,
        (SELECT COUNT(*) FROM entities e WHERE e.domain = a.domain AND ${entScope}) AS entities,
        COUNT(*) AS artifacts,
        (SELECT COUNT(*) FROM events ev LEFT JOIN artifacts eva ON eva.id = ev.artifact_id WHERE ev.domain = a.domain AND ${evScope} AND ${evLife}) AS events,
        (SELECT COUNT(*) FROM claims c LEFT JOIN artifacts ca ON ca.id = c.source_artifact WHERE c.domain = a.domain AND ${claimScope} AND ${claimLife}) AS claims,
        SUM(a.parsed_chars) AS chars
      FROM artifacts a
      WHERE ${artScope} AND ${artLife}
      GROUP BY a.domain
      ORDER BY artifacts DESC
    `)
    .all() as unknown as OverviewDomainRow[];

  const repoLegacyFilter = opts.includeLegacy ? "" : "AND e.domain != 'archive:legacy'";
  const repos = db
    .prepare(`SELECT id, domain, name, summary FROM entities e WHERE e.kind = 'repo' AND ${entScope} ${repoLegacyFilter} ORDER BY name`)
    .all() as unknown as RepoRow[];
  const peopleCnt = Number(
    (
      db.prepare(`SELECT COUNT(*) AS n FROM entities e WHERE e.kind = 'person' AND ${entScope}`).get() as unknown as
        | CountRow
        | undefined
    )?.n ?? 0,
  );
  const flatChars = Number(
    (
      db
        .prepare(`SELECT SUM(LENGTH(title) + LENGTH(summary) + 28) AS s FROM artifacts a WHERE ${artScope} AND ${artLife}`)
        .get() as unknown as SumRow | undefined
    )?.s ?? 0,
  );
  const flatIndexEstTokens = Math.ceil(flatChars * 0.65);

  const ownRepos = repos.filter((r) => r.domain !== "ref:external" && r.domain !== "archive:legacy");
  const extRepos = repos.filter((r) => r.domain === "ref:external");
  const legacyRepos = repos.filter((r) => r.domain === "archive:legacy");

  const lines = [
    "# L0 知识库总览（先看域与实体，再按需下钻 L1/L2）",
    "",
    "## 域分布",
    ...doms.map((d) => {
      const lblText = labelForDomain(d.domain, domainLabels);
      const lbl = lblText ? `（${lblText}）` : "";
      return `- \`${d.domain}\`${lbl}: ${d.entities} 实体 · ${d.artifacts} 原件 · ${d.events} 事件 · ${d.claims} 主张 · ${Math.round((d.chars ?? 0) / 1000)}k 字`;
    }),
    "",
    `- 自动识别人物实体：${peopleCnt} 人（可用 \`kb_people\` 查询）`,
    "",
    `## 已纳管自有项目仓库 (${ownRepos.length})`,
    ...ownRepos.map((r) => `- \`${r.id}\` (${r.domain}) **${r.name}** — ${String(r.summary).slice(0, 72)}`),
  ];
  if (extRepos.length) {
    lines.push(
      "",
      `## 外部参照仓库 [ref:external] (${extRepos.length}，仅显式点名时加权，不提取主张/协作者)`,
      ...extRepos.map((r) => `- \`${r.id}\` **${r.name}** — ${String(r.summary).slice(0, 72)}`),
    );
  }
  if (legacyRepos.length) {
    lines.push(
      "",
      `## 历史归档仓库 [archive:legacy] (${legacyRepos.length}，默认降权，不提取主张)`,
      ...legacyRepos.map((r) => `- \`${r.id}\` **${r.name}** — ${String(r.summary).slice(0, 72)}`),
    );
  }
  const markdown = lines.join("\n");
  const estTokens = estimateTokens(markdown);
  const savingsPct = flatIndexEstTokens > 0 ? Math.max(0, Math.round((1 - estTokens / flatIndexEstTokens) * 100)) : 0;
  return { markdown, estTokens, flatIndexEstTokens, savingsPct, domains: doms };
}

export interface EntityListRow {
  id: string;
  kind: string;
  domain: string;
  name: string;
  aliases: string[];
}

/** Bindable entities (repos, projects, orgs, topics) for a hub-side picker; people and bare domains are left out. */
export function listEntities(db: DatabaseSync, scope: AccessScope = "owner", limit = 300): EntityListRow[] {
  const effScope = normalizeQueryScope(scope);
  const rows = db
    .prepare(`
      SELECT id, kind, domain, name, aliases_json FROM entities e
      WHERE e.kind NOT IN ('person', 'domain') AND ${entityScopeClause("e", effScope)}
      ORDER BY CASE WHEN e.domain LIKE 'work:%' THEN 0 ELSE 1 END, e.name
      LIMIT ?
    `)
    .all(Math.max(1, Math.min(limit, 500))) as unknown as { id: string; kind: string; domain: string; name: string; aliases_json: string | null }[];
  return rows.map((r) => ({
    id: r.id,
    kind: r.kind,
    domain: r.domain,
    name: r.name,
    aliases: safeJsonStringArray(r.aliases_json).slice(0, 12),
  }));
}

interface EntityRecord {
  id: string;
  kind: string;
  domain: string;
  name: string;
  summary: string;
  aliases_json: string;
  meta_json: string;
  source?: string;
  updated_at?: string;
}

interface BrowseArtifactRow {
  id: string;
  kind: string;
  category: string;
  title: string;
  summary: string;
  uri: string;
  parsed_chars: number;
  parse_status: string;
  mtime: number;
  lifecycle_status: LifecycleStatus;
  superseded_by: string | null;
  canonical_title: string | null;
}

interface BrowseEventRow {
  kind: string;
  ts: string;
  agent: string;
  summary: string;
  decision_cues: number;
}

interface BrowseClaimRow {
  id: number;
  status: string;
  topic: string;
  text: string;
  doc_date: string;
  superseded_by: string | null;
}

interface BrowseViewRow {
  observer: string;
  topic: string;
  text: string;
}

export function browseTarget(
  db: DatabaseSync,
  target: string,
  scope: AccessScope = "owner",
  opts: LifecycleFilterOpts = {},
) {
  const effScope = normalizeQueryScope(scope);
  const cleanTarget = target.trim();
  const ent = cleanTarget
    ? (db
        .prepare(`SELECT * FROM entities WHERE (id = ? OR LOWER(name) LIKE ?) AND ${entityScopeClause("", effScope)} LIMIT 1`)
        .get(cleanTarget, `%${cleanTarget.toLowerCase()}%`) as unknown as EntityRecord | undefined)
    : undefined;
  const byDomain = !ent;
  const artWhere = byDomain ? "a.domain = ?" : "a.entity_id = ?";
  const evWhere = byDomain ? "ev.domain = ?" : "ev.entity_id = ?";
  const clWhere = byDomain ? "c.domain = ?" : "c.entity_id = ?";
  const vwWhere = byDomain ? "domain = ?" : "entity_id = ?";
  const arg = byDomain ? cleanTarget : ent.id;
  const sc = scopeClause("", effScope);

  const artifacts = db
    .prepare(`
      SELECT a.id, a.kind, a.category, a.title, a.summary, a.uri, a.parsed_chars, a.parse_status, a.mtime,
             a.lifecycle_status, a.superseded_by, c.title AS canonical_title
      FROM artifacts a
      LEFT JOIN artifacts c ON c.id = a.superseded_by
      WHERE ${artWhere} AND ${scopeClause("a", effScope)} AND ${lifecycleClause("a", opts)}
      ORDER BY a.mtime DESC
      LIMIT 30
    `)
    .all(arg) as unknown as BrowseArtifactRow[];
  const events = db
    .prepare(`
      SELECT ev.kind, ev.ts, ev.agent, ev.summary, ev.decision_cues
      FROM events ev
      LEFT JOIN artifacts a ON a.id = ev.artifact_id
      WHERE ${evWhere} AND ${scopeClause("ev", effScope)} AND ${optionalArtifactLifecycleClause("ev.artifact_id", "a", opts)}
      ORDER BY ev.ts DESC
      LIMIT 15
    `)
    .all(arg) as unknown as BrowseEventRow[];
  const claims = db
    .prepare(`
      SELECT c.id, c.status, c.topic, c.text, c.doc_date, c.superseded_by
      FROM claims c
      LEFT JOIN artifacts a ON a.id = c.source_artifact
      WHERE ${clWhere} AND ${scopeClause("c", effScope)} AND ${optionalArtifactLifecycleClause("c.source_artifact", "a", opts)}
      ORDER BY CASE c.status WHEN 'active' THEN 0 WHEN 'disputed' THEN 1 ELSE 2 END, c.doc_date DESC
      LIMIT 20
    `)
    .all(arg) as unknown as BrowseClaimRow[];
  const views = db
    .prepare(`SELECT observer, topic, text FROM views WHERE ${vwWhere} AND ${sc} LIMIT 10`)
    .all(arg) as unknown as BrowseViewRow[];

  const header = ent
    ? `# L1 实体视图：${ent.name} (\`${ent.id}\`, 域 \`${ent.domain}\`)\n${ent.summary}`
    : `# L1 域视图：\`${target}\``;
  const lines = [
    header,
    "",
    `## 联邦原件 (${artifacts.length})`,
    ...artifacts
      .slice(0, 20)
      .map(
        (a) =>
          `- ${formatLifecyclePrefix(a.lifecycle_status, a.canonical_title, a.superseded_by)}\`${a.id}\` [${a.category}/${a.kind}] **${a.title}** (${Math.round(a.parsed_chars / 100) / 10}k字) — ${String(a.summary).slice(0, 70)}`,
      ),
  ];
  if (!ent && artifacts.length === 0 && events.length === 0 && claims.length === 0 && views.length === 0) {
    lines.push(
      effScope !== "owner"
        ? `- （当前权限域 \`${effScope}\` 下无可见内容）`
        : `- （未找到匹配的实体或域，请先调用 \`kb_overview\` 查看可用目录）`,
    );
  }
  if (claims.length) {
    lines.push(
      "",
      `## 结构化主张 (${claims.length})`,
      ...claims.map(
        (c) =>
          `- [${String(c.status).toUpperCase()}] **${c.topic}** (${c.doc_date || "-"}): ${String(c.text).slice(0, 100)}${c.superseded_by ? ` → ${c.superseded_by}` : ""}`,
      ),
    );
  }
  if (events.length) {
    lines.push(
      "",
      `## 近期事件与会话 (${events.length})`,
      ...events.slice(0, 10).map((e) => `- ${e.ts} [${e.agent}/${e.kind}] ${String(e.summary).slice(0, 90)}`),
    );
  }
  if (views.length) {
    lines.push("", `## 隔离视角 (${views.length}，非主线事实)`, ...views.map((v) => `- (${v.observer}) ${v.topic}`));
  }
  const markdown = lines.join("\n");
  return { markdown, estTokens: estimateTokens(markdown), entity: ent ?? null, artifacts, events, claims, views };
}

export interface RecentDocRow {
  id: string;
  kind: string;
  category: string;
  domain: string;
  entity_id: string | null;
  entity_name: string | null;
  title: string;
  summary: string;
  uri: string;
  mtime: number;
  parsed_chars: number;
  lifecycle_status: LifecycleStatus;
  superseded_by: string | null;
  canonical_title: string | null;
}

export function getRecentDocs(
  db: DatabaseSync,
  opts: {
    days?: number;
    category?: string;
    domain?: string;
    entityId?: string;
    limit?: number;
    scope?: AccessScope;
    includeLegacy?: boolean;
    includeSuperseded?: boolean;
    includeDrafts?: boolean;
  } = {},
) {
  const effScope = normalizeQueryScope(opts.scope);
  const days = Math.max(1, Math.min(opts.days ?? 7, 365));
  const limit = Math.max(1, Math.min(opts.limit ?? 25, 100));
  const since = Date.now() - days * 86400_000;
  const where = ["a.mtime >= ?", scopeClause("a", effScope), lifecycleClause("a", opts)];
  if (!opts.includeLegacy) where.push("a.category != 'archive'");
  const args: SQLInputValue[] = [since];
  if (opts.category) {
    where.push("a.category = ?");
    args.push(opts.category);
  }
  if (opts.domain) {
    where.push("a.domain = ?");
    args.push(opts.domain);
  }
  if (opts.entityId) {
    where.push("a.entity_id = ?");
    args.push(opts.entityId);
  }
  const rows = db
    .prepare(`
      SELECT a.id, a.kind, a.category, a.domain, a.entity_id, e.name AS entity_name,
             a.title, a.summary, a.uri, a.mtime, a.parsed_chars,
             a.lifecycle_status, a.superseded_by, c.title AS canonical_title
      FROM artifacts a
      LEFT JOIN artifacts c ON c.id = a.superseded_by
      LEFT JOIN entities e ON e.id = a.entity_id AND ${entityScopeClause("e", effScope)}
      WHERE ${where.join(" AND ")}
      ORDER BY a.mtime DESC
      LIMIT ?
    `)
    .all(...args, limit) as unknown as RecentDocRow[];
  const lines = [
    `# 近 ${days} 天新增/变更文档（共返回 ${rows.length} 篇）`,
    ...rows.map((r) => {
      const dt = new Date(r.mtime).toISOString().slice(0, 16).replace("T", " ");
      const prefix = formatLifecyclePrefix(r.lifecycle_status, r.canonical_title, r.superseded_by);
      return `- ${prefix}[${dt}] [${r.category}/${r.kind}] **${r.title}** (${r.entity_name ?? r.domain}) \`${r.id}\`\n  ${String(r.summary).slice(0, 100)}`;
    }),
  ];
  const markdown = lines.join("\n");
  return { rows, markdown, estTokens: estimateTokens(markdown) };
}

interface OutlineArtRow {
  id: string;
  title: string;
  kind: string;
  domain: string;
  uri: string;
  parsed_chars: number;
  headings_json: string;
  lifecycle_status: LifecycleStatus;
  superseded_by: string | null;
  canonical_title: string | null;
}

interface OutlineChunkRow {
  cid: number;
  ord: number;
  heading: string;
  est_tokens: number;
  preview: string;
}

export function getDocumentOutline(db: DatabaseSync, artifactId: string, scope: AccessScope = "owner") {
  const effScope = normalizeQueryScope(scope);
  const art = db
    .prepare(`
      SELECT a.id, a.title, a.kind, a.domain, a.uri, a.parsed_chars, a.headings_json,
             a.lifecycle_status, a.superseded_by, c.title AS canonical_title
      FROM artifacts a
      LEFT JOIN artifacts c ON c.id = a.superseded_by
      WHERE a.id = ? AND ${scopeClause("a", effScope)}
    `)
    .get(artifactId) as unknown as OutlineArtRow | undefined;
  if (!art) {
    return {
      found: false,
      markdown: `未找到原件: ${artifactId}`,
      estTokens: 10,
      fullDocTokens: 0,
      sections: [],
      lifecycle_status: null as LifecycleStatus | null,
      superseded_by: null as string | null,
      canonical_title: null as string | null,
    };
  }
  const chunks = db
    .prepare("SELECT cid, ord, heading, est_tokens, substr(raw_text, 1, 90) AS preview FROM chunks WHERE artifact_id = ? ORDER BY ord ASC")
    .all(artifactId) as unknown as OutlineChunkRow[];
  const fullDocTokens = Math.ceil(Number(art.parsed_chars) * 0.62);
  const sections: {
    heading: string;
    startChunk: number;
    endChunk: number;
    chunkCount: number;
    estTokens: number;
    preview: string;
  }[] = [];
  for (const ch of chunks) {
    const last = sections[sections.length - 1];
    if (last && last.heading === ch.heading) {
      last.endChunk = ch.cid;
      last.chunkCount++;
      last.estTokens += ch.est_tokens;
    } else {
      sections.push({
        heading: ch.heading || `Section #${ch.ord + 1}`,
        startChunk: ch.cid,
        endChunk: ch.cid,
        chunkCount: 1,
        estTokens: ch.est_tokens,
        preview: String(ch.preview).replace(/\s+/g, " ").trim(),
      });
    }
  }
  const prefix = formatLifecyclePrefix(art.lifecycle_status, art.canonical_title, art.superseded_by);
  const lines = [
    `# ${prefix}PageIndex 文档大纲树：${art.title}`,
    `- 原件: \`${art.id}\` (${art.kind}) · 路径: \`${art.uri}\``,
    `- 整文约 ${fullDocTokens} tokens · 共 ${sections.length} 个逻辑节（用 \`kb_read_chunk(artifact_id, chunk_id)\` 精准钻取）`,
    "",
    ...sections
      .slice(0, 60)
      .map(
        (s, i) =>
          `${i + 1}. **${s.heading}** (chunk#${s.startChunk}${s.chunkCount > 1 ? `..#${s.endChunk}` : ""}, ~${s.estTokens} tok) — ${s.preview.slice(0, 65)}`,
      ),
  ];
  const markdown = lines.join("\n");
  return {
    found: true,
    markdown,
    estTokens: estimateTokens(markdown),
    fullDocTokens,
    sections,
    lifecycle_status: art.lifecycle_status,
    superseded_by: art.superseded_by ?? null,
    canonical_title: art.canonical_title ?? null,
  };
}

interface PersonRow extends EntityRecord {
  links: number;
}

export interface PersonResult extends PersonRow {
  meta: Record<string, unknown>;
  related: { dst: string; label: string }[];
}

export function getPeople(db: DatabaseSync, query?: string, scope: AccessScope = "owner"): PersonResult[] {
  const effScope = normalizeQueryScope(scope);
  const entSc = entityScopeClause("e", effScope);
  const artSc = scopeClause("a", effScope);
  const sql = query
    ? `SELECT e.*, (SELECT COUNT(*) FROM graph_edges g WHERE g.src = e.id) AS links FROM entities e WHERE e.kind = 'person' AND ${entSc} AND (e.name LIKE ? OR e.summary LIKE ? OR e.aliases_json LIKE ?) ORDER BY links DESC LIMIT 30`
    : `SELECT e.*, (SELECT COUNT(*) FROM graph_edges g WHERE g.src = e.id) AS links FROM entities e WHERE e.kind = 'person' AND ${entSc} ORDER BY links DESC LIMIT 40`;
  const rows = (
    query ? db.prepare(sql).all(`%${query}%`, `%${query}%`, `%${query}%`) : db.prepare(sql).all()
  ) as unknown as PersonRow[];
  const relStmt = db.prepare(`
    SELECT g.dst, COALESCE(e.name, a.title) AS label
    FROM graph_edges g
    LEFT JOIN entities e ON e.id = g.dst AND ${entSc}
    LEFT JOIN artifacts a ON a.id = g.dst AND ${artSc}
    WHERE g.src = ? AND COALESCE(e.name, a.title) IS NOT NULL LIMIT 6
  `);
  return rows.map((r) => {
    const rels = relStmt.all(r.id) as unknown as { dst: string; label: string }[];
    return { ...r, meta: safeJsonObject(r.meta_json), related: rels };
  });
}

export interface SearchHitWithLifecycle extends SearchHit {
  lifecycle_status?: LifecycleStatus;
  superseded_by?: string | null;
  canonical_title?: string | null;
}

export interface SearchResponse {
  query: string;
  mode: "ontology_boosted" | "raw_bm25";
  routedDomains: string[];
  routedEntities: string[];
  expandedTerms: string[];
  totalMatchedDocs: number;
  hits: SearchHitWithLifecycle[];
  relatedNodes: { id: string; rel: string; title: string }[];
  returnedTokens: number;
  fullDocsTokens: number;
  tokenSavingsPct: number;
  elapsedMs: number;
  completeness: string;
}

interface ChannelRow {
  cid: number;
  artifact_id: string;
  domain: string;
  entity_id: string | null;
  sc: number;
}

interface SearchArtRow {
  id: string;
  title: string;
  kind: string;
  category: string;
  domain: string;
  entity_id: string | null;
  uri: string;
  parsed_chars: number;
  sensitivity: string;
  lifecycle_status: LifecycleStatus;
  superseded_by: string | null;
  canonical_title: string | null;
  entity_name: string | null;
}

interface ChunkTextRow {
  heading: string;
  raw_text: string;
  est_tokens: number;
}

export function searchKb(
  db: DatabaseSync,
  query: string,
  opts: {
    domain?: string;
    entityId?: string;
    limit?: number;
    mode?: "ontology_boosted" | "raw_bm25";
    scope?: AccessScope;
    includeLegacy?: boolean;
    includeSuperseded?: boolean;
    includeDrafts?: boolean;
  } = {},
): SearchResponse {
  const t0 = performance.now();
  const limit = Math.max(1, Math.min(opts.limit ?? 8, 30));
  const mode = opts.mode ?? "ontology_boosted";
  const scope = normalizeQueryScope(opts.scope);
  const lifeFilter: LifecycleFilterOpts = {
    includeLegacy: opts.includeLegacy,
    includeSuperseded: opts.includeSuperseded,
    includeDrafts: opts.includeDrafts,
  };
  const toks = uniqueQueryTokens(query);
  if (!toks.length) {
    return {
      query,
      mode,
      routedDomains: [],
      routedEntities: [],
      expandedTerms: [],
      totalMatchedDocs: 0,
      hits: [],
      relatedNodes: [],
      returnedTokens: 0,
      fullDocsTokens: 0,
      tokenSavingsPct: 0,
      elapsedMs: 0,
      completeness: "空查询",
    };
  }

  const noiseDocs = new Set<string>();
  for (const r of db
    .prepare("SELECT target_key FROM human_overrides WHERE verdict = 'noise'")
    .all() as unknown as { target_key: string }[]) {
    const k = String(r.target_key);
    if (k.startsWith("doc:")) noiseDocs.add(k.slice(4));
    else if (k.startsWith("artifact:")) noiseDocs.add(k.slice(9));
  }

  const routedDomains = new Set<string>();
  const routedEntities = new Set<string>();
  const ql = query.trim().toLowerCase();
  if (mode === "ontology_boosted") {
    const ents = db
      .prepare(
        `SELECT id, domain, name, aliases_json FROM entities WHERE domain != 'archive:legacy' AND ${entityScopeClause("", scope)}`,
      )
      .all() as unknown as { id: string; domain: string; name: string; aliases_json: string }[];
    for (const e of ents) {
      const aliases = safeJsonStringArray(e.aliases_json);
      const nameL = String(e.name).toLowerCase();
      const nameHit =
        ql.length >= 2 &&
        (/^[a-z0-9._\-\s]+$/.test(ql)
          ? ql.length >= 4
            ? nameL.includes(ql)
            : aliasMatchesQuery(nameL, ql)
          : nameL.includes(ql));
      if (nameHit || aliases.some((a) => aliasMatchesQuery(ql, a))) {
        routedDomains.add(e.domain);
        routedEntities.add(e.id);
      }
    }
  }

  const runChannel = (ftsExpr: string, cap = 160): ChannelRow[] => {
    if (!ftsExpr) return [];
    const where = ["chunks_fts MATCH ?", scopeClause("a", scope), lifecycleClause("a", lifeFilter)];
    const args: SQLInputValue[] = [ftsExpr];
    if (opts.domain) {
      where.push("a.domain = ?");
      args.push(opts.domain);
    }
    if (opts.entityId) {
      where.push("a.entity_id = ?");
      args.push(opts.entityId);
    }
    return db
      .prepare(`
        SELECT c.cid, c.artifact_id, a.domain, a.entity_id, bm25(chunks_fts, 4.5, 1.0) AS sc
        FROM chunks_fts
        JOIN chunks c ON c.cid = chunks_fts.rowid
        JOIN artifacts a ON a.id = c.artifact_id
        WHERE ${where.join(" AND ")}
        ORDER BY sc ASC
        LIMIT ?
      `)
      .all(...args, cap) as unknown as ChannelRow[];
  };

  const primaryExpr = buildFtsQuery(query);
  let primaryRows = runChannel(primaryExpr, 180);
  if (primaryRows.length === 0 && scope === "owner") {
    const looseExpr = toks.map((t) => `"${t.replace(/"/g, '""')}"`).join(" OR ");
    if (looseExpr && looseExpr !== primaryExpr) primaryRows = runChannel(looseExpr, 120);
  }
  const expandedTerms = mode === "ontology_boosted" ? expandQuerySynonyms(query) : [];
  const semanticExpr = expandedTerms.length ? buildFtsQuery(expandedTerms.join(" ")) : "";
  const semanticRows = semanticExpr ? runChannel(semanticExpr, 90) : [];

  const RRF_K = 60;
  const fused = new Map<string, { cid: number; score: number; boosted: boolean }>();

  const foldChannel = (rows: ChannelRow[], weight: number) => {
    const seen = new Set<string>();
    let rank = 0;
    for (const r of rows) {
      if (noiseDocs.has(r.artifact_id) || seen.has(r.artifact_id)) continue;
      seen.add(r.artifact_id);
      rank++;
      let mult = 1.0;
      let boosted = false;
      if (mode === "ontology_boosted") {
        if (r.domain === "archive:legacy" && opts.domain !== "archive:legacy") {
          mult = 0.45;
        } else if (r.domain === "ref:external" && opts.domain !== "ref:external") {
          if ((r.entity_id && routedEntities.has(r.entity_id)) || (opts.entityId && opts.entityId === r.entity_id)) {
            mult = 1.65;
            boosted = true;
          } else {
            mult = 0.72;
          }
        } else if (routedDomains.size > 0) {
          if (r.entity_id && routedEntities.has(r.entity_id)) {
            mult = 1.65;
            boosted = true;
          } else if (routedDomains.has(r.domain)) {
            mult = 1.35;
            boosted = true;
          } else if (r.domain === "study:tradition" && !routedDomains.has("study:tradition")) {
            mult = 0.62;
          }
        }
      }
      const add = (weight / (RRF_K + rank)) * mult;
      const prev = fused.get(r.artifact_id);
      if (!prev) fused.set(r.artifact_id, { cid: Number(r.cid), score: add, boosted });
      else {
        prev.score += add;
        if (boosted) prev.boosted = true;
      }
    }
  };

  foldChannel(primaryRows, 1.0);
  if (semanticRows.length) foldChannel(semanticRows, 0.35);

  const ranked = [...fused.entries()].sort((a, b) => b[1].score - a[1].score);

  const getArt = db.prepare(`
    SELECT a.id, a.title, a.kind, a.category, a.domain, a.entity_id, a.uri, a.parsed_chars, a.sensitivity,
           a.lifecycle_status, a.superseded_by, c.title AS canonical_title, e.name AS entity_name
    FROM artifacts a
    LEFT JOIN artifacts c ON c.id = a.superseded_by
    LEFT JOIN entities e ON e.id = a.entity_id AND ${entityScopeClause("e", scope)}
    WHERE a.id = ? AND ${scopeClause("a", scope)} AND ${lifecycleClause("a", lifeFilter)}
  `);
  const getChunk = db.prepare(`SELECT heading, raw_text, est_tokens FROM chunks WHERE cid = ?`);

  const hits: SearchHitWithLifecycle[] = [];
  let returnedTokens = 0;
  let fullDocsTokens = 0;

  for (const [aid, info] of ranked) {
    if (hits.length >= limit) break;
    const a = getArt.get(aid) as unknown as SearchArtRow | undefined;
    const ch = getChunk.get(info.cid) as unknown as ChunkTextRow | undefined;
    if (!a || !ch) continue;
    const snippet = String(ch.raw_text).replace(/\s+/g, " ").slice(0, 260);
    const est = estimateTokens(`${a.title} ${ch.heading} ${snippet}`);
    returnedTokens += est;
    fullDocsTokens += Math.ceil(Number(a.parsed_chars) * 0.62);
    hits.push({
      artifact_id: a.id,
      title: a.title,
      kind: a.kind,
      category: a.category,
      domain: a.domain,
      entity_id: a.entity_id,
      entity_name: a.entity_name ?? null,
      uri: a.uri,
      heading: ch.heading,
      snippet,
      score: Math.round(info.score * 10000) / 100,
      boosted: info.boosted,
      chunk_id: info.cid,
      est_tokens: est,
      lifecycle_status: a.lifecycle_status,
      superseded_by: a.superseded_by ?? null,
      canonical_title: a.canonical_title ?? null,
    });
  }

  const relatedNodes: { id: string; rel: string; title: string }[] = [];
  const seenRel = new Set(hits.map((h) => h.artifact_id));
  const edgeStmt = db.prepare(
    `SELECT src, dst, rel FROM graph_edges WHERE (src = ? OR dst = ?) AND rel IN ('links_to','collaborates_on') LIMIT 6`,
  );
  // Gate 2: relatedNodes graph walk MUST enforce BOTH scopeClause AND lifecycleClause on artifact nodes
  const relLabelStmt = db.prepare(`
    SELECT COALESCE(
      (SELECT title FROM artifacts WHERE id = ? AND ${scopeClause("", scope)} AND ${lifecycleClause("", lifeFilter)}),
      (SELECT name FROM entities WHERE id = ? AND ${entityScopeClause("", scope)})
    ) AS label
  `);
  for (const h of hits.slice(0, 2)) {
    for (const e of edgeStmt.all(h.artifact_id, h.artifact_id) as unknown as {
      src: string;
      dst: string;
      rel: string;
    }[]) {
      const other = e.src === h.artifact_id ? e.dst : e.src;
      if (seenRel.has(other)) continue;
      seenRel.add(other);
      const oa = relLabelStmt.get(other, other) as unknown as { label: string | null } | undefined;
      if (oa?.label) relatedNodes.push({ id: other, rel: e.rel, title: oa.label });
    }
  }

  const tokenSavingsPct =
    fullDocsTokens > 0 ? Math.max(0, Math.round((1 - returnedTokens / fullDocsTokens) * 100)) : 0;
  const completeness =
    ranked.length === 0
      ? "没找到（0 篇命中）"
      : ranked.length > hits.length
        ? `部分（共 ${ranked.length} 篇命中，返回前 ${hits.length} 篇的精准段落，省 ${tokenSavingsPct}% token）`
        : `有据（全部 ${hits.length} 篇命中，省 ${tokenSavingsPct}% token）`;

  return {
    query,
    mode,
    routedDomains: [...routedDomains],
    routedEntities: [...routedEntities],
    expandedTerms,
    totalMatchedDocs: ranked.length,
    hits,
    relatedNodes: relatedNodes.slice(0, 6),
    returnedTokens,
    fullDocsTokens,
    tokenSavingsPct,
    elapsedMs: Math.round((performance.now() - t0) * 10) / 10,
    completeness,
  };
}

export function readChunk(db: DatabaseSync, artifactId: string, chunkId?: number, scope: AccessScope = "owner") {
  const effScope = normalizeQueryScope(scope);
  const art = db
    .prepare(`
      SELECT a.id, a.title, a.uri, a.domain, a.parsed_chars, a.headings_json,
             a.lifecycle_status, a.superseded_by, c.title AS canonical_title
      FROM artifacts a
      LEFT JOIN artifacts c ON c.id = a.superseded_by
      WHERE a.id = ? AND ${scopeClause("a", effScope)}
    `)
    .get(artifactId) as unknown as OutlineArtRow | undefined;
  if (!art) {
    return {
      markdown: `未找到原件: ${artifactId}`,
      estTokens: 10,
      fullDocTokens: 0,
      outline: [] as string[],
      lifecycle_status: null as LifecycleStatus | null,
      superseded_by: null as string | null,
      canonical_title: null as string | null,
    };
  }
  const outline = safeJsonStringArray(art.headings_json);
  const fullDocTokens = Math.ceil(Number(art.parsed_chars) * 0.62);
  const chunks = (
    chunkId != null
      ? db.prepare("SELECT cid, ord, heading, raw_text FROM chunks WHERE artifact_id = ? AND cid = ?").all(artifactId, chunkId)
      : db.prepare("SELECT cid, ord, heading, raw_text FROM chunks WHERE artifact_id = ? ORDER BY ord ASC LIMIT 2").all(artifactId)
  ) as unknown as { cid: number; ord: number; heading: string; raw_text: string }[];
  const body = chunks.map((c) => `### [chunk#${c.cid}] ${c.heading}\n${c.raw_text}`).join("\n\n");
  const prefix = formatLifecyclePrefix(art.lifecycle_status, art.canonical_title, art.superseded_by);
  const markdown = `# ${prefix}L2 精准切片：${art.title}\n- 来源: \`${art.uri}\`\n- 大纲节数: ${outline.length}\n\n${body}`;
  return {
    markdown,
    estTokens: estimateTokens(markdown),
    fullDocTokens,
    outline,
    lifecycle_status: art.lifecycle_status,
    superseded_by: art.superseded_by ?? null,
    canonical_title: art.canonical_title ?? null,
  };
}

export function getFullDocument(db: DatabaseSync, artifactId: string) {
  const art = db
    .prepare(`
      SELECT a.*, e.name AS entity_name
      FROM artifacts a LEFT JOIN entities e ON e.id = a.entity_id
      WHERE a.id = ?
    `)
    .get(artifactId) as unknown as (Record<string, unknown> & { headings_json?: string }) | undefined;
  if (!art) return null;
  const chunks = db
    .prepare("SELECT cid, ord, heading, raw_text FROM chunks WHERE artifact_id = ? ORDER BY ord ASC LIMIT 24")
    .all(artifactId) as unknown as { cid: number; ord: number; heading: string; raw_text: string }[];
  let text = chunks.map((c) => c.raw_text).join("\n\n");
  const truncated = text.length > 36_000 || chunks.length === 24;
  if (text.length > 36_000) {
    text = text.slice(0, 36_000) + "\n\n…（控制台预览已截断，完整内容请点上方在本地打开）";
  }
  return { ...art, headings: safeJsonStringArray(art.headings_json), text, truncated };
}

export interface ClaimQueryRow {
  id: number;
  domain: string;
  entity_id: string | null;
  entity_name: string | null;
  topic: string;
  text: string;
  status: string;
  doc_date: string;
  superseded_by: string | null;
  source_artifact: string | null;
  human_locked: number;
  sensitivity: string;
  updated_at: string;
}

export function queryClaims(
  db: DatabaseSync,
  topic: string,
  includeRejected = true,
  opts: {
    status?: string;
    domain?: string;
    entityId?: string;
    scope?: AccessScope;
    limit?: number;
    includeLegacy?: boolean;
    includeSuperseded?: boolean;
    includeDrafts?: boolean;
  } = {},
): ClaimQueryRow[] {
  const effScope = normalizeQueryScope(opts.scope);
  const where = [scopeClause("c", effScope), optionalArtifactLifecycleClause("c.source_artifact", "a", opts)];
  const args: SQLInputValue[] = [];
  if (opts.entityId) {
    where.push("c.entity_id = ?");
    args.push(opts.entityId);
  }
  if (topic.trim()) {
    const like = `%${topic.trim()}%`;
    where.push("(c.topic LIKE ? OR c.text LIKE ? OR IFNULL(e.name,'') LIKE ?)");
    args.push(like, like, like);
  }
  if (opts.status) {
    where.push("c.status = ?");
    args.push(opts.status);
  } else if (!includeRejected) {
    where.push("c.status = 'active'");
  }
  if (opts.domain) {
    where.push("c.domain = ?");
    args.push(opts.domain);
  }
  const lim = Math.max(1, Math.min(opts.limit ?? 120, 400));
  return db
    .prepare(`
      SELECT c.id, c.domain, c.entity_id, e.name AS entity_name, c.topic, c.text, c.status, c.doc_date, c.superseded_by, c.source_artifact, c.human_locked, c.sensitivity, c.updated_at
      FROM claims c
      LEFT JOIN artifacts a ON a.id = c.source_artifact
      LEFT JOIN entities e ON e.id = c.entity_id AND ${entityScopeClause("e", effScope)}
      WHERE ${where.join(" AND ")}
      ORDER BY CASE c.status WHEN 'disputed' THEN 0 WHEN 'superseded' THEN 1 WHEN 'active' THEN 2 WHEN 'hypothesis' THEN 3 ELSE 4 END, c.doc_date DESC, c.id DESC
      LIMIT ?
    `)
    .all(...args, lim) as unknown as ClaimQueryRow[];
}

export interface ViewQueryRow {
  id: number;
  view_key: string | null;
  domain: string;
  entity_id: string | null;
  entity_name: string | null;
  observer: string;
  topic: string;
  text: string;
  source_artifact: string | null;
  sensitivity: string;
}

export function queryViews(
  db: DatabaseSync,
  topic?: string,
  opts: { observer?: string; domain?: string; scope?: AccessScope; limit?: number } = {},
): ViewQueryRow[] {
  const effScope = normalizeQueryScope(opts.scope);
  const where = [scopeClause("v", effScope)];
  const args: SQLInputValue[] = [];
  if (topic?.trim()) {
    const like = `%${topic.trim()}%`;
    where.push("(v.topic LIKE ? OR v.text LIKE ? OR v.observer LIKE ?)");
    args.push(like, like, like);
  }
  if (opts.observer) {
    where.push("v.observer = ?");
    args.push(opts.observer);
  }
  if (opts.domain) {
    where.push("v.domain = ?");
    args.push(opts.domain);
  }
  const lim = Math.max(1, Math.min(opts.limit ?? 120, 300));
  return db
    .prepare(`
      SELECT v.*, e.name AS entity_name
      FROM views v LEFT JOIN entities e ON e.id = v.entity_id AND ${entityScopeClause("e", effScope)}
      WHERE ${where.join(" AND ")}
      ORDER BY v.id DESC LIMIT ?
    `)
    .all(...args, lim) as unknown as ViewQueryRow[];
}

export interface TimelineEventRow {
  id: number;
  event_key: string | null;
  kind: string;
  domain: string;
  entity_id: string | null;
  entity_name: string | null;
  ts: string;
  agent: string;
  summary: string;
  artifact_id: string | null;
  artifact_title: string | null;
  decision_cues: number;
  sensitivity: string;
}

export function getTimeline(
  db: DatabaseSync,
  opts: {
    kind?: string;
    agent?: string;
    domain?: string;
    entityId?: string;
    decisionsOnly?: boolean;
    q?: string;
    scope?: AccessScope;
    limit?: number;
    includeLegacy?: boolean;
    includeSuperseded?: boolean;
    includeDrafts?: boolean;
  } = {},
) {
  const effScope = normalizeQueryScope(opts.scope);
  const where = [scopeClause("ev", effScope), optionalArtifactLifecycleClause("ev.artifact_id", "a", opts)];
  const args: SQLInputValue[] = [];
  if (opts.kind) {
    where.push("ev.kind = ?");
    args.push(opts.kind);
  }
  if (opts.agent) {
    where.push("ev.agent = ?");
    args.push(opts.agent);
  }
  if (opts.domain) {
    where.push("ev.domain = ?");
    args.push(opts.domain);
  }
  if (opts.entityId) {
    where.push("ev.entity_id = ?");
    args.push(opts.entityId);
  }
  if (opts.decisionsOnly) where.push("(ev.kind = 'decision' OR ev.decision_cues > 0)");
  if (opts.q?.trim()) {
    const like = `%${opts.q.trim()}%`;
    where.push("(ev.summary LIKE ? OR ev.agent LIKE ? OR IFNULL(e.name,'') LIKE ?)");
    args.push(like, like, like);
  }
  const lim = Math.max(1, Math.min(opts.limit ?? 150, 500));
  const entSc = entityScopeClause("e", effScope);
  const artSc = scopeClause("a", effScope);
  const total = Number(
    (
      db
        .prepare(
          `SELECT COUNT(*) AS n
           FROM events ev
           LEFT JOIN artifacts a ON a.id = ev.artifact_id
           LEFT JOIN entities e ON e.id = ev.entity_id AND ${entSc}
           WHERE ${where.join(" AND ")}`,
        )
        .get(...args) as unknown as CountRow | undefined
    )?.n ?? 0,
  );
  const items = db
    .prepare(`
      SELECT ev.*, e.name AS entity_name,
             CASE WHEN a.id IS NOT NULL AND ${artSc} THEN a.title ELSE NULL END AS artifact_title
      FROM events ev
      LEFT JOIN artifacts a ON a.id = ev.artifact_id
      LEFT JOIN entities e ON e.id = ev.entity_id AND ${entSc}
      WHERE ${where.join(" AND ")}
      ORDER BY ev.ts DESC, ev.id DESC
      LIMIT ?
    `)
    .all(...args, lim) as unknown as TimelineEventRow[];
  const lines = [
    `# 全局事件与决策时间线（返回 ${items.length} / 共 ${total} 条）`,
    ...items
      .slice(0, 40)
      .map(
        (ev) =>
          `- \`${ev.ts}\` [${ev.agent || ev.kind}/${ev.kind}]${ev.decision_cues > 0 ? " ★决策" : ""} (${ev.entity_name ?? ev.domain}) ${String(ev.summary).slice(0, 120)}${ev.artifact_id ? ` \`${ev.artifact_id}\`` : ""}`,
      ),
  ];
  const markdown = lines.join("\n");
  return { total, items, markdown, estTokens: estimateTokens(markdown) };
}

function runSyncWriteTx<T>(db: DatabaseSync, fn: () => T): T {
  const ownTx = !db.isTransaction;
  if (ownTx) db.exec("BEGIN IMMEDIATE;");
  try {
    const out = fn();
    if (ownTx && db.isTransaction) db.exec("COMMIT;");
    return out;
  } catch (e) {
    if (ownTx && db.isTransaction) {
      try { db.exec("ROLLBACK;"); } catch { /* ignore */ }
    }
    throw e;
  }
}

export function deleteHumanOverride(db: DatabaseSync, targetKey: string) {
  return runSyncWriteTx(db, () => {
    db.prepare("DELETE FROM human_overrides WHERE target_key = ?").run(targetKey);
    if (targetKey.startsWith("claim:")) {
      const cid = Number(targetKey.slice(6));
      if (Number.isFinite(cid)) db.prepare("UPDATE claims SET human_locked = 0 WHERE id = ?").run(cid);
    }
    return { ok: true, deleted: targetKey };
  });
}

export function addEntityAlias(db: DatabaseSync, entityId: string, newAlias: string) {
  const clean = newAlias.trim();
  if (!clean) return { ok: false, error: "empty alias" };
  return runSyncWriteTx(db, () => {
    const row = db.prepare("SELECT aliases_json FROM entities WHERE id = ?").get(entityId) as unknown as
      | { aliases_json: string }
      | undefined;
    if (!row) return { ok: false, error: "entity not found" };
    const arr = safeJsonStringArray(row.aliases_json);
    if (!arr.some((a) => a.toLowerCase() === clean.toLowerCase())) arr.push(clean);
    const now = new Date().toISOString();
    db.prepare("UPDATE entities SET aliases_json = ?, source = 'human', updated_at = ? WHERE id = ?").run(
      JSON.stringify(arr),
      now,
      entityId,
    );
    return { ok: true, entityId, aliases: arr };
  });
}

export function mergeEntities(db: DatabaseSync, sourceId: string, targetId: string) {
  if (!sourceId || !targetId || sourceId === targetId) return { ok: false, error: "invalid merge pair" };
  return runSyncWriteTx(db, () => {
    const src = db.prepare("SELECT * FROM entities WHERE id = ?").get(sourceId) as unknown as EntityRecord | undefined;
    const dst = db.prepare("SELECT * FROM entities WHERE id = ?").get(targetId) as unknown as EntityRecord | undefined;
    if (!src || !dst) return { ok: false, error: "entity not found" };
    const now = new Date().toISOString();

    const mergedAliases = new Set<string>(safeJsonStringArray(dst.aliases_json));
    mergedAliases.add(String(src.name));
    for (const al of safeJsonStringArray(src.aliases_json)) mergedAliases.add(String(al));

    db.prepare("UPDATE entities SET aliases_json = ?, source = 'human', updated_at = ? WHERE id = ?").run(
      JSON.stringify([...mergedAliases]),
      now,
      targetId,
    );
    db.prepare("UPDATE artifacts SET entity_id = ? WHERE entity_id = ?").run(targetId, sourceId);
    db.prepare("UPDATE chunks SET entity_id = ? WHERE entity_id = ?").run(targetId, sourceId);
    db.prepare("UPDATE events SET entity_id = ? WHERE entity_id = ?").run(targetId, sourceId);
    db.prepare("UPDATE claims SET entity_id = ? WHERE entity_id = ?").run(targetId, sourceId);
    db.prepare("UPDATE views SET entity_id = ? WHERE entity_id = ?").run(targetId, sourceId);
    db.prepare("UPDATE OR IGNORE graph_edges SET src = ? WHERE src = ?").run(targetId, sourceId);
    db.prepare("DELETE FROM graph_edges WHERE src = ?").run(sourceId);
    db.prepare("UPDATE OR IGNORE graph_edges SET dst = ? WHERE dst = ?").run(targetId, sourceId);
    db.prepare("DELETE FROM graph_edges WHERE dst = ?").run(sourceId);
    db.prepare("DELETE FROM graph_edges WHERE src = dst").run();
    db.prepare("DELETE FROM entities WHERE id = ?").run(sourceId);
    db.prepare(`
      INSERT OR REPLACE INTO human_overrides(target_key, target_kind, verdict, reassign_entity, note, updated_at)
      VALUES(?, 'entity_merge', 'merged', ?, ?, ?)
    `).run(`merge:${sourceId}`, targetId, `${src.name} -> ${dst.name}`, now);
    db.prepare(`
      INSERT OR IGNORE INTO events(event_key, kind, domain, entity_id, ts, agent, summary, artifact_id, decision_cues, sensitivity)
      VALUES(?, 'decision', ?, ?, ?, 'human', ?, NULL, 1, ?)
    `).run(
      `merge:${sourceId}:${targetId}:${now}`,
      dst.domain,
      targetId,
      now.slice(0, 16).replace("T", " "),
      `跨源实体合并：${src.name} (${sourceId}) -> ${dst.name} (${targetId})`,
      domainDefaultSensitivity(String(dst.domain)),
    );
    return { ok: true, sourceId, targetId, aliases: [...mergedAliases] };
  });
}

export function saveHumanOverride(
  db: DatabaseSync,
  o: {
    targetKey: string;
    targetKind: string;
    verdict: string;
    reassignEntity?: string;
    claimStatus?: string;
    note?: string;
  },
) {
  return runSyncWriteTx(db, () => {
    const now = new Date().toISOString();
    db.prepare(`
      INSERT OR REPLACE INTO human_overrides(target_key, target_kind, verdict, reassign_entity, claim_status, note, updated_at)
      VALUES(?, ?, ?, ?, ?, ?, ?)
    `).run(o.targetKey, o.targetKind, o.verdict, o.reassignEntity || null, o.claimStatus || null, o.note || "", now);

    if ((o.targetKey.startsWith("doc:") || o.targetKey.startsWith("artifact:")) && o.reassignEntity) {
      const aid = o.targetKey.replace(/^(doc|artifact):/, "");
      const ent = db.prepare("SELECT domain FROM entities WHERE id = ?").get(o.reassignEntity) as unknown as
        | { domain: string }
        | undefined;
      if (ent) {
        const cur = db.prepare("SELECT kind, sensitivity FROM artifacts WHERE id = ?").get(aid) as unknown as
          | { kind: string; sensitivity: string }
          | undefined;
        const nextSens =
          cur?.kind === "feishu_dm" || cur?.sensitivity === "private_self"
            ? "private_self"
            : domainDefaultSensitivity(String(ent.domain));
        db.prepare("UPDATE artifacts SET entity_id = ?, domain = ?, sensitivity = ? WHERE id = ?").run(
          o.reassignEntity,
          ent.domain,
          nextSens,
          aid,
        );
        db.prepare("UPDATE chunks SET entity_id = ?, domain = ? WHERE artifact_id = ?").run(
          o.reassignEntity,
          ent.domain,
          aid,
        );
        // Keep derived claims/views/events aligned with the reassigned artifact's boundary (never downgrading private_self).
        db.prepare(
          `UPDATE claims SET entity_id = ?, domain = ?, sensitivity = CASE WHEN sensitivity = 'private_self' THEN 'private_self' ELSE ? END WHERE source_artifact = ?`,
        ).run(o.reassignEntity, ent.domain, nextSens, aid);
        db.prepare(
          `UPDATE views SET entity_id = ?, domain = ?, sensitivity = CASE WHEN sensitivity = 'private_self' THEN 'private_self' ELSE ? END WHERE source_artifact = ?`,
        ).run(o.reassignEntity, ent.domain, nextSens, aid);
        db.prepare(
          `UPDATE events SET entity_id = ?, domain = ?, sensitivity = CASE WHEN sensitivity = 'private_self' OR kind = 'feishu_dm' THEN 'private_self' ELSE ? END WHERE artifact_id = ?`,
        ).run(o.reassignEntity, ent.domain, nextSens, aid);
      }
    }
    if (o.targetKey.startsWith("claim:")) {
      const cid = Number(o.targetKey.slice(6));
      if (Number.isFinite(cid)) {
        const nextStatus = o.claimStatus || (o.verdict === "noise" ? "rejected" : o.verdict === "ok" ? "active" : null);
        if (nextStatus) {
          db.prepare("UPDATE claims SET status = ?, human_locked = 1, updated_at = ? WHERE id = ?").run(
            nextStatus,
            now,
            cid,
          );
        }
      }
    }
    let evDomain = "work:untread";
    let evSens = "public_work";
    if (o.targetKey.startsWith("doc:") || o.targetKey.startsWith("artifact:")) {
      const aid = o.targetKey.replace(/^(doc|artifact):/, "");
      const aRow = db.prepare("SELECT kind, domain, sensitivity FROM artifacts WHERE id = ?").get(aid) as unknown as
        | { kind: string; domain: string; sensitivity: string }
        | undefined;
      if (aRow) {
        if (aRow.kind === "feishu_dm" || aRow.sensitivity === "private_self") {
          evDomain = aRow.domain;
          evSens = "private_self";
        } else if (!String(aRow.domain).startsWith("work:")) {
          evDomain = aRow.domain;
          evSens = aRow.sensitivity || domainDefaultSensitivity(aRow.domain);
        }
      }
    } else if (o.targetKey.startsWith("claim:")) {
      const cid = Number(o.targetKey.slice(6));
      if (Number.isFinite(cid)) {
        const cRow = db.prepare("SELECT domain, sensitivity FROM claims WHERE id = ?").get(cid) as unknown as
          | { domain: string; sensitivity: string }
          | undefined;
        if (cRow) {
          if (cRow.sensitivity === "private_self" || cRow.domain === "study:personal") {
            evDomain = cRow.domain;
            evSens = "private_self";
          } else if (!String(cRow.domain).startsWith("work:")) {
            evDomain = cRow.domain;
            evSens = cRow.sensitivity || domainDefaultSensitivity(cRow.domain);
          }
        }
      }
    }
    db.prepare(`
      INSERT OR IGNORE INTO events(event_key, kind, domain, entity_id, ts, agent, summary, artifact_id, decision_cues, sensitivity)
      VALUES(?, 'decision', ?, NULL, ?, 'human', ?, NULL, 1, ?)
    `).run(
      `override:${o.targetKey}:${now}`,
      evDomain,
      now.slice(0, 16).replace("T", " "),
      `人工核验 ${o.targetKey} -> ${o.verdict}${o.note ? ` (${o.note})` : ""}`,
      evSens,
    );
    return { ok: true, updatedAt: now };
  });
}

export interface McpCallRow {
  id: number;
  ts: string;
  client: string;
  tool: string;
  args_json: string;
  latency_ms: number;
  hit_count: number;
  returned_tokens: number;
  full_docs_tokens: number;
  saved_tokens: number;
  routed_domains: string;
  top_titles: string;
  is_zero_hit: number;
}

export function getMcpTelemetry(db: DatabaseSync) {
  const agg = db
    .prepare(`
      SELECT COUNT(*) AS total_calls,
        COALESCE(SUM(saved_tokens), 0) AS total_saved_tokens,
        COALESCE(SUM(returned_tokens), 0) AS total_returned_tokens,
        COALESCE(ROUND(AVG(latency_ms), 1), 0) AS avg_latency_ms,
        COALESCE(SUM(is_zero_hit), 0) AS zero_hits
      FROM mcp_calls
    `)
    .get() as unknown as Record<string, number> | undefined;
  const recent = db
    .prepare("SELECT * FROM mcp_calls ORDER BY id DESC LIMIT 40")
    .all() as unknown as McpCallRow[];
  const byTool = db
    .prepare(
      "SELECT tool, COUNT(*) AS calls, COALESCE(SUM(saved_tokens), 0) AS saved FROM mcp_calls GROUP BY tool ORDER BY calls DESC",
    )
    .all() as unknown as { tool: string; calls: number; saved: number }[];
  return {
    summary: agg ?? {
      total_calls: 0,
      total_saved_tokens: 0,
      total_returned_tokens: 0,
      avg_latency_ms: 0,
      zero_hits: 0,
    },
    byTool,
    recent,
  };
}

// --- Wave 1 Read-Only Curation, Detail, Blob, L3 Candidate & Gate 1 Evidence Bundle Queries ---

interface RawDocSummaryRow {
  id: string;
  entity_id: string | null;
  domain: string;
  kind: string;
  title: string;
  uri: string;
  doc_class: string;
  lifecycle_status: string;
  lifecycle_source: string;
  superseded_by: string | null;
  doc_family_id: string;
  version_label: string;
  family_count: number;
  in_place_count: number;
  pin_canonical: number;
  inbox_state: string;
  classification_source: string;
  entity_confidence: number;
  vault_status: string;
  blob_mime: string;
  original_bytes: number;
  mtime: number;
}

interface RawDocDetailRow extends RawDocSummaryRow {
  category: string;
  mount_id: string;
  summary: string;
  parse_status: string;
  parse_note: string;
  sensitivity: string;
  origin_node: string;
  doc_class_confidence: number;
  classification_reason: string;
  blob_key: string;
  blob_sha256: string;
  blob_encoding: string;
  blob_bytes: number;
}

function mapRawSummary(r: RawDocSummaryRow): KbDocSummaryRow {
  const familyCount = Math.max(1, Number(r.family_count ?? 1));
  const extraInPlace = Math.max(0, Number(r.in_place_count ?? 0));
  return {
    id: r.id,
    entity_id: r.entity_id ?? null,
    domain: r.domain,
    kind: r.kind,
    title: r.title,
    uri: r.uri,
    doc_class: (r.doc_class || "research_ref") as DocClass,
    lifecycle_status: (r.lifecycle_status || "canonical") as LifecycleStatus,
    lifecycle_source: (r.lifecycle_source === "human" ? "human" : "auto") as LifecycleSource,
    superseded_by: r.superseded_by ?? null,
    doc_family_id: r.doc_family_id || "",
    version_label: r.version_label || "",
    version_count: Math.max(1, familyCount + extraInPlace),
    pin_canonical: Number(r.pin_canonical ?? 0) === 1,
    inbox_state: (r.inbox_state || "none") as InboxState,
    classification_source: (r.classification_source || "l2_rule") as ClassificationSource,
    entity_confidence: Number(r.entity_confidence ?? 1),
    vault_status: (r.vault_status || "none") as VaultStatus,
    blob_mime: r.blob_mime || "",
    original_bytes: Math.max(0, Math.trunc(Number(r.original_bytes ?? 0))),
    mtime: Math.trunc(Number(r.mtime ?? 0)),
  };
}

function summarySelectColumns(effScope: AccessScope): string {
  const famScope = scopeClause("f", effScope);
  return `
    a.id, a.entity_id, a.domain, a.kind, a.title, a.uri,
    a.doc_class, a.lifecycle_status, a.lifecycle_source, a.superseded_by,
    a.doc_family_id, a.version_label,
    CASE
      WHEN a.doc_family_id != '' THEN (SELECT COUNT(*) FROM artifacts f WHERE f.doc_family_id = a.doc_family_id AND ${famScope})
      ELSE 1
    END AS family_count,
    (SELECT COUNT(*) FROM artifact_versions av WHERE av.artifact_id = a.id AND (a.blob_sha256 = '' OR av.blob_sha256 != a.blob_sha256)) AS in_place_count,
    EXISTS (
      SELECT 1 FROM human_overrides ho
      WHERE ho.target_key IN ('doc:' || a.id, 'artifact:' || a.id) AND ho.pin_canonical = 1
    ) AS pin_canonical,
    a.inbox_state, a.classification_source, a.entity_confidence,
    a.vault_status, a.blob_mime, a.original_bytes, a.mtime
  `;
}

/** Read-only summary lookup for a single artifact (reused by `override.ts`, `llm-classify.ts`, and APIs). */
export function getKbDocSummaryById(
  db: DatabaseSync,
  artifactId: string,
  scope: AccessScope = "owner",
): KbDocSummaryRow | null {
  const effScope = normalizeQueryScope(scope);
  const row = db
    .prepare(`
      SELECT ${summarySelectColumns(effScope)}
      FROM artifacts a
      WHERE a.id = ? AND ${scopeClause("a", effScope)}
    `)
    .get(artifactId) as unknown as RawDocSummaryRow | undefined;
  return row ? mapRawSummary(row) : null;
}

export interface QueryKbDocsOpts {
  entityId?: string;
  domain?: string;
  docClass?: DocClass;
  lifecycle?: LifecycleStatus | "all";
  kind?: string;
  inbox?: boolean;
  q?: string;
  grouped?: boolean;
  sort?: "mtime" | "title" | "class";
  limit?: number;
  cursor?: string;
  scope?: AccessScope;
}

export interface QueryKbDocsCounts {
  canonical: number;
  draft: number;
  superseded: number;
  legacy: number;
  inbox_pending: number;
}

export interface QueryKbDocsResult {
  items: KbDocSummaryRow[];
  total: number;
  next_cursor: string | null;
  counts: QueryKbDocsCounts;
}

interface DocsCursorPayload {
  v: string | number;
  id: string;
  m?: number;
}

function encodeDocsCursor(payload: DocsCursorPayload): string {
  return Buffer.from(JSON.stringify(payload), "utf8").toString("base64url");
}

function decodeDocsCursor(raw: string | undefined): DocsCursorPayload | null {
  if (!raw || raw.length > 512) return null;
  try {
    const parsed = JSON.parse(Buffer.from(raw, "base64url").toString("utf8")) as Partial<DocsCursorPayload>;
    if (
      (typeof parsed.v === "string" || (typeof parsed.v === "number" && Number.isFinite(parsed.v))) &&
      typeof parsed.id === "string" &&
      parsed.id.length > 0
    ) {
      return {
        v: parsed.v,
        id: parsed.id,
        ...(typeof parsed.m === "number" && Number.isFinite(parsed.m) ? { m: parsed.m } : {}),
      };
    }
    return null;
  } catch {
    return null;
  }
}

/** Read-only paginated/filtered document list for `GET /api/v1/kb/docs`. */
export function queryKbDocs(db: DatabaseSync, opts: QueryKbDocsOpts = {}): QueryKbDocsResult {
  const effScope = normalizeQueryScope(opts.scope);
  const sort = opts.sort === "title" || opts.sort === "class" ? opts.sort : "mtime";
  const limit = Math.max(1, Math.min(Math.trunc(opts.limit ?? 50), 200));
  const grouped = opts.grouped !== false;
  const effectiveLifecycle: LifecycleStatus | "all" =
    opts.lifecycle !== undefined ? opts.lifecycle : opts.inbox ? "all" : "canonical";

  const baseWhere: string[] = [scopeClause("a", effScope)];
  const baseArgs: SQLInputValue[] = [];

  if (opts.entityId) {
    baseWhere.push("a.entity_id = ?");
    baseArgs.push(opts.entityId);
  }
  if (opts.domain) {
    baseWhere.push("a.domain = ?");
    baseArgs.push(opts.domain);
  }
  if (opts.docClass) {
    baseWhere.push("a.doc_class = ?");
    baseArgs.push(opts.docClass);
  }
  if (opts.kind) {
    baseWhere.push("a.kind = ?");
    baseArgs.push(opts.kind);
  }
  if (opts.q?.trim()) {
    const qTrim = opts.q.trim();
    const like = `%${qTrim}%`;
    const ftsExpr = buildFtsQuery(qTrim);
    if (ftsExpr) {
      baseWhere.push(
        "(a.title LIKE ? OR a.summary LIKE ? OR a.uri LIKE ? OR EXISTS (SELECT 1 FROM chunks_fts JOIN chunks c ON c.cid = chunks_fts.rowid WHERE c.artifact_id = a.id AND chunks_fts MATCH ?))",
      );
      baseArgs.push(like, like, like, ftsExpr);
    } else {
      baseWhere.push("(a.title LIKE ? OR a.summary LIKE ? OR a.uri LIKE ?)");
      baseArgs.push(like, like, like);
    }
  }

  // Counts computed over base filters BEFORE applying lifecycle tab / inbox filters so tab badges stay accurate
  const countsRow = db
    .prepare(`
      SELECT
        COALESCE(SUM(CASE WHEN a.lifecycle_status = 'canonical' THEN 1 ELSE 0 END), 0) AS canonical,
        COALESCE(SUM(CASE WHEN a.lifecycle_status = 'draft' THEN 1 ELSE 0 END), 0) AS draft,
        COALESCE(SUM(CASE WHEN a.lifecycle_status = 'superseded' THEN 1 ELSE 0 END), 0) AS superseded,
        COALESCE(SUM(CASE WHEN a.lifecycle_status = 'legacy' THEN 1 ELSE 0 END), 0) AS legacy,
        COALESCE(SUM(CASE WHEN a.inbox_state = 'pending' THEN 1 ELSE 0 END), 0) AS inbox_pending
      FROM artifacts a
      WHERE ${baseWhere.join(" AND ")}
    `)
    .get(...baseArgs) as unknown as QueryKbDocsCounts | undefined;

  const counts: QueryKbDocsCounts = {
    canonical: Number(countsRow?.canonical ?? 0),
    draft: Number(countsRow?.draft ?? 0),
    superseded: Number(countsRow?.superseded ?? 0),
    legacy: Number(countsRow?.legacy ?? 0),
    inbox_pending: Number(countsRow?.inbox_pending ?? 0),
  };

  const tabWhere = [...baseWhere];
  const tabArgs = [...baseArgs];
  if (opts.inbox === true) {
    tabWhere.push("a.inbox_state = 'pending'");
  }
  if (effectiveLifecycle !== "all") {
    tabWhere.push("a.lifecycle_status = ?");
    tabArgs.push(effectiveLifecycle);
  }

  const useFamilyGrouping = grouped && effectiveLifecycle === "all";
  const fromCte = useFamilyGrouping
    ? `
      WITH filtered AS (
        SELECT a.*,
          ROW_NUMBER() OVER (
            PARTITION BY CASE WHEN a.doc_family_id != '' THEN a.doc_family_id ELSE a.id END
            ORDER BY CASE a.lifecycle_status WHEN 'canonical' THEN 0 WHEN 'draft' THEN 1 WHEN 'superseded' THEN 2 ELSE 3 END,
                     a.mtime DESC, a.id ASC
          ) AS fam_rn
        FROM artifacts a
        WHERE ${tabWhere.join(" AND ")}
      )
    `
    : "";
  const sourceClause = useFamilyGrouping ? "FROM filtered a WHERE a.fam_rn = 1" : `FROM artifacts a WHERE ${tabWhere.join(" AND ")}`;

  const total = Number(
    (
      db.prepare(`${fromCte} SELECT COUNT(*) AS n ${sourceClause}`).get(...tabArgs) as unknown as
        | CountRow
        | undefined
    )?.n ?? 0,
  );

  // Keyset cursor predicate matching deterministic ORDER BY with id ASC tie-break
  const cursor = decodeDocsCursor(opts.cursor);
  const pageExtraWhere: string[] = [];
  const pageArgs: SQLInputValue[] = [...tabArgs];

  let orderBySql = "a.mtime DESC, a.id ASC";
  if (sort === "mtime") {
    orderBySql = "a.mtime DESC, a.id ASC";
    if (cursor && typeof cursor.v === "number") {
      pageExtraWhere.push("(a.mtime < ? OR (a.mtime = ? AND a.id > ?))");
      pageArgs.push(cursor.v, cursor.v, cursor.id);
    }
  } else if (sort === "title") {
    orderBySql = "a.title ASC, a.id ASC";
    if (cursor && typeof cursor.v === "string") {
      pageExtraWhere.push("(a.title > ? OR (a.title = ? AND a.id > ?))");
      pageArgs.push(cursor.v, cursor.v, cursor.id);
    }
  } else {
    orderBySql = "a.doc_class ASC, a.mtime DESC, a.id ASC";
    if (cursor && typeof cursor.v === "string") {
      const m = cursor.m ?? Number.MAX_SAFE_INTEGER;
      pageExtraWhere.push("(a.doc_class > ? OR (a.doc_class = ? AND (a.mtime < ? OR (a.mtime = ? AND a.id > ?))))");
      pageArgs.push(cursor.v, cursor.v, m, m, cursor.id);
    }
  }

  const cursorSql = pageExtraWhere.length > 0 ? ` AND ${pageExtraWhere.join(" AND ")}` : "";
  const rows = db
    .prepare(`
      ${fromCte}
      SELECT ${summarySelectColumns(effScope)}
      ${sourceClause}${cursorSql}
      ORDER BY ${orderBySql}
      LIMIT ?
    `)
    .all(...pageArgs, limit + 1) as unknown as RawDocSummaryRow[];

  const hasMore = rows.length > limit;
  const pageRows = hasMore ? rows.slice(0, limit) : rows;
  const items = pageRows.map(mapRawSummary);

  let nextCursor: string | null = null;
  if (hasMore && items.length > 0) {
    const last = items[items.length - 1]!;
    if (sort === "mtime") {
      nextCursor = encodeDocsCursor({ v: last.mtime, id: last.id });
    } else if (sort === "title") {
      nextCursor = encodeDocsCursor({ v: last.title, id: last.id });
    } else {
      nextCursor = encodeDocsCursor({ v: last.doc_class, m: last.mtime, id: last.id });
    }
  }

  return { items, total, next_cursor: nextCursor, counts };
}

export interface KbDocDetailResult {
  doc: KbDocDetailRow;
  outline: KbOutlineSectionRow[];
  preview_text: string;
  preview_truncated: boolean;
  versions: KbDocVersionRow[];
  relations: {
    family_and_exports: KbDocRelationEdge[];
    people_and_repos: KbDocRelationEdge[];
  };
  classification: {
    source: ClassificationSource;
    entity_confidence: number;
    doc_class_confidence: number;
    reason: string;
    inbox_state: InboxState;
  };
  vault: {
    stored: boolean;
    blob_key: string;
    blob_sha256: string;
    blob_encoding: BlobEncoding;
    original_bytes: number;
    blob_bytes: number;
    mime: string;
  };
}

/** Read-only document detail + outline + versions + relations for `GET /api/v1/kb/doc`. */
export function getKbDocDetail(
  db: DatabaseSync,
  artifactId: string,
  scope: AccessScope = "owner",
): KbDocDetailResult | null {
  const effScope = normalizeQueryScope(scope);
  const row = db
    .prepare(`
      SELECT ${summarySelectColumns(effScope)},
             a.category, a.mount_id, a.summary, a.parse_status, a.parse_note,
             a.sensitivity, a.origin_node, a.doc_class_confidence, a.classification_reason,
             a.blob_key, a.blob_sha256, a.blob_encoding, a.blob_bytes
      FROM artifacts a
      WHERE a.id = ? AND ${scopeClause("a", effScope)}
    `)
    .get(artifactId) as unknown as RawDocDetailRow | undefined;

  if (!row) return null;
  const summary = mapRawSummary(row);
  const doc: KbDocDetailRow = {
    ...summary,
    category: row.category,
    mount_id: row.mount_id,
    summary: row.summary || "",
    parse_status: row.parse_status || "ok",
    parse_note: row.parse_note || "",
    sensitivity: row.sensitivity || "standard",
    origin_node: row.origin_node || "local",
  };

  // Outline & preview text
  const chunks = db
    .prepare("SELECT cid, ord, heading, est_tokens, raw_text FROM chunks WHERE artifact_id = ? ORDER BY ord ASC LIMIT 120")
    .all(artifactId) as unknown as {
    cid: number;
    ord: number;
    heading: string;
    est_tokens: number;
    raw_text: string;
  }[];

  const outline: KbOutlineSectionRow[] = chunks.map((ch) => ({
    cid: Number(ch.cid),
    ord: Number(ch.ord),
    heading: ch.heading || `Section #${Number(ch.ord) + 1}`,
    est_tokens: Math.max(0, Math.trunc(Number(ch.est_tokens ?? 0))),
    preview: String(ch.raw_text || "").replace(/\s+/g, " ").trim().slice(0, 140),
  }));

  const previewChunks = chunks.slice(0, 24);
  let previewText = previewChunks.map((c) => c.raw_text).join("\n\n");
  const previewTruncated = previewText.length > 36_000 || chunks.length > 24;
  if (previewText.length > 36_000) previewText = previewText.slice(0, 36_000);

  // Versions: in-place `artifact_versions` + family siblings (strictly when doc_family_id !== "")
  const versions: KbDocVersionRow[] = [];
  const inPlaceRows = db
    .prepare(`
      SELECT version_no, blob_sha256, blob_bytes, original_bytes, mtime, title, pinned
      FROM artifact_versions
      WHERE artifact_id = ?
      ORDER BY version_no DESC, id DESC
    `)
    .all(artifactId) as unknown as {
    version_no: number;
    blob_sha256: string;
    blob_bytes: number;
    original_bytes: number;
    mtime: number;
    title: string;
    pinned: number;
  }[];

  for (const v of inPlaceRows) {
    versions.push({
      source: "in_place",
      artifact_id: row.id,
      version_no: Number(v.version_no),
      version_label: `r${Number(v.version_no)}`,
      lifecycle_status: v.blob_sha256 === row.blob_sha256 ? summary.lifecycle_status : "superseded",
      blob_sha256: v.blob_sha256,
      blob_bytes: Math.max(0, Math.trunc(Number(v.blob_bytes ?? 0))),
      original_bytes: Math.max(0, Math.trunc(Number(v.original_bytes ?? 0))),
      mtime: Math.trunc(Number(v.mtime ?? 0)),
      title: v.title || row.title,
      pinned: Number(v.pinned ?? 0) === 1,
    });
  }

  if (row.blob_sha256 && !inPlaceRows.some((v) => v.blob_sha256 === row.blob_sha256)) {
    const maxNo = inPlaceRows.reduce((m, v) => Math.max(m, Number(v.version_no ?? 0)), 0);
    versions.unshift({
      source: "in_place",
      artifact_id: row.id,
      version_no: maxNo + 1,
      version_label: summary.version_label || `r${maxNo + 1}`,
      lifecycle_status: summary.lifecycle_status,
      blob_sha256: row.blob_sha256,
      blob_bytes: Math.max(0, Math.trunc(Number(row.blob_bytes ?? 0))),
      original_bytes: summary.original_bytes,
      mtime: summary.mtime,
      title: row.title,
      pinned: summary.pin_canonical,
    });
  }

  if (row.doc_family_id) {
    const siblingRows = db
      .prepare(`
        SELECT a.id, a.version_label, a.lifecycle_status, a.blob_sha256, a.blob_bytes,
               a.original_bytes, a.mtime, a.title,
               EXISTS (
                 SELECT 1 FROM human_overrides ho
                 WHERE ho.target_key IN ('doc:' || a.id, 'artifact:' || a.id) AND ho.pin_canonical = 1
               ) AS pinned
        FROM artifacts a
        WHERE a.doc_family_id = ? AND a.id != ? AND ${scopeClause("a", effScope)}
        ORDER BY CASE a.lifecycle_status WHEN 'canonical' THEN 0 WHEN 'draft' THEN 1 WHEN 'superseded' THEN 2 ELSE 3 END,
                 a.mtime DESC, a.id ASC
      `)
      .all(row.doc_family_id, row.id) as unknown as {
      id: string;
      version_label: string;
      lifecycle_status: string;
      blob_sha256: string;
      blob_bytes: number;
      original_bytes: number;
      mtime: number;
      title: string;
      pinned: number;
    }[];
    for (const sib of siblingRows) {
      versions.push({
        source: "family_sibling",
        artifact_id: sib.id,
        version_no: null,
        version_label: sib.version_label || "",
        lifecycle_status: (sib.lifecycle_status || "superseded") as LifecycleStatus,
        blob_sha256: sib.blob_sha256 || "",
        blob_bytes: Math.max(0, Math.trunc(Number(sib.blob_bytes ?? 0))),
        original_bytes: Math.max(0, Math.trunc(Number(sib.original_bytes ?? 0))),
        mtime: Math.trunc(Number(sib.mtime ?? 0)),
        title: sib.title,
        pinned: Number(sib.pinned ?? 0) === 1,
      });
    }
  }

  // Relations from materialized `doc_relations` (strictly scope-filtered so private entities/docs never leak)
  const artSc = scopeClause("a", effScope);
  const entSc = entityScopeClause("e", effScope);

  const familyAndExportsRows = db
    .prepare(`
      SELECT r.dst_id AS id, r.rel_type, r.meta_json, a.title, a.kind, a.domain, a.lifecycle_status
      FROM doc_relations r
      JOIN artifacts a ON a.id = r.dst_id AND ${artSc}
      WHERE r.src_id = ? AND r.rel_type IN ('same_family', 'superseded_by', 'same_source_export')
      ORDER BY CASE r.rel_type WHEN 'same_source_export' THEN 0 WHEN 'superseded_by' THEN 1 ELSE 2 END, a.mtime DESC
      LIMIT 40
    `)
    .all(row.id) as unknown as {
    id: string;
    rel_type: string;
    meta_json: string;
    title: string;
    kind: string;
    domain: string;
    lifecycle_status: LifecycleStatus;
  }[];

  const family_and_exports: KbDocRelationEdge[] = familyAndExportsRows.map((r) => ({
    id: r.id,
    rel_type: r.rel_type,
    title: r.title,
    kind: r.kind,
    domain: r.domain,
    lifecycle_status: r.lifecycle_status,
    meta: safeJsonObject(r.meta_json),
  }));

  const peopleAndReposRows = db
    .prepare(`
      SELECT r.dst_id AS id, r.rel_type, r.meta_json,
             COALESCE(e.name, a.title) AS title,
             COALESCE(e.kind, a.kind) AS kind,
             COALESCE(e.domain, a.domain) AS domain,
             a.lifecycle_status AS lifecycle_status
      FROM doc_relations r
      LEFT JOIN entities e ON e.id = r.dst_id AND ${entSc}
      LEFT JOIN artifacts a ON a.id = r.dst_id AND ${artSc}
      WHERE r.src_id = ?
        AND r.rel_type IN ('authored_by', 'mentions_person', 'links_repo', 'links_to')
        AND COALESCE(e.name, a.title) IS NOT NULL
      ORDER BY r.weight DESC, r.rel_type ASC
      LIMIT 40
    `)
    .all(row.id) as unknown as {
    id: string;
    rel_type: string;
    meta_json: string;
    title: string;
    kind: string | null;
    domain: string | null;
    lifecycle_status: LifecycleStatus | null;
  }[];

  const people_and_repos: KbDocRelationEdge[] = peopleAndReposRows.map((r) => ({
    id: r.id,
    rel_type: r.rel_type,
    title: r.title,
    ...(r.kind ? { kind: r.kind } : {}),
    ...(r.domain ? { domain: r.domain } : {}),
    ...(r.lifecycle_status ? { lifecycle_status: r.lifecycle_status } : {}),
    meta: safeJsonObject(r.meta_json),
  }));

  return {
    doc,
    outline,
    preview_text: previewText,
    preview_truncated: previewTruncated,
    versions,
    relations: { family_and_exports, people_and_repos },
    classification: {
      source: summary.classification_source,
      entity_confidence: summary.entity_confidence,
      doc_class_confidence: Number(row.doc_class_confidence ?? 1),
      reason: row.classification_reason || "",
      inbox_state: summary.inbox_state,
    },
    vault: {
      stored: summary.vault_status === "stored" && Boolean(row.blob_key),
      blob_key: row.blob_key || "",
      blob_sha256: row.blob_sha256 || "",
      blob_encoding: (row.blob_encoding || "identity") as BlobEncoding,
      original_bytes: summary.original_bytes,
      blob_bytes: Math.max(0, Math.trunc(Number(row.blob_bytes ?? 0))),
      mime: summary.blob_mime,
    },
  };
}

export interface ResolvedArtifactBlob {
  artifact_id: string;
  matched_source: "current" | "version" | "family_sibling";
  title: string;
  uri: string;
  kind: string;
  sensitivity: string;
  lifecycle_status: LifecycleStatus;
  vault_status: VaultStatus;
  blob_key: string;
  blob_sha256: string;
  blob_encoding: BlobEncoding;
  blob_bytes: number;
  original_bytes: number;
  blob_mime: string;
  mtime: number;
}

interface BlobArtRow {
  id: string;
  title: string;
  uri: string;
  kind: string;
  sensitivity: string;
  doc_family_id: string;
  lifecycle_status: string;
  vault_status: string;
  blob_key: string;
  blob_sha256: string;
  blob_encoding: string;
  blob_bytes: number;
  original_bytes: number;
  blob_mime: string;
  mtime: number;
}

function buildResolvedBlob(
  row: {
    artifact_id: string;
    matched_source: "current" | "version" | "family_sibling";
    title: string;
    uri: string;
    kind: string;
    sensitivity: string;
    lifecycle_status: LifecycleStatus;
    vault_status: VaultStatus;
    blob_key: string;
    blob_sha256: string;
    blob_encoding: BlobEncoding;
    blob_bytes: number;
    original_bytes: number;
    blob_mime: string;
    mtime: number;
  },
): ResolvedArtifactBlob {
  // Defense in depth: a private_self row must never serve a plaintext non-personal/* Vault key
  if (row.sensitivity === "private_self" && row.blob_key !== "" && !row.blob_key.startsWith("personal/")) {
    return {
      ...row,
      blob_key: "",
      vault_status: "pending",
    };
  }
  return row;
}

/**
 * Hardened `sha` + family blob lookup for `GET /api/v1/kb/original` (Spec §3.1 C).
 * 1. Matches current `art.blob_sha256`.
 * 2. Matches `artifact_versions` for `art.id`, resolving blob/encoding/bytes/mtime/title from that version row.
 * 3. ONLY when `art.doc_family_id !== ""`, matches a family sibling enforcing `(sibling.sensitivity === art.sensitivity || isOwnerClient)`,
 *    resolving ALL blob/encoding/bytes/sensitivity/lifecycle fields strictly from the matched sibling.
 */
export function resolveArtifactBlob(
  db: DatabaseSync,
  artifactId: string,
  opts?: { sha?: string; scope?: AccessScope; isOwnerClient?: boolean },
): ResolvedArtifactBlob | null {
  const effScope = normalizeQueryScope(opts?.scope);
  const art = db
    .prepare(`
      SELECT id, title, uri, kind, sensitivity, doc_family_id, lifecycle_status,
             vault_status, blob_key, blob_sha256, blob_encoding, blob_bytes,
             original_bytes, blob_mime, mtime
      FROM artifacts
      WHERE id = ? AND ${scopeClause("", effScope)}
    `)
    .get(artifactId) as unknown as BlobArtRow | undefined;

  if (!art) return null;

  const targetSha = opts?.sha?.trim().toLowerCase() || "";
  if (!targetSha || art.blob_sha256.toLowerCase() === targetSha) {
    return buildResolvedBlob({
      artifact_id: art.id,
      matched_source: "current",
      title: art.title,
      uri: art.uri,
      kind: art.kind,
      sensitivity: art.sensitivity,
      lifecycle_status: (art.lifecycle_status || "canonical") as LifecycleStatus,
      vault_status: (art.vault_status || "none") as VaultStatus,
      blob_key: art.blob_key || "",
      blob_sha256: art.blob_sha256 || "",
      blob_encoding: (art.blob_encoding || "identity") as BlobEncoding,
      blob_bytes: Math.max(0, Math.trunc(Number(art.blob_bytes ?? 0))),
      original_bytes: Math.max(0, Math.trunc(Number(art.original_bytes ?? 0))),
      blob_mime: art.blob_mime || "",
      mtime: Math.trunc(Number(art.mtime ?? 0)),
    });
  }

  // Match (2): historical in-place version in `artifact_versions`
  const ver = db
    .prepare(`
      SELECT blob_key, blob_sha256, blob_encoding, blob_bytes, original_bytes, mtime, title
      FROM artifact_versions
      WHERE artifact_id = ? AND LOWER(blob_sha256) = ?
      ORDER BY version_no DESC, id DESC
      LIMIT 1
    `)
    .get(art.id, targetSha) as unknown as
    | {
        blob_key: string;
        blob_sha256: string;
        blob_encoding: string;
        blob_bytes: number;
        original_bytes: number;
        mtime: number;
        title: string;
      }
    | undefined;

  if (ver) {
    return buildResolvedBlob({
      artifact_id: art.id,
      matched_source: "version",
      title: ver.title || art.title,
      uri: art.uri,
      kind: art.kind,
      sensitivity: art.sensitivity,
      lifecycle_status:
        ver.blob_sha256.toLowerCase() === art.blob_sha256.toLowerCase()
          ? ((art.lifecycle_status || "canonical") as LifecycleStatus)
          : "superseded",
      vault_status: ver.blob_key ? "stored" : "none",
      blob_key: ver.blob_key || "",
      blob_sha256: ver.blob_sha256,
      blob_encoding: (ver.blob_encoding || "identity") as BlobEncoding,
      blob_bytes: Math.max(0, Math.trunc(Number(ver.blob_bytes ?? 0))),
      original_bytes: Math.max(0, Math.trunc(Number(ver.original_bytes ?? 0))),
      blob_mime: art.blob_mime || "",
      mtime: Math.trunc(Number(ver.mtime ?? 0)),
    });
  }

  // Match (3): family sibling — STRICTLY guarded by `art.doc_family_id !== ""` and sensitivity/owner check
  if (art.doc_family_id !== "") {
    const sibling = db
      .prepare(`
        SELECT id, title, uri, kind, sensitivity, doc_family_id, lifecycle_status,
               vault_status, blob_key, blob_sha256, blob_encoding, blob_bytes,
               original_bytes, blob_mime, mtime
        FROM artifacts
        WHERE doc_family_id = ? AND LOWER(blob_sha256) = ? AND ${scopeClause("", effScope)}
        ORDER BY CASE WHEN id = ? THEN 0 ELSE 1 END, mtime DESC, id ASC
        LIMIT 1
      `)
      .get(art.doc_family_id, targetSha, art.id) as unknown as BlobArtRow | undefined;

    if (sibling && (sibling.sensitivity === art.sensitivity || opts?.isOwnerClient === true)) {
      return buildResolvedBlob({
        artifact_id: sibling.id,
        matched_source: "family_sibling",
        title: sibling.title,
        uri: sibling.uri,
        kind: sibling.kind,
        sensitivity: sibling.sensitivity,
        lifecycle_status: (sibling.lifecycle_status || "superseded") as LifecycleStatus,
        vault_status: (sibling.vault_status || "none") as VaultStatus,
        blob_key: sibling.blob_key || "",
        blob_sha256: sibling.blob_sha256 || "",
        blob_encoding: (sibling.blob_encoding || "identity") as BlobEncoding,
        blob_bytes: Math.max(0, Math.trunc(Number(sibling.blob_bytes ?? 0))),
        original_bytes: Math.max(0, Math.trunc(Number(sibling.original_bytes ?? 0))),
        blob_mime: sibling.blob_mime || "",
        mtime: Math.trunc(Number(sibling.mtime ?? 0)),
      });
    }
  }

  return null;
}

export interface L3CatalogEntity {
  id: string;
  name: string;
  aliases: string[];
}

export interface L3CandidateItem {
  artifact_id: string;
  domain_lane: string;
  expected_content_sha256: string;
  expected_blob_sha256: string;
  cache_key: string;
  filename: string;
  dir_hint: string;
  title: string;
  headings: string[];
  excerpt: string;
  current_entity_id: string | null;
  current_doc_class: DocClass;
  doc_class_confidence: number;
}

export interface L3CandidateLaneBatch {
  domain_lane: string;
  taxonomy_version: string;
  prompt_version: string;
  allowed_entities: L3CatalogEntity[];
  candidates: L3CandidateItem[];
}

interface RawL3ArtRow {
  id: string;
  kind: string;
  domain: string;
  entity_id: string | null;
  mount_id: string;
  uri: string;
  title: string;
  summary: string;
  headings_json: string;
  content_sha256: string;
  blob_sha256: string;
  doc_class: string;
  doc_class_confidence: number;
  classification_source: string;
  lifecycle_status: string;
  sensitivity: string;
}

/**
 * Read-only L3 batch classifier candidate selector for Hub `kb_l3_classify` job (Spec §2.2).
 * Hard-excludes L1 human rows, legacy/archive/ref:external, and ALL private_self/study:personal/feishu_dm rows;
 * strips prompt-injection tags & control chars; computes 64-hex `cache_key` and skips already-cached items;
 * groups results by `domain_lane` with same-lane allowed entity catalog.
 */
export function getL3Candidates(
  db: DatabaseSync,
  cfg?: KbConfig,
  limit = 60,
): L3CandidateLaneBatch[] {
  const cap = Math.max(1, Math.min(Math.trunc(limit), 300));
  const rawRows = db
    .prepare(`
      SELECT id, kind, domain, entity_id, mount_id, uri, title, summary, headings_json,
             content_sha256, blob_sha256, doc_class, doc_class_confidence,
             classification_source, lifecycle_status, sensitivity
      FROM artifacts
      WHERE classification_source != 'l1_human'
        AND lifecycle_status != 'legacy'
        AND domain NOT IN ('archive:legacy', 'ref:external', 'study:personal')
        AND sensitivity != 'private_self'
        AND kind != 'feishu_dm'
      ORDER BY CASE lifecycle_status WHEN 'canonical' THEN 0 ELSE 1 END, mtime DESC, id ASC
    `)
    .all() as unknown as RawL3ArtRow[];

  const hasCache = db.prepare("SELECT 1 FROM doc_classification_cache WHERE cache_key = ? LIMIT 1");
  const firstChunk = db.prepare("SELECT raw_text FROM chunks WHERE artifact_id = ? ORDER BY ord ASC LIMIT 2");

  const byLane = new Map<string, L3CandidateItem[]>();
  let totalSelected = 0;

  for (const row of rawRows) {
    if (totalSelected >= cap) break;
    if (!isEligibleForL3Base(row, cfg)) continue;

    const lane = domainLaneOf(row.domain);
    const filename = extractL3Filename(row.uri, row.title);
    const dirHint = extractL3DirHint(row.uri, row.mount_id);
    const title = sanitizeL3Text(row.title, 120);
    const headings = safeJsonStringArray(row.headings_json)
      .slice(0, 8)
      .map((h) => sanitizeL3Text(h, 40))
      .filter(Boolean);

    const chunkRows = firstChunk.all(row.id) as unknown as { raw_text: string }[];
    const rawExcerpt = chunkRows.length > 0 ? chunkRows.map((c) => c.raw_text).join(" ") : row.summary || "";
    const excerpt = sanitizeL3Text(rawExcerpt, 600);

    const cacheKey = computeL3CacheKey({
      domainLane: lane,
      blobSha256: row.blob_sha256 || "",
      uri: row.uri,
      filename,
      dirHint,
      title,
      headings,
      excerpt,
      taxonomyVersion: L3_TAXONOMY_VERSION,
      promptVersion: L3_PROMPT_VERSION,
    });

    // Gate 5: skip already-cached inputs
    if (hasCache.get(cacheKey)) continue;

    const list = byLane.get(lane) ?? [];
    list.push({
      artifact_id: row.id,
      domain_lane: lane,
      expected_content_sha256: row.content_sha256 || "",
      expected_blob_sha256: row.blob_sha256 || "",
      cache_key: cacheKey,
      filename,
      dir_hint: dirHint,
      title,
      headings,
      excerpt,
      current_entity_id: row.entity_id ?? null,
      current_doc_class: (row.doc_class || "research_ref") as DocClass,
      doc_class_confidence: Number(row.doc_class_confidence ?? 0.55),
    });
    byLane.set(lane, list);
    totalSelected++;
  }

  if (byLane.size === 0) return [];

  // Load bindable non-person/non-domain entities grouped by domain_lane
  const entRows = db
    .prepare(`
      SELECT id, domain, name, aliases_json
      FROM entities
      WHERE kind NOT IN ('person', 'domain')
        AND domain NOT IN ('archive:legacy', 'ref:external', 'study:personal')
      ORDER BY name ASC, id ASC
    `)
    .all() as unknown as { id: string; domain: string; name: string; aliases_json: string }[];

  const catalogByLane = new Map<string, L3CatalogEntity[]>();
  for (const e of entRows) {
    const lane = domainLaneOf(e.domain);
    if (!byLane.has(lane)) continue;
    const cat = catalogByLane.get(lane) ?? [];
    cat.push({
      id: e.id,
      name: e.name,
      aliases: safeJsonStringArray(e.aliases_json).slice(0, 4),
    });
    catalogByLane.set(lane, cat);
  }

  return [...byLane.entries()]
    .sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0))
    .map(([lane, candidates]) => ({
      domain_lane: lane,
      taxonomy_version: L3_TAXONOMY_VERSION,
      prompt_version: L3_PROMPT_VERSION,
      allowed_entities: catalogByLane.get(lane) ?? [],
      candidates,
    }));
}

export interface EvidenceBundleDoc {
  artifact_id: string;
  title: string;
  kind: string;
  doc_class: DocClass;
  lifecycle_status: "canonical";
  mtime: number;
  summary: string;
  headings: string[];
  excerpt: string;
  uri: string;
}

export interface EvidenceBundleClaim {
  id: number;
  topic: string;
  text: string;
  status: string;
  doc_date: string;
  source_artifact: string | null;
}

export interface EvidenceBundleEvent {
  id: number;
  kind: string;
  ts: string;
  agent: string;
  summary: string;
  artifact_id: string | null;
}

export interface EntityEvidenceBundle {
  entity: {
    id: string;
    kind: string;
    domain: string;
    name: string;
    summary: string;
    aliases: string[];
  } | null;
  docs: EvidenceBundleDoc[];
  claims: EvidenceBundleClaim[];
  events: EvidenceBundleEvent[];
  markdown: string;
  estTokens: number;
}

const EVIDENCE_FORBIDDEN_DOMAINS = new Set(["study:personal", "archive:legacy", "ref:external"]);

/**
 * Gate 1 Hard Anti-Pollution SQL Filter for Layer 1 Wiki Compiler & `kb_evidence_bundle` (Spec §2.4).
 * Hardcodes `lifecycle_status = 'canonical'`, excludes `private_self` and chat/DM/mail kinds; no flag disables `canonical`.
 */
export function getEntityEvidenceBundle(
  db: DatabaseSync,
  entityId: string,
  scope: AccessScope = "work_only",
  opts?: { maxDocs?: number; maxChars?: number },
): EntityEvidenceBundle {
  const effScope = normalizeQueryScope(scope);
  const cleanId = String(entityId || "").trim();
  const emptyMarkdown = cleanId ? `未找到可用实体证据包: ${cleanId}` : "暂无实体证据包。";
  if (!cleanId) {
    return { entity: null, docs: [], claims: [], events: [], markdown: emptyMarkdown, estTokens: estimateTokens(emptyMarkdown) };
  }

  const ent = db
    .prepare(`
      SELECT id, kind, domain, name, summary, aliases_json
      FROM entities e
      WHERE e.id = ? AND ${entityScopeClause("e", effScope)}
    `)
    .get(cleanId) as unknown as
    | { id: string; kind: string; domain: string; name: string; summary: string; aliases_json: string }
    | undefined;

  if (!ent || EVIDENCE_FORBIDDEN_DOMAINS.has(ent.domain)) {
    return { entity: null, docs: [], claims: [], events: [], markdown: emptyMarkdown, estTokens: estimateTokens(emptyMarkdown) };
  }

  const maxDocs = Math.max(1, Math.min(Math.trunc(opts?.maxDocs ?? 16), 50));
  const maxChars = Math.max(1000, Math.min(Math.trunc(opts?.maxChars ?? 24_000), 100_000));

  // HARD FILTER: lifecycle_status = 'canonical' AND sensitivity != 'private_self' AND kind NOT IN ('feishu_mail','feishu_chat','feishu_dm')
  const rawDocs = db
    .prepare(`
      SELECT a.id, a.title, a.kind, a.doc_class, a.lifecycle_status, a.mtime, a.summary, a.headings_json, a.uri
      FROM artifacts a
      WHERE a.entity_id = ?
        AND a.lifecycle_status = 'canonical'
        AND a.sensitivity != 'private_self'
        AND a.kind NOT IN ('feishu_mail', 'feishu_chat', 'feishu_dm')
        AND ${scopeClause("a", effScope)}
      ORDER BY
        CASE a.doc_class
          WHEN 'decision_final' THEN 0
          WHEN 'tech_spec' THEN 1
          WHEN 'proposal_deck' THEN 2
          WHEN 'data_ledger' THEN 3
          WHEN 'code_pr' THEN 4
          WHEN 'research_ref' THEN 5
          WHEN 'comms_log' THEN 6
          ELSE 7
        END,
        a.mtime DESC,
        a.id ASC
      LIMIT ?
    `)
    .all(ent.id, maxDocs) as unknown as {
    id: string;
    title: string;
    kind: string;
    doc_class: string;
    lifecycle_status: string;
    mtime: number;
    summary: string;
    headings_json: string;
    uri: string;
  }[];

  const getDocChunks = db.prepare("SELECT heading, raw_text FROM chunks WHERE artifact_id = ? ORDER BY ord ASC LIMIT 6");
  const docs: EvidenceBundleDoc[] = [];
  let remainingChars = maxChars;

  for (let i = 0; i < rawDocs.length; i++) {
    const d = rawDocs[i]!;
    if (d.lifecycle_status !== "canonical") continue; // belt-and-suspenders assertion
    const remainingDocs = Math.max(1, rawDocs.length - i);
    const perDocBudget = Math.max(200, Math.min(3000, Math.floor(remainingChars / remainingDocs)));
    const chunkRows = getDocChunks.all(d.id) as unknown as { heading: string; raw_text: string }[];
    const joined = chunkRows.length > 0
      ? chunkRows.map((c) => (c.heading ? `[${c.heading}] ${c.raw_text}` : c.raw_text)).join("\n")
      : d.summary || "";
    const excerpt = joined.replace(/\s+/g, " ").trim().slice(0, perDocBudget);
    remainingChars = Math.max(0, remainingChars - excerpt.length);

    docs.push({
      artifact_id: d.id,
      title: d.title,
      kind: d.kind,
      doc_class: (d.doc_class || "research_ref") as DocClass,
      lifecycle_status: "canonical",
      mtime: Math.trunc(Number(d.mtime ?? 0)),
      summary: d.summary || "",
      headings: safeJsonStringArray(d.headings_json).slice(0, 12),
      excerpt,
      uri: d.uri,
    });
  }

  const claims = db
    .prepare(`
      SELECT c.id, c.topic, c.text, c.status, c.doc_date, c.source_artifact
      FROM claims c
      LEFT JOIN artifacts a ON a.id = c.source_artifact
      WHERE c.entity_id = ?
        AND c.status IN ('active', 'disputed')
        AND c.sensitivity != 'private_self'
        AND ${scopeClause("c", effScope)}
        AND (
          NULLIF(c.source_artifact, '') IS NULL
          OR (
            a.lifecycle_status = 'canonical'
            AND a.sensitivity != 'private_self'
            AND a.kind NOT IN ('feishu_mail', 'feishu_chat', 'feishu_dm')
            AND ${scopeClause("a", effScope)}
          )
        )
      ORDER BY CASE c.status WHEN 'active' THEN 0 ELSE 1 END, c.doc_date DESC, c.id DESC
      LIMIT 25
    `)
    .all(ent.id) as unknown as EvidenceBundleClaim[];

  const events = db
    .prepare(`
      SELECT ev.id, ev.kind, ev.ts, ev.agent, ev.summary, ev.artifact_id
      FROM events ev
      LEFT JOIN artifacts a ON a.id = ev.artifact_id
      WHERE ev.entity_id = ?
        AND ev.sensitivity != 'private_self'
        AND ev.kind NOT IN ('feishu_mail', 'feishu_chat', 'feishu_dm')
        AND ${scopeClause("ev", effScope)}
        AND (
          NULLIF(ev.artifact_id, '') IS NULL
          OR (
            a.lifecycle_status = 'canonical'
            AND a.sensitivity != 'private_self'
            AND a.kind NOT IN ('feishu_mail', 'feishu_chat', 'feishu_dm')
            AND ${scopeClause("a", effScope)}
          )
        )
      ORDER BY ev.ts DESC, ev.id DESC
      LIMIT 20
    `)
    .all(ent.id) as unknown as EvidenceBundleEvent[];

  const entity = {
    id: ent.id,
    kind: ent.kind,
    domain: ent.domain,
    name: ent.name,
    summary: ent.summary || "",
    aliases: safeJsonStringArray(ent.aliases_json).slice(0, 12),
  };

  const citeArt = (id: string) => (id.startsWith("art:") ? `[${id}]` : `[art:${id}]`);
  const lines = [
    `# 现行权威证据包：${entity.name} (\`${entity.id}\`, 域 \`${entity.domain}\`)`,
    entity.summary ? `> ${entity.summary}` : "",
    "",
    `## 现行权威文档 (${docs.length}，仅 canonical)`,
    ...(docs.length
      ? docs.map(
          (d) =>
            `- ${citeArt(d.artifact_id)} [${d.doc_class}/${d.kind}] **${d.title}**\n  ${d.excerpt.slice(0, 320)}`,
        )
      : ["- （暂无现行权威文档）"]),
  ];

  if (claims.length > 0) {
    lines.push(
      "",
      `## 现行结构化主张 (${claims.length})`,
      ...claims.map(
        (c) =>
          `- [${String(c.status).toUpperCase()}] **${c.topic}** (${c.doc_date || "-"}): ${c.text}${c.source_artifact ? ` ${citeArt(c.source_artifact)}` : ""}`,
      ),
    );
  }

  if (events.length > 0) {
    lines.push(
      "",
      `## 近期关键事件 (${events.length})`,
      ...events.slice(0, 12).map((ev) => `- \`${ev.ts}\` [${ev.agent || ev.kind}/${ev.kind}] ${ev.summary}`),
    );
  }

  const markdown = lines.filter((l, idx) => !(l === "" && idx > 0 && lines[idx - 1] === "")).join("\n");
  return {
    entity,
    docs,
    claims,
    events,
    markdown,
    estTokens: estimateTokens(markdown),
  };
}
