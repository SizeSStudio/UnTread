// Pure transient-state classification for ConnBanner blip debounce: avoids layout jumps on brief foreground resumes
// while keeping offline / terminal states immediate.
import type { ConnState } from '../../../shared/src/conn/machine.ts'

export const CONN_BLIP_DEBOUNCE_MS = 1500

const TRANSIENT_STATES = new Set<ConnState['s']>(['connecting', 'handshake', 'auth', 'sync'])

/** Whether this connection state is a short transient step (and not a known hub-offline condition). */
export function isTransientConnState(s: ConnState['s'], away: boolean): boolean {
  return !away && TRANSIENT_STATES.has(s)
}

/**
 * Only suppress transient banners after we've already reached a live session (e.g. quick app resume / network blip).
 * Terminal states (auth_failed, pair_failed), explicit retry countdowns, and hub-offline states always show at once.
 */
export function shouldDebounceConnBanner(s: ConnState['s'], away: boolean, hasBeenLive: boolean): boolean {
  return hasBeenLive && isTransientConnState(s, away)
}
