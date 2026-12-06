// Pure deduplication for Android notification tap responses: prevents getLastNotificationResponseAsync() from
// re-triggering navigation on root layout remounts or double-firing alongside the live response listener.

export interface NotificationResponseLike {
  actionIdentifier?: string | null
  notification?: {
    date?: number | null
    request?: {
      identifier?: string | null
      content?: {
        data?: unknown
      } | null
    } | null
  } | null
}

export function responseKeyOf(r: NotificationResponseLike | null | undefined): string | null {
  if (!r || !r.notification?.request) return null
  const id = typeof r.notification.request.identifier === 'string' ? r.notification.request.identifier.trim() : ''
  const action = typeof r.actionIdentifier === 'string' ? r.actionIdentifier : ''
  const date = typeof r.notification.date === 'number' && Number.isFinite(r.notification.date) ? String(r.notification.date) : ''
  if (id) return `${id}:${action}:${date}`
  const data = r.notification.request.content?.data
  if (data && typeof data === 'object') {
    const rec = data as Record<string, unknown>
    const pushId = typeof rec.push_id === 'string' ? rec.push_id.trim() : ''
    const ref = typeof rec.ref === 'string' ? rec.ref.trim() : ''
    if (pushId || ref) return `data:${pushId}:${ref}:${action}:${date}`
  }
  return null
}

/** Returns true the first time a response key is seen, false on duplicates; bounded FIFO to avoid unbounded growth. */
export function createResponseDeduper(maxEntries = 64) {
  const seen = new Set<string>()
  return {
    claim(r: NotificationResponseLike | null | undefined): boolean {
      const key = responseKeyOf(r)
      if (!key) return true
      if (seen.has(key)) return false
      seen.add(key)
      if (seen.size > maxEntries) {
        const oldest = seen.values().next().value
        if (oldest !== undefined) seen.delete(oldest)
      }
      return true
    },
    has(key: string): boolean {
      return seen.has(key)
    },
    clear(): void {
      seen.clear()
    },
  }
}
