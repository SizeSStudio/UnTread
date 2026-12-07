// Full-canvas header & lightweight coding-UI summary strip for background Agent threads (`kind === 'task'`).
// Strictly lightweight (PD-08 / PD-06): shows Project breadcrumb, executor status, live TaskStepsCard,
// inline waiting approval card, changed-files chips that open Diff in right-hand ArtifactInspector,
// and stop/cancel controls — never embeds Monaco or a terminal emulator.
import { useEffect, useMemo, useState } from 'react'
import type { Project, Task, Thread } from '../../../../../protocol/api/entities.ts'
import { classifyLink } from '../../../../shared/src/render/links.ts'
import { can, taskLine } from '../../../../shared/src/task/status.ts'
import { ApprovalCard } from '../../components/ApprovalCard.tsx'
import { TaskStepsCard } from '../../components/TaskStepsCard.tsx'
import { toast } from '../../components/ui.tsx'
import { actions, store } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { RefusalBanner, useTarget } from '../../lib/runtime.tsx'
import { formatExecutorChipLabel } from '../../lib/sidebar-topology.ts'
import {
  capsuleStage,
  displayExecutorHost,
  extractTaskLinks,
  formatCiBadge,
  formatTaskDuration,
  isLocalOnlyNodes,
  shortRepoName,
} from '../../lib/task-capsule.ts'
import type { InspectorSelection } from '../../lib/workbench.ts'
import { useLinkGate } from '../../shell/LinkGate.tsx'
import { useEntity, useList } from '../../store/hooks.ts'
import { ThreadProjectPicker } from './ThreadProjectPicker.tsx'

export function TaskThreadHeader({
  task,
  thread,
  projects,
  onSelect,
}: {
  task: Task
  thread?: Thread | null
  projects: readonly Project[]
  onSelect: (sel: InspectorSelection) => void
}) {
  const askLink = useLinkGate()
  const nodes = useList(store, 'node')
  const waitingApproval = useEntity(store, 'approval', task.waiting_approval ?? undefined)?.data
  const { busy, refusal } = useTarget(`task:${task.id}`)
  const [confirmCancel, setConfirmCancel] = useState(false)
  const [approvalExpanded, setApprovalExpanded] = useState(false)

  useEffect(() => {
    setConfirmCancel(false)
    setApprovalExpanded(false)
  }, [task.id, task.status, task.waiting_approval])

  const localOnly = useMemo(() => isLocalOnlyNodes(nodes.map((n) => n.data)), [nodes])
  const rawNodeName = task.node ? nodes.find((n) => n.data.id === task.node)?.data.name ?? task.node : undefined
  const hostLabel = displayExecutorHost(task.node, rawNodeName, localOnly)
  const execLabel = formatExecutorChipLabel(task.agent) ?? 'Agent'
  const stageInfo = capsuleStage(task, hostLabel ?? undefined)
  const line = taskLine(task, hostLabel ?? undefined)
  const perms = can(task)
  const duration = formatTaskDuration(task)
  const repoLabel = shortRepoName(task.repo)
  const links = useMemo(() => extractTaskLinks(task, 4), [task])

  const projectId = thread?.project_id ?? task.project_id ?? null
  const project = projectId ? projects.find((p) => p.id === projectId) ?? null : null

  const diffFiles = task.diff_stat?.files ?? []
  const hasDiff = Boolean(task.diff_blob || diffFiles.length > 0)

  const openDiffArtifact = () => {
    onSelect({
      kind: 'artifact',
      id: `task-diff:${task.id}`,
      name: `代码改动 · ${task.id.slice(0, 8)}.diff`,
      mime: 'text/x-diff',
      size: task.diff_blob?.size,
      blobRef: task.diff_blob?.ref,
      contentKind: 'diff',
      backTo: { kind: 'task', id: task.id },
    })
  }

  const stageDotCls =
    stageInfo.stage === 'running'
      ? 'ut-status-pulse bg-[var(--status-ok)] text-[var(--status-ok)]'
      : stageInfo.stage === 'waiting_you'
        ? 'bg-[var(--status-warn)] ring-2 ring-[var(--status-warn)]/25'
        : stageInfo.stage === 'failed'
          ? 'bg-[var(--status-danger)]'
          : stageInfo.stage === 'done'
            ? 'bg-[var(--status-ok)]'
            : 'bg-[var(--ink-tertiary)]'

  return (
    <div
      data-testid="task-canvas-header"
      data-task-id={task.id}
      data-task-stage={stageInfo.stage}
      className="shrink-0 border-b border-[var(--border-subtle)] bg-[var(--bg-canvas)]/95"
    >
      {/* Row 1: Spacious Breadcrumb + Compact Status Pill & Controls */}
      <div className="px-5 py-2.5 flex items-center justify-between gap-3">
        <div className="flex items-center gap-2 min-w-0 flex-1">
          <span className="text-xs text-[var(--ink-tertiary)] shrink-0">
            {project ? project.name : '未归类'}
          </span>
          <span className="text-xs text-[var(--border-strong)] shrink-0">/</span>
          <h2
            data-testid="task-canvas-title"
            className="text-sm font-semibold text-[var(--ink-primary)] truncate"
            title={task.goal}
          >
            {task.goal}
          </h2>
        </div>

        <div className="flex items-center gap-1.5 shrink-0">
          <span
            data-testid="task-canvas-status-pill"
            className="inline-flex items-center gap-1.5 px-2 py-0.5 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-secondary)]"
            title={line.detail ?? undefined}
          >
            <span className={`inline-block w-[7px] h-[7px] rounded-full shrink-0 ${stageDotCls}`} />
            <span className="font-medium text-[var(--ink-primary)]">{line.label}</span>
            <span className="text-[var(--ink-tertiary)]">·</span>
            <span className="font-mono text-[var(--accent)]">{execLabel}</span>
            {hostLabel ? <span className="hidden md:inline text-[var(--ink-tertiary)]">· {hostLabel}</span> : null}
            {duration ? <span className="font-mono ut-num text-[var(--ink-tertiary)]">· {duration}</span> : null}
          </span>

          {perms.stop ? (
            <button
              type="button"
              data-testid="task-canvas-stop"
              disabled={Boolean(busy)}
              onClick={() =>
                void actions.stopTask(task.id).then((r) => {
                  if (r.ok) toast.message('已暂停这一轮任务')
                })
              }
              className="ut-btn-ghost px-2 py-1 text-xs"
            >
              暂停
            </button>
          ) : null}

          {perms.cancel ? (
            confirmCancel ? (
              <span className="inline-flex items-center gap-1">
                <button
                  type="button"
                  data-testid="task-canvas-cancel-confirm"
                  disabled={Boolean(busy)}
                  onClick={() => {
                    setConfirmCancel(false)
                    void actions.cancelTask(task.id).then((r) => {
                      if (r.ok) toast.message('任务已取消')
                    })
                  }}
                  className="px-2 py-1 rounded-[var(--r-btn)] bg-[var(--status-danger)] text-white text-xs font-medium disabled:opacity-50"
                >
                  确认取消
                </button>
                <button
                  type="button"
                  onClick={() => setConfirmCancel(false)}
                  className="ut-btn-ghost px-2 py-1 text-xs"
                >
                  保留
                </button>
              </span>
            ) : (
              <button
                type="button"
                data-testid="task-canvas-cancel"
                disabled={Boolean(busy)}
                onClick={() => setConfirmCancel(true)}
                className="ut-btn-ghost px-2 py-1 text-xs text-[var(--ink-secondary)] hover:text-[var(--status-danger)]"
              >
                取消任务
              </button>
            )
          ) : null}
        </div>
      </div>

      {/* Row 2: Compact Context Strip (Project picker, repo, queued steers, changed files diff summary, PRs) */}
      <div className="px-5 pb-2.5 flex flex-col gap-2">
        <div className="mx-auto w-full max-w-[780px] flex flex-col gap-2">
          {refusal ? <RefusalBanner op={refusal} /> : null}

          {/* Waiting Approval Banner: jumps directly to the timeline's card without duplicating it, or expands inline if off-timeline */}
          {task.waiting_approval ? (
            <div
              data-testid="task-waiting-approval"
              className="rounded-[var(--r-inset)] border border-[var(--status-warn)]/40 bg-[var(--status-pending-bg)]/85 overflow-hidden"
            >
              <div className="px-3.5 py-2 flex items-center justify-between gap-2 text-xs">
                <div className="flex items-center gap-2 min-w-0">
                  <span className="w-2 h-2 rounded-full bg-[var(--status-warn)] shrink-0" />
                  <span className="font-medium text-[var(--status-warn)] shrink-0">任务正在等你点头</span>
                  <span className="text-[var(--ink-secondary)] truncate">
                    {waitingApproval?.title || `审批 #${task.waiting_approval}`}
                  </span>
                </div>
                <button
                  type="button"
                  data-testid="task-waiting-approval-open"
                  onClick={() => {
                    const timelineCard = document.querySelector<HTMLElement>(
                      `[data-testid="chat-timeline-scroll"] [data-testid="approval-card-${CSS.escape(task.waiting_approval!)}"]`,
                    )
                    if (timelineCard) {
                      setApprovalExpanded(false)
                      timelineCard.scrollIntoView({ behavior: 'smooth', block: 'center' })
                      timelineCard.focus({ preventScroll: true })
                      return
                    }
                    if (waitingApproval) setApprovalExpanded((v) => !v)
                    else onSelect({ kind: 'approval', id: task.waiting_approval! })
                  }}
                  className="ut-btn-primary px-2.5 py-1 text-xs font-medium shrink-0"
                >
                  {approvalExpanded ? '收起' : '立即处理'}
                </button>
              </div>
              {approvalExpanded && waitingApproval ? (
                <div className="px-3 pb-3 pt-1 border-t border-[var(--status-warn)]/20 bg-[var(--bg-canvas)]/95">
                  <ApprovalCard
                    approval={waitingApproval}
                    compact
                    onInspect={() => onSelect({ kind: 'approval', id: waitingApproval.id })}
                  />
                </div>
              ) : null}
            </div>
          ) : null}

          {/* Live Steps Capsule */}
          {task.steps?.length ? (
            <TaskStepsCard
              steps={task.steps}
              variant="inline"
              testId="task-canvas-steps"
            />
          ) : null}

          {/* Lightweight Coding Summary: Project assignment + repo + changed files chips + Diff trigger + PR links */}
          <div
            data-testid="task-canvas-diff-summary"
            className="flex items-center flex-wrap gap-1.5 text-xs"
          >
            <ThreadProjectPicker thread={thread} task={task} projects={projects} />

            {repoLabel ? (
              <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] text-[var(--ink-secondary)] font-mono">
                <Icon name="folder" size={11} className="text-[var(--ink-tertiary)]" />
                <span>{repoLabel}</span>
              </span>
            ) : null}

            {task.queued_steers && task.queued_steers > 0 ? (
              <span className="px-2 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)] font-medium ut-num">
                已排队 {task.queued_steers} 条插话
              </span>
            ) : null}

            {diffFiles.slice(0, 4).map((f) => (
              <button
                key={f.path}
                type="button"
                onClick={openDiffArtifact}
                title={`查看改动：${f.path}`}
                className="inline-flex items-center gap-1 px-2 py-0.5 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] hover:border-[var(--accent)]/45 text-[var(--ink-secondary)] font-mono transition-colors max-w-[220px]"
              >
                <span className="truncate">{f.path.split('/').pop() || f.path}</span>
                <span className="text-[var(--status-ok)] ut-num shrink-0">+{f.added}</span>
                <span className="text-[var(--status-danger)] ut-num shrink-0">-{f.removed}</span>
              </button>
            ))}
            {diffFiles.length > 4 ? (
              <button
                type="button"
                onClick={openDiffArtifact}
                className="px-2 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] ut-num"
              >
                +{diffFiles.length - 4} 个文件
              </button>
            ) : null}

            {hasDiff ? (
              <button
                type="button"
                data-testid="task-canvas-diff-btn"
                onClick={openDiffArtifact}
                className="inline-flex items-center gap-1 px-2 py-0.5 rounded-[var(--r-micro)] border border-[var(--accent)]/30 bg-[var(--accent-soft)] text-[var(--accent)] font-medium hover:opacity-90 transition-opacity"
              >
                <Icon name="git" size={12} />
                <span>
                  查看改动
                  {task.diff_stat
                    ? ` (+${task.diff_stat.added} -${task.diff_stat.removed})`
                    : ''}
                </span>
              </button>
            ) : null}

            {links.map((lk) => {
              const ci = formatCiBadge(lk.ci)
              return (
                <button
                  key={lk.url}
                  type="button"
                  onClick={() => askLink(classifyLink(lk.url), lk.label)}
                  className="inline-flex items-center gap-1 px-2 py-0.5 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] hover:border-[var(--border-strong)] text-[var(--ink-secondary)] transition-colors"
                >
                  <Icon name="external" size={11} />
                  <span className="font-mono">{lk.label}</span>
                  {ci ? (
                    <span
                      className={
                        ci.tone === 'ok'
                          ? 'text-[var(--status-ok)]'
                          : ci.tone === 'danger'
                            ? 'text-[var(--status-danger)]'
                            : 'text-[var(--status-warn)]'
                      }
                    >
                      {ci.text}
                    </span>
                  ) : null}
                </button>
              )
            })}
          </div>
        </div>
      </div>
    </div>
  )
}
