import { memo, useEffect, useId, useMemo, useRef, useState } from 'react'
import type { FormField, FormFieldError, FormPayload } from '../../../../../../protocol/api/config-form.ts'
import { isComposingKey } from '../../../../../shared/src/render/ime.ts'
import {
  display,
  getAt,
  keyPath,
  parseInput,
  setAt,
  visible,
  widenNote,
  type Path,
} from '../../../../../shared/src/w5/form.ts'
import { ModalSheet, SegmentedControl, SelectField, SettingsRow, StatusPill, Switch } from '../../../components/ui.tsx'
import {
  activeWizardSteps,
  appendTags,
  coerceSelectOption,
  commitWizardEntry,
  deleteMapEntry,
  directErrorForPath,
  flattensGroup,
  hasSubtreeErrors,
  pathKey,
  readKvEntries,
  readStringArray,
  removeKvEntry,
  removeTagAt,
  resolveControlKind,
  resolveFieldOptions,
  subtreeErrorsSignature,
  suggestWizardKey,
  summarizeStructuredEntry,
  toggleMultiSelectValue,
  upsertKvEntry,
  validateMapKey,
  validateWizardStep,
  visibleMapEntries,
  withLabelPrefix,
} from '../../../lib/form-renderer.ts'
import { Icon } from '../../../lib/icons.tsx'

// ── Flat Structured Config Editor (scalar, multiselect, tags, kv, flat group, collapsible list/map, AddWizard & 422 errors) ──

export interface FormFieldRendererProps {
  field: FormField
  path: Path
  rootValues: unknown
  setRootValues: (updater: (prev: unknown) => unknown) => void
  contextOptions: FormPayload['context']['options']
  errors?: readonly FormFieldError[]
  readonly?: boolean
  showAdvanced?: boolean
  isNewEntry?: boolean
  openWizardSignal?: number
  depth?: number
  hideHeader?: boolean
  collapsibleGroup?: boolean
  /** settings search target: groups on the way to this dotted path open themselves */
  focusPk?: string
}

// A field renders only from the subtree at `path` plus any errors in that subtree. Comparing subtreeErrorsSignature
// ensures 422 field errors invalidate memoization even though `rootValues` did not change.
function sameField(a: FormFieldRendererProps, b: FormFieldRendererProps): boolean {
  if (
    a.field !== b.field ||
    a.setRootValues !== b.setRootValues ||
    a.contextOptions !== b.contextOptions ||
    a.readonly !== b.readonly ||
    a.showAdvanced !== b.showAdvanced ||
    a.isNewEntry !== b.isNewEntry ||
    a.openWizardSignal !== b.openWizardSignal ||
    a.depth !== b.depth ||
    a.hideHeader !== b.hideHeader ||
    a.collapsibleGroup !== b.collapsibleGroup ||
    a.focusPk !== b.focusPk
  ) {
    return false
  }
  if (a.path.length !== b.path.length || a.path.some((k, i) => k !== b.path[i])) return false
  if (!Object.is(getAt(a.rootValues, a.path), getAt(b.rootValues, b.path))) return false
  return subtreeErrorsSignature(a.errors, a.path) === subtreeErrorsSignature(b.errors, b.path)
}

export const FormFieldRenderer = memo(FormFieldRendererImpl, sameField)

function FieldErrorBanner({ pk, message }: { pk: string; message: string | null }) {
  if (!message) return null
  return (
    <div data-testid={`ff-error-${pk}`} className="text-[13px] text-[var(--status-danger)] leading-snug">
      ✗ {message}
    </div>
  )
}

function AddWizardModal({
  open,
  field,
  pk,
  existingIds,
  contextOptions,
  rootValues,
  onClose,
  onCommit,
}: {
  open: boolean
  field: FormField
  pk: string
  existingIds: readonly string[]
  contextOptions: FormPayload['context']['options']
  rootValues: unknown
  onClose: () => void
  onCommit: (draft: unknown, mapKey: string) => void
}) {
  const initialDraft = useMemo(() => ({ ...(field.add?.defaults ?? {}) }), [field])
  const [draft, setDraft] = useState<unknown>(initialDraft)
  const [mapKey, setMapKey] = useState('')
  const [stepIdx, setStepIdx] = useState(0)
  const [stepErrors, setStepErrors] = useState<Record<string, string>>({})
  const keyTouchedRef = useRef(false)

  useEffect(() => {
    if (!open) return
    const seed = { ...(field.add?.defaults ?? {}) }
    const suggested = field.add?.suggestKey?.length ? suggestWizardKey(field, seed, existingIds) : ''
    if (field.type === 'list' && field.identity && suggested && !seed[field.identity]) {
      seed[field.identity] = suggested
    }
    setDraft(seed)
    setMapKey(field.type === 'map' ? suggested : '')
    setStepIdx(0)
    setStepErrors({})
    keyTouchedRef.current = false
  }, [open, field])

  const steps = useMemo(() => activeWizardSteps(field, draft), [field, draft])
  const safeIdx = Math.min(stepIdx, Math.max(0, steps.length - 1))
  const currentStep = steps[safeIdx]

  useEffect(() => {
    if (!open || field.type !== 'map' || keyTouchedRef.current || !field.add?.suggestKey?.length) return
    setMapKey(suggestWizardKey(field, draft, existingIds))
  }, [open, field, draft, existingIds])

  const updateDraft = (updater: (prev: unknown) => unknown) => {
    setDraft((prev: unknown) => {
      const next = updater(prev)
      // Detect manual edit of list identity field
      if (field.type === 'list' && field.identity) {
        const prevId = getAt(prev, [field.identity])
        const nextId = getAt(next, [field.identity])
        if (nextId !== prevId) {
          keyTouchedRef.current = true
        } else if (!keyTouchedRef.current && field.add?.suggestKey?.length) {
          const suggested = suggestWizardKey(field, next, existingIds)
          return setAt(next, [field.identity], suggested)
        }
      }
      return next
    })
  }

  const wizardErrors: FormFieldError[] = useMemo(
    () =>
      Object.entries(stepErrors)
        .filter(([k]) => k !== '$key')
        .map(([k, message]) => ({ path: k.split('.'), label: k, message })),
    [stepErrors],
  )

  const keyFieldOpts = useMemo(
    () =>
      field.keyField?.optionsFrom
        ? resolveFieldOptions({ optionsFrom: field.keyField.optionsFrom }, contextOptions, rootValues)
        : undefined,
    [field.keyField?.optionsFrom, contextOptions, rootValues],
  )

  const handleNextOrSubmit = () => {
    if (!currentStep) return
    const errs = validateWizardStep(field, currentStep, draft, mapKey, existingIds)
    if (Object.keys(errs).length > 0) {
      setStepErrors(errs)
      return
    }
    setStepErrors({})
    if (safeIdx < steps.length - 1) {
      setStepIdx(safeIdx + 1)
    } else {
      onCommit(draft, mapKey)
      onClose()
    }
  }

  return (
    <ModalSheet
      open={open}
      title={field.add?.label || `新增${field.label}`}
      subtitle={currentStep?.help || field.help}
      width="560px"
      onClose={onClose}
    >
      <div data-testid={`ff-wizard-${pk}`} className="flex flex-col gap-4">
        {/* Stepper */}
        {steps.length > 1 ? (
          <div data-testid="ff-wizard-steps" className="flex items-center gap-2 flex-wrap">
            {steps.map((s, i) => (
              <div
                key={`${s.title}-${i}`}
                className={`px-2.5 py-1 rounded-full text-xs border transition-colors ${
                  i === safeIdx
                    ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                    : i < safeIdx
                      ? 'bg-[var(--status-online-bg)] border-[var(--status-ok)]/30 text-[var(--status-ok)]'
                      : 'bg-[var(--bg-subtle)] border-[var(--border-subtle)] text-[var(--ink-tertiary)]'
                }`}
              >
                {i + 1}. {s.title}
              </div>
            ))}
          </div>
        ) : null}

        {/* Current step fields */}
        {currentStep ? (
          <div className="ut-card divide-y divide-[var(--border-subtle)] overflow-hidden">
            {currentStep.fields.map((fk) => {
              if (fk === '$key') {
                return (
                  <SettingsRow
                    key="$key"
                    title={field.keyField?.label || '名称'}
                    description={field.keyField?.help || field.keyField?.patternHint}
                    control={
                      <div className="flex items-center gap-1.5">
                        {keyFieldOpts?.length ? (
                          <SelectField
                            ariaLabel={field.keyField?.label || '选择名称'}
                            value={keyFieldOpts.some((o) => String(o.value) === mapKey) ? mapKey : ''}
                            onChange={(next) => {
                              if (next) {
                                keyTouchedRef.current = true
                                setMapKey(next)
                              }
                            }}
                            className="w-36"
                          >
                            <option value="">（从已有选）</option>
                            {keyFieldOpts.map((o) => (
                              <option key={String(o.value)} value={String(o.value)}>
                                {o.label}
                              </option>
                            ))}
                          </SelectField>
                        ) : null}
                        <input
                          type="text"
                          data-testid="ff-wizard-key-input"
                          value={mapKey}
                          placeholder={field.keyField?.placeholder || '输入标识'}
                          onChange={(e) => {
                            keyTouchedRef.current = true
                            setMapKey(e.target.value)
                          }}
                          className={`w-52 px-2.5 py-1.5 rounded-[var(--r-inset)] border bg-[var(--bg-surface)] font-mono text-xs text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)] ${
                            stepErrors.$key ? 'border-[var(--status-danger)]' : 'border-[var(--border-subtle)]'
                          }`}
                        />
                      </div>
                    }
                  >
                    <FieldErrorBanner pk="$key" message={stepErrors.$key ?? null} />
                  </SettingsRow>
                )
              }
              const sub = field.fields?.find((f) => f.key === fk)
              if (!sub || !visible(sub, draft, field.fields)) return null
              return (
                <FormFieldRenderer
                  key={sub.key}
                  field={sub}
                  path={keyPath(sub)}
                  rootValues={draft}
                  setRootValues={updateDraft}
                  contextOptions={contextOptions}
                  errors={wizardErrors}
                  showAdvanced
                  isNewEntry
                />
              )
            })}
          </div>
        ) : null}

        {/* Footer buttons */}
        <div className="flex items-center justify-between gap-2 pt-2 border-t border-[var(--border-subtle)]">
          <div>
            {safeIdx > 0 ? (
              <button
                type="button"
                data-testid="ff-wizard-prev"
                onClick={() => {
                  setStepErrors({})
                  setStepIdx(Math.max(0, safeIdx - 1))
                }}
                className="ut-btn-sec px-3 py-1.5 text-xs"
              >
                上一步
              </button>
            ) : null}
          </div>
          <div className="flex items-center gap-2">
            <button type="button" onClick={onClose} className="ut-btn-ghost px-3 py-1.5 text-xs">
              取消
            </button>
            {safeIdx < steps.length - 1 ? (
              <button
                type="button"
                data-testid="ff-wizard-next"
                onClick={handleNextOrSubmit}
                className="ut-btn-primary px-4 py-1.5 text-xs font-medium"
              >
                下一步
              </button>
            ) : (
              <button
                type="button"
                data-testid="ff-wizard-submit"
                onClick={handleNextOrSubmit}
                className="ut-btn-primary px-4 py-1.5 text-xs font-medium"
              >
                完成添加
              </button>
            )}
          </div>
        </div>
      </div>
    </ModalSheet>
  )
}

function TagsControl({
  pk,
  field,
  val,
  opts,
  disabled,
  hasError,
  onChange,
}: {
  pk: string
  field: FormField
  val: unknown
  opts: readonly { value: string | number | boolean; label: string }[] | undefined
  disabled: boolean
  hasError: boolean
  onChange: (next: string[]) => void
}) {
  const tags = readStringArray(val, field.default)
  const [draft, setDraft] = useState('')

  const commitDraft = () => {
    const trimmed = draft.trim()
    if (!trimmed) return
    onChange(appendTags(tags, trimmed))
    setDraft('')
  }

  const unusedOpts = useMemo(
    () => (opts ?? []).filter((o) => !tags.includes(String(o.value))),
    [opts, tags],
  )

  return (
    <div data-testid={`ff-tags-${pk}`} className="flex flex-col gap-2 w-full">
      <div className="flex flex-wrap gap-1.5">
        {tags.length === 0 ? (
          <span className="text-xs text-[var(--ink-tertiary)]">暂无标签</span>
        ) : (
          tags.map((tag) => {
            const label = opts?.find((o) => String(o.value) === tag)?.label
            return (
              <span
                key={tag}
                data-testid={`ff-tag-chip-${pk}-${tag}`}
                className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-[var(--border-strong)] bg-[var(--bg-subtle)] text-[13px] text-[var(--ink-primary)]"
              >
                <span className="font-mono">{label && label !== tag ? `${label} (${tag})` : tag}</span>
                {!disabled ? (
                  <button
                    type="button"
                    aria-label={`移除 ${tag}`}
                    data-testid={`ff-tag-remove-${pk}-${tag}`}
                    onClick={() => onChange(removeTagAt(tags, tag))}
                    className="text-[var(--ink-tertiary)] hover:text-[var(--status-danger)] leading-none px-0.5"
                  >
                    ×
                  </button>
                ) : null}
              </span>
            )
          })
        )}
      </div>
      {!disabled ? (
        <div className="flex items-center gap-2 flex-wrap">
          <input
            type="text"
            data-testid={`ff-tags-input-${pk}`}
            value={draft}
            placeholder={field.placeholder || '输入后按回车或点添加'}
            onChange={(e) => setDraft(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) {
                e.preventDefault()
                commitDraft()
              }
            }}
            className={`flex-1 min-w-[160px] px-3 py-1.5 rounded-[var(--r-inset)] border bg-[var(--bg-surface)] text-[13px] text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)] ${
              hasError ? 'border-[var(--status-danger)]' : 'border-[var(--border-subtle)]'
            }`}
          />
          <button
            type="button"
            data-testid={`ff-tags-add-${pk}`}
            disabled={!draft.trim()}
            onClick={commitDraft}
            className="ut-btn-sec px-3 py-1.5 text-[13px] shrink-0"
          >
            添加
          </button>
          {unusedOpts.length > 0 ? (
            <SelectField
              ariaLabel={`${field.label} 快捷选择`}
              value=""
              onChange={(picked) => {
                if (picked) onChange(appendTags(tags, picked))
              }}
              className="w-44"
            >
              <option value="">＋ 从列表选…</option>
              {unusedOpts.map((o) => (
                <option key={String(o.value)} value={String(o.value)}>
                  {o.label}
                </option>
              ))}
            </SelectField>
          ) : null}
        </div>
      ) : null}
    </div>
  )
}

function KvControl({
  pk,
  field,
  val,
  contextOptions,
  rootValues,
  disabled,
  hasError,
  onChange,
}: {
  pk: string
  field: FormField
  val: unknown
  contextOptions: FormPayload['context']['options']
  rootValues: unknown
  disabled: boolean
  hasError: boolean
  onChange: (next: Record<string, string | number> | undefined) => void
}) {
  const entries = readKvEntries(val)
  const [draftKey, setDraftKey] = useState('')
  const [draftVal, setDraftVal] = useState('')
  const [kvErr, setKvErr] = useState<string | null>(null)
  const keyOpts = useMemo(
    () =>
      field.keyField?.optionsFrom
        ? resolveFieldOptions({ optionsFrom: field.keyField.optionsFrom }, contextOptions, rootValues)
        : undefined,
    [field.keyField?.optionsFrom, contextOptions, rootValues],
  )

  const handleAdd = () => {
    const res = upsertKvEntry(val, draftKey, draftVal, field.valueType ?? 'text')
    if (!res.ok) {
      setKvErr(res.error)
      return
    }
    setKvErr(null)
    onChange(res.value)
    setDraftKey('')
    setDraftVal('')
  }

  return (
    <div data-testid={`ff-kv-${pk}`} className="flex flex-col gap-2 w-full">
      {entries.length > 0 ? (
        <div className="divide-y divide-[var(--border-subtle)] rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/30">
          {entries.map(([k, v]) => (
            <div
              key={k}
              className="flex items-center justify-between gap-2 px-3 py-2 text-[13px]"
            >
              <div className="flex items-center gap-2 min-w-0 font-mono">
                <span className="text-[var(--ink-primary)] font-medium truncate">{k}</span>
                <span className="text-[var(--ink-tertiary)]">=</span>
                <span className="text-[var(--ink-secondary)] truncate">{String(v)}</span>
                {field.unit ? <span className="text-xs text-[var(--ink-tertiary)]">{field.unit}</span> : null}
              </div>
              {!disabled ? (
                <button
                  type="button"
                  onClick={() => onChange(removeKvEntry(val, k))}
                  className="text-xs text-[var(--status-danger)] hover:underline shrink-0"
                >
                  移除
                </button>
              ) : null}
            </div>
          ))}
        </div>
      ) : (
        <div className="text-xs text-[var(--ink-tertiary)]">暂无键值项</div>
      )}

      {!disabled ? (
        <div className="flex flex-col gap-1.5">
          <div className="flex items-center gap-2 flex-wrap">
            {keyOpts?.length ? (
              <SelectField
                ariaLabel={field.keyField?.label || '参数名'}
                value={keyOpts.some((o) => String(o.value) === draftKey) ? draftKey : ''}
                onChange={(next) => { if (next) setDraftKey(next) }}
                className="w-44"
              >
                <option value="">选择{field.keyField?.label || '键'}…</option>
                {keyOpts.map((o) => (
                  <option key={String(o.value)} value={String(o.value)}>
                    {o.label}
                  </option>
                ))}
              </SelectField>
            ) : null}
            <input
              type="text"
              data-testid={`ff-kv-key-${pk}`}
              value={draftKey}
              placeholder={field.keyField?.placeholder || field.keyField?.label || '参数名'}
              onChange={(e) => { setDraftKey(e.target.value); setKvErr(null) }}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) {
                  e.preventDefault()
                  handleAdd()
                }
              }}
              className={`w-40 px-3 py-1.5 rounded-[var(--r-inset)] border bg-[var(--bg-surface)] font-mono text-[13px] text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)] ${
                hasError || kvErr ? 'border-[var(--status-danger)]' : 'border-[var(--border-subtle)]'
              }`}
            />
            <input
              type={field.valueType === 'number' ? 'number' : 'text'}
              data-testid={`ff-kv-val-${pk}`}
              value={draftVal}
              placeholder={field.unit ? `值 (${field.unit})` : '值'}
              onChange={(e) => { setDraftVal(e.target.value); setKvErr(null) }}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) {
                  e.preventDefault()
                  handleAdd()
                }
              }}
              className="flex-1 min-w-[120px] px-3 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] font-mono text-[13px] text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)]"
            />
            <button
              type="button"
              data-testid={`ff-kv-add-${pk}`}
              disabled={!draftKey.trim()}
              onClick={handleAdd}
              className="ut-btn-sec px-3 py-1.5 text-[13px] shrink-0"
            >
              添加
            </button>
          </div>
          {kvErr ? <div className="text-xs text-[var(--status-danger)]">✗ {kvErr}</div> : null}
        </div>
      ) : null}
    </div>
  )
}

function FormFieldRendererImpl({
  field,
  path,
  rootValues,
  setRootValues,
  contextOptions,
  errors,
  readonly = false,
  showAdvanced = false,
  isNewEntry = false,
  openWizardSignal = 0,
  depth = 0,
  hideHeader = false,
  collapsibleGroup = false,
  focusPk,
}: FormFieldRendererProps) {
  const val = getAt(rootValues, path)
  const pk = pathKey(path)
  const directErr = directErrorForPath(errors, path)
  const widen = widenNote(field)
  const opts = resolveFieldOptions(field, contextOptions, rootValues)
  const effectiveReadonly = Boolean(readonly || field.readonly || (field.createOnly && !isNewEntry))
  const datalistId = useId()

  // Wizard, Map inline-add, and collapsible entry state (declared unconditionally to satisfy Rules of Hooks)
  const [wizardOpen, setWizardOpen] = useState(false)
  const [newEntryKeys, setNewEntryKeys] = useState<Set<string>>(() => new Set())
  const [expandedEntries, setExpandedEntries] = useState<Set<string>>(() => new Set())
  const [groupOpen, setGroupOpen] = useState(false)
  const [inlineMapKey, setInlineMapKey] = useState('')
  const [inlineMapErr, setInlineMapErr] = useState<string | null>(null)
  const prevSignalRef = useRef(openWizardSignal)
  // Only the groups on the way to the search target get it, so the rest keep their memoised rows.
  const focusInside = Boolean(focusPk && focusPk.startsWith(`${pk}.`))
  const childFocus = focusInside ? focusPk : undefined

  useEffect(() => {
    if (focusInside) setGroupOpen(true)
  }, [focusInside, focusPk])

  useEffect(() => {
    if (openWizardSignal > prevSignalRef.current && field.add?.steps?.length && !effectiveReadonly) {
      setWizardOpen(true)
    }
    prevSignalRef.current = openWizardSignal
  }, [openWizardSignal, field.add?.steps?.length, effectiveReadonly])

  const toggleExpanded = (key: string) => {
    setExpandedEntries((prev) => {
      const next = new Set(prev)
      if (next.has(key)) next.delete(key)
      else next.add(key)
      return next
    })
  }

  // 1. Flat Nested Group (zero card-inside-card nesting; unwraps sole section-root groups; collapses sibling group arrays)
  if (field.type === 'group' && field.fields) {
    const visibleChildren = field.fields.filter((child) => (showAdvanced || !child.advanced) && visible(child, val, field.fields))
    const allGroupChildren = visibleChildren.length >= 3 && visibleChildren.every((c) => c.type === 'group')

    // 1Z. Third level and deeper: no header, no indent; the fields join the parent's rows as 「组 · 字段」.
    if (flattensGroup(depth)) {
      const prefix = field.label ? `${field.label} · ` : ''
      return (
        <div data-testid={`ff-field-${pk}`} data-flattened="" className="flex flex-col divide-y divide-[var(--border-subtle)]/70">
          {/* the group's note stays, as a caption line rather than a header */}
          {field.help ? (
            <div className="px-3.5 py-2 text-xs text-[var(--ink-tertiary)] leading-relaxed">
              {field.label}：{field.help}
            </div>
          ) : null}
          {directErr ? (
            <div className="px-3.5 py-2">
              <FieldErrorBanner pk={pk} message={directErr} />
            </div>
          ) : null}
          {visibleChildren.map((child) => (
            <FormFieldRenderer
              key={child.key}
              field={withLabelPrefix(child, prefix)}
              path={[...path, ...keyPath(child)]}
              rootValues={rootValues}
              setRootValues={setRootValues}
              contextOptions={contextOptions}
              errors={errors}
              readonly={effectiveReadonly}
              showAdvanced={showAdvanced}
              isNewEntry={isNewEntry}
              depth={depth}
              focusPk={childFocus}
            />
          ))}
        </div>
      )
    }

    // 1A. Section-root group (sole field inside a SettingsSection): unwrap directly so there is no redundant wrapper layer
    if (hideHeader && depth === 0) {
      return (
        <div data-testid={`ff-field-${pk}`} className="divide-y divide-[var(--border-subtle)]">
          {directErr ? (
            <div className="px-4 py-2">
              <FieldErrorBanner pk={pk} message={directErr} />
            </div>
          ) : null}
          {visibleChildren.map((child) => (
            <FormFieldRenderer
              key={child.key}
              field={child}
              path={[...path, ...keyPath(child)]}
              rootValues={rootValues}
              setRootValues={setRootValues}
              contextOptions={contextOptions}
              errors={errors}
              readonly={effectiveReadonly}
              showAdvanced={showAdvanced}
              isNewEntry={isNewEntry}
              depth={0}
              collapsibleGroup={allGroupChildren}
              focusPk={childFocus}
            />
          ))}
        </div>
      )
    }

    // 1B. Collapsible disclosure group (e.g. chat/work/light/expert/bulk tiers, or heavy sub-groups with child groups)
    const hasChildGroups = visibleChildren.some((c) => c.type === 'group' || c.type === 'map' || c.type === 'list')
    const useDisclosure = collapsibleGroup || (depth === 0 && hasChildGroups && visibleChildren.length >= 4)
    if (useDisclosure) {
      const hasErr = hasSubtreeErrors(errors, path)
      const isOpen = groupOpen || hasErr
      const summaryParts = summarizeStructuredEntry(field.fields, val, 3)
      return (
        <div data-testid={`ff-field-${pk}`}>
          <div className="px-4 py-2.5 flex items-center justify-between gap-3 hover:bg-[var(--bg-surface-hover)] transition-colors">
            <button
              type="button"
              data-testid={`ff-group-toggle-${pk}`}
              aria-expanded={isOpen}
              onClick={() => setGroupOpen((v) => !v)}
              className="flex-1 min-w-0 flex items-center gap-2.5 text-left"
            >
              <Icon
                name="chevron"
                size={14}
                className={`ut-chevron shrink-0 text-[var(--ink-tertiary)] transition-transform duration-150 ${isOpen ? 'rotate-90 text-[var(--accent)]' : ''}`}
              />
              <span className="text-sm font-medium text-[var(--ink-primary)] shrink-0">{field.label}</span>
              {!isOpen && summaryParts.length > 0 ? (
                <span className="text-[13px] text-[var(--ink-secondary)] truncate">
                  {summaryParts.join(' · ')}
                </span>
              ) : !isOpen && field.help ? (
                <span className="text-[13px] text-[var(--ink-tertiary)] truncate">{field.help}</span>
              ) : null}
              {hasErr ? (
                <span className="text-xs font-medium text-[var(--status-danger)] shrink-0">需修正</span>
              ) : null}
            </button>
            <button
              type="button"
              onClick={() => setGroupOpen((v) => !v)}
              className="text-xs text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] shrink-0"
            >
              {isOpen ? '收起' : '展开'}
            </button>
          </div>
          {isOpen ? (
            <div className="bg-[var(--bg-subtle)]/25 border-t border-[var(--border-subtle)]/70 pl-4 pr-1 py-1">
              <div className="border-l-2 border-[var(--accent)]/35 divide-y divide-[var(--border-subtle)]/70">
                {directErr ? (
                  <div className="px-3.5 py-2">
                    <FieldErrorBanner pk={pk} message={directErr} />
                  </div>
                ) : null}
                {visibleChildren.map((child) => (
                  <FormFieldRenderer
                    key={child.key}
                    field={child}
                    path={[...path, ...keyPath(child)]}
                    rootValues={rootValues}
                    setRootValues={setRootValues}
                    contextOptions={contextOptions}
                    errors={errors}
                    readonly={effectiveReadonly}
                    showAdvanced={showAdvanced}
                    isNewEntry={isNewEntry}
                    depth={depth + 1}
                    focusPk={childFocus}
                  />
                ))}
              </div>
            </div>
          ) : null}
        </div>
      )
    }

    // 1C. Flat inline sub-group at the section's top level (depth 0): a header row, no card, no left rail
    return (
      <div data-testid={`ff-field-${pk}`} className="flex flex-col">
        <div className="px-4 pt-3.5 pb-1.5 bg-[var(--bg-subtle)]/35 border-b border-[var(--border-subtle)]/60 flex flex-col gap-0.5">
          <div className="text-[13px] font-semibold text-[var(--ink-secondary)]">{field.label}</div>
          {field.help ? <div className="text-xs text-[var(--ink-tertiary)] leading-relaxed">{field.help}</div> : null}
          <FieldErrorBanner pk={pk} message={directErr} />
        </div>
        <div className="divide-y divide-[var(--border-subtle)]/70">
          {visibleChildren.map((child) => (
            <FormFieldRenderer
              key={child.key}
              field={child}
              path={[...path, ...keyPath(child)]}
              rootValues={rootValues}
              setRootValues={setRootValues}
              contextOptions={contextOptions}
              errors={errors}
              readonly={effectiveReadonly}
              showAdvanced={showAdvanced}
              isNewEntry={isNewEntry}
              depth={depth + 1}
              focusPk={childFocus}
            />
          ))}
        </div>
      </div>
    )
  }

  // 2. Structured List (collapsible single-line summary rows; auto-expands newly added or errored items)
  if (field.type === 'list') {
    const arr = Array.isArray(val) ? val : []
    const hasWizard = Boolean(field.add?.steps?.length)
    const idKey = field.identity || 'id'
    const existingIds = arr
      .map((item) =>
        item && typeof item === 'object' && idKey in (item as Record<string, unknown>)
          ? String((item as Record<string, unknown>)[idKey] ?? '')
          : '',
      )
      .filter(Boolean)

    const allRowKeys = arr.map((item, idx) => {
      const obj = item && typeof item === 'object' ? (item as Record<string, unknown>) : null
      const idVal = obj && idKey in obj ? String(obj[idKey] ?? '') : ''
      return idVal || String(idx)
    })
    const allExpanded = allRowKeys.length > 0 && allRowKeys.every((k) => expandedEntries.has(k) || newEntryKeys.has(k))

    const addBlank = () => {
      const defaults = field.add?.defaults ? { ...field.add.defaults } : {}
      const nextKey = String(arr.length)
      setExpandedEntries((prev) => new Set(prev).add(nextKey))
      setRootValues((prev) => setAt(prev, path, [...arr, defaults]))
    }

    return (
      <div data-testid={`ff-list-${pk}`} className="flex flex-col">
        <div className="px-4 py-3 flex items-center justify-between gap-2 flex-wrap">
          {!hideHeader ? (
            <div>
              <div className="text-sm font-semibold text-[var(--ink-primary)]">
                {field.label} <span className="text-xs font-normal text-[var(--ink-tertiary)] ut-num">({arr.length})</span>
              </div>
              {field.help ? <div className="text-[13px] text-[var(--ink-secondary)] mt-0.5">{field.help}</div> : null}
            </div>
          ) : (
            <div className="text-[13px] text-[var(--ink-secondary)] ut-num">共 {arr.length} 项 · 点击任意条目展开编辑</div>
          )}
          <div className="flex items-center gap-2 ml-auto">
            {arr.length > 1 ? (
              <button
                type="button"
                data-testid={`ff-list-toggle-all-${pk}`}
                onClick={() => setExpandedEntries(allExpanded ? new Set() : new Set(allRowKeys))}
                className="ut-btn-ghost px-2.5 py-1 text-xs"
              >
                {allExpanded ? '全部收起' : '全部展开'}
              </button>
            ) : null}
            {!effectiveReadonly ? (
              <button
                type="button"
                data-testid={`ff-list-add-${pk}`}
                onClick={() => (hasWizard ? setWizardOpen(true) : addBlank())}
                className="ut-btn-sec px-3 py-1.5 text-[13px] inline-flex items-center gap-1.5"
              >
                <Icon name="plus" size={14} />
                <span>{field.add?.label || '新增一项'}</span>
              </button>
            ) : null}
          </div>
        </div>
        {directErr ? <div className="px-4 pb-2"><FieldErrorBanner pk={pk} message={directErr} /></div> : null}
        {arr.length === 0 ? (
          <div className="px-4 pb-3.5 text-[13px] text-[var(--ink-tertiary)]">暂无条目</div>
        ) : (
          <div className="divide-y divide-[var(--border-subtle)] border-t border-[var(--border-subtle)]">
            {arr.map((item, idx) => {
              const obj = item && typeof item === 'object' ? (item as Record<string, unknown>) : null
              const idVal = obj && idKey in obj ? String(obj[idKey] ?? '') : ''
              const titleKey = field.titleFrom || 'id'
              const rawTitle = obj && titleKey in obj ? String(obj[titleKey] || '') : ''
              const itemTitle =
                idVal && rawTitle && idVal !== rawTitle
                  ? `${idVal} · ${rawTitle}`
                  : idVal || rawTitle || `条目 #${idx + 1}`
              const rowKey = idVal || String(idx)
              const itemIsNew = Boolean(idVal && newEntryKeys.has(idVal))
              const entryPath = [...path, idx]
              const hasErr = hasSubtreeErrors(errors, entryPath)
              const isOpen = expandedEntries.has(rowKey) || itemIsNew || hasErr
              const summaryParts = summarizeStructuredEntry(field.fields, item, 3)

              return (
                <div
                  key={rowKey}
                  data-testid={`ff-list-item-${pk}-${idx}`}
                  data-entry-id={idVal || undefined}
                >
                  <div className="px-4 py-2.5 flex items-center justify-between gap-3 hover:bg-[var(--bg-surface-hover)] transition-colors">
                    <button
                      type="button"
                      data-testid={`ff-list-toggle-${pk}-${idx}`}
                      aria-expanded={isOpen}
                      onClick={() => toggleExpanded(rowKey)}
                      className="flex-1 min-w-0 flex items-center gap-2.5 text-left"
                    >
                      <Icon
                        name="chevron"
                        size={14}
                        className={`ut-chevron shrink-0 text-[var(--ink-tertiary)] transition-transform duration-150 ${isOpen ? 'rotate-90 text-[var(--accent)]' : ''}`}
                      />
                      <span className="font-mono text-sm font-medium text-[var(--ink-primary)] shrink-0">{itemTitle}</span>
                      {!isOpen && summaryParts.length > 0 ? (
                        <span className="text-[13px] text-[var(--ink-secondary)] truncate">
                          {summaryParts.join(' · ')}
                        </span>
                      ) : null}
                      {hasErr ? (
                        <span className="text-xs font-medium text-[var(--status-danger)] shrink-0">需修正</span>
                      ) : null}
                    </button>
                    <div className="flex items-center gap-3 shrink-0">
                      <button
                        type="button"
                        onClick={() => toggleExpanded(rowKey)}
                        className="text-xs text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]"
                      >
                        {isOpen ? '收起' : '展开'}
                      </button>
                      {field.removable !== false && !effectiveReadonly ? (
                        <button
                          type="button"
                          data-testid={`ff-list-del-${pk}-${idx}`}
                          onClick={() => setRootValues((prev) => setAt(prev, [...path, idx], undefined))}
                          className="text-xs text-[var(--status-danger)] hover:underline"
                        >
                          移除
                        </button>
                      ) : null}
                    </div>
                  </div>
                  {isOpen && field.fields ? (
                    <div className="bg-[var(--bg-subtle)]/25 border-t border-[var(--border-subtle)]/70 pl-5 pr-2 py-1">
                      <div className="border-l-2 border-[var(--accent)]/35 divide-y divide-[var(--border-subtle)]/70">
                        {field.fields
                          .filter((sub) => (showAdvanced || !sub.advanced) && visible(sub, item, field.fields))
                          .map((sub) => (
                            <FormFieldRenderer
                              key={sub.key}
                              field={sub}
                              path={[...path, idx, ...keyPath(sub)]}
                              rootValues={rootValues}
                              setRootValues={setRootValues}
                              contextOptions={contextOptions}
                              errors={errors}
                              readonly={effectiveReadonly}
                              showAdvanced={showAdvanced}
                              isNewEntry={itemIsNew}
                              depth={depth + 1}
                            />
                          ))}
                      </div>
                    </div>
                  ) : null}
                </div>
              )
            })}
          </div>
        )}
        {hasWizard ? (
          <AddWizardModal
            open={wizardOpen}
            field={field}
            pk={pk}
            existingIds={existingIds}
            contextOptions={contextOptions}
            rootValues={rootValues}
            onClose={() => setWizardOpen(false)}
            onCommit={(draft, mapKey) => {
              setRootValues((prev) => {
                const cur = getAt(prev, path)
                const { nextValue, entryKey } = commitWizardEntry(field, cur, draft, mapKey)
                setNewEntryKeys((s) => new Set(s).add(entryKey))
                setExpandedEntries((s) => new Set(s).add(entryKey))
                return setAt(prev, path, nextValue)
              })
            }}
          />
        ) : null}
      </div>
    )
  }

  // 3. Structured Map (collapsible single-line summary rows; auto-expands newly added or errored keys)
  if (field.type === 'map') {
    const obj = val && typeof val === 'object' && !Array.isArray(val) ? (val as Record<string, unknown>) : {}
    const entries = visibleMapEntries(obj, field.excludeKeys)
    const hasWizard = Boolean(field.add?.steps?.length)
    const existingKeys = Object.entries(obj)
      .filter(([, v]) => v !== null && v !== undefined)
      .map(([k]) => k)
    const keysFromOpts = field.keysFrom
      ? (resolveFieldOptions({ optionsFrom: field.keysFrom }, contextOptions, rootValues) ?? []).filter(
          (o) => !existingKeys.includes(String(o.value)),
        )
      : []
    const allMapKeys = entries.map(([k]) => k)
    const allExpanded = allMapKeys.length > 0 && allMapKeys.every((k) => expandedEntries.has(k) || newEntryKeys.has(k))

    const commitInlineMapKey = () => {
      const check = validateMapKey(field, inlineMapKey, obj)
      if (!check.ok) {
        setInlineMapErr(check.error)
        return
      }
      setInlineMapErr(null)
      const defaults: Record<string, unknown> = { ...(field.add?.defaults ?? {}) }
      if (field.fillName && keysFromOpts.length > 0) {
        const hit = keysFromOpts.find((o) => String(o.value) === check.key)
        if (hit && hit.label) defaults.name = hit.label
      }
      setNewEntryKeys((s) => new Set(s).add(check.key))
      setExpandedEntries((s) => new Set(s).add(check.key))
      setRootValues((prev) => setAt(prev, [...path, check.key], defaults))
      setInlineMapKey('')
    }

    return (
      <div data-testid={`ff-map-${pk}`} className="flex flex-col">
        <div className="px-4 py-3 flex items-center justify-between gap-2 flex-wrap">
          {!hideHeader ? (
            <div>
              <div className="text-sm font-semibold text-[var(--ink-primary)]">
                {field.label} <span className="text-xs font-normal text-[var(--ink-tertiary)] ut-num">({entries.length})</span>
              </div>
              {field.help ? <div className="text-[13px] text-[var(--ink-secondary)] mt-0.5">{field.help}</div> : null}
            </div>
          ) : (
            <div className="text-[13px] text-[var(--ink-secondary)] ut-num">共 {entries.length} 项 · 点击任意条目展开编辑</div>
          )}
          <div className="flex items-center gap-2 ml-auto">
            {entries.length > 1 ? (
              <button
                type="button"
                data-testid={`ff-map-toggle-all-${pk}`}
                onClick={() => setExpandedEntries(allExpanded ? new Set() : new Set(allMapKeys))}
                className="ut-btn-ghost px-2.5 py-1 text-xs"
              >
                {allExpanded ? '全部收起' : '全部展开'}
              </button>
            ) : null}
            {!effectiveReadonly && hasWizard ? (
              <button
                type="button"
                data-testid={`ff-map-add-${pk}`}
                onClick={() => setWizardOpen(true)}
                className="ut-btn-sec px-3 py-1.5 text-[13px] inline-flex items-center gap-1.5"
              >
                <Icon name="plus" size={14} />
                <span>{field.add?.label || `添加${field.label}`}</span>
              </button>
            ) : null}
          </div>
        </div>
        {directErr ? <div className="px-4 pb-2"><FieldErrorBanner pk={pk} message={directErr} /></div> : null}

        {/* Inline add bar for maps without add.steps (e.g. groups.yaml) */}
        {!effectiveReadonly && !hasWizard ? (
          <div className="px-4 pb-3 flex flex-col gap-1.5">
            <div className="flex items-center gap-2 flex-wrap">
              {keysFromOpts.length > 0 ? (
                <SelectField
                  ariaLabel={`选择${field.keyField?.label || field.label}`}
                  value={keysFromOpts.some((o) => String(o.value) === inlineMapKey) ? inlineMapKey : ''}
                  onChange={(next) => {
                    if (next) {
                      setInlineMapKey(next)
                      setInlineMapErr(null)
                    }
                  }}
                  className="w-52"
                >
                  <option value="">从已有列表选…</option>
                  {keysFromOpts.map((o) => (
                    <option key={String(o.value)} value={String(o.value)}>
                      {o.label}
                    </option>
                  ))}
                </SelectField>
              ) : null}
              <input
                type="text"
                data-testid={`ff-map-key-input-${pk}`}
                value={inlineMapKey}
                placeholder={field.keyField?.placeholder || field.keyField?.patternHint || `输入${field.keyField?.label || '名称'}`}
                onChange={(e) => { setInlineMapKey(e.target.value); setInlineMapErr(null) }}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) {
                    e.preventDefault()
                    commitInlineMapKey()
                  }
                }}
                className={`flex-1 min-w-[180px] px-3 py-1.5 rounded-[var(--r-inset)] border bg-[var(--bg-surface)] font-mono text-[13px] text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)] ${
                  inlineMapErr ? 'border-[var(--status-danger)]' : 'border-[var(--border-subtle)]'
                }`}
              />
              <button
                type="button"
                data-testid={`ff-map-add-${pk}`}
                disabled={!inlineMapKey.trim()}
                onClick={commitInlineMapKey}
                className="ut-btn-sec px-3 py-1.5 text-[13px] shrink-0 inline-flex items-center gap-1.5"
              >
                <Icon name="plus" size={14} />
                <span>添加</span>
              </button>
            </div>
            {inlineMapErr ? <div className="text-xs text-[var(--status-danger)]">✗ {inlineMapErr}</div> : null}
          </div>
        ) : null}

        {entries.length === 0 ? (
          <div className="px-4 pb-3.5 text-[13px] text-[var(--ink-tertiary)]">暂无配置项</div>
        ) : (
          <div className="divide-y divide-[var(--border-subtle)] border-t border-[var(--border-subtle)]">
            {entries.map(([k, entryVal]) => {
              const entryPath = [...path, k]
              const hasErr = hasSubtreeErrors(errors, entryPath)
              const isOpen = expandedEntries.has(k) || newEntryKeys.has(k) || hasErr
              const summaryParts = summarizeStructuredEntry(field.fields, entryVal, 3)

              return (
                <div
                  key={k}
                  data-testid={`ff-map-entry-${pk}-${k}`}
                >
                  <div className="px-4 py-2.5 flex items-center justify-between gap-3 hover:bg-[var(--bg-surface-hover)] transition-colors">
                    <button
                      type="button"
                      data-testid={`ff-map-toggle-${pk}-${k}`}
                      aria-expanded={isOpen}
                      onClick={() => toggleExpanded(k)}
                      className="flex-1 min-w-0 flex items-center gap-2.5 text-left"
                    >
                      <Icon
                        name="chevron"
                        size={14}
                        className={`ut-chevron shrink-0 text-[var(--ink-tertiary)] transition-transform duration-150 ${isOpen ? 'rotate-90 text-[var(--accent)]' : ''}`}
                      />
                      <span className="font-mono text-sm font-medium text-[var(--ink-primary)] shrink-0">{k}</span>
                      {!isOpen && summaryParts.length > 0 ? (
                        <span className="text-[13px] text-[var(--ink-secondary)] truncate">
                          {summaryParts.join(' · ')}
                        </span>
                      ) : null}
                      {hasErr ? (
                        <span className="text-xs font-medium text-[var(--status-danger)] shrink-0">需修正</span>
                      ) : null}
                    </button>
                    <div className="flex items-center gap-3 shrink-0">
                      <button
                        type="button"
                        onClick={() => toggleExpanded(k)}
                        className="text-xs text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]"
                      >
                        {isOpen ? '收起' : '展开'}
                      </button>
                      {field.removable !== false && !effectiveReadonly ? (
                        <button
                          type="button"
                          data-testid={`ff-map-del-${pk}-${k}`}
                          onClick={() => setRootValues((prev) => deleteMapEntry(prev, path, k))}
                          className="text-xs text-[var(--status-danger)] hover:underline"
                        >
                          删除
                        </button>
                      ) : null}
                    </div>
                  </div>
                  {isOpen && field.fields ? (
                    <div className="bg-[var(--bg-subtle)]/25 border-t border-[var(--border-subtle)]/70 pl-5 pr-2 py-1">
                      <div className="border-l-2 border-[var(--accent)]/35 divide-y divide-[var(--border-subtle)]/70">
                        {field.fields
                          .filter((sub) => (showAdvanced || !sub.advanced) && visible(sub, entryVal, field.fields))
                          .map((sub) => (
                            <FormFieldRenderer
                              key={sub.key}
                              field={sub}
                              path={[...path, k, ...keyPath(sub)]}
                              rootValues={rootValues}
                              setRootValues={setRootValues}
                              contextOptions={contextOptions}
                              errors={errors}
                              readonly={effectiveReadonly}
                              showAdvanced={showAdvanced}
                              isNewEntry={newEntryKeys.has(k)}
                              depth={depth + 1}
                            />
                          ))}
                      </div>
                    </div>
                  ) : null}
                </div>
              )
            })}
          </div>
        )}
        {hasWizard ? (
          <AddWizardModal
            open={wizardOpen}
            field={field}
            pk={pk}
            existingIds={existingKeys}
            contextOptions={contextOptions}
            rootValues={rootValues}
            onClose={() => setWizardOpen(false)}
            onCommit={(draft, mapKey) => {
              setRootValues((prev) => {
                const cur = getAt(prev, path)
                const { nextValue, entryKey } = commitWizardEntry(field, cur, draft, mapKey)
                setNewEntryKeys((s) => new Set(s).add(entryKey))
                setExpandedEntries((s) => new Set(s).add(entryKey))
                return setAt(prev, path, nextValue)
              })
            }}
          />
        ) : null}
      </div>
    )
  }

  // 4. Scalar / Collection Leaf Controls (determined strictly via resolveControlKind)
  const kind = resolveControlKind(field, opts)
  const isStacked = kind === 'multiselect' || kind === 'tags' || kind === 'kv'

  const renderControl = () => {
    switch (kind) {
      case 'bool':
        return (
          <Switch
            checked={Boolean(val ?? field.default)}
            disabled={effectiveReadonly}
            label={field.label}
            onChange={(next) => setRootValues((prev) => setAt(prev, path, next))}
          />
        )

      case 'multiselect': {
        const selected = readStringArray(val, field.default)
        return (
          <div data-testid={`ff-multiselect-${pk}`} className="flex flex-wrap gap-1.5">
            {opts && opts.length > 0 ? (
              opts.map((o) => {
                const optStr = String(o.value)
                const active = selected.includes(optStr)
                return (
                  <button
                    key={optStr}
                    type="button"
                    aria-pressed={active}
                    disabled={effectiveReadonly}
                    data-testid={`ff-multiselect-opt-${pk}-${optStr}`}
                    onClick={() =>
                      setRootValues((prev) =>
                        setAt(prev, path, toggleMultiSelectValue(readStringArray(getAt(prev, path), field.default), o.value)),
                      )
                    }
                    className={`px-3 py-1 rounded-full border text-[13px] transition-colors ${
                      active
                        ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                        : 'bg-[var(--bg-surface)] border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:border-[var(--border-strong)]'
                    } ${effectiveReadonly ? 'opacity-50 cursor-not-allowed' : 'cursor-pointer'}`}
                  >
                    {active ? '✓ ' : ''}{o.label}
                  </button>
                )
              })
            ) : (
              <div className="flex flex-wrap items-center gap-1.5 text-[13px] text-[var(--ink-tertiary)]">
                <span>暂无可选项</span>
                {selected.map((item) => (
                  <span
                    key={item}
                    className="inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full border border-[var(--border-subtle)] bg-[var(--bg-subtle)] font-mono text-[var(--ink-primary)]"
                  >
                    <span>{item}</span>
                    {!effectiveReadonly ? (
                      <button
                        type="button"
                        aria-label={`移除 ${item}`}
                        onClick={() => setRootValues((prev) => setAt(prev, path, removeTagAt(selected, item)))}
                        className="text-[var(--ink-tertiary)] hover:text-[var(--status-danger)]"
                      >
                        ×
                      </button>
                    ) : null}
                  </span>
                ))}
              </div>
            )}
          </div>
        )
      }

      case 'tags':
        return (
          <TagsControl
            pk={pk}
            field={field}
            val={val}
            opts={opts}
            disabled={effectiveReadonly}
            hasError={Boolean(directErr)}
            onChange={(next) => setRootValues((prev) => setAt(prev, path, next))}
          />
        )

      case 'kv':
        return (
          <KvControl
            pk={pk}
            field={field}
            val={val}
            contextOptions={contextOptions}
            rootValues={rootValues}
            disabled={effectiveReadonly}
            hasError={Boolean(directErr)}
            onChange={(next) => setRootValues((prev) => setAt(prev, path, next))}
          />
        )

      case 'segment':
        return (
          <SegmentedControl
            size="sm"
            disabled={effectiveReadonly}
            value={String(val ?? field.default ?? '')}
            options={(opts ?? []).map((o) => ({ value: String(o.value), label: o.label }))}
            onChange={(next) => setRootValues((prev) => setAt(prev, path, coerceSelectOption(opts, next)))}
          />
        )

      case 'open-select': {
        const curStr = val === undefined || val === null ? '' : String(val)
        const matchesPreset = (opts ?? []).some((o) => String(o.value) === curStr)
        return (
          <div className="flex items-center gap-2 flex-wrap justify-end">
            <SelectField
              ariaLabel={field.label}
              disabled={effectiveReadonly}
              value={matchesPreset ? curStr : ''}
              onChange={(next) => setRootValues((prev) => setAt(prev, path, coerceSelectOption(opts, next)))}
              className="w-44"
            >
              <option value="">（预设项 / 自填）</option>
              {(opts ?? []).map((o) => (
                <option key={String(o.value)} value={String(o.value)}>
                  {o.label}
                </option>
              ))}
            </SelectField>
            <input
              type="text"
              disabled={effectiveReadonly}
              value={curStr}
              placeholder={field.placeholder || '或手动输入'}
              onChange={(e) => {
                const t = e.target.value
                setRootValues((prev) => setAt(prev, path, t.trim() === '' ? undefined : t))
              }}
              className={`w-44 px-3 py-1.5 rounded-[var(--r-inset)] border bg-[var(--bg-surface)] font-mono text-[13px] text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)] disabled:opacity-50 ${
                directErr ? 'border-[var(--status-danger)]' : 'border-[var(--border-subtle)]'
              }`}
            />
          </div>
        )
      }

      case 'select':
        return (
          <SelectField
            ariaLabel={field.label}
            disabled={effectiveReadonly}
            value={val === undefined || val === null ? '' : String(val)}
            onChange={(next) => setRootValues((prev) => setAt(prev, path, coerceSelectOption(opts, next)))}
            className="w-56"
          >
            <option value="">（未设置）</option>
            {(opts ?? []).map((o) => (
              <option key={String(o.value)} value={String(o.value)}>
                {o.label}
              </option>
            ))}
          </SelectField>
        )

      case 'number':
      case 'text':
      default:
        return (
          <>
            <input
              type={kind === 'number' ? 'number' : 'text'}
              list={field.suggest?.length ? datalistId : undefined}
              disabled={effectiveReadonly}
              value={display(field, val)}
              placeholder={field.placeholder}
              onChange={(e) => {
                const parsed = parseInput(field, e.target.value)
                if ('value' in parsed) setRootValues((prev) => setAt(prev, path, parsed.value))
              }}
              className={`w-64 px-3 py-1.5 rounded-[var(--r-inset)] border bg-[var(--bg-surface)] text-[13px] text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)] disabled:opacity-50 ${
                directErr ? 'border-[var(--status-danger)]' : 'border-[var(--border-subtle)]'
              }`}
            />
            {field.suggest?.length ? (
              <datalist id={datalistId}>
                {field.suggest.map((s) => (
                  <option key={s} value={s} />
                ))}
              </datalist>
            ) : null}
          </>
        )
    }
  }

  return (
    <div data-testid={`ff-field-${pk}`}>
      <SettingsRow
        className={depth > 0 ? 'px-3.5 py-2.5' : undefined}
        title={field.label}
        badge={
          <div className="flex items-center gap-1.5">
            {field.unit ? <span className="text-xs text-[var(--ink-tertiary)]">({field.unit})</span> : null}
            {field.required ? <span className="text-xs text-[var(--status-danger)]">*</span> : null}
            {widen ? <StatusPill tone="warn">放宽提示</StatusPill> : null}
          </div>
        }
        description={
          field.help || widen ? (
            <span>
              {field.help || ''}
              {widen ? (field.help ? ` · ${widen}` : widen) : ''}
            </span>
          ) : undefined
        }
        control={isStacked ? undefined : renderControl()}
      >
        {isStacked ? renderControl() : null}
        <FieldErrorBanner pk={pk} message={directErr} />
      </SettingsRow>
    </div>
  )
}
