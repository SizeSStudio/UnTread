// Pure helpers & monochrome Unicode glyph map for Icon.native.tsx (Issue #302).
// Kept React-Native-free so node --test can directly verify glyph safety and className color resolution.
import type { IconName } from './Icon.d.ts'

/**
 * Monochrome geometric/symbol glyphs for Android native fallback (no react-native-svg dependency).
 * Note on Emoji avoidance:
 * - `sun` and `jue` intentionally use U+263C (`☼`, White Sun With Rays, outside Emoji/Extended_Pictographic)
 *   instead of U+2600 (`☀`), which Android's NotoColorEmoji renders as a yellow color emoji.
 * - `tasks` intentionally uses U+25A4 (`▤`, Square With Horizontal Fill, non-Emoji geometric block)
 *   instead of U+2611 (`☑`), which belongs to the Emoji block and can render as a colored check-box on Android.
 */
export const NATIVE_ICON_GLYPHS: Record<IconName, string> = {
  chat: '◉',
  bell: '◈',
  tasks: '▤',
  ban: '▪',
  du: '◫',
  can: '⇄',
  jue: '☼',
  gai: '↻',
  self: '⚙',
  plus: '+',
  send: '↑',
  stop: '■',
  server: '▣',
  key: '⚷',
  chevron: '›',
  back: '‹',
  refresh: '↻',
  sun: '☼',
  sparkle: '✦',
  check: '✓',
  alert: '!',
  download: '↓',
  thread: '≡',
  shield: '❖',
  search: '⌕',
}

const NON_COLOR_TEXT_TOKEN = /^text-(?:xs|sm|base|lg|\d*xl|left|center|right|justify|start|end|wrap|nowrap|balance|pretty|clip|ellipsis|\[\d+(?:\.\d+)?(?:px|rem|em|%)?\])$/

function hasTextColorClass(className: string): boolean {
  for (const raw of className.trim().split(/\s+/)) {
    const token = raw.includes(':') ? raw.slice(raw.lastIndexOf(':') + 1) : raw
    if (token.startsWith('text-') && !NON_COLOR_TEXT_TOKEN.test(token)) return true
  }
  return false
}

/**
 * Resolves the Uniwind `className` applied directly to RN `<Text>` inside `<Icon />`.
 * RN `<Text>` never inherits `color` from a parent `<View className="text-...">`, so semantic color classes
 * must land directly on `<Text>`. When an explicit `color` prop is supplied (e.g. tabBarIcon tint), it wins
 * via inline `style.color` and we avoid injecting a conflicting default `text-foreground`.
 */
export function resolveNativeIconClassName(className?: string, color?: string): string | undefined {
  if (color) return className
  if (!className?.trim()) return 'text-foreground'
  return hasTextColorClass(className) ? className : `text-foreground ${className}`
}
