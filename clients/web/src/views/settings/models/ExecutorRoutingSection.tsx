import { useEffect, useState } from 'react'
import type { Node } from '../../../../../../protocol/api/entities.ts'
import type { ExecutorChoice } from '../../../../../../protocol/api/itself.ts'
import type { LensesRes } from '../../../../../../protocol/api/ledgers.ts'
import { type AgentProbeInfo, nodeStatusText } from '../../../../../shared/src/task/status.ts'
import { SelectField, SettingsSection, StatusPill } from '../../../components/ui.tsx'
import { EXECUTOR_LABELS, type ModelsData } from './helpers.ts'

export function ExecutorRoutingSection({
  localNode,
  localProbes,
  offlineReadyExecutors,
  lensesRes,
  liveExecutors,
  initialWorker,
  initialLens,
  saving,
  cfgBusy,
  onSaveExecutors,
}: {
  localNode: Node | undefined
  localProbes: AgentProbeInfo[]
  offlineReadyExecutors: string[]
  lensesRes: LensesRes | null
  liveExecutors: ModelsData['executors'] | undefined
  initialWorker: ExecutorChoice
  initialLens: ExecutorChoice
  saving: boolean
  cfgBusy: boolean
  onSaveExecutors: (next: { worker: ExecutorChoice; lens: ExecutorChoice }) => void
}) {
  const [workerExecutor, setWorkerExecutor] = useState<ExecutorChoice>(initialWorker)
  const [lensExecutor, setLensExecutor] = useState<ExecutorChoice>(initialLens)

  useEffect(() => {
    setWorkerExecutor(initialWorker)
    setLensExecutor(initialLens)
  }, [initialWorker, initialLens])

  return (
    <SettingsSection
      title="任务与镜头执行器（Worker / Lens 路由）"
      description="自由指定后台派活任务（Worker）和受限断网镜头（六爻 / 紫微）由哪个本机执行器运行；单次派活仍可在「办事 › 任务与节点」按需覆盖。"
      actions={
        <div className="flex items-center gap-1.5 flex-wrap">
          {localNode ? (
            <StatusPill tone={localNode.status === 'online' ? 'ok' : 'warn'} dot>
              本机节点：{nodeStatusText(localNode.status)}
            </StatusPill>
          ) : (
            <StatusPill tone="warn" dot>
              本机节点未连接
            </StatusPill>
          )}
          {lensesRes?.executor ? (
            <StatusPill tone={lensesRes.executor.ready ? 'ok' : 'warn'} dot>
              {lensesRes.executor.ready
                ? `镜头就绪 · ${lensesRes.executor.active ?? lensesRes.executor.configured}`
                : '镜头待切换执行器'}
            </StatusPill>
          ) : null}
        </div>
      }
    >
      <div className="p-4 flex flex-col gap-4" data-testid="executor-routing-card">
        <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
          <div className="flex flex-col gap-1.5">
            <label className="text-xs font-medium text-[var(--ink-primary)]">默认任务 Worker</label>
            <SelectField
              value={workerExecutor}
              onChange={(v) => setWorkerExecutor(v as ExecutorChoice)}
              ariaLabel="默认任务 Worker"
            >
              <option value="auto">自动（优先匹配主引擎并按可用执行器回退）</option>
              <option value="agy">Antigravity (agy)</option>
              <option value="claude">Claude Code (claude)</option>
              <option value="codex">Codex (codex)</option>
              <option value="pi">Pi (pi)</option>
            </SelectField>
            <span className="text-xs text-[var(--ink-tertiary)]">
              未单次指定执行器时，派活任务优先交给它执行。
            </span>
          </div>

          <div className="flex flex-col gap-1.5">
            <label className="text-xs font-medium text-[var(--ink-primary)]">镜头（六爻 / 紫微）执行器</label>
            <SelectField
              value={lensExecutor}
              onChange={(v) => setLensExecutor(v as ExecutorChoice)}
              ariaLabel="镜头执行器"
            >
              <option value="auto">自动（优先可用受限断网执行器）</option>
              <option value="agy">Antigravity (agy · 支持断网受限模式)</option>
              <option value="claude">Claude Code (claude · 支持断网受限模式)</option>
              <option value="codex">Codex (codex · 暂不支持断网镜头)</option>
              <option value="pi">Pi (pi · 暂不支持断网镜头)</option>
            </SelectField>
            <span className="text-xs text-[var(--ink-tertiary)]">
              镜头含生辰与私人记录，仅支持具备断网受限模式的执行器（agy / claude）。
            </span>
          </div>
        </div>

        {lensExecutor === 'codex' || lensExecutor === 'pi' ? (
          <div className="px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-pending-bg)] border border-[var(--status-warn)]/25 text-xs text-[var(--status-warn)] leading-relaxed">
            {lensExecutor} 暂不支持断网受限模式（仅允许 lens_read / submit_reading），保存后镜头解读将保持排队；建议选择「自动」、agy 或 claude。
          </div>
        ) : null}

        {lensesRes?.executor && !lensesRes.executor.ready && lensesRes.executor.reason ? (
          <div
            data-testid="lens-executor-blocked-banner"
            className="px-3 py-2.5 rounded-[var(--r-inset)] bg-[var(--status-pending-bg)] border border-[var(--status-warn)]/30 text-xs text-[var(--ink-primary)] flex items-start justify-between gap-3 flex-wrap"
          >
            <div className="flex-1 min-w-[200px] leading-relaxed">
              <div className="font-medium text-[var(--status-warn)] mb-0.5">当前镜头执行器未就绪</div>
              <div className="text-[var(--ink-secondary)]">{lensesRes.executor.reason}</div>
            </div>
            {offlineReadyExecutors.length > 0 ? (
              <button
                type="button"
                disabled={saving || cfgBusy}
                onClick={() => {
                  const target = offlineReadyExecutors[0] as ExecutorChoice
                  setLensExecutor(target)
                  onSaveExecutors({ worker: workerExecutor, lens: target })
                }}
                className="ut-btn-primary px-3 py-1.5 text-xs font-medium shrink-0"
              >
                一键切到 {offlineReadyExecutors[0]}
              </button>
            ) : null}
          </div>
        ) : null}

        <div className="flex items-center justify-between gap-2 flex-wrap pt-1 border-t border-[var(--border-subtle)]">
          <div className="text-xs text-[var(--ink-tertiary)]">
            当前生效：Worker <code className="font-mono text-[var(--ink-primary)]">{liveExecutors?.worker ?? 'auto'}</code> · 镜头{' '}
            <code className="font-mono text-[var(--ink-primary)]">{liveExecutors?.lens ?? 'auto'}</code>
            {lensesRes?.executor?.active ? (
              <span>（实际运行：<code className="font-mono text-[var(--ink-primary)]">{lensesRes.executor.active}</code>）</span>
            ) : null}
          </div>
          <button
            type="button"
            data-testid="save-executors-btn"
            disabled={saving || cfgBusy}
            onClick={() => onSaveExecutors({ worker: workerExecutor, lens: lensExecutor })}
            className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium"
          >
            {saving ? '保存中…' : '保存执行器路由'}
          </button>
        </div>

        {/* Local Node Executor Probe Matrix */}
        <div className="flex flex-col gap-2 pt-2 border-t border-[var(--border-subtle)]">
          <div className="text-xs font-medium text-[var(--ink-secondary)]">
            本机节点执行器探测状态（{localNode?.name ?? '本机'}）
          </div>
          {localProbes.length === 0 ? (
            <div className="px-3 py-2.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/65 text-xs text-[var(--ink-tertiary)]">
              尚未收到本机节点探测报告；本机节点连接后会自动回报 agy / claude / codex / pi 的安装与可用原因。
            </div>
          ) : (
            <div className="grid grid-cols-1 md:grid-cols-2 gap-2" data-testid="executor-probe-grid">
              {localProbes.map((p) => {
                const meta = EXECUTOR_LABELS[p.kind]
                return (
                  <div
                    key={p.kind}
                    className="p-3 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40 flex flex-col gap-1.5"
                  >
                    <div className="flex items-center justify-between gap-2 flex-wrap">
                      <div className="flex items-center gap-1.5 min-w-0">
                        <span className="font-mono text-xs font-semibold text-[var(--ink-primary)]">
                          {meta?.name ?? p.kind}
                        </span>
                        {p.version ? (
                          <span className="font-mono text-xs text-[var(--ink-tertiary)]">
                            {/^\d/.test(p.version) ? `v${p.version}` : p.version}
                          </span>
                        ) : null}
                      </div>
                      <div className="flex items-center gap-1 shrink-0">
                        {p.offline ? (
                          <StatusPill tone="accent">支持断网镜头</StatusPill>
                        ) : null}
                        <StatusPill tone={p.available ? 'ok' : 'warn'} dot>
                          {p.available ? '就绪' : '未就绪'}
                        </StatusPill>
                      </div>
                    </div>
                    {p.available ? (
                      <div className="text-xs text-[var(--ink-tertiary)] truncate">
                        {p.bin ? <span className="font-mono">{p.bin}</span> : (meta?.desc ?? '已就绪')}
                      </div>
                    ) : (
                      <div className="text-xs text-[var(--ink-secondary)] leading-relaxed">
                        {p.reason || '当前不可用'}
                      </div>
                    )}
                  </div>
                )
              })}
            </div>
          )}
        </div>
      </div>
    </SettingsSection>
  )
}
