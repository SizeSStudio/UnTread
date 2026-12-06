import { useState } from 'react'
import type { BaziChartData } from '../../../../../protocol/api/entities.ts'
import { Icon } from '../../lib/icons.tsx'
import '../../styles/lens-charts.css'
import {
  elementSlug,
  formatCalendarLabel,
  formatFrozenSeal,
  formatGenderLabel,
  formatInterpretationLabel,
  formatVoidLabel,
  normalizeElementBars,
} from './helpers.ts'

export type BaziChartCardProps = {
  chart: BaziChartData
  compact?: boolean
  frozenHash?: string | null
  interpretationMode?: string | null
  className?: string
}

/**
 * Calm Porcelain-Slate Four Pillars (四柱八字) card:
 * header + Day Master chips, 4-column Pillars, proportional Five Elements bar,
 * and interactive 10-year DaYun horizontal rail with current LiuNian / LiuYue pills.
 */
export function BaziChartCard({
  chart,
  compact = false,
  frozenHash,
  interpretationMode,
  className = '',
}: BaziChartCardProps) {
  const [selectedDayunIdx, setSelectedDayunIdx] = useState<number | null>(null)

  const dmSlug = elementSlug(chart.dayMaster.element)
  const voidLabel = formatVoidLabel(chart.voidBranches)
  const elementBars = normalizeElementBars(chart.elements)
  const modeLabel = formatInterpretationLabel(interpretationMode)
  const sealLabel = formatFrozenSeal(frozenHash)
  const calLabel = formatCalendarLabel(chart.calendar)
  const genderLabel = formatGenderLabel(chart.gender)

  const selectedCycle =
    selectedDayunIdx !== null && selectedDayunIdx >= 0 && selectedDayunIdx < chart.dayun.length
      ? chart.dayun[selectedDayunIdx]!
      : null

  return (
    <section
      className={`ut-lens-card ${className}`.trim()}
      data-testid="bazi-chart-card"
      data-compact={compact ? 'true' : 'false'}
      aria-label="四柱八字排盘"
    >
      {/* Header: solar / true solar time / lunar / place + optional mode & seal */}
      <header className="ut-lens-header" data-testid="bazi-chart-header">
        <div className="min-w-0 flex-1">
          <div className="ut-lens-title-row">
            <h3 className="ut-lens-title">四柱八字</h3>
            <span className="ut-lens-pill">
              {[calLabel, genderLabel].filter(Boolean).join(' · ')}
            </span>
          </div>
          <div className="ut-lens-meta-line ut-num">
            <span>公历 {chart.solarDate}</span>
            <span>真太阳时 {chart.trueSolarTime}</span>
            <span>农历 {chart.lunarLabel}</span>
            {chart.place ? <span>{chart.place}</span> : null}
          </div>
        </div>
        {(modeLabel || sealLabel) ? (
          <div className="ut-lens-badges">
            {modeLabel ? (
              <span className="ut-lens-pill ut-lens-pill-accent" data-testid="bazi-mode-pill">
                {modeLabel}
              </span>
            ) : null}
            {sealLabel ? (
              <span className="ut-lens-seal" data-testid="bazi-frozen-seal">
                <Icon name="shield" size={11} />
                <span>{sealLabel}</span>
              </span>
            ) : null}
          </div>
        ) : null}
      </header>

      {/* Core Chips: Day Master + Strength + Void */}
      <div className="ut-bazi-chips" data-testid="bazi-core-chips">
        <span className={`ut-el-chip ut-el-${dmSlug}`}>
          <span>日主</span>
          <span>
            {chart.dayMaster.stem}
            {chart.dayMaster.element}
            {chart.dayMaster.polarity ? ` · ${chart.dayMaster.polarity}` : ''}
          </span>
        </span>
        {chart.dayMaster.strength ? (
          <span className="ut-lens-pill">
            <span>身势</span>
            <strong className="font-medium text-[var(--ink-primary)]">{chart.dayMaster.strength}</strong>
          </span>
        ) : null}
        {voidLabel ? (
          <span className="ut-lens-pill">
            <span>空亡</span>
            <strong className="font-medium text-[var(--ink-primary)]">{voidLabel}</strong>
          </span>
        ) : null}
      </div>

      {/* 4-Column Pillars Grid (年柱 / 月柱 / 日柱 / 时柱) */}
      <div className="ut-bazi-pillars" data-testid="bazi-pillars-grid">
        {chart.pillars.map((p) => {
          const stemSlug = elementSlug(p.stemElement)
          const branchSlug = elementSlug(p.branchElement)
          const isDay = p.key === 'day'
          return (
            <div
              key={p.key}
              className="ut-bazi-pillar"
              data-testid={`bazi-pillar-${p.key}`}
              data-anchor={isDay ? 'day' : undefined}
            >
              <div className="ut-bazi-pillar-head">
                <span className="ut-bazi-pillar-label">{p.label}</span>
                <span className="ut-bazi-tengod">{p.tenGod}</span>
              </div>

              <div className="ut-bazi-glyph-box">
                <span className={`ut-bazi-glyph ut-el-${stemSlug}`} title={`天干 ${p.stem}（${p.stemElement}）`}>
                  <span className="ut-bazi-glyph-char">{p.stem}</span>
                  <span className="ut-bazi-glyph-el">{p.stemElement}</span>
                </span>
                <span className={`ut-bazi-glyph ut-el-${branchSlug}`} title={`地支 ${p.branch}（${p.branchElement}）`}>
                  <span className="ut-bazi-glyph-char">{p.branch}</span>
                  <span className="ut-bazi-glyph-el">{p.branchElement}</span>
                </span>
              </div>

              <div className="ut-bazi-hidden" aria-label={`${p.label}藏干`}>
                {p.hiddenStems.length > 0 ? (
                  p.hiddenStems.map((h, idx) => (
                    <div key={`${p.key}-h-${idx}-${h.stem}`} className="ut-bazi-hidden-row">
                      <span className={`ut-bazi-hidden-stem ut-el-${elementSlug(h.element)}`}>{h.stem}</span>
                      <span className="ut-bazi-hidden-god">{h.tenGod}</span>
                    </div>
                  ))
                ) : (
                  <div className="ut-bazi-hidden-row text-[var(--ink-tertiary)]">—</div>
                )}
              </div>

              <div className="ut-bazi-pillar-foot">
                <span>{p.nayin}</span>
                <span className="ut-bazi-lifestage">{p.lifeStage}</span>
              </div>
            </div>
          )
        })}
      </div>

      {/* Five Elements Proportional Bar (木 / 火 / 土 / 金 / 水) + calm 喜用参考 */}
      <div className="ut-bazi-el-section" data-testid="bazi-elements-section">
        <div className="flex items-center justify-between gap-2">
          <span className="ut-lens-section-label">五行分布</span>
          <span className="text-[11px] text-[var(--ink-tertiary)]">木 · 火 · 土 · 金 · 水</span>
        </div>
        <div
          className="ut-bazi-el-bar"
          role="img"
          aria-label={`五行分布：${elementBars.map((b) => `${b.element}${Math.round(b.percent)}%`).join('，')}`}
          data-testid="bazi-elements-bar"
        >
          {elementBars.map((b) =>
            b.percent > 0 ? (
              <div
                key={b.element}
                className={`ut-bazi-el-seg ut-el-${b.slug}`}
                style={{ flexGrow: b.percent, flexBasis: 0 }}
                title={`${b.element}：${b.count}（${Math.round(b.percent)}%）`}
              />
            ) : null,
          )}
        </div>
        <div className="ut-bazi-el-legend">
          {elementBars.map((b) => (
            <span key={b.element} className={`ut-bazi-el-item ut-el-${b.slug}`}>
              <span className="ut-bazi-el-dot" aria-hidden="true" />
              <span className="font-medium text-[var(--ink-primary)]">{b.element}</span>
              <span>{Number.isInteger(b.count) ? b.count : b.count.toFixed(1)}</span>
              <span className="text-[var(--ink-tertiary)]">{Math.round(b.percent)}%</span>
            </span>
          ))}
        </div>
        {chart.dayMaster.favorable.length > 0 ? (
          <div className="ut-bazi-favorable" data-testid="bazi-favorable-note">
            <span className="font-medium text-[var(--ink-primary)]">喜用参考：</span>
            <span>{chart.dayMaster.favorable.join('、')}</span>
            <span className="text-[var(--ink-tertiary)]">（仅作节律参考，不作定论）</span>
          </div>
        ) : null}
      </div>

      {/* Interactive 10-year DaYun Horizontal Rail + Current LiuNian / LiuYue */}
      {(chart.dayun.length > 0 || chart.liunian || chart.liuyue) ? (
        <div className="flex flex-col gap-2" data-testid="bazi-dayun-section">
          <div className="ut-bazi-dayun-head">
            <span className="ut-lens-section-label ut-num">
              大运（{chart.dayunStartAge} 岁起运）
            </span>
            <div className="flex items-center gap-1.5 flex-wrap">
              {chart.liunian ? (
                <span className="ut-lens-pill ut-num" data-testid="bazi-liunian-pill">
                  <span>流年 {chart.liunian.year}</span>
                  <strong className="font-medium text-[var(--ink-primary)]">
                    {chart.liunian.stem}
                    {chart.liunian.branch}
                  </strong>
                  <span>{chart.liunian.tenGod}</span>
                </span>
              ) : null}
              {chart.liuyue ? (
                <span className="ut-lens-pill ut-num" data-testid="bazi-liuyue-pill">
                  <span>流月 {chart.liuyue.term || `${chart.liuyue.month}月`}</span>
                  <strong className="font-medium text-[var(--ink-primary)]">
                    {chart.liuyue.stem}
                    {chart.liuyue.branch}
                  </strong>
                  <span>{chart.liuyue.tenGod}</span>
                </span>
              ) : null}
            </div>
          </div>

          {chart.dayun.length > 0 ? (
            <div className="ut-bazi-dayun-rail" role="list" aria-label="十年大运列表" data-testid="bazi-dayun-rail">
              {chart.dayun.map((d, idx) => {
                const isSelected = selectedDayunIdx === idx
                return (
                  <div
                    key={`${d.startYear}-${d.stem}${d.branch}-${idx}`}
                    role="listitem"
                    className="shrink-0 flex"
                  >
                    <button
                      type="button"
                      aria-pressed={isSelected}
                      data-active={d.active ? 'true' : 'false'}
                      data-selected={isSelected ? 'true' : 'false'}
                      data-testid={`bazi-dayun-item-${idx}`}
                      onClick={() => setSelectedDayunIdx((cur) => (cur === idx ? null : idx))}
                      className="ut-bazi-dayun-item"
                    >
                      <span className="ut-bazi-dayun-age">{d.startAge}–{d.endAge}岁</span>
                      <span className="ut-bazi-dayun-gz">
                        {d.stem}
                        {d.branch}
                      </span>
                      <span className="ut-bazi-dayun-god">
                        {d.tenGod}
                        {d.active ? ' · 当运' : ''}
                      </span>
                    </button>
                  </div>
                )
              })}
            </div>
          ) : null}

          {selectedCycle ? (
            <div className="ut-bazi-dayun-detail" data-testid="bazi-dayun-detail">
              <span>
                <strong className="font-semibold text-[var(--ink-primary)]">
                  {selectedCycle.stem}
                  {selectedCycle.branch}大运
                </strong>
                {selectedCycle.active ? '（当前所行）' : ''}
              </span>
              <span>年龄段：{selectedCycle.startAge}–{selectedCycle.endAge} 岁</span>
              <span>起运年份：{selectedCycle.startYear} 年</span>
              <span>十神：{selectedCycle.tenGod}</span>
            </div>
          ) : null}
        </div>
      ) : null}
    </section>
  )
}
