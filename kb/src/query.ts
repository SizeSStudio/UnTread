import type { DatabaseSync, SQLInputValue } from "node:sqlite";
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
): OverviewResult {
  const artScope = scopeClause("a", scope);
  const entScope = entityScopeClause("e", scope);
  const evScope = scopeClause("ev", scope);
  const claimScope = scopeClause("c", scope);

  const doms = db
    .prepare(`
      SELECT a.domain,
        (SELECT COUNT(*) FROM entities e WHERE e.domain = a.domain AND ${entScope}) AS entities,
        COUNT(*) AS artifacts,
        (SELECT COUNT(*) FROM events ev WHERE ev.domain = a.domain AND ${evScope}) AS events,
        (SELECT COUNT(*) FROM claims c WHERE c.domain = a.domain AND ${claimScope}) AS claims,
        SUM(a.parsed_chars) AS chars
      FROM artifacts a
      WHERE ${artScope}
      GROUP BY a.domain
      ORDER BY artifacts DESC
    `)
    .all() as unknown as OverviewDomainRow[];

  const repos = db
    .prepare(`SELECT id, domain, name, summary FROM entities e WHERE e.kind = 'repo' AND ${entScope} ORDER BY name`)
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
        .prepare(`SELECT SUM(LENGTH(title) + LENGTH(summary) + 28) AS s FROM artifacts a WHERE ${artScope}`)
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

export function browseTarget(db: DatabaseSync, target: string, scope: AccessScope = "owner") {
  const effScope = normalizeQueryScope(scope);
  const cleanTarget = target.trim();
  const ent = cleanTarget
    ? (db
        .prepare(`SELECT * FROM entities WHERE (id = ? OR LOWER(name) LIKE ?) AND ${entityScopeClause("", effScope)} LIMIT 1`)
        .get(cleanTarget, `%${cleanTarget.toLowerCase()}%`) as unknown as EntityRecord | undefined)
    : undefined;
  const byDomain = !ent;
  const where = byDomain ? "domain = ?" : "entity_id = ?";
  const arg = byDomain ? cleanTarget : ent.id;
  const sc = scopeClause("", effScope);

  const artifacts = db
    .prepare(`
      SELECT id, kind, category, title, summary, uri, parsed_chars, parse_status, mtime
      FROM artifacts WHERE ${where} AND ${sc} ORDER BY mtime DESC LIMIT 30
    `)
    .all(arg) as unknown as BrowseArtifactRow[];
  const events = db
    .prepare(`
      SELECT kind, ts, agent, summary, decision_cues
      FROM events WHERE ${where} AND ${sc} ORDER BY ts DESC LIMIT 15
    `)
    .all(arg) as unknown as BrowseEventRow[];
  const claims = db
    .prepare(`
      SELECT id, status, topic, text, doc_date, superseded_by
      FROM claims WHERE ${where} AND ${sc} ORDER BY CASE status WHEN 'active' THEN 0 WHEN 'disputed' THEN 1 ELSE 2 END, doc_date DESC LIMIT 20
    `)
    .all(arg) as unknown as BrowseClaimRow[];
  const views = db
    .prepare(`SELECT observer, topic, text FROM views WHERE ${where} AND ${sc} LIMIT 10`)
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
          `- \`${a.id}\` [${a.category}/${a.kind}] **${a.title}** (${Math.round(a.parsed_chars / 100) / 10}k字) — ${String(a.summary).slice(0, 70)}`,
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
}

export function getRecentDocs(
  db: DatabaseSync,
  opts: { days?: number; category?: string; domain?: string; entityId?: string; limit?: number; scope?: AccessScope } = {},
) {
  const effScope = normalizeQueryScope(opts.scope);
  const days = Math.max(1, Math.min(opts.days ?? 7, 365));
  const limit = Math.max(1, Math.min(opts.limit ?? 25, 100));
  const since = Date.now() - days * 86400_000;
  const where = ["a.mtime >= ?", "a.category != 'archive'", scopeClause("a", effScope)];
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
      SELECT a.id, a.kind, a.category, a.domain, a.entity_id, e.name AS entity_name, a.title, a.summary, a.uri, a.mtime, a.parsed_chars
      FROM artifacts a LEFT JOIN entities e ON e.id = a.entity_id AND ${entityScopeClause("e", effScope)}
      WHERE ${where.join(" AND ")}
      ORDER BY a.mtime DESC
      LIMIT ?
    `)
    .all(...args, limit) as unknown as RecentDocRow[];
  const lines = [
    `# 近 ${days} 天新增/变更文档（共返回 ${rows.length} 篇）`,
    ...rows.map((r) => {
      const dt = new Date(r.mtime).toISOString().slice(0, 16).replace("T", " ");
      return `- [${dt}] [${r.category}/${r.kind}] **${r.title}** (${r.entity_name ?? r.domain}) \`${r.id}\`\n  ${String(r.summary).slice(0, 100)}`;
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
}

interface OutlineChunkRow {
  cid: number;
  ord: number;
  heading: string;
  est_tokens: number;
  preview: string;
}

export function getDocumentOutline(db: DatabaseSync, artifactId: string, scope: AccessScope = "owner") {
  const art = db
    .prepare(`SELECT id, title, kind, domain, uri, parsed_chars, headings_json FROM artifacts WHERE id = ? AND ${scopeClause("", scope)}`)
    .get(artifactId) as unknown as OutlineArtRow | undefined;
  if (!art) {
    return { found: false, markdown: `未找到原件: ${artifactId}`, estTokens: 10, fullDocTokens: 0, sections: [] };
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
  const lines = [
    `# PageIndex 文档大纲树：${art.title}`,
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
  return { found: true, markdown, estTokens: estimateTokens(markdown), fullDocTokens, sections };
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

export interface SearchResponse {
  query: string;
  mode: "ontology_boosted" | "raw_bm25";
  routedDomains: string[];
  routedEntities: string[];
  expandedTerms: string[];
  totalMatchedDocs: number;
  hits: SearchHit[];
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
  } = {},
): SearchResponse {
  const t0 = performance.now();
  const limit = Math.max(1, Math.min(opts.limit ?? 8, 30));
  const mode = opts.mode ?? "ontology_boosted";
  const scope = normalizeQueryScope(opts.scope);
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
    const where = ["chunks_fts MATCH ?", scopeClause("a", scope)];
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
    SELECT a.id, a.title, a.kind, a.category, a.domain, a.entity_id, a.uri, a.parsed_chars, a.sensitivity, e.name AS entity_name
    FROM artifacts a LEFT JOIN entities e ON e.id = a.entity_id AND ${entityScopeClause("e", scope)}
    WHERE a.id = ? AND ${scopeClause("a", scope)}
  `);
  const getChunk = db.prepare(`SELECT heading, raw_text, est_tokens FROM chunks WHERE cid = ?`);

  const hits: SearchHit[] = [];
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
    });
  }

  const relatedNodes: { id: string; rel: string; title: string }[] = [];
  const seenRel = new Set(hits.map((h) => h.artifact_id));
  const edgeStmt = db.prepare(
    `SELECT src, dst, rel FROM graph_edges WHERE (src = ? OR dst = ?) AND rel IN ('links_to','collaborates_on') LIMIT 6`,
  );
  const relLabelStmt = db.prepare(`
    SELECT COALESCE(
      (SELECT title FROM artifacts WHERE id = ? AND ${scopeClause("", scope)}),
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
    .prepare(`SELECT id, title, uri, domain, parsed_chars, headings_json FROM artifacts WHERE id = ? AND ${scopeClause("", effScope)}`)
    .get(artifactId) as unknown as OutlineArtRow | undefined;
  if (!art) return { markdown: `未找到原件: ${artifactId}`, estTokens: 10, fullDocTokens: 0, outline: [] as string[] };
  const outline = safeJsonStringArray(art.headings_json);
  const fullDocTokens = Math.ceil(Number(art.parsed_chars) * 0.62);
  const chunks = (
    chunkId != null
      ? db.prepare("SELECT cid, ord, heading, raw_text FROM chunks WHERE artifact_id = ? AND cid = ?").all(artifactId, chunkId)
      : db.prepare("SELECT cid, ord, heading, raw_text FROM chunks WHERE artifact_id = ? ORDER BY ord ASC LIMIT 2").all(artifactId)
  ) as unknown as { cid: number; ord: number; heading: string; raw_text: string }[];
  const body = chunks.map((c) => `### [chunk#${c.cid}] ${c.heading}\n${c.raw_text}`).join("\n\n");
  const markdown = `# L2 精准切片：${art.title}\n- 来源: \`${art.uri}\`\n- 大纲节数: ${outline.length}\n\n${body}`;
  return { markdown, estTokens: estimateTokens(markdown), fullDocTokens, outline };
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
  opts: { status?: string; domain?: string; entityId?: string; scope?: AccessScope; limit?: number } = {},
): ClaimQueryRow[] {
  const effScope = normalizeQueryScope(opts.scope);
  const where = [scopeClause("c", effScope)];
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
      FROM claims c LEFT JOIN entities e ON e.id = c.entity_id AND ${entityScopeClause("e", effScope)}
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
  } = {},
) {
  const effScope = normalizeQueryScope(opts.scope);
  const where = [scopeClause("ev", effScope)];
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
          `SELECT COUNT(*) AS n FROM events ev LEFT JOIN entities e ON e.id = ev.entity_id AND ${entSc} WHERE ${where.join(" AND ")}`,
        )
        .get(...args) as unknown as CountRow | undefined
    )?.n ?? 0,
  );
  const items = db
    .prepare(`
      SELECT ev.*, e.name AS entity_name, a.title AS artifact_title
      FROM events ev
      LEFT JOIN entities e ON e.id = ev.entity_id AND ${entSc}
      LEFT JOIN artifacts a ON a.id = ev.artifact_id AND ${artSc}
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

// --- Wave 1-0 Read-Only Query Stubs (implemented in w1-curation; typed for w1-api parallel development) ---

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

/** Read-only paginated/filtered document list for `GET /api/v1/kb/docs` (Wave 1-0 stub). */
export function queryKbDocs(_db: DatabaseSync, _opts: QueryKbDocsOpts = {}): QueryKbDocsResult {
  return {
    items: [],
    total: 0,
    next_cursor: null,
    counts: {
      canonical: 0,
      draft: 0,
      superseded: 0,
      legacy: 0,
      inbox_pending: 0,
    },
  };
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

/** Read-only document detail + versions + relations for `GET /api/v1/kb/doc` (Wave 1-0 stub). */
export function getKbDocDetail(
  _db: DatabaseSync,
  _artifactId: string,
  _scope: AccessScope = "owner",
): KbDocDetailResult | null {
  return null;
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

/** Hardened `sha` + family blob lookup for `GET /api/v1/kb/original` (Wave 1-0 stub). */
export function resolveArtifactBlob(
  _db: DatabaseSync,
  _artifactId: string,
  _opts?: { sha?: string; scope?: AccessScope; isOwnerClient?: boolean },
): ResolvedArtifactBlob | null {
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

/** Read-only L3 batch classifier candidate selector for Hub `kb_l3_classify` job (Wave 1-0 stub). */
export function getL3Candidates(
  _db: DatabaseSync,
  _cfg?: KbConfig,
  _limit = 60,
): L3CandidateLaneBatch[] {
  return [];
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

/** Gate 1 read-only canonical evidence bundle for Layer 1 Wiki compiler & `kb_evidence_bundle` (Wave 1-0 stub). */
export function getEntityEvidenceBundle(
  _db: DatabaseSync,
  _entityId: string,
  _scope: AccessScope = "work_only",
  _opts?: { maxDocs?: number; maxChars?: number },
): EntityEvidenceBundle {
  const markdown = "暂无实体证据包。";
  return {
    entity: null,
    docs: [],
    claims: [],
    events: [],
    markdown,
    estTokens: estimateTokens(markdown),
  };
}
