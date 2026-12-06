// Read-only Workspace Files browser mounted inside InspectorPane ("工作区文件" tab).
// Fetches GET /api/v1/workspace/files, filters filenames, previews files in LocalFilePreviewModal,
// and lets users insert `@<path>` directly into the active chat or war room composer.
import { AtSign, Folder, FolderUp } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  WorkspaceListRes,
  type WorkspaceEntry,
  type WorkspaceRootInfo,
} from '../../../../../protocol/api/search.ts'
import { conn, useConn } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { fmtBytes } from '../../lib/runtime.tsx'
import {
  directoryBreadcrumbs,
  dispatchComposerInsert,
  filterWorkspaceEntries,
  formatFileMention,
  parentWorkspacePath,
} from '../../lib/workbench.ts'
import { SelectField, toast } from '../ui.tsx'
import { LocalFilePreviewModal } from './LocalFilePreviewModal.tsx'

export function WorkspaceFilesPane({
  onInsertMention,
}: {
  onInsertMention?: (mention: string) => void
}) {
  const connState = useConn()
  const [root, setRoot] = useState<string>('')
  const [roots, setRoots] = useState<WorkspaceRootInfo[]>([])
  const [currentPath, setCurrentPath] = useState<string>('')
  const [entries, setEntries] = useState<WorkspaceEntry[]>([])
  const [query, setQuery] = useState('')
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [unsupported, setUnsupported] = useState(false)
  const [previewPath, setPreviewPath] = useState<string | null>(null)
  const [tick, setTick] = useState(0)

  const loadDirectory = useCallback(async () => {
    if (connState.s !== 'live') {
      setLoading(false)
      return
    }
    setLoading(true)
    setError(null)
    try {
      const q: Record<string, string> = {}
      if (currentPath) q.path = currentPath
      if (root) q.root = root
      const res = await conn.request('GET', '/api/v1/workspace/files', Object.keys(q).length ? { query: q } : undefined)
      if (res.status === 404 || res.status === 501) {
        setUnsupported(true)
        setEntries([])
        return
      }
      if (res.status >= 200 && res.status < 300) {
        const parsed = WorkspaceListRes.safeParse(res.body)
        if (parsed.success) {
          setUnsupported(false)
          setEntries(parsed.data.entries)
          if (parsed.data.roots && parsed.data.roots.length > 0) {
            setRoots(parsed.data.roots)
          }
          if (!root && parsed.data.root) {
            setRoot(parsed.data.root)
          }
          return
        }
        setError('工作区目录数据结构无效')
        return
      }
      const msg = (res.body as { error?: string } | null)?.error
      setError(msg ? `${res.status}: ${msg}` : `加载目录失败（${res.status}）`)
    } catch (e) {
      setError(e instanceof Error ? e.message : '连接中断')
    } finally {
      setLoading(false)
    }
  }, [connState.s, currentPath, root])

  useEffect(() => {
    void loadDirectory()
  }, [loadDirectory, tick])

  const filtered = useMemo(() => filterWorkspaceEntries(entries, query), [entries, query])
  const crumbs = useMemo(() => directoryBreadcrumbs(currentPath), [currentPath])

  const handleInsertPath = (filePath: string) => {
    const mention = formatFileMention(filePath)
    if (!mention) return
    if (onInsertMention) {
      onInsertMention(mention)
    } else {
      dispatchComposerInsert(mention)
    }
    toast.message(`已插入 ${mention.trim()}`)
  }

  return (
    <div data-testid="workspace-files-pane" className="flex flex-col gap-2.5 min-w-0">
      {/* Root selector (when multiple workspace roots exist) + Refresh */}
      <div className="flex items-center gap-1.5">
        {roots.length > 1 ? (
          <SelectField
            value={root}
            onChange={(next) => {
              setRoot(next)
              setCurrentPath('')
              setQuery('')
            }}
            ariaLabel="切换工作区根目录"
            className="flex-1 min-w-0"
          >
            {roots.map((r) => (
              <option key={r.id} value={r.id}>
                {r.label}
              </option>
            ))}
          </SelectField>
        ) : (
          <div className="flex-1 min-w-0 text-xs text-[var(--ink-secondary)] font-medium truncate">
            {roots[0]?.label || root || '只读项目工作区'}
          </div>
        )}
        <button
          type="button"
          data-testid="workspace-files-refresh"
          title="刷新当前目录"
          aria-label="刷新目录"
          onClick={() => setTick((t) => t + 1)}
          className="ut-btn-ghost p-1.5 shrink-0"
        >
          <Icon name="refresh" size={13} />
        </button>
      </div>

      {/* Filename Filter */}
      <div className="flex items-center gap-1.5 px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] focus-within:border-[var(--accent)]">
        <Icon name="search" size={12} className="text-[var(--ink-tertiary)] shrink-0" />
        <input
          type="text"
          data-testid="workspace-files-filter"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          placeholder="筛选当前目录文件…"
          className="flex-1 min-w-0 bg-transparent text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none"
        />
        {query ? (
          <button
            type="button"
            aria-label="清除筛选"
            onClick={() => setQuery('')}
            className="text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)]"
          >
            <Icon name="close" size={11} />
          </button>
        ) : null}
      </div>

      {/* Breadcrumbs */}
      {currentPath ? (
        <div
          data-testid="workspace-files-breadcrumbs"
          className="flex items-center gap-1 flex-wrap px-2 py-1 rounded-[var(--r-micro)] bg-[var(--bg-subtle)]/70 border border-[var(--border-subtle)] text-[11.5px]"
        >
          <button
            type="button"
            data-testid="workspace-files-up"
            title="返回上一级"
            onClick={() => {
              setQuery('')
              setCurrentPath(parentWorkspacePath(currentPath))
            }}
            className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-surface)]"
          >
            <FolderUp size={13} />
          </button>
          <button
            type="button"
            onClick={() => {
              setQuery('')
              setCurrentPath('')
            }}
            className="text-[var(--ink-tertiary)] hover:text-[var(--accent)] transition-colors"
          >
            根目录
          </button>
          {crumbs.map((c, idx) => (
            <span key={c.path} className="inline-flex items-center gap-1 min-w-0">
              <span className="text-[var(--ink-tertiary)]">/</span>
              <button
                type="button"
                onClick={() => {
                  setQuery('')
                  setCurrentPath(c.path)
                }}
                className={`truncate max-w-[120px] transition-colors ${
                  idx === crumbs.length - 1
                    ? 'text-[var(--ink-primary)] font-medium'
                    : 'text-[var(--ink-tertiary)] hover:text-[var(--accent)]'
                }`}
              >
                {c.label}
              </button>
            </span>
          ))}
        </div>
      ) : null}

      {/* Listing Body */}
      {connState.s !== 'live' ? (
        <div className="py-6 text-center text-xs text-[var(--ink-tertiary)]">
          连通主节点后可浏览只读工作区文件
        </div>
      ) : unsupported ? (
        <div
          data-testid="workspace-files-unsupported"
          className="p-3 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/55 text-xs text-[var(--ink-secondary)] leading-relaxed"
        >
          当前主节点尚未启用只读工作区文件浏览接口（需 v0.27+）。
        </div>
      ) : loading && entries.length === 0 ? (
        <div className="py-6 flex items-center justify-center gap-2 text-xs text-[var(--ink-tertiary)]">
          <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
          <span>正在加载目录…</span>
        </div>
      ) : error ? (
        <div className="p-3 rounded-[var(--r-inset)] border border-[var(--status-danger)]/25 bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)] flex items-center justify-between gap-2">
          <span className="break-words">{error}</span>
          <button
            type="button"
            onClick={() => setTick((t) => t + 1)}
            className="ut-btn-sec px-2 py-0.5 text-xs text-[var(--ink-primary)] shrink-0"
          >
            重试
          </button>
        </div>
      ) : filtered.length === 0 ? (
        <div className="py-6 text-center text-xs text-[var(--ink-tertiary)]">
          {query ? `当前目录下没有匹配「${query}」的文件` : '此目录为空'}
        </div>
      ) : (
        <div data-testid="workspace-files-list" className="flex flex-col gap-0.5">
          {filtered.map((entry) => {
            const isDir = entry.kind === 'dir'
            return (
              <div
                key={entry.path}
                data-testid={`workspace-entry-${entry.path}`}
                className="group flex items-center gap-1.5 px-2 py-1.5 rounded-[var(--r-inset)] hover:bg-[var(--bg-subtle)] transition-colors min-w-0"
              >
                <button
                  type="button"
                  onClick={() => {
                    if (isDir) {
                      setQuery('')
                      setCurrentPath(entry.path)
                    } else {
                      setPreviewPath(entry.path)
                    }
                  }}
                  title={isDir ? `进入目录 ${entry.path}` : `预览文件 ${entry.path}`}
                  className="flex-1 min-w-0 flex items-center gap-2 text-left text-xs"
                >
                  {isDir ? (
                    <Folder size={13} className="text-[var(--accent)] shrink-0" />
                  ) : (
                    <Icon name="file" size={13} className="text-[var(--ink-tertiary)] shrink-0" />
                  )}
                  <span className="flex-1 min-w-0 truncate text-[var(--ink-primary)]">
                    {entry.name}
                  </span>
                  {!isDir && entry.size != null ? (
                    <span className="text-[11px] font-mono ut-num text-[var(--ink-tertiary)] shrink-0 group-hover:hidden">
                      {fmtBytes(entry.size)}
                    </span>
                  ) : null}
                  {isDir ? (
                    <Icon name="chevron" size={11} className="text-[var(--ink-tertiary)] shrink-0" />
                  ) : null}
                </button>
                {!isDir ? (
                  <button
                    type="button"
                    data-testid={`workspace-insert-${entry.path}`}
                    title={`插入 @${entry.path} 到当前输入框`}
                    aria-label={`插入 @${entry.path}`}
                    onClick={() => handleInsertPath(entry.path)}
                    className="opacity-0 group-hover:opacity-100 focus:opacity-100 px-1.5 py-0.5 rounded-[var(--r-micro)] text-[11px] font-mono text-[var(--accent)] hover:bg-[var(--accent-soft)] inline-flex items-center gap-0.5 shrink-0 transition-opacity"
                  >
                    <AtSign size={11} />
                  </button>
                ) : null}
              </div>
            )
          })}
        </div>
      )}

      <LocalFilePreviewModal
        open={previewPath !== null}
        path={previewPath}
        root={root || undefined}
        onClose={() => setPreviewPath(null)}
        onInsertMention={onInsertMention}
      />
    </div>
  )
}
