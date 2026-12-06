import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import type { Reading } from '../../../../../protocol/api/entities.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import type { ReadConn } from '../../../../shared/src/w5/fetch.ts'
import { lensMethodName, lensName } from '../../../../shared/src/w5/labels.ts'
import { conn as defaultConn, store, w5 } from '../../conn/client.ts'
import { extractReadingIdsFromToolItems } from '../../lib/chat-ergonomics.ts'
import { Icon } from '../../lib/icons.tsx'
import { useEntity } from '../../store/hooks.ts'
import { toast } from '../ui.tsx'
import '../../styles/lens-chat.css'
import { LensChartCard } from './LensChartCard.tsx'
import { ShareLensCardModal } from './ShareLensCardModal.tsx'
import { buildLensSummary, extractReadingFromBody } from './chat-helpers.ts'
import { formatInterpretationLabel } from './helpers.ts'

export { extractReadingIdsFromToolItems }

export type InlineReadingCardProps = {
  readingId: string
  /** Optional hydrated Reading for deterministic SSR / testing (bypasses store/network). */
  initialReading?: Reading | null
  /** Optional ReadConn override (pass `null` for offline/static render). */
  conn?: ReadConn | null
  onInspectReading?: (readingId: string) => void
  onShareReading?: (reading: Reading) => void
  className?: string
}

const MAX_SUMMARY_LEN = 150

function clampSummary(raw: string): string {
  const clean = raw.replace(/\s+/g, ' ').trim()
  if (clean.length <= MAX_SUMMARY_LEN) return clean
  return `${clean.slice(0, MAX_SUMMARY_LEN - 1).trimEnd()}…`
}

/** Extract a calm 1–2 line summary (`notice[0]` first, then first readable sentence of `reading`). */
export function extractInlineReadingSummary(
  rd: Pick<Reading, 'notice' | 'reading' | 'chart_data'> | null | undefined,
): string {
  if (!rd) return ''
  const firstNotice = rd.notice?.find((n) => typeof n === 'string' && n.trim().length > 0)?.trim()
  if (firstNotice) return clampSummary(firstNotice)

  const body = rd.reading?.trim() ?? ''
  if (body) {
    const rawLines = body
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter((line) => line.length > 0)
    const proseLine = rawLines.find((line) => !/^#{1,6}\s/.test(line)) ?? rawLines[0]
    if (proseLine) {
      const cleaned = proseLine.replace(/^#{1,6}\s*/, '').replace(/^[-*•]\s*/, '').trim()
      const sentenceMatch = /^(.+?[。！？!?])/.exec(cleaned)
      const picked = sentenceMatch?.[1] ?? cleaned
      return clampSummary(picked)
    }
  }

  if (rd.chart_data?.kind === 'liuyao' && rd.chart_data.primary.plainSummary?.trim()) {
    return clampSummary(rd.chart_data.primary.plainSummary)
  }

  return ''
}

function buildShareTitle(rd: Reading): string | undefined {
  if (rd.chart_data) return undefined
  const parts = [
    rd.lens_name?.trim() || lensName(rd.lens),
    rd.method_label?.trim() || lensMethodName(rd.lens, rd.method),
  ].filter(Boolean)
  return parts.length > 0 ? parts.join(' · ') : undefined
}

/**
 * Inline reading card mounted under a completed `lens_reading` tool group in ChatTimeline.
 * Reads live store state, falls back to a one-shot `GET /api/v1/readings/:id` hydrating the store,
 * and offers direct Inspector jump, inline 1-line facts crosscheck, and privacy-stripped PNG export.
 */
export function InlineReadingCard({
  readingId,
  initialReading,
  conn,
  onInspectReading,
  onShareReading,
  className = '',
}: InlineReadingCardProps) {
  const activeConn: ReadConn | null = conn === undefined ? defaultConn : conn
  const storeReading = useEntity(store, 'reading', initialReading !== undefined ? undefined : readingId)?.data

  const [fetchedReading, setFetchedReading] = useState<Reading | null>(initialReading ?? null)
  const [loading, setLoading] = useState(false)
  const [loadErr, setLoadErr] = useState<string | null>(null)
  const [retrySeq, setRetrySeq] = useState(0)
  const fetchedKeyRef = useRef<string | null>(null)

  const [crosscheckOpen, setCrosscheckOpen] = useState(false)
  const [factsDraft, setFactsDraft] = useState('')
  const [savingFacts, setSavingFacts] = useState(false)
  const [factsErr, setFactsErr] = useState<string | null>(null)
  const [crosscheckSavedId, setCrosscheckSavedId] = useState<string | null>(null)
  const [localShareOpen, setLocalShareOpen] = useState(false)

  const rd = initialReading !== undefined ? initialReading : (storeReading ?? fetchedReading)

  // Reset per-reading transient state when readingId changes.
  useEffect(() => {
    setFetchedReading(initialReading ?? null)
    setLoadErr(null)
    setCrosscheckOpen(false)
    setFactsDraft('')
    setFactsErr(null)
    setCrosscheckSavedId(null)
    setLocalShareOpen(false)
    fetchedKeyRef.current = null
  }, [readingId, initialReading])

  // One-shot fallback fetch to hydrate the store when the reading is not cached yet.
  useEffect(() => {
    if (initialReading !== undefined) return
    if (rd) return
    if (!activeConn || !activeConn.live) return
    const attemptKey = `${readingId}:${retrySeq}`
    if (fetchedKeyRef.current === attemptKey) return
    fetchedKeyRef.current = attemptKey

    let alive = true
    setLoading(true)
    setLoadErr(null)

    void activeConn
      .request('GET', `/api/v1/readings/${encodeURIComponent(readingId)}`)
      .then((res) => {
        if (!alive) return
        if (res.status !== 200) {
          const msg = (res.body as { error?: string } | null)?.error || `未能载入解读 #${readingId}`
          setLoadErr(msg)
          return
        }
        const parsed = extractReadingFromBody(res.body)
        if (!parsed.reading) {
          setLoadErr(`解读 #${readingId} 数据格式暂不可识别`)
          return
        }
        store.current('reading', parsed.reading, parsed.seq)
        setFetchedReading(parsed.reading)
      })
      .catch((e) => {
        if (!alive) return
        setLoadErr(e instanceof Error ? e.message : `读取解读 #${readingId} 时连接中断`)
      })
      .finally(() => {
        if (alive) setLoading(false)
      })

    return () => {
      alive = false
    }
  }, [readingId, initialReading, rd, activeConn, retrySeq])

  const summary = useMemo(() => extractInlineReadingSummary(rd), [rd])
  const lensSummary = useMemo(() => (rd ? buildLensSummary(rd, rd.chart_data) : ''), [rd])
  const latestRevisitNote = useMemo(() => {
    if (!rd || !rd.revisits.length) return null
    for (let i = rd.revisits.length - 1; i >= 0; i--) {
      const txt = rd.revisits[i]?.text?.trim()
      if (txt) return txt
    }
    return null
  }, [rd])

  const handleSaveCrosscheck = useCallback(async () => {
    if (!rd || savingFacts) return
    const facts = factsDraft.trim()
    if (!facts) {
      setFactsErr('先写一句目前能核实的客观事实，再存为对照')
      return
    }
    setFactsErr(null)
    setSavingFacts(true)
    try {
      const res = await w5.createCrosscheck({
        kind: rd.matter_id ? 'matter' : 'ad_hoc',
        question: rd.question?.trim() || '对照参考',
        ...(rd.matter_id != null ? { matter_id: String(rd.matter_id) } : {}),
        reading_id: rd.id,
        facts_summary: facts,
        ...(lensSummary ? { lens_summary: lensSummary } : {}),
      })
      if (!res.ok) {
        const bodyErr = (res.body as { error?: string } | undefined)?.error
        setFactsErr(bodyErr || res.error || '保存事实对照失败，请稍后重试')
        return
      }
      const createdId = (res.body as { crosscheck?: { id?: string } } | undefined)?.crosscheck?.id ?? 'saved'
      setCrosscheckSavedId(createdId)
      setFactsDraft('')
      toast.success('已存为事实对照，可在「回看」页随时复盘')
    } catch (e) {
      setFactsErr(e instanceof Error ? e.message : '保存事实对照时连接中断')
    } finally {
      setSavingFacts(false)
    }
  }, [rd, savingFacts, factsDraft, lensSummary])

  const handleOpenShare = () => {
    if (!rd) return
    if (onShareReading) {
      onShareReading(rd)
    } else {
      setLocalShareOpen(true)
    }
  }

  if (!rd) {
    return (
      <section
        className={`ut-inline-reading-card ${className}`.trim()}
        data-testid={`inline-reading-card-${readingId}`}
        data-reading-id={readingId}
        data-state={loadErr ? 'error' : 'loading'}
        aria-label={`解读 #${readingId}`}
      >
        <div className="ut-inline-reading-fallback">
          <div className="flex items-center gap-2 min-w-0 flex-1 text-xs">
            <span
              className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                loadErr ? 'bg-[var(--status-warn)]' : 'bg-[var(--accent)] animate-pulse'
              }`}
            />
            <span className="truncate text-[var(--ink-secondary)]">
              {loadErr ? loadErr : loading ? `正在载入解读 #${readingId}…` : `解读 #${readingId} 准备中…`}
            </span>
          </div>
          <div className="flex items-center gap-1.5 shrink-0">
            {loadErr ? (
              <button
                type="button"
                data-testid={`inline-reading-retry-${readingId}`}
                onClick={() => setRetrySeq((n) => n + 1)}
                className="ut-btn-sec px-2 py-0.5 text-xs"
              >
                重试
              </button>
            ) : null}
            {onInspectReading ? (
              <button
                type="button"
                data-testid={`inline-reading-inspect-${readingId}`}
                onClick={() => onInspectReading(readingId)}
                className="ut-btn-ghost px-2 py-0.5 text-xs text-[var(--accent)]"
              >
                查看完整解读与回看
              </button>
            ) : null}
          </div>
        </div>
      </section>
    )
  }

  const lensLabel = rd.lens_name?.trim() || lensName(rd.lens) || rd.lens
  const methodLabel = rd.method_label?.trim() || lensMethodName(rd.lens, rd.method)
  const modeLabel = formatInterpretationLabel(rd.interpretation_mode)
  const isPending = rd.status === 'queued' || rd.status === 'running'

  const localShareModal =
    !onShareReading && localShareOpen ? (
      <ShareLensCardModal
        open={localShareOpen}
        onClose={() => setLocalShareOpen(false)}
        chart={rd.chart_data ?? null}
        title={buildShareTitle(rd)}
        question={rd.question ?? null}
        notices={rd.notice}
        frozenHash={rd.frozen_hash}
        revisitNote={latestRevisitNote}
      />
    ) : null

  return (
    <section
      className={`ut-inline-reading-card ${className}`.trim()}
      data-testid={`inline-reading-card-${rd.id}`}
      data-reading-id={rd.id}
      data-state={rd.status}
      aria-label={`解读 #${rd.id}`}
    >
      <header className="ut-inline-reading-head">
        <div className="flex items-center gap-2 min-w-0 flex-1 flex-wrap">
          <Icon name="sparkle" size={13} className="text-[var(--accent)] shrink-0" />
          <span className="text-xs font-semibold text-[var(--ink-primary)]">
            {lensLabel}
            {methodLabel ? ` · ${methodLabel}` : ''}
          </span>
          <span className="font-mono text-[11px] text-[var(--ink-tertiary)] ut-num">#{rd.id}</span>
          {modeLabel ? (
            <span className="ut-inline-reading-pill" data-testid={`inline-reading-mode-${rd.id}`}>
              {modeLabel}
            </span>
          ) : null}
        </div>
        {rd.question?.trim() ? (
          <div className="ut-inline-reading-question" title={rd.question.trim()}>
            {rd.question.trim()}
          </div>
        ) : null}
      </header>

      <div className="ut-inline-reading-body">
        {rd.chart_data ? (
          <LensChartCard
            chart={rd.chart_data}
            compact
            frozenHash={rd.frozen_hash}
            interpretationMode={rd.interpretation_mode}
          />
        ) : null}

        {isPending && !summary ? (
          <div className="flex items-center gap-2 text-xs text-[var(--ink-tertiary)] py-1">
            <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse shrink-0" />
            <span>深度解读正在生成，完成后将自动更新…</span>
          </div>
        ) : summary ? (
          <p className="ut-inline-reading-summary" data-testid={`inline-reading-summary-${rd.id}`}>
            {summary}
          </p>
        ) : null}

        <div className="ut-inline-reading-actions" data-testid="inline-reading-actions">
          {onInspectReading ? (
            <button
              type="button"
              data-testid={`inline-reading-inspect-${rd.id}`}
              onClick={() => onInspectReading(rd.id)}
              className="ut-btn-sec px-2.5 py-1 text-xs inline-flex items-center gap-1"
            >
              <Icon name="book" size={12} />
              <span>查看完整解读与回看</span>
            </button>
          ) : null}

          <button
            type="button"
            data-testid={`inline-reading-crosscheck-toggle-${rd.id}`}
            aria-expanded={crosscheckOpen}
            onClick={() => {
              setCrosscheckOpen((v) => !v)
              setFactsErr(null)
            }}
            className="ut-btn-ghost px-2.5 py-1 text-xs inline-flex items-center gap-1 text-[var(--ink-secondary)]"
          >
            <Icon name="sliders" size={12} />
            <span>与事实对照</span>
          </button>

          <button
            type="button"
            data-testid={`inline-reading-share-${rd.id}`}
            onClick={handleOpenShare}
            className="ut-btn-ghost px-2.5 py-1 text-xs inline-flex items-center gap-1 text-[var(--ink-secondary)]"
          >
            <Icon name="image" size={12} />
            <span>导出脱敏图</span>
          </button>

          {crosscheckSavedId ? (
            <span
              className="ut-mirror-settled-pill ml-auto"
              data-testid={`inline-reading-crosscheck-saved-${rd.id}`}
            >
              <Icon name="check" size={11} />
              <span>已存为事实对照</span>
            </span>
          ) : null}
        </div>

        {crosscheckOpen ? (
          <div
            className="ut-inline-reading-crosscheck"
            data-testid={`inline-reading-crosscheck-box-${rd.id}`}
          >
            <div className="flex items-center gap-2">
              <input
                type="text"
                data-testid={`inline-reading-facts-input-${rd.id}`}
                value={factsDraft}
                disabled={savingFacts}
                onChange={(e) => setFactsDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !isComposingKey(e.nativeEvent) && !savingFacts) {
                    e.preventDefault()
                    void handleSaveCrosscheck()
                  }
                }}
                placeholder="抛开盘面，写一句此刻能核实的客观事实或硬约束…"
                className="ut-mirror-input flex-1 text-xs"
              />
              <button
                type="button"
                data-testid={`inline-reading-facts-submit-${rd.id}`}
                disabled={savingFacts || !factsDraft.trim()}
                onClick={() => void handleSaveCrosscheck()}
                className="ut-btn-primary px-3 py-1.5 text-xs font-medium shrink-0"
              >
                {savingFacts ? '保存中…' : '存为对照'}
              </button>
            </div>
            {factsErr ? (
              <div
                role="alert"
                className="text-xs text-[var(--status-danger)]"
                data-testid={`inline-reading-facts-error-${rd.id}`}
              >
                {factsErr}
              </div>
            ) : null}
          </div>
        ) : null}
      </div>

      {localShareModal
        ? typeof document !== 'undefined'
          ? createPortal(localShareModal, document.body)
          : localShareModal
        : null}
    </section>
  )
}
