// Unit, SSR render, and strict CSP/reduced-motion guardrail tests for Issue #271
// (Chat-native lens commands, FirstImpressionMirrorCard, ChatLensComposerCard,
// MorningNoticeCard due_revisits, ProfilePane CityPicker/preview, and verifier #44 fixes).
// Strictly fictional chart & reading fixtures only.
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
  Matter,
  Reading,
  ZiweiChartData,
} from '../../../protocol/api/entities.ts'
import { LensPreviewRes, MirrorRes, type MorningRes } from '../../../protocol/api/ledgers.ts'
import { filterSlashCommands } from '../src/components/chat/slash-helpers.ts'
import { buildMorningViewModel, hasMorningContent } from '../src/components/chat/morning.ts'
import {
  MIRROR_DISMISS_STORAGE_KEY,
  buildLensSummary,
  computeRevisitDate,
  extractBirthDraft,
  extractReadingFromBody,
  formatReadingChatPrompt,
  isDuplicateCastError,
  mergeBirthIntoProfileValues,
  normalizeProfileValuesForSave,
  parseLensSlashInput,
  parseManualLongitude,
  parseManualTimezone,
  readMirrorDismissed,
  slashToLensTab,
  summarizeChartHeadline,
  validateInlineBirthDraft,
  writeMirrorDismissed,
} from '../src/components/lens/chat-helpers.ts'
import { EARTHLY_BRANCHES, computeSanfang } from '../src/components/lens/helpers.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webRoot = path.resolve(here, '..')
const webSrc = path.join(webRoot, 'src')
const BANNED_TERM = '\u4e3b\u4eba'

// ── Strictly Fictional Fixtures (validated against protocol schemas) ─────────────────────────────────────────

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
  dayun: [
    { stem: '庚', branch: '辰', startAge: 4, endAge: 13, startYear: 2034, tenGod: '七杀', active: true },
    { stem: '辛', branch: '巳', startAge: 14, endAge: 23, startYear: 2044, tenGod: '正官' },
  ],
  liunian: { year: 2035, stem: '乙', branch: '卯', tenGod: '劫财' },
  liuyue: { month: 3, term: '惊蛰', stem: '己', branch: '卯', tenGod: '正财' },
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
    daxian: `${idx * 10 + 2}-${idx * 10 + 11}`,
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
  question: '虚构：下周要不要接这个新项目',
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
    plainSummary: '局面已接近成形，收口阶段要防细节松懈。',
  },
  transformed: {
    name: '泽火革',
    shortName: '革',
    number: 49,
    upperTrigram: '兑',
    lowerTrigram: '离',
    guaCi: '巳日乃孚，元亨利贞，悔亡。',
    plainSummary: '条件成熟后再做边界调整。',
  },
  lines: [
    { position: 1, label: '初九', value: 7, yinYang: 'yang', moving: false, branch: '卯', element: '木', relative: '子孙', spirit: '青龙', isYing: true, yaoCi: '曳其轮，濡其尾，无咎。' },
    { position: 2, label: '六二', value: 8, yinYang: 'yin', moving: false, branch: '丑', element: '土', relative: '官鬼', spirit: '朱雀', yaoCi: '妇丧其茀，勿逐，七日得。' },
    { position: 3, label: '九三', value: 9, yinYang: 'yang', moving: true, changedTo: 'yin', branch: '亥', element: '水', relative: '兄弟', spirit: '勾陈', isShi: true, yaoCi: '高宗伐鬼方，三年克之。' },
    { position: 4, label: '六四', value: 8, yinYang: 'yin', moving: false, branch: '亥', element: '水', relative: '兄弟', spirit: '腾蛇', isVoid: true, yaoCi: '繻有衣袽，终日戒。' },
    { position: 5, label: '九五', value: 7, yinYang: 'yang', moving: false, branch: '戌', element: '土', relative: '官鬼', spirit: '白虎', isVoid: true, yaoCi: '东邻杀牛，不如西邻之禴祭。' },
    { position: 6, label: '上六', value: 6, yinYang: 'yin', moving: true, changedTo: 'yang', branch: '子', element: '水', relative: '兄弟', spirit: '玄武', yaoCi: '濡其首，厉。' },
  ],
  movingPositions: [3, 6],
  ruleHint: '两爻动，参看九三与上六爻辞，并以九三为主。',
})

const FICTIONAL_READING: Reading = Reading.parse({
  id: '88',
  ts: 1_900_000_000_000,
  lens: 'liuyao',
  lens_name: '六爻',
  method: 'cast',
  profile_version: 'liuyao-v1',
  question: '虚构：下周要不要接这个新项目',
  horizon: 'matter',
  period: '2030-03-15',
  matter_id: 7,
  outlook_id: null,
  reading: '先确认交付边界和现有排期余量，再决定是否承接。',
  notice: ['先核对当前已有排期的收口进度', '合同边界写清验收口径'],
  claims: [
    { claim: '一周内对方需求范围仍可能微调', revisit_at: '2030-03-22', look_for: '需求文档是否再次修改' },
  ],
  chart_ref: null,
  frozen_hash: 'abcdef1234567890',
  status: 'done',
  error: null,
  requested_by: 'owner',
  done_at: 1_900_000_001_000,
  revisits: [],
  chart_data: FICTIONAL_LIUYAO,
  interpretation_mode: 'local_engine',
  method_label: '观象系辞',
})

const FICTIONAL_MIRROR_READY: MirrorRes = MirrorRes.parse({
  birth_ready: true,
  bazi: FICTIONAL_BAZI,
  ziwei: FICTIONAL_ZIWEI,
  intro: '虚构测试用初印象摘要。',
  reading_id: '91',
  voice_ready: false,
  hypotheses: [
    {
      id: 'mirror-1',
      index: 1,
      title: '先搭骨架再补细节的做事习惯',
      body: '遇到复杂任务时习惯先理清边界，再逐步推进。',
      source_cue: '八字日主甲木 + 紫微命宫紫微',
      feedback: 'resonant',
    },
    {
      id: 'mirror-2',
      index: 2,
      title: '压力上来时容易反复琢磨',
      body: '在重要决策前倾向多看一轮证据。',
      source_cue: '八字正财偏重',
    },
    {
      id: 'mirror-3',
      index: 3,
      title: '近期节奏适合先收口再加码',
      body: '先稳住手里主线，会比同时开三条线更轻松。',
      source_cue: '流月惊蛰',
    },
  ],
})

const FICTIONAL_MATTERS: Matter[] = [
  Matter.parse({
    id: '7',
    title: '虚构主线：新项目评估',
    domain: 'work',
    lane: null,
    status: 'active',
    close_condition: null,
    keys: [],
    parent_id: null,
    merged_into: null,
    paused_at: null,
    last_activity_at: 1_900_000_000_000,
    opened_at: 1_900_000_000_000,
    closed_at: null,
    reviewed_at: null,
  }),
  Matter.parse({
    id: '8',
    title: '虚构主线：已归档旧事',
    domain: 'work',
    lane: null,
    status: 'done',
    close_condition: null,
    keys: [],
    parent_id: null,
    merged_into: null,
    paused_at: null,
    last_activity_at: 1_900_000_000_000,
    opened_at: 1_900_000_000_000,
    closed_at: 1_900_000_000_000,
    reviewed_at: null,
  }),
]

// ── 1. Pure Logic & Helper Unit Tests ────────────────────────────────────────────────────────────────────────

describe('Chat lens slash parsing, revisit dates, 渎则不告 detection, and CityPicker TZ fix', () => {
  it('parseLensSlashInput recognizes /gua, /zhanbu, /bazi, /ziwei, /mirror with optional question and enforces boundaries', () => {
    assert.deepEqual(parseLensSlashInput('/gua'), { matched: true, command: 'gua', question: '' })
    assert.deepEqual(parseLensSlashInput('/gua  下周要不要接这个方案？ '), {
      matched: true,
      command: 'gua',
      question: '下周要不要接这个方案？',
    })
    assert.deepEqual(parseLensSlashInput('/ZHANBU：合作推进顺不顺'), {
      matched: true,
      command: 'zhanbu',
      question: '合作推进顺不顺',
    })
    assert.deepEqual(parseLensSlashInput('/bazi'), { matched: true, command: 'bazi', question: '' })
    assert.deepEqual(parseLensSlashInput('/ziwei 今年节奏'), {
      matched: true,
      command: 'ziwei',
      question: '今年节奏',
    })
    assert.deepEqual(parseLensSlashInput('/mirror'), { matched: true, command: 'mirror', question: '' })

    // Boundary rejections
    assert.deepEqual(parseLensSlashInput('/guang 随便聊聊'), { matched: false })
    assert.deepEqual(parseLensSlashInput('/mirroring'), { matched: false })
    assert.deepEqual(parseLensSlashInput('/task 写单测'), { matched: false })
    assert.deepEqual(parseLensSlashInput('普通对话消息'), { matched: false })

    assert.equal(slashToLensTab('gua'), 'liuyao')
    assert.equal(slashToLensTab('zhanbu'), 'zhanbu')
    assert.equal(slashToLensTab('bazi'), 'bazi')
    assert.equal(slashToLensTab('ziwei'), 'ziwei')
  })

  it('computeRevisitDate calculates local YYYY-MM-DD offsets cleanly including month rollover', () => {
    const base = new Date(2030, 2, 29) // 2030-03-29
    assert.equal(computeRevisitDate('3d', base), '2030-04-01')
    assert.equal(computeRevisitDate('7d', base), '2030-04-05')
    assert.equal(computeRevisitDate('30d', base), '2030-04-28')
    assert.equal(computeRevisitDate('none', base), undefined)
  })

  it('isDuplicateCastError detects 渎则不告 refusals accurately without false positives', () => {
    assert.equal(isDuplicateCastError('这件事已经看过一次（解读 #12），以第一次为准（渎则不告）。'), true)
    assert.equal(isDuplicateCastError('这段时间里事情本身变了才再看，在 changed_because 里写清楚。'), true)
    assert.equal(isDuplicateCastError('duplicate reading on matter', 409), true)
    assert.equal(isDuplicateCastError('网络连接中断', 503), false)
    assert.equal(isDuplicateCastError(null, 500), false)
  })

  it('sessionStorage mirror dismiss helpers persist cleanly and tolerate missing/failing storage', () => {
    const bag = new Map<string, string>()
    const memStorage = {
      getItem: (k: string) => bag.get(k) ?? null,
      setItem: (k: string, v: string) => { bag.set(k, v) },
      removeItem: (k: string) => { bag.delete(k) },
    }
    assert.equal(readMirrorDismissed(memStorage), false)
    writeMirrorDismissed(true, memStorage)
    assert.equal(bag.get(MIRROR_DISMISS_STORAGE_KEY), '1')
    assert.equal(readMirrorDismissed(memStorage), true)
    writeMirrorDismissed(false, memStorage)
    assert.equal(readMirrorDismissed(memStorage), false)

    // Throwing storage never crashes
    const brokenStorage = {
      getItem: () => { throw new Error('blocked') },
      setItem: () => { throw new Error('blocked') },
      removeItem: () => { throw new Error('blocked') },
    }
    assert.equal(readMirrorDismissed(brokenStorage), false)
    assert.doesNotThrow(() => writeMirrorDismissed(true, brokenStorage))
  })

  it('CityPicker manual TZ/lon parsers never coerce empty string "" to 0 (verifier #44 fix)', () => {
    assert.equal(parseManualTimezone('', 8), 8)
    assert.equal(parseManualTimezone('   ', -5), -5)
    assert.equal(parseManualTimezone('0', 8), 0)
    assert.equal(parseManualTimezone('9', 8), 9)
    assert.equal(parseManualTimezone('99', 8), 14)
    assert.equal(parseManualTimezone('-20', 8), -12)
    assert.equal(parseManualTimezone('abc', 8), 8)

    assert.equal(parseManualLongitude(''), null)
    assert.equal(parseManualLongitude('   '), null)
    assert.equal(parseManualLongitude('0'), 0)
    assert.equal(parseManualLongitude('120.155'), 120.155)
    assert.equal(parseManualLongitude('181'), null)
    assert.equal(parseManualLongitude('-181'), null)
  })

  it('birth draft helpers validate, merge while preserving lenses, and clear leap_month on solar', () => {
    const initial = extractBirthDraft({
      birth: { calendar: 'lunar', leap_month: true, date: '2030-02-12', time: '09:30', gender: 'female', place: '杭州' },
      lenses: { liuyao: { enabled: true } },
    })
    assert.equal(initial.calendar, 'lunar')
    assert.equal(initial.leap_month, true)
    assert.equal(initial.longitude, 120.155)
    assert.equal(initial.timezone, 8)
    assert.equal(validateInlineBirthDraft(initial), null)

    const switchedSolar = mergeBirthIntoProfileValues(
      { lenses: { liuyao: { enabled: true } }, birth: { leap_month: true } },
      { ...initial, calendar: 'solar', leap_month: true },
    )
    assert.deepEqual(switchedSolar.lenses, { liuyao: { enabled: true } })
    const b = switchedSolar.birth as Record<string, unknown>
    assert.equal(b.calendar, 'solar')
    assert.equal('leap_month' in b, false)
    assert.equal(b.longitude, 120.155)

    // Missing city/longitude should fail validation gently
    const missingPlace = extractBirthDraft({ birth: { date: '2030-03-15', time: '09:30', gender: 'male' } })
    assert.ok(validateInlineBirthDraft(missingPlace)?.includes('城市'))
  })

  it('normalizeProfileValuesForSave preserves visually selected gender/calendar on brand-new self.yaml without injecting empty birth', () => {
    // Brand-new self.yaml: user filled date/time/city without clicking already-selected "女"/"公历"
    const brandNew = normalizeProfileValuesForSave({
      birth: {
        date: '2030-03-15',
        time: '09:30',
        place: '杭州',
        longitude: 120.155,
        timezone: 8,
      },
      lenses: { liuyao: { enabled: true } },
    }) as { birth?: Record<string, unknown>; lenses?: Record<string, unknown> }
    assert.equal(brandNew.birth?.gender, 'female')
    assert.equal(brandNew.birth?.calendar, 'solar')
    assert.equal(brandNew.birth?.date, '2030-03-15')
    assert.equal(brandNew.birth?.longitude, 120.155)
    assert.deepEqual(brandNew.lenses, { liuyao: { enabled: true } })

    // Explicit male + lunar + leap_month remain intact
    const explicitLunar = normalizeProfileValuesForSave({
      birth: {
        calendar: 'lunar',
        leap_month: true,
        gender: 'male',
        date: '2030-02-12',
        time: '09:30',
        place: '杭州',
        longitude: 120.155,
        timezone: 8,
      },
    }) as { birth?: Record<string, unknown> }
    assert.equal(explicitLunar.birth?.calendar, 'lunar')
    assert.equal(explicitLunar.birth?.leap_month, true)
    assert.equal(explicitLunar.birth?.gender, 'male')

    // Defaulting to solar strips any stray leap_month flag
    const strayLeap = normalizeProfileValuesForSave({
      birth: {
        date: '2030-03-15',
        time: '09:30',
        leap_month: true,
        longitude: 0,
        timezone: 0,
      },
    }) as { birth?: Record<string, unknown> }
    assert.equal(strayLeap.birth?.calendar, 'solar')
    assert.equal(strayLeap.birth?.gender, 'female')
    assert.equal('leap_month' in (strayLeap.birth ?? {}), false)

    // Lenses-only save (no birth block) or all-empty birth object stays untouched
    const lensesOnly = { lenses: { bazi: { enabled: false } } }
    assert.deepEqual(normalizeProfileValuesForSave(lensesOnly), lensesOnly)
    const emptyBirth = { birth: { date: undefined, time: '' }, lenses: { bazi: { enabled: false } } }
    assert.deepEqual(normalizeProfileValuesForSave(emptyBirth), emptyBirth)
  })

  it('reading summary, extraction, and chat prompt helpers produce clean grounded text', () => {
    const extracted = extractReadingFromBody({ seq: 42, reading: FICTIONAL_READING })
    assert.equal(extracted.seq, 42)
    assert.equal(extracted.reading?.id, '88')

    assert.ok(summarizeChartHeadline(FICTIONAL_LIUYAO).includes('水火既济 之 泽火革'))
    assert.ok(summarizeChartHeadline(FICTIONAL_BAZI).includes('日主甲木'))
    assert.ok(summarizeChartHeadline(FICTIONAL_ZIWEI).includes('水二局'))

    const summary = buildLensSummary(FICTIONAL_READING, FICTIONAL_LIUYAO)
    assert.ok(summary.includes('水火既济 之 泽火革'))
    assert.ok(summary.includes('先核对当前已有排期的收口进度'))

    const prompt = formatReadingChatPrompt({
      reading: FICTIONAL_READING,
      chart: FICTIONAL_LIUYAO,
      lens: 'liuyao',
      method: 'cast',
      factsSummary: '现有两项交付下周三截止',
    })
    assert.ok(prompt.includes('解读 #88'))
    assert.ok(prompt.includes('水火既济 之 泽火革'))
    assert.ok(prompt.includes('现有两项交付下周三截止'))
  })
})

describe('MorningNoticeCard due_revisits view model (morning.ts)', () => {
  const baseMorning: MorningRes = {
    seq: 20,
    date: '2030-03-22',
    brief: null,
    readings: [],
    outlooks: [],
    night: [],
    fyi: 0,
    tidy_pending: 0,
    suggestions_new: 0,
    timers: [],
  }

  it('activates morning card when only due_revisits are present, sorts earliest first, and trims frozen_hash', () => {
    const vm = buildMorningViewModel({
      ...baseMorning,
      due_revisits: [
        {
          reading_id: '88',
          lens: 'liuyao',
          method: 'cast',
          question: '虚构问题 B',
          claim_idx: 0,
          claim: '一周内需求边界可能调整',
          revisit_at: '2030-03-22',
          look_for: '文档是否改版',
          frozen_hash: 'abcdef1234567890',
          created_ts: '2030-03-15',
        },
        {
          reading_id: '75',
          lens: 'ziwei',
          method: 'zhanbu',
          question: '虚构问题 A',
          claim_idx: 1,
          claim: '审批节奏会先卡在资源确认',
          revisit_at: '2030-03-20',
          look_for: null,
          frozen_hash: '9876543210fedcba',
          created_ts: '2030-03-10',
        },
        {
          reading_id: '99',
          lens: 'bazi',
          method: 'month',
          claim_idx: 0,
          claim: '   ',
          revisit_at: '2030-03-22',
          created_ts: '2030-03-01',
        },
      ],
    })
    assert.ok(vm)
    assert.equal(hasMorningContent({ ...baseMorning, due_revisits: [{ reading_id: '88', lens: 'liuyao', method: 'cast', claim_idx: 0, claim: '回看项', revisit_at: '2030-03-22', created_ts: '2030-03-15' }] }), true)
    assert.equal(vm.dueRevisits.length, 2)
    assert.equal(vm.dueRevisits[0]!.readingId, '75')
    assert.equal(vm.dueRevisits[0]!.lensLabel, '紫微')
    assert.equal(vm.dueRevisits[0]!.frozenHashShort, '98765432')
    assert.equal(vm.dueRevisits[1]!.readingId, '88')
    assert.equal(vm.dueRevisits[1]!.lensLabel, '六爻')
    assert.equal(vm.dueRevisits[1]!.frozenHashShort, 'abcdef12')
    assert.equal(vm.summaryText, '到期回看 2')
  })
})

// ── 2. SSR Component Rendering Tests (via Vite SSR loader) ───────────────────────────────────────────────────

describe('SSR rendering for SlashPopover, FirstImpressionMirrorCard, ChatLensComposerCard, MorningNoticeCard & BaziChartCard ARIA fix', () => {
  let server: ViteDevServer
  let lensMod: typeof import('../src/components/lens/index.ts')
  let slashMod: typeof import('../src/components/chat/SlashPopover.tsx')
  let morningCardMod: typeof import('../src/components/chat/MorningNoticeCard.tsx')

  before(async () => {
    server = await createServer({
      root: webRoot,
      logLevel: 'silent',
      server: { middlewareMode: true, hmr: false },
      appType: 'custom',
    })
    lensMod = (await server.ssrLoadModule('/src/components/lens/index.ts')) as typeof import('../src/components/lens/index.ts')
    slashMod = (await server.ssrLoadModule('/src/components/chat/SlashPopover.tsx')) as typeof import('../src/components/chat/SlashPopover.tsx')
    morningCardMod = (await server.ssrLoadModule('/src/components/chat/MorningNoticeCard.tsx')) as typeof import('../src/components/chat/MorningNoticeCard.tsx')
  })

  after(async () => {
    await server?.close()
  })

  it('DEFAULT_SLASH_COMMANDS exposes all 5 视角与占卜 commands and filters cleanly', () => {
    const lensCmds = slashMod.DEFAULT_SLASH_COMMANDS.filter((c) => c.group === '视角与占卜')
    assert.deepEqual(
      lensCmds.map((c) => c.name),
      ['gua', 'zhanbu', 'bazi', 'ziwei', 'mirror'],
    )
    assert.equal(filterSlashCommands(slashMod.DEFAULT_SLASH_COMMANDS, 'gua')[0]?.name, 'gua')
    assert.equal(filterSlashCommands(slashMod.DEFAULT_SLASH_COMMANDS, 'zhanbu')[0]?.name, 'zhanbu')
    assert.equal(filterSlashCommands(slashMod.DEFAULT_SLASH_COMMANDS, 'bazi')[0]?.name, 'bazi')
    assert.equal(filterSlashCommands(slashMod.DEFAULT_SLASH_COMMANDS, 'ziwei')[0]?.name, 'ziwei')
    assert.equal(filterSlashCommands(slashMod.DEFAULT_SLASH_COMMANDS, 'mirror')[0]?.name, 'mirror')
    assert.equal(filterSlashCommands(slashMod.DEFAULT_SLASH_COMMANDS, '占卜').length >= 2, true)
  })

  it('FirstImpressionMirrorCard renders inline birth entry when !birth_ready', () => {
    const html = renderToStaticMarkup(
      React.createElement(lensMod.FirstImpressionMirrorCard, {
        initialData: { birth_ready: false, hypotheses: [] },
        conn: null,
        onDismiss: () => {},
      }),
    )
    assert.ok(html.includes('data-testid="first-impression-mirror-card"'))
    assert.ok(html.includes('data-birth-ready="false"'))
    assert.ok(html.includes('data-testid="mirror-birth-form"'))
    assert.ok(html.includes('data-testid="mirror-cal-solar"') && html.includes('data-testid="mirror-cal-lunar"'))
    assert.ok(html.includes('data-testid="mirror-date-input"') && html.includes('data-testid="mirror-time-input"'))
    assert.ok(html.includes('data-testid="shichen-picker"'))
    assert.ok(html.includes('data-testid="city-picker"'))
    assert.ok(html.includes('暂不填写，先聊聊'))
    assert.ok(html.includes('保存并生成初识镜像'))
  })

  it('FirstImpressionMirrorCard renders compact Bazi/Ziwei preview, 3 hypotheses with calibration controls, and VOICE.md CTA when birth_ready', () => {
    const html = renderToStaticMarkup(
      React.createElement(lensMod.FirstImpressionMirrorCard, {
        initialData: FICTIONAL_MIRROR_READY,
        conn: null,
        onDismiss: () => {},
        onOpenVoiceSetup: () => {},
      }),
    )
    assert.ok(html.includes('data-birth-ready="true"'))
    assert.ok(html.includes('data-testid="bazi-chart-card"'))
    assert.ok(html.includes('data-testid="mirror-tab-bazi"') && html.includes('data-testid="mirror-tab-ziwei"') && html.includes('data-testid="mirror-tab-split"'))
    assert.ok(html.includes('data-testid="mirror-hypothesis-mirror-1"'))
    assert.ok(html.includes('data-testid="mirror-hypothesis-mirror-2"'))
    assert.ok(html.includes('data-testid="mirror-hypothesis-mirror-3"'))
    assert.ok(html.includes('已记入你的节奏画像'))
    assert.ok(html.includes('戳中了') && html.includes('不太像，我其实是…'))
    assert.ok(html.includes('data-testid="mirror-voice-cta"'))
    assert.ok(html.includes('据此起草我的语气卡 (VOICE.md)'))
  })

  it('ChatLensComposerCard renders divination controls, active matters, revisit anchors, reading result, and flagship actions', () => {
    const formHtml = renderToStaticMarkup(
      React.createElement(lensMod.ChatLensComposerCard, {
        initialTab: 'liuyao',
        initialQuestion: '虚构：本周节奏如何安排',
        matters: FICTIONAL_MATTERS,
        birthReady: false,
        conn: null,
        onClose: () => {},
        onInsertToComposer: () => {},
      }),
    )
    assert.ok(formHtml.includes('data-testid="chat-lens-composer-card"'))
    for (const tabId of ['liuyao', 'zhanbu', 'bazi', 'ziwei']) {
      assert.ok(formHtml.includes(`data-testid="lens-tab-${tabId}"`))
    }
    assert.ok(formHtml.includes('三钱法') && formHtml.includes('大衍筮法') && formHtml.includes('时间起卦'))
    assert.ok(formHtml.includes('虚构主线：新项目评估'))
    assert.equal(formHtml.includes('虚构主线：已归档旧事'), false, 'closed matters must not clutter dropdown')
    assert.ok(formHtml.includes('3天后') && formHtml.includes('1周后') && formHtml.includes('1个月后') && formHtml.includes('不设'))
    assert.ok(formHtml.includes('静心起卦'))

    const resultHtml = renderToStaticMarkup(
      React.createElement(lensMod.ChatLensComposerCard, {
        initialTab: 'liuyao',
        initialReading: FICTIONAL_READING,
        matters: FICTIONAL_MATTERS,
        conn: null,
        onClose: () => {},
        onInsertToComposer: () => {},
      }),
    )
    assert.ok(resultHtml.includes('data-testid="hexagram-card"'))
    assert.ok(resultHtml.includes('水火既济'))
    assert.ok(resultHtml.includes('先核对当前已有排期的收口进度'))
    assert.ok(resultHtml.includes('先确认交付边界和现有排期余量'))
    assert.ok(resultHtml.includes('一周内对方需求范围仍可能微调'))
    assert.ok(resultHtml.includes('只看事实对照（交叉验证）'))
    assert.ok(resultHtml.includes('发到对话里继续聊'))
  })

  it('ChatLensComposerCard renders birth-needed prompt when !birthReady and instant preview when birthReady for bazi', () => {
    const needBirthHtml = renderToStaticMarkup(
      React.createElement(lensMod.ChatLensComposerCard, {
        initialTab: 'bazi',
        birthReady: false,
        conn: null,
        onClose: () => {},
        onOpenMirror: () => {},
      }),
    )
    assert.ok(needBirthHtml.includes('data-testid="lens-birth-needed"'))
    assert.ok(needBirthHtml.includes('去初识镜像填写出生信息'))

    const previewData = LensPreviewRes.parse({
      lens: 'bazi',
      method: 'natal',
      chart_data: FICTIONAL_BAZI,
      chart_text: '甲木日主',
      summary: '虚构排盘即时预览摘要。',
    })
    const previewHtml = renderToStaticMarkup(
      React.createElement(lensMod.ChatLensComposerCard, {
        initialTab: 'bazi',
        birthReady: true,
        initialPreview: previewData,
        conn: null,
        onClose: () => {},
      }),
    )
    assert.ok(previewHtml.includes('data-testid="bazi-chart-card"'))
    assert.ok(previewHtml.includes('本命') && previewHtml.includes('流月') && previewHtml.includes('流年'))
    assert.ok(previewHtml.includes('生成解读并归档'))
    assert.ok(previewHtml.includes('虚构排盘即时预览摘要。'))
  })

  it('BaziChartCard wraps DaYun buttons inside div[role="listitem"] instead of overriding button role (verifier #44 fix)', () => {
    const html = renderToStaticMarkup(React.createElement(lensMod.BaziChartCard, { chart: FICTIONAL_BAZI }))
    assert.ok(html.includes('<div role="listitem"'))
    assert.equal(/<button[^>]*role="listitem"/.test(html), false, 'button must keep native ARIA role')
  })

  it('MorningNoticeCard surfaces due_revisits summary cleanly', () => {
    const html = renderToStaticMarkup(
      React.createElement(morningCardMod.MorningNoticeCard, {
        data: {
          seq: 21,
          date: '2030-03-22',
          brief: null,
          readings: [],
          outlooks: [],
          night: [],
          fyi: 0,
          tidy_pending: 0,
          suggestions_new: 0,
          timers: [],
          due_revisits: [
            {
              reading_id: '88',
              lens: 'liuyao',
              method: 'cast',
              claim_idx: 0,
              claim: '虚构回看判断',
              revisit_at: '2030-03-22',
              created_ts: '2030-03-15',
            },
          ],
        },
      }),
    )
    assert.ok(html.includes('data-testid="morning-notice-card"'))
    assert.ok(html.includes('到期回看 1'))
  })
})

// ── 3. Strict CSP, Reduced-Motion, Contract & Wiring Guardrails ──────────────────────────────────────────────

describe('Strict CSP, reduced-motion, and Chat/Profile wiring guardrails (Issue #271)', () => {
  const checkedFiles = [
    'components/lens/chat-helpers.ts',
    'components/lens/FirstImpressionMirrorCard.tsx',
    'components/lens/ChatLensComposerCard.tsx',
    'components/lens/CityPicker.tsx',
    'components/lens/BaziChartCard.tsx',
    'components/chat/SlashPopover.tsx',
    'components/chat/MorningNoticeCard.tsx',
    'components/chat/morning.ts',
    'views/ChatView.tsx',
    'views/chat/ChatComposer.tsx',
    'views/settings/ProfilePane.tsx',
  ] as const

  it('every created/modified TS/TSX file obeys strict ut-app:// CSP and PD-02 tone rules', () => {
    for (const rel of checkedFiles) {
      const src = readFileSync(path.join(webSrc, rel), 'utf8')
      assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${rel} must not inject raw HTML`)
      assert.equal(/<iframe\b|<script\b/i.test(src), false, `${rel} must not embed iframe/script`)
      assert.equal(/https?:\/\//.test(src), false, `${rel} must not contain remote URLs`)
      assert.equal(src.includes(BANNED_TERM), false, `${rel} must not contain banned honorific`)
    }
  })

  it('lens-chat.css uses workbench tokens, light-dark(), container fallbacks, and strict reduced-motion overrides', () => {
    const css = readFileSync(path.join(webSrc, 'styles/lens-chat.css'), 'utf8')
    assert.equal(/https?:\/\/|@import\b|\burl\s*\(/i.test(css), false, 'lens-chat.css must not load remote URLs or CSS imports')
    assert.ok(css.includes('light-dark('))
    assert.ok(css.includes('var(--bg-surface)') && css.includes('var(--accent-soft)') && css.includes('var(--r-card)'))
    assert.ok(css.includes('@media (prefers-reduced-motion: reduce)'))
    assert.ok(css.includes(':root[data-motion="off"]'))
    assert.ok(css.includes('animation: none !important'))
  })

  it('wires ChatView, ChatComposer, MorningNoticeCard, and ProfilePane contracts cleanly', () => {
    const chatView = readFileSync(path.join(webSrc, 'views/ChatView.tsx'), 'utf8')
    const composer = readFileSync(path.join(webSrc, 'views/chat/ChatComposer.tsx'), 'utf8')
    const morningCard = readFileSync(path.join(webSrc, 'components/chat/MorningNoticeCard.tsx'), 'utf8')
    const profilePane = readFileSync(path.join(webSrc, 'views/settings/ProfilePane.tsx'), 'utf8')
    const mirrorCard = readFileSync(path.join(webSrc, 'components/lens/FirstImpressionMirrorCard.tsx'), 'utf8')
    const lensComposer = readFileSync(path.join(webSrc, 'components/lens/ChatLensComposerCard.tsx'), 'utf8')

    // ChatView & ChatComposer wiring
    assert.ok(chatView.includes('parseLensSlashInput'))
    assert.ok(chatView.includes('<FirstImpressionMirrorCard'))
    assert.ok(chatView.includes('<ChatLensComposerCard'))
    assert.ok(chatView.includes('requestVoiceSetup'))
    assert.ok(composer.includes('data-testid="composer-lens-toggle"'))
    assert.ok(composer.includes('问一卦 / 看命盘'))

    // MorningNoticeCard due revisits wiring
    assert.ok(morningCard.includes('条冻结的旧判断到了回看日'))
    assert.ok(morningCard.includes('morning-due-revisits'))

    // FirstImpressionMirrorCard API wiring (hash-locked profile save + mirror feedback)
    assert.ok(mirrorCard.includes("request('GET', '/api/v1/self/profile')"))
    assert.ok(mirrorCard.includes('w5.saveProfile('))
    assert.ok(mirrorCard.includes('w5.submitMirrorFeedback('))
    assert.ok(mirrorCard.includes('fetchMirror('))

    // ChatLensComposerCard API wiring (askReading + previewLens + createCrosscheck + reduced motion + prop-change reset)
    assert.ok(lensComposer.includes('w5.askReading('))
    assert.ok(lensComposer.includes('previewLens('))
    assert.ok(lensComposer.includes('w5.createCrosscheck('))
    assert.ok(lensComposer.includes('prefersReducedMotion()'))
    assert.ok(
      lensComposer.includes('prevInitialRef') &&
        lensComposer.includes('setReadingSnapshot(null)') &&
        lensComposer.includes('setDuzePrompt(null)') &&
        lensComposer.includes('setCastErr(null)'),
      'ChatLensComposerCard must clear stale reading/duze/error state when slash props change while open',
    )

    // ProfilePane CityPicker + ShichenPicker + previewLens + brand-new birth normalization + readonly SegmentedControls
    assert.ok(profilePane.includes('<CityPicker'))
    assert.ok(profilePane.includes('<ShichenPicker'))
    assert.ok(profilePane.includes('previewLens('))
    assert.ok(profilePane.includes('<BaziChartCard') && profilePane.includes('<ZiweiChartCard'))
    assert.ok(profilePane.includes('w5.saveProfile('))
    assert.ok(profilePane.includes('normalizeProfileValuesForSave('))
    const readonlySegMatches = profilePane.match(/<SegmentedControl<[^>]+>\s+value=\{bDraft\.(?:calendar|gender)\}\s+disabled=\{readonly\}/g) ?? []
    assert.equal(readonlySegMatches.length, 2, 'both calendar and gender SegmentedControls must receive disabled={readonly}')
  })
})
