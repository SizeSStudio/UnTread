// Lightweight collapsible live plan steps strip (#195).
// - `variant="inline"`: matches #194 borderless WorkLog style in ChatTimeline (single-line header, thin left rail on expand).
// - `variant="inspector"`: clean quiet checklist card pinned at the top of TaskInspector.
// Zero empty placeholder when no steps are present; strictly plain React text rendering (no raw HTML).
import { useMemo, useState } from 'react'
import type { PlanStep, PlanStepStatus } from '../../../../protocol/plan.ts'
import { Icon } from '../lib/icons.tsx'
import {
  stepGlyph,
  stepStatusLabel,
  summarizePlanSteps,
  type PlanStepsTone,
} from '../lib/task-steps.ts'

export type TaskStepsCardProps = {
  steps: readonly PlanStep[] | null | undefined
  variant?: 'inline' | 'inspector'
  defaultExpanded?: boolean
  testId?: string
}

function dotToneClass(tone: PlanStepsTone): string {
  switch (tone) {
    case 'running':
      return 'bg-[var(--accent)] animate-pulse'
    case 'failed':
      return 'bg-[var(--status-danger)]'
    case 'done':
      return 'bg-[var(--status-ok)]/80'
    case 'pending':
    default:
      return 'bg-[var(--ink-tertiary)]/65'
  }
}

function headerToneClass(tone: PlanStepsTone): string {
  switch (tone) {
    case 'running':
      return 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
    case 'failed':
      return 'text-[var(--status-danger)]/90 hover:text-[var(--status-danger)]'
    case 'done':
    case 'pending':
    default:
      return 'text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)]'
  }
}

function glyphToneClass(status: PlanStepStatus): string {
  switch (status) {
    case 'done':
      return 'text-[var(--status-ok)]'
    case 'in_progress':
      return 'text-[var(--accent)] animate-pulse'
    case 'failed':
      return 'text-[var(--status-danger)]'
    case 'skipped':
      return 'text-[var(--ink-tertiary)]/65'
    case 'pending':
    default:
      return 'text-[var(--ink-tertiary)]'
  }
}

function stepTextClass(status: PlanStepStatus): string {
  switch (status) {
    case 'in_progress':
      return 'text-[var(--ink-primary)] font-medium'
    case 'failed':
      return 'text-[var(--status-danger)]'
    case 'done':
      return 'text-[var(--ink-tertiary)]'
    case 'skipped':
      return 'text-[var(--ink-tertiary)] line-through decoration-[var(--ink-tertiary)]/50'
    case 'pending':
    default:
      return 'text-[var(--ink-secondary)]'
  }
}

function progressBarClass(tone: PlanStepsTone): string {
  if (tone === 'done') return 'bg-[var(--status-ok)]'
  if (tone === 'failed') return 'bg-[var(--status-danger)]'
  return 'bg-[var(--accent)]'
}

export function TaskStepsCard({
  steps,
  variant = 'inline',
  defaultExpanded = variant === 'inspector',
  testId = 'task-steps-card',
}: TaskStepsCardProps) {
  const [expanded, setExpanded] = useState(defaultExpanded)
  const summary = useMemo(() => summarizePlanSteps(steps), [steps])

  if (!summary) return null

  const normalizedSteps = summary.steps

  if (variant === 'inspector') {
    return (
      <div
        data-testid={testId}
        data-variant="inspector"
        data-tone={summary.tone}
        className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3 py-2.5 flex flex-col gap-2"
      >
        <button
          type="button"
          data-testid="task-steps-toggle"
          aria-expanded={expanded}
          onClick={() => setExpanded((v) => !v)}
          className="w-full flex items-center gap-2 text-left text-xs min-w-0 group/plan"
        >
          <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${dotToneClass(summary.tone)}`} />
          <span className="font-mono ut-num text-[var(--ink-primary)] font-medium shrink-0">
            {summary.counterLabel}
          </span>
          <span className="text-[var(--ink-tertiary)] shrink-0">·</span>
          <span
            title={summary.focusLabel}
            className={`truncate min-w-0 flex-1 ${
              summary.tone === 'failed'
                ? 'text-[var(--status-danger)]'
                : summary.tone === 'running'
                  ? 'text-[var(--ink-primary)]'
                  : 'text-[var(--ink-secondary)]'
            }`}
          >
            {summary.focusLabel}
          </span>
          <Icon
            name="chevron"
            size={12}
            className={`text-[var(--ink-tertiary)] shrink-0 transition-transform duration-150 ${
              expanded ? 'rotate-90' : 'opacity-70 group-hover/plan:opacity-100'
            }`}
          />
        </button>

        {/* Quiet hairline progress track */}
        <div className="h-[2.5px] w-full rounded-full bg-[var(--bg-track)] overflow-hidden">
          <div
            className={`h-full rounded-full transition-all duration-200 ${progressBarClass(summary.tone)}`}
            style={{ width: `${Math.round(summary.progressRatio * 100)}%` }}
          />
        </div>

        {expanded ? (
          <ol
            data-testid="task-steps-list"
            className="m-0 p-0 list-none flex flex-col gap-1.5 pt-0.5"
          >
            {normalizedSteps.map((step, idx) => (
              <li
                key={`${idx}-${step.title}`}
                data-testid={`task-step-${idx}`}
                data-status={step.status}
                className="flex items-start gap-2 text-xs leading-snug min-w-0"
              >
                <span
                  aria-label={stepStatusLabel(step.status)}
                  title={stepStatusLabel(step.status)}
                  className={`w-3.5 text-center font-mono text-xs leading-[1.35] shrink-0 select-none ${glyphToneClass(
                    step.status,
                  )}`}
                >
                  {stepGlyph(step.status)}
                </span>
                <span className={`min-w-0 flex-1 break-words ${stepTextClass(step.status)}`}>
                  {step.title}
                </span>
              </li>
            ))}
          </ol>
        ) : null}
      </div>
    )
  }

  // Inline borderless variant matching #194 ToolActionsGroup WorkLog
  return (
    <div
      data-testid={testId}
      data-variant="inline"
      data-tone={summary.tone}
      className="my-1.5"
    >
      <button
        type="button"
        data-testid="task-steps-toggle"
        aria-expanded={expanded}
        onClick={() => setExpanded((v) => !v)}
        className={`group/plan inline-flex max-w-full items-center gap-1.5 py-0.5 px-1 -ml-1 text-left text-xs rounded-[var(--r-micro)] transition-colors ${headerToneClass(
          summary.tone,
        )}`}
      >
        <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${dotToneClass(summary.tone)}`} />
        <span className="font-mono ut-num shrink-0">{summary.counterLabel}</span>
        <span className="opacity-60 shrink-0">·</span>
        <span title={summary.focusLabel} className="truncate min-w-0">
          {summary.focusLabel}
        </span>
        <Icon
          name="chevron"
          size={12}
          className={`text-[var(--ink-tertiary)] shrink-0 transition-transform duration-150 ${
            expanded ? 'rotate-90' : 'opacity-70 group-hover/plan:opacity-100'
          }`}
        />
      </button>

      {expanded ? (
        <ol
          data-testid="task-steps-list"
          className="m-0 mt-1 ml-[3px] pl-3 list-none border-l border-[var(--border-strong)]/60 flex flex-col gap-1"
        >
          {normalizedSteps.map((step, idx) => (
            <li
              key={`${idx}-${step.title}`}
              data-testid={`task-step-${idx}`}
              data-status={step.status}
              className="flex items-start gap-2 text-xs leading-snug min-w-0 py-0.5"
            >
              <span
                aria-label={stepStatusLabel(step.status)}
                title={stepStatusLabel(step.status)}
                className={`w-3.5 text-center font-mono text-xs leading-[1.35] shrink-0 select-none ${glyphToneClass(
                  step.status,
                )}`}
              >
                {stepGlyph(step.status)}
              </span>
              <span className={`min-w-0 flex-1 break-words ${stepTextClass(step.status)}`}>
                {step.title}
              </span>
            </li>
          ))}
        </ol>
      ) : null}
    </div>
  )
}
