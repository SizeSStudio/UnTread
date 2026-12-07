import { useVirtualizer } from '@tanstack/react-virtual'
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { useStickToBottom } from 'use-stick-to-bottom'
import type { Approval, Input, Item, Reading, Run, Task, Thread } from '../../../../../protocol/api/entities.ts'
import type { PlanStep } from '../../../../../protocol/plan.ts'
import type { Live, Rec, TimelineRow } from '../../../../shared/src/store/store.ts'
import { lensMethodName, lensName } from '../../../../shared/src/w5/labels.ts'
import { conn } from '../../conn/client.ts'
import { ApprovalCard } from '../../components/ApprovalCard.tsx'
import { TaskStatusCapsule } from '../../components/TaskStatusCapsule.tsx'
import { TaskStepsCard } from '../../components/TaskStepsCard.tsx'
import { QuoteSelectionOverlay } from '../../components/chat/QuoteSelectionOverlay.tsx'
import { ToolActionsGroup } from '../../components/chat/ToolActionsGroup.tsx'
import { fmtBytes } from '../../components/chat/attachments.ts'
import { InlineReadingCard } from '../../components/lens/InlineReadingCard.tsx'
import { ShareLensCardModal } from '../../components/lens/ShareLensCardModal.tsx'
import { extractReadingIdsFromToolItems, formatThinkingElapsed } from '../../lib/chat-ergonomics.ts'
import {
  TIMELINE_INITIAL_RECT,
  TIMELINE_STICK_OPTIONS,
  computePrependScrollTop,
  effectiveTimelineOverscan,
  estimateSegmentHeight,
  findPrependAnchor,
  segmentKey,
  shouldAdjustScrollForSizeChange,
} from '../../lib/chat-timeline.ts'
import { BrandMark, Icon } from '../../lib/icons.tsx'
import { capsuleStage, displayExecutorHost, isLocalOnlyNodes } from '../../lib/task-capsule.ts'
import { buildTimelineSegments, type ChatTimelineSegment } from '../../lib/task-steps.ts'
import {
  isSafeLightboxSrc,
  scrollToBottomPillMeta,
  selectAssistantLiveStreams,
  type FailedSendItem,
  type InspectorSelection,
  type SettingsPane,
} from '../../lib/workbench.ts'
import { AssistantMessage, CopyButton, HtmlArtifactBar, LiveStreamBubble, UserMessage } from './ChatMessageItems.tsx'

const STARTERS = [
  '帮我整理今天最要紧的待办和等你点头的事项',
  '把这周我关心的几件事串成一条主线看看',
  '看看最近我身上反复出现的习气或耗神点',
]

export type ChatTimelineProps = {
  thread: Thread | undefined
  /** Active background task when viewing a task thread full-canvas (PD-08 M2). */
  activeTask?: Task
  /** Whether the initial bootstrap snapshot has loaded (prevents starter clicks from creating stray threads). */
  storeLoaded?: boolean
  taskSteps?: readonly PlanStep[]
  rows: TimelineRow[]
  live: Live[]
  nodes: Rec<'node'>[]
  activeRun: Run | undefined
  latestFailedRun: Run | undefined
  lastOwnerText: string | null
  nextBefore: string | null | undefined
  paging: boolean
  /** no longer read: the bottom padding follows the composer's measured height, queue included */
  queuedCount?: number
  /** Monotonically incremented by ChatView when user sends a new message so viewport sticks back to bottom. */
  scrollToBottomSeq?: number
  missingModels: boolean
  missingProfile: boolean
  failedSends?: readonly FailedSendItem[]
  onRetryFailedSend?: (item: FailedSendItem) => void
  onEditFailedSend?: (item: FailedSendItem) => void
  onDiscardFailedSend?: (id: string) => void
  onQuoteText?: (selectedText: string) => void
  onPrefillPrompt?: (text: string) => void
  onPreviewImage?: (img: { src: string; filename: string }) => void
  onInspectReading?: (readingId: string) => void
  onOpenTaskThread?: (taskId: string, threadId: string | null) => void
  onLoadOlder: () => void
  onSend: (text: string) => void
  onSelect: (sel: InspectorSelection) => void
  onOpenSettings: (pane: SettingsPane) => void
}

type PrevViewportSnapshot = {
  keys: string[]
  /** Absolute Y position relative to scroll container top (listOffsetTop + itemStartInList) for visible & leading keys. */
  absTopByKey: Map<string, number>
  visibleAnchorKey: string | null
  /** Real viewport-relative top (anchorRect.top - scrollRect.top) captured before prepend for exact post-measure alignment. */
  visibleAnchorRelTop: number | null
}

function measureBorderBoxHeight(el: HTMLDivElement, entry: ResizeObserverEntry | undefined): number {
  const box = entry?.borderBoxSize?.[0]
  if (box) return Math.ceil(box.blockSize)
  return Math.ceil(el.getBoundingClientRect().height)
}

export function ChatTimeline(props: ChatTimelineProps) {
  // Keying the scrollable viewport on thread?.id (or task id) resets both useStickToBottom (fresh initial:'instant'
  // bottom lock with cleared escape state) and useVirtualizer (clean per-thread size cache) on switch.
  const viewKey = props.thread?.id ?? (props.activeTask ? `task:${props.activeTask.id}` : '__none__')
  return <ChatTimelineViewport key={viewKey} {...props} />
}

function ChatTimelineViewport({
  thread,
  activeTask,
  storeLoaded = true,
  taskSteps,
  rows,
  live,
  nodes,
  activeRun,
  latestFailedRun,
  lastOwnerText,
  nextBefore,
  paging,
  scrollToBottomSeq = 0,
  missingModels,
  missingProfile,
  failedSends = [],
  onRetryFailedSend,
  onEditFailedSend,
  onDiscardFailedSend,
  onQuoteText,
  onPrefillPrompt,
  onPreviewImage,
  onInspectReading,
  onOpenTaskThread,
  onLoadOlder,
  onSend,
  onSelect,
  onOpenSettings,
}: ChatTimelineProps) {
  const [shareReading, setShareReading] = useState<Reading | null>(null)
  const localOnly = useMemo(() => isLocalOnlyNodes(nodes.map((n) => n.data)), [nodes])
  const assistantLive = useMemo(() => selectAssistantLiveStreams(live), [live])

  // Track live ticking seconds while the model is thinking before the first stream token arrives.
  const isThinking = Boolean(activeRun && assistantLive.length === 0)
  const thinkingFallbackRef = useRef<{ runId: string | null; ts: number }>({ runId: null, ts: Date.now() })
  if (activeRun && thinkingFallbackRef.current.runId !== activeRun.id) {
    thinkingFallbackRef.current = { runId: activeRun.id, ts: Date.now() }
  }
  const [thinkingNowMs, setThinkingNowMs] = useState(() => Date.now())
  useEffect(() => {
    if (!isThinking) return
    setThinkingNowMs(Date.now())
    const timer = window.setInterval(() => setThinkingNowMs(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [isThinking, activeRun?.id])
  const thinkingTiming = useMemo(
    () => (isThinking ? formatThinkingElapsed(activeRun, thinkingFallbackRef.current.ts, thinkingNowMs) : null),
    [isThinking, activeRun, thinkingNowMs],
  )

  // Group consecutive tool items into ToolActionsGroup, consecutive tasks into a compact batch,
  // and hoist each run's live plan checklist cleanly above its WorkLog without splitting tool groups.
  const segments = useMemo(() => buildTimelineSegments(rows), [rows])
  const segmentKeys = useMemo(() => segments.map(segmentKey), [segments])
  const hasTimelinePlan = useMemo(() => segments.some((s) => s.kind === 'plan'), [segments])

  // Streaming sticky-bottom management via use-stick-to-bottom (replaces hand-rolled scroll polling).
  const {
    scrollRef,
    contentRef,
    scrollToBottom,
    stopScroll,
    isAtBottom,
    escapedFromLock,
  } = useStickToBottom(TIMELINE_STICK_OPTIONS)

  const timelineContainerRef = useRef<HTMLDivElement | null>(null)
  const bindScrollRef = useCallback(
    (node: HTMLDivElement | null) => {
      timelineContainerRef.current = node
      scrollRef(node)
    },
    [scrollRef],
  )
  const bindContentRef = useCallback(
    (node: HTMLDivElement | null) => {
      contentRef(node)
    },
    [contentRef],
  )

  const stickingRef = useRef(true)
  stickingRef.current = isAtBottom && !escapedFromLock

  const listRef = useRef<HTMLDivElement | null>(null)
  const [scrollMargin, setScrollMargin] = useState(0)

  const virtualizer = useVirtualizer({
    count: segments.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: (index) => {
      const seg = segments[index]
      return seg ? estimateSegmentHeight(seg) : 88
    },
    getItemKey: (index) => segmentKeys[index] ?? index,
    measureElement: measureBorderBoxHeight,
    overscan: effectiveTimelineOverscan(segments.length),
    scrollMargin,
    initialRect: TIMELINE_INITIAL_RECT,
    // Defer ResizeObserver batches to rAF so virtual item height updates never collide in the same
    // layout tick with use-stick-to-bottom's outer contentRef ResizeObserver (0 ResizeObserver loop errors).
    useAnimationFrameWithResizeObserver: true,
    enabled: segments.length > 0,
  })

  virtualizer.shouldAdjustScrollPositionOnItemSizeChange = (item, _delta, instance) => {
    const scrollOffset = instance.scrollOffset ?? 0
    const isFirstMeasure = !instance.itemSizeCache.has(item.key)
    return shouldAdjustScrollForSizeChange({
      isStickingToBottom: stickingRef.current,
      isFirstMeasure,
      itemStart: item.start,
      itemEnd: item.end,
      scrollOffset,
      scrollDirection: instance.scrollDirection,
    })
  }

  const virtualItems = virtualizer.getVirtualItems()
  const totalSize = virtualizer.getTotalSize()

  // Snapshot visible & leading item coordinates so older-page prepends keep the reading anchor still.
  const prevSnapshotRef = useRef<PrevViewportSnapshot>({
    keys: [],
    absTopByKey: new Map(),
    visibleAnchorKey: null,
    visibleAnchorRelTop: null,
  })
  const pendingLoadOlderRef = useRef(false)
  const anchorSettleRafRef = useRef<number | null>(null)

  useEffect(() => {
    return () => {
      if (anchorSettleRafRef.current !== null) {
        window.cancelAnimationFrame(anchorSettleRafRef.current)
        anchorSettleRafRef.current = null
      }
    }
  }, [])

  // Keep scrollMargin synced with the real offsetTop of the virtual list (e.g. when "load older" button toggles).
  useLayoutEffect(() => {
    const nextMargin = listRef.current?.offsetTop ?? 0
    if (nextMargin !== scrollMargin) {
      setScrollMargin(nextMargin)
    }
  }, [nextBefore, segments.length, scrollMargin])

  // Preserve scroll anchor on older-page prepends and jump straight to bottom on first hydration.
  useLayoutEffect(() => {
    const scrollEl = scrollRef.current
    const prev = prevSnapshotRef.current
    const currentListTop = listRef.current?.offsetTop ?? scrollMargin

    if (scrollEl && segments.length > 0) {
      if (prev.keys.length === 0) {
        // First hydration on an already-mounted thread (e.g. rows arriving right after thread metadata).
        if (stickingRef.current && !pendingLoadOlderRef.current) {
          void scrollToBottom('instant')
        }
      } else {
        const anchor = findPrependAnchor(prev.keys, segmentKeys, prev.visibleAnchorKey)
        if (anchor) {
          stickingRef.current = false
          stopScroll()
          const nextMeasurement = virtualizer.measurementsCache[anchor.nextIndex]
          const nextAnchorAbsTop = nextMeasurement
            ? currentListTop + (nextMeasurement.start - virtualizer.options.scrollMargin)
            : null
          const prevAnchorAbsTop = prev.absTopByKey.get(anchor.anchorKey) ?? null
          let fallbackInsertedHeight = 0
          for (let i = 0; i < anchor.prependedCount; i++) {
            const seg = segments[i]
            if (seg) fallbackInsertedHeight += estimateSegmentHeight(seg)
          }
          const nextScrollTop = computePrependScrollTop({
            prevScrollTop: scrollEl.scrollTop,
            prevAnchorStart: prevAnchorAbsTop,
            nextAnchorStart: nextAnchorAbsTop,
            fallbackInsertedHeight,
          })
          if (Math.abs(nextScrollTop - scrollEl.scrollTop) >= 1) {
            scrollEl.scrollTop = nextScrollTop
          }

          // Re-align once newly mounted items above the anchor finish their first ResizeObserver measurement pass.
          const targetRelTop =
            anchor.anchorKey === prev.visibleAnchorKey ? prev.visibleAnchorRelTop : null
          if (targetRelTop !== null) {
            if (anchorSettleRafRef.current !== null) {
              window.cancelAnimationFrame(anchorSettleRafRef.current)
            }
            const anchorKey = anchor.anchorKey
            let cancelled = false
            const cancelOnUserWheel = () => {
              cancelled = true
            }
            scrollEl.addEventListener('wheel', cancelOnUserWheel, { passive: true, once: true })
            let framesLeft = 3
            const settle = () => {
              anchorSettleRafRef.current = null
              if (cancelled || !scrollRef.current || !listRef.current) {
                scrollEl.removeEventListener('wheel', cancelOnUserWheel)
                return
              }
              const children = listRef.current.children
              let anchorNode: HTMLElement | null = null
              for (let i = 0; i < children.length; i++) {
                const el = children[i] as HTMLElement
                if (el.dataset.segmentKey === anchorKey) {
                  anchorNode = el
                  break
                }
              }
              if (anchorNode) {
                const curRelTop =
                  anchorNode.getBoundingClientRect().top - scrollRef.current.getBoundingClientRect().top
                const residual = curRelTop - targetRelTop
                if (Math.abs(residual) >= 1) {
                  scrollRef.current.scrollTop = Math.max(0, scrollRef.current.scrollTop + residual)
                }
              }
              framesLeft -= 1
              if (framesLeft > 0) {
                anchorSettleRafRef.current = window.requestAnimationFrame(settle)
              } else {
                scrollEl.removeEventListener('wheel', cancelOnUserWheel)
              }
            }
            anchorSettleRafRef.current = window.requestAnimationFrame(settle)
          }
        }
      }
      pendingLoadOlderRef.current = false
    }
  }, [segmentKeys, segments, scrollMargin, scrollRef, scrollToBottom, stopScroll, virtualizer])

  // Refresh the lightweight anchor snapshot after layout & virtualizer updates.
  useLayoutEffect(() => {
    const scrollEl = scrollRef.current
    const listTop = listRef.current?.offsetTop ?? scrollMargin
    const margin = virtualizer.options.scrollMargin
    const absTopByKey = new Map<string, number>()

    const leadCount = Math.min(5, segmentKeys.length)
    for (let i = 0; i < leadCount; i++) {
      const m = virtualizer.measurementsCache[i]
      const k = segmentKeys[i]
      if (m && k) absTopByKey.set(k, listTop + (m.start - margin))
    }

    let visibleAnchorKey: string | null = null
    const scrollTop = scrollEl?.scrollTop ?? 0
    for (const vi of virtualItems) {
      const key = String(vi.key)
      absTopByKey.set(key, listTop + (vi.start - margin))
      if (visibleAnchorKey === null && vi.end > scrollTop) {
        visibleAnchorKey = key
      }
    }

    let visibleAnchorRelTop: number | null = null
    if (visibleAnchorKey && scrollEl && listRef.current) {
      const scrollRectTop = scrollEl.getBoundingClientRect().top
      const children = listRef.current.children
      for (let i = 0; i < children.length; i++) {
        const el = children[i] as HTMLElement
        if (el.dataset.segmentKey === visibleAnchorKey) {
          visibleAnchorRelTop = el.getBoundingClientRect().top - scrollRectTop
          break
        }
      }
    }

    prevSnapshotRef.current = {
      keys: segmentKeys,
      absTopByKey,
      visibleAnchorKey,
      visibleAnchorRelTop,
    }
  })

  // Jump cleanly to bottom whenever the user sends a new message from anywhere in history.
  const lastScrollSeqRef = useRef(scrollToBottomSeq)
  useEffect(() => {
    if (scrollToBottomSeq === lastScrollSeqRef.current) return
    lastScrollSeqRef.current = scrollToBottomSeq
    void scrollToBottom({ animation: 'instant', duration: 120 })
  }, [scrollToBottomSeq, scrollToBottom])

  const handleLoadOlder = () => {
    pendingLoadOlderRef.current = true
    stickingRef.current = false
    stopScroll()
    onLoadOlder()
  }

  // Track newly appended tail messages while detached from bottom so the pill can show 「有新消息」.
  const tailRowId = rows.length > 0 ? rows[rows.length - 1]!.id : null
  const lastTailRowIdRef = useRef<string | null>(tailRowId)
  const [unreadBelowCount, setUnreadBelowCount] = useState(0)
  useEffect(() => {
    if (isAtBottom) {
      lastTailRowIdRef.current = tailRowId
      if (unreadBelowCount !== 0) setUnreadBelowCount(0)
      return
    }
    if (tailRowId && tailRowId !== lastTailRowIdRef.current) {
      if (lastTailRowIdRef.current !== null) {
        setUnreadBelowCount((n) => n + 1)
      }
      lastTailRowIdRef.current = tailRowId
    }
  }, [isAtBottom, tailRowId, unreadBelowCount])

  // The composer floats over the timeline and publishes its height as --composer-h (ChatComposer); 10rem is the
  // one-line composer, used until it has measured itself.
  const bottomPadStyle = { paddingBottom: 'max(10rem, calc(var(--composer-h, 0px) + 1rem))' }
  const scrollPillStyle = { bottom: 'calc(var(--composer-h, 9rem) + 0.5rem)' }
  const isEmpty = rows.length === 0 && assistantLive.length === 0 && failedSends.length === 0
  const isStreaming = Boolean(activeRun || assistantLive.length > 0)
  const scrollPill = scrollToBottomPillMeta({ isStreaming, unreadCount: unreadBelowCount })

  const renderSegment = (seg: ChatTimelineSegment) => {
    if (seg.kind === 'plan') {
      return (
        <TaskStepsCard
          steps={seg.steps}
          variant="inline"
          testId={`chat-plan-steps-${seg.item.run_id}`}
        />
      )
    }
    if (seg.kind === 'tools') {
      const readingIds = extractReadingIdsFromToolItems(seg.items)
      return (
        <div>
          <ToolActionsGroup
            items={seg.items}
            onExpandItem={(it, open) => {
              if (open) void conn.expand(it.id)
              else void conn.collapse(it.id)
            }}
          />
          {seg.items.map((it) => (
            <HtmlArtifactBar key={`html-${it.id}`} item={it} />
          ))}
          {readingIds.map((rid) => (
            <InlineReadingCard
              key={`reading-${rid}`}
              readingId={rid}
              onInspectReading={onInspectReading ?? ((id) => onSelect({ kind: 'reading', id }))}
              onShareReading={setShareReading}
            />
          ))}
        </div>
      )
    }
    if (seg.kind === 'tasks') {
      const renderCapsule = (r: TimelineRow, compact: boolean) => {
        const t = r.rec.data as Task
        const rawNodeName = t.node ? nodes.find((n) => n.data.id === t.node)?.data.name ?? t.node : undefined
        const hostLabel = displayExecutorHost(t.node, rawNodeName, localOnly)
        return (
          <TaskStatusCapsule
            key={`tk-${r.id}`}
            task={t}
            variant="inline"
            compact={compact}
            nodeName={hostLabel ?? undefined}
            onInspect={() => {
              if (onOpenTaskThread) onOpenTaskThread(t.id, null)
              else onSelect({ kind: 'task', id: t.id })
            }}
          />
        )
      }
      if (seg.rows.length === 1) {
        return renderCapsule(seg.rows[0]!, false)
      }
      let runningCount = 0
      let waitingCount = 0
      let doneCount = 0
      for (const r of seg.rows) {
        const st = capsuleStage(r.rec.data as Task).stage
        if (st === 'running') runningCount++
        else if (st === 'waiting_you') waitingCount++
        else if (st === 'done') doneCount++
      }
      return (
        <div data-testid="chat-task-batch" className="my-2 flex flex-col gap-1.5">
          <div className="flex items-center gap-2 px-1 text-xs text-[var(--ink-tertiary)]">
            <Icon name="tasks" size={12} className="text-[var(--accent)] shrink-0" />
            <span>后台并行 · {seg.rows.length} 项任务</span>
            {runningCount > 0 ? <span className="text-[var(--accent)] ut-num">{runningCount} 运行中</span> : null}
            {waitingCount > 0 ? <span className="text-[var(--status-warn)] ut-num">{waitingCount} 等你点头</span> : null}
            {doneCount > 0 ? <span className="text-[var(--status-ok)] ut-num">{doneCount} 已完成</span> : null}
          </div>
          {seg.rows.map((r) => renderCapsule(r, true))}
        </div>
      )
    }
    const row = seg.row
    if (row.entity === 'input') {
      return <UserMessage input={row.rec.data as Input} onSelect={onSelect} />
    }
    if (row.entity === 'item') {
      const it = row.rec.data as Item
      if (it.kind === 'notice') {
        const body = (it.body as {
          text?: string
          approved_text?: string
          diff_ref?: string
          stat?: { files?: Array<{ path?: string; added?: number; removed?: number }>; added?: number; removed?: number } | null
        } | null) ?? null
        if (it.name === 'diff' && body?.diff_ref) {
          const statFiles = Array.isArray(body.stat?.files) ? body.stat.files : []
          const added = typeof body.stat?.added === 'number' ? body.stat.added : null
          const removed = typeof body.stat?.removed === 'number' ? body.stat.removed : null
          return (
            <div
              data-testid={`timeline-diff-notice-${it.id}`}
              className="my-2 px-3.5 py-2.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs flex items-center justify-between gap-3"
            >
              <div className="flex items-center gap-2 min-w-0">
                <Icon name="git" size={14} className="text-[var(--accent)] shrink-0" />
                <span className="font-medium text-[var(--ink-primary)] shrink-0">代码改动</span>
                {statFiles.length > 0 ? (
                  <span className="text-[var(--ink-secondary)] truncate font-mono">
                    {statFiles.length} 个文件
                    {statFiles[0]?.path ? ` · ${statFiles[0].path.split('/').pop()}` : ''}
                  </span>
                ) : null}
                {added !== null || removed !== null ? (
                  <span className="font-mono ut-num shrink-0 flex items-center gap-1">
                    {added !== null ? <span className="text-[var(--status-ok)]">+{added}</span> : null}
                    {removed !== null ? <span className="text-[var(--status-danger)]">-{removed}</span> : null}
                  </span>
                ) : null}
              </div>
              <button
                type="button"
                onClick={() =>
                  onSelect({
                    kind: 'artifact',
                    id: `item-diff:${it.id}`,
                    name: `代码改动 · ${String(it.id).slice(-6)}.diff`,
                    mime: 'text/x-diff',
                    blobRef: body.diff_ref,
                    contentKind: 'diff',
                  })
                }
                className="inline-flex items-center gap-1 text-xs font-medium text-[var(--accent)] hover:underline shrink-0"
              >
                <span>查看 Diff</span>
                <Icon name="arrowRight" size={12} />
              </button>
            </div>
          )
        }
        const txt = body?.text ?? ''
        const approvedText = typeof body?.approved_text === 'string' ? body.approved_text : ''
        const isDeliveryFail = it.name === 'approval_delivery_failed'
        const isRunErr = !isDeliveryFail && (it.status === 'error' || it.name === 'run_error')
        const isErr = isDeliveryFail || isRunErr
        if (!txt.trim() && !isErr) return null
        return (
          <div
            data-testid={isDeliveryFail ? 'delivery-failed-notice' : isRunErr ? 'run-error-notice' : undefined}
            className={`my-2 px-3.5 py-2.5 rounded-[var(--r-inset)] text-xs leading-relaxed flex items-start justify-between gap-3 ${
              isErr
                ? 'bg-[var(--status-danger-bg)] border border-[var(--status-danger)]/25 text-[var(--status-danger)]'
                : 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)]'
            }`}
          >
            <span className={`min-w-0 flex-1 break-words ${isDeliveryFail ? 'whitespace-pre-wrap select-text' : ''}`}>
              {txt}
            </span>
            {isDeliveryFail && approvedText ? (
              <CopyButton text={approvedText} label="复制原文" />
            ) : isRunErr && lastOwnerText ? (
              <button
                type="button"
                data-testid="retry-failed-run"
                onClick={() => onSend(lastOwnerText)}
                className="ut-btn-sec px-2.5 py-1 text-xs shrink-0 text-[var(--ink-primary)]"
              >
                重试
              </button>
            ) : null}
          </div>
        )
      }
      return <AssistantMessage item={it} onSendPrompt={onPrefillPrompt} onSelect={onSelect} />
    }
    if (row.entity === 'approval') {
      const a = row.rec.data as Approval
      return (
        <div className="my-2.5">
          <ApprovalCard
            approval={a}
            compact
            onInspect={() => onSelect({ kind: 'approval', id: a.id })}
          />
        </div>
      )
    }
    return null
  }

  return (
    <>
      <div
        ref={bindScrollRef}
        data-testid="chat-timeline-scroll"
        onClick={(e) => {
          if (!onPreviewImage) return
          if (e.target instanceof HTMLImageElement && isSafeLightboxSrc(e.target.src)) {
            onPreviewImage({ src: e.target.src, filename: e.target.alt || '图片' })
          }
        }}
        className="relative flex-1 overflow-y-auto px-5"
      >
        {/* Keep vertical padding inside a child of contentRef so composer-height padding changes
            update contentRef's contentRect.height and notify use-stick-to-bottom's ResizeObserver. */}
        <div ref={bindContentRef} className="mx-auto w-full max-w-[780px]">
          <div className="flex flex-col pt-5" style={bottomPadStyle}>
            {nextBefore ? (
              <div className="flex justify-center mb-4">
                <button
                  type="button"
                  data-testid="load-older-messages"
                  disabled={paging}
                  onClick={handleLoadOlder}
                  className="ut-btn-ghost px-3 py-1 text-xs"
                >
                  {paging ? '加载中…' : '加载更早消息'}
                </button>
              </div>
            ) : null}

            {isEmpty ? (
              activeTask ? (
                <div data-testid="task-canvas-empty" className="py-12 flex flex-col items-center text-center">
                  <div className="w-9 h-9 rounded-[var(--r-card)] bg-[var(--bg-subtle)] border border-[var(--border-subtle)] text-[var(--accent)] flex items-center justify-center">
                    <Icon name="tasks" size={17} />
                  </div>
                  <h2 className="mt-3 text-base font-semibold text-[var(--ink-primary)] max-w-[520px] break-words">
                    {activeTask.goal}
                  </h2>
                  <p className="mt-1.5 text-xs text-[var(--ink-secondary)] max-w-[440px] leading-relaxed">
                    {activeTask.status === 'running'
                      ? '后台 Agent 正在推进，执行步骤与消息会实时出现在这里；你可以直接在底部输入框插话补充要求。'
                      : activeTask.status === 'done'
                        ? '这项后台任务已结束。如需接着这个会话继续修改，可在底部输入框发一句。'
                        : activeTask.status === 'failed'
                          ? activeTask.error || '后台任务执行失败，可在底部输入框发一句重试或调整方向。'
                          : '后台任务已排入队列，执行日志与产出将实时回传到这里。'}
                  </p>
                </div>
              ) : (
                <div className="py-16 flex flex-col items-center text-center">
                  <BrandMark size={38} />
                  <h2 className="mt-4 text-h2 font-semibold tracking-tight text-[var(--ink-primary)]">
                    {thread?.title || '开始一段清净的对话'}
                  </h2>
                  <p className="mt-1.5 text-xs text-[var(--ink-secondary)] max-w-[420px] leading-relaxed">
                    {storeLoaded
                      ? (
                        <>
                          直接聊当下要办的事、让它把重活派给后台执行、或者回看这一段日子的脉络。输入 <code className="font-mono">/</code> 可呼出斜杠命令。
                        </>
                      )
                      : '正在同步对话与历史记录…'}
                  </p>
                  <div className="mt-6 flex flex-wrap justify-center gap-2 max-w-[620px]">
                    {STARTERS.map((s) => (
                      <button
                        key={s}
                        type="button"
                        disabled={!storeLoaded}
                        onClick={() => {
                          if (!storeLoaded) return
                          onSend(s)
                        }}
                        className="ut-card ut-card-hover px-3.5 py-2 text-xs text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] text-left disabled:opacity-50 disabled:cursor-wait"
                      >
                        {s}
                      </button>
                    ))}
                  </div>
                  {missingModels || missingProfile ? (
                    <button
                      type="button"
                      data-testid="empty-init-shortcut"
                      onClick={() => onOpenSettings(missingModels ? 'models' : 'profile')}
                      className="mt-5 text-xs text-[var(--accent)] hover:underline underline-offset-4 inline-flex items-center gap-1"
                    >
                      <span>{missingModels ? '先完成对话引擎与模型配置' : '补全个人资料与称呼'}</span>
                      <Icon name="chevron" size={12} />
                    </button>
                  ) : null}
                </div>
              )
            ) : segments.length > 0 ? (
              <div
                ref={listRef}
                data-testid="chat-virtual-list"
                data-total-count={segments.length}
                data-rendered-count={virtualItems.length}
                className="relative w-full"
                style={{ height: `${totalSize}px` }}
              >
                {virtualItems.map((virtualRow) => {
                  const seg = segments[virtualRow.index]
                  if (!seg) return null
                  return (
                    <div
                      key={virtualRow.key}
                      data-index={virtualRow.index}
                      data-segment-key={String(virtualRow.key)}
                      ref={virtualizer.measureElement}
                      className="absolute top-0 left-0 w-full flex flex-col"
                      style={{
                        transform: `translateY(${virtualRow.start - virtualizer.options.scrollMargin}px)`,
                      }}
                    >
                      {renderSegment(seg)}
                    </div>
                  )
                })}
              </div>
            ) : null}

            {/* Inline failed optimistic message recovery: 重试 | 放回编辑 | 丢弃 */}
            {failedSends.map((item) => (
              <div
                key={item.id}
                data-testid={`failed-send-${item.id}`}
                className="flex flex-col items-end mt-2 mb-3"
              >
                {item.attachments && item.attachments.length > 0 ? (
                  <div
                    data-testid={`failed-send-attachments-${item.id}`}
                    className="mb-1.5 flex flex-wrap justify-end gap-1.5 max-w-[78%]"
                  >
                    {item.attachments.map((att) => (
                      <span
                        key={att.id}
                        className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-[var(--r-inset)] border border-[var(--status-danger)]/30 bg-[var(--bg-surface)] text-xs text-[var(--ink-secondary)] opacity-90"
                      >
                        <Icon
                          name={att.mime.startsWith('image/') ? 'image' : 'file'}
                          size={12}
                          className="text-[var(--accent)] shrink-0"
                        />
                        <span className="truncate max-w-[180px] text-[var(--ink-primary)]">{att.name}</span>
                        <span className="text-xs text-[var(--ink-tertiary)] ut-num shrink-0">{fmtBytes(att.size)}</span>
                      </span>
                    ))}
                  </div>
                ) : null}
                <div
                  style={{
                    background: 'var(--user-bubble-bg)',
                    color: 'var(--user-bubble-ink)',
                  }}
                  className="max-w-[78%] min-w-0 px-4 py-2.5 rounded-[18px] rounded-br-md border border-[var(--status-danger)]/45 text-chat leading-[1.6] whitespace-pre-wrap break-words select-text opacity-85"
                >
                  {item.text}
                </div>
                <div
                  role="alert"
                  data-testid={`failed-send-actions-${item.id}`}
                  className="mt-1 flex items-center justify-end flex-wrap gap-2 text-xs"
                >
                  <span className="text-[var(--status-danger)] max-w-[360px] truncate" title={item.error}>
                    发送失败：{item.error}
                  </span>
                  {onRetryFailedSend ? (
                    <button
                      type="button"
                      data-testid={`failed-send-retry-${item.id}`}
                      onClick={() => onRetryFailedSend(item)}
                      className="text-[var(--ink-primary)] underline underline-offset-2 hover:text-[var(--accent)]"
                    >
                      重试
                    </button>
                  ) : null}
                  {onEditFailedSend ? (
                    <button
                      type="button"
                      data-testid={`failed-send-edit-${item.id}`}
                      onClick={() => onEditFailedSend(item)}
                      className="text-[var(--ink-primary)] underline underline-offset-2 hover:text-[var(--accent)]"
                    >
                      放回编辑
                    </button>
                  ) : null}
                  {onDiscardFailedSend ? (
                    <button
                      type="button"
                      data-testid={`failed-send-discard-${item.id}`}
                      onClick={() => onDiscardFailedSend(item.id)}
                      className="text-[var(--ink-tertiary)] underline underline-offset-2 hover:text-[var(--status-danger)]"
                    >
                      丢弃
                    </button>
                  ) : null}
                </div>
              </div>
            ))}

            {!hasTimelinePlan && taskSteps && taskSteps.length > 0 ? (
              <TaskStepsCard
                steps={taskSteps}
                variant="inline"
                testId="thread-task-steps"
              />
            ) : null}

            {assistantLive.map((l) =>
              l.stale ? (
                <div key={`${l.run}:${l.item}`}>
                  {l.text ? <LiveStreamBubble text={l.text} /> : null}
                  <div
                    data-testid="live-stream-stale"
                    className="py-1.5 inline-flex items-center gap-1.5 text-xs text-[var(--ink-tertiary)]"
                  >
                    <span className="inline-block w-1.5 h-1.5 rounded-full bg-[var(--status-warn)] animate-pulse" />
                    <span>正在续接…</span>
                  </div>
                </div>
              ) : (
                <LiveStreamBubble key={`${l.run}:${l.item}`} text={l.text} />
              ),
            )}

            {activeRun && assistantLive.length === 0 ? (
              <div data-testid="run-thinking" className="py-2.5 flex items-center gap-1.5 text-xs text-[var(--ink-tertiary)]">
                <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse shrink-0" />
                <span>正在思考</span>
                {thinkingTiming ? (
                  <span
                    data-testid="run-thinking-elapsed"
                    className={`font-mono ut-num ${thinkingTiming.slow ? 'text-[var(--status-warn)]' : ''}`}
                  >
                    · {thinkingTiming.elapsed}
                  </span>
                ) : null}
                {activeRun.model ? (
                  <span className="font-mono text-xs opacity-70 truncate max-w-[220px]">
                    · {activeRun.model}
                  </span>
                ) : null}
              </div>
            ) : null}

            {latestFailedRun ? (
              <div
                data-testid="run-failed-banner"
                className="my-2.5 p-3.5 rounded-[var(--r-card)] border border-[var(--status-danger)]/30 bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)] flex flex-col gap-2"
              >
                <div className="flex items-start justify-between gap-3">
                  <div className="min-w-0">
                    <div className="font-medium">这一轮回复未能完成</div>
                    <div className="mt-1 font-mono text-xs opacity-90 break-words">
                      {latestFailedRun.error || '主节点运行出错（未返回错误详情）'}
                    </div>
                  </div>
                  <div className="flex items-center gap-1.5 shrink-0">
                    {lastOwnerText ? (
                      <button
                        type="button"
                        data-testid="retry-failed-banner"
                        onClick={() => onSend(lastOwnerText)}
                        className="ut-btn-primary px-2.5 py-1 text-xs font-medium"
                      >
                        重试
                      </button>
                    ) : null}
                    <button
                      type="button"
                      onClick={() => onOpenSettings('models')}
                      className="ut-btn-sec px-2.5 py-1 text-xs text-[var(--ink-primary)]"
                    >
                      检查模型配置
                    </button>
                  </div>
                </div>
                {latestFailedRun.error && /not configured|models\.yaml|endpoint|tier/i.test(latestFailedRun.error) ? (
                  <div className="text-xs text-[var(--ink-secondary)] leading-relaxed">
                    提示：请确认 <code className="font-mono">{latestFailedRun.tier || 'chat'}</code> 档位已绑定有效端点与模型；若主节点版本偏旧，可在「设置 → 设备、节点与配对」一键升级或重启主节点。
                  </div>
                ) : null}
              </div>
            ) : null}
          </div>
        </div>
      </div>

      {/* Floating Quote Selection Overlay */}
      {onQuoteText ? (
        <QuoteSelectionOverlay containerRef={timelineContainerRef} onQuote={onQuoteText} />
      ) : null}

      {/* Floating Scroll-to-Bottom Pill */}
      {!isAtBottom ? (
        <div className="absolute left-1/2 -translate-x-1/2 z-10" style={scrollPillStyle}>
          <button
            type="button"
            data-testid="scroll-to-bottom-pill"
            data-cue={isStreaming ? 'streaming' : unreadBelowCount > 0 ? 'unread' : 'idle'}
            onClick={() => {
              setUnreadBelowCount(0)
              void scrollToBottom('smooth')
            }}
            className={`px-3.5 py-1.5 rounded-full text-xs font-medium backdrop-blur-md border inline-flex items-center gap-1.5 shadow-[var(--shadow-md)] transition-colors cursor-pointer ${
              scrollPill.highlight
                ? 'bg-[var(--bg-elevated)]/95 border-[var(--accent)]/55 text-[var(--accent)] hover:border-[var(--accent)]'
                : 'bg-[var(--bg-elevated)]/95 border-[var(--border-strong)] text-[var(--ink-primary)] hover:border-[var(--accent)]/55'
            }`}
          >
            {isStreaming ? (
              <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse shrink-0" />
            ) : null}
            <Icon name="arrowDown" size={13} />
            <span>{scrollPill.label}</span>
          </button>
        </div>
      ) : null}

      {shareReading ? (() => {
        const latestRevisit = [...shareReading.revisits].reverse().find((rv) => rv.text?.trim())?.text ?? null
        const fallbackTitle = shareReading.chart_data
          ? undefined
          : [
              shareReading.lens_name?.trim() || lensName(shareReading.lens),
              shareReading.method_label?.trim() || lensMethodName(shareReading.lens, shareReading.method),
            ]
              .filter(Boolean)
              .join(' · ') || undefined
        const modal = (
          <ShareLensCardModal
            open
            onClose={() => setShareReading(null)}
            chart={shareReading.chart_data ?? null}
            title={fallbackTitle}
            question={shareReading.question ?? null}
            notices={shareReading.notice}
            frozenHash={shareReading.frozen_hash}
            revisitNote={latestRevisit}
          />
        )
        return typeof document !== 'undefined' ? createPortal(modal, document.body) : modal
      })() : null}
    </>
  )
}
