// 任务 (DESIGN §触6.1 办): what waits on me first, then what finished since I last looked, then what runs, then the rest.
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Link } from 'expo-router'
import { Pressable, RefreshControl, ScrollView, Text, View } from 'react-native'
import { TasksRes } from '../../../../protocol/api/tasks.ts'
import { conn, store, useConn } from '../../src/conn/client.ts'
import { refOf } from '../../src/conn/actions.ts'
import { useList } from '../../src/store/hooks.ts'
import { taskLine, taskRank } from '../../src/task/status.ts'
import { summarizeSteps } from '../../src/task/steps.ts'
import { Icon } from '../../src/ui/Icon'

const TONE: Record<string, string> = { you: 'text-warning', run: 'text-foreground', wait: 'text-muted-foreground', done: 'text-success', bad: 'text-destructive' }

export default function Tasks() {
  const all = useList(store, 'task')
  const reads = useList(store, 'read')
  const nodes = useList(store, 'node')
  const connState = useConn()
  const live = connState.s === 'live'
  const [refreshing, setRefreshing] = useState(false)

  const fetchTasks = useCallback(async () => {
    const r = await conn.request('GET', '/api/v1/tasks', { query: { status: 'all' } })
    const p = r.status === 200 ? TasksRes.safeParse(r.body) : null
    if (p?.success) for (const t of p.data.tasks) store.current('task', t, p.data.seq)
  }, [])

  useEffect(() => {
    if (!live) return
    void fetchTasks().catch(() => {})
  }, [live, fetchTasks])

  const onRefresh = useCallback(() => {
    if (!live) {
      if (connState.s === 'retry' || connState.s === 'waiting_hub') conn.retryNow()
      return
    }
    setRefreshing(true)
    void fetchTasks().catch(() => {}).finally(() => setRefreshing(false))
  }, [live, connState.s, fetchTasks])

  const rows = useMemo(() => {
    const seen = new Map(reads.map((r) => [r.data.ref, r.data.upto_ts ?? r.data.read_at]))
    return all.map((r) => ({ t: r.data, rank: taskRank(r.data, seen.get(refOf('task', r.data.id)) ?? undefined) }))
      .sort((a, b) => a.rank - b.rank || b.t.ts - a.t.ts)
  }, [all, reads])
  const name = (id: string | null) => (id ? nodes.find((n) => n.data.id === id)?.data.name ?? id : '')
  return (
    <View testID="tasks" className="flex-1 bg-background">
      <View className="mac-drag flex-row items-center px-5 py-3 border-b border-border bg-background">
        <Text className="text-foreground text-[15px] font-semibold tracking-tight flex-1">任务</Text>
        <Link href="/task/new" testID="task-new-link" asChild>
          <Pressable accessibilityRole="link" className="mac-no-drag flex-row items-center gap-1.5 px-3 py-1.5 rounded-lg bg-primary hover:opacity-90">
            <View className="text-primary-foreground"><Icon name="plus" size={14} /></View>
            <Text className="text-primary-foreground text-xs font-medium">派活</Text>
          </Pressable>
        </Link>
      </View>
      <ScrollView
        contentContainerClassName="py-5 px-5"
        refreshControl={<RefreshControl refreshing={refreshing} onRefresh={onRefresh} />}
      >
        <View className="w-full max-w-[780px] self-center gap-2.5">
          {rows.length ? rows.map(({ t }) => {
            const line = taskLine(t, name(t.node))
            const steps = summarizeSteps(t.steps)
            return (
              <Link key={t.id} href={{ pathname: '/task/[id]', params: { id: t.id } }} asChild>
                <Pressable testID="task-row" className="rounded-2xl p-4 border border-border bg-card hover:bg-muted/40 gap-1.5">
                  <View className="flex-row items-center gap-2">
                    <Text className={`text-xs font-medium flex-1 ${TONE[line.tone] ?? 'text-muted-foreground'}`}>
                      {line.label}{t.agent ? ` · ${t.agent}` : ''}{t.node ? ` · ${name(t.node)}` : ''}
                    </Text>
                    <View className="text-muted-foreground"><Icon name="chevron" size={14} /></View>
                  </View>
                  <Text className="text-foreground text-[14.5px] leading-6" numberOfLines={2}>{t.goal}</Text>
                  {line.detail ? <Text className="text-muted-foreground text-xs" numberOfLines={1}>{line.detail}</Text> : null}
                  {steps ? <Text testID="task-row-steps" className="text-muted-foreground text-xs" numberOfLines={1}>{steps.line}</Text> : null}
                </Pressable>
              </Link>
            )
          }) : (
            <View className="items-center justify-center py-16 gap-2.5">
              <View className="w-10 h-10 rounded-2xl bg-secondary items-center justify-center">
                <View className="text-muted-foreground"><Icon name="tasks" size={18} /></View>
              </View>
              <Text className="text-foreground text-sm font-medium">还没有任务</Text>
              <Text className="text-muted-foreground text-xs">点击右上角「派活」即可委派后台任务给节点执行。</Text>
            </View>
          )}
        </View>
      </ScrollView>
    </View>
  )
}
