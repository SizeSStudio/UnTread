// Orca / T3 Code inspired 3-block Desktop Sidebar (PD-08 M2, #308):
// 1. Pinned: 主对话 (master-agent hub) + 等你 (unified cross-project waiting queue)
// 2. Projects: collapsible user project folders with side-by-side discussion & background Agent threads
// 3. Ungrouped: temporary chats, Feishu channels, and uncategorized background tasks with 1-click "归入项目"
// Removes the 3 fragmented Eta/technical drawers (War Rooms / Specialists / Background Tasks).
import { Archive } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type { Project, Task } from '../../../../../protocol/api/entities.ts'
import type { LocalHubState, Pairing as BridgePairing } from '../../../../shared/src/bridge.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import type { Rec } from '../../../../shared/src/store/store.ts'
import { FloatingPopover, toast } from '../../components/ui.tsx'
import { actions, store, w5, type useConn, type usePairing } from '../../conn/client.ts'
import { Icon, type IconName } from '../../lib/icons.tsx'
import { MotionIndicator } from '../../lib/motion.ts'
import {
  buildOrcaSidebarModel,
  compatibleProjectsForEntry,
  formatCompactRelativeTime,
  parseCollapsedProjectIds,
  parseSettledTaskIds,
  serializeCollapsedProjectIds,
  serializeSettledTaskIds,
  SIDEBAR_COLLAPSED_PROJECTS_KEY,
  SIDEBAR_SETTLED_TASKS_KEY,
  type SidebarEntryItem,
  type SidebarExecutorBadge,
  type SidebarProjectNode,
  type SidebarStatusLight,
  type SpecialistProfile,
} from '../../lib/sidebar-topology.ts'
import { displayExecutorHost, isLocalOnlyNodes } from '../../lib/task-capsule.ts'
import { useWaitingCount } from '../../lib/waiting.ts'
import {
  dispatchWorkTab,
  type NavTab,
} from '../../lib/workbench.ts'
import { useList } from '../../store/hooks.ts'
import { resolveSidebarVisibility, type WorkbenchMode } from './companion-mode.ts'
import type { ConnStatusMeta } from './WorkbenchTitlebar.tsx'

export const NAV_ITEMS: { id: NavTab; label: string; icon: IconName; shortcut: string }[] = [
  { id: 'chat', label: '对话', icon: 'chat', shortcut: '⌘1' },
  { id: 'work', label: '办事', icon: 'work', shortcut: '⌘2' },
  { id: 'reflect', label: '回看', icon: 'reflect', shortcut: '⌘3' },
  { id: 'self', label: '自己', icon: 'self', shortcut: '⌘4' },
  { id: 'kb', label: '知识', icon: 'book', shortcut: '⌘5' },
]

function readInitialSettledTaskIds(): Set<string> {
  if (typeof localStorage === 'undefined') return new Set()
  try {
    return new Set(parseSettledTaskIds(localStorage.getItem(SIDEBAR_SETTLED_TASKS_KEY)))
  } catch {
    return new Set()
  }
}

function readInitialCollapsedProjectIds(): Set<string> {
  if (typeof localStorage === 'undefined') return new Set()
  try {
    return new Set(parseCollapsedProjectIds(localStorage.getItem(SIDEBAR_COLLAPSED_PROJECTS_KEY)))
  } catch {
    return new Set()
  }
}

/** 4-state micro status light: running (emerald pulse) / waiting (amber) / error (red) / unread (blue). */
function StatusLightDot({
  light,
  title,
  testId,
  unreadTestId,
  showIdleDot = false,
}: {
  light: SidebarStatusLight
  title: string | null
  testId: string
  unreadTestId?: string
  showIdleDot?: boolean
}) {
  if (light === 'idle' && !showIdleDot) return null
  const cls =
    light === 'running'
      ? 'ut-status-pulse bg-[var(--status-ok)] text-[var(--status-ok)]'
      : light === 'waiting'
        ? 'bg-[var(--status-warn)] ring-2 ring-[var(--status-warn)]/25'
        : light === 'error'
          ? 'bg-[var(--status-danger)] ring-2 ring-[var(--status-danger)]/20'
          : light === 'unread'
            ? 'bg-[var(--accent)]'
            : 'bg-[var(--border-strong)]'
  return (
    <span
      data-testid={testId}
      data-status={light}
      title={title ?? undefined}
      aria-label={title ?? undefined}
      className="relative inline-flex items-center justify-center w-2.5 h-2.5 shrink-0"
    >
      <span
        data-testid={unreadTestId}
        className={`inline-block w-[7px] h-[7px] rounded-full ${cls}`}
      />
    </span>
  )
}

function ExecutorChip({ badge }: { badge: SidebarExecutorBadge }) {
  const toneCls =
    badge.tone === 'agent'
      ? 'bg-[var(--accent-soft)] text-[var(--accent)] font-mono'
      : badge.tone === 'specialist'
        ? 'bg-[var(--accent-soft)]/70 text-[var(--accent)]'
        : 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)]'
  return (
    <span className={`px-1.5 py-[1px] rounded-[4px] text-[10.5px] font-medium leading-tight shrink-0 ${toneCls}`}>
      {badge.label}
    </span>
  )
}

/** Floating popover to assign or move any thread/task into a compatible Project (or uncategorized). */
function AssignProjectButton({
  entry,
  projects,
  onNewProjectForEntry,
}: {
  entry: SidebarEntryItem
  projects: readonly Project[]
  onNewProjectForEntry: () => void
}) {
  const [open, setOpen] = useState(false)
  const [busy, setBusy] = useState(false)
  const compatible = useMemo(() => compatibleProjectsForEntry(entry, projects), [entry, projects])

  const move = async (targetProjectId: string | null) => {
    if (busy || targetProjectId === entry.projectId) {
      setOpen(false)
      return
    }
    setBusy(true)
    try {
      if (entry.entryKind === 'task' && entry.task) {
        const res = await w5.patchTask(entry.task.id, { project_id: targetProjectId })
        if (!res.ok) {
          toast.error(res.error || '归入项目失败')
          return
        }
        const updated = (res.body as { task?: Task } | null)?.task
        if (updated) store.current('task', updated, res.seq)
        if (entry.thread) {
          store.current('thread', { ...entry.thread, project_id: targetProjectId }, res.seq)
        }
      } else if (entry.thread) {
        const res = await actions.patchThread(entry.thread.id, { project_id: targetProjectId })
        if (!res.ok) {
          toast.error(res.error || '归入项目失败')
          return
        }
      }
      const targetName = targetProjectId ? projects.find((p) => p.id === targetProjectId)?.name : null
      toast.message(targetName ? `已归入「${targetName}」` : '已移回未归类')
      setOpen(false)
    } finally {
      setBusy(false)
    }
  }

  return (
    <FloatingPopover
      open={open}
      onOpenChange={(next) => setOpen(next)}
      side="right"
      align="start"
      sideOffset={10}
      ariaLabel="归入项目"
      testId={`assign-project-popover-${entry.id}`}
      className="w-48 py-1 text-xs"
      trigger={
        <button
          type="button"
          data-testid={`assign-project-${entry.id}`}
          title={entry.projectId ? '更换所属项目' : '归入项目'}
          aria-label={`将 ${entry.title} 归入项目`}
          onClick={(e) => {
            e.stopPropagation()
            setOpen((v) => !v)
          }}
          className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--accent)] hover:bg-[var(--accent-soft)] transition-colors"
        >
          <Icon name="folderInput" size={11} />
        </button>
      }
    >
      <div
        onClick={(e) => e.stopPropagation()}
        className="flex flex-col"
      >
        <div className="px-2.5 py-1 text-[11px] font-medium text-[var(--ink-tertiary)] border-b border-[var(--border-subtle)]">
          归入项目
        </div>
        <div className="max-h-52 overflow-y-auto py-0.5">
          {compatible.length === 0 ? (
            <div className="px-2.5 py-2 text-xs text-[var(--ink-tertiary)]">
              暂无匹配{entry.domain === 'personal' ? '私人域' : '工作域'}项目
            </div>
          ) : (
            compatible.map((p) => {
              const isCur = p.id === entry.projectId
              return (
                <button
                  key={p.id}
                  type="button"
                  data-testid={`assign-project-option-${entry.id}-${p.id}`}
                  disabled={busy}
                  onClick={() => void move(p.id)}
                  className={`w-full px-2.5 py-1.5 text-left flex items-center gap-2 transition-colors ${
                    isCur
                      ? 'bg-[var(--accent-soft)] text-[var(--accent)] font-medium'
                      : 'text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)]'
                  }`}
                >
                  <Icon name={p.domain === 'personal' ? 'shield' : 'folder'} size={12} className="shrink-0 opacity-80" />
                  <span className="flex-1 min-w-0 truncate">{p.name}</span>
                  {isCur ? <Icon name="check" size={11} className="shrink-0" /> : null}
                </button>
              )
            })
          )}
          {entry.projectId ? (
            <button
              type="button"
              data-testid={`assign-project-unassign-${entry.id}`}
              disabled={busy}
              onClick={() => void move(null)}
              className="w-full px-2.5 py-1.5 text-left flex items-center gap-2 text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] border-t border-[var(--border-subtle)]/70 mt-0.5"
            >
              <Icon name="inbox" size={12} className="shrink-0 opacity-75" />
              <span className="truncate">移回未归类</span>
            </button>
          ) : null}
        </div>
        <button
          type="button"
          onClick={() => {
            setOpen(false)
            onNewProjectForEntry()
          }}
          className="w-full px-2.5 py-1.5 text-left flex items-center gap-1.5 text-[var(--accent)] hover:bg-[var(--accent-soft)] border-t border-[var(--border-subtle)]"
        >
          <Icon name="folderPlus" size={12} className="shrink-0" />
          <span>新建项目…</span>
        </button>
      </div>
    </FloatingPopover>
  )
}

/** Floating popover for project actions: edit / archive. */
function ProjectActionsMenu({
  project,
  onEdit,
  onArchive,
}: {
  project: Project
  onEdit: () => void
  onArchive: () => void
}) {
  const [open, setOpen] = useState(false)
  return (
    <FloatingPopover
      open={open}
      onOpenChange={setOpen}
      side="right"
      align="start"
      sideOffset={6}
      ariaLabel={`项目 ${project.name} 操作`}
      testId={`project-menu-popover-${project.id}`}
      className="w-36 py-1 text-xs"
      trigger={
        <button
          type="button"
          data-testid={`project-menu-${project.id}`}
          title="项目设置与归档"
          aria-label={`管理项目 ${project.name}`}
          onClick={(e) => {
            e.stopPropagation()
            setOpen((v) => !v)
          }}
          className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-surface)] transition-colors"
        >
          <Icon name="more" size={12} />
        </button>
      }
    >
      <div onClick={(e) => e.stopPropagation()} className="flex flex-col">
        <button
          type="button"
          data-testid={`project-edit-${project.id}`}
          onClick={() => {
            setOpen(false)
            onEdit()
          }}
          className="w-full px-3 py-1.5 text-left flex items-center gap-2 text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)]"
        >
          <Icon name="edit" size={12} className="text-[var(--ink-tertiary)]" />
          <span>编辑项目…</span>
        </button>
        <button
          type="button"
          data-testid={`project-archive-action-${project.id}`}
          onClick={() => {
            setOpen(false)
            onArchive()
          }}
          className="w-full px-3 py-1.5 text-left flex items-center gap-2 text-[var(--ink-secondary)] hover:text-[var(--status-warn)] hover:bg-[var(--status-pending-bg)]"
        >
          <Icon name="archive" size={12} />
          <span>归档项目</span>
        </button>
      </div>
    </FloatingPopover>
  )
}

export function WorkbenchSidebar({
  activeTab,
  onNavigate,
  chatCanvasMode = 'thread',
  onOpenWaiting,
  activeThreadId,
  activeTaskId = null,
  onSelectThread,
  onOpenTaskThread,
  onNewThread,
  onCreateProject,
  onEditProject,
  onNewProjectThread,
  specialists = [],
  allThreads,
  pairing,
  pairMeta,
  localStatus,
  connState,
  connMeta,
  cmdOpen,
  onOpenCommandPalette,
  onDismissPeek,
  workbenchMode = 'pro',
  onToggleWorkbenchMode,
}: {
  activeTab: NavTab
  onNavigate: (tab: NavTab) => void
  chatCanvasMode?: 'thread' | 'waiting'
  onOpenWaiting: () => void
  activeThreadId: string | null
  activeTaskId?: string | null
  onSelectThread: (id: string) => void
  onOpenTaskThread: (taskId: string, threadId: string | null) => void
  onNewThread: (opts?: 'work' | 'personal' | { domain?: 'work' | 'personal'; matterId?: number; projectId?: string }) => void
  onCreateProject: () => void
  onEditProject: (project: Project) => void
  onNewProjectThread: (project: Project) => void
  specialists?: SpecialistProfile[]
  allThreads: Rec<'thread'>[]
  pairing: ReturnType<typeof usePairing>
  pairMeta: BridgePairing | null
  localStatus: LocalHubState | null
  connState: ReturnType<typeof useConn>
  connMeta: ConnStatusMeta
  cmdOpen: boolean
  onOpenCommandPalette: () => void
  onDismissPeek: () => void
  workbenchMode?: WorkbenchMode
  onToggleWorkbenchMode?: () => void
}) {
  const [threadQuery, setThreadQuery] = useState('')
  const [collapsedProjects, setCollapsedProjects] = useState<Set<string>>(readInitialCollapsedProjectIds)
  const [expandedProjectSettled, setExpandedProjectSettled] = useState<Record<string, boolean>>({})
  const [showArchivedProjects, setShowArchivedProjects] = useState(false)
  const [showCompletedTasks, setShowCompletedTasks] = useState(false)
  const [showArchived, setShowArchived] = useState(false)
  const [newMenuOpen, setNewMenuOpen] = useState(false)
  const [renamingId, setRenamingId] = useState<string | null>(null)
  const [renameDraft, setRenameDraft] = useState('')
  const [settledTaskIds, setSettledTaskIds] = useState<Set<string>>(readInitialSettledTaskIds)
  const [settleStorageWarning, setSettleStorageWarning] = useState<string | null>(null)
  const [nowMs, setNowMs] = useState(() => Date.now())
  const newMenuRef = useRef<HTMLDivElement>(null)

  const projects = useList(store, 'project')
  const reads = useList(store, 'read')
  const nodes = useList(store, 'node')
  const tasks = useList(store, 'task')
  const runs = useList(store, 'run')
  const pendingApprovals = useList(store, 'approval', (r) => r.data.status === 'pending')
  // Unified 「等你」 count: identical across pinned 等你, 办事 badge, titlebar & Electron Dock.
  const waitingCount = useWaitingCount(store)

  const projectList = useMemo(() => projects.map((p) => p.data), [projects])
  const onlineNodesCount = useMemo(() => nodes.filter((n) => n.data.status === 'online').length, [nodes])
  const localOnly = useMemo(() => isLocalOnlyNodes(nodes.map((n) => n.data)), [nodes])
  const nodeNameMap = useMemo(() => new Map(nodes.map((n) => [n.data.id, n.data.name])), [nodes])

  useEffect(() => {
    const id = window.setInterval(() => setNowMs(Date.now()), 30_000)
    return () => window.clearInterval(id)
  }, [])

  const readMap = useMemo(() => {
    const m = new Map<string, number>()
    for (const r of reads) {
      if (r.data.upto_ts != null) m.set(r.data.ref, r.data.upto_ts)
    }
    return m
  }, [reads])

  const model = useMemo(
    () =>
      buildOrcaSidebarModel({
        projects: projectList,
        threads: allThreads.map((r) => r.data),
        tasks: tasks.map((r) => r.data),
        runs: runs.map((r) => r.data),
        pendingApprovals: pendingApprovals.map((r) => r.data),
        specialists,
        readMap,
        settledTaskIds,
        activeThreadId: activeTab === 'chat' && chatCanvasMode === 'thread' ? activeThreadId : null,
        activeTaskId: activeTab === 'chat' && chatCanvasMode === 'thread' ? activeTaskId : null,
        query: threadQuery,
      }),
    [
      projectList,
      allThreads,
      tasks,
      runs,
      pendingApprovals,
      specialists,
      readMap,
      settledTaskIds,
      activeTab,
      chatCanvasMode,
      activeThreadId,
      activeTaskId,
      threadQuery,
    ],
  )

  const toggleProjectCollapsed = useCallback((projectId: string) => {
    setCollapsedProjects((prev) => {
      const next = new Set(prev)
      if (next.has(projectId)) next.delete(projectId)
      else next.add(projectId)
      try {
        localStorage.setItem(SIDEBAR_COLLAPSED_PROJECTS_KEY, serializeCollapsedProjectIds(next))
      } catch {
        /* ignore */
      }
      return next
    })
  }, [])

  const persistSettledTaskIds = useCallback((next: Set<string>) => {
    setSettledTaskIds(next)
    try {
      localStorage.setItem(SIDEBAR_SETTLED_TASKS_KEY, serializeSettledTaskIds(next))
      setSettleStorageWarning(null)
    } catch {
      setSettleStorageWarning('本地归置记录未能保存到磁盘，重启后可能重新显示')
    }
  }, [])

  const handleSettleEntry = useCallback(
    (entry: SidebarEntryItem) => {
      if (entry.entryKind === 'task') {
        const next = new Set(settledTaskIds)
        next.add(entry.id)
        persistSettledTaskIds(next)
        if (entry.task && entry.activityTs > 0) void actions.markRead('task', entry.task.id, entry.activityTs)
        if (entry.thread) {
          if (entry.activityTs > 0) void actions.markRead('thread', entry.thread.id, entry.activityTs)
          if (entry.thread.status !== 'archived') {
            void actions.patchThread(entry.thread.id, { status: 'archived' })
          }
        }
        return
      }
      if (entry.thread) {
        void actions.patchThread(entry.thread.id, { status: 'archived' })
      }
    },
    [settledTaskIds, persistSettledTaskIds],
  )

  const handleUnsettleEntry = useCallback(
    (entry: SidebarEntryItem) => {
      if (entry.entryKind === 'task') {
        const next = new Set(settledTaskIds)
        next.delete(entry.id)
        persistSettledTaskIds(next)
        if (entry.thread && entry.thread.status === 'archived') {
          void actions.patchThread(entry.thread.id, { status: 'open' })
        }
        return
      }
      if (entry.thread) {
        void actions.patchThread(entry.thread.id, { status: 'open' })
      }
    },
    [settledTaskIds, persistSettledTaskIds],
  )

  const handleOpenEntry = useCallback(
    (entry: SidebarEntryItem) => {
      if (entry.entryKind === 'task') {
        if (entry.activityTs > 0) {
          if (entry.task) void actions.markRead('task', entry.task.id, entry.activityTs)
          if (entry.thread) void actions.markRead('thread', entry.thread.id, entry.activityTs)
        }
        onOpenTaskThread(entry.id, entry.thread?.id ?? null)
        onDismissPeek()
        return
      }
      if (entry.thread) {
        onSelectThread(entry.thread.id)
        onNavigate('chat')
        onDismissPeek()
      }
    },
    [onDismissPeek, onNavigate, onOpenTaskThread, onSelectThread],
  )

  const handleArchiveProjectQuick = useCallback(async (project: Project) => {
    const res = await actions.archiveProject(project.id)
    if (!res.ok) {
      toast.error(res.error || '归档项目失败')
      return
    }
    const archived = (res.body as { project?: Project } | null)?.project
    if (archived) store.current('project', archived, res.seq)
    toast.message(`已归档项目「${project.name}」`)
  }, [])

  const handleRestoreProject = useCallback(async (project: Project) => {
    const res = await actions.patchProject(project.id, { status: 'active' })
    if (!res.ok) {
      toast.error(res.error || '恢复项目失败')
      return
    }
    const updated = (res.body as { project?: Project } | null)?.project
    if (updated) store.current('project', updated, res.seq)
    toast.success(`已恢复项目「${project.name}」`)
  }, [])

  useEffect(() => {
    if (!newMenuOpen && !renamingId) return
    const onDown = (e: MouseEvent) => {
      if (newMenuOpen && newMenuRef.current && !newMenuRef.current.contains(e.target as Node)) {
        setNewMenuOpen(false)
      }
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !cmdOpen && !e.defaultPrevented) {
        if (newMenuOpen) {
          e.preventDefault()
          setNewMenuOpen(false)
        } else if (renamingId) {
          e.preventDefault()
          setRenamingId(null)
        }
      }
    }
    document.addEventListener('mousedown', onDown)
    window.addEventListener('keydown', onKeyDown)
    return () => {
      document.removeEventListener('mousedown', onDown)
      window.removeEventListener('keydown', onKeyDown)
    }
  }, [newMenuOpen, renamingId, cmdOpen])

  const commitRename = (id: string) => {
    const trimmed = renameDraft.trim()
    setRenamingId(null)
    if (trimmed) void actions.patchThread(id, { title: trimmed })
  }

  const renderEntryRow = (entry: SidebarEntryItem, opts: { nested?: boolean } = {}) => {
    const isTask = entry.entryKind === 'task'
    const t = entry.thread
    const isSelected =
      activeTab === 'chat' &&
      chatCanvasMode === 'thread' &&
      (isTask
        ? activeTaskId === entry.id || (t != null && activeThreadId === t.id)
        : t != null && activeThreadId === t.id)
    const isRenaming = !isTask && t != null && renamingId === t.id
    const relTime = formatCompactRelativeTime(entry.activityTs, nowMs)
    const isArchived = entry.settled

    const hostLabel = entry.task
      ? displayExecutorHost(
          entry.task.node,
          entry.task.node ? (nodeNameMap.get(entry.task.node) ?? entry.task.node) : undefined,
          localOnly,
        )
      : null
    const tooltip = isTask
      ? [[entry.statusLabel, entry.task?.agent, hostLabel].filter(Boolean).join(' · '), entry.title]
          .filter(Boolean)
          .join('\n')
      : entry.title

    const canRename = !isTask && t != null && !isArchived && entry.channelKind === 'topic'
    const canSettle = isTask
      ? (!entry.settled && (entry.stage === 'failed' || (entry.task == null && entry.thread != null))) ||
        (entry.settled && entry.unread)
      : !isArchived && entry.channelKind !== 'feishu_dm'
    const canUnsettle = isTask
      ? entry.settled && entry.stage === 'failed' && entry.manuallySettled
      : isArchived
    const hasHoverActions = entry.canAssignProject || canRename || canSettle || canUnsettle

    return (
      <div
        key={entry.key}
        data-testid={isTask ? `sidebar-task-row-${entry.id}` : `thread-row-${entry.id}`}
        data-sidebar-role={isTask ? 'task' : entry.channelKind}
        data-task-stage={isTask ? entry.stage ?? undefined : undefined}
        data-status-light={entry.statusLight}
        title={tooltip}
        onClick={() => {
          if (isRenaming) return
          handleOpenEntry(entry)
        }}
        onDoubleClick={(e) => {
          if (!canRename || !t) return
          e.stopPropagation()
          setRenameDraft(t.title || '')
          setRenamingId(t.id)
        }}
        className={`group flex items-center gap-1.5 ${opts.nested ? 'px-2 py-[5px]' : 'px-2 py-[5.5px]'} rounded-[var(--r-inset)] text-[13px] transition-colors cursor-pointer ${
          isSelected
            ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)] border border-[var(--border-subtle)]'
            : entry.statusLight === 'waiting'
              ? 'text-[var(--ink-primary)] font-medium hover:bg-[var(--bg-subtle)] border border-transparent'
              : 'text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)] border border-transparent'
        }`}
      >
        {/* Left status indicator: 4-state micro status light, or subtle quiet icon/dot */}
        {entry.statusLight !== 'idle' ? (
          <StatusLightDot
            light={entry.statusLight}
            title={entry.statusTitle}
            testId={isTask ? `task-status-${entry.id}` : `thread-status-${entry.id}`}
            unreadTestId={!isTask && entry.unread ? `thread-unread-${entry.id}` : undefined}
          />
        ) : isTask ? (
          <span
            data-testid={`task-status-${entry.id}`}
            data-status="idle"
            title={entry.statusLabel ?? undefined}
            className="inline-flex items-center justify-center w-2.5 h-2.5 shrink-0"
          >
            {entry.stage === 'done' && entry.task?.status !== 'cancelled' ? (
              <Icon name="check" size={11} className="text-[var(--status-ok)]/85" />
            ) : entry.stage === 'failed' ? (
              <span className="w-1.5 h-1.5 rounded-full bg-[var(--status-danger)]/55" />
            ) : entry.stage === 'queued' ? (
              <span className="w-[7px] h-[7px] rounded-full border-[1.5px] border-[var(--ink-tertiary)]/75" />
            ) : (
              <span className="w-1.5 h-1.5 rounded-full bg-[var(--ink-tertiary)]/50" />
            )}
          </span>
        ) : entry.pinned ? (
          <Icon name="pin" size={11} className="text-[var(--accent)] shrink-0" />
        ) : (
          <span className="inline-flex items-center justify-center w-2.5 h-2.5 shrink-0">
            <span className="w-[6px] h-[6px] rounded-full bg-[var(--border-strong)]" />
          </span>
        )}

        {/* Title (or inline rename input) */}
        {isRenaming && t ? (
          <input
            type="text"
            autoFocus
            value={renameDraft}
            onClick={(e) => e.stopPropagation()}
            onChange={(e) => setRenameDraft(e.target.value)}
            onBlur={() => commitRename(t.id)}
            onKeyDown={(e) => {
              if (isComposingKey(e.nativeEvent)) return
              if (e.key === 'Enter') {
                e.preventDefault()
                commitRename(t.id)
              } else if (e.key === 'Escape') {
                e.stopPropagation()
                setRenamingId(null)
              }
            }}
            className="flex-1 min-w-0 px-1.5 py-0.5 rounded-[var(--r-micro)] border border-[var(--accent)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] focus:outline-none"
          />
        ) : (
          <span className={`flex-1 min-w-0 truncate ${isArchived && !entry.unread ? 'opacity-70' : ''}`}>
            {entry.title}
          </span>
        )}

        {/* Right cluster: resting badges/time swap cleanly to hover actions so Chinese titles never clip hard */}
        {!isRenaming ? (
          <>
            <div
              className={`flex items-center gap-1 shrink-0 ${
                hasHoverActions ? 'group-hover:hidden group-focus-within:hidden' : ''
              }`}
            >
              {entry.statusLight === 'waiting' ? (
                <span className="px-1.5 py-[1px] rounded-[4px] bg-[var(--status-pending-bg)] text-[10.5px] font-medium text-[var(--status-warn)] leading-tight shrink-0">
                  等你
                </span>
              ) : entry.executorBadge ? (
                <ExecutorChip badge={entry.executorBadge} />
              ) : relTime ? (
                <span
                  data-testid={isTask ? `task-time-${entry.id}` : `thread-time-${entry.id}`}
                  className="text-[11px] font-mono ut-num text-[var(--ink-tertiary)] shrink-0"
                >
                  {relTime}
                </span>
              ) : null}
            </div>

            {hasHoverActions ? (
              <div className="hidden group-hover:flex group-focus-within:flex items-center gap-0.5 shrink-0">
                {canRename && t ? (
                  <button
                    type="button"
                    title="重命名"
                    aria-label={`重命名 ${entry.title}`}
                    onClick={(e) => {
                      e.stopPropagation()
                      setRenameDraft(t.title || '')
                      setRenamingId(t.id)
                    }}
                    className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)]"
                  >
                    <Icon name="edit" size={11} />
                  </button>
                ) : null}
                {canSettle ? (
                  <button
                    type="button"
                    data-testid={isTask ? `settle-task-${entry.id}` : `archive-thread-${entry.id}`}
                    title="归置（移出活跃列表）"
                    aria-label={`归置 ${entry.title}`}
                    onClick={(e) => {
                      e.stopPropagation()
                      handleSettleEntry(entry)
                    }}
                    className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--status-ok)] hover:bg-[var(--status-online-bg)] transition-colors"
                  >
                    <Archive size={11} aria-hidden="true" />
                  </button>
                ) : null}
                {canUnsettle ? (
                  <button
                    type="button"
                    data-testid={isTask ? `unsettle-task-${entry.id}` : `unarchive-thread-${entry.id}`}
                    title="放回活跃列表"
                    aria-label={`放回 ${entry.title}`}
                    onClick={(e) => {
                      e.stopPropagation()
                      handleUnsettleEntry(entry)
                    }}
                    className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--accent)] hover:bg-[var(--accent-soft)] transition-colors"
                  >
                    <Icon name="refresh" size={11} />
                  </button>
                ) : null}
                {entry.canAssignProject ? (
                  <AssignProjectButton
                    entry={entry}
                    projects={projectList}
                    onNewProjectForEntry={onCreateProject}
                  />
                ) : null}
              </div>
            ) : null}
          </>
        ) : null}
      </div>
    )
  }

  const renderProjectNode = (node: SidebarProjectNode) => {
    const p = node.project
    const isCollapsed = !threadQuery.trim() && collapsedProjects.has(p.id)
    const settledExpanded = Boolean(expandedProjectSettled[p.id])

    return (
      <div
        key={p.id}
        data-testid={`project-group-${p.id}`}
        data-collapsed={isCollapsed ? 'true' : 'false'}
        className="flex flex-col gap-0.5 mb-1"
      >
        <div
          data-testid={`project-header-${p.id}`}
          onClick={() => toggleProjectCollapsed(p.id)}
          title={p.workspace_path ? `${p.name}\n${p.workspace_path}` : p.name}
          className="group flex items-center gap-1.5 px-1.5 py-1 rounded-[var(--r-inset)] text-[12.5px] font-semibold text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors cursor-pointer"
        >
          <Icon
            name={isCollapsed ? 'chevron' : 'chevronDown'}
            size={11}
            className="text-[var(--ink-tertiary)] shrink-0"
          />
          {p.domain === 'personal' ? (
            <Icon name="shield" size={11} className="text-[var(--ink-tertiary)] shrink-0" />
          ) : null}
          <span className="flex-1 min-w-0 truncate">{p.name}</span>

          {node.aggregateLight !== 'idle' ? (
            <StatusLightDot
              light={node.aggregateLight}
              title={node.aggregateLightTitle}
              testId={`project-status-${p.id}`}
            />
          ) : null}

          <div className="opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 flex items-center gap-0.5 transition-opacity shrink-0">
            <button
              type="button"
              data-testid={`project-new-thread-${p.id}`}
              title={`在「${p.name}」下新建线程或派 Agent`}
              aria-label={`在 ${p.name} 新建线程`}
              onClick={(e) => {
                e.stopPropagation()
                onNewProjectThread(p)
                onDismissPeek()
              }}
              className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--accent)] hover:bg-[var(--bg-surface)] transition-colors"
            >
              <Icon name="plus" size={12} />
            </button>
            <ProjectActionsMenu
              project={p}
              onEdit={() => {
                onEditProject(p)
                onDismissPeek()
              }}
              onArchive={() => void handleArchiveProjectQuick(p)}
            />
          </div>
        </div>

        {!isCollapsed ? (
          <div className="flex flex-col gap-0.5 ml-[10px] pl-2 border-l border-[var(--border-subtle)]">
            {node.entries.length === 0 && node.settledEntries.length === 0 ? (
              <button
                type="button"
                onClick={() => {
                  onNewProjectThread(p)
                  onDismissPeek()
                }}
                className="px-2 py-1 rounded-[var(--r-inset)] text-left text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors flex items-center gap-1.5"
              >
                <Icon name="plus" size={11} />
                <span>新建线程或派 Agent</span>
              </button>
            ) : (
              <>
                {node.entries.map((entry) => renderEntryRow(entry, { nested: true }))}
                {node.settledEntries.length > 0 ? (
                  <div className="mt-0.5">
                    <button
                      type="button"
                      data-testid={`project-settled-toggle-${p.id}`}
                      aria-expanded={settledExpanded}
                      onClick={() =>
                        setExpandedProjectSettled((prev) => ({ ...prev, [p.id]: !prev[p.id] }))
                      }
                      className="w-full px-2 py-0.5 flex items-center gap-1.5 text-[11.5px] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] transition-colors"
                    >
                      <Icon name={settledExpanded ? 'chevronDown' : 'chevron'} size={10} />
                      <span>已结束（{node.settledEntries.length}）</span>
                    </button>
                    {settledExpanded ? (
                      <div className="mt-0.5 flex flex-col gap-0.5">
                        {node.settledEntries.map((entry) => renderEntryRow(entry, { nested: true }))}
                      </div>
                    ) : null}
                  </div>
                ) : null}
              </>
            )}
          </div>
        ) : null}
      </div>
    )
  }

  const visibility = resolveSidebarVisibility(workbenchMode, {
    hasActiveTasks: model.counts.activeTasks > 0,
    hasProjects: model.projects.length > 0,
  })
  const mainThread = model.mainThread
  const isMainSelected =
    activeTab === 'chat' &&
    chatCanvasMode === 'thread' &&
    mainThread != null &&
    activeThreadId === mainThread.thread.id
  const isWaitingSelected = activeTab === 'chat' && chatCanvasMode === 'waiting'

  return (
    <div
      data-workbench-mode={workbenchMode}
      className="h-full min-h-0 overflow-hidden flex flex-col bg-[var(--bg-rail)] select-none"
    >
      {/* Top Command Palette Trigger */}
      <div className="shrink-0 px-2.5 pt-2.5 pb-1.5">
        <button
          type="button"
          data-testid="open-cmd-palette"
          onClick={onOpenCommandPalette}
          className="w-full flex items-center gap-2 px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)]/85 hover:border-[var(--border-strong)] text-[13px] text-[var(--ink-secondary)] transition-colors"
        >
          <Icon name="search" size={14} />
          <span className="flex-1 text-left truncate">快速跳转…</span>
          <kbd className="ut-kbd">⌘K</kbd>
        </button>
      </div>

      {/* Primary 5-Tab Nav (对话 · 办事 · 回看 · 自己 · 知识) */}
      <nav data-motion-group className="shrink-0 px-2 flex flex-col gap-0.5" aria-label="主导航">
        {NAV_ITEMS.map((item) => {
          const active = activeTab === item.id
          const badge = item.id === 'work' ? waitingCount : 0
          return (
            <button
              key={item.id}
              type="button"
              data-testid={`nav-${item.id}`}
              aria-current={active ? 'page' : undefined}
              onClick={() => {
                onNavigate(item.id)
                onDismissPeek()
              }}
              className={`group relative isolate w-full flex items-center gap-2.5 px-2.5 py-1.5 rounded-[var(--r-inset)] text-[13.5px] transition-colors ${
                active
                  ? 'text-[var(--accent)] font-semibold'
                  : 'text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)]'
              }`}
            >
              {active ? <MotionIndicator className="rounded-[var(--r-inset)] bg-[var(--accent-soft)]" /> : null}
              <Icon name={item.icon} size={15} />
              <span className="flex-1 text-left">{item.label}</span>
              {badge > 0 ? (
                <span
                  data-testid={`nav-${item.id}-badge`}
                  title={`等你 ${badge}`}
                  className="px-1.5 py-0.5 rounded-full text-[11px] font-medium ut-num bg-[var(--status-warn)] text-white leading-none"
                >
                  {badge}
                </span>
              ) : (
                <span className="text-xs text-[var(--ink-tertiary)] font-mono opacity-0 group-hover:opacity-100">
                  {item.shortcut}
                </span>
              )}
            </button>
          )
        })}
      </nav>

      {/* ── BLOCK 1: 置顶（主对话 + 等你，固定于滚动区上方） ── */}
      {pairing ? (
        <section
          data-testid="sidebar-core-section"
          aria-label="置顶"
          className="shrink-0 mt-2 pt-2 px-2 border-t border-[var(--border-subtle)] flex flex-col gap-0.5"
        >
          <div className="px-2 pb-0.5 text-[11px] font-medium text-[var(--ink-tertiary)]">
            置顶
          </div>

          {mainThread ? (
            <div
              data-testid={`thread-row-${mainThread.thread.id}`}
              data-sidebar-role="main"
              title="主对话 · 随手聊与总控入口（共享完整记忆）"
              onClick={() => {
                onSelectThread(mainThread.thread.id)
                onNavigate('chat')
                onDismissPeek()
              }}
              className={`group flex items-center gap-2 px-2 py-1.5 rounded-[var(--r-inset)] text-[13px] transition-colors cursor-pointer ${
                isMainSelected
                  ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)] border border-[var(--border-subtle)]'
                  : 'text-[var(--ink-primary)] font-medium hover:bg-[var(--bg-subtle)] border border-transparent'
              }`}
            >
              <span
                className={`w-5 h-5 rounded-[var(--r-micro)] inline-flex items-center justify-center shrink-0 transition-colors ${
                  isMainSelected
                    ? 'bg-[var(--accent)] text-[var(--accent-ink)]'
                    : 'bg-[var(--accent-soft)] text-[var(--accent)]'
                }`}
              >
                <Icon name="sparkle" size={12} />
              </span>
              <span className="flex-1 min-w-0 truncate">{mainThread.displayTitle}</span>
              {mainThread.statusLight === 'idle' ? (
                <span className="px-1.5 py-[1px] rounded-[4px] bg-[var(--accent-soft)] text-[10.5px] font-medium text-[var(--accent)] leading-tight shrink-0">
                  总控
                </span>
              ) : (
                <StatusLightDot
                  light={mainThread.statusLight}
                  title={mainThread.statusTitle}
                  testId={`thread-status-${mainThread.thread.id}`}
                  unreadTestId={mainThread.unread ? `thread-unread-${mainThread.thread.id}` : undefined}
                />
              )}
            </div>
          ) : null}

          <button
            type="button"
            data-testid="sidebar-waiting-entry"
            aria-pressed={isWaitingSelected}
            onClick={() => {
              onOpenWaiting()
              onDismissPeek()
            }}
            title="跨所有项目与后台 Agent 的统一阻塞队列"
            className={`w-full flex items-center gap-2 px-2 py-1.5 rounded-[var(--r-inset)] text-[13px] text-left transition-colors ${
              isWaitingSelected
                ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)] border border-[var(--border-subtle)]'
                : waitingCount > 0
                  ? 'text-[var(--ink-primary)] font-medium hover:bg-[var(--bg-subtle)] border border-transparent'
                  : 'text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)] border border-transparent'
            }`}
          >
            <span className="w-5 h-5 inline-flex items-center justify-center shrink-0">
              <StatusLightDot
                light={waitingCount > 0 ? 'waiting' : 'idle'}
                title={waitingCount > 0 ? `有 ${waitingCount} 项等你处理` : '暂无阻塞项'}
                testId="sidebar-waiting-dot"
                showIdleDot
              />
            </span>
            <span className="flex-1 min-w-0 truncate">等你</span>
            {waitingCount > 0 ? (
              <span
                data-testid="sidebar-waiting-badge"
                className="px-1.5 py-[1px] rounded-[4px] bg-[var(--status-pending-bg)] text-[11px] font-medium text-[var(--status-warn)] ut-num leading-tight shrink-0"
              >
                {waitingCount} 项
              </span>
            ) : (
              <span className="text-[11px] font-mono text-[var(--ink-tertiary)] shrink-0">清空</span>
            )}
          </button>
        </section>
      ) : null}

      {/* Inline filter bar for Projects + Ungrouped */}
      {pairing && (projectList.length > 0 || allThreads.length > 1 || tasks.length > 0) ? (
        <div className="shrink-0 px-2.5 pt-2 pb-1">
          <div className="flex items-center gap-1.5 px-2 py-1 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)]/75 focus-within:border-[var(--accent)]">
            <Icon name="search" size={12} className="text-[var(--ink-tertiary)] shrink-0" />
            <input
              type="text"
              data-testid="sidebar-thread-search"
              value={threadQuery}
              onChange={(e) => setThreadQuery(e.target.value)}
              placeholder="筛选项目、线程或 Agent…"
              className="flex-1 min-w-0 bg-transparent text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none"
            />
            {threadQuery ? (
              <button
                type="button"
                aria-label="清除筛选"
                onClick={() => setThreadQuery('')}
                className="text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)]"
              >
                <Icon name="close" size={11} />
              </button>
            ) : null}
          </div>
        </div>
      ) : null}

      {/* Scrollable workspace: BLOCK 2 (项目树) + BLOCK 3 (未归类) */}
      <div className="flex-1 min-h-0 overflow-y-auto px-2 py-1.5 flex flex-col gap-3">
        {!pairing ? (
          <div className="px-2.5 py-3 text-xs text-[var(--ink-tertiary)]">配对主节点后显示项目与对话</div>
        ) : (
          <>
            {/* ── BLOCK 2: 项目树（Projects） ── */}
            <section
              data-testid="sidebar-projects-section"
              aria-label="项目"
              className="flex flex-col gap-0.5"
            >
              <div className="px-2 pb-0.5 flex items-center justify-between gap-1">
                <span className="text-[11px] font-medium text-[var(--ink-tertiary)]">
                  项目{model.counts.activeProjects > 0 ? ` · ${model.counts.activeProjects}` : ''}
                </span>
                <button
                  type="button"
                  data-testid="sidebar-new-project-btn"
                  onClick={() => {
                    onCreateProject()
                    onDismissPeek()
                  }}
                  title="新建项目"
                  aria-label="新建项目"
                  className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
                >
                  <Icon name="plus" size={13} />
                </button>
              </div>

              {model.projects.length === 0 ? (
                threadQuery ? (
                  <div className="px-2 py-1.5 text-xs text-[var(--ink-tertiary)]">没有匹配的项目</div>
                ) : (
                  <button
                    type="button"
                    data-testid="sidebar-empty-new-project"
                    onClick={() => {
                      onCreateProject()
                      onDismissPeek()
                    }}
                    className="w-full px-2.5 py-2 rounded-[var(--r-inset)] border border-dashed border-[var(--border-strong)] text-left flex items-center gap-2 text-xs text-[var(--ink-secondary)] hover:text-[var(--accent)] hover:border-[var(--accent)]/50 hover:bg-[var(--accent-soft)]/35 transition-colors"
                  >
                    <Icon name="folderPlus" size={13} className="shrink-0" />
                    <span className="truncate">新建项目，把讨论与 Agent 收在一起</span>
                  </button>
                )
              ) : (
                model.projects.map((node) => renderProjectNode(node))
              )}

              {model.archivedProjects.length > 0 ? (
                <div className="mt-1">
                  <button
                    type="button"
                    data-testid="toggle-archived-projects"
                    aria-expanded={showArchivedProjects}
                    onClick={() => setShowArchivedProjects((v) => !v)}
                    className="w-full px-2 py-1 flex items-center gap-1.5 text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] transition-colors"
                  >
                    <Icon name={showArchivedProjects ? 'chevronDown' : 'chevron'} size={10} />
                    <span>已归档项目（{model.archivedProjects.length}）</span>
                  </button>
                  {showArchivedProjects ? (
                    <div className="mt-0.5 flex flex-col gap-0.5 pl-2">
                      {model.archivedProjects.map((p) => (
                        <div
                          key={p.id}
                          data-testid={`archived-project-row-${p.id}`}
                          className="flex items-center justify-between gap-2 px-2 py-1 rounded-[var(--r-inset)] text-xs text-[var(--ink-tertiary)] hover:bg-[var(--bg-subtle)]"
                        >
                          <span className="truncate">{p.name}</span>
                          <button
                            type="button"
                            data-testid={`restore-project-${p.id}`}
                            onClick={() => void handleRestoreProject(p)}
                            className="text-xs text-[var(--accent)] hover:underline shrink-0"
                          >
                            恢复
                          </button>
                        </div>
                      ))}
                    </div>
                  ) : null}
                </div>
              ) : null}
            </section>

            {/* ── BLOCK 3: 未归类（临时对话、零散飞书线程、未归属项目的后台 Agent） ── */}
            <section
              data-testid="sidebar-ungrouped-section"
              aria-label="未归类"
              className="pt-2 border-t border-[var(--border-subtle)] flex flex-col gap-0.5"
            >
              <div className="px-2 pb-0.5 flex items-center justify-between gap-1">
                <span className="text-[11px] font-medium text-[var(--ink-tertiary)]">
                  未归类{model.ungrouped.length > 0 ? ` · ${model.ungrouped.length}` : ''}
                </span>
                <div ref={newMenuRef} className="relative flex items-center gap-0.5">
                  <button
                    type="button"
                    data-testid="sidebar-new-thread"
                    onClick={() => {
                      onNewThread('work')
                      onDismissPeek()
                    }}
                    title="新建临时工作对话 (⌘N)"
                    aria-label="新建临时对话"
                    className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)]"
                  >
                    <Icon name="plus" size={13} />
                  </button>
                  <button
                    type="button"
                    data-testid="sidebar-new-thread-menu"
                    onClick={() => setNewMenuOpen((v) => !v)}
                    title="选择新建工作或私人对话"
                    aria-label="更多新建对话选项"
                    className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)]"
                  >
                    <Icon name="chevronDown" size={11} />
                  </button>
                  {newMenuOpen ? (
                    <div className="ut-pop origin-top-right absolute right-0 top-full mt-1 z-30 w-48 ut-card shadow-[var(--shadow-lg)] py-1 text-[13px]">
                      <button
                        type="button"
                        data-testid="new-thread-work"
                        onClick={() => {
                          setNewMenuOpen(false)
                          onNewThread('work')
                          onDismissPeek()
                        }}
                        className="w-full px-3 py-2 text-left flex items-center justify-between hover:bg-[var(--bg-subtle)] text-[var(--ink-primary)]"
                      >
                        <span>新建工作对话</span>
                        <span className="font-mono text-xs text-[var(--ink-tertiary)]">⌘N</span>
                      </button>
                      <button
                        type="button"
                        data-testid="new-thread-personal"
                        onClick={() => {
                          setNewMenuOpen(false)
                          onNewThread('personal')
                          onDismissPeek()
                        }}
                        className="w-full px-3 py-2 text-left flex items-center justify-between hover:bg-[var(--bg-subtle)] text-[var(--ink-primary)]"
                      >
                        <span>新建私人对话</span>
                        <span className="font-mono text-xs text-[var(--ink-tertiary)]">⌘⇧N</span>
                      </button>
                    </div>
                  ) : null}
                </div>
              </div>

              {settleStorageWarning ? (
                <div className="px-2 py-1 rounded-[var(--r-micro)] bg-[var(--status-pending-bg)] text-[11px] text-[var(--status-warn)] flex items-center justify-between gap-1">
                  <span className="truncate">{settleStorageWarning}</span>
                  <button
                    type="button"
                    aria-label="关闭提示"
                    onClick={() => setSettleStorageWarning(null)}
                    className="shrink-0 hover:opacity-80"
                  >
                    <Icon name="close" size={10} />
                  </button>
                </div>
              ) : null}

              {model.ungrouped.length === 0 &&
              model.ungroupedCompletedTasks.length === 0 &&
              model.ungroupedArchivedThreads.length === 0 ? (
                <div className="px-2 py-1.5 text-xs text-[var(--ink-tertiary)]">
                  {threadQuery ? '没有匹配的未归类线程' : '暂无未归类对话'}
                </div>
              ) : (
                <>
                  {model.ungrouped.map((entry) => renderEntryRow(entry))}

                  {model.ungroupedCompletedTasks.length > 0 ? (
                    <div className={model.ungrouped.length > 0 ? 'mt-1 pt-1 border-t border-[var(--border-subtle)]/70' : ''}>
                      <button
                        type="button"
                        data-testid="toggle-completed-tasks"
                        aria-expanded={showCompletedTasks}
                        onClick={() => setShowCompletedTasks((v) => !v)}
                        className="w-full px-2 py-1 flex items-center gap-1.5 text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] transition-colors"
                      >
                        <Icon name={showCompletedTasks ? 'chevronDown' : 'chevron'} size={10} />
                        <span>已完成任务（{model.ungroupedCompletedTasks.length}）</span>
                        {model.counts.unreadCompletedTasks > 0 ? (
                          <span
                            title={`${model.counts.unreadCompletedTasks} 项已完成任务未读`}
                            className="ml-auto w-1.5 h-1.5 rounded-full bg-[var(--accent)] shrink-0"
                          />
                        ) : null}
                      </button>
                      {showCompletedTasks ? (
                        <div className="mt-0.5 flex flex-col gap-0.5">
                          {model.ungroupedCompletedTasks.map((entry) => renderEntryRow(entry))}
                        </div>
                      ) : null}
                    </div>
                  ) : null}

                  {model.ungroupedArchivedThreads.length > 0 ? (
                    <div className="mt-1 pt-1 border-t border-[var(--border-subtle)]/70">
                      <button
                        type="button"
                        data-testid="toggle-archived-threads"
                        aria-expanded={showArchived}
                        onClick={() => setShowArchived((v) => !v)}
                        className="w-full px-2 py-1 flex items-center gap-1.5 text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] transition-colors"
                      >
                        <Icon name={showArchived ? 'chevronDown' : 'chevron'} size={10} />
                        <span>已归置（{model.ungroupedArchivedThreads.length}）</span>
                      </button>
                      {showArchived ? (
                        <div className="mt-0.5 flex flex-col gap-0.5">
                          {model.ungroupedArchivedThreads.map((entry) => renderEntryRow(entry))}
                        </div>
                      ) : null}
                    </div>
                  ) : null}
                </>
              )}
            </section>
          </>
        )}
      </div>

      {/* Footer: Local Always-On Service Strip + Settings */}
      <div className="shrink-0 p-2 border-t border-[var(--border-subtle)] flex flex-col gap-1">
        {pairing && visibility.showServiceCard ? (
          <button
            type="button"
            data-testid="sidebar-service-card"
            onClick={() => {
              dispatchWorkTab('tasks')
              onNavigate('work')
              onDismissPeek()
            }}
            title={
              localOnly
                ? '查看本机后端、常驻服务与后台任务执行器'
                : '查看本机后端、常驻服务与节点在线状态'
            }
            className="w-full px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)]/80 hover:border-[var(--accent)]/40 text-left flex flex-col gap-0.5 transition-colors"
          >
            <div className="flex items-center justify-between gap-1.5 text-xs">
              <span className="inline-flex items-center gap-1.5 font-medium text-[var(--ink-primary)] truncate">
                <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${connMeta.dot}`} />
                <span className="truncate">
                  {pairMeta?.mode === 'local'
                    ? localStatus?.managedBy === 'launchd'
                      ? 'Mac launchd 常驻'
                      : '本机内置主节点'
                    : '远端常驻主节点'}
                </span>
              </span>
              <span className="text-[11px] font-mono ut-num text-[var(--ink-tertiary)] shrink-0">
                {localOnly ? '本机就绪' : `${onlineNodesCount}/${nodes.length} 节点`}
              </span>
            </div>
            <div className="text-[11.5px] text-[var(--ink-secondary)] truncate">
              {pairMeta?.mode === 'local' && localStatus?.managedBy === 'launchd'
                ? '后台 7×24 独立运行 · 关窗不断线'
                : localOnly
                  ? '本机执行器与知识库已就绪'
                  : nodes.some((n) => n.data.id === 'local' && n.data.status === 'online')
                    ? '本地知识库节点已就绪'
                    : connState.s === 'live'
                      ? '主节点已连通'
                      : connMeta.label}
            </div>
          </button>
        ) : null}
        <button
          type="button"
          data-testid="nav-settings"
          onClick={() => {
            onNavigate('settings')
            onDismissPeek()
          }}
          className={`w-full flex items-center gap-2.5 px-3 py-1.5 rounded-[var(--r-inset)] text-sm transition-colors ${
            activeTab === 'settings'
              ? 'bg-[var(--accent-soft)] text-[var(--accent)] font-medium'
              : 'text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)]'
          }`}
        >
          <Icon name="settings" size={15} />
          <span>设置</span>
          <span className="ml-auto text-xs text-[var(--ink-tertiary)] font-mono">⌘,</span>
        </button>
        {visibility.showSwitchToProHint && onToggleWorkbenchMode ? (
          <button
            type="button"
            data-testid="sidebar-switch-to-pro"
            onClick={() => {
              onToggleWorkbenchMode()
              onDismissPeek()
            }}
            title="切回专业工作台视图，展开主节点状态与检查器"
            className="w-full flex items-center justify-center gap-1.5 px-2 py-1 rounded-[var(--r-micro)] text-[11.5px] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
          >
            <Icon name="sliders" size={11} />
            <span>切到专业工作台</span>
          </button>
        ) : null}
      </div>
    </div>
  )
}
