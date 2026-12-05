// The device's copy of files I've viewed (08 §触6.4 「看文件」, and its exception to 「不落盘」): bytes by sha in the
// App's private cache directory, an index of which sha a path had last time, at most 200 MB and 14 days. Content
// from a `personal` conversation never touches the disk: it gets the memory cache (§触6.4 hard rule).
// "用浏览器打开" writes the page to cache/html/<sha>.html and hands it over FileProvider (read-only), cleared after
// 24 hours, as before.
import { Directory, File, Paths } from 'expo-file-system'
import type { CacheMeta, FileCache } from '../../../shared/src/files/pull.ts'
import { memoryCache, type DeviceCache } from './memory.ts'

const MAX_BYTES = 200 * 1024 * 1024
const MAX_AGE = 14 * 24 * 3600_000
const HTML_AGE = 24 * 3600_000
const SHA = /^[0-9a-f]{64}$/

type Index = { entries: Record<string, CacheMeta & { at: number }> }

const root = () => new Directory(Paths.cache, 'viewed')
const indexFile = () => new File(root(), 'index.json')
let index: Index | null = null

function load(): Index {
  if (index) return index
  try {
    const f = indexFile()
    index = f.exists ? (JSON.parse(f.textSync()) as Index) : { entries: {} }
    if (!index || typeof index.entries !== 'object') index = { entries: {} }
  } catch { index = { entries: {} } }
  return index
}

function save(): void {
  try {
    const d = root()
    if (!d.exists) d.create({ intermediates: true, idempotent: true })
    indexFile().write(JSON.stringify(load()))
  } catch { /* the bytes are still there; the index is rebuilt as files are opened again */ }
}

/** Oldest first past 14 days, then past 200 MB in total; sha files nothing points at go too. */
function prune(now = Date.now()): void {
  const idx = load()
  const keep = new Set<string>()
  const live = Object.entries(idx.entries).filter(([k, m]) => (now - m.at > MAX_AGE ? (delete idx.entries[k], false) : true))
  live.sort((a, b) => b[1].at - a[1].at)
  let total = 0
  for (const [k, m] of live) {
    if (keep.has(m.sha)) continue
    if (total + m.total > MAX_BYTES) { delete idx.entries[k]; continue }
    total += m.total
    keep.add(m.sha)
  }
  try {
    const d = root()
    if (!d.exists) return
    for (const f of d.list()) if (f instanceof File && SHA.test(f.name) && !keep.has(f.name)) f.delete()
  } catch { /* best effort */ }
  save()
}

const disk: FileCache = {
  async read(sha) {
    if (!SHA.test(sha)) return null
    try { const f = new File(root(), sha); return f.exists ? await f.bytes() : null } catch { return null }
  },
  async write(meta, bytes) {
    if (!SHA.test(meta.sha)) return
    const d = root()
    if (!d.exists) d.create({ intermediates: true, idempotent: true })
    const f = new File(d, meta.sha)
    if (!f.exists) f.create()
    f.write(bytes)
  },
  async lookup(key) { return load().entries[key] ?? null },
  async remember(key, meta) { load().entries[key] = { ...meta, at: Date.now() }; prune() },
}

const memory = memoryCache()

export function deviceCache(personal: boolean): DeviceCache {
  if (personal) return memory
  return {
    ...disk,
    // a file:// URI the Image component reads; nothing is decoded into JS memory
    uriOf: (meta) => new File(root(), meta.sha).uri,
  }
}

/** The secondary way out: the system browser, through FileProvider (read-only), the file cleared after a day. */
export async function openInBrowser(meta: CacheMeta, bytes: Uint8Array): Promise<{ ok: true } | { ok: false; error: string }> {
  if (!SHA.test(meta.sha)) return { ok: false, error: '不是一个有效的文件' }
  try {
    const dir = new Directory(Paths.cache, 'html')
    if (!dir.exists) dir.create({ intermediates: true, idempotent: true })
    const now = Date.now()
    for (const f of dir.list()) if (f instanceof File && now - (f.modificationTime ?? now) > HTML_AGE) f.delete()
    const f = new File(dir, `${meta.sha}.html`)
    if (!f.exists) { f.create(); f.write(bytes) }
    if (!(await f.canPreview({ mimeType: 'text/html' }))) return { ok: false, error: '这台手机上没有能打开网页文件的浏览器' }
    await f.preview({ mimeType: 'text/html' })
    return { ok: true }
  } catch (e) {
    return { ok: false, error: `没交给浏览器：${(e as Error).message}` }
  }
}
