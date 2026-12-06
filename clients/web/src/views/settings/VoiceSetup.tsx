import { useEffect, useMemo, useState } from 'react'
import { w5, writes } from '../../conn/client.ts'
import { SettingsSection, StatusPill } from '../../components/ui.tsx'
import { Icon } from '../../lib/icons.tsx'
import { RefusalBanner, useTarget } from '../../lib/runtime.tsx'
import {
  VOICE_MAX,
  VOICE_PATH,
  VOICE_PREFS,
  composeVoiceDraft,
  ownWordsLines,
  togglePref,
  voiceConfirmed,
  voiceSamples,
  type VoicePrefId,
} from '../../lib/voice.ts'
import { useHubGet } from '../../lib/workbench.ts'

type PageRes = { path: string; text: string; hash: string; mtime: number | null }
export type VoiceHistoryRes = { path: string; entries: { sha: string; at: number; subject: string; via: string | null }[] }
type Receipt = { sha: string | null; changed: boolean }

export type VoiceSetupSeed = {
  recommendedPrefs?: string[]
  rationale?: string
  ownerNotes?: string[]
}

export type ResolvedVoiceSetupSeed = {
  prefs: VoicePrefId[]
  words: string
  rationale: string
  hasSeed: boolean
}

export const VOICE_SEED_BANNER_TEXT =
  '已按你的初识镜像与校准反馈预选（可自由增删，你点头确认后才会写入 VOICE.md；不含盘面原文）'

const VALID_VOICE_PREF_IDS = new Set<string>(VOICE_PREFS.map((p) => p.id))

/**
 * Pure seed normalizer: keeps only valid VOICE_PREFS ids (respecting opposite-pair rules via togglePref)
 * and the user's own calibration words (never chart text).
 */
export function resolveVoiceSetupSeed(seed: VoiceSetupSeed | null | undefined): ResolvedVoiceSetupSeed {
  if (!seed) return { prefs: [], words: '', rationale: '', hasSeed: false }
  let prefs: VoicePrefId[] = []
  for (const raw of seed.recommendedPrefs ?? []) {
    const id = typeof raw === 'string' ? raw.trim() : ''
    if (!id || !VALID_VOICE_PREF_IDS.has(id)) continue
    const prefId = id as VoicePrefId
    if (!prefs.includes(prefId)) {
      prefs = togglePref(prefs, prefId)
    }
  }
  const seenNotes = new Set<string>()
  const uniqueNotes: string[] = []
  for (const raw of seed.ownerNotes ?? []) {
    const clean = typeof raw === 'string' ? raw.trim() : ''
    if (!clean || seenNotes.has(clean)) continue
    seenNotes.add(clean)
    uniqueNotes.push(clean)
  }
  const words = ownWordsLines(uniqueNotes.join('\n')).join('\n')
  const rationale = typeof seed.rationale === 'string' ? seed.rationale.trim() : ''
  return {
    prefs,
    words,
    rationale,
    hasSeed: prefs.length > 0 || words.length > 0 || rationale.length > 0,
  }
}

const today = () => {
  const d = new Date()
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`
}

// 「去确定口吻」 in 自己 / 初识镜像 opens the settings pane with this flow already open (consumed once by ProfilePane)
let openNext = false
let pendingSeed: VoiceSetupSeed | null = null
export const requestVoiceSetup = (seed?: VoiceSetupSeed | null) => {
  openNext = true
  pendingSeed = seed
    ? {
        ...(seed.recommendedPrefs ? { recommendedPrefs: [...seed.recommendedPrefs] } : {}),
        ...(seed.rationale ? { rationale: seed.rationale } : {}),
        ...(seed.ownerNotes ? { ownerNotes: [...seed.ownerNotes] } : {}),
      }
    : null
}
export const takeVoiceSetupRequest = () => {
  const v = openNext
  openNext = false
  return v
}
export const takeVoiceSetupSeed = (): VoiceSetupSeed | null => {
  const s = pendingSeed
  pendingSeed = null
  return s
}
export const peekVoiceSetupSeed = (): VoiceSetupSeed | null => pendingSeed

/** VOICE.md as the hub has it, and whether it was set together yet (lib/voice.ts voiceConfirmed) */
export function useVoiceState() {
  const page = useHubGet<PageRes>('/api/v1/self/page', { path: VOICE_PATH })
  const history = useHubGet<VoiceHistoryRes>('/api/v1/self/page/history', { path: VOICE_PATH })
  const latest = history.data?.entries[0]
  return {
    page: page.data,
    entries: history.data?.entries ?? [],
    loaded: page.data !== null,
    confirmed: voiceConfirmed(page.data?.text, latest?.via),
    reload: () => { page.reload(); history.reload() },
  }
}

/**
 * 初始化第 5 步「确定沟通口吻」(DESIGN §寸7 起头): my preferences → a draft I can edit → two made-up exchanges in the
 * default voice and the adjusted one → 「就按这个来」 writes VOICE.md (hash-locked, one git commit) and shows the
 * version. Until that press nothing is written.
 */
export function VoiceSetup({
  birthReady,
  initialSeed,
  onClose,
  onSaved,
}: {
  birthReady: boolean
  initialSeed?: VoiceSetupSeed | null
  onClose: () => void
  onSaved: () => void
}) {
  const voice = useVoiceState()
  const [appliedSeed] = useState<ResolvedVoiceSetupSeed>(() =>
    resolveVoiceSetupSeed(initialSeed !== undefined ? initialSeed : peekVoiceSetupSeed()),
  )
  const [prefs, setPrefs] = useState<VoicePrefId[]>(() => appliedSeed.prefs)
  const [words, setWords] = useState(() => appliedSeed.words)
  const [draft, setDraft] = useState(() =>
    composeVoiceDraft({ prefs: appliedSeed.prefs, words: appliedSeed.words, date: today() }),
  )
  const [handEdited, setHandEdited] = useState(false)
  const [receipt, setReceipt] = useState<Receipt | null>(null)
  const [err, setErr] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const target = `self_page:${VOICE_PATH}`
  const { busy, refusal } = useTarget(target)

  // Clear pending module-level seed after mount so later manual opens start clean (StrictMode-safe).
  useEffect(() => {
    if (initialSeed === undefined && pendingSeed !== null) {
      pendingSeed = null
    }
  }, [initialSeed])

  const composed = useMemo(() => composeVoiceDraft({ prefs, words, date: today() }), [prefs, words])
  // follow the picks until I edit the draft by hand; then only the 「按上面重新生成」 button replaces it
  useEffect(() => { if (!handEdited) setDraft(composed) }, [composed, handEdited])
  const samples = useMemo(() => voiceSamples(prefs), [prefs])
  const length = [...draft].length
  const tooLong = length > VOICE_MAX

  const confirm = async () => {
    if (!voice.page) return
    setSaving(true)
    setErr(null)
    const r = await w5.putSelfPage(VOICE_PATH, draft, voice.page.hash)
    setSaving(false)
    if (r.ok) {
      const stale = writes.refusal(target)
      if (stale) writes.dismiss(stale.id)
      const body = r.body as { changed?: boolean; sha?: string | null } | undefined
      setReceipt({ sha: body?.sha ?? null, changed: Boolean(body?.changed) })
      voice.reload()
      onSaved()
      return
    }
    setErr(r.status === 409 ? 'VOICE.md 在你打开之后被改过了（可能是对话里刚调过）。已重新读取，再确认一次。' : r.error || '没写成，VOICE.md 没有变')
    voice.reload()
  }

  if (receipt) {
    return (
      <SettingsSection title="沟通口吻已确定" description="写进了 VOICE.md，只在你本人的对话里生效，不进别人的会话。">
        <div data-testid="voice-receipt" className="p-4 flex flex-col gap-2 text-xs text-[var(--ink-primary)]">
          <div className="flex items-center gap-2">
            <StatusPill tone="ok" dot>已确认</StatusPill>
            <span>
              {receipt.changed
                ? <>已写入 <code className="font-mono">VOICE.md</code>{receipt.sha ? <>，版本 <code className="font-mono">{receipt.sha}</code></> : null}，从下一轮对话起按这个说话。</>
                : <>和现在的 <code className="font-mono">VOICE.md</code> 一样，没有新版本。</>}
            </span>
          </div>
          <div className="text-[var(--ink-secondary)]">
            随时可以改：在对话里直接说「说话直接点」这类，它会当场改并告诉你改了哪条；也可以在左侧「自己」页查看、编辑，或一键回到以前的版本。每月复盘最后它最多提 1 条调整，你点头才改。
          </div>
          <div className="flex justify-end pt-1">
            <button type="button" onClick={onClose} className="ut-btn-sec px-3 py-1 text-xs">好的</button>
          </div>
        </div>
      </SettingsSection>
    )
  }

  return (
    <SettingsSection
      title="确定沟通口吻"
      description="默认是「说透、直接」：先说结论，给明确判断，不拿“可能”“也许”稀释。下面按你的习惯调一调；只有你点「就按这个来」才会写进 VOICE.md。"
    >
      <div data-testid="voice-setup" className="p-4 flex flex-col gap-4 text-xs">
        {!voice.loaded ? <div className="text-[var(--ink-tertiary)]">正在读取 VOICE.md…</div> : null}

        {appliedSeed.hasSeed ? (
          <div
            data-testid="voice-seed-banner"
            className="px-3 py-2.5 rounded-[var(--r-inset)] border border-[var(--accent)]/30 bg-[var(--accent-soft)] text-xs text-[var(--ink-primary)] flex flex-col gap-1"
          >
            <div className="flex items-center gap-1.5 font-medium text-[var(--accent)]">
              <Icon name="sparkle" size={12} className="shrink-0" />
              <span>{VOICE_SEED_BANNER_TEXT}</span>
            </div>
            {appliedSeed.rationale ? (
              <div className="text-[var(--ink-secondary)] leading-relaxed">{appliedSeed.rationale}</div>
            ) : null}
          </div>
        ) : null}

        <div className="flex flex-col gap-2">
          <div className="font-medium text-[var(--ink-primary)]">1. 你受用哪种说法？（可多选，可不选）</div>
          <div className="flex flex-wrap gap-1.5">
            {VOICE_PREFS.map((p) => {
              const on = prefs.includes(p.id)
              return (
                <button
                  key={p.id}
                  type="button"
                  aria-pressed={on}
                  data-testid={`voice-pref-${p.id}`}
                  title={p.rule}
                  onClick={() => setPrefs((cur) => togglePref(cur, p.id))}
                  className={`px-2.5 py-1 rounded-[var(--r-inset)] border transition-colors ${
                    on
                      ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                      : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
                  }`}
                >
                  {p.label}
                </button>
              )
            })}
          </div>
          <textarea
            data-testid="voice-words"
            value={words}
            onChange={(e) => setWords(e.target.value)}
            rows={2}
            placeholder="用你自己的话说一两句，一行一条（可不填）。比如：我烦躁的时候别跟我讲道理。"
            className="w-full p-2.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40 text-xs leading-relaxed text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)] resize-y"
          />
          <div className="text-xs text-[var(--ink-tertiary)]">
            你的原话分量高于镜头，会原样写进草案。
            {birthReady
              ? '已填出生信息：也可以在对话里说「按镜头帮我看看我受用哪种说法，拟一版口吻」，它看完紫微 / 八字后拟一版，你点头才写。'
              : '没填出生信息也行；想参考镜头，可以在对话里让它起一卦再拟一版，你点头才写。'}
          </div>
        </div>

        <div className="flex flex-col gap-2">
          <div className="font-medium text-[var(--ink-primary)]">2. 同一句话，两种说法（虚构的示例）</div>
          <div className="grid grid-cols-1 md:grid-cols-2 gap-2.5">
            {samples.map((s) => (
              <div key={s.ask} data-testid="voice-sample" className="ut-card p-3 flex flex-col gap-2">
                <div className="text-[var(--ink-secondary)]">你：{s.ask}</div>
                <div className="flex flex-col gap-0.5">
                  <div className="text-xs text-[var(--ink-tertiary)]">默认口吻</div>
                  <div className="whitespace-pre-wrap text-[var(--ink-secondary)]">{s.before}</div>
                </div>
                <div className="flex flex-col gap-0.5">
                  <div className="text-xs text-[var(--accent)]">按你的调整</div>
                  <div className="whitespace-pre-wrap text-[var(--ink-primary)]">{prefs.length ? s.after : '（还没选调整，和默认一样）'}</div>
                </div>
              </div>
            ))}
          </div>
        </div>

        <div className="flex flex-col gap-2">
          <div className="flex items-center justify-between gap-2">
            <div className="font-medium text-[var(--ink-primary)]">3. 拟定的口吻草案（可以直接改）</div>
            {handEdited ? (
              <button
                type="button"
                onClick={() => { setHandEdited(false); setDraft(composed) }}
                className="ut-btn-ghost px-2 py-0.5 text-xs inline-flex items-center gap-1"
              >
                <Icon name="refresh" size={11} />
                <span>按上面重新生成</span>
              </button>
            ) : null}
          </div>
          <textarea
            data-testid="voice-draft"
            value={draft}
            onChange={(e) => { setDraft(e.target.value); setHandEdited(true) }}
            rows={12}
            className="w-full p-3 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40 font-mono text-xs leading-relaxed text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)] resize-y"
          />
          <div className={`text-xs ${tooLong ? 'text-[var(--status-danger)]' : 'text-[var(--ink-tertiary)]'}`}>
            {length} / {VOICE_MAX} 字。只写怎么说话；不要写盘面原文。
          </div>
        </div>

        {err ? (
          <div className="px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] border border-[var(--status-danger)]/25 text-[var(--status-danger)]">{err}</div>
        ) : null}
        <RefusalBanner op={refusal} />

        <div className="flex items-center justify-end gap-2 pt-1 border-t border-[var(--border-subtle)]">
          <span className="mr-auto text-xs text-[var(--ink-tertiary)]">
            {voice.confirmed ? '你之前已经确认过一版；这次确认会换成新的一版，旧版能在「自己」页回滚。' : '现在用的是默认口吻，还没和你一起定过。'}
          </span>
          <button type="button" onClick={onClose} className="ut-btn-ghost px-3 py-1.5 text-xs">先不定</button>
          <button
            type="button"
            data-testid="voice-confirm"
            disabled={saving || Boolean(busy) || !voice.page || tooLong || !draft.trim()}
            onClick={() => void confirm()}
            className="ut-btn-primary px-4 py-1.5 text-xs font-medium"
          >
            {saving || busy ? '写入中…' : '就按这个来'}
          </button>
        </div>
      </div>
    </SettingsSection>
  )
}
