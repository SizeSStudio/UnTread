// The app's web build (dev and tests only; the desktop is clients/web): memory only, and the browser via a blob URL.
import type { CacheMeta } from '../../../shared/src/files/pull.ts'
import { memoryCache, type DeviceCache } from './memory.ts'

const memory = memoryCache()
export function deviceCache(_personal: boolean): DeviceCache { return memory }

export async function openInBrowser(meta: CacheMeta, bytes: Uint8Array): Promise<{ ok: true } | { ok: false; error: string }> {
  const copy = new Uint8Array(bytes.length)
  copy.set(bytes)
  const url = URL.createObjectURL(new Blob([copy], { type: 'text/html' }))
  const w = window.open(url, '_blank', 'noopener')
  setTimeout(() => URL.revokeObjectURL(url), 60_000)
  return w || meta ? { ok: true } : { ok: false, error: '浏览器没打开新窗口' }
}
