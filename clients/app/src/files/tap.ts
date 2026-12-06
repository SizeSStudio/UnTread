// Pure single-tap vs double-tap disambiguator for ZoomImage: in annotation mode, waits ~240ms before firing
// onSingle so a double-tap zoom cancels the pending annotation point instead of dropping a stray dot.

export const TAP_DISAMBIGUATE_MS = 240

export interface TapTimers {
  now(): number
  set(fn: () => void, ms: number): ReturnType<typeof setTimeout>
  clear(id: ReturnType<typeof setTimeout>): void
}

const DEFAULT_TIMERS: TapTimers = {
  now: () => Date.now(),
  set: (fn, ms) => setTimeout(fn, ms),
  clear: (id) => clearTimeout(id),
}

export function createTapDisambiguator<T>(
  opts: {
    delayMs?: number
    timers?: TapTimers
    onDouble: () => void
    onSingle: (payload: T) => void
  },
) {
  const delayMs = opts.delayMs ?? TAP_DISAMBIGUATE_MS
  const timers = opts.timers ?? DEFAULT_TIMERS
  let lastTap = 0
  let pending: ReturnType<typeof setTimeout> | null = null

  const cancel = () => {
    if (pending !== null) {
      timers.clear(pending)
      pending = null
    }
  }

  return {
    /** Handle a completed non-drag tap. Pass `singlePayload = null` when annotation mode is off. */
    tap(singlePayload: T | null): 'double' | 'scheduled' | 'idle' {
      const now = timers.now()
      if (lastTap > 0 && now - lastTap <= delayMs) {
        lastTap = 0
        cancel()
        opts.onDouble()
        return 'double'
      }
      lastTap = now
      cancel()
      if (singlePayload === null) return 'idle'
      pending = timers.set(() => {
        pending = null
        lastTap = 0
        opts.onSingle(singlePayload)
      }, delayMs)
      return 'scheduled'
    },
    /** Cancel any pending single-tap (e.g. pinch/pan started, annotation exited, or component unmounted). */
    cancel(): void {
      cancel()
      lastTap = 0
    },
    hasPending(): boolean {
      return pending !== null
    },
  }
}
