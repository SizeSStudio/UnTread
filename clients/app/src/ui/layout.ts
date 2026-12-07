// Responsive narrow-screen breakpoint shared by mobile chat header and assistant message layout (Issue #302).
// Pure TS so node --test imports it directly without React Native.
export const COMPACT_BREAKPOINT = 640

/** True on phones and narrow panes (< 640dp) where compact header stacking and full-width assistant prose apply. */
export function isCompactWidth(width: number): boolean {
  return width < COMPACT_BREAKPOINT
}
