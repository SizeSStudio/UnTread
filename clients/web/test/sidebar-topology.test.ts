// Unit & static guardrail tests for Issue #188 (PD-05 Cindy/Orca left-sidebar topology,
// 4-state micro status lights, compact relative time, and Inbox-Zero settle semantics).
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Approval, Run, Task, Thread } from '../../../protocol/api/entities.ts'
import {
  classifySidebarChannel,
  defaultSidebarThreadTitle,
  formatCompactRelativeTime,
  isCoreChannelThread,
  parseSettledTaskIds,
  partitionSidebarItems,
  serializeSettledTaskIds,
  statusLightLabel,
} from '../src/lib/sidebar-topology.ts'
import { partitionSidebarItems as reexportedPartition } from '../src/lib/matter-detail.ts'

const webSrc = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../src')

function makeThread(over: Partial<Thread> = {}): Thread {
  return {
    id: 'th-1',
    lane: 'console:t:th-1',
    kind: 'general',
    domain: 'work',
    title: '方案讨论',
    matter_id: null,
    task_id: null,
    status: 'open',
    pinned: false,
    created_at: 1000,
    last_item_at: 1000,
    mainline_id: null,
    ...over,
  }
}

function makeTask(over: Partial<Task> = {}): Task {
  return {
    id: 't1',
    origin_lane: 'console:main',
    goal: '补齐侧栏分区与单测',
    status: 'running',
    repo: 'demo-org/demo-repo',
    node: 'local',
    agent: 'codex',
    attempt: 1,
    turn: 1,
    quota_until: null,
    result: null,
    diff_blob: null,
    error: null,
    matter_id: null,
    started: null,
    ended: null,
    ts: 1_700_000_000_000,
    ...over,
  }
}

function makeRun(over: Partial<Run> = {}): Run {
  return {
    id: 'run-1',
    lane: 'console:main',
    role: 'main',
    tier: 'work',
    model: 'demo-model',
    status: 'done',
    stop_reason: null,
    error: null,
    task_id: null,
    device_id: null,
    started: 1_700_000_010_000,
    ended: 1_700_000_020_000,
    ...over,
  }
}

function makeApproval(over: Partial<Approval> = {}): Approval {
  return {
    id: 'ap-1',
    kind: 'glance',
    status: 'pending',
    origin_lane: 'console:main',
    run_id: null,
    task_id: null,
    requester: 'main',
    channel: null,
    target: null,
    as_identity: 'user',
    title: '确认执行动作',
    draft: null,
    draft_version: 1,
    request: null,
    request_blob: null,
    options: null,
    answer: null,
    context: null,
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
    ts: 1_700_000_030_000,
    ...over,
  }
}

test('partitionSidebarItems cleanly separates core entry, core channels, topics, archived, and deduplicated tasks with zero duplicates', () => {
  assert.equal(reexportedPartition, partitionSidebarItems, 'matter-detail.ts should re-export partitionSidebarItems')

  const threads: Thread[] = [
    makeThread({ id: 'th-main', lane: 'console:main', kind: 'general', domain: 'personal', title: null, last_item_at: 5000 }),
    makeThread({ id: 'th-fs-wb-old', lane: 'feishu:wb:ops', kind: 'feishu', title: null, last_item_at: 2000 }),
    makeThread({ id: 'th-fs-wb-pin', lane: 'feishu:wb:release', kind: 'feishu', title: '发布协作台', pinned: true, last_item_at: 1000 }),
    makeThread({ id: 'th-fs-dm', lane: 'feishu:dm:owner', kind: 'feishu', domain: 'personal', title: null, last_item_at: 3000 }),
    makeThread({ id: 'th-ext-pin', lane: 'wechat:dm:owner', kind: 'wechat', title: '微信核心通道', pinned: true, last_item_at: 1500 }),
    makeThread({ id: 'th-topic-1', lane: 'console:t:th-topic-1', kind: 'general', title: 'Q4 路线讨论', last_item_at: 4000 }),
    makeThread({ id: 'th-topic-pin', lane: 'console:t:th-topic-pin', kind: 'matter', matter_id: 7, title: '架构收口', pinned: true, last_item_at: 2500 }),
    makeThread({ id: 'th-topic-arch', lane: 'console:t:th-topic-arch', kind: 'general', title: '已完结调研', status: 'archived', last_item_at: 9000 }),
    // Task threads: one mirrors store.tasks['t-run'], one is an orphan task thread without store.tasks entry
    makeThread({ id: 'th-task-run', lane: 'task:t-run', kind: 'task', task_id: 't-run', title: null, last_item_at: 4500 }),
    makeThread({ id: 'th-task-orphan', lane: 'task:t-orphan', kind: 'task', task_id: 't-orphan', title: '历史后台整理', last_item_at: 1200 }),
    makeThread({ id: 'th-task-arch', lane: 'task:t-arch-only', kind: 'task', task_id: 't-arch-only', title: '已归置任务线程', status: 'archived', last_item_at: 1100 }),
  ]

  const tasks: Task[] = [
    makeTask({ id: 't-queued', goal: '排队扫描日志', status: 'queued', ts: 3000 }),
    makeTask({ id: 't-run', goal: '重构侧栏三区拓扑', status: 'running', ts: 4000, last_output_at: 6000 }),
    makeTask({ id: 't-wait', goal: '推送发布说明草稿', status: 'waiting', waiting_approval: 'ap-9', ts: 3500 }),
    makeTask({ id: 't-fail', goal: '跑端到端回归测试', status: 'failed', error: '超时', ts: 3800, ended: 4200 }),
    makeTask({ id: 't-done', goal: '生成周报摘要', status: 'done', ts: 2000, ended: 5500 }),
    makeTask({ id: 't-cancel', goal: '旧方案探索', status: 'cancelled', ts: 1000, ended: 1500 }),
  ]

  const res = partitionSidebarItems({ threads, tasks })

  // 1. Core entry
  assert.equal(res.mainThread?.thread.id, 'th-main')
  assert.equal(res.mainThread?.displayTitle, '主对话')
  assert.equal(res.mainThread?.channelKind, 'main')

  // Core channels (#293): only feishu:dm:owner, then pinned external entries; feishu:wb:* never lands here
  assert.deepEqual(
    res.coreChannels.map((c) => c.thread.id),
    ['th-fs-dm', 'th-ext-pin'],
  )
  assert.equal(res.coreChannels[0]!.displayTitle, '飞书私聊')

  // 2. Topics & Mainlines: general | matter plus feishu:wb:* topics (pinned first), excluding main, DM and task threads
  assert.deepEqual(
    res.topicThreads.map((t) => t.thread.id),
    ['th-topic-pin', 'th-fs-wb-pin', 'th-topic-1', 'th-fs-wb-old'],
  )
  assert.equal(res.topicThreads.find((t) => t.thread.id === 'th-fs-wb-old')!.displayTitle, '飞书工作台')
  assert.deepEqual(
    res.archivedThreads.map((t) => t.thread.id),
    ['th-topic-arch'],
  )

  // 3. Background Tasks: deduplicated across store.tasks and kind==='task' threads; ordered waiting_you > running > failed > queued
  assert.deepEqual(
    res.activeTasks.map((t) => t.id),
    ['t-wait', 't-run', 't-fail', 't-queued', 't-orphan'],
  )
  const mergedRun = res.activeTasks.find((t) => t.id === 't-run')!
  assert.equal(mergedRun.title, '重构侧栏三区拓扑')
  assert.equal(mergedRun.thread?.id, 'th-task-run')
  assert.equal(mergedRun.task?.id, 't-run')

  // Completed/cancelled/archived tasks auto-folded into completedTasks
  assert.deepEqual(
    res.completedTasks.map((t) => t.id),
    ['t-done', 't-cancel', 't-arch-only'],
  )

  // Strict zero-duplicate invariant across every single emitted thread & task id
  const emittedThreadIds = [
    ...(res.mainThread ? [res.mainThread.thread.id] : []),
    ...res.coreChannels.map((c) => c.thread.id),
    ...res.topicThreads.map((t) => t.thread.id),
    ...res.archivedThreads.map((t) => t.thread.id),
  ]
  assert.equal(new Set(emittedThreadIds).size, emittedThreadIds.length, 'no thread id may appear twice')
  for (const tid of ['th-task-run', 'th-task-orphan', 'th-task-arch']) {
    assert.equal(emittedThreadIds.includes(tid), false, `task thread ${tid} must never leak into chat sections`)
  }
  const emittedTaskIds = [...res.activeTasks.map((t) => t.id), ...res.completedTasks.map((t) => t.id)]
  assert.equal(new Set(emittedTaskIds).size, emittedTaskIds.length, 'no task id may appear twice')

  // Live header counts
  assert.deepEqual(res.counts, {
    waitingTasks: 1,
    runningTasks: 1,
    errorTasks: 1,
    unreadCompletedTasks: 0,
  })
})

test('4-state micro status lights compute waiting > running > error > unread > idle accurately for threads and tasks', () => {
  const threads: Thread[] = [
    makeThread({ id: 'th-main', lane: 'console:main', last_item_at: 5000 }),
    makeThread({ id: 'th-wait', lane: 'console:t:th-wait', title: '审批中', last_item_at: 5000 }),
    makeThread({ id: 'th-run', lane: 'console:t:th-run', title: '运行中', last_item_at: 5000 }),
    makeThread({ id: 'th-err', lane: 'console:t:th-err', title: '失败了', last_item_at: 5000 }),
    makeThread({ id: 'th-unread', lane: 'console:t:th-unread', title: '未读话题', last_item_at: 5000 }),
    makeThread({ id: 'th-read', lane: 'console:t:th-read', title: '已读话题', last_item_at: 5000 }),
    makeThread({ id: 'th-active', lane: 'console:t:th-active', title: '当前打开', last_item_at: 5000 }),
  ]
  const runs: Run[] = [
    // th-wait has both running run and pending approval -> waiting wins
    makeRun({ id: 'r-wait', lane: 'console:t:th-wait', status: 'running', started: 4000, ended: null }),
    // th-run had an old failure then a live running run -> running wins
    makeRun({ id: 'r-run-old', lane: 'console:t:th-run', status: 'failed', started: 1000, ended: 2000 }),
    makeRun({ id: 'r-run-now', lane: 'console:t:th-run', status: 'running', started: 4500, ended: null }),
    // th-err latest run failed
    makeRun({ id: 'r-err', lane: 'console:t:th-err', status: 'failed', error: '模型连接超时', started: 3000, ended: 4000 }),
    // th-read latest run succeeded
    makeRun({ id: 'r-ok', lane: 'console:t:th-read', status: 'done', started: 3000, ended: 4000 }),
  ]
  const pendingApprovals: Approval[] = [
    makeApproval({ id: 'ap-thread', origin_lane: 'console:t:th-wait', status: 'pending' }),
    makeApproval({ id: 'ap-task', origin_lane: 'task:t-ap', task_id: 't-ap', status: 'pending' }),
  ]
  const tasks: Task[] = [
    makeTask({ id: 't-ap', goal: '任务审批中', status: 'running', waiting_approval: null, ts: 4000 }),
    makeTask({ id: 't-run', goal: '后台跑单测', status: 'running', ts: 4000 }),
    makeTask({ id: 't-fail', goal: '构建失败', status: 'failed', ts: 4000, ended: 4500 }),
    makeTask({ id: 't-done-unread', goal: '刚完成的调研', status: 'done', ts: 3000, ended: 6000 }),
    makeTask({ id: 't-done-read', goal: '已看的调研', status: 'done', ts: 3000, ended: 4000 }),
  ]
  const readMap = new Map<string, number>([
    ['thread:th-main', 5000],
    ['thread:th-unread', 1000],
    ['thread:th-read', 5000],
    ['thread:th-active', 1000],
    ['task:t-done-unread', 2000],
    ['task:t-done-read', 5000],
  ])

  const res = partitionSidebarItems({
    threads,
    tasks,
    runs,
    pendingApprovals,
    readMap,
    activeThreadId: 'th-active',
  })

  const topicLight = (id: string) => res.topicThreads.find((t) => t.thread.id === id)?.statusLight
  assert.equal(res.mainThread?.statusLight, 'idle')
  assert.equal(topicLight('th-wait'), 'waiting')
  assert.equal(topicLight('th-run'), 'running')
  assert.equal(topicLight('th-err'), 'error')
  assert.equal(topicLight('th-unread'), 'unread')
  assert.equal(topicLight('th-read'), 'idle')
  assert.equal(topicLight('th-active'), 'idle', 'currently selected thread must not show unread light')

  const taskLight = (id: string) =>
    [...res.activeTasks, ...res.completedTasks].find((t) => t.id === id)?.statusLight
  assert.equal(taskLight('t-ap'), 'waiting', 'pending approval escalates running task to waiting amber')
  assert.equal(taskLight('t-run'), 'running')
  assert.equal(taskLight('t-fail'), 'error')
  assert.equal(taskLight('t-done-unread'), 'unread')
  assert.equal(taskLight('t-done-read'), 'idle')
  assert.equal(res.counts.unreadCompletedTasks, 1)

  assert.equal(statusLightLabel('running'), '运行中')
  assert.equal(statusLightLabel('waiting'), '等你点头')
  assert.equal(statusLightLabel('error'), '执行出错')
  assert.equal(statusLightLabel('unread'), '有未读消息')
  assert.equal(statusLightLabel('idle'), null)
})

test('settling a failed or unread done task moves/quiets it smoothly and search filters topics + tasks while keeping core anchored', () => {
  const threads: Thread[] = [
    makeThread({ id: 'th-main', lane: 'console:main', last_item_at: 5000 }),
    makeThread({ id: 'th-fs', lane: 'feishu:dm:owner', kind: 'feishu', last_item_at: 4000 }),
    makeThread({ id: 'th-a', lane: 'console:t:th-a', title: '数据库迁移', last_item_at: 3000 }),
    makeThread({ id: 'th-b', lane: 'console:t:th-b', title: '周末露营', last_item_at: 2000 }),
  ]
  const tasks: Task[] = [
    makeTask({ id: 't-fail', goal: '数据库索引检查', status: 'failed', ts: 3000, ended: 3500 }),
    makeTask({ id: 't-done', goal: '数据库备份脚本', status: 'done', ts: 2000, ended: 4000 }),
    makeTask({ id: 't-other', goal: '整理发票', status: 'running', ts: 2500 }),
  ]
  const readMap = new Map<string, number>([['task:t-done', 1000]])

  // Before settle: t-fail is active error; t-done is completed unread
  const before = partitionSidebarItems({ threads, tasks, readMap, query: '数据库' })
  assert.equal(before.mainThread?.thread.id, 'th-main', 'core main stays anchored during filter')
  assert.equal(before.coreChannels.length, 1, 'core channels stay anchored during filter')
  assert.deepEqual(before.topicThreads.map((t) => t.thread.id), ['th-a'])
  assert.deepEqual(before.activeTasks.map((t) => t.id), ['t-fail'])
  assert.deepEqual(before.completedTasks.map((t) => t.id), ['t-done'])
  assert.equal(before.completedTasks[0]!.unread, true)

  // After settle: t-fail moves smoothly into completedTasks with idle light; t-done clears unread
  const after = partitionSidebarItems({
    threads,
    tasks,
    readMap,
    settledTaskIds: new Set(['t-fail', 't-done']),
    query: '数据库',
  })
  assert.deepEqual(after.activeTasks.map((t) => t.id), [])
  assert.deepEqual(after.completedTasks.map((t) => t.id), ['t-done', 't-fail'])
  assert.equal(after.completedTasks.every((t) => t.statusLight === 'idle' && !t.unread), true)
})

test('#293 core channels narrow to feishu:dm:owner + pinned external entries; feishu:wb:* topics move to topicThreads', () => {
  const dm = makeThread({ id: 'th-dm', lane: 'feishu:dm:owner', kind: 'feishu', title: null })
  const wb = makeThread({ id: 'th-wb', lane: 'feishu:wb:om_fake1', kind: 'feishu', title: '部署失败排查', matter_id: 3 })
  const wbPinned = makeThread({ id: 'th-wb-pin', lane: 'feishu:wb:om_fake2', kind: 'feishu', title: '发布协作', pinned: true })
  const group = makeThread({ id: 'th-group', lane: 'feishu:group:fake', kind: 'feishu', title: '群聊镜像' })
  const extPinned = makeThread({ id: 'th-ext-pin', lane: 'wechat:dm:owner', kind: 'wechat', title: '微信', pinned: true })
  const extLoose = makeThread({ id: 'th-ext', lane: 'mail:inbox', kind: 'mail', title: '邮件入口' })
  const topicPinned = makeThread({ id: 'th-topic-pin', lane: 'console:t:th-topic-pin', title: '置顶话题', pinned: true })

  assert.equal(isCoreChannelThread(dm), true)
  assert.equal(isCoreChannelThread(extPinned), true)
  for (const t of [wb, wbPinned, group, extLoose, topicPinned]) {
    assert.equal(isCoreChannelThread(t), false, `${t.lane} must not be a core channel`)
  }

  const threads = [dm, wb, wbPinned, group, extPinned, extLoose, topicPinned]
  const res = partitionSidebarItems({ threads })
  assert.deepEqual(res.coreChannels.map((c) => c.thread.id), ['th-dm', 'th-ext-pin'])
  const topicIds = res.topicThreads.map((t) => t.thread.id)
  for (const id of ['th-wb', 'th-wb-pin', 'th-group', 'th-ext', 'th-topic-pin']) {
    assert.ok(topicIds.includes(id), `${id} must be listed under topics`)
  }
  assert.equal(res.topicThreads.find((t) => t.thread.id === 'th-wb')!.channelKind, 'feishu_wb')

  // feishu:wb topics now follow topic search; core channels stay anchored regardless of query
  const filtered = partitionSidebarItems({ threads, query: '部署' })
  assert.deepEqual(filtered.topicThreads.map((t) => t.thread.id), ['th-wb'])
  assert.deepEqual(filtered.coreChannels.map((c) => c.thread.id), ['th-dm', 'th-ext-pin'])
  const byLane = partitionSidebarItems({ threads, query: 'om_fake2' })
  assert.deepEqual(byLane.topicThreads.map((t) => t.thread.id), ['th-wb-pin'])
})

test('formatCompactRelativeTime, channel classification, and settled task storage helpers handle all edge cases', () => {
  const now = 1_750_000_000_000
  assert.equal(formatCompactRelativeTime(null, now), '')
  assert.equal(formatCompactRelativeTime(0, now), '')
  assert.equal(formatCompactRelativeTime(now + 5_000, now), '刚刚')
  assert.equal(formatCompactRelativeTime(now - 30_000, now), '刚刚')
  assert.equal(formatCompactRelativeTime(now - 2 * 60_000, now), '2m')
  assert.equal(formatCompactRelativeTime(now - 60 * 60_000, now), '1h')
  assert.equal(formatCompactRelativeTime(now - 3 * 86_400_000, now), '3d')
  assert.equal(formatCompactRelativeTime(now - 14 * 86_400_000, now), '2w')
  assert.equal(formatCompactRelativeTime(now - 90 * 86_400_000, now), '3mo')
  assert.equal(formatCompactRelativeTime(now - 400 * 86_400_000, now), '1y')

  assert.equal(classifySidebarChannel(makeThread({ lane: 'console:main' })), 'main')
  assert.equal(classifySidebarChannel(makeThread({ lane: 'feishu:dm:owner', kind: 'feishu' })), 'feishu_dm')
  assert.equal(classifySidebarChannel(makeThread({ lane: 'feishu:wb:abc', kind: 'feishu' })), 'feishu_wb')
  assert.equal(classifySidebarChannel(makeThread({ lane: 'feishu:group:1', kind: 'feishu' })), 'feishu')
  assert.equal(defaultSidebarThreadTitle(makeThread({ lane: 'feishu:dm:owner', kind: 'feishu', title: null })), '飞书私聊')
  assert.equal(defaultSidebarThreadTitle(makeThread({ lane: 'feishu:wb:abc', kind: 'feishu', title: null })), '飞书工作台')

  // Storage serialization deduplicates, ignores corrupt input, and caps at 200
  assert.deepEqual(parseSettledTaskIds('not-json'), [])
  assert.deepEqual(parseSettledTaskIds('{"bad":true}'), [])
  const raw = serializeSettledTaskIds(['t1', 't2', 't1', 't3'])
  assert.deepEqual(parseSettledTaskIds(raw), ['t1', 't2', 't3'])
  const many = Array.from({ length: 250 }, (_, i) => `t-${i}`)
  const capped = parseSettledTaskIds(serializeSettledTaskIds(many))
  assert.equal(capped.length, 200)
  assert.equal(capped[0], 't-50')
  assert.equal(capped[199], 't-249')
})

test('static guardrails: Issue #188 sidebar sections, 4-tab nav, Settle semantics (no trash icon), #187 vocabulary, and zero banned terms', () => {
  const sidebarSrc = readFileSync(path.join(webSrc, 'shell/workbench/WorkbenchSidebar.tsx'), 'utf8')
  const shellSrc = readFileSync(path.join(webSrc, 'shell/WorkbenchShell.tsx'), 'utf8')
  const topologySrc = readFileSync(path.join(webSrc, 'lib/sidebar-topology.ts'), 'utf8')

  // 1. Primary 4-tab nav stays strictly 对话 · 办事 · 回看 · 自己
  const navBlock = sidebarSrc.match(/const NAV_ITEMS[^=]*=\s*\[([\s\S]*?)\]/)?.[1] ?? ''
  const navIds = [...navBlock.matchAll(/id:\s*'([^']+)'/g)].map((m) => m[1])
  assert.deepEqual(navIds, ['chat', 'work', 'reflect', 'self'])

  // 2. All 3 semantic sections + new & legacy data-testids present
  for (const tid of [
    'data-testid="sidebar-core-section"',
    'data-testid="sidebar-core-channels"',
    'data-testid="sidebar-topics-section"',
    'data-testid="sidebar-tasks-section"',
    'data-testid="sidebar-tasks-toggle"',
    'data-testid={`sidebar-task-row-${item.id}`}',
    'data-testid={`thread-row-${t.id}`}',
    'data-testid={`thread-time-${t.id}`}',
    'data-testid={`task-time-${item.id}`}',
    'data-testid={`settle-task-${item.id}`}',
    'data-testid="toggle-completed-tasks"',
    'data-testid="toggle-group-by-matter"',
    'data-testid="toggle-archived-threads"',
    'data-testid="sidebar-service-card"',
  ]) {
    assert.ok(sidebarSrc.includes(tid), `WorkbenchSidebar must include ${tid}`)
  }
  assert.ok(sidebarSrc.includes('thread-unread-${t.id}'), 'WorkbenchSidebar must preserve thread-unread-* testid')
  assert.ok(sidebarSrc.includes('archive-thread-${t.id}'), 'WorkbenchSidebar must preserve archive-thread-* testid')
  assert.ok(sidebarSrc.includes('unarchive-thread-${t.id}'), 'WorkbenchSidebar must preserve unarchive-thread-* testid')

  // 3. Settle (✓ 归置) replaces trash icon in sidebar
  assert.equal(/['"]trash['"]/.test(sidebarSrc), false, 'WorkbenchSidebar must use ✓ 归置 instead of trash icon')
  assert.ok(sidebarSrc.includes('归置'), 'WorkbenchSidebar must expose 归置 (Settle) semantics')

  // 4. Reuses #187 local-only vocabulary helpers & passes selection/onSelect from WorkbenchShell
  assert.ok(sidebarSrc.includes('isLocalOnlyNodes'))
  assert.ok(sidebarSrc.includes('displayExecutorHost'))
  assert.ok(shellSrc.includes('selection={selection}'))
  assert.ok(shellSrc.includes('onSelect={onSelect}'))

  // 5. Security & PD-02 tone red lines across all touched files
  for (const [name, src] of [
    ['WorkbenchSidebar.tsx', sidebarSrc],
    ['WorkbenchShell.tsx', shellSrc],
    ['sidebar-topology.ts', topologySrc],
  ] as const) {
    assert.equal(src.includes('\u4e3b\u4eba'), false, `${name} must not contain banned honorific`)
    assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${name} must not inject raw HTML`)
    assert.equal(/<iframe[\s>]/i.test(src), false, `${name} must not embed iframes`)
    assert.equal(/<a[\s>]/.test(src), false, `${name} must not render raw <a> links`)
  }
})
