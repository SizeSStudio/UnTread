import { useEffect, useMemo, useRef, useState } from 'react'
import type { Learned, Proposal, SelfItem } from '../../../../protocol/api/entities.ts'
import type { LearnedRes } from '../../../../protocol/api/itself.ts'
import { store, w5 } from '../conn/client.ts'
import { isComposingKey } from '../../../shared/src/render/ime.ts'
import { parseMarkdown } from '../../../shared/src/render/md.ts'
import { useList } from '../store/hooks.ts'
import inkDark from '../assets/ink-hero-dark.jpg'
import inkLight from '../assets/ink-hero-light.jpg'
import { VoiceCard } from '../components/VoiceCard.tsx'
import { toast } from '../components/toast.tsx'
import { Icon } from '../lib/icons.tsx'
import { MotionIndicator, useFlipList } from '../lib/motion.ts'
import { fmtTime, RefusalBanner, useTarget, useViewing } from '../lib/runtime.tsx'
import { useTheme } from '../lib/theme.ts'
import { useHubGet, type InspectorSelection, type SettingsPane } from '../lib/workbench.ts'
import { Markdown } from '../render/Markdown.tsx'
import { requestVoiceSetup } from './settings/VoiceSetup.tsx'

type SelfPagesRes = { pages: { path: string; title: string | null; editable: boolean }[] }
type SelfPageRes = { path: string; text: string; hash: string; mtime: number | null }
type SelfItemsRes = { seq: number; items: SelfItem[] }
type ProposalsRes = { seq: number; proposals: Proposal[] }
type MarkableSelfStatus = 'endorsed' | 'dropped' | 'candidate' | 'seeing_off' | 'let_go'
const MARKABLE_SELF_STATUSES = new Set<string>(['endorsed', 'dropped', 'candidate', 'seeing_off', 'let_go'])

const LIFECYCLE = [
  { key: 'candidate', label: '看见' },
  { key: 'endorsed', label: '认可，我想改' },
  { key: 'seeing_off', label: '送一程' },
  { key: 'let_go', label: '放下' },
]

const STATUS_HINT: Record<string, string> = {
  candidate: '刚被观察到的线索，等待你判断是否属实',
  endorsed: '正在刻意留意 · 开启场景轻提',
  seeing_off: '已能自己察觉 · 系统停止主动提醒，进入静默陪伴',
  let_go: '已放下，不再攒证据或主动提起',
  faded: '很久未再出现，已淡出提醒',
  dropped: '已标记为「不是这样」，写入抑制指纹不再重提',
}

function stepIndexOf(status: string): number {
  if (status === 'candidate') return 0
  if (status === 'endorsed') return 1
  if (status === 'seeing_off') return 2
  if (status === 'let_go' || status === 'faded') return 3
  return -1
}

const CONSENT_BADGE: Record<string, { label: string; cls: string }> = {
  candidate: { label: '仅看见 · 不提醒', cls: 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)] border-[var(--border-subtle)]' },
  endorsed: { label: '已认可 · 场景轻提', cls: 'bg-[var(--accent-soft)] text-[var(--accent)] border-[var(--accent)]/30' },
  seeing_off: { label: '送一程 · 静默陪伴', cls: 'bg-[var(--status-online-bg)] text-[var(--status-ok)] border-[var(--status-ok)]/30' },
  let_go: { label: '已放下', cls: 'bg-[var(--bg-subtle)] text-[var(--ink-tertiary)] border-[var(--border-subtle)]' },
  faded: { label: '已淡出', cls: 'bg-[var(--bg-subtle)] text-[var(--ink-tertiary)] border-[var(--border-subtle)]' },
  dropped: { label: '已否定', cls: 'bg-[var(--bg-subtle)] text-[var(--ink-tertiary)] border-[var(--border-subtle)]' },
}

function HabitLoopCard({
  item,
  selected,
  onSelect,
}: {
  item: SelfItem
  selected: boolean
  onSelect: () => void
}) {
  const { busy, refusal } = useTarget(`self_item:${item.id}`)
  const isOptimistic = item.id.startsWith('op:')
  const stepIdx = stepIndexOf(item.status)
  const consent = CONSENT_BADGE[item.status]

  const markWithUndo = async (nextStatus: MarkableSelfStatus, label: string, tone: 'success' | 'message' = 'message') => {
    const prev = item.status
    const undoStatus: MarkableSelfStatus | null = MARKABLE_SELF_STATUSES.has(prev) ? (prev as MarkableSelfStatus) : null
    const r = await w5.markSelfItem(item.id, { status: nextStatus })
    if (r.ok) {
      const opts = undoStatus
        ? { action: { label: '撤销', onClick: () => void w5.markSelfItem(item.id, { status: undoStatus }) } }
        : undefined
      if (tone === 'success') toast.success(label, opts)
      else toast.message(label, opts)
    }
  }

  const dismissWithUndo = async () => {
    const prev = item.status
    const undoStatus: MarkableSelfStatus | null = MARKABLE_SELF_STATUSES.has(prev) ? (prev as MarkableSelfStatus) : null
    const r = await w5.dismiss(`self_item:${item.id}`)
    if (r.ok) {
      const dismissalId = (r.body as { dismissal?: { id?: string } } | null)?.dismissal?.id
      toast.message(
        '已标记为「不是这样」',
        dismissalId || undoStatus
          ? {
              action: {
                label: '撤销',
                onClick: () => {
                  void (async () => {
                    if (dismissalId) await w5.liftDismissal(dismissalId)
                    if (undoStatus) await w5.markSelfItem(item.id, { status: undoStatus })
                  })()
                },
              },
            }
          : undefined,
      )
    }
  }

  return (
    <div
      data-testid={`habit-card-${item.id}`}
      data-flip-key={item.id}
      onClick={onSelect}
      className={`ut-card ut-card-hover p-4 flex flex-col gap-3 cursor-pointer ${
        selected ? 'border-[var(--accent)] ring-1 ring-[var(--accent)]/30' : ''
      }`}
    >
      <div className="flex items-start justify-between gap-2">
        <div className="flex items-center gap-1.5 flex-wrap">
          <span className="px-2 py-0.5 rounded-[var(--r-micro)] text-xs font-medium bg-[var(--accent-soft)] text-[var(--accent)]">
            {item.kind === 'habit' ? '习气小环' : '节律小环'}
          </span>
          {item.side ? (
            <span
              className={`px-2 py-0.5 rounded-[var(--r-micro)] text-xs ${
                item.side === 'drain'
                  ? 'bg-[var(--status-warn)]/12 text-[var(--status-warn)]'
                  : 'bg-[var(--status-ok)]/12 text-[var(--status-ok)]'
              }`}
            >
              {item.side === 'drain' ? '耗神' : '养神'}
            </span>
          ) : null}
          {consent ? (
            <span className={`px-2 py-0.5 rounded-full border text-xs font-medium ${consent.cls}`}>
              {consent.label}
            </span>
          ) : null}
        </div>
        <span className="text-xs text-[var(--ink-tertiary)] ut-num shrink-0">
          {isOptimistic ? '保存中…' : fmtTime(item.updated_at ?? item.last_seen ?? item.first_seen)}
        </span>
      </div>

      <div className="text-[14.5px] font-medium text-[var(--ink-primary)] leading-snug">{item.text}</div>

      {/* Structured Habit Loop Trace: 观察说明 + 原始出处证据 + 矛盾提示 */}
      <div className="rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/55 border border-[var(--border-subtle)]/70 px-3 py-2 flex flex-col gap-1.5 text-xs">
        {STATUS_HINT[item.status] ? (
          <div className="text-[var(--ink-secondary)] leading-relaxed">{STATUS_HINT[item.status]}</div>
        ) : null}
        {item.note ? (
          <div className="text-[var(--ink-primary)] leading-relaxed">
            <span className="text-[var(--ink-tertiary)] mr-1">我的觉察：</span>
            {item.note}
          </div>
        ) : null}
        <div className="flex items-center gap-1.5 flex-wrap pt-0.5">
          <span className="text-xs text-[var(--ink-tertiary)]">
            {item.owner_said ? '来源：本人自记' : `原始证据（${item.evidence.length}）`}
          </span>
          {item.evidence.slice(0, 2).map((ref) => (
            <span
              key={ref}
              className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-surface)] border border-[var(--border-subtle)] font-mono text-xs text-[var(--ink-secondary)] max-w-[140px] truncate"
            >
              {ref}
            </span>
          ))}
          {item.evidence.length > 2 ? (
            <span className="text-xs text-[var(--accent)]">+{item.evidence.length - 2} 处</span>
          ) : null}
          {item.mismatch.length > 0 ? (
            <span className="ml-auto px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--status-pending-bg)] text-[var(--status-warn)] text-xs">
              与 {item.mismatch.length} 条已认项对不上
            </span>
          ) : null}
        </div>
      </div>

      {/* 4-Stage Lifecycle Rail: 看见 — 愿改 — 送一程 — 放下 */}
      {stepIdx >= 0 ? (
        <div className="flex items-center gap-1.5 pt-0.5">
          {LIFECYCLE.map((st, i) => {
            const passed = i <= stepIdx
            const current = i === stepIdx
            return (
              <div key={st.key} className="flex items-center gap-1.5 flex-1">
                <div className="flex items-center gap-1 shrink-0">
                  <span
                    className={`w-1.5 h-1.5 rounded-full ${
                      current
                        ? 'bg-[var(--accent)] ring-2 ring-[var(--accent-soft)]'
                        : passed
                          ? 'bg-[var(--accent)]/60'
                          : 'bg-[var(--border-strong)]'
                    }`}
                  />
                  <span
                    className={`text-xs ${
                      current
                        ? 'text-[var(--accent)] font-semibold'
                        : passed
                          ? 'text-[var(--ink-secondary)]'
                          : 'text-[var(--ink-tertiary)]'
                    }`}
                  >
                    {st.label}
                  </span>
                </div>
                {i < LIFECYCLE.length - 1 ? (
                  <div className={`h-px flex-1 ${i < stepIdx ? 'bg-[var(--accent)]/40' : 'bg-[var(--border-subtle)]'}`} />
                ) : null}
              </div>
            )
          })}
        </div>
      ) : null}

      {/* Direct Lifecycle Actions */}
      {!isOptimistic && item.status !== 'let_go' && item.status !== 'dropped' ? (
        <div className="flex items-center gap-1.5 flex-wrap pt-1 border-t border-[var(--border-subtle)]" onClick={(e) => e.stopPropagation()}>
          {item.status === 'candidate' ? (
            <button
              type="button"
              disabled={Boolean(busy)}
              onClick={() => void markWithUndo('endorsed', '已认可，开启场景轻提', 'success')}
              className="ut-btn-primary px-2.5 py-1 text-xs font-medium"
            >
              认可，我想改
            </button>
          ) : null}
          {item.status === 'endorsed' ? (
            <button
              type="button"
              disabled={Boolean(busy)}
              onClick={() => void markWithUndo('seeing_off', '已进入「送一程」静默陪伴', 'success')}
              className="ut-btn-primary px-2.5 py-1 text-xs font-medium"
              title="连续多次已能自己察觉后，停止主动提醒进入静默陪伴"
            >
              送一程（停提醒）
            </button>
          ) : null}
          {item.status === 'seeing_off' || item.status === 'faded' ? (
            <>
              <button
                type="button"
                disabled={Boolean(busy)}
                onClick={() => void markWithUndo('let_go', '已放下这条旧辙')}
                className="ut-btn-primary px-2.5 py-1 text-xs font-medium"
              >
                放下
              </button>
              <button
                type="button"
                disabled={Boolean(busy)}
                onClick={() => void markWithUndo('endorsed', '已恢复场景轻提', 'success')}
                className="ut-btn-sec px-2.5 py-1 text-xs"
              >
                恢复轻提
              </button>
            </>
          ) : null}
          <button
            type="button"
            data-testid={`habit-dismiss-${item.id}`}
            disabled={Boolean(busy)}
            onClick={() => void dismissWithUndo()}
            className="ut-btn-ghost px-2.5 py-1 text-xs ml-auto"
          >
            不是这样
          </button>
        </div>
      ) : null}

      <RefusalBanner op={refusal} />
    </div>
  )
}

export function SelfView({
  selection,
  onSelect,
  onOpenSettings,
}: {
  selection: InspectorSelection
  onSelect: (sel: InspectorSelection) => void
  onOpenSettings?: (pane: SettingsPane) => void
}) {
  useViewing('self')
  const { resolved } = useTheme()

  // Strictly use self/practice.md (Hub self.ts requires self/ prefix!)
  const [pagePath, setPagePath] = useState('self/practice.md')
  const [editingPage, setEditingPage] = useState(false)
  const [pageDraft, setPageDraft] = useState('')
  const [filter, setFilter] = useState<'all' | 'habit' | 'rhythm' | 'drain' | 'nourish'>('all')
  const [showArchive, setShowArchive] = useState(false)
  const [showDismissed, setShowDismissed] = useState(false)
  const [newKind, setNewKind] = useState<'habit' | 'rhythm'>('habit')
  const [newSide, setNewSide] = useState<'drain' | 'nourish' | ''>('drain')
  const [newText, setNewText] = useState('')
  const [confirmVetoId, setConfirmVetoId] = useState<string | null>(null)
  const [confirmProposalRollbackId, setConfirmProposalRollbackId] = useState<string | null>(null)

  const { data: pagesRes } = useHubGet<SelfPagesRes>('/api/v1/self/pages')
  const { data: pageRes, reload: reloadPage } = useHubGet<SelfPageRes>('/api/v1/self/page', { path: pagePath })
  const { data: itemsRes } = useHubGet<SelfItemsRes>('/api/v1/self/items')
  const { data: learnedRes, reload: reloadLearned } = useHubGet<LearnedRes>('/api/v1/learned')
  const { data: proposalsRes, reload: reloadProposals } = useHubGet<ProposalsRes>('/api/v1/proposals')

  useEffect(() => {
    if (itemsRes?.items) for (const it of itemsRes.items) store.current('self_item', it, itemsRes.seq)
  }, [itemsRes])

  useEffect(() => {
    if (!editingPage && pageRes) setPageDraft(pageRes.text)
  }, [pageRes, editingPage])

  const storeItems = useList(store, 'self_item')
  const { busy: pageBusy, refusal: pageRefusal } = useTarget(`self_page:${pagePath}`)
  const { busy: addBusy, refusal: addRefusal } = useTarget('self_items')

  const editablePages = useMemo(() => {
    const list = pagesRes?.pages ?? []
    if (!list.some((p) => p.path === 'self/practice.md')) {
      return [{ path: 'self/practice.md', title: '当下功课', editable: true }, ...list]
    }
    return list
  }, [pagesRes])

  const currentPageMeta = editablePages.find((p) => p.path === pagePath)
  const canEditCurrent = currentPageMeta?.editable !== false
  const pageMdTree = useMemo(() => parseMarkdown(pageRes?.text || '（还没有写当下功课，点击右上角「编辑功课」开始记一句。）'), [pageRes?.text])

  const activeItems = useMemo(() => {
    return storeItems
      .map((r) => r.data)
      .filter((it) => it.status !== 'let_go' && it.status !== 'faded' && it.status !== 'dropped')
      .filter((it) => {
        if (filter === 'habit') return it.kind === 'habit'
        if (filter === 'rhythm') return it.kind === 'rhythm'
        if (filter === 'drain') return it.side === 'drain'
        if (filter === 'nourish') return it.side === 'nourish'
        return true
      })
      .sort((a, b) => (b.updated_at ?? b.last_seen ?? 0) - (a.updated_at ?? a.last_seen ?? 0))
  }, [storeItems, filter])
  // Status changes re-sort / drop cards: let the grid reflow continuously (FLIP).
  const habitGridRef = useRef<HTMLDivElement>(null)
  useFlipList(habitGridRef, activeItems.map((it) => it.id).join('|'))

  const archivedItems = useMemo(
    () => storeItems.map((r) => r.data).filter((it) => it.status === 'let_go' || it.status === 'faded'),
    [storeItems],
  )

  const dismissedItems = useMemo(
    () => storeItems.map((r) => r.data).filter((it) => it.status === 'dropped'),
    [storeItems],
  )

  const savePage = async () => {
    const hash = pageRes?.hash ?? ''
    const r = await w5.putSelfPage(pagePath, pageDraft, hash)
    if (r.ok) {
      setEditingPage(false)
      toast.success('功课已保存')
      reloadPage()
    }
  }

  const addSelfItem = async () => {
    const text = newText.trim()
    if (!text) return
    const r = await w5.createSelfItem({
      kind: newKind,
      text,
      ...(newSide ? { side: newSide } : {}),
    })
    if (r.ok) {
      setNewText('')
      toast.success('已记下一条觉察')
    }
  }

  const stageCounts = useMemo(() => {
    const all = storeItems.map((r) => r.data)
    return {
      candidate: all.filter((it) => it.status === 'candidate').length,
      endorsed: all.filter((it) => it.status === 'endorsed').length,
      seeing_off: all.filter((it) => it.status === 'seeing_off').length,
      let_go: all.filter((it) => it.status === 'let_go' || it.status === 'faded').length,
    }
  }, [storeItems])

  const liveLearned: Learned[] = (learnedRes?.items ?? []).filter((l) => l.status === 'live')
  const proposals: Proposal[] = (proposalsRes?.proposals ?? []).filter((p) => p.status !== 'rejected')

  return (
    <div className="h-full overflow-y-auto px-6 py-5">
      <div className="max-w-[960px] flex flex-col gap-6">
        {/* Ink-Wash Hero: 当下功课 (self/practice.md) */}
        <section className="ut-card overflow-hidden">
          <div className="relative min-h-[116px] flex items-end justify-between gap-4 p-5 border-b border-[var(--border-subtle)] overflow-hidden">
            <img
              src={resolved === 'dark' ? inkDark : inkLight}
              alt=""
              aria-hidden="true"
              className="absolute inset-0 w-full h-full object-cover opacity-50 select-none pointer-events-none"
            />
            <div
              className="absolute inset-0"
              style={{
                background:
                  resolved === 'dark'
                    ? 'linear-gradient(180deg, rgba(16,20,25,0.28) 0%, rgba(22,27,33,0.92) 100%)'
                    : 'linear-gradient(180deg, rgba(244,246,248,0.22) 0%, rgba(255,255,255,0.95) 100%)',
              }}
            />
            <div className="relative z-10 min-w-0">
              <div className="text-xs font-medium tracking-wider uppercase text-[var(--accent)]">
                自己 · 当下功课
              </div>
              <h1 className="text-[19px] font-semibold tracking-tight text-[var(--ink-primary)] mt-0.5">
                看见旧辙，走一条新路
              </h1>
            </div>
            <div className="relative z-10 flex items-center gap-2 shrink-0">
              <select
                value={pagePath}
                onChange={(e) => { setEditingPage(false); setPagePath(e.target.value) }}
                aria-label="选择 self 页面"
                className="px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)]/90 text-xs text-[var(--ink-primary)]"
              >
                {editablePages.map((p) => (
                  <option key={p.path} value={p.path}>
                    {p.title ? `${p.title} (${p.path})` : p.path}
                  </option>
                ))}
              </select>
              {canEditCurrent ? (
                editingPage ? (
                  <>
                    <button type="button" onClick={() => { setEditingPage(false); setPageDraft(pageRes?.text ?? '') }} className="ut-btn-ghost px-2.5 py-1.5 text-xs bg-[var(--bg-surface)]/90">
                      取消
                    </button>
                    <button type="button" disabled={Boolean(pageBusy)} onClick={() => void savePage()} className="ut-btn-primary px-3 py-1.5 text-xs font-medium">
                      {pageBusy ? '保存中…' : '保存'}
                    </button>
                  </>
                ) : (
                  <button
                    type="button"
                    data-testid="edit-practice-btn"
                    onClick={() => { setPageDraft(pageRes?.text ?? ''); setEditingPage(true) }}
                    className="ut-btn-ghost px-3 py-1.5 text-xs bg-[var(--bg-surface)]/90 inline-flex items-center gap-1"
                  >
                    <Icon name="edit" size={12} />
                    <span>编辑功课</span>
                  </button>
                )
              ) : null}
            </div>
          </div>

          <div className="p-5">
            {editingPage ? (
              <textarea
                data-testid="practice-editor"
                value={pageDraft}
                onChange={(e) => setPageDraft(e.target.value)}
                rows={8}
                placeholder="用 Markdown 写下你这一阶段的功课…"
                className="w-full p-3 rounded-[var(--r-inset)] border border-[var(--accent)] bg-[var(--bg-subtle)]/40 font-mono text-xs leading-relaxed text-[var(--ink-primary)] focus:outline-none resize-y"
              />
            ) : (
              <Markdown tree={pageMdTree} />
            )}
            <RefusalBanner op={pageRefusal} className="mt-3" />
          </div>
        </section>

        {/* 说话的方式 (VOICE.md, §寸7): same level and restraint as 当下功课 */}
        <VoiceCard onOpenSetup={onOpenSettings ? () => { requestVoiceSetup(); onOpenSettings('profile') } : undefined} />

        {/* Unified Habit & Rhythm Loop */}
        <section className="flex flex-col gap-3">
          <div className="flex items-center justify-between flex-wrap gap-2">
            <div>
              <h2 className="text-[15px] font-semibold text-[var(--ink-primary)]">习气与节律（{activeItems.length}）</h2>
              <p className="text-xs text-[var(--ink-tertiary)]">
                点击任意卡片可在右侧检查器查看出处证据与补充个人觉察
              </p>
            </div>
            <div data-motion-group className="flex items-center gap-1 flex-wrap">
              {[
                { id: 'all', label: '全部' },
                { id: 'habit', label: '习气' },
                { id: 'rhythm', label: '节律' },
                { id: 'drain', label: '耗神' },
                { id: 'nourish', label: '养神' },
              ].map((f) => (
                <button
                  key={f.id}
                  type="button"
                  aria-pressed={filter === f.id}
                  onClick={() => setFilter(f.id as typeof filter)}
                  className={`relative isolate px-2.5 py-1 rounded-[var(--r-inset)] text-xs border transition-colors ${
                    filter === f.id
                      ? 'border-transparent text-[var(--accent)] font-medium'
                      : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
                  }`}
                >
                  {filter === f.id ? (
                    <MotionIndicator bleed className="rounded-[var(--r-inset)] border border-[var(--accent)] bg-[var(--accent-soft)]" />
                  ) : null}
                  {f.label}
                </button>
              ))}
            </div>
          </div>

          {/* 4-Stage Growth Loop Summary Strip */}
          <div data-testid="habit-stage-summary" className="grid grid-cols-2 sm:grid-cols-4 gap-2.5">
            {([
              { label: '看见 · 待确认', count: stageCounts.candidate, hint: '仅观察，不打扰' },
              { label: '认可 · 我想改', count: stageCounts.endorsed, hint: '开启场景轻提' },
              { label: '送一程 · 停提醒', count: stageCounts.seeing_off, hint: '静默陪伴自察' },
              { label: '已放下 · 走出来', count: stageCounts.let_go, hint: '不再攒旧证据' },
            ] as const).map((s) => (
              <div key={s.label} className="ut-card px-3.5 py-2.5 flex flex-col gap-0.5">
                <div className="text-xs text-[var(--ink-tertiary)]">{s.label}</div>
                <div className="text-[17px] font-semibold ut-num text-[var(--ink-primary)]">{s.count}</div>
                <div className="text-xs text-[var(--ink-tertiary)]">{s.hint}</div>
              </div>
            ))}
          </div>

          {/* Inline Quick Add */}
          <div className="ut-card p-3 flex items-center gap-2 flex-wrap sm:flex-nowrap">
            <select
              value={newKind}
              onChange={(e) => setNewKind(e.target.value as 'habit' | 'rhythm')}
              className="px-2 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)] text-xs"
            >
              <option value="habit">习气</option>
              <option value="rhythm">节律</option>
            </select>
            <select
              value={newSide}
              onChange={(e) => setNewSide(e.target.value as 'drain' | 'nourish' | '')}
              className="px-2 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)] text-xs"
            >
              <option value="drain">耗神</option>
              <option value="nourish">养神</option>
              <option value="">中性</option>
            </select>
            <input
              type="text"
              data-testid="new-self-item-input"
              value={newText}
              onChange={(e) => setNewText(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) void addSelfItem()
              }}
              placeholder="自己记一条觉察到的习气或身心节律…"
              className="flex-1 min-w-[200px] bg-transparent text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none"
            />
            <button
              type="button"
              data-testid="new-self-item-submit"
              disabled={Boolean(addBusy) || !newText.trim()}
              onClick={() => void addSelfItem()}
              className="ut-btn-primary px-3 py-1.5 text-xs font-medium shrink-0"
            >
              记一条
            </button>
          </div>
          <RefusalBanner op={addRefusal} />

          {activeItems.length === 0 ? (
            <div className="ut-card p-6 text-center text-xs text-[var(--ink-tertiary)]">暂无进行中的习气或节律记录</div>
          ) : (
            <div ref={habitGridRef} className="grid grid-cols-1 md:grid-cols-2 gap-3">
              {activeItems.map((it) => (
                <HabitLoopCard
                  key={it.id}
                  item={it}
                  selected={selection?.kind === 'self_item' && selection.id === it.id}
                  onSelect={() => onSelect({ kind: 'self_item', id: it.id })}
                />
              ))}
            </div>
          )}

          {archivedItems.length > 0 ? (
            <div>
              <button
                type="button"
                onClick={() => setShowArchive((v) => !v)}
                className="text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] inline-flex items-center gap-1"
              >
                <Icon name={showArchive ? 'chevronDown' : 'chevron'} size={13} />
                <span>已走出的旧辙（{archivedItems.length}）</span>
              </button>
              {showArchive ? (
                <div className="mt-2.5 grid grid-cols-1 md:grid-cols-2 gap-3 opacity-80">
                  {archivedItems.map((it) => (
                    <HabitLoopCard
                      key={it.id}
                      item={it}
                      selected={selection?.kind === 'self_item' && selection.id === it.id}
                      onSelect={() => onSelect({ kind: 'self_item', id: it.id })}
                    />
                  ))}
                </div>
              ) : null}
            </div>
          ) : null}

          {dismissedItems.length > 0 ? (
            <div>
              <button
                type="button"
                onClick={() => setShowDismissed((v) => !v)}
                className="text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] inline-flex items-center gap-1"
              >
                <Icon name={showDismissed ? 'chevronDown' : 'chevron'} size={13} />
                <span>已标记「不是这样」（不认 · {dismissedItems.length}）</span>
              </button>
              {showDismissed ? (
                <div className="mt-2.5 grid grid-cols-1 md:grid-cols-2 gap-3 opacity-70">
                  {dismissedItems.map((it) => (
                    <HabitLoopCard
                      key={it.id}
                      item={it}
                      selected={selection?.kind === 'self_item' && selection.id === it.id}
                      onSelect={() => onSelect({ kind: 'self_item', id: it.id })}
                    />
                  ))}
                </div>
              ) : null}
            </div>
          ) : null}
        </section>

        {/* It Learned & Self-Improvement Proposals */}
        <section className="flex flex-col gap-3">
          <h2 className="text-[15px] font-semibold text-[var(--ink-primary)]">
            学到的风格 & B/C 级改法提案
          </h2>
          <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
            <div className="ut-card p-4 flex flex-col gap-2.5">
              <div className="text-xs font-semibold text-[var(--ink-secondary)]">学到的风格与偏好（A 级 · {liveLearned.length}）</div>
              {liveLearned.length === 0 ? (
                <div className="text-xs text-[var(--ink-tertiary)]">暂无已学规则</div>
              ) : (
                liveLearned.slice(0, 10).map((l) => (
                  <div key={l.id} className="p-2.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/60 flex items-start justify-between gap-2 text-xs">
                    <div className="min-w-0">
                      <span className="font-mono text-xs text-[var(--ink-tertiary)] mr-1.5">{l.kind}</span>
                      <span className="text-[var(--ink-primary)]">{l.text}</span>
                    </div>
                    {confirmVetoId === l.id ? (
                      <div className="ut-reveal flex items-center gap-1 shrink-0">
                        <span className="text-xs text-[var(--status-danger)]">确认否掉？</span>
                        <button
                          type="button"
                          data-testid={`learned-veto-confirm-${l.id}`}
                          onClick={() => {
                            setConfirmVetoId(null)
                            void w5.veto(l.id).then((r) => {
                              if (r.ok) {
                                toast.message('已否掉该条偏好')
                                reloadLearned()
                              }
                            })
                          }}
                          className="px-2 py-0.5 rounded-[var(--r-btn)] bg-[var(--status-danger)] text-white text-xs font-medium"
                        >
                          确认
                        </button>
                        <button
                          type="button"
                          onClick={() => setConfirmVetoId(null)}
                          className="ut-btn-ghost px-1.5 py-0.5 text-xs"
                        >
                          取消
                        </button>
                      </div>
                    ) : (
                      <button
                        type="button"
                        data-testid={`learned-veto-${l.id}`}
                        onClick={() => setConfirmVetoId(l.id)}
                        className="text-xs text-[var(--status-danger)] hover:underline shrink-0"
                      >
                        否掉
                      </button>
                    )}
                  </div>
                ))
              )}
            </div>

            <div className="ut-card p-4 flex flex-col gap-2.5">
              <div className="flex flex-col gap-0.5">
                <div className="text-xs font-semibold text-[var(--ink-secondary)]">B/C 级改法提案（{proposals.length}）</div>
                <div className="text-xs text-[var(--ink-tertiary)]">
                  A 级风格归属左侧「学到的风格」，B/C 级改法可在此批准、拒绝或对已保留提案一键回滚。
                </div>
              </div>
              {proposals.length === 0 ? (
                <div className="text-xs text-[var(--ink-tertiary)]">暂无待定或生效中的 B/C 级提案</div>
              ) : (
                proposals.slice(0, 12).map((p) => (
                  <div key={p.id} className="p-2.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/60 flex flex-col gap-2 text-xs">
                    <div className="flex items-center justify-between gap-2">
                      <span className="font-mono font-medium text-[var(--ink-primary)]">{p.target}</span>
                      <span className="text-xs text-[var(--ink-tertiary)]">{p.status}</span>
                    </div>
                    {p.change ? <div className="text-[var(--ink-secondary)]">{p.change}</div> : null}
                    <div className="flex items-center gap-1.5 flex-wrap">
                      {p.status === 'proposed' || p.status === 'held' ? (
                        <>
                          <button
                            type="button"
                            onClick={() =>
                              void w5.decideProposal(p.id, { action: 'approve' }).then((r) => {
                                if (r.ok) {
                                  toast.success('提案已批准')
                                  reloadProposals()
                                }
                              })
                            }
                            className="ut-btn-primary px-2.5 py-0.5 text-xs"
                          >
                            批准
                          </button>
                          <button
                            type="button"
                            onClick={() =>
                              void w5.decideProposal(p.id, { action: 'reject' }).then((r) => {
                                if (r.ok) {
                                  toast.message('提案已拒绝')
                                  reloadProposals()
                                }
                              })
                            }
                            className="ut-btn-ghost px-2 py-0.5 text-xs"
                          >
                            拒绝
                          </button>
                        </>
                      ) : p.status === 'live' || p.status === 'kept' ? (
                        confirmProposalRollbackId === p.id ? (
                          <div className="ut-reveal flex items-center gap-1.5">
                            <span className="text-xs text-[var(--status-danger)]">确认回滚此提案？</span>
                            <button
                              type="button"
                              data-testid={`proposal-rollback-confirm-${p.id}`}
                              onClick={() => {
                                setConfirmProposalRollbackId(null)
                                void w5.decideProposal(p.id, { action: 'rollback' }).then((r) => {
                                  if (r.ok) {
                                    toast.message('提案已回滚')
                                    reloadProposals()
                                  }
                                })
                              }}
                              className="px-2.5 py-0.5 rounded-[var(--r-btn)] bg-[var(--status-danger)] text-white text-xs font-medium"
                            >
                              确认
                            </button>
                            <button
                              type="button"
                              onClick={() => setConfirmProposalRollbackId(null)}
                              className="ut-btn-ghost px-2 py-0.5 text-xs"
                            >
                              取消
                            </button>
                          </div>
                        ) : (
                          <button
                            type="button"
                            data-testid={`proposal-rollback-${p.id}`}
                            onClick={() => setConfirmProposalRollbackId(p.id)}
                            className="ut-btn-ghost px-2.5 py-0.5 text-xs text-[var(--status-danger)]"
                          >
                            一键回滚
                          </button>
                        )
                      ) : null}
                    </div>
                  </div>
                ))
              )}
            </div>
          </div>
        </section>
      </div>
    </div>
  )
}
