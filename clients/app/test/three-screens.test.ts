// The phone's three screens say the same things the desktop does: a send card's three parts and its delivery line
// (src/chat/sendCard.ts), a task's live plan steps (src/task/steps.ts). Fictional data only.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import type { Approval } from '../../../protocol/api/entities.ts'
import { deliveryLine, hasContext, sendCardView } from '../src/chat/sendCard.ts'
import { summarizeSteps } from '../src/task/steps.ts'

const card = (o: Partial<Approval> = {}): Approval => ({
  id: '7', kind: 'send', status: 'pending', origin_lane: 'triage', run_id: null, task_id: null, requester: 'triage',
  channel: 'feishu', target: { chat: 'oc_fake' }, as_identity: 'user', title: '发到群「虚构项目群」', draft: '周四上午十点可以。',
  draft_version: 1, request: null, request_blob: null, options: null, answer: null,
  context: { chat_name: '虚构项目群', sender_name: '小样', trigger_text: '周四方便吗？' }, context_blob: null, refs: null, checks: null,
  expires_at: null, decided_by: null, decided_at: null, decide_note: null, final_text: null, result: null, matter_id: null,
  delivery: null, ts: 1, ...o,
})

test('a send card reads in three parts: where from, what goes out as whom, what happens after', () => {
  const v = sendCardView(card())
  assert.ok(hasContext(v))
  assert.equal(v.context.place, '群「虚构项目群」')
  assert.equal(v.context.sender, '小样')
  assert.equal(v.context.trigger, '周四方便吗？')
  assert.equal(v.payload.to, '飞书 · 群「虚构项目群」')
  assert.equal(v.payload.identity, '以你的名义发')
  assert.equal(v.payload.text, '周四上午十点可以。')
  assert.match(v.after.onApprove, /原样回到原处，只发一次/)
  assert.match(v.after.onReject, /这张卡作废/)
})

test('no context: the section is left out; the recipient falls back to the target, then the title', () => {
  const v = sendCardView(card({ context: null, origin_lane: 'console:main', target: { name: '虚构联系人' }, as_identity: 'bot' }))
  assert.equal(hasContext(v), false)
  assert.equal(v.payload.to, '飞书 · 虚构联系人')
  assert.equal(v.payload.identity, '以机器人身份发')
  assert.match(v.after.onApprove, /发给对方/)
  assert.equal(sendCardView(card({ context: null, target: null })).payload.to, '飞书 · 发到群「虚构项目群」')
})

test('an approved card shows the text that went out (final_text), and commitment-check hits', () => {
  const v = sendCardView(card({ status: 'approved', final_text: '改过的一版', checks: { hits: ['答应了日期', ' '] } }))
  assert.equal(v.payload.text, '改过的一版')
  assert.deepEqual(v.payload.checks, ['答应了日期'])
})

test('the delivery line says plainly whether it went out and why not', () => {
  const d = (status: string, error: string | null = null) => deliveryLine({ channel: 'feishu', delivery: { status, error, ts: 1 } as never })
  assert.equal(deliveryLine({ channel: 'feishu', delivery: null }), null)
  assert.deepEqual(d('queued'), { tone: 'going', text: '排队等发…' })
  assert.deepEqual(d('sent'), { tone: 'ok', text: '已经发到飞书' })
  assert.deepEqual(d('unrouted'), { tone: 'bad', text: '没发出去：主上没有接「飞书」的出口' })
  assert.match(d('failed', 'token expired 99991663')!.text, /授权失效/)
  assert.match(d('failed', 'lack of scope')!.text, /缺少「飞书」发消息权限/)
  assert.match(d('failed', 'boom\n\nboom')!.text, /^没发出去：飞书返回：boom boom$/)
  assert.match(d('unknown')!.text, /不确定飞书收到没有/)
})

test('plan steps: progress, the current step, failures; nothing for a task without steps', () => {
  assert.equal(summarizeSteps(undefined), null)
  assert.equal(summarizeSteps([]), null)
  const s = summarizeSteps([{ title: '读代码', status: 'done' }, { title: '改  测试', status: 'in_progress' }, { title: '开 PR', status: 'pending' }])!
  assert.equal(s.line, '1/3 步 · 正在：改 测试')
  assert.equal(summarizeSteps([{ title: 'a', status: 'done' }, { title: 'b', status: 'failed' }])!.line, '1/2 步 · 1 步没成')
  assert.equal(summarizeSteps([{ title: 'a', status: 'done' }, { title: 'b', status: 'skipped' }])!.line, '2/2 步 · 都做完了')
  // an older or odd executor's shape still reads (normalizePlanSteps)
  assert.equal(summarizeSteps([{ content: 'x', status: 'completed' }, { junk: 1 }])!.line, '1/1 步 · 都做完了')
})
