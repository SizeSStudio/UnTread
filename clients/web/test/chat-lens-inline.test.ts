// Unit, SSR render, conflict-retry, and strict CSP guardrail tests for Issue #285:
// - Chat timeline inline lens_reading cards (extractReadingIdsFromToolItems, estimateSegmentHeight,
//   TOOL_LABEL_ZH/KEY_ARG_BY_TOOL, InlineReadingCard SSR)
// - Mirror -> VOICE.md pre-fill seed (zero chart text, explicit confirm-before-write)
// - Mirror -> self/practice.md 1-click collapsible approval loop (append + 409 conflict reload retry)
// - ShareLensCardModal integration across InlineReadingCard, ChatLensComposerCard, FirstImpressionMirrorCard, and lens/index.ts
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
  Reading,
  ZiweiChartData,
  type Item,
} from '../../../protocol/api/entities.ts'
import { MirrorRes } from '../../../protocol/api/ledgers.ts'
import type { ReadConn } from '../../shared/src/w5/fetch.ts'
import { EARTHLY_BRANCHES, computeSanfang } from '../src/components/lens/helpers.ts'
import {
  KEY_ARG_BY_TOOL,
  TOOL_LABEL_ZH,
  extractReadingIdsFromToolItems,
  friendlyToolName,
  toolHeadline,
} from '../src/lib/chat-ergonomics.ts'
import {
  INLINE_READING_CARD_HEIGHT,
  estimateSegmentHeight,
} from '../src/lib/chat-timeline.ts'
import type { ChatTimelineSegment } from '../src/lib/task-steps.ts'
import { VOICE_PREFS, composeVoiceDraft } from '../src/lib/voice.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webRoot = path.resolve(here, '..')
const webSrc = path.join(webRoot, 'src')
const BANNED_TERM = '\u4e3b\u4eba'

// ── Strictly Fictional Fixtures ──────────────────────────────────────────────────────────────────────────────

function mkToolItem(over: Partial<Item> = {}): Item {
  return {
    id: 'it-1',
    lane: 'console:main',
    run_id: 'run-1',
    kind: 'tool',
    status: 'done',
    ts: 1_900_000_000_000,
    ended: 1_900_000_001_000,
    name: 'lens_reading',
    call_id: 'call-1',
    body: { args: { lens: 'liuyao', question: '虚构：下周合作节奏' }, result: '已写入解读账本：\n\n解读 #42 · 六爻' },
    blob: null,
    truncated: false,
    live_key: null,
    ...over,
  }
}

const FICTIONAL_BAZI: BaziChartData = BaziChartData.parse({
  kind: 'bazi',
  calendar: 'solar',
  solarDate: '2030-03-15',
  trueSolarTime: '2030-03-15 09:12',
  lunarLabel: '庚戌年二月十二 巳时',
  gender: 'female',
  place: '测试城',
  dayMaster: {
    stem: '甲',
    element: '木',
    polarity: '阳',
    strength: '中和',
    favorable: ['水', '木'],
  },
  pillars: [
    {
      key: 'year',
      label: '年柱',
      stem: '庚',
      branch: '戌',
      stemElement: '金',
      branchElement: '土',
      tenGod: '七杀',
      hiddenStems: [{ stem: '戊', element: '土', tenGod: '偏财' }],
      nayin: '钗钏金',
      lifeStage: '养',
    },
    {
      key: 'month',
      label: '月柱',
      stem: '己',
      branch: '卯',
      stemElement: '土',
      branchElement: '木',
      tenGod: '正财',
      hiddenStems: [{ stem: '乙', element: '木', tenGod: '劫财' }],
      nayin: '城头土',
      lifeStage: '帝旺',
    },
    {
      key: 'day',
      label: '日柱',
      stem: '甲',
      branch: '子',
      stemElement: '木',
      branchElement: '水',
      tenGod: '日主',
      hiddenStems: [{ stem: '癸', element: '水', tenGod: '正印' }],
      nayin: '海中金',
      lifeStage: '沐浴',
    },
    {
      key: 'hour',
      label: '时柱',
      stem: '己',
      branch: '巳',
      stemElement: '土',
      branchElement: '火',
      tenGod: '正财',
      hiddenStems: [{ stem: '丙', element: '火', tenGod: '食神' }],
      nayin: '大林木',
      lifeStage: '病',
    },
  ],
  elements: [
    { element: '木', count: 2, percent: 25 },
    { element: '火', count: 1, percent: 12.5 },
    { element: '土', count: 3, percent: 37.5 },
    { element: '金', count: 1, percent: 12.5 },
    { element: '水', count: 1, percent: 12.5 },
  ],
  voidBranches: ['戌', '亥'],
  dayunStartAge: 4,
  dayun: [{ stem: '庚', branch: '辰', startAge: 4, endAge: 13, startYear: 2034, tenGod: '七杀', active: true }],
})

const FICTIONAL_ZIWEI: ZiweiChartData = ZiweiChartData.parse({
  kind: 'ziwei',
  mode: 'natal',
  solarDate: '2030-03-15',
  trueSolarTime: '2030-03-15 09:12',
  lunarLabel: '庚戌年二月十二 巳时',
  gender: 'female',
  place: '测试城',
  bureau: '水二局',
  mingBranch: '寅',
  shenBranch: '申',
  mingMaster: '禄存',
  shenMaster: '天同',
  yearStem: '庚',
  sihua: { lu: '太阳', quan: '武曲', ke: '太阴', ji: '天同' },
  palaces: EARTHLY_BRANCHES.map((branch, idx) => ({
    branch,
    stem: '甲',
    name: idx === 2 ? '命宫' : `${branch}宫`,
    ...(branch === '寅' ? { isMing: true } : {}),
    ...(branch === '申' ? { isShen: true } : {}),
    majorStars: branch === '寅' ? [{ name: '紫微', brightness: '庙' }] : [],
    auxStars: [],
    sanfang: computeSanfang(branch),
  })),
})

const FICTIONAL_LIUYAO: LiuyaoChartData = LiuyaoChartData.parse({
  kind: 'liuyao',
  castMethod: 'coins',
  castTime: '2030-03-15 10:00',
  ganzhi: { year: '庚戌', month: '己卯', day: '甲子', hour: '己巳' },
  voidBranches: ['戌', '亥'],
  question: '虚构：下周要不要推进这项新合作',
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
    plainSummary: '局面接近成形，收口阶段重在守住边界。',
  },
  transformed: {
    name: '泽火革',
    shortName: '革',
    number: 49,
    upperTrigram: '兑',
    lowerTrigram: '离',
    guaCi: '巳日乃孚，元亨利贞，悔亡。',
    plainSummary: '条件齐备后再做边界调整。',
  },
  lines: [
    { position: 1, label: '初九', value: 7, yinYang: 'yang', moving: false, branch: '卯', element: '木', relative: '子孙', spirit: '青龙', isYing: true, yaoCi: '曳其轮，濡其尾，无咎。' },
    { position: 2, label: '六二', value: 8, yinYang: 'yin', moving: false, branch: '丑', element: '土', relative: '官鬼', spirit: '朱雀', yaoCi: '妇丧其茀，勿逐，七日得。' },
    { position: 3, label: '九三', value: 9, yinYang: 'yang', moving: true, changedTo: 'yin', branch: '亥', element: '水', relative: '兄弟', spirit: '勾陈', isShi: true, yaoCi: '高宗伐鬼方，三年克之。' },
    { position: 4, label: '六四', value: 8, yinYang: 'yin', moving: false, branch: '亥', element: '水', relative: '兄弟', spirit: '腾蛇', yaoCi: '繻有衣袽，终日戒。' },
    { position: 5, label: '九五', value: 7, yinYang: 'yang', moving: false, branch: '戌', element: '土', relative: '官鬼', spirit: '白虎', yaoCi: '东邻杀牛，不如西邻之禴祭。' },
    { position: 6, label: '上六', value: 6, yinYang: 'yin', moving: true, changedTo: 'yang', branch: '子', element: '水', relative: '兄弟', spirit: '玄武', yaoCi: '濡其首，厉。' },
  ],
  movingPositions: [3, 6],
  ruleHint: '两爻动，参看九三与上六爻辞。',
})

const FICTIONAL_READING: Reading = Reading.parse({
  id: '42',
  ts: 1_900_000_000_000,
  lens: 'liuyao',
  lens_name: '六爻',
  method: 'cast',
  method_label: '观象系辞',
  profile_version: null,
  question: '虚构：下周要不要推进这项新合作',
  horizon: 'matter',
  period: null,
  matter_id: 9,
  outlook_id: null,
  reading: '先把手头收尾边界确认清楚，再谈新增范围。后续看下周三的排期核对结果。',
  notice: ['先核对当前已有排期的收口边界', '别在对方需求未定稿前过早承诺交付日期'],
  claims: [
    { claim: '一周内对方范围仍会微调', revisit_at: '2030-03-22', look_for: '书面需求变更单' },
  ],
  chart_ref: null,
  frozen_hash: 'a1b2c3d4e5f60718',
  status: 'done',
  error: null,
  requested_by: 'owner',
  done_at: 1_900_000_001_200,
  revisits: [
    {
      id: 'rv-1',
      claim_idx: 0,
      ts: 1_900_000_500_000,
      text: '确实在周四收到了补充边界清单。',
      feeling: 'resonant',
      src: 'owner@client',
    },
  ],
  chart_data: FICTIONAL_LIUYAO,
  interpretation_mode: 'local_engine',
})

const FICTIONAL_MIRROR_RICH: MirrorRes = MirrorRes.parse({
  birth_ready: true,
  bazi: FICTIONAL_BAZI,
  ziwei: FICTIONAL_ZIWEI,
  intro: '虚构初识镜像：三条可校准的节奏假设。',
  reading_id: '77',
  voice_ready: false,
  hypotheses: [
    {
      id: 'm1',
      index: 1,
      title: '先求稳再加速',
      body: '重大决策前习惯先把底线核实一遍。',
      source_cue: '甲子日柱 · 命宫紫微',
      feedback: 'not_quite',
      owner_note: '我烦躁的时候先给我结论，别绕弯子',
    },
    {
      id: 'm2',
      index: 2,
      title: '收口时容易分心',
      body: '临近尾声如果又来新机会，容易两头拉扯。',
      source_cue: '财星透出',
      feedback: 'resonant',
      owner_note: '给方案时顺手把时间代价写清楚',
    },
  ],
  voice_suggestion: {
    recommended_prefs: ['shorter', 'reasons', 'unknown_pref_ignored'],
    rationale: '你更看重先给明确判断并附一句现实依据，少铺垫会更顺手。',
  },
  practice_suggestion: {
    title: '收尾前先守边界',
    body: '每逢新事项插队，先写下当前主线的剩余工时与硬截止，再决定是否接下。',
    markdown_snippet: '## 本阶段功课\n- 接新事项前先核对现有收口余量，不在信息未齐时口头答应。',
  },
})

// ── 1. Pure Helpers: extractReadingIdsFromToolItems, estimateSegmentHeight, TOOL_LABEL_ZH ───────────────────

describe('Chat inline lens reading helpers (#285)', () => {
  it('extractReadingIdsFromToolItems matches sync & async lens_reading, rejects error:, deduplicates, and ignores other tools', () => {
    const items: Item[] = [
      // Sync local_engine output
      mkToolItem({
        id: 't1',
        name: 'lens_reading',
        status: 'done',
        body: {
          args: { lens: 'liuyao', question: '虚构：是否推进' },
          result: '已写入解读账本（本地排盘初解，写下后不改）：\n\n解读 #108 · 六爻（观象系辞）\n参考旧解读 #99',
        },
      }),
      // Async queued output with MCP prefix
      mkToolItem({
        id: 't2',
        name: 'mcp_untread_lens_reading',
        status: 'done',
        body: {
          args: { lens: 'bazi', question: '虚构：本月节律' },
          result: '已排上：解读 #205，结果会回到这个对话。先跟我说一声在看，不要编结果。',
        },
      }),
      // Duplicate reading ID should be deduplicated
      mkToolItem({
        id: 't3',
        name: 'lens_reading',
        status: 'done',
        body: { result: '已排上：解读#108，结果会回到这个对话。' },
      }),
      // Error result starting with "error:" must be ignored even when mentioning 解读 #id
      mkToolItem({
        id: 't4',
        name: 'lens_reading',
        status: 'done',
        body: { result: 'error: 渎则不告：解读 #309 已经看过一次，请写明变化原因' },
      }),
      // Running lens_reading must be ignored
      mkToolItem({
        id: 't5',
        name: 'lens_reading',
        status: 'running',
        body: { result: '已排上：解读 #401' },
      }),
      // Tool with error status must be ignored
      mkToolItem({
        id: 't6',
        name: 'lens_reading',
        status: 'error',
        body: { result: '解读 #402' },
      }),
      // Other tools mentioning 解读 #id must be ignored
      mkToolItem({
        id: 't7',
        name: 'readings_query',
        status: 'done',
        body: { result: '解读 #505 · 历史记录' },
      }),
      mkToolItem({
        id: 't8',
        name: 'reading_revisit',
        status: 'done',
        body: { result: '记下了（解读 #506 的回看）' },
      }),
      // Non-tool item must be ignored
      mkToolItem({
        id: 't9',
        kind: 'assistant',
        name: 'lens_reading',
        status: 'done',
        body: { result: '解读 #507' },
      }),
      // Non-string result safely ignored
      mkToolItem({
        id: 't10',
        name: 'lens_reading',
        status: 'done',
        body: { result: { id: 508 } },
      }),
      // Over-15-digit numeric ID rejected cleanly
      mkToolItem({
        id: 't11',
        name: 'lens_reading',
        status: 'done',
        body: { result: '已排上：解读 #12345678901234567890' },
      }),
    ]

    assert.deepEqual(extractReadingIdsFromToolItems(items), ['108', '205'])
  })

  it('estimateSegmentHeight bumps height ONLY for tools segments containing completed lens_reading IDs', () => {
    const plainToolsSeg: ChatTimelineSegment = {
      kind: 'tools',
      key: 'tools-plain',
      items: [
        mkToolItem({ id: 'a1', name: 'kb_search', body: { args: { query: '周报' }, result: '找到 3 条' } }),
        mkToolItem({ id: 'a2', name: 'readings_query', body: { args: { lens: 'liuyao' }, result: '解读 #12' } }),
      ],
    }
    assert.equal(estimateSegmentHeight(plainToolsSeg), 36, 'non-lens tools segment height stays strictly 36px')

    const errorLensSeg: ChatTimelineSegment = {
      kind: 'tools',
      key: 'tools-err',
      items: [
        mkToolItem({ id: 'e1', name: 'lens_reading', body: { result: 'error: 渎则不告：解读 #42' } }),
      ],
    }
    assert.equal(estimateSegmentHeight(errorLensSeg), 36, 'errored lens_reading must not inflate height')

    const oneReadingSeg: ChatTimelineSegment = {
      kind: 'tools',
      key: 'tools-one',
      items: [
        mkToolItem({ id: 'r1', name: 'lens_reading', body: { result: '已写入解读账本：\n\n解读 #42 · 六爻' } }),
      ],
    }
    assert.equal(estimateSegmentHeight(oneReadingSeg), 36 + INLINE_READING_CARD_HEIGHT)
    assert.ok(INLINE_READING_CARD_HEIGHT >= 260 && INLINE_READING_CARD_HEIGHT <= 320)

    const twoReadingsSeg: ChatTimelineSegment = {
      kind: 'tools',
      key: 'tools-two',
      items: [
        mkToolItem({ id: 'r1', name: 'lens_reading', body: { result: '解读 #42' } }),
        mkToolItem({ id: 'r2', name: 'lens_reading', body: { result: '解读 #43' } }),
      ],
    }
    assert.equal(estimateSegmentHeight(twoReadingsSeg), 36 + 2 * INLINE_READING_CARD_HEIGHT)
  })

  it('covers lens_reading, readings_query, reading_revisit, and crosscheck_submit in TOOL_LABEL_ZH & KEY_ARG_BY_TOOL', () => {
    for (const tool of ['lens_reading', 'readings_query', 'reading_revisit', 'crosscheck_submit'] as const) {
      assert.ok(TOOL_LABEL_ZH[tool], `TOOL_LABEL_ZH must include ${tool}`)
      assert.ok(KEY_ARG_BY_TOOL[tool]?.length, `KEY_ARG_BY_TOOL must include ${tool}`)
      assert.equal(friendlyToolName(`mcp_untread_${tool}`), TOOL_LABEL_ZH[tool])
    }

    assert.equal(
      toolHeadline(mkToolItem({ name: 'lens_reading', body: { args: { lens: 'liuyao', question: '虚构：是否推进合作' } } })).arg,
      '虚构：是否推进合作',
    )
    assert.equal(
      toolHeadline(mkToolItem({ name: 'readings_query', body: { args: { lens: 'bazi', period: '2030-03' } } })).arg,
      'bazi',
    )
    assert.equal(
      toolHeadline(mkToolItem({ name: 'reading_revisit', body: { args: { reading_id: 42, text: '虚构回看感受' } } })).arg,
      '虚构回看感受',
    )
    assert.equal(
      toolHeadline(mkToolItem({ name: 'crosscheck_submit', body: { args: { kind: 'matter', question: '虚构对照主题' } } })).arg,
      '虚构对照主题',
    )
  })
})

// ── 2. Vite SSR Tests: InlineReadingCard, VoiceSetup seed, Mirror practice/share, ChatLensComposerCard, Barrel ─

describe('SSR rendering & interactive helpers via Vite (#285)', () => {
  let vite: ViteDevServer
  let lensBarrel: typeof import('../src/components/lens/index.ts')
  let voiceSetupMod: typeof import('../src/views/settings/VoiceSetup.tsx')

  before(async () => {
    vite = await createServer({
      root: webRoot,
      logLevel: 'silent',
      server: { middlewareMode: true, ws: false },
      appType: 'custom',
    })
    lensBarrel = (await vite.ssrLoadModule('/src/components/lens/index.ts')) as typeof import('../src/components/lens/index.ts')
    voiceSetupMod = (await vite.ssrLoadModule('/src/views/settings/VoiceSetup.tsx')) as typeof import('../src/views/settings/VoiceSetup.tsx')
  })

  after(async () => {
    await vite.close()
  })

  it('components/lens/index.ts exports ShareLensCardModal, InlineReadingCard, extractReadingIdsFromToolItems, and share-card-canvas helpers', () => {
    assert.equal(typeof lensBarrel.ShareLensCardModal, 'function')
    assert.equal(typeof lensBarrel.InlineReadingCard, 'function')
    assert.equal(typeof lensBarrel.extractReadingIdsFromToolItems, 'function')
    assert.equal(typeof lensBarrel.extractInlineReadingSummary, 'function')
    assert.equal(typeof lensBarrel.sanitizeSharePayload, 'function')
    assert.equal(typeof lensBarrel.renderShareCardToCanvas, 'function')
    assert.equal(typeof lensBarrel.downloadShareCardPng, 'function')
    assert.equal(typeof lensBarrel.copyCanvasToClipboard, 'function')
    assert.equal(typeof lensBarrel.buildShareCardFilename, 'function')
    assert.ok(lensBarrel.SHARE_CARD_PALETTES.light && lensBarrel.SHARE_CARD_PALETTES.dark)
  })

  it('InlineReadingCard SSR renders compact chart, 1-2 line summary, and all 3 quick actions', () => {
    const html = renderToStaticMarkup(
      React.createElement(lensBarrel.InlineReadingCard, {
        readingId: '42',
        initialReading: FICTIONAL_READING,
        conn: null,
        onInspectReading: () => {},
        onShareReading: () => {},
      }),
    )
    assert.ok(html.includes('data-testid="inline-reading-card-42"'))
    assert.ok(html.includes('data-testid="hexagram-card"'))
    assert.ok(html.includes('水火既济'))
    assert.ok(html.includes('本地排盘初解'))
    assert.ok(html.includes('先核对当前已有排期的收口边界'))
    assert.ok(html.includes('查看完整解读与回看'))
    assert.ok(html.includes('与事实对照'))
    assert.ok(html.includes('导出脱敏图'))

    // Fallback summary from first sentence when notice is empty
    const noNoticeReading = Reading.parse({
      ...FICTIONAL_READING,
      id: '43',
      notice: [],
      reading: '## 初解\n先守住已有主线节奏，不要被临时消息带偏。第二句不应截断前句。',
    })
    assert.equal(
      lensBarrel.extractInlineReadingSummary(noNoticeReading),
      '先守住已有主线节奏，不要被临时消息带偏。',
    )

    // Loading/unhydrated fallback renders cleanly without crashing
    const loadingHtml = renderToStaticMarkup(
      React.createElement(lensBarrel.InlineReadingCard, {
        readingId: '99',
        initialReading: null,
        conn: null,
        onInspectReading: () => {},
      }),
    )
    assert.ok(loadingHtml.includes('data-testid="inline-reading-card-99"'))
    assert.ok(loadingHtml.includes('查看完整解读与回看'))
  })

  it('VoiceSetup seed pre-selects valid prefs, populates mirror owner notes, excludes chart text, and shows quiet banner', () => {
    const seed = lensBarrel.buildMirrorVoiceSeed(FICTIONAL_MIRROR_RICH, {
      m1: { feeling: 'not_quite', note: '我烦躁的时候先给我结论，别绕弯子' },
      m2: { feeling: 'resonant', note: '给方案时顺手把时间代价写清楚' },
    })
    assert.ok(seed)
    assert.deepEqual(seed.recommendedPrefs, ['shorter', 'reasons', 'unknown_pref_ignored'])
    assert.deepEqual(seed.ownerNotes, [
      '我烦躁的时候先给我结论，别绕弯子',
      '给方案时顺手把时间代价写清楚',
    ])

    const resolved = voiceSetupMod.resolveVoiceSetupSeed({
      ...seed,
      recommendedPrefs: ['shorter', 'firmer', 'gentler', 'reasons', 'bogus_pref'],
    })
    // Valid prefs only, opposite pair resolved via togglePref (gentler replaces firmer)
    assert.deepEqual(resolved.prefs, ['shorter', 'gentler', 'reasons'])
    assert.equal(resolved.hasSeed, true)
    assert.ok(resolved.words.includes('我烦躁的时候先给我结论，别绕弯子'))

    // Verify ZERO chart text enters the composed VOICE.md draft
    const draft = composeVoiceDraft({ prefs: resolved.prefs, words: resolved.words, date: '2030-03-15' })
    for (const chartToken of ['甲子', '庚戌', '水二局', '紫微', '七杀', '命宫']) {
      assert.equal(draft.includes(chartToken), false, `VOICE.md draft must never include chart text: ${chartToken}`)
    }
    for (const id of resolved.prefs) {
      const rule = VOICE_PREFS.find((p) => p.id === id)!.rule
      assert.ok(draft.includes(rule), `VOICE.md draft should include rule for ${id}`)
    }

    // requestVoiceSetup(seed) / takeVoiceSetupRequest() / takeVoiceSetupSeed() round-trip
    voiceSetupMod.requestVoiceSetup(seed)
    assert.equal(voiceSetupMod.takeVoiceSetupRequest(), true)
    assert.equal(voiceSetupMod.takeVoiceSetupRequest(), false, 'request flag is consumed once')
    const taken = voiceSetupMod.takeVoiceSetupSeed()
    assert.deepEqual(taken?.ownerNotes, seed.ownerNotes)
    assert.equal(voiceSetupMod.takeVoiceSetupSeed(), null, 'seed is consumed once')

    // SSR render of VoiceSetup with seed shows banner, pre-selected aria-pressed="true", populated words & draft
    const seededHtml = renderToStaticMarkup(
      React.createElement(voiceSetupMod.VoiceSetup, {
        birthReady: true,
        initialSeed: seed,
        onClose: () => {},
        onSaved: () => {},
      }),
    )
    assert.ok(seededHtml.includes('data-testid="voice-seed-banner"'))
    assert.ok(seededHtml.includes(voiceSetupMod.VOICE_SEED_BANNER_TEXT))
    assert.ok(seededHtml.includes('你更看重先给明确判断并附一句现实依据'))
    assert.ok(seededHtml.includes('data-testid="voice-pref-shorter"'))
    assert.match(seededHtml, /aria-pressed="true"[^>]*data-testid="voice-pref-shorter"/)
    assert.match(seededHtml, /aria-pressed="true"[^>]*data-testid="voice-pref-reasons"/)
    assert.match(seededHtml, /aria-pressed="false"[^>]*data-testid="voice-pref-casual"/)
    assert.ok(seededHtml.includes('我烦躁的时候先给我结论，别绕弯子'))
    assert.ok(seededHtml.includes('就按这个来'))

    // Without seed: no banner
    const blankHtml = renderToStaticMarkup(
      React.createElement(voiceSetupMod.VoiceSetup, {
        birthReady: false,
        initialSeed: null,
        onClose: () => {},
        onSaved: () => {},
      }),
    )
    assert.equal(blankHtml.includes('data-testid="voice-seed-banner"'), false)
  })

  it('FirstImpressionMirrorCard practice snippet append preserves existing text & handles 409 conflict reload safely', async () => {
    // 1. Pure append helper
    const onEmpty = lensBarrel.appendPracticeSnippet('', '- 每周核对一次边界')
    assert.deepEqual(onEmpty, { nextText: '- 每周核对一次边界\n', alreadyPresent: false })

    const onExisting = lensBarrel.appendPracticeSnippet('# 当下功课\n- 每天早睡', '- 每周核对一次边界')
    assert.deepEqual(onExisting, {
      nextText: '# 当下功课\n- 每天早睡\n\n- 每周核对一次边界\n',
      alreadyPresent: false,
    })

    const onDuplicate = lensBarrel.appendPracticeSnippet('# 当下功课\n- 每周核对一次边界\n', '- 每周核对一次边界')
    assert.equal(onDuplicate.alreadyPresent, true)

    // 2. Conflict reload + retry once succeeds without clobbering concurrent edits
    let getCount = 0
    const putCalls: Array<{ path: string; text: string; hash: string }> = []
    const fakeConn: ReadConn = {
      live: true,
      request: async (_method, reqPath, opts) => {
        assert.equal(reqPath, '/api/v1/self/page')
        assert.equal(opts?.query?.path, 'self/practice.md')
        getCount += 1
        if (getCount === 1) {
          return { status: 200, body: { path: 'self/practice.md', text: '# 原有功课\n- 早起散步', hash: 'h-v1' } }
        }
        return {
          status: 200,
          body: { path: 'self/practice.md', text: '# 原有功课\n- 早起散步\n- 刚刚别处加的一条', hash: 'h-v2' },
        }
      },
    }

    const res = await lensBarrel.savePracticeSuggestionWithConflictRetry({
      conn: fakeConn,
      snippet: '## 本阶段功课\n- 接新事项前先核对现有收口余量',
      putSelfPage: async (p, text, hash) => {
        putCalls.push({ path: p, text, hash })
        if (putCalls.length === 1) {
          return { ok: false, status: 409, error: 'conflict' }
        }
        return { ok: true, status: 200, body: { changed: true, sha: 'abc1234' } }
      },
    })

    assert.equal(res.ok, true)
    assert.equal(res.retriedAfterConflict, true)
    assert.equal(getCount, 2)
    assert.equal(putCalls.length, 2)
    assert.equal(putCalls[0]!.hash, 'h-v1')
    assert.equal(putCalls[1]!.hash, 'h-v2')
    assert.ok(putCalls[1]!.text.includes('- 刚刚别处加的一条'), 'concurrent edit must be preserved on 409 retry')
    assert.ok(putCalls[1]!.text.includes('接新事项前先核对现有收口余量'))

    // 3. Double 409 returns calm non-destructive error
    const doubleConflict = await lensBarrel.savePracticeSuggestionWithConflictRetry({
      conn: fakeConn,
      snippet: '- 第二条测试功课',
      putSelfPage: async () => ({ ok: false, status: 409, error: 'conflict' }),
    })
    assert.equal(doubleConflict.ok, false)
    assert.equal(doubleConflict.retriedAfterConflict, true)
    assert.ok(doubleConflict.error?.includes('self/practice.md'))
  })

  it('FirstImpressionMirrorCard & ChatLensComposerCard SSR render practice approval card and 导出脱敏图 buttons', () => {
    const mirrorHtml = renderToStaticMarkup(
      React.createElement(lensBarrel.FirstImpressionMirrorCard, {
        initialData: FICTIONAL_MIRROR_RICH,
        conn: null,
        onDismiss: () => {},
        onOpenVoiceSetup: () => {},
      }),
    )
    assert.ok(mirrorHtml.includes('data-testid="mirror-share-btn"'))
    assert.ok(mirrorHtml.includes('导出脱敏图'))
    assert.ok(mirrorHtml.includes('data-testid="mirror-practice-card"'))
    assert.ok(mirrorHtml.includes('这一阶段的一句参考功课'))
    assert.ok(mirrorHtml.includes('self/practice.md'))
    assert.ok(mirrorHtml.includes('收尾前先守边界'))
    assert.ok(mirrorHtml.includes('点头记入当下功课'))
    assert.ok(mirrorHtml.includes('接新事项前先核对现有收口余量'))

    // ChatLensComposerCard: 导出脱敏图 appears on rendered result, not on empty form
    const emptyFormHtml = renderToStaticMarkup(
      React.createElement(lensBarrel.ChatLensComposerCard, {
        initialTab: 'liuyao',
        conn: null,
        onClose: () => {},
      }),
    )
    assert.equal(emptyFormHtml.includes('data-testid="lens-share-btn"'), false)

    const resultHtml = renderToStaticMarkup(
      React.createElement(lensBarrel.ChatLensComposerCard, {
        initialTab: 'liuyao',
        initialReading: FICTIONAL_READING,
        conn: null,
        onClose: () => {},
      }),
    )
    assert.ok(resultHtml.includes('data-testid="lens-share-btn"'))
    assert.ok(resultHtml.includes('导出脱敏图'))
  })
})

// ── 3. Strict CSP, Non-Regression & Wiring Guardrails ────────────────────────────────────────────────────────

describe('Strict CSP, zero-regression, and wiring guardrails (#285)', () => {
  const checkedFiles = [
    'components/lens/InlineReadingCard.tsx',
    'components/lens/FirstImpressionMirrorCard.tsx',
    'components/lens/ChatLensComposerCard.tsx',
    'components/lens/index.ts',
    'views/chat/ChatTimeline.tsx',
    'views/ChatView.tsx',
    'views/settings/VoiceSetup.tsx',
    'lib/chat-ergonomics.ts',
    'lib/chat-timeline.ts',
  ] as const

  it('all created/modified TS/TSX files enforce strict ut-app:// CSP and zero banned honorifics', () => {
    for (const rel of checkedFiles) {
      const src = readFileSync(path.join(webSrc, rel), 'utf8')
      assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${rel} must not inject raw HTML`)
      assert.equal(/<iframe\b|<script\b/i.test(src), false, `${rel} must not embed iframe/script`)
      assert.equal(/https?:\/\//.test(src), false, `${rel} must not contain remote URLs`)
      assert.equal(src.includes(BANNED_TERM), false, `${rel} must not contain banned honorific`)
    }
  })

  it('wires ChatTimeline, ChatView, VoiceSetup, and lens-chat.css cleanly with zero non-lens DOM overhead', () => {
    const timeline = readFileSync(path.join(webSrc, 'views/chat/ChatTimeline.tsx'), 'utf8')
    const chatView = readFileSync(path.join(webSrc, 'views/ChatView.tsx'), 'utf8')
    const voiceSetup = readFileSync(path.join(webSrc, 'views/settings/VoiceSetup.tsx'), 'utf8')
    const css = readFileSync(path.join(webSrc, 'styles/lens-chat.css'), 'utf8')

    assert.ok(timeline.includes('extractReadingIdsFromToolItems(seg.items)'))
    assert.ok(timeline.includes('<InlineReadingCard'))
    assert.ok(timeline.includes('<ShareLensCardModal'))
    assert.ok(chatView.includes('onInspectReading={openReadingInInspector}'))
    assert.ok(chatView.includes('requestVoiceSetup(seed)'))

    // Confirm-before-write guarantee in VoiceSetup.tsx: still exactly one putSelfPage call inside confirm()
    assert.equal(voiceSetup.split('putSelfPage(').length - 1, 1)
    assert.match(voiceSetup, /const confirm = async[\s\S]*putSelfPage\(VOICE_PATH/)

    // CSS CSP + reduced motion hygiene
    assert.equal(/https?:\/\/|@import\b|\burl\s*\(/i.test(css), false)
    assert.ok(css.includes('.ut-inline-reading-card'))
    assert.ok(css.includes('.ut-mirror-practice-card'))
    assert.ok(css.includes('@media (prefers-reduced-motion: reduce)'))
    assert.ok(css.includes(':root[data-motion="off"]'))
  })
})
