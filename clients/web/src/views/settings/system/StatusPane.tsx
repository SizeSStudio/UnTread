import { useEffect, useMemo, useState } from 'react'
import type { z } from 'zod'
import type {
  DiagnosticsBundleRes,
  DiagnosticsLogEntry,
  DiagnosticsLogLevel,
  DiagnosticsLogsRes,
  DiagnosticsOverviewRes,
  DiagnosticsProblem,
  DiagnosticsProblemsRes,
} from '../../../../../../protocol/api/diagnostics.ts'
import type { HealthRes, OverviewRes } from '../../../../../../protocol/api/itself.ts'
import type { StoragePruneRes, StorageRes } from '../../../../../../protocol/api/status.ts'
import { bridge, type AppBuildInfo } from '../../../../../shared/src/bridge.ts'
import { conn, useHubMeta, w5 } from '../../../conn/client.ts'
import { ActionTracePanel } from '../../../components/ActionTracePanel.tsx'
import {
  EmptyCard,
  SegmentedControl,
  SelectField,
  SettingsPageHeader,
  SettingsRow,
  SettingsSection,
  StatusPill,
  toast,
} from '../../../components/ui.tsx'
import { Icon } from '../../../lib/icons.tsx'
import { fmtTime } from '../../../lib/runtime.tsx'
import { fmtStorageBytes, formatPruneSummary, storageTierMeta } from '../../../lib/storage.ts'
import { useHubGet, type InspectorSelection, type OpenSettingsHandler } from '../../../lib/workbench.ts'
import { UsageQuotaSection } from './UsageQuotaSection.tsx'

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
type LogLevelFilter = 'all' | DiagnosticsLogLevel

function formatUptimeMs(ms: number | undefined | null): string {
  if (!ms || !Number.isFinite(ms) || ms < 0) return '刚启动'
  const totalMin = Math.floor(ms / 60_000)
  if (totalMin < 1) return '<1 分钟'
  const days = Math.floor(totalMin / 1440)
  const hours = Math.floor((totalMin % 1440) / 60)
  const mins = totalMin % 60
  if (days > 0) return `${days} 天 ${hours} 小时`
  if (hours > 0) return `${hours} 小时 ${mins} 分`
  return `${mins} 分钟`
}

function countEventLoopStalls(overview: DiagnosticsOverviewRes | null, problems: readonly DiagnosticsProblem[]): number {
  let count = 0
  for (const p of problems) {
    if (p.category === 'pulse' || /event.?loop|stall|卡顿|阻塞/i.test(`${p.title} ${p.detail} ${p.source ?? ''}`)) {
      count += Math.max(1, p.count ?? 1)
    }
  }
  if (count === 0 && overview?.checks) {
    for (const ch of overview.checks) {
      if (!ch.ok && /pulse|event.?loop|stall/i.test(`${ch.name} ${ch.detail ?? ''}`)) {
        const m = /(\d+)/.exec(ch.detail ?? '')
        count += m ? Math.max(1, Number(m[1])) : 1
      }
    }
  }
  return count
}

function triggerJsonDownload(filename: string, content: string): void {
  if (typeof document === 'undefined' || typeof URL === 'undefined') return
  const safeName = filename.replace(/[^\w.-]+/g, '_') || 'untread-diagnostics.json'
  const blob = new Blob([content], { type: 'application/json;charset=utf-8' })
  const url = URL.createObjectURL(blob)
  const link = document.createElement('a')
  link.href = url
  link.download = safeName
  document.body.appendChild(link)
  link.click()
  link.remove()
  window.setTimeout(() => URL.revokeObjectURL(url), 1000)
}

function logLevelTone(level: string): 'danger' | 'warn' | 'accent' | 'neutral' {
  switch (level.toLowerCase()) {
    case 'error':
      return 'danger'
    case 'warn':
      return 'warn'
    case 'info':
      return 'accent'
    default:
      return 'neutral'
  }
}

// ── 3. Status, Usage/Quotas & Diagnostics Pane ───────────────────────────────────────────────────────────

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
  const [reloadTick, setReloadTick] = useState(0)

  const { data: ov, loading: ovLoading, reload: reloadOv } = useHubGet<OverviewData>('/api/v1/overview')
  const { data: health, reload: reloadHealth } = useHubGet<HealthData>('/api/v1/health', { weeks: '6' })
  const { data: storage, reload: reloadStorage } = useHubGet<StorageRes>('/api/v1/system/storage')

  // Diagnostics & Data self-service routes (degrade gracefully when Hub hasn't mounted v0.27 diagnostics yet)
  const {
    data: diagOverview,
    loading: diagOvLoading,
    error: diagOvErr,
    reload: reloadDiagOverview,
  } = useHubGet<DiagnosticsOverviewRes>('/api/v1/diagnostics/overview')
  const {
    data: diagProblemsRes,
    reload: reloadDiagProblems,
  } = useHubGet<DiagnosticsProblemsRes>(diagOverview ? '/api/v1/diagnostics/problems' : null)

  const [diagTab, setDiagTab] = useState<'problems' | 'logs'>('problems')
  const [logLevel, setLogLevel] = useState<LogLevelFilter>('all')
  const [logSource, setLogSource] = useState('')
  const [logQueryText, setLogQueryText] = useState('')
  const [logFingerprint, setLogFingerprint] = useState<string | null>(null)
  const [expandedLogIds, setExpandedLogIds] = useState<Record<string, boolean>>({})

  const logParams = useMemo(() => {
    const q: Record<string, string> = { limit: '100' }
    if (logLevel !== 'all') q.level = logLevel
    if (logSource.trim()) q.source = logSource.trim()
    if (logQueryText.trim()) q.q = logQueryText.trim()
    if (logFingerprint) q.fingerprint = logFingerprint
    return q
  }, [logLevel, logSource, logQueryText, logFingerprint])

  const {
    data: diagLogsRes,
    loading: diagLogsLoading,
    error: diagLogsErr,
    reload: reloadDiagLogs,
  } = useHubGet<DiagnosticsLogsRes>(
    diagOverview && diagTab === 'logs' ? '/api/v1/diagnostics/logs' : null,
    logParams,
  )

  const [bundleBusy, setBundleBusy] = useState(false)
  const [bundleFeedback, setBundleFeedback] = useState<{ ok: boolean; text: string } | null>(null)
  const [openDirBusy, setOpenDirBusy] = useState(false)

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

  const handleExportBundle = async () => {
    if (bundleBusy) return
    setBundleBusy(true)
    setBundleFeedback(null)
    try {
      const res = await conn.request('POST', '/api/v1/diagnostics/bundle', {
        body: { include_logs: true, include_traces: true, hours: 24 },
      })
      if (res.status < 200 || res.status >= 300) {
        const msg = (res.body as { error?: string } | null)?.error
        setBundleFeedback({
          ok: false,
          text:
            res.status === 404 || res.status === 405
              ? '当前主节点尚未开启诊断包导出接口（需升级至 v0.27+）。'
              : msg || `导出脱敏诊断包失败（HTTP ${res.status}）`,
        })
        return
      }
      const body = res.body as DiagnosticsBundleRes | null
      if (!body || !body.ok || body.redacted !== true) {
        setBundleFeedback({ ok: false, text: '主节点返回的诊断包格式异常或未声明脱敏标记，已中止下载。' })
        return
      }
      let content = typeof body.content === 'string' ? body.content : null
      if (content === null && body.blob_sha) {
        const blobRes = await conn.request('GET', `/api/v1/blobs/${body.blob_sha}`)
        if (blobRes.status >= 200 && blobRes.status < 300) {
          content = typeof blobRes.body === 'string' ? blobRes.body : JSON.stringify(blobRes.body ?? {}, null, 2)
        }
      }
      if (content === null) {
        content = JSON.stringify(body, null, 2)
      }
      triggerJsonDownload(body.filename || `untread-diagnostics-${Date.now()}.json`, content)
      const okMsg = `已导出脱敏诊断包：${body.filename}（${fmtStorageBytes(body.size)}，已剔除密钥与隐私内容）`
      setBundleFeedback({ ok: true, text: okMsg })
      toast.success(okMsg)
    } catch (e) {
      setBundleFeedback({ ok: false, text: e instanceof Error ? e.message : '导出脱敏诊断包失败' })
    } finally {
      setBundleBusy(false)
    }
  }

  const handleOpenDataDir = async () => {
    const opener = bridge?.app?.openDataDir
    if (!opener || openDirBusy) return
    setOpenDirBusy(true)
    try {
      const r = await opener('local-hub')
      if (r.ok) {
        toast.success(`已在访达中打开数据目录：${r.path}`)
      } else {
        toast.error(r.error || '无法打开本机数据目录')
      }
    } catch (e) {
      toast.error(e instanceof Error ? e.message : '无法打开本机数据目录')
    } finally {
      setOpenDirBusy(false)
    }
  }

  const problemsList: DiagnosticsProblem[] = useMemo(
    () => diagProblemsRes?.problems ?? diagOverview?.problems ?? [],
    [diagProblemsRes?.problems, diagOverview?.problems],
  )

  const stallCount = useMemo(
    () => countEventLoopStalls(diagOverview, problemsList),
    [diagOverview, problemsList],
  )

  const logEntries: DiagnosticsLogEntry[] = diagLogsRes?.entries ?? []
  const canOpenDataDir = Boolean(bridge?.app?.openDataDir)

  return (
    <div className="flex flex-col gap-6">
      <SettingsPageHeader
        title="运行状态与周体检"
        description="实时监控主节点健康探针、本机存储分层、用量趋势与 CLI 订阅额度、诊断日志与自我改进周体检指标。"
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
              onClick={() => {
                reloadOv()
                reloadHealth()
                reloadStorage()
                reloadDiagOverview()
                reloadDiagProblems()
                if (diagTab === 'logs') reloadDiagLogs()
                setReloadTick((n) => n + 1)
              }}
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

          {/* Usage Trends (7d/14d/30d), Model Cost Breakdown & CLI Subscription Quotas */}
          <UsageQuotaSection reloadSignal={reloadTick} />

          {/* Diagnostics & Data Self-Service Console */}
          <div data-testid="diagnostics-section">
            <SettingsSection
              title="诊断与自助运维（Diagnostics & Data）"
              description="实时查看主节点近 24 小时错误/警告、事件循环卡顿、异常退出告警与独立日志库状态，支持一键导出零密钥脱敏诊断包。"
              actions={
                <div className="flex items-center gap-2 flex-wrap">
                  {canOpenDataDir ? (
                    <button
                      type="button"
                      data-testid="diagnostics-open-datadir-btn"
                      disabled={openDirBusy}
                      onClick={() => void handleOpenDataDir()}
                      className="ut-btn-sec px-2.5 py-1.5 text-xs font-medium inline-flex items-center gap-1"
                    >
                      <Icon name="file" size={12} />
                      <span>{openDirBusy ? '正在打开…' : '打开本机数据目录'}</span>
                    </button>
                  ) : null}
                  {diagOverview ? (
                    <button
                      type="button"
                      data-testid="diagnostics-export-bundle-btn"
                      disabled={bundleBusy}
                      onClick={() => void handleExportBundle()}
                      className="ut-btn-primary px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1"
                    >
                      <Icon name="shield" size={12} />
                      <span>{bundleBusy ? '正在脱敏打包…' : '一键导出脱敏诊断包'}</span>
                    </button>
                  ) : null}
                </div>
              }
            >
              <div className="p-4 flex flex-col gap-4">
                {bundleFeedback ? (
                  <div
                    data-testid="diagnostics-bundle-feedback"
                    className={`px-3 py-2 rounded-[var(--r-inset)] text-xs leading-relaxed ${
                      bundleFeedback.ok
                        ? 'bg-[var(--status-online-bg)] text-[var(--status-ok)]'
                        : 'bg-[var(--status-danger-bg)] text-[var(--status-danger)]'
                    }`}
                  >
                    {bundleFeedback.text}
                  </div>
                ) : null}

                {diagOvLoading && !diagOverview ? (
                  <div className="text-xs text-[var(--ink-tertiary)]">正在读取诊断状态…</div>
                ) : !diagOverview ? (
                  <div
                    data-testid="diagnostics-unavailable"
                    className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/45 px-4 py-3 text-xs text-[var(--ink-secondary)] leading-relaxed flex flex-col gap-1"
                  >
                    <div className="font-medium text-[var(--ink-primary)]">主节点诊断接口暂不可用</div>
                    <div>
                      当前主节点尚未挂载诊断路由（需要 v0.27+ 主节点），升级主节点后这里会自动展示错误汇总、卡顿检测、日志筛选与脱敏诊断包导出。
                      {diagOvErr ? `（${diagOvErr}）` : ''}
                    </div>
                  </div>
                ) : (
                  <>
                    {diagOverview.unclean_shutdown ? (
                      <div
                        data-testid="diagnostics-unclean-banner"
                        className="px-3.5 py-2.5 rounded-[var(--r-inset)] border border-[var(--status-warn)]/35 bg-[var(--status-pending-bg)] text-xs text-[var(--status-warn)] flex items-start gap-2 leading-relaxed"
                      >
                        <Icon name="alert" size={14} className="shrink-0 mt-0.5" />
                        <span>
                          检测到主节点上次存在非正常退出（未记录正常关机标记）。建议检查下方「问题汇总」或导出脱敏诊断包留存现场。
                        </span>
                      </div>
                    ) : null}

                    {/* Diagnostics Overview Health Tiles */}
                    <div data-testid="diagnostics-overview-strip" className="grid grid-cols-2 lg:grid-cols-4 gap-3">
                      <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40 px-3 py-2.5">
                        <div className="text-xs text-[var(--ink-tertiary)]">24h 错误 / 警告</div>
                        <div className="text-base font-semibold font-mono ut-num mt-0.5 flex items-baseline gap-1.5">
                          <span className={diagOverview.log_errors_24h > 0 ? 'text-[var(--status-danger)]' : 'text-[var(--ink-primary)]'}>
                            {diagOverview.log_errors_24h} 错
                          </span>
                          <span className="text-xs text-[var(--ink-tertiary)]">/</span>
                          <span className={(diagOverview.log_warns_24h ?? 0) > 0 ? 'text-[var(--status-warn)]' : 'text-[var(--ink-secondary)]'}>
                            {diagOverview.log_warns_24h ?? 0} 警
                          </span>
                        </div>
                        <div className="text-xs text-[var(--ink-tertiary)] ut-num">
                          归类问题 {diagOverview.problem_count} 项
                        </div>
                      </div>

                      <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40 px-3 py-2.5">
                        <div className="text-xs text-[var(--ink-tertiary)]">事件循环卡顿</div>
                        <div
                          className={`text-base font-semibold font-mono ut-num mt-0.5 ${
                            stallCount > 0 ? 'text-[var(--status-warn)]' : 'text-[var(--status-ok)]'
                          }`}
                        >
                          {stallCount} 次
                        </div>
                        <div className="text-xs text-[var(--ink-tertiary)]">
                          {stallCount > 0 ? '脉冲探针检测到卡顿' : '事件循环响应平稳'}
                        </div>
                      </div>

                      <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40 px-3 py-2.5">
                        <div className="text-xs text-[var(--ink-tertiary)]">logs.sqlite 体积</div>
                        <div className="text-base font-semibold font-mono ut-num text-[var(--ink-primary)] mt-0.5">
                          {fmtStorageBytes(diagOverview.logs_bytes ?? 0)}
                        </div>
                        <div className="text-xs text-[var(--ink-tertiary)] font-mono ut-num">
                          ut.db {fmtStorageBytes(diagOverview.db_bytes)} · v{diagOverview.db_version}
                        </div>
                      </div>

                      <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40 px-3 py-2.5">
                        <div className="text-xs text-[var(--ink-tertiary)]">主节点运行时长</div>
                        <div className="text-base font-semibold ut-num text-[var(--ink-primary)] mt-0.5">
                          {formatUptimeMs(diagOverview.uptime_ms)}
                        </div>
                        <div className="text-xs text-[var(--ink-tertiary)] font-mono ut-num">
                          v{diagOverview.version} · 备份 {diagOverview.backups.length} 份
                        </div>
                      </div>
                    </div>

                    {diagOverview.checks && diagOverview.checks.length > 0 ? (
                      <div className="flex flex-wrap items-center gap-1.5">
                        {diagOverview.checks.map((ch) => (
                          <StatusPill key={ch.name} tone={ch.ok ? 'ok' : 'warn'} dot>
                            <span className="font-mono">{ch.name}</span>
                            {ch.detail ? <span className="ml-1 opacity-80">· {ch.detail}</span> : null}
                          </StatusPill>
                        ))}
                      </div>
                    ) : null}

                    {/* Problems / Recent Logs Tabs */}
                    <div className="flex flex-wrap items-center justify-between gap-2 pt-1 border-t border-[var(--border-subtle)]">
                      <div data-testid="diagnostics-tabs">
                        <SegmentedControl<'problems' | 'logs'>
                          size="xs"
                          value={diagTab}
                          onChange={setDiagTab}
                          options={[
                            { value: 'problems', label: '问题汇总', badge: problemsList.length },
                            { value: 'logs', label: '近期日志' },
                          ]}
                        />
                      </div>
                      <button
                        type="button"
                        onClick={() => {
                          reloadDiagOverview()
                          reloadDiagProblems()
                          if (diagTab === 'logs') reloadDiagLogs()
                        }}
                        className="ut-btn-ghost px-2 py-1 text-xs inline-flex items-center gap-1"
                      >
                        <Icon name="refresh" size={11} />
                        <span>刷新诊断</span>
                      </button>
                    </div>

                    {diagTab === 'problems' ? (
                      <div data-testid="diagnostics-problems-list" className="flex flex-col gap-2">
                        {problemsList.length === 0 ? (
                          <div className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/35 px-4 py-3 text-xs text-[var(--ink-secondary)] flex items-center gap-2">
                            <Icon name="check" size={14} className="text-[var(--status-ok)] shrink-0" />
                            <span>近 24 小时未发现归类异常问题，主节点运行平稳。</span>
                          </div>
                        ) : (
                          problemsList.map((p) => (
                            <div
                              key={p.id}
                              data-testid={`diagnostics-problem-${p.id}`}
                              className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3.5 py-3 flex flex-col gap-1.5"
                            >
                              <div className="flex items-start justify-between gap-2">
                                <div className="flex items-center gap-1.5 flex-wrap min-w-0">
                                  <StatusPill
                                    tone={p.severity === 'error' ? 'danger' : p.severity === 'warn' ? 'warn' : 'neutral'}
                                    dot
                                  >
                                    {p.severity === 'error' ? '错误' : p.severity === 'warn' ? '警告' : '提示'}
                                  </StatusPill>
                                  <span className="text-xs font-mono text-[var(--ink-tertiary)]">{p.category}</span>
                                  <span className="text-xs font-medium text-[var(--ink-primary)]">{p.title}</span>
                                  {p.count && p.count > 1 ? (
                                    <span className="px-1.5 py-0.5 rounded-full bg-[var(--bg-subtle)] text-xs font-mono ut-num text-[var(--ink-secondary)]">
                                      ×{p.count}
                                    </span>
                                  ) : null}
                                </div>
                                <div className="flex items-center gap-2 shrink-0">
                                  {p.last_ts ? (
                                    <span className="text-xs text-[var(--ink-tertiary)] ut-num">{fmtTime(p.last_ts)}</span>
                                  ) : null}
                                  {p.fingerprint ? (
                                    <button
                                      type="button"
                                      onClick={() => {
                                        setLogFingerprint(p.fingerprint ?? null)
                                        setDiagTab('logs')
                                      }}
                                      className="ut-btn-ghost px-2 py-0.5 text-xs"
                                    >
                                      查看日志
                                    </button>
                                  ) : null}
                                </div>
                              </div>
                              {p.detail ? (
                                <div className="text-xs text-[var(--ink-secondary)] leading-relaxed">{p.detail}</div>
                              ) : null}
                              {p.sample_message ? (
                                <div className="font-mono text-xs text-[var(--ink-tertiary)] bg-[var(--bg-subtle)]/60 rounded-[var(--r-micro)] px-2.5 py-1.5 break-all">
                                  {p.sample_message}
                                </div>
                              ) : null}
                              {p.action_hint ? (
                                <div className="text-xs text-[var(--accent)]">建议：{p.action_hint}</div>
                              ) : null}
                            </div>
                          ))
                        )}
                      </div>
                    ) : (
                      <div data-testid="diagnostics-logs-panel" className="flex flex-col gap-3">
                        <div className="flex flex-wrap items-center gap-2">
                          <div data-testid="diagnostics-logs-level">
                            <SelectField
                              value={logLevel}
                              onChange={(v) => setLogLevel(v as LogLevelFilter)}
                              ariaLabel="日志级别筛选"
                              className="w-[126px]"
                            >
                              <option value="all">全部级别</option>
                              <option value="error">仅 Error</option>
                              <option value="warn">Warn 及以上</option>
                              <option value="info">Info 及以上</option>
                              <option value="debug">Debug 全部</option>
                            </SelectField>
                          </div>
                          <input
                            type="text"
                            data-testid="diagnostics-logs-source"
                            value={logSource}
                            onChange={(e) => setLogSource(e.target.value)}
                            placeholder="按模块筛选（如 proxy / pulse）"
                            className="px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] w-[180px]"
                          />
                          <input
                            type="text"
                            data-testid="diagnostics-logs-search"
                            value={logQueryText}
                            onChange={(e) => setLogQueryText(e.target.value)}
                            placeholder="搜索日志关键词…"
                            className="flex-1 min-w-[160px] px-2.5 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)]"
                          />
                          {logFingerprint ? (
                            <button
                              type="button"
                              data-testid="diagnostics-clear-fingerprint"
                              onClick={() => setLogFingerprint(null)}
                              className="ut-btn-sec px-2 py-1 text-xs inline-flex items-center gap-1"
                            >
                              <span className="font-mono truncate max-w-[120px]">指纹：{logFingerprint.slice(0, 12)}</span>
                              <Icon name="close" size={11} />
                            </button>
                          ) : null}
                        </div>

                        {diagLogsErr ? (
                          <div className="px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)]">
                            读取日志失败：{diagLogsErr}
                          </div>
                        ) : diagLogsLoading && logEntries.length === 0 ? (
                          <div className="text-xs text-[var(--ink-tertiary)] py-2">正在加载近期日志…</div>
                        ) : logEntries.length === 0 ? (
                          <div className="text-xs text-[var(--ink-tertiary)] py-2">当前筛选条件下没有日志条目。</div>
                        ) : (
                          <div
                            data-testid="diagnostics-logs-list"
                            className="rounded-[var(--r-inset)] border border-[var(--border-subtle)] divide-y divide-[var(--border-subtle)] max-h-[360px] overflow-y-auto bg-[var(--bg-surface)]"
                          >
                            {logEntries.map((entry, idx) => {
                              const key = entry.id ?? `${entry.ts}-${idx}`
                              const hasExtra = Boolean(entry.detail || (entry.meta && Object.keys(entry.meta).length > 0))
                              const open = Boolean(expandedLogIds[key])
                              return (
                                <div key={key} className="px-3 py-2 text-xs flex flex-col gap-1.5">
                                  <div className="flex items-start gap-2">
                                    <span className="font-mono ut-num text-[var(--ink-tertiary)] shrink-0">
                                      {fmtTime(entry.ts)}
                                    </span>
                                    <StatusPill tone={logLevelTone(entry.level)}>
                                      <span className="font-mono uppercase">{entry.level}</span>
                                    </StatusPill>
                                    <span className="font-mono text-[var(--ink-secondary)] shrink-0">{entry.source}</span>
                                    <span className="text-[var(--ink-primary)] break-words min-w-0 flex-1">
                                      {entry.message}
                                    </span>
                                    {hasExtra ? (
                                      <button
                                        type="button"
                                        onClick={() =>
                                          setExpandedLogIds((prev) => ({ ...prev, [key]: !prev[key] }))
                                        }
                                        className="ut-btn-ghost px-1.5 py-0.5 text-xs shrink-0"
                                      >
                                        {open ? '收起' : '详情'}
                                      </button>
                                    ) : null}
                                  </div>
                                  {open && hasExtra ? (
                                    <pre className="m-0 p-2 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] text-[var(--ink-secondary)] font-mono text-xs overflow-x-auto whitespace-pre-wrap break-all">
                                      {entry.detail ?? JSON.stringify(entry.meta, null, 2)}
                                    </pre>
                                  ) : null}
                                </div>
                              )
                            })}
                          </div>
                        )}
                      </div>
                    )}
                  </>
                )}
              </div>
            </SettingsSection>
          </div>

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

