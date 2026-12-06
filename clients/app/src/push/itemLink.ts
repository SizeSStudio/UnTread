// untread://item/<entity>:<id> from outside the App (S7-M3: the 「在 App 里打开」 button on an urgent Feishu card; the
// same landing as a tapped notification, push.ts tapRoute). Only the ref comes from the link. Plain TS (tests).
import { Ref } from '../../../../protocol/api/push.ts'

/** The ref a link handed the item page, or null. expo-router decodes the segment; a link that kept %3A still counts. */
export function linkRef(raw: unknown): string | null {
  if (typeof raw !== 'string') return null
  let s = raw
  if (s.includes('%')) { try { s = decodeURIComponent(s) } catch { return null } }
  return Ref.safeParse(s).success ? s : null
}

/**
 * What the item page does before it shows anything: wait until boot has read the stored pairing (a cold start from the
 * link renders before that), then an unpaired device goes to the pair screen instead of an empty card.
 */
export function itemGate(booted: boolean, paired: boolean): 'wait' | 'pair' | 'open' {
  if (paired) return 'open'
  return booted ? 'pair' : 'wait'
}

/** Where the pair screen goes once live: back to the card the link was for, else the main chat. */
export function afterPair(next: unknown): string {
  const ref = linkRef(next)
  return ref ? `/item/${encodeURIComponent(ref)}` : '/'
}
