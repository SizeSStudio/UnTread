// Compact live context window ring + one-click `/compact` popover for ChatView header.
// Fetches GET /api/v1/threads/:id/context and degrades gracefully when older hubs return 404/501.
import { Minimize2 } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { CompactRes, ContextUsageRes, type ContextUsageRes as ContextUsageData } from '../../../../../protocol/api/diagnostics.ts'
import { conn, useConn, w5 } from '../../conn/client.ts'
import { useTarget } from '../../lib/runtime.tsx'
import { contextRingTone, formatTokenCount } from '../../lib/workbench.ts'
import { FloatingPopover, toast } from '../ui.tsx'

export { contextRingTone, formatTokenCount }

const RING_SIZE = 20
const RING_RADIUS = 7.5
const RING_CIRCUMFERENCE = 2 * Math.PI * RING_RADIUS

const USAGE_SOURCE_LABELS: Record<string, string> = {
  provider: '模型实报',
  estimate: '估算',
  session: '会话统计',
}

export function ContextRing({
  threadId,
  activeRun = false,
}: {
  threadId: string | null | undefined
  activeRun?: boolean
}) {
  const connState = useConn()
  const [usage, setUsage] = useState<ContextUsageData | null>(null)
  const [unsupported, setUnsupported] = useState(false)
  const [open, setOpen] = useState(false)
  const [compactingLocal, setCompactingLocal] = useState(false)
  const [compactFeedback, setCompactFeedback] = useState<string | null>(null)
  const prevActiveRunRef = useRef(activeRun)
  const activeThreadRef = useRef(threadId)
  activeThreadRef.current = threadId
  const triggerRef = useRef<HTMLButtonElement>(null)
  const { busy: compactTargetBusy } = useTarget(threadId ? `thread:${threadId}:compact` : null)

  const fetchUsage = useCallback(async () => {
    const targetId = threadId
    if (!targetId || connState.s !== 'live') return
    try {
      const res = await conn.request('GET', `/api/v1/threads/${encodeURIComponent(targetId)}/context`)
      if (activeThreadRef.current !== targetId) return
      if (res.status === 404 || res.status === 501) {
        setUnsupported(true)
        setUsage(null)
        return
      }
      if (res.status >= 200 && res.status < 300) {
        const parsed = ContextUsageRes.safeParse(res.body)
        if (parsed.success) {
          setUnsupported(false)
          setUsage(parsed.data)
        }
      }
    } catch {
      // Silently ignore transient transport drops; keep previous usage visible until next live refresh.
    }
  }, [threadId, connState.s])

  // Reset only when switching threads (never blank previous usage during transient reconnects)
  useEffect(() => {
    setUsage(null)
    setUnsupported(false)
    setCompactFeedback(null)
    setOpen(false)
  }, [threadId])

  // Refresh quietly whenever threadId changes or connection returns to live
  useEffect(() => {
    if (connState.s === 'live') void fetchUsage()
  }, [threadId, connState.s, fetchUsage])

  // Refresh right after an active run finishes so the arc reflects the newest turn
  useEffect(() => {
    const wasRunning = prevActiveRunRef.current
    prevActiveRunRef.current = activeRun
    if (wasRunning && !activeRun && !unsupported) {
      void fetchUsage()
    }
  }, [activeRun, unsupported, fetchUsage])

  // Poll quietly while server reports compaction in progress
  useEffect(() => {
    if (!usage?.compacting || !threadId || connState.s !== 'live') return
    const timer = window.setInterval(() => {
      void fetchUsage()
    }, 2500)
    return () => window.clearInterval(timer)
  }, [usage?.compacting, threadId, connState.s, fetchUsage])

  const handleCompact = async () => {
    if (!threadId || compactingLocal || compactTargetBusy || usage?.compacting || activeRun) return
    setCompactingLocal(true)
    setCompactFeedback(null)
    try {
      const res = await w5.compactThread(threadId, {})
      if (res.ok) {
        const parsed = CompactRes.safeParse(res.body)
        if (parsed.success && parsed.data.ok) {
          const msg =
            parsed.data.before_tokens != null && parsed.data.after_tokens != null
              ? `已压缩上下文：${formatTokenCount(parsed.data.before_tokens)} → ${formatTokenCount(parsed.data.after_tokens)}`
              : parsed.data.summary || '上下文已压缩完成'
          setCompactFeedback(msg)
          toast.success(msg)
          void fetchUsage()
          return
        }
        const errMsg = parsed.success ? parsed.data.error || '未能压缩上下文' : '未能压缩上下文'
        setCompactFeedback(errMsg)
        return
      }
      setCompactFeedback(res.error || `压缩失败（${res.status}）`)
    } catch (e) {
      setCompactFeedback(e instanceof Error ? e.message : '连接中断，未能压缩上下文')
    } finally {
      setCompactingLocal(false)
    }
  }

  if (!threadId || unsupported || !usage) return null

  const pct = Math.min(100, Math.max(0, usage.pct))
  const roundedPct = Math.round(pct)
  const tone = contextRingTone(pct)
  const isCompacting = Boolean(usage.compacting || compactingLocal || compactTargetBusy)
  const dashOffset = RING_CIRCUMFERENCE * (1 - pct / 100)

  const strokeColor =
    tone === 'danger'
      ? 'var(--status-danger)'
      : tone === 'warn'
        ? 'var(--status-warn)'
        : 'var(--accent)'

  const toneTextCls =
    tone === 'danger'
      ? 'text-[var(--status-danger)]'
      : tone === 'warn'
        ? 'text-[var(--status-warn)]'
        : 'text-[var(--ink-secondary)]'

  const tooltipText = isCompacting
    ? `正在压缩上下文（当前 ${roundedPct}%）`
    : `上下文已用 ${roundedPct}%（${formatTokenCount(usage.used)} / ${formatTokenCount(usage.window)} tokens）`

  return (
    <FloatingPopover
      open={open}
      onOpenChange={(next) => {
        setOpen(next)
        if (next) void fetchUsage()
      }}
      side="bottom"
      align="end"
      sideOffset={6}
      testId="context-ring-popover"
      ariaLabel="上下文占用与压缩"
      className="w-[268px] p-3 flex flex-col gap-2.5 text-xs"
      trigger={
        <button
          ref={triggerRef}
          type="button"
          data-testid="context-ring-trigger"
          data-tone={tone}
          data-compacting={isCompacting ? 'true' : undefined}
          title={tooltipText}
          aria-label={tooltipText}
          className={`inline-flex items-center gap-1.5 px-1.5 py-0.5 rounded-full border border-transparent hover:border-[var(--border-subtle)] hover:bg-[var(--bg-subtle)]/80 transition-colors shrink-0 ${
            isCompacting ? 'animate-pulse' : ''
          }`}
        >
          <svg
            width={RING_SIZE}
            height={RING_SIZE}
            viewBox={`0 0 ${RING_SIZE} ${RING_SIZE}`}
            aria-hidden="true"
            className="shrink-0"
          >
            <circle
              cx={RING_SIZE / 2}
              cy={RING_SIZE / 2}
              r={RING_RADIUS}
              fill="none"
              stroke="var(--border-strong)"
              strokeOpacity="0.45"
              strokeWidth="2.2"
            />
            <circle
              cx={RING_SIZE / 2}
              cy={RING_SIZE / 2}
              r={RING_RADIUS}
              fill="none"
              stroke={strokeColor}
              strokeWidth="2.2"
              strokeLinecap="round"
              strokeDasharray={RING_CIRCUMFERENCE}
              strokeDashoffset={dashOffset}
              transform={`rotate(-90 ${RING_SIZE / 2} ${RING_SIZE / 2})`}
              style={{ transition: 'stroke-dashoffset 220ms ease, stroke 180ms ease' }}
            />
          </svg>
          <span data-testid="context-ring-pct" className={`font-mono text-[11px] ut-num ${toneTextCls}`}>
            {isCompacting ? '压缩中…' : `${roundedPct}%`}
          </span>
        </button>
      }
    >
      <div className="flex items-center justify-between gap-2">
        <span className="font-semibold text-[var(--ink-primary)]">上下文窗口</span>
        <span className={`font-mono font-medium ut-num ${toneTextCls}`}>{roundedPct}%</span>
      </div>

      <div className="h-1.5 rounded-full bg-[var(--bg-track)] overflow-hidden">
        <div
          className="h-full rounded-full transition-[width] duration-200"
          style={{ width: `${pct}%`, backgroundColor: strokeColor }}
        />
      </div>

      <div className="flex items-center justify-between text-[11.5px] text-[var(--ink-secondary)] ut-num">
        <span>
          {formatTokenCount(usage.used)} / {formatTokenCount(usage.window)} tokens
        </span>
        <span className="text-[var(--ink-tertiary)]">{USAGE_SOURCE_LABELS[usage.source] ?? usage.source}</span>
      </div>

      {tone !== 'normal' ? (
        <div
          className={`px-2 py-1.5 rounded-[var(--r-micro)] text-[11.5px] leading-snug ${
            tone === 'danger'
              ? 'bg-[var(--status-danger-bg)] text-[var(--status-danger)]'
              : 'bg-[var(--status-pending-bg)] text-[var(--status-warn)]'
          }`}
        >
          {tone === 'danger'
            ? '上下文接近上限，建议立即压缩以保持回复连贯。'
            : '上下文已超过 75%，可随时压缩历史细节。'}
        </div>
      ) : null}

      {compactFeedback ? (
        <div
          data-testid="context-compact-feedback"
          className="px-2 py-1.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] text-[11.5px] text-[var(--ink-secondary)] break-words"
        >
          {compactFeedback}
        </div>
      ) : null}

      <button
        type="button"
        data-testid="context-compact-btn"
        disabled={isCompacting || activeRun}
        onClick={() => void handleCompact()}
        className="ut-btn-primary w-full py-1.5 px-3 text-xs font-medium inline-flex items-center justify-center gap-1.5"
      >
        <Minimize2 size={12} />
        <span>
          {isCompacting
            ? '正在压缩上下文…'
            : activeRun
              ? '本轮生成结束后可压缩'
              : '立即压缩上下文 (/compact)'}
        </span>
      </button>
    </FloatingPopover>
  )
}
