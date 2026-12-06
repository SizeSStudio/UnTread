// Floating "引用" selection button anchored above selected chat text (inspired by eta quote-selection.tsx).
// Uses onMouseDown preventDefault + QuotePressGuard so pressing the button never clears selection before quoting.
import { CornerDownRight } from 'lucide-react'
import { useCallback, useEffect, useRef, useState, type RefObject } from 'react'
import { shouldDismissQuoteOnScroll } from '../../lib/approvals.ts'
import { createQuotePressGuard, formatQuoteMarkdown } from '../../lib/workbench.ts'

export { createQuotePressGuard, formatQuoteMarkdown }

type AnchorBox = {
  text: string
  top: number
  left: number
  placement: 'above' | 'below'
}

function isEditableNode(node: Node | null): boolean {
  const el = node instanceof HTMLElement ? node : node?.parentElement
  if (!el) return false
  return Boolean(el.closest('input, textarea, select, [contenteditable="true"], button'))
}

function findSelectionAnchor(container: HTMLElement): AnchorBox | null {
  if (typeof window === 'undefined') return null
  const sel = window.getSelection()
  if (!sel || sel.isCollapsed || sel.rangeCount === 0) return null

  const rawText = sel.toString()
  const text = rawText.trim()
  if (!text) return null

  const range = sel.getRangeAt(0)
  const common = range.commonAncestorContainer
  if (!container.contains(common)) return null
  if (isEditableNode(sel.anchorNode) || isEditableNode(sel.focusNode)) return null

  const rect = range.getBoundingClientRect()
  if (rect.width === 0 && rect.height === 0) return null

  const containerRect = container.getBoundingClientRect()
  if (rect.bottom < containerRect.top || rect.top > containerRect.bottom) return null

  const vw = window.innerWidth || 1024
  const centerX = rect.left + rect.width / 2
  const clampedLeft = Math.max(56, Math.min(vw - 56, centerX))

  const placeAbove = rect.top >= 54
  const top = placeAbove ? Math.max(8, rect.top - 36) : Math.min((window.innerHeight || 768) - 40, rect.bottom + 8)

  return {
    text,
    top,
    left: clampedLeft,
    placement: placeAbove ? 'above' : 'below',
  }
}

export function QuoteSelectionOverlay({
  containerRef,
  onQuote,
}: {
  containerRef: RefObject<HTMLElement | null>
  onQuote: (selectedText: string) => void
}) {
  const [anchor, setAnchor] = useState<AnchorBox | null>(null)
  const guardRef = useRef(createQuotePressGuard())
  const overlayRef = useRef<HTMLDivElement>(null)
  const scrollOriginRef = useRef<{ top: number; left: number } | null>(null)

  const dismiss = useCallback(() => {
    guardRef.current.reset()
    scrollOriginRef.current = null
    setAnchor(null)
  }, [])

  const syncSelection = useCallback(() => {
    const container = containerRef.current
    if (!container) {
      dismiss()
      return
    }
    const next = findSelectionAnchor(container)
    if (next) {
      guardRef.current.reset()
      scrollOriginRef.current = { top: container.scrollTop, left: container.scrollLeft }
      setAnchor(next)
      return
    }
    if (guardRef.current.onSelectionEmpty()) {
      return
    }
    guardRef.current.reset()
    scrollOriginRef.current = null
    setAnchor(null)
  }, [containerRef, dismiss])

  useEffect(() => {
    const container = containerRef.current
    const onSelectionChange = () => syncSelection()
    const onMouseUp = (e: MouseEvent) => {
      if (overlayRef.current && e.target instanceof Node && overlayRef.current.contains(e.target)) {
        return
      }
      window.requestAnimationFrame(syncSelection)
    }
    const onScroll = () => {
      if (guardRef.current.isPressing() || !container) return
      const origin = scrollOriginRef.current
      if (!origin) return
      if (shouldDismissQuoteOnScroll(origin.top, origin.left, container.scrollTop, container.scrollLeft)) {
        scrollOriginRef.current = null
        setAnchor(null)
      }
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') dismiss()
    }

    document.addEventListener('selectionchange', onSelectionChange)
    container?.addEventListener('mouseup', onMouseUp)
    container?.addEventListener('scroll', onScroll, { passive: true })
    window.addEventListener('keydown', onKeyDown)
    return () => {
      document.removeEventListener('selectionchange', onSelectionChange)
      container?.removeEventListener('mouseup', onMouseUp)
      container?.removeEventListener('scroll', onScroll)
      window.removeEventListener('keydown', onKeyDown)
      guardRef.current.reset()
    }
  }, [containerRef, syncSelection, dismiss])

  const handleQuote = () => {
    const picked = anchor?.text.trim() ?? window.getSelection()?.toString().trim() ?? ''
    guardRef.current.reset()
    setAnchor(null)
    if (!picked) return
    try {
      window.getSelection()?.removeAllRanges()
    } catch {
      /* ignore */
    }
    onQuote(picked)
  }

  if (!anchor) return null

  return (
    <div
      ref={overlayRef}
      data-testid="quote-selection-overlay"
      data-placement={anchor.placement}
      style={{
        position: 'fixed',
        top: `${anchor.top}px`,
        left: `${anchor.left}px`,
        transform: 'translateX(-50%)',
      }}
      onTouchStartCapture={() => guardRef.current.pressStart()}
      onTouchEndCapture={() => guardRef.current.pressEnd(() => setAnchor(null))}
      onTouchCancelCapture={() => guardRef.current.pressEnd(() => setAnchor(null))}
      className="z-50 pointer-events-auto ut-pop"
    >
      <button
        type="button"
        data-testid="quote-selection-btn"
        aria-label="引用选中内容"
        onMouseDown={(e) => {
          e.preventDefault()
          guardRef.current.pressStart()
        }}
        onMouseUp={() => guardRef.current.pressEnd(() => setAnchor(null))}
        onClick={handleQuote}
        className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-[var(--border-strong)] bg-[var(--bg-elevated)] text-xs font-medium text-[var(--ink-primary)] shadow-[var(--shadow-md)] hover:border-[var(--accent)] hover:text-[var(--accent)] transition-colors"
      >
        <CornerDownRight size={12} className="text-[var(--accent)] shrink-0" />
        <span>引用</span>
      </button>
    </div>
  )
}
