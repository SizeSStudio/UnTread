import { useCallback, useEffect, useMemo, useState } from 'react'
import type { z } from 'zod'
import type {
  KbBoardClaim,
  KbBoardRes,
  KbClaimGovernanceReq,
  KbClaimGovernanceRes,
  KbGovernanceStage,
  MemoryKbQueryRes,
  MemoryKbStatusRes,
} from '../../../../protocol/api/itself.ts'
import { bridge, type LocalKbInfo } from '../../../shared/src/bridge.ts'
import { newOpId } from '../../../shared/src/conn/writes.ts'
import { isComposingKey } from '../../../shared/src/render/ime.ts'
import { parseMarkdown } from '../../../shared/src/render/md.ts'
import { conn } from '../conn/client.ts'
import { Icon } from '../lib/icons.tsx'
import { useHubGet } from '../lib/workbench.ts'
import { Markdown } from '../render/Markdown.tsx'
import { KanbanBoard, type KanbanColumnDef, type KanbanMoveResult } from './board/KanbanBoard.tsx'
import { ModalSheet, toast } from './ui.tsx'

type KbStatusData = z.infer<typeof MemoryKbStatusRes>
type KbQueryData = z.infer<typeof MemoryKbQueryRes>

type KbSubMode = 'board' | 'claims' | 'search' | 'recent'
type ClaimFilter = 'all' | 'active' | 'disputed' | 'rejected'

export type KbBoardColumnId = 'inbox' | 'active' | 'disputed' | 'verified' | 'rejected' | 'archived'

export const KB_BOARD_FOLD_KEY = 'ut.kbBoardFold'

export const KB_BOARD_COLUMNS: readonly KanbanColumnDef<KbBoardColumnId>[] = [
  { id: 'inbox', label: '新摄入待整理', tone: 'neutral', emptyHint: '暂无新摄入待整理主张' },
  { id: 'active', label: 'AI 推测待确认', tone: 'accent', emptyHint: '暂无 AI 推测待确认主张' },
  { id: 'disputed', label: '有分歧 / 待互参', tone: 'warn', emptyHint: '暂无有分歧主张' },
  { id: 'verified', label: '已沉淀可信', tone: 'ok', emptyHint: '暂无已核验可信主张' },
  { id: 'rejected', label: '已放下 / 否决', tone: 'danger', defaultFolded: true, emptyHint: '暂无已否决主张' },
  { id: 'archived', label: '已替代 / 归档', tone: 'neutral', defaultFolded: true, emptyHint: '暂无已归档主张' },
]

export function inferKbBoardColumn(claim: Pick<KbBoardClaim, 'stage' | 'kb_status'>): KbBoardColumnId {
  switch (claim.stage) {
    case 'inbox':
      return 'inbox'
    case 'active':
      return 'active'
    case 'disputed':
      return 'disputed'
    case 'verified':
      return 'verified'
    case 'rejected':
      return 'rejected'
    case 'superseded':
    case 'archived':
      return 'archived'
    default: {
      const s = (claim.kb_status || '').toLowerCase()
      if (s === 'disputed') return 'disputed'
      if (s === 'rejected') return 'rejected'
      if (s === 'superseded' || s === 'archived') return 'archived'
      if (s === 'verified') return 'verified'
      if (s === 'active') return 'active'
      return 'inbox'
    }
  }
}

export function kbGovernanceStageForColumn(col: KbBoardColumnId): KbGovernanceStage {
  return col
}

const KB_STAGE_LABELS: Record<KbGovernanceStage, string> = {
  inbox: '新摄入待整理',
  active: 'AI 推测待确认',
  disputed: '有分歧 / 待互参',
  verified: '已沉淀可信',
  superseded: '已替代',
  rejected: '已放下 / 否决',
  archived: '已归档',
}

const CLAIM_LINE_RE = /^-\s+\[([A-Za-z_]+)\]\s+\*\*(.+?)\*\*\s+\(([^,)]+)(?:,\s*([^)]*))?\):\s*(.+)$/

/** Parse legacy `kb_claims` markdown output into structured `KbBoardClaim[]` when `/api/v1/memory/kb-board` is unavailable. */
export function parseKbClaimsFallback(rawText: string): KbBoardClaim[] {
  if (!rawText.trim()) return []
  const out: KbBoardClaim[] = []
  const lines = rawText.split(/\r?\n/)
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!.trim()
    const m = CLAIM_LINE_RE.exec(line)
    if (!m) continue
    const rawStatus = m[1]!.toLowerCase()
    const topic = m[2]!.trim()
    const entityRaw = m[3]!.trim()
    const dateRaw = (m[4] ?? '').trim()
    let body = m[5]!.trim()
    let supersededBy: string | null = null
    const supMatch = /\s+→\s+_(.+)_$/.exec(body)
    if (supMatch) {
      supersededBy = supMatch[1]!.trim()
      body = body.slice(0, supMatch.index).trim()
    }
    let stage: KbGovernanceStage = 'active'
    if (rawStatus === 'disputed') stage = 'disputed'
    else if (rawStatus === 'rejected') stage = 'rejected'
    else if (rawStatus === 'superseded') stage = 'superseded'
    else if (rawStatus === 'verified') stage = 'verified'
    else if (rawStatus === 'hypothesis' || rawStatus === 'inbox' || rawStatus === 'new') stage = 'inbox'

    out.push({
      claim_id: `fallback:${i + 1}:${topic.slice(0, 40)}`,
      entity_id: entityRaw && entityRaw !== '-' ? entityRaw : null,
      topic,
      text: body,
      kb_status: rawStatus,
      stage,
      doc_date: dateRaw && dateRaw !== '-' ? dateRaw : null,
      superseded_by: supersededBy,
    })
  }
  return out
}

export function KbWorkbenchPanel() {
  const localKb = bridge?.localKb
  const { data: kbStatus, reload: reloadKbStatus } = useHubGet<KbStatusData>('/api/v1/memory/kb-status')
  const [kbInfo, setKbInfo] = useState<LocalKbInfo | null>(null)
  const [mountDomain, setMountDomain] = useState<'work:main' | 'study:personal'>('work:main')
  const [mountBusy, setMountBusy] = useState<'mount' | 'ingest' | 'inspector' | 'remove' | null>(null)
  const [statusErr, setStatusErr] = useState<string | null>(null)

  const [mode, setMode] = useState<KbSubMode>('claims')
  const [query, setQuery] = useState('')
  const [claimFilter, setClaimFilter] = useState<ClaimFilter>('active')
  const [loading, setLoading] = useState(false)
  const [result, setResult] = useState<KbQueryData | null>(null)

  // Governance Kanban Board state
  const [boardLoading, setBoardLoading] = useState(false)
  const [boardErr, setBoardErr] = useState<string | null>(null)
  const [boardClaims, setBoardClaims] = useState<KbBoardClaim[]>([])
  const [boardFallback, setBoardFallback] = useState(false)
  const [previewClaim, setPreviewClaim] = useState<KbBoardClaim | null>(null)
  const [previewLoading, setPreviewLoading] = useState(false)
  const [previewText, setPreviewText] = useState<string | null>(null)
  const [previewErr, setPreviewErr] = useState<string | null>(null)

  const reloadLocalKb = useCallback(async () => {
    if (!localKb) return
    try {
      setKbInfo(await localKb.info())
    } catch { /* non-desktop or older preload */ }
  }, [localKb])

  useEffect(() => {
    void reloadLocalKb()
  }, [reloadLocalKb])

  const loadKbBoard = useCallback(
    async (qText: string) => {
      if (!kbStatus?.connected) return
      setBoardLoading(true)
      setBoardErr(null)
      try {
        const res = await conn.request('GET', '/api/v1/memory/kb-board', {
          query: {
            ...(qText.trim() ? { q: qText.trim() } : {}),
            limit: '120',
          },
        })
        if (res.status === 200) {
          const data = res.body as KbBoardRes
          setBoardClaims(Array.isArray(data.claims) ? data.claims : [])
          setBoardFallback(false)
          if (data.error) setBoardErr(data.error)
          return
        }
        // Fallback gracefully to kb_claims grouping when hub hasn't mounted /api/v1/memory/kb-board yet.
        if (res.status === 404 || res.status === 405 || res.status === 501) {
          const fb = await conn.request('GET', '/api/v1/memory/kb-query', {
            query: {
              tool: 'kb_claims',
              status: 'all',
              ...(qText.trim() ? { q: qText.trim() } : {}),
              limit: '30',
            },
          })
          if (fb.status === 200) {
            const fbData = fb.body as KbQueryData
            if (fbData.ok) {
              setBoardClaims(parseKbClaimsFallback(fbData.text ?? ''))
              setBoardFallback(true)
              return
            }
            setBoardErr(fbData.error || '拉取知识库主张失败')
            return
          }
          setBoardErr(`拉取知识库看板失败（HTTP ${fb.status}）`)
          return
        }
        const err = (res.body as { error?: string } | null)?.error
        setBoardErr(err || `拉取知识库看板失败（HTTP ${res.status}）`)
      } catch (e) {
        setBoardErr(e instanceof Error ? e.message : '知识库看板请求失败')
      } finally {
        setBoardLoading(false)
      }
    },
    [kbStatus?.connected],
  )

  const runKbQuery = useCallback(
    async (nextMode: KbSubMode, qText: string, cFilter: ClaimFilter) => {
      if (!kbStatus?.connected) return
      if (nextMode === 'board') {
        await loadKbBoard(qText)
        return
      }
      const tool = nextMode === 'search' ? 'kb_search' : nextMode === 'claims' ? 'kb_claims' : 'kb_recent'
      if (tool === 'kb_search' && !qText.trim()) {
        setResult(null)
        return
      }
      setLoading(true)
      try {
        const res = await conn.request('GET', '/api/v1/memory/kb-query', {
          query: {
            tool,
            ...(qText.trim() ? { q: qText.trim() } : {}),
            ...(tool === 'kb_claims' ? { status: cFilter } : {}),
            limit: '15',
          },
        })
        if (res.status === 200) {
          setResult(res.body as KbQueryData)
        } else {
          setResult({
            ok: false,
            connected: true,
            error: (res.body as { error?: string } | null)?.error || `查询失败（HTTP ${res.status}）`,
          })
        }
      } catch (e) {
        setResult({
          ok: false,
          connected: false,
          error: e instanceof Error ? e.message : '知识库请求失败',
        })
      } finally {
        setLoading(false)
      }
    },
    [kbStatus?.connected, loadKbBoard],
  )

  useEffect(() => {
    if (!kbStatus?.connected) return
    if (mode === 'board') {
      void loadKbBoard(query)
      return
    }
    if (mode === 'claims' || mode === 'recent') {
      void runKbQuery(mode, query, claimFilter)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [kbStatus?.connected, mode, claimFilter])

  const handleMoveClaimStage = useCallback(
    async (claim: KbBoardClaim, targetCol: KbBoardColumnId): Promise<KanbanMoveResult> => {
      const targetStage = kbGovernanceStageForColumn(targetCol)
      const reqBody: KbClaimGovernanceReq = {
        claim_id: claim.claim_id,
        ...(claim.entity_id ? { entity_id: claim.entity_id } : {}),
        stage: targetStage,
      }
      try {
        const res = await conn.request('POST', '/api/v1/memory/kb-claim-stage', {
          body: reqBody,
          client_op_id: newOpId(),
        })
        if (res.status >= 200 && res.status < 300) {
          const data = res.body as KbClaimGovernanceRes | undefined
          setBoardClaims((prev) =>
            prev.map((c) =>
              c.claim_id === claim.claim_id
                ? {
                    ...c,
                    stage: data?.stage ?? targetStage,
                    updated_by: data?.updated_by ?? c.updated_by,
                    updated_at: data?.updated_at ?? Date.now(),
                  }
                : c,
            ),
          )
          setPreviewClaim((prev) =>
            prev && prev.claim_id === claim.claim_id
              ? { ...prev, stage: data?.stage ?? targetStage }
              : prev,
          )
          toast.success(`已将主张「${claim.topic}」移至「${KB_STAGE_LABELS[targetStage]}」`)
          return { ok: true }
        }
        const err = (res.body as { error?: string } | null)?.error
        return { ok: false, error: err || `主张流转被拒绝（HTTP ${res.status}）` }
      } catch (e) {
        return { ok: false, error: e instanceof Error ? e.message : '连接中断，无法更新主张状态' }
      }
    },
    [],
  )

  const handleOpenClaimPreview = useCallback(
    async (claim: KbBoardClaim) => {
      setPreviewClaim(claim)
      setPreviewText(null)
      setPreviewErr(null)
      if (!kbStatus?.connected) return
      setPreviewLoading(true)
      try {
        const searchTerm = [claim.topic, claim.entity_id ?? ''].filter(Boolean).join(' ').slice(0, 180)
        const res = await conn.request('GET', '/api/v1/memory/kb-query', {
          query: {
            tool: 'kb_search',
            q: searchTerm || claim.text.slice(0, 80),
            limit: '5',
          },
        })
        if (res.status === 200) {
          const data = res.body as KbQueryData
          if (data.ok && data.text) setPreviewText(data.text)
          else if (!data.ok) setPreviewErr(data.error || '未能拉取来源原件片段')
        } else {
          setPreviewErr(`拉取来源片段失败（HTTP ${res.status}）`)
        }
      } catch (e) {
        setPreviewErr(e instanceof Error ? e.message : '来源原件预览失败')
      } finally {
        setPreviewLoading(false)
      }
    },
    [kbStatus?.connected],
  )

  const filteredBoardClaims = useMemo(() => {
    const q = query.trim().toLowerCase()
    if (!q) return boardClaims
    return boardClaims.filter(
      (c) =>
        c.topic.toLowerCase().includes(q) ||
        c.text.toLowerCase().includes(q) ||
        (c.entity_id ?? '').toLowerCase().includes(q) ||
        (c.note ?? '').toLowerCase().includes(q),
    )
  }, [boardClaims, query])

  const handleMount = async () => {
    if (!localKb || mountBusy) return
    setMountBusy('mount'); setStatusErr(null)
    try {
      const r = await localKb.addMount(mountDomain)
      if (r.ok) {
        setKbInfo(r.info)
        toast.success('已挂载本地目录；点击「立即扫描」即可建立联邦索引与 Claims。')
      } else if (!r.cancelled && r.error) {
        setStatusErr(r.error)
      }
    } catch (e) {
      setStatusErr(e instanceof Error ? e.message : '挂载目录失败')
    } finally {
      setMountBusy(null)
    }
  }

  const handleRemoveMount = async (dirPath: string) => {
    if (!localKb || mountBusy) return
    setMountBusy('remove'); setStatusErr(null)
    try {
      const r = await localKb.removeMount(dirPath)
      if (r.ok) {
        setKbInfo(r.info)
        toast.message('已移除挂载目录。')
      } else if (r.error) {
        setStatusErr(r.error)
      }
    } catch (e) {
      setStatusErr(e instanceof Error ? e.message : '移除目录失败')
    } finally {
      setMountBusy(null)
    }
  }

  const handleIngest = async () => {
    if (!localKb || mountBusy) return
    setMountBusy('ingest'); setStatusErr(null)
    try {
      const r = await localKb.ingestNow()
      if (r.ok) {
        toast.success(r.summary || '知识库扫描已完成')
        reloadKbStatus()
        void reloadLocalKb()
        if (mode === 'board') void loadKbBoard(query)
        else if (mode !== 'search' || query.trim()) void runKbQuery(mode, query, claimFilter)
      } else {
        setStatusErr(r.error || '扫描失败')
      }
    } catch (e) {
      setStatusErr(e instanceof Error ? e.message : '扫描失败')
    } finally {
      setMountBusy(null)
    }
  }

  const handleOpenInspector = async () => {
    if (!localKb || mountBusy) return
    setMountBusy('inspector'); setStatusErr(null)
    try {
      const r = await localKb.openInspector()
      if (r.ok) toast.message(`已在系统浏览器打开知识总控台（${r.url}）`)
      else setStatusErr(r.error || '打开知识总控台失败')
    } catch (e) {
      setStatusErr(e instanceof Error ? e.message : '打开知识总控台失败')
    } finally {
      setMountBusy(null)
    }
  }

  const resultTree = useMemo(
    () => (result?.ok && result.text ? parseMarkdown(result.text) : null),
    [result],
  )
  const previewTree = useMemo(
    () => (previewText ? parseMarkdown(previewText) : null),
    [previewText],
  )

  return (
    <div data-testid="reflect-kb-panel" className="flex flex-col gap-5">
      {/* Health & Live 5-Primitive Stats */}
      <div className="ut-card p-4 flex flex-col gap-3.5">
        <div className="flex items-start justify-between gap-3 flex-wrap">
          <div className="min-w-0">
            <div className="flex items-center gap-2 flex-wrap">
              <span
                className={`w-2 h-2 rounded-full shrink-0 ${
                  kbStatus?.connected
                    ? 'bg-[var(--status-ok)]'
                    : kbInfo?.nodeRunning
                      ? 'bg-[var(--status-warn)] animate-pulse'
                      : 'bg-[var(--ink-tertiary)]'
                }`}
              />
              <h2 className="text-[14.5px] font-semibold text-[var(--ink-primary)]">
                联邦知识库（kb/ 5 原语引擎）
              </h2>
              <span className="px-2 py-0.5 rounded-full text-xs font-medium border border-[var(--border-subtle)] bg-[var(--bg-subtle)] text-[var(--ink-secondary)]">
                {kbStatus?.connected
                  ? `在线 · ${kbStatus.nodeName || kbStatus.nodeId || 'local'}`
                  : kbInfo?.nodeRunning
                    ? '节点启动中…'
                    : '离线 / 未连接'}
              </span>
              {kbStatus?.kb?.version ? (
                <span className="font-mono text-xs text-[var(--ink-tertiary)]">v{kbStatus.kb.version}</span>
              ) : null}
            </div>
            <p className="text-xs text-[var(--ink-tertiary)] mt-1">
              {kbStatus?.kb?.lastIngestAt
                ? `最近索引同步：${kbStatus.kb.lastIngestAt.slice(0, 16).replace('T', ' ')} · 只读渐进检索与结构化 Claims 主张追踪`
                : '本地多目录只读索引（仓库、文档、Wiki 与个人账本），严格按 §读5.1 分域隔离。'}
            </p>
          </div>
          <div className="flex items-center gap-1.5 flex-wrap">
            <button
              type="button"
              onClick={() => {
                reloadKbStatus()
                void reloadLocalKb()
                if (mode === 'board' && kbStatus?.connected) void loadKbBoard(query)
              }}
              className="ut-btn-ghost px-2.5 py-1.5 text-xs inline-flex items-center gap-1"
            >
              <Icon name="refresh" size={12} />
              <span>刷新</span>
            </button>
            {localKb ? (
              <>
                <button
                  type="button"
                  data-testid="reflect-kb-ingest"
                  disabled={mountBusy !== null}
                  onClick={() => void handleIngest()}
                  className="ut-btn-sec px-2.5 py-1.5 text-xs inline-flex items-center gap-1"
                >
                  <Icon name="play" size={11} />
                  <span>{mountBusy === 'ingest' ? '扫描中…' : '立即扫描'}</span>
                </button>
                <button
                  type="button"
                  data-testid="reflect-kb-inspector"
                  disabled={mountBusy !== null}
                  onClick={() => void handleOpenInspector()}
                  className="ut-btn-primary px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1"
                >
                  <Icon name="external" size={12} />
                  <span>打开总控台</span>
                </button>
              </>
            ) : null}
          </div>
        </div>

        {/* 3 Live Counters */}
        <div className="grid grid-cols-3 gap-3">
          <div className="p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/65">
            <div className="text-xs text-[var(--ink-tertiary)]">已索引原件</div>
            <div className="text-[18px] font-semibold ut-num mt-0.5 text-[var(--ink-primary)]">
              {kbStatus?.kb ? kbStatus.kb.artifacts.toLocaleString() : '—'}
            </div>
          </div>
          <div className="p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/65">
            <div className="text-xs text-[var(--ink-tertiary)]">实体与人物</div>
            <div className="text-[18px] font-semibold ut-num mt-0.5 text-[var(--ink-primary)]">
              {kbStatus?.kb ? kbStatus.kb.entities.toLocaleString() : '—'}
            </div>
          </div>
          <div className="p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/65">
            <div className="text-xs text-[var(--ink-tertiary)]">结构化主张 (Claims)</div>
            <div className="text-[18px] font-semibold ut-num mt-0.5 text-[var(--ink-primary)]">
              {kbStatus?.kb ? kbStatus.kb.claims.toLocaleString() : '—'}
            </div>
          </div>
        </div>

        {statusErr ? (
          <div className="px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)]">
            {statusErr}
          </div>
        ) : null}
      </div>

      {/* Live Governance Board, Claims & Search Explorer */}
      <div className="ut-card p-4 flex flex-col gap-3">
        <div className="flex items-center justify-between gap-2 flex-wrap">
          <div className="flex items-center gap-1 p-0.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)] border border-[var(--border-subtle)] flex-wrap">
            {([
              { id: 'board', label: '治理看板' },
              { id: 'claims', label: '主张核验 Claims' },
              { id: 'search', label: '检索知识库' },
              { id: 'recent', label: '近期变更' },
            ] as const).map((t) => (
              <button
                key={t.id}
                type="button"
                data-testid={`kb-mode-${t.id}`}
                onClick={() => setMode(t.id)}
                className={`px-2.5 py-1 rounded-[var(--r-micro)] text-xs transition-colors ${
                  mode === t.id
                    ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)]'
                    : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
                }`}
              >
                {t.label}
              </button>
            ))}
          </div>

          {mode === 'claims' ? (
            <div className="flex items-center gap-1 flex-wrap">
              {([
                { id: 'active', label: '活跃' },
                { id: 'disputed', label: '有争议' },
                { id: 'rejected', label: '已证伪' },
                { id: 'all', label: '全部' },
              ] as const).map((f) => (
                <button
                  key={f.id}
                  type="button"
                  data-testid={`kb-claim-filter-${f.id}`}
                  onClick={() => setClaimFilter(f.id)}
                  className={`px-2 py-0.5 rounded-full text-xs border transition-colors ${
                    claimFilter === f.id
                      ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                      : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
                  }`}
                >
                  {f.label}
                </button>
              ))}
            </div>
          ) : mode === 'board' && boardFallback ? (
            <span
              data-testid="kb-board-fallback-notice"
              className="px-2 py-0.5 rounded-full text-[11px] border border-[var(--border-subtle)] bg-[var(--bg-subtle)] text-[var(--ink-tertiary)]"
            >
              kb_claims 兼容分组模式
            </span>
          ) : null}
        </div>

        {/* Search Input */}
        <div className="flex items-center gap-2">
          <div className="flex-1 flex items-center gap-2 px-3 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] focus-within:border-[var(--accent)]">
            <Icon name="search" size={13} className="text-[var(--ink-tertiary)]" />
            <input
              type="text"
              data-testid="kb-query-input"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) {
                  void runKbQuery(mode, query, claimFilter)
                }
              }}
              placeholder={
                mode === 'search'
                  ? '输入关键词检索已挂载目录、笔记与工作账本…'
                  : mode === 'board'
                    ? '按主题、实体或主张正文筛选治理看板…'
                    : '按关键词过滤主张或实体（留空查看全部）…'
              }
              className="flex-1 bg-transparent text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none"
            />
          </div>
          <button
            type="button"
            data-testid="kb-query-submit"
            disabled={!kbStatus?.connected || loading || boardLoading || (mode === 'search' && !query.trim())}
            onClick={() => void runKbQuery(mode, query, claimFilter)}
            className="ut-btn-primary px-3 py-1.5 text-xs font-medium shrink-0"
          >
            {loading || boardLoading ? '查询中…' : mode === 'board' ? '刷新看板' : '查验'}
          </button>
        </div>

        {/* Result Area */}
        {!kbStatus?.connected ? (
          <div className="p-4 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/55 text-xs text-[var(--ink-tertiary)] leading-relaxed">
            本机知识库节点当前未在线。若已安装 Mac <code className="font-mono">launchd</code> 服务，请检查 <code className="font-mono">com.untread.node</code>；或点击上方「立即扫描」初始化本地索引。
          </div>
        ) : mode === 'board' ? (
          boardLoading ? (
            <div className="p-4 text-xs text-[var(--ink-tertiary)] flex items-center gap-2">
              <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
              <span>正在拉取联邦知识库治理看板…</span>
            </div>
          ) : boardErr ? (
            <div className="p-3 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)]">
              {boardErr}
            </div>
          ) : (
            <KanbanBoard
              boardId="kb-claims"
              columns={KB_BOARD_COLUMNS}
              items={filteredBoardClaims}
              getItemId={(c) => c.claim_id}
              getColumnId={inferKbBoardColumn}
              persistFoldKey={KB_BOARD_FOLD_KEY}
              emptyBoardHint="当前知识库暂无可治理的主张（Claims）；扫描仓库或文档后将自动汇总于此。"
              onCardClick={(c) => void handleOpenClaimPreview(c)}
              onMoveItem={handleMoveClaimStage}
              renderCard={(c) => (
                <div className="flex flex-col gap-1.5 min-w-0">
                  <div className="flex items-center gap-1 flex-wrap min-w-0">
                    <span
                      data-testid={`kb-claim-topic-${c.claim_id}`}
                      className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)] text-[10.5px] font-medium truncate max-w-[140px]"
                      title={c.topic}
                    >
                      {c.topic}
                    </span>
                    {c.entity_id ? (
                      <span
                        data-testid={`kb-claim-entity-${c.claim_id}`}
                        className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] border border-[var(--border-subtle)] font-mono text-[10px] text-[var(--ink-secondary)] truncate max-w-[120px]"
                        title={c.entity_id}
                      >
                        {c.entity_id}
                      </span>
                    ) : null}
                  </div>
                  <div className="text-[12.5px] text-[var(--ink-primary)] line-clamp-3 leading-relaxed">
                    {c.text}
                  </div>
                  {c.note ? (
                    <div className="text-[11px] text-[var(--ink-secondary)] line-clamp-1 italic">
                      注：{c.note}
                    </div>
                  ) : null}
                  <div className="flex items-center justify-between gap-1.5 text-[10.5px] text-[var(--ink-tertiary)]">
                    <span className="ut-num truncate">
                      {c.doc_date || c.kb_status}
                    </span>
                    <button
                      type="button"
                      data-testid={`kb-claim-preview-btn-${c.claim_id}`}
                      onClick={(e) => {
                        e.stopPropagation()
                        void handleOpenClaimPreview(c)
                      }}
                      className="inline-flex items-center gap-0.5 text-[var(--accent)] hover:underline shrink-0"
                    >
                      <Icon name="book" size={10} />
                      <span>来源预览</span>
                    </button>
                  </div>
                </div>
              )}
            />
          )
        ) : loading ? (
          <div className="p-4 text-xs text-[var(--ink-tertiary)] flex items-center gap-2">
            <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
            <span>正在从本机知识库节点拉取结果…</span>
          </div>
        ) : result && !result.ok ? (
          <div className="p-3 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)]">
            {result.error || '查询失败'}
          </div>
        ) : resultTree ? (
          <div
            data-testid="kb-query-result"
            className="p-3.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-canvas)] max-h-[380px] overflow-y-auto text-xs"
          >
            <div className="mb-2 flex items-center justify-between text-xs text-[var(--ink-tertiary)]">
              <span>命中 {result?.hitCount ?? 0} 条</span>
              {result?.nodeId ? <span className="font-mono">node: {result.nodeId}</span> : null}
            </div>
            <Markdown tree={resultTree} />
          </div>
        ) : (
          <div className="p-4 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/45 text-xs text-[var(--ink-tertiary)]">
            {mode === 'search'
              ? '输入关键词并点击「查验」，直接跨仓库、文档与工作账本渐进检索。'
              : '暂无可展示的主张或近期变更记录。'}
          </div>
        )}
      </div>

      {/* Source Artifact Preview & Governance Quick Action Modal */}
      <ModalSheet
        open={previewClaim !== null}
        title={previewClaim ? `主张来源预览 · ${previewClaim.topic}` : '主张来源预览'}
        subtitle={previewClaim?.entity_id ? `实体：${previewClaim.entity_id}` : undefined}
        width="640px"
        onClose={() => setPreviewClaim(null)}
      >
        {previewClaim ? (
          <div data-testid="kb-claim-preview-modal" className="flex flex-col gap-4 text-xs">
            <div className="p-3.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/50 flex flex-col gap-2">
              <div className="flex items-center gap-1.5 flex-wrap">
                <span className="px-2 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)] font-medium">
                  {previewClaim.topic}
                </span>
                {previewClaim.entity_id ? (
                  <span className="px-2 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-surface)] border border-[var(--border-subtle)] font-mono text-[var(--ink-secondary)]">
                    {previewClaim.entity_id}
                  </span>
                ) : null}
                <span className="px-2 py-0.5 rounded-full bg-[var(--bg-surface)] border border-[var(--border-subtle)] text-[var(--ink-secondary)]">
                  阶段：{KB_STAGE_LABELS[previewClaim.stage] ?? previewClaim.stage}
                </span>
                {previewClaim.doc_date ? (
                  <span className="ml-auto text-[var(--ink-tertiary)] ut-num">{previewClaim.doc_date}</span>
                ) : null}
              </div>
              <div className="text-[13px] text-[var(--ink-primary)] leading-relaxed whitespace-pre-wrap">
                {previewClaim.text}
              </div>
              {previewClaim.superseded_by ? (
                <div className="text-[var(--ink-secondary)]">已被替代：{previewClaim.superseded_by}</div>
              ) : null}
              {previewClaim.note ? (
                <div className="text-[var(--ink-secondary)]">备注：{previewClaim.note}</div>
              ) : null}
            </div>

            <div className="flex flex-col gap-2">
              <div className="font-semibold text-[var(--ink-primary)]">关联原件片段预览</div>
              {previewLoading ? (
                <div className="p-3 text-[var(--ink-tertiary)] flex items-center gap-2">
                  <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
                  <span>正在检索来源文档片段…</span>
                </div>
              ) : previewErr ? (
                <div className="p-3 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] text-[var(--status-danger)]">
                  {previewErr}
                </div>
              ) : previewTree ? (
                <div className="p-3.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-canvas)] max-h-[300px] overflow-y-auto">
                  <Markdown tree={previewTree} />
                </div>
              ) : (
                <div className="p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/45 text-[var(--ink-tertiary)]">
                  未检索到对应原件片段。
                </div>
              )}
            </div>
          </div>
        ) : null}
      </ModalSheet>

      {/* Mounted Directories Management (Desktop Bridge) */}
      {localKb ? (
        <div className="ut-card p-4 flex flex-col gap-3">
          <div className="flex items-center justify-between gap-2 flex-wrap">
            <div>
              <div className="text-[13px] font-semibold text-[var(--ink-primary)]">
                已挂载本地知识目录（{kbInfo?.mounts.length ?? 0}）
              </div>
              <div className="text-xs text-[var(--ink-tertiary)]">
                挂载后由本机节点只读建立索引，不改动原文件。
              </div>
            </div>
            <div className="flex items-center gap-1.5">
              <select
                aria-label="挂载域"
                value={mountDomain}
                onChange={(e) => setMountDomain(e.target.value as 'work:main' | 'study:personal')}
                className="px-2 py-1 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-secondary)]"
              >
                <option value="work:main">工作域 (work:main)</option>
                <option value="study:personal">个人域 (study:personal)</option>
              </select>
              <button
                type="button"
                data-testid="reflect-kb-mount"
                disabled={mountBusy !== null}
                onClick={() => void handleMount()}
                className="ut-btn-sec px-2.5 py-1 text-xs inline-flex items-center gap-1"
              >
                <Icon name="plus" size={12} />
                <span>{mountBusy === 'mount' ? '选择中…' : '挂载文件夹'}</span>
              </button>
            </div>
          </div>

          {!kbInfo || kbInfo.mounts.length === 0 ? (
            <div className="p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/50 text-xs text-[var(--ink-tertiary)]">
              暂未挂载本地文件夹；点击右上角「挂载文件夹」纳入 Obsidian、文档库或代码仓。
            </div>
          ) : (
            <div className="flex flex-col gap-1.5">
              {kbInfo.mounts.map((m) => (
                <div
                  key={m.path}
                  className="px-3 py-2 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/50 flex items-center justify-between gap-2 text-xs"
                >
                  <div className="min-w-0 flex items-center gap-2">
                    <Icon name="book" size={13} className="text-[var(--accent)] shrink-0" />
                    <span className="font-mono text-[var(--ink-primary)] truncate">{m.path}</span>
                    <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-surface)] border border-[var(--border-subtle)] text-xs text-[var(--ink-secondary)] shrink-0">
                      {m.domain}
                    </span>
                  </div>
                  <button
                    type="button"
                    disabled={mountBusy !== null}
                    onClick={() => void handleRemoveMount(m.path)}
                    className="text-xs text-[var(--ink-tertiary)] hover:text-[var(--status-danger)] shrink-0"
                  >
                    移除
                  </button>
                </div>
              ))}
            </div>
          )}
        </div>
      ) : null}
    </div>
  )
}

