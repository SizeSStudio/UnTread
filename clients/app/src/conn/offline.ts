// "主不在线" that doesn't flicker: the connection walks connecting → handshake → waiting_hub on every retry while the
// hub is away (4404), so the screen keeps saying 主不在线 from the first 4404 until it is live again, and when it was
// last live. A plain network drop (retry) is not the hub being away and says so differently.
import type { ConnState } from '../../../shared/src/conn/machine.ts'

export interface HubPresence { offline: boolean; lastLive: number | null; live: boolean }
export const INITIAL_PRESENCE: HubPresence = { offline: false, lastLive: null, live: false }

export function nextPresence(p: HubPresence, s: ConnState['s'], now: number): HubPresence {
  if (s === 'live') return { offline: false, lastLive: now, live: true }
  const lastLive = p.live ? now : p.lastLive
  if (s === 'waiting_hub') return { offline: true, lastLive, live: false }
  if (s === 'retry' || s === 'idle' || s === 'stopped' || s === 'auth_failed' || s === 'pair_failed' || s === 'upgrade') return { offline: false, lastLive, live: false }
  return { offline: p.offline, lastLive, live: false } // connecting / handshake / auth / sync: a retry in progress
}

export function lastLiveText(ts: number | null, now = Date.now()): string {
  if (!ts) return ''
  const d = new Date(ts)
  const p = (n: number) => String(n).padStart(2, '0')
  const same = new Date(now).toDateString() === d.toDateString()
  return `上次在线 ${same ? '' : `${d.getMonth() + 1}-${d.getDate()} `}${p(d.getHours())}:${p(d.getMinutes())}`
}
