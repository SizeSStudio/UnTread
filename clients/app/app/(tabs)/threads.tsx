// Threads, pinned on top, then newest first; open ones only.
import { useMemo, useState } from 'react'
import { Link, useRouter } from 'expo-router'
import { FlatList, Pressable, Text, TextInput, View } from 'react-native'
import { ThreadRes } from '../../../../protocol/api/write.ts'
import { actions, store, writes } from '../../src/conn/client.ts'
import { useList, useWrites } from '../../src/store/hooks.ts'
import { Icon } from '../../src/ui/Icon'
import { Btn, Refusal, Row } from '../../src/ui/kit.tsx'

const when = (ts: number | null) => (ts ? new Date(ts).toLocaleString('zh-CN', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' }) : '')

export default function Threads() {
  const router = useRouter()
  const all = useList(store, 'thread')
  const reads = useList(store, 'read')
  const [form, setForm] = useState<{ title: string; domain: 'work' | 'personal' } | null>(null)
  const refusal = useWrites(writes, (w) => w.refusal('threads'))
  const readUpto = useMemo(() => new Map(reads.map((r) => [r.data.ref, r.data.upto_ts ?? 0])), [reads])
  const threads = useMemo(() => all.filter((t) => t.data.status === 'open' && t.data.lane !== 'console:main')
    .sort((a, b) => Number(b.data.pinned) - Number(a.data.pinned) || (b.data.last_item_at ?? b.data.created_at) - (a.data.last_item_at ?? a.data.created_at)), [all])

  const create = async () => {
    if (!form) return
    const title = form.title.trim()
    setForm(null)
    const r = await actions.createThread({ ...(title ? { title } : {}), domain: form.domain })
    const t = r.ok ? ThreadRes.safeParse(r.body) : null
    if (t?.success) router.push({ pathname: '/thread/[id]', params: { id: t.data.thread.id } })
  }

  return (
    <View testID="threads" className="flex-1 bg-background">
      <View className="mac-drag flex-row items-center px-5 py-3 border-b border-border bg-background">
        <Text className="text-foreground text-[15px] font-semibold tracking-tight flex-1">线程</Text>
        <View className="mac-no-drag">
          {form ? null : <Btn small variant="primary" label="新线程" onPress={() => setForm({ title: '', domain: 'work' })} testID="thread-new" />}
        </View>
      </View>

      {form ? (
        <View className="px-5 py-4 border-b border-border bg-secondary/40">
          <View className="w-full max-w-[780px] self-center rounded-2xl border border-border bg-card p-4 gap-3">
            <TextInput
              testID="thread-new-title"
              value={form.title}
              onChangeText={(title) => setForm({ ...form, title })}
              maxLength={200}
              placeholder="线程标题（可以不写）"
              className="border border-border rounded-xl px-3.5 py-2 text-sm text-foreground bg-background"
            />
            <Row>
              <Btn small label="工作" variant={form.domain === 'work' ? 'primary' : 'outline'} onPress={() => setForm({ ...form, domain: 'work' })} />
              <Btn small label="私人" variant={form.domain === 'personal' ? 'primary' : 'outline'} onPress={() => setForm({ ...form, domain: 'personal' })} testID="thread-new-personal" />
              <Text className="text-muted-foreground text-xs flex-1">{form.domain === 'personal' ? '私人的不进飞书，只在我的设备上' : ''}</Text>
            </Row>
            <Row>
              <Btn small variant="primary" label="创建线程" onPress={() => void create()} testID="thread-new-create" />
              <Btn small label="取消" onPress={() => setForm(null)} />
            </Row>
          </View>
        </View>
      ) : null}

      <View className="px-5"><View className="w-full max-w-[780px] self-center"><Refusal op={refusal} onDismiss={(id) => writes.dismiss(id)} /></View></View>

      <FlatList
        data={threads}
        keyExtractor={(t) => t.data.id}
        contentContainerStyle={{ paddingVertical: 16, paddingHorizontal: 20 }}
        ListEmptyComponent={(
          <View className="items-center justify-center py-16 gap-2.5">
            <View className="w-10 h-10 rounded-2xl bg-secondary items-center justify-center">
              <Icon name="thread" size={18} className="text-muted-foreground" />
            </View>
            <Text className="text-foreground text-sm font-medium">还没有其他线程</Text>
            <Text className="text-muted-foreground text-xs">可以按话题新建独立线程，私人线程仅保存在你的设备与主实例之间。</Text>
          </View>
        )}
        renderItem={({ item: t }) => {
          const unread = (t.data.last_item_at ?? 0) > (readUpto.get(`thread:${t.data.id}`) ?? 0)
          const temp = t.data.id.startsWith('op:')
          const card = (
            <View className={`w-full max-w-[780px] self-center mb-2 rounded-2xl border border-border bg-card px-4 py-3.5 flex-row items-center gap-3 ${temp ? 'opacity-65' : 'hover:bg-muted/40'}`}>
              <View className={`w-2 h-2 rounded-full ${unread ? 'bg-accent' : 'bg-transparent'}`} />
              <View className="flex-1 gap-0.5">
                <Text className={`text-foreground text-sm ${unread ? 'font-semibold' : 'font-medium'}`} numberOfLines={1}>
                  {t.data.pinned ? '📌 ' : ''}{t.data.title ?? '（没有标题）'}
                </Text>
                <Text className="text-muted-foreground text-xs">
                  {t.data.domain === 'personal' ? '私人 · ' : ''}{t.data.kind} · {temp ? '创建中…' : when(t.data.last_item_at ?? t.data.created_at)}
                </Text>
              </View>
              {!temp ? <Icon name="chevron" size={15} className="text-muted-foreground shrink-0" /> : null}
            </View>
          )
          return temp ? card : (
            <Link href={{ pathname: '/thread/[id]', params: { id: t.data.id } }} asChild>
              <Pressable>{card}</Pressable>
            </Link>
          )
        }}
      />
    </View>
  )
}
