// Unit & static regression tests for Issue #309 (PD-08 M3):
// Android isomorphic Project -> Thread/Agent slide-over drawer & multi-thread chat canvas.
// Fictional data only.
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Approval, Node, Project, Run, Task, Thread } from '../../../protocol/api/entities.ts'
import type { Read } from '../../../protocol/api/push.ts'
import {
  buildExecutorChoices,
  buildProjectTree,
  clipLabel,
  defaultExecutorKeyForProject,
  eligibleProjectsForThread,
  formatAgentLabel,
  formatExecutorLabel,
  formatHeaderDisplay,
  formatShortTime,
  MAIN_LANE,
  taskIdOfThread,
} from '../src/ui/projectTree.ts'

const APP_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const readApp = (rel: string) => fs.readFileSync(path.join(APP_ROOT, rel), 'utf8')

const NOW = 1_765_100_000_000

function mkProject(id: string, over: Partial<Project> = {}): Project {
  return {
    id,
    name: `项目 ${id}`,
    domain: 'work',
    workspace_path: null,
    node_id: null,
    default_executor: null,
    feishu_chat_ids: [],
    sort_order: 10,
    status: 'active',
    created_at: NOW - 100_000,
    updated_at: NOW - 50_000,
    ...over,
  }
}

function mkThread(id: string, over: Partial<Thread> = {}): Thread {
  return {
    id,
    lane: `console:t:${id}`,
    kind: 'general',
    domain: 'work',
    title: `线程 ${id}`,
    matter_id: null,
    task_id: null,
    status: 'open',
    pinned: false,
    created_at: NOW - 24 * 3_600_000,
    last_item_at: NOW - 30_000,
    project_id: null,
    ...over,
  }
}

function mkTask(id: string, over: Partial<Task> = {}): Task {
  return {
    id,
    origin_lane: MAIN_LANE,
    goal: `任务目标 ${id}`,
    status: 'running',
    repo: null,
    node: 'mac-node',
    agent: 'claude',
    attempt: 1,
    turn: 1,
    quota_until: null,
    result: null,
    diff_blob: null,
    error: null,
    matter_id: null,
    started: NOW - 120_000,
    ended: null,
    ts: NOW - 120_000,
    last_output_at: NOW - 10_000,
    project_id: null,
    ...over,
  }
}

function mkRun(id: string, lane: string, status = 'running'): Run {
  return {
    id,
    lane,
    role: 'main',
    tier: 'work',
    model: 'fake-model',
    status,
    stop_reason: null,
    error: null,
    task_id: null,
    device_id: 'dev_test',
    started: NOW - 5_000,
    ended: status === 'running' ? null : NOW - 1_000,
  }
}

function mkApproval(id: string, over: Partial<Approval> = {}): Approval {
  return {
    id,
    kind: 'send',
    status: 'pending',
    origin_lane: 'console:t:th_wait',
    run_id: null,
    task_id: null,
    requester: 'main',
    channel: 'feishu',
    target: { chat_id: 'oc_fake' },
    as_identity: 'user',
    title: '虚构审批',
    draft: '好的，确认。',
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
    ts: NOW - 15_000,
    ...over,
  }
}

function mkNode(id: string, over: Partial<Node> = {}): Node {
  return {
    id,
    name: `节点 ${id}`,
    platform: 'darwin',
    os: 'macOS',
    version: '0.28.0',
    sha: 'abc1234',
    target_sha: 'abc1234',
    status: 'online',
    status_at: NOW - 1_000,
    agents: [{ kind: 'claude', version: '1.0' }],
    caps: {},
    quotas: {},
    max_parallel: 3,
    upgrade_failed: null,
    running: 0,
    cleanable: 0,
    ...over,
  }
}

// ── 1. Project tree grouping, sort_order, dedupe & status lights ─────────────────────────────────────────────

test('309-1: buildProjectTree sorts active projects by sort_order, mixes discussion + task threads, and deduplicates console:main from ungrouped', () => {
  const pClient = mkProject('prj_client', { name: '客户端迭代', sort_order: 1 })
  const pLife = mkProject('prj_life', { name: '个人生活', domain: 'personal', sort_order: 2 })
  const pArchived = mkProject('prj_old', { name: '历史项目', status: 'archived', sort_order: 0 })

  const tMain = mkThread('th_main', { lane: MAIN_LANE, title: '主对话' })
  const tDiscussion = mkThread('th_disc', { title: '导航结构讨论', project_id: 'prj_client', last_item_at: NOW - 18 * 60_000 })
  const tTaskRunning = mkThread('th_task_run', {
    lane: 'task:t1',
    kind: 'task',
    task_id: 't1',
    title: '安卓抽屉实现',
    project_id: 'prj_client',
    last_item_at: NOW - 2 * 60_000,
  })
  const tTaskWaiting = mkThread('th_task_wait', {
    lane: 'task:t2',
    kind: 'task',
    task_id: 't2',
    title: '导航减法确认',
    project_id: null, // tests fallback inheritance from task.project_id
    last_item_at: NOW - 5 * 60_000,
  })
  const tLife = mkThread('th_life', {
    title: '本周作息回看',
    domain: 'personal',
    project_id: 'prj_life',
    last_item_at: NOW - 3 * 3_600_000,
  })
  const tFeishuUngrouped = mkThread('th_fs', {
    lane: 'feishu:wb:oc_fake_1',
    kind: 'feishu',
    title: '临时飞书沟通',
    project_id: null,
    last_item_at: NOW - 4 * 3_600_000,
  })
  const tOrphanArchivedProject = mkThread('th_orphan', {
    title: '原属已归档项目',
    project_id: 'prj_old',
    last_item_at: NOW - 5 * 3_600_000,
  })
  const tArchivedThread = mkThread('th_closed', {
    title: '已归档线程',
    status: 'archived',
    project_id: 'prj_client',
  })

  const tasks = [
    mkTask('t1', { status: 'running', agent: 'claude', project_id: 'prj_client', last_output_at: NOW - 2 * 60_000 }),
    mkTask('t2', { status: 'waiting', agent: 'agy', waiting_approval: 'ap_2', project_id: 'prj_client', last_output_at: NOW - 5 * 60_000 }),
  ]
  const reads: Read[] = [
    { ref: 'thread:th_life', upto_ts: NOW, read_at: NOW, via: 'device:d1' },
    { ref: 'thread:th_fs', upto_ts: NOW, read_at: NOW, via: 'device:d1' },
    { ref: 'thread:th_orphan', upto_ts: NOW, read_at: NOW, via: 'device:d1' },
  ]

  const tree = buildProjectTree({
    projects: [pLife, pArchived, pClient],
    threads: [tMain, tDiscussion, tTaskRunning, tTaskWaiting, tLife, tFeishuUngrouped, tOrphanArchivedProject, tArchivedThread],
    tasks,
    runs: [],
    approvals: [],
    reads,
    now: NOW,
  })

  assert.equal(tree.mainThread?.id, 'th_main')
  assert.deepEqual(tree.projects.map((g) => g.project.id), ['prj_client', 'prj_life'])

  // prj_client: waiting task first, then running task, then unread discussion; archived thread excluded
  const clientGroup = tree.projects[0]!
  assert.deepEqual(clientGroup.threads.map((i) => i.thread.id), ['th_task_wait', 'th_task_run', 'th_disc'])
  assert.equal(clientGroup.waitingCount, 1)
  assert.equal(clientGroup.runningCount, 1)
  assert.equal(clientGroup.unreadCount, 1)
  assert.equal(clientGroup.aggregateStatus, 'waiting')

  const [waitItem, runItem, discItem] = clientGroup.threads
  assert.equal(waitItem!.status, 'waiting')
  assert.equal(waitItem!.executorLabel, 'Agy')
  assert.equal(waitItem!.timeLabel, '等你')
  assert.equal(waitItem!.isTask, true)

  assert.equal(runItem!.status, 'running')
  assert.equal(runItem!.executorLabel, 'Claude')
  assert.equal(runItem!.timeLabel, '2m')
  assert.equal(runItem!.isTask, true)

  assert.equal(discItem!.status, 'unread')
  assert.equal(discItem!.executorLabel, '主')
  assert.equal(discItem!.timeLabel, '18m')
  assert.equal(discItem!.isTask, false)

  // prj_life: personal flag preserved
  const lifeGroup = tree.projects[1]!
  assert.equal(lifeGroup.isPersonal, true)
  assert.equal(lifeGroup.threads.length, 1)
  assert.equal(lifeGroup.threads[0]!.isPersonal, true)
  assert.equal(lifeGroup.threads[0]!.status, 'idle')

  // ungrouped excludes console:main, includes feishu + thread whose project was archived
  assert.deepEqual(tree.ungrouped.map((i) => i.thread.id), ['th_fs', 'th_orphan'])
  assert.equal(tree.ungrouped.some((i) => i.thread.lane === MAIN_LANE), false)
  assert.equal(tree.ungrouped[0]!.executorLabel, '飞书')
  assert.equal(tree.ungrouped[0]!.isFeishu, true)
})

test('309-2: status priority covers pending lane approvals, running main runs, failed tasks, and executor badges', () => {
  const p = mkProject('prj_a', { name: '交付项目', sort_order: 0 })
  const tPendingCard = mkThread('th_wait', { title: '外发草稿', project_id: 'prj_a' })
  const tRunningRun = mkThread('th_run', { title: '方案推演', project_id: 'prj_a' })
  const tFailedTask = mkThread('th_fail', { lane: 'task:t9', kind: 'task', task_id: 't9', title: '脚本报错', project_id: 'prj_a' })
  const tSpec = mkThread('th_spec', { title: '文章审校', specialist_id: 'editor-review', project_id: 'prj_a' })

  const tree = buildProjectTree({
    projects: [p],
    threads: [tSpec, tFailedTask, tRunningRun, tPendingCard],
    tasks: [mkTask('t9', { status: 'failed', agent: 'acp:codex', project_id: 'prj_a' })],
    runs: [mkRun('r1', 'console:t:th_run', 'running')],
    approvals: [mkApproval('ap1', { origin_lane: 'console:t:th_wait' })],
    reads: [{ ref: 'thread:th_spec', upto_ts: NOW, read_at: NOW, via: 'device:d1' }],
    now: NOW,
  })

  const items = tree.projects[0]!.threads
  assert.deepEqual(items.map((i) => [i.thread.id, i.status, i.executorLabel]), [
    ['th_wait', 'waiting', '主'],
    ['th_run', 'running', '主'],
    ['th_fail', 'error', 'Codex'],
    ['th_spec', 'idle', 'editor-re…'],
  ])

  assert.equal(formatAgentLabel('claude'), 'Claude')
  assert.equal(formatAgentLabel('codex'), 'Codex')
  assert.equal(formatAgentLabel('agy'), 'Agy')
  assert.equal(formatAgentLabel('acp:pi'), 'Pi')
  assert.equal(formatAgentLabel('acp:custom-runner'), 'Custom-runn…')
  assert.equal(formatAgentLabel(null), '后台')
  assert.equal(formatExecutorLabel(tFailedTask, mkTask('t9', { agent: 'codex' })), 'Codex')
  assert.equal(taskIdOfThread({ kind: 'task', task_id: null, lane: 'task:t42' }), 't42')
  assert.equal(formatShortTime(NOW - 5_000, NOW, false), '刚刚')
  assert.equal(formatShortTime(NOW - 3_600_000 * 2, NOW, false), '2h')
  assert.equal(formatShortTime(NOW - 86_400_000 * 3, NOW, false), '3d')
  assert.equal(clipLabel('  很长的一段标题内容测试截断  ', 6), '很长的一段…')
})

// ── 2. Header display formatting & narrow-screen copy ────────────────────────────────────────────────────────

test('309-3: formatHeaderDisplay formats main chat, project threads, task threads, ungrouped threads, and pending fallback tasks', () => {
  const pWork = mkProject('prj_w', { name: 'UnTread 客户端', domain: 'work' })
  const pPersonal = mkProject('prj_p', { name: '个人与家务', domain: 'personal' })
  const tMain = mkThread('th_m', { lane: MAIN_LANE, title: '主对话' })
  const tTask = mkThread('th_t1', { lane: 'task:t1', kind: 'task', task_id: 't1', title: '安卓窄屏修复', project_id: 'prj_w' })
  const tPersonal = mkThread('th_p1', { domain: 'personal', title: '作息观察', project_id: 'prj_p' })
  const tUngrouped = mkThread('th_u1', { title: null, kind: 'feishu', lane: 'feishu:wb:oc_fake' })

  const task1 = mkTask('t1', { goal: '补齐移动端抽屉', agent: 'claude', project_id: 'prj_w' })
  const tasksById = new Map([[task1.id, task1]])

  const mainHdr = formatHeaderDisplay(tMain, [pWork, pPersonal], tasksById)
  assert.equal(mainHdr.isMain, true)
  assert.equal(mainHdr.projectLabel, null)
  assert.equal(mainHdr.combinedLabel, '主对话')

  const taskHdr = formatHeaderDisplay(tTask, [pWork, pPersonal], tasksById)
  assert.equal(taskHdr.isMain, false)
  assert.equal(taskHdr.isTask, true)
  assert.equal(taskHdr.isPersonal, false)
  assert.equal(taskHdr.projectLabel, 'UnTread 客户端')
  assert.equal(taskHdr.threadLabel, '安卓窄屏修复')
  assert.equal(taskHdr.combinedLabel, 'UnTread 客户端 / 安卓窄屏修复')
  assert.equal(taskHdr.executorLabel, 'Claude')

  const personalHdr = formatHeaderDisplay(tPersonal, [pWork, pPersonal], tasksById)
  assert.equal(personalHdr.isPersonal, true)
  assert.equal(personalHdr.combinedLabel, '个人与家务 / 作息观察')

  const ungroupedHdr = formatHeaderDisplay(tUngrouped, [pWork, pPersonal], tasksById)
  assert.equal(ungroupedHdr.projectLabel, '未归类')
  assert.equal(ungroupedHdr.threadLabel, '飞书对话')
  assert.equal(ungroupedHdr.combinedLabel, '未归类 / 飞书对话')

  // Fallback when newly started task's thread row has not arrived yet
  const pendingHdr = formatHeaderDisplay(null, [pWork, pPersonal], tasksById, task1)
  assert.equal(pendingHdr.isMain, false)
  assert.equal(pendingHdr.isTask, true)
  assert.equal(pendingHdr.combinedLabel, 'UnTread 客户端 / 补齐移动端抽屉')
  assert.equal(pendingHdr.executorLabel, 'Claude')
})

// ── 3. §读5.1 domain isolation for quick assign & executor choices ───────────────────────────────────────────

test('309-4: eligibleProjectsForThread enforces §读5.1 privacy boundary across work, personal, feishu, and main lanes', () => {
  const pWork = mkProject('prj_w', { name: '工作项目', domain: 'work', sort_order: 1 })
  const pPersonal = mkProject('prj_p', { name: '私人项目', domain: 'personal', sort_order: 2 })
  const pArchived = mkProject('prj_a', { name: '归档工作', domain: 'work', status: 'archived', sort_order: 0 })
  const all = [pArchived, pPersonal, pWork]

  assert.deepEqual(eligibleProjectsForThread(mkThread('m', { lane: MAIN_LANE }), all), [])
  assert.deepEqual(eligibleProjectsForThread(mkThread('dm', { lane: 'feishu:dm:owner', kind: 'feishu' }), all), [])
  assert.deepEqual(
    eligibleProjectsForThread(mkThread('fs', { lane: 'feishu:wb:oc_fake', kind: 'feishu', domain: 'work' }), all).map((p) => p.id),
    ['prj_w'],
  )
  assert.deepEqual(
    eligibleProjectsForThread(mkThread('w', { domain: 'work' }), all).map((p) => p.id),
    ['prj_w'],
  )
  assert.deepEqual(
    eligibleProjectsForThread(mkThread('p', { domain: 'personal' }), all).map((p) => p.id),
    ['prj_p'],
  )
})

test('309-5: buildExecutorChoices puts 主 Agent first, prioritizes preferred/online nodes, filters unavailable probes, and picks default executor safely', () => {
  const nOffline = mkNode('node_off', {
    name: 'backup-box',
    status: 'offline',
    agents: [{ kind: 'codex', version: '0.2' }],
  })
  const nMac = mkNode('mac-node', {
    name: 'Mac Studio',
    status: 'online',
    agent_probes: [
      { kind: 'claude', available: true, version: '2.1', bin: '/usr/local/bin/claude', offline: false },
      { kind: 'codex', available: false, offline: false, reason: 'not installed' },
      { kind: 'agy', available: true, version: '1.3', bin: '/usr/local/bin/agy', offline: false },
    ],
  })
  const p = mkProject('prj_mac', { node_id: 'mac-node', default_executor: 'agy' })

  const choices = buildExecutorChoices([nOffline, nMac], p)
  assert.deepEqual(
    choices.map((c) => [c.key, c.label, c.online]),
    [
      ['main', '主 Agent', true],
      ['task:mac-node:claude', 'Claude', true],
      ['task:mac-node:agy', 'Agy', true],
      ['task:node_off:codex', 'Codex', false],
    ],
  )

  assert.equal(defaultExecutorKeyForProject(choices, p), 'task:mac-node:agy')
  // Offline default executor falls back cleanly to main
  assert.equal(defaultExecutorKeyForProject(choices, mkProject('prj_off', { default_executor: 'codex' })), 'main')
  assert.equal(defaultExecutorKeyForProject(choices, mkProject('prj_none', { default_executor: null })), 'main')
})

// ── 4. Static UI guards: testIDs, monochrome icons, no Emoji, no forbidden copy, 4-tab bar preserved ─────────

test('309-6: index.tsx, ProjectDrawer.tsx, Composer.tsx, and _layout.tsx satisfy PD-08, PD-02, #302 narrow-screen & icon invariants', () => {
  const indexSrc = readApp('app/(tabs)/index.tsx')
  const drawerSrc = readApp('src/ui/ProjectDrawer.tsx')
  const treeSrc = readApp('src/ui/projectTree.ts')
  const composerSrc = readApp('src/chat/Composer.tsx')
  const tabsSrc = readApp('app/(tabs)/_layout.tsx')

  // All legacy testIDs + new PD-08 M3 testIDs in index.tsx
  for (const id of [
    'first-screen',
    'conn-pill',
    'conn-pill-text',
    'today-link',
    'waiting-link',
    'waiting-link-quiet',
    'project-drawer-trigger',
    'project-drawer-trigger-label',
    'project-drawer-trigger-project',
    'active-task-bar',
    'active-task-detail-link',
  ]) {
    assert.ok(indexSrc.includes(`testID="${id}"`), `index.tsx must keep testID="${id}"`)
  }

  // Multi-thread canvas + narrow-screen non-overlap preserved
  assert.match(indexSrc, /flex-1 min-w-0 overflow-hidden/)
  assert.match(indexSrc, /mac-no-drag shrink-0 flex-row items-center/)
  assert.match(indexSrc, /<Timeline lane=\{activeLane\} threadId=\{activeThread\?\.id\} \/>/)
  assert.match(indexSrc, /<ProjectDrawer\b/)

  // Isomorphic 3-section drawer built with RN Modal + SafeAreaInsets (zero extra libraries)
  assert.match(drawerSrc, /from 'react-native'/)
  assert.match(drawerSrc, /<Modal\b/)
  assert.match(drawerSrc, /useSafeAreaInsets/)
  for (const id of [
    'project-drawer',
    'project-drawer-backdrop',
    'drawer-section-pinned',
    'drawer-section-projects',
    'drawer-section-ungrouped',
    'drawer-main-thread',
    'drawer-waiting-entry',
    'drawer-new-project-btn',
  ]) {
    assert.ok(drawerSrc.includes(`testID="${id}"`), `ProjectDrawer.tsx must expose testID="${id}"`)
  }
  assert.match(drawerSrc, /actions\.createProject\(/)
  assert.match(drawerSrc, /actions\.createThread\(/)
  assert.match(drawerSrc, /actions\.startTask\(/)
  assert.match(drawerSrc, /actions\.patchThread\(/)

  // Composer supports kind=task steering natively via actions.steerTask
  assert.match(composerSrc, /actions\.steerTask\(/)
  assert.match(composerSrc, /actions\.stopTask\(/)
  assert.match(composerSrc, /steerHint\(/)

  // 4-tab bottom bar remains strictly 对话 · 办事 · 回看 · 自己
  assert.match(tabsSrc, /name="index"[^>]*title: '对话'/)
  assert.match(tabsSrc, /name="ban"[^>]*title: '办事'/)
  assert.match(tabsSrc, /name="jue"[^>]*title: '回看'/)
  assert.match(tabsSrc, /name="gai"[^>]*title: '自己'/)

  // Strict monochrome icon usage (no <View className="text-..."><Icon>), zero color Emoji, zero PD-02 forbidden term
  for (const [name, src] of [
    ['app/(tabs)/index.tsx', indexSrc],
    ['src/ui/ProjectDrawer.tsx', drawerSrc],
    ['src/ui/projectTree.ts', treeSrc],
    ['src/chat/Composer.tsx', composerSrc],
  ] as const) {
    assert.doesNotMatch(src, /<View className=\{?['"]?text-[^>]*>\s*<Icon/, `${name} must not wrap <Icon> in <View className="text-...">`)
    assert.equal(/\p{Emoji_Presentation}/u.test(src), false, `${name} must not contain color Emoji_Presentation characters`)
    assert.equal(/\p{Extended_Pictographic}/u.test(src), false, `${name} must not contain Extended_Pictographic Emoji`)
    assert.doesNotMatch(src, /主人/, `${name} must obey PD-02 and never use forbidden legacy term`)
  }
})
