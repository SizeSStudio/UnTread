// Pure view-model helpers for Issue #188 (PD-05 Cindy/Orca left-sidebar topology):
// deterministic 3-section partitioning (Core Entry / Topics & Mainlines / Background Tasks),
// zero-duplicate task/thread deduplication, 4-state micro status lights, compact relative time,
// and Inbox-Zero settle persistence. Plain TS so `node --test` verifies everything directly.
import type { FormPayload } from '../../../../protocol/api/config-form.ts'
import type { Approval, Project, Run, Task, Thread } from '../../../../protocol/api/entities.ts'
import { capsuleStage, type CapsuleStage } from './task-capsule.ts'
import type { WaitingItem } from './waiting.ts'

export const DEFAULT_SIDEBAR_WIDTH_PX = 276
export const SIDEBAR_TASKS_COLLAPSED_KEY = 'ut.sidebarTasksCollapsed'
export const SIDEBAR_SPECIALISTS_COLLAPSED_KEY = 'ut.sidebarSpecialistsCollapsed'
export const SIDEBAR_SETTLED_TASKS_KEY = 'ut.sidebarSettledTasks.v1'
export const SIDEBAR_COLLAPSED_PROJECTS_KEY = 'ut.sidebarCollapsedProjects.v1'
const MAX_SETTLED_TASK_IDS = 200
const MAX_COLLAPSED_PROJECT_IDS = 200

export type SpecialistProfile = {
  id: string
  name: string
  description: string
  domain: 'work' | 'personal'
  readonly: boolean
  agent?: string
  tier?: string
  mcp_servers: string[]
  enabled: boolean
}

export type SidebarSpecialistItem = {
  specialist: SpecialistProfile
  /** Latest open direct-chat thread bound to this specialist, if any. */
  thread: SidebarThreadItem | null
  /** All open direct-chat threads bound to this specialist (newest first). */
  threads: SidebarThreadItem[]
  statusLight: SidebarStatusLight
  statusTitle: string | null
  unread: boolean
  activityTs: number
}

/** 4 active micro status lights (running pulse / waiting amber / error red / unread blue) + quiet idle. */
export type SidebarStatusLight = 'running' | 'waiting' | 'error' | 'unread' | 'idle'

export type SidebarChannelKind = 'main' | 'feishu_dm' | 'feishu_wb' | 'feishu' | 'external' | 'topic'

export type SidebarThreadItem = {
  thread: Thread
  displayTitle: string
  channelKind: SidebarChannelKind
  statusLight: SidebarStatusLight
  statusTitle: string | null
  unread: boolean
  activityTs: number
}

export type SidebarTaskItem = {
  /** Canonical task id, guaranteed unique across store.tasks and kind === 'task' threads. */
  id: string
  task: Task | null
  thread: Thread | null
  title: string
  stage: CapsuleStage
  statusLabel: string
  statusLight: SidebarStatusLight
  /** True when done/cancelled or manually settled out of the active worker zone. */
  settled: boolean
  /** True when user explicitly settled a failed/ended task (so it can be restored if needed). */
  manuallySettled: boolean
  /** True when a finished task has unacknowledged output. */
  unread: boolean
  activityTs: number
}

export type SidebarPartitionInput = {
  threads: readonly Thread[]
  tasks?: readonly Task[]
  runs?: readonly Run[]
  pendingApprovals?: readonly Approval[]
  specialists?: readonly SpecialistProfile[]
  readMap?: ReadonlyMap<string, number>
  settledTaskIds?: ReadonlySet<string>
  activeThreadId?: string | null
  activeTaskId?: string | null
  query?: string
}

export type SidebarPartitionResult = {
  /** Section 1a: Pinned master-agent hub (`console:main`), fixed above scrolling. */
  mainThread: SidebarThreadItem | null
  /** Section 1b: Core channels (`feishu:dm:owner`, `feishu:wb:*`, `kind === 'feishu'`, pinned external channels). */
  coreChannels: SidebarThreadItem[]
  /** Section 1.5 (#189): Enabled Specialist Profiles paired with their direct-chat threads. */
  specialistItems: SidebarSpecialistItem[]
  /** Open direct-chat threads whose specialist_id is disabled or no longer in specialists.yaml. */
  orphanSpecialistThreads: SidebarThreadItem[]
  /** Section 2a: Open human <-> main-agent discussion/matter threads (`kind === 'general' | 'matter'`, excluding specialist direct threads). */
  topicThreads: SidebarThreadItem[]
  /** Section 2b: Settled/archived non-task threads (reversible). */
  archivedThreads: SidebarThreadItem[]
  /** Section 3a: Active background worker tasks (waiting_you > running > unsettled failed > queued). */
  activeTasks: SidebarTaskItem[]
  /** Section 3b: Auto-folded completed, cancelled, and settled background tasks. */
  completedTasks: SidebarTaskItem[]
  counts: {
    waitingTasks: number
    runningTasks: number
    errorTasks: number
    unreadCompletedTasks: number
  }
}

export function isMainThread(t: Pick<Thread, 'lane'>): boolean {
  return t.lane === 'console:main'
}

export function isSpecialistThread(t: Pick<Thread, 'specialist_id'>): boolean {
  return typeof t.specialist_id === 'string' && t.specialist_id.trim().length > 0
}

/** Parse enabled specialist profiles safely from `GET /api/v1/config/specialists.yaml/form`. */
export function parseSpecialistsFromForm(
  payload: Pick<FormPayload, 'values'> | null | undefined,
  opts: { includeDisabled?: boolean } = {},
): SpecialistProfile[] {
  const vals = payload?.values
  if (!vals || typeof vals !== 'object' || Array.isArray(vals)) return []
  const rawList = (vals as { specialists?: unknown }).specialists
  if (!Array.isArray(rawList)) return []
  const out: SpecialistProfile[] = []
  const seen = new Set<string>()
  for (const item of rawList) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue
    const rec = item as Record<string, unknown>
    const id = typeof rec.id === 'string' ? rec.id.trim() : ''
    const name = typeof rec.name === 'string' ? rec.name.trim() : ''
    const description = typeof rec.description === 'string' ? rec.description.trim() : ''
    if (!id || !name || seen.has(id.toLowerCase())) continue
    const enabled = rec.enabled !== false
    if (!opts.includeDisabled && !enabled) continue
    seen.add(id.toLowerCase())
    const mcpServers = Array.isArray(rec.mcp_servers)
      ? rec.mcp_servers.filter((x): x is string => typeof x === 'string' && x.trim().length > 0).map((s) => s.trim())
      : []
    out.push({
      id,
      name,
      description,
      domain: rec.domain === 'personal' ? 'personal' : 'work',
      readonly: rec.readonly !== false,
      ...(typeof rec.agent === 'string' && rec.agent.trim() ? { agent: rec.agent.trim() } : {}),
      ...(typeof rec.tier === 'string' && rec.tier.trim() ? { tier: rec.tier.trim() } : {}),
      mcp_servers: mcpServers,
      enabled,
    })
  }
  return out
}

export function isTaskThread(t: Pick<Thread, 'kind' | 'lane' | 'task_id'>): boolean {
  return (
    t.kind === 'task' ||
    t.lane.startsWith('task:') ||
    (typeof t.task_id === 'string' && t.task_id.trim().length > 0)
  )
}

export function extractTaskIdFromThread(t: Pick<Thread, 'id' | 'lane' | 'task_id'>): string {
  if (typeof t.task_id === 'string' && t.task_id.trim().length > 0) return t.task_id.trim()
  if (t.lane.startsWith('task:')) {
    const rest = t.lane.slice(5).trim()
    if (rest.length > 0) return rest
  }
  return t.id
}

export function isCoreChannelThread(t: Pick<Thread, 'kind' | 'lane' | 'task_id' | 'pinned'>): boolean {
  if (isMainThread(t) || isTaskThread(t)) return false
  if (t.kind === 'feishu') return true
  if (t.lane === 'feishu:dm:owner' || t.lane.startsWith('feishu:wb:') || t.lane.startsWith('feishu:')) return true
  if (t.kind !== 'general' && t.kind !== 'matter') return true
  if (t.pinned && !t.lane.startsWith('console:')) return true
  return false
}

export function classifySidebarChannel(t: Pick<Thread, 'kind' | 'lane' | 'task_id' | 'pinned'>): SidebarChannelKind {
  if (isMainThread(t)) return 'main'
  if (t.lane === 'feishu:dm:owner') return 'feishu_dm'
  if (t.lane.startsWith('feishu:wb:')) return 'feishu_wb'
  if (t.kind === 'feishu' || t.lane.startsWith('feishu:')) return 'feishu'
  if (isCoreChannelThread(t)) return 'external'
  return 'topic'
}

export function defaultSidebarThreadTitle(t: Pick<Thread, 'id' | 'lane' | 'kind' | 'title' | 'task_id' | 'pinned'>): string {
  const custom = t.title?.trim()
  if (custom) return custom
  const ch = classifySidebarChannel(t)
  if (ch === 'main') return '主对话'
  if (ch === 'feishu_dm') return '飞书私聊'
  if (ch === 'feishu_wb') return '飞书工作台'
  if (ch === 'feishu') return '飞书渠道'
  return `对话 ${t.id.slice(0, 6)}`
}

/**
 * Format compact relative time for sidebar rows (`刚刚`, `2m`, `1h`, `3d`, `2w`, `3mo`).
 * Returns empty string for missing/invalid timestamps.
 */
export function formatCompactRelativeTime(ts: number | null | undefined, nowMs = Date.now()): string {
  if (ts == null || !Number.isFinite(ts) || ts <= 0) return ''
  const diffSec = Math.max(0, Math.floor((nowMs - ts) / 1000))
  if (diffSec < 60) return '刚刚'
  const diffMin = Math.floor(diffSec / 60)
  if (diffMin < 60) return `${diffMin}m`
  const diffHour = Math.floor(diffMin / 60)
  if (diffHour < 24) return `${diffHour}h`
  const diffDay = Math.floor(diffHour / 24)
  if (diffDay < 14) return `${diffDay}d`
  const diffWeek = Math.floor(diffDay / 7)
  if (diffDay < 60) return `${diffWeek}w`
  const diffMonth = Math.floor(diffDay / 30)
  if (diffDay < 365) return `${diffMonth}mo`
  return `${Math.floor(diffDay / 365)}y`
}

export function statusLightLabel(light: SidebarStatusLight): string | null {
  switch (light) {
    case 'running':
      return '运行中'
    case 'waiting':
      return '等你点头'
    case 'error':
      return '执行出错'
    case 'unread':
      return '有未读消息'
    case 'idle':
    default:
      return null
  }
}

function runActivityTs(r: Run): number {
  return r.ended ?? r.started ?? 0
}

function threadActivityTs(t: Thread): number {
  return t.last_item_at ?? t.created_at ?? 0
}

function taskActivityTs(task: Task | null, thread: Thread | null): number {
  const candidates = [
    task?.ended ?? 0,
    task?.last_output_at ?? 0,
    task?.started ?? 0,
    task?.ts ?? 0,
    thread?.last_item_at ?? 0,
    thread?.created_at ?? 0,
  ]
  return Math.max(0, ...candidates)
}

function computeThreadStatus(
  t: Thread,
  laneRuns: readonly Run[],
  hasPendingApproval: boolean,
  readUpto: number,
  isSelected: boolean,
): { statusLight: SidebarStatusLight; statusTitle: string | null; unread: boolean } {
  const isArchived = t.status === 'archived'
  const lastTs = t.last_item_at ?? 0
  const unread = !isArchived && !isSelected && lastTs > 0 && lastTs > readUpto

  if (isArchived) {
    return { statusLight: 'idle', statusTitle: null, unread: false }
  }
  if (hasPendingApproval) {
    return { statusLight: 'waiting', statusTitle: '等你点头', unread }
  }
  if (laneRuns.some((r) => r.status === 'running')) {
    return { statusLight: 'running', statusTitle: '运行中', unread }
  }
  let latestRun: Run | null = null
  for (const r of laneRuns) {
    if (!latestRun || runActivityTs(r) >= runActivityTs(latestRun)) {
      latestRun = r
    }
  }
  if (latestRun?.status === 'failed') {
    return {
      statusLight: 'error',
      statusTitle: latestRun.error ? `出错：${latestRun.error.slice(0, 80)}` : '上一轮执行出错',
      unread,
    }
  }
  if (unread) {
    return { statusLight: 'unread', statusTitle: '有未读消息', unread: true }
  }
  return { statusLight: 'idle', statusTitle: null, unread: false }
}

function coreChannelRank(t: Thread): number {
  if (t.lane === 'feishu:dm:owner') return 0
  if (t.pinned) return 1
  if (t.lane.startsWith('feishu:wb:')) return 2
  return 3
}

function activeTaskRank(stage: CapsuleStage): number {
  switch (stage) {
    case 'waiting_you':
      return 0
    case 'running':
      return 1
    case 'failed':
      return 2
    case 'queued':
    default:
      return 3
  }
}

/**
 * Deterministic 3-section sidebar partitioning with strict deduplication across threads & tasks:
 * 1. Core Entry (`mainThread` + `coreChannels`): fixed at top, unaffected by topic scrolling/filtering.
 * 2. Topics & Mainlines (`topicThreads` + `archivedThreads`): strictly `general | matter` human discussions.
 * 3. Background Tasks (`activeTasks` + `completedTasks`): unified from `tasks` & `kind === 'task'` threads.
 */
export function partitionSidebarItems(input: SidebarPartitionInput): SidebarPartitionResult {
  const {
    threads,
    tasks = [],
    runs = [],
    pendingApprovals = [],
    specialists = [],
    readMap,
    settledTaskIds,
    activeThreadId = null,
    activeTaskId = null,
    query = '',
  } = input

  const q = query.trim().toLowerCase()

  // Index runs by lane
  const runsByLane = new Map<string, Run[]>()
  for (const r of runs) {
    if (!r.lane) continue
    const list = runsByLane.get(r.lane)
    if (list) list.push(r)
    else runsByLane.set(r.lane, [r])
  }

  // Index pending approvals by lane and task_id
  const pendingApprovalLanes = new Set<string>()
  const pendingApprovalTasks = new Set<string>()
  for (const a of pendingApprovals) {
    if (a.status !== 'pending') continue
    if (a.task_id) {
      pendingApprovalTasks.add(a.task_id)
      pendingApprovalLanes.add(`task:${a.task_id}`)
    }
    if (a.origin_lane) {
      pendingApprovalLanes.add(a.origin_lane)
      if (a.origin_lane.startsWith('task:')) {
        pendingApprovalTasks.add(a.origin_lane.slice(5))
      }
    }
  }

  // Deduplicate threads by id
  const seenThreadIds = new Set<string>()
  let mainThread: SidebarThreadItem | null = null
  const coreChannels: SidebarThreadItem[] = []
  const topicThreads: SidebarThreadItem[] = []
  const archivedThreads: SidebarThreadItem[] = []
  const specialistThreadsBySpec = new Map<string, SidebarThreadItem[]>()
  const taskThreadsById = new Map<string, Thread>()

  const buildThreadItem = (t: Thread): SidebarThreadItem => {
    const channelKind = classifySidebarChannel(t)
    const displayTitle = defaultSidebarThreadTitle(t)
    const laneRuns = runsByLane.get(t.lane) ?? []
    const hasPendingApproval = pendingApprovalLanes.has(t.lane)
    const readUpto = readMap?.get(`thread:${t.id}`) ?? 0
    const isSelected = activeThreadId === t.id
    const { statusLight, statusTitle, unread } = computeThreadStatus(
      t,
      laneRuns,
      hasPendingApproval,
      readUpto,
      isSelected,
    )
    return {
      thread: t,
      displayTitle,
      channelKind,
      statusLight,
      statusTitle,
      unread,
      activityTs: threadActivityTs(t),
    }
  }

  const threadMatchesQuery = (item: SidebarThreadItem): boolean => {
    if (!q) return true
    const t = item.thread
    return (
      item.displayTitle.toLowerCase().includes(q) ||
      (t.title?.toLowerCase().includes(q) ?? false) ||
      t.id.toLowerCase().includes(q) ||
      t.lane.toLowerCase().includes(q)
    )
  }

  for (const t of threads) {
    if (seenThreadIds.has(t.id)) continue
    seenThreadIds.add(t.id)

    if (isMainThread(t)) {
      if (!mainThread) mainThread = buildThreadItem(t)
      continue
    }

    if (isTaskThread(t)) {
      const taskId = extractTaskIdFromThread(t)
      const prev = taskThreadsById.get(taskId)
      if (!prev || threadActivityTs(t) >= threadActivityTs(prev)) {
        taskThreadsById.set(taskId, t)
      }
      continue
    }

    const item = buildThreadItem(t)

    if (t.status === 'archived') {
      if (threadMatchesQuery(item)) archivedThreads.push(item)
      continue
    }

    if (isSpecialistThread(t)) {
      const sid = t.specialist_id!.trim().toLowerCase()
      const bucket = specialistThreadsBySpec.get(sid)
      if (bucket) bucket.push(item)
      else specialistThreadsBySpec.set(sid, [item])
      continue
    }

    if (isCoreChannelThread(t)) {
      coreChannels.push(item)
      continue
    }

    if (threadMatchesQuery(item)) {
      topicThreads.push(item)
    }
  }

  const LIGHT_PRIORITY: Record<SidebarStatusLight, number> = {
    waiting: 4,
    running: 3,
    error: 2,
    unread: 1,
    idle: 0,
  }
  const enabledSpecIds = new Set<string>()
  const specialistItems: SidebarSpecialistItem[] = []
  for (const sp of specialists) {
    if (!sp.enabled) continue
    const sid = sp.id.trim().toLowerCase()
    if (!sid || enabledSpecIds.has(sid)) continue
    enabledSpecIds.add(sid)
    const bound = [...(specialistThreadsBySpec.get(sid) ?? [])].sort((a, b) => {
      if (b.activityTs !== a.activityTs) return b.activityTs - a.activityTs
      return a.thread.id.localeCompare(b.thread.id)
    })
    if (q) {
      const spHit =
        sp.name.toLowerCase().includes(q) ||
        sp.id.toLowerCase().includes(q) ||
        sp.description.toLowerCase().includes(q) ||
        bound.some(threadMatchesQuery)
      if (!spHit) continue
    }
    let topLight: SidebarStatusLight = 'idle'
    let topTitle: string | null = null
    let unread = false
    for (const b of bound) {
      if (b.unread) unread = true
      if (LIGHT_PRIORITY[b.statusLight] > LIGHT_PRIORITY[topLight]) {
        topLight = b.statusLight
        topTitle = b.statusTitle
      }
    }
    const latest = bound[0] ?? null
    specialistItems.push({
      specialist: sp,
      thread: latest,
      threads: bound,
      statusLight: topLight,
      statusTitle: topTitle,
      unread,
      activityTs: latest?.activityTs ?? 0,
    })
  }
  const orphanSpecialistThreads: SidebarThreadItem[] = []
  for (const [sid, list] of specialistThreadsBySpec.entries()) {
    if (enabledSpecIds.has(sid)) continue
    for (const item of list) {
      if (threadMatchesQuery(item)) orphanSpecialistThreads.push(item)
    }
  }
  orphanSpecialistThreads.sort((a, b) => {
    if (b.activityTs !== a.activityTs) return b.activityTs - a.activityTs
    return a.thread.id.localeCompare(b.thread.id)
  })

  coreChannels.sort((a, b) => {
    const ra = coreChannelRank(a.thread)
    const rb = coreChannelRank(b.thread)
    if (ra !== rb) return ra - rb
    if (b.activityTs !== a.activityTs) return b.activityTs - a.activityTs
    return a.thread.id.localeCompare(b.thread.id)
  })

  const sortTopics = (a: SidebarThreadItem, b: SidebarThreadItem) => {
    if (a.thread.pinned !== b.thread.pinned) return a.thread.pinned ? -1 : 1
    if (b.activityTs !== a.activityTs) return b.activityTs - a.activityTs
    return a.thread.id.localeCompare(b.thread.id)
  }
  topicThreads.sort(sortTopics)
  archivedThreads.sort(sortTopics)

  // Deduplicate and merge tasks with kind === 'task' threads by canonical task id
  const taskById = new Map<string, Task>()
  for (const tk of tasks) {
    taskById.set(tk.id, tk)
  }
  const allTaskIds = new Set<string>([...taskById.keys(), ...taskThreadsById.keys()])

  const activeTasks: SidebarTaskItem[] = []
  const completedTasks: SidebarTaskItem[] = []

  for (const taskId of allTaskIds) {
    const task = taskById.get(taskId) ?? null
    const thread = taskThreadsById.get(taskId) ?? null
    const lane = thread?.lane ?? `task:${taskId}`
    const laneRuns = runsByLane.get(lane) ?? []
    const hasPendingApproval = pendingApprovalTasks.has(taskId) || pendingApprovalLanes.has(lane)

    const title = task?.goal?.trim() || thread?.title?.trim() || `任务 ${taskId}`
    if (q) {
      const hit =
        title.toLowerCase().includes(q) ||
        taskId.toLowerCase().includes(q) ||
        (task?.repo?.toLowerCase().includes(q) ?? false) ||
        (task?.agent?.toLowerCase().includes(q) ?? false)
      if (!hit) continue
    }

    const activityTs = taskActivityTs(task, thread)
    const manuallySettled =
      (settledTaskIds?.has(taskId) ?? false) ||
      (thread != null && thread.status === 'archived')

    const isSelected = activeTaskId === taskId || (thread != null && activeThreadId === thread.id)
    const readUpto = Math.max(
      readMap?.get(`task:${taskId}`) ?? 0,
      thread ? (readMap?.get(`thread:${thread.id}`) ?? 0) : 0,
    )

    let stage: CapsuleStage
    let statusLabel: string
    if (task) {
      const info = capsuleStage(task)
      stage = hasPendingApproval && info.stage !== 'done' && info.stage !== 'failed' ? 'waiting_you' : info.stage
      statusLabel = stage === 'waiting_you' ? '等你点头' : info.label
    } else if (thread?.status === 'archived') {
      stage = 'done'
      statusLabel = '已归置'
    } else if (hasPendingApproval) {
      stage = 'waiting_you'
      statusLabel = '等你点头'
    } else if (laneRuns.some((r) => r.status === 'running')) {
      stage = 'running'
      statusLabel = '运行中'
    } else {
      let latestRun: Run | null = null
      for (const r of laneRuns) {
        if (!latestRun || runActivityTs(r) >= runActivityTs(latestRun)) latestRun = r
      }
      if (latestRun?.status === 'failed') {
        stage = 'failed'
        statusLabel = '失败'
      } else {
        stage = 'queued'
        statusLabel = '后台任务'
      }
    }

    const isDoneOrCancelled = stage === 'done'
    const settled = isDoneOrCancelled || (stage === 'failed' && manuallySettled)
    const unread =
      task?.status === 'done' &&
      !manuallySettled &&
      !isSelected &&
      readMap != null &&
      activityTs > 0 &&
      activityTs > readUpto

    let statusLight: SidebarStatusLight
    if (stage === 'waiting_you') {
      statusLight = 'waiting'
    } else if (stage === 'running') {
      statusLight = 'running'
    } else if (stage === 'failed') {
      statusLight = settled ? 'idle' : 'error'
    } else if (unread) {
      statusLight = 'unread'
    } else {
      statusLight = 'idle'
    }

    const item: SidebarTaskItem = {
      id: taskId,
      task,
      thread,
      title,
      stage,
      statusLabel,
      statusLight,
      settled,
      manuallySettled,
      unread,
      activityTs,
    }

    if (settled) completedTasks.push(item)
    else activeTasks.push(item)
  }

  activeTasks.sort((a, b) => {
    const ra = activeTaskRank(a.stage)
    const rb = activeTaskRank(b.stage)
    if (ra !== rb) return ra - rb
    if (b.activityTs !== a.activityTs) return b.activityTs - a.activityTs
    return a.id.localeCompare(b.id)
  })

  completedTasks.sort((a, b) => {
    if (a.unread !== b.unread) return a.unread ? -1 : 1
    if (b.activityTs !== a.activityTs) return b.activityTs - a.activityTs
    return a.id.localeCompare(b.id)
  })

  let waitingTasks = 0
  let runningTasks = 0
  let errorTasks = 0
  for (const t of activeTasks) {
    if (t.stage === 'waiting_you') waitingTasks++
    else if (t.stage === 'running') runningTasks++
    else if (t.stage === 'failed') errorTasks++
  }
  let unreadCompletedTasks = 0
  for (const t of completedTasks) {
    if (t.unread) unreadCompletedTasks++
  }

  return {
    mainThread,
    coreChannels,
    specialistItems,
    orphanSpecialistThreads,
    topicThreads,
    archivedThreads,
    activeTasks,
    completedTasks,
    counts: {
      waitingTasks,
      runningTasks,
      errorTasks,
      unreadCompletedTasks,
    },
  }
}

/** Parse persisted settled task IDs safely from localStorage JSON. */
export function parseSettledTaskIds(raw: string | null | undefined): string[] {
  if (!raw) return []
  try {
    const parsed = JSON.parse(raw) as unknown
    if (!Array.isArray(parsed)) return []
    const out: string[] = []
    const seen = new Set<string>()
    for (const v of parsed) {
      if (typeof v === 'string' && v.trim() && !seen.has(v)) {
        seen.add(v)
        out.push(v)
      }
    }
    return out.slice(-MAX_SETTLED_TASK_IDS)
  } catch {
    return []
  }
}

/** Serialize settled task IDs bounded to the latest entries. */
export function serializeSettledTaskIds(ids: Iterable<string>): string {
  const out: string[] = []
  const seen = new Set<string>()
  for (const id of ids) {
    if (id && !seen.has(id)) {
      seen.add(id)
      out.push(id)
    }
  }
  return JSON.stringify(out.slice(-MAX_SETTLED_TASK_IDS))
}

// ── PD-08 M2 (#308): Orca / T3 Code 3-block Project → Parallel Threads/Agents Sidebar Model ──────────────────

export type SidebarExecutorTone = 'agent' | 'specialist' | 'feishu' | 'main' | 'neutral'

export type SidebarExecutorBadge = {
  label: string
  tone: SidebarExecutorTone
}

export type SidebarEntryItem = {
  /** Globally unique key across the sidebar (`thread:<id>` or `task:<id>`). */
  key: string
  entryKind: 'thread' | 'task'
  /** Canonical id: `thread.id` for discussion/feishu/specialist threads, canonical `task.id` for background tasks. */
  id: string
  thread: Thread | null
  task: Task | null
  /** Resolved active Project id (`null` when ungrouped or referencing a missing/archived project). */
  projectId: string | null
  title: string
  domain: 'work' | 'personal'
  channelKind: SidebarChannelKind | 'task'
  executorBadge: SidebarExecutorBadge | null
  statusLight: SidebarStatusLight
  statusTitle: string | null
  stage: CapsuleStage | null
  statusLabel: string | null
  settled: boolean
  manuallySettled: boolean
  unread: boolean
  pinned: boolean
  activityTs: number
  /** True when the hub allows assigning/moving this item to a Project via PATCH thread/task. */
  canAssignProject: boolean
}

export type SidebarProjectNode = {
  project: Project
  /** Open/active discussion threads + active background agent threads under this Project, side by side. */
  entries: SidebarEntryItem[]
  /** Completed/archived items under this Project (folded by default inside the Project). */
  settledEntries: SidebarEntryItem[]
  counts: {
    waiting: number
    running: number
    error: number
    unread: number
  }
  aggregateLight: SidebarStatusLight
  aggregateLightTitle: string | null
}

export type OrcaSidebarInput = {
  projects: readonly Project[]
  threads: readonly Thread[]
  tasks?: readonly Task[]
  runs?: readonly Run[]
  pendingApprovals?: readonly Approval[]
  specialists?: readonly SpecialistProfile[]
  readMap?: ReadonlyMap<string, number>
  settledTaskIds?: ReadonlySet<string>
  activeThreadId?: string | null
  activeTaskId?: string | null
  query?: string
}

export type OrcaSidebarModel = {
  /** Block 1a: Pinned master-agent hub (`console:main`). */
  mainThread: SidebarThreadItem | null
  /** Block 2: Active user-managed Projects with side-by-side discussion & background Agent threads. */
  projects: SidebarProjectNode[]
  /** Archived Projects (for lightweight reversible restore at bottom of Projects block). */
  archivedProjects: Project[]
  /** Block 3: Uncategorized active threads (temporary chats, Feishu channels, ungrouped background tasks). */
  ungrouped: SidebarEntryItem[]
  /** Completed/settled ungrouped background tasks (folded behind `toggle-completed-tasks`). */
  ungroupedCompletedTasks: SidebarEntryItem[]
  /** Archived ungrouped discussion/channel threads (folded behind `toggle-archived-threads`). */
  ungroupedArchivedThreads: SidebarEntryItem[]
  counts: {
    activeProjects: number
    activeTasks: number
    waitingEntries: number
    runningEntries: number
    errorEntries: number
    unreadCompletedTasks: number
  }
}

const ENTRY_LIGHT_PRIORITY: Record<SidebarStatusLight, number> = {
  waiting: 4,
  running: 3,
  error: 2,
  unread: 1,
  idle: 0,
}

/** Normalize raw executor identifiers (`claude`, `codex`, `agy`, `pi`, `acp:foo`) into compact sidebar badges. */
export function formatExecutorChipLabel(agent: string | null | undefined): string | null {
  const raw = agent?.trim()
  if (!raw) return null
  const lower = raw.toLowerCase()
  if (lower === 'claude' || lower === 'claude-code' || lower === 'claude_code') return 'Claude'
  if (lower === 'codex') return 'Codex'
  if (lower === 'agy' || lower === 'antigravity' || lower === 'agy-acp') return 'Agy'
  if (lower === 'pi') return 'Pi'
  if (lower.startsWith('acp:')) {
    const rest = raw.slice(4).trim()
    return rest ? rest.slice(0, 10) : 'ACP'
  }
  return raw.length > 10 ? `${raw.slice(0, 9)}…` : raw
}

function compactSpecialistLabel(sp: SpecialistProfile | undefined, fallbackId: string): string {
  const name = sp?.name?.trim() || fallbackId.trim()
  return name.length > 5 ? name.slice(0, 4) : name
}

function resolveThreadExecutorBadge(
  t: Thread,
  channelKind: SidebarChannelKind,
  specialistMap: ReadonlyMap<string, SpecialistProfile>,
): SidebarExecutorBadge | null {
  if (isSpecialistThread(t)) {
    const sid = t.specialist_id!.trim().toLowerCase()
    return {
      label: compactSpecialistLabel(specialistMap.get(sid), t.specialist_id!),
      tone: 'specialist',
    }
  }
  if (channelKind === 'feishu_dm' || channelKind === 'feishu_wb' || channelKind === 'feishu') {
    return { label: '飞书', tone: 'feishu' }
  }
  return null
}

function resolveTaskExecutorBadge(
  task: Task | null,
  thread: Thread | null,
  specialistMap: ReadonlyMap<string, SpecialistProfile>,
): SidebarExecutorBadge {
  const exec = formatExecutorChipLabel(task?.agent)
  if (exec) {
    const isCodeExec = exec === 'Claude' || exec === 'Codex'
    return { label: exec, tone: isCodeExec ? 'agent' : 'neutral' }
  }
  const sid = thread?.specialist_id?.trim()
  if (sid) {
    return {
      label: compactSpecialistLabel(specialistMap.get(sid.toLowerCase()), sid),
      tone: 'specialist',
    }
  }
  return { label: 'Agent', tone: 'neutral' }
}

/**
 * Compute compatible active Projects an entry can be moved into, mirroring Hub §读5.1 domain isolation:
 * - `console:main` and `feishu:dm:owner` cannot be moved into a single Project.
 * - Feishu lanes can only bind to `work` Projects (never `personal`).
 * - Console threads must match the Project's domain (`work` ↔ `work`, `personal` ↔ `personal`).
 * - Background tasks initiated from Feishu shared lanes can only bind to `work` Projects.
 */
export function compatibleProjectsForEntry(
  entry: Pick<SidebarEntryItem, 'entryKind' | 'thread' | 'task' | 'domain' | 'canAssignProject'>,
  projects: readonly Project[],
): Project[] {
  if (!entry.canAssignProject) return []
  const active = projects.filter((p) => p.status === 'active')
  if (entry.entryKind === 'task') {
    const origin = entry.task?.origin_lane ?? ''
    const feishuShared = origin.startsWith('feishu:wb:') || origin.startsWith('feishu:group:')
    return active.filter((p) => !(feishuShared && p.domain === 'personal'))
  }
  const lane = entry.thread?.lane ?? ''
  const isFeishu = lane.startsWith('feishu:')
  if (isFeishu) {
    return active.filter((p) => p.domain === 'work')
  }
  return active.filter((p) => p.domain === entry.domain)
}

function sortProjectEntries(a: SidebarEntryItem, b: SidebarEntryItem): number {
  if (a.pinned !== b.pinned) return a.pinned ? -1 : 1
  const pa = ENTRY_LIGHT_PRIORITY[a.statusLight]
  const pb = ENTRY_LIGHT_PRIORITY[b.statusLight]
  // Keep urgent waiting/running/error items near the top while ordering quiet threads by activity
  const urgentA = pa >= 2 ? pa : 0
  const urgentB = pb >= 2 ? pb : 0
  if (urgentA !== urgentB) return urgentB - urgentA
  if (b.activityTs !== a.activityTs) return b.activityTs - a.activityTs
  return a.key.localeCompare(b.key)
}

function sortProjects(a: Project, b: Project): number {
  if (a.sort_order !== b.sort_order) return a.sort_order - b.sort_order
  if (b.updated_at !== a.updated_at) return b.updated_at - a.updated_at
  if (a.created_at !== b.created_at) return a.created_at - b.created_at
  return a.id.localeCompare(b.id)
}

/**
 * Deterministic 3-block Orca / T3 Code sidebar model (PD-08 M2, #308):
 * 1. Pinned (`mainThread` + unified `等你` queue in UI)
 * 2. Projects (`projects`: active user containers with side-by-side discussion & background Agent threads)
 * 3. Ungrouped (`ungrouped`: loose chats, Feishu channels, and uncategorized Agent tasks + folded settled items)
 * Guarantees strict zero-duplicate invariant across every thread id and canonical task id.
 */
export function buildOrcaSidebarModel(input: OrcaSidebarInput): OrcaSidebarModel {
  const {
    projects,
    threads,
    tasks = [],
    runs = [],
    pendingApprovals = [],
    specialists = [],
    readMap,
    settledTaskIds,
    activeThreadId = null,
    activeTaskId = null,
    query = '',
  } = input

  const q = query.trim().toLowerCase()

  // Index specialists by lowercase id
  const specialistMap = new Map<string, SpecialistProfile>()
  for (const sp of specialists) {
    specialistMap.set(sp.id.trim().toLowerCase(), sp)
  }

  // Separate active vs archived projects (deduplicated)
  const seenProjectIds = new Set<string>()
  const activeProjectsList: Project[] = []
  const archivedProjects: Project[] = []
  for (const p of projects) {
    if (!p.id || seenProjectIds.has(p.id)) continue
    seenProjectIds.add(p.id)
    if (p.status === 'archived') archivedProjects.push(p)
    else activeProjectsList.push(p)
  }
  activeProjectsList.sort(sortProjects)
  archivedProjects.sort(sortProjects)
  const activeProjectMap = new Map<string, Project>(activeProjectsList.map((p) => [p.id, p]))

  // Index runs by lane
  const runsByLane = new Map<string, Run[]>()
  for (const r of runs) {
    if (!r.lane) continue
    const list = runsByLane.get(r.lane)
    if (list) list.push(r)
    else runsByLane.set(r.lane, [r])
  }

  // Index pending approvals by lane and task_id
  const pendingApprovalLanes = new Set<string>()
  const pendingApprovalTasks = new Set<string>()
  for (const a of pendingApprovals) {
    if (a.status !== 'pending') continue
    if (a.task_id) {
      pendingApprovalTasks.add(a.task_id)
      pendingApprovalLanes.add(`task:${a.task_id}`)
    }
    if (a.origin_lane) {
      pendingApprovalLanes.add(a.origin_lane)
      if (a.origin_lane.startsWith('task:')) {
        pendingApprovalTasks.add(a.origin_lane.slice(5))
      }
    }
  }

  // Partition threads (deduplicated by id)
  const seenThreadIds = new Set<string>()
  let mainThread: SidebarThreadItem | null = null
  const nonTaskThreads: Thread[] = []
  const taskThreadsById = new Map<string, Thread>()

  for (const t of threads) {
    if (seenThreadIds.has(t.id)) continue
    seenThreadIds.add(t.id)

    if (isMainThread(t)) {
      if (!mainThread) {
        const laneRuns = runsByLane.get(t.lane) ?? []
        const hasPendingApproval = pendingApprovalLanes.has(t.lane)
        const readUpto = readMap?.get(`thread:${t.id}`) ?? 0
        const isSelected = activeThreadId === t.id
        const { statusLight, statusTitle, unread } = computeThreadStatus(
          t,
          laneRuns,
          hasPendingApproval,
          readUpto,
          isSelected,
        )
        mainThread = {
          thread: t,
          displayTitle: defaultSidebarThreadTitle(t),
          channelKind: 'main',
          statusLight,
          statusTitle,
          unread,
          activityTs: threadActivityTs(t),
        }
      }
      continue
    }

    if (isTaskThread(t)) {
      const taskId = extractTaskIdFromThread(t)
      const prev = taskThreadsById.get(taskId)
      if (!prev || threadActivityTs(t) >= threadActivityTs(prev)) {
        taskThreadsById.set(taskId, t)
      }
      continue
    }

    nonTaskThreads.push(t)
  }

  // Build unified entries: non-task threads + deduplicated background tasks
  const allEntries: SidebarEntryItem[] = []

  for (const t of nonTaskThreads) {
    const channelKind = classifySidebarChannel(t)
    const displayTitle = defaultSidebarThreadTitle(t)
    const laneRuns = runsByLane.get(t.lane) ?? []
    const hasPendingApproval = pendingApprovalLanes.has(t.lane)
    const readUpto = readMap?.get(`thread:${t.id}`) ?? 0
    const isSelected = activeThreadId === t.id
    const { statusLight, statusTitle, unread } = computeThreadStatus(
      t,
      laneRuns,
      hasPendingApproval,
      readUpto,
      isSelected,
    )
    const rawProjectId = typeof t.project_id === 'string' && t.project_id.trim() ? t.project_id.trim() : null
    const resolvedProjectId = rawProjectId && activeProjectMap.has(rawProjectId) ? rawProjectId : null
    const canAssignProject = t.lane !== 'console:main' && t.lane !== 'feishu:dm:owner' && t.status !== 'archived'

    allEntries.push({
      key: `thread:${t.id}`,
      entryKind: 'thread',
      id: t.id,
      thread: t,
      task: null,
      projectId: resolvedProjectId,
      title: displayTitle,
      domain: t.domain === 'personal' ? 'personal' : 'work',
      channelKind,
      executorBadge: resolveThreadExecutorBadge(t, channelKind, specialistMap),
      statusLight,
      statusTitle,
      stage: null,
      statusLabel: statusTitle,
      settled: t.status === 'archived',
      manuallySettled: t.status === 'archived',
      unread,
      pinned: t.pinned,
      activityTs: threadActivityTs(t),
      canAssignProject,
    })
  }

  // Merge store.tasks with kind==='task' threads by canonical task id
  const taskById = new Map<string, Task>()
  for (const tk of tasks) {
    taskById.set(tk.id, tk)
  }
  const allTaskIds = new Set<string>([...taskById.keys(), ...taskThreadsById.keys()])

  for (const taskId of allTaskIds) {
    const task = taskById.get(taskId) ?? null
    const thread = taskThreadsById.get(taskId) ?? null
    const lane = thread?.lane ?? `task:${taskId}`
    const laneRuns = runsByLane.get(lane) ?? []
    const hasPendingApproval = pendingApprovalTasks.has(taskId) || pendingApprovalLanes.has(lane)

    const title = task?.goal?.trim() || thread?.title?.trim() || `任务 ${taskId}`
    const activityTs = taskActivityTs(task, thread)
    const manuallySettled =
      (settledTaskIds?.has(taskId) ?? false) ||
      (thread != null && thread.status === 'archived')

    const isSelected = activeTaskId === taskId || (thread != null && activeThreadId === thread.id)
    const readUpto = Math.max(
      readMap?.get(`task:${taskId}`) ?? 0,
      thread ? (readMap?.get(`thread:${thread.id}`) ?? 0) : 0,
    )

    let stage: CapsuleStage
    let statusLabel: string
    if (task) {
      const info = capsuleStage(task)
      stage = hasPendingApproval && info.stage !== 'done' && info.stage !== 'failed' ? 'waiting_you' : info.stage
      statusLabel = stage === 'waiting_you' ? '等你点头' : info.label
    } else if (thread?.status === 'archived') {
      stage = 'done'
      statusLabel = '已归置'
    } else if (hasPendingApproval) {
      stage = 'waiting_you'
      statusLabel = '等你点头'
    } else if (laneRuns.some((r) => r.status === 'running')) {
      stage = 'running'
      statusLabel = '运行中'
    } else {
      let latestRun: Run | null = null
      for (const r of laneRuns) {
        if (!latestRun || runActivityTs(r) >= runActivityTs(latestRun)) latestRun = r
      }
      if (latestRun?.status === 'failed') {
        stage = 'failed'
        statusLabel = '失败'
      } else {
        stage = 'queued'
        statusLabel = '后台任务'
      }
    }

    const isDoneOrCancelled = stage === 'done'
    const settled = isDoneOrCancelled || (stage === 'failed' && manuallySettled)
    const unread =
      task?.status === 'done' &&
      !manuallySettled &&
      !isSelected &&
      readMap != null &&
      activityTs > 0 &&
      activityTs > readUpto

    let statusLight: SidebarStatusLight
    if (stage === 'waiting_you') {
      statusLight = 'waiting'
    } else if (stage === 'running') {
      statusLight = 'running'
    } else if (stage === 'failed') {
      statusLight = settled ? 'idle' : 'error'
    } else if (unread) {
      statusLight = 'unread'
    } else {
      statusLight = 'idle'
    }

    const rawProjectId =
      (typeof thread?.project_id === 'string' && thread.project_id.trim() ? thread.project_id.trim() : null) ??
      (typeof task?.project_id === 'string' && task.project_id.trim() ? task.project_id.trim() : null)
    const resolvedProjectId = rawProjectId && activeProjectMap.has(rawProjectId) ? rawProjectId : null

    allEntries.push({
      key: `task:${taskId}`,
      entryKind: 'task',
      id: taskId,
      thread,
      task,
      projectId: resolvedProjectId,
      title,
      domain: thread?.domain === 'personal' ? 'personal' : 'work',
      channelKind: 'task',
      executorBadge: resolveTaskExecutorBadge(task, thread, specialistMap),
      statusLight,
      statusTitle: statusLabel,
      stage,
      statusLabel,
      settled,
      manuallySettled,
      unread,
      pinned: thread?.pinned ?? false,
      activityTs,
      canAssignProject: task != null || thread != null,
    })
  }

  const entryMatchesQuery = (e: SidebarEntryItem, projectName = ''): boolean => {
    if (!q) return true
    return (
      e.title.toLowerCase().includes(q) ||
      e.id.toLowerCase().includes(q) ||
      (e.executorBadge?.label.toLowerCase().includes(q) ?? false) ||
      (e.task?.agent?.toLowerCase().includes(q) ?? false) ||
      (e.task?.repo?.toLowerCase().includes(q) ?? false) ||
      projectName.toLowerCase().includes(q)
    )
  }

  // Bucket into Projects vs Ungrouped
  const projectActiveMap = new Map<string, SidebarEntryItem[]>()
  const projectSettledMap = new Map<string, SidebarEntryItem[]>()
  for (const p of activeProjectsList) {
    projectActiveMap.set(p.id, [])
    projectSettledMap.set(p.id, [])
  }

  const ungrouped: SidebarEntryItem[] = []
  const ungroupedCompletedTasks: SidebarEntryItem[] = []
  const ungroupedArchivedThreads: SidebarEntryItem[] = []

  let activeTasksCount = 0
  let waitingEntries = 0
  let runningEntries = 0
  let errorEntries = 0
  let unreadCompletedTasks = 0

  for (const entry of allEntries) {
    if (!entry.settled) {
      if (entry.entryKind === 'task') activeTasksCount++
      if (entry.statusLight === 'waiting') waitingEntries++
      else if (entry.statusLight === 'running') runningEntries++
      else if (entry.statusLight === 'error') errorEntries++
    } else if (entry.entryKind === 'task' && entry.unread) {
      unreadCompletedTasks++
    }

    if (entry.projectId && activeProjectMap.has(entry.projectId)) {
      const pName = activeProjectMap.get(entry.projectId)!.name
      if (q && !entryMatchesQuery(entry, pName)) continue
      if (entry.settled) projectSettledMap.get(entry.projectId)!.push(entry)
      else projectActiveMap.get(entry.projectId)!.push(entry)
      continue
    }

    if (q && !entryMatchesQuery(entry, '未归类')) continue
    if (!entry.settled) {
      ungrouped.push(entry)
    } else if (entry.entryKind === 'task') {
      ungroupedCompletedTasks.push(entry)
    } else {
      ungroupedArchivedThreads.push(entry)
    }
  }

  const projectNodes: SidebarProjectNode[] = []
  for (const project of activeProjectsList) {
    const entries = projectActiveMap.get(project.id) ?? []
    const settledEntries = projectSettledMap.get(project.id) ?? []
    const projectNameHit = !q || project.name.toLowerCase().includes(q) || (project.workspace_path?.toLowerCase().includes(q) ?? false)
    if (q && !projectNameHit && entries.length === 0 && settledEntries.length === 0) continue

    entries.sort(sortProjectEntries)
    settledEntries.sort((a, b) => {
      if (a.unread !== b.unread) return a.unread ? -1 : 1
      if (b.activityTs !== a.activityTs) return b.activityTs - a.activityTs
      return a.key.localeCompare(b.key)
    })

    let waiting = 0
    let running = 0
    let error = 0
    let unread = 0
    let aggregateLight: SidebarStatusLight = 'idle'
    let aggregateLightTitle: string | null = null

    for (const item of entries) {
      if (item.statusLight === 'waiting') waiting++
      else if (item.statusLight === 'running') running++
      else if (item.statusLight === 'error') error++
      if (item.unread) unread++
      if (ENTRY_LIGHT_PRIORITY[item.statusLight] > ENTRY_LIGHT_PRIORITY[aggregateLight]) {
        aggregateLight = item.statusLight
        aggregateLightTitle = item.statusTitle
      }
    }
    for (const item of settledEntries) {
      if (item.unread) {
        unread++
        if (ENTRY_LIGHT_PRIORITY.unread > ENTRY_LIGHT_PRIORITY[aggregateLight]) {
          aggregateLight = 'unread'
          aggregateLightTitle = '有已完成任务未读'
        }
      }
    }

    projectNodes.push({
      project,
      entries,
      settledEntries,
      counts: { waiting, running, error, unread },
      aggregateLight,
      aggregateLightTitle,
    })
  }

  ungrouped.sort(sortProjectEntries)
  ungroupedCompletedTasks.sort((a, b) => {
    if (a.unread !== b.unread) return a.unread ? -1 : 1
    if (b.activityTs !== a.activityTs) return b.activityTs - a.activityTs
    return a.key.localeCompare(b.key)
  })
  ungroupedArchivedThreads.sort((a, b) => b.activityTs - a.activityTs || a.key.localeCompare(b.key))

  return {
    mainThread,
    projects: projectNodes,
    archivedProjects,
    ungrouped,
    ungroupedCompletedTasks,
    ungroupedArchivedThreads,
    counts: {
      activeProjects: activeProjectsList.length,
      activeTasks: activeTasksCount,
      waitingEntries,
      runningEntries,
      errorEntries,
      unreadCompletedTasks,
    },
  }
}

export type WaitingItemDestination =
  | { kind: 'task'; taskId: string; threadId: string | null; projectName: string | null; executorLabel: string | null }
  | { kind: 'thread'; threadId: string; projectName: string | null; executorLabel: string | null }
  | { kind: 'matter'; matterId: string; projectName: null; executorLabel: null }
  | { kind: 'approval'; approvalId: string; projectName: string | null; executorLabel: string | null }

/**
 * Resolve the owning Project label and direct jump destination for a unified 「等你」 queue item.
 * Lets clicking any cross-project blocker jump straight into its Project thread or full-canvas Agent thread.
 */
export function resolveWaitingItemTarget(
  item: WaitingItem,
  threads: readonly Thread[],
  tasks: readonly Task[],
  projects: readonly Project[],
): WaitingItemDestination {
  const projectById = new Map(projects.map((p) => [p.id, p]))
  const taskById = new Map(tasks.map((t) => [t.id, t]))
  const threadByLane = new Map(threads.map((t) => [t.lane, t]))
  const threadByTaskId = new Map<string, Thread>()
  for (const t of threads) {
    if (isTaskThread(t)) threadByTaskId.set(extractTaskIdFromThread(t), t)
  }

  const projectNameFor = (pid: string | null | undefined): string | null =>
    pid ? (projectById.get(pid)?.name ?? null) : null

  if (item.kind === 'task') {
    const th = threadByTaskId.get(item.task.id) ?? threadByLane.get(`task:${item.task.id}`) ?? null
    const pid = th?.project_id ?? item.task.project_id ?? null
    return {
      kind: 'task',
      taskId: item.task.id,
      threadId: th?.id ?? null,
      projectName: projectNameFor(pid),
      executorLabel: formatExecutorChipLabel(item.task.agent) ?? 'Agent',
    }
  }

  if (item.kind === 'matter') {
    return {
      kind: 'matter',
      matterId: String(item.matter.id),
      projectName: null,
      executorLabel: null,
    }
  }

  // approval | delivery
  const a = item.approval
  if (a.task_id) {
    const tk = taskById.get(a.task_id)
    const th = threadByTaskId.get(a.task_id) ?? threadByLane.get(`task:${a.task_id}`) ?? null
    const pid = th?.project_id ?? tk?.project_id ?? null
    return {
      kind: 'task',
      taskId: a.task_id,
      threadId: th?.id ?? null,
      projectName: projectNameFor(pid),
      executorLabel: formatExecutorChipLabel(tk?.agent) ?? 'Agent',
    }
  }

  if (a.origin_lane) {
    if (a.origin_lane.startsWith('task:')) {
      const taskId = a.origin_lane.slice(5)
      const tk = taskById.get(taskId)
      const th = threadByTaskId.get(taskId) ?? threadByLane.get(a.origin_lane) ?? null
      const pid = th?.project_id ?? tk?.project_id ?? null
      return {
        kind: 'task',
        taskId,
        threadId: th?.id ?? null,
        projectName: projectNameFor(pid),
        executorLabel: formatExecutorChipLabel(tk?.agent) ?? 'Agent',
      }
    }
    const th = threadByLane.get(a.origin_lane)
    if (th) {
      return {
        kind: 'thread',
        threadId: th.id,
        projectName: th.lane === 'console:main' ? '主对话' : projectNameFor(th.project_id),
        executorLabel: th.kind === 'feishu' ? '飞书' : '主 Agent',
      }
    }
  }

  return {
    kind: 'approval',
    approvalId: a.id,
    projectName: null,
    executorLabel: null,
  }
}

export function parseCollapsedProjectIds(raw: string | null | undefined): string[] {
  if (!raw) return []
  try {
    const parsed = JSON.parse(raw) as unknown
    if (!Array.isArray(parsed)) return []
    const out: string[] = []
    const seen = new Set<string>()
    for (const v of parsed) {
      if (typeof v === 'string' && v.trim() && !seen.has(v)) {
        seen.add(v)
        out.push(v)
      }
    }
    return out.slice(-MAX_COLLAPSED_PROJECT_IDS)
  } catch {
    return []
  }
}

export function serializeCollapsedProjectIds(ids: Iterable<string>): string {
  const out: string[] = []
  const seen = new Set<string>()
  for (const id of ids) {
    if (id && !seen.has(id)) {
      seen.add(id)
      out.push(id)
    }
  }
  return JSON.stringify(out.slice(-MAX_COLLAPSED_PROJECT_IDS))
}
