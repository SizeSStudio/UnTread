// Pure helpers for in-app Generative UI widgets, multi-file HTML artifact downloads,
// and Multi-Agent War Room routing / mentions / steer anchoring.
// Kept zero-React so `node --test` verifies every parser, CSS resolver, ZIP builder, and routing rule directly.
import type { Item, Node } from '../../../../../protocol/api/entities.ts'
import type { Room, RoomMemberInput, RoomMessage, RoomParticipant } from '../../../../../protocol/api/rooms.ts'

export const WIDGET_IFRAME_SANDBOX =
  'allow-scripts allow-forms allow-popups allow-modals allow-downloads'

export const WIDGET_MIN_HEIGHT = 80
export const WIDGET_MAX_HEIGHT = 1200
export const WIDGET_DEFAULT_HEIGHT = 240
export const WIDGET_MAX_PROMPT_LEN = 8_000

const CSS_VAR_NAME_RE = /^--[A-Za-z0-9_-]{1,64}$/
const UNSAFE_CSS_VALUE_RE = /[;{}<>\\\r\n\0]|\/\*|\*\/|url\s*\(/i

export type InlineWidgetSpec = {
  id: string
  title: string
  html: string
  allowNetwork: boolean
  artifactId?: string
  source: 'structured' | 'fenced'
}

export type ExtractedMessageWidgets = {
  markdown: string
  widgets: InlineWidgetSpec[]
}

export type ItemArtifactRef = {
  artifactId: string
  name: string
  title?: string
  version?: number
  entry?: string
  blobSha?: string
  size?: number
  allowNetwork?: boolean
}

export type WidgetHostMessage =
  | { kind: 'height'; height: number }
  | { kind: 'prompt'; text: string }

function asRecord(v: unknown): Record<string, unknown> | null {
  return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null
}

function inferHtmlTitle(html: string, fallback: string): string {
  const titleMatch = /<title[^>]*>([^<]{1,120})<\/title>/i.exec(html)
  if (titleMatch?.[1]?.trim()) return titleMatch[1].trim().slice(0, 60)
  const headingMatch = /<h[1-3][^>]*>([\s\S]{1,160}?)<\/h[1-3]>/i.exec(html)
  if (headingMatch?.[1]) {
    const plain = headingMatch[1].replace(/<[^>]+>/g, '').replace(/\s+/g, ' ').trim()
    if (plain) return plain.slice(0, 60)
  }
  return fallback
}

function parseFenceMeta(rawInfo: string): { title: string; allowNetwork: boolean } {
  let rest = rawInfo.trim()
  let allowNetwork = true

  if (/\b(?:offline|network\s*=\s*(?:false|0|off))\b/i.test(rest)) {
    allowNetwork = false
    rest = rest.replace(/\b(?:offline|network\s*=\s*(?:false|0|off))\b/gi, ' ').trim()
  } else if (/\b(?:online|network\s*=\s*(?:true|1|on))\b/i.test(rest)) {
    allowNetwork = true
    rest = rest.replace(/\b(?:online|network\s*=\s*(?:true|1|on))\b/gi, ' ').trim()
  }

  const quotedTitle = /\btitle\s*=\s*(?:"([^"]{1,120})"|'([^']{1,120})')/i.exec(rest)
  if (quotedTitle) {
    return {
      title: (quotedTitle[1] ?? quotedTitle[2] ?? '').trim().slice(0, 60),
      allowNetwork,
    }
  }

  const bareTitle = /\btitle\s*=\s*([^\s]{1,80})/i.exec(rest)
  if (bareTitle?.[1]) {
    return {
      title: bareTitle[1].trim().slice(0, 60),
      allowNetwork,
    }
  }

  // Allow plain trailing title after the language tag, e.g. ```ut-widget 月度趋势
  const cleaned = rest.replace(/\s+/g, ' ').trim()
  return { title: cleaned.slice(0, 60), allowNetwork }
}

/**
 * Extract fenced ```ut-widget and ```html-widget blocks from Markdown text.
 * Only closed fences with non-empty HTML are extracted so partially streamed blocks never break prose.
 */
export function extractFencedWidgets(markdown: string, baseId: string): ExtractedMessageWidgets {
  if (!markdown || !/(?:ut-widget|html-widget)/i.test(markdown)) {
    return { markdown, widgets: [] }
  }

  const lines = markdown.split('\n')
  const keptLines: string[] = []
  const widgets: InlineWidgetSpec[] = []
  let i = 0

  while (i < lines.length) {
    const line = lines[i]!
    const openMatch = /^[ \t]{0,3}(`{3,})[ \t]*(ut-widget|html-widget)\b(.*)$/i.exec(line)
    if (!openMatch) {
      keptLines.push(line)
      i += 1
      continue
    }

    const fenceLen = openMatch[1]!.length
    const metaRaw = openMatch[3] ?? ''
    const closeRe = new RegExp(`^[ \\t]{0,3}\`{${fenceLen},}[ \\t]*$`)

    let closeIdx = -1
    for (let j = i + 1; j < lines.length; j++) {
      if (closeRe.test(lines[j]!)) {
        closeIdx = j
        break
      }
    }

    if (closeIdx === -1) {
      // Unclosed fence (e.g. truncated or mid-stream): keep intact as markdown.
      keptLines.push(line)
      i += 1
      continue
    }

    const html = lines.slice(i + 1, closeIdx).join('\n').trim()
    if (!html) {
      i = closeIdx + 1
      continue
    }

    const meta = parseFenceMeta(metaRaw)
    const idx = widgets.length
    const defaultTitle = idx === 0 ? '交互视图' : `交互视图 #${idx + 1}`
    widgets.push({
      id: `${baseId}:w${idx}`,
      title: meta.title || inferHtmlTitle(html, defaultTitle),
      html,
      allowNetwork: meta.allowNetwork,
      source: 'fenced',
    })
    i = closeIdx + 1
  }

  const cleaned = keptLines
    .join('\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim()

  return { markdown: cleaned, widgets }
}

function parseStructuredWidget(
  raw: Record<string, unknown>,
  fallbackId: string,
  index: number,
): InlineWidgetSpec | null {
  const html =
    (typeof raw.html === 'string' && raw.html.trim()) ||
    (typeof raw.code === 'string' && raw.code.trim()) ||
    (typeof raw.content === 'string' && raw.content.trim()) ||
    ''
  if (!html) return null

  const id = typeof raw.id === 'string' && raw.id.trim() ? raw.id.trim().slice(0, 120) : fallbackId
  const explicitTitle =
    (typeof raw.title === 'string' && raw.title.trim()) ||
    (typeof raw.name === 'string' && raw.name.trim()) ||
    ''
  const allowNetwork =
    typeof raw.allow_network === 'boolean'
      ? raw.allow_network
      : typeof raw.allowNetwork === 'boolean'
        ? raw.allowNetwork
        : true
  const artifactId =
    typeof raw.artifact_id === 'string' && raw.artifact_id.trim()
      ? raw.artifact_id.trim()
      : typeof raw.artifactId === 'string' && raw.artifactId.trim()
        ? raw.artifactId.trim()
        : undefined

  return {
    id,
    title: explicitTitle.slice(0, 60) || inferHtmlTitle(html, index === 0 ? '交互视图' : `交互视图 #${index + 1}`),
    html,
    allowNetwork,
    artifactId,
    source: 'structured',
  }
}

/**
 * Extract inline widgets from an assistant/widget Item.
 * Supports BOTH structured payloads (`item.kind === 'widget'`, `body.widget`, `body.widgets`)
 * AND fenced ```ut-widget / ```html-widget blocks inside assistant Markdown.
 */
export function extractMessageWidgets(
  item: Pick<Item, 'id' | 'kind' | 'body' | 'name'>,
): ExtractedMessageWidgets {
  const body = asRecord(item.body)
  const rawText =
    typeof body?.text === 'string'
      ? body.text
      : typeof body?.preview === 'string'
        ? body.preview
        : ''

  const structured: InlineWidgetSpec[] = []
  const seenIds = new Set<string>()
  const pushUnique = (spec: InlineWidgetSpec | null) => {
    if (!spec || seenIds.has(spec.id)) return
    seenIds.add(spec.id)
    structured.push(spec)
  }

  if (body) {
    if (item.kind === 'widget') {
      pushUnique(parseStructuredWidget(body, `${item.id}:widget`, structured.length))
    }
    const single = asRecord(body.widget)
    if (single) {
      pushUnique(parseStructuredWidget(single, `${item.id}:w-body`, structured.length))
    }
    if (Array.isArray(body.widgets)) {
      body.widgets.forEach((entry, idx) => {
        const rec = asRecord(entry)
        if (rec) pushUnique(parseStructuredWidget(rec, `${item.id}:w-arr-${idx}`, structured.length))
      })
    }
  }

  const fenced = extractFencedWidgets(rawText, item.id)
  const allWidgets = [...structured]
  for (const w of fenced.widgets) {
    if (!seenIds.has(w.id)) {
      seenIds.add(w.id)
      allWidgets.push(w)
    }
  }

  return {
    markdown: fenced.markdown,
    widgets: allWidgets,
  }
}

/** Extract a v0.27 published Hub Artifact reference from an item body when present. */
export function extractArtifactRefFromItem(body: unknown): ItemArtifactRef | null {
  const root = asRecord(body)
  if (!root) return null

  for (const cand of [root, asRecord(root.artifact)]) {
    if (!cand) continue
    const artifactId =
      (typeof cand.artifact_id === 'string' && cand.artifact_id.trim()) ||
      (typeof cand.kind === 'string' && (cand.kind === 'site' || cand.kind === 'widget') && typeof cand.id === 'string'
        ? cand.id.trim()
        : '')
    if (!artifactId) continue
    const name =
      (typeof cand.name === 'string' && cand.name.trim()) ||
      (typeof cand.title === 'string' && cand.title.trim()) ||
      `artifact-${artifactId.slice(0, 8)}.html`
    const blobSha =
      typeof cand.blob_sha === 'string' && /^[0-9a-f]{64}$/.test(cand.blob_sha)
        ? cand.blob_sha
        : typeof cand.ref === 'string' && /^blob:([0-9a-f]{64})$/.test(cand.ref)
          ? cand.ref.slice(5)
          : undefined
    return {
      artifactId,
      name: name.slice(0, 200),
      title: typeof cand.title === 'string' && cand.title.trim() ? cand.title.trim() : undefined,
      version: typeof cand.version === 'number' && Number.isInteger(cand.version) ? cand.version : undefined,
      entry: typeof cand.entry === 'string' && cand.entry.trim() ? cand.entry.trim() : undefined,
      blobSha,
      size: typeof cand.size === 'number' && cand.size >= 0 ? cand.size : undefined,
      allowNetwork: typeof cand.allow_network === 'boolean' ? cand.allow_network : undefined,
    }
  }
  return null
}

/** Clamp reported widget height safely into [80, maxHeight] (default max 1200). */
export function clampWidgetHeight(raw: unknown, maxHeight = WIDGET_MAX_HEIGHT): number | null {
  if (typeof raw !== 'number' || !Number.isFinite(raw) || raw <= 0) return null
  const upper = Math.max(WIDGET_MIN_HEIGHT, Math.min(WIDGET_MAX_HEIGHT, Math.floor(maxHeight)))
  return Math.max(WIDGET_MIN_HEIGHT, Math.min(upper, Math.ceil(raw)))
}

/** Parse and validate `window.message` events coming from an inline widget iframe. */
export function parseWidgetHostMessage(
  data: unknown,
  expectedId: string,
  maxHeight = WIDGET_MAX_HEIGHT,
): WidgetHostMessage | null {
  const rec = asRecord(data)
  if (!rec || rec.id !== expectedId) return null

  if (rec.type === 'ut:widget-height') {
    const height = clampWidgetHeight(rec.height, maxHeight)
    return height === null ? null : { kind: 'height', height }
  }

  if (rec.type === 'ut:widget-prompt') {
    if (typeof rec.text !== 'string') return null
    const text = rec.text.trim().slice(0, WIDGET_MAX_PROMPT_LEN)
    return text ? { kind: 'prompt', text } : null
  }

  return null
}

/**
 * Resolve CSS `light-dark(a, b)` expressions to concrete color strings for the active theme.
 * Concrete colors ensure canvas-based chart libraries (Chart.js, D3) can read CSS variables directly.
 */
export function resolveLightDarkCssValue(raw: string, theme: 'light' | 'dark'): string {
  const trimmed = raw.trim()
  if (!/^light-dark\s*\(/i.test(trimmed) || !trimmed.endsWith(')')) return trimmed
  const openIdx = trimmed.indexOf('(')
  const inner = trimmed.slice(openIdx + 1, -1)

  let depth = 0
  let splitAt = -1
  for (let i = 0; i < inner.length; i++) {
    const ch = inner[i]!
    if (ch === '(') depth += 1
    else if (ch === ')') depth = Math.max(0, depth - 1)
    else if (ch === ',' && depth === 0) {
      splitAt = i
      break
    }
  }
  if (splitAt === -1) return trimmed
  const lightPart = inner.slice(0, splitAt).trim()
  const darkPart = inner.slice(splitAt + 1).trim()
  return theme === 'dark' ? darkPart : lightPart
}

export function sanitizeWidgetThemeVars(vars?: Record<string, string>): Record<string, string> {
  if (!vars || typeof vars !== 'object') return {}
  const out: Record<string, string> = {}
  for (const [k, v] of Object.entries(vars)) {
    if (!CSS_VAR_NAME_RE.test(k) || typeof v !== 'string') continue
    const clean = v.trim()
    if (!clean || clean.length > 256 || UNSAFE_CSS_VALUE_RE.test(clean)) continue
    out[k] = clean
  }
  return out
}

export const UNTREAD_THEME_VAR_NAMES = [
  '--bg-canvas',
  '--bg-surface',
  '--bg-elevated',
  '--bg-subtle',
  '--bg-track',
  '--ink-primary',
  '--ink-secondary',
  '--ink-tertiary',
  '--border-subtle',
  '--border-strong',
  '--accent',
  '--accent-ink',
  '--accent-soft',
  '--status-ok',
  '--status-warn',
  '--status-danger',
  '--status-online-bg',
  '--status-pending-bg',
  '--status-danger-bg',
  '--font-sans',
  '--font-mono',
  '--r-card',
  '--r-inset',
  '--r-btn',
] as const

const FALLBACK_LIGHT_VARS: Record<string, string> = {
  '--bg-canvas': '#f4f6f8',
  '--bg-surface': '#ffffff',
  '--bg-elevated': '#ffffff',
  '--bg-subtle': '#eef2f5',
  '--bg-track': '#e5ebf0',
  '--ink-primary': '#111e28',
  '--ink-secondary': '#445566',
  '--ink-tertiary': '#5b6c7d',
  '--border-subtle': 'rgba(20, 36, 48, 0.10)',
  '--border-strong': 'rgba(20, 36, 48, 0.18)',
  '--accent': '#1b4b6b',
  '--accent-ink': '#f7fafc',
  '--accent-soft': 'rgba(27, 75, 107, 0.09)',
  '--status-ok': '#2e7d63',
  '--status-warn': '#a86221',
  '--status-danger': '#c83e37',
  '--status-online-bg': 'rgba(46, 125, 99, 0.10)',
  '--status-pending-bg': 'rgba(194, 122, 56, 0.11)',
  '--status-danger-bg': 'rgba(200, 62, 55, 0.09)',
}

const FALLBACK_DARK_VARS: Record<string, string> = {
  '--bg-canvas': '#0e1115',
  '--bg-surface': '#151a20',
  '--bg-elevated': '#181e26',
  '--bg-subtle': '#1b222a',
  '--bg-track': '#12171d',
  '--ink-primary': '#eef2f6',
  '--ink-secondary': '#a0aebc',
  '--ink-tertiary': '#8494a5',
  '--border-subtle': 'rgba(255, 255, 255, 0.09)',
  '--border-strong': 'rgba(255, 255, 255, 0.16)',
  '--accent': '#63ace0',
  '--accent-ink': '#0b1218',
  '--accent-soft': 'rgba(99, 172, 224, 0.14)',
  '--status-ok': '#4da88a',
  '--status-warn': '#e8b173',
  '--status-danger': '#ef6b63',
  '--status-online-bg': 'rgba(77, 168, 138, 0.14)',
  '--status-pending-bg': 'rgba(223, 160, 90, 0.14)',
  '--status-danger-bg': 'rgba(239, 107, 99, 0.14)',
}

/**
 * Read live UnTread CSS tokens from `:root`, resolve `light-dark(...)`, and project both
 * UnTread variables (`--bg-*`, `--ink-*`, `--accent`) and standard widget aliases (`--color-*`).
 */
export function readLiveThemeVars(resolvedTheme: 'light' | 'dark'): Record<string, string> {
  const defaults = resolvedTheme === 'dark' ? FALLBACK_DARK_VARS : FALLBACK_LIGHT_VARS
  const raw: Record<string, string> = { ...defaults }

  if (typeof window !== 'undefined' && typeof document !== 'undefined' && document.documentElement) {
    const cs = window.getComputedStyle(document.documentElement)
    for (const name of UNTREAD_THEME_VAR_NAMES) {
      const v = cs.getPropertyValue(name)
      if (!v || !v.trim()) continue
      const resolved = resolveLightDarkCssValue(v, resolvedTheme)
      if (resolved) raw[name] = resolved
    }
  }

  // Project standard widget CSS variable aliases so Eta-style & UnTread-style widgets share one theme.
  raw['--color-text-primary'] = raw['--ink-primary']!
  raw['--color-text-secondary'] = raw['--ink-secondary']!
  raw['--color-text-tertiary'] = raw['--ink-tertiary']!
  raw['--color-background-primary'] = raw['--bg-surface']!
  raw['--color-background-secondary'] = raw['--bg-subtle']!
  raw['--color-border-primary'] = raw['--border-strong']!
  raw['--color-border-secondary'] = raw['--border-subtle']!
  raw['--color-border-tertiary'] = raw['--border-subtle']!
  raw['--color-text-info'] = raw['--accent']!
  raw['--color-text-success'] = raw['--status-ok']!
  raw['--color-text-warning'] = raw['--status-warn']!
  raw['--color-text-danger'] = raw['--status-danger']!
  raw['--color-background-info'] = raw['--accent-soft']!
  raw['--color-background-success'] = raw['--status-online-bg']!
  raw['--color-background-warning'] = raw['--status-pending-bg']!
  raw['--color-background-danger'] = raw['--status-danger-bg']!

  return sanitizeWidgetThemeVars(raw)
}

const FALLBACK_SVG_PALETTE = [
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

const FALLBACK_WIDGET_STYLE = `
*{box-sizing:border-box}
html,body{margin:0;padding:0;background:transparent;overflow-x:hidden}
body{color:var(--color-text-primary);font:14px/1.5 var(--font-sans)}
#ut-widget-root{display:flow-root;width:100%;padding:2px 0;overflow-wrap:anywhere}
:root{
  --font-sans:-apple-system,BlinkMacSystemFont,"SF Pro Text","PingFang SC",system-ui,sans-serif;
  --font-mono:ui-monospace,SFMono-Regular,Menlo,Monaco,Consolas,monospace;
  --border-radius-md:6px;
  --border-radius-lg:10px;
  --border-radius-xl:14px;
  --color-text-primary:#111e28;
  --color-text-secondary:#445566;
  --color-text-tertiary:#5b6c7d;
  --color-background-primary:#ffffff;
  --color-background-secondary:#eef2f5;
  --color-border-primary:rgba(20,36,48,0.18);
  --color-border-secondary:rgba(20,36,48,0.10);
  --color-border-tertiary:rgba(20,36,48,0.08);
  --color-text-info:#1b4b6b;
  --color-text-success:#2e7d63;
  --color-text-warning:#a86221;
  --color-text-danger:#c83e37;
  --color-background-info:rgba(27,75,107,0.09);
  --color-background-success:rgba(46,125,99,0.10);
  --color-background-warning:rgba(194,122,56,0.11);
  --color-background-danger:rgba(200,62,55,0.09);
  --color-series-1:#1b4b6b;
  --color-series-2:#2e7d63;
  --color-series-3:#c27a38;
  --color-series-4:#c83e37;
  --color-series-5:#6d59b8;
  --color-series-6:#5b6c7d;
}
:root[data-theme="dark"]{
  color-scheme:dark;
  --color-text-primary:#eef2f6;
  --color-text-secondary:#a0aebc;
  --color-text-tertiary:#8494a5;
  --color-background-primary:#151a20;
  --color-background-secondary:#1b222a;
  --color-border-primary:rgba(255,255,255,0.16);
  --color-border-secondary:rgba(255,255,255,0.09);
  --color-border-tertiary:rgba(255,255,255,0.07);
  --color-text-info:#63ace0;
  --color-text-success:#4da88a;
  --color-text-warning:#e8b173;
  --color-text-danger:#ef6b63;
  --color-background-info:rgba(99,172,224,0.14);
  --color-background-success:rgba(77,168,138,0.14);
  --color-background-warning:rgba(223,160,90,0.14);
  --color-background-danger:rgba(239,107,99,0.14);
  --color-series-1:#63ace0;
  --color-series-2:#4da88a;
  --color-series-3:#e8b173;
  --color-series-4:#ef6b63;
  --color-series-5:#a891f5;
  --color-series-6:#8494a5;
}
:root[data-theme="light"]{color-scheme:light}
h1,h2,h3,h4{margin:0 0 8px;font-weight:500;line-height:1.35}
h1{font-size:19px}h2{font-size:16px}h3,h4{font-size:14px}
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
${FALLBACK_SVG_PALETTE}
@media (prefers-reduced-motion:reduce){*{animation:none!important;transition:none!important}}
`.trim()

const OFFLINE_META_CSP =
  "default-src 'self' 'unsafe-inline' 'unsafe-eval' data: blob:; connect-src 'none'; img-src 'self' data: blob:; object-src 'none'"

function buildFallbackRuntimeScript(id: string): string {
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
    if (ev.data.type === "ut:artifact-print") {
      window.print();
      return;
    }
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

/**
 * Browser fallback widget HTML wrapper (used in Vite dev browser when Electron `bridge.artifact` is absent).
 * Mirrors `desktop/artifact-protocol.ts` `buildWidgetDocument` so both runtimes share identical messaging & theme vars.
 */
export function buildFallbackWidgetDoc(
  html: string,
  themeVars?: Record<string, string>,
  opts?: { id?: string; theme?: 'light' | 'dark'; allowNetwork?: boolean },
): string {
  const id = opts?.id ?? 'widget'
  const cleanVars = sanitizeWidgetThemeVars(themeVars)
  const varDecls = Object.entries(cleanVars)
    .map(([k, v]) => `${k}:${v};`)
    .join('')
  const customVarsCss = varDecls ? `:root{${varDecls}}` : ''
  const styleBlock = `<style>${FALLBACK_WIDGET_STYLE}${customVarsCss ? '\n' + customVarsCss : ''}</style>`
  const scriptBlock = `<script>${buildFallbackRuntimeScript(id)}</script>`
  const cspMeta =
    opts?.allowNetwork === false
      ? `<meta http-equiv="Content-Security-Policy" content="${OFFLINE_META_CSP}">`
      : ''
  const themeAttr = opts?.theme === 'dark' || opts?.theme === 'light' ? ` data-theme="${opts.theme}"` : ''

  if (/^\s*(?:<!doctype\s+html|<html\b)/i.test(html)) {
    const inject = [cspMeta, styleBlock, scriptBlock].filter(Boolean).join('\n')
    if (/<head\b[^>]*>/i.test(html)) {
      return html.replace(/<head\b[^>]*>/i, (m) => `${m}\n${inject}\n`)
    }
    return `${inject}\n${html}`
  }

  return [
    '<!doctype html>',
    `<html lang="zh-CN"${themeAttr}>`,
    '<head>',
    '<meta charset="utf-8">',
    '<meta name="viewport" content="width=device-width,initial-scale=1">',
    '<meta name="referrer" content="no-referrer">',
    ...(cspMeta ? [cspMeta] : []),
    styleBlock,
    scriptBlock,
    '</head>',
    `<body><div id="ut-widget-root">${html}</div></body>`,
    '</html>',
  ].join('\n')
}

// ── Base64 & Zero-Dependency Store ZIP Archive Builder (for multi-file Artifact download) ───────────────────

export function decodeBase64ToBytes(b64: string): Uint8Array {
  if (typeof Buffer !== 'undefined' && typeof Buffer.from === 'function') {
    const buf = Buffer.from(b64, 'base64')
    return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength)
  }
  const bin = atob(b64)
  const out = new Uint8Array(bin.length)
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i)
  return out
}

export function decodeBase64Utf8(b64: string): string {
  return new TextDecoder('utf-8', { fatal: false }).decode(decodeBase64ToBytes(b64))
}

let crcTable: Uint32Array | null = null
function crc32(bytes: Uint8Array): number {
  if (!crcTable) {
    crcTable = new Uint32Array(256)
    for (let i = 0; i < 256; i++) {
      let c = i
      for (let k = 0; k < 8; k++) {
        c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1
      }
      crcTable[i] = c >>> 0
    }
  }
  let crc = 0xffffffff
  for (let i = 0; i < bytes.length; i++) {
    crc = crcTable[(crc ^ bytes[i]!) & 0xff]! ^ (crc >>> 8)
  }
  return (crc ^ 0xffffffff) >>> 0
}

/** Build a valid uncompressed (method 0 / STORE) PKZIP archive for multi-file HTML site downloads. */
export function buildStoreZip(files: ReadonlyArray<{ path: string; bytes: Uint8Array }>): Uint8Array {
  const enc = new TextEncoder()
  const localParts: Uint8Array[] = []
  const centralParts: Uint8Array[] = []
  let offset = 0

  for (const file of files) {
    const cleanPath = file.path.replace(/^\/+/, '').replace(/\\/g, '/')
    if (!cleanPath || cleanPath.includes('..')) continue
    const nameBytes = enc.encode(cleanPath)
    const crc = crc32(file.bytes)
    const size = file.bytes.byteLength

    // Local file header (30 bytes + filename)
    const local = new Uint8Array(30 + nameBytes.length)
    const lv = new DataView(local.buffer)
    lv.setUint32(0, 0x04034b50, true)
    lv.setUint16(4, 20, true) // version needed
    lv.setUint16(6, 0x0800, true) // UTF-8 filename flag
    lv.setUint16(8, 0, true) // method 0 = store
    lv.setUint16(10, 0, true) // mod time
    lv.setUint16(12, 0, true) // mod date
    lv.setUint32(14, crc, true)
    lv.setUint32(18, size, true)
    lv.setUint32(22, size, true)
    lv.setUint16(26, nameBytes.length, true)
    lv.setUint16(28, 0, true)
    local.set(nameBytes, 30)

    localParts.push(local, file.bytes)

    // Central directory header (46 bytes + filename)
    const central = new Uint8Array(46 + nameBytes.length)
    const cv = new DataView(central.buffer)
    cv.setUint32(0, 0x02014b50, true)
    cv.setUint16(4, 20, true)
    cv.setUint16(6, 20, true)
    cv.setUint16(8, 0x0800, true)
    cv.setUint16(10, 0, true)
    cv.setUint16(12, 0, true)
    cv.setUint16(14, 0, true)
    cv.setUint32(16, crc, true)
    cv.setUint32(20, size, true)
    cv.setUint32(24, size, true)
    cv.setUint16(28, nameBytes.length, true)
    cv.setUint16(30, 0, true)
    cv.setUint16(32, 0, true)
    cv.setUint16(34, 0, true)
    cv.setUint16(36, 0, true)
    cv.setUint32(38, 0, true)
    cv.setUint32(42, offset, true)
    central.set(nameBytes, 46)
    centralParts.push(central)

    offset += local.byteLength + size
  }

  const centralSize = centralParts.reduce((s, p) => s + p.byteLength, 0)
  const eocd = new Uint8Array(22)
  const ev = new DataView(eocd.buffer)
  ev.setUint32(0, 0x06054b50, true)
  ev.setUint16(4, 0, true)
  ev.setUint16(6, 0, true)
  ev.setUint16(8, centralParts.length, true)
  ev.setUint16(10, centralParts.length, true)
  ev.setUint32(12, centralSize, true)
  ev.setUint32(16, offset, true)
  ev.setUint16(20, 0, true)

  const totalLen = offset + centralSize + eocd.byteLength
  const archive = new Uint8Array(totalLen)
  let pos = 0
  for (const part of localParts) {
    archive.set(part, pos)
    pos += part.byteLength
  }
  for (const part of centralParts) {
    archive.set(part, pos)
    pos += part.byteLength
  }
  archive.set(eocd, pos)
  return archive
}

export function sanitizeDownloadFilename(name: string, ext: string): string {
  const safeBase = name
    .trim()
    .replace(/[\\/:*?"<>|\x00-\x1f]+/g, '-')
    .replace(/\s+/g, '-')
    .replace(/-+/g, '-')
    .replace(/^-|-$/g, '')
    .slice(0, 80) || 'artifact'
  const dotExt = ext.startsWith('.') ? ext : `.${ext}`
  return safeBase.toLowerCase().endsWith(dotExt.toLowerCase()) ? safeBase : `${safeBase}${dotExt}`
}

// ── Multi-Agent War Room Pure Helpers (Routing, Mentions, Colors, Steer Indexing) ──────────────────────────

export type ParticipantTone = {
  id: string
  bg: string
  fg: string
  border: string
  dot: string
}

const PARTICIPANT_PALETTE: readonly ParticipantTone[] = [
  {
    id: 'indigo',
    bg: 'bg-[var(--accent-soft)]',
    fg: 'text-[var(--accent)]',
    border: 'border-[var(--accent)]/30',
    dot: 'bg-[var(--accent)]',
  },
  {
    id: 'emerald',
    bg: 'bg-[var(--status-online-bg)]',
    fg: 'text-[var(--status-ok)]',
    border: 'border-[var(--status-ok)]/30',
    dot: 'bg-[var(--status-ok)]',
  },
  {
    id: 'amber',
    bg: 'bg-[var(--status-pending-bg)]',
    fg: 'text-[var(--status-warn)]',
    border: 'border-[var(--status-warn)]/30',
    dot: 'bg-[var(--status-warn)]',
  },
  {
    id: 'violet',
    bg: 'bg-[#7a5bd6]/12',
    fg: 'text-[#6d4dc7] dark:text-[#b49cf7]',
    border: 'border-[#7a5bd6]/30',
    dot: 'bg-[#7a5bd6]',
  },
  {
    id: 'teal',
    bg: 'bg-[#0f8b8d]/12',
    fg: 'text-[#0c7274] dark:text-[#4cc7c9]',
    border: 'border-[#0f8b8d]/30',
    dot: 'bg-[#0f8b8d]',
  },
  {
    id: 'rose',
    bg: 'bg-[var(--status-danger-bg)]',
    fg: 'text-[var(--status-danger)]',
    border: 'border-[var(--status-danger)]/30',
    dot: 'bg-[var(--status-danger)]',
  },
]

/** Deterministic visual tone per room participant (main agent always gets UnTread indigo accent). */
export function participantToneFor(agentId: string): ParticipantTone {
  if (agentId === 'main') return PARTICIPANT_PALETTE[0]!
  let hash = 0
  for (let i = 0; i < agentId.length; i++) {
    hash = ((hash << 5) - hash + agentId.charCodeAt(i)) | 0
  }
  const idx = 1 + (Math.abs(hash) % (PARTICIPANT_PALETTE.length - 1))
  return PARTICIPANT_PALETTE[idx]!
}

export function participantKindLabel(kind: RoomParticipant['kind']): string {
  switch (kind) {
    case 'main':
      return '主 Agent'
    case 'specialist':
      return '专项幕僚'
    case 'node_agent':
      return '节点执行器'
  }
}

export function participantStatusMeta(status: RoomParticipant['status']): {
  label: string
  tone: 'ok' | 'warn' | 'danger' | 'accent' | 'neutral'
  pulsing: boolean
} {
  switch (status) {
    case 'working':
      return { label: '执行中', tone: 'accent', pulsing: true }
    case 'waiting':
      return { label: '等待中', tone: 'warn', pulsing: false }
    case 'error':
      return { label: '异常', tone: 'danger', pulsing: false }
    case 'idle':
    default:
      return { label: '待命', tone: 'neutral', pulsing: false }
  }
}

const ROOM_MENTION_BEFORE_FORBIDDEN = /[A-Za-z0-9._%+-]/
const ROOM_AGENT_ID_CHAR = /[A-Za-z0-9_.:-]/
const ROOM_MENTION_END_PUNCT = /[\s,.;:!?，。、；：！？)）\]】」]/

/**
 * Parse `@mentions` in a War Room draft against current room participants.
 * Matches `@agent_id` (including colons like `mac:claude`, `specialist:arch`) or `@label`
 * (case-insensitive, supports CJK & multi-word English names, ignores embedded `@`).
 */
export function parseRoomMentions(
  text: string,
  participants: readonly Pick<RoomParticipant, 'agent_id' | 'label'>[],
): string[] {
  if (!text || participants.length === 0) return []
  const candidates: Array<{ keyLower: string; id: string; isId: boolean }> = []

  for (const p of participants) {
    const idLower = p.agent_id.trim().toLowerCase()
    const labelLower = p.label.trim().toLowerCase()
    if (idLower) candidates.push({ keyLower: idLower, id: p.agent_id, isId: true })
    if (labelLower && labelLower !== idLower) {
      candidates.push({ keyLower: labelLower, id: p.agent_id, isId: false })
    }
  }
  // Match longer keys first (e.g. "Claude Code" before "Claude", "mac:claude" before "mac").
  candidates.sort((a, b) => {
    if (b.keyLower.length !== a.keyLower.length) return b.keyLower.length - a.keyLower.length
    if (a.isId !== b.isId) return a.isId ? -1 : 1
    return 0
  })

  const found: string[] = []
  const seen = new Set<string>()
  const lowerText = text.toLowerCase()

  for (let i = 0; i < text.length; i++) {
    if (text[i] !== '@') continue
    if (i > 0 && ROOM_MENTION_BEFORE_FORBIDDEN.test(text[i - 1]!)) continue

    const restStart = i + 1
    if (restStart >= text.length) continue

    for (const cand of candidates) {
      if (!lowerText.startsWith(cand.keyLower, restStart)) continue
      const afterIdx = restStart + cand.keyLower.length
      const afterCh = afterIdx < text.length ? lowerText[afterIdx] : undefined
      const validBoundary = cand.isId
        ? afterCh === undefined || !ROOM_AGENT_ID_CHAR.test(afterCh)
        : afterCh === undefined || ROOM_MENTION_END_PUNCT.test(afterCh)
      if (!validBoundary) continue

      if (!seen.has(cand.id)) {
        seen.add(cand.id)
        found.push(cand.id)
      }
      i = afterIdx - 1
      break
    }
  }

  return found
}

/**
 * Predict which War Room participant(s) a message will wake (mirrors Hub deterministic routing):
 * 1. Explicit `@mentioned` current room members
 * 2. Else `room.steward_id`
 * 3. Else sole participant if `participants.length === 1`
 * 4. Else nobody
 */
export function resolveRoomWakeTargets(
  text: string,
  room: Pick<Room, 'steward_id' | 'participants'>,
): { targets: RoomParticipant[]; reason: 'mentions' | 'steward' | 'sole' | 'none' } {
  const byId = new Map(room.participants.map((p) => [p.agent_id, p]))
  const mentionedIds = parseRoomMentions(text, room.participants)
  if (mentionedIds.length > 0) {
    const targets = mentionedIds
      .map((id) => byId.get(id))
      .filter((p): p is RoomParticipant => Boolean(p))
    if (targets.length > 0) return { targets, reason: 'mentions' }
  }
  const steward = byId.get(room.steward_id)
  if (steward) return { targets: [steward], reason: 'steward' }
  if (room.participants.length === 1) {
    return { targets: [room.participants[0]!], reason: 'sole' }
  }
  return { targets: [], reason: 'none' }
}

/** Filter room participants for the `@` autocomplete dropdown. */
export function filterRoomMentionParticipants(
  participants: readonly RoomParticipant[],
  query: string,
): RoomParticipant[] {
  const q = query.trim().toLowerCase()
  if (!q) return [...participants]
  return participants.filter((p) => {
    const hay = [
      p.label,
      p.agent_id,
      p.kind,
      participantKindLabel(p.kind),
      p.agent_type ?? '',
      p.node_id ?? '',
      p.specialist_id ?? '',
    ]
      .join(' ')
      .toLowerCase()
    return hay.includes(q)
  })
}

const KNOWN_NODE_AGENT_LABELS: Record<string, string> = {
  claude: 'Claude Code',
  codex: 'Codex',
  agy: 'Antigravity',
  pi: 'Pi',
}

/** Discover online node execution agents (`claude`, `codex`, `agy`, `pi`, etc.) as War Room member candidates. */
export function discoverNodeAgentCandidates(nodes: readonly Node[]): RoomMemberInput[] {
  const out: RoomMemberInput[] = []
  const seen = new Set<string>()

  for (const node of nodes) {
    if (node.status !== 'online') continue
    const nodeLabel = node.name?.trim() || node.id
    const discoveredTypes = new Set<string>()

    if (Array.isArray(node.agent_probes)) {
      for (const probe of node.agent_probes) {
        if (probe && probe.available && probe.offline !== true && typeof probe.kind === 'string' && probe.kind.trim()) {
          discoveredTypes.add(probe.kind.trim())
        }
      }
    }

    if (Array.isArray(node.agents)) {
      for (const raw of node.agents) {
        if (typeof raw === 'string' && raw.trim()) {
          discoveredTypes.add(raw.trim())
        } else if (raw && typeof raw === 'object') {
          const rec = raw as { kind?: unknown; offline?: unknown }
          if (typeof rec.kind === 'string' && rec.kind.trim() && rec.offline !== true) {
            discoveredTypes.add(rec.kind.trim())
          }
        }
      }
    }

    for (const agentType of discoveredTypes) {
      const agentId = `${node.id}:${agentType}`
      if (seen.has(agentId)) continue
      seen.add(agentId)
      const friendly = KNOWN_NODE_AGENT_LABELS[agentType.toLowerCase()] ?? agentType
      out.push({
        agent_id: agentId,
        kind: 'node_agent',
        label: `${friendly} (${nodeLabel})`,
        node_id: node.id,
        agent_type: agentType,
      })
    }
  }

  return out
}

/**
 * Group anchored `steer` messages cleanly under the target message they steered (Eta insert-message UX),
 * while keeping unanchored or out-of-window steers visible as regular timeline rows.
 */
export function indexRoomSteerMessages(messages: readonly RoomMessage[]): {
  rows: RoomMessage[]
  steersByAnchor: Map<string, RoomMessage[]>
} {
  const visibleIds = new Set(messages.map((m) => m.id))
  const steersByAnchor = new Map<string, RoomMessage[]>()
  const rows: RoomMessage[] = []

  for (const msg of messages) {
    if (msg.kind === 'steer' && msg.reply_to_id && msg.reply_to_id !== msg.id && visibleIds.has(msg.reply_to_id)) {
      const list = steersByAnchor.get(msg.reply_to_id)
      if (list) list.push(msg)
      else steersByAnchor.set(msg.reply_to_id, [msg])
      continue
    }
    rows.push(msg)
  }

  return { rows, steersByAnchor }
}
