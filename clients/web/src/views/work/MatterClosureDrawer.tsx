import { useEffect, useId, useMemo, useState } from 'react'
import type { Event, Matter, Reading } from '../../../../../protocol/api/entities.ts'
import type { MatterTimelineRes } from '../../../../../protocol/api/ledgers.ts'
import { formatFrozenSeal } from '../../components/lens/helpers.ts'
import { LensChartCard } from '../../components/lens/LensChartCard.tsx'
import { toast } from '../../components/ui.tsx'
import { store, w5 } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { stripPlainExcerpt } from '../../lib/reflect-compare.ts'
import { useHubGet } from '../../lib/workbench.ts'
import { useList } from '../../store/hooks.ts'
import '../../styles/matter-flows.css'
import {
  formatReadingLensMethod,
  interpretationModeBadge,
  summarizeChartData,
} from '../reflect/lens-reflect-helpers.ts'
import {
  buildMatterReviewPayload,
  buildRecentFactsSummary,
  CLOSURE_FEELING_OPTIONS,
  CLOSURE_REFLECTION_PROMPTS,
  extractMatterSection,
  mergeReadings,
  selectMatterFrozenReadings,
  type ClosureActionKind,
  type ClosureFeelingId,
} from './matter-flows-helpers.ts'

export {
  buildMatterReviewPayload,
  buildRecentFactsSummary,
  CLOSURE_FEELING_OPTIONS,
  CLOSURE_REFLECTION_PROMPTS,
  extractMatterSection,
  selectMatterFrozenReadings,
  type ClosureActionKind,
  type ClosureFeelingId,
}

export type MatterClosureDrawerProps = {
  open: boolean
  matter: Matter
  childMatterIds?: readonly number[]
  events?: readonly Event[]
  recentNotes?: readonly { key: string; ts: number; text: string }[]
  onClose: () => void
  onCompleted?: (result: { action: ClosureActionKind; queuedChat?: boolean }) => void
  onSelectReading?: (readingId: string) => void
  /** Optional fixtures & overrides for SSR and unit verification. */
  initialIntention?: string | null
  initialDirection?: string | null
  initialReadings?: readonly Reading[]
  initialFacts?: string
  initialFeeling?: ClosureFeelingId | ''
  initialOwnerWords?: string
}

function LockGlyph() {
  return (
    <svg
      width={11}
      height={11}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={2}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      style={{ display: 'block', flexShrink: 0 }}
    >
      <rect x="4" y="11" width="16" height="10" rx="2" />
      <path d="M8 11V7a4 4 0 0 1 8 0v4" />
    </svg>
  )
}

/**
 * Calm two-column Matter Closure Review ("事收复盘") drawer:
 *   Left column ("当时怎么看的") — original `## 发心` excerpt + linked frozen readings (with compact chart & seal)
 *   Right column ("真实发生与此刻感受") — recent timeline facts + non-pushy prompts + owner_words + feeling chips
 *   Three clear actions: 落档收尾复盘 / 进主对话深聊复盘 / 直接标完，暂不复盘
 */
export function MatterClosureDrawer({
  open,
  matter,
  childMatterIds = [],
  events = [],
  recentNotes = [],
  onClose,
  onCompleted,
  onSelectReading,
  initialIntention,
  initialDirection,
  initialReadings,
  initialFacts,
  initialFeeling = '',
  initialOwnerWords = '',
}: MatterClosureDrawerProps) {
  const titleId = useId()
  const storeReadings = useList(store, 'reading')

  const pageQuery = useMemo(() => ({ path: `matters/${matter.id}.md` }), [matter.id])
  const { data: pageRes } = useHubGet<{ text: string }>(
    open && initialIntention === undefined ? '/api/v1/memory/page' : null,
    pageQuery,
  )

  const readingQuery = useMemo(() => ({ matter_id: String(matter.id) }), [matter.id])
  const { data: readingsRes } = useHubGet<{ seq: number; readings: Reading[] }>(
    open && initialReadings === undefined ? '/api/v1/readings' : null,
    readingQuery,
  )

  const timelineQuery = useMemo(() => ({ limit: '12' }), [])
  const { data: timelineRes } = useHubGet<MatterTimelineRes>(
    open && initialFacts === undefined ? `/api/v1/matters/${encodeURIComponent(matter.id)}/timeline` : null,
    timelineQuery,
  )

  useEffect(() => {
    if (!readingsRes?.readings) return
    for (const rd of readingsRes.readings) store.current('reading', rd, readingsRes.seq)
  }, [readingsRes])

  const intentionExcerpt = useMemo(() => {
    if (initialIntention !== undefined) return (initialIntention ?? '').trim()
    return extractMatterSection(pageRes?.text, '发心')
  }, [initialIntention, pageRes?.text])

  const directionExcerpt = useMemo(() => {
    if (initialDirection !== undefined) return (initialDirection ?? '').trim()
    return extractMatterSection(pageRes?.text, '方向')
  }, [initialDirection, pageRes?.text])

  const linkedReadings = useMemo(() => {
    const source =
      initialReadings !== undefined
        ? initialReadings
        : mergeReadings(
            readingsRes?.readings,
            storeReadings.map((r) => r.data),
          )
    return selectMatterFrozenReadings(source, matter.id, childMatterIds)
  }, [initialReadings, readingsRes, storeReadings, matter.id, childMatterIds])

  const computedFacts = useMemo(() => {
    if (initialFacts !== undefined) return initialFacts
    return buildRecentFactsSummary({
      timelineItems: timelineRes?.items ?? [],
      events,
      notes: recentNotes,
      maxItems: 5,
    })
  }, [initialFacts, timelineRes?.items, events, recentNotes])

  const [factsDraft, setFactsDraft] = useState(computedFacts)
  const [factsTouched, setFactsTouched] = useState(false)
  const [ownerWords, setOwnerWords] = useState(initialOwnerWords)
  const [feeling, setFeeling] = useState<ClosureFeelingId | ''>(initialFeeling)
  const [busyAction, setBusyAction] = useState<ClosureActionKind | null>(null)
  const [error, setError] = useState<string | null>(null)

  // Reset local review drafts whenever the drawer opens for a matter.
  useEffect(() => {
    if (!open) return
    setFactsDraft(computedFacts)
    setFactsTouched(false)
    setOwnerWords(initialOwnerWords)
    setFeeling(initialFeeling)
    setBusyAction(null)
    setError(null)
  }, [open, matter.id, initialOwnerWords, initialFeeling])

  // Gently hydrate factsDraft once timelineRes arrives unless the user already edited facts.
  useEffect(() => {
    if (!open || factsTouched) return
    setFactsDraft(computedFacts)
  }, [open, factsTouched, computedFacts])

  // Close on Escape when idle.
  useEffect(() => {
    if (!open) return
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !busyAction) {
        e.preventDefault()
        onClose()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [open, busyAction, onClose])

  if (!open) return null

  const matterTitle = matter.title || `事项 #${matter.id}`

  const runAction = async (action: ClosureActionKind) => {
    if (busyAction) return
    setBusyAction(action)
    setError(null)

    const payload = buildMatterReviewPayload(action, {
      ownerWords,
      feeling,
      facts: factsDraft,
    })

    const res = await w5.submitMatterReview(matter.id, payload)
    if (res.ok) {
      setBusyAction(null)
      if (action === 'deep_chat') {
        toast.success(`已将「${matterTitle}」的收尾复盘送入主对话`)
      } else if (action === 'archive') {
        toast.success(`已落档「${matterTitle}」的收尾复盘`)
      } else {
        toast.message(`已将「${matterTitle}」标为办完`)
      }
      onCompleted?.({ action, queuedChat: action === 'deep_chat' })
      onClose()
      return
    }

    // Graceful zero-friction fallback for "直接标完，暂不复盘" if Hub hasn't mounted /review yet.
    if (action === 'quick_done' && (res.status === 404 || res.status === 405 || res.status === 501)) {
      const stageRes = await w5.patchMatterStage(matter.id, {
        board_stage: 'done',
        why: '事收直接标完',
      })
      if (stageRes.ok) {
        setBusyAction(null)
        toast.message(`已将「${matterTitle}」标为办完`)
        onCompleted?.({ action: 'quick_done' })
        onClose()
        return
      }
      const regroupRes = await w5.regroup(matter.id, {
        op: 'status',
        status: 'done',
        why: '事收直接标完',
      })
      if (regroupRes.ok) {
        setBusyAction(null)
        toast.message(`已将「${matterTitle}」标为办完`)
        onCompleted?.({ action: 'quick_done' })
        onClose()
        return
      }
      setBusyAction(null)
      setError(regroupRes.error || stageRes.error || '标为办完失败，请稍后再试')
      return
    }

    setBusyAction(null)
    setError(res.error || '提交收尾复盘失败，请稍后再试')
  }

  return (
    <div
      className="ut-flow-backdrop"
      data-testid="matter-closure-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget && !busyAction) onClose()
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        className="ut-flow-dialog ut-flow-dialog-wide"
        data-testid="matter-closure-drawer"
      >
        <header className="ut-flow-header">
          <div className="ut-flow-title-group">
            <span className="ut-flow-eyebrow">事收复盘 · 事过回头看一眼</span>
            <h2 id={titleId} className="ut-flow-title">
              {matterTitle}
            </h2>
            <p className="ut-flow-subtitle">
              把起初的发心、当时冻结的视角，与后来真实发生的事并排放在一起；不想深聊也可以一键直接标完。
            </p>
          </div>
          <button
            type="button"
            disabled={Boolean(busyAction)}
            onClick={onClose}
            aria-label="关闭事收复盘"
            data-testid="matter-closure-close"
            className="ut-flow-close"
          >
            <Icon name="close" size={16} />
          </button>
        </header>

        <div className="ut-flow-body">
          <div className="ut-flow-closure-grid">
            {/* ── 左栏：当时怎么看的 ── */}
            <section className="ut-flow-closure-col" data-testid="closure-col-then">
              <div className="ut-flow-col-heading">
                <span>当时怎么看的</span>
                <span className="text-[11px] font-normal text-[var(--ink-tertiary)]">
                  发心原文 · 冻结读盘
                </span>
              </div>

              {/* Original ## 发心 / ## 方向 / close_condition */}
              <div className="ut-flow-section" data-testid="closure-intention-card">
                <div className="text-xs font-medium text-[var(--ink-secondary)]">起初的发心与收尾约定</div>
                {intentionExcerpt ? (
                  <div className="ut-flow-quote-box" data-testid="closure-intention-excerpt">
                    {intentionExcerpt}
                  </div>
                ) : (
                  <div className="ut-flow-whisper">
                    起局时未留下书面发心；照眼下真实感受回头看即可。
                  </div>
                )}

                {directionExcerpt ? (
                  <div className="text-xs text-[var(--ink-secondary)] leading-relaxed">
                    <span className="text-[var(--ink-tertiary)] mr-1">当时方向：</span>
                    {directionExcerpt}
                  </div>
                ) : null}

                {matter.close_condition ? (
                  <div className="text-xs text-[var(--ink-secondary)] leading-relaxed" data-testid="closure-close-condition">
                    <span className="text-[var(--ink-tertiary)] mr-1">约定收尾条件：</span>
                    {matter.close_condition}
                  </div>
                ) : null}
              </div>

              {/* Frozen readings linked to this matter */}
              <div className="flex flex-col gap-2.5" data-testid="closure-readings-section">
                <div className="flex items-center justify-between gap-2 px-0.5">
                  <span className="text-xs font-medium text-[var(--ink-secondary)]">
                    挂在这件事下的冻结读盘
                    {linkedReadings.length > 0 ? `（${linkedReadings.length}）` : ''}
                  </span>
                </div>

                {linkedReadings.length === 0 ? (
                  <div className="ut-flow-whisper" data-testid="closure-no-readings">
                    这件事未挂过视角读盘，只对照事实与自己的感受就好。
                  </div>
                ) : (
                  linkedReadings.map((rd) => {
                    const lensLabel = formatReadingLensMethod(rd)
                    const chartSummary = summarizeChartData(rd.chart_data)
                    const sealText = formatFrozenSeal(rd.frozen_hash)
                    const modeBadge = interpretationModeBadge(rd.interpretation_mode)
                    const excerpt = rd.reading ? stripPlainExcerpt(rd.reading, 150) : ''

                    return (
                      <article
                        key={rd.id}
                        className="ut-flow-reading-card"
                        data-testid={`closure-reading-${rd.id}`}
                      >
                        <div className="ut-flow-reading-head">
                          <div className="flex items-center gap-1.5 flex-wrap">
                            <span className="text-xs font-medium text-[var(--ink-primary)]">{lensLabel}</span>
                            {chartSummary ? (
                              <span className="text-[11.5px] text-[var(--accent)] font-medium">
                                · {chartSummary}
                              </span>
                            ) : null}
                          </div>
                          <div className="flex items-center gap-1.5 flex-wrap">
                            {sealText ? (
                              <span
                                className="ut-flow-seal-badge"
                                data-testid={`closure-reading-seal-${rd.id}`}
                              >
                                <LockGlyph />
                                <span>{sealText}</span>
                              </span>
                            ) : null}
                            {modeBadge ? (
                              <span
                                className="ut-reading-mode-tag"
                                data-mode={modeBadge.mode}
                                title={modeBadge.label}
                              >
                                {modeBadge.shortLabel}
                              </span>
                            ) : null}
                          </div>
                        </div>

                        {rd.question ? (
                          <div className="text-xs text-[var(--ink-secondary)] leading-relaxed">
                            所问：{rd.question}
                          </div>
                        ) : null}

                        {rd.chart_data ? (
                          <div data-testid={`closure-reading-chart-${rd.id}`}>
                            <LensChartCard
                              chart={rd.chart_data}
                              compact
                              frozenHash={rd.frozen_hash}
                              interpretationMode={rd.interpretation_mode}
                            />
                          </div>
                        ) : null}

                        {excerpt ? (
                          <p className="m-0 text-xs text-[var(--ink-secondary)] leading-relaxed">
                            {excerpt}
                          </p>
                        ) : null}

                        {onSelectReading ? (
                          <div className="flex justify-end">
                            <button
                              type="button"
                              onClick={() => onSelectReading(rd.id)}
                              className="text-[11.5px] text-[var(--accent)] hover:underline"
                            >
                              展开完整冻结读盘 →
                            </button>
                          </div>
                        ) : null}
                      </article>
                    )
                  })
                )}
              </div>
            </section>

            {/* ── 右栏：真实发生与此刻感受 ── */}
            <section className="ut-flow-closure-col" data-testid="closure-col-now">
              <div className="ut-flow-col-heading">
                <span>真实发生与此刻感受</span>
                <span className="text-[11px] font-normal text-[var(--ink-tertiary)]">
                  事的落点 · 心的回响
                </span>
              </div>

              <div className="ut-flow-section">
                <div className="ut-flow-field">
                  <label htmlFor="ut-closure-facts" className="ut-flow-field-label">
                    近期时间线事实摘要
                    <span className="ut-flow-field-hint">可删改补充</span>
                  </label>
                  <textarea
                    id="ut-closure-facts"
                    rows={4}
                    disabled={Boolean(busyAction)}
                    value={factsDraft}
                    data-testid="closure-facts-input"
                    onChange={(e) => {
                      setFactsTouched(true)
                      setFactsDraft(e.target.value)
                    }}
                    placeholder="这里会自动汇总近期动态与笔记；也可以自己写几句实际结果…"
                    className="ut-flow-textarea"
                  />
                </div>

                {/* Calm, open, non-pushy reflection prompts */}
                <div className="ut-flow-prompt-list" data-testid="closure-prompts">
                  {CLOSURE_REFLECTION_PROMPTS.map((prompt, idx) => (
                    <div key={idx} className="ut-flow-prompt-item">
                      · {prompt}
                    </div>
                  ))}
                </div>

                {/* Feeling chips: 有收获 / 平静放下 / 还有余味 */}
                <div className="ut-flow-field">
                  <span className="ut-flow-field-label">
                    此刻感受
                    <span className="ut-flow-field-hint">可选</span>
                  </span>
                  <div
                    className="ut-flow-pill-row"
                    role="group"
                    aria-label="事收此刻感受"
                    data-testid="closure-feeling-group"
                  >
                    {CLOSURE_FEELING_OPTIONS.map((opt) => {
                      const active = feeling === opt.id
                      return (
                        <button
                          key={opt.key}
                          type="button"
                          aria-pressed={active}
                          data-active={active ? 'true' : 'false'}
                          data-feeling={opt.id}
                          data-testid={`closure-feeling-${opt.key}`}
                          disabled={Boolean(busyAction)}
                          onClick={() => setFeeling((cur) => (cur === opt.id ? '' : opt.id))}
                          className="ut-flow-chip"
                        >
                          {opt.label}
                        </button>
                      )
                    })}
                  </div>
                </div>

                {/* Owner words textarea */}
                <div className="ut-flow-field">
                  <label htmlFor="ut-closure-owner-words" className="ut-flow-field-label">
                    留给自己的一段话
                    <span className="ut-flow-field-hint">可选</span>
                  </label>
                  <textarea
                    id="ut-closure-owner-words"
                    rows={4}
                    disabled={Boolean(busyAction)}
                    value={ownerWords}
                    data-testid="closure-owner-words"
                    onChange={(e) => setOwnerWords(e.target.value)}
                    placeholder="用自己的话记下这一趟走完后的体会、意外之处，或下次想记住的一个提醒…"
                    className="ut-flow-textarea"
                  />
                </div>
              </div>

              {error ? (
                <div className="ut-flow-error" role="alert" data-testid="closure-error">
                  {error}
                </div>
              ) : null}
            </section>
          </div>
        </div>

        <footer className="ut-flow-footer">
          <button
            type="button"
            disabled={Boolean(busyAction)}
            data-testid="closure-action-quick-done"
            onClick={() => void runAction('quick_done')}
            className="ut-btn-ghost px-3 py-1.5 text-xs text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] disabled:opacity-50"
          >
            {busyAction === 'quick_done' ? '处理中…' : '直接标完，暂不复盘'}
          </button>

          <div className="ut-flow-footer-actions">
            <button
              type="button"
              disabled={Boolean(busyAction)}
              data-testid="closure-action-deep-chat"
              onClick={() => void runAction('deep_chat')}
              className="ut-btn-sec px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1.5 disabled:opacity-50"
            >
              <Icon name="chat" size={12} />
              <span>{busyAction === 'deep_chat' ? '送入主对话中…' : '进主对话深聊复盘'}</span>
            </button>
            <button
              type="button"
              disabled={Boolean(busyAction)}
              data-testid="closure-action-archive"
              onClick={() => void runAction('archive')}
              className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium inline-flex items-center gap-1.5 disabled:opacity-50"
            >
              <Icon name="check" size={12} />
              <span>{busyAction === 'archive' ? '落档中…' : '落档收尾复盘'}</span>
            </button>
          </div>
        </footer>
      </div>
    </div>
  )
}
