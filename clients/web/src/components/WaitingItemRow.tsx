import type { Matter, Task } from '../../../../protocol/api/entities.ts'
import { formatWaitDuration } from '../lib/matter-detail.ts'
import { capsuleStage } from '../lib/task-capsule.ts'
import type { InspectorSelection } from '../lib/workbench.ts'

/**
 * One 「等你」 line that isn't a card: a task that needs me, or a matter waiting for my reply (lib/waiting.ts).
 * Cards render as ApprovalCard; these open in the inspector, where the task / matter is handled.
 */
export function WaitingItemRow({
  item,
  onSelect,
}: {
  item: { kind: 'task'; task: Task } | { kind: 'matter'; matter: Matter }
  onSelect: (sel: InspectorSelection) => void
}) {
  const isTask = item.kind === 'task'
  const id = isTask ? item.task.id : String(item.matter.id)
  const label = isTask ? '任务等你' : '事等你回'
  const title = isTask ? item.task.goal : item.matter.title || `事项 #${item.matter.id}`
  const detail = isTask
    ? capsuleStage(item.task).detail
    : [item.matter.wait_summary, formatWaitDuration(item.matter.wait_since)].filter(Boolean).join(' · ') || null
  return (
    <div
      data-testid={`waiting-row-${item.kind}-${id}`}
      className="ut-card px-3.5 py-2.5 flex items-center justify-between gap-3 border-[var(--status-warn)]/35"
    >
      <div className="min-w-0 flex flex-col gap-0.5">
        <div className="flex items-center gap-2 min-w-0">
          <span className="shrink-0 inline-flex items-center gap-1 px-2 py-0.5 rounded-[var(--r-micro)] border text-xs font-medium bg-[var(--status-warn)]/12 text-[var(--status-warn)] border-[var(--status-warn)]/25">
            <span className="w-1.5 h-1.5 rounded-full bg-[var(--status-warn)]" />
            {label}
          </span>
          <span className="text-[13px] font-medium text-[var(--ink-primary)] truncate">{title}</span>
        </div>
        {detail ? <div className="text-xs text-[var(--ink-tertiary)] truncate">{detail}</div> : null}
      </div>
      <button
        type="button"
        data-testid={`waiting-open-${item.kind}-${id}`}
        onClick={() => onSelect({ kind: item.kind, id })}
        className="ut-btn-sec shrink-0 px-2.5 py-1 text-xs"
      >
        {isTask ? '去处理' : '去回复'}
      </button>
    </div>
  )
}
