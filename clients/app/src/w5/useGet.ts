// A W5 read for a screen: GET once connected, again on reload() or when the key changes; same-key reloads keep the
// last good answer on screen while refreshing, and switching path/query clears stale entity data immediately.
import { useCallback, useEffect, useRef, useState } from 'react'
import type { z } from 'zod'
import { conn, useConn } from '../conn/client.ts'
import { getParsed } from './fetch.ts'

export type Get<T> = { data: T | null; error: string | null; loading: boolean; reload: () => void }

export function useGet<S extends z.ZodType>(
  path: string | null, schema: S, query?: Record<string, string | number | undefined | null>,
  onData?: (d: z.infer<S>) => void,
): Get<z.infer<S>> {
  const live = useConn().s === 'live'
  const resKey = path ? `${path}?${JSON.stringify(query ?? {})}` : null
  const [result, setResult] = useState<{ key: string | null; data: z.infer<S> | null; error: string | null }>({
    key: null, data: null, error: null,
  })
  const [loading, setLoading] = useState(false)
  const [n, setN] = useState(0)
  const cb = useRef(onData)
  cb.current = onData
  useEffect(() => {
    if (!path || !live) {
      setLoading(false)
      return
    }
    const key = resKey
    let gone = false
    setLoading(true)
    setResult((r) => (r.key === key ? { ...r, error: null } : { key, data: null, error: null }))
    void getParsed(conn, path, schema, query).then((r) => {
      if (gone) return
      setLoading(false)
      if (r.ok) {
        setResult({ key, data: r.data, error: null })
        cb.current?.(r.data)
      } else {
        setResult((prev) => (prev.key === key ? { ...prev, error: r.error } : { key, data: null, error: r.error }))
      }
    })
    return () => { gone = true; setLoading(false) }
    // schema and query are part of `resKey`
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [resKey, live, n])
  const reload = useCallback(() => setN((x) => x + 1), [])
  const fresh = resKey !== null && result.key === resKey
  const data = fresh ? result.data : null
  const error = fresh ? result.error : null
  return { data, error: path && !live && !data ? '连上主之后显示' : error, loading, reload }
}
