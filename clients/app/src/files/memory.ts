// In-memory FileCache: `personal` content on the phone (never on disk) and the web build. Images get data: URIs made
// from the pulled bytes, never a URL the page would fetch.
import type { CacheMeta, FileCache } from '../../../shared/src/files/pull.ts'

export type DeviceCache = FileCache & { uriOf: (meta: CacheMeta, bytes: Uint8Array) => string }

const MAX_BYTES = 48 * 1024 * 1024

function b64(bytes: Uint8Array): string {
  let s = ''
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000))
  return btoa(s)
}

export function memoryCache(): DeviceCache {
  const bytes = new Map<string, Uint8Array>()
  const index = new Map<string, CacheMeta>()
  const evict = () => {
    let total = 0
    for (const b of bytes.values()) total += b.length
    for (const k of bytes.keys()) {
      if (total <= MAX_BYTES) break
      total -= bytes.get(k)!.length
      bytes.delete(k)
    }
  }
  return {
    read: async (sha) => bytes.get(sha) ?? null,
    write: async (meta, b) => { bytes.delete(meta.sha); bytes.set(meta.sha, b); evict() },
    lookup: async (key) => index.get(key) ?? null,
    remember: async (key, meta) => { index.set(key, meta) },
    uriOf: (meta, b) => `data:${meta.mime};base64,${b64(b)}`,
  }
}
