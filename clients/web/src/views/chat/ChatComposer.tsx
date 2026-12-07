import { useEffect, useMemo, useRef, useState, type RefObject } from 'react'
import type { Input, Run } from '../../../../../protocol/api/entities.ts'
import type { Op } from '../../../../shared/src/conn/writes.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { actions, conn, store, type useConn } from '../../conn/client.ts'
import { useList } from '../../store/hooks.ts'
import { fmtBytes, type DraftAttachment } from '../../components/chat/attachments.ts'
import { FoldedPasteBar, shouldFoldPaste, type FoldedPaste } from '../../components/chat/FoldedPasteChip.tsx'
import {
  DEFAULT_SLASH_COMMANDS,
  filterSlashCommands,
  handleSlashKeyDown,
  SlashPopover,
  type SlashCommand,
} from '../../components/chat/SlashPopover.tsx'
import { TierSwitcher, type ChatTier, type TierOption } from '../../components/chat/TierSwitcher.tsx'
import { FloatingPopover } from '../../components/ui.tsx'
import { useReconnectingBannerVisible } from '../../components/ReconnectingBanner.tsx'
import { isWithinImeGrace } from '../../lib/approvals.ts'
import { summarizeQueuedInput } from '../../lib/chat-ergonomics.ts'
import { Icon } from '../../lib/icons.tsx'
import {
  applyMentionSelection,
  buildMentionCandidates,
  detectMentionTrigger,
  handleMentionKeyDown,
  type MentionCandidate,
  type MentionTag,
} from '../../lib/mention.ts'
import { usePrefs } from '../../lib/prefs.ts'
import { RefusalBanner, useTarget } from '../../lib/runtime.tsx'
import { formatExecutorChipLabel, type SpecialistProfile } from '../../lib/sidebar-topology.ts'
import type { SettingsPane } from '../../lib/workbench.ts'

const COMPOSER_MIN_PX = 28
/** about 12 lines, never more than 40% of the window so the conversation stays visible */
function composerMaxPx(): number {
  return Math.round(Math.min(320, window.innerHeight * 0.4))
}

function mentionTagClass(tag: MentionTag, active: boolean): string {
  const mono = /^[a-z0-9_-]+$/i.test(tag.text) ? 'font-mono' : ''
  const base = `${mono} px-1.5 py-[2.5px] rounded-[var(--r-micro)] text-xs leading-none whitespace-nowrap`
  if (active) {
    return `${base} bg-[var(--accent)]/14 text-[var(--accent)] border border-[var(--accent)]/25`
  }
  if (tag.tone === 'accent') {
    return `${base} bg-[var(--accent-soft)] text-[var(--accent)]`
  }
  if (tag.tone === 'warn') {
    return `${base} bg-[var(--status-pending-bg)] text-[var(--status-warn)]`
  }
  return `${base} bg-[var(--bg-subtle)] text-[var(--ink-tertiary)]`
}

function MentionPopover({
  open,
  query,
  candidates,
  focusedIndex,
  onFocusedIndexChange,
  onSelect,
  onClose,
  anchor,
  isComposingRef,
}: {
  open: boolean
  query: string
  candidates: readonly MentionCandidate[]
  focusedIndex: number
  onFocusedIndexChange: (index: number) => void
  onSelect: (candidate: MentionCandidate) => void
  onClose: () => void
  anchor: RefObject<HTMLElement | null>
  isComposingRef: RefObject<boolean>
}) {
  const focusedRef = useRef<HTMLButtonElement>(null)

  // Keep showing the last active snapshot while Base UI animates out so exit never flashes stale rows.
  const shown = useRef<{ query: string; focusedIndex: number; candidates: readonly MentionCandidate[] }>({
    query,
    focusedIndex,
    candidates,
  })
  if (open) shown.current = { query, focusedIndex, candidates }
  const viewQuery = open ? query : shown.current.query
  const viewIndex = open ? focusedIndex : shown.current.focusedIndex
  const viewCandidates = open ? candidates : shown.current.candidates

  useEffect(() => {
    if (!open || candidates.length === 0) return
    if (focusedIndex < 0 || focusedIndex >= candidates.length) onFocusedIndexChange(0)
  }, [open, candidates.length, focusedIndex, onFocusedIndexChange])

  useEffect(() => {
    if (!open) return
    focusedRef.current?.scrollIntoView({ block: 'nearest' })
  }, [open, focusedIndex])

  return (
    <FloatingPopover
      open={open}
      anchor={anchor}
      side="top"
      align="start"
      sideOffset={8}
      collisionPadding={8}
      initialFocus={false}
      finalFocus={false}
      role="listbox"
      ariaLabel="提及专项幕僚或主线"
      testId="mention-popover"
      className="w-[min(420px,calc(100vw-40px))]"
      onOpenChange={(next, details) => {
        if (next) return
        if (
          details.reason === 'escape-key' &&
          (isComposingRef.current || (details.event instanceof KeyboardEvent && isComposingKey(details.event)))
        ) {
          details.cancel()
          return
        }
        const anchorEl = anchor.current
        if (
          details.reason === 'outside-press' &&
          anchorEl &&
          details.event?.target instanceof Node &&
          anchorEl.contains(details.event.target)
        ) {
          details.cancel()
          return
        }
        onClose()
      }}
    >
      <div className="px-3 py-1.5 border-b border-[var(--border-subtle)] bg-[var(--bg-subtle)]/50 flex items-center justify-between gap-2 text-xs text-[var(--ink-tertiary)]">
        <span className="truncate font-medium">提及幕僚或主线</span>
        <span className="whitespace-nowrap shrink-0 tabular-nums opacity-85">↑↓ 选择 · ↵ 插入 · ESC 关闭</span>
      </div>
      <div className="max-h-[296px] overflow-y-auto py-1">
        {viewCandidates.length === 0 ? (
          <div data-testid="mention-empty" className="px-3.5 py-5 text-center text-xs text-[var(--ink-tertiary)]">
            {viewQuery
              ? `没有匹配的幕僚或主线「@${viewQuery}」`
              : '暂无可提及的专项幕僚或在办主线'}
          </div>
        ) : (
          viewCandidates.map((item, idx) => {
            const active = idx === viewIndex
            const prevGroup = idx > 0 ? viewCandidates[idx - 1]!.group : null
            const showGroup = item.group !== prevGroup
            const iconName =
              item.group === 'specialist'
                ? item.readonly === false
                  ? 'sliders'
                  : 'shield'
                : 'work'
            return (
              <div key={item.id}>
                {showGroup ? (
                  <div
                    className={`px-3 pb-1 text-xs font-medium text-[var(--ink-tertiary)] ${
                      idx === 0 ? 'pt-1.5' : 'pt-2 mt-1 border-t border-[var(--border-subtle)]/70'
                    }`}
                  >
                    {item.groupLabel}
                  </div>
                ) : null}
                <button
                  ref={active ? focusedRef : undefined}
                  type="button"
                  role="option"
                  aria-selected={active}
                  data-testid={`mention-item-${item.group}-${item.refId}`}
                  onMouseEnter={() => onFocusedIndexChange(idx)}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => onSelect(item)}
                  className={`w-full px-3 py-2 text-left flex items-start gap-2.5 transition-colors ${
                    active
                      ? 'bg-[var(--accent-soft)] text-[var(--accent)]'
                      : 'text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)]'
                  }`}
                >
                  <Icon
                    name={iconName}
                    size={13}
                    className={`mt-[3px] shrink-0 ${active ? 'text-[var(--accent)]' : 'text-[var(--ink-tertiary)]'}`}
                  />
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center justify-between gap-2 min-w-0">
                      <span className="text-sm font-medium leading-snug truncate min-w-0">
                        <span className="opacity-55 mr-0.5 font-mono">@</span>
                        {item.label}
                      </span>
                      {item.tags.length > 0 ? (
                        <span className="flex items-center gap-1 shrink-0">
                          {item.tags.map((tag) => (
                            <span key={tag.text} className={mentionTagClass(tag, active)}>
                              {tag.text}
                            </span>
                          ))}
                        </span>
                      ) : null}
                    </div>
                    {item.description ? (
                      <div className="mt-0.5 text-xs leading-snug text-[var(--ink-secondary)] truncate">
                        {item.description}
                      </div>
                    ) : null}
                  </div>
                </button>
              </div>
            )
          })
        )}
      </div>
    </FloatingPopover>
  )
}

export function ChatComposer({
  taRef,
  connState,
  activeRun,
  refusal,
  easeOn,
  easeBusy,
  queuedInputs,
  busyQueuedId,
  canSteerQueued,
  onEditQueued,
  onDeleteQueued,
  onSteerQueued,
  steerFeedback,
  onClearSteerFeedback,
  draftStorageWarning,
  onDismissDraftStorageWarning,
  sendErr,
  onClearSendErr,
  draft,
  onDraftChange,
  attachments,
  onAddAttachmentFiles,
  onRemoveAttachment,
  selectedTier,
  onChangeTier,
  tierOptions,
  isAgyHarness,
  thinking,
  onToggleThinking,
  slashIdx,
  onSlashIdxChange,
  slashDismissed,
  onSlashDismiss,
  onExecuteSlash,
  onSend,
  onOpenSettings,
  specialists = [],
  foldedPastes = [],
  onAddFoldedPaste,
  onRemoveFoldedPaste,
  onExpandFoldedPaste,
  onPreviewImage,
  lensOpen = false,
  onToggleLens,
  placeholder,
  disabled = false,
  taskExecutorLabel = null,
}: {
  taRef: RefObject<HTMLTextAreaElement | null>
  connState: ReturnType<typeof useConn>
  activeRun: Run | undefined
  refusal: Op | undefined
  easeOn: boolean
  easeBusy: Op | undefined
  queuedInputs: readonly Input[]
  busyQueuedId: string | null
  canSteerQueued: boolean
  onEditQueued: (input: Input) => void
  onDeleteQueued: (input: Input) => void
  onSteerQueued?: (input: Input) => void
  steerFeedback: string | null
  onClearSteerFeedback: () => void
  draftStorageWarning: string | null
  onDismissDraftStorageWarning: () => void
  sendErr: string | null
  onClearSendErr: () => void
  draft: string
  onDraftChange: (next: string) => void
  attachments: DraftAttachment[]
  onAddAttachmentFiles: (files: File[]) => void
  onRemoveAttachment: (id: string) => void
  selectedTier: ChatTier
  onChangeTier: (tier: ChatTier) => void
  tierOptions: TierOption[]
  isAgyHarness: boolean
  thinking: boolean
  onToggleThinking: (next: boolean) => void
  slashIdx: number
  onSlashIdxChange: (idx: number) => void
  slashDismissed: boolean
  onSlashDismiss: () => void
  onExecuteSlash: (cmd: SlashCommand) => void
  onSend: () => void
  onOpenSettings: (pane: SettingsPane) => void
  specialists?: readonly SpecialistProfile[]
  foldedPastes?: readonly FoldedPaste[]
  onAddFoldedPaste?: (text: string) => void
  onRemoveFoldedPaste?: (id: string) => void
  onExpandFoldedPaste?: (paste: FoldedPaste) => void
  onPreviewImage?: (img: { src: string; filename: string }) => void
  lensOpen?: boolean
  onToggleLens?: () => void
  placeholder?: string
  disabled?: boolean
  taskExecutorLabel?: string | null
}) {
  const prefs = usePrefs()
  const matterRecords = useList(store, 'matter')
  const matters = useMemo(() => matterRecords.map((r) => r.data), [matterRecords])
  const { busy: stopBusy, refusal: stopRefusal } = useTarget(activeRun ? `run:${activeRun.id}` : null)
  const topReconnectingVisible = useReconnectingBannerVisible()
  const [dragActive, setDragActive] = useState(false)
  const [caret, setCaret] = useState<{ start: number; end: number }>({ start: draft.length, end: draft.length })
  const [composing, setComposing] = useState(false)
  const composingRef = useRef(false)
  const compositionEndedAtRef = useRef(0)
  const [mentionIdx, setMentionIdx] = useState(0)
  const [mentionDismissedAt, setMentionDismissedAt] = useState<number | null>(null)
  const fileInputRef = useRef<HTMLInputElement>(null)
  const composerBoxRef = useRef<HTMLDivElement>(null)

  const slashMatch = useMemo(() => {
    if (slashDismissed) return null
    const m = /^\/([^\s]*)$/.exec(draft)
    return m ? m[1]! : null
  }, [draft, slashDismissed])

  const filteredSlash = useMemo(
    () => (slashMatch !== null ? filterSlashCommands(DEFAULT_SLASH_COMMANDS, slashMatch) : []),
    [slashMatch],
  )

  const rawMentionTrigger = useMemo(() => {
    if (slashMatch !== null || composing) return null
    return detectMentionTrigger(draft, caret.start, caret.end)
  }, [draft, caret.start, caret.end, slashMatch, composing])

  const mentionTrigger =
    rawMentionTrigger && rawMentionTrigger.start !== mentionDismissedAt ? rawMentionTrigger : null

  const mentionCandidates = useMemo(
    () =>
      mentionTrigger
        ? buildMentionCandidates({ specialists, matters, query: mentionTrigger.query })
        : [],
    [mentionTrigger, specialists, matters],
  )

  const mentionOpen = mentionTrigger !== null

  useEffect(() => {
    if (!rawMentionTrigger) {
      setMentionDismissedAt(null)
    }
  }, [rawMentionTrigger])

  useEffect(() => {
    setMentionIdx(0)
  }, [mentionTrigger?.start, mentionTrigger?.query])

  // Keep caret synced when draft is cleared or replaced externally (e.g. after send or thread switch).
  useEffect(() => {
    const ta = taRef.current
    if (!ta) {
      setCaret({ start: draft.length, end: draft.length })
      return
    }
    const start = Math.min(draft.length, ta.selectionStart ?? draft.length)
    const end = Math.min(draft.length, ta.selectionEnd ?? start)
    setCaret((prev) => (prev.start === start && prev.end === end ? prev : { start, end }))
  }, [draft, taRef])

  const syncCaretFromEl = (ta: HTMLTextAreaElement) => {
    const start = ta.selectionStart ?? ta.value.length
    const end = ta.selectionEnd ?? start
    setCaret((prev) => (prev.start === start && prev.end === end ? prev : { start, end }))
  }

  const handleSelectMention = (candidate: MentionCandidate) => {
    if (!mentionTrigger) return
    const { text, cursor } = applyMentionSelection(draft, mentionTrigger, candidate)
    onDraftChange(text)
    setMentionDismissedAt(null)
    setMentionIdx(0)
    setCaret({ start: cursor, end: cursor })
    requestAnimationFrame(() => {
      const ta = taRef.current
      if (!ta) return
      ta.focus({ preventScroll: true })
      ta.setSelectionRange(cursor, cursor)
    })
  }

  // Auto-grow the textarea with its content up to COMPOSER_MAX_PX (then it scrolls inside). Re-measured when the
  // window width changes, since the same draft wraps to more lines in a narrower window.
  useEffect(() => {
    const ta = taRef.current
    if (!ta) return
    const fit = () => {
      ta.style.height = 'auto'
      const max = composerMaxPx()
      ta.style.height = `${Math.min(max, Math.max(COMPOSER_MIN_PX, ta.scrollHeight))}px`
      ta.style.overflowY = ta.scrollHeight > max ? 'auto' : 'hidden'
    }
    fit()
    window.addEventListener('resize', fit)
    return () => window.removeEventListener('resize', fit)
  }, [draft, taRef])

  // Publish the composer's height (it floats over the timeline) as --composer-h on the chat column, so the
  // timeline's bottom padding and the scroll-to-bottom pill clear it however tall the draft or the queue gets.
  const dockRef = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const dock = dockRef.current
    const host = dock?.parentElement
    if (!dock || !host || typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(() => host.style.setProperty('--composer-h', `${Math.ceil(dock.getBoundingClientRect().height)}px`))
    ro.observe(dock)
    return () => {
      ro.disconnect()
      host.style.removeProperty('--composer-h')
    }
  }, [])

  const canSend = !disabled && Boolean(draft.trim() || attachments.length > 0 || foldedPastes.length > 0)
  const sendTooltip = prefs.sendKey === 'enter' ? '发送 (Enter)' : '发送 (⌘Enter)'
  const showOfflineComposerHint =
    !topReconnectingVisible &&
    connState.s !== 'live' &&
    connState.s !== 'sync' &&
    connState.s !== 'connecting' &&
    connState.s !== 'handshake' &&
    connState.s !== 'auth'

  return (
    <div ref={dockRef} className="absolute bottom-0 inset-x-0 px-5 pb-4 pt-6 pointer-events-none bg-gradient-to-t from-[var(--bg-canvas)] via-[var(--bg-canvas)]/92 to-transparent">
      <div className="mx-auto w-full max-w-[780px] pointer-events-auto relative">
        {sendErr ? (
          <div className="mb-2 px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] border border-[var(--status-danger)]/25 text-xs text-[var(--status-danger)] flex items-center justify-between gap-2">
            <span>{sendErr}</span>
            <button type="button" aria-label="关闭错误提示" onClick={onClearSendErr} className="opacity-70 hover:opacity-100 shrink-0">
              <Icon name="close" size={12} />
            </button>
          </div>
        ) : null}
        {steerFeedback ? (
          <div
            data-testid="queued-steer-feedback"
            className="mb-2 px-3 py-1.5 rounded-[var(--r-inset)] bg-[var(--accent-soft)] border border-[var(--accent)]/25 text-xs text-[var(--accent)] flex items-center justify-between gap-2"
          >
            <span>{steerFeedback}</span>
            <button type="button" aria-label="关闭插话提示" onClick={onClearSteerFeedback} className="opacity-70 hover:opacity-100 shrink-0">
              <Icon name="close" size={12} />
            </button>
          </div>
        ) : null}
        {draftStorageWarning ? (
          <div
            data-testid="draft-storage-warning"
            className="mb-2 px-3 py-1.5 rounded-[var(--r-inset)] bg-[var(--status-pending-bg)] border border-[var(--status-warn)]/25 text-xs text-[var(--status-warn)] flex items-center justify-between gap-2"
          >
            <span className="min-w-0 truncate" title={draftStorageWarning}>
              草稿未能保存到本地存储（{draftStorageWarning}），当前仍保留在内存中。
            </span>
            <button
              type="button"
              aria-label="关闭草稿保存提示"
              onClick={onDismissDraftStorageWarning}
              className="opacity-70 hover:opacity-100 shrink-0"
            >
              <Icon name="close" size={12} />
            </button>
          </div>
        ) : null}
        {queuedInputs.length > 0 ? (
          <div
            data-testid="queued-msg-badge"
            className="mb-2 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] shadow-[var(--shadow-sm)] overflow-hidden"
          >
            <div className="px-3 py-1.5 border-b border-[var(--border-subtle)]/70 bg-[var(--bg-subtle)]/45 flex items-center justify-between gap-2 text-xs">
              <span className="inline-flex items-center gap-1.5 font-medium text-[var(--ink-secondary)]">
                <Icon name="clock" size={12} className="text-[var(--accent)] shrink-0" />
                <span className="ut-num">排队中 · {queuedInputs.length} 条</span>
              </span>
              <span className="text-xs text-[var(--ink-tertiary)] truncate">
                {canSteerQueued ? '等待下一轮处理，可改回草稿或立刻插话' : '当前回复结束后依次发出'}
              </span>
            </div>
            <div className="max-h-[136px] overflow-y-auto divide-y divide-[var(--border-subtle)]/60">
              {queuedInputs.map((inp, idx) => {
                const { preview, attachmentCount } = summarizeQueuedInput(inp)
                const busy = busyQueuedId === inp.id
                return (
                  <div
                    key={inp.id}
                    data-testid={`queued-msg-item-${inp.id}`}
                    className="px-3 py-1.5 flex items-center gap-2 text-xs hover:bg-[var(--bg-subtle)]/50 transition-colors"
                  >
                    <span className="font-mono text-xs ut-num text-[var(--ink-tertiary)] shrink-0">
                      {idx + 1}.
                    </span>
                    <button
                      type="button"
                      disabled={busy}
                      data-testid={`queued-msg-preview-${inp.id}`}
                      onClick={() => onEditQueued(inp)}
                      title="点击撤回并改回草稿"
                      className="min-w-0 flex-1 text-left truncate text-[var(--ink-primary)] hover:text-[var(--accent)] transition-colors disabled:opacity-50"
                    >
                      {preview}
                    </button>
                    {attachmentCount > 0 ? (
                      <span className="inline-flex items-center gap-0.5 text-xs text-[var(--ink-tertiary)] ut-num shrink-0">
                        <Icon name="paperclip" size={11} />
                        <span>{attachmentCount}</span>
                      </span>
                    ) : null}
                    <div className="flex items-center gap-1 shrink-0">
                      {canSteerQueued && onSteerQueued ? (
                        <button
                          type="button"
                          disabled={busy}
                          data-testid={`queued-msg-steer-${inp.id}`}
                          onClick={() => onSteerQueued(inp)}
                          className="px-1.5 py-0.5 rounded-[var(--r-micro)] text-xs font-medium text-[var(--accent)] hover:bg-[var(--accent-soft)] transition-colors disabled:opacity-45"
                        >
                          {busy ? '处理中…' : '立刻插话'}
                        </button>
                      ) : null}
                      <button
                        type="button"
                        disabled={busy}
                        data-testid={`queued-msg-edit-${inp.id}`}
                        onClick={() => onEditQueued(inp)}
                        className="px-1.5 py-0.5 rounded-[var(--r-micro)] text-xs text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors disabled:opacity-45"
                      >
                        改回草稿
                      </button>
                      <button
                        type="button"
                        disabled={busy}
                        data-testid={`queued-msg-delete-${inp.id}`}
                        aria-label="撤回排队消息"
                        title="撤回删除"
                        onClick={() => onDeleteQueued(inp)}
                        className="p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--status-danger)] hover:bg-[var(--status-danger-bg)] transition-colors disabled:opacity-45"
                      >
                        <Icon name="trash" size={12} />
                      </button>
                    </div>
                  </div>
                )
              })}
            </div>
          </div>
        ) : null}
        {showOfflineComposerHint ? (
          <div className="mb-2 px-3 py-1.5 rounded-[var(--r-inset)] bg-[var(--status-pending-bg)] border border-[var(--status-warn)]/25 text-xs text-[var(--status-warn)] flex items-center justify-between gap-2">
            <span>主节点暂未连上，发送的消息会先排队，重连后自动送达。</span>
            <button type="button" onClick={() => conn.retryNow()} className="underline underline-offset-2 shrink-0">
              立即重连
            </button>
          </div>
        ) : null}
        <RefusalBanner op={refusal} className="mb-2" />
        <RefusalBanner op={stopRefusal} className="mb-2" />

        {/* Slash Command Popover */}
        <SlashPopover
          open={slashMatch !== null}
          query={slashMatch ?? ''}
          commands={DEFAULT_SLASH_COMMANDS}
          focusedIndex={slashIdx}
          onFocusedIndexChange={onSlashIdxChange}
          onSelect={onExecuteSlash}
          onClose={onSlashDismiss}
          anchor={composerBoxRef}
        />

        {/* Lightweight @ Mention Popover (specialists & active matters; mutually exclusive with SlashPopover) */}
        <MentionPopover
          open={mentionOpen}
          query={mentionTrigger?.query ?? ''}
          candidates={mentionCandidates}
          focusedIndex={mentionIdx}
          onFocusedIndexChange={setMentionIdx}
          onSelect={handleSelectMention}
          onClose={() => {
            if (rawMentionTrigger) setMentionDismissedAt(rawMentionTrigger.start)
          }}
          anchor={composerBoxRef}
          isComposingRef={composingRef}
        />

        <div
          ref={composerBoxRef}
          data-testid="composer-box"
          onDragOver={(e) => {
            e.preventDefault()
            if (!dragActive) setDragActive(true)
          }}
          onDragLeave={(e) => {
            if (e.currentTarget === e.target) setDragActive(false)
          }}
          onDrop={(e) => {
            e.preventDefault()
            setDragActive(false)
            const dropped = Array.from(e.dataTransfer?.files ?? [])
            if (dropped.length > 0) onAddAttachmentFiles(dropped)
          }}
          className={`ut-composer px-4 pt-3.5 pb-2.5 flex flex-col gap-2.5 ${
            dragActive ? 'ring-2 ring-[var(--accent)]/50 border-[var(--accent)]' : ''
          }`}
        >
          <input
            ref={fileInputRef}
            type="file"
            multiple
            accept="image/png,image/jpeg,image/webp,image/gif,.txt,.md,.markdown,.json,.csv,.yaml,.yml,.ts,.tsx,.js,.py,.log,.pdf"
            className="hidden"
            onChange={(e) => {
              const picked = Array.from(e.currentTarget.files ?? [])
              e.currentTarget.value = ''
              if (picked.length > 0) onAddAttachmentFiles(picked)
            }}
          />
          {attachments.length > 0 ? (
            <div data-testid="composer-attachments" className="flex flex-wrap items-center gap-2 pb-1">
              {attachments.map((att) => (
                <div
                  key={att.id}
                  className="inline-flex items-center gap-2 pl-1.5 pr-2 py-1 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/70 text-xs max-w-[230px]"
                >
                  {att.previewDataUrl ? (
                    <button
                      type="button"
                      data-testid={`composer-attachment-preview-${att.id}`}
                      title={`点击大图查看 ${att.name}`}
                      onClick={() => onPreviewImage?.({ src: att.previewDataUrl!, filename: att.name })}
                      className="shrink-0 rounded-[var(--r-micro)] overflow-hidden hover:opacity-90 transition-opacity cursor-zoom-in"
                    >
                      <img
                        src={att.previewDataUrl}
                        alt={att.name}
                        className="w-7 h-7 object-cover border border-[var(--border-subtle)] block"
                      />
                    </button>
                  ) : (
                    <div className="w-7 h-7 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)] flex items-center justify-center shrink-0">
                      <Icon name="file" size={14} />
                    </div>
                  )}
                  <div className="min-w-0 flex-1">
                    <div className="truncate text-xs font-medium text-[var(--ink-primary)]">{att.name}</div>
                    <div className="text-xs text-[var(--ink-tertiary)] ut-num">{fmtBytes(att.size)}</div>
                  </div>
                  <button
                    type="button"
                    aria-label={`移除附件 ${att.name}`}
                    onClick={() => onRemoveAttachment(att.id)}
                    className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--status-danger)] shrink-0"
                  >
                    <Icon name="close" size={12} />
                  </button>
                </div>
              ))}
            </div>
          ) : null}
          {foldedPastes.length > 0 && onRemoveFoldedPaste ? (
            <FoldedPasteBar
              pastes={foldedPastes}
              onRemove={onRemoveFoldedPaste}
              onExpandToDraft={onExpandFoldedPaste}
            />
          ) : null}
          <textarea
            ref={taRef}
            data-testid="chat-composer"
            value={draft}
            onChange={(e) => {
              onDraftChange(e.target.value)
              syncCaretFromEl(e.currentTarget)
            }}
            onSelect={(e) => syncCaretFromEl(e.currentTarget)}
            onClick={(e) => syncCaretFromEl(e.currentTarget)}
            onKeyUp={(e) => {
              if (!composingRef.current) syncCaretFromEl(e.currentTarget)
            }}
            onCompositionStart={() => {
              compositionEndedAtRef.current = 0
              composingRef.current = true
              setComposing(true)
            }}
            onCompositionEnd={(e) => {
              composingRef.current = false
              compositionEndedAtRef.current = Date.now()
              setComposing(false)
              syncCaretFromEl(e.currentTarget)
            }}
            onPaste={(e) => {
              const items = Array.from(e.clipboardData?.items ?? [])
              const files = items
                .filter((it) => it.kind === 'file')
                .map((it) => it.getAsFile())
                .filter((f): f is File => Boolean(f))
              if (files.length > 0) {
                e.preventDefault()
                onAddAttachmentFiles(files)
                return
              }
              if (onAddFoldedPaste) {
                const pastedText = e.clipboardData?.getData('text/plain') ?? ''
                if (shouldFoldPaste(pastedText)) {
                  e.preventDefault()
                  onAddFoldedPaste(pastedText)
                }
              }
            }}
            onKeyDown={(e) => {
              const imeBusy = composingRef.current || isComposingKey(e.nativeEvent) || isWithinImeGrace(compositionEndedAtRef.current)
              if (imeBusy && e.key === 'Enter') return
              if (
                handleSlashKeyDown(e, {
                  open: slashMatch !== null,
                  filteredCount: filteredSlash.length,
                  focusedIndex: slashIdx,
                  onFocusedIndexChange: onSlashIdxChange,
                  onConfirm: (idx) => {
                    const picked = filteredSlash[idx]
                    if (picked) onExecuteSlash(picked)
                  },
                  onClose: onSlashDismiss,
                })
              ) {
                return
              }
              if (
                handleMentionKeyDown(e, {
                  open: mentionOpen,
                  isComposing: imeBusy,
                  filteredCount: mentionCandidates.length,
                  focusedIndex: mentionIdx,
                  onFocusedIndexChange: setMentionIdx,
                  onConfirm: (idx) => {
                    const picked = mentionCandidates[idx]
                    if (picked) handleSelectMention(picked)
                  },
                  onClose: () => {
                    if (rawMentionTrigger) setMentionDismissedAt(rawMentionTrigger.start)
                  },
                })
              ) {
                return
              }
              if (imeBusy) return
              const shouldSend =
                prefs.sendKey === 'enter'
                  ? e.key === 'Enter' && !e.shiftKey
                  : e.key === 'Enter' && (e.metaKey || e.ctrlKey)
              if (shouldSend) {
                e.preventDefault()
                onSend()
              }
            }}
            rows={1}
            disabled={disabled}
            placeholder={placeholder || '说一句当下要办的事，粘贴截图、输入 @ 提及或 / …'}
            className="block w-full bg-transparent text-chat leading-[1.6] text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none resize-none min-h-7 overflow-y-hidden disabled:opacity-55"
          />
          <div data-testid="composer-toolbar" className="flex items-center justify-between gap-2 flex-nowrap">
            {/* Left: task steer context or borderless ghost input tools */}
            {taskExecutorLabel ? (
              <div
                data-testid="task-composer-hint"
                className="flex items-center gap-1.5 min-w-0 text-xs text-[var(--ink-tertiary)]"
              >
                <span className="font-mono font-medium text-[var(--ink-secondary)] shrink-0">
                  {formatExecutorChipLabel(taskExecutorLabel)}
                </span>
                <span className="truncate">· 直接插话或补充要求</span>
              </div>
            ) : (
              <div className="flex items-center gap-0.5 shrink-0">
                <button
                  type="button"
                  data-testid="composer-attach"
                  onClick={() => fileInputRef.current?.click()}
                  aria-label="添加附件"
                  title="添加图片或文件（支持直接粘贴截图 / 拖入）"
                  className={`h-8 rounded-lg inline-flex items-center justify-center gap-1 text-sm transition-colors shrink-0 ${
                    attachments.length > 0
                      ? 'px-2 bg-[var(--accent-soft)] text-[var(--accent)] font-medium'
                      : 'w-8 text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)]'
                  }`}
                >
                  <Icon name="paperclip" size={16} />
                  {attachments.length > 0 ? <span className="text-xs ut-num">{attachments.length}</span> : null}
                </button>
                <button
                  type="button"
                  data-testid="thinking-toggle"
                  aria-pressed={thinking}
                  onClick={() => onToggleThinking(!thinking)}
                  title={thinking ? '深度思考已开启（点击关闭）' : '点击开启深度思考'}
                  className={`h-8 px-2.5 rounded-lg inline-flex items-center gap-1.5 text-sm whitespace-nowrap shrink-0 transition-colors ${
                    thinking
                      ? 'bg-[var(--accent-soft)] text-[var(--accent)] font-medium'
                      : 'text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)]'
                  }`}
                >
                  <Icon name="sparkle" size={15} />
                  <span>思考</span>
                </button>
                {onToggleLens ? (
                  <button
                    type="button"
                    data-testid="composer-lens-toggle"
                    aria-label="问一卦 / 看命盘"
                    aria-pressed={lensOpen}
                    title="问一卦 / 看命盘"
                    onClick={onToggleLens}
                    className={`w-8 h-8 rounded-lg inline-flex items-center justify-center transition-colors shrink-0 ${
                      lensOpen
                        ? 'bg-[var(--accent-soft)] text-[var(--accent)]'
                        : 'text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)]'
                    }`}
                  >
                    <svg
                      width={15}
                      height={15}
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth={1.7}
                      strokeLinecap="round"
                      strokeLinejoin="round"
                      aria-hidden="true"
                    >
                      <circle cx="12" cy="12" r="9" />
                      <polygon points="16.24 7.76 14.12 14.12 7.76 16.24 9.88 9.88 16.24 7.76" />
                    </svg>
                  </button>
                ) : null}
              </div>
            )}

            {/* Right: quiet model selector + unified circular Send/Stop action */}
            <div data-testid="composer-actions" className="flex items-center justify-end gap-1.5 min-w-0">
              {!taskExecutorLabel ? (
                <TierSwitcher
                  tier={selectedTier}
                  onChangeTier={onChangeTier}
                  tiers={tierOptions}
                  thinking={thinking}
                  onToggleThinking={onToggleThinking}
                  onOpenModels={() => onOpenSettings('models')}
                  isAgyHarness={isAgyHarness}
                  easeOn={easeOn}
                  easeBusy={Boolean(easeBusy)}
                  onToggleEase={() => void actions.setEase(!easeOn)}
                  hideThinkingToggle
                />
              ) : null}
              {!taskExecutorLabel && activeRun && !canSend ? (
                <button
                  type="button"
                  data-testid="stop-run"
                  data-stopping={stopBusy ? 'true' : undefined}
                  aria-busy={Boolean(stopBusy) || undefined}
                  aria-label={stopBusy ? '正在停止生成' : '停止生成'}
                  title={stopBusy ? '正在停止当前生成…' : '停止生成'}
                  disabled={Boolean(stopBusy)}
                  onClick={() => void actions.stopRun(activeRun.id)}
                  className="w-8 h-8 rounded-full bg-[var(--ink-primary)] text-[var(--bg-surface)] hover:opacity-85 active:scale-[0.97] disabled:opacity-55 disabled:cursor-wait transition-[opacity,transform] inline-flex items-center justify-center shrink-0"
                >
                  <span className={`w-2.5 h-2.5 rounded-[2px] bg-current ${stopBusy ? 'animate-pulse' : ''}`} />
                </button>
              ) : (
                <>
                  {!taskExecutorLabel && activeRun ? (
                    <button
                      type="button"
                      data-testid="stop-run"
                      data-stopping={stopBusy ? 'true' : undefined}
                      aria-busy={Boolean(stopBusy) || undefined}
                      aria-label={stopBusy ? '正在停止当前生成' : '停止当前生成'}
                      title={stopBusy ? '正在停止当前生成…' : '停止当前生成'}
                      disabled={Boolean(stopBusy)}
                      onClick={() => void actions.stopRun(activeRun.id)}
                      className="w-8 h-8 rounded-full border border-[var(--border-strong)] text-[var(--status-danger)] hover:bg-[var(--status-danger-bg)] disabled:opacity-55 disabled:cursor-wait transition-colors inline-flex items-center justify-center shrink-0"
                    >
                      <span className={`w-2.5 h-2.5 rounded-[2px] bg-current ${stopBusy ? 'animate-pulse' : ''}`} />
                    </button>
                  ) : null}
                  <button
                    type="button"
                    data-testid="chat-send"
                    aria-label={taskExecutorLabel ? '发送插话' : activeRun ? '排队发送' : '发送'}
                    disabled={!canSend}
                    onClick={onSend}
                    className="ut-btn-primary w-8 h-8 !rounded-full flex items-center justify-center shrink-0"
                    title={
                      taskExecutorLabel
                        ? `发送插话 (${prefs.sendKey === 'enter' ? 'Enter' : '⌘Enter'})`
                        : activeRun
                          ? `排队发送 (${prefs.sendKey === 'enter' ? 'Enter' : '⌘Enter'})`
                          : sendTooltip
                    }
                  >
                    <Icon name="send" size={15} />
                  </button>
                </>
              )}
            </div>
          </div>
        </div>
      </div>
    </div>
  )
}
