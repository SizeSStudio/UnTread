import { useEffect, useMemo, useState, type ReactNode } from 'react'
import { SegmentedControl, StatusPill, Switch } from '../../../components/ui.tsx'
import { Icon } from '../../../lib/icons.tsx'
import {
  buildHarnessTierSaveDraft,
  DEFAULT_THOUGHT_SEGMENTS,
  effectiveTier,
  ensureModelChoices,
  formatModelOptionLabel,
  initTierDrafts,
  modelDisplayName,
  THOUGHT_OPTIONS,
  THOUGHT_SHORT,
  TIER_META,
  TIER_ORDER,
  type HarnessObj,
  type ModelsData,
  type ThoughtLevel,
  type TierDraftMap,
  type TierKey,
  type TierThoughtValue,
} from './helpers.ts'

/** A native select carrying its own test id (the shared SelectField puts none on the <select>). */
function CellSelect({
  testId,
  value,
  onChange,
  disabled,
  ariaLabel,
  children,
}: {
  testId: string
  value: string
  onChange: (v: string) => void
  disabled?: boolean
  ariaLabel: string
  children: ReactNode
}) {
  return (
    <div className="relative flex items-center">
      <select
        data-testid={testId}
        aria-label={ariaLabel}
        value={value}
        disabled={disabled}
        onChange={(e) => onChange(e.target.value)}
        className="w-full appearance-none pl-2.5 pr-7 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] hover:border-[var(--border-strong)] focus:border-[var(--accent)] focus:outline-none text-[13px] text-[var(--ink-primary)] transition-colors cursor-pointer disabled:opacity-50 disabled:cursor-default"
      >
        {children}
      </select>
      <Icon name="chevronDown" size={13} className="pointer-events-none absolute right-2 text-[var(--ink-tertiary)]" />
    </div>
  )
}

/**
 * 模型与档位's first screen: one table, a row per tier, showing the engine, the model and the thought level the tier
 * actually runs on, each editable in place. On the agy harness a change saves at once (open settings → 模型与档位 →
 * pick a model: three clicks). On Pi the rows are a draft until 「启用 Antigravity 并保存档位」.
 */
export function HarnessSection({
  liveHarness,
  saving,
  cfgBusy,
  onSaveHarness,
}: {
  liveHarness: ModelsData['harness'] | undefined
  saving: boolean
  cfgBusy: boolean
  onSaveHarness: (draft: HarnessObj, note?: string) => void
}) {
  const [tiers, setTiers] = useState<TierDraftMap>(() => initTierDrafts(liveHarness))
  const [defaultThought, setDefaultThought] = useState<ThoughtLevel>(liveHarness?.thought_level ?? 'high')
  const [triageViaHarness, setTriageViaHarness] = useState<boolean>(liveHarness?.triage_via_harness ?? true)

  const savedSignature = useMemo(
    () =>
      JSON.stringify({
        model: liveHarness?.model ?? '',
        thought: liveHarness?.thought_level ?? 'high',
        triageOn: liveHarness?.triage_via_harness ?? true,
        triageModel: liveHarness?.triage_model ?? '',
        tiers: liveHarness?.tier_models ?? {},
      }),
    [liveHarness?.model, liveHarness?.thought_level, liveHarness?.triage_via_harness, liveHarness?.triage_model, liveHarness?.tier_models],
  )

  // Resync drafts only when the saved values change, so 「刷新底层模型」 refreshes the catalog without wiping edits.
  useEffect(() => {
    if (!liveHarness) return
    setTiers(initTierDrafts(liveHarness))
    setDefaultThought(liveHarness.thought_level || 'high')
    setTriageViaHarness(liveHarness.triage_via_harness)
  }, [savedSignature])

  const modelChoices = useMemo(() => ensureModelChoices(liveHarness?.agy_models, tiers), [liveHarness?.agy_models, tiers])

  const baseline = useMemo(
    () =>
      buildHarnessTierSaveDraft({
        tiers: initTierDrafts(liveHarness),
        defaultThought: liveHarness?.thought_level || 'high',
        triageViaHarness: liveHarness?.triage_via_harness ?? true,
      }),
    [savedSignature],
  )
  const currentDraft = useMemo(
    () => buildHarnessTierSaveDraft({ tiers, defaultThought, triageViaHarness }),
    [tiers, defaultThought, triageViaHarness],
  )

  const hasChanges = JSON.stringify(baseline) !== JSON.stringify(currentDraft)
  const isAgyActive = liveHarness?.kind === 'agy-acp'
  const detectedCount = liveHarness?.agy_models?.length ?? 0
  const locked = saving || cfgBusy

  /** Apply a change; on the agy harness it is saved right away. */
  const commit = (
    next: { tiers?: TierDraftMap; defaultThought?: ThoughtLevel; triageViaHarness?: boolean },
    note: string,
  ) => {
    const t = next.tiers ?? tiers
    const d = next.defaultThought ?? defaultThought
    const tr = next.triageViaHarness ?? triageViaHarness
    if (next.tiers) setTiers(t)
    if (next.defaultThought) setDefaultThought(d)
    if (next.triageViaHarness !== undefined) setTriageViaHarness(tr)
    if (isAgyActive) onSaveHarness(buildHarnessTierSaveDraft({ tiers: t, defaultThought: d, triageViaHarness: tr }), note)
  }

  const setTierModel = (tier: TierKey, model: string) => {
    const t = { ...tiers, [tier]: { model, thought: model ? tiers[tier].thought : '' } }
    commit({ tiers: t }, `${TIER_META[tier].label} → ${model ? modelDisplayName(model, modelChoices) : '跟随默认'}`)
  }
  const setTierThought = (tier: TierKey, thought: TierThoughtValue) => {
    const t = { ...tiers, [tier]: { ...tiers[tier], thought } }
    commit({ tiers: t }, `${TIER_META[tier].label}思考深度 → ${thought ? THOUGHT_SHORT[thought] : '默认'}`)
  }

  const engineLabel = isAgyActive ? 'agy 订阅' : 'agy（未启用）'

  return (
    <section className="flex flex-col gap-3" data-testid="harness-selector-card">
      <div className="flex items-center justify-between gap-3 flex-wrap px-0.5">
        <h2 className="text-[15px] font-semibold text-[var(--ink-primary)]">每档用哪个模型</h2>
        <div className="flex items-center gap-1.5 flex-wrap justify-end">
          {liveHarness?.agy_available ? (
            <StatusPill tone="ok" dot>
              agy {liveHarness.agy_version || ''} · {detectedCount} 个可用模型
            </StatusPill>
          ) : (
            <StatusPill tone="warn" dot>
              未检测到本机 agy
            </StatusPill>
          )}
        </div>
      </div>

      {liveHarness && !isAgyActive ? (
        <div data-testid="harness-pi-notice" className="px-3.5 py-2.5 rounded-[var(--r-inset)] bg-[var(--status-pending-bg)] text-xs text-[var(--ink-secondary)] leading-relaxed">
          现在对话走的是自定义端点 (Pi)。下表是改用 agy 后每档的模型，点底部「启用 Antigravity 并保存档位」才生效。
        </div>
      ) : null}
      {liveHarness && !liveHarness.agy_available ? (
        <div className="px-3.5 py-2.5 rounded-[var(--r-inset)] bg-[var(--status-pending-bg)] text-xs text-[var(--status-warn)] leading-relaxed">
          主节点的 PATH 里没有 <code className="font-mono">agy</code>：装好 Antigravity CLI 并登录后，点右上角「刷新底层模型」。
        </div>
      ) : null}

      <div className="ut-card overflow-hidden">
        <table data-testid="tier-table" className="w-full text-[13px] border-collapse">
          <thead>
            <tr className="bg-[var(--bg-subtle)]/45 text-xs font-medium text-[var(--ink-tertiary)] text-left">
              <th scope="col" className="px-4 py-2 font-medium">档位</th>
              <th scope="col" className="px-2 py-2 font-medium w-[104px]">引擎</th>
              <th scope="col" className="px-2 py-2 font-medium w-[236px]">模型</th>
              <th scope="col" className="px-2 pr-4 py-2 font-medium w-[132px]">思考深度</th>
            </tr>
          </thead>
          <tbody className="divide-y divide-[var(--border-subtle)]">
            {TIER_ORDER.map((tier) => {
              const meta = TIER_META[tier]
              const draft = tiers[tier]
              const eff = effectiveTier(tier, tiers, defaultThought)
              const effName = modelDisplayName(eff.model, modelChoices)
              return (
                <tr
                  key={tier}
                  data-testid={`tier-row-${tier}`}
                  data-model={eff.model}
                  data-thought={eff.thought}
                  className="align-middle"
                >
                  <th scope="row" className="px-4 py-2.5 text-left font-normal">
                    <div className="text-sm font-medium text-[var(--ink-primary)]">{meta.label}</div>
                    <div className="text-xs text-[var(--ink-tertiary)] mt-0.5 leading-snug truncate max-w-[260px]" title={meta.desc}>
                      {meta.desc}
                    </div>
                  </th>
                  <td className="px-2 py-2.5 text-xs text-[var(--ink-secondary)]" data-testid={`tier-engine-${tier}`}>
                    {engineLabel}
                  </td>
                  <td className="px-2 py-2.5">
                    <CellSelect
                      testId={`tier-model-select-${tier}`}
                      value={draft.model}
                      onChange={(v) => setTierModel(tier, v)}
                      disabled={locked}
                      ariaLabel={`${meta.label}模型`}
                    >
                      <option value="">{eff.inherited ? `跟随默认（${effName}）` : '跟随默认'}</option>
                      {modelChoices.map((m) => (
                        <option key={m.id} value={m.id} title={m.id}>
                          {formatModelOptionLabel(m, modelChoices)}
                        </option>
                      ))}
                    </CellSelect>
                  </td>
                  <td className="px-2 pr-4 py-2.5">
                    <CellSelect
                      testId={`tier-thought-select-${tier}`}
                      value={draft.model ? draft.thought : ''}
                      onChange={(v) => setTierThought(tier, v as TierThoughtValue)}
                      disabled={locked || !draft.model}
                      ariaLabel={`${meta.label}思考深度`}
                    >
                      {!draft.model ? (
                        <option value="">{`跟随（${THOUGHT_SHORT[eff.thought]}）`}</option>
                      ) : (
                        THOUGHT_OPTIONS.map((opt) => (
                          <option key={opt.value || 'default'} value={opt.value}>
                            {opt.value ? opt.label : `默认（${THOUGHT_SHORT[defaultThought]}）`}
                          </option>
                        ))
                      )}
                    </CellSelect>
                  </td>
                </tr>
              )
            })}
          </tbody>
        </table>

        <div className="px-4 py-3 border-t border-[var(--border-subtle)] bg-[var(--bg-subtle)]/30 flex flex-col gap-3">
          <div className="flex items-center justify-between gap-4 flex-wrap">
            <div className="min-w-0">
              <div className="text-[13px] font-medium text-[var(--ink-primary)]">默认思考深度</div>
              <div className="text-xs text-[var(--ink-secondary)] mt-0.5">没单独设思考深度的档位用它。</div>
            </div>
            <SegmentedControl
              size="xs"
              value={defaultThought}
              onChange={(v) => commit({ defaultThought: v }, `默认思考深度 → ${THOUGHT_SHORT[v]}`)}
              options={[...DEFAULT_THOUGHT_SEGMENTS]}
            />
          </div>
          <div className="pt-2.5 border-t border-[var(--border-subtle)] flex items-center justify-between gap-4">
            <div className="min-w-0">
              <div className="text-[13px] font-medium text-[var(--ink-primary)]">飞书分拣和后台轻任务也走 agy</div>
              <div className="text-xs text-[var(--ink-secondary)] mt-0.5 leading-relaxed">
                开着时用上表「轻量/分拣档」的模型，不另花 API 费用。
              </div>
            </div>
            <Switch
              checked={triageViaHarness}
              onChange={(v) => commit({ triageViaHarness: v }, v ? '分拣走 agy：开' : '分拣走 agy：关')}
              label="飞书分拣和后台轻任务也走 agy"
              testId="triage-via-harness-switch"
            />
          </div>
        </div>

        {/* On agy every change saves itself; the button stays for Pi (switching engines) and for a save that failed. */}
        {!isAgyActive || hasChanges ? (
          <div className="px-4 py-3 border-t border-[var(--border-subtle)] flex items-center justify-between gap-3 flex-wrap bg-[var(--bg-surface)]">
            <div className="text-xs text-[var(--ink-secondary)] flex items-center gap-2">
              {hasChanges ? <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] shrink-0" /> : null}
              <span>{isAgyActive ? '还有没保存上的改动' : '保存后对话改走 agy，按上表分档'}</span>
            </div>
            <button
              type="button"
              data-testid="save-harness-btn"
              disabled={locked}
              onClick={() => onSaveHarness(currentDraft)}
              className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium shrink-0"
            >
              {saving ? '保存中…' : isAgyActive ? '重新保存' : '启用 Antigravity 并保存档位'}
            </button>
          </div>
        ) : null}
      </div>
    </section>
  )
}
