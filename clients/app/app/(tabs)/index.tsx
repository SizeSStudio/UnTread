// The main conversation surface (PD-08 M3, Issue #309): compact UnTread header with isomorphic
// 「[≡] 项目 / 线程 ▾」 slide-over drawer switcher, quick pills (今天, 等你 N, 设置),
// welcoming onboarding surface when unpaired, multi-thread/background-agent canvas, and floating island composer.
import { useEffect, useMemo, useState } from 'react'
import { Link, useRouter } from 'expo-router'
import { Pressable, Text, useWindowDimensions, View } from 'react-native'
import type { Task, Thread } from '../../../../protocol/api/entities.ts'
import { TaskRes } from '../../../../protocol/api/tasks.ts'
import { bridge } from '../../src/bridge.ts'
import { taskLane } from '../../src/conn/actions.ts'
import { conn, store, useBooted, useConn, useHubPresence, usePairing } from '../../src/conn/client.ts'
import { Composer } from '../../src/chat/Composer.tsx'
import { Timeline } from '../../src/chat/Timeline.tsx'
import { useList } from '../../src/store/hooks.ts'
import { taskLine } from '../../src/task/status.ts'
import { summarizeSteps } from '../../src/task/steps.ts'
import { useWaiting } from '../../src/useWaiting.ts'
import { BrandMark } from '../../src/ui/BrandMark'
import { DESKTOP_BREAKPOINT } from '../../src/ui/DesktopShell.tsx'
import { Icon } from '../../src/ui/Icon'
import { isCompactWidth } from '../../src/ui/layout.ts'
import { KeyboardRoom } from '../../src/ui/KeyboardRoom.tsx'
import { useViewing } from '../../src/ui/presence.tsx'
import { ProjectDrawer } from '../../src/ui/ProjectDrawer.tsx'
import {
  formatAgentLabel,
  formatHeaderDisplay,
  MAIN_LANE,
  taskIdOfThread,
} from '../../src/ui/projectTree.ts'

const MAIN = MAIN_LANE

const TASK_DOT: Record<string, string> = {
  you: 'bg-warning',
  run: 'bg-success',
  wait: 'bg-muted-foreground/50',
  done: 'bg-muted-foreground/40',
  bad: 'bg-destructive',
}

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

/** Single-line context bar shown above the timeline when viewing a background agent (`kind=task`) thread. */
function ActiveTaskBar({ task, nodeName }: { task: Task; nodeName?: string }) {
  const line = taskLine(task, nodeName)
  const steps = summarizeSteps(task.steps)
  const execText = formatAgentLabel(task.agent)
  const summaryParts = [
    line.label,
    execText,
    steps ? steps.line : (nodeName ?? task.node ?? ''),
  ].filter(Boolean)

  return (
    <View
      testID="active-task-bar"
      className="flex-row items-center gap-2 border-b border-border bg-secondary/60 px-3.5 py-2"
    >
      <View className={`w-1.5 h-1.5 rounded-full shrink-0 ${TASK_DOT[line.tone] ?? 'bg-muted-foreground/40'}`} />
      <Text
        numberOfLines={1}
        className={`flex-1 min-w-0 text-xs ${line.tone === 'you' ? 'text-warning font-medium' : line.tone === 'bad' ? 'text-destructive font-medium' : 'text-muted-foreground'}`}
      >
        {summaryParts.join(' · ')}
      </Text>
      <Link href={{ pathname: '/task/[id]', params: { id: task.id } }} testID="active-task-detail-link" asChild>
        <Pressable accessibilityRole="link" hitSlop={8} className="flex-row items-center gap-0.5 px-2 py-0.5 rounded-md border border-border bg-card active:bg-muted shrink-0">
          <Text numberOfLines={1} className="text-foreground text-[11px] font-medium">任务详情</Text>
          <Icon name="chevron" size={11} className="text-muted-foreground shrink-0" />
        </Pressable>
      </Link>
    </View>
  )
}

export default function Chat() {
  const router = useRouter()
  const { width } = useWindowDimensions()
  const isDesktop = width >= DESKTOP_BREAKPOINT
  const isCompact = isCompactWidth(width)
  const booted = useBooted()
  const paired = usePairing()
  const connState = useConn()
  const threads = useList(store, 'thread')
  const projects = useList(store, 'project')
  const tasks = useList(store, 'task')
  const nodes = useList(store, 'node')
  const waitingCount = useWaiting(store).count

  const [drawerOpen, setDrawerOpen] = useState(false)
  const [activeThreadId, setActiveThreadId] = useState<string | null>(null)
  const [pendingTaskId, setPendingTaskId] = useState<string | null>(null)

  const main = useMemo(() => threads.find((t) => t.data.lane === MAIN)?.data ?? null, [threads])
  const tasksById = useMemo(() => new Map(tasks.map((r) => [r.data.id, r.data])), [tasks])
  const projectData = useMemo(() => projects.map((p) => p.data), [projects])

  // Once the Hub emits the thread row for a newly-started task, switch seamlessly from pendingTaskId to its thread.id.
  useEffect(() => {
    if (!pendingTaskId) return
    const targetLane = taskLane(pendingTaskId)
    const hit = threads.find((t) => t.data.lane === targetLane)
    if (hit) {
      setActiveThreadId(hit.data.id)
      setPendingTaskId(null)
    }
  }, [pendingTaskId, threads])

  const activeThread: Thread | null = useMemo(() => {
    if (activeThreadId) {
      const hit = threads.find((t) => t.data.id === activeThreadId)?.data
      if (hit) return hit
    }
    if (pendingTaskId) {
      const targetLane = taskLane(pendingTaskId)
      const hit = threads.find((t) => t.data.lane === targetLane)?.data
      if (hit) return hit
      return null
    }
    return main
  }, [activeThreadId, pendingTaskId, threads, main])

  const activeTaskId = useMemo(() => {
    if (activeThread) return taskIdOfThread(activeThread)
    return pendingTaskId
  }, [activeThread, pendingTaskId])

  const activeTask = activeTaskId ? (tasksById.get(activeTaskId) ?? null) : null
  const activeLane = activeThread?.lane ?? (pendingTaskId ? taskLane(pendingTaskId) : MAIN)

  // Hydrate ended tasks that weren't in bootstrap when the user selects their task thread from the drawer.
  const live = connState.s === 'live'
  useEffect(() => {
    if (!activeTaskId || activeTask || !live) return
    let gone = false
    void conn.request('GET', `/api/v1/tasks/${encodeURIComponent(activeTaskId)}`).then((r) => {
      const p = r.status === 200 ? TaskRes.safeParse(r.body) : null
      if (!gone && p?.success) store.current('task', p.data.task, p.data.seq)
    }, () => {})
    return () => { gone = true }
  }, [activeTaskId, activeTask, live])

  useViewing(activeTask ? `task:${activeTask.id}` : activeThread ? `thread:${activeThread.id}` : null)

  const header = useMemo(
    () => formatHeaderDisplay(activeThread, projectData, tasksById, activeTask),
    [activeThread, projectData, tasksById, activeTask],
  )

  const activeNodeName = useMemo(() => {
    if (!activeTask?.node) return undefined
    return nodes.find((n) => n.data.id === activeTask.node)?.data.name
  }, [activeTask?.node, nodes])

  // Fallback synthetic thread while a freshly-started task's thread row is still arriving over the event stream.
  const composerThread: Thread | null = useMemo(() => {
    if (activeThread) return activeThread
    if (!activeTask) return null
    return {
      id: `task-pending:${activeTask.id}`,
      lane: taskLane(activeTask.id),
      kind: 'task',
      domain: 'work',
      title: activeTask.goal,
      matter_id: activeTask.matter_id,
      task_id: activeTask.id,
      status: 'open',
      pinned: false,
      created_at: activeTask.ts,
      last_item_at: activeTask.last_output_at ?? activeTask.ts,
      project_id: activeTask.project_id ?? null,
    }
  }, [activeThread, activeTask])

  const hub = useHubPresence()
  const pill = live ? { dot: 'bg-success', text: '在线' } : hub.offline ? { dot: 'bg-destructive', text: '主不在线' }
    : connState.s === 'sync' ? { dot: 'bg-warning', text: '同步中' } : { dot: 'bg-warning', text: '连接中' }
  const headerHitSlop = isCompact ? { top: 6, bottom: 6, left: 2, right: 2 } : 6
  const canOpenDrawer = Boolean(paired || main || threads.length > 0)

  return (
    <View testID="first-screen" className="flex-1 bg-background">
      {/* Responsive header: clickable [≡] 项目 / 线程 ▾ switcher with conn-pill stacked below on narrow phones */}
      <View className={`mac-drag flex-row items-center border-b border-border bg-background ${isCompact ? 'gap-2 px-3.5 py-2.5' : 'gap-2.5 px-5 py-3'}`}>
        <View className="flex-1 min-w-0 overflow-hidden flex-row items-center gap-2">
          {!isDesktop && !isCompact ? <BrandMark size={24} /> : null}
          {isCompact ? (
            canOpenDrawer ? (
              <Pressable
                testID="project-drawer-trigger"
                accessibilityRole="button"
                accessibilityLabel={`切换项目或线程，当前：${header.combinedLabel}`}
                accessibilityState={{ expanded: drawerOpen }}
                hitSlop={{ top: 6, bottom: 6, left: 4, right: 4 }}
                onPress={() => setDrawerOpen(true)}
                className="mac-no-drag flex-1 min-w-0 rounded-lg px-1 py-0.5 -ml-1 active:bg-muted"
              >
                <View className="flex-row items-center gap-1 min-w-0">
                  <Icon name="thread" size={14} className="text-muted-foreground shrink-0" />
                  <Text
                    testID="project-drawer-trigger-label"
                    numberOfLines={1}
                    className="text-foreground text-[14.5px] font-semibold tracking-tight leading-5 shrink min-w-0"
                  >
                    {header.threadLabel}
                  </Text>
                  <Text className="text-muted-foreground text-[14px] leading-5 shrink-0">▾</Text>
                </View>
                {paired || !header.isMain ? (
                  <View className="flex-row items-center gap-1 mt-0.5 min-w-0">
                    {paired ? (
                      <View testID="conn-pill" className="flex-row items-center gap-1 shrink-0">
                        <View className={`w-1.5 h-1.5 rounded-full shrink-0 ${pill.dot}`} />
                        <Text testID="conn-pill-text" numberOfLines={1} className="text-muted-foreground text-[11px] leading-tight">{pill.text}</Text>
                      </View>
                    ) : null}
                    {!header.isMain && header.projectLabel ? (
                      <Text
                        testID="project-drawer-trigger-project"
                        numberOfLines={1}
                        className="text-muted-foreground text-[11px] leading-tight flex-1 min-w-0"
                      >
                        {paired ? '· ' : ''}{header.isPersonal ? '私人 · ' : ''}{header.projectLabel}
                      </Text>
                    ) : null}
                  </View>
                ) : null}
              </Pressable>
            ) : (
              <View className="flex-1 min-w-0 flex-row items-center gap-2">
                <BrandMark size={24} />
                <Text numberOfLines={1} className="text-foreground text-[15px] font-semibold tracking-tight leading-5">主对话</Text>
              </View>
            )
          ) : (
            <>
              {canOpenDrawer ? (
                <Pressable
                  testID="project-drawer-trigger"
                  accessibilityRole="button"
                  accessibilityLabel={`切换项目或线程，当前：${header.combinedLabel}`}
                  accessibilityState={{ expanded: drawerOpen }}
                  onPress={() => setDrawerOpen(true)}
                  className="mac-no-drag flex-row items-center gap-1.5 min-w-0 shrink rounded-lg px-2 py-1 -ml-1 hover:bg-muted active:bg-muted"
                >
                  <Icon name="thread" size={14} className="text-muted-foreground shrink-0" />
                  <Text
                    testID="project-drawer-trigger-label"
                    numberOfLines={1}
                    className="text-foreground text-[15px] font-semibold tracking-tight shrink min-w-0"
                  >
                    {header.combinedLabel}
                  </Text>
                  {!header.isMain && header.isPersonal ? (
                    <View className="px-1.5 py-0.5 rounded bg-muted shrink-0">
                      <Text className="text-muted-foreground text-[10.5px] font-medium">私人</Text>
                    </View>
                  ) : null}
                  <Text className="text-muted-foreground text-[14px] leading-5 shrink-0">▾</Text>
                </Pressable>
              ) : (
                <Text numberOfLines={1} className="text-foreground text-[15px] font-semibold tracking-tight shrink-0">主对话</Text>
              )}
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
          {activeTask ? <ActiveTaskBar task={activeTask} nodeName={activeNodeName} /> : null}
          <Timeline lane={activeLane} threadId={activeThread?.id} />
          {composerThread ? <Composer thread={composerThread} /> : null}
        </KeyboardRoom>
      )}

      {canOpenDrawer ? (
        <ProjectDrawer
          open={drawerOpen}
          activeThreadId={activeThread ? activeThread.id : null}
          activeLane={activeLane}
          onClose={() => setDrawerOpen(false)}
          onSelectMain={() => {
            setPendingTaskId(null)
            setActiveThreadId(null)
          }}
          onSelectThread={(thread) => {
            setPendingTaskId(null)
            setActiveThreadId(thread.lane === MAIN ? null : thread.id)
          }}
          onSelectTask={(task) => {
            const targetLane = taskLane(task.id)
            const hit = threads.find((t) => t.data.lane === targetLane)?.data
            if (hit) {
              setPendingTaskId(null)
              setActiveThreadId(hit.id)
            } else {
              setActiveThreadId(null)
              setPendingTaskId(task.id)
            }
          }}
          onOpenWaiting={() => router.push('/waiting')}
        />
      ) : null}
    </View>
  )
}
