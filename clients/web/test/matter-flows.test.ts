// Unit, wire-action, SSR render, and strict CSP/tone guardrail tests for Issue #286:
// Matter Launch Wizard ("起局向导"), Matter Closure Review ("事收复盘"),
// ReflectInspector Share Card Export & local_ollama / anonymized_llm deep mode labels.
// Strictly fictional fixtures only.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { after, before, describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { createServer, type ViteDevServer } from 'vite'
import {
  LiuyaoChartData,
  type Event,
  type Matter,
  type Outlook,
  type Reading,
} from '../../../protocol/api/entities.ts'
import {
  MatterCreateReq,
  MatterReviewReq,
  ReadingAskReq,
  type LensExecutorStatus,
} from '../../../protocol/api/ledgers.ts'
import type { Req, Res } from '../../../protocol/frames.ts'
import { Writes, type WriteConn } from '../../shared/src/conn/writes.ts'
import { Store } from '../../shared/src/store/store.ts'
import { makeW5Actions } from '../../shared/src/w5/actions.ts'
import {
  interpretationModeBadge,
  interpretationModeShortTag,
  latestRevisitNoteForShare,
  resolveInterpretationStatus,
} from '../src/views/reflect/lens-reflect-helpers.ts'
import {
  buildLaunchReadingPayload,
  buildMatterCreatePayload,
  buildMatterReviewPayload,
  buildRecentFactsSummary,
  createDefaultLaunchDraft,
  extractMatterSection,
  selectMatterFrozenReadings,
  selectRelevantPeriodOutlooks,
} from '../src/views/work/matter-flows-helpers.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webRoot = path.resolve(here, '..')
const webSrc = path.join(webRoot, 'src')

// ── Strictly Fictional Fixtures ──────────────────────────────────────────────────────────────────────────────

const FICTIONAL_LIUYAO: LiuyaoChartData = LiuyaoChartData.parse({
  kind: 'liuyao',
  castMethod: 'coins',
  castTime: '2031-12-06 09:30',
  ganzhi: { year: '辛亥', month: '庚子', day: '甲寅', hour: '己巳' },
  voidBranches: ['子', '丑'],
  question: '这项跨季度交付先稳边界再放量是否更合适？',
  primary: {
    name: '地山谦',
    shortName: '谦',
    number: 15,
    palace: '兑宫',
    palaceElement: '金',
    upperTrigram: '坤',
    lowerTrigram: '艮',
    guaCi: '亨，君子有终。',
    xiangCi: '地中有山，谦；君子以裒多益寡，称物平施。',
    plainSummary: '收着做、把基础垫实，后段更有余地。',
  },
  transformed: {
    name: '雷山小过',
    shortName: '小过',
    number: 62,
    upperTrigram: '震',
    lowerTrigram: '艮',
    guaCi: '亨，利贞。可小事，不可大事。',
    plainSummary: '宜分小步落定，避免一次跨度过大。',
  },
  lines: [
    { position: 1, label: '初六', value: 8, yinYang: 'yin', moving: false, branch: '辰', element: '土', relative: '父母', spirit: '青龙', yaoCi: '谦谦君子，用涉大川，吉。' },
    { position: 2, label: '六二', value: 8, yinYang: 'yin', moving: false, branch: '午', element: '火', relative: '官鬼', spirit: '朱雀', isYing: true, yaoCi: '鸣谦，贞吉。' },
    { position: 3, label: '九三', value: 7, yinYang: 'yang', moving: false, branch: '申', element: '金', relative: '兄弟', spirit: '勾陈', yaoCi: '劳谦君子，有终吉。' },
    { position: 4, label: '六四', value: 6, yinYang: 'yin', moving: true, changedTo: 'yang', branch: '丑', element: '土', relative: '父母', spirit: '螣蛇', yaoCi: '无不利，撝谦。' },
    { position: 5, label: '六五', value: 8, yinYang: 'yin', moving: false, branch: '亥', element: '水', relative: '子孙', spirit: '白虎', isShi: true, yaoCi: '不富以其邻，利用侵伐，无不利。' },
    { position: 6, label: '上六', value: 8, yinYang: 'yin', moving: false, branch: '酉', element: '金', relative: '兄弟', spirit: '玄武', yaoCi: '鸣谦，利用行师，征邑国。' },
  ],
  movingPositions: [4],
  ruleHint: '一爻动，以动爻六四爻辞为主参看。',
})

function makeMatter(over: Partial<Matter> = {}): Matter {
  return {
    id: '42',
    title: '青瓷版本收口',
    domain: 'work',
    lane: null,
    status: 'active',
    close_condition: '核心链路全部跑通并静默观察一周',
    keys: [],
    parent_id: null,
    merged_into: null,
    paused_at: null,
    last_activity_at: new Date(2031, 11, 6, 10, 0).getTime(),
    opened_at: new Date(2031, 10, 20, 9, 0).getTime(),
    closed_at: null,
    reviewed_at: null,
    ...over,
  }
}

function makeOutlook(over: Partial<Outlook> = {}): Outlook {
  return {
    id: 'ol-1',
    horizon: 'month',
    period: '2031-12',
    lane: null,
    parent_id: null,
    text: '本月宜先收敛未决的旧线头，再开新分支。',
    why_refs: ['reading:1'],
    look_for: '是否在同一周同时开启过多并行事项',
    revisit_at: '2031-12-31',
    reading_ids: [1],
    frozen_hash: 'aa11bb22cc33dd44',
    status: 'sent',
    matter_id: null,
    ts: new Date(2031, 11, 1, 8, 0).getTime(),
    revisits: [],
    ...over,
  }
}

function makeReading(over: Partial<Reading> = {}): Reading {
  return {
    id: 'rd-286',
    ts: new Date(2031, 11, 2, 9, 30).getTime(),
    lens: 'liuyao',
    lens_name: '六爻',
    method: 'cast',
    profile_version: 'v1',
    question: '这项跨季度交付先稳边界再放量是否更合适？',
    horizon: 'matter',
    period: 'matter:42',
    matter_id: 42,
    outlook_id: null,
    reading: '## 读盘要点\n先收紧范围、垫实验收边界，再小步推进。',
    notice: ['留意中段需求蔓延', '关键边界提前写清'],
    claims: [
      { claim: '第二周前会出现一次范围扩张的提议', revisit_at: '2031-12-10', look_for: '是否临时增加两个外围模块' },
    ],
    chart_ref: null,
    frozen_hash: 'a1b2c3d4e5f60718',
    status: 'done',
    error: null,
    requested_by: 'owner',
    done_at: new Date(2031, 11, 2, 9, 31).getTime(),
    revisits: [],
    chart_data: FICTIONAL_LIUYAO,
    interpretation_mode: 'local_ollama',
    ...over,
  }
}

function makeEvent(over: Partial<Event> = {}): Event {
  return {
    id: 'ev-1',
    ts: new Date(2031, 11, 5, 14, 0).getTime(),
    source: 'feishu',
    ref: 'msg:1',
    place: '研发同步群',
    actor: '林测试',
    kind: 'progress',
    level: 'fyi',
    summary: '联调环境回归全部通过',
    link: null,
    domain: 'work',
    matter_id: 42,
    topic: null,
    state: 'done',
    done_at: new Date(2031, 11, 5, 15, 0).getTime(),
    done_by: 'owner@client',
    ...over,
  }
}

// ── 1. Pure Logic & Wire Payload Tests ───────────────────────────────────────────────────────────────────────

describe('Matter Launch Wizard ("起局向导") pure helpers & wire contracts', () => {
  it('selectRelevantPeriodOutlooks picks up to 2 month/week cues, omits day/matter, and deduplicates', () => {
    const outlooks: Outlook[] = [
      makeOutlook({ id: 'd1', horizon: 'day', period: '2031-12-06', text: '今日提示', ts: 500 }),
      makeOutlook({ id: 'w1', horizon: 'week', period: '2031-W49', text: '本周节奏放缓半拍', ts: 400 }),
      makeOutlook({ id: 'm1', horizon: 'month', period: '2031-12', text: '本月先收口再外拓', ts: 300 }),
      makeOutlook({ id: 'm2', horizon: 'month', period: '2031-12', text: '本月先收口再外拓', ts: 350 }), // duplicate text
      makeOutlook({ id: 'w2', horizon: 'week', period: '2031-W49', text: '本周多留一次评审缓冲', ts: 200 }),
      makeOutlook({ id: 'x1', horizon: 'matter', period: 'matter:1', text: '单事旧前瞻', ts: 900 }),
    ]

    const picked = selectRelevantPeriodOutlooks(outlooks, 2)
    assert.equal(picked.length, 2)
    assert.equal(picked[0]!.horizon, 'month')
    assert.equal(picked[0]!.text, '本月先收口再外拓')
    assert.equal(picked[1]!.horizon, 'week')
    assert.equal(picked[1]!.text, '本周节奏放缓半拍')

    // Empty when only day/matter or blank items exist
    assert.deepEqual(
      selectRelevantPeriodOutlooks([
        makeOutlook({ id: 'd2', horizon: 'day', text: '只看今天' }),
        makeOutlook({ id: 'm-empty', horizon: 'month', text: '   ' }),
      ]),
      [],
    )
  })

  it('buildMatterCreatePayload and buildLaunchReadingPayload validate against protocol schemas and keep Step 3 opt-in OFF by default', () => {
    const defaultDraft = createDefaultLaunchDraft()
    assert.equal(defaultDraft.attachLens, false, 'Step 3 lens opt-in MUST default to false')
    assert.equal(buildMatterCreatePayload(defaultDraft), null, 'blank title must not submit')

    const draft = createDefaultLaunchDraft({
      title: '  青瓷版本收口  ',
      domain: 'personal',
      intention: '  想把生活和研发节奏都稳下来  ',
      direction: '  先列清三件真正要做的事  ',
      close_condition: '  月底前完成主线交付  ',
    })
    const matterReq = buildMatterCreatePayload(draft)
    assert.ok(matterReq)
    const parsedMatter = MatterCreateReq.parse(matterReq)
    assert.deepEqual(parsedMatter, {
      title: '青瓷版本收口',
      domain: 'personal',
      intention: '想把生活和研发节奏都稳下来',
      direction: '先列清三件真正要做的事',
      close_condition: '月底前完成主线交付',
    })

    // Step 3 unchecked -> no reading payload
    assert.equal(buildLaunchReadingPayload(draft, 42), null)

    // Step 3 opted in: liuyao:cast with dayan + revisit_at
    const liuyaoReq = buildLaunchReadingPayload(
      { ...draft, attachLens: true, lensPreset: 'liuyao:cast', castMethod: 'dayan', revisitAt: '2031-12-13' },
      42,
    )
    assert.ok(liuyaoReq)
    const parsedLiuyao = ReadingAskReq.parse(liuyaoReq)
    assert.equal(parsedLiuyao.lens, 'liuyao')
    assert.equal(parsedLiuyao.method, 'cast')
    assert.equal(parsedLiuyao.cast_method, 'dayan')
    assert.equal(parsedLiuyao.matter_id, 42)
    assert.equal(parsedLiuyao.horizon, 'matter')
    assert.equal(parsedLiuyao.revisit_at, '2031-12-13')
    assert.equal(parsedLiuyao.mode, 'auto')
    assert.ok(parsedLiuyao.question.includes('青瓷版本收口'))

    // Step 3 opted in: ziwei:zhanbu omits cast_method
    const ziweiReq = buildLaunchReadingPayload(
      { ...draft, attachLens: true, lensPreset: 'ziwei:zhanbu', lensQuestion: '近期协作节奏如何把握？' },
      42,
    )
    assert.ok(ziweiReq)
    const parsedZiwei = ReadingAskReq.parse(ziweiReq)
    assert.equal(parsedZiwei.lens, 'ziwei')
    assert.equal(parsedZiwei.method, 'zhanbu')
    assert.equal(parsedZiwei.cast_method, undefined)
    assert.equal(parsedZiwei.question, '近期协作节奏如何把握？')

    // Step 3 opted in: bazi:month uses month horizon
    const baziReq = buildLaunchReadingPayload(
      { ...draft, attachLens: true, lensPreset: 'bazi:month' },
      42,
    )
    assert.ok(baziReq)
    const parsedBazi = ReadingAskReq.parse(baziReq)
    assert.equal(parsedBazi.lens, 'bazi')
    assert.equal(parsedBazi.method, 'month')
    assert.equal(parsedBazi.horizon, 'month')
    assert.equal(parsedBazi.matter_id, 42)
  })
})

describe('Matter Closure Review ("事收复盘") pure helpers & 3-action wire payloads', () => {
  it('extractMatterSection parses ## 发心 and ## 方向 cleanly from matters/<id>.md', () => {
    const md = [
      '# 青瓷版本收口',
      '',
      '- 事 #42 · 工作 · 2031-11-20 起',
      '',
      '## 发心',
      '- [11-20 09:10][src=owner] 真正想要的是稳住品质，而不是堆砌功能',
      '- [11-22 18:20][src=owner] 留出余量照顾身体节律',
      '',
      '## 方向',
      '- [11-20 09:12][src=owner] 先定最小可验证收尾条件',
      '',
      '## 事实盘点',
      '- 已有 3 个测试通过',
    ].join('\n')

    assert.equal(
      extractMatterSection(md, '发心'),
      '真正想要的是稳住品质，而不是堆砌功能\n留出余量照顾身体节律',
    )
    assert.equal(extractMatterSection(md, '方向'), '先定最小可验证收尾条件')
    assert.equal(extractMatterSection(md, '不存在的节'), '')
    assert.equal(extractMatterSection(null, '发心'), '')
  })

  it('selectMatterFrozenReadings extracts linked frozen readings for matter family in chronological order', () => {
    const readings: Reading[] = [
      makeReading({ id: 'r-late', ts: 2000, matter_id: 42, frozen_hash: '2222333344445555' }),
      makeReading({ id: 'r-early', ts: 1000, matter_id: 42, frozen_hash: '1111222233334444' }),
      makeReading({ id: 'r-child', ts: 1500, matter_id: 43, period: 'matter:43', frozen_hash: '3333444455556666' }),
      makeReading({ id: 'r-other', ts: 1200, matter_id: 99, period: 'matter:99', frozen_hash: '9999888877776666' }),
      makeReading({ id: 'r-queued-empty', ts: 1300, matter_id: 42, status: 'queued', frozen_hash: null, chart_data: undefined, reading: null }),
    ]
    const linked = selectMatterFrozenReadings(readings, '42', [43])
    assert.deepEqual(linked.map((r) => r.id), ['r-early', 'r-child', 'r-late'])
  })

  it('buildRecentFactsSummary merges timeline items, events, and notes cleanly', () => {
    const facts = buildRecentFactsSummary({
      timelineItems: [
        { title: '主分支验证通过', summary: '全部单测绿灯', ts: 300 },
      ],
      events: [
        makeEvent({ ts: 200, actor: '林测试', summary: '确认灰度边界' }),
      ],
      notes: [
        { text: '事上：边界收窄后推进顺畅不少', ts: 400 },
      ],
      maxItems: 5,
    })
    const lines = facts.split('\n')
    assert.equal(lines.length, 3)
    assert.equal(lines[0], '- 事上：边界收窄后推进顺畅不少')
    assert.equal(lines[1], '- 主分支验证通过：全部单测绿灯')
    assert.equal(lines[2], '- 林测试：确认灰度边界')
  })

  it('w5.createMatter, w5.askReading, and w5.submitMatterReview wire all 3 closure actions accurately', async () => {
    const sent: Array<{ method: Req['method']; path: string; body: unknown }> = []
    const fakeConn: WriteConn = {
      live: true,
      async request(method, reqPath, opts): Promise<Res> {
        sent.push({ method, path: reqPath, body: opts?.body })
        return { t: 'res', id: 'req-1', status: 200, body: { ok: true, matter_id: '42' } }
      },
      subscribe: () => () => {},
    }
    const localStore = new Store()
    const writes = new Writes({ conn: fakeConn, store: localStore })
    const w5 = makeW5Actions(writes, localStore, () => 1700000000000)

    // 1. Launch createMatter with intention / direction / close_condition
    const createPayload = buildMatterCreatePayload(
      createDefaultLaunchDraft({
        title: '青瓷版本收口',
        domain: 'work',
        intention: '稳住品质',
        direction: '先收边界',
        close_condition: '全绿合并',
      }),
    )!
    const rCreate = await w5.createMatter(createPayload)
    assert.equal(rCreate.ok, true)
    assert.equal(sent[0]!.path, '/api/v1/matters')
    assert.deepEqual(sent[0]!.body, createPayload)

    // 2. Closure Action 1: 落档收尾复盘
    const archivePayload = buildMatterReviewPayload('archive', {
      ownerWords: '发心没偏，收尾比预想从容。',
      feeling: '有收获',
      facts: '- 按期完成灰度验证',
    })
    assert.deepEqual(MatterReviewReq.parse(archivePayload), {
      status: 'done',
      owner_words: '发心没偏，收尾比预想从容。',
      feeling: '有收获',
      facts: '- 按期完成灰度验证',
    })
    const rArchive = await w5.submitMatterReview('42', archivePayload)
    assert.equal(rArchive.ok, true)
    assert.equal(sent[1]!.path, '/api/v1/matters/42/review')
    assert.deepEqual(sent[1]!.body, archivePayload)

    // 3. Closure Action 2: 进主对话深聊复盘 (queue_chat: true)
    const deepPayload = buildMatterReviewPayload('deep_chat', {
      ownerWords: '中段有一点焦躁，想在主对话里理一理。',
      feeling: '还有余味',
      facts: '- 需求中途改动一次',
    })
    assert.equal(MatterReviewReq.parse(deepPayload).queue_chat, true)
    const rDeep = await w5.submitMatterReview('42', deepPayload)
    assert.equal(rDeep.ok, true)
    assert.equal(sent[2]!.path, '/api/v1/matters/42/review')
    assert.equal((sent[2]!.body as Record<string, unknown>).queue_chat, true)
    assert.equal((sent[2]!.body as Record<string, unknown>).status, 'done')

    // 4. Closure Action 3: 直接标完，暂不复盘
    const quickPayload = buildMatterReviewPayload('quick_done', {
      ownerWords: 'ignored when quick_done',
      feeling: '平静放下',
      facts: 'ignored',
    })
    assert.deepEqual(MatterReviewReq.parse(quickPayload), { status: 'done' })
    const rQuick = await w5.submitMatterReview('42', quickPayload)
    assert.equal(rQuick.ok, true)
    assert.equal(sent[3]!.path, '/api/v1/matters/42/review')
    assert.deepEqual(sent[3]!.body, { status: 'done' })
  })
})

describe('Deep interpretation mode badges & ReflectInspector share revisit helper', () => {
  it('supports local_ollama (本机深解), anonymized_llm (脱敏深解), offline_llm (离线深解), and local_engine (初解)', () => {
    assert.deepEqual(interpretationModeBadge('local_ollama'), {
      mode: 'local_ollama',
      label: '本机模型深解',
      shortLabel: '本机深解',
      tone: 'ok',
    })
    assert.deepEqual(interpretationModeBadge('anonymized_llm'), {
      mode: 'anonymized_llm',
      label: '脱敏结构深解',
      shortLabel: '脱敏深解',
      tone: 'accent',
    })
    assert.deepEqual(interpretationModeBadge('offline_llm'), {
      mode: 'offline_llm',
      label: '离线深度解读',
      shortLabel: '离线深解',
      tone: 'ok',
    })
    assert.deepEqual(interpretationModeBadge('local_engine'), {
      mode: 'local_engine',
      label: '本地排盘初解',
      shortLabel: '初解',
      tone: 'neutral',
    })
    assert.equal(interpretationModeBadge(null), null)

    // Short tags preserve existing offline_llm -> '深解' while distinguishing new pathways
    assert.equal(interpretationModeShortTag('local_ollama'), '本机深解')
    assert.equal(interpretationModeShortTag('anonymized_llm'), '脱敏深解')
    assert.equal(interpretationModeShortTag('offline_llm'), '深解')
    assert.equal(interpretationModeShortTag('local_engine'), '初解')

    // resolveInterpretationStatus handles ollama & anonymized executors
    const ollamaExec: LensExecutorStatus = { configured: 'ollama', active: 'ollama', ready: true, reason: null }
    const anonExec: LensExecutorStatus = { configured: 'auto', active: 'anonymized_llm', ready: true, reason: null }
    assert.equal(resolveInterpretationStatus(ollamaExec).mode, 'local_ollama')
    assert.equal(resolveInterpretationStatus(ollamaExec).label, '本机模型深解')
    assert.equal(resolveInterpretationStatus(anonExec).mode, 'anonymized_llm')
    assert.equal(resolveInterpretationStatus(anonExec).label, '脱敏结构深解')

    // latestRevisitNoteForShare selects the newest non-empty revisit note
    assert.equal(latestRevisitNoteForShare([]), null)
    assert.equal(
      latestRevisitNoteForShare([
        { id: 'rv-1', claim_idx: null, ts: 1000, text: '前期还看不清', feeling: 'not_yet', src: 'owner@client' },
        { id: 'rv-2', claim_idx: 0, ts: 2000, text: '第二周确实压住了临时加项', feeling: 'resonant', src: 'owner@client' },
      ]),
      '说中了：第二周确实压住了临时加项',
    )
  })
})

// ── 2. Vite SSR Component Render Verification ────────────────────────────────────────────────────────────────

describe('Matter flows & ReflectInspector share SSR rendering', () => {
  let server: ViteDevServer
  let launchMod: typeof import('../src/views/work/MatterLaunchDrawer.tsx')
  let closureMod: typeof import('../src/views/work/MatterClosureDrawer.tsx')
  let mainlineMod: typeof import('../src/views/work/MainlineProjects.tsx')
  let mattersTabMod: typeof import('../src/views/work/MattersTab.tsx')
  let detailMod: typeof import('../src/components/MatterDetailView.tsx')
  let inspectorMod: typeof import('../src/shell/inspector/ReflectInspector.tsx')
  let clientMod: typeof import('../src/conn/client.ts')

  before(async () => {
    server = await createServer({
      root: webRoot,
      configFile: false,
      logLevel: 'silent',
      server: { middlewareMode: true, hmr: false },
      appType: 'custom',
      optimizeDeps: { noDiscovery: true },
    })
    launchMod = (await server.ssrLoadModule('/src/views/work/MatterLaunchDrawer.tsx')) as typeof launchMod
    closureMod = (await server.ssrLoadModule('/src/views/work/MatterClosureDrawer.tsx')) as typeof closureMod
    mainlineMod = (await server.ssrLoadModule('/src/views/work/MainlineProjects.tsx')) as typeof mainlineMod
    mattersTabMod = (await server.ssrLoadModule('/src/views/work/MattersTab.tsx')) as typeof mattersTabMod
    detailMod = (await server.ssrLoadModule('/src/components/MatterDetailView.tsx')) as typeof detailMod
    inspectorMod = (await server.ssrLoadModule('/src/shell/inspector/ReflectInspector.tsx')) as typeof inspectorMod
    clientMod = (await server.ssrLoadModule('/src/conn/client.ts')) as typeof clientMod
  })

  after(async () => {
    await server?.close()
  })

  it('MatterLaunchDrawer renders 3-step flow with outlooks, omits Step 1 cleanly when empty, supports optional lens cast, and renders compact LensChartCard result', () => {
    // With month/week outlooks & default Step 3 unchecked
    const withOutlooksHtml = renderToStaticMarkup(
      React.createElement(launchMod.MatterLaunchDrawer, {
        open: true,
        onClose: () => {},
        today: '2031-12-06',
        initialOutlooks: [
          makeOutlook({ id: 'm1', horizon: 'month', text: '本月先收口再外拓' }),
          makeOutlook({ id: 'w1', horizon: 'week', text: '本周留足评审缓冲' }),
        ],
      }),
    )
    assert.ok(withOutlooksHtml.includes('data-testid="matter-launch-drawer"'))
    assert.ok(withOutlooksHtml.includes('data-testid="matter-launch-step-1"'))
    assert.ok(withOutlooksHtml.includes('放进当下节律') && withOutlooksHtml.includes('本月先收口再外拓'))
    assert.ok(withOutlooksHtml.includes('写一句发心与收尾条件'))
    assert.ok(withOutlooksHtml.includes('发心：这件事你真正想要什么？'))
    assert.ok(withOutlooksHtml.includes('方向：当下最想走的一步'))
    assert.ok(withOutlooksHtml.includes('收尾条件：做到什么算告一段落？'))
    assert.ok(withOutlooksHtml.includes('顺手起一卦 / 看当月视角挂到这件事'))
    assert.equal(
      withOutlooksHtml.includes('data-testid="matter-launch-lens-options"'),
      false,
      'Step 3 lens options must stay collapsed when toggle is unchecked by default',
    )

    // Without outlooks -> Step 1 cleanly omitted
    const noOutlookHtml = renderToStaticMarkup(
      React.createElement(launchMod.MatterLaunchDrawer, {
        open: true,
        onClose: () => {},
        today: '2031-12-06',
        initialOutlooks: [],
      }),
    )
    assert.equal(noOutlookHtml.includes('data-testid="matter-launch-step-1"'), false)
    assert.ok(noOutlookHtml.includes('data-testid="matter-launch-step-2"'))

    // With Step 3 opted in (liuyao:cast) -> cast methods & revisit presets visible
    const lensOptInHtml = renderToStaticMarkup(
      React.createElement(launchMod.MatterLaunchDrawer, {
        open: true,
        onClose: () => {},
        today: '2031-12-06',
        initialOutlooks: [],
        initialDraft: {
          title: '青瓷版本收口',
          attachLens: true,
          lensPreset: 'liuyao:cast',
          castMethod: 'dayan',
        },
      }),
    )
    assert.ok(lensOptInHtml.includes('data-testid="matter-launch-lens-options"'))
    assert.ok(lensOptInHtml.includes('六爻起卦') && lensOptInHtml.includes('紫微占卜') && lensOptInHtml.includes('八字流月'))
    assert.ok(lensOptInHtml.includes('三钱法') && lensOptInHtml.includes('大衍筮法') && lensOptInHtml.includes('时间起卦'))
    assert.ok(lensOptInHtml.includes('3天后') && lensOptInHtml.includes('1周后') && lensOptInHtml.includes('1个月后'))

    // Result stage with instant compact <LensChartCard />
    const resultHtml = renderToStaticMarkup(
      React.createElement(launchMod.MatterLaunchDrawer, {
        open: true,
        onClose: () => {},
        onOpenMatter: () => {},
        initialOutlooks: [],
        initialResult: {
          matter: makeMatter(),
          reading: makeReading({ interpretation_mode: 'local_ollama' }),
        },
      }),
    )
    assert.ok(resultHtml.includes('data-testid="matter-launch-result"'))
    assert.ok(resultHtml.includes('data-testid="matter-launch-result-chart"'))
    assert.ok(resultHtml.includes('data-testid="hexagram-card"'))
    assert.ok(resultHtml.includes('地山谦'))
    assert.ok(resultHtml.includes('进入这件事'))
  })

  it('MainlineProjects and MattersTab render quiet 起局新建 button alongside existing 1-line quick-create controls', () => {
    const mainlineHtml = renderToStaticMarkup(
      React.createElement(mainlineMod.MainlineProjects, {
        matters: [makeMatter()],
        threads: [],
        activeMatterId: null,
        selection: null,
        onSelect: () => {},
        onReloadAll: () => {},
      }),
    )
    assert.ok(mainlineHtml.includes('data-testid="mainline-launch-new"') && mainlineHtml.includes('起局新建'))
    assert.ok(mainlineHtml.includes('data-testid="mainline-new"') && mainlineHtml.includes('新建主线'))

    const tabHtml = renderToStaticMarkup(
      React.createElement(mattersTabMod.MattersTab, {
        matterFilter: 'open',
        onChangeFilter: () => {},
        shownMatters: [makeMatter()],
        activeMatterId: null,
        selection: null,
        tidyRunBusy: false,
        tidyRunBanner: null,
        tidyRunErr: null,
        onRunTidyNow: () => {},
        onDismissTidyBanner: () => {},
        onReloadMatters: () => {},
        onReloadAll: () => {},
        onSelect: () => {},
      }),
    )
    assert.ok(tabHtml.includes('data-testid="matters-launch-btn"') && tabHtml.includes('起局新建'))
    assert.ok(tabHtml.includes('data-testid="work-tidy-now-btn"'))
  })

  it('MatterClosureDrawer renders two-column comparison (发心 + frozen readings + seal vs facts + prompts + feeling chips + 3 actions) and MatterDetailView renders quiet 事收复盘 trigger', () => {
    const closureHtml = renderToStaticMarkup(
      React.createElement(closureMod.MatterClosureDrawer, {
        open: true,
        matter: makeMatter(),
        initialIntention: '真正想要的是稳住品质，而不是堆砌功能',
        initialDirection: '先把边界定清楚',
        initialReadings: [
          makeReading({ id: 'rd-c1', interpretation_mode: 'local_ollama', frozen_hash: 'a1b2c3d4e5f60718' }),
          makeReading({ id: 'rd-c2', interpretation_mode: 'anonymized_llm', frozen_hash: 'deadbeef12345678', chart_data: undefined }),
        ],
        initialFacts: '- 主分支验证通过\n- 灰度观察稳定',
        initialFeeling: '有收获',
        initialOwnerWords: '比预想更稳，节奏没有被打乱。',
        onClose: () => {},
      }),
    )
    assert.ok(closureHtml.includes('data-testid="matter-closure-drawer"'))
    assert.ok(closureHtml.includes('data-testid="closure-col-then"') && closureHtml.includes('当时怎么看的'))
    assert.ok(closureHtml.includes('data-testid="closure-col-now"') && closureHtml.includes('真实发生与此刻感受'))
    assert.ok(closureHtml.includes('真正想要的是稳住品质，而不是堆砌功能'))
    assert.ok(closureHtml.includes('data-testid="closure-reading-seal-rd-c1"') && closureHtml.includes('原文已冻结 · #a1b2c3d4'))
    assert.ok(closureHtml.includes('data-testid="closure-reading-seal-rd-c2"') && closureHtml.includes('原文已冻结 · #deadbeef'))
    assert.ok(closureHtml.includes('data-testid="hexagram-card"'))
    assert.ok(closureHtml.includes('本机深解') && closureHtml.includes('脱敏深解'))
    assert.ok(closureHtml.includes('回头看，你的发心变过吗？'))
    assert.ok(closureHtml.includes('那个节点，你心里是什么感觉？'))
    assert.ok(closureHtml.includes('有收获') && closureHtml.includes('平静放下') && closureHtml.includes('还有余味'))
    assert.ok(closureHtml.includes('data-testid="closure-action-archive"') && closureHtml.includes('落档收尾复盘'))
    assert.ok(closureHtml.includes('data-testid="closure-action-deep-chat"') && closureHtml.includes('进主对话深聊复盘'))
    assert.ok(closureHtml.includes('data-testid="closure-action-quick-done"') && closureHtml.includes('直接标完，暂不复盘'))

    // MatterDetailView renders quiet 事收复盘 trigger alongside all preserved status/reflection testids
    clientMod.store.current('matter', makeMatter({ id: '42' }), 1)
    const detailHtml = renderToStaticMarkup(
      React.createElement(detailMod.MatterDetailView, {
        matterId: '42',
        onBack: () => {},
        onSelect: () => {},
        onOpenMatter: () => {},
        onOpenThread: () => {},
        onNewMatterThread: () => {},
      }),
    )
    assert.ok(detailHtml.includes('data-testid="matter-closure-open"') && detailHtml.includes('事收复盘'))
    assert.ok(detailHtml.includes('data-testid="matter-status-active"'))
    assert.ok(detailHtml.includes('data-testid="matter-status-paused"'))
    assert.ok(detailHtml.includes('data-testid="matter-status-done"'))
    assert.ok(detailHtml.includes('data-testid="matter-dual-reflection"'))
    assert.ok(detailHtml.includes('data-testid="matter-reflect-work-input"'))
    assert.ok(detailHtml.includes('data-testid="matter-reflect-mind-input"'))
    assert.ok(detailHtml.includes('data-testid="matter-reflect-submit"'))
  })

  it('ReflectInspector renders quiet 导出脱敏分享图 button, opens ShareLensCardModal with revisit note, and shows local_ollama / anonymized_llm badges', () => {
    const rdOllama = makeReading({
      id: 'rd-ollama-286',
      interpretation_mode: 'local_ollama',
      frozen_hash: 'cafe1234deadbeef',
      revisits: [
        { id: 'rv-286', claim_idx: 0, ts: 2000, text: '第二周果然压住了范围蔓延', feeling: 'resonant', src: 'owner@client' },
      ],
    })
    const rdAnon = makeReading({
      id: 'rd-anon-286',
      interpretation_mode: 'anonymized_llm',
      frozen_hash: 'beef5678cafedead',
      chart_data: undefined,
      revisits: [],
    })
    clientMod.store.current('reading', rdOllama, 1)
    clientMod.store.current('reading', rdAnon, 2)

    const ollamaHtml = renderToStaticMarkup(
      React.createElement(inspectorMod.ReflectInspector, {
        kind: 'reading',
        id: 'rd-ollama-286',
        today: '2031-12-06',
        initialShareOpen: true,
        onSelect: () => {},
      }),
    )
    assert.ok(ollamaHtml.includes('data-testid="inspector-share-card-btn"') && ollamaHtml.includes('导出脱敏分享图'))
    assert.ok(ollamaHtml.includes('data-mode="local_ollama"') && ollamaHtml.includes('本机深解'))
    assert.ok(ollamaHtml.includes('data-testid="share-card-modal"'))
    assert.ok(ollamaHtml.includes('已自动剥离出生日期、时辰、城市与个人身份信息'))
    assert.ok(ollamaHtml.includes('data-testid="share-card-include-revisit"') && ollamaHtml.includes('附带事后回看对照'))
    assert.ok(ollamaHtml.includes('原文已冻结 · #cafe1234'))

    const anonHtml = renderToStaticMarkup(
      React.createElement(inspectorMod.ReflectInspector, {
        kind: 'reading',
        id: 'rd-anon-286',
        today: '2031-12-06',
        onSelect: () => {},
      }),
    )
    assert.ok(anonHtml.includes('data-testid="inspector-share-card-btn"'))
    assert.ok(anonHtml.includes('data-mode="anonymized_llm"') && anonHtml.includes('脱敏深解'))
  })
})

// ── 3. Strict CSP, Isolation, Tone & Reduced-Motion Guardrails ───────────────────────────────────────────────

describe('Strict CSP, isolation, tone, and stylesheet guardrails for Issue #286', () => {
  const ownedSourceFiles = [
    path.join(webSrc, 'views/work/matter-flows-helpers.ts'),
    path.join(webSrc, 'views/work/MatterLaunchDrawer.tsx'),
    path.join(webSrc, 'views/work/MatterClosureDrawer.tsx'),
    path.join(webSrc, 'views/work/MainlineProjects.tsx'),
    path.join(webSrc, 'views/work/MattersTab.tsx'),
    path.join(webSrc, 'components/MatterDetailView.tsx'),
    path.join(webSrc, 'shell/inspector/ReflectInspector.tsx'),
    path.join(webSrc, 'views/reflect/lens-reflect-helpers.ts'),
  ]

  const bannedWords = [
    '\u4e3b\u4eba',
    '\u8fd0\u52bf',
    '\u5409\u51f6',
    '\u5b9c\u5fcc',
    '\u9e21\u6c64',
    '\u6253\u5361',
    '\u8fde\u7eed\u6253\u5361',
    '\u5b8c\u6210\u7387',
    '\u7b97\u4e00\u5366',
    '\u6bcf\u65e5\u8bed\u5f55',
    'progress-bar',
    '\u4f18\u5148\u7ea7',
  ]

  it('all owned TSX/TS files obey strict CSP (zero raw HTML, remote URLs, or unsafe tags) and UnTread tone guardrails', () => {
    for (const file of ownedSourceFiles) {
      const src = readFileSync(file, 'utf8')
      const base = path.basename(file)
      assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${base} must not inject raw HTML`)
      assert.equal(/<iframe[\s>]|<script[\s>]|<img[\s>]|<a[\s>]/i.test(src), false, `${base} must not render unsafe tags`)
      assert.equal(/https?:\/\//.test(src), false, `${base} must not embed remote URLs`)
      for (const word of bannedWords) {
        assert.equal(src.includes(word), false, `${base} must not contain banned term: ${word}`)
      }
    }

    // ReflectInspector imports ShareLensCardModal directly (zero overlap with components/lens/index.ts)
    const inspectorSrc = readFileSync(path.join(webSrc, 'shell/inspector/ReflectInspector.tsx'), 'utf8')
    assert.ok(
      inspectorSrc.includes("from '../../components/lens/ShareLensCardModal.tsx'"),
      'ReflectInspector must import ShareLensCardModal directly from ShareLensCardModal.tsx',
    )
  })

  it('matter-flows.css is strictly local, uses workbench tokens and light-dark(), and honors prefers-reduced-motion', () => {
    const css = readFileSync(path.join(webSrc, 'styles/matter-flows.css'), 'utf8')
    assert.equal(/https?:\/\/|@import\s+url/i.test(css), false, 'matter-flows.css must not load remote resources')
    assert.ok(css.includes('var(--bg-surface)') && css.includes('var(--accent-soft)'))
    assert.ok(css.includes('light-dark('))
    assert.ok(css.includes('@media (prefers-reduced-motion: reduce)'))
    assert.ok(css.includes('data-mode="local_ollama"') && css.includes('data-mode="anonymized_llm"'))
  })
})
