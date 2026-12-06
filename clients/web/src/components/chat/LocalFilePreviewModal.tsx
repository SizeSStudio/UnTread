// Modal code/text viewer fetching GET /api/v1/workspace/file?path=&root=&line=
// Renders syntax-highlighted lines via shared tokenizer, highlights target line, and supports copy path + @ insert.
import { AtSign } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { WorkspaceReadRes, type WorkspaceReadRes as WorkspaceFileData } from '../../../../../protocol/api/search.ts'
import { highlight, splitRuns, TOKEN_COLORS, type Run } from '../../../../shared/src/render/code.ts'
import { conn, useConn } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { fmtBytes } from '../../lib/runtime.tsx'
import {
  dispatchComposerInsert,
  formatFileMention,
  inferCodeLangFromPath,
} from '../../lib/workbench.ts'
import { ModalSheet, toast } from '../ui.tsx'

function renderRuns(runs: Run[]) {
  return runs.map((r, i) =>
    r.cls && TOKEN_COLORS[r.cls] ? (
      <span key={i} style={{ color: TOKEN_COLORS[r.cls] }}>
        {r.text}
      </span>
    ) : (
      r.text
    ),
  )
}

export function LocalFilePreviewModal({
  open,
  path,
  root,
  line = null,
  onClose,
  onInsertMention,
}: {
  open: boolean
  path: string | null
  root?: string
  line?: number | null
  onClose: () => void
  onInsertMention?: (mention: string) => void
}) {
  const connState = useConn()
  const [data, setData] = useState<WorkspaceFileData | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [attempt, setAttempt] = useState(0)
  const [copiedPath, setCopiedPath] = useState(false)
  const [copiedBody, setCopiedBody] = useState(false)
  const highlightRowRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (!open || !path) {
      setData(null)
      setError(null)
      setLoading(false)
      return
    }
    if (connState.s !== 'live') {
      setError('当前未连通主节点，请重连后再预览工作区文件')
      setLoading(false)
      return
    }

    let alive = true
    setLoading(true)
    setError(null)
    const query: Record<string, string> = { path }
    if (root) query.root = root
    if (typeof line === 'number' && Number.isInteger(line) && line > 0) {
      query.line = String(line)
    }

    void conn
      .request('GET', '/api/v1/workspace/file', { query })
      .then((res) => {
        if (!alive) return
        if (res.status >= 200 && res.status < 300) {
          const parsed = WorkspaceReadRes.safeParse(res.body)
          if (parsed.success) {
            setData(parsed.data)
            setError(null)
          } else {
            setError('主节点返回的文件预览格式无效')
          }
          return
        }
        if (res.status === 404 || res.status === 501) {
          const msg = (res.body as { error?: string } | null)?.error
          setError(msg || '文件不存在，或当前主节点尚未启用工作区文件预览接口')
          return
        }
        const msg = (res.body as { error?: string } | null)?.error
        setError(msg ? `${res.status}: ${msg}` : `读取文件失败（${res.status}）`)
      })
      .catch((e) => {
        if (!alive) return
        setError(e instanceof Error ? e.message : '连接中断')
      })
      .finally(() => {
        if (alive) setLoading(false)
      })

    return () => {
      alive = false
    }
  }, [open, path, root, line, connState.s, attempt])

  const lang = useMemo(() => (path ? inferCodeLangFromPath(path) : ''), [path])
  const startLine = data?.start_line ?? 1

  const highlightedLines = useMemo(() => {
    if (!data || data.binary) return []
    return splitRuns(highlight(data.content, lang))
  }, [data, lang])

  // Auto-scroll highlighted target line into view once loaded
  useEffect(() => {
    if (!open || !data || !line) return
    const id = window.requestAnimationFrame(() => {
      highlightRowRef.current?.scrollIntoView({ block: 'center', behavior: 'smooth' })
    })
    return () => window.cancelAnimationFrame(id)
  }, [open, data, line])

  const pathWithLine = useMemo(() => {
    if (!path) return ''
    return typeof line === 'number' && line > 0 ? `${path}:${line}` : path
  }, [path, line])

  const handleCopyPath = () => {
    if (!pathWithLine) return
    void navigator.clipboard?.writeText(pathWithLine).then(() => {
      setCopiedPath(true)
      window.setTimeout(() => setCopiedPath(false), 1600)
    })
  }

  const handleCopyContent = () => {
    if (!data?.content) return
    void navigator.clipboard?.writeText(data.content).then(() => {
      setCopiedBody(true)
      window.setTimeout(() => setCopiedBody(false), 1600)
    })
  }

  const handleInsertMention = () => {
    if (!path) return
    const mention = formatFileMention(path, line)
    if (!mention) return
    if (onInsertMention) {
      onInsertMention(mention)
    } else {
      dispatchComposerInsert(mention)
    }
    toast.message(`已插入 ${mention.trim()}`)
    onClose()
  }

  const fileName = path ? path.slice(Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\')) + 1) : '文件预览'

  return (
    <ModalSheet
      open={open && Boolean(path)}
      onClose={onClose}
      title={fileName}
      subtitle={pathWithLine || undefined}
      width="820px"
    >
      <div data-testid="local-file-preview-modal" className="flex flex-col gap-3 min-w-0">
        {/* Toolbar */}
        <div className="flex items-center justify-between gap-2 flex-wrap pb-2.5 border-b border-[var(--border-subtle)] text-xs">
          <div className="flex items-center gap-2 min-w-0 flex-wrap text-[var(--ink-tertiary)]">
            {lang ? (
              <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] font-mono lowercase text-[var(--ink-secondary)]">
                {lang}
              </span>
            ) : null}
            {data ? (
              <>
                <span className="ut-num">{fmtBytes(data.size)}</span>
                {data.total_lines != null ? (
                  <span className="ut-num">· 共 {data.total_lines} 行</span>
                ) : null}
                {data.truncated ? (
                  <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--status-pending-bg)] text-[var(--status-warn)]">
                    仅展示片段
                  </span>
                ) : null}
              </>
            ) : null}
          </div>

          <div className="flex items-center gap-1.5 shrink-0 flex-wrap">
            <button
              type="button"
              data-testid="file-preview-copy-path"
              onClick={handleCopyPath}
              className="ut-btn-ghost px-2 py-1 text-xs inline-flex items-center gap-1"
            >
              <Icon name={copiedPath ? 'check' : 'copy'} size={12} className={copiedPath ? 'text-[var(--status-ok)]' : ''} />
              <span className={copiedPath ? 'text-[var(--status-ok)]' : ''}>
                {copiedPath ? '已复制路径' : '复制路径'}
              </span>
            </button>
            {data && !data.binary ? (
              <button
                type="button"
                data-testid="file-preview-copy-content"
                onClick={handleCopyContent}
                className="ut-btn-ghost px-2 py-1 text-xs inline-flex items-center gap-1"
              >
                <Icon name={copiedBody ? 'check' : 'copy'} size={12} className={copiedBody ? 'text-[var(--status-ok)]' : ''} />
                <span className={copiedBody ? 'text-[var(--status-ok)]' : ''}>
                  {copiedBody ? '已复制代码' : '复制内容'}
                </span>
              </button>
            ) : null}
            <button
              type="button"
              data-testid="file-preview-insert-mention"
              onClick={handleInsertMention}
              className="ut-btn-primary px-2.5 py-1 text-xs font-medium inline-flex items-center gap-1"
              title="将 @文件路径 插入到当前输入框"
            >
              <AtSign size={12} />
              <span>插入输入框</span>
            </button>
          </div>
        </div>

        {/* Content Body */}
        {loading ? (
          <div
            data-testid="file-preview-loading"
            className="py-12 flex items-center justify-center gap-2 text-xs text-[var(--ink-tertiary)]"
          >
            <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
            <span>正在读取文件内容…</span>
          </div>
        ) : error ? (
          <div
            data-testid="file-preview-error"
            className="p-3.5 rounded-[var(--r-inset)] border border-[var(--status-danger)]/25 bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)] flex items-center justify-between gap-2"
          >
            <span className="break-words">{error}</span>
            <button
              type="button"
              onClick={() => setAttempt((n) => n + 1)}
              className="ut-btn-sec px-2.5 py-1 text-xs text-[var(--ink-primary)] shrink-0"
            >
              重试
            </button>
          </div>
        ) : data?.binary ? (
          <div
            data-testid="file-preview-binary"
            className="p-5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/60 text-xs text-[var(--ink-secondary)] text-center"
          >
            该文件为二进制格式（{data.mime || 'binary'}，{fmtBytes(data.size)}），暂不支持文本预览。
          </div>
        ) : data ? (
          <div
            data-testid="file-preview-code"
            className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/55 overflow-x-auto max-h-[58vh] overflow-y-auto font-mono text-xs leading-[1.65] select-text"
          >
            <div className="py-2 min-w-max">
              {highlightedLines.map((runs, idx) => {
                const lineNo = startLine + idx
                const isTarget = typeof line === 'number' && line === lineNo
                return (
                  <div
                    key={lineNo}
                    ref={isTarget ? highlightRowRef : undefined}
                    data-line={lineNo}
                    data-highlighted={isTarget ? 'true' : undefined}
                    className={`flex items-start px-3 ${
                      isTarget
                        ? 'bg-[var(--accent-soft)] border-l-2 border-[var(--accent)]'
                        : 'hover:bg-[var(--bg-surface)]/50 border-l-2 border-transparent'
                    }`}
                  >
                    <span className="w-11 pr-3 text-right select-none shrink-0 text-[11px] ut-num text-[var(--ink-tertiary)]">
                      {lineNo}
                    </span>
                    <span className="whitespace-pre text-[var(--ink-primary)] flex-1">
                      {runs.length > 0 ? renderRuns(runs) : ' '}
                    </span>
                  </div>
                )
              })}
            </div>
          </div>
        ) : null}
      </div>
    </ModalSheet>
  )
}
