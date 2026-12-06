// Pure view-model helpers for live plan step checklists (#195).
// Plain TypeScript without JSX/React so `node --test` exercises every branch directly.
import type { Input, Item, Task } from '../../../../protocol/api/entities.ts'
import { normalizePlanSteps, type PlanStep, type PlanStepStatus } from '../../../../protocol/plan.ts'
import type { TimelineRow } from '../../../shared/src/store/store.ts'
import type { CapsuleStageInfo } from './task-capsule.ts'

export type PlanStepsTone = 'running' | 'done' | 'failed' | 'pending'

export type PlanStepsSummary = {
  steps: PlanStep[]
  total: number
  done: number
  inProgress: number
  failed: number
  skipped: number
  pending: number
  /** 1-based index of the highlighted active/failed step, or `done` count when settled/pending. */
  current: number
  /** Completion ratio in [0, 1] for subtle progress indicators (`done + skipped` over `total`). */
  progressRatio: number
  tone: PlanStepsTone
  activeStep: PlanStep | null
  /** Compact progress counter, e.g. `步骤 2/5`. */
  counterLabel: string
  /** Title segment following the counter, e.g. `正在核对协议变更` or `已全部完成`. */
  focusLabel: string
  /** Full single-line header for TaskStepsCard, e.g. `步骤 2/5 · 正在核对协议变更`. */
  headline: string
  /** Compact inline summary, e.g. `步骤 3/5：跑单测`. */
  shortLabel: string
}

export type TaskStepSubtitle = {
  text: string
  tone: PlanStepsTone
  glyph: string
}

export type ChatTimelineSegment =
  | { kind: 'row'; row: TimelineRow }
  | { kind: 'plan'; key: string; item: Item; steps: PlanStep[] }
  | { kind: 'tools'; key: string; items: Item[] }
  | { kind: 'tasks'; key: string; rows: TimelineRow[] }

/** Compact Unicode glyph for each canonical PlanStepStatus. */
export function stepGlyph(status: PlanStepStatus): '✓' | '●' | '○' | '✕' | '–' {
  switch (status) {
    case 'done':
      return '✓'
    case 'in_progress':
      return '●'
    case 'failed':
      return '✕'
    case 'skipped':
      return '–'
    case 'pending':
    default:
      return '○'
  }
}

/** Accessible Chinese label for each step status. */
export function stepStatusLabel(status: PlanStepStatus): string {
  switch (status) {
    case 'done':
      return '已完成'
    case 'in_progress':
      return '进行中'
    case 'failed':
      return '异常'
    case 'skipped':
      return '已跳过'
    case 'pending':
    default:
      return '待执行'
  }
}

/** Extract normalized PlanStep[] from a `run_items` `kind === 'plan'` item body. */
export function extractPlanSteps(body: unknown): PlanStep[] {
  if (Array.isArray(body)) return normalizePlanSteps(body)
  if (!body || typeof body !== 'object') return []
  const obj = body as Record<string, unknown>
  return normalizePlanSteps(obj.steps ?? obj.entries ?? obj.plan ?? obj.todos)
}

/** Summarize normalized steps into counts, tone, and compact single-line labels. Returns `null` when empty. */
export function summarizePlanSteps(
  rawSteps: readonly PlanStep[] | null | undefined,
): PlanStepsSummary | null {
  if (!rawSteps || rawSteps.length === 0) return null
  const steps = normalizePlanSteps(rawSteps)
  if (steps.length === 0) return null

  const total = steps.length
  let done = 0
  let inProgress = 0
  let failed = 0
  let skipped = 0
  let pending = 0
  let activeIdx = -1
  let failedIdx = -1
  let pendingIdx = -1

  for (let i = 0; i < total; i++) {
    const st = steps[i]!.status
    if (st === 'done') done++
    else if (st === 'in_progress') {
      inProgress++
      if (activeIdx === -1) activeIdx = i
    } else if (st === 'failed') {
      failed++
      if (failedIdx === -1) failedIdx = i
    } else if (st === 'skipped') {
      skipped++
    } else {
      pending++
      if (pendingIdx === -1) pendingIdx = i
    }
  }

  const progressRatio = Math.min(1, Math.max(0, (done + skipped) / total))

  if (activeIdx >= 0) {
    const activeStep = steps[activeIdx]!
    const current = activeIdx + 1
    const counterLabel = `步骤 ${current}/${total}`
    const focusLabel = activeStep.title
    return {
      steps,
      total,
      done,
      inProgress,
      failed,
      skipped,
      pending,
      current,
      progressRatio,
      tone: 'running',
      activeStep,
      counterLabel,
      focusLabel,
      headline: `${counterLabel} · ${focusLabel}`,
      shortLabel: `${counterLabel}：${focusLabel}`,
    }
  }

  if (failedIdx >= 0) {
    const activeStep = steps[failedIdx]!
    const current = failedIdx + 1
    const counterLabel = `步骤 ${current}/${total}`
    const focusLabel = `${activeStep.title}（异常）`
    return {
      steps,
      total,
      done,
      inProgress,
      failed,
      skipped,
      pending,
      current,
      progressRatio,
      tone: 'failed',
      activeStep,
      counterLabel,
      focusLabel,
      headline: `${counterLabel} · ${focusLabel}`,
      shortLabel: `${counterLabel}：${activeStep.title}`,
    }
  }

  if (pendingIdx === -1) {
    const counterLabel = `步骤 ${done}/${total}`
    const focusLabel = skipped > 0 ? `已完成（跳过 ${skipped}）` : '已全部完成'
    return {
      steps,
      total,
      done,
      inProgress,
      failed,
      skipped,
      pending,
      current: done,
      progressRatio: 1,
      tone: 'done',
      activeStep: null,
      counterLabel,
      focusLabel,
      headline: `${counterLabel} · ${focusLabel}`,
      shortLabel: skipped > 0 ? `已完成 ${done}/${total} 步（跳过 ${skipped}）` : counterLabel,
    }
  }

  const activeStep = steps[pendingIdx]!
  const counterLabel = `步骤 ${done}/${total}`
  const focusLabel = activeStep.title
  return {
    steps,
    total,
    done,
    inProgress,
    failed,
    skipped,
    pending,
    current: done,
    progressRatio,
    tone: 'pending',
    activeStep,
    counterLabel,
    focusLabel,
    headline: `${counterLabel} · ${focusLabel}`,
    shortLabel: `${counterLabel}：${focusLabel}`,
  }
}

/**
 * Format a compact single-line step subtitle for TaskStatusCapsule (both inline chat capsules and WorkView rows),
 * e.g. `运行中 · 步骤 3/5：跑单测`. Returns `null` when the task has no plan steps.
 */
export function formatTaskStepSubtitle(
  task: Pick<Task, 'steps'>,
  stageInfo: Pick<CapsuleStageInfo, 'stage' | 'label'>,
): TaskStepSubtitle | null {
  const summary = summarizePlanSteps(task.steps)
  if (!summary) return null

  if (summary.activeStep) {
    const glyph =
      summary.tone === 'running'
        ? stepGlyph('in_progress')
        : summary.tone === 'failed'
          ? stepGlyph('failed')
          : stepGlyph('pending')
    return {
      text: `${stageInfo.label} · ${summary.shortLabel}`,
      tone: summary.tone,
      glyph,
    }
  }

  if (stageInfo.stage === 'done') {
    const suffix =
      summary.skipped > 0
        ? `${summary.done}/${summary.total} 步（跳过 ${summary.skipped}）`
        : `步骤 ${summary.done}/${summary.total}`
    return {
      text: `${stageInfo.label} · ${suffix}`,
      tone: 'done',
      glyph: stepGlyph('done'),
    }
  }

  return {
    text: `${stageInfo.label} · ${summary.headline}`,
    tone: summary.tone,
    glyph: stepGlyph('done'),
  }
}

/**
 * The engine's wake-up for the conversation that dispatched a task (PD-04, hub tasks/engine-finish.ts
 * notifyOriginLaneOnTaskEnd): an instruction to the main agent, not something I said. The task's capsule already
 * shows the end and the agent's reply is the report, so the timeline leaves it out instead of drawing it as my bubble.
 */
export function isTaskWakeUp(inp: Pick<Input, 'kind' | 'source'>): boolean {
  return inp.kind === 'task' && inp.source === 'task_done'
}

/**
 * Group timeline rows into segments while hoisting each run's single `plan` item cleanly
 * above that run's WorkLog / output without splitting consecutive tool calls.
 */
export function buildTimelineSegments(rows: readonly TimelineRow[]): ChatTimelineSegment[] {
  const planByRun = new Map<string, { item: Item; steps: PlanStep[] }>()
  for (const row of rows) {
    if (row.entity !== 'item') continue
    const it = row.rec.data as Item
    if (it.kind !== 'plan') continue
    const steps = extractPlanSteps(it.body)
    if (steps.length > 0) {
      planByRun.set(it.run_id, { item: it, steps })
    }
  }

  const out: ChatTimelineSegment[] = []
  const emittedPlanRuns = new Set<string>()
  let toolBuf: Item[] = []
  let taskBuf: TimelineRow[] = []

  const flushTools = () => {
    if (toolBuf.length > 0) {
      out.push({ kind: 'tools', key: `tools-${toolBuf[0]!.id}`, items: toolBuf })
      toolBuf = []
    }
  }
  const flushTasks = () => {
    if (taskBuf.length > 0) {
      out.push({ kind: 'tasks', key: `tasks-${taskBuf[0]!.id}`, rows: taskBuf })
      taskBuf = []
    }
  }
  const emitRunPlanIfPending = (runId: string) => {
    const plan = planByRun.get(runId)
    if (!plan || emittedPlanRuns.has(runId)) return
    flushTools()
    flushTasks()
    out.push({ kind: 'plan', key: `plan-${plan.item.id}`, item: plan.item, steps: plan.steps })
    emittedPlanRuns.add(runId)
  }

  for (const row of rows) {
    if (row.entity === 'item') {
      const it = row.rec.data as Item
      if (it.kind === 'plan') {
        emitRunPlanIfPending(it.run_id)
        continue
      }
      emitRunPlanIfPending(it.run_id)
      if (it.kind === 'tool') {
        flushTasks()
        toolBuf.push(it)
      } else {
        flushTools()
        flushTasks()
        out.push({ kind: 'row', row })
      }
    } else if (row.entity === 'task') {
      flushTools()
      taskBuf.push(row)
    } else if (row.entity === 'input' && isTaskWakeUp(row.rec.data as Input)) {
      continue
    } else {
      flushTools()
      flushTasks()
      out.push({ kind: 'row', row })
    }
  }
  flushTools()
  flushTasks()
  return out
}
