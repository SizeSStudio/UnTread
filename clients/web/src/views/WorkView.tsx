import { useCallback, useEffect, useMemo, useState } from 'react'
import type { Event, Matter, Tidy } from '../../../../protocol/api/entities.ts'
import type { FeishuConnectorStatusRes } from '../../../../protocol/api/itself.ts'
import type { EventsRes, MattersRes, TidyRunRes } from '../../../../protocol/api/ledgers.ts'
import type { TracesRes } from '../../../../protocol/api/traces.ts'
import { bridge, type LocalHubState } from '../../../shared/src/bridge.ts'
import { store, useConn, w5 } from '../conn/client.ts'
import { useList } from '../store/hooks.ts'
import { isEnded } from '../../../shared/src/task/status.ts'
import { ActionTracePanel } from '../components/ActionTracePanel.tsx'
import { MatterDetailView } from '../components/MatterDetailView.tsx'
import {
  compareActiveApprovals,
  hasAlertDelivery,
  isRetainedApproval,
  useDismissedDeliveries,
} from '../lib/approvals.ts'
import { MotionIndicator } from '../lib/motion.ts'
import { useViewing } from '../lib/runtime.tsx'
import { useWaitingCount } from '../lib/waiting.ts'
import { isLocalOnlyNodes } from '../lib/task-capsule.ts'
import {
  mergeStoreEvents,
  useHubGet,
  type InspectorSelection,
  type OpenSettingsHandler,
  type WorkTab,
} from '../lib/workbench.ts'
import { ApprovalsTab } from './work/ApprovalsTab.tsx'
import { MattersTab } from './work/MattersTab.tsx'
import { TasksTab } from './work/TasksTab.tsx'
import { TidyEventsTab } from './work/TidyEventsTab.tsx'
import { WorkRuntimeStrip } from './work/WorkRuntimeStrip.tsx'

export function WorkView({
  selection,
  onSelect,
  onOpenSettings,
  requestedTab,
  requestedTabSeq = 0,
  activeMatterId = null,
  onOpenMatter,
  onOpenThread,
  onOpenTaskThread,
  onNewMatterThread,
}: {
  selection: InspectorSelection
  onSelect: (sel: InspectorSelection) => void
  onOpenSettings?: OpenSettingsHandler
  requestedTab?: WorkTab
  requestedTabSeq?: number
  activeMatterId?: string | null
  onOpenMatter?: (id: string | null) => void
  onOpenThread?: (threadId: string) => void
  onOpenTaskThread?: (taskId: string, threadId: string | null) => void
  onNewMatterThread?: (matterId: number, domain: 'work' | 'personal') => void
}) {
  useViewing('work')
  const [tab, setTab] = useState<WorkTab>(requestedTab ?? 'approvals')
  const [showTraces, setShowTraces] = useState(false)
  const [matterFilter, setMatterFilter] = useState<'open' | 'all'>('open')
  const [eventView, setEventView] = useState<'auto' | 'open' | 'all'>('auto')
  const [eventSourceFilter, setEventSourceFilter] = useState<'all' | 'feishu' | 'mail' | 'other'>('all')
  const [localStatus, setLocalStatus] = useState<LocalHubState | null>(null)
  const [tidyRunBusy, setTidyRunBusy] = useState(false)
  const [tidyRunBanner, setTidyRunBanner] = useState<string | null>(null)
  const [tidyRunErr, setTidyRunErr] = useState<string | null>(null)

  useEffect(() => {
    if (requestedTabSeq > 0 && requestedTab) {
      setShowTraces(false)
      setTab(requestedTab)
    }
  }, [requestedTab, requestedTabSeq])

  const connState = useConn()
  const approvals = useList(store, 'approval')
  const tasks = useList(store, 'task')
  const nodes = useList(store, 'node')
  const reads = useList(store, 'read')
  const storeEvents = useList(store, 'event')
  const threadRecs = useList(store, 'thread')
  const threads = useMemo(() => threadRecs.map((r) => r.data), [threadRecs])

  useEffect(() => {
    const lh = bridge?.localHub
    if (!lh) return
    void lh.status().then(setLocalStatus).catch(() => {})
    return lh.onStatus(setLocalStatus)
  }, [])

  // Fetch Matters, Tidy, all recent Events (including fyi/seen), and Feishu Observer status
  const { data: mattersRes, reload: reloadMatters } = useHubGet<MattersRes>('/api/v1/matters', { status: matterFilter })
  const { data: tidyRes, reload: reloadTidy } = useHubGet<{ seq: number; items: Tidy[] }>('/api/v1/tidy')
  const { data: eventsRes, reload: reloadEvents } = useHubGet<EventsRes>('/api/v1/events')
  const { data: feishuStatus, reload: reloadFeishuStatus } = useHubGet<FeishuConnectorStatusRes>('/api/v1/connectors/feishu/status')
  const { data: traceSummary } = useHubGet<TracesRes>('/api/v1/traces', { limit: '1' })
  const storeMatters = useList(store, 'matter')

  useEffect(() => {
    if (mattersRes?.matters) {
      for (const m of mattersRes.matters) store.current('matter', m, mattersRes.seq)
    }
  }, [mattersRes])

  useEffect(() => {
    if (tidyRes?.items) {
      for (const t of tidyRes.items) store.current('tidy', t, tidyRes.seq)
    }
  }, [tidyRes])

  useEffect(() => {
    if (eventsRes?.events) {
      for (const ev of eventsRes.events) store.current('event', ev, eventsRes.seq)
    }
  }, [eventsRes])

  const { dismissed: dismissedDeliveries, storageWarning: dismissStorageWarning, dismiss: dismissDelivery } = useDismissedDeliveries()
  const pendingApprovals = useMemo(
    () =>
      approvals
        .filter((a) => isRetainedApproval(a.data, dismissedDeliveries))
        .sort((a, b) => compareActiveApprovals(a.data, b.data)),
    [approvals, dismissedDeliveries],
  )
  const historyApprovals = useMemo(
    () =>
      approvals
        .filter((a) => !isRetainedApproval(a.data, dismissedDeliveries))
        .sort((a, b) => b.data.ts - a.data.ts),
    [approvals, dismissedDeliveries],
  )
  // 「等你」: the same number as the chat dock and the badges (lib/waiting.ts)
  const waitingCount = useWaitingCount(store)
  const hasApprovalDeliveryAlert = useMemo(
    () => pendingApprovals.some((a) => hasAlertDelivery(a.data)),
    [pendingApprovals],
  )

  const shownMatters: Matter[] = useMemo(() => {
    const list = mattersRes?.matters ?? storeMatters.map((r) => r.data)
    const filtered = matterFilter === 'open' ? list.filter((m) => m.status !== 'done' && m.status !== 'dropped' && m.status !== 'merged') : list
    return [...filtered].sort((a, b) => (b.last_activity_at ?? b.opened_at ?? 0) - (a.last_activity_at ?? a.opened_at ?? 0))
  }, [mattersRes, storeMatters, matterFilter])

  const tidyItems: Tidy[] = tidyRes?.items ?? []
  const allEvents: Event[] = useMemo(
    () => mergeStoreEvents(eventsRes?.events, storeEvents),
    [eventsRes?.events, storeEvents],
  )
  const openEvents: Event[] = useMemo(() => allEvents.filter((e) => e.state === 'open'), [allEvents])
  const effectiveEventView: 'open' | 'all' =
    eventView === 'auto' ? (openEvents.length === 0 && allEvents.length > 0 ? 'all' : 'open') : eventView
  const eventBaseList: Event[] = effectiveEventView === 'all' ? allEvents : openEvents
  const shownEvents: Event[] = useMemo(() => {
    if (eventSourceFilter === 'all') return eventBaseList
    return eventBaseList.filter((ev) => {
      const src = (ev.source || '').toLowerCase()
      if (eventSourceFilter === 'feishu') return src.includes('feishu') || src.includes('lark')
      if (eventSourceFilter === 'mail') return src.includes('mail') || src.includes('email') || src.includes('imap')
      return !src.includes('feishu') && !src.includes('lark') && !src.includes('mail') && !src.includes('email') && !src.includes('imap')
    })
  }, [eventBaseList, eventSourceFilter])
  const feishuEventCount = useMemo(
    () => eventBaseList.filter((ev) => /feishu|lark/i.test(ev.source || '')).length,
    [eventBaseList],
  )
  const onlineNodesCount = useMemo(() => nodes.filter((n) => n.data.status === 'online').length, [nodes])
  const localOnly = useMemo(() => isLocalOnlyNodes(nodes.map((n) => n.data)), [nodes])
  const softTasksLabel = localOnly || nodes.length === 0
  const localKbOnline = useMemo(() => nodes.some((n) => n.data.id === 'local' && n.data.status === 'online'), [nodes])

  const reloadAll = useCallback(() => {
    reloadMatters()
    reloadTidy()
    reloadEvents()
  }, [reloadMatters, reloadTidy, reloadEvents])

  const handleRunTidyNow = async () => {
    if (tidyRunBusy) return
    setTidyRunBusy(true)
    setTidyRunErr(null)
    const r = await w5.runTidyNow(14)
    setTidyRunBusy(false)
    if (!r.ok) {
      setTidyRunErr(r.error || '整理失败，请稍后再试')
      return
    }
    const body = r.body as TidyRunRes | undefined
    if (body) {
      const parts: string[] = []
      if (body.created_matters > 0) parts.push(`新立 ${body.created_matters} 件事`)
      if (body.attached_events > 0) parts.push(`归入 ${body.attached_events} 条动态`)
      if (body.linked_threads > 0) parts.push(`关联 ${body.linked_threads} 条对话`)
      if (body.filtered_noise > 0) parts.push(`过滤 ${body.filtered_noise} 条播报噪音`)
      if (body.settled_watches > 0) parts.push(`收口 ${body.settled_watches} 条要盯`)
      const suffix = body.degraded_to_rules ? '（已用轻量规则完成）' : ''
      setTidyRunBanner(
        parts.length > 0
          ? `已自动理顺：${parts.join(' · ')}${suffix}`
          : `近期动态均已理顺，暂无新的待建事项${suffix}`,
      )
    } else {
      setTidyRunBanner('已完成近期动态整理')
    }
    reloadAll()
  }

  const tidyBadgeCount =
    tidyItems.length + openEvents.filter((e) => e.level === 'reply' || e.level === 'decide' || !e.matter_id).length

  const tabs: { id: WorkTab; label: string; count: number }[] = [
    { id: 'approvals', label: '等你点头', count: waitingCount },
    { id: 'matters', label: '在办的事', count: shownMatters.length },
    { id: 'tasks', label: softTasksLabel ? '后台任务' : '任务与节点', count: tasks.filter((t) => !isEnded(t.data)).length },
    { id: 'tidy', label: '整理与收件', count: tidyBadgeCount },
  ]

  // #124: Wide-canvas single-matter primary view takes full main stage when a matter is opened.
  if (activeMatterId != null) {
    return (
      <MatterDetailView
        matterId={activeMatterId}
        onBack={() => {
          setShowTraces(false)
          setTab('matters')
          onOpenMatter?.(null)
        }}
        onSelect={onSelect}
        onOpenMatter={(id) => onOpenMatter?.(id)}
        onOpenThread={(tid) => onOpenThread?.(tid)}
        onNewMatterThread={(mid, domain) => onNewMatterThread?.(mid, domain)}
      />
    )
  }

  return (
    <div className="h-full flex flex-col overflow-hidden">
      {/* Header + Segmented Tabs */}
      <div className="shrink-0 px-6 pt-5 pb-3 border-b border-[var(--border-subtle)] bg-[var(--bg-canvas)]">
        <div className="flex items-center justify-between gap-4 flex-wrap">
          <div>
            <h1 className="text-[18px] font-semibold tracking-tight text-[var(--ink-primary)]">办事工作台</h1>
            <p className="text-xs text-[var(--ink-tertiary)] mt-0.5">
              {softTasksLabel
                ? '聚焦等你点头与自动分拣出的在办事项收件箱 · 后台 Agent 线程点击直入主画布'
                : '聚焦等你点头、自动分拣的在办事项收件箱与节点后台任务 · 点击任务直入主画布'}
            </p>
          </div>
          <div data-motion-group role="tablist" aria-label="办事分区" className="flex items-center gap-1 p-1 rounded-[var(--r-card)] bg-[var(--bg-subtle)] border border-[var(--border-subtle)]">
            {tabs.map((t) => (
              <button
                key={t.id}
                type="button"
                role="tab"
                aria-selected={!showTraces && tab === t.id}
                data-testid={`work-tab-${t.id}`}
                onClick={() => { setShowTraces(false); setTab(t.id) }}
                className={`relative isolate px-3 py-1.5 rounded-[var(--r-inset)] text-xs font-medium transition-colors inline-flex items-center gap-1.5 ${
                  !showTraces && tab === t.id
                    ? 'text-[var(--ink-primary)]'
                    : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
                }`}
              >
                {!showTraces && tab === t.id ? (
                  <MotionIndicator className="rounded-[var(--r-inset)] bg-[var(--bg-surface)] shadow-[var(--shadow-sm)]" />
                ) : null}
                <span>{t.label}</span>
                {t.count > 0 ? (
                  <span
                    data-testid={`work-tab-count-${t.id}`}
                    className={`px-1.5 rounded-full text-[10px] ut-num ${
                      t.id === 'approvals'
                        ? hasApprovalDeliveryAlert
                          ? 'bg-[var(--status-danger)] text-white'
                          : 'bg-[var(--status-warn)] text-white'
                        : 'bg-[var(--bg-subtle)] text-[var(--ink-tertiary)]'
                    }`}
                  >
                    {t.count}
                  </span>
                ) : null}
              </button>
            ))}
          </div>
        </div>

        <WorkRuntimeStrip
          connState={connState}
          localStatus={localStatus}
          onlineNodesCount={onlineNodesCount}
          totalNodesCount={nodes.length}
          localOnly={localOnly}
          localKbOnline={localKbOnline}
          feishuStatus={feishuStatus}
          feishuEventCount={feishuEventCount}
          traceSummary={traceSummary}
          showTraces={showTraces}
          onOpenTasksTab={() => {
            setShowTraces(false)
            setTab('tasks')
          }}
          onOpenFeishuEvents={() => {
            setShowTraces(false)
            setTab('tidy')
            setEventSourceFilter('feishu')
          }}
          onToggleTraces={() => setShowTraces((v) => !v)}
        />
      </div>

      {/* Main Content */}
      <div className="flex-1 overflow-y-auto px-6 py-5">
        <div className="max-w-[920px] flex flex-col gap-4">
          {showTraces ? (
            <div className="flex flex-col gap-3">
              <div className="flex items-center justify-between gap-2 flex-wrap">
                <div>
                  <div className="text-sm font-semibold text-[var(--ink-primary)]">执行与审计轨迹</div>
                  <div className="text-xs text-[var(--ink-tertiary)] mt-0.5">
                    分拣、推送、审批、镜头、任务与守卫全链路留痕；点击任意条目在右侧检查器查看时间线。
                  </div>
                </div>
                <button
                  type="button"
                  onClick={() => setShowTraces(false)}
                  className="ut-btn-ghost px-2.5 py-1 text-xs"
                >
                  返回办事视图
                </button>
              </div>
              <ActionTracePanel
                selection={selection}
                onSelect={onSelect}
                onOpenSettings={onOpenSettings}
              />
            </div>
          ) : null}

          {!showTraces && tab === 'approvals' ? (
            <ApprovalsTab
              pendingApprovals={pendingApprovals}
              historyApprovals={historyApprovals}
              dismissStorageWarning={dismissStorageWarning}
              onDismissDelivery={dismissDelivery}
              onSelect={onSelect}
            />
          ) : null}

          {!showTraces && tab === 'matters' ? (
            <MattersTab
              matterFilter={matterFilter}
              onChangeFilter={setMatterFilter}
              shownMatters={shownMatters}
              activeMatterId={activeMatterId}
              selection={selection}
              tidyRunBusy={tidyRunBusy}
              tidyRunBanner={tidyRunBanner}
              tidyRunErr={tidyRunErr}
              onRunTidyNow={() => void handleRunTidyNow()}
              onDismissTidyBanner={() => setTidyRunBanner(null)}
              onReloadMatters={reloadMatters}
              onReloadAll={reloadAll}
              onOpenMatter={onOpenMatter}
              onSelect={onSelect}
              threads={threads}
              onNewMatterThread={onNewMatterThread}
            />
          ) : null}

          {!showTraces && tab === 'tasks' ? (
            <TasksTab
              tasks={tasks}
              nodes={nodes}
              reads={reads}
              selection={selection}
              onSelect={onSelect}
              onOpenTaskThread={onOpenTaskThread}
            />
          ) : null}

          {!showTraces && tab === 'tidy' ? (
            <TidyEventsTab
              feishuStatus={feishuStatus}
              tidyItems={tidyItems}
              allEvents={allEvents}
              openEvents={openEvents}
              shownEvents={shownEvents}
              shownMatters={shownMatters}
              effectiveEventView={effectiveEventView}
              eventSourceFilter={eventSourceFilter}
              feishuEventCount={feishuEventCount}
              tidyRunBusy={tidyRunBusy}
              tidyRunBanner={tidyRunBanner}
              tidyRunErr={tidyRunErr}
              selection={selection}
              onChangeEventView={setEventView}
              onChangeEventSourceFilter={setEventSourceFilter}
              onRunTidyNow={() => void handleRunTidyNow()}
              onDismissTidyBanner={() => setTidyRunBanner(null)}
              onReloadTidy={reloadTidy}
              onReloadEvents={reloadEvents}
              onReloadMatters={reloadMatters}
              onReloadFeishuStatus={reloadFeishuStatus}
              onOpenMatter={onOpenMatter}
              onSelect={onSelect}
            />
          ) : null}
        </div>
      </div>
    </div>
  )
}
