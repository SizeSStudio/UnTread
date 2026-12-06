// Pull one file for a screen: cached by sha, offline from the cache, every failure as a sentence (shared files/pull.ts).
import { useCallback, useEffect, useState } from 'react'
import { pullLocal, type Pulled, type Source } from '../../../shared/src/files/pull.ts'
import { conn, useConn } from '../conn/client.ts'
import { deviceCache } from './cache'

export type FileState = { s: 'loading' } | { s: 'ok'; got: Pulled; uri: string } | { s: 'fail'; error: string; code?: string }

export function useFile(src: Source | null, personal: boolean): FileState & { retry: () => void } {
  const live = useConn().s === 'live'
  const [n, setN] = useState(0)
  const [st, setSt] = useState<FileState>({ s: 'loading' })
  const key = src ? JSON.stringify(src) : ''
  useEffect(() => {
    if (!src) { setSt({ s: 'fail', error: '不是能打开的文件' }); return }
    let gone = false
    setSt({ s: 'loading' })
    const cache = deviceCache(personal)
    pullLocal(src, { request: (m, p, o) => conn.request(m, p, o), live, cache }).then(
      (r) => {
        if (gone) return
        if (!r.ok) { setSt({ s: 'fail', error: r.error, code: r.code }); return }
        let uri = ''
        if (r.meta.kind === 'image') { try { uri = cache.uriOf(r.meta, r.bytes) } catch { /* shown as a failure below */ } }
        setSt(r.meta.kind === 'image' && !uri ? { s: 'fail', error: '图片存不下来，没法显示' } : { s: 'ok', got: r, uri })
      },
      (e: Error) => { if (!gone) setSt({ s: 'fail', error: `没打开：${e.message}` }) },
    )
    return () => { gone = true }
    // a reconnect retries a failure (and refreshes a copy opened offline)
  }, [key, personal, live, n])
  const retry = useCallback(() => setN((x) => x + 1), [])
  return { ...st, retry }
}
