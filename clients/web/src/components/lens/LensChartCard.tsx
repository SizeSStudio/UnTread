import type { ChartData } from '../../../../../protocol/api/entities.ts'
import { BaziChartCard } from './BaziChartCard.tsx'
import { HexagramCard } from './HexagramCard.tsx'
import { ZiweiChartCard } from './ZiweiChartCard.tsx'

export type LensChartCardProps = {
  chart: ChartData
  compact?: boolean
  frozenHash?: string | null
  interpretationMode?: string | null
  animateCast?: boolean
  className?: string
}

/** Unified dispatcher rendering BaziChartCard, ZiweiChartCard, or HexagramCard from protocol ChartData. */
export function LensChartCard({
  chart,
  compact = false,
  frozenHash,
  interpretationMode,
  animateCast = false,
  className = '',
}: LensChartCardProps) {
  switch (chart.kind) {
    case 'bazi':
      return (
        <BaziChartCard
          chart={chart}
          compact={compact}
          frozenHash={frozenHash}
          interpretationMode={interpretationMode}
          className={className}
        />
      )
    case 'ziwei':
      return (
        <ZiweiChartCard
          chart={chart}
          compact={compact}
          frozenHash={frozenHash}
          interpretationMode={interpretationMode}
          className={className}
        />
      )
    case 'liuyao':
      return (
        <HexagramCard
          chart={chart}
          compact={compact}
          frozenHash={frozenHash}
          interpretationMode={interpretationMode}
          animateCast={animateCast}
          className={className}
        />
      )
  }
}
