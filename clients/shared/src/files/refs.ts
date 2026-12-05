// Which strings in an agent's reply are local files I can open in the app (08 §触6.4 「看文件」): absolute paths or
// local file:// URLs ending in .md/.markdown/.html/.htm/.txt or an image type, in a markdown link or image, inline
// code, or plain prose. Pure TS (node --test runs it). Only recognizes; reading goes through the hub's
// /api/v1/local-file and /api/v1/local-image, whose checks are the ones that count.

export type LocalFileKind = 'markdown' | 'html' | 'text' | 'image'
export type LocalFileRef = { path: string; kind: LocalFileKind; name: string }

const KIND_OF_EXT: Readonly<Record<string, LocalFileKind>> = {
  '.md': 'markdown', '.markdown': 'markdown', '.txt': 'text', '.html': 'html', '.htm': 'html',
  '.png': 'image', '.jpg': 'image', '.jpeg': 'image', '.webp': 'image', '.gif': 'image', '.svg': 'image',
}
const CTRL = /[\u0000-\u001f\u007f]/
const WIN_ABS = /^[A-Za-z]:[\\/]/

const baseName = (p: string) => p.slice(Math.max(p.lastIndexOf('/'), p.lastIndexOf('\\')) + 1)

export function kindOfPath(p: string): LocalFileKind | null {
  const base = baseName(p)
  const dot = base.lastIndexOf('.')
  return dot > 0 ? KIND_OF_EXT[base.slice(dot).toLowerCase()] ?? null : null
}

/** An absolute local path or `file://[localhost]/…` URL with a viewable extension; anything else is null. */
export function localFileRefOf(raw: string): LocalFileRef | null {
  const s = raw.trim()
  if (!s || s.length > 4096 || CTRL.test(s) || s.startsWith('//') || s.startsWith('\\\\')) return null
  let path: string
  if (/^file:\/\//i.test(s)) {
    let u: URL
    try { u = new URL(s) } catch { return null }
    if (u.hostname && u.hostname.toLowerCase() !== 'localhost') return null
    if (u.search || u.hash) return null
    try { path = decodeURIComponent(u.pathname) } catch { return null }
    if (/^\/[A-Za-z]:\//.test(path)) path = path.slice(1)
  } else if (s.startsWith('/') || WIN_ABS.test(s)) {
    // the web build's own routes are not files
    if (/^\/(?:api|assets|_expo)(?:\/|$)/i.test(s)) return null
    path = s
  } else return null
  if (!path || CTRL.test(path)) return null
  const kind = kindOfPath(path)
  return kind ? { path, kind, name: baseName(path) } : null
}

/**
 * A relative link or image inside a markdown file I'm reading, against that file's own path (`./a.png`, `img/a.png`,
 * `../b.md`). Absolute ones go through localFileRefOf; URLs with a scheme are not local and stay null.
 */
export function resolveAgainst(fromFile: string, href: string): LocalFileRef | null {
  const s = href.trim()
  if (!s || CTRL.test(s)) return null
  if (s.startsWith('/') || WIN_ABS.test(s) || /^file:/i.test(s)) return localFileRefOf(s)
  if (/^[a-z][a-z0-9+.-]*:/i.test(s) || s.startsWith('//') || s.startsWith('#')) return null
  let rel = s.replace(/[?#].*$/, '')
  try { rel = decodeURIComponent(rel) } catch { /* keep as written */ }
  const win = WIN_ABS.test(fromFile)
  const sep = win ? /[\\/]/ : /\//
  const parts = fromFile.split(sep).slice(0, -1)
  for (const seg of rel.split(/[\\/]/)) {
    if (seg === '' || seg === '.') continue
    if (seg === '..') { if (parts.length > 1) parts.pop(); continue }
    parts.push(seg)
  }
  const joined = win ? parts.join('\\') : parts.join('/') || '/'
  return localFileRefOf(joined)
}

export type TextPiece = { text: string } | { text: string; ref: LocalFileRef }

// an absolute path in prose: starts after a space, an opening bracket/quote or the line start, stops at whitespace,
// quotes, brackets and CJK punctuation; trailing ASCII punctuation is not part of it
const PATH_IN_TEXT = /(^|[\s(（「『“"'`：:，,])((?:file:\/\/)?\/[^\s"'`<>()（）「」『』“”，。；：！？、]+)/g

/** Splits prose so the viewable absolute paths in it can be tapped; other text is left as written. */
export function splitLocalPaths(text: string): TextPiece[] {
  if (!text.includes('/')) return [{ text }]
  const out: TextPiece[] = []
  let last = 0
  PATH_IN_TEXT.lastIndex = 0
  for (let m; (m = PATH_IN_TEXT.exec(text)); ) {
    let cand = m[2]!
    const trail = /[.,;:!?]+$/.exec(cand)
    if (trail) cand = cand.slice(0, -trail[0].length)
    const ref = localFileRefOf(cand)
    if (!ref) continue
    const start = m.index + m[1]!.length
    if (start > last) out.push({ text: text.slice(last, start) })
    out.push({ text: cand, ref })
    last = start + cand.length
    PATH_IN_TEXT.lastIndex = last
  }
  if (last < text.length) out.push({ text: text.slice(last) })
  return out.length ? out : [{ text }]
}

/** Paths a tool call names (`file_path`, `path`, `filename`, `output`), for a 查看 button on its row. */
export function toolFileRefs(args: unknown): LocalFileRef[] {
  if (!args || typeof args !== 'object') return []
  const a = args as Record<string, unknown>
  const out: LocalFileRef[] = []
  for (const k of ['file_path', 'path', 'filename', 'output', 'notebook_path']) {
    const v = a[k]
    const ref = typeof v === 'string' ? localFileRefOf(v) : null
    if (ref && !out.some((r) => r.path === ref.path)) out.push(ref)
  }
  return out
}
