// What a send card says, in the three parts the desktop card shows (clients/web lib/approvals.ts, #125): where it came
// from (群、谁、说了什么), what goes out (to whom, as whom, the draft byte for byte), and what happens after (approve /
// reject / time out); plus the delivery line once it was approved. Pure, so the phone and its test agree on the words.
// Everything here is untrusted text from the hub and is only ever shown as plain text.
import type { Approval } from '../../../../protocol/api/entities.ts'

export interface SendCardView {
  /** 来龙去脉: empty when the card came with no context (then the section is left out) */
  context: { place: string | null; sender: string | null; trigger: string | null; origin: string | null }
  payload: { to: string; asMe: boolean; identity: string; text: string; checks: string[] }
  after: { onApprove: string; onReject: string }
}

const CHANNEL: Record<string, string> = { feishu: '飞书', mail: '邮件', email: '邮件', wechat: '微信', client: '客户端' }
export const channelName = (ch: string | null | undefined): string => {
  const k = String(ch ?? '').trim().toLowerCase()
  return k ? CHANNEL[k] ?? k : '外部渠道'
}

const rec = (v: unknown): Record<string, unknown> | null => (v && typeof v === 'object' && !Array.isArray(v) ? v as Record<string, unknown> : null)
const str = (v: unknown): string | null => (typeof v === 'string' && v.trim() ? v.trim() : null)

function originOf(lane: string | null): string | null {
  if (!lane) return null
  if (lane === 'console:main') return '来自主对话'
  if (lane.startsWith('console:t:')) return '来自客户端对话'
  if (lane === 'triage') return '分拣起草'
  if (lane.startsWith('task:')) return `来自任务 ${lane.slice(5)}`
  if (lane.startsWith('feishu:')) return '来自飞书会话'
  return null
}

const hhmm = (ts: number) => {
  const d = new Date(ts)
  const p = (n: number) => String(n).padStart(2, '0')
  return `${d.getMonth() + 1}-${d.getDate()} ${p(d.getHours())}:${p(d.getMinutes())}`
}

export function sendCardView(a: Approval): SendCardView {
  const ctx = rec(a.context)
  const target = rec(a.target)
  const chat = str(ctx?.chat_name)
  const place = chat ? `群「${chat}」${ctx?.in_thread === true ? '（话题内）' : ''}` : null
  const to = place ?? (typeof a.target === 'string' && a.target.trim() ? a.target.trim() : null)
    ?? str(target?.name) ?? str(target?.title) ?? str(target?.chat_id) ?? str(target?.chat) ?? str(target?.to) ?? str(target?.email)
    ?? (str(a.title) ?? '指定会话')
  const asMe = a.as_identity === 'user'
  const trigger = str(ctx?.trigger_text)
  const hits = rec(a.checks)?.hits
  const replying = Boolean(trigger || a.origin_lane === 'triage')
  const who = asMe ? '用你的身份' : '用机器人身份'
  const deadline = a.expires_at ? `拒绝或 ${hhmm(a.expires_at)} 前没批` : '拒绝或到期没批'
  return {
    context: { place, sender: str(ctx?.sender_name), trigger, origin: originOf(a.origin_lane) },
    payload: {
      to: `${channelName(a.channel)} · ${to}`,
      asMe,
      identity: asMe ? '以你的名义发' : '以机器人身份发',
      text: (a.status === 'approved' ? a.final_text ?? a.draft : a.draft) ?? '',
      checks: Array.isArray(hits) ? hits.map((h) => (typeof h === 'string' ? h.trim() : '')).filter(Boolean) : [],
    },
    after: {
      onApprove: replying ? `批准后：${who}原样回到原处，只发一次。` : `批准后：${who}原样发给对方，只发一次。`,
      onReject: `${deadline}：不发这稿，${ctx?.hold === true ? '给对方发固定的超时说明' : '这张卡作废'}。`,
    },
  }
}

export const hasContext = (v: SendCardView) => Boolean(v.context.place || v.context.sender || v.context.trigger)

/** queued / sending: still going; sent: done; the rest: it did not go out and the card has to say why. */
export type DeliveryTone = 'going' | 'ok' | 'bad'
const GOING = new Set(['queued', 'streaming', 'sending'])
const BAD = new Set(['failed', 'unrouted', 'unknown', 'expired', 'awaiting_auth'])
const RETRYABLE_STATUS = new Set(['failed', 'unrouted', 'awaiting_auth'])
const COPYABLE_STATUS = new Set(['failed', 'unrouted', 'awaiting_auth', 'unknown', 'expired'])

export interface DeliveryActions {
  canRetry: boolean
  retryLabel: string
  canCopy: boolean
  copyText: string
  /** Dismissing hides the delivery anomaly from 「等你」 (useful for unknown / manually sent). */
  canDismiss: boolean
  dismissLabel: string
}

/** Recovery actions on an approved send card's delivery outcome (§底3.3: never retry `unknown`). */
export function deliveryActionsOf(a: Pick<Approval, 'kind' | 'status' | 'draft' | 'final_text' | 'delivery'>): DeliveryActions | null {
  if (a.kind !== 'send' || a.status !== 'approved' || !a.delivery) return null
  const st = a.delivery.status
  if (!COPYABLE_STATUS.has(st)) return null
  const copyText = (a.final_text ?? a.draft ?? '').trim()
  const canRetry = RETRYABLE_STATUS.has(st) && a.delivery.retryable !== false
  const retryLabel = st === 'awaiting_auth' ? '已授权，重试发送' : '重试发送'
  const canDismiss = st === 'failed' || st === 'unrouted' || st === 'awaiting_auth' || st === 'unknown'
  const dismissLabel = st === 'unknown' ? '已确认，收起' : '已手动处理，收起'
  return {
    canRetry,
    retryLabel,
    canCopy: copyText.length > 0,
    copyText,
    canDismiss,
    dismissLabel,
  }
}

/** The approved card's delivery in one line (aligned with the hub's humanizeDeliveryError and the desktop card). */
export function deliveryLine(a: Pick<Approval, 'channel' | 'delivery'>): { tone: DeliveryTone; text: string } | null {
  const d = a.delivery
  if (!d) return null
  const name = channelName(a.channel)
  if (GOING.has(d.status)) return { tone: 'going', text: d.status === 'queued' ? '排队等发…' : '正在发…' }
  if (d.status === 'sent') return { tone: 'ok', text: `已经发到${name}` }
  if (!BAD.has(d.status)) return { tone: 'bad', text: d.status }
  if (d.status === 'awaiting_auth') {
    const reason = str(d.reason) ?? str(d.error)
    return { tone: 'bad', text: reason ? `等授权，授权后自动发出：${reason}` : `等「${name}」授权，授权后自动发出` }
  }
  const raw = String(d.error ?? '').trim()
  let why: string
  if (d.status === 'unrouted' || /no channel plugin/i.test(raw)) why = `主上没有接「${name}」的出口`
  else if (d.status === 'expired') why = '过了发送期限'
  else if (d.status === 'unknown') why = `不确定${name}收到没有，去${name}里看一眼`
  else if (/scope|permission|99991672|insufficient/i.test(raw)) why = `缺少「${name}」发消息权限`
  else if (/auth|token|login|99991663|99991668|unauthorized|expired/i.test(raw)) why = `「${name}」的登录授权失效了，在桌面「设置 › 外部连接」重新授权`
  else if (/no chat for target/i.test(raw)) why = '找不到要发去的会话'
  else why = raw ? `${name}返回：${raw.replace(/\s+/g, ' ').slice(0, 200)}` : `${name}没有说原因`
  return { tone: 'bad', text: `没发出去：${why}` }
}
