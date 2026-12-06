import { useCallback, useEffect, useRef, useState } from 'react'
import type { BaziChartData, ZiweiChartData } from '../../../../../protocol/api/entities.ts'
import type { Lens } from '../../../../../protocol/api/ledgers.ts'
import { fetchMirror, previewLens } from '../../../../shared/src/w5/fetch.ts'
import { BaziChartCard, ZiweiChartCard } from '../../components/lens/index.ts'
import { conn, useConn } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { usePersistedBool, type SettingsPane } from '../../lib/workbench.ts'
import '../../styles/lens-reflect.css'
import {
  clearNatalFailedKey,
  inferBirthReady,
  isBirthUnavailableText,
  shouldAutoFetchNatalChart,
  summarizeChartData,
  type NatalFailedKeyMap,
  type NatalPreviewKey,
  type NatalPreviewLens,
  type NatalPreviewMethod,
} from './lens-reflect-helpers.ts'

export type NatalLensKind = NatalPreviewLens
export type NatalMethodKind = NatalPreviewMethod
export type NatalChartKey = NatalPreviewKey
export type NatalChartCache = Partial<Record<NatalChartKey, BaziChartData | ZiweiChartData>>

export type NatalChartsPanelProps = {
  lenses?: readonly Lens[]
  onOpenSettings: (pane: SettingsPane) => void
  onBirthReadyChange?: (ready: boolean) => void
  /** Optional initial state for SSR/unit verification or preloaded caches. */
  initialBirthReady?: boolean | null
  initialCharts?: NatalChartCache
  initialFailedKeys?: NatalFailedKeyMap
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
  initialFailedKeys,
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
  const [failedKeys, setFailedKeys] = useState<NatalFailedKeyMap>(() => initialFailedKeys ?? {})
  const [mirrorAttempted, setMirrorAttempted] = useState<boolean>(initialBirthReady !== null)

  const currentKey: NatalChartKey = `${activeLens}:${activeMethod}`
  const activeChart = charts[currentKey] ?? null
  const activeError = failedKeys[currentKey] ?? null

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
      setFailedKeys((prev) => clearNatalFailedKey(prev, key))
      setLoadingKey(key)
      try {
        const res = await previewLens(conn, { lens, method })
        if (res.ok) {
          const data = res.data.chart_data
          if (data.kind === 'bazi' || data.kind === 'ziwei') {
            setCharts((prev) => ({ ...prev, [key]: data }))
            updateBirthReady(true)
            return
          }
          setFailedKeys((prev) => ({ ...prev, [key]: '暂不支持展示该排盘类型' }))
          return
        }
        if (isBirthUnavailableText(res.error)) {
          updateBirthReady(false)
          return
        }
        setFailedKeys((prev) => ({ ...prev, [key]: res.error || '加载命盘预览失败' }))
      } catch (err) {
        const msg = err instanceof Error && err.message ? err.message : '加载命盘预览失败'
        setFailedKeys((prev) => ({ ...prev, [key]: msg }))
      } finally {
        setLoadingKey((cur) => (cur === key ? null : cur))
      }
    },
    [updateBirthReady],
  )

  // Reset failed preview flags when birth readiness actually changes (e.g. after updating birth info in Settings).
  const prevBirthReadyRef = useRef(birthReady)
  useEffect(() => {
    if (prevBirthReadyRef.current === birthReady) return
    prevBirthReadyRef.current = birthReady
    setFailedKeys({})
  }, [birthReady])

  // If `/api/v1/lenses` flips from birth-unavailable to ready while mounted, reset cache & failed keys so charts load cleanly.
  const lensesBirthReady = lenses.length > 0 ? inferBirthReady(null, lenses) : null
  useEffect(() => {
    if (lensesBirthReady === true && birthReady === false) {
      setFailedKeys({})
      setCharts({})
      setBirthReady(null)
      setMirrorAttempted(false)
    }
  }, [lensesBirthReady, birthReady])

  // Initial load via fetchMirror (gives both birth_ready and natal Bazi/Ziwei in one round-trip).
  useEffect(() => {
    if (connState.s !== 'live' || mirrorAttempted) return
    let active = true
    const key: NatalChartKey = `${activeLens}:${activeMethod}`
    setMirrorAttempted(true)
    setLoadingKey(key)
    void fetchMirror(conn)
      .then(async (res) => {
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
      .catch((err: unknown) => {
        if (!active) return
        const msg = err instanceof Error && err.message ? err.message : '加载命盘预览失败'
        setFailedKeys((prev) => ({ ...prev, [key]: msg }))
        setLoadingKey((cur) => (cur === key ? null : cur))
      })
    return () => {
      active = false
    }
  }, [connState.s, mirrorAttempted, activeLens, activeMethod, updateBirthReady, loadPreviewFor])

  // Lazy-fetch switched tab (e.g. 流月 or missing natal lens) when expanded and birth is ready.
  // Guarded by `shouldAutoFetchNatalChart` so a failed key never triggers an infinite retry loop.
  useEffect(() => {
    if (
      !shouldAutoFetchNatalChart({
        live: connState.s === 'live',
        expanded,
        birthReady,
        key: currentKey,
        charts,
        loadingKey,
        failedKeys,
      })
    ) {
      return
    }
    void loadPreviewFor(activeLens, activeMethod)
  }, [
    connState.s,
    expanded,
    birthReady,
    charts,
    currentKey,
    loadingKey,
    failedKeys,
    activeLens,
    activeMethod,
    loadPreviewFor,
  ])

  // If lenses list explicitly tells us birth info is missing before mirror resolves, respect it quietly.
  const effectiveBirthReady = birthReady !== null ? birthReady : lensesBirthReady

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
          ) : activeError ? (
            <div
              data-testid="natal-charts-error"
              className="ut-natal-status-note flex items-center justify-center gap-3 flex-wrap"
            >
              <span>{activeError}</span>
              <button
                type="button"
                data-testid="natal-retry-btn"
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
