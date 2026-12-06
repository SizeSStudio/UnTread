// Unit & static guardrail tests for Issue #195 live plan step checklists across ChatTimeline, TaskStatusCapsule, and TaskInspector.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Input, Item, Task } from '../../../protocol/api/entities.ts'
import type { PlanStep } from '../../../protocol/plan.ts'
import type { TimelineRow } from '../../shared/src/store/store.ts'
import { capsuleStage } from '../src/lib/task-capsule.ts'
import {
  buildTimelineSegments,
  extractPlanSteps,
  isTaskWakeUp,
  formatTaskStepSubtitle,
  stepGlyph,
  summarizePlanSteps,
} from '../src/lib/task-steps.ts'

const webSrc = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../src')

function makeItemRow(over: Partial<Item> & { id: string; run_id: string; kind: string; ts: number }): TimelineRow {
  const item: Item = {
    lane: 'console:main',
    status: 'done',
    ended: over.ts + 100,
    name: null,
    call_id: null,
    body: null,
    blob: null,
    truncated: false,
    live_key: null,
    ...over,
  }
  return { entity: 'item', id: item.id, ts: item.ts, rec: { seq: 1, data: item } }
}

function makeInputRow(id: string, ts: number, text: string): TimelineRow {
  const inp: Input = {
    id,
    lane: 'console:main',
    kind: 'user',
    source: 'client',
    status: 'done',
    run_id: null,
    device_id: 'dev-1',
    text,
    sender_name: null,
    owner: true,
    ts,
  }
  return { entity: 'input', id, ts, rec: { seq: 1, data: inp } }
}

function makeTask(over: Partial<Task> = {}): Task {
  return {
    id: 't195',
    origin_lane: 'console:main',
    goal: '贯通实时步骤清单',
    status: 'running',
    repo: 'demo/repo',
    node: 'local',
    agent: 'codex',
    attempt: 1,
    turn: 1,
    quota_until: null,
    result: null,
    diff_blob: null,
    error: null,
    matter_id: null,
    started: 1_700_000_000_000,
    ended: null,
    ts: 1_700_000_000_000,
    ...over,
  }
}

test('summarizePlanSteps returns null for empty inputs and accurate progress for all tones', () => {
  assert.equal(summarizePlanSteps(null), null)
  assert.equal(summarizePlanSteps(undefined), null)
  assert.equal(summarizePlanSteps([]), null)
  assert.deepEqual(extractPlanSteps({ steps: [{ content: '   ', status: 'pending' }] }), [])

  // Active in_progress step
  const running = summarizePlanSteps([
    { title: '核对协议', status: 'done' },
    { title: '正在核对协议变更', status: 'in_progress' },
    { title: '补齐单测', status: 'pending' },
    { title: '截图核验', status: 'pending' },
    { title: '提交 PR', status: 'pending' },
  ])
  assert.ok(running)
  assert.equal(running.tone, 'running')
  assert.equal(running.current, 2)
  assert.equal(running.total, 5)
  assert.equal(running.counterLabel, '步骤 2/5')
  assert.equal(running.headline, '步骤 2/5 · 正在核对协议变更')
  assert.equal(running.shortLabel, '步骤 2/5：正在核对协议变更')

  // Failed step when none in_progress
  const failed = summarizePlanSteps([
    { title: '核对协议', status: 'done' },
    { title: '跑客户端构建', status: 'failed' },
    { title: '提交 PR', status: 'pending' },
  ])
  assert.ok(failed)
  assert.equal(failed.tone, 'failed')
  assert.equal(failed.current, 2)
  assert.equal(failed.headline, '步骤 2/3 · 跑客户端构建（异常）')

  // All done
  const done = summarizePlanSteps([
    { title: '一', status: 'done' },
    { title: '二', status: 'done' },
    { title: '三', status: 'done' },
  ])
  assert.ok(done)
  assert.equal(done.tone, 'done')
  assert.equal(done.progressRatio, 1)
  assert.equal(done.headline, '步骤 3/3 · 已全部完成')

  // Done with skipped
  const withSkipped = summarizePlanSteps([
    { title: '一', status: 'done' },
    { title: '二', status: 'skipped' },
    { title: '三', status: 'done' },
  ])
  assert.ok(withSkipped)
  assert.equal(withSkipped.tone, 'done')
  assert.equal(withSkipped.headline, '步骤 2/3 · 已完成（跳过 1）')

  // Pending only
  const pending = summarizePlanSteps([
    { title: '第一步', status: 'pending' },
    { title: '第二步', status: 'pending' },
  ])
  assert.ok(pending)
  assert.equal(pending.tone, 'pending')
  assert.equal(pending.headline, '步骤 0/2 · 第一步')

  assert.equal(stepGlyph('done'), '✓')
  assert.equal(stepGlyph('in_progress'), '●')
  assert.equal(stepGlyph('pending'), '○')
  assert.equal(stepGlyph('failed'), '✕')
  assert.equal(stepGlyph('skipped'), '–')
})

test('formatTaskStepSubtitle renders compact live subtitle for TaskStatusCapsule and null when empty', () => {
  const noStepsTask = makeTask({ status: 'running' })
  assert.equal(formatTaskStepSubtitle(noStepsTask, capsuleStage(noStepsTask)), null)

  const steps: PlanStep[] = [
    { title: '设计协议', status: 'done' },
    { title: '实现适配器', status: 'done' },
    { title: '跑单测', status: 'in_progress' },
    { title: '构建验证', status: 'pending' },
    { title: '提 PR', status: 'pending' },
  ]
  const runningTask = makeTask({ status: 'running', steps })
  const runSub = formatTaskStepSubtitle(runningTask, capsuleStage(runningTask))
  assert.deepEqual(runSub, { text: '运行中 · 步骤 3/5：跑单测', tone: 'running', glyph: '●' })

  const waitTask = makeTask({ status: 'waiting', waiting_approval: 'ap-9', steps })
  const waitSub = formatTaskStepSubtitle(waitTask, capsuleStage(waitTask))
  assert.deepEqual(waitSub, { text: '等你点头 · 步骤 3/5：跑单测', tone: 'running', glyph: '●' })

  const doneSteps: PlanStep[] = [
    { title: '设计协议', status: 'done' },
    { title: '跑单测', status: 'done' },
  ]
  const doneTask = makeTask({ status: 'done', steps: doneSteps })
  const doneSub = formatTaskStepSubtitle(doneTask, capsuleStage(doneTask))
  assert.deepEqual(doneSub, { text: '已完成 · 步骤 2/2', tone: 'done', glyph: '✓' })

  const failedTask = makeTask({
    status: 'failed',
    error: 'boom',
    steps: [
      { title: '设计协议', status: 'done' },
      { title: '跑单测', status: 'failed' },
    ],
  })
  const failSub = formatTaskStepSubtitle(failedTask, capsuleStage(failedTask))
  assert.deepEqual(failSub, { text: '失败 · 步骤 2/2：跑单测', tone: 'failed', glyph: '✕' })
})

test('buildTimelineSegments hoists each run plan above its WorkLog without splitting consecutive tool calls', () => {
  const rows: TimelineRow[] = [
    makeInputRow('in-1', 1000, '帮我查一下'),
    // Tool 1 starts BEFORE the plan item timestamp, tool 2 arrives AFTER — plan must hoist cleanly above the combined WorkLog!
    makeItemRow({ id: 'it-t1', run_id: 'r1', kind: 'tool', name: 'read_file', ts: 1010 }),
    makeItemRow({
      id: 'it-p1',
      run_id: 'r1',
      kind: 'plan',
      name: 'plan',
      status: 'running',
      ts: 1020,
      body: {
        steps: [
          { title: '读文件', status: 'done' },
          { title: '分析变更', status: 'in_progress' },
        ],
      },
    }),
    makeItemRow({ id: 'it-t2', run_id: 'r1', kind: 'tool', name: 'kb_search', ts: 1030 }),
    makeItemRow({ id: 'it-a1', run_id: 'r1', kind: 'assistant', ts: 1040, body: { text: '已完成分析。' } }),
    // Run 2 with empty plan must produce zero plan segment
    makeInputRow('in-2', 2000, '下一句'),
    makeItemRow({ id: 'it-p2', run_id: 'r2', kind: 'plan', name: 'plan', ts: 2010, body: { steps: [] } }),
    makeItemRow({ id: 'it-a2', run_id: 'r2', kind: 'assistant', ts: 2020, body: { text: '收到。' } }),
  ]

  const segs = buildTimelineSegments(rows)
  assert.deepEqual(
    segs.map((s) => (s.kind === 'row' ? `${s.row.entity}:${s.row.id}` : s.kind === 'tools' ? `tools:${s.items.length}` : `plan:${s.steps.length}`)),
    ['input:in-1', 'plan:2', 'tools:2', 'item:it-a1', 'input:in-2', 'item:it-a2'],
  )
})

test('buildTimelineSegments leaves out the engine wake-up to the dispatching conversation (task_done), keeps my lines', () => {
  const wake: TimelineRow = {
    ...makeInputRow('in-w', 1500, '【后台任务完成】任务 t1（本机 · claude）已完成。\n请用简洁自然的人话向用户汇报'),
  }
  const wakeInput = { ...(wake.rec.data as Input), kind: 'task', source: 'task_done', owner: false, device_id: null }
  wake.rec = { seq: 1, data: wakeInput }
  const rows: TimelineRow[] = [
    makeInputRow('in-1', 1000, '帮我跑一下演示仓库的测试'),
    makeItemRow({ id: 'it-a1', run_id: 'r1', kind: 'assistant', ts: 1010, body: { text: '已经派出去了。' } }),
    wake,
    makeItemRow({ id: 'it-a2', run_id: 'r2', kind: 'assistant', ts: 1510, body: { text: '测试全过了。' } }),
  ]
  const segs = buildTimelineSegments(rows)
  assert.deepEqual(
    segs.map((s) => (s.kind === 'row' ? `${s.row.entity}:${s.row.id}` : s.kind)),
    ['input:in-1', 'item:it-a1', 'item:it-a2'],
  )
  assert.equal(isTaskWakeUp(wakeInput), true)
  // other task inputs (an answer or a CI wake-up going into a task's own lane) still show
  assert.equal(isTaskWakeUp({ kind: 'task', source: 'approval' }), false)
  assert.equal(isTaskWakeUp({ kind: 'user', source: 'client' }), false)
})

test('static guardrails: TaskStepsCard, TaskStatusCapsule, TaskInspector, ChatTimeline keep zero raw HTML & PD-02 hygiene', () => {
  const files = [
    ['task-steps.ts', path.join(webSrc, 'lib/task-steps.ts')],
    ['TaskStepsCard.tsx', path.join(webSrc, 'components/TaskStepsCard.tsx')],
    ['TaskStatusCapsule.tsx', path.join(webSrc, 'components/TaskStatusCapsule.tsx')],
    ['TaskInspector.tsx', path.join(webSrc, 'shell/inspector/TaskInspector.tsx')],
    ['ChatTimeline.tsx', path.join(webSrc, 'views/chat/ChatTimeline.tsx')],
  ] as const

  const srcByName = new Map(files.map(([name, file]) => [name, readFileSync(file, 'utf8')]))

  const stepsCard = srcByName.get('TaskStepsCard.tsx')!
  assert.ok(stepsCard.includes('data-testid={testId}'))
  assert.ok(stepsCard.includes('data-testid="task-steps-toggle"'))
  assert.ok(stepsCard.includes('data-testid="task-steps-list"'))
  assert.ok(stepsCard.includes('if (!summary) return null'), 'zero empty placeholder when no steps exist')
  assert.ok(stepsCard.includes('border-l border-[var(--border-strong)]/60'), 'inline variant aligns with #194 borderless WorkLog')

  const capsule = srcByName.get('TaskStatusCapsule.tsx')!
  assert.ok(capsule.includes('formatTaskStepSubtitle'))
  assert.ok(capsule.includes('data-testid={`task-capsule-steps-${task.id}`}'))

  const inspector = srcByName.get('TaskInspector.tsx')!
  assert.ok(inspector.includes('<TaskStepsCard'))
  assert.ok(inspector.includes('testId="task-inspector-steps"'))

  const timeline = srcByName.get('ChatTimeline.tsx')!
  assert.ok(timeline.includes('<TaskStepsCard'))
  assert.ok(timeline.includes('buildTimelineSegments'))

  for (const [name, src] of srcByName) {
    assert.equal(src.includes('\u4e3b\u4eba'), false, `${name} must not contain banned honorific`)
    assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${name} must not inject raw HTML`)
    assert.equal(/<iframe[\s>]/i.test(src), false, `${name} must not embed iframes`)
    assert.equal(/<a[\s>]/.test(src), false, `${name} must not render raw <a> links`)
  }
})
