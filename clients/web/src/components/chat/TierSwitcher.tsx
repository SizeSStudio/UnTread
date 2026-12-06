import { useState } from 'react'
import { Menu } from '@base-ui/react/menu'
import { Icon } from '../../lib/icons.tsx'

export type ChatTier = 'chat' | 'work' | 'light' | 'expert'

export type TierOption = {
  tier: ChatTier
  label: string
  hint: string
  model?: string | null
  endpoint?: string | null
  configured?: boolean
}

export const DEFAULT_TIER_META: Record<ChatTier, { label: string; short: string; hint: string }> = {
  chat: { label: '主对话', short: 'chat', hint: '日常交流与主线思考' },
  work: { label: '干活档', short: 'work', hint: '任务编排与结构化整理' },
  light: { label: '轻量档', short: 'light', hint: '快速问答与低开销分拣' },
  expert: { label: '专家档', short: 'expert', hint: '深度推理与复杂判断' },
}

export type TierSwitcherProps = {
  tier: ChatTier
  onChangeTier: (tier: ChatTier) => void
  /** Resolved tier options (from `/api/v1/models`). Falls back to defaults if omitted. */
  tiers?: TierOption[]
  thinking: boolean
  onToggleThinking: (next: boolean) => void
  /** Optional shortcut to jump straight into Settings → Models. */
  onOpenModels?: () => void
  /** Optional engine indicator & ease-mode toggle surfaced inside the popover instead of cluttering the bar. */
  isAgyHarness?: boolean
  easeOn?: boolean
  easeBusy?: boolean
  onToggleEase?: () => void
  /** When true, caller renders the thinking toggle separately in the left tool group. */
  hideThinkingToggle?: boolean
  disabled?: boolean
}

function shortModelLabel(model: string | null | undefined): string {
  if (!model) return '未配置'
  const idx = model.lastIndexOf('/')
  const base = idx >= 0 ? model.slice(idx + 1) : model
  return base.length > 24 ? `${base.slice(0, 22)}…` : base
}

/**
 * Quiet borderless model/tier dropdown built on @base-ui/react Menu.
 * Collision-aware positioning, keyboard roving focus, outside-click & Escape dismiss are handled by Base UI.
 */
export function TierSwitcher({
  tier,
  onChangeTier,
  tiers,
  thinking,
  onToggleThinking,
  onOpenModels,
  isAgyHarness = false,
  easeOn = false,
  easeBusy = false,
  onToggleEase,
  hideThinkingToggle = false,
  disabled = false,
}: TierSwitcherProps) {
  const [open, setOpen] = useState(false)

  const resolvedTiers: TierOption[] = tiers?.length
    ? tiers
    : (['chat', 'work', 'light', 'expert'] as const).map((t) => ({
        tier: t,
        label: DEFAULT_TIER_META[t].label,
        hint: DEFAULT_TIER_META[t].hint,
        model: null,
        endpoint: null,
        configured: false,
      }))

  const active = resolvedTiers.find((t) => t.tier === tier) ?? resolvedTiers[0]!
  const compactTriggerText =
    tier === 'chat'
      ? active.model
        ? shortModelLabel(active.model)
        : active.label
      : active.model
        ? `${active.label} · ${shortModelLabel(active.model)}`
        : active.label

  return (
    <div className="relative inline-flex items-center gap-1 min-w-0">
      <Menu.Root open={open} onOpenChange={setOpen} disabled={disabled} modal={false}>
        <Menu.Trigger
          data-testid="tier-switcher-trigger"
          disabled={disabled}
          title={`当前档位：${active.label}${active.model ? ` · ${active.model}` : ''}${isAgyHarness ? ' · agy 订阅' : ''}${easeOn ? ' · 省心模式已开' : ''}`}
          className={`h-8 px-2.5 rounded-lg inline-flex items-center gap-1.5 min-w-0 max-w-full text-sm transition-colors whitespace-nowrap disabled:opacity-50 ${
            open
              ? 'bg-[var(--bg-subtle)] text-[var(--ink-primary)]'
              : 'text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)]'
          }`}
        >
          {easeOn ? (
            <span
              className="w-1.5 h-1.5 rounded-full bg-[var(--status-ok)] shrink-0"
              aria-label="省心模式已开启"
            />
          ) : null}
          <span className="min-w-0 max-w-[175px] truncate">{compactTriggerText}</span>
          <Icon
            name="chevronDown"
            size={13}
            className={`ut-chevron shrink-0 text-[var(--ink-tertiary)] transition-transform duration-150 ease-[var(--ease-ui)] ${open ? 'rotate-180' : ''}`}
          />
        </Menu.Trigger>

        <Menu.Portal>
          <Menu.Positioner side="top" align="end" sideOffset={8} collisionPadding={8} className="z-50 outline-none">
            <Menu.Popup
              aria-label="对话档位与偏好"
              data-testid="tier-switcher-menu"
              className="ut-pop ut-pop-up origin-[var(--transform-origin)] w-[304px] ut-card shadow-[var(--shadow-lg)] overflow-hidden py-1 outline-none"
            >
              <div className="px-3 py-2 text-xs font-medium text-[var(--ink-tertiary)] border-b border-[var(--border-subtle)] flex items-center justify-between gap-2">
                <span>本轮对话档位</span>
                {isAgyHarness ? (
                  <span className="inline-flex items-center gap-1 text-xs text-[var(--accent)] font-medium">
                    <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)]" />
                    <span>agy 订阅</span>
                  </span>
                ) : (
                  <span className="font-mono">tier</span>
                )}
              </div>

              <Menu.RadioGroup
                value={tier}
                onValueChange={(next) => onChangeTier(next as ChatTier)}
                className="py-1 flex flex-col"
              >
                {resolvedTiers.map((opt) => {
                  const selected = opt.tier === tier
                  const unconfigured = opt.configured === false && !opt.model
                  return (
                    <Menu.RadioItem
                      key={opt.tier}
                      value={opt.tier}
                      closeOnClick
                      data-testid={`tier-option-${opt.tier}`}
                      className={`w-full px-3 py-2 text-left flex items-start gap-2.5 transition-colors outline-none cursor-pointer ${
                        selected
                          ? 'bg-[var(--accent-soft)] text-[var(--accent)] data-[highlighted]:bg-[var(--accent-soft)]'
                          : 'text-[var(--ink-primary)] data-[highlighted]:bg-[var(--bg-subtle)]'
                      }`}
                    >
                      <span className="mt-0.5 w-3.5 h-3.5 flex items-center justify-center shrink-0">
                        <Menu.RadioItemIndicator keepMounted={false}>
                          <Icon name="check" size={13} className="text-[var(--accent)]" />
                        </Menu.RadioItemIndicator>
                      </span>
                      <div className="min-w-0 flex-1">
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-sm font-medium">{opt.label}</span>
                          <span className="font-mono text-xs text-[var(--ink-tertiary)]">{opt.tier}</span>
                        </div>
                        <div className="text-xs text-[var(--ink-tertiary)] truncate mt-0.5">
                          {unconfigured
                            ? `${opt.hint} · 尚未配置模型`
                            : `${opt.endpoint ? `${opt.endpoint} / ` : ''}${opt.model}`}
                        </div>
                      </div>
                    </Menu.RadioItem>
                  )
                })}
              </Menu.RadioGroup>

              {onToggleEase ? (
                <div className="px-1.5 py-1.5 border-t border-[var(--border-subtle)]">
                  <Menu.Item
                    closeOnClick={false}
                    disabled={easeBusy}
                    data-testid="composer-ease-toggle"
                    onClick={() => onToggleEase()}
                    className="w-full px-1.5 py-1.5 rounded-[var(--r-micro)] text-left flex items-center justify-between gap-2 data-[highlighted]:bg-[var(--bg-subtle)] transition-colors outline-none cursor-pointer data-[disabled]:opacity-50 data-[disabled]:cursor-not-allowed"
                  >
                    <div className="min-w-0">
                      <div className="text-sm font-medium text-[var(--ink-primary)]">省心模式</div>
                      <div className="text-xs text-[var(--ink-tertiary)]">只推必须你拍板的事项，减少打扰</div>
                    </div>
                    <span
                      className={`px-2 py-0.5 rounded-full text-xs shrink-0 ${
                        easeOn
                          ? 'bg-[var(--status-online-bg)] text-[var(--status-ok)] font-medium'
                          : 'bg-[var(--bg-subtle)] text-[var(--ink-tertiary)]'
                      }`}
                    >
                      {easeOn ? '已开' : '关闭'}
                    </span>
                  </Menu.Item>
                </div>
              ) : null}

              {onOpenModels ? (
                <div className="px-1.5 py-1.5 border-t border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40">
                  <Menu.Item
                    closeOnClick
                    onClick={() => onOpenModels()}
                    className="w-full px-1.5 py-1.5 rounded-[var(--r-micro)] text-left text-xs text-[var(--ink-secondary)] data-[highlighted]:text-[var(--accent)] data-[highlighted]:bg-[var(--bg-surface)] inline-flex items-center justify-between transition-colors outline-none cursor-pointer"
                  >
                    <span>管理供应商与分档模型…</span>
                    <Icon name="chevron" size={12} />
                  </Menu.Item>
                </div>
              ) : null}
            </Menu.Popup>
          </Menu.Positioner>
        </Menu.Portal>
      </Menu.Root>

      {!hideThinkingToggle ? (
        <button
          type="button"
          data-testid="thinking-toggle"
          disabled={disabled}
          aria-pressed={thinking}
          onClick={() => onToggleThinking(!thinking)}
          title={thinking ? '深度思考已开启（消耗更多推理 Token）' : '点击开启深度思考'}
          className={`h-8 px-2.5 rounded-lg inline-flex items-center gap-1.5 text-sm whitespace-nowrap transition-colors disabled:opacity-50 ${
            thinking
              ? 'bg-[var(--accent-soft)] text-[var(--accent)] font-medium'
              : 'text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)]'
          }`}
        >
          <Icon name="sparkle" size={14} />
          <span>思考</span>
        </button>
      ) : null}
    </div>
  )
}
