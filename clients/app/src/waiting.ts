// Unified 「等你」 list and count for clients/app (DESIGN §触6.1 第 4 条, aligned with clients/web/src/lib/waiting.ts).
// Pure TS (no React/RN imports) so node --test runs it directly.
import type { Approval, Matter, Task } from '../../../protocol/api/entities.ts'

/** Approved sends not yet out that require owner attention (in-flight and sent/expired do not count). */
export const WAITING_DELIVERY = new Set(['failed', 'unrouted', 'awaiting_auth', 'unknown'])
export const IN_FLIGHT_DELIVERY = new Set(['queued', 'streaming', 'sending'])

const ENDED_TASK = new Set(['done', 'failed', 'cancelled'])
const SETTLED_MATTER = new Set(['done', 'reviewed', 'dropped', 'merged', 'paused'])

export type WaitingKind = 'delivery' | 'approval' | 'task' | 'matter'

const ORDER: Record<WaitingKind, number> = { delivery: 0, approval: 1, task: 2, matter: 3 }

export type WaitingItem =
  | { key: string; kind: 'delivery'; ts: number; approval: Approval }
  | { key: string; kind: 'approval'; ts: number; approval: Approval }
  | { key: string; kind: 'task'; ts: number; task: Task }
  | { key: string; kind: 'matter'; ts: number; matter: Matter }

export type WaitingInput = {
  approvals: readonly Approval[]
  tasks?: readonly Task[]
  matters?: readonly Matter[]
  /** approval id -> deliveryDismissSig(a) for delivery anomalies the owner already acknowledged */
  dismissed?: Record<string, string>
}

export type Waiting = {
  /** ordered: delivery anomalies, pending approvals, waiting tasks, waiting matters */
  items: WaitingItem[]
  /** items.length: the single 「等你」 count shared by index, ban, waiting, and desktop shell */
  count: number
  /** per-kind counts for concise one-line summaries */
  byKind: Record<WaitingKind, number>
  /** approved sends currently in flight: visible quietly, never counted */
  inFlight: Approval[]
}

export function deliveryDismissSig(a: Pick<Approval, 'delivery'>): string {
  return `${a.delivery?.status ?? ''}:${a.delivery?.ts ?? 0}`
}

/** An approved send card whose delivery needs owner attention and hasn't been dismissed for this delivery state. */
export function isWaitingDelivery(a: Approval, dismissed: Record<string, string> = {}): boolean {
  if (a.status !== 'approved' || a.kind !== 'send' || !a.delivery) return false
  if (!WAITING_DELIVERY.has(a.delivery.status)) return false
  return dismissed[a.id] !== deliveryDismissSig(a)
}

export function isInFlightSend(a: Approval): boolean {
  return a.status === 'approved' && a.kind === 'send' && a.delivery != null && IN_FLIGHT_DELIVERY.has(a.delivery.status)
}

/** A task needing owner action that isn't already represented by a pending approval card in the queue. */
export function taskNeedsMe(t: Task, pendingIds: ReadonlySet<string>): boolean {
  if (ENDED_TASK.has(t.status)) return false
  if (t.waiting_approval) return !pendingIds.has(String(t.waiting_approval))
  return t.needs_you === true || t.status === 'interrupted'
}

/** A matter waiting on the owner (active/open, waiting_on me/both, or legacy wait_me_count > 0). */
export function matterWaitsOnMe(m: Matter): boolean {
  if (SETTLED_MATTER.has(m.status)) return false
  if (m.waiting_on === 'me' || m.waiting_on === 'both') return true
  return m.waiting_on === undefined && (m.wait_me_count ?? 0) > 0
}

/** A card raised by a running task (ask / glance): counted under tasks in the summary line, still rendered as a card. */
export function isTaskCard(a: Approval | undefined): boolean {
  return a != null && a.task_id != null && (a.kind === 'ask' || a.kind === 'glance')
}

function comparePending(a: Approval, b: Approval): number {
  return (
    Number(Boolean(a.snooze)) - Number(Boolean(b.snooze))
    || (a.expires_at ?? Infinity) - (b.expires_at ?? Infinity)
    || a.ts - b.ts
    || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0)
  )
}

export function buildWaiting({ approvals, tasks = [], matters = [], dismissed = {} }: WaitingInput): Waiting {
  const items: WaitingItem[] = []
  const inFlight: Approval[] = []
  const pendingIds = new Set<string>()
  const cardMatters = new Set<string>()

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
    if (taskNeedsMe(t, pendingIds)) {
      items.push({ key: `task:${t.id}`, kind: 'task', ts: t.last_output_at ?? t.ts, task: t })
    }
  }

  const waitingMatters = matters.filter(matterWaitsOnMe)
  const waitingIds = new Set(waitingMatters.map((m) => String(m.id)))
  for (const m of waitingMatters) {
    if (cardMatters.has(String(m.id))) continue
    if (m.parent_id != null && waitingIds.has(String(m.parent_id))) continue
    items.push({
      key: `matter:${m.id}`,
      kind: 'matter',
      ts: m.wait_since ?? m.last_activity_at ?? m.opened_at ?? 0,
      matter: m,
    })
  }

  items.sort((x, y) => {
    const kindDiff = ORDER[x.kind] - ORDER[y.kind]
    if (kindDiff !== 0) return kindDiff
    if (x.kind === 'approval' && y.kind === 'approval') return comparePending(x.approval, y.approval)
    return y.ts - x.ts || (x.key < y.key ? -1 : x.key > y.key ? 1 : 0)
  })
  inFlight.sort((x, y) => y.ts - x.ts)

  const byKind: Record<WaitingKind, number> = { delivery: 0, approval: 0, task: 0, matter: 0 }
  for (const it of items) {
    byKind[it.kind === 'approval' && isTaskCard(it.approval) ? 'task' : it.kind]++
  }
  return { items, count: items.length, byKind, inFlight }
}

export function waitingCount(input: WaitingInput): number {
  return buildWaiting(input).count
}

export function waitingSummary(byKind: Record<WaitingKind, number>): string {
  const parts: string[] = []
  if (byKind.delivery) parts.push(`${byKind.delivery} 张外发异常`)
  if (byKind.approval) parts.push(`${byKind.approval} 张待批`)
  if (byKind.task) parts.push(`${byKind.task} 个任务等你`)
  if (byKind.matter) parts.push(`${byKind.matter} 件事等你回`)
  return parts.join(' · ')
}
