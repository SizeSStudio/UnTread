import { useCallback, useEffect, useMemo, useState } from 'react'
import type { z } from 'zod'
import type {
  DreamRes,
  JobsRes,
  MemoryCommitRes,
  MemoryKbStatusRes,
  MemoryLogRes,
  MemoryPageRes,
  MemoryPagesRes,
  MemorySearchRes,
} from '../../../../../protocol/api/itself.ts'
import { bridge, type LocalKbInfo } from '../../../../shared/src/bridge.ts'
import { conn, w5 } from '../../conn/client.ts'
import { isComposingKey } from '../../../../shared/src/render/ime.ts'
import { parseMarkdown } from '../../../../shared/src/render/md.ts'
import { splitDiff } from '../../../../shared/src/task/diff.ts'
import {
  EmptyCard,
  ModalSheet,
  SegmentedControl,
  SettingsPageHeader,
  SettingsRow,
  SettingsSection,
  StatusPill,
  toast,
} from '../../components/ui.tsx'
import { Icon } from '../../lib/icons.tsx'
import { fmtBytes, fmtTime, RefusalBanner, useTarget } from '../../lib/runtime.tsx'
import { useHubGet } from '../../lib/workbench.ts'
import { DiffView } from '../../render/DiffView.tsx'
import { Markdown } from '../../render/Markdown.tsx'

type JobsData = z.infer<typeof JobsRes>
type DreamData = z.infer<typeof DreamRes>
type MemoryPagesData = z.infer<typeof MemoryPagesRes>
type MemoryLogData = z.infer<typeof MemoryLogRes>
type MemorySearchData = z.infer<typeof MemorySearchRes>
type MemoryPageData = z.infer<typeof MemoryPageRes>
type MemoryCommitData = z.infer<typeof MemoryCommitRes>
type MemoryKbStatusData = z.infer<typeof MemoryKbStatusRes>

const PROACTIVE_RHYTHMS: { name: string; title: string; defaultTime: string; desc: string }[] = [
  { name: 'morning', title: '每日早报', defaultTime: '08:30', desc: '汇总昨夜消息、今日待办与关注点' },
  { name: 'matter_review', title: '每日事项整理', defaultTime: '08:15', desc: '梳理未完事项与待确认合并建议' },
  { name: 'review_day', title: '每日复盘', defaultTime: '21:30', desc: '回顾今日事实与感受，沉淀到回看' },
  { name: 'dream', title: '夜间记忆整理', defaultTime: '03:00', desc: '夜间静默整理长期记忆并留 git 审计' },
]

function RhythmCard({
  spec,
  job,
  onRan,
}: {
  spec: (typeof PROACTIVE_RHYTHMS)[number]
  job: JobsData['jobs'][number] | undefined
  onRan: () => void
}) {
  const { busy } = useTarget(`job:${spec.name}`)
  const enabled = Boolean(job?.enabled)
  const runNow = async () => {
    const r = await w5.runJob(spec.name)
    if (r.ok) onRan()
  }

  return (
    <div
      data-testid={`rhythm-card-${spec.name}`}
      className="p-3.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] flex flex-col gap-2"
    >
      <div className="flex items-start justify-between gap-2">
        <div className="min-w-0">
          <div className="text-[13px] font-semibold text-[var(--ink-primary)]">{spec.title}</div>
          <div className="text-xs font-mono text-[var(--ink-tertiary)] mt-0.5">
            {job?.when || spec.defaultTime}
          </div>
        </div>
        <StatusPill tone={!job ? 'neutral' : enabled ? (job.failing ? 'danger' : 'ok') : 'neutral'} dot>
          {!job ? '未配置' : enabled ? (job.failing ? '异常' : '已开启') : '已停用'}
        </StatusPill>
      </div>
      <div className="text-xs text-[var(--ink-secondary)] leading-relaxed flex-1">{spec.desc}</div>
      <div className="pt-1.5 border-t border-[var(--border-subtle)] flex items-center justify-between gap-2 text-xs">
        <span className="text-[var(--ink-tertiary)] truncate">
          {job?.last ? `上次 ${fmtTime(job.last.at)}` : '尚未执行'}
        </span>
        {job ? (
          <button
            type="button"
            data-testid={`rhythm-run-${spec.name}`}
            disabled={Boolean(busy)}
            onClick={() => void runNow()}
            className="ut-btn-sec px-2 py-0.5 text-xs inline-flex items-center gap-1 shrink-0"
          >
            <Icon name="play" size={10} />
            <span>{busy ? '触发中…' : '立即运行'}</span>
          </button>
        ) : null}
      </div>
    </div>
  )
}

function JobRow({ job, onRan }: { job: JobsData['jobs'][number]; onRan: () => void }) {
  const { busy, refusal } = useTarget(`job:${job.name}`)
  const runNow = async () => {
    const r = await w5.runJob(job.name)
    if (r.ok) onRan()
  }

  return (
    <SettingsRow
      icon="clock"
      title={<span className="font-mono text-[13px]">{job.name}</span>}
      badge={
        <StatusPill tone={!job.enabled ? 'neutral' : job.failing ? 'danger' : 'ok'} dot>
          {!job.enabled ? '已停用' : job.failing ? '上次异常' : '正常调度'}
        </StatusPill>
      }
      description={
        <div className="flex flex-wrap gap-x-2.5 gap-y-0.5">
          {job.when ? <span className="font-mono">{job.when}</span> : null}
          {job.next ? <span>· 下次 {fmtTime(job.next)}</span> : null}
          {job.last ? <span>· 上次 {fmtTime(job.last.at)}（{job.last.outcome}）</span> : <span>· 尚未执行</span>}
        </div>
      }
      control={
        <button
          type="button"
          disabled={Boolean(busy)}
          onClick={() => void runNow()}
          className="ut-btn-sec px-2.5 py-1.5 text-xs inline-flex items-center gap-1"
        >
          <Icon name="play" size={11} />
          <span>{busy ? '触发中…' : '立即运行'}</span>
        </button>
      }
    >
      {job.last?.err ? (
        <div className="px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)] font-mono break-all">
          {job.last.err}
        </div>
      ) : null}
      <RefusalBanner op={refusal} />
    </SettingsRow>
  )
}

export function JobsPane({ onJumpConfig }: { onJumpConfig: (file: string) => void }) {
  const { data: jobsRes, reload: reloadJobs } = useHubGet<JobsData>('/api/v1/jobs')
  const { data: dreamRes, reload: reloadDream } = useHubGet<DreamData>('/api/v1/dream')

  const jobs = jobsRes?.jobs ?? []
  const jobByName = useMemo(() => new Map(jobs.map((j) => [j.name, j])), [jobs])
  const activeRhythmCount = useMemo(
    () => PROACTIVE_RHYTHMS.filter((r) => jobByName.get(r.name)?.enabled).length,
    [jobByName],
  )

  return (
    <div className="flex flex-col gap-6">
      <SettingsPageHeader
        title="定时任务与夜间整理"
        description="早报、每日整理、夜间记忆消化（dream）、备份与周体检均由调度器投递到收件箱执行。"
        actions={
          <>
            <button
              type="button"
              onClick={() => { reloadJobs(); reloadDream() }}
              className="ut-btn-ghost px-2.5 py-1.5 text-xs inline-flex items-center gap-1"
            >
              <Icon name="refresh" size={12} />
              <span>刷新</span>
            </button>
            <button
              type="button"
              onClick={() => onJumpConfig('jobs.yaml')}
              className="ut-btn-sec px-3 py-1.5 text-xs"
            >
              编辑 jobs.yaml
            </button>
          </>
        }
      />

      {/* Proactive Rhythm Overview */}
      <div data-testid="proactive-rhythm-card">
        <SettingsSection
          title={`主动节律总览（已开启 ${activeRhythmCount} / ${PROACTIVE_RHYTHMS.length}）`}
          description="一眼确认核心主动提醒与复盘是否运行，可随时点「立即运行」当场验收投递效果。"
          actions={
            <button
              type="button"
              onClick={() => onJumpConfig('jobs.yaml')}
              className="ut-btn-ghost px-2.5 py-1 text-xs"
            >
              调整时间与开关
            </button>
          }
        >
          <div className="p-4 grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3">
            {PROACTIVE_RHYTHMS.map((spec) => (
              <RhythmCard key={spec.name} spec={spec} job={jobByName.get(spec.name)} onRan={reloadJobs} />
            ))}
          </div>
        </SettingsSection>
      </div>

      {dreamRes ? (
        <SettingsSection
          title="夜间记忆整理（Dream）守卫边界"
          description="防止单晚整理误吞大量记忆；调松任一上限会触发放宽确认。"
        >
          <div className="p-4 grid grid-cols-3 gap-3">
            <div className="p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/70">
              <div className="text-xs text-[var(--ink-tertiary)]">单页最大删除比例</div>
              <div className="text-[16px] font-semibold ut-num mt-0.5">{Math.round(dreamRes.limits.max_delete * 100)}%</div>
            </div>
            <div className="p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/70">
              <div className="text-xs text-[var(--ink-tertiary)]">单晚净增上限</div>
              <div className="text-[16px] font-semibold ut-num mt-0.5">{dreamRes.limits.max_add} 行</div>
            </div>
            <div className="p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/70">
              <div className="text-xs text-[var(--ink-tertiary)]">归档保留天数</div>
              <div className="text-[16px] font-semibold ut-num mt-0.5">{dreamRes.limits.archive_days} 天</div>
            </div>
          </div>
          {dreamRes.last ? (
            <SettingsRow
              title={`上次整理：${fmtTime(dreamRes.last.at)}`}
              description={`新增 ${dreamRes.last.added} · 删除 ${dreamRes.last.deleted} · 归档 ${dreamRes.last.archived} · 提交 ${dreamRes.last.commits.length} 笔`}
              badge={<StatusPill tone="ok">已完成</StatusPill>}
            />
          ) : (
            <SettingsRow title="尚未执行过夜间整理" description="首次触发后，变更摘要和 git diff 会汇总于此。" />
          )}
        </SettingsSection>
      ) : null}

      <SettingsSection title={`定时任务清单（${jobs.length}）`}>
        {jobs.length === 0 ? (
          <div className="p-5">
            <EmptyCard
              icon="clock"
              title="暂无定时任务"
              description="在 jobs.yaml 中配置周期任务后，可在此监控调度状态或手动触发重跑。"
            />
          </div>
        ) : (
          jobs.map((j) => <JobRow key={j.name} job={j} onRan={reloadJobs} />)
        )}
      </SettingsSection>
    </div>
  )
}

export function MemoryPane() {
  const [sub, setSub] = useState<'pages' | 'commits'>('pages')
  const [query, setQuery] = useState('')
  const [searchHits, setSearchHits] = useState<MemorySearchData['hits'] | null>(null)
  const [searching, setSearching] = useState(false)

  const [openPage, setOpenPage] = useState<MemoryPageData | null>(null)
  const [openCommit, setOpenCommit] = useState<MemoryCommitData | null>(null)
  const [memErr, setMemErr] = useState<string | null>(null)

  // Local Federated Knowledge Base (PR #89 desktop bridge)
  const localKb = bridge?.localKb
  const [kbInfo, setKbInfo] = useState<LocalKbInfo | null>(null)
  const [kbDomain, setKbDomain] = useState<'work:main' | 'study:personal'>('work:main')
  const [kbBusy, setKbBusy] = useState<'mount' | 'ingest' | 'remove' | null>(null)
  const [kbErr, setKbErr] = useState<string | null>(null)

  const { data: pagesRes, reload: reloadPages } = useHubGet<MemoryPagesData>('/api/v1/memory/pages')
  const { data: logRes, reload: reloadLog } = useHubGet<MemoryLogData>('/api/v1/memory/log')
  const { data: kbRes, reload: reloadKb } = useHubGet<MemoryKbStatusData>('/api/v1/memory/kb-status')
  const { busy: rollbackBusy, refusal: rollbackRefusal } = useTarget(
    openCommit ? `commit:${openCommit.sha}` : null,
  )

  const reloadLocalKb = useCallback(async () => {
    if (!localKb) return
    try {
      const info = await localKb.info()
      setKbInfo(info)
    } catch {
      // ignore on older desktop builds
    }
  }, [localKb])

  useEffect(() => {
    void reloadLocalKb()
  }, [reloadLocalKb])

  const handleAddKbMount = async () => {
    if (!localKb || kbBusy) return
    setKbBusy('mount'); setKbErr(null)
    try {
      const r = await localKb.addMount(kbDomain)
      if (r.ok) {
        setKbInfo(r.info)
        toast.success('已添加本地知识目录，请点击「立即扫描同步 (Ingest)」建立索引。')
      } else if (!r.cancelled && r.error) {
        setKbErr(r.error)
      }
    } catch (e) {
      setKbErr(e instanceof Error ? e.message : '挂载本地目录失败')
    } finally {
      setKbBusy(null)
    }
  }

  const handleRemoveKbMount = async (dirPath: string) => {
    if (!localKb || kbBusy) return
    setKbBusy('remove'); setKbErr(null)
    try {
      const r = await localKb.removeMount(dirPath)
      if (r.ok) {
        setKbInfo(r.info)
        toast.message('已移除挂载目录；下次扫描同步时将更新索引。')
      } else {
        setKbErr(r.error || '移除挂载目录失败')
      }
    } catch (e) {
      setKbErr(e instanceof Error ? e.message : '移除挂载目录失败')
    } finally {
      setKbBusy(null)
    }
  }

  const handleIngestKb = async () => {
    if (!localKb || kbBusy) return
    setKbBusy('ingest'); setKbErr(null)
    try {
      const r = await localKb.ingestNow()
      if (r.ok) {
        toast.success(r.summary || '本地知识库扫描同步已完成')
        reloadKb()
        void reloadLocalKb()
      } else {
        setKbErr(r.error || '扫描同步失败')
      }
    } catch (e) {
      setKbErr(e instanceof Error ? e.message : '扫描同步失败')
    } finally {
      setKbBusy(null)
    }
  }

  const runSearch = async () => {
    const q = query.trim()
    if (!q) { setSearchHits(null); return }
    setSearching(true)
    setMemErr(null)
    try {
      const r = await conn.request('GET', '/api/v1/memory/search', { query: { q } })
      if (r.status === 200) setSearchHits((r.body as MemorySearchData).hits ?? [])
      else setMemErr((r.body as { error?: string } | null)?.error || `检索失败（HTTP ${r.status}）`)
    } catch (e) {
      setMemErr(e instanceof Error ? e.message : String(e))
    } finally {
      setSearching(false)
    }
  }

  const inspectPage = async (path: string) => {
    setMemErr(null)
    try {
      const r = await conn.request('GET', '/api/v1/memory/page', { query: { path } })
      if (r.status === 200) setOpenPage(r.body as MemoryPageData)
      else setMemErr((r.body as { error?: string } | null)?.error || `读取页面失败（HTTP ${r.status}）`)
    } catch (e) {
      setMemErr(e instanceof Error ? e.message : String(e))
    }
  }

  const inspectCommit = async (sha: string) => {
    setMemErr(null)
    try {
      const r = await conn.request('GET', `/api/v1/memory/commits/${encodeURIComponent(sha)}`)
      if (r.status === 200) setOpenCommit(r.body as MemoryCommitData)
      else setMemErr((r.body as { error?: string } | null)?.error || `读取提交 Diff 失败（HTTP ${r.status}）`)
    } catch (e) {
      setMemErr(e instanceof Error ? e.message : String(e))
    }
  }

  const rollbackCommit = async (sha: string) => {
    const r = await w5.rollbackMemory(sha)
    if (r.ok) {
      toast.success(`已回滚记忆库到 ${sha.slice(0, 7)}`)
      setOpenCommit(null)
      reloadLog()
      reloadPages()
    } else {
      toast.error(r.error || '回滚记忆失败')
    }
  }

  const pageMd = useMemo(() => (openPage ? parseMarkdown(openPage.text) : null), [openPage])
  const commitDiff = useMemo(() => (openCommit?.diff ? splitDiff(openCommit.diff) : null), [openCommit])

  const pages = pagesRes?.pages ?? []
  const commits = logRes?.commits ?? []

  return (
    <div className="flex flex-col gap-6">
      <SettingsPageHeader
        title="记忆库与版本审计"
        description="agent-home 下的所有记忆页均受 git 版本管理；支持全文检索、可见性审阅、查看逐行 Diff 以及一键回滚。"
        actions={
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => { reloadPages(); reloadLog(); reloadKb(); void reloadLocalKb() }}
              className="ut-btn-ghost px-2.5 py-1.5 text-xs inline-flex items-center gap-1"
            >
              <Icon name="refresh" size={12} />
              <span>刷新</span>
            </button>
            <SegmentedControl
              value={sub}
              onChange={setSub}
              options={[
                { value: 'pages', label: '记忆页面', badge: pages.length },
                { value: 'commits', label: '变更历史', badge: commits.length },
              ]}
            />
          </div>
        }
      />

      {memErr ? (
        <div className="px-3.5 py-2.5 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] border border-[var(--status-danger)]/25 text-xs text-[var(--status-danger)] flex items-center justify-between gap-2">
          <span>{memErr}</span>
          <button type="button" aria-label="关闭提示" onClick={() => setMemErr(null)} className="opacity-70 hover:opacity-100">
            <Icon name="close" size={11} />
          </button>
        </div>
      ) : null}

      {/* Built-in federated Knowledge Base Node control panel (PR #89) */}
      <div data-testid="kb-control-panel">
        <SettingsSection
          title="内置联邦知识库节点"
          description="节点按需提供跨仓库、文档与会话的渐进式只读检索与 Claims 主张演化；离线时主进程自动回落至 agent-home 记忆检索。"
        >
          <SettingsRow
            icon="server"
            title={
              kbRes?.connected
                ? `已连接 · ${kbRes.nodeName || kbRes.nodeId || '本机节点'}`
                : kbInfo?.nodeRunning
                  ? '本机 KB 节点运行中（等待握手上报）'
                  : kbRes?.nodeId
                    ? `节点离线 · ${kbRes.nodeName || kbRes.nodeId}`
                    : '未连接知识库节点'
            }
            badge={
              <div className="flex items-center gap-1.5 flex-wrap">
                <StatusPill tone={kbRes?.connected ? 'ok' : kbInfo?.nodeRunning ? 'warn' : 'neutral'} dot>
                  {kbRes?.connected ? '在线就绪' : kbInfo?.nodeRunning ? '启动中' : '离线 / 未配置'}
                </StatusPill>
                {kbRes?.kb?.version ? <StatusPill tone="neutral">v{kbRes.kb.version}</StatusPill> : null}
              </div>
            }
            description={
              kbRes?.kb
                ? `最近同步 ${kbRes.kb.lastIngestAt ? kbRes.kb.lastIngestAt.slice(0, 16).replace('T', ' ') : '尚未同步'} · 权限遵循 §读5.1（工作区与定时任务强制 work_only，私密域仅本人私聊/客户端可见）`
                : `配置文件：${kbInfo?.configPath || '~/.config/ut/kb.json'} · 未连接时仍可通过常驻记忆库（agent-home）检索。`
            }
          >
            {kbRes?.kb ? (
              <div className="grid grid-cols-3 gap-3 mt-1">
                <div className="p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/70">
                  <div className="text-xs text-[var(--ink-tertiary)]">已索引原件</div>
                  <div className="text-[16px] font-semibold ut-num mt-0.5">{kbRes.kb.artifacts.toLocaleString()}</div>
                </div>
                <div className="p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/70">
                  <div className="text-xs text-[var(--ink-tertiary)]">本体实体</div>
                  <div className="text-[16px] font-semibold ut-num mt-0.5">{kbRes.kb.entities.toLocaleString()}</div>
                </div>
                <div className="p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/70">
                  <div className="text-xs text-[var(--ink-tertiary)]">结构化主张</div>
                  <div className="text-[16px] font-semibold ut-num mt-0.5">{kbRes.kb.claims.toLocaleString()}</div>
                </div>
              </div>
            ) : null}

            {/* Desktop Local KB Action Bar */}
            {localKb ? (
              <div className="mt-3 pt-3 border-t border-[var(--border-subtle)] flex flex-col gap-3">
                <div className="flex flex-wrap items-center gap-2">
                  <select
                    aria-label="挂载域"
                    value={kbDomain}
                    onChange={(e) => setKbDomain(e.target.value as 'work:main' | 'study:personal')}
                    className="px-2 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-secondary)]"
                  >
                    <option value="work:main">工作域 (work:main)</option>
                    <option value="study:personal">私人域 (study:personal)</option>
                  </select>
                  <button
                    type="button"
                    data-testid="kb-add-mount"
                    disabled={kbBusy !== null}
                    onClick={() => void handleAddKbMount()}
                    className="ut-btn-primary px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1"
                  >
                    <Icon name="plus" size={12} />
                    <span>{kbBusy === 'mount' ? '选择目录中…' : '挂载本地文件夹/仓库'}</span>
                  </button>
                  <button
                    type="button"
                    data-testid="kb-ingest-now"
                    disabled={kbBusy !== null}
                    onClick={() => void handleIngestKb()}
                    className="ut-btn-sec px-3 py-1.5 text-xs inline-flex items-center gap-1"
                  >
                    <Icon name="refresh" size={12} />
                    <span>{kbBusy === 'ingest' ? '正在扫描同步…' : '立即扫描同步 (Ingest)'}</span>
                  </button>
                </div>

                {kbErr ? (
                  <div className="px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)]">
                    {kbErr}
                  </div>
                ) : null}

                {/* Mounted Local Directories */}
                <div className="flex flex-col gap-1.5">
                  <div className="flex items-center justify-between text-xs text-[var(--ink-tertiary)]">
                    <span>已挂载本地目录（{kbInfo?.mounts.length ?? 0}）</span>
                    {kbInfo?.configPath ? (
                      <span className="font-mono truncate max-w-[360px]" title={kbInfo.configPath}>
                        {kbInfo.configPath}
                      </span>
                    ) : null}
                  </div>
                  {!kbInfo || kbInfo.mounts.length === 0 ? (
                    <div className="px-3 py-2.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/55 text-xs text-[var(--ink-tertiary)]">
                      尚未挂载额外本地文件夹；点击上方「挂载本地文件夹/仓库」即可纳入只读索引与 Claims 追踪。
                    </div>
                  ) : (
                    <div className="flex flex-col gap-1.5">
                      {kbInfo.mounts.map((m) => (
                        <div
                          key={m.path}
                          className="px-3 py-2 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/65 border border-[var(--border-subtle)] flex items-center justify-between gap-2 text-xs"
                        >
                          <div className="min-w-0 flex items-center gap-2">
                            <StatusPill tone={m.domain === 'study:personal' || m.domain === 'personal' ? 'accent' : 'neutral'}>
                              {m.domain === 'study:personal' || m.domain === 'personal'
                                ? '私人域 (study:personal)'
                                : m.domain || 'work:main'}
                            </StatusPill>
                            <span className="font-mono text-xs text-[var(--ink-primary)] truncate" title={m.path}>
                              {m.path}
                            </span>
                            {m.category ? (
                              <span className="text-xs text-[var(--ink-tertiary)] shrink-0">· {m.category}</span>
                            ) : null}
                          </div>
                          <button
                            type="button"
                            disabled={kbBusy !== null}
                            onClick={() => void handleRemoveKbMount(m.path)}
                            className="ut-btn-ghost px-2 py-0.5 text-xs text-[var(--status-danger)] shrink-0"
                          >
                            移除
                          </button>
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              </div>
            ) : null}
          </SettingsRow>
        </SettingsSection>
      </div>

      {sub === 'pages' ? (
        <>
          {/* Full-text FTS5 search bar */}
          <div className="flex items-center gap-2">
            <div className="flex-1 flex items-center gap-2 px-3 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] focus-within:border-[var(--accent)]">
              <Icon name="search" size={14} className="text-[var(--ink-tertiary)]" />
              <input
                type="text"
                value={query}
                onChange={(e) => { setQuery(e.target.value); if (!e.target.value.trim()) setSearchHits(null) }}
                onKeyDown={(e) => { if (e.key === 'Enter' && !isComposingKey(e.nativeEvent)) void runSearch() }}
                placeholder="全文检索记忆库（FTS5 中文索引）…"
                className="flex-1 bg-transparent text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none"
              />
              {query ? (
                <button type="button" onClick={() => { setQuery(''); setSearchHits(null) }} className="text-xs text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)]">
                  清空
                </button>
              ) : null}
            </div>
            <button type="button" disabled={searching || !query.trim()} onClick={() => void runSearch()} className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium">
              {searching ? '检索中…' : '检索'}
            </button>
          </div>

          {searchHits !== null ? (
            <SettingsSection title={`检索结果（${searchHits.length}）`}>
              {searchHits.length === 0 ? (
                <div className="p-4 text-xs text-[var(--ink-tertiary)]">没有命中匹配的记忆片段。</div>
              ) : (
                searchHits.map((h) => (
                  <SettingsRow
                    key={h.path}
                    icon="book"
                    title={h.title || h.path}
                    badge={<span className="font-mono text-xs text-[var(--ink-tertiary)]">{h.path}</span>}
                    description={h.snippet}
                    control={
                      <button type="button" onClick={() => void inspectPage(h.path)} className="ut-btn-sec px-2.5 py-1 text-xs">
                        阅读全文
                      </button>
                    }
                  />
                ))
              )}
            </SettingsSection>
          ) : (
            <SettingsSection title={`全部记忆页（${pages.length}）`}>
              {pages.length === 0 ? (
                <div className="p-5">
                  <EmptyCard icon="book" title="记忆库为空" description="随着对话与夜间整理，你的稳定事实与项目笔记会自动沉淀于此。" />
                </div>
              ) : (
                pages.map((p) => (
                  <SettingsRow
                    key={p.path}
                    icon="book"
                    title={p.title || p.path}
                    badge={
                      <div className="flex items-center gap-1.5">
                        {p.visibility ? (
                          <StatusPill tone={p.visibility === 'owner' ? 'accent' : p.visibility === 'shared' ? 'ok' : 'neutral'}>
                            {p.visibility}
                          </StatusPill>
                        ) : null}
                        <span className="font-mono text-xs text-[var(--ink-tertiary)]">{fmtBytes(p.bytes ?? undefined)}</span>
                      </div>
                    }
                    description={p.summary || p.path}
                    control={
                      <button type="button" onClick={() => void inspectPage(p.path)} className="ut-btn-sec px-2.5 py-1 text-xs">
                        查看
                      </button>
                    }
                  />
                ))
              )}
            </SettingsSection>
          )}
        </>
      ) : (
        <SettingsSection title={`Git 变更流水（${commits.length}）`} description="点击任意提交可查看逐行 Diff 并一键回滚。">
          {commits.length === 0 ? (
            <div className="p-5">
              <EmptyCard icon="git" title="暂无提交记录" description="记忆库产生变更后，每一笔都会留下可审计、可回滚的提交记录。" />
            </div>
          ) : (
            commits.map((c) => (
              <SettingsRow
                key={c.sha}
                icon="git"
                title={c.subject}
                badge={<span className="font-mono text-xs text-[var(--ink-tertiary)]">{c.sha.slice(0, 7)}</span>}
                description={
                  <span>
                    {fmtTime(c.at)}
                    {c.by ? ` · ${c.by}` : ''}
                    {c.files.length ? ` · 涉及 ${c.files.slice(0, 3).join(', ')}${c.files.length > 3 ? ` 等 ${c.files.length} 个文件` : ''}` : ''}
                  </span>
                }
                control={
                  <button type="button" onClick={() => void inspectCommit(c.sha)} className="ut-btn-sec px-2.5 py-1 text-xs">
                    查看 Diff
                  </button>
                }
              />
            ))
          )}
        </SettingsSection>
      )}

      {/* Page Reader Modal */}
      <ModalSheet
        open={openPage !== null}
        title={openPage?.page.title || openPage?.page.path || '记忆详情'}
        subtitle={openPage ? `${openPage.page.path} · 可见性：${openPage.page.visibility ?? 'default'}` : undefined}
        width="760px"
        onClose={() => setOpenPage(null)}
      >
        {pageMd ? <Markdown tree={pageMd} /> : null}
      </ModalSheet>

      {/* Commit Diff + Rollback Modal */}
      <ModalSheet
        open={openCommit !== null}
        title={openCommit?.subject || '变更详情'}
        subtitle={openCommit ? `commit ${openCommit.sha.slice(0, 10)} · ${fmtTime(openCommit.at)}` : undefined}
        width="820px"
        onClose={() => setOpenCommit(null)}
      >
        {openCommit ? (
          <div className="flex flex-col gap-4">
            <div className="flex items-center justify-between gap-3">
              <span className="text-xs text-[var(--ink-secondary)]">
                回滚会生成一笔新的 revert 提交，不会改写历史。
              </span>
              <button
                type="button"
                disabled={Boolean(rollbackBusy)}
                onClick={() => void rollbackCommit(openCommit.sha)}
                className="ut-btn-sec px-3 py-1.5 text-xs text-[var(--status-danger)]"
              >
                {rollbackBusy ? '回滚中…' : '回滚此提交'}
              </button>
            </div>
            <RefusalBanner op={rollbackRefusal} />
            {commitDiff ? (
              <DiffView diff={commitDiff} allOpen />
            ) : (
              <div className="text-xs text-[var(--ink-tertiary)]">该提交无文本差异或差异过大。</div>
            )}
          </div>
        ) : null}
      </ModalSheet>
    </div>
  )
}
