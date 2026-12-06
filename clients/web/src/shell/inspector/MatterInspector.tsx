import { useEffect, useMemo } from 'react'
import type { MatterRes } from '../../../../../protocol/api/ledgers.ts'
import { opKind } from '../../../../shared/src/w5/labels.ts'
import { store, w5 } from '../../conn/client.ts'
import { useEntity, useList } from '../../store/hooks.ts'
import { MatterTimeline } from '../../components/MatterTimeline.tsx'
import { Icon } from '../../lib/icons.tsx'
import { matterDomainLabel, matterStatusMeta } from '../../lib/matter-detail.ts'
import { fmtTime, RefusalBanner, useTarget } from '../../lib/runtime.tsx'
import { mergeStoreEvents, useHubGet, type InspectorSelection } from '../../lib/workbench.ts'
import { SectionLabel } from './SectionLabel.tsx'

export function MatterInspector({
  id,
  onSelect,
  onSelectThread,
}: {
  id: string
  onSelect: (sel: InspectorSelection) => void
  onSelectThread: (tid: string) => void
}) {
  const storeRec = useEntity(store, 'matter', id)
  const storeEvents = useList(store, 'event')
  const { data, loading, reload } = useHubGet<MatterRes>(`/api/v1/matters/${encodeURIComponent(id)}`)
  const matter = data?.matter ?? storeRec?.data
  const { busy, refusal } = useTarget(`matter:${id}`)

  useEffect(() => {
    if (data?.matter) store.current('matter', data.matter, data.seq)
    if (data?.events) {
      for (const ev of data.events) store.current('event', ev, data.seq)
    }
  }, [data])

  const mergedEvents = useMemo(
    () => mergeStoreEvents(data?.events, storeEvents),
    [data?.events, storeEvents],
  )

  if (!matter && loading) return <div className="p-4 text-xs text-[var(--ink-tertiary)]">加载事项中…</div>
  if (!matter) return <div className="p-4 text-xs text-[var(--ink-tertiary)]">未找到事项 #{id}</div>

  const changeStatus = async (status: string) => {
    const r = await w5.regroup(matter.id, { op: 'status', status })
    if (r.ok) reload()
  }

  return (
    <div className="flex flex-col gap-4">
      <div>
        <div className="flex items-center gap-2 mb-1">
          <span className="px-2 py-0.5 rounded-[var(--r-micro)] text-xs font-medium bg-[var(--accent-soft)] text-[var(--accent)]">
            {matterStatusMeta(matter.status).label}
          </span>
          {matter.domain ? (
            <span className="text-xs text-[var(--ink-tertiary)]">{matterDomainLabel(matter.domain)}</span>
          ) : null}
        </div>
        <h3 className="text-[15px] font-semibold text-[var(--ink-primary)] leading-snug">
          {matter.title || `事项 #${matter.id}`}
        </h3>
        {matter.close_condition ? (
          <p className="mt-1.5 text-xs text-[var(--ink-secondary)] leading-relaxed">完成标准：{matter.close_condition}</p>
        ) : null}
      </div>

      <div className="flex flex-wrap gap-1.5">
        {matter.status !== 'done' ? (
          <button type="button" disabled={Boolean(busy)} onClick={() => void changeStatus('done')} className="ut-btn-primary px-2.5 py-1 text-xs font-medium">
            标记办完
          </button>
        ) : null}
        {matter.status !== 'paused' && matter.status !== 'done' ? (
          <button type="button" disabled={Boolean(busy)} onClick={() => void changeStatus('paused')} className="ut-btn-ghost px-2.5 py-1 text-xs">
            先放一放
          </button>
        ) : null}
        {matter.status === 'paused' || matter.status === 'done' ? (
          <button type="button" disabled={Boolean(busy)} onClick={() => void changeStatus('active')} className="ut-btn-ghost px-2.5 py-1 text-xs">
            重新激活
          </button>
        ) : null}
      </div>
      <RefusalBanner op={refusal} />

      <div>
        <SectionLabel>全貌时间线</SectionLabel>
        <MatterTimeline matterId={String(matter.id)} onSelect={onSelect} onSelectThread={onSelectThread} />
      </div>

      {data?.thread_ids?.length ? (
        <div>
          <SectionLabel>关联对话</SectionLabel>
          <div className="flex flex-wrap gap-1.5">
            {data.thread_ids.map((tid) => (
              <button
                key={tid}
                type="button"
                onClick={() => onSelectThread(tid)}
                className="ut-btn-ghost px-2.5 py-1 text-xs inline-flex items-center gap-1"
              >
                <Icon name="chat" size={12} />
                <span>打开对话 {tid.slice(0, 6)}</span>
              </button>
            ))}
          </div>
        </div>
      ) : null}

      {mergedEvents.length ? (
        <div>
          <SectionLabel>相关事件 ({mergedEvents.length})</SectionLabel>
          <div className="flex flex-col gap-1.5">
            {mergedEvents.slice(0, 12).map((ev) => (
              <div key={ev.id} className="p-2.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs">
                <div className="flex items-center justify-between gap-2 mb-1">
                  <span className="font-medium text-[var(--ink-secondary)]">{ev.actor || ev.source}</span>
                  <span className="text-xs text-[var(--ink-tertiary)] ut-num">{fmtTime(ev.ts)}</span>
                </div>
                <div className="text-[var(--ink-primary)] leading-relaxed">{ev.summary}</div>
                {ev.state === 'open' ? (
                  <div className="mt-1.5 flex gap-1.5">
                    <button
                      type="button"
                      onClick={() => void w5.patchEvent(ev.id, { state: 'done' }).then(() => reload())}
                      className="text-xs text-[var(--accent)] hover:underline"
                    >
                      标已处理
                    </button>
                    <button
                      type="button"
                      onClick={() => void w5.patchEvent(ev.id, { state: 'seen' }).then(() => reload())}
                      className="text-xs text-[var(--ink-tertiary)] hover:underline"
                    >
                      标已看
                    </button>
                  </div>
                ) : null}
              </div>
            ))}
          </div>
        </div>
      ) : null}

      {data?.ops?.filter((o) => o.undoable).length ? (
        <div>
          <SectionLabel>最近整理（可撤销）</SectionLabel>
          <div className="flex flex-col gap-1.5">
            {data.ops
              .filter((o) => o.undoable)
              .slice(0, 5)
              .map((op) => (
                <div key={op.id} className="flex items-center justify-between gap-2 px-2.5 py-1.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)] text-xs">
                  <span className="truncate text-[var(--ink-secondary)]">{op.summary || opKind(op.kind)}</span>
                  <button
                    type="button"
                    onClick={() => void w5.undoMatterOp(op.id).then(() => reload())}
                    className="text-xs text-[var(--accent)] hover:underline shrink-0"
                  >
                    撤销
                  </button>
                </div>
              ))}
          </div>
        </div>
      ) : null}
    </div>
  )
}
