import { useCallback, useEffect, useState } from 'react'
import type { BaziChartData, ZiweiChartData } from '../../../../../protocol/api/entities.ts'
import type { Lens } from '../../../../../protocol/api/ledgers.ts'
import { fetchMirror, previewLens } from '../../../../shared/src/w5/fetch.ts'
import { BaziChartCard, ZiweiChartCard } from '../../components/lens/index.ts'
import { conn, useConn } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { usePersistedBool, type SettingsPane } from '../../lib/workbench.ts'
import '../../styles/lens-reflect.css'
import { inferBirthReady, isBirthUnavailableText, summarizeChartData } from './lens-reflect-helpers.ts'

export type NatalLensKind = 'bazi' | 'ziwei'
export type NatalMethodKind = 'natal' | 'month'
export type NatalChartKey = `${NatalLensKind}:${NatalMethodKind}`
export type NatalChartCache = Partial<Record<NatalChartKey, BaziChartData | ZiweiChartData>>

export type NatalChartsPanelProps = {
  lenses?: readonly Lens[]
  onOpenSettings: (pane: SettingsPane) => void
  onBirthReadyChange?: (ready: boolean) => void
  /** Optional initial state for SSR/unit verification or preloaded caches. */
  initialBirthReady?: boolean | null
  initialCharts?: NatalChartCache
  initialLens?: NatalLensKind
  initialMethod?: NatalMethodKind
  defaultExpanded?: boolean
}

export function NatalChartsPanel({
  lenses = [],
  onOpenSettings,
  onBirthReadyChange,
  initialBirthReady = null,
  initialCharts,
  initialLens = 'bazi',
  initialMethod = 'natal',
  defaultExpanded = true,
}: NatalChartsPanelProps) {
  const connState = useConn()
  const [expanded, setExpanded] = usePersistedBool('ut.reflect.natalOpen.v1', defaultExpanded)
  const [activeLens, setActiveLens] = useState<NatalLensKind>(initialLens)
  const [activeMethod, setActiveMethod] = useState<NatalMethodKind>(initialMethod)
  const [birthReady, setBirthReady] = useState<boolean | null>(initialBirthReady)
  const [charts, setCharts] = useState<NatalChartCache>(() => initialCharts ?? {})
  const [loadingKey, setLoadingKey] = useState<NatalChartKey | null>(null)
  const [errorMsg, setErrorMsg] = useState<string | null>(null)
  const [mirrorAttempted, setMirrorAttempted] = useState<boolean>(initialBirthReady !== null)

  const currentKey: NatalChartKey = `${activeLens}:${activeMethod}`
  const activeChart = charts[currentKey] ?? null

  const updateBirthReady = useCallback(
    (next: boolean) => {
      setBirthReady(next)
      onBirthReadyChange?.(next)
    },
    [onBirthReadyChange],
  )

  const loadPreviewFor = useCallback(
    async (lens: NatalLensKind, method: NatalMethodKind) => {
      const key: NatalChartKey = `${lens}:${method}`
      setLoadingKey(key)
      setErrorMsg(null)
      const res = await previewLens(conn, { lens, method })
      setLoadingKey((cur) => (cur === key ? null : cur))
      if (res.ok) {
        const data = res.data.chart_data
        if (data.kind === 'bazi' || data.kind === 'ziwei') {
          setCharts((prev) => ({ ...prev, [key]: data }))
          updateBirthReady(true)
        }
        return
      }
      if (isBirthUnavailableText(res.error)) {
        updateBirthReady(false)
        return
      }
      setErrorMsg(res.error)
    },
    [updateBirthReady],
  )

  // Initial load via fetchMirror (gives both birth_ready and natal Bazi/Ziwei in one round-trip).
  useEffect(() => {
    if (connState.s !== 'live' || mirrorAttempted) return
    let active = true
    setMirrorAttempted(true)
    setLoadingKey(`${activeLens}:${activeMethod}`)
    void fetchMirror(conn).then(async (res) => {
      if (!active) return
      if (res.ok) {
        const nextCache: NatalChartCache = {}
        if (res.data.bazi) nextCache['bazi:natal'] = res.data.bazi
        if (res.data.ziwei) nextCache['ziwei:natal'] = res.data.ziwei
        if (Object.keys(nextCache).length > 0) {
          setCharts((prev) => ({ ...nextCache, ...prev }))
        }
        updateBirthReady(res.data.birth_ready)
        setLoadingKey(null)
        return
      }
      // Fallback to direct previewLens when mirror route is unavailable.
      if (active) {
        await loadPreviewFor(activeLens, activeMethod)
      }
    })
    return () => {
      active = false
    }
  }, [connState.s, mirrorAttempted, activeLens, activeMethod, updateBirthReady, loadPreviewFor])

  // Lazy-fetch switched tab (e.g. 流月 or missing natal lens) when expanded and birth is ready.
  useEffect(() => {
    if (connState.s !== 'live' || !expanded || birthReady !== true) return
    if (charts[currentKey] || loadingKey === currentKey) return
    void loadPreviewFor(activeLens, activeMethod)
  }, [connState.s, expanded, birthReady, charts, currentKey, loadingKey, activeLens, activeMethod, loadPreviewFor])

  // If lenses list explicitly tells us birth info is missing before mirror resolves, respect it quietly.
  const effectiveBirthReady =
    birthReady !== null ? birthReady : lenses.length > 0 ? inferBirthReady(null, lenses) : null

  if (effectiveBirthReady === false) {
    return (
      <section
        className="ut-natal-empty"
        data-testid="natal-charts-empty"
        aria-label="我的命盘"
      >
        <div className="ut-natal-empty-text">
          <Icon name="sparkle" size={14} className="text-[var(--accent)] shrink-0" />
          <span>填写出生信息后，这里会常驻你的八字与紫微命盘</span>
        </div>
        <button
          type="button"
          data-testid="natal-setup-profile-btn"
          onClick={() => onOpenSettings('profile')}
          className="px-2.5 py-1 rounded-[var(--r-btn)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)] hover:border-[var(--accent)] hover:text-[var(--accent)] text-xs font-medium text-[var(--ink-primary)] transition-colors shrink-0"
        >
          去填写出生信息 →
        </button>
      </section>
    )
  }

  const collapsedSummary =
    summarizeChartData(activeChart) ??
    summarizeChartData(charts['bazi:natal']) ??
    summarizeChartData(charts['ziwei:natal'])

  return (
    <section
      className="ut-natal-panel"
      data-testid="natal-charts-panel"
      data-expanded={expanded ? 'true' : 'false'}
      aria-label="我的命盘（八字 · 紫微）"
    >
      <header className="ut-natal-header" data-expanded={expanded ? 'true' : 'false'}>
        <div className="ut-natal-title-group">
          <span className="ut-natal-title">我的命盘（八字 · 紫微）</span>
          {!expanded && collapsedSummary ? (
            <span className="ut-natal-summary-chip" data-testid="natal-collapsed-summary">
              {activeLens === 'bazi' ? '八字' : '紫微'} · {activeMethod === 'natal' ? '本命' : '流月'} · {collapsedSummary}
            </span>
          ) : null}
        </div>

        <div className="ut-natal-controls">
          {expanded ? (
            <>
              <div className="ut-seg-group" role="tablist" aria-label="命盘视角切换">
                <button
                  type="button"
                  role="tab"
                  aria-selected={activeLens === 'bazi'}
                  data-active={activeLens === 'bazi' ? 'true' : 'false'}
                  data-testid="natal-lens-bazi"
                  onClick={() => setActiveLens('bazi')}
                  className="ut-seg-btn"
                >
                  八字四柱
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={activeLens === 'ziwei'}
                  data-active={activeLens === 'ziwei' ? 'true' : 'false'}
                  data-testid="natal-lens-ziwei"
                  onClick={() => setActiveLens('ziwei')}
                  className="ut-seg-btn"
                >
                  紫微十二宫
                </button>
              </div>

              <div className="ut-seg-group" role="tablist" aria-label="命盘时段切换">
                <button
                  type="button"
                  role="tab"
                  aria-selected={activeMethod === 'natal'}
                  data-active={activeMethod === 'natal' ? 'true' : 'false'}
                  data-testid="natal-method-natal"
                  onClick={() => setActiveMethod('natal')}
                  className="ut-seg-btn"
                >
                  本命
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={activeMethod === 'month'}
                  data-active={activeMethod === 'month' ? 'true' : 'false'}
                  data-testid="natal-method-month"
                  onClick={() => setActiveMethod('month')}
                  className="ut-seg-btn"
                >
                  流月
                </button>
              </div>
            </>
          ) : null}

          <button
            type="button"
            aria-expanded={expanded}
            data-testid="natal-collapse-toggle"
            onClick={() => setExpanded((v) => !v)}
            className="ut-natal-collapse-btn"
          >
            <span>{expanded ? '收起' : '展开命盘'}</span>
            <Icon name={expanded ? 'chevronDown' : 'chevron'} size={13} />
          </button>
        </div>
      </header>

      {expanded ? (
        <div className="ut-natal-body" data-testid="natal-charts-body">
          {activeChart ? (
            activeChart.kind === 'bazi' ? (
              <BaziChartCard chart={activeChart} />
            ) : (
              <ZiweiChartCard chart={activeChart} />
            )
          ) : loadingKey === currentKey ? (
            <div className="ut-natal-status-note" data-testid="natal-charts-loading">
              正在推演{activeLens === 'bazi' ? '八字四柱' : '紫微十二宫'}（{activeMethod === 'natal' ? '本命' : '流月'}）…
            </div>
          ) : errorMsg ? (
            <div className="ut-natal-status-note flex items-center justify-center gap-3 flex-wrap">
              <span>{errorMsg}</span>
              <button
                type="button"
                onClick={() => void loadPreviewFor(activeLens, activeMethod)}
                className="text-[var(--accent)] hover:underline font-medium"
              >
                重试
              </button>
              <button
                type="button"
                onClick={() => onOpenSettings('profile')}
                className="text-[var(--ink-secondary)] hover:underline"
              >
                检查出生信息
              </button>
            </div>
          ) : (
            <div className="ut-natal-status-note">
              等待主节点连接后自动加载常驻命盘
            </div>
          )}
        </div>
      ) : null}
    </section>
  )
}
