// Unit, SSR render, and CSP/reduced-motion guardrail tests for Issue #270
// (Porcelain-Slate Bazi, Ziwei 12-Palace, Liuyao Hexagram charts & CityPicker).
// Strictly fictional chart fixtures only.
import assert from 'node:assert/strict'
import { readdirSync, readFileSync } from 'node:fs'
import path from 'node:path'
import { after, before, describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { createServer, type ViteDevServer } from 'vite'
import {
  BaziChartData,
  ChartData,
  LiuyaoChartData,
  ZiweiChartData,
} from '../../../protocol/api/entities.ts'
import {
  EARTHLY_BRANCHES,
  FALLBACK_CITIES,
  SHICHEN_OPTIONS,
  ZIWEI_GRID_SLOTS,
  castStaggerDelayMs,
  computeSanfang,
  elementSlug,
  filterCities,
  findShichenByTime,
  formatFrozenSeal,
  formatInterpretationLabel,
  formatLongitude,
  formatTimezone,
  formatVoidLabel,
  getSanfangRelation,
  mapPalacesToGrid,
  mergeCityResults,
  movingMarker,
  normalizeElementBars,
  resolveLineYang,
  resolveTransformedYang,
  sihuaShortChar,
  sihuaSlug,
  sortLinesTopToBottom,
  ziweiModeLabel,
} from '../src/components/lens/helpers.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webRoot = path.resolve(here, '..')
const lensDir = path.join(webRoot, 'src/components/lens')
const cssPath = path.join(webRoot, 'src/styles/lens-charts.css')
const BANNED_TERM = '\u4e3b\u4eba'

// ── Strictly Fictional Chart Fixtures (validated against protocol schemas) ───────────────────────────────────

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
      hiddenStems: [
        { stem: '戊', element: '土', tenGod: '偏财' },
        { stem: '辛', element: '金', tenGod: '正官' },
      ],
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
      hiddenStems: [
        { stem: '丙', element: '火', tenGod: '食神' },
        { stem: '庚', element: '金', tenGod: '七杀' },
      ],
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
  dayun: [
    { stem: '庚', branch: '辰', startAge: 4, endAge: 13, startYear: 2034, tenGod: '七杀', active: true },
    { stem: '辛', branch: '巳', startAge: 14, endAge: 23, startYear: 2044, tenGod: '正官' },
    { stem: '壬', branch: '午', startAge: 24, endAge: 33, startYear: 2054, tenGod: '偏印' },
  ],
  liunian: { year: 2035, stem: '乙', branch: '卯', tenGod: '劫财' },
  liuyue: { month: 3, term: '惊蛰', stem: '己', branch: '卯', tenGod: '正财' },
})

const PALACE_NAMES_BY_BRANCH: Record<string, { name: string; stem: string; daxian: string }> = {
  寅: { name: '命宫', stem: '戊', daxian: '2-11' },
  丑: { name: '兄弟', stem: '丁', daxian: '12-21' },
  子: { name: '夫妻', stem: '丙', daxian: '22-31' },
  亥: { name: '子女', stem: '丁', daxian: '32-41' },
  戌: { name: '财帛', stem: '丙', daxian: '42-51' },
  酉: { name: '疾厄', stem: '乙', daxian: '52-61' },
  申: { name: '迁移', stem: '甲', daxian: '62-71' },
  未: { name: '交友', stem: '癸', daxian: '72-81' },
  午: { name: '官禄', stem: '壬', daxian: '82-91' },
  巳: { name: '田宅', stem: '辛', daxian: '92-101' },
  辰: { name: '福德', stem: '庚', daxian: '102-111' },
  卯: { name: '父母', stem: '己', daxian: '112-121' },
}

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
  palaces: EARTHLY_BRANCHES.map((branch) => {
    const info = PALACE_NAMES_BY_BRANCH[branch]!
    const isMing = branch === '寅'
    const isShen = branch === '申'
    return {
      branch,
      stem: info.stem,
      name: info.name,
      ...(isMing ? { isMing: true } : {}),
      ...(isShen ? { isShen: true } : {}),
      daxian: info.daxian,
      majorStars: isMing
        ? [{ name: '紫微', brightness: '庙' }, { name: '天府', brightness: '得' }]
        : branch === '午'
          ? [{ name: '太阳', brightness: '旺', sihua: '禄' }]
          : branch === '申'
            ? [{ name: '天同', brightness: '平', sihua: '忌' }]
            : [],
      auxStars: isMing
        ? [
            { name: '左辅', kind: 'auspicious' },
            { name: '文昌', kind: 'auspicious' },
            { name: '擎羊', kind: 'malefic' },
            { name: '天马', kind: 'other' },
          ]
        : [],
      sanfang: computeSanfang(branch),
    }
  }),
  focus: { year: 2035, month: 3, liunianBranch: '卯', liuyueBranch: '巳' },
})

const FICTIONAL_LIUYAO: LiuyaoChartData = LiuyaoChartData.parse({
  kind: 'liuyao',
  castMethod: 'coins',
  castTime: '2030-03-15 10:00',
  ganzhi: { year: '庚戌', month: '己卯', day: '甲子', hour: '己巳' },
  voidBranches: ['戌', '亥'],
  question: '示例项目节奏如何把握',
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
    plainSummary: '基础框架已成，重在守住收尾质量。',
  },
  transformed: {
    name: '泽火革',
    shortName: '革',
    number: 49,
    upperTrigram: '兑',
    lowerTrigram: '离',
    guaCi: '巳日乃孚，元亨利贞，悔亡。',
    plainSummary: '待条件成熟后再作结构切换。',
  },
  nuclear: { name: '火水未济', shortName: '未济', number: 64 },
  lines: [
    { position: 1, label: '初九', value: 9, yinYang: 'yang', moving: true, changedTo: 'yin', branch: '卯', element: '木', relative: '子孙', spirit: '青龙', yaoCi: '曳其轮，濡其尾，无咎。' },
    { position: 2, label: '六二', value: 8, yinYang: 'yin', moving: false, branch: '丑', element: '土', relative: '官鬼', spirit: '朱雀', yaoCi: '妇丧其茀，勿逐，七日得。' },
    { position: 3, label: '九三', value: 7, yinYang: 'yang', moving: false, branch: '亥', element: '水', relative: '兄弟', spirit: '勾陈', isShi: true, isVoid: true, yaoCi: '高宗伐鬼方，三年克之，小人勿用。' },
    { position: 4, label: '六四', value: 8, yinYang: 'yin', moving: false, branch: '申', element: '金', relative: '父母', spirit: '腾蛇', yaoCi: '繻有衣袽，终日戒。' },
    { position: 5, label: '九五', value: 7, yinYang: 'yang', moving: false, branch: '戌', element: '土', relative: '官鬼', spirit: '白虎', yaoCi: '东邻杀牛，不如西邻之禴祭，实受其福。' },
    { position: 6, label: '上六', value: 6, yinYang: 'yin', moving: true, changedTo: 'yang', branch: '子', element: '水', relative: '兄弟', spirit: '玄武', isYing: true, yaoCi: '濡其首，厉。' },
  ],
  movingPositions: [1, 6],
  ruleHint: '二爻动，以本卦二动爻爻辞参看，以上爻为主。',
})

// ── 1. Pure Helpers Unit Tests ────────────────────────────────────────────────────────────────────────────────

describe('Lens chart pure helpers (Bazi, Ziwei, Liuyao, CityPicker/Shichen)', () => {
  it('Bazi helpers normalize Five Elements in 木火土金水 order and format seals/labels', () => {
    const bars = normalizeElementBars([
      { element: '水', count: 2, percent: 25 },
      { element: '木', count: 4, percent: 50 },
    ])
    assert.deepEqual(bars.map((b) => b.element), ['木', '火', '土', '金', '水'])
    assert.equal(bars[0]!.percent, 50)
    assert.equal(bars[1]!.count, 0)
    assert.equal(bars[4]!.slug, 'water')
    assert.equal(elementSlug('火'), 'fire')
    assert.equal(elementSlug('未知'), 'neutral')

    assert.equal(formatVoidLabel(['戌', '亥']), '戌亥')
    assert.equal(formatFrozenSeal('a1b2c3d4e5f67890'), '原文已冻结 · #a1b2c3d4')
    assert.equal(formatFrozenSeal('  '), null)
    assert.equal(formatInterpretationLabel('local_engine'), '本地排盘初解')
    assert.equal(formatInterpretationLabel('offline_llm'), '离线深度解读')
  })

  it('Ziwei 4x4 grid defines authentic clockwise 12-palace order without overlapping center 2x2', () => {
    assert.equal(ZIWEI_GRID_SLOTS.length, 12)
    assert.deepEqual(
      ZIWEI_GRID_SLOTS.map((s) => s.branch),
      ['巳', '午', '未', '申', '辰', '酉', '卯', '戌', '寅', '丑', '子', '亥'],
    )
    // Verify no outer slot collides with center 2x2 (rows 2..3, cols 2..3)
    for (const s of ZIWEI_GRID_SLOTS) {
      const inCenter = (s.row === 2 || s.row === 3) && (s.col === 2 || s.col === 3)
      assert.equal(inCenter, false, `${s.branch} must not sit inside center 2x2`)
    }

    const mapped = mapPalacesToGrid(FICTIONAL_ZIWEI.palaces)
    assert.equal(mapped.length, 12)
    assert.equal(mapped[0]!.slot.branch, '巳')
    assert.equal(mapped[0]!.palace?.name, '田宅')
    assert.equal(mapped[8]!.slot.branch, '寅')
    assert.equal(mapped[8]!.palace?.name, '命宫')

    // 三方四正: 寅 -> 本宫 寅, 三合 午 & 戌, 对宫 申
    const sf = computeSanfang('寅')
    assert.deepEqual(sf, ['寅', '午', '戌', '申'])
    assert.equal(getSanfangRelation('寅', '寅', FICTIONAL_ZIWEI.palaces), 'self')
    assert.equal(getSanfangRelation('寅', '申', FICTIONAL_ZIWEI.palaces), 'opposite')
    assert.equal(getSanfangRelation('寅', '午', FICTIONAL_ZIWEI.palaces), 'trine')
    assert.equal(getSanfangRelation('寅', '戌', FICTIONAL_ZIWEI.palaces), 'trine')
    assert.equal(getSanfangRelation('寅', '子', FICTIONAL_ZIWEI.palaces), null)
    assert.equal(getSanfangRelation(null, '寅', FICTIONAL_ZIWEI.palaces), null)

    assert.equal(ziweiModeLabel('natal'), '本命盘')
    assert.equal(ziweiModeLabel('month'), '流月盘')
    assert.equal(ziweiModeLabel('zhanbu'), '紫占盘')
    assert.equal(sihuaSlug('化禄'), 'lu')
    assert.equal(sihuaShortChar('化忌'), '忌')
  })

  it('Liuyao helpers order lines 6->1, compute moving ○/× markers, transformed polarity, and 700ms bottom-up delays', () => {
    const sorted = sortLinesTopToBottom(FICTIONAL_LIUYAO.lines)
    assert.deepEqual(sorted.map((l) => l.position), [6, 5, 4, 3, 2, 1])

    const topLine = sorted[0]! // pos 6, value 6 老阴动 -> ×, changedTo yang
    const bottomLine = sorted[5]! // pos 1, value 9 老阳动 -> ○, changedTo yin
    const quietLine = sorted[1]! // pos 5, value 7 少阳静 -> null

    assert.equal(resolveLineYang(topLine), false)
    assert.equal(resolveTransformedYang(topLine), true)
    assert.equal(movingMarker(topLine), '×')

    assert.equal(resolveLineYang(bottomLine), true)
    assert.equal(resolveTransformedYang(bottomLine), false)
    assert.equal(movingMarker(bottomLine), '○')

    assert.equal(movingMarker(quietLine), null)
    assert.equal(resolveTransformedYang(quietLine), true)

    assert.equal(castStaggerDelayMs(1), 0)
    assert.equal(castStaggerDelayMs(6), 450) // 450ms delay + 250ms stroke = 700ms calm total
  })

  it('CityPicker and Shichen helpers filter Chinese/pinyin/initials cleanly and merge live hub results', () => {
    assert.ok(FALLBACK_CITIES.length >= 24)
    assert.equal(filterCities(FALLBACK_CITIES, '杭')[0]?.name, '杭州')
    assert.equal(filterCities(FALLBACK_CITIES, 'hangzhou')[0]?.name, '杭州')
    assert.equal(filterCities(FALLBACK_CITIES, 'hz')[0]?.name, '杭州')
    assert.equal(filterCities(FALLBACK_CITIES, '成都')[0]?.name, '成都')
    assert.equal(filterCities(FALLBACK_CITIES, '上海')[0]?.name, '上海')
    assert.equal(filterCities(FALLBACK_CITIES, 'tokyo')[0]?.name, '东京')

    const merged = mergeCityResults(
      [{ name: '示例县', province: '测试省', lon: 119.5, tz: 8 }, { name: '杭州', province: '浙江', lon: 120.155, tz: 8 }],
      FALLBACK_CITIES,
      '杭',
      10,
    )
    assert.equal(merged[0]?.name, '示例县')
    assert.equal(merged.filter((c) => c.name === '杭州').length, 1, 'duplicate city names must be deduplicated')

    assert.equal(SHICHEN_OPTIONS.length, 12)
    assert.equal(findShichenByTime('09:40')?.id, 'si')
    assert.equal(findShichenByTime('23:30')?.id, 'zi')
    assert.equal(findShichenByTime('00:15')?.id, 'zi')
    assert.equal(findShichenByTime('invalid'), null)

    assert.equal(formatLongitude(120.155), '120.16°E')
    assert.equal(formatLongitude(-74.006), '74.01°W')
    assert.equal(formatTimezone(8), 'UTC+8')
    assert.equal(formatTimezone(-5), 'UTC-5')
  })
})

// ── 2. React SSR Rendering Tests (Vite ssrLoadModule + renderToStaticMarkup) ─────────────────────────────────

describe('Lens React components SSR rendering', () => {
  let server: ViteDevServer
  let mod: {
    BaziChartCard: React.ComponentType<Record<string, unknown>>
    ZiweiChartCard: React.ComponentType<Record<string, unknown>>
    HexagramCard: React.ComponentType<Record<string, unknown>>
    LensChartCard: React.ComponentType<Record<string, unknown>>
    CityPicker: React.ComponentType<Record<string, unknown>>
    ShichenPicker: React.ComponentType<Record<string, unknown>>
  }

  before(async () => {
    server = await createServer({
      root: webRoot,
      server: { middlewareMode: true, watch: null },
      appType: 'custom',
      logLevel: 'silent',
    })
    mod = (await server.ssrLoadModule('/src/components/lens/index.ts')) as typeof mod
  })

  after(async () => {
    await server?.close()
  })

  it('BaziChartCard renders header, 4 pillars, Five Elements bar, favorable note, DaYun rail, and compact mode', () => {
    const html = renderToStaticMarkup(
      React.createElement(mod.BaziChartCard, {
        chart: FICTIONAL_BAZI,
        frozenHash: 'bazi9876543210',
        interpretationMode: 'local_engine',
      }),
    )
    assert.ok(html.includes('data-testid="bazi-chart-card"'))
    assert.ok(html.includes('2030-03-15 09:12'))
    assert.ok(html.includes('庚戌年二月十二 巳时'))
    assert.ok(html.includes('测试城'))
    assert.ok(html.includes('日主') && html.includes('甲木 · 阳'))
    assert.ok(html.includes('中和'))
    assert.ok(html.includes('空亡') && html.includes('戌亥'))
    for (const key of ['year', 'month', 'day', 'hour']) {
      assert.ok(html.includes(`data-testid="bazi-pillar-${key}"`))
    }
    assert.ok(html.includes('钗钏金') && html.includes('帝旺'))
    assert.ok(html.includes('data-testid="bazi-elements-bar"'))
    assert.ok(html.includes('喜用参考') && html.includes('水、木'))
    assert.ok(html.includes('data-testid="bazi-dayun-rail"'))
    assert.ok(html.includes('庚辰') && html.includes('当运'))
    assert.ok(html.includes('流年 2035') && html.includes('惊蛰'))
    assert.ok(html.includes('原文已冻结 · #bazi9876'))
    assert.ok(html.includes('本地排盘初解'))

    const compactHtml = renderToStaticMarkup(
      React.createElement(mod.BaziChartCard, { chart: FICTIONAL_BAZI, compact: true }),
    )
    assert.ok(compactHtml.includes('data-compact="true"'))
  })

  it('ZiweiChartCard renders 12-palace 4x4 square grid in clockwise order, center plate, sihua, and compact truncation', () => {
    const html = renderToStaticMarkup(
      React.createElement(mod.ZiweiChartCard, {
        chart: FICTIONAL_ZIWEI,
        interpretationMode: 'offline_llm',
      }),
    )
    assert.ok(html.includes('data-testid="ziwei-palace-grid"'))
    assert.ok(html.includes('data-testid="ziwei-center-plate"'))
    assert.ok(html.includes('本命盘') && html.includes('水二局'))
    assert.ok(html.includes('命主') && html.includes('禄存') && html.includes('身主') && html.includes('天同'))
    assert.ok(html.includes('庚干四化') && html.includes('太阳') && html.includes('武曲') && html.includes('太阴'))
    assert.ok(html.includes('离线深度解读'))

    // Confirm all 12 branches render in exact 4x4 grid DOM order
    const order = ['巳', '午', '未', '申', '辰', '酉', '卯', '戌', '寅', '丑', '子', '亥']
    let lastPos = -1
    for (const branch of order) {
      const idx = html.indexOf(`data-testid="ziwei-palace-${branch}"`)
      assert.ok(idx > lastPos, `palace ${branch} should appear in 4x4 outer ring order`)
      lastPos = idx
    }
    assert.ok(html.includes('紫微') && html.includes('庙'))
    assert.ok(html.includes('2-11'))

    // Compact mode truncates auxStars (>2) with +N indicator and offers layout toggle
    const compactHtml = renderToStaticMarkup(
      React.createElement(mod.ZiweiChartCard, { chart: FICTIONAL_ZIWEI, compact: true }),
    )
    assert.ok(compactHtml.includes('data-compact="true"'))
    assert.ok(compactHtml.includes('data-testid="ziwei-layout-toggle"'))
    assert.ok(compactHtml.includes('+2'), 'compact mode should truncate 4 aux stars in 命宫 to 2 + "+2"')
  })

  it('HexagramCard renders primary/transformed SVGs, moving ○/× markers, progressive disclosure, frozen seal, and animateCast', () => {
    // Default collapsed state
    const collapsed = renderToStaticMarkup(
      React.createElement(mod.HexagramCard, {
        chart: FICTIONAL_LIUYAO,
        frozenHash: 'a1b2c3d4e5f67890',
        interpretationMode: 'local_engine',
        animateCast: true,
      }),
    )
    assert.ok(collapsed.includes('data-testid="hexagram-svg-primary"'))
    assert.ok(collapsed.includes('data-testid="hexagram-svg-transformed"'))
    assert.ok(collapsed.includes('data-animate-cast="true"'))
    assert.ok(collapsed.includes('--hex-delay:0ms') && collapsed.includes('--hex-delay:450ms'))
    assert.ok(collapsed.includes('○') && collapsed.includes('×'), 'must render ○ for 老阳(9) and × for 老阴(6)')
    assert.ok(collapsed.includes('水火既济') && collapsed.includes('泽火革'))
    assert.ok(collapsed.includes('互卦 · 火水未济'))
    assert.ok(collapsed.includes('上坎下离') && collapsed.includes('坎宫'))
    assert.ok(collapsed.includes('三钱法') && collapsed.includes('旬空 戌亥'))
    assert.ok(collapsed.includes('亨，小利贞，初吉终乱。'))
    assert.ok(collapsed.includes('水在火上，既济；君子以思患而预防之。'))
    assert.ok(collapsed.includes(FICTIONAL_LIUYAO.ruleHint))
    assert.ok(collapsed.includes(FICTIONAL_LIUYAO.primary.plainSummary))
    assert.ok(collapsed.includes('原文已冻结 · #a1b2c3d4'))
    assert.ok(collapsed.includes('本地排盘初解'))
    assert.ok(collapsed.includes('展开六爻排盘明细（纳甲 / 世应 / 六亲 / 六神 / 爻辞）'))
    assert.equal(collapsed.includes('data-testid="hexagram-lines-table"'), false, 'table should stay collapsed by default')

    // Expanded state shows all 6 lines 6->1 with 世/应/空 badges and 爻辞
    const expanded = renderToStaticMarkup(
      React.createElement(mod.HexagramCard, {
        chart: FICTIONAL_LIUYAO,
        defaultExpanded: true,
      }),
    )
    assert.ok(expanded.includes('data-testid="hexagram-lines-table"'))
    assert.ok(expanded.includes('收起六爻排盘明细'))
    assert.ok(expanded.includes('青龙') && expanded.includes('玄武'))
    assert.ok(expanded.includes('ut-hex-mark-shi') && expanded.includes('ut-hex-mark-ying') && expanded.includes('ut-hex-mark-void'))
    assert.ok(expanded.includes('濡其首，厉。') && expanded.includes('曳其轮，濡其尾，无咎。'))
    assert.ok(
      expanded.indexOf('上六') < expanded.indexOf('初九'),
      '6-line detail table must render top-to-bottom (6 → 1)',
    )

    // Quiet hexagram (0 moving lines, no transformed) omits transformed SVG and moving markers
    const quietChart: LiuyaoChartData = {
      ...FICTIONAL_LIUYAO,
      transformed: undefined,
      movingPositions: [],
      lines: FICTIONAL_LIUYAO.lines.map((l) => ({
        ...l,
        moving: false,
        value: l.yinYang === 'yang' ? 7 : 8,
        changedTo: undefined,
      })),
    }
    const quietHtml = renderToStaticMarkup(React.createElement(mod.HexagramCard, { chart: quietChart }))
    assert.ok(quietHtml.includes('data-testid="hexagram-svg-primary"'))
    assert.equal(quietHtml.includes('data-testid="hexagram-svg-transformed"'), false)
    assert.equal(quietHtml.includes('○'), false)
    assert.equal(quietHtml.includes('×'), false)
  })

  it('LensChartCard dispatches cleanly across all ChartData union members', () => {
    for (const [chart, expectedTestId] of [
      [ChartData.parse(FICTIONAL_BAZI), 'bazi-chart-card'],
      [ChartData.parse(FICTIONAL_ZIWEI), 'ziwei-chart-card'],
      [ChartData.parse(FICTIONAL_LIUYAO), 'hexagram-card'],
    ] as const) {
      const html = renderToStaticMarkup(
        React.createElement(mod.LensChartCard, {
          chart,
          compact: true,
          frozenHash: '1234567890abcdef',
          interpretationMode: 'local_engine',
        }),
      )
      assert.ok(html.includes(`data-testid="${expectedTestId}"`), `expected ${expectedTestId}`)
      assert.ok(html.includes('原文已冻结 · #12345678'))
    }
  })

  it('CityPicker and ShichenPicker render search input, coordinate pill, advanced toggle, and 12 shichen buttons', () => {
    const html = renderToStaticMarkup(
      React.createElement(mod.CityPicker, {
        place: '杭州',
        longitude: 120.155,
        timezone: 8,
        conn: null,
        showShichen: true,
        time: '09:40',
        onChange: () => {},
        onSelectShichen: () => {},
      }),
    )
    assert.ok(html.includes('data-testid="city-picker"'))
    assert.ok(html.includes('data-testid="city-picker-input"'))
    assert.ok(html.includes('120.16°E') && html.includes('UTC+8'))
    assert.ok(html.includes('高级：手动经度 / 时区'))
    assert.ok(html.includes('不确定具体分钟？按时辰选'))

    const shichenHtml = renderToStaticMarkup(
      React.createElement(mod.ShichenPicker, {
        time: '09:40',
        onChange: () => {},
      }),
    )
    assert.ok(shichenHtml.includes('data-testid="shichen-opt-si"'))
    assert.ok(shichenHtml.includes('data-active="true"'), '09:40 should highlight 巳时')
    for (const opt of SHICHEN_OPTIONS) {
      assert.ok(shichenHtml.includes(`data-testid="shichen-opt-${opt.id}"`))
    }
  })
})

// ── 3. Static CSP, Privacy, Reduced-Motion & Design-Token Guardrails ─────────────────────────────────────────

describe('Strict CSP, tone, and reduced-motion guardrails for lens components & stylesheet', () => {
  it('all lens component files are strictly CSP-safe with zero raw HTML or remote URLs', () => {
    const files = readdirSync(lensDir).filter((f) => /\.(ts|tsx)$/.test(f))
    assert.ok(files.length >= 6)
    for (const file of files) {
      const src = readFileSync(path.join(lensDir, file), 'utf8')
      assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${file} must not inject raw HTML`)
      assert.equal(/<iframe\b|<script\b|<img\b/i.test(src), false, `${file} must not render iframe/script/img`)
      assert.equal(/https?:\/\//.test(src), false, `${file} must not reference remote URLs`)
      assert.equal(src.includes(BANNED_TERM), false, `${file} must not contain PD-02 banned honorific`)
    }
  })

  it('lens-charts.css uses workbench tokens, light-dark mineral colors, container fallback, and reduced-motion disablement', () => {
    const css = readFileSync(cssPath, 'utf8')
    assert.equal(/https?:\/\/|@import\s+url/i.test(css), false, 'stylesheet must not load remote fonts/images/URLs')
    assert.ok(css.includes('light-dark('), 'stylesheet should use light-dark() for Porcelain-Slate & dark harmony')
    assert.ok(css.includes('var(--accent-soft)') && css.includes('var(--accent-ring)'))
    assert.ok(css.includes('@container ut-lens'), 'stylesheet should provide narrow container query fallback')
    assert.ok(css.includes('@media (prefers-reduced-motion: reduce)'), 'stylesheet must respect prefers-reduced-motion')
    assert.ok(css.includes('animation: none !important'), 'cast ink animation must be disabled under reduced motion')
  })
})
