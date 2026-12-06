// Reusable Eta plan.tsx-inspired topological DAG viewer with critical path accenting,
// curved cubic Bezier SVG dependency edges, shape-signature layout memoization,
// and interactive dependency linking + cycle prevention.
import { useCallback, useId, useMemo, useRef, useState, type DragEvent } from 'react'
import { Icon } from '../../lib/icons.tsx'
import { toast } from '../ui.tsx'

export type PlanDagTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger'

export type PlanDagNode = {
  id: string
  title: string
  subtitle?: string
  status: string
  statusTone: PlanDagTone
  dependsOn: string[]
  parentId?: string
  badge?: string
}

export type DagMetrics = {
  cardWidth: number
  cardHeight: number
  colGap: number
  rowGap: number
  padLeft: number
  padRight: number
  headerTop: number
  cardsTop: number
  padBottom: number
}

export const DAG_METRICS: DagMetrics = {
  cardWidth: 256,
  cardHeight: 78,
  colGap: 48,
  rowGap: 14,
  padLeft: 16,
  padRight: 16,
  headerTop: 14,
  cardsTop: 42,
  padBottom: 16,
}

export type DagNodePos = {
  col: number
  row: number
  x: number
  y: number
}

export type DagEdgeLayout = {
  key: string
  fromId: string
  toId: string
  path: string
  critical: boolean
  backward: boolean
}

export type DagLayout = {
  shape: string
  columns: string[][]
  levels: Map<string, number>
  parents: Map<string, string>
  positions: Map<string, DagNodePos>
  edges: DagEdgeLayout[]
  criticalNodes: Set<string>
  criticalEdges: Set<string>
  width: number
  height: number
}

export type DagLayoutCache = {
  shape: string
  layout: DagLayout
}

export type PlanDagActionResult = { ok: boolean; error?: string }

export type PlanDagViewProps = {
  viewId?: string
  nodes: readonly PlanDagNode[]
  selectedId?: string | null
  onSelectNode?: (id: string) => void
  onAddDependency?: (
    fromId: string,
    toId: string,
  ) => Promise<PlanDagActionResult | void> | PlanDagActionResult | void
  onRemoveDependency?: (
    fromId: string,
    toId: string,
  ) => Promise<PlanDagActionResult | void> | PlanDagActionResult | void
  /** Optional custom header label per step column (defaults to "第 N 步"). */
  stepTitle?: (stepIndex: number, nodesInStep: readonly PlanDagNode[]) => string
  emptyHint?: string
  connectLabel?: string
  edgeNoun?: string
  className?: string
}

const DAG_DRAG_MIME = 'application/x-ut-dag-from'

const TONE_DOT: Record<PlanDagTone, string> = {
  neutral: 'bg-[var(--ink-tertiary)]',
  accent: 'bg-[var(--accent)]',
  ok: 'bg-[var(--status-ok)]',
  warn: 'bg-[var(--status-warn)]',
  danger: 'bg-[var(--status-danger)]',
}

const TONE_TEXT: Record<PlanDagTone, string> = {
  neutral: 'text-[var(--ink-tertiary)]',
  accent: 'text-[var(--accent)]',
  ok: 'text-[var(--status-ok)]',
  warn: 'text-[var(--status-warn)]',
  danger: 'text-[var(--status-danger)]',
}

// ── Pure DAG algorithms & shape-signature memoization (exported for unit tests) ───────────────────────────────────

/**
 * Compute structural shape signature (Eta plan.tsx:126-151 pattern).
 * Depends ONLY on node IDs, order, and in-graph dependency edges — NOT titles, subtitles, badges, or live status —
 * so streaming updates to card labels/timers never re-layout the graph.
 */
export function computeDagShape(nodes: readonly Pick<PlanDagNode, 'id' | 'dependsOn'>[]): string {
  const ids = new Set(nodes.map((n) => n.id))
  return nodes
    .map((n) => {
      const validDeps = (n.dependsOn ?? []).filter((d) => d !== n.id && ids.has(d))
      return `${n.id}:${validDeps.join(',')}`
    })
    .join('|')
}

/**
 * Topological layering (Eta facts.ts:87-115 pattern): each node sits one column after its deepest prerequisite.
 * Cycles are broken gracefully where they close.
 */
export function computeDagLevels(nodes: readonly Pick<PlanDagNode, 'id' | 'dependsOn'>[]): {
  levels: Map<string, number>
  parents: Map<string, string>
} {
  const ids = new Set(nodes.map((n) => n.id))
  const byId = new Map(nodes.map((n) => [n.id, n]))
  const levels = new Map<string, number>()
  const parents = new Map<string, string>()
  const inStack = new Set<string>()

  function levelOf(id: string): number {
    const known = levels.get(id)
    if (known !== undefined) return known
    if (inStack.has(id)) return 0
    inStack.add(id)
    let next = 0
    for (const depId of byId.get(id)?.dependsOn ?? []) {
      if (depId === id || !ids.has(depId) || inStack.has(depId)) continue
      const depth = levelOf(depId) + 1
      if (depth > next) {
        next = depth
        parents.set(id, depId)
      }
    }
    inStack.delete(id)
    levels.set(id, next)
    return next
  }

  for (const n of nodes) levelOf(n.id)
  return { levels, parents }
}

/**
 * Check whether adding edge `fromId -> toId` (`toId` waits on `fromId`) would create a dependency cycle.
 */
export function wouldCreateCycle(
  nodes: readonly Pick<PlanDagNode, 'id' | 'dependsOn'>[],
  fromId: string,
  toId: string,
): boolean {
  if (!fromId || !toId) return false
  if (fromId === toId) return true
  const byId = new Map(nodes.map((n) => [n.id, n]))
  const visited = new Set<string>()
  const stack = [fromId]
  while (stack.length > 0) {
    const cur = stack.pop()!
    if (cur === toId) return true
    if (visited.has(cur)) continue
    visited.add(cur)
    for (const dep of byId.get(cur)?.dependsOn ?? []) {
      if (!visited.has(dep)) stack.push(dep)
    }
  }
  return false
}

/** Build a smooth cubic Bezier SVG path between two cards' right/left midpoints. */
export function buildCubicEdgePath(
  from: { x: number; y: number },
  to: { x: number; y: number },
  metrics: DagMetrics = DAG_METRICS,
): { path: string; backward: boolean } {
  const startX = from.x + metrics.cardWidth
  const startY = from.y + metrics.cardHeight / 2
  const endX = to.x - 2
  const endY = to.y + metrics.cardHeight / 2
  if (endX > startX) {
    const midX = (startX + endX) / 2
    return {
      path: `M ${startX} ${startY} C ${midX} ${startY} ${midX} ${endY} ${endX} ${endY}`,
      backward: false,
    }
  }
  const liftY = Math.min(startY, endY) - 28
  return {
    path: `M ${startX} ${startY} C ${startX + 26} ${liftY} ${endX - 26} ${liftY} ${endX} ${endY}`,
    backward: true,
  }
}

export function computeDagLayout(
  nodes: readonly Pick<PlanDagNode, 'id' | 'dependsOn'>[],
  metrics: DagMetrics = DAG_METRICS,
): DagLayout {
  const shape = computeDagShape(nodes)
  const { levels, parents } = computeDagLevels(nodes)

  const columns: string[][] = []
  for (const node of nodes) {
    const col = levels.get(node.id) ?? 0
    ;(columns[col] ??= []).push(node.id)
  }

  // Highlight critical path when the DAG spans at least 2 topological steps.
  const criticalNodes = new Set<string>()
  const criticalEdges = new Set<string>()
  if (columns.length > 1) {
    let cursor: string | undefined = columns[columns.length - 1]?.[0]
    while (cursor && !criticalNodes.has(cursor)) {
      criticalNodes.add(cursor)
      const prev = parents.get(cursor)
      if (prev) criticalEdges.add(`${prev}->${cursor}`)
      cursor = prev
    }
  }

  const pitchY = metrics.cardHeight + metrics.rowGap
  const positions = new Map<string, DagNodePos>()
  columns.forEach((colIds, colIdx) => {
    const x = metrics.padLeft + colIdx * (metrics.cardWidth + metrics.colGap)
    colIds.forEach((id, rowIdx) => {
      positions.set(id, {
        col: colIdx,
        row: rowIdx,
        x,
        y: metrics.cardsTop + rowIdx * pitchY,
      })
    })
  })

  const ids = new Set(nodes.map((n) => n.id))
  const edges: DagEdgeLayout[] = []
  const seenEdges = new Set<string>()
  for (const node of nodes) {
    const toPos = positions.get(node.id)
    if (!toPos) continue
    for (const depId of node.dependsOn ?? []) {
      if (depId === node.id || !ids.has(depId)) continue
      const key = `${depId}->${node.id}`
      if (seenEdges.has(key)) continue
      seenEdges.add(key)
      const fromPos = positions.get(depId)
      if (!fromPos) continue
      const { path, backward } = buildCubicEdgePath(fromPos, toPos, metrics)
      edges.push({
        key,
        fromId: depId,
        toId: node.id,
        path,
        critical: criticalEdges.has(key),
        backward,
      })
    }
  }

  const colCount = Math.max(1, columns.length)
  const maxRows = Math.max(1, ...columns.map((c) => c.length))
  const width =
    metrics.padLeft +
    colCount * metrics.cardWidth +
    Math.max(0, colCount - 1) * metrics.colGap +
    metrics.padRight
  const height =
    metrics.cardsTop +
    maxRows * metrics.cardHeight +
    Math.max(0, maxRows - 1) * metrics.rowGap +
    metrics.padBottom

  return {
    shape,
    columns,
    levels,
    parents,
    positions,
    edges,
    criticalNodes,
    criticalEdges,
    width,
    height,
  }
}

/**
 * Pure shape-signature cache step (mirrors Eta `createPlan`'s `equals: (prev, next) => prev.shape === next.shape`).
 * Returns the previous cache object untouched when the graph topology hasn't changed.
 */
export function memoizeDagLayout(
  prev: DagLayoutCache | null,
  nodes: readonly Pick<PlanDagNode, 'id' | 'dependsOn'>[],
  metrics: DagMetrics = DAG_METRICS,
): DagLayoutCache {
  const shape = computeDagShape(nodes)
  if (prev && prev.shape === shape) return prev
  return { shape, layout: computeDagLayout(nodes, metrics) }
}

// ── PlanDagView Component ─────────────────────────────────────────────────────────────────────────────────────────

export function PlanDagView({
  viewId = 'plan',
  nodes,
  selectedId = null,
  onSelectNode,
  onAddDependency,
  onRemoveDependency,
  stepTitle,
  emptyHint = '暂无可展示的计划节点',
  connectLabel = '连线设依赖',
  edgeNoun = '依赖关系',
  className = '',
}: PlanDagViewProps) {
  const rawId = useId()
  const markerPrefix = `ut-dag-${rawId.replace(/[^a-zA-Z0-9_-]/g, '')}`

  // Shape-signature memoization: live updates to titles, subtitles, badges, or statuses never re-layout the graph.
  const layoutCacheRef = useRef<DagLayoutCache | null>(null)
  layoutCacheRef.current = memoizeDagLayout(layoutCacheRef.current, nodes)
  const layout = layoutCacheRef.current.layout

  const nodeById = useMemo(() => new Map(nodes.map((n) => [n.id, n])), [nodes])

  const [connectMode, setConnectMode] = useState(false)
  const [fromPick, setFromPick] = useState('')
  const [toPick, setToPick] = useState('')
  const [dragFromId, setDragFromId] = useState<string | null>(null)
  const [dragOverId, setDragOverId] = useState<string | null>(null)
  const [hoveredEdgeKey, setHoveredEdgeKey] = useState<string | null>(null)
  const [cycleNotice, setCycleNotice] = useState<string | null>(null)
  const [busyKey, setBusyKey] = useState<string | null>(null)

  const handleAddEdge = useCallback(
    async (fromId: string, toId: string) => {
      if (!onAddDependency || !fromId || !toId) return
      setCycleNotice(null)

      if (fromId === toId) {
        const msg = '不能将节点连接到自身'
        setCycleNotice(msg)
        toast.warning(msg)
        return
      }

      const target = nodeById.get(toId)
      if (target?.dependsOn.includes(fromId)) {
        const msg = `该${edgeNoun}已存在`
        setCycleNotice(msg)
        toast.message(msg)
        return
      }

      if (wouldCreateCycle(nodes, fromId, toId)) {
        const fromTitle = nodeById.get(fromId)?.title ?? fromId
        const toTitle = target?.title ?? toId
        const msg = `不能形成循环依赖：「${fromTitle}」已直接或间接依赖「${toTitle}」`
        setCycleNotice(msg)
        toast.warning(msg)
        return
      }

      const opKey = `add:${fromId}->${toId}`
      setBusyKey(opKey)
      try {
        const res = await onAddDependency(fromId, toId)
        if (res && res.ok === false) {
          const err = res.error || `建立${edgeNoun}失败`
          setCycleNotice(err)
          toast.error(err)
        } else {
          setFromPick('')
          setToPick('')
        }
      } catch (e) {
        const err = e instanceof Error && e.message ? e.message : `建立${edgeNoun}失败`
        setCycleNotice(err)
        toast.error(err)
      } finally {
        setBusyKey(null)
      }
    },
    [onAddDependency, nodes, nodeById, edgeNoun],
  )

  const handleRemoveEdge = useCallback(
    async (fromId: string, toId: string) => {
      if (!onRemoveDependency || busyKey) return
      setCycleNotice(null)
      const opKey = `rm:${fromId}->${toId}`
      setBusyKey(opKey)
      try {
        const res = await onRemoveDependency(fromId, toId)
        if (res && res.ok === false) {
          toast.error(res.error || `移除${edgeNoun}失败`)
        }
      } catch (e) {
        toast.error(e instanceof Error && e.message ? e.message : `移除${edgeNoun}失败`)
      } finally {
        setBusyKey(null)
      }
    },
    [onRemoveDependency, busyKey, edgeNoun],
  )

  const handleCardClick = (nodeId: string) => {
    if (connectMode && onAddDependency) {
      setCycleNotice(null)
      if (!fromPick) {
        setFromPick(nodeId)
        return
      }
      if (fromPick === nodeId) {
        setFromPick('')
        return
      }
      void handleAddEdge(fromPick, nodeId)
      return
    }
    onSelectNode?.(nodeId)
  }

  const handleHandleDragStart = (e: DragEvent<HTMLDivElement>, fromId: string) => {
    e.stopPropagation()
    setDragFromId(fromId)
    e.dataTransfer.effectAllowed = 'link'
    e.dataTransfer.setData(DAG_DRAG_MIME, fromId)
    e.dataTransfer.setData('text/plain', fromId)
  }

  const handleCardDragOver = (e: DragEvent<HTMLDivElement>, targetId: string) => {
    if (!onAddDependency) return
    const src = dragFromId
    if (src && src === targetId) return
    e.preventDefault()
    e.dataTransfer.dropEffect = 'link'
    if (dragOverId !== targetId) setDragOverId(targetId)
  }

  const handleCardDrop = (e: DragEvent<HTMLDivElement>, targetId: string) => {
    if (!onAddDependency) return
    e.preventDefault()
    const src = e.dataTransfer.getData(DAG_DRAG_MIME) || dragFromId
    setDragFromId(null)
    setDragOverId(null)
    if (!src) return
    void handleAddEdge(src, targetId)
  }

  if (nodes.length === 0) {
    return (
      <div
        data-testid={`plan-dag-${viewId}`}
        className={`ut-card p-8 text-center text-xs text-[var(--ink-tertiary)] ${className}`}
      >
        {emptyHint}
      </div>
    )
  }

  const canConnect = Boolean(onAddDependency) && nodes.length >= 2
  const canRemove = Boolean(onRemoveDependency)

  return (
    <div
      data-testid={`plan-dag-${viewId}`}
      data-shape={layout.shape}
      className={`ut-card overflow-hidden flex flex-col ${className}`}
    >
      {/* Top Toolbar */}
      <div className="px-3.5 py-2.5 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)] flex items-center justify-between gap-2 flex-wrap">
        <div className="flex items-center gap-2 text-xs text-[var(--ink-secondary)] flex-wrap">
          <span className="font-medium text-[var(--ink-primary)]">计划拓扑图</span>
          <span className="ut-num text-[var(--ink-tertiary)]">
            {nodes.length} 项 · {layout.columns.length} 步 · {layout.edges.length} 条连线
          </span>
          {layout.criticalNodes.size > 1 ? (
            <span
              data-testid={`plan-dag-critical-badge-${viewId}`}
              className="px-2 py-0.5 rounded-full text-[11px] border border-[var(--accent)]/30 bg-[var(--accent-soft)] text-[var(--accent)] font-medium ut-num"
            >
              关键路径 {layout.criticalNodes.size} 步
            </span>
          ) : null}
        </div>

        {canConnect ? (
          <button
            type="button"
            data-testid={`dag-connect-toggle-${viewId}`}
            aria-pressed={connectMode}
            onClick={() => {
              setConnectMode((v) => !v)
              setFromPick('')
              setToPick('')
              setCycleNotice(null)
            }}
            className={`px-2.5 py-1 rounded-[var(--r-btn)] text-xs border transition-colors inline-flex items-center gap-1 ${
              connectMode
                ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)]'
            }`}
          >
            <Icon name="git" size={12} />
            <span>{connectMode ? '退出连线模式' : connectLabel}</span>
          </button>
        ) : null}
      </div>

      {/* Interactive Connect Bar */}
      {connectMode && canConnect ? (
        <div
          data-testid={`dag-connect-bar-${viewId}`}
          className="px-3.5 py-2.5 border-b border-[var(--border-subtle)] bg-[var(--accent-soft)]/45 flex items-center justify-between gap-2 flex-wrap text-xs"
        >
          <span className="text-[var(--ink-secondary)]">
            {fromPick
              ? `已选前置「${nodeById.get(fromPick)?.title ?? fromPick}」，再点目标卡片或从右侧选择完成连线`
              : '依次点击画布上的「前置节点 → 后续节点」，或拖卡片右缘圆点连线'}
          </span>
          <div className="flex items-center gap-1.5 flex-wrap">
            <select
              aria-label="前置节点"
              data-testid={`dag-connect-from-${viewId}`}
              value={fromPick}
              onChange={(e) => setFromPick(e.target.value)}
              className="max-w-[160px] px-2 py-1 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)]"
            >
              <option value="">选择前置节点…</option>
              {nodes.map((n) => (
                <option key={n.id} value={n.id}>
                  {n.title}
                </option>
              ))}
            </select>
            <span className="text-[var(--ink-tertiary)]">→</span>
            <select
              aria-label="后续节点"
              data-testid={`dag-connect-to-${viewId}`}
              value={toPick}
              onChange={(e) => setToPick(e.target.value)}
              className="max-w-[160px] px-2 py-1 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)]"
            >
              <option value="">选择后续节点…</option>
              {nodes
                .filter((n) => n.id !== fromPick)
                .map((n) => (
                  <option key={n.id} value={n.id}>
                    {n.title}
                  </option>
                ))}
            </select>
            <button
              type="button"
              data-testid={`dag-connect-submit-${viewId}`}
              disabled={!fromPick || !toPick || busyKey !== null}
              onClick={() => void handleAddEdge(fromPick, toPick)}
              className="ut-btn-primary px-2.5 py-1 text-xs font-medium disabled:opacity-45"
            >
              建立连线
            </button>
          </div>
        </div>
      ) : null}

      {/* Graceful Cycle-Prevention Notice */}
      {cycleNotice ? (
        <div
          role="alert"
          data-testid={`dag-cycle-notice-${viewId}`}
          className="px-3.5 py-2 border-b border-[var(--status-warn)]/30 bg-[var(--status-pending-bg)] text-xs text-[var(--status-warn)] flex items-center justify-between gap-2"
        >
          <div className="flex items-center gap-1.5 min-w-0">
            <Icon name="alert" size={13} className="shrink-0" />
            <span className="truncate">{cycleNotice}</span>
          </div>
          <button
            type="button"
            aria-label="关闭提示"
            onClick={() => setCycleNotice(null)}
            className="opacity-70 hover:opacity-100 shrink-0"
          >
            <Icon name="close" size={12} />
          </button>
        </div>
      ) : null}

      {/* Scrollable DAG Canvas */}
      <div className="w-full overflow-x-auto bg-[var(--bg-canvas)]/60">
        <div
          className="relative select-none"
          style={{ width: `${layout.width}px`, height: `${layout.height}px` }}
        >
          {/* SVG Layer: Curved Cubic Bezier Dependency Edges + Arrowhead Markers */}
          <svg
            width={layout.width}
            height={layout.height}
            viewBox={`0 0 ${layout.width} ${layout.height}`}
            className="absolute inset-0 overflow-visible"
            aria-label="依赖连线层"
          >
            <defs>
              <marker
                id={`${markerPrefix}-arrow`}
                viewBox="0 0 10 10"
                refX="8"
                refY="5"
                markerWidth="6"
                markerHeight="6"
                orient="auto-start-reverse"
              >
                <path d="M 0 1.5 L 9 5 L 0 8.5 z" fill="var(--border-strong)" />
              </marker>
              <marker
                id={`${markerPrefix}-arrow-critical`}
                viewBox="0 0 10 10"
                refX="8"
                refY="5"
                markerWidth="6.5"
                markerHeight="6.5"
                orient="auto-start-reverse"
              >
                <path d="M 0 1.5 L 9 5 L 0 8.5 z" fill="var(--accent)" />
              </marker>
              <marker
                id={`${markerPrefix}-arrow-remove`}
                viewBox="0 0 10 10"
                refX="8"
                refY="5"
                markerWidth="6.5"
                markerHeight="6.5"
                orient="auto-start-reverse"
              >
                <path d="M 0 1.5 L 9 5 L 0 8.5 z" fill="var(--status-danger)" />
              </marker>
            </defs>

            {layout.edges.map((edge) => {
              const hovered = canRemove && hoveredEdgeKey === edge.key
              const stroke = hovered
                ? 'var(--status-danger)'
                : edge.critical
                  ? 'var(--accent)'
                  : 'var(--border-strong)'
              const marker = hovered
                ? `url(#${markerPrefix}-arrow-remove)`
                : edge.critical
                  ? `url(#${markerPrefix}-arrow-critical)`
                  : `url(#${markerPrefix}-arrow)`
              const fromTitle = nodeById.get(edge.fromId)?.title ?? edge.fromId
              const toTitle = nodeById.get(edge.toId)?.title ?? edge.toId
              return (
                <g
                  key={edge.key}
                  data-testid={`dag-edge-${viewId}-${edge.fromId}-${edge.toId}`}
                  data-critical={edge.critical ? 'true' : 'false'}
                  role={canRemove ? 'button' : undefined}
                  aria-label={canRemove ? `点击移除${edgeNoun}：${fromTitle} → ${toTitle}` : `${fromTitle} → ${toTitle}`}
                  onMouseEnter={canRemove ? () => setHoveredEdgeKey(edge.key) : undefined}
                  onMouseLeave={canRemove ? () => setHoveredEdgeKey((k) => (k === edge.key ? null : k)) : undefined}
                  onClick={canRemove ? () => void handleRemoveEdge(edge.fromId, edge.toId) : undefined}
                  style={{ cursor: canRemove ? 'pointer' : 'default' }}
                >
                  <title>
                    {canRemove
                      ? `点击移除${edgeNoun}：${fromTitle} → ${toTitle}`
                      : `${fromTitle} → ${toTitle}`}
                  </title>
                  {canRemove ? (
                    <path d={edge.path} fill="none" stroke="transparent" strokeWidth={14} />
                  ) : null}
                  <path
                    d={edge.path}
                    fill="none"
                    stroke={stroke}
                    strokeWidth={hovered ? 2.2 : edge.critical ? 2 : 1.5}
                    strokeDasharray={edge.backward ? '4 3' : undefined}
                    markerEnd={marker}
                  />
                </g>
              )
            })}
          </svg>

          {/* Step Column Headers */}
          {layout.columns.map((colIds, colIdx) => {
            const colNodes = colIds
              .map((id) => nodeById.get(id))
              .filter((n): n is PlanDagNode => n !== undefined)
            const x = DAG_METRICS.padLeft + colIdx * (DAG_METRICS.cardWidth + DAG_METRICS.colGap)
            const doneCount = colNodes.filter((n) => n.statusTone === 'ok').length
            const subHint =
              colNodes.length > 0 && doneCount === colNodes.length
                ? `${doneCount}/${colNodes.length} 已完成`
                : colNodes.length > 1
                  ? `${colNodes.length} 项并行`
                  : colIdx > 0
                    ? `接续第 ${colIdx} 步`
                    : ''
            return (
              <div
                key={`step-${colIdx}`}
                data-testid={`dag-step-header-${viewId}-${colIdx}`}
                style={{
                  position: 'absolute',
                  top: `${DAG_METRICS.headerTop}px`,
                  left: `${x}px`,
                  width: `${DAG_METRICS.cardWidth}px`,
                }}
                className="flex items-center justify-between gap-2 text-xs"
              >
                <span className="font-semibold text-[var(--ink-primary)] truncate">
                  {stepTitle ? stepTitle(colIdx, colNodes) : `第 ${colIdx + 1} 步`}
                </span>
                {subHint ? (
                  <span className="text-[11px] text-[var(--ink-tertiary)] ut-num shrink-0">{subHint}</span>
                ) : null}
              </div>
            )
          })}

          {/* Positioned Node Cards (reading live data from nodeById without re-laying out) */}
          {layout.columns.map((colIds) =>
            colIds.map((id) => {
              const node = nodeById.get(id)
              const pos = layout.positions.get(id)
              if (!node || !pos) return null
              const isCritical = layout.criticalNodes.has(id)
              const isSelected = selectedId === id
              const isFromPicked = connectMode && fromPick === id
              const isDragTarget = dragOverId === id

              return (
                <div
                  key={id}
                  data-testid={`dag-node-${viewId}-${id}`}
                  data-step={pos.col}
                  data-critical={isCritical ? 'true' : 'false'}
                  role="button"
                  tabIndex={0}
                  onClick={() => handleCardClick(id)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault()
                      handleCardClick(id)
                    }
                  }}
                  onDragOver={(e) => handleCardDragOver(e, id)}
                  onDragLeave={() => setDragOverId((prev) => (prev === id ? null : prev))}
                  onDrop={(e) => handleCardDrop(e, id)}
                  style={{
                    position: 'absolute',
                    left: `${pos.x}px`,
                    top: `${pos.y}px`,
                    width: `${DAG_METRICS.cardWidth}px`,
                    height: `${DAG_METRICS.cardHeight}px`,
                  }}
                  className={`group rounded-[var(--r-card)] px-3 py-2.5 flex flex-col justify-between text-left transition-colors bg-[var(--bg-surface)] shadow-[var(--shadow-sm)] cursor-pointer ${
                    isDragTarget || isFromPicked
                      ? 'border-2 border-[var(--accent)] bg-[var(--accent-soft)]/50 ring-2 ring-[var(--accent-ring)]'
                      : isSelected
                        ? 'border-2 border-[var(--accent)] ring-1 ring-[var(--accent-ring)]'
                        : isCritical
                          ? 'border-[1.5px] border-[var(--accent)] hover:bg-[var(--bg-surface-hover)]'
                          : 'border border-[var(--border-subtle)] hover:border-[var(--border-strong)] hover:bg-[var(--bg-surface-hover)]'
                  }`}
                >
                  <div className="flex items-start gap-2 min-w-0 pr-2">
                    <span
                      className={`mt-1.5 w-2 h-2 rounded-full shrink-0 ${TONE_DOT[node.statusTone]}`}
                    />
                    <span
                      title={node.title}
                      className="text-[13px] font-medium text-[var(--ink-primary)] leading-snug line-clamp-2 flex-1 min-w-0"
                    >
                      {node.title}
                    </span>
                  </div>

                  <div className="flex items-center justify-between gap-1.5 min-w-0 text-[11px]">
                    <div className="flex items-center gap-1.5 min-w-0 truncate">
                      <span className={`font-medium shrink-0 ${TONE_TEXT[node.statusTone]}`}>
                        {node.status}
                      </span>
                      {node.subtitle ? (
                        <span className="text-[var(--ink-tertiary)] truncate" title={node.subtitle}>
                          · {node.subtitle}
                        </span>
                      ) : null}
                    </div>
                    {node.badge ? (
                      <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] border border-[var(--border-subtle)] font-mono text-[10.5px] text-[var(--ink-secondary)] shrink-0">
                        {node.badge}
                      </span>
                    ) : null}
                  </div>

                  {/* Right-edge connector handle (drag to link prerequisite -> dependent) */}
                  {canConnect ? (
                    <div
                      data-testid={`dag-handle-${viewId}-${id}`}
                      draggable
                      title="拖曳此圆点到另一张卡片可建立连线"
                      onClick={(e) => {
                        e.stopPropagation()
                        setConnectMode(true)
                        setFromPick(id)
                      }}
                      onDragStart={(e) => handleHandleDragStart(e, id)}
                      onDragEnd={() => {
                        setDragFromId(null)
                        setDragOverId(null)
                      }}
                      className="absolute top-0 right-0 bottom-0 w-3.5 flex items-center justify-center cursor-crosshair"
                    >
                      <span className="w-2 h-2 rounded-full border border-[var(--border-strong)] bg-[var(--bg-surface)] group-hover:border-[var(--accent)] group-hover:bg-[var(--accent)] transition-colors" />
                    </div>
                  ) : null}
                </div>
              )
            }),
          )}
        </div>
      </div>

      {/* Bottom Legend Bar */}
      <div className="px-3.5 py-2 border-t border-[var(--border-subtle)] bg-[var(--bg-surface)] flex items-center justify-between gap-3 flex-wrap text-[11.5px] text-[var(--ink-tertiary)]">
        <div className="flex items-center gap-3.5 flex-wrap">
          <span className="inline-flex items-center gap-1.5">
            <span className="w-2 h-2 rounded-full bg-[var(--status-ok)]" />
            <span>已完成 / 待复盘</span>
          </span>
          <span className="inline-flex items-center gap-1.5">
            <span className="w-2 h-2 rounded-full bg-[var(--accent)]" />
            <span>推进 / 执行中</span>
          </span>
          <span className="inline-flex items-center gap-1.5">
            <span className="w-2 h-2 rounded-full bg-[var(--status-warn)]" />
            <span>卡住 / 等你</span>
          </span>
          <span className="inline-flex items-center gap-1.5">
            <span className="inline-block w-4 h-0.5 rounded-full bg-[var(--accent)]" />
            <span>关键路径</span>
          </span>
        </div>
        {canConnect || canRemove ? (
          <span>
            {canConnect ? '拖卡片右缘圆点可连线' : ''}
            {canConnect && canRemove ? ' · ' : ''}
            {canRemove ? '点击连线可移除' : ''}
          </span>
        ) : null}
      </div>
    </div>
  )
}
