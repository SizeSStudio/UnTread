// Pairing (06 「配对」): paste the link or the v1. code, open an untread://pair (or legacy sstudiobot://pair) link, or scan it (Android).
import { useEffect, useState } from 'react'
import { Pressable, ScrollView, Text, TextInput, View } from 'react-native'
import { useLocalSearchParams, useRouter } from 'expo-router'
import { defaultName, pair, useConn, usePairing } from '../src/conn/client.ts'
import { bridge } from '../src/bridge.ts'
import { device } from '../src/device/device'
import { clearIncomingLink, onIncomingLink, peekIncomingLink } from '../src/pair/incoming.ts'
import { afterPair } from '../src/push/itemLink.ts'
import { Scanner } from '../src/pair/Scanner'
import { Icon } from '../src/ui/Icon'

export default function Pair() {
  const router = useRouter()
  // S7-M3: opened from an item link on an unpaired device: once paired, back to that card instead of the main chat
  const { next } = useLocalSearchParams<{ next?: string }>()
  const s = useConn()
  const paired = usePairing()
  const [code, setCode] = useState(() => peekIncomingLink() ?? '')
  const [name, setName] = useState(defaultName)
  const [msg, setMsg] = useState('')
  const [busy, setBusy] = useState(false)
  useEffect(() => onIncomingLink(setCode), [])
  useEffect(() => { if (busy && s.s === 'live') router.replace(afterPair(next) as never) }, [busy, s.s, router, next])
  useEffect(() => { if (s.s === 'pair_failed') { setBusy(false); setMsg(`主没收这个码：${s.why}`) } }, [s])

  const accept = async (text = code) => {
    setMsg('')
    setBusy(true)
    clearIncomingLink()
    const r = await pair(text, name).catch((e: unknown) => ({ ok: false as const, error: String((e as Error)?.message ?? e) }))
    if (!r.ok) { setBusy(false); setMsg(r.error) }
    else setMsg('配对中…')
  }

  if (!device.canPair) {
    return (
      <View className="flex-1 bg-background items-center justify-center p-6">
        <View className="w-full max-w-[440px] rounded-2xl border border-border bg-card p-6">
          <Text className="text-foreground text-sm">浏览器里不能配对：请使用桌面 App 或安卓客户端。</Text>
        </View>
      </View>
    )
  }

  if (paired && !busy) {
    return (
      <View className="flex-1 bg-background items-center justify-center p-6">
        <View className="w-full max-w-[440px] rounded-2xl border border-border bg-card p-6 gap-3">
          <Text className="text-foreground text-base font-semibold">这台设备已配对</Text>
          <Text className="text-muted-foreground text-sm leading-6">如果要换一个主实例，先前往「它自己 → 设备」解除当前配对。</Text>
          <Pressable onPress={() => router.replace('/')} className="self-start px-4 py-2 rounded-xl bg-primary hover:opacity-90">
            <Text className="text-primary-foreground text-sm font-medium">回到对话</Text>
          </Pressable>
        </View>
      </View>
    )
  }

  return (
    <View testID="screen" className="flex-1 bg-background">
      <View className="mac-drag flex-row items-center gap-3 px-5 py-3 border-b border-border bg-background">
        <Text className="text-foreground text-[15px] font-semibold tracking-tight flex-1">配对设备</Text>
      </View>

      <ScrollView className="flex-1" contentContainerClassName="px-6 py-8">
        <View className="w-full max-w-[520px] self-center gap-5">
          {bridge?.bootstrap ? (
            <View className="p-5 rounded-2xl border border-border bg-card gap-3">
              <View className="flex-row items-center gap-2.5">
                <View className="w-8 h-8 rounded-xl bg-accent/15 items-center justify-center">
                  <View className="text-accent"><Icon name="server" size={16} /></View>
                </View>
                <View className="flex-1">
                  <Text className="text-foreground text-sm font-semibold">新 VPS 还没装好？</Text>
                  <Text className="text-muted-foreground text-xs">无需开终端，用本机 SSH 一键完成安装与配对</Text>
                </View>
              </View>
              <Pressable
                testID="pair-to-setup"
                onPress={() => router.push('/setup')}
                className="self-start flex-row items-center gap-1.5 px-4 py-2 rounded-xl bg-accent hover:opacity-90"
              >
                <Text className="text-accent-foreground text-sm font-medium">图形化首装 VPS（SSH）→</Text>
              </Pressable>
            </View>
          ) : null}

          <View className="p-5 rounded-2xl border border-border bg-card gap-3.5">
            <View className="flex-row items-center gap-2.5">
              <View className="w-8 h-8 rounded-xl bg-secondary items-center justify-center">
                <View className="text-foreground"><Icon name="key" size={16} /></View>
              </View>
              <View className="flex-1">
                <Text className="text-foreground text-sm font-semibold">粘贴一次性配对码</Text>
                <Text className="text-muted-foreground text-xs">在主实例跑 ut pair（或私聊发 /pair）获取，10 分钟内有效</Text>
              </View>
            </View>

            <View className="gap-1.5">
              <Text className="text-muted-foreground text-xs">配对码或链接</Text>
              <TextInput
                testID="pair-input"
                value={code}
                onChangeText={setCode}
                placeholder="粘贴 untread://pair#v1… 或 v1.…"
                placeholderTextColorClassName="accent-muted-foreground"
                autoCapitalize="none"
                autoCorrect={false}
                secureTextEntry={false}
                className="border border-border rounded-xl px-3.5 py-2.5 text-sm text-foreground bg-background"
              />
            </View>

            <View className="gap-1.5">
              <Text className="text-muted-foreground text-xs">设备名称</Text>
              <TextInput
                testID="pair-name"
                value={name}
                onChangeText={setName}
                maxLength={100}
                placeholder="这台设备叫什么"
                placeholderTextColorClassName="accent-muted-foreground"
                className="border border-border rounded-xl px-3.5 py-2.5 text-sm text-foreground bg-background"
              />
            </View>

            <View className="flex-row items-center gap-3 pt-1">
              <Pressable
                testID="pair-accept"
                accessibilityRole="button"
                disabled={busy || !code.trim()}
                onPress={() => void accept()}
                className={`px-5 py-2.5 rounded-xl bg-primary hover:opacity-90 ${busy || !code.trim() ? 'opacity-45' : ''}`}
              >
                <Text className="text-primary-foreground text-sm font-medium">{busy ? '配对中…' : '立即配对'}</Text>
              </Pressable>
              {msg ? <Text testID="pair-msg" className="text-foreground text-xs flex-1">{msg}</Text> : <Text testID="pair-msg" className="text-muted-foreground text-xs">{msg}</Text>}
            </View>

            <Scanner onCode={(t) => { setCode(t); void accept(t) }} />
          </View>
        </View>
      </ScrollView>
    </View>
  )
}
