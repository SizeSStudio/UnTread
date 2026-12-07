// Center Tab 1: Layer 1 Living Entity Wiki Brief (`GET /api/v1/wiki/entity`).
// - Zone A: Owner-pinned conclusions (`POST /api/v1/wiki/curate` + 1-click Git Undo via `w5.rollbackMemory`)
// - Zone B: Auto-compiled status brief rendered via pure React AST (zero raw HTML sinks)
//   with clickable `[art:...]` chips opening that exact document in the Right Pane.
// - Graceful 404 fallback when `/api/v1/wiki/*` is not yet mounted on the connected Hub.
import { BookOpen, FileText, GitBranch, Lock, RefreshCw, RotateCcw, Shield, Users } from 'lucide-react'
import { memo, useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import type { DocClass, KbDocSummary } from '../../../../../protocol/api/kb.ts'
import { newOpId } from '../../../../shared/src/conn/writes.ts'
import type { LinkVerdict } from '../../../../shared/src/render/links.ts'
import { parseMarkdown, type MdNode } from '../../../../shared/src/render/md.ts'
import { toast } from '../../components/ui.tsx'
import { conn, useConn, w5 } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { matterStatusMeta } from '../../lib/matter-detail.ts'
import { CodeBlock } from '../../render/CodeBlock.tsx'
import { Markdown } from '../../render/Markdown.tsx'
import { useLinkGate } from '../../shell/LinkGate.tsx'
import {
  DOC_CLASS_LIST,
  formatEntityDisplayName,
  formatRelativeTimeZh,
  splitArtCitationSegments,
  type WikiCompileRes,
  type WikiCurateRes,
  type WikiEntityCard,
  type WikiEntityDetailRes,
} from './kb-helpers.ts'

// ── Pure React AST Markdown Renderer with Clickable [art:...] Chips (Zero Raw HTML) ───────────────────────────

type AskLink = (v: LinkVerdict, text?: string) => void

function plainInline(nodes: MdNode[]): string {
  return nodes
    .map((n) => (n.t === 'text' || n.t === 'code' ? n.text : 'c' in n ? plainInline(n.c) : ''))
    .join('')
}

function renderArtText(
  rawText: string,
  keyPrefix: string,
  docTitleById: ReadonlyMap<string, string>,
  onOpenDoc: (artifactId: string) => void,
): ReactNode {
  const segs = splitArtCitationSegments(rawText)
  if (segs.length === 1 && segs[0]!.kind === 'text') return rawText
  return segs.map((seg, idx) => {
    if (seg.kind === 'text') return <span key={`${keyPrefix}-t-${idx}`}>{seg.text}</span>
    const resolvedTitle = docTitleById.get(seg.artifactId)
    const shortLabel = resolvedTitle
      ? resolvedTitle.slice(0, 28) + (resolvedTitle.length > 28 ? '…' : '')
      : `原件 ${seg.artifactId.replace(/^art:/, '').slice(0, 14)}`
    return (
      <button
        key={`${keyPrefix}-a-${idx}`}
        type="button"
        data-testid={`wiki-art-chip-${seg.artifactId}`}
        onClick={() => onOpenDoc(seg.artifactId)}
        title={resolvedTitle ? `在右栏打开原件：${resolvedTitle}` : `在右栏打开原件 (${seg.artifactId})`}
        className="inline-flex items-center gap-1 mx-0.5 px-1.5 py-[1px] rounded-[var(--r-micro)] border border-[var(--accent)]/30 bg-[var(--accent-soft)] text-[var(--accent)] text-[11.5px] font-medium hover:border-[var(--accent)] transition-colors align-baseline"
      >
        <FileText size={10.5} className="shrink-0" aria-hidden="true" />
        <span className="max-w-[200px] truncate">{shortLabel}</span>
      </button>
    )
  })
}

function renderBriefInline(
  nodes: MdNode[],
  ask: AskLink,
  docTitleById: ReadonlyMap<string, string>,
  onOpenDoc: (artifactId: string) => void,
): ReactNode[] {
  return nodes.map((n, i) => {
    switch (n.t) {
      case 'text':
        return <span key={i}>{renderArtText(n.text, `t${i}`, docTitleById, onOpenDoc)}</span>
      case 'br':
        return n.soft ? ' ' : <br key={i} />
      case 'strong':
        return (
          <strong key={i} className="font-semibold text-[var(--ink-primary)]">
            {renderBriefInline(n.c, ask, docTitleById, onOpenDoc)}
          </strong>
        )
      case 'em':
        return (
          <em key={i} className="italic">
            {renderBriefInline(n.c, ask, docTitleById, onOpenDoc)}
          </em>
        )
      case 's':
        return (
          <del key={i} className="line-through opacity-65">
            {renderBriefInline(n.c, ask, docTitleById, onOpenDoc)}
          </del>
        )
      case 'code': {
        if (n.text.includes('[art:')) {
          return <span key={i}>{renderArtText(n.text, `c${i}`, docTitleById, onOpenDoc)}</span>
        }
        return (
          <code
            key={i}
            className="px-1.5 py-0.5 mx-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] border border-[var(--border-subtle)] font-mono text-[0.87em] text-[var(--ink-primary)]"
          >
            {n.text}
          </code>
        )
      }
      case 'link': {
        const label = plainInline(n.c)
        return (
          <button
            key={i}
            type="button"
            onClick={() => ask(n.verdict, label)}
            className="inline underline decoration-[var(--accent)]/50 underline-offset-2 text-[var(--accent)] hover:decoration-[var(--accent)] cursor-pointer text-left"
          >
            {renderBriefInline(n.c, ask, docTitleById, onOpenDoc)}
          </button>
        )
      }
      default:
        return null
    }
  })
}

function renderBriefBlock(
  n: MdNode,
  i: number,
  ask: AskLink,
  docTitleById: ReadonlyMap<string, string>,
  onOpenDoc: (artifactId: string) => void,
): ReactNode {
  switch (n.t) {
    case 'h': {
      const cls =
        n.level === 1
          ? 'text-[16px] font-semibold mt-4 mb-1.5 tracking-tight text-[var(--ink-primary)]'
          : n.level === 2
            ? 'text-[14.5px] font-semibold mt-3.5 mb-1 tracking-tight text-[var(--ink-primary)]'
            : 'text-[13.5px] font-semibold mt-2.5 mb-1 text-[var(--ink-primary)]'
      return (
        <div key={i} role="heading" aria-level={n.level} className={cls}>
          {renderBriefInline(n.c, ask, docTitleById, onOpenDoc)}
        </div>
      )
    }
    case 'p':
      return (
        <p key={i} className="my-1.5 leading-[1.7] text-[13.5px] text-[var(--ink-primary)]">
          {renderBriefInline(n.c, ask, docTitleById, onOpenDoc)}
        </p>
      )
    case 'pre':
      return <CodeBlock key={i} text={n.text.replace(/\n+$/, '')} lang={n.lang} open={n.open} />
    case 'quote':
      return (
        <blockquote
          key={i}
          className="my-2 pl-3 border-l-2 border-[var(--accent)]/40 text-[var(--ink-secondary)]"
        >
          {n.c.map((c, j) => renderBriefBlock(c, j, ask, docTitleById, onOpenDoc))}
        </blockquote>
      )
    case 'ul':
      return (
        <ul key={i} className="my-1.5 pl-5 list-disc space-y-1 text-[13.5px] leading-[1.68]">
          {n.c.map((li, j) => (
            <li key={j}>
              {li.t === 'li'
                ? li.c.map((c, k) => renderBriefBlock(c, k, ask, docTitleById, onOpenDoc))
                : renderBriefBlock(li, j, ask, docTitleById, onOpenDoc)}
            </li>
          ))}
        </ul>
      )
    case 'ol':
      return (
        <ol key={i} start={n.start} className="my-1.5 pl-5 list-decimal space-y-1 text-[13.5px] leading-[1.68]">
          {n.c.map((li, j) => (
            <li key={j}>
              {li.t === 'li'
                ? li.c.map((c, k) => renderBriefBlock(c, k, ask, docTitleById, onOpenDoc))
                : renderBriefBlock(li, j, ask, docTitleById, onOpenDoc)}
            </li>
          ))}
        </ol>
      )
    case 'hr':
      return <hr key={i} className="my-3 border-t border-[var(--border-subtle)]" />
    case 'table':
      return (
        <div key={i} className="my-2 overflow-x-auto rounded-[var(--r-inset)] border border-[var(--border-subtle)]">
          <table className="w-full text-left text-xs border-collapse">
            {n.c.map((sec, sIdx) => {
              if (sec.t === 'thead') {
                return (
                  <thead key={sIdx} className="bg-[var(--bg-subtle)] border-b border-[var(--border-subtle)]">
                    {sec.c.map((tr, rIdx) => (
                      <tr key={rIdx}>
                        {tr.t === 'tr'
                          ? tr.c.map((cell, cIdx) => (
                              <th key={cIdx} className="px-2.5 py-1.5 font-medium text-[var(--ink-secondary)]">
                                {'c' in cell ? renderBriefInline(cell.c, ask, docTitleById, onOpenDoc) : null}
                              </th>
                            ))
                          : null}
                      </tr>
                    ))}
                  </thead>
                )
              }
              if (sec.t === 'tbody') {
                return (
                  <tbody key={sIdx} className="divide-y divide-[var(--border-subtle)]">
                    {sec.c.map((tr, rIdx) => (
                      <tr key={rIdx}>
                        {tr.t === 'tr'
                          ? tr.c.map((cell, cIdx) => (
                              <td key={cIdx} className="px-2.5 py-1.5">
                                {'c' in cell ? renderBriefInline(cell.c, ask, docTitleById, onOpenDoc) : null}
                              </td>
                            ))
                          : null}
                      </tr>
                    ))}
                  </tbody>
                )
              }
              return null
            })}
          </table>
        </div>
      )
    case 'li':
    case 'root':
      return <div key={i}>{n.c.map((c, j) => renderBriefBlock(c, j, ask, docTitleById, onOpenDoc))}</div>
    default:
      return (
        <span key={i} className="text-[13.5px]">
          {renderBriefInline([n], ask, docTitleById, onOpenDoc)}
        </span>
      )
  }
}

const EMPTY_TITLE_MAP: ReadonlyMap<string, string> = new Map()

export const ZoneBMarkdown = memo(function ZoneBMarkdown({
  markdown,
  docTitleById = EMPTY_TITLE_MAP,
  onOpenDoc,
}: {
  markdown: string
  docTitleById?: ReadonlyMap<string, string>
  onOpenDoc: (artifactId: string) => void
}) {
  const ask = useLinkGate()
  const tree = useMemo(() => parseMarkdown(markdown), [markdown])
  if (tree.t !== 'root') return null
  return (
    <div data-testid="wiki-zone-b-content" className="min-w-0 break-words select-text">
      {tree.c.map((c, i) => renderBriefBlock(c, i, ask, docTitleById, onOpenDoc))}
    </div>
  )
})

// ── Main Wiki Brief Tab Component ─────────────────────────────────────────────────────────────────────────────

export interface KbWikiBriefTabProps {
  entity: WikiEntityCard | null
  entityId: string
  refreshNonce: number
  entityDocs: readonly KbDocSummary[]
  onOpenDoc: (artifactId: string) => void
  onSwitchToDocs: (docClass?: DocClass | null) => void
  onOpenMatter?: (matterId: string) => void
  onEntityMutated: () => void
}

export function KbWikiBriefTab({
  entity,
  entityId,
  refreshNonce,
  entityDocs,
  onOpenDoc,
  onSwitchToDocs,
  onOpenMatter,
  onEntityMutated,
}: KbWikiBriefTabProps) {
  const connState = useConn()
  const [detail, setDetail] = useState<WikiEntityDetailRes | null>(null)
  const [loading, setLoading] = useState(false)
  const [unavailable, setUnavailable] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const briefReqSeqRef = useRef(0)
  const prevEntityIdRef = useRef<string | null>(null)
  const [editingZoneA, setEditingZoneA] = useState(false)
  const [zoneADraft, setZoneADraft] = useState('')
  const [curateReason, setCurateReason] = useState('')
  const [savingZoneA, setSavingZoneA] = useState(false)
  const [staleConflict, setStaleConflict] = useState(false)
  const [undoSha, setUndoSha] = useState<string | null>(null)
  const [rollingBack, setRollingBack] = useState(false)
  const [compiling, setCompiling] = useState(false)

  const docTitleById = useMemo(() => {
    const m = new Map<string, string>()
    for (const d of entityDocs) m.set(d.id, d.title)
    return m
  }, [entityDocs])

  const loadEntityBrief = useCallback(async () => {
    const reqSeq = ++briefReqSeqRef.current
    if (connState.s !== 'live' || !entityId) {
      setLoading(false)
      return
    }
    setLoading(true)
    setError(null)
    setUnavailable(false)
    try {
      const res = await conn.request('GET', '/api/v1/wiki/entity', {
        query: { entity_id: entityId },
      })
      if (briefReqSeqRef.current !== reqSeq) return
      if (res.status >= 200 && res.status < 300) {
        const data = res.body as WikiEntityDetailRes
        setDetail(data)
        setStaleConflict(false)
        setEditingZoneA(false)
        setZoneADraft(data.zone_a ?? '')
        return
      }
      if (res.status === 404 || res.status === 405 || res.status === 501) {
        setDetail(null)
        setUnavailable(true)
        return
      }
      const msg = (res.body as { error?: string } | null)?.error
      setError(msg || `加载项目简报失败（状态码 ${res.status}）`)
    } catch (e) {
      if (briefReqSeqRef.current !== reqSeq) return
      setError(e instanceof Error ? e.message : '连接中断，无法读取项目简报')
    } finally {
      if (briefReqSeqRef.current === reqSeq) setLoading(false)
    }
  }, [connState.s, entityId])

  useEffect(() => {
    const switched = prevEntityIdRef.current !== entityId
    prevEntityIdRef.current = entityId
    if (switched) {
      setDetail(null)
      setEditingZoneA(false)
      setZoneADraft('')
      setStaleConflict(false)
      setUndoSha(null)
      setCurateReason('')
    }
    void loadEntityBrief()
    return () => {
      briefReqSeqRef.current += 1
    }
  }, [entityId, loadEntityBrief, refreshNonce])

  const handleSaveZoneA = async () => {
    if (savingZoneA || !entityId) return
    const targetEntityId = entityId
    setSavingZoneA(true)
    setStaleConflict(false)
    try {
      const body: Record<string, unknown> = {
        entity_id: targetEntityId,
        zone_a: zoneADraft,
      }
      if (detail?.entity?.id === targetEntityId && detail.hash) body.hash = detail.hash
      if (curateReason.trim()) body.reason = curateReason.trim()

      const res = await conn.request('POST', '/api/v1/wiki/curate', {
        body,
        client_op_id: newOpId(),
      })
      if (res.status >= 200 && res.status < 300) {
        const saved = res.body as WikiCurateRes
        setEditingZoneA(false)
        setCurateReason('')
        const nextSha = saved.commit_sha ?? null
        setUndoSha(nextSha)
        setDetail((prev) =>
          prev
            ? {
                ...prev,
                exists: true,
                zone_a: zoneADraft,
                hash: saved.hash || prev.hash,
                commit_sha: nextSha ?? prev.commit_sha,
              }
            : prev,
        )
        toast.success('已保存项目定论（后续自动重编将严格保留）', {
          ...(nextSha
            ? {
                action: {
                  label: '撤销修改',
                  onClick: () => {
                    void handleRollbackCommit(nextSha)
                  },
                },
              }
            : {}),
        })
        onEntityMutated()
        void loadEntityBrief()
        return
      }
      if (res.status === 404 || res.status === 405 || res.status === 501) {
        toast.error('当前主节点暂未启用简报定论写入接口')
        return
      }
      if (res.status === 409) {
        setStaleConflict(true)
        toast.error('定论已被别处更新，请先核对最新内容再保存')
        return
      }
      const msg = (res.body as { error?: string } | null)?.error
      toast.error(msg || `保存定论失败（状态码 ${res.status}）`)
    } catch (e) {
      toast.error(e instanceof Error ? e.message : '保存定论时连接中断')
    } finally {
      setSavingZoneA(false)
    }
  }

  const handleRollbackCommit = async (sha: string) => {
    if (!sha || rollingBack) return
    setRollingBack(true)
    try {
      const res = await w5.rollbackMemory(sha)
      if (res.ok) {
        setUndoSha(null)
        toast.success('已撤销上次定论修改')
        onEntityMutated()
        void loadEntityBrief()
      } else {
        toast.error(res.error || '无法撤销该次修改')
      }
    } finally {
      setRollingBack(false)
    }
  }

  const handleCompileBrief = async () => {
    if (compiling || !entityId) return
    setCompiling(true)
    try {
      const res = await conn.request('POST', '/api/v1/wiki/compile', {
        body: { entity_id: entityId, force: true },
        client_op_id: newOpId(),
      })
      if (res.status >= 200 && res.status < 300) {
        const data = res.body as WikiCompileRes
        const skipped = data.compiled?.[0]?.skipped_reason
        if (skipped) {
          toast.message(`简报跳过编译：${skipped}`)
        } else {
          toast.success('已重新编译项目态势简报（仅采用现行权威版文档）')
        }
        onEntityMutated()
        void loadEntityBrief()
        return
      }
      if (res.status === 404 || res.status === 405 || res.status === 501) {
        toast.error('当前主节点暂未启用自动简报编译服务')
        return
      }
      if (res.status === 409) {
        toast.message('该项目简报正在编译中，请稍候刷新')
        return
      }
      if (res.status === 429) {
        toast.error('今日简报编译额度已用完，明日自动恢复')
        return
      }
      const msg = (res.body as { error?: string } | null)?.error
      toast.error(msg || `重新编译失败（状态码 ${res.status}）`)
    } catch (e) {
      toast.error(e instanceof Error ? e.message : '编译请求失败')
    } finally {
      setCompiling(false)
    }
  }

  const zoneATree = useMemo(
    () => (detail?.zone_a?.trim() ? parseMarkdown(detail.zone_a) : null),
    [detail?.zone_a],
  )

  const displayEntity = detail?.entity ?? entity
  const displayName = displayEntity ? formatEntityDisplayName(displayEntity) : entityId
  const isOwnerOnly = displayEntity?.visibility === 'owner' || displayEntity?.domain.startsWith('study:')
  const compiledRel = detail?.compiled_at
    ? formatRelativeTimeZh(Date.parse(detail.compiled_at)) || detail.compiled_at.slice(0, 16).replace('T', ' ')
    : null

  // Derive doc counts by class from live entityDocs when brief doesn't return by_class
  const classBreakdown = useMemo(() => {
    const counts = new Map<DocClass, number>()
    if (detail?.doc_counts?.by_class) {
      for (const [k, v] of Object.entries(detail.doc_counts.by_class)) {
        if (typeof v === 'number' && v > 0) counts.set(k as DocClass, v)
      }
    } else {
      for (const d of entityDocs) {
        if (d.lifecycle_status === 'canonical') {
          counts.set(d.doc_class, (counts.get(d.doc_class) ?? 0) + 1)
        }
      }
    }
    return DOC_CLASS_LIST.map((meta) => ({ meta, count: counts.get(meta.id) ?? 0 })).filter((x) => x.count > 0)
  }, [detail?.doc_counts?.by_class, entityDocs])

  // Extract linked repos from loaded entityDocs (`repo_card` / `git_pr`)
  const linkedRepos = useMemo(
    () => entityDocs.filter((d) => d.kind === 'repo_card' || d.doc_class === 'code_pr').slice(0, 6),
    [entityDocs],
  )

  if (loading && !detail && !unavailable) {
    return (
      <div className="p-6 text-xs text-[var(--ink-tertiary)] flex items-center gap-2">
        <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
        <span>正在加载项目简报…</span>
      </div>
    )
  }

  return (
    <div data-testid="kb-wiki-brief-tab" className="h-full overflow-y-auto px-5 py-4 flex flex-col gap-4">
      {/* Header Strip */}
      <div className="flex items-start justify-between gap-3 flex-wrap pb-3 border-b border-[var(--border-subtle)]">
        <div className="min-w-0">
          <div className="flex items-center gap-2 flex-wrap">
            <h2 className="text-[16px] font-semibold tracking-tight text-[var(--ink-primary)] truncate">
              {displayName}
            </h2>
            <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium border border-[var(--border-subtle)] bg-[var(--bg-subtle)] text-[var(--ink-secondary)]">
              {isOwnerOnly ? <Shield size={10.5} aria-hidden="true" /> : <BookOpen size={10.5} aria-hidden="true" />}
              <span>{isOwnerOnly ? '仅本人可见' : '工作项目'}</span>
            </span>
            {displayEntity?.dirty ? (
              <span className="px-2 py-0.5 rounded-full text-[11px] font-medium bg-[var(--status-pending-bg)] text-[var(--status-warn)]">
                有新定稿待重编
              </span>
            ) : null}
          </div>
          <div className="text-xs text-[var(--ink-tertiary)] mt-1 flex items-center gap-2 flex-wrap ut-num">
            <span>{displayEntity?.canonical_doc_count ?? entityDocs.length} 篇现行文档</span>
            {compiledRel ? <span>· 简报更新于 {compiledRel}</span> : null}
            {detail?.commit_sha ? (
              <span className="font-mono text-[11px] opacity-80">版本 {detail.commit_sha.slice(0, 7)}</span>
            ) : null}
          </div>
        </div>

        <div className="flex items-center gap-1.5 shrink-0 flex-wrap">
          {undoSha ? (
            <button
              type="button"
              data-testid="wiki-undo-btn"
              disabled={rollingBack}
              onClick={() => void handleRollbackCommit(undoSha)}
              className="ut-btn-sec px-2.5 py-1.5 text-xs inline-flex items-center gap-1"
            >
              <RotateCcw size={12} aria-hidden="true" />
              <span>{rollingBack ? '撤销中…' : '撤销上次定论'}</span>
            </button>
          ) : null}
          {!unavailable ? (
            <button
              type="button"
              data-testid="wiki-compile-btn"
              disabled={compiling}
              onClick={() => void handleCompileBrief()}
              className="ut-btn-sec px-2.5 py-1.5 text-xs inline-flex items-center gap-1.5"
            >
              <RefreshCw size={12} className={compiling ? 'animate-spin' : ''} aria-hidden="true" />
              <span>{compiling ? '编译中…' : '重新编译简报'}</span>
            </button>
          ) : null}
        </div>
      </div>

      {error ? (
        <div className="px-3.5 py-2.5 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)] flex items-center justify-between gap-2">
          <span>{error}</span>
          <button type="button" onClick={() => void loadEntityBrief()} className="underline shrink-0">
            重试
          </button>
        </div>
      ) : null}

      {unavailable ? (
        <div
          data-testid="wiki-brief-unavailable"
          className="ut-card p-5 flex flex-col gap-3 border-dashed"
        >
          <div className="flex items-start gap-3">
            <div className="w-8 h-8 rounded-[var(--r-inset)] bg-[var(--bg-subtle)] text-[var(--ink-secondary)] flex items-center justify-center shrink-0">
              <BookOpen size={15} aria-hidden="true" />
            </div>
            <div className="min-w-0 flex-1">
              <div className="text-[13.5px] font-semibold text-[var(--ink-primary)]">
                项目活简报服务尚未在当前主节点启用
              </div>
              <p className="text-xs text-[var(--ink-secondary)] mt-1 leading-relaxed">
                当前可直接在「全部文档」按 8 类语义角色浏览、筛选、切换历史版本与安全阅览所有原件；主节点升级启用实体简报后，此处将自动展示人工定论与态势简报。
              </p>
            </div>
          </div>
          <div>
            <button
              type="button"
              onClick={() => onSwitchToDocs(null)}
              className="ut-btn-primary px-3 py-1.5 text-xs font-medium"
            >
              前往「全部文档」浏览原件
            </button>
          </div>
        </div>
      ) : (
        <>
          {/* Zone A: Owner-Pinned Conclusions */}
          <section
            data-testid="wiki-zone-a"
            className="ut-card p-4 flex flex-col gap-3 border-l-[3px] border-l-[var(--accent)]"
          >
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 min-w-0">
                <Lock size={13} className="text-[var(--accent)] shrink-0" aria-hidden="true" />
                <h3 className="text-[13.5px] font-semibold text-[var(--ink-primary)]">本人定论（永久保留）</h3>
                <span className="text-[11px] text-[var(--ink-tertiary)] hidden sm:inline">
                  · 自动编译绝不改动此区
                </span>
              </div>
              {!editingZoneA ? (
                <button
                  type="button"
                  data-testid="wiki-zone-a-edit-btn"
                  onClick={() => {
                    setZoneADraft(detail?.zone_a ?? '')
                    setStaleConflict(false)
                    setEditingZoneA(true)
                  }}
                  className="ut-btn-ghost px-2 py-1 text-xs inline-flex items-center gap-1"
                >
                  <Icon name="edit" size={11} />
                  <span>编辑定论</span>
                </button>
              ) : null}
            </div>

            {editingZoneA ? (
              <div className="flex flex-col gap-2.5">
                {staleConflict ? (
                  <div className="px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-pending-bg)] text-xs text-[var(--status-warn)] flex items-center justify-between gap-2">
                    <span>检测到别处已更新该页定论，请刷新查看最新内容后再合并保存。</span>
                    <button
                      type="button"
                      onClick={() => void loadEntityBrief()}
                      className="underline font-medium shrink-0"
                    >
                      加载最新版
                    </button>
                  </div>
                ) : null}
                <textarea
                  data-testid="wiki-zone-a-textarea"
                  value={zoneADraft}
                  onChange={(e) => setZoneADraft(e.target.value)}
                  rows={6}
                  placeholder="记录你拍板的核心结论、边界约束与关键判断（支持 Markdown 列表）…"
                  className="w-full px-3 py-2 rounded-[var(--r-inset)] border border-[var(--border-strong)] bg-[var(--bg-canvas)] text-[13px] text-[var(--ink-primary)] leading-relaxed focus:border-[var(--accent)] focus:outline-none"
                />
                <div className="flex items-center gap-2 flex-wrap">
                  <input
                    type="text"
                    value={curateReason}
                    onChange={(e) => setCurateReason(e.target.value)}
                    placeholder="备注修改原因（可选，写入版本历史）…"
                    className="flex-1 min-w-[180px] px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:border-[var(--accent)] focus:outline-none"
                  />
                  <button
                    type="button"
                    disabled={savingZoneA}
                    onClick={() => {
                      setEditingZoneA(false)
                      setStaleConflict(false)
                    }}
                    className="ut-btn-ghost px-2.5 py-1.5 text-xs"
                  >
                    取消
                  </button>
                  <button
                    type="button"
                    data-testid="wiki-zone-a-save-btn"
                    disabled={savingZoneA}
                    onClick={() => void handleSaveZoneA()}
                    className="ut-btn-primary px-3 py-1.5 text-xs font-medium"
                  >
                    {savingZoneA ? '保存中…' : '保存定论'}
                  </button>
                </div>
              </div>
            ) : zoneATree ? (
              <div className="text-[13.5px]">
                <Markdown tree={zoneATree} />
              </div>
            ) : (
              <div className="px-3 py-2.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/55 text-xs text-[var(--ink-tertiary)] leading-relaxed">
                暂无人工拍板定论。点击右上角「编辑定论」，写下不可动摇的项目结论或边界，后续自动编译简报将逐字保留。
              </div>
            )}
          </section>

          {/* Zone B: Auto-Compiled Brief with Clickable [art:...] Chips */}
          <section data-testid="wiki-zone-b" className="ut-card p-4 flex flex-col gap-3">
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-1.5">
                <BookOpen size={13} className="text-[var(--ink-secondary)] shrink-0" aria-hidden="true" />
                <h3 className="text-[13.5px] font-semibold text-[var(--ink-primary)]">态势简报</h3>
                <span className="text-[11px] text-[var(--ink-tertiary)]">
                  · 仅采信现行权威版 · 点击引用芯片直达原件
                </span>
              </div>
            </div>

            {detail?.zone_b?.trim() ? (
              <ZoneBMarkdown
                markdown={detail.zone_b}
                docTitleById={docTitleById}
                onOpenDoc={onOpenDoc}
              />
            ) : (
              <div className="px-4 py-6 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/45 text-center flex flex-col items-center gap-2">
                <div className="text-xs text-[var(--ink-secondary)]">
                  尚未为「{displayName}」编译态势简报
                </div>
                <button
                  type="button"
                  disabled={compiling}
                  onClick={() => void handleCompileBrief()}
                  className="ut-btn-sec px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1.5"
                >
                  <RefreshCw size={12} className={compiling ? 'animate-spin' : ''} aria-hidden="true" />
                  <span>{compiling ? '正在编译…' : '立即生成项目简报'}</span>
                </button>
              </div>
            )}
          </section>
        </>
      )}

      {/* Linked Context Footer: Semantic Class Distribution, Matters & Repos */}
      <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
        {/* Class Breakdown Quick Jump */}
        <section className="ut-card p-3.5 flex flex-col gap-2.5">
          <div className="flex items-center justify-between">
            <span className="text-xs font-semibold text-[var(--ink-primary)]">文档分类分布</span>
            <button
              type="button"
              onClick={() => onSwitchToDocs(null)}
              className="text-xs text-[var(--accent)] hover:underline"
            >
              查看全部 →
            </button>
          </div>
          {classBreakdown.length === 0 ? (
            <div className="text-xs text-[var(--ink-tertiary)]">暂无已归类现行文档</div>
          ) : (
            <div className="flex flex-wrap gap-1.5">
              {classBreakdown.map(({ meta, count }) => (
                <button
                  key={meta.id}
                  type="button"
                  onClick={() => onSwitchToDocs(meta.id)}
                  className="px-2 py-1 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/65 hover:border-[var(--accent)]/50 text-xs text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] inline-flex items-center gap-1.5 transition-colors"
                >
                  <span>{meta.label}</span>
                  <span className="ut-num text-[11px] font-semibold text-[var(--accent)]">{count}</span>
                </button>
              ))}
            </div>
          )}
        </section>

        {/* Linked Matters & Code Repos */}
        <section className="ut-card p-3.5 flex flex-col gap-2.5">
          <div className="flex items-center gap-1.5 text-xs font-semibold text-[var(--ink-primary)]">
            <Users size={12} className="text-[var(--ink-tertiary)]" aria-hidden="true" />
            <span>关联事项与代码仓</span>
          </div>
          {(detail?.matters?.length ?? 0) === 0 && linkedRepos.length === 0 ? (
            <div className="text-xs text-[var(--ink-tertiary)]">暂无关联进行中事项或代码仓</div>
          ) : (
            <div className="flex flex-col gap-1.5">
              {detail?.matters?.map((m) => {
                const st = matterStatusMeta(m.status)
                return (
                  <button
                    key={m.id}
                    type="button"
                    data-testid={`wiki-matter-link-${m.id}`}
                    onClick={() => onOpenMatter?.(m.id)}
                    className="w-full px-2.5 py-1.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)]/60 hover:bg-[var(--bg-subtle)] text-left flex items-center justify-between gap-2 text-xs transition-colors"
                  >
                    <span className="truncate text-[var(--ink-primary)] font-medium">
                      {m.title || `事项 #${m.id}`}
                    </span>
                    <span className="px-1.5 py-px rounded-full bg-[var(--bg-surface)] border border-[var(--border-subtle)] text-[10.5px] text-[var(--ink-secondary)] shrink-0">
                      {st.label}
                    </span>
                  </button>
                )
              })}
              {linkedRepos.map((repo) => (
                <button
                  key={repo.id}
                  type="button"
                  onClick={() => onOpenDoc(repo.id)}
                  className="w-full px-2.5 py-1.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)]/40 hover:bg-[var(--bg-subtle)] text-left flex items-center gap-2 text-xs text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] transition-colors"
                >
                  <GitBranch size={11} className="shrink-0 text-[var(--ink-tertiary)]" aria-hidden="true" />
                  <span className="truncate">{repo.title}</span>
                </button>
              ))}
            </div>
          )}
        </section>
      </div>
    </div>
  )
}
