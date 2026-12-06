// Pure TypeScript helpers for UnTread Android/Expo lens visual cards, quick casting, city quick-fill, and due revisits.
// Zero react-native / JSX imports so Node 24 tests can exercise every calculation directly.
import type {
  BaziChartData,
  ChartData,
  LiuyaoChartData,
  Reading,
  ZiweiChartData,
} from '../../../../../protocol/api/entities.ts'
import type { CityItem, DueRevisit } from '../../../../../protocol/api/ledgers.ts'
import { addDays, localDate } from '../../w5/dates.ts'
import {
  castMethodName,
  interpretationModeLabel,
  lensMethodName,
  lensName,
} from '../../w5/labels.ts'

// ── Five Elements (五行) Theme Token Mapping ───────────────────────────────────────────────────────────────────
// Strictly mapped onto clients/app/global.css Uniwind semantic tokens (adaptive in both light & dark modes).

export const FIVE_ELEMENTS = ['木', '火', '土', '金', '水'] as const
export type FiveElement = (typeof FIVE_ELEMENTS)[number]

export type ElementTone = {
  slug: 'wood' | 'fire' | 'earth' | 'metal' | 'water' | 'neutral'
  bar: string
  dot: string
  chipBg: string
  chipBorder: string
  text: string
}

const ELEMENT_TONES: Record<FiveElement, ElementTone> = {
  木: {
    slug: 'wood',
    bar: 'bg-success',
    dot: 'bg-success',
    chipBg: 'bg-success/12',
    chipBorder: 'border-success/35',
    text: 'text-success',
  },
  火: {
    slug: 'fire',
    bar: 'bg-destructive',
    dot: 'bg-destructive',
    chipBg: 'bg-destructive/12',
    chipBorder: 'border-destructive/35',
    text: 'text-destructive',
  },
  土: {
    slug: 'earth',
    bar: 'bg-warning',
    dot: 'bg-warning',
    chipBg: 'bg-warning/15',
    chipBorder: 'border-warning/35',
    text: 'text-warning',
  },
  金: {
    slug: 'metal',
    bar: 'bg-muted-foreground',
    dot: 'bg-muted-foreground',
    chipBg: 'bg-secondary',
    chipBorder: 'border-border',
    text: 'text-foreground',
  },
  水: {
    slug: 'water',
    bar: 'bg-primary',
    dot: 'bg-primary',
    chipBg: 'bg-primary/12',
    chipBorder: 'border-primary/35',
    text: 'text-primary',
  },
}

const NEUTRAL_TONE: ElementTone = {
  slug: 'neutral',
  bar: 'bg-muted-foreground',
  dot: 'bg-muted-foreground',
  chipBg: 'bg-muted',
  chipBorder: 'border-border',
  text: 'text-foreground',
}

export function elementTone(el: string | null | undefined): ElementTone {
  const key = el?.trim() as FiveElement | undefined
  return key && key in ELEMENT_TONES ? ELEMENT_TONES[key] : NEUTRAL_TONE
}

export type NormalizedElementBar = {
  element: FiveElement
  tone: ElementTone
  count: number
  percent: number
}

/** Normalize Five Elements to canonical 木/火/土/金/水 order with safe clamped percentages. */
export function normalizeElementBars(elements: BaziChartData['elements']): NormalizedElementBar[] {
  const byEl = new Map<string, { count: number; percent: number }>()
  for (const item of elements) {
    byEl.set(item.element.trim(), {
      count: Number.isFinite(item.count) ? Math.max(0, item.count) : 0,
      percent: Number.isFinite(item.percent) ? Math.max(0, Math.min(100, item.percent)) : 0,
    })
  }
  const raw = FIVE_ELEMENTS.map((el) => {
    const found = byEl.get(el)
    return {
      element: el,
      tone: elementTone(el),
      count: found?.count ?? 0,
      percent: found?.percent ?? 0,
    }
  })
  const pctSum = raw.reduce((s, r) => s + r.percent, 0)
  const cntSum = raw.reduce((s, r) => s + r.count, 0)
  if (pctSum <= 0 && cntSum > 0) {
    return raw.map((r) => ({ ...r, percent: Math.round((r.count / cntSum) * 1000) / 10 }))
  }
  return raw
}

export type BaziDayun = BaziChartData['dayun'][number]

/** Pick the active DaYun cycle, falling back to the first cycle if none is flagged active. */
export function activeDayunOf(chart: Pick<BaziChartData, 'dayun'>): BaziDayun | null {
  if (!chart.dayun.length) return null
  return chart.dayun.find((d) => d.active) ?? chart.dayun[0] ?? null
}

export function formatGenderLabel(gender?: string | null): string {
  if (gender === 'male') return '男'
  if (gender === 'female') return '女'
  return gender ?? ''
}

export function formatCalendarLabel(calendar?: string | null): string {
  if (calendar === 'solar') return '公历'
  if (calendar === 'lunar') return '农历'
  return calendar ?? ''
}

export function formatVoidLabel(voidBranches?: readonly [string, string] | readonly string[] | null): string {
  if (!voidBranches || voidBranches.length === 0) return ''
  return voidBranches.filter(Boolean).join('')
}

export function formatFrozenSeal(frozenHash?: string | null): string | null {
  const clean = frozenHash?.trim()
  if (!clean) return null
  return `原文已冻结 · #${clean.slice(0, 8)}`
}

export function formatInterpretationLabel(mode?: string | null): string | null {
  const clean = mode?.trim()
  if (!clean) return null
  return interpretationModeLabel(clean) || clean
}

export function formatCastMethod(method?: string | null): string {
  if (!method) return ''
  return castMethodName(method) || method
}

// ── Ziwei (紫微) Helpers ───────────────────────────────────────────────────────────────────────────────────────

export const EARTHLY_BRANCHES = ['子', '丑', '寅', '卯', '辰', '巳', '午', '未', '申', '酉', '戌', '亥'] as const
export type EarthlyBranch = (typeof EARTHLY_BRANCHES)[number]
export type ZiweiPalace = ZiweiChartData['palaces'][number]

export type SihuaSlug = 'lu' | 'quan' | 'ke' | 'ji'
export type SihuaTone = {
  slug: SihuaSlug
  char: string
  bg: string
  border: string
  text: string
}

const SIHUA_TONES: Record<SihuaSlug, SihuaTone> = {
  lu: { slug: 'lu', char: '禄', bg: 'bg-success/15', border: 'border-success/35', text: 'text-success' },
  quan: { slug: 'quan', char: '权', bg: 'bg-warning/15', border: 'border-warning/35', text: 'text-warning' },
  ke: { slug: 'ke', char: '科', bg: 'bg-primary/15', border: 'border-primary/35', text: 'text-primary' },
  ji: { slug: 'ji', char: '忌', bg: 'bg-destructive/15', border: 'border-destructive/35', text: 'text-destructive' },
}

export function sihuaSlug(val?: string | null): SihuaSlug | null {
  if (!val) return null
  const s = val.trim()
  if (s === '禄' || s === '化禄') return 'lu'
  if (s === '权' || s === '化权') return 'quan'
  if (s === '科' || s === '化科') return 'ke'
  if (s === '忌' || s === '化忌') return 'ji'
  return null
}

export function sihuaTone(val?: string | null): SihuaTone | null {
  const slug = sihuaSlug(val)
  return slug ? SIHUA_TONES[slug] : null
}

export function sihuaShortChar(val?: string | null): string {
  return sihuaTone(val)?.char ?? val?.trim() ?? ''
}

export function ziweiModeLabel(mode: string): string {
  if (mode === 'natal') return '本命盘'
  if (mode === 'month') return '流月盘'
  if (mode === 'year') return '流年盘'
  if (mode === 'zhanbu') return '紫占盘'
  return lensMethodName('ziwei', mode) || mode
}

export function findMingPalace(chart: Pick<ZiweiChartData, 'palaces' | 'mingBranch'>): ZiweiPalace | null {
  return chart.palaces.find((p) => p.isMing || p.branch === chart.mingBranch) ?? null
}

export function findShenPalace(chart: Pick<ZiweiChartData, 'palaces' | 'shenBranch'>): ZiweiPalace | null {
  return chart.palaces.find((p) => p.isShen || p.branch === chart.shenBranch) ?? null
}

/** Order the 12 palaces starting at 命宫 (counter-clockwise around the traditional 12-palace sequence). */
export function sortPalacesFromMing(chart: Pick<ZiweiChartData, 'palaces' | 'mingBranch'>): ZiweiPalace[] {
  const byBranch = new Map<string, ZiweiPalace>()
  for (const p of chart.palaces) byBranch.set(p.branch, p)
  const mingIdx = EARTHLY_BRANCHES.indexOf(chart.mingBranch as EarthlyBranch)
  if (mingIdx < 0) return [...chart.palaces]
  const ordered: ZiweiPalace[] = []
  for (let step = 0; step < 12; step++) {
    const branch = EARTHLY_BRANCHES[(mingIdx - step + 12) % 12]!
    const p = byBranch.get(branch)
    if (p) ordered.push(p)
  }
  for (const p of chart.palaces) {
    if (!ordered.some((o) => o.branch === p.branch)) ordered.push(p)
  }
  return ordered
}

/** Compute the 4 三方四正 branches (本宫 + 三合二宫 + 对宫), preferring payload `sanfang` with deterministic fallback. */
export function computeSanfang(branch: string, palace?: Pick<ZiweiPalace, 'sanfang'> | null): string[] {
  if (palace?.sanfang && palace.sanfang.length > 0) {
    const out: string[] = []
    if (!palace.sanfang.includes(branch)) out.push(branch)
    for (const b of palace.sanfang) {
      if (b && !out.includes(b)) out.push(b)
    }
    return out
  }
  const idx = EARTHLY_BRANCHES.indexOf(branch as EarthlyBranch)
  if (idx < 0) return [branch]
  return [
    EARTHLY_BRANCHES[idx]!,
    EARTHLY_BRANCHES[(idx + 4) % 12]!,
    EARTHLY_BRANCHES[(idx + 8) % 12]!,
    EARTHLY_BRANCHES[(idx + 6) % 12]!,
  ]
}

export type SanfangRole = 'self' | 'opposite' | 'trine' | null

export function getSanfangRelation(
  activeBranch: string | null,
  targetBranch: string,
  palaces: readonly ZiweiPalace[],
): SanfangRole {
  if (!activeBranch) return null
  if (targetBranch === activeBranch) return 'self'
  const activePalace = palaces.find((p) => p.branch === activeBranch) ?? null
  const group = computeSanfang(activeBranch, activePalace)
  if (!group.includes(targetBranch)) return null
  const aIdx = EARTHLY_BRANCHES.indexOf(activeBranch as EarthlyBranch)
  const tIdx = EARTHLY_BRANCHES.indexOf(targetBranch as EarthlyBranch)
  if (aIdx >= 0 && tIdx >= 0 && (aIdx + 6) % 12 === tIdx) return 'opposite'
  return 'trine'
}

// ── Liuyao / Hexagram (六爻) Helpers ───────────────────────────────────────────────────────────────────────────

export type LiuyaoLine = LiuyaoChartData['lines'][number]

/** Sort hexagram lines top-to-bottom (position 6 → 1) for visual bar drawing and detail rows. */
export function sortLinesTopToBottom(lines: readonly LiuyaoLine[]): LiuyaoLine[] {
  return [...lines].sort((a, b) => b.position - a.position)
}

export function resolveLineYang(line: Pick<LiuyaoLine, 'yinYang' | 'value'>): boolean {
  if (line.yinYang === 'yang') return true
  if (line.yinYang === 'yin') return false
  return line.value === 7 || line.value === 9
}

export function resolveTransformedYang(
  line: Pick<LiuyaoLine, 'yinYang' | 'value' | 'moving' | 'changedTo'>,
): boolean {
  const primary = resolveLineYang(line)
  if (!line.moving) return primary
  if (line.changedTo === 'yang') return true
  if (line.changedTo === 'yin') return false
  return !primary
}

/** Moving-line glyph: ○ for 老阳 (9) and × for 老阴 (6); null for quiet lines (7/8). */
export function movingMarker(line: Pick<LiuyaoLine, 'moving' | 'value' | 'yinYang'>): '○' | '×' | null {
  if (!line.moving) return null
  if (line.value === 9) return '○'
  if (line.value === 6) return '×'
  return resolveLineYang(line) ? '○' : '×'
}

// ── Can Tab Quick-Ask & Reading List Helpers ───────────────────────────────────────────────────────────────────

export type LensId = 'bazi' | 'ziwei' | 'liuyao'

export const CANONICAL_LENSES: readonly { id: LensId; label: string; methods: readonly string[]; needsBirth: boolean }[] = [
  { id: 'bazi', label: '八字', methods: ['natal', 'month', 'year'], needsBirth: true },
  { id: 'ziwei', label: '紫微', methods: ['natal', 'month', 'zhanbu'], needsBirth: true },
  { id: 'liuyao', label: '六爻', methods: ['cast', 'day', 'week', 'month'], needsBirth: false },
] as const

const SHORT_METHOD_LABEL: Record<string, string> = {
  natal: '本命',
  month: '流月',
  year: '流年',
  zhanbu: '紫占',
  cast: '起卦',
  day: '日运',
  week: '周运',
}

export function shortMethodLabel(lens: string, method: string): string {
  if (lens === 'liuyao' && method === 'month') return '月运'
  return SHORT_METHOD_LABEL[method] ?? (lensMethodName(lens, method) || method)
}

export function methodsForLens(
  lensId: string,
  hubMethods?: readonly string[] | null,
): { v: string; label: string }[] {
  const canonical = CANONICAL_LENSES.find((l) => l.id === lensId)
  const raw = hubMethods && hubMethods.length > 0 ? hubMethods : (canonical?.methods ?? [])
  const seen = new Set<string>()
  const out: { v: string; label: string }[] = []
  for (const m of raw) {
    if (!m || seen.has(m)) continue
    seen.add(m)
    out.push({ v: m, label: shortMethodLabel(lensId, m) })
  }
  return out
}

export function defaultMethodForLens(lensId: string, hubMethods?: readonly string[] | null): string {
  const opts = methodsForLens(lensId, hubMethods)
  if (!opts.length) return ''
  if (lensId === 'liuyao' && opts.some((o) => o.v === 'cast')) return 'cast'
  if (lensId === 'bazi' && opts.some((o) => o.v === 'natal')) return 'natal'
  if (lensId === 'ziwei' && opts.some((o) => o.v === 'natal')) return 'natal'
  return opts[0]!.v
}

export const CAST_METHOD_CHOICES = [
  { v: 'coins', label: '三钱法' },
  { v: 'dayan', label: '大衍' },
  { v: 'time', label: '时间' },
] as const
export type CastMethodChoice = (typeof CAST_METHOD_CHOICES)[number]['v']

export const REVISIT_QUICK_OPTIONS = [
  { v: '', label: '不设', days: 0 },
  { v: '3d', label: '3天后', days: 3 },
  { v: '7d', label: '1周后', days: 7 },
  { v: '30d', label: '1个月后', days: 30 },
] as const
export type RevisitQuickKey = (typeof REVISIT_QUICK_OPTIONS)[number]['v']

/** Convert a quick revisit preset (`3d`/`7d`/`30d`) to a `YYYY-MM-DD` date string relative to `baseDate`. */
export function computeRevisitDate(key: RevisitQuickKey, baseDate = localDate(Date.now())): string | undefined {
  const opt = REVISIT_QUICK_OPTIONS.find((o) => o.v === key)
  if (!opt || opt.days <= 0) return undefined
  return addDays(baseDate, opt.days)
}

/** Derive an implicit horizon when the chosen lens method corresponds to a calendar horizon. */
export function horizonForMethod(method: string): 'day' | 'week' | 'month' | undefined {
  if (method === 'day' || method === 'week' || method === 'month') return method
  return undefined
}

/** Calm default question when the user taps 1-tap ask without typing custom prose. */
export function defaultQuestionFor(lens: string, method: string): string {
  const l = lensName(lens) || lens
  const m = lensMethodName(lens, method) || shortMethodLabel(lens, method)
  if (lens === 'liuyao') return `${l}${m || '起卦'}：观当下态势与留意点`
  if (method === 'zhanbu') return `${l}紫占：观此事当下走势与留意点`
  if (method === 'month') return `${l}流月：看本月节奏与留意点`
  if (method === 'year') return `${l}流年：看今年主线与节奏`
  return `${l}${m || '本命'}：看整体节奏与近期留意点`
}

/** Compact one-line chart/hexagram summary tag for reading list rows. */
export function readingChartTag(chart?: ChartData | null): string | null {
  if (!chart) return null
  if (chart.kind === 'bazi') {
    const dm = `${chart.dayMaster.stem}${chart.dayMaster.element}`
    const strength = chart.dayMaster.strength ? ` · ${chart.dayMaster.strength}` : ''
    const pillars = chart.pillars.map((p) => `${p.stem}${p.branch}`).join(' ')
    return pillars ? `${dm}${strength} · ${pillars}` : `${dm}${strength}`
  }
  if (chart.kind === 'ziwei') {
    const ming = findMingPalace(chart)
    const stars = ming?.majorStars.slice(0, 2).map((s) => s.name).join('') || '空宫'
    return `${chart.bureau} · 命宫${stars}`
  }
  if (chart.kind === 'liuyao') {
    return chart.transformed
      ? `${chart.primary.name} → ${chart.transformed.name}`
      : chart.primary.name
  }
  return null
}

export function isReadingFrozen(r: Pick<Reading, 'frozen_hash' | 'status'>): boolean {
  return Boolean(r.frozen_hash && r.frozen_hash.trim().length > 0 && r.status === 'done')
}

/** True if the reading has at least one claim whose revisit_at date has arrived (or any scheduled claim with zero revisits yet). */
export function readingRevisitPending(
  r: Pick<Reading, 'status' | 'claims' | 'revisits'>,
  today = localDate(Date.now()),
): boolean {
  if (r.status !== 'done' || !r.claims.length) return false
  const covered = new Set(
    r.revisits
      .map((v) => v.claim_idx)
      .filter((idx): idx is number => typeof idx === 'number'),
  )
  const hasWholeRevisit = r.revisits.some((v) => v.claim_idx === null || v.claim_idx === undefined)
  for (let i = 0; i < r.claims.length; i++) {
    const c = r.claims[i]!
    if (!c.revisit_at) continue
    if (c.revisit_at <= today && !covered.has(i) && !hasWholeRevisit) return true
  }
  return false
}

/** Build a concise deterministic lens summary string for prefilling `w5.createCrosscheck`. */
export function buildLensSummaryForCrosscheck(
  r: Pick<Reading, 'lens' | 'method' | 'reading' | 'notice'> & Partial<Pick<Reading, 'lens_name' | 'chart_data'>>,
): string {
  const header = [r.lens_name ?? lensName(r.lens), r.method ? lensMethodName(r.lens, r.method) : ''].filter(Boolean).join(' · ')
  const tag = readingChartTag(r.chart_data)
  const excerpt = (r.reading ?? '').replace(/\s+/g, ' ').trim().slice(0, 240)
  const noticeLine = r.notice.length ? `留意：${r.notice.slice(0, 2).join('；')}` : ''
  return [header, tag, excerpt, noticeLine].filter(Boolean).join('\n')
}

// ── City Quick-Fill & Birth Preview Helpers (`du/chart.tsx`) ───────────────────────────────────────────────────

export type FallbackCityItem = CityItem & {
  pinyin?: string
  abbr?: string
}

export const FALLBACK_CITIES: readonly FallbackCityItem[] = [
  { name: '北京', province: '北京', lon: 116.407, tz: 8, pinyin: 'beijing', abbr: 'bj' },
  { name: '上海', province: '上海', lon: 121.474, tz: 8, pinyin: 'shanghai', abbr: 'sh' },
  { name: '广州', province: '广东', lon: 113.264, tz: 8, pinyin: 'guangzhou', abbr: 'gz' },
  { name: '深圳', province: '广东', lon: 114.058, tz: 8, pinyin: 'shenzhen', abbr: 'sz' },
  { name: '杭州', province: '浙江', lon: 120.155, tz: 8, pinyin: 'hangzhou', abbr: 'hz' },
  { name: '成都', province: '四川', lon: 104.066, tz: 8, pinyin: 'chengdu', abbr: 'cd' },
  { name: '南京', province: '江苏', lon: 118.797, tz: 8, pinyin: 'nanjing', abbr: 'nj' },
  { name: '苏州', province: '江苏', lon: 120.585, tz: 8, pinyin: 'suzhou', abbr: 'sz' },
  { name: '武汉', province: '湖北', lon: 114.305, tz: 8, pinyin: 'wuhan', abbr: 'wh' },
  { name: '西安', province: '陕西', lon: 108.94, tz: 8, pinyin: 'xian', abbr: 'xa' },
  { name: '重庆', province: '重庆', lon: 106.551, tz: 8, pinyin: 'chongqing', abbr: 'cq' },
  { name: '天津', province: '天津', lon: 117.2, tz: 8, pinyin: 'tianjin', abbr: 'tj' },
  { name: '长沙', province: '湖南', lon: 112.939, tz: 8, pinyin: 'changsha', abbr: 'cs' },
  { name: '郑州', province: '河南', lon: 113.625, tz: 8, pinyin: 'zhengzhou', abbr: 'zz' },
  { name: '青岛', province: '山东', lon: 120.383, tz: 8, pinyin: 'qingdao', abbr: 'qd' },
  { name: '厦门', province: '福建', lon: 118.089, tz: 8, pinyin: 'xiamen', abbr: 'xm' },
  { name: '福州', province: '福建', lon: 119.296, tz: 8, pinyin: 'fuzhou', abbr: 'fz' },
  { name: '宁波', province: '浙江', lon: 121.55, tz: 8, pinyin: 'ningbo', abbr: 'nb' },
  { name: '合肥', province: '安徽', lon: 117.227, tz: 8, pinyin: 'hefei', abbr: 'hf' },
  { name: '济南', province: '山东', lon: 117.12, tz: 8, pinyin: 'jinan', abbr: 'jn' },
  { name: '沈阳', province: '辽宁', lon: 123.431, tz: 8, pinyin: 'shenyang', abbr: 'sy' },
  { name: '大连', province: '辽宁', lon: 121.615, tz: 8, pinyin: 'dalian', abbr: 'dl' },
  { name: '哈尔滨', province: '黑龙江', lon: 126.535, tz: 8, pinyin: 'haerbin', abbr: 'heb' },
  { name: '昆明', province: '云南', lon: 102.833, tz: 8, pinyin: 'kunming', abbr: 'km' },
  { name: '乌鲁木齐', province: '新疆', lon: 87.617, tz: 8, pinyin: 'wulumuqi', abbr: 'wlmq' },
  { name: '香港', province: '香港', lon: 114.169, tz: 8, pinyin: 'xianggang hongkong', abbr: 'hk' },
  { name: '台北', province: '台湾', lon: 121.565, tz: 8, pinyin: 'taibei taipei', abbr: 'tb' },
  { name: '新加坡', province: '海外', lon: 103.82, tz: 8, pinyin: 'xinjiapo singapore', abbr: 'sg' },
  { name: '东京', province: '海外', lon: 139.692, tz: 9, pinyin: 'dongjing tokyo', abbr: 'tyo' },
  { name: '首尔', province: '海外', lon: 126.978, tz: 9, pinyin: 'shouer seoul', abbr: 'sel' },
  { name: '伦敦', province: '海外', lon: -0.128, tz: 0, pinyin: 'lundun london', abbr: 'lon' },
  { name: '纽约', province: '海外', lon: -74.006, tz: -5, pinyin: 'niuyue newyork', abbr: 'nyc' },
  { name: '洛杉矶', province: '海外', lon: -118.244, tz: -8, pinyin: 'luoshanji losangeles', abbr: 'la' },
] as const

const FALLBACK_BY_NAME = new Map<string, FallbackCityItem>(FALLBACK_CITIES.map((c) => [c.name, c]))

/** Filter cities by Chinese name, province, full pinyin, or initials; exact/prefix hits rank first. */
export function filterCities(
  cities: readonly FallbackCityItem[],
  query: string,
  limit = 10,
): FallbackCityItem[] {
  const q = query.trim().toLowerCase()
  if (!q) return cities.slice(0, limit)
  const scored: { city: FallbackCityItem; rank: number }[] = []
  for (const c of cities) {
    const name = c.name.toLowerCase()
    const prov = (c.province ?? '').toLowerCase()
    const py = (c.pinyin ?? '').toLowerCase()
    const abbr = (c.abbr ?? '').toLowerCase()
    const pyParts = py ? py.split(/\s+/) : []
    let rank = 99
    if (name === q || pyParts.includes(q) || abbr === q) rank = 0
    else if (name.startsWith(q) || pyParts.some((p) => p.startsWith(q)) || abbr.startsWith(q)) rank = 1
    else if (name.includes(q) || py.includes(q) || prov.startsWith(q)) rank = 2
    else if (prov.includes(q)) rank = 3
    if (rank < 99) scored.push({ city: c, rank })
  }
  scored.sort((a, b) => a.rank - b.rank)
  return scored.slice(0, limit).map((s) => s.city)
}

/** Merge live Hub `/api/v1/lenses/cities` results with built-in fallback list, deduplicating by name. */
export function mergeCityResults(
  remote: readonly CityItem[],
  fallback: readonly FallbackCityItem[],
  query: string,
  limit = 10,
): FallbackCityItem[] {
  const seen = new Set<string>()
  const merged: FallbackCityItem[] = []
  for (const r of remote) {
    if (!r.name || seen.has(r.name)) continue
    seen.add(r.name)
    const fb = FALLBACK_BY_NAME.get(r.name)
    merged.push({
      name: r.name,
      province: r.province ?? fb?.province,
      lon: r.lon,
      tz: r.tz ?? fb?.tz ?? 8,
      pinyin: fb?.pinyin,
      abbr: fb?.abbr,
    })
  }
  for (const f of filterCities(fallback, query, limit)) {
    if (seen.has(f.name)) continue
    seen.add(f.name)
    merged.push(f)
  }
  return merged.slice(0, limit)
}

export function formatLongitude(lon: number): string {
  if (!Number.isFinite(lon)) return ''
  return `${Math.abs(lon).toFixed(2)}°${lon >= 0 ? 'E' : 'W'}`
}

export function formatTimezone(tz?: number): string {
  if (tz === undefined || !Number.isFinite(tz)) return 'UTC+8'
  const rounded = Math.trunc(tz)
  return rounded >= 0 ? `UTC+${rounded}` : `UTC${rounded}`
}

export type BirthDraft = Record<string, unknown>

/** Extract the `birth` sub-object from `self.yaml` profile form values safely. */
export function extractBirthDraft(values: unknown): BirthDraft | null {
  if (!values || typeof values !== 'object' || Array.isArray(values)) return null
  const b = (values as Record<string, unknown>).birth
  if (!b || typeof b !== 'object' || Array.isArray(b)) return null
  return b as BirthDraft
}

/** True when birth draft has the minimum valid fields to request a live Bazi/Ziwei natal preview. */
export function isBirthPreviewReady(birth: BirthDraft | null): boolean {
  if (!birth) return false
  const date = typeof birth.date === 'string' ? birth.date.trim() : ''
  if (!/^\d{4}-\d{2}-\d{2}$/.test(date)) return false
  const gender = birth.gender
  if (gender !== 'male' && gender !== 'female') return false
  const time = typeof birth.time === 'string' ? birth.time.trim() : ''
  const hasTime = /^([01]\d|2[0-3]):[0-5]\d$/.test(time)
  const hasShichen = typeof birth.shichen === 'string' && birth.shichen.trim().length > 0
  const uncertain = birth.birth_time_uncertain === true
  if (!hasTime && !hasShichen && !uncertain) return false
  const lon = birth.longitude
  const place = typeof birth.place === 'string' ? birth.place.trim() : ''
  const hasLon = typeof lon === 'number' && Number.isFinite(lon) && Math.abs(lon) <= 180
  if (!hasLon && !place) return false
  return true
}

/** Immutably patch `birth.place`, `birth.longitude`, and `birth.timezone` onto profile form values. */
export function applyCityToProfileValues(values: unknown, city: Pick<CityItem, 'name' | 'lon' | 'tz'>): Record<string, unknown> {
  const root = values && typeof values === 'object' && !Array.isArray(values)
    ? { ...(values as Record<string, unknown>) }
    : {}
  const prevBirth = root.birth && typeof root.birth === 'object' && !Array.isArray(root.birth)
    ? { ...(root.birth as Record<string, unknown>) }
    : {}
  prevBirth.place = city.name
  prevBirth.longitude = city.lon
  prevBirth.timezone = city.tz ?? 8
  root.birth = prevBirth
  return root
}

// ── Due Revisit Helpers (`today.tsx`) ──────────────────────────────────────────────────────────────────────────

export function isOverdueRevisit(item: Pick<DueRevisit, 'revisit_at'>, date: string): boolean {
  return Boolean(item.revisit_at && item.revisit_at < date)
}

/** Filter due revisits to items due on or before `date` (deduped by reading_id + claim_idx), overdue first. */
export function filterDueRevisits(
  items: readonly DueRevisit[] | null | undefined,
  date: string,
): DueRevisit[] {
  if (!items || items.length === 0) return []
  const seen = new Set<string>()
  const due: DueRevisit[] = []
  for (const item of items) {
    if (!item.reading_id || !item.claim) continue
    if (item.revisit_at && item.revisit_at > date) continue
    const key = `${item.reading_id}:${item.claim_idx}`
    if (seen.has(key)) continue
    seen.add(key)
    due.push(item)
  }
  return sortDueRevisits(due, date)
}

/** Sort due revisits: overdue items earliest first, then due-today items, then newest reading first. */
export function sortDueRevisits(items: readonly DueRevisit[], date: string): DueRevisit[] {
  return [...items].sort((a, b) => {
    const aOver = isOverdueRevisit(a, date) ? 0 : 1
    const bOver = isOverdueRevisit(b, date) ? 0 : 1
    if (aOver !== bOver) return aOver - bOver
    if (a.revisit_at !== b.revisit_at) return a.revisit_at < b.revisit_at ? -1 : 1
    return a.claim_idx - b.claim_idx
  })
}
