// Unit & static guardrail tests for Issue #308 (PD-08 M2):
// Orca / T3 Code 3-block desktop sidebar (Pinned / Projects / Ungrouped),
// Project CRUD & domain-safe assignment (§读5.1), full-canvas background Agent thread takeover,
// cross-project unified 「等你」 queue routing, and WorkView Eta/Kanban/DAG removal.
// Fictional data only.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Approval, Matter, Project, Run, Task, Thread } from '../../../protocol/api/entities.ts'
import {
  buildOrcaSidebarModel,
  compatibleProjectsForEntry,
  DEFAULT_SIDEBAR_WIDTH_PX,
  formatExecutorChipLabel,
  parseCollapsedProjectIds,
  resolveWaitingItemTarget,
  serializeCollapsedProjectIds,
  type SpecialistProfile,
} from '../src/lib/sidebar-topology.ts'
import type { WaitingItem } from '../src/lib/waiting.ts'

const webSrc = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../src')
const BANNED_HONORIFIC = '\u4e3b\u4eba'

function makeProject(over: Partial<Project> = {}): Project {
  return {
    id: 'prj_demo_1',
    name: '演示工作项目',
    domain: 'work',
    workspace_path: '~/demo/workspace',
    node_id: 'local',
    default_executor: 'claude',
    feishu_chat_ids: [],
    sort_order: 0,
    status: 'active',
    created_at: 1_750_000_000_000,
    updated_at: 1_750_000_000_000,
    ...over,
  }
}

function makeThread(over: Partial<Thread> = {}): Thread {
  return {
    id: 'th-1',
    lane: 'console:t:th-1',
    kind: 'general',
    domain: 'work',
    title: '方案讨论',
    matter_id: null,
    task_id: null,
    specialist_id: null,
    project_id: null,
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
    id: 'tk-1',
    origin_lane: 'console:main',
    goal: '重构侧栏与主画布',
    status: 'running',
    repo: 'demo-org/demo-repo',
    node: 'local',
    agent: 'claude',
    attempt: 1,
    turn: 1,
    quota_until: null,
    result: null,
    diff_blob: null,
    error: null,
    matter_id: null,
    project_id: null,
    started: 2000,
    ended: null,
    ts: 2000,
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
    started: 1000,
    ended: 2000,
    ...over,
  }
}

function makeApproval(over: Partial<Approval> = {}): Approval {
  return {
    id: 'ap-1',
    kind: 'ask',
    status: 'pending',
    origin_lane: 'console:main',
    run_id: null,
    task_id: null,
    requester: 'main',
    channel: null,
    target: null,
    as_identity: 'user',
    title: '确认动作',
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
    ts: 3000,
    ...over,
  }
}

function makeMatter(over: Partial<Matter> = {}): Matter {
  return {
    id: '42',
    title: '交付格式核对',
    domain: 'work',
    lane: null,
    status: 'active',
    close_condition: null,
    keys: [],
    parent_id: null,
    merged_into: null,
    paused_at: null,
    last_activity_at: 3000,
    opened_at: 1000,
    closed_at: null,
    reviewed_at: null,
    ...over,
  }
}

test('buildOrcaSidebarModel partitions into 3 blocks (Pinned / Projects side-by-side / Ungrouped) with zero duplicates', () => {
  const projects: Project[] = [
    makeProject({ id: 'prj_client', name: '演示客户端', domain: 'work', sort_order: 1, updated_at: 5000 }),
    makeProject({ id: 'prj_life', name: '个人作息', domain: 'personal', sort_order: 2, updated_at: 4000 }),
    makeProject({ id: 'prj_arch', name: '已归档老项目', status: 'archived', sort_order: 3, updated_at: 1000 }),
  ]

  const specialists: SpecialistProfile[] = [
    {
      id: 'reviewer',
      name: '审校官',
      description: '只读审校',
      domain: 'work',
      readonly: true,
      mcp_servers: [],
      enabled: true,
    },
  ]

  const threads: Thread[] = [
    makeThread({ id: 'th-main', lane: 'console:main', title: null, domain: 'personal', last_item_at: 9000 }),
    makeThread({ id: 'th-disc', lane: 'console:t:th-disc', title: '导航重构讨论', project_id: 'prj_client', last_item_at: 4000 }),
    makeThread({ id: 'th-spec', lane: 'console:t:th-spec', title: '文案审校', project_id: 'prj_client', specialist_id: 'reviewer', last_item_at: 3500 }),
    // Task thread bound to prj_client mirroring tk-run (must deduplicate with tasks['tk-run'])
    makeThread({ id: 'th-tk-run', lane: 'task:tk-run', kind: 'task', task_id: 'tk-run', project_id: 'prj_client', last_item_at: 6000 }),
    // Personal project thread
    makeThread({ id: 'th-life', lane: 'console:t:th-life', title: '本周复盘', domain: 'personal', project_id: 'prj_life', last_item_at: 3000 }),
    // Thread pointing to an archived project must gracefully surface in ungrouped, never vanish
    makeThread({ id: 'th-from-arch', lane: 'console:t:th-from-arch', title: '遗留议题', project_id: 'prj_arch', last_item_at: 2500 }),
    // Loose Feishu and console chats in ungrouped
    makeThread({ id: 'th-fs-dm', lane: 'feishu:dm:owner', kind: 'feishu', domain: 'personal', title: null, last_item_at: 2000 }),
    makeThread({ id: 'th-fs-wb', lane: 'feishu:wb:ops', kind: 'feishu', domain: 'work', title: '运维群', last_item_at: 1800 }),
    makeThread({ id: 'th-loose-arch', lane: 'console:t:th-loose-arch', title: '旧零散对话', status: 'archived', last_item_at: 1000 }),
  ]

  const tasks: Task[] = [
    makeTask({ id: 'tk-run', goal: '修复窄屏布局', status: 'running', agent: 'claude', project_id: 'prj_client', ts: 5000, last_output_at: 7000 }),
    makeTask({ id: 'tk-done-proj', goal: '清理旧样式', status: 'done', agent: 'codex', project_id: 'prj_client', ts: 2000, ended: 2500 }),
    makeTask({ id: 'tk-loose-wait', goal: '发布草稿核对', status: 'waiting', waiting_approval: 'ap-9', agent: 'agy', project_id: null, ts: 4500 }),
    makeTask({ id: 'tk-loose-done', goal: '临时日志巡检', status: 'done', agent: 'pi', project_id: null, ts: 1500, ended: 3000 }),
  ]

  const readMap = new Map<string, number>([['task:tk-loose-done', 1000]])

  const model = buildOrcaSidebarModel({
    projects,
    threads,
    tasks,
    specialists,
    readMap,
    runs: [makeRun({ id: 'r1', lane: 'console:t:th-disc', status: 'failed', error: '超时' })],
  })

  // Block 1: Pinned main thread
  assert.equal(model.mainThread?.thread.id, 'th-main')
  assert.equal(model.mainThread?.displayTitle, '主对话')

  // Block 2: Active Projects with side-by-side discussion & background Agent threads
  assert.deepEqual(
    model.projects.map((p) => p.project.id),
    ['prj_client', 'prj_life'],
  )
  assert.deepEqual(
    model.archivedProjects.map((p) => p.id),
    ['prj_arch'],
  )

  const clientNode = model.projects[0]!
  // Side-by-side ordering: running task (tk-run) > error discussion (th-disc) > idle specialist (th-spec)
  assert.deepEqual(
    clientNode.entries.map((e) => e.key),
    ['task:tk-run', 'thread:th-disc', 'thread:th-spec'],
  )
  assert.equal(clientNode.entries[0]!.executorBadge?.label, 'Claude')
  assert.equal(clientNode.entries[0]!.executorBadge?.tone, 'agent')
  assert.equal(clientNode.entries[0]!.statusLight, 'running')
  assert.equal(clientNode.entries[1]!.statusLight, 'error')
  assert.equal(clientNode.entries[2]!.executorBadge?.label, '审校官')
  assert.equal(clientNode.entries[2]!.executorBadge?.tone, 'specialist')
  assert.equal(clientNode.aggregateLight, 'running')
  assert.deepEqual(
    clientNode.settledEntries.map((e) => e.key),
    ['task:tk-done-proj'],
  )

  // Block 3: Ungrouped contains waiting loose task, archived-project fallback thread, and Feishu threads
  assert.deepEqual(
    model.ungrouped.map((e) => e.key),
    ['task:tk-loose-wait', 'thread:th-from-arch', 'thread:th-fs-dm', 'thread:th-fs-wb'],
  )
  assert.equal(model.ungrouped[0]!.statusLight, 'waiting')
  assert.equal(model.ungrouped[2]!.canAssignProject, false, 'feishu:dm:owner cannot move into a single Project')
  assert.equal(model.ungrouped[3]!.canAssignProject, true, 'feishu:wb thread can be assigned to a work Project')
  assert.equal(model.ungrouped[3]!.executorBadge?.label, '飞书')

  assert.deepEqual(
    model.ungroupedCompletedTasks.map((e) => e.key),
    ['task:tk-loose-done'],
  )
  assert.equal(model.ungroupedCompletedTasks[0]!.unread, true)
  assert.deepEqual(
    model.ungroupedArchivedThreads.map((e) => e.key),
    ['thread:th-loose-arch'],
  )

  // Strict zero-duplicate invariant across all emitted keys
  const allKeys = [
    ...(model.mainThread ? [`thread:${model.mainThread.thread.id}`] : []),
    ...model.projects.flatMap((p) => [...p.entries, ...p.settledEntries].map((e) => e.key)),
    ...model.ungrouped.map((e) => e.key),
    ...model.ungroupedCompletedTasks.map((e) => e.key),
    ...model.ungroupedArchivedThreads.map((e) => e.key),
  ]
  assert.equal(new Set(allKeys).size, allKeys.length, 'every sidebar row key must be unique')

  // Search filtering keeps matching projects/entries and drops non-matching ones
  const filtered = buildOrcaSidebarModel({ projects, threads, tasks, specialists, query: 'Claude' })
  assert.deepEqual(filtered.projects.map((p) => p.project.id), ['prj_client'])
  assert.deepEqual(filtered.projects[0]!.entries.map((e) => e.key), ['task:tk-run'])
  assert.equal(filtered.ungrouped.length, 0)
})

test('compatibleProjectsForEntry enforces §读5.1 privacy domain & Feishu group boundaries', () => {
  const projects: Project[] = [
    makeProject({ id: 'p-work', name: '工作项目', domain: 'work', status: 'active' }),
    makeProject({ id: 'p-personal', name: '私人项目', domain: 'personal', status: 'active' }),
    makeProject({ id: 'p-arch', name: '归档工作项目', domain: 'work', status: 'archived' }),
  ]

  // Work console thread -> only active work projects
  assert.deepEqual(
    compatibleProjectsForEntry(
      {
        entryKind: 'thread',
        thread: makeThread({ domain: 'work', lane: 'console:t:w1' }),
        task: null,
        domain: 'work',
        canAssignProject: true,
      },
      projects,
    ).map((p) => p.id),
    ['p-work'],
  )

  // Personal console thread -> only active personal projects
  assert.deepEqual(
    compatibleProjectsForEntry(
      {
        entryKind: 'thread',
        thread: makeThread({ domain: 'personal', lane: 'console:t:p1' }),
        task: null,
        domain: 'personal',
        canAssignProject: true,
      },
      projects,
    ).map((p) => p.id),
    ['p-personal'],
  )

  // Feishu work thread -> strictly work projects, never personal
  assert.deepEqual(
    compatibleProjectsForEntry(
      {
        entryKind: 'thread',
        thread: makeThread({ domain: 'work', kind: 'feishu', lane: 'feishu:wb:g1' }),
        task: null,
        domain: 'work',
        canAssignProject: true,
      },
      projects,
    ).map((p) => p.id),
    ['p-work'],
  )

  // Task originated from Feishu shared lane -> strictly work projects
  assert.deepEqual(
    compatibleProjectsForEntry(
      {
        entryKind: 'task',
        thread: null,
        task: makeTask({ origin_lane: 'feishu:wb:team' }),
        domain: 'work',
        canAssignProject: true,
      },
      projects,
    ).map((p) => p.id),
    ['p-work'],
  )
})

test('resolveWaitingItemTarget maps cross-project approvals, tasks, and matters to exact full-canvas destinations', () => {
  const projects = [
    makeProject({ id: 'p1', name: 'UnTread 客户端' }),
    makeProject({ id: 'p2', name: '高精地图交付' }),
  ]
  const threads = [
    makeThread({ id: 'th-task-1', lane: 'task:tk-1', kind: 'task', task_id: 'tk-1', project_id: 'p1' }),
    makeThread({ id: 'th-map', lane: 'console:t:th-map', project_id: 'p2' }),
  ]
  const tasks = [
    makeTask({ id: 'tk-1', agent: 'claude', project_id: 'p1' }),
  ]

  const taskAskItem: WaitingItem = {
    key: 'approval:ap-1',
    kind: 'approval',
    ts: 5000,
    approval: makeApproval({ id: 'ap-1', kind: 'ask', task_id: 'tk-1', origin_lane: 'task:tk-1' }),
  }
  const taskDest = resolveWaitingItemTarget(taskAskItem, threads, tasks, projects)
  assert.deepEqual(taskDest, {
    kind: 'task',
    taskId: 'tk-1',
    threadId: 'th-task-1',
    projectName: 'UnTread 客户端',
    executorLabel: 'Claude',
  })

  const sendCardItem: WaitingItem = {
    key: 'approval:ap-2',
    kind: 'approval',
    ts: 4000,
    approval: makeApproval({ id: 'ap-2', kind: 'send', origin_lane: 'console:t:th-map' }),
  }
  const threadDest = resolveWaitingItemTarget(sendCardItem, threads, tasks, projects)
  assert.deepEqual(threadDest, {
    kind: 'thread',
    threadId: 'th-map',
    projectName: '高精地图交付',
    executorLabel: '主 Agent',
  })

  const matterItem: WaitingItem = {
    key: 'matter:42',
    kind: 'matter',
    ts: 3000,
    matter: makeMatter({ id: '42' }),
  }
  assert.deepEqual(resolveWaitingItemTarget(matterItem, threads, tasks, projects), {
    kind: 'matter',
    matterId: '42',
    projectName: null,
    executorLabel: null,
  })
})

test('formatExecutorChipLabel and collapsed-project storage helpers handle edge cases cleanly', () => {
  assert.equal(formatExecutorChipLabel('claude'), 'Claude')
  assert.equal(formatExecutorChipLabel('claude-code'), 'Claude')
  assert.equal(formatExecutorChipLabel('codex'), 'Codex')
  assert.equal(formatExecutorChipLabel('agy-acp'), 'Agy')
  assert.equal(formatExecutorChipLabel('pi'), 'Pi')
  assert.equal(formatExecutorChipLabel('acp:custom'), 'custom')
  assert.equal(formatExecutorChipLabel(null), null)

  assert.equal(DEFAULT_SIDEBAR_WIDTH_PX, 276)
  assert.deepEqual(parseCollapsedProjectIds('bad-json'), [])
  const raw = serializeCollapsedProjectIds(['p1', 'p2', 'p1'])
  assert.deepEqual(parseCollapsedProjectIds(raw), ['p1', 'p2'])
})

test('PD-08 M2 static guardrails: 276px sidebar, full-canvas task steer, lightweight coding UI, zero raw HTML / Monaco / banned honorific', () => {
  const files = [
    'lib/sidebar-topology.ts',
    'shell/WorkbenchShell.tsx',
    'shell/workbench/WorkbenchSidebar.tsx',
    'shell/workbench/companion-mode.ts',
    'shell/CommandPalette.tsx',
    'components/projects/ProjectModal.tsx',
    'components/projects/NewProjectThreadModal.tsx',
    'views/ChatView.tsx',
    'views/chat/WaitingQueueCanvas.tsx',
    'views/chat/TaskThreadHeader.tsx',
    'views/chat/ThreadProjectPicker.tsx',
    'views/WorkView.tsx',
    'views/work/MattersTab.tsx',
    'views/work/TasksTab.tsx',
    'App.tsx',
  ] as const

  const sources = new Map(files.map((rel) => [rel, readFileSync(path.join(webSrc, rel), 'utf8')]))

  // 1. Default sidebar width raised to 276px
  assert.ok(sources.get('shell/WorkbenchShell.tsx')!.includes('DEFAULT_SIDEBAR_WIDTH_PX'))

  // 2. Full-canvas takeover for background Agent threads (steerTask directly in ChatView + TaskThreadHeader diff trigger)
  const chatSrc = sources.get('views/ChatView.tsx')!
  assert.ok(chatSrc.includes('actions.steerTask('), 'ChatView must steer background task threads directly')
  assert.ok(chatSrc.includes('<TaskThreadHeader'), 'ChatView must render TaskThreadHeader for full-canvas task threads')
  assert.ok(chatSrc.includes('<WaitingQueueCanvas'), 'ChatView must render WaitingQueueCanvas for pinned 等你')

  const taskHeaderSrc = sources.get('views/chat/TaskThreadHeader.tsx')!
  assert.ok(taskHeaderSrc.includes('<TaskStepsCard'), 'TaskThreadHeader must surface TaskStepsCard')
  assert.ok(taskHeaderSrc.includes("kind: 'artifact'"), 'TaskThreadHeader must open diff in right-hand ArtifactInspector')

  // 3. WorkView drops heavy Kanban & Plan DAG chrome
  for (const rel of ['views/work/MattersTab.tsx', 'views/work/TasksTab.tsx'] as const) {
    const src = sources.get(rel)!
    assert.equal(src.includes('<KanbanBoard'), false, `${rel} must not mount KanbanBoard`)
    assert.equal(src.includes('<PlanDagView'), false, `${rel} must not mount PlanDagView`)
  }

  // 4. Security, lightweight coding UI (no Monaco/xterm), zero remote resources, zero PD-02 banned honorific
  for (const [rel, src] of sources) {
    assert.equal(src.includes(BANNED_HONORIFIC), false, `${rel} must not contain banned honorific (PD-02)`)
    assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${rel} must not inject raw HTML`)
    assert.equal(/<iframe[\s>]/i.test(src), false, `${rel} must not embed iframes`)
    assert.equal(/<a[\s>]/.test(src), false, `${rel} must not render raw <a> links`)
    assert.equal(/https?:\/\//i.test(src), false, `${rel} must not embed remote http(s) URLs`)
    assert.equal(/monaco-editor|xterm\.js|@xterm\//i.test(src), false, `${rel} must keep coding UI light (no Monaco/xterm)`)
    assert.equal(/\bwindow\.(?:confirm|alert|prompt)\b/.test(src), false, `${rel} must not use window dialogs`)
  }
})
