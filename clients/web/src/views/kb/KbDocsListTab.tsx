// Center Tab 2: Categorized Docs Library (8 semantic `doc_class` chips, format/sort filters,
// `显示草稿` & `含 Legacy 归档` toggles default OFF, 1-row-per-family canonical list with version badges),
// plus Inbox Triage cards (L3 suggestion + 1-click reassign + `记住此类路径/关键词规则`) & Legacy Archive view.
import {
  Archive,
  CheckCircle2,
  FileCode2,
  FileSpreadsheet,
  FileText,
  Globe,
  History,
  Inbox,
  MessageSquareText,
  Pin,
  Presentation,
  Tag,
} from 'lucide-react'
import { useMemo, useState } from 'react'
import type {
  DocClass,
  KbDocMetaReq,
  KbDocMetaRes,
  KbDocsCounts,
  KbDocSummary,
  RuleMatchField,
} from '../../../../../protocol/api/kb.ts'
import { SelectField, Switch, toast } from '../../components/ui.tsx'
import { w5 } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import {
  classificationSourceLabel,
  DOC_CLASS_LIST,
  docClassLabel,
  docKindLabel,
  filterAndFoldDocs,
  FORMAT_FILTER_OPTIONS,
  formatEntityDisplayName,
  formatFileSize,
  formatRelativeTimeZh,
  formatVersionBadge,
  groupEntitiesForTree,
  inferSuggestedRule,
  LIFECYCLE_META,
  RULE_MATCH_FIELD_OPTIONS,
  validateRulePattern,
  type KbDocFilters,
  type KbSortMode,
  type KbWorkbenchTarget,
  type WikiEntityCard,
} from './kb-helpers.ts'

function DocFormatGlyph({ kind }: { kind: string }) {
  const k = kind.toLowerCase()
  if (k === 'pptx' || k === 'ppt') return <Presentation size={14} className="text-[var(--status-warn)] shrink-0" aria-hidden="true" />
  if (k === 'xlsx' || k === 'xls' || k === 'csv') return <FileSpreadsheet size={14} className="text-[var(--status-ok)] shrink-0" aria-hidden="true" />
  if (k === 'html') return <Globe size={14} className="text-[var(--accent)] shrink-0" aria-hidden="true" />
  if (k === 'session_digest') return <MessageSquareText size={14} className="text-[var(--accent)] shrink-0" aria-hidden="true" />
  if (k === 'repo_card' || k === 'git_pr' || k === 'git_mr' || k === 'git_issue') {
    return <FileCode2 size={14} className="text-[var(--ink-secondary)] shrink-0" aria-hidden="true" />
  }
  return <FileText size={14} className="text-[var(--ink-tertiary)] shrink-0" aria-hidden="true" />
}

// ── Inbox Triage Card (L3 Suggestion + 1-Click Reassign + Remember Rule) ──────────────────────────────────────

function InboxTriageCard({
  doc,
  entities,
  selected,
  onPreview,
  onMutated,
}: {
  doc: KbDocSummary
  entities: readonly WikiEntityCard[]
  selected: boolean
  onPreview: () => void
  onMutated: () => void
}) {
  const grouped = useMemo(() => groupEntitiesForTree(entities, ''), [entities])
  const defaultEntity = doc.entity_id ?? grouped.work[0]?.id ?? grouped.studies[0]?.id ?? ''
  const [targetEntity, setTargetEntity] = useState<string>(defaultEntity)
  const [targetClass, setTargetClass] = useState<DocClass>(doc.doc_class)
  const [rememberRule, setRememberRule] = useState(false)
  const suggestedRule = useMemo(() => inferSuggestedRule(doc), [doc])
  const [ruleField, setRuleField] = useState<RuleMatchField>(suggestedRule.match_field)
  const [rulePattern, setRulePattern] = useState(suggestedRule.pattern)
  const [busy, setBusy] = useState(false)
  const [ruleError, setRuleError] = useState<string | null>(null)

  const handleConfirmAssign = async () => {
    if (busy) return
    if (!targetEntity) {
      toast.error('请先选择归属项目')
      return
    }
    let rulePayload: KbDocMetaReq['remember_rule'] | undefined
    if (rememberRule) {
      const err = validateRulePattern(rulePattern)
      if (err) {
        setRuleError(err)
        return
      }
      setRuleError(null)
      rulePayload = { match_field: ruleField, pattern: rulePattern.trim() }
    }
    setBusy(true)
    try {
      const req: KbDocMetaReq = {
        artifact_id: doc.id,
        entity_id: targetEntity,
        doc_class: targetClass,
        ...(rulePayload ? { remember_rule: rulePayload } : {}),
      }
      const res = await w5.updateKbDocMeta(req)
      if (res.ok) {
        const body = res.body as KbDocMetaRes | undefined
        const entName = entities.find((e) => e.id === targetEntity)?.name ?? targetEntity
        const extra =
          body && body.rule_applied_count > 0
            ? `，并按规则自动归类同类文档 ${body.rule_applied_count} 篇`
            : ''
        toast.success(`已归入「${entName}」${extra}`)
        onMutated()
      } else {
        toast.error(res.error || '归类保存失败')
      }
    } finally {
      setBusy(false)
    }
  }

  const handleMarkLegacy = async () => {
    if (busy) return
    setBusy(true)
    try {
      const res = await w5.updateKbDocMeta({
        artifact_id: doc.id,
        lifecycle_status: 'legacy',
        pin_canonical: false,
      })
      if (res.ok) {
        toast.success(`已将「${doc.title}」移入 Legacy 历史库`)
        onMutated()
      } else {
        toast.error(res.error || '标为过期失败')
      }
    } finally {
      setBusy(false)
    }
  }

  const confidencePct = Math.round(Math.max(0, Math.min(1, doc.entity_confidence)) * 100)

  return (
    <article
      data-testid={`kb-inbox-card-${doc.id}`}
      className={`ut-card p-3.5 flex flex-col gap-3 transition-colors ${
        selected ? 'border-[var(--accent)] ring-1 ring-[var(--accent-ring)]' : ''
      }`}
    >
      {/* Top Row: Title + Source/Confidence Hint */}
      <div className="flex items-start justify-between gap-2">
        <button
          type="button"
          onClick={onPreview}
          className="min-w-0 flex-1 text-left flex items-start gap-2 group"
        >
          <div className="mt-0.5">
            <DocFormatGlyph kind={doc.kind} />
          </div>
          <div className="min-w-0 flex-1">
            <div className="text-[13.5px] font-semibold text-[var(--ink-primary)] group-hover:text-[var(--accent)] truncate">
              {doc.title}
            </div>
            <div className="text-[11.5px] text-[var(--ink-tertiary)] truncate mt-0.5 font-mono">
              {doc.uri}
            </div>
          </div>
        </button>
        <div className="flex items-center gap-1.5 shrink-0">
          <span className="px-2 py-0.5 rounded-full text-[11px] bg-[var(--status-pending-bg)] text-[var(--status-warn)] font-medium">
            智能建议 · {docClassLabel(doc.doc_class)}
            {confidencePct > 0 && confidencePct < 100 ? ` (${confidencePct}%)` : ''}
          </span>
          <button
            type="button"
            onClick={onPreview}
            className="ut-btn-ghost px-2 py-1 text-xs"
          >
            预览
          </button>
        </div>
      </div>

      {/* Reassign Controls */}
      <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
        <div className="flex flex-col gap-1">
          <span className="text-[11px] text-[var(--ink-tertiary)]">归入项目或研习</span>
          <SelectField
            value={targetEntity}
            onChange={setTargetEntity}
            disabled={busy}
            ariaLabel="选择归属项目"
          >
            <option value="">请选择归属项目…</option>
            {grouped.work.length > 0 ? (
              <optgroup label="工作项目">
                {grouped.work.map((e) => (
                  <option key={e.id} value={e.id}>
                    {formatEntityDisplayName(e)}
                  </option>
                ))}
              </optgroup>
            ) : null}
            {grouped.studies.length > 0 ? (
              <optgroup label="个人研习">
                {grouped.studies.map((e) => (
                  <option key={e.id} value={e.id}>
                    {formatEntityDisplayName(e)}
                  </option>
                ))}
              </optgroup>
            ) : null}
            {grouped.external.length > 0 ? (
              <optgroup label="外部参考">
                {grouped.external.map((e) => (
                  <option key={e.id} value={e.id}>
                    {formatEntityDisplayName(e)}
                  </option>
                ))}
              </optgroup>
            ) : null}
          </SelectField>
        </div>
        <div className="flex flex-col gap-1">
          <span className="text-[11px] text-[var(--ink-tertiary)]">文档语义角色</span>
          <SelectField
            value={targetClass}
            onChange={(v) => setTargetClass(v as DocClass)}
            disabled={busy}
            ariaLabel="选择语义分类"
          >
            {DOC_CLASS_LIST.map((c) => (
              <option key={c.id} value={c.id}>
                {c.label}
              </option>
            ))}
          </SelectField>
        </div>
      </div>

      {/* Remember Rule Learning Toggle */}
      <div className="pt-2 border-t border-[var(--border-subtle)] flex flex-col gap-2">
        <div className="flex items-center justify-between gap-2 flex-wrap">
          <label className="inline-flex items-center gap-2 text-xs text-[var(--ink-secondary)] cursor-pointer">
            <Switch
              checked={rememberRule}
              onChange={(v) => {
                setRememberRule(v)
                setRuleError(null)
              }}
              label="记住此类路径/关键词规则"
              testId={`kb-inbox-remember-rule-${doc.id}`}
            />
            <span>记住此类路径/关键词规则（同类新文档自动入槽）</span>
          </label>
          <div className="flex items-center gap-1.5 shrink-0">
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleMarkLegacy()}
              className="ut-btn-ghost px-2.5 py-1 text-xs"
            >
              标为 Legacy
            </button>
            <button
              type="button"
              data-testid={`kb-inbox-confirm-${doc.id}`}
              disabled={busy || !targetEntity}
              onClick={() => void handleConfirmAssign()}
              className="ut-btn-primary px-3 py-1 text-xs font-medium"
            >
              {busy ? '归类中…' : '确认归类'}
            </button>
          </div>
        </div>

        {rememberRule ? (
          <div className="p-2.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/65 flex flex-col gap-2">
            <div className="grid grid-cols-1 sm:grid-cols-[160px_1fr] gap-2">
              <SelectField
                value={ruleField}
                onChange={(v) => setRuleField(v as RuleMatchField)}
                disabled={busy}
                ariaLabel="规则匹配维度"
              >
                {RULE_MATCH_FIELD_OPTIONS.map((opt) => (
                  <option key={opt.id} value={opt.id}>
                    {opt.label}
                  </option>
                ))}
              </SelectField>
              <input
                type="text"
                data-testid={`kb-inbox-rule-pattern-${doc.id}`}
                value={rulePattern}
                onChange={(e) => {
                  setRulePattern(e.target.value)
                  setRuleError(null)
                }}
                placeholder="输入目录前缀或文件名关键词（至少 3 个字符）…"
                className="px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs font-mono text-[var(--ink-primary)] focus:border-[var(--accent)] focus:outline-none"
              />
            </div>
            {ruleError ? (
              <div className="text-[11.5px] text-[var(--status-danger)]">{ruleError}</div>
            ) : null}
          </div>
        ) : null}
      </div>
    </article>
  )
}

// ── Main Docs List / Inbox / Legacy Center Pane ───────────────────────────────────────────────────────────────

export interface KbDocsListTabProps {
  target: KbWorkbenchTarget
  docs: readonly KbDocSummary[]
  counts: KbDocsCounts
  total: number
  loading: boolean
  loadingMore: boolean
  hasMore: boolean
  error: string | null
  filters: KbDocFilters
  selectedDocId: string | null
  freshDocIds: ReadonlySet<string>
  entities: readonly WikiEntityCard[]
  onChangeFilters: (patch: Partial<KbDocFilters>) => void
  onSelectDoc: (docId: string, opts?: { openVersions?: boolean }) => void
  onLoadMore: () => void
  onMutated: () => void
}

export function KbDocsListTab({
  target,
  docs,
  counts,
  total,
  loading,
  loadingMore,
  hasMore,
  error,
  filters,
  selectedDocId,
  freshDocIds,
  entities,
  onChangeFilters,
  onSelectDoc,
  onLoadMore,
  onMutated,
}: KbDocsListTabProps) {
  const visibleDocs = useMemo(() => {
    if (target.kind === 'inbox') return [...docs]
    return filterAndFoldDocs(docs, {
      showDrafts: filters.showDrafts,
      showLegacy: filters.showLegacy,
      docClass: filters.docClass,
      formatGroup: filters.formatGroup,
      sort: filters.sort,
      allowLegacyOnly: target.kind === 'legacy_all',
    })
  }, [target.kind, docs, filters.showDrafts, filters.showLegacy, filters.docClass, filters.formatGroup, filters.sort])

  const entityNameMap = useMemo(
    () => new Map(entities.map((e) => [e.id, formatEntityDisplayName(e)])),
    [entities],
  )

  return (
    <div data-testid="kb-docs-list-tab" className="@container h-full min-h-0 flex flex-col overflow-hidden">
      {/* Contextual Header for Inbox or Legacy All */}
      {target.kind === 'inbox' ? (
        <div className="shrink-0 px-4 py-3 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)] flex items-center justify-between gap-3">
          <div className="flex items-center gap-2 min-w-0">
            <Inbox size={15} className="text-[var(--status-danger)] shrink-0" aria-hidden="true" />
            <div className="min-w-0">
              <div className="text-[14px] font-semibold text-[var(--ink-primary)]">
                待归类收件箱
                <span className="ml-2 text-xs font-normal text-[var(--ink-tertiary)] ut-num">
                  {counts.inbox_pending || docs.length} 篇待确认
                </span>
              </div>
              <div className="text-xs text-[var(--ink-tertiary)] truncate">
                低置信度或新导入的散落资料会暂存于此，不会污染任何正式项目简报；确认归属可同时沉淀自动规则。
              </div>
            </div>
          </div>
        </div>
      ) : target.kind === 'legacy_all' ? (
        <div className="shrink-0 px-4 py-3 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)] flex items-center gap-2.5">
          <Archive size={15} className="text-[var(--ink-secondary)] shrink-0" aria-hidden="true" />
          <div className="min-w-0">
            <div className="text-[14px] font-semibold text-[var(--ink-primary)]">
              Legacy 历史归档库
              <span className="ml-2 text-xs font-normal text-[var(--ink-tertiary)] ut-num">
                共 {counts.legacy || total} 篇
              </span>
            </div>
            <div className="text-xs text-[var(--ink-tertiary)] truncate">
              所有过期与历史归档原件均已无损保留并硬隔离出默认检索与简报；选中任意一篇可在右栏一键恢复为现行版。
            </div>
          </div>
        </div>
      ) : null}

      {/* 8 Semantic doc_class Filter Chips (2 tidy wrapped rows — zero horizontal clipping) */}
      {target.kind !== 'inbox' ? (
        <div className="shrink-0 px-4 pt-2.5 pb-2 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)]/75 flex flex-col gap-2">
          <div
            data-testid="kb-doc-class-chips"
            role="group"
            aria-label="按文档语义角色筛选"
            className="flex flex-wrap items-center gap-1.5"
          >
            <button
              type="button"
              data-testid="kb-class-chip-all"
              aria-pressed={filters.docClass === null}
              onClick={() => onChangeFilters({ docClass: null })}
              className={`min-h-[24px] px-2.5 py-0.5 rounded-full text-[11.5px] leading-5 whitespace-nowrap transition-colors shrink-0 border ${
                filters.docClass === null
                  ? 'bg-[var(--accent)] text-[var(--accent-ink)] border-transparent font-medium'
                  : 'bg-[var(--bg-surface)] border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] hover:border-[var(--border-strong)]'
              }`}
            >
              全部
            </button>
            {DOC_CLASS_LIST.map((cls) => {
              const active = filters.docClass === cls.id
              return (
                <button
                  key={cls.id}
                  type="button"
                  data-testid={`kb-class-chip-${cls.id}`}
                  aria-pressed={active}
                  onClick={() =>
                    onChangeFilters({
                      docClass: active ? null : cls.id,
                      ...(cls.id === 'draft_scratch' && !active ? { showDrafts: true } : {}),
                    })
                  }
                  className={`min-h-[24px] px-2.5 py-0.5 rounded-full text-[11.5px] leading-5 whitespace-nowrap transition-colors shrink-0 border ${
                    active
                      ? 'bg-[var(--accent)] text-[var(--accent-ink)] border-transparent font-medium'
                      : 'bg-[var(--bg-surface)] border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] hover:border-[var(--border-strong)]'
                  }`}
                >
                  {cls.label}
                </button>
              )
            })}
          </div>

          {/* Search, Format & Sort Row + Anti-Legacy Toggles (`显示草稿` / `含 Legacy 归档` default OFF) */}
          <div className="flex flex-col gap-1.5">
            <div className="flex items-center gap-2 flex-wrap @[460px]:flex-nowrap">
              <div className="flex-1 min-w-[150px] flex items-center gap-1.5 px-2.5 py-1 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] focus-within:border-[var(--accent)]">
                <Icon name="search" size={12} className="text-[var(--ink-tertiary)] shrink-0" />
                <input
                  type="text"
                  data-testid="kb-docs-filter-input"
                  value={filters.q}
                  onChange={(e) => onChangeFilters({ q: e.target.value })}
                  placeholder="筛选标题、路径或正文…"
                  aria-label="筛选文档"
                  className="flex-1 min-w-0 bg-transparent text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none"
                />
                {filters.q ? (
                  <button
                    type="button"
                    aria-label="清除搜索词"
                    onClick={() => onChangeFilters({ q: '' })}
                    className="text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)]"
                  >
                    <Icon name="close" size={11} />
                  </button>
                ) : null}
              </div>

              <SelectField
                value={filters.formatGroup}
                onChange={(v) => onChangeFilters({ formatGroup: v })}
                ariaLabel="按格式筛选"
                className="w-[112px] shrink-0"
              >
                {FORMAT_FILTER_OPTIONS.map((f) => (
                  <option key={f.id} value={f.id}>
                    {f.label}
                  </option>
                ))}
              </SelectField>

              <SelectField
                value={filters.sort}
                onChange={(v) => onChangeFilters({ sort: v as KbSortMode })}
                ariaLabel="排序方式"
                className="w-[104px] shrink-0"
              >
                <option value="mtime">按更新时间</option>
                <option value="class">按语义分类</option>
                <option value="title">按标题排序</option>
              </SelectField>
            </div>

            {target.kind === 'entity' ? (
              <div className="flex items-center justify-end gap-3 text-xs text-[var(--ink-secondary)] flex-wrap">
                <label className="inline-flex items-center gap-1.5 cursor-pointer">
                  <span>
                    显示草稿
                    {counts.draft > 0 ? <span className="ml-0.5 text-[var(--ink-tertiary)] ut-num">({counts.draft})</span> : null}
                  </span>
                  <Switch
                    checked={filters.showDrafts}
                    onChange={(v) => onChangeFilters({ showDrafts: v })}
                    label="显示草稿"
                    testId="kb-toggle-drafts"
                  />
                </label>
                <label className="inline-flex items-center gap-1.5 cursor-pointer">
                  <span>
                    含 Legacy 归档
                    {counts.legacy > 0 ? <span className="ml-0.5 text-[var(--ink-tertiary)] ut-num">({counts.legacy})</span> : null}
                  </span>
                  <Switch
                    checked={filters.showLegacy}
                    onChange={(v) => onChangeFilters({ showLegacy: v })}
                    label="含 Legacy 归档"
                    testId="kb-toggle-legacy"
                  />
                </label>
              </div>
            ) : null}
          </div>
        </div>
      ) : null}

      {error ? (
        <div className="mx-4 mt-3 px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)]">
          {error}
        </div>
      ) : null}

      {/* Scrollable Document Rows or Inbox Triage Cards */}
      <div className="flex-1 min-h-0 overflow-y-auto px-4 py-3 flex flex-col gap-2">
        {loading && visibleDocs.length === 0 ? (
          <div className="py-10 text-center text-xs text-[var(--ink-tertiary)] flex items-center justify-center gap-2">
            <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
            <span>正在加载文档列表…</span>
          </div>
        ) : visibleDocs.length === 0 ? (
          <div
            data-testid="kb-docs-empty"
            className="ut-card px-5 py-10 text-center flex flex-col items-center gap-2"
          >
            <div className="text-[13.5px] font-semibold text-[var(--ink-primary)]">
              {target.kind === 'inbox'
                ? '待归类收件箱已清空'
                : target.kind === 'legacy_all'
                  ? '暂无 Legacy 过期归档文档'
                  : '当前筛选下暂无现行文档'}
            </div>
            <div className="text-xs text-[var(--ink-tertiary)] max-w-[340px] leading-relaxed">
              {target.kind === 'inbox'
                ? '所有已采集资料均已准确归入各自项目或研习专题。'
                : target.kind === 'entity' && (counts.draft > 0 || counts.legacy > 0) && !filters.showDrafts && !filters.showLegacy
                  ? `该项目下有 ${counts.draft} 篇草稿、${counts.legacy} 篇 Legacy 历史归档已自动折叠；可开启上方开关查阅。`
                  : '尝试清空搜索词或切换文档分类。'}
            </div>
          </div>
        ) : target.kind === 'inbox' ? (
          visibleDocs.map((doc) => (
            <InboxTriageCard
              key={doc.id}
              doc={doc}
              entities={entities}
              selected={selectedDocId === doc.id}
              onPreview={() => onSelectDoc(doc.id)}
              onMutated={onMutated}
            />
          ))
        ) : (
          visibleDocs.map((doc) => {
            const active = selectedDocId === doc.id
            const versionBadge = formatVersionBadge(doc)
            const relTime = formatRelativeTimeZh(doc.mtime)
            const life = LIFECYCLE_META[doc.lifecycle_status]
            const isDecision = doc.doc_class === 'decision_final'
            const isFresh = freshDocIds.has(doc.id)
            const entName = doc.entity_id ? entityNameMap.get(doc.entity_id) : null

            return (
              <div
                key={doc.id}
                data-testid={`kb-doc-row-${doc.id}`}
                data-lifecycle={doc.lifecycle_status}
                onClick={() => onSelectDoc(doc.id)}
                role="button"
                tabIndex={0}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault()
                    onSelectDoc(doc.id)
                  }
                }}
                className={`group px-3.5 py-2.5 rounded-[var(--r-card)] border transition-colors cursor-pointer flex flex-col gap-1.5 ${
                  active
                    ? 'bg-[var(--bg-surface)] border-[var(--accent)] shadow-[var(--shadow-sm)]'
                    : isDecision
                      ? 'bg-[var(--bg-surface)] border-[var(--border-subtle)] border-l-[3px] border-l-[var(--accent)] hover:border-[var(--border-strong)]'
                      : 'bg-[var(--bg-surface)]/85 border-[var(--border-subtle)] hover:bg-[var(--bg-surface-hover)] hover:border-[var(--border-strong)]'
                }`}
              >
                {/* Row 1: Format Icon + Full Readable Title (up to 2 lines, zero premature truncation) */}
                <div className="flex items-start gap-2 min-w-0">
                  <div className="mt-[3px] shrink-0">
                    <DocFormatGlyph kind={doc.kind} />
                  </div>
                  <span
                    data-testid={`kb-doc-title-${doc.id}`}
                    title={doc.title}
                    className={`flex-1 min-w-0 line-clamp-2 break-words text-[13.5px] leading-snug ${
                      doc.lifecycle_status === 'legacy'
                        ? 'text-[var(--ink-secondary)] line-through decoration-[var(--ink-tertiary)]/60'
                        : 'text-[var(--ink-primary)] font-medium'
                    }`}
                  >
                    {doc.title}
                  </span>

                  {isFresh ? (
                    <span className="mt-0.5 px-1.5 py-px rounded-full bg-[var(--status-online-bg)] text-[var(--status-ok)] text-[10.5px] font-medium shrink-0">
                      刚更新
                    </span>
                  ) : null}
                </div>

                {/* Row 2: Semantic Class + Kind + Version Pill + Status Badges + Size & Relative Time */}
                <div className="flex items-center gap-1.5 flex-wrap pl-[22px] text-[11px]">
                  <span
                    className={`px-1.5 py-px rounded-[var(--r-micro)] font-medium ${
                      isDecision
                        ? 'bg-[var(--accent-soft)] text-[var(--accent)]'
                        : 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)]'
                    }`}
                  >
                    {docClassLabel(doc.doc_class)}
                  </span>

                  <span className="px-1.5 py-px rounded-[var(--r-micro)] bg-[var(--bg-subtle)]/75 text-[var(--ink-tertiary)]">
                    {docKindLabel(doc.kind)}
                  </span>

                  {versionBadge ? (
                    <button
                      type="button"
                      data-testid={`kb-doc-version-badge-${doc.id}`}
                      onClick={(e) => {
                        e.stopPropagation()
                        onSelectDoc(doc.id, { openVersions: true })
                      }}
                      title="在右栏切换或对照历史版本"
                      className="inline-flex items-center gap-1 px-1.5 py-px rounded-full border border-[var(--border-subtle)] bg-[var(--bg-subtle)] hover:border-[var(--accent)] text-[11px] font-medium text-[var(--ink-secondary)] hover:text-[var(--accent)] ut-num shrink-0 transition-colors"
                    >
                      <History size={10} aria-hidden="true" />
                      <span>{versionBadge}</span>
                    </button>
                  ) : null}

                  {doc.pin_canonical ? (
                    <span className="inline-flex items-center gap-0.5 px-1.5 py-px rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)] font-medium">
                      <Pin size={10} aria-hidden="true" />
                      <span>已置顶现行</span>
                    </span>
                  ) : null}

                  {doc.lifecycle_status !== 'canonical' ? (
                    <span
                      className={`px-1.5 py-px rounded-[var(--r-micro)] font-medium ${
                        life.tone === 'danger'
                          ? 'bg-[var(--status-danger-bg)] text-[var(--status-danger)]'
                          : life.tone === 'warn'
                            ? 'bg-[var(--status-pending-bg)] text-[var(--status-warn)]'
                            : 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)]'
                      }`}
                    >
                      {life.label}
                    </span>
                  ) : null}

                  {doc.vault_status === 'stored' ? (
                    <span
                      data-testid={`kb-doc-vault-badge-${doc.id}`}
                      className="inline-flex items-center gap-0.5 px-1.5 py-px rounded-[var(--r-micro)] bg-[var(--status-online-bg)] text-[var(--status-ok)] font-medium"
                    >
                      <CheckCircle2 size={10} aria-hidden="true" />
                      <span>原件已存档</span>
                    </span>
                  ) : doc.vault_status === 'pending' ? (
                    <span className="px-1.5 py-px rounded-[var(--r-micro)] bg-[var(--status-pending-bg)] text-[var(--status-warn)]">
                      原件归档中
                    </span>
                  ) : null}

                  {doc.classification_source === 'l3_llm' ? (
                    <span className="inline-flex items-center gap-0.5 px-1.5 py-px rounded-[var(--r-micro)] border border-[var(--border-subtle)] text-[var(--ink-tertiary)]">
                      <Tag size={9.5} aria-hidden="true" />
                      <span>{classificationSourceLabel(doc.classification_source)}</span>
                    </span>
                  ) : null}

                  {target.kind === 'legacy_all' && entName ? (
                    <span className="px-1.5 py-px rounded-[var(--r-micro)] border border-[var(--border-subtle)] text-[var(--ink-tertiary)] truncate max-w-[140px]">
                      {entName}
                    </span>
                  ) : null}

                  {doc.original_bytes > 0 || relTime ? (
                    <span className="ml-auto inline-flex items-center gap-2 text-[var(--ink-tertiary)] ut-num shrink-0">
                      {doc.original_bytes > 0 ? <span>{formatFileSize(doc.original_bytes)}</span> : null}
                      {relTime ? <span>{relTime}</span> : null}
                    </span>
                  ) : null}
                </div>
              </div>
            )
          })
        )}

        {hasMore ? (
          <div className="pt-2 pb-4 flex justify-center">
            <button
              type="button"
              data-testid="kb-docs-load-more"
              disabled={loadingMore}
              onClick={onLoadMore}
              className="ut-btn-sec px-4 py-1.5 text-xs font-medium"
            >
              {loadingMore ? '加载中…' : `加载更多（当前已展示 ${visibleDocs.length} / ${total}）`}
            </button>
          </div>
        ) : null}
      </div>
    </div>
  )
}
