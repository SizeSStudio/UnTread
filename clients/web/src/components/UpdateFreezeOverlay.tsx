import { useEffect, useState } from 'react'
import { Icon } from '../lib/icons.tsx'
import { ModalSheet, StatusPill } from './ui.tsx'

export type FreezeStepKey = 'download_verify' | 'stop_backup' | 'swap_restart' | 'verify_restore'

export type FreezeStepItem = {
  key: FreezeStepKey
  label: string
  description: string
}

export const FREEZE_STEPS: readonly FreezeStepItem[] = [
  { key: 'download_verify', label: '下载校验', description: '校验安装包完整性与 SHA-256 摘要' },
  { key: 'stop_backup', label: '停服备份', description: '安全落盘并备份当前主权数据' },
  { key: 'swap_restart', label: '替换重启', description: '原子替换程序文件并重新拉起服务' },
  { key: 'verify_restore', label: '校验恢复', description: '确认健康探针通过并恢复实时通道' },
]

export type BusyRunSummary = {
  id: string
  title: string
  role: string | null
  model: string | null
}

export type BusyTaskSummary = {
  id: string
  goal: string
  status: string
  agent: string | null
}

function formatElapsed(totalSeconds: number): string {
  const clamped = Math.max(0, Math.floor(totalSeconds))
  const mm = String(Math.floor(clamped / 60)).padStart(2, '0')
  const ss = String(clamped % 60).padStart(2, '0')
  return `${mm}:${ss}`
}

/**
 * Confirmation dialog shown before triggering an update/restart while active runs or queued/running tasks exist.
 * Lists all mid-flight work so the user never kills an in-progress run or local-hub task by mistake.
 */
export function UpdateBusyConfirmModal({
  open,
  targetVersion,
  localHubRunning,
  activeRuns,
  activeTasks,
  onCancel,
  onConfirm,
}: {
  open: boolean
  targetVersion: string | null
  localHubRunning: boolean
  activeRuns: readonly BusyRunSummary[]
  activeTasks: readonly BusyTaskSummary[]
  onCancel: () => void
  onConfirm: () => void
}) {
  const totalBusy = activeRuns.length + activeTasks.length

  return (
    <ModalSheet
      open={open}
      title={targetVersion ? `确认更新到 v${targetVersion}` : '确认开始更新并重启'}
      subtitle={
        totalBusy > 0
          ? `当前检测到 ${totalBusy} 项进行中的工作，更新重启过程会冻结界面并中断本机进程`
          : '进行中的工作已全部结束，现在可以安全执行更新与重启'
      }
      width="540px"
      onClose={onCancel}
    >
      <div data-testid="update-busy-modal" className="flex flex-col gap-4">
        {localHubRunning ? (
          <div
            data-testid="update-busy-localhub-warn"
            className="px-3.5 py-2.5 rounded-[var(--r-inset)] border border-[var(--status-warn)]/35 bg-[var(--status-pending-bg)] text-xs text-[var(--status-warn)] flex items-start gap-2 leading-relaxed"
          >
            <Icon name="alert" size={14} className="shrink-0 mt-0.5" />
            <span>
              本机内置主节点正在运行：继续更新并重启客户端将一并停止并重启本机主节点，以下未完成的对话与任务会被中断。
            </span>
          </div>
        ) : totalBusy > 0 ? (
          <div className="px-3.5 py-2.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/70 text-xs text-[var(--ink-secondary)] leading-relaxed">
            以下任务或对话仍处于活跃状态。更新替换期间界面将被锁定，建议等待完成或明确确认后再继续。
          </div>
        ) : (
          <div className="px-3.5 py-2.5 rounded-[var(--r-inset)] border border-[var(--status-ok)]/25 bg-[var(--status-online-bg)] text-xs text-[var(--status-ok)] flex items-center gap-2">
            <Icon name="check" size={14} className="shrink-0" />
            <span>所有活跃对话与任务均已收尾，可以安全更新并重启。</span>
          </div>
        )}

        {activeRuns.length > 0 ? (
          <div className="flex flex-col gap-1.5" data-testid="update-busy-runs">
            <div className="text-xs font-medium text-[var(--ink-secondary)]">
              进行中的对话轮次（{activeRuns.length}）
            </div>
            <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] divide-y divide-[var(--border-subtle)] overflow-hidden">
              {activeRuns.map((run) => (
                <div key={run.id} className="px-3 py-2 bg-[var(--bg-surface)] flex items-center justify-between gap-2 text-xs">
                  <div className="min-w-0 flex-1">
                    <div className="font-medium text-[var(--ink-primary)] truncate">{run.title}</div>
                    <div className="text-[var(--ink-tertiary)] font-mono truncate">
                      {[run.role, run.model].filter(Boolean).join(' · ') || run.id}
                    </div>
                  </div>
                  <StatusPill tone="accent" dot>运行中</StatusPill>
                </div>
              ))}
            </div>
          </div>
        ) : null}

        {activeTasks.length > 0 ? (
          <div className="flex flex-col gap-1.5" data-testid="update-busy-tasks">
            <div className="text-xs font-medium text-[var(--ink-secondary)]">
              活跃节点任务（{activeTasks.length}）
            </div>
            <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] divide-y divide-[var(--border-subtle)] overflow-hidden">
              {activeTasks.map((task) => (
                <div key={task.id} className="px-3 py-2 bg-[var(--bg-surface)] flex items-center justify-between gap-2 text-xs">
                  <div className="min-w-0 flex-1">
                    <div className="font-medium text-[var(--ink-primary)] truncate">{task.goal}</div>
                    {task.agent ? (
                      <div className="text-[var(--ink-tertiary)] font-mono truncate">{task.agent}</div>
                    ) : null}
                  </div>
                  <StatusPill tone={task.status === 'running' ? 'accent' : 'warn'} dot>
                    {task.status === 'running' ? '执行中' : '排队中'}
                  </StatusPill>
                </div>
              ))}
            </div>
          </div>
        ) : null}

        <div className="flex items-center justify-end gap-2 pt-2 border-t border-[var(--border-subtle)]">
          <button
            type="button"
            data-testid="update-busy-cancel"
            onClick={onCancel}
            className="ut-btn-ghost px-3 py-1.5 text-xs"
          >
            先等等
          </button>
          <button
            type="button"
            data-testid="update-busy-confirm"
            onClick={onConfirm}
            className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium"
          >
            {totalBusy > 0 ? '仍要更新并重启' : '立即更新并重启'}
          </button>
        </div>
      </div>
    </ModalSheet>
  )
}

/**
 * Non-dismissible fullscreen update freeze overlay (z-[500], Escape & backdrop click disabled).
 * Mounted during installer swap/ready or hub upgrade/restart so no conflicting writes occur mid-swap.
 */
export function UpdateFreezeOverlay({
  open,
  title = '正在更新并重启 UnTread',
  subtitle = '替换与备份期间界面已暂时锁定，请勿强制退出或写入新数据，完成后会自动恢复。',
  activeStep,
  versionLabel,
  progressPct,
  detail,
  canQuitAndInstall = false,
  onQuitAndInstall,
}: {
  open: boolean
  title?: string
  subtitle?: string
  activeStep: FreezeStepKey
  versionLabel?: string | null
  progressPct?: number | null
  detail?: string | null
  canQuitAndInstall?: boolean
  onQuitAndInstall?: () => void
}) {
  const [elapsedSeconds, setElapsedSeconds] = useState(0)

  useEffect(() => {
    if (!open) {
      setElapsedSeconds(0)
      return
    }
    const startedAt = Date.now()
    setElapsedSeconds(0)
    const timer = window.setInterval(() => {
      setElapsedSeconds(Math.max(0, Math.floor((Date.now() - startedAt) / 1000)))
    }, 1000)
    return () => window.clearInterval(timer)
  }, [open])

  // Hard-block Escape key while frozen so the modal cannot be dismissed mid-swap.
  useEffect(() => {
    if (!open) return
    const blockEscape = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault()
        e.stopPropagation()
      }
    }
    window.addEventListener('keydown', blockEscape, true)
    return () => window.removeEventListener('keydown', blockEscape, true)
  }, [open])

  if (!open) return null

  const activeIdx = Math.max(0, FREEZE_STEPS.findIndex((s) => s.key === activeStep))

  return (
    <div
      data-testid="update-freeze-overlay"
      role="alertdialog"
      aria-modal="true"
      aria-labelledby="update-freeze-title"
      aria-describedby="update-freeze-desc"
      onClick={(e) => {
        // Backdrop click is intentionally disabled while frozen.
        e.stopPropagation()
      }}
      className="fixed inset-0 z-[500] flex items-center justify-center bg-black/55 backdrop-blur-sm p-4 select-none"
    >
      <div
        onClick={(e) => e.stopPropagation()}
        className="ut-card w-full max-w-[460px] p-6 flex flex-col gap-5 shadow-[var(--shadow-lg)]"
      >
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-2 flex-wrap">
              <span className="w-2.5 h-2.5 rounded-full bg-[var(--accent)] ut-status-pulse shrink-0" />
              <h2 id="update-freeze-title" className="text-base font-semibold text-[var(--ink-primary)]">
                {title}
              </h2>
              {versionLabel ? (
                <StatusPill tone="accent">
                  <span className="font-mono">{versionLabel}</span>
                </StatusPill>
              ) : null}
            </div>
            <p id="update-freeze-desc" className="text-xs text-[var(--ink-secondary)] mt-1.5 leading-relaxed">
              {subtitle}
            </p>
          </div>
          <div
            data-testid="update-freeze-elapsed"
            className="shrink-0 inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-[var(--bg-subtle)] border border-[var(--border-subtle)] text-xs font-mono ut-num text-[var(--ink-secondary)]"
          >
            <Icon name="clock" size={12} />
            <span>{formatElapsed(elapsedSeconds)}</span>
          </div>
        </div>

        <ol data-testid="update-freeze-steps" className="flex flex-col gap-2">
          {FREEZE_STEPS.map((step, idx) => {
            const state = idx < activeIdx ? 'done' : idx === activeIdx ? 'active' : 'pending'
            return (
              <li
                key={step.key}
                data-testid={`update-freeze-step-${step.key}`}
                data-step-state={state}
                className={`px-3.5 py-2.5 rounded-[var(--r-inset)] border flex items-center gap-3 transition-colors ${
                  state === 'active'
                    ? 'border-[var(--accent)]/40 bg-[var(--accent-soft)]/50'
                    : state === 'done'
                      ? 'border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40'
                      : 'border-[var(--border-subtle)] bg-[var(--bg-surface)] opacity-60'
                }`}
              >
                <div
                  className={`w-6 h-6 rounded-full flex items-center justify-center shrink-0 text-xs font-mono ${
                    state === 'done'
                      ? 'bg-[var(--status-online-bg)] text-[var(--status-ok)]'
                      : state === 'active'
                        ? 'bg-[var(--accent)] text-[var(--accent-fg)]'
                        : 'bg-[var(--bg-track)] text-[var(--ink-tertiary)]'
                  }`}
                >
                  {state === 'done' ? <Icon name="check" size={13} /> : idx + 1}
                </div>
                <div className="min-w-0 flex-1">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-[13px] font-medium text-[var(--ink-primary)]">{step.label}</span>
                    <span className="text-xs text-[var(--ink-tertiary)]">
                      {state === 'done' ? '已完成' : state === 'active' ? '进行中…' : '等待中'}
                    </span>
                  </div>
                  <div className="text-xs text-[var(--ink-secondary)] mt-0.5">{step.description}</div>
                </div>
              </li>
            )
          })}
        </ol>

        {typeof progressPct === 'number' && Number.isFinite(progressPct) ? (
          <div className="flex flex-col gap-1">
            <div className="flex items-center justify-between text-xs text-[var(--ink-tertiary)] font-mono ut-num">
              <span>当前进度</span>
              <span>{Math.min(100, Math.max(0, Math.round(progressPct)))}%</span>
            </div>
            <div className="h-1.5 w-full rounded-full bg-[var(--bg-track)] overflow-hidden">
              <div
                className="h-full rounded-full bg-[var(--accent)] transition-[width] duration-300"
                style={{ width: `${Math.min(100, Math.max(0, progressPct))}%` }}
              />
            </div>
          </div>
        ) : null}

        {detail ? (
          <div className="px-3 py-2 rounded-[var(--r-inset)] bg-[var(--bg-subtle)] text-xs text-[var(--ink-secondary)] leading-relaxed">
            {detail}
          </div>
        ) : null}

        {canQuitAndInstall && onQuitAndInstall ? (
          <div className="flex items-center justify-end gap-2 pt-1 border-t border-[var(--border-subtle)]">
            <button
              type="button"
              data-testid="update-freeze-quit-install"
              onClick={onQuitAndInstall}
              className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium"
            >
              立即完成安装并重启
            </button>
          </div>
        ) : null}
      </div>
    </div>
  )
}
