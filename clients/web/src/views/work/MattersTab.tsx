// Auto-triaged Matters inbox inside WorkView (PD-08 M2, #308).
// Drops heavy Kanban board & Plan DAG chrome in favor of a calm, structured inbox grouped by mainline or posture.
// Pure stage helpers remain exported for backward compatibility without mounting board/DAG surfaces.
import { useCallback, useMemo, useRef, useState } from 'react'
import type { Matter, MatterBoardStage, Thread } from '../../../../../protocol/api/entities.ts'
import type { KanbanColumnDef } from '../../components/board/KanbanBoard.tsx'
import { w5 } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import {
  formatMatterFollowupMeta,
  groupMattersByPosture,
  matterDomainLabel,
  matterStatusMeta,
} from '../../lib/matter-detail.ts'
import { useFlipList } from '../../lib/motion.ts'
import { fmtTime } from '../../lib/runtime.tsx'
import { usePersistedBool, type InspectorSelection } from '../../lib/workbench.ts'
import { MainlineProjects } from './MainlineProjects.tsx'
import { MatterLaunchDrawer } from './MatterLaunchDrawer.tsx'

/** #160: 在办的事 folds by 主线 unless switched to posture list */
export const WORK_MATTERS_BY_MAINLINE_KEY = 'ut.workMattersByMainline'
export const WORK_MATTERS_VIEW_KEY = 'ut.workMattersView'
export const WORK_MATTERS_BOARD_FOLD_KEY = 'ut.workMattersBoardFold'

export type MattersViewMode = 'list'

const VALID_BOARD_STAGES = new Set<MatterBoardStage>(['triage', 'active', 'waiting', 'review', 'paused', 'done'])

export const MATTER_BOARD_COLUMNS: readonly KanbanColumnDef<MatterBoardStage>[] = [
  { id: 'triage', label: '待梳理', tone: 'neutral', emptyHint: '暂无待梳理事项' },
  { id: 'active', label: '推进中', tone: 'accent', emptyHint: '暂无推进中事项' },
  { id: 'waiting', label: '卡住 / 等回复', tone: 'warn', emptyHint: '暂无卡住或等待回复的事项' },
  { id: 'review', label: '待复盘', tone: 'ok', emptyHint: '暂无待复盘事项' },
  { id: 'paused', label: '先搁着', tone: 'warn', defaultFolded: true, emptyHint: '暂无搁置事项' },
  { id: 'done', label: '已了结', tone: 'ok', defaultFolded: true, emptyHint: '暂无已了结事项' },
]

export function inferMatterBoardStage(m: Matter): MatterBoardStage {
  if (m.board_stage && VALID_BOARD_STAGES.has(m.board_stage)) return m.board_stage
  if (m.status === 'done' || m.status === 'dropped' || m.status === 'merged' || m.status === 'reviewed') return 'done'
  if (m.status === 'paused') return 'paused'
  if (m.status === 'closing') return 'review'
  const waiting =
    m.waiting_on === 'me' ||
    m.waiting_on === 'them' ||
    m.waiting_on === 'both' ||
    (m.wait_me_count ?? 0) > 0 ||
    (m.wait_them_count ?? 0) > 0 ||
    (m.open_events ?? 0) > 0
  if (waiting) return 'waiting'
  if (m.status === 'open') return 'triage'
  return 'active'
}

export function fallbackMatterStatusForStage(stage: MatterBoardStage): string {
  switch (stage) {
    case 'triage':
      return 'open'
    case 'paused':
      return 'paused'
    case 'review':
      return 'closing'
    case 'done':
      return 'done'
    case 'active':
    case 'waiting':
    default:
      return 'active'
  }
}

export function MattersTab({
  matterFilter,
  onChangeFilter,
  shownMatters,
  activeMatterId,
  selection,
  tidyRunBusy,
  tidyRunBanner,
  tidyRunErr,
  onRunTidyNow,
  onDismissTidyBanner,
  onReloadMatters,
  onReloadAll,
  onOpenMatter,
  onSelect,
  threads = [],
  onNewMatterThread,
}: {
  matterFilter: 'open' | 'all'
  onChangeFilter: (f: 'open' | 'all') => void
  shownMatters: Matter[]
  activeMatterId: string | null
  selection: InspectorSelection
  tidyRunBusy: boolean
  tidyRunBanner: string | null
  tidyRunErr: string | null
  onRunTidyNow: () => void
  onDismissTidyBanner: () => void
  onReloadMatters: () => void
  onReloadAll: () => void
  onOpenMatter?: (id: string | null) => void
  onSelect: (sel: InspectorSelection) => void
  threads?: Thread[]
  onNewMatterThread?: (matterId: number, domain: 'work' | 'personal') => void
}) {
  const [matterOpBusyId, setMatterOpBusyId] = useState<string | null>(null)
  const [launchOpen, setLaunchOpen] = useState(false)
  const [byMainline, setByMainline] = usePersistedBool(WORK_MATTERS_BY_MAINLINE_KEY, true)
  const matterSections = useMemo(() => groupMattersByPosture(shownMatters), [shownMatters])
  const matterGridRef = useRef<HTMLDivElement>(null)
  useFlipList(matterGridRef, shownMatters.map((m) => m.id).join('|'))

  const openMatter = useCallback(
    (m: Matter) => {
      if (onOpenMatter) onOpenMatter(m.id)
      else onSelect({ kind: 'matter', id: m.id })
    },
    [onOpenMatter, onSelect],
  )

  const handleUndoAutoMatter = async (matterId: string, opId: string) => {
    if (matterOpBusyId) return
    setMatterOpBusyId(matterId)
    const r = await w5.undoMatterOp(opId)
    setMatterOpBusyId(null)
    if (r.ok) onReloadAll()
  }

  const handleDropMatter = async (matterId: string) => {
    if (matterOpBusyId) return
    setMatterOpBusyId(matterId)
    const r = await w5.regroup(matterId, { op: 'status', status: 'dropped', why: '工作台一键放下' })
    setMatterOpBusyId(null)
    if (r.ok) onReloadAll()
  }

  return (
    <>
      <div className="flex items-center justify-between gap-2 flex-wrap">
        <div className="flex items-center gap-1.5 flex-wrap">
          {(['open', 'all'] as const).map((f) => (
            <button
              key={f}
              type="button"
              onClick={() => onChangeFilter(f)}
              className={`px-2.5 py-1 rounded-[var(--r-inset)] text-xs border transition-colors ${
                matterFilter === f
                  ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                  : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
              }`}
            >
              {f === 'open' ? '进行中' : '全部事项'}
            </button>
          ))}

          <span className="w-px self-stretch bg-[var(--border-subtle)] mx-0.5" />
          <button
            type="button"
            data-testid="work-matters-by-mainline"
            aria-pressed={byMainline}
            onClick={() => setByMainline((v) => !v)}
            title={byMainline ? '当前按主线折叠，点击改按跟进状态' : '当前按跟进状态，点击改按主线折叠'}
            className={`px-2.5 py-1 rounded-[var(--r-inset)] text-xs border transition-colors ${
              byMainline
                ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
            }`}
          >
            {byMainline ? '按主线' : '按状态'}
          </button>
        </div>

        <div className="flex items-center gap-1.5">
          <button
            type="button"
            data-testid="matters-launch-btn"
            onClick={() => setLaunchOpen(true)}
            className="ut-btn-sec px-2.5 py-1 text-xs inline-flex items-center gap-1 text-[var(--accent)]"
          >
            <Icon name="sparkle" size={12} />
            <span>起局新建</span>
          </button>
          <button
            type="button"
            data-testid="work-tidy-now-btn"
            disabled={tidyRunBusy}
            onClick={onRunTidyNow}
            className="ut-btn-sec px-2.5 py-1 text-xs inline-flex items-center gap-1 disabled:opacity-50"
          >
            <Icon name="sparkle" size={12} />
            <span>{tidyRunBusy ? '整理中…' : '立即整理'}</span>
          </button>
          <button type="button" onClick={onReloadMatters} className="ut-btn-ghost px-2.5 py-1 text-xs inline-flex items-center gap-1">
            <Icon name="refresh" size={12} />
            <span>刷新</span>
          </button>
        </div>
      </div>

      {tidyRunBanner ? (
        <div
          data-testid="work-tidy-summary-banner"
          className="px-3.5 py-2.5 rounded-[var(--r-inset)] bg-[var(--accent-soft)] border border-[var(--accent)]/25 text-xs text-[var(--ink-primary)] flex items-center justify-between gap-2"
        >
          <span>{tidyRunBanner}</span>
          <button type="button" aria-label="关闭整理提示" onClick={onDismissTidyBanner} className="opacity-70 hover:opacity-100 shrink-0">
            <Icon name="close" size={11} />
          </button>
        </div>
      ) : null}

      {tidyRunErr ? (
        <div className="px-3 py-2 rounded-[var(--r-inset)] border border-[var(--status-danger)]/30 bg-[var(--status-danger)]/8 text-xs text-[var(--status-danger)]">
          {tidyRunErr}
        </div>
      ) : null}

      {byMainline ? (
        <MainlineProjects
          matters={shownMatters}
          threads={threads}
          activeMatterId={activeMatterId}
          selection={selection}
          onOpenMatter={onOpenMatter}
          onSelect={onSelect}
          onNewMatterThread={onNewMatterThread}
          onReloadAll={onReloadAll}
          onOpenLaunchDrawer={() => setLaunchOpen(true)}
        />
      ) : shownMatters.length === 0 ? (
        <div className="ut-card p-8 text-center flex flex-col items-center gap-2">
          <div className="text-xs text-[var(--ink-tertiary)]">暂无自动分拣出的在办事项</div>
          <div className="text-[11.5px] text-[var(--ink-tertiary)]">
            可点击右上角「立即整理」，从近期消息与对话中自动理出需要跟进的事。
          </div>
        </div>
      ) : (
        <div ref={matterGridRef} className="flex flex-col gap-5">
          {matterSections.map((sec) => (
            <section key={sec.key} data-testid={`matter-section-${sec.key}`} className="flex flex-col gap-2.5">
              <div className="flex items-center gap-2 text-xs font-medium text-[var(--ink-secondary)]">
                <span>{sec.label}</span>
                <span className="text-[11px] text-[var(--ink-tertiary)] ut-num">· {sec.items.length}</span>
              </div>
              <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
                {sec.items.map((m) => {
                  const selected = activeMatterId === m.id || (selection?.kind === 'matter' && selection.id === m.id)
                  const meta = formatMatterFollowupMeta(m)
                  const statusMeta = matterStatusMeta(m.status)
                  const isClosed = m.status === 'done' || m.status === 'dropped' || m.status === 'merged' || m.status === 'reviewed'
                  const opBusy = matterOpBusyId === m.id
                  const preview = m.wait_summary || m.close_condition
                  const openThisMatter = () => openMatter(m)
                  return (
                    <div
                      key={m.id}
                      data-flip-key={m.id}
                      role="group"
                      data-testid={`matter-card-${m.id}`}
                      className={`ut-card ut-card-hover p-4 text-left flex flex-col gap-2 ${
                        selected ? 'border-[var(--accent)] ring-1 ring-[var(--accent)]/30' : ''
                      }`}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <div className="flex items-center gap-1.5 flex-wrap min-w-0">
                          <span
                            data-testid={`matter-wait-badge-${m.id}`}
                            className="inline-flex items-center gap-1 flex-wrap"
                          >
                            {meta.waitMe > 0 ? (
                              <span className="px-2 py-0.5 rounded-[var(--r-micro)] text-[11px] font-medium bg-[var(--status-warn)]/14 text-[var(--status-warn)] ut-num">
                                等你 {meta.waitMe}
                              </span>
                            ) : null}
                            {meta.waitThem > 0 ? (
                              <span className="px-2 py-0.5 rounded-[var(--r-micro)] text-[11px] font-medium bg-[var(--accent-soft)] text-[var(--accent)] ut-num">
                                等对方 {meta.waitThem}
                                {meta.waitMe === 0 && meta.waitDurationLabel && meta.waitDurationLabel !== '刚刚'
                                  ? ` · ${meta.waitDurationLabel}`
                                  : ''}
                              </span>
                            ) : null}
                            {meta.waitMe === 0 && meta.waitThem === 0 ? (
                              <span className="px-2 py-0.5 rounded-[var(--r-micro)] text-[11px] font-medium bg-[var(--bg-subtle)] text-[var(--ink-secondary)]">
                                {statusMeta.label}
                              </span>
                            ) : null}
                          </span>
                          {m.auto_created ? (
                            <span className="text-[10.5px] text-[var(--ink-tertiary)]">自动理出</span>
                          ) : null}
                        </div>
                        <span className="text-[11px] text-[var(--ink-tertiary)] ut-num shrink-0">
                          {meta.activityLabel || fmtTime(m.last_activity_at ?? m.opened_at)}
                        </span>
                      </div>

                      <button
                        type="button"
                        onClick={openThisMatter}
                        className="text-left flex flex-col gap-1.5 min-w-0 focus:outline-none group"
                      >
                        <div className="text-[14px] font-semibold text-[var(--ink-primary)] group-hover:text-[var(--accent)] transition-colors line-clamp-2 leading-snug">
                          {m.title || `事项 #${m.id}`}
                        </div>
                        {preview ? (
                          <div className="text-xs text-[var(--ink-secondary)] line-clamp-2 leading-relaxed">
                            {preview}
                          </div>
                        ) : null}
                      </button>

                      <div className="mt-auto pt-1.5 flex items-center justify-between gap-2 text-[11px] text-[var(--ink-tertiary)]">
                        <div className="flex items-center gap-2 min-w-0 truncate">
                          <span>{matterDomainLabel(m.domain)}</span>
                          {meta.waitMe > 0 && meta.waitThem > 0 ? (
                            <span className="ut-num">· 等你 {meta.waitMe} · 等对方 {meta.waitThem}</span>
                          ) : null}
                        </div>
                        {!isClosed ? (
                          <div className="flex items-center gap-1.5 shrink-0">
                            {m.last_auto_op_id ? (
                              <button
                                type="button"
                                data-testid={`matter-undo-auto-${m.id}`}
                                disabled={opBusy}
                                onClick={(e) => {
                                  e.stopPropagation()
                                  void handleUndoAutoMatter(m.id, m.last_auto_op_id!)
                                }}
                                className="px-2 py-0.5 rounded-[var(--r-micro)] text-[11px] text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors disabled:opacity-50"
                              >
                                撤销
                              </button>
                            ) : null}
                            <button
                              type="button"
                              data-testid={`matter-drop-${m.id}`}
                              disabled={opBusy}
                              onClick={(e) => {
                                e.stopPropagation()
                                void handleDropMatter(m.id)
                              }}
                              className="px-2 py-0.5 rounded-[var(--r-micro)] text-[11px] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors disabled:opacity-50"
                            >
                              放下
                            </button>
                          </div>
                        ) : null}
                      </div>
                    </div>
                  )
                })}
              </div>
            </section>
          ))}
        </div>
      )}

      <MatterLaunchDrawer
        open={launchOpen}
        onClose={() => setLaunchOpen(false)}
        onCreated={() => onReloadAll()}
        onOpenMatter={(id) => {
          if (onOpenMatter) onOpenMatter(id)
          else onSelect({ kind: 'matter', id })
        }}
      />
    </>
  )
}
