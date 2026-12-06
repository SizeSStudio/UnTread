import { useMemo, useState, type CSSProperties } from 'react'
import type { LiuyaoChartData } from '../../../../../protocol/api/entities.ts'
import { Icon } from '../../lib/icons.tsx'
import '../../styles/lens-charts.css'
import {
  castStaggerDelayMs,
  elementSlug,
  formatCastMethod,
  formatFrozenSeal,
  formatInterpretationLabel,
  formatVoidLabel,
  movingMarker,
  resolveLineYang,
  resolveTransformedYang,
  sortLinesTopToBottom,
  type LiuyaoLine,
} from './helpers.ts'

export type HexagramCardProps = {
  chart: LiuyaoChartData
  compact?: boolean
  frozenHash?: string | null
  interpretationMode?: string | null
  /** Plays a calm 700ms bottom-to-top ink-stroke reveal (strictly disabled under prefers-reduced-motion). */
  animateCast?: boolean
  /** Initial state of the progressive-disclosure 6-line details table (default false). */
  defaultExpanded?: boolean
  className?: string
}

type SvgLineSpec = {
  position: number
  isYang: boolean
  moving: boolean
  marker: '○' | '×' | null
  changedHighlight: boolean
}

function HexagramSvg({
  lines,
  label,
  compact,
  animateCast,
  testId,
}: {
  lines: readonly SvgLineSpec[]
  label: string
  compact: boolean
  animateCast: boolean
  testId: string
}) {
  const width = compact ? 92 : 108
  const height = compact ? 74 : 84
  const barX = 4
  const barW = compact ? 62 : 76
  const barH = compact ? 6.5 : 7.5
  const gapW = compact ? 10 : 12
  const halfW = (barW - gapW) / 2
  const stepY = compact ? 11.5 : 13
  const topY = 5

  return (
    <svg
      role="img"
      aria-label={label}
      data-testid={testId}
      data-animate-cast={animateCast ? 'true' : 'false'}
      width={width}
      height={height}
      viewBox={`0 0 ${width} ${height}`}
      className="ut-hex-svg"
    >
      {lines.map((line, idx) => {
        const y = topY + idx * stepY
        const fill = line.moving
          ? 'var(--ut-hex-moving)'
          : line.changedHighlight
            ? 'var(--accent)'
            : 'var(--ut-hex-ink)'
        const style = animateCast
          ? ({ '--hex-delay': `${castStaggerDelayMs(line.position)}ms` } as CSSProperties)
          : undefined
        return (
          <g
            key={line.position}
            className="ut-hex-stroke"
            style={style}
            data-position={line.position}
            data-moving={line.moving ? 'true' : 'false'}
          >
            {line.isYang ? (
              <rect x={barX} y={y} width={barW} height={barH} rx={2} fill={fill} />
            ) : (
              <>
                <rect x={barX} y={y} width={halfW} height={barH} rx={2} fill={fill} />
                <rect x={barX + halfW + gapW} y={y} width={halfW} height={barH} rx={2} fill={fill} />
              </>
            )}
            {line.marker ? (
              <text
                x={barX + barW + 10}
                y={y + barH / 2 + 0.5}
                fontSize={compact ? 11 : 12}
                fontWeight={600}
                fill="var(--ut-hex-moving)"
                textAnchor="middle"
                dominantBaseline="central"
              >
                {line.marker}
              </text>
            ) : null}
          </g>
        )
      })}
    </svg>
  )
}

function MiniLineGlyph({ isYang, moving }: { isYang: boolean; moving: boolean }) {
  const fill = moving ? 'var(--ut-hex-moving)' : 'var(--ut-hex-ink)'
  return (
    <svg width={24} height={8} viewBox="0 0 24 8" aria-hidden="true" className="inline-block align-middle shrink-0">
      {isYang ? (
        <rect x={0} y={2} width={24} height={4} rx={1.2} fill={fill} />
      ) : (
        <>
          <rect x={0} y={2} width={9.5} height={4} rx={1.2} fill={fill} />
          <rect x={14.5} y={2} width={9.5} height={4} rx={1.2} fill={fill} />
        </>
      )}
    </svg>
  )
}

/**
 * Authentic Zhouyi / Liuyao 6-line SVG hexagram card:
 * 本卦 → 变卦 inline SVGs + expandable 互卦 chip, classical 卦辞 / 大象辞,
 * Zhu Xi ruleHint, plainSummary, frozenHash seal, and progressive-disclosure 6-line table.
 */
export function HexagramCard({
  chart,
  compact = false,
  frozenHash,
  interpretationMode,
  animateCast = false,
  defaultExpanded = false,
  className = '',
}: HexagramCardProps) {
  const [expanded, setExpanded] = useState(defaultExpanded)
  const [nuclearOpen, setNuclearOpen] = useState(false)

  const orderedLines = useMemo<LiuyaoLine[]>(() => sortLinesTopToBottom(chart.lines), [chart.lines])

  const primarySpecs = useMemo<SvgLineSpec[]>(
    () =>
      orderedLines.map((l) => ({
        position: l.position,
        isYang: resolveLineYang(l),
        moving: l.moving,
        marker: movingMarker(l),
        changedHighlight: false,
      })),
    [orderedLines],
  )

  const transformedSpecs = useMemo<SvgLineSpec[]>(
    () =>
      orderedLines.map((l) => ({
        position: l.position,
        isYang: resolveTransformedYang(l),
        moving: false,
        marker: null,
        changedHighlight: l.moving,
      })),
    [orderedLines],
  )

  const castMethodLabel = formatCastMethod(chart.castMethod)
  const voidLabel = formatVoidLabel(chart.voidBranches)
  const modeLabel = formatInterpretationLabel(interpretationMode)
  const sealLabel = formatFrozenSeal(frozenHash)
  const palaceElSlug = elementSlug(chart.primary.palaceElement)

  return (
    <section
      className={`ut-lens-card ${className}`.trim()}
      data-testid="hexagram-card"
      data-compact={compact ? 'true' : 'false'}
      aria-label={`六爻卦象 ${chart.primary.name}`}
    >
      {/* Header: question/title, cast method, GanZhi date, Void, mode & frozen seal */}
      <header className="ut-lens-header" data-testid="hexagram-header">
        <div className="min-w-0 flex-1">
          <div className="ut-lens-title-row">
            <h3 className="ut-lens-title">
              {chart.question ? chart.question : `${chart.primary.name}${chart.transformed ? ` 之 ${chart.transformed.name}` : ''}`}
            </h3>
            {castMethodLabel ? <span className="ut-lens-pill">{castMethodLabel}</span> : null}
          </div>
          <div className="ut-lens-meta-line ut-num">
            <span>{chart.castTime}</span>
            <span>
              {chart.ganzhi.year}年 {chart.ganzhi.month}月 {chart.ganzhi.day}日 {chart.ganzhi.hour}时
            </span>
            {voidLabel ? <span>旬空 {voidLabel}</span> : null}
          </div>
        </div>

        {(modeLabel || sealLabel) ? (
          <div className="ut-lens-badges">
            {modeLabel ? (
              <span className="ut-lens-pill ut-lens-pill-accent" data-testid="hexagram-mode-pill">
                {modeLabel}
              </span>
            ) : null}
            {sealLabel ? (
              <span className="ut-lens-seal" data-testid="hexagram-frozen-seal">
                <Icon name="shield" size={11} />
                <span>{sealLabel}</span>
              </span>
            ) : null}
          </div>
        ) : null}
      </header>

      {/* Visual SVG Hexagram Stage: 本卦 → 变卦 + quiet 互卦 chip */}
      <div className="ut-hex-stage" data-testid="hexagram-visual">
        <div className="ut-hex-figure">
          <HexagramSvg
            lines={primarySpecs}
            label={`本卦 ${chart.primary.name}`}
            compact={compact}
            animateCast={animateCast}
            testId="hexagram-svg-primary"
          />
          <div className="ut-hex-caption">
            <span className="ut-lens-section-label">本卦</span>
            <div className="ut-hex-name-row">
              <span className="ut-hex-name">{chart.primary.name}</span>
              <span className="ut-hex-num">第{chart.primary.number}卦</span>
            </div>
            <div className="ut-hex-trigram">
              上{chart.primary.upperTrigram}下{chart.primary.lowerTrigram} ·{' '}
              <span className={`ut-el-${palaceElSlug}`} style={{ color: 'var(--el-ink)' }}>
                {chart.primary.palace}（{chart.primary.palaceElement}）
              </span>
            </div>
          </div>
        </div>

        {chart.transformed ? (
          <>
            <div className="ut-hex-arrow" aria-hidden="true">
              <svg width={20} height={14} viewBox="0 0 20 14" fill="none" stroke="currentColor" strokeWidth={1.5}>
                <path d="M2 7h15M12.5 2.5L17 7l-4.5 4.5" strokeLinecap="round" strokeLinejoin="round" />
              </svg>
              <span>之</span>
            </div>
            <div className="ut-hex-figure" data-testid="hexagram-transformed">
              <HexagramSvg
                lines={transformedSpecs}
                label={`变卦 ${chart.transformed.name}`}
                compact={compact}
                animateCast={false}
                testId="hexagram-svg-transformed"
              />
              <div className="ut-hex-caption">
                <span className="ut-lens-section-label">变卦</span>
                <div className="ut-hex-name-row">
                  <span className="ut-hex-name">{chart.transformed.name}</span>
                  <span className="ut-hex-num">第{chart.transformed.number}卦</span>
                </div>
                <div className="ut-hex-trigram">
                  上{chart.transformed.upperTrigram}下{chart.transformed.lowerTrigram}
                </div>
              </div>
            </div>
          </>
        ) : null}

        {chart.nuclear ? (
          <div className="w-full flex flex-col items-start gap-1.5 pt-1 border-t border-[var(--border-subtle)]">
            <button
              type="button"
              aria-expanded={nuclearOpen}
              onClick={() => setNuclearOpen((v) => !v)}
              className="ut-hex-nuclear-chip"
              data-testid="hexagram-nuclear-toggle"
            >
              <span>互卦 · {chart.nuclear.name}</span>
              <span className="ut-hex-num">第{chart.nuclear.number}卦</span>
              <Icon name={nuclearOpen ? 'chevronDown' : 'chevron'} size={12} />
            </button>
            {nuclearOpen ? (
              <div
                className="text-xs text-[var(--ink-secondary)] leading-relaxed pl-1"
                data-testid="hexagram-nuclear-detail"
              >
                互卦取本卦二三四爻为下卦、三四五爻为上卦，呈现事态演进中的内在脉络：{chart.nuclear.name}
                （{chart.nuclear.shortName}，第{chart.nuclear.number}卦）。
              </div>
            ) : null}
          </div>
        ) : null}
      </div>

      {/* Classical 卦辞 & 大象辞 Quote Block */}
      <blockquote className="ut-hex-quote m-0" data-testid="hexagram-classical-quote">
        <div>
          <span className="ut-hex-quote-label">卦辞</span>
          <span>{chart.primary.guaCi}</span>
        </div>
        <div>
          <span className="ut-hex-quote-label">大象</span>
          <span>{chart.primary.xiangCi}</span>
        </div>
        {chart.transformed?.guaCi ? (
          <div className="text-[12px] text-[var(--ink-secondary)] pt-1 border-t border-[var(--border-subtle)]">
            <span className="ut-hex-quote-label">变卦</span>
            <span>
              {chart.transformed.name}：{chart.transformed.guaCi}
            </span>
          </div>
        ) : null}
      </blockquote>

      {/* Zhu Xi ruleHint & Plain-Chinese summary */}
      <div className="ut-hex-summary-block">
        {chart.ruleHint ? (
          <div className="ut-hex-rule" data-testid="hexagram-rule-hint">
            <span className="font-medium shrink-0">解卦主线</span>
            <span>{chart.ruleHint}</span>
          </div>
        ) : null}
        {chart.primary.plainSummary ? (
          <p className="m-0 text-[var(--ink-primary)]" data-testid="hexagram-plain-summary">
            {chart.primary.plainSummary}
          </p>
        ) : null}
        {chart.transformed?.plainSummary ? (
          <p className="m-0 text-xs text-[var(--ink-secondary)]">
            变卦参考（{chart.transformed.name}）：{chart.transformed.plainSummary}
          </p>
        ) : null}
      </div>

      {/* Progressive Disclosure: 6-line NaJia / ShiYing / Six Relatives / Six Spirits / YaoCi table */}
      {orderedLines.length > 0 ? (
        <div className="flex flex-col gap-2">
          <button
            type="button"
            aria-expanded={expanded}
            onClick={() => setExpanded((v) => !v)}
            className="ut-hex-disclosure-btn"
            data-testid="hexagram-lines-toggle"
          >
            <span>
              {expanded
                ? '收起六爻排盘明细'
                : '展开六爻排盘明细（纳甲 / 世应 / 六亲 / 六神 / 爻辞）'}
            </span>
            <Icon name={expanded ? 'chevronDown' : 'chevron'} size={14} />
          </button>

          {expanded ? (
            <div className="ut-hex-table-wrap" data-testid="hexagram-lines-table">
              <table className="ut-hex-table">
                <thead>
                  <tr>
                    <th>爻位</th>
                    <th>阴阳</th>
                    <th>六神</th>
                    <th>六亲</th>
                    <th>纳甲</th>
                    <th>标注</th>
                    <th>爻辞</th>
                  </tr>
                </thead>
                <tbody>
                  {orderedLines.map((line) => {
                    const isYang = resolveLineYang(line)
                    const marker = movingMarker(line)
                    const elSlug = elementSlug(line.element)
                    return (
                      <tr
                        key={line.position}
                        data-position={line.position}
                        data-moving={line.moving ? 'true' : 'false'}
                      >
                        <td className="whitespace-nowrap font-medium">{line.label}</td>
                        <td className="whitespace-nowrap">
                          <span className="inline-flex items-center gap-1.5">
                            <MiniLineGlyph isYang={isYang} moving={line.moving} />
                            {marker ? (
                              <span
                                className="font-semibold text-[11px]"
                                style={{ color: 'var(--ut-hex-moving)' }}
                                title={marker === '○' ? '老阳动' : '老阴动'}
                              >
                                {marker}
                              </span>
                            ) : (
                              <span className="text-[11px] text-[var(--ink-tertiary)]">静</span>
                            )}
                          </span>
                        </td>
                        <td className="whitespace-nowrap text-[var(--ink-secondary)]">{line.spirit}</td>
                        <td className="whitespace-nowrap">{line.relative}</td>
                        <td className="whitespace-nowrap">
                          <span className={`ut-el-${elSlug}`} style={{ color: 'var(--el-ink)', fontWeight: 500 }}>
                            {line.branch}
                            {line.element}
                          </span>
                        </td>
                        <td className="whitespace-nowrap">
                          <span className="inline-flex items-center gap-1">
                            {line.isShi ? <span className="ut-hex-mark ut-hex-mark-shi">世</span> : null}
                            {line.isYing ? <span className="ut-hex-mark ut-hex-mark-ying">应</span> : null}
                            {line.isVoid ? <span className="ut-hex-mark ut-hex-mark-void">空</span> : null}
                            {!line.isShi && !line.isYing && !line.isVoid ? (
                              <span className="text-[var(--ink-tertiary)]">—</span>
                            ) : null}
                          </span>
                        </td>
                        <td className="text-[var(--ink-secondary)] leading-relaxed">{line.yaoCi}</td>
                      </tr>
                    )
                  })}
                </tbody>
              </table>
            </div>
          ) : null}
        </div>
      ) : null}
    </section>
  )
}
