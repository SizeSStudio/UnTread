import { useCallback, useEffect, useMemo, useState } from 'react'
import type { z } from 'zod'
import type { Body, Crosscheck, Outlook, Reading, SelfItem } from '../../../../protocol/api/entities.ts'
import type {
  BodyRes as BodyResSchema,
  DisagreementsRes as DisagreementsResSchema,
  LensesRes as LensesResSchema,
  MattersRes as MattersResSchema,
  ReviewsRes as ReviewsResSchema,
  SelfItemsRes as SelfItemsResSchema,
  TimelineRes,
} from '../../../../protocol/api/ledgers.ts'
import { store } from '../conn/client.ts'
import { useList } from '../store/hooks.ts'
import { DailyCompareCard } from '../components/DailyCompareCard.tsx'
import { DisagreementsSection } from '../components/DisagreementsSection.tsx'
import { KbWorkbenchPanel } from '../components/KbWorkbenchPanel.tsx'
import { hasPendingKbOpen, KB_OPEN_EVENT } from '../views/kb/kb-helpers.ts'
import { Icon } from '../lib/icons.tsx'
import { MotionIndicator } from '../lib/motion.ts'
import {
  buildDailyCompareModel,
  buildDayStrip,
  buildReflectFactSummary,
  consumeReflectCompareDate,
  countWindowReferences,
  diffLocalDays,
  formatSleepDuration,
  isLocalDateStr,
  REFLECT_NAVIGATE_EVENT,
  REFLECT_WINDOWS,
  type ReflectWindowDays,
} from '../lib/reflect-compare.ts'
import { useViewing } from '../lib/runtime.tsx'
import { localDateStr, useHubGet, type InspectorSelection, type SettingsPane } from '../lib/workbench.ts'
import { AskLensDrawer } from './reflect/AskLensDrawer.tsx'
import { BodySection } from './reflect/BodySection.tsx'
import { NatalChartsPanel } from './reflect/NatalChartsPanel.tsx'
import { OutlooksAndCrosschecksSection } from './reflect/OutlooksAndCrosschecksSection.tsx'
import { ReviewsSection } from './reflect/ReviewsSection.tsx'
import { TimelineSection } from './reflect/TimelineSection.tsx'

type LensesRes = z.infer<typeof LensesResSchema>
type MattersRes = z.infer<typeof MattersResSchema>
type ReviewsRes = z.infer<typeof ReviewsResSchema>
type BodyRes = z.infer<typeof BodyResSchema>
type DisagreementsRes = z.infer<typeof DisagreementsResSchema>
type SelfItemsRes = z.infer<typeof SelfItemsResSchema>
type OutlooksRes = { seq: number; outlooks: Outlook[] }
type CrosschecksRes = { seq: number; crosschecks: Crosscheck[] }
type ReadingsRes = { seq: number; readings: Reading[] }

function windowForTargetDate(target: string, today: string, current: ReflectWindowDays): ReflectWindowDays {
  const age = Math.max(0, diffLocalDays(today, target))
  if (age >= 14) return 30
  if (age >= 7 && current < 14) return 14
  return current
}

export function ReflectView({
  selection,
  onSelect,
  onOpenSettings,
  onOpenMatter,
}: {
  selection: InspectorSelection
  onSelect: (sel: InspectorSelection) => void
  onOpenSettings: (pane: SettingsPane) => void
  onOpenMatter?: (id: string) => void
}) {
  useViewing('reflect')
  const [reflectTab, setReflectTab] = useState<'overview' | 'kb'>(() => (hasPendingKbOpen() ? 'kb' : 'overview'))
  const [initialTarget] = useState<string | null>(() => consumeReflectCompareDate())
  const [days, setDays] = useState<ReflectWindowDays>(() => {
    const today = localDateStr(0)
    return initialTarget ? windowForTargetDate(initialTarget, today, 7) : 7
  })
  const [selectedDate, setSelectedDate] = useState<string>(() => initialTarget ?? localDateStr(0))
  const [askOpen, setAskOpen] = useState(false)
  const [birthReady, setBirthReady] = useState<boolean | null>(null)

  // Recomputed every render (cheap): the desktop app stays open past midnight, and a memoized
  // "today" would keep querying yesterday's window. The query key only changes when the date does.
  const fromDate = localDateStr(-(days - 1))
  const toDate = localDateStr(0)

  // Handle cross-view jump events (e.g. MorningNoticeCard -> ReflectView while already mounted).
  useEffect(() => {
    const onNavigate = (e: Event) => {
      const detail = (e as CustomEvent<{ tab?: string; date?: string }>).detail
      if (detail?.tab !== 'reflect') return
      const consumed = consumeReflectCompareDate()
      const target = isLocalDateStr(detail.date) ? detail.date : consumed
      setReflectTab('overview')
      if (target) {
        setSelectedDate(target)
        setDays((prev) => windowForTargetDate(target, localDateStr(0), prev))
      }
    }
    window.addEventListener(REFLECT_NAVIGATE_EVENT, onNavigate)
    const onOpenKb = () => {
      setReflectTab('kb')
    }
    window.addEventListener(KB_OPEN_EVENT, onOpenKb)
    return () => {
      window.removeEventListener(REFLECT_NAVIGATE_EVENT, onNavigate)
      window.removeEventListener(KB_OPEN_EVENT, onOpenKb)
    }
  }, [])

  const handleChangeWindow = useCallback((nextDays: ReflectWindowDays) => {
    setDays(nextDays)
    const nextFrom = localDateStr(-(nextDays - 1))
    const today = localDateStr(0)
    setSelectedDate((cur) => (cur < nextFrom || cur > today ? today : cur))
  }, [])

  const { data: reviewsRes } = useHubGet<ReviewsRes>('/api/v1/reviews')
  const { data: bodyRes, reload: reloadBody } = useHubGet<BodyRes>('/api/v1/body', {
    from: fromDate,
    to: toDate,
  })
  const { data: outlooksRes, reload: reloadOutlooks } = useHubGet<OutlooksRes>('/api/v1/outlooks')
  const { data: dayOutlooksRes, reload: reloadDayOutlooks } = useHubGet<OutlooksRes>('/api/v1/outlooks', {
    horizon: 'day',
  })
  const { data: crosschecksRes } = useHubGet<CrosschecksRes>('/api/v1/crosschecks')
  const { data: disagreementsRes, reload: reloadDisagreements } = useHubGet<DisagreementsRes>('/api/v1/disagreements')
  const { data: endorsedSelfItemsRes } = useHubGet<SelfItemsRes>('/api/v1/self/items', { status: 'endorsed' })
  const { data: readingsRes, reload: reloadReadings } = useHubGet<ReadingsRes>('/api/v1/readings')
  const { data: lensesRes } = useHubGet<LensesRes>('/api/v1/lenses')
  const { data: mattersRes } = useHubGet<MattersRes>('/api/v1/matters', { status: 'open' })
  const { data: timelineRes, reload: reloadTimeline } = useHubGet<TimelineRes>('/api/v1/timeline', {
    from: fromDate,
    to: toDate,
  })

  useEffect(() => {
    if (reviewsRes?.reviews) for (const r of reviewsRes.reviews) store.current('review', r, reviewsRes.seq)
  }, [reviewsRes])
  useEffect(() => {
    if (bodyRes?.entries) for (const b of bodyRes.entries) store.current('body', b, bodyRes.seq)
  }, [bodyRes])
  useEffect(() => {
    if (outlooksRes?.outlooks) for (const o of outlooksRes.outlooks) store.current('outlook', o, outlooksRes.seq)
  }, [outlooksRes])
  useEffect(() => {
    if (dayOutlooksRes?.outlooks) {
      for (const o of dayOutlooksRes.outlooks) store.current('outlook', o, dayOutlooksRes.seq)
    }
  }, [dayOutlooksRes])
  useEffect(() => {
    if (crosschecksRes?.crosschecks) for (const c of crosschecksRes.crosschecks) store.current('crosscheck', c, crosschecksRes.seq)
  }, [crosschecksRes])
  useEffect(() => {
    if (!disagreementsRes) return
    for (const s of disagreementsRes.self_items) store.current('self_item', s, disagreementsRes.seq)
    for (const p of disagreementsRes.held) store.current('proposal', p, disagreementsRes.seq)
  }, [disagreementsRes])
  useEffect(() => {
    if (endorsedSelfItemsRes?.items) for (const s of endorsedSelfItemsRes.items) store.current('self_item', s, endorsedSelfItemsRes.seq)
  }, [endorsedSelfItemsRes])
  useEffect(() => {
    if (readingsRes?.readings) for (const r of readingsRes.readings) store.current('reading', r, readingsRes.seq)
  }, [readingsRes])
  useEffect(() => {
    if (mattersRes?.matters) for (const m of mattersRes.matters) store.current('matter', m, mattersRes.seq)
  }, [mattersRes])

  const storeReviews = useList(store, 'review')
  const storeBody = useList(store, 'body')
  const storeOutlooks = useList(store, 'outlook')
  const storeCrosschecks = useList(store, 'crosscheck')
  const storeReadings = useList(store, 'reading')
  const storeSelfItems = useList(store, 'self_item')
  const storeProposals = useList(store, 'proposal')

  const endorsedById = useMemo(() => {
    const m = new Map<string, SelfItem>()
    for (const r of storeSelfItems) {
      if (r.data.status === 'endorsed') m.set(r.data.id, r.data)
    }
    for (const s of endorsedSelfItemsRes?.items ?? []) m.set(s.id, s)
    return m
  }, [storeSelfItems, endorsedSelfItemsRes])

  const endorsedSelfItems = useMemo(() => [...endorsedById.values()], [endorsedById])

  const liveDisagreements = useMemo<DisagreementsRes | null>(() => {
    if (!disagreementsRes) return null
    const ccMap = new Map(storeCrosschecks.map((r) => [r.data.id, r.data]))
    const siMap = new Map(storeSelfItems.map((r) => [r.data.id, r.data]))
    const prMap = new Map(storeProposals.map((r) => [r.data.id, r.data]))
    return {
      ...disagreementsRes,
      self_items: disagreementsRes.self_items
        .map((s) => siMap.get(s.id) ?? s)
        .filter((s) => s.mismatch.length > 0 && (s.status === 'candidate' || s.status === 'endorsed' || s.status === 'seeing_off')),
      held: disagreementsRes.held
        .map((p) => prMap.get(p.id) ?? p)
        .filter((p) => p.status === 'held'),
      disputes: disagreementsRes.disputes.filter((d) => ccMap.get(d.crosscheck_id)?.status !== 'revisited'),
    }
  }, [disagreementsRes, storeCrosschecks, storeSelfItems, storeProposals])

  const allReviews = useMemo(() => storeReviews.map((r) => r.data), [storeReviews])
  const openReviews = reviewsRes?.open ?? []

  const bodyEntries: Body[] = useMemo(() => {
    const byId = new Map<string, Body>()
    for (const b of bodyRes?.entries ?? []) byId.set(b.id, b)
    for (const r of storeBody) {
      if (r.data.date >= fromDate && r.data.date <= toDate) byId.set(r.data.id, r.data)
    }
    return [...byId.values()].sort((a, b) => b.ts - a.ts || b.date.localeCompare(a.date))
  }, [bodyRes, storeBody, fromDate, toDate])

  const bodyStats = useMemo(() => {
    let sleepMin: number | null = null
    let steps: number | null = null
    let hrRest: number | null = null
    for (const e of bodyEntries) {
      const m = e.metrics
      if (!m) continue
      if (sleepMin === null && typeof m.sleep_min === 'number' && m.sleep_min > 0) sleepMin = m.sleep_min
      if (steps === null && typeof m.steps === 'number' && m.steps >= 0) steps = m.steps
      if (hrRest === null && typeof m.hr_rest === 'number' && m.hr_rest > 0) hrRest = m.hr_rest
      if (sleepMin !== null && steps !== null && hrRest !== null) break
    }
    return { sleepMin, steps, hrRest }
  }, [bodyEntries])

  const allOutlooks = useMemo(() => {
    const byId = new Map<string, Outlook>()
    for (const o of dayOutlooksRes?.outlooks ?? []) byId.set(o.id, o)
    for (const o of outlooksRes?.outlooks ?? []) byId.set(o.id, o)
    for (const r of storeOutlooks) byId.set(r.data.id, r.data)
    return [...byId.values()].sort((a, b) => b.ts - a.ts)
  }, [dayOutlooksRes, outlooksRes, storeOutlooks])

  const crosschecks = useMemo(
    () => [...storeCrosschecks.map((r) => r.data)].sort((a, b) => b.ts - a.ts),
    [storeCrosschecks],
  )
  const readings = useMemo(
    () => [...storeReadings.map((r) => r.data)].sort((a, b) => b.ts - a.ts),
    [storeReadings],
  )

  const lenses = lensesRes?.lenses ?? []
  const allTimelineLines = timelineRes?.lines ?? []

  const dailyCompareModel = useMemo(
    () =>
      buildDailyCompareModel({
        date: selectedDate,
        outlooks: allOutlooks,
        readings,
        crosschecks,
        bodyEntries,
        timelineLines: allTimelineLines,
      }),
    [selectedDate, allOutlooks, readings, crosschecks, bodyEntries, allTimelineLines],
  )

  const dayStrip = useMemo(
    () =>
      buildDayStrip(toDate, days, {
        outlooks: allOutlooks,
        readings,
        crosschecks,
        bodyEntries,
        timelineLines: allTimelineLines,
      }),
    [toDate, days, allOutlooks, readings, crosschecks, bodyEntries, allTimelineLines],
  )

  const factSummary = useMemo(() => {
    const refCount = countWindowReferences(fromDate, toDate, allOutlooks, readings, crosschecks)
    return buildReflectFactSummary({
      days,
      timelineCount: allTimelineLines.length,
      bodyCount: bodyEntries.length,
      recentSleep: formatSleepDuration(bodyStats.sleepMin),
      refCount,
      openReviewCount: openReviews.length,
    })
  }, [days, fromDate, toDate, allOutlooks, readings, crosschecks, allTimelineLines.length, bodyEntries.length, bodyStats.sleepMin, openReviews.length])

  const handleCompareRecorded = useCallback(() => {
    reloadTimeline()
    reloadOutlooks()
    reloadDayOutlooks()
    reloadReadings()
  }, [reloadTimeline, reloadOutlooks, reloadDayOutlooks, reloadReadings])

  const handleBodyRecorded = useCallback(() => {
    reloadBody()
    reloadTimeline()
  }, [reloadBody, reloadTimeline])

  const tabSwitcher = (
    <div data-motion-group role="tablist" aria-label="回看分区" className="flex items-center gap-1 p-1 rounded-[var(--r-card)] bg-[var(--bg-subtle)] border border-[var(--border-subtle)]">
      <button
        type="button"
        role="tab"
        aria-selected={reflectTab === 'overview'}
        data-testid="reflect-tab-overview"
        onClick={() => setReflectTab('overview')}
        className={`relative isolate px-3 py-1 rounded-[var(--r-inset)] text-xs font-medium transition-colors ${
          reflectTab === 'overview'
            ? 'text-[var(--ink-primary)]'
            : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
        }`}
      >
        {reflectTab === 'overview' ? (
          <MotionIndicator className="rounded-[var(--r-inset)] bg-[var(--bg-surface)] shadow-[var(--shadow-sm)]" />
        ) : null}
        回看与互参
      </button>
      <button
        type="button"
        role="tab"
        aria-selected={reflectTab === 'kb'}
        data-testid="reflect-tab-kb"
        onClick={() => setReflectTab('kb')}
        className={`relative isolate px-3 py-1 rounded-[var(--r-inset)] text-xs font-medium transition-colors inline-flex items-center gap-1.5 ${
          reflectTab === 'kb'
            ? 'text-[var(--ink-primary)]'
            : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
        }`}
      >
        {reflectTab === 'kb' ? (
          <MotionIndicator className="rounded-[var(--r-inset)] bg-[var(--bg-surface)] shadow-[var(--shadow-sm)]" />
        ) : null}
        <Icon name="book" size={12} />
        <span>知识工作台</span>
      </button>
    </div>
  )

  if (reflectTab === 'kb') {
    return (
      <div className="h-full flex flex-col overflow-hidden bg-[var(--bg-canvas)]">
        <div className="shrink-0 px-5 py-2.5 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)] flex items-center justify-between gap-3 flex-wrap">
          <div className="flex items-baseline gap-2.5 min-w-0">
            <h1 className="text-[15px] font-semibold tracking-tight text-[var(--ink-primary)] shrink-0">
              项目知识工作台
            </h1>
            <p className="text-xs text-[var(--ink-tertiary)] truncate">
              项目简报 · 分类文档库 · 全格式安全原件阅览
            </p>
          </div>
          {tabSwitcher}
        </div>
        <div className="flex-1 min-h-0 overflow-hidden">
          <KbWorkbenchPanel onOpenMatter={onOpenMatter} />
        </div>
      </div>
    )
  }

  return (
    <div className="h-full overflow-y-auto px-6 py-5">
      <div className="max-w-[960px] flex flex-col gap-6">
        {/* Header + Truthful Activity Summary Strip */}
        <div className="flex items-start justify-between gap-4 flex-wrap">
          <div>
            <h1 className="text-[18px] font-semibold tracking-tight text-[var(--ink-primary)]">回看工作台</h1>
            <p className="text-xs text-[var(--ink-tertiary)] mt-0.5">
              冻结的前瞻、多视角互参对照与近期事实时间线 · 所有结论以你事后的真实感受为准
            </p>
          </div>
          <div className="flex items-center gap-2 flex-wrap">
            {tabSwitcher}
            <button
              type="button"
              onClick={() => setAskOpen((v) => !v)}
              className="ut-btn-primary px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1"
            >
              <Icon name="sparkle" size={13} />
              <span>问一个视角</span>
            </button>
          </div>
        </div>

        {/* Ask a Lens inline drawer (immediately visible below header when toggled) */}
            {askOpen ? (
              <AskLensDrawer
                lenses={lenses}
                executor={lensesRes?.executor}
                birthReady={birthReady}
                today={toDate}
                onSubmitted={() => {
                  setAskOpen(false)
                  reloadReadings()
                }}
                onClose={() => setAskOpen(false)}
                onOpenSettings={onOpenSettings}
              />
            ) : null}

            {/* Top Collapsible Permanent Natal & Monthly Charts Panel (八字四柱 / 紫微十二宫) */}
            <NatalChartsPanel
              lenses={lenses}
              onOpenSettings={onOpenSettings}
              onBirthReadyChange={setBirthReady}
            />

            {/* Restrained Single-Line Factual Summary + Window Switcher (US-26, replaces 4-card KPI wall) */}
            <div
              data-testid="reflect-fact-strip"
              className="px-3.5 py-2.5 rounded-[var(--r-card)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] flex items-center justify-between gap-3 flex-wrap"
            >
              <p className="text-xs text-[var(--ink-secondary)] leading-relaxed ut-num">{factSummary}</p>
              <div className="flex items-center gap-1 shrink-0" role="group" aria-label="回看时间窗口">
                {REFLECT_WINDOWS.map((d) => (
                  <button
                    key={d}
                    type="button"
                    data-testid={`reflect-window-${d}`}
                    aria-pressed={days === d}
                    onClick={() => handleChangeWindow(d)}
                    className={`px-2.5 py-1 rounded-[var(--r-inset)] text-xs border transition-colors ${
                      days === d
                        ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                        : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
                    }`}
                  >
                    近 {d} 天
                  </button>
                ))}
              </div>
            </div>

            {/* Primary Focal Area: Daily Compare (Frozen Morning Outlooks/Readings <-> Actual Daily Trajectory) */}
            <DailyCompareCard
              today={toDate}
              days={days}
              selectedDate={selectedDate}
              onSelectDate={setSelectedDate}
              strip={dayStrip}
              model={dailyCompareModel}
              selection={selection}
              onSelect={onSelect}
              endorsedSelfItems={endorsedSelfItems}
              onRecorded={handleCompareRecorded}
            />

            {/* Section 00: Disagreements (对不上 · US-17，空态克制不占位) */}
            <DisagreementsSection
              data={liveDisagreements}
              selection={selection}
              onSelect={onSelect}
              endorsedById={endorsedById}
              onReload={reloadDisagreements}
            />

            {/* Section 0A: Daily / Weekly Reviews */}
            <ReviewsSection
              allReviews={allReviews}
              openReviews={openReviews}
              selection={selection}
              onSelect={onSelect}
            />

            {/* Section 0B: Structured Body & Energy Overview */}
            <BodySection
              days={days}
              toDate={toDate}
              bodyEntries={bodyEntries}
              bodyStats={bodyStats}
              sync={bodyRes?.sync}
              onRecorded={handleBodyRecorded}
            />

            {/* Section 1 & 2: Frozen Outlooks, Crosschecks & Readings */}
            <OutlooksAndCrosschecksSection
              allOutlooks={allOutlooks}
              crosschecks={crosschecks}
              readings={readings}
              selection={selection}
              onSelect={onSelect}
              today={toDate}
            />

            {/* Section 3: Timeline + Quick Life Note */}
            <TimelineSection
              days={days}
              timelineRes={timelineRes}
              onRecorded={reloadTimeline}
            />
      </div>
    </div>
  )
}
