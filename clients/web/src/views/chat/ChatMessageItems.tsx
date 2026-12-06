import { Maximize2 } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { ArtifactBundleRes } from '../../../../../protocol/api/artifacts.ts'
import type { Input, Item } from '../../../../../protocol/api/entities.ts'
import { bridge } from '../../../../shared/src/bridge.ts'
import { HTML_MAX, htmlRefOf, pullAndOpenHtml, pullBlob } from '../../../../shared/src/html/pull.ts'
import { parseMarkdown, StreamingMarkdown } from '../../../../shared/src/render/md.ts'
import { decodeText } from '../../../../shared/src/task/diff.ts'
import { actions, conn, useConn, writes } from '../../conn/client.ts'
import { fmtBytes } from '../../components/chat/attachments.ts'
import { ArtifactPreviewModal } from '../../components/widgets/ArtifactPreviewModal.tsx'
import { InlineWidgetFrame } from '../../components/widgets/InlineWidgetFrame.tsx'
import {
  decodeBase64Utf8,
  extractArtifactRefFromItem,
  extractMessageWidgets,
} from '../../components/widgets/widget-helpers.ts'
import { Icon } from '../../lib/icons.tsx'
import { fmtTime } from '../../lib/runtime.tsx'
import type { InspectorSelection } from '../../lib/workbench.ts'
import { Markdown } from '../../render/Markdown.tsx'
import { isHtmlArtifact } from '../../shell/inspector/artifact-helpers.ts'
import { useWrites } from '../../store/hooks.ts'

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

export function HtmlArtifactBar({
  item,
  onSelect,
  defaultExpanded = false,
}: {
  item: Item
  onSelect?: (sel: InspectorSelection) => void
  defaultExpanded?: boolean
}) {
  const htmlRef = useMemo(() => htmlRefOf(item.body), [item.body])
  const artifactRef = useMemo(() => extractArtifactRefFromItem(item.body), [item.body])

  const [expanded, setExpanded] = useState(defaultExpanded)
  const [fullscreenOpen, setFullscreenOpen] = useState(false)
  const [previewLoading, setPreviewLoading] = useState(false)
  const [previewHtml, setPreviewHtml] = useState<string | null>(null)
  const [previewErr, setPreviewErr] = useState<string | null>(null)
  const [previewAttempt, setPreviewAttempt] = useState(0)
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState<string | null>(null)

  const displayName = artifactRef?.title || artifactRef?.name || htmlRef?.name || ''
  const displaySize = artifactRef?.size ?? htmlRef?.size
  const blobSha = htmlRef?.sha ?? artifactRef?.blobSha ?? null
  const artifactId = artifactRef?.artifactId ?? null

  useEffect(() => {
    setPreviewHtml(null)
    setPreviewErr(null)
    setPreviewLoading(false)
  }, [item.id, blobSha, artifactId])

  useEffect(() => {
    if (!expanded || previewHtml !== null) return
    if (!artifactId && !blobSha) return
    let alive = true
    setPreviewLoading(true)
    setPreviewErr(null)

    const load = async () => {
      try {
        if (artifactId) {
          const res = await conn.request('GET', `/api/v1/artifacts/${encodeURIComponent(artifactId)}/bundle`)
          if (!alive) return
          if (res.status === 200) {
            const parsed = ArtifactBundleRes.safeParse(res.body)
            if (parsed.success) {
              const entryFile = parsed.data.files.find((f) => f.path === parsed.data.entry) ?? parsed.data.files[0]
              const html = parsed.data.html ?? (entryFile ? decodeBase64Utf8(entryFile.data_b64) : '')
              if (html) {
                setPreviewHtml(html)
                setPreviewLoading(false)
                return
              }
            }
          }
        }
        if (blobSha) {
          const pulled = await pullBlob(blobSha, HTML_MAX, {
            request: (m, p, o) => conn.request(m, p, o),
          })
          if (!alive) return
          if (!pulled.ok) throw new Error(pulled.error)
          setPreviewHtml(decodeText(pulled.bytes))
          setPreviewLoading(false)
          return
        }
        throw new Error('暂无法拉取该 HTML 产物内容')
      } catch (e) {
        if (!alive) return
        setPreviewErr(e instanceof Error ? e.message : '加载预览失败')
        setPreviewLoading(false)
      }
    }

    void load()
    return () => {
      alive = false
    }
  }, [expanded, previewHtml, artifactId, blobSha, previewAttempt])

  if (!htmlRef && !artifactRef) return null

  const openHtml = async () => {
    if (!blobSha || busy) return
    setBusy(true)
    setErr(null)
    const r = await pullAndOpenHtml(
      { sha: blobSha, name: displayName || 'artifact.html', size: displaySize ?? 0 },
      {
        request: (m, p, o) => conn.request(m, p, o),
        open: bridge?.html?.open,
      },
    )
    setBusy(false)
    if (!r.ok) setErr(r.error)
  }

  return (
    <div
      data-testid={`html-artifact-bar-${item.id}`}
      className="my-2 rounded-[var(--r-card)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] shadow-[var(--shadow-sm)] overflow-hidden"
    >
      <div className="px-3 py-2 bg-[var(--accent-soft)]/45 flex items-center justify-between gap-2 flex-wrap">
        <div className="flex items-center gap-2 text-xs min-w-0 flex-1">
          <Icon name="sparkle" size={13} className="text-[var(--accent)] shrink-0" />
          <span className="truncate font-medium text-[var(--ink-primary)]" title={displayName}>
            {displayName}
          </span>
          {artifactRef?.version ? (
            <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-surface)] text-[11px] text-[var(--ink-secondary)] ut-num shrink-0">
              v{artifactRef.version}
            </span>
          ) : null}
          {typeof displaySize === 'number' && displaySize > 0 ? (
            <span className="text-[11px] text-[var(--ink-tertiary)] ut-num shrink-0">
              {fmtBytes(displaySize)}
            </span>
          ) : null}
        </div>

        <div className="flex items-center gap-1.5 shrink-0 flex-wrap">
          <button
            type="button"
            data-testid="html-artifact-toggle-preview"
            onClick={() => setExpanded((v) => !v)}
            className="ut-btn-sec px-2 py-1 text-xs inline-flex items-center gap-1"
          >
            <Icon name={expanded ? 'chevronDown' : 'chevron'} size={11} />
            <span>{expanded ? '收起预览' : '展开预览'}</span>
          </button>

          <button
            type="button"
            data-testid="html-artifact-fullscreen-btn"
            onClick={() => setFullscreenOpen(true)}
            className="ut-btn-primary px-2.5 py-1 text-xs inline-flex items-center gap-1"
          >
            <Maximize2 size={11} />
            <span>全屏预览</span>
          </button>

          {onSelect && blobSha ? (
            <button
              type="button"
              data-testid="html-artifact-inspect-btn"
              onClick={() =>
                onSelect({
                  kind: 'artifact',
                  id: `html:${item.id}`,
                  name: displayName || 'artifact.html',
                  mime: 'text/html',
                  size: displaySize,
                  blobRef: `blob:${blobSha}`,
                  contentKind: 'html',
                })
              }
              className="ut-btn-ghost px-2 py-1 text-xs"
            >
              右栏打开
            </button>
          ) : null}

          {blobSha ? (
            <button
              type="button"
              data-testid="html-artifact-open-external"
              disabled={busy}
              onClick={() => void openHtml()}
              className="ut-btn-ghost px-2 py-1 text-xs inline-flex items-center gap-1"
              title="在系统默认浏览器中打开"
            >
              <Icon name="external" size={11} />
              <span>{busy ? '校验中…' : '系统浏览器'}</span>
            </button>
          ) : null}
        </div>
      </div>

      {err ? <div className="px-3 py-1.5 text-xs text-[var(--status-danger)]">{err}</div> : null}

      {expanded ? (
        <div data-testid="html-artifact-inline-preview" className="p-2.5 border-t border-[var(--border-subtle)] bg-[var(--bg-canvas)]/55">
          {previewLoading ? (
            <div className="py-5 flex items-center justify-center gap-2 text-xs text-[var(--ink-tertiary)]">
              <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
              <span>正在拉取 HTML 产物…</span>
            </div>
          ) : previewErr ? (
            <div className="p-2.5 rounded-[var(--r-inset)] border border-[var(--status-danger)]/25 bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)] flex items-center justify-between gap-2">
              <span className="truncate">{previewErr}</span>
              <button
                type="button"
                onClick={() => {
                  setPreviewErr(null)
                  setPreviewHtml(null)
                  setPreviewAttempt((n) => n + 1)
                }}
                className="ut-btn-sec px-2 py-0.5 text-xs shrink-0 text-[var(--ink-primary)]"
              >
                重试
              </button>
            </div>
          ) : previewHtml ? (
            <InlineWidgetFrame
              id={`bar-${item.id}`}
              html={previewHtml}
              title={displayName || 'HTML 预览'}
              initialAllowNetwork={artifactRef?.allowNetwork ?? true}
              maxHeight={680}
              onExpandFullscreen={() => setFullscreenOpen(true)}
              className="my-0"
            />
          ) : null}
        </div>
      ) : null}

      <ArtifactPreviewModal
        open={fullscreenOpen}
        onClose={() => setFullscreenOpen(false)}
        artifactId={artifactId}
        blobHtml={!artifactId && blobSha ? { sha: blobSha, name: displayName || 'artifact.html', size: displaySize } : null}
        inlineHtml={!artifactId && !blobSha && previewHtml ? { id: `bar-${item.id}`, title: displayName || 'HTML 预览', html: previewHtml } : null}
      />
    </div>
  )
}

export function AssistantMessage({
  item,
  onSendPrompt,
  onSelect,
}: {
  item: Item
  onSendPrompt?: (text: string) => void
  onSelect?: (sel: InspectorSelection) => void
}) {
  const rawText = useMemo(() => {
    const b = item.body as { text?: unknown; preview?: unknown } | null
    if (typeof b?.text === 'string') return b.text
    if (typeof b?.preview === 'string') return b.preview
    return ''
  }, [item.body])
  const extracted = useMemo(() => extractMessageWidgets(item), [item])
  const tree = useMemo(() => parseMarkdown(extracted.markdown), [extracted.markdown])
  const hasHtmlArtifact = useMemo(
    () => Boolean(htmlRefOf(item.body) || extractArtifactRefFromItem(item.body)),
    [item.body],
  )

  return (
    <article data-testid={`msg-assistant-${item.id}`} className="group pt-1">
      {extracted.markdown ? (
        <div data-testid="assistant-body" className="min-w-0 leading-[1.7]">
          <Markdown tree={tree} />
        </div>
      ) : null}
      {extracted.widgets.map((widget) => (
        <InlineWidgetFrame
          key={widget.id}
          id={widget.id}
          html={widget.html}
          title={widget.title}
          initialAllowNetwork={widget.allowNetwork}
          onSendPrompt={onSendPrompt}
        />
      ))}
      {hasHtmlArtifact ? <HtmlArtifactBar item={item} onSelect={onSelect} /> : null}
      <div className="h-7 flex items-center gap-2 opacity-0 group-hover:opacity-100 focus-within:opacity-100 transition-opacity">
        <CopyButton text={rawText || extracted.widgets.map((w) => w.html).join('\n\n')} />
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

function OptimisticSendStatus({ opId }: { opId: string }) {
  const connState = useConn()
  const opState = useWrites(writes, (w) => w.op(opId)?.state)
  const waitingReconnect = opState === 'queued' || connState.s !== 'live'
  return (
    <div
      data-testid="user-msg-pending-status"
      data-pending-state={waitingReconnect ? 'queued' : 'sending'}
      className="mt-1 inline-flex items-center gap-1.5 text-xs text-[var(--ink-tertiary)]"
    >
      <span
        className={`w-1.5 h-1.5 rounded-full shrink-0 ${
          waitingReconnect ? 'bg-[var(--status-warn)]' : 'bg-[var(--accent)] animate-pulse'
        }`}
      />
      <span>{waitingReconnect ? '等待连上后补发' : '发送中…'}</span>
    </div>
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
        {!isOptimistic ? (
          <span className="text-xs text-[var(--ink-tertiary)] ut-num">
            {fmtTime(input.ts)}
          </span>
        ) : null}
        </div>
      </div>
      {isOptimistic ? <OptimisticSendStatus opId={input.id.slice(3)} /> : null}
    </div>
  )
}
