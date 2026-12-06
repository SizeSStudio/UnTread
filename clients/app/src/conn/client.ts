// Mobile/Expo thin React binding over @ut-clients/shared runtime, injecting native crypto/device/push adapters.
import { useSyncExternalStore } from 'react'
import {
  createClientRuntime,
  type ConnState,
  type FeishuGroupsSummary,
  type HubMeta,
  type Pairing,
  type PushState,
} from '../../../shared/src/conn/runtime.ts'
import { device } from '../device/device'
import { pushPref, tokenSource } from '../push/notify'
import { setupCrypto } from './crypto'
import { INITIAL_PRESENCE, nextPresence, type HubPresence } from './offline.ts'

const rt = createClientRuntime({
  device,
  setupCrypto,
  tokenSource,
  pushPref,
})

export const {
  cryptoBackend,
  store,
  conn,
  writes,
  actions,
  w5,
  presence,
  push,
  boot,
  isBooted,
  subscribeBooted,
  pair,
  unpair,
  defaultName,
  reviewFeishuGroups,
} = rt

export function useConn(): ConnState {
  return useSyncExternalStore((f) => conn.subscribe(f), () => conn.state, () => conn.state)
}

// whether the hub is away (4404) across the retries, and when it was last live (offline.ts)
let hubPresence: HubPresence = INITIAL_PRESENCE
const presenceSubs = new Set<() => void>()
conn.subscribe((st) => {
  const next = nextPresence(hubPresence, st.s, Date.now())
  if (next.offline === hubPresence.offline && next.lastLive === hubPresence.lastLive && next.live === hubPresence.live) return
  hubPresence = next
  for (const f of presenceSubs) f()
})
export function useHubPresence(): HubPresence {
  return useSyncExternalStore((f) => { presenceSubs.add(f); return () => { presenceSubs.delete(f) } }, () => hubPresence, () => hubPresence)
}

export function useHubMeta(): HubMeta | null {
  return useSyncExternalStore((f) => conn.subscribeMeta(f), () => conn.meta, () => conn.meta)
}

export function usePairing(): Pairing | null {
  return useSyncExternalStore((f) => rt.subscribePairing(f), () => rt.getPairing(), () => rt.getPairing())
}

export function useBooted(): boolean {
  return useSyncExternalStore((f) => rt.subscribeBooted(f), () => rt.isBooted(), () => rt.isBooted())
}

export function usePush(): PushState {
  return useSyncExternalStore((f) => push.subscribe(f), () => push.state, () => push.state)
}

export type { ConnState, FeishuGroupsSummary, HubMeta, Pairing, PushState }
