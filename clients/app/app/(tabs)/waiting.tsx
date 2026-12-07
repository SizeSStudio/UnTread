// 等你 (DESIGN §触6.1): unified queue — delivery anomalies, pending approvals, waiting tasks, and waiting matters,
// plus in-flight approved sends shown quietly underneath and pull-to-refresh.
import { useCallback, useMemo, useState } from 'react'
import { Link, useRouter } from 'expo-router'
import { Pressable, RefreshControl, ScrollView, Text, View } from 'react-native'
import { MattersRes } from '../../../../protocol/api/ledgers.ts'
import { ApprovalsRes } from '../../../../protocol/api/read.ts'
import { TasksRes } from '../../../../protocol/api/tasks.ts'
import { conn, store, useConn, usePairing } from '../../src/conn/client.ts'
import { ApprovalCard } from '../../src/chat/ApprovalCard.tsx'
import { useList } from '../../src/store/hooks.ts'
import { taskLine } from '../../src/task/status.ts'
import { Icon } from '../../src/ui/Icon'
import { Chips, GetLine, Muted } from '../../src/ui/page.tsx'
import { dismissDelivery, useWaiting } from '../../src/useWaiting.ts'
import { waitingSummary } from '../../src/waiting.ts'
import { waitingBackLabel } from '../../src/waitingSync.ts'
import { intoStore } from '../../src/w5/fetch.ts'
import { useGet } from '../../src/w5/useGet.ts'
import { MatterLine } from '../ban/matters.tsx'

const DAY = 86_400_000

export default function Waiting() {
  const router = useRouter()
  const canGoBack = router.canGoBack()
  const [tab, setTab] = useState<'pending' | 'decided'>('pending')
  const [refreshing, setRefreshing] = useState(false)
  const paired = usePairing()
  const connState = useConn()
  const live = connState.s === 'live'
  const all = useList(store, 'approval')
  const nodes = useList(store, 'node')
  const waiting = useWaiting(store)

  const g = useGet(tab === 'decided' ? '/api/v1/approvals' : null, ApprovalsRes, { status: 'decided' }, (d) => intoStore(store, 'approval', d.approvals, d.seq))
  const m = useGet(paired ? '/api/v1/matters' : null, MattersRes, { status: 'open' }, (d) => intoStore(store, 'matter', d.matters, d.seq))

  const approvalRecs = useMemo(() => new Map(all.map((r) => [r.data.id, r])), [all])
  const decided = useMemo(() => {
    const since = Date.now() - 2 * DAY
    return all.filter((a) => a.data.status !== 'pending' && (a.data.decided_at ?? a.data.ts) >= since).sort((a, b) => (b.data.decided_at ?? b.data.ts) - (a.data.decided_at ?? a.data.ts))
  }, [all])

  const nodeName = (id: string | null) => (id ? nodes.find((n) => n.data.id === id)?.data.name ?? id : '')

  const onRefresh = useCallback(() => {
    if (!live) {
      if (connState.s === 'retry' || connState.s === 'waiting_hub') conn.retryNow()
      return
    }
    setRefreshing(true)
    if (tab === 'decided') g.reload()
    m.reload()
    void Promise.allSettled([
      conn.request('GET', '/api/v1/approvals', { query: { status: 'all' } }).then((r) => {
        const p = r.status === 200 ? ApprovalsRes.safeParse(r.body) : null
        if (p?.success) intoStore(store, 'approval', p.data.approvals, p.data.seq)
      }),
      conn.request('GET', '/api/v1/tasks', { query: { status: 'all' } }).then((r) => {
        const p = r.status === 200 ? TasksRes.safeParse(r.body) : null
        if (p?.success) intoStore(store, 'task', p.data.tasks, p.data.seq)
      }),
    ]).finally(() => setRefreshing(false))
  }, [live, connState.s, tab, g.reload, m.reload])

  const summary = waitingSummary(waiting.byKind)
  const hasPendingContent = waiting.items.length > 0 || waiting.inFlight.length > 0

  return (
    <View testID="waiting" className="flex-1 bg-background">
      <View className="mac-drag px-4 py-3 border-b border-border flex-row items-center gap-2 bg-background">
        <Pressable
          testID="waiting-back"
          accessibilityRole="button"
          hitSlop={10}
          onPress={() => { if (router.canGoBack()) router.back(); else router.push('/ban') }}
          className="mac-no-drag shrink-0 flex-row items-center gap-1 px-2 py-1 -ml-2 rounded-lg hover:bg-muted"
        >
          <Icon name="back" size={14} className="text-muted-foreground shrink-0" />
          <Text numberOfLines={1} className="text-muted-foreground text-xs font-medium">{waitingBackLabel(canGoBack)}</Text>
        </Pressable>
        <Text numberOfLines={1} className="text-foreground text-[15px] font-semibold tracking-tight flex-1 min-w-0">等你{waiting.count ? ` · ${waiting.count}` : ''}</Text>
        <View className="mac-no-drag shrink-0">
          <Chips testID="waiting-tab" value={tab} onChange={setTab} options={[{ v: 'pending', label: '等你定' }, { v: 'decided', label: '处理过的' }]} />
        </View>
      </View>
      <ScrollView
        contentContainerClassName="py-5 px-5"
        refreshControl={<RefreshControl refreshing={refreshing} onRefresh={onRefresh} />}
      >
        <View className="w-full max-w-[780px] self-center gap-2">
          {tab === 'decided' ? (
            <>
              <GetLine g={g} has={decided.length > 0} />
              {decided.length ? decided.map((a) => <ApprovalCard key={a.data.id} rec={a} />) : (
                <View className="items-center justify-center py-16 gap-2.5">
                  <View className="w-10 h-10 rounded-2xl bg-secondary items-center justify-center">
                    <Icon name="check" size={18} className="text-muted-foreground" />
                  </View>
                  <Text className="text-foreground text-sm font-medium">最近两天没有处理过的事项</Text>
                  <Text className="text-muted-foreground text-xs">需要你拍板的发送、计划与请求都会第一时间出现在这里。</Text>
                </View>
              )}
            </>
          ) : hasPendingContent ? (
            <>
              {summary ? <Text testID="waiting-summary" className="text-muted-foreground text-xs px-1">{summary}</Text> : null}
              {waiting.items.map((it) => {
                if (it.kind === 'delivery' || it.kind === 'approval') {
                  const rec = approvalRecs.get(it.approval.id) ?? { seq: 0, data: it.approval }
                  return (
                    <ApprovalCard
                      key={it.key}
                      rec={rec}
                      onDismissDelivery={it.kind === 'delivery' ? () => dismissDelivery(it.approval) : undefined}
                    />
                  )
                }
                if (it.kind === 'task') {
                  const line = taskLine(it.task, nodeName(it.task.node))
                  return (
                    <Link key={it.key} href={{ pathname: '/task/[id]', params: { id: it.task.id } }} asChild>
                      <Pressable testID="waiting-task-row" className="rounded-xl p-4 border border-warning/40 bg-card hover:bg-muted/40 gap-1.5">
                        <View className="flex-row items-center gap-2">
                          <Icon name="tasks" size={14} className="text-warning shrink-0" />
                          <Text className="text-warning text-xs font-medium flex-1">
                            任务等你 · {line.label}{it.task.agent ? ` · ${it.task.agent}` : ''}
                          </Text>
                          <Icon name="chevron" size={14} className="text-muted-foreground shrink-0" />
                        </View>
                        <Text className="text-foreground text-[14px] leading-6" numberOfLines={2}>{it.task.goal}</Text>
                        {line.detail ? <Muted n={2}>{line.detail}</Muted> : null}
                      </Pressable>
                    </Link>
                  )
                }
                return (
                  <View key={it.key} testID="waiting-matter-row">
                    <MatterLine m={it.matter} />
                  </View>
                )
              })}
              {waiting.inFlight.length ? (
                <View testID="waiting-in-flight" className="pt-3 gap-1">
                  <Text className="text-muted-foreground text-xs px-1">正在发出（不计入等你）</Text>
                  {waiting.inFlight.map((a) => {
                    const rec = approvalRecs.get(a.id) ?? { seq: 0, data: a }
                    return <ApprovalCard key={`flight:${a.id}`} rec={rec} />
                  })}
                </View>
              ) : null}
            </>
          ) : (
            <View className="items-center justify-center py-16 gap-2.5">
              <View className="w-10 h-10 rounded-2xl bg-secondary items-center justify-center">
                <Icon name="check" size={18} className="text-muted-foreground" />
              </View>
              <Text className="text-foreground text-sm font-medium">没有等你定的事项</Text>
              <Text className="text-muted-foreground text-xs">需要你拍板的发送、计划与请求都会第一时间出现在这里。</Text>
            </View>
          )}
        </View>
      </ScrollView>
    </View>
  )
}
