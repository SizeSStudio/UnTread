// Pure React Native Liuyao / Zhouyi (六爻) hexagram card:
// Native RN View-drawn 6-line solid/split bars (本卦 → 变卦 side-by-side), moving-line ○/× badges,
// trigram & GanZhi header, classical 卦辞 & Zhu Xi ruleHint, expandable 6-line detail list, and frozenHash seal.
import { useMemo, useState } from 'react'
import { Pressable, Text, View } from 'react-native'
import type { LiuyaoChartData } from '../../../../../protocol/api/entities.ts'
import { Icon } from '../../ui/Icon'
import {
  elementTone,
  formatCastMethod,
  formatFrozenSeal,
  formatInterpretationLabel,
  formatVoidLabel,
  movingMarker,
  resolveLineYang,
  resolveTransformedYang,
  sortLinesTopToBottom,
} from './helpers.ts'

export type HexagramVisualCardProps = {
  chart: LiuyaoChartData
  compact?: boolean
  frozenHash?: string | null
  interpretationMode?: string | null
  defaultExpanded?: boolean
}

type BarLineSpec = {
  position: number
  isYang: boolean
  moving: boolean
  marker: '○' | '×' | null
  changedHighlight: boolean
}

function HexagramBars({
  lines,
  compact,
  showMarker,
  testID,
}: {
  lines: readonly BarLineSpec[]
  compact: boolean
  showMarker: boolean
  testID: string
}) {
  const barH = compact ? 'h-[6px]' : 'h-[7px]'
  const rowGap = compact ? 'gap-[5px]' : 'gap-[6px]'
  const splitGap = compact ? 'gap-2.5' : 'gap-3'

  return (
    <View testID={testID} className={`w-full ${rowGap}`}>
      {lines.map((line) => {
        const barBg = line.moving
          ? 'bg-warning'
          : line.changedHighlight
            ? 'bg-primary'
            : 'bg-foreground'
        return (
          <View key={line.position} className="flex-row items-center gap-1.5">
            <View className="flex-1">
              {line.isYang ? (
                <View className={`w-full ${barH} rounded-[2px] ${barBg}`} />
              ) : (
                <View className={`w-full flex-row ${splitGap}`}>
                  <View className={`flex-1 ${barH} rounded-[2px] ${barBg}`} />
                  <View className={`flex-1 ${barH} rounded-[2px] ${barBg}`} />
                </View>
              )}
            </View>
            {showMarker ? (
              <View className="w-4 items-center justify-center">
                {line.marker ? (
                  <Text className="text-warning text-[11px] font-bold leading-3">{line.marker}</Text>
                ) : null}
              </View>
            ) : null}
          </View>
        )
      })}
    </View>
  )
}

function MiniBar({ isYang, moving }: { isYang: boolean; moving: boolean }) {
  const barBg = moving ? 'bg-warning' : 'bg-foreground'
  if (isYang) {
    return <View className={`w-6 h-[4px] rounded-[1px] ${barBg}`} />
  }
  return (
    <View className="w-6 flex-row gap-1">
      <View className={`flex-1 h-[4px] rounded-[1px] ${barBg}`} />
      <View className={`flex-1 h-[4px] rounded-[1px] ${barBg}`} />
    </View>
  )
}

export function HexagramVisualCard({
  chart,
  compact = false,
  frozenHash,
  interpretationMode,
  defaultExpanded = false,
}: HexagramVisualCardProps) {
  const [expanded, setExpanded] = useState(defaultExpanded)
  const [nuclearOpen, setNuclearOpen] = useState(false)

  const orderedLines = useMemo(() => sortLinesTopToBottom(chart.lines), [chart.lines])

  const primarySpecs = useMemo<BarLineSpec[]>(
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

  const transformedSpecs = useMemo<BarLineSpec[]>(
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
  const palaceTone = elementTone(chart.primary.palaceElement)

  return (
    <View
      testID="hexagram-visual-card"
      className={`rounded-2xl border border-border bg-card ${compact ? 'p-3 gap-2.5' : 'p-4 gap-3.5'}`}
    >
      {/* Header: title/question, castMethod, GanZhi, 旬空, mode & frozenHash seal */}
      <View className="gap-1.5">
        <View className="flex-row items-center justify-between gap-2 flex-wrap">
          <View className="flex-row items-center gap-1.5 flex-wrap flex-1 min-w-0">
            <Text className="text-foreground text-[15px] font-semibold tracking-tight">
              {chart.primary.name}{chart.transformed ? ` 之 ${chart.transformed.name}` : ''}
            </Text>
            {castMethodLabel ? (
              <View className="px-2 py-0.5 rounded-full bg-muted border border-border">
                <Text className="text-muted-foreground text-[11px] font-medium">{castMethodLabel}</Text>
              </View>
            ) : null}
          </View>

          {(modeLabel || sealLabel) ? (
            <View className="flex-row items-center gap-1.5 flex-wrap">
              {modeLabel ? (
                <View testID="hexagram-mode-pill" className="px-2 py-0.5 rounded-full bg-primary/12 border border-primary/30">
                  <Text className="text-primary text-[11px] font-medium">{modeLabel}</Text>
                </View>
              ) : null}
              {sealLabel ? (
                <View testID="hexagram-frozen-seal" className="flex-row items-center gap-1 px-2 py-0.5 rounded-full bg-success/12 border border-success/30">
                  <View className="text-success"><Icon name="shield" size={11} /></View>
                  <Text className="text-success text-[11px] font-medium">{sealLabel}</Text>
                </View>
              ) : null}
            </View>
          ) : null}
        </View>

        <Text selectable className="text-muted-foreground text-[11px] leading-4">
          {[
            chart.castTime,
            `${chart.ganzhi.year}年 ${chart.ganzhi.month}月 ${chart.ganzhi.day}日 ${chart.ganzhi.hour}时`,
            voidLabel ? `旬空 ${voidLabel}` : null,
          ].filter(Boolean).join(' · ')}
        </Text>
      </View>

      {/* Pure RN View-drawn 6-Line Hexagram Bars: 本卦 → 变卦 side-by-side */}
      <View testID="hexagram-bars-stage" className="rounded-xl border border-border bg-background/70 p-3 gap-2.5">
        <View className="flex-row items-center gap-2">
          {/* Primary Hexagram (本卦) */}
          <View className="flex-1 min-w-0 gap-2">
            <View className="flex-row items-center justify-between">
              <Text className="text-muted-foreground text-[10px] font-semibold">本卦</Text>
              <Text className="text-muted-foreground text-[10px]">第{chart.primary.number}卦</Text>
            </View>
            <HexagramBars
              lines={primarySpecs}
              compact={compact}
              showMarker={chart.movingPositions.length > 0}
              testID="hexagram-bars-primary"
            />
            <View className="gap-0.5">
              <Text className="text-foreground text-[14px] font-semibold">{chart.primary.name}</Text>
              <Text className="text-muted-foreground text-[11px]">
                上{chart.primary.upperTrigram}下{chart.primary.lowerTrigram} ·{' '}
                <Text className={`font-medium ${palaceTone.text}`}>
                  {chart.primary.palace}（{chart.primary.palaceElement}）
                </Text>
              </Text>
            </View>
          </View>

          {/* Arrow + Transformed Hexagram (变卦) */}
          {chart.transformed ? (
            <>
              <View className="items-center justify-center px-1 gap-0.5">
                <Text className="text-muted-foreground text-sm font-medium">→</Text>
                <Text className="text-muted-foreground text-[10px]">之</Text>
              </View>
              <View testID="hexagram-transformed" className="flex-1 min-w-0 gap-2">
                <View className="flex-row items-center justify-between">
                  <Text className="text-primary text-[10px] font-semibold">变卦</Text>
                  <Text className="text-muted-foreground text-[10px]">第{chart.transformed.number}卦</Text>
                </View>
                <HexagramBars
                  lines={transformedSpecs}
                  compact={compact}
                  showMarker={false}
                  testID="hexagram-bars-transformed"
                />
                <View className="gap-0.5">
                  <Text className="text-foreground text-[14px] font-semibold">{chart.transformed.name}</Text>
                  <Text className="text-muted-foreground text-[11px]">
                    上{chart.transformed.upperTrigram}下{chart.transformed.lowerTrigram}
                  </Text>
                </View>
              </View>
            </>
          ) : null}
        </View>

        {/* Optional expandable 互卦 chip */}
        {chart.nuclear ? (
          <View className="pt-2 border-t border-border/70 gap-1">
            <Pressable
              testID="hexagram-nuclear-toggle"
              accessibilityRole="button"
              accessibilityState={{ expanded: nuclearOpen }}
              onPress={() => setNuclearOpen((v) => !v)}
              className="self-start flex-row items-center gap-1.5 px-2.5 py-1 rounded-full bg-secondary border border-border active:opacity-75"
            >
              <Text className="text-foreground text-[11px] font-medium">互卦 · {chart.nuclear.name}</Text>
              <Text className="text-muted-foreground text-[10px]">第{chart.nuclear.number}卦</Text>
              <Text className="text-muted-foreground text-[10px]">{nuclearOpen ? '▴' : '▾'}</Text>
            </Pressable>
            {nuclearOpen ? (
              <Text className="text-muted-foreground text-[11px] leading-4 pl-1">
                互卦取本卦二三四爻为下卦、三四五爻为上卦，映照事态内在脉络：{chart.nuclear.name}（{chart.nuclear.shortName}，第{chart.nuclear.number}卦）。
              </Text>
            ) : null}
          </View>
        ) : null}
      </View>

      {/* Classical 卦辞 & 大象 Quote Block */}
      <View testID="hexagram-classical-quote" className="border-l-2 border-primary/50 bg-secondary/45 rounded-r-xl px-3 py-2.5 gap-1.5">
        <Text selectable className="text-foreground text-xs leading-5">
          <Text className="text-primary font-semibold">卦辞  </Text>
          {chart.primary.guaCi}
        </Text>
        <Text selectable className="text-muted-foreground text-xs leading-5">
          <Text className="text-foreground font-semibold">大象  </Text>
          {chart.primary.xiangCi}
        </Text>
        {chart.transformed?.guaCi ? (
          <Text selectable className="text-muted-foreground text-xs leading-5 pt-1 border-t border-border/60">
            <Text className="text-foreground font-semibold">变卦  </Text>
            {chart.transformed.name}：{chart.transformed.guaCi}
          </Text>
        ) : null}
      </View>

      {/* Zhu Xi ruleHint & plainSummary */}
      <View className="gap-1.5">
        {chart.ruleHint ? (
          <View testID="hexagram-rule-hint" className="rounded-xl bg-primary/8 border border-primary/25 px-3 py-2">
            <Text selectable className="text-foreground text-xs leading-5">
              <Text className="text-primary font-semibold">解卦主线  </Text>
              {chart.ruleHint}
            </Text>
          </View>
        ) : null}
        {chart.primary.plainSummary ? (
          <Text selectable testID="hexagram-plain-summary" className="text-foreground text-[13px] leading-5">
            {chart.primary.plainSummary}
          </Text>
        ) : null}
        {chart.transformed?.plainSummary ? (
          <Text selectable className="text-muted-foreground text-xs leading-5">
            变卦参考（{chart.transformed.name}）：{chart.transformed.plainSummary}
          </Text>
        ) : null}
      </View>

      {/* Expandable 6-Line 纳甲 / 世应 / 六亲 / 六神 / 爻辞 List */}
      {orderedLines.length > 0 ? (
        <View className="gap-2 pt-2 border-t border-border">
          <Pressable
            testID="hexagram-lines-toggle"
            accessibilityRole="button"
            accessibilityState={{ expanded }}
            onPress={() => setExpanded((v) => !v)}
            className="flex-row items-center justify-between py-1 active:opacity-75"
          >
            <Text className="text-foreground text-xs font-semibold">
              {expanded ? '收起六爻排盘明细' : '展开六爻排盘明细（纳甲 / 世应 / 六亲 / 六神 / 爻辞）'}
            </Text>
            <Text className="text-muted-foreground text-xs">{expanded ? '▴' : '▾'}</Text>
          </Pressable>

          {expanded ? (
            <View testID="hexagram-lines-list" className="gap-1.5">
              {orderedLines.map((line) => {
                const isYang = resolveLineYang(line)
                const marker = movingMarker(line)
                const elTone = elementTone(line.element)
                return (
                  <View
                    key={line.position}
                    testID={`hexagram-line-${line.position}`}
                    className={`rounded-xl border p-2.5 gap-1 ${
                      line.moving ? 'border-warning/45 bg-warning/8' : 'border-border bg-background/60'
                    }`}
                  >
                    <View className="flex-row items-center flex-wrap gap-x-2 gap-y-1">
                      <Text className="text-foreground text-xs font-semibold min-w-[28px]">{line.label}</Text>
                      <MiniBar isYang={isYang} moving={line.moving} />
                      {marker ? (
                        <View className="px-1.5 py-[1px] rounded bg-warning/15 border border-warning/35">
                          <Text className="text-warning text-[10px] font-bold">
                            {marker} {marker === '○' ? '老阳' : '老阴'}
                          </Text>
                        </View>
                      ) : (
                        <Text className="text-muted-foreground text-[10px]">静</Text>
                      )}
                      <Text className="text-muted-foreground text-[11px]">{line.spirit}</Text>
                      <Text className="text-foreground text-[11px] font-medium">{line.relative}</Text>
                      <Text className={`text-[11px] font-semibold ${elTone.text}`}>
                        {line.branch}{line.element}
                      </Text>
                      {line.isShi ? (
                        <View className="px-1.5 py-[1px] rounded bg-primary/15">
                          <Text className="text-primary text-[10px] font-semibold">世</Text>
                        </View>
                      ) : null}
                      {line.isYing ? (
                        <View className="px-1.5 py-[1px] rounded bg-secondary border border-border">
                          <Text className="text-foreground text-[10px] font-semibold">应</Text>
                        </View>
                      ) : null}
                      {line.isVoid ? (
                        <View className="px-1.5 py-[1px] rounded bg-muted border border-border">
                          <Text className="text-muted-foreground text-[10px] font-medium">空</Text>
                        </View>
                      ) : null}
                    </View>
                    {line.yaoCi ? (
                      <Text selectable className="text-muted-foreground text-xs leading-5">
                        {line.yaoCi}
                      </Text>
                    ) : null}
                  </View>
                )
              })}
            </View>
          ) : null}
        </View>
      ) : null}
    </View>
  )
}
