// React binding over src/waiting.ts plus in-memory delivery-anomaly dismissal (never persists content to disk).
import { useMemo, useSyncExternalStore } from 'react'
import type { Approval } from '../../../protocol/api/entities.ts'
import type { Store } from '../../shared/src/store/store.ts'
import { useList } from './store/hooks.ts'
import { buildWaiting, deliveryDismissSig, type Waiting } from './waiting.ts'

let dismissedMap: Record<string, string> = {}
const subs = new Set<() => void>()

export function dismissDelivery(a: Pick<Approval, 'id' | 'delivery'>): void {
  const sig = deliveryDismissSig(a)
  if (dismissedMap[a.id] === sig) return
  dismissedMap = { ...dismissedMap, [a.id]: sig }
  for (const f of subs) f()
}

export function useDismissedDeliveries(): Record<string, string> {
  return useSyncExternalStore(
    (f) => { subs.add(f); return () => { subs.delete(f) } },
    () => dismissedMap,
    () => dismissedMap,
  )
}

export function useWaiting(store: Store): Waiting {
  const approvals = useList(store, 'approval')
  const tasks = useList(store, 'task')
  const matters = useList(store, 'matter')
  const dismissed = useDismissedDeliveries()
  return useMemo(
    () => buildWaiting({
      approvals: approvals.map((r) => r.data),
      tasks: tasks.map((r) => r.data),
      matters: matters.map((r) => r.data),
      dismissed,
    }),
    [approvals, tasks, matters, dismissed],
  )
}
