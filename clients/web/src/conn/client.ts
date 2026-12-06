// Desktop/Web thin React binding over @ut-clients/shared runtime (zero dependency on clients/app).
import { useSyncExternalStore } from 'react'
import {
  createClientRuntime,
  type ConnState,
  type FeishuGroupsSummary,
  type HubMeta,
  type Pairing,
  type PushState,
} from '../../../shared/src/conn/runtime.ts'
import { webDevice } from '../../../shared/src/device/web.ts'

const rt = createClientRuntime({ device: webDevice })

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
