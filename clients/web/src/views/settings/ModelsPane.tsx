import { useCallback, useMemo, useState } from 'react'
import type { FormPayload } from '../../../../../protocol/api/config-form.ts'
import type { ExecutorChoice } from '../../../../../protocol/api/itself.ts'
import type { LensesRes } from '../../../../../protocol/api/ledgers.ts'
import { agentProbesOf } from '../../../../shared/src/task/status.ts'
import { EmptyCard, SettingsPageHeader, toast } from '../../components/ui.tsx'
import { conn, store, w5, writes } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { RefusalBanner, useTarget } from '../../lib/runtime.tsx'
import { useHubGet } from '../../lib/workbench.ts'
import { useList } from '../../store/hooks.ts'
import { ExecutorRoutingSection } from './models/ExecutorRoutingSection.tsx'
import { HarnessSection } from './models/HarnessSection.tsx'
import type {
  ConfigRefusedData,
  HarnessObj,
  ModelsData,
  ModelsFormVal,
  PendingModelAck,
} from './models/helpers.ts'
import { WidenAckModal } from './models/WidenAckModal.tsx'

export function ModelsPane({
  onJumpSecret: _onJumpSecret,
  onJumpConfig,
}: {
  onJumpSecret?: (secretName: string) => void
  onJumpConfig: (file: string) => void
}) {
  const { data, loading, reload } = useHubGet<ModelsData>('/api/v1/models')
  const { data: formRes, reload: reloadForm } = useHubGet<FormPayload>('/api/v1/config/models.yaml/form')
  const { data: lensesRes, reload: reloadLenses } = useHubGet<LensesRes>('/api/v1/lenses')
  const nodes = useList(store, 'node')
  const { busy: cfgBusy, refusal: cfgRefusal } = useTarget('config:models.yaml')

  const [agyRefreshing, setAgyRefreshing] = useState(false)
  const [saving, setSaving] = useState(false)
  const [localErr, setLocalErr] = useState<string | null>(null)
  const [pendingAck, setPendingAck] = useState<PendingModelAck | null>(null)

  const formValues = useMemo<ModelsFormVal>(() => {
    const v = formRes?.values
    return v && typeof v === 'object' && !Array.isArray(v) ? (v as ModelsFormVal) : {}
  }, [formRes])

  const liveHarness = data?.harness
  const liveExecutors = data?.executors

  const localNode = useMemo(
    () => nodes.find((n) => n.data.id === 'local')?.data ?? nodes[0]?.data,
    [nodes],
  )
  const localProbes = useMemo(() => agentProbesOf(localNode), [localNode])
  const offlineReadyExecutors = useMemo(
    () => localProbes.filter((p) => p.available && p.offline).map((p) => p.kind),
    [localProbes],
  )

  const refreshAll = useCallback(() => {
    reload()
    reloadForm()
    reloadLenses()
  }, [reload, reloadForm, reloadLenses])

  const refreshUnderlyingModels = useCallback(async () => {
    if (agyRefreshing) return
    setAgyRefreshing(true)
    setLocalErr(null)
    try {
      const res = await conn.request('GET', '/api/v1/models', { query: { refresh: '1' } })
      if (res.status >= 400) {
        const msg = (res.body as { error?: string } | undefined)?.error
        setLocalErr(msg || `刷新底层模型目录失败（HTTP ${res.status}）`)
      }
      refreshAll()
    } finally {
      setAgyRefreshing(false)
    }
  }, [agyRefreshing, refreshAll])

  const saveModelsValues = async (
    nextValues: ModelsFormVal,
    ack?: string[],
    onSuccess?: () => void,
  ): Promise<boolean> => {
    const hash = formRes?.hash ?? data?.hash ?? ''
    const r = await w5.saveConfigForm('models.yaml', nextValues, hash, ack)
    if (r.ok) {
      const stale = writes.refusal('config:models.yaml')
      if (stale) writes.dismiss(stale.id)
      setPendingAck(null)
      refreshAll()
      onSuccess?.()
      return true
    }
    const body = r.body as ConfigRefusedData | undefined
    if (body?.need_ack?.length) {
      const stale = writes.refusal('config:models.yaml')
      if (stale) writes.dismiss(stale.id)
      setPendingAck({ keys: body.need_ack, values: nextValues, onSuccess })
      return false
    }
    const fieldErr = body?.errors?.[0]?.message
    setLocalErr(fieldErr || body?.error || r.error || '保存 models.yaml 失败')
    return false
  }

  const saveHarnessConfig = async (draft: HarnessObj, note?: string) => {
    setSaving(true)
    setLocalErr(null)
    try {
      const nextHarness: HarnessObj = {
        ...(formValues.harness ?? {}),
        ...draft,
        tier_models: draft.tier_models,
      }
      await saveModelsValues({ ...formValues, harness: nextHarness }, undefined, () => {
        toast.success(note ? `已保存：${note}，下一轮生效` : '已保存模型与档位，下一轮生效')
      })
    } finally {
      setSaving(false)
    }
  }

  const saveExecutorsConfig = async (next: { worker: ExecutorChoice; lens: ExecutorChoice }) => {
    setSaving(true)
    setLocalErr(null)
    try {
      const nextValues: ModelsFormVal = {
        ...formValues,
        executors: { ...(formValues.executors ?? {}), worker: next.worker, lens: next.lens },
      }
      await saveModelsValues(nextValues, undefined, () => {
        reloadLenses()
        toast.success(`已更新执行器路由（任务 Worker：${next.worker} · 镜头：${next.lens}）`)
      })
    } finally {
      setSaving(false)
    }
  }

  return (
    <div className="flex flex-col gap-6">
      <SettingsPageHeader
        title="模型与档位"
        description="每档用哪个模型、想多深，在下表直接改，改完立即保存。"
        actions={
          <button
            type="button"
            data-testid="refresh-agy-models-btn"
            disabled={agyRefreshing}
            onClick={() => void refreshUnderlyingModels()}
            className="ut-btn-ghost px-2.5 py-1.5 text-xs inline-flex items-center gap-1.5"
          >
            <Icon name="refresh" size={12} className={agyRefreshing ? 'animate-spin' : ''} />
            <span>{agyRefreshing ? '正在刷新…' : '刷新底层模型'}</span>
          </button>
        }
      />

      {localErr ? (
        <div className="px-3.5 py-2.5 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] border border-[var(--status-danger)]/25 text-xs text-[var(--status-danger)]">
          {localErr}
        </div>
      ) : null}
      <RefusalBanner op={cfgRefusal} />

      {loading && !data ? (
        <div className="text-xs text-[var(--ink-tertiary)]">加载模型与档位配置…</div>
      ) : !data ? (
        <EmptyCard
          icon="cpu"
          title="尚未连上主节点"
          description="完成设备配对后，可直接在这里为各档位分配底层模型、思考深度与执行器。"
        />
      ) : (
        <>
          <HarnessSection
            liveHarness={liveHarness}
            saving={saving}
            cfgBusy={Boolean(cfgBusy)}
            onSaveHarness={(draft, note) => void saveHarnessConfig(draft, note)}
          />

          <ExecutorRoutingSection
            localNode={localNode}
            localProbes={localProbes}
            offlineReadyExecutors={offlineReadyExecutors}
            lensesRes={lensesRes}
            liveExecutors={liveExecutors}
            initialWorker={formValues.executors?.worker ?? liveExecutors?.worker ?? 'auto'}
            initialLens={formValues.executors?.lens ?? liveExecutors?.lens ?? 'auto'}
            saving={saving}
            cfgBusy={Boolean(cfgBusy)}
            onSaveExecutors={(next) => void saveExecutorsConfig(next)}
          />

          <div
            data-testid="models-advanced-config-hint"
            className="pt-1 px-0.5 flex items-center gap-1.5 flex-wrap text-xs text-[var(--ink-tertiary)]"
          >
            <span>需要为无订阅环境配置自定义 API Key / 端点？</span>
            <button
              type="button"
              data-testid="models-advanced-config-link"
              onClick={() => onJumpConfig('models.yaml')}
              className="text-[var(--ink-secondary)] hover:text-[var(--accent)] underline underline-offset-4 transition-colors shrink-0"
            >
              前往高级配置 › models.yaml
            </button>
          </div>
        </>
      )}

      <WidenAckModal
        pendingAck={pendingAck}
        saving={saving}
        onClose={() => setPendingAck(null)}
        onConfirm={() => {
          if (!pendingAck) return
          setSaving(true)
          void saveModelsValues(pendingAck.values, pendingAck.keys, pendingAck.onSuccess).finally(() => setSaving(false))
        }}
      />
    </div>
  )
}
