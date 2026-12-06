// Pure ergonomics helpers for ChatView (#194):
// 1. Borderless WorkLog summaries, #186 task_* arg extraction, and live elapsed-time formatting.
// 2. "Type-to-focus" keydown guard matrix (excludes shortcuts, IME composing, open overlays, editable elements).
// 3. Visible queued-message bar selection, draft merge, and withdraw/edit/steer orchestration.
// 4. LocalStorage-backed per-thread draft persistence with bounded capacity & non-blocking error reporting.
//
// Plain TS without JSX or React imports so `node --test` can exercise every branch directly.
import type { Input, Item, Run, Task, Thread } from '../../../../protocol/api/entities.ts'
import type { WriteResult } from '../../../shared/src/conn/writes.ts'
import type { TimelineRow } from '../../../shared/src/store/store.ts'
import { isComposingKey } from '../../../shared/src/render/ime.ts'
import { steerOutcome } from '../../../shared/src/task/status.ts'

// ── 1. WorkLog headlines, labels, and elapsed timers ──────────────────────────────────────────────────────────

export const KEY_ARG_BY_TOOL: Record<string, readonly string[]> = {
  read_file: ['path', 'file_path'],
  write_file: ['path', 'file_path'],
  memory_read: ['path'],
  memory_search: ['q', 'query'],
  kb_search: ['query', 'q'],
  kb_claims: ['query', 'entity', 'status'],
  kb_read_chunk: ['artifact_id', 'path'],
  kb_outline: ['artifact_id', 'path'],
  kb_browse: ['domain', 'kind'],
  bash: ['cmd', 'command'],
  send: ['to', 'channel'],
  reply: ['text'],
  dispatch_task: ['goal', 'repo'],
  task_start: ['goal', 'repo'],
  task_list: ['status'],
  task_steer: ['task_id', 'message', 'text', 'id'],
  task_stop: ['task_id', 'id'],
  task_cancel: ['task_id', 'id'],
  lens_reading: ['question', 'lens', 'method'],
  readings_query: ['lens', 'period', 'matter_id'],
  reading_revisit: ['text', 'feeling', 'reading_id'],
  crosscheck_submit: ['question', 'kind'],
}

export const TOOL_LABEL_ZH: Record<string, string> = {
  memory_read: '读记忆',
  memory_write: '写记忆',
  memory_search: '查记忆',
  kb_overview: '看知识库概览',
  kb_search: '搜知识库',
  kb_browse: '浏览知识库',
  kb_claims: '核对事实声明',
  kb_read_chunk: '读知识片段',
  kb_outline: '看文档大纲',
  kb_timeline: '看知识时间线',
  kb_people: '查人物脉络',
  kb_recent: '看近期更新',
  kb_views: '看知识视图',
  read_file: '读文件',
  write_file: '写文件',
  bash: '执行命令',
  dispatch_task: '派发后台任务',
  task_start: '派发后台任务',
  task_list: '查看后台任务',
  task_steer: '给后台任务插话',
  task_stop: '暂停后台任务',
  task_cancel: '取消后台任务',
  matter_list: '查事项列表',
  matter_update: '更新事项',
  lens_reading: '排盘解读',
  readings_query: '查解读账本',
  reading_revisit: '记解读回看',
  crosscheck_submit: '写互参对照',
  send: '起草外发',
  reply: '回复',
}

export function bareToolName(name: string): string {
  return name.replace(/^mcp_untread_/, '')
}

export function friendlyToolName(name: string): string {
  const bare = bareToolName(name)
  return TOOL_LABEL_ZH[bare] ?? bare
}

const LENS_READING_ID_RE = /解读\s*#(\d{1,15})(?!\d)/

/**
 * Extract unique completed `lens_reading` reading IDs from a tool segment.
 * Matches both sync local-engine and async queued tool outputs while rejecting `error:` results.
 */
export function extractReadingIdsFromToolItems(items: readonly Item[]): string[] {
  const seen = new Set<string>()
  const ids: string[] = []
  for (const item of items) {
    if (item.kind !== 'tool' || item.status !== 'done') continue
    if (bareToolName(item.name ?? '') !== 'lens_reading') continue
    const body = asObj(item.body)
    const rawResult = body?.result
    if (typeof rawResult !== 'string') continue
    const trimmed = rawResult.trimStart()
    if (!trimmed || /^error:/i.test(trimmed)) continue
    const match = LENS_READING_ID_RE.exec(trimmed)
    const id = match?.[1]
    if (id && !seen.has(id)) {
      seen.add(id)
      ids.push(id)
    }
  }
  return ids
}

function asObj(v: unknown): Record<string, unknown> | null {
  return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null
}

function compactText(raw: string, maxLen: number): string {
  const compact = raw.replace(/\s+/g, ' ').trim()
  if (compact.length <= maxLen) return compact
  return `${compact.slice(0, Math.max(1, maxLen - 1))}…`
}

function firstNonEmptyString(obj: Record<string, unknown>, keys: readonly string[]): string | null {
  for (const k of keys) {
    const val = obj[k]
    if (typeof val === 'string' && val.trim()) {
      return val.replace(/\s+/g, ' ').trim()
    }
  }
  return null
}

/** Extract a concise semantic one-liner from a tool item (preserves task_id + message summary for task_steer). */
export function toolHeadline(item: Pick<Item, 'name' | 'body'>): { name: string; arg: string | null } {
  const name = item.name || '工具调用'
  const bare = bareToolName(name)
  const body = asObj(item.body)
  const args = asObj(body?.args)
  if (!args) return { name, arg: null }

  if (bare === 'task_steer') {
    const taskId = firstNonEmptyString(args, ['task_id', 'id'])
    const msg = firstNonEmptyString(args, ['message', 'text'])
    if (taskId && msg) {
      const idPart = compactText(taskId, 20)
      const budget = Math.max(16, 56 - idPart.length - 3)
      return { name, arg: `${idPart} · ${compactText(msg, budget)}` }
    }
    const single = taskId ?? msg
    return { name, arg: single ? compactText(single, 56) : null }
  }

  const preferred =
    KEY_ARG_BY_TOOL[bare] ??
    KEY_ARG_BY_TOOL[name] ??
    ['path', 'file_path', 'cmd', 'command', 'q', 'query', 'task_id', 'id', 'url']
  const picked = firstNonEmptyString(args, preferred)
  return { name, arg: picked ? compactText(picked, 56) : null }
}

/** Precise finished duration (e.g. `420ms`, `11.2s`, `1m5s`). */
export function fmtDurationMs(start: number, end: number | null | undefined): string | null {
  if (end == null || !Number.isFinite(start) || !Number.isFinite(end) || end < start) return null
  const ms = end - start
  if (ms < 1000) return `${Math.round(ms)}ms`
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)}s`
  let m = Math.floor(ms / 60_000)
  let s = Math.round((ms % 60_000) / 1000)
  if (s === 60) {
    m += 1
    s = 0
  }
  return `${m}m${s}s`
}

/** Live ticking integer-second duration (e.g. `0s`, `6s`, `1m5s`, `1h02m`). */
export function fmtLiveElapsed(startMs: number | null | undefined, nowMs: number): string | null {
  if (startMs == null || !Number.isFinite(startMs) || startMs <= 0 || !Number.isFinite(nowMs)) return null
  const totalSec = Math.max(0, Math.floor((nowMs - startMs) / 1000))
  if (totalSec < 60) return `${totalSec}s`
  if (totalSec < 3600) {
    const m = Math.floor(totalSec / 60)
    const s = totalSec % 60
    return `${m}m${s}s`
  }
  const h = Math.floor(totalSec / 3600)
  const m = Math.floor((totalSec % 3600) / 60)
  return `${h}h${String(m).padStart(2, '0')}m`
}

export type WorkLogSummary = {
  count: number
  running: boolean
  failed: number
  firstStart: number
  runningHead: { name: string; arg: string | null } | null
  runningVerb: string | null
  liveElapsed: string | null
  totalDur: string | null
  /** Quiet single-line headline text (without trailing chevron). */
  headlineText: string
}

/** Build the T3-Code-inspired borderless single-line WorkLog summary. */
export function summarizeWorkLog(items: readonly Item[], nowMs: number): WorkLogSummary {
  const runningItem = [...items].reverse().find((it) => it.status === 'running')
  const running = Boolean(runningItem)
  const failed = items.filter((it) => it.status === 'error').length
  const firstStart = items.reduce((m, it) => (it.ts > 0 ? Math.min(m, it.ts) : m), items[0]?.ts ?? 0)
  const lastEnd = items.reduce((m, it) => Math.max(m, it.ended ?? 0), 0)
  const runningHead = runningItem ? toolHeadline(runningItem) : null
  const runningVerb = runningHead ? `正在${friendlyToolName(runningHead.name)}` : null
  const liveElapsed = running ? fmtLiveElapsed(firstStart || runningItem?.ts, nowMs) : null
  const totalDur = running ? null : fmtDurationMs(firstStart, lastEnd || null)

  let headlineText: string
  if (running && runningVerb) {
    const stepPart = items.length > 1 ? `（第 ${items.length} 步）` : ''
    headlineText = liveElapsed ? `${runningVerb}${stepPart} · ${liveElapsed}` : `${runningVerb}${stepPart}`
  } else {
    const failPart = failed > 0 ? `（${failed} 步异常）` : ''
    headlineText = totalDur ? `已处理 ${items.length} 步${failPart} · ${totalDur}` : `已处理 ${items.length} 步${failPart}`
  }

  return {
    count: items.length,
    running,
    failed,
    firstStart,
    runningHead,
    runningVerb,
    liveElapsed,
    totalDur,
    headlineText,
  }
}

export const THINKING_SLOW_THRESHOLD_MS = 30_000

export function formatThinkingElapsed(
  run: Pick<Run, 'started'> | undefined,
  fallbackStartedMs: number,
  nowMs: number,
): { elapsed: string; slow: boolean } {
  const base = run?.started != null && Number.isFinite(run.started) && run.started > 0 ? run.started : fallbackStartedMs
  const delta = Math.max(0, nowMs - base)
  const elapsed = fmtLiveElapsed(base, nowMs) ?? '0s'
  return { elapsed, slow: delta >= THINKING_SLOW_THRESHOLD_MS }
}

// ── 2. Type-to-focus composer guard matrix ────────────────────────────────────────────────────────────────────

export type ActiveElementDescriptor = {
  tagName?: string | null
  isContentEditable?: boolean
  role?: string | null
}

export type AutoFocusKeyInput = {
  key: string
  metaKey?: boolean
  ctrlKey?: boolean
  altKey?: boolean
  shiftKey?: boolean
  isComposing?: boolean
  keyCode?: number
  defaultPrevented?: boolean
  activeElement?: ActiveElementDescriptor | null
  hasOpenOverlay?: boolean
  composerAvailable?: boolean
}

const EDITABLE_TAGS = new Set(['INPUT', 'TEXTAREA', 'SELECT'])
const BLOCKING_ACTIVE_ROLES = new Set([
  'textbox',
  'combobox',
  'searchbox',
  'spinbutton',
  'slider',
  'listbox',
  'menu',
  'menuitem',
  'menuitemradio',
  'menuitemcheckbox',
  'option',
])

export function isPrintableCharKey(key: string): boolean {
  if (!key || key === 'Process' || key === 'Dead' || key === 'Unidentified') return false
  // Use code-point length so non-BMP characters (e.g. CJK ext / emoji) count as 1 printable character,
  // while named keys like "Enter", "ArrowDown", "Backspace", "Tab", "Escape" have length > 1.
  const chars = Array.from(key)
  if (chars.length !== 1) return false
  const ch = chars[0]!
  // Exclude Space (native button activation / page scroll) and ASCII control chars.
  if (ch === ' ' || ch.trim().length === 0) return false
  const code = ch.codePointAt(0) ?? 0
  if (code < 0x21 || code === 0x7f) return false
  return true
}

/**
 * Pure guard deciding whether a window-level keydown event on ChatView should auto-focus the composer
 * and let the browser deliver the typed character directly into the textarea.
 */
export function shouldAutoFocusComposer(input: AutoFocusKeyInput): boolean {
  if (input.composerAvailable === false) return false
  if (input.defaultPrevented) return false
  if (input.hasOpenOverlay) return false
  if (input.metaKey || input.ctrlKey || input.altKey) return false
  if (isComposingKey({ key: input.key, isComposing: input.isComposing, keyCode: input.keyCode })) return false
  if (!isPrintableCharKey(input.key)) return false

  const active = input.activeElement
  if (active) {
    const tag = active.tagName ? active.tagName.toUpperCase() : ''
    if (EDITABLE_TAGS.has(tag)) return false
    if (active.isContentEditable) return false
    const role = active.role ? active.role.toLowerCase() : ''
    if (role && BLOCKING_ACTIVE_ROLES.has(role)) return false
  }

  return true
}

const OVERLAY_SELECTORS = [
  'dialog[open]:not([data-closing])',
  '[aria-modal="true"]:not([data-closing])',
  '[role="dialog"]:not([data-closing])',
  '[role="alertdialog"]:not([data-closing])',
  '[role="menu"]:not([data-closing])',
  '[role="listbox"]:not([data-closing])',
].join(', ')

/** Detect whether any modal dialog, command palette, menu, or popover is open in the document. */
export function hasBlockingOverlay(doc: { querySelector: (sel: string) => unknown } | null | undefined): boolean {
  if (!doc) return false
  try {
    return Boolean(doc.querySelector(OVERLAY_SELECTORS))
  } catch {
    return false
  }
}

export function describeActiveElement(el: Element | null | undefined): ActiveElementDescriptor | null {
  if (!el) return null
  const htmlEl = el as Partial<HTMLElement>
  return {
    tagName: el.tagName,
    isContentEditable: Boolean(htmlEl.isContentEditable),
    role: typeof el.getAttribute === 'function' ? el.getAttribute('role') : null,
  }
}

// ── 3. Visible queued-message bar selection, draft merge & actions ────────────────────────────────────────────

const ACTIVE_TASK_QUEUE_STATUSES = new Set(['queued', 'running', 'waiting', 'waiting_node'])

export function selectQueuedInputs(
  rows: readonly TimelineRow[],
  opts: {
    hasActiveRun: boolean
    isTaskThread?: boolean
    taskStatus?: string | null
  },
): Input[] {
  const showTaskQueue = Boolean(
    opts.isTaskThread && (!opts.taskStatus || ACTIVE_TASK_QUEUE_STATUSES.has(opts.taskStatus)),
  )
  if (!opts.hasActiveRun && !showTaskQueue) return []

  const out: Input[] = []
  for (const r of rows) {
    if (r.entity !== 'input') continue
    const inp = r.rec.data as Input
    if (inp.status !== 'received') continue
    if (inp.id.startsWith('op:')) continue
    if (inp.owner === false) continue
    out.push(inp)
  }
  return out
}

export function summarizeQueuedInput(input: Pick<Input, 'text' | 'attachments'>, maxLen = 72): {
  preview: string
  attachmentCount: number
} {
  const attachmentCount = input.attachments?.length ?? 0
  const raw = (input.text ?? '').replace(/\s+/g, ' ').trim()
  if (!raw) {
    return {
      preview: attachmentCount > 0 ? `（含 ${attachmentCount} 个附件）` : '（空消息）',
      attachmentCount,
    }
  }
  return {
    preview: compactText(raw, maxLen),
    attachmentCount,
  }
}

/** Merge a withdrawn queued message back into the composer without clobbering any draft in progress. */
export function mergeWithdrawnIntoDraft(currentDraft: string, withdrawnText: string | null | undefined): string {
  const cleanWithdrawn = (withdrawnText ?? '').trim()
  if (!cleanWithdrawn) return currentDraft
  if (!currentDraft.trim()) return cleanWithdrawn
  return `${cleanWithdrawn}\n${currentDraft}`
}

export function canSteerTaskThread(
  thread: Pick<Thread, 'kind' | 'task_id'> | undefined,
  task: Pick<Task, 'status'> | undefined,
): boolean {
  if (!thread || thread.kind !== 'task' || !thread.task_id) return false
  if (task && task.status === 'cancelled') return false
  return true
}

export type QueuedActionDeps = {
  withdrawInput: (id: string) => Promise<WriteResult>
  steerTask?: (taskId: string, text: string) => Promise<WriteResult>
  getCurrentDraft: () => string
  setDraft: (next: string) => void
  focusComposer?: () => void
}

export type QueuedActionResult =
  | { ok: true; feedback?: string | null }
  | { ok: false; error: string }

/**
 * Orchestrates queued-message bar actions safely:
 * - `edit`: withdraws first; only refills composer draft when withdraw succeeds.
 * - `delete`: withdraws queued input.
 * - `steer`: on task threads, withdraws queued input then sends immediate steer; if steer fails,
 *   restores the text into the draft so the user never loses what they typed.
 */
export async function executeQueuedAction(
  kind: 'edit' | 'delete' | 'steer',
  input: Pick<Input, 'id' | 'text'>,
  deps: QueuedActionDeps,
  taskId?: string | null,
): Promise<QueuedActionResult> {
  const withdrawn = await deps.withdrawInput(input.id)
  if (!withdrawn.ok) {
    return { ok: false, error: withdrawn.error || '这条排队消息可能已经开始处理，暂时无法撤回' }
  }

  if (kind === 'delete') {
    return { ok: true }
  }

  if (kind === 'edit') {
    const merged = mergeWithdrawnIntoDraft(deps.getCurrentDraft(), input.text)
    deps.setDraft(merged)
    deps.focusComposer?.()
    return { ok: true }
  }

  // kind === 'steer'
  const text = (input.text ?? '').trim()
  if (!taskId || !deps.steerTask) {
    deps.setDraft(mergeWithdrawnIntoDraft(deps.getCurrentDraft(), input.text))
    deps.focusComposer?.()
    return { ok: false, error: '当前会话不支持立刻插话，已将消息放回输入框' }
  }
  if (!text) {
    return { ok: false, error: '这条排队消息内容为空，无法插话' }
  }

  const steered = await deps.steerTask(taskId, text)
  if (!steered.ok) {
    deps.setDraft(mergeWithdrawnIntoDraft(deps.getCurrentDraft(), text))
    deps.focusComposer?.()
    return {
      ok: false,
      error: `${steered.error || '立刻插话失败'}（原消息已退回草稿箱）`,
    }
  }
  return {
    ok: true,
    feedback: steerOutcome(steered.body as { applied?: unknown; queued?: unknown } | null | undefined),
  }
}

// ── 4. Persisted per-thread draft store (localStorage + LRU bounds + non-blocking warnings) ───────────────────

export type StorageLike = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>

export const DRAFT_STORAGE_KEY = 'ut.chatDrafts.v1'
export const MAX_DRAFT_THREADS = 30
export const MAX_DRAFT_CHARS = 20_000
export const MAX_TOTAL_DRAFT_CHARS = 120_000

type PersistedDraftEntry = { text: string; updatedAt: number }
type PersistedDraftPayload = { v: 1; drafts: Record<string, PersistedDraftEntry> }

export type DraftSaveResult = {
  ok: boolean
  warning: string | null
}

export type ThreadDraftStore = {
  get: (threadKey: string) => string
  set: (threadKey: string, text: string) => DraftSaveResult
  remove: (threadKey: string) => DraftSaveResult
  keys: () => string[]
  lastWarning: () => string | null
}

function defaultBrowserStorage(): StorageLike | null {
  try {
    return typeof globalThis !== 'undefined' && 'localStorage' in globalThis && globalThis.localStorage
      ? globalThis.localStorage
      : null
  } catch {
    return null
  }
}

function hydrateDrafts(storage: StorageLike | null): {
  entries: Map<string, PersistedDraftEntry>
  warning: string | null
} {
  const entries = new Map<string, PersistedDraftEntry>()
  if (!storage) return { entries, warning: null }
  try {
    const raw = storage.getItem(DRAFT_STORAGE_KEY)
    if (!raw) return { entries, warning: null }
    const parsed = JSON.parse(raw) as Partial<PersistedDraftPayload> | null
    if (!parsed || typeof parsed !== 'object' || !parsed.drafts || typeof parsed.drafts !== 'object') {
      return { entries, warning: null }
    }
    for (const [k, v] of Object.entries(parsed.drafts)) {
      if (!k || !v || typeof v !== 'object') continue
      const rec = v as { text?: unknown; updatedAt?: unknown }
      if (typeof rec.text === 'string' && rec.text.length > 0) {
        entries.set(k, {
          text: rec.text,
          updatedAt: typeof rec.updatedAt === 'number' && Number.isFinite(rec.updatedAt) ? rec.updatedAt : 0,
        })
      }
    }
    return { entries, warning: null }
  } catch {
    return { entries, warning: '读取本地草稿缓存时发生异常，已使用空草稿启动' }
  }
}

function pruneForPersistence(
  source: Map<string, PersistedDraftEntry>,
  protectedKey: string | null,
  limits: { maxThreads: number; maxChars: number; maxTotalChars: number },
): { payload: PersistedDraftPayload; truncatedProtected: boolean } {
  const ordered = [...source.entries()].sort((a, b) => {
    if (a[0] === protectedKey) return -1
    if (b[0] === protectedKey) return 1
    return b[1].updatedAt - a[1].updatedAt
  })

  const drafts: Record<string, PersistedDraftEntry> = {}
  let count = 0
  let totalChars = 0
  let truncatedProtected = false

  for (const [k, entry] of ordered) {
    if (count >= limits.maxThreads) break
    let text = entry.text
    if (text.length > limits.maxChars) {
      text = text.slice(0, limits.maxChars)
      if (k === protectedKey) truncatedProtected = true
    }
    if (totalChars + text.length > limits.maxTotalChars) {
      if (k === protectedKey) {
        const avail = Math.max(0, limits.maxTotalChars - totalChars)
        if (avail > 0) {
          text = text.slice(0, avail)
          truncatedProtected = true
        } else {
          truncatedProtected = true
          continue
        }
      } else {
        continue
      }
    }
    drafts[k] = { text, updatedAt: entry.updatedAt }
    count += 1
    totalChars += text.length
  }

  return { payload: { v: 1, drafts }, truncatedProtected }
}

export function createDraftStore(opts?: {
  storage?: StorageLike | null
  now?: () => number
  maxThreads?: number
  maxChars?: number
  maxTotalChars?: number
}): ThreadDraftStore {
  const getStorage = opts && 'storage' in opts ? () => opts.storage ?? null : defaultBrowserStorage
  const now = opts?.now ?? Date.now
  const maxThreads = opts?.maxThreads ?? MAX_DRAFT_THREADS
  const maxChars = opts?.maxChars ?? MAX_DRAFT_CHARS
  const maxTotalChars = opts?.maxTotalChars ?? MAX_TOTAL_DRAFT_CHARS

  let hydrated = false
  let memory = new Map<string, PersistedDraftEntry>()
  let warning: string | null = null

  const ensureHydrated = () => {
    if (hydrated) return
    hydrated = true
    const init = hydrateDrafts(getStorage())
    memory = init.entries
    warning = init.warning
  }

  const persist = (protectedKey: string | null): DraftSaveResult => {
    const storage = getStorage()
    if (!storage) {
      warning = null
      return { ok: true, warning: null }
    }
    if (memory.size === 0) {
      try {
        storage.removeItem(DRAFT_STORAGE_KEY)
        warning = null
        return { ok: true, warning: null }
      } catch (e) {
        warning = e instanceof Error && e.message ? e.message : '浏览器本地存储不可用'
        return { ok: false, warning }
      }
    }

    const { payload, truncatedProtected } = pruneForPersistence(memory, protectedKey, {
      maxThreads,
      maxChars,
      maxTotalChars,
    })

    try {
      storage.setItem(DRAFT_STORAGE_KEY, JSON.stringify(payload))
      warning = truncatedProtected
        ? `当前草稿超过本地持久化上限（${maxChars.toLocaleString('en-US')} 字），重启后仅恢复前段内容`
        : null
      return { ok: true, warning }
    } catch (firstErr) {
      // Retry once keeping only the active thread's draft in case older threads hit storage quota.
      if (protectedKey && memory.has(protectedKey)) {
        const active = memory.get(protectedKey)!
        const single = new Map<string, PersistedDraftEntry>([[protectedKey, active]])
        const reduced = pruneForPersistence(single, protectedKey, { maxThreads: 1, maxChars, maxTotalChars })
        try {
          storage.setItem(DRAFT_STORAGE_KEY, JSON.stringify(reduced.payload))
          warning = reduced.truncatedProtected
            ? `本地存储空间较紧，仅保留当前对话前 ${maxChars.toLocaleString('en-US')} 字草稿`
            : '本地存储空间较紧，已自动清理较早会话的草稿以保存当前草稿'
          return { ok: true, warning }
        } catch {
          // Fall through to surface non-blocking error while keeping full draft in memory.
        }
      }
      const msg = firstErr instanceof Error && firstErr.message ? firstErr.message : '本地存储写入失败'
      warning = msg
      return { ok: false, warning }
    }
  }

  return {
    get(threadKey: string): string {
      ensureHydrated()
      return memory.get(threadKey)?.text ?? ''
    },
    set(threadKey: string, text: string): DraftSaveResult {
      ensureHydrated()
      if (text.length === 0) {
        memory.delete(threadKey)
        return persist(null)
      }
      memory.set(threadKey, { text, updatedAt: now() })
      // Keep memory map bounded as well (generous cap so active session edits never vanish)
      if (memory.size > maxThreads * 2) {
        const oldest = [...memory.entries()]
          .filter(([k]) => k !== threadKey)
          .sort((a, b) => a[1].updatedAt - b[1].updatedAt)
        while (memory.size > maxThreads * 2 && oldest.length > 0) {
          const drop = oldest.shift()!
          memory.delete(drop[0])
        }
      }
      return persist(threadKey)
    },
    remove(threadKey: string): DraftSaveResult {
      ensureHydrated()
      memory.delete(threadKey)
      return persist(null)
    },
    keys(): string[] {
      ensureHydrated()
      return [...memory.keys()]
    },
    lastWarning(): string | null {
      ensureHydrated()
      return warning
    },
  }
}

export const chatDraftStore = createDraftStore()
