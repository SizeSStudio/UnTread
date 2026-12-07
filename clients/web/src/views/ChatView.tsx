import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import type { z } from 'zod'
import type { FormPayload } from '../../../../protocol/api/config-form.ts'
import type { Input, Item, Thread } from '../../../../protocol/api/entities.ts'
import type { ModelsRes } from '../../../../protocol/api/itself.ts'
import type { MorningRes } from '../../../../protocol/api/ledgers.ts'
import { ThreadItemsRes } from '../../../../protocol/api/read.ts'
import { bridge, type SavedModelProfileSummary } from '../../../shared/src/bridge.ts'
import { refusalText } from '../../../shared/src/conn/writes.ts'
import { isComposingKey } from '../../../shared/src/render/ime.ts'
import { isEnded, steerHint, steerOutcome } from '../../../shared/src/task/status.ts'
import { actions, conn, store, useBooted, useConn, useHubMeta, usePairing, writes } from '../conn/client.ts'
import { useEntity, useList, useTimeline } from '../store/hooks.ts'
import { toast } from '../components/ui.tsx'
import { ContextRing } from '../components/chat/ContextRing.tsx'
import {
  composeDraftWithFoldedPastes,
  createFoldedPaste,
  type FoldedPaste,
} from '../components/chat/FoldedPasteChip.tsx'
import { ImageLightbox } from '../components/chat/ImageLightbox.tsx'
import { MorningNoticeCard } from '../components/chat/MorningNoticeCard.tsx'
import { SetupBanner, type SetupIssueKind } from '../components/chat/SetupBanner.tsx'
import type { SlashCommand } from '../components/chat/SlashPopover.tsx'
import { DEFAULT_TIER_META, type ChatTier, type TierOption } from '../components/chat/TierSwitcher.tsx'
import { prepareDraftAttachments, type DraftAttachment } from '../components/chat/attachments.ts'
import { useDismissedDeliveries } from '../lib/approvals.ts'
import {
  canSteerTaskThread,
  chatDraftStore,
  describeActiveElement,
  executeQueuedAction,
  hasBlockingOverlay,
  selectQueuedInputs,
  shouldAutoFocusComposer,
} from '../lib/chat-ergonomics.ts'
import { Icon } from '../lib/icons.tsx'
import { useTarget, useViewing } from '../lib/runtime.tsx'
import { formatTaskSlashPrompt, parseTaskSlashInput } from '../lib/task-capsule.ts'
import { extractTaskIdFromThread, isTaskThread as isSidebarTaskThread, type SpecialistProfile } from '../lib/sidebar-topology.ts'
import {
  COMPOSER_INSERT_EVENT,
  mergeFailedAttachments,
  mergeFailedIntoDraft,
  mergeQuoteIntoDraft,
  useHubGet,
  type FailedSendItem,
  type InspectorSelection,
  type OpenSettingsHandler,
} from '../lib/workbench.ts'
import {
  ChatLensComposerCard,
  FirstImpressionMirrorCard,
  parseLensSlashInput,
  readMirrorDismissed,
  slashToLensTab,
  type ChatLensTab,
} from '../components/lens/index.ts'
import { ChatComposer } from './chat/ChatComposer.tsx'
import { ChatTimeline } from './chat/ChatTimeline.tsx'
import { PendingApprovalDock } from './chat/PendingApprovalDock.tsx'
import { TaskThreadHeader } from './chat/TaskThreadHeader.tsx'
import { ThreadMatterPicker } from './chat/ThreadMatterPicker.tsx'
import { ThreadProjectPicker } from './chat/ThreadProjectPicker.tsx'
import { UnpairedWelcome } from './chat/UnpairedWelcome.tsx'
import { WaitingQueueCanvas } from './chat/WaitingQueueCanvas.tsx'
import { requestVoiceSetup } from './settings/VoiceSetup.tsx'

type ModelsData = z.infer<typeof ModelsRes>

export function ChatView({
  threadId,
  taskId = null,
  canvasMode = 'thread',
  incomingPairLink,
  specialists = [],
  onSelect,
  onOpenThread,
  onOpenTaskThread,
  onOpenMatter,
  onOpenSettings,
}: {
  threadId: string | null
  taskId?: string | null
  canvasMode?: 'thread' | 'waiting'
  incomingPairLink: string | null
  specialists?: SpecialistProfile[]
  onSelect: (sel: InspectorSelection) => void
  onOpenThread?: (threadId: string) => void
  onOpenTaskThread?: (taskId: string, threadId: string | null) => void
  onOpenMatter?: (matterId: string) => void
  onOpenSettings: OpenSettingsHandler
}) {
  const booted = useBooted()
  const pairing = usePairing()
  const connState = useConn()
  const hubMeta = useHubMeta()
  const storeLoaded = useSyncExternalStore(store.subscribe, () => store.loaded, () => store.loaded)
  const rawThread = useEntity(store, 'thread', threadId ?? undefined)?.data
  const allThreadRecs = useList(store, 'thread')
  const projectRecs = useList(store, 'project')
  const projectList = useMemo(() => projectRecs.map((p) => p.data), [projectRecs])

  // Resolve full-canvas background task thread even when opened via taskId before its thread record arrives.
  const thread = useMemo(() => {
    if (rawThread) return rawThread
    if (!taskId) return undefined
    return allThreadRecs.find((r) => r.data.task_id === taskId || r.data.lane === `task:${taskId}`)?.data
  }, [rawThread, taskId, allThreadRecs])

  const effectiveTaskId = useMemo(() => {
    if (taskId) return taskId
    if (thread && isSidebarTaskThread(thread)) return extractTaskIdFromThread(thread)
    return null
  }, [taskId, thread])

  const threadTask = useEntity(store, 'task', effectiveTaskId ?? undefined)?.data
  const activeLane = thread?.lane ?? (effectiveTaskId ? `task:${effectiveTaskId}` : undefined)
  const specialistId = thread?.specialist_id?.trim() || null
  const activeSpecialist = useMemo(
    () => (specialistId ? specialists.find((s) => s.id.toLowerCase() === specialistId.toLowerCase()) ?? null : null),
    [specialistId, specialists],
  )
  const ease = useEntity(store, 'ease', 'ease')?.data
  const easeOn = ease?.on === true
  const { rows, live } = useTimeline(store, activeLane)
  const laneRuns = useList(store, 'run', (r) => r.data.lane === activeLane)
  const nodes = useList(store, 'node')
  const matters = useList(store, 'matter')
  const { dismiss: dismissDelivery } = useDismissedDeliveries()

  const activeRun = useMemo(
    () => laneRuns.find((r) => r.data.status === 'running')?.data,
    [laneRuns],
  )
  const latestFailedRun = useMemo(() => {
    if (activeRun) return undefined
    const sorted = [...laneRuns].sort((a, b) => (b.data.started ?? 0) - (a.data.started ?? 0))
    const top = sorted[0]?.data
    if (!top || top.status !== 'failed') return undefined
    const hasNotice = rows.some(
      (r) => r.entity === 'item' && (r.rec.data as Item).run_id === top.id && (r.rec.data as Item).kind === 'notice',
    )
    return hasNotice ? undefined : top
  }, [laneRuns, activeRun, rows])
  const { refusal } = useTarget(activeLane ? `lane:${activeLane}` : null)
  const { busy: easeBusy } = useTarget('ease')

  useViewing(thread ? `thread:${thread.id}` : effectiveTaskId ? `task:${effectiveTaskId}` : null)

  // Live Hub data for TierSwitcher, SetupBanner, MorningNoticeCard & FirstImpressionMirrorCard
  const { data: modelsData, reload: reloadModels } = useHubGet<ModelsData>(pairing ? '/api/v1/models' : null)
  const { data: peopleForm } = useHubGet<FormPayload>(pairing ? '/api/v1/config/people.yaml/form' : null)
  const { data: profileForm, reload: reloadProfile } = useHubGet<FormPayload>(pairing ? '/api/v1/self/profile' : null)
  const { error: feishuStatusErr } = useHubGet<unknown>(pairing ? '/api/v1/connectors/feishu/status' : null)
  const { data: morningData } = useHubGet<MorningRes>(pairing ? '/api/v1/morning' : null)

  // Hydrate today's morning entities into store so InspectorPane can open outlook/reading details directly.
  useEffect(() => {
    if (!morningData) return
    for (const r of morningData.readings ?? []) store.current('reading', r, morningData.seq)
    for (const o of morningData.outlooks ?? []) store.current('outlook', o, morningData.seq)
    for (const t of morningData.timers ?? []) store.current('timer', t, morningData.seq)
  }, [morningData])

  const birthReady = useMemo(() => {
    const b = (profileForm?.values as { birth?: { date?: string; gender?: string; longitude?: number } } | undefined)?.birth
    return Boolean(b?.date && b?.gender && typeof b?.longitude === 'number' && Number.isFinite(b.longitude))
  }, [profileForm])

  // First-Impression Mirror & inline Chat Lens Composer state
  const [mirrorDismissed, setMirrorDismissed] = useState<boolean>(() => readMirrorDismissed())
  const [mirrorForcedOpen, setMirrorForcedOpen] = useState(false)
  const [lensPanel, setLensPanel] = useState<{ open: boolean; tab: ChatLensTab; question: string }>({
    open: false,
    tab: 'liuyao',
    question: '',
  })

  const openLensPanel = (tab: ChatLensTab, question = '') => {
    setLensPanel({ open: true, tab, question })
  }

  const openReadingInInspector = (readingId: string) => {
    onSelect({ kind: 'reading', id: readingId })
    if (!store.get('reading', readingId) && conn.live) {
      void conn
        .request('GET', `/api/v1/readings/${encodeURIComponent(readingId)}`)
        .then((res) => {
          if (res.status !== 200) return
          const body = res.body as { seq?: number; reading?: unknown } | null
          if (body?.reading) store.current('reading', body.reading, body.seq)
        })
        .catch(() => {})
    }
  }

  // Local Keychain Model Vault summary for one-click restore in SetupBanner (never holds secrets in React state)
  const [savedModelProfile, setSavedModelProfile] = useState<SavedModelProfileSummary | null>(null)
  const [restoringModels, setRestoringModels] = useState(false)
  const [restoreModelsErr, setRestoreModelsErr] = useState<string | null>(null)

  const draftKey = threadId ?? (effectiveTaskId ? `task:${effectiveTaskId}` : '__default__')
  const [draft, setDraftState] = useState(() => chatDraftStore.get(draftKey))
  const [draftStorageWarning, setDraftStorageWarning] = useState<string | null>(() => chatDraftStore.lastWarning())
  const draftRef = useRef(draft)
  draftRef.current = draft
  const [selectedTier, setSelectedTier] = useState<ChatTier>('chat')
  const [thinking, setThinking] = useState(false)
  const [slashIdx, setSlashIdx] = useState(0)
  const [slashDismissed, setSlashDismissed] = useState(false)
  const [dismissedBanners, setDismissedBanners] = useState<Set<SetupIssueKind>>(() => new Set())
  const [attachments, setAttachments] = useState<DraftAttachment[]>([])
  const [foldedPastes, setFoldedPastes] = useState<FoldedPaste[]>([])
  const pasteCounterRef = useRef(0)
  const [failedSendsByThread, setFailedSendsByThread] = useState<Record<string, FailedSendItem[]>>({})
  const [lightbox, setLightbox] = useState<{ src: string; filename: string } | null>(null)
  const [sendErr, setSendErr] = useState<string | null>(null)
  const [busyQueuedId, setBusyQueuedId] = useState<string | null>(null)
  const [steerFeedback, setSteerFeedback] = useState<string | null>(null)
  const [scrollToBottomSeq, setScrollToBottomSeq] = useState(0)
  const [paging, setPaging] = useState(false)
  const [editingTitle, setEditingTitle] = useState(false)
  const [titleDraft, setTitleDraft] = useState('')
  const taRef = useRef<HTMLTextAreaElement>(null)

  const addAttachmentFiles = async (fileList: File[]) => {
    if (fileList.length === 0) return
    setSendErr(null)
    const { added, error } = await prepareDraftAttachments(fileList, attachments)
    if (added.length > 0) setAttachments((prev) => [...prev, ...added])
    if (error) setSendErr(error)
  }

  const setDraft = (next: string) => {
    const res = chatDraftStore.set(draftKey, next)
    draftRef.current = next
    setDraftState(next)
    setDraftStorageWarning(res.warning)
    setSlashDismissed(false)
  }

  const focusComposerEnd = () => {
    requestAnimationFrame(() => {
      const ta = taRef.current
      if (!ta) return
      ta.focus({ preventScroll: true })
      const end = ta.value.length
      ta.setSelectionRange(end, end)
    })
  }

  const addFoldedPaste = (text: string) => {
    pasteCounterRef.current += 1
    const item = createFoldedPaste(text, pasteCounterRef.current)
    setFoldedPastes((prev) => [...prev, item])
  }

  const removeFoldedPaste = (id: string) => {
    setFoldedPastes((prev) => prev.filter((p) => p.id !== id))
  }

  const expandFoldedPaste = (paste: FoldedPaste) => {
    setFoldedPastes((prev) => prev.filter((p) => p.id !== paste.id))
    const cur = draftRef.current
    const next = cur.trim() ? `${cur.trimEnd()}\n\n${paste.text}` : paste.text
    setDraft(next)
    focusComposerEnd()
  }

  // Restore saved per-thread draft whenever user switches threads. Pending attachments, folded pastes,
  // and an open title editor belong to the thread they were started in: drop them on thread switch.
  useEffect(() => {
    const restored = chatDraftStore.get(draftKey)
    draftRef.current = restored
    setDraftState(restored)
    setSlashDismissed(false)
    setSlashIdx(0)
    setAttachments([])
    setFoldedPastes([])
    pasteCounterRef.current = 0
    setEditingTitle(false)
    setBusyQueuedId(null)
    setSteerFeedback(null)
  }, [draftKey])

  // Receive `@path/to/file` insertions dispatched from WorkspaceFilesPane or LocalFilePreviewModal.
  useEffect(() => {
    const onInsert = (e: Event) => {
      const ev = e as CustomEvent<{ text?: string }>
      const snippet = ev.detail?.text
      if (!snippet) return
      ev.preventDefault()
      const ta = taRef.current
      const cur = draftRef.current
      if (ta) {
        const start = ta.selectionStart ?? cur.length
        const end = ta.selectionEnd ?? start
        const before = cur.slice(0, start)
        const after = cur.slice(end)
        const leadSpace = before.length > 0 && !/\s$/.test(before) ? ' ' : ''
        const inserted = `${leadSpace}${snippet}`
        const next = `${before}${inserted}${after}`
        const cursor = before.length + inserted.length
        setDraft(next)
        requestAnimationFrame(() => {
          const el = taRef.current
          if (!el) return
          el.focus({ preventScroll: true })
          el.setSelectionRange(cursor, cursor)
        })
        return
      }
      const leadSpace = cur.length > 0 && !/\s$/.test(cur) ? ' ' : ''
      setDraft(`${cur}${leadSpace}${snippet}`)
      focusComposerEnd()
    }
    window.addEventListener(COMPOSER_INSERT_EVENT, onInsert)
    return () => window.removeEventListener(COMPOSER_INSERT_EVENT, onInsert)
  }, [draftKey])

  // Auto-dismiss transient steer feedback so the composer stays uncluttered.
  useEffect(() => {
    if (!steerFeedback) return
    const timer = window.setTimeout(() => setSteerFeedback(null), 4000)
    return () => window.clearTimeout(timer)
  }, [steerFeedback])

  // Type-to-focus: pressing a printable key anywhere non-editable on ChatView focuses the bottom composer directly.
  useEffect(() => {
    if (!pairing) return
    const onKeyDown = (e: KeyboardEvent) => {
      const ta = taRef.current
      if (!ta || ta.disabled) return
      if (
        !shouldAutoFocusComposer({
          key: e.key,
          metaKey: e.metaKey,
          ctrlKey: e.ctrlKey,
          altKey: e.altKey,
          shiftKey: e.shiftKey,
          isComposing: e.isComposing,
          keyCode: e.keyCode,
          defaultPrevented: e.defaultPrevented,
          activeElement: describeActiveElement(document.activeElement),
          hasOpenOverlay: hasBlockingOverlay(document),
          composerAvailable: true,
        })
      ) {
        return
      }
      ta.focus({ preventScroll: true })
      const end = ta.value.length
      ta.setSelectionRange(end, end)
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [pairing])

  const matterList = useMemo(() => matters.map((m) => m.data), [matters])

  const prefillTaskPrompt = (goal = '') => {
    const nextPrompt = formatTaskSlashPrompt(goal)
    setDraft(nextPrompt)
    setSlashDismissed(true)
    requestAnimationFrame(() => {
      const ta = taRef.current
      if (!ta) return
      ta.focus()
      const end = nextPrompt.length
      ta.setSelectionRange(end, end)
    })
  }

  const nextBefore = thread ? store.nextBefore(thread.id) : null

  // Compute TierSwitcher options from `/api/v1/models` (supports both Antigravity subscription and Pi API tiers)
  const isAgyHarness = modelsData?.harness?.kind === 'agy-acp'
  const tierOptions = useMemo<TierOption[]>(() => {
    const h = modelsData?.harness
    if (h?.kind === 'agy-acp') {
      const defaults: Record<ChatTier, string> = {
        chat: h.tier_models?.chat || h.model || 'gemini-4-neon',
        work: h.tier_models?.work || 'gemini-4-carbon',
        light: h.tier_models?.light || h.triage_model || 'gemini-4-hydrogen-low',
        expert: h.tier_models?.expert || h.model || 'gemini-4-neon',
      }
      return (['chat', 'work', 'light', 'expert'] as const).map((tier) => {
        const meta = DEFAULT_TIER_META[tier]
        return {
          tier,
          label: meta.label,
          hint: meta.hint,
          model: defaults[tier],
          endpoint: 'agy 订阅',
          configured: Boolean(h.agy_available),
        }
      })
    }
    const byName = new Map((modelsData?.tiers ?? []).map((t) => [t.name, t]))
    return (['chat', 'work', 'light', 'expert'] as const).map((tier) => {
      const found = byName.get(tier)
      const meta = DEFAULT_TIER_META[tier]
      return {
        tier,
        label: meta.label,
        hint: meta.hint,
        model: found?.model ?? null,
        endpoint: found?.endpoint ?? null,
        configured: Boolean(found?.endpoint && found?.model),
      }
    })
  }, [modelsData])

  // Proactive SetupBanner readiness checks
  const missingModels = useMemo(() => {
    if (!modelsData) return false
    if (modelsData.harness?.kind === 'agy-acp') return !modelsData.harness.agy_available
    const chat = modelsData.tiers.find((t) => t.name === 'chat')
    return modelsData.endpoints.length === 0 || !chat?.endpoint || !chat?.model
  }, [modelsData])

  // Check local Keychain Model Vault when current Hub has no model configured
  useEffect(() => {
    const vault = bridge?.modelVault
    if (!vault || !pairing || !missingModels) {
      setSavedModelProfile(null)
      return
    }
    let alive = true
    void vault.list().then((items) => {
      if (!alive) return
      setSavedModelProfile(items.find((p) => p.endpoints.length > 0) ?? null)
    }).catch(() => {})
    return () => { alive = false }
  }, [pairing, missingModels])

  const savedModelLabel = useMemo(() => {
    if (!savedModelProfile) return null
    const firstEp = savedModelProfile.endpoints[0]?.name || savedModelProfile.label
    const tierCount = Object.keys(savedModelProfile.tiers).length
    return tierCount > 0 ? `${firstEp} · ${tierCount} 档` : firstEp
  }, [savedModelProfile])

  const restoreModelsFromVault = async () => {
    const vault = bridge?.modelVault
    if (!vault || !savedModelProfile || restoringModels) return
    setRestoringModels(true)
    setRestoreModelsErr(null)
    try {
      // Main process decrypts & writes directly to local-hub (zero plaintext keys cross IPC!)
      const res = await vault.restoreToLocalHub(savedModelProfile.id)
      if (!res.ok) {
        setRestoreModelsErr(res.error || '恢复本机模型配置失败')
        return
      }
      reloadModels()
      window.setTimeout(() => reloadModels(), 900)
    } catch (e) {
      setRestoreModelsErr(e instanceof Error ? e.message : '恢复模型配置失败')
    } finally {
      setRestoringModels(false)
    }
  }

  const missingProfile = useMemo(() => {
    if (!peopleForm) return false
    const v = peopleForm.values as { owner?: { name?: string } } | undefined
    return !v?.owner?.name?.trim()
  }, [peopleForm])

  const hubDrift = useMemo(() => {
    if (connState.s !== 'live' || !hubMeta?.hub_sha) return null
    if (feishuStatusErr && /^(404|405):/.test(feishuStatusErr)) {
      return { currentSha: hubMeta.hub_sha }
    }
    return null
  }, [connState.s, hubMeta, feishuStatusErr])

  // Queued inputs waiting behind an active run or pending next turn on a task thread
  const isTaskThread = Boolean(effectiveTaskId)
  const canSteerQueued = canSteerTaskThread(thread, threadTask)
  const queuedInputs = useMemo(
    () =>
      selectQueuedInputs(rows, {
        hasActiveRun: Boolean(activeRun),
        isTaskThread,
        taskStatus: threadTask?.status,
      }),
    [rows, activeRun, isTaskThread, threadTask?.status],
  )

  const handleQueuedAction = async (kind: 'edit' | 'delete' | 'steer', input: Input) => {
    if (busyQueuedId) return
    setBusyQueuedId(input.id)
    setSendErr(null)
    setSteerFeedback(null)
    try {
      const res = await executeQueuedAction(
        kind,
        input,
        {
          withdrawInput: (id) => actions.withdrawInput(id),
          steerTask: (tid, text) => actions.steerTask(tid, text),
          getCurrentDraft: () => draftRef.current,
          setDraft: (next) => {
            setDraft(next)
            setSlashDismissed(true)
          },
          focusComposer: focusComposerEnd,
        },
        thread?.task_id,
      )
      if (!res.ok) {
        setSendErr(res.error)
      } else if (res.feedback) {
        setSteerFeedback(res.feedback)
      }
    } finally {
      setBusyQueuedId(null)
    }
  }

  // Last owner message text for Retry button on failed runs
  const lastOwnerText = useMemo(() => {
    for (let i = rows.length - 1; i >= 0; i--) {
      const r = rows[i]!
      if (r.entity === 'input') {
        const inp = r.rec.data as Input
        if (inp.owner && inp.kind === 'user' && inp.text?.trim()) return inp.text.trim()
      }
    }
    return null
  }, [rows])

  // Mark thread / task read as new items arrive
  useEffect(() => {
    if (rows.length === 0) return
    const newest = rows[rows.length - 1]!.ts
    if (thread) void actions.markRead('thread', thread.id, newest)
    if (effectiveTaskId) void actions.markRead('task', effectiveTaskId, newest)
  }, [thread, effectiveTaskId, rows])

  const loadOlder = async () => {
    if (!thread || !nextBefore || paging) return
    setPaging(true)
    try {
      const res = await conn.request('GET', `/api/v1/threads/${encodeURIComponent(thread.id)}/items`, {
        query: { before: nextBefore },
      })
      if (res.status === 200) {
        const parsed = ThreadItemsRes.safeParse(res.body)
        if (parsed.success) store.page(thread.id, parsed.data)
      }
    } catch {
      toast.error('连接中断，未能加载更早消息，可稍后重试')
    } finally {
      setPaging(false)
    }
  }

  const currentFailedSends = thread ? (failedSendsByThread[thread.id] ?? []) : []

  const clearFailedSend = (tid: string, id: string) => {
    setFailedSendsByThread((prev) => {
      const list = prev[tid]
      if (!list) return prev
      const next = list.filter((x) => x.id !== id)
      if (next.length === 0) {
        const copy = { ...prev }
        delete copy[tid]
        return copy
      }
      return { ...prev, [tid]: next }
    })
  }

  const send = async (
    overrideText?: string,
    overrideTier?: ChatTier,
    overrideThinking?: boolean,
    overrideAttachments?: DraftAttachment[],
  ) => {
    const pendingAtt = overrideAttachments !== undefined ? overrideAttachments : (overrideText ? [] : attachments)
    const pendingPastes = overrideText ? [] : foldedPastes
    const combinedInput = overrideText ?? composeDraftWithFoldedPastes(draft, pendingPastes)
    let rawText = combinedInput.trim()
    const lensSlash = parseLensSlashInput(rawText)
    if (lensSlash.matched) {
      if (!overrideText) setDraft('')
      setSlashDismissed(true)
      if (lensSlash.command === 'mirror') {
        setMirrorForcedOpen(true)
      } else {
        openLensPanel(slashToLensTab(lensSlash.command), lensSlash.question)
      }
      return
    }
    const taskSlash = parseTaskSlashInput(rawText)
    if (taskSlash.matched) {
      if (!taskSlash.goal) {
        if (!overrideText) prefillTaskPrompt('')
        return
      }
      rawText = formatTaskSlashPrompt(taskSlash.goal)
    }
    const text = rawText || (pendingAtt.length > 0 ? '请看附件' : '')
    if (!text) return
    setSendErr(null)

    // PD-08 M2 full-canvas background Agent takeover: messages on task threads go through POST /api/v1/tasks/:id/steer.
    if (isTaskThread && effectiveTaskId) {
      if (threadTask?.status === 'cancelled') {
        setSendErr('该后台任务已取消，无法再插话')
        return
      }
      if (!overrideText) {
        setDraft('')
        if (pendingAtt.length > 0) setAttachments([])
        if (pendingPastes.length > 0) {
          setFoldedPastes([])
          pasteCounterRef.current = 0
        }
      }
      setScrollToBottomSeq((n) => n + 1)
      const steerRes = await actions.steerTask(effectiveTaskId, text)
      if (!steerRes.ok) {
        setSendErr(steerRes.error || refusalText(steerRes.status))
        if (!overrideText) setDraft(text)
      } else {
        setSteerFeedback(steerOutcome(steerRes.body as { applied?: unknown; queued?: unknown }))
      }
      return
    }

    let targetThread: Thread | undefined = thread
    if (!targetThread) {
      // Never spawn a stray thread before bootstrap has delivered existing threads.
      if (!store.loaded) {
        setSendErr('正在同步对话列表，请稍候重试')
        return
      }
      const created = await actions.createThread({ domain: 'work' })
      if (!created.ok) {
        setSendErr(created.error || '新建对话失败，请检查与主节点的连接状态')
        return
      }
      const tid = (created.body as { thread?: Thread } | null)?.thread?.id
      if (tid) targetThread = store.get('thread', tid)?.data
    }
    if (!targetThread) {
      setSendErr('尚未就绪，请等待主节点同步对话列表后重试')
      return
    }
    if (!overrideText) {
      setDraft('')
      if (pendingAtt.length > 0) setAttachments([])
      if (pendingPastes.length > 0) {
        setFoldedPastes([])
        pasteCounterRef.current = 0
      }
    }
    setScrollToBottomSeq((n) => n + 1)
    const useTier = overrideTier ?? selectedTier
    const useThinking = overrideThinking ?? thinking
    const writeRes = await actions.sendMessage(targetThread, text, {
      tier: useTier,
      thinking: useThinking,
      ...(pendingAtt.length > 0
        ? {
            attachments: pendingAtt.map((a) => ({
              name: a.name,
              mime: a.mime,
              data_b64: a.data_b64,
            })),
          }
        : {}),
    })
    if (!writeRes.ok) {
      const tid = targetThread.id
      const failId = writeRes.op && writeRes.op !== '-' ? writeRes.op : `fail-${Date.now().toString(36)}`
      const errText = writeRes.error || refusalText(writeRes.status)
      setFailedSendsByThread((prev) => ({
        ...prev,
        [tid]: [
          ...(prev[tid] ?? []).filter((x) => x.id !== failId),
          {
            id: failId,
            text,
            error: errText,
            ts: Date.now(),
            tier: useTier,
            thinking: useThinking,
            ...(pendingAtt.length > 0 ? { attachments: pendingAtt } : {}),
          },
        ],
      }))
    }
  }

  const handleRetryFailedSend = (item: FailedSendItem) => {
    if (thread) clearFailedSend(thread.id, item.id)
    writes.dismiss(item.id)
    void send(item.text, item.tier, item.thinking, item.attachments ?? [])
  }

  const handleEditFailedSend = (item: FailedSendItem) => {
    if (thread) clearFailedSend(thread.id, item.id)
    writes.dismiss(item.id)
    setDraft(mergeFailedIntoDraft(draftRef.current, item.text))
    if (item.attachments && item.attachments.length > 0) {
      setAttachments((prev) => mergeFailedAttachments(prev, item.attachments))
    }
    setSlashDismissed(true)
    focusComposerEnd()
  }

  const handleDiscardFailedSend = (id: string) => {
    if (thread) clearFailedSend(thread.id, id)
    writes.dismiss(id)
  }

  const handleQuoteText = (selectedText: string) => {
    setDraft(mergeQuoteIntoDraft(draftRef.current, selectedText))
    setSlashDismissed(true)
    focusComposerEnd()
  }

  const handlePrefillPrompt = (promptText: string) => {
    const clean = promptText.trim()
    if (!clean) return
    setDraft(clean)
    setSlashDismissed(true)
    focusComposerEnd()
  }

  const executeSlash = (cmd: SlashCommand) => {
    setDraft('')
    setSlashDismissed(true)
    switch (cmd.name) {
      case 'new':
        void send('/new')
        break
      case 'task':
        prefillTaskPrompt('')
        break
      case 'stop':
        if (activeRun) void actions.stopRun(activeRun.id)
        else void send('/stop')
        break
      case 'cancel':
        if (activeRun) void actions.stopRun(activeRun.id)
        else void send('/cancel')
        break
      case 'ease':
        void actions.setEase(!easeOn)
        break
      case 'gua':
        openLensPanel('liuyao')
        break
      case 'zhanbu':
        openLensPanel('zhanbu')
        break
      case 'bazi':
        openLensPanel('bazi')
        break
      case 'ziwei':
        openLensPanel('ziwei')
        break
      case 'mirror':
        setMirrorForcedOpen(true)
        break
      case 'work':
      case 'expert':
      case 'light':
        setSelectedTier(cmd.name)
        taRef.current?.focus()
        break
      case 'models':
        onOpenSettings('models')
        break
      case 'connectors':
        onOpenSettings('connectors')
        break
    }
  }

  if (!booted && !pairing) {
    return (
      <div
        data-testid="chat-boot-placeholder"
        className="h-full flex flex-col items-center justify-center bg-[var(--bg-canvas)] text-xs text-[var(--ink-tertiary)] select-none"
      >
        <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)]/60 animate-pulse" />
      </div>
    )
  }

  if (!pairing) {
    return (
      <UnpairedWelcome
        incomingLink={incomingPairLink}
        onOpenVpsSetup={() => onOpenSettings('devices')}
      />
    )
  }

  // PD-08 M2: pinned 「等你」 unified cross-project blocking queue in full main canvas
  if (canvasMode === 'waiting') {
    return (
      <WaitingQueueCanvas
        onSelect={onSelect}
        onOpenThread={(tid) => onOpenThread?.(tid)}
        onOpenTaskThread={(tkId, tid) => onOpenTaskThread?.(tkId, tid)}
        onOpenMatter={onOpenMatter}
      />
    )
  }

  const threadProject = thread?.project_id ? projectList.find((p) => p.id === thread.project_id) ?? null : null
  const taskComposerPlaceholder = threadTask
    ? threadTask.status === 'cancelled'
      ? '该任务已取消，无法再发送插话'
      : isEnded(threadTask)
        ? '接着这个后台会话再说一句（Enter 发送）…'
        : `${steerHint(threadTask)}（Enter 直接插话）…`
    : undefined

  return (
    <div className="h-full flex flex-col relative overflow-hidden">
      {/* Full-canvas Background Agent Thread Header OR Subtle Discussion Thread Context Header */}
      {isTaskThread && threadTask ? (
        <TaskThreadHeader
          task={threadTask}
          thread={thread}
          projects={projectList}
          onSelect={onSelect}
        />
      ) : thread && thread.lane !== 'console:main' ? (
        <div className="shrink-0 border-b border-[var(--border-subtle)] bg-[var(--bg-canvas)]/90">
          <div className="px-5 py-2 flex items-center justify-between gap-3 text-xs">
            <div className="flex items-center gap-2 min-w-0 flex-1">
              <span className="text-xs text-[var(--ink-tertiary)] shrink-0">
                {threadProject ? threadProject.name : '未归类'}
              </span>
              <span className="text-xs text-[var(--border-strong)] shrink-0">/</span>
              {specialistId ? (
                <span
                  data-testid="specialist-header-badge"
                  className="inline-flex items-center gap-1 px-2 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)] font-medium shrink-0"
                  title={activeSpecialist?.description || `专项角色 ${specialistId}`}
                >
                  <Icon name={activeSpecialist?.readonly === false ? 'sliders' : 'shield'} size={11} />
                  <span>专项角色</span>
                </span>
              ) : null}
              {editingTitle ? (
                <div className="flex items-center gap-1.5 flex-1 max-w-md">
                  <input
                    type="text"
                    autoFocus
                    value={titleDraft}
                    onChange={(e) => setTitleDraft(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) {
                        const t = titleDraft.trim()
                        if (t) void actions.patchThread(thread.id, { title: t })
                        setEditingTitle(false)
                      } else if (e.key === 'Escape') {
                        e.preventDefault() // consumed: keep the global Escape from clearing the inspector
                        setEditingTitle(false)
                      }
                    }}
                    className="flex-1 px-2 py-0.5 rounded-[var(--r-micro)] border border-[var(--accent)] bg-[var(--bg-surface)] text-xs focus:outline-none"
                  />
                  <button
                    type="button"
                    onClick={() => {
                      const t = titleDraft.trim()
                      if (t) void actions.patchThread(thread.id, { title: t })
                      setEditingTitle(false)
                    }}
                    className="ut-btn-primary px-2.5 py-0.5 text-xs"
                  >
                    保存
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  onClick={() => { setTitleDraft(thread.title || activeSpecialist?.name || ''); setEditingTitle(true) }}
                  className="inline-flex items-center gap-1.5 text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] transition-colors truncate"
                  title="点击重命名对话"
                >
                  <span className="font-medium truncate">
                    {thread.title || activeSpecialist?.name || `对话 ${thread.id.slice(0, 6)}`}
                  </span>
                  <Icon name="edit" size={12} className="text-[var(--ink-tertiary)] shrink-0" />
                </button>
              )}
              {specialistId && !activeSpecialist ? (
                <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--status-pending-bg)] text-[var(--status-warn)] text-xs shrink-0">
                  已停用
                </span>
              ) : null}
            </div>
            <span className="inline-flex items-center gap-2 shrink-0 min-w-0">
              <ThreadProjectPicker thread={thread} projects={projectList} />
              {specialistId ? (
                <>
                  <span
                    data-testid="specialist-mode-pill"
                    className={`px-1.5 py-0.5 rounded-[var(--r-micro)] text-xs shrink-0 ${
                      activeSpecialist?.readonly === false
                        ? 'bg-[var(--status-pending-bg)] text-[var(--status-warn)]'
                        : 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)]'
                    }`}
                  >
                    {activeSpecialist?.readonly === false ? '可写' : '只读'}
                  </span>
                  <span
                    data-testid="specialist-domain-pill"
                    className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] text-xs text-[var(--ink-tertiary)] shrink-0"
                  >
                    {thread.domain === 'personal' ? '私人域' : '工作域 · 隔离 self/'}
                  </span>
                  <button
                    type="button"
                    data-testid="specialist-header-config"
                    onClick={() => onOpenSettings('config', { configFile: 'specialists.yaml' })}
                    className="text-xs text-[var(--ink-tertiary)] hover:text-[var(--accent)] transition-colors shrink-0"
                    title="编辑专项角色配置（specialists.yaml）"
                  >
                    配置
                  </button>
                </>
              ) : (
                <>
                  <ThreadMatterPicker thread={thread} matters={matterList} />
                  <span className="text-xs text-[var(--ink-tertiary)] shrink-0">
                    {thread.domain === 'personal' ? '私人域' : '工作域'}
                  </span>
                </>
              )}
              <ContextRing threadId={thread.id} activeRun={Boolean(activeRun)} />
            </span>
          </div>
          {specialistId && activeSpecialist?.description ? (
            <div
              data-testid="specialist-description-strip"
              className="px-5 pb-1.5 text-xs text-[var(--ink-tertiary)] truncate"
            >
              {activeSpecialist.description}
            </div>
          ) : null}
        </div>
      ) : thread ? (
        <div
          data-testid="main-thread-context-bar"
          className="shrink-0 px-5 pt-1.5 flex items-center justify-end empty:hidden"
        >
          <ContextRing threadId={thread.id} activeRun={Boolean(activeRun)} />
        </div>
      ) : null}

      {/* Keep top-of-chat uncluttered: surface only real blocking readiness issues on chat threads (not background task threads) */}
      {!isTaskThread ? (
        <SetupBanner
          missingModels={missingModels && !dismissedBanners.has('missing_models')}
          savedModelLabel={savedModelLabel}
          restoringModels={restoringModels}
          restoreError={restoreModelsErr}
          missingProfile={false}
          hubDrift={hubDrift && !dismissedBanners.has('hub_drift') ? hubDrift : null}
          onRestoreModels={savedModelProfile ? () => void restoreModelsFromVault() : undefined}
          onConfigureModels={() => onOpenSettings('models')}
          onConfigureProfile={() => onOpenSettings('profile')}
          onUpgradeHub={() => onOpenSettings('devices')}
          onDismiss={(kind) => setDismissedBanners((prev) => new Set(prev).add(kind))}
        />
      ) : null}

      {/* Zero-Jump Pending Approval Dock (hidden on task threads where TaskThreadHeader surfaces inline approval) */}
      {!isTaskThread ? (
        <PendingApprovalDock
          onSelect={onSelect}
          onDismissDelivery={dismissDelivery}
        />
      ) : null}

      {/* Quiet Collapsible Morning Notice (US-03 · zero placeholder when no facts) */}
      {!isTaskThread ? (
        <MorningNoticeCard
          data={morningData}
          onSelect={onSelect}
          onOpenReading={openReadingInInspector}
        />
      ) : null}

      {/* Calm Dismissible First-Impression Mirror Card (cold-start !birthReady or explicit /mirror) */}
      {!isTaskThread && (mirrorForcedOpen || (!mirrorDismissed && profileForm !== null && !birthReady && rows.length === 0)) ? (
        <div className="shrink-0 px-5 pt-2.5 max-h-[55vh] overflow-y-auto">
          <FirstImpressionMirrorCard
            onDismiss={() => {
              setMirrorForcedOpen(false)
              setMirrorDismissed(true)
            }}
            onBirthSaved={() => {
              setMirrorForcedOpen(true)
              reloadProfile()
            }}
            onOpenVoiceSetup={(seed) => {
              requestVoiceSetup(seed)
              onOpenSettings('profile')
            }}
          />
        </div>
      ) : null}

      {/* Scrollable Timeline + Floating Scroll-to-Bottom Pill + QuoteSelectionOverlay */}
      <ChatTimeline
        thread={thread}
        activeTask={isTaskThread ? threadTask : undefined}
        storeLoaded={storeLoaded}
        taskSteps={isTaskThread && threadTask ? undefined : threadTask?.steps}
        rows={rows}
        live={live}
        nodes={nodes}
        activeRun={activeRun}
        latestFailedRun={latestFailedRun}
        lastOwnerText={lastOwnerText}
        nextBefore={nextBefore}
        paging={paging}
        queuedCount={queuedInputs.length}
        scrollToBottomSeq={scrollToBottomSeq}
        missingModels={missingModels}
        missingProfile={missingProfile}
        failedSends={currentFailedSends}
        onRetryFailedSend={handleRetryFailedSend}
        onEditFailedSend={handleEditFailedSend}
        onDiscardFailedSend={handleDiscardFailedSend}
        onQuoteText={handleQuoteText}
        onPrefillPrompt={handlePrefillPrompt}
        onPreviewImage={setLightbox}
        onInspectReading={openReadingInInspector}
        onOpenTaskThread={onOpenTaskThread}
        onLoadOlder={() => void loadOlder()}
        onSend={(t) => void send(t)}
        onSelect={onSelect}
        onOpenSettings={onOpenSettings}
      />

      {/* Inline Chat-Native Divination & Natal Inquiry Card (/gua, /zhanbu, /bazi, /ziwei) */}
      {lensPanel.open ? (
        <div
          className="ut-lens-composer-dock"
          style={{ bottom: 'calc(var(--composer-h, 9.5rem) + 0.5rem)' }}
        >
          <ChatLensComposerCard
            initialTab={lensPanel.tab}
            initialQuestion={lensPanel.question}
            matters={matterList}
            birthReady={birthReady}
            onClose={() => setLensPanel((prev) => ({ ...prev, open: false }))}
            onInsertToComposer={handlePrefillPrompt}
            onOpenMirror={() => setMirrorForcedOpen(true)}
            onSelectReading={openReadingInInspector}
          />
        </div>
      ) : null}

      {/* Floating Island Composer */}
      <ChatComposer
        taRef={taRef}
        connState={connState}
        activeRun={activeRun}
        refusal={refusal}
        easeOn={easeOn}
        easeBusy={easeBusy}
        queuedInputs={queuedInputs}
        busyQueuedId={busyQueuedId}
        canSteerQueued={canSteerQueued}
        onEditQueued={(inp) => void handleQueuedAction('edit', inp)}
        onDeleteQueued={(inp) => void handleQueuedAction('delete', inp)}
        onSteerQueued={canSteerQueued ? (inp) => void handleQueuedAction('steer', inp) : undefined}
        steerFeedback={steerFeedback}
        onClearSteerFeedback={() => setSteerFeedback(null)}
        draftStorageWarning={draftStorageWarning}
        onDismissDraftStorageWarning={() => setDraftStorageWarning(null)}
        sendErr={sendErr}
        onClearSendErr={() => setSendErr(null)}
        draft={draft}
        onDraftChange={setDraft}
        attachments={attachments}
        onAddAttachmentFiles={(files) => void addAttachmentFiles(files)}
        onRemoveAttachment={(id) => setAttachments((prev) => prev.filter((x) => x.id !== id))}
        foldedPastes={foldedPastes}
        onAddFoldedPaste={addFoldedPaste}
        onRemoveFoldedPaste={removeFoldedPaste}
        onExpandFoldedPaste={expandFoldedPaste}
        onPreviewImage={setLightbox}
        selectedTier={selectedTier}
        onChangeTier={setSelectedTier}
        tierOptions={tierOptions}
        isAgyHarness={isAgyHarness}
        thinking={thinking}
        onToggleThinking={setThinking}
        slashIdx={slashIdx}
        onSlashIdxChange={setSlashIdx}
        slashDismissed={slashDismissed}
        onSlashDismiss={() => setSlashDismissed(true)}
        onExecuteSlash={executeSlash}
        onSend={() => void send()}
        onOpenSettings={onOpenSettings}
        specialists={specialists}
        lensOpen={lensPanel.open}
        onToggleLens={() => setLensPanel((prev) => ({ ...prev, open: !prev.open }))}
        placeholder={taskComposerPlaceholder}
        disabled={Boolean(isTaskThread && threadTask?.status === 'cancelled')}
        taskExecutorLabel={isTaskThread && threadTask ? (threadTask.agent || 'Agent') : null}
      />

      <ImageLightbox
        open={lightbox !== null}
        src={lightbox?.src ?? null}
        filename={lightbox?.filename}
        onClose={() => setLightbox(null)}
      />
    </div>
  )
}
