// Pure timeline row grouping & WorkLog summarization (DESIGN §触6.1): folds consecutive tool rows into one
// collapsible summary line while attaching matching live streams cleanly without duplicating them as standalone rows.
import type { Input, Item } from '../../../../protocol/api/entities.ts'
import { friendlyToolName } from '../../../shared/src/chat/tool-names.ts'
import { toolFileRefs, type LocalFileRef } from '../../../shared/src/files/refs.ts'
import type { Live, TimelineRow } from '../../../shared/src/store/store.ts'

export type TimelineSegment =
  | { key: string; kind: 'row'; row: TimelineRow }
  | { key: string; kind: 'worklog'; items: Item[] }
  | { key: string; kind: 'live'; live: Live }

export type GroupedTimeline = {
  segments: TimelineSegment[]
  /** tool item live key (d.live_key ?? d.id) -> active Live stream attached to that tool */
  toolLive: Map<string, Live>
}

export type WorkLogSummary = {
  count: number
  running: boolean
  failed: number
  activeName: string | null
  label: string
}

export function isTaskWakeUp(inp: Pick<Input, 'kind' | 'source'>): boolean {
  return inp.kind === 'task' && inp.source === 'task_done'
}

export function liveKeyOfItem(d: Pick<Item, 'id' | 'live_key'>): string {
  return d.live_key ?? d.id
}

function isToolRow(row: TimelineRow): row is TimelineRow & { entity: 'item' } {
  return row.entity === 'item' && (row.rec.data as Item).kind === 'tool'
}

/**
 * Filter wake-up inputs, group consecutive `tool` items into collapsible WorkLog segments (keyed by their first
 * item's id so expanding stays stable while more steps arrive), and bind matching live tool streams to those items.
 */
export function groupTimelineRows(rows: readonly TimelineRow[], live: readonly Live[]): GroupedTimeline {
  const segments: TimelineSegment[] = []
  const toolItems: Item[] = []
  let pendingTools: Item[] | null = null

  const flushTools = () => {
    if (!pendingTools || pendingTools.length === 0) return
    segments.push({ key: `worklog:${pendingTools[0]!.id}`, kind: 'worklog', items: pendingTools })
    pendingTools = null
  }

  for (const row of rows) {
    if (row.entity === 'input' && isTaskWakeUp(row.rec.data as Input)) continue
    if (isToolRow(row)) {
      const item = row.rec.data as Item
      toolItems.push(item)
      if (!pendingTools) pendingTools = [item]
      else pendingTools.push(item)
      continue
    }
    flushTools()
    segments.push({ key: `${row.entity}:${row.id}`, kind: 'row', row })
  }
  flushTools()

  const toolLive = new Map<string, Live>()
  const matchedLive = new Set<Live>()
  for (const item of toolItems) {
    const key = liveKeyOfItem(item)
    const hit = live.find((l) => l.item === key && (!item.run_id || l.run === item.run_id))
    if (hit) {
      toolLive.set(key, hit)
      matchedLive.add(hit)
    }
  }

  for (const l of live) {
    if (matchedLive.has(l)) continue
    segments.push({ key: `live:${l.run}:${l.item}`, kind: 'live', live: l })
  }

  return { segments, toolLive }
}

/** Single-line header text for a collapsed/expanded WorkLog group. */
export function summarizeWorkLog(items: readonly Item[]): WorkLogSummary {
  const runningItem = [...items].reverse().find((it) => it.status === 'running')
  const running = Boolean(runningItem)
  const failed = items.filter((it) => it.status === 'error').length
  const count = items.length
  const activeName = runningItem ? (friendlyToolName(runningItem.name ?? '') || '执行') : null

  let label: string
  if (running && activeName) {
    label = count > 1 ? `正在执行 ${activeName}（第 ${count} 步）` : `正在执行 ${activeName}…`
  } else {
    label = `处理了 ${count} 步${failed > 0 ? `（${failed} 步出错）` : ''}`
  }

  return { count, running, failed, activeName, label }
}

/** Deduplicated local file refs produced by finished tools in a WorkLog, kept one-tap accessible while collapsed. */
export function worklogFileRefs(items: readonly Item[]): LocalFileRef[] {
  const seen = new Set<string>()
  const out: LocalFileRef[] = []
  for (const d of items) {
    if (d.status === 'running') continue
    const args = (d.body as { args?: unknown } | null)?.args
    for (const ref of toolFileRefs(args)) {
      if (seen.has(ref.path)) continue
      seen.add(ref.path)
      out.push(ref)
    }
  }
  return out
}
