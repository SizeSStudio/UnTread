import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type { FormPayload } from '../../../protocol/api/config-form.ts'
import type { Thread } from '../../../protocol/api/entities.ts'
import { actions, store, usePairing } from './conn/client.ts'
import { useList } from './store/hooks.ts'
import { useAppRuntime, useDesktopNotifications } from './lib/runtime.tsx'
import { OPEN_SETTINGS_EVENT } from './lib/approvals.ts'
import { parseActionHint } from './lib/traces.ts'
import { parseSpecialistsFromForm, type SpecialistProfile } from './lib/sidebar-topology.ts'
import {
  WORK_TAB_EVENT,
  useHubGet,
  type InspectorSelection,
  type NavTab,
  type OpenSettingsOpts,
  type SettingsPane,
  type WorkTab,
} from './lib/workbench.ts'
import { AppToaster, TooltipProvider } from './components/ui.tsx'
import { LinkGateProvider } from './shell/LinkGate.tsx'
import { WorkbenchShell } from './shell/WorkbenchShell.tsx'
import { ChatView } from './views/ChatView.tsx'
import { KbView } from './views/KbView.tsx'
import { ReflectView } from './views/ReflectView.tsx'
import { dispatchOpenKb } from './views/kb/kb-helpers.ts'
import { SelfView } from './views/SelfView.tsx'
import { SelftestView } from './views/SelftestView.tsx'
import { SettingsView } from './views/SettingsView.tsx'
import { WorkView } from './views/WorkView.tsx'

function isSelftestPath(): boolean {
  if (typeof window === 'undefined') return false
  const p = window.location.pathname
  return p === '/selftest' || p.endsWith('/selftest')
}

function WorkbenchApp() {
  const [activeTab, setActiveTab] = useState<NavTab>('chat')
  const [chatCanvasMode, setChatCanvasMode] = useState<'thread' | 'waiting'>('thread')
  const [settingsPane, setSettingsPane] = useState<SettingsPane>('profile')
  const [settingsConfigFile, setSettingsConfigFile] = useState<string | null>(null)
  const [activeThreadId, setActiveThreadId] = useState<string | null>(null)
  const [activeTaskId, setActiveTaskId] = useState<string | null>(null)
  const [activeMatterId, setActiveMatterId] = useState<string | null>(null)
  const [workTabReq, setWorkTabReq] = useState<{ tab: WorkTab; seq: number }>({ tab: 'approvals', seq: 0 })
  const [selection, setSelection] = useState<InspectorSelection>(null)
  const [incomingPairLink, setIncomingPairLink] = useState<string | null>(null)

  const onPairLink = useCallback((link: string) => {
    setIncomingPairLink(link)
    setChatCanvasMode('thread')
    setActiveTab('chat')
  }, [])

  const handleOpenMatter = useCallback((id: string | null) => {
    setActiveMatterId(id)
    if (id != null) {
      setActiveTab('work')
      setSelection((cur) => (cur?.kind === 'matter' ? null : cur))
    }
  }, [])

  const handleSelectThread = useCallback((id: string) => {
    const found = store.get('thread', id)?.data
    setChatCanvasMode('thread')
    setActiveThreadId(id)
    if (found && (found.kind === 'task' || found.lane.startsWith('task:') || found.task_id)) {
      const tid = found.task_id?.trim() || (found.lane.startsWith('task:') ? found.lane.slice(5) : null)
      setActiveTaskId(tid)
      setSelection((cur) => (cur?.kind === 'task' ? null : cur))
    } else {
      setActiveTaskId(null)
    }
  }, [])

  const handleOpenThread = useCallback(
    (id: string) => {
      handleSelectThread(id)
      setActiveTab('chat')
    },
    [handleSelectThread],
  )

  const handleOpenTaskThread = useCallback((taskId: string, threadId: string | null = null) => {
    const matchedThread =
      (threadId ? store.get('thread', threadId)?.data : undefined) ??
      store
        .list('thread')
        .map((r) => r.data)
        .find((t) => t.task_id === taskId || t.lane === `task:${taskId}`)
    setChatCanvasMode('thread')
    setActiveTaskId(taskId)
    setActiveThreadId(matchedThread?.id ?? threadId ?? null)
    setActiveTab('chat')
    // Full-canvas takeover: clear any lingering right-pane TaskInspector selection.
    setSelection((cur) => (cur?.kind === 'task' ? null : cur))
  }, [])

  const handleOpenWaiting = useCallback(() => {
    setChatCanvasMode('waiting')
    setActiveTab('chat')
  }, [])

  const handleOpenWorkTab = useCallback((tab: WorkTab) => {
    setActiveMatterId(null)
    setWorkTabReq((prev) => ({ tab, seq: prev.seq + 1 }))
    setActiveTab('work')
  }, [])

  const handleNavigateRef = useCallback((ref: string) => {
    const idx = ref.indexOf(':')
    if (idx <= 0) return
    const kind = ref.slice(0, idx)
    const id = ref.slice(idx + 1)
    if (!id) return
    if (kind === 'approval') {
      handleOpenWorkTab('approvals')
      setSelection({ kind: 'approval', id })
    } else if (kind === 'task') {
      handleOpenTaskThread(id)
    } else if (kind === 'matter') {
      handleOpenMatter(id)
    } else if (kind === 'thread') {
      handleOpenThread(id)
    } else if (kind === 'kb' || kind === 'kb_doc') {
      setActiveTab('kb')
      dispatchOpenKb({ artifactId: id })
    }
  }, [handleOpenMatter, handleOpenTaskThread, handleOpenThread, handleOpenWorkTab])

  useAppRuntime(onPairLink)
  useDesktopNotifications(handleNavigateRef)

  const pairing = usePairing()
  const threads = useList(store, 'thread', (r) => r.data.status !== 'archived')
  const specialistConfigChanges = useList(store, 'config', (r) => r.data.file === 'specialists.yaml')
  const { data: specialistsForm, reload: reloadSpecialists } = useHubGet<FormPayload>(
    pairing ? '/api/v1/config/specialists.yaml/form' : null,
  )
  const latestSpecChangeId = specialistConfigChanges.reduce<string | null>(
    (acc, cur) => (acc == null || Number(cur.data.id) > Number(acc) ? cur.data.id : acc),
    null,
  )
  const prevSpecChangeRef = useRef<string | null>(null)
  useEffect(() => {
    if (latestSpecChangeId && prevSpecChangeRef.current !== null && prevSpecChangeRef.current !== latestSpecChangeId) {
      reloadSpecialists()
    }
    prevSpecChangeRef.current = latestSpecChangeId
  }, [latestSpecChangeId, reloadSpecialists])

  const specialists = useMemo<SpecialistProfile[]>(
    () => parseSpecialistsFromForm(specialistsForm),
    [specialistsForm],
  )

  // Keep an active thread selected automatically once bootstrap arrives
  useEffect(() => {
    if (activeTaskId) return
    if (activeThreadId && store.get('thread', activeThreadId)) return
    if (threads.length === 0) return
    const main = threads.find((t) => t.data.lane === 'console:main')
    if (main) {
      setActiveThreadId(main.data.id)
      return
    }
    const newest = [...threads].sort(
      (a, b) => (b.data.last_item_at ?? b.data.created_at) - (a.data.last_item_at ?? a.data.created_at),
    )[0]
    if (newest) setActiveThreadId(newest.data.id)
  }, [threads, activeThreadId, activeTaskId])

  const handleNewThread = useCallback(
    (opts: 'work' | 'personal' | { domain?: 'work' | 'personal'; matterId?: number; projectId?: string } = 'work') => {
      const domain = typeof opts === 'string' ? opts : (opts.domain ?? 'work')
      const matterId = typeof opts === 'string' ? undefined : opts.matterId
      const projectId = typeof opts === 'string' ? undefined : opts.projectId
      setChatCanvasMode('thread')
      setActiveTaskId(null)
      setActiveTab('chat')
      void actions
        .createThread({
          domain,
          ...(matterId != null && Number.isFinite(matterId) && matterId > 0 ? { matter_id: matterId } : {}),
          ...(projectId ? { project_id: projectId } : {}),
        })
        .then((r) => {
          if (r.ok) {
            const created = (r.body as { thread?: Thread } | null)?.thread
            if (created?.id) setActiveThreadId(created.id)
          }
        })
    },
    [],
  )

  const handleNewMatterThread = useCallback(
    (matterId: number, domain: 'work' | 'personal' = 'work') => {
      handleNewThread({ domain, matterId })
    },
    [handleNewThread],
  )

  const handleOpenSpecialist = useCallback(
    (sp: SpecialistProfile, opts?: { forceNew?: boolean }) => {
      setChatCanvasMode('thread')
      setActiveTaskId(null)
      setActiveTab('chat')
      if (!opts?.forceNew) {
        const existing = store
          .list('thread')
          .map((r) => r.data)
          .filter((t) => t.status !== 'archived' && t.specialist_id?.toLowerCase() === sp.id.toLowerCase())
          .sort((a, b) => (b.last_item_at ?? b.created_at) - (a.last_item_at ?? a.created_at))[0]
        if (existing) {
          setActiveThreadId(existing.id)
          return
        }
      }
      void actions
        .createThread({
          specialist_id: sp.id,
          domain: sp.domain,
          title: sp.name,
        })
        .then((r) => {
          if (r.ok) {
            const created = (r.body as { thread?: Thread } | null)?.thread
            if (created?.id) setActiveThreadId(created.id)
          }
        })
    },
    [],
  )

  const handleOpenSettings = useCallback((pane: SettingsPane, opts?: OpenSettingsOpts) => {
    setSettingsConfigFile(opts?.configFile ?? null)
    setSettingsPane(pane)
    setActiveTab('settings')
  }, [])

  // A card deep in a list (外发卡「去授权」) asks for a settings pane by its action_hint, without threading a prop
  // through every view; only hints parseActionHint accepts open anything.
  useEffect(() => {
    const onOpen = (e: Event) => {
      const t = parseActionHint((e as CustomEvent<{ hint?: string }>).detail?.hint)
      if (t) handleOpenSettings(t.pane, t.configFile ? { configFile: t.configFile } : undefined)
    }
    window.addEventListener(OPEN_SETTINGS_EVENT, onOpen)
    return () => window.removeEventListener(OPEN_SETTINGS_EVENT, onOpen)
  }, [handleOpenSettings])

  // Deep-link requests targeting a specific WorkView sub-tab (Sidebar service card / Focus / CommandPalette).
  useEffect(() => {
    const onWorkTab = (e: Event) => {
      const tab = (e as CustomEvent<{ tab?: WorkTab }>).detail?.tab
      if (tab === 'approvals' || tab === 'matters' || tab === 'tasks' || tab === 'tidy') {
        handleOpenWorkTab(tab)
      }
    }
    window.addEventListener(WORK_TAB_EVENT, onWorkTab)
    return () => window.removeEventListener(WORK_TAB_EVENT, onWorkTab)
  }, [handleOpenWorkTab])

  return (
    <WorkbenchShell
      activeTab={activeTab}
      onNavigate={setActiveTab}
      chatCanvasMode={chatCanvasMode}
      onOpenWaiting={handleOpenWaiting}
      activeThreadId={activeThreadId}
      activeTaskId={activeTaskId}
      onSelectThread={handleSelectThread}
      onOpenTaskThread={handleOpenTaskThread}
      onNewThread={handleNewThread}
      specialists={specialists}
      onOpenSpecialist={handleOpenSpecialist}
      activeMatterId={activeMatterId}
      onOpenMatter={handleOpenMatter}
      selection={selection}
      onSelect={setSelection}
      onOpenSettings={handleOpenSettings}
    >
      {activeTab === 'chat' ? (
        <ChatView
          threadId={activeThreadId}
          taskId={activeTaskId}
          canvasMode={chatCanvasMode}
          incomingPairLink={incomingPairLink}
          specialists={specialists}
          onSelect={setSelection}
          onOpenThread={handleOpenThread}
          onOpenTaskThread={handleOpenTaskThread}
          onOpenMatter={(id) => handleOpenMatter(id)}
          onOpenSettings={handleOpenSettings}
        />
      ) : activeTab === 'work' ? (
        <WorkView
          selection={selection}
          onSelect={setSelection}
          onOpenSettings={handleOpenSettings}
          requestedTab={workTabReq.tab}
          requestedTabSeq={workTabReq.seq}
          activeMatterId={activeMatterId}
          onOpenMatter={handleOpenMatter}
          onOpenThread={handleOpenThread}
          onOpenTaskThread={handleOpenTaskThread}
          onNewMatterThread={handleNewMatterThread}
        />
      ) : activeTab === 'reflect' ? (
        <ReflectView
          selection={selection}
          onSelect={setSelection}
          onOpenSettings={handleOpenSettings}
          onOpenMatter={(id) => handleOpenMatter(id)}
        />
      ) : activeTab === 'self' ? (
        <SelfView selection={selection} onSelect={setSelection} onOpenSettings={handleOpenSettings} />
      ) : activeTab === 'kb' ? (
        <KbView onOpenMatter={(id) => handleOpenMatter(id)} />
      ) : (
        <SettingsView
          activePane={settingsPane}
          onSelectPane={setSettingsPane}
          selection={selection}
          onSelect={setSelection}
          initialConfigFile={settingsConfigFile}
        />
      )}
    </WorkbenchShell>
  )
}

export function App() {
  if (isSelftestPath()) {
    return (
      <LinkGateProvider>
        <SelftestView />
      </LinkGateProvider>
    )
  }
  return (
    <TooltipProvider delay={450}>
      <LinkGateProvider>
        <WorkbenchApp />
        <AppToaster />
      </LinkGateProvider>
    </TooltipProvider>
  )
}
