import { useEffect, useRef, useState } from 'react'
import type { Approval } from '../../../../../protocol/api/entities.ts'
import { ApprovalCard } from '../../components/ApprovalCard.tsx'
import { DeliveryBatchBar } from '../../components/DeliveryBatchBar.tsx'
import { WaitingItemRow } from '../../components/WaitingItemRow.tsx'
import { toast } from '../../components/toast.tsx'
import { store } from '../../conn/client.ts'
import { detectDeliveredSends, parseApprovalView } from '../../lib/approvals.ts'
import { useWaiting, waitingSummary } from '../../lib/waiting.ts'
import type { InspectorSelection } from '../../lib/workbench.ts'
import { useList } from '../../store/hooks.ts'

/**
 * 「等你 N」 at the top of the chat (DESIGN §触6.1 第 4 条): every kind of thing waiting on me (lib/waiting.ts), all of
 * them, in one scrolling list; the number is the same as 办事 and the badges. Approved sends on their way are listed
 * under it, uncounted, so I see them leave.
 */
export function PendingApprovalDock({
  onSelect,
  onDismissDelivery,
}: {
  /** ignored: the dock reads the whole waiting list itself (S1), including cards also shown in this timeline */
  approvals?: Approval[]
  onSelect: (sel: InspectorSelection) => void
  onDismissDelivery: (approval: Approval) => void
}) {
  const { items, count, byKind, inFlight } = useWaiting(store)
  const allApprovals = useList(store, 'approval')
  const inFlightIdsRef = useRef<Set<string>>(new Set())
  const [open, setOpen] = useState(false)
  const empty = count === 0 && inFlight.length === 0

  // Watch in-flight send cards and emit a calm settled receipt once one completes (`sending -> sent`).
  useEffect(() => {
    const { delivered, nextInFlightIds } = detectDeliveredSends(
      inFlightIdsRef.current,
      allApprovals.map((r) => r.data),
    )
    inFlightIdsRef.current = nextInFlightIds
    for (const a of delivered) {
      const recipient = parseApprovalView(a).payloadSection.recipientLabel
      toast.success('消息已送达', {
        id: `delivered:${a.id}`,
        description: recipient ? `已发给 ${recipient}` : undefined,
      })
    }
  }, [allApprovals])

  useEffect(() => {
    if (empty && open) setOpen(false)
  }, [empty, open])

  if (empty) return null

  // a card waiting for authorisation goes out by itself once authorised: it waits on me, but isn't a failure (S3)
  const hasProblem = items.some((it) => it.kind === 'delivery' && it.approval.delivery?.status !== 'awaiting_auth')
  const tone = hasProblem
    ? {
        box: 'border-[var(--status-danger)]/35 bg-[var(--status-danger-bg)]/85',
        dot: 'bg-[var(--status-danger)]',
        sep: 'border-[var(--status-danger)]/20',
        btn: open ? '收起' : '立即处理',
      }
    : count === 0
      ? {
          box: 'border-[var(--accent)]/30 bg-[var(--accent-soft)]/70',
          dot: 'bg-[var(--accent)] animate-pulse',
          sep: 'border-[var(--accent)]/20',
          btn: open ? '收起' : '查看进度',
        }
      : {
          box: 'border-[var(--status-warn)]/30 bg-[var(--status-pending-bg)]/75',
          dot: 'bg-[var(--status-warn)]',
          sep: 'border-[var(--status-warn)]/20',
          btn: open ? '收起' : '就地处理',
        }
  const summary = count > 0 ? waitingSummary(byKind) : `正在对外发送（${inFlight.length}）`

  return (
    <div
      data-testid="chat-pending-approval-dock"
      data-waiting={count}
      className={`relative mx-5 mt-2.5 shrink-0 rounded-[var(--r-card)] border overflow-hidden ${open ? 'z-20 shadow-md' : 'z-10'} ${tone.box}`}
    >
      <div className="px-3.5 py-2 flex items-center justify-between gap-2 text-xs">
        <div className="flex items-center gap-2 min-w-0">
          <span className={`w-2 h-2 rounded-full shrink-0 ${tone.dot}`} />
          {count > 0 ? (
            <span className="font-medium text-[var(--ink-primary)] shrink-0">
              等你 <span data-testid="waiting-count" className="ut-num">{count}</span>
            </span>
          ) : null}
          <span data-testid="waiting-summary" className="text-[var(--ink-secondary)] truncate">{summary}</span>
        </div>
        <button
          type="button"
          data-testid="toggle-approval-dock"
          aria-expanded={open}
          onClick={() => setOpen((v) => !v)}
          className="ut-btn-primary px-2.5 py-1 text-xs font-medium shrink-0"
        >
          {tone.btn}
        </button>
      </div>
      {/* approved sends that didn't go out: one line and 全部重试, without opening the list (S3) */}
      <div className="px-3 pb-2 empty:hidden">
        <DeliveryBatchBar compact />
      </div>
      {open ? (
        <div
          data-testid="waiting-list"
          data-approval-scope
          className={`px-3 pb-3 pt-1 max-h-[min(56vh,520px)] overflow-y-auto overscroll-contain flex flex-col gap-2 border-t ${tone.sep} bg-[var(--bg-canvas)]/95`}
        >
          {/* one keyed list: a card I just approved keeps its element (and focus ring) as it moves to 发送中 */}
          {[
            ...items.map((it) =>
              it.kind === 'approval' || it.kind === 'delivery' ? (
                <ApprovalCard
                  key={it.key}
                  approval={it.approval}
                  compact
                  onInspect={() => onSelect({ kind: 'approval', id: it.approval.id })}
                  onDismissDelivery={() => onDismissDelivery(it.approval)}
                />
              ) : (
                <WaitingItemRow key={it.key} item={it} onSelect={onSelect} />
              ),
            ),
            ...inFlight.map((a) => (
              <ApprovalCard
                key={`approval:${a.id}`}
                approval={a}
                compact
                onInspect={() => onSelect({ kind: 'approval', id: a.id })}
              />
            )),
          ]}
        </div>
      ) : null}
    </div>
  )
}
