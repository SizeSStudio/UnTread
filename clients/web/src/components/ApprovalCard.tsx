import { useEffect, useMemo, useRef, useState, useSyncExternalStore, type KeyboardEvent } from 'react'
import type { Approval } from '../../../../protocol/api/entities.ts'
import { answersOf, detailOf, nodeDecision, pick, type Picks, type Question } from '../../../shared/src/chat/permission.ts'
import { actions, conn, store, useConn } from '../conn/client.ts'
import { pullBlob } from '../../../shared/src/html/pull.ts'
import { isComposingKey } from '../../../shared/src/render/ime.ts'
import { decodeText, DIFF_MAX, shaOf, splitDiff } from '../../../shared/src/task/diff.ts'
import {
  awaitingAuthLines,
  channelDisplayName,
  describeDeliveryError,
  IN_FLIGHT_DELIVERY,
  isApprovalDraftStale,
  knownSendAsMeBlock,
  parseApprovalView,
  requestOpenSettings,
  sendsAsMe,
  shouldRequireApproveConfirm,
  undismissApprovalDelivery,
  type SendAsMeBlock,
} from '../lib/approvals.ts'
import { Icon } from '../lib/icons.tsx'
import { fmtTime, RefusalBanner, useTarget } from '../lib/runtime.tsx'
import { CodeBlock } from '../render/CodeBlock.tsx'
import { DiffView } from '../render/DiffView.tsx'
import { useLinkGate } from '../shell/LinkGate.tsx'
import { useList } from '../store/hooks.ts'
import { toast } from './toast.tsx'

const KIND_LABEL: Record<string, string> = {
  send: '发消息确认',
  plan: '行动方案确认',
  glance: '看一眼 · 节点授权',
  ask: '问我 · 节点提问',
  proposal: '自我改进提案',
  rollback: '回滚确认',
}

const STATUS_LABEL: Record<string, { text: string; tone: string }> = {
  pending: { text: '等你点头', tone: 'bg-[var(--status-warn)]/12 text-[var(--status-warn)] border-[var(--status-warn)]/25' },
  approved: { text: '已批准', tone: 'bg-[var(--status-ok)]/12 text-[var(--status-ok)] border-[var(--status-ok)]/25' },
  rejected: { text: '已拒绝', tone: 'bg-[var(--status-danger)]/10 text-[var(--status-danger)] border-[var(--status-danger)]/20' },
  expired: { text: '已过期', tone: 'bg-[var(--bg-subtle)] text-[var(--ink-tertiary)] border-[var(--border-subtle)]' },
  superseded: { text: '已被新稿替代', tone: 'bg-[var(--bg-subtle)] text-[var(--ink-tertiary)] border-[var(--border-subtle)]' },
  invalidated: { text: '已作废', tone: 'bg-[var(--bg-subtle)] text-[var(--ink-tertiary)] border-[var(--border-subtle)]' },
}

const SNOOZE_OPTS: { id: 'tonight' | 'morning' | 'monday'; label: string }[] = [
  { id: 'tonight', label: '今晚再看' },
  { id: 'morning', label: '明早再看' },
  { id: 'monday', label: '下周一' },
]

function CopyTextButton({
  text,
  label = '复制原文',
  testId,
  className = 'ut-btn-ghost px-2 py-1 text-xs inline-flex items-center gap-1',
}: {
  text: string
  label?: string
  testId?: string
  className?: string
}) {
  const [copied, setCopied] = useState(false)
  const handleCopy = () => {
    const clip = typeof navigator !== 'undefined' ? navigator.clipboard : undefined
    if (!clip?.writeText) return
    void clip.writeText(text).then(() => {
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1600)
    }).catch(() => {})
  }
  return (
    <button
      type="button"
      data-testid={testId}
      onClick={handleCopy}
      className={className}
    >
      <Icon name={copied ? 'check' : 'copy'} size={12} className={copied ? 'text-[var(--status-ok)]' : ''} />
      <span className={copied ? 'text-[var(--status-ok)] font-medium' : ''}>{copied ? '已复制原文' : label}</span>
    </button>
  )
}

function AskQuestions({
  questions,
  picks,
  onChange,
  disabled,
}: {
  questions: Question[]
  picks: Picks
  onChange: (next: Picks) => void
  disabled: boolean
}) {
  return (
    <div className="flex flex-col gap-3">
      {questions.map((q) => {
        const cur = picks[q.question] ?? { chosen: [], text: '' }
        return (
          <div key={q.question} className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/50 p-3">
            {q.header ? (
              <div className="text-xs font-medium text-[var(--ink-tertiary)] mb-0.5">{q.header}</div>
            ) : null}
            <div className="text-[13px] font-medium text-[var(--ink-primary)] mb-2 leading-snug">{q.question}</div>
            {q.options.length ? (
              <div className="flex flex-wrap gap-1.5 mb-2">
                {q.options.map((opt) => {
                  const active = cur.chosen.includes(opt.label)
                  return (
                    <button
                      key={opt.label}
                      type="button"
                      disabled={disabled}
                      onClick={() => onChange(pick(picks, q, opt.label))}
                      className={`px-2.5 py-1.5 rounded-[var(--r-inset)] border text-left text-xs transition-colors ${
                        active
                          ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                          : 'bg-[var(--bg-surface)] border-[var(--border-subtle)] text-[var(--ink-primary)] hover:border-[var(--border-strong)]'
                      }`}
                    >
                      <div>{opt.label}</div>
                      {opt.description ? (
                        <div className="text-xs text-[var(--ink-tertiary)] mt-0.5">{opt.description}</div>
                      ) : null}
                    </button>
                  )
                })}
              </div>
            ) : null}
            <input
              type="text"
              disabled={disabled}
              value={cur.text}
              onChange={(e) => onChange({ ...picks, [q.question]: { ...cur, text: e.target.value } })}
              placeholder={q.options.length ? '或者直接写你的回答（优先使用手写内容）' : '写下你的回答…'}
              className="w-full px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none focus:border-[var(--accent)]"
            />
          </div>
        )
      })}
    </div>
  )
}

// ── 发送条件 (S3): is sending as me known to fail before I approve? ─────────────────────────────────────────────
// One connector-status read shared by every card on screen (it runs lark-cli on the hub, so not one per card): when a
// pending card sent as me shows and the last read is over 15 s old, on window focus (over 3 s old: I may have just
// authorised elsewhere) and whenever a parked card leaves awaiting_auth. A failed read is "unknown" and blocks nothing.
type IdentityStatus = { lark_cli_installed: boolean; lark_user_ready: boolean }
const IDENTITY_TTL_MS = 15_000
const IDENTITY_FOCUS_TTL_MS = 3_000
let identity: { status: IdentityStatus | null; at: number; inflight: boolean } = { status: null, at: 0, inflight: false }
const identitySubs = new Set<() => void>()
const subscribeIdentity = (f: () => void) => {
  identitySubs.add(f)
  return () => identitySubs.delete(f)
}

function refreshIdentity(maxAgeMs = IDENTITY_TTL_MS): void {
  if (identity.inflight || conn.state.s !== 'live') return
  if (identity.at > 0 && Date.now() - identity.at < maxAgeMs) return
  identity = { ...identity, inflight: true }
  const done = (status: IdentityStatus | null) => {
    identity = { status, at: Date.now(), inflight: false }
    for (const f of identitySubs) f()
  }
  conn.request('GET', '/api/v1/connectors/feishu/status').then(
    (res) => {
      const b = res.body as Partial<IdentityStatus> | null
      const ok = res.status >= 200 && res.status < 300 && typeof b?.lark_user_ready === 'boolean'
      done(ok ? { lark_cli_installed: b.lark_cli_installed !== false, lark_user_ready: b.lark_user_ready === true } : null)
    },
    () => done(null),
  )
}

/** What is known to stop this pending card going out as me (lib/approvals.ts knownSendAsMeBlock); null otherwise. */
function useSendAsMeBlock(a: Approval): SendAsMeBlock | null {
  const need = a.status === 'pending' && sendsAsMe(a)
  const live = useConn().s === 'live'
  const status = useSyncExternalStore(subscribeIdentity, () => identity.status, () => null)
  const approvals = useList(store, 'approval')
  const parkedSig = useMemo(
    () => approvals.filter((r) => r.data.delivery?.status === 'awaiting_auth').map((r) => r.data.id).join(','),
    [approvals],
  )
  useEffect(() => {
    if (need && live) refreshIdentity()
  }, [need, live])
  const prevParked = useRef(parkedSig)
  useEffect(() => {
    if (prevParked.current === parkedSig) return
    prevParked.current = parkedSig
    if (need && live) refreshIdentity(0)
  }, [need, live, parkedSig])
  useEffect(() => {
    if (!need) return
    const onFocus = () => refreshIdentity(IDENTITY_FOCUS_TTL_MS)
    window.addEventListener('focus', onFocus)
    return () => window.removeEventListener('focus', onFocus)
  }, [need])
  return useMemo(
    () => (need ? knownSendAsMeBlock(status, approvals.map((r) => r.data)) : null),
    [need, status, approvals],
  )
}

/** Cards I can step through with the keyboard: pending ones within the same list (dock, 办事) or the page. */
function pendingCardsAround(el: HTMLElement): HTMLElement[] {
  const scope: ParentNode = el.closest('[data-approval-scope]') ?? document
  return Array.from(scope.querySelectorAll<HTMLElement>('[data-approval-nav="pending"]'))
}

/** The pending card after this one (or before it, at the end of the list); null when it is the only one. */
function neighbourCard(el: HTMLElement, step: 1 | -1, wrapBack: boolean): HTMLElement | null {
  const cards = pendingCardsAround(el)
  const i = cards.indexOf(el)
  if (i < 0) return cards[0] ?? null
  return cards[i + step] ?? (wrapBack ? cards[i - step] ?? null : null)
}

export function ApprovalCard({
  approval: a,
  compact = false,
  hideRefusalBanner = false,
  onInspect,
  onDismissDelivery,
  onAckStaleVersion,
}: {
  approval: Approval
  compact?: boolean
  hideRefusalBanner?: boolean
  onInspect?: () => void
  onDismissDelivery?: () => void
  onAckStaleVersion?: (version: number) => void
}) {
  const askLink = useLinkGate()
  const { busy, refusal } = useTarget(`approval:${a.id}`)
  const isPending = a.status === 'pending'
  const detail = useMemo(() => detailOf(a.request), [a.request])
  const view = useMemo(() => parseApprovalView(a), [a])
  const [seenVersion, setSeenVersion] = useState(a.draft_version)
  const [editing, setEditing] = useState(false)
  const [draftText, setDraftText] = useState(a.draft ?? '')
  const [mode, setMode] = useState<'none' | 'confirm_approve' | 'redraft' | 'reject' | 'snooze'>('none')
  const [note, setNote] = useState('')
  const [picks, setPicks] = useState<Picks>({})
  const [fullReq, setFullReq] = useState<string | null>(null)
  const [loadingBlob, setLoadingBlob] = useState(false)
  const [blobErr, setBlobErr] = useState<string | null>(null)
  const [expandContext, setExpandContext] = useState(false)
  const [showFollowUp, setShowFollowUp] = useState(!compact)
  const [cardFocused, setCardFocused] = useState(false)
  const [settledCue, setSettledCue] = useState<'none' | 'ok' | 'accent'>('none')
  const rootRef = useRef<HTMLDivElement>(null)
  const prevStatusRef = useRef(a.status)

  // Reset seenVersion when switching cards or after the card leaves pending status.
  useEffect(() => {
    setSeenVersion(a.draft_version)
    setMode('none')
  }, [a.id])

  useEffect(() => {
    if (a.status !== 'pending') {
      setSeenVersion(a.draft_version)
      setMode('none')
    }
  }, [a.status, a.draft_version])

  // Calm one-shot settled highlight when a pending card settles into approved/rejected.
  useEffect(() => {
    const prev = prevStatusRef.current
    prevStatusRef.current = a.status
    if (prev === 'pending' && a.status !== 'pending') {
      setSettledCue(a.status === 'approved' ? 'ok' : 'accent')
      const timer = window.setTimeout(() => setSettledCue('none'), 380)
      return () => window.clearTimeout(timer)
    }
    return undefined
  }, [a.status])

  const isStaleDraft = isApprovalDraftStale(a, seenVersion)
  const needsDoubleConfirm = shouldRequireApproveConfirm(view)

  // Cancel any pending 2nd-step confirmation if the draft updates underneath.
  useEffect(() => {
    if (isStaleDraft && mode === 'confirm_approve') setMode('none')
  }, [isStaleDraft, mode])

  // Keep draft editor synced only when draft_version changes and user is not mid-edit
  useEffect(() => {
    if (!editing) setDraftText(a.draft ?? '')
  }, [a.draft, a.draft_version, editing])

  const isAsk = a.kind === 'ask' && detail.questions.length > 0
  const isNodeCard = a.kind === 'glance' || a.kind === 'ask'
  const askAnswers = useMemo(() => (isAsk ? answersOf(detail.questions, picks) : null), [isAsk, detail.questions, picks])
  const parsedDiff = useMemo(() => (detail.diff ? splitDiff(detail.diff) : null), [detail.diff])

  const deliveryStatus = view.isSend && a.status === 'approved' ? a.delivery?.status ?? null : null
  const isInFlight = deliveryStatus != null && IN_FLIGHT_DELIVERY.has(deliveryStatus)
  const isFailedDelivery = deliveryStatus === 'failed' || deliveryStatus === 'unrouted'
  // not out because sending as me isn't authorised: the hub sends it by itself once it is, so never a failure
  const isAwaitingAuth = deliveryStatus === 'awaiting_auth'
  const sendBlock = useSendAsMeBlock(a)
  const isUnknownDelivery = deliveryStatus === 'unknown'
  const isSentDelivery = deliveryStatus === 'sent'
  const isExpiredDelivery = deliveryStatus === 'expired'

  const headerMeta = useMemo(() => {
    if (isFailedDelivery) {
      return {
        text: '发送失败 · 需处理',
        tone: 'bg-[var(--status-danger-bg)] text-[var(--status-danger)] border-[var(--status-danger)]/35',
        dot: 'bg-[var(--status-danger)]',
        cardBorder: 'border-[var(--status-danger)]/45',
      }
    }
    if (isAwaitingAuth) {
      return {
        text: '等授权 · 授权后自动发出',
        tone: 'bg-[var(--status-pending-bg)] text-[var(--status-warn)] border-[var(--status-warn)]/35',
        dot: 'bg-[var(--status-warn)]',
        cardBorder: 'border-[var(--status-warn)]/45',
      }
    }
    if (isUnknownDelivery) {
      return {
        text: '回执不明 · 请先核实',
        tone: 'bg-[var(--status-pending-bg)] text-[var(--status-warn)] border-[var(--status-warn)]/35',
        dot: 'bg-[var(--status-warn)]',
        cardBorder: 'border-[var(--status-warn)]/45',
      }
    }
    if (isInFlight) {
      return {
        text: '已批准 · 正在发出…',
        tone: 'bg-[var(--accent-soft)] text-[var(--accent)] border-[var(--accent)]/30',
        dot: 'bg-[var(--accent)] animate-pulse',
        cardBorder: 'border-[var(--accent)]/35',
      }
    }
    if (isSentDelivery) {
      return {
        text: '已发出',
        tone: 'bg-[var(--status-ok)]/12 text-[var(--status-ok)] border-[var(--status-ok)]/25',
        dot: null as string | null,
        cardBorder: '',
      }
    }
    if (isExpiredDelivery) {
      return {
        text: '超期未发出',
        tone: 'bg-[var(--bg-subtle)] text-[var(--ink-tertiary)] border-[var(--border-subtle)]',
        dot: null as string | null,
        cardBorder: '',
      }
    }
    const base = STATUS_LABEL[a.status] ?? {
      text: a.status,
      tone: 'bg-[var(--bg-subtle)] text-[var(--ink-tertiary)] border-[var(--border-subtle)]',
    }
    return {
      text: base.text,
      tone: base.tone,
      dot: isPending ? 'bg-[var(--status-warn)]' : null,
      cardBorder: isPending ? 'border-[var(--status-warn)]/35' : '',
    }
  }, [a.status, isAwaitingAuth, isExpiredDelivery, isFailedDelivery, isInFlight, isPending, isSentDelivery, isUnknownDelivery])

  const loadFullRequest = async () => {
    const sha = shaOf(a.request_blob?.ref)
    if (!sha) return
    setLoadingBlob(true)
    setBlobErr(null)
    const r = await pullBlob(sha, DIFF_MAX, { request: (m, p, o) => conn.request(m, p, o) })
    setLoadingBlob(false)
    if (r.ok) setFullReq(decodeText(r.bytes))
    else setBlobErr(r.error)
  }

  /** Execute the approval decision against the draft version currently reviewed by the user. */
  const executeApprove = async (): Promise<boolean> => {
    if (isStaleDraft) return false
    if (isAsk) {
      if (!askAnswers) return false
      const r = await actions.decide(a, seenVersion, { action: 'answer', answers: askAnswers })
      if (r.ok) {
        setMode('none')
        toast.success('回答已提交')
      }
      return r.ok
    }
    if (view.isDowngradedReminder) {
      const opts = Array.isArray(a.options) ? (a.options as { id?: string }[]) : []
      const firstId = typeof opts[0]?.id === 'string' ? opts[0].id : 'ok'
      const r = await actions.decide(a, seenVersion, { action: 'answer', option_id: firstId })
      if (r.ok) {
        setMode('none')
        toast.message('已标记知道了')
      }
      return r.ok
    }
    if (editing && draftText !== (a.draft ?? '')) {
      const saved = await actions.saveDraft(a.id, draftText, seenVersion)
      if (!saved.ok) return false
      setEditing(false)
      const nextVersion =
        (saved.body as { approval?: { draft_version?: number } } | null)?.approval?.draft_version ??
        seenVersion + 1
      setSeenVersion(nextVersion)
      const r = await actions.decide(a, nextVersion, { action: 'approve' })
      if (r.ok) {
        setMode('none')
        toast.success(view.isSend ? (sendBlock ? '已批准，待授权后自动发出' : '已批准，正在对外发送…') : '已批准')
      }
      return r.ok
    }
    // #295: a node card (看一眼 / 问我) is decided by one of its own options, not a bare approve
    const r = await actions.decide(a, seenVersion, (isNodeCard && nodeDecision(a.options, 'approve')) || { action: 'approve' })
    if (r.ok) {
      setMode('none')
      toast.success(view.isSend ? (sendBlock ? '已批准，待授权后自动发出' : '已批准，正在对外发送…') : '已批准')
    }
    return r.ok
  }

  /** true when the decision went through (the keyboard moves on only then) */
  const handleApprove = async (): Promise<boolean> => {
    if (isStaleDraft) return false
    if (needsDoubleConfirm && mode !== 'confirm_approve') {
      setMode('confirm_approve')
      return false
    }
    return executeApprove()
  }

  const canApprove = isPending && !busy && !isStaleDraft && !(isAsk && !askAnswers)
  const canReject = isPending && !busy && !view.isDowngradedReminder

  /**
   * Keyboard on a focused card (S1): A approves this one card (the same decision as the button, one card at a time,
   * nothing batched), R opens the reject note (Enter confirms, Esc cancels), J / ↓ and K / ↑ step to the next or
   * previous pending card. Only when the card itself has focus: typing in its draft, note or answer fields, or a
   * focused button, never triggers a shortcut.
   */
  const onCardKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.target !== e.currentTarget || e.metaKey || e.ctrlKey || e.altKey || e.repeat) return
    if (isComposingKey(e.nativeEvent)) return
    const el = e.currentTarget
    const key = e.key.length === 1 ? e.key.toLowerCase() : e.key
    if (key === 'Escape' && mode === 'confirm_approve') {
      e.preventDefault()
      setMode('none')
      return
    }
    // a shortcut key on a card is never also typed into the composer (ChatView's type-to-focus skips prevented keys)
    if (key === 'a') {
      if (!isPending) return
      e.preventDefault()
      if (!canApprove) return
      void handleApprove().then((ok) => {
        if (!ok) return
        // the next card, or the one before when this was the last; it may have left the list since
        const next = neighbourCard(el, 1, true)
        ;(next?.isConnected ? next : pendingCardsAround(el).find((c) => c !== el))?.focus()
      })
    } else if (key === 'r') {
      if (!isPending) return
      e.preventDefault()
      if (canReject) setMode('reject')
    } else if (key === 'j' || key === 'ArrowDown' || key === 'k' || key === 'ArrowUp') {
      e.preventDefault()
      neighbourCard(el, key === 'j' || key === 'ArrowDown' ? 1 : -1, false)?.focus()
    }
  }

  const handleSaveDraft = async () => {
    const r = await actions.saveDraft(a.id, draftText, seenVersion)
    if (r.ok) {
      const nextVersion =
        (r.body as { approval?: { draft_version?: number } } | null)?.approval?.draft_version ??
        seenVersion + 1
      setSeenVersion(nextVersion)
      onAckStaleVersion?.(nextVersion)
      setEditing(false)
      toast.success('草稿已保存')
    }
  }

  const handleRedraft = async () => {
    if (busy || !note.trim()) return
    const r = await actions.redraft(a.id, note.trim(), seenVersion)
    if (r.ok) {
      setNote('')
      setMode('none')
      toast.message('已发给它重写')
    }
  }

  const handleReject = async () => {
    // Enter in the note field bypasses the disabled button: never send a second decision.
    if (busy) return
    const how = (isNodeCard && nodeDecision(a.options, 'reject')) || { action: 'reject' as const }
    const r = await actions.decide(a, seenVersion, { ...how, ...(note.trim() ? { note: note.trim() } : {}) })
    if (r.ok) {
      setNote('')
      setMode('none')
      toast.message('已拒绝')
    }
  }

  const handleSnooze = async (until: 'tonight' | 'morning' | 'monday') => {
    const r = await actions.snooze(a.id, until)
    if (r.ok) {
      setMode('none')
      toast.message('已暂缓，届时再提醒你')
    }
  }

  const handleRetrySend = async () => {
    // awaiting_auth: ask the hub again now (it also rechecks by itself every 30 s)
    if (busy || !(isFailedDelivery || isAwaitingAuth)) return
    const r = await actions.retryApproval(a.id)
    if (r.ok) toast.success('已重新排队发送')
  }

  const handleDismissDelivery = () => {
    if (!onDismissDelivery) return
    onDismissDelivery()
    toast.message('已收起这条外发提醒', {
      action: {
        label: '撤销',
        onClick: () => undismissApprovalDelivery(a.id),
      },
    })
  }

  const targetSummary = useMemo(() => {
    if (!a.target) return null
    if (typeof a.target === 'string') return a.target
    if (typeof a.target === 'object') {
      const o = a.target as Record<string, unknown>
      const name = o.name ?? o.title ?? o.chat_id ?? o.chat ?? o.to ?? o.email
      if (typeof name === 'string') return name
    }
    return null
  }, [a.target])

  const defaultRecentCount = compact ? 2 : 3
  const shownRecentLines = expandContext
    ? view.contextSection.recentLines
    : view.contextSection.recentLines.slice(-defaultRecentCount)
  const hasHiddenRecent = view.contextSection.recentLines.length > defaultRecentCount
  const activeCopyText = editing ? draftText : view.payloadSection.text

  const renderContextBlock = () => {
    if (!view.contextSection.hasContent) return null
    const { channelName, place, sender, triggerText, recentLines, linkVerdict } = view.contextSection
    const sourceLabel = [channelName, place, sender].filter(Boolean).join(' · ')
    return (
      <div
        data-testid={`approval-sec-context-${a.id}`}
        className={`rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/55 flex flex-col gap-2 ${
          compact ? 'p-2.5 text-xs' : 'p-3 text-[13px]'
        }`}
      >
        <div className="flex items-center justify-between gap-2 flex-wrap">
          <div className="flex items-center gap-2 min-w-0 flex-wrap">
            <span className="text-xs font-semibold text-[var(--ink-secondary)]">背景上下文</span>
            {sourceLabel ? (
              <span className="text-xs px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-surface)] border border-[var(--border-subtle)] text-[var(--ink-secondary)] truncate max-w-[360px]">
                {sourceLabel}
              </span>
            ) : null}
          </div>
          {linkVerdict ? (
            <button
              type="button"
              data-testid={`approval-origin-link-${a.id}`}
              onClick={() => askLink(linkVerdict, '查看原消息')}
              className="ut-btn-ghost px-2 py-0.5 text-xs text-[var(--accent)] inline-flex items-center gap-1 shrink-0"
            >
              <span>查看原消息</span>
              <Icon name="external" size={11} />
            </button>
          ) : null}
        </div>

        {triggerText ? (
          <div className="border-l-2 border-[var(--accent)]/55 pl-2.5 py-0.5 text-[var(--ink-primary)] leading-relaxed whitespace-pre-wrap break-words select-text">
            {triggerText}
          </div>
        ) : null}

        {shownRecentLines.length > 0 ? (
          <div className="flex flex-col gap-1 pt-0.5">
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs text-[var(--ink-tertiary)]">近期语境</span>
              {hasHiddenRecent ? (
                <button
                  type="button"
                  onClick={() => setExpandContext((v) => !v)}
                  className="text-xs text-[var(--accent)] hover:underline"
                >
                  {expandContext ? '收起' : `展开更多语境（共 ${recentLines.length} 条）`}
                </button>
              ) : null}
            </div>
            <div className="flex flex-col gap-0.5 text-xs text-[var(--ink-secondary)] leading-relaxed">
              {shownRecentLines.map((line, idx) => (
                <div key={`${idx}-${line.slice(0, 24)}`} className="whitespace-pre-wrap break-words">
                  · {line}
                </div>
              ))}
            </div>
          </div>
        ) : null}
      </div>
    )
  }

  return (
    <div
      ref={rootRef}
      data-testid={`approval-card-${a.id}`}
      data-state={busy ? 'busy' : a.status}
      data-delivery={deliveryStatus ?? undefined}
      data-approval-nav={isPending ? 'pending' : undefined}
      tabIndex={isPending ? 0 : -1}
      aria-keyshortcuts={isPending ? 'A R J K' : undefined}
      onFocus={() => setCardFocused(true)}
      onBlur={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setCardFocused(false)
      }}
      onKeyDown={onCardKeyDown}
      className={`group ut-card flex flex-col gap-2.5 outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)]/45 ${compact ? 'p-3.5' : 'p-4'} ${headerMeta.cardBorder} ${settledCue === 'ok' ? 'ut-settled ut-settled-ok' : settledCue === 'accent' ? 'ut-settled' : ''}`}
    >
      {/* Header */}
      <div className="flex items-start justify-between gap-2">
        <div className="min-w-0">
          <div className="flex items-center gap-2 flex-wrap">
            <span className={`inline-flex items-center gap-1 px-2 py-0.5 rounded-[var(--r-micro)] border text-xs font-medium ${headerMeta.tone}`}>
              {headerMeta.dot ? <span className={`w-1.5 h-1.5 rounded-full ${headerMeta.dot}`} /> : null}
              {headerMeta.text}
            </span>
            <span className="text-xs text-[var(--ink-tertiary)] font-medium">
              {view.isDowngradedReminder ? '要你自己回 · 提醒' : KIND_LABEL[a.kind] ?? a.kind}
            </span>
            {a.channel ? (
              <span className="text-xs text-[var(--ink-tertiary)] font-mono">{a.channel}</span>
            ) : null}
            {a.snooze ? (
              <span className="text-xs px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] text-[var(--ink-tertiary)]">
                已暂缓
              </span>
            ) : null}
          </div>
          <div className="mt-1.5 text-[14px] font-semibold text-[var(--ink-primary)] leading-snug break-words">
            {a.title || targetSummary || `审批 #${a.id}`}
          </div>
          {!view.isSend && targetSummary && a.title && targetSummary !== a.title ? (
            <div className="text-xs text-[var(--ink-tertiary)] mt-0.5 truncate">对象：{targetSummary}</div>
          ) : null}
          {view.isSend && !view.contextSection.hasContent && view.contextSection.originHint ? (
            <div className="text-xs text-[var(--ink-tertiary)] mt-0.5">{view.contextSection.originHint}</div>
          ) : null}
        </div>
        <div className="flex items-center gap-1 shrink-0">
          <span className="text-xs text-[var(--ink-tertiary)] ut-num">{fmtTime(a.ts)}</span>
          {onInspect ? (
            <button
              type="button"
              onClick={onInspect}
              title="在右侧检查器打开"
              className="p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)]"
            >
              <Icon name="inspector" size={14} />
            </button>
          ) : null}
        </div>
      </div>

      {/* Send card: 3-section structured layout */}
      {view.isSend ? (
        <div className="flex flex-col gap-2.5">
          {/* Section 1: Context (omitted cleanly when historical card has no context) */}
          {renderContextBlock()}

          {/* Section 2: Recipient, Identity, Draft/Final Payload, Copy & Checks */}
          <div
            data-testid={`approval-sec-payload-${a.id}`}
            className={`rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/35 flex flex-col gap-2 ${
              compact ? 'p-2.5' : 'p-3'
            }`}
          >
            <div className="flex items-center justify-between gap-2 flex-wrap">
              <div className="flex items-center gap-1.5 min-w-0 flex-wrap">
                <span className="text-xs font-medium text-[var(--ink-primary)] break-words">
                  发给：{view.payloadSection.recipientLabel}
                </span>
                <span
                  className={`inline-flex items-center px-1.5 py-0.5 rounded-[var(--r-micro)] border text-xs font-medium ${
                    view.payloadSection.identity === 'user'
                      ? 'bg-[var(--status-pending-bg)] text-[var(--status-warn)] border-[var(--status-warn)]/25'
                      : 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)] border-[var(--border-subtle)]'
                  }`}
                >
                  {view.payloadSection.identityLabel}
                </span>
              </div>
              {activeCopyText ? (
                <CopyTextButton text={activeCopyText} label="复制原文" testId={`copy-draft-${a.id}`} />
              ) : null}
            </div>

            {editing ? (
              <div className="flex flex-col gap-2">
                <textarea
                  value={draftText}
                  onChange={(e) => setDraftText(e.target.value)}
                  rows={5}
                  className="w-full p-2.5 rounded-[var(--r-inset)] border border-[var(--accent)] bg-[var(--bg-surface)] text-[13px] leading-relaxed text-[var(--ink-primary)] focus:outline-none resize-y"
                />
                <div className="flex items-center justify-between">
                  <span className="text-xs text-[var(--ink-tertiary)]">版本 v{a.draft_version} · 保存后会更新草稿版本</span>
                  <div className="flex gap-1.5">
                    <button
                      type="button"
                      onClick={() => {
                        setEditing(false)
                        setDraftText(a.draft ?? '')
                      }}
                      className="ut-btn-ghost px-2.5 py-1 text-xs"
                    >
                      取消
                    </button>
                    <button
                      type="button"
                      disabled={Boolean(busy)}
                      onClick={() => void handleSaveDraft()}
                      className="ut-btn-primary px-3 py-1 text-xs font-medium"
                    >
                      保存草稿
                    </button>
                  </div>
                </div>
              </div>
            ) : (
              <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3 py-2.5 text-[13px] leading-relaxed text-[var(--ink-primary)] whitespace-pre-wrap break-words select-text">
                {view.payloadSection.text || '（无正文）'}
              </div>
            )}

            {view.payloadSection.checkHits.length > 0 ? (
              <div
                data-testid={`approval-checks-${a.id}`}
                className="rounded-[var(--r-inset)] border border-[var(--status-warn)]/30 bg-[var(--status-pending-bg)] px-2.5 py-2 text-xs text-[var(--status-warn)] flex items-start gap-1.5 leading-relaxed"
              >
                <Icon name="alert" size={13} className="mt-0.5 shrink-0" />
                <span className="break-words">承诺与边界提醒：{view.payloadSection.checkHits.join('；')}</span>
              </div>
            ) : null}
          </div>

          {/* 发送条件 (S3): known before approving that sending as me won't go out now */}
          {sendBlock ? (
            <div
              data-testid={`send-condition-${a.id}`}
              data-block={sendBlock.reason_code}
              className="rounded-[var(--r-inset)] border border-[var(--status-warn)]/35 bg-[var(--status-pending-bg)] px-3 py-2 flex items-center justify-between gap-2 flex-wrap text-xs text-[var(--status-warn)]"
            >
              <div className="flex items-start gap-1.5 min-w-0 leading-relaxed">
                <Icon name="alert" size={13} className="mt-0.5 shrink-0" />
                <span data-testid={`send-condition-text-${a.id}`} className="font-medium break-words">
                  {sendBlock.title}：现在批准不会马上发出
                </span>
              </div>
              <button
                type="button"
                data-testid={`send-condition-fix-${a.id}`}
                onClick={() => requestOpenSettings(sendBlock.action_hint)}
                className="ut-btn-sec px-2.5 py-1 text-xs text-[var(--ink-primary)] inline-flex items-center gap-1 shrink-0"
              >
                <span>去授权（设置 › 外部连接）</span>
                <Icon name="external" size={11} />
              </button>
            </div>
          ) : null}

          {/* Section 3: Follow-up on Approve / Reject / Timeout (collapsed behind toggle in compact mode) */}
          {isPending ? (
            <div
              data-testid={`approval-sec-followup-${a.id}`}
              className="rounded-[var(--r-inset)] border border-[var(--border-subtle)]/80 bg-[var(--bg-subtle)]/30 px-3 py-2 flex flex-col gap-1 text-xs text-[var(--ink-secondary)] leading-relaxed"
            >
              {compact ? (
                <button
                  type="button"
                  data-testid={`approval-followup-toggle-${a.id}`}
                  aria-expanded={showFollowUp}
                  onClick={() => setShowFollowUp((v) => !v)}
                  className="w-full flex items-center justify-between gap-2 flex-wrap text-left"
                >
                  <span className="inline-flex items-center gap-1 text-xs font-medium text-[var(--ink-secondary)]">
                    <Icon name={showFollowUp ? 'chevronDown' : 'chevron'} size={12} className="text-[var(--ink-tertiary)]" />
                    <span>批准或不批的后续</span>
                  </span>
                  <span className="inline-flex items-center gap-1.5 shrink-0">
                    {view.followUpSection.matterLabel ? (
                      <span className="text-xs px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)]">
                        关联：{view.followUpSection.matterLabel}
                      </span>
                    ) : null}
                    <span className="text-xs text-[var(--ink-tertiary)]">{showFollowUp ? '收起' : '展开说明'}</span>
                  </span>
                </button>
              ) : (
                <div className="flex items-center justify-between gap-2 flex-wrap">
                  <span className="text-xs font-semibold text-[var(--ink-secondary)]">批准或不批的后续</span>
                  {view.followUpSection.matterLabel ? (
                    <span className="text-xs px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)]">
                      关联：{view.followUpSection.matterLabel}
                    </span>
                  ) : null}
                </div>
              )}
              {!compact || showFollowUp ? (
                <>
                  <div className="break-words">· {view.followUpSection.onApprove}</div>
                  <div className="break-words">· {view.followUpSection.onTimeoutOrReject}</div>
                </>
              ) : null}
            </div>
          ) : null}
        </div>
      ) : (
        <>
          {/* #105 Downgraded reminder card: reuse context block + clear reason banner */}
          {view.isDowngradedReminder ? (
            <div className="flex flex-col gap-2">
              {renderContextBlock()}
              <div className="rounded-[var(--r-inset)] border border-[var(--status-warn)]/30 bg-[var(--status-pending-bg)] px-3 py-2 text-xs text-[var(--status-warn)] flex items-start gap-1.5 leading-relaxed">
                <Icon name="alert" size={13} className="mt-0.5 shrink-0" />
                <span className="break-words">
                  未自动起草原因：{view.contextSection.notDraftedReason}（请到原处自行回复）
                </span>
              </div>
            </div>
          ) : null}

          {/* Non-send Draft (untrusted plain text only) */}
          {a.draft !== null && a.draft !== undefined ? (
            editing ? (
              <div className="flex flex-col gap-2">
                <textarea
                  value={draftText}
                  onChange={(e) => setDraftText(e.target.value)}
                  rows={5}
                  className="w-full p-2.5 rounded-[var(--r-inset)] border border-[var(--accent)] bg-[var(--bg-surface)] text-[13px] leading-relaxed text-[var(--ink-primary)] focus:outline-none resize-y"
                />
                <div className="flex items-center justify-between">
                  <span className="text-xs text-[var(--ink-tertiary)]">版本 v{a.draft_version} · 保存后会更新草稿版本</span>
                  <div className="flex gap-1.5">
                    <button type="button" onClick={() => { setEditing(false); setDraftText(a.draft ?? '') }} className="ut-btn-ghost px-2.5 py-1 text-xs">
                      取消
                    </button>
                    <button type="button" disabled={Boolean(busy)} onClick={() => void handleSaveDraft()} className="ut-btn-primary px-3 py-1 text-xs font-medium">
                      保存草稿
                    </button>
                  </div>
                </div>
              </div>
            ) : (
              <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/60 px-3 py-2.5 text-[13px] leading-relaxed text-[var(--ink-primary)] whitespace-pre-wrap break-words select-text">
                {a.draft}
              </div>
            )
          ) : null}

          {/* Node Permission Request Detail (plain text + DiffView) */}
          {detail.tool || detail.command || detail.path || detail.raw || detail.args ? (
            <div className="flex flex-col gap-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/50 p-3 text-xs">
              {detail.tool ? (
                <div className="flex items-center gap-2">
                  <span className="text-[var(--ink-tertiary)] shrink-0">工具</span>
                  <span className="font-mono font-medium text-[var(--ink-primary)]">{detail.tool}</span>
                  {detail.cwd ? <span className="font-mono text-xs text-[var(--ink-tertiary)] truncate">({detail.cwd})</span> : null}
                </div>
              ) : null}
              {detail.path ? (
                <div className="flex items-center gap-2">
                  <span className="text-[var(--ink-tertiary)] shrink-0">路径</span>
                  <span className="font-mono text-[var(--ink-primary)] break-all">{detail.path}</span>
                </div>
              ) : null}
              {detail.command ? <CodeBlock text={detail.command} lang="bash" /> : null}
              {detail.args && !detail.command ? <CodeBlock text={detail.args} lang="json" /> : null}
              {detail.raw ? <CodeBlock text={detail.raw} lang="text" /> : null}
              {a.request_blob && !fullReq ? (
                <div className="flex items-center gap-2 pt-1">
                  <button
                    type="button"
                    disabled={loadingBlob}
                    onClick={() => void loadFullRequest()}
                    className="ut-btn-ghost px-2.5 py-1 text-xs"
                  >
                    {loadingBlob ? '正在拉取完整内容…' : `查看完整请求（${Math.ceil(a.request_blob.size / 1024)} KB）`}
                  </button>
                  {blobErr ? <span className="text-xs text-[var(--status-danger)]">{blobErr}</span> : null}
                </div>
              ) : null}
              {fullReq ? <CodeBlock text={fullReq} lang="text" /> : null}
            </div>
          ) : null}

          {parsedDiff ? <DiffView diff={parsedDiff} /> : null}

          {/* AskUserQuestion */}
          {isAsk && isPending ? (
            <AskQuestions questions={detail.questions} picks={picks} onChange={setPicks} disabled={Boolean(busy)} />
          ) : null}
        </>
      )}

      {/* Delivery status banners (5 states for approved send cards) */}
      {view.isSend && a.status === 'approved' && a.delivery ? (
        isInFlight ? (
          <div
            data-testid={`delivery-banner-${a.id}`}
            className="rounded-[var(--r-inset)] border border-[var(--accent)]/30 bg-[var(--accent-soft)]/50 px-3 py-2 flex items-center justify-between gap-2 text-xs text-[var(--accent)]"
          >
            <div className="flex items-center gap-2 min-w-0">
              <span className="w-2 h-2 rounded-full bg-[var(--accent)] animate-pulse shrink-0" />
              <span className="break-words">
                已进入发件箱，正在通过 {channelDisplayName(a.channel)} 投递…
              </span>
            </div>
            <CopyTextButton text={view.payloadSection.text} label="复制原文" testId={`copy-approved-${a.id}`} />
          </div>
        ) : isAwaitingAuth ? (
          <div
            data-testid={`delivery-banner-${a.id}`}
            data-delivery="awaiting_auth"
            className="rounded-[var(--r-inset)] border border-[var(--status-warn)]/35 bg-[var(--status-pending-bg)] px-3 py-2.5 flex flex-col gap-2 text-xs text-[var(--status-warn)]"
          >
            <div className="flex items-start gap-2 leading-relaxed">
              <span className="w-2 h-2 rounded-full bg-[var(--status-warn)] mt-1 shrink-0" />
              <div className="min-w-0 flex-1 flex flex-col gap-0.5">
                <div data-testid={`delivery-await-auth-${a.id}`} className="font-medium break-words">
                  {awaitingAuthLines(a.delivery).title}
                </div>
                {awaitingAuthLines(a.delivery).reason ? (
                  <div className="text-[var(--ink-secondary)] break-words">{awaitingAuthLines(a.delivery).reason}</div>
                ) : null}
                <div className="text-[var(--ink-tertiary)] break-words">
                  已批准的原文不变，授权恢复后约 30 秒内自动发出一次，不用再批。
                </div>
              </div>
            </div>
            <div className="flex items-center flex-wrap gap-1.5 pt-0.5">
              {a.delivery.action_hint ? (
                <button
                  type="button"
                  data-testid={`delivery-fix-${a.id}`}
                  onClick={() => requestOpenSettings(a.delivery!.action_hint!)}
                  className="ut-btn-primary px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1"
                >
                  <span>去授权（设置 › 外部连接）</span>
                  <Icon name="external" size={11} />
                </button>
              ) : null}
              <button
                type="button"
                data-testid={`retry-send-${a.id}`}
                disabled={Boolean(busy)}
                onClick={() => void handleRetrySend()}
                className="ut-btn-ghost px-2.5 py-1.5 text-xs text-[var(--ink-primary)] inline-flex items-center gap-1"
              >
                <Icon name="refresh" size={12} />
                <span>{busy ? '正在询问…' : '已授权，现在就发'}</span>
              </button>
              <CopyTextButton
                text={view.payloadSection.text}
                label="复制原文"
                testId={`copy-approved-${a.id}`}
              />
            </div>
          </div>
        ) : isFailedDelivery ? (
          <div
            data-testid={`delivery-banner-${a.id}`}
            className="rounded-[var(--r-inset)] border border-[var(--status-danger)]/35 bg-[var(--status-danger-bg)] px-3 py-2.5 flex flex-col gap-2 text-xs text-[var(--status-danger)]"
          >
            <div className="flex items-start gap-2 leading-relaxed">
              <Icon name="alert" size={14} className="mt-0.5 shrink-0" />
              <div className="min-w-0 flex-1 flex flex-col gap-1">
                <div className="font-medium break-words">
                  {describeDeliveryError(a.channel, a.delivery.status, a.delivery.error)}
                </div>
                {a.delivery.error &&
                a.delivery.error.trim() &&
                describeDeliveryError(a.channel, a.delivery.status, a.delivery.error) !== a.delivery.error.trim() ? (
                  <div className="font-mono text-xs opacity-85 break-all">{a.delivery.error}</div>
                ) : null}
              </div>
            </div>
            <div className="flex items-center flex-wrap gap-1.5 pt-0.5">
              <button
                type="button"
                data-testid={`retry-send-${a.id}`}
                disabled={Boolean(busy)}
                onClick={() => void handleRetrySend()}
                className="ut-btn-primary px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1"
              >
                <Icon name="refresh" size={12} />
                <span>{busy ? '正在重入队…' : '重试发送'}</span>
              </button>
              {a.delivery.action_hint ? (
                <button
                  type="button"
                  data-testid={`delivery-fix-${a.id}`}
                  onClick={() => requestOpenSettings(a.delivery!.action_hint!)}
                  className="ut-btn-sec px-2.5 py-1.5 text-xs text-[var(--ink-primary)] inline-flex items-center gap-1"
                >
                  <span>去设置 › 外部连接</span>
                  <Icon name="external" size={11} />
                </button>
              ) : null}
              <CopyTextButton
                text={view.payloadSection.text}
                label="一键复制原文"
                testId={`copy-approved-${a.id}`}
                className="ut-btn-sec px-2.5 py-1.5 text-xs text-[var(--ink-primary)] inline-flex items-center gap-1"
              />
              {onDismissDelivery ? (
                <button
                  type="button"
                  data-testid={`dismiss-delivery-${a.id}`}
                  onClick={handleDismissDelivery}
                  className="ut-btn-ghost px-2.5 py-1.5 text-xs text-[var(--ink-secondary)] ml-auto"
                >
                  已手动处理，收起
                </button>
              ) : null}
            </div>
          </div>
        ) : isUnknownDelivery ? (
          <div
            data-testid={`delivery-banner-${a.id}`}
            className="rounded-[var(--r-inset)] border border-[var(--status-warn)]/35 bg-[var(--status-pending-bg)] px-3 py-2.5 flex flex-col gap-2 text-xs text-[var(--status-warn)]"
          >
            <div className="flex items-start gap-2 leading-relaxed">
              <Icon name="alert" size={14} className="mt-0.5 shrink-0" />
              <div className="min-w-0 flex-1 flex flex-col gap-1">
                <div className="font-medium break-words">
                  发信回执不明（消息可能已发出）。为防重复发送两条，系统不自动重发且不提供重试按钮；请先到原渠道确认对方是否已收到，确认未发再复制补发。
                </div>
                {a.delivery.error ? (
                  <div className="font-mono text-xs opacity-85 break-all">{a.delivery.error}</div>
                ) : null}
              </div>
            </div>
            <div className="flex items-center flex-wrap gap-1.5 pt-0.5">
              <CopyTextButton
                text={view.payloadSection.text}
                label="一键复制原文"
                testId={`copy-approved-${a.id}`}
                className="ut-btn-sec px-2.5 py-1.5 text-xs text-[var(--ink-primary)] inline-flex items-center gap-1"
              />
              {onDismissDelivery ? (
                <button
                  type="button"
                  data-testid={`dismiss-delivery-${a.id}`}
                  onClick={handleDismissDelivery}
                  className="ut-btn-ghost px-2.5 py-1.5 text-xs text-[var(--ink-secondary)] ml-auto"
                >
                  已确认，收起
                </button>
              ) : null}
            </div>
          </div>
        ) : isSentDelivery ? (
          <div
            data-testid={`delivery-banner-${a.id}`}
            className="text-xs text-[var(--status-ok)] flex items-center gap-1.5"
          >
            <Icon name="check" size={12} />
            <span>已于 {fmtTime(a.delivery.ts)} 送达</span>
          </div>
        ) : isExpiredDelivery ? (
          <div
            data-testid={`delivery-banner-${a.id}`}
            className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/60 px-3 py-2 flex items-center justify-between gap-2 text-xs text-[var(--ink-secondary)]"
          >
            <span>超过发送时限未发出，已自动作废</span>
            <CopyTextButton
              text={view.payloadSection.text}
              label="一键复制原文"
              testId={`copy-approved-${a.id}`}
            />
          </div>
        ) : null
      ) : a.delivery ? (
        <div className="text-xs text-[var(--ink-tertiary)] flex items-center gap-2">
          <span>投递状态：{a.delivery.status}</span>
          {a.delivery.error ? <span className="text-[var(--status-danger)]">{a.delivery.error}</span> : null}
        </div>
      ) : null}

      {a.decide_note ? (
        <div className="text-xs text-[var(--ink-secondary)]">备注：{a.decide_note}</div>
      ) : null}

      {!hideRefusalBanner ? <RefusalBanner op={refusal} /> : null}

      {/* Stale-draft guard: if draft_version updated in background, lock approve until user confirms reading */}
      {isStaleDraft ? (
        <div
          data-testid={`approval-stale-${a.id}`}
          className="ut-reveal rounded-[var(--r-inset)] border border-[var(--status-warn)]/35 bg-[var(--status-pending-bg)] px-3 py-2 flex items-center justify-between gap-2 flex-wrap text-xs text-[var(--status-warn)]"
        >
          <div className="flex items-start gap-1.5 min-w-0 leading-relaxed">
            <Icon name="alert" size={13} className="mt-0.5 shrink-0" />
            <span className="break-words">草稿已更新至第 {a.draft_version} 版，请先确认上方最新正文后再决定。</span>
          </div>
          <button
            type="button"
            data-testid={`approval-ack-stale-${a.id}`}
            onClick={() => {
              setSeenVersion(a.draft_version)
              onAckStaleVersion?.(a.draft_version)
              setMode('none')
            }}
            className="ut-btn-sec px-2.5 py-1 text-xs font-medium text-[var(--ink-primary)] shrink-0"
          >
            草稿刚更新，点此确认已看过
          </button>
        </div>
      ) : null}

      {/* Action Bar */}
      {isPending ? (
        <div className="flex flex-col gap-2 pt-1 border-t border-[var(--border-subtle)]">
          <div className="flex items-center flex-wrap gap-1.5">
            <button
              type="button"
              data-testid={`approve-${a.id}`}
              disabled={Boolean(busy) || isStaleDraft || (isAsk && !askAnswers)}
              onClick={() => void handleApprove()}
              className="ut-btn-primary px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1.5"
            >
              <Icon name="check" size={13} />
              <span>
                {busy
                  ? '处理中…'
                  : isAsk
                    ? '提交回答'
                    : view.isDowngradedReminder
                      ? '知道了'
                      : editing && draftText !== (a.draft ?? '')
                        ? view.isSend
                          ? '保存并批准发送'
                          : '保存并批准'
                        : view.isSend
                          ? '批准并发送'
                          : '批准通过'}
              </span>
              <kbd className="ut-kbd !py-0.5 !px-1 opacity-75" aria-hidden="true">A</kbd>
            </button>

            {a.draft != null && !editing ? (
              <button
                type="button"
                disabled={Boolean(busy) || isStaleDraft}
                onClick={() => setEditing(true)}
                className="ut-btn-ghost px-2.5 py-1.5 text-xs inline-flex items-center gap-1"
              >
                <Icon name="edit" size={12} />
                <span>编辑草稿</span>
              </button>
            ) : null}

            {a.kind === 'send' || a.kind === 'plan' ? (
              <button
                type="button"
                disabled={Boolean(busy) || isStaleDraft}
                onClick={() => setMode(mode === 'redraft' ? 'none' : 'redraft')}
                className="ut-btn-ghost px-2.5 py-1.5 text-xs"
              >
                让它重写
              </button>
            ) : null}

            {!view.isDowngradedReminder ? (
              <button
                type="button"
                disabled={Boolean(busy)}
                onClick={() => setMode(mode === 'snooze' ? 'none' : 'snooze')}
                className="ut-btn-ghost px-2.5 py-1.5 text-xs"
              >
                暂缓
              </button>
            ) : null}

            {!view.isDowngradedReminder ? (
              <button
                type="button"
                data-testid={`reject-${a.id}`}
                disabled={Boolean(busy)}
                onClick={() => setMode(mode === 'reject' ? 'none' : 'reject')}
                className="ut-btn-ghost px-2.5 py-1.5 text-xs text-[var(--status-danger)] hover:bg-[var(--status-danger)]/8 ml-auto inline-flex items-center gap-1.5"
              >
                <span>拒绝</span>
                <kbd className="ut-kbd !py-0.5 !px-1 opacity-75" aria-hidden="true">R</kbd>
              </button>
            ) : null}
          </div>

          {mode === 'confirm_approve' ? (
            <div
              data-testid={`approval-confirm-bar-${a.id}`}
              className="ut-reveal rounded-[var(--r-inset)] border border-[var(--status-warn)]/35 bg-[var(--status-pending-bg)] px-3 py-2 flex items-center justify-between gap-2 flex-wrap text-xs"
            >
              <span className="text-[var(--status-warn)] leading-relaxed">
                此草稿命中承诺与边界提醒，确认核对无误后{view.isSend ? '批准并发送' : '批准通过'}？
              </span>
              <div className="flex items-center gap-1.5 shrink-0">
                <button
                  type="button"
                  data-testid={`approve-confirm-${a.id}`}
                  disabled={Boolean(busy) || isStaleDraft}
                  onClick={() => void executeApprove()}
                  className="px-3 py-1 rounded-[var(--r-btn)] bg-[var(--status-warn)] text-white text-xs font-medium disabled:opacity-50"
                >
                  {busy ? '处理中…' : view.isSend ? '确认批准并发送' : '确认批准'}
                </button>
                <button
                  type="button"
                  onClick={() => setMode('none')}
                  className="ut-btn-ghost px-2 py-1 text-xs"
                >
                  取消
                </button>
              </div>
            </div>
          ) : null}

          {sendBlock ? (
            <div data-testid={`approve-note-${a.id}`} className="text-xs text-[var(--status-warn)] leading-relaxed">
              授权后自动发送：现在批准，这张卡先等授权；授权恢复后约 30 秒内自动发出一次，不用再点。
            </div>
          ) : null}

          <div
            data-testid={`approval-keys-hint-${a.id}`}
            data-focused={cardFocused ? 'true' : 'false'}
            className={`text-xs text-[var(--ink-tertiary)] transition-opacity duration-150 ${
              compact
                ? cardFocused
                  ? 'opacity-100'
                  : 'opacity-0 group-focus-within:opacity-100 pointer-events-none select-none'
                : ''
            }`}
          >
            选中卡片后：A 批准 · R 拒绝 · J / K 下一张 / 上一张
          </div>

          {mode === 'redraft' || mode === 'reject' ? (
            <div key={mode} className="ut-reveal flex items-center gap-1.5">
              <input
                type="text"
                autoFocus
                data-testid={`approval-note-${a.id}`}
                aria-label={mode === 'redraft' ? '重写要求' : '拒绝原因'}
                value={note}
                onChange={(e) => setNote(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Escape') {
                    // Collapse the note row only; don't also clear the inspector selection.
                    e.preventDefault()
                    setMode('none')
                    rootRef.current?.focus()
                  } else if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) {
                    if (mode === 'redraft') void handleRedraft()
                    else void handleReject()
                  }
                }}
                placeholder={mode === 'redraft' ? '说一句怎么改（如：语气更客气一点）…' : '拒绝原因（可选）…'}
                className="flex-1 px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs focus:outline-none focus:border-[var(--accent)]"
              />
              <button
                type="button"
                disabled={Boolean(busy) || (mode === 'redraft' && !note.trim())}
                onClick={() => (mode === 'redraft' ? void handleRedraft() : void handleReject())}
                className={mode === 'reject' ? 'px-3 py-1.5 rounded-[var(--r-inset)] bg-[var(--status-danger)] text-white text-xs font-medium' : 'ut-btn-primary px-3 py-1.5 text-xs font-medium'}
              >
                {mode === 'redraft' ? '发给它改' : '确认拒绝'}
              </button>
            </div>
          ) : null}

          {mode === 'snooze' ? (
            <div className="ut-reveal flex items-center gap-1.5 flex-wrap">
              <span className="text-xs text-[var(--ink-tertiary)] mr-1">暂缓到：</span>
              {SNOOZE_OPTS.map((s) => (
                <button
                  key={s.id}
                  type="button"
                  disabled={Boolean(busy)}
                  onClick={() => void handleSnooze(s.id)}
                  className="ut-btn-ghost px-2.5 py-1 text-xs"
                >
                  {s.label}
                </button>
              ))}
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  )
}
