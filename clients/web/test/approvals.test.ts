// Unit & static render-safety tests for #125 (US-24) 3-section send approval cards & delivery retention/recovery UI.
import assert from 'node:assert/strict'
import { existsSync, readdirSync, readFileSync } from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Approval } from '../../../protocol/api/entities.ts'
import {
  compareActiveApprovals,
  deliveryDismissSig,
  describeDeliveryError,
  dismissApprovalDelivery,
  getDismissedSnapshot,
  hasAlertDelivery,
  isRetainedApproval,
  parseApprovalView,
  resetDismissedDeliveriesForTest,
  awaitingAuthLines,
  deliveryBatchIds,
  deliveryBatchLine,
  deliveryBatchSig,
  knownSendAsMeBlock,
  retryStuckReceipt,
  sendsAsMe,
} from '../src/lib/approvals.ts'

const webSrc = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../src')
const FORBIDDEN_TERM = '\u4e3b\u4eba'

function mkApproval(over: Partial<Approval> = {}): Approval {
  return {
    id: '101',
    kind: 'send',
    status: 'pending',
    origin_lane: 'triage',
    run_id: 'r_fake_1',
    task_id: null,
    requester: '分拣起草',
    channel: 'feishu',
    target: { chat_id: 'oc_fakechat01', message_id: 'om_fake_01', in_thread: false },
    as_identity: 'user',
    title: '回复 · 虚构项目群',
    draft: '周五下午三点同步最终方案。',
    draft_version: 1,
    request: null,
    request_blob: null,
    options: null,
    answer: null,
    context: {
      chat_name: '虚构项目群',
      sender_name: '张三',
      trigger_text: '方案周五能给到吗？',
      context_text: '12-02 10:00 李四：初稿发群里了\n12-02 10:05 王五：报价已核对\n12-02 10:10 李四：等张三拍板\n12-02 10:15 王五：好的\n12-02 10:20 张三：方案周五能给到吗？',
      in_thread: true,
      link: 'https://example.invalid/msg/om_fake_01',
      matter: '虚构项目交付',
      hold: false,
    },
    context_blob: null,
    refs: null,
    checks: { hits: ['包含明确交付时间承诺（周五下午三点）'] },
    expires_at: Date.UTC(2026, 11, 3, 14, 30),
    decided_by: null,
    decided_at: null,
    decide_note: null,
    final_text: null,
    result: null,
    matter_id: 12,
    delivery: null,
    ts: 1000,
    snooze: null,
    snooze_until: null,
    ...over,
  }
}

test('parseApprovalView structures 3-section send cards, validates links, and degrades legacy / non-send cards cleanly', () => {
  // 1. Full triage send card
  const full = parseApprovalView(mkApproval())
  assert.equal(full.isSend, true)
  assert.equal(full.isDowngradedReminder, false)
  assert.equal(full.contextSection.hasContent, true)
  assert.equal(full.contextSection.channelName, '飞书')
  assert.equal(full.contextSection.place, '群「虚构项目群」（话题内）')
  assert.equal(full.contextSection.sender, '张三')
  assert.equal(full.contextSection.triggerText, '方案周五能给到吗？')
  assert.equal(full.contextSection.recentLines.length, 5)
  assert.equal(full.contextSection.recentLines.slice(-3)[0], '12-02 10:10 李四：等张三拍板')
  assert.equal(full.contextSection.linkVerdict?.ok, true)
  assert.equal(full.contextSection.linkVerdict?.url, 'https://example.invalid/msg/om_fake_01')
  assert.equal(full.payloadSection.recipientLabel, '群「虚构项目群」（话题内）')
  assert.equal(full.payloadSection.identity, 'user')
  assert.equal(full.payloadSection.identityLabel, '用你的身份发送')
  assert.equal(full.payloadSection.text, '周五下午三点同步最终方案。')
  assert.deepEqual(full.payloadSection.checkHits, ['包含明确交付时间承诺（周五下午三点）'])
  assert.equal(full.followUpSection.matterLabel, '虚构项目交付')
  assert.match(full.followUpSection.onApprove, /用你的身份在原话题内原样回到原处/)
  assert.match(full.followUpSection.onApprove, /继续挂在「虚构项目交付」上跟踪/)
  assert.match(full.followUpSection.onTimeoutOrReject, /自动过期作废/)

  // 2. Malicious link blocked by classifyLink
  const xss = parseApprovalView(mkApproval({ context: { link: 'javascript:alert(1)' } }))
  assert.equal(xss.contextSection.linkVerdict?.ok, false)
  assert.equal(xss.contextSection.linkVerdict?.reason, 'scheme')

  // 3. Legacy card with null context / checks / as_identity degrades cleanly and reads target.chat_id
  const legacy = parseApprovalView(
    mkApproval({
      origin_lane: 'console:main',
      context: null,
      checks: null,
      as_identity: null,
      target: { chat_id: 'oc_fakelegacy01' },
      matter_id: null,
      expires_at: null,
    }),
  )
  assert.equal(legacy.contextSection.hasContent, false)
  assert.equal(legacy.contextSection.originHint, '来自主对话')
  assert.equal(legacy.payloadSection.recipientLabel, 'oc_fakelegacy01')
  assert.equal(legacy.payloadSection.identity, 'bot')
  assert.equal(legacy.payloadSection.identityLabel, '用机器人身份发送')
  assert.deepEqual(legacy.payloadSection.checkHits, [])
  assert.match(legacy.followUpSection.onApprove, /向目标原样发出，只发一次/)

  // 4. #105 downgraded reminder card vs normal glance/ask/plan
  const reminder = parseApprovalView(
    mkApproval({
      kind: 'glance',
      draft: null,
      context: { chat_name: '虚构项目群', sender_name: '张三', trigger_text: '请确认', not_drafted: '起草轮次出错' },
    }),
  )
  assert.equal(reminder.isSend, false)
  assert.equal(reminder.isDowngradedReminder, true)
  assert.equal(reminder.contextSection.notDraftedReason, '起草轮次出错')

  for (const kind of ['glance', 'ask', 'plan'] as const) {
    const other = parseApprovalView(mkApproval({ kind, context: null }))
    assert.equal(other.isSend, false)
    assert.equal(other.isDowngradedReminder, false)
  }
})

test('describeDeliveryError translates common outbox failures into plain Chinese', () => {
  assert.match(describeDeliveryError('feishu', 'unrouted'), /未启用或未连接「飞书」通道插件/)
  assert.match(describeDeliveryError('feishu', 'failed', 'spawn lark-cli ENOENT'), /lark-cli/)
  assert.match(describeDeliveryError('feishu', 'failed', 'code 99991672 permission denied'), /缺少「飞书」发消息权限/)
  assert.match(describeDeliveryError('feishu', 'failed', 'token expired 99991663'), /登录凭证已失效/)
  assert.match(describeDeliveryError('feishu', 'failed', 'feishu bot identity is not configured'), /FEISHU_APP_ID/)
  assert.match(describeDeliveryError('feishu', 'failed', 'no chat for target'), /找不到目标会话 ID/)
})

test('isRetainedApproval, compareActiveApprovals, and signature-scoped dismissal resurface on retry', () => {
  const pending = mkApproval({ id: '1', status: 'pending', ts: 200 })
  const queued = mkApproval({ id: '2', status: 'approved', delivery: { status: 'queued', error: null, ts: 1000 }, ts: 300 })
  const sending = mkApproval({ id: '3', status: 'approved', delivery: { status: 'sending', error: null, ts: 1000 }, ts: 310 })
  const failed = mkApproval({ id: '4', status: 'approved', delivery: { status: 'failed', error: 'err', ts: 1000 }, ts: 100 })
  const unrouted = mkApproval({ id: '5', status: 'approved', delivery: { status: 'unrouted', error: 'no plugin', ts: 1000 }, ts: 110 })
  const unknown = mkApproval({ id: '6', status: 'approved', delivery: { status: 'unknown', error: 'timeout', ts: 1000 }, ts: 120 })
  const sent = mkApproval({ id: '7', status: 'approved', delivery: { status: 'sent', error: null, ts: 1000 }, ts: 400 })
  const expired = mkApproval({ id: '8', status: 'approved', delivery: { status: 'expired', error: null, ts: 1000 }, ts: 410 })
  const approvedPlan = mkApproval({ id: '9', kind: 'plan', status: 'approved', delivery: null, ts: 420 })

  const empty: Record<string, string> = {}
  assert.equal(isRetainedApproval(pending, empty), true)
  assert.equal(isRetainedApproval(queued, empty), true)
  assert.equal(isRetainedApproval(sending, empty), true)
  assert.equal(isRetainedApproval(failed, empty), true)
  assert.equal(isRetainedApproval(unrouted, empty), true)
  assert.equal(isRetainedApproval(unknown, empty), true)
  assert.equal(isRetainedApproval(sent, empty), false)
  assert.equal(isRetainedApproval(expired, empty), false)
  assert.equal(isRetainedApproval(approvedPlan, empty), false)
  assert.equal(hasAlertDelivery(failed), true)
  assert.equal(hasAlertDelivery(unknown), true)
  assert.equal(hasAlertDelivery(queued), false)

  // Ordering: alert deliveries first, then pending, then in-flight
  const sorted = [queued, pending, failed, unknown].sort(compareActiveApprovals)
  assert.deepEqual(sorted.map((a) => a.id), ['6', '4', '1', '2'])

  // Signature-scoped dismissal hides current failure, but resurfaces after retry changes delivery.ts / status
  const dismissed = { [failed.id]: deliveryDismissSig(failed) }
  assert.equal(isRetainedApproval(failed, dismissed), false)
  const retriedQueued = { ...failed, delivery: { status: 'queued', error: null, ts: 2000 } }
  const retriedFailedAgain = { ...failed, delivery: { status: 'failed', error: 'err2', ts: 2000 } }
  assert.equal(isRetainedApproval(retriedQueued, dismissed), true)
  assert.equal(isRetainedApproval(retriedFailedAgain, dismissed), true)

  // Storage failure surfaces explicit storageWarning while keeping in-memory dismissal functional
  const origStorage = globalThis.localStorage
  try {
    Object.defineProperty(globalThis, 'localStorage', {
      configurable: true,
      value: {
        getItem: () => null,
        setItem: () => { throw new Error('quota exceeded') },
      },
    })
    resetDismissedDeliveriesForTest(false)
    dismissApprovalDelivery(failed)
    const snap = getDismissedSnapshot()
    assert.equal(snap.dismissed[failed.id], 'failed:1000')
    assert.ok(snap.storageWarning && snap.storageWarning.includes('未能保存到磁盘'))
  } finally {
    Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: origStorage })
    resetDismissedDeliveriesForTest(false)
  }
})

function readTree(entry: string, subdir?: string): string {
  const parts = [readFileSync(entry, 'utf8')]
  if (subdir && existsSync(subdir)) {
    for (const f of readdirSync(subdir).sort()) {
      if (f.endsWith('.ts') || f.endsWith('.tsx')) parts.push(readFileSync(path.join(subdir, f), 'utf8'))
    }
  }
  return parts.join('\n')
}

test('ApprovalCard, WorkView, ChatView, and lib/approvals enforce render safety, PD-02 tone, and required testids', () => {
  const cardSrc = readFileSync(path.join(webSrc, 'components/ApprovalCard.tsx'), 'utf8')
  const workSrc = readTree(path.join(webSrc, 'views/WorkView.tsx'), path.join(webSrc, 'views/work'))
  const chatSrc = readTree(path.join(webSrc, 'views/ChatView.tsx'), path.join(webSrc, 'views/chat'))
  const libSrc = readFileSync(path.join(webSrc, 'lib/approvals.ts'), 'utf8')

  // Required testids and LinkGate wiring
  for (const hook of [
    'approval-sec-context-',
    'approval-origin-link-',
    'approval-sec-payload-',
    'approval-checks-',
    'approval-sec-followup-',
    'copy-draft-',
    'delivery-banner-',
    'retry-send-',
    'copy-approved-',
    'dismiss-delivery-',
    'send-condition-',
    'approve-note-',
    'delivery-await-auth-',
    'delivery-fix-',
  ]) {
    assert.ok(cardSrc.includes(hook), `ApprovalCard.tsx missing ${hook}`)
  }
  assert.ok(cardSrc.includes('useLinkGate'), 'ApprovalCard.tsx must route external links through LinkGate')
  assert.ok(cardSrc.includes('export function ApprovalCard'), 'stories.json symbol ApprovalCard must stay exported')
  assert.ok(chatSrc.includes("it.name === 'approval_delivery_failed'"))

  // Verify unknown banner block never renders retry-send button (§底3.3)
  const unknownIdx = cardSrc.indexOf('isUnknownDelivery ? (')
  const sentIdx = cardSrc.indexOf('isSentDelivery ? (', unknownIdx)
  assert.ok(unknownIdx > 0 && sentIdx > unknownIdx)
  const unknownBlock = cardSrc.slice(unknownIdx, sentIdx)
  assert.equal(unknownBlock.includes('retry-send-'), false, 'unknown delivery banner must never render retry button')
  assert.equal(unknownBlock.includes('handleRetrySend'), false, 'unknown delivery banner must never call handleRetrySend')

  // Static render safety & PD-02 tone scan
  for (const [name, src] of [
    ['ApprovalCard.tsx', cardSrc],
    ['WorkView.tsx', workSrc],
    ['ChatView.tsx', chatSrc],
    ['lib/approvals.ts', libSrc],
  ] as const) {
    assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${name} must not inject raw HTML`)
    assert.equal(/<a[\s>]/.test(src), false, `${name} must not render raw <a>`)
    // ChatView has pre-existing bundled hero/local-attachment <img>; new approval surfaces must have zero <img>.
    if (name !== 'ChatView.tsx') {
      assert.equal(/<img[\s>]/.test(src), false, `${name} must not render raw <img>`)
    }
    assert.equal(src.includes(FORBIDDEN_TERM), false, `${name} must not contain forbidden tone word`)
  }
  const deliveryNoticeSlice = chatSrc.slice(
    chatSrc.indexOf("it.name === 'approval_delivery_failed'"),
    chatSrc.indexOf("it.name === 'approval_delivery_failed'") + 1200,
  )
  assert.equal(/<img[\s>]/.test(deliveryNoticeSlice), false, 'delivery failed notice branch must not render <img>')
})

test('S3 发送条件: knownSendAsMeBlock only blocks cards sent as me via feishu, on the hub verdict or connector status', () => {
  const ready = { lark_cli_installed: true, lark_user_ready: true }
  const notAuthed = { lark_cli_installed: true, lark_user_ready: false }
  const noCli = { lark_cli_installed: false, lark_user_ready: false }

  assert.equal(sendsAsMe(mkApproval()), true)
  assert.equal(sendsAsMe(mkApproval({ as_identity: 'bot' })), false)
  assert.equal(sendsAsMe(mkApproval({ channel: 'mail' })), false)
  assert.equal(sendsAsMe(mkApproval({ kind: 'plan' })), false)

  // nothing known: unknown status (older hub, failed read) never blocks
  assert.equal(knownSendAsMeBlock(null, []), null)
  assert.equal(knownSendAsMeBlock(ready, []), null)
  assert.deepEqual(knownSendAsMeBlock(notAuthed, []), { reason_code: 'user_auth_missing', title: '飞书个人身份未授权', action_hint: 'settings:connectors' })
  assert.equal(knownSendAsMeBlock(noCli, [])?.reason_code, 'lark_cli_missing')

  // another approved card parked on a personal-identity code is the hub's own verdict: it wins, newest first
  const parked = (id: string, code: string, ts: number) => mkApproval({
    id, status: 'approved', delivery: { status: 'awaiting_auth', error: `awaiting_auth:${code}: x`, ts, reason: null, reason_code: code, action_hint: 'settings:connectors', retryable: true },
  })
  assert.equal(knownSendAsMeBlock(ready, [parked('1', 'user_auth_missing', 10), parked('2', 'user_auth_expired', 20)])?.reason_code, 'user_auth_expired')
  // a parked card with an unknown code, or a bot card, or a failed one, says nothing about the personal identity
  assert.equal(knownSendAsMeBlock(ready, [parked('3', 'something_else', 30)]), null)
  assert.equal(knownSendAsMeBlock(ready, [{ ...parked('4', 'user_auth_missing', 40), as_identity: 'bot' }]), null)
  assert.equal(knownSendAsMeBlock(ready, [mkApproval({ id: '5', status: 'approved', delivery: { status: 'failed', error: 'boom', ts: 1 } })]), null)
})

test('S3 等授权: awaitingAuthLines never words a parked card as a failure and keeps the hub reason', () => {
  const withReason = awaitingAuthLines({ status: 'awaiting_auth', error: 'awaiting_auth:user_auth_missing: x', ts: 1, reason: '飞书个人身份未授权，授权后自动发出', reason_code: 'user_auth_missing' })
  assert.equal(withReason.title, '等授权，授权后自动发出')
  assert.equal(withReason.reason, '飞书个人身份未授权，授权后自动发出')
  assert.equal(/失败/.test(withReason.title), false)
  // older hub: no reason, the code still reads
  assert.equal(awaitingAuthLines({ status: 'awaiting_auth', error: null, ts: 1, reason_code: 'user_auth_expired' }).reason, '飞书个人身份授权已过期')
  assert.equal(awaitingAuthLines({ status: 'awaiting_auth', error: null, ts: 1 }).reason, null)
})

test('S3 批次: deliveryBatchIds takes approved sends with an outbox row, never pending ones, minus what I put away', () => {
  const sent = mkApproval({ id: '3', status: 'approved', delivery: { status: 'sent', error: null, ts: 5 } })
  const failed = mkApproval({ id: '12', status: 'approved', delivery: { status: 'failed', error: 'boom', ts: 6 } })
  const parked = mkApproval({ id: '7', status: 'approved', delivery: { status: 'awaiting_auth', error: null, ts: 7 } })
  const pending = mkApproval({ id: '20' })
  const approvedNoRow = mkApproval({ id: '21', status: 'approved' })
  const plan = mkApproval({ id: '22', kind: 'plan', status: 'approved', delivery: { status: 'failed', error: 'x', ts: 1 } })
  const all = [failed, pending, sent, parked, approvedNoRow, plan]
  assert.deepEqual(deliveryBatchIds(all, {}), ['3', '7', '12'])
  // a problem I put away (same delivery signature) leaves the batch; a new delivery state brings it back
  assert.deepEqual(deliveryBatchIds(all, { '12': deliveryDismissSig(failed) }), ['3', '7'])
  assert.deepEqual(deliveryBatchIds(all, { '12': 'failed:1' }), ['3', '7', '12'])
  // sent cards can't be put away (only alert states are dismissable)
  assert.deepEqual(deliveryBatchIds([sent], { '3': deliveryDismissSig(sent) }), ['3'])
  // at most 200, the newest
  const many = Array.from({ length: 205 }, (_, i) => mkApproval({ id: String(i + 1), status: 'approved', delivery: { status: 'sent', error: null, ts: i } }))
  const ids = deliveryBatchIds(many, {})
  assert.equal(ids.length, 200)
  assert.equal(ids[0], '6')

  const sig1 = deliveryBatchSig(all, ['3', '12'])
  const sig2 = deliveryBatchSig([sent, { ...failed, delivery: { status: 'queued', error: null, ts: 9 } }], ['3', '12'])
  assert.notEqual(sig1, sig2)
})

test('S3 批次: one line, and the 全部重试 receipt is never silent', () => {
  assert.equal(deliveryBatchLine({ sent: 1, in_flight: 0, stuck: 2, retryable: 2, reasons: [] }), '已发 1，卡住 2')
  assert.equal(deliveryBatchLine({ sent: 0, in_flight: 1, stuck: 1, retryable: 1, reasons: [] }), '已发 0，卡住 1，在发 1')
  assert.equal(retryStuckReceipt({ ok: true, retried: ['1', '2'], skipped: [] }), '已重新排队 2 张，正在发出')
  assert.equal(
    retryStuckReceipt({ ok: true, retried: ['1'], skipped: [{ id: '2', error: '回执不明，可能已发出，不重试' }, { id: '3', error: '回执不明，可能已发出，不重试' }] }),
    '已重新排队 1 张，正在发出；跳过 2 张（回执不明，可能已发出，不重试）',
  )
  assert.equal(retryStuckReceipt({ ok: true, retried: [], skipped: [] }), '这批没有可以重试的卡')
  assert.equal(retryStuckReceipt({ ok: false, error: 'offline' }), '全部重试没成功：offline')
})

test('S3 全部重试 approves nothing: the bar only calls retry-stuck, and the action posts ids only', () => {
  const bar = readFileSync(path.join(webSrc, 'components/DeliveryBatchBar.tsx'), 'utf8')
  assert.equal(/actions\.decide|\/decide/.test(bar), false, 'the batch bar must never decide a card')
  for (const id of ['delivery-batch', 'delivery-batch-line', 'delivery-batch-reasons', 'retry-stuck', 'retry-stuck-receipt']) {
    assert.ok(bar.includes(`"${id}"`), `DeliveryBatchBar.tsx missing ${id}`)
  }
  assert.equal(/dangerouslySetInnerHTML|<a[\s>]|<img[\s>]/.test(bar), false)
})
