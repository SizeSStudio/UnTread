// Isolated ut-artifact:// custom protocol for in-app HTML previews and inline Generative UI widgets.
// Runs in an isolated origin (`ut-artifact://preview`) with NO preload, NO nodeIntegration, NO contextBridge,
// and NEVER satisfies `fromApp()` in main.ts. Supports per-artifact live network toggling (enabled by default
// so CDN libraries like Chart.js/D3, remote images, fonts, and API fetches work cleanly inside artifacts).
import { randomBytes } from 'node:crypto'
import { rmSync } from 'node:fs'
import { lstat, mkdir, readdir, readFile, realpath, rm, writeFile } from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import type { StageArtifactSiteReq, StageArtifactWidgetReq, StagedArtifact } from '../shared/src/bridge.ts'

export const ARTIFACT_SCHEME = 'ut-artifact'
export const ARTIFACT_HOST = 'preview'
export const ARTIFACT_ORIGIN = `${ARTIFACT_SCHEME}://${ARTIFACT_HOST}`
export const ARTIFACT_DIR_NAME = 'ut-artifacts'

export const ARTIFACT_SCHEME_PRIVILEGE = {
  scheme: ARTIFACT_SCHEME,
  privileges: { standard: true, secure: true, supportFetchAPI: true },
} as const

export const ARTIFACT_MAX_FILE_BYTES = 20 * 1024 * 1024 // 20 MiB per file
export const ARTIFACT_MAX_SITE_BYTES = 50 * 1024 * 1024 // 50 MiB total per staged site
export const ARTIFACT_MAX_SITE_FILES = 500
export const ARTIFACT_MAX_WIDGET_BYTES = 2 * 1024 * 1024 // 2 MiB widget HTML fragment
export const ARTIFACT_MAX_ENTRIES = 128
export const ARTIFACT_STALE_AGE_MS = 24 * 60 * 60 * 1000

const TOKEN_RE = /^[0-9a-f]{32}$/
const CSS_VAR_NAME_RE = /^--[A-Za-z0-9_-]{1,64}$/
const UNSAFE_CSS_VALUE_RE = /[;{}<>\\\r\n\0]|\/\*|\*\/|url\s*\(/i
const SAFE_MIME_RE = /^[a-z0-9][a-z0-9!#$&^_.+-]{0,63}\/[a-z0-9][a-z0-9!#$&^_.+-]{0,63}(?:;\s*charset=[a-z0-9._-]+)?$/i

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.htm': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.cjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.map': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.gif': 'image/gif',
  '.webp': 'image/webp',
  '.avif': 'image/avif',
  '.ico': 'image/x-icon',
  '.woff': 'font/woff',
  '.woff2': 'font/woff2',
  '.ttf': 'font/ttf',
  '.otf': 'font/otf',
  '.wasm': 'application/wasm',
  '.txt': 'text/plain; charset=utf-8',
  '.md': 'text/markdown; charset=utf-8',
  '.csv': 'text/csv; charset=utf-8',
  '.xml': 'application/xml; charset=utf-8',
  '.mp3': 'audio/mpeg',
  '.wav': 'audio/wav',
  '.mp4': 'video/mp4',
  '.webm': 'video/webm',
  '.pdf': 'application/pdf',
}

export const ARTIFACT_OFFLINE_CSP =
  "default-src 'self' 'unsafe-inline' 'unsafe-eval' data: blob:; connect-src 'none'; img-src 'self' data: blob:; object-src 'none'"

export const ARTIFACT_ONLINE_CSP = [
  "default-src 'self' https: http: data: blob: 'unsafe-inline' 'unsafe-eval'",
  "script-src 'self' https: http: data: blob: 'unsafe-inline' 'unsafe-eval'",
  "style-src 'self' https: http: data: blob: 'unsafe-inline'",
  "img-src 'self' https: http: data: blob:",
  "font-src 'self' https: http: data: blob:",
  "connect-src 'self' https: http: wss: ws: data: blob:",
  "media-src 'self' https: http: data: blob:",
  "frame-src 'self' https: http: data: blob:",
  "object-src 'none'",
].join('; ')

export function buildArtifactCsp(allowNetwork: boolean): string {
  return allowNetwork ? ARTIFACT_ONLINE_CSP : ARTIFACT_OFFLINE_CSP
}

export function mimeForArtifactPath(relPath: string): string {
  const ext = path.extname(relPath).toLowerCase()
  return MIME[ext] ?? 'application/octet-stream'
}

function sanitizeMime(raw: string | undefined): string | null {
  if (typeof raw !== 'string') return null
  const trimmed = raw.trim()
  if (!trimmed || trimmed.length > 128 || !SAFE_MIME_RE.test(trimmed)) return null
  return trimmed
}

/** Validate a strict relative POSIX artifact file path (rejects `..`, `.`, leading `/`, `\0`, drive prefixes, control chars). */
export function validateRelativeArtifactPath(raw: string): string {
  if (typeof raw !== 'string') throw new Error('invalid artifact path')
  if (!raw || raw.length > 512 || raw.includes('\0') || /[\x00-\x1f\x7f]/.test(raw)) {
    throw new Error('invalid artifact path')
  }
  if (raw.startsWith('/') || raw.startsWith('\\') || /^[A-Za-z]:/.test(raw)) {
    throw new Error('artifact path must be relative')
  }
  const parts = raw.replace(/\\/g, '/').split('/')
  if (parts.length > 24) throw new Error('artifact path too deep')
  for (const seg of parts) {
    if (!seg || seg === '.' || seg === '..') {
      throw new Error(`unsafe artifact path segment: ${raw}`)
    }
  }
  return parts.join('/')
}

/** Extract the 32-hex artifact token from a `ut-artifact://preview/<token>/...` URL, or null. */
export function tokenFromArtifactUrl(rawUrl: string | null | undefined): string | null {
  if (typeof rawUrl !== 'string' || !rawUrl) return null
  let u: URL
  try { u = new URL(rawUrl) } catch { return null }
  if (u.protocol !== `${ARTIFACT_SCHEME}:` || u.host !== ARTIFACT_HOST) return null
  const trimmed = u.pathname.replace(/^\/+/, '')
  const idx = trimmed.indexOf('/')
  const tok = idx === -1 ? trimmed : trimmed.slice(0, idx)
  return TOKEN_RE.test(tok) ? tok : null
}

/** Verify `dir` is a real directory owned by us (never a symlink in a shared /tmp); create it 0700 if missing. */
async function safeDir(dir: string, create: boolean): Promise<string | null> {
  if (create) {
    try { await mkdir(dir, { recursive: true, mode: 0o700 }) } catch { return null }
  }
  let st
  try { st = await lstat(dir) } catch { return null }
  if (!st.isDirectory() || st.isSymbolicLink()) return null
  if (typeof process.getuid === 'function' && st.uid !== process.getuid()) return null
  try { return await realpath(dir) } catch { return null }
}

const SVG_PALETTE_RULES = [
  ['blue', '1'],
  ['teal', '2'],
  ['amber', '3'],
  ['red', '4'],
  ['purple', '5'],
  ['gray', '6'],
]
  .map(([name, n]) => {
    const c = `var(--color-series-${n})`
    return [
      `svg .c-${name}>rect,svg .c-${name}>circle,svg .c-${name}>ellipse,svg rect.c-${name},svg circle.c-${name}{fill:color-mix(in oklab,${c} 16%,var(--color-background-primary));stroke:${c};stroke-width:1}`,
      `svg .c-${name}>.t,svg .c-${name}>.th,svg .c-${name}>.ts{fill:color-mix(in oklab,${c} 70%,var(--color-text-primary))}`,
    ].join('\n')
  })
  .join('\n')

const WIDGET_BASE_STYLE = `
*{box-sizing:border-box}
html,body{margin:0;padding:0;background:transparent;overflow-x:hidden}
body{color:var(--color-text-primary);font:14px/1.5 var(--font-sans)}
#ut-widget-root{display:flow-root;width:100%;padding:2px 0;overflow-wrap:anywhere}
:root{
  --font-sans:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,system-ui,sans-serif;
  --font-mono:ui-monospace,SFMono-Regular,Menlo,Monaco,Consolas,monospace;
  --border-radius-md:6px;
  --border-radius-lg:10px;
  --border-radius-xl:14px;
  --color-text-primary:#111827;
  --color-text-secondary:#4b5563;
  --color-text-tertiary:#6b7280;
  --color-background-primary:#ffffff;
  --color-background-secondary:#f3f4f6;
  --color-border-primary:#d1d5db;
  --color-border-secondary:#e5e7eb;
  --color-border-tertiary:#eef0f3;
  --color-text-info:#2563eb;
  --color-text-success:#059669;
  --color-text-warning:#d97706;
  --color-text-danger:#dc2626;
  --color-background-info:color-mix(in oklab,var(--color-text-info) 14%,transparent);
  --color-background-success:color-mix(in oklab,var(--color-text-success) 14%,transparent);
  --color-background-warning:color-mix(in oklab,var(--color-text-warning) 14%,transparent);
  --color-background-danger:color-mix(in oklab,var(--color-text-danger) 14%,transparent);
  --color-series-1:#2f6fdf;
  --color-series-2:#159a7a;
  --color-series-3:#d98a10;
  --color-series-4:#d2453b;
  --color-series-5:#7a5bd6;
  --color-series-6:#6b7280;
}
@media (prefers-color-scheme:dark){
  :root:not([data-theme="light"]){
    --color-text-primary:#f3f4f6;
    --color-text-secondary:#9ca3af;
    --color-text-tertiary:#6b7280;
    --color-background-primary:#0e1115;
    --color-background-secondary:#161b22;
    --color-border-primary:#30363d;
    --color-border-secondary:#262c34;
    --color-border-tertiary:#1f242c;
    --color-text-info:#6ea2ff;
    --color-text-success:#3cc9a4;
    --color-text-warning:#f0b143;
    --color-text-danger:#f0776d;
    --color-series-1:#6ea2ff;
    --color-series-2:#3cc9a4;
    --color-series-3:#f0b143;
    --color-series-4:#f0776d;
    --color-series-5:#a891f5;
    --color-series-6:#9ca3af;
  }
}
:root[data-theme="dark"]{
  color-scheme:dark;
  --color-text-primary:#f3f4f6;
  --color-text-secondary:#9ca3af;
  --color-text-tertiary:#6b7280;
  --color-background-primary:#0e1115;
  --color-background-secondary:#161b22;
  --color-border-primary:#30363d;
  --color-border-secondary:#262c34;
  --color-border-tertiary:#1f242c;
  --color-text-info:#6ea2ff;
  --color-text-success:#3cc9a4;
  --color-text-warning:#f0b143;
  --color-text-danger:#f0776d;
  --color-series-1:#6ea2ff;
  --color-series-2:#3cc9a4;
  --color-series-3:#f0b143;
  --color-series-4:#f0776d;
  --color-series-5:#a891f5;
  --color-series-6:#9ca3af;
}
:root[data-theme="light"]{color-scheme:light}
h1,h2,h3,h4{margin:0 0 8px;font-weight:500;line-height:1.3}
h1{font-size:20px}h2{font-size:16px}h3,h4{font-size:14px}
p{margin:0 0 8px}
table{border-collapse:collapse;width:100%;font-size:13px}
th,td{padding:5px 8px;text-align:left;border-bottom:1px solid var(--color-border-tertiary)}
th{font-weight:500;color:var(--color-text-secondary)}
button,select,input{font:inherit;color:inherit}
button{background:transparent;border:1px solid var(--color-border-secondary);border-radius:var(--border-radius-md);padding:4px 10px;cursor:pointer}
button:hover{background:var(--color-background-secondary)}
input[type=range]{accent-color:var(--color-series-1)}
svg{max-width:100%;height:auto}
svg .t{font:14px var(--font-sans);fill:var(--color-text-primary)}
svg .ts{font:12px var(--font-sans);fill:var(--color-text-secondary)}
svg .th{font:500 14px var(--font-sans);fill:var(--color-text-primary)}
svg .box{fill:var(--color-background-secondary);stroke:var(--color-border-secondary)}
svg .arr{stroke:var(--color-text-tertiary);stroke-width:1.5;fill:none}
svg .leader{stroke:var(--color-text-tertiary);stroke-width:.5;stroke-dasharray:4 3;fill:none}
${SVG_PALETTE_RULES}
@media (prefers-reduced-motion:reduce){*{animation:none!important;transition:none!important}}
`.trim()

function sanitizeThemeVars(vars: Record<string, string> | undefined): string {
  if (!vars || typeof vars !== 'object') return ''
  const decls: string[] = []
  for (const [k, v] of Object.entries(vars)) {
    if (!CSS_VAR_NAME_RE.test(k) || typeof v !== 'string') continue
    const clean = v.trim()
    if (!clean || clean.length > 256 || UNSAFE_CSS_VALUE_RE.test(clean)) continue
    decls.push(`${k}:${clean};`)
  }
  return decls.length > 0 ? `:root{${decls.join('')}}` : ''
}

function buildWidgetRuntimeScript(id: string): string {
  const safeId = JSON.stringify(id).replaceAll('<', '\\u003c')
  return `(() => {
  const id = ${safeId};
  window.sendPrompt = (text) => {
    parent.postMessage({ type: "ut:widget-prompt", id, text: String(text) }, "*");
  };
  let lastHeight = -1;
  function reportHeight() {
    const root = document.getElementById("ut-widget-root") || document.body;
    if (!root) return;
    const rectH = root.getBoundingClientRect ? root.getBoundingClientRect().height : 0;
    const scrollH = root.scrollHeight || 0;
    const height = Math.max(0, Math.ceil(Math.max(rectH, scrollH)));
    if (height !== lastHeight) {
      lastHeight = height;
      parent.postMessage({ type: "ut:widget-height", id, height }, "*");
    }
  }
  function attach() {
    const root = document.getElementById("ut-widget-root") || document.body;
    if (!root) return;
    if (typeof ResizeObserver === "function") {
      new ResizeObserver(reportHeight).observe(root);
    }
    reportHeight();
  }
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", attach, { once: true });
  } else {
    attach();
  }
  window.addEventListener("load", reportHeight);
  window.addEventListener("message", (ev) => {
    if (ev.source !== parent || !ev.data || typeof ev.data !== "object") return;
    if (ev.data.type === "ut:widget-theme") {
      const el = document.documentElement;
      if (ev.data.theme === "dark" || ev.data.theme === "light") {
        el.dataset.theme = ev.data.theme;
        el.style.colorScheme = ev.data.theme;
      }
      if (ev.data.themeVars && typeof ev.data.themeVars === "object") {
        for (const [k, v] of Object.entries(ev.data.themeVars)) {
          if (/^--[A-Za-z0-9_-]{1,64}$/.test(k) && typeof v === "string" && v.length <= 256) {
            el.style.setProperty(k, v);
          }
        }
      }
    }
  });
})();`
}

/** Wrap an HTML/SVG widget fragment into a responsive UnTread host document with theme variables, ResizeObserver height reporting, and window.sendPrompt. */
export function buildWidgetDocument(opts: {
  id: string
  html: string
  themeVars?: Record<string, string>
  theme?: 'light' | 'dark'
}): string {
  const customVarsCss = sanitizeThemeVars(opts.themeVars)
  const styleBlock = `<style>${WIDGET_BASE_STYLE}${customVarsCss ? '\n' + customVarsCss : ''}</style>`
  const scriptBlock = `<script>${buildWidgetRuntimeScript(opts.id)}</script>`
  const themeAttr = opts.theme === 'dark' || opts.theme === 'light' ? ` data-theme="${opts.theme}"` : ''

  // If the caller already supplied a complete HTML document, inject theme vars & runtime cleanly into <head>.
  if (/^\s*(?:<!doctype\s+html|<html\b)/i.test(opts.html)) {
    const inject = `${styleBlock}\n${scriptBlock}\n`
    if (/<head\b[^>]*>/i.test(opts.html)) {
      return opts.html.replace(/<head\b[^>]*>/i, (m) => `${m}\n${inject}`)
    }
    return `${inject}${opts.html}`
  }

  return [
    '<!doctype html>',
    `<html lang="zh-CN"${themeAttr}>`,
    '<head>',
    '<meta charset="utf-8">',
    '<meta name="viewport" content="width=device-width,initial-scale=1">',
    '<meta name="referrer" content="no-referrer">',
    styleBlock,
    scriptBlock,
    '</head>',
    `<body><div id="ut-widget-root">${opts.html}</div></body>`,
    '</html>',
  ].join('\n')
}

export type StagedEntry = {
  token: string
  id: string
  kind: 'site' | 'widget'
  version?: number | string
  entry: string
  dir: string
  realDir: string
  allowNetwork: boolean
  mimes: Map<string, string>
  createdAt: number
}

export type ArtifactStageStoreOpts = {
  baseDir?: string
  maxFileBytes?: number
  maxSiteBytes?: number
  maxFiles?: number
  maxWidgetBytes?: number
  maxEntries?: number
}

export class ArtifactStageStore {
  #baseDir: string
  #maxFileBytes: number
  #maxSiteBytes: number
  #maxFiles: number
  #maxWidgetBytes: number
  #maxEntries: number
  #entries = new Map<string, StagedEntry>()

  constructor(opts: ArtifactStageStoreOpts = {}) {
    this.#baseDir = opts.baseDir ?? path.join(os.tmpdir(), ARTIFACT_DIR_NAME)
    this.#maxFileBytes = opts.maxFileBytes ?? ARTIFACT_MAX_FILE_BYTES
    this.#maxSiteBytes = opts.maxSiteBytes ?? ARTIFACT_MAX_SITE_BYTES
    this.#maxFiles = opts.maxFiles ?? ARTIFACT_MAX_SITE_FILES
    this.#maxWidgetBytes = opts.maxWidgetBytes ?? ARTIFACT_MAX_WIDGET_BYTES
    this.#maxEntries = opts.maxEntries ?? ARTIFACT_MAX_ENTRIES
  }

  get baseDir(): string {
    return this.#baseDir
  }

  get size(): number {
    return this.#entries.size
  }

  get(token: string): Readonly<StagedEntry> | undefined {
    if (!TOKEN_RE.test(token)) return undefined
    return this.#entries.get(token)
  }

  isNetworkAllowed(token: string): boolean {
    if (!TOKEN_RE.test(token)) return false
    return this.#entries.get(token)?.allowNetwork === true
  }

  hasAnyNetworkEnabled(): boolean {
    for (const entry of this.#entries.values()) {
      if (entry.allowNetwork) return true
    }
    return false
  }

  setNetwork(token: string, allowNetwork: boolean): boolean {
    if (!TOKEN_RE.test(token)) return false
    const entry = this.#entries.get(token)
    if (!entry) return false
    entry.allowNetwork = Boolean(allowNetwork)
    return true
  }

  revoke(token: string): boolean {
    if (!TOKEN_RE.test(token)) return false
    const entry = this.#entries.get(token)
    if (!entry) return false
    this.#entries.delete(token)
    try { rmSync(entry.dir, { recursive: true, force: true }) } catch { /* ignore */ }
    return true
  }

  cleanup(): void {
    for (const token of [...this.#entries.keys()]) {
      this.revoke(token)
    }
  }

  #evictIfNeeded(): void {
    while (this.#entries.size > this.#maxEntries) {
      const oldest = this.#entries.keys().next().value
      if (!oldest) break
      this.revoke(oldest)
    }
  }

  async #writeStagedFiles(
    files: Array<{ rel: string; buf: Buffer; mime: string | null }>,
  ): Promise<{ token: string; tokenDir: string; realTokenDir: string; mimes: Map<string, string> }> {
    const realBase = await safeDir(this.#baseDir, true)
    if (!realBase) throw new Error('artifact staging directory unavailable or unsafe')

    const token = randomBytes(16).toString('hex')
    const tokenDir = path.join(realBase, token)
    if (!tokenDir.startsWith(realBase + path.sep)) throw new Error('unsafe artifact token dir')

    await mkdir(tokenDir, { mode: 0o700 })
    const st = await lstat(tokenDir)
    if (!st.isDirectory() || st.isSymbolicLink()) {
      await rm(tokenDir, { recursive: true, force: true }).catch(() => {})
      throw new Error('artifact token directory is not a regular directory')
    }
    const realTokenDir = await realpath(tokenDir)
    const mimes = new Map<string, string>()

    try {
      for (const f of files) {
        const dest = path.resolve(realTokenDir, f.rel)
        if (!dest.startsWith(realTokenDir + path.sep)) {
          throw new Error(`artifact file escapes staging dir: ${f.rel}`)
        }
        // Create nested parent directories step-by-step, ensuring none is a symlink.
        const segs = f.rel.split('/')
        let cur = realTokenDir
        for (let i = 0; i < segs.length - 1; i++) {
          cur = path.join(cur, segs[i]!)
          try {
            const dstSt = await lstat(cur)
            if (dstSt.isSymbolicLink() || !dstSt.isDirectory()) {
              throw new Error(`unsafe parent directory: ${f.rel}`)
            }
          } catch (e) {
            if ((e as NodeJS.ErrnoException)?.code === 'ENOENT') {
              await mkdir(cur, { mode: 0o700 })
            } else {
              throw e
            }
          }
        }
        await writeFile(dest, f.buf, { flag: 'wx', mode: 0o600 })
        if (f.mime) mimes.set(f.rel, f.mime)
      }
      return { token, tokenDir, realTokenDir, mimes }
    } catch (e) {
      await rm(tokenDir, { recursive: true, force: true }).catch(() => {})
      throw e
    }
  }

  async stageSite(req: StageArtifactSiteReq): Promise<StagedArtifact> {
    if (!req || typeof req !== 'object') throw new Error('invalid stageSite request')
    const id = typeof req.id === 'string' ? req.id.trim() : ''
    if (!id || id.length > 200) throw new Error('invalid artifact id')
    if (!Array.isArray(req.files) || req.files.length === 0) throw new Error('artifact site requires at least one file')
    if (req.files.length > this.#maxFiles) throw new Error(`artifact site exceeds max file count (${this.#maxFiles})`)

    const prepared: Array<{ rel: string; buf: Buffer; mime: string | null }> = []
    const seen = new Set<string>()
    let totalBytes = 0

    for (const file of req.files) {
      if (!file || typeof file !== 'object') throw new Error('invalid artifact file entry')
      const rel = validateRelativeArtifactPath(file.path)
      if (seen.has(rel)) throw new Error(`duplicate artifact file path: ${rel}`)
      seen.add(rel)

      let buf: Buffer
      if (file.bytes instanceof Uint8Array || ArrayBuffer.isView(file.bytes)) {
        const view = file.bytes as ArrayBufferView
        buf = Buffer.from(view.buffer, view.byteOffset, view.byteLength)
      } else if (typeof file.base64 === 'string') {
        buf = Buffer.from(file.base64, 'base64')
      } else {
        throw new Error(`artifact file missing bytes/base64: ${rel}`)
      }

      if (buf.byteLength > this.#maxFileBytes) {
        throw new Error(`artifact file exceeds max size: ${rel}`)
      }
      totalBytes += buf.byteLength
      if (totalBytes > this.#maxSiteBytes) {
        throw new Error('artifact site exceeds max total size')
      }
      prepared.push({ rel, buf, mime: sanitizeMime(file.mime) })
    }

    let entry: string
    if (typeof req.entry === 'string' && req.entry.length > 0) {
      entry = validateRelativeArtifactPath(req.entry)
    } else if (seen.has('index.html')) {
      entry = 'index.html'
    } else {
      const firstHtml = prepared.find((f) => /\.html?$/i.test(f.rel))
      entry = firstHtml ? firstHtml.rel : prepared[0]!.rel
    }
    if (!seen.has(entry)) {
      throw new Error(`artifact entry not found in staged files: ${entry}`)
    }

    const allowNetwork = req.allowNetwork !== false
    const { token, tokenDir, realTokenDir, mimes } = await this.#writeStagedFiles(prepared)
    this.#entries.set(token, {
      token,
      id,
      kind: 'site',
      version: req.version,
      entry,
      dir: tokenDir,
      realDir: realTokenDir,
      allowNetwork,
      mimes,
      createdAt: Date.now(),
    })
    this.#evictIfNeeded()
    return {
      token,
      url: `${ARTIFACT_ORIGIN}/${token}/${entry}`,
      origin: ARTIFACT_ORIGIN,
      allowNetwork,
    }
  }

  async stageWidget(req: StageArtifactWidgetReq): Promise<StagedArtifact> {
    if (!req || typeof req !== 'object') throw new Error('invalid stageWidget request')
    const id = typeof req.id === 'string' ? req.id.trim() : ''
    if (!id || id.length > 200) throw new Error('invalid widget id')
    if (typeof req.html !== 'string' || !req.html.trim()) throw new Error('widget html is required')
    if (Buffer.byteLength(req.html, 'utf8') > this.#maxWidgetBytes) {
      throw new Error('widget html exceeds max size')
    }

    const doc = buildWidgetDocument({
      id,
      html: req.html,
      themeVars: req.themeVars,
      theme: req.theme,
    })
    const buf = Buffer.from(doc, 'utf8')
    const allowNetwork = req.allowNetwork !== false
    const { token, tokenDir, realTokenDir, mimes } = await this.#writeStagedFiles([
      { rel: 'index.html', buf, mime: 'text/html; charset=utf-8' },
    ])
    this.#entries.set(token, {
      token,
      id,
      kind: 'widget',
      entry: 'index.html',
      dir: tokenDir,
      realDir: realTokenDir,
      allowNetwork,
      mimes,
      createdAt: Date.now(),
    })
    this.#evictIfNeeded()
    return {
      token,
      url: `${ARTIFACT_ORIGIN}/${token}/index.html`,
      origin: ARTIFACT_ORIGIN,
      allowNetwork,
    }
  }
}

export type ArtifactServed = {
  url: string
  status: number
  token?: string
  file?: string
  allowNetwork?: boolean
  reason?: string
}

/** Create the Electron `protocol.handle('ut-artifact', ...)` handler serving staged files with dynamic CSP. */
export function makeArtifactHandler(store: ArtifactStageStore, onServe?: (s: ArtifactServed) => void) {
  const notFound = (url: string, reason: string) => {
    onServe?.({ url, status: 404, reason })
    return new Response('not found', {
      status: 404,
      headers: {
        'content-type': 'text/plain; charset=utf-8',
        'x-content-type-options': 'nosniff',
        'referrer-policy': 'no-referrer',
        'cache-control': 'no-store',
      },
    })
  }

  return async (req: Request): Promise<Response> => {
    if (req.method !== 'GET' && req.method !== 'HEAD') {
      onServe?.({ url: req.url, status: 405, reason: 'method' })
      return new Response('method not allowed', {
        status: 405,
        headers: {
          'content-type': 'text/plain; charset=utf-8',
          'x-content-type-options': 'nosniff',
          'referrer-policy': 'no-referrer',
        },
      })
    }

    let u: URL
    try { u = new URL(req.url) } catch { return notFound(req.url, 'url') }
    if (u.protocol !== `${ARTIFACT_SCHEME}:` || u.host !== ARTIFACT_HOST) {
      return notFound(req.url, 'host')
    }

    let decoded: string
    try { decoded = decodeURIComponent(u.pathname) } catch { return notFound(req.url, 'decode') }
    if (decoded.includes('\0')) return notFound(req.url, 'nul')

    const stripped = decoded.replace(/\\/g, '/').replace(/^\/+/, '')
    const firstSlash = stripped.indexOf('/')
    const token = firstSlash === -1 ? stripped : stripped.slice(0, firstSlash)
    if (!TOKEN_RE.test(token)) return notFound(req.url, 'token')

    const staged = store.get(token)
    if (!staged) return notFound(req.url, 'unknown-token')

    let relRaw = firstSlash === -1 ? '' : stripped.slice(firstSlash + 1)
    if (relRaw.split('/').some((seg) => seg === '..')) return notFound(req.url, 'escape')
    if (!relRaw || relRaw.endsWith('/')) {
      relRaw = relRaw ? `${relRaw}index.html` : staged.entry
    }
    const rel = path.posix.normalize(relRaw).replace(/^\/+/, '')
    if (!rel || rel === '.' || rel === '..' || rel.startsWith('../')) {
      return notFound(req.url, 'escape')
    }

    const file = path.resolve(staged.realDir, rel)
    if (file !== staged.realDir && !file.startsWith(staged.realDir + path.sep)) {
      return notFound(req.url, 'escape')
    }

    let body: Buffer
    let real: string
    try {
      const lst = await lstat(file)
      if (lst.isSymbolicLink() || !lst.isFile()) return notFound(req.url, 'not-file')
      real = await realpath(file)
      if (real !== staged.realDir && !real.startsWith(staged.realDir + path.sep)) {
        return notFound(req.url, 'symlink-escape')
      }
      body = req.method === 'HEAD' ? Buffer.alloc(0) : await readFile(real)
    } catch {
      return notFound(req.url, 'missing')
    }

    const relPosix = path.relative(staged.realDir, real).split(path.sep).join('/')
    const mime = staged.mimes.get(relPosix) ?? mimeForArtifactPath(relPosix)
    const headers: Record<string, string> = {
      'content-type': mime,
      'x-content-type-options': 'nosniff',
      'referrer-policy': 'no-referrer',
      'cache-control': 'no-store',
      'content-security-policy': buildArtifactCsp(staged.allowNetwork),
    }
    onServe?.({ url: req.url, status: 200, token, file: relPosix, allowNetwork: staged.allowNetwork })
    return new Response(req.method === 'HEAD' ? null : new Uint8Array(body), { status: 200, headers })
  }
}

export type FrameLike = { url?: string | null; parent?: FrameLike | null } | null | undefined

export type ArtifactRequestCheck = {
  url: string
  frame?: FrameLike
  initiatorOrigin?: string | null
  appOrigin: string
  selftest: boolean
}

export type ArtifactRequestDecision = 'deny-app-cross' | 'allow-artifact' | 'allow-external' | 'passthrough'

/**
 * Pure request-gating policy for `ses.webRequest.onBeforeRequest`:
 * - Blocks artifact/widget frames from accessing `ut-app://app/` resources (`deny-app-cross`).
 * - Allows `ut-artifact://preview/` (and its `blob:` URLs) directly (`allow-artifact`).
 * - When `!selftest`, allows `https:`/`http:` requests from artifact/widget subframes (`ut-artifact:` whose token has
 *   `allowNetwork !== false`, or `about:srcdoc`/`blob:ut-app://app/` subframe under `ut-app://app/`).
 * - Leaves all main-frame `ut-app://app/` requests on the strict passthrough path (`passthrough`).
 */
export function classifyArtifactRequest(
  req: ArtifactRequestCheck,
  store: Pick<ArtifactStageStore, 'isNetworkAllowed' | 'hasAnyNetworkEnabled'>,
): ArtifactRequestDecision {
  let artifactToken: string | null = null
  let inArtifactFrame = false
  for (let f = req.frame; f; f = f.parent) {
    const fu = f.url ?? ''
    if (fu.startsWith(`${ARTIFACT_SCHEME}:`)) {
      inArtifactFrame = true
      artifactToken = tokenFromArtifactUrl(fu)
      break
    }
  }

  const targetsApp = req.url.startsWith(req.appOrigin + '/') || req.url.startsWith('blob:' + req.appOrigin + '/')
  if ((inArtifactFrame || req.initiatorOrigin === ARTIFACT_ORIGIN) && targetsApp) {
    return 'deny-app-cross'
  }

  if (req.url.startsWith(ARTIFACT_ORIGIN + '/') || req.url.startsWith('blob:' + ARTIFACT_ORIGIN + '/')) {
    return 'allow-artifact'
  }

  if (req.selftest) return 'passthrough'

  let targetProto = ''
  try { targetProto = new URL(req.url).protocol } catch { return 'passthrough' }
  if (targetProto !== 'https:' && targetProto !== 'http:') return 'passthrough'

  if (inArtifactFrame) {
    return artifactToken !== null && store.isNetworkAllowed(artifactToken) ? 'allow-external' : 'passthrough'
  }

  if (req.frame?.parent != null) {
    const frameUrl = req.frame.url ?? ''
    const parentUrl = req.frame.parent.url ?? ''
    if (
      (frameUrl === 'about:srcdoc' || frameUrl.startsWith('about:srcdoc')) &&
      (parentUrl === '' || parentUrl.startsWith(req.appOrigin + '/'))
    ) {
      return 'allow-external'
    }
    if (frameUrl.startsWith('blob:' + req.appOrigin + '/') && parentUrl.startsWith(req.appOrigin + '/')) {
      return 'allow-external'
    }
  }

  if (!req.frame && req.initiatorOrigin === ARTIFACT_ORIGIN && store.hasAnyNetworkEnabled()) {
    return 'allow-external'
  }

  return 'passthrough'
}

/** Best-effort startup cleanup of stale 32-hex artifact staging directories left behind by a previous crash. */
export async function cleanupStaleArtifactCache(
  dir: string,
  maxAgeMs = ARTIFACT_STALE_AGE_MS,
  now: () => number = Date.now,
): Promise<number> {
  const realDir = await safeDir(dir, false)
  if (!realDir) return 0
  let entries: string[]
  try { entries = await readdir(realDir) } catch { return 0 }
  let removed = 0
  const cutoff = now() - maxAgeMs
  for (const name of entries) {
    if (!TOKEN_RE.test(name)) continue
    const target = path.join(realDir, name)
    try {
      const st = await lstat(target)
      if (!st.isDirectory() || st.isSymbolicLink()) continue
      if (st.mtimeMs <= cutoff) {
        await rm(target, { recursive: true, force: true })
        removed++
      }
    } catch { /* vanished concurrently */ }
  }
  return removed
}
