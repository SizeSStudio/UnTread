// 办事 (UnTread 4-Tab IA): unified workbench — 等你点头 (inline approvals & delivery recovery), 在办的事 (reuses MatterLine),
// 任务与节点 (active tasks with fixed taskLine filter), pull-to-refresh, and compact secondary links preserving all testIDs.
import { useCallback, useMemo, useState } from 'react'
import { Link } from 'expo-router'
import { Pressable, Text, View } from 'react-native'
import { MattersRes, TidyRes } from '../../../../protocol/api/ledgers.ts'
import { ApprovalsRes } from '../../../../protocol/api/read.ts'
import { TasksRes } from '../../../../protocol/api/tasks.ts'
import { conn, store, useBooted, useConn, usePairing } from '../../src/conn/client.ts'
import { ApprovalCard } from '../../src/chat/ApprovalCard.tsx'
import { useList } from '../../src/store/hooks.ts'
import { isEnded, taskLine, taskRank } from '../../src/task/status.ts'
import { Icon } from '../../src/ui/Icon'
import { ActionLink, GetLine, Go, Muted, Page, Section, UnpairedNotice } from '../../src/ui/page.tsx'
import { dismissDelivery, useWaiting } from '../../src/useWaiting.ts'
import { waitingSummary } from '../../src/waiting.ts'
import { intoStore } from '../../src/w5/fetch.ts'
import { useGet } from '../../src/w5/useGet.ts'
import { MatterLine } from '../ban/matters.tsx'

export default function Ban() {
  const booted = useBooted()
  const paired = usePairing()
  const connState = useConn()
  const live = connState.s === 'live'
  const [refreshing, setRefreshing] = useState(false)
  const approvals = useList(store, 'approval')
  const tasks = useList(store, 'task')
  const nodes = useList(store, 'node')
  const tidy = useList(store, 'tidy', (r) => r.data.status === 'pending' || r.data.status === 'shown')
  const sugg = useList(store, 'suggestion', (r) => r.data.status === 'new')
  const timers = useList(store, 'timer', (r) => r.data.status === 'pending')

  const tidyGet = useGet(paired ? '/api/v1/tidy' : null, TidyRes, undefined, (d) => intoStore(store, 'tidy', d.items, d.seq))
  const m = useGet(paired ? '/api/v1/matters' : null, MattersRes, { status: 'open' }, (d) => intoStore(store, 'matter', d.matters, d.seq))
  const matters = useList(store, 'matter', (r) => r.data.status === 'open')

  const waiting = useWaiting(store)
  const approvalRecs = useMemo(() => new Map(approvals.map((r) => [r.data.id, r])), [approvals])
  const waitingCards = useMemo(
    () => waiting.items.filter((it): it is Extract<typeof it, { kind: 'delivery' | 'approval' }> => it.kind === 'delivery' || it.kind === 'approval'),
    [waiting.items],
  )
  const waitingSummaryLine = waitingSummary(waiting.byKind)

  const openMatters = useMemo(() => matters
    .map((r) => r.data)
    .filter((it) => it.parent_id === null)
    .sort((a, b) => (b.last_activity_at ?? 0) - (a.last_activity_at ?? 0)),
  [matters])

  const nodeName = (id: string | null) => (id ? nodes.find((n) => n.data.id === id)?.data.name ?? id : '')
  const activeTasks = useMemo(() => tasks
    .map((r) => r.data)
    .filter((t) => !isEnded(t))
    .sort((a, b) => taskRank(a, undefined) - taskRank(b, undefined) || b.ts - a.ts),
  [tasks])
  const youTasks = useMemo(() => activeTasks.filter((t) => taskLine(t, nodeName(t.node)).tone === 'you').length, [activeTasks, nodes])

  const onRefresh = useCallback(() => {
    if (!live) {
      if (connState.s === 'retry' || connState.s === 'waiting_hub') conn.retryNow()
      return
    }
    setRefreshing(true)
    tidyGet.reload()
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
  }, [live, connState.s, tidyGet.reload, m.reload])

  const restCount = waiting.count - Math.min(waitingCards.length, 3)

  return (
    <Page title="办事" subtitle="等你点头 · 在办的事 · 节点与任务" testID="ban" onRefresh={onRefresh} refreshing={refreshing}>
      {booted && !paired ? <UnpairedNotice hint="连上你的主实例后，对外发件审批、跨天事项和本机节点任务都会汇集在这里。" /> : null}

      {/* 1. Unified Waiting Queue */}
      <Section
        title={`等你点头${waiting.count ? ` · ${waiting.count}` : ''}`}
        right={<ActionLink href="/waiting" label="全部 / 已处理" testID="go-waiting" />}
      >
        {waiting.count ? (
          <View className="gap-1">
            {waitingSummaryLine ? <Muted>{waitingSummaryLine}</Muted> : null}
            {waitingCards.slice(0, 3).map((it) => {
              const rec = approvalRecs.get(it.approval.id) ?? { seq: 0, data: it.approval }
              return (
                <ApprovalCard
                  key={it.key}
                  rec={rec}
                  onDismissDelivery={it.kind === 'delivery' ? () => dismissDelivery(it.approval) : undefined}
                />
              )
            })}
            {restCount > 0 ? (
              <Muted>还有 {restCount} 项待处理，点右上「全部 / 已处理」查看。</Muted>
            ) : null}
          </View>
        ) : (
          <Muted>目前没有等你拍板的对外消息或节点权限请求。</Muted>
        )}
      </Section>

      {/* 2. Open Matters */}
      <Section
        title={`在办的事${openMatters.length ? ` · ${openMatters.length}` : ''}`}
        right={<ActionLink href="/ban/matters" label="全部事项" testID="go-matters" />}
      >
        {paired ? <GetLine g={m} has={openMatters.length > 0} empty="还没有开着的事，可在主对话里随时起一件" /> : null}
        <View className="gap-2">
          {openMatters.slice(0, 5).map((item) => <MatterLine key={item.id} m={item} />)}
        </View>
      </Section>

      {/* 3. Active Node Tasks */}
      <Section
        title={`节点与任务${youTasks ? ` · ${youTasks} 个要你` : ''}`}
        right={<ActionLink href="/tasks" label="全部任务" testID="go-tasks" />}
      >
        {activeTasks.length ? (
          <View className="gap-2">
            {activeTasks.slice(0, 3).map((t) => {
              const line = taskLine(t, nodeName(t.node))
              return (
                <Link key={t.id} href={{ pathname: '/task/[id]', params: { id: t.id } }} asChild>
                  <Pressable className="rounded-xl border border-border bg-secondary/40 px-3.5 py-3 gap-1 hover:bg-muted/70">
                    <View className="flex-row items-center gap-2">
                      <View className={line.tone === 'you' ? 'text-warning' : 'text-muted-foreground'}><Icon name="tasks" size={14} /></View>
                      <Text className={`text-xs font-medium flex-1 ${line.tone === 'you' ? 'text-warning' : 'text-muted-foreground'}`}>
                        {line.label}{t.agent ? ` · ${t.agent}` : ''}
                      </Text>
                      <View className="text-muted-foreground"><Icon name="chevron" size={14} /></View>
                    </View>
                    <Text numberOfLines={2} className="text-foreground text-[13.5px] leading-5">{t.goal}</Text>
                    {line.detail ? <Muted n={1}>{line.detail}</Muted> : null}
                  </Pressable>
                </Link>
              )
            })}
          </View>
        ) : (
          <Muted>暂无运行中的节点任务；重度看代码时可直接从任务页跳转本机 IDE 或 PR。</Muted>
        )}
      </Section>

      {/* 4. Secondary Entries (preserves all legacy testIDs) */}
      <Section title="更多收口">
        <View className="gap-2">
          <Go href="/threads" label="全部线程" hint="主线、支线与飞书影子" testID="go-threads" />
          <Go href="/ban/events" label="收件" hint="要回、要拍板的事件" testID="go-events" />
          <Go href="/ban/tidy" label="每日整理" hint={tidy.length ? `${tidy.length} 个待整理` : undefined} testID="go-tidy" />
          <Go href="/ban/topics" label="话头" hint="还没归到事的" testID="go-topics" />
          <Go href="/ban/suggestions" label="建议" hint={sugg.length ? `${sugg.length} 条新的` : undefined} testID="go-suggestions" />
          <Go href="/ban/timers" label="提醒" hint={timers.length ? `${timers.length} 个等着` : undefined} testID="go-timers" />
        </View>
      </Section>
    </Page>
  )
}
