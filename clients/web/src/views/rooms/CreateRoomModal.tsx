// Modal for assembling a new work-domain Multi-Agent War Room (`POST /api/v1/rooms`).
// Enforces work-domain boundary (personal self/ matters never enter room prompts or transcripts).
import { Crown, Users } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import type { FormPayload } from '../../../../../protocol/api/config-form.ts'
import type { Matter, Node } from '../../../../../protocol/api/entities.ts'
import { RoomRes, type Room, type RoomMemberInput } from '../../../../../protocol/api/rooms.ts'
import { ModalSheet, SelectField, toast } from '../../components/ui.tsx'
import {
  discoverNodeAgentCandidates,
  participantKindLabel,
  participantToneFor,
} from '../../components/widgets/widget-helpers.ts'
import { conn, store } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { isActiveMatter } from '../../lib/mention.ts'
import { parseSpecialistsFromForm, type SpecialistProfile } from '../../lib/sidebar-topology.ts'
import { useHubGet } from '../../lib/workbench.ts'
import { useList } from '../../store/hooks.ts'

export type CreateRoomModalProps = {
  open: boolean
  onClose: () => void
  onCreated: (room: Room) => void
  initialMatterId?: number | null
  specialists?: readonly SpecialistProfile[]
  matters?: readonly Matter[]
  nodes?: readonly Node[]
}

const MAIN_MEMBER: RoomMemberInput = {
  agent_id: 'main',
  kind: 'main',
  label: '主 Agent',
}

export function CreateRoomModal({
  open,
  onClose,
  onCreated,
  initialMatterId = null,
  specialists: propSpecialists,
  matters: propMatters,
  nodes: propNodes,
}: CreateRoomModalProps) {
  const storeMatters = useList(store, 'matter')
  const storeNodes = useList(store, 'node')
  const { data: specForm } = useHubGet<FormPayload>(
    open && !propSpecialists ? '/api/v1/config/specialists.yaml/form' : null,
  )

  const specialists = useMemo(
    () => (propSpecialists ?? parseSpecialistsFromForm(specForm)).filter((s) => s.enabled && s.domain !== 'personal'),
    [propSpecialists, specForm],
  )
  const workMatters = useMemo(() => {
    const all = propMatters ?? storeMatters.map((r) => r.data)
    return all
      .filter((m) => isActiveMatter(m) && m.domain !== 'personal')
      .sort((a, b) => (b.last_activity_at ?? b.opened_at ?? 0) - (a.last_activity_at ?? a.opened_at ?? 0))
  }, [propMatters, storeMatters])
  const nodes = useMemo(
    () => propNodes ?? storeNodes.map((r) => r.data),
    [propNodes, storeNodes],
  )
  const onlineNodes = useMemo(() => nodes.filter((n) => n.status === 'online'), [nodes])

  const allCandidates = useMemo<RoomMemberInput[]>(() => {
    const out: RoomMemberInput[] = [MAIN_MEMBER]
    for (const sp of specialists) {
      out.push({
        agent_id: `specialist:${sp.id}`,
        kind: 'specialist',
        label: sp.name,
        specialist_id: sp.id,
      })
    }
    for (const na of discoverNodeAgentCandidates(nodes)) {
      out.push(na)
    }
    return out
  }, [specialists, nodes])

  const [title, setTitle] = useState('')
  const [goal, setGoal] = useState('')
  const [matterId, setMatterId] = useState<string>(initialMatterId ? String(initialMatterId) : '')
  const [repo, setRepo] = useState('')
  const [nodeId, setNodeId] = useState('')
  const [selectedIds, setSelectedIds] = useState<string[]>(['main'])
  const [stewardId, setStewardId] = useState('main')
  const [wakeBudget, setWakeBudget] = useState('5')
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    if (!open) return
    setTitle('')
    setGoal('')
    setMatterId(initialMatterId ? String(initialMatterId) : '')
    setRepo('')
    setNodeId(onlineNodes[0]?.id ?? '')
    setSelectedIds(['main'])
    setStewardId('main')
    setWakeBudget('5')
    setError(null)
    setSubmitting(false)
  }, [open, initialMatterId, onlineNodes])

  const selectedMembers = useMemo(
    () => allCandidates.filter((c) => selectedIds.includes(c.agent_id)),
    [allCandidates, selectedIds],
  )

  useEffect(() => {
    if (selectedMembers.length === 0) return
    if (!selectedMembers.some((m) => m.agent_id === stewardId)) {
      setStewardId(selectedMembers[0]!.agent_id)
    }
  }, [selectedMembers, stewardId])

  const toggleMember = (agentId: string) => {
    setSelectedIds((prev) => {
      if (prev.includes(agentId)) {
        if (prev.length <= 1) return prev // Keep at least 1 participant
        return prev.filter((id) => id !== agentId)
      }
      return [...prev, agentId]
    })
  }

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault()
    const cleanTitle = title.trim()
    if (!cleanTitle) {
      setError('请填写作战室名称')
      return
    }
    if (selectedMembers.length === 0) {
      setError('请至少选择一位协作成员')
      return
    }

    const parsedBudget = Number.parseInt(wakeBudget, 10)
    const cleanBudget = Number.isFinite(parsedBudget) ? Math.max(0, Math.min(500, parsedBudget)) : 5
    const parsedMatter = matterId ? Number.parseInt(matterId, 10) : NaN

    setSubmitting(true)
    setError(null)
    try {
      const res = await conn.request('POST', '/api/v1/rooms', {
        body: {
          title: cleanTitle,
          ...(goal.trim() ? { goal: goal.trim() } : {}),
          ...(Number.isInteger(parsedMatter) && parsedMatter > 0 ? { matter_id: parsedMatter } : {}),
          ...(repo.trim() ? { repo: repo.trim() } : {}),
          ...(nodeId.trim() ? { node_id: nodeId.trim() } : {}),
          steward_id: stewardId || selectedMembers[0]!.agent_id,
          wake_budget: cleanBudget,
          participants: selectedMembers,
        },
      })
      if (res.status < 200 || res.status >= 300) {
        const msg = (res.body as { error?: string } | null)?.error
        setError(msg ? `创建失败（${res.status}）：${msg}` : `创建失败（${res.status}）`)
        return
      }
      const parsed = RoomRes.safeParse(res.body)
      if (!parsed.success) {
        setError('主节点返回的作战室数据结构无效')
        return
      }
      toast.success(`已组建作战室「${parsed.data.room.title}」`)
      onCreated(parsed.data.room)
      onClose()
    } catch (err) {
      setError(err instanceof Error ? err.message : '网络中断，未能创建作战室')
    } finally {
      setSubmitting(false)
    }
  }

  return (
    <ModalSheet
      open={open}
      onClose={onClose}
      title="新建多 Agent 协同作战室"
      subtitle="严格工作域协作 · 个人 self/ 与私密账本绝不进入作战室"
      width="620px"
    >
      <form data-testid="create-room-form" onSubmit={(e) => void handleSubmit(e)} className="flex flex-col gap-4">
        {/* Title */}
        <label className="flex flex-col gap-1.5">
          <span className="text-xs font-medium text-[var(--ink-primary)]">
            作战室名称 <span className="text-[var(--status-danger)]">*</span>
          </span>
          <input
            type="text"
            required
            autoFocus
            data-testid="create-room-title"
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            placeholder="例如：支付回调重构攻坚、Q2 发布前压测联调"
            className="w-full px-3 py-2 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] focus:border-[var(--accent)] text-sm text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)]"
          />
        </label>

        {/* Goal */}
        <label className="flex flex-col gap-1.5">
          <span className="text-xs font-medium text-[var(--ink-primary)]">协同目标与验收标准（选填）</span>
          <textarea
            rows={2}
            data-testid="create-room-goal"
            value={goal}
            onChange={(e) => setGoal(e.target.value)}
            placeholder="描述要解决的问题、约束边界或完成标志，所有加入的 Agent 都会同步看到…"
            className="w-full px-3 py-2 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] focus:border-[var(--accent)] text-[13px] leading-relaxed text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)]"
          />
        </label>

        {/* Matter + Repo */}
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <div className="flex flex-col gap-1.5">
            <span className="text-xs font-medium text-[var(--ink-primary)]">关联工作主线（选填）</span>
            <SelectField
              value={matterId}
              onChange={setMatterId}
              ariaLabel="关联工作事项"
            >
              <option value="">不绑定特定事项</option>
              {workMatters.map((m) => (
                <option key={m.id} value={m.id}>
                  {m.title || `事项 #${m.id}`}
                </option>
              ))}
            </SelectField>
          </div>

          <label className="flex flex-col gap-1.5">
            <span className="text-xs font-medium text-[var(--ink-primary)]">代码仓库路径（选填）</span>
            <input
              type="text"
              data-testid="create-room-repo"
              value={repo}
              onChange={(e) => setRepo(e.target.value)}
              placeholder="例如：/srv/repos/app 或 org/repo"
              className="w-full px-3 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] focus:border-[var(--accent)] font-mono text-[12.5px] text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)]"
            />
          </label>
        </div>

        {/* Initial Participants Picker */}
        <div className="flex flex-col gap-2">
          <div className="flex items-center justify-between gap-2">
            <span className="text-xs font-medium text-[var(--ink-primary)] inline-flex items-center gap-1.5">
              <Users size={13} className="text-[var(--accent)]" />
              <span>选择初始协作成员（已选 {selectedMembers.length}）</span>
            </span>
            <span className="text-[11px] text-[var(--ink-tertiary)]">创建后仍可随时增减</span>
          </div>

          <div
            data-testid="create-room-participants"
            className="grid grid-cols-1 sm:grid-cols-2 gap-2 max-h-[210px] overflow-y-auto p-0.5"
          >
            {allCandidates.map((cand) => {
              const checked = selectedIds.includes(cand.agent_id)
              const tone = participantToneFor(cand.agent_id)
              return (
                <button
                  key={cand.agent_id}
                  type="button"
                  data-testid={`create-room-member-${cand.agent_id}`}
                  aria-pressed={checked}
                  onClick={() => toggleMember(cand.agent_id)}
                  className={`p-2.5 rounded-[var(--r-inset)] border text-left flex items-center gap-2.5 transition-colors ${
                    checked
                      ? 'border-[var(--accent)]/55 bg-[var(--accent-soft)]/60'
                      : 'border-[var(--border-subtle)] bg-[var(--bg-surface)] hover:border-[var(--border-strong)]'
                  }`}
                >
                  <div
                    className={`w-6 h-6 rounded-[var(--r-micro)] border flex items-center justify-center text-[11px] font-semibold shrink-0 ${tone.bg} ${tone.fg} ${tone.border}`}
                  >
                    {(cand.label[0] || '?').toUpperCase()}
                  </div>
                  <div className="min-w-0 flex-1">
                    <div className="text-xs font-medium text-[var(--ink-primary)] truncate">{cand.label}</div>
                    <div className="text-[11px] text-[var(--ink-tertiary)] truncate">
                      {participantKindLabel(cand.kind)}
                      {cand.node_id ? ` · ${cand.node_id}` : ''}
                    </div>
                  </div>
                  <span
                    className={`w-4 h-4 rounded-full border flex items-center justify-center shrink-0 ${
                      checked
                        ? 'bg-[var(--accent)] border-[var(--accent)] text-[var(--accent-ink)]'
                        : 'border-[var(--border-strong)]'
                    }`}
                  >
                    {checked ? <Icon name="check" size={10} strokeWidth={2.5} /> : null}
                  </span>
                </button>
              )
            })}
          </div>
        </div>

        {/* Steward & Wake Budget */}
        <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
          <div className="sm:col-span-2 flex flex-col gap-1.5">
            <span className="text-xs font-medium text-[var(--ink-primary)] inline-flex items-center gap-1">
              <Crown size={12} className="text-[var(--accent)]" />
              <span>默认协调官（Steward）</span>
            </span>
            <SelectField
              value={stewardId}
              onChange={setStewardId}
              ariaLabel="选择默认 Steward"
            >
              {selectedMembers.map((m) => (
                <option key={m.agent_id} value={m.agent_id}>
                  {m.label}（{participantKindLabel(m.kind)}）
                </option>
              ))}
            </SelectField>
          </div>

          <label className="flex flex-col gap-1.5">
            <span className="text-xs font-medium text-[var(--ink-primary)]">唤醒配额上限</span>
            <input
              type="number"
              min={0}
              max={500}
              data-testid="create-room-budget"
              value={wakeBudget}
              onChange={(e) => setWakeBudget(e.target.value)}
              className="w-full px-3 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] focus:border-[var(--accent)] font-mono text-[13px] ut-num text-[var(--ink-primary)]"
            />
          </label>
        </div>

        {onlineNodes.length > 0 ? (
          <div className="flex flex-col gap-1.5">
            <span className="text-xs font-medium text-[var(--ink-primary)]">默认执行节点（选填）</span>
            <SelectField value={nodeId} onChange={setNodeId} ariaLabel="默认执行节点">
              <option value="">自动路由</option>
              {onlineNodes.map((n) => (
                <option key={n.id} value={n.id}>
                  {n.name || n.id}
                </option>
              ))}
            </SelectField>
          </div>
        ) : null}

        {error ? (
          <div
            data-testid="create-room-error"
            className="p-2.5 rounded-[var(--r-inset)] border border-[var(--status-danger)]/25 bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)]"
          >
            {error}
          </div>
        ) : null}

        <div className="pt-2 border-t border-[var(--border-subtle)] flex items-center justify-between gap-3">
          <span className="text-[11px] text-[var(--ink-tertiary)]">
            未显式 @ 提及时，消息默认唤醒 Steward 统筹分工
          </span>
          <div className="flex items-center gap-2 shrink-0">
            <button type="button" onClick={onClose} disabled={submitting} className="ut-btn-ghost px-3 py-1.5 text-xs">
              取消
            </button>
            <button
              type="submit"
              data-testid="create-room-submit"
              disabled={submitting || !title.trim()}
              className="ut-btn-primary px-4 py-1.5 text-xs font-medium"
            >
              {submitting ? '组建中…' : '创建作战室'}
            </button>
          </div>
        </div>
      </form>
    </ModalSheet>
  )
}
