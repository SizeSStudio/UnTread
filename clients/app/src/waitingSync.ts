// Prefetch open matters on live session boot so the top-bar 「等你 N」 badge matches /waiting immediately (Issue #302),
// plus pure helper for /waiting back button label (eliminates legacy single-char 「办」).
import { MattersRes } from '../../../protocol/api/ledgers.ts'
import type { Store } from '../../shared/src/store/store.ts'
import { getParsed, intoStore, type ReadConn } from './w5/fetch.ts'

export type PrefetchResult = { ok: true; count: number; seq: number } | { ok: false; error: string }

/**
 * Bootstrap delivers approvals and tasks, but open matters live under W5 GET /api/v1/matters.
 * Fetching open matters once the session reaches `live` hydrates `store`'s `matter` table before
 * the user opens /waiting or /ban, keeping the header 「等你 N」 badge consistent from the first screen.
 */
export async function prefetchOpenMatters(
  conn: ReadConn,
  store: Store,
  opts?: { cancelled?: () => boolean },
): Promise<PrefetchResult> {
  const r = await getParsed(conn, '/api/v1/matters', MattersRes, { status: 'open' })
  if (opts?.cancelled?.()) return { ok: false, error: 'cancelled' }
  if (!r.ok) return { ok: false, error: r.error }
  intoStore(store, 'matter', r.data.matters, r.data.seq)
  return { ok: true, count: r.data.matters.length, seq: r.data.seq }
}

/** Back button copy on /waiting: avoids legacy single-character 「办」. */
export function waitingBackLabel(canGoBack: boolean): '返回' | '办事' {
  return canGoBack ? '返回' : '办事'
}
