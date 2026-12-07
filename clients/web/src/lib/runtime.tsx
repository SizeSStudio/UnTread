import { useEffect, useMemo, useRef, useState } from 'react'
import { bridge, type LocalHubState, type ProgressStep, type UpdateState } from '../../../shared/src/bridge.ts'
import { boot, conn, presence, store, useConn, writes } from '../conn/client.ts'
import { refusalText, type Op } from '../../../shared/src/conn/writes.ts'
import { webDevice as device } from '../../../shared/src/device/web.ts'
import {
  UpdateBusyConfirmModal,
  UpdateFreezeOverlay,
  type BusyRunSummary,
  type BusyTaskSummary,
  type FreezeStepKey,
} from '../components/UpdateFreezeOverlay.tsx'
import { useList, useWrites } from '../store/hooks.ts'
import { formatApprovalNotificationBody } from './approvals.ts'
import { useWaitingCount } from './waiting.ts'

export { conn, useConn }

/** Attach visibilitychange, online, focus, and user-activity listeners; returns an unmount cleanup function. */
export function attachAppRuntimeListeners(
  doc: Pick<Document, 'visibilityState' | 'addEventListener' | 'removeEventListener'>,
  win: Pick<Window, 'addEventListener' | 'removeEventListener'>,
  targets: {
    presence: Pick<typeof presence, 'foreground' | 'activity'>
    conn: Pick<typeof conn, 'resumeForeground'>
  },
): () => void {
  const onVis = () => {
    const fg = doc.visibilityState === 'visible'
    targets.presence.foreground(fg)
    if (fg) targets.conn.resumeForeground()
  }
  const onOnline = () => {
    targets.conn.resumeForeground()
  }
  const onFocus = () => {
    targets.presence.foreground(true)
    targets.presence.activity()
  }
  const onActivity = () => targets.presence.activity()

  doc.addEventListener('visibilitychange', onVis)
  win.addEventListener('online', onOnline)
  win.addEventListener('focus', onFocus)
  win.addEventListener('pointerdown', onActivity, { passive: true })
  win.addEventListener('keydown', onActivity, { passive: true })
  win.addEventListener('wheel', onActivity, { passive: true })
  return () => {
    doc.removeEventListener('visibilitychange', onVis)
    win.removeEventListener('online', onOnline)
    win.removeEventListener('focus', onFocus)
    win.removeEventListener('pointerdown', onActivity)
    win.removeEventListener('keydown', onActivity)
    win.removeEventListener('wheel', onActivity)
  }
}

/** Wire boot(), incoming pair links, and DOM presence (visibilitychange + online + user activity). */
export function useAppRuntime(onPairLink?: (link: string) => void) {
  useEffect(() => {
    void boot()
  }, [])

  useEffect(() => {
    if (!onPairLink) return
    return device.onLink(onPairLink)
  }, [onPairLink])

  useEffect(() => attachAppRuntimeListeners(document, window, { presence, conn }), [])
}

/** Report which ref is currently on screen to Hub presence (suppresses redundant push). */
export function useViewing(ref: string | null) {
  useEffect(() => {
    presence.view(ref)
  }, [ref])
}

/**
 * Sync the 「等你」 count (lib/waiting.ts: the same number as the chat dock and 办事) to the Electron Dock badge, and
 * fire native OS notifications when a new pending approval arrives while the window is hidden or unfocused.
 */
export function useDesktopNotifications(onNavigateRef: (ref: string) => void) {
  const c = useConn()
  const pendingApprovals = useList(store, 'approval', (r) => r.data.status === 'pending')
  const waitingCount = useWaitingCount(store)
  const seenRef = useRef<Set<string> | null>(null)
  const navRef = useRef(onNavigateRef)
  navRef.current = onNavigateRef

  // Wire notification click -> in-app navigation
  useEffect(() => {
    const notify = bridge?.notify
    if (!notify?.onClick) return
    return notify.onClick((ref) => {
      if (ref) navRef.current(ref)
    })
  }, [])

  // Keep the macOS Dock badge on the 「等你」 count
  useEffect(() => {
    const notify = bridge?.notify
    if (!notify?.badge) return
    void notify.badge(waitingCount).catch(() => {})
  }, [waitingCount])

  // Notify on newly arriving pending approvals when unfocused/hidden (never spam on initial bootstrap;
  // strictly redact personal-domain drafts per §读5.1).
  useEffect(() => {
    if (c.s !== 'live') return
    const currentIds = new Set(pendingApprovals.map((r) => r.data.id))
    if (seenRef.current === null) {
      seenRef.current = currentIds
      return
    }
    const notify = bridge?.notify
    const unfocused = typeof document !== 'undefined' && (document.hidden || !document.hasFocus())
    if (notify?.show && unfocused) {
      for (const r of pendingApprovals) {
        if (seenRef.current.has(r.data.id)) continue
        const a = r.data
        const threadDomain = a.origin_lane ? store.threadByLane(a.origin_lane)?.data.domain ?? null : null
        const matterDomain = a.matter_id != null ? store.get('matter', String(a.matter_id))?.data.domain ?? null : null
        const body = formatApprovalNotificationBody(a, { threadDomain, matterDomain })
        void notify.show({
          title: 'UnTread · 等你点头',
          body,
          ref: `approval:${a.id}`,
        }).catch(() => {})
      }
    }
    seenRef.current = currentIds
  }, [c.s, pendingApprovals])
}

/** Read busy op and latest refusal for a write target (e.g. `approval:<id>`, `thread:<id>`). */
export function useTarget(target: string | null): { busy: Op | undefined; refusal: Op | undefined } {
  const busy = useWrites(writes, (w) => (target ? w.busy(target) : undefined))
  const refusal = useWrites(writes, (w) => (target ? w.refusal(target) : undefined))
  return { busy, refusal }
}

/** Desktop in-app updater (GitHub Releases, SHA-256 verified in Electron main). */
export function useDesktopUpdater(): {
  state: UpdateState | null
  check: () => void
  download: () => void
  quitAndInstall: () => void
  openRelease: () => void
} {
  const upd = bridge?.updater
  const [state, setState] = useState<UpdateState | null>(null)
  useEffect(() => {
    if (!upd) return
    let active = true
    void upd.state().then((s) => { if (active) setState(s) }).catch(() => {})
    const off = upd.onStatus((s) => { if (active) setState(s) })
    return () => { active = false; off() }
  }, [upd])

  return {
    state,
    check: () => { if (upd) void upd.check().then(setState).catch(() => {}) },
    download: () => { if (upd) void upd.download().then(setState).catch(() => {}) },
    quitAndInstall: () => {
      if (!upd) return
      const fn = upd.quitAndInstall ?? upd.download
      void fn().then(setState).catch(() => {})
    },
    openRelease: () => { if (state?.releaseUrl) void bridge?.link.open(state.releaseUrl) },
  }
}

export function RefusalBanner({ op, className = '' }: { op: Op | undefined; className?: string }) {
  if (!op || (op.state !== 'failed' && op.state !== 'conflict')) return null
  const headline = refusalText(op.status ?? 0)
  return (
    <div
      data-testid="refusal-banner"
      className={`flex items-start justify-between gap-2.5 px-3 py-2 rounded-[var(--r-inset)] border border-[var(--status-danger)]/25 bg-[var(--status-danger)]/8 text-xs text-[var(--status-danger)] ${className}`}
    >
      <div className="min-w-0 leading-relaxed">
        <span className="font-medium">{headline}</span>
        {op.error ? <span className="ml-1.5 opacity-85 break-words">{op.error}</span> : null}
      </div>
      <button
        type="button"
        onClick={() => writes.dismiss(op.id)}
        className="shrink-0 text-xs opacity-75 hover:opacity-100 underline underline-offset-2"
      >
        知道了
      </button>
    </div>
  )
}

function mapBootstrapStepToFreeze(step: ProgressStep): FreezeStepKey {
  switch (step) {
    case 'preflight':
    case 'clone':
      return 'download_verify'
    case 'stop_local':
    case 'upload':
      return 'stop_backup'
    case 'hub':
    case 'relay':
    case 'link':
    case 'pair':
      return 'swap_restart'
    case 'tunnel':
    case 'verify':
    case 'connecting':
      return 'verify_restore'
  }
}

export function UpdateBanner() {
  const { state, download, quitAndInstall, openRelease } = useDesktopUpdater()
  const c = useConn()
  const runningRuns = useList(store, 'run', (r) => r.data.status === 'running')
  const activeTasksRaw = useList(store, 'task', (r) => r.data.status === 'running' || r.data.status === 'queued')
  const [dismissed, setDismissed] = useState<string | null>(null)
  const [localHubState, setLocalHubState] = useState<LocalHubState | null>(null)
  const [localRestartFreezing, setLocalRestartFreezing] = useState(false)
  const [bootstrapFreezeStep, setBootstrapFreezeStep] = useState<FreezeStepKey | null>(null)
  const [pendingAction, setPendingAction] = useState<'download' | 'quitAndInstall' | null>(null)
  const prevLocalStateRef = useRef<LocalHubState['state'] | null>(null)
  const bootstrapSawDropRef = useRef(false)
  const connLiveRef = useRef(c.s === 'live')
  connLiveRef.current = c.s === 'live'

  // Observe embedded local Hub state (to warn before restart & freeze during live restart swap)
  useEffect(() => {
    const lh = bridge?.localHub
    if (!lh) return
    let live = true
    const apply = (next: LocalHubState) => {
      if (!live) return
      const prev = prevLocalStateRef.current
      prevLocalStateRef.current = next.state
      setLocalHubState(next)
      if (prev === 'running' && next.state === 'starting') {
        setLocalRestartFreezing(true)
      } else if (next.state === 'running' || next.state === 'error' || next.state === 'stopped') {
        setLocalRestartFreezing(false)
      }
    }
    void lh.status().then(apply).catch(() => {})
    const off = lh.onStatus(apply)
    return () => { live = false; off() }
  }, [])

  // Observe bootstrap hub upgrade/restart/migration progress so the UI freezes cleanly mid-swap
  useEffect(() => {
    const bs = bridge?.bootstrap
    if (!bs?.onProgress) return
    return bs.onProgress((step) => {
      if (connLiveRef.current || step === 'stop_local' || step === 'verify' || step === 'hub') {
        bootstrapSawDropRef.current = !connLiveRef.current
        setBootstrapFreezeStep(mapBootstrapStepToFreeze(step))
      }
    })
  }, [])

  // Auto-release bootstrap freeze once connection recovers, with a 90s inactivity watchdog if SSH fails mid-flight
  useEffect(() => {
    if (bootstrapFreezeStep === null) {
      bootstrapSawDropRef.current = false
      return
    }
    if (c.s !== 'live') {
      bootstrapSawDropRef.current = true
    } else if (bootstrapFreezeStep === 'verify_restore' || bootstrapSawDropRef.current) {
      const doneTimer = window.setTimeout(() => setBootstrapFreezeStep(null), 600)
      return () => window.clearTimeout(doneTimer)
    }
    const watchdog = window.setTimeout(() => setBootstrapFreezeStep(null), 90_000)
    return () => window.clearTimeout(watchdog)
  }, [bootstrapFreezeStep, c.s])

  const activeRuns: BusyRunSummary[] = useMemo(
    () =>
      runningRuns.map((r) => {
        const lane = r.data.lane
        const threadTitle = lane ? store.threadByLane(lane)?.data.title : null
        return {
          id: r.data.id,
          title: threadTitle || lane || `轮次 ${r.data.id.slice(0, 8)}`,
          role: r.data.role,
          model: r.data.model,
        }
      }),
    [runningRuns],
  )

  const activeTasks: BusyTaskSummary[] = useMemo(
    () =>
      activeTasksRaw.map((r) => ({
        id: r.data.id,
        goal: r.data.goal,
        status: r.data.status,
        agent: r.data.agent,
      })),
    [activeTasksRaw],
  )

  const localHubRunning = localHubState?.state === 'running'
  const hasBusyWork = activeRuns.length > 0 || activeTasks.length > 0

  const requestUpdateAction = (action: 'download' | 'quitAndInstall') => {
    if (hasBusyWork) {
      setPendingAction(action)
      return
    }
    if (action === 'quitAndInstall') quitAndInstall()
    else download()
  }

  const confirmBusyUpdate = () => {
    const action = pendingAction ?? 'download'
    setPendingAction(null)
    if (action === 'quitAndInstall') quitAndInstall()
    else download()
  }

  const isUpdaterFrozen = state?.status === 'installing' || state?.status === 'ready'
  const freezeOpen = Boolean(isUpdaterFrozen || bootstrapFreezeStep !== null || localRestartFreezing)

  const freezeStep: FreezeStepKey = isUpdaterFrozen
    ? state?.status === 'ready'
      ? 'verify_restore'
      : 'swap_restart'
    : bootstrapFreezeStep ?? (localRestartFreezing ? 'swap_restart' : 'download_verify')

  const freezeTitle = isUpdaterFrozen
    ? state?.status === 'ready'
      ? '更新已就绪，正在等待重启恢复'
      : '正在安装 UnTread 更新'
    : localRestartFreezing
      ? '正在重启本机主节点'
      : '正在升级并重启主节点'

  const freezeSubtitle = isUpdaterFrozen
    ? 'SHA-256 校验已通过。替换与重启期间界面已冻结以防并发写入，请耐心等待应用自动重启。'
    : '主节点停服备份、替换与恢复期间界面已暂时锁定，防止产生冲突写入。'

  const freezeDetail = state?.status === 'ready'
    ? '如果客户端未在数秒内自动重启，请点击下方按钮完成重启，或在已打开的 DMG 中替换应用。'
    : null

  const showBanner = Boolean(
    state
    && state.status !== 'idle'
    && state.status !== 'checking'
    && state.status !== 'up_to_date'
    && !(state.status === 'available' && dismissed === state.latestVersion),
  )

  if (!showBanner && !freezeOpen && pendingAction === null) return null

  let text = ''
  if (state?.status === 'available') text = `发现客户端新版本 v${state.latestVersion}（当前 v${state.currentVersion}）`
  else if (state?.status === 'downloading') text = `正在下载新版本 v${state.latestVersion ?? ''}… ${state.progressPct ?? 0}%`
  else if (state?.status === 'installing') text = 'SHA-256 校验通过，正在安装更新并准备重启…'
  else if (state?.status === 'ready') text = '更新已就绪（如未自动重启，请在打开的 DMG 中替换应用）'
  else if (state?.status === 'error') text = `更新失败：${state.error ?? '请稍后重试'}`

  return (
    <>
      {showBanner && state ? (
        <div
          data-testid="update-banner"
          className="flex items-center gap-2.5 px-4 py-1.5 bg-[var(--bg-surface)] border-b border-[var(--border-subtle)] text-xs"
        >
          <span className="w-2 h-2 rounded-full bg-[var(--accent)] shrink-0" />
          <span className="flex-1 truncate text-[var(--ink-secondary)]">{text}</span>
          {state.status === 'available' ? (
            <div className="flex items-center gap-1.5 shrink-0">
              <button
                type="button"
                data-testid="update-now"
                onClick={() => requestUpdateAction('download')}
                className="ut-btn-primary px-2.5 py-1 text-xs font-medium"
              >
                一键更新并重启
              </button>
              <button
                type="button"
                onClick={() => setDismissed(state.latestVersion)}
                className="ut-btn-ghost px-2 py-1 text-xs"
              >
                稍后
              </button>
            </div>
          ) : null}
          {state.status === 'error' && state.releaseUrl ? (
            <button type="button" onClick={openRelease} className="ut-btn-ghost px-2.5 py-1 text-xs shrink-0">
              打开发布页
            </button>
          ) : null}
        </div>
      ) : null}

      <UpdateBusyConfirmModal
        open={pendingAction !== null}
        targetVersion={state?.latestVersion ?? null}
        localHubRunning={localHubRunning}
        activeRuns={activeRuns}
        activeTasks={activeTasks}
        onCancel={() => setPendingAction(null)}
        onConfirm={confirmBusyUpdate}
      />

      <UpdateFreezeOverlay
        open={freezeOpen}
        title={freezeTitle}
        subtitle={freezeSubtitle}
        activeStep={freezeStep}
        versionLabel={state?.latestVersion ? `v${state.latestVersion}` : null}
        progressPct={state?.progressPct ?? null}
        detail={freezeDetail}
        canQuitAndInstall={state?.status === 'ready' && Boolean(bridge?.updater?.quitAndInstall)}
        onQuitAndInstall={quitAndInstall}
      />
    </>
  )
}

/** Format ISO timestamps or epoch ms into crisp Chinese relative / short timestamps. */
export function fmtTime(v: string | number | undefined | null): string {
  if (!v) return ''
  const d = typeof v === 'number' ? new Date(v) : new Date(v)
  if (Number.isNaN(d.getTime())) return String(v)
  const now = new Date()
  const sameDay =
    d.getFullYear() === now.getFullYear() && d.getMonth() === now.getMonth() && d.getDate() === now.getDate()
  const hh = String(d.getHours()).padStart(2, '0')
  const mm = String(d.getMinutes()).padStart(2, '0')
  if (sameDay) return `${hh}:${mm}`
  const diffDays = Math.floor((now.getTime() - d.getTime()) / 86_400_000)
  if (diffDays === 1) return `昨天 ${hh}:${mm}`
  if (diffDays > 1 && diffDays < 7) return `${diffDays}天前`
  return `${d.getMonth() + 1}/${d.getDate()} ${hh}:${mm}`
}

/** Format byte sizes cleanly. */
export function fmtBytes(n: number | undefined): string {
  if (n === undefined || n === null) return ''
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${(n / (1024 * 1024)).toFixed(1)} MB`
}
