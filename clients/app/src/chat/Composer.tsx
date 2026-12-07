// Floating-island composer (Claude Desktop ergonomics): centered max-w-[780px] rounded card,
// borderless multiline input, keyboard shortcut hint, and crisp icon send/stop action button.
import { useMemo, useState } from 'react'
import { Platform, Pressable, Text, TextInput, View } from 'react-native'
import type { Thread } from '../../../../protocol/api/entities.ts'
import { actions, store, writes } from '../conn/client.ts'
import { refOf } from '../conn/actions.ts'
import { keyInfo, shouldSend } from '../render/ime.ts'
import { useList, useWrites } from '../store/hooks.ts'
import { Icon } from '../ui/Icon'
import { Btn, Refusal, Row } from '../ui/kit.tsx'

export function Composer({ thread }: { thread: Thread }) {
  const [text, setText] = useState('')
  const runs = useList(store, 'run')
  const running = useMemo(() => runs.filter((r) => r.data.lane === thread.lane && r.data.status === 'running'), [runs, thread.lane])
  const lane = refOf('lane', thread.lane)
  const failed = useWrites(writes, (w) => w.forTarget(lane).filter((o) => o.state === 'failed' || o.state === 'conflict'))
  const stopBusy = useWrites(writes, (w) => running.map((r) => w.busy(refOf('run', r.data.id))).find(Boolean))
  const readOnly = thread.kind === 'feishu'
  const temp = thread.id.startsWith('op:')

  const send = () => {
    const t = text.trim()
    if (!t || readOnly || temp) return
    setText('')
    void actions.sendMessage(thread, t)
  }

  if (readOnly) {
    return (
      <View className="px-4 py-3 border-t border-border bg-background">
        <View className="w-full max-w-[780px] self-center">
          <Text className="text-muted-foreground text-xs">飞书那边的对话，这里只看；回复请在飞书里进行。</Text>
        </View>
      </View>
    )
  }

  const canSend = Boolean(text.trim()) && !temp

  return (
    <View className="px-4 pt-2 pb-4 bg-background">
      <View className="w-full max-w-[780px] self-center gap-2">
        {failed.map((o) => (
          <Refusal key={o.id} op={o} onDismiss={(id) => writes.dismiss(id)} extra={
            <Row>
              <Text selectable className="text-foreground text-xs flex-1" numberOfLines={3}>没发出去：{String((o.body as { text?: unknown }).text ?? '')}</Text>
              <Btn small label="再发" onPress={() => { writes.dismiss(o.id); void actions.sendMessage(thread, String((o.body as { text?: unknown }).text ?? '')) }} />
            </Row>
          } />
        ))}

        {running.length ? (
          <View className="flex-row items-center gap-2 px-3 py-1.5 rounded-xl bg-secondary border border-border">
            <View className="w-1.5 h-1.5 rounded-full bg-accent" />
            <Text className="text-muted-foreground text-xs flex-1">正在回复… 此时发送的新消息会自动排在当前轮次之后</Text>
            <Pressable
              testID="run-stop"
              disabled={Boolean(stopBusy)}
              accessibilityRole="button"
              onPress={() => { for (const r of running) void actions.stopRun(r.data.id) }}
              className={`flex-row items-center gap-1 px-2.5 py-1 rounded-lg border border-border bg-card hover:bg-muted ${stopBusy ? 'opacity-50' : ''}`}
            >
              <Icon name="stop" size={11} className="text-foreground shrink-0" />
              <Text className="text-foreground text-xs font-medium">停止</Text>
            </Pressable>
          </View>
        ) : null}

        <View className="rounded-xl border border-border bg-card px-4 pt-3 pb-2.5 gap-2">
          <TextInput
            testID="composer-input"
            value={text}
            onChangeText={setText}
            multiline
            maxLength={20_000}
            editable={!temp}
            placeholder={temp ? '线程正在建立…' : '给 UnTread 发消息…'}
            placeholderTextColorClassName="accent-muted-foreground"
            className="text-foreground text-[14.5px] max-h-44 min-h-[44px]"
            style={{ lineHeight: 22 }}
            onKeyPress={(e) => {
              const ne = e.nativeEvent as unknown as Parameters<typeof keyInfo>[0] & { preventDefault?: () => void }
              if (shouldSend(keyInfo(ne))) { (e as unknown as { preventDefault?: () => void }).preventDefault?.(); send() }
            }}
          />
          <View className="flex-row items-center justify-between pt-1">
            <Text className="text-muted-foreground text-[11px]">
              {Platform.OS === 'web' ? 'Enter 发送 · Shift+Enter 换行' : '端到端加密发送'}
            </Text>
            <Pressable
              testID="composer-send"
              disabled={!canSend}
              accessibilityRole="button"
              accessibilityLabel="发送"
              onPress={send}
              className={`w-8 h-8 rounded-lg items-center justify-center ${canSend ? 'bg-primary hover:opacity-90' : 'bg-muted opacity-50'}`}
            >
              <Icon name="send" size={15} strokeWidth={2.1} className={canSend ? 'text-primary-foreground' : 'text-muted-foreground'} />
            </Pressable>
          </View>
        </View>
      </View>
    </View>
  )
}
