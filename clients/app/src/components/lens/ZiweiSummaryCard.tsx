// Pure React Native Ziwei (紫微斗数 / 紫占) summary card with 命宫/身宫 highlight, Four Transformations,
// and compact 12-palace expandable grid with 三方四正 highlighting on tap.
import { useMemo, useState } from 'react'
import { Pressable, Text, View } from 'react-native'
import type { ZiweiChartData } from '../../../../../protocol/api/entities.ts'
import { Icon } from '../../ui/Icon'
import {
  computeSanfang,
  findMingPalace,
  findShenPalace,
  formatFrozenSeal,
  formatGenderLabel,
  formatInterpretationLabel,
  getSanfangRelation,
  sihuaShortChar,
  sihuaTone,
  sortPalacesFromMing,
  ziweiModeLabel,
  type ZiweiPalace,
} from './helpers.ts'

export type ZiweiSummaryCardProps = {
  chart: ZiweiChartData
  compact?: boolean
  frozenHash?: string | null
  interpretationMode?: string | null
  defaultExpanded?: boolean
}

function SihuaBadge({ value }: { value?: string }) {
  const tone = sihuaTone(value)
  if (!tone) return null
  return (
    <View className={`px-1 py-[1px] rounded border ${tone.bg} ${tone.border}`}>
      <Text className={`text-[10px] font-semibold leading-3.5 ${tone.text}`}>{tone.char}</Text>
    </View>
  )
}

function HighlightPalaceCard({
  tag,
  palace,
  selected,
  onPress,
}: {
  tag: string
  palace: ZiweiPalace
  selected: boolean
  onPress: () => void
}) {
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityState={{ selected }}
      onPress={onPress}
      className={`flex-1 min-w-0 rounded-xl border p-2.5 gap-1.5 ${
        selected ? 'border-primary bg-primary/10' : 'border-border bg-background/70'
      }`}
    >
      <View className="flex-row items-center justify-between gap-1">
        <View className="flex-row items-center gap-1">
          <View className="px-1.5 py-0.5 rounded bg-primary/15">
            <Text className="text-primary text-[10px] font-semibold">{tag}</Text>
          </View>
          <Text className="text-foreground text-xs font-semibold">{palace.name}</Text>
        </View>
        <Text className="text-muted-foreground text-[11px]">{palace.stem}{palace.branch}</Text>
      </View>

      <View className="flex-row flex-wrap items-center gap-1">
        {palace.majorStars.length > 0 ? (
          palace.majorStars.map((s, idx) => (
            <View key={`${palace.branch}-hl-${idx}-${s.name}`} className="flex-row items-center gap-0.5">
              <Text className="text-foreground text-xs font-semibold">{s.name}</Text>
              {s.brightness ? <Text className="text-muted-foreground text-[10px]">{s.brightness}</Text> : null}
              {s.sihua ? <SihuaBadge value={s.sihua} /> : null}
            </View>
          ))
        ) : (
          <Text className="text-muted-foreground text-xs">空宫（借对宫参看）</Text>
        )}
      </View>

      {palace.auxStars.length > 0 ? (
        <Text numberOfLines={2} className="text-muted-foreground text-[10px] leading-4">
          {palace.auxStars.slice(0, 5).map((s) => `${s.name}${s.sihua ? `[${sihuaShortChar(s.sihua)}]` : ''}`).join(' · ')}
        </Text>
      ) : null}
    </Pressable>
  )
}

export function ZiweiSummaryCard({
  chart,
  compact = false,
  frozenHash,
  interpretationMode,
  defaultExpanded,
}: ZiweiSummaryCardProps) {
  const [selectedBranch, setSelectedBranch] = useState<string | null>(null)
  const [palacesOpen, setPalacesOpen] = useState(defaultExpanded ?? !compact)

  const mingPalace = useMemo(() => findMingPalace(chart), [chart])
  const shenPalace = useMemo(() => findShenPalace(chart), [chart])
  const sameMingShen = Boolean(mingPalace && shenPalace && mingPalace.branch === shenPalace.branch)

  const orderedPalaces = useMemo(() => sortPalacesFromMing(chart), [chart])
  const palacePairs = useMemo(() => {
    const pairs: [ZiweiPalace, ZiweiPalace | null][] = []
    for (let i = 0; i < orderedPalaces.length; i += 2) {
      pairs.push([orderedPalaces[i]!, orderedPalaces[i + 1] ?? null])
    }
    return pairs
  }, [orderedPalaces])

  const activePalace = useMemo(
    () => (selectedBranch ? chart.palaces.find((p) => p.branch === selectedBranch) ?? null : null),
    [selectedBranch, chart.palaces],
  )
  const activeSanfang = useMemo(
    () => (selectedBranch ? computeSanfang(selectedBranch, activePalace) : []),
    [selectedBranch, activePalace],
  )

  const modeTitle = ziweiModeLabel(chart.mode)
  const modeLabel = formatInterpretationLabel(interpretationMode)
  const sealLabel = formatFrozenSeal(frozenHash)
  const genderLabel = formatGenderLabel(chart.gender)

  const toggleBranch = (branch: string) => {
    setSelectedBranch((cur) => (cur === branch ? null : branch))
    if (!palacesOpen) setPalacesOpen(true)
  }

  return (
    <View
      testID="ziwei-summary-card"
      className={`rounded-2xl border border-border bg-card ${compact ? 'p-3 gap-2.5' : 'p-4 gap-3.5'}`}
    >
      {/* Header: Bureau + Mode + Lunar/TrueSolarTime + 命主/身主 */}
      <View className="gap-1.5">
        <View className="flex-row items-center justify-between gap-2 flex-wrap">
          <View className="flex-row items-center gap-1.5 flex-wrap">
            <Text className="text-foreground text-[15px] font-semibold tracking-tight">紫微斗数</Text>
            <View className="px-2 py-0.5 rounded-full bg-primary/12 border border-primary/30">
              <Text className="text-primary text-[11px] font-medium">{modeTitle}</Text>
            </View>
            <View testID="ziwei-bureau-pill" className="px-2 py-0.5 rounded-full bg-secondary border border-border">
              <Text className="text-foreground text-[11px] font-medium">{chart.bureau}</Text>
            </View>
            {genderLabel ? (
              <Text className="text-muted-foreground text-[11px]">{genderLabel}</Text>
            ) : null}
          </View>

          {(modeLabel || sealLabel) ? (
            <View className="flex-row items-center gap-1.5 flex-wrap">
              {modeLabel ? (
                <View testID="ziwei-mode-pill" className="px-2 py-0.5 rounded-full bg-primary/12 border border-primary/30">
                  <Text className="text-primary text-[11px] font-medium">{modeLabel}</Text>
                </View>
              ) : null}
              {sealLabel ? (
                <View testID="ziwei-frozen-seal" className="flex-row items-center gap-1 px-2 py-0.5 rounded-full bg-success/12 border border-success/30">
                  <View className="text-success"><Icon name="shield" size={11} /></View>
                  <Text className="text-success text-[11px] font-medium">{sealLabel}</Text>
                </View>
              ) : null}
            </View>
          ) : null}
        </View>

        <Text selectable className="text-muted-foreground text-[11px] leading-4">
          {[
            chart.lunarLabel,
            chart.trueSolarTime ? `真太阳时 ${chart.trueSolarTime}` : `公历 ${chart.solarDate}`,
            chart.place || null,
            `命主 ${chart.mingMaster} · 身主 ${chart.shenMaster}`,
          ].filter(Boolean).join(' · ')}
        </Text>

        {chart.focus && (chart.focus.liunianBranch || chart.focus.liuyueBranch) ? (
          <Text className="text-muted-foreground text-[11px]">
            {[
              chart.focus.year ? `${chart.focus.year}年` : null,
              chart.focus.liunianBranch ? `流年${chart.focus.liunianBranch}宫` : null,
              chart.focus.month ? `${chart.focus.month}月` : null,
              chart.focus.liuyueBranch ? `流月${chart.focus.liuyueBranch}宫` : null,
            ].filter(Boolean).join(' · ')}
          </Text>
        ) : null}
      </View>

      {/* Four Transformations (年干四化 禄/权/科/忌) */}
      <View testID="ziwei-sihua-strip" className="gap-1.5">
        <Text className="text-muted-foreground text-[11px] font-semibold">{chart.yearStem}干四化</Text>
        <View className="flex-row flex-wrap gap-1.5">
          {([
            ['禄', chart.sihua.lu],
            ['权', chart.sihua.quan],
            ['科', chart.sihua.ke],
            ['忌', chart.sihua.ji],
          ] as const).map(([label, star]) => (
            <View
              key={label}
              className="flex-row items-center gap-1 px-2 py-1 rounded-lg bg-secondary/80 border border-border"
            >
              <SihuaBadge value={label} />
              <Text className="text-foreground text-xs font-medium">{star}</Text>
            </View>
          ))}
        </View>
      </View>

      {/* 命宫 & 身宫 Highlight Cards */}
      {(mingPalace || shenPalace) ? (
        <View testID="ziwei-ming-shen" className="flex-row gap-2">
          {mingPalace ? (
            <HighlightPalaceCard
              tag={sameMingShen ? '命身同宫' : '命宫'}
              palace={mingPalace}
              selected={selectedBranch === mingPalace.branch}
              onPress={() => toggleBranch(mingPalace.branch)}
            />
          ) : null}
          {shenPalace && !sameMingShen ? (
            <HighlightPalaceCard
              tag="身宫"
              palace={shenPalace}
              selected={selectedBranch === shenPalace.branch}
              onPress={() => toggleBranch(shenPalace.branch)}
            />
          ) : null}
        </View>
      ) : null}

      {/* Expandable 12-Palace Grid with 三方四正 Highlighting on Tap */}
      <View className="gap-2 pt-2 border-t border-border">
        <View className="flex-row items-center justify-between gap-2">
          <Pressable
            testID="ziwei-palaces-toggle"
            accessibilityRole="button"
            accessibilityState={{ expanded: palacesOpen }}
            onPress={() => setPalacesOpen((v) => !v)}
            className="flex-row items-center gap-1.5 py-0.5 active:opacity-75"
          >
            <Text className="text-foreground text-xs font-semibold">
              {palacesOpen ? '收起十二宫位' : `展开十二宫位（${chart.palaces.length}宫 · 点选看三方四正）`}
            </Text>
            <Text className="text-muted-foreground text-xs">{palacesOpen ? '▴' : '▾'}</Text>
          </Pressable>

          {selectedBranch ? (
            <Pressable
              accessibilityRole="button"
              onPress={() => setSelectedBranch(null)}
              className="px-2 py-0.5 rounded-md bg-muted"
            >
              <Text className="text-primary text-[11px] font-medium">清除高亮</Text>
            </Pressable>
          ) : null}
        </View>

        {selectedBranch ? (
          <View testID="ziwei-sanfang-bar" className="rounded-xl bg-primary/8 border border-primary/25 px-3 py-1.5 flex-row items-center justify-between gap-2">
            <Text className="text-foreground text-[11px] flex-1">
              三方四正：<Text className="font-semibold text-primary">{activePalace?.name ?? `${selectedBranch}宫`}</Text>
              （{activeSanfang.join(' · ')}）
            </Text>
            <Text className="text-muted-foreground text-[10px]">本宫 / 三合 / 对宫</Text>
          </View>
        ) : palacesOpen ? (
          <Text className="text-muted-foreground text-[11px]">点按任意宫位高亮其三方四正并展开星曜明细</Text>
        ) : null}

        {palacesOpen ? (
          <View testID="ziwei-palace-grid" className="gap-1.5">
            {palacePairs.map(([left, right], rowIdx) => (
              <View key={`row-${rowIdx}-${left.branch}`} className="flex-row gap-1.5">
                {[left, right].map((palace, colIdx) => {
                  if (!palace) return <View key={`empty-${rowIdx}-${colIdx}`} className="flex-1" />
                  const rel = getSanfangRelation(selectedBranch, palace.branch, chart.palaces)
                  const isMing = Boolean(palace.isMing || chart.mingBranch === palace.branch)
                  const isShen = Boolean(palace.isShen || chart.shenBranch === palace.branch)
                  const isLiunian = chart.focus?.liunianBranch === palace.branch
                  const isLiuyue = chart.focus?.liuyueBranch === palace.branch
                  const dimmed = Boolean(selectedBranch && !rel)

                  const cellBorder =
                    rel === 'self'
                      ? 'border-primary bg-primary/12'
                      : rel === 'opposite'
                        ? 'border-warning/70 bg-warning/10'
                        : rel === 'trine'
                          ? 'border-primary/45 bg-primary/5'
                          : 'border-border bg-background/60'

                  return (
                    <Pressable
                      key={palace.branch}
                      testID={`ziwei-palace-${palace.branch}`}
                      accessibilityRole="button"
                      accessibilityState={{ selected: rel === 'self' }}
                      onPress={() => setSelectedBranch((cur) => (cur === palace.branch ? null : palace.branch))}
                      className={`flex-1 min-w-0 rounded-xl border p-2 gap-1 ${cellBorder} ${dimmed ? 'opacity-50' : ''}`}
                    >
                      {/* Top: Palace name + 命/身/流 badges + Stem/Branch */}
                      <View className="flex-row items-center justify-between gap-1">
                        <View className="flex-row items-center gap-1 flex-wrap flex-1 min-w-0">
                          <Text numberOfLines={1} className="text-foreground text-xs font-semibold">
                            {palace.name}
                          </Text>
                          {isMing ? (
                            <View className="px-1 rounded bg-primary/15"><Text className="text-primary text-[9px] font-semibold">命</Text></View>
                          ) : null}
                          {isShen ? (
                            <View className="px-1 rounded bg-warning/15"><Text className="text-warning text-[9px] font-semibold">身</Text></View>
                          ) : null}
                          {isLiunian ? (
                            <View className="px-1 rounded bg-success/15"><Text className="text-success text-[9px] font-semibold">年</Text></View>
                          ) : null}
                          {isLiuyue ? (
                            <View className="px-1 rounded bg-success/15"><Text className="text-success text-[9px] font-semibold">月</Text></View>
                          ) : null}
                        </View>
                        <Text className="text-muted-foreground text-[10px]">
                          {palace.stem}{palace.branch}
                        </Text>
                      </View>

                      {/* Major Stars */}
                      <View className="flex-row flex-wrap items-center gap-x-1.5 gap-y-0.5">
                        {palace.majorStars.length > 0 ? (
                          palace.majorStars.map((s, idx) => (
                            <View key={`${palace.branch}-m-${idx}`} className="flex-row items-center gap-0.5">
                              <Text className="text-foreground text-[11px] font-medium">{s.name}</Text>
                              {s.brightness ? <Text className="text-muted-foreground text-[9px]">{s.brightness}</Text> : null}
                              {s.sihua ? <SihuaBadge value={s.sihua} /> : null}
                            </View>
                          ))
                        ) : (
                          <Text className="text-muted-foreground text-[10px]">空宫</Text>
                        )}
                      </View>

                      {/* Footer: Aux stars preview + DaXian + Sanfang role */}
                      <View className="flex-row items-center justify-between gap-1 pt-0.5">
                        <Text numberOfLines={1} className="text-muted-foreground text-[10px] flex-1">
                          {palace.auxStars.slice(0, 3).map((s) => s.name).join(' ') || (palace.daxian ? `大限 ${palace.daxian}` : '')}
                        </Text>
                        {rel === 'opposite' ? (
                          <Text className="text-warning text-[9px] font-semibold">对宫</Text>
                        ) : rel === 'trine' ? (
                          <Text className="text-primary text-[9px] font-semibold">三合</Text>
                        ) : palace.daxian ? (
                          <Text className="text-muted-foreground text-[9px]">{palace.daxian}</Text>
                        ) : null}
                      </View>
                    </Pressable>
                  )
                })}
              </View>
            ))}
          </View>
        ) : null}

        {/* Pinned Palace Full Detail Strip */}
        {selectedBranch && activePalace ? (
          <View testID="ziwei-palace-detail" className="rounded-xl bg-secondary/70 border border-border p-3 gap-1">
            <Text className="text-foreground text-xs font-semibold">
              {activePalace.name}（{activePalace.stem}{activePalace.branch}）
              {activePalace.daxian ? ` · 大限 ${activePalace.daxian}` : ''}
            </Text>
            <Text selectable className="text-foreground text-xs leading-5">
              <Text className="text-muted-foreground">主星：</Text>
              {activePalace.majorStars.length > 0
                ? activePalace.majorStars
                    .map((s) => `${s.name}${s.brightness ? `(${s.brightness})` : ''}${s.sihua ? `·化${sihuaShortChar(s.sihua)}` : ''}`)
                    .join('、')
                : '空宫（借对宫星曜参看）'}
            </Text>
            {activePalace.auxStars.length > 0 ? (
              <Text selectable className="text-muted-foreground text-xs leading-5">
                辅煞：{activePalace.auxStars.map((s) => `${s.name}${s.sihua ? `·化${sihuaShortChar(s.sihua)}` : ''}`).join('、')}
              </Text>
            ) : null}
          </View>
        ) : null}
      </View>
    </View>
  )
}
