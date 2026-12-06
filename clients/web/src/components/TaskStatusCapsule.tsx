// Compact task / Issue status capsule (#126 / US-22).
// Keeps coding UI strictly light: shows stage, goal, executor, node/repo, elapsed time,
// file count + added/removed line totals, safe LinkGate PR/Issue chips, and an inspector trigger.
// Never embeds code editors, file trees, or full diff hunks.
import { useEffect, useMemo, useState } from 'react'
import type { Task } from '../../../../protocol/api/entities.ts'
import { classifyLink } from '../../../shared/src/render/links.ts'
import { Icon } from '../lib/icons.tsx'
import { fmtTime } from '../lib/runtime.tsx'
import {
  capsuleStage,
  extractTaskLinks,
  formatCiBadge,
  formatTaskDuration,
  shortRepoName,
  type CapsuleStage,
} from '../lib/task-capsule.ts'
import { formatTaskStepSubtitle } from '../lib/task-steps.ts'
import { useLinkGate } from '../shell/LinkGate.tsx'

export type TaskStatusCapsuleProps = {
  task: Task
  variant: 'inline' | 'row'
  nodeName?: string
  selected?: boolean
  /** Omit outer vertical margin when rendered inside a grouped concurrent batch container. */
  compact?: boolean
  onInspect: () => void
}

function stageBadgeClass(stage: CapsuleStage, label: string): string {
  switch (stage) {
    case 'waiting_you':
      return 'bg-[var(--status-warn)]/14 text-[var(--status-warn)] border-[var(--status-warn)]/30'
    case 'running':
      return 'bg-[var(--accent-soft)] text-[var(--accent)] border-[var(--accent)]/25'
    case 'done':
      if (label === '已取消') {
        return 'bg-[var(--bg-subtle)] text-[var(--ink-tertiary)] border-[var(--border-subtle)]'
      }
      return 'bg-[var(--status-online-bg)] text-[var(--status-ok)] border-[var(--status-ok)]/25'
    case 'failed':
      return 'bg-[var(--status-danger-bg)] text-[var(--status-danger)] border-[var(--status-danger)]/25'
    case 'queued':
    default:
      return 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)] border-[var(--border-subtle)]'
  }
}

function ciPillClass(tone: 'ok' | 'danger' | 'warn'): string {
  if (tone === 'ok') return 'text-[var(--status-ok)]'
  if (tone === 'danger') return 'text-[var(--status-danger)]'
  return 'text-[var(--status-warn)]'
}

export function TaskStatusCapsule({
  task,
  variant,
  nodeName,
  selected = false,
  compact = false,
  onInspect,
}: TaskStatusCapsuleProps) {
  const askLink = useLinkGate()
  const stageInfo = useMemo(() => capsuleStage(task, nodeName), [task, nodeName])
  const stepSubtitle = useMemo(() => formatTaskStepSubtitle(task, stageInfo), [task, stageInfo])
  const links = useMemo(() => extractTaskLinks(task), [task])
  const repoLabel = useMemo(() => shortRepoName(task.repo), [task.repo])

  const [nowMs, setNowMs] = useState(() => Date.now())
  useEffect(() => {
    if (stageInfo.stage !== 'running' || task.started == null) return
    setNowMs(Date.now())
    const timer = window.setInterval(() => setNowMs(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [stageInfo.stage, task.started])

  const duration = formatTaskDuration(task, nowMs)
  const displayNode = nodeName || task.node || null
  const diffStat = task.diff_stat ?? null

  let seenPr = 0
  let seenIssue = 0

  return (
    <div
      data-testid={`task-capsule-${task.id}`}
      data-variant={variant}
      onClick={onInspect}
      className={`ut-card ut-card-hover w-full text-left flex flex-col gap-1.5 cursor-pointer transition-colors ${
        variant === 'inline' ? (compact ? 'px-3.5 py-2.5' : 'my-2 px-3.5 py-2.5') : 'px-3.5 py-3'
      } ${selected ? 'border-[var(--accent)] ring-1 ring-[var(--accent)]/30' : ''}`}
    >
      {/* Row 1: Stage badge + Goal title + Safe PR/Issue chips + Inspect button */}
      <div className="flex items-center gap-2 min-w-0">
        <span
          data-testid={`task-capsule-stage-${task.id}`}
          data-stage={stageInfo.stage}
          className={`inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full border text-xs font-medium shrink-0 ${stageBadgeClass(
            stageInfo.stage,
            stageInfo.label,
          )}`}
        >
          {stageInfo.pulse ? (
            <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
          ) : null}
          <span>{stageInfo.label}</span>
        </span>

        <span
          title={task.goal}
          className="text-[13.5px] font-medium text-[var(--ink-primary)] truncate flex-1 min-w-0"
        >
          {task.goal}
        </span>

        <div className="flex items-center gap-1.5 shrink-0">
          {links.map((link) => {
            const idx = link.kind === 'pr' ? seenPr++ : seenIssue++
            const testId =
              idx === 0
                ? `task-capsule-${link.kind}-${task.id}`
                : `task-capsule-${link.kind}-${task.id}-${idx}`
            const ciBadge = link.kind === 'pr' ? formatCiBadge(link.ci) : null
            return (
              <button
                key={`${link.kind}-${link.url}`}
                type="button"
                data-testid={testId}
                title={`安全确认后打开 ${link.label}`}
                onClick={(e) => {
                  e.stopPropagation()
                  askLink(classifyLink(link.url), link.label)
                }}
                className="inline-flex items-center gap-1 px-2 py-0.5 rounded-full border border-[var(--border-subtle)] bg-[var(--bg-surface)] hover:border-[var(--accent)]/45 hover:text-[var(--accent)] text-xs text-[var(--ink-secondary)] transition-colors"
              >
                <Icon name={link.kind === 'pr' ? 'git' : 'external'} size={11} />
                <span className="font-mono">{link.label}</span>
                {ciBadge ? (
                  <span className={`font-mono text-xs ${ciPillClass(ciBadge.tone)}`}>
                    {ciBadge.text}
                  </span>
                ) : null}
              </button>
            )
          })}

          <button
            type="button"
            data-testid={`task-capsule-inspect-${task.id}`}
            onClick={(e) => {
              e.stopPropagation()
              onInspect()
            }}
            className="inline-flex items-center gap-0.5 px-2 py-0.5 rounded-[var(--r-micro)] text-xs text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
          >
            <span>查看详情</span>
            <Icon name="chevron" size={11} />
          </button>
        </div>
      </div>

      {/* Optional single-line live step progress subtitle (#195; zero placeholder when no steps) */}
      {stepSubtitle ? (
        <div
          data-testid={`task-capsule-steps-${task.id}`}
          title={stepSubtitle.text}
          className="flex items-center gap-1.5 text-xs text-[var(--ink-secondary)] min-w-0"
        >
          <span
            aria-hidden="true"
            className={`font-mono text-[11px] shrink-0 ${
              stepSubtitle.tone === 'running'
                ? 'text-[var(--accent)] animate-pulse'
                : stepSubtitle.tone === 'failed'
                  ? 'text-[var(--status-danger)]'
                  : stepSubtitle.tone === 'done'
                    ? 'text-[var(--status-ok)]'
                    : 'text-[var(--ink-tertiary)]'
            }`}
          >
            {stepSubtitle.glyph}
          </span>
          <span className="truncate min-w-0">{stepSubtitle.text}</span>
        </div>
      ) : null}

      {/* Row 2: Light metadata (executor, node, repo, duration, compact file/line counts) */}
      <div className="flex items-center gap-2 flex-wrap text-xs text-[var(--ink-tertiary)]">
        {task.agent ? (
          <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] font-mono text-xs text-[var(--ink-secondary)]">
            {task.agent}
          </span>
        ) : null}
        {displayNode ? <span className="truncate max-w-[140px]">{displayNode}</span> : null}
        {repoLabel ? (
          <span className="font-mono truncate max-w-[180px]" title={task.repo ?? undefined}>
            {repoLabel}
          </span>
        ) : null}
        {duration ? (
          <span className="ut-num inline-flex items-center gap-1">
            <Icon name="clock" size={10} />
            <span>{duration}</span>
          </span>
        ) : null}
        {diffStat ? (
          <span
            data-testid={`task-capsule-diffstat-${task.id}`}
            className="ut-num inline-flex items-center gap-1 font-mono text-xs text-[var(--ink-secondary)]"
          >
            <span>{diffStat.files.length} 文件</span>
            <span className="text-[var(--status-ok)]">+{diffStat.added}</span>
            <span className="text-[var(--status-danger)]">−{diffStat.removed}</span>
          </span>
        ) : null}
        {variant === 'row' ? (
          <span className="ml-auto ut-num shrink-0">{fmtTime(task.ts)}</span>
        ) : null}
      </div>

      {/* Optional single-line quiet status detail when waiting on user or failed */}
      {stageInfo.detail && (stageInfo.stage === 'waiting_you' || stageInfo.stage === 'failed') ? (
        <div
          className={`text-xs leading-snug truncate ${
            stageInfo.stage === 'failed' ? 'text-[var(--status-danger)]' : 'text-[var(--status-warn)]'
          }`}
        >
          {stageInfo.detail}
        </div>
      ) : null}
    </div>
  )
}
