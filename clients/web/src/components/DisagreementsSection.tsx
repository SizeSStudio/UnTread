// US-17: 安静集中呈现三类「对不上」分歧（§0.2 / §参2 取信 / §改1 / §进3.1）
// - 不推送打扰，空态克制不占位（三类全空时返回 null）
// - 不替人投票或裁决，明确标出双方出处与日期，留给人点开表态或标记回看
// - 所有 agent/外部字段仅以纯文本渲染，不渲染原始 HTML、不加载远程资源
import type { z } from 'zod'
import type { SelfItem } from '../../../../protocol/api/entities.ts'
import type { DisagreementsRes as DisagreementsResSchema } from '../../../../protocol/api/ledgers.ts'
import { describe } from '../../../shared/src/w5/describe.ts'
import { disagreementCount, disputeOf, sideLabel, type Side } from '../../../shared/src/w5/disagree.ts'
import { selfKind } from '../../../shared/src/w5/labels.ts'
import { Icon } from '../lib/icons.tsx'
import { fmtTime } from '../lib/runtime.tsx'
import type { InspectorEntitySelection, InspectorSelection } from '../lib/workbench.ts'

export type DisagreementsData = z.infer<typeof DisagreementsResSchema>

/** Map a structured ref string (e.g. "matter:3", "reading:7") to an InspectorSelection when supported in web. */
export function refToInspectorSelection(ref: string): InspectorSelection {
  const m = ref.trim().match(/^(matter|task|event|approval|crosscheck|reading|outlook|review|self_item|proposal):(\S+)$/)
  if (!m) return null
  const kind = m[1] as InspectorEntitySelection['kind']
  const id = m[2]!
  return { kind, id }
}

function SideChip({
  tag,
  side,
  onSelect,
}: {
  tag: string
  side: Side | null
  onSelect: (sel: InspectorSelection) => void
}) {
  if (!side) {
    return (
      <div className="text-xs text-[var(--ink-tertiary)]">
        <span className="font-medium text-[var(--ink-secondary)]">{tag}：</span>
        （未注明出处）
      </div>
    )
  }
  const target = refToInspectorSelection(side.ref)
  const label = sideLabel(side)
  return (
    <div className="text-xs text-[var(--ink-primary)] flex items-baseline gap-1 flex-wrap">
      <span className="font-medium text-[var(--ink-secondary)] shrink-0">{tag}：</span>
      {target ? (
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation()
            onSelect(target)
          }}
          className="font-mono text-xs text-[var(--accent)] hover:underline break-all text-left"
        >
          {label}
        </button>
      ) : (
        <span className="font-mono text-xs text-[var(--ink-primary)] break-all">{label}</span>
      )}
    </div>
  )
}

export function DisagreementsSection({
  data,
  selection,
  onSelect,
  endorsedById,
  onReload,
}: {
  data: DisagreementsData | null
  selection: InspectorSelection
  onSelect: (sel: InspectorSelection) => void
  endorsedById: Map<string, SelfItem>
  onReload: () => void
}) {
  const total = disagreementCount(data)
  if (!data || total === 0) return null

  return (
    <section
      data-testid="reflect-disagreements-section"
      className="flex flex-col gap-3 rounded-[var(--r-card)] border border-[var(--status-warn)]/30 bg-[var(--status-pending-bg)]/35 p-4"
    >
      <div className="flex items-start justify-between gap-2 flex-wrap">
        <div>
          <div className="flex items-center gap-2">
            <h2 className="text-[14px] font-semibold text-[var(--ink-primary)]">对不上</h2>
            <span
              data-testid="disagreements-total-badge"
              className="px-2 py-0.5 rounded-full bg-[var(--status-pending-bg)] border border-[var(--status-warn)]/30 text-xs font-medium text-[var(--status-warn)] ut-num"
            >
              {total} 处待看
            </span>
          </div>
          <p className="text-xs text-[var(--ink-tertiary)] mt-0.5">
            不推送打扰、不替你裁决；两边出处与日期摆在这里，点开表态或回看后消解
          </p>
        </div>
        <button
          type="button"
          onClick={onReload}
          className="px-2.5 py-1 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-secondary)] hover:text-[var(--ink-primary)] inline-flex items-center gap-1"
        >
          <Icon name="refresh" size={11} />
          <span>刷新</span>
        </button>
      </div>

      {/* 1. self_items 矛盾：它看到的和我认的不一样 */}
      {data.self_items.length > 0 ? (
        <div data-testid="disagreements-self-items" className="flex flex-col gap-2">
          <div className="text-xs font-semibold text-[var(--ink-secondary)]">
            它看到的和我认的不一样（{data.self_items.length}）
          </div>
          <div className="flex flex-col gap-2">
            {data.self_items.map((item) => {
              const selected = selection?.kind === 'self_item' && selection.id === item.id
              const ts = item.updated_at ?? item.last_seen ?? item.first_seen
              return (
                <button
                  key={`si-${item.id}`}
                  type="button"
                  data-testid={`disagreement-self-item-${item.id}`}
                  onClick={() => onSelect({ kind: 'self_item', id: item.id })}
                  className={`ut-card ut-card-hover p-3.5 text-left flex flex-col gap-2 ${
                    selected ? 'border-[var(--accent)] ring-1 ring-[var(--accent)]/30' : ''
                  }`}
                >
                  <div className="flex items-center justify-between gap-2 text-xs">
                    <div className="flex items-center gap-1.5 flex-wrap">
                      <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] text-[var(--ink-secondary)] font-medium">
                        {selfKind(item.kind)}
                      </span>
                      <span className="text-[var(--ink-tertiary)]">
                        {item.owner_said ? '我说的' : '它看到的'}
                      </span>
                    </div>
                    {ts ? <span className="text-[var(--ink-tertiary)] ut-num">{fmtTime(ts)}</span> : null}
                  </div>
                  <div className="text-[13px] font-medium text-[var(--ink-primary)] leading-relaxed break-words">
                    {item.text}
                  </div>
                  {item.mismatch.length > 0 ? (
                    <div className="rounded-[var(--r-inset)] bg-[var(--bg-subtle)] px-2.5 py-2 flex flex-col gap-1 border-l-2 border-[var(--status-warn)]/50">
                      <div className="text-xs font-medium text-[var(--ink-tertiary)]">
                        与已认可的记录对不上：
                      </div>
                      {item.mismatch.map((mid) => {
                        const endorsed = endorsedById.get(String(mid))
                        const ets = endorsed?.updated_at ?? endorsed?.last_seen ?? endorsed?.first_seen
                        return (
                          <div key={mid} className="text-xs text-[var(--ink-secondary)] leading-relaxed break-words">
                            · {endorsed ? endorsed.text : `已认可条目 #${mid}`}
                            {ets ? <span className="ml-1.5 text-xs text-[var(--ink-tertiary)] ut-num">（{fmtTime(ets)}）</span> : null}
                          </div>
                        )
                      })}
                    </div>
                  ) : null}
                  {item.evidence.length > 0 ? (
                    <div className="flex items-center gap-1.5 flex-wrap text-xs text-[var(--ink-tertiary)]">
                      <span>出处：</span>
                      {item.evidence.slice(0, 3).map((ev) => (
                        <span key={ev} className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] font-mono">
                          {ev}
                        </span>
                      ))}
                    </div>
                  ) : null}
                </button>
              )
            })}
          </div>
        </div>
      ) : null}

      {/* 2. held 提案：我说的和我做的不一样 */}
      {data.held.length > 0 ? (
        <div data-testid="disagreements-held-proposals" className="flex flex-col gap-2">
          <div className="text-xs font-semibold text-[var(--ink-secondary)]">
            挂着的提案：说的和做的不一样（{data.held.length}）
          </div>
          <div className="flex flex-col gap-2">
            {data.held.map((p) => {
              const selected = selection?.kind === 'proposal' && selection.id === p.id
              return (
                <button
                  key={`hp-${p.id}`}
                  type="button"
                  data-testid={`disagreement-proposal-${p.id}`}
                  onClick={() => onSelect({ kind: 'proposal', id: p.id })}
                  className={`ut-card ut-card-hover p-3.5 text-left flex flex-col gap-2 ${
                    selected ? 'border-[var(--accent)] ring-1 ring-[var(--accent)]/30' : ''
                  }`}
                >
                  <div className="flex items-center justify-between gap-2 text-xs">
                    <div className="flex items-center gap-1.5 flex-wrap">
                      <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--status-pending-bg)] text-[var(--status-warn)] font-medium">
                        {p.tier} 级 · 挂起
                      </span>
                      <span className="font-mono text-[var(--ink-tertiary)]">{p.target}</span>
                    </div>
                    {p.ts ? <span className="text-[var(--ink-tertiary)] ut-num">{fmtTime(p.ts)}</span> : null}
                  </div>
                  <div className="text-[13px] font-medium text-[var(--ink-primary)] leading-snug break-words">
                    {p.problem || p.change || p.target}
                  </div>
                  {p.held ? (
                    <div className="grid grid-cols-1 md:grid-cols-2 gap-2 text-xs">
                      <div className="rounded-[var(--r-inset)] bg-[var(--bg-subtle)] p-2.5 flex flex-col gap-1">
                        <div className="text-xs font-semibold text-[var(--ink-tertiary)]">
                          我说的（{p.held.said.length}）
                        </div>
                        {p.held.said.slice(0, 3).map((line, i) => (
                          <div key={i} className="text-[var(--ink-primary)] leading-relaxed break-words">
                            · {line}
                          </div>
                        ))}
                      </div>
                      <div className="rounded-[var(--r-inset)] bg-[var(--bg-subtle)] p-2.5 flex flex-col gap-1">
                        <div className="text-xs font-semibold text-[var(--ink-tertiary)]">
                          我做的（{p.held.used.length}）
                        </div>
                        {p.held.used.slice(0, 3).map((line, i) => (
                          <div key={i} className="text-[var(--ink-primary)] leading-relaxed break-words">
                            · {line}
                          </div>
                        ))}
                      </div>
                    </div>
                  ) : null}
                </button>
              )
            })}
          </div>
        </div>
      ) : null}

      {/* 3. 未回看互参 disputes：几方说法对不上 */}
      {data.disputes.length > 0 ? (
        <div data-testid="disagreements-crosscheck-disputes" className="flex flex-col gap-2">
          <div className="text-xs font-semibold text-[var(--ink-secondary)]">
            几方说法对不上（{data.disputes.length} 份互参待回看）
          </div>
          <div className="flex flex-col gap-2">
            {data.disputes.map((entry) => {
              const selected = selection?.kind === 'crosscheck' && selection.id === entry.crosscheck_id
              return (
                <div
                  key={`dp-${entry.crosscheck_id}`}
                  role="button"
                  tabIndex={0}
                  data-testid={`disagreement-crosscheck-${entry.crosscheck_id}`}
                  onClick={() => onSelect({ kind: 'crosscheck', id: entry.crosscheck_id })}
                  onKeyDown={(e) => {
                    // Keys from the nested side-ref buttons bubble here; let them activate their own target.
                    if (e.target !== e.currentTarget) return
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault()
                      onSelect({ kind: 'crosscheck', id: entry.crosscheck_id })
                    }
                  }}
                  className={`ut-card ut-card-hover p-3.5 text-left flex flex-col gap-2.5 cursor-pointer ${
                    selected ? 'border-[var(--accent)] ring-1 ring-[var(--accent)]/30' : ''
                  }`}
                >
                  <div className="flex items-center justify-between gap-2 text-xs">
                    <div className="flex items-center gap-1.5">
                      <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)] font-medium">
                        互参 #{entry.crosscheck_id}
                      </span>
                      <span className="text-[var(--status-warn)] font-medium">
                        {entry.disputes.length} 处取信分歧
                      </span>
                    </div>
                    <span className="text-[var(--ink-tertiary)] ut-num">{fmtTime(entry.ts)}</span>
                  </div>
                  <div className="text-[13.5px] font-medium text-[var(--ink-primary)] leading-snug break-words">
                    {entry.question || `互参对照 #${entry.crosscheck_id}`}
                  </div>
                  <div className="flex flex-col gap-2">
                    {entry.disputes.map((raw, idx) => {
                      const parsed = disputeOf(raw)
                      if (!parsed) {
                        return (
                          <div
                            key={idx}
                            className="rounded-[var(--r-inset)] bg-[var(--bg-subtle)] px-2.5 py-2 border-l-2 border-[var(--border-subtle)] text-xs text-[var(--ink-secondary)] flex flex-col gap-0.5"
                          >
                            {describe(raw, 4).map((line, k) => (
                              <div key={k} className="break-words">
                                {line}
                              </div>
                            ))}
                          </div>
                        )
                      }
                      return (
                        <div
                          key={idx}
                          className="rounded-[var(--r-inset)] bg-[var(--bg-subtle)] px-3 py-2 border-l-2 border-[var(--status-warn)]/50 flex flex-col gap-1"
                        >
                          <SideChip tag="一方" side={parsed.a} onSelect={onSelect} />
                          <SideChip tag="另一方" side={parsed.b} onSelect={onSelect} />
                          {parsed.note ? (
                            <div className="text-xs text-[var(--ink-secondary)] leading-relaxed break-words pt-0.5">
                              {parsed.note}
                            </div>
                          ) : null}
                        </div>
                      )
                    })}
                  </div>
                  <div className="text-xs text-[var(--accent)] font-medium">
                    点开右侧检查器写下回看感受 →
                  </div>
                </div>
              )
            })}
          </div>
        </div>
      ) : null}
    </section>
  )
}
