import { useEffect, useState } from 'react'
import { store, w5 } from '../../conn/client.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { toast } from '../../components/toast.tsx'
import { useEntity } from '../../store/hooks.ts'
import { RefusalBanner, useTarget } from '../../lib/runtime.tsx'
import { SectionLabel } from './SectionLabel.tsx'

type MarkableSelfStatus = 'endorsed' | 'dropped' | 'candidate' | 'seeing_off' | 'let_go'
const MARKABLE_SELF_STATUSES = new Set<string>(['endorsed', 'dropped', 'candidate', 'seeing_off', 'let_go'])

export function SelfItemInspector({ id, onDeleted }: { id: string; onDeleted: () => void }) {
  const item = useEntity(store, 'self_item', id)?.data
  const { busy, refusal } = useTarget(`self_item:${id}`)
  const [note, setNote] = useState(item?.note ?? '')
  const [confirmDelete, setConfirmDelete] = useState(false)

  useEffect(() => {
    setNote(item?.note ?? '')
    setConfirmDelete(false)
  }, [item?.id, item?.note])

  if (!item) return <div className="p-4 text-xs text-[var(--ink-tertiary)]">记录已移除</div>
  const isOptimistic = item.id.startsWith('op:')

  const markWithUndo = async (nextStatus: MarkableSelfStatus, label: string) => {
    const prev = item.status
    const undoStatus: MarkableSelfStatus | null = MARKABLE_SELF_STATUSES.has(prev) ? (prev as MarkableSelfStatus) : null
    const r = await w5.markSelfItem(item.id, { status: nextStatus })
    if (r.ok) {
      toast.message(label, undoStatus
        ? { action: { label: '撤销', onClick: () => void w5.markSelfItem(item.id, { status: undoStatus }) } }
        : undefined)
    }
  }

  const saveNote = async () => {
    if (isOptimistic) return
    const r = await w5.patchSelfItem(item.id, { note: note.trim() || null })
    if (r.ok) toast.success('备注已保存')
  }

  return (
    <div className="flex flex-col gap-4">
      <div>
        <div className="flex items-center gap-1.5 mb-1.5">
          <span className="px-2 py-0.5 rounded-[var(--r-micro)] text-xs font-medium bg-[var(--accent-soft)] text-[var(--accent)]">
            {item.kind === 'habit' ? '习气' : '节律'}
          </span>
          {item.side ? (
            <span className="px-2 py-0.5 rounded-[var(--r-micro)] text-xs bg-[var(--bg-subtle)] text-[var(--ink-secondary)]">
              {item.side === 'drain' ? '耗神' : '养神'}
            </span>
          ) : null}
          <span className="text-xs text-[var(--ink-tertiary)] ml-auto">{item.status}</span>
        </div>
        <h3 className="text-[15px] font-semibold leading-snug text-[var(--ink-primary)]">{item.text}</h3>
      </div>

      {/* State actions */}
      {!isOptimistic ? (
        <div className="flex flex-wrap items-center gap-1.5">
          {item.status === 'candidate' ? (
            <button type="button" disabled={Boolean(busy)} onClick={() => void markWithUndo('endorsed', '已认可，开启场景轻提')} className="ut-btn-primary px-2.5 py-1 text-xs font-medium">
              认下来（愿改）
            </button>
          ) : null}
          {item.status === 'endorsed' ? (
            <button type="button" disabled={Boolean(busy)} onClick={() => void markWithUndo('seeing_off', '已进入「送一程」静默陪伴')} className="ut-btn-primary px-2.5 py-1 text-xs font-medium">
              送一程
            </button>
          ) : null}
          {item.status === 'seeing_off' || item.status === 'faded' ? (
            <button type="button" disabled={Boolean(busy)} onClick={() => void markWithUndo('let_go', '已放下这条旧辙')} className="ut-btn-primary px-2.5 py-1 text-xs font-medium">
              已放下
            </button>
          ) : null}
          {item.status !== 'dropped' ? (
            <button type="button" disabled={Boolean(busy)} onClick={() => void markWithUndo('dropped', '已标记为「不是这样」')} className="ut-btn-ghost px-2.5 py-1 text-xs">
              不是这样
            </button>
          ) : null}
          {confirmDelete ? (
            <div className="ut-reveal flex items-center gap-1.5 ml-auto">
              <span className="text-xs text-[var(--status-danger)]">确认删除？</span>
              <button
                type="button"
                data-testid="self-item-delete-confirm"
                disabled={Boolean(busy)}
                onClick={() => {
                  setConfirmDelete(false)
                  void w5.deleteSelfItem(item.id).then((r) => {
                    if (r.ok) {
                      toast.message('已删除记录')
                      onDeleted()
                    }
                  })
                }}
                className="px-2.5 py-1 rounded-[var(--r-btn)] bg-[var(--status-danger)] text-white text-xs font-medium disabled:opacity-50"
              >
                确认
              </button>
              <button
                type="button"
                onClick={() => setConfirmDelete(false)}
                className="ut-btn-ghost px-2 py-1 text-xs"
              >
                取消
              </button>
            </div>
          ) : (
            <button
              type="button"
              data-testid="self-item-delete-btn"
              disabled={Boolean(busy)}
              onClick={() => setConfirmDelete(true)}
              className="ut-btn-ghost px-2.5 py-1 text-xs text-[var(--status-danger)] ml-auto"
            >
              删除
            </button>
          )}
        </div>
      ) : null}
      <RefusalBanner op={refusal} />

      {/* Personal Note */}
      <div>
        <SectionLabel>我的备注</SectionLabel>
        <div className="flex gap-1.5">
          <input
            type="text"
            disabled={isOptimistic}
            value={note}
            onChange={(e) => setNote(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) void saveNote()
            }}
            placeholder="补充一点觉察或触发场景…"
            className="flex-1 min-w-0 px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs focus:outline-none focus:border-[var(--accent)]"
          />
          <button type="button" disabled={isOptimistic || Boolean(busy)} onClick={() => void saveNote()} className="ut-btn-ghost px-2.5 py-1.5 text-xs shrink-0">
            保存
          </button>
        </div>
      </div>

      {/* Evidence */}
      <div>
        <SectionLabel>出处证据 ({item.evidence.length})</SectionLabel>
        {item.evidence.length === 0 ? (
          <div className="text-xs text-[var(--ink-tertiary)]">{item.owner_said ? '由你亲自记录' : '暂无关联证据'}</div>
        ) : (
          <div className="flex flex-col gap-1">
            {item.evidence.map((ev, i) => (
              <div key={i} className="px-2.5 py-1.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)] font-mono text-xs text-[var(--ink-secondary)] break-all">
                {ev}
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  )
}
