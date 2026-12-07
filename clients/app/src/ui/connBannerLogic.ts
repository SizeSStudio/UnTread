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

/**
 * True when the user is already on an onboarding/pairing route (/pair or /setup),
 * where showing a top "还没配对 [去配对]" banner is redundant.
 */
export function isPairingRoute(pathname: string | null | undefined): boolean {
  if (!pathname) return false
  const clean = pathname.split(/[?#]/, 1)[0]!.replace(/\/+$/, '') || '/'
  return clean === '/pair' || clean.startsWith('/pair/') || clean === '/setup' || clean.startsWith('/setup/')
}

/**
 * Hides only the generic unpaired ("还没配对 [去配对]") prompt on /pair and /setup.
 * Real error states (pair_failed, auth_failed), offline alerts, and retry states remain visible.
 */
export function shouldHideUnpairedBanner(
  s: ConnState['s'],
  away: boolean,
  pathname: string | null | undefined,
): boolean {
  if (away) return false
  return (s === 'idle' || s === 'stopped') && isPairingRoute(pathname)
}
