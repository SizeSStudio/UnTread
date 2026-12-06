// Pure view-model helpers for the collapsible 「今日留意」 card in ChatView (Issue #91 · US-03).
// Plain TypeScript so `node --test` executes it directly without a bundler.
// Tone & safety anchors (docs/design/00-why.md §0.4, PD-02):
// - Zero placeholder when there are no morning facts (returns null).
// - At most 1 core outlook and 1 neutral reference reading — no lists, horoscopes, or quotes.
// - All values are plain text only; callers render via React text nodes, never raw HTML.
import type { Outlook, Reading, Timer } from '../../../../../protocol/api/entities.ts'
import type { DueRevisit, MorningRes } from '../../../../../protocol/api/ledgers.ts'
import { lensMethodName, lensName } from '../../../../shared/src/w5/labels.ts'

export const MAX_MORNING_OUTLOOKS = 1
export const MAX_MORNING_READINGS = 1
const READING_EXCERPT_MAX_CHARS = 96

export const NIGHT_CAT_ZH: Readonly<Record<string, string>> = {
  ask: '等你确认',
  approval: '审批',
  owner_followup: '跟进提醒',
  due_ask: '到期事项',
  alert_security: '安全提醒',
  alert_ops: '运行提醒',
  task: '任务待看',
  task_end: '任务结束',
  agent_followup: '回看提醒',
  notice: '通知',
  morning: '早报',
  tidy: '整理',
  fyi: '知道就好',
  suggestion: '建议',
  reflect: '复盘',
  wait: '等你回',
}

export function nightCatLabel(cat: string): string {
  return NIGHT_CAT_ZH[cat] ?? cat
}

/** Format an epoch ms timestamp as 24-hour local HH:MM for today's reminders. */
export function formatMorningClock(ms: number): string {
  if (!Number.isFinite(ms)) return '--:--'
  const d = new Date(ms)
  if (Number.isNaN(d.getTime())) return '--:--'
  const hh = String(d.getHours()).padStart(2, '0')
  const mm = String(d.getMinutes()).padStart(2, '0')
  return `${hh}:${mm}`
}

/**
 * Extract one concise, plain-text sentence from an untrusted text/markdown block.
 * Strips simple markdown markers without parsing HTML.
 */
export function firstPlainSentence(raw: string | null | undefined, maxLen = READING_EXCERPT_MAX_CHARS): string | null {
  if (!raw) return null
  const lines = raw
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0)
  if (lines.length === 0) return null

  const bodyLines = lines.filter((line) => !/^#{1,6}\s+/.test(line))
  const chosen = (bodyLines.length > 0 ? bodyLines[0]! : lines[0]!)
    .replace(/^#{1,6}\s+/, '')
    .replace(/^>\s*/, '')
    .replace(/^[-*•]\s+/, '')
    .replace(/^\d+\.\s+/, '')
    .replace(/(\*\*|__|`)([^`]*?)\1/g, '$2')
    .replace(/\*\*|__|`/g, '')
    .replace(/\s+/g, ' ')
    .trim()

  if (!chosen) return null

  const zhEnd = chosen.search(/[。！？]/)
  if (zhEnd >= 0 && zhEnd + 1 <= maxLen) {
    return chosen.slice(0, zhEnd + 1).trim()
  }
  const enMatch = /[.!?](?:\s|$)/.exec(chosen)
  if (enMatch && enMatch.index + 1 <= maxLen) {
    return chosen.slice(0, enMatch.index + 1).trim()
  }
  if (chosen.length > maxLen) {
    return `${chosen.slice(0, Math.max(1, maxLen - 1)).trimEnd()}…`
  }
  return chosen
}

export interface MorningTimerItem {
  id: string
  dueAt: number
  timeLabel: string
  note: string
}

export interface MorningOutlookItem {
  id: string
  text: string
  lookFor: string | null
  period: string
}

export interface MorningReadingItem {
  id: string
  sourceName: string
  excerpt: string
}

export interface MorningDueRevisitItem {
  readingId: string
  lensLabel: string
  methodLabel: string
  question: string | null
  claimIdx: number
  claim: string
  revisitAt: string
  lookFor: string | null
  frozenHashShort: string | null
}

export interface MorningBadge {
  key: string
  label: string
  count: number
}

export interface MorningViewModel {
  date: string
  timers: MorningTimerItem[]
  /** Strictly at most 1 core outlook (outlooks[0] with non-empty text). */
  outlook: MorningOutlookItem | null
  /** Strictly at most 1 neutral reference perspective (readings[0] with usable text). */
  reading: MorningReadingItem | null
  /** Frozen readings whose revisit_at date has arrived or passed. */
  dueRevisits: MorningDueRevisitItem[]
  easeLine: string | null
  badges: MorningBadge[]
  summaryParts: string[]
  summaryText: string
}

/** Pick strictly at most 1 non-empty outlook from today's list. */
export function pickPrimaryOutlook(outlooks: readonly Outlook[]): MorningOutlookItem | null {
  for (const item of outlooks) {
    const text = item.text.trim()
    if (!text) continue
    const lookFor = item.look_for?.trim() || null
    return {
      id: item.id,
      text,
      lookFor,
      period: item.period,
    }
  }
  return null
}

/** Pick strictly at most 1 usable reading as a neutral, non-deterministic reference sentence. */
export function pickPrimaryReading(readings: readonly Reading[]): MorningReadingItem | null {
  for (const item of readings) {
    if (item.status === 'failed') continue
    const candidate =
      firstPlainSentence(item.reading) ??
      item.notice.map((n) => firstPlainSentence(n)).find((s): s is string => Boolean(s)) ??
      item.claims.map((c) => firstPlainSentence(c.claim)).find((s): s is string => Boolean(s)) ??
      null
    if (!candidate) continue
    const sourceName = item.lens_name?.trim() || (item.lens === 'agent' ? '事实视角' : item.lens.trim() || '未标注来源')
    return {
      id: item.id,
      sourceName,
      excerpt: candidate,
    }
  }
  return null
}

function normalizeTimers(timers: readonly Timer[]): MorningTimerItem[] {
  return [...timers]
    .sort((a, b) => a.due_at - b.due_at)
    .map((t) => ({
      id: t.id,
      dueAt: t.due_at,
      timeLabel: formatMorningClock(t.due_at),
      note: t.note?.trim() || '到点再看一眼',
    }))
}

function normalizeDueRevisits(items: readonly DueRevisit[]): MorningDueRevisitItem[] {
  const out: MorningDueRevisitItem[] = []
  for (const item of items) {
    const claim = item.claim.trim()
    if (!item.reading_id || !claim) continue
    const hash = item.frozen_hash?.trim()
    out.push({
      readingId: item.reading_id,
      lensLabel: lensName(item.lens) || item.lens || '视角',
      methodLabel: lensMethodName(item.lens, item.method) || item.method || '',
      question: item.question?.trim() || null,
      claimIdx: item.claim_idx,
      claim,
      revisitAt: item.revisit_at.trim(),
      lookFor: item.look_for?.trim() || null,
      frozenHashShort: hash ? hash.slice(0, 8) : null,
    })
  }
  return out.sort((a, b) => a.revisitAt.localeCompare(b.revisitAt))
}

/**
 * Build the restrained view model for 「今日留意」.
 * Returns null when there are no morning facts so ChatView renders zero placeholder.
 */
export function buildMorningViewModel(data: MorningRes | null | undefined): MorningViewModel | null {
  if (!data) return null

  const timers = normalizeTimers(data.timers ?? [])
  const outlook = pickPrimaryOutlook(data.outlooks ?? [])
  const reading = pickPrimaryReading(data.readings ?? [])
  const dueRevisits = normalizeDueRevisits(data.due_revisits ?? [])
  const easeLine = data.ease_line?.trim() || null

  const nightRows = (data.night ?? []).filter((row) => row.n > 0)
  const nightTotal = nightRows.reduce((sum, row) => sum + row.n, 0)
  const fyi = Math.max(0, data.fyi ?? 0)
  const tidyPending = Math.max(0, data.tidy_pending ?? 0)
  const suggestionsNew = Math.max(0, data.suggestions_new ?? 0)

  const hasAnyFact =
    timers.length > 0 ||
    outlook !== null ||
    reading !== null ||
    dueRevisits.length > 0 ||
    nightTotal > 0 ||
    fyi > 0 ||
    tidyPending > 0 ||
    suggestionsNew > 0 ||
    easeLine !== null

  if (!hasAnyFact) return null

  const badges: MorningBadge[] = []
  for (const row of nightRows) {
    badges.push({
      key: `night:${row.cat}`,
      label: `夜里 · ${nightCatLabel(row.cat)}`,
      count: row.n,
    })
  }
  if (fyi > 0) badges.push({ key: 'fyi', label: '知道就好', count: fyi })
  if (tidyPending > 0) badges.push({ key: 'tidy', label: '待整理', count: tidyPending })
  if (suggestionsNew > 0) badges.push({ key: 'suggestions', label: '新建议', count: suggestionsNew })

  const summaryParts: string[] = []
  if (timers.length > 0) summaryParts.push(`今日提醒 ${timers.length}`)
  if (dueRevisits.length > 0) summaryParts.push(`到期回看 ${dueRevisits.length}`)
  if (outlook) summaryParts.push('留意 1')
  if (reading) summaryParts.push('参考视角 1')
  if (nightTotal > 0) summaryParts.push(`夜里 ${nightTotal}`)
  if (fyi > 0) summaryParts.push(`知悉 ${fyi}`)
  if (tidyPending > 0) summaryParts.push(`待整理 ${tidyPending}`)
  if (suggestionsNew > 0) summaryParts.push(`新建议 ${suggestionsNew}`)
  if (summaryParts.length === 0 && easeLine) summaryParts.push('省心中')

  return {
    date: data.date,
    timers,
    outlook,
    reading,
    dueRevisits,
    easeLine,
    badges,
    summaryParts,
    summaryText: summaryParts.join(' · '),
  }
}

export function hasMorningContent(data: MorningRes | null | undefined): boolean {
  return buildMorningViewModel(data) !== null
}
