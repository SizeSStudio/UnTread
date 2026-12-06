import { useCallback, useEffect, useMemo, useState } from 'react'
import type { Node, Task, TaskDep } from '../../../../../protocol/api/entities.ts'
import type { TaskPatchReq } from '../../../../../protocol/api/tasks.ts'
import type { Rec } from '../../../../shared/src/store/store.ts'
import { agentProbesOf, isEnded, nodeStatusText, quotaLines, taskLine, taskRank } from '../../../../shared/src/task/status.ts'
import { CompactDispatchBar } from '../../components/CompactDispatchBar.tsx'
import { TaskStatusCapsule } from '../../components/TaskStatusCapsule.tsx'
import { KanbanBoard, type KanbanColumnDef, type KanbanMoveResult } from '../../components/board/KanbanBoard.tsx'
import { PlanDagView, type PlanDagNode, type PlanDagTone } from '../../components/board/PlanDagView.tsx'
import { toast } from '../../components/ui.tsx'
import { store, w5 } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { capsuleStage, displayExecutorHost, formatTaskDuration, isLocalOnlyNodes, shortRepoName } from '../../lib/task-capsule.ts'
import { formatTaskStepSubtitle } from '../../lib/task-steps.ts'
import type { InspectorSelection } from '../../lib/workbench.ts'

export const WORK_TASKS_VIEW_KEY = 'ut.workTasksView'
export const WORK_TASKS_BOARD_FOLD_KEY = 'ut.workTasksBoardFold'

export type TasksViewMode = 'list' | 'board' | 'plan'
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

function taskToneForDag(t: Task): PlanDagTone {
  const col = inferTaskBoardColumn(t)
  switch (col) {
    case 'done':
    case 'in_review':
      return 'ok'
    case 'running':
      return 'accent'
    case 'waiting':
      return 'warn'
    case 'failed_cancelled':
      return 'danger'
    case 'queued':
    default:
      return 'neutral'
  }
}

function readPersistedTasksView(): TasksViewMode {
  try {
    const raw = localStorage.getItem(WORK_TASKS_VIEW_KEY)
    if (raw === 'list' || raw === 'board' || raw === 'plan') return raw
  } catch {
    /* ignore */
  }
  return 'list'
}

export function TasksTab({
  tasks,
  nodes,
  reads,
  selection,
  onSelect,
}: {
  tasks: Rec<'task'>[]
  nodes: Rec<'node'>[]
  reads: Rec<'read'>[]
  selection: InspectorSelection
  onSelect: (sel: InspectorSelection) => void
}) {
  const [taskFilter, setTaskFilter] = useState<'all' | 'you' | 'run' | 'done'>('all')
  const [viewMode, setViewModeState] = useState<TasksViewMode>(readPersistedTasksView)
  const [dispatchOpen, setDispatchOpen] = useState(false)
  const [executorsManualOpen, setExecutorsManualOpen] = useState<boolean | null>(null)
  const [depOverrides, setDepOverrides] = useState<Record<string, TaskDep[]>>({})
  const nodeDatas = useMemo(() => nodes.map((n) => n.data), [nodes])
  const localOnly = useMemo(() => isLocalOnlyNodes(nodeDatas), [nodeDatas])
  const allExecutorsHealthy = useMemo(() => areAllExecutorsHealthy(nodeDatas), [nodeDatas])
  const executorsExpanded = executorsManualOpen ?? !allExecutorsHealthy

  const setViewMode = useCallback((next: TasksViewMode) => {
    setViewModeState(next)
    try {
      localStorage.setItem(WORK_TASKS_VIEW_KEY, next)
    } catch {
      /* ignore */
    }
  }, [])

  const nodeNameFor = useCallback(
    (nodeId: string | null | undefined): string | undefined => {
      if (!nodeId) return undefined
      const rawName = nodes.find((n) => n.data.id === nodeId)?.data.name ?? nodeId
      return displayExecutorHost(nodeId, rawName, localOnly) ?? undefined
    },
    [nodes, localOnly],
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

  const boardTasks = useMemo(() => allSortedTasks.map((r) => r.data), [allSortedTasks])
  const taskById = useMemo(() => new Map(boardTasks.map((t) => [t.id, t])), [boardTasks])

  // Clear local dep overrides once store task data reflects the updated depends_on.
  useEffect(() => {
    setDepOverrides((prev) => {
      const keys = Object.keys(prev)
      if (keys.length === 0) return prev
      let changed = false
      const next = { ...prev }
      for (const id of keys) {
        const live = taskById.get(id)
        if (!live) {
          delete next[id]
          changed = true
          continue
        }
        const liveKey = (live.depends_on ?? []).map((d) => d.task_id).sort().join(',')
        const ovKey = next[id]!.map((d) => d.task_id).sort().join(',')
        if (liveKey === ovKey) {
          delete next[id]
          changed = true
        }
      }
      return changed ? next : prev
    })
  }, [taskById])

  const handleMoveTaskColumn = useCallback(
    async (task: Task, targetCol: TaskBoardColumn): Promise<KanbanMoveResult> => {
      const patch = taskPatchForBoardColumn(task, targetCol)
      try {
        const res = await w5.patchTask(task.id, patch)
        if (res.ok) {
          const updated = (res.body as { task?: Task } | null)?.task
          if (updated) store.current('task', updated, res.seq)
          return { ok: true }
        }
        return { ok: false, error: res.error || `任务流转被拒绝（HTTP ${res.status}）` }
      } catch (e) {
        return { ok: false, error: e instanceof Error ? e.message : '连接中断，无法更新任务状态' }
      }
    },
    [],
  )

  const patchTaskDeps = useCallback(
    async (toId: string, nextDeps: TaskDep[], okMsg: string) => {
      setDepOverrides((prev) => ({ ...prev, [toId]: nextDeps }))
      try {
        const res = await w5.patchTask(toId, { depends_on: nextDeps })
        if (res.ok) {
          const updated = (res.body as { task?: Task } | null)?.task
          if (updated) store.current('task', updated, res.seq)
          toast.success(okMsg)
          return { ok: true }
        }
        setDepOverrides((prev) => {
          const next = { ...prev }
          delete next[toId]
          return next
        })
        return { ok: false, error: res.error || `更新依赖失败（HTTP ${res.status}）` }
      } catch (e) {
        setDepOverrides((prev) => {
          const next = { ...prev }
          delete next[toId]
          return next
        })
        return { ok: false, error: e instanceof Error ? e.message : '连接中断，无法更新依赖' }
      }
    },
    [],
  )

  const handleAddTaskDep = useCallback(
    async (fromId: string, toId: string) => {
      const target = taskById.get(toId)
      if (!target) return { ok: false, error: '未找到目标任务' }
      const existing = depOverrides[toId] ?? target.depends_on ?? []
      if (existing.some((d) => d.task_id === fromId)) return { ok: true }
      const nextDeps: TaskDep[] = [...existing, { task_id: fromId, require_done: true }]
      return patchTaskDeps(toId, nextDeps, '已建立任务依赖关系')
    },
    [taskById, depOverrides, patchTaskDeps],
  )

  const handleRemoveTaskDep = useCallback(
    async (fromId: string, toId: string) => {
      const target = taskById.get(toId)
      if (!target) return { ok: false, error: '未找到目标任务' }
      const existing = depOverrides[toId] ?? target.depends_on ?? []
      const nextDeps = existing.filter((d) => d.task_id !== fromId)
      return patchTaskDeps(toId, nextDeps, '已移除任务依赖关系')
    },
    [taskById, depOverrides, patchTaskDeps],
  )

  const dagNodes: PlanDagNode[] = useMemo(() => {
    const activeTasks = [...boardTasks]
      .filter((t) => t.status !== 'cancelled')
      .sort((a, b) => a.ts - b.ts || a.id.localeCompare(b.id))
    return activeTasks.map((t) => {
      const nName = nodeNameFor(t.node)
      const stageInfo = capsuleStage(t, nName)
      const stepSub = formatTaskStepSubtitle(t, stageInfo)
      const repo = shortRepoName(t.repo)
      const dur = formatTaskDuration(t)
      const deps = depOverrides[t.id] ?? t.depends_on ?? []
      const statusLabel = t.review_state === 'in_review' ? '待验收' : stageInfo.label
      const subParts = [stepSub?.text, repo, dur].filter((x): x is string => Boolean(x))
      return {
        id: t.id,
        title: t.goal,
        subtitle: subParts.join(' · ') || undefined,
        status: statusLabel,
        statusTone: taskToneForDag(t),
        dependsOn: deps.map((d) => d.task_id),
        parentId: t.parent_id ?? undefined,
        badge: t.room_id ? '作战室' : (t.agent ?? undefined),
      }
    })
  }, [boardTasks, depOverrides, nodeNameFor])

  return (
    <>
      <div className="flex items-center justify-between gap-2 flex-wrap">
        <div className="flex items-center gap-1.5 flex-wrap">
          {/* Segmented View Switcher: 列表 | 看板 | 计划图 (DAG) */}
          <div
            role="group"
            aria-label="任务视图模式"
            data-testid="tasks-view-switcher"
            className="inline-flex items-center p-0.5 rounded-[var(--r-inset)] bg-[var(--bg-track)] border border-[var(--border-subtle)]"
          >
            {([
              { id: 'list', label: '列表' },
              { id: 'board', label: '看板' },
              { id: 'plan', label: '计划图 (DAG)' },
            ] as const).map((v) => (
              <button
                key={v.id}
                type="button"
                data-testid={`tasks-view-${v.id}`}
                aria-pressed={viewMode === v.id}
                onClick={() => setViewMode(v.id)}
                className={`px-2.5 py-0.5 rounded-[6px] text-xs transition-colors ${
                  viewMode === v.id
                    ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)]'
                    : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
                }`}
              >
                {v.label}
              </button>
            ))}
          </div>

          {viewMode === 'list' ? (
            <>
              <span className="w-px self-stretch bg-[var(--border-subtle)] mx-0.5" />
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
            </>
          ) : null}
        </div>
        <button
          type="button"
          data-testid="tasks-dispatch-toggle"
          aria-expanded={dispatchOpen}
          title={localOnly ? '手动指定仓库或执行器派发后台任务（日常可直接和助手对话派活）' : '手动指定节点、仓库或执行器派发后台任务'}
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
        onDispatched={(id) => onSelect({ kind: 'task', id })}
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

      {/* Tasks Surface: Board | Plan DAG | List */}
      {viewMode === 'board' ? (
        <KanbanBoard
          boardId="tasks"
          columns={TASK_BOARD_COLUMNS}
          items={boardTasks}
          getItemId={(t) => t.id}
          getColumnId={inferTaskBoardColumn}
          persistFoldKey={WORK_TASKS_BOARD_FOLD_KEY}
          emptyBoardHint={localOnly ? '暂无后台任务，点击「派个新活」或直接对话派发。' : '暂无任务，点击「派个新活」开始。'}
          onCardClick={(t) => onSelect({ kind: 'task', id: t.id })}
          onMoveItem={handleMoveTaskColumn}
          renderCard={(t) => {
            const nName = nodeNameFor(t.node)
            const stageInfo = capsuleStage(t, nName)
            const stepSub = formatTaskStepSubtitle(t, stageInfo)
            const repo = shortRepoName(t.repo)
            const dur = formatTaskDuration(t)
            const depsCount = (t.depends_on ?? []).length
            return (
              <div className="flex flex-col gap-1.5 min-w-0">
                <div className="flex items-center justify-between gap-1.5">
                  <span className="inline-flex items-center gap-1 text-[11px] font-medium text-[var(--ink-secondary)] min-w-0 truncate">
                    {stageInfo.pulse ? (
                      <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse shrink-0" />
                    ) : null}
                    <span className="truncate">{t.review_state === 'in_review' ? '待验收' : stageInfo.label}</span>
                  </span>
                  {t.agent ? (
                    <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] font-mono text-[10.5px] text-[var(--ink-secondary)] shrink-0">
                      {t.agent}
                    </span>
                  ) : null}
                </div>
                <div className="text-[13px] font-medium text-[var(--ink-primary)] line-clamp-2 leading-snug" title={t.goal}>
                  {t.goal}
                </div>
                {stepSub ? (
                  <div className="text-[11px] text-[var(--ink-secondary)] truncate" title={stepSub.text}>
                    {stepSub.glyph} {stepSub.text}
                  </div>
                ) : null}
                <div className="flex items-center gap-1.5 flex-wrap text-[11px] text-[var(--ink-tertiary)]">
                  {repo ? <span className="font-mono truncate max-w-[120px]">{repo}</span> : null}
                  {nName ? <span className="truncate max-w-[90px]">· {nName}</span> : null}
                  {dur ? <span className="ut-num">· {dur}</span> : null}
                  {depsCount > 0 ? (
                    <span className="inline-flex items-center gap-0.5 text-[var(--accent)] ut-num">
                      <Icon name="git" size={10} />
                      <span>{depsCount} 依赖</span>
                    </span>
                  ) : null}
                  {t.room_id ? (
                    <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)] text-[10px]">
                      作战室
                    </span>
                  ) : null}
                </div>
              </div>
            )
          }}
        />
      ) : viewMode === 'plan' ? (
        <PlanDagView
          viewId="tasks"
          nodes={dagNodes}
          selectedId={selection?.kind === 'task' ? selection.id : null}
          onSelectNode={(id) => onSelect({ kind: 'task', id })}
          onAddDependency={handleAddTaskDep}
          onRemoveDependency={handleRemoveTaskDep}
          connectLabel="连线设依赖"
          edgeNoun="任务依赖"
          emptyHint={localOnly ? '暂无可编排的后台任务。' : '暂无可编排的依赖任务。'}
        />
      ) : sortedTasks.length === 0 ? (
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
                onInspect={() => onSelect({ kind: 'task', id: t.id })}
              />
            )
          })}
        </div>
      )}
    </>
  )
}

