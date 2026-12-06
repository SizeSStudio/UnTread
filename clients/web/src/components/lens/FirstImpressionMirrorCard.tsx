import { useCallback, useEffect, useState } from 'react'
import { createPortal } from 'react-dom'
import type { FormPayload } from '../../../../../protocol/api/config-form.ts'
import type { MirrorHypothesis, MirrorRes } from '../../../../../protocol/api/ledgers.ts'
import { fetchMirror, type ReadConn } from '../../../../shared/src/w5/fetch.ts'
import { conn as defaultConn, w5 } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import type { VoiceSetupSeed } from '../../views/settings/VoiceSetup.tsx'
import { toast } from '../ui.tsx'
import '../../styles/lens-chat.css'
import { BaziChartCard } from './BaziChartCard.tsx'
import { CityPicker, ShichenPicker } from './CityPicker.tsx'
import { ShareLensCardModal } from './ShareLensCardModal.tsx'
import { ZiweiChartCard } from './ZiweiChartCard.tsx'
import {
  extractBirthDraft,
  mergeBirthIntoProfileValues,
  validateInlineBirthDraft,
  writeMirrorDismissed,
  type InlineBirthDraft,
} from './chat-helpers.ts'

export const PRACTICE_PAGE_PATH = 'self/practice.md'

export type FirstImpressionMirrorCardProps = {
  /** Optional pre-loaded MirrorRes (used in SSR tests or hydrated handoffs). */
  initialData?: MirrorRes | null
  /** Optional ReadConn override (pass `null` for offline/static render). */
  conn?: ReadConn | null
  /** Persist dismiss state into sessionStorage when user skips/closes (default true). */
  persistDismiss?: boolean
  onDismiss?: () => void
  onBirthSaved?: () => void
  onOpenVoiceSetup?: (seed?: VoiceSetupSeed) => void
  className?: string
}

type ChartPreviewTab = 'bazi' | 'ziwei' | 'split'

type SettledFeedback = {
  feeling: 'resonant' | 'not_quite'
  note?: string
}

type SelfPagePayload = {
  path?: string
  text: string
  hash: string
}

function parseSelfPagePayload(body: unknown): SelfPagePayload | null {
  if (!body || typeof body !== 'object') return null
  const rec = body as { text?: unknown; hash?: unknown; path?: unknown }
  if (typeof rec.text !== 'string' || typeof rec.hash !== 'string') return null
  return {
    path: typeof rec.path === 'string' ? rec.path : undefined,
    text: rec.text,
    hash: rec.hash,
  }
}

/**
 * Build a privacy-safe VoiceSetupSeed from mirror.voice_suggestion + owner's own calibration notes.
 * Strictly omits all chart text, pillars, stars, and hypothesis source cues (§寸7).
 */
export function buildMirrorVoiceSeed(
  mirror: MirrorRes | null | undefined,
  settledById: Record<string, SettledFeedback> = {},
): VoiceSetupSeed | undefined {
  if (!mirror) return undefined
  const recommendedPrefs = (mirror.voice_suggestion?.recommended_prefs ?? [])
    .map((p) => p.trim())
    .filter(Boolean)
  const rationale = mirror.voice_suggestion?.rationale?.trim() || ''

  const seenNotes = new Set<string>()
  const ownerNotes: string[] = []
  const pushNote = (raw: string | undefined) => {
    const clean = raw?.trim()
    if (!clean || seenNotes.has(clean)) return
    seenNotes.add(clean)
    ownerNotes.push(clean)
  }
  for (const h of mirror.hypotheses ?? []) {
    pushNote(settledById[h.id]?.note)
    pushNote(h.owner_note)
  }
  for (const fb of Object.values(settledById)) {
    pushNote(fb.note)
  }

  if (recommendedPrefs.length === 0 && !rationale && ownerNotes.length === 0) {
    return undefined
  }
  return {
    ...(recommendedPrefs.length > 0 ? { recommendedPrefs } : {}),
    ...(rationale ? { rationale } : {}),
    ...(ownerNotes.length > 0 ? { ownerNotes } : {}),
  }
}

/**
 * Cleanly append a practice markdown snippet onto existing `self/practice.md` text without clobbering.
 * Detects exact existing matches to prevent duplicate appends on retry/conflict reload.
 */
export function appendPracticeSnippet(
  existingText: string,
  snippet: string,
): { nextText: string; alreadyPresent: boolean } {
  const cleanSnippet = snippet.replace(/\r\n?/g, '\n').trim()
  if (!cleanSnippet) {
    return { nextText: existingText, alreadyPresent: false }
  }
  const normalized = existingText.replace(/\r\n?/g, '\n')
  const trimmedEnd = normalized.trimEnd()
  if (!trimmedEnd) {
    return { nextText: `${cleanSnippet}\n`, alreadyPresent: false }
  }
  if (normalized.includes(cleanSnippet)) {
    return {
      nextText: normalized.endsWith('\n') ? normalized : `${normalized}\n`,
      alreadyPresent: true,
    }
  }
  return {
    nextText: `${trimmedEnd}\n\n${cleanSnippet}\n`,
    alreadyPresent: false,
  }
}

export type PracticePutResult =
  | { ok: true; status?: number; body?: unknown }
  | { ok: false; status?: number; error?: string; body?: unknown }

export type SavePracticeResult = {
  ok: boolean
  alreadyPresent?: boolean
  retriedAfterConflict?: boolean
  error?: string
}

/**
 * Read current `self/practice.md`, append the user-approved snippet cleanly, and hash-lock save.
 * Handles 409 version conflict by reloading the latest page and retrying once cleanly.
 */
export async function savePracticeSuggestionWithConflictRetry(opts: {
  conn: ReadConn
  putSelfPage: (path: string, text: string, hash: string) => Promise<PracticePutResult>
  snippet: string
}): Promise<SavePracticeResult> {
  const cleanSnippet = opts.snippet.trim()
  if (!cleanSnippet) {
    return { ok: false, error: '先留一句想记入当下功课的文字再确认' }
  }

  const readLatestPage = async (): Promise<{ ok: true; page: SelfPagePayload } | { ok: false; error: string }> => {
    const res = await opts.conn.request('GET', '/api/v1/self/page', {
      query: { path: PRACTICE_PAGE_PATH },
    })
    if (res.status !== 200) {
      const msg = (res.body as { error?: string } | null)?.error || '读取 self/practice.md 失败，请稍后重试'
      return { ok: false, error: msg }
    }
    const parsed = parseSelfPagePayload(res.body)
    if (!parsed) {
      return { ok: false, error: '未能解析 self/practice.md 当前内容' }
    }
    return { ok: true, page: parsed }
  }

  const firstRead = await readLatestPage()
  if (!firstRead.ok) return { ok: false, error: firstRead.error }

  const firstMerge = appendPracticeSnippet(firstRead.page.text, cleanSnippet)
  if (firstMerge.alreadyPresent) {
    return { ok: true, alreadyPresent: true }
  }

  const firstPut = await opts.putSelfPage(PRACTICE_PAGE_PATH, firstMerge.nextText, firstRead.page.hash)
  if (firstPut.ok) {
    return { ok: true }
  }

  if (firstPut.status === 409) {
    // Reload authoritative latest page (preferring fresh GET, falling back to conflict payload page).
    const reloadRead = await readLatestPage()
    const conflictPage = parseSelfPagePayload((firstPut.body as { page?: unknown } | undefined)?.page)
    const latest = reloadRead.ok ? reloadRead.page : conflictPage
    if (!latest) {
      return {
        ok: false,
        retriedAfterConflict: true,
        error: 'self/practice.md 刚刚在别处被更新，且重新读取失败，请稍后再试',
      }
    }
    const retryMerge = appendPracticeSnippet(latest.text, cleanSnippet)
    if (retryMerge.alreadyPresent) {
      return { ok: true, alreadyPresent: true, retriedAfterConflict: true }
    }
    const retryPut = await opts.putSelfPage(PRACTICE_PAGE_PATH, retryMerge.nextText, latest.hash)
    if (retryPut.ok) {
      return { ok: true, retriedAfterConflict: true }
    }
    return {
      ok: false,
      retriedAfterConflict: true,
      error:
        retryPut.status === 409
          ? 'self/practice.md 刚刚再次被改动，已刷新最新版本，请再点一次「点头记入当下功课」确认写入。'
          : retryPut.error || '重新同步后写入 self/practice.md 失败，请稍后重试',
    }
  }

  const bodyErr = (firstPut.body as { error?: string } | undefined)?.error
  return { ok: false, error: bodyErr || firstPut.error || '写入 self/practice.md 失败，请稍后重试' }
}

/**
 * Quiet, dismissible Porcelain-Slate cold-start card ("初识镜像"):
 * - When `!birth_ready`: compact inline Solar/Lunar birth entry with CityPicker + ShichenPicker
 *   that hash-lock saves `/api/v1/self/profile` and immediately reloads `/api/v1/lenses/mirror`.
 * - When `birth_ready`: compact Bazi + Ziwei visual preview + 3 plain-Chinese hypotheses with
 *   1-click calibration (`戳中了` / `不太像，我其实是…`), optional practice suggestion loop,
 *   local privacy-stripped share card export, and calm CTA to draft `VOICE.md`.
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

  // Collapsible self/practice.md 1-click approval state
  const [practiceOpen, setPracticeOpen] = useState(true)
  const [practiceDraft, setPracticeDraft] = useState(
    () => initialData?.practice_suggestion?.markdown_snippet ?? '',
  )
  const [practiceEdited, setPracticeEdited] = useState(false)
  const [savingPractice, setSavingPractice] = useState(false)
  const [practiceSaved, setPracticeSaved] = useState(false)
  const [practiceStatusNote, setPracticeStatusNote] = useState<string | null>(null)
  const [practiceErr, setPracticeErr] = useState<string | null>(null)

  // Privacy-stripped local ShareLensCardModal state
  const [shareOpen, setShareOpen] = useState(false)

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
    if (res.practice_suggestion?.markdown_snippet) {
      setPracticeDraft((cur) => (practiceEdited && cur.trim() ? cur : res.practice_suggestion!.markdown_snippet))
    }
  }, [practiceEdited])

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

  const handleSavePractice = async () => {
    if (savingPractice) return
    const snippet = practiceDraft.trim()
    if (!snippet) {
      setPracticeErr('先留一句想记入当下功课的文字再确认')
      return
    }
    if (!activeConn || !activeConn.live) {
      setPracticeErr('主节点暂未连上，连上后再点头记入即可')
      return
    }
    setSavingPractice(true)
    setPracticeErr(null)
    setPracticeStatusNote(null)
    try {
      const res = await savePracticeSuggestionWithConflictRetry({
        conn: activeConn,
        putSelfPage: (path, text, hash) => w5.putSelfPage(path, text, hash),
        snippet,
      })
      if (!res.ok) {
        setPracticeErr(res.error || '写入 self/practice.md 失败，请稍后重试')
        return
      }
      setPracticeSaved(true)
      const note = res.alreadyPresent
        ? '这条功课已在 self/practice.md 中，未重复写入'
        : res.retriedAfterConflict
          ? '已同步最新功课并记入 self/practice.md'
          : '已记入当下功课（self/practice.md）'
      setPracticeStatusNote(note)
      toast.success(note)
    } catch (e) {
      setPracticeErr(e instanceof Error ? e.message : '写入 self/practice.md 时连接中断')
    } finally {
      setSavingPractice(false)
    }
  }

  const hasBazi = Boolean(data?.bazi)
  const hasZiwei = Boolean(data?.ziwei)
  const settledCount = Object.keys(settledById).length
  const shareChart = chartTab === 'ziwei' && data?.ziwei ? data.ziwei : (data?.bazi ?? data?.ziwei ?? null)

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
        <div className="flex items-center gap-1.5 shrink-0">
          {data?.birth_ready ? (
            <button
              type="button"
              data-testid="mirror-share-btn"
              onClick={() => setShareOpen(true)}
              className="ut-btn-sec px-2.5 py-1 text-xs inline-flex items-center gap-1 shrink-0"
              title="生成 100% 本地脱敏分享卡片"
            >
              <Icon name="image" size={12} />
              <span>导出脱敏图</span>
            </button>
          ) : null}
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
        </div>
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

            {/* Collapsible self/practice.md 1-click approval suggestion */}
            {data.practice_suggestion ? (
              <div className="ut-mirror-practice-card" data-testid="mirror-practice-card">
                <button
                  type="button"
                  data-testid="mirror-practice-toggle"
                  aria-expanded={practiceOpen}
                  onClick={() => setPracticeOpen((v) => !v)}
                  className="ut-mirror-practice-head"
                >
                  <span className="flex items-center gap-2 min-w-0 flex-1 text-left">
                    <Icon name="self" size={13} className="text-[var(--accent)] shrink-0" />
                    <span className="text-xs font-medium text-[var(--ink-primary)] truncate">
                      这一阶段的一句参考功课（<code className="font-mono text-[11px]">self/practice.md</code>）
                    </span>
                    {practiceSaved ? (
                      <span className="ut-mirror-settled-pill shrink-0" data-testid="mirror-practice-saved-pill">
                        <Icon name="check" size={11} />
                        <span>已记入</span>
                      </span>
                    ) : null}
                  </span>
                  <Icon
                    name={practiceOpen ? 'chevronDown' : 'chevron'}
                    size={13}
                    className="text-[var(--ink-tertiary)] shrink-0"
                  />
                </button>

                {practiceOpen ? (
                  <div className="ut-mirror-practice-body" data-testid="mirror-practice-body-panel">
                    <div className="flex flex-col gap-1">
                      <div
                        className="text-xs font-semibold text-[var(--ink-primary)]"
                        data-testid="mirror-practice-title"
                      >
                        {data.practice_suggestion.title}
                      </div>
                      <p
                        className="text-xs text-[var(--ink-secondary)] leading-relaxed m-0"
                        data-testid="mirror-practice-body"
                      >
                        {data.practice_suggestion.body}
                      </p>
                    </div>

                    <label className="flex flex-col gap-1">
                      <span className="text-[11px] text-[var(--ink-tertiary)]">
                        准备追加到 <code className="font-mono">self/practice.md</code> 的内容（可直接修改）
                      </span>
                      <textarea
                        data-testid="mirror-practice-snippet"
                        rows={3}
                        value={practiceDraft}
                        disabled={savingPractice}
                        onChange={(e) => {
                          setPracticeDraft(e.target.value)
                          setPracticeEdited(true)
                          setPracticeSaved(false)
                          setPracticeStatusNote(null)
                          setPracticeErr(null)
                        }}
                        className="ut-mirror-input ut-mirror-practice-textarea font-mono text-xs"
                      />
                    </label>

                    {practiceErr ? (
                      <div
                        role="alert"
                        data-testid="mirror-practice-error"
                        className="px-2.5 py-1.5 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] border border-[var(--status-danger)]/25 text-xs text-[var(--status-danger)]"
                      >
                        {practiceErr}
                      </div>
                    ) : null}

                    <div className="flex items-center justify-between gap-2 flex-wrap">
                      <span className="text-[11px] text-[var(--ink-tertiary)]">
                        {practiceStatusNote ?? '不会覆盖原有功课，只在你点头后追加到 self/practice.md 末尾。'}
                      </span>
                      <button
                        type="button"
                        data-testid="mirror-practice-confirm"
                        disabled={savingPractice || !practiceDraft.trim() || practiceSaved}
                        onClick={() => void handleSavePractice()}
                        className="ut-btn-primary px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1 shrink-0"
                      >
                        <Icon name="check" size={12} />
                        <span>
                          {savingPractice ? '写入中…' : practiceSaved ? '已记入当下功课' : '点头记入当下功课'}
                        </span>
                      </button>
                    </div>
                  </div>
                ) : null}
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
                    {data.voice_suggestion?.rationale?.trim() ||
                      '结合刚才的节奏印象拟一版语气草案，你点头确认后才会写进 VOICE.md。'}
                  </span>
                </div>
                <button
                  type="button"
                  data-testid="mirror-voice-cta"
                  onClick={() => onOpenVoiceSetup(buildMirrorVoiceSeed(data, settledById))}
                  className="ut-btn-primary px-3 py-1.5 text-xs font-medium shrink-0"
                >
                  据此起草我的语气卡 (VOICE.md)
                </button>
              </div>
            ) : null}
          </>
        )}
      </div>

      {shareOpen && data?.birth_ready ? (() => {
        const modal = (
          <ShareLensCardModal
            open={shareOpen}
            onClose={() => setShareOpen(false)}
            chart={shareChart}
            title={shareChart ? undefined : '初识镜像 · 节奏留存'}
            notices={data.intro ? [data.intro] : undefined}
            mirrorHypotheses={data.hypotheses.map((h) => ({ title: h.title, body: h.body }))}
          />
        )
        return typeof document !== 'undefined' ? createPortal(modal, document.body) : modal
      })() : null}
    </section>
  )
}
