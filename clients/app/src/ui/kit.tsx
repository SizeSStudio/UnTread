// Shared tactile controls: buttons with optimistic busy/queued states, horizontal row helper, and inline refusal banner.
import type { ReactNode } from 'react'
import { Pressable, Text, View } from 'react-native'
import { refusalText, type Op } from '../conn/writes.ts'

type Variant = 'primary' | 'outline' | 'ghost' | 'destructive'
const BOX: Record<Variant, string> = {
  primary: 'bg-primary border border-primary',
  outline: 'bg-card border border-border',
  ghost: 'bg-transparent border border-transparent hover:bg-muted',
  destructive: 'bg-destructive border border-destructive',
}
const LABEL: Record<Variant, string> = {
  primary: 'text-primary-foreground font-medium',
  outline: 'text-foreground font-medium',
  ghost: 'text-muted-foreground font-medium',
  destructive: 'text-white font-medium',
}

/** `busy`: the op this button started and the hub hasn't finished (it shows why and can't be pressed again). */
export function Btn({ label, onPress, variant = 'outline', busy, disabled, testID, small }: {
  label: string; onPress: () => void; variant?: Variant; busy?: Op | undefined; disabled?: boolean; testID?: string; small?: boolean
}) {
  const off = !!busy || !!disabled
  const text = busy ? (busy.state === 'queued' ? '等连上…' : '处理中…') : label
  return (
    <Pressable
      testID={testID}
      accessibilityRole="button"
      accessibilityState={{ disabled: off, busy: !!busy }}
      disabled={off}
      onPress={onPress}
      className={`${small ? 'px-3 py-1.5 rounded-lg' : 'px-4 py-2 rounded-xl'} items-center justify-center ${BOX[variant]} ${off ? 'opacity-45' : 'hover:opacity-85 active:opacity-70'}`}
    >
      <Text className={`${LABEL[variant]} ${small ? 'text-xs' : 'text-[13px]'}`}>{text}</Text>
    </Pressable>
  )
}

export function Row({ children, wrap }: { children: ReactNode; wrap?: boolean }) {
  return <View className={`flex-row items-center gap-2 ${wrap ? 'flex-wrap' : ''}`}>{children}</View>
}

/** A refused write, where it happened: what it means, the hub's reason, a way to make it go away. */
export function Refusal({ op, onDismiss, extra }: { op: Op | undefined; onDismiss: (id: string) => void; extra?: ReactNode }) {
  if (!op) return null
  return (
    <View testID="refusal" className="rounded-xl border border-destructive/40 bg-destructive/5 px-3 py-2.5 gap-1.5">
      <Text className="text-destructive text-xs leading-5">{refusalText(op.status ?? 0)}{op.error ? `（${op.error}）` : ''}</Text>
      {extra}
      <Pressable hitSlop={10} accessibilityRole="button" onPress={() => onDismiss(op.id)} className="self-end px-2 py-0.5 rounded hover:bg-muted">
        <Text className="text-muted-foreground text-xs font-medium">知道了</Text>
      </Pressable>
    </View>
  )
}
