// Right-pane artifact direct preview (Issue #206 / PD-06):
// Reuses existing safe renderers (Markdown, CodeBlock, DiffView, same-origin blob: images) with
// zero raw HTML sinks, zero external URLs, explicit SVG rejection, and strict URL.revokeObjectURL cleanup.
import { useEffect, useMemo, useRef, useState } from 'react'
import { bridge } from '../../../../shared/src/bridge.ts'
import { HTML_MAX, pullAndOpenHtml, pullBlob } from '../../../../shared/src/html/pull.ts'
import { parseMarkdown } from '../../../../shared/src/render/md.ts'
import { decodeText, shaOf, splitDiff } from '../../../../shared/src/task/diff.ts'
import { fmtBytes } from '../../components/chat/attachments.ts'
import { SafeBlobImage } from '../../components/SafeBlobImage.tsx'
import { ArtifactPreviewModal } from '../../components/widgets/ArtifactPreviewModal.tsx'
import { InlineWidgetFrame } from '../../components/widgets/InlineWidgetFrame.tsx'
import { conn } from '../../conn/client.ts'
import { Icon, type IconName } from '../../lib/icons.tsx'
import type { ArtifactSelection, InspectorEntitySelection, InspectorSelection } from '../../lib/workbench.ts'
import { CodeBlock } from '../../render/CodeBlock.tsx'
import { DiffView } from '../../render/DiffView.tsx'
import { Markdown } from '../../render/Markdown.tsx'
import {
  artifactMaxBytesFor,
  artifactModeLabel,
  classifyArtifact,
  createSafeImageBlobUrl,
  normalizeMime,
  type ArtifactClassification,
  type ManagedBlobUrl,
} from './artifact-helpers.ts'

export {
  ARTIFACT_DIFF_MAX,
  ARTIFACT_IMAGE_MAX,
  ARTIFACT_TEXT_MAX,
  SAFE_IMAGE_MIMES,
  classifyArtifact,
  createSafeImageBlobUrl,
  extractTaskArtifacts,
  isHtmlArtifact,
  isSafeImageMime,
  isSvgArtifact,
} from './artifact-helpers.ts'

const BACK_LABELS: Record<InspectorEntitySelection['kind'], string> = {
  task: '返回任务详情',
  approval: '返回审批详情',
  matter: '返回事项详情',
  event: '返回事件详情',
  crosscheck: '返回互参详情',
  reading: '返回读盘详情',
  outlook: '返回前瞻详情',
  review: '返回复盘详情',
  self_item: '返回觉察详情',
  proposal: '返回提案详情',
  trace: '返回轨迹详情',
}

function iconForClassification(c: ArtifactClassification): IconName {
  switch (c.mode) {
    case 'image':
      return 'image'
    case 'diff':
      return 'git'
    case 'code':
      return 'terminal'
    case 'blocked_svg':
      return 'shield'
    case 'html_external':
      return 'external'
    case 'markdown':
    case 'text':
    case 'unsupported':
    default:
      return 'file'
  }
}

type LoadState =
  | { status: 'idle' }
  | { status: 'loading' }
  | { status: 'text'; text: string; byteLength: number }
  | { status: 'image'; blobUrl: string; byteLength: number }
  | { status: 'error'; error: string }

export function ArtifactInspector({
  artifact,
  onSelect,
}: {
  artifact: ArtifactSelection
  onSelect: (sel: InspectorSelection) => void
}) {
  const classification = useMemo(
    () =>
      classifyArtifact({
        name: artifact.name,
        mime: artifact.mime,
        contentKind: artifact.contentKind,
      }),
    [artifact.name, artifact.mime, artifact.contentKind],
  )
  const blobSha = useMemo(() => shaOf(artifact.blobRef), [artifact.blobRef])
  const maxBytes = useMemo(() => artifactMaxBytesFor(classification), [classification])

  const [attempt, setAttempt] = useState(0)
  const [state, setState] = useState<LoadState>({ status: 'idle' })
  const [copied, setCopied] = useState(false)
  const [htmlBusy, setHtmlBusy] = useState(false)
  const [htmlErr, setHtmlErr] = useState<string | null>(null)
  const [fullscreenOpen, setFullscreenOpen] = useState(false)
  const blobHandleRef = useRef<ManagedBlobUrl | null>(null)

  useEffect(() => {
    setCopied(false)
    setHtmlErr(null)
    setHtmlBusy(false)
    setFullscreenOpen(false)

    // Release any previous blob: URL immediately on switch before loading the next artifact.
    blobHandleRef.current?.revoke()
    blobHandleRef.current = null

    if (classification.mode === 'blocked_svg' || classification.mode === 'unsupported') {
      setState({ status: 'idle' })
      return
    }

    const effectiveMaxBytes = classification.mode === 'html_external' ? HTML_MAX : maxBytes

    // Fast path for pre-loaded inline text (e.g. TaskInspector expanding an already-pulled diff or inline HTML).
    if (classification.mode !== 'image' && typeof artifact.inlineText === 'string') {
      const byteLength = new TextEncoder().encode(artifact.inlineText).byteLength
      if (byteLength > effectiveMaxBytes) {
        setState({ status: 'error', error: `内容超过 ${fmtBytes(effectiveMaxBytes)} 预览上限` })
        return
      }
      setState({ status: 'text', text: artifact.inlineText, byteLength })
      return
    }

    if (!blobSha) {
      if (classification.mode === 'html_external') {
        setState({ status: 'idle' })
      } else {
        setState({ status: 'error', error: '缺少有效的交付物内容引用' })
      }
      return
    }

    if (typeof artifact.size === 'number' && artifact.size > effectiveMaxBytes) {
      setState({
        status: 'error',
        error: `文件体积 ${fmtBytes(artifact.size)} 超过 ${fmtBytes(effectiveMaxBytes)} 右栏预览上限`,
      })
      return
    }

    let alive = true
    setState({ status: 'loading' })

    void pullBlob(blobSha, effectiveMaxBytes, { request: (m, p, o) => conn.request(m, p, o) }).then((res) => {
      if (!alive) return
      if (!res.ok) {
        setState({ status: 'error', error: res.error })
        return
      }
      if (classification.mode === 'image') {
        const created = createSafeImageBlobUrl(res.bytes, classification.safeMime)
        if (!created.ok) {
          setState({ status: 'error', error: created.error })
          return
        }
        blobHandleRef.current = created.handle
        setState({ status: 'image', blobUrl: created.handle.url, byteLength: res.bytes.byteLength })
        return
      }
      setState({ status: 'text', text: decodeText(res.bytes), byteLength: res.bytes.byteLength })
    })

    return () => {
      alive = false
      blobHandleRef.current?.revoke()
      blobHandleRef.current = null
    }
  }, [artifact.id, artifact.inlineText, artifact.size, blobSha, classification, maxBytes, attempt])

  const parsedMd = useMemo(
    () => (classification.mode === 'markdown' && state.status === 'text' ? parseMarkdown(state.text) : null),
    [classification.mode, state],
  )

  const parsedDiff = useMemo(
    () => (classification.mode === 'diff' && state.status === 'text' ? splitDiff(state.text) : null),
    [classification.mode, state],
  )

  const displaySize =
    state.status === 'text' || state.status === 'image'
      ? state.byteLength
      : typeof artifact.size === 'number' && artifact.size > 0
        ? artifact.size
        : null

  const normalizedMime = normalizeMime(artifact.mime)
  const canCopyText = state.status === 'text' && state.text.length > 0

  const handleCopy = () => {
    if (state.status !== 'text') return
    void navigator.clipboard?.writeText(state.text).then(() => {
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1600)
    })
  }

  const handleOpenExternalHtml = async () => {
    if (!blobSha || htmlBusy) return
    setHtmlBusy(true)
    setHtmlErr(null)
    const r = await pullAndOpenHtml(
      { sha: blobSha, name: artifact.name, size: artifact.size ?? 0 },
      { request: (m, p, o) => conn.request(m, p, o), open: bridge?.html?.open },
    )
    setHtmlBusy(false)
    if (!r.ok) setHtmlErr(r.error)
  }

  const isWarnHeader = classification.mode === 'blocked_svg'

  return (
    <div data-testid="artifact-inspector" className="flex flex-col gap-3 min-w-0">
      {/* Compact Artifact Metadata Header (+ optional back link to source entity) */}
      <div className="pb-3 border-b border-[var(--border-subtle)] flex flex-col gap-2 min-w-0">
        {artifact.backTo ? (
          <div>
            <button
              type="button"
              data-testid="artifact-back-btn"
              onClick={() => onSelect(artifact.backTo!)}
              className="inline-flex items-center gap-1 px-1.5 py-0.5 -ml-1.5 rounded-[var(--r-micro)] text-xs text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
            >
              <Icon name="chevron" size={12} className="rotate-180 text-[var(--ink-tertiary)]" />
              <span>{BACK_LABELS[artifact.backTo.kind] ?? '返回'}</span>
            </button>
          </div>
        ) : null}
        <div className="flex items-start justify-between gap-2 min-w-0">
          <div className="flex items-start gap-2.5 min-w-0 flex-1">
            <div
              className={`w-7 h-7 rounded-[var(--r-inset)] flex items-center justify-center shrink-0 mt-0.5 ${
                isWarnHeader
                  ? 'bg-[var(--status-pending-bg)] text-[var(--status-warn)]'
                  : 'bg-[var(--bg-subtle)] text-[var(--accent)]'
              }`}
            >
              <Icon name={iconForClassification(classification)} size={14} />
            </div>
            <div className="min-w-0 flex-1">
              <h3
                data-testid="artifact-name"
                title={artifact.name}
                className="text-[13.5px] font-semibold leading-snug text-[var(--ink-primary)] break-words"
              >
                {artifact.name}
              </h3>
              <div className="mt-1 flex flex-wrap items-center gap-1.5 text-[11.5px] text-[var(--ink-tertiary)]">
                <span
                  className={`px-1.5 py-[2px] rounded-[var(--r-micro)] font-medium whitespace-nowrap ${
                    isWarnHeader
                      ? 'bg-[var(--status-pending-bg)] text-[var(--status-warn)]'
                      : 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)]'
                  }`}
                >
                  {classification.mode === 'html_external' ? 'HTML 隔离预览' : artifactModeLabel(classification)}
                </span>
                {normalizedMime ? (
                  <span className="font-mono truncate max-w-[160px]" title={normalizedMime}>
                    {normalizedMime}
                  </span>
                ) : null}
                {displaySize !== null ? (
                  <span className="ut-num whitespace-nowrap">· {fmtBytes(displaySize)}</span>
                ) : null}
              </div>
            </div>
          </div>
          {canCopyText ? (
            <button
              type="button"
              data-testid="artifact-copy-btn"
              onClick={handleCopy}
              className="ut-btn-ghost px-2 py-1 text-xs inline-flex items-center gap-1 shrink-0 whitespace-nowrap"
            >
              <Icon name={copied ? 'check' : 'copy'} size={12} className={copied ? 'text-[var(--status-ok)]' : ''} />
              <span className={copied ? 'text-[var(--status-ok)]' : ''}>{copied ? '已复制' : '复制'}</span>
            </button>
          ) : null}
        </div>
      </div>

      {/* Body Area */}
      {classification.mode === 'blocked_svg' ? (
        <div
          data-testid="artifact-svg-blocked"
          className="p-3.5 rounded-[var(--r-inset)] border border-[var(--status-warn)]/30 bg-[var(--status-pending-bg)] flex items-start gap-2.5 text-xs leading-relaxed"
        >
          <Icon name="shield" size={15} className="text-[var(--status-warn)] shrink-0 mt-0.5" />
          <div className="min-w-0">
            <div className="font-medium text-[var(--ink-primary)]">已拦截 SVG 内联预览</div>
            <p className="mt-1 text-[var(--ink-secondary)]">{classification.reason}</p>
          </div>
        </div>
      ) : classification.mode === 'html_external' ? (
        <div data-testid="artifact-html-external" className="flex flex-col gap-2.5 min-w-0">
          {state.status === 'loading' ? (
            <div
              data-testid="artifact-loading"
              className="py-6 flex items-center justify-center gap-2 text-xs text-[var(--ink-tertiary)]"
            >
              <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
              <span>正在加载隔离 HTML 预览…</span>
            </div>
          ) : state.status === 'text' ? (
            <InlineWidgetFrame
              id={`inspector-${artifact.id}`}
              html={state.text}
              title={artifact.name}
              compact
              maxHeight={640}
              onExpandFullscreen={() => setFullscreenOpen(true)}
              className="my-0"
            />
          ) : state.status === 'error' ? (
            <div
              data-testid="artifact-error"
              className="p-3 rounded-[var(--r-inset)] border border-[var(--status-danger)]/25 bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)] flex items-start justify-between gap-2"
            >
              <span className="min-w-0 break-words leading-relaxed">{state.error}</span>
              <button
                type="button"
                data-testid="artifact-retry-btn"
                onClick={() => setAttempt((n) => n + 1)}
                className="ut-btn-sec px-2 py-1 text-xs shrink-0 text-[var(--ink-primary)]"
              >
                重试
              </button>
            </div>
          ) : null}

          <div className="p-2.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/55 flex flex-wrap items-center justify-between gap-2 text-xs">
            <span className="text-[var(--ink-secondary)]">隔离沙箱预览 · 支持切换联网/离线或系统浏览器打开</span>
            <div className="flex items-center gap-1.5 shrink-0">
              {state.status === 'text' || blobSha ? (
                <button
                  type="button"
                  data-testid="artifact-html-fullscreen-btn"
                  onClick={() => setFullscreenOpen(true)}
                  className="ut-btn-sec px-2.5 py-1 text-xs font-medium"
                >
                  展开全屏预览
                </button>
              ) : null}
              {blobSha ? (
                <button
                  type="button"
                  data-testid="artifact-open-html-btn"
                  disabled={htmlBusy}
                  onClick={() => void handleOpenExternalHtml()}
                  className="ut-btn-primary px-2.5 py-1 text-xs font-medium inline-flex items-center gap-1"
                >
                  <Icon name="external" size={11} />
                  <span>{htmlBusy ? '校验中…' : '在系统浏览器打开'}</span>
                </button>
              ) : null}
            </div>
          </div>
          {htmlErr ? <div className="text-xs text-[var(--status-danger)]">{htmlErr}</div> : null}

          <ArtifactPreviewModal
            open={fullscreenOpen}
            onClose={() => setFullscreenOpen(false)}
            blobHtml={blobSha ? { sha: blobSha, name: artifact.name, size: artifact.size } : null}
            inlineHtml={
              !blobSha && state.status === 'text'
                ? { id: `inspector-${artifact.id}`, title: artifact.name, html: state.text }
                : null
            }
          />
        </div>
      ) : classification.mode === 'unsupported' ? (
        <div
          data-testid="artifact-unsupported"
          className="p-3.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/65 flex items-start gap-2.5 text-xs leading-relaxed text-[var(--ink-secondary)]"
        >
          <Icon name="file" size={15} className="text-[var(--ink-tertiary)] shrink-0 mt-0.5" />
          <div className="min-w-0">
            <div className="font-medium text-[var(--ink-primary)]">暂不支持直接预览</div>
            <p className="mt-1">{classification.reason}</p>
          </div>
        </div>
      ) : state.status === 'loading' ? (
        <div
          data-testid="artifact-loading"
          className="py-6 flex items-center justify-center gap-2 text-xs text-[var(--ink-tertiary)]"
        >
          <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
          <span>正在拉取交付物…</span>
        </div>
      ) : state.status === 'error' ? (
        <div
          data-testid="artifact-error"
          className="p-3 rounded-[var(--r-inset)] border border-[var(--status-danger)]/25 bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)] flex items-start justify-between gap-2"
        >
          <span className="min-w-0 break-words leading-relaxed">{state.error}</span>
          <button
            type="button"
            data-testid="artifact-retry-btn"
            onClick={() => setAttempt((n) => n + 1)}
            className="ut-btn-sec px-2 py-1 text-xs shrink-0 text-[var(--ink-primary)]"
          >
            重试
          </button>
        </div>
      ) : state.status === 'image' && state.blobUrl.startsWith('blob:') ? (
        <div data-testid="artifact-image" className="min-w-0">
          <SafeBlobImage src={state.blobUrl} alt={artifact.name} />
        </div>
      ) : state.status === 'text' ? (
        classification.mode === 'markdown' && parsedMd ? (
          <div
            data-testid="artifact-markdown"
            className="min-w-0 text-[13.5px] leading-[1.68] [&>div>*:first-child]:mt-0"
          >
            <Markdown tree={parsedMd} />
          </div>
        ) : classification.mode === 'diff' && parsedDiff ? (
          <div data-testid="artifact-diff" className="min-w-0">
            <DiffView diff={parsedDiff} />
          </div>
        ) : classification.mode === 'code' ? (
          <div data-testid="artifact-code" className="min-w-0 -mt-2">
            <CodeBlock text={state.text} lang={classification.lang} />
          </div>
        ) : (
          <pre
            data-testid="artifact-text"
            className="m-0 p-3 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] font-mono text-xs leading-[1.65] text-[var(--ink-primary)] whitespace-pre-wrap break-words select-text overflow-x-auto"
          >
            {state.text}
          </pre>
        )
      ) : null}
    </div>
  )
}
