// Pure TypeScript helpers for UnTread Web lens visual charts & CityPicker.
// Zero React/CSS imports so Node 24 tests can exercise all geometry, ordering, sanfang, and search logic directly.
import type { BaziChartData, LiuyaoChartData, ZiweiChartData } from '../../../../../protocol/api/entities.ts'
import type { CityItem } from '../../../../../protocol/api/ledgers.ts'
import { castMethodName, interpretationModeLabel, lensMethodName } from '../../../../shared/src/w5/labels.ts'

// ── Five Elements (五行) ──────────────────────────────────────────────────────────────────────────────────────

export const FIVE_ELEMENTS = ['木', '火', '土', '金', '水'] as const
export type FiveElement = (typeof FIVE_ELEMENTS)[number]
export type ElementSlug = 'wood' | 'fire' | 'earth' | 'metal' | 'water' | 'neutral'

const ELEMENT_SLUG_MAP: Record<string, ElementSlug> = {
  木: 'wood',
  火: 'fire',
  土: 'earth',
  金: 'metal',
  水: 'water',
}

export function elementSlug(el: string | null | undefined): ElementSlug {
  if (!el) return 'neutral'
  return ELEMENT_SLUG_MAP[el.trim()] ?? 'neutral'
}

export type NormalizedElementBar = {
  element: FiveElement
  slug: ElementSlug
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
      slug: elementSlug(el),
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

// ── Shared Seal & Mode Labels ─────────────────────────────────────────────────────────────────────────────────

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

// ── Ziwei 4×4 十二宫方盘 (12-Palace Square Grid) ───────────────────────────────────────────────────────────────

export const EARTHLY_BRANCHES = ['子', '丑', '寅', '卯', '辰', '巳', '午', '未', '申', '酉', '戌', '亥'] as const
export type EarthlyBranch = (typeof EARTHLY_BRANCHES)[number]

export type ZiweiGridSlot = {
  branch: EarthlyBranch
  row: 1 | 2 | 3 | 4
  col: 1 | 2 | 3 | 4
}

/**
 * Authentic Chinese 4×4 十二宫方盘 outer ring in DOM reading order:
 *   Row 1: 巳(1,1)  午(1,2)  未(1,3)  申(1,4)
 *   Row 2: 辰(2,1)  [  Center 2×2  ]  酉(2,4)
 *   Row 3: 卯(3,1)  [  Center 2×2  ]  戌(3,4)
 *   Row 4: 寅(4,1)  丑(4,2)  子(4,3)  亥(4,4)
 */
export const ZIWEI_GRID_SLOTS: readonly ZiweiGridSlot[] = [
  { branch: '巳', row: 1, col: 1 },
  { branch: '午', row: 1, col: 2 },
  { branch: '未', row: 1, col: 3 },
  { branch: '申', row: 1, col: 4 },
  { branch: '辰', row: 2, col: 1 },
  { branch: '酉', row: 2, col: 4 },
  { branch: '卯', row: 3, col: 1 },
  { branch: '戌', row: 3, col: 4 },
  { branch: '寅', row: 4, col: 1 },
  { branch: '丑', row: 4, col: 2 },
  { branch: '子', row: 4, col: 3 },
  { branch: '亥', row: 4, col: 4 },
] as const

export type ZiweiPalace = ZiweiChartData['palaces'][number]

export type MappedZiweiSlot = {
  slot: ZiweiGridSlot
  palace: ZiweiPalace | null
}

/** Map chart palaces onto the fixed 12 outer slots so partial or unsorted arrays always sit on the right branch. */
export function mapPalacesToGrid(palaces: readonly ZiweiPalace[]): MappedZiweiSlot[] {
  const byBranch = new Map<string, ZiweiPalace>()
  for (const p of palaces) byBranch.set(p.branch, p)
  return ZIWEI_GRID_SLOTS.map((slot) => ({ slot, palace: byBranch.get(slot.branch) ?? null }))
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

/** Determine how `targetBranch` relates to the active palace's 三方四正 (`self` / `opposite` / `trine` / `null`). */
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

export function ziweiModeLabel(mode: string): string {
  if (mode === 'natal') return '本命盘'
  if (mode === 'month') return '流月盘'
  if (mode === 'year') return '流年盘'
  if (mode === 'zhanbu') return '紫占盘'
  return lensMethodName('ziwei', mode) || mode
}

export type SihuaSlug = 'lu' | 'quan' | 'ke' | 'ji'

export function sihuaSlug(val?: string | null): SihuaSlug | null {
  if (!val) return null
  const s = val.trim()
  if (s === '禄' || s === '化禄') return 'lu'
  if (s === '权' || s === '化权') return 'quan'
  if (s === '科' || s === '化科') return 'ke'
  if (s === '忌' || s === '化忌') return 'ji'
  return null
}

export function sihuaShortChar(val?: string | null): string {
  const slug = sihuaSlug(val)
  if (slug === 'lu') return '禄'
  if (slug === 'quan') return '权'
  if (slug === 'ke') return '科'
  if (slug === 'ji') return '忌'
  return val?.trim() ?? ''
}

// ── Liuyao / Hexagram Helpers ─────────────────────────────────────────────────────────────────────────────────

export type LiuyaoLine = LiuyaoChartData['lines'][number]

/** Sort hexagram lines top-to-bottom (position 6 → 1) for visual SVG drawing and table display. */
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

/** Bottom-to-top staggered delay in ms (pos 1 → 0ms, pos 6 → 450ms; +250ms stroke = 700ms total). */
export function castStaggerDelayMs(position: number): number {
  const clamped = Math.max(1, Math.min(6, Math.round(position)))
  return (clamped - 1) * 90
}

// ── CityPicker & Shichen (时辰) Helpers ───────────────────────────────────────────────────────────────────────

export type FallbackCityItem = CityItem & {
  pinyin?: string
  abbr?: string
}

export type ShichenOption = {
  id: string
  label: string
  branch: EarthlyBranch
  range: string
  midpoint: string
}

export const SHICHEN_OPTIONS: readonly ShichenOption[] = [
  { id: 'zi', label: '子时', branch: '子', range: '23:00–01:00', midpoint: '00:00' },
  { id: 'chou', label: '丑时', branch: '丑', range: '01:00–03:00', midpoint: '02:00' },
  { id: 'yin', label: '寅时', branch: '寅', range: '03:00–05:00', midpoint: '04:00' },
  { id: 'mao', label: '卯时', branch: '卯', range: '05:00–07:00', midpoint: '06:00' },
  { id: 'chen', label: '辰时', branch: '辰', range: '07:00–09:00', midpoint: '08:00' },
  { id: 'si', label: '巳时', branch: '巳', range: '09:00–11:00', midpoint: '10:00' },
  { id: 'wu', label: '午时', branch: '午', range: '11:00–13:00', midpoint: '12:00' },
  { id: 'wei', label: '未时', branch: '未', range: '13:00–15:00', midpoint: '14:00' },
  { id: 'shen', label: '申时', branch: '申', range: '15:00–17:00', midpoint: '16:00' },
  { id: 'you', label: '酉时', branch: '酉', range: '17:00–19:00', midpoint: '18:00' },
  { id: 'xu', label: '戌时', branch: '戌', range: '19:00–21:00', midpoint: '20:00' },
  { id: 'hai', label: '亥时', branch: '亥', range: '21:00–23:00', midpoint: '22:00' },
] as const

/** Instant offline/loading fallback list of 32 major Chinese & global cities matching hub/src/config/birth.ts. */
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
  limit = 12,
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
  limit = 12,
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

/** Map a 24h `HH:MM` time string to its traditional 时辰 option, or null if invalid. */
export function findShichenByTime(time?: string | null): ShichenOption | null {
  if (!time) return null
  const m = /^([01]\d|2[0-3]):([0-5]\d)$/.exec(time.trim())
  if (!m) return null
  const hour = Number(m[1])
  if (hour === 23 || hour === 0) return SHICHEN_OPTIONS[0]! // 子时
  const idx = Math.floor((hour + 1) / 2)
  return SHICHEN_OPTIONS[idx] ?? null
}

export function formatLongitude(lon: number): string {
  if (!Number.isFinite(lon)) return ''
  const dir = lon >= 0 ? 'E' : 'W'
  return `${Math.abs(lon).toFixed(2)}°${dir}`
}

export function formatTimezone(tz: number): string {
  if (!Number.isFinite(tz)) return 'UTC+8'
  const rounded = Math.trunc(tz)
  return rounded >= 0 ? `UTC+${rounded}` : `UTC${rounded}`
}
