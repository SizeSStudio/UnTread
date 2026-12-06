// 「等你」: everything that waits for me, merged into one ordered list and one number (DESIGN §触6.1 第 4 条).
// The dock on the chat page, 办事 › 等你点头, the sidebar badge and the Electron Dock badge all read this, so the
// number is the same everywhere. Pure functions first (unit-tested in web/test/waiting.test.ts), one hook at the end.
import { useMemo } from 'react'
import type { Approval, Matter, Task } from '../../../../protocol/api/entities.ts'
import type { Store } from '../../../shared/src/store/store.ts'
import { useList } from '../store/hooks.ts'
import { deliveryDismissSig, useDismissedDeliveries } from './approvals.ts'

/**
 * An approved send that isn't out and needs me: failed, unrouted, awaiting_auth (sending as me isn't authorised),
 * unknown (may have gone out; I check). In-flight (queued/streaming/sending) and sent/expired are not waiting on me.
 */
export const WAITING_DELIVERY = new Set(['failed', 'unrouted', 'awaiting_auth', 'unknown'])

/** in the order they're listed: what already went wrong first, then what I approve, then the rest */
export type WaitingKind = 'delivery' | 'approval' | 'task' | 'matter'

export type WaitingItem =
  | { key: string; kind: 'delivery'; ts: number; approval: Approval }
  | { key: string; kind: 'approval'; ts: number; approval: Approval }
  | { key: string; kind: 'task'; ts: number; task: Task }
  | { key: string; kind: 'matter'; ts: number; matter: Matter }

export type WaitingInput = {
  approvals: readonly Approval[]
  tasks?: readonly Task[]
  matters?: readonly Matter[]
  /** approval id → delivery signature I dismissed (「已手动处理，收起」, lib/approvals.ts) */
  dismissed?: Record<string, string>
}

export type Waiting = {
  /** ordered: delivery problems, approvals, tasks, matters; newest first within each */
  items: WaitingItem[]
  /** items.length: the one number shown everywhere */
  count: number
  /** per kind, for the dock's one-line summary */
  byKind: Record<WaitingKind, number>
  /** approved sends on their way: shown under the list so I see them leave, never counted */
  inFlight: Approval[]
}

const IN_FLIGHT = new Set(['queued', 'streaming', 'sending'])
const ENDED_TASK = new Set(['done', 'failed', 'cancelled'])
const SETTLED_MATTER = new Set(['done', 'reviewed', 'dropped', 'merged', 'paused'])
const ORDER: Record<WaitingKind, number> = { delivery: 0, approval: 1, task: 2, matter: 3 }

/** An approved send whose delivery needs me (and I haven't put it away for this same delivery state). */
export function isWaitingDelivery(a: Approval, dismissed: Record<string, string> = {}): boolean {
  if (a.status !== 'approved' || a.kind !== 'send' || !a.delivery) return false
  if (!WAITING_DELIVERY.has(a.delivery.status)) return false
  return dismissed[a.id] !== deliveryDismissSig(a)
}

export function isInFlightSend(a: Approval): boolean {
  return a.status === 'approved' && a.kind === 'send' && a.delivery != null && IN_FLIGHT.has(a.delivery.status)
}

/** A task that needs me and has no pending card standing for it (the card is the item then, not the task). */
export function taskNeedsMe(t: Task, pendingIds: ReadonlySet<string>): boolean {
  if (ENDED_TASK.has(t.status)) return false
  if (t.waiting_approval) return !pendingIds.has(String(t.waiting_approval))
  return t.needs_you === true || t.status === 'interrupted'
}

/** A matter waiting on me (same rule as 在办的事 › 等你处理, lib/matter-detail.ts). */
export function matterWaitsOnMe(m: Matter): boolean {
  if (SETTLED_MATTER.has(m.status)) return false
  if (m.waiting_on === 'me' || m.waiting_on === 'both') return true
  return m.waiting_on === undefined && (m.wait_me_count ?? 0) > 0
}

export function buildWaiting({ approvals, tasks = [], matters = [], dismissed = {} }: WaitingInput): Waiting {
  const items: WaitingItem[] = []
  const inFlight: Approval[] = []
  const pendingIds = new Set<string>()
  const cardMatters = new Set<string>() // matters.id is a string, approvals.matter_id a number

  for (const a of approvals) {
    if (a.status === 'pending') {
      pendingIds.add(String(a.id))
      if (a.matter_id != null) cardMatters.add(String(a.matter_id))
      items.push({ key: `approval:${a.id}`, kind: 'approval', ts: a.ts, approval: a })
    } else if (isWaitingDelivery(a, dismissed)) {
      if (a.matter_id != null) cardMatters.add(String(a.matter_id))
      items.push({ key: `approval:${a.id}`, kind: 'delivery', ts: a.delivery?.ts ?? a.ts, approval: a })
    } else if (isInFlightSend(a)) {
      inFlight.push(a)
    }
  }

  for (const t of tasks) {
    if (taskNeedsMe(t, pendingIds)) items.push({ key: `task:${t.id}`, kind: 'task', ts: t.last_output_at ?? t.ts, task: t })
  }

  // A matter's wait_me counts its family (open children too) and its pending cards: a card already on the list
  // stands for its matter, and a child is folded into a parent that is itself waiting on me, so nothing counts twice.
  const waitingMatters = matters.filter(matterWaitsOnMe)
  const waitingIds = new Set(waitingMatters.map((m) => String(m.id)))
  for (const m of waitingMatters) {
    if (cardMatters.has(String(m.id))) continue
    if (m.parent_id != null && waitingIds.has(String(m.parent_id))) continue
    items.push({ key: `matter:${m.id}`, kind: 'matter', ts: m.wait_since ?? m.last_activity_at ?? m.opened_at ?? 0, matter: m })
  }

  items.sort((x, y) => ORDER[x.kind] - ORDER[y.kind] || y.ts - x.ts || (x.key < y.key ? -1 : x.key > y.key ? 1 : 0))
  inFlight.sort((x, y) => y.ts - x.ts)

  const byKind: Record<WaitingKind, number> = { delivery: 0, approval: 0, task: 0, matter: 0 }
  // a task's question or permission card is the task asking me, so the summary says so instead of 「张待批」
  for (const it of items) byKind[it.kind === 'approval' && isTaskCard(it.approval) ? 'task' : it.kind]++
  return { items, count: items.length, byKind, inFlight }
}

/** A card a running task raised (ask / glance): counted with the tasks in the summary, still listed as its card. */
export function isTaskCard(a: Approval | undefined): boolean {
  return a != null && a.task_id != null && (a.kind === 'ask' || a.kind === 'glance')
}

/** The one number (for badges). */
export function waitingCount(input: WaitingInput): number {
  return buildWaiting(input).count
}

/** 「2 张待批 · 1 个任务在问你」: the dock's one-line summary, kinds with nothing left out. */
export function waitingSummary(byKind: Record<WaitingKind, number>): string {
  const parts: string[] = []
  if (byKind.delivery) parts.push(`${byKind.delivery} 张外发异常`)
  if (byKind.approval) parts.push(`${byKind.approval} 张待批`)
  if (byKind.task) parts.push(`${byKind.task} 个任务等你`)
  if (byKind.matter) parts.push(`${byKind.matter} 件事等你回`)
  return parts.join(' · ')
}

/** The waiting list from the live store (approvals, tasks, matters) and my local dismissals. */
export function useWaiting(store: Store): Waiting {
  const approvals = useList(store, 'approval')
  const tasks = useList(store, 'task')
  const matters = useList(store, 'matter')
  const { dismissed } = useDismissedDeliveries()
  return useMemo(
    () =>
      buildWaiting({
        approvals: approvals.map((r) => r.data),
        tasks: tasks.map((r) => r.data),
        matters: matters.map((r) => r.data),
        dismissed,
      }),
    [approvals, tasks, matters, dismissed],
  )
}

/** For badges (sidebar, Dock): `useWaitingCount(store)`. */
export function useWaitingCount(store: Store): number {
  return useWaiting(store).count
}
