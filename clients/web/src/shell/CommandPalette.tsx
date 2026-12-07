import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react'
import type { Project } from '../../../../protocol/api/entities.ts'
import type { Room } from '../../../../protocol/api/rooms.ts'
import { SearchRes, type SearchHit, type SearchScope } from '../../../../protocol/api/search.ts'
import { isComposingKey } from '../../../shared/src/render/ime.ts'
import { conn, store, useConn } from '../conn/client.ts'
import { Icon, type IconName } from '../lib/icons.tsx'
import { matterStatusMeta } from '../lib/matter-detail.ts'
import { MotionIndicator } from '../lib/motion.ts'
import type { SpecialistProfile } from '../lib/sidebar-topology.ts'
import { capsuleStage } from '../lib/task-capsule.ts'
import { useTheme } from '../lib/theme.ts'
import {
  dispatchWorkTab,
  highlightMatchSegments,
  loadRecentVisited,
  parseSearchHitRef,
  parseSearchPrefix,
  recordRecentVisited,
  type InspectorSelection,
  type NavTab,
  type PaletteScope,
  type RecentVisitedItem,
  type SettingsPane,
} from '../lib/workbench.ts'
import { useList } from '../store/hooks.ts'
import { dispatchOpenKb } from '../views/kb/kb-helpers.ts'

type CmdItem = {
  id: string
  group: string
  label: string
  snippet?: string
  hint?: string
  icon: IconName
  run: () => void
}

const SCOPE_CHIPS: { id: Exclude<PaletteScope, 'actions'>; label: string; prefix?: string }[] = [
  { id: 'all', label: '全部' },
  { id: 'messages', label: '消息' },
  { id: 'pages', label: '记忆库' },
  { id: 'kb', label: '资料原件' },
  { id: 'tasks', label: 'Agent 线程', prefix: '#' },
  { id: 'matters', label: '事项' },
  { id: 'rooms', label: '角色', prefix: '@' },
]

const SCOPE_BADGE_LABEL: Record<PaletteScope, string> = {
  all: '全部',
  messages: '消息',
  pages: '记忆库',
  kb: '资料原件',
  tasks: '# Agent 线程',
  matters: '事项',
  rooms: '@ 专项角色',
  actions: '> 动作',
}

function HighlightText({ text, query }: { text: string; query: string }) {
  const segs = useMemo(() => highlightMatchSegments(text, query), [text, query])
  return (
    <>
      {segs.map((s, i) =>
        s.match ? (
          <mark
            key={i}
            className="bg-[var(--accent-soft)] text-[var(--accent)] rounded-[2px] px-0.5 font-medium"
          >
            {s.text}
          </mark>
        ) : (
          <span key={i}>{s.text}</span>
        ),
      )}
    </>
  )
}

function hitIcon(kind: string): IconName {
  switch (kind) {
    case 'message':
      return 'chat'
    case 'page':
    case 'kb':
    case 'kb_doc':
      return 'book'
    case 'task':
      return 'tasks'
    case 'matter':
      return 'work'
    case 'room':
    case 'room_message':
      return 'globe'
    default:
      return 'search'
  }
}

function hitKindLabel(kind: string): string {
  switch (kind) {
    case 'message':
      return '消息'
    case 'thread':
      return '对话'
    case 'page':
      return '记忆库'
    case 'kb':
    case 'kb_doc':
      return '资料原件'
    case 'task':
      return '任务'
    case 'matter':
      return '事项'
    case 'approval':
      return '审批'
    case 'event':
      return '事件'
    case 'room':
      return '作战室'
    case 'room_message':
      return '作战室消息'
    default:
      return kind
  }
}

function recentIcon(kind: RecentVisitedItem['kind']): IconName {
  switch (kind) {
    case 'thread':
      return 'thread'
    case 'room':
      return 'globe'
    case 'matter':
      return 'work'
    case 'task':
      return 'tasks'
    case 'page':
      return 'book'
  }
}

function recentHint(kind: RecentVisitedItem['kind']): string {
  switch (kind) {
    case 'thread':
      return '对话'
    case 'room':
      return '作战室'
    case 'matter':
      return '事项'
    case 'task':
      return '任务'
    case 'page':
      return '记忆库'
  }
}

export function CommandPalette({
  open,
  onClose,
  onNavigate,
  onSelectThread,
  onOpenTaskThread,
  onOpenWaiting,
  onNewThread,
  onCreateProject,
  onNewProjectThread,
  onOpenMatter,
  onToggleSidebar,
  onToggleInspector,
  onOpenSettings,
  rooms = [],
  specialists = [],
  onSelectRoom,
  onCreateRoom,
  onOpenSpecialist,
  onSelect,
  onOpenTriage,
  onOpenFile,
}: {
  open: boolean
  onClose: () => void
  onNavigate: (tab: NavTab) => void
  onSelectThread: (threadId: string) => void
  onOpenTaskThread?: (taskId: string, threadId: string | null) => void
  onOpenWaiting?: () => void
  onNewThread: (domain?: 'work' | 'personal') => void
  onCreateProject?: () => void
  onNewProjectThread?: (project: Project) => void
  onOpenMatter?: (id: string) => void
  onToggleSidebar: () => void
  onToggleInspector: () => void
  onOpenSettings: (pane: SettingsPane) => void
  rooms?: readonly Room[]
  specialists?: readonly SpecialistProfile[]
  onSelectRoom?: (roomId: string) => void
  onCreateRoom?: () => void
  onOpenSpecialist?: (sp: SpecialistProfile) => void
  onSelect?: (sel: InspectorSelection) => void
  onOpenTriage?: () => void
  onOpenFile?: (path: string) => void
}) {
  const dlgRef = useRef<HTMLDialogElement>(null)
  const inputRef = useRef<HTMLInputElement>(null)
  const listRef = useRef<HTMLDivElement>(null)
  const listId = useId()
  const connState = useConn()

  const [query, setQuery] = useState('')
  const [scope, setScope] = useState<PaletteScope>('all')
  const [includeLegacyKb, setIncludeLegacyKb] = useState(false)
  const [idx, setIdx] = useState(0)
  const [recentItems, setRecentItems] = useState<RecentVisitedItem[]>([])
  const [serverHits, setServerHits] = useState<SearchHit[]>([])
  const [searching, setSearching] = useState(false)
  const [searchError, setSearchError] = useState<string | null>(null)
  const reqSeqRef = useRef(0)

  const { resolved, toggle } = useTheme()

  const projects = useList(store, 'project', (r) => r.data.status === 'active')
  const threads = useList(store, 'thread', (r) => r.data.status !== 'archived')
  const matters = useList(store, 'matter', (r) => r.data.status === 'open' || r.data.status === 'active')
  const tasks = useList(store, 'task')

  // Layout effect: reset query/scope before first painted frame and refresh Recent history.
  useLayoutEffect(() => {
    const d = dlgRef.current
    if (!d) return
    if (open) {
      setQuery('')
      setScope('all')
      setIncludeLegacyKb(false)
      setIdx(0)
      setServerHits([])
      setSearching(false)
      setSearchError(null)
      setRecentItems(loadRecentVisited())
      if (!d.open) d.showModal()
      inputRef.current?.focus()
    } else if (d.open) {
      d.close()
    }
  }, [open])

  // Debounced (180ms) server full-text search against GET /api/v1/search?q=&scope=&limit=20
  useEffect(() => {
    const cleanQ = query.trim()
    if (!open || connState.s !== 'live' || scope === 'actions' || cleanQ.length < 2) {
      setServerHits([])
      setSearching(false)
      setSearchError(null)
      return
    }
    const reqId = ++reqSeqRef.current
    const serverScope: SearchScope = scope
    setSearching(true)
    setSearchError(null)

    const timer = window.setTimeout(() => {
      void conn
        .request('GET', '/api/v1/search', {
          query: {
            q: cleanQ,
            scope: serverScope,
            limit: '20',
            ...(serverScope === 'kb' ? { include_legacy: includeLegacyKb ? '1' : '0' } : {}),
          },
        })
        .then((res) => {
          if (reqSeqRef.current !== reqId) return
          if (res.status >= 200 && res.status < 300) {
            const parsed = SearchRes.safeParse(res.body)
            if (parsed.success) {
              setServerHits(parsed.data.hits)
              setSearchError(null)
            } else {
              setServerHits([])
            }
          } else if (res.status === 404 || res.status === 501) {
            // Gracefully degrade on older Hub builds without /api/v1/search
            setServerHits([])
            setSearchError(null)
          } else {
            setServerHits([])
            setSearchError(`搜索服务暂不可用（${res.status}）`)
          }
        })
        .catch(() => {
          if (reqSeqRef.current !== reqId) return
          setServerHits([])
          setSearchError('连接中断，仅展示本地匹配')
        })
        .finally(() => {
          if (reqSeqRef.current === reqId) setSearching(false)
        })
    }, 180)

    return () => {
      window.clearTimeout(timer)
    }
  }, [open, query, scope, includeLegacyKb, connState.s])

  const openHit = (hit: SearchHit) => {
    const parsed = parseSearchHitRef(hit.ref)
    const kind = parsed?.kind ?? hit.kind
    const id = parsed?.id ?? hit.id
    if (kind === 'thread' || kind === 'message') {
      recordRecentVisited({ kind: 'thread', id, title: hit.title })
      onSelectThread(id)
      onNavigate('chat')
    } else if (kind === 'room' || kind === 'room_message') {
      recordRecentVisited({ kind: 'room', id, title: hit.title })
      onSelectRoom?.(id)
    } else if (kind === 'matter') {
      recordRecentVisited({ kind: 'matter', id, title: hit.title })
      if (onOpenMatter) onOpenMatter(id)
      else {
        dispatchWorkTab('matters')
        onNavigate('work')
      }
    } else if (kind === 'task') {
      recordRecentVisited({ kind: 'task', id, title: hit.title })
      if (onOpenTaskThread) {
        const th = threads.find((r) => r.data.task_id === id || r.data.lane === `task:${id}`)?.data
        onOpenTaskThread(id, th?.id ?? null)
      } else {
        onSelect?.({ kind: 'task', id })
        dispatchWorkTab('tasks')
        onNavigate('work')
      }
    } else if (kind === 'page') {
      recordRecentVisited({ kind: 'page', id, title: hit.title })
      if (onOpenFile) onOpenFile(id)
      else onOpenSettings('memory')
    } else if (kind === 'kb' || kind === 'kb_doc') {
      onNavigate('reflect')
      dispatchOpenKb({ artifactId: id })
    } else if (kind === 'approval') {
      onSelect?.({ kind: 'approval', id })
      dispatchWorkTab('approvals')
      onNavigate('work')
    }
  }

  const openRecent = (rec: RecentVisitedItem) => {
    recordRecentVisited(rec)
    if (rec.kind === 'thread') {
      onSelectThread(rec.id)
      onNavigate('chat')
    } else if (rec.kind === 'room') {
      onSelectRoom?.(rec.id)
    } else if (rec.kind === 'matter') {
      if (onOpenMatter) onOpenMatter(rec.id)
      else {
        dispatchWorkTab('matters')
        onNavigate('work')
      }
    } else if (rec.kind === 'task') {
      if (onOpenTaskThread) {
        const th = threads.find((r) => r.data.task_id === rec.id || r.data.lane === `task:${rec.id}`)?.data
        onOpenTaskThread(rec.id, th?.id ?? null)
      } else {
        onSelect?.({ kind: 'task', id: rec.id })
        dispatchWorkTab('tasks')
        onNavigate('work')
      }
    } else if (rec.kind === 'page') {
      if (onOpenFile) onOpenFile(rec.id)
      else onOpenSettings('memory')
    }
  }

  const staticCommands = useMemo<CmdItem[]>(() => {
    const base: CmdItem[] = [
      { id: 'nav-chat', group: '工作台', label: '前往 对话', hint: '⌘1', icon: 'chat', run: () => onNavigate('chat') },
      { id: 'nav-work', group: '工作台', label: '前往 办事（审批 · 事项 · 任务）', hint: '⌘2', icon: 'work', run: () => onNavigate('work') },
      { id: 'nav-reflect', group: '工作台', label: '前往 回看（前瞻 · 互参 · 时间线）', hint: '⌘3', icon: 'reflect', run: () => onNavigate('reflect') },
      {
        id: 'nav-kb-workbench',
        group: '工作台',
        label: '前往 项目知识工作台（项目简报 · 分类文档 · 原件阅览）',
        hint: '知识库',
        icon: 'book',
        run: () => {
          onNavigate('reflect')
          dispatchOpenKb({})
        },
      },
      { id: 'nav-self', group: '工作台', label: '前往 自己（当下功课 · 习气与节律）', hint: '⌘4', icon: 'self', run: () => onNavigate('self') },
      ...(onOpenWaiting
        ? [
            {
              id: 'nav-waiting-canvas',
              group: '工作台',
              label: '查看「等你」（跨项目统一阻塞队列）',
              hint: '等你',
              icon: 'bell' as IconName,
              run: onOpenWaiting,
            },
          ]
        : []),
      ...(onCreateProject
        ? [
            {
              id: 'act-new-project',
              group: '快捷动作',
              label: '新建项目（Project 容器）',
              hint: '项目',
              icon: 'folderPlus' as IconName,
              run: onCreateProject,
            },
          ]
        : []),
      ...(onOpenTriage
        ? [
            {
              id: 'act-waiting-triage',
              group: '快捷动作',
              label: '连续处理「等你」（全局审批与任务分诊）',
              hint: '⌘⇧W',
              icon: 'bell' as IconName,
              run: onOpenTriage,
            },
          ]
        : []),
      ...(onCreateRoom
        ? [
            {
              id: 'act-new-room',
              group: '快捷动作',
              label: '新建多 Agent 协同作战室',
              hint: '作战室',
              icon: 'globe' as IconName,
              run: onCreateRoom,
            },
          ]
        : []),
      { id: 'act-new', group: '快捷动作', label: '新建工作对话线程', hint: '⌘N', icon: 'plus', run: () => onNewThread('work') },
      { id: 'act-new-personal', group: '快捷动作', label: '新建私人对话线程（仅本机可见）', hint: '⌘⇧N', icon: 'shield', run: () => onNewThread('personal') },
      { id: 'act-theme', group: '快捷动作', label: resolved === 'dark' ? '切换浅色主题（素瓷靛水）' : '切换深色主题（寒山银墨）', hint: '主题', icon: resolved === 'dark' ? 'sun' : 'moon', run: toggle },
      { id: 'act-sidebar', group: '快捷动作', label: '折叠 / 展开左侧导航栏', hint: '⌘B', icon: 'sidebar', run: onToggleSidebar },
      { id: 'act-inspector', group: '快捷动作', label: '显示 / 隐藏右侧检查器', hint: '⌘\\', icon: 'inspector', run: onToggleInspector },
      { id: 'set-profile', group: '设置中心', label: '设置 · 个人资料与初始化（身份 / 出生信息 / 视角）', icon: 'self', run: () => onOpenSettings('profile') },
      { id: 'set-appear', group: '设置中心', label: '设置 · 外观与排版（实时预览）', hint: '⌘,', icon: 'sun', run: () => onOpenSettings('appearance') },
      { id: 'set-connectors', group: '设置中心', label: '设置 · 接入源与通道插件（飞书 / 邮箱 / 信息源）', icon: 'plug', run: () => onOpenSettings('connectors') },
      { id: 'set-models', group: '设置中心', label: '设置 · 模型与供应商路由', icon: 'cpu', run: () => onOpenSettings('models') },
      { id: 'set-jobs', group: '设置中心', label: '设置 · 定时任务与夜间整理', icon: 'clock', run: () => onOpenSettings('jobs') },
      { id: 'set-memory', group: '设置中心', label: '设置 · 记忆库检索与版本回滚', icon: 'book', run: () => onOpenSettings('memory') },
      { id: 'set-status', group: '设置中心', label: '设置 · 运行状态与周体检', icon: 'server', run: () => onOpenSettings('status') },
      { id: 'set-secrets', group: '设置中心', label: '设置 · 密钥管理（只写）', icon: 'key', run: () => onOpenSettings('secrets') },
      { id: 'set-devices', group: '设置中心', label: '设置 · 设备、节点与配对', icon: 'shield', run: () => onOpenSettings('devices') },
      { id: 'set-config', group: '设置中心', label: '设置 · 高级配置（YAML 表单）', icon: 'sliders', run: () => onOpenSettings('config') },
    ]
    return base
  }, [
    resolved,
    toggle,
    onNavigate,
    onNewThread,
    onToggleSidebar,
    onToggleInspector,
    onOpenSettings,
    onOpenWaiting,
    onCreateProject,
    onOpenTriage,
    onCreateRoom,
  ])

  const filtered = useMemo<CmdItem[]>(() => {
    const q = query.trim().toLowerCase()
    const matchText = (label: string, group: string, hint?: string) =>
      !q ||
      label.toLowerCase().includes(q) ||
      group.toLowerCase().includes(q) ||
      (hint?.toLowerCase().includes(q) ?? false)

    const out: CmdItem[] = []

    // 1. Recent visited items (shown at top when input is empty in `all` scope)
    if (!q && scope === 'all' && recentItems.length > 0) {
      for (const rec of recentItems.slice(0, 6)) {
        out.push({
          id: `recent-${rec.kind}-${rec.id}`,
          group: '最近访问',
          label: rec.title,
          hint: recentHint(rec.kind),
          icon: recentIcon(rec.kind),
          run: () => openRecent(rec),
        })
      }
    }

    // 2. Server full-text search hits (when query >= 2 and scope !== 'actions')
    if (q.length >= 2 && scope !== 'actions' && serverHits.length > 0) {
      for (const hit of serverHits) {
        out.push({
          id: `hit-${hit.kind}-${hit.id}`,
          group: '全文检索结果',
          label: hit.title || hit.ref,
          snippet: hit.snippet,
          hint: hitKindLabel(hit.kind),
          icon: hitIcon(hit.kind),
          run: () => openHit(hit),
        })
      }
    }

    // 3. Scoped local entities: Projects first
    if (scope === 'all' && projects.length > 0) {
      for (const pRec of projects.slice(0, 12)) {
        const p = pRec.data
        const hint = p.domain === 'personal' ? '私人项目' : '工作项目'
        if (matchText(p.name, '项目', `${hint} ${p.workspace_path ?? ''}`)) {
          out.push({
            id: `project-${p.id}`,
            group: '项目（Projects）',
            label: p.name,
            snippet: p.workspace_path ?? undefined,
            hint: '新建线程',
            icon: 'folder',
            run: () => onNewProjectThread?.(p),
          })
        }
      }
    }

    if (scope === 'all' || scope === 'rooms') {
      for (const room of rooms) {
        const label = room.title || `作战室 ${room.id.slice(0, 6)}`
        const hint = `${room.participants.length} 成员`
        if (matchText(label, '协作作战室', room.goal ?? hint)) {
          out.push({
            id: `room-${room.id}`,
            group: '协作作战室',
            label,
            snippet: room.goal ?? undefined,
            hint,
            icon: 'globe',
            run: () => {
              recordRecentVisited({ kind: 'room', id: room.id, title: label })
              onSelectRoom?.(room.id)
            },
          })
        }
      }
      if (scope === 'rooms') {
        for (const sp of specialists) {
          if (matchText(sp.name, '专项角色', sp.description)) {
            out.push({
              id: `sp-${sp.id}`,
              group: '专项角色',
              label: sp.name,
              snippet: sp.description || undefined,
              hint: sp.readonly ? '只读' : '可写',
              icon: sp.readonly ? 'shield' : 'sliders',
              run: () => onOpenSpecialist?.(sp),
            })
          }
        }
      }
    }

    if (scope === 'all' || scope === 'tasks') {
      const sortedTasks = [...tasks]
        .sort((a, b) => (b.data.last_output_at ?? b.data.ts) - (a.data.last_output_at ?? a.data.ts))
        .slice(0, scope === 'tasks' ? 20 : 6)
      for (const t of sortedTasks) {
        const label = t.data.goal || `任务 ${t.data.id.slice(0, 6)}`
        const hint = capsuleStage(t.data).label
        if (matchText(label, '后台 Agent 线程', `${hint} ${t.data.status} ${t.data.agent ?? ''}`)) {
          out.push({
            id: `task-${t.data.id}`,
            group: '后台 Agent 线程',
            label,
            hint,
            icon: 'tasks',
            run: () => {
              recordRecentVisited({ kind: 'task', id: t.data.id, title: label })
              if (onOpenTaskThread) {
                const th = threads.find((r) => r.data.task_id === t.data.id || r.data.lane === `task:${t.data.id}`)?.data
                onOpenTaskThread(t.data.id, th?.id ?? null)
              } else {
                onSelect?.({ kind: 'task', id: t.data.id })
                dispatchWorkTab('tasks')
                onNavigate('work')
              }
            },
          })
        }
      }
    }

    if (scope === 'all' || scope === 'messages') {
      const threadCmds: CmdItem[] = [...threads]
        .sort((a, b) => (b.data.last_item_at ?? b.data.created_at) - (a.data.last_item_at ?? a.data.created_at))
        .slice(0, scope === 'messages' ? 20 : 12)
        .map((t) => {
          const label = t.data.title || (t.data.lane === 'console:main' ? '主对话' : `对话 ${t.data.id.slice(0, 6)}`)
          return {
            id: `t-${t.data.id}`,
            group: '最近对话',
            label,
            hint: t.data.domain === 'personal' ? '私人' : '工作',
            icon: 'thread' as IconName,
            run: () => {
              recordRecentVisited({ kind: 'thread', id: t.data.id, title: label })
              onSelectThread(t.data.id)
              onNavigate('chat')
            },
          }
        })
        .filter((it) => matchText(it.label, it.group, it.hint))
      out.push(...threadCmds)
    }

    if (scope === 'all' || scope === 'matters') {
      const matterCmds: CmdItem[] = matters
        .slice(0, scope === 'matters' ? 20 : 8)
        .map((m) => {
          const label = m.data.title || `事项 #${m.data.id}`
          const statusLabel = matterStatusMeta(m.data.status).label
          return {
            id: `m-${m.data.id}`,
            group: '在办事项',
            label,
            hint: statusLabel,
            icon: 'work' as IconName,
            run: () => {
              recordRecentVisited({ kind: 'matter', id: m.data.id, title: label })
              if (onOpenMatter) onOpenMatter(m.data.id)
              else {
                dispatchWorkTab('matters')
                onNavigate('work')
              }
            },
          }
        })
        .filter((it) => matchText(it.label, it.group, it.hint))
      out.push(...matterCmds)
    }

    // 4. Static navigation / actions / settings (always available in `all` and `actions`)
    if (scope === 'all' || scope === 'actions') {
      out.push(...staticCommands.filter((it) => matchText(it.label, it.group, it.hint)))
    }

    return out
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    query,
    scope,
    recentItems,
    serverHits,
    rooms,
    projects,
    specialists,
    tasks,
    threads,
    matters,
    staticCommands,
  ])

  useEffect(() => {
    setIdx((prev) => (filtered.length ? Math.min(prev, filtered.length - 1) : 0))
  }, [filtered.length])

  // Keep the keyboard-selected row visible inside the scroller.
  useEffect(() => {
    if (!open) return
    listRef.current?.querySelector<HTMLElement>('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' })
  }, [open, idx, filtered])

  const execute = (item: CmdItem | undefined) => {
    if (!item) return
    onClose()
    item.run()
  }

  const handleInputChange = (raw: string) => {
    if (scope === 'all') {
      const parsed = parseSearchPrefix(raw)
      if (parsed.scope) {
        setScope(parsed.scope)
        setQuery(parsed.query)
        setIdx(0)
        return
      }
    }
    setQuery(raw)
    setIdx(0)
  }

  return (
    <dialog
      ref={dlgRef}
      closedby="any"
      data-testid="command-palette"
      aria-label="全局搜索与命令面板"
      className="ut-dialog ut-dialog-scale mx-auto mt-[11vh] w-[min(620px,calc(100vw-32px))]"
      onClose={onClose}
      onClick={(e) => {
        if (e.target !== dlgRef.current || !dlgRef.current.open) return
        const r = dlgRef.current.getBoundingClientRect()
        if (e.clientY < r.top || e.clientY > r.bottom || e.clientX < r.left || e.clientX > r.right) onClose()
      }}
    >
      <div className="ut-card overflow-hidden">
        {/* Search Input Row */}
        <div className="flex items-center gap-2 px-4 py-3 border-b border-[var(--border-subtle)]">
          <Icon name="search" size={16} className="text-[var(--ink-tertiary)] shrink-0" />
          {scope !== 'all' ? (
            <button
              type="button"
              data-testid="cmd-active-scope-pill"
              onClick={() => {
                setScope('all')
                inputRef.current?.focus()
              }}
              title="点击或按退格键清除范围"
              className="px-2 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)] text-xs font-medium shrink-0 inline-flex items-center gap-1"
            >
              <span>{SCOPE_BADGE_LABEL[scope]}</span>
              <Icon name="close" size={10} />
            </button>
          ) : null}
          <input
            ref={inputRef}
            data-testid="cmd-input"
            type="text"
            role="combobox"
            aria-expanded="true"
            aria-controls={listId}
            aria-activedescendant={filtered[idx] ? `${listId}-${filtered[idx].id}` : undefined}
            value={query}
            onChange={(e) => handleInputChange(e.target.value)}
            onKeyDown={(e) => {
              if (isComposingKey(e.nativeEvent)) return
              if (e.key === 'Backspace' && query === '' && scope !== 'all') {
                e.preventDefault()
                setScope('all')
                setIdx(0)
                return
              }
              if (e.key === 'ArrowDown') {
                e.preventDefault()
                setIdx((i) => (filtered.length ? (i + 1) % filtered.length : 0))
              } else if (e.key === 'ArrowUp') {
                e.preventDefault()
                setIdx((i) => (filtered.length ? (i - 1 + filtered.length) % filtered.length : 0))
              } else if (e.key === 'Enter') {
                e.preventDefault()
                execute(filtered[idx])
              }
            }}
            placeholder="搜索项目、线程、消息、知识库、事项，或输入 # / @ / > …"
            className="flex-1 min-w-0 bg-transparent text-[14px] text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none"
          />
          {searching ? (
            <span
              data-testid="cmd-searching-indicator"
              className="w-2 h-2 rounded-full bg-[var(--accent)] animate-pulse shrink-0"
              title="正在全文检索…"
            />
          ) : null}
          <kbd className="ut-kbd">ESC</kbd>
        </div>

        {/* Scope Filter Chips */}
        <div
          data-testid="cmd-scope-chips"
          className="px-3.5 py-2 border-b border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40 flex items-center gap-1.5 overflow-x-auto"
        >
          {SCOPE_CHIPS.map((chip) => {
            const active = scope === chip.id
            return (
              <button
                key={chip.id}
                type="button"
                data-testid={`cmd-scope-${chip.id}`}
                aria-pressed={active}
                onClick={() => {
                  setScope(chip.id)
                  setIdx(0)
                  inputRef.current?.focus()
                }}
                className={`px-2.5 py-1 rounded-full text-xs whitespace-nowrap transition-colors ${
                  active
                    ? 'bg-[var(--accent)] text-[var(--accent-ink)] font-medium'
                    : 'bg-[var(--bg-surface)] border border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] hover:border-[var(--border-strong)]'
                }`}
              >
                {chip.prefix ? <span className="font-mono opacity-75 mr-1">{chip.prefix}</span> : null}
                <span>{chip.label}</span>
              </button>
            )
          })}
          {scope === 'kb' ? (
            <button
              type="button"
              data-testid="cmd-kb-include-legacy"
              aria-pressed={includeLegacyKb}
              onClick={() => {
                setIncludeLegacyKb((v) => !v)
                inputRef.current?.focus()
              }}
              className={`ml-auto px-2 py-1 rounded-full text-[11px] whitespace-nowrap border transition-colors ${
                includeLegacyKb
                  ? 'bg-[var(--status-pending-bg)] border-[var(--status-warn)] text-[var(--status-warn)] font-medium'
                  : 'bg-[var(--bg-surface)] border-[var(--border-subtle)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)]'
              }`}
            >
              {includeLegacyKb ? '已含历史旧版' : '含历史旧版'}
            </button>
          ) : null}
        </div>

        {searchError ? (
          <div className="px-4 py-1.5 bg-[var(--status-pending-bg)] text-xs text-[var(--status-warn)] border-b border-[var(--border-subtle)]">
            {searchError}
          </div>
        ) : null}

        {/* Results List */}
        <div ref={listRef} className="max-h-[390px] overflow-y-auto py-1.5">
          {filtered.length === 0 ? (
            <div className="ut-fade px-4 py-8 text-center text-xs text-[var(--ink-tertiary)]">
              {searching
                ? '正在全文检索…'
                : query.trim().length === 1 && scope !== 'actions'
                  ? '再输入 1 个字符即可触发全文搜索'
                  : '没有找到匹配项'}
            </div>
          ) : (
            <div id={listId} role="listbox" aria-label="搜索结果与命令" data-motion-group>
              {filtered.map((item, i) => {
                const prevGroup = i > 0 ? filtered[i - 1]!.group : null
                const showGroup = item.group !== prevGroup
                const active = i === idx
                return (
                  <div key={item.id}>
                    {showGroup ? (
                      <div className="px-4 pt-2 pb-1 text-xs font-medium text-[var(--ink-tertiary)]">
                        {item.group}
                      </div>
                    ) : null}
                    <button
                      type="button"
                      id={`${listId}-${item.id}`}
                      role="option"
                      aria-selected={active}
                      tabIndex={-1}
                      data-testid={`cmd-item-${item.id}`}
                      onMouseMove={() => { if (!active) setIdx(i) }}
                      onClick={() => execute(item)}
                      className={`relative isolate w-full flex items-start gap-2.5 px-4 py-2 text-left text-[13px] transition-colors ${
                        active
                          ? 'text-[var(--accent)] font-medium'
                          : 'text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)]'
                      }`}
                    >
                      {active ? <MotionIndicator className="bg-[var(--accent-soft)]" /> : null}
                      <Icon
                        name={item.icon}
                        size={15}
                        className={`mt-0.5 shrink-0 ${active ? 'text-[var(--accent)]' : 'text-[var(--ink-tertiary)]'}`}
                      />
                      <div className="flex-1 min-w-0">
                        <div className="truncate">
                          {query.trim() ? <HighlightText text={item.label} query={query} /> : item.label}
                        </div>
                        {item.snippet ? (
                          <div className="mt-0.5 text-xs text-[var(--ink-secondary)] font-normal line-clamp-2 leading-snug">
                            <HighlightText text={item.snippet} query={query} />
                          </div>
                        ) : null}
                      </div>
                      {item.hint ? (
                        <span className="text-xs text-[var(--ink-tertiary)] font-mono shrink-0 mt-0.5">
                          {item.hint}
                        </span>
                      ) : null}
                    </button>
                  </div>
                )
              })}
            </div>
          )}
        </div>

        {/* Footer Hints */}
        <div className="px-4 py-2 border-t border-[var(--border-subtle)] bg-[var(--bg-subtle)]/35 flex items-center justify-between gap-2 text-[11px] text-[var(--ink-tertiary)]">
          <div className="flex items-center gap-2.5">
            <span>↑↓ 移动</span>
            <span>↵ 打开</span>
            <span>ESC 关闭</span>
          </div>
          <div className="flex items-center gap-2 font-mono">
            <span># Agent</span>
            <span>@ 角色</span>
            <span>&gt; 动作</span>
          </div>
        </div>
      </div>
    </dialog>
  )
}
