import { useEffect, useId, useMemo, useState } from 'react'
import type { Matter, Outlook, Reading } from '../../../../../protocol/api/entities.ts'
import type { LensesRes } from '../../../../../protocol/api/ledgers.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { LensChartCard } from '../../components/lens/LensChartCard.tsx'
import { toast } from '../../components/ui.tsx'
import { store, w5 } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { localDateStr, useHubGet } from '../../lib/workbench.ts'
import { useList } from '../../store/hooks.ts'
import '../../styles/matter-flows.css'
import { inferBirthReady } from '../reflect/lens-reflect-helpers.ts'
import {
  buildLaunchReadingPayload,
  buildLaunchRevisitPresets,
  buildMatterCreatePayload,
  createDefaultLaunchDraft,
  extractCreatedMatter,
  extractCreatedReading,
  formatOutlookHorizonCue,
  LAUNCH_CAST_METHODS,
  LAUNCH_LENS_PRESETS,
  mergeOutlooks,
  selectRelevantPeriodOutlooks,
  type LaunchLensPresetId,
  type MatterLaunchDraft,
} from './matter-flows-helpers.ts'

export {
  buildLaunchReadingPayload,
  buildLaunchRevisitPresets,
  buildMatterCreatePayload,
  createDefaultLaunchDraft,
  LAUNCH_CAST_METHODS,
  LAUNCH_LENS_PRESETS,
  selectRelevantPeriodOutlooks,
  type LaunchLensPresetId,
  type MatterLaunchDraft,
}

export type MatterLaunchResult = {
  matter: Matter | null
  reading: Reading | null
  readingError?: string | null
}

export type MatterLaunchDrawerProps = {
  open: boolean
  onClose: () => void
  onCreated?: (matter: Matter | null, reading: Reading | null) => void
  onOpenMatter?: (matterId: string) => void
  /** Optional parent mainline when launching a sub-matter. */
  parentMatter?: Matter | null
  /** Optional fixtures & initial states for SSR and unit verification. */
  initialOutlooks?: readonly Outlook[]
  initialDraft?: Partial<MatterLaunchDraft>
  initialResult?: MatterLaunchResult | null
  today?: string
  birthReady?: boolean | null
}

/**
 * Calm, restrained 1-minute Matter Launch Wizard ("起局向导"):
 *   Step 1 — 放进当下节律 (month/week outlooks, omitted cleanly if none)
 *   Step 2 — 写一句发心与收尾条件 (title, domain, intention, direction, close_condition)
 *   Step 3 — 可选起一门视角 (unchecked by default, never forced; instant <LensChartCard compact /> result)
 */
export function MatterLaunchDrawer({
  open,
  onClose,
  onCreated,
  onOpenMatter,
  parentMatter = null,
  initialOutlooks,
  initialDraft,
  initialResult = null,
  today,
  birthReady,
}: MatterLaunchDrawerProps) {
  const titleId = useId()
  const effectiveToday = today ?? localDateStr(0)
  const storeOutlooks = useList(store, 'outlook')

  // Pull current-period outlooks on demand when drawer opens (unless injected by test/SSR).
  const { data: outlooksRes } = useHubGet<{ seq: number; outlooks: Outlook[] }>(
    open && initialOutlooks === undefined ? '/api/v1/outlooks' : null,
  )
  const { data: lensesRes } = useHubGet<LensesRes>(
    open && birthReady === undefined ? '/api/v1/lenses' : null,
  )

  useEffect(() => {
    if (!outlooksRes?.outlooks) return
    for (const o of outlooksRes.outlooks) store.current('outlook', o, outlooksRes.seq)
  }, [outlooksRes])

  const periodOutlooks = useMemo(() => {
    const merged =
      initialOutlooks !== undefined
        ? initialOutlooks
        : mergeOutlooks(
            outlooksRes?.outlooks,
            storeOutlooks.map((r) => r.data),
          )
    return selectRelevantPeriodOutlooks(merged, 2)
  }, [initialOutlooks, outlooksRes, storeOutlooks])

  const effectiveBirthReady = useMemo(
    () => inferBirthReady(birthReady ?? null, lensesRes?.lenses ?? []),
    [birthReady, lensesRes],
  )

  const revisitPresets = useMemo(() => buildLaunchRevisitPresets(effectiveToday), [effectiveToday])

  const [draft, setDraft] = useState<MatterLaunchDraft>(() =>
    createDefaultLaunchDraft({
      ...(parentMatter
        ? {
            parent_id: Number(parentMatter.id),
            domain: parentMatter.domain === 'personal' ? 'personal' : 'work',
          }
        : {}),
      ...initialDraft,
    }),
  )
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [result, setResult] = useState<MatterLaunchResult | null>(initialResult)

  // Reset form cleanly whenever the drawer re-opens fresh.
  useEffect(() => {
    if (!open) return
    setDraft(
      createDefaultLaunchDraft({
        ...(parentMatter
          ? {
              parent_id: Number(parentMatter.id),
              domain: parentMatter.domain === 'personal' ? 'personal' : 'work',
            }
          : {}),
        ...initialDraft,
      }),
    )
    setError(null)
    setResult(initialResult)
    setSubmitting(false)
  }, [open, parentMatter, initialDraft, initialResult])

  // Close on Escape when idle.
  useEffect(() => {
    if (!open) return
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !submitting) {
        e.preventDefault()
        onClose()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [open, submitting, onClose])

  if (!open) return null

  const activePreset =
    LAUNCH_LENS_PRESETS.find((p) => p.id === draft.lensPreset) ?? LAUNCH_LENS_PRESETS[0]!
  const baziBirthHint = draft.attachLens && activePreset.needsBirth && !effectiveBirthReady
  const canSubmit = !submitting && draft.title.trim().length > 0

  const handleSubmit = async () => {
    if (!canSubmit) return
    const createPayload = buildMatterCreatePayload(draft)
    if (!createPayload) return

    setSubmitting(true)
    setError(null)

    const createRes = await w5.createMatter(createPayload)
    if (!createRes.ok) {
      setSubmitting(false)
      setError(createRes.error || '新建事项未成功，请稍后再试')
      return
    }

    const createdMatter = extractCreatedMatter(createRes.body)
    if (createdMatter) {
      store.current('matter', createdMatter, createRes.seq)
    }

    const createdNumId = createdMatter ? Number(createdMatter.id) : NaN
    const readingPayload =
      draft.attachLens && Number.isInteger(createdNumId) && createdNumId > 0
        ? buildLaunchReadingPayload(draft, createdNumId)
        : null

    if (!readingPayload) {
      setSubmitting(false)
      toast.success(`已立起「${createdMatter?.title || createPayload.title}」`)
      onCreated?.(createdMatter, null)
      onClose()
      return
    }

    const askRes = await w5.askReading(readingPayload)
    setSubmitting(false)

    if (askRes.ok) {
      const createdReading = extractCreatedReading(askRes.body)
      if (createdReading) {
        store.current('reading', createdReading, askRes.seq)
      }
      setResult({ matter: createdMatter, reading: createdReading, readingError: null })
      onCreated?.(createdMatter, createdReading)
      return
    }

    // Matter succeeded even if optional reading failed (e.g. missing birth profile for bazi:month).
    setResult({
      matter: createdMatter,
      reading: null,
      readingError: askRes.error || '可选视角起盘未完成，事项本身已正常建好',
    })
    onCreated?.(createdMatter, null)
  }

  // Dynamic calm step numbering when Step 1 is omitted because there are no current-period outlooks.
  const hasStep1 = periodOutlooks.length > 0
  const step2Num = hasStep1 ? '2' : '1'
  const step3Num = hasStep1 ? '3' : '2'

  return (
    <div
      className="ut-flow-backdrop"
      data-testid="matter-launch-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget && !submitting) onClose()
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        className="ut-flow-dialog"
        data-testid="matter-launch-drawer"
      >
        <header className="ut-flow-header">
          <div className="ut-flow-title-group">
            <span className="ut-flow-eyebrow">起局向导 · 1 分钟理清起点</span>
            <h2 id={titleId} className="ut-flow-title">
              {parentMatter ? `在「${parentMatter.title || `事项 #${parentMatter.id}`}」下起一件子事` : '起一件新事'}
            </h2>
            <p className="ut-flow-subtitle">
              写清发心与收尾条件即可开动；视角参考完全可选，由你决定要不要挂。
            </p>
          </div>
          <button
            type="button"
            disabled={submitting}
            onClick={onClose}
            aria-label="关闭起局向导"
            data-testid="matter-launch-close"
            className="ut-flow-close"
          >
            <Icon name="close" size={16} />
          </button>
        </header>

        <div className="ut-flow-body">
          {result ? (
            /* ── Result Stage after Optional Lens Cast ── */
            <div className="flex flex-col gap-3" data-testid="matter-launch-result">
              <div className="ut-flow-result-banner">
                <Icon name="check" size={15} />
                <span>
                  已立起「{result.matter?.title || draft.title.trim()}」
                  {result.reading ? '，并已将这次视角参考挂到这件事下。' : '。'}
                </span>
              </div>

              {result.readingError ? (
                <div className="ut-flow-warn-note" data-testid="matter-launch-reading-warn">
                  事项已建好，但顺手起盘暂未完成：{result.readingError}
                </div>
              ) : null}

              {result.reading?.chart_data ? (
                <div data-testid="matter-launch-result-chart">
                  <LensChartCard
                    chart={result.reading.chart_data}
                    compact
                    frozenHash={result.reading.frozen_hash}
                    interpretationMode={result.reading.interpretation_mode}
                    animateCast={result.reading.lens === 'liuyao'}
                  />
                </div>
              ) : result.reading ? (
                <div className="ut-flow-whisper" data-testid="matter-launch-result-queued">
                  已排上读盘（#{result.reading.id}），成盘后原文会自动冻结并留在「事收复盘」与「观照」中。
                </div>
              ) : null}

              {result.reading?.notice && result.reading.notice.length > 0 ? (
                <div className="ut-flow-section">
                  <div className="text-xs font-medium text-[var(--ink-secondary)]">当下留意</div>
                  <div className="flex flex-col gap-1">
                    {result.reading.notice.slice(0, 3).map((line, i) => (
                      <div key={i} className="text-xs text-[var(--ink-primary)] leading-relaxed">
                        · {line}
                      </div>
                    ))}
                  </div>
                </div>
              ) : null}
            </div>
          ) : (
            <>
              {/* ── Step 1: 放进当下节律 (omitted cleanly when no month/week outlooks exist) ── */}
              {hasStep1 ? (
                <section className="ut-flow-section" data-testid="matter-launch-step-1">
                  <div className="ut-flow-section-head">
                    <span className="ut-flow-step-label">
                      <span className="ut-flow-step-num">1</span>
                      <span>放进当下节律</span>
                    </span>
                    <span className="ut-flow-step-note">对照本月 / 本周前瞻，先看看眼下气象</span>
                  </div>
                  <div className="ut-flow-outlook-list">
                    {periodOutlooks.map((o) => (
                      <div
                        key={o.id}
                        className="ut-flow-outlook-card"
                        data-testid={`matter-launch-outlook-${o.id}`}
                      >
                        <div className="ut-flow-outlook-meta">
                          <span className="font-medium text-[var(--ink-secondary)]">
                            {formatOutlookHorizonCue(o.horizon)}
                          </span>
                          <span className="ut-num">· {o.period}</span>
                        </div>
                        <p className="ut-flow-outlook-text">{o.text}</p>
                        {o.look_for ? (
                          <div className="ut-flow-outlook-lookfor">留意信号：{o.look_for}</div>
                        ) : null}
                      </div>
                    ))}
                  </div>
                </section>
              ) : null}

              {/* ── Step 2: 写一句发心与收尾条件 ── */}
              <section className="ut-flow-section" data-testid="matter-launch-step-2">
                <div className="ut-flow-section-head">
                  <span className="ut-flow-step-label">
                    <span className="ut-flow-step-num">{step2Num}</span>
                    <span>写一句发心与收尾条件</span>
                  </span>
                  <span className="ut-flow-step-note">先定起点与收口，不用写长篇计划</span>
                </div>

                <div className="ut-flow-field">
                  <label htmlFor="ut-launch-title" className="ut-flow-field-label">
                    这件事叫什么
                  </label>
                  <input
                    id="ut-launch-title"
                    type="text"
                    autoFocus
                    maxLength={60}
                    disabled={submitting}
                    value={draft.title}
                    data-testid="matter-launch-title"
                    onChange={(e) => setDraft((prev) => ({ ...prev, title: e.target.value }))}
                    onKeyDown={(e) => {
                      if (isComposingKey(e.nativeEvent)) return
                      if (e.key === 'Enter' && !draft.attachLens && canSubmit) {
                        e.preventDefault()
                        void handleSubmit()
                      }
                    }}
                    placeholder="例如：把个人工作流理顺 / 准备 Q3 架构评审"
                    className="ut-flow-input"
                  />
                </div>

                {!parentMatter ? (
                  <div className="ut-flow-field">
                    <span className="ut-flow-field-label">归属领域</span>
                    <div className="ut-flow-pill-row" role="radiogroup" aria-label="归属领域">
                      {([
                        { id: 'work', label: '工作' },
                        { id: 'personal', label: '私人' },
                      ] as const).map((d) => (
                        <button
                          key={d.id}
                          type="button"
                          role="radio"
                          aria-checked={draft.domain === d.id}
                          data-active={draft.domain === d.id ? 'true' : 'false'}
                          data-testid={`matter-launch-domain-${d.id}`}
                          disabled={submitting}
                          onClick={() => setDraft((prev) => ({ ...prev, domain: d.id }))}
                          className="ut-flow-chip"
                        >
                          {d.label}
                        </button>
                      ))}
                    </div>
                  </div>
                ) : null}

                <div className="ut-flow-field">
                  <label htmlFor="ut-launch-intention" className="ut-flow-field-label">
                    发心：这件事你真正想要什么？
                    <span className="ut-flow-field-hint">可选</span>
                  </label>
                  <textarea
                    id="ut-launch-intention"
                    rows={2}
                    disabled={submitting}
                    value={draft.intention}
                    data-testid="matter-launch-intention"
                    onChange={(e) => setDraft((prev) => ({ ...prev, intention: e.target.value }))}
                    placeholder="用自己的原话写一句，事收复盘时会原样对照…"
                    className="ut-flow-textarea"
                  />
                </div>

                <div className="ut-flow-field">
                  <label htmlFor="ut-launch-direction" className="ut-flow-field-label">
                    方向：当下最想走的一步
                    <span className="ut-flow-field-hint">可选</span>
                  </label>
                  <input
                    id="ut-launch-direction"
                    type="text"
                    disabled={submitting}
                    value={draft.direction}
                    data-testid="matter-launch-direction"
                    onChange={(e) => setDraft((prev) => ({ ...prev, direction: e.target.value }))}
                    placeholder="例如：先把边界和关键人沟通清楚，再定方案"
                    className="ut-flow-input"
                  />
                </div>

                <div className="ut-flow-field">
                  <label htmlFor="ut-launch-close" className="ut-flow-field-label">
                    收尾条件：做到什么算告一段落？
                    <span className="ut-flow-field-hint">可选</span>
                  </label>
                  <input
                    id="ut-launch-close"
                    type="text"
                    disabled={submitting}
                    value={draft.close_condition}
                    data-testid="matter-launch-close-condition"
                    onChange={(e) => setDraft((prev) => ({ ...prev, close_condition: e.target.value }))}
                    placeholder="例如：评审拍板并稳定跑通一周 / 某个明确日期"
                    className="ut-flow-input"
                  />
                </div>
              </section>

              {/* ── Step 3: 可选起一门视角（默认不勾，绝不强迫） ── */}
              <section className="ut-flow-section" data-testid="matter-launch-step-3">
                <div className="ut-flow-section-head">
                  <span className="ut-flow-step-label">
                    <span className="ut-flow-step-num">{step3Num}</span>
                    <span>可选起一门视角</span>
                  </span>
                  <span className="ut-flow-step-note">默认不勾，需要多一面镜子时再开</span>
                </div>

                <label className="ut-flow-toggle-row" data-testid="matter-launch-lens-toggle-row">
                  <input
                    type="checkbox"
                    checked={draft.attachLens}
                    disabled={submitting}
                    data-testid="matter-launch-lens-toggle"
                    onChange={(e) => setDraft((prev) => ({ ...prev, attachLens: e.target.checked }))}
                  />
                  <div className="flex flex-col gap-0.5 min-w-0">
                    <span className="text-[12.5px] font-medium text-[var(--ink-primary)]">
                      顺手起一卦 / 看当月视角挂到这件事
                    </span>
                    <span className="text-[11.5px] text-[var(--ink-tertiary)] leading-relaxed">
                      起盘后原文立即冻结，事收复盘时可对照「当时怎么看的」与「真实发生」。
                    </span>
                  </div>
                </label>

                {draft.attachLens ? (
                  <div className="ut-flow-lens-panel" data-testid="matter-launch-lens-options">
                    <div className="ut-flow-field">
                      <span className="ut-flow-field-label">选择一门视角</span>
                      <div className="ut-flow-pill-row" role="radiogroup" aria-label="选择起局视角">
                        {LAUNCH_LENS_PRESETS.map((preset) => {
                          const active = draft.lensPreset === preset.id
                          return (
                            <button
                              key={preset.id}
                              type="button"
                              role="radio"
                              aria-checked={active}
                              data-active={active ? 'true' : 'false'}
                              data-testid={`matter-launch-preset-${preset.id.replace(':', '-')}`}
                              disabled={submitting}
                              title={preset.hint}
                              onClick={() =>
                                setDraft((prev) => ({ ...prev, lensPreset: preset.id as LaunchLensPresetId }))
                              }
                              className="ut-flow-chip"
                            >
                              <span>{preset.label}</span>
                            </button>
                          )
                        })}
                      </div>
                      <span className="text-[11.5px] text-[var(--ink-tertiary)]">{activePreset.hint}</span>
                    </div>

                    {draft.lensPreset === 'liuyao:cast' ? (
                      <div className="ut-flow-field" data-testid="matter-launch-cast-methods">
                        <span className="ut-flow-field-label">六爻起卦方式</span>
                        <div className="ut-flow-pill-row" role="radiogroup" aria-label="六爻起卦方式">
                          {LAUNCH_CAST_METHODS.map((cm) => {
                            const active = draft.castMethod === cm.id
                            return (
                              <button
                                key={cm.id}
                                type="button"
                                role="radio"
                                aria-checked={active}
                                data-active={active ? 'true' : 'false'}
                                data-testid={`matter-launch-cast-${cm.id}`}
                                disabled={submitting}
                                onClick={() => setDraft((prev) => ({ ...prev, castMethod: cm.id }))}
                                className="ut-flow-chip"
                              >
                                {cm.label}
                              </button>
                            )
                          })}
                        </div>
                      </div>
                    ) : null}

                    {baziBirthHint ? (
                      <div className="ut-flow-warn-note" data-testid="matter-launch-bazi-hint">
                        八字流月需要已填出生信息；若暂未填写，可改选无需生辰的「六爻起卦」或「紫微占卜」。
                      </div>
                    ) : null}

                    <div className="ut-flow-field">
                      <label htmlFor="ut-launch-lens-q" className="ut-flow-field-label">
                        想对照看清的问题
                        <span className="ut-flow-field-hint">留空则自动沿用事项标题与发心</span>
                      </label>
                      <input
                        id="ut-launch-lens-q"
                        type="text"
                        disabled={submitting}
                        value={draft.lensQuestion}
                        data-testid="matter-launch-lens-question"
                        onChange={(e) => setDraft((prev) => ({ ...prev, lensQuestion: e.target.value }))}
                        placeholder="例如：推进这件事当下最容易疏忽的边界是什么？"
                        className="ut-flow-input"
                      />
                    </div>

                    <div className="ut-flow-field">
                      <span className="ut-flow-field-label">约定回看日期（可选）</span>
                      <div className="ut-flow-pill-row">
                        {revisitPresets.map((p) => {
                          const active = draft.revisitAt === p.date
                          return (
                            <button
                              key={p.id}
                              type="button"
                              aria-pressed={active}
                              data-active={active ? 'true' : 'false'}
                              data-testid={`matter-launch-revisit-${p.id}`}
                              disabled={submitting}
                              onClick={() =>
                                setDraft((prev) => ({
                                  ...prev,
                                  revisitAt: prev.revisitAt === p.date ? '' : p.date,
                                }))
                              }
                              className="ut-flow-chip"
                            >
                              {p.label}
                            </button>
                          )
                        })}
                        <input
                          type="date"
                          disabled={submitting}
                          value={draft.revisitAt}
                          aria-label="自定义回看日期"
                          data-testid="matter-launch-revisit-date"
                          onChange={(e) => setDraft((prev) => ({ ...prev, revisitAt: e.target.value }))}
                          className="ut-flow-input ut-num"
                          style={{ width: 'auto', padding: '4px 8px' }}
                        />
                      </div>
                    </div>
                  </div>
                ) : null}
              </section>

              {error ? (
                <div className="ut-flow-error" role="alert" data-testid="matter-launch-error">
                  {error}
                </div>
              ) : null}
            </>
          )}
        </div>

        <footer className="ut-flow-footer">
          {result ? (
            <>
              <span className="text-xs text-[var(--ink-tertiary)]">
                起局已记入事项档案，随时可在单事页回看。
              </span>
              <div className="ut-flow-footer-actions">
                <button
                  type="button"
                  onClick={onClose}
                  data-testid="matter-launch-result-done"
                  className="ut-btn-ghost px-3 py-1.5 text-xs"
                >
                  留在此页
                </button>
                {result.matter && onOpenMatter ? (
                  <button
                    type="button"
                    data-testid="matter-launch-open-matter"
                    onClick={() => {
                      const mid = result.matter!.id
                      onClose()
                      onOpenMatter(mid)
                    }}
                    className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium"
                  >
                    进入这件事 →
                  </button>
                ) : null}
              </div>
            </>
          ) : (
            <>
              <span className="text-xs text-[var(--ink-tertiary)]">
                {draft.attachLens ? '提交后将建事项并立即成盘冻结' : '仅建立事项，不附带额外打扰'}
              </span>
              <div className="ut-flow-footer-actions">
                <button
                  type="button"
                  disabled={submitting}
                  onClick={onClose}
                  className="ut-btn-ghost px-3 py-1.5 text-xs"
                >
                  取消
                </button>
                <button
                  type="button"
                  disabled={!canSubmit}
                  data-testid="matter-launch-submit"
                  onClick={() => void handleSubmit()}
                  className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium disabled:opacity-50"
                >
                  {submitting ? (draft.attachLens ? '立事起盘中…' : '建立中…') : draft.attachLens ? '立事并起盘' : '立起这件事'}
                </button>
              </div>
            </>
          )}
        </footer>
      </div>
    </div>
  )
}
