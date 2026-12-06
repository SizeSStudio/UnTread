import { useEffect, useMemo, useState } from 'react'
import type { z } from 'zod'
import type { HealthRes, OverviewRes, UsageRes } from '../../../../../../protocol/api/itself.ts'
import type { StoragePruneRes, StorageRes } from '../../../../../../protocol/api/status.ts'
import { bridge, type AppBuildInfo } from '../../../../../shared/src/bridge.ts'
import { useHubMeta, w5 } from '../../../conn/client.ts'
import { ActionTracePanel } from '../../../components/ActionTracePanel.tsx'
import { EmptyCard, SettingsPageHeader, SettingsRow, SettingsSection, StatusPill } from '../../../components/ui.tsx'
import { Icon } from '../../../lib/icons.tsx'
import { fmtTime } from '../../../lib/runtime.tsx'
import { fmtStorageBytes, formatPruneSummary, storageTierMeta } from '../../../lib/storage.ts'
import { useHubGet, type InspectorSelection, type OpenSettingsHandler } from '../../../lib/workbench.ts'

/** S0: this desktop build's commit (bridge `app.info`); null while loading or on a build without it. */
function useAppBuildInfo(): AppBuildInfo | null {
  const [info, setInfo] = useState<AppBuildInfo | null>(null)
  useEffect(() => {
    let live = true
    bridge?.app?.info().then((v) => { if (live) setInfo(v) }, () => {})
    return () => { live = false }
  }, [])
  return info
}

type OverviewData = z.infer<typeof OverviewRes>
type HealthData = z.infer<typeof HealthRes>

// ── 3. Status & Weekly Health Pane ───────────────────────────────────────────────────────────────────────

export function StatusPane({
  selection = null,
  onSelect,
  onOpenSettings,
}: {
  selection?: InspectorSelection
  onSelect?: (sel: InspectorSelection) => void
  onOpenSettings?: OpenSettingsHandler
} = {}) {
  const hubMeta = useHubMeta()
  const build = useAppBuildInfo()
  const { data: ov, loading: ovLoading, reload: reloadOv } = useHubGet<OverviewData>('/api/v1/overview')
  const { data: usage, reload: reloadUsage } = useHubGet<UsageRes>('/api/v1/usage', { days: '14' })
  const { data: health, reload: reloadHealth } = useHubGet<HealthData>('/api/v1/health', { weeks: '6' })
  const { data: storage, reload: reloadStorage } = useHubGet<StorageRes>('/api/v1/system/storage')
  const [pruneBusy, setPruneBusy] = useState(false)
  const [pruneResult, setPruneResult] = useState<StoragePruneRes | null>(null)
  const [pruneError, setPruneError] = useState<string | null>(null)

  const handlePruneStorage = async () => {
    if (pruneBusy) return
    setPruneBusy(true)
    setPruneError(null)
    try {
      const r = await w5.pruneStorage()
      if (r.ok) {
        const body = r.body as StoragePruneRes | undefined
        if (body && typeof body.freed_bytes === 'number') setPruneResult(body)
        reloadStorage()
      } else {
        setPruneError(r.error || '缓存清理失败，请稍后重试')
      }
    } catch (e) {
      setPruneError(String((e as Error)?.message ?? e))
    } finally {
      setPruneBusy(false)
    }
  }

  const topModels = useMemo(() => {
    if (!usage?.by_model) return []
    const entries = Object.entries(usage.by_model).sort((a, b) => b[1].cost - a[1].cost).slice(0, 8)
    const maxCost = Math.max(0.0001, ...entries.map(([, s]) => s.cost))
    return entries.map(([model, sum]) => ({ model, sum, pct: Math.max(4, Math.round((sum.cost / maxCost) * 100)) }))
  }, [usage])

  return (
    <div className="flex flex-col gap-6">
      <SettingsPageHeader
        title="运行状态与周体检"
        description="实时监控主节点健康探针、本机存储分层、近 14 天模型费用分布与自我改进周体检指标。"
        actions={
          <div className="flex items-center gap-2">
            {build ? (
              <span
                data-testid="status-client-sha"
                data-sha={build.short ?? ''}
                title={build.sha ? `客户端 v${build.version} · ${build.sha}${build.dirty ? '（构建时有未提交改动）' : ''}${build.builtAt ? ` · 构建于 ${build.builtAt}` : ''}` : '这个构建没有记录提交号'}
              >
                <StatusPill tone="neutral" dot>
                  <span className="font-mono">客户端 {build.short ?? '未知'}{build.dirty ? '+改动' : ''}</span>
                </StatusPill>
              </span>
            ) : null}
            {hubMeta ? (
              <span data-testid="status-hub-sha" data-sha={hubMeta.hub_sha} title={`主节点 ${hubMeta.hub_sha}`}>
                <StatusPill tone="neutral" dot>
                  <span className="font-mono">Hub {hubMeta.hub_sha.slice(0, 7)}</span>
                </StatusPill>
              </span>
            ) : null}
            <button
              type="button"
              onClick={() => { reloadOv(); reloadUsage(); reloadHealth(); reloadStorage() }}
              className="ut-btn-ghost px-2.5 py-1.5 text-xs inline-flex items-center gap-1"
            >
              <Icon name="refresh" size={12} />
              <span>刷新</span>
            </button>
          </div>
        }
      />

      {ovLoading && !ov ? (
        <div className="text-xs text-[var(--ink-tertiary)]">加载主节点状态…</div>
      ) : !ov ? (
        <EmptyCard icon="server" title="尚未连上主节点" description="完成配对并建立 Noise NK 通道后，这里会实时展示主节点健康与用量。" />
      ) : (
        <>
          <div className="grid grid-cols-2 lg:grid-cols-4 gap-3">
            <div className="ut-card p-3.5">
              <div className="text-xs text-[var(--ink-tertiary)]">今日花费</div>
              <div className="text-[20px] font-semibold ut-num mt-0.5">${ov.today.cost.toFixed(3)}</div>
              <div className="text-xs text-[var(--ink-tertiary)] ut-num mt-0.5">
                {ov.today.budget != null ? `预算 $${ov.today.budget.toFixed(2)}` : '未设上限'} · {ov.today.calls} 次
              </div>
            </div>
            <div className="ut-card p-3.5">
              <div className="text-xs text-[var(--ink-tertiary)]">实时运行</div>
              <div className="text-[20px] font-semibold ut-num mt-0.5">{ov.running.runs + ov.running.tasks}</div>
              <div className="text-xs text-[var(--ink-tertiary)] mt-0.5">
                对话 {ov.running.runs} · 节点任务 {ov.running.tasks}
              </div>
            </div>
            <div className="ut-card p-3.5">
              <div className="text-xs text-[var(--ink-tertiary)]">待审批 & 主动消息</div>
              <div className="text-[20px] font-semibold ut-num mt-0.5">{ov.today.approvals_pending}</div>
              <div className="text-xs text-[var(--ink-tertiary)] mt-0.5">
                主动 {ov.today.proactive}{ov.today.proactive_cap != null ? ` / ${ov.today.proactive_cap}` : ''}
              </div>
            </div>
            <div className="ut-card p-3.5">
              <div className="text-xs text-[var(--ink-tertiary)]">记忆库</div>
              <div className="text-[20px] font-semibold ut-num mt-0.5">{ov.memory.pages} 页</div>
              <div className="text-xs text-[var(--ink-tertiary)] truncate mt-0.5">
                {ov.memory.last_commit ? ov.memory.last_commit.subject : '暂无提交'}
              </div>
            </div>
          </div>

          <SettingsSection
            title="本机存储与缓存清理"
            description="一眼分清未来迁 VPS 必带的主权核心与留在 Mac 本机的可重建索引/缓存；清理只回收 Hub 侧白名单缓存，绝不碰主权数据、有效备份、活跃日志与 kb.sqlite。"
          >
            <div data-testid="storage-card" className="divide-y divide-[var(--border-subtle)]">
              {!storage ? (
                <div className="p-4 text-xs text-[var(--ink-tertiary)]">正在测量本机存储占用…</div>
              ) : (
                <>
                  <div className="px-4 py-3 flex flex-wrap items-center justify-between gap-3 bg-[var(--bg-subtle)]/40">
                    <div className="flex flex-wrap items-center gap-2">
                      <span
                        data-testid="storage-sovereign-summary"
                        className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-[var(--status-ok)]/10 text-[var(--status-ok)] ut-num"
                      >
                        主权核心（迁 VPS 必带）：{fmtStorageBytes(storage.sovereign_bytes)}
                      </span>
                      <span
                        data-testid="storage-reconstructible-summary"
                        className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-[var(--status-warn)]/12 text-[var(--status-warn)] ut-num"
                      >
                        本机可重建索引/缓存：{fmtStorageBytes(storage.reconstructible_bytes)}
                      </span>
                    </div>
                    <button
                      type="button"
                      data-testid="storage-prune-btn"
                      disabled={pruneBusy}
                      onClick={() => { void handlePruneStorage() }}
                      className="ut-btn-ghost px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1.5 disabled:opacity-50"
                    >
                      <span>
                        {pruneBusy
                          ? '清理中…'
                          : storage.reclaimable_bytes > 0
                            ? `清理可重建缓存（约 ${fmtStorageBytes(storage.reclaimable_bytes)}）`
                            : '清理可重建缓存'}
                      </span>
                    </button>
                  </div>

                  {pruneResult ? (
                    <div
                      data-testid="storage-prune-result"
                      className="px-4 py-2.5 text-xs bg-[var(--status-ok)]/8 text-[var(--status-ok)] leading-relaxed"
                    >
                      {formatPruneSummary(pruneResult)}
                    </div>
                  ) : null}

                  {pruneError ? (
                    <div className="px-4 py-2.5 text-xs bg-[var(--status-danger)]/8 text-[var(--status-danger)]">
                      {pruneError}
                    </div>
                  ) : null}

                  {storage.items.map((item) => {
                    const tierMeta = storageTierMeta(item.tier)
                    const desc = item.detail ? `${item.hint} ${item.detail}` : item.hint
                    return (
                      <div key={item.key} data-testid={`storage-row-${item.key}`}>
                        <SettingsRow
                          title={item.label}
                          badge={<StatusPill tone={tierMeta.tone}>{tierMeta.label}</StatusPill>}
                          description={desc}
                          control={
                            <div className="text-right font-mono ut-num">
                              <div className="text-[13px] font-medium text-[var(--ink-primary)]">
                                {fmtStorageBytes(item.bytes)}
                              </div>
                              {item.reclaimable_bytes > 0 ? (
                                <div className="text-xs text-[var(--status-warn)]">
                                  可清 {fmtStorageBytes(item.reclaimable_bytes)}
                                </div>
                              ) : null}
                            </div>
                          }
                        />
                      </div>
                    )
                  })}
                </>
              )}
            </div>
          </SettingsSection>

          <SettingsSection
            title="胶水层行为轨迹"
            description="分拣、推送、审批、镜头、任务与守卫全过程留痕；点击任意条目可在右侧检查器展开步骤时间线。"
          >
            <div className="p-4">
              <ActionTracePanel
                selection={selection}
                onSelect={(sel) => onSelect?.(sel)}
                onOpenSettings={onOpenSettings}
              />
            </div>
          </SettingsSection>

          <SettingsSection title="服务与通道健康探针">
            {ov.health.length === 0 ? (
              <div className="p-4 text-xs text-[var(--ink-tertiary)]">无健康检查条目</div>
            ) : (
              ov.health.map((h) => (
                <SettingsRow
                  key={h.name}
                  title={<span className="font-mono text-[13px]">{h.name}</span>}
                  badge={<StatusPill tone={h.ok ? 'ok' : 'danger'} dot>{h.ok ? '正常' : '异常'}</StatusPill>}
                  description={h.detail || undefined}
                  control={<span className="text-xs text-[var(--ink-tertiary)] ut-num">{fmtTime(h.at)}</span>}
                />
              ))
            )}
          </SettingsSection>

          {topModels.length > 0 ? (
            <SettingsSection title="近 14 天模型用量分布">
              {topModels.map(({ model, sum, pct }) => (
                <div key={model} className="px-4 py-3 flex flex-col gap-1.5">
                  <div className="flex items-center justify-between gap-3 text-xs">
                    <span className="font-mono font-medium text-[var(--ink-primary)] truncate">{model}</span>
                    <div className="flex items-center gap-3 ut-num text-[var(--ink-secondary)] shrink-0">
                      <span>{sum.calls} 次</span>
                      <span>{Math.round((sum.input_tokens + sum.output_tokens) / 1000)}k tok</span>
                      <span className="font-semibold text-[var(--ink-primary)]">${sum.cost.toFixed(3)}</span>
                    </div>
                  </div>
                  <div className="h-1.5 w-full rounded-full bg-[var(--bg-track)] overflow-hidden">
                    <div className="h-full rounded-full bg-[var(--accent)]" style={{ width: `${pct}%` }} />
                  </div>
                </div>
              ))}
            </SettingsSection>
          ) : null}

          {health && health.metrics.length > 0 && health.weeks.length > 0 ? (
            <SettingsSection title="周体检趋势" description="供自我改进机制对照的真实周度指标。">
              <div className="overflow-x-auto">
                <table className="w-full text-left text-xs border-collapse">
                  <thead className="bg-[var(--bg-subtle)]/70 border-b border-[var(--border-subtle)] text-[var(--ink-secondary)]">
                    <tr>
                      <th className="px-4 py-2 font-medium">指标</th>
                      {health.weeks.slice(-5).map((w) => (
                        <th key={w.week} className="px-3 py-2 font-mono font-medium text-right">{w.week}</th>
                      ))}
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-[var(--border-subtle)]">
                    {health.metrics.map((m) => (
                      <tr key={m.key}>
                        <td className="px-4 py-2 text-[var(--ink-primary)]">{m.label}</td>
                        {health.weeks.slice(-5).map((w) => (
                          <td key={w.week} className="px-3 py-2 text-right font-mono ut-num text-[var(--ink-secondary)]">
                            {w.values[m.key] ?? '—'}
                          </td>
                        ))}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </SettingsSection>
          ) : null}
        </>
      )}
    </div>
  )
}
