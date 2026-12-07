// Lightweight background tasks & executor health list inside WorkView (PD-08 M2, #308).
// Removes heavy Kanban board & Plan DAG chrome; clicking any task opens it in the full main canvas.
import { useCallback, useMemo, useState } from 'react'
import type { Node, Task } from '../../../../../protocol/api/entities.ts'
import type { TaskPatchReq } from '../../../../../protocol/api/tasks.ts'
import type { Rec } from '../../../../shared/src/store/store.ts'
import { agentProbesOf, isEnded, nodeStatusText, quotaLines, taskLine, taskRank } from '../../../../shared/src/task/status.ts'
import { CompactDispatchBar } from '../../components/CompactDispatchBar.tsx'
import { TaskStatusCapsule } from '../../components/TaskStatusCapsule.tsx'
import type { KanbanColumnDef } from '../../components/board/KanbanBoard.tsx'
import { Icon } from '../../lib/icons.tsx'
import { displayExecutorHost, isLocalOnlyNodes } from '../../lib/task-capsule.ts'
import type { InspectorSelection } from '../../lib/workbench.ts'

export const WORK_TASKS_VIEW_KEY = 'ut.workTasksView'
export const WORK_TASKS_BOARD_FOLD_KEY = 'ut.workTasksBoardFold'

export type TasksViewMode = 'list'
export type TaskBoardColumn = 'queued' | 'running' | 'in_review' | 'waiting' | 'done' | 'failed_cancelled'

export const TASK_BOARD_COLUMNS: readonly KanbanColumnDef<TaskBoardColumn>[] = [
  { id: 'queued', label: '待派发 / 排队', tone: 'neutral', emptyHint: '暂无排队任务' },
  { id: 'running', label: '执行中', tone: 'accent', emptyHint: '暂无运行中的任务' },
  { id: 'in_review', label: '待验收', tone: 'ok', emptyHint: '暂无待验收任务' },
  { id: 'waiting', label: '等你处理', tone: 'warn', emptyHint: '暂无等待你介入的任务' },
  { id: 'done', label: '已完成', tone: 'ok', emptyHint: '暂无已完成任务' },
  { id: 'failed_cancelled', label: '已取消 / 失败', tone: 'danger', defaultFolded: true, emptyHint: '暂无取消或失败任务' },
]

/** True when every registered execution node is online and every reported agent probe is available. */
export function areAllExecutorsHealthy(nodes: readonly Node[]): boolean {
  if (nodes.length === 0) return true
  return nodes.every((nd) => {
    if (nd.status !== 'online') return false
    const probes = agentProbesOf(nd)
    return probes.every((p) => p.available)
  })
}

export function inferTaskBoardColumn(t: Task): TaskBoardColumn {
  if (t.status === 'failed' || t.status === 'cancelled') return 'failed_cancelled'
  if (t.status === 'done') return 'done'
  if (t.review_state === 'in_review') return 'in_review'
  if (
    t.waiting_approval ||
    t.needs_you ||
    t.status === 'interrupted' ||
    t.status === 'waiting_node' ||
    t.status === 'waiting' ||
    t.review_state === 'changes_requested'
  ) {
    return 'waiting'
  }
  if (t.status === 'running') return 'running'
  return 'queued'
}

export function taskPatchForBoardColumn(t: Task, target: TaskBoardColumn): TaskPatchReq {
  switch (target) {
    case 'queued':
      return { status: 'queued', review_state: 'none' }
    case 'running':
      return { status: 'running', review_state: 'none' }
    case 'in_review':
      return t.status === 'done' || t.status === 'failed' || t.status === 'cancelled'
        ? { status: 'waiting', review_state: 'in_review' }
        : { review_state: 'in_review' }
    case 'waiting':
      return { status: 'waiting' }
    case 'done':
      return { status: 'done', review_state: 'approved' }
    case 'failed_cancelled':
      return { status: 'cancelled' }
  }
}

export function TasksTab({
  tasks,
  nodes,
  reads,
  selection,
  onSelect,
  onOpenTaskThread,
}: {
  tasks: Rec<'task'>[]
  nodes: Rec<'node'>[]
  reads: Rec<'read'>[]
  selection: InspectorSelection
  onSelect: (sel: InspectorSelection) => void
  onOpenTaskThread?: (taskId: string, threadId: string | null) => void
}) {
  const [taskFilter, setTaskFilter] = useState<'all' | 'you' | 'run' | 'done'>('all')
  const [dispatchOpen, setDispatchOpen] = useState(false)
  const [executorsManualOpen, setExecutorsManualOpen] = useState<boolean | null>(null)
  const nodeDatas = useMemo(() => nodes.map((n) => n.data), [nodes])
  const localOnly = useMemo(() => isLocalOnlyNodes(nodeDatas), [nodeDatas])
  const allExecutorsHealthy = useMemo(() => areAllExecutorsHealthy(nodeDatas), [nodeDatas])
  const executorsExpanded = executorsManualOpen ?? !allExecutorsHealthy

  const nodeNameFor = useCallback(
    (nodeId: string | null | undefined): string | undefined => {
      if (!nodeId) return undefined
      const rawName = nodes.find((n) => n.data.id === nodeId)?.data.name ?? nodeId
      return displayExecutorHost(nodeId, rawName, localOnly) ?? undefined
    },
    [nodes, localOnly],
  )

  const openTask = useCallback(
    (taskId: string) => {
      if (onOpenTaskThread) onOpenTaskThread(taskId, null)
      else onSelect({ kind: 'task', id: taskId })
    },
    [onOpenTaskThread, onSelect],
  )

  const allSortedTasks = useMemo(() => {
    const readMap = new Map(reads.map((r) => [r.data.ref, r.data.upto_ts ?? 0]))
    return [...tasks].sort((a, b) => {
      const ra = taskRank(a.data, readMap.get(`task:${a.data.id}`))
      const rb = taskRank(b.data, readMap.get(`task:${b.data.id}`))
      if (ra !== rb) return ra - rb
      return b.data.ts - a.data.ts
    })
  }, [tasks, reads])

  const sortedTasks = useMemo(
    () =>
      allSortedTasks.filter((r) => {
        const tl = taskLine(r.data)
        if (taskFilter === 'you') return tl.tone === 'you'
        if (taskFilter === 'run') return tl.tone === 'run' || tl.tone === 'wait'
        if (taskFilter === 'done') return isEnded(r.data)
        return true
      }),
    [allSortedTasks, taskFilter],
  )

  return (
    <>
      <div className="flex items-center justify-between gap-2 flex-wrap">
        <div className="flex items-center gap-1.5 flex-wrap">
          {[
            { id: 'all', label: '全部' },
            { id: 'you', label: '需要你处理' },
            { id: 'run', label: '运行/排队' },
            { id: 'done', label: '已结束' },
          ].map((f) => (
            <button
              key={f.id}
              type="button"
              onClick={() => setTaskFilter(f.id as typeof taskFilter)}
              className={`px-2.5 py-1 rounded-[var(--r-inset)] text-xs border transition-colors ${
                taskFilter === f.id
                  ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                  : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
              }`}
            >
              {f.label}
            </button>
          ))}
        </div>
        <button
          type="button"
          data-testid="tasks-dispatch-toggle"
          aria-expanded={dispatchOpen}
          title={localOnly ? '手动指定仓库或执行器派发后台任务（也可直接在项目行点 + 创建）' : '手动指定节点、仓库或执行器派发后台任务'}
          onClick={() => setDispatchOpen((v) => !v)}
          className="ut-btn-primary px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1"
        >
          <Icon name="plus" size={13} />
          <span>派个新活</span>
        </button>
      </div>

      <CompactDispatchBar
        open={dispatchOpen}
        onClose={() => setDispatchOpen(false)}
        onDispatched={openTask}
      />

      {/* Connected Execution Hosts Strip (collapsed into a quiet 1-line summary when all executors are healthy) */}
      {nodes.length > 0 ? (
        <div
          data-testid="tasks-executor-strip"
          data-expanded={executorsExpanded ? 'true' : 'false'}
          className="flex flex-col gap-2"
        >
          <button
            type="button"
            data-testid="tasks-executor-toggle"
            aria-expanded={executorsExpanded}
            onClick={() => setExecutorsManualOpen((prev) => !(prev ?? !allExecutorsHealthy))}
            className={`w-full px-3 py-2 rounded-[var(--r-inset)] border text-xs flex items-center justify-between gap-2 transition-colors ${
              allExecutorsHealthy
                ? 'border-[var(--border-subtle)] bg-[var(--bg-surface)] hover:border-[var(--border-strong)] text-[var(--ink-secondary)]'
                : 'border-[var(--status-warn)]/35 bg-[var(--status-pending-bg)] text-[var(--ink-primary)]'
            }`}
          >
            <span className="inline-flex items-center gap-2 min-w-0 truncate">
              <span
                className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                  allExecutorsHealthy ? 'bg-[var(--status-ok)]' : 'bg-[var(--status-warn)]'
                }`}
              />
              <span className="font-medium text-[var(--ink-primary)] shrink-0">
                {localOnly
                  ? allExecutorsHealthy
                    ? '本机执行器就绪'
                    : '本机执行器需检查'
                  : allExecutorsHealthy
                    ? `执行节点 ${nodeDatas.filter((d) => d.status === 'online').length}/${nodeDatas.length} 全部在线`
                    : `执行节点 ${nodeDatas.filter((d) => d.status === 'online').length}/${nodeDatas.length}（存在未就绪项）`}
              </span>
              {(() => {
                const runningTotal = nodeDatas.reduce((sum, d) => sum + (d.running || 0), 0)
                const readyKinds = Array.from(
                  new Set(
                    nodeDatas.flatMap((d) =>
                      agentProbesOf(d)
                        .filter((p) => p.available)
                        .map((p) => p.kind),
                    ),
                  ),
                )
                return (
                  <span className="text-[var(--ink-tertiary)] truncate">
                    {runningTotal > 0 ? `· 运行中 ${runningTotal}` : ''}
                    {readyKinds.length > 0 ? ` · ${readyKinds.join(' / ')}` : ''}
                  </span>
                )
              })()}
            </span>
            <span className="inline-flex items-center gap-1 text-[var(--ink-tertiary)] shrink-0">
              <span>{executorsExpanded ? '收起' : '展开详情'}</span>
              <Icon name={executorsExpanded ? 'chevronDown' : 'chevron'} size={11} />
            </span>
          </button>

          {executorsExpanded ? (
            <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-2.5">
              {nodes.map((n) => {
                const nd = n.data
                const online = nd.status === 'online'
                const probes = agentProbesOf(nd)
                const unavailable = probes.filter((p) => !p.available && p.reason)
                const quotas = quotaLines(nd)
                const hostLabel = displayExecutorHost(nd.id, nd.name, localOnly) ?? nd.name
                return (
                  <div key={nd.id} className="ut-card p-3 flex flex-col gap-1.5" data-testid={`work-node-card-${nd.id}`}>
                    <div className="flex items-center gap-2">
                      <span className={`w-2 h-2 rounded-full ${online ? 'bg-[var(--status-ok)]' : 'bg-[var(--ink-tertiary)]'}`} />
                      <span className="text-xs font-semibold text-[var(--ink-primary)] truncate" title={nd.name}>
                        {hostLabel}
                      </span>
                      <span className="ml-auto text-xs text-[var(--ink-tertiary)]">{nodeStatusText(nd.status)}</span>
                    </div>
                    <div className="text-xs text-[var(--ink-secondary)] flex flex-wrap gap-1.5">
                      <span>运行中 {nd.running}</span>
                      {nd.cleanable > 0 ? <span>· 可清理 {nd.cleanable}</span> : null}
                    </div>
                    {probes.length > 0 ? (
                      <div className="flex flex-wrap gap-1">
                        {probes.map((p) => (
                          <span
                            key={p.kind}
                            title={p.reason ?? p.bin ?? undefined}
                            className={`inline-flex items-center gap-1 px-1.5 py-0.5 rounded-[var(--r-micro)] font-mono text-xs border ${
                              p.available
                                ? 'border-[var(--status-ok)]/25 bg-[var(--status-online-bg)]/55 text-[var(--ink-primary)]'
                                : 'border-[var(--border-subtle)] bg-[var(--bg-subtle)]/70 text-[var(--ink-tertiary)]'
                            }`}
                          >
                            <span className={`w-1 h-1 rounded-full ${p.available ? 'bg-[var(--status-ok)]' : 'bg-[var(--status-warn)]'}`} />
                            <span>{p.kind}</span>
                            {!p.available ? <span className="font-sans text-xs text-[var(--status-warn)]">未就绪</span> : null}
                          </span>
                        ))}
                      </div>
                    ) : null}
                    {unavailable.length > 0 ? (
                      <div className="text-xs text-[var(--ink-tertiary)] line-clamp-2 leading-snug" title={unavailable.map((p) => `${p.kind}：${p.reason}`).join('\n')}>
                        {unavailable[0]!.kind}：{unavailable[0]!.reason}
                      </div>
                    ) : null}
                    {quotas.length > 0 ? (
                      <div className="text-xs text-[var(--ink-tertiary)]">{quotas[0]}</div>
                    ) : null}
                  </div>
                )
              })}
            </div>
          ) : null}
        </div>
      ) : null}

      {/* Clean Task List (clicking any row opens full-canvas Agent thread) */}
      {sortedTasks.length === 0 ? (
        <div className="ut-card p-8 text-center text-xs text-[var(--ink-tertiary)]">
          {localOnly ? '暂无符合条件的后台任务' : '暂无符合条件的任务'}
        </div>
      ) : (
        <div className="flex flex-col gap-2">
          {sortedTasks.map((r) => {
            const t = r.data
            const nodeName = nodeNameFor(t.node)
            const selected = selection?.kind === 'task' && selection.id === t.id
            return (
              <TaskStatusCapsule
                key={t.id}
                task={t}
                variant="row"
                nodeName={nodeName}
                selected={selected}
                onInspect={() => openTask(t.id)}
              />
            )
          })}
        </div>
      )}
    </>
  )
}
