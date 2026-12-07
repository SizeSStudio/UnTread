// Unit & static guardrail tests for Issue #189 (PD-05 Specialists sidebar section & ChatView header).
// Fictional data only.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Approval, Run, Thread } from '../../../protocol/api/entities.ts'
import {
  isSpecialistThread,
  parseSpecialistsFromForm,
  partitionSidebarItems,
  type SpecialistProfile,
} from '../src/lib/sidebar-topology.ts'

const webSrc = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../src')

function makeThread(over: Partial<Thread> = {}): Thread {
  return {
    id: 'th-1',
    lane: 'console:t:th-1',
    kind: 'general',
    domain: 'work',
    title: '普通讨论',
    matter_id: null,
    task_id: null,
    specialist_id: null,
    status: 'open',
    pinned: false,
    created_at: 1000,
    last_item_at: 1000,
    mainline_id: null,
    ...over,
  }
}

function makeRun(over: Partial<Run> = {}): Run {
  return {
    id: 'r-1',
    lane: 'console:t:th-sp-1',
    role: 'main',
    tier: 'work',
    model: 'demo',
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
    kind: 'glance',
    status: 'pending',
    origin_lane: 'console:t:th-sp-1',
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

test('parseSpecialistsFromForm extracts enabled specialists with safe defaults and skips disabled/malformed items', () => {
  const parsed = parseSpecialistsFromForm({
    values: {
      specialists: [
        {
          id: 'compliance-auditor',
          name: '合规审计官',
          description: '只读核查合规边界',
          instructions: 'agent-home/specialists/compliance-auditor.md',
        },
        {
          id: 'article-reviewer',
          name: '文章审校官',
          description: '审校论据与措辞',
          instructions: '逐段检查',
          domain: 'personal',
          readonly: false,
          tier: 'expert',
          agent: 'claude',
          mcp_servers: ['docs_ro'],
          enabled: true,
        },
        {
          id: 'disabled-one',
          name: '停用角色',
          description: '不应露出',
          enabled: false,
        },
        {
          id: '',
          name: '无效角色',
        },
      ],
    },
  })

  assert.equal(parsed.length, 2)
  assert.deepEqual(parsed[0], {
    id: 'compliance-auditor',
    name: '合规审计官',
    description: '只读核查合规边界',
    domain: 'work',
    readonly: true,
    mcp_servers: [],
    enabled: true,
  })
  assert.equal(parsed[1]!.id, 'article-reviewer')
  assert.equal(parsed[1]!.domain, 'personal')
  assert.equal(parsed[1]!.readonly, false)
  assert.equal(parsed[1]!.tier, 'expert')
  assert.equal(parsed[1]!.agent, 'claude')
  assert.deepEqual(parsed[1]!.mcp_servers, ['docs_ro'])
  assert.deepEqual(parseSpecialistsFromForm(null), [])
})

test('partitionSidebarItems isolates specialist threads from topicThreads and computes status lights & query filtering', () => {
  const specialists: SpecialistProfile[] = [
    {
      id: 'compliance-auditor',
      name: '合规审计官',
      description: '审查红线与隐私边界',
      domain: 'work',
      readonly: true,
      mcp_servers: [],
      enabled: true,
    },
    {
      id: 'article-reviewer',
      name: '文章审校官',
      description: '校对论证与表达',
      domain: 'work',
      readonly: true,
      mcp_servers: [],
      enabled: true,
    },
  ]

  const threads: Thread[] = [
    makeThread({ id: 'th-main', lane: 'console:main', domain: 'personal', title: null, last_item_at: 9000 }),
    makeThread({ id: 'th-topic', lane: 'console:t:th-topic', title: '普通话题', last_item_at: 5000 }),
    makeThread({
      id: 'th-sp-old',
      lane: 'console:t:th-sp-old',
      title: '合规审计官（旧）',
      specialist_id: 'compliance-auditor',
      last_item_at: 3000,
    }),
    makeThread({
      id: 'th-sp-latest',
      lane: 'console:t:th-sp-latest',
      title: '合规审计官',
      specialist_id: 'compliance-auditor',
      last_item_at: 7000,
    }),
    makeThread({
      id: 'th-sp-orphan',
      lane: 'console:t:th-sp-orphan',
      title: '历史已停用幕僚会话',
      specialist_id: 'retired-specialist',
      last_item_at: 4000,
    }),
    makeThread({
      id: 'th-sp-arch',
      lane: 'console:t:th-sp-arch',
      title: '已归档专项会话',
      specialist_id: 'compliance-auditor',
      status: 'archived',
      last_item_at: 2000,
    }),
  ]

  assert.equal(isSpecialistThread(threads[2]!), true)
  assert.equal(isSpecialistThread(threads[1]!), false)

  const runs: Run[] = [
    makeRun({ id: 'r-sp', lane: 'console:t:th-sp-latest', status: 'running', started: 6500, ended: null }),
  ]
  const approvals: Approval[] = [
    makeApproval({ id: 'ap-sp', origin_lane: 'console:t:th-sp-old', status: 'pending' }),
  ]

  const res = partitionSidebarItems({
    threads,
    tasks: [],
    specialists,
    runs,
    pendingApprovals: approvals,
  })

  // Specialist threads MUST NOT leak into topicThreads or coreChannels
  assert.deepEqual(res.topicThreads.map((t) => t.thread.id), ['th-topic'])
  assert.equal(res.coreChannels.length, 0)
  assert.deepEqual(res.archivedThreads.map((t) => t.thread.id), ['th-sp-arch'])

  // Specialists list preserves config order; compliance-auditor binds latest thread & escalates waiting light
  assert.deepEqual(res.specialistItems.map((s) => s.specialist.id), ['compliance-auditor', 'article-reviewer'])
  const comp = res.specialistItems[0]!
  assert.equal(comp.thread?.thread.id, 'th-sp-latest')
  assert.equal(comp.threads.length, 2)
  assert.equal(comp.statusLight, 'waiting', 'pending approval on any specialist thread escalates to waiting')
  assert.equal(comp.activityTs, 7000)

  const art = res.specialistItems[1]!
  assert.equal(art.thread, null)
  assert.equal(art.statusLight, 'idle')

  // Orphan specialist thread (specialist removed/disabled) lands in orphanSpecialistThreads, never in topicThreads
  assert.deepEqual(res.orphanSpecialistThreads.map((t) => t.thread.id), ['th-sp-orphan'])

  // Search query filters specialists by name/description/id
  const searched = partitionSidebarItems({ threads, tasks: [], specialists, query: '审校' })
  assert.deepEqual(searched.specialistItems.map((s) => s.specialist.id), ['article-reviewer'])
  assert.equal(searched.topicThreads.length, 0)
})

test('static guardrails: PD-08 folds specialists into NewProjectThreadModal + ChatView header (no standalone sidebar drawer) with zero banned honorific & zero raw HTML', () => {
  const sidebarSrc = readFileSync(path.join(webSrc, 'shell/workbench/WorkbenchSidebar.tsx'), 'utf8')
  const newThreadModalSrc = readFileSync(path.join(webSrc, 'components/projects/NewProjectThreadModal.tsx'), 'utf8')
  const chatSrc = readFileSync(path.join(webSrc, 'views/ChatView.tsx'), 'utf8')
  const appSrc = readFileSync(path.join(webSrc, 'App.tsx'), 'utf8')

  // PD-08 M2: standalone specialists sidebar section removed; specialists selected inside NewProjectThreadModal & @ mentions
  assert.equal(sidebarSrc.includes('sidebar-specialists-section'), false)
  assert.match(newThreadModalSrc, /specialists\.yaml/)
  assert.match(newThreadModalSrc, /specialist_id/)

  assert.match(chatSrc, /specialist-header-badge/)
  assert.match(chatSrc, /specialist-mode-pill/)
  assert.match(chatSrc, /specialist-domain-pill/)
  assert.match(chatSrc, /specialists\.yaml/)

  assert.match(appSrc, /config\/specialists\.yaml\/form/)

  const forbiddenHtml = [/dangerouslySetInnerHTML/, /\.innerHTML\b/, /<iframe\b/i, /<a\s/i]
  for (const [name, src] of [
    ['WorkbenchSidebar.tsx', sidebarSrc],
    ['NewProjectThreadModal.tsx', newThreadModalSrc],
    ['ChatView.tsx', chatSrc],
    ['App.tsx', appSrc],
  ] as const) {
    assert.equal(src.includes('\u4e3b\u4eba'), false, `${name} must not contain banned honorific (PD-02)`)
    for (const re of forbiddenHtml) {
      assert.equal(re.test(src), false, `${name} must not render raw HTML matching ${re}`)
    }
  }
})
