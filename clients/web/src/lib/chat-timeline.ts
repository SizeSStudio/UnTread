// Pure view-model & virtual-list helpers for ChatTimeline (#205 / PD-06).
// Plain TypeScript (no React/JSX) so `node --test` verifies virtualization sizing,
// prepend anchor preservation, and dynamic-height scroll-adjustment rules directly.
import type { Input, Item } from '../../../../protocol/api/entities.ts'
import { extractReadingIdsFromToolItems } from './chat-ergonomics.ts'
import type { ChatTimelineSegment } from './task-steps.ts'

/** Estimated extra vertical height (px) per inline lens_reading card inside a tools segment. */
export const INLINE_READING_CARD_HEIGHT = 280

/** Extra items rendered above and below the visible viewport to keep fast scrolls tear-free. */
export const TIMELINE_OVERSCAN = 8

/** Short conversations at or below this segment count keep all items mounted via overscan so every testid stays queryable. */
export const SHORT_TIMELINE_THRESHOLD = 30

/** Effective overscan: full render for short threads (<= 30 segments), bounded overscan window for long threads. */
export function effectiveTimelineOverscan(count: number): number {
  return count <= SHORT_TIMELINE_THRESHOLD ? Math.max(0, count) : TIMELINE_OVERSCAN
}

/** Fallback viewport rectangle before ResizeObserver delivers the live scroll container height. */
export const TIMELINE_INITIAL_RECT = { width: 780, height: 720 } as const

/** Spring tuning for use-stick-to-bottom: responsive catch-up without sluggish overshoot. */
export const TIMELINE_STICK_OPTIONS = {
  initial: 'instant' as const,
  resize: 'smooth' as const,
  damping: 0.75,
  stiffness: 0.08,
  mass: 1,
} as const

export type PrependAnchor = {
  anchorKey: string
  prevIndex: number
  nextIndex: number
  prependedCount: number
}

export type SizeChangeScrollPolicyInput = {
  /** True while use-stick-to-bottom owns the viewport lock at the bottom edge. */
  isStickingToBottom: boolean
  /** True when the item has never been measured yet (estimate -> real height correction). */
  isFirstMeasure: boolean
  itemStart: number
  itemEnd: number
  scrollOffset: number
  scrollDirection: 'forward' | 'backward' | null
}

/** Stable unique key per timeline segment, preserved across prepends and re-renders. */
export function segmentKey(seg: ChatTimelineSegment): string {
  if (seg.kind === 'plan' || seg.kind === 'tools' || seg.kind === 'tasks') {
    return seg.key
  }
  const row = seg.row
  if (row.entity === 'input') return `in-${row.id}`
  if (row.entity === 'item') return `it-${row.id}`
  if (row.entity === 'approval') return `ap-${row.id}`
  return `tk-${row.id}`
}

function estimateWrappedLines(text: string, charsPerLine: number): number {
  if (!text) return 1
  let lines = 0
  for (const part of text.split('\n')) {
    lines += Math.max(1, Math.ceil(part.length / charsPerLine))
  }
  return Math.max(1, lines)
}

/**
 * Estimate initial vertical height (px) for a segment before ResizeObserver measures its exact box.
 * Accurate estimates minimize scroll jump on initial bottom jump and older-page prepends.
 */
export function estimateSegmentHeight(seg: ChatTimelineSegment): number {
  if (seg.kind === 'plan') return 40
  if (seg.kind === 'tools') {
    const readingCount = extractReadingIdsFromToolItems(seg.items).length
    return readingCount > 0 ? 36 + readingCount * INLINE_READING_CARD_HEIGHT : 36
  }
  if (seg.kind === 'tasks') {
    return seg.rows.length === 1 ? 92 : 34 + seg.rows.length * 82
  }
  const row = seg.row
  if (row.entity === 'input') {
    const inp = row.rec.data as Input
    const lines = estimateWrappedLines(inp.text ?? '', 34)
    const attExtra = (inp.attachments?.length ?? 0) > 0 ? 38 : 0
    return 56 + Math.min(260, lines * 24) + attExtra
  }
  if (row.entity === 'item') {
    const it = row.rec.data as Item
    if (it.kind === 'notice') return 58
    const body = it.body as { text?: unknown; preview?: unknown } | null
    const raw = typeof body?.text === 'string' ? body.text : typeof body?.preview === 'string' ? body.preview : ''
    const lines = estimateWrappedLines(raw, 46)
    return 48 + Math.min(600, lines * 26)
  }
  if (row.entity === 'approval') return 136
  return 92
}

/**
 * Detect whether a segment list update prepended older messages ahead of existing items.
 * Prefers `preferredAnchorKey` (the item sitting at the top of the viewport) and falls back to
 * scanning the leading keys so even a boundary merge (e.g. adjacent tool groups) still anchors cleanly.
 */
export function findPrependAnchor(
  prevKeys: readonly string[],
  nextKeys: readonly string[],
  preferredAnchorKey?: string | null,
): PrependAnchor | null {
  if (prevKeys.length === 0 || nextKeys.length <= prevKeys.length) return null

  // Fast exit: leading key stayed at index 0 -> normal append / in-place update, never a prepend.
  if (nextKeys[0] === prevKeys[0]) return null

  const nextIndexByKey = new Map<string, number>()
  for (let i = 0; i < nextKeys.length; i++) {
    nextIndexByKey.set(nextKeys[i]!, i)
  }

  if (preferredAnchorKey) {
    const prevIdx = prevKeys.indexOf(preferredAnchorKey)
    const nextIdx = nextIndexByKey.get(preferredAnchorKey)
    if (prevIdx >= 0 && nextIdx !== undefined && nextIdx > prevIdx) {
      return {
        anchorKey: preferredAnchorKey,
        prevIndex: prevIdx,
        nextIndex: nextIdx,
        prependedCount: nextIdx - prevIdx,
      }
    }
  }

  const scanLimit = Math.min(5, prevKeys.length)
  for (let prevIdx = 0; prevIdx < scanLimit; prevIdx++) {
    const key = prevKeys[prevIdx]!
    const nextIdx = nextIndexByKey.get(key)
    if (nextIdx !== undefined && nextIdx > prevIdx) {
      return {
        anchorKey: key,
        prevIndex: prevIdx,
        nextIndex: nextIdx,
        prependedCount: nextIdx - prevIdx,
      }
    }
  }

  return null
}

/** Compute the compensated scrollTop after prepending older segments so the reader's anchor stays still. */
export function computePrependScrollTop(params: {
  prevScrollTop: number
  prevAnchorStart: number | null
  nextAnchorStart: number | null
  fallbackInsertedHeight: number
}): number {
  const { prevScrollTop, prevAnchorStart, nextAnchorStart, fallbackInsertedHeight } = params
  if (prevAnchorStart !== null && nextAnchorStart !== null) {
    const delta = nextAnchorStart - prevAnchorStart
    if (delta > 0) return Math.max(0, prevScrollTop + delta)
    return Math.max(0, prevScrollTop)
  }
  if (fallbackInsertedHeight > 0) {
    return Math.max(0, prevScrollTop + fallbackInsertedHeight)
  }
  return Math.max(0, prevScrollTop)
}

/**
 * Coordinate @tanstack/react-virtual's dynamic-height scroll compensation with use-stick-to-bottom:
 * - While stuck to the bottom, yield scroll writes exclusively to use-stick-to-bottom's ResizeObserver
 *   so collapsing a WorkLog/CodeBlock never writes a downward/upward delta that trips escape-from-lock.
 * - While detached reading history, compensate items above the viewport fold (first estimate->real pass,
 *   or items fully above the viewport during non-backward scroll) so visible prose never jumps.
 */
export function shouldAdjustScrollForSizeChange(input: SizeChangeScrollPolicyInput): boolean {
  if (input.isStickingToBottom) return false
  if (input.itemStart >= input.scrollOffset) return false
  if (input.isFirstMeasure) return true
  return input.itemEnd <= input.scrollOffset && input.scrollDirection !== 'backward'
}

/** Bottom padding & floating "scroll to bottom" pill offset synchronized with composer + queued bar height. */
export function timelineBottomLayout(queuedCount: number): {
  bottomPadCls: string
  scrollPillBottomCls: string
} {
  if (queuedCount >= 3) {
    return { bottomPadCls: 'pb-80', scrollPillBottomCls: 'bottom-[278px]' }
  }
  if (queuedCount === 2) {
    return { bottomPadCls: 'pb-72', scrollPillBottomCls: 'bottom-[242px]' }
  }
  if (queuedCount === 1) {
    return { bottomPadCls: 'pb-56', scrollPillBottomCls: 'bottom-[208px]' }
  }
  return { bottomPadCls: 'pb-40', scrollPillBottomCls: 'bottom-[136px]' }
}
