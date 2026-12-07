// Pure view-model helpers, safe HTML CSP wrapper, chunked Vault puller, gzip decompressor,
// and 100% lossless AI session JSONL parser/paginator for the Wave 2-C 3-Pane Project Knowledge Workbench.
// Kept React-free so `node --test` verifies every rule, filter, CSP guard, and parser deterministically.
import {
  KbOriginalRes,
  type DocClass,
  type InboxState,
  type KbDocEvent,
  type KbDocSummary,
  type LifecycleStatus,
  type PayloadEncoding,
  type RuleMatchField,
  type WikiEntityEvent,
} from '../../../../../protocol/api/kb.ts'
import { BLOB_CHUNK } from '../../../../../protocol/api/read.ts'

// ── Cross-View KB Navigation Event Bus ────────────────────────────────────────────────────────────────────────

export const KB_OPEN_EVENT = 'ut:open-kb'

export type KbOpenPayload = {
  entityId?: string
  artifactId?: string
  inbox?: boolean
}

let pendingKbOpen: KbOpenPayload | null = null

export function dispatchOpenKb(payload: KbOpenPayload = {}): void {
  pendingKbOpen = payload
  if (typeof window === 'undefined') return
  window.dispatchEvent(new CustomEvent<KbOpenPayload>(KB_OPEN_EVENT, { detail: payload }))
}

export function hasPendingKbOpen(): boolean {
  return pendingKbOpen !== null
}

export function consumePendingKbOpen(): KbOpenPayload | null {
  const cur = pendingKbOpen
  pendingKbOpen = null
  return cur
}

// ── Wiki API Contracts (matches Wave 2-A/B spec §3.1.A/B verbatim, with 404 fallback) ─────────────────────────

export interface WikiEntityCard {
  id: string
  kind: string
  domain: string
  name: string
  path: string
  visibility: 'work' | 'owner'
  exists: boolean
  dirty: boolean
  compiled_at: string | null
  commit_sha: string | null
  canonical_doc_count: number
  last_doc_mtime: number
  matter_count?: number
}

export interface WikiEntitiesRes {
  seq: number
  entities: WikiEntityCard[]
  inbox_pending: number
}

export interface WikiEntityMatterRef {
  id: string
  title: string | null
  status: string
  domain?: string | null
}

export interface WikiEntityDetailRes {
  seq: number
  entity: WikiEntityCard
  path: string
  exists: boolean
  zone_a: string
  zone_b: string
  raw_md: string
  hash: string
  commit_sha: string | null
  compiled_at: string | null
  matters: WikiEntityMatterRef[]
  doc_counts: {
    canonical?: number
    draft?: number
    superseded?: number
    legacy?: number
    by_class?: Partial<Record<DocClass, number>>
  }
}

export interface WikiCurateRes {
  ok: true
  seq: number
  path: string
  hash: string
  commit_sha: string | null
}

export interface WikiCompileItem {
  entity_id: string
  path?: string
  commit_sha?: string | null
  skipped_reason?: string
}

export interface WikiCompileRes {
  ok: true
  compiled: WikiCompileItem[]
  budget_used_tokens?: number
}

export type KbWorkbenchTarget =
  | { kind: 'entity'; entityId: string }
  | { kind: 'inbox' }
  | { kind: 'legacy_all' }

export type KbCenterTab = 'brief' | 'docs'

export type KbSortMode = 'mtime' | 'class' | 'title'

export interface KbDocFilters {
  docClass: DocClass | null
  formatGroup: string
  sort: KbSortMode
  q: string
  showDrafts: boolean
  showLegacy: boolean
}

export const DEFAULT_KB_DOC_FILTERS: KbDocFilters = {
  docClass: null,
  formatGroup: 'all',
  sort: 'mtime',
  q: '',
  showDrafts: false,
  showLegacy: false,
}

// ── Clean Chinese Semantic Taxonomy & Labels (Zero Engineering Jargon) ────────────────────────────────────────

export interface DocClassMeta {
  id: DocClass
  label: string
  shortLabel: string
  tone: 'accent' | 'neutral' | 'warn'
  order: number
}

export const DOC_CLASS_LIST: readonly DocClassMeta[] = [
  { id: 'decision_final', label: '定稿与决策', shortLabel: '定稿决策', tone: 'accent', order: 0 },
  { id: 'proposal_deck', label: '方案与汇报', shortLabel: '方案汇报', tone: 'neutral', order: 1 },
  { id: 'tech_spec', label: '架构与技术', shortLabel: '架构技术', tone: 'neutral', order: 2 },
  { id: 'research_ref', label: '调研与参考', shortLabel: '调研参考', tone: 'neutral', order: 3 },
  { id: 'comms_log', label: '会议、邮件与讨论', shortLabel: '讨论纪要', tone: 'neutral', order: 4 },
  { id: 'data_ledger', label: '数据与台账', shortLabel: '数据台账', tone: 'neutral', order: 5 },
  { id: 'code_pr', label: '代码库与 PR', shortLabel: '代码仓', tone: 'neutral', order: 6 },
  { id: 'draft_scratch', label: '过程草稿与素材', shortLabel: '过程草稿', tone: 'warn', order: 7 },
] as const

export const DOC_CLASS_MAP: Readonly<Record<DocClass, DocClassMeta>> = Object.fromEntries(
  DOC_CLASS_LIST.map((m) => [m.id, m]),
) as Record<DocClass, DocClassMeta>

export function docClassLabel(cls: DocClass | string): string {
  return (DOC_CLASS_MAP as Record<string, DocClassMeta | undefined>)[cls]?.label ?? '调研与参考'
}

export const LIFECYCLE_META: Readonly<
  Record<LifecycleStatus, { label: string; shortLabel: string; tone: 'ok' | 'warn' | 'neutral' | 'danger' }>
> = {
  canonical: { label: '现行版', shortLabel: '现行', tone: 'ok' },
  draft: { label: '草稿', shortLabel: '草稿', tone: 'warn' },
  superseded: { label: '历史旧版', shortLabel: '旧版', tone: 'neutral' },
  legacy: { label: 'Legacy 过期', shortLabel: 'Legacy', tone: 'danger' },
}

export function lifecycleLabel(status: LifecycleStatus | string): string {
  return (LIFECYCLE_META as Record<string, { label: string } | undefined>)[status]?.label ?? '现行版'
}

export const CLASSIFICATION_SOURCE_LABELS: Readonly<Record<string, string>> = {
  l1_human: '人工指定',
  l2_rule: '规则归类',
  l3_llm: '智能建议',
  inbox: '待归类',
}

export function classificationSourceLabel(src: string): string {
  return CLASSIFICATION_SOURCE_LABELS[src] ?? '自动归类'
}

export const DOC_KIND_LABELS: Readonly<Record<string, string>> = {
  pdf: 'PDF',
  pptx: '幻灯片',
  ppt: '幻灯片',
  docx: 'Word 文档',
  doc: 'Word 文档',
  xlsx: '电子表格',
  xls: '电子表格',
  csv: 'CSV 表格',
  html: '交互网页',
  markdown: 'Markdown',
  txt: '纯文本',
  ai_artifact: 'AI 制品',
  session_digest: 'AI 对话',
  feishu_doc: '飞书文档',
  feishu_wiki: '飞书知识库',
  feishu_chat: '飞书群聊',
  feishu_dm: '飞书私聊',
  feishu_mail: '飞书邮件',
  repo_card: '代码仓',
  git_pr: '代码评审',
  git_mr: '合并请求',
  git_issue: '议题',
  sdlc_item: '研发工单',
  jira_issue: '工单',
}

export function docKindLabel(kind: string): string {
  return DOC_KIND_LABELS[kind] ?? '文档'
}

export interface FormatFilterOption {
  id: string
  label: string
  kinds: readonly string[]
}

export const FORMAT_FILTER_OPTIONS: readonly FormatFilterOption[] = [
  { id: 'all', label: '全部格式', kinds: [] },
  { id: 'pdf', label: 'PDF 原件', kinds: ['pdf'] },
  { id: 'deck', label: '幻灯片', kinds: ['pptx', 'ppt'] },
  { id: 'doc', label: '文档与笔记', kinds: ['markdown', 'txt', 'docx', 'doc', 'ai_artifact'] },
  { id: 'html', label: '交互网页', kinds: ['html'] },
  { id: 'sheet', label: '表格与台账', kinds: ['xlsx', 'xls', 'csv'] },
  { id: 'feishu', label: '飞书快照', kinds: ['feishu_doc', 'feishu_wiki', 'feishu_chat', 'feishu_dm', 'feishu_mail'] },
  { id: 'session', label: 'AI 对话记录', kinds: ['session_digest'] },
  { id: 'code', label: '代码仓与评审', kinds: ['repo_card', 'git_pr', 'git_mr', 'git_issue', 'sdlc_item', 'jira_issue'] },
]

export const RELATION_TYPE_LABELS: Readonly<Record<string, string>> = {
  same_source_export: '同源导出件',
  same_family: '同族版本',
  superseded_by: '已由新版替代',
  authored_by: '作者',
  mentions_person: '提及人',
  links_repo: '关联代码仓',
  links_to: '关联引用',
  cites_wiki: '项目简报引用',
  supports_matter: '关联事项',
}

export function relationTypeLabel(relType: string): string {
  return RELATION_TYPE_LABELS[relType] ?? '关联'
}

export const RULE_MATCH_FIELD_OPTIONS: ReadonlyArray<{ id: RuleMatchField; label: string; hint: string }> = [
  { id: 'path_prefix', label: '同目录路径前缀', hint: '该目录下的新文档自动归入此项目' },
  { id: 'filename_kw', label: '标题或文件名关键词', hint: '标题或文件名包含该词时自动归入' },
  { id: 'feishu_space', label: '同飞书知识空间', hint: '来自同一飞书空间的文档自动归入' },
  { id: 'repo_url', label: '同代码仓来源', hint: '同一代码仓库的文档与评审自动归入' },
]

// ── Entity Tree Grouping, Fallback Synthesis & Fresh Updates ──────────────────────────────────────────────────

export interface GroupedEntityTree {
  work: WikiEntityCard[]
  studies: WikiEntityCard[]
  external: WikiEntityCard[]
  legacy: WikiEntityCard[]
}

export function formatEntityDisplayName(entity: Pick<WikiEntityCard, 'id' | 'name'>): string {
  const clean = entity.name.trim()
  if (clean) return clean
  const tail = entity.id.split(':').pop() ?? entity.id
  return tail.replace(/[-_]+/g, ' ').trim() || entity.id
}

export function isStudyEntity(entity: Pick<WikiEntityCard, 'domain' | 'path'>): boolean {
  return entity.domain.startsWith('study:') || entity.path.startsWith('studies/')
}

export function isExternalEntity(entity: Pick<WikiEntityCard, 'domain'>): boolean {
  return entity.domain === 'ref:external'
}

export function isLegacyEntity(entity: Pick<WikiEntityCard, 'id' | 'domain'>): boolean {
  return (
    entity.domain === 'archive:legacy' ||
    entity.domain.endsWith(':legacy') ||
    entity.id.startsWith('legacy:')
  )
}

export function groupEntitiesForTree(
  entities: readonly WikiEntityCard[],
  query = '',
): GroupedEntityTree {
  const q = query.trim().toLowerCase()
  const filtered = q
    ? entities.filter(
        (e) =>
          e.name.toLowerCase().includes(q) ||
          e.id.toLowerCase().includes(q) ||
          e.domain.toLowerCase().includes(q) ||
          e.path.toLowerCase().includes(q),
      )
    : [...entities]

  const sortFn = (a: WikiEntityCard, b: WikiEntityCard) => {
    if (b.last_doc_mtime !== a.last_doc_mtime) return b.last_doc_mtime - a.last_doc_mtime
    if (b.canonical_doc_count !== a.canonical_doc_count) return b.canonical_doc_count - a.canonical_doc_count
    return a.name.localeCompare(b.name, 'zh-CN')
  }

  const work: WikiEntityCard[] = []
  const studies: WikiEntityCard[] = []
  const external: WikiEntityCard[] = []
  const legacy: WikiEntityCard[] = []

  for (const ent of filtered) {
    if (isLegacyEntity(ent)) legacy.push(ent)
    else if (isExternalEntity(ent)) external.push(ent)
    else if (isStudyEntity(ent)) studies.push(ent)
    else work.push(ent)
  }

  work.sort(sortFn)
  studies.sort(sortFn)
  external.sort(sortFn)
  legacy.sort(sortFn)

  return { work, studies, external, legacy }
}

/**
 * Fallback entity synthesis when a Hub does not yet deploy `/api/v1/wiki/entities` (HTTP 404).
 * Groups loaded `KbDocSummary` rows by `entity_id` so the 3-Pane Workbench still works seamlessly.
 */
export function synthesizeEntitiesFromDocs(
  docs: readonly KbDocSummary[],
  inboxPending: number,
  seq = 0,
): WikiEntitiesRes {
  const byId = new Map<string, WikiEntityCard>()
  for (const d of docs) {
    if (!d.entity_id) continue
    const prev = byId.get(d.entity_id)
    const isCanonical = d.lifecycle_status === 'canonical'
    if (prev) {
      if (isCanonical) prev.canonical_doc_count += 1
      if (d.mtime > prev.last_doc_mtime) prev.last_doc_mtime = d.mtime
      continue
    }
    const tail = d.entity_id.split(':').pop() ?? d.entity_id
    const isStudy = d.domain.startsWith('study:')
    byId.set(d.entity_id, {
      id: d.entity_id,
      kind: isStudy ? 'topic' : 'project',
      domain: d.domain || 'work:main',
      name: tail.replace(/[-_]+/g, ' ').trim() || d.entity_id,
      path: isStudy ? `studies/${tail}.md` : `projects/${tail}.md`,
      visibility: isStudy ? 'owner' : 'work',
      exists: false,
      dirty: false,
      compiled_at: null,
      commit_sha: null,
      canonical_doc_count: isCanonical ? 1 : 0,
      last_doc_mtime: d.mtime,
    })
  }
  return {
    seq,
    entities: [...byId.values()],
    inbox_pending: Math.max(0, inboxPending),
  }
}

export function computeFreshEntityIds(args: {
  manualFreshIds: ReadonlySet<string>
  liveKbDocs: readonly { data: KbDocEvent }[]
  liveWikiEntities: readonly { data: WikiEntityEvent }[]
  mountTs: number
  seenEntityTs?: ReadonlyMap<string, number>
}): Set<string> {
  const out = new Set<string>(args.manualFreshIds)
  const thresholdFor = (entityId: string) => Math.max(args.mountTs, args.seenEntityTs?.get(entityId) ?? 0)
  for (const r of args.liveKbDocs) {
    if (r.data.entity_id && r.data.ts > thresholdFor(r.data.entity_id)) {
      out.add(r.data.entity_id)
    }
  }
  for (const r of args.liveWikiEntities) {
    if (r.data.ts > thresholdFor(r.data.id)) {
      out.add(r.data.id)
    }
  }
  return out
}

// ── Docs Query Builder, Family Folding & Anti-Legacy Filtering ────────────────────────────────────────────────

export function buildKbDocsQueryParams(
  target: KbWorkbenchTarget,
  filters: KbDocFilters,
  cursor?: string | null,
  limit = 60,
): Record<string, string> {
  const q: Record<string, string> = {
    sort: filters.sort,
    limit: String(limit),
  }
  if (filters.q.trim()) q.q = filters.q.trim()
  if (filters.docClass) q.doc_class = filters.docClass
  if (cursor) q.cursor = cursor

  if (target.kind === 'inbox') {
    q.inbox = '1'
    q.lifecycle = 'all'
    q.grouped = '0'
  } else if (target.kind === 'legacy_all') {
    q.lifecycle = 'legacy'
    q.grouped = '1'
  } else {
    q.entity_id = target.entityId
    const needAllLifecycles = filters.showDrafts || filters.showLegacy
    q.lifecycle = needAllLifecycles ? 'all' : 'canonical'
    q.grouped = '1'
  }

  return q
}

const LIFECYCLE_WINNER_RANK: Record<LifecycleStatus, number> = {
  canonical: 0,
  draft: 1,
  superseded: 2,
  legacy: 3,
}

/**
 * Pure client-side anti-legacy filter & 1-row-per-family folding:
 * - Default (`showDrafts = false`, `showLegacy = false`): only `canonical` items pass (and `draft_scratch` hidden unless explicitly selected).
 * - Folds docs sharing the same non-empty `doc_family_id` into one winning row, preserving accurate `version_count`.
 * - Enforces format-group filter and deterministic ordering (`decision_final` highlighted first when sorting by class).
 */
export function filterAndFoldDocs(
  docs: readonly KbDocSummary[],
  opts: {
    showDrafts: boolean
    showLegacy: boolean
    docClass?: DocClass | null
    formatGroup?: string
    sort?: KbSortMode
    includeSuperseded?: boolean
    allowLegacyOnly?: boolean
  },
): KbDocSummary[] {
  const formatDef =
    opts.formatGroup && opts.formatGroup !== 'all'
      ? FORMAT_FILTER_OPTIONS.find((f) => f.id === opts.formatGroup)
      : undefined
  const allowedKinds = formatDef && formatDef.kinds.length > 0 ? new Set(formatDef.kinds) : null

  // Group all raw docs by family first so family version_count stays accurate even if superseded rows are present.
  const familyBuckets = new Map<string, KbDocSummary[]>()
  for (const doc of docs) {
    const key = doc.doc_family_id ? `fam:${doc.doc_family_id}` : `single:${doc.id}`
    const arr = familyBuckets.get(key)
    if (arr) arr.push(doc)
    else familyBuckets.set(key, [doc])
  }

  const folded: KbDocSummary[] = []

  for (const members of familyBuckets.values()) {
    const allowedMembers = members.filter((d) => {
      if (opts.allowLegacyOnly) return d.lifecycle_status === 'legacy'
      if (d.lifecycle_status === 'canonical') return true
      if (d.lifecycle_status === 'draft') return opts.showDrafts
      if (d.lifecycle_status === 'legacy') return opts.showLegacy
      if (d.lifecycle_status === 'superseded') return Boolean(opts.includeSuperseded)
      return false
    })
    if (allowedMembers.length === 0) continue

    // Elect best representative row for the family
    const sortedMembers = [...allowedMembers].sort((a, b) => {
      if (a.pin_canonical !== b.pin_canonical) return a.pin_canonical ? -1 : 1
      const ra = LIFECYCLE_WINNER_RANK[a.lifecycle_status] ?? 9
      const rb = LIFECYCLE_WINNER_RANK[b.lifecycle_status] ?? 9
      if (ra !== rb) return ra - rb
      if (b.mtime !== a.mtime) return b.mtime - a.mtime
      return a.id.localeCompare(b.id)
    })
    const winner = sortedMembers[0]!
    const computedCount = Math.max(winner.version_count, members.length)
    const merged: KbDocSummary =
      computedCount !== winner.version_count ? { ...winner, version_count: computedCount } : winner

    if (opts.docClass && merged.doc_class !== opts.docClass) continue
    if (!opts.showDrafts && !opts.allowLegacyOnly && !opts.docClass && merged.doc_class === 'draft_scratch') {
      continue
    }
    if (allowedKinds && !allowedKinds.has(merged.kind)) continue
    folded.push(merged)
  }

  const sortMode = opts.sort ?? 'mtime'
  folded.sort((a, b) => {
    if (sortMode === 'title') {
      return a.title.localeCompare(b.title, 'zh-CN') || a.id.localeCompare(b.id)
    }
    if (sortMode === 'class') {
      const ca = DOC_CLASS_MAP[a.doc_class]?.order ?? 99
      const cb = DOC_CLASS_MAP[b.doc_class]?.order ?? 99
      if (ca !== cb) return ca - cb
      if (b.mtime !== a.mtime) return b.mtime - a.mtime
      return a.id.localeCompare(b.id)
    }
    // Default 'mtime': keep decision_final pinned slightly ahead only when same mtime, otherwise newest first
    if (b.mtime !== a.mtime) return b.mtime - a.mtime
    return a.id.localeCompare(b.id)
  })

  return folded
}

export function formatVersionBadge(doc: Pick<KbDocSummary, 'version_label' | 'version_count'>): string | null {
  const lbl = doc.version_label.trim()
  const count = Math.max(1, doc.version_count)
  if (lbl && count > 1) return `${lbl} · 共 ${count} 版`
  if (count > 1) return `共 ${count} 版`
  if (lbl) return lbl
  return null
}

export function formatRelativeTimeZh(tsMs: number | null | undefined, nowMs = Date.now()): string {
  if (tsMs == null || !Number.isFinite(tsMs) || tsMs <= 0) return ''
  // Handle both epoch ms and epoch sec gracefully
  const normalized = tsMs < 10_000_000_000 ? tsMs * 1000 : tsMs
  const diffSec = Math.max(0, Math.floor((nowMs - normalized) / 1000))
  if (diffSec < 60) return '刚刚'
  const diffMin = Math.floor(diffSec / 60)
  if (diffMin < 60) return `${diffMin} 分钟前`
  const diffHour = Math.floor(diffMin / 60)
  if (diffHour < 24) return `${diffHour} 小时前`
  const diffDay = Math.floor(diffHour / 24)
  if (diffDay < 14) return `${diffDay} 天前`
  const d = new Date(normalized)
  if (Number.isNaN(d.getTime())) return ''
  const y = d.getFullYear()
  const m = String(d.getMonth() + 1).padStart(2, '0')
  const day = String(d.getDate()).padStart(2, '0')
  return `${y}-${m}-${day}`
}

export function formatFileSize(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(bytes) || bytes <= 0) return '0 B'
  if (bytes < 1024) return `${Math.trunc(bytes)} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(bytes < 10_240 ? 1 : 0)} KB`
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`
}

// ── Inbox Rule Learning Suggestions ───────────────────────────────────────────────────────────────────────────

export function inferSuggestedRule(
  doc: Pick<KbDocSummary, 'uri' | 'title' | 'kind'> & { mount_id?: string },
): { match_field: RuleMatchField; pattern: string } {
  const mount = (doc.mount_id ?? '').trim()
  if (mount.startsWith('online:feishu:')) {
    const space = mount.slice('online:feishu:'.length).trim()
    if (space.length >= 3) return { match_field: 'feishu_space', pattern: space.slice(0, 160) }
  }
  const uri = doc.uri.trim().replace(/^file:\/\//i, '')
  if (uri.startsWith('feishu://space/')) {
    const space = uri.slice('feishu://space/'.length).split('/')[0] ?? ''
    if (space.length >= 3) return { match_field: 'feishu_space', pattern: space.slice(0, 160) }
  }
  if (doc.kind === 'repo_card' || doc.kind === 'git_pr' || doc.kind === 'git_mr' || doc.kind === 'git_issue') {
    const clean = uri.split(/[?#]/, 1)[0] ?? ''
    if (clean.length >= 3) return { match_field: 'repo_url', pattern: clean.slice(0, 160) }
  }
  const slashIdx = uri.lastIndexOf('/')
  if (slashIdx > 2 && !uri.startsWith('feishu:') && !uri.startsWith('conversation:')) {
    const dirPrefix = uri.slice(0, slashIdx + 1)
    if (dirPrefix.length >= 3) {
      return { match_field: 'path_prefix', pattern: dirPrefix.slice(0, 160) }
    }
  }
  const kw = doc.title
    .replace(/\.[^.\s]{1,8}$/, '')
    .replace(/[\s_-]+(?:v\d+|final|终版|草稿|draft|\d{8})$/i, '')
    .trim()
  return {
    match_field: 'filename_kw',
    pattern: (kw.length >= 3 ? kw : doc.title.trim()).slice(0, 80),
  }
}

export function validateRulePattern(pattern: string): string | null {
  const clean = pattern.trim()
  if (clean.length < 3) return '规则匹配内容至少需要 3 个字符'
  if (clean.length > 160) return '规则匹配内容不能超过 160 个字符'
  if (/^[*?\s]+$/.test(clean)) return '规则匹配内容过于宽泛，请填写具体目录或关键词'
  return null
}

// ── Zone B [art:...] Citation Splitting (Zero Raw HTML) ───────────────────────────────────────────────────────

const ART_CITATION_RE = /\[(art:[^\]\s]{1,400})\]/g

export type ArtCitationSegment =
  | { kind: 'text'; text: string }
  | { kind: 'art'; artifactId: string; raw: string }

export function splitArtCitationSegments(text: string): ArtCitationSegment[] {
  if (!text || !text.includes('[art:')) return text ? [{ kind: 'text', text }] : []
  const out: ArtCitationSegment[] = []
  let last = 0
  ART_CITATION_RE.lastIndex = 0
  for (let m: RegExpExecArray | null; (m = ART_CITATION_RE.exec(text)) !== null; ) {
    if (m.index > last) {
      out.push({ kind: 'text', text: text.slice(last, m.index) })
    }
    out.push({ kind: 'art', artifactId: m[1]!, raw: m[0]! })
    last = m.index + m[0]!.length
  }
  if (last < text.length) {
    out.push({ kind: 'text', text: text.slice(last) })
  }
  return out
}

export function extractArtCitations(markdown: string): string[] {
  if (!markdown || !markdown.includes('[art:')) return []
  const seen = new Set<string>()
  const out: string[] = []
  ART_CITATION_RE.lastIndex = 0
  for (let m: RegExpExecArray | null; (m = ART_CITATION_RE.exec(markdown)) !== null; ) {
    const id = m[1]!
    if (!seen.has(id)) {
      seen.add(id)
      out.push(id)
    }
  }
  return out
}

// ── Safe HTML Sandbox & Strict Meta CSP Wrapper (AGENTS.md + Nginx CSP Compliant) ─────────────────────────────

/** Browser sandbox attribute for untrusted KB HTML originals: strictly empty (NO allow-scripts, NO allow-same-origin). */
export const KB_BROWSER_HTML_SANDBOX = ''

/** Desktop Electron isolated `ut-artifact://` origin sandbox (never grants allow-same-origin). */
export const KB_DESKTOP_ARTIFACT_SANDBOX = 'allow-scripts allow-forms allow-popups allow-modals allow-downloads'

/** Exact browser meta CSP blocking scripts, network fetches, plugins, and remote assets while keeping inline styles & data images. */
export const KB_HTML_STRICT_META_CSP = "default-src 'none'; style-src 'unsafe-inline'; img-src data:"

const EXISTING_META_CSP_OR_REFRESH_RE =
  /<meta\b(?:"[^"]*"|'[^']*'|[^>"'])*\bhttp-equiv\s*=\s*(?:"(?:content-security-policy|refresh)"|'(?:content-security-policy|refresh)'|(?:content-security-policy|refresh)\b)(?:"[^"]*"|'[^']*'|[^>"'])*>/gi
const BASE_TAG_RE = /<base\b(?:"[^"]*"|'[^']*'|[^>"'])*>/gi
const HTML_COMMENT_OR_OPEN_TAG_RE =
  /<!--[\s\S]*?-->|<!--[\s\S]*$|<([a-zA-Z][a-zA-Z0-9:-]*)\b(?:"[^"]*"|'[^']*'|[^>"'])*>/g

/** Locate the first real opening `<tagName>` strictly outside HTML comments (and honoring quoted attrs). */
function findFirstOpenTagOutsideComments(
  html: string,
  tagName: 'head' | 'html',
): { start: number; end: number } | null {
  HTML_COMMENT_OR_OPEN_TAG_RE.lastIndex = 0
  for (let m: RegExpExecArray | null; (m = HTML_COMMENT_OR_OPEN_TAG_RE.exec(html)) !== null; ) {
    const token = m[0]!
    if (token.startsWith('<!--')) continue
    if (m[1]?.toLowerCase() === tagName) {
      return { start: m.index, end: m.index + token.length }
    }
  }
  return null
}

/**
 * Inject strict static-only Content-Security-Policy meta tag at the very top of the first real `<head>`
 * outside HTML comments for browser `<iframe sandbox="" srcDoc>`.
 * Strips any author-supplied CSP meta, `<meta http-equiv="refresh">`, or `<base>` tag so untrusted HTML
 * cannot weaken CSP, auto-redirect, or hijack relative URLs.
 */
export function withStrictMetaCsp(rawHtml: string): string {
  const cspMeta = `<meta http-equiv="Content-Security-Policy" content="${KB_HTML_STRICT_META_CSP}">`
  const cleaned = rawHtml
    .replace(EXISTING_META_CSP_OR_REFRESH_RE, '')
    .replace(BASE_TAG_RE, '')

  const headTag = findFirstOpenTagOutsideComments(cleaned, 'head')
  if (headTag) {
    return `${cleaned.slice(0, headTag.end)}\n${cspMeta}\n${cleaned.slice(headTag.end)}`
  }
  const htmlTag = findFirstOpenTagOutsideComments(cleaned, 'html')
  if (htmlTag) {
    return `${cleaned.slice(0, htmlTag.end)}\n<head><meta charset="utf-8">\n${cspMeta}</head>\n${cleaned.slice(htmlTag.end)}`
  }
  return [
    '<!doctype html>',
    '<html lang="zh-CN">',
    '<head>',
    '<meta charset="utf-8">',
    cspMeta,
    '</head>',
    `<body>${cleaned}</body>`,
    '</html>',
  ].join('\n')
}

// ── Viewer Format Detection & Mobile PDF Detection ────────────────────────────────────────────────────────────

export type KbViewerFormat =
  | 'markdown'
  | 'text'
  | 'csv'
  | 'html'
  | 'pdf'
  | 'office'
  | 'session'
  | 'online_snapshot'
  | 'binary'

const ONLINE_SNAPSHOT_KINDS = new Set([
  'feishu_doc',
  'feishu_wiki',
  'feishu_chat',
  'feishu_dm',
  'feishu_mail',
  'git_pr',
  'git_mr',
  'git_issue',
  'sdlc_item',
  'jira_issue',
])

const OFFICE_PREVIEW_KINDS = new Set(['docx', 'doc', 'pptx', 'ppt', 'xlsx', 'xls'])
const OFFICE_PREVIEW_EXT_RE = /\.(?:docx|doc|pptx|ppt|xlsx|xls)$/i
const OFFICE_PREVIEW_MIME_TOKENS = [
  'officedocument',
  'application/msword',
  'application/vnd.ms-powerpoint',
  'application/vnd.ms-excel',
] as const
const NON_OFFICE_EXPLICIT_KINDS = new Set([
  'pdf',
  'html',
  'markdown',
  'txt',
  'csv',
  'session_digest',
  'ai_artifact',
  'repo_card',
])

/** Return true when a KB artifact is an Office document supporting on-demand PDF preview (`.pptx/.ppt/.docx/.doc/.xlsx/.xls`). */
export function isOfficePreviewableDoc(
  doc: Pick<KbDocSummary, 'kind' | 'blob_mime' | 'uri' | 'title'>,
): boolean {
  const kind = doc.kind.toLowerCase()
  if (OFFICE_PREVIEW_KINDS.has(kind)) return true
  if (ONLINE_SNAPSHOT_KINDS.has(kind) || NON_OFFICE_EXPLICIT_KINDS.has(kind)) return false
  const mime = doc.blob_mime.toLowerCase()
  if (OFFICE_PREVIEW_MIME_TOKENS.some((tok) => mime.includes(tok))) return true
  const cleanUri = doc.uri.toLowerCase().split(/[?#]/, 1)[0] ?? ''
  if (OFFICE_PREVIEW_EXT_RE.test(cleanUri)) return true
  const titleLower = doc.title.toLowerCase().trim()
  if (OFFICE_PREVIEW_EXT_RE.test(titleLower)) return true
  return false
}

export function classifyViewerFormat(
  doc: Pick<KbDocSummary, 'kind' | 'blob_mime' | 'uri' | 'title'>,
): KbViewerFormat {
  const kind = doc.kind.toLowerCase()
  const mime = doc.blob_mime.toLowerCase()
  const uriLower = doc.uri.toLowerCase().split(/[?#]/, 1)[0] ?? ''

  if (kind === 'session_digest' || mime.includes('ndjson') || uriLower.endsWith('.jsonl') || uriLower.endsWith('.jsonl.gz')) {
    return 'session'
  }
  if (kind === 'pdf' || mime === 'application/pdf' || uriLower.endsWith('.pdf')) {
    return 'pdf'
  }
  if (kind === 'html' || mime.includes('text/html') || uriLower.endsWith('.html') || uriLower.endsWith('.htm')) {
    return 'html'
  }
  if (ONLINE_SNAPSHOT_KINDS.has(kind)) {
    return 'online_snapshot'
  }
  if (isOfficePreviewableDoc(doc)) {
    return 'office'
  }
  if (kind === 'csv' || mime.includes('text/csv') || uriLower.endsWith('.csv')) {
    return 'csv'
  }
  if (kind === 'markdown' || kind === 'ai_artifact' || kind === 'repo_card' || mime.includes('markdown') || /\.(?:md|markdown)$/.test(uriLower)) {
    return 'markdown'
  }
  if (kind === 'txt' || mime.startsWith('text/') || mime.includes('json') || mime.includes('yaml')) {
    return 'text'
  }
  return 'binary'
}

export function isMobilePdfBrowser(userAgent?: string): boolean {
  const ua = userAgent ?? (typeof navigator !== 'undefined' ? navigator.userAgent : '')
  if (!ua) return false
  return /iPhone|iPad|iPod|Android|Mobile|HarmonyOS/i.test(ua)
}

// ── Base64 & Chunked Original Puller (`GET /api/v1/kb/original`) ──────────────────────────────────────────────

export function decodeBase64Bytes(b64: string): Uint8Array {
  if (!b64) return new Uint8Array(0)
  if (typeof Buffer !== 'undefined' && typeof Buffer.from === 'function') {
    const buf = Buffer.from(b64, 'base64')
    return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength)
  }
  const bin = atob(b64)
  const out = new Uint8Array(bin.length)
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i)
  return out
}

export function decodeUtf8Bytes(bytes: Uint8Array): string {
  return new TextDecoder('utf-8', { fatal: false }).decode(bytes)
}

export type KbRequestFn = (
  method: 'GET',
  path: string,
  opts?: { query?: Record<string, string>; timeoutMs?: number },
) => Promise<{ status: number; body?: unknown }>

export type PullOriginalResult =
  | {
      ok: true
      bytes: Uint8Array
      mime: string
      filename: string
      contentEncoding: PayloadEncoding
      sha256: string
      lifecycleStatus: LifecycleStatus
      total: number | null
      truncated: boolean
    }
  | {
      ok: false
      status: number
      code: string
      error: string
    }

const DEFAULT_PULL_MAX_BYTES = 48 * 1024 * 1024 // 48 MiB in-memory preview ceiling
export const SERVER_DECOMPRESS_PREVIEW_CAP = 4 * 1024 * 1024 // 4 MiB matches hub MAX_SERVER_DECOMPRESS_END
export const OFFICE_PREVIEW_RPC_TIMEOUT_MS = 50_000 // Exceeds 30s soffice + 45s Hub->Node render-preview RPC so cold conversions never spuriously time out client-side
export const OFFICE_PREVIEW_UNAVAILABLE_NOTICE =
  '当前服务未启用 Office 原版转换，已保留结构化正文与原件下载'

/** Verify raw PDF magic header (`%PDF-` = 0x25 0x50 0x44 0x46 0x2d). */
export function hasPdfMagicBytes(bytes: Uint8Array): boolean {
  return (
    bytes.byteLength >= 5 &&
    bytes[0] === 0x25 &&
    bytes[1] === 0x50 &&
    bytes[2] === 0x44 &&
    bytes[3] === 0x46 &&
    bytes[4] === 0x2d
  )
}

function friendlyOriginalError(
  status: number,
  body: unknown,
  preview?: 'pdf',
): { code: string; error: string } {
  const rec = body && typeof body === 'object' ? (body as { code?: unknown; error?: unknown }) : null
  const code = typeof rec?.code === 'string' ? rec.code : `http_${status}`
  const rawErr = typeof rec?.error === 'string' ? rec.error : ''

  // Office PDF preview fallback codes MUST precede generic 503/413/400 mappings.
  if (code === 'preview_unavailable' || (preview === 'pdf' && status === 503)) {
    return { code: 'preview_unavailable', error: OFFICE_PREVIEW_UNAVAILABLE_NOTICE }
  }
  if (code === 'preview_source_too_large' || (preview === 'pdf' && status === 413)) {
    return { code: 'preview_source_too_large', error: OFFICE_PREVIEW_UNAVAILABLE_NOTICE }
  }
  if (code === 'unsupported_preview_format' || (preview === 'pdf' && status === 400)) {
    return { code: 'unsupported_preview_format', error: OFFICE_PREVIEW_UNAVAILABLE_NOTICE }
  }
  if (code === 'vault_not_ready' || status === 409) {
    return { code: 'vault_not_ready', error: '该文档原件尚未完成存档，请等待后台同步或查看已索引摘要。' }
  }
  if (code === 'forbidden_scope' || status === 403) {
    return { code: 'forbidden_scope', error: '当前会话无权读取此私密原件。' }
  }
  if (code === 'not_found' || status === 404) {
    return { code: 'not_found', error: '未找到对应的文档或历史版本原件。' }
  }
  if (code === 'use_compressed_stream' || status === 413) {
    return { code: 'use_compressed_stream', error: '内容超过 4 MB 服务端解压预览上限，请下载完整原件查看。' }
  }
  if (code === 'zip_bomb_rejected' || status === 422) {
    return { code: 'zip_bomb_rejected', error: '原件压缩流异常，已停止解压以保护设备安全。' }
  }
  if (code === 'vault_unavailable' || status === 503) {
    return { code: 'vault_unavailable', error: '原件归档库暂时不可用，请稍后重试。' }
  }
  if (preview === 'pdf') {
    return { code, error: OFFICE_PREVIEW_UNAVAILABLE_NOTICE }
  }
  return { code, error: rawErr || `读取原件失败（状态码 ${status}）` }
}

/**
 * Pull an archived original (or on-demand `preview=pdf` rendition) from `GET /api/v1/kb/original` in 512 KiB chunks.
 * Supports abort signals, bounded memory cap, progress reporting, `preview='pdf'`, and `decompress=0|1`.
 */
export async function pullKbOriginal(
  params: {
    artifactId: string
    sha?: string | null
    decompress?: boolean
    preview?: 'pdf'
    maxBytes?: number
    chunkBytes?: number
    timeoutMs?: number
    signal?: AbortSignal
    onProgress?: (loadedBytes: number, totalBytes: number | null) => void
  },
  request: KbRequestFn,
): Promise<PullOriginalResult> {
  const maxBytes = params.maxBytes ?? (params.decompress ? SERVER_DECOMPRESS_PREVIEW_CAP : DEFAULT_PULL_MAX_BYTES)
  const chunkLen = Math.min(params.chunkBytes ?? BLOB_CHUNK, BLOB_CHUNK)
  const parts: Uint8Array[] = []
  let offset: number | null = 0
  let loaded = 0
  let total: number | null = null
  let mime = 'application/octet-stream'
  let filename = 'original'
  let contentEncoding: PayloadEncoding = 'identity'
  let sha256 = params.sha ?? ''
  let lifecycleStatus: LifecycleStatus = 'canonical'
  let truncated = false

  while (offset !== null) {
    if (params.signal?.aborted) {
      return { ok: false, status: 0, code: 'aborted', error: '已取消加载' }
    }
    const remaining = maxBytes - loaded
    if (remaining <= 0) {
      truncated = true
      break
    }
    const reqLen = Math.min(chunkLen, remaining)
    const query: Record<string, string> = {
      artifact_id: params.artifactId,
      offset: String(offset),
      len: String(reqLen),
    }
    if (params.preview) {
      query.preview = params.preview
      if (params.decompress !== undefined) query.decompress = params.decompress ? '1' : '0'
    } else {
      query.decompress = params.decompress ? '1' : '0'
    }
    if (params.sha) query.sha = params.sha

    const reqTimeoutMs =
      params.timeoutMs ?? (params.preview === 'pdf' ? OFFICE_PREVIEW_RPC_TIMEOUT_MS : undefined)

    let res: { status: number; body?: unknown }
    try {
      res = await request(
        'GET',
        '/api/v1/kb/original',
        reqTimeoutMs !== undefined ? { query, timeoutMs: reqTimeoutMs } : { query },
      )
    } catch (e) {
      if (params.signal?.aborted) {
        return { ok: false, status: 0, code: 'aborted', error: '已取消加载' }
      }
      return {
        ok: false,
        status: 0,
        code: 'network_error',
        error: params.preview === 'pdf'
          ? OFFICE_PREVIEW_UNAVAILABLE_NOTICE
          : e instanceof Error && e.message
            ? e.message
            : '连接中断，无法拉取原件',
      }
    }
    if (params.signal?.aborted) {
      return { ok: false, status: 0, code: 'aborted', error: '已取消加载' }
    }
    if (res.status !== 200) {
      const mapped = friendlyOriginalError(res.status, res.body, params.preview)
      return { ok: false, status: res.status, ...mapped }
    }

    const parsed = KbOriginalRes.safeParse(res.body)
    if (!parsed.success) {
      return {
        ok: false,
        status: 200,
        code: 'invalid_response',
        error: params.preview === 'pdf' ? OFFICE_PREVIEW_UNAVAILABLE_NOTICE : '原件分片响应格式异常',
      }
    }

    const chunk = parsed.data
    const isFirstChunk = offset === 0

    // Fail fast on preview=pdf responses from un-upgraded Hubs (which strip unknown `preview` and return raw Office bytes),
    // unexpected content encodings, oversized PDFs (> maxBytes), or non-PDF magic headers on chunk 0.
    if (params.preview === 'pdf') {
      if (
        !chunk.mime.toLowerCase().includes('application/pdf') ||
        chunk.content_encoding !== 'identity' ||
        (chunk.total !== null && chunk.total > maxBytes)
      ) {
        return {
          ok: false,
          status: 503,
          code: 'preview_unavailable',
          error: OFFICE_PREVIEW_UNAVAILABLE_NOTICE,
        }
      }
    }

    mime = chunk.mime || mime
    filename = chunk.filename || filename
    contentEncoding = chunk.content_encoding
    sha256 = chunk.sha256 || sha256
    lifecycleStatus = chunk.lifecycle_status
    total = chunk.total

    const bytes = decodeBase64Bytes(chunk.data_b64)
    if (
      params.preview === 'pdf' &&
      isFirstChunk &&
      (bytes.byteLength >= 5 || chunk.next_offset === null) &&
      !hasPdfMagicBytes(bytes)
    ) {
      return {
        ok: false,
        status: 503,
        code: 'preview_unavailable',
        error: OFFICE_PREVIEW_UNAVAILABLE_NOTICE,
      }
    }
    parts.push(bytes)
    loaded += bytes.byteLength
    params.onProgress?.(loaded, total)

    if (chunk.next_offset === null) {
      offset = null
    } else {
      if (chunk.next_offset <= offset) {
        return { ok: false, status: 200, code: 'bad_offset', error: '原件分片偏移异常，已停止拉取' }
      }
      if (loaded >= maxBytes) {
        truncated = true
        offset = null
      } else {
        offset = chunk.next_offset
      }
    }
  }

  const all = new Uint8Array(loaded)
  let pos = 0
  for (const p of parts) {
    all.set(p, pos)
    pos += p.byteLength
  }
  return {
    ok: true,
    bytes: all,
    mime,
    filename,
    contentEncoding,
    sha256,
    lifecycleStatus,
    total,
    truncated,
  }
}

// ── Office On-Demand PDF Preview Controller (AbortController + Monotonic Seq + Blob URL Lifecycle) ────────────

export type OfficePdfPreviewResult =
  | { outcome: 'ready'; blobUrl: string; cached: boolean; filename: string }
  | { outcome: 'fallback'; status: number; code: string; notice: string }
  | { outcome: 'aborted' }
  | { outcome: 'stale' }

export interface OfficePdfPreviewController {
  load: (args: {
    artifactId: string
    sha?: string | null
    maxBytes?: number
    onProgress?: (loadedBytes: number, totalBytes: number | null) => void
  }) => Promise<OfficePdfPreviewResult>
  /** Abort any in-flight PDF conversion/pull without revoking an already-ready blob URL. */
  cancelInFlight: () => void
  /** Abort in-flight work AND revoke any allocated Blob URL (invoke on doc/version switch and unmount). */
  reset: () => void
  getSeq: () => number
  getBlobUrl: () => string | null
  getInFlightSignal: () => AbortSignal | null
}

export function createOfficePdfPreviewController(deps: {
  request: KbRequestFn
  createObjectURL?: (blob: Blob) => string
  revokeObjectURL?: (url: string) => void
}): OfficePdfPreviewController {
  const createUrl = deps.createObjectURL ?? ((blob: Blob) => URL.createObjectURL(blob))
  const revokeUrl = deps.revokeObjectURL ?? ((url: string) => URL.revokeObjectURL(url))

  let seq = 0
  let inFlightCtrl: AbortController | null = null
  let activeBlobUrl: string | null = null
  let activeKey: string | null = null
  let activeFilename = ''

  const cancelInFlight = () => {
    inFlightCtrl?.abort()
    inFlightCtrl = null
    seq += 1
  }

  const revokeActiveBlob = () => {
    const prev = activeBlobUrl
    activeBlobUrl = null
    activeKey = null
    activeFilename = ''
    if (prev) revokeUrl(prev)
  }

  const reset = () => {
    cancelInFlight()
    revokeActiveBlob()
  }

  const load: OfficePdfPreviewController['load'] = async ({
    artifactId,
    sha = null,
    maxBytes = 48 * 1024 * 1024,
    onProgress,
  }) => {
    const key = `${artifactId}::${sha ?? ''}`
    if (activeBlobUrl && activeKey === key) {
      return { outcome: 'ready', blobUrl: activeBlobUrl, cached: true, filename: activeFilename }
    }

    cancelInFlight()
    const ctrl = new AbortController()
    inFlightCtrl = ctrl
    const mySeq = seq
    const isStale = () => ctrl.signal.aborted || seq !== mySeq

    try {
      const res = await pullKbOriginal(
        {
          artifactId,
          sha,
          preview: 'pdf',
          maxBytes,
          signal: ctrl.signal,
          onProgress: (loaded, total) => {
            if (!isStale()) onProgress?.(loaded, total)
          },
        },
        deps.request,
      )

      if (ctrl.signal.aborted) return { outcome: 'aborted' }
      if (seq !== mySeq) return { outcome: 'stale' }

      if (!res.ok) {
        if (res.code === 'aborted') return { outcome: 'aborted' }
        return {
          outcome: 'fallback',
          status: res.status,
          code: res.code,
          notice: res.error || OFFICE_PREVIEW_UNAVAILABLE_NOTICE,
        }
      }

      if (
        res.truncated ||
        res.contentEncoding !== 'identity' ||
        !res.mime.toLowerCase().includes('application/pdf') ||
        !hasPdfMagicBytes(res.bytes)
      ) {
        return {
          outcome: 'fallback',
          status: 503,
          code: 'preview_unavailable',
          notice: OFFICE_PREVIEW_UNAVAILABLE_NOTICE,
        }
      }

      const copy = new Uint8Array(res.bytes.byteLength)
      copy.set(res.bytes)
      const blob = new Blob([copy], { type: 'application/pdf' })
      const nextUrl = createUrl(blob)

      if (isStale()) {
        revokeUrl(nextUrl)
        return ctrl.signal.aborted ? { outcome: 'aborted' } : { outcome: 'stale' }
      }

      revokeActiveBlob()
      activeBlobUrl = nextUrl
      activeKey = key
      activeFilename = res.filename
      return { outcome: 'ready', blobUrl: nextUrl, cached: false, filename: res.filename }
    } finally {
      if (inFlightCtrl === ctrl) inFlightCtrl = null
    }
  }

  return {
    load,
    cancelInFlight,
    reset,
    getSeq: () => seq,
    getBlobUrl: () => activeBlobUrl,
    getInFlightSignal: () => inFlightCtrl?.signal ?? null,
  }
}

// ── Client-Side Gzip Decompression (`DecompressionStream("gzip")`) ────────────────────────────────────────────

export type GunzipTextResult =
  | { ok: true; text: string }
  | { ok: false; unsupported: boolean; error: string }

/**
 * Decompress raw `.jsonl.gz` bytes to UTF-8 text in-browser via `DecompressionStream("gzip")` (zero JSON rewriting).
 * Returns `{ ok: false, unsupported: true }` when `DecompressionStream` is unavailable so callers fall back to `decompress=1`.
 */
export async function gunzipBytesToText(bytes: Uint8Array): Promise<GunzipTextResult> {
  const DS = (
    globalThis as {
      DecompressionStream?: new (format: string) => TransformStream<Uint8Array, Uint8Array>
    }
  ).DecompressionStream
  if (!DS || typeof Blob === 'undefined' || typeof Response === 'undefined') {
    return { ok: false, unsupported: true, error: '当前浏览器不支持本地流式解压' }
  }
  try {
    const copy = new Uint8Array(bytes.byteLength)
    copy.set(bytes)
    const stream = new Blob([copy]).stream().pipeThrough(new DS('gzip'))
    const text = await new Response(stream).text()
    return { ok: true, text }
  } catch (e) {
    return {
      ok: false,
      unsupported: false,
      error: e instanceof Error && e.message ? `解压失败：${e.message}` : '解压压缩流失败',
    }
  }
}

// ── 100% Lossless Raw AI Session JSONL Parser & Paginator (50 turns / page) ───────────────────────────────────

export const SESSION_TURNS_PER_PAGE = 50

export interface SessionToolBlock {
  kind: 'tool_call' | 'tool_result' | 'thinking' | 'stderr'
  name: string
  content: string
  isError?: boolean
}

export interface SessionTurn {
  index: number
  role: 'user' | 'assistant' | 'tool' | 'system'
  timestamp?: string
  text: string
  blocks: SessionToolBlock[]
}

export interface ParsedSessionTranscript {
  turns: SessionTurn[]
  totalLines: number
  parseErrors: number
  format: 'claude' | 'codex' | 'pi' | 'antigravity' | 'generic'
}

function stringifyUnknown(v: unknown): string {
  if (typeof v === 'string') return v
  if (v == null) return ''
  try {
    return JSON.stringify(v, null, 2)
  } catch {
    return String(v)
  }
}

function extractTextAndBlocksFromArray(items: readonly unknown[]): { textParts: string[]; blocks: SessionToolBlock[] } {
  const textParts: string[] = []
  const blocks: SessionToolBlock[] = []

  for (const item of items) {
    if (typeof item === 'string') {
      if (item) textParts.push(item)
      continue
    }
    if (!item || typeof item !== 'object') continue
    const rec = item as Record<string, unknown>
    const ty = typeof rec.type === 'string' ? rec.type.toLowerCase() : ''

    if (ty === 'text' || ty === 'input_text' || ty === 'output_text' || (!ty && typeof rec.text === 'string')) {
      if (typeof rec.text === 'string' && rec.text) textParts.push(rec.text)
      continue
    }
    if (ty === 'thinking' || ty === 'thought' || rec.thought === true) {
      const thought = typeof rec.thinking === 'string' ? rec.thinking : typeof rec.text === 'string' ? rec.text : ''
      if (thought) blocks.push({ kind: 'thinking', name: '思考过程', content: thought })
      continue
    }
    if (ty === 'tool_use' || ty === 'toolcall' || ty === 'function_call' || rec.functionCall) {
      const fnObj = (rec.functionCall && typeof rec.functionCall === 'object'
        ? (rec.functionCall as Record<string, unknown>)
        : rec)
      const name = String(fnObj.name ?? rec.name ?? '工具调用')
      const input = fnObj.args ?? fnObj.arguments ?? rec.input ?? rec.arguments ?? ''
      blocks.push({ kind: 'tool_call', name, content: stringifyUnknown(input) })
      continue
    }
    if (ty === 'tool_result' || ty === 'toolresult' || ty === 'function_response' || rec.functionResponse) {
      const fnRes = (rec.functionResponse && typeof rec.functionResponse === 'object'
        ? (rec.functionResponse as Record<string, unknown>)
        : rec)
      const name = String(fnRes.name ?? rec.name ?? rec.tool_use_id ?? '工具返回')
      const rawContent = fnRes.response ?? rec.content ?? rec.output ?? ''
      let contentStr = ''
      if (typeof rawContent === 'string') {
        contentStr = rawContent
      } else if (Array.isArray(rawContent)) {
        contentStr = rawContent
          .map((sub) => {
            if (typeof sub === 'string') return sub
            if (sub && typeof sub === 'object' && typeof (sub as { text?: unknown }).text === 'string') {
              return (sub as { text: string }).text
            }
            return stringifyUnknown(sub)
          })
          .join('\n')
      } else {
        contentStr = stringifyUnknown(rawContent)
      }
      blocks.push({
        kind: 'tool_result',
        name,
        content: contentStr,
        isError: rec.is_error === true || rec.isError === true,
      })
      continue
    }
    if (typeof rec.text === 'string' && rec.text) {
      textParts.push(rec.text)
    }
  }

  return { textParts, blocks }
}

function extractTs(obj: Record<string, unknown>): string | undefined {
  for (const key of ['timestamp', 'ts', 'created_at', 'time']) {
    const v = obj[key]
    if (typeof v === 'string' && v.trim()) return v.trim()
    if (typeof v === 'number' && Number.isFinite(v) && v > 0) {
      const ms = v < 10_000_000_000 ? v * 1000 : v
      const d = new Date(ms)
      if (!Number.isNaN(d.getTime())) return d.toISOString().slice(0, 19).replace('T', ' ')
    }
  }
  return undefined
}

/**
 * Parse raw lossless `.jsonl` transcript (Claude Code / Codex / Pi / Antigravity) into structured turns.
 * Preserves 100% of raw text, code fences, diffs, stderr, and tool outputs with ZERO truncation.
 */
export function parseRawSessionJsonl(rawText: string): ParsedSessionTranscript {
  const turns: SessionTurn[] = []
  let totalLines = 0
  let parseErrors = 0
  let detectedFormat: ParsedSessionTranscript['format'] = 'generic'

  const pushTurn = (
    role: SessionTurn['role'],
    text: string,
    blocks: SessionToolBlock[],
    timestamp?: string,
  ) => {
    if (!text && blocks.length === 0) return
    turns.push({
      index: turns.length + 1,
      role,
      ...(timestamp ? { timestamp } : {}),
      text,
      blocks,
    })
  }

  const lines = rawText.split(/\r?\n/)
  for (const rawLine of lines) {
    const line = rawLine.trim()
    if (!line) continue
    totalLines += 1

    let obj: Record<string, unknown>
    try {
      const parsed = JSON.parse(line) as unknown
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
        pushTurn('system', line, [])
        continue
      }
      obj = parsed as Record<string, unknown>
    } catch {
      parseErrors += 1
      pushTurn('system', line, [])
      continue
    }

    const ts = extractTs(obj)
    const objType = typeof obj.type === 'string' ? obj.type : ''

    // 1. Codex format (`response_item` / `session_meta`)
    if (objType === 'session_meta') {
      detectedFormat = 'codex'
      continue
    }
    if (objType === 'response_item' && obj.payload && typeof obj.payload === 'object') {
      detectedFormat = 'codex'
      const payload = obj.payload as Record<string, unknown>
      const pType = typeof payload.type === 'string' ? payload.type : ''
      if (pType === 'function_call' || pType === 'custom_tool_call') {
        const name = String(payload.name ?? '工具调用')
        const content = stringifyUnknown(payload.arguments ?? payload.input ?? '')
        pushTurn('assistant', '', [{ kind: 'tool_call', name, content }], ts)
        continue
      }
      if (pType === 'function_call_output' || pType === 'custom_tool_call_output') {
        const name = String(payload.call_id ?? payload.name ?? '工具返回')
        const content = stringifyUnknown(payload.output ?? '')
        pushTurn('tool', '', [{ kind: 'tool_result', name, content }], ts)
        continue
      }
      const pRole = String(payload.role ?? 'assistant').toLowerCase()
      const role: SessionTurn['role'] =
        pRole === 'user' ? 'user' : pRole === 'tool' ? 'tool' : pRole === 'system' || pRole === 'developer' ? 'system' : 'assistant'
      if (Array.isArray(payload.content)) {
        const { textParts, blocks } = extractTextAndBlocksFromArray(payload.content)
        pushTurn(role, textParts.join('\n\n'), blocks, ts)
      } else if (typeof payload.content === 'string') {
        pushTurn(role, payload.content, [], ts)
      }
      continue
    }

    // 2. Pi format (`type: "message"`, `message: { role, content }`)
    if (objType === 'session') {
      detectedFormat = 'pi'
      continue
    }
    if (objType === 'message' && obj.message && typeof obj.message === 'object') {
      detectedFormat = 'pi'
      const msg = obj.message as Record<string, unknown>
      const mRole = String(msg.role ?? 'assistant').toLowerCase()
      const role: SessionTurn['role'] =
        mRole === 'user' ? 'user' : mRole.includes('tool') ? 'tool' : mRole === 'system' ? 'system' : 'assistant'
      const c = msg.content
      if (typeof c === 'string') {
        pushTurn(role, c, [], ts)
      } else if (Array.isArray(c)) {
        const { textParts, blocks } = extractTextAndBlocksFromArray(c)
        pushTurn(role, textParts.join('\n\n'), blocks, ts)
      }
      continue
    }

    // 3. Claude Code format (`type: "user" | "assistant"`, `message: { content }`)
    if ((objType === 'user' || objType === 'assistant') && obj.message && typeof obj.message === 'object') {
      detectedFormat = 'claude'
      const msg = obj.message as Record<string, unknown>
      const c = msg.content
      if (typeof c === 'string') {
        pushTurn(objType, c, [], ts)
      } else if (Array.isArray(c)) {
        const { textParts, blocks } = extractTextAndBlocksFromArray(c)
        const onlyToolResults = textParts.length === 0 && blocks.length > 0 && blocks.every((b) => b.kind === 'tool_result')
        pushTurn(onlyToolResults ? 'tool' : objType, textParts.join('\n\n'), blocks, ts)
      }
      continue
    }

    // 4. Antigravity transcript.jsonl & generic `{ role, content | text | parts, stderr, tool_calls, tool_outputs }`
    const nested = obj.message && typeof obj.message === 'object' ? (obj.message as Record<string, unknown>) : null
    const roleRaw = String(nested?.role ?? obj.role ?? objType).toLowerCase()
    if (obj.parts || obj.workspace_uri || roleRaw === 'model') {
      detectedFormat = 'antigravity'
    }
    const role: SessionTurn['role'] =
      roleRaw === 'user'
        ? 'user'
        : roleRaw === 'assistant' || roleRaw === 'model'
          ? 'assistant'
          : roleRaw.includes('tool') || roleRaw === 'function'
            ? 'tool'
            : 'system'

    const contentRaw = nested?.content ?? nested?.text ?? obj.content ?? obj.text ?? obj.parts
    const textParts: string[] = []
    const blocks: SessionToolBlock[] = []

    if (typeof contentRaw === 'string') {
      if (contentRaw) textParts.push(contentRaw)
    } else if (Array.isArray(contentRaw)) {
      const extracted = extractTextAndBlocksFromArray(contentRaw)
      textParts.push(...extracted.textParts)
      blocks.push(...extracted.blocks)
    }

    if (typeof obj.stderr === 'string' && obj.stderr) {
      blocks.push({ kind: 'stderr', name: '标准错误输出 (stderr)', content: obj.stderr, isError: true })
    }
    if (typeof obj.stdout === 'string' && obj.stdout) {
      blocks.push({ kind: 'tool_result', name: '标准输出 (stdout)', content: obj.stdout })
    }
    if (Array.isArray(obj.tool_calls)) {
      for (const tc of obj.tool_calls) {
        if (!tc || typeof tc !== 'object') continue
        const rec = tc as Record<string, unknown>
        blocks.push({
          kind: 'tool_call',
          name: String(rec.name ?? '工具调用'),
          content: stringifyUnknown(rec.arguments ?? rec.input ?? rec.args ?? rec),
        })
      }
    }
    if (Array.isArray(obj.tool_outputs)) {
      for (const to of obj.tool_outputs) {
        if (!to || typeof to !== 'object') continue
        const rec = to as Record<string, unknown>
        blocks.push({
          kind: 'tool_result',
          name: String(rec.name ?? '工具输出'),
          content: stringifyUnknown(rec.output ?? rec.content ?? rec),
          isError: rec.is_error === true || Boolean(rec.error),
        })
      }
    }

    pushTurn(role, textParts.join('\n\n'), blocks, ts)
  }

  return {
    turns,
    totalLines,
    parseErrors,
    format: detectedFormat,
  }
}

export function filterSessionTurns(
  turns: readonly SessionTurn[],
  query: string,
  roleFilter: 'all' | 'user' | 'assistant' | 'tool' = 'all',
): SessionTurn[] {
  const q = query.trim().toLowerCase()
  return turns.filter((t) => {
    if (roleFilter !== 'all' && t.role !== roleFilter) return false
    if (!q) return true
    if (t.text.toLowerCase().includes(q)) return true
    return t.blocks.some((b) => b.name.toLowerCase().includes(q) || b.content.toLowerCase().includes(q))
  })
}

export interface PaginatedSessionTurns {
  page: number
  totalPages: number
  totalTurns: number
  startIndex: number
  endIndex: number
  items: SessionTurn[]
}

export function paginateSessionTurns(
  turns: readonly SessionTurn[],
  rawPage: number,
  pageSize = SESSION_TURNS_PER_PAGE,
): PaginatedSessionTurns {
  const size = Math.max(1, Math.trunc(pageSize))
  const totalTurns = turns.length
  const totalPages = Math.max(1, Math.ceil(totalTurns / size))
  const page = Math.max(1, Math.min(totalPages, Math.trunc(rawPage || 1)))
  const startIndex = (page - 1) * size
  const endIndex = Math.min(totalTurns, startIndex + size)
  return {
    page,
    totalPages,
    totalTurns,
    startIndex,
    endIndex,
    items: turns.slice(startIndex, endIndex),
  }
}

// ── Online Snapshot (`ut-online-snapshot/1`) & CSV Table Parsers ──────────────────────────────────────────────

export interface OnlineSnapshotDoc {
  source: string
  kind: string
  title: string
  link: string
  ts: string
  people: string[]
  summary: string
  text: string
}

export function parseOnlineSnapshot(rawText: string): OnlineSnapshotDoc | null {
  try {
    const parsed = JSON.parse(rawText) as Record<string, unknown>
    if (!parsed || typeof parsed !== 'object' || parsed.schema !== 'ut-online-snapshot/1') return null
    return {
      source: typeof parsed.source === 'string' ? parsed.source : '',
      kind: typeof parsed.kind === 'string' ? parsed.kind : '',
      title: typeof parsed.title === 'string' ? parsed.title : '',
      link: typeof parsed.link === 'string' ? parsed.link : '',
      ts: typeof parsed.ts === 'string' ? parsed.ts : '',
      people: Array.isArray(parsed.people)
        ? parsed.people.filter((p): p is string => typeof p === 'string' && p.trim().length > 0)
        : [],
      summary: typeof parsed.summary === 'string' ? parsed.summary : '',
      text: typeof parsed.text === 'string' ? parsed.text : '',
    }
  } catch {
    return null
  }
}

export interface CsvPreviewTable {
  headers: string[]
  rows: string[][]
  truncated: boolean
}

export function parseCsvPreview(rawText: string, maxRows = 300): CsvPreviewTable {
  const allRows: string[][] = []
  let row: string[] = []
  let field = ''
  let inQuotes = false
  let truncated = false

  const pushRow = () => {
    row.push(field)
    field = ''
    if (row.some((c) => c.length > 0)) {
      allRows.push(row)
    }
    row = []
  }

  for (let i = 0; i < rawText.length; i++) {
    const ch = rawText[i]!
    if (inQuotes) {
      if (ch === '"') {
        if (rawText[i + 1] === '"') {
          field += '"'
          i += 1
        } else {
          inQuotes = false
        }
      } else {
        field += ch
      }
      continue
    }
    if (ch === '"') {
      inQuotes = true
    } else if (ch === ',') {
      row.push(field)
      field = ''
    } else if (ch === '\r') {
      if (rawText[i + 1] === '\n') i += 1
      pushRow()
      if (allRows.length > maxRows) {
        truncated = true
        break
      }
    } else if (ch === '\n') {
      pushRow()
      if (allRows.length > maxRows) {
        truncated = true
        break
      }
    } else {
      field += ch
    }
  }
  if (!truncated && (field.length > 0 || row.length > 0)) {
    pushRow()
  }

  const headers = allRows[0] ?? []
  const rows = allRows.slice(1, maxRows + 1)
  return { headers, rows, truncated: truncated || allRows.length - 1 > maxRows }
}
