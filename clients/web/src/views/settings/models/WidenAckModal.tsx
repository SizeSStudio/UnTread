import { ModalSheet } from '../../../components/ui.tsx'
import { describeWideningItem } from '../../../lib/approvals.ts'
import { Icon } from '../../../lib/icons.tsx'
import type { PendingModelAck } from './helpers.ts'

export function WidenAckModal({
  pendingAck,
  saving,
  onClose,
  onConfirm,
}: {
  pendingAck: PendingModelAck | null
  saving: boolean
  onClose: () => void
  onConfirm: () => void
}) {
  const items = (pendingAck?.keys ?? []).map(describeWideningItem)
  const hasDanger = items.some((it) => it.severity === 'danger')

  return (
    <ModalSheet
      open={pendingAck !== null}
      title="确认放宽边界或切换引擎"
      subtitle="主节点安全闸门检测到以下权限、路由或引擎变化，请确认后果后再写入"
      width="540px"
      onClose={onClose}
    >
      <div className="flex flex-col gap-4">
        <div className="flex flex-col gap-2">
          {items.map((item) => {
            const danger = item.severity === 'danger'
            return (
              <div
                key={item.key}
                data-testid="widen-ack-item"
                className={`rounded-[var(--r-inset)] border px-3 py-2.5 flex items-start gap-2 text-xs ${
                  danger
                    ? 'border-[var(--status-danger)]/35 bg-[var(--status-danger-bg)]'
                    : 'border-[var(--status-warn)]/35 bg-[var(--status-pending-bg)]'
                }`}
              >
                <Icon
                  name="alert"
                  size={14}
                  className={`mt-0.5 shrink-0 ${danger ? 'text-[var(--status-danger)]' : 'text-[var(--status-warn)]'}`}
                />
                <div className="min-w-0 flex-1 flex flex-col gap-1">
                  <div className={`font-semibold leading-snug ${danger ? 'text-[var(--status-danger)]' : 'text-[var(--status-warn)]'}`}>
                    {item.title}
                  </div>
                  <div className="text-[var(--ink-secondary)] leading-relaxed">{item.consequence}</div>
                  <div className="font-mono text-[11.5px] text-[var(--ink-tertiary)] break-all pt-0.5">{item.key}</div>
                </div>
              </div>
            )
          })}
        </div>
        <div className="flex justify-end gap-2 pt-2 border-t border-[var(--border-subtle)]">
          <button type="button" onClick={onClose} className="ut-btn-ghost px-3 py-1.5 text-xs">
            取消
          </button>
          <button
            type="button"
            data-testid="widen-ack-confirm"
            disabled={saving}
            onClick={onConfirm}
            className={`px-4 py-1.5 rounded-[var(--r-btn)] text-white text-xs font-medium transition-opacity hover:opacity-90 disabled:opacity-45 ${
              hasDanger ? 'bg-[var(--status-danger)]' : 'bg-[var(--status-warn)]'
            }`}
          >
            {saving ? '保存中…' : '确认后果并保存'}
          </button>
        </div>
      </div>
    </ModalSheet>
  )
}
