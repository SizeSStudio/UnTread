import { useState } from 'react'
import type { Event, Matter, Tidy } from '../../../../../protocol/api/entities.ts'
import type { FeishuConnectorStatusRes } from '../../../../../protocol/api/itself.ts'
import { reviewFeishuGroups, w5 } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { fmtTime } from '../../lib/runtime.tsx'
import type { InspectorSelection } from '../../lib/workbench.ts'

const LEVEL_META: Record<string, { label: string; cls: string }> = {
  fyi: { label: '知道就行', cls: 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)]' },
  watch: { label: '要盯', cls: 'bg-[var(--accent-soft)] text-[var(--accent)]' },
  reply: { label: '要你回', cls: 'bg-[var(--status-warn)]/14 text-[var(--status-warn)]' },
  decide: { label: '要你拍板', cls: 'bg-[var(--status-danger)]/12 text-[var(--status-danger)]' },
}

const STATE_ZH: Record<string, string> = {
  open: '待收口',
  seen: '已阅',
  done: '已办',
  dropped: '已忽略',
}

export function TidyEventsTab({
  feishuStatus,
  tidyItems,
  allEvents,
  openEvents,
  shownEvents,
  shownMatters,
  effectiveEventView,
  eventSourceFilter,
  feishuEventCount,
  tidyRunBusy,
  tidyRunBanner,
  tidyRunErr,
  selection,
  onChangeEventView,
  onChangeEventSourceFilter,
  onRunTidyNow,
  onDismissTidyBanner,
  onReloadTidy,
  onReloadEvents,
  onReloadMatters,
  onReloadFeishuStatus,
  onOpenMatter,
  onSelect,
}: {
  feishuStatus: FeishuConnectorStatusRes | null
  tidyItems: Tidy[]
  allEvents: Event[]
  openEvents: Event[]
  shownEvents: Event[]
  shownMatters: Matter[]
  effectiveEventView: 'open' | 'all'
  eventSourceFilter: 'all' | 'feishu' | 'mail' | 'other'
  feishuEventCount: number
  tidyRunBusy: boolean
  tidyRunBanner: string | null
  tidyRunErr: string | null
  selection?: InspectorSelection
  onChangeEventView: (v: 'open' | 'all') => void
  onChangeEventSourceFilter: (f: 'all' | 'feishu' | 'mail' | 'other') => void
  onRunTidyNow: () => void
  onDismissTidyBanner: () => void
  onReloadTidy: () => void
  onReloadEvents: () => void
  onReloadMatters: () => void
  onReloadFeishuStatus: () => void
  onOpenMatter?: (id: string | null) => void
  onSelect: (sel: InspectorSelection) => void
}) {
  const [feishuReviewBusy, setFeishuReviewBusy] = useState(false)
  const [feishuReviewMsg, setFeishuReviewMsg] = useState<string | null>(null)
  const [feishuReviewErr, setFeishuReviewErr] = useState<string | null>(null)
  const [linkingEventId, setLinkingEventId] = useState<string | null>(null)
  const [linkTargetMatterId, setLinkTargetMatterId] = useState<string>('')

  const showFeishuReviewBanner = Boolean(
    feishuStatus?.lark_user_ready && feishuStatus.groups && !feishuStatus.groups.reviewed,
  )

  const confirmFeishuObserver = async (defaultAct: 'always' | 'when_mentioned') => {
    if (feishuReviewBusy) return
    setFeishuReviewBusy(true)
    setFeishuReviewErr(null)
    setFeishuReviewMsg(null)
    const r = await reviewFeishuGroups(defaultAct)
    setFeishuReviewBusy(false)
    if (!r.ok) {
      setFeishuReviewErr(r.error)
      return
    }
    setFeishuReviewMsg(
      defaultAct === 'always'
        ? '已开启飞书群与私聊自动观察（按默认规则分拣新消息，不回填历史）'
        : '已开启飞书群与私聊自动观察（先只看 @我，不回填历史）',
    )
    onReloadFeishuStatus()
  }

  const linkEventTopicToMatter = async (topic: string, matterIdStr: string) => {
    const mid = Number(matterIdStr)
    if (!topic || !Number.isFinite(mid) || mid <= 0) return
    const r = await w5.linkTopic(topic, mid)
    if (r.ok) {
      setLinkingEventId(null)
      setLinkTargetMatterId('')
      onReloadMatters()
      onReloadEvents()
    }
  }

  return (
    <div className="flex flex-col gap-5">
      {/* Feishu Group & DM Observer Explicit Confirmation Card (DESIGN §触2.5) */}
      {showFeishuReviewBanner && feishuStatus?.groups ? (
        <div
          data-testid="feishu-groups-review-banner"
          className="ut-card border-[var(--status-warn)]/35 bg-[var(--status-pending-bg)] p-4 flex flex-col gap-3"
        >
          <div className="flex items-start justify-between gap-3 flex-wrap">
            <div className="min-w-0 flex flex-col gap-1">
              <div className="flex items-center gap-2 flex-wrap">
                <Icon name="plug" size={14} className="text-[var(--status-warn)] shrink-0" />
                <span className="text-[13.5px] font-semibold text-[var(--ink-primary)]">
                  飞书群与私聊观察待确认
                </span>
                <span className="px-2 py-0.5 rounded-full text-xs font-medium bg-[var(--status-warn)]/15 text-[var(--status-warn)]">
                  已识别本机 lark-cli · 待开启
                </span>
              </div>
              <p className="text-xs text-[var(--ink-secondary)] leading-relaxed">
                {feishuStatus.groups.total > 0
                  ? `已同步发现 ${feishuStatus.groups.total} 个飞书群：按默认规则全部入分拣 ${feishuStatus.groups.always} 个、外部/免打扰仅摘要 ${feishuStatus.groups.digest} 个、敏感词自动关闭 ${feishuStatus.groups.disabled} 个。`
                  : '正在同步你的飞书群列表，确认后立即开始监听新消息。'}
                <span className="ml-1 text-[var(--ink-tertiary)]">（仅从确认后开始监听新消息，不回填历史）</span>
              </p>
            </div>
          </div>
          <div className="flex items-center gap-2 flex-wrap">
            <button
              type="button"
              data-testid="feishu-review-always"
              disabled={feishuReviewBusy}
              onClick={() => void confirmFeishuObserver('always')}
              className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium"
            >
              {feishuReviewBusy ? '开启中…' : '按默认规则开始监听'}
            </button>
            <button
              type="button"
              data-testid="feishu-review-mention"
              disabled={feishuReviewBusy}
              onClick={() => void confirmFeishuObserver('when_mentioned')}
              className="ut-btn-sec px-3 py-1.5 text-xs"
            >
              先只看 @我
            </button>
          </div>
          {feishuReviewErr ? (
            <div className="text-xs text-[var(--status-danger)]">{feishuReviewErr}</div>
          ) : null}
        </div>
      ) : null}

      {feishuReviewMsg ? (
        <div className="px-3.5 py-2.5 rounded-[var(--r-inset)] bg-[var(--status-online-bg)] border border-[var(--status-ok)]/25 text-xs text-[var(--status-ok)] flex items-center justify-between gap-2">
          <span>{feishuReviewMsg}</span>
          <button type="button" aria-label="关闭提示" onClick={() => setFeishuReviewMsg(null)} className="opacity-70 hover:opacity-100">
            <Icon name="close" size={11} />
          </button>
        </div>
      ) : null}

      <div>
        <div className="flex items-center justify-between mb-2 gap-2">
          <span className="text-xs font-semibold text-[var(--ink-primary)]">每日整理（{tidyItems.length}）</span>
          <div className="flex items-center gap-2">
            <button
              type="button"
              data-testid="work-tidy-now-btn"
              disabled={tidyRunBusy}
              onClick={onRunTidyNow}
              className="ut-btn-sec px-2.5 py-1 text-xs inline-flex items-center gap-1 disabled:opacity-50"
            >
              <Icon name="sparkle" size={12} />
              <span>{tidyRunBusy ? '整理中…' : '立即整理'}</span>
            </button>
            <button type="button" onClick={onReloadTidy} className="text-xs text-[var(--accent)] hover:underline">刷新</button>
          </div>
        </div>
        {tidyRunBanner ? (
          <div
            data-testid="work-tidy-summary-banner"
            className="mb-2.5 px-3.5 py-2.5 rounded-[var(--r-inset)] bg-[var(--accent-soft)] border border-[var(--accent)]/25 text-xs text-[var(--ink-primary)] flex items-center justify-between gap-2"
          >
            <span>{tidyRunBanner}</span>
            <button type="button" aria-label="关闭整理提示" onClick={onDismissTidyBanner} className="opacity-70 hover:opacity-100 shrink-0">
              <Icon name="close" size={11} />
            </button>
          </div>
        ) : null}
        {tidyRunErr ? (
          <div className="mb-2.5 px-3 py-2 rounded-[var(--r-inset)] border border-[var(--status-danger)]/30 bg-[var(--status-danger)]/8 text-xs text-[var(--status-danger)]">
            {tidyRunErr}
          </div>
        ) : null}
        {tidyItems.length === 0 ? (
          <div className="ut-card p-5 text-xs text-[var(--ink-tertiary)]">今日整理队列已清空。</div>
        ) : (
          <div className="flex flex-col gap-2.5">
            {tidyItems.map((q) => (
              <div key={q.id} className="ut-card p-4 flex flex-col gap-2.5">
                <div className="text-[13.5px] font-medium text-[var(--ink-primary)] leading-snug">
                  {q.text || q.why || `整理项 #${q.id}`}
                </div>
                {q.why && q.text ? <div className="text-xs text-[var(--ink-secondary)]">{q.why}</div> : null}
                <div className="flex flex-wrap gap-1.5">
                  {q.options.map((opt) => (
                    <button
                      key={opt.a}
                      type="button"
                      onClick={() => void w5.answerTidy(q.id, opt.a).then(() => onReloadTidy())}
                      className="ut-btn-ghost px-3 py-1 text-xs"
                    >
                      {opt.label}
                    </button>
                  ))}
                </div>
              </div>
            ))}
          </div>
        )}
      </div>

      {/* Captured & Open Events Section */}
      <div data-testid="work-events-section">
        <div className="flex items-center justify-between gap-2 flex-wrap mb-2.5">
          <div className="flex items-center gap-1.5 flex-wrap">
            <span className="text-xs font-semibold text-[var(--ink-primary)] mr-1">收件与抓取事件</span>
            <button
              type="button"
              data-testid="events-filter-open"
              onClick={() => onChangeEventView('open')}
              className={`px-2.5 py-1 rounded-[var(--r-inset)] text-xs border transition-colors ${
                effectiveEventView === 'open'
                  ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                  : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
              }`}
            >
              待收口 ({openEvents.length})
            </button>
            <button
              type="button"
              data-testid="events-filter-all"
              onClick={() => onChangeEventView('all')}
              className={`px-2.5 py-1 rounded-[var(--r-inset)] text-xs border transition-colors ${
                effectiveEventView === 'all'
                  ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                  : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
              }`}
            >
              全部近期抓取 ({allEvents.length})
            </button>
            <span className="h-3.5 w-px bg-[var(--border-subtle)] mx-0.5" />
            {([
              { id: 'all', label: '全部来源' },
              { id: 'feishu', label: `飞书${feishuEventCount ? ` (${feishuEventCount})` : ''}` },
              { id: 'mail', label: '邮件' },
              { id: 'other', label: '其他' },
            ] as const).map((sf) => (
              <button
                key={sf.id}
                type="button"
                data-testid={`events-source-${sf.id}`}
                onClick={() => onChangeEventSourceFilter(sf.id)}
                className={`px-2 py-0.5 rounded-full text-xs border transition-colors ${
                  eventSourceFilter === sf.id
                    ? 'bg-[var(--bg-surface)] border-[var(--border-strong)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)]'
                    : 'border-transparent text-[var(--ink-tertiary)] hover:text-[var(--ink-secondary)]'
                }`}
              >
                {sf.label}
              </button>
            ))}
          </div>
          <button type="button" onClick={onReloadEvents} className="text-xs text-[var(--accent)] hover:underline">刷新</button>
        </div>

        {shownEvents.length === 0 ? (
          <div className="ut-card p-5 text-xs text-[var(--ink-tertiary)]">
            {effectiveEventView === 'open'
              ? allEvents.length > 0
                ? `暂无待收口事件；近期共抓取 ${allEvents.length} 条记录，可切到「全部近期抓取」查看。`
                : '暂无收件与抓取事件。'
              : '近期暂无外部来源抓取记录。'}
          </div>
        ) : (
          <div className="flex flex-col gap-2">
            {shownEvents.slice(0, 60).map((ev) => {
              const lvl = LEVEL_META[ev.level] ?? { label: ev.level, cls: 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)]' }
              const canPromoteWatch = ev.state === 'seen' || ev.level === 'fyi'
              const canLinkTopic = Boolean(ev.topic && !ev.matter_id && shownMatters.length > 0)
              const isLinking = linkingEventId === ev.id
              const isUrgent = ev.state === 'open' && (ev.level === 'decide' || ev.level === 'reply')
              const selected = selection?.kind === 'event' && selection.id === ev.id
              return (
                <div
                  key={ev.id}
                  role="button"
                  tabIndex={0}
                  data-testid={`work-event-${ev.id}`}
                  onClick={() => onSelect({ kind: 'event', id: ev.id })}
                  onKeyDown={(e) => {
                    if (e.target !== e.currentTarget) return
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault()
                      onSelect({ kind: 'event', id: ev.id })
                    }
                  }}
                  className={`ut-card ut-card-hover cursor-pointer p-3.5 flex flex-col gap-2 text-left transition-colors ${
                    isUrgent ? 'border-l-2 border-l-[var(--status-warn)]' : ''
                  } ${selected ? 'border-[var(--accent)] ring-1 ring-[var(--accent)]/30' : ''}`}
                >
                  <div className="flex items-start justify-between gap-3">
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5 flex-wrap text-xs text-[var(--ink-tertiary)]">
                        <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] font-mono text-xs text-[var(--ink-secondary)]">
                          {ev.source}
                        </span>
                        <span className={`px-1.5 py-0.5 rounded-[var(--r-micro)] text-xs font-medium ${lvl.cls}`}>
                          {lvl.label}
                        </span>
                        {ev.topic ? (
                          <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] border border-[var(--border-subtle)] text-xs text-[var(--ink-secondary)]">
                            #{ev.topic}
                          </span>
                        ) : null}
                        {effectiveEventView === 'all' ? (
                          <span className="text-xs text-[var(--ink-tertiary)]">
                            · {STATE_ZH[ev.state] ?? ev.state}
                          </span>
                        ) : null}
                        {ev.matter_id ? (
                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation()
                              if (onOpenMatter) onOpenMatter(String(ev.matter_id))
                              else onSelect({ kind: 'matter', id: String(ev.matter_id) })
                            }}
                            className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--accent-soft)] text-[var(--accent)] text-xs hover:underline"
                          >
                            所属事项 #{ev.matter_id}
                          </button>
                        ) : null}
                        {ev.actor ? <span className="text-[var(--ink-secondary)]">· {ev.actor}</span> : null}
                        {ev.place ? <span className="truncate max-w-[180px]">@ {ev.place}</span> : null}
                        <span className="ut-num ml-auto">{fmtTime(ev.ts)}</span>
                      </div>
                      <div className="text-[13px] text-[var(--ink-primary)] mt-1.5 leading-relaxed break-words">
                        {ev.summary}
                      </div>
                    </div>
                    <div className="flex items-center gap-1.5 shrink-0 flex-wrap justify-end">
                      {canPromoteWatch ? (
                        <button
                          type="button"
                          data-testid={`event-watch-${ev.id}`}
                          onClick={(e) => {
                            e.stopPropagation()
                            void w5.patchEvent(ev.id, { level: 'watch', state: 'open' }).then(() => onReloadEvents())
                          }}
                          className="ut-btn-sec px-2.5 py-1 text-xs"
                        >
                          标为要盯
                        </button>
                      ) : null}
                      {canLinkTopic ? (
                        <button
                          type="button"
                          onClick={(e) => {
                            e.stopPropagation()
                            setLinkingEventId(isLinking ? null : ev.id)
                            setLinkTargetMatterId(shownMatters[0]?.id ?? '')
                          }}
                          className="ut-btn-ghost px-2.5 py-1 text-xs text-[var(--accent)]"
                        >
                          转为在办的事
                        </button>
                      ) : null}
                      {ev.state === 'open' ? (
                        <>
                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation()
                              void w5.patchEvent(ev.id, { state: 'done' }).then(() => onReloadEvents())
                            }}
                            className="ut-btn-primary px-2.5 py-1 text-xs"
                          >
                            已办
                          </button>
                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation()
                              void w5.patchEvent(ev.id, { state: 'seen' }).then(() => onReloadEvents())
                            }}
                            className="ut-btn-ghost px-2 py-1 text-xs"
                          >
                            已看
                          </button>
                        </>
                      ) : null}
                    </div>
                  </div>

                  {isLinking && ev.topic ? (
                    <div
                      onClick={(e) => e.stopPropagation()}
                      className="pt-2 border-t border-[var(--border-subtle)] flex items-center gap-2 flex-wrap text-xs"
                    >
                      <span className="text-[var(--ink-secondary)]">
                        将话头 <span className="font-mono">#{ev.topic}</span> 归入事项：
                      </span>
                      <select
                        value={linkTargetMatterId}
                        onChange={(e) => setLinkTargetMatterId(e.target.value)}
                        className="px-2 py-1 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs"
                      >
                        {shownMatters.map((m) => (
                          <option key={m.id} value={m.id}>
                            {m.title || `事项 #${m.id}`}
                          </option>
                        ))}
                      </select>
                      <button
                        type="button"
                        disabled={!linkTargetMatterId}
                        onClick={() => void linkEventTopicToMatter(ev.topic!, linkTargetMatterId)}
                        className="ut-btn-primary px-2.5 py-1 text-xs"
                      >
                        确认归入
                      </button>
                      <button
                        type="button"
                        onClick={() => setLinkingEventId(null)}
                        className="ut-btn-ghost px-2 py-1 text-xs"
                      >
                        取消
                      </button>
                    </div>
                  ) : null}
                </div>
              )
            })}
          </div>
        )}
      </div>
    </div>
  )
}
