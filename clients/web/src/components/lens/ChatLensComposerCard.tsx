import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import type { ChartData, Matter, Reading } from '../../../../../protocol/api/entities.ts'
import type { LensPreviewRes } from '../../../../../protocol/api/ledgers.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { previewLens, type PostConn, type ReadConn } from '../../../../shared/src/w5/fetch.ts'
import { conn as defaultConn, store, w5 } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { motionSuspended, prefersReducedMotion } from '../../lib/motion.ts'
import { useEntity } from '../../store/hooks.ts'
import { toast } from '../ui.tsx'
import '../../styles/lens-chat.css'
import { LensChartCard } from './LensChartCard.tsx'
import { ShareLensCardModal } from './ShareLensCardModal.tsx'
import {
  CHAT_LENS_TABS,
  LIUYAO_CAST_METHOD_OPTIONS,
  NATAL_METHOD_OPTIONS,
  REVISIT_PRESET_OPTIONS,
  buildLensSummary,
  computeRevisitDate,
  extractReadingFromBody,
  formatReadingChatPrompt,
  isDuplicateCastError,
  type ChatLensTab,
  type LiuyaoCastMethod,
  type NatalLensMethod,
  type RevisitPreset,
} from './chat-helpers.ts'

export type ChatLensComposerCardProps = {
  initialTab?: ChatLensTab
  initialQuestion?: string
  matters?: readonly Matter[]
  birthReady?: boolean
  /** Optional hydrated reading for deterministic SSR / testing. */
  initialReading?: Reading | null
  /** Optional hydrated instant preview for deterministic SSR / testing. */
  initialPreview?: LensPreviewRes | null
  /** Optional ReadConn & PostConn override (pass `null` for offline/static render). */
  conn?: (ReadConn & PostConn) | null
  onClose: () => void
  onInsertToComposer?: (prompt: string) => void
  onSendToChat?: (prompt: string) => void
  onOpenMirror?: () => void
  onSelectReading?: (readingId: string) => void
  className?: string
}

const CLOSED_MATTER_STATUSES = new Set(['done', 'dropped', 'merged'])

function defaultNatalQuestion(tab: 'bazi' | 'ziwei', method: NatalLensMethod): string {
  const lensLabel = tab === 'bazi' ? '八字' : '紫微'
  if (method === 'month') return `看看这个月的${lensLabel}流月节奏与留意点`
  if (method === 'year') return `看看今年的${lensLabel}流年重点与节奏`
  return `看看我的${lensLabel}本命结构与近期节奏`
}

/**
 * Inline chat-native divination & natal inquiry card opened by `/gua`, `/zhanbu`, `/bazi`, `/ziwei`,
 * or the quiet composer toolbar trigger (`问一卦 / 看命盘`).
 */
export function ChatLensComposerCard({
  initialTab = 'liuyao',
  initialQuestion = '',
  matters = [],
  birthReady = false,
  initialReading = null,
  initialPreview = null,
  conn,
  onClose,
  onInsertToComposer,
  onSendToChat,
  onOpenMirror,
  onSelectReading,
  className = '',
}: ChatLensComposerCardProps) {
  const activeConn: (ReadConn & PostConn) | null = conn === undefined ? defaultConn : conn

  const [tab, setTab] = useState<ChatLensTab>(initialTab)
  const [question, setQuestion] = useState(initialQuestion)
  const [castMethod, setCastMethod] = useState<LiuyaoCastMethod>('coins')
  const [natalMethod, setNatalMethod] = useState<NatalLensMethod>('natal')
  const [matterId, setMatterId] = useState<string>('')
  const [revisitPreset, setRevisitPreset] = useState<RevisitPreset>('7d')

  // Casting / reading state
  const [casting, setCasting] = useState(false)
  const [castErr, setCastErr] = useState<string | null>(null)
  const [duzePrompt, setDuzePrompt] = useState<string | null>(null)
  const [changedBecause, setChangedBecause] = useState('')
  const [readingSnapshot, setReadingSnapshot] = useState<Reading | null>(initialReading)
  const [animateCast, setAnimateCast] = useState(false)

  // Instant natal preview state (bazi / ziwei)
  const [preview, setPreview] = useState<LensPreviewRes | null>(initialPreview)
  const [previewLoading, setPreviewLoading] = useState(false)
  const [previewErr, setPreviewErr] = useState<string | null>(null)
  const previewSeqRef = useRef(0)

  // Inline Crosscheck split-view state
  const [crosscheckOpen, setCrosscheckOpen] = useState(false)
  const [factsSummary, setFactsSummary] = useState('')
  const [savingCrosscheck, setSavingCrosscheck] = useState(false)
  const [crosscheckSavedId, setCrosscheckSavedId] = useState<string | null>(null)
  const [crosscheckErr, setCrosscheckErr] = useState<string | null>(null)
  const [shareOpen, setShareOpen] = useState(false)

  // Follow live reading entity updates from store (e.g., when offline LLM finishes after local chart returns)
  const liveReading = useEntity(store, 'reading', readingSnapshot?.id)?.data
  const activeReading = liveReading ?? readingSnapshot

  // Sync external slash invocations cleanly without clobbering initialReading on mount
  const prevInitialRef = useRef({ tab: initialTab, question: initialQuestion })
  useEffect(() => {
    const prev = prevInitialRef.current
    if (prev.tab === initialTab && prev.question === initialQuestion) return
    prevInitialRef.current = { tab: initialTab, question: initialQuestion }
    setTab(initialTab)
    if (initialQuestion) setQuestion(initialQuestion)
    setReadingSnapshot(null)
    setDuzePrompt(null)
    setCastErr(null)
    setChangedBecause('')
    setAnimateCast(false)
    setCrosscheckOpen(false)
    setCrosscheckSavedId(null)
    setCrosscheckErr(null)
    setPreviewErr(null)
    setShareOpen(false)
  }, [initialTab, initialQuestion])

  // Escape closes card cleanly (never interrupting IME composition or an open ShareLensCardModal)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (shareOpen) return
      if (e.key === 'Escape' && !isComposingKey(e)) {
        e.preventDefault()
        onClose()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [onClose, shareOpen])

  const activeMatters = useMemo(
    () => matters.filter((m) => !CLOSED_MATTER_STATUSES.has(m.status)),
    [matters],
  )

  const activeTabMeta = useMemo(
    () => CHAT_LENS_TABS.find((t) => t.id === tab) ?? CHAT_LENS_TABS[0]!,
    [tab],
  )

  const revisitDate = useMemo(() => computeRevisitDate(revisitPreset), [revisitPreset])

  const loadNatalPreview = useCallback(
    async (lens: 'bazi' | 'ziwei', method: NatalLensMethod) => {
      if (!activeConn || !activeConn.live || !birthReady) return
      const seq = ++previewSeqRef.current
      setPreviewLoading(true)
      setPreviewErr(null)
      const res = await previewLens(activeConn, { lens, method })
      if (seq !== previewSeqRef.current) return
      setPreviewLoading(false)
      if (res.ok) {
        setPreview(res.data)
      } else {
        setPreview(null)
        setPreviewErr(res.error)
      }
    },
    [activeConn, birthReady],
  )

  // Auto-load instant natal/transit chart when viewing bazi / ziwei with birthReady
  useEffect(() => {
    if (tab !== 'bazi' && tab !== 'ziwei') return
    if (initialPreview && initialPreview.lens === tab && initialPreview.method === natalMethod) return
    if (!birthReady) return
    void loadNatalPreview(tab, natalMethod)
  }, [tab, natalMethod, birthReady, initialPreview, loadNatalPreview])

  const switchTab = (next: ChatLensTab) => {
    setTab(next)
    setCastErr(null)
    setDuzePrompt(null)
    setChangedBecause('')
    setReadingSnapshot(null)
    setAnimateCast(false)
    setCrosscheckOpen(false)
    setCrosscheckSavedId(null)
    setCrosscheckErr(null)
    setPreviewErr(null)
    setShareOpen(false)
  }

  const runAskReading = async (overrideChangedBecause?: string) => {
    const isNatal = tab === 'bazi' || tab === 'ziwei'
    const q = question.trim() || (isNatal ? defaultNatalQuestion(tab, natalMethod) : '')
    if (!q) {
      setCastErr('请先写一句你想问的具体事情')
      return
    }
    const reason = (overrideChangedBecause ?? changedBecause).trim()
    const numMatterId = matterId ? Number(matterId) : undefined
    const lens = activeTabMeta.lens
    const method = isNatal ? natalMethod : activeTabMeta.defaultMethod

    setCastErr(null)
    setDuzePrompt(null)
    setCrosscheckOpen(false)
    setCrosscheckSavedId(null)
    setCrosscheckErr(null)
    setCasting(true)

    const shouldPlayRitual = !isNatal && !prefersReducedMotion() && !motionSuspended()
    const ritualWait = shouldPlayRitual
      ? new Promise<void>((resolve) => {
          window.setTimeout(resolve, 700)
        })
      : Promise.resolve()

    try {
      const [res] = await Promise.all([
        w5.askReading({
          lens,
          method,
          ...(tab === 'liuyao' ? { cast_method: castMethod } : {}),
          question: q,
          ...(numMatterId && Number.isInteger(numMatterId) && numMatterId > 0
            ? { matter_id: numMatterId, horizon: 'matter' as const }
            : {}),
          ...(!isNatal && revisitDate ? { revisit_at: revisitDate } : {}),
          mode: 'auto',
          ...(reason ? { changed_because: reason } : {}),
        }),
        ritualWait,
      ])

      if (!res.ok) {
        const bodyErr = (res.body as { error?: string } | undefined)?.error
        const errMsg = bodyErr || res.error || '起盘未能完成，请稍后重试'
        if (isDuplicateCastError(errMsg, res.status)) {
          setDuzePrompt(errMsg)
        } else {
          setCastErr(errMsg)
        }
        return
      }

      const { reading: created, seq } = extractReadingFromBody(res.body)
      if (created) {
        store.current('reading', created, seq)
        setReadingSnapshot(created)
        setAnimateCast(tab === 'liuyao')
        setChangedBecause('')

        // Refresh `/api/v1/readings/:id` if chart_data or final prose wasn't attached synchronously
        if ((!created.chart_data || created.status !== 'done') && activeConn?.live) {
          void activeConn
            .request('GET', `/api/v1/readings/${encodeURIComponent(created.id)}`)
            .then((r) => {
              if (r.status !== 200) return
              const refreshed = extractReadingFromBody(r.body)
              if (refreshed.reading) {
                store.current('reading', refreshed.reading, refreshed.seq)
                setReadingSnapshot(refreshed.reading)
              }
            })
            .catch(() => {})
        }
      } else {
        setCastErr('主节点已受理起盘请求，可稍后在「回看」页查看结果')
      }
    } catch (e) {
      setCastErr(e instanceof Error ? e.message : '起盘时连接中断')
    } finally {
      setCasting(false)
    }
  }

  const activeChart: ChartData | null = activeReading?.chart_data ?? preview?.chart_data ?? null
  const lensSummary = useMemo(
    () => buildLensSummary(activeReading, activeChart),
    [activeReading, activeChart],
  )

  const handleSaveCrosscheck = async () => {
    const facts = factsSummary.trim()
    if (!facts) {
      setCrosscheckErr('先写一两句客观事实，再存为交叉验证')
      return
    }
    setCrosscheckErr(null)
    setSavingCrosscheck(true)
    const isNatal = tab === 'bazi' || tab === 'ziwei'
    const q =
      activeReading?.question?.trim() ||
      question.trim() ||
      (isNatal ? defaultNatalQuestion(tab, natalMethod) : '视角与事实对照')
    try {
      const res = await w5.createCrosscheck({
        kind: matterId ? 'matter' : 'ad_hoc',
        question: q,
        ...(matterId ? { matter_id: matterId } : {}),
        ...(activeReading?.id ? { reading_id: activeReading.id } : {}),
        facts_summary: facts,
        ...(lensSummary ? { lens_summary: lensSummary } : {}),
      })
      if (!res.ok) {
        const bodyErr = (res.body as { error?: string } | undefined)?.error
        setCrosscheckErr(bodyErr || res.error || '保存交叉验证失败')
        return
      }
      const createdId = (res.body as { crosscheck?: { id?: string } } | undefined)?.crosscheck?.id ?? 'saved'
      setCrosscheckSavedId(createdId)
      toast.success('已存为交叉验证，可在「回看」页随时对照')
    } catch (e) {
      setCrosscheckErr(e instanceof Error ? e.message : '保存交叉验证时连接中断')
    } finally {
      setSavingCrosscheck(false)
    }
  }

  const handleContinueInChat = () => {
    const isNatal = tab === 'bazi' || tab === 'ziwei'
    const prompt = formatReadingChatPrompt({
      reading: activeReading,
      chart: activeChart,
      lens: activeTabMeta.lens,
      method: isNatal ? natalMethod : activeTabMeta.defaultMethod,
      question: question.trim() || activeReading?.question || undefined,
      factsSummary: factsSummary.trim() || undefined,
    })
    if (onInsertToComposer) {
      onInsertToComposer(prompt)
      onClose()
    } else if (onSendToChat) {
      onSendToChat(prompt)
      onClose()
    }
  }

  const isDivination = tab === 'liuyao' || tab === 'zhanbu'
  const showResultActions = Boolean(activeReading || activeChart)

  return (
    <section
      className={`ut-lens-composer ${className}`.trim()}
      data-testid="chat-lens-composer-card"
      data-tab={tab}
      aria-label="视角与占卜"
    >
      {/* Top tab bar + quiet close button */}
      <header className="ut-lens-composer-head">
        <div className="ut-lens-tab-bar" role="tablist" aria-label="选择视角与占卜方式" data-testid="lens-composer-tabs">
          {CHAT_LENS_TABS.map((t) => {
            const active = t.id === tab
            return (
              <button
                key={t.id}
                type="button"
                role="tab"
                aria-selected={active}
                data-active={active ? 'true' : 'false'}
                data-testid={`lens-tab-${t.id}`}
                onClick={() => switchTab(t.id)}
                className="ut-lens-tab"
              >
                <span>{t.label}</span>
                <span className="font-mono text-[10.5px] opacity-65">{t.slash}</span>
              </button>
            )
          })}
        </div>
        <button
          type="button"
          data-testid="lens-composer-close"
          aria-label="关闭视角面板"
          title="关闭 (Esc)"
          onClick={onClose}
          className="p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors shrink-0"
        >
          <Icon name="close" size={14} />
        </button>
      </header>

      <div className="ut-lens-composer-scroll">
        <div className="text-xs text-[var(--ink-tertiary)] flex items-center justify-between gap-2 flex-wrap">
          <span>{activeTabMeta.subtitle}</span>
          {activeReading?.id && onSelectReading ? (
            <button
              type="button"
              data-testid="lens-open-inspector"
              onClick={() => onSelectReading(activeReading.id)}
              className="text-xs text-[var(--accent)] hover:underline underline-offset-2"
            >
              在右侧检查器打开 #{activeReading.id}
            </button>
          ) : null}
        </div>

        {/* ── Divination Controls (六爻 / 紫占) ── */}
        {isDivination ? (
          <div className="flex flex-col gap-3" data-testid="lens-divination-form">
            <label className="ut-mirror-field">
              <span className="ut-mirror-label">你想看清哪一件具体的事？</span>
              <input
                type="text"
                data-testid="lens-question-input"
                value={question}
                disabled={casting}
                onChange={(e) => setQuestion(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !isComposingKey(e.nativeEvent) && !casting && !duzePrompt) {
                    e.preventDefault()
                    void runAskReading()
                  }
                }}
                placeholder={
                  tab === 'liuyao'
                    ? '例如：这周要不要推进这项合作？先写清具体问题再起卦'
                    : '例如：这次岗位调整的核心阻力在哪？'
                }
                className="ut-mirror-input"
              />
            </label>

            {tab === 'liuyao' ? (
              <div className="flex flex-col gap-1.5">
                <span className="ut-mirror-label">起卦方式</span>
                <div className="ut-lens-chip-row" role="group" aria-label="六爻起卦方式">
                  {LIUYAO_CAST_METHOD_OPTIONS.map((opt) => {
                    const active = castMethod === opt.id
                    return (
                      <button
                        key={opt.id}
                        type="button"
                        disabled={casting}
                        aria-pressed={active}
                        data-active={active ? 'true' : 'false'}
                        data-testid={`cast-method-${opt.id}`}
                        title={opt.hint}
                        onClick={() => setCastMethod(opt.id)}
                        className="ut-lens-chip"
                      >
                        {opt.label}
                      </button>
                    )
                  })}
                </div>
              </div>
            ) : null}

            <div className="ut-lens-meta-grid">
              {/* Optional active matter dropdown */}
              <label className="ut-mirror-field">
                <span className="ut-mirror-label">关联在办主线（选填）</span>
                <select
                  data-testid="lens-matter-select"
                  value={matterId}
                  disabled={casting}
                  onChange={(e) => setMatterId(e.target.value)}
                  className="ut-mirror-input text-xs"
                >
                  <option value="">不关联具体主线</option>
                  {activeMatters.map((m) => (
                    <option key={m.id} value={m.id}>
                      #{m.id} {m.title || '未命名主线'}
                    </option>
                  ))}
                </select>
              </label>

              {/* Quick revisit_at anchor pills */}
              <div className="ut-mirror-field">
                <div className="flex items-center justify-between gap-2">
                  <span className="ut-mirror-label">回看锚点</span>
                  {revisitDate ? (
                    <span className="font-mono text-[11px] text-[var(--ink-tertiary)] ut-num">
                      {revisitDate}
                    </span>
                  ) : null}
                </div>
                <div className="ut-lens-chip-row" role="group" aria-label="设置回看时间锚点">
                  {REVISIT_PRESET_OPTIONS.map((p) => {
                    const active = revisitPreset === p.id
                    return (
                      <button
                        key={p.id}
                        type="button"
                        disabled={casting}
                        aria-pressed={active}
                        data-active={active ? 'true' : 'false'}
                        data-testid={`revisit-preset-${p.id}`}
                        onClick={() => setRevisitPreset(p.id)}
                        className="ut-lens-chip"
                      >
                        {p.label}
                      </button>
                    )
                  })}
                </div>
              </div>
            </div>

            <div className="flex items-center justify-end gap-2">
              <button
                type="button"
                data-testid="lens-cast-submit"
                disabled={casting}
                onClick={() => void runAskReading()}
                className="ut-btn-primary px-4 py-1.5 text-xs font-medium inline-flex items-center gap-1.5"
              >
                <Icon name="sparkle" size={12} />
                <span>{casting ? '起盘中…' : tab === 'liuyao' ? '静心起卦' : '起一盘'}</span>
              </button>
            </div>
          </div>
        ) : !birthReady && !preview && !activeReading ? (
          /* ── Natal Tabs when birth not configured ── */
          <div
            data-testid="lens-birth-needed"
            className="p-4 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/60 flex flex-col gap-2.5"
          >
            <div className="text-xs font-medium text-[var(--ink-primary)]">
              排{tab === 'bazi' ? '八字四柱' : '紫微十二宫'}需要先填一次出生信息
            </div>
            <p className="text-xs text-[var(--ink-secondary)] leading-relaxed m-0">
              出生信息只保存在你的主节点 <code className="font-mono">self.yaml</code>，支持公历/农历、城市真太阳时和时辰选择；填完即可即时排盘。
            </p>
            <div className="flex items-center gap-2 flex-wrap">
              {onOpenMirror ? (
                <button
                  type="button"
                  data-testid="lens-jump-mirror"
                  onClick={() => {
                    onClose()
                    onOpenMirror()
                  }}
                  className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium"
                >
                  去初识镜像填写出生信息
                </button>
              ) : null}
              <button
                type="button"
                onClick={() => switchTab('liuyao')}
                className="ut-btn-sec px-3 py-1.5 text-xs"
              >
                先用无需生辰的六爻起卦
              </button>
            </div>
          </div>
        ) : (
          /* ── Natal / Transit Controls (八字 / 紫微 with birthReady) ── */
          <div className="flex flex-col gap-3" data-testid="lens-natal-controls">
            <div className="flex items-center justify-between gap-2 flex-wrap">
              <div className="ut-mirror-seg" role="group" aria-label="选择本命或流月流年">
                {NATAL_METHOD_OPTIONS.map((opt) => {
                  const active = natalMethod === opt.id
                  return (
                    <button
                      key={opt.id}
                      type="button"
                      aria-pressed={active}
                      data-active={active ? 'true' : 'false'}
                      data-testid={`natal-method-${opt.id}`}
                      onClick={() => {
                        setNatalMethod(opt.id)
                        setReadingSnapshot(null)
                      }}
                      className="ut-mirror-seg-btn"
                    >
                      {opt.label}
                    </button>
                  )
                })}
              </div>
              <button
                type="button"
                disabled={casting}
                data-testid="lens-archive-reading"
                onClick={() => void runAskReading()}
                className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium inline-flex items-center gap-1.5"
              >
                <Icon name="book" size={12} />
                <span>{casting ? '生成解读中…' : '生成解读并归档'}</span>
              </button>
            </div>

            <input
              type="text"
              data-testid="lens-natal-question-input"
              value={question}
              disabled={casting}
              onChange={(e) => setQuestion(e.target.value)}
              placeholder="可补充一句想对照的问题（选填，留空则按当前周期生成）"
              className="ut-mirror-input text-xs"
            />

            {previewLoading && !preview && !activeReading ? (
              <div className="py-3 text-xs text-[var(--ink-tertiary)] flex items-center gap-2">
                <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
                <span>正在计算排盘…</span>
              </div>
            ) : null}

            {previewErr && !preview && !activeReading ? (
              <div className="px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] border border-[var(--status-danger)]/25 text-xs text-[var(--status-danger)]">
                {previewErr}
              </div>
            ) : null}
          </div>
        )}

        {/* Restrained ~700ms casting ritual state */}
        {casting ? (
          <div className="ut-cast-ritual" data-testid="lens-cast-ritual" role="status">
            <div className="ut-cast-ritual-ring" aria-hidden="true" />
            <div className="text-xs font-medium text-[var(--ink-primary)]">
              {tab === 'liuyao' ? '静心起卦中，排定六爻与动变…' : '排盘落定中…'}
            </div>
          </div>
        ) : null}

        {/* 渎则不告 calm inline guard */}
        {duzePrompt ? (
          <div className="ut-duze-banner" data-testid="duze-prompt" role="status">
            <div className="flex items-start gap-2">
              <Icon name="shield" size={14} className="text-[var(--status-warn)] mt-0.5 shrink-0" />
              <div className="min-w-0 flex-1 flex flex-col gap-1">
                <div className="text-xs font-medium text-[var(--ink-primary)]">
                  这件事之前已经起过一卦，如果情况确实有新变化，写一句变化原因后再起：
                </div>
                <div className="text-[11.5px] text-[var(--ink-secondary)]">{duzePrompt}</div>
              </div>
            </div>
            <div className="flex items-center gap-2">
              <input
                type="text"
                data-testid="duze-reason-input"
                value={changedBecause}
                onChange={(e) => setChangedBecause(e.target.value)}
                placeholder="例如：对方刚调整了报价范围和交付时间"
                className="ut-mirror-input flex-1 text-xs"
              />
              <button
                type="button"
                data-testid="duze-retry-btn"
                disabled={casting || !changedBecause.trim()}
                onClick={() => void runAskReading(changedBecause)}
                className="ut-btn-primary px-3 py-1.5 text-xs font-medium shrink-0"
              >
                写明变化后再起
              </button>
            </div>
          </div>
        ) : null}

        {castErr ? (
          <div
            role="alert"
            data-testid="lens-cast-error"
            className="px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] border border-[var(--status-danger)]/25 text-xs text-[var(--status-danger)]"
          >
            {castErr}
          </div>
        ) : null}

        {/* ── Instant Visual Chart Card + Reading Prose ── */}
        {!casting && activeChart ? (
          <LensChartCard
            chart={activeChart}
            compact
            animateCast={animateCast && activeChart.kind === 'liuyao'}
            frozenHash={activeReading?.frozen_hash}
            interpretationMode={activeReading?.interpretation_mode}
          />
        ) : null}

        {!casting && !activeReading && preview?.summary ? (
          <div className="ut-lens-reading-box text-xs text-[var(--ink-secondary)] leading-relaxed" data-testid="lens-preview-summary">
            {preview.summary}
          </div>
        ) : null}

        {!casting && activeReading ? (
          <div className="ut-lens-reading-box" data-testid="lens-reading-result">
            {activeReading.notice.length > 0 ? (
              <div className="flex flex-col gap-1.5" data-testid="lens-reading-notice">
                <span className="text-xs font-medium text-[var(--accent)]">留意要点</span>
                <ul className="ut-lens-notice-list">
                  {activeReading.notice.map((n, idx) => (
                    <li key={idx}>{n}</li>
                  ))}
                </ul>
              </div>
            ) : null}

            {activeReading.reading ? (
              <div
                data-testid="lens-reading-prose"
                className="text-xs text-[var(--ink-primary)] leading-relaxed whitespace-pre-wrap break-words"
              >
                {activeReading.reading}
              </div>
            ) : activeReading.status === 'queued' || activeReading.status === 'running' ? (
              <div className="text-xs text-[var(--ink-tertiary)] flex items-center gap-2">
                <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
                <span>深度解读正在生成，盘面已先就绪…</span>
              </div>
            ) : null}

            {activeReading.claims.length > 0 ? (
              <div className="flex flex-col gap-1.5 pt-2 border-t border-[var(--border-subtle)]" data-testid="lens-reading-claims">
                <span className="text-xs font-medium text-[var(--ink-secondary)]">可供回看的判断</span>
                <ul className="flex flex-col gap-1.5 m-0 p-0 list-none">
                  {activeReading.claims.map((c, idx) => (
                    <li
                      key={idx}
                      className="px-2.5 py-1.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/65 text-xs flex flex-col gap-0.5"
                    >
                      <span className="text-[var(--ink-primary)]">{c.claim}</span>
                      {(c.revisit_at || c.look_for) ? (
                        <span className="text-[11px] text-[var(--ink-tertiary)] ut-num">
                          {c.revisit_at ? `回看日 ${c.revisit_at}` : ''}
                          {c.revisit_at && c.look_for ? ' · ' : ''}
                          {c.look_for ? `对照信号：${c.look_for}` : ''}
                        </span>
                      ) : null}
                    </li>
                  ))}
                </ul>
              </div>
            ) : null}
          </div>
        ) : null}

        {/* ── Result Actions: Inline Crosscheck Split View + Privacy-Stripped Share Export + Continue in Chat ── */}
        {!casting && showResultActions ? (
          <div className="flex flex-col gap-2.5" data-testid="lens-result-actions">
            <div className="flex items-center justify-between gap-2 flex-wrap pt-1 border-t border-[var(--border-subtle)]">
              <div className="flex items-center gap-2 flex-wrap">
                <button
                  type="button"
                  data-testid="lens-crosscheck-toggle"
                  aria-expanded={crosscheckOpen}
                  onClick={() => setCrosscheckOpen((v) => !v)}
                  className="ut-btn-sec px-3 py-1.5 text-xs inline-flex items-center gap-1.5"
                >
                  <Icon name="sliders" size={12} />
                  <span>只看事实对照（交叉验证）</span>
                </button>

                <button
                  type="button"
                  data-testid="lens-share-btn"
                  onClick={() => setShareOpen(true)}
                  className="ut-btn-sec px-3 py-1.5 text-xs inline-flex items-center gap-1.5"
                  title="生成 100% 本地脱敏分享卡片"
                >
                  <Icon name="image" size={12} />
                  <span>导出脱敏图</span>
                </button>
              </div>

              <button
                type="button"
                data-testid="lens-send-to-chat"
                onClick={handleContinueInChat}
                className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium inline-flex items-center gap-1.5"
              >
                <Icon name="chat" size={12} />
                <span>发到对话里继续聊</span>
              </button>
            </div>

            {crosscheckOpen ? (
              <div className="flex flex-col gap-2" data-testid="lens-crosscheck-panel">
                <div className="ut-crosscheck-split">
                  {/* Left: Lens Reminder */}
                  <div className="ut-crosscheck-col">
                    <span className="text-xs font-semibold text-[var(--accent)]">左：镜头提醒</span>
                    <div className="text-xs text-[var(--ink-secondary)] leading-relaxed whitespace-pre-wrap break-words">
                      {lensSummary || '当前盘面尚无文字摘要，可结合上方图示自行归纳重点。'}
                    </div>
                  </div>

                  {/* Right: Facts Only */}
                  <div className="ut-crosscheck-col">
                    <label htmlFor="ut-crosscheck-facts-input" className="text-xs font-semibold text-[var(--ink-primary)]">
                      右：只看客观事实
                    </label>
                    <textarea
                      id="ut-crosscheck-facts-input"
                      data-testid="lens-crosscheck-facts"
                      rows={4}
                      value={factsSummary}
                      onChange={(e) => setFactsSummary(e.target.value)}
                      placeholder="抛开卦象与盘面，只写目前能核实的客观事实、硬约束与关键时间点…"
                      className="ut-mirror-input text-xs resize-y flex-1"
                    />
                  </div>
                </div>

                {crosscheckErr ? (
                  <div className="px-3 py-1.5 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)]">
                    {crosscheckErr}
                  </div>
                ) : null}

                <div className="flex items-center justify-between gap-2 flex-wrap">
                  {crosscheckSavedId ? (
                    <span className="ut-mirror-settled-pill" data-testid="lens-crosscheck-saved">
                      <Icon name="check" size={11} />
                      <span>已存为交叉验证，可在「回看」页复盘</span>
                    </span>
                  ) : (
                    <span className="text-[11px] text-[var(--ink-tertiary)]">
                      把视角与现实事实冻结并排，后续回看时能清楚区分哪里看准了
                    </span>
                  )}
                  <button
                    type="button"
                    data-testid="lens-crosscheck-save"
                    disabled={savingCrosscheck || Boolean(crosscheckSavedId)}
                    onClick={() => void handleSaveCrosscheck()}
                    className="ut-btn-primary px-3 py-1 text-xs font-medium shrink-0"
                  >
                    {savingCrosscheck ? '保存中…' : crosscheckSavedId ? '已保存' : '存为交叉验证'}
                  </button>
                </div>
              </div>
            ) : null}
          </div>
        ) : null}
      </div>

      {shareOpen && showResultActions ? (() => {
        const latestRevisit = activeReading?.revisits?.length
          ? [...activeReading.revisits].reverse().find((rv) => rv.text?.trim())?.text ?? null
          : null
        const modal = (
          <ShareLensCardModal
            open={shareOpen}
            onClose={() => setShareOpen(false)}
            chart={activeChart}
            question={activeReading?.question ?? (question.trim() || null)}
            notices={
              activeReading?.notice?.length
                ? activeReading.notice
                : preview?.summary
                  ? [preview.summary]
                  : undefined
            }
            frozenHash={activeReading?.frozen_hash ?? null}
            revisitNote={latestRevisit}
          />
        )
        return typeof document !== 'undefined' ? createPortal(modal, document.body) : modal
      })() : null}
    </section>
  )
}
