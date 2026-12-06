// Pure TypeScript control-branch, array/kv state, map-key validation, multi-step AddWizard state machine,
// and error-subtree helpers for FormFieldRenderer.tsx (directly unit-tested under Node 24 without JSX).
import type {
  AddStep,
  FieldOption,
  FormField,
  FormFieldError,
  FormPayload,
  Scalar,
} from '../../../../protocol/api/config-form.ts'
import { getAt, keyPath, setAt, visible, type Path } from '../../../shared/src/w5/form.ts'

export type ControlKind =
  | 'bool'
  | 'multiselect'
  | 'tags'
  | 'kv'
  | 'segment'
  | 'open-select'
  | 'select'
  | 'number'
  | 'text'

export type ContextOptions = FormPayload['context']['options']

const isPlainObj = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v)

/** Resolve options for a field: explicit options > contextOptions > rootValues.endpoints fallback. */
export function resolveFieldOptions(
  field: Pick<FormField, 'options' | 'optionsFrom'>,
  contextOptions: ContextOptions | undefined,
  rootValues?: unknown,
): FieldOption[] | undefined {
  if (field.options) return field.options
  if (!field.optionsFrom) return undefined
  if (field.optionsFrom === 'endpoints') {
    const fromCtx = contextOptions?.endpoints
    if (fromCtx && fromCtx.length > 0) return fromCtx
    const eps = isPlainObj(rootValues) ? rootValues.endpoints : undefined
    if (isPlainObj(eps)) {
      const keys = Object.keys(eps).filter((k) => eps[k] !== null)
      if (keys.length > 0) return keys.map((k) => ({ value: k, label: k }))
    }
    return fromCtx
  }
  return contextOptions?.[field.optionsFrom]
}

/**
 * Determine which concrete UI control to render for a scalar/collection leaf field.
 * Strict precedence guarantees `opts?.length` never hijacks `multiselect` or `tags` into a single-value select.
 */
export function resolveControlKind(
  field: Pick<FormField, 'type' | 'open'>,
  opts: readonly FieldOption[] | undefined,
): ControlKind {
  if (field.type === 'bool') return 'bool'
  if (field.type === 'multiselect') return 'multiselect'
  if (field.type === 'tags') return 'tags'
  if (field.type === 'kv') return 'kv'
  if (field.type === 'segment' && opts && opts.length > 0 && opts.length <= 4) return 'segment'
  if ((field.type === 'select' || field.type === 'picker') && opts && opts.length > 0 && field.open === true) {
    return 'open-select'
  }
  if ((field.type === 'select' || field.type === 'segment' || field.type === 'picker') && opts && opts.length > 0) {
    return 'select'
  }
  if (field.type === 'number') return 'number'
  return 'text'
}

/** Read a string[] value cleanly, optionally falling back to a default array when unset. */
export function readStringArray(val: unknown, fallbackDefault?: unknown): string[] {
  if (Array.isArray(val)) return val.map((x) => String(x))
  if (val === undefined && Array.isArray(fallbackDefault)) return fallbackDefault.map((x) => String(x))
  return []
}

/** Toggle one option value inside a multiselect string[] (always returns a deduplicated string[]). */
export function toggleMultiSelectValue(cur: readonly string[], optVal: Scalar): string[] {
  const s = String(optVal)
  const deduped: string[] = []
  let found = false
  for (const item of cur) {
    if (item === s) {
      found = true
      continue
    }
    if (!deduped.includes(item)) deduped.push(item)
  }
  if (!found) deduped.push(s)
  return deduped
}

/** Split comma/newline separated tag draft text and append deduplicated entries to string[]. */
export function appendTags(cur: readonly string[], rawText: string): string[] {
  const next = [...cur]
  for (const part of rawText.split(/[,，\n]/)) {
    const t = part.trim()
    if (!t || next.includes(t)) continue
    next.push(t)
  }
  return next
}

/** Remove one tag from string[]. */
export function removeTagAt(cur: readonly string[], tag: string): string[] {
  return cur.filter((x) => x !== tag)
}

/** Match a DOM <select> string back to its original Scalar option value (preserving numeric enums like weekday 0..6). */
export function coerceSelectOption(opts: readonly FieldOption[] | undefined, rawStr: string): Scalar | undefined {
  if (rawStr === '') return undefined
  if (opts) {
    const hit = opts.find((o) => String(o.value) === rawStr)
    if (hit) return hit.value
  }
  return rawStr
}

/** Read kv entries from an object value. */
export function readKvEntries(val: unknown): [string, string | number][] {
  if (!isPlainObj(val)) return []
  return Object.entries(val).map(([k, v]) => [k, typeof v === 'number' ? v : String(v ?? '')])
}

/** Insert or update one key-value pair in a kv record, respecting valueType ("text" | "number"). */
export function upsertKvEntry(
  val: unknown,
  rawKey: string,
  rawVal: string,
  valueType: 'text' | 'number' = 'text',
): { ok: true; value: Record<string, string | number> } | { ok: false; error: string } {
  const k = rawKey.trim()
  if (!k) return { ok: false, error: '请填写键名' }
  const trimmedVal = rawVal.trim()
  let parsed: string | number = trimmedVal
  if (valueType === 'number') {
    if (trimmedVal === '') return { ok: false, error: '请填写数字值' }
    const n = Number(trimmedVal)
    if (!Number.isFinite(n)) return { ok: false, error: '请输入有效数字' }
    parsed = n
  }
  const base: Record<string, string | number> = {}
  if (isPlainObj(val)) {
    for (const [ek, ev] of Object.entries(val)) {
      base[ek] = typeof ev === 'number' ? ev : String(ev ?? '')
    }
  }
  base[k] = parsed
  return { ok: true, value: base }
}

/** Remove a key from a kv record (returns undefined when empty so unset stays clean in YAML). */
export function removeKvEntry(val: unknown, key: string): Record<string, string | number> | undefined {
  if (!isPlainObj(val)) return undefined
  const next: Record<string, string | number> = {}
  for (const [ek, ev] of Object.entries(val)) {
    if (ek === key) continue
    next[ek] = typeof ev === 'number' ? ev : String(ev ?? '')
  }
  return Object.keys(next).length > 0 ? next : undefined
}

/** Return visible map entries, filtering excluded keys and null deletion sentinels (hub mergeMap protocol). */
export function visibleMapEntries(val: unknown, excludeKeys?: readonly string[]): [string, unknown][] {
  if (!isPlainObj(val)) return []
  return Object.entries(val).filter(([k, v]) => v !== null && !excludeKeys?.includes(k))
}

/** Delete a map key by writing the null sentinel required by hub/src/config/form.ts mergeMap(). */
export function deleteMapEntry(rootValues: unknown, path: Path, key: string): unknown {
  return setAt(rootValues, [...path, key], null)
}

/** Validate a new Map key against non-empty, excludeKeys, existing active entries, and keyField.pattern. */
export function validateMapKey(
  field: Pick<FormField, 'keyField' | 'excludeKeys'>,
  rawKey: string,
  existingObj: unknown,
): { ok: true; key: string } | { ok: false; error: string } {
  const key = rawKey.trim()
  if (!key) return { ok: false, error: `请填写${field.keyField?.label || '名称'}` }
  if (field.excludeKeys?.includes(key)) {
    return { ok: false, error: `「${key}」为保留名称，请换一个` }
  }
  if (
    isPlainObj(existingObj) &&
    Object.prototype.hasOwnProperty.call(existingObj, key) &&
    existingObj[key] !== null &&
    existingObj[key] !== undefined
  ) {
    return { ok: false, error: `「${key}」已存在` }
  }
  if (field.keyField?.pattern) {
    try {
      const re = new RegExp(field.keyField.pattern)
      if (!re.test(key)) {
        return { ok: false, error: field.keyField.patternHint || '格式不符合要求' }
      }
    } catch { /* ignore malformed regex */ }
  }
  return { ok: true, key }
}

/** Filter add.steps to only steps that contain "$key" or at least one currently visible subfield. */
export function activeWizardSteps(field: Pick<FormField, 'add' | 'fields'>, draft: unknown): AddStep[] {
  const steps = field.add?.steps ?? []
  const subs = field.fields ?? []
  return steps.filter((step) =>
    step.fields.some((fk) => {
      if (fk === '$key') return true
      const sub = subs.find((f) => f.key === fk)
      return sub ? visible(sub, draft, subs) : false
    }),
  )
}

function sanitizeKeyToken(raw: string, sep: '-' | '_'): string {
  const s = raw.trim()
  let candidate = s
  if (/^https?:\/\//i.test(s)) {
    try {
      const u = new URL(s)
      const host = u.hostname.replace(/^www\./i, '')
      const segs = u.pathname.split('/').filter(Boolean)
      const tail = segs[segs.length - 1] ?? ''
      candidate = tail ? `${host}${sep}${tail}` : host
    } catch {
      candidate = s
    }
  }
  const lowered = candidate
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, sep)
    .replace(sep === '_' ? /-/g : /[^a-z0-9_-]/g, sep)
    .replace(new RegExp(`[${sep}]{2,}`, 'g'), sep)
    .replace(/^[^a-z0-9]+|[-_]+$/g, '')
  const safe = lowered ? (/^[a-z]/.test(lowered) ? lowered : `s${sep}${lowered}`) : ''
  return safe.slice(0, 28)
}

/** Suggest a unique identifier from field.add.suggestKey fields (URL host+tail, repo/run/kind, etc.). */
export function suggestWizardKey(
  field: Pick<FormField, 'add' | 'keyField'>,
  draft: unknown,
  existingIds: Iterable<string>,
): string {
  const existing = new Set<string>(existingIds)
  const hint = field.keyField?.patternHint ?? ''
  const pat = field.keyField?.pattern ?? ''
  const useUnderscore = (hint.includes('下划线') && !hint.includes('-')) || (pat !== '' && !pat.includes('-') && pat.includes('_'))
  const sep: '-' | '_' = useUnderscore ? '_' : '-'

  let base = ''
  const keys = field.add?.suggestKey ?? []
  if (isPlainObj(draft)) {
    for (const k of keys) {
      const v = draft[k]
      if (typeof v === 'string' && v.trim()) {
        const tok = sanitizeKeyToken(v, sep)
        if (tok) {
          base = tok
          break
        }
      }
    }
  }
  if (!base) base = 'item'
  if (!existing.has(base)) return base
  for (let i = 2; i < 1000; i++) {
    const cand = `${base.slice(0, 24)}${sep}${i}`
    if (!existing.has(cand)) return cand
  }
  return `${base.slice(0, 20)}${sep}${Date.now().toString(36)}`
}

/** Validate one AddWizard step (checking $key, list identity uniqueness, required fields, and regex patterns). */
export function validateWizardStep(
  field: Pick<FormField, 'type' | 'fields' | 'identity' | 'keyField' | 'excludeKeys'>,
  step: AddStep,
  draft: unknown,
  mapKey: string,
  existingIds: readonly string[],
): Record<string, string> {
  const errs: Record<string, string> = {}
  const existingMap: Record<string, unknown> = {}
  for (const id of existingIds) existingMap[id] = true

  if (step.fields.includes('$key')) {
    const check = validateMapKey(field, mapKey, existingMap)
    if (!check.ok) errs.$key = check.error
  }

  const subs = field.fields ?? []
  for (const fk of step.fields) {
    if (fk === '$key') continue
    const sub = subs.find((f) => f.key === fk)
    if (!sub || !visible(sub, draft, subs)) continue
    const v = getAt(draft, keyPath(sub))
    const empty =
      v === undefined ||
      v === null ||
      (typeof v === 'string' && v.trim() === '') ||
      (Array.isArray(v) && v.length === 0)

    if (sub.required && empty) {
      errs[sub.key] = `请填写${sub.label}`
      continue
    }
    if (!empty && typeof v === 'string') {
      const trimmed = v.trim()
      if (field.type === 'list' && field.identity === sub.key && existingIds.includes(trimmed)) {
        errs[sub.key] = `「${trimmed}」已存在`
        continue
      }
      if (sub.pattern) {
        try {
          if (!new RegExp(sub.pattern).test(trimmed)) {
            errs[sub.key] = sub.patternHint || '格式不符合要求'
          }
        } catch { /* ignore malformed regex */ }
      }
    }
  }
  return errs
}

/** Strip hidden showIf fields, fill default enabled: true when applicable, and append/insert into list or map. */
export function commitWizardEntry(
  field: Pick<FormField, 'type' | 'fields' | 'identity'>,
  currentVal: unknown,
  draft: unknown,
  mapKey: string,
): { nextValue: unknown; entryKey: string } {
  const subs = field.fields ?? []
  let cleaned: Record<string, unknown> = isPlainObj(draft) ? { ...draft } : {}
  for (const sub of subs) {
    if (!visible(sub, draft, subs)) {
      const res = setAt(cleaned, keyPath(sub), undefined)
      cleaned = isPlainObj(res) ? res : {}
    }
  }
  const enabledSub = subs.find((f) => f.key === 'enabled')
  if (enabledSub && enabledSub.default === true && cleaned.enabled === undefined) {
    cleaned.enabled = true
  }

  if (field.type === 'list') {
    const arr = Array.isArray(currentVal) ? [...currentVal, cleaned] : [cleaned]
    const idField = field.identity || 'id'
    const entryKey = typeof cleaned[idField] === 'string' ? cleaned[idField] : String(arr.length - 1)
    return { nextValue: arr, entryKey }
  }

  const key = mapKey.trim()
  const base = isPlainObj(currentVal) ? { ...currentVal } : {}
  base[key] = cleaned
  return { nextValue: base, entryKey: key }
}

/**
 * Nesting cap (plan §6 S5): inside a settings section a group is the deepest level with a header of its own. A group
 * found at depth ≥ 1 (inside another group or a list/map row) is not drawn as a third level: its fields join the
 * parent's rows, labelled 「组 · 字段」.
 */
export function flattensGroup(depth: number): boolean {
  return depth >= 1
}

const relabelled = new WeakMap<FormField, Map<string, FormField>>()

/**
 * `field` with `prefix` in front of its label. Cached per (field, prefix) so the memoised renderer still sees the same
 * object on every render and does not redraw the row.
 */
export function withLabelPrefix(field: FormField, prefix: string): FormField {
  if (!prefix) return field
  let byPrefix = relabelled.get(field)
  if (!byPrefix) {
    byPrefix = new Map()
    relabelled.set(field, byPrefix)
  }
  let out = byPrefix.get(prefix)
  if (!out) {
    out = { ...field, label: `${prefix}${field.label}` }
    byPrefix.set(prefix, out)
  }
  return out
}

/** Canonical dotted string key for a form path. */
export function pathKey(path: Path): string {
  return path.map(String).join('.')
}

/** Return the direct error message matching `path` exactly, or null. */
export function directErrorForPath(errors: readonly FormFieldError[] | undefined, path: Path): string | null {
  if (!errors || errors.length === 0) return null
  for (const e of errors) {
    if (e.path.length === path.length && e.path.every((seg, i) => String(seg) === String(path[i]))) {
      return e.message
    }
  }
  return null
}

/** Serialize all errors within `path`'s subtree so React.memo `sameField` invalidates on 422 responses. */
export function subtreeErrorsSignature(errors: readonly FormFieldError[] | undefined, path: Path): string {
  if (!errors || errors.length === 0) return ''
  const parts: string[] = []
  for (const e of errors) {
    if (e.path.length < path.length) continue
    let match = true
    for (let i = 0; i < path.length; i++) {
      if (String(e.path[i]) !== String(path[i])) {
        match = false
        break
      }
    }
    if (match) parts.push(`${e.path.map(String).join('.')}:${e.message}`)
  }
  return parts.join('|')
}

/** Return true if any 422 field error falls on or beneath `path` (used to auto-expand collapsed entries). */
export function hasSubtreeErrors(errors: readonly FormFieldError[] | undefined, path: Path): boolean {
  return subtreeErrorsSignature(errors, path).length > 0
}

/**
 * Produce up to `maxParts` concise, secret-safe summary fragments for a collapsed map/list entry row
 * so users can scan structured settings at a glance without nested expanded card walls.
 */
export function summarizeStructuredEntry(
  fields: readonly FormField[] | undefined,
  entryVal: unknown,
  maxParts = 3,
): string[] {
  if (!fields?.length || !isPlainObj(entryVal) || maxParts <= 0) return []
  const out: string[] = []
  const push = (s: string) => {
    const t = s.trim()
    if (!t || out.length >= maxParts || out.includes(t)) return
    out.push(t.length > 36 ? `${t.slice(0, 35)}…` : t)
  }

  // Surface disabled state first so inactive items stand out quietly.
  if (typeof entryVal.enabled === 'boolean' && !entryVal.enabled) {
    push('已停用')
  }

  for (const f of fields) {
    if (out.length >= maxParts) break
    if (f.advanced || f.key === 'id' || f.key === 'enabled' || f.key === 'name') continue
    if (/secret|token|password|key_env|api_key/i.test(f.key)) continue
    if (!visible(f, entryVal, fields)) continue
    const v = getAt(entryVal, keyPath(f))
    if (v === undefined || v === null || v === '') continue

    if (typeof v === 'boolean') {
      if (v) push(f.label)
      continue
    }
    if (typeof v === 'number') {
      push(`${f.label} ${v}${f.unit ? ` ${f.unit}` : ''}`)
      continue
    }
    if (typeof v === 'string') {
      const matchedOpt = f.options?.find((o) => String(o.value) === v)
      if (matchedOpt) {
        push(matchedOpt.label)
      } else if (/^https?:\/\//i.test(v)) {
        try {
          const u = new URL(v)
          push(u.host)
        } catch {
          push(v)
        }
      } else {
        push(v)
      }
      continue
    }
    if (Array.isArray(v) && v.length > 0) {
      push(`${f.label} ${v.length} 项`)
      continue
    }
    if (isPlainObj(v)) {
      const count = Object.values(v).filter((x) => x !== null && x !== undefined && x !== '').length
      if (count > 0) push(`${f.label} ${count} 项`)
    }
  }
  return out
}
