import { useCallback, useEffect, useState } from 'react'
import type { FormPayload } from '../../../../../protocol/api/config-form.ts'
import type { MirrorHypothesis, MirrorRes } from '../../../../../protocol/api/ledgers.ts'
import { fetchMirror, type ReadConn } from '../../../../shared/src/w5/fetch.ts'
import { conn as defaultConn, w5 } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { toast } from '../ui.tsx'
import '../../styles/lens-chat.css'
import { BaziChartCard } from './BaziChartCard.tsx'
import { CityPicker, ShichenPicker } from './CityPicker.tsx'
import { ZiweiChartCard } from './ZiweiChartCard.tsx'
import {
  extractBirthDraft,
  mergeBirthIntoProfileValues,
  validateInlineBirthDraft,
  writeMirrorDismissed,
  type InlineBirthDraft,
} from './chat-helpers.ts'

export type FirstImpressionMirrorCardProps = {
  /** Optional pre-loaded MirrorRes (used in SSR tests or hydrated handoffs). */
  initialData?: MirrorRes | null
  /** Optional ReadConn override (pass `null` for offline/static render). */
  conn?: ReadConn | null
  /** Persist dismiss state into sessionStorage when user skips/closes (default true). */
  persistDismiss?: boolean
  onDismiss?: () => void
  onBirthSaved?: () => void
  onOpenVoiceSetup?: () => void
  className?: string
}

type ChartPreviewTab = 'bazi' | 'ziwei' | 'split'

type SettledFeedback = {
  feeling: 'resonant' | 'not_quite'
  note?: string
}

/**
 * Quiet, dismissible Porcelain-Slate cold-start card ("初识镜像"):
 * - When `!birth_ready`: compact inline Solar/Lunar birth entry with CityPicker + ShichenPicker
 *   that hash-lock saves `/api/v1/self/profile` and immediately reloads `/api/v1/lenses/mirror`.
 * - When `birth_ready`: compact Bazi + Ziwei visual preview + 3 plain-Chinese hypotheses with
 *   1-click calibration (`戳中了` / `不太像，我其实是…`) and calm CTA to draft `VOICE.md`.
 */
export function FirstImpressionMirrorCard({
  initialData,
  conn,
  persistDismiss = true,
  onDismiss,
  onBirthSaved,
  onOpenVoiceSetup,
  className = '',
}: FirstImpressionMirrorCardProps) {
  const activeConn: ReadConn | null = conn === undefined ? defaultConn : conn

  const [data, setData] = useState<MirrorRes | null>(initialData ?? null)
  const [loading, setLoading] = useState(() => initialData === undefined)
  const [loadErr, setLoadErr] = useState<string | null>(null)

  // Inline birth entry state (used when !birth_ready)
  const [draft, setDraft] = useState<InlineBirthDraft>(() => extractBirthDraft(null))
  const [savingBirth, setSavingBirth] = useState(false)
  const [birthErr, setBirthErr] = useState<string | null>(null)

  // Compact chart switcher when birth_ready
  const [chartTab, setChartTab] = useState<ChartPreviewTab>(() =>
    initialData?.bazi ? 'bazi' : initialData?.ziwei ? 'ziwei' : 'bazi',
  )

  // Optimistic hypothesis calibration state
  const [settledById, setSettledById] = useState<Record<string, SettledFeedback>>(() => {
    const init: Record<string, SettledFeedback> = {}
    for (const h of initialData?.hypotheses ?? []) {
      if (h.feedback === 'resonant' || h.feedback === 'not_quite') {
        init[h.id] = { feeling: h.feedback, note: h.owner_note }
      }
    }
    return init
  })
  const [editingNoteId, setEditingNoteId] = useState<string | null>(null)
  const [noteDraftById, setNoteDraftById] = useState<Record<string, string>>({})
  const [submittingId, setSubmittingId] = useState<string | null>(null)
  const [feedbackErr, setFeedbackErr] = useState<string | null>(null)

  const syncSettledFromRes = useCallback((res: MirrorRes) => {
    setSettledById((prev) => {
      const next = { ...prev }
      for (const h of res.hypotheses) {
        if (h.feedback === 'resonant' || h.feedback === 'not_quite') {
          next[h.id] = { feeling: h.feedback, note: h.owner_note }
        }
      }
      return next
    })
    if (res.bazi) setChartTab((cur) => (cur === 'split' ? 'split' : 'bazi'))
    else if (res.ziwei) setChartTab('ziwei')
  }, [])

  const reloadMirror = useCallback(async () => {
    if (!activeConn || !activeConn.live) {
      setLoading(false)
      return
    }
    setLoading(true)
    setLoadErr(null)
    const res = await fetchMirror(activeConn)
    setLoading(false)
    if (res.ok) {
      setData(res.data)
      syncSettledFromRes(res.data)
    } else {
      setLoadErr(res.error)
    }
  }, [activeConn, syncSettledFromRes])

  useEffect(() => {
    if (initialData !== undefined) return
    void reloadMirror()
  }, [initialData, reloadMirror])

  // Pre-hydrate inline birth draft from existing /api/v1/self/profile when !birth_ready
  useEffect(() => {
    if (!data || data.birth_ready || !activeConn || !activeConn.live) return
    let alive = true
    void activeConn
      .request('GET', '/api/v1/self/profile')
      .then((res) => {
        if (!alive || res.status !== 200) return
        const form = res.body as FormPayload | null
        if (form?.values) {
          setDraft((prev) => {
            if (prev.date || prev.place) return prev
            return extractBirthDraft(form.values)
          })
        }
      })
      .catch(() => {})
    return () => {
      alive = false
    }
  }, [data, activeConn])

  const handleDismiss = () => {
    if (persistDismiss) writeMirrorDismissed(true)
    onDismiss?.()
  }

  const handleSaveBirth = async () => {
    setBirthErr(null)
    const validationErr = validateInlineBirthDraft(draft)
    if (validationErr) {
      setBirthErr(validationErr)
      return
    }
    if (!activeConn || !activeConn.live) {
      setBirthErr('主节点暂未连上，连上后再保存即可')
      return
    }

    setSavingBirth(true)
    try {
      // Read latest /api/v1/self/profile hash & values first so hash-lock succeeds cleanly
      // and existing lenses settings are preserved.
      const profRes = await activeConn.request('GET', '/api/v1/self/profile')
      if (profRes.status !== 200 || !profRes.body) {
        setBirthErr('读取个人档案失败，请稍后重试')
        return
      }
      const form = profRes.body as FormPayload
      const mergedValues = mergeBirthIntoProfileValues(form.values, draft)
      const saveRes = await w5.saveProfile(mergedValues, form.hash)
      if (!saveRes.ok) {
        const body = saveRes.body as { error?: string; errors?: Array<{ message?: string }> } | undefined
        const msg = body?.errors?.[0]?.message || body?.error || saveRes.error || '保存出生信息失败'
        setBirthErr(msg)
        return
      }
      toast.success('已保存出生信息（仅存在你的主节点 self.yaml）')
      onBirthSaved?.()
      await reloadMirror()
    } catch (e) {
      setBirthErr(e instanceof Error ? e.message : '保存出生信息时连接中断')
    } finally {
      setSavingBirth(false)
    }
  }

  const submitCalibration = async (
    h: MirrorHypothesis,
    feeling: 'resonant' | 'not_quite',
    note?: string,
  ) => {
    const cleanNote = note?.trim() || undefined
    const prevSettled = settledById[h.id]
    setFeedbackErr(null)
    setSubmittingId(h.id)
    // Optimistically settle the hypothesis card immediately
    setSettledById((cur) => ({ ...cur, [h.id]: { feeling, note: cleanNote } }))
    setEditingNoteId((cur) => (cur === h.id ? null : cur))

    try {
      const res = await w5.submitMirrorFeedback({
        hypothesis_id: h.id,
        hypothesis_text: `${h.title}：${h.body}`,
        feeling,
        ...(cleanNote ? { note: cleanNote } : {}),
        ...(data?.reading_id ? { reading_id: data.reading_id } : {}),
        seed_self: true,
      })
      if (!res.ok) {
        setSettledById((cur) => {
          const copy = { ...cur }
          if (prevSettled) copy[h.id] = prevSettled
          else delete copy[h.id]
          return copy
        })
        setFeedbackErr(res.error || '未能记入校准反馈，请稍后重试')
      }
    } catch (e) {
      setSettledById((cur) => {
        const copy = { ...cur }
        if (prevSettled) copy[h.id] = prevSettled
        else delete copy[h.id]
        return copy
      })
      setFeedbackErr(e instanceof Error ? e.message : '提交校准反馈时连接中断')
    } finally {
      setSubmittingId((cur) => (cur === h.id ? null : cur))
    }
  }

  const hasBazi = Boolean(data?.bazi)
  const hasZiwei = Boolean(data?.ziwei)
  const settledCount = Object.keys(settledById).length

  return (
    <section
      className={`ut-mirror-shell ${className}`.trim()}
      data-testid="first-impression-mirror-card"
      data-birth-ready={data?.birth_ready ? 'true' : 'false'}
      aria-label="初识镜像"
    >
      <header className="ut-mirror-head">
        <div className="min-w-0 flex-1 flex flex-col gap-1">
          <div className="flex items-center gap-2 flex-wrap">
            <Icon name="sparkle" size={14} className="text-[var(--accent)] shrink-0" />
            <h3 className="text-sm font-semibold text-[var(--ink-primary)] tracking-tight m-0">
              {data?.birth_ready ? '初识镜像 · 命盘初印象与自我校准' : '初识镜像 · 认识你的节奏'}
            </h3>
            {data?.birth_ready && settledCount > 0 ? (
              <span className="ut-mirror-settled-pill ut-num" data-testid="mirror-settled-summary">
                <Icon name="check" size={11} />
                <span>已校准 {settledCount}/{data.hypotheses.length || 3}</span>
              </span>
            ) : null}
          </div>
          <p className="text-xs text-[var(--ink-secondary)] leading-relaxed m-0">
            {data?.birth_ready
              ? (data.intro?.trim() || '先用八字与紫微合看三条初印象假设，贴不贴都以你的真实体验为准。')
              : '填一次出生信息（仅保存在你的主节点 self.yaml，绝不外泄），即可立刻生成八字与紫微初盘并给出三条可校准的自我假设。'}
          </p>
        </div>
        <button
          type="button"
          data-testid="mirror-dismiss-btn"
          aria-label="收起初识镜像"
          title="收起"
          onClick={handleDismiss}
          className="p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors shrink-0"
        >
          <Icon name="close" size={14} />
        </button>
      </header>

      <div className="ut-mirror-body">
        {loading && !data ? (
          <div data-testid="mirror-loading" className="py-4 text-xs text-[var(--ink-tertiary)] flex items-center gap-2">
            <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
            <span>正在生成初识镜像…</span>
          </div>
        ) : loadErr && !data ? (
          <div className="flex items-center justify-between gap-3 px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] border border-[var(--status-danger)]/25 text-xs text-[var(--status-danger)]">
            <span>{loadErr}</span>
            <button type="button" onClick={() => void reloadMirror()} className="underline underline-offset-2 shrink-0">
              重试
            </button>
          </div>
        ) : !data || !data.birth_ready ? (
          /* ── Cold-Start Inline Birth Entry (!birth_ready) ── */
          <div className="flex flex-col gap-3" data-testid="mirror-birth-form">
            <div className="ut-mirror-birth-grid">
              {/* Calendar Toggle + Optional Leap Month */}
              <div className="ut-mirror-field">
                <span className="ut-mirror-label">历法</span>
                <div className="flex items-center gap-2.5 flex-wrap">
                  <div className="ut-mirror-seg" role="group" aria-label="选择公历或农历">
                    <button
                      type="button"
                      data-testid="mirror-cal-solar"
                      data-active={draft.calendar === 'solar' ? 'true' : 'false'}
                      aria-pressed={draft.calendar === 'solar'}
                      onClick={() => setDraft((d) => ({ ...d, calendar: 'solar', leap_month: false }))}
                      className="ut-mirror-seg-btn"
                    >
                      公历
                    </button>
                    <button
                      type="button"
                      data-testid="mirror-cal-lunar"
                      data-active={draft.calendar === 'lunar' ? 'true' : 'false'}
                      aria-pressed={draft.calendar === 'lunar'}
                      onClick={() => setDraft((d) => ({ ...d, calendar: 'lunar' }))}
                      className="ut-mirror-seg-btn"
                    >
                      农历
                    </button>
                  </div>
                  {draft.calendar === 'lunar' ? (
                    <label className="inline-flex items-center gap-1.5 text-xs text-[var(--ink-secondary)] select-none">
                      <input
                        type="checkbox"
                        data-testid="mirror-leap-month"
                        checked={draft.leap_month}
                        onChange={(e) => setDraft((d) => ({ ...d, leap_month: e.target.checked }))}
                        className="rounded border-[var(--border-strong)] accent-[var(--accent)]"
                      />
                      <span>闰月</span>
                    </label>
                  ) : null}
                </div>
              </div>

              {/* Gender Selector */}
              <div className="ut-mirror-field">
                <span className="ut-mirror-label">性别（用于大运顺逆排盘）</span>
                <div className="ut-mirror-seg" role="group" aria-label="选择性别">
                  <button
                    type="button"
                    data-testid="mirror-gender-female"
                    data-active={draft.gender === 'female' ? 'true' : 'false'}
                    aria-pressed={draft.gender === 'female'}
                    onClick={() => setDraft((d) => ({ ...d, gender: 'female' }))}
                    className="ut-mirror-seg-btn"
                  >
                    女
                  </button>
                  <button
                    type="button"
                    data-testid="mirror-gender-male"
                    data-active={draft.gender === 'male' ? 'true' : 'false'}
                    aria-pressed={draft.gender === 'male'}
                    onClick={() => setDraft((d) => ({ ...d, gender: 'male' }))}
                    className="ut-mirror-seg-btn"
                  >
                    男
                  </button>
                </div>
              </div>

              {/* Birth Date */}
              <label className="ut-mirror-field">
                <span className="ut-mirror-label">
                  {draft.calendar === 'lunar' ? '农历出生日期（YYYY-MM-DD）' : '出生日期'}
                </span>
                {draft.calendar === 'lunar' ? (
                  <input
                    type="text"
                    inputMode="numeric"
                    data-testid="mirror-date-input"
                    value={draft.date}
                    onChange={(e) => setDraft((d) => ({ ...d, date: e.target.value }))}
                    placeholder="例如 1995-04-12"
                    className="ut-mirror-input font-mono ut-num"
                  />
                ) : (
                  <input
                    type="date"
                    data-testid="mirror-date-input"
                    value={draft.date}
                    onChange={(e) => setDraft((d) => ({ ...d, date: e.target.value }))}
                    className="ut-mirror-input font-mono ut-num"
                  />
                )}
              </label>

              {/* Birth Time */}
              <label className="ut-mirror-field">
                <span className="ut-mirror-label">出生时间（24 小时制）</span>
                <input
                  type="time"
                  data-testid="mirror-time-input"
                  value={draft.time}
                  onChange={(e) => setDraft((d) => ({ ...d, time: e.target.value, shichen: '' }))}
                  className="ut-mirror-input font-mono ut-num"
                />
              </label>

              {/* Collapsible ShichenPicker for users unsure of exact minutes */}
              <div className="ut-mirror-field ut-mirror-field-full">
                <ShichenPicker
                  value={draft.shichen}
                  time={draft.time}
                  collapsible
                  defaultOpen={false}
                  compact
                  onChange={(sc) =>
                    setDraft((d) => ({
                      ...d,
                      shichen: sc.shichen,
                      time: sc.midpoint,
                    }))
                  }
                />
              </div>

              {/* Searchable CityPicker — NO raw longitude required */}
              <div className="ut-mirror-field ut-mirror-field-full">
                <span className="ut-mirror-label">出生城市（用于真太阳时校准）</span>
                <CityPicker
                  place={draft.place}
                  longitude={draft.longitude}
                  timezone={draft.timezone}
                  conn={activeConn}
                  compact
                  onChange={(city) =>
                    setDraft((d) => ({
                      ...d,
                      place: city.place,
                      longitude: city.longitude,
                      timezone: city.timezone,
                    }))
                  }
                />
              </div>
            </div>

            {birthErr ? (
              <div
                role="alert"
                data-testid="mirror-birth-error"
                className="px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] border border-[var(--status-danger)]/25 text-xs text-[var(--status-danger)]"
              >
                {birthErr}
              </div>
            ) : null}

            <div className="flex items-center justify-between gap-3 flex-wrap pt-1 border-t border-[var(--border-subtle)]">
              <button
                type="button"
                data-testid="mirror-skip-btn"
                onClick={handleDismiss}
                className="ut-btn-ghost px-3 py-1.5 text-xs text-[var(--ink-secondary)]"
              >
                暂不填写，先聊聊
              </button>
              <button
                type="button"
                data-testid="mirror-birth-submit"
                disabled={savingBirth}
                onClick={() => void handleSaveBirth()}
                className="ut-btn-primary px-4 py-1.5 text-xs font-medium inline-flex items-center gap-1.5"
              >
                <Icon name="sparkle" size={12} />
                <span>{savingBirth ? '排盘保存中…' : '保存并生成初识镜像'}</span>
              </button>
            </div>
          </div>
        ) : (
          /* ── Birth-Ready Mirror View (Compact Charts + 3 Hypotheses + Calibration) ── */
          <>
            {(hasBazi || hasZiwei) ? (
              <div className="flex flex-col gap-2.5" data-testid="mirror-charts-preview">
                {hasBazi && hasZiwei ? (
                  <div className="flex items-center justify-between gap-2 flex-wrap">
                    <div className="ut-mirror-seg" role="tablist" aria-label="命盘初览切换">
                      <button
                        type="button"
                        role="tab"
                        aria-selected={chartTab === 'bazi'}
                        data-active={chartTab === 'bazi' ? 'true' : 'false'}
                        data-testid="mirror-tab-bazi"
                        onClick={() => setChartTab('bazi')}
                        className="ut-mirror-seg-btn"
                      >
                        八字四柱
                      </button>
                      <button
                        type="button"
                        role="tab"
                        aria-selected={chartTab === 'ziwei'}
                        data-active={chartTab === 'ziwei' ? 'true' : 'false'}
                        data-testid="mirror-tab-ziwei"
                        onClick={() => setChartTab('ziwei')}
                        className="ut-mirror-seg-btn"
                      >
                        紫微十二宫
                      </button>
                      <button
                        type="button"
                        role="tab"
                        aria-selected={chartTab === 'split'}
                        data-active={chartTab === 'split' ? 'true' : 'false'}
                        data-testid="mirror-tab-split"
                        onClick={() => setChartTab('split')}
                        className="ut-mirror-seg-btn"
                      >
                        双盘并看
                      </button>
                    </div>
                    <span className="text-[11px] text-[var(--ink-tertiary)]">
                      排盘仅作节律参考，随时可在「设置 → 个人资料」微调
                    </span>
                  </div>
                ) : null}

                {chartTab === 'split' && data.bazi && data.ziwei ? (
                  <div className="ut-mirror-charts-split">
                    <BaziChartCard chart={data.bazi} compact />
                    <ZiweiChartCard chart={data.ziwei} compact />
                  </div>
                ) : chartTab === 'ziwei' && data.ziwei ? (
                  <ZiweiChartCard chart={data.ziwei} compact />
                ) : data.bazi ? (
                  <BaziChartCard chart={data.bazi} compact />
                ) : data.ziwei ? (
                  <ZiweiChartCard chart={data.ziwei} compact />
                ) : null}
              </div>
            ) : null}

            {/* 3 Plain-Chinese Mirror Hypotheses */}
            {data.hypotheses.length > 0 ? (
              <div className="ut-mirror-hypotheses" data-testid="mirror-hypotheses-list">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs font-medium text-[var(--ink-secondary)]">
                    三条初印象假设（点一下帮你校准画像）
                  </span>
                  <span className="text-[11px] text-[var(--ink-tertiary)]">你的原话永远高于盘面</span>
                </div>

                {feedbackErr ? (
                  <div
                    role="alert"
                    className="px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] border border-[var(--status-danger)]/25 text-xs text-[var(--status-danger)]"
                  >
                    {feedbackErr}
                  </div>
                ) : null}

                {data.hypotheses.map((h, i) => {
                  const settled = settledById[h.id]
                  const isEditing = editingNoteId === h.id
                  const isBusy = submittingId === h.id
                  const noteDraft = noteDraftById[h.id] ?? ''
                  return (
                    <article
                      key={h.id}
                      data-testid={`mirror-hypothesis-${h.id}`}
                      data-settled={settled ? 'true' : 'false'}
                      className="ut-mirror-hyp-item"
                    >
                      <div className="flex items-start gap-2.5">
                        <span className="ut-mirror-hyp-idx">{String(h.index || i + 1).padStart(2, '0')}</span>
                        <div className="min-w-0 flex-1 flex flex-col gap-1">
                          <div className="text-[13.5px] font-semibold text-[var(--ink-primary)] leading-snug">
                            {h.title}
                          </div>
                          <p className="text-xs text-[var(--ink-secondary)] leading-relaxed m-0">
                            {h.body}
                          </p>
                          {h.source_cue ? (
                            <div className="text-[11px] text-[var(--ink-tertiary)]">
                              线索：{h.source_cue}
                            </div>
                          ) : null}
                        </div>
                      </div>

                      {settled ? (
                        <div className="flex items-center justify-between gap-2 flex-wrap pt-1 border-t border-[var(--border-subtle)]/70">
                          <span
                            className="ut-mirror-settled-pill"
                            data-testid={`mirror-settled-${h.id}`}
                          >
                            <Icon name="check" size={11} />
                            <span>
                              已记入你的节奏画像 · {settled.feeling === 'resonant' ? '戳中了' : '已按你的原话修正'}
                            </span>
                          </span>
                          {settled.note ? (
                            <span className="text-xs text-[var(--ink-secondary)] truncate max-w-[340px]">
                              「{settled.note}」
                            </span>
                          ) : null}
                        </div>
                      ) : (
                        <div className="flex flex-col gap-2 pt-1 border-t border-[var(--border-subtle)]/70">
                          <div className="flex items-center gap-2 flex-wrap">
                            <button
                              type="button"
                              disabled={isBusy}
                              data-testid={`mirror-btn-resonant-${h.id}`}
                              onClick={() => void submitCalibration(h, 'resonant')}
                              className="ut-btn-sec px-2.5 py-1 text-xs inline-flex items-center gap-1"
                            >
                              <Icon name="check" size={12} className="text-[var(--status-ok)]" />
                              <span>戳中了</span>
                            </button>
                            <button
                              type="button"
                              disabled={isBusy}
                              data-testid={`mirror-btn-notquite-${h.id}`}
                              onClick={() => setEditingNoteId((cur) => (cur === h.id ? null : h.id))}
                              className="ut-btn-ghost px-2.5 py-1 text-xs text-[var(--ink-secondary)]"
                            >
                              不太像，我其实是…
                            </button>
                          </div>

                          {isEditing ? (
                            <div className="flex items-center gap-2" data-testid={`mirror-note-row-${h.id}`}>
                              <input
                                type="text"
                                data-testid={`mirror-note-input-${h.id}`}
                                value={noteDraft}
                                onChange={(e) =>
                                  setNoteDraftById((prev) => ({ ...prev, [h.id]: e.target.value }))
                                }
                                placeholder="写一句你平时真实的样子（例如：我压力大时会先沉默再拆解）"
                                className="ut-mirror-input flex-1 text-xs"
                              />
                              <button
                                type="button"
                                disabled={isBusy}
                                data-testid={`mirror-note-save-${h.id}`}
                                onClick={() => void submitCalibration(h, 'not_quite', noteDraft)}
                                className="ut-btn-primary px-3 py-1.5 text-xs font-medium shrink-0"
                              >
                                保存
                              </button>
                            </div>
                          ) : null}
                        </div>
                      )}
                    </article>
                  )
                })}
              </div>
            ) : null}

            {/* Voice card CTA when !voice_ready */}
            {data.voice_ready === false && onOpenVoiceSetup ? (
              <div className="ut-mirror-voice-bar" data-testid="mirror-voice-cta-bar">
                <div className="min-w-0 flex-1 flex flex-col gap-0.5">
                  <span className="text-xs font-medium text-[var(--ink-primary)]">
                    顺手定一下你受用的沟通口吻
                  </span>
                  <span className="text-[11.5px] text-[var(--ink-secondary)]">
                    结合刚才的节奏印象拟一版语气草案，你点头确认后才会写进 VOICE.md。
                  </span>
                </div>
                <button
                  type="button"
                  data-testid="mirror-voice-cta"
                  onClick={onOpenVoiceSetup}
                  className="ut-btn-primary px-3 py-1.5 text-xs font-medium shrink-0"
                >
                  据此起草我的语气卡 (VOICE.md)
                </button>
              </div>
            ) : null}
          </>
        )}
      </div>
    </section>
  )
}
