import { useEffect, useMemo, useState } from 'react'
import type { Node } from '../../../../../../protocol/api/entities.ts'
import type { UsageRes } from '../../../../../../protocol/api/itself.ts'
import { agentProbesOf, nodeStatusText, quotaLines } from '../../../../../shared/src/task/status.ts'
import { SegmentedControl, SettingsSection, StatusPill } from '../../../components/ui.tsx'
import { store } from '../../../conn/client.ts'
import { Icon } from '../../../lib/icons.tsx'
import { localDateStr, useHubGet } from '../../../lib/workbench.ts'
import { useList } from '../../../store/hooks.ts'

export type UsageWindowDays = '7' | '14' | '30'

type DailyBucket = {
  date: string
  shortLabel: string
  cost: number
  calls: number
  inputTokens: number
  outputTokens: number
  cacheRead: number
  unpriced: number
}

type QuotaWindowView = {
  key: string
  label: string
  usedPct: number | null
  leftText: string | null
  resetText: string
  elapsedTickPct: number | null
}

type CliQuotaCard = {
  key: string
  agentKey: string
  title: string
  plan: string | null
  nodeId: string
  nodeName: string
  nodeStatus: string
  version: string | null
  windows: QuotaWindowView[]
  fallbackLine: string | null
  problemText: string | null
}

type NodeProbeNote = {
  key: string
  title: string
  version: string | null
  nodeName: string
  nodeStatus: string
  available: boolean
  reason: string | null
}

const HOUR_MS = 3_600_000
const DAY_MS = 24 * HOUR_MS

const CLI_DISPLAY_NAMES: Readonly<Record<string, string>> = {
  claude: 'Claude Code',
  codex: 'Codex',
  agy: 'Antigravity',
  antigravity: 'Antigravity',
  pi: 'Pi',
  gemini: 'Gemini CLI',
  opencode: 'OpenCode',
}

function cliLabel(kind: string): string {
  const lower = kind.toLowerCase()
  return CLI_DISPLAY_NAMES[lower] ?? kind
}

function fmtTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}K`
  return String(Math.round(n))
}

function fmtUsd(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '$0.00'
  if (n >= 100) return `$${n.toFixed(1)}`
  if (n >= 1) return `$${n.toFixed(2)}`
  return `$${n.toFixed(3)}`
}

function parseTimestampMs(raw: unknown): number | null {
  if (typeof raw === 'number' && Number.isFinite(raw) && raw > 0) {
    return raw < 1e11 ? raw * 1000 : raw
  }
  if (typeof raw === 'string' && raw.trim()) {
    const parsed = Date.parse(raw)
    if (Number.isFinite(parsed) && parsed > 0) return parsed
  }
  return null
}

function parseUsedPct(rec: Record<string, unknown>): { usedPct: number | null; leftText: string | null } {
  const directUsed = rec.used_pct ?? rec.usedPct ?? rec.used ?? rec.pct
  if (typeof directUsed === 'number' && Number.isFinite(directUsed)) {
    const val = directUsed > 0 && directUsed <= 1 && rec.used === directUsed ? directUsed * 100 : directUsed
    return { usedPct: Math.min(100, Math.max(0, val)), leftText: null }
  }
  const left = rec.left ?? rec.remaining ?? rec.remaining_pct
  if (typeof left === 'number' && Number.isFinite(left)) {
    const leftPct = left >= 0 && left <= 100 ? left : null
    if (leftPct !== null) {
      return { usedPct: Math.min(100, Math.max(0, 100 - leftPct)), leftText: `剩 ${Math.round(leftPct)}%` }
    }
    return { usedPct: null, leftText: `剩 ${left}` }
  }
  if (typeof left === 'string' && left.trim()) {
    const s = left.trim()
    const pctMatch = /^(\d+(?:\.\d+)?)\s*%$/.exec(s)
    if (pctMatch) {
      const leftPct = Math.min(100, Math.max(0, Number(pctMatch[1])))
      return { usedPct: Math.min(100, Math.max(0, 100 - leftPct)), leftText: `剩 ${Math.round(leftPct)}%` }
    }
    const fracMatch = /^(\d+(?:\.\d+)?)\s*\/\s*(\d+(?:\.\d+)?)$/.exec(s)
    if (fracMatch) {
      const rem = Number(fracMatch[1])
      const total = Number(fracMatch[2])
      if (total > 0) {
        const leftPct = Math.min(100, Math.max(0, (rem / total) * 100))
        return { usedPct: Math.min(100, Math.max(0, 100 - leftPct)), leftText: `剩 ${s}` }
      }
    }
    return { usedPct: null, leftText: s.slice(0, 32) }
  }
  return { usedPct: null, leftText: null }
}

function inferWindowDurationMs(rec: Record<string, unknown>, label: string, resetsAtMs: number | null, nowMs: number): number | null {
  const durMs = rec.duration_ms ?? rec.durationMs ?? rec.window_ms ?? rec.windowMs
  if (typeof durMs === 'number' && Number.isFinite(durMs) && durMs > 0) return durMs
  const durSec = rec.duration_seconds ?? rec.durationSeconds ?? rec.window_seconds
  if (typeof durSec === 'number' && Number.isFinite(durSec) && durSec > 0) return durSec * 1000

  const tag = `${String(rec.kind ?? '')} ${String(rec.id ?? '')} ${label}`.toLowerCase()
  if (/\b5h\b|5\s*hour|5\s*小时/.test(tag)) return 5 * HOUR_MS
  if (/\b24h\b|\b1d\b|daily|每日|日窗口/.test(tag)) return DAY_MS
  if (/\b7d\b|weekly|week|周窗口|每周/.test(tag)) return 7 * DAY_MS
  if (/\b30d\b|monthly|month|月窗口|每月/.test(tag)) return 30 * DAY_MS

  if (resetsAtMs !== null && resetsAtMs > nowMs) {
    const diff = resetsAtMs - nowMs
    if (diff <= 5 * HOUR_MS) return 5 * HOUR_MS
    if (diff <= DAY_MS) return DAY_MS
    if (diff <= 7 * DAY_MS) return 7 * DAY_MS
    if (diff <= 31 * DAY_MS) return 30 * DAY_MS
  }
  return null
}

function computeElapsedTickPct(resetsAtMs: number | null, durationMs: number | null, nowMs: number): number | null {
  if (resetsAtMs === null || durationMs === null || durationMs <= 0) return null
  const pct = (1 - (resetsAtMs - nowMs) / durationMs) * 100
  if (!Number.isFinite(pct) || pct < 0 || pct > 100) return null
  return Math.min(100, Math.max(0, pct))
}

function formatResetCountdown(resetsAtMs: number | null, nowMs: number): string {
  if (resetsAtMs === null) return ''
  const diffMs = resetsAtMs - nowMs
  if (diffMs <= 0) return '即将重置'
  const minsTotal = Math.floor(diffMs / 60_000)
  if (minsTotal < 1) return '<1m 后重置'
  const days = Math.floor(minsTotal / 1440)
  const hours = Math.floor((minsTotal % 1440) / 60)
  const mins = minsTotal % 60
  if (days > 0) return hours > 0 ? `${days}d ${hours}h 后重置` : `${days}d 后重置`
  if (hours > 0) return mins > 0 ? `${hours}h ${mins}m 后重置` : `${hours}h 后重置`
  return `${mins}m 后重置`
}

function quotaToneColors(usedPct: number): { bar: string; text: string } {
  if (usedPct >= 90) return { bar: 'bg-[var(--status-danger)]', text: 'text-[var(--status-danger)]' }
  if (usedPct >= 65) return { bar: 'bg-[var(--status-warn)]', text: 'text-[var(--status-warn)]' }
  if (usedPct < 30) return { bar: 'bg-[var(--status-ok)]', text: 'text-[var(--status-ok)]' }
  return { bar: 'bg-[var(--accent)]', text: 'text-[var(--accent)]' }
}

function normalizeQuotaWindows(raw: unknown, nowMs: number): {
  plan: string | null
  problemText: string | null
  windows: QuotaWindowView[]
} {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return { plan: null, problemText: null, windows: [] }
  }
  const rec = raw as Record<string, unknown>
  const plan = typeof rec.plan === 'string' && rec.plan.trim() ? rec.plan.trim().slice(0, 40) : null
  const problemText =
    typeof rec.error === 'string' && rec.error.trim()
      ? rec.error.trim().slice(0, 120)
      : rec.state === 'expired'
        ? '订阅登录已过期，请在该节点重新登录 CLI'
        : rec.state === 'signed_out'
          ? '未登录订阅账号'
          : null

  const windows: QuotaWindowView[] = []
  if (Array.isArray(rec.windows) && rec.windows.length > 0) {
    for (let i = 0; i < rec.windows.length; i++) {
      const item = rec.windows[i]
      if (!item || typeof item !== 'object' || Array.isArray(item)) continue
      const w = item as Record<string, unknown>
      const label =
        typeof w.label === 'string' && w.label.trim()
          ? w.label.trim().slice(0, 40)
          : typeof w.kind === 'string' && w.kind.trim()
            ? w.kind.trim().slice(0, 32)
            : typeof w.id === 'string' && w.id.trim()
              ? w.id.trim().slice(0, 32)
              : `窗口 ${i + 1}`
      const { usedPct, leftText } = parseUsedPct(w)
      const resetsAtMs = parseTimestampMs(w.resets_at ?? w.resetsAt)
      const durationMs = inferWindowDurationMs(w, label, resetsAtMs, nowMs)
      windows.push({
        key: `${String(w.id ?? w.kind ?? i)}`,
        label,
        usedPct,
        leftText,
        resetText: formatResetCountdown(resetsAtMs, nowMs),
        elapsedTickPct: computeElapsedTickPct(resetsAtMs, durationMs, nowMs),
      })
    }
  } else {
    const { usedPct, leftText } = parseUsedPct(rec)
    const resetsAtMs = parseTimestampMs(rec.resets_at ?? rec.resetsAt)
    if (usedPct !== null || leftText !== null || resetsAtMs !== null) {
      const label =
        typeof rec.window_label === 'string' && rec.window_label.trim()
          ? rec.window_label.trim().slice(0, 32)
          : typeof rec.window === 'string' && rec.window.trim()
            ? rec.window.trim().slice(0, 32)
            : '当前订阅窗口'
      const durationMs = inferWindowDurationMs(rec, label, resetsAtMs, nowMs)
      windows.push({
        key: 'default',
        label,
        usedPct,
        leftText,
        resetText: formatResetCountdown(resetsAtMs, nowMs),
        elapsedTickPct: computeElapsedTickPct(resetsAtMs, durationMs, nowMs),
      })
    }
  }

  return { plan, problemText, windows }
}

/**
 * Usage Trends, Model Cost Breakdown & CLI Subscription Quota Cards.
 * - 7d / 14d / 30d window switcher (`GET /api/v1/usage?days=...`)
 * - Pure SVG/CSS daily spend mini bar chart matching UnTread's porcelain/indigo tokens
 * - Model cost breakdown & source split
 * - Per-CLI subscription quota cards with progress bar, vertical elapsed-time tick marker, reset countdown & node host label
 */
export function UsageQuotaSection({ reloadSignal = 0 }: { reloadSignal?: number }) {
  const [windowDays, setWindowDays] = useState<UsageWindowDays>('14')
  const [chartMetric, setChartMetric] = useState<'cost' | 'tokens'>('cost')
  const [activeDayIdx, setActiveDayIdx] = useState<number | null>(null)
  const [nowMs, setNowMs] = useState(() => Date.now())

  const { data: usage, loading: usageLoading, reload: reloadUsage } = useHubGet<UsageRes>('/api/v1/usage', {
    days: windowDays,
  })
  const nodeRecs = useList(store, 'node')

  useEffect(() => {
    if (reloadSignal > 0) reloadUsage()
  }, [reloadSignal, reloadUsage])

  // Refresh reset countdowns and elapsed-time ticks every 30s
  useEffect(() => {
    const timer = window.setInterval(() => setNowMs(Date.now()), 30_000)
    return () => window.clearInterval(timer)
  }, [])

  // Build contiguous N-day calendar series from usage.days
  const dailyBuckets: DailyBucket[] = useMemo(() => {
    const span = Number(windowDays)
    const map = new Map<string, DailyBucket>()
    for (let i = span - 1; i >= 0; i--) {
      const date = localDateStr(-i)
      map.set(date, {
        date,
        shortLabel: date.slice(5),
        cost: 0,
        calls: 0,
        inputTokens: 0,
        outputTokens: 0,
        cacheRead: 0,
        unpriced: 0,
      })
    }
    for (const row of usage?.days ?? []) {
      const existing = map.get(row.date)
      if (!existing) continue
      existing.cost += row.cost
      existing.calls += row.calls
      existing.inputTokens += row.input_tokens
      existing.outputTokens += row.output_tokens
      existing.cacheRead += row.cache_read
      existing.unpriced += row.unpriced
    }
    return [...map.values()]
  }, [usage?.days, windowDays])

  const totals = useMemo(() => {
    let cost = 0
    let calls = 0
    let inputTokens = 0
    let outputTokens = 0
    let cacheRead = 0
    let unpriced = 0
    for (const d of dailyBuckets) {
      cost += d.cost
      calls += d.calls
      inputTokens += d.inputTokens
      outputTokens += d.outputTokens
      cacheRead += d.cacheRead
      unpriced += d.unpriced
    }
    return {
      cost,
      calls,
      inputTokens,
      outputTokens,
      totalTokens: inputTokens + outputTokens,
      cacheRead,
      unpriced,
      avgDailyCost: dailyBuckets.length > 0 ? cost / dailyBuckets.length : 0,
    }
  }, [dailyBuckets])

  const maxBarVal = useMemo(() => {
    const vals = dailyBuckets.map((b) => (chartMetric === 'cost' ? b.cost : b.inputTokens + b.outputTokens))
    return Math.max(chartMetric === 'cost' ? 0.001 : 1, ...vals)
  }, [dailyBuckets, chartMetric])

  const selectedDay =
    activeDayIdx !== null && activeDayIdx >= 0 && activeDayIdx < dailyBuckets.length
      ? dailyBuckets[activeDayIdx]!
      : dailyBuckets[dailyBuckets.length - 1] ?? null

  const topModels = useMemo(() => {
    if (!usage?.by_model) return []
    const entries = Object.entries(usage.by_model)
      .sort((a, b) => b[1].cost - a[1].cost || (b[1].input_tokens + b[1].output_tokens) - (a[1].input_tokens + a[1].output_tokens))
      .slice(0, 10)
    const maxCost = Math.max(0.0001, ...entries.map(([, s]) => s.cost))
    const maxTok = Math.max(1, ...entries.map(([, s]) => s.input_tokens + s.output_tokens))
    return entries.map(([model, sum]) => {
      const totalTok = sum.input_tokens + sum.output_tokens
      const pct = sum.cost > 0 ? Math.max(4, Math.round((sum.cost / maxCost) * 100)) : Math.max(4, Math.round((totalTok / maxTok) * 100))
      return { model, sum, totalTok, pct }
    })
  }, [usage?.by_model])

  const sourceEntries = useMemo(() => {
    if (!usage?.by_source) return []
    return Object.entries(usage.by_source).filter(([, s]) => s.calls > 0)
  }, [usage?.by_source])

  // Build CLI Subscription Quota Cards + Node Probe Notes from store nodes & usage.quotas
  const { quotaCards, probeNotes } = useMemo(() => {
    const cards: CliQuotaCard[] = []
    const notes: NodeProbeNote[] = []
    const seenNodeIds = new Set<string>()
    const seenCardKeys = new Set<string>()

    const processNode = (node: Pick<Node, 'id' | 'name' | 'status' | 'agents' | 'agent_probes' | 'quotas'>) => {
      seenNodeIds.add(node.id)
      const probes = agentProbesOf(node)
      const probeByKind = new Map(probes.map((p) => [p.kind.toLowerCase(), p]))
      const fallbackLines = quotaLines(node)
      const fallbackByKind = new Map<string, string>()
      for (const line of fallbackLines) {
        const idx = line.indexOf('：')
        if (idx > 0) fallbackByKind.set(line.slice(0, idx).trim().toLowerCase(), line)
      }

      const rawQuotas =
        node.quotas && typeof node.quotas === 'object' && !Array.isArray(node.quotas)
          ? (node.quotas as Record<string, unknown>)
          : {}

      for (const [agentKey, val] of Object.entries(rawQuotas)) {
        const lower = agentKey.toLowerCase()
        const parsed = normalizeQuotaWindows(val, nowMs)
        const probe = probeByKind.get(lower)
        const cardKey = `${node.id}:${lower}`
        seenCardKeys.add(cardKey)
        cards.push({
          key: cardKey,
          agentKey,
          title: cliLabel(agentKey),
          plan: parsed.plan,
          nodeId: node.id,
          nodeName: node.name || node.id,
          nodeStatus: node.status,
          version: probe?.version ?? null,
          windows: parsed.windows,
          fallbackLine: parsed.windows.length === 0 ? (fallbackByKind.get(lower) ?? null) : null,
          problemText: parsed.problemText,
        })
      }

      for (const probe of probes) {
        const cardKey = `${node.id}:${probe.kind.toLowerCase()}`
        if (seenCardKeys.has(cardKey)) continue
        notes.push({
          key: cardKey,
          title: cliLabel(probe.kind),
          version: probe.version,
          nodeName: node.name || node.id,
          nodeStatus: node.status,
          available: probe.available,
          reason: probe.reason,
        })
      }
    }

    for (const r of nodeRecs) processNode(r.data)

    // Merge fallback quotas from GET /api/v1/usage if a node record isn't in store yet
    if (usage?.quotas && typeof usage.quotas === 'object' && !Array.isArray(usage.quotas)) {
      for (const [nodeId, nodeQuotas] of Object.entries(usage.quotas as Record<string, unknown>)) {
        if (seenNodeIds.has(nodeId)) continue
        processNode({
          id: nodeId,
          name: nodeId === 'local' ? '本机节点' : nodeId,
          status: 'online',
          agents: [],
          agent_probes: undefined,
          quotas: nodeQuotas,
        })
      }
    }

    return { quotaCards: cards, probeNotes: notes }
  }, [nodeRecs, usage?.quotas, nowMs])

  // Pure SVG geometry for daily mini bar chart
  const svgWidth = 560
  const svgHeight = 132
  const padTop = 12
  const padBottom = 22
  const padLeft = 44
  const padRight = 8
  const plotW = svgWidth - padLeft - padRight
  const plotH = svgHeight - padTop - padBottom
  const count = Math.max(1, dailyBuckets.length)
  const slotW = plotW / count
  const barW = Math.max(4, Math.min(26, slotW * 0.62))

  return (
    <div data-testid="usage-quota-section" className="flex flex-col gap-6">
      {/* 1. Usage Trends & Model Cost Breakdown */}
      <SettingsSection
        title={`用量趋势与模型花费（近 ${windowDays} 天）`}
        description="按时间窗口追踪每日花费与 Token 消耗趋势，并拆分各模型与来源的开销分布。"
        actions={
          <div className="flex items-center gap-2 flex-wrap" data-testid="usage-window-switcher">
            <SegmentedControl<'cost' | 'tokens'>
              size="xs"
              value={chartMetric}
              onChange={setChartMetric}
              options={[
                { value: 'cost', label: '花费' },
                { value: 'tokens', label: 'Tokens' },
              ]}
            />
            <SegmentedControl<UsageWindowDays>
              size="xs"
              value={windowDays}
              onChange={(next) => {
                setWindowDays(next)
                setActiveDayIdx(null)
              }}
              options={[
                { value: '7', label: '7天' },
                { value: '14', label: '14天' },
                { value: '30', label: '30天' },
              ]}
            />
          </div>
        }
      >
        <div className="p-4 flex flex-col gap-4">
          {/* Summary metrics strip */}
          <div className="grid grid-cols-2 sm:grid-cols-4 gap-3">
            <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40 px-3 py-2.5">
              <div className="text-xs text-[var(--ink-tertiary)]">窗口总花费</div>
              <div className="text-base font-semibold font-mono ut-num text-[var(--ink-primary)] mt-0.5">
                {fmtUsd(totals.cost)}
              </div>
              <div className="text-xs text-[var(--ink-tertiary)] ut-num">
                日均 {fmtUsd(totals.avgDailyCost)}
              </div>
            </div>
            <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40 px-3 py-2.5">
              <div className="text-xs text-[var(--ink-tertiary)]">总调用次数</div>
              <div className="text-base font-semibold font-mono ut-num text-[var(--ink-primary)] mt-0.5">
                {totals.calls}
              </div>
              <div className="text-xs text-[var(--ink-tertiary)] ut-num">
                {totals.unpriced > 0 ? `含 ${totals.unpriced} 次订阅调用` : '全部已计价'}
              </div>
            </div>
            <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40 px-3 py-2.5">
              <div className="text-xs text-[var(--ink-tertiary)]">输入 / 输出 Tokens</div>
              <div className="text-base font-semibold font-mono ut-num text-[var(--ink-primary)] mt-0.5">
                {fmtTokens(totals.totalTokens)}
              </div>
              <div className="text-xs text-[var(--ink-tertiary)] ut-num">
                入 {fmtTokens(totals.inputTokens)} · 出 {fmtTokens(totals.outputTokens)}
              </div>
            </div>
            <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40 px-3 py-2.5">
              <div className="text-xs text-[var(--ink-tertiary)]">缓存命中</div>
              <div className="text-base font-semibold font-mono ut-num text-[var(--ink-primary)] mt-0.5">
                {fmtTokens(totals.cacheRead)}
              </div>
              <div className="text-xs text-[var(--ink-tertiary)] ut-num">
                {totals.inputTokens + totals.cacheRead > 0
                  ? `命中率 ${Math.round((totals.cacheRead / (totals.inputTokens + totals.cacheRead)) * 100)}%`
                  : '暂无缓存数据'}
              </div>
            </div>
          </div>

          {/* Pure SVG Daily Spend Mini Bar Chart */}
          <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-3 flex flex-col gap-2">
            <div className="flex items-center justify-between gap-2 text-xs">
              <span className="font-medium text-[var(--ink-secondary)]">
                {chartMetric === 'cost' ? '每日花费趋势（USD）' : '每日 Token 趋势'}
              </span>
              {usageLoading && !usage ? (
                <span className="text-[var(--ink-tertiary)]">加载中…</span>
              ) : selectedDay ? (
                <span data-testid="usage-trend-readout" className="font-mono ut-num text-[var(--ink-secondary)] truncate">
                  {selectedDay.date} · {fmtUsd(selectedDay.cost)} · {selectedDay.calls} 次 · {fmtTokens(selectedDay.inputTokens + selectedDay.outputTokens)} tok
                </span>
              ) : null}
            </div>

            <svg
              data-testid="usage-trend-chart"
              role="img"
              aria-label={`近 ${windowDays} 天${chartMetric === 'cost' ? '每日花费' : '每日 Token'}柱状图`}
              viewBox={`0 0 ${svgWidth} ${svgHeight}`}
              className="w-full h-[136px] block overflow-visible"
            >
              {/* Horizontal reference lines */}
              {[0, 0.5, 1].map((ratio) => {
                const y = padTop + plotH * (1 - ratio)
                const labelVal = maxBarVal * ratio
                const labelText =
                  ratio === 0
                    ? '0'
                    : chartMetric === 'cost'
                      ? fmtUsd(labelVal)
                      : fmtTokens(labelVal)
                return (
                  <g key={ratio}>
                    <line
                      x1={padLeft}
                      y1={y}
                      x2={svgWidth - padRight}
                      y2={y}
                      stroke="var(--border-subtle)"
                      strokeWidth="1"
                      strokeDasharray={ratio === 0 ? undefined : '2 3'}
                    />
                    <text
                      x={padLeft - 6}
                      y={y + 3.5}
                      textAnchor="end"
                      fontSize="10"
                      fontFamily="var(--font-mono)"
                      fill="var(--ink-tertiary)"
                    >
                      {labelText}
                    </text>
                  </g>
                )
              })}

              {/* Daily bars */}
              {dailyBuckets.map((bucket, idx) => {
                const val = chartMetric === 'cost' ? bucket.cost : bucket.inputTokens + bucket.outputTokens
                const ratio = maxBarVal > 0 ? val / maxBarVal : 0
                const h = val > 0 ? Math.max(3, Math.round(ratio * plotH)) : 2
                const x = padLeft + idx * slotW + (slotW - barW) / 2
                const y = padTop + plotH - h
                const isSelected = activeDayIdx === idx || (activeDayIdx === null && idx === dailyBuckets.length - 1)
                const showTick =
                  idx === 0
                  || idx === dailyBuckets.length - 1
                  || (dailyBuckets.length <= 14 ? idx % 3 === 0 : idx % 7 === 0)

                return (
                  <g
                    key={bucket.date}
                    onMouseEnter={() => setActiveDayIdx(idx)}
                    onClick={() => setActiveDayIdx(idx)}
                    style={{ cursor: 'pointer' }}
                  >
                    <rect
                      x={padLeft + idx * slotW}
                      y={padTop}
                      width={slotW}
                      height={plotH}
                      fill="transparent"
                    />
                    <rect
                      x={x}
                      y={y}
                      width={barW}
                      height={h}
                      rx={Math.min(3, barW / 2)}
                      fill={val > 0 ? 'var(--accent)' : 'var(--bg-track)'}
                      fillOpacity={val > 0 ? (isSelected ? 1 : 0.72) : 0.9}
                    >
                      <title>{`${bucket.date}: ${fmtUsd(bucket.cost)} · ${bucket.calls} 次 · ${fmtTokens(bucket.inputTokens + bucket.outputTokens)} tok`}</title>
                    </rect>
                    {showTick ? (
                      <text
                        x={padLeft + idx * slotW + slotW / 2}
                        y={svgHeight - 5}
                        textAnchor="middle"
                        fontSize="10"
                        fontFamily="var(--font-mono)"
                        fill={isSelected ? 'var(--ink-primary)' : 'var(--ink-tertiary)'}
                      >
                        {bucket.shortLabel}
                      </text>
                    ) : null}
                  </g>
                )
              })}
            </svg>

            {sourceEntries.length > 0 ? (
              <div className="flex flex-wrap items-center gap-2 pt-1 border-t border-[var(--border-subtle)] text-xs text-[var(--ink-secondary)]">
                <span className="text-[var(--ink-tertiary)]">来源分布：</span>
                {sourceEntries.map(([src, s]) => (
                  <StatusPill key={src} tone="neutral">
                    <span className="font-mono ut-num">
                      {src === 'proxy' ? '代理 API' : src === 'node' ? '节点订阅' : src} · {s.calls} 次 · {fmtUsd(s.cost)}
                    </span>
                  </StatusPill>
                ))}
              </div>
            ) : null}
          </div>

          {/* Model Cost Breakdown */}
          <div data-testid="usage-model-breakdown" className="flex flex-col gap-2">
            <div className="text-xs font-medium text-[var(--ink-secondary)]">模型花费分布</div>
            {topModels.length === 0 ? (
              <div className="text-xs text-[var(--ink-tertiary)] py-2">
                近 {windowDays} 天暂无模型调用记录。
              </div>
            ) : (
              <div className="divide-y divide-[var(--border-subtle)] rounded-[var(--r-inset)] border border-[var(--border-subtle)] overflow-hidden">
                {topModels.map(({ model, sum, totalTok, pct }) => (
                  <div key={model} className="px-3.5 py-2.5 bg-[var(--bg-surface)] flex flex-col gap-1.5">
                    <div className="flex items-center justify-between gap-3 text-xs">
                      <span className="font-mono font-medium text-[var(--ink-primary)] truncate">{model}</span>
                      <div className="flex items-center gap-3 ut-num text-[var(--ink-secondary)] shrink-0">
                        <span>{sum.calls} 次</span>
                        <span>{fmtTokens(totalTok)} tok</span>
                        {sum.cache_read > 0 ? (
                          <span className="text-[var(--ink-tertiary)]">缓存 {fmtTokens(sum.cache_read)}</span>
                        ) : null}
                        <span className="font-semibold text-[var(--ink-primary)] font-mono">
                          {sum.cost > 0 ? fmtUsd(sum.cost) : sum.unpriced > 0 ? '订阅内' : '$0.00'}
                        </span>
                      </div>
                    </div>
                    <div className="h-1.5 w-full rounded-full bg-[var(--bg-track)] overflow-hidden">
                      <div className="h-full rounded-full bg-[var(--accent)]" style={{ width: `${pct}%` }} />
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
      </SettingsSection>

      {/* 2. CLI Subscription Quota Cards (Eta-inspired elapsed-time tick marker) */}
      <SettingsSection
        title="节点 CLI 订阅额度（Subscription Quotas）"
        description="汇总已连接节点上报的 Claude Code / Codex / Antigravity / Pi 等订阅窗口用量；进度条上的竖线标记代表当前周期已过时间比例，便于一眼对比消耗节奏。"
      >
        <div data-testid="cli-quota-cards" className="p-4 flex flex-col gap-4">
          {quotaCards.length > 0 ? (
            <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
              {quotaCards.map((card) => (
                <div
                  key={card.key}
                  data-testid={`cli-quota-card-${card.agentKey}`}
                  className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-3.5 flex flex-col gap-3"
                >
                  <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0 flex items-center gap-2 flex-wrap">
                      <span className="text-sm font-semibold text-[var(--ink-primary)] truncate">{card.title}</span>
                      {card.plan ? <StatusPill tone="accent">{card.plan}</StatusPill> : null}
                      {card.version ? (
                        <span className="text-xs font-mono text-[var(--ink-tertiary)]">v{card.version}</span>
                      ) : null}
                    </div>
                    <span
                      data-testid={`cli-quota-host-${card.agentKey}`}
                      className="inline-flex items-center gap-1.5 text-xs text-[var(--ink-secondary)] shrink-0"
                    >
                      <span
                        className={`w-1.5 h-1.5 rounded-full ${
                          card.nodeStatus === 'online' ? 'bg-[var(--status-ok)]' : 'bg-[var(--ink-tertiary)]'
                        }`}
                      />
                      <span className="truncate max-w-[130px]">{card.nodeName}</span>
                    </span>
                  </div>

                  {card.problemText ? (
                    <div className="px-2.5 py-2 rounded-[var(--r-micro)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)] flex items-center gap-1.5">
                      <Icon name="alert" size={13} className="shrink-0" />
                      <span>{card.problemText}</span>
                    </div>
                  ) : null}

                  {card.windows.length > 0 ? (
                    <div className="flex flex-col gap-2.5">
                      {card.windows.map((w) => {
                        const tone = w.usedPct !== null ? quotaToneColors(w.usedPct) : null
                        return (
                          <div key={w.key} className="flex flex-col gap-1.5">
                            <div className="flex items-center justify-between gap-2 text-xs">
                              <span className="text-[var(--ink-secondary)] truncate">{w.label}</span>
                              <div className="flex items-center gap-2 shrink-0 font-mono ut-num">
                                {w.resetText ? (
                                  <span data-testid="quota-reset-countdown" className="text-[var(--ink-tertiary)]">
                                    {w.resetText}
                                  </span>
                                ) : null}
                                <span className={`font-semibold ${tone ? tone.text : 'text-[var(--ink-primary)]'}`}>
                                  {w.usedPct !== null ? `${Math.round(w.usedPct)}%` : w.leftText ?? '已上报'}
                                </span>
                              </div>
                            </div>

                            {w.usedPct !== null ? (
                              <div
                                className="relative h-2 w-full rounded-full bg-[var(--bg-track)]"
                                title={
                                  w.elapsedTickPct !== null
                                    ? `已用额度 ${Math.round(w.usedPct)}% · 周期已过时间 ${Math.round(w.elapsedTickPct)}%`
                                    : `已用额度 ${Math.round(w.usedPct)}%`
                                }
                              >
                                <div
                                  className={`h-full rounded-full transition-[width] duration-300 ${tone!.bar}`}
                                  style={{ width: `${Math.min(100, Math.max(0, w.usedPct))}%` }}
                                />
                                {w.elapsedTickPct !== null ? (
                                  <span
                                    data-testid="quota-elapsed-tick"
                                    aria-label={`周期已过 ${Math.round(w.elapsedTickPct)}%`}
                                    style={{ left: `${Math.min(100, Math.max(0, w.elapsedTickPct))}%` }}
                                    className="pointer-events-none absolute -top-1 -bottom-1 w-[2px] -ml-[1px] rounded-full bg-[var(--ink-primary)]/80"
                                  />
                                ) : null}
                              </div>
                            ) : null}
                          </div>
                        )
                      })}
                    </div>
                  ) : card.fallbackLine ? (
                    <div className="text-xs text-[var(--ink-secondary)] font-mono">{card.fallbackLine}</div>
                  ) : (
                    <div className="text-xs text-[var(--ink-tertiary)]">暂未上报订阅窗口明细</div>
                  )}
                </div>
              ))}
            </div>
          ) : (
            <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40 px-4 py-3 text-xs text-[var(--ink-secondary)] leading-relaxed">
              当前暂无节点上报 CLI 订阅窗口额度。连接执行节点并登录 Claude Code / Codex / Antigravity CLI 后，这里会自动展示各窗口用量、时间进度刻度与重置倒计时。
            </div>
          )}

          {probeNotes.length > 0 ? (
            <div className="flex flex-col gap-1.5 pt-2 border-t border-[var(--border-subtle)]">
              <div className="text-xs font-medium text-[var(--ink-tertiary)]">已探测节点 CLI（未报窗口明细）</div>
              <div className="flex flex-wrap gap-2">
                {probeNotes.map((n) => (
                  <span
                    key={n.key}
                    className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs"
                  >
                    <span
                      className={`w-1.5 h-1.5 rounded-full ${
                        n.available && n.nodeStatus === 'online' ? 'bg-[var(--status-ok)]' : 'bg-[var(--ink-tertiary)]'
                      }`}
                    />
                    <span className="font-medium text-[var(--ink-primary)]">{n.title}</span>
                    {n.version ? <span className="font-mono text-[var(--ink-tertiary)]">{n.version}</span> : null}
                    <span className="text-[var(--ink-tertiary)]">
                      · {n.nodeName}（{n.available ? nodeStatusText(n.nodeStatus) : n.reason ?? '未就绪'}）
                    </span>
                  </span>
                ))}
              </div>
            </div>
          ) : null}
        </div>
      </SettingsSection>
    </div>
  )
}
