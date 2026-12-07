// Unit & static guardrail tests for Issue #126 (US-22: lightweight chat dispatch & task/Issue status capsules).
import assert from 'node:assert/strict'
import { existsSync, readdirSync, readFileSync } from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Task, TaskPr } from '../../../protocol/api/entities.ts'
import {
  TASK_SLASH_PROMPT_PREFIX,
  capsuleStage,
  displayExecutorHost,
  extractTaskLinks,
  formatCiBadge,
  formatTaskDuration,
  formatTaskSlashPrompt,
  isLocalOnlyNodes,
  parseTaskSlashInput,
  safeHttpUrl,
  shortRepoName,
} from '../src/lib/task-capsule.ts'

const webSrc = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../src')

function makeTask(over: Partial<Task> = {}): Task {
  return {
    id: 'tk-demo-1',
    origin_lane: 'console:t:th-demo',
    goal: '修复时间线分页游标并补齐单测',
    status: 'queued',
    repo: 'demo-org/demo-repo',
    node: 'local',
    agent: 'codex',
    attempt: 1,
    turn: 1,
    quota_until: null,
    result: null,
    diff_blob: null,
    error: null,
    matter_id: 7,
    started: null,
    ended: null,
    ts: 1_700_000_000_000,
    ...over,
  }
}

function makePr(over: Partial<TaskPr> = {}): TaskPr {
  return {
    id: 'pr-1',
    task_id: 'tk-demo-1',
    node: 'local',
    url: 'https://github.com/demo-org/demo-repo/pull/128',
    repo: 'demo-org/demo-repo',
    number: 128,
    branch: 'ut/issue-126',
    state: 'open',
    ci: 'green',
    head_sha: 'abc1234',
    red_streak: 0,
    checked_at: 1_700_000_050_000,
    opened_at: 1_700_000_010_000,
    closed_at: null,
    ...over,
  }
}

test('capsuleStage maps all task lifecycle states into 5 clean stages', () => {
  // queued variants
  const q1 = capsuleStage(makeTask({ status: 'queued' }))
  assert.equal(q1.stage, 'queued')
  assert.equal(q1.label, '排队')
  assert.equal(q1.pulse, false)

  const q2 = capsuleStage(makeTask({ status: 'waiting_node', node: 'mac-mini' }), '工作室 Mac')
  assert.equal(q2.stage, 'queued')
  assert.equal(q2.label, '等节点')
  assert.match(q2.detail ?? '', /工作室 Mac/)

  const q3 = capsuleStage(makeTask({ status: 'queued', quota_until: 1_700_000_999_000 }))
  assert.equal(q3.stage, 'queued')
  assert.equal(q3.label, '等额度')

  // running
  const run = capsuleStage(makeTask({ status: 'running' }))
  assert.equal(run.stage, 'running')
  assert.equal(run.label, '运行中')
  assert.equal(run.pulse, true)

  const wait = capsuleStage(makeTask({ status: 'waiting' }))
  assert.equal(wait.stage, 'running')
  assert.equal(wait.label, '运行中')

  // waiting_you takes precedence over running/waiting
  const appr = capsuleStage(makeTask({ status: 'waiting', waiting_approval: 'ap-42' }))
  assert.equal(appr.stage, 'waiting_you')
  assert.equal(appr.label, '等你点头')

  const needsYou = capsuleStage(makeTask({ status: 'running', needs_you: true }))
  assert.equal(needsYou.stage, 'waiting_you')
  assert.equal(needsYou.label, '等你点头')

  const interrupted = capsuleStage(makeTask({ status: 'interrupted' }))
  assert.equal(interrupted.stage, 'waiting_you')
  assert.equal(interrupted.label, '等你点头')

  // done / cancelled / failed
  const done = capsuleStage(makeTask({ status: 'done' }))
  assert.equal(done.stage, 'done')
  assert.equal(done.label, '已完成')

  const cancelled = capsuleStage(makeTask({ status: 'cancelled' }))
  assert.equal(cancelled.stage, 'done')
  assert.equal(cancelled.label, '已取消')

  const failed = capsuleStage(makeTask({ status: 'failed', error: '测试构建失败' }))
  assert.equal(failed.stage, 'failed')
  assert.equal(failed.label, '失败')
  assert.equal(failed.detail, '测试构建失败')
})

test('formatTaskDuration formats seconds, minutes, hours and handles unstarted tasks', () => {
  const base = 1_700_000_000_000

  // Not started yet -> null
  assert.equal(formatTaskDuration(makeTask({ status: 'queued', started: null }), base + 5000), null)

  // Finished without ended timestamp -> null
  assert.equal(formatTaskDuration(makeTask({ status: 'done', started: base, ended: null }), base + 5000), null)

  // Running: uses nowMs - started
  assert.equal(formatTaskDuration(makeTask({ status: 'running', started: base }), base + 18_400), '18s')
  assert.equal(formatTaskDuration(makeTask({ status: 'running', started: base }), base + (2 * 60 + 15) * 1000), '2m 15s')
  assert.equal(formatTaskDuration(makeTask({ status: 'running', started: base }), base + (64 * 60 + 10) * 1000), '1h 04m')

  // Finished: uses ended - started regardless of nowMs
  assert.equal(
    formatTaskDuration(makeTask({ status: 'done', started: base, ended: base + 135_000 }), base + 999_000),
    '2m 15s',
  )

  // Negative clock skew clamps cleanly to 0s
  assert.equal(formatTaskDuration(makeTask({ status: 'running', started: base + 5000 }), base), '0s')
})

test('extractTaskLinks deduplicates structured PRs, result/goal links, and blocks unsafe schemes', () => {
  assert.equal(safeHttpUrl('https://github.com/demo-org/demo-repo/pull/128'), 'https://github.com/demo-org/demo-repo/pull/128')
  assert.equal(safeHttpUrl('javascript:alert(1)'), null)
  assert.equal(safeHttpUrl('JAVASCRIPT:void(0)'), null)
  assert.equal(safeHttpUrl('data:text/html,<script>alert(1)</script>'), null)
  assert.equal(safeHttpUrl('file:///etc/passwd'), null)
  assert.equal(safeHttpUrl('mailto:ut@localhost'), null)

  const links = extractTaskLinks(
    makeTask({
      goal: '处理 https://github.com/demo-org/demo-repo/issues/126 与恶意链接 javascript:alert(1)',
      prs: [
        makePr({ url: 'https://github.com/demo-org/demo-repo/pull/128', number: 128, ci: 'green', state: 'open' }),
        // Malicious protocol inside prs must still be rejected
        makePr({ id: 'pr-bad', url: 'javascript:alert(document.cookie)', number: 999, ci: 'red' }),
      ],
      result: {
        summary: '已提交 PR https://github.com/demo-org/demo-repo/pull/128/ 并关联 https://github.com/demo-org/demo-repo/issues/126',
        pr_url: 'https://github.com/demo-org/demo-repo/pull/129',
        issue_url: 'javascript:evil()',
        extra: '参考 https://github.com/demo-org/demo-repo/issues/130。',
      },
    }),
  )

  assert.deepEqual(
    links.map((l) => ({ kind: l.kind, label: l.label, url: l.url, ci: l.ci })),
    [
      {
        kind: 'pr',
        label: 'PR #128',
        url: 'https://github.com/demo-org/demo-repo/pull/128',
        ci: 'green',
      },
      {
        kind: 'pr',
        label: 'PR #129',
        url: 'https://github.com/demo-org/demo-repo/pull/129',
        ci: null,
      },
      {
        kind: 'issue',
        label: 'Issue #126',
        url: 'https://github.com/demo-org/demo-repo/issues/126',
        ci: null,
      },
      {
        kind: 'issue',
        label: 'Issue #130',
        url: 'https://github.com/demo-org/demo-repo/issues/130',
        ci: null,
      },
    ],
  )

  assert.deepEqual(formatCiBadge('green'), { text: 'CI:绿', tone: 'ok' })
  assert.deepEqual(formatCiBadge('red'), { text: 'CI:红', tone: 'danger' })
  assert.deepEqual(formatCiBadge('pending'), { text: 'CI:跑', tone: 'warn' })
  assert.equal(formatCiBadge(null), null)

  assert.equal(shortRepoName('/home/demo/work/demo-repo/'), 'demo-repo')
  assert.equal(shortRepoName('demo-org/demo-repo'), 'demo-org/demo-repo')
  assert.equal(shortRepoName(''), null)
})

test('parseTaskSlashInput and formatTaskSlashPrompt turn /task into natural-language main-agent handoff (#187)', () => {
  assert.deepEqual(parseTaskSlashInput('/task'), { matched: true, goal: '' })
  assert.deepEqual(parseTaskSlashInput('  /task   '), { matched: true, goal: '' })
  assert.deepEqual(parseTaskSlashInput('/task 修复时间线分页游标'), { matched: true, goal: '修复时间线分页游标' })
  assert.deepEqual(parseTaskSlashInput('/TASK 补齐单测\n并验证构建'), { matched: true, goal: '补齐单测\n并验证构建' })
  assert.deepEqual(parseTaskSlashInput('/tasks list'), { matched: false })
  assert.deepEqual(parseTaskSlashInput('/new'), { matched: false })
  assert.deepEqual(parseTaskSlashInput('请帮我看看 /task 命令怎么用'), { matched: false })

  assert.equal(formatTaskSlashPrompt(''), TASK_SLASH_PROMPT_PREFIX)
  assert.equal(formatTaskSlashPrompt('   '), TASK_SLASH_PROMPT_PREFIX)
  assert.equal(formatTaskSlashPrompt('修复时间线分页游标'), `${TASK_SLASH_PROMPT_PREFIX}修复时间线分页游标`)
})

test('isLocalOnlyNodes and displayExecutorHost weaken infra jargon when only local node is online (#187)', () => {
  assert.equal(isLocalOnlyNodes([{ id: 'local', status: 'online' }]), true)
  assert.equal(
    isLocalOnlyNodes([
      { id: 'local', status: 'online' },
      { id: 'mac-office', status: 'offline' },
    ]),
    true,
  )
  assert.equal(
    isLocalOnlyNodes([
      { id: 'local', status: 'online' },
      { id: 'mac-office', status: 'online' },
    ]),
    false,
  )
  assert.equal(isLocalOnlyNodes([{ id: 'mac-office', status: 'online' }]), false)
  assert.equal(isLocalOnlyNodes([{ id: 'local', status: 'offline' }]), false)
  assert.equal(isLocalOnlyNodes([]), false)

  assert.equal(displayExecutorHost('local', 'local', true), '本机执行器')
  assert.equal(displayExecutorHost('local', 'Studio Mac', true), '本机执行器')
  assert.equal(displayExecutorHost('local', 'Studio Mac', false), 'Studio Mac')
  assert.equal(displayExecutorHost('local', 'local', false), '本机执行器')
  assert.equal(displayExecutorHost('mac-mini', '工作室 Mac', false), '工作室 Mac')
  assert.equal(displayExecutorHost(null, null, true), null)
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

test('static guardrails: PD-04/#187 composer simplification, /task natural-language handoff, inline capsules, TasksTab dispatch, LinkGate, and zero regressions', () => {
  const files: readonly (readonly [string, string, string?])[] = [
    ['task-capsule.ts', path.join(webSrc, 'lib/task-capsule.ts')],
    ['TaskStatusCapsule.tsx', path.join(webSrc, 'components/TaskStatusCapsule.tsx')],
    ['CompactDispatchBar.tsx', path.join(webSrc, 'components/CompactDispatchBar.tsx')],
    ['SlashPopover.tsx', path.join(webSrc, 'components/chat/SlashPopover.tsx')],
    ['ChatView.tsx', path.join(webSrc, 'views/ChatView.tsx'), path.join(webSrc, 'views/chat')],
    ['WorkView.tsx', path.join(webSrc, 'views/WorkView.tsx'), path.join(webSrc, 'views/work')],
    ['WorkbenchShell.tsx', path.join(webSrc, 'shell/WorkbenchShell.tsx'), path.join(webSrc, 'shell/workbench')],
  ]

  const sources = new Map<string, string>(files.map(([name, file, subdir]) => [name, readTree(file, subdir)]))

  // 1. SlashPopover keeps /task under 会话控制 with natural-language handoff description
  const slashSrc = sources.get('SlashPopover.tsx')!
  assert.match(slashSrc, /name:\s*'task'[\s\S]*?label:\s*'\/task'[\s\S]*?group:\s*'会话控制'/)
  assert.ok(slashSrc.includes('data-testid={`slash-cmd-${cmd.name}`}'))
  assert.equal(slashSrc.includes('在线节点'), false, '/task slash hint should guide natural-language handoff, not raw node dispatch')

  // 2. ChatView removes dual-input dispatch bar, keeps /task natural-language prompt & inline TaskStatusCapsule (including parallel batch)
  const chatSrc = sources.get('ChatView.tsx')!
  assert.equal(chatSrc.includes('data-testid="composer-dispatch-toggle"'), false, 'ChatComposer must not render 派给节点 toggle')
  assert.equal(chatSrc.includes('<CompactDispatchBar'), false, 'ChatComposer must not mount CompactDispatchBar dual-input form')
  assert.equal(chatSrc.includes('派给节点'), false, 'ChatView must not expose 派给节点 button copy')
  assert.ok(chatSrc.includes('<TaskStatusCapsule'))
  assert.ok(chatSrc.includes('data-testid="chat-task-batch"'))
  assert.ok(chatSrc.includes('parseTaskSlashInput'))
  assert.ok(chatSrc.includes('formatTaskSlashPrompt'))
  assert.ok(chatSrc.includes("case 'task':"))
  assert.equal(chatSrc.includes('function InlineTaskCard'), false, 'InlineTaskCard must be replaced by TaskStatusCapsule')
  // Preserve #125 approval dock and delivery failed notice intact
  assert.ok(chatSrc.includes('data-testid="chat-pending-approval-dock"'))
  assert.ok(chatSrc.includes("it.name === 'approval_delivery_failed'"))

  // 3. WorkView › TasksTab retains manual CompactDispatchBar + TaskStatusCapsule and softens local-only jargon
  const workSrc = sources.get('WorkView.tsx')!
  const dispatchSrc = sources.get('CompactDispatchBar.tsx')!
  assert.ok(workSrc.includes('<CompactDispatchBar'))
  assert.ok(workSrc.includes('data-testid="tasks-dispatch-toggle"'))
  assert.ok(workSrc.includes('<TaskStatusCapsule'))
  assert.ok(workSrc.includes('isLocalOnlyNodes'))
  assert.ok(workSrc.includes('后台任务'))
  assert.ok(dispatchSrc.includes('isLocalOnlyNodes'))
  assert.ok(dispatchSrc.includes('后台任务 · 本机执行器'))
  assert.ok(workSrc.includes('<MatterDetailView'))
  assert.ok(workSrc.includes('<ApprovalCard'))
  assert.equal(workSrc.includes('data-testid="dispatch-agent-select"'), false, 'Legacy duplicate dispatch form must be removed')

  // 4. TaskStatusCapsule Carbon §5.2 testids + LinkGate + light coding UI enforcement
  const capsuleSrc = sources.get('TaskStatusCapsule.tsx')!
  for (const tid of [
    'data-testid={`task-capsule-${task.id}`}',
    'data-testid={`task-capsule-stage-${task.id}`}',
    'data-testid={`task-capsule-diffstat-${task.id}`}',
    'data-testid={`task-capsule-inspect-${task.id}`}',
    '`task-capsule-${link.kind}-${task.id}`',
  ]) {
    assert.ok(capsuleSrc.includes(tid), `TaskStatusCapsule must include ${tid}`)
  }
  assert.ok(capsuleSrc.includes('useLinkGate()'), 'TaskStatusCapsule must route external links through LinkGate')
  assert.ok(capsuleSrc.includes('classifyLink(link.url)'), 'TaskStatusCapsule must classify every external link')
  assert.equal(/DiffView|splitDiff|pullBlob|monaco|codemirror/i.test(capsuleSrc), false, 'TaskStatusCapsule must never embed full diff or code editor')
  assert.equal(/diffStat\.files\.map\s*\(/.test(capsuleSrc), false, 'TaskStatusCapsule must not render a file tree list inside the capsule')
  assert.equal(/window\.open\s*\(/.test(capsuleSrc), false, 'TaskStatusCapsule must never call window.open directly')

  // 5. Strict 5-tab nav invariant (Wave 4 promoted 知识 ⌘5)
  const shellSrc = sources.get('WorkbenchShell.tsx')!
  const navBlock = shellSrc.match(/const NAV_ITEMS[^=]*=\s*\[([\s\S]*?)\]/)?.[1] ?? ''
  const navIds = [...navBlock.matchAll(/id:\s*'([^']+)'/g)].map((m) => m[1])
  assert.deepEqual(navIds, ['chat', 'work', 'reflect', 'self', 'kb'])

  // 6. Security & tone guardrails across all #126/#187 files
  for (const name of ['task-capsule.ts', 'TaskStatusCapsule.tsx', 'CompactDispatchBar.tsx', 'SlashPopover.tsx', 'ChatView.tsx', 'WorkView.tsx'] as const) {
    const src = sources.get(name)!
    assert.equal(src.includes('\u4e3b\u4eba'), false, `${name} must not contain banned honorific`)
    assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${name} must not inject raw HTML`)
    assert.equal(/<iframe[\s>]/i.test(src), false, `${name} must not embed iframes`)
    assert.equal(/<a[\s>]/.test(src), false, `${name} must not render raw <a> links`)
  }
})
