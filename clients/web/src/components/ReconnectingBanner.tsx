// Non-shifting floating ReconnectingBanner anchored at top of workspace (`position: absolute; top: 0`).
// Quietly appears only after a live session drops past the transient blip debounce or an uncached action fails while disconnected; never shifts layout.
import { useEffect, useState, useSyncExternalStore } from 'react'
import { conn, type ConnState } from '../conn/client.ts'
import { RECONNECT_BLIP_DEBOUNCE_MS, reconnectBannerDelayMs } from '../lib/approvals.ts'
import { shouldShowReconnectingBanner, type OpenSettingsHandler } from '../lib/workbench.ts'

export { shouldShowReconnectingBanner }

// Tiny reactive flag so ChatComposer can suppress its duplicate offline strip while this banner is visible.
let bannerVisibleState = false
const bannerSubs = new Set<() => void>()
function publishBannerVisible(next: boolean): void {
  if (bannerVisibleState === next) return
  bannerVisibleState = next
  for (const fn of bannerSubs) fn()
}

export function useReconnectingBannerVisible(): boolean {
  return useSyncExternalStore(
    (fn) => {
      bannerSubs.add(fn)
      return () => bannerSubs.delete(fn)
    },
    () => bannerVisibleState,
    () => false,
  )
}

export function ReconnectingBanner({
  connState,
  hasPairing,
  uncachedFailure = null,
  onClearFailure,
  onOpenSettings,
}: {
  connState: ConnState
  hasPairing: boolean
  uncachedFailure?: string | null
  onClearFailure?: () => void
  onOpenSettings?: OpenSettingsHandler
}) {
  const [hadLiveSession, setHadLiveSession] = useState(() => connState.s === 'live')
  const [debouncedVisible, setDebouncedVisible] = useState(false)
  const [nowMs, setNowMs] = useState(() => Date.now())

  useEffect(() => {
    if (!hasPairing) {
      setHadLiveSession(false)
      return
    }
    if (connState.s === 'live') {
      setHadLiveSession(true)
      onClearFailure?.()
    }
  }, [connState.s, hasPairing, onClearFailure])

  const baseVisible = shouldShowReconnectingBanner({
    connState: connState.s,
    hadLiveSession,
    uncachedFailure: Boolean(uncachedFailure),
    hasPairing,
  })
  const delayMs = reconnectBannerDelayMs({
    connState: connState.s,
    hadLiveSession,
    uncachedFailure: Boolean(uncachedFailure),
    hasPairing,
  })
  const immediate = baseVisible && delayMs === 0

  // Single debounce timer across transient connecting/handshake/auth/sync/retry transitions so a brief
  // sleep/wake blip (< 1.5s) never flashes the banner, while multi-step slow drops still surface at 1.5s.
  useEffect(() => {
    if (!baseVisible) {
      setDebouncedVisible(false)
      return
    }
    if (immediate) {
      setDebouncedVisible(true)
      return
    }
    const id = window.setTimeout(() => setDebouncedVisible(true), RECONNECT_BLIP_DEBOUNCE_MS)
    return () => window.clearTimeout(id)
  }, [baseVisible, immediate])

  const visible = baseVisible && (immediate || debouncedVisible)

  useEffect(() => {
    publishBannerVisible(visible)
    return () => publishBannerVisible(false)
  }, [visible])

  useEffect(() => {
    if (!visible || (connState.s !== 'retry' && connState.s !== 'waiting_hub')) return
    setNowMs(Date.now())
    const id = window.setInterval(() => setNowMs(Date.now()), 500)
    return () => window.clearInterval(id)
  }, [visible, connState.s])

  if (!visible) return null

  const isDanger = connState.s === 'auth_failed' || connState.s === 'pair_failed' || connState.s === 'upgrade'
  const countdownSec =
    connState.s === 'retry' || connState.s === 'waiting_hub'
      ? Math.max(0, Math.ceil((connState.at - nowMs) / 1000))
      : null

  let message = '与主节点的连接已断开，正在后台自动重连…'
  if (uncachedFailure) {
    message = `连接已断开：${uncachedFailure}`
  } else if (connState.s === 'auth_failed') {
    message = '设备认证已失效，请重新配对或检查设备状态。'
  } else if (connState.s === 'upgrade') {
    message = '当前客户端版本过旧，请先更新客户端后再继续。'
  } else if (connState.s === 'waiting_hub') {
    message = countdownSec !== null && countdownSec > 0
      ? `正在等待主节点上线（${countdownSec}s 后自动重试）…`
      : '正在等待主节点上线…'
  } else if (connState.s === 'retry') {
    message = countdownSec !== null && countdownSec > 0
      ? `连接中断，将在 ${countdownSec}s 后自动重连…`
      : '连接中断，正在尝试重新连接主节点…'
  }

  return (
    <div
      role="status"
      aria-live="polite"
      data-testid="reconnecting-banner"
      data-conn={connState.s}
      style={{ position: 'absolute', top: 0, left: 0, right: 0 }}
      className={`z-40 px-4 py-2 border-b backdrop-blur-md shadow-[var(--shadow-md)] flex items-center gap-2.5 text-xs ut-reveal ${
        isDanger
          ? 'bg-[var(--status-danger-bg)]/95 border-[var(--status-danger)]/30 text-[var(--status-danger)]'
          : 'bg-[var(--bg-elevated)]/95 border-[var(--border-strong)] text-[var(--ink-primary)]'
      }`}
    >
      <span
        className={`w-2 h-2 rounded-full shrink-0 ${
          isDanger ? 'bg-[var(--status-danger)]' : 'bg-[var(--status-warn)] animate-pulse'
        }`}
      />
      <span className="flex-1 min-w-0 truncate">{message}</span>
      <div className="flex items-center gap-1.5 shrink-0">
        {!isDanger ? (
          <button
            type="button"
            data-testid="reconnecting-retry-btn"
            onClick={() => conn.retryNow()}
            className="ut-btn-primary px-2.5 py-1 text-xs font-medium"
          >
            立即重连
          </button>
        ) : null}
        {onOpenSettings ? (
          <button
            type="button"
            onClick={() => onOpenSettings('devices')}
            className="ut-btn-sec px-2 py-1 text-xs text-[var(--ink-primary)]"
          >
            检查连接
          </button>
        ) : null}
      </div>
    </div>
  )
}
