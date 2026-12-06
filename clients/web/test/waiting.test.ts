// 「等你」 list and count (lib/waiting.ts): one ordered list, one number, nothing counted twice. Fictional data.
import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Approval, Matter, Task } from '../../../protocol/api/entities.ts'
import {
  buildWaiting,
  isWaitingDelivery,
  matterWaitsOnMe,
  taskNeedsMe,
  waitingCount,
  waitingSummary,
} from '../src/lib/waiting.ts'

function mkApproval(over: Partial<Approval> = {}): Approval {
  return {
    id: '1', kind: 'send', status: 'pending', origin_lane: 'triage', run_id: null, task_id: null, requester: 'e2e',
    channel: 'feishu', target: { chat_id: 'oc_demo' }, as_identity: 'user', title: '回复 · 演示项目群',
    draft: '收到，周五前给你最终版。', draft_version: 1, request: null, request_blob: null, options: null, answer: null,
    context: null, context_blob: null, refs: null, checks: null, expires_at: null, decided_by: null, decided_at: null,
    decide_note: null, final_text: null, result: null, matter_id: null, delivery: null, ts: 1000, snooze: null,
    snooze_until: null, ...over,
  }
}

function mkTask(over: Partial<Task> = {}): Task {
  return {
    id: 't1', origin_lane: 'console:main', goal: '跑一下演示仓库的测试', status: 'running', repo: '/home/demo/repo',
    node: 'local', agent: 'claude', attempt: 1, turn: 1, quota_until: null, result: null, diff_blob: null, error: null,
    matter_id: null, started: 900, ended: null, ts: 900, ...over,
  }
}

function mkMatter(over: Partial<Matter> = {}): Matter {
  return {
    id: '7', title: '演示项目交付', domain: 'work', lane: null, status: 'active', close_condition: null, keys: [],
    parent_id: null, merged_into: null, paused_at: null, last_activity_at: 800, opened_at: 100, closed_at: null,
    reviewed_at: null, ...over,
  }
}

const sent = (status: string, ts = 2000) => ({ status, error: null, ts })

test('two send cards and a task asking me: 3, and the task is its card (not counted again)', () => {
  const ask = mkApproval({ id: '3', kind: 'ask', task_id: 't1', ts: 1200 })
  const w = buildWaiting({
    approvals: [mkApproval({ id: '1', ts: 1000 }), mkApproval({ id: '2', ts: 1100 }), ask],
    tasks: [mkTask({ status: 'waiting', waiting_approval: '3' })],
  })
  assert.equal(w.count, 3)
  assert.deepEqual(w.items.map((i) => i.key), ['approval:3', 'approval:2', 'approval:1'])
  assert.deepEqual(w.byKind, { delivery: 0, approval: 2, task: 1, matter: 0 })
})

test('外发异常: failed, unrouted, awaiting_auth and unknown count and come first; in flight and sent do not count', () => {
  const approvals = [
    mkApproval({ id: 'p', ts: 5000 }),
    mkApproval({ id: 'f', status: 'approved', delivery: sent('failed', 10) }),
    mkApproval({ id: 'u', status: 'approved', delivery: sent('unrouted', 20) }),
    mkApproval({ id: 'a', status: 'approved', delivery: { ...sent('awaiting_auth', 30), reason: '飞书个人身份未授权', reason_code: 'user_auth_missing', action_hint: 'settings:connectors', retryable: true } }),
    mkApproval({ id: 'k', status: 'approved', delivery: sent('unknown', 40) }),
    mkApproval({ id: 'q', status: 'approved', delivery: sent('sending'), ts: 1 }),
    mkApproval({ id: 's', status: 'approved', delivery: sent('sent') }),
    mkApproval({ id: 'x', status: 'approved', delivery: sent('expired') }),
    mkApproval({ id: 'r', status: 'rejected' }),
  ]
  const w = buildWaiting({ approvals })
  assert.equal(w.count, 5)
  assert.deepEqual(w.items.map((i) => `${i.kind}:${i.key}`), [
    'delivery:approval:k', 'delivery:approval:a', 'delivery:approval:u', 'delivery:approval:f', 'approval:approval:p',
  ])
  assert.deepEqual(w.inFlight.map((a) => a.id), ['q'])
  assert.equal(waitingSummary(w.byKind), '4 张外发异常 · 1 张待批')
})

test('a delivery problem I put away stays away until its delivery state changes', () => {
  const f = mkApproval({ id: 'f', status: 'approved', delivery: sent('failed', 10) })
  assert.equal(isWaitingDelivery(f, { f: 'failed:10' }), false)
  assert.equal(isWaitingDelivery(f, { f: 'failed:9' }), true)
  assert.equal(isWaitingDelivery({ ...f, delivery: sent('awaiting_auth', 11) }, { f: 'failed:10' }), true)
  assert.equal(waitingCount({ approvals: [f], dismissed: { f: 'failed:10' } }), 0)
  // only approved sends: a pending or a non-send card never counts as 外发异常
  assert.equal(isWaitingDelivery(mkApproval({ kind: 'plan', status: 'approved', delivery: sent('failed') })), false)
})

test('tasks: needs_you, interrupted, or a card not on hand count; ended and plain running do not', () => {
  const none = new Set<string>()
  assert.equal(taskNeedsMe(mkTask({ needs_you: true }), none), true)
  assert.equal(taskNeedsMe(mkTask({ status: 'interrupted' }), none), true)
  assert.equal(taskNeedsMe(mkTask({ waiting_approval: '9' }), none), true)
  assert.equal(taskNeedsMe(mkTask({ waiting_approval: '9' }), new Set(['9'])), false)
  assert.equal(taskNeedsMe(mkTask(), none), false)
  assert.equal(taskNeedsMe(mkTask({ status: 'done', needs_you: true }), none), false)
  const w = buildWaiting({ approvals: [mkApproval()], tasks: [mkTask({ id: 'a', needs_you: true, last_output_at: 50 })] })
  assert.deepEqual(w.items.map((i) => i.key), ['approval:1', 'task:a'])
})

test('matters: waiting on me counts once; a card or a waiting parent stands for it', () => {
  assert.equal(matterWaitsOnMe(mkMatter({ waiting_on: 'me' })), true)
  assert.equal(matterWaitsOnMe(mkMatter({ waiting_on: 'both' })), true)
  assert.equal(matterWaitsOnMe(mkMatter({ waiting_on: 'them', wait_me_count: 2 })), false)
  assert.equal(matterWaitsOnMe(mkMatter({ wait_me_count: 1 })), true)
  assert.equal(matterWaitsOnMe(mkMatter({ waiting_on: 'me', status: 'paused' })), false)
  assert.equal(matterWaitsOnMe(mkMatter({ waiting_on: 'me', status: 'done' })), false)

  const w = buildWaiting({
    approvals: [mkApproval({ id: '1', matter_id: 7 })],
    matters: [
      mkMatter({ id: '7', waiting_on: 'me' }), // its card is on the list
      mkMatter({ id: '8', waiting_on: 'me', wait_since: 300 }),
      mkMatter({ id: '9', waiting_on: 'me', parent_id: 8 }), // folded into 8
      mkMatter({ id: '10', waiting_on: 'both', wait_since: 400 }),
    ],
  })
  assert.deepEqual(w.items.map((i) => i.key), ['approval:1', 'matter:10', 'matter:8'])
  assert.equal(waitingSummary(w.byKind), '1 张待批 · 2 件事等你回')
})

test('nothing waiting: 0 and an empty summary', () => {
  const w = buildWaiting({ approvals: [mkApproval({ status: 'approved', delivery: sent('sent') })], tasks: [mkTask()], matters: [mkMatter()] })
  assert.equal(w.count, 0)
  assert.equal(waitingSummary(w.byKind), '')
})
