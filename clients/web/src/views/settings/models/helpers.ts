import type { z } from 'zod'
import type {
  ConfigRefused,
  ExecutorChoice,
  HarnessModelOption,
  ModelsRes,
} from '../../../../../../protocol/api/itself.ts'

export type ModelsData = z.infer<typeof ModelsRes>
export type ConfigRefusedData = z.infer<typeof ConfigRefused>
export type AgyModelChoice = HarnessModelOption

export type TierKey = 'chat' | 'work' | 'light' | 'expert' | 'bulk'
export type ThoughtLevel = 'low' | 'medium' | 'high' | 'xhigh'
export type TierThoughtValue = '' | ThoughtLevel

export type TierDraft = {
  model: string
  thought: TierThoughtValue
}

export type TierDraftMap = Record<TierKey, TierDraft>

export type HarnessObj = {
  kind?: 'pi' | 'agy-acp'
  binary?: string
  model?: string
  thought_level?: ThoughtLevel
  tier_models?: Record<string, string>
  triage_via_harness?: boolean
  triage_model?: string
  sandbox?: boolean
  include_default_customizations?: boolean
  [k: string]: unknown
}

export type ExecutorsObj = {
  worker?: ExecutorChoice
  lens?: ExecutorChoice
  [k: string]: unknown
}

export type ModelsFormVal = {
  harness?: HarnessObj
  executors?: ExecutorsObj
  [k: string]: unknown
}

export type PendingModelAck = {
  keys: string[]
  values: ModelsFormVal
  onSuccess?: () => void
}

export const TIER_ORDER: readonly TierKey[] = ['chat', 'work', 'light', 'expert', 'bulk']

export const TIER_META: Record<
  TierKey,
  { label: string; code: TierKey; desc: string; defaultHint: string }
> = {
  chat: {
    label: '主对话',
    code: 'chat',
    desc: '日常对话、主线思考与回复起草',
    defaultHint: 'Gemini 4 Neon',
  },
  work: {
    label: '干活档',
    code: 'work',
    desc: '任务编排、夜间整理与结构化总结',
    defaultHint: 'Gemini 4 Carbon',
  },
  light: {
    label: '轻量/分拣档',
    code: 'light',
    desc: '高频消息分拣、承诺核查与快速初筛',
    defaultHint: 'Gemini 4 Hydrogen',
  },
  expert: {
    label: '专家档',
    code: 'expert',
    desc: '深度复盘、多视角互参与复杂判断',
    defaultHint: '同主对话',
  },
  bulk: {
    label: '批量/整理档',
    code: 'bulk',
    desc: '历史资料批量导入与归纳',
    defaultHint: '同轻量档',
  },
}

export const THOUGHT_OPTIONS: ReadonlyArray<{ value: TierThoughtValue; label: string }> = [
  { value: '', label: '默认深度' },
  { value: 'low', label: '低 (Low)' },
  { value: 'medium', label: '中 (Medium)' },
  { value: 'high', label: '高 (High)' },
  { value: 'xhigh', label: '极高 (XHigh)' },
]

export const DEFAULT_THOUGHT_SEGMENTS: ReadonlyArray<{ value: ThoughtLevel; label: string }> = [
  { value: 'low', label: '低' },
  { value: 'medium', label: '中' },
  { value: 'high', label: '高' },
  { value: 'xhigh', label: '极高' },
]

export const EXECUTOR_LABELS: Record<string, { name: string; desc: string }> = {
  agy: { name: 'Antigravity (agy)', desc: '支持常规任务与受限断网镜头（六爻 / 紫微）' },
  claude: { name: 'Claude Code (claude)', desc: '支持常规任务与受限断网镜头（需 Agent SDK）' },
  codex: { name: 'Codex (codex)', desc: '适合代码与工程任务（不支持断网镜头）' },
  pi: { name: 'Pi (pi)', desc: '轻量终端执行器（不支持断网镜头）' },
}

export const DEFAULT_AGY_MODELS: ReadonlyArray<AgyModelChoice> = [
  { id: 'gemini-4-neon', name: 'Gemini 4 Neon' },
  { id: 'gemini-4-carbon', name: 'Gemini 4 Carbon' },
  { id: 'gemini-4-hydrogen', name: 'Gemini 4 Hydrogen' },
  { id: 'claude-sonnet-5-5', name: 'Claude Sonnet 5.5' },
  { id: 'claude-opus-5-5', name: 'Claude Opus 5.5' },
]

export const DEFAULT_CHAT_MODEL = 'gemini-4-neon'
export const DEFAULT_TRIAGE_MODEL = 'gemini-4-hydrogen-low'

const EFFORT_SUFFIX_RE = /-(low|medium|high|xhigh)$/

/** Split a model spec like `gemini-4-hydrogen-low` into base model id + optional effort suffix. */
export function splitTierModelSpec(spec?: string | null): TierDraft {
  const s = typeof spec === 'string' ? spec.trim() : ''
  if (!s) return { model: '', thought: '' }
  const m = EFFORT_SUFFIX_RE.exec(s)
  if (m) return { model: s.slice(0, -m[0].length), thought: m[1] as ThoughtLevel }
  return { model: s, thought: '' }
}

/** Combine base model id and optional effort level back into a tier_models spec string. */
export function composeTierModelSpec(model: string, thought: TierThoughtValue): string {
  const base = splitTierModelSpec(model).model
  if (!base) return ''
  return thought ? `${base}-${thought}` : base
}

/** Hydrate the five tier rows from live `/api/v1/models` harness state. */
export function initTierDrafts(liveHarness?: ModelsData['harness']): TierDraftMap {
  const tm = liveHarness?.tier_models ?? {}
  const chatSpec = tm.chat?.trim() || liveHarness?.model?.trim() || ''
  const lightSpec = tm.light?.trim() || liveHarness?.triage_model?.trim() || ''
  return {
    chat: splitTierModelSpec(chatSpec),
    work: splitTierModelSpec(tm.work),
    light: splitTierModelSpec(lightSpec),
    expert: splitTierModelSpec(tm.expert),
    bulk: splitTierModelSpec(tm.bulk),
  }
}

/**
 * Build the `models.yaml` harness patch from the 5-tier form.
 * Syncs `harness.model` from `chat` (base id, avoiding double effort suffix in triage) and
 * `harness.triage_model` from `light`. Deliberately omits PD-01 advanced fields (`sandbox`,
 * `include_default_customizations`) so existing user settings or PD-01 defaults remain untouched.
 */
export function buildHarnessTierSaveDraft(input: {
  tiers: TierDraftMap
  defaultThought: ThoughtLevel
  triageViaHarness: boolean
}): HarnessObj {
  const tier_models: Record<string, string> = {}
  for (const tier of TIER_ORDER) {
    const entry = input.tiers[tier]
    tier_models[tier] = composeTierModelSpec(entry.model, entry.thought)
  }
  const chatBase = splitTierModelSpec(tier_models.chat).model || DEFAULT_CHAT_MODEL
  const lightSpec = tier_models.light || DEFAULT_TRIAGE_MODEL
  return {
    kind: 'agy-acp',
    model: chatBase,
    thought_level: input.defaultThought,
    triage_via_harness: input.triageViaHarness,
    triage_model: lightSpec,
    tier_models,
  }
}

/** Merge detected `agy_models` with any custom model IDs currently configured in tier drafts. */
export function ensureModelChoices(
  detected: ReadonlyArray<AgyModelChoice> | undefined,
  drafts: TierDraftMap,
): AgyModelChoice[] {
  const baseList = detected && detected.length > 0 ? detected : DEFAULT_AGY_MODELS
  const out: AgyModelChoice[] = []
  const seen = new Set<string>()
  for (const item of baseList) {
    if (!item.id || seen.has(item.id)) continue
    seen.add(item.id)
    out.push(item)
  }
  for (const tier of TIER_ORDER) {
    const id = drafts[tier].model.trim()
    if (!id || seen.has(id)) continue
    seen.add(id)
    out.push({ id, name: `${id}（当前已配）` })
  }
  return out
}

/** Human-readable label for a model option, disambiguating duplicate display names with the raw id. */
export function formatModelOptionLabel(
  model: AgyModelChoice,
  allModels: ReadonlyArray<AgyModelChoice>,
): string {
  const cleanName = model.name.trim()
  if (!cleanName || cleanName === model.id) return model.id
  const dup = allModels.filter((m) => m.name.trim() === cleanName).length > 1
  return dup ? `${cleanName} (${model.id})` : cleanName
}

/** Describe what a tier falls back to when left empty ("跟随默认"). Keep concise so <select> never truncates. */
export function describeTierDefault(
  tier: TierKey,
  _drafts?: TierDraftMap,
  _choices?: ReadonlyArray<AgyModelChoice>,
): string {
  return TIER_META[tier].defaultHint
}

/** What hub/src/runner/agy-acp.ts resolveAgyTierModel falls back to when a tier has no tier_models entry. */
const HUB_TIER_FALLBACK: Record<TierKey, (chat: string, light: string) => string> = {
  chat: (chat) => chat || DEFAULT_CHAT_MODEL,
  work: () => 'gemini-4-carbon',
  light: (_chat, light) => light || DEFAULT_TRIAGE_MODEL,
  expert: (chat) => chat || DEFAULT_CHAT_MODEL,
  bulk: (_chat, light) => light || DEFAULT_TRIAGE_MODEL,
}

export type TierEffective = {
  /** base model id the tier runs on */
  model: string
  /** the thought level it runs at */
  thought: ThoughtLevel
  /** true when the row is empty and the model comes from the fallback (跟随默认) */
  inherited: boolean
}

/**
 * The model and thought level a tier actually runs on, as the hub resolves it (resolveAgyTierModel): its own entry,
 * else the fallback (chat and expert → the chat model, light and bulk → the light model, work → carbon); the thought
 * level from the spec's suffix, else the default. Mirrors the save draft: chat → harness.model, light → triage_model.
 */
export function effectiveTier(tier: TierKey, tiers: TierDraftMap, defaultThought: ThoughtLevel): TierEffective {
  const own = composeTierModelSpec(tiers[tier].model, tiers[tier].thought)
  const chat = splitTierModelSpec(composeTierModelSpec(tiers.chat.model, tiers.chat.thought)).model
  const light = composeTierModelSpec(tiers.light.model, tiers.light.thought)
  const spec = own || HUB_TIER_FALLBACK[tier](chat, light)
  const parsed = splitTierModelSpec(spec)
  return { model: parsed.model, thought: parsed.thought || defaultThought, inherited: !own }
}

/** Display name for a model id from the catalog, else the id itself. */
export function modelDisplayName(id: string, choices: ReadonlyArray<AgyModelChoice>): string {
  const hit = choices.find((m) => m.id === id)
  return hit ? formatModelOptionLabel(hit, choices) : id
}

export const THOUGHT_SHORT: Record<ThoughtLevel, string> = { low: '低', medium: '中', high: '高', xhigh: '极高' }
