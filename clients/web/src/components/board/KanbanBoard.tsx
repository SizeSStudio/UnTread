// Reusable Eta-inspired Kanban board with collapsible 32px vertical rail columns,
// smooth HTML5 drag-and-drop, optimistic move + auto-revert on refusal, and keyboard/touch quick-move.
import { useCallback, useEffect, useMemo, useRef, useState, type DragEvent, type ReactNode } from 'react'
import { Icon } from '../../lib/icons.tsx'
import { toast } from '../ui.tsx'

export type KanbanTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger'

export type KanbanColumnDef<C extends string = string> = {
  id: C
  label: string
  description?: string
  tone?: KanbanTone
  /** Render as a 32px collapsible vertical rail by default (Eta workspace-board pattern). */
  defaultFolded?: boolean
  emptyHint?: string
}

export type KanbanMoveResult = { ok: true } | { ok: false; error?: string }

export type OptimisticMove<C extends string = string> = {
  target: C
  fromServerCol: C
  settled: boolean
}

export type KanbanBoardProps<T, C extends string = string> = {
  /** Stable board identifier for test hooks and fold-state scoping. */
  boardId: string
  columns: readonly KanbanColumnDef<C>[]
  items: readonly T[]
  getItemId: (item: T) => string
  getColumnId: (item: T) => C
  /** Called when an item moves columns. Return `{ ok: false, error }` or throw to revert + toast. */
  onMoveItem?: (
    item: T,
    targetColumn: C,
    fromColumn: C,
  ) => Promise<KanbanMoveResult | void> | KanbanMoveResult | void
  /** Optional card click handler. */
  onCardClick?: (item: T) => void
  /** Custom card content renderer. */
  renderCard: (item: T, ctx: { columnId: C; moving: boolean }) => ReactNode
  /** Optional localStorage key to remember expanded/folded columns. */
  persistFoldKey?: string
  /** Optional empty hint when the board has zero items. */
  emptyBoardHint?: string
  /** Optional per-item drag/move predicate. */
  canDragItem?: (item: T) => boolean
  /** Expanded column width in px (default 252). */
  columnWidth?: number
  className?: string
}

const DRAG_MIME = 'application/x-ut-kanban-item'

const TONE_DOT: Record<KanbanTone, string> = {
  neutral: 'bg-[var(--ink-tertiary)]',
  accent: 'bg-[var(--accent)]',
  ok: 'bg-[var(--status-ok)]',
  warn: 'bg-[var(--status-warn)]',
  danger: 'bg-[var(--status-danger)]',
}

const TONE_BADGE: Record<KanbanTone, string> = {
  neutral: 'bg-[var(--bg-surface)] text-[var(--ink-tertiary)] border-[var(--border-subtle)]',
  accent: 'bg-[var(--accent-soft)] text-[var(--accent)] border-[var(--accent)]/25',
  ok: 'bg-[var(--status-online-bg)] text-[var(--status-ok)] border-[var(--status-ok)]/25',
  warn: 'bg-[var(--status-pending-bg)] text-[var(--status-warn)] border-[var(--status-warn)]/25',
  danger: 'bg-[var(--status-danger-bg)] text-[var(--status-danger)] border-[var(--status-danger)]/25',
}

// ── Pure board state helpers (exported for unit tests & reuse) ────────────────────────────────────────────────────

export function isColumnFolded<C extends string>(
  col: Pick<KanbanColumnDef<C>, 'id' | 'defaultFolded'>,
  overrides: Readonly<Record<string, boolean>>,
): boolean {
  if (Object.prototype.hasOwnProperty.call(overrides, col.id)) {
    return Boolean(overrides[col.id])
  }
  return Boolean(col.defaultFolded)
}

export function toggleColumnFold<C extends string>(
  col: Pick<KanbanColumnDef<C>, 'id' | 'defaultFolded'>,
  overrides: Readonly<Record<string, boolean>>,
): Record<string, boolean> {
  const nextFolded = !isColumnFolded(col, overrides)
  return { ...overrides, [col.id]: nextFolded }
}

export function resolveEffectiveColumn<C extends string>(
  itemId: string,
  serverCol: C,
  overrides: Readonly<Record<string, OptimisticMove<C>>>,
): C {
  const ov = overrides[itemId]
  return ov ? ov.target : serverCol
}

export function applyOptimisticMove<C extends string>(
  overrides: Readonly<Record<string, OptimisticMove<C>>>,
  itemId: string,
  target: C,
  fromServerCol: C,
): Record<string, OptimisticMove<C>> {
  return {
    ...overrides,
    [itemId]: { target, fromServerCol, settled: false },
  }
}

export function settleOptimisticMove<C extends string>(
  overrides: Readonly<Record<string, OptimisticMove<C>>>,
  itemId: string,
): Record<string, OptimisticMove<C>> {
  const cur = overrides[itemId]
  if (!cur) return { ...overrides }
  return {
    ...overrides,
    [itemId]: { ...cur, settled: true },
  }
}

export function revertOptimisticMove<C extends string>(
  overrides: Readonly<Record<string, OptimisticMove<C>>>,
  itemId: string,
): Record<string, OptimisticMove<C>> {
  if (!Object.prototype.hasOwnProperty.call(overrides, itemId)) return { ...overrides }
  const next = { ...overrides }
  delete next[itemId]
  return next
}

/**
 * Drop settled optimistic overrides once the backing item's server column matches the target
 * (or the item left the list), keeping in-flight or awaiting-refresh overrides intact so cards never flicker.
 */
export function reconcileOptimisticMoves<T, C extends string>(
  overrides: Readonly<Record<string, OptimisticMove<C>>>,
  items: readonly T[],
  getItemId: (item: T) => string,
  getColumnId: (item: T) => C,
): Record<string, OptimisticMove<C>> {
  const keys = Object.keys(overrides)
  if (keys.length === 0) return overrides as Record<string, OptimisticMove<C>>
  const serverById = new Map<string, C>()
  for (const item of items) serverById.set(getItemId(item), getColumnId(item))
  let changed = false
  const next: Record<string, OptimisticMove<C>> = { ...overrides }
  for (const id of keys) {
    const ov = next[id]!
    if (!ov.settled) continue
    const serverCol = serverById.get(id)
    if (serverCol === undefined || serverCol === ov.target || serverCol !== ov.fromServerCol) {
      delete next[id]
      changed = true
    }
  }
  return changed ? next : (overrides as Record<string, OptimisticMove<C>>)
}

export function groupKanbanItems<T, C extends string>(
  columns: readonly KanbanColumnDef<C>[],
  items: readonly T[],
  getItemId: (item: T) => string,
  getColumnId: (item: T) => C,
  overrides: Readonly<Record<string, OptimisticMove<C>>> = {},
): Map<C, T[]> {
  const grouped = new Map<C, T[]>()
  for (const col of columns) grouped.set(col.id, [])
  const fallbackId = columns[0]?.id
  for (const item of items) {
    const id = getItemId(item)
    const serverCol = getColumnId(item)
    const eff = resolveEffectiveColumn(id, serverCol, overrides)
    const bucket = grouped.get(eff) ?? (fallbackId !== undefined ? grouped.get(fallbackId) : undefined)
    if (bucket) bucket.push(item)
  }
  return grouped
}

function readPersistedFold(key?: string): Record<string, boolean> {
  if (!key) return {}
  try {
    const raw = localStorage.getItem(key)
    if (!raw) return {}
    const parsed = JSON.parse(raw) as unknown
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {}
    const out: Record<string, boolean> = {}
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof v === 'boolean') out[k] = v
    }
    return out
  } catch {
    return {}
  }
}

function writePersistedFold(key: string | undefined, value: Record<string, boolean>) {
  if (!key) return
  try {
    localStorage.setItem(key, JSON.stringify(value))
  } catch {
    /* ignore storage quota / private mode */
  }
}

// ── KanbanBoard Component ─────────────────────────────────────────────────────────────────────────────────────────

export function KanbanBoard<T, C extends string = string>({
  boardId,
  columns,
  items,
  getItemId,
  getColumnId,
  onMoveItem,
  onCardClick,
  renderCard,
  persistFoldKey,
  emptyBoardHint = '暂无条目',
  canDragItem,
  columnWidth = 252,
  className = '',
}: KanbanBoardProps<T, C>) {
  const [foldOverrides, setFoldOverrides] = useState<Record<string, boolean>>(() =>
    readPersistedFold(persistFoldKey),
  )
  const [optimisticMoves, setOptimisticMoves] = useState<Record<string, OptimisticMove<C>>>({})
  const [inFlight, setInFlight] = useState<Record<string, boolean>>({})
  const [draggingId, setDraggingId] = useState<string | null>(null)
  const [dropTargetCol, setDropTargetCol] = useState<C | null>(null)

  // Keep a ref to draggingId for browsers where dragover cannot read custom dataTransfer payloads.
  const draggingIdRef = useRef<string | null>(null)

  useEffect(() => {
    setOptimisticMoves((prev) => reconcileOptimisticMoves(prev, items, getItemId, getColumnId))
  }, [items, getItemId, getColumnId])

  const itemById = useMemo(() => {
    const map = new Map<string, T>()
    for (const item of items) map.set(getItemId(item), item)
    return map
  }, [items, getItemId])

  const grouped = useMemo(
    () => groupKanbanItems(columns, items, getItemId, getColumnId, optimisticMoves),
    [columns, items, getItemId, getColumnId, optimisticMoves],
  )

  const handleToggleFold = useCallback(
    (col: KanbanColumnDef<C>) => {
      setFoldOverrides((prev) => {
        const next = toggleColumnFold(col, prev)
        writePersistedFold(persistFoldKey, next)
        return next
      })
    },
    [persistFoldKey],
  )

  const executeMove = useCallback(
    async (item: T, targetColumn: C) => {
      if (!onMoveItem) return
      const itemId = getItemId(item)
      const serverCol = getColumnId(item)
      const currentCol = resolveEffectiveColumn(itemId, serverCol, optimisticMoves)
      if (currentCol === targetColumn) return

      setOptimisticMoves((prev) => applyOptimisticMove(prev, itemId, targetColumn, serverCol))
      setInFlight((prev) => ({ ...prev, [itemId]: true }))
      try {
        const res = await onMoveItem(item, targetColumn, currentCol)
        if (res && res.ok === false) {
          setOptimisticMoves((prev) => revertOptimisticMove(prev, itemId))
          toast.error(res.error || '流转被拒绝，已恢复原列')
          return
        }
        setOptimisticMoves((prev) => settleOptimisticMove(prev, itemId))
      } catch (err) {
        setOptimisticMoves((prev) => revertOptimisticMove(prev, itemId))
        toast.error(err instanceof Error && err.message ? err.message : '流转失败，已恢复原列')
      } finally {
        setInFlight((prev) => {
          const next = { ...prev }
          delete next[itemId]
          return next
        })
      }
    },
    [onMoveItem, getItemId, getColumnId, optimisticMoves],
  )

  const handleDragStart = (e: DragEvent<HTMLDivElement>, item: T) => {
    const id = getItemId(item)
    draggingIdRef.current = id
    setDraggingId(id)
    e.dataTransfer.effectAllowed = 'move'
    e.dataTransfer.setData(DRAG_MIME, id)
    e.dataTransfer.setData('text/plain', id)
  }

  const handleDragEnd = () => {
    draggingIdRef.current = null
    setDraggingId(null)
    setDropTargetCol(null)
  }

  const handleColumnDragOver = (e: DragEvent<HTMLElement>, colId: C) => {
    if (!onMoveItem) return
    e.preventDefault()
    e.dataTransfer.dropEffect = 'move'
    if (dropTargetCol !== colId) setDropTargetCol(colId)
  }

  const handleColumnDragLeave = (e: DragEvent<HTMLElement>, colId: C) => {
    if (e.currentTarget.contains(e.relatedTarget as Node | null)) return
    setDropTargetCol((prev) => (prev === colId ? null : prev))
  }

  const handleColumnDrop = (e: DragEvent<HTMLElement>, colId: C) => {
    e.preventDefault()
    setDropTargetCol(null)
    const droppedId =
      e.dataTransfer.getData(DRAG_MIME) || e.dataTransfer.getData('text/plain') || draggingIdRef.current
    draggingIdRef.current = null
    setDraggingId(null)
    if (!droppedId) return
    const item = itemById.get(droppedId)
    if (!item) return
    if (canDragItem && !canDragItem(item)) return
    void executeMove(item, colId)
  }

  if (items.length === 0) {
    return (
      <div
        data-testid={`kanban-board-${boardId}`}
        className={`ut-card p-8 text-center text-xs text-[var(--ink-tertiary)] ${className}`}
      >
        {emptyBoardHint}
      </div>
    )
  }

  return (
    <div
      data-testid={`kanban-board-${boardId}`}
      className={`w-full min-w-0 overflow-x-auto pb-2 ${className}`}
    >
      <div className="flex items-stretch gap-2.5 w-max min-w-full min-h-[340px]">
        {columns.map((col) => {
          const colItems = grouped.get(col.id) ?? []
          const folded = isColumnFolded(col, foldOverrides)
          const tone: KanbanTone = col.tone ?? 'neutral'
          const isDropActive = dropTargetCol === col.id

          if (folded) {
            return (
              <section
                key={col.id}
                aria-label={`${col.label}（已收起，共 ${colItems.length} 项）`}
                data-testid={`kanban-col-${boardId}-${col.id}`}
                data-folded="true"
                data-drop-active={isDropActive ? 'true' : 'false'}
                onDragOver={(e) => handleColumnDragOver(e, col.id)}
                onDragLeave={(e) => handleColumnDragLeave(e, col.id)}
                onDrop={(e) => handleColumnDrop(e, col.id)}
                className={`w-8 shrink-0 rounded-[var(--r-card)] border transition-colors flex flex-col items-center py-2.5 gap-2.5 select-none ${
                  isDropActive
                    ? 'border-[var(--accent)] bg-[var(--accent-soft)] ring-2 ring-[var(--accent-ring)]'
                    : 'border-[var(--border-subtle)] bg-[var(--bg-subtle)]/80 hover:bg-[var(--bg-surface-hover)] hover:border-[var(--border-strong)]'
                }`}
              >
                <button
                  type="button"
                  data-testid={`kanban-col-toggle-${boardId}-${col.id}`}
                  aria-expanded={false}
                  title={`展开「${col.label}」（${colItems.length}）`}
                  onClick={() => handleToggleFold(col)}
                  className="flex flex-col items-center gap-2.5 w-full h-full focus:outline-none"
                >
                  <span className={`w-2 h-2 rounded-full shrink-0 ${TONE_DOT[tone]}`} />
                  <span
                    style={{ writingMode: 'vertical-rl' }}
                    className="text-xs font-medium tracking-wider text-[var(--ink-secondary)] whitespace-nowrap"
                  >
                    {col.label}
                  </span>
                  <span className="mt-auto px-1 py-0.5 min-w-[20px] text-center rounded-full text-[11px] ut-num border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-[var(--ink-tertiary)]">
                    {colItems.length}
                  </span>
                </button>
              </section>
            )
          }

          return (
            <section
              key={col.id}
              aria-label={col.label}
              data-testid={`kanban-col-${boardId}-${col.id}`}
              data-folded="false"
              data-drop-active={isDropActive ? 'true' : 'false'}
              style={{ width: `${columnWidth}px` }}
              onDragOver={(e) => handleColumnDragOver(e, col.id)}
              onDragLeave={(e) => handleColumnDragLeave(e, col.id)}
              onDrop={(e) => handleColumnDrop(e, col.id)}
              className={`shrink-0 rounded-[var(--r-card)] border transition-colors flex flex-col overflow-hidden ${
                isDropActive
                  ? 'border-[var(--accent)] bg-[var(--accent-soft)]/55 ring-2 ring-[var(--accent-ring)]'
                  : 'border-[var(--border-subtle)] bg-[var(--bg-subtle)]/50'
              }`}
            >
              {/* Column Header */}
              <div className="px-3 py-2.5 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)]/75 flex items-center justify-between gap-1.5 shrink-0">
                <div className="flex items-center gap-1.5 min-w-0">
                  <span className={`w-2 h-2 rounded-full shrink-0 ${TONE_DOT[tone]}`} />
                  <span className="text-xs font-semibold text-[var(--ink-primary)] truncate" title={col.description ?? col.label}>
                    {col.label}
                  </span>
                  <span className={`px-1.5 py-0.5 rounded-full text-[11px] ut-num border shrink-0 leading-none ${TONE_BADGE[tone]}`}>
                    {colItems.length}
                  </span>
                </div>
                <button
                  type="button"
                  data-testid={`kanban-col-toggle-${boardId}-${col.id}`}
                  aria-expanded={true}
                  aria-label={`收起「${col.label}」列`}
                  title={`收起「${col.label}」为 32px 竖条`}
                  onClick={() => handleToggleFold(col)}
                  className="p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors shrink-0"
                >
                  <Icon name="chevron" size={12} className="rotate-180" />
                </button>
              </div>

              {/* Cards Stack */}
              <div className="p-2 flex-1 flex flex-col gap-2 overflow-y-auto max-h-[62vh]">
                {colItems.length === 0 ? (
                  <div
                    className={`rounded-[var(--r-inset)] border border-dashed px-3 py-6 text-center text-xs transition-colors ${
                      isDropActive
                        ? 'border-[var(--accent)] text-[var(--accent)] bg-[var(--accent-soft)]/35'
                        : 'border-[var(--border-subtle)] text-[var(--ink-tertiary)]'
                    }`}
                  >
                    {isDropActive ? `松开移至「${col.label}」` : col.emptyHint || '暂无卡片'}
                  </div>
                ) : (
                  colItems.map((item) => {
                    const id = getItemId(item)
                    const moving = Boolean(inFlight[id])
                    const draggable = Boolean(onMoveItem) && (!canDragItem || canDragItem(item))
                    const isDragging = draggingId === id

                    return (
                      <div
                        key={id}
                        data-testid={`kanban-card-${boardId}-${id}`}
                        data-moving={moving ? 'true' : 'false'}
                        draggable={draggable}
                        onDragStart={draggable ? (e) => handleDragStart(e, item) : undefined}
                        onDragEnd={draggable ? handleDragEnd : undefined}
                        onClick={() => onCardClick?.(item)}
                        onKeyDown={(e) => {
                          if (!onCardClick || e.target !== e.currentTarget) return
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault()
                            onCardClick(item)
                          }
                        }}
                        tabIndex={onCardClick ? 0 : undefined}
                        role={onCardClick ? 'button' : 'group'}
                        className={`group ut-card ut-card-hover p-3 flex flex-col gap-2 text-left relative ${
                          draggable ? 'cursor-grab active:cursor-grabbing' : onCardClick ? 'cursor-pointer' : ''
                        } ${isDragging ? 'opacity-50 scale-[0.98]' : ''} ${
                          moving ? 'border-[var(--accent)]/60 ring-1 ring-[var(--accent-ring)]' : ''
                        }`}
                      >
                        {renderCard(item, { columnId: col.id, moving })}

                        {/* Accessible quick-move selector for keyboard & touch users */}
                        {draggable ? (
                          <div
                            className="pt-1.5 border-t border-[var(--border-subtle)]/70 flex items-center justify-between gap-1.5"
                            onClick={(e) => e.stopPropagation()}
                          >
                            <span className="text-[11px] text-[var(--ink-tertiary)]">
                              {moving ? '同步中…' : '拖曳或流转'}
                            </span>
                            <select
                              aria-label="移动到列"
                              data-testid={`kanban-quick-move-${boardId}-${id}`}
                              value={col.id}
                              disabled={moving}
                              onChange={(e) => {
                                const nextCol = e.target.value as C
                                if (nextCol && nextCol !== col.id) {
                                  void executeMove(item, nextCol)
                                }
                              }}
                              className="max-w-[126px] px-1.5 py-0.5 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/70 hover:border-[var(--border-strong)] focus:border-[var(--accent)] text-[11px] text-[var(--ink-secondary)] cursor-pointer disabled:opacity-50"
                            >
                              {columns.map((opt) => (
                                <option key={opt.id} value={opt.id}>
                                  {opt.id === col.id ? `当前：${opt.label}` : `移至：${opt.label}`}
                                </option>
                              ))}
                            </select>
                          </div>
                        ) : null}
                      </div>
                    )
                  })
                )}
              </div>
            </section>
          )
        })}
      </div>
    </div>
  )
}
