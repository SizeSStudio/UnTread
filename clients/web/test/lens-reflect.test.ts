// Unit, wire-action, SSR render, and CSP/tone guardrail tests for Issue #272
// (ReflectView NatalChartsPanel, upgraded AskLensDrawer, OutlooksAndCrosschecksSection,
// and ReflectInspector reading/chart/frozen_hash/per-claim revisit/crosscheck workflow).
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
  BaziChartData,
  LiuyaoChartData,
  ZiweiChartData,
  type Crosscheck,
  type Matter,
  type Reading,
} from '../../../protocol/api/entities.ts'
import {
  CrosscheckCreateReq,
  RevisitReq,
  type Lens,
  type LensExecutorStatus,
} from '../../../protocol/api/ledgers.ts'
import type { Req, Res } from '../../../protocol/frames.ts'
import { Writes, type WriteConn } from '../../shared/src/conn/writes.ts'
import { Store } from '../../shared/src/store/store.ts'
import { makeW5Actions } from '../../shared/src/w5/actions.ts'
import {
  buildClaimRevisitPayload,
  buildCrosscheckPayloadFromReading,
  buildRevisitPresets,
  clearNatalFailedKey,
  defaultMethodForLens,
  filterActiveMatters,
  formatReadingLensMethod,
  formatSourceSlotLabel,
  getDueClaimIndices,
  hasDueRevisit,
  inferBirthReady,
  interpretationModeShortTag,
  isClaimDue,
  isDuZeBuGaoError,
  methodNeedsBirth,
  resolveAskLensOptions,
  resolveInterpretationStatus,
  shouldAutoFetchNatalChart,
  sortRevisitsChronological,
  summarizeChartData,
} from '../src/views/reflect/lens-reflect-helpers.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webRoot = path.resolve(here, '..')
const webSrc = path.join(webRoot, 'src')

// ── Strictly Fictional Chart & Entity Fixtures ────────────────────────────────────────────────────────────────

const FICTIONAL_BAZI: BaziChartData = BaziChartData.parse({
  kind: 'bazi',
  calendar: 'solar',
  solarDate: '2031-05-12',
  trueSolarTime: '2031-05-12 10:15',
  lunarLabel: '辛亥年四月廿一 巳时',
  gender: 'male',
  place: '测试城',
  dayMaster: {
    stem: '丙',
    element: '火',
    polarity: '阳',
    strength: '偏强',
    favorable: ['水', '金'],
  },
  pillars: [
    {
      key: 'year',
      label: '年柱',
      stem: '辛',
      branch: '亥',
      stemElement: '金',
      branchElement: '水',
      tenGod: '正财',
      hiddenStems: [{ stem: '壬', element: '水', tenGod: '七杀' }],
      nayin: '钗钏金',
      lifeStage: '绝',
    },
    {
      key: 'month',
      label: '月柱',
      stem: '癸',
      branch: '巳',
      stemElement: '水',
      branchElement: '火',
      tenGod: '正官',
      hiddenStems: [{ stem: '丙', element: '火', tenGod: '比肩' }],
      nayin: '长流水',
      lifeStage: '临官',
    },
    {
      key: 'day',
      label: '日柱',
      stem: '丙',
      branch: '午',
      stemElement: '火',
      branchElement: '火',
      tenGod: '日主',
      hiddenStems: [{ stem: '丁', element: '火', tenGod: '劫财' }],
      nayin: '天河水',
      lifeStage: '帝旺',
    },
    {
      key: 'hour',
      label: '时柱',
      stem: '癸',
      branch: '巳',
      stemElement: '水',
      branchElement: '火',
      tenGod: '正官',
      hiddenStems: [{ stem: '戊', element: '土', tenGod: '食神' }],
      nayin: '长流水',
      lifeStage: '临官',
    },
  ],
  elements: [
    { element: '木', count: 0, percent: 0 },
    { element: '火', count: 4, percent: 50 },
    { element: '土', count: 1, percent: 12.5 },
    { element: '金', count: 1, percent: 12.5 },
    { element: '水', count: 2, percent: 25 },
  ],
  voidBranches: ['寅', '卯'],
  dayunStartAge: 4,
  dayun: [
    { stem: '壬', branch: '辰', startAge: 4, endAge: 13, startYear: 2035, tenGod: '七杀', active: true },
    { stem: '辛', branch: '卯', startAge: 14, endAge: 23, startYear: 2045, tenGod: '正财' },
  ],
  liunian: { year: 2036, stem: '丙', branch: '辰', tenGod: '比肩' },
  liuyue: { month: 12, term: '大雪', stem: '庚', branch: '子', tenGod: '偏财' },
})

const FICTIONAL_ZIWEI: ZiweiChartData = ZiweiChartData.parse({
  kind: 'ziwei',
  mode: 'month',
  solarDate: '2031-05-12',
  trueSolarTime: '2031-05-12 10:15',
  lunarLabel: '辛亥年四月廿一 巳时',
  gender: 'male',
  place: '测试城',
  bureau: '土五局',
  mingBranch: '寅',
  shenBranch: '申',
  mingMaster: '禄存',
  shenMaster: '天相',
  yearStem: '辛',
  sihua: { lu: '巨门', quan: '太阳', ke: '文曲', ji: '文昌' },
  palaces: [
    {
      branch: '寅',
      stem: '庚',
      name: '命宫',
      isMing: true,
      daxian: '5-14',
      majorStars: [
        { name: '紫微', brightness: '庙' },
        { name: '天府', brightness: '旺' },
      ],
      auxStars: [{ name: '左辅', kind: 'lucky' }],
      sanfang: ['寅', '午', '戌', '申'],
    },
    {
      branch: '申',
      stem: '丙',
      name: '迁移',
      isShen: true,
      majorStars: [{ name: '七杀', brightness: '庙' }],
      auxStars: [],
      sanfang: ['申', '子', '辰', '寅'],
    },
  ],
  focus: { year: 2036, month: 12, liunianBranch: '辰', liuyueBranch: '午' },
})

const FICTIONAL_LIUYAO: LiuyaoChartData = LiuyaoChartData.parse({
  kind: 'liuyao',
  castMethod: 'coins',
  castTime: '2031-12-06 09:30',
  ganzhi: { year: '辛亥', month: '庚子', day: '甲寅', hour: '己巳' },
  voidBranches: ['子', '丑'],
  question: '这个版本是否先稳住核心流程再扩展周边？',
  primary: {
    name: '水火既济',
    shortName: '既济',
    number: 63,
    palace: '坎宫',
    palaceElement: '水',
    upperTrigram: '坎',
    lowerTrigram: '离',
    guaCi: '亨，小利贞，初吉终乱。',
    xiangCi: '水在火上，既济；君子以思患而预防之。',
    plainSummary: '基础框架已成型，关键在收口与防范后段松懈。',
  },
  transformed: {
    name: '泽火革',
    shortName: '革',
    number: 49,
    upperTrigram: '兑',
    lowerTrigram: '离',
    guaCi: '巳日乃孚，元亨利贞，悔亡。',
    plainSummary: '时机成熟后再局部调整边界。',
  },
  lines: [
    { position: 1, label: '初九', value: 7, yinYang: 'yang', moving: false, branch: '卯', element: '木', relative: '子孙', spirit: '青龙', yaoCi: '曳其轮，濡其尾，无咎。' },
    { position: 2, label: '六二', value: 8, yinYang: 'yin', moving: false, branch: '丑', element: '土', relative: '官鬼', spirit: '朱雀', yaoCi: '妇丧其茀，勿逐，七日得。' },
    { position: 3, label: '九三', value: 7, yinYang: 'yang', moving: false, branch: '亥', element: '水', relative: '兄弟', spirit: '勾陈', isShi: true, yaoCi: '高宗伐鬼方，三年克之。' },
    { position: 4, label: '六四', value: 8, yinYang: 'yin', moving: false, branch: '亥', element: '水', relative: '兄弟', spirit: '螣蛇', yaoCi: '繻有衣袽，终日戒。' },
    { position: 5, label: '九五', value: 7, yinYang: 'yang', moving: false, branch: '戌', element: '土', relative: '官鬼', spirit: '白虎', yaoCi: '东邻杀牛，不如西邻之禴祭。' },
    { position: 6, label: '上六', value: 6, yinYang: 'yin', moving: true, changedTo: 'yang', branch: '子', element: '水', relative: '兄弟', spirit: '玄武', isYing: true, isVoid: true, yaoCi: '濡其首，厉。' },
  ],
  movingPositions: [6],
  ruleHint: '一爻动，以动爻上六爻辞为主参看。',
})

function makeReading(over: Partial<Reading> = {}): Reading {
  return {
    id: 'rd-272',
    ts: new Date(2031, 11, 1, 9, 0).getTime(),
    lens: 'liuyao',
    lens_name: '六爻',
    method: 'cast',
    profile_version: 'v1',
    question: '是否先收口主线再扩新特性？',
    horizon: 'matter',
    period: 'matter:12',
    matter_id: 12,
    outlook_id: null,
    reading: '## 参考要点\n先落定当前收口，再逐步切入新模块。',
    notice: ['留意收尾边界'],
    claims: [
      { claim: '周三前会出现一次范围膨胀的诱因', revisit_at: '2031-12-04', look_for: '是否临时增加两个需求' },
      { claim: '月底前主线趋于稳定', revisit_at: '2031-12-28', look_for: '评审返工次数是否下降' },
    ],
    chart_ref: null,
    frozen_hash: 'f0e1d2c3b4a59687',
    status: 'done',
    error: null,
    requested_by: 'owner',
    done_at: new Date(2031, 11, 1, 9, 1).getTime(),
    revisits: [],
    chart_data: FICTIONAL_LIUYAO,
    interpretation_mode: 'local_engine',
    ...over,
  }
}

function makeCrosscheck(over: Partial<Crosscheck> = {}): Crosscheck {
  return {
    id: 'cc-272',
    ts: new Date(2031, 11, 5, 10, 0).getTime(),
    kind: 'matter',
    matter_id: 12,
    outlook_id: null,
    person_id: null,
    question: '主线排期多源互参',
    prompt_version: 'v1',
    sources: [
      { slot: 'ai', refs: ['run:1'] },
      { slot: 'lens', refs: ['reading:rd-272'] },
      { slot: 'facts', refs: ['matter:12'] },
    ],
    reading_ids: [272],
    agreements: '多源均指向先收敛未决项。',
    divergences: '模型倾向保守，事实进度略快。',
    blind_spots: null,
    suggestion: '周四做一次短复盘。',
    disputes: [],
    frozen_hash: 'cc11223344556677',
    status: 'done',
    feeling: null,
    owner_words: null,
    revisited_at: null,
    ...over,
  }
}

function makeMatter(over: Partial<Matter> = {}): Matter {
  return {
    id: '12',
    title: '桌面端工作台收口',
    domain: 'work',
    lane: null,
    status: 'active',
    close_condition: null,
    keys: [],
    parent_id: null,
    merged_into: null,
    paused_at: null,
    last_activity_at: new Date(2031, 11, 5, 10, 0).getTime(),
    opened_at: new Date(2031, 10, 20, 10, 0).getTime(),
    closed_at: null,
    reviewed_at: null,
    ...over,
  }
}

// ── 1. Pure Logic Unit Tests ─────────────────────────────────────────────────────────────────────────────────

describe('lens-reflect-helpers pure logic', () => {
  it('resolves all 3 lenses (bazi, ziwei, liuyao) with methods_meta and defaults', () => {
    const emptyResolved = resolveAskLensOptions([])
    assert.deepEqual(emptyResolved.map((l) => l.id), ['bazi', 'ziwei', 'liuyao'])
    assert.deepEqual(emptyResolved.map((l) => l.label), ['八字', '紫微', '六爻'])
    assert.deepEqual(emptyResolved[0]!.methods.map((m) => m.id), ['natal', 'year', 'month', 'day'])
    assert.deepEqual(emptyResolved[1]!.methods.map((m) => m.id), ['zhanbu', 'natal', 'month'])
    assert.deepEqual(emptyResolved[2]!.methods.map((m) => m.id), ['cast', 'day', 'week', 'month'])

    const hubLenses: Lens[] = [
      {
        id: 'ziwei',
        name: '紫微',
        on: true,
        needs_birth: true,
        methods: ['zhanbu', 'natal', 'month'],
        unavailable: '出生信息未填全',
        builtin: true,
        methods_meta: [
          { id: 'zhanbu', label: '紫占起局', needs_birth: false },
          { id: 'natal', label: '本命十二宫', needs_birth: true },
        ],
      },
    ]
    const merged = resolveAskLensOptions(hubLenses)
    assert.equal(merged.length, 3)
    const ziwei = merged.find((l) => l.id === 'ziwei')!
    assert.deepEqual(ziwei.methods.map((m) => m.label), ['紫占起局', '本命十二宫'])
    assert.equal(ziwei.methods[0]!.needsBirth, false)
    assert.equal(ziwei.methods[1]!.needsBirth, true)

    assert.equal(inferBirthReady(null, hubLenses), false)
    assert.equal(inferBirthReady(true, hubLenses), true)
    assert.equal(defaultMethodForLens(ziwei, false), 'zhanbu')
    assert.equal(methodNeedsBirth('bazi', 'month'), true)
    assert.equal(methodNeedsBirth('ziwei', 'zhanbu'), false)
    assert.equal(methodNeedsBirth('ziwei', 'natal'), true)
    assert.equal(methodNeedsBirth('liuyao', 'cast'), false)
  })

  it('resolves honest offline_llm vs local_engine status, revisit presets, active matters, and 渎则不告 detection', () => {
    const readyExec: LensExecutorStatus = { configured: 'auto', active: 'local', ready: true, reason: null }
    const offlineExec: LensExecutorStatus = { configured: 'auto', active: null, ready: false, reason: '离线模型未启动' }
    assert.equal(resolveInterpretationStatus(readyExec).mode, 'offline_llm')
    assert.equal(resolveInterpretationStatus(readyExec).label, '离线深度解读')
    assert.equal(resolveInterpretationStatus(offlineExec).mode, 'local_engine')
    assert.equal(resolveInterpretationStatus(offlineExec).label, '本地排盘初解')
    assert.equal(resolveInterpretationStatus(null).mode, 'local_engine')

    const presets = buildRevisitPresets('2031-12-06')
    assert.deepEqual(presets, [
      { id: '3d', label: '3天后', date: '2031-12-09' },
      { id: '7d', label: '1周后', date: '2031-12-13' },
      { id: '30d', label: '1个月后', date: '2032-01-05' },
    ])

    assert.equal(isDuZeBuGaoError('这件事已经看过一次（解读 #3），以第一次为准（渎则不告）。'), true)
    assert.equal(isDuZeBuGaoError('请在 changed_because 里写清楚变化处'), true)
    assert.equal(isDuZeBuGaoError('网络超时'), false)

    const filtered = filterActiveMatters([
      makeMatter({ id: '1', status: 'done', title: '已完结' }),
      makeMatter({ id: '2', status: 'active', title: '较早主线', last_activity_at: 100 }),
      makeMatter({ id: '3', status: 'open', title: '最新主线', last_activity_at: 200 }),
      makeMatter({ id: '4', status: 'dropped', title: '已放弃' }),
    ])
    assert.deepEqual(filtered.map((m) => m.id), ['3', '2'])
  })

  it('formats Chinese lens+method labels, chart summaries, mode tags, and ai source slot label', () => {
    assert.equal(formatReadingLensMethod(makeReading({ lens: 'bazi', method: 'month' })), '八字 · 流月')
    assert.equal(formatReadingLensMethod(makeReading({ lens: 'ziwei', method: 'zhanbu' })), '紫微 · 紫占')
    assert.equal(formatReadingLensMethod(makeReading({ lens: 'liuyao', method: 'cast' })), '六爻 · 起卦')
    assert.equal(formatReadingLensMethod(makeReading({ method_label: '自定义方式' })), '六爻 · 自定义方式')

    assert.equal(summarizeChartData(FICTIONAL_LIUYAO), '水火既济 → 泽火革')
    assert.equal(summarizeChartData({ ...FICTIONAL_LIUYAO, transformed: undefined }), '水火既济')
    assert.equal(summarizeChartData(FICTIONAL_BAZI), '丙火 · 偏强')
    assert.equal(summarizeChartData(FICTIONAL_ZIWEI), '命宫·紫微天府')

    assert.equal(interpretationModeShortTag('local_engine'), '初解')
    assert.equal(interpretationModeShortTag('offline_llm'), '深解')
    assert.equal(interpretationModeShortTag(undefined), null)
    assert.equal(formatSourceSlotLabel('ai'), '模型判断')
  })

  it('detects due revisits accurately per claim_idx and builds valid revisit & crosscheck payloads', () => {
    const rd = makeReading()
    // 2031-12-06: claim 0 (2031-12-04) is due; claim 1 (2031-12-28) is future.
    assert.equal(isClaimDue(rd.claims[0]!, 0, rd.revisits, '2031-12-06'), true)
    assert.equal(isClaimDue(rd.claims[1]!, 1, rd.revisits, '2031-12-06'), false)
    assert.deepEqual(getDueClaimIndices(rd, '2031-12-06'), [0])
    assert.equal(hasDueRevisit(rd, '2031-12-06'), true)
    assert.equal(hasDueRevisit(rd, '2031-12-03'), false)

    // Once claim 0 has a revisit with claim_idx: 0, it is no longer due.
    const revisited = makeReading({
      revisits: [
        { id: 'rv-1', claim_idx: 0, ts: 2000, text: '周二确实来了临时需求', feeling: 'resonant', src: 'owner@client' },
      ],
    })
    assert.deepEqual(getDueClaimIndices(revisited, '2031-12-06'), [])
    assert.equal(hasDueRevisit(revisited, '2031-12-06'), false)

    // A whole-reading revisit (claim_idx: null) does not prematurely clear an un-revisited due claim.
    const wholeOnly = makeReading({
      revisits: [{ id: 'rv-0', claim_idx: null, ts: 1000, text: '先记一条总览', feeling: 'neutral', src: 'owner@client' }],
    })
    assert.equal(hasDueRevisit(wholeOnly, '2031-12-06'), true)

    // Per-claim revisit payload passes strict RevisitReq validation even when note is omitted!
    const quickPayload = buildClaimRevisitPayload(0, 'resonant')
    assert.deepEqual(RevisitReq.parse(quickPayload), { claim_idx: 0, feeling: 'resonant', text: '有共鸣' })
    const notedPayload = buildClaimRevisitPayload(1, 'not_yet', '  月底再看  ')
    assert.deepEqual(RevisitReq.parse(notedPayload), { claim_idx: 1, feeling: 'not_yet', text: '月底再看' })

    const sorted = sortRevisitsChronological([
      { id: 'rv-2', claim_idx: 0, ts: 200, text: '第二条', feeling: 'resonant', src: 'owner@client' },
      { id: 'rv-1', claim_idx: null, ts: 100, text: '第一条', feeling: 'neutral', src: 'owner@client' },
    ])
    assert.deepEqual(sorted.map((r) => r.id), ['rv-1', 'rv-2'])

    const ccPayload = buildCrosscheckPayloadFromReading(rd, {
      question: '',
      factsSummary: '今天按原计划收口了两条旧分支。',
      agreements: '节奏吻合',
      divergences: '没有遇到额外插单',
    })
    const parsedCc = CrosscheckCreateReq.parse(ccPayload)
    assert.equal(parsedCc.reading_id, 'rd-272')
    assert.equal(parsedCc.matter_id, '12')
    assert.equal(parsedCc.facts_summary, '今天按原计划收口了两条旧分支。')
    assert.ok(parsedCc.lens_summary?.includes('水火既济 → 泽火革'))
  })

  it('w5.reviseReading passes claim_idx on the wire and updates Store optimistically; w5.askReading & w5.createCrosscheck wire full fields', async () => {
    const sent: Array<{ method: Req['method']; path: string; body: unknown }> = []
    const fakeConn: WriteConn = {
      live: true,
      async request(method, reqPath, opts): Promise<Res> {
        sent.push({ method, path: reqPath, body: opts?.body })
        return { t: 'res', id: 'req-1', status: 200, body: { ok: true } }
      },
      subscribe: () => () => {},
    }
    const localStore = new Store()
    localStore.current('reading', makeReading(), 1)
    const writes = new Writes({ conn: fakeConn, store: localStore })
    const w5 = makeW5Actions(writes, localStore, () => 1700000000000)

    const revPromise = w5.reviseReading('rd-272', buildClaimRevisitPayload(0, 'resonant', '果然周二插单了'))
    const patched = localStore.get('reading', 'rd-272')?.data
    assert.equal(patched?.revisits.length, 1)
    assert.equal(patched?.revisits[0]?.claim_idx, 0)
    assert.equal(patched?.revisits[0]?.feeling, 'resonant')
    const revRes = await revPromise
    assert.equal(revRes.ok, true)
    assert.equal(sent[0]!.path, '/api/v1/readings/rd-272/revisits')
    assert.deepEqual(sent[0]!.body, { claim_idx: 0, feeling: 'resonant', text: '果然周二插单了' })

    const askRes = await w5.askReading({
      lens: 'liuyao',
      method: 'cast',
      cast_method: 'dayan',
      question: '下周是否启动迁移？',
      matter_id: 12,
      revisit_at: '2031-12-13',
      mode: 'auto',
      changed_because: '上游接口调整了截止日',
    })
    assert.equal(askRes.ok, true)
    assert.equal(sent[1]!.path, '/api/v1/readings')
    assert.equal((sent[1]!.body as Record<string, unknown>).cast_method, 'dayan')
    assert.equal((sent[1]!.body as Record<string, unknown>).revisit_at, '2031-12-13')
    assert.equal((sent[1]!.body as Record<string, unknown>).mode, 'auto')
    assert.equal((sent[1]!.body as Record<string, unknown>).changed_because, '上游接口调整了截止日')

    const ccRes = await w5.createCrosscheck(
      buildCrosscheckPayloadFromReading(makeReading(), {
        question: '核对收口节奏',
        factsSummary: '主线两项均已合并。',
      }),
    )
    assert.equal(ccRes.ok, true)
    assert.equal(sent[2]!.path, '/api/v1/crosschecks')
    assert.equal((sent[2]!.body as Record<string, unknown>).reading_id, 'rd-272')
  })

  it('NatalChartsPanel auto-fetch guard stops retrying a failed preview key until explicit retry or birth reset', () => {
    const charts = { 'bazi:natal': FICTIONAL_BAZI }
    let failedKeys: Partial<Record<'bazi:natal' | 'bazi:month' | 'ziwei:natal' | 'ziwei:month', string>> = {}
    let loadingKey: 'bazi:natal' | 'bazi:month' | 'ziwei:natal' | 'ziwei:month' | null = null
    let fetchCount = 0

    // Simulate useEffect evaluation for a given key & failed non-birth response
    const evaluateEffect = (key: 'bazi:natal' | 'bazi:month' | 'ziwei:natal' | 'ziwei:month') => {
      if (
        shouldAutoFetchNatalChart({
          live: true,
          expanded: true,
          birthReady: true,
          key,
          charts,
          loadingKey,
          failedKeys,
        })
      ) {
        fetchCount += 1
        // Simulate previewLens start -> 500 failure -> loadingKey back to null
        loadingKey = key
        assert.equal(
          shouldAutoFetchNatalChart({
            live: true,
            expanded: true,
            birthReady: true,
            key,
            charts,
            loadingKey,
            failedKeys,
          }),
          false,
          'must not double-fetch while in-flight',
        )
        failedKeys = { ...failedKeys, [key]: '500 服务暂时不可用' }
        loadingKey = null
      }
    }

    // 1. First switch to bazi:month triggers exactly 1 fetch and fails
    evaluateEffect('bazi:month')
    assert.equal(fetchCount, 1)
    assert.equal(failedKeys['bazi:month'], '500 服务暂时不可用')

    // 2. Subsequent effect re-runs after loadingKey returns to null MUST NOT re-trigger auto-fetch
    for (let i = 0; i < 5; i++) evaluateEffect('bazi:month')
    assert.equal(fetchCount, 1, 'failed preview key must not infinitely re-trigger auto-fetch')

    // 3. Switching to a different uncached tab (ziwei:month) still auto-fetches once cleanly
    evaluateEffect('ziwei:month')
    assert.equal(fetchCount, 2)
    evaluateEffect('ziwei:month')
    assert.equal(fetchCount, 2)

    // 4. Explicit retry clears the failed flag for bazi:month, allowing a single new fetch
    failedKeys = clearNatalFailedKey(failedKeys, 'bazi:month')
    assert.equal('bazi:month' in failedKeys, false)
    assert.equal(failedKeys['ziwei:month'], '500 服务暂时不可用')
    assert.equal(
      shouldAutoFetchNatalChart({
        live: true,
        expanded: true,
        birthReady: true,
        key: 'bazi:month',
        charts,
        loadingKey: null,
        failedKeys,
      }),
      true,
    )
    evaluateEffect('bazi:month')
    assert.equal(fetchCount, 3)
    evaluateEffect('bazi:month')
    assert.equal(fetchCount, 3)

    // 5. Cached key or collapsed panel never triggers auto-fetch
    assert.equal(
      shouldAutoFetchNatalChart({
        live: true,
        expanded: true,
        birthReady: true,
        key: 'bazi:natal',
        charts,
        loadingKey: null,
        failedKeys: {},
      }),
      false,
    )
    assert.equal(
      shouldAutoFetchNatalChart({
        live: true,
        expanded: false,
        birthReady: true,
        key: 'bazi:month',
        charts,
        loadingKey: null,
        failedKeys: {},
      }),
      false,
    )
  })
})

// ── 2. Vite SSR Component Render Verification ────────────────────────────────────────────────────────────────

describe('ReflectView lens components SSR rendering', () => {
  let server: ViteDevServer
  let natalMod: typeof import('../src/views/reflect/NatalChartsPanel.tsx')
  let askMod: typeof import('../src/views/reflect/AskLensDrawer.tsx')
  let listMod: typeof import('../src/views/reflect/OutlooksAndCrosschecksSection.tsx')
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
    natalMod = (await server.ssrLoadModule('/src/views/reflect/NatalChartsPanel.tsx')) as typeof natalMod
    askMod = (await server.ssrLoadModule('/src/views/reflect/AskLensDrawer.tsx')) as typeof askMod
    listMod = (await server.ssrLoadModule('/src/views/reflect/OutlooksAndCrosschecksSection.tsx')) as typeof listMod
    inspectorMod = (await server.ssrLoadModule('/src/shell/inspector/ReflectInspector.tsx')) as typeof inspectorMod
    clientMod = (await server.ssrLoadModule('/src/conn/client.ts')) as typeof clientMod
  })

  after(async () => {
    await server?.close()
  })

  it('NatalChartsPanel renders quiet CTA when birth is unset, live Bazi/Ziwei cards when ready, error retry state, and collapsed summary', () => {
    const emptyHtml = renderToStaticMarkup(
      React.createElement(natalMod.NatalChartsPanel, {
        initialBirthReady: false,
        onOpenSettings: () => {},
      }),
    )
    assert.ok(emptyHtml.includes('data-testid="natal-charts-empty"'))
    assert.ok(emptyHtml.includes('填写出生信息后，这里会常驻你的八字与紫微命盘'))
    assert.ok(emptyHtml.includes('data-testid="natal-setup-profile-btn"'))

    const baziHtml = renderToStaticMarkup(
      React.createElement(natalMod.NatalChartsPanel, {
        initialBirthReady: true,
        initialLens: 'bazi',
        initialMethod: 'natal',
        initialCharts: { 'bazi:natal': FICTIONAL_BAZI },
        onOpenSettings: () => {},
      }),
    )
    assert.ok(baziHtml.includes('我的命盘（八字 · 紫微）'))
    assert.ok(baziHtml.includes('八字四柱') && baziHtml.includes('紫微十二宫'))
    assert.ok(baziHtml.includes('本命') && baziHtml.includes('流月'))
    assert.ok(baziHtml.includes('data-testid="bazi-chart-card"'))
    assert.ok(baziHtml.includes('丙火'))

    const ziweiHtml = renderToStaticMarkup(
      React.createElement(natalMod.NatalChartsPanel, {
        initialBirthReady: true,
        initialLens: 'ziwei',
        initialMethod: 'month',
        initialCharts: { 'ziwei:month': FICTIONAL_ZIWEI },
        onOpenSettings: () => {},
      }),
    )
    assert.ok(ziweiHtml.includes('data-testid="ziwei-chart-card"'))
    assert.ok(ziweiHtml.includes('土五局') && ziweiHtml.includes('紫微'))

    const errHtml = renderToStaticMarkup(
      React.createElement(natalMod.NatalChartsPanel, {
        initialBirthReady: true,
        initialLens: 'bazi',
        initialMethod: 'month',
        initialFailedKeys: { 'bazi:month': '主节点排盘服务暂时超时' },
        onOpenSettings: () => {},
      }),
    )
    assert.ok(errHtml.includes('data-testid="natal-charts-error"'))
    assert.ok(errHtml.includes('主节点排盘服务暂时超时'))
    assert.ok(errHtml.includes('data-testid="natal-retry-btn"') && errHtml.includes('重试'))

    const collapsedHtml = renderToStaticMarkup(
      React.createElement(natalMod.NatalChartsPanel, {
        initialBirthReady: true,
        defaultExpanded: false,
        initialCharts: { 'bazi:natal': FICTIONAL_BAZI },
        onOpenSettings: () => {},
      }),
    )
    assert.ok(collapsedHtml.includes('data-expanded="false"'))
    assert.ok(collapsedHtml.includes('data-testid="natal-collapsed-summary"'))
    assert.ok(collapsedHtml.includes('丙火 · 偏强'))
    assert.equal(collapsedHtml.includes('data-testid="bazi-chart-card"'), false)
  })

  it('AskLensDrawer renders 3 lenses, methods, casting picker, matter/revisit presets, preview card, mode badge, birth CTA, and 渎则不告 input', () => {
    const liuyaoHtml = renderToStaticMarkup(
      React.createElement(askMod.AskLensDrawer, {
        lenses: [],
        executor: { configured: 'auto', active: null, ready: false, reason: '未开启离线模型' },
        birthReady: false,
        matters: [makeMatter()],
        today: '2031-12-06',
        initialLens: 'liuyao',
        initialMethod: 'cast',
        initialPreviewChart: FICTIONAL_LIUYAO,
        initialShowChangedBecause: true,
        onSubmitted: () => {},
        onOpenSettings: () => {},
      }),
    )
    assert.ok(liuyaoHtml.includes('data-testid="ask-lens-bazi"'))
    assert.ok(liuyaoHtml.includes('data-testid="ask-lens-ziwei"'))
    assert.ok(liuyaoHtml.includes('data-testid="ask-lens-liuyao"'))
    assert.ok(liuyaoHtml.includes('八字') && liuyaoHtml.includes('紫微') && liuyaoHtml.includes('六爻'))
    assert.ok(liuyaoHtml.includes('data-testid="ask-cast-method-row"'))
    assert.ok(liuyaoHtml.includes('三钱法') && liuyaoHtml.includes('大衍筮法') && liuyaoHtml.includes('时间起卦'))
    assert.ok(liuyaoHtml.includes('桌面端工作台收口'))
    assert.ok(liuyaoHtml.includes('3天后') && liuyaoHtml.includes('1周后') && liuyaoHtml.includes('1个月后'))
    assert.ok(liuyaoHtml.includes('先看排盘预览'))
    assert.ok(liuyaoHtml.includes('本地排盘初解'))
    assert.ok(liuyaoHtml.includes('data-testid="ask-preview-area"'))
    assert.ok(liuyaoHtml.includes('data-testid="hexagram-card"'))
    assert.ok(liuyaoHtml.includes('data-testid="ask-changed-because-box"'))
    assert.equal(liuyaoHtml.includes('data-testid="ask-birth-required"'), false, 'liuyao:cast never requires birth')

    const baziBlockedHtml = renderToStaticMarkup(
      React.createElement(askMod.AskLensDrawer, {
        lenses: [],
        executor: { configured: 'auto', active: 'local', ready: true, reason: null },
        birthReady: false,
        initialLens: 'bazi',
        initialMethod: 'natal',
        onSubmitted: () => {},
        onOpenSettings: () => {},
      }),
    )
    assert.ok(baziBlockedHtml.includes('离线深度解读'))
    assert.ok(baziBlockedHtml.includes('data-testid="ask-birth-required"'))
    assert.ok(baziBlockedHtml.includes('data-testid="ask-birth-setup-btn"'))
  })

  it('OutlooksAndCrosschecksSection renders ai slot label, chart summaries, frozen lock pill, mode tag, and 待回看 badge', () => {
    const readings: Reading[] = [
      makeReading({ id: 'rd-liuyao', lens: 'liuyao', method: 'cast', chart_data: FICTIONAL_LIUYAO, interpretation_mode: 'local_engine' }),
      makeReading({
        id: 'rd-bazi',
        lens: 'bazi',
        method: 'month',
        chart_data: FICTIONAL_BAZI,
        interpretation_mode: 'offline_llm',
        claims: [{ claim: '下月再看', revisit_at: '2031-12-28', look_for: null }],
      }),
      makeReading({
        id: 'rd-ziwei',
        lens: 'ziwei',
        method: 'zhanbu',
        chart_data: FICTIONAL_ZIWEI,
        frozen_hash: null,
        claims: [],
      }),
    ]
    const html = renderToStaticMarkup(
      React.createElement(listMod.OutlooksAndCrosschecksSection, {
        allOutlooks: [],
        crosschecks: [makeCrosscheck()],
        readings,
        selection: null,
        onSelect: () => {},
        today: '2031-12-06',
      }),
    )
    assert.ok(html.includes('模型判断 (1)'), 'ai source slot must render as 模型判断')
    assert.ok(html.includes('六爻 · 起卦') && html.includes('水火既济 → 泽火革'))
    assert.ok(html.includes('八字 · 流月') && html.includes('丙火 · 偏强'))
    assert.ok(html.includes('紫微 · 紫占') && html.includes('命宫·紫微天府'))
    assert.ok(html.includes('data-testid="reading-frozen-pill"') && html.includes('已冻结'))
    assert.ok(html.includes('初解') && html.includes('深解'))
    // Only rd-liuyao has a due claim (2031-12-04 <= 2031-12-06)
    const dueMatches = html.match(/data-testid="reading-due-badge"/g) ?? []
    assert.equal(dueMatches.length, 1, 'only readings with unrevisited due claims show 待回看')
  })

  it('ReflectInspector renders LensChartCard, frozen_hash seal, per-claim revisit buttons, revisits timeline, and crosscheck mini-form', () => {
    const rdWithChart = makeReading({
      id: 'rd-inspect-1',
      interpretation_mode: 'local_engine',
      revisits: [
        { id: 'rv-10', claim_idx: null, ts: new Date(2031, 11, 2, 18, 0).getTime(), text: '刚冻结时留个备注', feeling: 'neutral', src: 'owner@client' },
        { id: 'rv-11', claim_idx: 1, ts: new Date(2031, 11, 5, 19, 0).getTime(), text: '返工确实下降了', feeling: 'resonant', src: 'owner@client' },
      ],
    })
    const rdLegacy = makeReading({
      id: 'rd-inspect-legacy',
      chart_data: undefined,
      frozen_hash: '9988776655443322',
      interpretation_mode: 'offline_llm',
      claims: [],
      revisits: [],
    })
    clientMod.store.current('reading', rdWithChart, 1)
    clientMod.store.current('reading', rdLegacy, 2)

    const html = renderToStaticMarkup(
      React.createElement(inspectorMod.ReflectInspector, {
        kind: 'reading',
        id: 'rd-inspect-1',
        today: '2031-12-06',
        initialCrosscheckOpen: true,
        onSelect: () => {},
      }),
    )
    assert.ok(html.includes('data-testid="inspector-lens-chart"'))
    assert.ok(html.includes('data-testid="hexagram-card"'))
    assert.ok(html.includes('原文已冻结 · #f0e1d2c3'))
    assert.ok(html.includes('本地排盘初解'))
    // Claim 0 is due on 2031-12-06, claim 1 is revisited & future
    assert.ok(html.includes('data-testid="claim-due-badge-0"') && html.includes('已到回看日'))
    assert.equal(html.includes('data-testid="claim-due-badge-1"'), false)
    assert.ok(html.includes('留意信号：是否临时增加两个需求'))
    assert.ok(html.includes('data-testid="claim-0-feel-resonant"') && html.includes('有共鸣'))
    assert.ok(html.includes('data-testid="claim-0-feel-neutral"') && html.includes('一般'))
    assert.ok(html.includes('data-testid="claim-0-feel-not_yet"') && html.includes('还没看出来'))
    // Full revisits history timeline
    assert.ok(html.includes('data-testid="inspector-revisits-timeline"'))
    assert.ok(html.includes('整份读盘') && html.includes('刚冻结时留个备注'))
    assert.ok(html.includes('观察点 #2') && html.includes('说中了') && html.includes('返工确实下降了'))
    // Inline crosscheck creation mini-form
    assert.ok(html.includes('与事实对照（新建交叉验证）'))
    assert.ok(html.includes('data-testid="inspector-crosscheck-form"'))
    assert.ok(html.includes('data-testid="inspector-crosscheck-facts"'))

    // Legacy text-only reading still shows verification seal & mode pill without chart card
    const legacyHtml = renderToStaticMarkup(
      React.createElement(inspectorMod.ReflectInspector, {
        kind: 'reading',
        id: 'rd-inspect-legacy',
        today: '2031-12-06',
        onSelect: () => {},
      }),
    )
    assert.equal(legacyHtml.includes('data-testid="inspector-lens-chart"'), false)
    assert.ok(legacyHtml.includes('原文已冻结 · #99887766'))
    assert.ok(legacyHtml.includes('离线深度解读'))
  })
})

// ── 3. Strict CSP, Tone & Stylesheet Guardrails ──────────────────────────────────────────────────────────────

describe('Strict CSP, tone, and reduced-motion guardrails for Issue #272 files', () => {
  const ownedSourceFiles = [
    path.join(webSrc, 'views/ReflectView.tsx'),
    path.join(webSrc, 'views/reflect/NatalChartsPanel.tsx'),
    path.join(webSrc, 'views/reflect/AskLensDrawer.tsx'),
    path.join(webSrc, 'views/reflect/OutlooksAndCrosschecksSection.tsx'),
    path.join(webSrc, 'views/reflect/lens-reflect-helpers.ts'),
    path.join(webSrc, 'shell/inspector/ReflectInspector.tsx'),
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
  ]

  it('owned TSX/TS files contain zero unsafe HTML, remote URLs, or banned tone terms', () => {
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
  })

  it('lens-reflect.css is strictly local, uses workbench tokens, and respects prefers-reduced-motion', () => {
    const css = readFileSync(path.join(webSrc, 'styles/lens-reflect.css'), 'utf8')
    assert.equal(/https?:\/\/|@import\s+url/i.test(css), false, 'lens-reflect.css must not load remote resources')
    assert.ok(css.includes('var(--bg-surface)') && css.includes('var(--accent-soft)'))
    assert.ok(css.includes('light-dark('))
    assert.ok(css.includes('@media (prefers-reduced-motion: reduce)'))
  })

  it('NatalChartsPanel guards lazy-fetch with shouldAutoFetchNatalChart and per-key failedKeys', () => {
    const src = readFileSync(path.join(webSrc, 'views/reflect/NatalChartsPanel.tsx'), 'utf8')
    assert.ok(src.includes('shouldAutoFetchNatalChart('))
    assert.ok(src.includes('clearNatalFailedKey('))
    assert.ok(src.includes('failedKeys'))
    assert.ok(src.includes('prevBirthReadyRef'))
  })
})
