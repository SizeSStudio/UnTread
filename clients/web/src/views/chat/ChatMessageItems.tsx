import { useMemo, useRef, useState } from 'react'
import type { Input, Item } from '../../../../../protocol/api/entities.ts'
import { bridge } from '../../../../shared/src/bridge.ts'
import { htmlRefOf, pullAndOpenHtml } from '../../../../shared/src/html/pull.ts'
import { parseMarkdown, StreamingMarkdown } from '../../../../shared/src/render/md.ts'
import { actions, conn } from '../../conn/client.ts'
import { fmtBytes } from '../../components/chat/attachments.ts'
import { Icon } from '../../lib/icons.tsx'
import { fmtTime } from '../../lib/runtime.tsx'
import type { InspectorSelection } from '../../lib/workbench.ts'
import { Markdown } from '../../render/Markdown.tsx'
import { isHtmlArtifact } from '../../shell/inspector/artifact-helpers.ts'

export function CopyButton({ text, label = '复制' }: { text: string; label?: string }) {
  const [copied, setCopied] = useState(false)
  return (
    <button
      type="button"
      onClick={() => {
        void navigator.clipboard?.writeText(text).then(() => {
          setCopied(true)
          window.setTimeout(() => setCopied(false), 1600)
        })
      }}
      className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded-[var(--r-micro)] text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
    >
      <Icon name={copied ? 'check' : 'copy'} size={12} className={copied ? 'text-[var(--status-ok)]' : ''} />
      <span className={copied ? 'text-[var(--status-ok)]' : ''}>{copied ? '已复制' : label}</span>
    </button>
  )
}

export function HtmlArtifactBar({ item }: { item: Item }) {
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState<string | null>(null)
  const htmlRef = useMemo(() => htmlRefOf(item.body), [item.body])
  if (!htmlRef) return null

  const openHtml = async () => {
    setBusy(true)
    setErr(null)
    const r = await pullAndOpenHtml(htmlRef, {
      request: (m, p, o) => conn.request(m, p, o),
      open: bridge?.html?.open,
    })
    setBusy(false)
    if (!r.ok) setErr(r.error)
  }

  return (
    <div className="my-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--accent-soft)]/50 overflow-hidden">
      <div className="px-3 py-2 flex items-center justify-between gap-2">
        <div className="flex items-center gap-2 text-xs min-w-0">
          <Icon name="external" size={13} className="text-[var(--accent)]" />
          <span className="truncate font-medium text-[var(--ink-primary)]">{htmlRef.name}</span>
        </div>
        <button type="button" disabled={busy} onClick={() => void openHtml()} className="ut-btn-primary px-2.5 py-1 text-xs shrink-0">
          {busy ? '校验中…' : '在浏览器打开'}
        </button>
      </div>
      {err ? <div className="px-3 pb-1.5 text-xs text-[var(--status-danger)]">{err}</div> : null}
    </div>
  )
}

export function AssistantMessage({ item }: { item: Item }) {
  const rawText = useMemo(() => {
    const b = item.body as { text?: unknown; preview?: unknown } | null
    if (typeof b?.text === 'string') return b.text
    if (typeof b?.preview === 'string') return b.preview
    return ''
  }, [item.body])
  const tree = useMemo(() => parseMarkdown(rawText), [rawText])

  return (
    <article data-testid={`msg-assistant-${item.id}`} className="group pt-1">
      <div data-testid="assistant-body" className="min-w-0 leading-[1.7]">
        <Markdown tree={tree} />
      </div>
      <div className="h-7 flex items-center gap-2 opacity-0 group-hover:opacity-100 focus-within:opacity-100 transition-opacity">
        <CopyButton text={rawText} />
        <span className="text-xs text-[var(--ink-tertiary)] ut-num">{fmtTime(item.ts)}</span>
      </div>
    </article>
  )
}

export function LiveStreamBubble({ text }: { text: string }) {
  const parserRef = useRef<StreamingMarkdown | null>(null)
  if (!parserRef.current) parserRef.current = new StreamingMarkdown()
  const tree = useMemo(() => parserRef.current!.update(text), [text])

  return (
    <article data-testid="live-stream" className="pt-1 pb-2">
      <div className="min-w-0 leading-[1.7]">
        <Markdown tree={tree} />
      </div>
      <div className="mt-1.5 inline-flex items-center gap-1.5 text-xs text-[var(--ink-tertiary)]">
        <span className="inline-block w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
        <span>生成中…</span>
      </div>
    </article>
  )
}

export function UserMessage({
  input,
  onSelect,
}: {
  input: Input
  onSelect?: (sel: InspectorSelection) => void
}) {
  const text = input.text ?? ''
  const attachments = input.attachments ?? []
  const isOptimistic = input.id.startsWith('op:')
  const canWithdraw = !isOptimistic && input.status === 'received'

  return (
    <div data-testid={`msg-user-${input.id}`} className="group flex flex-col items-end mt-2 mb-3">
      {attachments.length > 0 ? (
        <div className="mb-1.5 flex flex-wrap justify-end gap-1.5 max-w-[78%]">
          {attachments.map((att, idx) => {
            const canPreview = Boolean(att.blob_ref && onSelect && !isHtmlArtifact(att.name, att.mime))
            const iconName = att.mime.startsWith('image/') ? 'image' : 'file'
            if (canPreview) {
              return (
                <button
                  key={`${att.name}-${idx}`}
                  type="button"
                  data-testid={`user-attachment-${input.id}-${idx}`}
                  title={`在右栏预览 ${att.name}`}
                  onClick={() =>
                    onSelect!({
                      kind: 'artifact',
                      id: `att:${input.id}:${idx}`,
                      name: att.name,
                      mime: att.mime,
                      size: att.size,
                      blobRef: att.blob_ref,
                    })
                  }
                  className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-secondary)] shadow-[var(--shadow-sm)] hover:border-[var(--accent)]/45 hover:bg-[var(--bg-surface-hover)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent-ring)] transition-colors cursor-pointer"
                >
                  <Icon name={iconName} size={12} className="text-[var(--accent)] shrink-0" />
                  <span className="truncate max-w-[180px] text-[var(--ink-primary)] font-medium">{att.name}</span>
                  <span className="text-xs text-[var(--ink-tertiary)] ut-num shrink-0">{fmtBytes(att.size)}</span>
                </button>
              )
            }
            return (
              <span
                key={`${att.name}-${idx}`}
                data-testid={`user-attachment-static-${input.id}-${idx}`}
                className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-secondary)] shadow-[var(--shadow-sm)]"
              >
                <Icon name={iconName} size={12} className="text-[var(--accent)] shrink-0" />
                <span className="truncate max-w-[180px] text-[var(--ink-primary)]">{att.name}</span>
                <span className="text-xs text-[var(--ink-tertiary)] ut-num shrink-0">{fmtBytes(att.size)}</span>
              </span>
            )
          })}
        </div>
      ) : null}
      {/* The bubble and its hover actions share a row: actions sit to the left of the bubble's last line instead of
          reserving an empty line under every message, which made the gaps around bubbles uneven. */}
      <div className="relative flex max-w-[78%] min-w-0">
        <div
          data-testid="user-bubble"
          style={{
            background: 'var(--user-bubble-bg)',
            color: 'var(--user-bubble-ink)',
            borderColor: 'var(--user-bubble-border)',
          }}
          className="min-w-0 px-4 py-2.5 rounded-[18px] rounded-br-md border text-chat leading-[1.6] whitespace-pre-wrap break-words select-text"
        >
          {text}
        </div>
        <div
          data-testid="user-msg-actions"
          className="absolute right-full bottom-0.5 mr-1.5 flex items-center gap-1.5 whitespace-nowrap opacity-0 pointer-events-none group-hover:opacity-100 group-hover:pointer-events-auto focus-within:opacity-100 focus-within:pointer-events-auto transition-opacity"
        >
        {canWithdraw ? (
          <button
            type="button"
            onClick={() => void actions.withdrawInput(input.id)}
            className="text-xs text-[var(--ink-tertiary)] hover:text-[var(--status-danger)]"
          >
            撤回排队
          </button>
        ) : null}
        <CopyButton text={text} />
        <span className="text-xs text-[var(--ink-tertiary)] ut-num">
          {isOptimistic ? '发送中…' : fmtTime(input.ts)}
        </span>
        </div>
      </div>
    </div>
  )
}
