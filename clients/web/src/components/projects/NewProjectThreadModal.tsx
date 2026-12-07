// Create a new parallel thread or background Agent task under a Project (PD-08 M2, #308).
// Consolidates main-agent discussions, node coding executors (Claude/Codex/Agy/Pi),
// and configured specialist roles into one unified Project entry flow.
import { useEffect, useMemo, useRef, useState } from 'react'
import type { Project, Task, Thread } from '../../../../../protocol/api/entities.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { actions, store } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { formatExecutorChipLabel, type SpecialistProfile } from '../../lib/sidebar-topology.ts'
import { displayExecutorHost, isLocalOnlyNodes } from '../../lib/task-capsule.ts'
import { useDispatchOptions } from '../CompactDispatchBar.tsx'
import { ModalSheet, toast } from '../ui.tsx'

export type ProjectThreadExecutorOption =
  | { value: 'main'; kind: 'main'; label: string; hint: string }
  | { value: `agent:${string}`; kind: 'agent'; agent: string; label: string; hint: string; available: boolean | null }
  | { value: `specialist:${string}`; kind: 'specialist'; specialist: SpecialistProfile; label: string; hint: string }

export function NewProjectThreadModal({
  open,
  project,
  specialists = [],
  onClose,
  onCreatedThread,
  onCreatedTask,
}: {
  open: boolean
  project: Project | null
  specialists?: readonly SpecialistProfile[]
  onClose: () => void
  onCreatedThread: (threadId: string) => void
  onCreatedTask: (taskId: string, threadId: string | null) => void
}) {
  const [selectedValue, setSelectedValue] = useState<string>('main')
  const [titleOrGoal, setTitleOrGoal] = useState('')
  const [selectedNode, setSelectedNode] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const inputRef = useRef<HTMLTextAreaElement>(null)
  const initKeyRef = useRef<string | null>(null)

  const { nodes, defaultNodeId, agentChoices } = useDispatchOptions(open, selectedNode)
  const localOnly = useMemo(() => isLocalOnlyNodes(nodes.map((n) => n.data)), [nodes])

  const compatibleSpecialists = useMemo(
    () => (project ? specialists.filter((sp) => sp.enabled && sp.domain === project.domain) : []),
    [specialists, project],
  )

  const executorOptions = useMemo<ProjectThreadExecutorOption[]>(() => {
    const out: ProjectThreadExecutorOption[] = [
      {
        value: 'main',
        kind: 'main',
        label: '主 Agent（共享完整记忆）',
        hint: '自然讨论、统筹拆解或让它继续帮你派后台任务',
      },
    ]
    for (const c of agentChoices) {
      const nice = formatExecutorChipLabel(c.kind) ?? c.kind
      const suffix =
        c.available === true
          ? c.version
            ? `就绪 · ${c.version}`
            : '就绪'
          : c.available === false
            ? '暂未就绪'
            : '后台执行器'
      out.push({
        value: `agent:${c.kind}`,
        kind: 'agent',
        agent: c.kind,
        label: `${nice}（后台 Agent 线程）`,
        hint: suffix,
        available: c.available,
      })
    }
    for (const sp of compatibleSpecialists) {
      out.push({
        value: `specialist:${sp.id}`,
        kind: 'specialist',
        specialist: sp,
        label: `角色：${sp.name}`,
        hint: sp.readonly ? '只读评审' : '可写执行',
      })
    }
    return out
  }, [agentChoices, compatibleSpecialists])

  useEffect(() => {
    if (!open || !project) {
      initKeyRef.current = null
      return
    }
    const key = project.id
    if (initKeyRef.current === key) return
    initKeyRef.current = key
    setError(null)
    setTitleOrGoal('')
    setSelectedNode(project.node_id ?? defaultNodeId ?? '')
    // Preselect project's default_executor only if user explicitly configured one and it matches an agent choice;
    // otherwise default smoothly to Main Agent.
    if (project.default_executor && agentChoices.some((c) => c.kind === project.default_executor)) {
      setSelectedValue(`agent:${project.default_executor}`)
    } else {
      setSelectedValue('main')
    }
    requestAnimationFrame(() => inputRef.current?.focus())
  }, [open, project, defaultNodeId, agentChoices])

  useEffect(() => {
    if (open && !selectedNode && defaultNodeId) setSelectedNode(defaultNodeId)
  }, [open, selectedNode, defaultNodeId])

  const picked = useMemo(
    () => executorOptions.find((o) => o.value === selectedValue) ?? executorOptions[0]!,
    [executorOptions, selectedValue],
  )

  const isAgentTask = picked.kind === 'agent'
  const canSubmit = !submitting && (isAgentTask ? titleOrGoal.trim().length > 0 : true)

  const handleSubmit = async () => {
    if (!project || !canSubmit) return
    setSubmitting(true)
    setError(null)
    try {
      const text = titleOrGoal.trim()
      if (picked.kind === 'agent') {
        const effNode = selectedNode || project.node_id || defaultNodeId || undefined
        const res = await actions.startTask({
          goal: text,
          project_id: project.id,
          agent: picked.agent,
          ...(effNode ? { node: effNode } : {}),
          ...(project.workspace_path ? { repo: project.workspace_path } : {}),
        })
        if (!res.ok) {
          setError(res.error || '启动后台 Agent 线程失败')
          return
        }
        const createdTask = (res.body as { task?: Task } | null)?.task
        if (createdTask) {
          store.current('task', createdTask, res.seq)
          const matchedThread = store
            .list('thread')
            .map((r) => r.data)
            .find((t) => t.task_id === createdTask.id || t.lane === `task:${createdTask.id}`)
          toast.success(`已在「${project.name}」下启动 ${formatExecutorChipLabel(picked.agent) ?? picked.agent} 线程`)
          onCreatedTask(createdTask.id, matchedThread?.id ?? null)
        }
        onClose()
        return
      }

      if (picked.kind === 'specialist') {
        const res = await actions.createThread({
          project_id: project.id,
          specialist_id: picked.specialist.id,
          domain: project.domain,
          title: text || picked.specialist.name,
        })
        if (!res.ok) {
          setError(res.error || '新建角色线程失败')
          return
        }
        const created = (res.body as { thread?: Thread } | null)?.thread
        if (created) {
          store.current('thread', created, res.seq)
          onCreatedThread(created.id)
        }
        onClose()
        return
      }

      // Main Agent discussion thread under this Project
      const res = await actions.createThread({
        project_id: project.id,
        domain: project.domain,
        ...(text ? { title: text } : {}),
      })
      if (!res.ok) {
        setError(res.error || '新建线程失败')
        return
      }
      const created = (res.body as { thread?: Thread } | null)?.thread
      if (created) {
        store.current('thread', created, res.seq)
        onCreatedThread(created.id)
      }
      onClose()
    } finally {
      setSubmitting(false)
    }
  }

  return (
    <ModalSheet
      open={open && project !== null}
      title="新建并行线程"
      subtitle={
        project
          ? `归属项目：${project.name}${project.workspace_path ? ` · ${project.workspace_path}` : ''}`
          : undefined
      }
      width="460px"
      onClose={onClose}
    >
      <div data-testid="new-project-thread-modal" className="flex flex-col gap-4">
        <div className="flex flex-col gap-1.5">
          <label htmlFor="ut-proj-thread-exec" className="text-xs font-medium text-[var(--ink-secondary)]">
            指定执行者 / 角色
          </label>
          <select
            id="ut-proj-thread-exec"
            data-testid="project-thread-executor-select"
            value={selectedValue}
            onChange={(e) => setSelectedValue(e.target.value)}
            className="w-full px-3 py-2 rounded-[var(--r-inset)] border border-[var(--border-strong)] bg-[var(--bg-canvas)] text-sm text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)]"
          >
            <option value="main">主 Agent（共享完整记忆）</option>
            <optgroup label="后台执行器（并行干活，直入主画布）">
              {executorOptions
                .filter((o): o is Extract<ProjectThreadExecutorOption, { kind: 'agent' }> => o.kind === 'agent')
                .map((o) => (
                  <option key={o.value} value={o.value}>
                    {o.label} · {o.hint}
                  </option>
                ))}
            </optgroup>
            {compatibleSpecialists.length > 0 ? (
              <optgroup label="专项角色（specialists.yaml）">
                {executorOptions
                  .filter((o): o is Extract<ProjectThreadExecutorOption, { kind: 'specialist' }> => o.kind === 'specialist')
                  .map((o) => (
                    <option key={o.value} value={o.value}>
                      {o.label}（{o.hint}）
                    </option>
                  ))}
              </optgroup>
            ) : null}
          </select>
          <div className="text-xs text-[var(--ink-tertiary)]">{picked.hint}</div>
        </div>

        {isAgentTask && nodes.length > 1 ? (
          <div className="flex flex-col gap-1.5">
            <label htmlFor="ut-proj-thread-node" className="text-xs font-medium text-[var(--ink-secondary)]">
              执行节点
            </label>
            <select
              id="ut-proj-thread-node"
              value={selectedNode}
              onChange={(e) => setSelectedNode(e.target.value)}
              className="w-full px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-canvas)] text-xs text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)]"
            >
              {nodes.map((n) => {
                const hostLabel = displayExecutorHost(n.data.id, n.data.name, localOnly) ?? n.data.name
                return (
                  <option key={n.data.id} value={n.data.id}>
                    {hostLabel}（{n.data.status === 'online' ? '在线' : n.data.status}）
                  </option>
                )
              })}
            </select>
          </div>
        ) : null}

        <div className="flex flex-col gap-1.5">
          <label htmlFor="ut-proj-thread-title" className="text-xs font-medium text-[var(--ink-secondary)]">
            {isAgentTask ? '交给它的任务目标（必填）' : '线程主题（可选）'}
          </label>
          <textarea
            id="ut-proj-thread-title"
            ref={inputRef}
            data-testid="project-thread-title-input"
            rows={isAgentTask ? 3 : 2}
            value={titleOrGoal}
            onChange={(e) => setTitleOrGoal(e.target.value)}
            onKeyDown={(e) => {
              if (isComposingKey(e.nativeEvent)) return
              if ((e.metaKey || e.ctrlKey || (!isAgentTask && !e.shiftKey)) && e.key === 'Enter' && canSubmit) {
                e.preventDefault()
                void handleSubmit()
              }
            }}
            placeholder={
              isAgentTask
                ? '写清这项并行任务的具体目标与交付结果（⌘Enter 创建并进入主画布）…'
                : '例如：导航方案拆解与边界确认（留空则自动命名）'
            }
            className="w-full px-3 py-2 rounded-[var(--r-inset)] border border-[var(--border-strong)] bg-[var(--bg-canvas)] text-sm text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none focus:border-[var(--accent)] resize-none leading-relaxed"
          />
        </div>

        {picked.kind === 'agent' && picked.available === false ? (
          <div className="px-3 py-2 rounded-[var(--r-inset)] border border-[var(--status-warn)]/30 bg-[var(--status-pending-bg)] text-xs text-[var(--status-warn)] flex items-center gap-1.5">
            <Icon name="alert" size={13} className="shrink-0" />
            <span>该执行器当前探测为未就绪，任务创建后将排队等待其可用。</span>
          </div>
        ) : null}

        {error ? (
          <div
            role="alert"
            className="px-3 py-2 rounded-[var(--r-inset)] border border-[var(--status-danger)]/30 bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)]"
          >
            {error}
          </div>
        ) : null}

        <div className="pt-2 border-t border-[var(--border-subtle)] flex items-center justify-end gap-2">
          <button type="button" onClick={onClose} className="ut-btn-ghost px-3 py-1.5 text-xs">
            取消
          </button>
          <button
            type="button"
            data-testid="project-thread-submit-btn"
            disabled={!canSubmit}
            onClick={() => void handleSubmit()}
            className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium disabled:opacity-45"
          >
            {submitting ? '创建中…' : isAgentTask ? '启动并进入' : '创建并进入'}
          </button>
        </div>
      </div>
    </ModalSheet>
  )
}
