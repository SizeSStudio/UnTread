// Unit, SSR smoke, and static guardrail tests for Wave 3 Reusable Kanban Board & Plan DAG UI
// (KanbanBoard.tsx, PlanDagView.tsx, MattersTab.tsx, TasksTab.tsx, KbWorkbenchPanel.tsx).
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { after, before, describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { createServer, type ViteDevServer } from 'vite'
import type { Matter, Task } from '../../../protocol/api/entities.ts'
import type { KbBoardClaim } from '../../../protocol/api/itself.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webRoot = path.resolve(here, '..')
const webSrc = path.join(webRoot, 'src')
const readWeb = (rel: string) => readFileSync(path.join(webRoot, rel), 'utf8')
const BANNED_TERM = '\u4e3b\u4eba'

function makeMatter(over: Partial<Matter> = {}): Matter {
  return {
    id: '1',
    title: '示例事项',
    domain: 'work',
    lane: null,
    status: 'active',
    close_condition: null,
    keys: [],
    parent_id: null,
    merged_into: null,
    paused_at: null,
    last_activity_at: 1_750_000_000_000,
    opened_at: 1_749_900_000_000,
    closed_at: null,
    reviewed_at: null,
    ...over,
  }
}

function makeTask(over: Partial<Task> = {}): Task {
  return {
    id: 't-1',
    origin_lane: 'console:main',
    goal: '完成模块重构',
    status: 'queued',
    repo: '/tmp/demo/repo',
    node: 'local',
    agent: 'codex',
    attempt: 1,
    turn: 0,
    quota_until: null,
    result: null,
    diff_blob: null,
    error: null,
    matter_id: null,
    started: null,
    ended: null,
    ts: 1_750_000_000_000,
    ...over,
  }
}

describe('KanbanBoard & PlanDagView runtime logic and SSR smoke tests', () => {
  let server: ViteDevServer
  let kanbanMod: Record<string, any>
  let dagMod: Record<string, any>
  let mattersMod: Record<string, any>
  let tasksMod: Record<string, any>
  let kbMod: Record<string, any>

  before(async () => {
    server = await createServer({
      root: webRoot,
      configFile: false,
      appType: 'custom',
      logLevel: 'silent',
      optimizeDeps: { noDiscovery: true },
      server: { middlewareMode: true, hmr: false, watch: null },
    })
    kanbanMod = await server.ssrLoadModule('/src/components/board/KanbanBoard.tsx')
    dagMod = await server.ssrLoadModule('/src/components/board/PlanDagView.tsx')
    mattersMod = await server.ssrLoadModule('/src/views/work/MattersTab.tsx')
    tasksMod = await server.ssrLoadModule('/src/views/work/TasksTab.tsx')
    kbMod = await server.ssrLoadModule('/src/components/KbWorkbenchPanel.tsx')
  })

  after(async () => {
    await server?.close()
  })

  it('KanbanBoard fold state, optimistic move, revert, and server reconciliation work deterministically', () => {
    const cols = [
      { id: 'todo', label: '待办' },
      { id: 'doing', label: '进行中' },
      { id: 'done', label: '已完成', defaultFolded: true },
    ]
    assert.equal(kanbanMod.isColumnFolded(cols[0], {}), false)
    assert.equal(kanbanMod.isColumnFolded(cols[2], {}), true)

    const toggled = kanbanMod.toggleColumnFold(cols[2], {})
    assert.equal(kanbanMod.isColumnFolded(cols[2], toggled), false)
    const toggledBack = kanbanMod.toggleColumnFold(cols[2], toggled)
    assert.equal(kanbanMod.isColumnFolded(cols[2], toggledBack), true)

    const items = [
      { id: 'a', col: 'todo' },
      { id: 'b', col: 'doing' },
    ]
    let ov = kanbanMod.applyOptimisticMove({}, 'a', 'done', 'todo')
    assert.equal(kanbanMod.resolveEffectiveColumn('a', 'todo', ov), 'done')

    const grouped = kanbanMod.groupKanbanItems(
      cols,
      items,
      (x: { id: string }) => x.id,
      (x: { col: string }) => x.col,
      ov,
    )
    assert.deepEqual(grouped.get('todo')?.map((x: { id: string }) => x.id), [])
    assert.deepEqual(grouped.get('done')?.map((x: { id: string }) => x.id), ['a'])

    // Server refusal reverts immediately
    const reverted = kanbanMod.revertOptimisticMove(ov, 'a')
    assert.equal(kanbanMod.resolveEffectiveColumn('a', 'todo', reverted), 'todo')

    // Settled override stays until backing item reflects server change, then drops cleanly
    ov = kanbanMod.settleOptimisticMove(ov, 'a')
    const keptBeforeSync = kanbanMod.reconcileOptimisticMoves(
      ov,
      items,
      (x: { id: string }) => x.id,
      (x: { col: string }) => x.col,
    )
    assert.equal(kanbanMod.resolveEffectiveColumn('a', 'todo', keptBeforeSync), 'done')

    const syncedItems = [
      { id: 'a', col: 'done' },
      { id: 'b', col: 'doing' },
    ]
    const cleared = kanbanMod.reconcileOptimisticMoves(
      keptBeforeSync,
      syncedItems,
      (x: { id: string }) => x.id,
      (x: { col: string }) => x.col,
    )
    assert.deepEqual(cleared, {})
  })

  it('PlanDagView computes topological step columns, critical path, curved Bezier edges, and breaks cycles safely', () => {
    // Diamond + deeper branch: e -> b -> d (3 steps) + a -> b, a -> c -> d
    const nodes = [
      { id: 'a', title: '需求拆解', status: '已完成', statusTone: 'ok', dependsOn: [] },
      { id: 'e', title: '前置调研', status: '已完成', statusTone: 'ok', dependsOn: [] },
      { id: 'f', title: '接口设计', status: '执行中', statusTone: 'accent', dependsOn: ['e'] },
      { id: 'b', title: '后端实现', status: '排队', statusTone: 'neutral', dependsOn: ['a', 'f'] },
      { id: 'c', title: '前端骨架', status: '执行中', statusTone: 'accent', dependsOn: ['a'] },
      { id: 'd', title: '联调验收', status: '排队', statusTone: 'neutral', dependsOn: ['b', 'c'] },
    ]

    const layout = dagMod.computeDagLayout(nodes)
    assert.equal(layout.columns.length, 4)
    assert.deepEqual(layout.columns[0], ['a', 'e'])
    assert.deepEqual(layout.columns[1], ['f', 'c'])
    assert.deepEqual(layout.columns[2], ['b'])
    assert.deepEqual(layout.columns[3], ['d'])

    // Critical path runs along the deepest 4-step chain: e -> f -> b -> d
    assert.deepEqual([...layout.criticalNodes].sort(), ['b', 'd', 'e', 'f'])
    assert.equal(layout.criticalEdges.has('e->f'), true)
    assert.equal(layout.criticalEdges.has('f->b'), true)
    assert.equal(layout.criticalEdges.has('b->d'), true)
    assert.equal(layout.criticalEdges.has('a->c'), false)

    // Every edge uses cubic Bezier SVG path syntax
    assert.equal(layout.edges.length, 6)
    for (const edge of layout.edges) {
      assert.match(edge.path, /^M\s+[\d.-]+\s+[\d.-]+\s+C\s+/)
      assert.equal(edge.backward, false)
    }

    // Disconnected nodes sit in step 0 with zero edges and no false critical path accent
    const flat = dagMod.computeDagLayout([
      { id: 'x', title: '独立 A', status: '进行中', statusTone: 'accent', dependsOn: [] },
      { id: 'y', title: '独立 B', status: '进行中', statusTone: 'accent', dependsOn: [] },
    ])
    assert.equal(flat.columns.length, 1)
    assert.equal(flat.edges.length, 0)
    assert.equal(flat.criticalNodes.size, 0)

    // Cyclic input terminates gracefully without throwing
    const cyclic = dagMod.computeDagLayout([
      { id: 'c1', title: '环1', status: '排队', statusTone: 'neutral', dependsOn: ['c2'] },
      { id: 'c2', title: '环2', status: '排队', statusTone: 'neutral', dependsOn: ['c1'] },
    ])
    assert.equal(cyclic.positions.size, 2)
  })

  it('PlanDagView shape-signature memoization skips re-layout on live title/subtitle/badge/status updates', () => {
    const initial = [
      { id: 'n1', title: '步骤一', subtitle: '运行 12s', status: '执行中', statusTone: 'accent', dependsOn: [], badge: 'codex' },
      { id: 'n2', title: '步骤二', subtitle: '排队中', status: '排队', statusTone: 'neutral', dependsOn: ['n1'], badge: 'claude' },
    ]
    const cache1 = dagMod.memoizeDagLayout(null, initial)

    // Live timer/title/badge/status mutation without topology change -> exact same cached layout reference!
    const liveUpdated = [
      { id: 'n1', title: '步骤一（已更新）', subtitle: '运行 48s', status: '已完成', statusTone: 'ok', dependsOn: [], badge: 'agy' },
      { id: 'n2', title: '步骤二（执行中）', subtitle: '运行 3s', status: '执行中', statusTone: 'accent', dependsOn: ['n1'], badge: '作战室' },
    ]
    const cache2 = dagMod.memoizeDagLayout(cache1, liveUpdated)
    assert.equal(cache2.shape, cache1.shape)
    assert.equal(cache2.layout, cache1.layout, 'live label/badge updates must preserve memoized layout reference')

    // Adding a new dependency edge changes shape and triggers re-layout
    const topologyChanged = [
      ...liveUpdated,
      { id: 'n3', title: '步骤三', status: '排队', statusTone: 'neutral', dependsOn: ['n2'] },
    ]
    const cache3 = dagMod.memoizeDagLayout(cache2, topologyChanged)
    assert.notEqual(cache3.shape, cache2.shape)
    assert.notEqual(cache3.layout, cache2.layout)
    assert.equal(cache3.layout.columns.length, 3)
  })

  it('PlanDagView wouldCreateCycle rejects self-loops, direct 2-cycles, and transitive 3-cycles while allowing valid DAG edges', () => {
    const nodes = [
      { id: 'a', dependsOn: [] },
      { id: 'b', dependsOn: ['a'] },
      { id: 'c', dependsOn: ['b'] },
      { id: 'd', dependsOn: [] },
    ]
    assert.equal(dagMod.wouldCreateCycle(nodes, 'a', 'a'), true, 'self-loop must be rejected')
    assert.equal(dagMod.wouldCreateCycle(nodes, 'b', 'a'), true, 'direct 2-cycle must be rejected')
    assert.equal(dagMod.wouldCreateCycle(nodes, 'c', 'a'), true, 'transitive 3-cycle must be rejected')
    assert.equal(dagMod.wouldCreateCycle(nodes, 'a', 'c'), false, 'forward transitive edge is valid')
    assert.equal(dagMod.wouldCreateCycle(nodes, 'd', 'c'), false, 'parallel branch merge is valid')
  })

  it('MattersTab, TasksTab, and KbWorkbenchPanel stage inference and fallback helpers cover every state', () => {
    // Matters stage inference
    assert.equal(mattersMod.inferMatterBoardStage(makeMatter({ board_stage: 'review', status: 'active' })), 'review')
    assert.equal(mattersMod.inferMatterBoardStage(makeMatter({ status: 'paused' })), 'paused')
    assert.equal(mattersMod.inferMatterBoardStage(makeMatter({ status: 'done' })), 'done')
    assert.equal(mattersMod.inferMatterBoardStage(makeMatter({ status: 'dropped' })), 'done')
    assert.equal(mattersMod.inferMatterBoardStage(makeMatter({ status: 'closing' })), 'review')
    assert.equal(mattersMod.inferMatterBoardStage(makeMatter({ status: 'active', waiting_on: 'them' })), 'waiting')
    assert.equal(mattersMod.inferMatterBoardStage(makeMatter({ status: 'open' })), 'triage')
    assert.equal(mattersMod.inferMatterBoardStage(makeMatter({ status: 'active' })), 'active')
    assert.equal(mattersMod.fallbackMatterStatusForStage('paused'), 'paused')
    assert.equal(mattersMod.fallbackMatterStatusForStage('review'), 'closing')
    assert.equal(mattersMod.fallbackMatterStatusForStage('done'), 'done')
    assert.deepEqual(
      mattersMod.MATTER_BOARD_COLUMNS.filter((c: { defaultFolded?: boolean }) => c.defaultFolded).map((c: { id: string }) => c.id),
      ['paused', 'done'],
    )

    // Tasks column inference & PATCH payloads
    assert.equal(tasksMod.inferTaskBoardColumn(makeTask({ status: 'queued' })), 'queued')
    assert.equal(tasksMod.inferTaskBoardColumn(makeTask({ status: 'running' })), 'running')
    assert.equal(tasksMod.inferTaskBoardColumn(makeTask({ status: 'running', review_state: 'in_review' })), 'in_review')
    assert.equal(tasksMod.inferTaskBoardColumn(makeTask({ status: 'interrupted' })), 'waiting')
    assert.equal(tasksMod.inferTaskBoardColumn(makeTask({ status: 'waiting_node' })), 'waiting')
    assert.equal(tasksMod.inferTaskBoardColumn(makeTask({ status: 'running', waiting_approval: 'ap-1' })), 'waiting')
    assert.equal(tasksMod.inferTaskBoardColumn(makeTask({ status: 'done' })), 'done')
    assert.equal(tasksMod.inferTaskBoardColumn(makeTask({ status: 'failed' })), 'failed_cancelled')
    assert.equal(tasksMod.inferTaskBoardColumn(makeTask({ status: 'cancelled' })), 'failed_cancelled')
    assert.deepEqual(tasksMod.taskPatchForBoardColumn(makeTask({ status: 'running' }), 'in_review'), { review_state: 'in_review' })
    assert.deepEqual(tasksMod.taskPatchForBoardColumn(makeTask({ status: 'done' }), 'in_review'), { status: 'waiting', review_state: 'in_review' })
    assert.deepEqual(tasksMod.taskPatchForBoardColumn(makeTask({ status: 'running' }), 'done'), { status: 'done', review_state: 'approved' })
    assert.deepEqual(
      tasksMod.TASK_BOARD_COLUMNS.filter((c: { defaultFolded?: boolean }) => c.defaultFolded).map((c: { id: string }) => c.id),
      ['failed_cancelled'],
    )
    assert.equal(tasksMod.areAllExecutorsHealthy([]), true)
    assert.equal(
      tasksMod.areAllExecutorsHealthy([
        { id: 'local', name: 'local', status: 'online', agents: [{ kind: 'codex' }], agent_probes: [{ kind: 'codex', available: true }] },
      ]),
      true,
    )
    assert.equal(
      tasksMod.areAllExecutorsHealthy([
        { id: 'local', name: 'local', status: 'offline', agents: [], agent_probes: [] },
      ]),
      false,
    )
    assert.equal(
      tasksMod.areAllExecutorsHealthy([
        { id: 'local', name: 'local', status: 'online', agents: [], agent_probes: [{ kind: 'claude', available: false, reason: 'missing' }] },
      ]),
      false,
    )

    // KB Governance board mapping & legacy kb_claims markdown fallback parser
    const sampleClaims: Pick<KbBoardClaim, 'stage' | 'kb_status'>[] = [
      { stage: 'inbox', kb_status: 'hypothesis' },
      { stage: 'active', kb_status: 'active' },
      { stage: 'disputed', kb_status: 'disputed' },
      { stage: 'verified', kb_status: 'verified' },
      { stage: 'rejected', kb_status: 'rejected' },
      { stage: 'superseded', kb_status: 'superseded' },
      { stage: 'archived', kb_status: 'archived' },
    ]
    assert.deepEqual(
      sampleClaims.map((c) => kbMod.inferKbBoardColumn(c)),
      ['inbox', 'active', 'disputed', 'verified', 'rejected', 'archived', 'archived'],
    )
    const parsed = kbMod.parseKbClaimsFallback([
      '- [ACTIVE] **缓存策略** (ent:repo:demo, 2026-04-12): 默认开启本地 LRU 缓存',
      '- [DISPUTED] **认证方案** (work:main, -): OAuth 与本地签名方案存在分歧',
      '- [SUPERSEDED] **旧部署脚本** (ent:repo:demo, 2026-01-05): 使用手动复制部署 → _已升级为自动回滚_',
      '- [REJECTED] **废弃端口** (work:main, 2026-02-01): 监听 9999 端口',
    ].join('\n'))
    assert.equal(parsed.length, 4)
    assert.equal(parsed[0].stage, 'active')
    assert.equal(parsed[0].entity_id, 'ent:repo:demo')
    assert.equal(parsed[1].stage, 'disputed')
    assert.equal(parsed[2].stage, 'superseded')
    assert.equal(parsed[2].superseded_by, '已升级为自动回滚')
    assert.equal(parsed[3].stage, 'rejected')
  })

  it('KanbanBoard and PlanDagView render clean semantic SSR markup with collapsible rails, quick-move, and SVG Bezier arrows', () => {
    const kanbanHtml = renderToStaticMarkup(
      React.createElement(kanbanMod.KanbanBoard, {
        boardId: 'demo',
        columns: [
          { id: 'active', label: '推进中', tone: 'accent' },
          { id: 'paused', label: '先搁着', tone: 'warn', defaultFolded: true },
        ],
        items: [
          { id: 'm1', col: 'active', title: '梳理需求' },
          { id: 'm2', col: 'paused', title: '暂缓调研' },
        ],
        getItemId: (x: { id: string }) => x.id,
        getColumnId: (x: { col: string }) => x.col,
        onMoveItem: () => ({ ok: true }),
        renderCard: (x: { title: string }) => React.createElement('span', null, x.title),
      }),
    )
    assert.ok(kanbanHtml.includes('data-testid="kanban-board-demo"'))
    assert.ok(kanbanHtml.includes('data-testid="kanban-col-demo-paused"'))
    assert.ok(kanbanHtml.includes('data-folded="true"'))
    assert.ok(kanbanHtml.includes('writing-mode:vertical-rl'))
    assert.ok(kanbanHtml.includes('data-testid="kanban-quick-move-demo-m1"'))

    const dagHtml = renderToStaticMarkup(
      React.createElement(dagMod.PlanDagView, {
        viewId: 'demo',
        nodes: [
          { id: 't1', title: '第一步', status: '已完成', statusTone: 'ok', dependsOn: [] },
          { id: 't2', title: '第二步', status: '执行中', statusTone: 'accent', dependsOn: ['t1'] },
        ],
        onAddDependency: () => ({ ok: true }),
        onRemoveDependency: () => ({ ok: true }),
      }),
    )
    assert.ok(dagHtml.includes('data-testid="plan-dag-demo"'))
    assert.ok(dagHtml.includes('data-testid="dag-connect-toggle-demo"'))
    assert.ok(dagHtml.includes('data-testid="dag-edge-demo-t1-t2"'))
    assert.ok(dagHtml.includes('marker-end="url(#'))
    assert.ok(dagHtml.includes('关键路径 2 步'))
  })
})

describe('Wave 3 Kanban Board & Plan DAG static contracts, API wiring, and security guardrails', () => {
  const kanbanSrc = readWeb('src/components/board/KanbanBoard.tsx')
  const dagSrc = readWeb('src/components/board/PlanDagView.tsx')
  const mattersSrc = readWeb('src/views/work/MattersTab.tsx')
  const tasksSrc = readWeb('src/views/work/TasksTab.tsx')
  const kbSrc = readWeb('src/components/KbWorkbenchPanel.tsx')
  const jobsMemSrc = readWeb('src/views/settings/JobsMemoryPane.tsx')

  it('wires all three surfaces to their protocol APIs through the w5 write queue with graceful fallbacks', () => {
    // MattersTab: List | Board | Plan switcher, w5.patchMatterStage + w5.regroup fallback, legacy testids intact
    assert.ok(mattersSrc.includes('data-testid="matters-view-switcher"'))
    assert.ok(mattersSrc.includes('w5.patchMatterStage('))
    assert.ok(mattersSrc.includes('w5.regroup('))
    assert.ok(mattersSrc.includes('<KanbanBoard'))
    assert.ok(mattersSrc.includes('<PlanDagView'))
    assert.ok(mattersSrc.includes('data-testid="work-matters-by-mainline"'))

    // TasksTab: List | Board | Plan (DAG) switcher, w5.patchTask for status & depends_on, legacy testids intact
    assert.ok(tasksSrc.includes('data-testid="tasks-view-switcher"'))
    assert.ok(tasksSrc.includes('w5.patchTask('))
    assert.ok(tasksSrc.includes('depends_on: nextDeps'))
    assert.ok(tasksSrc.includes('<KanbanBoard'))
    assert.ok(tasksSrc.includes('<PlanDagView'))
    assert.ok(tasksSrc.includes('data-testid="tasks-dispatch-toggle"'))

    // KbWorkbenchPanel: 治理看板 mode, GET /api/v1/memory/kb-board + kb_claims fallback, w5.kbClaimStage, preview modal
    assert.ok(kbSrc.includes('data-testid={`kb-mode-${t.id}`}'))
    assert.ok(kbSrc.includes("{ id: 'board', label: '治理看板' }"))
    assert.ok(kbSrc.includes("'/api/v1/memory/kb-board'"))
    assert.ok(kbSrc.includes('w5.kbClaimStage('))
    assert.ok(kbSrc.includes('<KanbanBoard'))
    assert.ok(kbSrc.includes('data-testid="kb-claim-preview-modal"'))

    // Wave 0-B security: no bare 'personal'/'work' mount values in JobsMemoryPane and no external 17842 inspector popup button
    assert.ok(jobsMemSrc.includes('<option value="work:main">'))
    assert.ok(jobsMemSrc.includes('<option value="study:personal">'))
    assert.equal(jobsMemSrc.includes('<option value="personal">'), false)
    assert.equal(jobsMemSrc.includes('<option value="work">'), false)
    assert.equal(jobsMemSrc.includes('openInspector'), false)
    assert.equal(jobsMemSrc.includes('kb-open-inspector'), false)
    assert.equal(kbSrc.includes('openInspector'), false)
    assert.equal(kbSrc.includes('reflect-kb-inspector'), false)
  })

  it('uses UnTread CSS tokens (no hardcoded hex/rgb colors) and enforces zero raw HTML or banned terms', () => {
    const files: readonly [string, string][] = [
      ['KanbanBoard.tsx', kanbanSrc],
      ['PlanDagView.tsx', dagSrc],
      ['MattersTab.tsx', mattersSrc],
      ['TasksTab.tsx', tasksSrc],
      ['KbWorkbenchPanel.tsx', kbSrc],
    ]
    for (const [name, src] of files) {
      assert.equal(src.includes(BANNED_TERM), false, `${name} must not contain banned honorific`)
      assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${name} must not inject raw HTML`)
      assert.equal(/<iframe[\s>]/i.test(src), false, `${name} must not embed iframes`)
      assert.equal(/<a[\s>]/.test(src), false, `${name} must not render raw <a> links`)
      assert.equal(/<img\b[^>]*https?:\/\//i.test(src), false, `${name} must not load remote images`)
      assert.equal(
        /(?:bg-\[#|text-\[#|border-\[#|fill=["']#|stroke=["']#|color:\s*#|background(?:-color)?:\s*#)/i.test(src),
        false,
        `${name} must use UnTread CSS tokens instead of hardcoded hex colors`,
      )
    }
    for (const [name, src] of [['MattersTab.tsx', mattersSrc], ['TasksTab.tsx', tasksSrc]] as const) {
      assert.equal(/progress-bar|完成率|优先级/.test(src), false, `${name} must obey PD-02/PD-03 guardrails`)
    }
  })
})
