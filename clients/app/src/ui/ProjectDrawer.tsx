// Isomorphic slide-over Project -> Thread/Agent drawer for mobile chat (PD-08 M3, Issue #309).
// Uses React Native's built-in Modal + SafeAreaInsets (zero extra dependencies) and mirrors Mac's 3-section IA:
// 1. 置顶 (主对话 + 等你)  2. 项目树 (Projects + discussion/task threads)  3. 未归类 (with quick assign).
import { useMemo, useState } from 'react'
import { Modal, Pressable, ScrollView, Text, TextInput, useWindowDimensions, View } from 'react-native'
import { useSafeAreaInsets } from 'react-native-safe-area-context'
import { ProjectRes } from '../../../../protocol/api/projects.ts'
import { TaskStartRes } from '../../../../protocol/api/tasks.ts'
import { ThreadRes } from '../../../../protocol/api/write.ts'
import type { Project, Task, Thread } from '../../../../protocol/api/entities.ts'
import { actions, store, writes } from '../conn/client.ts'
import { useList, useWrites } from '../store/hooks.ts'
import { useWaiting } from '../useWaiting.ts'
import { BrandMark } from './BrandMark'
import { Icon } from './Icon'
import { Btn, Refusal, Row } from './kit.tsx'
import {
  buildExecutorChoices,
  buildProjectTree,
  defaultExecutorKeyForProject,
  eligibleProjectsForThread,
  type DrawerProjectGroup,
  type DrawerThreadItem,
  type ExecutorChoice,
  type ProjectAggregateStatus,
  type ThreadStatusKind,
} from './projectTree.ts'

export interface ProjectDrawerProps {
  open: boolean
  activeThreadId: string | null
  activeLane: string
  onClose: () => void
  onSelectMain: () => void
  onSelectThread: (thread: Thread) => void
  onSelectTask: (task: Task) => void
  onOpenWaiting: () => void
}

const DOT_CLASS: Record<ThreadStatusKind, string> = {
  waiting: 'bg-warning',
  running: 'bg-success',
  error: 'bg-destructive',
  unread: 'bg-accent',
  idle: 'bg-muted-foreground/35',
}

const AGG_DOT_CLASS: Record<Exclude<ProjectAggregateStatus, null>, string> = {
  waiting: 'bg-warning',
  running: 'bg-success',
  unread: 'bg-accent',
}

function ThreadRow({
  item,
  active,
  showPersonalBadge = false,
  onPress,
  assignTrigger,
}: {
  item: DrawerThreadItem
  active: boolean
  showPersonalBadge?: boolean
  onPress: () => void
  assignTrigger?: {
    expanded: boolean
    onToggle: () => void
    testID: string
  }
}) {
  const isTemp = item.thread.id.startsWith('op:')
  return (
    <View className={`flex-row items-center gap-1 rounded-lg ${active ? 'bg-card border border-border' : 'border border-transparent'}`}>
      <Pressable
        testID={`drawer-thread-${item.thread.id}`}
        accessibilityRole="button"
        accessibilityState={{ selected: active }}
        onPress={onPress}
        className={`flex-1 min-w-0 flex-row items-center gap-2 px-2.5 py-2 rounded-lg active:bg-muted/80 ${isTemp ? 'opacity-65' : ''}`}
      >
        <View className={`w-[7px] h-[7px] rounded-full shrink-0 ${DOT_CLASS[item.status]}`} />
        <Text
          numberOfLines={1}
          className={`flex-1 min-w-0 text-[13px] ${active ? 'text-foreground font-semibold' : item.unread || item.waiting ? 'text-foreground font-medium' : 'text-foreground/85'}`}
        >
          {item.title}
        </Text>
        {showPersonalBadge && item.isPersonal ? (
          <Icon name="shield" size={11} className="text-muted-foreground shrink-0" />
        ) : null}
        <View className={`px-1.5 py-0.5 rounded shrink-0 ${item.isTask ? 'bg-accent/12' : 'bg-muted'}`}>
          <Text numberOfLines={1} className={`text-[10px] font-medium ${item.isTask ? 'text-accent' : 'text-muted-foreground'}`}>
            {item.executorLabel}
          </Text>
        </View>
        {item.timeLabel ? (
          <Text
            numberOfLines={1}
            className={`text-[10.5px] shrink-0 ${item.waiting ? 'text-warning font-semibold' : 'text-muted-foreground'}`}
          >
            {item.timeLabel}
          </Text>
        ) : null}
      </Pressable>
      {assignTrigger ? (
        <Pressable
          testID={assignTrigger.testID}
          accessibilityRole="button"
          accessibilityLabel="归入项目"
          hitSlop={6}
          onPress={assignTrigger.onToggle}
          className={`mr-1.5 px-2 py-1 rounded-md border shrink-0 ${assignTrigger.expanded ? 'border-primary bg-primary/10' : 'border-border bg-card active:bg-muted'}`}
        >
          <Text className={`text-[10.5px] font-medium ${assignTrigger.expanded ? 'text-primary' : 'text-muted-foreground'}`}>
            {assignTrigger.expanded ? '收起' : '归入'}
          </Text>
        </Pressable>
      ) : null}
    </View>
  )
}

function NewThreadInlineForm({
  project,
  choices,
  activeLane,
  onCreatedThread,
  onCreatedTask,
  onCancel,
}: {
  project: Project
  choices: readonly ExecutorChoice[]
  activeLane: string
  onCreatedThread: (thread: Thread) => void
  onCreatedTask: (task: Task) => void
  onCancel: () => void
}) {
  const [title, setTitle] = useState('')
  const [execKey, setExecKey] = useState(() => defaultExecutorKeyForProject(choices, project))
  const [submitting, setSubmitting] = useState(false)
  const [localError, setLocalError] = useState<string | null>(null)
  const refusal = useWrites(writes, (w) => w.refusal(execKey === 'main' ? 'threads' : 'task-new'))

  const picked = choices.find((c) => c.key === execKey) ?? choices[0]!
  const isTask = picked.kind === 'task'
  const canSubmit = !submitting && (isTask ? title.trim().length > 0 : true)

  const submit = async () => {
    if (!canSubmit) return
    setSubmitting(true)
    setLocalError(null)
    try {
      const clean = title.trim()
      if (!isTask) {
        const res = await actions.createThread({
          ...(clean ? { title: clean } : {}),
          project_id: project.id,
        })
        const parsed = res.ok ? ThreadRes.safeParse(res.body) : null
        if (parsed?.success) {
          store.current('thread', parsed.data.thread)
          onCreatedThread(parsed.data.thread)
          return
        }
        if (!res.ok) setLocalError('新建线程未成功，请检查连接后重试')
      } else {
        const res = await actions.startTask({
          goal: clean,
          project_id: project.id,
          ...(picked.nodeId ? { node: picked.nodeId } : {}),
          ...(picked.agent ? { agent: picked.agent } : {}),
          origin_lane: activeLane,
        })
        const parsed = res.ok ? TaskStartRes.safeParse(res.body) : null
        if (parsed?.success) {
          store.current('task', parsed.data.task)
          onCreatedTask(parsed.data.task)
          return
        }
        if (!res.ok) setLocalError('派发后台任务未成功，请检查节点状态后重试')
      }
    } finally {
      setSubmitting(false)
    }
  }

  return (
    <View testID={`drawer-new-thread-form-${project.id}`} className="mt-1.5 mb-2 ml-2.5 rounded-xl border border-border bg-card p-3 gap-2.5">
      <Text className="text-muted-foreground text-[11px] font-medium">
        在「{project.name}」新建{isTask ? '后台 Agent 线程' : '讨论线程'}
      </Text>
      <TextInput
        testID="drawer-new-thread-input"
        value={title}
        onChangeText={setTitle}
        maxLength={200}
        placeholder={isTask ? '要后台 Agent 做什么…' : '线程主题（可留空）'}
        placeholderTextColorClassName="accent-muted-foreground"
        className="border border-border rounded-lg px-2.5 py-2 text-[13px] text-foreground bg-background"
        returnKeyType="done"
        onSubmitEditing={() => void submit()}
      />
      <View className="gap-1.5">
        <Text className="text-muted-foreground text-[11px]">执行者</Text>
        <View className="flex-row flex-wrap gap-1.5">
          {choices.map((c) => {
            const selected = c.key === picked.key
            return (
              <Pressable
                key={c.key}
                testID={`drawer-exec-${c.key}`}
                accessibilityRole="button"
                accessibilityState={{ selected }}
                onPress={() => setExecKey(c.key)}
                className={`px-2 py-1 rounded-md border flex-row items-center gap-1 ${
                  selected
                    ? 'border-primary bg-primary'
                    : 'border-border bg-background active:bg-muted'
                } ${!c.online && !selected ? 'opacity-65' : ''}`}
              >
                <View className={`w-1.5 h-1.5 rounded-full shrink-0 ${selected ? 'bg-primary-foreground' : c.online ? 'bg-success' : 'bg-muted-foreground/40'}`} />
                <Text numberOfLines={1} className={`text-[11px] font-medium ${selected ? 'text-primary-foreground' : 'text-foreground'}`}>
                  {c.label}
                </Text>
                {c.kind === 'task' ? (
                  <Text numberOfLines={1} className={`text-[10px] ${selected ? 'text-primary-foreground/80' : 'text-muted-foreground'}`}>
                    · {c.sublabel}
                  </Text>
                ) : null}
              </Pressable>
            )
          })}
        </View>
        {isTask && !picked.online ? (
          <Text className="text-muted-foreground text-[11px]">该节点当前离线，派发后会在节点上线时自动开始。</Text>
        ) : null}
        {project.domain === 'personal' ? (
          <Text className="text-muted-foreground text-[11px]">私人域项目：仅在你的设备与主实例可见，不进飞书群。</Text>
        ) : null}
      </View>
      <Refusal op={refusal} onDismiss={(id) => writes.dismiss(id)} />
      {localError ? <Text className="text-destructive text-[11px]">{localError}</Text> : null}
      <Row>
        <Btn
          small
          variant="primary"
          label={submitting ? '创建中…' : isTask ? '派活并进入' : '创建并进入'}
          disabled={!canSubmit}
          onPress={() => void submit()}
          testID="drawer-new-thread-submit"
        />
        <Btn small variant="ghost" label="取消" onPress={onCancel} testID="drawer-new-thread-cancel" />
      </Row>
    </View>
  )
}

export function ProjectDrawer({
  open,
  activeThreadId,
  activeLane,
  onClose,
  onSelectMain,
  onSelectThread,
  onSelectTask,
  onOpenWaiting,
}: ProjectDrawerProps) {
  const { width } = useWindowDimensions()
  const insets = useSafeAreaInsets()

  const projects = useList(store, 'project')
  const threads = useList(store, 'thread')
  const tasks = useList(store, 'task')
  const runs = useList(store, 'run')
  const approvals = useList(store, 'approval')
  const reads = useList(store, 'read')
  const nodes = useList(store, 'node')
  const waitingCount = useWaiting(store).count
  const projectRefusal = useWrites(writes, (w) => w.refusal('projects'))

  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({})
  const [newProjectOpen, setNewProjectOpen] = useState(false)
  const [newProjectName, setNewProjectName] = useState('')
  const [newProjectDomain, setNewProjectDomain] = useState<'work' | 'personal'>('work')
  const [creatingProject, setCreatingProject] = useState(false)
  const [addingThreadFor, setAddingThreadFor] = useState<string | null>(null)
  const [assigningThreadId, setAssigningThreadId] = useState<string | null>(null)

  const tree = useMemo(
    () => buildProjectTree({
      projects: projects.map((p) => p.data),
      threads: threads.map((t) => t.data),
      tasks: tasks.map((t) => t.data),
      runs: runs.map((r) => r.data),
      approvals: approvals.map((a) => a.data),
      reads: reads.map((r) => r.data),
    }),
    [projects, threads, tasks, runs, approvals, reads],
  )

  const activeProjects = useMemo(() => tree.projects.map((g) => g.project), [tree.projects])
  const nodeData = useMemo(() => nodes.map((n) => n.data), [nodes])
  const isMainActive = activeThreadId === null || activeThreadId === tree.mainThread?.id
  const drawerWidth = Math.min(312, Math.max(264, Math.round(width * 0.84)))

  const toggleProject = (projectId: string) => {
    setCollapsed((prev) => ({ ...prev, [projectId]: !prev[projectId] }))
  }

  const createProject = async () => {
    const clean = newProjectName.trim()
    if (!clean || creatingProject) return
    setCreatingProject(true)
    try {
      const res = await actions.createProject({ name: clean, domain: newProjectDomain })
      const parsed = res.ok ? ProjectRes.safeParse(res.body) : null
      if (parsed?.success) {
        store.current('project', parsed.data.project)
        setCollapsed((prev) => ({ ...prev, [parsed.data.project.id]: false }))
        setNewProjectName('')
        setNewProjectDomain('work')
        setNewProjectOpen(false)
      }
    } finally {
      setCreatingProject(false)
    }
  }

  const assignToProject = (threadId: string, projectId: string) => {
    setAssigningThreadId(null)
    setCollapsed((prev) => ({ ...prev, [projectId]: false }))
    void actions.patchThread(threadId, { project_id: projectId })
  }

  const renderProjectGroup = (group: DrawerProjectGroup) => {
    const isCollapsed = Boolean(collapsed[group.project.id])
    const isAdding = addingThreadFor === group.project.id
    const choices = isAdding ? buildExecutorChoices(nodeData, group.project) : []

    return (
      <View key={group.project.id} testID={`drawer-project-${group.project.id}`} className="mb-1.5">
        <View className="flex-row items-center gap-1 rounded-lg">
          <Pressable
            testID={`drawer-project-toggle-${group.project.id}`}
            accessibilityRole="button"
            accessibilityState={{ expanded: !isCollapsed }}
            onPress={() => toggleProject(group.project.id)}
            className="flex-1 min-w-0 flex-row items-center gap-1.5 px-2 py-1.5 rounded-lg active:bg-muted/80"
          >
            <Text className="text-muted-foreground text-[13px] w-3.5 text-center shrink-0">
              {isCollapsed ? '▸' : '▾'}
            </Text>
            <Text numberOfLines={1} className="flex-1 min-w-0 text-foreground text-[13px] font-semibold">
              {group.project.name}
            </Text>
            {group.isPersonal ? (
              <View
                testID={`drawer-project-personal-${group.project.id}`}
                className="flex-row items-center gap-1 px-1.5 py-0.5 rounded bg-muted shrink-0"
              >
                <Icon name="shield" size={10} className="text-muted-foreground shrink-0" />
                <Text className="text-muted-foreground text-[10px] font-medium">私人</Text>
              </View>
            ) : null}
            {group.aggregateStatus ? (
              <View className={`w-[7px] h-[7px] rounded-full shrink-0 ${AGG_DOT_CLASS[group.aggregateStatus]}`} />
            ) : null}
          </Pressable>

          <Pressable
            testID={`drawer-project-add-${group.project.id}`}
            accessibilityRole="button"
            accessibilityLabel={`在 ${group.project.name} 新建线程`}
            hitSlop={8}
            onPress={() => {
              setCollapsed((prev) => ({ ...prev, [group.project.id]: false }))
              setAddingThreadFor((cur) => (cur === group.project.id ? null : group.project.id))
            }}
            className={`w-7 h-7 rounded-lg items-center justify-center shrink-0 ${isAdding ? 'bg-primary' : 'active:bg-muted'}`}
          >
            <Icon
              name="plus"
              size={13}
              className={isAdding ? 'text-primary-foreground shrink-0' : 'text-muted-foreground shrink-0'}
            />
          </Pressable>
        </View>

        {isAdding ? (
          <NewThreadInlineForm
            project={group.project}
            choices={choices}
            activeLane={activeLane}
            onCreatedThread={(thread) => {
              setAddingThreadFor(null)
              onSelectThread(thread)
              onClose()
            }}
            onCreatedTask={(task) => {
              setAddingThreadFor(null)
              onSelectTask(task)
              onClose()
            }}
            onCancel={() => setAddingThreadFor(null)}
          />
        ) : null}

        {!isCollapsed ? (
          <View className="ml-3 pl-2 border-l border-border gap-0.5 mt-0.5">
            {group.threads.length > 0 ? group.threads.map((item) => (
              <ThreadRow
                key={item.thread.id}
                item={item}
                active={activeThreadId === item.thread.id}
                onPress={() => {
                  onSelectThread(item.thread)
                  onClose()
                }}
              />
            )) : (
              <Text className="text-muted-foreground text-[11.5px] px-2.5 py-1.5">暂无线程，点右侧 + 新建</Text>
            )}
          </View>
        ) : null}
      </View>
    )
  }

  return (
    <Modal
      visible={open}
      transparent
      animationType="fade"
      statusBarTranslucent
      onRequestClose={onClose}
    >
      <View className="flex-1 flex-row">
        {/* Drawer surface on the left */}
        <View
          testID="project-drawer"
          className="bg-sidebar border-r border-border h-full flex-col"
          style={{ width: drawerWidth, paddingTop: Math.max(insets.top, 12), paddingBottom: Math.max(insets.bottom, 12) }}
        >
          {/* Drawer Header */}
          <View className="flex-row items-center justify-between px-3.5 pb-3 border-b border-border gap-2">
            <View className="flex-row items-center gap-2 flex-1 min-w-0">
              <BrandMark size={20} />
              <Text numberOfLines={1} className="text-foreground text-[14px] font-semibold tracking-tight flex-1 min-w-0">
                项目与线程
              </Text>
            </View>
            <Pressable
              testID="project-drawer-close"
              accessibilityRole="button"
              accessibilityLabel="关闭项目抽屉"
              hitSlop={10}
              onPress={onClose}
              className="w-7 h-7 rounded-lg items-center justify-center active:bg-muted shrink-0"
            >
              <Text className="text-muted-foreground text-[17px] leading-5">×</Text>
            </Pressable>
          </View>

          <ScrollView
            className="flex-1"
            contentContainerClassName="px-2.5 py-3 gap-4"
            keyboardShouldPersistTaps="handled"
          >
            {/* Section 1: 置顶 */}
            <View testID="drawer-section-pinned" className="gap-1">
              <Text className="px-2 text-[11px] font-semibold text-muted-foreground tracking-wide">置顶</Text>

              <Pressable
                testID="drawer-main-thread"
                accessibilityRole="button"
                accessibilityState={{ selected: isMainActive }}
                onPress={() => {
                  onSelectMain()
                  onClose()
                }}
                className={`flex-row items-center gap-2 px-2.5 py-2 rounded-lg border ${
                  isMainActive ? 'bg-card border-border' : 'border-transparent active:bg-muted/80'
                }`}
              >
                <Icon
                  name="chat"
                  size={14}
                  className={isMainActive ? 'text-primary shrink-0' : 'text-muted-foreground shrink-0'}
                />
                <Text numberOfLines={1} className={`flex-1 min-w-0 text-[13px] ${isMainActive ? 'text-foreground font-semibold' : 'text-foreground/85 font-medium'}`}>
                  主对话
                </Text>
                <View className="px-1.5 py-0.5 rounded bg-muted shrink-0">
                  <Text className="text-muted-foreground text-[10px] font-medium">总控</Text>
                </View>
              </Pressable>

              <Pressable
                testID="drawer-waiting-entry"
                accessibilityRole="button"
                onPress={() => {
                  onClose()
                  onOpenWaiting()
                }}
                className="flex-row items-center gap-2 px-2.5 py-2 rounded-lg border border-transparent active:bg-muted/80"
              >
                <View className={`w-[7px] h-[7px] rounded-full shrink-0 ${waitingCount > 0 ? 'bg-warning' : 'bg-muted-foreground/35'}`} />
                <Text numberOfLines={1} className="flex-1 min-w-0 text-foreground/90 text-[13px] font-medium">
                  等你
                </Text>
                {waitingCount > 0 ? (
                  <View testID="drawer-waiting-badge" className="px-1.5 py-0.5 rounded-md bg-warning/15 shrink-0">
                    <Text className="text-warning text-[11px] font-semibold">
                      {waitingCount > 99 ? '99+' : `${waitingCount} 项`}
                    </Text>
                  </View>
                ) : (
                  <Text className="text-muted-foreground text-[11px] shrink-0">清空</Text>
                )}
              </Pressable>
            </View>

            {/* Section 2: 项目树 */}
            <View testID="drawer-section-projects" className="gap-1">
              <View className="flex-row items-center justify-between px-2">
                <Text className="text-[11px] font-semibold text-muted-foreground tracking-wide">项目</Text>
                <Pressable
                  testID="drawer-new-project-btn"
                  accessibilityRole="button"
                  hitSlop={8}
                  onPress={() => setNewProjectOpen((v) => !v)}
                  className="flex-row items-center gap-1 px-1.5 py-0.5 rounded-md active:bg-muted"
                >
                  <Icon name="plus" size={11} className="text-muted-foreground shrink-0" />
                  <Text className="text-muted-foreground text-[11px] font-medium">
                    {newProjectOpen ? '收起' : '新建项目'}
                  </Text>
                </Pressable>
              </View>

              {newProjectOpen ? (
                <View testID="drawer-new-project-form" className="mx-1 mb-1.5 rounded-xl border border-border bg-card p-3 gap-2.5">
                  <TextInput
                    testID="drawer-new-project-input"
                    value={newProjectName}
                    onChangeText={setNewProjectName}
                    maxLength={200}
                    placeholder="输入项目名称…"
                    placeholderTextColorClassName="accent-muted-foreground"
                    className="border border-border rounded-lg px-2.5 py-2 text-[13px] text-foreground bg-background"
                    returnKeyType="done"
                    onSubmitEditing={() => void createProject()}
                  />
                  <Row>
                    <Btn
                      small
                      label="工作"
                      variant={newProjectDomain === 'work' ? 'primary' : 'outline'}
                      onPress={() => setNewProjectDomain('work')}
                      testID="drawer-new-project-domain-work"
                    />
                    <Btn
                      small
                      label="私人"
                      variant={newProjectDomain === 'personal' ? 'primary' : 'outline'}
                      onPress={() => setNewProjectDomain('personal')}
                      testID="drawer-new-project-domain-personal"
                    />
                  </Row>
                  {newProjectDomain === 'personal' ? (
                    <Text className="text-muted-foreground text-[11px]">
                      私人域项目仅本机与手机可见，不绑定飞书群（§读5.1）。
                    </Text>
                  ) : null}
                  <Refusal op={projectRefusal} onDismiss={(id) => writes.dismiss(id)} />
                  <Row>
                    <Btn
                      small
                      variant="primary"
                      label={creatingProject ? '创建中…' : '创建'}
                      disabled={!newProjectName.trim() || creatingProject}
                      onPress={() => void createProject()}
                      testID="drawer-new-project-submit"
                    />
                    <Btn
                      small
                      variant="ghost"
                      label="取消"
                      onPress={() => {
                        setNewProjectOpen(false)
                        setNewProjectName('')
                      }}
                    />
                  </Row>
                </View>
              ) : null}

              {tree.projects.length > 0 ? (
                tree.projects.map(renderProjectGroup)
              ) : (
                <View className="px-2.5 py-2 rounded-lg border border-dashed border-border">
                  <Text className="text-muted-foreground text-[12px] leading-5">
                    还没有项目，点右上角「新建项目」集中整理同一项目的讨论与后台 Agent 线程。
                  </Text>
                </View>
              )}
            </View>

            {/* Section 3: 未归类 */}
            {tree.ungrouped.length > 0 ? (
              <View testID="drawer-section-ungrouped" className="gap-1">
                <View className="flex-row items-center justify-between px-2">
                  <Text className="text-[11px] font-semibold text-muted-foreground tracking-wide">未归类</Text>
                  <Text className="text-[11px] text-muted-foreground">{tree.ungrouped.length}</Text>
                </View>

                {tree.ungrouped.map((item) => {
                  const targets = eligibleProjectsForThread(item.thread, activeProjects)
                  const expanded = assigningThreadId === item.thread.id
                  return (
                    <View key={item.thread.id} className="gap-1">
                      <ThreadRow
                        item={item}
                        active={activeThreadId === item.thread.id}
                        showPersonalBadge
                        onPress={() => {
                          onSelectThread(item.thread)
                          onClose()
                        }}
                        assignTrigger={targets.length > 0 ? {
                          expanded,
                          onToggle: () => setAssigningThreadId((cur) => (cur === item.thread.id ? null : item.thread.id)),
                          testID: `drawer-assign-${item.thread.id}`,
                        } : undefined}
                      />
                      {expanded && targets.length > 0 ? (
                        <View testID={`drawer-assign-picker-${item.thread.id}`} className="ml-3 mb-1 p-2 rounded-lg border border-border bg-card gap-1.5">
                          <Text className="text-muted-foreground text-[10.5px]">归入项目</Text>
                          <View className="flex-row flex-wrap gap-1.5">
                            {targets.map((p) => (
                              <Pressable
                                key={p.id}
                                testID={`drawer-assign-target-${item.thread.id}-${p.id}`}
                                accessibilityRole="button"
                                onPress={() => assignToProject(item.thread.id, p.id)}
                                className="px-2 py-1 rounded-md border border-border bg-background active:bg-muted flex-row items-center gap-1"
                              >
                                {p.domain === 'personal' ? (
                                  <Icon name="shield" size={10} className="text-muted-foreground shrink-0" />
                                ) : null}
                                <Text numberOfLines={1} className="text-foreground text-[11px] font-medium">
                                  {p.name}
                                </Text>
                              </Pressable>
                            ))}
                          </View>
                        </View>
                      ) : null}
                    </View>
                  )
                })}
              </View>
            ) : null}
          </ScrollView>
        </View>

        {/* Translucent backdrop covering remaining viewport width */}
        <Pressable
          testID="project-drawer-backdrop"
          accessibilityRole="button"
          accessibilityLabel="关闭项目抽屉"
          onPress={onClose}
          className="flex-1 bg-black/45"
        />
      </View>
    </Modal>
  )
}
