// Unified dispatcher rendering the appropriate native React Native lens visual card for `ChartData`.
import type { ChartData } from '../../../../../protocol/api/entities.ts'
import { BaziSummaryCard } from './BaziSummaryCard.tsx'
import { HexagramVisualCard } from './HexagramVisualCard.tsx'
import { ZiweiSummaryCard } from './ZiweiSummaryCard.tsx'

export type LensChartViewProps = {
  chart: ChartData
  compact?: boolean
  frozenHash?: string | null
  interpretationMode?: string | null
  defaultExpanded?: boolean
}

export function LensChartView({
  chart,
  compact = false,
  frozenHash,
  interpretationMode,
  defaultExpanded,
}: LensChartViewProps) {
  switch (chart.kind) {
    case 'bazi':
      return (
        <BaziSummaryCard
          chart={chart}
          compact={compact}
          frozenHash={frozenHash}
          interpretationMode={interpretationMode}
        />
      )
    case 'ziwei':
      return (
        <ZiweiSummaryCard
          chart={chart}
          compact={compact}
          frozenHash={frozenHash}
          interpretationMode={interpretationMode}
          defaultExpanded={defaultExpanded}
        />
      )
    case 'liuyao':
      return (
        <HexagramVisualCard
          chart={chart}
          compact={compact}
          frozenHash={frozenHash}
          interpretationMode={interpretationMode}
          defaultExpanded={defaultExpanded}
        />
      )
  }
}
