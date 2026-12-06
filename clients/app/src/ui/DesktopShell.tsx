// Responsive desktop shell (UnTread 4-Tab IA + Visual Spec v1.1):
// - On desktop (>= 840px): 240px porcelain-slate / cold-ink sidebar with macOS hiddenInset drag region,
//   E3 BrandMark, ⌘K Command Palette trigger, 4 everyday destinations (对话/办事/回看/自己),
//   recent threads, connection status dot, and Settings footer.
// - On mobile (< 840px) or /selftest: passes children straight through (mobile uses the bottom 4-tab bar).
import { useMemo, useState, type ReactNode } from 'react'
import { Platform, Pressable, ScrollView, Text, useWindowDimensions, View } from 'react-native'
import { usePathname, useRouter, type Href } from 'expo-router'
import { store, useConn, usePairing } from '../conn/client.ts'
import { useList } from '../store/hooks.ts'
import { useWaiting } from '../useWaiting.ts'
import { bridge } from '../bridge.ts'
import { BrandMark } from './BrandMark'
import { CommandPalette } from './CommandPalette.tsx'
import { Icon } from './Icon'
import type { IconName } from './Icon.d.ts'
import { useDesktopUpdater } from './UpdateBanner.tsx'

export const DESKTOP_BREAKPOINT = 840

type NavItem = { href: Href; match: (p: string) => boolean; label: string; icon: IconName; badge?: number; alert?: boolean }

function NavRow({ item, active, onPress }: { item: NavItem; active: boolean; onPress: () => void }) {
  return (
    <Pressable
      onPress={onPress}
      accessibilityRole="button"
      className={`mac-no-drag flex-row items-center gap-2.5 px-3 py-2 rounded-lg ${active ? 'bg-card border border-border' : 'border border-transparent hover:bg-muted/70'}`}
    >
      <View className={active ? 'text-primary' : 'text-muted-foreground'}>
        <Icon name={item.icon} size={16} />
      </View>
      <Text numberOfLines={1} className={`flex-1 text-[13.5px] ${active ? 'text-foreground font-semibold' : 'text-foreground/80 font-normal'}`}>
        {item.label}
      </Text>
      {item.badge ? (
        <View className={`px-1.5 py-0.5 rounded-md min-w-[20px] items-center ${item.alert ? 'bg-warning/15' : 'bg-muted'}`}>
          <Text className={`text-[11px] font-semibold ${item.alert ? 'text-warning' : 'text-muted-foreground'}`}>
            {item.badge > 99 ? '99+' : item.badge}
          </Text>
        </View>
      ) : null}
    </Pressable>
  )
}

export function DesktopShell({ children }: { children: ReactNode }) {
  const { width } = useWindowDimensions()
  const pathname = usePathname() || '/'
  const router = useRouter()
  const connState = useConn()
  const paired = usePairing()
  const upd = useDesktopUpdater()
  const threads = useList(store, 'thread')
  const [paletteOpen, setPaletteOpen] = useState(false)

  const isDesktop = width >= DESKTOP_BREAKPOINT && pathname !== '/selftest'
  const isMacWeb = Platform.OS === 'web' && !!bridge

  const workBadge = useWaiting(store).count

  const recentThreads = useMemo(
    () => threads
      .filter((t) => t.data.status === 'open' && t.data.lane !== 'console:main')
      .sort((a, b) => Number(b.data.pinned) - Number(a.data.pinned) || (b.data.last_item_at ?? b.data.created_at) - (a.data.last_item_at ?? a.data.created_at))
      .slice(0, 5),
    [threads],
  )

  if (!isDesktop) return <View className="flex-1 bg-background">{children}</View>

  const nav: NavItem[] = [
    { href: '/', match: (p) => p === '/' || p === '/index' || p === '/today', label: '对话', icon: 'chat' },
    { href: '/ban', match: (p) => p === '/ban' || p.startsWith('/ban/') || p === '/waiting' || p === '/tasks' || p.startsWith('/task/') || p === '/threads', label: '办事', icon: 'ban', badge: workBadge, alert: workBadge > 0 },
    { href: '/jue', match: (p) => p === '/jue' || p.startsWith('/jue/') || p === '/can' || p.startsWith('/can/') || p === '/du/timeline', label: '回看', icon: 'jue' },
    { href: '/gai', match: (p) => p === '/gai' || p.startsWith('/gai/') || p === '/du' || (p.startsWith('/du/') && p !== '/du/timeline'), label: '自己', icon: 'gai' },
  ]

  const statusMeta = connState.s === 'live'
    ? { dot: 'bg-success', label: '已加密连主' }
    : !paired
      ? { dot: 'bg-muted-foreground/50', label: '未配对' }
      : connState.s === 'waiting_hub' || connState.s === 'retry'
        ? { dot: 'bg-warning', label: '重连中…' }
        : { dot: 'bg-warning', label: '连接中…' }

  const selfActive = pathname === '/self' || pathname.startsWith('/self/')
  const hasUpdate = upd.state?.status === 'available'

  return (
    <View className="flex-1 flex-row bg-background">
      {/* Left sidebar */}
      <View className="w-[240px] bg-sidebar border-r border-border flex-col">
        {/* Draggable header area (clears macOS hiddenInset traffic lights cleanly) */}
        <View
          className="mac-drag px-4 pb-3 flex-row items-center gap-2.5"
          style={{ paddingTop: isMacWeb ? 44 : 18 }}
        >
          <BrandMark size={28} />
          <View className="flex-1">
            <Text className="text-foreground text-[14.5px] font-semibold tracking-tight">UnTread</Text>
            <Text className="text-muted-foreground text-[11px]">个人修己伙伴</Text>
          </View>
        </View>

        {/* ⌘K Command Palette Trigger (Web / Electron) */}
        {Platform.OS === 'web' ? (
          <View className="px-3 pb-3">
            <Pressable
              testID="open-cmd-palette"
              onPress={() => setPaletteOpen(true)}
              accessibilityRole="button"
              className="mac-no-drag flex-row items-center gap-2 px-2.5 py-1.5 rounded-lg bg-card border border-border hover:border-muted-foreground/40"
            >
              <View className="text-muted-foreground"><Icon name="search" size={13} /></View>
              <Text className="flex-1 text-muted-foreground text-[12px]">快速跳转或指令</Text>
              <View className="px-1.5 py-0.5 rounded-md bg-muted border border-border">
                <Text className="text-muted-foreground text-[10px] font-mono">⌘K</Text>
              </View>
            </Pressable>
          </View>
        ) : null}

        <ScrollView className="flex-1 px-2.5" contentContainerClassName="gap-0.5 pb-4">
          {nav.map((item) => (
            <NavRow key={String(item.href)} item={item} active={item.match(pathname)} onPress={() => router.push(item.href)} />
          ))}

          <View className="flex-row items-center justify-between px-3 pt-5 pb-1.5">
            <Text className="text-[11px] font-medium text-muted-foreground tracking-wide">进行中的线程</Text>
            <Pressable
              onPress={() => router.push('/threads')}
              accessibilityRole="button"
              className="mac-no-drag p-1 rounded-md hover:bg-muted"
            >
              <View className="text-muted-foreground"><Icon name="plus" size={13} /></View>
            </Pressable>
          </View>
          {recentThreads.length ? recentThreads.map((t) => {
            const href = `/thread/${t.data.id}` as Href
            const active = pathname === `/thread/${t.data.id}`
            return (
              <Pressable
                key={t.data.id}
                onPress={() => router.push(href)}
                className={`mac-no-drag flex-row items-center gap-2 px-3 py-1.5 rounded-lg ${active ? 'bg-card border border-border' : 'hover:bg-muted/70'}`}
              >
                <View className="text-muted-foreground"><Icon name="thread" size={13} /></View>
                <Text numberOfLines={1} className={`flex-1 text-[12.5px] ${active ? 'text-foreground font-medium' : 'text-muted-foreground'}`}>
                  {t.data.title || '未命名线程'}
                </Text>
              </Pressable>
            )
          }) : (
            <Pressable onPress={() => router.push('/threads')} className="mac-no-drag px-3 py-1.5 rounded-lg hover:bg-muted/60">
              <Text className="text-muted-foreground text-[12px]">管理全部线程…</Text>
            </Pressable>
          )}
        </ScrollView>

        {/* Sidebar footer: connection state + Settings/Lenses + version */}
        <View className="border-t border-border p-2.5 gap-1">
          <Pressable
            onPress={() => router.push('/self')}
            accessibilityRole="button"
            className={`mac-no-drag flex-row items-center gap-2.5 px-3 py-2 rounded-lg ${selfActive ? 'bg-card border border-border' : 'border border-transparent hover:bg-muted/70'}`}
          >
            <View className={selfActive ? 'text-primary' : 'text-muted-foreground'}>
              <Icon name="self" size={16} />
            </View>
            <View className="flex-1">
              <Text className={`text-[13px] ${selfActive ? 'text-foreground font-semibold' : 'text-foreground/90'}`}>设置、视角与插件</Text>
              <View className="flex-row items-center gap-1.5 mt-0.5">
                <View className={`w-1.5 h-1.5 rounded-full ${statusMeta.dot}`} />
                <Text className="text-muted-foreground text-[11px]">{statusMeta.label}</Text>
                {upd.state ? (
                  <Text className="text-muted-foreground text-[11px]">· v{upd.state.currentVersion}</Text>
                ) : null}
              </View>
            </View>
            {hasUpdate ? (
              <View className="px-1.5 py-0.5 rounded-md bg-warning/15">
                <Text className="text-warning text-[10px] font-semibold">新版</Text>
              </View>
            ) : null}
          </Pressable>
        </View>
      </View>

      {/* Main canvas */}
      <View className="flex-1 bg-background">{children}</View>

      <CommandPalette open={paletteOpen} onOpenChange={setPaletteOpen} />
    </View>
  )
}
