// US-21 (#124): Wide-canvas Single-Matter Primary View.
// - Responsive Tailwind v4 @container two-column layout (@[860px]:grid-cols-[minmax(0,1fr)_300px])
//   so the canvas breathes at ~1032px and gracefully stacks when a child InspectorPane slides in.
// - Aligned with Pin 2 PD-03 Vision calibration (docs/design/00-why.md §0.2 / §0.6):
//   restrains metadata clutter (no priority tags, progress bars, or KPI counters),
//   highlights 「发心 / 方向 / 完成标准」 and offers a calm 「事 + 心双维度复盘」 entry.
import { useCallback, useEffect, useMemo, useState } from 'react'
import type { MatterRes, MatterTimelineRes, TimelineRes } from '../../../../protocol/api/ledgers.ts'
import { store, w5 } from '../conn/client.ts'
import { isComposingKey } from '../../../shared/src/render/ime.ts'
import { opKind } from '../../../shared/src/w5/labels.ts'
import { useEntity, useList } from '../store/hooks.ts'
import { Icon } from '../lib/icons.tsx'
import {
  formatDualReflectionNote,
  formatWaitDuration,
  matterDomainLabel,
  matterDomainToNoteDomain,
  matterStatusMeta,
  selectMatterPendingApprovals,
  selectMatterThreads,
} from '../lib/matter-detail.ts'
import { fmtTime, RefusalBanner, useTarget } from '../lib/runtime.tsx'
import { localDateStr, mergeStoreEvents, useHubGet, type InspectorSelection } from '../lib/workbench.ts'
import { ApprovalCard } from './ApprovalCard.tsx'
import { CompactDispatchBar } from './CompactDispatchBar.tsx'
import { KbBindingBar, MatterTimeline } from './MatterTimeline.tsx'
import { StatusPill } from './ui.tsx'
import { MatterClosureDrawer } from '../views/work/MatterClosureDrawer.tsx'

export type MatterDetailViewProps = {
  matterId: string
  onBack: () => void
  onSelect: (sel: InspectorSelection) => void
  onOpenMatter: (id: string) => void
  onOpenThread: (threadId: string) => void
  onNewMatterThread: (matterId: number, domain: 'work' | 'personal') => void
}

export function MatterDetailView({
  matterId,
  onBack,
  onSelect,
  onOpenMatter,
  onOpenThread,
  onNewMatterThread,
}: MatterDetailViewProps) {
  const storeMatter = useEntity(store, 'matter', matterId)?.data
  const { data, loading, error, reload } = useHubGet<MatterRes>(`/api/v1/matters/${encodeURIComponent(matterId)}`)
  const matter = data?.matter ?? storeMatter

  const allThreads = useList(store, 'thread')
  const allApprovals = useList(store, 'approval')
  const storeNotes = useList(store, 'note')
  const storeEvents = useList(store, 'event')
  const { busy: matterBusy, refusal: matterRefusal } = useTarget(`matter:${matterId}`)
  const { busy: noteBusy, refusal: noteRefusal } = useTarget('notes')

  const [renaming, setRenaming] = useState(false)
  const [titleDraft, setTitleDraft] = useState('')
  const [dispatchOpen, setDispatchOpen] = useState(false)
  const [closureOpen, setClosureOpen] = useState(false)
  const [timelineTick, setTimelineTick] = useState(0)
  const [kbBindings, setKbBindings] = useState<MatterTimelineRes['bindings']>([])

  // Pin 2 PD-03: 事 + 心双维度复盘 inputs
  const [matterCue, setMatterCue] = useState('')
  const [mindCue, setMindCue] = useState('')
  const [reflectSavedHint, setReflectSavedHint] = useState<string | null>(null)

  const matterNum = Number(matterId)
  const validMatterNum = Number.isFinite(matterNum) && matterNum > 0 ? matterNum : null

  // Pull existing matter-linked reflection notes from life timeline (last 90 days) to complement live store notes.
  const timelineNoteQuery = useMemo(
    () =>
      validMatterNum != null
        ? { from: localDateStr(-90), to: localDateStr(0), matter: String(validMatterNum), kind: 'note' }
        : undefined,
    [validMatterNum],
  )
  const { data: matterNoteLines, reload: reloadNotes } = useHubGet<TimelineRes>(
    validMatterNum != null ? '/api/v1/timeline' : null,
    timelineNoteQuery,
  )

  // Reset transient local UI state when switching to another matter.
  useEffect(() => {
    setRenaming(false)
    setDispatchOpen(false)
    setClosureOpen(false)
    setKbBindings([])
    setMatterCue('')
    setMindCue('')
    setReflectSavedHint(null)
  }, [matterId])

  useEffect(() => {
    if (data?.matter) store.current('matter', data.matter, data.seq)
    if (data?.events) {
      for (const ev of data.events) store.current('event', ev, data.seq)
    }
  }, [data])

  const childIds = useMemo(
    () => (data?.children ?? []).map((c) => Number(c.id)).filter((n) => Number.isFinite(n) && n > 0),
    [data?.children],
  )

  const relatedThreads = useMemo(() => {
    if (validMatterNum == null) return []
    return selectMatterThreads(
      allThreads.map((r) => r.data),
      validMatterNum,
      childIds,
      data?.thread_ids ?? [],
    )
  }, [allThreads, validMatterNum, childIds, data?.thread_ids])

  const pendingApprovals = useMemo(() => {
    if (validMatterNum == null) return []
    return selectMatterPendingApprovals(
      allApprovals.map((r) => r.data),
      validMatterNum,
      childIds,
    )
  }, [allApprovals, validMatterNum, childIds])

  const recentReflections = useMemo(() => {
    if (validMatterNum == null) return [] as { key: string; ts: number; text: string }[]
    const family = new Set<number>([validMatterNum, ...childIds])
    const items: { key: string; ts: number; text: string }[] = []
    const seenTexts = new Set<string>()

    for (const r of storeNotes) {
      if (r.data.matter_id != null && family.has(r.data.matter_id)) {
        const text = r.data.text.trim()
        if (!text) continue
        const ts = r.data.ts ?? 0
        const dedupeKey = `${Math.floor(ts / 1000)}:${text}`
        if (seenTexts.has(dedupeKey)) continue
        seenTexts.add(dedupeKey)
        items.push({ key: `store:${r.data.id}`, ts, text })
      }
    }
    for (const line of matterNoteLines?.lines ?? []) {
      const text = line.text.trim()
      if (!text) continue
      const dedupeKey = `${Math.floor(line.ts / 1000)}:${text}`
      if (seenTexts.has(dedupeKey)) continue
      seenTexts.add(dedupeKey)
      items.push({ key: `line:${line.ref}:${line.ts}`, ts: line.ts, text })
    }

    return items.sort((a, b) => b.ts - a.ts).slice(0, 4)
  }, [storeNotes, matterNoteLines, validMatterNum, childIds])

  const undoableOps = useMemo(
    () => (data?.ops ?? []).filter((o) => o.undoable).slice(0, 3),
    [data?.ops],
  )

  const mergedEvents = useMemo(
    () => mergeStoreEvents(data?.events, storeEvents),
    [data?.events, storeEvents],
  )

  const openWaitMeEvents = useMemo(
    () => mergedEvents.filter((e) => e.state === 'open' && (e.level === 'decide' || e.level === 'reply')).slice(0, 3),
    [mergedEvents],
  )

  const openWaitThemEvents = useMemo(
    () => mergedEvents.filter((e) => e.state === 'open' && e.level === 'watch').slice(0, 3),
    [mergedEvents],
  )

  const handleRefreshAll = useCallback(() => {
    reload()
    setTimelineTick((t) => t + 1)
  }, [reload])

  const handleBindingsLoaded = useCallback((next: MatterTimelineRes['bindings']) => {
    setKbBindings(next)
  }, [])

  if (!matter && loading) {
    return (
      <div data-testid="matter-detail-view" className="@container h-full overflow-y-auto px-6 py-5">
        <div className="max-w-[1280px] mx-auto flex flex-col gap-4">
          <button
            type="button"
            data-testid="matter-detail-back"
            onClick={onBack}
            className="self-start ut-btn-ghost px-2.5 py-1 text-xs inline-flex items-center gap-1"
          >
            <span>← 在办的事</span>
          </button>
          <div className="text-xs text-[var(--ink-tertiary)] py-8">正在展开单事全貌…</div>
        </div>
      </div>
    )
  }

  if (!matter) {
    return (
      <div data-testid="matter-detail-view" className="@container h-full overflow-y-auto px-6 py-5">
        <div className="max-w-[1280px] mx-auto flex flex-col gap-4">
          <button
            type="button"
            data-testid="matter-detail-back"
            onClick={onBack}
            className="self-start ut-btn-ghost px-2.5 py-1 text-xs inline-flex items-center gap-1"
          >
            <span>← 在办的事</span>
          </button>
          <div className="ut-card p-6 text-xs text-[var(--ink-tertiary)]">
            {error ? `读取事项失败：${error}` : `未找到事项 #${matterId}`}
          </div>
        </div>
      </div>
    )
  }

  const domain: 'work' | 'personal' = matter.domain === 'personal' ? 'personal' : 'work'
  const statusInfo = matterStatusMeta(matter.status)
  const displayTitle = matter.title || `事项 #${matter.id}`
  const latestThread = relatedThreads[0] ?? null
  const isActiveStatus = matter.status === 'active' || matter.status === 'open' || matter.status === 'closing'

  const startRename = () => {
    setTitleDraft(matter.title ?? '')
    setRenaming(true)
  }

  const commitRename = async () => {
    const trimmed = titleDraft.trim()
    setRenaming(false)
    if (!trimmed || trimmed === matter.title) return
    const res = await w5.regroup(matter.id, { op: 'rename', title: trimmed })
    if (res.ok) handleRefreshAll()
  }

  const changeStatus = async (nextStatus: 'active' | 'paused' | 'done' | 'dropped', why?: string) => {
    if (matter.status === nextStatus) return
    const res = await w5.regroup(matter.id, { op: 'status', status: nextStatus, ...(why ? { why } : {}) })
    if (res.ok) handleRefreshAll()
  }

  const undoAutoTidy = async () => {
    if (!matter.last_auto_op_id) return
    const res = await w5.undoMatterOp(matter.last_auto_op_id)
    if (!res.ok) return
    if (matter.auto_created) onBack()
    else handleRefreshAll()
  }

  const submitReflection = async () => {
    const formatted = formatDualReflectionNote(matterCue, mindCue)
    if (!formatted || validMatterNum == null || noteBusy) return
    const res = await w5.addNote({
      text: formatted,
      matter_id: validMatterNum,
      domain: matterDomainToNoteDomain(matter.domain),
    })
    if (res.ok) {
      setMatterCue('')
      setMindCue('')
      setReflectSavedHint('已记入时间线')
      reloadNotes()
      window.setTimeout(() => setReflectSavedHint(null), 2600)
    }
  }

  const openOrStartReflectionThread = () => {
    if (latestThread) {
      onOpenThread(latestThread.id)
    } else if (validMatterNum != null) {
      onNewMatterThread(validMatterNum, domain)
    }
  }

  return (
    <div data-testid="matter-detail-view" className="@container h-full overflow-y-auto px-6 py-5">
      <div className="max-w-[1280px] mx-auto flex flex-col gap-5">
        {/* ── Top Header: Back + Title (inline rename) + Quiet Actions ── */}
        <header className="flex flex-col gap-3 pb-4 border-b border-[var(--border-subtle)]">
          <div className="flex items-center justify-between gap-3 flex-wrap">
            <div className="flex items-center gap-2 flex-wrap">
              <button
                type="button"
                data-testid="matter-detail-back"
                onClick={onBack}
                className="ut-btn-ghost px-2.5 py-1 text-xs inline-flex items-center gap-1 text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]"
              >
                <span>← 在办的事</span>
              </button>
              <StatusPill tone={statusInfo.tone} dot>
                {statusInfo.label}
              </StatusPill>
              <span className="px-2 py-0.5 rounded-full border border-[var(--border-subtle)] text-xs text-[var(--ink-tertiary)]">
                {matterDomainLabel(matter.domain)}
              </span>
            </div>

            <div className="flex items-center gap-2 flex-wrap">
              {latestThread ? (
                <>
                  <button
                    type="button"
                    data-testid="matter-continue-chat"
                    onClick={() => onOpenThread(latestThread.id)}
                    className="ut-btn-primary px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1.5"
                  >
                    <Icon name="chat" size={13} />
                    <span>续聊最近对话</span>
                  </button>
                  <button
                    type="button"
                    data-testid="matter-new-chat"
                    onClick={() => { if (validMatterNum != null) onNewMatterThread(validMatterNum, domain) }}
                    className="ut-btn-sec px-2.5 py-1.5 text-xs inline-flex items-center gap-1"
                  >
                    <Icon name="plus" size={12} />
                    <span>新对话</span>
                  </button>
                </>
              ) : (
                <button
                  type="button"
                  data-testid="matter-new-chat"
                  onClick={() => { if (validMatterNum != null) onNewMatterThread(validMatterNum, domain) }}
                  className="ut-btn-primary px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1.5"
                >
                  <Icon name="chat" size={13} />
                  <span>发起事项对话</span>
                </button>
              )}

              <button
                type="button"
                data-testid="matter-dispatch-toggle"
                aria-expanded={dispatchOpen}
                onClick={() => setDispatchOpen((v) => !v)}
                className={`px-3 py-1.5 rounded-[var(--r-inset)] text-xs font-medium inline-flex items-center gap-1.5 border transition-colors ${
                  dispatchOpen
                    ? 'border-[var(--accent)] bg-[var(--accent-soft)] text-[var(--accent)]'
                    : 'border-[var(--border-subtle)] bg-[var(--bg-surface)] text-[var(--ink-primary)] hover:border-[var(--border-strong)]'
                }`}
              >
                <Icon name="tasks" size={13} />
                <span>派给节点</span>
              </button>
            </div>
          </div>

          {/* Inline-renamable Title + Quiet Direction Preview */}
          <div className="flex flex-col gap-1.5">
            {renaming ? (
              <div className="flex items-center gap-2 max-w-[680px]">
                <input
                  type="text"
                  autoFocus
                  value={titleDraft}
                  onChange={(e) => setTitleDraft(e.target.value)}
                  onBlur={() => void commitRename()}
                  onKeyDown={(e) => {
                    if (isComposingKey(e.nativeEvent)) return
                    if (e.key === 'Enter') {
                      e.preventDefault()
                      void commitRename()
                    } else if (e.key === 'Escape') {
                      e.preventDefault()
                      e.stopPropagation()
                      setRenaming(false)
                    }
                  }}
                  aria-label="重命名事项标题"
                  className="flex-1 min-w-0 px-2.5 py-1 rounded-[var(--r-inset)] border border-[var(--accent)] bg-[var(--bg-surface)] text-[18px] font-semibold text-[var(--ink-primary)] focus:outline-none"
                />
              </div>
            ) : (
              <div className="group flex items-center gap-2 min-w-0">
                <h1
                  onClick={startRename}
                  title="点击重命名事项标题"
                  className="text-[20px] font-semibold tracking-tight text-[var(--ink-primary)] leading-snug cursor-text hover:text-[var(--accent)] transition-colors break-words"
                >
                  {displayTitle}
                </h1>
                <button
                  type="button"
                  onClick={startRename}
                  aria-label="重命名事项"
                  title="重命名事项"
                  className="opacity-0 group-hover:opacity-100 focus:opacity-100 p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-opacity shrink-0"
                >
                  <Icon name="edit" size={13} />
                </button>
              </div>
            )}

            {matter.close_condition ? (
              <p className="text-[13px] text-[var(--ink-secondary)] leading-relaxed max-w-[760px]">
                <span className="text-[var(--ink-tertiary)] mr-1.5">方向与完成标准：</span>
                {matter.close_condition}
              </p>
            ) : null}
          </div>

          <RefusalBanner op={matterRefusal} />
        </header>

        {/* ── On-demand Compact Dispatch Bar directly below Header ── */}
        <CompactDispatchBar
          open={dispatchOpen}
          matterId={validMatterNum}
          matterTitle={displayTitle}
          originLane={latestThread?.lane ?? null}
          onDispatched={(taskId) => {
            handleRefreshAll()
            onSelect({ kind: 'task', id: taskId })
          }}
          onClose={() => setDispatchOpen(false)}
        />

        {/* ── Responsive Two-Column Wide Canvas (@container @[860px]) ── */}
        <div className="grid grid-cols-1 @[860px]:grid-cols-[minmax(0,1fr)_300px] gap-5 items-start">
          {/* Left Primary Column: Related Threads Strip + Full MatterTimeline */}
          <section data-testid="matter-detail-main" className="min-w-0 flex flex-col gap-4">
            {relatedThreads.length > 0 ? (
              <div className="flex items-center gap-1.5 overflow-x-auto pb-0.5">
                <span className="text-xs text-[var(--ink-tertiary)] shrink-0 mr-1">关联对话</span>
                {relatedThreads.map((t) => (
                  <button
                    key={t.id}
                    type="button"
                    onClick={() => onOpenThread(t.id)}
                    className="shrink-0 inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-[var(--border-subtle)] bg-[var(--bg-surface)] hover:border-[var(--accent)]/45 hover:text-[var(--accent)] text-xs text-[var(--ink-primary)] transition-colors max-w-[240px]"
                  >
                    <Icon name="chat" size={11} className="text-[var(--ink-tertiary)] shrink-0" />
                    <span className="truncate">{t.title || `对话 ${t.id.slice(0, 6)}`}</span>
                    <span className="text-xs text-[var(--ink-tertiary)] ut-num shrink-0">
                      {fmtTime(t.last_item_at ?? t.created_at)}
                    </span>
                  </button>
                ))}
              </div>
            ) : null}

            <MatterTimeline
              matterId={String(matter.id)}
              onSelect={onSelect}
              onSelectThread={onOpenThread}
              showKbBar={false}
              showAllFilterChips
              refreshTick={timelineTick}
              onBindingsLoaded={handleBindingsLoaded}
            />
          </section>

          {/* Right Control & Reflection Rail (300px on wide canvas, stacks cleanly below 860px) */}
          <aside data-testid="matter-detail-rail" className="min-w-0 flex flex-col gap-4">
            {/* 1. Direction / Close Standard + Three-State Flow */}
            <div data-testid="matter-status-card" className="ut-card p-4 flex flex-col gap-3.5">
              <div>
                <div className="text-xs font-medium text-[var(--ink-tertiary)] mb-1.5">
                  发心 · 方向与完成标准
                </div>
                {matter.close_condition ? (
                  <p className="text-xs text-[var(--ink-primary)] leading-relaxed whitespace-pre-wrap break-words">
                    {matter.close_condition}
                  </p>
                ) : (
                  <p className="text-xs text-[var(--ink-tertiary)] leading-relaxed">
                    尚未设定发心与完成标准，可在事项对话中约定为何做、做到哪算了结。
                  </p>
                )}
              </div>

              <div data-testid="matter-followup-posture" className="pt-3 border-t border-[var(--border-subtle)] flex flex-col gap-2.5">
                <div className="text-xs font-medium text-[var(--ink-tertiary)]">跟进态势（等你 / 等对方）</div>
                <div data-testid="matter-wait-me-list" className="flex flex-col gap-1.5">
                  <div className="text-xs text-[var(--status-warn)] font-medium">
                    等你处理（{openWaitMeEvents.length + pendingApprovals.length}）
                  </div>
                  {openWaitMeEvents.length === 0 && pendingApprovals.length === 0 ? (
                    <div className="text-xs text-[var(--ink-tertiary)]">眼下暂无需要你回复或拍板的条目</div>
                  ) : (
                    <>
                      {pendingApprovals.slice(0, 3).map((ap) => (
                        <button
                          key={`ap:${ap.id}`}
                          type="button"
                          onClick={() => onSelect({ kind: 'approval', id: ap.id })}
                          className="w-full text-left px-2 py-1.5 rounded-[var(--r-inset)] bg-[var(--status-pending-bg)] hover:bg-[var(--status-warn)]/15 text-xs text-[var(--ink-primary)] transition-colors truncate"
                        >
                          待审批：{ap.title || `审批 #${ap.id}`}
                        </button>
                      ))}
                      {openWaitMeEvents.map((ev) => (
                        <div
                          key={`me:${ev.id}`}
                          className="flex items-start justify-between gap-2 px-2 py-1.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)] text-xs"
                        >
                          <div className="min-w-0 flex-1">
                            <div className="text-[var(--ink-primary)] leading-snug break-words">
                              {ev.actor ? `${ev.actor}：` : ''}{ev.summary}
                            </div>
                          </div>
                          <button
                            type="button"
                            onClick={() => void w5.patchEvent(ev.id, { state: 'done' }).then(() => handleRefreshAll())}
                            className="text-xs text-[var(--accent)] hover:underline shrink-0"
                          >
                            已回
                          </button>
                        </div>
                      ))}
                    </>
                  )}
                </div>

                <div data-testid="matter-wait-them-list" className="flex flex-col gap-1.5">
                  <div className="text-xs text-[var(--accent)] font-medium">
                    等对方（{openWaitThemEvents.length}）
                  </div>
                  {openWaitThemEvents.length === 0 ? (
                    <div className="text-xs text-[var(--ink-tertiary)]">当前无等待对方回复或交付的条目</div>
                  ) : (
                    openWaitThemEvents.map((ev) => {
                      const waitDur = formatWaitDuration(ev.ts)
                      return (
                        <div
                          key={`them:${ev.id}`}
                          className="flex items-start justify-between gap-2 px-2 py-1.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)] text-xs"
                        >
                          <div className="min-w-0 flex-1">
                            <div className="text-[var(--ink-primary)] leading-snug break-words">
                              {ev.actor ? `${ev.actor}：` : ''}{ev.summary}
                            </div>
                            <div className="text-xs text-[var(--ink-tertiary)] mt-0.5">
                              {[ev.place, waitDur].filter(Boolean).join(' · ')}
                            </div>
                          </div>
                          <button
                            type="button"
                            onClick={() => void w5.patchEvent(ev.id, { state: 'done' }).then(() => handleRefreshAll())}
                            className="text-xs text-[var(--accent)] hover:underline shrink-0"
                          >
                            已收口
                          </button>
                        </div>
                      )
                    })
                  )}
                </div>
              </div>

              <div className="pt-3 border-t border-[var(--border-subtle)] flex flex-col gap-2">
                <div className="flex items-center justify-between gap-2">
                  <div className="text-xs font-medium text-[var(--ink-tertiary)]">这件事的状态</div>
                  <button
                    type="button"
                    data-testid="matter-closure-open"
                    onClick={() => setClosureOpen(true)}
                    className="px-2 py-0.5 rounded-[var(--r-btn)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] hover:border-[var(--accent)] hover:text-[var(--accent)] text-[11.5px] font-medium text-[var(--ink-secondary)] transition-colors"
                  >
                    事收复盘
                  </button>
                </div>
                <div className="grid grid-cols-3 gap-1.5">
                  <button
                    type="button"
                    data-testid="matter-status-active"
                    disabled={Boolean(matterBusy)}
                    aria-pressed={isActiveStatus}
                    onClick={() => void changeStatus('active')}
                    className={`px-2 py-1.5 rounded-[var(--r-inset)] border text-xs font-medium transition-colors ${
                      isActiveStatus
                        ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)]'
                        : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
                    }`}
                  >
                    进行中
                  </button>
                  <button
                    type="button"
                    data-testid="matter-status-paused"
                    disabled={Boolean(matterBusy)}
                    aria-pressed={matter.status === 'paused'}
                    onClick={() => void changeStatus('paused')}
                    className={`px-2 py-1.5 rounded-[var(--r-inset)] border text-xs font-medium transition-colors ${
                      matter.status === 'paused'
                        ? 'bg-[var(--status-pending-bg)] border-[var(--status-warn)]/40 text-[var(--status-warn)]'
                        : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
                    }`}
                  >
                    先放一放
                  </button>
                  <button
                    type="button"
                    data-testid="matter-status-done"
                    disabled={Boolean(matterBusy)}
                    aria-pressed={matter.status === 'done'}
                    onClick={() => void changeStatus('done')}
                    className={`px-2 py-1.5 rounded-[var(--r-inset)] border text-xs font-medium transition-colors ${
                      matter.status === 'done'
                        ? 'bg-[var(--status-online-bg)] border-[var(--status-ok)]/35 text-[var(--status-ok)]'
                        : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
                    }`}
                  >
                    办完
                  </button>
                </div>
                <div className="flex items-center justify-between gap-2 pt-1 flex-wrap">
                  <button
                    type="button"
                    data-testid="matter-status-dropped"
                    disabled={Boolean(matterBusy) || matter.status === 'dropped'}
                    onClick={() => void changeStatus('dropped', '单事页放下')}
                    className="text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:underline disabled:opacity-45"
                  >
                    放下此事
                  </button>
                  {matter.last_auto_op_id ? (
                    <button
                      type="button"
                      data-testid="matter-detail-undo-auto"
                      disabled={Boolean(matterBusy)}
                      onClick={() => void undoAutoTidy()}
                      className="text-xs text-[var(--accent)] hover:underline disabled:opacity-45"
                    >
                      撤销自动整理
                    </button>
                  ) : null}
                </div>
                {matter.status === 'paused' ? (
                  <p className="text-xs text-[var(--ink-tertiary)] leading-relaxed">
                    已暂停日常催促与整理提醒，想继续时随时切回「进行中」。
                  </p>
                ) : null}
              </div>

              {data?.children && data.children.length > 0 ? (
                <div className="pt-3 border-t border-[var(--border-subtle)] flex flex-col gap-1.5">
                  <div className="text-xs font-medium text-[var(--ink-tertiary)]">
                    分支子事项（{data.children.length}）
                  </div>
                  <div className="flex flex-col gap-1">
                    {data.children.map((child) => (
                      <button
                        key={child.id}
                        type="button"
                        onClick={() => onOpenMatter(String(child.id))}
                        className="w-full text-left px-2.5 py-1.5 rounded-[var(--r-inset)] hover:bg-[var(--bg-subtle)] flex items-center justify-between gap-2 text-xs text-[var(--ink-primary)] transition-colors"
                      >
                        <span className="truncate">{child.title || `事项 #${child.id}`}</span>
                        <span className="text-xs text-[var(--ink-tertiary)] shrink-0">
                          {matterStatusMeta(child.status).label}
                        </span>
                      </button>
                    ))}
                  </div>
                </div>
              ) : null}
            </div>

            {/* 2. Pin 2 PD-03: 事 + 心双维度复盘 (Restrained Dual-Dimension Reflection) */}
            <div data-testid="matter-dual-reflection" className="ut-card p-4 flex flex-col gap-2.5">
              <div className="flex items-center justify-between gap-2">
                <span className="text-xs font-semibold text-[var(--ink-primary)]">事 + 心双维度复盘</span>
                <button
                  type="button"
                  onClick={openOrStartReflectionThread}
                  className="text-xs text-[var(--accent)] hover:underline shrink-0"
                >
                  进对话深聊
                </button>
              </div>
              <p className="text-xs text-[var(--ink-tertiary)] leading-relaxed">
                办事也是看见自己的窗口：做到这里，事上卡在哪，心上起了什么念头？
              </p>

              <div className="flex flex-col gap-2">
                <input
                  type="text"
                  data-testid="matter-reflect-work-input"
                  value={matterCue}
                  onChange={(e) => setMatterCue(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) void submitReflection()
                  }}
                  placeholder="事上：卡在哪或推进到哪一步…"
                  className="w-full px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none focus:border-[var(--accent)]"
                />
                <input
                  type="text"
                  data-testid="matter-reflect-mind-input"
                  value={mindCue}
                  onChange={(e) => setMindCue(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) void submitReflection()
                  }}
                  placeholder="心上：起了什么念头、急着或放不下什么…"
                  className="w-full px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none focus:border-[var(--accent)]"
                />
              </div>

              <div className="flex items-center justify-between gap-2">
                <span className="text-xs text-[var(--accent)] min-h-[16px]">
                  {reflectSavedHint ?? ''}
                </span>
                <button
                  type="button"
                  data-testid="matter-reflect-submit"
                  disabled={Boolean(noteBusy) || (!matterCue.trim() && !mindCue.trim())}
                  onClick={() => void submitReflection()}
                  className="ut-btn-sec px-2.5 py-1 text-xs font-medium disabled:opacity-45"
                >
                  {noteBusy ? '记录中…' : '记入时间线'}
                </button>
              </div>
              <RefusalBanner op={noteRefusal} />

              {recentReflections.length > 0 ? (
                <div className="pt-2 border-t border-[var(--border-subtle)] flex flex-col gap-1.5">
                  {recentReflections.map((item) => (
                    <div
                      key={item.key}
                      className="px-2.5 py-1.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/65 text-xs text-[var(--ink-secondary)] leading-relaxed whitespace-pre-wrap break-words"
                    >
                      <div>{item.text}</div>
                      <div className="text-xs text-[var(--ink-tertiary)] ut-num mt-0.5">{fmtTime(item.ts)}</div>
                    </div>
                  ))}
                </div>
              ) : null}
            </div>

            {/* 3. Pending Approvals scoped to this Matter */}
            <div data-testid="matter-pending-approvals" className="ut-card p-4 flex flex-col gap-2.5">
              <div className="text-xs font-semibold text-[var(--ink-primary)]">
                本事项待审批{pendingApprovals.length > 0 ? `（${pendingApprovals.length}）` : ''}
              </div>
              {pendingApprovals.length === 0 ? (
                <div className="text-xs text-[var(--ink-tertiary)]">当前无待点头的审批</div>
              ) : (
                <div className="flex flex-col gap-2.5">
                  {pendingApprovals.map((a) => (
                    <ApprovalCard
                      key={a.id}
                      approval={a}
                      compact
                      onInspect={() => onSelect({ kind: 'approval', id: a.id })}
                    />
                  ))}
                </div>
              )}
            </div>

            {/* 4. KB Project Binding */}
            <div data-testid="matter-rail-kb" className="ut-card p-4 flex flex-col gap-2">
              <div className="text-xs font-semibold text-[var(--ink-primary)]">关联知识库项目</div>
              <KbBindingBar matterId={String(matter.id)} bindings={kbBindings} onChanged={handleRefreshAll} />
            </div>

            {/* 5. Recent Undoable Matter Ops (quietly omitted when empty) */}
            {undoableOps.length > 0 ? (
              <div className="ut-card p-4 flex flex-col gap-2">
                <div className="text-xs font-medium text-[var(--ink-tertiary)]">最近整理（可撤销）</div>
                <div className="flex flex-col gap-1.5">
                  {undoableOps.map((op) => (
                    <div
                      key={op.id}
                      className="flex items-center justify-between gap-2 px-2.5 py-1.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)] text-xs"
                    >
                      <span className="truncate text-[var(--ink-secondary)]">{op.summary || opKind(op.kind)}</span>
                      <button
                        type="button"
                        onClick={() => void w5.undoMatterOp(op.id).then(() => handleRefreshAll())}
                        className="text-xs text-[var(--accent)] hover:underline shrink-0"
                      >
                        撤销
                      </button>
                    </div>
                  ))}
                </div>
              </div>
            ) : null}
          </aside>
        </div>
      </div>

      <MatterClosureDrawer
        open={closureOpen}
        matter={matter}
        childMatterIds={childIds}
        events={mergedEvents}
        recentNotes={recentReflections}
        onClose={() => setClosureOpen(false)}
        onCompleted={() => {
          setClosureOpen(false)
          handleRefreshAll()
        }}
        onSelectReading={(readingId) => {
          setClosureOpen(false)
          onSelect({ kind: 'reading', id: readingId })
        }}
      />
    </div>
  )
}
