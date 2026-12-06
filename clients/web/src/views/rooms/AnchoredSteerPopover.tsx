// Anchored inline steer popover for Multi-Agent War Rooms (inspired by Eta insert-message.tsx).
// Injects mid-turn guidance directly into one specific agent message without interrupting parallel peers.
import { CornerDownRight } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import {
  RoomMessageCreateRes,
  type RoomMessage,
  type RoomParticipant,
} from '../../../../../protocol/api/rooms.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { toast } from '../../components/toast.tsx'
import { participantToneFor } from '../../components/widgets/widget-helpers.ts'
import { conn } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'

// Keep unfinished steer drafts per room+message in memory so closing/reopening never loses text.
const steerDraftCache = new Map<string, string>()

export type AnchoredSteerPopoverProps = {
  roomId: string
  message: RoomMessage
  /** Resolved participant targeted by this steer (falls back to message author). */
  targetParticipant?: RoomParticipant | null
  disabled?: boolean
  onClose: () => void
  onSent?: (res: RoomMessageCreateRes) => void
}

export function AnchoredSteerPopover({
  roomId,
  message,
  targetParticipant,
  disabled = false,
  onClose,
  onSent,
}: AnchoredSteerPopoverProps) {
  const draftKey = `${roomId}:${message.id}`
  const [text, setText] = useState(() => steerDraftCache.get(draftKey) ?? '')
  const [sending, setSending] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const isComposingRef = useRef(false)
  const taRef = useRef<HTMLTextAreaElement>(null)

  const targetId = targetParticipant?.agent_id ?? message.author_id
  const targetLabel = targetParticipant?.label ?? message.author_label
  const targetWorking = targetParticipant?.status === 'working' || message.status === 'working'
  const tone = participantToneFor(targetId)

  useEffect(() => {
    setText(steerDraftCache.get(draftKey) ?? '')
    setError(null)
    const raf = window.requestAnimationFrame(() => {
      taRef.current?.focus()
    })
    return () => window.cancelAnimationFrame(raf)
  }, [draftKey])

  const updateDraft = (next: string) => {
    setText(next)
    if (next) steerDraftCache.set(draftKey, next)
    else steerDraftCache.delete(draftKey)
    if (error) setError(null)
  }

  const handleSend = async () => {
    const trimmed = text.trim()
    if (!trimmed || sending || disabled) return
    setSending(true)
    setError(null)
    try {
      const mentions = targetId && targetId !== 'owner' && targetId !== 'system' ? [targetId] : undefined
      const res = await conn.request('POST', `/api/v1/rooms/${encodeURIComponent(roomId)}/messages`, {
        body: {
          text: trimmed,
          kind: 'steer',
          mode: 'steer',
          into_message_id: message.id,
          reply_to_id: message.id,
          ...(mentions ? { mentions } : {}),
        },
      })
      if (res.status < 200 || res.status >= 300) {
        const msg = (res.body as { error?: string } | null)?.error
        setError(msg ? `${res.status}: ${msg}` : `插话发送失败（${res.status}）`)
        return
      }
      const parsed = RoomMessageCreateRes.safeParse(res.body)
      steerDraftCache.delete(draftKey)
      setText('')
      if (parsed.success) {
        if (parsed.data.steered) {
          toast.success(`已向 @${targetLabel} 当前轮次注入插话`)
        } else if (parsed.data.queued) {
          toast.message(`@${targetLabel} 上一轮已收尾，插话已排入下一轮`)
        } else {
          toast.success(`已发送定向插话给 @${targetLabel}`)
        }
        onSent?.(parsed.data)
      }
      onClose()
    } catch (e) {
      setError(e instanceof Error ? e.message : '网络中断，未能发送插话')
    } finally {
      setSending(false)
    }
  }

  return (
    <div
      data-testid={`anchored-steer-popover-${message.id}`}
      role="region"
      aria-label={`向 ${targetLabel} 精准插话`}
      className="ut-reveal mt-2 rounded-[var(--r-card)] border border-[var(--accent)]/35 bg-[var(--bg-elevated)] shadow-[var(--shadow-md)] overflow-hidden"
    >
      <div className="px-3 py-1.5 border-b border-[var(--border-subtle)] bg-[var(--accent-soft)]/50 flex items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 min-w-0 text-xs">
          <CornerDownRight size={12} className="text-[var(--accent)] shrink-0" />
          <span className="text-[var(--ink-secondary)] shrink-0">精准插话给</span>
          <span
            className={`inline-flex items-center gap-1 px-1.5 py-0.5 rounded-[var(--r-micro)] border text-[11px] font-medium truncate ${tone.bg} ${tone.fg} ${tone.border}`}
          >
            <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${tone.dot} ${targetWorking ? 'ut-status-pulse' : ''}`} />
            <span className="truncate">@{targetLabel}</span>
          </span>
          {targetWorking ? (
            <span className="text-[11px] text-[var(--accent)] shrink-0">运行中 · 实时注入</span>
          ) : (
            <span className="text-[11px] text-[var(--ink-tertiary)] shrink-0">不打断其他协作者</span>
          )}
        </div>
        <button
          type="button"
          aria-label="关闭插话框"
          data-testid="anchored-steer-close"
          onClick={onClose}
          className="p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] shrink-0"
        >
          <Icon name="close" size={12} />
        </button>
      </div>

      <div className="p-2.5 flex flex-col gap-2">
        <textarea
          ref={taRef}
          rows={2}
          disabled={disabled || sending}
          value={text}
          data-testid="anchored-steer-input"
          placeholder={`补充约束或纠偏方向给 @${targetLabel}（Enter 发送，Shift+Enter 换行）…`}
          onChange={(e) => updateDraft(e.target.value)}
          onCompositionStart={() => {
            isComposingRef.current = true
          }}
          onCompositionEnd={() => {
            isComposingRef.current = false
          }}
          onKeyDown={(e) => {
            if (isComposingRef.current || isComposingKey(e.nativeEvent)) return
            if (e.key === 'Escape') {
              e.preventDefault()
              e.stopPropagation()
              onClose()
              return
            }
            if (e.key === 'Enter' && !e.shiftKey) {
              e.preventDefault()
              void handleSend()
            }
          }}
          className="w-full min-h-[56px] max-h-[180px] px-2.5 py-2 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] focus:border-[var(--accent)] text-[13px] leading-relaxed text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)]"
        />

        {error ? (
          <div data-testid="anchored-steer-error" className="text-xs text-[var(--status-danger)] leading-snug">
            {error}
          </div>
        ) : null}

        <div className="flex items-center justify-between gap-2">
          <span className="text-[11px] text-[var(--ink-tertiary)] truncate">
            定向锚定消息 #{message.seq} · 仅唤醒 @{targetLabel}
          </span>
          <div className="flex items-center gap-1.5 shrink-0">
            <button
              type="button"
              onClick={onClose}
              disabled={sending}
              className="ut-btn-ghost px-2.5 py-1 text-xs"
            >
              取消
            </button>
            <button
              type="button"
              data-testid="anchored-steer-submit"
              disabled={disabled || sending || !text.trim()}
              onClick={() => void handleSend()}
              className="ut-btn-primary px-3 py-1 text-xs font-medium inline-flex items-center gap-1"
            >
              <Icon name="send" size={11} />
              <span>{sending ? '注入中…' : '精准插话'}</span>
            </button>
          </div>
        </div>
      </div>
    </div>
  )
}
