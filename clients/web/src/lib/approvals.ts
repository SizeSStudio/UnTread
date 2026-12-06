// Pure logic for desktop 3-section send approval cards, delivery error translation,
// active-area retention, and signature-scoped dismissal (US-24 / #125).
import { useSyncExternalStore } from 'react'
import type { Approval } from '../../../../protocol/api/entities.ts'
import { classifyLink, type LinkVerdict } from '../../../shared/src/render/links.ts'

export const IN_FLIGHT_DELIVERY = new Set(['queued', 'streaming', 'sending'])
// awaiting_auth: not out because sending as me isn't authorised; it waits on me like a failure does (lib/waiting.ts)
export const ALERT_DELIVERY = new Set(['failed', 'unrouted', 'awaiting_auth', 'unknown'])
export const RETAINED_DELIVERY = new Set(['queued', 'streaming', 'sending', 'failed', 'unrouted', 'awaiting_auth', 'unknown'])

export const DISMISSED_STORAGE_KEY = 'ut.dismissedApprovalDeliveries.v1'
const MAX_DISMISSED_KEYS = 200
const STORAGE_WARNING_TEXT = '本地收起记录未能保存到磁盘，重启应用后该卡片可能再次显示'

const CHANNEL_NAMES: Record<string, string> = {
  feishu: '飞书',
  mail: '邮件',
  email: '邮件',
  wechat: '微信',
  client: '客户端',
}

export function channelDisplayName(ch: string | null | undefined): string {
  const k = String(ch ?? '').trim().toLowerCase()
  if (!k) return '外部渠道'
  return CHANNEL_NAMES[k] ?? k
}

/** Human-readable Chinese reason for outbox delivery failures (aligned with hub humanizeDeliveryError). */
export function describeDeliveryError(
  channel: string | null | undefined,
  status: string,
  error?: string | null,
): string {
  const name = channelDisplayName(channel)
  const raw = String(error ?? '').trim()
  if (status === 'unrouted' || /no channel plugin/i.test(raw)) {
    return `未启用或未连接「${name}」通道插件`
  }
  if (/未安装 lark-cli|ENOENT/i.test(raw)) {
    return '主节点未安装或未配置 lark-cli，个人身份发信不可用'
  }
  if (/scope|permission|99991672|lack of|insufficient/i.test(raw)) {
    return `缺少「${name}」发消息权限，请在「设置 › 外部连接」检查授权权限`
  }
  if (/auth|token|login|99991663|99991668|unauthorized|expired/i.test(raw)) {
    return `「${name}」登录凭证已失效或未授权，请重新扫码或更新凭证`
  }
  if (/feishu bot identity is not configured/i.test(raw)) {
    return '飞书机器人凭证（FEISHU_APP_ID / FEISHU_APP_SECRET）未配置'
  }
  if (/no chat for target/i.test(raw)) {
    return '找不到目标会话 ID，无法投递到原处'
  }
  const safe = raw ? raw.replace(/\s+/g, ' ').slice(0, 200) : '投递返回异常'
  return `${name}通道返回异常：${safe}`
}

// ── Sending as me: is it known not to go out, before I approve (S3, DESIGN §底3.3) ─────────────────────────────

/** Why sending as me can't happen right now (the hub's `Delivery.reason_code` for awaiting_auth) and where to fix it. */
export type SendAsMeBlock = {
  reason_code: 'lark_cli_missing' | 'user_auth_missing' | 'user_auth_expired' | 'user_scope_missing'
  /** one line for the card */
  title: string
  /** `settings:connectors` (parseActionHint) */
  action_hint: string
}

const SEND_AS_ME_TITLES: Record<SendAsMeBlock['reason_code'], string> = {
  user_auth_missing: '飞书个人身份未授权',
  user_auth_expired: '飞书个人身份授权已过期',
  user_scope_missing: '飞书个人身份缺少发消息权限',
  lark_cli_missing: '主节点没装 lark-cli，飞书个人身份不可用',
}

function blockOf(code: string | null | undefined): SendAsMeBlock | null {
  if (!code || !(code in SEND_AS_ME_TITLES)) return null
  const c = code as SendAsMeBlock['reason_code']
  return { reason_code: c, title: SEND_AS_ME_TITLES[c], action_hint: 'settings:connectors' }
}

/** A card that goes out as me through 飞书: the only kind the personal identity decides. */
export function sendsAsMe(a: Pick<Approval, 'kind' | 'as_identity' | 'channel'>): boolean {
  return a.kind === 'send' && a.as_identity === 'user' && String(a.channel ?? '').toLowerCase() === 'feishu'
}

/**
 * What is already known to stop a card sent as me, from what the client has: another approved card parked
 * `awaiting_auth` on a personal-identity code (the hub's own verdict, newest first), else the connector status
 * (`GET /api/v1/connectors/feishu/status`). Null means nothing is known against it — not a promise that it will go out;
 * an unknown status (older hub, request failed) never blocks.
 */
export function knownSendAsMeBlock(
  status: { lark_cli_installed: boolean; lark_user_ready: boolean } | null,
  approvals: readonly Approval[],
): SendAsMeBlock | null {
  const parked = approvals
    .filter((a) => a.status === 'approved' && sendsAsMe(a) && a.delivery?.status === 'awaiting_auth')
    .sort((x, y) => (y.delivery?.ts ?? y.ts) - (x.delivery?.ts ?? x.ts))
  for (const a of parked) {
    const b = blockOf(a.delivery?.reason_code)
    if (b) return b
  }
  if (!status || status.lark_user_ready) return null
  return blockOf(status.lark_cli_installed ? 'user_auth_missing' : 'lark_cli_missing')
}

/** The card's line while an approved send waits for authorisation: never worded as a failure. */
export function awaitingAuthLines(d: NonNullable<Approval['delivery']>): { title: string; reason: string | null } {
  const b = blockOf(d.reason_code)
  return { title: '等授权，授权后自动发出', reason: d.reason?.trim() || b?.title || null }
}

// ── A batch of approved sends: one line and 「全部重试」 (S3, GET /api/v1/approvals/delivery, POST …/retry-stuck) ──────

/**
 * The batch the screen speaks for: approved sends with an outbox row that this client has seen (sent ones from this
 * session included, so 「已发 N」 counts them), minus the delivery problems I put away. Oldest first, at most 200 (the
 * hub's limit). Pending cards are never part of a batch.
 */
export function deliveryBatchIds(approvals: readonly Approval[], dismissed: Record<string, string>): string[] {
  return approvals
    .filter((a) => a.kind === 'send' && a.status === 'approved' && a.delivery != null && /^\d{1,12}$/.test(a.id))
    .filter((a) => !(ALERT_DELIVERY.has(a.delivery!.status) && dismissed[a.id] === deliveryDismissSig(a)))
    .map((a) => a.id)
    .sort((x, y) => Number(x) - Number(y))
    .slice(-200)
}

/** Changes whenever a card of the batch changes delivery state: when to ask the hub for the summary again. */
export function deliveryBatchSig(approvals: readonly Approval[], ids: readonly string[]): string {
  const byId = new Map(approvals.map((a) => [a.id, a]))
  return ids.map((id) => `${id}:${deliveryDismissSig(byId.get(id) ?? { delivery: null })}`).join(',')
}

export type DeliveryBatchSummary = {
  sent: number
  in_flight: number
  stuck: number
  retryable: number
  reasons: { reason: string; reason_code: string | null; action_hint: string | null; count: number }[]
}

/** 「已发 1，卡住 2」 (and what is still on its way). */
export function deliveryBatchLine(s: DeliveryBatchSummary): string {
  return `已发 ${s.sent}，卡住 ${s.stuck}${s.in_flight > 0 ? `，在发 ${s.in_flight}` : ''}`
}

/** The receipt of 「全部重试」: what was re-queued and what was left alone and why; never silent. */
export function retryStuckReceipt(r: { ok: true; retried: string[]; skipped: { id: string; error: string }[] } | { ok: false; error: string }): string {
  if (!r.ok) return `全部重试没成功：${r.error}`
  const parts: string[] = []
  if (r.retried.length) parts.push(`已重新排队 ${r.retried.length} 张，正在发出`)
  if (r.skipped.length) {
    const why = [...new Set(r.skipped.map((s) => s.error))].slice(0, 2).join('；')
    parts.push(`跳过 ${r.skipped.length} 张（${why}）`)
  }
  return parts.length ? parts.join('；') : '这批没有可以重试的卡'
}

/** Window event the shell listens to (App.tsx) so a card anywhere can open 设置 at the pane an action_hint names. */
export const OPEN_SETTINGS_EVENT = 'ut:open-settings'

/** Ask the shell to open the settings pane an action_hint names (e.g. `settings:connectors`). */
export function requestOpenSettings(hint: string): void {
  if (typeof window === 'undefined' || typeof CustomEvent !== 'function') return
  window.dispatchEvent(new CustomEvent(OPEN_SETTINGS_EVENT, { detail: { hint } }))
}

export function deliveryDismissSig(a: Pick<Approval, 'delivery'>): string {
  return `${a.delivery?.status ?? ''}:${a.delivery?.ts ?? 0}`
}

export function hasAlertDelivery(a: Approval): boolean {
  return a.status === 'approved' && a.kind === 'send' && a.delivery != null && ALERT_DELIVERY.has(a.delivery.status)
}

export function isInFlightDelivery(a: Approval): boolean {
  return a.status === 'approved' && a.kind === 'send' && a.delivery != null && IN_FLIGHT_DELIVERY.has(a.delivery.status)
}

export function isRetainedApproval(a: Approval, dismissed: Record<string, string>): boolean {
  if (a.status === 'pending') return true
  if (a.status === 'approved' && a.kind === 'send' && a.delivery != null && RETAINED_DELIVERY.has(a.delivery.status)) {
    if (IN_FLIGHT_DELIVERY.has(a.delivery.status)) return true
    if (ALERT_DELIVERY.has(a.delivery.status)) {
      return dismissed[a.id] !== deliveryDismissSig(a)
    }
  }
  return false
}

function activeApprovalWeight(a: Approval): number {
  if (hasAlertDelivery(a)) return 0
  if (a.status === 'pending') return 1
  if (isInFlightDelivery(a)) return 2
  return 3
}

export function compareActiveApprovals(a: Approval, b: Approval): number {
  const wa = activeApprovalWeight(a)
  const wb = activeApprovalWeight(b)
  if (wa !== wb) return wa - wb
  return b.ts - a.ts
}

export interface ApprovalContextSection {
  hasContent: boolean
  channelName: string | null
  place: string | null
  sender: string | null
  triggerText: string | null
  recentLines: string[]
  linkVerdict: LinkVerdict | null
  originHint: string | null
  notDraftedReason: string | null
}

export interface ApprovalPayloadSection {
  recipientLabel: string
  identity: 'user' | 'bot'
  identityLabel: string
  text: string
  checkHits: string[]
}

export interface ApprovalFollowUpSection {
  onApprove: string
  matterLabel: string | null
  onTimeoutOrReject: string
}

export interface ApprovalView {
  isSend: boolean
  isDowngradedReminder: boolean
  contextSection: ApprovalContextSection
  payloadSection: ApprovalPayloadSection
  followUpSection: ApprovalFollowUpSection
}

function asRecord(v: unknown): Record<string, unknown> | null {
  return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null
}

function trimStr(v: unknown): string | null {
  if (typeof v !== 'string') return null
  const s = v.trim()
  return s.length > 0 ? s : null
}

function originHintOf(originLane: string | null | undefined): string | null {
  const lane = trimStr(originLane)
  if (!lane) return null
  if (lane === 'console:main') return '来自主对话'
  if (lane.startsWith('console:t:')) return '来自客户端对话'
  if (lane === 'triage') return '来自分拣起草'
  if (lane.startsWith('task:')) return `来自任务 ${lane.slice(5)}`
  if (lane.startsWith('feishu:')) return '来自飞书会话'
  return null
}

function fmtExpiryTime(ts: number | null | undefined): string | null {
  if (typeof ts !== 'number' || !Number.isFinite(ts) || ts <= 0) return null
  const d = new Date(ts)
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`
}

export function parseApprovalView(a: Approval): ApprovalView {
  const ctx = asRecord(a.context)
  const target = asRecord(a.target)
  const checks = asRecord(a.checks)

  const isSend = a.kind === 'send'
  const notDraftedReason = trimStr(ctx?.not_drafted)
  const isDowngradedReminder = a.kind === 'glance' && notDraftedReason !== null

  const chatName = trimStr(ctx?.chat_name)
  const inThread = ctx?.in_thread === true
  const place = chatName ? `群「${chatName}」${inThread ? '（话题内）' : ''}` : null
  const sender = trimStr(ctx?.sender_name)
  const triggerText = trimStr(ctx?.trigger_text)
  const rawContextText = typeof ctx?.context_text === 'string' ? ctx.context_text : ''
  const recentLines = rawContextText
    .split('\n')
    .map((line) => line.trim())
    .filter((line) => line.length > 0)
  const rawLink = trimStr(ctx?.link)
  const linkVerdict = rawLink ? classifyLink(rawLink, '查看原消息') : null
  const channelName = a.channel ? channelDisplayName(a.channel) : null
  const hasContent = Boolean(place || sender || triggerText || recentLines.length > 0 || linkVerdict)

  let recipientLabel: string
  if (chatName) {
    recipientLabel = `群「${chatName}」${inThread ? '（话题内）' : ''}`
  } else if (typeof a.target === 'string' && a.target.trim()) {
    recipientLabel = a.target.trim()
  } else if (target) {
    const picked =
      trimStr(target.name) ??
      trimStr(target.title) ??
      trimStr(target.chat_id) ??
      trimStr(target.chat) ??
      trimStr(target.to) ??
      trimStr(target.email)
    recipientLabel = picked ?? (trimStr(a.title) || '指定会话')
  } else {
    recipientLabel = trimStr(a.title) || '指定会话'
  }

  const identity: 'user' | 'bot' = a.as_identity === 'user' ? 'user' : 'bot'
  const identityLabel = identity === 'user' ? '用你的身份发送' : '用机器人身份发送'
  const text = (a.status === 'approved' ? (a.final_text ?? a.draft) : a.draft) ?? ''

  const rawHits = Array.isArray(checks?.hits) ? checks.hits : []
  const checkHits = rawHits
    .map((h) => (typeof h === 'string' ? h.trim() : ''))
    .filter((h) => h.length > 0)

  const ctxMatter = trimStr(ctx?.matter)
  const matterLabel = ctxMatter ?? (a.matter_id != null ? `事项 #${a.matter_id}` : null)
  const identityShort = identity === 'user' ? '用你的身份' : '用机器人身份'
  const isReplyOrigin = Boolean(triggerText || a.origin_lane === 'triage')
  const onApprove = isReplyOrigin
    ? `批准后：${identityShort}${inThread ? '在原话题内' : ''}原样回到原处（只发一次），对应「要你回」随之收口${matterLabel ? `，继续挂在「${matterLabel}」上跟踪` : ''}。`
    : `批准后：${identityShort}向目标原样发出，只发一次。`

  const timeStr = fmtExpiryTime(a.expires_at)
  const hold = ctx?.hold === true
  const deadlinePrefix = timeStr ? `拒绝或 ${timeStr} 前未批` : '拒绝或到期未批'
  const onTimeoutOrReject = `${deadlinePrefix}：不发此稿，${hold ? '向对方发送固定超时说明' : '这张卡自动过期作废'}。`

  return {
    isSend,
    isDowngradedReminder,
    contextSection: {
      hasContent,
      channelName,
      place,
      sender,
      triggerText,
      recentLines,
      linkVerdict,
      originHint: originHintOf(a.origin_lane),
      notDraftedReason,
    },
    payloadSection: {
      recipientLabel,
      identity,
      identityLabel,
      text,
      checkHits,
    },
    followUpSection: {
      onApprove,
      matterLabel,
      onTimeoutOrReject,
    },
  }
}

// ── Signature-scoped dismissed delivery store (shared across WorkView & ChatView) ───────────────────────

type DismissState = {
  dismissed: Record<string, string>
  storageWarning: string | null
}

function readStoredDismissed(): Record<string, string> {
  if (typeof localStorage === 'undefined') return {}
  try {
    const raw = localStorage.getItem(DISMISSED_STORAGE_KEY)
    if (!raw) return {}
    const parsed = JSON.parse(raw) as unknown
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {}
    const out: Record<string, string> = {}
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof v === 'string' && k) out[k] = v
    }
    return out
  } catch {
    return {}
  }
}

function pruneDismissed(map: Record<string, string>): Record<string, string> {
  const keys = Object.keys(map)
  if (keys.length <= MAX_DISMISSED_KEYS) return map
  const keep = keys.slice(-MAX_DISMISSED_KEYS)
  const out: Record<string, string> = {}
  for (const k of keep) out[k] = map[k]!
  return out
}

let dismissState: DismissState = {
  dismissed: readStoredDismissed(),
  storageWarning: null,
}
const EMPTY_SNAPSHOT: DismissState = { dismissed: {}, storageWarning: null }
const subs = new Set<() => void>()

function emitDismiss() {
  for (const fn of subs) fn()
}

export function getDismissedSnapshot(): DismissState {
  return dismissState
}

export function dismissApprovalDelivery(a: Pick<Approval, 'id' | 'delivery'>): void {
  const sig = deliveryDismissSig(a)
  if (!a.id || !sig) return
  const nextMap = pruneDismissed({ ...dismissState.dismissed, [a.id]: sig })
  let warning: string | null = null
  if (typeof localStorage !== 'undefined') {
    try {
      localStorage.setItem(DISMISSED_STORAGE_KEY, JSON.stringify(nextMap))
    } catch {
      warning = STORAGE_WARNING_TEXT
    }
  }
  dismissState = { dismissed: nextMap, storageWarning: warning }
  emitDismiss()
}

/** Test helper: re-hydrate from localStorage (or clear in-memory map). */
export function resetDismissedDeliveriesForTest(fromStorage = false): void {
  dismissState = {
    dismissed: fromStorage ? readStoredDismissed() : {},
    storageWarning: null,
  }
  emitDismiss()
}

export function useDismissedDeliveries(): {
  dismissed: Record<string, string>
  storageWarning: string | null
  dismiss: (a: Pick<Approval, 'id' | 'delivery'>) => void
} {
  const snap = useSyncExternalStore(
    (fn) => {
      subs.add(fn)
      return () => subs.delete(fn)
    },
    () => dismissState,
    () => EMPTY_SNAPSHOT,
  )
  return {
    dismissed: snap.dismissed,
    storageWarning: snap.storageWarning,
    dismiss: dismissApprovalDelivery,
  }
}
