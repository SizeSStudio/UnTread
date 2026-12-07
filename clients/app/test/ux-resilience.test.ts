// Unit tests for Issue #255 (clients/app UX resilience): unified 等你 count, WorkLog folding,
// ConnBanner blip debounce, notification response deduplication, ZoomImage tap disambiguation,
// delivery recovery actions, and static regression guards. Fictional data only.
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { test } from 'node:test'
import type { Approval, Input, Item, Matter, Task } from '../../../protocol/api/entities.ts'
import type { Live, TimelineRow } from '../../shared/src/store/store.ts'
import { deliveryActionsOf, deliveryLine } from '../src/chat/sendCard.ts'
import { groupTimelineRows, summarizeWorkLog, worklogFileRefs } from '../src/chat/worklog.ts'
import { createTapDisambiguator, TAP_DISAMBIGUATE_MS } from '../src/files/tap.ts'
import { createResponseDeduper, responseKeyOf } from '../src/push/responseDedupe.ts'
import { CONN_BLIP_DEBOUNCE_MS, isTransientConnState, shouldDebounceConnBanner } from '../src/ui/connBannerLogic.ts'
import {
  buildWaiting,
  deliveryDismissSig,
  isWaitingDelivery,
  matterWaitsOnMe,
  taskNeedsMe,
  waitingCount,
  waitingSummary,
} from '../src/waiting.ts'

const APP_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')

function mkApproval(over: Partial<Approval> = {}): Approval {
  return {
    id: '1', kind: 'send', status: 'pending', origin_lane: 'triage', run_id: null, task_id: null, requester: 'test',
    channel: 'feishu', target: { chat_id: 'oc_fake' }, as_identity: 'user', title: '回复 · 虚构项目群',
    draft: '周四上午十点可以。', draft_version: 1, request: null, request_blob: null, options: null, answer: null,
    context: null, context_blob: null, refs: null, checks: null, expires_at: null, decided_by: null, decided_at: null,
    decide_note: null, final_text: null, result: null, matter_id: null, delivery: null, ts: 1000, snooze: null,
    snooze_until: null, ...over,
  }
}

function mkTask(over: Partial<Task> = {}): Task {
  return {
    id: 't1', origin_lane: 'console:main', goal: '整理虚构仓库日志', status: 'running', repo: '/tmp/fake-repo',
    node: 'local', agent: 'claude', attempt: 1, turn: 1, quota_until: null, result: null, diff_blob: null, error: null,
    matter_id: null, started: 900, ended: null, ts: 900, ...over,
  }
}

function mkMatter(over: Partial<Matter> = {}): Matter {
  return {
    id: 'm1', title: '虚构事项', domain: 'work', lane: null, status: 'open', close_condition: null, keys: [],
    parent_id: null, merged_into: null, paused_at: null, last_activity_at: 800, opened_at: 100, closed_at: null,
    reviewed_at: null, ...over,
  }
}

function mkTool(id: string, over: Partial<Item> = {}): Item {
  return {
    id, lane: 'console:main', run_id: 'r1', kind: 'tool', status: 'ok', ts: 1000, ended: 1100,
    name: 'Read', call_id: `call_${id}`, body: { args: {}, result: 'ok' }, blob: null, truncated: false,
    live_key: id, ...over,
  }
}

function mkAssistant(id: string, text = '好的', ts = 2000): TimelineRow {
  const item: Item = {
    id, lane: 'console:main', run_id: 'r1', kind: 'assistant', status: 'ok', ts, ended: ts + 10,
    name: null, call_id: null, body: { text }, blob: null, truncated: false, live_key: null,
  }
  return { entity: 'item', id, ts, rec: { seq: 1, data: item } }
}

function mkToolRow(item: Item): TimelineRow {
  return { entity: 'item', id: item.id, ts: item.ts, rec: { seq: 1, data: item } }
}

function mkInputRow(id: string, over: Partial<Input> = {}): TimelineRow {
  const inp: Input = {
    id, lane: 'console:main', kind: 'user', source: 'client', status: 'done', run_id: 'r1',
    device_id: 'dev_fake', text: '看看日志', sender_name: null, owner: true, ts: 500, ...over,
  }
  return { entity: 'input', id, ts: inp.ts, rec: { seq: 1, data: inp } }
}

const deliv = (status: string, ts = 2000, extra: Record<string, unknown> = {}) => ({ status, error: null, ts, ...extra })

// ── 1. Unified 等你 count & ordering ────────────────────────────────────────────────────────────────────────

test('waiting: counts pending approvals, delivery anomalies, waiting tasks, and waiting matters without double-counting', () => {
  const ask = mkApproval({ id: '3', kind: 'ask', task_id: 't1', ts: 1200 })
  const w = buildWaiting({
    approvals: [
      mkApproval({ id: '1', ts: 1000, snooze: 'tonight' }),
      mkApproval({ id: '2', ts: 1100, expires_at: 5000 }),
      ask,
      mkApproval({ id: 'f', status: 'approved', delivery: deliv('failed', 3000) }),
      mkApproval({ id: 'u', status: 'approved', delivery: deliv('unrouted', 3100) }),
      mkApproval({ id: 'a', status: 'approved', delivery: deliv('awaiting_auth', 3200, { reason: '未授权' }) }),
      mkApproval({ id: 'k', status: 'approved', delivery: deliv('unknown', 3300) }),
      mkApproval({ id: 'q', status: 'approved', delivery: deliv('sending', 3400), ts: 400 }),
      mkApproval({ id: 's', status: 'approved', delivery: deliv('sent', 3500) }),
    ],
    tasks: [
      mkTask({ id: 't1', status: 'waiting', waiting_approval: '3' }), // covered by ask card 3
      mkTask({ id: 't2', status: 'interrupted', ts: 1500 }),
      mkTask({ id: 't3', status: 'done', needs_you: true }),
    ],
    matters: [
      mkMatter({ id: '10', waiting_on: 'me', wait_since: 2000 }),
      mkMatter({ id: '11', waiting_on: 'me', parent_id: 10 }), // folded into parent 10
      mkMatter({ id: '12', waiting_on: 'both', wait_since: 2100 }),
    ],
  })

  // 4 delivery anomalies + 3 pending approvals + 1 standalone waiting task + 2 matters = 10
  assert.equal(w.count, 10)
  assert.deepEqual(w.byKind, { delivery: 4, approval: 2, task: 2, matter: 2 })
  assert.deepEqual(w.inFlight.map((a) => a.id), ['q'])
  // Delivery anomalies first (newest first), then pending approvals (non-snoozed earliest deadline first, snoozed last),
  // then task, then matters
  assert.deepEqual(w.items.map((it) => it.key), [
    'approval:k', 'approval:a', 'approval:u', 'approval:f',
    'approval:2', 'approval:3', 'approval:1',
    'task:t2',
    'matter:12', 'matter:10',
  ])
  assert.equal(waitingSummary(w.byKind), '4 张外发异常 · 2 张待批 · 2 个任务等你 · 2 件事等你回')
})

test('waiting: dismissal hides matching delivery signature and re-surfaces when delivery changes', () => {
  const f = mkApproval({ id: 'f', status: 'approved', delivery: deliv('failed', 100) })
  const sig = deliveryDismissSig(f)
  assert.equal(sig, 'failed:100')
  assert.equal(isWaitingDelivery(f, { f: sig }), false)
  assert.equal(waitingCount({ approvals: [f], dismissed: { f: sig } }), 0)
  assert.equal(isWaitingDelivery({ ...f, delivery: deliv('failed', 200) }, { f: sig }), true)
  assert.equal(isWaitingDelivery({ ...f, delivery: deliv('awaiting_auth', 100) }, { f: sig }), true)
})

test('waiting: matter covered by an approval or delivery card is not double-counted', () => {
  const w = buildWaiting({
    approvals: [mkApproval({ id: '1', matter_id: 7 })],
    matters: [mkMatter({ id: '7', waiting_on: 'me' }), mkMatter({ id: '8', wait_me_count: 1 })],
  })
  assert.equal(w.count, 2)
  assert.deepEqual(w.items.map((i) => i.key), ['approval:1', 'matter:8'])
  assert.equal(matterWaitsOnMe(mkMatter({ status: 'paused', waiting_on: 'me' })), false)
  assert.equal(taskNeedsMe(mkTask({ waiting_approval: '9' }), new Set(['9'])), false)
  assert.equal(taskNeedsMe(mkTask({ waiting_approval: '9' }), new Set()), true)
})

// ── 2. WorkLog grouping & live attachment ───────────────────────────────────────────────────────────────────

test('worklog: groups consecutive tool rows with stable key, splits on non-tool rows, and filters wake-up inputs', () => {
  const t1 = mkTool('t1', { ts: 1000 })
  const t2 = mkTool('t2', { ts: 1010, status: 'running', name: 'Bash', live_key: 'lk_2' })
  const t3 = mkTool('t3', { ts: 3000, status: 'error', name: 'Write' })
  const rows: TimelineRow[] = [
    mkInputRow('in1'),
    mkInputRow('wake1', { kind: 'task', source: 'task_done', ts: 900 }),
    mkToolRow(t1),
    mkToolRow(t2),
    mkAssistant('a1', '阶段汇报', 2000),
    mkToolRow(t3),
  ]
  const liveTool: Live = { run: 'r1', item: 'lk_2', text: 'running tests...', chunks: 1, stale: false, tool: 'Bash' }
  const liveAssistant: Live = { run: 'r1', item: 'r1:a2', text: '继续分析', chunks: 2, stale: false }

  const { segments, toolLive } = groupTimelineRows(rows, [liveTool, liveAssistant])
  assert.deepEqual(segments.map((s) => `${s.kind}:${s.key}`), [
    'row:input:in1',
    'worklog:worklog:t1',
    'row:item:a1',
    'worklog:worklog:t3',
    'live:live:r1:r1:a2',
  ])
  assert.equal(toolLive.get('lk_2'), liveTool)
  // liveTool was attached to t2, so it must not appear as a duplicate standalone live row
  assert.equal(segments.filter((s) => s.kind === 'live').length, 1)

  const g1 = segments[1]!
  assert.equal(g1.kind, 'worklog')
  if (g1.kind === 'worklog') {
    assert.deepEqual(g1.items.map((x) => x.id), ['t1', 't2'])
    const sum = summarizeWorkLog(g1.items)
    assert.equal(sum.running, true)
    assert.equal(sum.label, '正在执行 Bash（第 2 步）')
  }

  const g2 = segments[3]!
  assert.equal(g2.kind, 'worklog')
  if (g2.kind === 'worklog') {
    const sum = summarizeWorkLog(g2.items)
    assert.equal(sum.running, false)
    assert.equal(sum.failed, 1)
    assert.equal(sum.label, '处理了 1 步（1 步出错）')
  }

  // Historical mcp_sbot_kb_read & new mcp_untread_lens_read render clean Chinese labels without raw prefixes
  for (const raw of ['mcp_sbot_kb_read', 'mcp__sbot__kb_read', 'mcp_untread_lens_read', 'mcp__ut__lens_read', 'lens_read']) {
    const sum = summarizeWorkLog([mkTool('tl', { status: 'running', name: raw })])
    assert.equal(sum.activeName, '读镜头材料', raw)
    assert.equal(sum.label, '正在执行 读镜头材料…', raw)
  }
})

test('worklog: extracts deduplicated file refs from finished tools only', () => {
  const refs = worklogFileRefs([
    mkTool('t1', { status: 'ok', body: { args: { file_path: '/tmp/fake/notes.md' } } }),
    mkTool('t2', { status: 'ok', body: { args: { file_path: '/tmp/fake/notes.md' } } }),
    mkTool('t3', { status: 'ok', body: { args: { file_path: '/tmp/fake/page.html' } } }),
    mkTool('t4', { status: 'running', body: { args: { file_path: '/tmp/fake/wip.md' } } }),
  ])
  assert.deepEqual(refs.map((r) => r.name), ['notes.md', 'page.html'])
})

// ── 3. ConnBanner blip debounce ─────────────────────────────────────────────────────────────────────────────

test('connBannerLogic: debounces transient states only after a live session, never offline or terminal states', () => {
  assert.equal(CONN_BLIP_DEBOUNCE_MS, 1500)
  for (const s of ['connecting', 'handshake', 'auth', 'sync'] as const) {
    assert.equal(isTransientConnState(s, false), true)
    assert.equal(isTransientConnState(s, true), false, 'hub offline stays immediate')
    assert.equal(shouldDebounceConnBanner(s, false, true), true)
    assert.equal(shouldDebounceConnBanner(s, false, false), false, 'cold start before first live does not hide')
  }
  for (const s of ['live', 'idle', 'stopped', 'retry', 'waiting_hub', 'auth_failed', 'pair_failed', 'upgrade'] as const) {
    assert.equal(shouldDebounceConnBanner(s, false, true), false)
  }
})

// ── 4. Notification response deduplication ──────────────────────────────────────────────────────────────────

test('responseDedupe: deduplicates repeated getLastNotificationResponseAsync responses and evicts oldest', () => {
  const d = createResponseDeduper(2)
  const r1 = { actionIdentifier: 'default', notification: { date: 1000, request: { identifier: 'n1', content: { data: { ref: 'approval:1' } } } } }
  const r2 = { actionIdentifier: 'default', notification: { date: 2000, request: { identifier: 'n2', content: { data: { ref: 'approval:2' } } } } }
  const r3 = { actionIdentifier: 'default', notification: { date: 3000, request: { identifier: 'n3', content: { data: { ref: 'approval:3' } } } } }

  assert.equal(d.claim(r1), true)
  assert.equal(d.claim(r1), false, 'remount replay must be ignored')
  assert.equal(d.claim(r2), true)
  assert.equal(d.claim(r3), true)
  // r1 evicted because maxEntries = 2
  assert.equal(d.has(responseKeyOf(r1)!), false)
  assert.equal(d.has(responseKeyOf(r2)!), true)
  assert.equal(d.has(responseKeyOf(r3)!), true)

  // fallback key from data when identifier is absent
  const noId = { actionIdentifier: 'default', notification: { date: 4000, request: { identifier: '', content: { data: { push_id: 'p9', ref: 'task:9' } } } } }
  assert.equal(d.claim(noId), true)
  assert.equal(d.claim(noId), false)
})

// ── 5. ZoomImage tap disambiguation ─────────────────────────────────────────────────────────────────────────

test('tap disambiguator: single tap fires after 240ms; double tap cancels single tap and zooms only', () => {
  let now = 1000
  let nextId = 1
  const queue = new Map<number, { at: number; fn: () => void }>()
  const timers = {
    now: () => now,
    set: (fn: () => void, ms: number) => {
      const id = nextId++
      queue.set(id, { at: now + ms, fn })
      return id as unknown as ReturnType<typeof setTimeout>
    },
    clear: (id: ReturnType<typeof setTimeout>) => { queue.delete(id as unknown as number) },
  }
  const advance = (ms: number) => {
    now += ms
    for (const [id, item] of [...queue]) {
      if (item.at <= now) { queue.delete(id); item.fn() }
    }
  }

  const singles: { x: number; y: number }[] = []
  let doubles = 0
  const tapper = createTapDisambiguator<{ x: number; y: number }>({
    delayMs: TAP_DISAMBIGUATE_MS,
    timers,
    onDouble: () => { doubles++ },
    onSingle: (pt) => { singles.push(pt) },
  })

  // Single tap in annotation mode waits 240ms
  assert.equal(tapper.tap({ x: 0.2, y: 0.3 }), 'scheduled')
  assert.equal(singles.length, 0)
  advance(TAP_DISAMBIGUATE_MS - 1)
  assert.equal(singles.length, 0)
  advance(1)
  assert.deepEqual(singles, [{ x: 0.2, y: 0.3 }])
  assert.equal(doubles, 0)

  // Double tap within 240ms cancels single-tap annotation point and fires zoom only
  now += 500
  assert.equal(tapper.tap({ x: 0.5, y: 0.5 }), 'scheduled')
  advance(120)
  assert.equal(tapper.tap({ x: 0.5, y: 0.5 }), 'double')
  assert.equal(doubles, 1)
  advance(500)
  assert.equal(singles.length, 1, 'second tap must cancel pending single-tap annotation point')

  // Pinch/drag cancel prevents stray single-tap
  now += 500
  assert.equal(tapper.tap({ x: 0.8, y: 0.8 }), 'scheduled')
  tapper.cancel()
  advance(500)
  assert.equal(singles.length, 1)

  // Non-annotation mode: single tap schedules nothing, double tap zooms
  now += 500
  assert.equal(tapper.tap(null), 'idle')
  advance(100)
  assert.equal(tapper.tap(null), 'double')
  assert.equal(doubles, 2)
})

// ── 6. Delivery line & recovery actions ─────────────────────────────────────────────────────────────────────

test('sendCard: awaiting_auth wording and delivery recovery actions respect §底3.3', () => {
  const authLine = deliveryLine({ channel: 'feishu', delivery: deliv('awaiting_auth', 100, { reason: '飞书个人身份未授权' }) as never })
  assert.deepEqual(authLine, { tone: 'bad', text: '等授权，授权后自动发出：飞书个人身份未授权' })
  assert.match(deliveryLine({ channel: 'feishu', delivery: deliv('awaiting_auth', 100) as never })!.text, /等「飞书」授权/)

  const failed = deliveryActionsOf(mkApproval({ status: 'approved', final_text: '改好的消息', delivery: deliv('failed') as never }))
  assert.deepEqual(failed, { canRetry: true, retryLabel: '重试发送', canCopy: true, copyText: '改好的消息', canDismiss: true, dismissLabel: '已手动处理，收起' })

  const auth = deliveryActionsOf(mkApproval({ status: 'approved', delivery: deliv('awaiting_auth') as never }))
  assert.equal(auth?.canRetry, true)
  assert.equal(auth?.retryLabel, '已授权，重试发送')
  assert.equal(auth?.canCopy, true)

  // §底3.3: unknown must NEVER offer Retry (risk of duplicate send), only Copy + confirm dismiss
  const unknown = deliveryActionsOf(mkApproval({ status: 'approved', delivery: deliv('unknown') as never }))
  assert.equal(unknown?.canRetry, false)
  assert.equal(unknown?.canCopy, true)
  assert.equal(unknown?.canDismiss, true)
  assert.equal(unknown?.dismissLabel, '已确认，收起')

  // Explicit retryable: false from hub disables Retry
  const nonRetryable = deliveryActionsOf(mkApproval({ status: 'approved', delivery: deliv('failed', 100, { retryable: false }) as never }))
  assert.equal(nonRetryable?.canRetry, false)
  assert.equal(nonRetryable?.canCopy, true)

  assert.equal(deliveryActionsOf(mkApproval({ status: 'approved', delivery: deliv('sent') as never })), null)
  assert.equal(deliveryActionsOf(mkApproval({ status: 'pending' })), null)
})

// ── 7. Static regression guards ─────────────────────────────────────────────────────────────────────────────

test('static guards: Issue #255 fixes remain wired across app screens', () => {
  const timeline = fs.readFileSync(path.join(APP_ROOT, 'src/chat/Timeline.tsx'), 'utf8')
  assert.doesNotMatch(timeline, /左侧「它自己 · 设置」/)
  assert.match(timeline, /useState\(false\)/)
  assert.match(timeline, /setPagingErr/)
  assert.match(timeline, /WorkLogRow/)
  assert.match(timeline, /hitSlop=\{12\}/)

  const index = fs.readFileSync(path.join(APP_ROOT, 'app/(tabs)/index.tsx'), 'utf8')
  assert.match(index, /useBooted/)
  assert.match(index, /useWaiting/)
  assert.match(index, /waiting-link-quiet/)

  const approvalCard = fs.readFileSync(path.join(APP_ROOT, 'src/chat/ApprovalCard.tsx'), 'utf8')
  assert.match(approvalCard, /actions\.retryApproval/)
  assert.match(approvalCard, /approval-snooze-row/)
  assert.match(approvalCard, /approval-copy/)

  const useGet = fs.readFileSync(path.join(APP_ROOT, 'src/w5/useGet.ts'), 'utf8')
  assert.match(useGet, /resKey/)

  const page = fs.readFileSync(path.join(APP_ROOT, 'src/ui/page.tsx'), 'utf8')
  assert.match(page, /RefreshControl/)
})
