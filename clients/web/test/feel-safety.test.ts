// Unit & static contract tests for Issue #253:
// Desktop feel & safety polish (Coyote Time, Hitstop, Impact Frame, Undo Toast,
// irreversible 2-step inline confirmations, reduced-motion pulse suppression, and §读5.1 OS notification redaction).
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Approval } from '../../../protocol/api/entities.ts'
import {
  HOVER_PEEK_ENTER_MS,
  HOVER_PEEK_LEAVE_MS,
  IME_COMPOSITION_GRACE_MS,
  PERSONAL_NOTIFICATION_BODY,
  QUOTE_SCROLL_DISMISS_PX,
  RECONNECT_BLIP_DEBOUNCE_MS,
  TRIAGE_SETTLED_BEAT_MS,
  TRIAGE_SETTLED_BEAT_REDUCED_MS,
  describeWideningItem,
  detectDeliveredSends,
  dismissApprovalDelivery,
  formatApprovalNotificationBody,
  getDismissedSnapshot,
  isApprovalDraftStale,
  isPersonalApproval,
  isWithinImeGrace,
  parseApprovalView,
  reconnectBannerDelayMs,
  resetDismissedDeliveriesForTest,
  shouldDismissQuoteOnScroll,
  shouldRequireApproveConfirm,
  triageSettledBeatMs,
  undismissApprovalDelivery,
} from '../src/lib/approvals.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webRoot = path.resolve(here, '..')
const readWeb = (rel: string) => readFileSync(path.join(webRoot, rel), 'utf8')
const BANNED_TERM = '\u4e3b\u4eba'

function mkApproval(over: Partial<Approval> = {}): Approval {
  return {
    id: '201',
    kind: 'send',
    status: 'pending',
    origin_lane: 'triage',
    run_id: 'r_demo_1',
    task_id: null,
    requester: '分拣起草',
    channel: 'feishu',
    target: { chat_id: 'oc_demo01' },
    as_identity: 'user',
    title: '回复 · 演示项目群',
    draft: '周五下午三点同步演示结论。',
    draft_version: 1,
    request: null,
    request_blob: null,
    options: null,
    answer: null,
    context: {
      chat_name: '演示项目群',
      sender_name: '林演示',
      trigger_text: '周五能同步吗？',
      in_thread: false,
    },
    context_blob: null,
    refs: null,
    checks: null,
    expires_at: null,
    decided_by: null,
    decided_at: null,
    decide_note: null,
    final_text: null,
    result: null,
    matter_id: null,
    delivery: null,
    ts: 1000,
    snooze: null,
    snooze_until: null,
    ...over,
  }
}

describe('Issue #253 Pillar 1: Approval stale-draft guard, confirm gating, IME grace, and triage beat', () => {
  it('locks approval only when pending and draft_version differs from seenVersion', () => {
    const v1 = mkApproval({ status: 'pending', draft_version: 1 })
    const v2 = mkApproval({ status: 'pending', draft_version: 2 })
    const decided = mkApproval({ status: 'approved', draft_version: 2 })

    assert.equal(isApprovalDraftStale(v1, 1), false)
    assert.equal(isApprovalDraftStale(v2, 1), true)
    assert.equal(isApprovalDraftStale(v2, 2), false)
    assert.equal(isApprovalDraftStale(decided, 1), false)
  })

  it('requires inline 2nd confirm on checkHits while keeping clean cards 1-click', () => {
    const cleanView = parseApprovalView(mkApproval({ checks: null }))
    const warnedView = parseApprovalView(mkApproval({ checks: { hits: ['包含明确交付时间承诺'] } }))
    assert.equal(shouldRequireApproveConfirm(cleanView), false)
    assert.equal(shouldRequireApproveConfirm(warnedView), true)
  })

  it('guards a 40ms post-compositionend window without blocking normal Enter presses', () => {
    assert.equal(IME_COMPOSITION_GRACE_MS, 40)
    assert.equal(isWithinImeGrace(0, 1000), false)
    assert.equal(isWithinImeGrace(1000, 1000), true)
    assert.equal(isWithinImeGrace(1000, 1025), true)
    assert.equal(isWithinImeGrace(1000, 1039), true)
    assert.equal(isWithinImeGrace(1000, 1040), false)
    assert.equal(isWithinImeGrace(1000, 1300), false)
    assert.equal(isWithinImeGrace(1050, 1000), false)
  })

  it('computes calm triage settled beat duration with reduced-motion shortening', () => {
    assert.equal(triageSettledBeatMs(false), TRIAGE_SETTLED_BEAT_MS)
    assert.equal(triageSettledBeatMs(true), TRIAGE_SETTLED_BEAT_REDUCED_MS)
    assert.ok(TRIAGE_SETTLED_BEAT_MS >= 180 && TRIAGE_SETTLED_BEAT_MS <= 240)
    assert.ok(TRIAGE_SETTLED_BEAT_REDUCED_MS < TRIAGE_SETTLED_BEAT_MS)
  })
})

describe('Issue #253 Pillar 2: Undo delivery dismissal, reconnect blip debounce, hover-peek, and quote scroll threshold', () => {
  it('supports dismissing and undoing a delivery alert cleanly', () => {
    const failed = mkApproval({
      id: '301',
      status: 'approved',
      delivery: { status: 'failed', error: 'timeout', ts: 5000 },
    })
    resetDismissedDeliveriesForTest(false)
    dismissApprovalDelivery(failed)
    assert.equal(getDismissedSnapshot().dismissed['301'], 'failed:5000')

    undismissApprovalDelivery('301')
    assert.equal(getDismissedSnapshot().dismissed['301'], undefined)
    // Idempotent no-op for unknown id
    undismissApprovalDelivery('missing')
    assert.deepEqual(getDismissedSnapshot().dismissed, {})
  })

  it('debounces transient reconnect blips by 1500ms while surfacing terminal errors and uncached failures immediately', () => {
    assert.equal(RECONNECT_BLIP_DEBOUNCE_MS, 1500)
    // Hidden while unpaired, live, or cold start without failure
    assert.equal(reconnectBannerDelayMs({ connState: 'retry', hadLiveSession: true, hasPairing: false }), null)
    assert.equal(reconnectBannerDelayMs({ connState: 'live', hadLiveSession: true, hasPairing: true }), null)
    assert.equal(reconnectBannerDelayMs({ connState: 'connecting', hadLiveSession: false, hasPairing: true }), null)

    // Transient states after live session debounce at 1500ms
    for (const s of ['connecting', 'handshake', 'auth', 'sync', 'retry']) {
      assert.equal(
        reconnectBannerDelayMs({ connState: s, hadLiveSession: true, hasPairing: true }),
        1500,
        `expected 1500ms debounce for ${s}`,
      )
    }

    // Terminal states and explicit uncached failures surface immediately (0ms)
    for (const s of ['auth_failed', 'pair_failed', 'upgrade']) {
      assert.equal(
        reconnectBannerDelayMs({ connState: s, hadLiveSession: true, hasPairing: true }),
        0,
        `expected immediate display for ${s}`,
      )
    }
    assert.equal(
      reconnectBannerDelayMs({
        connState: 'retry',
        hadLiveSession: false,
        uncachedFailure: true,
        hasPairing: true,
      }),
      0,
    )
  })

  it('ignores trackpad micro-inertia scrolls within 8px and dismisses Quote overlay beyond 8px', () => {
    assert.equal(QUOTE_SCROLL_DISMISS_PX, 8)
    assert.equal(shouldDismissQuoteOnScroll(100, 0, 100, 0), false)
    assert.equal(shouldDismissQuoteOnScroll(100, 0, 105, 0), false)
    assert.equal(shouldDismissQuoteOnScroll(100, 0, 108, 0), false)
    assert.equal(shouldDismissQuoteOnScroll(100, 0, 92, 0), false)
    assert.equal(shouldDismissQuoteOnScroll(100, 0, 109, 0), true)
    assert.equal(shouldDismissQuoteOnScroll(100, 0, 91, 0), true)
    assert.equal(shouldDismissQuoteOnScroll(100, 10, 100, 19), true)
  })

  it('uses calm hover-peek enter/leave grace constants', () => {
    assert.equal(HOVER_PEEK_ENTER_MS, 150)
    assert.equal(HOVER_PEEK_LEAVE_MS, 250)
  })
})

describe('Issue #253 Pillar 3: Delivered-send detection, widening descriptions, and §读5.1 notification redaction', () => {
  it('detects sending -> sent transitions once without firing on cold historical sent cards', () => {
    const oldSent = mkApproval({
      id: '10',
      status: 'approved',
      delivery: { status: 'sent', error: null, ts: 100 },
    })
    const sending = mkApproval({
      id: '11',
      status: 'approved',
      delivery: { status: 'sending', error: null, ts: 200 },
    })
    const failed = mkApproval({
      id: '12',
      status: 'approved',
      delivery: { status: 'queued', error: null, ts: 210 },
    })

    // Cold bootstrap: oldSent must NOT emit
    const step1 = detectDeliveredSends(new Set(), [oldSent, sending, failed])
    assert.deepEqual(step1.delivered, [])
    assert.deepEqual([...step1.nextInFlightIds].sort(), ['11', '12'])

    // Card 11 completes -> delivered once; card 12 fails -> not delivered
    const step2 = detectDeliveredSends(step1.nextInFlightIds, [
      oldSent,
      { ...sending, delivery: { status: 'sent', error: null, ts: 300 } },
      { ...failed, delivery: { status: 'failed', error: '500', ts: 310 } },
    ])
    assert.deepEqual(step2.delivered.map((a) => a.id), ['11'])
    assert.equal(step2.nextInFlightIds.size, 0)

    // Subsequent poll does not re-emit card 11
    const step3 = detectDeliveredSends(step2.nextInFlightIds, [
      oldSent,
      { ...sending, delivery: { status: 'sent', error: null, ts: 300 } },
    ])
    assert.deepEqual(step3.delivered, [])
  })

  it('maps Hub 409 widening keys/items into human-readable titles, consequences, and severities', () => {
    const sandbox = describeWideningItem('关闭了 agy 终端沙箱限制')
    assert.equal(sandbox.severity, 'danger')
    assert.match(sandbox.title, /沙箱/)
    assert.ok(sandbox.consequence.length > 10)

    const personal = describeWideningItem('专项幕僚「复盘助手」从工作域放宽为私人域（domain: personal）')
    assert.equal(personal.severity, 'danger')
    assert.match(personal.title, /私人域/)

    const secret = describeWideningItem('外部 MCP「github」能拿到密钥：GH_TOKEN')
    assert.equal(secret.severity, 'danger')
    assert.match(secret.title, /密钥/)

    const engine = describeWideningItem('主 Agent 引擎 pi → agy-acp')
    assert.equal(engine.severity, 'warn')
    assert.match(engine.title, /引擎/)

    const budget = describeWideningItem('每日花费提醒线 $5 → $20')
    assert.equal(budget.severity, 'warn')
    assert.match(budget.title, /预算/)

    const fallback = describeWideningItem('some_future_key')
    assert.equal(fallback.severity, 'warn')
    assert.equal(fallback.key, 'some_future_key')
    assert.ok(fallback.consequence.length > 10)
  })

  it('redacts personal-domain approval drafts in Desktop OS notifications (§读5.1)', () => {
    const workCard = mkApproval({
      id: '401',
      origin_lane: 'triage',
      title: '回复 · 演示项目群',
      draft: '演示方案已完成',
    })
    assert.equal(isPersonalApproval(workCard, { threadDomain: 'work', matterDomain: 'work' }), false)
    assert.equal(
      formatApprovalNotificationBody(workCard, { threadDomain: 'work', matterDomain: 'work' }),
      '回复 · 演示项目群',
    )

    // Personal via thread domain
    const personalThread = mkApproval({ id: '402', origin_lane: 'console:t:p1', title: '私密标题', draft: '私密正文' })
    assert.equal(isPersonalApproval(personalThread, { threadDomain: 'personal' }), true)
    assert.equal(formatApprovalNotificationBody(personalThread, { threadDomain: 'personal' }), PERSONAL_NOTIFICATION_BODY)

    // Personal via default console:main lane
    const mainLane = mkApproval({ id: '403', origin_lane: 'console:main', title: '私人安排', draft: '体检预约' })
    assert.equal(formatApprovalNotificationBody(mainLane), PERSONAL_NOTIFICATION_BODY)

    // Personal via linked matter domain
    const personalMatter = mkApproval({ id: '404', origin_lane: 'triage', matter_id: 9, title: '家事标题' })
    assert.equal(formatApprovalNotificationBody(personalMatter, { matterDomain: 'personal' }), PERSONAL_NOTIFICATION_BODY)

    // Personal via context.domain or private commitment check
    const ctxPersonal = mkApproval({ id: '405', context: { domain: 'personal' }, draft: '私密内容' })
    assert.equal(formatApprovalNotificationBody(ctxPersonal), PERSONAL_NOTIFICATION_BODY)

    const checkPrivate = mkApproval({ id: '406', checks: { hits: ['带出了私人信息'] }, draft: '家庭计划' })
    assert.equal(formatApprovalNotificationBody(checkPrivate), PERSONAL_NOTIFICATION_BODY)
  })
})

describe('Issue #253 static UI contracts across all owned files', () => {
  const ownedFiles = [
    'src/components/toast.tsx',
    'src/components/ApprovalCard.tsx',
    'src/components/WaitingTriageModal.tsx',
    'src/components/ReconnectingBanner.tsx',
    'src/components/chat/QuoteSelectionOverlay.tsx',
    'src/views/chat/ChatComposer.tsx',
    'src/views/chat/ChatMessageItems.tsx',
    'src/views/chat/PendingApprovalDock.tsx',
    'src/shell/WorkbenchShell.tsx',
    'src/styles/workbench.css',
    'src/lib/runtime.tsx',
    'src/lib/approvals.ts',
    'src/views/settings/models/WidenAckModal.tsx',
    'src/views/settings/system/ConfigPane.tsx',
    'src/views/settings/system/DevicesPane.tsx',
    'src/views/SelfView.tsx',
    'src/shell/inspector/SelfItemInspector.tsx',
    'src/shell/inspector/TaskInspector.tsx',
  ] as const

  const sources = new Map(ownedFiles.map((rel) => [rel, readWeb(rel)]))

  it('wires approval safety, triage hitstop, composer guards, and optimistic status', () => {
    const card = sources.get('src/components/ApprovalCard.tsx')!
    assert.ok(card.includes('isApprovalDraftStale'))
    assert.ok(card.includes('草稿刚更新，点此确认已看过'))
    assert.ok(card.includes('批准并发送'))
    assert.ok(card.includes('approval-confirm-bar-'))
    assert.ok(card.includes('approval-followup-toggle-'))
    assert.ok(card.includes('group-focus-within:opacity-100'))
    assert.ok(card.includes('ut-settled'))

    const triage = sources.get('src/components/WaitingTriageModal.tsx')!
    assert.ok(triage.includes('if (e.repeat) return'))
    assert.ok(triage.includes('<RefusalBanner op={activeRefusal} />'))
    assert.ok(triage.includes('triage-settled-beat'))
    assert.ok(triage.includes('triageSettledBeatMs'))

    const composer = sources.get('src/views/chat/ChatComposer.tsx')!
    assert.ok(composer.includes('useTarget(activeRun ? `run:${activeRun.id}` : null)'))
    assert.ok(composer.includes('isWithinImeGrace'))
    assert.ok(composer.includes('useReconnectingBannerVisible'))

    const items = sources.get('src/views/chat/ChatMessageItems.tsx')!
    assert.ok(items.includes('user-msg-pending-status'))
    assert.ok(items.includes('等待连上后补发'))
    assert.ok(items.includes('发送中…'))

    const dock = sources.get('src/views/chat/PendingApprovalDock.tsx')!
    assert.ok(dock.includes('detectDeliveredSends'))
    assert.ok(dock.includes("toast.success('消息已送达'"))
  })

  it('wires Toast.Action, inline 2-step irreversible confirmations, widening descriptions, and §读5.1 redaction', () => {
    const toastSrc = sources.get('src/components/toast.tsx')!
    assert.ok(toastSrc.includes('Toast.Action'))
    assert.ok(toastSrc.includes('data-testid="app-toast-action"'))

    const devices = sources.get('src/views/settings/system/DevicesPane.tsx')!
    assert.ok(devices.includes('unpair-confirm-btn'))
    assert.ok(devices.includes('revoke-device-confirm-'))

    const config = sources.get('src/views/settings/system/ConfigPane.tsx')!
    assert.ok(config.includes('config-rollback-confirm-'))
    assert.ok(config.includes('describeWideningItem'))
    assert.ok(config.includes('config-widen-ack-confirm'))

    const widen = sources.get('src/views/settings/models/WidenAckModal.tsx')!
    assert.ok(widen.includes('describeWideningItem'))
    assert.ok(widen.includes('widen-ack-confirm'))
    assert.ok(widen.includes('--status-danger') && widen.includes('--status-warn'))

    const taskIns = sources.get('src/shell/inspector/TaskInspector.tsx')!
    assert.ok(taskIns.includes('task-cancel-confirm'))

    const selfIns = sources.get('src/shell/inspector/SelfItemInspector.tsx')!
    assert.ok(selfIns.includes('self-item-delete-confirm'))

    const selfView = sources.get('src/views/SelfView.tsx')!
    assert.ok(selfView.includes('learned-veto-confirm-'))
    assert.ok(selfView.includes('proposal-rollback-confirm-'))
    assert.ok(selfView.includes("label: '撤销'"))

    const shell = sources.get('src/shell/WorkbenchShell.tsx')!
    assert.ok(shell.includes('HOVER_PEEK_ENTER_MS'))
    assert.ok(shell.includes('HOVER_PEEK_LEAVE_MS'))
    assert.ok(shell.includes('uncachedFailure={uncachedFailure}'))

    const banner = sources.get('src/components/ReconnectingBanner.tsx')!
    assert.ok(banner.includes('RECONNECT_BLIP_DEBOUNCE_MS'))
    assert.ok(banner.includes('reconnectBannerDelayMs'))

    const quote = sources.get('src/components/chat/QuoteSelectionOverlay.tsx')!
    assert.ok(quote.includes('shouldDismissQuoteOnScroll'))

    const runtime = sources.get('src/lib/runtime.tsx')!
    assert.ok(runtime.includes('formatApprovalNotificationBody'))

    const css = sources.get('src/styles/workbench.css')!
    assert.ok(css.includes('.ut-settled'))
    assert.ok(css.includes('.animate-pulse { animation: none !important; }'))
  })

  it('enforces zero window.confirm/alert, zero raw HTML sinks, zero banned terms, and strict CSP hygiene', () => {
    for (const [rel, src] of sources) {
      assert.equal(src.includes(BANNED_TERM), false, `${rel} must not contain banned honorific`)
      assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${rel} must not inject raw HTML`)
      assert.equal(/\bwindow\.(?:confirm|alert|prompt)\b/.test(src), false, `${rel} must never call window.confirm/alert/prompt`)
      assert.equal(/<iframe[\s>]/i.test(src), false, `${rel} must not embed iframes`)
    }
  })
})
