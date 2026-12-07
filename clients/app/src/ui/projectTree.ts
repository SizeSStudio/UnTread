// Pure view-model & grouping helpers for the PD-08 isomorphic Project -> Thread/Agent drawer (Issue #309).
// React-Native-free so node --test imports and verifies every rule directly.
import type { Approval, Node, Project, Run, Task, Thread } from '../../../../protocol/api/entities.ts'
import type { Read } from '../../../../protocol/api/push.ts'
import { agentProbesOf, agentsOf, isEnded } from '../../../shared/src/task/status.ts'

export const MAIN_LANE = 'console:main'

export type ThreadStatusKind = 'waiting' | 'running' | 'error' | 'unread' | 'idle'
export type ProjectAggregateStatus = 'waiting' | 'running' | 'unread' | null

export interface DrawerThreadItem {
  thread: Thread
  task: Task | null
  projectId: string | null
  title: string
  status: ThreadStatusKind
  executorLabel: string
  isTask: boolean
  isPersonal: boolean
  isFeishu: boolean
  unread: boolean
  waiting: boolean
  running: boolean
  sortTs: number
  timeLabel: string
}

export interface DrawerProjectGroup {
  project: Project
  isPersonal: boolean
  threads: DrawerThreadItem[]
  runningCount: number
  waitingCount: number
  unreadCount: number
  aggregateStatus: ProjectAggregateStatus
}

export interface ProjectTreeModel {
  mainThread: Thread | null
  projects: DrawerProjectGroup[]
  ungrouped: DrawerThreadItem[]
}

export interface ExecutorChoice {
  key: string
  kind: 'main' | 'task'
  label: string
  sublabel: string
  nodeId?: string
  agent?: string
  online: boolean
}

export interface HeaderDisplay {
  projectLabel: string | null
  threadLabel: string
  combinedLabel: string
  isMain: boolean
  isTask: boolean
  isPersonal: boolean
  executorLabel: string | null
}

const KNOWN_AGENT_LABELS: Record<string, string> = {
  claude: 'Claude',
  'claude-code': 'Claude',
  codex: 'Codex',
  agy: 'Agy',
  antigravity: 'Agy',
  pi: 'Pi',
}

const STATUS_PRIORITY: Record<ThreadStatusKind, number> = {
  waiting: 0,
  running: 1,
  error: 2,
  unread: 3,
  idle: 4,
}

export function clipLabel(raw: string, maxChars: number): string {
  const clean = raw.replace(/\s+/g, ' ').trim()
  if (maxChars <= 0 || clean.length <= maxChars) return clean
  if (maxChars === 1) return '…'
  return `${clean.slice(0, maxChars - 1)}…`
}

export function formatAgentLabel(agent: string | null | undefined): string {
  if (!agent) return '后台'
  const raw = agent.trim()
  if (!raw) return '后台'
  const lower = raw.toLowerCase()
  if (KNOWN_AGENT_LABELS[lower]) return KNOWN_AGENT_LABELS[lower]!
  const stripped = lower.startsWith('acp:') ? raw.slice(4).trim() : raw
  if (!stripped) return '后台'
  const mapped = KNOWN_AGENT_LABELS[stripped.toLowerCase()]
  if (mapped) return mapped
  const titled = stripped[0]!.toUpperCase() + stripped.slice(1)
  return clipLabel(titled, 12)
}

export function taskIdOfThread(thread: Pick<Thread, 'kind' | 'task_id' | 'lane'>): string | null {
  if (thread.task_id) return thread.task_id
  if (thread.lane.startsWith('task:')) {
    const id = thread.lane.slice(5).trim()
    return id || null
  }
  return null
}

export function isFeishuThread(thread: Pick<Thread, 'kind' | 'lane'>): boolean {
  return thread.kind === 'feishu' || thread.lane.startsWith('feishu:')
}

export function isTaskThread(thread: Pick<Thread, 'kind' | 'task_id' | 'lane'>, task?: Task | null): boolean {
  return thread.kind === 'task' || task != null || taskIdOfThread(thread) !== null
}

export function formatExecutorLabel(thread: Pick<Thread, 'kind' | 'task_id' | 'lane' | 'specialist_id'>, task?: Task | null): string {
  if (isTaskThread(thread, task)) {
    return formatAgentLabel(task?.agent)
  }
  if (isFeishuThread(thread)) return '飞书'
  if (thread.specialist_id) return clipLabel(thread.specialist_id, 10)
  return '主'
}

export function threadDisplayTitle(thread: Pick<Thread, 'title' | 'kind' | 'lane'>, task?: Task | null): string {
  const title = thread.title?.replace(/\s+/g, ' ').trim()
  if (title) return title
  const goal = task?.goal?.replace(/\s+/g, ' ').trim()
  if (goal) return goal
  if (thread.lane === MAIN_LANE) return '主对话'
  if (isFeishuThread(thread)) return '飞书对话'
  if (thread.kind === 'task') return '后台任务'
  return '未命名线程'
}

export function formatShortTime(ts: number | null | undefined, now: number, waiting: boolean): string {
  if (waiting) return '等你'
  if (!ts || !Number.isFinite(ts) || ts <= 0) return ''
  const diff = Math.max(0, now - ts)
  if (diff < 60_000) return '刚刚'
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)}m`
  if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)}h`
  if (diff < 7 * 86_400_000) return `${Math.floor(diff / 86_400_000)}d`
  const d = new Date(ts)
  return `${d.getMonth() + 1}/${d.getDate()}`
}

export interface BuildProjectTreeInput {
  projects: readonly Project[]
  threads: readonly Thread[]
  tasks: readonly Task[]
  runs: readonly Run[]
  approvals: readonly Approval[]
  reads: readonly Read[]
  now?: number
}

export function buildProjectTree(input: BuildProjectTreeInput): ProjectTreeModel {
  const now = input.now ?? Date.now()
  const tasksById = new Map<string, Task>()
  for (const t of input.tasks) tasksById.set(t.id, t)

  const runningLanes = new Set<string>()
  for (const r of input.runs) {
    if (r.status === 'running' && r.lane) runningLanes.add(r.lane)
  }

  const pendingApprovalLanes = new Set<string>()
  const pendingApprovalTaskIds = new Set<string>()
  for (const a of input.approvals) {
    if (a.status !== 'pending') continue
    if (a.origin_lane) pendingApprovalLanes.add(a.origin_lane)
    if (a.task_id) pendingApprovalTaskIds.add(a.task_id)
  }

  const readUpto = new Map<string, number>()
  for (const rd of input.reads) {
    readUpto.set(rd.ref, rd.upto_ts ?? rd.read_at)
  }

  const activeProjects = input.projects
    .filter((p) => p.status === 'active')
    .sort((a, b) => a.sort_order - b.sort_order || b.updated_at - a.updated_at || a.created_at - b.created_at)

  const activeProjectIds = new Set(activeProjects.map((p) => p.id))
  const groupMap = new Map<string, DrawerProjectGroup>()
  for (const project of activeProjects) {
    groupMap.set(project.id, {
      project,
      isPersonal: project.domain === 'personal',
      threads: [],
      runningCount: 0,
      waitingCount: 0,
      unreadCount: 0,
      aggregateStatus: null,
    })
  }

  let mainThread: Thread | null = null
  const ungrouped: DrawerThreadItem[] = []

  for (const thread of input.threads) {
    if (thread.lane === MAIN_LANE) {
      mainThread = thread
      continue
    }
    if (thread.status !== 'open') continue

    const taskId = taskIdOfThread(thread)
    const task = taskId ? tasksById.get(taskId) ?? null : null
    const rawProjectId = thread.project_id ?? task?.project_id ?? null
    const projectId = rawProjectId && activeProjectIds.has(rawProjectId) ? rawProjectId : null

    const taskWaiting = Boolean(
      task && !isEnded(task) && (
        task.waiting_approval != null
        || task.needs_you === true
        || task.status === 'interrupted'
        || pendingApprovalTaskIds.has(task.id)
      ),
    )
    const waiting = pendingApprovalLanes.has(thread.lane) || taskWaiting

    const taskActive = Boolean(
      task && (task.status === 'running' || task.status === 'waiting' || task.status === 'queued' || task.status === 'waiting_node'),
    )
    const running = !waiting && (runningLanes.has(thread.lane) || taskActive)
    const failed = !waiting && !running && task?.status === 'failed'

    const isTemp = thread.id.startsWith('op:')
    const threadSeen = readUpto.get(`thread:${thread.id}`) ?? 0
    const taskSeen = task ? (readUpto.get(`task:${task.id}`) ?? 0) : 0
    const threadUnread = !isTemp && (thread.last_item_at ?? 0) > threadSeen
    const taskUnread = Boolean(task && isEnded(task) && (task.ended ?? task.ts) > taskSeen)
    const unread = !waiting && !running && (threadUnread || taskUnread)

    const status: ThreadStatusKind = waiting
      ? 'waiting'
      : running
        ? 'running'
        : failed
          ? 'error'
          : unread
            ? 'unread'
            : 'idle'

    const sortTs = Math.max(
      thread.last_item_at ?? 0,
      task?.last_output_at ?? 0,
      task?.ended ?? 0,
      task?.ts ?? 0,
      thread.created_at,
    )

    const group = projectId ? groupMap.get(projectId) : undefined
    const item: DrawerThreadItem = {
      thread,
      task,
      projectId,
      title: threadDisplayTitle(thread, task),
      status,
      executorLabel: formatExecutorLabel(thread, task),
      isTask: isTaskThread(thread, task),
      isPersonal: thread.domain === 'personal' || group?.isPersonal === true,
      isFeishu: isFeishuThread(thread),
      unread,
      waiting,
      running,
      sortTs,
      timeLabel: formatShortTime(sortTs, now, waiting),
    }

    if (group) {
      group.threads.push(item)
      if (waiting) group.waitingCount += 1
      if (running) group.runningCount += 1
      if (unread) group.unreadCount += 1
    } else {
      ungrouped.push(item)
    }
  }

  const sortThreads = (list: DrawerThreadItem[]) => {
    list.sort((a, b) => (
      STATUS_PRIORITY[a.status] - STATUS_PRIORITY[b.status]
      || Number(b.thread.pinned) - Number(a.thread.pinned)
      || b.sortTs - a.sortTs
      || (a.thread.id < b.thread.id ? -1 : a.thread.id > b.thread.id ? 1 : 0)
    ))
  }

  const projects: DrawerProjectGroup[] = []
  for (const group of groupMap.values()) {
    sortThreads(group.threads)
    group.aggregateStatus = group.waitingCount > 0
      ? 'waiting'
      : group.runningCount > 0
        ? 'running'
        : group.unreadCount > 0
          ? 'unread'
          : null
    projects.push(group)
  }
  sortThreads(ungrouped)

  return { mainThread, projects, ungrouped }
}

/**
 * Formats the chat header switcher copy for both main chat and project/task/ungrouped threads.
 * Compact phone headers keep single-line truncation while desktop/wide headers show full context.
 */
export function formatHeaderDisplay(
  activeThread: Thread | null | undefined,
  projects: readonly Project[],
  tasksById: ReadonlyMap<string, Task>,
  fallbackTask?: Task | null,
): HeaderDisplay {
  if (!activeThread && !fallbackTask) {
    return {
      projectLabel: null,
      threadLabel: '主对话',
      combinedLabel: '主对话',
      isMain: true,
      isTask: false,
      isPersonal: false,
      executorLabel: null,
    }
  }

  if (activeThread && activeThread.lane === MAIN_LANE) {
    return {
      projectLabel: null,
      threadLabel: '主对话',
      combinedLabel: '主对话',
      isMain: true,
      isTask: false,
      isPersonal: false,
      executorLabel: null,
    }
  }

  const taskId = activeThread ? taskIdOfThread(activeThread) : fallbackTask?.id ?? null
  const task = (taskId ? tasksById.get(taskId) : null) ?? fallbackTask ?? null
  const rawProjectId = activeThread?.project_id ?? task?.project_id ?? null
  const project = rawProjectId
    ? projects.find((p) => p.id === rawProjectId && p.status === 'active') ?? null
    : null
  const projectLabel = project ? project.name : '未归类'
  const threadLabel = activeThread
    ? threadDisplayTitle(activeThread, task)
    : (task?.goal?.replace(/\s+/g, ' ').trim() || '后台任务')
  const isTask = activeThread ? isTaskThread(activeThread, task) : true
  const isPersonal = activeThread?.domain === 'personal' || project?.domain === 'personal'
  const executorLabel = activeThread
    ? formatExecutorLabel(activeThread, task)
    : formatAgentLabel(task?.agent)

  return {
    projectLabel,
    threadLabel,
    combinedLabel: `${projectLabel} / ${threadLabel}`,
    isMain: false,
    isTask,
    isPersonal,
    executorLabel,
  }
}

/**
 * Projects an uncategorized thread may legally be assigned to without violating §读5.1 domain isolation
 * (mirrors hub/src/api/writes.ts PATCH /api/v1/threads/:id checks).
 */
export function eligibleProjectsForThread(thread: Pick<Thread, 'lane' | 'kind' | 'domain'>, projects: readonly Project[]): Project[] {
  if (thread.lane === MAIN_LANE || thread.lane === 'feishu:dm:owner') return []
  const feishu = isFeishuThread(thread)
  const personal = thread.domain === 'personal'
  return projects
    .filter((p) => {
      if (p.status !== 'active') return false
      if (feishu) return p.domain === 'work'
      if (personal) return p.domain === 'personal'
      return p.domain === 'work'
    })
    .sort((a, b) => a.sort_order - b.sort_order || b.updated_at - a.updated_at || a.created_at - b.created_at)
}

/**
 * Builds the executor picker choices when creating a thread/task inside a Project:
 * always starts with 主 Agent (conversation thread), followed by ready node executors.
 */
export function buildExecutorChoices(nodes: readonly Node[], project?: Project | null): ExecutorChoice[] {
  const choices: ExecutorChoice[] = [
    {
      key: 'main',
      kind: 'main',
      label: '主 Agent',
      sublabel: '共享记忆 · 对话线程',
      online: true,
    },
  ]

  const orderedNodes = [...nodes].sort((a, b) => {
    const aPreferred = project?.node_id === a.id ? 0 : 1
    const bPreferred = project?.node_id === b.id ? 0 : 1
    if (aPreferred !== bPreferred) return aPreferred - bPreferred
    const aOnline = a.status === 'online' ? 0 : 1
    const bOnline = b.status === 'online' ? 0 : 1
    if (aOnline !== bOnline) return aOnline - bOnline
    return a.name.localeCompare(b.name)
  })

  const seen = new Set<string>()
  for (const node of orderedNodes) {
    const probes = agentProbesOf(node).filter((p) => p.available)
    const fallback = probes.length ? probes.map((p) => ({ kind: p.kind, version: p.version })) : agentsOf(node)
    for (const ag of fallback) {
      const key = `task:${node.id}:${ag.kind}`
      if (seen.has(key)) continue
      seen.add(key)
      const online = node.status === 'online'
      choices.push({
        key,
        kind: 'task',
        label: formatAgentLabel(ag.kind),
        sublabel: online ? node.name : `${node.name} · 离线`,
        nodeId: node.id,
        agent: ag.kind,
        online,
      })
    }
  }

  return choices
}

export function defaultExecutorKeyForProject(choices: readonly ExecutorChoice[], project?: Project | null): string {
  if (!project?.default_executor) return 'main'
  const target = project.default_executor.trim().toLowerCase()
  if (!target || target === 'auto' || target === 'main') return 'main'
  const hit = choices.find((c) => c.kind === 'task' && c.online && c.agent?.toLowerCase() === target)
  return hit?.key ?? 'main'
}
