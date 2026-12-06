import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { Group, Panel, Separator, usePanelRef } from 'react-resizable-panels'
import type { MattersRes } from '../../../../protocol/api/ledgers.ts'
import type { RoomsRes } from '../../../../protocol/api/rooms.ts'
import { bridge, type LocalHubState, type Pairing as BridgePairing, type TunnelStatus } from '../../../shared/src/bridge.ts'
import { ReconnectingBanner } from '../components/ReconnectingBanner.tsx'
import { WaitingTriageModal } from '../components/WaitingTriageModal.tsx'
import { LocalFilePreviewModal } from '../components/chat/LocalFilePreviewModal.tsx'
import { store, useConn, useHubMeta, usePairing, writes } from '../conn/client.ts'
import { useList, useWrites } from '../store/hooks.ts'
import { HOVER_PEEK_ENTER_MS, HOVER_PEEK_LEAVE_MS } from '../lib/approvals.ts'
import { buildMatterLookups, defaultSidebarThreadTitle, shouldShowWorkbenchInspector } from '../lib/matter-detail.ts'
import type { SpecialistProfile } from '../lib/sidebar-topology.ts'
import { usePresence } from '../lib/motion.ts'
import { UpdateBanner } from '../lib/runtime.tsx'
import { useWaitingCount } from '../lib/waiting.ts'
import {
  COMPOSER_INSERT_EVENT,
  recordRecentVisited,
  useHubGet,
  usePersistedBool,
  usePersistedWidth,
  type InspectorSelection,
  type NavTab,
  type OpenSettingsHandler,
  type OpenSettingsOpts,
  type SettingsPane,
} from '../lib/workbench.ts'
import { CreateRoomModal } from '../views/rooms/CreateRoomModal.tsx'
import { WarRoomView } from '../views/rooms/WarRoomView.tsx'
import { CommandPalette } from './CommandPalette.tsx'
import { InspectorPane } from './InspectorPane.tsx'
import {
  readWorkbenchMode,
  shouldShowInspectorPane,
  toggleWorkbenchMode,
  writeWorkbenchMode,
  type WorkbenchMode,
} from './workbench/companion-mode.ts'
import { WorkbenchSidebar } from './workbench/WorkbenchSidebar.tsx'
import { connStatusMeta, WorkbenchTitlebar } from './workbench/WorkbenchTitlebar.tsx'

export function WorkbenchShell({
  activeTab,
  onNavigate,
  activeThreadId,
  onSelectThread,
  onNewThread,
  specialists = [],
  onOpenSpecialist,
  activeMatterId = null,
  onOpenMatter,
  selection,
  onSelect,
  onOpenSettings,
  children,
}: {
  activeTab: NavTab
  onNavigate: (tab: NavTab) => void
  activeThreadId: string | null
  onSelectThread: (id: string) => void
  onNewThread: (opts?: 'work' | 'personal' | { domain?: 'work' | 'personal'; matterId?: number }) => void
  specialists?: SpecialistProfile[]
  onOpenSpecialist?: (sp: SpecialistProfile, opts?: { forceNew?: boolean }) => void
  activeMatterId?: string | null
  onOpenMatter?: (id: string | null) => void
  selection: InspectorSelection
  onSelect: (sel: InspectorSelection) => void
  onOpenSettings: OpenSettingsHandler
  children: ReactNode
}) {
  const c = useConn()
  const hubMeta = useHubMeta()
  const pairing = usePairing()
  const waitingCount = useWaitingCount(store)

  const [sidebarW, setSidebarW, resetSidebarW] = usePersistedWidth('ut.sidebarW', 248, 210, 340)
  const [inspectorW, setInspectorW, resetInspectorW] = usePersistedWidth('ut.inspectorW', 328, 280, 460)
  const [sidebarCollapsed, setSidebarCollapsed] = usePersistedBool('ut.sidebarCollapsed', false)
  const [inspectorOpen, setInspectorOpen] = usePersistedBool('ut.inspectorOpen', true)
  const [workbenchMode, setWorkbenchModeState] = useState<WorkbenchMode>(() => readWorkbenchMode())
  const [cmdOpen, setCmdOpen] = useState(false)
  const [triageOpen, setTriageOpen] = useState(false)
  const [activeRoomId, setActiveRoomId] = useState<string | null>(null)
  const [roomsViewOpen, setRoomsViewOpen] = useState(false)
  const [createRoomOpen, setCreateRoomOpen] = useState(false)
  const [previewFilePath, setPreviewFilePath] = useState<string | null>(null)
  const [hoverPeek, setHoverPeek] = useState(false)
  const hoverPeekTimerRef = useRef<number | null>(null)
  const [narrowWindow, setNarrowWindow] = useState(() =>
    typeof window !== 'undefined' ? window.innerWidth < 1040 : false,
  )
  const [inspectorManualInMatter, setInspectorManualInMatter] = useState(false)
  const [inspectorManualInCalm, setInspectorManualInCalm] = useState(false)

  const handleToggleWorkbenchMode = useCallback(() => {
    setWorkbenchModeState((prev) => {
      const next = toggleWorkbenchMode(prev)
      writeWorkbenchMode(next)
      return next
    })
  }, [])

  const offlineFailureOp = useWrites(writes, (w) => {
    const ops = w.ops()
    for (let i = ops.length - 1; i >= 0; i--) {
      const op = ops[i]!
      if (op.state === 'failed' && op.status === 0) return op
    }
    return undefined
  })
  const uncachedFailure =
    Boolean(pairing) && c.s !== 'live' && offlineFailureOp
      ? offlineFailureOp.error || '操作未能发出，请检查与主节点的连接'
      : null
  const clearOfflineFailure = useCallback(() => {
    if (offlineFailureOp) writes.dismiss(offlineFailureOp.id)
  }, [offlineFailureOp])

  const clearHoverPeekTimer = useCallback(() => {
    if (hoverPeekTimerRef.current !== null) {
      window.clearTimeout(hoverPeekTimerRef.current)
      hoverPeekTimerRef.current = null
    }
  }, [])

  const scheduleHoverPeek = useCallback(
    (next: boolean) => {
      clearHoverPeekTimer()
      hoverPeekTimerRef.current = window.setTimeout(() => {
        hoverPeekTimerRef.current = null
        setHoverPeek(next)
      }, next ? HOVER_PEEK_ENTER_MS : HOVER_PEEK_LEAVE_MS)
    },
    [clearHoverPeekTimer],
  )

  const dismissHoverPeek = useCallback(() => {
    clearHoverPeekTimer()
    setHoverPeek(false)
  }, [clearHoverPeekTimer])

  useEffect(() => {
    if (!sidebarCollapsed) dismissHoverPeek()
  }, [sidebarCollapsed, dismissHoverPeek])

  useEffect(() => clearHoverPeekTimer, [clearHoverPeekTimer])

  // Live SSH tunnel status, local launchd daemon state, and pairing mode metadata
  const [tunnel, setTunnel] = useState<TunnelStatus | null>(null)
  const [localStatus, setLocalStatus] = useState<LocalHubState | null>(null)
  const [pairMeta, setPairMeta] = useState<BridgePairing | null>(null)

  const allThreads = useList(store, 'thread')
  const allMatters = useList(store, 'matter')

  // #124: hydrate all matters once paired so sidebar matter group headers never fall back to "事项 #N" on initial Chat load.
  const { data: mattersRes } = useHubGet<MattersRes>(pairing ? '/api/v1/matters' : null, { status: 'all' })
  useEffect(() => {
    if (mattersRes?.matters) {
      for (const m of mattersRes.matters) store.current('matter', m, mattersRes.seq)
    }
  }, [mattersRes])

  // Live Multi-Agent War Rooms list (degrades gracefully to [] on older hubs without /api/v1/rooms)
  const { data: roomsRes, reload: reloadRooms } = useHubGet<RoomsRes>(
    pairing ? '/api/v1/rooms' : null,
    { status: 'active' },
  )
  const activeRooms = useMemo(() => roomsRes?.rooms ?? [], [roomsRes])
  const inWarRoom = roomsViewOpen || activeRoomId !== null

  const { titleMap: matterTitleMap, domainMap: matterDomainMap } = useMemo(
    () => buildMatterLookups(allMatters.map((r) => r.data)),
    [allMatters],
  )

  const exitWarRoom = useCallback(() => {
    setActiveRoomId(null)
    setRoomsViewOpen(false)
  }, [])

  const handleNavigate = useCallback(
    (tab: NavTab) => {
      exitWarRoom()
      onNavigate(tab)
    },
    [exitWarRoom, onNavigate],
  )

  const handleSelectThread = useCallback(
    (id: string) => {
      exitWarRoom()
      const found = store.get('thread', id)?.data
      if (found) {
        recordRecentVisited({ kind: 'thread', id, title: defaultSidebarThreadTitle(found) })
      }
      onSelectThread(id)
    },
    [exitWarRoom, onSelectThread],
  )

  const handleNewThread = useCallback(
    (opts?: 'work' | 'personal' | { domain?: 'work' | 'personal'; matterId?: number }) => {
      exitWarRoom()
      onNewThread(opts)
    },
    [exitWarRoom, onNewThread],
  )

  const handleOpenSpecialist = useCallback(
    (sp: SpecialistProfile, opts?: { forceNew?: boolean }) => {
      exitWarRoom()
      onOpenSpecialist?.(sp, opts)
    },
    [exitWarRoom, onOpenSpecialist],
  )

  const handleOpenMatter = useCallback(
    (id: string | null) => {
      exitWarRoom()
      if (id != null) {
        const title = matterTitleMap.get(Number(id)) ?? `事项 #${id}`
        recordRecentVisited({ kind: 'matter', id, title })
      }
      onOpenMatter?.(id)
    },
    [exitWarRoom, matterTitleMap, onOpenMatter],
  )

  const handleOpenSettings = useCallback(
    (pane: SettingsPane, opts?: OpenSettingsOpts) => {
      exitWarRoom()
      onOpenSettings(pane, opts)
    },
    [exitWarRoom, onOpenSettings],
  )

  const handleSelectRoom = useCallback(
    (roomId: string) => {
      setActiveRoomId(roomId)
      setRoomsViewOpen(true)
      const matched = activeRooms.find((r) => r.id === roomId)
      if (matched) {
        recordRecentVisited({ kind: 'room', id: roomId, title: matched.title })
      }
    },
    [activeRooms],
  )

  // Fallback handler for `@path` insertions from WorkspaceFilesPane / LocalFilePreviewModal when WarRoomView is active.
  useEffect(() => {
    const onInsertFallback = (e: Event) => {
      if (e.defaultPrevented) return
      const ev = e as CustomEvent<{ text?: string }>
      const snippet = ev.detail?.text
      if (!snippet) return
      const roomTa = document.querySelector<HTMLTextAreaElement>('[data-testid="room-composer-input"]')
      if (!roomTa || roomTa.disabled) return
      const cur = roomTa.value
      const start = roomTa.selectionStart ?? cur.length
      const end = roomTa.selectionEnd ?? start
      const before = cur.slice(0, start)
      const after = cur.slice(end)
      const leadSpace = before.length > 0 && !/\s$/.test(before) ? ' ' : ''
      const inserted = `${leadSpace}${snippet}`
      const next = `${before}${inserted}${after}`
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set
      setter?.call(roomTa, next)
      roomTa.dispatchEvent(new Event('input', { bubbles: true }))
      const cursor = before.length + inserted.length
      roomTa.focus({ preventScroll: true })
      roomTa.setSelectionRange(cursor, cursor)
    }
    window.addEventListener(COMPOSER_INSERT_EVENT, onInsertFallback)
    return () => window.removeEventListener(COMPOSER_INSERT_EVENT, onInsertFallback)
  }, [])

  // Subscribe to SSH tunnel status updates from Electron main
  useEffect(() => {
    const bs = bridge?.bootstrap
    if (!bs) return
    void bs.tunnelStatus().then(setTunnel).catch(() => {})
    return bs.onTunnelStatus?.(setTunnel)
  }, [])

  // Subscribe to local Hub / launchd daemon state from Electron main
  useEffect(() => {
    const lh = bridge?.localHub
    if (!lh) return
    void lh.status().then(setLocalStatus).catch(() => {})
    return lh.onStatus(setLocalStatus)
  }, [])

  // Read current pairing metadata (mode: 'local' | 'remote', host) from Electron bridge
  useEffect(() => {
    if (!pairing) {
      setPairMeta(null)
      return
    }
    setPairMeta(pairing)
    if (!bridge?.pair) return
    let alive = true
    void bridge.pair.current().then((p) => {
      if (alive && p) setPairMeta(p)
    }).catch(() => {})
    return () => { alive = false }
  }, [pairing?.device_id, pairing?.relay])

  // Auto-open inspector when user clicks an entity to inspect (except matter when wide canvas is active)
  useEffect(() => {
    if (selection && !(!inWarRoom && activeTab === 'work' && activeMatterId != null && selection.kind === 'matter')) {
      setInspectorOpen(true)
    }
  }, [selection, activeTab, activeMatterId, inWarRoom, setInspectorOpen])

  // Reset manual inspector overrides whenever switching mode, matter, or leaving wide-canvas matter view
  useEffect(() => {
    setInspectorManualInMatter(false)
    setInspectorManualInCalm(false)
  }, [workbenchMode, activeMatterId, activeTab, inWarRoom])

  // Inspector enter/exit presence (docked vs. narrow-window overlay) + focus hand-off.
  // Keep Settings spacious 2-pane by default, keep single-matter wide canvas free of a duplicate MatterTimeline,
  // and auto-collapse idle InspectorPane in Calm Companion mode until something is selected (or explicitly toggled).
  const inWideMatterCanvas = !inWarRoom && activeTab === 'work' && activeMatterId != null
  const baseInspectorShown = inWarRoom
    ? inspectorOpen
    : shouldShowWorkbenchInspector({
        activeTab,
        activeMatterId,
        selection,
        inspectorOpen,
        inspectorManualInMatter,
      })
  const inspectorShown =
    shouldShowInspectorPane(workbenchMode, baseInspectorShown, selection !== null) ||
    (workbenchMode === 'calm' && inspectorManualInCalm && baseInspectorShown)
  const handleCloseInspector = useCallback(() => {
    setInspectorManualInMatter(false)
    setInspectorManualInCalm(false)
    if (inWideMatterCanvas) {
      if (selection) onSelect(null)
      else setInspectorOpen(false)
      return
    }
    if (workbenchMode === 'calm' && selection === null) return
    setInspectorOpen(false)
    if (!inWarRoom && activeTab === 'settings' && selection?.kind === 'trace') onSelect(null)
  }, [inWideMatterCanvas, inWarRoom, activeTab, selection, onSelect, setInspectorOpen, workbenchMode])
  const docked = usePresence(inspectorShown && !narrowWindow)
  const overlay = usePresence(inspectorShown && narrowWindow)
  const inspectorHostRef = useRef<HTMLDivElement>(null)
  const inspectorToggleRef = useRef<HTMLButtonElement>(null)
  const inspectorReturnRef = useRef<HTMLElement | null>(null)
  const focusInspectorRef = useRef(false)
  const toggleInspector = useCallback(() => {
    // Explicit open (button / ⌘\ / palette) moves focus into the panel; auto-open on selection doesn't.
    if (inWideMatterCanvas) {
      if (inspectorShown) {
        setInspectorManualInMatter(false)
        setInspectorManualInCalm(false)
        if (selection) onSelect(null)
      } else {
        focusInspectorRef.current = true
        setInspectorOpen(true)
        setInspectorManualInMatter(true)
        if (workbenchMode === 'calm') setInspectorManualInCalm(true)
      }
      return
    }
    if (workbenchMode === 'calm' && selection === null) {
      if (inspectorShown) {
        setInspectorManualInCalm(false)
      } else {
        focusInspectorRef.current = true
        setInspectorOpen(true)
        setInspectorManualInCalm(true)
      }
      return
    }
    if (!inspectorOpen) focusInspectorRef.current = true
    setInspectorOpen((v) => !v)
  }, [inWideMatterCanvas, inspectorShown, selection, onSelect, inspectorOpen, setInspectorOpen, workbenchMode])
  useEffect(() => {
    if (inspectorShown) {
      const active = document.activeElement
      inspectorReturnRef.current = active instanceof HTMLElement && active !== document.body ? active : null
      if (!focusInspectorRef.current && !narrowWindow) return
      focusInspectorRef.current = false
      const id = requestAnimationFrame(() => {
        inspectorHostRef.current?.querySelector<HTMLElement>('[data-testid="inspector-pane"]')?.focus({ preventScroll: true })
      })
      return () => cancelAnimationFrame(id)
    }
    // Closing: if focus was inside the panel, hand it back to whoever opened it.
    const host = inspectorHostRef.current
    if (host && host.contains(document.activeElement)) {
      const back = inspectorReturnRef.current
      const target = back && back.isConnected && !host.contains(back) ? back : inspectorToggleRef.current
      target?.focus({ preventScroll: true })
    }
    inspectorReturnRef.current = null
    // Edge-triggered on open/close only; narrowWindow is read, not tracked.
  }, [inspectorShown])

  // Track window width for overlay inspector below 1040px (keeps 820px Electron minWidth crisp)
  useEffect(() => {
    const onResize = () => {
      const narrow = window.innerWidth < 1040
      setNarrowWindow((prev) => {
        if (!prev && narrow) setInspectorOpen(false)
        return narrow
      })
    }
    window.addEventListener('resize', onResize)
    return () => window.removeEventListener('resize', onResize)
  }, [setInspectorOpen])

  // Global workbench shortcuts (including ⌘K search and ⌘⇧W sequential 「等你」 triage)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const mod = e.metaKey || e.ctrlKey
      if (mod && e.key.toLowerCase() === 'k') {
        e.preventDefault()
        setCmdOpen((v) => !v)
      } else if (mod && e.shiftKey && e.key.toLowerCase() === 'w') {
        e.preventDefault()
        setTriageOpen((v) => !v)
      } else if (mod && e.key.toLowerCase() === 'b') {
        e.preventDefault()
        setSidebarCollapsed((v) => !v)
      } else if (mod && e.key === '\\') {
        e.preventDefault()
        toggleInspector()
      } else if (mod && e.key.toLowerCase() === 'n') {
        e.preventDefault()
        handleNewThread(e.shiftKey ? 'personal' : 'work')
      } else if (mod && e.key === ',') {
        e.preventDefault()
        handleOpenSettings('appearance')
      } else if (mod && e.key === '1') {
        e.preventDefault()
        handleNavigate('chat')
      } else if (mod && e.key === '2') {
        e.preventDefault()
        handleNavigate('work')
      } else if (mod && e.key === '3') {
        e.preventDefault()
        handleNavigate('reflect')
      } else if (mod && e.key === '4') {
        e.preventDefault()
        handleNavigate('self')
      } else if (
        e.key === 'Escape' &&
        !cmdOpen &&
        !triageOpen &&
        !createRoomOpen &&
        previewFilePath === null &&
        !e.defaultPrevented
      ) {
        // defaultPrevented: a local Escape (popover, inline edit, menu) already consumed it.
        if (selection) onSelect(null)
        else if (narrowWindow && inspectorShown) handleCloseInspector()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [
    cmdOpen,
    triageOpen,
    createRoomOpen,
    previewFilePath,
    selection,
    narrowWindow,
    inspectorShown,
    handleCloseInspector,
    handleNavigate,
    handleNewThread,
    handleOpenSettings,
    onSelect,
    setSidebarCollapsed,
    toggleInspector,
  ])

  const sidebarPanelRef = usePanelRef()
  const inspectorPanelRef = usePanelRef()

  const handleLayoutChanged = useCallback(
    (_layout: Record<string, number>, meta: { isUserInteraction: boolean }) => {
      if (!meta.isUserInteraction) return
      const sbPx = sidebarPanelRef.current?.getSize().inPixels
      if (sbPx !== undefined && sbPx >= 200) setSidebarW(sbPx)
      const insPx = inspectorPanelRef.current?.getSize().inPixels
      if (insPx !== undefined && insPx >= 260) setInspectorW(insPx)
    },
    [sidebarPanelRef, inspectorPanelRef, setSidebarW, setInspectorW],
  )

  const handleResetSidebar = useCallback(() => {
    resetSidebarW()
    sidebarPanelRef.current?.resize('248px')
  }, [resetSidebarW, sidebarPanelRef])

  const handleResetInspector = useCallback(() => {
    resetInspectorW()
    inspectorPanelRef.current?.resize('328px')
  }, [resetInspectorW, inspectorPanelRef])

  const connMeta = connStatusMeta(c)
  const activeThread = allThreads.find((t) => t.data.id === activeThreadId)?.data
  const activeRoom = activeRooms.find((r) => r.id === activeRoomId) ?? null
  const workspaceTitle = inWarRoom
    ? activeRoom?.title ?? '多 Agent 协同作战室'
    : activeTab === 'chat'
      ? activeThread
        ? defaultSidebarThreadTitle(activeThread)
        : '对话'
      : activeTab === 'work'
        ? activeMatterId != null
          ? matterTitleMap.get(Number(activeMatterId)) ?? `事项 #${activeMatterId}`
          : '办事工作台'
        : activeTab === 'reflect'
          ? '回看工作台'
          : activeTab === 'self'
            ? '自己 · 功课与觉察'
            : '设置中心'

  const sidebarElement = (
    <WorkbenchSidebar
      activeTab={activeTab}
      onNavigate={handleNavigate}
      activeThreadId={activeThreadId}
      onSelectThread={handleSelectThread}
      onNewThread={handleNewThread}
      specialists={specialists}
      onOpenSpecialist={handleOpenSpecialist}
      onOpenSettings={handleOpenSettings}
      activeMatterId={activeMatterId}
      onOpenMatter={handleOpenMatter}
      selection={selection}
      onSelect={onSelect}
      allThreads={allThreads}
      matterTitleMap={matterTitleMap}
      matterDomainMap={matterDomainMap}
      pairing={pairing}
      pairMeta={pairMeta}
      localStatus={localStatus}
      connState={c}
      connMeta={connMeta}
      cmdOpen={cmdOpen}
      onOpenCommandPalette={() => setCmdOpen(true)}
      onDismissPeek={dismissHoverPeek}
      rooms={activeRooms}
      activeRoomId={activeRoomId}
      onSelectRoom={handleSelectRoom}
      onCreateRoom={() => setCreateRoomOpen(true)}
      workbenchMode={workbenchMode}
      onToggleWorkbenchMode={handleToggleWorkbenchMode}
    />
  )

  return (
    <div
      data-workbench-mode={workbenchMode}
      className="h-full w-full flex flex-col bg-[var(--bg-canvas)] text-[var(--ink-primary)] overflow-hidden"
    >
      <WorkbenchTitlebar
        workspaceTitle={workspaceTitle}
        activeTab={activeTab}
        connState={c}
        connMeta={connMeta}
        pairing={pairing}
        pairMeta={pairMeta}
        tunnel={tunnel}
        localStatus={localStatus}
        hubMeta={hubMeta}
        cmdOpen={cmdOpen}
        inspectorShown={inspectorShown}
        inspectorToggleRef={inspectorToggleRef}
        onToggleSidebar={() => setSidebarCollapsed((v) => !v)}
        onNewThread={handleNewThread}
        onToggleInspector={toggleInspector}
        onOpenSettings={handleOpenSettings}
        waitingCount={waitingCount}
        onOpenTriage={() => setTriageOpen(true)}
        workbenchMode={workbenchMode}
        onToggleWorkbenchMode={handleToggleWorkbenchMode}
      />

      <UpdateBanner />

      {/* ── 3-Pane Desktop Workbench Body (react-resizable-panels v4) ── */}
      <div className="flex-1 min-h-0 flex relative overflow-hidden">
        {/* Non-shifting floating ReconnectingBanner (`position: absolute; top: 0`) */}
        <ReconnectingBanner
          connState={c}
          hasPairing={Boolean(pairing)}
          uncachedFailure={uncachedFailure}
          onClearFailure={clearOfflineFailure}
          onOpenSettings={handleOpenSettings}
        />

        {/* Left-edge Hover-Peek overlay kept outside Group so Group children stay strictly Panel/Separator */}
        {sidebarCollapsed ? (
          <div
            onMouseEnter={() => scheduleHoverPeek(true)}
            onMouseLeave={() => scheduleHoverPeek(false)}
            className="absolute inset-y-0 left-0 z-30 flex"
          >
            <div className="w-2 h-full" />
            {hoverPeek ? (
              <div
                style={{ width: `${sidebarW}px` }}
                className="ut-panel ut-panel-left h-full border-r border-[var(--border-strong)] shadow-[var(--shadow-lg)] overflow-hidden"
              >
                {sidebarElement}
              </div>
            ) : null}
          </div>
        ) : null}

        <Group
          id="ut-workbench-panes"
          orientation="horizontal"
          onLayoutChanged={handleLayoutChanged}
          className="flex-1 min-w-0 h-full overflow-hidden"
        >
          {/* Left Sidebar */}
          {!sidebarCollapsed ? (
            <>
              <Panel
                id="ut-sidebar-panel"
                panelRef={sidebarPanelRef}
                defaultSize={`${sidebarW}px`}
                minSize="210px"
                maxSize="340px"
                groupResizeBehavior="preserve-pixel-size"
                className="h-full overflow-hidden"
              >
                <aside
                  data-testid="left-sidebar"
                  className="h-full w-full border-r border-[var(--border-subtle)] overflow-hidden"
                >
                  {sidebarElement}
                </aside>
              </Panel>
              <Separator
                id="ut-sidebar-resizer"
                data-testid="sidebar-resizer"
                aria-label="调整左侧栏宽度"
                disableDoubleClick
                onDoubleClick={handleResetSidebar}
                className="ut-resizer"
              />
            </>
          ) : null}

          {/* Center Main Stage */}
          <Panel
            id="ut-main-panel"
            minSize="320px"
            groupResizeBehavior="preserve-relative-size"
            className="min-w-0 h-full overflow-hidden"
          >
            <main className="w-full h-full overflow-hidden flex flex-col bg-[var(--bg-canvas)]">
              {inWarRoom ? (
                <WarRoomView
                  roomId={activeRoomId}
                  onBack={exitWarRoom}
                  onSelect={onSelect}
                  onSelectRoom={(id) => {
                    handleSelectRoom(id)
                    reloadRooms()
                  }}
                  specialists={specialists}
                />
              ) : (
                children
              )}
            </main>
          </Panel>

          {/* Right Workbench Inspector (hidden in Settings for spacious 2-pane Cindy/Paseo layout) */}
          {docked.mounted ? (
            <>
              <Separator
                id="ut-inspector-resizer"
                data-testid="inspector-resizer"
                aria-label="调整检查器宽度"
                disableDoubleClick
                onDoubleClick={handleResetInspector}
                className="ut-resizer"
              />
              <Panel
                id="ut-inspector-panel"
                panelRef={inspectorPanelRef}
                defaultSize={`${inspectorW}px`}
                minSize="280px"
                maxSize="460px"
                groupResizeBehavior="preserve-pixel-size"
                className="h-full overflow-hidden"
              >
                <div ref={inspectorHostRef} className="h-full w-full overflow-hidden">
                  <div data-closing={docked.closing || undefined} className="ut-panel h-full">
                    <InspectorPane
                      selection={selection}
                      activeMatterId={activeMatterId}
                      onClear={() => onSelect(null)}
                      onClose={handleCloseInspector}
                      onSelect={onSelect}
                      onNavigate={handleNavigate}
                      onSelectThread={handleSelectThread}
                      onOpenMatter={(id) => handleOpenMatter(id)}
                      onOpenSettings={handleOpenSettings}
                    />
                  </div>
                </div>
              </Panel>
            </>
          ) : null}
        </Group>

        {/* Narrow-window (<1040px) Inspector Overlay */}
        {overlay.mounted ? (
          <div
            data-closing={overlay.closing || undefined}
            className="ut-fade absolute inset-0 z-30 flex justify-end bg-black/20 backdrop-blur-[1px]"
            onClick={handleCloseInspector}
          >
            <div
              ref={inspectorHostRef}
              role="dialog"
              aria-label="检查器"
              data-closing={overlay.closing || undefined}
              style={{ width: `min(${inspectorW}px, 86vw)` }}
              className="ut-panel h-full shadow-[var(--shadow-lg)]"
              onClick={(e) => e.stopPropagation()}
            >
              <InspectorPane
                selection={selection}
                activeMatterId={activeMatterId}
                onClear={() => onSelect(null)}
                onClose={handleCloseInspector}
                onSelect={onSelect}
                onNavigate={handleNavigate}
                onSelectThread={handleSelectThread}
                onOpenMatter={(id) => handleOpenMatter(id)}
                onOpenSettings={handleOpenSettings}
              />
            </div>
          </div>
        ) : null}
      </div>

      {/* Native <dialog closedby="any"> Global Search & Command Palette (⌘K) */}
      <CommandPalette
        open={cmdOpen}
        onClose={() => setCmdOpen(false)}
        onNavigate={handleNavigate}
        onSelectThread={handleSelectThread}
        onNewThread={handleNewThread}
        onOpenMatter={(id) => handleOpenMatter(id)}
        onToggleSidebar={() => setSidebarCollapsed((v) => !v)}
        onToggleInspector={toggleInspector}
        onOpenSettings={handleOpenSettings}
        rooms={activeRooms}
        specialists={specialists}
        onSelectRoom={handleSelectRoom}
        onCreateRoom={() => setCreateRoomOpen(true)}
        onOpenSpecialist={handleOpenSpecialist}
        onSelect={onSelect}
        onOpenTriage={() => setTriageOpen(true)}
        onOpenFile={(path) => setPreviewFilePath(path)}
      />

      {/* Global Sequential 「等你」 Triage Overlay (⌘⇧W) */}
      <WaitingTriageModal
        open={triageOpen}
        onClose={() => setTriageOpen(false)}
        onSelect={onSelect}
        onNavigate={handleNavigate}
        onOpenMatter={(id) => handleOpenMatter(id)}
      />

      {/* Multi-Agent War Room Creation Modal */}
      <CreateRoomModal
        open={createRoomOpen}
        onClose={() => setCreateRoomOpen(false)}
        specialists={specialists}
        onCreated={(room) => {
          setActiveRoomId(room.id)
          setRoomsViewOpen(true)
          reloadRooms()
          recordRecentVisited({ kind: 'room', id: room.id, title: room.title })
        }}
      />

      {/* Local File Preview Modal (for Command Palette page hits) */}
      <LocalFilePreviewModal
        open={previewFilePath !== null}
        path={previewFilePath}
        onClose={() => setPreviewFilePath(null)}
      />
    </div>
  )
}
