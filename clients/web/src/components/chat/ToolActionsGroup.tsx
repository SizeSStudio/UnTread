import { useEffect, useMemo, useState } from 'react'
import type { Item } from '../../../../../protocol/api/entities.ts'
import {
  fmtDurationMs,
  fmtLiveElapsed,
  friendlyToolName,
  summarizeWorkLog,
  toolHeadline,
} from '../../lib/chat-ergonomics.ts'
import { Icon } from '../../lib/icons.tsx'
import { fmtTime } from '../../lib/runtime.tsx'
import { CodeBlock } from '../../render/CodeBlock.tsx'

export { fmtDurationMs, toolHeadline }

function asObj(v: unknown): Record<string, unknown> | null {
  return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null
}

function formatJson(v: unknown): string | null {
  if (v === undefined || v === null) return null
  if (typeof v === 'string') return v
  try {
    return JSON.stringify(v, null, 2)
  } catch {
    return null
  }
}

function ToolRow({
  item,
  nowMs,
  onExpandItem,
}: {
  item: Item
  nowMs: number
  onExpandItem?: (item: Item, expanded: boolean) => void
}) {
  const [open, setOpen] = useState(false)
  const head = useMemo(() => toolHeadline(item), [item])
  const friendly = friendlyToolName(head.name)
  const duration = useMemo(
    () =>
      item.status === 'running'
        ? fmtLiveElapsed(item.ts, nowMs) ?? '执行中…'
        : fmtDurationMs(item.ts, item.ended) ?? fmtTime(item.ts),
    [item.status, item.ts, item.ended, nowMs],
  )
  const body = asObj(item.body)
  const argsText = useMemo(() => formatJson(body?.args), [body])
  const resultText = useMemo(() => formatJson(body?.result), [body])

  const dotCls =
    item.status === 'running'
      ? 'bg-[var(--accent)] animate-pulse'
      : item.status === 'error'
        ? 'bg-[var(--status-danger)]'
        : 'bg-[var(--status-ok)]/75'

  const toggle = () => {
    const next = !open
    setOpen(next)
    onExpandItem?.(item, next)
  }

  return (
    <div>
      <button
        type="button"
        data-testid={`tool-row-${item.id}`}
        onClick={toggle}
        aria-expanded={open}
        className="w-full flex items-center gap-2 px-1.5 py-1 text-left hover:bg-[var(--bg-subtle)]/65 transition-colors rounded-[var(--r-micro)]"
      >
        <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${dotCls}`} />
        <span className="text-xs text-[var(--ink-secondary)] shrink-0">
          {friendly}
        </span>
        {head.arg ? (
          <span className="font-mono text-xs text-[var(--ink-tertiary)] truncate min-w-0 flex-1">
            {head.arg}
          </span>
        ) : (
          <span className="flex-1" />
        )}
        <span className="text-xs font-mono text-[var(--ink-tertiary)] ut-num shrink-0">
          {duration}
        </span>
        <Icon
          name="chevron"
          size={11}
          className={`text-[var(--ink-tertiary)] shrink-0 transition-transform duration-150 ${open ? 'rotate-90' : ''}`}
        />
      </button>

      {open ? (
        <div className="pl-3.5 pr-1 pb-2 pt-1 flex flex-col gap-2">
          {argsText ? (
            <div>
              <div className="text-xs text-[var(--ink-tertiary)] mb-0.5">输入参数</div>
              <CodeBlock text={argsText} lang="json" />
            </div>
          ) : null}
          {resultText ? (
            <div>
              <div className="text-xs text-[var(--ink-tertiary)] mb-0.5">
                返回结果{item.truncated ? '（已截断）' : ''}
              </div>
              <CodeBlock text={resultText} lang="text" />
            </div>
          ) : null}
          {!argsText && !resultText ? (
            <div className="text-xs text-[var(--ink-tertiary)]">暂无详细输出</div>
          ) : null}
        </div>
      ) : null}
    </div>
  )
}

export type ToolActionsGroupProps = {
  items: readonly Item[]
  /** Called when a user expands or collapses an individual tool row (e.g., to wire `conn.expand(item.id)`). */
  onExpandItem?: (item: Item, expanded: boolean) => void
  defaultExpanded?: boolean
}

/**
 * T3-Code-inspired borderless collapsible WorkLog for consecutive tool calls in the chat timeline.
 * Renders as a quiet single-line trace (with live ticking seconds while running) so visual focus stays on replies.
 */
export function ToolActionsGroup({
  items,
  onExpandItem,
  defaultExpanded = false,
}: ToolActionsGroupProps) {
  const [expanded, setExpanded] = useState(defaultExpanded)
  const hasRunning = items.some((it) => it.status === 'running')
  const [nowMs, setNowMs] = useState(() => Date.now())

  useEffect(() => {
    if (!hasRunning) return
    setNowMs(Date.now())
    const timer = window.setInterval(() => setNowMs(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [hasRunning])

  const summary = useMemo(() => summarizeWorkLog(items, nowMs), [items, nowMs])

  if (items.length === 0) return null

  const dotCls = summary.running
    ? 'bg-[var(--accent)] animate-pulse'
    : summary.failed > 0
      ? 'bg-[var(--status-danger)]'
      : 'bg-[var(--status-ok)]/75'

  return (
    <div
      data-testid="tool-actions-group"
      data-running={summary.running ? 'true' : 'false'}
      className="my-1.5"
    >
      <button
        type="button"
        data-testid="worklog-toggle"
        onClick={() => setExpanded((v) => !v)}
        aria-expanded={expanded}
        className={`group/wl inline-flex max-w-full items-center gap-1.5 py-0.5 px-1 -ml-1 text-left text-xs rounded-[var(--r-micro)] transition-colors ${
          summary.running
            ? 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
            : summary.failed > 0
              ? 'text-[var(--status-danger)]/90 hover:text-[var(--status-danger)]'
              : 'text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)]'
        }`}
      >
        <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${dotCls}`} />
        <span className="truncate min-w-0 inline-flex items-center gap-1.5">
          {summary.running && summary.runningHead ? (
            <>
              <span className="shrink-0">{summary.runningVerb}</span>
              {summary.runningHead.arg ? (
                <span className="font-mono text-xs text-[var(--ink-tertiary)] truncate max-w-[260px]">
                  {summary.runningHead.arg}
                </span>
              ) : null}
              {summary.count > 1 ? (
                <span className="text-[var(--ink-tertiary)] shrink-0">（第 {summary.count} 步）</span>
              ) : null}
              {summary.liveElapsed ? (
                <span
                  data-testid="worklog-elapsed"
                  className="font-mono ut-num text-[var(--ink-tertiary)] shrink-0"
                >
                  · {summary.liveElapsed}
                </span>
              ) : null}
            </>
          ) : (
            <>
              <span className="shrink-0">已处理 {summary.count} 步</span>
              {summary.failed > 0 ? (
                <span className="text-[var(--status-danger)] shrink-0">（{summary.failed} 步异常）</span>
              ) : null}
              {summary.totalDur ? (
                <span
                  data-testid="worklog-elapsed"
                  className="font-mono ut-num shrink-0"
                >
                  · {summary.totalDur}
                </span>
              ) : null}
            </>
          )}
        </span>
        <Icon
          name="chevron"
          size={12}
          className={`text-[var(--ink-tertiary)] shrink-0 transition-transform duration-150 ${
            expanded ? 'rotate-90' : 'opacity-70 group-hover/wl:opacity-100'
          }`}
        />
      </button>

      {expanded ? (
        <div
          data-testid="worklog-steps"
          className="mt-1 ml-[3px] pl-3 border-l border-[var(--border-strong)]/60 flex flex-col gap-0.5"
        >
          {items.map((item) => (
            <ToolRow key={item.id} item={item} nowMs={nowMs} onExpandItem={onExpandItem} />
          ))}
        </div>
      ) : null}
    </div>
  )
}
