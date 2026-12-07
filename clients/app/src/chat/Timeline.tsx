// One lane's conversation (07 「store」「渲染」): editorial centered reading column (Claude Desktop ergonomics),
// borderless prose for assistant replies, warm bubbles for user messages, sleek collapsible tool pills,
// live approval cards, and a welcoming empty state with quick starters.
import { memo, useCallback, useEffect, useMemo, useRef, useState, type ReactElement, type ReactNode } from 'react'
import { LogBox, Pressable, Text, useWindowDimensions, View, type NativeScrollEvent, type NativeSyntheticEvent } from 'react-native'
import type { LegendListRef } from '@legendapp/list/react-native'
import { Link, useRouter } from 'expo-router'
import { ThreadItemsRes } from '../../../../protocol/api/read.ts'
import type { Item, Task } from '../../../../protocol/api/entities.ts'
import { normalizePlanSteps } from '../../../../protocol/plan.ts'
import { actions, conn, store, useConn, useHubPresence, writes } from '../conn/client.ts'
import { refOf } from '../conn/actions.ts'
import { friendlyToolName } from '../../../shared/src/chat/tool-names.ts'
import { toolFileRefs, type LocalFileRef } from '../../../shared/src/files/refs.ts'
import { LocalPicture } from '../files/LocalPicture.tsx'
import { FileOriginCtx, fileHref, paramsOfBlob, paramsOfRef, useFileOrigin, type FileOrigin } from '../files/open.ts'
import { htmlRefOf, openHtml, showsHtmlInApp } from '../html/open.ts'
import { FileHooksCtx, type FileHooks } from '../render/files.ts'
import { useList, useTimeline, useWrites } from '../store/hooks.ts'
import type { Live, Rec, TimelineRow } from '../store/store.ts'
import { Icon } from '../ui/Icon'
import { BrandMark } from '../ui/BrandMark'
import { isCompactWidth } from '../ui/layout.ts'
import { Btn, Refusal } from '../ui/kit.tsx'
import { useForeground } from '../ui/presence.tsx'
import { ApprovalCard } from './ApprovalCard.tsx'
import { CodeBlock } from '../render/CodeBlock.tsx'
import { Markdown } from '../render/Markdown.tsx'
import { parseMarkdown, StreamingMarkdown } from '../render/md.ts'

// LegendList warns when its first scroll to the end gives up on a short or still-growing list. Harmless here (it
// re-anchors on the next item), but in a dev build its toast sits over the tab bar and takes the taps meant for it.
if (__DEV__) LogBox.ignoreLogs(['LegendList bootstrap initial scroll aborted'])
import { ChatList } from './ChatList'
import { DiffBlob, shaOf } from '../task/DiffBlob.tsx'
import { DiffView } from '../task/DiffView'
import { splitDiff } from '../task/diff.ts'
import { taskLine } from '../task/status.ts'
import type { ChatRow } from './types.ts'
import { groupTimelineRows, liveKeyOfItem, summarizeWorkLog, worklogFileRefs, type TimelineSegment } from './worklog.ts'

type Row = ChatRow & TimelineSegment

const time = (ts: number) => new Date(ts).toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' })
const json = (v: unknown) => { try { return JSON.stringify(v, null, 2) ?? '' } catch { return String(v) } }
const textOf = (body: unknown): string => (body && typeof body === 'object' && typeof (body as { text?: unknown }).text === 'string' ? (body as { text: string }).text : '')

const Md = memo(function Md({ text }: { text: string }) {
  const tree = useMemo(() => parseMarkdown(text), [text])
  return <Markdown tree={tree} />
})

const INPUT_STATUS: Record<string, string> = { failed: '出错了', dropped: '撤回了', interrupted: '被打断了' }

function Column({ children }: { children: ReactElement | (ReactElement | null)[] }) {
  return <View className="w-full max-w-[780px] self-center px-4">{children}</View>
}

function InputRow({ rec, busyLane }: { rec: Rec<'input'>; busyLane: boolean }) {
  const d = rec.data
  const target = refOf('input', d.id)
  const { op, refusal, busy } = useWrites(writes, (w) => ({ op: rec.pending ? w.op(rec.pending) : undefined, refusal: w.refusal(target), busy: w.busy(target) }))
  const queued = !rec.pending && d.status === 'received' && busyLane
  const away = useHubPresence().offline
  // written while the hub was away or the line was down: the write layer resends it once live (same client_op_id)
  const state = rec.pending ? (op?.state === 'queued' ? (away ? '主不在线，上线后补发' : '等连上后补发') : '发送中') : queued ? '排队中' : INPUT_STATUS[d.status] ?? ''
  return (
    <Column>
      <View
        testID="input-row"
        className={`my-2 rounded-xl px-4 py-3 ${
          d.owner
            ? 'bg-user-bubble border border-primary/20 self-end max-w-[82%] rounded-br-md'
            : 'bg-card border border-border self-start max-w-[85%] rounded-bl-md'
        } ${rec.pending ? 'opacity-70' : ''}`}
      >
        {!d.owner && d.sender_name ? <Text className="text-muted-foreground text-xs font-medium mb-1">{d.sender_name}</Text> : null}
        <Text testID="input-text" selectable className={`text-[14.5px] ${d.owner ? 'text-user-bubble-foreground' : 'text-foreground'}`} style={{ lineHeight: 23 }}>
          {d.text ?? `（${d.kind}）`}
        </Text>
        <View className="flex-row items-center gap-2 mt-1.5">
          <Text className={`text-[11px] ${d.owner ? 'text-user-bubble-foreground/75' : 'text-muted-foreground'}`}>
            {time(d.ts)}{state ? ` · ${state}` : ''}
          </Text>
          {queued && d.owner ? (
            <Pressable
              testID="input-withdraw"
              disabled={Boolean(busy)}
              accessibilityRole="button"
              hitSlop={12}
              onPress={() => void actions.withdrawInput(d.id)}
              className={`px-1.5 py-0.5 rounded-md ${busy ? 'opacity-45' : 'hover:opacity-80'}`}
            >
              <Text className="text-user-bubble-foreground/90 text-[11px] underline">
                {busy ? '撤回中…' : '撤回'}
              </Text>
            </Pressable>
          ) : null}
        </View>
        <Refusal op={refusal} onDismiss={(id) => writes.dismiss(id)} />
      </View>
    </Column>
  )
}

function HtmlOpen({ body }: { body: unknown }) {
  const h = htmlRefOf(body)
  const origin = useFileOrigin()
  const router = useRouter()
  const [msg, setMsg] = useState('')
  if (!h) return null
  return (
    <View className="mt-2 rounded-xl border border-border bg-secondary px-3 py-2 flex-row items-center gap-2">
      <Text className="text-muted-foreground text-xs flex-1" numberOfLines={1}>{h.name} · {Math.ceil(h.size / 1024)} KB</Text>
      {showsHtmlInApp() ? <Btn small variant="primary" label="查看" onPress={() => router.push(fileHref(paramsOfBlob(h, origin)) as never)} testID="html-view-open" /> : null}
      <Btn small label="用浏览器打开" onPress={() => { setMsg('…'); void openHtml(h, origin?.personal ?? true).then((r) => setMsg(r.ok ? '' : r.error), () => setMsg('没拉到，连上后再试')) }} testID="html-open" />
      {msg ? <Text className="text-muted-foreground text-xs">{msg}</Text> : null}
    </View>
  )
}

/** the files a tool call names (Write's file_path, a screenshot's path…): one tap opens each in the viewer */
function ToolFiles({ refs }: { refs: readonly LocalFileRef[] }) {
  const origin = useFileOrigin()
  const router = useRouter()
  if (!refs.length) return null
  const open = (r: LocalFileRef) => router.push(fileHref(paramsOfRef(r, origin)) as never)
  return (
    <View className="mt-1.5 flex-row flex-wrap gap-1.5">
      {refs.map((r) => (
        <Pressable key={r.path} testID="tool-file-open" accessibilityRole="button" hitSlop={6} onPress={() => open(r)}
          className="px-2 py-1 rounded-md border border-border bg-card hover:bg-muted max-w-full">
          <Text className="text-foreground text-xs" numberOfLines={1}>查看 {r.name}</Text>
        </Pressable>
      ))}
    </View>
  )
}

function ToolRow({ d, live, defaultOpen = false, nested = false }: { d: Item; live?: Live; defaultOpen?: boolean; nested?: boolean }) {
  const [open, setOpen] = useState(defaultOpen)
  const key = liveKeyOfItem(d)
  useEffect(() => {
    if (!open || d.status !== 'running') return
    void conn.expand(key)
    return () => { void conn.collapse(key) }
  }, [open, d.status, key])
  const body = d.body as { args?: unknown; result?: unknown; preview?: string; diff?: unknown } | null
  const fileRefs = useMemo(() => (d.status !== 'running' ? toolFileRefs(body?.args) : []), [d.status, body?.args])
  const diff = useMemo(() => (open && typeof body?.diff === 'string' ? splitDiff(body.diff) : null), [open, body?.diff])
  const running = d.status === 'running'
  const failed = d.status === 'error'
  const card = (
    <View testID="tool-row" className={nested ? 'rounded-lg border border-border/70 bg-card/70 px-2.5 py-1.5' : 'my-1 rounded-xl border border-border bg-secondary/70 px-3 py-2'}>
      <Pressable onPress={() => setOpen((v) => !v)} accessibilityRole="button" accessibilityState={{ expanded: open }} hitSlop={8} className="flex-row items-center gap-2">
        <View className={`w-1.5 h-1.5 rounded-full ${running ? 'bg-accent' : failed ? 'bg-destructive' : 'bg-success'}`} />
        <Text className="text-muted-foreground text-xs font-medium flex-1">
          {open ? '▾' : '▸'} 工具 · {(d.name ? friendlyToolName(d.name) : '') || '执行'}{running ? '（运行中…）' : failed ? '（出错）' : ''}{d.truncated ? ' · 已截断' : ''}
        </Text>
      </Pressable>
      <ToolFiles refs={fileRefs} />
      {open ? (
        <View className="mt-2 gap-1.5">
          {body?.preview !== undefined ? <CodeBlock text={body.preview} lang="" open={false} /> : null}
          {body?.args !== undefined ? <CodeBlock text={json(body.args)} lang="json" open={false} /> : null}
          {live?.text ? <CodeBlock text={live.text} lang="" open /> : body?.result !== undefined ? <CodeBlock text={typeof body.result === 'string' ? body.result : json(body.result)} lang="" open={false} /> : null}
          {diff ? <DiffView diff={diff} testID="tool-diff" /> : null}
          <HtmlOpen body={d.body} />
          {d.blob ? <Text className="text-muted-foreground text-xs">全文 {Math.ceil(d.blob.size / 1024)} KB 存于主实例</Text> : null}
        </View>
      ) : null}
    </View>
  )
  return nested ? card : <Column>{card}</Column>
}

/** Collapsible WorkLog row (DESIGN §触6.1): folds consecutive tool steps into one quiet summary line. */
function WorkLogRow({ items, toolLive }: { items: readonly Item[]; toolLive: ReadonlyMap<string, Live> }) {
  const [open, setOpen] = useState(false)
  const summary = useMemo(() => summarizeWorkLog(items), [items])
  const collapsedFiles = useMemo(() => (open ? [] : worklogFileRefs(items)), [open, items])
  const dotCls = summary.running ? 'bg-accent' : summary.failed > 0 ? 'bg-destructive' : 'bg-success'
  return (
    <Column>
      <View testID="worklog-group" className="my-1 rounded-xl border border-border bg-secondary/70 px-3 py-2">
        <Pressable
          testID="worklog-toggle"
          accessibilityRole="button"
          accessibilityState={{ expanded: open }}
          hitSlop={8}
          onPress={() => setOpen((v) => !v)}
          className="flex-row items-center gap-2"
        >
          <View className={`w-1.5 h-1.5 rounded-full ${dotCls}`} />
          <Text className={`text-xs font-medium flex-1 ${summary.failed > 0 && !summary.running ? 'text-destructive' : 'text-muted-foreground'}`}>
            {open ? '▾' : '▸'} {summary.label}
          </Text>
        </Pressable>
        {!open ? <ToolFiles refs={collapsedFiles} /> : null}
        {open ? (
          <View testID="worklog-steps" className="mt-2 pl-2.5 border-l border-border gap-1.5">
            {items.map((it) => (
              <ToolRow
                key={it.id}
                d={it}
                live={toolLive.get(liveKeyOfItem(it))}
                defaultOpen={items.length === 1}
                nested
              />
            ))}
          </View>
        ) : null}
      </View>
    </Column>
  )
}

function AssistantMessage({ compact, ts, children }: { compact: boolean; ts?: number; children: ReactNode }) {
  if (compact) {
    return (
      <Column>
        <View testID="assistant-row" className="my-2.5 gap-1.5">
          <View testID="assistant-header-compact" className="flex-row items-center gap-1.5">
            <BrandMark size={18} />
            <Text className="text-muted-foreground text-[11.5px] font-medium">UnTread</Text>
            {ts ? <Text className="text-muted-foreground/75 text-[11px]">· {time(ts)}</Text> : null}
          </View>
          <View className="w-full min-w-0">{children}</View>
        </View>
      </Column>
    )
  }
  return (
    <Column>
      <View testID="assistant-row" className="my-2.5 flex-row items-start gap-3">
        <View className="mt-0.5 shrink-0">
          <BrandMark size={24} />
        </View>
        <View className="flex-1 min-w-0">{children}</View>
      </View>
    </Column>
  )
}

function ItemRow({ d, compact }: { d: Item; compact: boolean }) {
  if (d.kind === 'tool') return <ToolRow d={d} />
  if (d.kind === 'plan') {
    const raw = d.body && typeof d.body === 'object' ? (d.body as Record<string, unknown>).steps : d.body
    const steps = normalizePlanSteps(raw)
    if (steps.length === 0) return null
    const active = steps.findIndex((s) => s.status === 'in_progress')
    const done = steps.filter((s) => s.status === 'done').length
    const text =
      active >= 0
        ? `步骤 ${active + 1}/${steps.length} · ${steps[active]!.title}`
        : `步骤 ${done}/${steps.length}${done === steps.length ? ' · 已完成' : ''}`
    return (
      <Column>
        <View className="my-1 px-3 py-1.5 rounded-lg bg-secondary/50 self-start">
          <Text className="text-muted-foreground text-xs">{text}</Text>
        </View>
      </Column>
    )
  }
  if (d.kind === 'notice' && d.name === 'diff') return <DiffNotice body={d.body} />
  if (d.kind === 'notice') {
    return (
      <Column>
        <View className="my-1.5 px-3 py-1.5 rounded-lg bg-secondary/60 self-start">
          <Text className="text-muted-foreground text-xs">{textOf(d.body)}</Text>
          <HtmlOpen body={d.body} />
        </View>
      </Column>
    )
  }
  return (
    <AssistantMessage compact={compact} ts={d.ts}>
      <Md text={textOf(d.body) || ((d.body as { preview?: string } | null)?.preview ?? '')} />
      {d.truncated ? <Text className="text-muted-foreground text-xs mt-1">（内容较长，已截断）</Text> : null}
      <HtmlOpen body={d.body} />
    </AssistantMessage>
  )
}

/** a `diff` step (the node's diff of one edit, put in a blob by the hub): pulled only when I open it */
function DiffNotice({ body }: { body: unknown }) {
  const b = (body && typeof body === 'object' ? body : {}) as { diff_ref?: unknown; stat?: unknown }
  const sha = shaOf(b.diff_ref)
  if (!sha) return <Column><Text className="my-1 text-muted-foreground text-xs">（改动，没有内容）</Text></Column>
  return <Column><View className="my-1"><DiffBlob sha={sha} stat={b.stat as never} label="改动" /></View></Column>
}

/** a task in the lane that started it: where it stands, and a way into its own thread */
function TaskCard({ t }: { t: Task }) {
  const line = taskLine(t)
  return (
    <Column>
      <Link href={{ pathname: '/task/[id]', params: { id: t.id } }} asChild>
        <Pressable testID="task-card" accessibilityRole="link" className="my-1.5 rounded-2xl p-4 border border-border bg-card hover:bg-muted/40 gap-1">
          <View className="flex-row items-center gap-2">
            <Icon name="tasks" size={14} className={`${line.tone === 'you' ? 'text-warning' : 'text-muted-foreground'} shrink-0`} />
            <Text className={`text-xs font-medium flex-1 ${line.tone === 'you' ? 'text-warning' : 'text-muted-foreground'}`}>
              任务 · {line.label}{t.agent ? ` · ${t.agent}` : ''}
            </Text>
            <Icon name="chevron" size={14} className="text-muted-foreground shrink-0" />
          </View>
          <Text selectable className="text-foreground text-[14px] leading-6" numberOfLines={4}>{t.goal}</Text>
          {line.detail ? <Text className="text-muted-foreground text-xs" numberOfLines={2}>{line.detail}</Text> : null}
        </Pressable>
      </Link>
    </Column>
  )
}

function LiveRow({ l, compact }: { l: Live; compact: boolean }) {
  const sm = useRef(new StreamingMarkdown()).current
  const tree = useMemo(() => sm.update(l.text), [l.text, sm])
  if (l.tool !== undefined) {
    return (
      <Column>
        <View className="my-1 rounded-xl border border-border bg-secondary/70 px-3 py-2 flex-row items-center gap-2">
          <View className="w-1.5 h-1.5 rounded-full bg-accent" />
          <Text className="text-muted-foreground text-xs">正在执行 {friendlyToolName(l.tool) || '工具'}…</Text>
        </View>
      </Column>
    )
  }
  return (
    <AssistantMessage compact={compact}>
      <Markdown tree={tree} />
      {l.stale ? <Text className="text-muted-foreground text-xs mt-1">（正在续接…）</Text> : <Text className="text-accent text-xs mt-0.5">▍</Text>}
    </AssistantMessage>
  )
}

function renderRow(item: Row, busyLane: boolean, toolLive: ReadonlyMap<string, Live>, compact: boolean): ReactElement {
  if (item.kind === 'live') return <LiveRow l={item.live} compact={compact} />
  if (item.kind === 'worklog') return <WorkLogRow items={item.items} toolLive={toolLive} />
  const { row } = item
  switch (row.entity) {
    case 'input': return <InputRow rec={row.rec as Rec<'input'>} busyLane={busyLane} />
    case 'item': return <ItemRow d={row.rec.data as Item} compact={compact} />
    case 'approval': return <Column><ApprovalCard rec={row.rec as Rec<'approval'>} /></Column>
    case 'task': return <TaskCard t={row.rec.data as Task} />
  }
}

export function Timeline({ lane, threadId }: { lane: string; threadId: string | undefined }) {
  const { width } = useWindowDimensions()
  const compact = isCompactWidth(width)
  const { rows, live } = useTimeline(store, lane)
  const runs = useList(store, 'run')
  const busyLane = useMemo(() => runs.some((r) => r.data.lane === lane && r.data.status === 'running'), [runs, lane])
  const liveConn = useConn().s === 'live'
  const fg = useForeground()
  const newest = useMemo(() => rows.reduce((m, r) => (r.rec.pending ? m : Math.max(m, r.ts)), 0), [rows])
  useEffect(() => {
    if (threadId && !threadId.startsWith('op:') && newest > 0 && fg && liveConn) void actions.markRead('thread', threadId, newest)
  }, [threadId, newest, fg, liveConn])
  const { segments: data, toolLive } = useMemo(() => groupTimelineRows(rows, live), [rows, live])
  const render = useCallback(({ item }: { item: Row }) => renderRow(item, busyLane, toolLive, compact), [busyLane, toolLive, compact])
  // where a file opened from here came from: 批注 go back to this lane; anything not known to be work stays off the disk
  const domain = store.threadByLane(lane)?.data.domain
  const origin = useMemo<FileOrigin>(() => ({ lane, personal: domain !== 'work' }), [lane, domain])
  const router = useRouter()
  const hooks = useMemo<FileHooks>(() => ({
    open: (r) => router.push(fileHref(paramsOfRef(r, origin)) as never),
    Picture: LocalPicture,
  }), [router, origin])
  const listRef = useRef<LegendListRef>(null)
  const atBottom = useRef(true)
  const [unseen, setUnseen] = useState(false)
  const seen = useRef(data.length)
  useEffect(() => {
    if (data.length > seen.current && !atBottom.current) setUnseen(true)
    seen.current = data.length
  }, [data.length])

  const onScroll = useCallback((e: NativeSyntheticEvent<NativeScrollEvent>) => {
    const { contentOffset, contentSize, layoutMeasurement } = e.nativeEvent
    atBottom.current = contentSize.height - contentOffset.y - layoutMeasurement.height < layoutMeasurement.height
    if (atBottom.current) setUnseen(false)
  }, [])

  const [paging, setPaging] = useState(false)
  const pagingRef = useRef(false)
  const [pagingErr, setPagingErr] = useState<string | null>(null)
  const pagingThread = useRef(threadId)
  useEffect(() => {
    pagingThread.current = threadId
    pagingRef.current = false
    setPaging(false)
    setPagingErr(null)
  }, [threadId])

  const before = threadId ? store.nextBefore(threadId) : null
  const older = async () => {
    if (!threadId || !before || pagingRef.current) return
    const targetThread = threadId
    pagingRef.current = true
    setPaging(true)
    setPagingErr(null)
    try {
      const r = await conn.request('GET', `/api/v1/threads/${encodeURIComponent(targetThread)}/items`, { query: { before, limit: '50' } })
      if (r.status !== 200) throw new Error(String(r.status))
      store.page(targetThread, ThreadItemsRes.parse(r.body))
    } catch {
      if (pagingThread.current === targetThread) setPagingErr('没拉到，点此重试')
    } finally {
      if (pagingThread.current === targetThread) {
        pagingRef.current = false
        setPaging(false)
      }
    }
  }
  const header = before ? (
    <Pressable
      testID="timeline-load-older"
      disabled={paging}
      accessibilityRole="button"
      hitSlop={8}
      onPress={() => void older()}
      className={`self-center my-3 px-3.5 py-1.5 rounded-full border bg-card ${pagingErr ? 'border-destructive/50' : 'border-border'} ${paging ? 'opacity-60' : 'hover:bg-muted'}`}
    >
      <Text className={`text-xs font-medium ${pagingErr ? 'text-destructive' : 'text-muted-foreground'}`}>
        {paging ? '正在加载更早的消息…' : pagingErr ?? '加载更早的消息'}
      </Text>
    </Pressable>
  ) : <View className="h-3" />

  if (!data.length) {
    return (
      <View className="flex-1 items-center justify-center px-6">
        <View className="w-full max-w-[440px] items-center gap-3">
          <View className="w-11 h-11 rounded-2xl bg-accent/15 items-center justify-center">
            <Icon name="sparkle" size={20} className="text-accent" />
          </View>
          <Text className="text-foreground text-[17px] font-semibold tracking-tight">随时可以开始</Text>
          <Text className="text-muted-foreground text-[13px] text-center leading-5">
            {lane === 'console:main'
              ? '在下方输入框直接和你的主实例对话；需要调整连接、模型或偏好时，可打开「设置」。'
              : '还没有内容，在下方说点什么开始这个线程。'}
          </Text>
        </View>
      </View>
    )
  }

  return (
    <FileOriginCtx.Provider value={origin}>
    <FileHooksCtx.Provider value={hooks}>
    <View className="flex-1">
      <ChatList ref={listRef} data={data} renderItem={render as never} onScroll={onScroll} ListHeaderComponent={header} />
      {unseen ? (
        <Pressable
          onPress={() => { setUnseen(false); void listRef.current?.scrollToEnd({ animated: true }) }}
          className="absolute bottom-4 self-center px-3.5 py-1.5 rounded-full bg-primary"
        >
          <Text className="text-primary-foreground text-xs font-medium">↓ 有新消息</Text>
        </Pressable>
      ) : null}
    </View>
    </FileHooksCtx.Provider>
    </FileOriginCtx.Provider>
  )
}
