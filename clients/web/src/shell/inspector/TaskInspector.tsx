import { useEffect, useMemo, useState } from 'react'
import { actions, conn, store } from '../../conn/client.ts'
import { pullBlob } from '../../../../shared/src/html/pull.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { classifyLink } from '../../../../shared/src/render/links.ts'
import { decodeText, DIFF_MAX, shaOf, splitDiff } from '../../../../shared/src/task/diff.ts'
import { can, isEnded, steerHint, steerOutcome, taskLine } from '../../../../shared/src/task/status.ts'
import { useEntity, useList, useTimeline } from '../../store/hooks.ts'
import { fmtBytes } from '../../components/chat/attachments.ts'
import { Icon } from '../../lib/icons.tsx'
import { TaskStepsCard } from '../../components/TaskStepsCard.tsx'
import { toast } from '../../components/toast.tsx'
import { fmtTime, RefusalBanner, useTarget } from '../../lib/runtime.tsx'
import { displayExecutorHost, isLocalOnlyNodes } from '../../lib/task-capsule.ts'
import type { InspectorSelection } from '../../lib/workbench.ts'
import { DiffView } from '../../render/DiffView.tsx'
import { HtmlArtifactBar } from '../../views/chat/ChatMessageItems.tsx'
import { useLinkGate } from '../LinkGate.tsx'
import {
  artifactModeLabel,
  classifyArtifact,
  extractTaskArtifacts,
} from './artifact-helpers.ts'
import { SectionLabel } from './SectionLabel.tsx'

export function TaskInspector({ id, onSelect }: { id: string; onSelect: (sel: InspectorSelection) => void }) {
  const askLink = useLinkGate()
  const rec = useEntity(store, 'task', id)
  const task = rec?.data
  const nodes = useList(store, 'node')
  const localOnly = useMemo(() => isLocalOnlyNodes(nodes.map((n) => n.data)), [nodes])
  const rawNodeName = task?.node ? nodes.find((n) => n.data.id === task.node)?.data.name ?? task.node : undefined
  const nodeName = displayExecutorHost(task?.node, rawNodeName, localOnly) ?? undefined
  const { rows } = useTimeline(store, task ? `task:${task.id}` : undefined)
  const { busy, refusal } = useTarget(`task:${id}`)

  const [steerText, setSteerText] = useState('')
  const [steerNote, setSteerNote] = useState<string | null>(null)
  const [diffText, setDiffText] = useState<string | null>(null)
  const [loadingDiff, setLoadingDiff] = useState(false)
  const [diffErr, setDiffErr] = useState<string | null>(null)
  const [confirmCancel, setConfirmCancel] = useState(false)

  useEffect(() => {
    setConfirmCancel(false)
  }, [id, task?.status])

  const diffSha = shaOf(task?.diff_blob?.ref)
  useEffect(() => {
    setDiffText(null)
    setDiffErr(null)
    if (!diffSha) return
    let active = true
    setLoadingDiff(true)
    void pullBlob(diffSha, DIFF_MAX, { request: (m, p, o) => conn.request(m, p, o) }).then((r) => {
      if (!active) return
      setLoadingDiff(false)
      if (r.ok) setDiffText(decodeText(r.bytes))
      else setDiffErr(r.error)
    })
    return () => { active = false }
  }, [diffSha])

  const parsedDiff = useMemo(() => (diffText ? splitDiff(diffText) : null), [diffText])
  const taskArtifacts = useMemo(
    () => (task ? extractTaskArtifacts(task, rows) : []),
    [task, rows],
  )

  if (!task) return <div className="p-4 text-xs text-[var(--ink-tertiary)]">未找到任务 #{id}</div>

  const line = taskLine(task, nodeName)
  const perms = can(task)

  const sendSteer = async () => {
    const t = steerText.trim()
    if (!t || task.status === 'cancelled') return
    setSteerText('')
    const r = await actions.steerTask(task.id, t)
    if (r.ok) setSteerNote(steerOutcome(r.body as { applied?: unknown; queued?: unknown }))
  }

  return (
    <div className="flex flex-col gap-4">
      <div>
        <div className="flex items-center gap-2 mb-1.5">
          <span className="px-2 py-0.5 rounded-[var(--r-micro)] text-xs font-medium bg-[var(--accent-soft)] text-[var(--accent)]">
            {line.label}
          </span>
          {task.agent ? <span className="font-mono text-xs text-[var(--ink-tertiary)]">{task.agent}</span> : null}
          {nodeName ? <span className="text-xs text-[var(--ink-tertiary)]">@{nodeName}</span> : null}
        </div>
        <h3 className="text-[14px] font-semibold leading-snug text-[var(--ink-primary)] break-words">{task.goal}</h3>
        {line.detail ? <p className="text-xs text-[var(--ink-secondary)] mt-1 leading-relaxed">{line.detail}</p> : null}
        {task.repo ? <div className="mt-1.5 font-mono text-xs text-[var(--ink-tertiary)] truncate">{task.repo}</div> : null}
        {task.queued_steers && task.queued_steers > 0 ? (
          <div className="mt-1.5 inline-flex items-center gap-1 px-2 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-xs text-[var(--accent)]">
            <span>已排队 {task.queued_steers} 条插话</span>
          </div>
        ) : null}
      </div>

      {/* Live Plan Steps Checklist (#195; zero placeholder when no steps) */}
      {task.steps?.length ? (
        <TaskStepsCard
          steps={task.steps}
          variant="inspector"
          defaultExpanded
          testId="task-inspector-steps"
        />
      ) : null}

      {/* Waiting Approval Jump */}
      {task.waiting_approval ? (
        <div
          data-testid="task-waiting-approval"
          className="p-3 rounded-[var(--r-inset)] border border-[var(--status-warn)]/35 bg-[var(--status-pending-bg)] flex items-center justify-between gap-2 text-xs"
        >
          <div className="min-w-0">
            <div className="font-medium text-[var(--status-warn)]">任务正在等你点头</div>
            <div className="text-xs text-[var(--ink-secondary)] mt-0.5">审批 #{task.waiting_approval}</div>
          </div>
          <button
            type="button"
            data-testid="task-waiting-approval-open"
            onClick={() => onSelect({ kind: 'approval', id: task.waiting_approval! })}
            className="ut-btn-primary px-2.5 py-1 text-xs font-medium shrink-0"
          >
            立即处理
          </button>
        </div>
      ) : null}

      {/* Controls */}
      <div className="flex flex-wrap items-center gap-1.5">
        {perms.stop ? (
          <button
            type="button"
            disabled={Boolean(busy)}
            onClick={() =>
              void actions.stopTask(task.id).then((r) => {
                if (r.ok) toast.message('已暂停这一轮任务')
              })
            }
            className="ut-btn-ghost px-2.5 py-1 text-xs"
          >
            暂停这一轮
          </button>
        ) : null}
        {perms.cancel ? (
          confirmCancel ? (
            <div className="ut-reveal flex items-center gap-1.5 flex-wrap">
              <span className="text-xs text-[var(--status-danger)]">确认取消任务？</span>
              <button
                type="button"
                data-testid="task-cancel-confirm"
                disabled={Boolean(busy)}
                onClick={() => {
                  setConfirmCancel(false)
                  void actions.cancelTask(task.id).then((r) => {
                    if (r.ok) toast.message('任务已取消')
                  })
                }}
                className="px-2.5 py-1 rounded-[var(--r-btn)] bg-[var(--status-danger)] text-white text-xs font-medium disabled:opacity-50"
              >
                确认
              </button>
              <button
                type="button"
                onClick={() => setConfirmCancel(false)}
                className="ut-btn-ghost px-2 py-1 text-xs"
              >
                取消
              </button>
            </div>
          ) : (
            <button
              type="button"
              data-testid="task-cancel-btn"
              disabled={Boolean(busy)}
              onClick={() => setConfirmCancel(true)}
              className="ut-btn-ghost px-2.5 py-1 text-xs text-[var(--status-danger)]"
            >
              取消任务
            </button>
          )
        ) : null}
      </div>
      <RefusalBanner op={refusal} />

      {/* Steer */}
      {task.status !== 'cancelled' ? (
        <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/50 p-2.5">
          <div className="text-xs text-[var(--ink-tertiary)] mb-1.5">{steerHint(task)}</div>
          <div className="flex gap-1.5">
            <input
              type="text"
              value={steerText}
              onChange={(e) => setSteerText(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) void sendSteer()
              }}
              placeholder={isEnded(task) ? '接着这个 session 再说一句…' : '给执行中的任务插一句…'}
              className="flex-1 min-w-0 px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs focus:outline-none focus:border-[var(--accent)]"
            />
            <button
              type="button"
              disabled={!steerText.trim()}
              onClick={() => void sendSteer()}
              className="ut-btn-primary px-2.5 py-1.5 text-xs font-medium shrink-0"
            >
              发送
            </button>
          </div>
          {steerNote ? <div className="mt-1.5 text-xs text-[var(--accent)]">{steerNote}</div> : null}
        </div>
      ) : null}

      {/* Pull Requests & CI */}
      {task.prs?.length ? (
        <div data-testid="task-prs">
          <SectionLabel>关联 Pull Request ({task.prs.length})</SectionLabel>
          <div className="flex flex-col gap-1.5">
            {task.prs.map((pr) => {
              const ciTone =
                pr.ci === 'green'
                  ? 'bg-[var(--status-online-bg)] text-[var(--status-ok)]'
                  : pr.ci === 'red'
                    ? 'bg-[var(--status-danger-bg)] text-[var(--status-danger)]'
                    : 'bg-[var(--bg-subtle)] text-[var(--ink-tertiary)]'
              return (
                <div
                  key={pr.id}
                  className="p-2.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] flex items-center justify-between gap-2 text-xs"
                >
                  <div className="min-w-0">
                    <div className="flex items-center gap-1.5 flex-wrap">
                      <span className="font-mono font-medium text-[var(--ink-primary)]">
                        {pr.number ? `#${pr.number}` : 'PR'}
                      </span>
                      <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] text-xs text-[var(--ink-secondary)]">
                        {pr.state}
                      </span>
                      {pr.ci && pr.ci !== 'none' ? (
                        <span className={`px-1.5 py-0.5 rounded-[var(--r-micro)] text-xs font-mono ${ciTone}`}>
                          CI:{pr.ci}{pr.red_streak > 1 ? ` ×${pr.red_streak}` : ''}
                        </span>
                      ) : null}
                    </div>
                    {pr.branch ? (
                      <div className="font-mono text-xs text-[var(--ink-tertiary)] truncate mt-0.5">{pr.branch}</div>
                    ) : null}
                  </div>
                  <button
                    type="button"
                    onClick={() => askLink(classifyLink(pr.url), pr.number ? `PR #${pr.number}` : pr.url)}
                    className="ut-btn-sec px-2 py-1 text-xs inline-flex items-center gap-1 shrink-0"
                  >
                    <Icon name="external" size={11} />
                    <span>打开</span>
                  </button>
                </div>
              )
            })}
          </div>
        </div>
      ) : null}

      {/* Sessions */}
      {task.sessions?.length ? (
        <div data-testid="task-sessions">
          <SectionLabel>执行会话 ({task.sessions.length})</SectionLabel>
          <div className="flex flex-col gap-1.5">
            {task.sessions.map((s, idx) => (
              <div
                key={`${s.session_ref}-${idx}`}
                className="px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs"
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="font-mono font-medium text-[var(--ink-primary)] truncate">
                    {s.agent}@{s.node}
                  </span>
                  <span className="text-xs font-mono text-[var(--ink-tertiary)] shrink-0">
                    {s.proc} · {fmtTime(s.opened_at)}
                  </span>
                </div>
                {s.workdir ? (
                  <div className="font-mono text-xs text-[var(--ink-tertiary)] truncate mt-0.5">{s.workdir}</div>
                ) : null}
              </div>
            ))}
          </div>
        </div>
      ) : null}

      {/* Worktrees cleanup */}
      {task.worktrees?.some((w) => w.state === 'cleanable') ? (
        <div>
          <SectionLabel>可清理工作树</SectionLabel>
          <div className="flex flex-col gap-1.5">
            {task.worktrees
              .filter((w) => w.state === 'cleanable')
              .map((w) => (
                <div key={w.path} className="flex items-center justify-between gap-2 px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs">
                  <span className="font-mono truncate">{w.branch}</span>
                  <button
                    type="button"
                    onClick={() => void actions.cleanupWorktree(w.node, w.path)}
                    className="ut-btn-ghost px-2 py-0.5 text-xs shrink-0"
                  >
                    清理目录
                  </button>
                </div>
              ))}
          </div>
        </div>
      ) : null}

      {/* Diff */}
      {task.diff_blob || parsedDiff ? (
        <div>
          <div className="flex items-center justify-between gap-2 mb-1.5">
            <div className="text-xs font-medium text-[var(--ink-tertiary)] tracking-wide uppercase">代码改动</div>
            <button
              type="button"
              data-testid="task-diff-preview-btn"
              onClick={() =>
                onSelect({
                  kind: 'artifact',
                  id: `task-diff:${task.id}`,
                  name: `代码改动 · ${task.id.slice(0, 8)}.diff`,
                  mime: 'text/x-diff',
                  size:
                    task.diff_blob?.size ??
                    (diffText ? new TextEncoder().encode(diffText).byteLength : undefined),
                  blobRef: task.diff_blob?.ref,
                  contentKind: 'diff',
                  inlineText: diffText ?? undefined,
                  backTo: { kind: 'task', id: task.id },
                })
              }
              className="ut-btn-ghost px-2 py-0.5 text-xs inline-flex items-center gap-1 text-[var(--accent)] shrink-0"
            >
              <Icon name="inspector" size={12} />
              <span>在预览中展开</span>
            </button>
          </div>
          {loadingDiff ? (
            <div className="text-xs text-[var(--ink-tertiary)] py-2">正在拉取差异…</div>
          ) : diffErr ? (
            <div className="text-xs text-[var(--status-danger)] py-2">{diffErr}</div>
          ) : parsedDiff ? (
            <DiffView diff={parsedDiff} />
          ) : null}
        </div>
      ) : null}

      {/* Task Artifacts (Markdown / text / code / safe images in right-pane ArtifactInspector; HTML strictly external) */}
      {taskArtifacts.length > 0 ? (
        <div data-testid="task-artifacts">
          <SectionLabel>任务产出 ({taskArtifacts.length})</SectionLabel>
          <div className="flex flex-col gap-1.5">
            {taskArtifacts.map((entry, idx) => {
              if (entry.kind === 'html') {
                return <HtmlArtifactBar key={entry.id} item={entry.item} />
              }
              const cls = classifyArtifact({
                name: entry.artifact.name,
                mime: entry.artifact.mime,
                contentKind: entry.artifact.contentKind,
              })
              const iconName =
                cls.mode === 'image'
                  ? 'image'
                  : cls.mode === 'diff'
                    ? 'git'
                    : cls.mode === 'code'
                      ? 'terminal'
                      : cls.mode === 'blocked_svg'
                        ? 'shield'
                        : 'file'
              return (
                <button
                  key={entry.artifact.id}
                  type="button"
                  data-testid={`task-artifact-${idx}`}
                  onClick={() => onSelect(entry.artifact)}
                  className="w-full px-2.5 py-2 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] hover:border-[var(--accent)]/45 hover:bg-[var(--bg-surface-hover)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent-ring)] transition-colors text-left flex items-center gap-2 text-xs"
                >
                  <Icon name={iconName} size={13} className="text-[var(--accent)] shrink-0" />
                  <div className="min-w-0 flex-1">
                    <div className="truncate font-medium text-[var(--ink-primary)]">{entry.artifact.name}</div>
                    <div className="mt-0.5 flex items-center gap-1.5 text-[11px] text-[var(--ink-tertiary)]">
                      <span>{artifactModeLabel(cls)}</span>
                      {typeof entry.artifact.size === 'number' && entry.artifact.size > 0 ? (
                        <span className="ut-num">· {fmtBytes(entry.artifact.size)}</span>
                      ) : null}
                    </div>
                  </div>
                  <Icon name="chevron" size={12} className="text-[var(--ink-tertiary)] shrink-0" />
                </button>
              )
            })}
          </div>
        </div>
      ) : null}

      {/* Recent Steps */}
      <div>
        <SectionLabel>执行记录 ({rows.length})</SectionLabel>
        {rows.length === 0 ? (
          <div className="text-xs text-[var(--ink-tertiary)]">暂无步骤记录</div>
        ) : (
          <div className="flex flex-col gap-1.5">
            {rows.slice(-15).map((r) => {
              const d = r.rec.data as Record<string, unknown>
              const label =
                r.entity === 'input'
                  ? String(d.text ?? '')
                  : r.entity === 'item'
                    ? `${String(d.name ?? d.kind ?? '步骤')} · ${String(d.status ?? '')}`
                    : `${r.entity} #${r.id}`
              return (
                <div key={`${r.entity}-${r.id}`} className="px-2.5 py-1.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/60 text-xs text-[var(--ink-secondary)] break-words">
                  <div className="flex items-center justify-between gap-2 text-xs text-[var(--ink-tertiary)] mb-0.5">
                    <span className="font-mono">{r.entity}</span>
                    <span className="ut-num">{fmtTime(r.ts)}</span>
                  </div>
                  <div className="line-clamp-3">{label}</div>
                </div>
              )
            })}
          </div>
        )}
      </div>
    </div>
  )
}
