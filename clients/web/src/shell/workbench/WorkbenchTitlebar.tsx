import { useEffect, useRef, useState, type RefObject } from 'react'
import { bridge, type LocalHubState, type Pairing as BridgePairing, type TunnelStatus } from '../../../../shared/src/bridge.ts'
import { actions, conn, store, type useConn, type useHubMeta, type usePairing } from '../../conn/client.ts'
import { BrandMark, Icon } from '../../lib/icons.tsx'
import { useTarget } from '../../lib/runtime.tsx'
import { useTheme } from '../../lib/theme.ts'
import type { NavTab, OpenSettingsHandler } from '../../lib/workbench.ts'
import { useEntity } from '../../store/hooks.ts'
import type { WorkbenchMode } from './companion-mode.ts'

const IS_ELECTRON_MAC =
  typeof navigator !== 'undefined' && Boolean(bridge) && /Mac/i.test(navigator.userAgent)

export type ConnStatusMeta = { label: string; dot: string; clickable: boolean }

const TUNNEL_STATE_ZH: Record<string, string> = {
  off: '未开启',
  starting: '连接中',
  up: '已连通',
  reconnecting: '重连中',
  error: '异常',
}

export function connStatusMeta(s: ReturnType<typeof useConn>): ConnStatusMeta {
  switch (s.s) {
    case 'live':
      return { label: '已加密连通', dot: 'bg-[var(--status-ok)]', clickable: false }
    case 'connecting':
    case 'handshake':
    case 'auth':
    case 'sync':
      return { label: '正在连通主节点…', dot: 'bg-[var(--status-warn)] animate-pulse', clickable: false }
    case 'waiting_hub':
      return { label: '等待主节点上线', dot: 'bg-[var(--status-warn)]', clickable: true }
    case 'retry':
      return { label: '正在重连…', dot: 'bg-[var(--status-warn)] animate-pulse', clickable: true }
    case 'auth_failed':
      return { label: '认证已失效', dot: 'bg-[var(--status-danger)]', clickable: true }
    case 'pair_failed':
      return { label: '配对未通过', dot: 'bg-[var(--status-danger)]', clickable: false }
    case 'upgrade':
      return { label: '需要更新客户端', dot: 'bg-[var(--status-danger)]', clickable: false }
    default:
      return { label: '未配对', dot: 'bg-[var(--ink-tertiary)]', clickable: false }
  }
}

export function WorkbenchTitlebar({
  workspaceTitle,
  activeTab,
  connState,
  connMeta,
  pairing,
  pairMeta,
  tunnel,
  localStatus,
  hubMeta,
  cmdOpen,
  inspectorShown,
  inspectorToggleRef,
  onToggleSidebar,
  onNewThread,
  onToggleInspector,
  onOpenSettings,
  waitingCount = 0,
  onOpenTriage,
  workbenchMode = 'pro',
  onToggleWorkbenchMode,
}: {
  workspaceTitle: string
  activeTab: NavTab
  connState: ReturnType<typeof useConn>
  connMeta: ConnStatusMeta
  pairing: ReturnType<typeof usePairing>
  pairMeta: BridgePairing | null
  tunnel: TunnelStatus | null
  localStatus: LocalHubState | null
  hubMeta: ReturnType<typeof useHubMeta>
  cmdOpen: boolean
  inspectorShown: boolean
  inspectorToggleRef: RefObject<HTMLButtonElement | null>
  onToggleSidebar: () => void
  onNewThread: (opts?: 'work' | 'personal' | { domain?: 'work' | 'personal'; matterId?: number }) => void
  onToggleInspector: () => void
  onOpenSettings: OpenSettingsHandler
  waitingCount?: number
  onOpenTriage?: () => void
  workbenchMode?: WorkbenchMode
  onToggleWorkbenchMode?: () => void
}) {
  const { resolved, toggle } = useTheme()
  const ease = useEntity(store, 'ease', 'ease')?.data
  const easeOn = ease?.on === true
  const { busy: easeBusy } = useTarget('ease')
  const [diagOpen, setDiagOpen] = useState(false)
  const [nowMs, setNowMs] = useState(() => Date.now())
  const diagRef = useRef<HTMLDivElement>(null)

  // Countdown tick while Diagnostics popover is open and connection is waiting to retry
  useEffect(() => {
    if (!diagOpen || (connState.s !== 'retry' && connState.s !== 'waiting_hub')) return
    setNowMs(Date.now())
    const id = window.setInterval(() => setNowMs(Date.now()), 500)
    return () => window.clearInterval(id)
  }, [diagOpen, connState.s])

  useEffect(() => {
    if (!diagOpen) return
    const onDown = (e: MouseEvent) => {
      if (diagRef.current && !diagRef.current.contains(e.target as Node)) setDiagOpen(false)
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !cmdOpen && !e.defaultPrevented) {
        e.preventDefault()
        setDiagOpen(false)
      }
    }
    document.addEventListener('mousedown', onDown)
    window.addEventListener('keydown', onKeyDown)
    return () => {
      document.removeEventListener('mousedown', onDown)
      window.removeEventListener('keydown', onKeyDown)
    }
  }, [diagOpen, cmdOpen])

  const retryCountdownSec =
    (connState.s === 'retry' || connState.s === 'waiting_hub')
      ? Math.max(0, Math.ceil((connState.at - nowMs) / 1000))
      : null

  const isLocalMode = Boolean(pairing && pairMeta?.mode === 'local')
  const remoteHost = pairMeta?.host || tunnel?.host || null

  return (
    <header
      data-testid="workbench-titlebar"
      className={`relative z-30 h-[42px] shrink-0 flex items-center justify-between px-3 border-b border-[var(--border-subtle)] bg-[var(--bg-rail)]/90 backdrop-blur-md ut-drag select-none ${
        IS_ELECTRON_MAC ? 'pl-[78px]' : ''
      }`}
    >
      {/* Left cluster */}
      <div className="flex items-center gap-1.5 ut-no-drag min-w-0">
        <button
          type="button"
          data-testid="toggle-sidebar"
          onClick={onToggleSidebar}
          title="折叠 / 展开左侧栏 (⌘B)"
          className="p-1.5 rounded-[var(--r-inset)] text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
        >
          <Icon name="sidebar" size={15} />
        </button>
        <button
          type="button"
          data-testid="titlebar-new-thread"
          onClick={() => onNewThread('work')}
          title="新建工作对话 (⌘N；⌘⇧N 私人对话)"
          className="p-1.5 rounded-[var(--r-inset)] text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
        >
          <Icon name="plus" size={15} />
        </button>

        <div className="h-3.5 w-px bg-[var(--border-subtle)] mx-1" />

        <div className="flex items-center gap-2 min-w-0">
          <BrandMark size={22} />
          <span className="text-sm font-semibold text-[var(--ink-primary)] shrink-0">
            UnTread
          </span>
          <span className="text-[var(--ink-tertiary)] text-xs">/</span>
          <span className="text-[13.5px] text-[var(--ink-secondary)] truncate">{workspaceTitle}</span>
        </div>
      </div>

      {/* Right cluster */}
      <div className="flex items-center gap-1.5 ut-no-drag shrink-0">
        {waitingCount > 0 && onOpenTriage ? (
          <button
            type="button"
            data-testid="titlebar-triage-btn"
            onClick={onOpenTriage}
            title="连续处理「等你」(⌘⇧W)"
            className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-[var(--status-warn)]/35 bg-[var(--status-pending-bg)] text-xs font-medium text-[var(--status-warn)] hover:opacity-90 transition-opacity"
          >
            <span className="w-1.5 h-1.5 rounded-full bg-[var(--status-warn)]" />
            <span className="ut-num">等你 {waitingCount}</span>
            <span className="hidden md:inline font-mono text-[10.5px] opacity-80">⌘⇧W</span>
          </button>
        ) : null}

        {/* Progressive workspace mode toggle: 素净陪伴 vs 专业工作台 (default 'pro' keeps E2E/visual baselines identical) */}
        {onToggleWorkbenchMode ? (
          <button
            type="button"
            data-testid="titlebar-mode-toggle"
            data-workbench-mode={workbenchMode}
            aria-pressed={workbenchMode === 'calm'}
            aria-label="切换素净陪伴 / 专业工作台视图"
            onClick={onToggleWorkbenchMode}
            title={
              workbenchMode === 'calm'
                ? '当前素净陪伴 · 点击切换素净陪伴 / 专业工作台视图'
                : '当前专业工作台 · 点击切换素净陪伴 / 专业工作台视图'
            }
            className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border text-xs transition-colors ${
              workbenchMode === 'calm'
                ? 'border-[var(--accent)]/35 bg-[var(--accent-soft)] text-[var(--accent)] font-medium'
                : 'border-[var(--border-subtle)] bg-[var(--bg-surface)]/80 text-[var(--ink-secondary)] hover:border-[var(--border-strong)] hover:text-[var(--ink-primary)]'
            }`}
          >
            <Icon name={workbenchMode === 'calm' ? 'self' : 'sliders'} size={12} />
            <span>{workbenchMode === 'calm' ? '素净' : '工作台'}</span>
          </button>
        ) : null}

        {/* Dedicated quiet 省心模式 toggle pill (separated from model tier dropdown) */}
        {pairing ? (
          <button
            type="button"
            data-testid="titlebar-ease-toggle"
            aria-pressed={easeOn}
            disabled={Boolean(easeBusy)}
            onClick={() => void actions.setEase(!easeOn)}
            title={
              easeOn
                ? '省心模式已开启：只推必须你拍板的事项，点击关闭'
                : '省心模式已关闭：点击开启以减少非必要打扰'
            }
            className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border text-xs transition-colors disabled:opacity-50 ${
              easeOn
                ? 'border-[var(--status-ok)]/35 bg-[var(--status-online-bg)] text-[var(--status-ok)] font-medium'
                : 'border-[var(--border-subtle)] bg-[var(--bg-surface)]/80 text-[var(--ink-secondary)] hover:border-[var(--border-strong)] hover:text-[var(--ink-primary)]'
            }`}
          >
            <span
              className={`w-1.5 h-1.5 rounded-full ${
                easeOn ? 'bg-[var(--status-ok)]' : 'bg-[var(--ink-tertiary)]/60'
              }`}
            />
            <span>省心</span>
          </button>
        ) : null}

        {/* Connection Status Pill + Diagnostics Popover */}
        <div ref={diagRef} className="relative">
          <button
            type="button"
            data-testid="conn-status-pill"
            data-conn={connState.s}
            onClick={() => setDiagOpen((v) => !v)}
            title="查看连接诊断、运行形态与主节点版本"
            className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-[var(--border-subtle)] bg-[var(--bg-surface)]/80 hover:border-[var(--border-strong)] text-xs text-[var(--ink-secondary)] transition-colors"
          >
            <span className={`w-1.5 h-1.5 rounded-full ${connMeta.dot}`} />
            <span>{connMeta.label}</span>
            {pairing ? (
              <span
                data-testid="run-mode-badge"
                className={[
                  'ml-0.5 px-1.5 py-px rounded-full text-xs font-medium border',
                  isLocalMode
                    ? 'bg-[var(--accent-soft)] text-[var(--accent)] border-[var(--accent)]/25'
                    : 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)] border-[var(--border-subtle)]',
                ].join(' ')}
              >
                {isLocalMode
                  ? localStatus?.managedBy === 'launchd'
                    ? 'Mac 常驻'
                    : '本机运行'
                  : 'VPS 常驻'}
              </span>
            ) : null}
          </button>

          {diagOpen ? (
            <div
              data-testid="conn-diag-popover"
              className="ut-pop origin-top-right absolute right-0 top-full mt-1.5 z-40 w-[316px] ut-card shadow-[var(--shadow-lg)] p-3.5 flex flex-col gap-2.5 text-xs select-text"
            >
              <div className="flex items-center justify-between gap-2">
                <div className="flex items-center gap-1.5 font-semibold text-[var(--ink-primary)]">
                  <span className={`w-2 h-2 rounded-full ${connMeta.dot}`} />
                  <span>{connMeta.label}</span>
                </div>
                {hubMeta?.hub_sha ? (
                  <span className="font-mono text-xs px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] text-[var(--ink-secondary)]">
                    hub {hubMeta.hub_sha.slice(0, 7)}
                  </span>
                ) : null}
              </div>

              {/* Run Mode Banner (Local vs Remote VPS) */}
              {pairing ? (
                isLocalMode ? (
                  <div className="rounded-[var(--r-inset)] border border-[var(--accent)]/25 bg-[var(--accent-soft)]/45 p-2.5 flex flex-col gap-1.5">
                    <div className="flex items-center justify-between gap-2">
                      <span className="inline-flex items-center gap-1 text-xs font-semibold text-[var(--accent)]">
                        {localStatus?.managedBy === 'launchd' ? 'Mac launchd 常驻服务' : '本机内置运行'}
                      </span>
                      <button
                        type="button"
                        data-testid="diag-migrate-vps"
                        onClick={() => { setDiagOpen(false); onOpenSettings('devices') }}
                        className="text-xs font-medium text-[var(--accent)] hover:underline"
                      >
                        服务与迁移 →
                      </button>
                    </div>
                    <div className="text-xs text-[var(--ink-secondary)] leading-snug">
                      {localStatus?.managedBy === 'launchd'
                        ? '独立于客户端生命周期，关闭窗口后后端仍持续在线 · 本地加密回环'
                        : '随桌面端启动 · 可运行 scripts/install-mac-services.sh 升级为 launchd 常驻'}
                    </div>
                  </div>
                ) : (
                  <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/65 px-2.5 py-2 flex items-center justify-between gap-2 text-xs">
                    <span className="font-medium text-[var(--ink-primary)]">VPS 常驻</span>
                    <span className="font-mono text-[var(--ink-secondary)] truncate max-w-[180px]">
                      {remoteHost ? remoteHost : '7×24 云端主节点'}
                    </span>
                  </div>
                )
              ) : null}

              {connState.s === 'retry' || connState.s === 'pair_failed' ? (
                <div className="px-2.5 py-1.5 rounded-[var(--r-micro)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)] break-words">
                  {connState.why}
                </div>
              ) : null}

              {retryCountdownSec !== null ? (
                <div className="text-xs text-[var(--ink-tertiary)] ut-num">
                  预计 {retryCountdownSec}s 后自动重连…
                </div>
              ) : null}

              <div className="border-t border-[var(--border-subtle)] pt-2 flex flex-col gap-1 text-xs text-[var(--ink-secondary)]">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[var(--ink-tertiary)]">配对中继</span>
                  <span className="font-mono truncate max-w-[185px]">{pairing?.relay ?? '未配对'}</span>
                </div>
                {!isLocalMode && tunnel ? (
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-[var(--ink-tertiary)]">SSH 隧道</span>
                    <span className="font-mono">
                      {TUNNEL_STATE_ZH[tunnel.state] ?? tunnel.state}{tunnel.host ? ` · ${tunnel.host}` : ''}
                    </span>
                  </div>
                ) : null}
                {hubMeta ? (
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-[var(--ink-tertiary)]">协议版本</span>
                    <span className="font-mono ut-num">v{hubMeta.protocol.current} (min v{hubMeta.protocol.min})</span>
                  </div>
                ) : null}
              </div>

              <div className="pt-1 flex items-center gap-1.5 flex-wrap">
                {connMeta.clickable ? (
                  <button
                    type="button"
                    onClick={() => { conn.retryNow(); setDiagOpen(false) }}
                    className="ut-btn-primary px-2.5 py-1 text-xs font-medium"
                  >
                    立即重连
                  </button>
                ) : null}
                <button
                  type="button"
                  onClick={() => { setDiagOpen(false); onOpenSettings('devices') }}
                  className="ut-btn-sec px-2.5 py-1 text-xs"
                >
                  主节点与迁移
                </button>
                <button
                  type="button"
                  onClick={() => { setDiagOpen(false); onOpenSettings('status') }}
                  className="ut-btn-ghost px-2.5 py-1 text-xs"
                >
                  运行状态
                </button>
              </div>
            </div>
          ) : null}
        </div>

        <button
          type="button"
          data-testid="theme-toggle"
          onClick={toggle}
          aria-label={resolved === 'dark' ? '切到浅色主题' : '切到深色主题'}
          title={
            resolved === 'dark'
              ? '当前深色（寒山银墨）· 点击切到浅色（素瓷靛水）'
              : '当前浅色（素瓷靛水）· 点击切到深色（寒山银墨）'
          }
          className="inline-flex items-center gap-1 px-2 py-1 rounded-[var(--r-inset)] text-xs text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors"
        >
          <Icon name={resolved === 'dark' ? 'sun' : 'moon'} size={14} />
          <span className="hidden sm:inline">{resolved === 'dark' ? '切浅色' : '切深色'}</span>
        </button>

        {activeTab !== 'settings' && (activeTab !== 'kb' || inspectorShown) ? (
          <button
            ref={inspectorToggleRef}
            type="button"
            data-testid="toggle-inspector"
            aria-pressed={inspectorShown}
            aria-label="显示 / 隐藏右侧检查器"
            onClick={onToggleInspector}
            title="显示 / 隐藏右侧检查器 (⌘\)"
            className={`p-1.5 rounded-[var(--r-inset)] transition-colors ${
              inspectorShown
                ? 'bg-[var(--accent-soft)] text-[var(--accent)]'
                : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)]'
            }`}
          >
            <Icon name="inspector" size={15} />
          </button>
        ) : null}
      </div>
    </header>
  )
}
