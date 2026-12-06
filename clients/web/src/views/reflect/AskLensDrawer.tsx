import { useEffect, useMemo, useState } from 'react'
import type { ChartData, Matter } from '../../../../../protocol/api/entities.ts'
import type { Lens, LensExecutorStatus } from '../../../../../protocol/api/ledgers.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { previewLens } from '../../../../shared/src/w5/fetch.ts'
import { lensName } from '../../../../shared/src/w5/labels.ts'
import { LensChartCard } from '../../components/lens/index.ts'
import { conn, store, w5 } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { RefusalBanner, useTarget } from '../../lib/runtime.tsx'
import { localDateStr, type SettingsPane } from '../../lib/workbench.ts'
import { useList } from '../../store/hooks.ts'
import '../../styles/lens-reflect.css'
import {
  buildRevisitPresets,
  CAST_METHOD_OPTIONS,
  defaultMethodForLens,
  filterActiveMatters,
  inferBirthReady,
  isDuZeBuGaoError,
  resolveAskLensOptions,
  resolveInterpretationStatus,
  type CastMethodId,
} from './lens-reflect-helpers.ts'

export type AskLensDrawerProps = {
  lenses: Lens[]
  executor?: LensExecutorStatus | null
  birthReady?: boolean | null
  matters?: readonly Matter[]
  today?: string
  onSubmitted: () => void
  onClose?: () => void
  onOpenSettings: (pane: SettingsPane) => void
  /** Optional initial state for SSR/unit verification. */
  initialLens?: string
  initialMethod?: string
  initialPreviewChart?: ChartData | null
  initialShowChangedBecause?: boolean
}

export function AskLensDrawer({
  lenses,
  executor = null,
  birthReady = null,
  matters,
  today,
  onSubmitted,
  onClose,
  onOpenSettings,
  initialLens,
  initialMethod,
  initialPreviewChart = null,
  initialShowChangedBecause = false,
}: AskLensDrawerProps) {
  const effectiveToday = today ?? localDateStr(0)
  const storeMatters = useList(store, 'matter')
  const activeMatters = useMemo(
    () => filterActiveMatters(matters ?? storeMatters.map((r) => r.data)),
    [matters, storeMatters],
  )

  const effectiveBirthReady = useMemo(
    () => inferBirthReady(birthReady, lenses),
    [birthReady, lenses],
  )

  const lensOptions = useMemo(() => resolveAskLensOptions(lenses), [lenses])
  const modeStatus = useMemo(() => resolveInterpretationStatus(executor), [executor])
  const revisitPresets = useMemo(() => buildRevisitPresets(effectiveToday), [effectiveToday])

  const [askLens, setAskLens] = useState<string>(() => {
    if (initialLens) return initialLens
    const firstUsable = lensOptions.find((l) => l.on && (!l.needsBirth || effectiveBirthReady))
    return firstUsable?.id ?? lensOptions[0]?.id ?? 'liuyao'
  })

  const currentLens = useMemo(
    () => lensOptions.find((l) => l.id === askLens) ?? lensOptions[0]!,
    [lensOptions, askLens],
  )

  const [askMethod, setAskMethod] = useState<string>(() => {
    if (initialMethod) return initialMethod
    return defaultMethodForLens(currentLens, effectiveBirthReady)
  })

  const [castMethod, setCastMethod] = useState<CastMethodId>('coins')
  const [askQuestion, setAskQuestion] = useState('')
  const [matterId, setMatterId] = useState<string>('')
  const [revisitAt, setRevisitAt] = useState<string>('')
  const [changedBecause, setChangedBecause] = useState('')
  const [showChangedBecause, setShowChangedBecause] = useState(initialShowChangedBecause)
  const [duzeHint, setDuzeHint] = useState<string | null>(null)

  const [previewChart, setPreviewChart] = useState<ChartData | null>(initialPreviewChart)
  const [previewBusy, setPreviewBusy] = useState(false)
  const [previewError, setPreviewError] = useState<string | null>(null)

  const { busy: askBusy, refusal: askRefusal } = useTarget('reading-ask')

  // Keep method valid when lens switches.
  useEffect(() => {
    if (!currentLens.methods.some((m) => m.id === askMethod)) {
      setAskMethod(defaultMethodForLens(currentLens, effectiveBirthReady))
    }
  }, [currentLens, askMethod, effectiveBirthReady])

  // Reveal changed_because automatically if a refusal reports 渎则不告.
  useEffect(() => {
    if (askRefusal && isDuZeBuGaoError(askRefusal.error)) {
      setShowChangedBecause(true)
      setDuzeHint(askRefusal.error ?? null)
    }
  }, [askRefusal])

  const currentMethod = useMemo(
    () => currentLens.methods.find((m) => m.id === askMethod) ?? currentLens.methods[0],
    [currentLens, askMethod],
  )

  const methodNeedsBirth = Boolean(currentMethod?.needsBirth)
  const birthBlocked = methodNeedsBirth && !effectiveBirthReady
  const showCastPicker = currentLens.id === 'liuyao' && currentMethod?.id === 'cast'

  const handleSelectLens = (nextLensId: string) => {
    setAskLens(nextLensId)
    const found = lensOptions.find((l) => l.id === nextLensId)
    if (found) setAskMethod(defaultMethodForLens(found, effectiveBirthReady))
    setPreviewChart(null)
    setPreviewError(null)
    setDuzeHint(null)
  }

  const handleSelectMethod = (nextMethodId: string) => {
    setAskMethod(nextMethodId)
    setPreviewChart(null)
    setPreviewError(null)
    setDuzeHint(null)
  }

  const handlePreview = async () => {
    if (previewBusy || birthBlocked) return
    setPreviewBusy(true)
    setPreviewError(null)
    const res = await previewLens(conn, {
      lens: currentLens.id,
      method: currentMethod?.id,
      ...(showCastPicker ? { cast_method: castMethod } : {}),
      ...(askQuestion.trim() ? { question: askQuestion.trim() } : {}),
    })
    setPreviewBusy(false)
    if (res.ok) {
      setPreviewChart(res.data.chart_data)
    } else {
      setPreviewError(res.error)
    }
  }

  const submitAsk = async () => {
    // Same guard as the button: Enter must not start a second reading run while one is in flight.
    if (askBusy || birthBlocked || !currentLens.id || !askQuestion.trim()) return
    const parsedMatterId = matterId ? Number(matterId) : undefined
    const horizon = currentMethod?.horizon ?? (parsedMatterId ? 'matter' : undefined)
    const r = await w5.askReading({
      lens: currentLens.id,
      ...(currentMethod?.id ? { method: currentMethod.id } : {}),
      ...(showCastPicker ? { cast_method: castMethod } : {}),
      question: askQuestion.trim(),
      ...(horizon ? { horizon } : {}),
      ...(parsedMatterId && Number.isInteger(parsedMatterId) && parsedMatterId > 0
        ? { matter_id: parsedMatterId }
        : {}),
      ...(revisitAt ? { revisit_at: revisitAt } : {}),
      mode: 'auto',
      ...(changedBecause.trim() ? { changed_because: changedBecause.trim() } : {}),
    })
    if (r.ok) {
      setAskQuestion('')
      setChangedBecause('')
      setShowChangedBecause(false)
      setDuzeHint(null)
      setPreviewChart(null)
      onSubmitted()
    } else if (isDuZeBuGaoError(r.error)) {
      setShowChangedBecause(true)
      setDuzeHint(r.error ?? null)
    }
  }

  return (
    <section
      className="ut-reveal ut-ask-drawer"
      data-testid="ask-lens-drawer"
      aria-label="发起一次视角参考"
    >
      {/* Top header + honest interpretation engine badge */}
      <div className="ut-ask-top">
        <div className="flex items-center gap-2 flex-wrap">
          <span className="text-[13.5px] font-semibold text-[var(--ink-primary)]">发起一次视角参考</span>
          <span
            className="ut-mode-badge"
            data-mode={modeStatus.mode}
            data-testid="ask-mode-badge"
            title={modeStatus.reason ?? modeStatus.detail}
          >
            <span className="ut-mode-dot" aria-hidden="true" />
            <span className="font-medium">{modeStatus.label}</span>
            <span className="opacity-85">· {modeStatus.detail}</span>
          </span>
        </div>

        <div className="flex items-center gap-2.5 shrink-0">
          <button
            type="button"
            onClick={() => onOpenSettings('profile')}
            className="text-xs text-[var(--accent)] hover:underline"
          >
            出生信息与视角设置 →
          </button>
          {onClose ? (
            <button
              type="button"
              onClick={onClose}
              aria-label="关闭抽屉"
              className="p-1 rounded-[var(--r-btn)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)]"
            >
              <Icon name="close" size={14} />
            </button>
          ) : null}
        </div>
      </div>

      {/* Lens selector: 八字 / 紫微 / 六爻 */}
      <div className="ut-ask-section-row">
        <span className="ut-ask-field-label">视角</span>
        <div className="flex flex-wrap gap-1.5" role="radiogroup" aria-label="选择视角">
          {lensOptions.map((l) => {
            const active = currentLens.id === l.id
            const label = lensName(l.id) || l.label
            return (
              <button
                key={l.id}
                type="button"
                role="radio"
                aria-checked={active}
                data-testid={`ask-lens-${l.id}`}
                onClick={() => handleSelectLens(l.id)}
                className={`px-2.5 py-1 rounded-[var(--r-inset)] border text-xs transition-colors ${
                  active
                    ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                    : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
                }`}
              >
                {label}
                {!l.on ? '（设置未开）' : ''}
              </button>
            )
          })}
        </div>
      </div>

      {/* Method selector */}
      <div className="ut-ask-section-row">
        <span className="ut-ask-field-label">方式</span>
        <div className="flex flex-wrap gap-1.5" role="radiogroup" aria-label="选择起盘方式">
          {currentLens.methods.map((m) => {
            const active = currentMethod?.id === m.id
            const needsBirthMissing = m.needsBirth && !effectiveBirthReady
            return (
              <button
                key={m.id}
                type="button"
                role="radio"
                aria-checked={active}
                data-testid={`ask-method-${m.id}`}
                title={m.description ?? m.label}
                onClick={() => handleSelectMethod(m.id)}
                className={`px-2.5 py-1 rounded-[var(--r-inset)] border text-xs transition-colors ${
                  active
                    ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                    : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
                }`}
              >
                {m.label}
                {needsBirthMissing ? ' · 需生辰' : ''}
              </button>
            )
          })}
        </div>
      </div>

      {/* Casting method selector (only when liuyao:cast) */}
      {showCastPicker ? (
        <div className="ut-ask-section-row" data-testid="ask-cast-method-row">
          <span className="ut-ask-field-label">起卦法</span>
          <div className="flex flex-wrap gap-1.5" role="radiogroup" aria-label="六爻起卦方式">
            {CAST_METHOD_OPTIONS.map((cm) => {
              const active = castMethod === cm.id
              return (
                <button
                  key={cm.id}
                  type="button"
                  role="radio"
                  aria-checked={active}
                  data-testid={`ask-cast-${cm.id}`}
                  onClick={() => {
                    setCastMethod(cm.id)
                    setPreviewChart(null)
                  }}
                  className={`px-2.5 py-1 rounded-[var(--r-inset)] border text-xs transition-colors ${
                    active
                      ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                      : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
                  }`}
                >
                  {cm.label}
                </button>
              )
            })}
          </div>
        </div>
      ) : null}

      {/* Birth requirement callout (only when chosen method needs birth info and it is not set yet) */}
      {birthBlocked ? (
        <div className="ut-ask-birth-cta" data-testid="ask-birth-required">
          <span>
            「{lensName(currentLens.id) || currentLens.label} · {currentMethod?.label}」需要完整出生信息（日期、时间、性别、出生地）；不需要生辰的六爻与紫占现在即可直接使用。
          </span>
          <button
            type="button"
            data-testid="ask-birth-setup-btn"
            onClick={() => onOpenSettings('profile')}
            className="px-2.5 py-1 rounded-[var(--r-btn)] border border-current bg-[var(--bg-surface)] text-xs font-medium shrink-0"
          >
            去填写出生信息 →
          </button>
        </div>
      ) : null}

      {/* Optional anchors: Matter link + Revisit Date presets */}
      <div className="ut-ask-meta-grid">
        <label className="inline-flex items-center gap-1.5 text-xs text-[var(--ink-secondary)]">
          <span className="text-[var(--ink-tertiary)]">关联事项</span>
          <select
            value={matterId}
            onChange={(e) => setMatterId(e.target.value)}
            data-testid="ask-matter-select"
            className="ut-ask-select max-w-[200px]"
          >
            <option value="">不关联具体事项</option>
            {activeMatters.map((m) => (
              <option key={m.id} value={m.id}>
                {m.title || `事项 #${m.id}`}
              </option>
            ))}
          </select>
        </label>

        <div className="flex items-center gap-1.5 flex-wrap">
          <span className="text-xs text-[var(--ink-tertiary)]">约定回看</span>
          {revisitPresets.map((p) => {
            const active = revisitAt === p.date
            return (
              <button
                key={p.id}
                type="button"
                data-testid={`ask-revisit-preset-${p.id}`}
                aria-pressed={active}
                onClick={() => setRevisitAt((cur) => (cur === p.date ? '' : p.date))}
                className={`px-2 py-0.5 rounded-[var(--r-btn)] border text-xs transition-colors ${
                  active
                    ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                    : 'border-[var(--border-subtle)] bg-[var(--bg-surface)] text-[var(--ink-secondary)] hover:border-[var(--border-strong)]'
                }`}
              >
                {p.label}
              </button>
            )
          })}
          <input
            type="date"
            value={revisitAt}
            onChange={(e) => setRevisitAt(e.target.value)}
            aria-label="自定义回看日期"
            data-testid="ask-revisit-date"
            className="ut-ask-date-input ut-num"
          />
        </div>
      </div>

      {/* Question input + Preview + Submit */}
      <div className="flex gap-2 flex-wrap">
        <input
          type="text"
          value={askQuestion}
          onChange={(e) => setAskQuestion(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) void submitAsk()
          }}
          data-testid="ask-question-input"
          placeholder="写下你当下想对照看清楚的一个具体问题…"
          className="flex-1 min-w-[220px] px-3 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs focus:outline-none focus:border-[var(--accent)]"
        />
        <button
          type="button"
          disabled={previewBusy || birthBlocked}
          onClick={() => void handlePreview()}
          data-testid="ask-preview-btn"
          className="px-3 py-1.5 rounded-[var(--r-btn)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)] hover:border-[var(--accent)] hover:text-[var(--accent)] text-xs font-medium text-[var(--ink-primary)] transition-colors shrink-0 disabled:opacity-50 disabled:cursor-not-allowed"
        >
          {previewBusy ? '排盘中…' : '先看排盘预览'}
        </button>
        <button
          type="button"
          disabled={Boolean(askBusy) || birthBlocked || !currentLens.id || !askQuestion.trim()}
          onClick={() => void submitAsk()}
          data-testid="ask-submit-btn"
          className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium shrink-0"
        >
          {askBusy ? '起盘中…' : '冻结并起盘'}
        </button>
      </div>

      {/* Graceful 渎则不告 changed_because inline field */}
      {showChangedBecause ? (
        <div className="ut-duze-box" data-testid="ask-changed-because-box">
          <div className="text-xs font-medium text-[var(--status-warn)]">
            初筮告，再三渎：这件事或该时段已有冻结记录
          </div>
          <p className="m-0 text-xs text-[var(--ink-secondary)] leading-relaxed">
            {duzeHint || '如客观情况确实发生了新变化，请写明变化之处后再重新发起，原有冻结记录会继续保留。'}
          </p>
          <input
            type="text"
            value={changedBecause}
            onChange={(e) => setChangedBecause(e.target.value)}
            data-testid="ask-changed-because-input"
            placeholder="例如：对方调整了合作边界 / 关键节点日期已变更…"
            className="w-full px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)]"
          />
        </div>
      ) : (
        <div className="flex items-center justify-end">
          <button
            type="button"
            onClick={() => setShowChangedBecause(true)}
            className="text-[11.5px] text-[var(--ink-tertiary)] hover:text-[var(--ink-secondary)]"
          >
            同一件事发生实质变化？补充变化说明再看
          </button>
        </div>
      )}

      {/* Instant Chart Preview */}
      {previewError ? (
        <div className="text-xs text-[var(--status-danger)]" data-testid="ask-preview-error">
          排盘预览暂未完成：{previewError}
        </div>
      ) : null}

      {previewChart ? (
        <div className="ut-ask-preview-wrap" data-testid="ask-preview-area">
          <div className="flex items-center justify-between gap-2">
            <span className="text-xs font-medium text-[var(--ink-secondary)]">
              即时排盘预览（尚未写入账本，点「冻结并起盘」后封存）
            </span>
            <button
              type="button"
              onClick={() => setPreviewChart(null)}
              className="text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)]"
            >
              收起预览
            </button>
          </div>
          <LensChartCard
            chart={previewChart}
            compact
            interpretationMode={modeStatus.mode}
            animateCast={currentLens.id === 'liuyao'}
          />
        </div>
      ) : null}

      <RefusalBanner op={askRefusal} />
    </section>
  )
}
