import { useMemo, useState } from 'react'
import type { ZiweiChartData } from '../../../../../protocol/api/entities.ts'
import { Icon } from '../../lib/icons.tsx'
import '../../styles/lens-charts.css'
import {
  computeSanfang,
  formatFrozenSeal,
  formatGenderLabel,
  formatInterpretationLabel,
  getSanfangRelation,
  mapPalacesToGrid,
  sihuaShortChar,
  sihuaSlug,
  ziweiModeLabel,
  type ZiweiPalace,
} from './helpers.ts'

export type ZiweiChartCardProps = {
  chart: ZiweiChartData
  compact?: boolean
  frozenHash?: string | null
  interpretationMode?: string | null
  className?: string
}

function SihuaTag({ value }: { value?: string }) {
  const slug = sihuaSlug(value)
  if (!slug) return null
  return <span className={`ut-sihua ut-sihua-${slug}`}>{sihuaShortChar(value)}</span>
}

function formatAllStarsTitle(palace: ZiweiPalace): string {
  const major = palace.majorStars
    .map((s) => `${s.name}${s.brightness ?? ''}${s.sihua ? `[${sihuaShortChar(s.sihua)}]` : ''}`)
    .join('、')
  const aux = palace.auxStars
    .map((s) => `${s.name}${s.sihua ? `[${sihuaShortChar(s.sihua)}]` : ''}`)
    .join('、')
  return [
    `${palace.name}（${palace.stem}${palace.branch}）`,
    major ? `主星：${major}` : '主星：无（借对宫）',
    aux ? `辅煞：${aux}` : '',
  ]
    .filter(Boolean)
    .join(' · ')
}

/**
 * Authentic Chinese 4×4 十二宫方盘 (12-Palace Square Grid) for Ziwei Doushu / Zhanbu:
 * traditional clockwise outer ring (巳午未申 / 辰酉 / 卯戌 / 寅丑子亥), center 2×2 info plate,
 * interactive click/hover 三方四正 highlighting, and graceful compact/narrow responsive layout.
 */
export function ZiweiChartCard({
  chart,
  compact = false,
  frozenHash,
  interpretationMode,
  className = '',
}: ZiweiChartCardProps) {
  const [selectedBranch, setSelectedBranch] = useState<string | null>(null)
  const [hoveredBranch, setHoveredBranch] = useState<string | null>(null)
  const [listView, setListView] = useState(false)

  const activeBranch = selectedBranch ?? hoveredBranch
  const mappedSlots = useMemo(() => mapPalacesToGrid(chart.palaces), [chart.palaces])

  const activePalace = useMemo(
    () => (activeBranch ? chart.palaces.find((p) => p.branch === activeBranch) ?? null : null),
    [activeBranch, chart.palaces],
  )
  const activeSanfang = useMemo(
    () => (activeBranch ? computeSanfang(activeBranch, activePalace) : []),
    [activeBranch, activePalace],
  )

  const modeTitle = ziweiModeLabel(chart.mode)
  const modeLabel = formatInterpretationLabel(interpretationMode)
  const sealLabel = formatFrozenSeal(frozenHash)
  const genderLabel = formatGenderLabel(chart.gender)

  const renderCenterPlate = () => (
    <div className="ut-ziwei-center" data-testid="ziwei-center-plate">
      <div className="flex flex-col gap-1.5">
        <div className="flex items-center justify-between gap-1.5 flex-wrap">
          <div className="flex items-center gap-1.5 flex-wrap">
            <span className="ut-lens-pill ut-lens-pill-accent">{modeTitle}</span>
            <span className="ut-lens-pill">{chart.bureau}</span>
            {genderLabel ? <span className="text-[11px] text-[var(--ink-tertiary)]">{genderLabel}</span> : null}
          </div>
        </div>

        <div className="text-[11.5px] text-[var(--ink-secondary)] leading-relaxed ut-num flex flex-col gap-0.5">
          <div className="text-[var(--ink-primary)] font-medium">{chart.lunarLabel}</div>
          <div>
            {chart.trueSolarTime ? `真太阳时 ${chart.trueSolarTime}` : `公历 ${chart.solarDate}`}
            {chart.place ? ` · ${chart.place}` : ''}
          </div>
          <div>
            命主 <strong className="font-medium text-[var(--ink-primary)]">{chart.mingMaster}</strong>
            {' · '}身主 <strong className="font-medium text-[var(--ink-primary)]">{chart.shenMaster}</strong>
          </div>
          {chart.focus && (chart.focus.liunianBranch || chart.focus.liuyueBranch) ? (
            <div className="text-[11px] text-[var(--ink-tertiary)]">
              {chart.focus.year ? `${chart.focus.year}年` : ''}
              {chart.focus.liunianBranch ? ` 流年${chart.focus.liunianBranch}` : ''}
              {chart.focus.month ? ` · ${chart.focus.month}月` : ''}
              {chart.focus.liuyueBranch ? ` 流月${chart.focus.liuyueBranch}` : ''}
            </div>
          ) : null}
        </div>
      </div>

      {/* Year-Stem Four Transformations (年干四化) */}
      <div className="flex flex-col gap-1">
        <span className="ut-lens-section-label">{chart.yearStem}干四化</span>
        <div className="ut-ziwei-sihua-grid" data-testid="ziwei-sihua">
          <span className="ut-ziwei-sihua-item">
            <SihuaTag value="禄" />
            <span>{chart.sihua.lu}</span>
          </span>
          <span className="ut-ziwei-sihua-item">
            <SihuaTag value="权" />
            <span>{chart.sihua.quan}</span>
          </span>
          <span className="ut-ziwei-sihua-item">
            <SihuaTag value="科" />
            <span>{chart.sihua.ke}</span>
          </span>
          <span className="ut-ziwei-sihua-item">
            <SihuaTag value="忌" />
            <span>{chart.sihua.ji}</span>
          </span>
        </div>
      </div>

      {/* Interactive 三方四正 status line */}
      <div className="ut-ziwei-sanfang-bar" data-testid="ziwei-sanfang-status">
        {activeBranch ? (
          <>
            <span className="truncate">
              三方四正：{activePalace?.name ?? `${activeBranch}宫`}（{activeSanfang.join('·')}）
            </span>
            {selectedBranch ? (
              <button
                type="button"
                onClick={() => setSelectedBranch(null)}
                className="text-[11px] text-[var(--accent)] hover:underline shrink-0"
              >
                清除
              </button>
            ) : null}
          </>
        ) : (
          <span>点选或悬停宫位查看三方四正</span>
        )}
      </div>
    </div>
  )

  const renderPalaceCell = (
    slot: (typeof mappedSlots)[number]['slot'],
    palace: ZiweiPalace | null,
    useGridPos: boolean,
  ) => {
    const branch = slot.branch
    const rel = getSanfangRelation(activeBranch, branch, chart.palaces)
    const isMing = Boolean(palace?.isMing || chart.mingBranch === branch)
    const isShen = Boolean(palace?.isShen || chart.shenBranch === branch)
    const isLiunian = chart.focus?.liunianBranch === branch
    const isLiuyue = chart.focus?.liuyueBranch === branch
    const isPinned = selectedBranch === branch

    const auxLimit = compact ? 2 : 6
    const visibleAux = palace ? palace.auxStars.slice(0, auxLimit) : []
    const hiddenAuxCount = palace ? Math.max(0, palace.auxStars.length - visibleAux.length) : 0

    return (
      <button
        key={branch}
        type="button"
        style={useGridPos ? { gridRow: slot.row, gridColumn: slot.col } : undefined}
        className="ut-ziwei-cell"
        data-testid={`ziwei-palace-${branch}`}
        data-branch={branch}
        data-sanfang={rel ?? undefined}
        aria-pressed={isPinned}
        title={palace ? formatAllStarsTitle(palace) : `${branch}宫`}
        onClick={() => setSelectedBranch((cur) => (cur === branch ? null : branch))}
        onMouseEnter={() => setHoveredBranch(branch)}
        onMouseLeave={() => setHoveredBranch((cur) => (cur === branch ? null : cur))}
        onFocus={() => setHoveredBranch(branch)}
        onBlur={() => setHoveredBranch((cur) => (cur === branch ? null : cur))}
      >
        <div className="flex flex-col gap-1 min-w-0 w-full">
          {/* Major Stars */}
          <div className="ut-ziwei-stars-major">
            {palace && palace.majorStars.length > 0 ? (
              palace.majorStars.map((star, idx) => (
                <span key={`${branch}-maj-${idx}-${star.name}`} className="ut-ziwei-star-major">
                  <span>{star.name}</span>
                  {star.brightness ? <span className="ut-ziwei-star-bright">{star.brightness}</span> : null}
                  {star.sihua ? <SihuaTag value={star.sihua} /> : null}
                </span>
              ))
            ) : (
              <span className="text-[10.5px] text-[var(--ink-tertiary)]">空宫</span>
            )}
          </div>

          {/* Auxiliary Stars */}
          {visibleAux.length > 0 ? (
            <div className="ut-ziwei-stars-aux">
              {visibleAux.map((star, idx) => (
                <span
                  key={`${branch}-aux-${idx}-${star.name}`}
                  className="ut-ziwei-star-aux"
                  data-kind={star.kind}
                >
                  <span>{star.name}</span>
                  {star.sihua ? <SihuaTag value={star.sihua} /> : null}
                </span>
              ))}
              {hiddenAuxCount > 0 ? (
                <span className="text-[10px] text-[var(--ink-tertiary)]">+{hiddenAuxCount}</span>
              ) : null}
            </div>
          ) : null}
        </div>

        {/* Footer: Stem+Branch, DaXian, Palace Name & 命/身 badges */}
        <div className="ut-ziwei-cell-foot">
          <div className="ut-ziwei-branch-meta">
            <span className="ut-ziwei-gz">
              {palace?.stem ?? ''}
              {branch}
            </span>
            {palace?.daxian ? <span className="ut-ziwei-daxian">{palace.daxian}</span> : null}
          </div>
          <div className="ut-ziwei-palace-tag">
            {isLiunian ? <span className="ut-ziwei-badge ut-ziwei-badge-focus">年</span> : null}
            {isLiuyue ? <span className="ut-ziwei-badge ut-ziwei-badge-focus">月</span> : null}
            {isMing ? <span className="ut-ziwei-badge ut-ziwei-badge-ming">命</span> : null}
            {isShen ? <span className="ut-ziwei-badge ut-ziwei-badge-shen">身</span> : null}
            <span className="ut-ziwei-palace-name">{palace?.name ?? `${branch}宫`}</span>
          </div>
        </div>
      </button>
    )
  }

  return (
    <section
      className={`ut-lens-card ${className}`.trim()}
      data-testid="ziwei-chart-card"
      data-compact={compact ? 'true' : 'false'}
      aria-label={`紫微斗数${modeTitle}`}
    >
      {/* Top quiet bar */}
      <header className="ut-lens-header">
        <div className="ut-lens-title-row">
          <h3 className="ut-lens-title">紫微十二宫</h3>
          <span className="ut-lens-pill">{modeTitle}</span>
        </div>
        <div className="ut-lens-badges">
          {compact ? (
            <button
              type="button"
              onClick={() => setListView((v) => !v)}
              className="ut-lens-pill hover:border-[var(--border-strong)]"
              data-testid="ziwei-layout-toggle"
            >
              {listView ? '切回方盘' : '紧凑列表'}
            </button>
          ) : null}
          {modeLabel ? (
            <span className="ut-lens-pill ut-lens-pill-accent" data-testid="ziwei-mode-pill">
              {modeLabel}
            </span>
          ) : null}
          {sealLabel ? (
            <span className="ut-lens-seal" data-testid="ziwei-frozen-seal">
              <Icon name="shield" size={11} />
              <span>{sealLabel}</span>
            </span>
          ) : null}
        </div>
      </header>

      {/* Square 4×4 Grid (default) OR explicit compact 2-col list */}
      {listView ? (
        <div className="ut-ziwei-list" data-testid="ziwei-palace-list">
          {renderCenterPlate()}
          <div className="ut-ziwei-list-grid" data-has-active={activeBranch ? 'true' : 'false'}>
            {mappedSlots.map(({ slot, palace }) => renderPalaceCell(slot, palace, false))}
          </div>
        </div>
      ) : (
        <div
          className="ut-ziwei-grid"
          data-testid="ziwei-palace-grid"
          data-has-active={activeBranch ? 'true' : 'false'}
        >
          {mappedSlots.map(({ slot, palace }) => renderPalaceCell(slot, palace, true))}
          {renderCenterPlate()}
        </div>
      )}

      {/* Full palace detail strip when pinned (especially helpful in compact mode where aux stars truncate) */}
      {selectedBranch && activePalace ? (
        <div className="ut-ziwei-detail-strip" data-testid="ziwei-palace-detail">
          <div className="flex items-center justify-between gap-2 flex-wrap">
            <span className="font-semibold text-[var(--ink-primary)]">
              {activePalace.name}（{activePalace.stem}
              {activePalace.branch}）
              {activePalace.daxian ? ` · 大限 ${activePalace.daxian}` : ''}
            </span>
            <span className="text-[11px] text-[var(--ink-tertiary)]">
              三方四正：{activeSanfang.join(' / ')}
            </span>
          </div>
          <div className="text-[var(--ink-secondary)]">
            主星：
            {activePalace.majorStars.length > 0
              ? activePalace.majorStars
                  .map((s) => `${s.name}${s.brightness ? `(${s.brightness})` : ''}${s.sihua ? `·化${sihuaShortChar(s.sihua)}` : ''}`)
                  .join('、')
              : '空宫（借对宫星曜参看）'}
          </div>
          {activePalace.auxStars.length > 0 ? (
            <div className="text-[var(--ink-secondary)]">
              辅煞：
              {activePalace.auxStars
                .map((s) => `${s.name}${s.sihua ? `·化${sihuaShortChar(s.sihua)}` : ''}`)
                .join('、')}
            </div>
          ) : null}
        </div>
      ) : null}
    </section>
  )
}
