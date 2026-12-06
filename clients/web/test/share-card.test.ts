// Unit, Mock Canvas 2D, Electron CSP export, SSR modal render, and privacy/CSP guardrail tests
// for Issue #283 (100% local privacy-stripped Canvas 2D Porcelain-Slate share card exporter).
// Strictly fictional chart fixtures only.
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
} from '../../../protocol/api/entities.ts'
import { EARTHLY_BRANCHES, computeSanfang } from '../src/components/lens/helpers.ts'
import {
  CLIPBOARD_FALLBACK_HINT,
  SHARE_CARD_PALETTES,
  buildShareCardFilename,
  copyCanvasToClipboard,
  downloadShareCardPng,
  exportCanvasAsPngBlob,
  renderShareCardToCanvas,
  sanitizeSharePayload,
  type ShareCardTheme,
} from '../src/components/lens/share-card-canvas.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webRoot = path.resolve(here, '..')
const canvasModulePath = path.join(webRoot, 'src/components/lens/share-card-canvas.ts')
const modalModulePath = path.join(webRoot, 'src/components/lens/ShareLensCardModal.tsx')
const cssPath = path.join(webRoot, 'src/styles/lens-share.css')
const BANNED_TERM = '\u4e3b\u4eba'

// ── Strictly Fictional Chart Fixtures (validated against protocol schemas) ───────────────────────────────────

const FICTIONAL_OWNER_NAME = '林清远示例'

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
  ],
  liunian: { year: 2035, stem: '乙', branch: '卯', tenGod: '劫财' },
  liuyue: { month: 3, term: '惊蛰', stem: '己', branch: '卯', tenGod: '正财' },
})

const PALACE_META: Record<string, { name: string; stem: string; daxian: string }> = {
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
    const info = PALACE_META[branch]!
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
      auxStars: isMing ? [{ name: '左辅', kind: 'auspicious' }] : [],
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
  question: '示例私密提问：今年要不要换城市',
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

// ── Recording Mock Canvas 2D Context ──────────────────────────────────────────────────────────────────────────

type RecordedCanvas = {
  canvas: HTMLCanvasElement
  texts: string[]
  fillStyles: string[]
  strokeStyles: string[]
  setTransformCalls: number[][]
  rectCount: number
  pathCount: number
  toBlobTypes: string[]
}

function createMockCanvas(blobBytes = new Uint8Array([137, 80, 78, 71])): RecordedCanvas {
  const texts: string[] = []
  const fillStyles: string[] = []
  const strokeStyles: string[] = []
  const setTransformCalls: number[][] = []
  const toBlobTypes: string[] = []
  let rectCount = 0
  let pathCount = 0
  let currentFill = ''
  let currentStroke = ''
  let currentFont = '12px sans-serif'

  const ctx = {
    get fillStyle() {
      return currentFill
    },
    set fillStyle(val: string) {
      currentFill = String(val)
      if (!fillStyles.includes(currentFill)) fillStyles.push(currentFill)
    },
    get strokeStyle() {
      return currentStroke
    },
    set strokeStyle(val: string) {
      currentStroke = String(val)
      if (!strokeStyles.includes(currentStroke)) strokeStyles.push(currentStroke)
    },
    get font() {
      return currentFont
    },
    set font(val: string) {
      currentFont = String(val)
    },
    lineWidth: 1,
    textAlign: 'left',
    textBaseline: 'alphabetic',
    save() {},
    restore() {},
    translate() {},
    scale() {},
    setTransform(...args: number[]) {
      setTransformCalls.push(args)
    },
    beginPath() {
      pathCount += 1
    },
    closePath() {},
    moveTo() {},
    lineTo() {},
    quadraticCurveTo() {},
    bezierCurveTo() {},
    arc() {},
    fill() {},
    stroke() {},
    clip() {},
    fillRect() {
      rectCount += 1
    },
    strokeRect() {
      rectCount += 1
    },
    fillText(text: string) {
      texts.push(String(text))
    },
    measureText(text: string) {
      const m = /(\d+(?:\.\d+)?)px/.exec(currentFont)
      const px = m ? Number(m[1]) : 12
      let w = 0
      for (const ch of String(text)) {
        w += /[\u4e00-\u9fff\u3000-\u303f\uff00-\uffef]/.test(ch) ? px : px * 0.58
      }
      return { width: w }
    },
  }

  const canvas = {
    width: 0,
    height: 0,
    getContext(kind: string) {
      return kind === '2d' ? ctx : null
    },
    toBlob(cb: (b: Blob | null) => void, type?: string) {
      toBlobTypes.push(type ?? '')
      cb(new Blob([blobBytes], { type: type ?? 'image/png' }))
    },
  } as unknown as HTMLCanvasElement

  return {
    canvas,
    texts,
    fillStyles,
    strokeStyles,
    setTransformCalls,
    get rectCount() {
      return rectCount
    },
    get pathCount() {
      return pathCount
    },
    toBlobTypes,
  }
}

// ── 1. Strict Privacy Sanitization Tests ──────────────────────────────────────────────────────────────────────

describe('sanitizeSharePayload strict privacy stripping', () => {
  it('Bazi strips all birth dates, trueSolarTime, lunarLabel, place, gender, dayunStartAge, startYear, liunian, and ownerName', () => {
    const payload = sanitizeSharePayload({
      chart: FICTIONAL_BAZI,
      title: `${FICTIONAL_OWNER_NAME} 八字 2030-03-15 测试城`,
      question: '私密提问：明年适合换工作吗',
      notices: ['木土相参，节奏宜先收后放', `出生于 ${FICTIONAL_BAZI.solarDate} ${FICTIONAL_BAZI.place}`],
      frozenHash: 'a1b2c3d4e5f67890',
      ownerName: FICTIONAL_OWNER_NAME,
    })

    const serialized = JSON.stringify(payload)
    for (const forbidden of [
      '2030-03-15',
      '09:12',
      '庚戌年二月十二',
      '巳时',
      '测试城',
      'female',
      'dayunStartAge',
      'startYear',
      '2034',
      '2044',
      '2035',
      '惊蛰',
      FICTIONAL_OWNER_NAME,
      '私密提问',
    ]) {
      assert.equal(serialized.includes(forbidden), false, `Bazi payload must strip "${forbidden}"`)
    }

    assert.equal(payload.kind, 'bazi')
    assert.equal(payload.question, null, 'includeQuestion must default to false')
    assert.equal(payload.frozenSeal, '原文已冻结 · #a1b2c3d4')
    assert.equal(payload.chart?.kind, 'bazi')
    if (payload.chart?.kind === 'bazi') {
      assert.equal(payload.chart.pillars.length, 4)
      assert.deepEqual(
        payload.chart.pillars.map((p) => `${p.label}:${p.stem}${p.branch}:${p.tenGod}`),
        ['年柱:庚戌:七杀', '月柱:己卯:正财', '日柱:甲子:日主', '时柱:己巳:正财'],
      )
      assert.equal(payload.chart.dayMaster.stem, '甲')
      assert.equal(payload.chart.dayMaster.strength, '中和')
      assert.deepEqual(
        payload.chart.elements.map((e) => e.element),
        ['木', '火', '土', '金', '水'],
      )
    }
    assert.equal(buildShareCardFilename(payload), 'untread-bazi-card.png')
  })

  it('Ziwei strips solarDate, trueSolarTime, lunarLabel, place, gender, daxian age ranges, focus year, and ownerName', () => {
    const payload = sanitizeSharePayload({
      chart: FICTIONAL_ZIWEI,
      ownerName: FICTIONAL_OWNER_NAME,
      frozenHash: 'deadbeef1234',
    })

    const serialized = JSON.stringify(payload)
    for (const forbidden of [
      '2030-03-15',
      '09:12',
      '庚戌年二月十二',
      '测试城',
      'female',
      'daxian',
      '2-11',
      '12-21',
      '2035',
      FICTIONAL_OWNER_NAME,
    ]) {
      assert.equal(serialized.includes(forbidden), false, `Ziwei payload must strip "${forbidden}"`)
    }

    assert.equal(payload.kind, 'ziwei')
    assert.equal(payload.chart?.kind, 'ziwei')
    if (payload.chart?.kind === 'ziwei') {
      assert.equal(payload.chart.bureau, '水二局')
      assert.equal(payload.chart.yearStem, '庚')
      assert.deepEqual(payload.chart.sihua, { lu: '太阳', quan: '武曲', ke: '太阴', ji: '天同' })
      assert.equal(payload.chart.mingPalace?.name, '命宫')
      assert.equal(payload.chart.shenPalace?.branch, '申')
      assert.equal(payload.chart.grid.length, 12)
    }
    assert.equal(buildShareCardFilename(payload), 'untread-ziwei-card.png')
  })

  it('Liuyao strips castTime, ganzhi timestamp, and chart.question by default while preserving 6-line hexagram 6->1', () => {
    const defaultPayload = sanitizeSharePayload({
      chart: FICTIONAL_LIUYAO,
      ownerName: FICTIONAL_OWNER_NAME,
    })

    const serialized = JSON.stringify(defaultPayload)
    for (const forbidden of [
      '2030-03-15',
      '10:00',
      'castTime',
      'ganzhi',
      '庚戌',
      '己卯',
      '甲子',
      '己巳',
      '示例私密提问',
      FICTIONAL_OWNER_NAME,
    ]) {
      assert.equal(serialized.includes(forbidden), false, `Liuyao default payload must strip "${forbidden}"`)
    }

    assert.equal(defaultPayload.kind, 'liuyao')
    assert.equal(defaultPayload.question, null)
    assert.equal(defaultPayload.chart?.kind, 'liuyao')
    if (defaultPayload.chart?.kind === 'liuyao') {
      assert.deepEqual(
        defaultPayload.chart.lines.map((l) => l.position),
        [6, 5, 4, 3, 2, 1],
        'lines must be ordered 6 -> 1 top-to-bottom',
      )
      assert.equal(defaultPayload.chart.lines[0]?.marker, '×', 'position 6 老阴(6) must have × marker')
      assert.equal(defaultPayload.chart.lines[5]?.marker, '○', 'position 1 老阳(9) must have ○ marker')
      assert.equal(defaultPayload.chart.primary.name, '水火既济')
      assert.equal(defaultPayload.chart.transformed?.name, '泽火革')
      assert.equal(defaultPayload.chart.ruleHint, FICTIONAL_LIUYAO.ruleHint)
    }

    // Explicit opt-in includes question
    const withQ = sanitizeSharePayload({ chart: FICTIONAL_LIUYAO }, { includeQuestion: true })
    assert.equal(withQ.question, '示例私密提问：今年要不要换城市')
    assert.equal(buildShareCardFilename(withQ), 'untread-liuyao-card.png')
  })

  it('supports revisit comparison pairing and opt-out toggling', () => {
    const withRevisit = sanitizeSharePayload({
      chart: FICTIONAL_LIUYAO,
      notices: ['初吉终乱，收尾阶段别松懈'],
      frozenHash: 'f00dbabe9999',
      revisitNote: '两周后回看：确实在收尾联调时发现了一处边界遗漏，提前修掉了。',
    })
    assert.equal(withRevisit.frozenExcerpt, '初吉终乱，收尾阶段别松懈')
    assert.equal(withRevisit.notices.length, 0, 'promoted notice should not duplicate outside revisit box')
    assert.ok(withRevisit.revisitNote?.includes('两周后回看'))

    const withoutRevisit = sanitizeSharePayload(
      {
        chart: FICTIONAL_LIUYAO,
        notices: ['初吉终乱，收尾阶段别松懈'],
        revisitNote: '两周后回看笔记',
      },
      { includeRevisit: false },
    )
    assert.equal(withoutRevisit.revisitNote, null)
    assert.equal(withoutRevisit.frozenExcerpt, null)
    assert.deepEqual(withoutRevisit.notices, ['初吉终乱，收尾阶段别松懈'])
  })
})

// ── 2. Mock Canvas 2D Drawing Tests ───────────────────────────────────────────────────────────────────────────

describe('renderShareCardToCanvas 2x retina Porcelain-Slate drawing', () => {
  it('renders Bazi, Ziwei, and Liuyao across both Light and Dark themes without throwing or drawing PII', () => {
    const themes: ShareCardTheme[] = ['light', 'dark']
    const forbiddenCanvasStrings = [
      '2030-03-15',
      '09:12',
      '10:00',
      '庚戌年二月十二',
      '测试城',
      'female',
      '2034',
      '2044',
      '2035',
      '2-11',
      FICTIONAL_OWNER_NAME,
      '示例私密提问',
    ]

    for (const theme of themes) {
      const palette = SHARE_CARD_PALETTES[theme]

      // Bazi
      const baziRec = createMockCanvas()
      const baziRes = renderShareCardToCanvas(
        baziRec.canvas,
        {
          chart: FICTIONAL_BAZI,
          ownerName: FICTIONAL_OWNER_NAME,
          question: '示例私密提问：测试默认关闭',
          notices: ['土金偏旺，宜顺水木之气调候'],
          frozenHash: '11223344aabb',
        },
        { theme },
      )
      assert.equal(baziRes.scale, 2)
      assert.equal(baziRes.pixelWidth, baziRes.logicalWidth * 2)
      assert.equal(baziRes.pixelHeight, baziRes.logicalHeight * 2)
      assert.deepEqual(baziRec.setTransformCalls[0], [2, 0, 0, 2, 0, 0])
      assert.ok(baziRec.fillStyles.includes(palette.paper), `${theme} must fill paper color ${palette.paper}`)
      assert.ok(baziRec.fillStyles.includes(palette.accent), `${theme} must use accent ${palette.accent}`)
      const baziText = baziRec.texts.join('\n')
      assert.ok(baziText.includes('年柱') && baziText.includes('日主') && baziText.includes('庚'))
      assert.ok(baziText.includes('五行分布') && baziText.includes('原文已冻结 · #11223344'))
      assert.ok(baziText.includes('UnTread'))
      for (const bad of forbiddenCanvasStrings) {
        assert.equal(baziText.includes(bad), false, `Bazi ${theme} canvas drew forbidden PII "${bad}"`)
      }

      // Ziwei
      const ziweiRec = createMockCanvas()
      const ziweiRes = renderShareCardToCanvas(
        ziweiRec.canvas,
        {
          chart: FICTIONAL_ZIWEI,
          ownerName: FICTIONAL_OWNER_NAME,
          frozenHash: '55667788ccdd',
        },
        { theme },
      )
      assert.ok(ziweiRes.logicalHeight >= 500)
      const ziweiText = ziweiRec.texts.join('\n')
      assert.ok(ziweiText.includes('水二局') && ziweiText.includes('庚干四化'))
      assert.ok(ziweiText.includes('紫微') && ziweiText.includes('天府') && ziweiText.includes('太阳'))
      assert.ok(ziweiText.includes('命宫') && ziweiText.includes('身宫'))
      assert.ok(ziweiText.includes('原文已冻结 · #55667788'))
      for (const bad of forbiddenCanvasStrings) {
        assert.equal(ziweiText.includes(bad), false, `Ziwei ${theme} canvas drew forbidden PII "${bad}"`)
      }

      // Liuyao + Revisit comparison
      const liuyaoRec = createMockCanvas()
      const liuyaoRes = renderShareCardToCanvas(
        liuyaoRec.canvas,
        {
          chart: FICTIONAL_LIUYAO,
          ownerName: FICTIONAL_OWNER_NAME,
          notices: ['收尾阶段先定边界再推进'],
          frozenHash: 'abcdef129999',
          revisitNote: '两周后回看：先守住验收边界确实避免了返工。',
        },
        { theme },
      )
      assert.ok(liuyaoRes.logicalHeight >= 560)
      const liuyaoText = liuyaoRec.texts.join('\n')
      assert.ok(liuyaoText.includes('水火既济') && liuyaoText.includes('泽火革'))
      assert.ok(liuyaoText.includes('○') && liuyaoText.includes('×'))
      assert.ok(liuyaoText.includes('亨，小利贞，初吉终乱。'))
      assert.ok(liuyaoText.includes(FICTIONAL_LIUYAO.ruleHint))
      assert.ok(liuyaoText.includes('冻结原话 · 事后回看对照'))
      assert.ok(liuyaoText.includes('两周后回看：先守住验收边界确实避免了返工。'))
      assert.ok(liuyaoText.includes('原文已冻结 · #abcdef12'))
      for (const bad of forbiddenCanvasStrings) {
        assert.equal(liuyaoText.includes(bad), false, `Liuyao ${theme} canvas drew forbidden PII "${bad}"`)
      }
    }
  })

  it('renders quiet hexagram, mirrorHypotheses-only card, and opt-in question cleanly', () => {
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
    const quietRec = createMockCanvas()
    renderShareCardToCanvas(quietRec.canvas, { chart: quietChart }, { theme: 'light', includeQuestion: true })
    const quietText = quietRec.texts.join('\n')
    assert.ok(quietText.includes('六爻安静'))
    assert.ok(quietText.includes('所问') && quietText.includes('示例私密提问：今年要不要换城市'))
    assert.equal(quietText.includes('○'), false)
    assert.equal(quietText.includes('×'), false)

    // No-chart mirror reflection card
    const mirrorRec = createMockCanvas()
    const mirrorRes = renderShareCardToCanvas(
      mirrorRec.canvas,
      {
        title: '初识镜像 · 观照摘录',
        mirrorHypotheses: [
          { title: '先立框架再落笔', body: '面对复杂事态时更习惯先把结构理顺，再决定行动节奏。' },
          { title: '重实证不喜空话', body: '对抽象结论保持克制，倾向用真实反馈反复校准。' },
        ],
        frozenHash: '99887766cafe',
      },
      { theme: 'dark' },
    )
    assert.equal(mirrorRes.payload.kind, 'lens')
    assert.equal(buildShareCardFilename(mirrorRes.payload), 'untread-lens-card.png')
    const mirrorText = mirrorRec.texts.join('\n')
    assert.ok(mirrorText.includes('观照摘录') && mirrorText.includes('先立框架再落笔'))
    assert.ok(mirrorText.includes('原文已冻结 · #99887766'))
  })
})

// ── 3. Electron CSP-Safe PNG Blob Download & Clipboard Fallback Tests ─────────────────────────────────────────

describe('Electron CSP-safe PNG blob export and clipboard fallback', () => {
  it('exportCanvasAsPngBlob uses canvas.toBlob(image/png) directly without network calls', async () => {
    const rec = createMockCanvas(new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10]))
    const blob = await exportCanvasAsPngBlob(rec.canvas)
    assert.equal(rec.toBlobTypes[0], 'image/png')
    assert.equal(blob.type, 'image/png')
    assert.equal(blob.size, 8)
  })

  it('downloadShareCardPng downloads via blob: URL and schedules URL.revokeObjectURL', async () => {
    const rec = createMockCanvas(new Uint8Array([1, 2, 3, 4]))
    const origCreateObjectURL = URL.createObjectURL
    const origRevokeObjectURL = URL.revokeObjectURL
    const origDocument = globalThis.document
    const origSetTimeout = globalThis.setTimeout

    const revoked: string[] = []
    const timeouts: Array<{ fn: () => void; ms: number }> = []
    let clicked = false
    let appended = false
    let removed = false
    const anchor = {
      href: '',
      download: '',
      rel: '',
      style: { display: '' },
      click() {
        clicked = true
      },
    }

    URL.createObjectURL = () => 'blob:ut-app://app/mock-share-card'
    URL.revokeObjectURL = (u: string) => {
      revoked.push(u)
    }
    ;(globalThis as unknown as { document: unknown }).document = {
      createElement(tag: string) {
        assert.equal(tag, 'a')
        return anchor
      },
      body: {
        appendChild(el: unknown) {
          assert.equal(el, anchor)
          appended = true
        },
        removeChild(el: unknown) {
          assert.equal(el, anchor)
          removed = true
        },
      },
    }
    ;(globalThis as unknown as { setTimeout: unknown }).setTimeout = (fn: () => void, ms: number) => {
      timeouts.push({ fn, ms })
      return 1
    }

    try {
      const res = await downloadShareCardPng(rec.canvas, 'untread-bazi-card.png')
      assert.deepEqual(res, { ok: true, filename: 'untread-bazi-card.png', bytes: 4 })
      assert.equal(anchor.href, 'blob:ut-app://app/mock-share-card')
      assert.equal(anchor.download, 'untread-bazi-card.png')
      assert.equal(appended, true)
      assert.equal(clicked, true)
      assert.equal(removed, true)
      assert.equal(timeouts.length, 1)
      assert.equal(timeouts[0]?.ms, 1000)
      timeouts[0]!.fn()
      assert.deepEqual(revoked, ['blob:ut-app://app/mock-share-card'])
    } finally {
      URL.createObjectURL = origCreateObjectURL
      URL.revokeObjectURL = origRevokeObjectURL
      ;(globalThis as unknown as { document: unknown }).document = origDocument
      ;(globalThis as unknown as { setTimeout: unknown }).setTimeout = origSetTimeout
    }
  })

  it('copyCanvasToClipboard degrades gracefully under Electron denied permissions without throwing', async () => {
    const rec = createMockCanvas()
    const navDesc = Object.getOwnPropertyDescriptor(globalThis, 'navigator')
    const clipDesc = Object.getOwnPropertyDescriptor(globalThis, 'ClipboardItem')

    // Case 1: Clipboard API denied (Electron setPermissionCheckHandler(() => false))
    Object.defineProperty(globalThis, 'ClipboardItem', {
      configurable: true,
      writable: true,
      value: class MockClipboardItem {
        data: Record<string, Blob>
        constructor(data: Record<string, Blob>) {
          this.data = data
        }
      },
    })
    Object.defineProperty(globalThis, 'navigator', {
      configurable: true,
      writable: true,
      value: {
        clipboard: {
          async write() {
            throw new Error('NotAllowedError: Permission denied')
          },
        },
      },
    })

    try {
      const denied = await copyCanvasToClipboard(rec.canvas)
      assert.deepEqual(denied, { ok: false, reason: CLIPBOARD_FALLBACK_HINT })

      // Case 2: Clipboard API succeeds
      let wroteCount = 0
      Object.defineProperty(globalThis, 'navigator', {
        configurable: true,
        writable: true,
        value: {
          clipboard: {
            async write(items: unknown[]) {
              wroteCount = items.length
            },
          },
        },
      })
      const allowed = await copyCanvasToClipboard(rec.canvas)
      assert.deepEqual(allowed, { ok: true })
      assert.equal(wroteCount, 1)
    } finally {
      if (navDesc) Object.defineProperty(globalThis, 'navigator', navDesc)
      if (clipDesc) Object.defineProperty(globalThis, 'ClipboardItem', clipDesc)
      else delete (globalThis as Record<string, unknown>).ClipboardItem
    }
  })
})

// ── 4. ShareLensCardModal React SSR Render Tests ──────────────────────────────────────────────────────────────

describe('ShareLensCardModal SSR rendering', () => {
  let server: ViteDevServer
  let mod: {
    ShareLensCardModal: React.ComponentType<Record<string, unknown>>
  }

  before(async () => {
    server = await createServer({
      root: webRoot,
      server: { middlewareMode: true, watch: null },
      appType: 'custom',
      logLevel: 'silent',
    })
    mod = (await server.ssrLoadModule('/src/components/lens/ShareLensCardModal.tsx')) as typeof mod
  })

  after(async () => {
    await server?.close()
  })

  it('returns empty markup when open is false', () => {
    const html = renderToStaticMarkup(
      React.createElement(mod.ShareLensCardModal, {
        open: false,
        onClose: () => {},
        chart: FICTIONAL_BAZI,
      }),
    )
    assert.equal(html, '')
  })

  it('renders accessible dialog, live canvas, theme toggle, privacy badge, opt-ins, and export controls', () => {
    const html = renderToStaticMarkup(
      React.createElement(mod.ShareLensCardModal, {
        open: true,
        onClose: () => {},
        chart: FICTIONAL_LIUYAO,
        question: '示例私密提问：是否启动新方案',
        notices: ['先稳住节奏再切换'],
        frozenHash: 'cafe12349988',
        revisitNote: '事后回看：稳住节奏的判断是准确的。',
      }),
    )

    assert.ok(html.includes('role="dialog"'))
    assert.ok(html.includes('aria-modal="true"'))
    assert.ok(html.includes('data-testid="share-card-canvas"'))
    assert.ok(html.includes('素瓷浅色') && html.includes('寒山深色'))
    assert.ok(html.includes('已自动剥离出生日期、时辰、城市与个人身份信息'))
    assert.ok(html.includes('附带所问问题'))
    assert.ok(html.includes('附带事后回看对照'))
    assert.ok(html.includes('原文已冻结 · #cafe1234'))
    assert.ok(html.includes('保存 PNG 图片') && html.includes('复制图片'))

    // Question checkbox must be OFF by default; revisit checkbox must be ON by default
    const qInputMatch = /<input[^>]*data-testid="share-card-include-question"[^>]*>/.exec(html)
    assert.ok(qInputMatch, 'include-question checkbox must render when question is provided')
    assert.equal(/\bchecked\b/.test(qInputMatch[0]), false, 'include-question must default OFF')

    const rInputMatch = /<input[^>]*data-testid="share-card-include-revisit"[^>]*>/.exec(html)
    assert.ok(rInputMatch, 'include-revisit checkbox must render when revisitNote is provided')
    assert.equal(/\bchecked\b/.test(rInputMatch[0]), true, 'include-revisit must default ON when revisitNote exists')

    // Sensitive question text & castTime must never appear in modal markup
    assert.equal(html.includes('示例私密提问'), false)
    assert.equal(html.includes('2030-03-15'), false)
    assert.equal(html.includes('10:00'), false)
  })

  it('omits question checkbox when no question exists and leaks zero PII for Bazi/Ziwei charts', () => {
    for (const chart of [FICTIONAL_BAZI, FICTIONAL_ZIWEI]) {
      const html = renderToStaticMarkup(
        React.createElement(mod.ShareLensCardModal, {
          open: true,
          onClose: () => {},
          chart,
          defaultTheme: 'dark',
        }),
      )
      assert.equal(html.includes('data-testid="share-card-include-question"'), false)
      assert.equal(html.includes('data-testid="share-card-include-revisit"'), false)
      assert.ok(html.includes('data-theme="dark"'))
      for (const pii of ['2030-03-15', '09:12', '庚戌年二月十二', '测试城', '2034', '2035', '2-11']) {
        assert.equal(html.includes(pii), false, `SSR modal must not leak "${pii}"`)
      }
    }
  })
})

// ── 5. Strict CSP, Privacy, Tone & Stylesheet Static Guardrails ──────────────────────────────────────────────

describe('Strict CSP, zero-network, and tone guardrails for share card files', () => {
  it('share-card-canvas.ts and ShareLensCardModal.tsx contain zero raw HTML, zero fetch(data...), and zero remote URLs', () => {
    for (const filePath of [canvasModulePath, modalModulePath]) {
      const src = readFileSync(filePath, 'utf8')
      const name = path.basename(filePath)
      assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${name} must not inject raw HTML`)
      assert.equal(/\bfetch\s*\(/i.test(src), false, `${name} must not call fetch() (especially fetch(dataUrl))`)
      assert.equal(/<iframe\b|<script\b|<img\b/i.test(src), false, `${name} must not render iframe/script/img`)
      assert.equal(/https?:\/\//i.test(src), false, `${name} must not reference remote URLs`)
      assert.equal(src.includes(BANNED_TERM), false, `${name} must not contain PD-02 banned honorific`)
    }
  })

  it('lens-share.css uses workbench tokens, light-dark(), zero remote URLs, and respects prefers-reduced-motion', () => {
    const css = readFileSync(cssPath, 'utf8')
    assert.equal(/https?:\/\/|@import\s+url/i.test(css), false, 'lens-share.css must not load remote URLs or fonts')
    assert.ok(css.includes('light-dark('))
    assert.ok(css.includes('var(--bg-surface)') && css.includes('var(--accent)'))
    assert.ok(css.includes('@media (prefers-reduced-motion: reduce)'))
    assert.ok(css.includes('animation: none !important'))
  })
})
