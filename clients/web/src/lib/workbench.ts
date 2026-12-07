import { useCallback, useEffect, useRef, useState } from 'react'
import { conn, useConn } from '../conn/client.ts'

export type NavTab = 'chat' | 'work' | 'reflect' | 'self' | 'kb' | 'settings'
export type PrimaryNavTab = Exclude<NavTab, 'settings'>
export type WorkTab = 'approvals' | 'matters' | 'tasks' | 'tidy'
export const WORK_TAB_EVENT = 'ut:work-tab'

export const KB_AUTO_COLLAPSE_SIDEBAR_MAX_WIDTH = 1500

export interface NavShortcutEventLike {
  key: string
  metaKey?: boolean
  ctrlKey?: boolean
  altKey?: boolean
  shiftKey?: boolean
  isComposing?: boolean
  keyCode?: number
  defaultPrevented?: boolean
  target?: unknown
}

/** Return true when a DOM event target / activeElement is an editable field that owns keyboard input. */
export function isEditableEventTarget(target: unknown): boolean {
  if (!target || typeof target !== 'object') return false
  const el = target as {
    tagName?: unknown
    isContentEditable?: unknown
    getAttribute?: (name: string) => string | null
    closest?: (sel: string) => unknown
  }
  const tag = typeof el.tagName === 'string' ? el.tagName.toUpperCase() : ''
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return true
  if (el.isContentEditable === true) return true
  if (typeof el.getAttribute === 'function') {
    const ce = el.getAttribute('contenteditable')
    if (ce === '' || ce === 'true' || ce === 'plaintext-only') return true
  }
  if (typeof el.closest === 'function') {
    if (
      el.closest(
        'input, textarea, select, [contenteditable="true"], [contenteditable=""], [contenteditable="plaintext-only"]',
      )
    ) {
      return true
    }
  }
  return false
}

/**
 * Resolve primary navigation shortcuts (`⌘1`–`⌘5` / `Ctrl+1`–`Ctrl+5`).
 * Ignores IME composition, extra modifiers (`Shift`/`Alt`), already-handled events,
 * and events originating inside editable inputs/textareas/contentEditable elements.
 */
export function resolveWorkbenchNavShortcut(
  ev: NavShortcutEventLike,
  activeElement?: unknown,
): PrimaryNavTab | null {
  if (ev.defaultPrevented) return null
  if (ev.isComposing || ev.keyCode === 229) return null
  if (!(ev.metaKey || ev.ctrlKey)) return null
  if (ev.altKey || ev.shiftKey) return null
  if (isEditableEventTarget(ev.target) || isEditableEventTarget(activeElement)) return null
  switch (ev.key) {
    case '1':
      return 'chat'
    case '2':
      return 'work'
    case '3':
      return 'reflect'
    case '4':
      return 'self'
    case '5':
      return 'kb'
    default:
      return null
  }
}

/** Auto-collapse the outer shell sidebar when entering the 3-pane `知识` view on <=1500px desktop widths. */
export function shouldAutoCollapseSidebarForKb(args: {
  activeTab: NavTab
  viewportWidth: number
}): boolean {
  return (
    args.activeTab === 'kb' &&
    Number.isFinite(args.viewportWidth) &&
    args.viewportWidth > 0 &&
    args.viewportWidth <= KB_AUTO_COLLAPSE_SIDEBAR_MAX_WIDTH
  )
}

/** Ask App.tsx to open WorkView directly on a specific sub-tab (works even before WorkView mounts). */
export function dispatchWorkTab(tab: WorkTab): void {
  if (typeof window === 'undefined') return
  window.dispatchEvent(new CustomEvent<{ tab: WorkTab }>(WORK_TAB_EVENT, { detail: { tab } }))
}

export type SettingsPane =
  | 'profile'
  | 'appearance'
  | 'shortcuts'
  | 'connectors'
  | 'models'
  | 'jobs'
  | 'memory'
  | 'secrets'
  | 'devices'
  | 'status'
  | 'config'

export type OpenSettingsOpts = { configFile?: string }
export type OpenSettingsHandler = (pane: SettingsPane, opts?: OpenSettingsOpts) => void

export type ArtifactContentKind = 'markdown' | 'code' | 'text' | 'diff' | 'image' | 'html'

export type InspectorEntitySelection =
  | { kind: 'approval'; id: string }
  | { kind: 'matter'; id: string }
  | { kind: 'task'; id: string }
  | { kind: 'event'; id: string }
  | { kind: 'crosscheck'; id: string }
  | { kind: 'reading'; id: string }
  | { kind: 'outlook'; id: string }
  | { kind: 'review'; id: string }
  | { kind: 'self_item'; id: string }
  | { kind: 'proposal'; id: string }
  | { kind: 'trace'; id: string }

export type ArtifactSelection = {
  kind: 'artifact'
  id: string
  name: string
  mime: string
  size?: number
  blobRef?: string
  contentKind?: ArtifactContentKind
  inlineText?: string
  backTo?: InspectorEntitySelection
}

export type InspectorSelection = InspectorEntitySelection | ArtifactSelection | null

/** Read a persisted number from localStorage, clamped to [min, max]. */
export function usePersistedWidth(key: string, initial: number, min: number, max: number) {
  const [width, setWidth] = useState<number>(() => {
    try {
      const raw = localStorage.getItem(key)
      const n = raw ? Number(raw) : NaN
      if (Number.isFinite(n)) return Math.min(max, Math.max(min, n))
    } catch { /* ignore */ }
    return initial
  })

  const setClamped = useCallback(
    (next: number) => {
      const clamped = Math.min(max, Math.max(min, Math.round(next)))
      setWidth(clamped)
      try { localStorage.setItem(key, String(clamped)) } catch { /* ignore */ }
    },
    [key, min, max],
  )

  return [width, setClamped, () => setClamped(initial)] as const
}

export function usePersistedBool(key: string, initial: boolean) {
  const [val, setVal] = useState<boolean>(() => {
    try {
      const raw = localStorage.getItem(key)
      if (raw === '1') return true
      if (raw === '0') return false
    } catch { /* ignore */ }
    return initial
  })

  const set = useCallback(
    (next: boolean | ((prev: boolean) => boolean)) => {
      setVal((prev) => {
        const v = typeof next === 'function' ? next(prev) : next
        try { localStorage.setItem(key, v ? '1' : '0') } catch { /* ignore */ }
        return v
      })
    },
    [key],
  )

  return [val, set] as const
}

// ── Bounded RAM-Only SWR Cache for useHubGet (never touches localStorage/disk) ────────────────────────────────

export const HUB_GET_CACHE_LIMIT = 64

export type MemorySwrCache<V = unknown> = {
  /** Pure read without mutating LRU order (safe during React render). */
  peek: (key: string) => { hit: true; value: V } | { hit: false }
  /** Read and promote entry to most-recently-used. */
  get: (key: string) => { hit: true; value: V } | { hit: false }
  set: (key: string, value: V) => void
  delete: (key: string) => void
  clear: () => void
  size: () => number
}

export function createMemorySwrCache<V = unknown>(maxEntries = HUB_GET_CACHE_LIMIT): MemorySwrCache<V> {
  const map = new Map<string, V>()
  const cap = Math.max(1, Math.floor(maxEntries))
  return {
    peek(key: string) {
      if (!map.has(key)) return { hit: false } as const
      return { hit: true, value: map.get(key)! } as const
    },
    get(key: string) {
      if (!map.has(key)) return { hit: false } as const
      const value = map.get(key)!
      map.delete(key)
      map.set(key, value)
      return { hit: true, value } as const
    },
    set(key: string, value: V) {
      if (map.has(key)) map.delete(key)
      map.set(key, value)
      while (map.size > cap) {
        const oldest = map.keys().next().value
        if (oldest === undefined) break
        map.delete(oldest)
      }
    },
    delete(key: string) {
      map.delete(key)
    },
    clear() {
      map.clear()
    },
    size() {
      return map.size
    },
  }
}

const hubGetCache = createMemorySwrCache<unknown>(HUB_GET_CACHE_LIMIT)
let hubGetCacheResetWired = false

function ensureHubGetCacheResetOnUnpair(): void {
  if (hubGetCacheResetWired) return
  hubGetCacheResetWired = true
  conn.subscribe((s) => {
    if (s.s === 'stopped') hubGetCache.clear()
  })
}

export function clearHubGetCache(): void {
  hubGetCache.clear()
}

/** Clean typed GET helper over Noise NK `conn.request` with bounded in-memory SWR cache (RAM only). */
export function useHubGet<T>(
  path: string | null,
  query?: Record<string, string>,
  parse?: (body: unknown) => T,
): { data: T | null; loading: boolean; error: string | null; reload: () => void } {
  const c = useConn()
  // Results are tagged with the resource they came from: after path/query changes, the previous
  // resource's data must not be shown (or saved/acted on) as if it belonged to the new one.
  // Switching back to a previously visited resource hits the RAM-only SWR cache immediately
  // and refreshes quietly in the background without an empty/loading flash.
  const qKey = query ? JSON.stringify(query) : ''
  const resKey = path ? `${path}?${qKey}` : null
  const parseRef = useRef(parse)
  parseRef.current = parse

  const readCached = (key: string | null, touch: boolean): { hit: boolean; data: T | null } => {
    if (!key) return { hit: false, data: null }
    const entry = touch ? hubGetCache.get(key) : hubGetCache.peek(key)
    if (!entry.hit) return { hit: false, data: null }
    try {
      const parsed = parseRef.current ? parseRef.current(entry.value) : (entry.value as T)
      return { hit: true, data: parsed }
    } catch {
      return { hit: false, data: null }
    }
  }

  const [result, setResult] = useState<{ key: string | null; data: T | null; error: string | null }>(() => {
    const cached = readCached(resKey, false)
    return cached.hit ? { key: resKey, data: cached.data, error: null } : { key: null, data: null, error: null }
  })
  const [loading, setLoading] = useState(false)
  const [tick, setTick] = useState(0)

  const reload = useCallback(() => setTick((t) => t + 1), [])

  useEffect(() => {
    ensureHubGetCacheResetOnUnpair()
    const key = resKey
    const cached = readCached(key, true)
    if (!path || c.s !== 'live') {
      if (cached.hit) {
        setResult((r) => (r.key === key && r.data !== null ? r : { key, data: cached.data, error: null }))
      }
      setLoading(false)
      return
    }
    let active = true
    setLoading(!cached.hit)
    setResult((r) =>
      r.key === key
        ? { ...r, error: null }
        : cached.hit
          ? { key, data: cached.data, error: null }
          : { key, data: null, error: null },
    )
    void conn
      .request('GET', path, query ? { query } : undefined)
      .then((res) => {
        if (!active) return
        if (res.status >= 200 && res.status < 300) {
          try {
            const parsed = parseRef.current ? parseRef.current(res.body) : (res.body as T)
            if (key) hubGetCache.set(key, res.body)
            setResult({ key, data: parsed, error: null })
          } catch (e) {
            setResult((r) => ({ ...r, key, error: e instanceof Error ? e.message : '数据解析失败' }))
          }
        } else {
          const msg = (res.body as { error?: string } | null)?.error
          setResult((r) => ({ ...r, key, error: msg ? `${res.status}: ${msg}` : `请求失败（${res.status}）` }))
        }
      })
      .catch((e) => {
        if (!active) return
        setResult((r) => ({ ...r, key, error: e instanceof Error ? e.message : '连接中断' }))
      })
      .finally(() => {
        if (active) setLoading(false)
      })
    return () => {
      active = false
      setLoading(false)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [path, qKey, c.s, tick])

  const fresh = result.key !== null && result.key === resKey
  let data: T | null = fresh ? result.data : null
  if (!fresh && resKey) {
    const cached = readCached(resKey, false)
    if (cached.hit) data = cached.data
  }
  return { data, loading: fresh ? loading : !data && loading, error: fresh ? result.error : null, reload }
}

/** Local YYYY-MM-DD date string shifted by offsetDays (0 = today, -6 = 6 days ago). */
export function localDateStr(offsetDays = 0): string {
  const d = new Date()
  d.setDate(d.getDate() + offsetDays)
  const y = d.getFullYear()
  const m = String(d.getMonth() + 1).padStart(2, '0')
  const day = String(d.getDate()).padStart(2, '0')
  return `${y}-${m}-${day}`
}

// ── Cross-Pane Composer Insert Event Bus ──────────────────────────────────────────────────────────────────────

export const COMPOSER_INSERT_EVENT = 'ut:composer-insert'

/** Insert text (e.g. `@path/to/file.ts `) into the active chat or war room composer. */
export function dispatchComposerInsert(text: string): void {
  if (typeof window === 'undefined' || !text) return
  window.dispatchEvent(new CustomEvent<{ text: string }>(COMPOSER_INSERT_EVENT, { detail: { text } }))
}

export function formatFileMention(filePath: string, line?: number | null): string {
  const clean = filePath.trim().replace(/^\/+/, '')
  if (!clean) return ''
  const suffix = typeof line === 'number' && Number.isInteger(line) && line > 0 ? `:${line}` : ''
  return `@${clean}${suffix} `
}

// ── Quote Selection Helpers ───────────────────────────────────────────────────────────────────────────────────

/** Format selected reply text as a Markdown blockquote (`> line`) followed by a blank line. */
export function formatQuoteMarkdown(raw: string): string {
  const normalized = raw.replace(/\r\n?/g, '\n').trim()
  if (!normalized) return ''
  const quoted = normalized
    .split('\n')
    .map((line) => (line.length > 0 ? `> ${line}` : '>'))
    .join('\n')
  return `${quoted}\n\n`
}

/** Merge a newly quoted snippet into the current draft without clobbering existing text. */
export function mergeQuoteIntoDraft(currentDraft: string, rawSelection: string): string {
  const quote = formatQuoteMarkdown(rawSelection)
  if (!quote) return currentDraft
  if (!currentDraft.trim()) return quote
  return `${currentDraft.trimEnd()}\n\n${quote}`
}

export type QuotePressGuard = {
  isPressing: () => boolean
  pressStart: () => void
  onSelectionEmpty: () => boolean
  pressEnd: (onDeferredClear: () => void) => void
  reset: () => void
}

/**
 * Pure state machine guarding the floating Quote button against pointer-down selection clearing:
 * while pressing down on the button, empty selectionchange events are deferred until release so
 * clicking Quote always captures the selected text before clearing.
 */
export function createQuotePressGuard(): QuotePressGuard {
  let pressing = false
  let clearedDuringPress = false
  let releaseTimer: ReturnType<typeof setTimeout> | null = null

  const cancelRelease = () => {
    if (releaseTimer !== null) {
      clearTimeout(releaseTimer)
      releaseTimer = null
    }
  }

  const reset = () => {
    cancelRelease()
    pressing = false
    clearedDuringPress = false
  }

  return {
    isPressing: () => pressing,
    pressStart: () => {
      cancelRelease()
      if (pressing) return
      pressing = true
      clearedDuringPress = false
    },
    /** Returns true if the clear should be deferred (button is currently being pressed). */
    onSelectionEmpty: () => {
      if (!pressing) return false
      clearedDuringPress = true
      return true
    },
    pressEnd: (onDeferredClear: () => void) => {
      if (!pressing) return
      cancelRelease()
      releaseTimer = setTimeout(() => {
        releaseTimer = null
        const shouldClear = clearedDuringPress
        pressing = false
        clearedDuringPress = false
        if (shouldClear) onDeferredClear()
      }, 0)
    },
    reset,
  }
}

// ── Folded Long-Paste Helpers ─────────────────────────────────────────────────────────────────────────────────

export const PASTE_FOLD_MAX_LINES = 6
export const PASTE_FOLD_MAX_CHARS = 800

export type FoldedPaste = {
  id: string
  index: number
  text: string
  lines: number
  chars: number
}

export function countTextLines(text: string): number {
  if (!text) return 0
  return text.replace(/\r\n?/g, '\n').split('\n').length
}

/** Collapse pastes longer than 6 lines or 800 characters into chips above the composer textarea. */
export function shouldFoldPaste(text: string): boolean {
  if (!text) return false
  return countTextLines(text) > PASTE_FOLD_MAX_LINES || text.length > PASTE_FOLD_MAX_CHARS
}

export function createFoldedPaste(text: string, index: number, id?: string): FoldedPaste {
  const normalized = text.replace(/\r\n?/g, '\n')
  return {
    id: id ?? `paste-${Date.now().toString(36)}-${index}`,
    index,
    text: normalized,
    lines: countTextLines(normalized),
    chars: normalized.length,
  }
}

/** Combine typed composer draft and folded paste chips into one clean message payload. */
export function composeDraftWithFoldedPastes(draft: string, pastes: readonly FoldedPaste[]): string {
  const parts: string[] = []
  const trimmedDraft = draft.trim()
  if (trimmedDraft) parts.push(trimmedDraft)
  for (const p of pastes) {
    const clean = p.text.trim()
    if (clean) parts.push(clean)
  }
  return parts.join('\n\n')
}

// ── Context Ring Helpers ──────────────────────────────────────────────────────────────────────────────────────

export type ContextRingTone = 'normal' | 'warn' | 'danger'

export function contextRingTone(pct: number): ContextRingTone {
  if (pct >= 90) return 'danger'
  if (pct >= 75) return 'warn'
  return 'normal'
}

export function formatTokenCount(tokens: number): string {
  if (!Number.isFinite(tokens) || tokens < 0) return '0'
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(1)}M`
  if (tokens >= 10_000) return `${Math.round(tokens / 1000)}k`
  if (tokens >= 1000) return `${(tokens / 1000).toFixed(1)}k`
  return String(Math.round(tokens))
}

// ── Image Lightbox Helpers ────────────────────────────────────────────────────────────────────────────────────

export const LIGHTBOX_MIN_ZOOM = 0.5
export const LIGHTBOX_MAX_ZOOM = 4
export const LIGHTBOX_ZOOM_STEP = 0.25

export function clampLightboxZoom(zoom: number): number {
  if (!Number.isFinite(zoom)) return 1
  const clamped = Math.min(LIGHTBOX_MAX_ZOOM, Math.max(LIGHTBOX_MIN_ZOOM, zoom))
  return Math.round(clamped * 100) / 100
}

/** Strictly allow only same-origin memory `blob:` or safe bitmap `data:image/*;base64,` URLs (no SVG/remote). */
export function isSafeLightboxSrc(src: string | null | undefined): boolean {
  if (!src) return false
  if (src.startsWith('blob:')) return true
  return /^data:image\/(?:png|jpeg|webp|gif);base64,/i.test(src)
}

// ── Failed Optimistic Delivery Recovery Helpers ───────────────────────────────────────────────────────────────

export type FailedSendAttachment = {
  id: string
  name: string
  mime: string
  data_b64: string
  size: number
  previewDataUrl?: string
}

export type FailedSendItem = {
  id: string
  text: string
  error: string
  ts: number
  tier: 'chat' | 'work' | 'light' | 'expert'
  thinking: boolean
  attachments?: FailedSendAttachment[]
}

export function mergeFailedIntoDraft(currentDraft: string, failedText: string): string {
  const cleanFailed = failedText.trim()
  if (!cleanFailed) return currentDraft
  if (!currentDraft.trim()) return cleanFailed
  return `${cleanFailed}\n\n${currentDraft}`
}

/** Re-attach failed send files/images when returning a failed message to composer without duplicating or exceeding cap. */
export function mergeFailedAttachments<T extends FailedSendAttachment>(
  current: readonly T[],
  recovered: readonly T[] | undefined,
  maxCount = 4,
): T[] {
  if (!recovered || recovered.length === 0) return [...current]
  const seen = new Set(current.map((a) => a.id))
  const next: T[] = [...current]
  for (const item of recovered) {
    if (next.length >= maxCount) break
    if (seen.has(item.id)) continue
    seen.add(item.id)
    next.push(item)
  }
  return next
}

// ── Global Command Palette Search & Recent History Helpers ────────────────────────────────────────────────────

export type PaletteScope = 'all' | 'messages' | 'pages' | 'kb' | 'tasks' | 'matters' | 'rooms' | 'actions'

export function parseSearchPrefix(raw: string): { scope: PaletteScope | null; query: string } {
  if (raw.startsWith('#')) return { scope: 'tasks', query: raw.slice(1).trimStart() }
  if (raw.startsWith('@')) return { scope: 'rooms', query: raw.slice(1).trimStart() }
  if (raw.startsWith('>')) return { scope: 'actions', query: raw.slice(1).trimStart() }
  return { scope: null, query: raw }
}

export type HighlightSegment = { text: string; match: boolean }

/** Pure plain-text splitter for search hit highlighting (zero raw HTML sinks). */
export function highlightMatchSegments(text: string, query: string): HighlightSegment[] {
  if (!text) return []
  const tokens = query
    .trim()
    .split(/\s+/)
    .map((t) => t.trim())
    .filter((t) => t.length > 0)
  if (tokens.length === 0) return [{ text, match: false }]

  const escaped = tokens
    .sort((a, b) => b.length - a.length)
    .map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))
  const re = new RegExp(`(${escaped.join('|')})`, 'gi')
  const parts = text.split(re)
  const out: HighlightSegment[] = []
  for (let i = 0; i < parts.length; i++) {
    const seg = parts[i]!
    if (!seg) continue
    out.push({ text: seg, match: i % 2 === 1 })
  }
  return out.length > 0 ? out : [{ text, match: false }]
}

export function parseSearchHitRef(ref: string): { kind: string; id: string } | null {
  const idx = ref.indexOf(':')
  if (idx <= 0) return null
  const kind = ref.slice(0, idx).trim()
  const id = ref.slice(idx + 1).trim()
  if (!kind || !id) return null
  return { kind, id }
}

export type RecentVisitedKind = 'thread' | 'room' | 'matter' | 'task' | 'page'

export type RecentVisitedItem = {
  kind: RecentVisitedKind
  id: string
  title: string
  ts: number
}

export const RECENT_VISITED_KEY = 'ut.recentVisited.v1'
export const MAX_RECENT_VISITED = 10

function defaultRecentStorage(): Pick<Storage, 'getItem' | 'setItem'> | null {
  try {
    return typeof localStorage !== 'undefined' ? localStorage : null
  } catch {
    return null
  }
}

export function loadRecentVisited(
  storage: Pick<Storage, 'getItem'> | null = defaultRecentStorage(),
): RecentVisitedItem[] {
  if (!storage) return []
  try {
    const raw = storage.getItem(RECENT_VISITED_KEY)
    if (!raw) return []
    const parsed = JSON.parse(raw) as unknown
    if (!Array.isArray(parsed)) return []
    const validKinds = new Set<RecentVisitedKind>(['thread', 'room', 'matter', 'task', 'page'])
    const out: RecentVisitedItem[] = []
    for (const item of parsed) {
      if (!item || typeof item !== 'object') continue
      const rec = item as Partial<RecentVisitedItem>
      if (
        typeof rec.kind === 'string' &&
        validKinds.has(rec.kind as RecentVisitedKind) &&
        typeof rec.id === 'string' &&
        rec.id.trim() &&
        typeof rec.title === 'string' &&
        rec.title.trim()
      ) {
        out.push({
          kind: rec.kind as RecentVisitedKind,
          id: rec.id,
          title: rec.title,
          ts: typeof rec.ts === 'number' && Number.isFinite(rec.ts) ? rec.ts : 0,
        })
      }
    }
    return out.slice(0, MAX_RECENT_VISITED)
  } catch {
    return []
  }
}

export function recordRecentVisited(
  item: Omit<RecentVisitedItem, 'ts'> & { ts?: number },
  storage: Pick<Storage, 'getItem' | 'setItem'> | null = defaultRecentStorage(),
): RecentVisitedItem[] {
  const prev = loadRecentVisited(storage)
  const entry: RecentVisitedItem = {
    kind: item.kind,
    id: item.id,
    title: item.title.trim() || item.id,
    ts: item.ts ?? Date.now(),
  }
  const next = [entry, ...prev.filter((x) => !(x.kind === entry.kind && x.id === entry.id))].slice(
    0,
    MAX_RECENT_VISITED,
  )
  try {
    storage?.setItem(RECENT_VISITED_KEY, JSON.stringify(next))
  } catch {
    /* ignore quota errors */
  }
  return next
}

// ── Workspace Files Browser Helpers ───────────────────────────────────────────────────────────────────────────

export function directoryBreadcrumbs(relPath: string): { label: string; path: string }[] {
  const clean = relPath.replace(/^\/+|\/+$/g, '')
  if (!clean) return []
  const segs = clean.split('/').filter(Boolean)
  const out: { label: string; path: string }[] = []
  let acc = ''
  for (const s of segs) {
    acc = acc ? `${acc}/${s}` : s
    out.push({ label: s, path: acc })
  }
  return out
}

export function parentWorkspacePath(relPath: string): string {
  const clean = relPath.replace(/^\/+|\/+$/g, '')
  if (!clean) return ''
  const idx = clean.lastIndexOf('/')
  return idx > 0 ? clean.slice(0, idx) : ''
}

export function filterWorkspaceEntries<T extends { name: string; path: string; kind: string }>(
  entries: readonly T[],
  query: string,
): T[] {
  const q = query.trim().toLowerCase()
  const filtered = q
    ? entries.filter((e) => e.name.toLowerCase().includes(q) || e.path.toLowerCase().includes(q))
    : [...entries]
  return filtered.sort((a, b) => {
    const aDir = a.kind === 'dir' ? 0 : 1
    const bDir = b.kind === 'dir' ? 0 : 1
    if (aDir !== bDir) return aDir - bDir
    return a.name.localeCompare(b.name)
  })
}

const WORKSPACE_EXT_LANG: Record<string, string> = {
  '.ts': 'ts',
  '.tsx': 'tsx',
  '.mts': 'ts',
  '.cts': 'ts',
  '.js': 'js',
  '.jsx': 'jsx',
  '.mjs': 'js',
  '.cjs': 'js',
  '.json': 'json',
  '.yaml': 'yaml',
  '.yml': 'yaml',
  '.py': 'python',
  '.go': 'go',
  '.rs': 'rust',
  '.sql': 'sql',
  '.css': 'css',
  '.scss': 'css',
  '.xml': 'xml',
  '.html': 'xml',
  '.md': 'markdown',
  '.markdown': 'markdown',
  '.sh': 'bash',
  '.bash': 'bash',
  '.zsh': 'bash',
  '.toml': 'ini',
  '.ini': 'ini',
  '.dockerfile': 'dockerfile',
}

export function inferCodeLangFromPath(filePath: string): string {
  const clean = filePath.trim()
  const base = clean.slice(Math.max(clean.lastIndexOf('/'), clean.lastIndexOf('\\')) + 1)
  if (base.toLowerCase() === 'dockerfile') return 'dockerfile'
  const dot = base.lastIndexOf('.')
  if (dot <= 0) return ''
  return WORKSPACE_EXT_LANG[base.slice(dot).toLowerCase()] ?? ''
}

// ── Waiting Triage & Reconnecting Banner Helpers ──────────────────────────────────────────────────────────────

export function clampTriageIndex(index: number, count: number): number {
  if (count <= 0) return 0
  return Math.max(0, Math.min(count - 1, index))
}

export function stepTriageIndex(index: number, delta: 1 | -1, count: number): number {
  if (count <= 0) return 0
  return (clampTriageIndex(index, count) + delta + count) % count
}

/**
 * Show the non-shifting ReconnectingBanner only when paired and a previously live session drops
 * (or an uncached action explicitly fails while disconnected), never during initial cold start.
 */
export function shouldShowReconnectingBanner(args: {
  connState: string
  hadLiveSession: boolean
  uncachedFailure?: boolean
  hasPairing: boolean
}): boolean {
  if (!args.hasPairing) return false
  if (args.connState === 'live' || args.connState === 'unpaired') return false
  return Boolean(args.hadLiveSession || args.uncachedFailure)
}

// ── Issue #254 Perceived Latency, Optimistic Overlay & Information Scent Helpers ─────────────────────────────

/** Overlay live/optimistic `store` event records onto GET-fetched event arrays so w5.patchEvent shows immediately. */
export function mergeStoreEvents<E extends { id: string }>(
  fetched: readonly E[] | undefined,
  storeEvents: readonly { data: E }[],
): E[] {
  if (!fetched || fetched.length === 0) return []
  if (storeEvents.length === 0) return [...fetched]
  const byId = new Map(storeEvents.map((r) => [r.data.id, r.data]))
  return fetched.map((ev) => byId.get(ev.id) ?? ev)
}

/** Filter out expanded tool live streams (`tool !== undefined`) so ChatTimeline only renders assistant bubbles. */
export function selectAssistantLiveStreams<T extends { tool?: string }>(live: readonly T[]): T[] {
  return live.filter((l) => l.tool === undefined)
}

/** Compute clear scroll-to-bottom pill copy & tone when scrolled up during streaming or new incoming messages. */
export function scrollToBottomPillMeta(args: {
  isStreaming: boolean
  unreadCount: number
}): { label: string; highlight: boolean } {
  if (args.isStreaming) return { label: '正在回复', highlight: true }
  if (args.unreadCount > 0) return { label: '有新消息', highlight: true }
  return { label: '回到底部', highlight: false }
}

const APPROVAL_KIND_LABELS: Record<string, string> = {
  send: '发消息确认',
  plan: '行动方案确认',
  glance: '节点授权',
  ask: '节点提问',
  proposal: '改进提案',
  rollback: '回滚确认',
}

export function approvalKindLabel(kind: string): string {
  return APPROVAL_KIND_LABELS[kind] ?? kind
}

/** Collapse WarRoom's members rail by default when the shell Inspector is open so layout stays ≤ 3 columns. */
export function defaultWarRoomMembersOpen(args: {
  inspectorOpenProp?: boolean
  hasInspectorDom?: boolean
  persistedInspectorRaw?: string | null
}): boolean {
  if (args.inspectorOpenProp !== undefined) return !args.inspectorOpenProp
  if (args.hasInspectorDom) return false
  if (args.persistedInspectorRaw === '0') return true
  return false
}


