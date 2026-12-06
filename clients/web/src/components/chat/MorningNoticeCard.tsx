// US-03: 克制可折叠的晨间「今日留意」条（接入 /api/v1/morning）
// - 无事实时返回 null，在「对话」页零占位；有事实时默认折叠为轻单行，点击一键展开/收起
// - 遵守 PR #111 动效规范（.ut-reveal / .ut-chevron，只动 transform/opacity，支持 prefers-reduced-motion）
// - 所有外部/agent 字段仅以 React 纯文本渲染，严禁原始 HTML 或远程资源
import { useId, useMemo, useState } from 'react'
import type { MorningRes } from '../../../../../protocol/api/ledgers.ts'
import { Icon } from '../../lib/icons.tsx'
import { openReflectCompare } from '../../lib/reflect-compare.ts'
import type { InspectorSelection } from '../../lib/workbench.ts'
import { buildMorningViewModel } from './morning.ts'

export type MorningNoticeCardProps = {
  data: MorningRes | null
  onSelect?: (sel: InspectorSelection) => void
  /** Optional handler to hydrate and open a reading directly in ReflectInspector. */
  onOpenReading?: (readingId: string) => void
}

export function MorningNoticeCard({ data, onSelect, onOpenReading }: MorningNoticeCardProps) {
  const [open, setOpen] = useState(false)
  const panelId = useId()
  const model = useMemo(() => buildMorningViewModel(data), [data])

  if (!model) return null

  const hasMainContent =
    model.timers.length > 0 ||
    model.dueRevisits.length > 0 ||
    model.outlook !== null ||
    model.reading !== null

  const openReading = (readingId: string) => {
    if (onOpenReading) onOpenReading(readingId)
    else onSelect?.({ kind: 'reading', id: readingId })
  }

  return (
    <div className="shrink-0 px-5 pt-2.5">
      <section
        data-testid="morning-notice-card"
        aria-label="今日留意"
        className="mx-auto w-full max-w-[780px] rounded-[var(--r-card)] border border-[var(--border-subtle)] bg-[var(--bg-surface)]/85 overflow-hidden transition-colors"
      >
        <button
          type="button"
          data-testid="morning-notice-toggle"
          aria-expanded={open}
          aria-controls={panelId}
          onClick={() => setOpen((v) => !v)}
          className="w-full px-3.5 py-2 flex items-center justify-between gap-3 text-left hover:bg-[var(--bg-surface-hover)] transition-colors"
        >
          <div className="flex items-center gap-2 min-w-0 flex-1">
            <Icon name="sun" size={13} className="text-[var(--accent)] shrink-0" />
            <span className="text-xs font-medium text-[var(--ink-primary)] shrink-0">今日留意</span>
            {model.date ? (
              <span className="font-mono text-xs text-[var(--ink-tertiary)] ut-num shrink-0">
                {model.date}
              </span>
            ) : null}
            <span aria-hidden="true" className="text-[var(--border-strong)] shrink-0">
              ·
            </span>
            <span
              data-testid="morning-notice-summary"
              className="text-xs text-[var(--ink-secondary)] truncate min-w-0"
            >
              {model.summaryText}
            </span>
          </div>
          <div className="flex items-center gap-1 text-xs text-[var(--ink-tertiary)] shrink-0">
            <span>{open ? '收起' : '展开'}</span>
            <Icon
              name="chevronDown"
              size={12}
              className={`ut-chevron transition-transform duration-150 ease-[var(--ease-ui)] ${
                open ? 'rotate-180' : ''
              }`}
            />
          </div>
        </button>

        {open ? (
          <div
            id={panelId}
            data-testid="morning-notice-body"
            className="ut-reveal px-3.5 py-3 border-t border-[var(--border-subtle)] bg-[var(--bg-surface)] max-h-[300px] overflow-y-auto flex flex-col gap-3"
          >
            {/* 当日提醒 */}
            {model.timers.length > 0 ? (
              <div data-testid="morning-timers" className="flex flex-col gap-1.5">
                <div className="flex items-center gap-1.5 text-xs font-medium text-[var(--ink-tertiary)]">
                  <Icon name="clock" size={11} />
                  <span>当日提醒（{model.timers.length}）</span>
                </div>
                <ul className="flex flex-col gap-1">
                  {model.timers.map((timer) => (
                    <li
                      key={timer.id}
                      className="flex items-baseline gap-2.5 px-2.5 py-1.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/55 text-xs"
                    >
                      <span className="font-mono text-xs text-[var(--accent)] ut-num shrink-0">
                        {timer.timeLabel}
                      </span>
                      <span className="text-[var(--ink-primary)] leading-relaxed break-words min-w-0">
                        {timer.note}
                      </span>
                    </li>
                  ))}
                </ul>
              </div>
            ) : null}

            {/* 到期回看的冻结旧判断 */}
            {model.dueRevisits.length > 0 ? (
              <div data-testid="morning-due-revisits" className="flex flex-col gap-1.5">
                <div className="flex items-center gap-1.5 text-xs font-medium text-[var(--ink-tertiary)]">
                  <Icon name="shield" size={11} className="text-[var(--accent)] shrink-0" />
                  <span>有 {model.dueRevisits.length} 条冻结的旧判断到了回看日</span>
                </div>
                <ul className="flex flex-col gap-1.5">
                  {model.dueRevisits.map((item) => (
                    <li
                      key={`${item.readingId}-${item.claimIdx}`}
                      data-testid={`morning-due-revisit-${item.readingId}-${item.claimIdx}`}
                      className="px-2.5 py-2 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/50 flex items-start justify-between gap-2.5 text-xs"
                    >
                      <div className="min-w-0 flex-1 flex flex-col gap-0.5">
                        <div className="flex items-center gap-1.5 flex-wrap text-[11px] text-[var(--ink-tertiary)]">
                          <span className="font-medium text-[var(--ink-secondary)]">
                            {item.lensLabel}
                            {item.methodLabel ? ` · ${item.methodLabel}` : ''}
                          </span>
                          <span className="font-mono ut-num">回看日 {item.revisitAt}</span>
                          {item.frozenHashShort ? (
                            <span className="font-mono ut-num">#{item.frozenHashShort}</span>
                          ) : null}
                        </div>
                        <p className="m-0 text-[var(--ink-primary)] leading-relaxed break-words">
                          {item.claim}
                        </p>
                        {item.lookFor ? (
                          <span className="text-[11px] text-[var(--ink-secondary)] break-words">
                            对照信号：{item.lookFor}
                          </span>
                        ) : null}
                      </div>
                      {(onSelect || onOpenReading) ? (
                        <button
                          type="button"
                          data-testid={`morning-revisit-open-${item.readingId}`}
                          onClick={() => openReading(item.readingId)}
                          className="ut-btn-sec px-2 py-1 text-xs shrink-0"
                        >
                          去回看
                        </button>
                      ) : null}
                    </li>
                  ))}
                </ul>
              </div>
            ) : null}

            {/* 核心观察 / 前瞻（严格最多 1 条） */}
            {model.outlook ? (
              <div data-testid="morning-outlook" className="flex flex-col gap-1.5">
                <div className="flex items-center justify-between gap-2 text-xs text-[var(--ink-tertiary)]">
                  <span className="font-medium">关联观察</span>
                  {onSelect ? (
                    <button
                      type="button"
                      onClick={() => onSelect({ kind: 'outlook', id: model.outlook!.id })}
                      className="text-xs text-[var(--accent)] hover:underline underline-offset-2"
                    >
                      查看详情
                    </button>
                  ) : null}
                </div>
                <div className="px-3 py-2 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/50 flex flex-col gap-1">
                  <p className="text-xs text-[var(--ink-primary)] leading-relaxed break-words whitespace-pre-wrap">
                    {model.outlook.text}
                  </p>
                  {model.outlook.lookFor ? (
                    <p className="text-xs text-[var(--ink-secondary)] leading-relaxed break-words">
                      留意信号：{model.outlook.lookFor}
                    </p>
                  ) : null}
                </div>
              </div>
            ) : null}

            {/* 今日视角（中性、不判死，一种参考视角） */}
            {model.reading ? (
              <div data-testid="morning-reading" className="flex flex-col gap-1">
                <div className="flex items-center justify-between gap-2 text-xs text-[var(--ink-tertiary)]">
                  <span className="font-medium">一种参考视角 · {model.reading.sourceName}</span>
                  {(onSelect || onOpenReading) ? (
                    <button
                      type="button"
                      onClick={() => openReading(model.reading!.id)}
                      className="text-xs text-[var(--accent)] hover:underline underline-offset-2"
                    >
                      打开原文
                    </button>
                  ) : null}
                </div>
                <p className="text-xs text-[var(--ink-secondary)] leading-relaxed break-words">
                  {model.reading.excerpt}
                </p>
                <span className="text-xs text-[var(--ink-tertiary)]">
                  仅作对照参考，以你的实际感受与判断为准
                </span>
              </div>
            ) : null}

            {/* 省心状态与夜间/待整理/新建议计数徽标（仅展示非零项） */}
            {model.easeLine || model.badges.length > 0 ? (
              <div
                data-testid="morning-meta"
                className={`${hasMainContent ? 'pt-2 border-t border-[var(--border-subtle)]/80 ' : ''}flex flex-col gap-2`}
              >
                {model.easeLine ? (
                  <div className="flex items-center gap-1.5 text-xs text-[var(--status-ok)]">
                    <span className="w-1.5 h-1.5 rounded-full bg-[var(--status-ok)] shrink-0" />
                    <span className="break-words">{model.easeLine}</span>
                  </div>
                ) : null}
                {model.badges.length > 0 ? (
                  <div className="flex flex-wrap items-center gap-1.5">
                    {model.badges.map((badge) => (
                      <span
                        key={badge.key}
                        className="inline-flex items-center gap-1 px-2 py-0.5 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/70 text-xs text-[var(--ink-secondary)]"
                      >
                        <span>{badge.label}</span>
                        <span className="font-mono ut-num font-medium text-[var(--ink-primary)]">
                          {badge.count}
                        </span>
                      </span>
                    ))}
                  </div>
                ) : null}
              </div>
            ) : null}

            {/* 跳转回看按日对照轻链接（US-26，零侵入 ChatView/App） */}
            <div className="pt-2 border-t border-[var(--border-subtle)]/80 flex items-center justify-between gap-2 text-xs">
              <span className="text-[var(--ink-tertiary)]">晚间可与当日真实轨迹并排互参</span>
              <button
                type="button"
                data-testid="morning-jump-compare"
                onClick={() => openReflectCompare(model.date)}
                className="text-[var(--accent)] hover:underline underline-offset-2 font-medium shrink-0"
              >
                去回看对照 →
              </button>
            </div>
          </div>
        ) : null}
      </section>
    </div>
  )
}
