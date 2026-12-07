// Cross-project unified 「等你」 queue rendered in the full main canvas (PD-08 M2, #308).
// Reuses useWaiting(store) so the count and items match the sidebar, titlebar, and WorkView 1:1.
import { useMemo } from 'react'
import type { Approval } from '../../../../../protocol/api/entities.ts'
import { ApprovalCard } from '../../components/ApprovalCard.tsx'
import { DeliveryBatchBar } from '../../components/DeliveryBatchBar.tsx'
import { actions, store } from '../../conn/client.ts'
import { useList } from '../../store/hooks.ts'
import { useDismissedDeliveries } from '../../lib/approvals.ts'
import { Icon } from '../../lib/icons.tsx'
import { formatWaitDuration } from '../../lib/matter-detail.ts'
import { resolveWaitingItemTarget, type WaitingItemDestination } from '../../lib/sidebar-topology.ts'
import { capsuleStage } from '../../lib/task-capsule.ts'
import { useWaiting, waitingSummary } from '../../lib/waiting.ts'
import type { InspectorSelection } from '../../lib/workbench.ts'

export function WaitingQueueCanvas({
  onSelect,
  onOpenThread,
  onOpenTaskThread,
  onOpenMatter,
}: {
  onSelect: (sel: InspectorSelection) => void
  onOpenThread: (threadId: string) => void
  onOpenTaskThread: (taskId: string, threadId: string | null) => void
  onOpenMatter?: (matterId: string) => void
}) {
  const { items, count, byKind, inFlight } = useWaiting(store)
  const threads = useList(store, 'thread')
  const tasks = useList(store, 'task')
  const projects = useList(store, 'project')
  const { dismiss: dismissDelivery } = useDismissedDeliveries()

  const threadList = useMemo(() => threads.map((r) => r.data), [threads])
  const taskList = useMemo(() => tasks.map((r) => r.data), [tasks])
  const projectList = useMemo(() => projects.map((r) => r.data), [projects])

  const jumpToDestination = (dest: WaitingItemDestination) => {
    if (dest.kind === 'task') {
      void actions.markRead('task', dest.taskId, Date.now())
      onOpenTaskThread(dest.taskId, dest.threadId)
      return
    }
    if (dest.kind === 'thread') {
      onOpenThread(dest.threadId)
      return
    }
    if (dest.kind === 'matter') {
      if (onOpenMatter) onOpenMatter(dest.matterId)
      else onSelect({ kind: 'matter', id: dest.matterId })
      return
    }
    onSelect({ kind: 'approval', id: dest.approvalId })
  }

  const summaryText = count > 0 ? waitingSummary(byKind) : inFlight.length > 0 ? `正在对外发送（${inFlight.length}）` : '全部清空'

  return (
    <div data-testid="waiting-queue-canvas" className="h-full flex flex-col overflow-hidden bg-[var(--bg-canvas)]">
      {/* Canvas Header */}
      <div className="shrink-0 px-6 py-3 border-b border-[var(--border-subtle)] flex items-center justify-between gap-3">
        <div className="flex items-center gap-2 min-w-0">
          <span className="text-xs text-[var(--ink-tertiary)] shrink-0">跨项目队列</span>
          <span className="text-xs text-[var(--border-strong)]">/</span>
          <h1 className="text-sm font-semibold text-[var(--ink-primary)] truncate">
            等你 <span className="font-mono ut-num text-[var(--ink-secondary)]">({count})</span>
          </h1>
        </div>
        <span
          data-testid="waiting-canvas-summary"
          className="px-2.5 py-0.5 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-secondary)] truncate"
        >
          {summaryText}
        </span>
      </div>

      {/* Centered Reading Column */}
      <div className="flex-1 overflow-y-auto px-6 py-5">
        <div className="mx-auto w-full max-w-[740px] flex flex-col gap-3" data-approval-scope>
          <DeliveryBatchBar compact />

          {count === 0 && inFlight.length === 0 ? (
            <div
              data-testid="waiting-queue-empty"
              className="ut-card px-6 py-10 flex flex-col items-center text-center gap-2"
            >
              <div className="w-9 h-9 rounded-full bg-[var(--status-online-bg)] text-[var(--status-ok)] flex items-center justify-center">
                <Icon name="check" size={16} />
              </div>
              <div className="text-sm font-medium text-[var(--ink-primary)]">所有项目当前均无阻塞项</div>
              <div className="text-xs text-[var(--ink-secondary)] max-w-[380px] leading-relaxed">
                有后台 Agent 需要你拍板、外发消息待确认或事项等你回复时，会统一汇总在这里。
              </div>
            </div>
          ) : (
            <>
              {count > 0 ? (
                <div className="text-xs text-[var(--ink-secondary)] px-0.5">
                  跨所有项目与后台 Agent 的统一阻塞队列（<span className="ut-num">{count}</span> 项）— 可直接就地拍板，或点右上入口跳进对应线程：
                </div>
              ) : null}

              {items.map((it) => {
                const dest = resolveWaitingItemTarget(it, threadList, taskList, projectList)
                const projectLabel = dest.projectName ?? '未归类'

                if (it.kind === 'approval' || it.kind === 'delivery') {
                  const a: Approval = it.approval
                  const canJumpThread = dest.kind === 'task' || dest.kind === 'thread'
                  return (
                    <div
                      key={it.key}
                      data-testid={`waiting-queue-item-${it.key}`}
                      className="flex flex-col gap-1.5"
                    >
                      <div className="flex items-center justify-between gap-2 px-1 text-xs text-[var(--ink-tertiary)]">
                        <span className="inline-flex items-center gap-1.5 min-w-0 truncate">
                          <span className="w-1.5 h-1.5 rounded-full bg-[var(--status-warn)] shrink-0" />
                          <span className="font-medium text-[var(--ink-secondary)] truncate">{projectLabel}</span>
                          {dest.executorLabel ? (
                            <span className="px-1.5 py-px rounded-[var(--r-micro)] bg-[var(--bg-subtle)] text-[var(--ink-secondary)] shrink-0">
                              {dest.executorLabel}
                            </span>
                          ) : null}
                        </span>
                        {canJumpThread ? (
                          <button
                            type="button"
                            data-testid={`waiting-jump-${it.key}`}
                            onClick={() => jumpToDestination(dest)}
                            className="inline-flex items-center gap-1 text-xs text-[var(--accent)] hover:underline underline-offset-2 shrink-0"
                          >
                            <span>进入对应线程</span>
                            <Icon name="arrowRight" size={12} />
                          </button>
                        ) : null}
                      </div>
                      <ApprovalCard
                        approval={a}
                        compact
                        onInspect={() => onSelect({ kind: 'approval', id: a.id })}
                        onDismissDelivery={() => dismissDelivery(a)}
                      />
                    </div>
                  )
                }

                if (it.kind === 'task') {
                  const stageInfo = capsuleStage(it.task)
                  return (
                    <button
                      key={it.key}
                      type="button"
                      data-testid={`waiting-queue-item-${it.key}`}
                      onClick={() => jumpToDestination(dest)}
                      className="ut-card ut-card-hover w-full px-4 py-3 text-left flex items-center gap-3 border-[var(--status-warn)]/35 transition-colors"
                    >
                      <span className="w-2 h-2 rounded-full bg-[var(--status-warn)] ring-2 ring-[var(--status-warn)]/20 shrink-0" />
                      <div className="flex-1 min-w-0">
                        <div className="flex items-center gap-1.5 text-xs text-[var(--ink-tertiary)]">
                          <span className="truncate">{projectLabel}</span>
                          <span>·</span>
                          <span className="text-[var(--ink-secondary)]">{dest.executorLabel ?? 'Agent'}</span>
                        </div>
                        <div className="mt-0.5 text-sm font-medium text-[var(--ink-primary)] truncate">
                          {it.task.goal}
                        </div>
                        {stageInfo.detail ? (
                          <div className="mt-0.5 text-xs text-[var(--ink-secondary)] truncate">
                            {stageInfo.detail}
                          </div>
                        ) : null}
                      </div>
                      <span className="inline-flex items-center gap-1 text-xs font-medium text-[var(--accent)] shrink-0">
                        <span>进入处理</span>
                        <Icon name="chevron" size={13} />
                      </span>
                    </button>
                  )
                }

                // matter
                const m = it.matter
                const detail = [m.wait_summary, formatWaitDuration(m.wait_since)].filter(Boolean).join(' · ')
                return (
                  <button
                    key={it.key}
                    type="button"
                    data-testid={`waiting-queue-item-${it.key}`}
                    onClick={() => jumpToDestination(dest)}
                    className="ut-card ut-card-hover w-full px-4 py-3 text-left flex items-center gap-3 transition-colors"
                  >
                    <span className="w-2 h-2 rounded-full bg-[var(--status-warn)] shrink-0" />
                    <div className="flex-1 min-w-0">
                      <div className="text-xs text-[var(--ink-tertiary)]">在办事项 · 等你回</div>
                      <div className="mt-0.5 text-sm font-medium text-[var(--ink-primary)] truncate">
                        {m.title || `事项 #${m.id}`}
                      </div>
                      {detail ? (
                        <div className="mt-0.5 text-xs text-[var(--ink-secondary)] truncate">{detail}</div>
                      ) : null}
                    </div>
                    <span className="inline-flex items-center gap-1 text-xs text-[var(--ink-secondary)] shrink-0">
                      <span>去看看</span>
                      <Icon name="chevron" size={13} />
                    </span>
                  </button>
                )
              })}

              {inFlight.length > 0 ? (
                <div className="mt-2 flex flex-col gap-2">
                  <div className="text-xs text-[var(--ink-tertiary)] px-0.5">
                    正在对外发送（{inFlight.length}）
                  </div>
                  {inFlight.map((a) => (
                    <ApprovalCard
                      key={`inflight:${a.id}`}
                      approval={a}
                      compact
                      onInspect={() => onSelect({ kind: 'approval', id: a.id })}
                    />
                  ))}
                </div>
              ) : null}
            </>
          )}
        </div>
      </div>
    </div>
  )
}
