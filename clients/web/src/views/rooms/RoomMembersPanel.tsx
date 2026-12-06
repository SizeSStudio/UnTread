// Right-hand participants, Steward, Wake Budget, and linked Tasks panel for Multi-Agent War Rooms.
// Strictly work-domain collaboration: shows Main Agent, work Specialists, and online Node Agents.
import { Crown, Users } from 'lucide-react'
import { useMemo, useState } from 'react'
import type { FormPayload } from '../../../../../protocol/api/config-form.ts'
import type { Node, Task } from '../../../../../protocol/api/entities.ts'
import {
  RoomMemberRemoveRes,
  RoomMemberRes,
  RoomRes,
  type Room,
  type RoomMemberInput,
  type RoomParticipant,
} from '../../../../../protocol/api/rooms.ts'
import { StatusPill, toast } from '../../components/ui.tsx'
import {
  discoverNodeAgentCandidates,
  participantKindLabel,
  participantStatusMeta,
  participantToneFor,
} from '../../components/widgets/widget-helpers.ts'
import { conn, store } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { parseSpecialistsFromForm, type SpecialistProfile } from '../../lib/sidebar-topology.ts'
import { capsuleStage } from '../../lib/task-capsule.ts'
import { useHubGet, type InspectorSelection } from '../../lib/workbench.ts'
import { useList } from '../../store/hooks.ts'

export type RoomMembersPanelProps = {
  room: Room
  /** Optional pre-loaded tasks; falls back to live store task list filtered by room_id. */
  tasks?: readonly Task[]
  /** Optional pre-loaded specialists; falls back to fetching specialists.yaml/form. */
  specialists?: readonly SpecialistProfile[]
  /** Optional pre-loaded nodes; falls back to live store node list. */
  nodes?: readonly Node[]
  onRoomUpdated: (room: Room) => void
  onSelect?: (sel: InspectorSelection) => void
  onMentionMember?: (participant: RoomParticipant) => void
  onClose?: () => void
}

const BUDGET_PRESETS = [3, 5, 10] as const

export function RoomMembersPanel({
  room,
  tasks: propTasks,
  specialists: propSpecialists,
  nodes: propNodes,
  onRoomUpdated,
  onSelect,
  onMentionMember,
  onClose,
}: RoomMembersPanelProps) {
  const storeTasks = useList(store, 'task')
  const storeNodes = useList(store, 'node')
  const { data: specForm } = useHubGet<FormPayload>(
    propSpecialists ? null : '/api/v1/config/specialists.yaml/form',
  )

  const specialists = useMemo(
    () => propSpecialists ?? parseSpecialistsFromForm(specForm),
    [propSpecialists, specForm],
  )
  const nodes = useMemo(
    () => propNodes ?? storeNodes.map((r) => r.data),
    [propNodes, storeNodes],
  )
  const linkedTasks = useMemo(() => {
    const all = propTasks ?? storeTasks.map((r) => r.data)
    return all
      .filter((t) => t.room_id === room.id)
      .sort((a, b) => (b.last_output_at ?? b.ts) - (a.last_output_at ?? a.ts))
  }, [propTasks, storeTasks, room.id])

  const [addingOpen, setAddingOpen] = useState(false)
  const [busyKey, setBusyKey] = useState<string | null>(null)
  const [customId, setCustomId] = useState('')
  const [customLabel, setCustomLabel] = useState('')
  const [customKind, setCustomKind] = useState<RoomParticipant['kind']>('node_agent')
  const [err, setErr] = useState<string | null>(null)

  const isArchived = room.status === 'archived'
  const existingIds = useMemo(
    () => new Set(room.participants.map((p) => p.agent_id)),
    [room.participants],
  )

  const addableCandidates = useMemo<RoomMemberInput[]>(() => {
    const list: RoomMemberInput[] = []
    if (!existingIds.has('main')) {
      list.push({ agent_id: 'main', kind: 'main', label: '主 Agent' })
    }
    for (const sp of specialists) {
      if (!sp.enabled || sp.domain === 'personal') continue
      const agentId = `specialist:${sp.id}`
      if (existingIds.has(agentId) || existingIds.has(sp.id)) continue
      list.push({
        agent_id: agentId,
        kind: 'specialist',
        label: sp.name,
        specialist_id: sp.id,
      })
    }
    for (const na of discoverNodeAgentCandidates(nodes)) {
      if (!existingIds.has(na.agent_id)) list.push(na)
    }
    return list
  }, [existingIds, specialists, nodes])

  const handleAddMember = async (input: RoomMemberInput) => {
    if (busyKey || isArchived) return
    setBusyKey(`add:${input.agent_id}`)
    setErr(null)
    try {
      const res = await conn.request('POST', `/api/v1/rooms/${encodeURIComponent(room.id)}/members`, {
        body: input,
      })
      if (res.status < 200 || res.status >= 300) {
        const msg = (res.body as { error?: string } | null)?.error
        setErr(msg || `添加成员失败（${res.status}）`)
        return
      }
      const parsed = RoomMemberRes.safeParse(res.body)
      if (parsed.success) {
        onRoomUpdated(parsed.data.room)
        toast.success(`已邀请 ${input.label} 加入作战室`)
      }
    } catch (e) {
      setErr(e instanceof Error ? e.message : '添加成员失败')
    } finally {
      setBusyKey(null)
    }
  }

  const handleRemoveMember = async (participant: RoomParticipant) => {
    if (busyKey || isArchived || room.participants.length <= 1) return
    setBusyKey(`rm:${participant.agent_id}`)
    setErr(null)
    try {
      const res = await conn.request(
        'DELETE',
        `/api/v1/rooms/${encodeURIComponent(room.id)}/members/${encodeURIComponent(participant.agent_id)}`,
      )
      if (res.status < 200 || res.status >= 300) {
        const msg = (res.body as { error?: string } | null)?.error
        setErr(msg || `移除成员失败（${res.status}）`)
        return
      }
      const parsed = RoomMemberRemoveRes.safeParse(res.body)
      if (parsed.success) {
        onRoomUpdated(parsed.data.room)
        toast.message(`已将 ${participant.label} 移出作战室`)
      }
    } catch (e) {
      setErr(e instanceof Error ? e.message : '移除成员失败')
    } finally {
      setBusyKey(null)
    }
  }

  const handleSetSteward = async (agentId: string, label: string) => {
    if (busyKey || isArchived || agentId === room.steward_id) return
    setBusyKey(`steward:${agentId}`)
    setErr(null)
    try {
      const res = await conn.request('PATCH', `/api/v1/rooms/${encodeURIComponent(room.id)}`, {
        body: { steward_id: agentId },
      })
      if (res.status < 200 || res.status >= 300) {
        const msg = (res.body as { error?: string } | null)?.error
        setErr(msg || `切换 Steward 失败（${res.status}）`)
        return
      }
      const parsed = RoomRes.safeParse(res.body)
      if (parsed.success) {
        onRoomUpdated(parsed.data.room)
        toast.success(`已将 ${label} 设为默认 Steward`)
      }
    } catch (e) {
      setErr(e instanceof Error ? e.message : '切换 Steward 失败')
    } finally {
      setBusyKey(null)
    }
  }

  const handleSetWakeBudget = async (nextBudget: number) => {
    if (busyKey || isArchived || nextBudget === room.wake_budget) return
    setBusyKey(`budget:${nextBudget}`)
    setErr(null)
    try {
      const res = await conn.request('PATCH', `/api/v1/rooms/${encodeURIComponent(room.id)}`, {
        body: { wake_budget: nextBudget },
      })
      if (res.status < 200 || res.status >= 300) {
        const msg = (res.body as { error?: string } | null)?.error
        setErr(msg || `更新唤醒配额失败（${res.status}）`)
        return
      }
      const parsed = RoomRes.safeParse(res.body)
      if (parsed.success) {
        onRoomUpdated(parsed.data.room)
      }
    } catch (e) {
      setErr(e instanceof Error ? e.message : '更新唤醒配额失败')
    } finally {
      setBusyKey(null)
    }
  }

  const handleCustomSubmit = () => {
    const id = customId.trim()
    const label = customLabel.trim() || id
    if (!id) return
    void handleAddMember({ agent_id: id, kind: customKind, label }).then(() => {
      setCustomId('')
      setCustomLabel('')
    })
  }

  return (
    <aside
      data-testid="room-members-panel"
      aria-label="作战室成员与任务"
      className="w-[300px] shrink-0 h-full flex flex-col border-l border-[var(--border-subtle)] bg-[var(--bg-rail)] overflow-hidden"
    >
      {/* Panel Header */}
      <div className="px-3.5 py-2.5 border-b border-[var(--border-subtle)] flex items-center justify-between gap-2 shrink-0">
        <div className="flex items-center gap-1.5 min-w-0">
          <Users size={14} className="text-[var(--accent)] shrink-0" />
          <span className="text-[13px] font-semibold text-[var(--ink-primary)] truncate">协作成员</span>
          <span className="px-1.5 py-0.5 rounded-full bg-[var(--bg-subtle)] text-[11px] text-[var(--ink-secondary)] ut-num">
            {room.participants.length}
          </span>
        </div>
        <div className="flex items-center gap-1 shrink-0">
          {!isArchived ? (
            <button
              type="button"
              data-testid="room-add-member-toggle"
              onClick={() => setAddingOpen((v) => !v)}
              className="ut-btn-sec px-2 py-0.5 text-xs inline-flex items-center gap-1"
            >
              <Icon name="plus" size={11} />
              <span>{addingOpen ? '收起' : '添加'}</span>
            </button>
          ) : null}
          {onClose ? (
            <button
              type="button"
              aria-label="收起成员面板"
              onClick={onClose}
              className="p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)]"
            >
              <Icon name="close" size={13} />
            </button>
          ) : null}
        </div>
      </div>

      <div className="flex-1 overflow-y-auto p-3 flex flex-col gap-3">
        {err ? (
          <div className="p-2.5 rounded-[var(--r-inset)] border border-[var(--status-danger)]/25 bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)]">
            {err}
          </div>
        ) : null}

        {/* Inline Add Member Drawer */}
        {addingOpen && !isArchived ? (
          <div
            data-testid="room-add-member-box"
            className="ut-reveal p-2.5 rounded-[var(--r-card)] border border-[var(--accent)]/30 bg-[var(--bg-surface)] flex flex-col gap-2"
          >
            <div className="text-xs font-medium text-[var(--ink-primary)]">邀请工作域 Agent / 节点执行器</div>
            {addableCandidates.length > 0 ? (
              <div className="flex flex-col gap-1 max-h-[180px] overflow-y-auto">
                {addableCandidates.map((cand) => (
                  <button
                    key={cand.agent_id}
                    type="button"
                    data-testid={`room-add-candidate-${cand.agent_id}`}
                    disabled={busyKey !== null}
                    onClick={() => void handleAddMember(cand)}
                    className="w-full px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-canvas)] hover:border-[var(--accent)]/45 hover:bg-[var(--bg-surface-hover)] text-left flex items-center justify-between gap-2 transition-colors"
                  >
                    <div className="min-w-0">
                      <div className="text-xs font-medium text-[var(--ink-primary)] truncate">{cand.label}</div>
                      <div className="text-[11px] text-[var(--ink-tertiary)] truncate">
                        {participantKindLabel(cand.kind)}
                        {cand.node_id ? ` · ${cand.node_id}` : ''}
                      </div>
                    </div>
                    <Icon name="plus" size={12} className="text-[var(--accent)] shrink-0" />
                  </button>
                ))}
              </div>
            ) : (
              <div className="text-[11px] text-[var(--ink-tertiary)]">
                所有在线工作域幕僚与节点执行器已在房间内；也可按标识手动添加：
              </div>
            )}

            <div className="pt-1.5 border-t border-[var(--border-subtle)] flex flex-col gap-1.5">
              <div className="flex gap-1.5">
                <input
                  type="text"
                  value={customId}
                  onChange={(e) => setCustomId(e.target.value)}
                  placeholder="agent_id（如 local:claude）"
                  className="flex-1 min-w-0 px-2 py-1 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-canvas)] text-xs text-[var(--ink-primary)]"
                />
                <select
                  aria-label="成员类型"
                  value={customKind}
                  onChange={(e) => setCustomKind(e.target.value as RoomParticipant['kind'])}
                  className="px-1.5 py-1 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-canvas)] text-xs text-[var(--ink-secondary)]"
                >
                  <option value="node_agent">节点</option>
                  <option value="specialist">幕僚</option>
                  <option value="main">主</option>
                </select>
              </div>
              <div className="flex gap-1.5">
                <input
                  type="text"
                  value={customLabel}
                  onChange={(e) => setCustomLabel(e.target.value)}
                  placeholder="显示名称（选填）"
                  className="flex-1 min-w-0 px-2 py-1 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-canvas)] text-xs text-[var(--ink-primary)]"
                />
                <button
                  type="button"
                  disabled={!customId.trim() || busyKey !== null}
                  onClick={handleCustomSubmit}
                  className="ut-btn-primary px-2.5 py-1 text-xs shrink-0"
                >
                  加入
                </button>
              </div>
            </div>
          </div>
        ) : null}

        {/* Participant List */}
        <div className="flex flex-col gap-2">
          {room.participants.map((p) => {
            const isSteward = p.agent_id === room.steward_id
            const tone = participantToneFor(p.agent_id)
            const status = participantStatusMeta(p.status)
            const initial = (p.label.trim()[0] || p.agent_id[0] || '?').toUpperCase()
            const canRemove = !isArchived && room.participants.length > 1

            return (
              <div
                key={p.agent_id}
                data-testid={`room-member-${p.agent_id}`}
                className="p-2.5 rounded-[var(--r-card)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] flex flex-col gap-2"
              >
                <div className="flex items-start gap-2.5 min-w-0">
                  <div
                    className={`w-7 h-7 rounded-[var(--r-inset)] border flex items-center justify-center text-xs font-semibold shrink-0 ${tone.bg} ${tone.fg} ${tone.border}`}
                  >
                    {initial}
                  </div>
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-1.5 min-w-0">
                      <button
                        type="button"
                        onClick={() => onMentionMember?.(p)}
                        title={`点击在输入框插入 @${p.label}`}
                        className="text-xs font-semibold text-[var(--ink-primary)] hover:text-[var(--accent)] truncate text-left"
                      >
                        {p.label}
                      </button>
                      {isSteward ? (
                        <span
                          data-testid={`room-steward-badge-${p.agent_id}`}
                          className="inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)] text-[10px] font-medium shrink-0"
                        >
                          <Crown size={10} />
                          <span>Steward</span>
                        </span>
                      ) : null}
                    </div>
                    <div className="mt-0.5 flex items-center gap-1.5 text-[11px] text-[var(--ink-tertiary)] flex-wrap">
                      <span>{participantKindLabel(p.kind)}</span>
                      {p.agent_type ? <span className="font-mono">· {p.agent_type}</span> : null}
                      {p.node_id ? <span className="font-mono">@{p.node_id}</span> : null}
                    </div>
                  </div>
                  <StatusPill tone={status.tone} dot>
                    {status.label}
                  </StatusPill>
                </div>

                {!isArchived ? (
                  <div className="flex items-center justify-between gap-1.5 pt-1.5 border-t border-[var(--border-subtle)]/70">
                    <span className="font-mono text-[10.5px] text-[var(--ink-tertiary)] truncate">
                      {p.agent_id}
                    </span>
                    <div className="flex items-center gap-1 shrink-0">
                      {!isSteward ? (
                        <button
                          type="button"
                          data-testid={`room-set-steward-${p.agent_id}`}
                          disabled={busyKey !== null}
                          onClick={() => void handleSetSteward(p.agent_id, p.label)}
                          className="ut-btn-ghost px-1.5 py-0.5 text-[11px]"
                        >
                          设为 Steward
                        </button>
                      ) : null}
                      {canRemove ? (
                        <button
                          type="button"
                          data-testid={`room-remove-member-${p.agent_id}`}
                          disabled={busyKey !== null}
                          onClick={() => void handleRemoveMember(p)}
                          className="ut-btn-ghost px-1.5 py-0.5 text-[11px] text-[var(--ink-tertiary)] hover:text-[var(--status-danger)]"
                          title="移出作战室"
                        >
                          移除
                        </button>
                      ) : null}
                    </div>
                  </div>
                ) : null}
              </div>
            )
          })}
        </div>

        {/* Wake Budget Guardrail */}
        <div
          data-testid="room-wake-budget-card"
          className="p-3 rounded-[var(--r-card)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] flex flex-col gap-2"
        >
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-1.5 text-xs font-medium text-[var(--ink-primary)]">
              <Icon name="shield" size={12} className="text-[var(--accent)]" />
              <span>唤醒配额（Wake Budget）</span>
            </div>
            <span
              data-testid="room-wake-budget-value"
              className="px-2 py-0.5 rounded-full bg-[var(--accent-soft)] text-[var(--accent)] font-mono text-xs font-semibold ut-num"
            >
              {room.wake_budget}
            </span>
          </div>
          <p className="text-[11px] text-[var(--ink-tertiary)] leading-relaxed m-0">
            每次发言后最多允许 Agent 间连锁唤醒 {room.wake_budget} 次，到达上限自动止步等待你拍板。
          </p>
          {!isArchived ? (
            <div className="flex items-center gap-1">
              {BUDGET_PRESETS.map((n) => (
                <button
                  key={n}
                  type="button"
                  data-testid={`room-budget-preset-${n}`}
                  disabled={busyKey !== null}
                  onClick={() => void handleSetWakeBudget(n)}
                  className={`flex-1 py-1 rounded-[var(--r-micro)] text-xs font-mono ut-num border transition-colors ${
                    room.wake_budget === n
                      ? 'bg-[var(--accent-soft)] text-[var(--accent)] border-[var(--accent)]/35 font-semibold'
                      : 'bg-[var(--bg-canvas)] text-[var(--ink-secondary)] border-[var(--border-subtle)] hover:border-[var(--border-strong)]'
                  }`}
                >
                  {n} 次
                </button>
              ))}
            </div>
          ) : null}
        </div>

        {/* Linked Tasks */}
        <div data-testid="room-linked-tasks" className="flex flex-col gap-2">
          <div className="flex items-center justify-between px-0.5">
            <span className="text-xs font-semibold text-[var(--ink-secondary)]">关联任务</span>
            <span className="text-[11px] text-[var(--ink-tertiary)] ut-num">{linkedTasks.length}</span>
          </div>
          {linkedTasks.length === 0 ? (
            <div className="p-3 rounded-[var(--r-inset)] border border-dashed border-[var(--border-subtle)] text-xs text-[var(--ink-tertiary)] leading-relaxed">
              暂无绑定到此作战室的后台任务。成员派发任务并绑定 `room_id` 后会在此联动更新。
            </div>
          ) : (
            <div className="flex flex-col gap-1.5">
              {linkedTasks.map((t) => {
                const st = capsuleStage(t)
                const pillTone =
                  st.stage === 'running'
                    ? 'accent'
                    : st.stage === 'waiting_you'
                      ? 'warn'
                      : st.stage === 'failed'
                        ? 'danger'
                        : st.stage === 'done'
                          ? 'ok'
                          : 'neutral'
                return (
                  <button
                    key={t.id}
                    type="button"
                    data-testid={`room-linked-task-${t.id}`}
                    onClick={() => onSelect?.({ kind: 'task', id: t.id })}
                    className="w-full p-2.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] hover:border-[var(--accent)]/45 hover:bg-[var(--bg-surface-hover)] text-left flex flex-col gap-1 transition-colors"
                  >
                    <div className="flex items-center justify-between gap-2">
                      <StatusPill tone={pillTone} dot={st.stage === 'running'}>
                        {st.label}
                      </StatusPill>
                      {t.agent ? (
                        <span className="font-mono text-[11px] text-[var(--ink-tertiary)] truncate">
                          {t.agent}
                        </span>
                      ) : null}
                    </div>
                    <div className="text-xs font-medium text-[var(--ink-primary)] line-clamp-2 leading-snug">
                      {t.goal}
                    </div>
                  </button>
                )
              })}
            </div>
          )}
        </div>
      </div>
    </aside>
  )
}
