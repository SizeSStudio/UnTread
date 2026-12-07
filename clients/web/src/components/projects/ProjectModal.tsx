// Lightweight create / edit / archive Project modal (PD-08 M2, #308).
// Uses native <dialog> via ModalSheet and existing actions.{create,patch,archive}Project.
import { useEffect, useMemo, useRef, useState } from 'react'
import type { Project } from '../../../../../protocol/api/entities.ts'
import type { ProjectDomain } from '../../../../../protocol/api/projects.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { actions, store } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { displayExecutorHost, isLocalOnlyNodes } from '../../lib/task-capsule.ts'
import { useDispatchOptions } from '../CompactDispatchBar.tsx'
import { ModalSheet, SegmentedControl, toast } from '../ui.tsx'

export function ProjectModal({
  open,
  project = null,
  onClose,
  onSaved,
  onArchived,
}: {
  open: boolean
  /** When provided, edits this Project; when null, creates a new Project. */
  project?: Project | null
  onClose: () => void
  onSaved?: (project: Project) => void
  onArchived?: (projectId: string) => void
}) {
  const isEdit = project !== null
  const [name, setName] = useState('')
  const [domain, setDomain] = useState<ProjectDomain>('work')
  const [workspacePath, setWorkspacePath] = useState('')
  const [customPath, setCustomPath] = useState(false)
  const [nodeId, setNodeId] = useState('')
  const [defaultExecutor, setDefaultExecutor] = useState('')
  const [saving, setSaving] = useState(false)
  const [confirmArchive, setConfirmArchive] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const nameRef = useRef<HTMLInputElement>(null)
  const initKeyRef = useRef<string | null>(null)

  const { nodes, repoChoices, agentChoices } = useDispatchOptions(open, nodeId)
  const localOnly = useMemo(() => isLocalOnlyNodes(nodes.map((n) => n.data)), [nodes])

  useEffect(() => {
    if (!open) {
      initKeyRef.current = null
      return
    }
    const key = project ? `edit:${project.id}` : 'new'
    if (initKeyRef.current === key) return
    initKeyRef.current = key
    setError(null)
    setConfirmArchive(false)
    if (project) {
      setName(project.name)
      setDomain(project.domain)
      setWorkspacePath(project.workspace_path ?? '')
      setCustomPath(Boolean(project.workspace_path && !repoChoices.includes(project.workspace_path)))
      setNodeId(project.node_id ?? '')
      setDefaultExecutor(project.default_executor ?? '')
    } else {
      setName('')
      setDomain('work')
      setWorkspacePath('')
      setCustomPath(false)
      setNodeId('')
      setDefaultExecutor('')
    }
    requestAnimationFrame(() => nameRef.current?.focus())
  }, [open, project, repoChoices])

  const canSubmit = name.trim().length > 0 && !saving

  const handleSubmit = async () => {
    const trimmedName = name.trim()
    if (!trimmedName || saving) return
    setSaving(true)
    setError(null)
    try {
      const cleanPath = workspacePath.trim()
      const cleanNode = nodeId.trim()
      const cleanExec = defaultExecutor.trim()

      if (isEdit && project) {
        const res = await actions.patchProject(project.id, {
          name: trimmedName,
          domain,
          workspace_path: cleanPath ? cleanPath : null,
          node_id: cleanNode ? cleanNode : null,
          default_executor: cleanExec ? cleanExec : null,
        })
        if (!res.ok) {
          setError(res.error || '更新项目失败，请稍后重试')
          return
        }
        const updated = (res.body as { project?: Project } | null)?.project
        if (updated) {
          store.current('project', updated, res.seq)
          onSaved?.(updated)
        }
        toast.success(`已更新项目「${trimmedName}」`)
        onClose()
      } else {
        const res = await actions.createProject({
          name: trimmedName,
          domain,
          ...(cleanPath ? { workspace_path: cleanPath } : {}),
          ...(cleanNode ? { node_id: cleanNode } : {}),
          ...(cleanExec ? { default_executor: cleanExec } : {}),
        })
        if (!res.ok) {
          setError(res.error || '新建项目失败，请稍后重试')
          return
        }
        const created = (res.body as { project?: Project } | null)?.project
        if (created) {
          store.current('project', created, res.seq)
          onSaved?.(created)
        }
        toast.success(`已新建项目「${trimmedName}」`)
        onClose()
      }
    } finally {
      setSaving(false)
    }
  }

  const handleArchive = async () => {
    if (!project || saving) return
    setSaving(true)
    setError(null)
    try {
      const res = await actions.archiveProject(project.id)
      if (!res.ok) {
        setError(res.error || '归档项目失败，请稍后重试')
        return
      }
      const archived = (res.body as { project?: Project } | null)?.project
      if (archived) store.current('project', archived, res.seq)
      toast.message(`已归档项目「${project.name}」（可随时在侧栏底部恢复）`)
      onArchived?.(project.id)
      onClose()
    } finally {
      setSaving(false)
    }
  }

  return (
    <ModalSheet
      open={open}
      title={isEdit ? '编辑项目' : '新建项目'}
      subtitle="长期项目容器：把同一件事的讨论线程与后台 Agent 放在一起"
      width="460px"
      onClose={onClose}
    >
      <div data-testid="project-modal-form" className="flex flex-col gap-4">
        {/* Name */}
        <div className="flex flex-col gap-1.5">
          <label htmlFor="ut-project-name" className="text-xs font-medium text-[var(--ink-secondary)]">
            项目名称
          </label>
          <input
            id="ut-project-name"
            ref={nameRef}
            data-testid="project-name-input"
            type="text"
            maxLength={200}
            value={name}
            onChange={(e) => setName(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && !isComposingKey(e.nativeEvent) && canSubmit) {
                e.preventDefault()
                void handleSubmit()
              }
            }}
            placeholder="例如：UnTread 客户端、高精地图交付、个人与家务"
            className="w-full px-3 py-2 rounded-[var(--r-inset)] border border-[var(--border-strong)] bg-[var(--bg-canvas)] text-sm text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none focus:border-[var(--accent)]"
          />
        </div>

        {/* Domain */}
        <div className="flex flex-col gap-1.5">
          <div className="flex items-center justify-between gap-2">
            <span className="text-xs font-medium text-[var(--ink-secondary)]">隐私域</span>
            <SegmentedControl<ProjectDomain>
              value={domain}
              onChange={setDomain}
              size="xs"
              options={[
                { value: 'work', label: '工作域' },
                { value: 'personal', label: '私人域' },
              ]}
            />
          </div>
          <div className="text-xs text-[var(--ink-tertiary)] leading-relaxed">
            {domain === 'personal'
              ? '私人域项目仅在本机桌面端与手机端可见，绝不进入飞书工作台、群聊或他人会话。'
              : '工作域项目可承接日常工作对话、本地代码目录与飞书工作台协作线程。'}
          </div>
        </div>

        {/* Workspace Path / Repo */}
        <div className="flex flex-col gap-1.5">
          <div className="flex items-center justify-between gap-2">
            <label htmlFor="ut-project-workspace" className="text-xs font-medium text-[var(--ink-secondary)]">
              本地目录 / 仓库（可选）
            </label>
            {repoChoices.length > 0 ? (
              <button
                type="button"
                onClick={() => setCustomPath((v) => !v)}
                className="text-xs text-[var(--accent)] hover:underline"
              >
                {customPath ? '从已配置仓库选' : '手填目录路径'}
              </button>
            ) : null}
          </div>
          {!customPath && repoChoices.length > 0 && (!workspacePath || repoChoices.includes(workspacePath)) ? (
            <select
              id="ut-project-workspace"
              data-testid="project-workspace-input"
              value={workspacePath}
              onChange={(e) => setWorkspacePath(e.target.value)}
              className="w-full px-3 py-2 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-canvas)] text-xs text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)]"
            >
              <option value="">不绑定目录</option>
              {repoChoices.map((r) => (
                <option key={r} value={r}>
                  {r}
                </option>
              ))}
            </select>
          ) : (
            <input
              id="ut-project-workspace"
              data-testid="project-workspace-input"
              type="text"
              maxLength={1000}
              value={workspacePath}
              onChange={(e) => setWorkspacePath(e.target.value)}
              placeholder="例如：~/workspace/demo-repo 或仓库别名"
              className="w-full px-3 py-2 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-canvas)] font-mono text-xs text-[var(--ink-primary)] placeholder:font-sans placeholder:text-[var(--ink-tertiary)] focus:outline-none focus:border-[var(--accent)]"
            />
          )}
        </div>

        {/* Default Executor & Optional Node */}
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <div className="flex flex-col gap-1.5">
            <label htmlFor="ut-project-executor" className="text-xs font-medium text-[var(--ink-secondary)]">
              默认执行器（可选）
            </label>
            <select
              id="ut-project-executor"
              data-testid="project-executor-select"
              value={defaultExecutor}
              onChange={(e) => setDefaultExecutor(e.target.value)}
              className="w-full px-2.5 py-2 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-canvas)] text-xs text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)]"
            >
              <option value="">自动选择</option>
              {agentChoices.map((c) => (
                <option key={c.kind} value={c.kind}>
                  {c.kind}
                  {c.available === true ? ' · 就绪' : c.available === false ? ' · 未就绪' : ''}
                </option>
              ))}
            </select>
          </div>

          {nodes.length > 0 ? (
            <div className="flex flex-col gap-1.5">
              <label htmlFor="ut-project-node" className="text-xs font-medium text-[var(--ink-secondary)]">
                默认执行环境（可选）
              </label>
              <select
                id="ut-project-node"
                data-testid="project-node-select"
                value={nodeId}
                onChange={(e) => setNodeId(e.target.value)}
                className="w-full px-2.5 py-2 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-canvas)] text-xs text-[var(--ink-primary)] focus:outline-none focus:border-[var(--accent)]"
              >
                <option value="">自动选择</option>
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
        </div>

        {error ? (
          <div
            role="alert"
            className="px-3 py-2 rounded-[var(--r-inset)] border border-[var(--status-danger)]/30 bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)]"
          >
            {error}
          </div>
        ) : null}

        {/* Footer Actions */}
        <div className="pt-2 border-t border-[var(--border-subtle)] flex items-center justify-between gap-2 flex-wrap">
          {isEdit && project ? (
            confirmArchive ? (
              <div className="flex items-center gap-1.5">
                <span className="text-xs text-[var(--status-warn)]">确认归档？</span>
                <button
                  type="button"
                  data-testid="project-archive-confirm"
                  disabled={saving}
                  onClick={() => void handleArchive()}
                  className="px-2.5 py-1 rounded-[var(--r-btn)] bg-[var(--status-warn)] text-white text-xs font-medium disabled:opacity-50"
                >
                  归档
                </button>
                <button
                  type="button"
                  onClick={() => setConfirmArchive(false)}
                  className="ut-btn-ghost px-2 py-1 text-xs"
                >
                  取消
                </button>
              </div>
            ) : (
              <button
                type="button"
                data-testid="project-archive-btn"
                disabled={saving}
                onClick={() => setConfirmArchive(true)}
                className="ut-btn-ghost px-2.5 py-1.5 text-xs text-[var(--ink-secondary)] hover:text-[var(--status-warn)] inline-flex items-center gap-1"
              >
                <Icon name="archive" size={13} />
                <span>归档项目</span>
              </button>
            )
          ) : (
            <span />
          )}

          <div className="flex items-center gap-2 ml-auto">
            <button type="button" onClick={onClose} className="ut-btn-ghost px-3 py-1.5 text-xs">
              取消
            </button>
            <button
              type="button"
              data-testid="project-submit-btn"
              disabled={!canSubmit}
              onClick={() => void handleSubmit()}
              className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium disabled:opacity-45"
            >
              {saving ? '保存中…' : isEdit ? '保存更改' : '创建项目'}
            </button>
          </div>
        </div>
      </div>
    </ModalSheet>
  )
}
