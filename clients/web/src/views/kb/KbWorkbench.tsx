// Wave 2-C 3-Pane Project Knowledge Workbench (`clients/web/src/views/kb/KbWorkbench.tsx`).
// Left: KbEntityTree (工作项目 / 个人研习 / 待归类收件箱 / collapsible 外部参考 & Legacy 历史库)
// Center: Dual-Tab (Tab 1 项目简报 KbWikiBriefTab | Tab 2 全部文档 / 收件箱分诊 KbDocsListTab)
// Right: KbOriginalViewer (全格式安全原件阅览器 + 完整原始对话 + 版本与治理操作)
// Real-time: subscribes to `useList(store, 'kb_doc')` and `useList(store, 'wiki_entity')` for instant
// "刚更新" dot + quiet list/doc refresh, plus ⌘K global KB search modal (`GET /api/v1/search?scope=kb`).
import { FolderPlus, PanelRightClose, PanelRightOpen } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { Group, Panel, Separator } from 'react-resizable-panels'
import {
  KbDocsRes,
  type DocClass,
  type KbDocsCounts,
  type KbDocSummary,
} from '../../../../../protocol/api/kb.ts'
import { bridge, type LocalKbInfo } from '../../../../shared/src/bridge.ts'
import { FloatingPopover, toast } from '../../components/ui.tsx'
import { conn, store, useConn } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { MotionIndicator } from '../../lib/motion.ts'
import { useList } from '../../store/hooks.ts'
import { KbDocsListTab } from './KbDocsListTab.tsx'
import { KbEntityTree } from './KbEntityTree.tsx'
import {
  buildKbDocsQueryParams,
  computeFreshEntityIds,
  consumePendingKbOpen,
  DEFAULT_KB_DOC_FILTERS,
  formatEntityDisplayName,
  groupEntitiesForTree,
  KB_OPEN_EVENT,
  synthesizeEntitiesFromDocs,
  type KbCenterTab,
  type KbDocFilters,
  type KbOpenPayload,
  type KbWorkbenchTarget,
  type WikiEntitiesRes,
  type WikiEntityCard,
} from './kb-helpers.ts'
import { KbOriginalViewer } from './KbOriginalViewer.tsx'
import { KbSearchModal } from './KbSearchModal.tsx'
import { KbWikiBriefTab } from './KbWikiBriefTab.tsx'

const EMPTY_COUNTS: KbDocsCounts = {
  canonical: 0,
  draft: 0,
  superseded: 0,
  legacy: 0,
  inbox_pending: 0,
}

/** Optional compact Electron desktop popover for mounting local dirs & triggering immediate scan. */
function DesktopLocalMountPopover({ onIngested }: { onIngested: () => void }) {
  const localKb = bridge?.localKb
  const [open, setOpen] = useState(false)
  const [kbInfo, setKbInfo] = useState<LocalKbInfo | null>(null)
  const [mountDomain, setMountDomain] = useState<'work:main' | 'study:personal'>('work:main')
  const [busy, setBusy] = useState<'mount' | 'ingest' | 'remove' | null>(null)

  const reloadInfo = useCallback(async () => {
    if (!localKb) return
    try {
      setKbInfo(await localKb.info())
    } catch {
      /* ignore */
    }
  }, [localKb])

  useEffect(() => {
    if (open) void reloadInfo()
  }, [open, reloadInfo])

  if (!localKb) return null

  const handleIngest = async () => {
    if (busy) return
    setBusy('ingest')
    try {
      const r = await localKb.ingestNow()
      if (r.ok) {
        toast.success(r.summary || '本地知识目录扫描已完成')
        void reloadInfo()
        onIngested()
      } else {
        toast.error(r.error || '扫描失败')
      }
    } finally {
      setBusy(null)
    }
  }

  const handleMount = async () => {
    if (busy) return
    setBusy('mount')
    try {
      const r = await localKb.addMount(mountDomain)
      if (r.ok) {
        setKbInfo(r.info)
        toast.success('已挂载本地目录；点击「立即扫描」同步最新文档')
      } else if (!r.cancelled && r.error) {
        toast.error(r.error)
      }
    } finally {
      setBusy(null)
    }
  }

  const handleRemove = async (dirPath: string) => {
    if (busy) return
    setBusy('remove')
    try {
      const r = await localKb.removeMount(dirPath)
      if (r.ok) {
        setKbInfo(r.info)
        toast.message('已移除本地挂载目录')
      } else if (r.error) {
        toast.error(r.error)
      }
    } finally {
      setBusy(null)
    }
  }

  return (
    <FloatingPopover
      open={open}
      onOpenChange={setOpen}
      side="bottom"
      align="start"
      sideOffset={6}
      ariaLabel="本机知识目录管理"
      testId="kb-local-mount-popover"
      className="w-[340px] p-3 text-xs flex flex-col gap-2.5"
      trigger={
        <button
          type="button"
          data-testid="reflect-kb-mount"
          title="管理本机挂载目录与立即扫描"
          aria-label="管理本机挂载目录"
          onClick={() => setOpen((v) => !v)}
          className="p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
        >
          <FolderPlus size={13} aria-hidden="true" />
        </button>
      }
    >
      <div className="flex items-center justify-between gap-2">
        <span className="font-semibold text-[var(--ink-primary)]">
          本机挂载目录（{kbInfo?.mounts.length ?? 0}）
        </span>
        <button
          type="button"
          data-testid="reflect-kb-ingest"
          disabled={busy !== null}
          onClick={() => void handleIngest()}
          className="ut-btn-primary px-2.5 py-1 text-xs font-medium inline-flex items-center gap-1"
        >
          <Icon name="play" size={10} />
          <span>{busy === 'ingest' ? '扫描中…' : '立即扫描'}</span>
        </button>
      </div>

      <div className="flex items-center gap-1.5">
        <select
          aria-label="挂载归属域"
          value={mountDomain}
          onChange={(e) => setMountDomain(e.target.value as 'work:main' | 'study:personal')}
          className="flex-1 px-2 py-1 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-secondary)]"
        >
          <option value="work:main">工作资料目录</option>
          <option value="study:personal">个人研习目录（仅本人可见）</option>
        </select>
        <button
          type="button"
          disabled={busy !== null}
          onClick={() => void handleMount()}
          className="ut-btn-sec px-2.5 py-1 text-xs shrink-0"
        >
          添加目录
        </button>
      </div>

      {kbInfo && kbInfo.mounts.length > 0 ? (
        <div className="max-h-40 overflow-y-auto divide-y divide-[var(--border-subtle)] border-t border-[var(--border-subtle)] pt-1">
          {kbInfo.mounts.map((m) => (
            <div key={m.path} className="py-1.5 flex items-center justify-between gap-2">
              <div className="min-w-0 flex-1">
                <div className="font-mono text-[11px] text-[var(--ink-primary)] truncate" title={m.path}>
                  {m.path}
                </div>
                <div className="text-[10.5px] text-[var(--ink-tertiary)]">
                  {m.domain.startsWith('study:') ? '个人研习' : '工作资料'}
                </div>
              </div>
              <button
                type="button"
                disabled={busy !== null}
                onClick={() => void handleRemove(m.path)}
                className="text-[11px] text-[var(--ink-tertiary)] hover:text-[var(--status-danger)] shrink-0"
              >
                移除
              </button>
            </div>
          ))}
        </div>
      ) : (
        <div className="text-[11.5px] text-[var(--ink-tertiary)]">
          挂载本地目录后由本机节点只读建立索引并安全存档，不改动任何原文件。
        </div>
      )}
    </FloatingPopover>
  )
}

// ── Main 3-Pane KbWorkbench ───────────────────────────────────────────────────────────────────────────────────

export interface KbWorkbenchProps {
  onOpenMatter?: (matterId: string) => void
  initialEntityId?: string | null
  initialArtifactId?: string | null
}

export function KbWorkbench({
  onOpenMatter,
  initialEntityId = null,
  initialArtifactId = null,
}: KbWorkbenchProps) {
  const connState = useConn()
  const mountTsRef = useRef<number>(Date.now())

  // Core workbench state
  const [selectedTarget, setSelectedTarget] = useState<KbWorkbenchTarget>(() =>
    initialEntityId ? { kind: 'entity', entityId: initialEntityId } : { kind: 'inbox' },
  )
  const [centerTab, setCenterTab] = useState<KbCenterTab>('docs')
  const [selectedDocId, setSelectedDocId] = useState<string | null>(initialArtifactId)
  const [selectedVersionSha, setSelectedVersionSha] = useState<string | null>(null)
  const [docFilters, setDocFilters] = useState<KbDocFilters>(DEFAULT_KB_DOC_FILTERS)
  const [viewerOpen, setViewerOpen] = useState(true)
  const [searchOpen, setSearchOpen] = useState(false)

  // Entity catalog state
  const [entities, setEntities] = useState<WikiEntityCard[]>([])
  const [entitiesLoading, setEntitiesLoading] = useState(false)
  const [kbConnected, setKbConnected] = useState(false)
  const [inboxPending, setInboxPending] = useState(0)
  const [legacyTotalCount, setLegacyTotalCount] = useState<number | undefined>(undefined)
  const [hasAutoPickedTarget, setHasAutoPickedTarget] = useState(Boolean(initialEntityId))

  // Docs list state
  const [docs, setDocs] = useState<KbDocSummary[]>([])
  const [docsCounts, setDocsCounts] = useState<KbDocsCounts>(EMPTY_COUNTS)
  const [docsTotal, setDocsTotal] = useState(0)
  const [nextCursor, setNextCursor] = useState<string | null>(null)
  const [docsLoading, setDocsLoading] = useState(false)
  const [docsLoadingMore, setDocsLoadingMore] = useState(false)
  const [docsError, setDocsError] = useState<string | null>(null)

  // Live refresh nonces, monotonic request seq guards & "刚更新" indicators
  const [refreshNonce, setRefreshNonce] = useState(0)
  const [manualFreshEntities, setManualFreshEntities] = useState<Set<string>>(() => new Set())
  const [seenEntityTs, setSeenEntityTs] = useState<Map<string, number>>(() => new Map())
  const [freshDocIds, setFreshDocIds] = useState<Set<string>>(() => new Set())
  const lastLiveSeqRef = useRef<number>(0)
  const entitiesReqSeqRef = useRef<number>(0)
  const docsReqSeqRef = useRef<number>(0)

  // Subscribe to real-time Noise NK signals (`kb_doc` & `wiki_entity`)
  const liveKbDocs = useList(store, 'kb_doc')
  const liveWikiEntities = useList(store, 'wiki_entity')

  // Measure actual workbench container width (not just window.innerWidth) so embedded ReflectView and
  // standalone full-width ⌘5 知识 both dock 3 spacious panes cleanly whenever >= 1080px is available.
  const containerRef = useRef<HTMLDivElement | null>(null)
  const [narrowLayout, setNarrowLayout] = useState(() =>
    typeof window !== 'undefined' ? window.innerWidth < 1080 : false,
  )
  useEffect(() => {
    const updateFromWidth = (w: number) => {
      if (w > 0) setNarrowLayout(w < 1080)
    }
    const el = containerRef.current
    if (el && typeof ResizeObserver !== 'undefined') {
      updateFromWidth(el.getBoundingClientRect().width)
      const ro = new ResizeObserver((entries) => {
        const w = entries[0]?.contentRect.width ?? 0
        updateFromWidth(w)
      })
      ro.observe(el)
      return () => ro.disconnect()
    }
    const onResize = () => updateFromWidth(window.innerWidth)
    window.addEventListener('resize', onResize)
    return () => window.removeEventListener('resize', onResize)
  }, [])

  // Handle cross-view jump requests (e.g. from CommandPalette)
  const applyJumpPayload = useCallback((payload: KbOpenPayload | null) => {
    if (!payload) return
    if (payload.inbox) {
      setSelectedTarget({ kind: 'inbox' })
      setHasAutoPickedTarget(true)
    } else if (payload.entityId) {
      setSelectedTarget({ kind: 'entity', entityId: payload.entityId })
      setHasAutoPickedTarget(true)
    }
    if (payload.artifactId) {
      setSelectedDocId(payload.artifactId)
      setSelectedVersionSha(null)
      setViewerOpen(true)
    }
  }, [])

  useEffect(() => {
    applyJumpPayload(consumePendingKbOpen())
    const onOpen = (e: Event) => {
      applyJumpPayload((e as CustomEvent<KbOpenPayload>).detail ?? null)
    }
    window.addEventListener(KB_OPEN_EVENT, onOpen)
    return () => window.removeEventListener(KB_OPEN_EVENT, onOpen)
  }, [applyJumpPayload])

  // Capture ⌘K while KbWorkbench is active to open KB Global Search (`GET /api/v1/search?scope=kb`)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault()
        e.stopImmediatePropagation()
        setSearchOpen((v) => !v)
      }
    }
    window.addEventListener('keydown', onKeyDown, true)
    return () => window.removeEventListener('keydown', onKeyDown, true)
  }, [])

  // Load entity list from `GET /api/v1/wiki/entities` (falling back smoothly to `GET /api/v1/kb/docs` synthesis on 404)
  const loadEntities = useCallback(async () => {
    if (connState.s !== 'live') return
    const reqSeq = ++entitiesReqSeqRef.current
    setEntitiesLoading(true)
    try {
      const res = await conn.request('GET', '/api/v1/wiki/entities', {
        query: { include_studies: '1' },
      })
      if (entitiesReqSeqRef.current !== reqSeq) return
      if (res.status >= 200 && res.status < 300) {
        const data = res.body as WikiEntitiesRes
        const list = Array.isArray(data.entities) ? data.entities : []
        setEntities(list)
        setInboxPending(Number(data.inbox_pending ?? 0))
        setKbConnected(true)
        if (!hasAutoPickedTarget) {
          const grouped = groupEntitiesForTree(list)
          const firstEnt = grouped.work[0] ?? grouped.studies[0] ?? list[0]
          if (firstEnt) {
            setSelectedTarget({ kind: 'entity', entityId: firstEnt.id })
            setCenterTab(firstEnt.exists ? 'brief' : 'docs')
          } else {
            setSelectedTarget({ kind: 'inbox' })
          }
          setHasAutoPickedTarget(true)
        }
        return
      }

      // Graceful fallback when Hub hasn't mounted `/api/v1/wiki/entities` yet
      const fb = await conn.request('GET', '/api/v1/kb/docs', {
        query: { lifecycle: 'all', grouped: '1', limit: '200' },
      })
      if (entitiesReqSeqRef.current !== reqSeq) return
      if (fb.status >= 200 && fb.status < 300) {
        const parsed = KbDocsRes.safeParse(fb.body)
        if (parsed.success) {
          setKbConnected(parsed.data.connected)
          setLegacyTotalCount(parsed.data.counts.legacy)
          const synth = synthesizeEntitiesFromDocs(
            parsed.data.items,
            parsed.data.counts.inbox_pending,
            parsed.data.seq,
          )
          setEntities(synth.entities)
          setInboxPending(synth.inbox_pending)
          if (!hasAutoPickedTarget) {
            const grouped = groupEntitiesForTree(synth.entities)
            const firstEnt = grouped.work[0] ?? grouped.studies[0] ?? synth.entities[0]
            if (firstEnt) {
              setSelectedTarget({ kind: 'entity', entityId: firstEnt.id })
              setCenterTab('docs')
            } else {
              setSelectedTarget({ kind: 'inbox' })
            }
            setHasAutoPickedTarget(true)
          }
        }
      }
    } catch {
      /* keep prior state on transient error */
    } finally {
      if (entitiesReqSeqRef.current === reqSeq) setEntitiesLoading(false)
    }
  }, [connState.s, hasAutoPickedTarget])

  useEffect(() => {
    void loadEntities()
    return () => {
      entitiesReqSeqRef.current += 1
    }
  }, [loadEntities, refreshNonce])

  // Load docs list for active target & filters (`GET /api/v1/kb/docs`) with monotonic seq guard
  const loadDocs = useCallback(
    async (cursor?: string | null) => {
      if (connState.s !== 'live') return
      const reqSeq = ++docsReqSeqRef.current
      const append = Boolean(cursor)
      if (append) setDocsLoadingMore(true)
      else setDocsLoading(true)
      setDocsError(null)
      try {
        const query = buildKbDocsQueryParams(selectedTarget, docFilters, cursor)
        const res = await conn.request('GET', '/api/v1/kb/docs', { query })
        if (docsReqSeqRef.current !== reqSeq) return
        if (res.status >= 200 && res.status < 300) {
          const parsed = KbDocsRes.safeParse(res.body)
          if (parsed.success) {
            setKbConnected(parsed.data.connected)
            setDocs((prev) => (append ? [...prev, ...parsed.data.items] : parsed.data.items))
            setDocsCounts(parsed.data.counts)
            setDocsTotal(parsed.data.total)
            setNextCursor(parsed.data.next_cursor)
            if (selectedTarget.kind === 'inbox') {
              setInboxPending(parsed.data.counts.inbox_pending)
            } else if (selectedTarget.kind === 'legacy_all') {
              setLegacyTotalCount(parsed.data.counts.legacy)
            }
          } else {
            setDocsError('文档列表数据格式异常')
          }
        } else {
          const msg = (res.body as { error?: string } | null)?.error
          setDocsError(msg || `加载文档列表失败（状态码 ${res.status}）`)
        }
      } catch (e) {
        if (docsReqSeqRef.current !== reqSeq) return
        setDocsError(e instanceof Error ? e.message : '连接中断，无法拉取文档列表')
      } finally {
        if (docsReqSeqRef.current === reqSeq) {
          if (append) setDocsLoadingMore(false)
          else setDocsLoading(false)
        }
      }
    },
    [connState.s, selectedTarget, docFilters],
  )

  useEffect(() => {
    void loadDocs(null)
    return () => {
      docsReqSeqRef.current += 1
    }
  }, [loadDocs, refreshNonce])

  // React to real-time Noise NK `kb_doc` & `wiki_entity` events: light up "刚更新" dot + quiet refresh!
  useEffect(() => {
    let newestSeq = lastLiveSeqRef.current
    const touchedEntities = new Set<string>()
    const touchedDocs = new Set<string>()

    for (const r of liveKbDocs) {
      if (r.seq > lastLiveSeqRef.current && r.data.ts > mountTsRef.current) {
        if (r.seq > newestSeq) newestSeq = r.seq
        touchedDocs.add(r.data.id)
        if (r.data.entity_id) touchedEntities.add(r.data.entity_id)
      }
    }
    for (const r of liveWikiEntities) {
      if (r.seq > lastLiveSeqRef.current && r.data.ts > mountTsRef.current) {
        if (r.seq > newestSeq) newestSeq = r.seq
        touchedEntities.add(r.data.id)
      }
    }

    if (newestSeq <= lastLiveSeqRef.current) return
    lastLiveSeqRef.current = newestSeq

    if (touchedEntities.size > 0) {
      setManualFreshEntities((prev) => new Set([...prev, ...touchedEntities]))
    }
    if (touchedDocs.size > 0) {
      setFreshDocIds((prev) => new Set([...prev, ...touchedDocs]))
    }

    const timer = window.setTimeout(() => {
      setRefreshNonce((n) => n + 1)
    }, 350)
    return () => window.clearTimeout(timer)
  }, [liveKbDocs, liveWikiEntities])

  const freshEntityIds = useMemo(
    () =>
      computeFreshEntityIds({
        manualFreshIds: manualFreshEntities,
        liveKbDocs,
        liveWikiEntities,
        mountTs: mountTsRef.current,
        seenEntityTs,
      }),
    [manualFreshEntities, liveKbDocs, liveWikiEntities, seenEntityTs],
  )

  // Clear "刚更新" indicator when user opens that entity (recording dismissed watermark so old events don't re-light it)
  const handleSelectTarget = useCallback(
    (target: KbWorkbenchTarget) => {
      setSelectedTarget(target)
      setHasAutoPickedTarget(true)
      setDocFilters((prev) => ({ ...prev, docClass: null, q: '' }))
      if (target.kind === 'entity') {
        const entityId = target.entityId
        setManualFreshEntities((prev) => {
          if (!prev.has(entityId)) return prev
          const next = new Set(prev)
          next.delete(entityId)
          return next
        })
        let latestTs = Date.now()
        for (const r of liveKbDocs) {
          if (r.data.entity_id === entityId && r.data.ts > latestTs) latestTs = r.data.ts
        }
        for (const r of liveWikiEntities) {
          if (r.data.id === entityId && r.data.ts > latestTs) latestTs = r.data.ts
        }
        setSeenEntityTs((prev) => {
          const next = new Map(prev)
          next.set(entityId, Math.max(prev.get(entityId) ?? 0, latestTs))
          return next
        })
      } else {
        setCenterTab('docs')
      }
    },
    [liveKbDocs, liveWikiEntities],
  )

  const handleSelectDoc = useCallback((artifactId: string, versionSha: string | null = null) => {
    setSelectedDocId(artifactId)
    setSelectedVersionSha(versionSha)
    setViewerOpen(true)
    setFreshDocIds((prev) => {
      if (!prev.has(artifactId)) return prev
      const next = new Set(prev)
      next.delete(artifactId)
      return next
    })
  }, [])

  const handleMutated = useCallback(() => {
    setRefreshNonce((n) => n + 1)
  }, [])

  const selectedEntity = useMemo(
    () =>
      selectedTarget.kind === 'entity'
        ? entities.find((e) => e.id === selectedTarget.entityId) ?? null
        : null,
    [selectedTarget, entities],
  )

  const handleSwitchToDocsFiltered = useCallback((docClass?: DocClass | null) => {
    setCenterTab('docs')
    if (docClass !== undefined) {
      setDocFilters((prev) => ({
        ...prev,
        docClass,
        ...(docClass === 'draft_scratch' ? { showDrafts: true } : {}),
      }))
    }
  }, [])

  const handleJumpEntityBrief = useCallback((entityId: string) => {
    setSelectedTarget({ kind: 'entity', entityId })
    setCenterTab('brief')
  }, [])

  const centerHeaderTitle =
    selectedTarget.kind === 'inbox'
      ? '待归类收件箱'
      : selectedTarget.kind === 'legacy_all'
        ? 'Legacy 历史库'
        : selectedEntity
          ? formatEntityDisplayName(selectedEntity)
          : selectedTarget.entityId

  const centerPane = (
    <div className="h-full min-h-0 flex flex-col overflow-hidden bg-[var(--bg-canvas)]">
      {/* Center Top Bar (Entity Title + Tab 1 项目简报 / Tab 2 全部文档 + Right Viewer Toggle) */}
      {selectedTarget.kind === 'entity' ? (
        <div className="shrink-0 px-4 py-2 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)] flex items-center justify-between gap-2.5 min-w-0">
          <div className="flex items-center gap-2.5 min-w-0 flex-1">
            <span
              title={centerHeaderTitle}
              className="text-[14px] font-semibold text-[var(--ink-primary)] truncate min-w-0 max-w-[260px]"
            >
              {centerHeaderTitle}
            </span>
            <div
              role="tablist"
              aria-label="项目知识视图"
              data-motion-group
              className="flex items-center gap-1 p-0.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)] border border-[var(--border-subtle)] shrink-0"
            >
              <button
                type="button"
                role="tab"
                aria-selected={centerTab === 'brief'}
                data-testid="kb-center-tab-brief"
                onClick={() => setCenterTab('brief')}
                className={`relative isolate px-2.5 py-1 rounded-[6px] text-xs font-medium transition-colors ${
                  centerTab === 'brief'
                    ? 'text-[var(--ink-primary)]'
                    : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
                }`}
              >
                {centerTab === 'brief' ? (
                  <MotionIndicator className="rounded-[6px] bg-[var(--bg-surface)] shadow-[var(--shadow-sm)]" />
                ) : null}
                <span>项目简报</span>
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={centerTab === 'docs'}
                data-testid="kb-center-tab-docs"
                onClick={() => setCenterTab('docs')}
                className={`relative isolate px-2.5 py-1 rounded-[6px] text-xs font-medium transition-colors inline-flex items-center gap-1 ${
                  centerTab === 'docs'
                    ? 'text-[var(--ink-primary)]'
                    : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
                }`}
              >
                {centerTab === 'docs' ? (
                  <MotionIndicator className="rounded-[6px] bg-[var(--bg-surface)] shadow-[var(--shadow-sm)]" />
                ) : null}
                <span>全部文档</span>
                <span className="text-[11px] text-[var(--ink-tertiary)] ut-num">
                  {docsCounts.canonical}
                </span>
              </button>
            </div>
          </div>

          <button
            type="button"
            data-testid="kb-toggle-viewer-pane"
            onClick={() => setViewerOpen((v) => !v)}
            title={viewerOpen ? '收起右栏原件阅览器' : '展开右栏原件阅览器'}
            aria-label={viewerOpen ? '收起右栏原件阅览器' : '展开右栏原件阅览器'}
            className="ut-btn-ghost px-2 py-1 text-xs inline-flex items-center gap-1 shrink-0"
          >
            {viewerOpen ? <PanelRightClose size={13} aria-hidden="true" /> : <PanelRightOpen size={13} aria-hidden="true" />}
            <span className="hidden sm:inline">{viewerOpen ? '收起阅览' : '原件阅览'}</span>
          </button>
        </div>
      ) : null}

      {/* Active Center Tab Panel */}
      <div className="flex-1 min-h-0 overflow-hidden">
        {selectedTarget.kind === 'entity' && centerTab === 'brief' ? (
          <KbWikiBriefTab
            entity={selectedEntity}
            entityId={selectedTarget.entityId}
            refreshNonce={refreshNonce}
            entityDocs={docs}
            onOpenDoc={(id) => handleSelectDoc(id, null)}
            onSwitchToDocs={handleSwitchToDocsFiltered}
            onOpenMatter={onOpenMatter}
            onEntityMutated={handleMutated}
          />
        ) : (
          <KbDocsListTab
            target={selectedTarget}
            docs={docs}
            counts={docsCounts}
            total={docsTotal}
            loading={docsLoading}
            loadingMore={docsLoadingMore}
            hasMore={Boolean(nextCursor)}
            error={docsError}
            filters={docFilters}
            selectedDocId={selectedDocId}
            freshDocIds={freshDocIds}
            entities={entities}
            onChangeFilters={(patch) => setDocFilters((prev) => ({ ...prev, ...patch }))}
            onSelectDoc={(docId) => handleSelectDoc(docId, null)}
            onLoadMore={() => {
              if (nextCursor) void loadDocs(nextCursor)
            }}
            onMutated={handleMutated}
          />
        )}
      </div>
    </div>
  )

  const rightPane = (
    <KbOriginalViewer
      artifactId={selectedDocId}
      selectedVersionSha={selectedVersionSha}
      entities={entities}
      refreshNonce={refreshNonce}
      onSelectDoc={(id, sha) => handleSelectDoc(id, sha ?? null)}
      onSelectVersionSha={setSelectedVersionSha}
      onJumpEntityBrief={handleJumpEntityBrief}
      onOpenMatter={onOpenMatter}
      onMutated={handleMutated}
      onClose={() => setViewerOpen(false)}
    />
  )

  return (
    <div
      ref={containerRef}
      data-testid="reflect-kb-panel"
      className="h-full w-full min-h-0 flex flex-col overflow-hidden bg-[var(--bg-canvas)] relative"
    >
      <Group
        id="ut-kb-workbench-panes"
        orientation="horizontal"
        className="flex-1 min-h-0 w-full overflow-hidden"
      >
        {/* Pane 1: Compact Left Entity Rail (220px default) */}
        <Panel
          id="ut-kb-left-panel"
          defaultSize="220px"
          minSize="196px"
          maxSize="300px"
          groupResizeBehavior="preserve-pixel-size"
          className="h-full overflow-hidden"
        >
          <KbEntityTree
            entities={entities}
            loading={entitiesLoading}
            connected={kbConnected}
            inboxPending={inboxPending}
            legacyTotalCount={legacyTotalCount}
            selectedTarget={selectedTarget}
            freshEntityIds={freshEntityIds}
            onSelectTarget={handleSelectTarget}
            onOpenSearch={() => setSearchOpen(true)}
            onRefresh={handleMutated}
            localMountTrigger={<DesktopLocalMountPopover onIngested={handleMutated} />}
          />
        </Panel>

        <Separator
          id="ut-kb-left-sep"
          aria-label="调整项目目录宽度"
          className="ut-resizer"
        />

        {/* Pane 2: Generous Center Brief / Docs (>= 380px) */}
        <Panel
          id="ut-kb-center-panel"
          minSize="380px"
          groupResizeBehavior="preserve-relative-size"
          className="h-full min-w-0 overflow-hidden"
        >
          {centerPane}
        </Panel>

        {/* Pane 3: Spacious Right Safe Original Viewer (47% default, >= 440px) */}
        {viewerOpen && !narrowLayout ? (
          <>
            <Separator
              id="ut-kb-right-sep"
              aria-label="调整原件阅览器宽度"
              className="ut-resizer"
            />
            <Panel
              id="ut-kb-right-panel"
              defaultSize="47%"
              minSize="440px"
              maxSize="62%"
              groupResizeBehavior="preserve-relative-size"
              className="h-full min-w-0 overflow-hidden"
            >
              {rightPane}
            </Panel>
          </>
        ) : null}
      </Group>

      {/* Narrow Container (<1080px) Slide-over Right Viewer */}
      {viewerOpen && narrowLayout && selectedDocId ? (
        <div
          className="ut-fade absolute inset-0 z-20 flex justify-end bg-black/20 backdrop-blur-[1px]"
          onClick={() => setViewerOpen(false)}
        >
          <div
            className="ut-panel h-full w-[min(680px,92dvw)] shadow-[var(--shadow-lg)] overflow-hidden"
            onClick={(e) => e.stopPropagation()}
          >
            {rightPane}
          </div>
        </div>
      ) : null}

      {/* ⌘K Global KB Search Modal */}
      <KbSearchModal
        open={searchOpen}
        onClose={() => setSearchOpen(false)}
        onSelectDoc={(id) => handleSelectDoc(id, null)}
      />
    </div>
  )
}
