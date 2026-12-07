// The connection's state in one line above the content (07 「连接」): nothing when live; «主不在线» from the first 4404
// until live again (also while a retry is in flight, offline.ts), with when it was last live and that what I write
// now goes out once it's back; the retry countdown with "retry now"; a stop with "pair again" when the hub refused or
// removed this device.
import { useEffect, useState } from 'react'
import { Pressable, Text, View } from 'react-native'
import { usePathname, useRouter } from 'expo-router'
import { conn, unpair, useBooted, useConn, useHubPresence, usePairing } from '../conn/client.ts'
import { lastLiveText } from '../conn/offline.ts'
import { bridge } from '../bridge.ts'
import { CONN_BLIP_DEBOUNCE_MS, shouldDebounceConnBanner, shouldHideUnpairedBanner } from './connBannerLogic.ts'

export function ConnBanner() {
  const s = useConn()
  const booted = useBooted()
  const paired = usePairing()
  const hub = useHubPresence()
  const router = useRouter()
  const pathname = usePathname()
  const [, tick] = useState(0)
  const away = hub.offline && s.s !== 'live' && s.s !== 'auth_failed' && s.s !== 'pair_failed' && s.s !== 'upgrade'
  const debounceTransient = shouldDebounceConnBanner(s.s, away, hub.lastLive !== null)
  const [showTransient, setShowTransient] = useState(false)

  useEffect(() => {
    if (!debounceTransient) {
      setShowTransient(false)
      return
    }
    const t = setTimeout(() => setShowTransient(true), CONN_BLIP_DEBOUNCE_MS)
    return () => clearTimeout(t)
  }, [debounceTransient])

  useEffect(() => {
    if (s.s !== 'retry' && s.s !== 'waiting_hub') return
    const t = setInterval(() => tick((n) => n + 1), 1000)
    return () => clearInterval(t)
  }, [s.s])
  const wait = 'at' in s ? Math.max(0, Math.ceil((s.at - Date.now()) / 1000)) : 0

  if (debounceTransient && !showTransient) return null

  let text: string | null = null
  let action: { label: string; run: () => void } | null = null
  if (away) {
    const last = lastLiveText(hub.lastLive)
    text = `主不在线${last ? `，${last}` : ''}。现在写的会排着，上线后自动补发`
    action = s.s === 'waiting_hub' ? { label: `现在试（${wait}s）`, run: () => conn.retryNow() } : { label: '在试…', run: () => {} }
  } else switch (s.s) {
    case 'live': return null
    case 'idle': case 'stopped':
      if (!booted || paired || shouldHideUnpairedBanner(s.s, away, pathname)) return null
      text = '还没配对'; action = { label: '去配对', run: () => router.push('/pair') }; break
    case 'connecting': case 'handshake': case 'auth': text = '连接中…'; break
    case 'sync': text = '同步中…'; break
    case 'retry': text = `断了，${wait} 秒后重连`; action = { label: '现在重连', run: () => conn.retryNow() }; break
    case 'waiting_hub': text = `主不在线（${wait} 秒后再试）`; action = { label: '现在试', run: () => conn.retryNow() }; break
    case 'auth_failed':
      text = s.why === 'removed' ? '这台设备在主上被删了' : '主不认这台设备了'
      action = { label: '重新配对', run: () => void unpair().then(() => router.push('/pair')) }; break
    case 'pair_failed': text = `配对没成：${s.why}`; action = { label: '换个码', run: () => router.push('/pair') }; break
    case 'upgrade': return null // the root layout shows the full-screen notice
  }
  return (
    <View testID={away ? 'hub-offline' : 'conn-banner'} className="flex-row items-center gap-2.5 px-4 py-2 bg-secondary border-b border-border">
      <View className={`w-2 h-2 rounded-full ${away ? 'bg-destructive' : 'bg-warning'}`} />
      <Text testID="conn-banner-text" className="text-foreground text-[13px] flex-1">{text}</Text>
      {!paired && bridge?.bootstrap && (s.s === 'idle' || s.s === 'stopped') ? (
        <Pressable onPress={() => router.push('/setup')} className="px-2.5 py-1 rounded-lg bg-primary hover:opacity-90">
          <Text className="text-primary-foreground text-xs font-medium">首装 VPS</Text>
        </Pressable>
      ) : null}
      {action ? (
        <Pressable testID="conn-action" onPress={action.run} className="px-2.5 py-1 rounded-lg border border-border bg-card hover:bg-muted">
          <Text className="text-foreground text-xs font-medium">{action.label}</Text>
        </Pressable>
      ) : null}
    </View>
  )
}

export function UpgradeScreen({ min }: { min: number | null }) {
  return (
    <View testID="upgrade" className="flex-1 items-center justify-center p-6 gap-2 bg-background">
      <Text className="text-foreground text-lg font-semibold">要升级 App</Text>
      <Text className="text-muted-foreground text-center">主需要更新的协议{min !== null ? `（至少 ${min}）` : ''}。这一版不连了，装新版再开。</Text>
    </View>
  )
}
