// Unit & static guardrail tests for Issue #124 (US-21 single-matter wide canvas & sidebar grouping).
import assert from 'node:assert/strict'
import { existsSync, readdirSync, readFileSync } from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Approval, Matter, Thread } from '../../../protocol/api/entities.ts'
import {
  buildMatterLookups,
  buildMatterPickerGroups,
  buildSidebarThreadGroups,
  formatDualReflectionNote,
  formatMatterFollowupMeta,
  groupMattersByMainline,
  groupMattersByPosture,
  matterDomainToNoteDomain,
  matterStatusMeta,
  selectMatterPendingApprovals,
  selectMatterThreads,
  shouldShowWorkbenchInspector,
  SIDEBAR_GROUP_BY_MATTER_KEY,
} from '../src/lib/matter-detail.ts'

const webSrc = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../src')

function makeThread(over: Partial<Thread> = {}): Thread {
  return {
    id: 'th-1',
    lane: 'console:t:th-1',
    kind: 'general',
    domain: 'work',
    title: '示例对话',
    matter_id: null,
    task_id: null,
    status: 'open',
    pinned: false,
    created_at: 1_700_000_000_000,
    last_item_at: 1_700_000_010_000,
    mainline_id: null,
    ...over,
  }
}

function makeMatter(over: Partial<Matter> = {}): Matter {
  return {
    id: '7',
    title: 'UnTread 桌面端迭代',
    domain: 'work',
    lane: null,
    status: 'active',
    close_condition: '单事宽画布与侧栏分组稳定可用且保持克制',
    keys: [],
    parent_id: null,
    merged_into: null,
    paused_at: null,
    last_activity_at: 1_700_000_050_000,
    opened_at: 1_700_000_000_000,
    closed_at: null,
    reviewed_at: null,
    ...over,
  }
}

function makeApproval(over: Partial<Approval> = {}): Approval {
  return {
    id: 'ap-1',
    kind: 'send',
    status: 'pending',
    origin_lane: 'console:t:th-1',
    run_id: null,
    task_id: null,
    requester: 'main',
    channel: 'feishu',
    target: null,
    as_identity: 'user',
    title: '发给示例群的进度说明',
    draft: '示例草稿',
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
    matter_id: 7,
    delivery: null,
    ts: 1_700_000_020_000,
    ...over,
  }
}

test('sidebar grouping matches e8d2014 persistence key, groups by mainline/matter, and omits empty matters', () => {
  assert.equal(SIDEBAR_GROUP_BY_MATTER_KEY, 'ut.sidebarGroupByMatter')

  const matters = [
    makeMatter({ id: '7', title: 'UnTread 桌面端迭代', domain: 'work' }),
    makeMatter({ id: '9', title: '周末整理家庭账目', domain: 'personal' }),
    makeMatter({ id: '12', title: '尚无对话的事项', domain: 'work' }),
  ]
  const { titleMap, domainMap } = buildMatterLookups(matters)

  const openThreads = [
    { data: makeThread({ id: 'th-main', lane: 'console:main', title: '主对话', last_item_at: 100 }) },
    { data: makeThread({ id: 'th-pin', pinned: true, matter_id: 7, title: '置顶对话', last_item_at: 200 }) },
    { data: makeThread({ id: 'th-m7-a', matter_id: 7, title: '宽画布布局讨论', last_item_at: 500 }) },
    { data: makeThread({ id: 'th-m7-sub', matter_id: 71, mainline_id: 7, title: '子事项跟进', last_item_at: 650 }) },
    { data: makeThread({ id: 'th-m9', matter_id: 9, domain: 'personal', title: '记账结构', last_item_at: 400 }) },
    { data: makeThread({ id: 'th-unbound', title: '随手聊聊', last_item_at: 300 }) },
  ]

  const grouped = buildSidebarThreadGroups(openThreads, titleMap, domainMap)
  assert.deepEqual(grouped.pinned.map((r) => r.data.id), ['th-main', 'th-pin'])
  assert.deepEqual(grouped.ungrouped.map((r) => r.data.id), ['th-unbound'])

  // Sorted newest first; matter #12 without threads must not appear as an empty group
  assert.equal(grouped.groups.length, 2)
  assert.equal(grouped.groups[0]!.key, 'matter:7')
  assert.equal(grouped.groups[0]!.matterId, 7)
  assert.equal(grouped.groups[0]!.label, 'UnTread 桌面端迭代')
  assert.equal(grouped.groups[0]!.domain, 'work')
  assert.deepEqual(grouped.groups[0]!.items.map((r) => r.data.id), ['th-m7-a', 'th-m7-sub'])

  assert.equal(grouped.groups[1]!.key, 'matter:9')
  assert.equal(grouped.groups[1]!.label, '周末整理家庭账目')
  assert.equal(grouped.groups[1]!.domain, 'personal')

  // Fallback label if a matter has not hydrated yet
  const fallback = buildSidebarThreadGroups(
    [{ data: makeThread({ id: 'th-m99', matter_id: 99, last_item_at: 100 }) }],
    new Map(),
  )
  assert.equal(fallback.groups[0]!.label, '事项 #99')
})

test('shouldShowWorkbenchInspector prevents duplicate MatterTimeline while wide canvas is active', () => {
  // Normal wide-canvas entry: hidden even if persisted inspectorOpen is true
  assert.equal(
    shouldShowWorkbenchInspector({
      activeTab: 'work',
      activeMatterId: '7',
      selection: null,
      inspectorOpen: true,
    }),
    false,
  )

  // Selecting a matter while wide canvas is active must NEVER open a second MatterTimeline drawer
  assert.equal(
    shouldShowWorkbenchInspector({
      activeTab: 'work',
      activeMatterId: '7',
      selection: { kind: 'matter', id: '7' },
      inspectorOpen: true,
      inspectorManualInMatter: true,
    }),
    false,
  )

  // Clicking a child task/approval/event inside the wide canvas opens the right inspector
  for (const kind of ['task', 'approval', 'event', 'trace'] as const) {
    assert.equal(
      shouldShowWorkbenchInspector({
        activeTab: 'work',
        activeMatterId: '7',
        selection: { kind, id: 'x1' },
        inspectorOpen: true,
      }),
      true,
      `selection kind ${kind} should open right inspector`,
    )
  }

  // Explicit manual toggle (⌘\) allows peeking focus overview while in wide canvas
  assert.equal(
    shouldShowWorkbenchInspector({
      activeTab: 'work',
      activeMatterId: '7',
      selection: null,
      inspectorOpen: true,
      inspectorManualInMatter: true,
    }),
    true,
  )

  // Outside wide canvas, inspector respects inspectorOpen; settings only opens for trace
  assert.equal(
    shouldShowWorkbenchInspector({
      activeTab: 'work',
      activeMatterId: null,
      selection: null,
      inspectorOpen: true,
    }),
    true,
  )
  assert.equal(
    shouldShowWorkbenchInspector({
      activeTab: 'settings',
      activeMatterId: null,
      selection: null,
      inspectorOpen: true,
    }),
    false,
  )
  assert.equal(
    shouldShowWorkbenchInspector({
      activeTab: 'settings',
      activeMatterId: null,
      selection: { kind: 'trace', id: 'tr-1' },
      inspectorOpen: true,
    }),
    true,
  )

  // Full-width 3-pane Knowledge Workbench hides idle shell inspector until user explicitly selects an item
  assert.equal(
    shouldShowWorkbenchInspector({
      activeTab: 'kb',
      activeMatterId: null,
      selection: null,
      inspectorOpen: true,
    }),
    false,
  )
  assert.equal(
    shouldShowWorkbenchInspector({
      activeTab: 'kb',
      activeMatterId: null,
      selection: { kind: 'matter', id: '7' },
      inspectorOpen: true,
    }),
    true,
  )
})

test('matter approvals, related threads, and PD-03 dual-dimension reflection helpers behave cleanly', () => {
  const approvals = [
    makeApproval({ id: 'ap-old', matter_id: 7, status: 'pending', ts: 100 }),
    makeApproval({ id: 'ap-child', matter_id: 71, status: 'pending', ts: 300 }),
    makeApproval({ id: 'ap-done', matter_id: 7, status: 'approved', ts: 400 }),
    makeApproval({ id: 'ap-other', matter_id: 9, status: 'pending', ts: 500 }),
  ]
  const pending = selectMatterPendingApprovals(approvals, 7, [71])
  assert.deepEqual(pending.map((a) => a.id), ['ap-child', 'ap-old'])

  const threads = [
    makeThread({ id: 'th-1', matter_id: 7, last_item_at: 200 }),
    makeThread({ id: 'th-2', matter_id: 71, mainline_id: 7, last_item_at: 500 }),
    makeThread({ id: 'th-arch', matter_id: 7, status: 'archived', last_item_at: 900 }),
    makeThread({ id: 'th-api', matter_id: null, last_item_at: 350 }),
    makeThread({ id: 'th-other', matter_id: 9, last_item_at: 600 }),
  ]
  const related = selectMatterThreads(threads, 7, [71], ['th-api'])
  assert.deepEqual(related.map((t) => t.id), ['th-2', 'th-api', 'th-1'])

  assert.equal(formatDualReflectionNote('  接口卡在权限校验  ', '  有点急着一次做完  '), '事上：接口卡在权限校验\n心上：有点急着一次做完')
  assert.equal(formatDualReflectionNote('先拆清最小验证', ''), '事上：先拆清最小验证')
  assert.equal(formatDualReflectionNote('', '想讨好所有人反而犹豫'), '心上：想讨好所有人反而犹豫')
  assert.equal(formatDualReflectionNote('   ', '  '), '')

  assert.equal(matterDomainToNoteDomain('work'), 'work')
  assert.equal(matterDomainToNoteDomain('personal'), 'mind')
  assert.equal(matterDomainToNoteDomain(null), 'mind')
  assert.equal(matterStatusMeta('paused').label, '先放一放')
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

test('static guardrails: all #124 data-testids, PD-03 Vision calibration, 4-tab nav, and zero unsafe HTML/banned terms', () => {
  const files: readonly (readonly [string, string, string?])[] = [
    ['matter-detail.ts', path.join(webSrc, 'lib/matter-detail.ts')],
    ['CompactDispatchBar.tsx', path.join(webSrc, 'components/CompactDispatchBar.tsx')],
    ['MatterDetailView.tsx', path.join(webSrc, 'components/MatterDetailView.tsx')],
    ['MatterTimeline.tsx', path.join(webSrc, 'components/MatterTimeline.tsx')],
    ['WorkbenchShell.tsx', path.join(webSrc, 'shell/WorkbenchShell.tsx'), path.join(webSrc, 'shell/workbench')],
    ['InspectorPane.tsx', path.join(webSrc, 'shell/InspectorPane.tsx'), path.join(webSrc, 'shell/inspector')],
    ['App.tsx', path.join(webSrc, 'App.tsx')],
    ['WorkView.tsx', path.join(webSrc, 'views/WorkView.tsx'), path.join(webSrc, 'views/work')],
  ]

  const sources = new Map<string, string>(files.map(([name, file, subdir]) => [name, readTree(file, subdir)]))

  // 1. Strict 5-tab foreground nav invariant in WorkbenchShell.tsx (Wave 4 promoted 知识 ⌘5)
  const shellSrc = sources.get('WorkbenchShell.tsx')!
  const navBlock = shellSrc.match(/const NAV_ITEMS[^=]*=\s*\[([\s\S]*?)\]/)?.[1] ?? ''
  const navIds = [...navBlock.matchAll(/id:\s*'([^']+)'/g)].map((m) => m[1])
  assert.deepEqual(navIds, ['chat', 'work', 'reflect', 'self', 'kb'], 'NAV_ITEMS must include 对话/办事/回看/自己/知识')
  assert.ok(shellSrc.includes("'/api/v1/matters'"), 'WorkbenchShell must hydrate matters on pairing')
  assert.ok(shellSrc.includes("'/api/v1/projects'"), 'WorkbenchShell must hydrate projects on pairing (PD-08)')
  assert.ok(shellSrc.includes("status: 'all'"), 'WorkbenchShell must fetch all matters/projects so titles never degrade')

  // PD-08 M2: Sidebar switched from auto-triaged matter groups to explicit 3-block Project containers
  for (const tid of [
    'data-testid="sidebar-core-section"',
    'data-testid="sidebar-projects-section"',
    'data-testid="sidebar-ungrouped-section"',
  ]) {
    assert.ok(shellSrc.includes(tid), `WorkbenchShell must include ${tid}`)
  }

  // 2. MatterDetailView Carbon §5.2 contract + @container + Pin 2 PD-03 Vision calibration
  const detailSrc = sources.get('MatterDetailView.tsx')!
  assert.ok(detailSrc.includes('@container'), 'MatterDetailView must declare Tailwind v4 @container')
  assert.ok(
    detailSrc.includes('@[860px]:grid-cols-[minmax(0,1fr)_300px]'),
    'MatterDetailView must use @[860px]:grid-cols-[minmax(0,1fr)_300px] responsive two-column grid',
  )
  for (const tid of [
    'data-testid="matter-detail-view"',
    'data-testid="matter-detail-back"',
    'data-testid="matter-detail-main"',
    'data-testid="matter-detail-rail"',
    'data-testid="matter-continue-chat"',
    'data-testid="matter-new-chat"',
    'data-testid="matter-dispatch-toggle"',
    'data-testid="matter-status-card"',
    'data-testid="matter-status-active"',
    'data-testid="matter-status-paused"',
    'data-testid="matter-status-done"',
    'data-testid="matter-pending-approvals"',
    'data-testid="matter-rail-kb"',
    'data-testid="matter-dual-reflection"',
    'data-testid="matter-reflect-work-input"',
    'data-testid="matter-reflect-mind-input"',
    'data-testid="matter-reflect-submit"',
  ]) {
    assert.ok(detailSrc.includes(tid), `MatterDetailView must include ${tid}`)
  }
  assert.ok(detailSrc.includes('发心'), 'MatterDetailView must highlight 发心/方向/完成标准 (PD-03)')
  assert.ok(detailSrc.includes('事 + 心双维度复盘'), 'MatterDetailView must include 事 + 心双维度复盘 (PD-03)')
  assert.ok(detailSrc.includes('w5.addNote('), 'MatterDetailView reflection must persist via w5.addNote')
  assert.equal(/progress-bar|完成率|优先级/.test(detailSrc), false, 'MatterDetailView must avoid Jira/Linear KPI clutter')

  // 3. CompactDispatchBar Carbon §5.2 contract
  const dispatchSrc = sources.get('CompactDispatchBar.tsx')!
  for (const tid of [
    'data-testid="compact-dispatch-bar"',
    'data-testid="compact-dispatch-goal"',
    'data-testid="compact-dispatch-repo"',
    'data-testid="compact-dispatch-node"',
    'data-testid="compact-dispatch-agent"',
    'data-testid="compact-dispatch-submit"',
  ]) {
    assert.ok(dispatchSrc.includes(tid), `CompactDispatchBar must include ${tid}`)
  }
  assert.ok(dispatchSrc.includes('export function useDispatchOptions('), 'CompactDispatchBar must export useDispatchOptions')

  // 4. MatterTimeline & InspectorPane contracts
  const timelineSrc = sources.get('MatterTimeline.tsx')!
  assert.ok(timelineSrc.includes('export function KbBindingBar('), 'MatterTimeline must export KbBindingBar')
  assert.ok(timelineSrc.includes('showKbBar'), 'MatterTimeline must support showKbBar prop')
  assert.ok(timelineSrc.includes('refreshTick'), 'MatterTimeline must support refreshTick prop')

  const inspectorSrc = sources.get('InspectorPane.tsx')!
  assert.ok(inspectorSrc.includes('function EventInspector('), 'InspectorPane must implement EventInspector')
  assert.ok(inspectorSrc.includes("selection.kind === 'event'"), 'InspectorPane must render EventInspector for event selection')
  assert.ok(inspectorSrc.includes('activeMatterId != null'), 'InspectorPane must guard against duplicate MatterTimeline')

  // 5. Security & tone red lines across new/modified #124 files
  const newOrFocusedFiles = [
    'matter-detail.ts',
    'CompactDispatchBar.tsx',
    'MatterDetailView.tsx',
    'MatterTimeline.tsx',
    'WorkbenchShell.tsx',
    'InspectorPane.tsx',
    'App.tsx',
  ] as const
  for (const name of newOrFocusedFiles) {
    const src = sources.get(name)!
    assert.equal(src.includes('\u4e3b\u4eba'), false, `${name} must not contain banned honorific`)
    assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${name} must not inject raw HTML`)
    assert.equal(/<iframe[\s>]/i.test(src), false, `${name} must not embed iframes`)
    assert.equal(/<a[\s>]/.test(src), false, `${name} must not render raw <a> links`)
  }
})

test('Issue #136: groupMattersByPosture orders wait_me → wait_them → in_progress → paused → settled and omits empty buckets', () => {
  const now = 1_750_000_000_000
  const matters: Matter[] = [
    makeMatter({ id: '1', title: '先搁着的旧事', status: 'paused', last_activity_at: now - 1_000 }),
    makeMatter({ id: '2', title: '进行中但无等待', status: 'active', waiting_on: null, wait_me_count: 0, wait_them_count: 0, last_activity_at: now - 2_000 }),
    makeMatter({ id: '3', title: '等对方发报价', status: 'active', waiting_on: 'them', wait_me_count: 0, wait_them_count: 1, wait_since: now - 3 * 86_400_000, last_activity_at: now - 3_000 }),
    makeMatter({ id: '4', title: '等你回又等对方', status: 'active', waiting_on: 'both', wait_me_count: 2, wait_them_count: 1, last_activity_at: now - 5_000 }),
    makeMatter({ id: '5', title: '等你拍板的新事', status: 'active', waiting_on: 'me', wait_me_count: 1, wait_them_count: 0, last_activity_at: now - 500 }),
    makeMatter({ id: '6', title: '已放下的事', status: 'dropped', last_activity_at: now - 10_000 }),
  ]

  const sections = groupMattersByPosture(matters)
  assert.deepEqual(
    sections.map((s) => s.key),
    ['wait_me', 'wait_them', 'in_progress', 'paused', 'settled'],
  )
  assert.deepEqual(sections[0]!.items.map((m) => m.id), ['5', '4'], 'wait_me sorted by last_activity_at desc')
  assert.deepEqual(sections[1]!.items.map((m) => m.id), ['3'])
  assert.deepEqual(sections[2]!.items.map((m) => m.id), ['2'])
  assert.deepEqual(sections[3]!.items.map((m) => m.id), ['1'])
  assert.deepEqual(sections[4]!.items.map((m) => m.id), ['6'])

  // Empty buckets must be omitted
  const onlyWaitThem = groupMattersByPosture([matters[2]!])
  assert.deepEqual(onlyWaitThem.map((s) => s.key), ['wait_them'])
})

test('Issue #136: formatMatterFollowupMeta formats wait counts, wait duration, and activity timestamps cleanly', () => {
  const now = 1_750_000_000_000
  const both = formatMatterFollowupMeta(
    makeMatter({
      wait_me_count: 2,
      wait_them_count: 1,
      wait_since: now - 2 * 86_400_000,
      last_activity_at: now - 86_400_000,
    }),
    now,
  )
  assert.equal(both.waitMe, 2)
  assert.equal(both.waitThem, 1)
  assert.equal(both.waitDurationLabel, '已等 2 天')
  assert.equal(both.activityLabel, '1 天前动静')
  assert.equal(both.compactSummary, '等你 2 · 等对方 1 · 1 天前动静')

  const waitThem = formatMatterFollowupMeta(
    makeMatter({
      wait_me_count: 0,
      wait_them_count: 1,
      wait_since: now - 3 * 86_400_000,
      last_activity_at: now - 5 * 3_600_000,
    }),
    now,
  )
  assert.equal(waitThem.compactSummary, '等对方 1（已等 3 天） · 5 小时前动静')
})

test('Issue #136: WorkView & MatterDetailView include all new data-testids and obey PD-02/PD-03 guardrails', () => {
  const workSrc = readTree(path.join(webSrc, 'views/WorkView.tsx'), path.join(webSrc, 'views/work'))
  const detailSrc = readFileSync(path.join(webSrc, 'components/MatterDetailView.tsx'), 'utf8')

  for (const tid of [
    'data-testid="work-tidy-now-btn"',
    'data-testid="work-tidy-summary-banner"',
    'data-testid={`matter-section-${sec.key}`}',
    'data-testid={`matter-wait-badge-${m.id}`}',
    'data-testid={`matter-undo-auto-${m.id}`}',
    'data-testid={`matter-drop-${m.id}`}',
    'data-testid={`matter-card-${m.id}`}',
    'data-testid="work-events-section"',
    'data-testid="events-filter-open"',
    'data-testid="events-filter-all"',
    'data-testid={`event-watch-${ev.id}`}',
  ]) {
    assert.ok(workSrc.includes(tid), `WorkView must include ${tid}`)
  }

  for (const tid of [
    'data-testid="matter-followup-posture"',
    'data-testid="matter-wait-me-list"',
    'data-testid="matter-wait-them-list"',
    'data-testid="matter-status-dropped"',
    'data-testid="matter-detail-undo-auto"',
  ]) {
    assert.ok(detailSrc.includes(tid), `MatterDetailView must include ${tid}`)
  }

  for (const [name, src] of [['WorkView.tsx', workSrc], ['MatterDetailView.tsx', detailSrc]] as const) {
    assert.equal(src.includes('\u4e3b\u4eba'), false, `${name} must not contain banned honorific`)
    assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${name} must not inject raw HTML`)
    assert.equal(/progress-bar|完成率|优先级/.test(src), false, `${name} must not contain heavy kanban/KPI terms`)
  }
})

// ── #160: 主线 as a Project ──

test('groupMattersByMainline folds 子事 under their mainline, counts threads by mainline, and leaves the rest loose', () => {
  const matters = [
    makeMatter({ id: '1', title: '蓝鲸平台项目', last_activity_at: 100 }),
    makeMatter({ id: '2', title: '接口联调', parent_id: 1, last_activity_at: 500 }),
    makeMatter({ id: '3', title: '鉴权字段', parent_id: 1, last_activity_at: 300 }),
    makeMatter({ id: '4', title: '机房采购预算', last_activity_at: 400 }),
    // its mainline isn't in the list (closed / filtered): loose, not lost
    makeMatter({ id: '5', title: '孤儿子事', parent_id: 99, last_activity_at: 200 }),
    makeMatter({ id: '6', title: '年会筹备', last_activity_at: 50 }),
    makeMatter({ id: '7', title: '场地预订', parent_id: 6, last_activity_at: 60 }),
  ]
  const threads = [
    makeThread({ id: 'a', matter_id: 2, mainline_id: 1, last_item_at: 900 }),
    makeThread({ id: 'b', matter_id: 1, mainline_id: 1, last_item_at: 10 }),
    // optimistic move: the hub hasn't said its mainline yet
    makeThread({ id: 'c', matter_id: 3, mainline_id: undefined, last_item_at: 20 }),
    makeThread({ id: 'd', matter_id: 2, mainline_id: 1, status: 'archived', last_item_at: 5000 }),
    makeThread({ id: 'e', matter_id: 4, mainline_id: 4, last_item_at: 30 }),
  ]
  const g = groupMattersByMainline(matters, threads)
  assert.deepEqual(g.projects.map((p) => p.main.id), ['1', '6'], 'most recent Project first (thread activity counts)')
  assert.deepEqual(g.projects[0]!.children.map((c) => c.id), ['2', '3'])
  assert.equal(g.projects[0]!.threadCount, 3, 'archived threads are not counted')
  assert.equal(g.projects[0]!.latest, 900)
  assert.equal(g.projects[1]!.threadCount, 0)
  assert.deepEqual(g.loose.map((m) => m.id), ['4', '5'])
})

test('buildMatterPickerGroups lists open matters mainline-first and never offers a personal matter to a work thread', () => {
  const matters = [
    makeMatter({ id: '1', title: '蓝鲸平台项目', last_activity_at: 100 }),
    makeMatter({ id: '2', title: '接口联调', parent_id: 1, last_activity_at: 500 }),
    makeMatter({ id: '3', title: '办完的子事', parent_id: 1, status: 'done' }),
    makeMatter({ id: '4', title: '看房', domain: 'personal', last_activity_at: 900 }),
    makeMatter({ id: '5', title: '旧主线', status: 'dropped' }),
  ]
  const work = buildMatterPickerGroups(matters, 'work')
  assert.deepEqual(work.map((g) => g.mainId), [1])
  assert.deepEqual(work[0]!.options, [
    { id: 1, label: '蓝鲸平台项目', child: false },
    { id: 2, label: '接口联调', child: true },
  ])
  const personal = buildMatterPickerGroups(matters, 'personal')
  assert.deepEqual(personal.map((g) => g.mainId), [4, 1], 'a personal thread may go under work matters too')
})

test('#160 surfaces: 办事 folds by mainline, chat header can refile a thread, and sidebar uses explicit Projects', () => {
  const tab = readFileSync(path.join(webSrc, 'views/work/MattersTab.tsx'), 'utf8')
  assert.match(tab, /MainlineProjects/)
  assert.match(tab, /usePersistedBool\(WORK_MATTERS_BY_MAINLINE_KEY, true\)/)
  const projects = readFileSync(path.join(webSrc, 'views/work/MainlineProjects.tsx'), 'utf8')
  assert.match(projects, /op: 'attach'/)
  assert.match(projects, /op: 'detach'/)
  assert.match(projects, /w5\.createMatter/)
  assert.match(projects, /onNewMatterThread/)
  const picker = readFileSync(path.join(webSrc, 'views/chat/ThreadMatterPicker.tsx'), 'utf8')
  assert.match(picker, /patchThread\(thread\.id, \{ matter_id: next \}\)/)
  assert.match(readFileSync(path.join(webSrc, 'views/ChatView.tsx'), 'utf8'), /<ThreadMatterPicker /)
  assert.match(readFileSync(path.join(webSrc, 'shell/workbench/WorkbenchSidebar.tsx'), 'utf8'), /sidebar-projects-section/)
})
