// Global Knowledge Base Search Modal (⌘K inside Project Knowledge Workbench).
// Queries `GET /api/v1/search?scope=kb&q=...` with canonical-only default and explicit `含历史旧版` toggle.
import { FileText } from 'lucide-react'
import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react'
import { SearchRes, type SearchHit } from '../../../../../protocol/api/search.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { Switch } from '../../components/ui.tsx'
import { conn, useConn } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { highlightMatchSegments, parseSearchHitRef } from '../../lib/workbench.ts'
import { formatRelativeTimeZh } from './kb-helpers.ts'

function HighlightSpan({ text, query }: { text: string; query: string }) {
  const segs = highlightMatchSegments(text, query)
  return (
    <>
      {segs.map((s, i) =>
        s.match ? (
          <mark
            key={i}
            className="bg-[var(--accent-soft)] text-[var(--accent)] rounded-[2px] px-0.5 font-medium"
          >
            {s.text}
          </mark>
        ) : (
          <span key={i}>{s.text}</span>
        ),
      )}
    </>
  )
}

export function KbSearchModal({
  open,
  onClose,
  onSelectDoc,
}: {
  open: boolean
  onClose: () => void
  onSelectDoc: (artifactId: string) => void
}) {
  const dlgRef = useRef<HTMLDialogElement>(null)
  const inputRef = useRef<HTMLInputElement>(null)
  const listId = useId()
  const connState = useConn()

  const [query, setQuery] = useState('')
  const [includeLegacy, setIncludeLegacy] = useState(false)
  const [hits, setHits] = useState<SearchHit[]>([])
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [activeIdx, setActiveIdx] = useState(0)
  const reqSeqRef = useRef(0)

  useLayoutEffect(() => {
    const d = dlgRef.current
    if (!d) return
    if (open) {
      setQuery('')
      setIncludeLegacy(false)
      setHits([])
      setError(null)
      setActiveIdx(0)
      if (!d.open) d.showModal()
      inputRef.current?.focus()
    } else if (d.open) {
      d.close()
    }
  }, [open])

  useEffect(() => {
    const q = query.trim()
    if (!open || connState.s !== 'live' || q.length < 1) {
      setHits([])
      setLoading(false)
      setError(null)
      return
    }
    const seq = ++reqSeqRef.current
    setLoading(true)
    setError(null)

    const timer = window.setTimeout(() => {
      void conn
        .request('GET', '/api/v1/search', {
          query: {
            scope: 'kb',
            q,
            limit: '30',
            include_legacy: includeLegacy ? '1' : '0',
          },
        })
        .then((res) => {
          if (reqSeqRef.current !== seq) return
          if (res.status >= 200 && res.status < 300) {
            const parsed = SearchRes.safeParse(res.body)
            setHits(parsed.success ? parsed.data.hits : [])
            setActiveIdx(0)
          } else {
            const msg = (res.body as { error?: string } | null)?.error
            setHits([])
            setError(msg || `检索服务暂不可用（状态码 ${res.status}）`)
          }
        })
        .catch(() => {
          if (reqSeqRef.current !== seq) return
          setHits([])
          setError('连接中断，无法检索知识库')
        })
        .finally(() => {
          if (reqSeqRef.current === seq) setLoading(false)
        })
    }, 160)

    return () => window.clearTimeout(timer)
  }, [open, query, includeLegacy, connState.s])

  const openHit = (hit: SearchHit | undefined) => {
    if (!hit) return
    const parsed = parseSearchHitRef(hit.ref)
    const artifactId = parsed?.kind === 'kb' ? parsed.id : hit.id
    if (!artifactId) return
    onClose()
    onSelectDoc(artifactId)
  }

  return (
    <dialog
      ref={dlgRef}
      closedby="any"
      data-testid="kb-search-modal"
      aria-label="全局检索知识原件"
      className="ut-dialog ut-dialog-scale mx-auto mt-[10vh] w-[min(640px,calc(100vw-32px))]"
      onClose={onClose}
      onClick={(e) => {
        if (e.target !== dlgRef.current || !dlgRef.current.open) return
        const r = dlgRef.current.getBoundingClientRect()
        if (e.clientY < r.top || e.clientY > r.bottom || e.clientX < r.left || e.clientX > r.right) onClose()
      }}
    >
      <div className="ut-card overflow-hidden">
        {/* Search Input Header */}
        <div className="flex items-center gap-2 px-4 py-3 border-b border-[var(--border-subtle)]">
          <Icon name="search" size={16} className="text-[var(--ink-tertiary)] shrink-0" />
          <input
            ref={inputRef}
            type="text"
            data-testid="kb-search-input"
            role="combobox"
            aria-expanded="true"
            aria-controls={listId}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (isComposingKey(e.nativeEvent)) return
              if (e.key === 'ArrowDown') {
                e.preventDefault()
                setActiveIdx((i) => (hits.length ? (i + 1) % hits.length : 0))
              } else if (e.key === 'ArrowUp') {
                e.preventDefault()
                setActiveIdx((i) => (hits.length ? (i - 1 + hits.length) % hits.length : 0))
              } else if (e.key === 'Enter') {
                e.preventDefault()
                openHit(hits[activeIdx])
              }
            }}
            placeholder="搜索项目、文件名、正文或会议纪要…"
            className="flex-1 min-w-0 bg-transparent text-[14px] text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none"
          />
          {loading ? (
            <span className="w-2 h-2 rounded-full bg-[var(--accent)] animate-pulse shrink-0" />
          ) : null}
          <kbd className="ut-kbd">ESC</kbd>
        </div>

        {/* Anti-Legacy Scope Toggle Strip */}
        <div className="px-4 py-2 border-b border-[var(--border-subtle)] bg-[var(--bg-subtle)]/45 flex items-center justify-between gap-3 text-xs">
          <span className="text-[var(--ink-secondary)]">
            {includeLegacy
              ? '当前包含历史旧版与已归档资料（结果已附注状态标记）'
              : '默认仅检索现行权威版，避免过期旧稿误导'}
          </span>
          <label className="inline-flex items-center gap-2 shrink-0 cursor-pointer text-[var(--ink-primary)]">
            <span>含历史旧版</span>
            <Switch
              checked={includeLegacy}
              onChange={setIncludeLegacy}
              label="含历史旧版"
              testId="kb-search-include-legacy"
            />
          </label>
        </div>

        {error ? (
          <div className="px-4 py-2 bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)] border-b border-[var(--border-subtle)]">
            {error}
          </div>
        ) : null}

        {/* Hit List */}
        <div id={listId} role="listbox" aria-label="知识库检索结果" className="max-h-[400px] overflow-y-auto py-1.5">
          {!query.trim() ? (
            <div className="px-4 py-8 text-center text-xs text-[var(--ink-tertiary)]">
              输入关键词即可跨项目检索文档、飞书快照与历史对话
            </div>
          ) : hits.length === 0 ? (
            <div className="px-4 py-8 text-center text-xs text-[var(--ink-tertiary)]">
              {loading ? '正在检索现行知识库…' : '未找到匹配的文档；可尝试切换「含历史旧版」'}
            </div>
          ) : (
            hits.map((hit, i) => {
              const active = i === activeIdx
              const rel = formatRelativeTimeZh(hit.ts)
              return (
                <button
                  key={`${hit.id}-${i}`}
                  type="button"
                  role="option"
                  aria-selected={active}
                  data-testid={`kb-search-hit-${hit.id}`}
                  onMouseEnter={() => setActiveIdx(i)}
                  onClick={() => openHit(hit)}
                  className={`w-full px-4 py-2.5 text-left flex items-start gap-2.5 transition-colors ${
                    active ? 'bg-[var(--accent-soft)]' : 'hover:bg-[var(--bg-subtle)]/70'
                  }`}
                >
                  <FileText
                    size={14}
                    className={active ? 'text-[var(--accent)] mt-0.5 shrink-0' : 'text-[var(--ink-tertiary)] mt-0.5 shrink-0'}
                    aria-hidden="true"
                  />
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-[13px] font-medium text-[var(--ink-primary)] truncate">
                        <HighlightSpan text={hit.title || hit.id} query={query} />
                      </span>
                      {rel ? (
                        <span className="text-[11px] text-[var(--ink-tertiary)] ut-num shrink-0">{rel}</span>
                      ) : null}
                    </div>
                    {hit.snippet ? (
                      <p className="text-xs text-[var(--ink-secondary)] line-clamp-2 mt-0.5 leading-relaxed">
                        <HighlightSpan text={hit.snippet} query={query} />
                      </p>
                    ) : null}
                  </div>
                </button>
              )
            })
          )}
        </div>
      </div>
    </dialog>
  )
}
