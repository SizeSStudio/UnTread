// Pure React Native Bazi (四柱八字) summary card — Porcelain-Slate & Cold Mountain Silver Ink via Uniwind tokens.
import { useState } from 'react'
import { Pressable, ScrollView, Text, View } from 'react-native'
import type { BaziChartData } from '../../../../../protocol/api/entities.ts'
import { Icon } from '../../ui/Icon'
import {
  activeDayunOf,
  elementTone,
  formatCalendarLabel,
  formatFrozenSeal,
  formatGenderLabel,
  formatInterpretationLabel,
  formatVoidLabel,
  normalizeElementBars,
} from './helpers.ts'

export type BaziSummaryCardProps = {
  chart: BaziChartData
  compact?: boolean
  frozenHash?: string | null
  interpretationMode?: string | null
}

export function BaziSummaryCard({
  chart,
  compact = false,
  frozenHash,
  interpretationMode,
}: BaziSummaryCardProps) {
  const [selectedDayunIdx, setSelectedDayunIdx] = useState<number | null>(null)
  const [dayunRailOpen, setDayunRailOpen] = useState(!compact)

  const dmTone = elementTone(chart.dayMaster.element)
  const voidLabel = formatVoidLabel(chart.voidBranches)
  const elementBars = normalizeElementBars(chart.elements)
  const activeDayun = activeDayunOf(chart)
  const modeLabel = formatInterpretationLabel(interpretationMode)
  const sealLabel = formatFrozenSeal(frozenHash)
  const calLabel = formatCalendarLabel(chart.calendar)
  const genderLabel = formatGenderLabel(chart.gender)

  const selectedCycle =
    selectedDayunIdx !== null && selectedDayunIdx >= 0 && selectedDayunIdx < chart.dayun.length
      ? chart.dayun[selectedDayunIdx]!
      : null

  return (
    <View
      testID="bazi-summary-card"
      className={`rounded-2xl border border-border bg-card ${compact ? 'p-3 gap-2.5' : 'p-4 gap-3.5'}`}
    >
      {/* Header: title, calendar/gender, solar/true solar/lunar/place, mode & frozen seal */}
      <View className="gap-1.5">
        <View className="flex-row items-center justify-between gap-2 flex-wrap">
          <View className="flex-row items-center gap-2 flex-wrap">
            <Text className="text-foreground text-[15px] font-semibold tracking-tight">四柱八字</Text>
            <View className="px-2 py-0.5 rounded-full bg-muted border border-border">
              <Text className="text-muted-foreground text-[11px] font-medium">
                {[calLabel, genderLabel].filter(Boolean).join(' · ')}
              </Text>
            </View>
          </View>
          {(modeLabel || sealLabel) ? (
            <View className="flex-row items-center gap-1.5 flex-wrap">
              {modeLabel ? (
                <View testID="bazi-mode-pill" className="px-2 py-0.5 rounded-full bg-primary/12 border border-primary/30">
                  <Text className="text-primary text-[11px] font-medium">{modeLabel}</Text>
                </View>
              ) : null}
              {sealLabel ? (
                <View testID="bazi-frozen-seal" className="flex-row items-center gap-1 px-2 py-0.5 rounded-full bg-success/12 border border-success/30">
                  <View className="text-success"><Icon name="shield" size={11} /></View>
                  <Text className="text-success text-[11px] font-medium">{sealLabel}</Text>
                </View>
              ) : null}
            </View>
          ) : null}
        </View>

        <Text selectable className="text-muted-foreground text-[11px] leading-4">
          {[
            `公历 ${chart.solarDate}`,
            `真太阳时 ${chart.trueSolarTime}`,
            `农历 ${chart.lunarLabel}`,
            chart.place || null,
          ].filter(Boolean).join(' · ')}
        </Text>
      </View>

      {/* Core Chips: Day Master + Strength + Void */}
      <View testID="bazi-core-chips" className="flex-row flex-wrap items-center gap-1.5">
        <View className={`flex-row items-center gap-1 px-2.5 py-1 rounded-full border ${dmTone.chipBg} ${dmTone.chipBorder}`}>
          <Text className="text-muted-foreground text-[11px]">日主</Text>
          <Text className={`text-xs font-semibold ${dmTone.text}`}>
            {chart.dayMaster.stem}{chart.dayMaster.element}
            {chart.dayMaster.polarity ? `·${chart.dayMaster.polarity}` : ''}
          </Text>
        </View>
        {chart.dayMaster.strength ? (
          <View className="flex-row items-center gap-1 px-2.5 py-1 rounded-full border border-border bg-secondary">
            <Text className="text-muted-foreground text-[11px]">身势</Text>
            <Text className="text-foreground text-xs font-medium">{chart.dayMaster.strength}</Text>
          </View>
        ) : null}
        {voidLabel ? (
          <View className="flex-row items-center gap-1 px-2.5 py-1 rounded-full border border-border bg-secondary">
            <Text className="text-muted-foreground text-[11px]">空亡</Text>
            <Text className="text-foreground text-xs font-medium">{voidLabel}</Text>
          </View>
        ) : null}
      </View>

      {/* 4-Column Four Pillars Strip (年柱 / 月柱 / 日柱 / 时柱) */}
      <View testID="bazi-pillars-strip" className="flex-row gap-1.5">
        {chart.pillars.map((p) => {
          const stemTone = elementTone(p.stemElement)
          const branchTone = elementTone(p.branchElement)
          const isDay = p.key === 'day'
          return (
            <View
              key={p.key}
              testID={`bazi-pillar-${p.key}`}
              className={`flex-1 min-w-0 rounded-xl border px-1.5 py-2 items-center gap-1.5 ${
                isDay ? 'border-primary/45 bg-primary/5' : 'border-border bg-background/70'
              }`}
            >
              {/* Pillar Label & Ten God */}
              <View className="items-center gap-0.5">
                <Text className={`text-[11px] font-medium ${isDay ? 'text-primary' : 'text-muted-foreground'}`}>
                  {p.label}
                </Text>
                <Text numberOfLines={1} className="text-[11px] text-foreground font-medium">
                  {p.tenGod}
                </Text>
              </View>

              {/* Heavenly Stem + Earthly Branch */}
              <View className="w-full items-center gap-1">
                <View className={`w-full rounded-lg border py-1 items-center ${stemTone.chipBg} ${stemTone.chipBorder}`}>
                  <Text className={`text-[18px] font-semibold leading-6 ${stemTone.text}`}>{p.stem}</Text>
                  <Text className={`text-[10px] ${stemTone.text}`}>{p.stemElement}</Text>
                </View>
                <View className={`w-full rounded-lg border py-1 items-center ${branchTone.chipBg} ${branchTone.chipBorder}`}>
                  <Text className={`text-[18px] font-semibold leading-6 ${branchTone.text}`}>{p.branch}</Text>
                  <Text className={`text-[10px] ${branchTone.text}`}>{p.branchElement}</Text>
                </View>
              </View>

              {/* Hidden Stems (藏干) */}
              {!compact && p.hiddenStems.length > 0 ? (
                <View className="w-full items-center gap-0.5 pt-0.5 border-t border-border/60">
                  {p.hiddenStems.map((h, idx) => {
                    const ht = elementTone(h.element)
                    return (
                      <Text key={`${p.key}-h-${idx}`} numberOfLines={1} className="text-[10px] text-muted-foreground">
                        <Text className={`font-medium ${ht.text}`}>{h.stem}</Text> {h.tenGod}
                      </Text>
                    )
                  })}
                </View>
              ) : null}

              {/* Nayin & Life Stage */}
              <View className="w-full items-center pt-1 border-t border-border/60">
                <Text numberOfLines={1} className="text-[10px] text-foreground font-medium">{p.nayin}</Text>
                {p.lifeStage ? (
                  <Text numberOfLines={1} className="text-[10px] text-muted-foreground">{p.lifeStage}</Text>
                ) : null}
              </View>
            </View>
          )
        })}
      </View>

      {/* Five Elements Proportional Bar (木火土金水) */}
      <View testID="bazi-elements-section" className="gap-1.5">
        <View className="flex-row items-center justify-between">
          <Text className="text-muted-foreground text-[11px] font-semibold">五行分布</Text>
          <Text className="text-muted-foreground text-[11px]">木 · 火 · 土 · 金 · 水</Text>
        </View>
        <View testID="bazi-elements-bar" className="flex-row h-2.5 rounded-full overflow-hidden bg-muted gap-[1px]">
          {elementBars.map((b) =>
            b.percent > 0 ? (
              <View
                key={b.element}
                style={{ flex: b.percent }}
                className={`h-full ${b.tone.bar}`}
              />
            ) : null,
          )}
        </View>
        <View className="flex-row flex-wrap items-center justify-between gap-x-2 gap-y-1">
          {elementBars.map((b) => (
            <View key={b.element} className="flex-row items-center gap-1">
              <View className={`w-2 h-2 rounded-full ${b.tone.dot}`} />
              <Text className="text-foreground text-[11px] font-medium">{b.element}</Text>
              <Text className="text-muted-foreground text-[11px]">
                {Number.isInteger(b.count) ? b.count : b.count.toFixed(1)} ({Math.round(b.percent)}%)
              </Text>
            </View>
          ))}
        </View>
        {chart.dayMaster.favorable.length > 0 ? (
          <Text className="text-muted-foreground text-[11px] leading-4">
            <Text className="text-foreground font-medium">喜用参考：</Text>
            {chart.dayMaster.favorable.join('、')}（仅作节律参考，不作定论）
          </Text>
        ) : null}
      </View>

      {/* Current DaYun / LiuNian / LiuYue Pill + Expandable 10-Year DaYun Rail */}
      {(activeDayun || chart.liunian || chart.liuyue) ? (
        <View testID="bazi-dayun-section" className="gap-2 pt-2 border-t border-border">
          <View className="flex-row items-center justify-between gap-2 flex-wrap">
            <View className="flex-row items-center flex-wrap gap-1.5 flex-1">
              {activeDayun ? (
                <View testID="bazi-current-dayun-pill" className="flex-row items-center gap-1 px-2.5 py-1 rounded-full bg-primary/12 border border-primary/30">
                  <Text className="text-primary text-[11px] font-semibold">
                    大运 {activeDayun.stem}{activeDayun.branch}
                  </Text>
                  <Text className="text-muted-foreground text-[11px]">
                    {activeDayun.startAge}–{activeDayun.endAge}岁 · {activeDayun.tenGod}
                  </Text>
                </View>
              ) : null}
              {chart.liunian ? (
                <View testID="bazi-liunian-pill" className="flex-row items-center gap-1 px-2.5 py-1 rounded-full bg-secondary border border-border">
                  <Text className="text-muted-foreground text-[11px]">流年 {chart.liunian.year}</Text>
                  <Text className="text-foreground text-[11px] font-semibold">
                    {chart.liunian.stem}{chart.liunian.branch}
                  </Text>
                  <Text className="text-muted-foreground text-[11px]">{chart.liunian.tenGod}</Text>
                </View>
              ) : null}
              {chart.liuyue ? (
                <View testID="bazi-liuyue-pill" className="flex-row items-center gap-1 px-2.5 py-1 rounded-full bg-secondary border border-border">
                  <Text className="text-muted-foreground text-[11px]">
                    流月 {chart.liuyue.term || `${chart.liuyue.month}月`}
                  </Text>
                  <Text className="text-foreground text-[11px] font-semibold">
                    {chart.liuyue.stem}{chart.liuyue.branch}
                  </Text>
                  <Text className="text-muted-foreground text-[11px]">{chart.liuyue.tenGod}</Text>
                </View>
              ) : null}
            </View>
            {chart.dayun.length > 1 ? (
              <Pressable
                accessibilityRole="button"
                onPress={() => setDayunRailOpen((v) => !v)}
                className="px-2 py-1 rounded-lg bg-muted active:opacity-75"
              >
                <Text className="text-muted-foreground text-[11px] font-medium">
                  {dayunRailOpen ? '收起大运' : `全部大运（${chart.dayunStartAge}岁起）`}
                </Text>
              </Pressable>
            ) : null}
          </View>

          {dayunRailOpen && chart.dayun.length > 0 ? (
            <ScrollView horizontal showsHorizontalScrollIndicator={false} contentContainerClassName="gap-1.5 py-0.5">
              {chart.dayun.map((d, idx) => {
                const isSelected = selectedDayunIdx === idx
                return (
                  <Pressable
                    key={`${d.startYear}-${d.stem}${d.branch}-${idx}`}
                    testID={`bazi-dayun-item-${idx}`}
                    accessibilityRole="button"
                    accessibilityState={{ selected: isSelected }}
                    onPress={() => setSelectedDayunIdx((cur) => (cur === idx ? null : idx))}
                    className={`rounded-xl border px-2.5 py-1.5 items-center min-w-[66px] ${
                      isSelected
                        ? 'border-primary bg-primary/15'
                        : d.active
                          ? 'border-primary/45 bg-primary/8'
                          : 'border-border bg-background'
                    }`}
                  >
                    <Text className="text-muted-foreground text-[10px]">{d.startAge}–{d.endAge}岁</Text>
                    <Text className={`text-[14px] font-semibold ${d.active || isSelected ? 'text-primary' : 'text-foreground'}`}>
                      {d.stem}{d.branch}
                    </Text>
                    <Text className="text-muted-foreground text-[10px]">
                      {d.tenGod}{d.active ? '·当运' : ''}
                    </Text>
                  </Pressable>
                )
              })}
            </ScrollView>
          ) : null}

          {selectedCycle ? (
            <View testID="bazi-dayun-detail" className="rounded-xl bg-secondary/70 border border-border px-3 py-2 flex-row flex-wrap gap-x-3 gap-y-1">
              <Text className="text-foreground text-xs font-semibold">
                {selectedCycle.stem}{selectedCycle.branch}大运{selectedCycle.active ? '（当前所行）' : ''}
              </Text>
              <Text className="text-muted-foreground text-xs">
                {selectedCycle.startAge}–{selectedCycle.endAge}岁 · {selectedCycle.startYear}年起 · {selectedCycle.tenGod}
              </Text>
            </View>
          ) : null}
        </View>
      ) : null}
    </View>
  )
}
