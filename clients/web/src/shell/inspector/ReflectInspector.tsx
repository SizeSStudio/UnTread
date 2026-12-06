import { useEffect, useMemo, useState } from 'react'
import { store, w5 } from '../../conn/client.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { parseMarkdown } from '../../../../shared/src/render/md.ts'
import { describe } from '../../../../shared/src/w5/describe.ts'
import { disputeOf, sideLabel } from '../../../../shared/src/w5/disagree.ts'
import { feelingName, sourceSlotName } from '../../../../shared/src/w5/labels.ts'
import { useEntity } from '../../store/hooks.ts'
import { refToInspectorSelection } from '../../components/DisagreementsSection.tsx'
import {
  formatFrozenSeal,
  LensChartCard,
} from '../../components/lens/index.ts'
import { ShareLensCardModal } from '../../components/lens/ShareLensCardModal.tsx'
import { Icon } from '../../lib/icons.tsx'
import { fmtTime, RefusalBanner, useTarget } from '../../lib/runtime.tsx'
import { localDateStr, type InspectorSelection } from '../../lib/workbench.ts'
import { Markdown } from '../../render/Markdown.tsx'
import '../../styles/lens-reflect.css'
import '../../styles/matter-flows.css'
import {
  buildClaimRevisitPayload,
  buildCrosscheckPayloadFromReading,
  CLAIM_FEELING_OPTIONS,
  formatReadingLensMethod,
  formatRevisitFeelingLabel,
  interpretationModeBadge,
  isClaimDue,
  latestRevisitNoteForShare,
  revisitsForClaim,
  sortRevisitsChronological,
  type ClaimFeeling,
} from '../../views/reflect/lens-reflect-helpers.ts'
import { SectionLabel } from './SectionLabel.tsx'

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

function RevisitBox({
  feeling,
  setFeeling,
  note,
  setNote,
  busy,
  onSubmit,
  allowEmptyNote = false,
}: {
  feeling: 'resonant' | 'neutral' | 'not_yet'
  setFeeling: (f: 'resonant' | 'neutral' | 'not_yet') => void
  note: string
  setNote: (s: string) => void
  busy: boolean
  onSubmit: () => void
  allowEmptyNote?: boolean
}) {
  const opts: { id: 'resonant' | 'neutral' | 'not_yet'; label: string }[] = [
    { id: 'resonant', label: '对上了' },
    { id: 'neutral', label: '一般' },
    { id: 'not_yet', label: '还没应验' },
  ]
  return (
    <div className="pt-2 border-t border-[var(--border-subtle)] flex flex-col gap-2">
      <SectionLabel>记一句事后感受</SectionLabel>
      <div className="flex gap-1.5">
        {opts.map((o) => (
          <button
            key={o.id}
            type="button"
            onClick={() => setFeeling(o.id)}
            className={`px-2.5 py-1 rounded-[var(--r-inset)] border text-xs transition-colors ${
              feeling === o.id
                ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
            }`}
          >
            {o.label}
          </button>
        ))}
      </div>
      <div className="flex gap-1.5">
        <input
          type="text"
          value={note}
          onChange={(e) => setNote(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) onSubmit()
          }}
          placeholder="用自己的话记一句实际发生了什么…"
          className="flex-1 min-w-0 px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs focus:outline-none focus:border-[var(--accent)]"
        />
        <button
          type="button"
          disabled={busy || (!allowEmptyNote && !note.trim())}
          onClick={onSubmit}
          className="ut-btn-primary px-3 py-1.5 text-xs font-medium shrink-0"
        >
          记录
        </button>
      </div>
    </div>
  )
}

export function ReflectInspector({
  kind,
  id,
  onSelect,
  today,
  initialCrosscheckOpen = false,
  initialShareOpen = false,
}: {
  kind: 'crosscheck' | 'reading' | 'outlook' | 'review'
  id: string
  onSelect: (sel: InspectorSelection) => void
  today?: string
  initialCrosscheckOpen?: boolean
  initialShareOpen?: boolean
}) {
  const cc = useEntity(store, 'crosscheck', kind === 'crosscheck' ? id : undefined)?.data
  const rd = useEntity(store, 'reading', kind === 'reading' ? id : undefined)?.data
  const ol = useEntity(store, 'outlook', kind === 'outlook' ? id : undefined)?.data
  const rv = useEntity(store, 'review', kind === 'review' ? id : undefined)?.data

  const effectiveToday = today ?? localDateStr(0)

  const [feeling, setFeeling] = useState<'resonant' | 'neutral' | 'not_yet'>('resonant')
  const [note, setNote] = useState('')
  const [claimNotes, setClaimNotes] = useState<Record<number, string>>({})
  const [openClaimNoteIdx, setOpenClaimNoteIdx] = useState<number | null>(null)
  const [shareOpen, setShareOpen] = useState(initialShareOpen)

  const [ccOpen, setCcOpen] = useState(initialCrosscheckOpen)
  const [ccQuestion, setCcQuestion] = useState('')
  const [ccFacts, setCcFacts] = useState('')
  const [ccAgreements, setCcAgreements] = useState('')
  const [ccDivergences, setCcDivergences] = useState('')
  const [ccCreatedId, setCcCreatedId] = useState<string | null>(null)

  const { busy, refusal } = useTarget(`${kind}:${id}`)
  const { busy: ccBusy, refusal: ccRefusal } = useTarget('crosscheck-create')

  // Reset local drafts whenever inspected entity changes.
  useEffect(() => {
    setNote('')
    setClaimNotes({})
    setOpenClaimNoteIdx(null)
    setShareOpen(initialShareOpen)
    setCcOpen(initialCrosscheckOpen)
    setCcQuestion('')
    setCcFacts('')
    setCcAgreements('')
    setCcDivergences('')
    setCcCreatedId(null)
  }, [kind, id, initialCrosscheckOpen, initialShareOpen])

  const submitFeeling = async () => {
    if (kind === 'crosscheck' && cc) {
      const r = await w5.reviseCrosscheck(cc.id, { feeling, ...(note.trim() ? { text: note.trim() } : {}) })
      if (r.ok) setNote('')
    } else if (kind === 'reading' && rd) {
      if (!note.trim()) return
      const r = await w5.reviseReading(rd.id, { text: note.trim(), feeling })
      if (r.ok) setNote('')
    } else if (kind === 'outlook' && ol) {
      if (!note.trim()) return
      const r = await w5.reviseOutlook(ol.id, { text: note.trim(), feeling })
      if (r.ok) setNote('')
    }
  }

  const submitClaimRevisit = async (claimIdx: number, claimFeeling: ClaimFeeling) => {
    if (!rd || busy) return
    const payload = buildClaimRevisitPayload(claimIdx, claimFeeling, claimNotes[claimIdx])
    const r = await w5.reviseReading(rd.id, payload)
    if (r.ok) {
      setClaimNotes((prev) => {
        const next = { ...prev }
        delete next[claimIdx]
        return next
      })
      setOpenClaimNoteIdx((cur) => (cur === claimIdx ? null : cur))
    }
  }

  const submitReadingCrosscheck = async () => {
    if (!rd || ccBusy || !ccFacts.trim()) return
    const payload = buildCrosscheckPayloadFromReading(rd, {
      question: ccQuestion || rd.question || '',
      factsSummary: ccFacts,
      agreements: ccAgreements,
      divergences: ccDivergences,
    })
    const r = await w5.createCrosscheck(payload)
    if (r.ok) {
      const created = (r.body as { crosscheck?: { id?: string } } | null)?.crosscheck
      if (created?.id) {
        store.current('crosscheck', created, r.seq)
        setCcCreatedId(created.id)
      } else {
        setCcCreatedId('created')
      }
      setCcFacts('')
      setCcAgreements('')
      setCcDivergences('')
      setCcOpen(false)
    }
  }

  const mdTree = useMemo(() => {
    if (rd?.reading) return parseMarkdown(rd.reading)
    if (rv?.agent_notes) return parseMarkdown(rv.agent_notes)
    return null
  }, [rd?.reading, rv?.agent_notes])

  const sortedRevisits = useMemo(
    () => (rd ? sortRevisitsChronological(rd.revisits) : []),
    [rd],
  )

  const latestRevisitNote = useMemo(
    () => (rd ? latestRevisitNoteForShare(rd.revisits) : null),
    [rd],
  )

  if (kind === 'crosscheck' && cc) {
    return (
      <div className="flex flex-col gap-3.5">
        <div>
          <div className="text-xs text-[var(--ink-tertiary)] mb-1">多视角互参 · {fmtTime(cc.ts)}</div>
          <h3 className="text-[15px] font-semibold leading-snug">{cc.question || `互参 #${cc.id}`}</h3>
        </div>
        {cc.agreements ? (
          <div className="p-3 rounded-[var(--r-inset)] bg-[var(--status-ok)]/8 border border-[var(--status-ok)]/20">
            <SectionLabel>共识处</SectionLabel>
            <div className="text-xs leading-relaxed whitespace-pre-wrap">{cc.agreements}</div>
          </div>
        ) : null}
        {cc.divergences ? (
          <div className="p-3 rounded-[var(--r-inset)] bg-[var(--status-warn)]/8 border border-[var(--status-warn)]/20">
            <SectionLabel>分歧点</SectionLabel>
            <div className="text-xs leading-relaxed whitespace-pre-wrap">{cc.divergences}</div>
          </div>
        ) : null}
        {cc.blind_spots ? (
          <div className="p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)] border border-[var(--border-subtle)]">
            <SectionLabel>盲区提醒</SectionLabel>
            <div className="text-xs leading-relaxed whitespace-pre-wrap">{cc.blind_spots}</div>
          </div>
        ) : null}
        {cc.suggestion ? (
          <div>
            <SectionLabel>当下建议</SectionLabel>
            <div className="text-xs leading-relaxed text-[var(--ink-primary)] whitespace-pre-wrap">{cc.suggestion}</div>
          </div>
        ) : null}
        {cc.disputes.length ? (
          <div data-testid="inspector-crosscheck-disputes">
            <SectionLabel>待取信分歧 ({cc.disputes.length})</SectionLabel>
            <div className="flex flex-col gap-2">
              {cc.disputes.map((raw, i) => {
                const d = disputeOf(raw)
                if (!d) {
                  return (
                    <div key={i} className="p-2.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)] text-xs text-[var(--ink-secondary)]">
                      {describe(raw, 4).map((l, k) => <div key={k} className="break-words">{l}</div>)}
                    </div>
                  )
                }
                const renderSide = (tag: string, s: typeof d.a) => {
                  if (!s) return <div className="text-xs text-[var(--ink-tertiary)]">{tag}：（未注明出处）</div>
                  const sel = refToInspectorSelection(s.ref)
                  const lbl = sideLabel(s)
                  return (
                    <div className="text-xs text-[var(--ink-primary)]">
                      <span className="text-[var(--ink-secondary)] font-medium">{tag}：</span>
                      {sel ? (
                        <button type="button" onClick={() => onSelect(sel)} className="font-mono text-xs text-[var(--accent)] hover:underline break-all text-left">
                          {lbl}
                        </button>
                      ) : (
                        <span className="font-mono text-xs break-all">{lbl}</span>
                      )}
                    </div>
                  )
                }
                return (
                  <div key={i} className="p-2.5 rounded-[var(--r-inset)] bg-[var(--status-warn)]/8 border border-[var(--status-warn)]/25 flex flex-col gap-1">
                    {renderSide('一方', d.a)}
                    {renderSide('另一方', d.b)}
                    {d.note ? <div className="text-xs text-[var(--ink-secondary)] leading-relaxed break-words pt-0.5">{d.note}</div> : null}
                  </div>
                )
              })}
            </div>
          </div>
        ) : null}
        {cc.sources.length ? (
          <div>
            <SectionLabel>参考槽位</SectionLabel>
            <div className="flex flex-wrap gap-1.5">
              {cc.sources.map((s) => (
                <span key={s.slot} className="px-2 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] text-xs text-[var(--ink-secondary)]">
                  {sourceSlotName(s.slot) || s.slot} ({s.refs.length})
                </span>
              ))}
            </div>
          </div>
        ) : null}
        <RevisitBox feeling={feeling} setFeeling={setFeeling} note={note} setNote={setNote} busy={Boolean(busy)} onSubmit={() => void submitFeeling()} allowEmptyNote />
        <RefusalBanner op={refusal} />
      </div>
    )
  }

  if (kind === 'reading' && rd) {
    const lensMethodText = formatReadingLensMethod(rd)
    const sealText = formatFrozenSeal(rd.frozen_hash)
    const modeBadge = interpretationModeBadge(rd.interpretation_mode)
    const modeDisplayText =
      modeBadge?.mode === 'local_ollama' || modeBadge?.mode === 'anonymized_llm'
        ? modeBadge.shortLabel
        : modeBadge?.label ?? null

    return (
      <div className="flex flex-col gap-3.5" data-testid="inspector-reading-pane">
        {/* Reading header + verification seal, interpretation mode & privacy-safe share button */}
        <div className="flex flex-col gap-1.5">
          <div className="flex items-center justify-between gap-2 flex-wrap">
            <div className="text-xs text-[var(--ink-tertiary)] flex items-center gap-1.5 flex-wrap">
              <span className="font-medium text-[var(--ink-secondary)]">{lensMethodText}</span>
              <span>· {rd.period || fmtTime(rd.ts)}</span>
            </div>
            <button
              type="button"
              data-testid="inspector-share-card-btn"
              onClick={() => setShareOpen(true)}
              className="ut-inspector-share-btn"
            >
              <Icon name="image" size={12} />
              <span>导出脱敏分享图</span>
            </button>
          </div>
          <h3 className="text-[15px] font-semibold leading-snug text-[var(--ink-primary)]">
            {rd.question || '冻结读盘记录'}
          </h3>
          {(sealText || modeDisplayText) ? (
            <div className="ut-inspector-seal-bar" data-testid="inspector-seal-bar">
              {sealText ? (
                <span className="ut-inspector-seal" data-testid="inspector-frozen-seal">
                  <LockGlyph />
                  <span>{sealText}</span>
                </span>
              ) : null}
              {modeDisplayText && modeBadge ? (
                <span
                  className="ut-reading-mode-tag"
                  data-mode={modeBadge.mode}
                  data-short-label={modeBadge.shortLabel}
                  title={modeBadge.label}
                  data-testid="inspector-mode-pill"
                >
                  {modeDisplayText}
                </span>
              ) : null}
            </div>
          ) : null}
        </div>

        {/* Visual Chart Card above reading text whenever chart_data is present */}
        {rd.chart_data ? (
          <div data-testid="inspector-lens-chart">
            <LensChartCard
              chart={rd.chart_data}
              compact
              frozenHash={rd.frozen_hash}
              interpretationMode={rd.interpretation_mode}
            />
          </div>
        ) : null}

        {/* Frozen Reading Text */}
        {mdTree ? <Markdown tree={mdTree} /> : <div className="text-xs text-[var(--ink-tertiary)]">暂无正文</div>}

        {/* Claims list with due highlighting, look_for cue, and per-claim 1-click revisit */}
        {rd.claims.length ? (
          <div data-testid="inspector-claims-section">
            <SectionLabel>待回验观察点 ({rd.claims.length})</SectionLabel>
            <div className="flex flex-col gap-2">
              {rd.claims.map((c, i) => {
                const claimRevisits = revisitsForClaim(rd.revisits, i)
                const due = isClaimDue(c, i, rd.revisits, effectiveToday)
                const noteOpen = openClaimNoteIdx === i || Boolean(claimNotes[i])
                return (
                  <div
                    key={i}
                    className="ut-claim-card"
                    data-testid={`inspector-claim-${i}`}
                    data-due={due ? 'true' : 'false'}
                  >
                    <div className="ut-claim-head">
                      <span className="text-[11px] font-medium text-[var(--ink-tertiary)]">
                        观察点 #{i + 1}
                      </span>
                      <div className="flex items-center gap-1.5 flex-wrap">
                        {c.revisit_at ? (
                          <span className="text-[11px] text-[var(--ink-tertiary)] ut-num">
                            回看日：{c.revisit_at}
                          </span>
                        ) : null}
                        {due ? (
                          <span className="ut-reading-due-badge" data-testid={`claim-due-badge-${i}`}>
                            已到回看日
                          </span>
                        ) : null}
                        {claimRevisits.length > 0 ? (
                          <span className="text-[11px] text-[var(--status-ok)] font-medium">
                            已回看 {claimRevisits.length}
                          </span>
                        ) : null}
                      </div>
                    </div>

                    <div className="text-xs text-[var(--ink-primary)] leading-relaxed">{c.claim}</div>

                    {c.look_for ? (
                      <div className="text-[11.5px] text-[var(--ink-secondary)] leading-relaxed" data-testid={`claim-lookfor-${i}`}>
                        留意信号：{c.look_for}
                      </div>
                    ) : null}

                    {/* Per-claim 1-click revisit buttons + optional note */}
                    {rd.status === 'done' ? (
                      <div className="flex flex-col gap-1.5 pt-1 border-t border-[var(--border-subtle)]">
                        <div className="ut-claim-actions">
                          {CLAIM_FEELING_OPTIONS.map((opt) => (
                            <button
                              key={opt.id}
                              type="button"
                              disabled={Boolean(busy)}
                              data-testid={`claim-${i}-feel-${opt.id}`}
                              onClick={() => void submitClaimRevisit(i, opt.id)}
                              className="ut-claim-feel-btn"
                            >
                              {opt.label}
                            </button>
                          ))}
                          <button
                            type="button"
                            onClick={() => setOpenClaimNoteIdx((cur) => (cur === i ? null : i))}
                            className="ml-auto text-[11px] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)]"
                          >
                            {noteOpen ? '收起附记' : '附记说明'}
                          </button>
                        </div>
                        {noteOpen ? (
                          <input
                            type="text"
                            value={claimNotes[i] ?? ''}
                            onChange={(e) => setClaimNotes((prev) => ({ ...prev, [i]: e.target.value }))}
                            data-testid={`claim-${i}-note-input`}
                            placeholder="可选：先写一句实际情况，再点上方感受按钮记录…"
                            className="w-full px-2.5 py-1 rounded-[var(--r-btn)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)]"
                          />
                        ) : null}
                      </div>
                    ) : null}
                  </div>
                )
              })}
            </div>
          </div>
        ) : null}

        {/* Full Revisits History Timeline (冻结原文 → 事后回看) */}
        <div data-testid="inspector-revisits-timeline">
          <SectionLabel>事后回看时间线 ({sortedRevisits.length})</SectionLabel>
          {sortedRevisits.length === 0 ? (
            <div className="p-2.5 rounded-[var(--r-inset)] border border-dashed border-[var(--border-subtle)] text-xs text-[var(--ink-tertiary)] leading-relaxed">
              原文已冻结留存；等时间验证后，可在观察点或下方记下真实发生的事。
            </div>
          ) : (
            <div className="ut-revisit-timeline">
              {sortedRevisits.map((rev) => {
                const feelLabel = rev.feeling ? (feelingName(rev.feeling) || formatRevisitFeelingLabel(rev.feeling)) : ''
                return (
                  <div
                    key={rev.id}
                    className="ut-revisit-item"
                    data-testid={`revisit-item-${rev.id}`}
                  >
                    <span className="ut-revisit-dot" aria-hidden="true" />
                    <div className="flex items-center gap-1.5 flex-wrap text-[11px] text-[var(--ink-tertiary)]">
                      <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] text-[var(--ink-secondary)] font-medium">
                        {rev.claim_idx != null ? `观察点 #${rev.claim_idx + 1}` : '整份读盘'}
                      </span>
                      {feelLabel ? (
                        <span
                          className="ut-feeling-chip"
                          data-feeling={rev.feeling ?? undefined}
                        >
                          {feelLabel}
                        </span>
                      ) : null}
                      {rev.ts ? <span className="ml-auto ut-num">{fmtTime(rev.ts)}</span> : null}
                    </div>
                    {rev.text ? (
                      <div className="text-xs text-[var(--ink-primary)] leading-relaxed whitespace-pre-wrap">
                        {rev.text}
                      </div>
                    ) : null}
                  </div>
                )
              })}
            </div>
          )}
        </div>

        {/* Whole-reading Revisit input */}
        <RevisitBox
          feeling={feeling}
          setFeeling={setFeeling}
          note={note}
          setNote={setNote}
          busy={Boolean(busy)}
          onSubmit={() => void submitFeeling()}
        />
        <RefusalBanner op={refusal} />

        {/* 1-click Inline Crosscheck Creation ("与事实对照（新建交叉验证）") */}
        <div className="pt-2 border-t border-[var(--border-subtle)] flex flex-col gap-2" data-testid="inspector-crosscheck-section">
          <div className="flex items-center justify-between gap-2">
            <button
              type="button"
              data-testid="inspector-crosscheck-toggle"
              aria-expanded={ccOpen}
              onClick={() => {
                setCcOpen((v) => !v)
                if (!ccQuestion && rd.question) setCcQuestion(rd.question)
              }}
              className="w-full px-3 py-1.5 rounded-[var(--r-btn)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] hover:border-[var(--accent)] hover:text-[var(--accent)] text-xs font-medium text-[var(--ink-primary)] flex items-center justify-between transition-colors"
            >
              <span>与事实对照（新建交叉验证）</span>
              <Icon name={ccOpen ? 'chevronDown' : 'chevron'} size={13} />
            </button>
          </div>

          {ccCreatedId ? (
            <div
              className="p-2.5 rounded-[var(--r-inset)] bg-[var(--status-online-bg)] border border-[var(--status-ok)]/25 text-xs text-[var(--status-ok)] flex items-center justify-between gap-2"
              data-testid="inspector-crosscheck-created"
            >
              <span>已封存为多视角互参对照</span>
              {ccCreatedId !== 'created' ? (
                <button
                  type="button"
                  onClick={() => onSelect({ kind: 'crosscheck', id: ccCreatedId })}
                  className="font-medium underline underline-offset-2 shrink-0"
                >
                  查看互参 →
                </button>
              ) : null}
            </div>
          ) : null}

          {ccOpen ? (
            <div className="ut-cc-mini" data-testid="inspector-crosscheck-form">
              <div className="text-[11.5px] text-[var(--ink-tertiary)]">
                将这份冻结读盘与你眼前的客观事实并列封存，不自动打分，只留作互参。
              </div>
              <input
                type="text"
                value={ccQuestion}
                onChange={(e) => setCcQuestion(e.target.value)}
                data-testid="inspector-crosscheck-question"
                placeholder={rd.question || '这次对照想看清的核心问题…'}
                className="w-full px-2.5 py-1.5 rounded-[var(--r-btn)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)]"
              />
              <textarea
                rows={3}
                value={ccFacts}
                onChange={(e) => setCcFacts(e.target.value)}
                data-testid="inspector-crosscheck-facts"
                placeholder="写下客观事实与近期真实进展（必填）…"
                className="w-full px-2.5 py-1.5 rounded-[var(--r-btn)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] leading-relaxed focus:outline-none focus:border-[var(--accent)] resize-y"
              />
              <div className="grid grid-cols-1 gap-1.5">
                <input
                  type="text"
                  value={ccAgreements}
                  onChange={(e) => setCcAgreements(e.target.value)}
                  data-testid="inspector-crosscheck-agreements"
                  placeholder="可选：对得上的地方（共识）…"
                  className="w-full px-2.5 py-1 rounded-[var(--r-btn)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)]"
                />
                <input
                  type="text"
                  value={ccDivergences}
                  onChange={(e) => setCcDivergences(e.target.value)}
                  data-testid="inspector-crosscheck-divergences"
                  placeholder="可选：对不上的地方（分歧 / 盲点）…"
                  className="w-full px-2.5 py-1 rounded-[var(--r-btn)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)]"
                />
              </div>
              <div className="flex items-center justify-end gap-2">
                <button
                  type="button"
                  onClick={() => setCcOpen(false)}
                  className="px-2.5 py-1 rounded-[var(--r-btn)] text-xs text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]"
                >
                  取消
                </button>
                <button
                  type="button"
                  disabled={Boolean(ccBusy) || !ccFacts.trim()}
                  data-testid="inspector-crosscheck-submit"
                  onClick={() => void submitReadingCrosscheck()}
                  className="ut-btn-primary px-3 py-1 text-xs font-medium"
                >
                  {ccBusy ? '封存中…' : '封存交叉验证'}
                </button>
              </div>
              <RefusalBanner op={ccRefusal} />
            </div>
          ) : null}
        </div>

        <ShareLensCardModal
          open={shareOpen}
          onClose={() => setShareOpen(false)}
          chart={rd.chart_data ?? null}
          title={lensMethodText}
          question={rd.question}
          notices={rd.notice}
          frozenHash={rd.frozen_hash}
          revisitNote={latestRevisitNote}
        />
      </div>
    )
  }

  if (kind === 'outlook' && ol) {
    return (
      <div className="flex flex-col gap-3.5">
        <div>
          <div className="text-xs text-[var(--ink-tertiary)] mb-1">冻结前瞻 · {ol.period}</div>
          <p className="text-[14px] leading-relaxed font-medium text-[var(--ink-primary)] whitespace-pre-wrap">{ol.text}</p>
        </div>
        {ol.look_for ? (
          <div className="p-2.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)] text-xs text-[var(--ink-secondary)]">
            留意信号：{ol.look_for}
          </div>
        ) : null}
        {ol.revisits.length ? (
          <div>
            <SectionLabel>事后回看 ({ol.revisits.length})</SectionLabel>
            <div className="flex flex-col gap-1.5">
              {ol.revisits.map((r) => (
                <div key={r.id} className="p-2.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs">
                  {r.text}
                </div>
              ))}
            </div>
          </div>
        ) : null}
        <RevisitBox feeling={feeling} setFeeling={setFeeling} note={note} setNote={setNote} busy={Boolean(busy)} onSubmit={() => void submitFeeling()} />
        <RefusalBanner op={refusal} />
      </div>
    )
  }

  if (kind === 'review' && rv) {
    return (
      <div className="flex flex-col gap-3">
        <div>
          <div className="text-xs text-[var(--ink-tertiary)] mb-1">复盘 · {rv.kind} · {rv.period}</div>
          {rv.facts ? <p className="text-xs leading-relaxed text-[var(--ink-secondary)] whitespace-pre-wrap">{rv.facts}</p> : null}
        </div>
        {mdTree ? <Markdown tree={mdTree} /> : null}
      </div>
    )
  }

  return <div className="p-4 text-xs text-[var(--ink-tertiary)]">记录已更新或不存在</div>
}
