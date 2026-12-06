// Pure TypeScript helpers for Chat-native lens workflows, FirstImpressionMirrorCard,
// ChatLensComposerCard, and safe manual coordinate parsing (Issue #271).
// Zero React/CSS imports so Node 24 tests exercise all parsing, formatting, and state rules directly.
import { Reading, type ChartData } from '../../../../../protocol/api/entities.ts'
import { castMethodName, lensMethodName, lensName } from '../../../../shared/src/w5/labels.ts'
import { FALLBACK_CITIES, SHICHEN_OPTIONS, findShichenByTime } from './helpers.ts'

// ── Slash Commands & Lens Tabs ────────────────────────────────────────────────────────────────────────────────

export type LensSlashCommand = 'gua' | 'zhanbu' | 'bazi' | 'ziwei' | 'mirror'
export type ChatLensTab = 'liuyao' | 'zhanbu' | 'bazi' | 'ziwei'
export type LiuyaoCastMethod = 'coins' | 'dayan' | 'time'
export type NatalLensMethod = 'natal' | 'month' | 'year'
export type RevisitPreset = '3d' | '7d' | '30d' | 'none'

export type LensSlashParse =
  | { matched: true; command: LensSlashCommand; question: string }
  | { matched: false }

const LENS_SLASH_RE = /^\/(gua|zhanbu|bazi|ziwei|mirror)(?:(?:\s+|[:：])([\s\S]*))?$/i

/**
 * Parse a chat composer message starting with `/gua`, `/zhanbu`, `/bazi`, `/ziwei`, or `/mirror`.
 * Enforces word-boundary so `/guang` or `/mirroring` never falsely triggers.
 */
export function parseLensSlashInput(raw: string): LensSlashParse {
  const trimmed = raw.trim()
  const match = LENS_SLASH_RE.exec(trimmed)
  if (!match) return { matched: false }
  const command = match[1]!.toLowerCase() as LensSlashCommand
  const question = (match[2] ?? '').trim()
  return { matched: true, command, question }
}

export function slashToLensTab(cmd: Exclude<LensSlashCommand, 'mirror'>): ChatLensTab {
  switch (cmd) {
    case 'gua':
      return 'liuyao'
    case 'zhanbu':
      return 'zhanbu'
    case 'bazi':
      return 'bazi'
    case 'ziwei':
      return 'ziwei'
  }
}

export interface ChatLensTabMeta {
  id: ChatLensTab
  lens: 'liuyao' | 'ziwei' | 'bazi'
  defaultMethod: string
  label: string
  slash: string
  subtitle: string
  needsBirth: boolean
}

export const CHAT_LENS_TABS: readonly ChatLensTabMeta[] = [
  {
    id: 'liuyao',
    lens: 'liuyao',
    defaultMethod: 'cast',
    label: '六爻起卦',
    slash: '/gua',
    subtitle: '针对一件具体事现场起卦，无需生辰',
    needsBirth: false,
  },
  {
    id: 'zhanbu',
    lens: 'ziwei',
    defaultMethod: 'zhanbu',
    label: '紫微占卜',
    slash: '/zhanbu',
    subtitle: '以起念时刻排紫占事盘，无需生辰',
    needsBirth: false,
  },
  {
    id: 'bazi',
    lens: 'bazi',
    defaultMethod: 'natal',
    label: '八字排盘',
    slash: '/bazi',
    subtitle: '四柱干支、五行结构与流月流年节律',
    needsBirth: true,
  },
  {
    id: 'ziwei',
    lens: 'ziwei',
    defaultMethod: 'natal',
    label: '紫微斗数',
    slash: '/ziwei',
    subtitle: '十二宫星曜、三方四正与大限流月',
    needsBirth: true,
  },
] as const

export const LIUYAO_CAST_METHOD_OPTIONS: readonly { id: LiuyaoCastMethod; label: string; hint: string }[] = [
  { id: 'coins', label: '三钱法', hint: '常见铜钱摇卦，节奏明快' },
  { id: 'dayan', label: '大衍筮法', hint: '古法蓍草概率分布' },
  { id: 'time', label: '时间起卦', hint: '以当下起念时刻成卦' },
] as const

export const NATAL_METHOD_OPTIONS: readonly { id: NatalLensMethod; label: string }[] = [
  { id: 'natal', label: '本命' },
  { id: 'month', label: '流月' },
  { id: 'year', label: '流年' },
] as const

export const REVISIT_PRESET_OPTIONS: readonly { id: RevisitPreset; label: string; days: number }[] = [
  { id: '3d', label: '3天后', days: 3 },
  { id: '7d', label: '1周后', days: 7 },
  { id: '30d', label: '1个月后', days: 30 },
  { id: 'none', label: '不设', days: 0 },
] as const

/** Compute a local `YYYY-MM-DD` revisit anchor date from a preset, or undefined when `'none'`. */
export function computeRevisitDate(preset: RevisitPreset, now: Date = new Date()): string | undefined {
  const opt = REVISIT_PRESET_OPTIONS.find((o) => o.id === preset)
  if (!opt || opt.days <= 0) return undefined
  const target = new Date(now.getFullYear(), now.getMonth(), now.getDate() + opt.days)
  const y = target.getFullYear()
  const m = String(target.getMonth() + 1).padStart(2, '0')
  const d = String(target.getDate()).padStart(2, '0')
  return `${y}-${m}-${d}`
}

// ── Duplicate-Matter Cast (渎则不告) Detection ────────────────────────────────────────────────────────────────

const DUPLICATE_CAST_RE = /渎则不告|已经看过一次|已经有了|changed_because|重复起卦|duplicate/i

export function isDuplicateCastError(error?: string | null, status?: number): boolean {
  if (error && DUPLICATE_CAST_RE.test(error)) return true
  if (status === 409 && error && /已|卦|看|变/.test(error)) return true
  return false
}

// ── SessionStorage Dismiss Persistence for FirstImpressionMirrorCard ──────────────────────────────────────────

export const MIRROR_DISMISS_STORAGE_KEY = 'ut:first-impression-mirror-dismissed:v1'

export function readMirrorDismissed(storage?: Pick<Storage, 'getItem'> | null): boolean {
  try {
    const store = storage === undefined ? (typeof sessionStorage !== 'undefined' ? sessionStorage : null) : storage
    return store?.getItem(MIRROR_DISMISS_STORAGE_KEY) === '1'
  } catch {
    return false
  }
}

export function writeMirrorDismissed(
  dismissed: boolean,
  storage?: Pick<Storage, 'setItem' | 'removeItem'> | null,
): void {
  try {
    const store = storage === undefined ? (typeof sessionStorage !== 'undefined' ? sessionStorage : null) : storage
    if (!store) return
    if (dismissed) store.setItem(MIRROR_DISMISS_STORAGE_KEY, '1')
    else store.removeItem(MIRROR_DISMISS_STORAGE_KEY)
  } catch {
    // Ignore storage quota or sandbox restrictions
  }
}

// ── Safe Manual Coordinate Parsers (CityPicker verifier polish) ───────────────────────────────────────────────

/**
 * Parse manual timezone offset input without letting empty/whitespace strings coerce to `0` (UTC+0).
 * Returns `fallback` when empty or non-numeric, clamped to [-12, 14].
 */
export function parseManualTimezone(raw: string, fallback = 8): number {
  const trimmed = raw.trim()
  if (!trimmed) return Math.max(-12, Math.min(14, Math.trunc(fallback)))
  const parsed = Number(trimmed)
  if (!Number.isFinite(parsed)) return Math.max(-12, Math.min(14, Math.trunc(fallback)))
  return Math.max(-12, Math.min(14, Math.trunc(parsed)))
}

/**
 * Parse manual longitude input without letting empty/whitespace strings coerce to `0`.
 * Returns `null` when empty, non-numeric, or outside [-180, 180].
 */
export function parseManualLongitude(raw: string): number | null {
  const trimmed = raw.trim()
  if (!trimmed) return null
  const parsed = Number(trimmed)
  if (!Number.isFinite(parsed) || parsed < -180 || parsed > 180) return null
  return parsed
}

// ── Inline Birth Form Draft Helpers ───────────────────────────────────────────────────────────────────────────

export interface InlineBirthDraft {
  calendar: 'solar' | 'lunar'
  leap_month: boolean
  date: string
  time: string
  shichen: string
  gender: 'female' | 'male'
  place: string
  longitude: number | undefined
  timezone: number
}

const isRecord = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v)

export function extractBirthDraft(profileValues: unknown): InlineBirthDraft {
  const root = isRecord(profileValues) ? profileValues : {}
  const b = isRecord(root.birth) ? root.birth : {}
  const calendar = b.calendar === 'lunar' ? 'lunar' : 'solar'
  const date = typeof b.date === 'string' ? b.date : ''
  const time = typeof b.time === 'string' ? b.time : ''
  const shichen = typeof b.shichen === 'string'
    ? b.shichen
    : (findShichenByTime(time)?.id ?? '')
  const gender = b.gender === 'male' ? 'male' : 'female'
  const place = typeof b.place === 'string' ? b.place : ''
  const matchedCity = place ? FALLBACK_CITIES.find((c) => c.name === place) : undefined
  const longitude =
    typeof b.longitude === 'number' && Number.isFinite(b.longitude)
      ? b.longitude
      : matchedCity?.lon
  const timezone =
    typeof b.timezone === 'number' && Number.isFinite(b.timezone)
      ? Math.trunc(b.timezone)
      : (matchedCity?.tz ?? 8)

  return {
    calendar,
    leap_month: calendar === 'lunar' && b.leap_month === true,
    date,
    time,
    shichen,
    gender,
    place,
    longitude,
    timezone,
  }
}

export function validateInlineBirthDraft(draft: InlineBirthDraft): string | null {
  const dateStr = draft.date.trim()
  if (!/^\d{4}-\d{2}-\d{2}$/.test(dateStr)) {
    return '请填写出生日期（格式如 1995-05-09）'
  }
  const timeStr = draft.time.trim()
  const shichenOpt = draft.shichen ? SHICHEN_OPTIONS.find((s) => s.id === draft.shichen) : undefined
  if (timeStr) {
    if (!/^([01]\d|2[0-3]):[0-5]\d$/.test(timeStr)) {
      return '出生时间请按 24 小时制填写（如 09:40），或直接点选下方时辰'
    }
  } else if (!shichenOpt) {
    return '请填写出生时间，或展开下方按十二时辰选择'
  }
  const matchedCity = draft.place.trim() ? FALLBACK_CITIES.find((c) => c.name === draft.place.trim()) : undefined
  const effectiveLon = draft.longitude ?? matchedCity?.lon
  if (typeof effectiveLon !== 'number' || !Number.isFinite(effectiveLon) || Math.abs(effectiveLon) > 180) {
    return '请先选择出生城市（自动换算真太阳时经度），或在高级选项填入经度'
  }
  return null
}

/**
 * Merge edited birth draft back into existing `/api/v1/self/profile` values,
 * preserving all other sections (`lenses`, etc.) cleanly.
 */
export function mergeBirthIntoProfileValues(
  currentValues: unknown,
  draft: InlineBirthDraft,
): Record<string, unknown> {
  const base: Record<string, unknown> = isRecord(currentValues) ? { ...currentValues } : {}
  const prevBirth: Record<string, unknown> = isRecord(base.birth) ? { ...base.birth } : {}
  const shichenOpt = draft.shichen ? SHICHEN_OPTIONS.find((s) => s.id === draft.shichen) : undefined
  const time = draft.time.trim() || shichenOpt?.midpoint || ''
  const place = draft.place.trim()
  const matchedCity = place ? FALLBACK_CITIES.find((c) => c.name === place) : undefined
  const longitude = draft.longitude ?? matchedCity?.lon
  const timezone = Number.isFinite(draft.timezone) ? Math.trunc(draft.timezone) : (matchedCity?.tz ?? 8)

  const nextBirth: Record<string, unknown> = {
    ...prevBirth,
    calendar: draft.calendar,
    date: draft.date.trim(),
    time,
    gender: draft.gender,
    ...(place ? { place } : {}),
    ...(typeof longitude === 'number' && Number.isFinite(longitude) ? { longitude } : {}),
    timezone,
    ...(draft.shichen ? { shichen: draft.shichen } : {}),
  }

  if (draft.calendar === 'lunar' && draft.leap_month) {
    nextBirth.leap_month = true
  } else {
    delete nextBirth.leap_month
  }

  return {
    ...base,
    birth: nextBirth,
  }
}

function hasMeaningfulBirthValue(v: unknown): boolean {
  if (v === undefined || v === null) return false
  if (typeof v === 'string') return v.trim().length > 0
  if (typeof v === 'number') return Number.isFinite(v)
  if (typeof v === 'boolean') return v === true
  return true
}

/**
 * Normalize `/api/v1/self/profile` values before calling `w5.saveProfile`.
 * When saving a brand-new `self.yaml` (no prior `birth` block) where the user filled
 * date/time/city without clicking the already-selected calendar ("公历") or gender ("女")
 * segmented controls, ensure `birth.calendar` and `birth.gender` are filled from
 * `extractBirthDraft` so Hub validation does not reject with 422 "排盘需要性别".
 * Leaves lenses-only or empty `birth` saves untouched.
 */
export function normalizeProfileValuesForSave(values: unknown): unknown {
  if (!isRecord(values) || !isRecord(values.birth)) return values
  const rawBirth = values.birth
  if (!Object.values(rawBirth).some(hasMeaningfulBirthValue)) return values

  const draft = extractBirthDraft(values)
  const nextBirth: Record<string, unknown> = { ...rawBirth }
  if (nextBirth.calendar !== 'solar' && nextBirth.calendar !== 'lunar') {
    nextBirth.calendar = draft.calendar
  }
  if (nextBirth.gender !== 'female' && nextBirth.gender !== 'male') {
    nextBirth.gender = draft.gender
  }
  if (nextBirth.calendar !== 'lunar') {
    delete nextBirth.leap_month
  }
  return {
    ...values,
    birth: nextBirth,
  }
}

// ── Reading & Chart Summary Helpers ───────────────────────────────────────────────────────────────────────────

export function extractReadingFromBody(body: unknown): { reading: Reading | null; seq?: number } {
  if (!isRecord(body)) return { reading: null }
  const seq = typeof body.seq === 'number' && Number.isFinite(body.seq) ? body.seq : undefined
  const parsed = Reading.safeParse(body.reading)
  return { reading: parsed.success ? parsed.data : null, seq }
}

/** Produce a concise single-line chart headline for chat handoff & crosscheck headers. */
export function summarizeChartHeadline(chart: ChartData | null | undefined): string {
  if (!chart) return ''
  switch (chart.kind) {
    case 'liuyao': {
      const trans = chart.transformed ? ` 之 ${chart.transformed.name}` : ''
      const method = castMethodName(chart.castMethod)
      return `${chart.primary.name}${trans}${method ? `（${method}）` : ''}`
    }
    case 'bazi': {
      const pillars = chart.pillars.map((p) => `${p.stem}${p.branch}`).join(' ')
      return `日主${chart.dayMaster.stem}${chart.dayMaster.element}（${chart.dayMaster.strength}）· ${pillars}`
    }
    case 'ziwei': {
      const ming = chart.palaces.find((p) => p.isMing || p.branch === chart.mingBranch)
      const stars = ming?.majorStars.map((s) => s.name).join('、') || '空宫'
      return `${chart.bureau} · 命宫${stars}（${chart.mingBranch}）`
    }
  }
}

/** Build a calm plain-text lens summary for the left pane of inline Crosscheck split view. */
export function buildLensSummary(reading: Reading | null | undefined, chart: ChartData | null | undefined): string {
  const parts: string[] = []
  const headline = summarizeChartHeadline(chart ?? reading?.chart_data)
  if (headline) parts.push(`盘面：${headline}`)
  if (reading?.notice && reading.notice.length > 0) {
    parts.push(`留意点：${reading.notice.slice(0, 3).join('；')}`)
  }
  const body = reading?.reading?.trim()
  if (body) {
    const firstPara = body
      .split(/\n{2,}/)
      .map((p) => p.trim())
      .find((p) => p.length > 0)
    if (firstPara) {
      const trimmed = firstPara.length > 180 ? `${firstPara.slice(0, 179)}…` : firstPara
      parts.push(trimmed)
    }
  } else if (chart?.kind === 'liuyao' && chart.primary.plainSummary) {
    parts.push(chart.primary.plainSummary)
  }
  return parts.join('\n')
}

/** Build a calm, structured prompt for "发到对话里继续聊" so the user can discuss a reading in chat. */
export function formatReadingChatPrompt(opts: {
  reading?: Reading | null
  chart?: ChartData | null
  lens: string
  method: string
  question?: string
  factsSummary?: string
}): string {
  const lLabel = opts.reading?.lens_name?.trim() || lensName(opts.lens) || opts.lens
  const mLabel = opts.reading?.method_label?.trim() || lensMethodName(opts.lens, opts.method) || opts.method
  const headline = summarizeChartHeadline(opts.chart ?? opts.reading?.chart_data)
  const q = (opts.question ?? opts.reading?.question ?? '').trim()
  const refTag = opts.reading?.id ? `（解读 #${opts.reading.id}）` : ''
  const lines: string[] = [
    `刚用「${lLabel}${mLabel ? ` · ${mLabel}` : ''}」看了一下${refTag}，想结合现实情况和你接着聊聊。`,
  ]
  if (q) lines.push(`问题：${q}`)
  if (headline) lines.push(`盘面：${headline}`)
  if (opts.reading?.notice && opts.reading.notice.length > 0) {
    lines.push(`镜头提醒：${opts.reading.notice.slice(0, 2).join('；')}`)
  }
  if (opts.factsSummary?.trim()) {
    lines.push(`目前确认的客观事实：${opts.factsSummary.trim()}`)
  }
  lines.push('请结合我手头的现实条件，帮我拆一下接下来最稳妥的 1–2 个动作。')
  return lines.join('\n')
}
