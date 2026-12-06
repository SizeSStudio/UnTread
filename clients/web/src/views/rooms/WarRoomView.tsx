// Full Multi-Agent War Room collaboration view (`work` domain, v0.27).
// Features participant status header, color-tagged agent timeline, decision callout cards,
// task card links, inline Generative UI widgets, per-message AnchoredSteerPopover,
// `@` member autocomplete composer with sticky wake-target pill, and collapsible RoomMembersPanel.
import { BookmarkCheck, CornerDownRight, Crown, Users } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  RoomDetailRes,
  RoomMessageCreateRes,
  RoomMessagesRes,
  RoomRes,
  RoomsRes,
  type Room,
  type RoomMessage,
  type RoomParticipant,
} from '../../../../../protocol/api/rooms.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { parseMarkdown } from '../../../../shared/src/render/md.ts'
import { EmptyCard, FloatingPopover, StatusPill, toast } from '../../components/ui.tsx'
import { InlineWidgetFrame } from '../../components/widgets/InlineWidgetFrame.tsx'
import {
  extractFencedWidgets,
  filterRoomMentionParticipants,
  indexRoomSteerMessages,
  parseRoomMentions,
  participantKindLabel,
  participantStatusMeta,
  participantToneFor,
  resolveRoomWakeTargets,
} from '../../components/widgets/widget-helpers.ts'
import { conn, store, useConn, w5 } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import {
  applyMentionSelection,
  detectMentionTrigger,
  handleMentionKeyDown,
  type MentionTrigger,
} from '../../lib/mention.ts'
import { fmtTime, useViewing } from '../../lib/runtime.tsx'
import type { SpecialistProfile } from '../../lib/sidebar-topology.ts'
import { capsuleStage } from '../../lib/task-capsule.ts'
import { defaultWarRoomMembersOpen, type InspectorSelection } from '../../lib/workbench.ts'
import { Markdown } from '../../render/Markdown.tsx'
import { useList } from '../../store/hooks.ts'
import { AnchoredSteerPopover } from './AnchoredSteerPopover.tsx'
import { CreateRoomModal } from './CreateRoomModal.tsx'
import { RoomMembersPanel } from './RoomMembersPanel.tsx'

export { AnchoredSteerPopover, CreateRoomModal, RoomMembersPanel }
export {
  filterRoomMentionParticipants,
  indexRoomSteerMessages,
  parseRoomMentions,
  participantToneFor,
  resolveRoomWakeTargets,
}

export type WarRoomViewProps = {
  roomId: string | null
  /** Optional back handler (e.g. return to WorkView or rooms list). */
  onBack?: () => void
  /** Open a task, matter, or artifact inside the Workbench right-hand InspectorPane. */
  onSelect?: (sel: InspectorSelection) => void
  /** Optional room switcher callback when a new room is created or chosen from empty state. */
  onSelectRoom?: (roomId: string) => void
  /** Optional pre-loaded specialists (falls back to fetching specialists.yaml/form). */
  specialists?: readonly SpecialistProfile[]
  /** Optional hint whether the Workbench right Inspector is currently open (collapses members rail by default). */
  inspectorOpen?: boolean
}

const POLL_ACTIVE_MS = 2_500
const POLL_IDLE_MS = 6_000

function mergeMessages(prev: readonly RoomMessage[], incoming: readonly RoomMessage[]): RoomMessage[] {
  if (incoming.length === 0) return [...prev]
  const byId = new Map<string, RoomMessage>()
  for (const m of prev) byId.set(m.id, m)
  for (const m of incoming) byId.set(m.id, m)
  return [...byId.values()].sort((a, b) => (a.seq !== b.seq ? a.seq - b.seq : a.ts - b.ts))
}

function readInitialMembersOpen(inspectorOpenProp: boolean | undefined): boolean {
  let persistedInspectorRaw: string | null = null
  try {
    persistedInspectorRaw = typeof localStorage !== 'undefined' ? localStorage.getItem('ut.inspectorOpen') : null
  } catch {
    persistedInspectorRaw = null
  }
  const hasInspectorDom =
    typeof document !== 'undefined' && Boolean(document.querySelector('[data-testid="inspector-pane"]'))
  return defaultWarRoomMembersOpen({
    inspectorOpenProp,
    hasInspectorDom,
    persistedInspectorRaw,
  })
}

export function WarRoomView({
  roomId,
  onBack,
  onSelect,
  onSelectRoom,
  specialists,
  inspectorOpen,
}: WarRoomViewProps) {
  useViewing(roomId ? `room:${roomId}` : 'rooms')
  const connState = useConn()
  const matterRecs = useList(store, 'matter')
  const taskRecs = useList(store, 'task')

  const [room, setRoom] = useState<Room | null>(null)
  const [roomsList, setRoomsList] = useState<Room[]>([])
  const [messages, setMessages] = useState<RoomMessage[]>([])
  const [nextBeforeSeq, setNextBeforeSeq] = useState<number | null>(null)
  const [loading, setLoading] = useState(false)
  const [loadingOlder, setLoadingOlder] = useState(false)
  const [loadErr, setLoadErr] = useState<string | null>(null)

  const [membersOpen, setMembersOpen] = useState(() => readInitialMembersOpen(inspectorOpen))
  const [createOpen, setCreateOpen] = useState(false)
  const [steeringMsgId, setSteeringMsgId] = useState<string | null>(null)
  const [editingTitle, setEditingTitle] = useState(false)
  const [titleDraft, setTitleDraft] = useState('')

  // Composer state
  const [draft, setDraft] = useState('')
  const [isDecision, setIsDecision] = useState(false)
  const [sending, setSending] = useState(false)
  const [sendErr, setSendErr] = useState<string | null>(null)
  const [mentionTrigger, setMentionTrigger] = useState<MentionTrigger | null>(null)
  const [mentionIdx, setMentionIdx] = useState(0)
  const [atBottom, setAtBottom] = useState(true)
  const [unreadBelowCount, setUnreadBelowCount] = useState(0)

  const isComposingRef = useRef(false)
  const taRef = useRef<HTMLTextAreaElement>(null)
  const composerBoxRef = useRef<HTMLDivElement>(null)
  const scrollRef = useRef<HTMLDivElement>(null)
  const lastSeqRef = useRef(0)
  const roomIdRef = useRef(roomId)
  roomIdRef.current = roomId
  const optSeqRef = useRef(0)
  const atBottomRef = useRef(atBottom)
  atBottomRef.current = atBottom

  const mattersById = useMemo(
    () => new Map(matterRecs.map((r) => [r.data.id, r.data])),
    [matterRecs],
  )
  const tasksById = useMemo(
    () => new Map(taskRecs.map((r) => [r.data.id, r.data])),
    [taskRecs],
  )

  const scrollToBottom = useCallback((smooth = false) => {
    const el = scrollRef.current
    if (!el) return
    el.scrollTo({ top: el.scrollHeight, behavior: smooth ? 'smooth' : 'auto' })
    setAtBottom(true)
    setUnreadBelowCount(0)
  }, [])

  // Fetch room list when no specific roomId is active.
  const fetchRoomsList = useCallback(async () => {
    if (connState.s !== 'live') return
    setLoading(true)
    setLoadErr(null)
    try {
      const res = await conn.request('GET', '/api/v1/rooms', { query: { status: 'active' } })
      if (roomIdRef.current !== null) return
      if (res.status >= 200 && res.status < 300) {
        const parsed = RoomsRes.safeParse(res.body)
        if (parsed.success) setRoomsList(parsed.data.rooms)
      } else if (res.status === 404 || res.status === 501) {
        setLoadErr('当前主节点尚未启用多 Agent 协同作战室接口（需升级至 v0.27+）')
      } else {
        const msg = (res.body as { error?: string } | null)?.error
        setLoadErr(msg || `加载作战室列表失败（${res.status}）`)
      }
    } catch (e) {
      if (roomIdRef.current === null) setLoadErr(e instanceof Error ? e.message : '连接中断')
    } finally {
      setLoading(false)
    }
  }, [connState.s])

  // Fetch single room + recent transcript.
  const fetchRoomDetail = useCallback(
    async (opts?: { silent?: boolean }) => {
      const targetId = roomId
      if (!targetId || connState.s !== 'live') return
      if (!opts?.silent) {
        setLoading(true)
        setLoadErr(null)
      }
      try {
        const res = await conn.request('GET', `/api/v1/rooms/${encodeURIComponent(targetId)}`)
        if (roomIdRef.current !== targetId) return
        if (res.status >= 200 && res.status < 300) {
          const parsed = RoomDetailRes.safeParse(res.body)
          if (parsed.success) {
            setRoom(parsed.data.room)
            if (parsed.data.messages) {
              setMessages((prev) => {
                const merged = mergeMessages(prev, parsed.data.messages!)
                const maxSeq = merged.reduce((mx, m) => (m.id.startsWith('opt:') ? mx : Math.max(mx, m.seq)), 0)
                lastSeqRef.current = Math.max(lastSeqRef.current, maxSeq)
                return merged
              })
            }
          }
        } else if (!opts?.silent) {
          const msg = (res.body as { error?: string } | null)?.error
          setLoadErr(
            res.status === 404
              ? '未找到该作战室，或主节点尚未启用作战室接口'
              : msg || `加载作战室失败（${res.status}）`,
          )
        }
      } catch (e) {
        if (!opts?.silent && roomIdRef.current === targetId) {
          setLoadErr(e instanceof Error ? e.message : '连接中断')
        }
      } finally {
        if (!opts?.silent) setLoading(false)
      }
    },
    [roomId, connState.s],
  )

  const pollDeltaMessages = useCallback(async () => {
    const targetId = roomId
    if (!targetId || connState.s !== 'live') return
    try {
      const query: Record<string, string> = { limit: '100' }
      if (lastSeqRef.current > 0) query.after_seq = String(lastSeqRef.current)
      const [detailRes, msgRes] = await Promise.all([
        conn.request('GET', `/api/v1/rooms/${encodeURIComponent(targetId)}`),
        conn.request('GET', `/api/v1/rooms/${encodeURIComponent(targetId)}/messages`, { query }),
      ])
      if (roomIdRef.current !== targetId) return
      if (detailRes.status === 200) {
        const parsedDetail = RoomDetailRes.safeParse(detailRes.body)
        if (parsedDetail.success) setRoom(parsedDetail.data.room)
      }
      if (msgRes.status === 200) {
        const parsedMsgs = RoomMessagesRes.safeParse(msgRes.body)
        if (parsedMsgs.success) {
          if (parsedMsgs.data.messages.length > 0) {
            const incoming = parsedMsgs.data.messages
            setMessages((prev) => {
              const prevIds = new Set(prev.map((m) => m.id))
              const newlyAdded = incoming.filter((m) => !prevIds.has(m.id)).length
              if (newlyAdded > 0 && !atBottomRef.current) {
                setUnreadBelowCount((n) => n + newlyAdded)
              }
              const merged = mergeMessages(prev, incoming)
              const maxSeq = merged.reduce((mx, m) => (m.id.startsWith('opt:') ? mx : Math.max(mx, m.seq)), 0)
              lastSeqRef.current = Math.max(lastSeqRef.current, maxSeq)
              return merged
            })
          }
          if (lastSeqRef.current === 0 && parsedMsgs.data.next_before_seq != null) {
            setNextBeforeSeq(parsedMsgs.data.next_before_seq)
          }
        }
      }
    } catch {
      // Ignore transient poll errors; next tick retries cleanly.
    }
  }, [roomId, connState.s])

  // Reset room state ONLY when switching roomId (never wipe messages on transient connState.s reconnects!).
  useEffect(() => {
    setSteeringMsgId(null)
    setEditingTitle(false)
    setSendErr(null)
    setLoadErr(null)
    setNextBeforeSeq(null)
    setAtBottom(true)
    setUnreadBelowCount(0)
    lastSeqRef.current = 0
    setRoom(null)
    setMessages([])
  }, [roomId])

  // Fetch initial detail or quietly delta-sync on reconnect when connection is live.
  useEffect(() => {
    if (connState.s !== 'live') return
    if (!roomId) {
      void fetchRoomsList()
      return
    }
    if (lastSeqRef.current === 0) {
      void fetchRoomDetail().then(() => {
        void pollDeltaMessages()
      })
    } else {
      void pollDeltaMessages()
    }
  }, [roomId, connState.s, fetchRoomsList, fetchRoomDetail, pollDeltaMessages])

  const hasActiveActivity = useMemo(() => {
    if (!room) return false
    if (room.participants.some((p) => p.status === 'working' || p.status === 'waiting')) return true
    return messages.some((m) => m.status === 'working' || m.status === 'queued')
  }, [room, messages])

  // Adaptive background polling (faster while agents are actively working, slower when idle).
  useEffect(() => {
    if (!roomId || connState.s !== 'live') return
    const intervalMs = hasActiveActivity ? POLL_ACTIVE_MS : POLL_IDLE_MS
    const timer = window.setInterval(() => {
      if (typeof document !== 'undefined' && document.hidden) return
      void pollDeltaMessages()
    }, intervalMs)
    return () => window.clearInterval(timer)
  }, [roomId, connState.s, hasActiveActivity, pollDeltaMessages])

  // Stick to bottom as new messages arrive or the latest agent message grows while reader hasn't scrolled up.
  const lastMsg = messages[messages.length - 1]
  const tailStickSig = lastMsg ? `${messages.length}:${lastMsg.id}:${lastMsg.text.length}:${lastMsg.status}` : '0'
  useEffect(() => {
    if (atBottom && messages.length > 0) {
      scrollToBottom(false)
    }
  }, [tailStickSig, atBottom, messages.length, scrollToBottom])

  const handleLoadOlder = async () => {
    if (!roomId || nextBeforeSeq == null || loadingOlder) return
    const el = scrollRef.current
    const prevScrollHeight = el?.scrollHeight ?? 0
    const prevScrollTop = el?.scrollTop ?? 0
    setLoadingOlder(true)
    try {
      const res = await conn.request('GET', `/api/v1/rooms/${encodeURIComponent(roomId)}/messages`, {
        query: { before_seq: String(nextBeforeSeq), limit: '50' },
      })
      if (res.status === 200) {
        const parsed = RoomMessagesRes.safeParse(res.body)
        if (parsed.success) {
          setMessages((prev) => mergeMessages(parsed.data.messages, prev))
          setNextBeforeSeq(parsed.data.next_before_seq ?? null)
          if (el) {
            window.requestAnimationFrame(() => {
              const cur = scrollRef.current
              if (!cur) return
              const delta = cur.scrollHeight - prevScrollHeight
              if (delta > 0) cur.scrollTop = prevScrollTop + delta
            })
          }
        }
      }
    } finally {
      setLoadingOlder(false)
    }
  }

  const participantsById = useMemo(
    () => new Map((room?.participants ?? []).map((p) => [p.agent_id, p])),
    [room?.participants],
  )
  const steward = room ? participantsById.get(room.steward_id) ?? null : null
  const boundMatter = room?.matter_id != null ? mattersById.get(String(room.matter_id)) ?? null : null

  const { rows: timelineRows, steersByAnchor } = useMemo(
    () => indexRoomSteerMessages(messages),
    [messages],
  )

  const mentionCandidates = useMemo(
    () =>
      mentionTrigger && room
        ? filterRoomMentionParticipants(room.participants, mentionTrigger.query)
        : [],
    [mentionTrigger, room],
  )

  const wakePreview = useMemo(
    () =>
      room
        ? resolveRoomWakeTargets(draft, room)
        : { targets: [] as RoomParticipant[], reason: 'none' as const },
    [draft, room],
  )

  const insertMentionIntoDraft = useCallback((participant: RoomParticipant) => {
    const ta = taRef.current
    if (!ta) {
      setDraft((prev) => `${prev}${prev && !prev.endsWith(' ') ? ' ' : ''}@${participant.label} `)
      return
    }
    const start = ta.selectionStart ?? draft.length
    const end = ta.selectionEnd ?? draft.length
    const trigger = detectMentionTrigger(draft, start, end)
    let nextText: string
    let nextCursor: number
    if (trigger) {
      const applied = applyMentionSelection(draft, trigger, { label: participant.label })
      nextText = applied.text
      nextCursor = applied.cursor
    } else {
      const before = draft.slice(0, start)
      const after = draft.slice(end)
      const needLeadSpace = before.length > 0 && !/\s$/.test(before)
      const insert = `${needLeadSpace ? ' ' : ''}@${participant.label} `
      nextText = `${before}${insert}${after}`
      nextCursor = before.length + insert.length
    }
    setDraft(nextText)
    setMentionTrigger(null)
    setMentionIdx(0)
    window.requestAnimationFrame(() => {
      const el = taRef.current
      if (!el) return
      el.focus()
      el.setSelectionRange(nextCursor, nextCursor)
    })
  }, [draft])

  const prefillPromptFromWidget = useCallback((promptText: string) => {
    setDraft(promptText)
    window.requestAnimationFrame(() => {
      const el = taRef.current
      if (!el) return
      el.focus()
      const end = promptText.length
      el.setSelectionRange(end, end)
    })
  }, [])

  const syncMentionTrigger = (value: string, cursorStart: number, cursorEnd: number) => {
    const trig = detectMentionTrigger(value, cursorStart, cursorEnd)
    setMentionTrigger(trig)
    setMentionIdx(0)
  }

  const handleSaveTitle = async () => {
    if (!room) return
    const nextTitle = titleDraft.trim()
    setEditingTitle(false)
    if (!nextTitle || nextTitle === room.title) return
    const prevTitle = room.title
    const targetRoomId = room.id
    setRoom((cur) => (cur && cur.id === targetRoomId ? { ...cur, title: nextTitle } : cur))
    const res = await w5.patchRoom(targetRoomId, { title: nextTitle })
    if (res.ok) {
      const parsed = RoomRes.safeParse(res.body)
      if (parsed.success) setRoom(parsed.data.room)
    } else {
      setRoom((cur) => (cur && cur.id === targetRoomId ? { ...cur, title: prevTitle } : cur))
      toast.error(res.error || `重命名作战室失败（${res.status}）`)
    }
  }

  const handleSendMessage = async () => {
    if (!room || sending || room.status === 'archived') return
    const trimmed = draft.trim()
    if (!trimmed) return

    const targetRoomId = room.id
    const mentions = parseRoomMentions(trimmed, room.participants)
    const kind = isDecision ? 'decision' : mentions.length > 0 ? 'mention' : 'message'
    const optId = `opt:${Date.now().toString(36)}:${++optSeqRef.current}`
    const optimisticMsg: RoomMessage = {
      id: optId,
      room_id: targetRoomId,
      seq: lastSeqRef.current + 1_000_000 + optSeqRef.current,
      author_kind: 'owner',
      author_id: 'owner',
      author_label: '我',
      kind,
      text: trimmed,
      mentions,
      reply_to_id: null,
      task_id: null,
      status: 'queued',
      meta_json: null,
      ts: Date.now(),
    }

    setSending(true)
    setSendErr(null)
    setDraft('')
    setIsDecision(false)
    setMentionTrigger(null)
    setMessages((prev) => mergeMessages(prev, [optimisticMsg]))
    scrollToBottom(true)

    try {
      const res = await w5.postRoomMessage(targetRoomId, {
        text: trimmed,
        kind,
        ...(mentions.length > 0 ? { mentions } : {}),
        mode: 'queue',
      })
      if (!res.ok) {
        setMessages((prev) => prev.filter((m) => m.id !== optId))
        setDraft((cur) => (cur.trim() ? cur : trimmed))
        setSendErr(res.error || `发送失败（${res.status}）`)
        return
      }
      const parsed = RoomMessageCreateRes.safeParse(res.body)
      if (parsed.success) {
        setMessages((prev) => {
          const withoutOpt = prev.filter((m) => m.id !== optId)
          const merged = mergeMessages(withoutOpt, [parsed.data.message])
          lastSeqRef.current = Math.max(lastSeqRef.current, parsed.data.message.seq)
          return merged
        })
        if (parsed.data.woken && parsed.data.woken.length > 0) {
          const labels = parsed.data.woken.map((id) => participantsById.get(id)?.label ?? id)
          toast.message(`已唤醒 ${labels.join('、')}`)
        }
      } else {
        setMessages((prev) => prev.filter((m) => m.id !== optId))
      }
      scrollToBottom(true)
      window.setTimeout(() => void pollDeltaMessages(), 650)
    } catch (e) {
      setMessages((prev) => prev.filter((m) => m.id !== optId))
      setDraft((cur) => (cur.trim() ? cur : trimmed))
      setSendErr(e instanceof Error ? e.message : '网络中断，未能发送')
    } finally {
      setSending(false)
    }
  }

  // Empty / Rooms Directory Launcher Mode (when no roomId selected)
  if (!roomId) {
    return (
      <div data-testid="war-room-directory" className="h-full flex flex-col overflow-hidden bg-[var(--bg-canvas)]">
        <div className="px-6 pt-5 pb-3 border-b border-[var(--border-subtle)] flex items-center justify-between gap-3">
          <div>
            <h1 className="text-[18px] font-semibold tracking-tight text-[var(--ink-primary)]">多 Agent 协同作战室</h1>
            <p className="text-xs text-[var(--ink-tertiary)] mt-0.5">
              工作域多人并行攻坚空间 · 严格隔离个人 self/，支持 @定向唤醒、防循环配额与精准插话
            </p>
          </div>
          <button
            type="button"
            data-testid="war-room-new-btn"
            onClick={() => setCreateOpen(true)}
            className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium inline-flex items-center gap-1.5 shrink-0"
          >
            <Icon name="plus" size={13} />
            <span>新建作战室</span>
          </button>
        </div>

        <div className="flex-1 overflow-y-auto px-6 py-5">
          <div className="max-w-[880px] flex flex-col gap-3">
            {loadErr ? (
              <div className="p-3.5 rounded-[var(--r-card)] border border-[var(--status-warn)]/30 bg-[var(--status-pending-bg)] text-xs text-[var(--ink-primary)]">
                {loadErr}
              </div>
            ) : loading ? (
              <div className="py-12 flex items-center justify-center gap-2 text-xs text-[var(--ink-tertiary)]">
                <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
                <span>正在加载作战室…</span>
              </div>
            ) : roomsList.length === 0 ? (
              <EmptyCard
                icon="work"
                title="还没有进行中的协同作战室"
                description="把主 Agent、专项幕僚和节点上的 Claude Code / Codex / Antigravity 拉到同一个工作房间里，按 @提及 并行推进。"
                action={
                  <button
                    type="button"
                    onClick={() => setCreateOpen(true)}
                    className="ut-btn-primary px-4 py-1.5 text-xs font-medium inline-flex items-center gap-1.5"
                  >
                    <Icon name="plus" size={13} />
                    <span>组建第一个作战室</span>
                  </button>
                }
              />
            ) : (
              roomsList.map((r) => (
                <button
                  key={r.id}
                  type="button"
                  data-testid={`war-room-card-${r.id}`}
                  onClick={() => onSelectRoom?.(r.id)}
                  className="ut-card ut-card-hover p-4 text-left flex flex-col gap-2"
                >
                  <div className="flex items-start justify-between gap-3">
                    <div className="min-w-0">
                      <div className="text-sm font-semibold text-[var(--ink-primary)] truncate">{r.title}</div>
                      {r.goal ? (
                        <div className="text-xs text-[var(--ink-secondary)] mt-0.5 line-clamp-2 leading-relaxed">
                          {r.goal}
                        </div>
                      ) : null}
                    </div>
                    <span className="text-xs text-[var(--ink-tertiary)] ut-num shrink-0">
                      {fmtTime(r.updated_at)}
                    </span>
                  </div>
                  <div className="flex items-center gap-1.5 flex-wrap">
                    {r.participants.map((p) => {
                      const t = participantToneFor(p.agent_id)
                      return (
                        <span
                          key={p.agent_id}
                          className={`inline-flex items-center gap-1 px-2 py-0.5 rounded-full border text-[11px] ${t.bg} ${t.fg} ${t.border}`}
                        >
                          <span className={`w-1.5 h-1.5 rounded-full ${t.dot} ${p.status === 'working' ? 'ut-status-pulse' : ''}`} />
                          <span>{p.label}</span>
                        </span>
                      )
                    })}
                  </div>
                </button>
              ))
            )}
          </div>
        </div>

        <CreateRoomModal
          open={createOpen}
          onClose={() => setCreateOpen(false)}
          specialists={specialists}
          onCreated={(created) => {
            setRoomsList((prev) => [created, ...prev])
            onSelectRoom?.(created.id)
          }}
        />
      </div>
    )
  }

  return (
    <div data-testid="war-room-view" className="h-full flex flex-col overflow-hidden bg-[var(--bg-canvas)]">
      {/* Room Header */}
      <header
        data-testid="war-room-header"
        className="shrink-0 px-5 py-3 border-b border-[var(--border-subtle)] bg-[var(--bg-canvas)] flex flex-col gap-2"
      >
        <div className="flex items-start justify-between gap-3">
          <div className="flex items-start gap-2.5 min-w-0 flex-1">
            {onBack ? (
              <button
                type="button"
                data-testid="war-room-back-btn"
                onClick={onBack}
                className="mt-0.5 p-1.5 rounded-[var(--r-inset)] text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] shrink-0"
                title="返回"
              >
                <Icon name="chevron" size={14} className="rotate-180" />
              </button>
            ) : null}
            <div className="min-w-0 flex-1">
              <div className="flex items-center gap-2 flex-wrap">
                {editingTitle && room ? (
                  <div className="flex items-center gap-1.5">
                    <input
                      type="text"
                      autoFocus
                      value={titleDraft}
                      onChange={(e) => setTitleDraft(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) void handleSaveTitle()
                        else if (e.key === 'Escape') {
                          e.preventDefault()
                          setEditingTitle(false)
                        }
                      }}
                      className="px-2 py-0.5 rounded-[var(--r-micro)] border border-[var(--accent)] bg-[var(--bg-surface)] text-sm font-semibold text-[var(--ink-primary)]"
                    />
                    <button
                      type="button"
                      onClick={() => void handleSaveTitle()}
                      className="ut-btn-primary px-2 py-0.5 text-xs"
                    >
                      保存
                    </button>
                  </div>
                ) : (
                  <button
                    type="button"
                    disabled={!room || room.status === 'archived'}
                    onClick={() => {
                      if (!room) return
                      setTitleDraft(room.title)
                      setEditingTitle(true)
                    }}
                    className="inline-flex items-center gap-1.5 text-left group min-w-0"
                    title="点击重命名作战室"
                  >
                    <h1
                      data-testid="war-room-title"
                      className="text-[16px] font-semibold tracking-tight text-[var(--ink-primary)] truncate"
                    >
                      {room?.title || `作战室 ${roomId.slice(0, 8)}`}
                    </h1>
                    {room && room.status !== 'archived' ? (
                      <Icon
                        name="edit"
                        size={12}
                        className="text-[var(--ink-tertiary)] opacity-0 group-hover:opacity-100 transition-opacity shrink-0"
                      />
                    ) : null}
                  </button>
                )}

                <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] text-[11px] text-[var(--ink-tertiary)] shrink-0">
                  工作域 · 隔离 self/
                </span>

                {room?.status === 'archived' ? (
                  <StatusPill tone="neutral">已归档</StatusPill>
                ) : null}

                {room?.matter_id != null ? (
                  <button
                    type="button"
                    data-testid="war-room-matter-badge"
                    onClick={() => onSelect?.({ kind: 'matter', id: String(room.matter_id) })}
                    className="inline-flex items-center gap-1 px-2 py-0.5 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] hover:border-[var(--accent)]/45 text-[11px] text-[var(--ink-secondary)] hover:text-[var(--accent)] transition-colors"
                  >
                    <Icon name="work" size={11} className="text-[var(--accent)]" />
                    <span className="truncate max-w-[180px]">
                      {boundMatter?.title || `主线 #${room.matter_id}`}
                    </span>
                  </button>
                ) : null}

                {steward ? (
                  <span
                    data-testid="war-room-steward-badge"
                    className="inline-flex items-center gap-1 px-2 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)] text-[11px] font-medium shrink-0"
                  >
                    <Crown size={11} />
                    <span>Steward: {steward.label}</span>
                  </span>
                ) : null}
              </div>

              {room?.goal ? (
                <p
                  data-testid="war-room-goal"
                  className="text-xs text-[var(--ink-secondary)] mt-1 leading-relaxed line-clamp-2 m-0"
                >
                  {room.goal}
                </p>
              ) : null}
            </div>
          </div>

          <div className="flex items-center gap-1.5 shrink-0">
            <button
              type="button"
              onClick={() => void pollDeltaMessages()}
              title="刷新作战室动态"
              className="ut-btn-ghost p-1.5"
            >
              <Icon name="refresh" size={13} />
            </button>
            <button
              type="button"
              data-testid="war-room-new-btn"
              onClick={() => setCreateOpen(true)}
              className="ut-btn-sec px-2.5 py-1 text-xs inline-flex items-center gap-1"
            >
              <Icon name="plus" size={12} />
              <span>新建</span>
            </button>
            <button
              type="button"
              data-testid="room-toggle-members"
              aria-pressed={membersOpen}
              onClick={() => setMembersOpen((v) => !v)}
              className={`px-2.5 py-1 rounded-[var(--r-btn)] border text-xs font-medium inline-flex items-center gap-1.5 transition-colors ${
                membersOpen
                  ? 'bg-[var(--accent-soft)] text-[var(--accent)] border-[var(--accent)]/30'
                  : 'bg-[var(--bg-surface)] text-[var(--ink-secondary)] border-[var(--border-subtle)] hover:text-[var(--ink-primary)]'
              }`}
            >
              <Users size={12} />
              <span>成员 ({room?.participants.length ?? 0})</span>
            </button>
          </div>
        </div>

        {/* Participant Status Pills Bar (click any pill to @mention directly) */}
        {room && room.participants.length > 0 ? (
          <div data-testid="war-room-participant-pills" className="flex items-center gap-1.5 flex-wrap">
            {room.participants.map((p) => {
              const tone = participantToneFor(p.agent_id)
              const st = participantStatusMeta(p.status)
              const initial = (p.label.trim()[0] || p.agent_id[0] || '?').toUpperCase()
              return (
                <button
                  key={p.agent_id}
                  type="button"
                  data-testid={`room-header-pill-${p.agent_id}`}
                  onClick={() => insertMentionIntoDraft(p)}
                  title={`点击 @提及 ${p.label}（当前：${st.label}）`}
                  className={`inline-flex items-center gap-1.5 pl-1 pr-2 py-0.5 rounded-full border text-[11.5px] transition-colors hover:opacity-90 ${tone.bg} ${tone.fg} ${tone.border}`}
                >
                  <span className="w-4 h-4 rounded-full bg-[var(--bg-surface)]/85 flex items-center justify-center text-[10px] font-semibold">
                    {initial}
                  </span>
                  <span className="font-medium truncate max-w-[120px]">{p.label}</span>
                  <span
                    className={`w-1.5 h-1.5 rounded-full ${
                      p.status === 'working'
                        ? 'bg-[var(--accent)] ut-status-pulse'
                        : p.status === 'waiting'
                          ? 'bg-[var(--status-warn)]'
                          : p.status === 'error'
                            ? 'bg-[var(--status-danger)]'
                            : 'bg-[var(--ink-tertiary)]/55'
                    }`}
                  />
                  <span className="text-[10.5px] opacity-80">{st.label}</span>
                </button>
              )
            })}
          </div>
        ) : null}
      </header>

      {/* Main Split: Timeline + Composer (left) & Collapsible RoomMembersPanel (right) */}
      <div className="flex-1 min-h-0 flex overflow-hidden">
        <div className="flex-1 min-w-0 flex flex-col relative overflow-hidden">
          {/* Timeline */}
          <div
            ref={scrollRef}
            data-testid="war-room-timeline"
            onScroll={() => {
              const el = scrollRef.current
              if (!el) return
              const dist = el.scrollHeight - el.scrollTop - el.clientHeight
              const nextAtBottom = dist < 64
              setAtBottom(nextAtBottom)
              if (nextAtBottom) setUnreadBelowCount(0)
            }}
            className="flex-1 overflow-y-auto px-5 py-4"
          >
            <div className="mx-auto w-full max-w-[780px] flex flex-col gap-3 pb-4">
              {nextBeforeSeq != null ? (
                <div className="flex justify-center">
                  <button
                    type="button"
                    disabled={loadingOlder}
                    onClick={() => void handleLoadOlder()}
                    className="ut-btn-ghost px-3 py-1 text-xs"
                  >
                    {loadingOlder ? '加载中…' : '加载更早协作记录'}
                  </button>
                </div>
              ) : null}

              {loadErr ? (
                <div className="p-3.5 rounded-[var(--r-card)] border border-[var(--status-danger)]/25 bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)] flex items-center justify-between gap-2">
                  <span>{loadErr}</span>
                  <button
                    type="button"
                    onClick={() => void fetchRoomDetail()}
                    className="ut-btn-sec px-2.5 py-1 text-xs text-[var(--ink-primary)] shrink-0"
                  >
                    重试
                  </button>
                </div>
              ) : loading && timelineRows.length === 0 ? (
                <div className="py-12 flex items-center justify-center gap-2 text-xs text-[var(--ink-tertiary)]">
                  <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
                  <span>正在同步作战室消息…</span>
                </div>
              ) : timelineRows.length === 0 ? (
                <div className="py-14 flex flex-col items-center text-center">
                  <div className="w-10 h-10 rounded-[var(--r-card)] bg-[var(--accent-soft)] text-[var(--accent)] flex items-center justify-center mb-3">
                    <Users size={18} />
                  </div>
                  <div className="text-sm font-semibold text-[var(--ink-primary)]">作战室已就绪</div>
                  <p className="text-xs text-[var(--ink-secondary)] mt-1 max-w-[400px] leading-relaxed">
                    直接发言默认由 Steward（{steward?.label ?? '协调官'}）接单统筹；输入 <code className="font-mono">@</code> 可点名唤醒一个或多个成员并行推进。
                  </p>
                </div>
              ) : (
                timelineRows.map((msg) => {
                  const anchoredSteers = steersByAnchor.get(msg.id) ?? []

                  // System message
                  if (msg.author_kind === 'system') {
                    return (
                      <div
                        key={msg.id}
                        data-testid={`room-msg-system-${msg.id}`}
                        className="my-1 px-3 py-1.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/70 border border-[var(--border-subtle)] text-xs text-[var(--ink-secondary)] flex items-center justify-between gap-2"
                      >
                        <span className="min-w-0 break-words">{msg.text}</span>
                        <span className="text-[11px] text-[var(--ink-tertiary)] ut-num shrink-0">
                          {fmtTime(msg.ts)}
                        </span>
                      </div>
                    )
                  }

                  // Owner message
                  if (msg.author_kind === 'owner') {
                    const isDec = msg.kind === 'decision'
                    const isOptimistic = msg.id.startsWith('opt:')
                    return (
                      <div
                        key={msg.id}
                        data-testid={`room-msg-owner-${msg.id}`}
                        className="flex flex-col items-end gap-1"
                      >
                        <div className="flex items-center gap-1.5 flex-wrap justify-end max-w-[82%]">
                          {isDec ? (
                            <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-[var(--accent-soft)] text-[var(--accent)] text-[11px] font-medium">
                              <BookmarkCheck size={11} />
                              <span>决策记录</span>
                            </span>
                          ) : null}
                          {msg.kind === 'steer' ? (
                            <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-[var(--status-pending-bg)] text-[var(--status-warn)] text-[11px] font-medium">
                              <CornerDownRight size={11} />
                              <span>精准插话</span>
                            </span>
                          ) : null}
                          {msg.mentions.map((mid) => {
                            const p = participantsById.get(mid)
                            return (
                              <span
                                key={mid}
                                className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)] text-[11px] font-medium"
                              >
                                @{p?.label ?? mid}
                              </span>
                            )
                          })}
                        </div>
                        <div
                          style={{
                            background: isDec ? 'var(--accent-soft)' : 'var(--user-bubble-bg)',
                            color: 'var(--user-bubble-ink)',
                            borderColor: isDec ? 'var(--accent-ring)' : 'var(--user-bubble-border)',
                          }}
                          className={`max-w-[82%] px-4 py-2.5 rounded-[18px] rounded-br-md border text-chat leading-[1.6] whitespace-pre-wrap break-words select-text ${
                            isOptimistic ? 'opacity-80' : ''
                          }`}
                        >
                          {msg.text}
                        </div>
                        <span className="text-[11px] text-[var(--ink-tertiary)] ut-num pr-1">
                          {isOptimistic
                            ? connState.s === 'live'
                              ? '发送中…'
                              : '等待重连后送达…'
                            : fmtTime(msg.ts)}
                        </span>
                      </div>
                    )
                  }

                  // Agent message
                  const authorParticipant = participantsById.get(msg.author_id) ?? null
                  const tone = participantToneFor(msg.author_id)
                  const initial = (msg.author_label.trim()[0] || msg.author_id[0] || '?').toUpperCase()
                  const isWorking = msg.status === 'working' || msg.status === 'queued'
                  const isDecisionCard = msg.kind === 'decision'
                  const isSteerOpen = steeringMsgId === msg.id
                  const linkedTask = msg.task_id ? tasksById.get(msg.task_id) ?? null : null
                  const extracted = extractFencedWidgets(msg.text, `room-${msg.id}`)
                  const mdTree = parseMarkdown(extracted.markdown)

                  return (
                    <article
                      key={msg.id}
                      data-testid={`room-msg-agent-${msg.id}`}
                      className={`group rounded-[var(--r-card)] border p-3.5 transition-colors ${
                        isDecisionCard
                          ? 'border-[var(--accent)]/40 bg-[var(--accent-soft)]/35 shadow-[var(--shadow-sm)]'
                          : 'border-[var(--border-subtle)] bg-[var(--bg-surface)] shadow-[var(--shadow-sm)]'
                      }`}
                    >
                      {/* Agent Message Header */}
                      <div className="flex items-center justify-between gap-2 mb-2">
                        <div className="flex items-center gap-2 min-w-0 flex-wrap">
                          <span
                            className={`w-6 h-6 rounded-[var(--r-micro)] border flex items-center justify-center text-xs font-semibold shrink-0 ${tone.bg} ${tone.fg} ${tone.border}`}
                          >
                            {initial}
                          </span>
                          <span className={`text-xs font-semibold ${tone.fg}`}>{msg.author_label}</span>
                          {authorParticipant ? (
                            <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] text-[10.5px] text-[var(--ink-tertiary)]">
                              {participantKindLabel(authorParticipant.kind)}
                            </span>
                          ) : null}
                          {room && msg.author_id === room.steward_id ? (
                            <span className="inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)] text-[10.5px] font-medium">
                              <Crown size={10} />
                              <span>Steward</span>
                            </span>
                          ) : null}
                          {isDecisionCard ? (
                            <span
                              data-testid={`room-decision-callout-${msg.id}`}
                              className="inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-[var(--accent)] text-[var(--accent-ink)] text-[10.5px] font-medium"
                            >
                              <BookmarkCheck size={10} />
                              <span>共识决策</span>
                            </span>
                          ) : null}
                          {isWorking ? (
                            <span
                              data-testid={`room-msg-working-${msg.id}`}
                              className="inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full bg-[var(--accent-soft)] text-[var(--accent)] text-[11px]"
                            >
                              <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] ut-status-pulse" />
                              <span>{msg.status === 'queued' ? '排队中…' : '正在回复…'}</span>
                            </span>
                          ) : msg.status === 'error' ? (
                            <StatusPill tone="danger">执行异常</StatusPill>
                          ) : null}
                        </div>

                        <div className="flex items-center gap-1.5 shrink-0">
                          {room && room.status !== 'archived' ? (
                            <button
                              type="button"
                              data-testid={`room-steer-btn-${msg.id}`}
                              onClick={() => setSteeringMsgId(isSteerOpen ? null : msg.id)}
                              className={`px-2 py-0.5 rounded-[var(--r-micro)] border text-[11px] font-medium inline-flex items-center gap-1 transition-all ${
                                isSteerOpen
                                  ? 'bg-[var(--accent)] text-[var(--accent-ink)] border-transparent'
                                  : isWorking
                                    ? 'bg-[var(--accent-soft)] text-[var(--accent)] border-[var(--accent)]/30 opacity-100'
                                    : 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)] border-[var(--border-subtle)] opacity-0 group-hover:opacity-100 focus-visible:opacity-100 hover:text-[var(--accent)] hover:border-[var(--accent)]/35'
                              }`}
                            >
                              <CornerDownRight size={11} />
                              <span>精准插话</span>
                            </button>
                          ) : null}
                          <span className="text-[11px] text-[var(--ink-tertiary)] ut-num">{fmtTime(msg.ts)}</span>
                        </div>
                      </div>

                      {/* @Mentions pills */}
                      {msg.mentions.length > 0 ? (
                        <div className="flex items-center gap-1 flex-wrap mb-2">
                          <span className="text-[11px] text-[var(--ink-tertiary)]">提及</span>
                          {msg.mentions.map((mid) => {
                            const p = participantsById.get(mid)
                            const mt = participantToneFor(mid)
                            return (
                              <span
                                key={mid}
                                className={`px-1.5 py-0.5 rounded-[var(--r-micro)] border text-[11px] font-medium ${mt.bg} ${mt.fg} ${mt.border}`}
                              >
                                @{p?.label ?? mid}
                              </span>
                            )
                          })}
                        </div>
                      ) : null}

                      {/* Message Markdown Body */}
                      {extracted.markdown ? (
                        <div className="min-w-0 leading-[1.68]">
                          <Markdown tree={mdTree} />
                        </div>
                      ) : null}

                      {/* Inline Generative UI Widgets inside War Room */}
                      {extracted.widgets.map((w) => (
                        <InlineWidgetFrame
                          key={w.id}
                          id={w.id}
                          html={w.html}
                          title={w.title}
                          initialAllowNetwork={w.allowNetwork}
                          onSendPrompt={prefillPromptFromWidget}
                        />
                      ))}

                      {/* Linked Task Card */}
                      {msg.task_id ? (
                        <button
                          type="button"
                          data-testid={`room-task-card-${msg.task_id}`}
                          onClick={() => onSelect?.({ kind: 'task', id: msg.task_id! })}
                          className="mt-2.5 w-full p-2.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-canvas)] hover:border-[var(--accent)]/45 text-left flex items-center justify-between gap-3 transition-colors"
                        >
                          <div className="flex items-center gap-2 min-w-0">
                            <Icon name="tasks" size={14} className="text-[var(--accent)] shrink-0" />
                            <div className="min-w-0">
                              <div className="text-xs font-medium text-[var(--ink-primary)] truncate">
                                {linkedTask?.goal || `后台任务 #${msg.task_id}`}
                              </div>
                              <div className="text-[11px] text-[var(--ink-tertiary)] font-mono truncate">
                                task:{msg.task_id}
                                {linkedTask?.agent ? ` · ${linkedTask.agent}` : ''}
                              </div>
                            </div>
                          </div>
                          <div className="flex items-center gap-1.5 shrink-0">
                            {linkedTask ? (
                              <StatusPill tone={capsuleStage(linkedTask).stage === 'done' ? 'ok' : 'accent'}>
                                {capsuleStage(linkedTask).label}
                              </StatusPill>
                            ) : null}
                            <Icon name="chevron" size={13} className="text-[var(--ink-tertiary)]" />
                          </div>
                        </button>
                      ) : null}

                      {/* Folded Anchored Steers */}
                      {anchoredSteers.length > 0 ? (
                        <div className="mt-2.5 pl-3 border-l-2 border-[var(--accent)]/35 flex flex-col gap-1.5">
                          {anchoredSteers.map((st) => (
                            <div
                              key={st.id}
                              data-testid={`room-folded-steer-${st.id}`}
                              className="px-2.5 py-1.5 rounded-[var(--r-inset)] bg-[var(--accent-soft)]/45 text-xs text-[var(--ink-primary)] flex items-start justify-between gap-2"
                            >
                              <div className="min-w-0">
                                <span className="font-medium text-[var(--accent)] mr-1.5">
                                  插话 · {st.author_label}:
                                </span>
                                <span className="whitespace-pre-wrap break-words">{st.text}</span>
                              </div>
                              <span className="text-[10.5px] text-[var(--ink-tertiary)] ut-num shrink-0">
                                {fmtTime(st.ts)}
                              </span>
                            </div>
                          ))}
                        </div>
                      ) : null}

                      {/* Anchored Inline Steer Popover */}
                      {isSteerOpen && room ? (
                        <AnchoredSteerPopover
                          roomId={room.id}
                          message={msg}
                          targetParticipant={authorParticipant}
                          disabled={room.status === 'archived'}
                          onClose={() => setSteeringMsgId(null)}
                          onSent={(res) => {
                            setMessages((prev) => {
                              const merged = mergeMessages(prev, [res.message])
                              lastSeqRef.current = Math.max(lastSeqRef.current, res.message.seq)
                              return merged
                            })
                            window.setTimeout(() => void pollDeltaMessages(), 650)
                          }}
                        />
                      ) : null}
                    </article>
                  )
                })
              )}
            </div>
          </div>

          {!atBottom ? (
            <div className="absolute left-1/2 -translate-x-1/2 bottom-[132px] z-10">
              <button
                type="button"
                data-testid="room-scroll-to-bottom"
                onClick={() => scrollToBottom(true)}
                className={`px-3 py-1 rounded-full text-xs font-medium bg-[var(--bg-elevated)]/95 border shadow-[var(--shadow-md)] inline-flex items-center gap-1.5 transition-colors ${
                  unreadBelowCount > 0 || hasActiveActivity
                    ? 'border-[var(--accent)]/55 text-[var(--accent)] hover:border-[var(--accent)]'
                    : 'border-[var(--border-strong)] text-[var(--ink-primary)] hover:border-[var(--accent)]/55'
                }`}
              >
                {hasActiveActivity ? (
                  <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse shrink-0" />
                ) : null}
                <Icon name="arrowDown" size={12} />
                <span>
                  {unreadBelowCount > 0
                    ? `有 ${unreadBelowCount} 条新消息`
                    : hasActiveActivity
                      ? '成员回复中 · 回到底部'
                      : '回到底部'}
                </span>
              </button>
            </div>
          ) : null}

          {/* Room Composer */}
          <div className="shrink-0 px-5 pb-4 pt-1 bg-gradient-to-t from-[var(--bg-canvas)] via-[var(--bg-canvas)] to-transparent">
            <div ref={composerBoxRef} className="mx-auto w-full max-w-[780px] ut-composer p-2.5 flex flex-col gap-2">
              {/* Sticky Wake Target Bar + Decision Toggle */}
              <div className="flex items-center justify-between gap-2 flex-wrap px-1">
                <div data-testid="room-wake-target-pill" className="flex items-center gap-1.5 flex-wrap text-xs min-w-0">
                  <span className="text-[var(--ink-tertiary)] shrink-0">
                    {wakePreview.reason === 'mentions' ? '将唤醒:' : '默认唤醒:'}
                  </span>
                  {wakePreview.targets.length > 0 ? (
                    wakePreview.targets.map((t) => {
                      const tone = participantToneFor(t.agent_id)
                      return (
                        <span
                          key={t.agent_id}
                          className={`inline-flex items-center gap-1 px-2 py-0.5 rounded-full border text-[11px] font-medium ${tone.bg} ${tone.fg} ${tone.border}`}
                        >
                          {wakePreview.reason === 'steward' ? <Crown size={10} /> : null}
                          <span>@{t.label}</span>
                        </span>
                      )
                    })
                  ) : (
                    <span className="text-[11px] text-[var(--status-warn)]">暂无可唤醒成员</span>
                  )}
                </div>

                <div className="flex items-center gap-1.5 shrink-0">
                  <button
                    type="button"
                    data-testid="room-decision-toggle"
                    aria-pressed={isDecision}
                    onClick={() => setIsDecision((v) => !v)}
                    className={`px-2 py-0.5 rounded-[var(--r-micro)] border text-[11px] font-medium inline-flex items-center gap-1 transition-colors ${
                      isDecision
                        ? 'bg-[var(--accent)] text-[var(--accent-ink)] border-transparent'
                        : 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)] border-[var(--border-subtle)] hover:text-[var(--ink-primary)]'
                    }`}
                    title="标记为作战室共识决策，后续任务与成员简报将重点引用"
                  >
                    <BookmarkCheck size={11} />
                    <span>决策记录</span>
                  </button>
                </div>
              </div>

              {/* @ Member Autocomplete Dropdown */}
              <FloatingPopover
                open={Boolean(mentionTrigger && room)}
                anchor={composerBoxRef}
                side="top"
                align="start"
                sideOffset={8}
                initialFocus={false}
                finalFocus={false}
                role="listbox"
                ariaLabel="提及作战室成员"
                testId="room-mention-popover"
                className="w-[min(360px,calc(100vw-40px))]"
                onOpenChange={(next) => {
                  if (!next) setMentionTrigger(null)
                }}
              >
                <div className="px-3 py-1.5 border-b border-[var(--border-subtle)] bg-[var(--bg-subtle)]/55 flex items-center justify-between text-xs text-[var(--ink-tertiary)]">
                  <span>提及作战室成员</span>
                  <span className="tabular-nums">↑↓ · ↵ 插入</span>
                </div>
                <div className="max-h-[220px] overflow-y-auto py-1">
                  {mentionCandidates.length === 0 ? (
                    <div className="px-3 py-4 text-center text-xs text-[var(--ink-tertiary)]">
                      房间内没有匹配的成员
                    </div>
                  ) : (
                    mentionCandidates.map((p, idx) => {
                      const active = idx === mentionIdx
                      const tone = participantToneFor(p.agent_id)
                      const st = participantStatusMeta(p.status)
                      return (
                        <button
                          key={p.agent_id}
                          type="button"
                          role="option"
                          aria-selected={active}
                          data-testid={`room-mention-option-${p.agent_id}`}
                          onMouseEnter={() => setMentionIdx(idx)}
                          onMouseDown={(e) => e.preventDefault()}
                          onClick={() => insertMentionIntoDraft(p)}
                          className={`w-full px-3 py-2 text-left flex items-center justify-between gap-2 transition-colors ${
                            active
                              ? 'bg-[var(--accent-soft)] text-[var(--accent)]'
                              : 'text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)]'
                          }`}
                        >
                          <div className="flex items-center gap-2 min-w-0">
                            <span
                              className={`w-5 h-5 rounded-[var(--r-micro)] border flex items-center justify-center text-[10px] font-semibold shrink-0 ${tone.bg} ${tone.fg} ${tone.border}`}
                            >
                              {(p.label[0] || '?').toUpperCase()}
                            </span>
                            <div className="min-w-0">
                              <div className="text-xs font-medium truncate">@{p.label}</div>
                              <div className="text-[11px] text-[var(--ink-tertiary)] truncate">
                                {participantKindLabel(p.kind)}
                                {room && p.agent_id === room.steward_id ? ' · Steward' : ''}
                              </div>
                            </div>
                          </div>
                          <span className="text-[11px] text-[var(--ink-tertiary)] shrink-0">{st.label}</span>
                        </button>
                      )
                    })
                  )}
                </div>
              </FloatingPopover>

              <textarea
                ref={taRef}
                rows={2}
                disabled={!room || room.status === 'archived' || sending}
                data-testid="room-composer-input"
                value={draft}
                placeholder={
                  room?.status === 'archived'
                    ? '该作战室已归档，无法继续发言'
                    : '输入协作指令… 输入 @ 点名特定 Agent 并行推进，Enter 发送，Shift+Enter 换行'
                }
                onChange={(e) => {
                  const v = e.target.value
                  setDraft(v)
                  syncMentionTrigger(v, e.target.selectionStart, e.target.selectionEnd)
                }}
                onClick={(e) => {
                  const el = e.currentTarget
                  syncMentionTrigger(el.value, el.selectionStart, el.selectionEnd)
                }}
                onCompositionStart={() => {
                  isComposingRef.current = true
                }}
                onCompositionEnd={(e) => {
                  isComposingRef.current = false
                  const el = e.currentTarget
                  syncMentionTrigger(el.value, el.selectionStart, el.selectionEnd)
                }}
                onKeyDown={(e) => {
                  if (
                    handleMentionKeyDown(e, {
                      open: Boolean(mentionTrigger && room),
                      isComposing: isComposingRef.current,
                      filteredCount: mentionCandidates.length,
                      focusedIndex: mentionIdx,
                      onFocusedIndexChange: setMentionIdx,
                      onConfirm: (idx) => {
                        const chosen = mentionCandidates[idx]
                        if (chosen) insertMentionIntoDraft(chosen)
                      },
                      onClose: () => setMentionTrigger(null),
                    })
                  ) {
                    return
                  }
                  if (isComposingRef.current || isComposingKey(e.nativeEvent)) return
                  if (e.key === 'Enter' && !e.shiftKey) {
                    e.preventDefault()
                    void handleSendMessage()
                  }
                }}
                className="w-full min-h-[44px] max-h-[180px] px-1.5 py-1 bg-transparent text-chat leading-[1.6] text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)]"
              />

              {sendErr ? (
                <div className="px-1.5 text-xs text-[var(--status-danger)]">{sendErr}</div>
              ) : null}

              <div className="flex items-center justify-between gap-2 px-1">
                <div className="flex items-center gap-1.5 text-[11px] text-[var(--ink-tertiary)]">
                  <button
                    type="button"
                    disabled={!room || room.status === 'archived'}
                    onClick={() => {
                      const next = `${draft}${draft && !draft.endsWith(' ') ? ' ' : ''}@`
                      setDraft(next)
                      setMentionTrigger({ start: next.length - 1, end: next.length, query: '' })
                      setMentionIdx(0)
                      window.requestAnimationFrame(() => {
                        const el = taRef.current
                        if (!el) return
                        el.focus()
                        el.setSelectionRange(next.length, next.length)
                      })
                    }}
                    className="ut-btn-ghost px-2 py-0.5 text-xs font-mono"
                    title="选择要 @提及 的房间成员"
                  >
                    @ 提及成员
                  </button>
                  <span>配额上限 {room?.wake_budget ?? 5} 次/轮</span>
                </div>

                <button
                  type="button"
                  data-testid="room-composer-send"
                  disabled={!room || room.status === 'archived' || sending || !draft.trim()}
                  onClick={() => void handleSendMessage()}
                  className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium inline-flex items-center gap-1.5"
                >
                  <Icon name="send" size={12} />
                  <span>{sending ? '发送中…' : isDecision ? '记录决策并发送' : '发送'}</span>
                </button>
              </div>
            </div>
          </div>
        </div>

        {/* Right-Hand Collapsible RoomMembersPanel */}
        {membersOpen && room ? (
          <RoomMembersPanel
            room={room}
            specialists={specialists}
            onRoomUpdated={setRoom}
            onSelect={onSelect}
            onMentionMember={insertMentionIntoDraft}
            onClose={() => setMembersOpen(false)}
          />
        ) : null}
      </div>

      <CreateRoomModal
        open={createOpen}
        onClose={() => setCreateOpen(false)}
        specialists={specialists}
        onCreated={(created) => {
          onSelectRoom?.(created.id)
        }}
      />
    </div>
  )
}
