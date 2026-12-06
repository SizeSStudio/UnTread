// #160: 在办的事 by 主线 — each mainline with 子事 is a Project card (fold / unfold), loose matters sit in 未归类 and can be
// moved under one. Every move is a matter op on the hub (regroup attach / detach, POST /api/v1/matters), so it's undoable.
import { useMemo, useState } from 'react'
import type { Matter, Thread } from '../../../../../protocol/api/entities.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { w5 } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import {
  formatMatterFollowupMeta,
  groupMattersByMainline,
  matterDomainLabel,
  matterStatusMeta,
} from '../../lib/matter-detail.ts'
import { fmtTime } from '../../lib/runtime.tsx'
import type { InspectorSelection } from '../../lib/workbench.ts'
import { MatterLaunchDrawer } from './MatterLaunchDrawer.tsx'

const domainOf = (m: Matter): 'work' | 'personal' => (m.domain === 'personal' ? 'personal' : 'work')
const titleOf = (m: Matter) => m.title || `事项 #${m.id}`

function WaitBadges({ m }: { m: Matter }) {
  const meta = formatMatterFollowupMeta(m)
  if (meta.waitMe === 0 && meta.waitThem === 0) {
    return (
      <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] text-[10.5px] bg-[var(--bg-subtle)] text-[var(--ink-secondary)]">
        {matterStatusMeta(m.status).label}
      </span>
    )
  }
  return (
    <span className="inline-flex items-center gap-1">
      {meta.waitMe > 0 ? (
        <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] text-[10.5px] font-medium bg-[var(--status-warn)]/14 text-[var(--status-warn)] ut-num">
          等你 {meta.waitMe}
        </span>
      ) : null}
      {meta.waitThem > 0 ? (
        <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] text-[10.5px] font-medium bg-[var(--accent-soft)] text-[var(--accent)] ut-num">
          等对方 {meta.waitThem}
        </span>
      ) : null}
    </span>
  )
}

/** a one-line text box that commits on Enter (IME-safe) and cancels on Escape */
function InlineCreate({ placeholder, busy, onSubmit, onCancel, testId }: {
  placeholder: string
  busy: boolean
  onSubmit: (title: string) => void
  onCancel: () => void
  testId: string
}) {
  const [draft, setDraft] = useState('')
  const submit = () => { const t = draft.trim(); if (t) onSubmit(t) }
  return (
    <div className="flex items-center gap-1.5">
      <input
        type="text"
        autoFocus
        data-testid={testId}
        value={draft}
        maxLength={60}
        disabled={busy}
        placeholder={placeholder}
        onChange={(e) => setDraft(e.target.value)}
        onKeyDown={(e) => {
          if (isComposingKey(e.nativeEvent)) return
          if (e.key === 'Enter') { e.preventDefault(); submit() }
          else if (e.key === 'Escape') { e.preventDefault(); onCancel() }
        }}
        className="flex-1 min-w-0 px-2 py-1 rounded-[var(--r-micro)] border border-[var(--accent)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] focus:outline-none"
      />
      <button type="button" disabled={busy || !draft.trim()} onClick={submit} className="ut-btn-primary px-2 py-1 text-[11px] disabled:opacity-50">
        {busy ? '…' : '建'}
      </button>
      <button type="button" onClick={onCancel} className="ut-btn-ghost px-2 py-1 text-[11px]">取消</button>
    </div>
  )
}

export function MainlineProjects({
  matters,
  threads,
  activeMatterId,
  selection,
  onOpenMatter,
  onSelect,
  onNewMatterThread,
  onReloadAll,
  onOpenLaunchDrawer,
}: {
  matters: Matter[]
  threads: Thread[]
  activeMatterId: string | null
  selection: InspectorSelection
  onOpenMatter?: (id: string | null) => void
  onSelect: (sel: InspectorSelection) => void
  onNewMatterThread?: (matterId: number, domain: 'work' | 'personal') => void
  onReloadAll: () => void
  onOpenLaunchDrawer?: () => void
}) {
  const { projects, loose } = useMemo(() => groupMattersByMainline(matters, threads), [matters, threads])
  const [expanded, setExpanded] = useState<Record<string, boolean>>({})
  const [creatingIn, setCreatingIn] = useState<string | null>(null)   // mainline id, or 'new' for a new mainline
  const [localLaunchOpen, setLocalLaunchOpen] = useState(false)
  const [busy, setBusy] = useState<string | null>(null)
  const [err, setErr] = useState<string | null>(null)

  const open = (m: Matter) => (onOpenMatter ? onOpenMatter(m.id) : onSelect({ kind: 'matter', id: m.id }))
  const isSelected = (m: Matter) => activeMatterId === m.id || (selection?.kind === 'matter' && selection.id === m.id)

  const runOp = async (key: string, fn: () => Promise<{ ok: boolean; error?: string }>, after?: () => void) => {
    if (busy) return
    setBusy(key)
    setErr(null)
    const r = await fn()
    setBusy(null)
    if (!r.ok) {
      setErr(r.error || '操作失败，请稍后再试')
      return
    }
    after?.()
    onReloadAll()
  }

  const createMatter = (parent: Matter | null, title: string) =>
    void runOp(`create:${parent?.id ?? 'new'}`, () => w5.createMatter(parent ? { title, parent_id: Number(parent.id) } : { title }), () => {
      setCreatingIn(null)
      if (parent) setExpanded((p) => ({ ...p, [parent.id]: true }))
    })
  const attach = (m: Matter, target: number) =>
    void runOp(`move:${m.id}`, () => w5.regroup(m.id, { op: 'attach', target, why: '工作台移入主线' }), () =>
      setExpanded((p) => ({ ...p, [String(target)]: true })))
  const detach = (m: Matter) => void runOp(`move:${m.id}`, () => w5.regroup(m.id, { op: 'detach', why: '工作台移出主线' }))

  // where a loose matter may go: any other open top-level matter of the same domain (attaching to a lone one starts a Project)
  const attachTargets = (m: Matter) =>
    [...projects.map((p) => p.main), ...loose.filter((x) => x.parent_id == null)]
      .filter((x) => x.id !== m.id && domainOf(x) === domainOf(m) && !['done', 'dropped', 'merged', 'reviewed'].includes(x.status))

  const newThreadBtn = (m: Matter, testId: string) =>
    onNewMatterThread ? (
      <button
        type="button"
        data-testid={testId}
        title={`发起绑定「${titleOf(m)}」的新对话`}
        onClick={(e) => { e.stopPropagation(); onNewMatterThread(Number(m.id), domainOf(m)) }}
        className="px-1.5 py-0.5 rounded-[var(--r-micro)] text-[11px] text-[var(--ink-tertiary)] hover:text-[var(--accent)] hover:bg-[var(--bg-subtle)] inline-flex items-center gap-1"
      >
        <Icon name="chat" size={11} />
        <span>对话</span>
      </button>
    ) : null

  return (
    <div className="flex flex-col gap-4" data-testid="mainline-projects">
      <div className="flex items-center justify-between gap-2">
        <div className="text-xs font-medium text-[var(--ink-secondary)]">
          主线 <span className="text-[11px] text-[var(--ink-tertiary)] ut-num">· {projects.length}</span>
        </div>
        <div className="flex items-center gap-1">
          <button
            type="button"
            data-testid="mainline-launch-new"
            onClick={() => (onOpenLaunchDrawer ? onOpenLaunchDrawer() : setLocalLaunchOpen(true))}
            className="ut-btn-ghost px-2 py-0.5 text-[11px] text-[var(--accent)] hover:bg-[var(--accent-soft)] inline-flex items-center gap-1"
          >
            <Icon name="sparkle" size={11} />
            <span>起局新建</span>
          </button>
          {creatingIn === 'new' ? null : (
            <button
              type="button"
              data-testid="mainline-new"
              onClick={() => setCreatingIn('new')}
              className="ut-btn-ghost px-2 py-0.5 text-[11px] inline-flex items-center gap-1"
            >
              <Icon name="plus" size={11} />
              <span>新建主线</span>
            </button>
          )}
        </div>
      </div>
      {creatingIn === 'new' ? (
        <InlineCreate
          testId="mainline-new-input"
          placeholder="主线名称，例如「秋季发布会」"
          busy={busy === 'create:new'}
          onSubmit={(t) => createMatter(null, t)}
          onCancel={() => setCreatingIn(null)}
        />
      ) : null}

      {err ? (
        <div className="px-3 py-2 rounded-[var(--r-inset)] border border-[var(--status-danger)]/30 bg-[var(--status-danger)]/8 text-xs text-[var(--status-danger)] flex items-center justify-between gap-2">
          <span>{err}</span>
          <button type="button" aria-label="关闭" onClick={() => setErr(null)} className="opacity-70 hover:opacity-100 shrink-0">
            <Icon name="close" size={11} />
          </button>
        </div>
      ) : null}

      {projects.length === 0 ? (
        <div className="text-[11.5px] text-[var(--ink-tertiary)]">
          还没有带子事的主线。把零散事项「移入」另一件事，或在某件事下「+ 子事」，它就成了一条主线。
        </div>
      ) : null}

      {projects.map(({ main, children, threadCount, latest }) => {
        const isOpen = Boolean(expanded[main.id])
        return (
          <section
            key={main.id}
            data-testid={`mainline-project-${main.id}`}
            className={`ut-card p-0 overflow-hidden ${isSelected(main) ? 'border-[var(--accent)] ring-1 ring-[var(--accent)]/30' : ''}`}
          >
            <div className="flex items-center gap-2 px-3.5 py-3">
              <button
                type="button"
                data-testid={`mainline-toggle-${main.id}`}
                aria-expanded={isOpen}
                aria-label={isOpen ? `折叠 ${titleOf(main)}` : `展开 ${titleOf(main)}`}
                onClick={() => setExpanded((p) => ({ ...p, [main.id]: !p[main.id] }))}
                className="p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] shrink-0"
              >
                <Icon name={isOpen ? 'chevronDown' : 'chevron'} size={12} />
              </button>
              <button type="button" onClick={() => open(main)} className="flex-1 min-w-0 text-left group">
                <div className="flex items-center gap-2 min-w-0">
                  <span className="text-[14px] font-semibold text-[var(--ink-primary)] group-hover:text-[var(--accent)] truncate">
                    {titleOf(main)}
                  </span>
                  <WaitBadges m={main} />
                </div>
                <div className="mt-0.5 text-[11px] text-[var(--ink-tertiary)] ut-num truncate">
                  {matterDomainLabel(main.domain)} · {children.length} 件子事 · {threadCount} 个对话 · 最近 {fmtTime(latest)}
                </div>
              </button>
              <div className="flex items-center gap-0.5 shrink-0">
                <button
                  type="button"
                  data-testid={`mainline-add-child-${main.id}`}
                  title={`在「${titleOf(main)}」下新建子事`}
                  onClick={() => { setCreatingIn(main.id); setExpanded((p) => ({ ...p, [main.id]: true })) }}
                  className="px-1.5 py-0.5 rounded-[var(--r-micro)] text-[11px] text-[var(--ink-tertiary)] hover:text-[var(--accent)] hover:bg-[var(--bg-subtle)] inline-flex items-center gap-1"
                >
                  <Icon name="plus" size={11} />
                  <span>子事</span>
                </button>
                {newThreadBtn(main, `mainline-new-thread-${main.id}`)}
              </div>
            </div>
            {isOpen ? (
              <div className="border-t border-[var(--border-subtle)] px-3.5 py-2 flex flex-col gap-1 bg-[var(--bg-subtle)]/40">
                {creatingIn === main.id ? (
                  <InlineCreate
                    testId={`mainline-add-child-input-${main.id}`}
                    placeholder="子事名称"
                    busy={busy === `create:${main.id}`}
                    onSubmit={(t) => createMatter(main, t)}
                    onCancel={() => setCreatingIn(null)}
                  />
                ) : null}
                {children.map((c) => (
                  <div
                    key={c.id}
                    data-testid={`mainline-child-${c.id}`}
                    className={`group flex items-center gap-2 px-2 py-1.5 rounded-[var(--r-inset)] hover:bg-[var(--bg-surface)] ${
                      isSelected(c) ? 'bg-[var(--bg-surface)] ring-1 ring-[var(--accent)]/30' : ''
                    }`}
                  >
                    <span className="text-[var(--ink-tertiary)] text-xs shrink-0">└</span>
                    <button type="button" onClick={() => open(c)} className="flex-1 min-w-0 text-left text-[12.5px] text-[var(--ink-primary)] hover:text-[var(--accent)] truncate">
                      {titleOf(c)}
                    </button>
                    <WaitBadges m={c} />
                    {c.auto_created ? <span className="text-[10px] text-[var(--ink-tertiary)] shrink-0">自动理出</span> : null}
                    <span className="text-[10.5px] text-[var(--ink-tertiary)] ut-num shrink-0">{fmtTime(c.last_activity_at ?? c.opened_at)}</span>
                    <div className="flex items-center gap-0.5 shrink-0 opacity-0 group-hover:opacity-100 focus-within:opacity-100 transition-opacity">
                      {newThreadBtn(c, `mainline-child-new-thread-${c.id}`)}
                      <button
                        type="button"
                        data-testid={`mainline-detach-${c.id}`}
                        disabled={busy === `move:${c.id}`}
                        title="移出主线，成为零散事项"
                        onClick={() => detach(c)}
                        className="px-1.5 py-0.5 rounded-[var(--r-micro)] text-[11px] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] disabled:opacity-50"
                      >
                        移出
                      </button>
                    </div>
                  </div>
                ))}
              </div>
            ) : null}
          </section>
        )
      })}

      {loose.length > 0 ? (
        <section data-testid="mainline-loose" className="flex flex-col gap-1.5">
          <div className="text-xs font-medium text-[var(--ink-secondary)]">
            未归类 / 零散事项 <span className="text-[11px] text-[var(--ink-tertiary)] ut-num">· {loose.length}</span>
          </div>
          {loose.map((m) => {
            const targets = attachTargets(m)
            return (
              <div key={m.id} className="flex flex-col gap-1">
              <div
                data-testid={`mainline-loose-${m.id}`}
                className={`ut-card px-3 py-2 flex items-center gap-2 ${isSelected(m) ? 'border-[var(--accent)] ring-1 ring-[var(--accent)]/30' : ''}`}
              >
                <button type="button" onClick={() => open(m)} className="flex-1 min-w-0 text-left text-[12.5px] font-medium text-[var(--ink-primary)] hover:text-[var(--accent)] truncate">
                  {titleOf(m)}
                </button>
                <WaitBadges m={m} />
                <span className="text-[10.5px] text-[var(--ink-tertiary)] shrink-0">{matterDomainLabel(m.domain)}</span>
                {m.parent_id == null ? (
                  creatingIn === m.id ? null : (
                    <button
                      type="button"
                      data-testid={`mainline-loose-add-child-${m.id}`}
                      title="在它下面建子事，它就成了一条主线"
                      onClick={() => setCreatingIn(m.id)}
                      className="px-1.5 py-0.5 rounded-[var(--r-micro)] text-[11px] text-[var(--ink-tertiary)] hover:text-[var(--accent)] hover:bg-[var(--bg-subtle)] inline-flex items-center gap-1 shrink-0"
                    >
                      <Icon name="plus" size={11} />
                      <span>子事</span>
                    </button>
                  )
                ) : null}
                {newThreadBtn(m, `mainline-loose-new-thread-${m.id}`)}
                {targets.length > 0 ? (
                  <select
                    data-testid={`mainline-attach-${m.id}`}
                    aria-label={`把「${titleOf(m)}」移入主线`}
                    value=""
                    disabled={busy === `move:${m.id}`}
                    onChange={(e) => { const v = Number(e.target.value); if (v > 0) attach(m, v) }}
                    className="shrink-0 max-w-[10rem] px-1.5 py-0.5 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-[11px] text-[var(--ink-secondary)]"
                  >
                    <option value="">移入主线…</option>
                    {targets.map((t) => (
                      <option key={t.id} value={t.id}>{titleOf(t)}</option>
                    ))}
                  </select>
                ) : null}
              </div>
              {creatingIn === m.id ? (
                <InlineCreate
                  testId={`mainline-loose-add-child-input-${m.id}`}
                  placeholder={`「${titleOf(m)}」下的子事名称`}
                  busy={busy === `create:${m.id}`}
                  onSubmit={(t) => createMatter(m, t)}
                  onCancel={() => setCreatingIn(null)}
                />
              ) : null}
              </div>
            )
          })}
        </section>
      ) : null}

      {!onOpenLaunchDrawer ? (
        <MatterLaunchDrawer
          open={localLaunchOpen}
          onClose={() => setLocalLaunchOpen(false)}
          onCreated={() => onReloadAll()}
          onOpenMatter={(id) => {
            if (onOpenMatter) onOpenMatter(id)
            else onSelect({ kind: 'matter', id })
          }}
        />
      ) : null}
    </div>
  )
}
