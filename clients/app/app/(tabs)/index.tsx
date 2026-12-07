// The main conversation (lane console:main): compact UnTread v1.1 header with quick pills (今天, 等你 N),
// welcoming onboarding surface when unpaired, centered editorial timeline, and floating island composer.
import { Link, useRouter } from 'expo-router'
import { Pressable, Text, useWindowDimensions, View } from 'react-native'
import { bridge } from '../../src/bridge.ts'
import { store, useBooted, useConn, useHubPresence, usePairing } from '../../src/conn/client.ts'
import { Composer } from '../../src/chat/Composer.tsx'
import { Timeline } from '../../src/chat/Timeline.tsx'
import { useList } from '../../src/store/hooks.ts'
import { useWaiting } from '../../src/useWaiting.ts'
import { BrandMark } from '../../src/ui/BrandMark'
import { DESKTOP_BREAKPOINT } from '../../src/ui/DesktopShell.tsx'
import { Icon } from '../../src/ui/Icon'
import { isCompactWidth } from '../../src/ui/layout.ts'
import { KeyboardRoom } from '../../src/ui/KeyboardRoom.tsx'
import { useViewing } from '../../src/ui/presence.tsx'

const MAIN = 'console:main'

function UnpairedWelcome() {
  const router = useRouter()
  const hasBootstrap = Boolean(bridge?.bootstrap)
  return (
    <View className="flex-1 items-center justify-center px-6 py-10">
      <View className="w-full max-w-[460px] rounded-2xl border border-border bg-card p-7 gap-5">
        <View className="flex-row items-center gap-3.5">
          <BrandMark size={42} />
          <View className="flex-1">
            <Text className="text-foreground text-[19px] font-semibold tracking-tight">欢迎使用 UnTread</Text>
            <Text className="text-muted-foreground text-xs mt-0.5">走出来 · 端到端加密的个人修己伙伴</Text>
          </View>
        </View>

        <Text className="text-muted-foreground text-[13px] leading-6">
          连上你自己的主实例（ut-hub）即可开始对话、处理审批、回看时间线与观察日常惯性。所有通信经 Noise 端到端加密，默认静默克制。
        </Text>

        <View className="gap-2.5">
          {hasBootstrap ? (
            <Pressable
              onPress={() => router.push('/setup')}
              accessibilityRole="button"
              className="flex-row items-center justify-center gap-2 rounded-xl bg-primary px-4 py-3 hover:opacity-90"
            >
              <Icon name="server" size={16} className="text-primary-foreground shrink-0" />
              <Text className="text-primary-foreground text-sm font-medium">图形化首装 / 连接 VPS（SSH）</Text>
            </Pressable>
          ) : null}
          <Pressable
            onPress={() => router.push('/pair')}
            accessibilityRole="button"
            className={`flex-row items-center justify-center gap-2 rounded-xl px-4 py-3 ${hasBootstrap ? 'border border-border bg-card hover:bg-muted' : 'bg-primary hover:opacity-90'}`}
          >
            <Icon name="key" size={16} className={`${hasBootstrap ? 'text-foreground' : 'text-primary-foreground'} shrink-0`} />
            <Text className={`${hasBootstrap ? 'text-foreground' : 'text-primary-foreground'} text-sm font-medium`}>用配对码连接</Text>
          </Pressable>
        </View>

        <View className="flex-row items-center gap-2 pt-2 border-t border-border">
          <Icon name="shield" size={14} className="text-muted-foreground shrink-0" />
          <Text className="text-muted-foreground text-[11px] flex-1">不收集密码、不读私钥，所有配置、视角插件与更新均可在窗口内完成。</Text>
        </View>
      </View>
    </View>
  )
}

export default function Chat() {
  const { width } = useWindowDimensions()
  const isDesktop = width >= DESKTOP_BREAKPOINT
  const isCompact = isCompactWidth(width)
  const booted = useBooted()
  const paired = usePairing()
  const connState = useConn()
  const threads = useList(store, 'thread')
  const waitingCount = useWaiting(store).count
  const main = threads.find((t) => t.data.lane === MAIN)
  useViewing(main ? `thread:${main.data.id}` : null)

  const hub = useHubPresence()
  const live = connState.s === 'live'
  const pill = live ? { dot: 'bg-success', text: '在线' } : hub.offline ? { dot: 'bg-destructive', text: '主不在线' }
    : connState.s === 'sync' ? { dot: 'bg-warning', text: '同步中' } : { dot: 'bg-warning', text: '连接中' }
  const headerHitSlop = isCompact ? { top: 6, bottom: 6, left: 2, right: 2 } : 6

  return (
    <View testID="first-screen" className="flex-1 bg-background">
      {/* Responsive header: stacks conn-pill under title on narrow phones so right actions never overlap */}
      <View className={`mac-drag flex-row items-center border-b border-border bg-background ${isCompact ? 'gap-2 px-3.5 py-2.5' : 'gap-2.5 px-5 py-3'}`}>
        <View className="flex-1 min-w-0 overflow-hidden flex-row items-center gap-2">
          {!isDesktop ? <BrandMark size={24} /> : null}
          {isCompact ? (
            <View className="flex-1 min-w-0">
              <Text numberOfLines={1} className="text-foreground text-[15px] font-semibold tracking-tight leading-5">主对话</Text>
              {paired ? (
                <View testID="conn-pill" className="flex-row items-center gap-1 mt-0.5 self-start">
                  <View className={`w-1.5 h-1.5 rounded-full shrink-0 ${pill.dot}`} />
                  <Text testID="conn-pill-text" numberOfLines={1} className="text-muted-foreground text-[11px] leading-tight">{pill.text}</Text>
                </View>
              ) : null}
            </View>
          ) : (
            <>
              <Text numberOfLines={1} className="text-foreground text-[15px] font-semibold tracking-tight shrink-0">主对话</Text>
              {paired ? (
                <View testID="conn-pill" className="flex-row items-center gap-1.5 px-2 py-0.5 rounded-md bg-secondary shrink-0">
                  <View className={`w-1.5 h-1.5 rounded-full shrink-0 ${pill.dot}`} />
                  <Text testID="conn-pill-text" numberOfLines={1} className="text-muted-foreground text-xs">{pill.text}</Text>
                </View>
              ) : null}
            </>
          )}
        </View>

        <View className={`mac-no-drag shrink-0 flex-row items-center ${isCompact ? 'gap-1.5' : 'gap-2'}`}>
          <Link href="/today" testID="today-link" asChild>
            <Pressable accessibilityRole="link" hitSlop={headerHitSlop} className={`flex-row items-center rounded-lg border border-border bg-card hover:bg-muted ${isCompact ? 'gap-1 px-2 py-1.5' : 'gap-1.5 px-2.5 py-1.5'}`}>
              <Icon name="sun" size={14} className="text-muted-foreground shrink-0" />
              <Text numberOfLines={1} className="text-foreground text-xs font-medium">今天</Text>
            </Pressable>
          </Link>

          {waitingCount > 0 ? (
            <Link href="/waiting" testID="waiting-link" asChild>
              <Pressable accessibilityRole="link" hitSlop={headerHitSlop} className={`flex-row items-center rounded-lg border border-warning bg-warning hover:opacity-90 ${isCompact ? 'gap-1 px-2 py-1.5' : 'gap-1.5 px-2.5 py-1.5'}`}>
                <Icon name="bell" size={14} className="text-warning-foreground shrink-0" />
                <Text numberOfLines={1} className="text-warning-foreground text-xs font-semibold">等你 {waitingCount}</Text>
              </Pressable>
            </Link>
          ) : paired ? (
            <Link href="/waiting" testID="waiting-link-quiet" asChild>
              <Pressable accessibilityRole="link" hitSlop={headerHitSlop} className={`flex-row items-center gap-1 rounded-lg border border-border bg-card hover:bg-muted ${isCompact ? 'px-2 py-1.5' : 'px-2.5 py-1.5'}`}>
                <Icon name="bell" size={13} className="text-muted-foreground shrink-0" />
                <Text numberOfLines={1} className="text-muted-foreground text-xs font-medium">等你</Text>
              </Pressable>
            </Link>
          ) : null}

          {!isDesktop ? (
            <Link href="/self" asChild>
              <Pressable accessibilityRole="link" hitSlop={headerHitSlop} className={`flex-row items-center gap-1 rounded-lg border border-border bg-card hover:bg-muted ${isCompact ? 'px-2 py-1.5' : 'px-2.5 py-1.5'}`}>
                <Icon name="self" size={14} className="text-muted-foreground shrink-0" />
                <Text numberOfLines={1} className="text-foreground text-xs font-medium">设置</Text>
              </Pressable>
            </Link>
          ) : null}
        </View>
      </View>

      {!booted && !paired && !main ? (
        <View testID="boot-loading" className="flex-1 items-center justify-center px-6">
          <Text className="text-muted-foreground text-xs">正在唤醒…</Text>
        </View>
      ) : !paired && !main ? (
        <UnpairedWelcome />
      ) : (
        <KeyboardRoom>
          <Timeline lane={MAIN} threadId={main?.data.id} />
          {main ? <Composer thread={main.data} /> : null}
        </KeyboardRoom>
      )}
    </View>
  )
}
