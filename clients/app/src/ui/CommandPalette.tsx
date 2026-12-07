// Desktop keyboard-first Command Palette (⌘K / Ctrl+K): Raycast × Linear ergonomics.
// Web/Electron only (returns null on native). Respects CJK IME composition (isComposing / keyCode 229).
import { useEffect, useMemo, useRef, useState, type ComponentRef } from 'react'
import { Modal, Platform, Pressable, ScrollView, Text, TextInput, View } from 'react-native'
import { useRouter, type Href } from 'expo-router'
import { Uniwind, useUniwind } from 'uniwind'
import { bridge } from '../bridge.ts'
import { store, usePairing } from '../conn/client.ts'
import { isComposingKey, keyInfo } from '../render/ime.ts'
import { useList } from '../store/hooks.ts'
import { Icon } from './Icon'
import type { IconName } from './Icon.d.ts'

export type CommandItem = {
  id: string
  label: string
  sub: string
  icon: IconName
  shortcut?: string
  run: () => void
}

export function filterCommands(items: readonly CommandItem[], query: string): CommandItem[] {
  const q = query.trim().toLowerCase()
  if (!q) return [...items]
  return items.filter((it) => `${it.label} ${it.sub}`.toLowerCase().includes(q))
}

export function isCommandPaletteShortcut(e: { metaKey?: boolean; ctrlKey?: boolean; shiftKey?: boolean; altKey?: boolean; key?: string; isComposing?: boolean; keyCode?: number }): boolean {
  if (isComposingKey(e)) return false
  if (!(e.metaKey || e.ctrlKey) || e.shiftKey || e.altKey) return false
  return (e.key ?? '').toLowerCase() === 'k'
}

export function CommandPalette({ open, onOpenChange }: { open: boolean; onOpenChange: (next: boolean) => void }) {
  const router = useRouter()
  const paired = usePairing()
  const { theme } = useUniwind()
  const threads = useList(store, 'thread')
  const [query, setQuery] = useState('')
  const [activeIdx, setActiveIdx] = useState(0)
  const inputRef = useRef<ComponentRef<typeof TextInput>>(null)

  const close = () => onOpenChange(false)

  // Global ⌘K / Ctrl+K shortcut on Web / Electron
  useEffect(() => {
    if (Platform.OS !== 'web' || typeof window === 'undefined') return
    const onKeyDown = (e: KeyboardEvent) => {
      if (isCommandPaletteShortcut({ metaKey: e.metaKey, ctrlKey: e.ctrlKey, shiftKey: e.shiftKey, altKey: e.altKey, key: e.key, isComposing: e.isComposing, keyCode: e.keyCode })) {
        e.preventDefault()
        onOpenChange(!open)
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [open, onOpenChange])

  // Reset query and reliably focus modal search input once RN-Web Modal portal mounts
  useEffect(() => {
    if (!open) return
    setQuery('')
    setActiveIdx(0)
    const t1 = setTimeout(() => inputRef.current?.focus(), 40)
    const t2 = setTimeout(() => inputRef.current?.focus(), 140)
    return () => { clearTimeout(t1); clearTimeout(t2) }
  }, [open])

  const go = (href: Href) => {
    close()
    router.push(href)
  }

  const allItems = useMemo<CommandItem[]>(() => {
    const items: CommandItem[] = []
    if (!paired) {
      if (bridge?.bootstrap) {
        items.push({ id: 'setup', label: '首装 / 连接 VPS（SSH）', sub: '图形化部署并配对主实例', icon: 'server', run: () => go('/setup') })
      }
      items.push({ id: 'pair', label: '用配对码连接', sub: '输入或扫码连上你的主实例', icon: 'key', run: () => go('/pair') })
    }
    items.push(
      { id: 'tab-chat', label: '前往 · 对话', sub: '私人主线与内嵌审批', icon: 'chat', run: () => go('/') },
      { id: 'tab-work', label: '前往 · 办事', sub: '等你点头 · 在办的事 · 任务', icon: 'ban', run: () => go('/ban') },
      { id: 'tab-reflect', label: '前往 · 回看', sub: '前瞻 · 真实时间线 · 多视角互参', icon: 'jue', run: () => go('/jue') },
      { id: 'tab-self', label: '前往 · 自己', sub: '当下功课 · 惯性小环 · 耗与养', icon: 'gai', run: () => go('/gai') },
      { id: 'go-today', label: '查看 · 今天', sub: '今日日程与简报', icon: 'sun', run: () => go('/today') },
      { id: 'go-waiting', label: '查看 · 等你审批', sub: '全部待处理与已处理审批卡', icon: 'bell', run: () => go('/waiting') },
      { id: 'go-matters', label: '查看 · 全部事项', sub: '跨天推进的主线与支线', icon: 'ban', run: () => go('/ban/matters') },
      { id: 'go-crosschecks', label: '查看 · 多视角互参', sub: '事实、视角与原话对照记录', icon: 'can', run: () => go('/can/crosschecks') },
      { id: 'go-timeline', label: '查看 · 真实时间线', sub: '按天回看行为与感受记录', icon: 'du', run: () => go('/du/timeline') },
      { id: 'go-models', label: '设置 · 模型与档位', sub: '管理模型路由与提供商', icon: 'sparkle', run: () => go('/self/models') },
      { id: 'go-settings', label: '设置 · 视角、渠道与设备', sub: '管理它自己与运行状态', icon: 'self', run: () => go('/self') },
      {
        id: 'toggle-theme',
        label: theme === 'dark' ? '外观 · 切换日间（素瓷靛水）' : '外观 · 切换夜间（寒山银墨）',
        sub: 'Visual Spec v1.1 双主题切换',
        icon: 'sun',
        run: () => {
          Uniwind.setTheme(theme === 'dark' ? 'light' : 'dark')
          close()
        },
      },
    )

    if (paired) {
      const openThreads = threads
        .filter((t) => t.data.status === 'open' && t.data.lane !== 'console:main')
        .sort((a, b) => (b.data.last_item_at ?? b.data.created_at) - (a.data.last_item_at ?? a.data.created_at))
        .slice(0, 6)
      for (const t of openThreads) {
        items.push({
          id: `thread:${t.data.id}`,
          label: `线程 · ${t.data.title || '未命名线程'}`,
          sub: t.data.kind === 'feishu' ? '飞书影子线程（只读）' : '独立对话线程',
          icon: 'thread',
          run: () => go(`/thread/${t.data.id}` as Href),
        })
      }
    }
    return items
  }, [paired, theme, threads])

  const filtered = useMemo(() => filterCommands(allItems, query), [allItems, query])
  const safeIdx = filtered.length ? Math.min(activeIdx, filtered.length - 1) : 0

  if (Platform.OS !== 'web') return null

  return (
    <Modal transparent visible={open} animationType="fade" onShow={() => inputRef.current?.focus()} onRequestClose={close}>
      <View className="flex-1 items-center pt-[12vh] px-4">
        <Pressable accessibilityRole="button" accessibilityLabel="关闭指令面板" onPress={close} className="absolute inset-0 bg-black/40" />
        <View
          testID="command-palette"
          className="w-full max-w-[540px] rounded-xl border border-border bg-popover overflow-hidden"
        >
          <View className="flex-row items-center gap-2.5 px-4 py-3 border-b border-border">
            <Icon name="search" size={15} className="text-muted-foreground shrink-0" />
            <TextInput
              ref={inputRef}
              autoFocus
              testID="cmd-search-input"
              value={query}
              onChangeText={(t) => { setQuery(t); setActiveIdx(0) }}
              placeholder="输入分区、线程或操作（如：回看、审批、夜间）…"
              placeholderTextColorClassName="accent-muted-foreground"
              className="flex-1 text-foreground text-[14px]"
              onKeyPress={(e) => {
                const ne = e.nativeEvent as unknown as Parameters<typeof keyInfo>[0]
                if (isComposingKey(keyInfo(ne))) return
                const k = ne.key
                if (k === 'Escape') {
                  close()
                } else if (k === 'ArrowDown' && filtered.length) {
                  ;(e as unknown as { preventDefault?: () => void }).preventDefault?.()
                  setActiveIdx((i) => (i + 1) % filtered.length)
                } else if (k === 'ArrowUp' && filtered.length) {
                  ;(e as unknown as { preventDefault?: () => void }).preventDefault?.()
                  setActiveIdx((i) => (i - 1 + filtered.length) % filtered.length)
                } else if (k === 'Enter' && filtered[safeIdx]) {
                  ;(e as unknown as { preventDefault?: () => void }).preventDefault?.()
                  filtered[safeIdx].run()
                }
              }}
            />
            <Pressable onPress={close} className="px-2 py-0.5 rounded-md bg-muted border border-border">
              <Text className="text-muted-foreground text-[11px] font-mono">Esc</Text>
            </Pressable>
          </View>

          <ScrollView className="max-h-[320px]" contentContainerClassName="p-1.5 gap-0.5" keyboardShouldPersistTaps="handled">
            {filtered.length ? filtered.map((it, i) => {
              const active = i === safeIdx
              return (
                <Pressable
                  key={it.id}
                  onPress={it.run}
                  accessibilityRole="button"
                  className={`flex-row items-center gap-2.5 px-3 py-2.5 rounded-lg ${active ? 'bg-primary/10' : 'hover:bg-muted/70'}`}
                >
                  <Icon name={it.icon} size={15} className={active ? 'text-primary shrink-0' : 'text-muted-foreground shrink-0'} />
                  <View className="flex-1 min-w-0">
                    <Text numberOfLines={1} className="text-foreground text-[13px] font-medium">{it.label}</Text>
                    <Text numberOfLines={1} className="text-muted-foreground text-[11.5px]">{it.sub}</Text>
                  </View>
                  {it.shortcut ? (
                    <View className="px-1.5 py-0.5 rounded-md bg-muted border border-border">
                      <Text className="text-muted-foreground text-[10.5px] font-mono">{it.shortcut}</Text>
                    </View>
                  ) : null}
                </Pressable>
              )
            }) : (
              <View className="py-8 items-center">
                <Text className="text-muted-foreground text-xs">没有匹配的指令</Text>
              </View>
            )}
          </ScrollView>

          <View className="flex-row items-center justify-between px-4 py-2 border-t border-border bg-secondary/70">
            <Text className="text-muted-foreground text-[11px]">↑↓ 选择 · Enter 执行</Text>
            <Text className="text-muted-foreground text-[11px]">⌘K 随时呼出</Text>
          </View>
        </View>
      </View>
    </Modal>
  )
}
