// Lightweight inline Project assignment picker for ChatView & TaskThreadHeader (PD-08 M2, #308).
// Mirrors Hub §读5.1 rules via compatibleProjectsForEntry; lets uncategorized threads move into a Project in one click.
import { useMemo, useState } from 'react'
import type { Project, Task, Thread } from '../../../../../protocol/api/entities.ts'
import { toast } from '../../components/ui.tsx'
import { actions, store, w5 } from '../../conn/client.ts'
import { compatibleProjectsForEntry } from '../../lib/sidebar-topology.ts'

export function ThreadProjectPicker({
  thread,
  task = null,
  projects,
}: {
  thread?: Thread | null
  task?: Task | null
  projects: readonly Project[]
}) {
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState<string | null>(null)

  const currentProjectId = thread?.project_id ?? task?.project_id ?? null
  const isTask = Boolean(task) || thread?.kind === 'task'
  const canAssign = isTask
    ? Boolean(task || thread)
    : Boolean(thread && thread.lane !== 'console:main' && thread.lane !== 'feishu:dm:owner')

  const compatible = useMemo(
    () =>
      compatibleProjectsForEntry(
        {
          entryKind: isTask ? 'task' : 'thread',
          thread: thread ?? null,
          task,
          domain: thread?.domain === 'personal' ? 'personal' : 'work',
          canAssignProject: canAssign,
        },
        projects,
      ),
    [isTask, thread, task, canAssign, projects],
  )

  if (!canAssign) return null

  const currentProject = currentProjectId ? projects.find((p) => p.id === currentProjectId) : null
  const listed = currentProjectId != null && compatible.some((p) => p.id === currentProjectId)

  const handleMove = async (nextId: string | null) => {
    if (nextId === currentProjectId || busy) return
    setBusy(true)
    setErr(null)
    try {
      if (task) {
        const res = await w5.patchTask(task.id, { project_id: nextId })
        if (!res.ok) {
          setErr(res.error || '更新所属项目失败')
          return
        }
        const updated = (res.body as { task?: Task } | null)?.task
        if (updated) store.current('task', updated, res.seq)
        if (thread) {
          store.current('thread', { ...thread, project_id: nextId }, res.seq)
        }
      } else if (thread) {
        const res = await actions.patchThread(thread.id, { project_id: nextId })
        if (!res.ok) {
          setErr(res.error || '归入项目失败')
          return
        }
      }
      const targetName = nextId ? projects.find((p) => p.id === nextId)?.name : null
      toast.message(targetName ? `已归入项目「${targetName}」` : '已移回未归类')
    } finally {
      setBusy(false)
    }
  }

  return (
    <span className="inline-flex items-center gap-1.5 min-w-0">
      <select
        data-testid="thread-project-picker"
        aria-label="归属项目"
        title="归属项目"
        value={currentProjectId ?? ''}
        disabled={busy}
        onChange={(e) => void handleMove(e.target.value ? e.target.value : null)}
        className="max-w-[12rem] px-1.5 py-0.5 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-secondary)] hover:border-[var(--border-strong)] focus:outline-none focus:border-[var(--accent)] truncate"
      >
        <option value="">未归类</option>
        {currentProjectId && !listed && currentProject ? (
          <option value={currentProject.id}>{currentProject.name}（已归档）</option>
        ) : null}
        {compatible.map((p) => (
          <option key={p.id} value={p.id}>
            {p.name}
          </option>
        ))}
      </select>
      {err ? (
        <span className="text-xs text-[var(--status-danger)] truncate max-w-[10rem]" title={err}>
          {err}
        </span>
      ) : null}
    </span>
  )
}
