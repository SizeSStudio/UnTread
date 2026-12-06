import { useEffect, useMemo, useRef, useState } from 'react'
import type { CityItem } from '../../../../../protocol/api/ledgers.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { fetchCities, type ReadConn } from '../../../../shared/src/w5/fetch.ts'
import { conn as defaultConn } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import '../../styles/lens-charts.css'
import {
  FALLBACK_CITIES,
  SHICHEN_OPTIONS,
  findShichenByTime,
  formatLongitude,
  formatTimezone,
  mergeCityResults,
  type FallbackCityItem,
  type ShichenOption,
} from './helpers.ts'
import { parseManualLongitude, parseManualTimezone } from './chat-helpers.ts'

export type CitySelection = {
  place: string
  longitude: number
  timezone: number
}

export type ShichenSelection = {
  shichen: string
  label: string
  midpoint: string
  range: string
}

export type ShichenPickerProps = {
  /** Selected shichen id (e.g. "si"). */
  value?: string
  /** Optional 24h HH:MM birth time used to infer highlighted shichen when `value` is unset. */
  time?: string
  /** Override options (defaults to SHICHEN_OPTIONS). */
  options?: readonly ShichenOption[]
  onChange: (next: ShichenSelection) => void
  /** Keep collapsed under "不确定具体分钟？按时辰选" until clicked (default false). */
  collapsible?: boolean
  defaultOpen?: boolean
  disabled?: boolean
  compact?: boolean
  className?: string
}

/**
 * Traditional 12-时辰 quick selector (`子/丑/寅/…`), returning the midpoint `HH:MM` and `shichen` label
 * so users who only remember their birth 时辰 never have to guess exact minutes.
 */
export function ShichenPicker({
  value,
  time,
  options = SHICHEN_OPTIONS,
  onChange,
  collapsible = false,
  defaultOpen = true,
  disabled = false,
  compact = false,
  className = '',
}: ShichenPickerProps) {
  const [open, setOpen] = useState(!collapsible || defaultOpen)
  const inferred = useMemo(() => (value ? null : findShichenByTime(time)), [value, time])
  const activeId = value || inferred?.id || ''

  return (
    <div className={`flex flex-col gap-1.5 ${className}`.trim()} data-testid="shichen-picker">
      {collapsible ? (
        <button
          type="button"
          disabled={disabled}
          aria-expanded={open}
          onClick={() => setOpen((v) => !v)}
          className="inline-flex items-center gap-1.5 text-xs text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] w-fit"
          data-testid="shichen-picker-toggle"
        >
          <Icon name="clock" size={12} />
          <span>不确定具体分钟？按时辰选</span>
          <Icon name={open ? 'chevronDown' : 'chevron'} size={12} />
        </button>
      ) : (
        <div className="inline-flex items-center gap-1.5 text-xs text-[var(--ink-secondary)]">
          <Icon name="clock" size={12} />
          <span>不确定具体分钟？按时辰选（自动填入中点时刻）</span>
        </div>
      )}

      {open ? (
        <div
          className="ut-shichen-grid"
          data-compact={compact ? 'true' : 'false'}
          role="group"
          aria-label="按十二时辰选择出生时间"
        >
          {options.map((opt) => {
            const isActive = activeId === opt.id
            return (
              <button
                key={opt.id}
                type="button"
                disabled={disabled}
                aria-pressed={isActive}
                data-active={isActive ? 'true' : 'false'}
                data-testid={`shichen-opt-${opt.id}`}
                onClick={() =>
                  onChange({
                    shichen: opt.id,
                    label: opt.label,
                    midpoint: opt.midpoint,
                    range: opt.range,
                  })
                }
                className="ut-shichen-btn"
                title={`${opt.label}（${opt.range}，中点 ${opt.midpoint}）`}
              >
                <span className="ut-shichen-label">{opt.label}</span>
                <span className="ut-shichen-range">{opt.range}</span>
              </button>
            )
          })}
        </div>
      ) : null}
    </div>
  )
}

export type CityPickerProps = {
  place?: string
  longitude?: number
  timezone?: number
  onChange: (next: CitySelection) => void
  /** Hub ReadConn for live `/api/v1/lenses/cities` lookup; pass `null` to stay strictly offline/fallback. */
  conn?: ReadConn | null
  placeholder?: string
  /** Optional inline 时辰 quick selector below city picker. */
  showShichen?: boolean
  time?: string
  shichen?: string
  onSelectShichen?: (next: ShichenSelection) => void
  compact?: boolean
  disabled?: boolean
  className?: string
}

/**
 * Searchable Chinese & global city picker backed by `/api/v1/lenses/cities` with instant built-in fallback.
 * Picking a city fills `{ place, longitude, timezone }` automatically; precision users can open manual lon/tz.
 */
export function CityPicker({
  place = '',
  longitude,
  timezone = 8,
  onChange,
  conn,
  placeholder = '搜索出生城市（如：杭州 / hangzhou / 成都 / 上海）',
  showShichen = false,
  time,
  shichen,
  onSelectShichen,
  compact = false,
  disabled = false,
  className = '',
}: CityPickerProps) {
  const activeConn: ReadConn | null = conn === undefined ? defaultConn : conn

  const [query, setQuery] = useState(place)
  const [dropdownOpen, setDropdownOpen] = useState(false)
  const [highlightedIdx, setHighlightedIdx] = useState(0)
  const [remoteCities, setRemoteCities] = useState<CityItem[]>([])
  const [remoteShichen, setRemoteShichen] = useState<readonly ShichenOption[] | null>(null)
  const [loading, setLoading] = useState(false)
  const [advancedOpen, setAdvancedOpen] = useState(false)
  const [manualLon, setManualLon] = useState(() => (typeof longitude === 'number' && Number.isFinite(longitude) ? String(longitude) : ''))
  const [manualTz, setManualTz] = useState(() => (Number.isFinite(timezone) ? String(timezone) : '8'))

  const containerRef = useRef<HTMLDivElement | null>(null)
  const reqSeqRef = useRef(0)

  // Keep local inputs synchronized when controlled props change externally (e.g. form reload / rollback).
  useEffect(() => {
    setQuery(place)
  }, [place])

  useEffect(() => {
    setManualLon(typeof longitude === 'number' && Number.isFinite(longitude) ? String(longitude) : '')
  }, [longitude])

  useEffect(() => {
    setManualTz(Number.isFinite(timezone) ? String(timezone) : '8')
  }, [timezone])

  // Close suggestions on outside pointer down.
  useEffect(() => {
    if (!dropdownOpen) return
    const onPointerDown = (e: PointerEvent) => {
      if (containerRef.current && !containerRef.current.contains(e.target as Node)) {
        setDropdownOpen(false)
      }
    }
    document.addEventListener('pointerdown', onPointerDown)
    return () => document.removeEventListener('pointerdown', onPointerDown)
  }, [dropdownOpen])

  // Debounced live hub lookup via fetchCities(conn, q); instant fallback list keeps UX zero-latency.
  useEffect(() => {
    if (!dropdownOpen || !activeConn || !activeConn.live) {
      setLoading(false)
      return
    }
    const seq = ++reqSeqRef.current
    const trimmed = query.trim()
    const timer = setTimeout(() => {
      setLoading(true)
      void fetchCities(activeConn, trimmed ? { q: trimmed, limit: 15 } : { limit: 15 }).then((res) => {
        if (seq !== reqSeqRef.current) return
        setLoading(false)
        if (res.ok) {
          setRemoteCities(res.data.cities)
          if (res.data.shichen.length === 12) {
            setRemoteShichen(
              res.data.shichen.map((s, idx) => ({
                id: s.id,
                label: s.label,
                branch: SHICHEN_OPTIONS[idx]?.branch ?? '子',
                range: s.range,
                midpoint: s.midpoint,
              })),
            )
          }
        }
      })
    }, 150)
    return () => clearTimeout(timer)
  }, [dropdownOpen, query, activeConn])

  const suggestions = useMemo<FallbackCityItem[]>(
    () => mergeCityResults(remoteCities, FALLBACK_CITIES, query, 12),
    [remoteCities, query],
  )

  useEffect(() => {
    setHighlightedIdx(0)
  }, [query, suggestions.length])

  const selectCity = (city: FallbackCityItem) => {
    const nextTz = city.tz ?? 8
    setQuery(city.name)
    setManualLon(String(city.lon))
    setManualTz(String(nextTz))
    setDropdownOpen(false)
    onChange({ place: city.name, longitude: city.lon, timezone: nextTz })
  }

  const commitManualLon = (raw: string) => {
    setManualLon(raw)
    const parsed = parseManualLongitude(raw)
    if (parsed !== null) {
      const tzVal = parseManualTimezone(manualTz, timezone)
      onChange({
        place: query.trim() || place || '自定义坐标',
        longitude: parsed,
        timezone: tzVal,
      })
    }
  }

  const commitManualTz = (raw: string) => {
    setManualTz(raw)
    const trimmed = raw.trim()
    if (!trimmed) return
    const parsed = Number(trimmed)
    if (Number.isInteger(parsed) && parsed >= -12 && parsed <= 14) {
      const lonVal = parseManualLongitude(manualLon)
      if (lonVal !== null) {
        onChange({
          place: query.trim() || place || '自定义坐标',
          longitude: lonVal,
          timezone: parsed,
        })
      }
    }
  }

  const hasValidLon = typeof longitude === 'number' && Number.isFinite(longitude)

  return (
    <div ref={containerRef} className={`ut-city-picker ${className}`.trim()} data-testid="city-picker">
      <div className="ut-city-input-wrap">
        <span className="ut-city-input-icon" aria-hidden="true">
          <Icon name="search" size={14} />
        </span>
        <input
          type="text"
          value={query}
          disabled={disabled}
          role="combobox"
          aria-expanded={dropdownOpen}
          aria-autocomplete="list"
          aria-label="搜索出生城市"
          data-testid="city-picker-input"
          placeholder={placeholder}
          onFocus={() => setDropdownOpen(true)}
          onChange={(e) => {
            setQuery(e.target.value)
            setDropdownOpen(true)
          }}
          onKeyDown={(e) => {
            if (isComposingKey(e.nativeEvent)) return
            if (e.key === 'ArrowDown') {
              e.preventDefault()
              setDropdownOpen(true)
              setHighlightedIdx((i) => (suggestions.length ? (i + 1) % suggestions.length : 0))
            } else if (e.key === 'ArrowUp') {
              e.preventDefault()
              setDropdownOpen(true)
              setHighlightedIdx((i) => (suggestions.length ? (i - 1 + suggestions.length) % suggestions.length : 0))
            } else if (e.key === 'Enter' && dropdownOpen && suggestions[highlightedIdx]) {
              e.preventDefault()
              selectCity(suggestions[highlightedIdx]!)
            } else if (e.key === 'Escape') {
              setDropdownOpen(false)
            }
          }}
          className="ut-city-input"
        />
        {query && !disabled ? (
          <button
            type="button"
            aria-label="清空搜索"
            onClick={() => {
              setQuery('')
              setRemoteCities([])
              setDropdownOpen(true)
            }}
            className="ut-city-clear-btn"
          >
            <Icon name="close" size={13} />
          </button>
        ) : null}

        {dropdownOpen && !disabled ? (
          <div className="ut-city-dropdown" role="listbox" aria-label="可选城市列表" data-testid="city-picker-dropdown">
            {suggestions.length > 0 ? (
              suggestions.map((city, idx) => (
                <button
                  key={`${city.name}-${city.lon}`}
                  type="button"
                  role="option"
                  aria-selected={city.name === place}
                  data-highlighted={idx === highlightedIdx ? 'true' : 'false'}
                  data-testid={`city-option-${city.name}`}
                  onMouseEnter={() => setHighlightedIdx(idx)}
                  onMouseDown={(e) => {
                    // Prevent input blur before click finishes.
                    e.preventDefault()
                  }}
                  onClick={() => selectCity(city)}
                  className="ut-city-option"
                >
                  <span className="flex items-center gap-1.5 min-w-0">
                    <span className="font-medium truncate">{city.name}</span>
                    {city.province && city.province !== city.name ? (
                      <span className="text-[11px] text-[var(--ink-tertiary)]">{city.province}</span>
                    ) : null}
                  </span>
                  <span className="ut-city-option-meta">
                    {formatLongitude(city.lon)} · {formatTimezone(city.tz ?? 8)}
                  </span>
                </button>
              ))
            ) : (
              <div className="px-2.5 py-2 text-xs text-[var(--ink-tertiary)]">
                {loading ? '正在检索城市…' : '未匹配到内置城市，可展开下方手动输入经度与时区'}
              </div>
            )}
          </div>
        ) : null}
      </div>

      {/* Selected coordinate pill + collapsible advanced manual override */}
      <div className="ut-city-summary-row">
        <div className="flex items-center gap-1.5 text-[var(--ink-secondary)] min-w-0">
          {hasValidLon ? (
            <span className="ut-lens-pill ut-num" data-testid="city-picker-selected">
              <Icon name="globe" size={11} />
              <span>{place || '已设坐标'}</span>
              <span className="text-[var(--ink-tertiary)]">
                {formatLongitude(longitude)} · {formatTimezone(timezone)}
              </span>
            </span>
          ) : (
            <span className="text-[11.5px] text-[var(--ink-tertiary)]">
              选城市即可自动换算真太阳时经度，无需手填坐标
            </span>
          )}
        </div>

        <button
          type="button"
          disabled={disabled}
          aria-expanded={advancedOpen}
          onClick={() => setAdvancedOpen((v) => !v)}
          className="inline-flex items-center gap-1 text-[11.5px] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] shrink-0"
          data-testid="city-picker-advanced-toggle"
        >
          <Icon name="sliders" size={11} />
          <span>高级：手动经度 / 时区</span>
          <Icon name={advancedOpen ? 'chevronDown' : 'chevron'} size={11} />
        </button>
      </div>

      {advancedOpen ? (
        <div className="ut-city-advanced-panel" data-testid="city-picker-advanced-panel">
          <label className="flex flex-col gap-1 text-[11.5px] text-[var(--ink-secondary)]">
            <span>出生地经度（东经为正，-180 ~ 180）</span>
            <input
              type="number"
              step="0.001"
              min={-180}
              max={180}
              disabled={disabled}
              value={manualLon}
              onChange={(e) => commitManualLon(e.target.value)}
              placeholder="例如 120.155"
              data-testid="city-picker-lon-input"
              className="px-2.5 py-1.5 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs font-mono ut-num text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)]"
            />
          </label>
          <label className="flex flex-col gap-1 text-[11.5px] text-[var(--ink-secondary)]">
            <span>时区偏移（UTC，东八区填 8）</span>
            <input
              type="number"
              step="1"
              min={-12}
              max={14}
              disabled={disabled}
              value={manualTz}
              onChange={(e) => commitManualTz(e.target.value)}
              placeholder="8"
              data-testid="city-picker-tz-input"
              className="px-2.5 py-1.5 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs font-mono ut-num text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)]"
            />
          </label>
        </div>
      ) : null}

      {showShichen && onSelectShichen ? (
        <div className="pt-1 border-t border-[var(--border-subtle)]">
          <ShichenPicker
            value={shichen}
            time={time}
            options={remoteShichen ?? SHICHEN_OPTIONS}
            onChange={onSelectShichen}
            collapsible
            defaultOpen={false}
            disabled={disabled}
            compact={compact}
          />
        </div>
      ) : null}
    </div>
  )
}
