import { useEffect, useMemo, useRef, type RefObject } from 'react'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { Icon, type IconName } from '../../lib/icons.tsx'
import { FloatingPopover } from '../ui.tsx'
import { filterSlashCommands, handleSlashKeyDown } from './slash-helpers.ts'

export { filterSlashCommands, handleSlashKeyDown }

export type SlashCommand = {
  name: string
  label: string
  description: string
  group: '会话控制' | '视角与占卜' | '切换档位' | '快捷跳转'
  icon: IconName
}

export const DEFAULT_SLASH_COMMANDS: readonly SlashCommand[] = [
  { name: 'new', label: '/new', description: '清空当前上下文，开启一段新对话', group: '会话控制', icon: 'plus' },
  { name: 'task', label: '/task', description: '填入自然语言引导，让助手带着上下文派后台任务', group: '会话控制', icon: 'tasks' },
  { name: 'stop', label: '/stop', description: '立即中止当前正在生成的这一轮回复', group: '会话控制', icon: 'stop' },
  { name: 'cancel', label: '/cancel', description: '取消当前排队与执行中的请求', group: '会话控制', icon: 'close' },
  { name: 'ease', label: '/ease', description: '切换省心模式（只推必须你拍板的事项）', group: '会话控制', icon: 'bell' },
  { name: 'gua', label: '/gua', description: '六爻起卦（问一件事，现场起卦）', group: '视角与占卜', icon: 'sparkle' },
  { name: 'zhanbu', label: '/zhanbu', description: '紫微占卜（紫占事盘）', group: '视角与占卜', icon: 'moon' },
  { name: 'bazi', label: '/bazi', description: '看八字命盘（四柱 / 五行 / 流月）', group: '视角与占卜', icon: 'sun' },
  { name: 'ziwei', label: '/ziwei', description: '看紫微命盘（十二宫 / 大限 / 流月）', group: '视角与占卜', icon: 'globe' },
  { name: 'mirror', label: '/mirror', description: '初识镜像（命盘初印象与自我校准）', group: '视角与占卜', icon: 'self' },
  { name: 'work', label: '/work', description: '将本轮切换为干活档 (work) 模型', group: '切换档位', icon: 'work' },
  { name: 'expert', label: '/expert', description: '将本轮切换为专家档 (expert) 模型', group: '切换档位', icon: 'sparkle' },
  { name: 'light', label: '/light', description: '将本轮切换为轻量档 (light) 模型', group: '切换档位', icon: 'cpu' },
  { name: 'models', label: '/models', description: '打开设置 · 模型与供应商路由', group: '快捷跳转', icon: 'sliders' },
  { name: 'connectors', label: '/connectors', description: '打开设置 · 飞书 / 微信 / 信息源接入', group: '快捷跳转', icon: 'plug' },
]

export type SlashPopoverProps = {
  open: boolean
  /** Everything typed after `/` up to the cursor. */
  query: string
  commands?: readonly SlashCommand[]
  focusedIndex: number
  onFocusedIndexChange: (index: number) => void
  onSelect: (command: SlashCommand) => void
  onClose: () => void
  /** Anchor element (typically the composer container) for collision-aware positioning. */
  anchor?: RefObject<HTMLElement | null>
}

/**
 * Cindy-style `/` slash-command floating popover anchored above the chat composer via @base-ui/react Popover.
 * Keeps textarea focus intact (initialFocus/finalFocus = false) so IME and arrow/enter selection stay seamless.
 */
export function SlashPopover({
  open,
  query,
  commands = DEFAULT_SLASH_COMMANDS,
  focusedIndex,
  onFocusedIndexChange,
  onSelect,
  onClose,
  anchor,
}: SlashPopoverProps) {
  const fallbackAnchorRef = useRef<HTMLSpanElement>(null)
  const focusedRef = useRef<HTMLButtonElement>(null)
  const anchorRef = anchor ?? fallbackAnchorRef

  // Keep showing the last active query/index while Base UI animates out so exit doesn't flash the full list.
  const shown = useRef({ query, focusedIndex })
  if (open) shown.current = { query, focusedIndex }
  const viewQuery = open ? query : shown.current.query
  const viewIndex = open ? focusedIndex : shown.current.focusedIndex
  const filtered = useMemo(() => filterSlashCommands(commands, viewQuery), [commands, viewQuery])

  useEffect(() => {
    if (!open || filtered.length === 0) return
    if (focusedIndex < 0 || focusedIndex >= filtered.length) onFocusedIndexChange(0)
  }, [open, filtered.length, focusedIndex, onFocusedIndexChange])

  useEffect(() => {
    if (!open) return
    focusedRef.current?.scrollIntoView({ block: 'nearest' })
  }, [open, focusedIndex])

  return (
    <>
      {!anchor ? <span ref={fallbackAnchorRef} className="block h-0 w-full pointer-events-none" aria-hidden="true" /> : null}
      <FloatingPopover
        open={open}
        anchor={anchorRef}
        side="top"
        align="start"
        sideOffset={8}
        collisionPadding={8}
        initialFocus={false}
        finalFocus={false}
        role="listbox"
        ariaLabel="斜杠命令"
        testId="slash-popover"
        className="w-[min(396px,calc(100vw-40px))]"
        onOpenChange={(next, details) => {
          if (next) return
          // Never dismiss when Escape is canceling an active Chinese IME composition.
          if (details.reason === 'escape-key' && details.event instanceof KeyboardEvent && isComposingKey(details.event)) {
            details.cancel()
            return
          }
          // Clicking back inside the anchored composer/textarea keeps `/` editing alive.
          const anchorEl = anchorRef.current
          if (
            details.reason === 'outside-press' &&
            anchorEl &&
            details.event?.target instanceof Node &&
            anchorEl.contains(details.event.target)
          ) {
            details.cancel()
            return
          }
          onClose()
        }}
      >
        <div className="px-3 py-1.5 border-b border-[var(--border-subtle)] bg-[var(--bg-subtle)]/50 flex items-center justify-between text-xs text-[var(--ink-tertiary)]">
          <span>斜杠命令</span>
          <span className="font-mono">↑↓ 选择 · ↵ 执行 · ESC 关闭</span>
        </div>
        <div className="max-h-[280px] overflow-y-auto py-1">
          {filtered.length === 0 ? (
            <div className="px-3.5 py-5 text-center text-xs text-[var(--ink-tertiary)]">
              没有匹配的命令「/{viewQuery.replace(/^\/+/, '')}」
            </div>
          ) : (
            filtered.map((cmd, idx) => {
              const active = idx === viewIndex
              const prevGroup = idx > 0 ? filtered[idx - 1]!.group : null
              const showGroup = cmd.group !== prevGroup
              return (
                <div key={cmd.name}>
                  {showGroup ? (
                    <div className="px-3 pt-1.5 pb-0.5 text-xs font-medium text-[var(--ink-tertiary)]">
                      {cmd.group}
                    </div>
                  ) : null}
                  <button
                    ref={active ? focusedRef : undefined}
                    type="button"
                    role="option"
                    aria-selected={active}
                    data-testid={`slash-cmd-${cmd.name}`}
                    onMouseEnter={() => onFocusedIndexChange(idx)}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => onSelect(cmd)}
                    className={`w-full px-3 py-1.5 text-left flex items-center gap-2.5 transition-colors ${
                      active
                        ? 'bg-[var(--accent-soft)] text-[var(--accent)]'
                        : 'text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)]'
                    }`}
                  >
                    <Icon
                      name={cmd.icon}
                      size={13}
                      className={active ? 'text-[var(--accent)] shrink-0' : 'text-[var(--ink-tertiary)] shrink-0'}
                    />
                    <span className="font-mono text-xs font-medium shrink-0 w-[86px]">{cmd.label}</span>
                    <span className="text-xs text-[var(--ink-secondary)] truncate flex-1">
                      {cmd.description}
                    </span>
                  </button>
                </div>
              )
            })
          )}
        </div>
      </FloatingPopover>
    </>
  )
}
