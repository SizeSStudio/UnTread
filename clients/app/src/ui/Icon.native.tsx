// Native Android fallback glyphs (avoids adding react-native-svg to Android build).
// Applies semantic text-* className directly onto RN <Text> (RN <View className="text-..."> does not inherit to <Text>).
import { Text } from 'react-native'
import type { IconName } from './Icon.d.ts'
import { NATIVE_ICON_GLYPHS, resolveNativeIconClassName } from './iconNative.ts'

export function Icon({
  name,
  size = 16,
  color,
  className,
}: {
  name: IconName
  size?: number
  color?: string
  className?: string
  strokeWidth?: number
}) {
  const style = color
    ? { fontSize: size * 0.9, lineHeight: size * 1.1, color }
    : { fontSize: size * 0.9, lineHeight: size * 1.1 }
  return (
    <Text style={style} className={resolveNativeIconClassName(className, color)}>
      {NATIVE_ICON_GLYPHS[name] ?? '•'}
    </Text>
  )
}
