// Left Pane of the 3-Pane Project Knowledge Workbench:
// Grouped entity tree (工作项目 / 个人研习 / 待归类收件箱 / collapsible 外部参考 & Legacy 历史库),
// instant filter, live "刚更新" indicator, canonical doc counts, Matter counts, and ⌘K search trigger.
import { Archive, BookOpen, FolderGit2, Inbox, Shield } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Icon } from '../../lib/icons.tsx'
import {
  formatEntityDisplayName,
  formatRelativeTimeZh,
  groupEntitiesForTree,
  type KbWorkbenchTarget,
  type WikiEntityCard,
} from './kb-helpers.ts'

export interface KbEntityTreeProps {
  entities: readonly WikiEntityCard[]
  loading: boolean
  connected: boolean
  inboxPending: number
  legacyTotalCount?: number
  selectedTarget: KbWorkbenchTarget
  freshEntityIds: ReadonlySet<string>
  matterCountByEntity?: ReadonlyMap<string, number>
  onSelectTarget: (target: KbWorkbenchTarget) => void
  onOpenSearch: () => void
  onRefresh: () => void
  localMountTrigger?: React.ReactNode
}

export function KbEntityTree({
  entities,
  loading,
  connected,
  inboxPending,
  legacyTotalCount,
  selectedTarget,
  freshEntityIds,
  matterCountByEntity,
  onSelectTarget,
  onOpenSearch,
  onRefresh,
  localMountTrigger,
}: KbEntityTreeProps) {
  const [filterQuery, setFilterQuery] = useState('')
  const [externalOpen, setExternalOpen] = useState(false)
  const [legacyOpen, setLegacyOpen] = useState(false)

  const grouped = useMemo(
    () => groupEntitiesForTree(entities, filterQuery),
    [entities, filterQuery],
  )

  const isSelectedEntity = (id: string) =>
    selectedTarget.kind === 'entity' && selectedTarget.entityId === id

  const renderEntityRow = (ent: WikiEntityCard, opts?: { isStudy?: boolean }) => {
    const active = isSelectedEntity(ent.id)
    const fresh = freshEntityIds.has(ent.id)
    const matterCount = ent.matter_count ?? matterCountByEntity?.get(ent.id) ?? 0
    const displayName = formatEntityDisplayName(ent)
    const relTime = formatRelativeTimeZh(ent.last_doc_mtime)

    return (
      <button
        key={ent.id}
        type="button"
        data-testid={`kb-entity-row-${ent.id}`}
        aria-current={active ? 'page' : undefined}
        onClick={() => onSelectTarget({ kind: 'entity', entityId: ent.id })}
        title={[
          displayName,
          ent.canonical_doc_count > 0 ? `${ent.canonical_doc_count} 篇现行文档` : '暂无现行文档',
          matterCount > 0 ? `${matterCount} 项关联事项` : '',
          relTime ? `更新于 ${relTime}` : '',
        ]
          .filter(Boolean)
          .join(' · ')}
        className={`group w-full px-2.5 py-2 rounded-[var(--r-inset)] text-left flex flex-col gap-1 transition-colors border ${
          active
            ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] border-[var(--border-subtle)] shadow-[var(--shadow-sm)]'
            : 'border-transparent text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)]'
        }`}
      >
        <div className="flex items-center gap-1.5 min-w-0">
          {opts?.isStudy ? (
            <Shield size={12} className="text-[var(--ink-tertiary)] shrink-0" aria-hidden="true" />
          ) : (
            <FolderGit2
              size={12}
              className={active ? 'text-[var(--accent)] shrink-0' : 'text-[var(--ink-tertiary)] shrink-0'}
              aria-hidden="true"
            />
          )}
          <span className={`flex-1 min-w-0 truncate text-[13px] ${active ? 'font-semibold' : 'font-medium'}`}>
            {displayName}
          </span>
          {fresh ? (
            <span
              data-testid={`kb-entity-fresh-${ent.id}`}
              title="刚更新"
              aria-label="刚更新"
              className="inline-flex items-center gap-1 px-1.5 py-[1px] rounded-full bg-[var(--status-online-bg)] text-[var(--status-ok)] text-[10.5px] font-medium shrink-0"
            >
              <span className="w-1.5 h-1.5 rounded-full bg-[var(--status-ok)]" />
              <span>刚更新</span>
            </span>
          ) : ent.dirty ? (
            <span
              title="有新定稿待重编简报"
              aria-label="有新定稿待重编简报"
              className="w-1.5 h-1.5 rounded-full bg-[var(--status-warn)] shrink-0"
            />
          ) : null}
        </div>
        <div className="flex items-center gap-2 pl-[18px] text-[11px] text-[var(--ink-tertiary)] ut-num">
          <span>{ent.canonical_doc_count} 篇</span>
          {matterCount > 0 ? (
            <span className="px-1.5 py-px rounded-[4px] bg-[var(--accent-soft)] text-[var(--accent)] font-medium">
              {matterCount} 事项
            </span>
          ) : null}
          {ent.exists ? (
            <span className="text-[var(--status-ok)]" title="已生成项目简报">
              简报
            </span>
          ) : null}
          {relTime ? <span className="ml-auto truncate">{relTime}</span> : null}
        </div>
      </button>
    )
  }

  return (
    <aside
      data-testid="kb-entity-tree"
      aria-label="项目知识目录"
      className="h-full min-h-0 flex flex-col bg-[var(--bg-sidebar)] border-r border-[var(--border-subtle)] select-none"
    >
      {/* Top Header & Global KB Search Trigger */}
      <div className="shrink-0 px-3 pt-3 pb-2.5 border-b border-[var(--border-subtle)] flex flex-col gap-2">
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-1.5 min-w-0">
            <BookOpen size={14} className="text-[var(--accent)] shrink-0" aria-hidden="true" />
            <span className="text-[13.5px] font-semibold text-[var(--ink-primary)] truncate">
              项目知识库
            </span>
            <span
              title={connected ? '知识库已在线同步' : '知识库节点离线'}
              className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                connected ? 'bg-[var(--status-ok)]' : 'bg-[var(--ink-tertiary)]'
              }`}
            />
          </div>
          <div className="flex items-center gap-0.5 shrink-0">
            {localMountTrigger}
            <button
              type="button"
              data-testid="kb-tree-refresh"
              onClick={onRefresh}
              title="刷新目录与最新文档"
              aria-label="刷新知识库目录"
              className="p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
            >
              <Icon name="refresh" size={12} />
            </button>
          </div>
        </div>

        {/* ⌘K Global KB Search Button */}
        <button
          type="button"
          data-testid="kb-open-search-btn"
          onClick={onOpenSearch}
          className="w-full flex items-center gap-2 px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] hover:border-[var(--border-strong)] text-xs text-[var(--ink-secondary)] transition-colors"
        >
          <Icon name="search" size={12} className="text-[var(--ink-tertiary)] shrink-0" />
          <span className="flex-1 text-left truncate">全局检索知识原件…</span>
          <kbd className="ut-kbd">⌘K</kbd>
        </button>

        {/* Instant Local Tree Filter */}
        <div className="flex items-center gap-1.5 px-2 py-1 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)]/75 focus-within:border-[var(--accent)]">
          <input
            type="text"
            data-testid="kb-tree-filter-input"
            value={filterQuery}
            onChange={(e) => setFilterQuery(e.target.value)}
            placeholder="筛选项目或研习…"
            aria-label="筛选项目或研习"
            className="flex-1 min-w-0 bg-transparent text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none"
          />
          {filterQuery ? (
            <button
              type="button"
              aria-label="清除筛选"
              onClick={() => setFilterQuery('')}
              className="text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)]"
            >
              <Icon name="close" size={11} />
            </button>
          ) : null}
        </div>
      </div>

      {/* Scrollable Entity Tree Body */}
      <div className="flex-1 min-h-0 overflow-y-auto px-2 py-2.5 flex flex-col gap-3">
        {/* Pending Triage Inbox (always accessible, prominent red count pill when > 0) */}
        <button
          type="button"
          data-testid="kb-tree-inbox-btn"
          aria-current={selectedTarget.kind === 'inbox' ? 'page' : undefined}
          onClick={() => onSelectTarget({ kind: 'inbox' })}
          className={`w-full px-2.5 py-2 rounded-[var(--r-inset)] flex items-center gap-2 text-left transition-colors border ${
            selectedTarget.kind === 'inbox'
              ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-semibold border-[var(--border-subtle)] shadow-[var(--shadow-sm)]'
              : inboxPending > 0
                ? 'border-[var(--status-danger)]/20 bg-[var(--status-danger-bg)]/55 text-[var(--ink-primary)] font-medium hover:bg-[var(--status-danger-bg)]'
                : 'border-transparent text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)]'
          }`}
        >
          <Inbox
            size={13}
            className={inboxPending > 0 ? 'text-[var(--status-danger)] shrink-0' : 'text-[var(--ink-tertiary)] shrink-0'}
            aria-hidden="true"
          />
          <span className="flex-1 min-w-0 truncate text-[13px]">待归类收件箱</span>
          {inboxPending > 0 ? (
            <span
              data-testid="kb-inbox-pending-pill"
              className="px-1.5 py-0.5 rounded-full text-[11px] font-semibold leading-none ut-num bg-[var(--status-danger)] text-[var(--accent-ink)] shrink-0"
            >
              {inboxPending}
            </span>
          ) : (
            <span className="text-[11px] text-[var(--ink-tertiary)] shrink-0">已清空</span>
          )}
        </button>

        {/* Group 1: 工作项目 (work:*) */}
        <section aria-label="工作项目" className="flex flex-col gap-0.5">
          <div className="px-2 pb-1 flex items-center justify-between text-[11px] font-medium text-[var(--ink-tertiary)]">
            <span>工作项目</span>
            <span className="ut-num">{grouped.work.length}</span>
          </div>
          {loading && entities.length === 0 ? (
            <div className="px-2.5 py-2 text-xs text-[var(--ink-tertiary)]">正在加载项目目录…</div>
          ) : grouped.work.length === 0 ? (
            <div className="px-2.5 py-1.5 text-xs text-[var(--ink-tertiary)]">
              {filterQuery ? '没有匹配的工作项目' : '暂无已归类工作项目'}
            </div>
          ) : (
            grouped.work.map((ent) => renderEntityRow(ent))
          )}
        </section>

        {/* Group 2: 个人研习 (studies/*) */}
        <section aria-label="个人研习" className="pt-2 border-t border-[var(--border-subtle)] flex flex-col gap-0.5">
          <div className="px-2 pb-1 flex items-center justify-between text-[11px] font-medium text-[var(--ink-tertiary)]">
            <span className="inline-flex items-center gap-1">
              <Shield size={10} aria-hidden="true" />
              <span>个人研习</span>
            </span>
            <span className="ut-num">{grouped.studies.length}</span>
          </div>
          {grouped.studies.length === 0 ? (
            <div className="px-2.5 py-1.5 text-xs text-[var(--ink-tertiary)]">
              {filterQuery ? '没有匹配的研习主题' : '暂无个人研习专题'}
            </div>
          ) : (
            grouped.studies.map((ent) => renderEntityRow(ent, { isStudy: true }))
          )}
        </section>

        {/* Collapsible: 外部参考 (ref:external) */}
        <section aria-label="外部参考" className="pt-2 border-t border-[var(--border-subtle)] flex flex-col gap-0.5">
          <button
            type="button"
            data-testid="kb-tree-external-toggle"
            aria-expanded={externalOpen}
            onClick={() => setExternalOpen((v) => !v)}
            className="w-full px-2 py-1 rounded-[var(--r-micro)] flex items-center gap-1.5 text-[11.5px] font-medium text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
          >
            <Icon name={externalOpen ? 'chevronDown' : 'chevron'} size={11} />
            <span className="flex-1 text-left">外部参考</span>
            <span className="ut-num">{grouped.external.length}</span>
          </button>
          {externalOpen ? (
            grouped.external.length === 0 ? (
              <div className="px-3 py-1.5 text-xs text-[var(--ink-tertiary)]">暂无外部参考集合</div>
            ) : (
              <div className="flex flex-col gap-0.5 pl-1">{grouped.external.map((ent) => renderEntityRow(ent))}</div>
            )
          ) : null}
        </section>

        {/* Collapsible: Legacy 历史库 */}
        <section aria-label="Legacy 历史库" className="pt-1 flex flex-col gap-0.5">
          <button
            type="button"
            data-testid="kb-tree-legacy-toggle"
            aria-expanded={legacyOpen}
            onClick={() => setLegacyOpen((v) => !v)}
            className="w-full px-2 py-1 rounded-[var(--r-micro)] flex items-center gap-1.5 text-[11.5px] font-medium text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
          >
            <Icon name={legacyOpen ? 'chevronDown' : 'chevron'} size={11} />
            <Archive size={11} aria-hidden="true" />
            <span className="flex-1 text-left">Legacy 历史库</span>
            {typeof legacyTotalCount === 'number' && legacyTotalCount > 0 ? (
              <span className="ut-num">{legacyTotalCount}</span>
            ) : null}
          </button>
          {legacyOpen ? (
            <div className="flex flex-col gap-0.5 pl-1 pt-0.5">
              <button
                type="button"
                data-testid="kb-tree-legacy-all-btn"
                aria-current={selectedTarget.kind === 'legacy_all' ? 'page' : undefined}
                onClick={() => onSelectTarget({ kind: 'legacy_all' })}
                className={`w-full px-2.5 py-1.5 rounded-[var(--r-inset)] text-left text-xs flex items-center justify-between gap-2 transition-colors border ${
                  selectedTarget.kind === 'legacy_all'
                    ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-semibold border-[var(--border-subtle)] shadow-[var(--shadow-sm)]'
                    : 'border-transparent text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)]'
                }`}
              >
                <span className="truncate">全部过期与归档原件</span>
                {typeof legacyTotalCount === 'number' ? (
                  <span className="text-[11px] text-[var(--ink-tertiary)] ut-num">{legacyTotalCount}</span>
                ) : null}
              </button>
              {grouped.legacy.map((ent) => renderEntityRow(ent))}
            </div>
          ) : null}
        </section>
      </div>
    </aside>
  )
}
