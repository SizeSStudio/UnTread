// Pull a local file (or an agent's HTML blob) to the device, cached by sha (08 §触6.4 「看文件」). Pure TS with the
// connection and the cache injected, so node --test drives it. Every failure comes back as a sentence for the screen
// (too big, refused, missing, not connected, on another node), never as a silent empty page.
//
// Files: a len=0 probe gets the etag and, from /api/v1/local-file, the whole file's sha256; a cached copy with that
// sha is used as is. Images inside markdown go through /api/v1/local-image like the desktop (no sha there: the probe's
// etag is matched against what the index saw last time, and the sha is computed here). Offline, the last copy seen
// for that path is opened and marked as such.
import { sha256 } from '@noble/hashes/sha2.js'
import { bytesToHex } from '@noble/hashes/utils.js'
import { BLOB_CHUNK, LOCAL_HTML_MAX_BYTES, LOCAL_TEXT_MAX_BYTES, LocalFileErr, LocalFileRes } from '../../../../protocol/api/local-file.ts'
import { LOCAL_IMAGE_MAX_BYTES, LocalImageRes } from '../../../../protocol/api/local-image.ts'
import { HTML_MAX, pullBlob } from '../html/pull.ts'
import type { LocalFileKind } from './refs.ts'

export type Request = (method: 'GET', path: string, opts?: { query?: Record<string, string> }) => Promise<{ status: number; body?: unknown }>

export type CacheMeta = { sha: string; mime: string; kind: LocalFileKind; total: number; etag?: string; name: string }
/** The device's store: bytes by sha, plus which sha a path (or blob) had last time. */
export interface FileCache {
  read(sha: string): Promise<Uint8Array | null>
  write(meta: CacheMeta, bytes: Uint8Array): Promise<void>
  lookup(key: string): Promise<CacheMeta | null>
  remember(key: string, meta: CacheMeta): Promise<void>
}

export type Source =
  | { via: 'file'; path: string; task?: string }
  | { via: 'image'; path: string; task?: string }
  | { via: 'blob'; sha: string; name: string; size: number }

export type Pulled = { ok: true; bytes: Uint8Array; meta: CacheMeta; from: 'cache' | 'hub'; offline?: boolean }
export type PullFail = { ok: false; error: string; code?: 'remote_node' | 'offline' | 'too_big' | 'refused' | 'missing' | 'changed' | 'bad' }
export type PullResult = Pulled | PullFail

export type PullDeps = { request: Request; live: boolean; cache: FileCache; chunkBytes?: number }

export const cacheKey = (s: Source) => (s.via === 'blob' ? `blob:${s.sha}` : `${s.via}:${s.task ?? ''}:${s.path}`)

const mb = (n: number) => `${Math.round(n / 1024 / 1024)} MB`
const nameOf = (p: string) => p.slice(Math.max(p.lastIndexOf('/'), p.lastIndexOf('\\')) + 1)

function fromB64(s: string): Uint8Array {
  const bin = atob(s)
  const out = new Uint8Array(bin.length)
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i)
  return out
}

/** The hub's refusal as a sentence: its own words when it gave any, else by status. */
export function failOf(status: number, body: unknown, what = '文件'): PullFail {
  const e = LocalFileErr.safeParse(body)
  if (e.success && e.data.code === 'remote_node') return { ok: false, error: e.data.error, code: 'remote_node' }
  const said = e.success ? e.data.error : ''
  if (status === 413) return { ok: false, error: said || `${what}超过上限`, code: 'too_big' }
  if (status === 404) return { ok: false, error: said || `${what}不存在`, code: 'missing' }
  if (status === 403) return { ok: false, error: said ? `被挡下：${said}` : '被挡下：该路径受安全策略保护', code: 'refused' }
  if (status === 409) return { ok: false, error: said || `${what}读取中途变了，请重试`, code: 'changed' }
  return { ok: false, error: said || `主没给（${status}）`, code: 'bad' }
}

async function fromCache(d: PullDeps, key: string, offline: boolean): Promise<PullResult | null> {
  const meta = await d.cache.lookup(key)
  if (!meta) return null
  const bytes = await d.cache.read(meta.sha)
  return bytes ? { ok: true, bytes, meta, from: 'cache', ...(offline ? { offline: true } : {}) } : null
}

async function pullChunks(src: Extract<Source, { via: 'file' | 'image' }>, d: PullDeps): Promise<PullResult> {
  const endpoint = src.via === 'file' ? '/api/v1/local-file' : '/api/v1/local-image'
  const base: Record<string, string> = { path: src.path, ...(src.via === 'file' && src.task ? { task: src.task } : {}) }
  const ask = async (q: Record<string, string>) => {
    try { return await d.request('GET', endpoint, { query: { ...base, ...q } }) } catch { return null }
  }
  const parse = (body: unknown) => {
    if (src.via === 'file') return LocalFileRes.safeParse(body)
    const r = LocalImageRes.safeParse(body)
    return r.success ? { success: true as const, data: { ...r.data, kind: 'image' as const, sha256: undefined as string | undefined } } : r
  }

  const probe = await ask({ offset: '0', len: '0' })
  if (!probe) return { ok: false, error: '连接断了，没拉到；连上后再试', code: 'offline' }
  if (probe.status !== 200) return failOf(probe.status, probe.body, src.via === 'image' ? '图片' : '文件')
  const p = parse(probe.body)
  if (!p.success) return { ok: false, error: '主回的数据格式不对', code: 'bad' }
  const { etag, total, mime, kind } = p.data
  const cap = kind === 'html' ? LOCAL_HTML_MAX_BYTES : kind === 'image' ? LOCAL_IMAGE_MAX_BYTES : LOCAL_TEXT_MAX_BYTES
  if (total > cap) return { ok: false, error: `文件 ${mb(total)}，超过 ${mb(cap)} 上限`, code: 'too_big' }

  const key = cacheKey(src)
  const seen = await d.cache.lookup(key)
  const known = p.data.sha256 ?? (seen && seen.etag === etag ? seen.sha : undefined)
  if (known) {
    const bytes = await d.cache.read(known)
    if (bytes) {
      const meta: CacheMeta = { sha: known, mime, kind, total, etag, name: nameOf(src.path) }
      await d.cache.remember(key, meta)
      return { ok: true, bytes, meta, from: 'cache' }
    }
  }

  const chunk = String(Math.min(Math.max(1, d.chunkBytes ?? BLOB_CHUNK), BLOB_CHUNK))
  const all = new Uint8Array(total)
  let offset: number | null = 0, got = 0
  while (offset !== null && got < total) {
    const r = await ask({ offset: String(offset), len: chunk, if_match: etag })
    if (!r) return { ok: false, error: '连接断了，没拉完；连上后再试', code: 'offline' }
    if (r.status !== 200) return failOf(r.status, r.body)
    const b = parse(r.body)
    if (!b.success) return { ok: false, error: '主回的数据格式不对', code: 'bad' }
    if (b.data.etag !== etag || b.data.total !== total) return { ok: false, error: '文件读取中途变了，请重试', code: 'changed' }
    const bytes = fromB64(b.data.data_b64)
    if (got + bytes.length > total || (b.data.next_offset !== null && b.data.next_offset <= offset)) return { ok: false, error: '分片不对，没打开', code: 'bad' }
    all.set(bytes, got)
    got += bytes.length
    offset = b.data.next_offset
  }
  if (got !== total) return { ok: false, error: '没拉全，请重试', code: 'bad' }
  const sha = bytesToHex(sha256(all))
  if (p.data.sha256 && sha !== p.data.sha256) return { ok: false, error: '校验没过（文件中途变了），请重试', code: 'changed' }
  const meta: CacheMeta = { sha, mime, kind, total, etag, name: nameOf(src.path) }
  await d.cache.write(meta, all)
  await d.cache.remember(key, meta)
  return { ok: true, bytes: all, meta, from: 'hub' }
}

export async function pullLocal(src: Source, d: PullDeps): Promise<PullResult> {
  const key = cacheKey(src)
  if (!d.live) {
    const hit = await fromCache(d, key, true)
    return hit ?? { ok: false, error: '未连上主，这台上也没有缓存过', code: 'offline' }
  }
  if (src.via === 'blob') {
    // a blob's name is its sha: a cached copy is always the same bytes
    const hit = await fromCache(d, key, false)
    if (hit) return hit
    if (src.size > HTML_MAX) return { ok: false, error: `文件 ${mb(src.size)}，超过 ${mb(HTML_MAX)} 上限`, code: 'too_big' }
    let got: Awaited<ReturnType<typeof pullBlob>>
    try { got = await pullBlob(src.sha, HTML_MAX, { request: d.request, chunkBytes: d.chunkBytes }) } catch { return { ok: false, error: '连接断了，没拉到；连上后再试', code: 'offline' } }
    if (!got.ok) return { ok: false, error: got.error === '太大了' ? `超过 ${mb(HTML_MAX)} 上限` : got.error, code: got.error === '太大了' ? 'too_big' : 'bad' }
    if (bytesToHex(sha256(got.bytes)) !== src.sha) return { ok: false, error: '校验没过，没打开', code: 'bad' }
    const meta: CacheMeta = { sha: src.sha, mime: 'text/html', kind: 'html', total: got.bytes.length, name: src.name }
    await d.cache.write(meta, got.bytes)
    await d.cache.remember(key, meta)
    return { ok: true, bytes: got.bytes, meta, from: 'hub' }
  }
  return pullChunks(src, d)
}

/** UTF-8 text of what was pulled (markdown, HTML, txt); invalid sequences become U+FFFD rather than failing. */
export const textOf = (bytes: Uint8Array) => new TextDecoder('utf-8').decode(bytes)

/**
 * The WebView origin an HTML file gets: one stable https origin per file (its path, or a blob's sha), so its
 * localStorage survives closing and reopening and no two files share it. `.invalid` never resolves, so the page's own
 * relative URLs go nowhere; its absolute https resources (CDN chart libraries) load as in a desktop browser.
 */
export function htmlBaseUrl(src: Source): string {
  const key = src.via === 'blob' ? `blob:${src.sha}` : `path:${src.path}`
  const h = bytesToHex(sha256(new TextEncoder().encode(key))).slice(0, 24)
  return `https://f-${h}.untread.invalid/`
}
