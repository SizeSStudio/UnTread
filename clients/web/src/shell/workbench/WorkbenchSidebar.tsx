import { Archive, Users } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type { Thread } from '../../../../../protocol/api/entities.ts'
import type { Room } from '../../../../../protocol/api/rooms.ts'
import type { LocalHubState, Pairing as BridgePairing } from '../../../../shared/src/bridge.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { actions, store, type useConn, type usePairing } from '../../conn/client.ts'
import { useList } from '../../store/hooks.ts'
import { Icon, type IconName } from '../../lib/icons.tsx'
import {
  buildSidebarThreadGroups,
  SIDEBAR_GROUP_BY_MATTER_KEY,
} from '../../lib/matter-detail.ts'
import { MotionIndicator } from '../../lib/motion.ts'
import {
  formatCompactRelativeTime,
  parseSettledTaskIds,
  partitionSidebarItems,
  serializeSettledTaskIds,
  SIDEBAR_SETTLED_TASKS_KEY,
  SIDEBAR_SPECIALISTS_COLLAPSED_KEY,
  SIDEBAR_TASKS_COLLAPSED_KEY,
  type SidebarSpecialistItem,
  type SidebarStatusLight,
  type SidebarTaskItem,
  type SidebarThreadItem,
  type SpecialistProfile,
} from '../../lib/sidebar-topology.ts'
import { displayExecutorHost, isLocalOnlyNodes } from '../../lib/task-capsule.ts'
import { useWaitingCount } from '../../lib/waiting.ts'
import {
  dispatchWorkTab,
  usePersistedBool,
  type InspectorSelection,
  type NavTab,
  type OpenSettingsHandler,
} from '../../lib/workbench.ts'
import { resolveSidebarVisibility, type WorkbenchMode } from './companion-mode.ts'
import type { ConnStatusMeta } from './WorkbenchTitlebar.tsx'
import type { Rec } from '../../../../shared/src/store/store.ts'

export const NAV_ITEMS: { id: NavTab; label: string; icon: IconName; shortcut: string }[] = [
  { id: 'chat', label: '对话', icon: 'chat', shortcut: '⌘1' },
  { id: 'work', label: '办事', icon: 'work', shortcut: '⌘2' },
  { id: 'reflect', label: '回看', icon: 'reflect', shortcut: '⌘3' },
  { id: 'self', label: '自己', icon: 'self', shortcut: '⌘4' },
]

function readInitialSettledTaskIds(): Set<string> {
  if (typeof localStorage === 'undefined') return new Set()
  try {
    return new Set(parseSettledTaskIds(localStorage.getItem(SIDEBAR_SETTLED_TASKS_KEY)))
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
}: {
  light: SidebarStatusLight
  title: string | null
  testId: string
  unreadTestId?: string
}) {
  if (light === 'idle') return null
  const cls =
    light === 'running'
      ? 'ut-status-pulse bg-[var(--status-ok)] text-[var(--status-ok)]'
      : light === 'waiting'
        ? 'bg-[var(--status-warn)] ring-2 ring-[var(--status-warn)]/25'
        : light === 'error'
          ? 'bg-[var(--status-danger)] ring-2 ring-[var(--status-danger)]/20'
          : 'bg-[var(--accent)]'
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

export function WorkbenchSidebar({
  activeTab,
  onNavigate,
  activeThreadId,
  onSelectThread,
  onNewThread,
  specialists = [],
  onOpenSpecialist,
  onOpenSettings,
  activeMatterId,
  onOpenMatter,
  selection = null,
  onSelect,
  allThreads,
  matterTitleMap,
  matterDomainMap,
  pairing,
  pairMeta,
  localStatus,
  connState,
  connMeta,
  cmdOpen,
  onOpenCommandPalette,
  onDismissPeek,
  rooms = [],
  activeRoomId = null,
  onSelectRoom,
  onCreateRoom,
  workbenchMode = 'pro',
  onToggleWorkbenchMode,
}: {
  activeTab: NavTab
  onNavigate: (tab: NavTab) => void
  activeThreadId: string | null
  onSelectThread: (id: string) => void
  onNewThread: (opts?: 'work' | 'personal' | { domain?: 'work' | 'personal'; matterId?: number }) => void
  specialists?: SpecialistProfile[]
  onOpenSpecialist?: (sp: SpecialistProfile, opts?: { forceNew?: boolean }) => void
  onOpenSettings?: OpenSettingsHandler
  activeMatterId: string | null
  onOpenMatter?: (id: string | null) => void
  selection?: InspectorSelection
  onSelect?: (sel: InspectorSelection) => void
  allThreads: Rec<'thread'>[]
  matterTitleMap: Map<number, string>
  matterDomainMap: Map<number, 'work' | 'personal'>
  pairing: ReturnType<typeof usePairing>
  pairMeta: BridgePairing | null
  localStatus: LocalHubState | null
  connState: ReturnType<typeof useConn>
  connMeta: ConnStatusMeta
  cmdOpen: boolean
  onOpenCommandPalette: () => void
  onDismissPeek: () => void
  rooms?: readonly Room[]
  activeRoomId?: string | null
  onSelectRoom?: (roomId: string) => void
  onCreateRoom?: () => void
  workbenchMode?: WorkbenchMode
  onToggleWorkbenchMode?: () => void
}) {
  const [threadQuery, setThreadQuery] = useState('')
  const [groupByMatter, setGroupByMatter] = usePersistedBool(SIDEBAR_GROUP_BY_MATTER_KEY, true)
  const [specialistsCollapsed, setSpecialistsCollapsed] = usePersistedBool(SIDEBAR_SPECIALISTS_COLLAPSED_KEY, false)
  const [roomsCollapsed, setRoomsCollapsed] = usePersistedBool('ut.sidebarRoomsCollapsed', false)
  const [tasksCollapsed, setTasksCollapsed] = usePersistedBool(SIDEBAR_TASKS_COLLAPSED_KEY, false)
  const [showCompletedTasks, setShowCompletedTasks] = useState(false)
  const [collapsedGroups, setCollapsedGroups] = useState<Record<string, boolean>>({})
  const [showArchived, setShowArchived] = useState(false)
  const [newMenuOpen, setNewMenuOpen] = useState(false)
  const [renamingId, setRenamingId] = useState<string | null>(null)
  const [renameDraft, setRenameDraft] = useState('')
  const [settledTaskIds, setSettledTaskIds] = useState<Set<string>>(readInitialSettledTaskIds)
  const [settleStorageWarning, setSettleStorageWarning] = useState<string | null>(null)
  const [nowMs, setNowMs] = useState(() => Date.now())
  const newMenuRef = useRef<HTMLDivElement>(null)

  const reads = useList(store, 'read')
  const nodes = useList(store, 'node')
  const tasks = useList(store, 'task')
  const runs = useList(store, 'run')
  const pendingApprovals = useList(store, 'approval', (r) => r.data.status === 'pending')
  // 办事's badge is the one 「等你」 number (lib/waiting.ts): same as the chat dock and 办事 › 等你点头, not just cards
  const waitingCount = useWaitingCount(store)

  const onlineNodesCount = useMemo(() => nodes.filter((n) => n.data.status === 'online').length, [nodes])
  const localOnly = useMemo(() => isLocalOnlyNodes(nodes.map((n) => n.data)), [nodes])
  const nodeNameMap = useMemo(() => new Map(nodes.map((n) => [n.data.id, n.data.name])), [nodes])

  // Refresh compact relative times quietly every 30s without jittering the sidebar.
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

  const partition = useMemo(
    () =>
      partitionSidebarItems({
        threads: allThreads.map((r) => r.data),
        tasks: tasks.map((r) => r.data),
        runs: runs.map((r) => r.data),
        pendingApprovals: pendingApprovals.map((r) => r.data),
        specialists,
        readMap,
        settledTaskIds,
        activeThreadId: activeTab === 'chat' ? activeThreadId : null,
        activeTaskId: selection?.kind === 'task' ? selection.id : null,
        query: threadQuery,
      }),
    [
      allThreads,
      tasks,
      runs,
      pendingApprovals,
      specialists,
      readMap,
      settledTaskIds,
      activeTab,
      activeThreadId,
      selection,
      threadQuery,
    ],
  )

  const topicRecords = useMemo(
    () => partition.topicThreads.map((meta) => ({ data: meta.thread, meta })),
    [partition.topicThreads],
  )

  const groupedTopics = useMemo(
    () => buildSidebarThreadGroups(topicRecords, matterTitleMap, matterDomainMap),
    [topicRecords, matterTitleMap, matterDomainMap],
  )

  const persistSettledTaskIds = useCallback((next: Set<string>) => {
    setSettledTaskIds(next)
    try {
      localStorage.setItem(SIDEBAR_SETTLED_TASKS_KEY, serializeSettledTaskIds(next))
      setSettleStorageWarning(null)
    } catch {
      setSettleStorageWarning('本地归置记录未能保存到磁盘，重启后可能重新显示')
    }
  }, [])

  const handleSettleTask = useCallback(
    (item: SidebarTaskItem) => {
      const next = new Set(settledTaskIds)
      next.add(item.id)
      persistSettledTaskIds(next)
      if (item.task) void actions.markRead('task', item.task.id, item.activityTs)
      if (item.thread) {
        void actions.markRead('thread', item.thread.id, item.activityTs)
        if (item.thread.status !== 'archived') {
          void actions.patchThread(item.thread.id, { status: 'archived' })
        }
      }
    },
    [settledTaskIds, persistSettledTaskIds],
  )

  const handleUnsettleTask = useCallback(
    (item: SidebarTaskItem) => {
      const next = new Set(settledTaskIds)
      next.delete(item.id)
      persistSettledTaskIds(next)
      if (item.thread && item.thread.status === 'archived') {
        void actions.patchThread(item.thread.id, { status: 'open' })
      }
    },
    [settledTaskIds, persistSettledTaskIds],
  )

  const handleOpenTask = useCallback(
    (item: SidebarTaskItem) => {
      if (item.task && onSelect) {
        onSelect({ kind: 'task', id: item.task.id })
        // Settings hides InspectorPane for non-trace selections; step into chat so TaskInspector opens cleanly.
        if (activeTab === 'settings') onNavigate('chat')
        if (item.activityTs > 0) {
          void actions.markRead('task', item.task.id, item.activityTs)
          if (item.thread) void actions.markRead('thread', item.thread.id, item.activityTs)
        }
        onDismissPeek()
        return
      }
      if (item.thread) {
        onSelectThread(item.thread.id)
        onNavigate('chat')
        onDismissPeek()
      }
    },
    [activeTab, onDismissPeek, onNavigate, onSelect, onSelectThread],
  )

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

  const renderCoreRow = (item: SidebarThreadItem) => {
    const t = item.thread
    const isMain = item.channelKind === 'main'
    const isFeishuDm = item.channelKind === 'feishu_dm'
    const isFeishu =
      item.channelKind === 'feishu_dm' ||
      item.channelKind === 'feishu_wb' ||
      item.channelKind === 'feishu'
    const isSelected = activeRoomId == null && activeTab === 'chat' && activeThreadId === t.id
    const relTime = formatCompactRelativeTime(item.activityTs, nowMs)
    const canSettleChannel = !isMain && !isFeishuDm
    const hasHoverActions = !isMain
    const tooltip = isMain
      ? '主对话 · 大秘书总控入口（统筹与派发后台任务）'
      : isFeishu
        ? `${item.displayTitle} · 共享主对话记忆`
        : item.displayTitle

    return (
      <div
        key={t.id}
        data-testid={`thread-row-${t.id}`}
        data-sidebar-role={isMain ? 'main' : 'channel'}
        title={tooltip}
        className={`group flex items-center gap-2 px-2 py-1 rounded-[var(--r-inset)] text-[13px] transition-colors cursor-pointer ${
          isSelected
            ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)] border border-[var(--border-subtle)]'
            : isMain
              ? 'text-[var(--ink-primary)] font-medium hover:bg-[var(--bg-subtle)] border border-transparent'
              : 'text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)] border border-transparent'
        }`}
        onClick={() => {
          onSelectThread(t.id)
          onNavigate('chat')
          onDismissPeek()
        }}
      >
        {isMain ? (
          <span
            className={`w-5 h-5 rounded-[var(--r-micro)] inline-flex items-center justify-center shrink-0 transition-colors ${
              isSelected
                ? 'bg-[var(--accent)] text-[var(--accent-ink)]'
                : 'bg-[var(--accent-soft)] text-[var(--accent)]'
            }`}
          >
            <Icon name="sparkle" size={12} />
          </span>
        ) : (
          <span
            className={`w-5 h-5 rounded-[var(--r-micro)] inline-flex items-center justify-center shrink-0 ${
              isFeishuDm
                ? 'bg-[var(--accent-soft)]/80 text-[var(--accent)]'
                : 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)]'
            }`}
          >
            <Icon name={isFeishu ? 'feishu' : 'globe'} size={11} />
          </span>
        )}

        <span className="flex-1 min-w-0 truncate">{item.displayTitle}</span>

        {isMain && item.statusLight === 'idle' ? (
          <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[10.5px] font-medium text-[var(--accent)] shrink-0">
            总控
          </span>
        ) : null}

        {!isMain && t.pinned && item.statusLight === 'idle' ? (
          <Icon name="pin" size={10} className="text-[var(--accent)]/80 shrink-0 group-hover:hidden" />
        ) : null}

        <StatusLightDot
          light={item.statusLight}
          title={item.statusTitle}
          testId={`thread-status-${t.id}`}
          unreadTestId={item.unread ? `thread-unread-${t.id}` : undefined}
        />

        {relTime ? (
          <span
            data-testid={`thread-time-${t.id}`}
            className={`text-[11px] font-mono ut-num text-[var(--ink-tertiary)] shrink-0 ${
              hasHoverActions ? 'group-hover:hidden group-focus-within:hidden' : ''
            }`}
          >
            {relTime}
          </span>
        ) : null}

        {hasHoverActions ? (
          <div className="hidden group-hover:flex group-focus-within:flex items-center gap-0.5 shrink-0">
            <button
              type="button"
              title={t.pinned ? '取消置顶' : '置顶核心渠道'}
              onClick={(e) => {
                e.stopPropagation()
                void actions.patchThread(t.id, { pinned: !t.pinned })
              }}
              className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--accent)]"
            >
              <Icon name="pin" size={11} />
            </button>
            {canSettleChannel ? (
              <button
                type="button"
                data-testid={`archive-thread-${t.id}`}
                title="归置（移出活跃列表）"
                onClick={(e) => {
                  e.stopPropagation()
                  void actions.patchThread(t.id, { status: 'archived' })
                }}
                className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--status-ok)] hover:bg-[var(--status-online-bg)]"
              >
                <Archive size={12} aria-hidden="true" />
              </button>
            ) : null}
          </div>
        ) : null}
      </div>
    )
  }

  const renderTopicRow = (item: SidebarThreadItem, isArchived: boolean, mainlineId?: number) => {
    const t: Thread = item.thread
    const isSelected = activeRoomId == null && activeTab === 'chat' && activeThreadId === t.id
    const isRenaming = renamingId === t.id
    const relTime = formatCompactRelativeTime(item.activityTs, nowMs)
    // #160: inside a mainline folder, name the 子事 a thread is filed under
    const subMatter =
      mainlineId != null && t.matter_id != null && t.matter_id !== mainlineId
        ? matterTitleMap.get(t.matter_id) ?? `事项 #${t.matter_id}`
        : null

    return (
      <div
        key={t.id}
        data-testid={`thread-row-${t.id}`}
        data-sidebar-role="topic"
        className={`group flex items-center gap-2 px-2 py-1 rounded-[var(--r-inset)] text-[13px] transition-colors cursor-pointer ${
          isSelected
            ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)] border border-[var(--border-subtle)]'
            : 'text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)] border border-transparent'
        }`}
        onClick={() => {
          if (isRenaming) return
          onSelectThread(t.id)
          onNavigate('chat')
          onDismissPeek()
        }}
        onDoubleClick={(e) => {
          e.stopPropagation()
          setRenameDraft(t.title || '')
          setRenamingId(t.id)
        }}
      >
        {item.statusLight !== 'idle' ? (
          <StatusLightDot
            light={item.statusLight}
            title={item.statusTitle}
            testId={`thread-status-${t.id}`}
            unreadTestId={item.unread ? `thread-unread-${t.id}` : undefined}
          />
        ) : t.pinned ? (
          <Icon name="pin" size={11} className="text-[var(--accent)] shrink-0" />
        ) : t.domain === 'personal' ? (
          <Icon name="shield" size={11} className="text-[var(--ink-tertiary)] shrink-0" />
        ) : null}

        {isRenaming ? (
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
          <span className={`flex-1 min-w-0 truncate ${isArchived ? 'opacity-70' : ''}`}>
            {item.displayTitle}
            {subMatter ? (
              <span
                data-testid={`thread-submatter-${t.id}`}
                className="ml-1.5 text-[10.5px] text-[var(--ink-tertiary)]"
              >
                · {subMatter}
              </span>
            ) : null}
          </span>
        )}

        {!isRenaming ? (
          <>
            {relTime ? (
              <span
                data-testid={`thread-time-${t.id}`}
                className="text-[11px] font-mono ut-num text-[var(--ink-tertiary)] shrink-0 group-hover:hidden group-focus-within:hidden"
              >
                {relTime}
              </span>
            ) : null}
            <div className="hidden group-hover:flex group-focus-within:flex items-center gap-0.5 shrink-0">
              {!isArchived ? (
                <button
                  type="button"
                  title="重命名对话"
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
              {!isArchived ? (
                <button
                  type="button"
                  title={t.pinned ? '取消置顶' : '置顶对话'}
                  onClick={(e) => {
                    e.stopPropagation()
                    void actions.patchThread(t.id, { pinned: !t.pinned })
                  }}
                  className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--accent)]"
                >
                  <Icon name="pin" size={11} />
                </button>
              ) : null}
              <button
                type="button"
                data-testid={isArchived ? `unarchive-thread-${t.id}` : `archive-thread-${t.id}`}
                title={isArchived ? '放回活跃列表' : '归置（移出活跃列表）'}
                aria-label={isArchived ? `放回 ${item.displayTitle}` : `归置 ${item.displayTitle}`}
                onClick={(e) => {
                  e.stopPropagation()
                  void actions.patchThread(t.id, { status: isArchived ? 'open' : 'archived' })
                }}
                className={`p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] transition-colors ${
                  isArchived
                    ? 'hover:text-[var(--accent)] hover:bg-[var(--accent-soft)]'
                    : 'hover:text-[var(--status-ok)] hover:bg-[var(--status-online-bg)]'
                }`}
              >
                {isArchived ? <Icon name="refresh" size={11} /> : <Archive size={12} aria-hidden="true" />}
              </button>
            </div>
          </>
        ) : null}
      </div>
    )
  }

  const renderTaskRow = (item: SidebarTaskItem) => {
    const isSelected =
      (selection?.kind === 'task' && selection.id === item.id) ||
      (item.thread != null && activeTab === 'chat' && activeThreadId === item.thread.id)
    const relTime = formatCompactRelativeTime(item.activityTs, nowMs)
    const hostLabel = item.task
      ? displayExecutorHost(
          item.task.node,
          item.task.node ? (nodeNameMap.get(item.task.node) ?? item.task.node) : undefined,
          localOnly,
        )
      : null
    const metaBits = [item.statusLabel, item.task?.agent, hostLabel].filter(Boolean).join(' · ')
    const canSettle =
      (!item.settled && (item.stage === 'failed' || (item.task == null && item.thread != null))) ||
      (item.settled && item.unread)
    const canUnsettle = item.settled && item.stage === 'failed' && item.manuallySettled
    const hasHoverAction = canSettle || canUnsettle

    return (
      <div
        key={item.id}
        data-testid={`sidebar-task-row-${item.id}`}
        data-task-stage={item.stage}
        data-status-light={item.statusLight}
        title={metaBits ? `${metaBits}\n${item.title}` : item.title}
        onClick={() => handleOpenTask(item)}
        className={`group flex items-center gap-2 px-2 py-1 rounded-[var(--r-inset)] text-[12.5px] transition-colors cursor-pointer ${
          isSelected
            ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)] border border-[var(--border-subtle)]'
            : item.stage === 'waiting_you'
              ? 'text-[var(--ink-primary)] font-medium hover:bg-[var(--bg-subtle)] border border-transparent'
              : 'text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)] border border-transparent'
        }`}
      >
        {/* 4-state micro status light or quiet completed indicator */}
        {item.statusLight !== 'idle' ? (
          <StatusLightDot
            light={item.statusLight}
            title={item.statusLabel}
            testId={`task-status-${item.id}`}
          />
        ) : (
          <span
            data-testid={`task-status-${item.id}`}
            data-status="idle"
            title={item.statusLabel}
            className="inline-flex items-center justify-center w-2.5 h-2.5 shrink-0"
          >
            {item.stage === 'done' && item.task?.status !== 'cancelled' ? (
              <Icon name="check" size={11} className="text-[var(--status-ok)]/85" />
            ) : item.stage === 'failed' ? (
              <span className="w-1.5 h-1.5 rounded-full bg-[var(--status-danger)]/55" />
            ) : item.stage === 'queued' ? (
              <span className="w-[7px] h-[7px] rounded-full border-[1.5px] border-[var(--ink-tertiary)]/75" />
            ) : (
              <span className="w-1.5 h-1.5 rounded-full bg-[var(--ink-tertiary)]/50" />
            )}
          </span>
        )}

        <span className={`flex-1 min-w-0 truncate ${item.settled && !item.unread ? 'opacity-75' : ''}`}>
          {item.title}
        </span>

        {item.stage === 'waiting_you' ? (
          <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--status-pending-bg)] text-[10.5px] font-medium text-[var(--status-warn)] shrink-0">
            等你
          </span>
        ) : null}

        {relTime ? (
          <span
            data-testid={`task-time-${item.id}`}
            className={`text-[11px] font-mono ut-num text-[var(--ink-tertiary)] shrink-0 ${
              hasHoverAction ? 'group-hover:hidden group-focus-within:hidden' : ''
            }`}
          >
            {relTime}
          </span>
        ) : null}

        {hasHoverAction ? (
          <div className="hidden group-hover:flex group-focus-within:flex items-center gap-0.5 shrink-0">
            {canSettle ? (
              <button
                type="button"
                data-testid={`settle-task-${item.id}`}
                title="归置（沉底移出活跃区）"
                aria-label={`归置任务 ${item.title}`}
                onClick={(e) => {
                  e.stopPropagation()
                  handleSettleTask(item)
                }}
                className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--status-ok)] hover:bg-[var(--status-online-bg)] transition-colors"
              >
                <Archive size={12} aria-hidden="true" />
              </button>
            ) : null}
            {canUnsettle ? (
              <button
                type="button"
                data-testid={`unsettle-task-${item.id}`}
                title="放回活跃列表"
                aria-label={`放回任务 ${item.title}`}
                onClick={(e) => {
                  e.stopPropagation()
                  handleUnsettleTask(item)
                }}
                className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--accent)] hover:bg-[var(--accent-soft)] transition-colors"
              >
                <Icon name="refresh" size={11} />
              </button>
            ) : null}
          </div>
        ) : null}
      </div>
    )
  }

  const openSpecialistsConfig = useCallback(() => {
    onOpenSettings?.('config', { configFile: 'specialists.yaml' })
    onDismissPeek()
  }, [onDismissPeek, onOpenSettings])

  const renderSpecialistRow = (item: SidebarSpecialistItem) => {
    const sp = item.specialist
    const isSelected =
      activeRoomId == null &&
      activeTab === 'chat' &&
      activeThreadId != null &&
      item.threads.some((t) => t.thread.id === activeThreadId)
    const relTime = formatCompactRelativeTime(item.activityTs, nowMs)
    const domainTag = sp.domain === 'personal' ? '私人域' : '工作域'
    const modeTag = sp.readonly ? '只读' : '可写'
    const tooltip = `${sp.name}（${modeTag} · ${domainTag}）${sp.description ? `\n${sp.description}` : ''}`

    return (
      <div
        key={sp.id}
        data-testid={`specialist-row-${sp.id}`}
        data-sidebar-role="specialist"
        title={tooltip}
        onClick={() => {
          onOpenSpecialist?.(sp)
          onDismissPeek()
        }}
        className={`group flex items-center gap-2 px-2 py-1 rounded-[var(--r-inset)] text-[13px] transition-colors cursor-pointer ${
          isSelected
            ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)] border border-[var(--border-subtle)]'
            : 'text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)] border border-transparent'
        }`}
      >
        <span
          className={`w-5 h-5 rounded-[var(--r-micro)] inline-flex items-center justify-center shrink-0 ${
            isSelected
              ? 'bg-[var(--accent-soft)] text-[var(--accent)]'
              : 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)]'
          }`}
        >
          <Icon name={sp.readonly ? 'shield' : 'sliders'} size={11} />
        </span>

        <span className="flex-1 min-w-0 truncate">{sp.name}</span>

        {item.statusLight === 'idle' ? (
          <span
            className={`px-1.5 py-0.5 rounded-[var(--r-micro)] text-[10px] shrink-0 group-hover:hidden group-focus-within:hidden ${
              sp.readonly
                ? 'bg-[var(--bg-subtle)] text-[var(--ink-tertiary)]'
                : 'bg-[var(--status-pending-bg)] text-[var(--status-warn)]'
            }`}
          >
            {modeTag}
          </span>
        ) : (
          <StatusLightDot
            light={item.statusLight}
            title={item.statusTitle}
            testId={`specialist-status-${sp.id}`}
            unreadTestId={item.unread ? `specialist-unread-${sp.id}` : undefined}
          />
        )}

        {relTime ? (
          <span
            data-testid={`specialist-time-${sp.id}`}
            className="text-[11px] font-mono ut-num text-[var(--ink-tertiary)] shrink-0 group-hover:hidden group-focus-within:hidden"
          >
            {relTime}
          </span>
        ) : null}

        <div className="hidden group-hover:flex group-focus-within:flex items-center gap-0.5 shrink-0">
          <button
            type="button"
            data-testid={`specialist-new-thread-${sp.id}`}
            title={`和「${sp.name}」新开一段对话`}
            aria-label={`和 ${sp.name} 新开一段对话`}
            onClick={(e) => {
              e.stopPropagation()
              onOpenSpecialist?.(sp, { forceNew: true })
              onDismissPeek()
            }}
            className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--accent)] hover:bg-[var(--accent-soft)]"
          >
            <Icon name="plus" size={11} />
          </button>
        </div>
      </div>
    )
  }

  const hasAnyTopics = partition.topicThreads.length > 0 || partition.archivedThreads.length > 0
  const hasAnyTasks = partition.activeTasks.length > 0 || partition.completedTasks.length > 0
  const visibility = resolveSidebarVisibility(workbenchMode, {
    hasActiveTasks: hasAnyTasks,
    hasRooms: rooms.length > 0,
    hasSpecialists: partition.specialistItems.length > 0 || partition.orphanSpecialistThreads.length > 0,
  })

  return (
    <div
      data-workbench-mode={workbenchMode}
      className="h-full min-h-0 overflow-hidden flex flex-col bg-[var(--bg-rail)] select-none"
    >
      {/* Search / Command trigger */}
      <div className="shrink-0 px-2.5 pt-2.5 pb-1.5">
        <button
          type="button"
          data-testid="open-cmd-palette"
          onClick={onOpenCommandPalette}
          className="w-full flex items-center gap-2 px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)]/80 hover:border-[var(--border-strong)] text-[13px] text-[var(--ink-secondary)] transition-colors"
        >
          <Icon name="search" size={14} />
          <span className="flex-1 text-left">快速跳转…</span>
          <kbd className="ut-kbd">⌘K</kbd>
        </button>
      </div>

      {/* Primary 4-Tab Nav (strictly unchanged: 对话 · 办事 · 回看 · 自己) */}
      <nav data-motion-group className="shrink-0 px-2 flex flex-col gap-0.5" aria-label="主导航">
        {NAV_ITEMS.map((item) => {
          const active = activeRoomId == null && activeTab === item.id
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

      {/* ── SECTION 1: 核心入口（固定置顶，不被滚动冲散） ── */}
      {pairing && (partition.mainThread || partition.coreChannels.length > 0) ? (
        <section
          data-testid="sidebar-core-section"
          aria-label="核心入口"
          className="shrink-0 mt-2 pt-2 px-2 border-t border-[var(--border-subtle)] flex flex-col gap-0.5"
        >
          <div className="px-2 pb-0.5 flex items-center justify-between text-[11px] font-medium text-[var(--ink-tertiary)]">
            <span>核心入口</span>
          </div>
          {partition.mainThread ? renderCoreRow(partition.mainThread) : null}
          {partition.coreChannels.length > 0 ? (
            <div
              data-testid="sidebar-core-channels"
              className="mt-0.5 flex flex-col gap-0.5 max-h-[112px] overflow-y-auto"
            >
              <div className="px-2 pt-0.5 text-[10.5px] text-[var(--ink-tertiary)]">
                核心渠道
              </div>
              {partition.coreChannels.map((ch) => renderCoreRow(ch))}
            </div>
          ) : null}
        </section>
      ) : null}

      {/* ── SECTION 1.5: 专项幕僚（PD-05 #189，轻声明式频道直连 + 快捷跳配置） ── */}
      {pairing && visibility.showSpecialists ? (
        <section
          data-testid="sidebar-specialists-section"
          aria-label="专项幕僚"
          className="shrink-0 max-h-[20%] mt-1.5 pt-1.5 border-t border-[var(--border-subtle)] flex flex-col"
        >
          <div className="shrink-0 px-3 pb-1 flex items-center justify-between gap-1">
            <button
              type="button"
              data-testid="sidebar-specialists-toggle"
              aria-expanded={!specialistsCollapsed}
              onClick={() => setSpecialistsCollapsed((v) => !v)}
              className="flex-1 min-w-0 flex items-center gap-1.5 text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] transition-colors"
            >
              <Icon name={specialistsCollapsed ? 'chevron' : 'chevronDown'} size={10} className="shrink-0" />
              <span className="font-medium truncate">专项幕僚</span>
              {partition.specialistItems.length > 0 ? (
                <span className="text-[11px] font-mono ut-num text-[var(--ink-tertiary)]">
                  {partition.specialistItems.length}
                </span>
              ) : null}
            </button>
            <button
              type="button"
              data-testid="sidebar-specialists-config-btn"
              onClick={openSpecialistsConfig}
              title="管理专项幕僚（specialists.yaml）"
              aria-label="管理专项幕僚"
              className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] shrink-0"
            >
              <Icon name="plus" size={13} />
            </button>
          </div>

          {!specialistsCollapsed ? (
            <div className="flex-1 min-h-0 overflow-y-auto px-2 pb-1 flex flex-col gap-0.5">
              {partition.specialistItems.map((item) => renderSpecialistRow(item))}
              {partition.orphanSpecialistThreads.map((item) => renderTopicRow(item, false))}
              <button
                type="button"
                data-testid="sidebar-new-specialist"
                onClick={openSpecialistsConfig}
                className="w-full px-2 py-1 rounded-[var(--r-inset)] text-left flex items-center gap-1.5 text-[12px] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
              >
                <Icon name="plus" size={11} className="shrink-0" />
                <span className="truncate">新建专项角色</span>
              </button>
            </div>
          ) : null}
        </section>
      ) : null}

      {/* ── SECTION 1.75: 协作作战室（多 Agent 并行攻坚空间，v0.27） ── */}
      {pairing && visibility.showRooms ? (
        <section
          data-testid="sidebar-rooms-section"
          aria-label="协作作战室"
          className="shrink-0 max-h-[20%] mt-1.5 pt-1.5 border-t border-[var(--border-subtle)] flex flex-col"
        >
          <div className="shrink-0 px-3 pb-1 flex items-center justify-between gap-1">
            <button
              type="button"
              data-testid="sidebar-rooms-toggle"
              aria-expanded={!roomsCollapsed}
              onClick={() => setRoomsCollapsed((v) => !v)}
              className="flex-1 min-w-0 flex items-center gap-1.5 text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] transition-colors"
            >
              <Icon name={roomsCollapsed ? 'chevron' : 'chevronDown'} size={10} className="shrink-0" />
              <span className="font-medium truncate">协作作战室</span>
              {rooms.length > 0 ? (
                <span className="text-[11px] font-mono ut-num text-[var(--ink-tertiary)]">
                  {rooms.length}
                </span>
              ) : null}
            </button>
            {onCreateRoom ? (
              <button
                type="button"
                data-testid="sidebar-new-room"
                onClick={() => {
                  onCreateRoom()
                  onDismissPeek()
                }}
                title="新建多 Agent 协同作战室"
                aria-label="新建作战室"
                className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] shrink-0"
              >
                <Icon name="plus" size={13} />
              </button>
            ) : null}
          </div>

          {!roomsCollapsed ? (
            <div className="flex-1 min-h-0 overflow-y-auto px-2 pb-1 flex flex-col gap-0.5">
              {rooms
                .filter((r) => {
                  const q = threadQuery.trim().toLowerCase()
                  if (!q) return true
                  return r.title.toLowerCase().includes(q) || (r.goal?.toLowerCase().includes(q) ?? false)
                })
                .map((room) => {
                  const isSelected = activeRoomId === room.id
                  const roomLight: SidebarStatusLight = room.participants.some((p) => p.status === 'error')
                    ? 'error'
                    : room.participants.some((p) => p.status === 'waiting')
                      ? 'waiting'
                      : room.participants.some((p) => p.status === 'working')
                        ? 'running'
                        : 'idle'
                  return (
                    <button
                      key={room.id}
                      type="button"
                      data-testid={`sidebar-room-row-${room.id}`}
                      onClick={() => {
                        onSelectRoom?.(room.id)
                        onDismissPeek()
                      }}
                      title={room.goal ? `${room.title}\n${room.goal}` : room.title}
                      className={`group w-full flex items-center gap-2 px-2 py-1 rounded-[var(--r-inset)] text-[13px] text-left transition-colors ${
                        isSelected
                          ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)] border border-[var(--border-subtle)]'
                          : 'text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)] border border-transparent'
                      }`}
                    >
                      <span
                        className={`w-5 h-5 rounded-[var(--r-micro)] inline-flex items-center justify-center shrink-0 ${
                          isSelected
                            ? 'bg-[var(--accent-soft)] text-[var(--accent)]'
                            : 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)]'
                        }`}
                      >
                        <Users size={11} />
                      </span>
                      <span className="flex-1 min-w-0 truncate">{room.title}</span>
                      <StatusLightDot
                        light={roomLight}
                        title={roomLight === 'running' ? '成员推进中' : roomLight === 'waiting' ? '等待介入' : roomLight === 'error' ? '成员异常' : null}
                        testId={`room-status-${room.id}`}
                      />
                      <span className="text-[11px] font-mono ut-num text-[var(--ink-tertiary)] shrink-0">
                        {room.participants.length}
                      </span>
                    </button>
                  )
                })}
              {onCreateRoom ? (
                <button
                  type="button"
                  data-testid="sidebar-create-room-btn"
                  onClick={() => {
                    onCreateRoom()
                    onDismissPeek()
                  }}
                  className="w-full px-2 py-1 rounded-[var(--r-inset)] text-left flex items-center gap-1.5 text-[12px] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
                >
                  <Icon name="plus" size={11} className="shrink-0" />
                  <span className="truncate">新建作战室</span>
                </button>
              ) : null}
            </div>
          ) : null}
        </section>
      ) : null}

      {/* ── SECTION 2: 话题与主线（原「最近对话」瘦身，独立滚动） ── */}
      <section
        data-testid="sidebar-topics-section"
        aria-label="话题与主线"
        className="mt-2 pt-2 border-t border-[var(--border-subtle)] flex-1 min-h-0 flex flex-col"
      >
        <div className="shrink-0 px-3 pb-1 flex items-center justify-between gap-1">
          <span className="text-xs font-medium text-[var(--ink-tertiary)]">话题与主线</span>
          <div ref={newMenuRef} className="relative flex items-center gap-0.5">
            <button
              type="button"
              data-testid="sidebar-new-thread"
              onClick={() => {
                onNewThread('work')
                onDismissPeek()
              }}
              title="新建工作对话 (⌘N)"
              className="p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)]"
            >
              <Icon name="plus" size={14} />
            </button>
            <button
              type="button"
              data-testid="sidebar-new-thread-menu"
              onClick={() => setNewMenuOpen((v) => !v)}
              title="选择新建工作或私人对话"
              className="p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)]"
            >
              <Icon name="chevronDown" size={12} />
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

        {/* Compact Sidebar Filter + Group Mode Toggle */}
        {pairing && (allThreads.length > 0 || tasks.length > 0) ? (
          <div className="shrink-0 px-2.5 pb-1.5 flex items-center gap-1.5">
            <div className="flex-1 min-w-0 flex items-center gap-1.5 px-2 py-1 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)]/70 focus-within:border-[var(--accent)]">
              <Icon name="search" size={12} className="text-[var(--ink-tertiary)] shrink-0" />
              <input
                type="text"
                data-testid="sidebar-thread-search"
                value={threadQuery}
                onChange={(e) => setThreadQuery(e.target.value)}
                placeholder="筛选话题或任务…"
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
            <button
              type="button"
              data-testid="toggle-group-by-matter"
              aria-pressed={groupByMatter}
              onClick={() => setGroupByMatter((v) => !v)}
              title={groupByMatter ? '当前按主线（Project）分组，点击切回按时间' : '当前按时间排序，点击按主线（Project）分组'}
              className={`shrink-0 px-2 py-1 rounded-[var(--r-micro)] border text-xs transition-colors ${
                groupByMatter
                  ? 'border-[var(--accent)]/40 bg-[var(--accent-soft)] text-[var(--accent)] font-medium'
                  : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
              }`}
            >
              {groupByMatter ? '按主线' : '按时间'}
            </button>
          </div>
        ) : null}

        <div className="flex-1 min-h-0 overflow-y-auto px-2 pb-2 flex flex-col gap-0.5">
          {!pairing ? (
            <div className="px-2.5 py-3 text-xs text-[var(--ink-tertiary)]">配对主节点后显示对话列表</div>
          ) : !hasAnyTopics ? (
            <div className="px-2.5 py-2.5 text-xs text-[var(--ink-tertiary)]">
              {threadQuery ? '没有匹配的话题' : '暂无话题，点击上方 + 新建讨论'}
            </div>
          ) : (
            <>
              {groupByMatter ? (
                groupedTopics.groups.length > 0 ? (
                  <>
                    {groupedTopics.pinned.map((rec) => renderTopicRow(rec.meta, false))}
                    {groupedTopics.groups.map((g) => {
                      const collapsed = Boolean(collapsedGroups[g.key])
                      const isActiveMatter = activeTab === 'work' && activeMatterId === String(g.matterId)
                      return (
                        <div key={g.key} className="mt-1">
                          <div
                            className={`group flex items-center gap-0.5 px-1 py-0.5 rounded-[var(--r-micro)] border-l-2 transition-colors ${
                              isActiveMatter
                                ? 'border-l-[var(--accent)] bg-[var(--accent-soft)]/55 text-[var(--accent)]'
                                : 'border-l-transparent text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]/70'
                            }`}
                          >
                            <button
                              type="button"
                              data-testid={`matter-group-collapse-${g.matterId}`}
                              aria-label={collapsed ? `展开 ${g.label}` : `折叠 ${g.label}`}
                              aria-expanded={!collapsed}
                              onClick={() => setCollapsedGroups((prev) => ({ ...prev, [g.key]: !prev[g.key] }))}
                              className="p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] shrink-0"
                            >
                              <Icon name={collapsed ? 'chevron' : 'chevronDown'} size={10} />
                            </button>
                            <button
                              type="button"
                              data-testid={`matter-group-open-${g.matterId}`}
                              title={`打开主线：${g.label}`}
                              onClick={() => {
                                onOpenMatter?.(String(g.matterId))
                                onDismissPeek()
                              }}
                              className={`flex-1 min-w-0 py-0.5 text-left text-xs font-medium truncate transition-colors ${
                                isActiveMatter
                                  ? 'text-[var(--accent)]'
                                  : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
                              }`}
                            >
                              {g.label}
                            </button>
                            <span className="text-[11px] text-[var(--ink-tertiary)] font-mono ut-num px-1 shrink-0">
                              {g.items.length}
                            </span>
                            <button
                              type="button"
                              data-testid={`matter-group-new-thread-${g.matterId}`}
                              title={`在「${g.label}」下新建对话`}
                              aria-label={`在 ${g.label} 下新建对话`}
                              onClick={(e) => {
                                e.stopPropagation()
                                onNewThread({ matterId: g.matterId, domain: g.domain })
                                onDismissPeek()
                              }}
                              className="opacity-0 group-hover:opacity-100 focus:opacity-100 p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--accent)] hover:bg-[var(--bg-surface)] transition-opacity shrink-0"
                            >
                              <Icon name="plus" size={11} />
                            </button>
                          </div>
                          {!collapsed ? (
                            <div className="mt-0.5 flex flex-col gap-0.5 pl-1.5">
                              {g.items.map((rec) => renderTopicRow(rec.meta, false, g.matterId))}
                            </div>
                          ) : null}
                        </div>
                      )
                    })}
                    {groupedTopics.ungrouped.length > 0 ? (
                      <div className="mt-1">
                        <button
                          type="button"
                          onClick={() => setCollapsedGroups((prev) => ({ ...prev, ungrouped: !prev.ungrouped }))}
                          className="w-full px-2 py-1 flex items-center gap-1.5 text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] transition-colors"
                        >
                          <Icon name={collapsedGroups.ungrouped ? 'chevron' : 'chevronDown'} size={10} className="shrink-0" />
                          <span className="truncate flex-1 text-left">日常话题</span>
                          <span className="text-[11px] font-mono ut-num">{groupedTopics.ungrouped.length}</span>
                        </button>
                        {!collapsedGroups.ungrouped ? (
                          <div className="flex flex-col gap-0.5 pl-1.5">
                            {groupedTopics.ungrouped.map((rec) => renderTopicRow(rec.meta, false))}
                          </div>
                        ) : null}
                      </div>
                    ) : null}
                  </>
                ) : (
                  <>
                    <div
                      data-testid="sidebar-matter-group-empty-hint"
                      className="px-2 py-1 text-xs text-[var(--ink-tertiary)]"
                    >
                      暂无归属主线的对话，可在办事视图发起，或在对话顶部挂到主线
                    </div>
                    {partition.topicThreads.map((item) => renderTopicRow(item, false))}
                  </>
                )
              ) : (
                partition.topicThreads.map((item) => renderTopicRow(item, false))
              )}

              {partition.archivedThreads.length > 0 ? (
                <div className="mt-2 pt-1.5 border-t border-[var(--border-subtle)]/70">
                  <button
                    type="button"
                    data-testid="toggle-archived-threads"
                    onClick={() => setShowArchived((v) => !v)}
                    className="w-full px-2 py-1 flex items-center gap-1.5 text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] transition-colors"
                  >
                    <Icon name={showArchived ? 'chevronDown' : 'chevron'} size={10} />
                    <span>已归置（{partition.archivedThreads.length}）</span>
                  </button>
                  {showArchived ? (
                    <div className="mt-0.5 flex flex-col gap-0.5">
                      {partition.archivedThreads.map((item) => renderTopicRow(item, true))}
                    </div>
                  ) : null}
                </div>
              ) : null}
            </>
          )}
        </div>
      </section>

      {/* ── SECTION 3: 干活线程（独立折叠区，参考 Cindy/Orca） ── */}
      {pairing && visibility.showTasks ? (
        <section
          data-testid="sidebar-tasks-section"
          aria-label="干活线程"
          className="shrink-0 max-h-[26%] border-t border-[var(--border-subtle)] flex flex-col"
        >
          <button
            type="button"
            data-testid="sidebar-tasks-toggle"
            aria-expanded={!tasksCollapsed}
            onClick={() => setTasksCollapsed((v) => !v)}
            className="shrink-0 w-full px-3 py-1.5 flex items-center gap-1.5 text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] transition-colors"
          >
            <Icon name={tasksCollapsed ? 'chevron' : 'chevronDown'} size={10} className="shrink-0" />
            <span className="font-medium">干活线程</span>
            <span className="ml-auto flex items-center gap-1 shrink-0">
              {partition.counts.waitingTasks > 0 ? (
                <span className="px-1.5 py-0.5 rounded-full text-[10.5px] font-medium ut-num bg-[var(--status-pending-bg)] text-[var(--status-warn)]">
                  等你 {partition.counts.waitingTasks}
                </span>
              ) : null}
              {partition.counts.errorTasks > 0 ? (
                <span className="px-1.5 py-0.5 rounded-full text-[10.5px] font-medium ut-num bg-[var(--status-danger-bg)] text-[var(--status-danger)]">
                  失败 {partition.counts.errorTasks}
                </span>
              ) : null}
              {partition.counts.runningTasks > 0 ? (
                <span className="px-1.5 py-0.5 rounded-full text-[10.5px] font-medium ut-num bg-[var(--status-online-bg)] text-[var(--status-ok)]">
                  {partition.counts.runningTasks} 运行
                </span>
              ) : null}
              {partition.counts.waitingTasks === 0 &&
              partition.counts.runningTasks === 0 &&
              partition.counts.errorTasks === 0 &&
              partition.completedTasks.length > 0 ? (
                <span className="text-[11px] font-mono ut-num text-[var(--ink-tertiary)]">
                  {partition.completedTasks.length}
                </span>
              ) : null}
            </span>
          </button>

          {!tasksCollapsed ? (
            <div className="flex-1 min-h-0 overflow-y-auto px-2 pb-2 flex flex-col gap-0.5">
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

              {!hasAnyTasks ? (
                <div className="px-2 py-1 text-xs text-[var(--ink-tertiary)]">
                  {threadQuery ? '没有匹配的后台任务' : '暂无后台干活线程'}
                </div>
              ) : (
                <>
                  {partition.activeTasks.map((item) => renderTaskRow(item))}

                  {partition.completedTasks.length > 0 ? (
                    <div className={partition.activeTasks.length > 0 ? 'mt-1 pt-1 border-t border-[var(--border-subtle)]/70' : ''}>
                      <button
                        type="button"
                        data-testid="toggle-completed-tasks"
                        aria-expanded={showCompletedTasks}
                        onClick={() => setShowCompletedTasks((v) => !v)}
                        className="w-full px-2 py-1 flex items-center gap-1.5 text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] transition-colors"
                      >
                        <Icon name={showCompletedTasks ? 'chevronDown' : 'chevron'} size={10} />
                        <span>已完成（{partition.completedTasks.length}）</span>
                        {partition.counts.unreadCompletedTasks > 0 ? (
                          <span
                            title={`${partition.counts.unreadCompletedTasks} 项已完成任务未读`}
                            className="ml-auto w-1.5 h-1.5 rounded-full bg-[var(--accent)] shrink-0"
                          />
                        ) : null}
                      </button>
                      {showCompletedTasks ? (
                        <div className="mt-0.5 flex flex-col gap-0.5">
                          {partition.completedTasks.map((item) => renderTaskRow(item))}
                        </div>
                      ) : null}
                    </div>
                  ) : null}
                </>
              )}
            </div>
          ) : null}
        </section>
      ) : null}

      {/* Footer: Local Always-On Service & Executor Strip + Settings */}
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
            title="切回专业工作台视图，展开专项幕僚、作战室与主节点状态"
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
