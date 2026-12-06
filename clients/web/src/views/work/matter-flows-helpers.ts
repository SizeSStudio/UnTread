// Pure TypeScript helpers for Matter Launch Wizard ("起局向导") & Matter Closure Review ("事收复盘") (Issue #286).
// Zero React/CSS imports so Node 24 tests exercise all selection, extraction, and payload rules directly.
import type { Event, Matter, Outlook, Reading } from '../../../../../protocol/api/entities.ts'
import type {
  MatterCreateReq,
  MatterReviewReq,
  ReadingAskReq,
  TimelineItem,
} from '../../../../../protocol/api/ledgers.ts'
import { buildRevisitPresets, type CastMethodId, type RevisitPreset } from '../reflect/lens-reflect-helpers.ts'

// ── Launch Wizard ("起局向导") Constants & Types ──────────────────────────────────────────────────────────────

export type LaunchLensPresetId = 'liuyao:cast' | 'ziwei:zhanbu' | 'bazi:month'

export type LaunchLensPreset = {
  id: LaunchLensPresetId
  lens: 'liuyao' | 'ziwei' | 'bazi'
  method: 'cast' | 'zhanbu' | 'month'
  label: string
  hint: string
  needsBirth: boolean
}

export const LAUNCH_LENS_PRESETS: readonly LaunchLensPreset[] = [
  {
    id: 'liuyao:cast',
    lens: 'liuyao',
    method: 'cast',
    label: '六爻起卦',
    hint: '就这件事当下起念成卦，无需生辰',
    needsBirth: false,
  },
  {
    id: 'ziwei:zhanbu',
    lens: 'ziwei',
    method: 'zhanbu',
    label: '紫微占卜',
    hint: '以起念时刻排紫占事盘，无需生辰',
    needsBirth: false,
  },
  {
    id: 'bazi:month',
    lens: 'bazi',
    method: 'month',
    label: '八字流月',
    hint: '对照当月干支节律，需已填生辰',
    needsBirth: true,
  },
] as const

export const LAUNCH_CAST_METHODS: readonly { id: CastMethodId; label: string }[] = [
  { id: 'coins', label: '三钱法' },
  { id: 'dayan', label: '大衍筮法' },
  { id: 'time', label: '时间起卦' },
] as const

export type MatterLaunchDraft = {
  title: string
  domain: 'work' | 'personal'
  intention: string
  direction: string
  close_condition: string
  parent_id?: number
  /** Step 3 opt-in toggle: strictly false by default (绝不强迫). */
  attachLens: boolean
  lensPreset: LaunchLensPresetId
  castMethod: CastMethodId
  lensQuestion: string
  revisitAt: string
}

export function createDefaultLaunchDraft(overrides: Partial<MatterLaunchDraft> = {}): MatterLaunchDraft {
  return {
    title: '',
    domain: 'work',
    intention: '',
    direction: '',
    close_condition: '',
    attachLens: false,
    lensPreset: 'liuyao:cast',
    castMethod: 'coins',
    lensQuestion: '',
    revisitAt: '',
    ...overrides,
  }
}

export function buildLaunchRevisitPresets(today: string): RevisitPreset[] {
  return buildRevisitPresets(today)
}

export function formatOutlookHorizonCue(horizon: string): string {
  if (horizon === 'month') return '本月节律'
  if (horizon === 'week') return '本周节律'
  if (horizon === 'day') return '今日节律'
  return horizon
}

/**
 * Select up to `maxCount` (default 2) calm current-period cues from month/week outlooks.
 * Month cues come first, then week cues (newest first within each horizon), deduplicated by id/text.
 */
export function selectRelevantPeriodOutlooks(
  outlooks: readonly Outlook[],
  maxCount = 2,
): Outlook[] {
  const rank = (h: string): number => (h === 'month' ? 0 : h === 'week' ? 1 : 99)
  const candidates = outlooks.filter((o) => rank(o.horizon) < 99 && o.text.trim().length > 0)
  const sorted = [...candidates].sort((a, b) => {
    const ra = rank(a.horizon)
    const rb = rank(b.horizon)
    if (ra !== rb) return ra - rb
    return (b.ts ?? 0) - (a.ts ?? 0) || b.id.localeCompare(a.id)
  })
  const seen = new Set<string>()
  const picked: Outlook[] = []
  for (const o of sorted) {
    const key = `${o.horizon}:${o.text.trim()}`
    if (seen.has(key)) continue
    seen.add(key)
    picked.push(o)
    if (picked.length >= maxCount) break
  }
  return picked
}

/** Merge store outlooks and fresh GET /api/v1/outlooks results without duplicates. */
export function mergeOutlooks(
  primary: readonly Outlook[] | null | undefined,
  secondary: readonly Outlook[] | null | undefined,
): Outlook[] {
  const byId = new Map<string, Outlook>()
  for (const item of secondary ?? []) byId.set(item.id, item)
  for (const item of primary ?? []) byId.set(item.id, item)
  return [...byId.values()]
}

/** Build a schema-valid `MatterCreateReq` from Launch Wizard state (returns null if title is blank). */
export function buildMatterCreatePayload(draft: MatterLaunchDraft): MatterCreateReq | null {
  const title = draft.title.trim().slice(0, 60)
  if (!title) return null
  const intention = draft.intention.trim()
  const direction = draft.direction.trim()
  const closeCondition = draft.close_condition.trim()
  return {
    title,
    domain: draft.domain,
    ...(draft.parent_id != null && Number.isInteger(draft.parent_id) && draft.parent_id > 0
      ? { parent_id: draft.parent_id }
      : {}),
    ...(intention ? { intention } : {}),
    ...(direction ? { direction } : {}),
    ...(closeCondition ? { close_condition: closeCondition } : {}),
  }
}

/** Build a schema-valid `ReadingAskReq` when Step 3 optional lens reading is opted in; otherwise null. */
export function buildLaunchReadingPayload(
  draft: MatterLaunchDraft,
  matterId: number,
): ReadingAskReq | null {
  if (!draft.attachLens) return null
  if (!Number.isInteger(matterId) || matterId <= 0) return null
  const preset = LAUNCH_LENS_PRESETS.find((p) => p.id === draft.lensPreset) ?? LAUNCH_LENS_PRESETS[0]!
  const customQ = draft.lensQuestion.trim()
  const fallbackTitle = draft.title.trim()
  const fallbackIntention = draft.intention.trim()
  const question = (
    customQ ||
    (fallbackIntention ? `关于「${fallbackTitle}」：${fallbackIntention}` : `关于「${fallbackTitle}」的当下视角参考`)
  ).slice(0, 1000)
  if (!question) return null

  const revisitAt = draft.revisitAt.trim()
  return {
    lens: preset.lens,
    method: preset.method,
    ...(preset.id === 'liuyao:cast' ? { cast_method: draft.castMethod } : {}),
    question,
    horizon: preset.id === 'bazi:month' ? 'month' : 'matter',
    matter_id: matterId,
    ...(revisitAt ? { revisit_at: revisitAt } : {}),
    mode: 'auto',
  }
}

export function extractCreatedMatter(body: unknown): Matter | null {
  if (!body || typeof body !== 'object') return null
  const m = (body as { matter?: unknown }).matter
  if (!m || typeof m !== 'object') return null
  if (typeof (m as { id?: unknown }).id !== 'string') return null
  return m as Matter
}

export function extractCreatedReading(body: unknown): Reading | null {
  if (!body || typeof body !== 'object') return null
  const r = (body as { reading?: unknown }).reading
  if (!r || typeof r !== 'object') return null
  if (typeof (r as { id?: unknown }).id !== 'string') return null
  return r as Reading
}

// ── Closure Review ("事收复盘") Constants & Helpers ───────────────────────────────────────────────────────────

export type ClosureFeelingId = '有收获' | '平静放下' | '还有余味'

export const CLOSURE_FEELING_OPTIONS: readonly { id: ClosureFeelingId; key: string; label: string }[] = [
  { id: '有收获', key: 'gain', label: '有收获' },
  { id: '平静放下', key: 'peace', label: '平静放下' },
  { id: '还有余味', key: 'linger', label: '还有余味' },
] as const

export const CLOSURE_REFLECTION_PROMPTS: readonly string[] = [
  '回头看，你的发心变过吗？',
  '那个节点，你心里是什么感觉？',
] as const

export type ClosureActionKind = 'archive' | 'deep_chat' | 'quick_done'

/**
 * Extract a named `## <section>` block from a matter markdown page (`matters/<id>.md`),
 * stripping internal `- [MM-DD HH:MM][src=...]` line prefixes into calm readable lines.
 */
export function extractMatterSection(
  markdown: string | null | undefined,
  sectionHeading: string,
): string {
  if (!markdown || !sectionHeading.trim()) return ''
  const target = `## ${sectionHeading.trim()}`
  const lines = markdown.replace(/\r\n/g, '\n').split('\n')
  const startIdx = lines.findIndex((line) => line.trim() === target)
  if (startIdx < 0) return ''

  const collected: string[] = []
  for (let i = startIdx + 1; i < lines.length; i++) {
    const raw = lines[i]!
    if (/^##\s+/.test(raw.trim())) break
    const cleaned = raw
      .trim()
      .replace(/^-\s*\[[^\]]*\]\s*(?:\[src=[^\]]*\])?\s*/, '')
      .replace(/^-\s+/, '')
      .trim()
    if (cleaned) collected.push(cleaned)
  }
  return collected.join('\n')
}

/**
 * Collect frozen / completed readings linked to `matterId` (or any child matter id),
 * deduplicated by id and ordered chronologically so "当时怎么看的" reads naturally from start to end.
 */
export function selectMatterFrozenReadings(
  readings: readonly Reading[],
  matterId: number | string,
  childMatterIds: readonly number[] = [],
): Reading[] {
  const num = Number(matterId)
  const family = new Set<number>()
  if (Number.isFinite(num) && num > 0) family.add(num)
  for (const cid of childMatterIds) {
    if (Number.isFinite(cid) && cid > 0) family.add(cid)
  }
  const periodTags = new Set<string>([...family].map((id) => `matter:${id}`))

  const byId = new Map<string, Reading>()
  for (const r of readings) {
    const matchesMatter =
      (r.matter_id != null && family.has(r.matter_id)) ||
      (r.period != null && periodTags.has(r.period))
    if (!matchesMatter) continue
    const hasFrozenContent =
      r.status === 'done' || Boolean(r.frozen_hash) || Boolean(r.chart_data) || Boolean(r.reading?.trim())
    if (!hasFrozenContent) continue
    const prev = byId.get(r.id)
    if (!prev || (r.done_at ?? r.ts) >= (prev.done_at ?? prev.ts)) {
      byId.set(r.id, r)
    }
  }

  return [...byId.values()].sort((a, b) => (a.ts ?? 0) - (b.ts ?? 0) || a.id.localeCompare(b.id))
}

/** Merge two reading lists (e.g. GET /api/v1/readings?matter_id= + live store) before filtering. */
export function mergeReadings(
  primary: readonly Reading[] | null | undefined,
  secondary: readonly Reading[] | null | undefined,
): Reading[] {
  const byId = new Map<string, Reading>()
  for (const r of secondary ?? []) byId.set(r.id, r)
  for (const r of primary ?? []) byId.set(r.id, r)
  return [...byId.values()]
}

/**
 * Build a concise, calm factual summary from recent matter timeline items, events, and notes
 * for display in the right column ("真实发生") and as `facts` in `submitMatterReview`.
 */
export function buildRecentFactsSummary(input: {
  timelineItems?: readonly Pick<TimelineItem, 'title' | 'summary' | 'ts'>[]
  events?: readonly Pick<Event, 'summary' | 'actor' | 'ts'>[]
  notes?: readonly { text: string; ts?: number }[]
  maxItems?: number
}): string {
  const maxItems = input.maxItems ?? 5
  const entries: { ts: number; line: string }[] = []

  for (const it of input.timelineItems ?? []) {
    const title = it.title?.trim() ?? ''
    const summary = it.summary?.trim() ?? ''
    const line = summary && summary !== title ? `${title}：${summary}` : title || summary
    if (line) entries.push({ ts: it.ts ?? 0, line: line.replace(/\s+/g, ' ').slice(0, 140) })
  }
  for (const ev of input.events ?? []) {
    const summary = ev.summary?.trim()
    if (!summary) continue
    const actorPrefix = ev.actor?.trim() ? `${ev.actor.trim()}：` : ''
    entries.push({ ts: ev.ts ?? 0, line: `${actorPrefix}${summary}`.replace(/\s+/g, ' ').slice(0, 140) })
  }
  for (const n of input.notes ?? []) {
    const text = n.text?.trim()
    if (!text) continue
    entries.push({ ts: n.ts ?? 0, line: text.replace(/\s+/g, ' ').slice(0, 140) })
  }

  entries.sort((a, b) => b.ts - a.ts)
  const seen = new Set<string>()
  const lines: string[] = []
  for (const e of entries) {
    if (seen.has(e.line)) continue
    seen.add(e.line)
    lines.push(`- ${e.line}`)
    if (lines.length >= maxItems) break
  }
  return lines.join('\n')
}

/**
 * Build the `MatterReviewReq` payload for all 3 MatterClosureDrawer actions:
 * - `'archive'` (`落档收尾复盘`): `{ status: 'done', owner_words?, feeling?, facts? }`
 * - `'deep_chat'` (`进主对话深聊复盘`): `{ status: 'done', owner_words?, feeling?, facts?, queue_chat: true }`
 * - `'quick_done'` (`直接标完，暂不复盘`): `{ status: 'done' }`
 */
export function buildMatterReviewPayload(
  action: ClosureActionKind,
  input: { ownerWords?: string; feeling?: string; facts?: string } = {},
): MatterReviewReq {
  if (action === 'quick_done') {
    return { status: 'done' }
  }
  const ownerWords = input.ownerWords?.trim() ?? ''
  const feeling = input.feeling?.trim() ?? ''
  const facts = input.facts?.trim() ?? ''
  return {
    status: 'done',
    ...(ownerWords ? { owner_words: ownerWords } : {}),
    ...(feeling ? { feeling } : {}),
    ...(facts ? { facts } : {}),
    ...(action === 'deep_chat' ? { queue_chat: true } : {}),
  }
}
