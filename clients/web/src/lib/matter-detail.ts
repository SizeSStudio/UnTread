// Pure view-model helpers for Issue #124 (US-21 single-matter wide canvas & sidebar grouping).
// Kept React/DOM-free so `node --test` verifies grouping, inspector dedup, and reflection formatting directly.
import type { Approval, Matter, Thread } from '../../../../protocol/api/entities.ts'
import type { InspectorSelection, NavTab } from './workbench.ts'

/** Exact localStorage key preserved from commit e8d2014 for smooth superset compatibility. */
export const SIDEBAR_GROUP_BY_MATTER_KEY = 'ut.sidebarGroupByMatter'

export type MatterStatusMeta = {
  label: string
  tone: 'accent' | 'ok' | 'warn' | 'neutral'
}

export const MATTER_STATUS_META: Record<string, MatterStatusMeta> = {
  open: { label: '刚起', tone: 'accent' },
  active: { label: '进行中', tone: 'accent' },
  paused: { label: '先放一放', tone: 'warn' },
  closing: { label: '收尾中', tone: 'accent' },
  reviewed: { label: '已复盘', tone: 'ok' },
  done: { label: '办完', tone: 'ok' },
  dropped: { label: '放下', tone: 'neutral' },
  merged: { label: '已合并', tone: 'neutral' },
}

export function matterStatusMeta(status: string): MatterStatusMeta {
  return MATTER_STATUS_META[status] ?? { label: status, tone: 'neutral' }
}

export function matterDomainLabel(domain: string | null | undefined): string {
  if (domain === 'personal') return '私人'
  if (domain === 'work') return '工作'
  return domain || '工作'
}

/** Map a Matter domain ('work' | 'personal' | null) into NoteReq's allowed enum ('work' | 'mind'). */
export function matterDomainToNoteDomain(domain: string | null | undefined): 'work' | 'mind' {
  return domain === 'work' ? 'work' : 'mind'
}

/**
 * Format the Pin 2 PD-03 dual-dimension reflection ("事 + 心双维度复盘") into a concise plain-text journal note.
 * Accepts either or both cues so a single honest line never feels bureaucratic.
 */
export function formatDualReflectionNote(matterCue: string, mindCue: string): string {
  const m = matterCue.trim()
  const h = mindCue.trim()
  if (m && h) return `事上：${m}\n心上：${h}`
  if (m) return `事上：${m}`
  if (h) return `心上：${h}`
  return ''
}

export type ThreadLikeRecord<T extends Thread = Thread> = { data: T }

export type SidebarMatterGroup<R extends ThreadLikeRecord> = {
  key: string
  matterId: number
  label: string
  domain: 'work' | 'personal'
  items: R[]
  latest: number
}

export type SidebarGroupedThreads<R extends ThreadLikeRecord> = {
  pinned: R[]
  groups: SidebarMatterGroup<R>[]
  ungrouped: R[]
}

/**
 * Group sidebar open threads by mainline/matter (matching e8d2014 grouping semantics).
 * Matters without active threads never produce empty placeholder groups.
 */
export function buildSidebarThreadGroups<R extends ThreadLikeRecord>(
  openThreads: readonly R[],
  matterTitleMap: ReadonlyMap<number, string>,
  matterDomainMap?: ReadonlyMap<number, 'work' | 'personal'>,
): SidebarGroupedThreads<R> {
  const pinned: R[] = []
  const byMatter = new Map<number, R[]>()
  const ungrouped: R[] = []

  for (const rec of openThreads) {
    const t = rec.data
    if (t.pinned || t.lane === 'console:main') {
      pinned.push(rec)
      continue
    }
    const key = t.mainline_id ?? t.matter_id
    if (key != null) {
      const list = byMatter.get(key) ?? []
      list.push(rec)
      byMatter.set(key, list)
    } else {
      ungrouped.push(rec)
    }
  }

  const groups: SidebarMatterGroup<R>[] = Array.from(byMatter.entries())
    .map(([matterId, items]) => {
      const fallbackDomain: 'work' | 'personal' =
        items[0]?.data.domain === 'personal' ? 'personal' : 'work'
      return {
        key: `matter:${matterId}`,
        matterId,
        label: matterTitleMap.get(matterId) ?? `事项 #${matterId}`,
        domain: matterDomainMap?.get(matterId) ?? fallbackDomain,
        items,
        latest: Math.max(...items.map((x) => x.data.last_item_at ?? x.data.created_at)),
      }
    })
    .sort((a, b) => b.latest - a.latest || a.matterId - b.matterId)

  return { pinned, groups, ungrouped }
}

/**
 * Decide whether the right-hand Workbench InspectorPane should be shown.
 * Prevents mounting a second MatterTimeline drawer while the wide-canvas MatterDetailView is active:
 * - In Settings: only open when inspecting an action trace.
 * - In Work wide-canvas matter view: hidden by default (1032px canvas), never shown for `selection.kind === 'matter'`,
 *   slides in only when drilling into a child entity (task/approval/event/trace) or explicitly toggled by the user.
 */
export function shouldShowWorkbenchInspector(args: {
  activeTab: NavTab
  activeMatterId: string | null
  selection: InspectorSelection
  inspectorOpen: boolean
  inspectorManualInMatter?: boolean
}): boolean {
  const { activeTab, activeMatterId, selection, inspectorOpen, inspectorManualInMatter = false } = args
  if (activeTab === 'settings') return selection?.kind === 'trace' && inspectorOpen
  // Full-width 3-pane Knowledge Workbench already hosts KbOriginalViewer on the right; keep shell Inspector tucked unless inspecting an explicit item.
  if (activeTab === 'kb') return selection != null && inspectorOpen
  if (activeTab === 'work' && activeMatterId != null) {
    if (selection?.kind === 'matter') return false
    if (selection != null) return inspectorOpen
    return inspectorManualInMatter && inspectorOpen
  }
  return inspectorOpen
}

/** Collect pending approvals belonging to a matter or any of its direct children, newest first. */
export function selectMatterPendingApprovals(
  approvals: readonly Approval[],
  matterId: number,
  childMatterIds: readonly number[] = [],
): Approval[] {
  const family = new Set<number>([matterId, ...childMatterIds])
  return approvals
    .filter((a) => a.status === 'pending' && a.matter_id != null && family.has(a.matter_id))
    .sort((a, b) => b.ts - a.ts)
}

/** Collect active/related threads for a matter (including children and explicit thread_ids from MatterRes). */
export function selectMatterThreads(
  threads: readonly Thread[],
  matterId: number,
  childMatterIds: readonly number[] = [],
  apiThreadIds: readonly string[] = [],
): Thread[] {
  const family = new Set<number>([matterId, ...childMatterIds])
  const explicitIds = new Set<string>(apiThreadIds)
  return threads
    .filter((t) => {
      if (t.status === 'archived') return false
      if (explicitIds.has(t.id)) return true
      const key = t.mainline_id ?? t.matter_id
      return key != null && family.has(key)
    })
    .sort((a, b) => (b.last_item_at ?? b.created_at) - (a.last_item_at ?? a.created_at))
}

/** Build title & domain lookup maps from a list of Matter entities. */
export function buildMatterLookups(matters: readonly Matter[]): {
  titleMap: Map<number, string>
  domainMap: Map<number, 'work' | 'personal'>
} {
  const titleMap = new Map<number, string>()
  const domainMap = new Map<number, 'work' | 'personal'>()
  for (const m of matters) {
    const id = Number(m.id)
    if (!Number.isFinite(id)) continue
    titleMap.set(id, m.title || `事项 #${id}`)
    domainMap.set(id, m.domain === 'personal' ? 'personal' : 'work')
  }
  return { titleMap, domainMap }
}

// ── Issue #136 (US-27): Restrained Follow-up Posture Grouping & Duration Formatting ────────────────────────────

export type MatterPostureBucket = 'wait_me' | 'wait_them' | 'in_progress' | 'paused' | 'settled'

export type MatterPostureSection = {
  key: MatterPostureBucket
  label: string
  items: Matter[]
}

const POSTURE_ORDER: readonly { key: MatterPostureBucket; label: string }[] = [
  { key: 'wait_me', label: '等你处理' },
  { key: 'wait_them', label: '等对方' },
  { key: 'in_progress', label: '进行中' },
  { key: 'paused', label: '先搁着' },
  { key: 'settled', label: '已收尾 / 已放下' },
]

const SETTLED_STATUSES = new Set(['done', 'reviewed', 'dropped', 'merged'])

/**
 * Group matters into calm posture buckets (等你处理 → 等对方 → 进行中 → 先搁着 → 已收尾 / 已放下).
 * Within each bucket, sort by most recent activity descending. Empty buckets are omitted.
 */
export function groupMattersByPosture(matters: readonly Matter[]): MatterPostureSection[] {
  const buckets = new Map<MatterPostureBucket, Matter[]>([
    ['wait_me', []],
    ['wait_them', []],
    ['in_progress', []],
    ['paused', []],
    ['settled', []],
  ])

  for (const m of matters) {
    if (SETTLED_STATUSES.has(m.status)) {
      buckets.get('settled')!.push(m)
      continue
    }
    if (m.status === 'paused') {
      buckets.get('paused')!.push(m)
      continue
    }
    const waitMe =
      m.waiting_on === 'me' ||
      m.waiting_on === 'both' ||
      (m.waiting_on === undefined && (m.wait_me_count ?? m.open_events ?? 0) > 0)
    if (waitMe) {
      buckets.get('wait_me')!.push(m)
      continue
    }
    const waitThem = m.waiting_on === 'them' || (m.wait_them_count ?? 0) > 0
    if (waitThem) {
      buckets.get('wait_them')!.push(m)
      continue
    }
    buckets.get('in_progress')!.push(m)
  }

  const byRecent = (a: Matter, b: Matter) =>
    (b.last_activity_at ?? b.opened_at ?? 0) - (a.last_activity_at ?? a.opened_at ?? 0)

  const sections: MatterPostureSection[] = []
  for (const spec of POSTURE_ORDER) {
    const items = buckets.get(spec.key)!
    if (!items.length) continue
    sections.push({ key: spec.key, label: spec.label, items: [...items].sort(byRecent) })
  }
  return sections
}

export function formatWaitDuration(since: number | null | undefined, now = Date.now()): string | null {
  if (since == null || !Number.isFinite(since)) return null
  const diff = Math.max(0, now - since)
  const DAY_MS = 86_400_000
  const HOUR_MS = 3_600_000
  if (diff >= DAY_MS) return `已等 ${Math.floor(diff / DAY_MS)} 天`
  if (diff >= HOUR_MS) return `已等 ${Math.floor(diff / HOUR_MS)} 小时`
  return '刚刚'
}

export type MatterFollowupMeta = {
  waitMe: number
  waitThem: number
  waitDurationLabel: string | null
  activityLabel: string
  compactSummary: string
}

export function formatMatterFollowupMeta(m: Matter, now = Date.now()): MatterFollowupMeta {
  const waitMe = m.wait_me_count ?? m.open_events ?? 0
  const waitThem = m.wait_them_count ?? 0
  const waitDurationLabel = formatWaitDuration(m.wait_since, now)

  const activityTs = m.last_activity_at ?? m.opened_at
  let activityLabel = ''
  if (activityTs != null && Number.isFinite(activityTs)) {
    const diff = Math.max(0, now - activityTs)
    const DAY_MS = 86_400_000
    const HOUR_MS = 3_600_000
    if (diff < HOUR_MS) activityLabel = '刚刚动静'
    else if (diff < DAY_MS) activityLabel = `${Math.floor(diff / HOUR_MS)} 小时前动静`
    else activityLabel = `${Math.floor(diff / DAY_MS)} 天前动静`
  }

  const parts: string[] = []
  if (waitMe > 0 && waitThem > 0) {
    parts.push(`等你 ${waitMe}`)
    parts.push(`等对方 ${waitThem}`)
  } else if (waitMe > 0) {
    parts.push(waitDurationLabel && waitDurationLabel !== '刚刚' ? `等你 ${waitMe}（${waitDurationLabel}）` : `等你 ${waitMe}`)
  } else if (waitThem > 0) {
    parts.push(waitDurationLabel && waitDurationLabel !== '刚刚' ? `等对方 ${waitThem}（${waitDurationLabel}）` : `等对方 ${waitThem}`)
  }
  if (activityLabel) parts.push(activityLabel)

  return {
    waitMe,
    waitThem,
    waitDurationLabel,
    activityLabel,
    compactSummary: parts.join(' · '),
  }
}

// ── Issue #160: 主线 as a Project ─────────────────────────────────────────────────────────────────────────────────

const CLOSED_MATTER_STATUSES = new Set(['done', 'reviewed', 'dropped', 'merged'])
const matterTs = (m: Matter) => m.last_activity_at ?? m.opened_at ?? 0

export type MainlineProject = {
  main: Matter
  /** its 子事 in the list, most recent first */
  children: Matter[]
  /** open threads filed under the mainline or any of its 子事 */
  threadCount: number
  /** latest activity across the mainline, its 子事 and their threads */
  latest: number
}

export type MainlineGrouping = {
  projects: MainlineProject[]
  /** 未归类 / 零散事项: mainlines with no 子事, and 子事 whose mainline isn't in the list */
  loose: Matter[]
}

/**
 * Fold matters into Projects for the 办事 view: a mainline (no parent) with 子事 becomes a Project card holding them;
 * everything else is loose (零散事项) and can be moved under a Project. Threads count by `mainline_id ?? matter_id`,
 * the same key the sidebar groups by.
 */
export function groupMattersByMainline(
  matters: readonly Matter[],
  threads: readonly Pick<Thread, 'matter_id' | 'mainline_id' | 'status' | 'last_item_at' | 'created_at'>[] = [],
): MainlineGrouping {
  const byId = new Map<number, Matter>()
  for (const m of matters) byId.set(Number(m.id), m)
  const kids = new Map<number, Matter[]>()
  const loose: Matter[] = []
  for (const m of matters) {
    const p = m.parent_id
    if (p != null && byId.has(p) && byId.get(p)!.parent_id == null) {
      const list = kids.get(p) ?? []
      list.push(m)
      kids.set(p, list)
    }
  }
  for (const m of matters) {
    const id = Number(m.id)
    const p = m.parent_id
    const filed = p != null && byId.has(p) && byId.get(p)!.parent_id == null
    if (!filed && !kids.has(id)) loose.push(m)
  }

  const threadKey = new Map<number, number>()   // matter id → mainline id, for counting threads
  for (const [mainId, list] of kids) {
    threadKey.set(mainId, mainId)
    for (const c of list) threadKey.set(Number(c.id), mainId)
  }
  const counts = new Map<number, { n: number; latest: number }>()
  for (const t of threads) {
    if (t.status === 'archived') continue
    const k = t.mainline_id ?? t.matter_id
    const mainId = k == null ? undefined : threadKey.get(k)
    if (mainId == null) continue
    const c = counts.get(mainId) ?? { n: 0, latest: 0 }
    c.n += 1
    c.latest = Math.max(c.latest, t.last_item_at ?? t.created_at)
    counts.set(mainId, c)
  }

  const byRecent = (a: Matter, b: Matter) => matterTs(b) - matterTs(a) || Number(a.id) - Number(b.id)
  const projects: MainlineProject[] = [...kids.entries()].map(([mainId, list]) => {
    const main = byId.get(mainId)!
    const children = [...list].sort(byRecent)
    const c = counts.get(mainId)
    return {
      main,
      children,
      threadCount: c?.n ?? 0,
      latest: Math.max(matterTs(main), ...children.map(matterTs), c?.latest ?? 0),
    }
  })
  projects.sort((a, b) => b.latest - a.latest || Number(a.main.id) - Number(b.main.id))
  return { projects, loose: [...loose].sort(byRecent) }
}

export type MatterPickOption = { id: number; label: string; child: boolean }
export type MatterPickGroup = { mainId: number; label: string; options: MatterPickOption[] }

/**
 * Options for filing a thread under a matter (chat header): open matters, mainline first then its 子事, one group per
 * mainline. A work thread can't go under a personal matter (the hub refuses: the domain can't widen), so those are left out.
 */
export function buildMatterPickerGroups(matters: readonly Matter[], threadDomain: string): MatterPickGroup[] {
  const open = matters.filter((m) => !CLOSED_MATTER_STATUSES.has(m.status) && (threadDomain === 'personal' || m.domain !== 'personal'))
  const ids = new Set(open.map((m) => Number(m.id)))
  const title = (m: Matter) => m.title || `事项 #${m.id}`
  const groups = new Map<number, MatterPickGroup>()
  const byRecent = (a: Matter, b: Matter) => matterTs(b) - matterTs(a) || Number(a.id) - Number(b.id)
  for (const m of [...open].sort(byRecent)) {
    if (m.parent_id != null && ids.has(m.parent_id)) continue
    groups.set(Number(m.id), { mainId: Number(m.id), label: title(m), options: [{ id: Number(m.id), label: title(m), child: false }] })
  }
  for (const m of [...open].sort(byRecent)) {
    if (m.parent_id == null || !ids.has(m.parent_id)) continue
    groups.get(m.parent_id)?.options.push({ id: Number(m.id), label: title(m), child: true })
  }
  return [...groups.values()]
}

export {
  classifySidebarChannel,
  defaultSidebarThreadTitle,
  extractTaskIdFromThread,
  formatCompactRelativeTime,
  isCoreChannelThread,
  isMainThread,
  isTaskThread,
  parseSettledTaskIds,
  partitionSidebarItems,
  serializeSettledTaskIds,
  SIDEBAR_SETTLED_TASKS_KEY,
  SIDEBAR_TASKS_COLLAPSED_KEY,
  statusLightLabel,
  type SidebarChannelKind,
  type SidebarPartitionInput,
  type SidebarPartitionResult,
  type SidebarStatusLight,
  type SidebarTaskItem,
  type SidebarThreadItem,
} from './sidebar-topology.ts'
