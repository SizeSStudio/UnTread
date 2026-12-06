import { useEffect, useMemo, useState } from 'react'
import type { ApprovalsRetryStuckRes } from '../../../../protocol/api/write.ts'
import { RETRY_STUCK_TARGET } from '../../../shared/src/conn/actions.ts'
import { actions, conn, store, useConn } from '../conn/client.ts'
import {
  deliveryBatchIds,
  deliveryBatchLine,
  deliveryBatchSig,
  requestOpenSettings,
  retryStuckReceipt,
  useDismissedDeliveries,
  type DeliveryBatchSummary,
} from '../lib/approvals.ts'
import { Icon } from '../lib/icons.tsx'
import { useTarget } from '../lib/runtime.tsx'
import { parseActionHint } from '../lib/traces.ts'
import { useList } from '../store/hooks.ts'

const RECEIPT_MS = 20_000

/**
 * One line for the approved sends on screen (S3, DESIGN §底3.3): 「已发 N，卡住 M」, why they are stuck, and
 * 「全部重试」 for the ones the hub may re-queue (failed, unrouted, awaiting_auth). It approves nothing: pending cards
 * are not in the batch, and each re-queued card keeps its own approval, text and idempotency key. Shown only while
 * something is stuck, or right after 全部重试 with its receipt.
 */
export function DeliveryBatchBar({ compact = false }: { compact?: boolean }) {
  const live = useConn().s === 'live'
  const rows = useList(store, 'approval')
  const { dismissed } = useDismissedDeliveries()
  const list = useMemo(() => rows.map((r) => r.data), [rows])
  const ids = useMemo(() => deliveryBatchIds(list, dismissed), [list, dismissed])
  const sig = useMemo(() => deliveryBatchSig(list, ids), [list, ids])
  const [summary, setSummary] = useState<DeliveryBatchSummary | null>(null)
  const [receipt, setReceipt] = useState<{ text: string; ok: boolean } | null>(null)
  const { busy } = useTarget(RETRY_STUCK_TARGET)

  // ask again whenever a card of the batch changes delivery state (a short wait folds a burst of events into one read)
  useEffect(() => {
    if (!live || ids.length === 0) {
      setSummary(null)
      return
    }
    let active = true
    const t = window.setTimeout(() => {
      conn.request('GET', '/api/v1/approvals/delivery', { query: { ids: ids.join(',') } }).then(
        (res) => {
          if (!active) return
          // an older hub (404) or a failed read: no line; each card still says what happened to it
          setSummary(res.status >= 200 && res.status < 300 ? (res.body as DeliveryBatchSummary) : null)
        },
        () => {
          if (active) setSummary(null)
        },
      )
    }, 250)
    return () => {
      active = false
      window.clearTimeout(t)
    }
  }, [live, sig]) // ids are part of sig

  useEffect(() => {
    if (!receipt) return
    const t = window.setTimeout(() => setReceipt(null), RECEIPT_MS)
    return () => window.clearTimeout(t)
  }, [receipt])

  if (!summary || (summary.stuck === 0 && !receipt)) return null

  const retryAll = async () => {
    if (busy || summary.retryable === 0) return
    const r = await actions.retryStuck(ids)
    if (r.ok) {
      const b = r.body as ApprovalsRetryStuckRes
      setReceipt({ ok: true, text: retryStuckReceipt({ ok: true, retried: b.retried, skipped: b.skipped }) })
      setSummary(b.summary)
    } else {
      setReceipt({ ok: false, text: retryStuckReceipt({ ok: false, error: r.error }) })
    }
  }

  return (
    <div
      data-testid="delivery-batch"
      data-sent={summary.sent}
      data-stuck={summary.stuck}
      data-retryable={summary.retryable}
      className={`rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)]/80 flex flex-col gap-1.5 text-xs ${
        compact ? 'px-2.5 py-2' : 'px-3 py-2.5'
      }`}
    >
      <div className="flex items-center justify-between gap-2 flex-wrap">
        <span data-testid="delivery-batch-line" className="font-medium text-[var(--ink-primary)] ut-num">
          {deliveryBatchLine(summary)}
        </span>
        {summary.retryable > 0 ? (
          <button
            type="button"
            data-testid="retry-stuck"
            disabled={Boolean(busy)}
            onClick={() => void retryAll()}
            className="ut-btn-primary px-2.5 py-1 text-xs font-medium inline-flex items-center gap-1 shrink-0"
          >
            <Icon name="refresh" size={12} />
            <span>{busy ? '正在重新排队…' : `全部重试（${summary.retryable}）`}</span>
          </button>
        ) : null}
      </div>
      {summary.reasons.length > 0 ? (
        <div data-testid="delivery-batch-reasons" className="flex flex-col gap-1 text-[var(--ink-secondary)]">
          {summary.reasons.map((r) => {
            const hint = parseActionHint(r.action_hint)
            return (
              <div key={r.reason} className="flex items-center justify-between gap-2">
                <span className="break-words min-w-0">
                  · {r.reason}
                  {r.count > 1 ? <span className="ut-num">（{r.count} 张）</span> : null}
                </span>
                {hint ? (
                  <button
                    type="button"
                    onClick={() => requestOpenSettings(r.action_hint!)}
                    className="ut-btn-ghost px-2 py-0.5 text-xs text-[var(--accent)] inline-flex items-center gap-1 shrink-0"
                  >
                    <span>去{hint.label}</span>
                    <Icon name="external" size={11} />
                  </button>
                ) : null}
              </div>
            )
          })}
        </div>
      ) : null}
      {receipt ? (
        <div
          data-testid="retry-stuck-receipt"
          data-ok={receipt.ok ? 'true' : 'false'}
          role="status"
          className={receipt.ok ? 'text-[var(--status-ok)]' : 'text-[var(--status-danger)]'}
        >
          {receipt.text}
        </div>
      ) : null}
      {summary.retryable > 0 ? (
        <div className="text-[var(--ink-tertiary)]">只重发已批准、没发出去的卡，不批准任何新卡；回执不明的不重发。</div>
      ) : null}
    </div>
  )
}
