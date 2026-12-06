// Pure TypeScript helpers for ReflectView's 3-lens workflow (NatalChartsPanel, AskLensDrawer,
// OutlooksAndCrosschecksSection reading rows, ReflectInspector reading/revisit/crosscheck views).
// Plain TypeScript (zero React/CSS imports) so Node tests exercise all logic directly.
import type { ChartData, Matter, Reading, Revisit } from '../../../../../protocol/api/entities.ts'
import type { CrosscheckCreateReq, Lens, LensExecutorStatus } from '../../../../../protocol/api/ledgers.ts'
import {
  castMethodName,
  feelingName,
  interpretationModeLabel,
  lensMethodName,
  lensName,
  readingStatus,
  sourceSlotName,
} from '../../../../shared/src/w5/labels.ts'
import { isLocalDateStr, shiftLocalDate, stripPlainExcerpt } from '../../lib/reflect-compare.ts'

// ── Lens Catalog & Method Defaults ────────────────────────────────────────────────────────────────────────────

export type BuiltinLensId = 'bazi' | 'ziwei' | 'liuyao'

export type AskMethodOption = {
  id: string
  label: string
  needsBirth: boolean
  horizon?: 'day' | 'week' | 'month'
  description?: string
}

export type AskLensOption = {
  id: string
  label: string
  on: boolean
  builtin: boolean
  needsBirth: boolean
  unavailable: string | null
  methods: AskMethodOption[]
}

export type CastMethodId = 'coins' | 'dayan' | 'time'

export const CAST_METHOD_OPTIONS: ReadonlyArray<{ id: CastMethodId; label: string }> = [
  { id: 'coins', label: castMethodName('coins') || '三钱法' },
  { id: 'dayan', label: castMethodName('dayan') || '大衍筮法' },
  { id: 'time', label: castMethodName('time') || '时间起卦' },
]

export const DEFAULT_METHODS_BY_LENS: Readonly<Record<BuiltinLensId, readonly AskMethodOption[]>> = {
  bazi: [
    { id: 'natal', label: '本命', needsBirth: true },
    { id: 'year', label: '流年', needsBirth: true },
    { id: 'month', label: '流月', needsBirth: true, horizon: 'month' },
    { id: 'day', label: '今日', needsBirth: true, horizon: 'day' },
  ],
  ziwei: [
    { id: 'zhanbu', label: '紫占', needsBirth: false },
    { id: 'natal', label: '本命', needsBirth: true },
    { id: 'month', label: '流月', needsBirth: true, horizon: 'month' },
  ],
  liuyao: [
    { id: 'cast', label: '六爻起卦', needsBirth: false },
    { id: 'day', label: '今日', needsBirth: false, horizon: 'day' },
    { id: 'week', label: '本周', needsBirth: false, horizon: 'week' },
    { id: 'month', label: '本月', needsBirth: false, horizon: 'month' },
  ],
}

const COMPACT_METHOD_LABEL: Readonly<Record<string, Readonly<Record<string, string>>>> = {
  bazi: { natal: '本命', year: '流年', month: '流月', day: '今日', liunian: '流年', liuyue: '流月' },
  ziwei: { zhanbu: '紫占', natal: '本命', month: '流月', year: '流年' },
  liuyao: { cast: '起卦', day: '今日', week: '本周', month: '本月' },
}

const ASK_METHOD_LABEL: Readonly<Record<string, Readonly<Record<string, string>>>> = {
  bazi: { natal: '本命', year: '流年', month: '流月', day: '今日', liunian: '流年', liuyue: '流月' },
  ziwei: { zhanbu: '紫占', natal: '本命', month: '流月', year: '流年' },
  liuyao: { cast: '六爻起卦', day: '今日', week: '本周', month: '本月' },
}

const METHOD_HORIZON: Readonly<Record<string, 'day' | 'week' | 'month'>> = {
  day: 'day',
  week: 'week',
  month: 'month',
}

export function methodNeedsBirth(lensId: string, methodId: string, fallbackLensNeedsBirth = false): boolean {
  if (lensId === 'bazi') return true
  if (lensId === 'liuyao') return false
  if (lensId === 'ziwei') return methodId !== 'zhanbu'
  return fallbackLensNeedsBirth
}

export function formatAskMethodLabel(lensId: string, methodId: string, metaLabel?: string): string {
  const cleanMeta = metaLabel?.trim()
  if (cleanMeta) return cleanMeta
  const local = ASK_METHOD_LABEL[lensId]?.[methodId]
  if (local) return local
  return lensMethodName(lensId, methodId) || methodId
}

export function resolveMethodsForLens(lensId: string, hubLens?: Lens): AskMethodOption[] {
  if (hubLens?.methods_meta && hubLens.methods_meta.length > 0) {
    return hubLens.methods_meta.map((m) => ({
      id: m.id,
      label: formatAskMethodLabel(lensId, m.id, m.label),
      needsBirth: m.needs_birth ?? methodNeedsBirth(lensId, m.id, hubLens.needs_birth),
      horizon: METHOD_HORIZON[m.id],
      description: m.description,
    }))
  }
  if (hubLens?.methods && hubLens.methods.length > 0) {
    return hubLens.methods.map((id) => ({
      id,
      label: formatAskMethodLabel(lensId, id),
      needsBirth: methodNeedsBirth(lensId, id, hubLens.needs_birth),
      horizon: METHOD_HORIZON[id],
    }))
  }
  const defaults = DEFAULT_METHODS_BY_LENS[lensId as BuiltinLensId]
  if (defaults) return [...defaults]
  return [{ id: 'cast', label: lensMethodName(lensId, 'cast') || '参考', needsBirth: hubLens?.needs_birth ?? false }]
}

/** Merge hub `/api/v1/lenses` rows with canonical 3 built-in lenses (`bazi`, `ziwei`, `liuyao`). */
export function resolveAskLensOptions(hubLenses: readonly Lens[]): AskLensOption[] {
  const byId = new Map<string, Lens>()
  for (const l of hubLenses) byId.set(l.id, l)

  const orderedIds: string[] = ['bazi', 'ziwei', 'liuyao']
  for (const l of hubLenses) {
    if (!orderedIds.includes(l.id)) orderedIds.push(l.id)
  }

  return orderedIds.map((id) => {
    const hub = byId.get(id)
    const isBuiltin = hub?.builtin ?? (id === 'bazi' || id === 'ziwei' || id === 'liuyao')
    const methods = resolveMethodsForLens(id, hub)
    const defaultNeedsBirth = id === 'bazi'
    return {
      id,
      label: lensName(id) || hub?.name || id,
      on: hub ? hub.on : true,
      builtin: isBuiltin,
      needsBirth: hub ? hub.needs_birth : defaultNeedsBirth,
      unavailable: hub?.unavailable ?? null,
      methods,
    }
  })
}

export function isBirthUnavailableText(reason: string | null | undefined): boolean {
  if (!reason) return false
  return /出生|生辰|birth|经度/i.test(reason)
}

/** Infer whether birth profile is ready from explicit Mirror flag or `/api/v1/lenses` metadata. */
export function inferBirthReady(
  explicitBirthReady: boolean | null | undefined,
  hubLenses: readonly Lens[],
): boolean {
  if (typeof explicitBirthReady === 'boolean') return explicitBirthReady
  const birthLenses = hubLenses.filter((l) => l.id === 'bazi' || (l.id === 'ziwei' && l.needs_birth))
  if (birthLenses.length === 0) return true
  if (birthLenses.some((l) => isBirthUnavailableText(l.unavailable))) return false
  return true
}

export function defaultMethodForLens(lens: AskLensOption, birthReady: boolean): string {
  if (!birthReady) {
    const noBirth = lens.methods.find((m) => !m.needsBirth)
    if (noBirth) return noBirth.id
  }
  return lens.methods[0]?.id ?? ''
}

// ── NatalChartsPanel Auto-Fetch & Failed-Key Guard ────────────────────────────────────────────────────────────

export type NatalPreviewLens = 'bazi' | 'ziwei'
export type NatalPreviewMethod = 'natal' | 'month'
export type NatalPreviewKey = `${NatalPreviewLens}:${NatalPreviewMethod}`
export type NatalFailedKeyMap = Partial<Record<NatalPreviewKey, string>>

export type NatalAutoFetchState = {
  live: boolean
  expanded: boolean
  birthReady: boolean | null
  key: NatalPreviewKey
  charts: Partial<Record<NatalPreviewKey, unknown>>
  loadingKey: NatalPreviewKey | null
  failedKeys: NatalFailedKeyMap
}

/**
 * Decide whether NatalChartsPanel's lazy-fetch effect should automatically request `key`.
 * Returns `false` when `key` already has a cached chart, is currently loading, or has failed
 * with a non-birth error (preventing an infinite POST retry loop until explicit 重试 or birth change).
 */
export function shouldAutoFetchNatalChart(state: NatalAutoFetchState): boolean {
  if (!state.live || !state.expanded || state.birthReady !== true) return false
  if (state.charts[state.key]) return false
  if (state.loadingKey === state.key) return false
  if (state.failedKeys[state.key]) return false
  return true
}

/** Remove `key` from the failed-keys map (used on explicit manual 重试). */
export function clearNatalFailedKey(
  failedKeys: NatalFailedKeyMap,
  key: NatalPreviewKey,
): NatalFailedKeyMap {
  if (!(key in failedKeys)) return failedKeys
  const next: NatalFailedKeyMap = { ...failedKeys }
  delete next[key]
  return next
}

// ── Interpretation Engine Status & Revisit Date Presets ──────────────────────────────────────────────────────

export type InterpretationStatusInfo = {
  mode: 'offline_llm' | 'local_ollama' | 'anonymized_llm' | 'local_engine'
  label: string
  detail: string
  reason: string | null
}

export function resolveInterpretationStatus(
  executor?: LensExecutorStatus | null,
): InterpretationStatusInfo {
  if (executor?.ready) {
    const active = (executor.active ?? '').trim().toLowerCase()
    if (active === 'ollama' || active === 'local_ollama') {
      return {
        mode: 'local_ollama',
        label: interpretationModeLabel('local_ollama') || '本机模型深解',
        detail: '本机环回模型已就绪，排盘后仅在本机完成深度解读',
        reason: null,
      }
    }
    if (active === 'anonymized' || active === 'anonymized_llm' || active === 'cloud_anonymized') {
      return {
        mode: 'anonymized_llm',
        label: interpretationModeLabel('anonymized_llm') || '脱敏结构深解',
        detail: '已显式开启脱敏深解，仅发送去标识排盘结构',
        reason: null,
      }
    }
    return {
      mode: 'offline_llm',
      label: interpretationModeLabel('offline_llm') || '离线深度解读',
      detail: '离线深度解读已就绪，排盘后自动衔接深解',
      reason: null,
    }
  }
  return {
    mode: 'local_engine',
    label: interpretationModeLabel('local_engine') || '本地排盘初解',
    detail: '本地排盘初解开箱即用，提交后立即成盘并冻结原文',
    reason: executor?.reason ?? null,
  }
}

export type RevisitPreset = {
  id: '3d' | '7d' | '30d'
  label: string
  date: string
}

export function buildRevisitPresets(today: string): RevisitPreset[] {
  return [
    { id: '3d', label: '3天后', date: shiftLocalDate(today, 3) },
    { id: '7d', label: '1周后', date: shiftLocalDate(today, 7) },
    { id: '30d', label: '1个月后', date: shiftLocalDate(today, 30) },
  ]
}

export function isDuZeBuGaoError(message: string | null | undefined): boolean {
  if (!message) return false
  return /渎则不告|changed_because|已经看过一次|看法已经有了|以第一次为准|再看的原因/.test(message)
}

export function filterActiveMatters(matters: readonly Matter[]): Matter[] {
  const closed = new Set(['done', 'dropped', 'merged'])
  return matters
    .filter((m) => !closed.has(m.status))
    .sort((a, b) => (b.last_activity_at ?? b.opened_at ?? 0) - (a.last_activity_at ?? a.opened_at ?? 0))
}

// ── Reading Display, Chart Summary & Due Revisit Detection ───────────────────────────────────────────────────

/** Format compact Chinese lens + method label, e.g. `八字 · 流月`, `紫微 · 紫占`, `六爻 · 起卦`. */
export function formatReadingLensMethod(
  reading: Pick<Reading, 'lens' | 'lens_name' | 'method' | 'method_label'>,
): string {
  const lensText = lensName(reading.lens) || reading.lens_name || reading.lens
  const cleanMethodLabel = reading.method_label?.trim()
  const methodText =
    cleanMethodLabel ||
    (reading.method
      ? COMPACT_METHOD_LABEL[reading.lens]?.[reading.method] ?? lensMethodName(reading.lens, reading.method)
      : '')
  return methodText ? `${lensText} · ${methodText}` : lensText
}

export function formatReadingStatusLabel(status: string): string {
  return readingStatus(status) || status
}

export type InterpretationModeBadge = {
  mode: string
  /** Full descriptive Chinese label (from shared interpretationModeLabel). */
  label: string
  /** Compact pill label distinguishing deep pathways cleanly (本机深解 / 脱敏深解 / 离线深解 / 初解). */
  shortLabel: string
  tone: 'ok' | 'accent' | 'neutral'
}

export function interpretationModeBadge(mode: string | null | undefined): InterpretationModeBadge | null {
  const clean = mode?.trim()
  if (!clean) return null
  if (clean === 'local_ollama') {
    return {
      mode: 'local_ollama',
      label: interpretationModeLabel('local_ollama') || '本机模型深解',
      shortLabel: '本机深解',
      tone: 'ok',
    }
  }
  if (clean === 'anonymized_llm') {
    return {
      mode: 'anonymized_llm',
      label: interpretationModeLabel('anonymized_llm') || '脱敏结构深解',
      shortLabel: '脱敏深解',
      tone: 'accent',
    }
  }
  if (clean === 'offline_llm') {
    return {
      mode: 'offline_llm',
      label: interpretationModeLabel('offline_llm') || '离线深度解读',
      shortLabel: '离线深解',
      tone: 'ok',
    }
  }
  if (clean === 'local_engine') {
    return {
      mode: 'local_engine',
      label: interpretationModeLabel('local_engine') || '本地排盘初解',
      shortLabel: '初解',
      tone: 'neutral',
    }
  }
  const full = interpretationModeLabel(clean) || clean
  return {
    mode: clean,
    label: full,
    shortLabel: full,
    tone: 'neutral',
  }
}

export function interpretationModeShortTag(mode: string | null | undefined): string | null {
  const clean = mode?.trim()
  if (!clean) return null
  if (clean === 'local_ollama') return '本机深解'
  if (clean === 'anonymized_llm') return '脱敏深解'
  if (clean === 'offline_llm') return '深解'
  if (clean === 'local_engine') return '初解'
  return interpretationModeLabel(clean) || clean
}

/** Pick the latest non-empty revisit note for ShareLensCardModal ("冻结原话 vs 事后回看对照"). */
export function latestRevisitNoteForShare(revisits: readonly Revisit[] | null | undefined): string | null {
  if (!revisits || revisits.length === 0) return null
  const ordered = sortRevisitsChronological(revisits)
  for (let i = ordered.length - 1; i >= 0; i--) {
    const rev = ordered[i]!
    const text = rev.text?.trim()
    if (!text) continue
    const feel = rev.feeling ? (feelingName(rev.feeling) || rev.feeling) : ''
    if (feel && text !== feel && !text.startsWith(`${feel}：`)) {
      return `${feel}：${text}`
    }
    return text
  }
  return null
}

/** Produce a calm 1-line summary tag from structured `ChartData` for reading rows & collapsed headers. */
export function summarizeChartData(chart: ChartData | null | undefined): string | null {
  if (!chart) return null
  if (chart.kind === 'liuyao') {
    if (chart.transformed?.name) return `${chart.primary.name} → ${chart.transformed.name}`
    return chart.primary.name || null
  }
  if (chart.kind === 'bazi') {
    const dm = `${chart.dayMaster.stem}${chart.dayMaster.element}`
    return chart.dayMaster.strength ? `${dm} · ${chart.dayMaster.strength}` : dm
  }
  if (chart.kind === 'ziwei') {
    const ming = chart.palaces.find((p) => p.isMing || p.branch === chart.mingBranch)
    const stars = ming?.majorStars
      .slice(0, 2)
      .map((s) => s.name)
      .join('')
    if (stars) return `命宫·${stars}`
    return chart.bureau ? `命宫·${chart.bureau}` : null
  }
  return null
}

/** Unified Chinese label for crosscheck source slots (including `ai: '模型判断'`). */
export function formatSourceSlotLabel(slot: string): string {
  return sourceSlotName(slot) || slot
}

export function revisitsForClaim(revisits: readonly Revisit[], claimIdx: number): Revisit[] {
  return revisits.filter((rv) => rv.claim_idx === claimIdx)
}

export function isClaimDue(
  claim: Reading['claims'][number],
  claimIdx: number,
  revisits: readonly Revisit[],
  today: string,
): boolean {
  if (!claim.revisit_at || !isLocalDateStr(claim.revisit_at)) return false
  if (claim.revisit_at > today) return false
  return revisitsForClaim(revisits, claimIdx).length === 0
}

export function getDueClaimIndices(
  reading: Pick<Reading, 'status' | 'claims' | 'revisits'>,
  today: string,
): number[] {
  if (reading.status !== 'done' || reading.claims.length === 0) return []
  const out: number[] = []
  for (let i = 0; i < reading.claims.length; i++) {
    if (isClaimDue(reading.claims[i]!, i, reading.revisits, today)) out.push(i)
  }
  return out
}

export function hasDueRevisit(
  reading: Pick<Reading, 'status' | 'claims' | 'revisits'>,
  today: string,
): boolean {
  return getDueClaimIndices(reading, today).length > 0
}

// ── Per-Claim Revisit, Timeline & Crosscheck Helpers ─────────────────────────────────────────────────────────

export type ClaimFeeling = 'resonant' | 'neutral' | 'not_yet'

export const CLAIM_FEELING_OPTIONS: ReadonlyArray<{ id: ClaimFeeling; label: string }> = [
  { id: 'resonant', label: '有共鸣' },
  { id: 'neutral', label: '一般' },
  { id: 'not_yet', label: '还没看出来' },
]

/** Build a schema-valid `RevisitReq` payload for a specific claim (`claim_idx`), allowing optional note. */
export function buildClaimRevisitPayload(
  claimIdx: number,
  feeling: ClaimFeeling,
  optionalNote?: string,
): { claim_idx: number; feeling: ClaimFeeling; text: string } {
  const trimmed = (optionalNote ?? '').trim()
  const fallback = CLAIM_FEELING_OPTIONS.find((o) => o.id === feeling)?.label ?? feeling
  return {
    claim_idx: claimIdx,
    feeling,
    text: trimmed || fallback,
  }
}

export function sortRevisitsChronological(revisits: readonly Revisit[]): Revisit[] {
  return [...revisits].sort((a, b) => (a.ts ?? 0) - (b.ts ?? 0) || a.id.localeCompare(b.id))
}

export function formatRevisitFeelingLabel(feeling: string | null | undefined): string {
  if (!feeling) return ''
  return feelingName(feeling) || feeling
}

export function buildLensSummaryFromReading(reading: Reading): string {
  const head = formatReadingLensMethod(reading)
  const chartSummary = summarizeChartData(reading.chart_data)
  const excerpt = stripPlainExcerpt(reading.reading ?? '', 140)
  return [head, chartSummary, excerpt].filter(Boolean).join(' · ')
}

export function buildCrosscheckPayloadFromReading(
  reading: Reading,
  input: {
    question: string
    factsSummary: string
    agreements?: string
    divergences?: string
    blindSpots?: string
  },
): CrosscheckCreateReq {
  const question = input.question.trim() || reading.question?.trim() || `${formatReadingLensMethod(reading)} 对照`
  const factsSummary = input.factsSummary.trim()
  const lensSummary = buildLensSummaryFromReading(reading)
  return {
    kind: reading.matter_id != null ? 'matter' : 'ad_hoc',
    question,
    reading_id: reading.id,
    ...(reading.matter_id != null ? { matter_id: String(reading.matter_id) } : {}),
    facts_summary: factsSummary,
    ...(lensSummary ? { lens_summary: lensSummary } : {}),
    ...(input.agreements?.trim() ? { agreements: input.agreements.trim() } : {}),
    ...(input.divergences?.trim() ? { divergences: input.divergences.trim() } : {}),
    ...(input.blindSpots?.trim() ? { blind_spots: input.blindSpots.trim() } : {}),
  }
}
