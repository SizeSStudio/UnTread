// Pure AppState change handler for React Native foreground presence and connection recovery.
export function handleAppStateChange(
  nextState: string,
  targets: {
    foreground(on: boolean): void
    resumeForeground(): void
  },
): void {
  const active = nextState === 'active'
  targets.foreground(active)
  if (active) targets.resumeForeground()
}
