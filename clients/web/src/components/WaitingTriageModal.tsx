// Global ⌘⇧W Sequential 「等你」 Triage overlay (steps through every waiting item without leaving active tab).
// Keyboard: A approve / retry, R reject (opens note), J / K / Tab / Shift+Tab next & prev, Esc close.
import { ChevronLeft, ChevronRight, Inbox } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { isComposingKey } from '../../../shared/src/render/ime.ts'
import { actions, store } from '../conn/client.ts'
import { parseApprovalView, useDismissedDeliveries } from '../lib/approvals.ts'
import { Icon } from '../lib/icons.tsx'
import { formatWaitDuration } from '../lib/matter-detail.ts'
import { capsuleStage } from '../lib/task-capsule.ts'
import { useWaiting, waitingSummary, type WaitingItem } from '../lib/waiting.ts'
import {
  clampTriageIndex,
  stepTriageIndex,
  type InspectorSelection,
  type NavTab,
} from '../lib/workbench.ts'
import { ApprovalCard } from './ApprovalCard.tsx'
import { toast } from './ui.tsx'

function isFormInputFocused(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false
  const tag = target.tagName
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return true
  return target.isContentEditable
}

export function WaitingTriageModal({
  open,
  onClose,
  onSelect,
  onNavigate,
  onOpenMatter,
}: {
  open: boolean
  onClose: () => void
  onSelect: (sel: InspectorSelection) => void
  onNavigate: (tab: NavTab) => void
  onOpenMatter?: (matterId: string) => void
}) {
  const dlgRef = useRef<HTMLDialogElement>(null)
  const rejectInputRef = useRef<HTMLInputElement>(null)
  const { items, count, byKind } = useWaiting(store)
  const { dismiss: dismissDelivery } = useDismissedDeliveries()

  const [rawIdx, setRawIdx] = useState(0)
  const [busy, setBusy] = useState(false)
  const [rejecting, setRejecting] = useState(false)
  const [rejectNote, setRejectNote] = useState('')
  const [steerDraft, setSteerDraft] = useState('')

  const index = clampTriageIndex(rawIdx, items.length)
  const current: WaitingItem | undefined = items[index]

  useEffect(() => {
    const d = dlgRef.current
    if (!d) return
    if (open) {
      setRawIdx(0)
      setRejecting(false)
      setRejectNote('')
      setSteerDraft('')
      if (!d.open) d.showModal()
    } else if (d.open) {
      d.close()
    }
  }, [open])

  // Reset per-item quick inputs when switching active waiting item
  useEffect(() => {
    setRejecting(false)
    setRejectNote('')
    setSteerDraft('')
  }, [current?.key])

  useEffect(() => {
    if (rejecting) {
      window.requestAnimationFrame(() => rejectInputRef.current?.focus())
    }
  }, [rejecting])

  const step = useCallback(
    (delta: 1 | -1) => {
      if (items.length <= 1) return
      setRawIdx((prev) => stepTriageIndex(prev, delta, items.length))
    },
    [items.length],
  )

  const handleQuickApprove = useCallback(async () => {
    if (!current || busy) return
    if (current.kind === 'delivery') {
      const status = current.approval.delivery?.status
      if (status === 'failed' || status === 'unrouted' || status === 'awaiting_auth') {
        setBusy(true)
        try {
          const r = await actions.retryApproval(current.approval.id)
          if (r.ok) toast.success('已重新排队发送')
        } finally {
          setBusy(false)
        }
      }
      return
    }
    if (current.kind !== 'approval') return
    const a = current.approval
    if (a.status !== 'pending') return
    if (a.kind === 'ask') {
      toast.message('此项需在卡片内填写回答后提交')
      return
    }
    const view = parseApprovalView(a)
    setBusy(true)
    try {
      if (view.isDowngradedReminder) {
        const opts = Array.isArray(a.options) ? (a.options as { id?: string }[]) : []
        const firstId = typeof opts[0]?.id === 'string' ? opts[0].id : 'ok'
        const r = await actions.decide(a, a.draft_version, { action: 'answer', option_id: firstId })
        if (r.ok) toast.success('已确认处理')
      } else {
        const r = await actions.decide(a, a.draft_version, { action: 'approve' })
        if (r.ok) toast.success('已批准')
      }
    } finally {
      setBusy(false)
    }
  }, [current, busy])

  const handleConfirmReject = useCallback(async () => {
    if (!current || current.kind !== 'approval' || busy) return
    const a = current.approval
    if (a.status !== 'pending') return
    setBusy(true)
    try {
      const clean = rejectNote.trim()
      const r = await actions.decide(a, a.draft_version, {
        action: 'reject',
        ...(clean ? { note: clean } : {}),
      })
      if (r.ok) {
        setRejecting(false)
        setRejectNote('')
        toast.message('已拒绝')
      }
    } finally {
      setBusy(false)
    }
  }, [current, busy, rejectNote])

  const handleTaskSteer = async () => {
    if (!current || current.kind !== 'task' || busy) return
    const text = steerDraft.trim()
    if (!text) return
    setBusy(true)
    try {
      const r = await actions.steerTask(current.task.id, text)
      if (r.ok) {
        setSteerDraft('')
        toast.success('已发送指令给后台任务')
      }
    } finally {
      setBusy(false)
    }
  }

  // Global keyboard triage inside the open dialog
  useEffect(() => {
    if (!open) return
    const onKeyDown = (e: KeyboardEvent) => {
      if (isComposingKey(e)) return
      if (e.metaKey || e.ctrlKey || e.altKey) return

      if (e.key === 'Escape' && rejecting) {
        e.preventDefault()
        e.stopPropagation()
        setRejecting(false)
        return
      }

      if (isFormInputFocused(e.target)) return

      const key = e.key.length === 1 ? e.key.toLowerCase() : e.key
      if (key === 'j' || key === 'ArrowRight' || (key === 'Tab' && !e.shiftKey)) {
        if (items.length > 0) {
          e.preventDefault()
          step(1)
        }
      } else if (key === 'k' || key === 'ArrowLeft' || (key === 'Tab' && e.shiftKey)) {
        if (items.length > 0) {
          e.preventDefault()
          step(-1)
        }
      } else if (key === 'a') {
        if (current && (current.kind === 'approval' || current.kind === 'delivery')) {
          e.preventDefault()
          void handleQuickApprove()
        }
      } else if (key === 'r') {
        if (current && current.kind === 'approval' && current.approval.status === 'pending') {
          e.preventDefault()
          setRejecting(true)
        }
      }
    }
    window.addEventListener('keydown', onKeyDown, true)
    return () => window.removeEventListener('keydown', onKeyDown, true)
  }, [open, rejecting, items.length, current, step, handleQuickApprove])

  return (
    <dialog
      ref={dlgRef}
      closedby="any"
      data-testid="waiting-triage-modal"
      aria-label="连续处理等你队列"
      onClose={onClose}
      onClick={(e) => {
        if (e.target !== dlgRef.current || !dlgRef.current.open) return
        const r = dlgRef.current.getBoundingClientRect()
        if (e.clientY < r.top || e.clientY > r.bottom || e.clientX < r.left || e.clientX > r.right) onClose()
      }}
      className="ut-dialog ut-dialog-scale m-auto w-[min(720px,calc(100vw-32px))] max-h-[86vh]"
    >
      {open ? <div className="ut-card flex flex-col max-h-[86vh] overflow-hidden">
        {/* Header */}
        <div className="px-5 py-3.5 border-b border-[var(--border-subtle)] flex items-center justify-between gap-3 shrink-0">
          <div className="min-w-0 flex items-center gap-2.5">
            <span className="w-7 h-7 rounded-[var(--r-inset)] bg-[var(--status-pending-bg)] text-[var(--status-warn)] flex items-center justify-center shrink-0">
              <Inbox size={15} />
            </span>
            <div className="min-w-0">
              <div className="flex items-center gap-2">
                <h3 className="text-sm font-semibold text-[var(--ink-primary)] truncate">
                  连续处理「等你」
                </h3>
                {count > 0 ? (
                  <span
                    data-testid="waiting-triage-progress"
                    className="px-2 py-0.5 rounded-full bg-[var(--status-pending-bg)] text-[var(--status-warn)] text-xs font-mono ut-num shrink-0"
                  >
                    {index + 1} / {count}
                  </span>
                ) : null}
              </div>
              <div className="text-xs text-[var(--ink-tertiary)] truncate">
                {count > 0 ? waitingSummary(byKind) : '当前没有等待你拍板或处理的事项'}
              </div>
            </div>
          </div>

          <div className="flex items-center gap-1 shrink-0">
            {count > 1 ? (
              <>
                <button
                  type="button"
                  data-testid="triage-prev-btn"
                  title="上一项 (K / Shift+Tab)"
                  aria-label="上一项"
                  onClick={() => step(-1)}
                  className="ut-btn-ghost p-1.5"
                >
                  <ChevronLeft size={15} />
                </button>
                <button
                  type="button"
                  data-testid="triage-next-btn"
                  title="下一项 (J / Tab)"
                  aria-label="下一项"
                  onClick={() => step(1)}
                  className="ut-btn-ghost p-1.5"
                >
                  <ChevronRight size={15} />
                </button>
              </>
            ) : null}
            <button
              type="button"
              data-testid="triage-close-btn"
              aria-label="关闭"
              onClick={onClose}
              className="ut-btn-ghost p-1.5"
            >
              <Icon name="close" size={15} />
            </button>
          </div>
        </div>

        {/* Body */}
        <div className="flex-1 overflow-y-auto p-5 flex flex-col gap-3">
          {!current ? (
            <div data-testid="waiting-triage-empty" className="py-12 flex flex-col items-center text-center gap-2">
              <div className="w-10 h-10 rounded-full bg-[var(--status-online-bg)] text-[var(--status-ok)] flex items-center justify-center">
                <Icon name="check" size={18} />
              </div>
              <div className="text-sm font-semibold text-[var(--ink-primary)]">全部清净了</div>
              <div className="text-xs text-[var(--ink-secondary)]">
                待批卡片、外发异常、待处理任务与等你回复的事项都已清空，可以安心回到刚才的页面。
              </div>
              <button type="button" onClick={onClose} className="mt-2 ut-btn-primary px-4 py-1.5 text-xs font-medium">
                返回当前页面
              </button>
            </div>
          ) : current.kind === 'approval' || current.kind === 'delivery' ? (
            <div data-testid={`triage-item-${current.key}`} className="flex flex-col gap-3">
              {rejecting && current.kind === 'approval' ? (
                <div
                  data-testid="triage-reject-bar"
                  className="ut-reveal p-3 rounded-[var(--r-inset)] border border-[var(--status-danger)]/35 bg-[var(--status-danger-bg)] flex items-center gap-2"
                >
                  <input
                    ref={rejectInputRef}
                    type="text"
                    value={rejectNote}
                    onChange={(e) => setRejectNote(e.target.value)}
                    onKeyDown={(e) => {
                      if (isComposingKey(e.nativeEvent)) return
                      if (e.key === 'Enter') {
                        e.preventDefault()
                        void handleConfirmReject()
                      } else if (e.key === 'Escape') {
                        e.preventDefault()
                        setRejecting(false)
                      }
                    }}
                    placeholder="选填拒绝原因，按 Enter 确认拒绝…"
                    className="flex-1 min-w-0 px-2.5 py-1 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none focus:border-[var(--status-danger)]"
                  />
                  <button
                    type="button"
                    data-testid="triage-confirm-reject"
                    disabled={busy}
                    onClick={() => void handleConfirmReject()}
                    className="px-3 py-1 rounded-[var(--r-btn)] bg-[var(--status-danger)] text-white text-xs font-medium shrink-0 disabled:opacity-50"
                  >
                    确认拒绝
                  </button>
                  <button
                    type="button"
                    onClick={() => setRejecting(false)}
                    className="ut-btn-ghost px-2 py-1 text-xs shrink-0"
                  >
                    取消
                  </button>
                </div>
              ) : null}

              <ApprovalCard
                key={current.key}
                approval={current.approval}
                onInspect={() => {
                  onSelect({ kind: 'approval', id: current.approval.id })
                  onClose()
                }}
                onDismissDelivery={() => dismissDelivery(current.approval)}
              />
            </div>
          ) : current.kind === 'task' ? (
            <div
              data-testid={`triage-item-${current.key}`}
              className="ut-card p-4 flex flex-col gap-3 border-[var(--status-warn)]/35"
            >
              <div className="flex items-start justify-between gap-3">
                <div className="min-w-0">
                  <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-[var(--r-micro)] bg-[var(--status-pending-bg)] text-[var(--status-warn)] text-xs font-medium">
                    任务等你处理
                  </span>
                  <h4 className="mt-1.5 text-sm font-semibold text-[var(--ink-primary)] break-words">
                    {current.task.goal}
                  </h4>
                  <div className="mt-1 text-xs text-[var(--ink-secondary)]">
                    {capsuleStage(current.task).detail || current.task.status}
                    {current.task.agent ? ` · ${current.task.agent}` : ''}
                  </div>
                </div>
                <button
                  type="button"
                  onClick={() => {
                    onSelect({ kind: 'task', id: current.task.id })
                    onClose()
                  }}
                  className="ut-btn-sec px-2.5 py-1 text-xs shrink-0"
                >
                  在检查器打开
                </button>
              </div>
              <div className="flex items-center gap-2 pt-2 border-t border-[var(--border-subtle)]">
                <input
                  type="text"
                  value={steerDraft}
                  onChange={(e) => setSteerDraft(e.target.value)}
                  onKeyDown={(e) => {
                    if (isComposingKey(e.nativeEvent)) return
                    if (e.key === 'Enter' && steerDraft.trim()) {
                      e.preventDefault()
                      void handleTaskSteer()
                    }
                  }}
                  placeholder="直接给该任务发一句补充指令或回复…"
                  className="flex-1 min-w-0 px-3 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none focus:border-[var(--accent)]"
                />
                <button
                  type="button"
                  disabled={busy || !steerDraft.trim()}
                  onClick={() => void handleTaskSteer()}
                  className="ut-btn-primary px-3 py-1.5 text-xs font-medium shrink-0"
                >
                  发送插话
                </button>
              </div>
            </div>
          ) : (
            <div
              data-testid={`triage-item-${current.key}`}
              className="ut-card p-4 flex flex-col gap-3 border-[var(--status-warn)]/35"
            >
              <div className="flex items-start justify-between gap-3">
                <div className="min-w-0">
                  <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-[var(--r-micro)] bg-[var(--status-pending-bg)] text-[var(--status-warn)] text-xs font-medium">
                    事项等你回复
                  </span>
                  <h4 className="mt-1.5 text-sm font-semibold text-[var(--ink-primary)] break-words">
                    {current.matter.title || `事项 #${current.matter.id}`}
                  </h4>
                  <div className="mt-1 text-xs text-[var(--ink-secondary)] leading-relaxed">
                    {[current.matter.wait_summary, formatWaitDuration(current.matter.wait_since)]
                      .filter(Boolean)
                      .join(' · ') || '等待你的下一步推进或回复'}
                  </div>
                </div>
                <button
                  type="button"
                  onClick={() => {
                    if (onOpenMatter) onOpenMatter(current.matter.id)
                    else {
                      onSelect({ kind: 'matter', id: current.matter.id })
                      onNavigate('work')
                    }
                    onClose()
                  }}
                  className="ut-btn-primary px-3 py-1.5 text-xs font-medium shrink-0"
                >
                  打开主线处理
                </button>
              </div>
            </div>
          )}
        </div>

        {/* Footer Keyboard Legend */}
        <div className="px-5 py-2.5 border-t border-[var(--border-subtle)] bg-[var(--bg-subtle)]/45 flex items-center justify-between gap-3 text-[11.5px] text-[var(--ink-tertiary)] flex-wrap shrink-0">
          <div className="flex items-center gap-3 flex-wrap">
            <span><kbd className="ut-kbd mr-1">A</kbd>批准 / 重试</span>
            <span><kbd className="ut-kbd mr-1">R</kbd>拒绝</span>
            <span><kbd className="ut-kbd mr-1">J</kbd>/<kbd className="ut-kbd mx-1">K</kbd>/<kbd className="ut-kbd ml-1">Tab</kbd>切换</span>
            <span><kbd className="ut-kbd mr-1">ESC</kbd>关闭</span>
          </div>
          <span className="font-mono">⌘⇧W</span>
        </div>
      </div> : null}
    </dialog>
  )
}
