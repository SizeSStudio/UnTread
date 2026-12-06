// #160: file the open thread under a mainline / 子事 (or take it out) from the chat header — PATCH /api/v1/threads/:id
// matter_id. Only console threads move; the hub refuses the rest, and a work thread never goes under a personal matter.
import { useMemo, useState } from 'react'
import type { Matter, Thread } from '../../../../../protocol/api/entities.ts'
import { actions } from '../../conn/client.ts'
import { buildMatterPickerGroups } from '../../lib/matter-detail.ts'

export const canRefileThread = (t: Thread) => t.lane.startsWith('console:t:') && (t.kind === 'general' || t.kind === 'matter')

export function ThreadMatterPicker({ thread, matters }: { thread: Thread; matters: Matter[] }) {
  const [err, setErr] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const groups = useMemo(() => buildMatterPickerGroups(matters, thread.domain), [matters, thread.domain])
  const current = thread.matter_id
  const listed = current != null && groups.some((g) => g.options.some((o) => o.id === current))
  const currentTitle = current != null ? matters.find((m) => m.id === String(current))?.title ?? `事项 #${current}` : null

  if (!canRefileThread(thread)) return null

  const move = async (next: number | null) => {
    if (next === current || busy) return
    setBusy(true)
    setErr(null)
    const r = await actions.patchThread(thread.id, { matter_id: next })
    setBusy(false)
    if (!r.ok) setErr(r.error || '没改成，请稍后再试')
  }

  return (
    <span className="inline-flex items-center gap-1.5 min-w-0">
      <select
        data-testid="thread-matter-picker"
        aria-label="这个对话归属的主线 / 事项"
        title="这个对话归属的主线 / 事项"
        value={current == null ? '' : String(current)}
        disabled={busy}
        onChange={(e) => void move(e.target.value ? Number(e.target.value) : null)}
        className="max-w-[14rem] px-1.5 py-0.5 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-secondary)] hover:border-[var(--border-strong)] focus:outline-none focus:border-[var(--accent)] truncate"
      >
        <option value="">不归属主线</option>
        {current != null && !listed ? <option value={String(current)}>{currentTitle}</option> : null}
        {groups.map((g) => (
          <optgroup key={g.mainId} label={`主线 · ${g.label}`}>
            {g.options.map((o) => (
              <option key={o.id} value={String(o.id)}>
                {o.child ? `└ ${o.label}` : `${o.label}（主线）`}
              </option>
            ))}
          </optgroup>
        ))}
      </select>
      {err ? <span className="text-xs text-[var(--status-danger)] truncate max-w-[12rem]" title={err}>{err}</span> : null}
    </span>
  )
}
