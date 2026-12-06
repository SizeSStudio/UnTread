// Pure, zero-dependency HTML5 Canvas 2D high-DPI (2x retina) Porcelain-Slate share-card renderer
// with strict PII stripping and Electron CSP-safe blob: PNG export (Issue #283).
// Zero React/CSS imports so Node 24 tests can exercise sanitization, layout, and Canvas drawing directly.
import type {
  BaziChartData,
  ChartData,
  LiuyaoChartData,
  ZiweiChartData,
} from '../../../../../protocol/api/entities.ts'
import {
  elementSlug,
  formatCastMethod,
  formatFrozenSeal,
  formatVoidLabel,
  mapPalacesToGrid,
  movingMarker,
  normalizeElementBars,
  resolveLineYang,
  resolveTransformedYang,
  sihuaShortChar,
  sortLinesTopToBottom,
  ziweiModeLabel,
  type ElementSlug,
  type NormalizedElementBar,
  type SihuaSlug,
} from './helpers.ts'

// ── Public Types ──────────────────────────────────────────────────────────────────────────────────────────────

export type ShareCardTheme = 'light' | 'dark'

export type ShareCardMirrorHypothesis = {
  title: string
  body: string
}

export type ShareCardInput = {
  chart?: ChartData | null
  title?: string | null
  question?: string | null
  notices?: readonly string[] | null
  frozenHash?: string | null
  revisitNote?: string | null
  /** Alias accepted for callers passing revisitSummary instead of revisitNote. */
  revisitSummary?: string | null
  mirrorHypotheses?: readonly ShareCardMirrorHypothesis[] | null
  /** Accepted defensively so callers passing raw objects still have personal identity stripped. */
  ownerName?: string | null
}

export type SanitizeShareOptions = {
  /** Strictly OFF by default — explicit user opt-in required to include question text. */
  includeQuestion?: boolean
  /** Defaults to true when revisitNote exists; set false to omit revisit comparison block. */
  includeRevisit?: boolean
  /** Defaults to true; set false to omit calm highlight excerpts. */
  includeHighlights?: boolean
}

export type SanitizedBaziPillar = {
  key: string
  label: string
  stem: string
  branch: string
  stemElement: string
  branchElement: string
  tenGod: string
  nayin: string
  lifeStage: string
}

export type SanitizedBaziChart = {
  kind: 'bazi'
  dayMaster: {
    stem: string
    element: string
    polarity: string
    strength: string
    favorable: string[]
  }
  pillars: SanitizedBaziPillar[]
  elements: NormalizedElementBar[]
  voidLabel: string
}

export type SanitizedZiweiStar = {
  name: string
  brightness?: string
  sihua?: string
}

export type SanitizedZiweiPalace = {
  branch: string
  stem: string
  name: string
  isMing: boolean
  isShen: boolean
  majorStars: SanitizedZiweiStar[]
}

export type SanitizedZiweiGridCell = {
  row: 1 | 2 | 3 | 4
  col: 1 | 2 | 3 | 4
  branch: string
  palace: SanitizedZiweiPalace | null
}

export type SanitizedZiweiChart = {
  kind: 'ziwei'
  modeLabel: string
  bureau: string
  mingBranch: string
  shenBranch: string
  mingMaster: string
  shenMaster: string
  yearStem: string
  sihua: {
    lu: string
    quan: string
    ke: string
    ji: string
  }
  mingPalace: SanitizedZiweiPalace | null
  shenPalace: SanitizedZiweiPalace | null
  grid: SanitizedZiweiGridCell[]
}

export type SanitizedLiuyaoLine = {
  position: number
  label: string
  isYang: boolean
  transformedYang: boolean
  moving: boolean
  marker: '○' | '×' | null
  isShi: boolean
  isYing: boolean
}

export type SanitizedLiuyaoChart = {
  kind: 'liuyao'
  castMethodLabel: string
  primary: {
    name: string
    shortName: string
    number: number
    palace: string
    palaceElement: string
    upperTrigram: string
    lowerTrigram: string
    guaCi: string
    xiangCi: string
    plainSummary: string
  }
  transformed: {
    name: string
    shortName: string
    number: number
    upperTrigram: string
    lowerTrigram: string
    guaCi: string
    plainSummary: string
  } | null
  nuclear: {
    name: string
    shortName: string
    number: number
  } | null
  lines: SanitizedLiuyaoLine[]
  movingCount: number
  ruleHint: string
}

export type SanitizedSharePayload = {
  readonly __sanitized: true
  kind: 'bazi' | 'ziwei' | 'liuyao' | 'lens'
  eyebrow: string
  title: string
  chart: SanitizedBaziChart | SanitizedZiweiChart | SanitizedLiuyaoChart | null
  question: string | null
  notices: string[]
  mirrorHypotheses: ShareCardMirrorHypothesis[]
  frozenHashShort: string | null
  frozenSeal: string | null
  frozenExcerpt: string | null
  revisitNote: string | null
}

export type RenderShareCardOptions = SanitizeShareOptions & {
  theme?: ShareCardTheme
  /** Retina scale multiplier (default 2). */
  scale?: number
  /** Logical CSS width in px (default 640). */
  width?: number
}

export type RenderShareCardResult = {
  logicalWidth: number
  logicalHeight: number
  pixelWidth: number
  pixelHeight: number
  scale: number
  theme: ShareCardTheme
  payload: SanitizedSharePayload
}

export type ElementTone = {
  ink: string
  bg: string
  border: string
  bar: string
}

export type ShareCardPalette = {
  paper: string
  surface: string
  subtle: string
  elevated: string
  border: string
  borderStrong: string
  ink: string
  inkSecondary: string
  inkMuted: string
  accent: string
  accentSoft: string
  accentBorder: string
  accentInk: string
  hexInk: string
  moving: string
  movingBg: string
  revisitAccent: string
  revisitBg: string
  revisitBorder: string
  brandMuted: string
  elements: Record<ElementSlug, ElementTone>
  sihua: Record<SihuaSlug, ElementTone>
}

// ── Porcelain-Slate (素瓷靛水) & Cold Mountain Silver Ink (寒山银墨) Palettes ─────────────────────────────────

const LIGHT_ELEMENTS: Record<ElementSlug, ElementTone> = {
  wood: { ink: '#2A6650', bg: 'rgba(42, 102, 80, 0.085)', border: 'rgba(42, 102, 80, 0.24)', bar: '#3B7D65' },
  fire: { ink: '#9A4334', bg: 'rgba(154, 67, 52, 0.085)', border: 'rgba(154, 67, 52, 0.24)', bar: '#B05646' },
  earth: { ink: '#875F27', bg: 'rgba(135, 95, 39, 0.09)', border: 'rgba(135, 95, 39, 0.24)', bar: '#A47738' },
  metal: { ink: '#4C5B6A', bg: 'rgba(76, 91, 106, 0.085)', border: 'rgba(76, 91, 106, 0.24)', bar: '#6C7D8E' },
  water: { ink: '#1B4B6B', bg: 'rgba(27, 75, 107, 0.085)', border: 'rgba(27, 75, 107, 0.24)', bar: '#2A6085' },
  neutral: { ink: '#4A5568', bg: '#F0F3F6', border: 'rgba(24, 26, 32, 0.12)', bar: '#718096' },
}

const DARK_ELEMENTS: Record<ElementSlug, ElementTone> = {
  wood: { ink: '#70BA9C', bg: 'rgba(112, 186, 156, 0.14)', border: 'rgba(112, 186, 156, 0.30)', bar: '#5CA88A' },
  fire: { ink: '#E08D7D', bg: 'rgba(224, 141, 125, 0.14)', border: 'rgba(224, 141, 125, 0.30)', bar: '#CF7E6F' },
  earth: { ink: '#D8AF70', bg: 'rgba(216, 175, 112, 0.14)', border: 'rgba(216, 175, 112, 0.30)', bar: '#C49C5F' },
  metal: { ink: '#B6C4D2', bg: 'rgba(182, 196, 210, 0.14)', border: 'rgba(182, 196, 210, 0.28)', bar: '#98A8B8' },
  water: { ink: '#6CB2E0', bg: 'rgba(108, 178, 224, 0.15)', border: 'rgba(108, 178, 224, 0.30)', bar: '#5AA0CE' },
  neutral: { ink: '#A4B0C0', bg: '#1E242E', border: 'rgba(232, 236, 242, 0.14)', bar: '#788596' },
}

export const SHARE_CARD_PALETTES: Record<ShareCardTheme, ShareCardPalette> = {
  light: {
    paper: '#F8F9FA',
    surface: '#FFFFFF',
    subtle: '#F2F4F7',
    elevated: '#FAFBFD',
    border: 'rgba(24, 26, 32, 0.10)',
    borderStrong: 'rgba(24, 26, 32, 0.17)',
    ink: '#181A20',
    inkSecondary: '#4A5568',
    inkMuted: '#718096',
    accent: '#3B4D7A',
    accentSoft: 'rgba(59, 77, 122, 0.085)',
    accentBorder: 'rgba(59, 77, 122, 0.25)',
    accentInk: '#F8FAFC',
    hexInk: '#1A2433',
    moving: '#A64A32',
    movingBg: 'rgba(166, 74, 50, 0.08)',
    revisitAccent: '#2A6650',
    revisitBg: 'rgba(42, 102, 80, 0.065)',
    revisitBorder: 'rgba(42, 102, 80, 0.22)',
    brandMuted: '#8E9AA4',
    elements: LIGHT_ELEMENTS,
    sihua: {
      lu: LIGHT_ELEMENTS.wood,
      quan: LIGHT_ELEMENTS.earth,
      ke: LIGHT_ELEMENTS.water,
      ji: LIGHT_ELEMENTS.fire,
    },
  },
  dark: {
    paper: '#13161C',
    surface: '#181D25',
    subtle: '#1F2631',
    elevated: '#1B212B',
    border: 'rgba(232, 236, 242, 0.10)',
    borderStrong: 'rgba(232, 236, 242, 0.18)',
    ink: '#E8ECF2',
    inkSecondary: '#A8B3C2',
    inkMuted: '#7C899A',
    accent: '#7E97CC',
    accentSoft: 'rgba(126, 151, 204, 0.14)',
    accentBorder: 'rgba(126, 151, 204, 0.30)',
    accentInk: '#0E1218',
    hexInk: '#E3E9F0',
    moving: '#E2927A',
    movingBg: 'rgba(226, 146, 122, 0.13)',
    revisitAccent: '#70BA9C',
    revisitBg: 'rgba(112, 186, 156, 0.10)',
    revisitBorder: 'rgba(112, 186, 156, 0.26)',
    brandMuted: '#566475',
    elements: DARK_ELEMENTS,
    sihua: {
      lu: DARK_ELEMENTS.wood,
      quan: DARK_ELEMENTS.earth,
      ke: DARK_ELEMENTS.water,
      ji: DARK_ELEMENTS.fire,
    },
  },
}

// System serif/sans/mono font stacks only — zero remote font requests.
const SERIF_FONT =
  '"Songti SC", "STSong", "Noto Serif CJK SC", "Source Han Serif SC", Georgia, "Times New Roman", serif'
const SANS_FONT =
  '-apple-system, BlinkMacSystemFont, "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei", "Noto Sans SC", sans-serif'
const MONO_FONT =
  'ui-monospace, SFMono-Regular, "SF Mono", Menlo, Consolas, monospace'

const fontSerif = (size: number, weight: 400 | 500 | 600 | 700 = 600) =>
  `${weight} ${size}px ${SERIF_FONT}`
const fontSans = (size: number, weight: 400 | 500 | 600 = 400) =>
  `${weight} ${size}px ${SANS_FONT}`
const fontMono = (size: number, weight: 400 | 500 | 600 = 500) =>
  `${weight} ${size}px ${MONO_FONT}`

// ── Strict Privacy Stripping (sanitizeSharePayload) ───────────────────────────────────────────────────────────

function cleanStr(val: string | null | undefined, maxLen = 280): string {
  if (!val) return ''
  const collapsed = val.replace(/\r\n?/g, '\n').replace(/[ \t]+/g, ' ').trim()
  if (collapsed.length <= maxLen) return collapsed
  return `${collapsed.slice(0, Math.max(0, maxLen - 1)).trimEnd()}…`
}

function collectSensitiveTokens(input: ShareCardInput): string[] {
  const tokens: string[] = []
  const push = (val: string | null | undefined, minLen = 2) => {
    const clean = val?.trim()
    if (clean && clean.length >= minLen && !tokens.includes(clean)) {
      tokens.push(clean)
    }
  }
  push(input.ownerName, 2)
  const chart = input.chart
  if (chart) {
    if (chart.kind === 'bazi') {
      push(chart.trueSolarTime, 4)
      push(chart.solarDate, 4)
      push(chart.lunarLabel, 3)
      push(chart.place, 2)
    } else if (chart.kind === 'ziwei') {
      push(chart.trueSolarTime, 4)
      push(chart.solarDate, 4)
      push(chart.lunarLabel, 3)
      push(chart.place, 2)
    } else if (chart.kind === 'liuyao') {
      push(chart.castTime, 4)
    }
  }
  // Longer tokens first so full datetime strings are scrubbed before date substrings.
  tokens.sort((a, b) => b.length - a.length)
  return tokens
}

function scrubSensitiveText(text: string, sensitiveTokens: readonly string[]): string {
  if (!text) return ''
  let out = text
  for (const token of sensitiveTokens) {
    if (out.includes(token)) {
      out = out.split(token).join('')
    }
  }
  return out
    .replace(/\s*[·•|/]\s*(?=[·•|/]|$)/g, '')
    .replace(/^\s*[·•|/]\s*/, '')
    .replace(/[ \t]{2,}/g, ' ')
    .trim()
}

function sanitizeBaziChart(chart: BaziChartData): SanitizedBaziChart {
  // Strictly whitelist structural Four Pillars, Day Master, and Five Elements only.
  // Never copies solarDate, trueSolarTime, lunarLabel, place, gender, calendar, dayunStartAge, dayun/startYear, liunian, liuyue.
  return {
    kind: 'bazi',
    dayMaster: {
      stem: cleanStr(chart.dayMaster.stem, 4),
      element: cleanStr(chart.dayMaster.element, 4),
      polarity: cleanStr(chart.dayMaster.polarity, 4),
      strength: cleanStr(chart.dayMaster.strength, 16),
      favorable: chart.dayMaster.favorable
        .map((v) => cleanStr(v, 8))
        .filter(Boolean)
        .slice(0, 5),
    },
    pillars: chart.pillars.slice(0, 4).map((p) => ({
      key: p.key,
      label: cleanStr(p.label, 8),
      stem: cleanStr(p.stem, 4),
      branch: cleanStr(p.branch, 4),
      stemElement: cleanStr(p.stemElement, 4),
      branchElement: cleanStr(p.branchElement, 4),
      tenGod: cleanStr(p.tenGod, 8),
      nayin: cleanStr(p.nayin, 12),
      lifeStage: cleanStr(p.lifeStage, 8),
    })),
    elements: normalizeElementBars(chart.elements),
    voidLabel: formatVoidLabel(chart.voidBranches),
  }
}

function sanitizeZiweiPalace(
  palace: ZiweiChartData['palaces'][number] | null,
  mingBranch: string,
  shenBranch: string,
): SanitizedZiweiPalace | null {
  if (!palace) return null
  // Explicitly excludes daxian (age ranges) and auxStars clutter.
  return {
    branch: cleanStr(palace.branch, 4),
    stem: cleanStr(palace.stem, 4),
    name: cleanStr(palace.name, 10),
    isMing: Boolean(palace.isMing || palace.branch === mingBranch),
    isShen: Boolean(palace.isShen || palace.branch === shenBranch),
    majorStars: palace.majorStars.slice(0, 4).map((s) => ({
      name: cleanStr(s.name, 8),
      ...(s.brightness ? { brightness: cleanStr(s.brightness, 4) } : {}),
      ...(s.sihua ? { sihua: sihuaShortChar(s.sihua) } : {}),
    })),
  }
}

function sanitizeZiweiChart(chart: ZiweiChartData): SanitizedZiweiChart {
  // Strictly whitelist structural Bureau, Ming/Shen palaces, Year-Stem Sihua, and compact 12-palace grid.
  // Never copies solarDate, trueSolarTime, lunarLabel, place, gender, daxian, or focus year/month.
  const mapped = mapPalacesToGrid(chart.palaces)
  const grid: SanitizedZiweiGridCell[] = mapped.map(({ slot, palace }) => ({
    row: slot.row,
    col: slot.col,
    branch: slot.branch,
    palace: sanitizeZiweiPalace(palace, chart.mingBranch, chart.shenBranch),
  }))

  const mingPalace =
    grid.find((c) => c.palace?.isMing)?.palace ??
    grid.find((c) => c.branch === chart.mingBranch)?.palace ??
    null
  const shenPalace =
    grid.find((c) => c.palace?.isShen)?.palace ??
    grid.find((c) => c.branch === chart.shenBranch)?.palace ??
    null

  return {
    kind: 'ziwei',
    modeLabel: cleanStr(ziweiModeLabel(chart.mode), 12),
    bureau: cleanStr(chart.bureau, 12),
    mingBranch: cleanStr(chart.mingBranch, 4),
    shenBranch: cleanStr(chart.shenBranch, 4),
    mingMaster: cleanStr(chart.mingMaster, 8),
    shenMaster: cleanStr(chart.shenMaster, 8),
    yearStem: cleanStr(chart.yearStem, 4),
    sihua: {
      lu: cleanStr(chart.sihua.lu, 8),
      quan: cleanStr(chart.sihua.quan, 8),
      ke: cleanStr(chart.sihua.ke, 8),
      ji: cleanStr(chart.sihua.ji, 8),
    },
    mingPalace,
    shenPalace,
    grid,
  }
}

function sanitizeLiuyaoChart(chart: LiuyaoChartData): SanitizedLiuyaoChart {
  // Strictly whitelist 6-line hexagram geometry, primary/transformed/nuclear names, classical 卦辞 & ruleHint.
  // Never copies castTime, ganzhi timestamp, or chart.question (question is handled separately via explicit opt-in).
  const ordered = sortLinesTopToBottom(chart.lines)
  const lines: SanitizedLiuyaoLine[] = ordered.map((line) => ({
    position: line.position,
    label: cleanStr(line.label, 8),
    isYang: resolveLineYang(line),
    transformedYang: resolveTransformedYang(line),
    moving: Boolean(line.moving),
    marker: movingMarker(line),
    isShi: Boolean(line.isShi),
    isYing: Boolean(line.isYing),
  }))

  return {
    kind: 'liuyao',
    castMethodLabel: cleanStr(formatCastMethod(chart.castMethod), 16),
    primary: {
      name: cleanStr(chart.primary.name, 20),
      shortName: cleanStr(chart.primary.shortName, 12),
      number: chart.primary.number,
      palace: cleanStr(chart.primary.palace, 12),
      palaceElement: cleanStr(chart.primary.palaceElement, 4),
      upperTrigram: cleanStr(chart.primary.upperTrigram, 6),
      lowerTrigram: cleanStr(chart.primary.lowerTrigram, 6),
      guaCi: cleanStr(chart.primary.guaCi, 160),
      xiangCi: cleanStr(chart.primary.xiangCi, 160),
      plainSummary: cleanStr(chart.primary.plainSummary, 180),
    },
    transformed: chart.transformed
      ? {
          name: cleanStr(chart.transformed.name, 20),
          shortName: cleanStr(chart.transformed.shortName, 12),
          number: chart.transformed.number,
          upperTrigram: cleanStr(chart.transformed.upperTrigram, 6),
          lowerTrigram: cleanStr(chart.transformed.lowerTrigram, 6),
          guaCi: cleanStr(chart.transformed.guaCi, 140),
          plainSummary: cleanStr(chart.transformed.plainSummary, 160),
        }
      : null,
    nuclear: chart.nuclear
      ? {
          name: cleanStr(chart.nuclear.name, 20),
          shortName: cleanStr(chart.nuclear.shortName, 12),
          number: chart.nuclear.number,
        }
      : null,
    lines,
    movingCount: lines.filter((l) => l.moving).length,
    ruleHint: cleanStr(chart.ruleHint, 180),
  }
}

function defaultCardTitle(chart: SanitizedSharePayload['chart']): string {
  if (!chart) return '素瓷观照 · 留存卡'
  if (chart.kind === 'bazi') return '四柱八字 · 结构图谱'
  if (chart.kind === 'ziwei') return `紫微十二宫 · ${chart.modeLabel || '星曜简图'}`
  return chart.transformed
    ? `${chart.primary.name} 之 ${chart.transformed.name}`
    : chart.primary.name
}

function cardEyebrow(kind: SanitizedSharePayload['kind']): string {
  if (kind === 'bazi') return 'UNTREAD · 八字结构'
  if (kind === 'ziwei') return 'UNTREAD · 紫微简盘'
  if (kind === 'liuyao') return 'UNTREAD · 周易六爻'
  return 'UNTREAD · 观照留存'
}

function isSanitizedPayload(val: ShareCardInput | SanitizedSharePayload): val is SanitizedSharePayload {
  return Boolean(val && typeof val === 'object' && '__sanitized' in val && val.__sanitized === true)
}

/**
 * Pure privacy sanitizer: strips all birth dates, true solar time, lunar dates, cities, gender,
 * DaYun startAge/startYear, DaXian age ranges, Liuyao castTime/ganzhi, and personal identity.
 * Question text is strictly excluded unless `opts.includeQuestion === true`.
 */
export function sanitizeSharePayload(
  input: ShareCardInput,
  opts: SanitizeShareOptions = {},
): SanitizedSharePayload {
  const includeQuestion = opts.includeQuestion === true
  const includeRevisit = opts.includeRevisit !== false
  const includeHighlights = opts.includeHighlights !== false

  const sensitiveTokens = collectSensitiveTokens(input)

  let sanitizedChart: SanitizedSharePayload['chart'] = null
  if (input.chart) {
    if (input.chart.kind === 'bazi') sanitizedChart = sanitizeBaziChart(input.chart)
    else if (input.chart.kind === 'ziwei') sanitizedChart = sanitizeZiweiChart(input.chart)
    else if (input.chart.kind === 'liuyao') sanitizedChart = sanitizeLiuyaoChart(input.chart)
  }

  const kind: SanitizedSharePayload['kind'] = sanitizedChart?.kind ?? 'lens'
  const rawTitle = scrubSensitiveText(cleanStr(input.title, 72), sensitiveTokens)
  const title = rawTitle || defaultCardTitle(sanitizedChart)

  // Question is OFF by default — even liuyao chart.question is stripped unless explicitly opted in.
  const rawQuestionSource =
    input.question ?? (input.chart?.kind === 'liuyao' ? input.chart.question : null)
  const question = includeQuestion
    ? scrubSensitiveText(cleanStr(rawQuestionSource, 160), sensitiveTokens) || null
    : null

  const cleanNotices = includeHighlights
    ? (input.notices ?? [])
        .map((n) => scrubSensitiveText(cleanStr(n, 180), sensitiveTokens))
        .filter(Boolean)
        .slice(0, 3)
    : []

  const cleanHypotheses: ShareCardMirrorHypothesis[] = includeHighlights
    ? (input.mirrorHypotheses ?? [])
        .map((h) => ({
          title: scrubSensitiveText(cleanStr(h.title, 48), sensitiveTokens),
          body: scrubSensitiveText(cleanStr(h.body, 160), sensitiveTokens),
        }))
        .filter((h) => Boolean(h.title || h.body))
        .slice(0, 3)
    : []

  const rawHash = input.frozenHash?.trim().replace(/[^0-9a-zA-Z_-]/g, '') ?? ''
  const frozenHashShort = rawHash ? rawHash.slice(0, 8) : null
  const frozenSeal = formatFrozenSeal(frozenHashShort)

  const rawRevisit = input.revisitNote ?? input.revisitSummary
  const revisitNote = includeRevisit
    ? scrubSensitiveText(cleanStr(rawRevisit, 240), sensitiveTokens) || null
    : null

  // When revisitNote is included, pair it with a concise frozen original excerpt for side-by-side comparison.
  let frozenExcerpt: string | null = null
  let notices = cleanNotices
  if (revisitNote) {
    if (cleanNotices.length > 0) {
      frozenExcerpt = cleanNotices[0]!
      notices = cleanNotices.slice(1)
    } else if (cleanHypotheses.length > 0) {
      const h0 = cleanHypotheses[0]!
      frozenExcerpt = h0.title && h0.body ? `${h0.title}：${h0.body}` : h0.body || h0.title
    } else if (sanitizedChart?.kind === 'liuyao') {
      frozenExcerpt = sanitizedChart.primary.plainSummary || sanitizedChart.primary.guaCi || null
    }
  }

  return {
    __sanitized: true,
    kind,
    eyebrow: cardEyebrow(kind),
    title,
    chart: sanitizedChart,
    question,
    notices: notices.slice(0, 2),
    mirrorHypotheses: cleanHypotheses,
    frozenHashShort,
    frozenSeal,
    frozenExcerpt,
    revisitNote,
  }
}

export function buildShareCardFilename(payload: Pick<SanitizedSharePayload, 'kind'>): string {
  return `untread-${payload.kind}-card.png`
}

// ── Canvas 2D Geometry & Text Wrapping Helpers ────────────────────────────────────────────────────────────────

function roundedRectPath(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  w: number,
  h: number,
  radius: number,
): void {
  const r = Math.max(0, Math.min(radius, w / 2, h / 2))
  ctx.beginPath()
  ctx.moveTo(x + r, y)
  ctx.lineTo(x + w - r, y)
  ctx.quadraticCurveTo(x + w, y, x + w, y + r)
  ctx.lineTo(x + w, y + h - r)
  ctx.quadraticCurveTo(x + w, y + h, x + w - r, y + h)
  ctx.lineTo(x + r, y + h)
  ctx.quadraticCurveTo(x, y + h, x, y + h - r)
  ctx.lineTo(x, y + r)
  ctx.quadraticCurveTo(x, y, x + r, y)
  ctx.closePath()
}

function fillRoundedRect(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  w: number,
  h: number,
  r: number,
  fill: string,
  stroke?: string,
  lineWidth = 1,
): void {
  roundedRectPath(ctx, x, y, w, h, r)
  ctx.fillStyle = fill
  ctx.fill()
  if (stroke) {
    ctx.strokeStyle = stroke
    ctx.lineWidth = lineWidth
    ctx.stroke()
  }
}

function measureWidth(ctx: CanvasRenderingContext2D, text: string): number {
  const m = ctx.measureText(text)
  return Number.isFinite(m?.width) ? m.width : text.length * 12
}

/** CJK & Latin aware text wrapper with deterministic max-lines ellipsis truncation. */
function wrapText(
  ctx: CanvasRenderingContext2D,
  text: string,
  maxWidth: number,
  maxLines: number,
): string[] {
  const cleaned = text.trim()
  if (!cleaned || maxWidth <= 0 || maxLines <= 0) return []
  const paragraphs = cleaned.split('\n')
  const lines: string[] = []
  let truncated = false

  for (let pIdx = 0; pIdx < paragraphs.length; pIdx++) {
    const para = paragraphs[pIdx]!.trim()
    if (!para) continue
    let current = ''
    for (const ch of para) {
      const next = current + ch
      if (current && measureWidth(ctx, next) > maxWidth) {
        lines.push(current)
        if (lines.length >= maxLines) {
          truncated = true
          break
        }
        current = ch === ' ' ? '' : ch
      } else {
        current = next
      }
    }
    if (truncated) break
    if (current) {
      lines.push(current)
      if (lines.length >= maxLines && pIdx < paragraphs.length - 1) {
        truncated = true
        break
      }
    }
  }

  if (truncated && lines.length > 0) {
    let last = lines[lines.length - 1]!
    while (last.length > 1 && measureWidth(ctx, `${last}…`) > maxWidth) {
      last = last.slice(0, -1)
    }
    lines[lines.length - 1] = `${last}…`
  }

  return lines.slice(0, maxLines)
}

function truncateSingleLine(ctx: CanvasRenderingContext2D, text: string, maxWidth: number): string {
  if (measureWidth(ctx, text) <= maxWidth) return text
  let out = text
  while (out.length > 1 && measureWidth(ctx, `${out}…`) > maxWidth) {
    out = out.slice(0, -1)
  }
  return `${out}…`
}

/** Draw the subtle UnTread E3 brand emblem purely via Canvas 2D bezier curves (300x300 viewBox scaled). */
function drawBrandMark(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  size: number,
  palette: ShareCardPalette,
): void {
  const s = size / 300
  ctx.save()
  ctx.translate(x, y)
  ctx.scale(s, s)

  fillRoundedRect(ctx, 4, 4, 292, 292, 68, palette.subtle, palette.borderStrong, 8)

  // Upper arc
  ctx.fillStyle = palette.brandMuted
  ctx.beginPath()
  ctx.moveTo(59.4, 161.52)
  ctx.bezierCurveTo(62, 96, 110, 62, 169.51, 62.95)
  ctx.bezierCurveTo(172.8, 62.6, 173.4, 58.1, 170.15, 57.22)
  ctx.bezierCurveTo(102, 44, 49, 92, 53.63, 162.13)
  ctx.bezierCurveTo(54.4, 165.4, 58.9, 165.1, 59.4, 161.52)
  ctx.closePath()
  ctx.fill()

  // Lower arc
  ctx.beginPath()
  ctx.moveTo(93.04, 230.39)
  ctx.bezierCurveTo(148, 266, 224, 246, 244.78, 172.15)
  ctx.bezierCurveTo(245.2, 168.7, 240.3, 167.4, 239.11, 170.94)
  ctx.bezierCurveTo(216, 238, 152, 250, 96.45, 225.7)
  ctx.bezierCurveTo(93.2, 224.2, 90.4, 227.9, 93.04, 230.39)
  ctx.closePath()
  ctx.fill()

  // Rising indigo stroke
  ctx.fillStyle = palette.accent
  ctx.beginPath()
  ctx.moveTo(80.14, 209.0)
  ctx.bezierCurveTo(122, 208, 148, 170, 170, 130)
  ctx.bezierCurveTo(192, 92, 218, 72, 247.42, 60.48)
  ctx.bezierCurveTo(252.2, 58.4, 250.3, 50.8, 244.58, 51.52)
  ctx.bezierCurveTo(206, 62, 176, 92, 151.68, 129.33)
  ctx.bezierCurveTo(130, 168, 112, 198, 79.86, 203.0)
  ctx.bezierCurveTo(76.2, 203.7, 76.4, 208.9, 80.14, 209.0)
  ctx.closePath()
  ctx.fill()

  ctx.restore()
}

/** Draw a tiny shield seal icon for the frozen-hash verification footer. */
function drawSealIcon(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  size: number,
  color: string,
): void {
  const s = size / 16
  ctx.save()
  ctx.translate(x, y)
  ctx.scale(s, s)
  ctx.strokeStyle = color
  ctx.lineWidth = 1.5
  ctx.beginPath()
  ctx.moveTo(8, 1.5)
  ctx.lineTo(13.5, 3.8)
  ctx.lineTo(13.5, 8.2)
  ctx.quadraticCurveTo(13.5, 12.2, 8, 14.5)
  ctx.quadraticCurveTo(2.5, 12.2, 2.5, 8.2)
  ctx.lineTo(2.5, 3.8)
  ctx.closePath()
  ctx.stroke()
  ctx.beginPath()
  ctx.moveTo(5.6, 8.1)
  ctx.lineTo(7.3, 9.8)
  ctx.lineTo(10.6, 6.2)
  ctx.stroke()
  ctx.restore()
}

function drawPill(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  text: string,
  opts: {
    bg: string
    border: string
    ink: string
    font?: string
    padX?: number
    height?: number
    radius?: number
  },
): number {
  const padX = opts.padX ?? 9
  const height = opts.height ?? 24
  const radius = opts.radius ?? height / 2
  ctx.font = opts.font ?? fontSans(11.5, 500)
  const w = Math.ceil(measureWidth(ctx, text)) + padX * 2
  fillRoundedRect(ctx, x, y, w, height, radius, opts.bg, opts.border, 1)
  ctx.fillStyle = opts.ink
  ctx.textBaseline = 'middle'
  ctx.textAlign = 'left'
  ctx.fillText(text, x + padX, y + height / 2 + 0.5)
  return w
}

type ChipSpec = {
  text: string
  bg: string
  border: string
  ink: string
  font?: string
}

function measureChipRows(ctx: CanvasRenderingContext2D, chips: readonly ChipSpec[], maxW: number): number {
  if (chips.length === 0) return 0
  const gap = 7
  const rowH = 24
  let x = 0
  let rows = 1
  for (const c of chips) {
    ctx.font = c.font ?? fontSans(11.5, 500)
    const w = Math.ceil(measureWidth(ctx, c.text)) + 18
    if (x > 0 && x + w > maxW) {
      rows += 1
      x = w + gap
    } else {
      x += w + gap
    }
  }
  return rows * rowH + (rows - 1) * 7
}

function drawChipRows(
  ctx: CanvasRenderingContext2D,
  chips: readonly ChipSpec[],
  startX: number,
  startY: number,
  maxW: number,
): number {
  if (chips.length === 0) return startY
  const gap = 7
  const rowH = 24
  let x = startX
  let y = startY
  for (const c of chips) {
    ctx.font = c.font ?? fontSans(11.5, 500)
    const w = Math.ceil(measureWidth(ctx, c.text)) + 18
    if (x > startX && x - startX + w > maxW) {
      x = startX
      y += rowH + 7
    }
    drawPill(ctx, x, y, c.text, {
      bg: c.bg,
      border: c.border,
      ink: c.ink,
      font: c.font,
      padX: 9,
      height: rowH,
    })
    x += w + gap
  }
  return y + rowH
}

// ── Section Layout Measurement & Painting ─────────────────────────────────────────────────────────────────────

type MeasuredBlocks = {
  titleLines: string[]
  questionLines: string[]
  liuyaoGuaLines: string[]
  liuyaoXiangLines: string[]
  liuyaoTransGuaLines: string[]
  liuyaoRuleLines: string[]
  noticeBlocks: string[][]
  hypothesisBlocks: Array<{ title: string; bodyLines: string[] }>
  frozenExcerptLines: string[]
  revisitLines: string[]
}

function buildBaziChips(chart: SanitizedBaziChart, palette: ShareCardPalette): ChipSpec[] {
  const chips: ChipSpec[] = []
  const dmTone = palette.elements[elementSlug(chart.dayMaster.element)]
  const dmText = `日主 ${chart.dayMaster.stem}${chart.dayMaster.element}${chart.dayMaster.polarity ? ` · ${chart.dayMaster.polarity}` : ''}`
  chips.push({ text: dmText, bg: dmTone.bg, border: dmTone.border, ink: dmTone.ink })

  if (chart.dayMaster.strength) {
    chips.push({
      text: `身势 ${chart.dayMaster.strength}`,
      bg: palette.subtle,
      border: palette.border,
      ink: palette.ink,
    })
  }
  if (chart.voidLabel) {
    chips.push({
      text: `空亡 ${chart.voidLabel}`,
      bg: palette.subtle,
      border: palette.border,
      ink: palette.inkSecondary,
    })
  }
  if (chart.dayMaster.favorable.length > 0) {
    chips.push({
      text: `喜用参考 ${chart.dayMaster.favorable.join('、')}`,
      bg: palette.accentSoft,
      border: palette.accentBorder,
      ink: palette.accent,
    })
  }
  return chips
}

function measureCardLayout(
  ctx: CanvasRenderingContext2D,
  payload: SanitizedSharePayload,
  palette: ShareCardPalette,
  logicalWidth: number,
): { logicalHeight: number; blocks: MeasuredBlocks; baziChipsH: number } {
  const outerMargin = 22
  const cardPadX = 28
  const cardPadTop = 28
  const cardPadBottom = 24
  const contentW = logicalWidth - outerMargin * 2 - cardPadX * 2

  ctx.font = fontSerif(22, 700)
  const titleLines = wrapText(ctx, payload.title, contentW, 2)

  ctx.font = fontSans(13, 400)
  const questionLines = payload.question ? wrapText(ctx, payload.question, contentW - 26, 3) : []

  let liuyaoGuaLines: string[] = []
  let liuyaoXiangLines: string[] = []
  let liuyaoTransGuaLines: string[] = []
  let liuyaoRuleLines: string[] = []
  if (payload.chart?.kind === 'liuyao') {
    ctx.font = fontSerif(13.5, 500)
    liuyaoGuaLines = wrapText(ctx, payload.chart.primary.guaCi, contentW - 66, 3)
    ctx.font = fontSans(12, 400)
    liuyaoXiangLines = payload.chart.primary.xiangCi
      ? wrapText(ctx, payload.chart.primary.xiangCi, contentW - 66, 2)
      : []
    liuyaoTransGuaLines = payload.chart.transformed?.guaCi
      ? wrapText(
          ctx,
          `${payload.chart.transformed.name}：${payload.chart.transformed.guaCi}`,
          contentW - 66,
          2,
        )
      : []
    ctx.font = fontSans(12, 500)
    liuyaoRuleLines = payload.chart.ruleHint
      ? wrapText(ctx, payload.chart.ruleHint, contentW - 86, 2)
      : []
  }

  ctx.font = fontSans(12.5, 400)
  const noticeBlocks = payload.notices.map((n) => wrapText(ctx, n, contentW - 28, 3))

  const hypothesisBlocks = payload.mirrorHypotheses.map((h) => {
    ctx.font = fontSans(12, 400)
    return {
      title: h.title,
      bodyLines: wrapText(ctx, h.body, contentW - 28, 3),
    }
  })

  ctx.font = fontSans(12.5, 400)
  const frozenExcerptLines =
    payload.revisitNote && payload.frozenExcerpt
      ? wrapText(ctx, payload.frozenExcerpt, contentW - 32, 3)
      : []
  const revisitLines = payload.revisitNote
    ? wrapText(ctx, payload.revisitNote, contentW - 32, 4)
    : []

  // Vertical accumulation
  let y = outerMargin + cardPadTop
  // Top eyebrow row (brand + eyebrow + privacy pill)
  y += 24 + 12
  // Title
  y += Math.max(1, titleLines.length) * 30 + 6

  // Optional question block
  if (questionLines.length > 0) {
    y += 10 + (18 + questionLines.length * 19 + 14) + 6
  }

  // Divider under header
  y += 12

  let baziChipsH = 0
  if (payload.chart?.kind === 'bazi') {
    const chips = buildBaziChips(payload.chart, palette)
    baziChipsH = measureChipRows(ctx, chips, contentW)
    y += baziChipsH + 14
    // 4 Pillars grid
    y += 170 + 16
    // Five elements bar + legend
    y += 66 + 12
  } else if (payload.chart?.kind === 'ziwei') {
    // Bureau + Sihua strip
    y += 78 + 12
    // Ming / Shen spotlight twin cards
    y += 88 + 12
    // 4x4 12-Palace mini-summary grid
    y += 236 + 12
  } else if (payload.chart?.kind === 'liuyao') {
    // Hexagram visual stage
    const stageH = payload.chart.transformed
      ? 188 + (payload.chart.castMethodLabel || payload.chart.nuclear ? 22 : 0)
      : 128 + (payload.chart.castMethodLabel || payload.chart.nuclear ? 22 : 0)
    y += stageH + 14
    // Classical quote box
    const quoteLinesCount =
      liuyaoGuaLines.length + liuyaoXiangLines.length + liuyaoTransGuaLines.length
    if (quoteLinesCount > 0) {
      let qh = 18
      if (liuyaoGuaLines.length > 0) qh += liuyaoGuaLines.length * 20
      if (liuyaoXiangLines.length > 0) qh += 8 + liuyaoXiangLines.length * 18
      if (liuyaoTransGuaLines.length > 0) qh += 10 + liuyaoTransGuaLines.length * 18
      qh += 10
      y += qh + 10
    }
    // Zhu Xi ruleHint
    if (liuyaoRuleLines.length > 0) {
      y += 16 + liuyaoRuleLines.length * 18 + 10
    }
  }

  // Mirror hypotheses (shown if present and not superseded by nothing)
  if (hypothesisBlocks.length > 0) {
    y += 6 + 20 // section label
    for (const h of hypothesisBlocks) {
      const cardH = 14 + (h.title ? 19 : 0) + h.bodyLines.length * 18 + 10
      y += cardH + 8
    }
    y += 4
  } else if (noticeBlocks.length > 0) {
    y += 6 + 20 // section label
    for (const lines of noticeBlocks) {
      y += 14 + lines.length * 19 + 8
    }
    y += 4
  }

  // Revisit comparison ("冻结原话 vs 事后回看")
  if (revisitLines.length > 0) {
    y += 8 + 20 // section label
    if (frozenExcerptLines.length > 0) {
      y += 28 + frozenExcerptLines.length * 19 + 12 + 8
    }
    y += 28 + revisitLines.length * 19 + 14 + 8
  }

  // Footer (divider + seal + watermark)
  y += 14 + 34 + cardPadBottom + outerMargin

  const logicalHeight = Math.max(400, Math.ceil(y))
  return {
    logicalHeight,
    baziChipsH,
    blocks: {
      titleLines,
      questionLines,
      liuyaoGuaLines,
      liuyaoXiangLines,
      liuyaoTransGuaLines,
      liuyaoRuleLines,
      noticeBlocks,
      hypothesisBlocks,
      frozenExcerptLines,
      revisitLines,
    },
  }
}

// ── Bazi Canvas Section ───────────────────────────────────────────────────────────────────────────────────────

function drawBaziSection(
  ctx: CanvasRenderingContext2D,
  chart: SanitizedBaziChart,
  palette: ShareCardPalette,
  x: number,
  startY: number,
  contentW: number,
): number {
  let y = startY

  // 1. Day Master & Strength summary pills
  const chips = buildBaziChips(chart, palette)
  y = drawChipRows(ctx, chips, x, y, contentW) + 14

  // 2. Four Pillars (年/月/日/时) 4-column grid
  const pillars = chart.pillars.slice(0, 4)
  const gap = 10
  const colW = (contentW - gap * 3) / 4
  const colH = 170

  for (let i = 0; i < pillars.length; i++) {
    const p = pillars[i]!
    const px = x + i * (colW + gap)
    const isDay = p.key === 'day'
    const cx = px + colW / 2

    fillRoundedRect(
      ctx,
      px,
      y,
      colW,
      colH,
      10,
      isDay ? palette.elevated : palette.subtle,
      isDay ? palette.accentBorder : palette.border,
      isDay ? 1.25 : 1,
    )

    // Subtle indigo crown on Day Master pillar
    if (isDay) {
      fillRoundedRect(ctx, px + 18, y + 1, colW - 36, 3, 1.5, palette.accent)
    }

    // Pillar label & Ten God
    ctx.textAlign = 'center'
    ctx.textBaseline = 'top'
    ctx.font = fontSans(11, 500)
    ctx.fillStyle = palette.inkMuted
    ctx.fillText(p.label, cx, y + 10)

    ctx.font = fontSans(12, isDay ? 600 : 500)
    ctx.fillStyle = isDay ? palette.accent : palette.inkSecondary
    ctx.fillText(p.tenGod || '—', cx, y + 26)

    // Stem glyph box
    const stemTone = palette.elements[elementSlug(p.stemElement)]
    const glyphW = Math.min(78, colW - 22)
    const glyphH = 40
    const gx = cx - glyphW / 2
    fillRoundedRect(ctx, gx, y + 48, glyphW, glyphH, 8, stemTone.bg, stemTone.border, 1)
    ctx.textAlign = 'center'
    ctx.textBaseline = 'middle'
    ctx.font = fontSerif(24, 700)
    ctx.fillStyle = stemTone.ink
    ctx.fillText(p.stem, cx - 7, y + 48 + glyphH / 2 + 1)
    ctx.font = fontSans(10.5, 500)
    ctx.fillText(p.stemElement, cx + 17, y + 48 + glyphH / 2 + 2)

    // Branch glyph box
    const branchTone = palette.elements[elementSlug(p.branchElement)]
    fillRoundedRect(ctx, gx, y + 94, glyphW, glyphH, 8, branchTone.bg, branchTone.border, 1)
    ctx.font = fontSerif(24, 700)
    ctx.fillStyle = branchTone.ink
    ctx.fillText(p.branch, cx - 7, y + 94 + glyphH / 2 + 1)
    ctx.font = fontSans(10.5, 500)
    ctx.fillText(p.branchElement, cx + 17, y + 94 + glyphH / 2 + 2)

    // Nayin + Life Stage footer
    ctx.textBaseline = 'top'
    ctx.font = fontSans(10.5, 400)
    ctx.fillStyle = palette.inkMuted
    const footText = [p.nayin, p.lifeStage].filter(Boolean).join(' · ')
    ctx.fillText(truncateSingleLine(ctx, footText, colW - 12), cx, y + 145)
  }

  y += colH + 16

  // 3. Five Elements Proportional Bar (木火土金水)
  ctx.textAlign = 'left'
  ctx.textBaseline = 'top'
  ctx.font = fontSans(11.5, 500)
  ctx.fillStyle = palette.inkMuted
  ctx.fillText('五行分布', x, y)
  ctx.textAlign = 'right'
  ctx.fillText('木 · 火 · 土 · 金 · 水', x + contentW, y)

  const barY = y + 20
  const barH = 10
  fillRoundedRect(ctx, x, barY, contentW, barH, 5, palette.subtle)

  const activeBars = chart.elements.filter((b) => b.percent > 0)
  const totalPct = activeBars.reduce((acc, b) => acc + b.percent, 0)
  if (totalPct > 0) {
    ctx.save()
    roundedRectPath(ctx, x, barY, contentW, barH, 5)
    ctx.clip()
    const segGap = activeBars.length > 1 ? 2 : 0
    const usableW = contentW - segGap * (activeBars.length - 1)
    let sx = x
    for (let i = 0; i < activeBars.length; i++) {
      const b = activeBars[i]!
      const tone = palette.elements[b.slug]
      const segW =
        i === activeBars.length - 1
          ? x + contentW - sx
          : Math.max(4, Math.round((b.percent / totalPct) * usableW))
      ctx.fillStyle = tone.bar
      ctx.fillRect(sx, barY, segW, barH)
      sx += segW + segGap
    }
    ctx.restore()
  }

  // 5-element legend row
  const legendY = barY + 20
  const itemW = contentW / 5
  for (let i = 0; i < chart.elements.length; i++) {
    const b = chart.elements[i]!
    const tone = palette.elements[b.slug]
    const ix = x + i * itemW

    ctx.beginPath()
    ctx.arc(ix + 5, legendY + 7, 3.5, 0, Math.PI * 2)
    ctx.fillStyle = tone.bar
    ctx.fill()

    ctx.textAlign = 'left'
    ctx.textBaseline = 'middle'
    ctx.font = fontSans(12, 600)
    ctx.fillStyle = palette.ink
    ctx.fillText(b.element, ix + 14, legendY + 7)

    ctx.font = fontMono(11, 400)
    ctx.fillStyle = palette.inkSecondary
    const cntStr = Number.isInteger(b.count) ? String(b.count) : b.count.toFixed(1)
    ctx.fillText(`${cntStr} (${Math.round(b.percent)}%)`, ix + 30, legendY + 7.5)
  }

  return y + 66 + 12
}

// ── Ziwei Canvas Section ──────────────────────────────────────────────────────────────────────────────────────

function formatMajorStarsLine(palace: SanitizedZiweiPalace | null): string {
  if (!palace || palace.majorStars.length === 0) return '空宫（借对宫参看）'
  return palace.majorStars
    .map((s) => `${s.name}${s.brightness ?? ''}${s.sihua ? `[${s.sihua}]` : ''}`)
    .join(' · ')
}

function drawZiweiSection(
  ctx: CanvasRenderingContext2D,
  chart: SanitizedZiweiChart,
  palette: ShareCardPalette,
  x: number,
  startY: number,
  contentW: number,
): number {
  let y = startY

  // 1. Bureau & Year-Stem Four Transformations strip
  const topH = 78
  fillRoundedRect(ctx, x, y, contentW, topH, 10, palette.subtle, palette.border, 1)

  // Left: Mode + Bureau + Ming/Shen Master
  const p1W = drawPill(ctx, x + 14, y + 14, chart.modeLabel || '本命盘', {
    bg: palette.accentSoft,
    border: palette.accentBorder,
    ink: palette.accent,
    height: 22,
    padX: 8,
  })
  drawPill(ctx, x + 14 + p1W + 6, y + 14, chart.bureau, {
    bg: palette.surface,
    border: palette.border,
    ink: palette.ink,
    height: 22,
    padX: 8,
  })

  ctx.textAlign = 'left'
  ctx.textBaseline = 'top'
  ctx.font = fontSans(12, 400)
  ctx.fillStyle = palette.inkSecondary
  ctx.fillText(`命主 ${chart.mingMaster}  ·  身主 ${chart.shenMaster}`, x + 14, y + 48)

  // Vertical hairline divider
  const midX = x + Math.round(contentW * 0.45)
  ctx.strokeStyle = palette.border
  ctx.lineWidth = 1
  ctx.beginPath()
  ctx.moveTo(midX, y + 14)
  ctx.lineTo(midX, y + topH - 14)
  ctx.stroke()

  // Right: Year-Stem Four Transformations (年干四化)
  ctx.font = fontSans(11, 500)
  ctx.fillStyle = palette.inkMuted
  ctx.fillText(`${chart.yearStem}干四化`, midX + 14, y + 13)

  const sihuaEntries: Array<{ key: SihuaSlug; tag: string; star: string }> = [
    { key: 'lu', tag: '禄', star: chart.sihua.lu },
    { key: 'quan', tag: '权', star: chart.sihua.quan },
    { key: 'ke', tag: '科', star: chart.sihua.ke },
    { key: 'ji', tag: '忌', star: chart.sihua.ji },
  ]
  const colStep = Math.floor((contentW - (midX - x) - 24) / 2)
  for (let i = 0; i < sihuaEntries.length; i++) {
    const item = sihuaEntries[i]!
    const tone = palette.sihua[item.key]
    const sx = midX + 14 + (i % 2) * colStep
    const sy = y + 32 + Math.floor(i / 2) * 20

    fillRoundedRect(ctx, sx, sy, 18, 16, 4, tone.bg, tone.border, 1)
    ctx.textAlign = 'center'
    ctx.textBaseline = 'middle'
    ctx.font = fontSans(10, 600)
    ctx.fillStyle = tone.ink
    ctx.fillText(item.tag, sx + 9, sy + 8.5)

    ctx.textAlign = 'left'
    ctx.font = fontSans(12, 500)
    ctx.fillStyle = palette.ink
    ctx.fillText(item.star, sx + 24, sy + 8.5)
  }

  y += topH + 12

  // 2. Ming Palace & Shen Palace Spotlight Cards
  const spotH = 88
  const sameMingShen = chart.mingBranch === chart.shenBranch
  const drawPalaceSpot = (
    px: number,
    pw: number,
    badge: string,
    badgePrimary: boolean,
    palace: SanitizedZiweiPalace | null,
    fallbackBranch: string,
  ) => {
    fillRoundedRect(
      ctx,
      px,
      y,
      pw,
      spotH,
      10,
      badgePrimary ? palette.elevated : palette.subtle,
      badgePrimary ? palette.accentBorder : palette.border,
      1,
    )
    const bw = drawPill(ctx, px + 14, y + 13, badge, {
      bg: badgePrimary ? palette.accent : palette.accentSoft,
      border: badgePrimary ? palette.accent : palette.accentBorder,
      ink: badgePrimary ? palette.accentInk : palette.accent,
      height: 20,
      padX: 7,
      radius: 5,
      font: fontSans(10.5, 600),
    })

    ctx.textAlign = 'left'
    ctx.textBaseline = 'middle'
    ctx.font = fontSans(13, 600)
    ctx.fillStyle = palette.ink
    const palaceLabel = palace ? `${palace.name} · ${palace.stem}${palace.branch}` : `${fallbackBranch}宫`
    ctx.fillText(palaceLabel, px + 14 + bw + 8, y + 23)

    ctx.font = fontSerif(15, 600)
    ctx.fillStyle = palette.ink
    const starLine = formatMajorStarsLine(palace)
    const lines = wrapText(ctx, starLine, pw - 28, 2)
    ctx.textBaseline = 'top'
    for (let i = 0; i < lines.length; i++) {
      ctx.fillText(lines[i]!, px + 14, y + 44 + i * 20)
    }
  }

  if (sameMingShen) {
    drawPalaceSpot(x, contentW, '命身同宫', true, chart.mingPalace, chart.mingBranch)
  } else {
    const gap = 10
    const halfW = (contentW - gap) / 2
    drawPalaceSpot(x, halfW, '命宫', true, chart.mingPalace, chart.mingBranch)
    drawPalaceSpot(x + halfW + gap, halfW, '身宫', false, chart.shenPalace, chart.shenBranch)
  }

  y += spotH + 12

  // 3. Compact 4x4 12-Palace Square Mini-Summary Grid
  const gridH = 236
  const cellW = contentW / 4
  const cellH = gridH / 4
  fillRoundedRect(ctx, x, y, contentW, gridH, 10, palette.surface, palette.borderStrong, 1)

  // Clip inner grid so cell fills align cleanly inside rounded border
  ctx.save()
  roundedRectPath(ctx, x, y, contentW, gridH, 10)
  ctx.clip()

  // Center 2x2 plate
  const centerX = x + cellW
  const centerY = y + cellH
  const centerW = cellW * 2
  const centerH = cellH * 2
  ctx.fillStyle = palette.elevated
  ctx.fillRect(centerX, centerY, centerW, centerH)

  ctx.textAlign = 'center'
  ctx.textBaseline = 'middle'
  ctx.font = fontSerif(17, 700)
  ctx.fillStyle = palette.ink
  ctx.fillText(chart.bureau, centerX + centerW / 2, centerY + centerH / 2 - 18)

  ctx.font = fontSans(11.5, 500)
  ctx.fillStyle = palette.accent
  ctx.fillText(
    `命在${chart.mingBranch} · 身在${chart.shenBranch}`,
    centerX + centerW / 2,
    centerY + centerH / 2 + 5,
  )

  ctx.font = fontSans(10.5, 400)
  ctx.fillStyle = palette.inkMuted
  ctx.fillText(
    `${chart.yearStem}干：${chart.sihua.lu}禄 · ${chart.sihua.ji}忌`,
    centerX + centerW / 2,
    centerY + centerH / 2 + 25,
  )

  // Outer 12 palace cells
  for (const slot of chart.grid) {
    const cx = x + (slot.col - 1) * cellW
    const cy = y + (slot.row - 1) * cellH
    const p = slot.palace
    const isMing = Boolean(p?.isMing || slot.branch === chart.mingBranch)
    const isShen = Boolean(p?.isShen || slot.branch === chart.shenBranch)

    ctx.fillStyle = isMing ? palette.accentSoft : isShen ? palette.subtle : palette.surface
    ctx.fillRect(cx, cy, cellW, cellH)

    // Cell border
    ctx.strokeStyle = palette.border
    ctx.lineWidth = 1
    ctx.strokeRect(cx + 0.5, cy + 0.5, cellW - 1, cellH - 1)

    if (isMing) {
      ctx.strokeStyle = palette.accent
      ctx.lineWidth = 1.5
      ctx.strokeRect(cx + 1, cy + 1, cellW - 2, cellH - 2)
    }

    // Top row: major stars
    ctx.textAlign = 'left'
    ctx.textBaseline = 'top'
    const majorText =
      p && p.majorStars.length > 0
        ? p.majorStars
            .slice(0, 2)
            .map((s) => `${s.name}${s.sihua ? `(${s.sihua})` : ''}`)
            .join(' ')
        : '空宫'
    ctx.font = fontSans(11, p && p.majorStars.length > 0 ? 600 : 400)
    ctx.fillStyle = p && p.majorStars.length > 0 ? palette.ink : palette.inkMuted
    ctx.fillText(truncateSingleLine(ctx, majorText, cellW - 14), cx + 7, cy + 8)

    // Bottom row: stem+branch on left, palace name + 命/身 marker on right
    ctx.font = fontMono(10, 400)
    ctx.fillStyle = palette.inkMuted
    ctx.textAlign = 'left'
    ctx.fillText(`${p?.stem ?? ''}${slot.branch}`, cx + 7, cy + cellH - 18)

    ctx.textAlign = 'right'
    ctx.font = fontSans(10.5, isMing || isShen ? 600 : 500)
    ctx.fillStyle = isMing ? palette.accent : palette.inkSecondary
    const tagSuffix = isMing && isShen ? '·命身' : isMing ? '·命' : isShen ? '·身' : ''
    ctx.fillText(`${p?.name ?? `${slot.branch}宫`}${tagSuffix}`, cx + cellW - 7, cy + cellH - 19)
  }

  ctx.restore()
  // Crisp outer stroke over clipped corners
  roundedRectPath(ctx, x, y, contentW, gridH, 10)
  ctx.strokeStyle = palette.borderStrong
  ctx.lineWidth = 1
  ctx.stroke()

  return y + gridH + 12
}

// ── Liuyao / Hexagram Canvas Section ──────────────────────────────────────────────────────────────────────────

function drawHexagramStrokes(
  ctx: CanvasRenderingContext2D,
  lines: readonly SanitizedLiuyaoLine[],
  opts: {
    x: number
    y: number
    barW: number
    barH: number
    stepY: number
    transformed: boolean
    palette: ShareCardPalette
  },
): void {
  const { x, y, barW, barH, stepY, transformed, palette } = opts
  const gapW = Math.round(barW * 0.16)
  const halfW = (barW - gapW) / 2

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!
    const ly = y + i * stepY
    const isYang = transformed ? line.transformedYang : line.isYang
    const fill = transformed
      ? line.moving
        ? palette.accent
        : palette.hexInk
      : line.moving
        ? palette.moving
        : palette.hexInk

    // Subtle 世 / 应 indicator to the left of primary hexagram
    if (!transformed && (line.isShi || line.isYing)) {
      ctx.textAlign = 'right'
      ctx.textBaseline = 'middle'
      ctx.font = fontSans(9.5, 600)
      ctx.fillStyle = line.isShi ? palette.accent : palette.inkMuted
      ctx.fillText(line.isShi ? '世' : '应', x - 6, ly + barH / 2 + 0.5)
    }

    if (isYang) {
      fillRoundedRect(ctx, x, ly, barW, barH, 2.5, fill)
    } else {
      fillRoundedRect(ctx, x, ly, halfW, barH, 2.5, fill)
      fillRoundedRect(ctx, x + halfW + gapW, ly, halfW, barH, 2.5, fill)
    }

    // Moving-line marker (○ for 老阳, × for 老阴) on primary hexagram
    if (!transformed && line.marker) {
      ctx.textAlign = 'left'
      ctx.textBaseline = 'middle'
      ctx.font = fontSans(12, 600)
      ctx.fillStyle = palette.moving
      ctx.fillText(line.marker, x + barW + 7, ly + barH / 2 + 0.5)
    }
  }
}

function drawLiuyaoSection(
  ctx: CanvasRenderingContext2D,
  chart: SanitizedLiuyaoChart,
  blocks: MeasuredBlocks,
  palette: ShareCardPalette,
  x: number,
  startY: number,
  contentW: number,
): number {
  let y = startY
  const hasMeta = Boolean(chart.castMethodLabel || chart.nuclear)
  const stageH = (chart.transformed ? 188 : 128) + (hasMeta ? 22 : 0)

  fillRoundedRect(ctx, x, y, contentW, stageH, 12, palette.subtle, palette.border, 1)

  const palaceTone = palette.elements[elementSlug(chart.primary.palaceElement)]

  if (chart.transformed) {
    // Dual-stage layout: 本卦 (left) → 之 → 变卦 (right)
    const colW = (contentW - 44) / 2
    const leftCenter = x + colW / 2
    const rightCenter = x + contentW - colW / 2
    const barW = 108
    const strokeTop = y + 18

    drawHexagramStrokes(ctx, chart.lines, {
      x: Math.round(leftCenter - barW / 2),
      y: strokeTop,
      barW,
      barH: 8.5,
      stepY: 14.5,
      transformed: false,
      palette,
    })

    // Primary caption
    const capY = strokeTop + 98
    ctx.textAlign = 'center'
    ctx.textBaseline = 'top'
    ctx.font = fontSans(10.5, 500)
    ctx.fillStyle = palette.inkMuted
    ctx.fillText(`本卦 · 第${chart.primary.number}卦`, leftCenter, capY)

    ctx.font = fontSerif(18, 700)
    ctx.fillStyle = palette.ink
    ctx.fillText(chart.primary.name, leftCenter, capY + 16)

    ctx.font = fontSans(11.5, 500)
    ctx.fillStyle = palaceTone.ink
    ctx.fillText(
      `上${chart.primary.upperTrigram}下${chart.primary.lowerTrigram} · ${chart.primary.palace}（${chart.primary.palaceElement}）`,
      leftCenter,
      capY + 41,
    )

    // Center arrow + 之
    const midX = x + contentW / 2
    const arrowY = strokeTop + 42
    ctx.strokeStyle = palette.inkMuted
    ctx.lineWidth = 1.5
    ctx.beginPath()
    ctx.moveTo(midX - 14, arrowY)
    ctx.lineTo(midX + 12, arrowY)
    ctx.moveTo(midX + 7, arrowY - 5)
    ctx.lineTo(midX + 12, arrowY)
    ctx.lineTo(midX + 7, arrowY + 5)
    ctx.stroke()

    ctx.textAlign = 'center'
    ctx.textBaseline = 'top'
    ctx.font = fontSerif(12, 600)
    ctx.fillStyle = palette.inkMuted
    ctx.fillText('之', midX, arrowY + 10)

    // Transformed strokes & caption
    drawHexagramStrokes(ctx, chart.lines, {
      x: Math.round(rightCenter - barW / 2),
      y: strokeTop,
      barW,
      barH: 8.5,
      stepY: 14.5,
      transformed: true,
      palette,
    })

    ctx.textAlign = 'center'
    ctx.textBaseline = 'top'
    ctx.font = fontSans(10.5, 500)
    ctx.fillStyle = palette.inkMuted
    ctx.fillText(`变卦 · 第${chart.transformed.number}卦`, rightCenter, capY)

    ctx.font = fontSerif(18, 700)
    ctx.fillStyle = palette.ink
    ctx.fillText(chart.transformed.name, rightCenter, capY + 16)

    ctx.font = fontSans(11.5, 400)
    ctx.fillStyle = palette.inkSecondary
    ctx.fillText(
      `上${chart.transformed.upperTrigram}下${chart.transformed.lowerTrigram}`,
      rightCenter,
      capY + 41,
    )
  } else {
    // Quiet single-hexagram layout: strokes left + generous caption right
    const strokeX = x + 36
    const strokeY = y + 20
    drawHexagramStrokes(ctx, chart.lines, {
      x: strokeX,
      y: strokeY,
      barW: 124,
      barH: 9,
      stepY: 15,
      transformed: false,
      palette,
    })

    const tx = strokeX + 158
    ctx.textAlign = 'left'
    ctx.textBaseline = 'top'
    ctx.font = fontSans(11, 500)
    ctx.fillStyle = palette.inkMuted
    ctx.fillText(`本卦 · 第${chart.primary.number}卦 · 六爻安静`, tx, y + 24)

    ctx.font = fontSerif(22, 700)
    ctx.fillStyle = palette.ink
    ctx.fillText(chart.primary.name, tx, y + 44)

    ctx.font = fontSans(12.5, 500)
    ctx.fillStyle = palaceTone.ink
    ctx.fillText(
      `上${chart.primary.upperTrigram}下${chart.primary.lowerTrigram} · ${chart.primary.palace}（${chart.primary.palaceElement}）`,
      tx,
      y + 76,
    )
  }

  // Quiet bottom meta strip inside stage (castMethod + nuclear hexagram only — zero castTime)
  if (hasMeta) {
    const metaY = y + stageH - 22
    ctx.strokeStyle = palette.border
    ctx.lineWidth = 1
    ctx.beginPath()
    ctx.moveTo(x + 14, metaY - 6)
    ctx.lineTo(x + contentW - 14, metaY - 6)
    ctx.stroke()

    const parts = [
      chart.castMethodLabel,
      chart.nuclear ? `互卦 · ${chart.nuclear.name}（第${chart.nuclear.number}卦）` : '',
      chart.movingCount > 0 ? `${chart.movingCount} 爻动` : '静卦',
    ].filter(Boolean)
    ctx.textAlign = 'left'
    ctx.textBaseline = 'top'
    ctx.font = fontSans(11, 400)
    ctx.fillStyle = palette.inkMuted
    ctx.fillText(parts.join('  ·  '), x + 16, metaY)
  }

  y += stageH + 14

  // Classical 卦辞 / 大象 quote card
  const hasQuote =
    blocks.liuyaoGuaLines.length > 0 ||
    blocks.liuyaoXiangLines.length > 0 ||
    blocks.liuyaoTransGuaLines.length > 0

  if (hasQuote) {
    let qh = 18
    if (blocks.liuyaoGuaLines.length > 0) qh += blocks.liuyaoGuaLines.length * 20
    if (blocks.liuyaoXiangLines.length > 0) qh += 8 + blocks.liuyaoXiangLines.length * 18
    if (blocks.liuyaoTransGuaLines.length > 0) qh += 10 + blocks.liuyaoTransGuaLines.length * 18
    qh += 10

    fillRoundedRect(ctx, x, y, contentW, qh, 10, palette.elevated, palette.border, 1)
    fillRoundedRect(ctx, x + 1, y + 10, 3, qh - 20, 1.5, palette.accent)

    let qy = y + 14
    if (blocks.liuyaoGuaLines.length > 0) {
      drawPill(ctx, x + 14, qy - 1, '卦辞', {
        bg: palette.accentSoft,
        border: palette.accentBorder,
        ink: palette.accent,
        height: 18,
        padX: 6,
        radius: 4,
        font: fontSans(10, 600),
      })
      ctx.textAlign = 'left'
      ctx.textBaseline = 'top'
      ctx.font = fontSerif(13.5, 500)
      ctx.fillStyle = palette.ink
      for (const line of blocks.liuyaoGuaLines) {
        ctx.fillText(line, x + 56, qy)
        qy += 20
      }
    }

    if (blocks.liuyaoXiangLines.length > 0) {
      qy += 8
      drawPill(ctx, x + 14, qy - 1, '大象', {
        bg: palette.subtle,
        border: palette.border,
        ink: palette.inkSecondary,
        height: 18,
        padX: 6,
        radius: 4,
        font: fontSans(10, 500),
      })
      ctx.textAlign = 'left'
      ctx.textBaseline = 'top'
      ctx.font = fontSans(12, 400)
      ctx.fillStyle = palette.inkSecondary
      for (const line of blocks.liuyaoXiangLines) {
        ctx.fillText(line, x + 56, qy)
        qy += 18
      }
    }

    if (blocks.liuyaoTransGuaLines.length > 0) {
      qy += 10
      drawPill(ctx, x + 14, qy - 1, '变卦', {
        bg: palette.subtle,
        border: palette.border,
        ink: palette.inkSecondary,
        height: 18,
        padX: 6,
        radius: 4,
        font: fontSans(10, 500),
      })
      ctx.textAlign = 'left'
      ctx.textBaseline = 'top'
      ctx.font = fontSans(12, 400)
      ctx.fillStyle = palette.inkSecondary
      for (const line of blocks.liuyaoTransGuaLines) {
        ctx.fillText(line, x + 56, qy)
        qy += 18
      }
    }

    y += qh + 10
  }

  // Zhu Xi ruleHint strip
  if (blocks.liuyaoRuleLines.length > 0) {
    const rh = 16 + blocks.liuyaoRuleLines.length * 18
    fillRoundedRect(ctx, x, y, contentW, rh, 8, palette.accentSoft, palette.accentBorder, 1)
    ctx.textAlign = 'left'
    ctx.textBaseline = 'top'
    ctx.font = fontSans(11.5, 600)
    ctx.fillStyle = palette.accent
    ctx.fillText('解卦主线', x + 12, y + 9)

    ctx.font = fontSans(12, 500)
    ctx.fillStyle = palette.ink
    for (let i = 0; i < blocks.liuyaoRuleLines.length; i++) {
      ctx.fillText(blocks.liuyaoRuleLines[i]!, x + 74, y + 8 + i * 18)
    }
    y += rh + 10
  }

  return y
}

// ── Main Canvas 2D Renderer ───────────────────────────────────────────────────────────────────────────────────

/**
 * Render a privacy-stripped Porcelain-Slate share card directly onto an HTML5 `<canvas>` at 2x retina DPI.
 * Accepts either raw `ShareCardInput` (auto-sanitized defensively) or pre-sanitized `SanitizedSharePayload`.
 */
export function renderShareCardToCanvas(
  canvas: HTMLCanvasElement,
  input: ShareCardInput | SanitizedSharePayload,
  options: RenderShareCardOptions = {},
): RenderShareCardResult {
  const theme: ShareCardTheme = options.theme === 'dark' ? 'dark' : 'light'
  const scale = Number.isFinite(options.scale) && (options.scale ?? 0) > 0 ? options.scale! : 2
  const logicalWidth =
    Number.isFinite(options.width) && (options.width ?? 0) >= 360 ? Math.round(options.width!) : 640
  const palette = SHARE_CARD_PALETTES[theme]
  const payload = isSanitizedPayload(input) ? input : sanitizeSharePayload(input, options)

  const ctx = canvas.getContext('2d')
  if (!ctx) {
    throw new Error('Canvas 2D context is unavailable')
  }

  // Pass 1: measure dynamic layout height before setting canvas backing dimensions.
  const { logicalHeight, blocks } = measureCardLayout(ctx, payload, palette, logicalWidth)
  const pixelWidth = Math.round(logicalWidth * scale)
  const pixelHeight = Math.round(logicalHeight * scale)

  canvas.width = pixelWidth
  canvas.height = pixelHeight

  // Reset high-DPI transform (setting width/height clears canvas state in real browsers).
  ctx.save()
  if (typeof ctx.setTransform === 'function') {
    ctx.setTransform(scale, 0, 0, scale, 0, 0)
  } else {
    ctx.scale(scale, scale)
  }

  const outerMargin = 22
  const cardX = outerMargin
  const cardY = outerMargin
  const cardW = logicalWidth - outerMargin * 2
  const cardH = logicalHeight - outerMargin * 2
  const contentX = cardX + 28
  const contentW = cardW - 56

  // 1. Porcelain paper backdrop + elevated inner card
  ctx.fillStyle = palette.paper
  ctx.fillRect(0, 0, logicalWidth, logicalHeight)
  fillRoundedRect(ctx, cardX, cardY, cardW, cardH, 16, palette.surface, palette.border, 1)

  // Subtle top indigo hairline accent
  fillRoundedRect(ctx, cardX + 28, cardY + 1, 56, 3, 1.5, palette.accent)

  // 2. Header: Brand mark + Eyebrow + Privacy badge + Serif Title
  let y = cardY + 28
  drawBrandMark(ctx, contentX, y + 1, 20, palette)

  ctx.textAlign = 'left'
  ctx.textBaseline = 'middle'
  ctx.font = fontMono(11, 500)
  ctx.fillStyle = palette.inkMuted
  ctx.fillText(payload.eyebrow, contentX + 28, y + 11)

  // Right quiet privacy badge
  const privacyTag = '已脱敏 · 仅含结构'
  ctx.font = fontSans(10.5, 500)
  const privW = Math.ceil(measureWidth(ctx, privacyTag)) + 16
  drawPill(ctx, contentX + contentW - privW, y + 1, privacyTag, {
    bg: palette.subtle,
    border: palette.border,
    ink: palette.inkMuted,
    height: 21,
    padX: 8,
    font: fontSans(10.5, 500),
  })

  y += 24 + 12

  // Card Title
  ctx.textAlign = 'left'
  ctx.textBaseline = 'top'
  ctx.font = fontSerif(22, 700)
  ctx.fillStyle = palette.ink
  for (const line of blocks.titleLines) {
    ctx.fillText(line, contentX, y)
    y += 30
  }
  y += 6

  // Optional Opt-in Question block (only rendered if includeQuestion was explicitly enabled)
  if (blocks.questionLines.length > 0) {
    y += 10
    const qBoxH = 18 + blocks.questionLines.length * 19 + 14
    fillRoundedRect(ctx, contentX, y, contentW, qBoxH, 10, palette.subtle, palette.border, 1)
    fillRoundedRect(ctx, contentX + 1, y + 10, 3, qBoxH - 20, 1.5, palette.accent)

    ctx.textAlign = 'left'
    ctx.textBaseline = 'top'
    ctx.font = fontSans(10.5, 600)
    ctx.fillStyle = palette.accent
    ctx.fillText('所问', contentX + 14, y + 9)

    ctx.font = fontSans(13, 400)
    ctx.fillStyle = palette.ink
    for (let i = 0; i < blocks.questionLines.length; i++) {
      ctx.fillText(blocks.questionLines[i]!, contentX + 14, y + 26 + i * 19)
    }
    y += qBoxH + 6
  }

  // Hairline header separator
  ctx.strokeStyle = palette.border
  ctx.lineWidth = 1
  ctx.beginPath()
  ctx.moveTo(contentX, y + 4)
  ctx.lineTo(contentX + contentW, y + 4)
  ctx.stroke()
  y += 12

  // 3. Structural Chart Body
  if (payload.chart?.kind === 'bazi') {
    y = drawBaziSection(ctx, payload.chart, palette, contentX, y, contentW)
  } else if (payload.chart?.kind === 'ziwei') {
    y = drawZiweiSection(ctx, payload.chart, palette, contentX, y, contentW)
  } else if (payload.chart?.kind === 'liuyao') {
    y = drawLiuyaoSection(ctx, payload.chart, blocks, palette, contentX, y, contentW)
  }

  // 4. Calm Highlight Excerpts (mirrorHypotheses or notices)
  if (blocks.hypothesisBlocks.length > 0) {
    y += 6
    ctx.textAlign = 'left'
    ctx.textBaseline = 'top'
    ctx.font = fontSans(11.5, 500)
    ctx.fillStyle = palette.inkMuted
    ctx.fillText('观照摘录', contentX, y)
    y += 20

    for (const h of blocks.hypothesisBlocks) {
      const hCardH = 14 + (h.title ? 19 : 0) + h.bodyLines.length * 18 + 10
      fillRoundedRect(ctx, contentX, y, contentW, hCardH, 10, palette.subtle, palette.border, 1)
      let hy = y + 11
      if (h.title) {
        ctx.font = fontSans(12.5, 600)
        ctx.fillStyle = palette.ink
        ctx.fillText(h.title, contentX + 14, hy)
        hy += 19
      }
      ctx.font = fontSans(12, 400)
      ctx.fillStyle = palette.inkSecondary
      for (const line of h.bodyLines) {
        ctx.fillText(line, contentX + 14, hy)
        hy += 18
      }
      y += hCardH + 8
    }
    y += 4
  } else if (blocks.noticeBlocks.length > 0) {
    y += 6
    ctx.textAlign = 'left'
    ctx.textBaseline = 'top'
    ctx.font = fontSans(11.5, 500)
    ctx.fillStyle = palette.inkMuted
    ctx.fillText('要点摘录', contentX, y)
    y += 20

    for (const lines of blocks.noticeBlocks) {
      const nH = 14 + lines.length * 19
      fillRoundedRect(ctx, contentX, y, contentW, nH, 8, palette.subtle, palette.border, 1)
      ctx.font = fontSans(12.5, 400)
      ctx.fillStyle = palette.ink
      for (let i = 0; i < lines.length; i++) {
        ctx.fillText(lines[i]!, contentX + 14, y + 8 + i * 19)
      }
      y += nH + 8
    }
    y += 4
  }

  // 5. Optional Revisit Comparison Block ("冻结原话 vs 事后回看")
  if (blocks.revisitLines.length > 0) {
    y += 8
    ctx.textAlign = 'left'
    ctx.textBaseline = 'top'
    ctx.font = fontSans(11.5, 600)
    ctx.fillStyle = palette.inkMuted
    ctx.fillText(
      blocks.frozenExcerptLines.length > 0 ? '冻结原话 · 事后回看对照' : '事后回看',
      contentX,
      y,
    )
    y += 20

    if (blocks.frozenExcerptLines.length > 0) {
      const fH = 28 + blocks.frozenExcerptLines.length * 19 + 12
      fillRoundedRect(ctx, contentX, y, contentW, fH, 10, palette.accentSoft, palette.accentBorder, 1)
      fillRoundedRect(ctx, contentX + 1, y + 10, 3, fH - 20, 1.5, palette.accent)
      ctx.font = fontSans(11, 600)
      ctx.fillStyle = palette.accent
      ctx.fillText(
        payload.frozenHashShort ? `冻结原话 · #${payload.frozenHashShort}` : '当时冻结原话',
        contentX + 14,
        y + 10,
      )
      ctx.font = fontSans(12.5, 400)
      ctx.fillStyle = palette.ink
      for (let i = 0; i < blocks.frozenExcerptLines.length; i++) {
        ctx.fillText(blocks.frozenExcerptLines[i]!, contentX + 14, y + 28 + i * 19)
      }
      y += fH + 8
    }

    const rH = 28 + blocks.revisitLines.length * 19 + 14
    fillRoundedRect(ctx, contentX, y, contentW, rH, 10, palette.revisitBg, palette.revisitBorder, 1)
    fillRoundedRect(ctx, contentX + 1, y + 10, 3, rH - 20, 1.5, palette.revisitAccent)
    ctx.font = fontSans(11, 600)
    ctx.fillStyle = palette.revisitAccent
    ctx.fillText('事后回看', contentX + 14, y + 10)
    ctx.font = fontSans(12.5, 400)
    ctx.fillStyle = palette.ink
    for (let i = 0; i < blocks.revisitLines.length; i++) {
      ctx.fillText(blocks.revisitLines[i]!, contentX + 14, y + 28 + i * 19)
    }
    y += rH + 8
  }

  // 6. Footer: Verification Seal + Subtle UnTread Watermark
  const footerLineY = cardY + cardH - 24 - 34
  ctx.strokeStyle = palette.border
  ctx.lineWidth = 1
  ctx.beginPath()
  ctx.moveTo(contentX, footerLineY)
  ctx.lineTo(contentX + contentW, footerLineY)
  ctx.stroke()

  const footerMidY = footerLineY + 21
  if (payload.frozenSeal) {
    ctx.font = fontMono(11, 500)
    const sealTextW = Math.ceil(measureWidth(ctx, payload.frozenSeal))
    const sealBoxW = sealTextW + 30
    fillRoundedRect(ctx, contentX, footerMidY - 12, sealBoxW, 24, 6, palette.subtle, palette.border, 1)
    drawSealIcon(ctx, contentX + 7, footerMidY - 7, 14, palette.accent)
    ctx.textAlign = 'left'
    ctx.textBaseline = 'middle'
    ctx.fillStyle = palette.inkSecondary
    ctx.fillText(payload.frozenSeal, contentX + 24, footerMidY + 0.5)
  } else {
    ctx.textAlign = 'left'
    ctx.textBaseline = 'middle'
    ctx.font = fontSans(11, 400)
    ctx.fillStyle = palette.inkMuted
    ctx.fillText('仅作结构观照参考 · 本地生成', contentX, footerMidY)
  }

  // Subtle UnTread watermark on bottom right
  const watermark = 'UnTread · 素瓷观照'
  ctx.textAlign = 'right'
  ctx.textBaseline = 'middle'
  ctx.font = fontSans(11, 500)
  ctx.fillStyle = palette.inkMuted
  ctx.fillText(watermark, contentX + contentW, footerMidY)

  ctx.restore()

  return {
    logicalWidth,
    logicalHeight,
    pixelWidth,
    pixelHeight,
    scale,
    theme,
    payload,
  }
}

// ── Guaranteed Electron CSP-Safe PNG Export & Clipboard Helpers ───────────────────────────────────────────────

/**
 * Export canvas directly as a PNG Blob using `canvas.toBlob`.
 * Strictly avoids data-URL network requests (blocked by Electron `connect-src 'self'`).
 */
export function exportCanvasAsPngBlob(canvas: HTMLCanvasElement): Promise<Blob> {
  return new Promise<Blob>((resolve, reject) => {
    if (typeof canvas.toBlob !== 'function') {
      reject(new Error('当前环境不支持导出 PNG 图片'))
      return
    }
    canvas.toBlob(
      (blob) => {
        if (!blob) {
          reject(new Error('生成 PNG 图片失败'))
          return
        }
        resolve(blob)
      },
      'image/png',
    )
  })
}

/**
 * Trigger a local PNG file download using `URL.createObjectURL(blob)` + synthetic `<a download>`.
 * Allowed by Electron's `blob:ut-app://app/...` webRequest rule and zero-network CSP.
 */
export async function downloadShareCardPng(
  canvas: HTMLCanvasElement,
  filename: string,
): Promise<{ ok: true; filename: string; bytes: number }> {
  const safeName = filename.endsWith('.png') ? filename : `${filename}.png`
  const blob = await exportCanvasAsPngBlob(canvas)
  const url = URL.createObjectURL(blob)
  try {
    const link = document.createElement('a')
    link.href = url
    link.download = safeName
    link.rel = 'noopener'
    link.style.display = 'none'
    document.body.appendChild(link)
    link.click()
    document.body.removeChild(link)
  } finally {
    setTimeout(() => {
      try {
        URL.revokeObjectURL(url)
      } catch {}
    }, 1000)
  }
  return { ok: true, filename: safeName, bytes: blob.size }
}

export type ClipboardCopyResult = {
  ok: boolean
  reason?: string
}

export const CLIPBOARD_FALLBACK_HINT = '桌面端请使用保存图片'

/**
 * Best-effort PNG clipboard copy that degrades gracefully under Electron's
 * `setPermissionCheckHandler(() => false)` without throwing.
 */
export async function copyCanvasToClipboard(
  canvas: HTMLCanvasElement,
): Promise<ClipboardCopyResult> {
  if (
    typeof navigator === 'undefined' ||
    !navigator.clipboard ||
    typeof navigator.clipboard.write !== 'function' ||
    typeof ClipboardItem === 'undefined'
  ) {
    return { ok: false, reason: CLIPBOARD_FALLBACK_HINT }
  }
  try {
    const blob = await exportCanvasAsPngBlob(canvas)
    const item = new ClipboardItem({ 'image/png': blob })
    await navigator.clipboard.write([item])
    return { ok: true }
  } catch {
    return { ok: false, reason: CLIPBOARD_FALLBACK_HINT }
  }
}
