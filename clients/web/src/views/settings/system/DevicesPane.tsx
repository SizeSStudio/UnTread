import { useEffect, useState } from 'react'
import {
  bridge,
  type BootstrapPreflight,
  type LocalHubState,
  type Pairing as BridgePairing,
  type TunnelStatus,
} from '../../../../../shared/src/bridge.ts'
import {
  actions,
  defaultName,
  pair,
  store,
  unpair,
  useHubMeta,
  usePairing,
} from '../../../conn/client.ts'
import { useList } from '../../../store/hooks.ts'
import { agentProbesOf, agentsOf, nodeStatusText } from '../../../../../shared/src/task/status.ts'
import { ModalSheet, SettingsPageHeader, SettingsRow, SettingsSection, StatusPill, toast } from '../../../components/ui.tsx'
import { Icon } from '../../../lib/icons.tsx'
import { fmtTime } from '../../../lib/runtime.tsx'
import { AddDeviceSection } from './AddDeviceSection.tsx'

// ── 5. Host Mode, VPS Migration & Devices Pane ───────────────────────────────────────────────────────────

const PROVISION_CONFIRM_PHRASE = 'INITIALIZE EMPTY UNTREAD INSTANCE'
const PROVISION_CONFIRM_LEGACY = 'INITIALIZE EMPTY SSBOT INSTANCE'
const PROVISION_STEPS = ['clone', 'hub', 'relay', 'link', 'pair', 'tunnel', 'connecting'] as const
const MIGRATE_STEPS: { id: string; label: string }[] = [
  { id: 'stop_local', label: '停本机落盘' },
  { id: 'preflight', label: '环境预检' },
  { id: 'upload', label: '加密传输' },
  { id: 'hub', label: '装 Hub' },
  { id: 'relay', label: '装 Relay' },
  { id: 'link', label: '配置中继' },
  { id: 'verify', label: '校验主密钥一致' },
  { id: 'tunnel', label: '建立隧道' },
  { id: 'connecting', label: '无缝切换' },
]

function isValidProvisionConfirm(v: string): boolean {
  const t = v.trim()
  return t === PROVISION_CONFIRM_PHRASE || t === PROVISION_CONFIRM_LEGACY
}

function localStateLabel(
  st: LocalHubState['state'] | undefined,
  managedBy?: LocalHubState['managedBy'],
): { label: string; tone: 'ok' | 'warn' | 'danger' | 'neutral' } {
  switch (st) {
    case 'running':
      return { label: managedBy === 'launchd' ? 'launchd 常驻中' : '运行中', tone: 'ok' }
    case 'starting':
      return { label: '启动中…', tone: 'warn' }
    case 'error':
      return { label: '异常', tone: 'danger' }
    default:
      return { label: '已停止', tone: 'neutral' }
  }
}

export function DevicesPane() {
  const pairing = usePairing()
  const hubMeta = useHubMeta()
  const devices = useList(store, 'device')
  const nodes = useList(store, 'node')

  const localHub = bridge?.localHub
  const migrateLocalFn = bridge?.bootstrap?.migrateLocal

  const [pairMeta, setPairMeta] = useState<BridgePairing | null>(null)
  const [localStatus, setLocalStatus] = useState<LocalHubState | null>(null)
  const [localBusy, setLocalBusy] = useState(false)
  const [localErr, setLocalErr] = useState<string | null>(null)

  const [pairInput, setPairInput] = useState('')
  const [devName, setDevName] = useState(() => defaultName())
  const [pairErr, setPairErr] = useState<string | null>(null)

  // Local → VPS 7×24 Migration state
  const [migHost, setMigHost] = useState('')
  const [migPreflightHost, setMigPreflightHost] = useState('')
  const [migPreflight, setMigPreflight] = useState<BootstrapPreflight | null>(null)
  const [migBusy, setMigBusy] = useState(false)
  const [migStep, setMigStep] = useState<string | null>(null)
  const [migErr, setMigErr] = useState<string | null>(null)
  const [migBackupDir, setMigBackupDir] = useState<string | null>(null)

  // Secondary VPS SSH Bootstrap wizard (takeover / provision / upgrade / restart)
  const [sshHost, setSshHost] = useState('')
  const [preflight, setPreflight] = useState<BootstrapPreflight | null>(null)
  const [sshErr, setSshErr] = useState<string | null>(null)
  const [sshBusy, setSshBusy] = useState(false)
  const [sshStep, setSshStep] = useState<string | null>(null)
  const [tunnel, setTunnel] = useState<TunnelStatus | null>(null)
  const [provisionOpen, setProvisionOpen] = useState(false)
  const [provisionConfirm, setProvisionConfirm] = useState('')
  const [secondaryVpsOpen, setSecondaryVpsOpen] = useState(false)

  // Track which bootstrap flow currently owns progress events
  const [activeOp, setActiveOp] = useState<'migrate' | 'secondary' | null>(null)
  const [confirmUnpair, setConfirmUnpair] = useState(false)
  const [confirmRevokeId, setConfirmRevokeId] = useState<string | null>(null)

  useEffect(() => {
    setConfirmUnpair(false)
    setConfirmRevokeId(null)
    if (!pairing) {
      setPairMeta(null)
      return
    }
    setPairMeta(pairing)
    if (!bridge?.pair) return
    let alive = true
    void bridge.pair.current().then((p) => {
      if (alive && p) {
        setPairMeta(p)
        if (p.host) setSshHost((prev) => prev || p.host || '')
      }
    }).catch(() => {})
    return () => { alive = false }
  }, [pairing?.device_id, pairing?.relay])

  useEffect(() => {
    if (!localHub) return
    void localHub.status().then(setLocalStatus).catch(() => {})
    return localHub.onStatus(setLocalStatus)
  }, [localHub])

  useEffect(() => {
    const bs = bridge?.bootstrap
    if (!bs) return
    void bs.tunnelStatus().then((t) => {
      setTunnel(t)
      if (t.host) setSshHost((prev) => prev || t.host || '')
    }).catch(() => {})
    const offTunnel = bs.onTunnelStatus?.((t) => {
      setTunnel(t)
      if (t.host) setSshHost((prev) => prev || t.host || '')
    })
    return () => {
      offTunnel?.()
    }
  }, [])

  useEffect(() => {
    const bs = bridge?.bootstrap
    if (!bs) return
    return bs.onProgress((step) => {
      if (activeOp === 'migrate') setMigStep(step)
      else setSshStep(step)
    })
  }, [activeOp])

  const isLocalMode = Boolean(pairing && pairMeta?.mode === 'local')
  const isRemoteMode = Boolean(pairing && !isLocalMode)
  const remoteHost = pairMeta?.host || tunnel?.host || sshHost.trim() || ''
  const hasLocalOrData =
    isLocalMode || Boolean(localStatus && (localStatus.state === 'running' || localStatus.hasExistingData))

  const restartLocalHub = async () => {
    if (!localHub || localBusy) return
    setLocalBusy(true); setLocalErr(null)
    const r = await localHub.restart()
    setLocalBusy(false)
    if (!r.ok) setLocalErr(r.error)
    else toast.success('本机主节点已重启')
  }

  const startLocalHub = async () => {
    if (!localHub || localBusy) return
    setLocalBusy(true); setLocalErr(null)
    const r = await localHub.startAndPair()
    setLocalBusy(false)
    if (!r.ok) setLocalErr(r.error)
  }

  // Migration preflight + execute
  const runMigratePreflight = async () => {
    const target = migHost.trim()
    if (!bridge?.bootstrap || !target) return
    setMigBusy(true); setMigErr(null); setMigBackupDir(null); setMigStep(null)
    const r = await bridge.bootstrap.preflight({ host: target })
    setMigBusy(false)
    if (r.ok) {
      setMigPreflight(r)
      setMigPreflightHost(target)
    } else {
      setMigPreflight(null)
      setMigPreflightHost('')
      setMigErr('error' in r ? r.error : '目标服务器预检失败')
    }
  }

  const migPreflightValid = migPreflight !== null && migPreflightHost === migHost.trim()
  const migChecks = migPreflightValid
    ? [
        { label: `Linux 系统（${migPreflight.os}）`, ok: migPreflight.os.toLowerCase().includes('linux') },
        { label: `Node ≥ 24（${migPreflight.node ?? '未安装'}）`, ok: (migPreflight.nodeMajor ?? 0) >= 24 },
        { label: 'sudo 免密权限', ok: migPreflight.sudo },
        { label: 'systemd 服务管理', ok: migPreflight.systemd },
        { label: `无已有主节点实例（${migPreflight.data}）`, ok: migPreflight.data === 'absent' },
      ]
    : []
  const migReady = migChecks.length > 0 && migChecks.every((c) => c.ok)

  const runMigrateLocal = async () => {
    const target = migHost.trim()
    if (!migrateLocalFn || !target || !migReady || migBusy) return
    setActiveOp('migrate')
    setMigBusy(true); setMigErr(null); setMigBackupDir(null); setMigStep('stop_local')
    const r = await migrateLocalFn({ host: target })
    setMigBusy(false)
    setActiveOp(null)
    if (!r.ok) {
      setMigErr(r.error)
      return
    }
    setMigStep('connecting')
    setMigBackupDir(r.backupDir)
    void localHub?.status().then(setLocalStatus).catch(() => {})
    void bridge?.bootstrap?.tunnelStatus().then(setTunnel).catch(() => {})
  }

  // Secondary VPS operations
  const runPreflight = async () => {
    if (!bridge?.bootstrap || !sshHost.trim()) return
    setActiveOp('secondary')
    setSshBusy(true); setSshErr(null)
    const r = await bridge.bootstrap.preflight({ host: sshHost.trim() })
    setSshBusy(false); setActiveOp(null)
    if (r.ok) setPreflight(r)
    else setSshErr('error' in r ? r.error : '检查失败')
  }

  const connectExisting = async () => {
    if (!bridge?.bootstrap || !sshHost.trim()) return
    setActiveOp('secondary')
    setSshBusy(true); setSshErr(null); setSshStep(null)
    const r = await bridge.bootstrap.connectExisting({ host: sshHost.trim() })
    setSshBusy(false); setActiveOp(null)
    if (!r.ok) setSshErr(r.error)
    else toast.success('已建立回环隧道并接管远端主节点')
  }

  const runProvision = async () => {
    if (!bridge?.bootstrap || !sshHost.trim()) return
    if (!isValidProvisionConfirm(provisionConfirm)) {
      setSshErr(`请准确输入确认口令：${PROVISION_CONFIRM_PHRASE}`)
      return
    }
    setProvisionOpen(false)
    setActiveOp('secondary')
    setSshBusy(true); setSshErr(null); setSshStep('clone')
    const r = await bridge.bootstrap.provision({ host: sshHost.trim() }, provisionConfirm.trim())
    setSshBusy(false); setActiveOp(null)
    if (!r.ok) {
      setSshErr(r.error)
      return
    }
    setProvisionConfirm('')
    toast.success('全新 VPS 已安装主节点、建立回环隧道并完成本机配对')
    void bridge.bootstrap.tunnelStatus().then(setTunnel).catch(() => {})
    void bridge.bootstrap.preflight({ host: sshHost.trim() }).then((p) => {
      if (p.ok) setPreflight(p)
    }).catch(() => {})
  }

  const runUpgrade = async (hostOverride?: string) => {
    const target = (hostOverride ?? sshHost).trim()
    if (!bridge?.bootstrap?.upgrade || !target) return
    setActiveOp('secondary')
    setSshBusy(true); setSshErr(null); setSshStep('hub')
    const r = await bridge.bootstrap.upgrade({ host: target })
    setSshBusy(false); setActiveOp(null)
    if (!r.ok) {
      setSshErr(r.error)
      return
    }
    toast.success('远端主节点已拉取最新代码并重启服务')
    void bridge.bootstrap.preflight({ host: target }).then((p) => {
      if (p.ok) setPreflight(p)
    }).catch(() => {})
  }

  const runRestart = async (hostOverride?: string) => {
    const target = (hostOverride ?? sshHost).trim()
    if (!bridge?.bootstrap?.restart || !target) return
    setActiveOp('secondary')
    setSshBusy(true); setSshErr(null); setSshStep('hub')
    const r = await bridge.bootstrap.restart({ host: target })
    setSshBusy(false); setActiveOp(null)
    if (!r.ok) {
      setSshErr(r.error)
      return
    }
    toast.success('远端主节点服务已重启')
    void bridge.bootstrap.preflight({ host: target }).then((p) => {
      if (p.ok) setPreflight(p)
    }).catch(() => {})
  }

  const doPair = async () => {
    if (!pairInput.trim()) return
    setPairErr(null)
    const r = await pair(pairInput.trim(), devName)
    if (!r.ok) setPairErr(r.error)
    else setPairInput('')
  }

  const localBadge = localStateLabel(localStatus?.state, localStatus?.managedBy)
  const activeMigIdx = migStep ? MIGRATE_STEPS.findIndex((s) => s.id === migStep) : -1

  return (
    <div className="flex flex-col gap-6">
      <SettingsPageHeader
        title="主节点与常驻迁移"
        description="本机开箱模式管理、一键迁移至 VPS 7×24 常驻或接管已有服务器。"
      />

      {/* 1. Current Run Mode Card */}
      <SettingsSection title="当前运行形态">
        {isLocalMode ? (
          <div data-testid="hub-mode-card">
            <SettingsRow
              icon="server"
              title="本机运行（开箱模式）"
              badge={
                <div className="flex items-center gap-1.5 flex-wrap">
                  <StatusPill tone={localBadge.tone} dot>{localBadge.label}</StatusPill>
                  <StatusPill tone="accent">本地回环 Noise NK</StatusPill>
                  {hubMeta ? (
                    <StatusPill tone="neutral"><span className="font-mono">Hub {hubMeta.hub_sha.slice(0, 7)}</span></StatusPill>
                  ) : null}
                </div>
              }
              description="仅在这台电脑开机且打开 UnTread 时在线；随时可用下方一键迁移升级为 Linux VPS 7×24 常驻。"
              control={
                <div className="flex items-center gap-1.5">
                  {localHub ? (
                    <button
                      type="button"
                      disabled={localBusy}
                      onClick={() => void restartLocalHub()}
                      className="ut-btn-sec px-2.5 py-1.5 text-xs"
                    >
                      {localBusy ? '重启中…' : '重启本机主节点'}
                    </button>
                  ) : null}
                  {confirmUnpair ? (
                    <div className="ut-reveal flex items-center gap-1.5">
                      <span className="text-xs text-[var(--status-danger)]">确认解除配对？</span>
                      <button
                        type="button"
                        data-testid="unpair-confirm-btn"
                        onClick={() => {
                          setConfirmUnpair(false)
                          void unpair()
                        }}
                        className="px-2.5 py-1 rounded-[var(--r-btn)] bg-[var(--status-danger)] text-white text-xs font-medium"
                      >
                        确认
                      </button>
                      <button
                        type="button"
                        onClick={() => setConfirmUnpair(false)}
                        className="ut-btn-ghost px-2 py-1 text-xs"
                      >
                        取消
                      </button>
                    </div>
                  ) : (
                    <button
                      type="button"
                      data-testid="unpair-btn"
                      onClick={() => setConfirmUnpair(true)}
                      className="ut-btn-ghost px-2.5 py-1.5 text-xs text-[var(--status-danger)]"
                    >
                      解除配对
                    </button>
                  )}
                </div>
              }
            >
              <div className="p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/75 text-xs grid grid-cols-1 sm:grid-cols-2 gap-2 text-[var(--ink-secondary)]">
                <div className="min-w-0">
                  <span className="text-[var(--ink-tertiary)]">本机数据目录：</span>
                  <span className="font-mono text-xs break-all text-[var(--ink-primary)]">
                    {localStatus?.dataDir || '—'}
                  </span>
                </div>
                <div>
                  <span className="text-[var(--ink-tertiary)]">回环端口：</span>
                  <span className="font-mono text-xs ut-num text-[var(--ink-primary)]">
                    {localStatus?.port ? `127.0.0.1:${localStatus.port}` : pairing?.relay || '—'}
                  </span>
                </div>
              </div>
              {localErr ? <div className="mt-2 text-xs text-[var(--status-danger)]">{localErr}</div> : null}
              {localStatus && localStatus.migratedBackups.length > 0 ? (
                <div className="mt-2.5 p-2.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--ink-secondary)]">
                  <div className="font-medium text-[var(--ink-primary)] mb-1">历史迁移只读备份</div>
                  <div className="flex flex-col gap-0.5 font-mono text-xs text-[var(--ink-tertiary)]">
                    {localStatus.migratedBackups.map((b) => (
                      <span key={b} className="break-all">{b}</span>
                    ))}
                  </div>
                </div>
              ) : null}
            </SettingsRow>
          </div>
        ) : isRemoteMode && pairing ? (
          <div data-testid="hub-mode-card">
            <SettingsRow
              icon="shield"
              title="VPS 常驻（7×24 在线）"
              badge={
                <div className="flex items-center gap-1.5 flex-wrap">
                  <StatusPill tone="ok" dot>Noise NK</StatusPill>
                  {remoteHost ? <StatusPill tone="accent"><span className="font-mono">{remoteHost}</span></StatusPill> : null}
                  {hubMeta ? (
                    <StatusPill tone="neutral"><span className="font-mono">Hub {hubMeta.hub_sha.slice(0, 7)}</span></StatusPill>
                  ) : null}
                  {tunnel ? (
                    <StatusPill tone={tunnel.state === 'up' ? 'ok' : tunnel.state === 'error' ? 'danger' : 'neutral'} dot>
                      隧道：{tunnel.state}{tunnel.localPort ? ` :${tunnel.localPort}` : ''}
                    </StatusPill>
                  ) : null}
                </div>
              }
              description={
                <div className="flex flex-col gap-0.5">
                  <span className="font-mono break-all">device: {pairing.device_id} · relay: {pairing.relay}</span>
                  <span className="text-xs text-[var(--ink-tertiary)]">
                    解除配对后可回到首屏直接启动本机开箱模式，或重新配对其他主节点。
                  </span>
                </div>
              }
              control={
                <div className="flex flex-wrap items-center gap-1.5">
                  {bridge?.bootstrap?.upgrade && remoteHost ? (
                    <button
                      type="button"
                      disabled={sshBusy}
                      onClick={() => void runUpgrade(remoteHost)}
                      className="ut-btn-sec px-2.5 py-1.5 text-xs"
                    >
                      升级远端主节点
                    </button>
                  ) : null}
                  {bridge?.bootstrap?.restart && remoteHost ? (
                    <button
                      type="button"
                      disabled={sshBusy}
                      onClick={() => void runRestart(remoteHost)}
                      className="ut-btn-sec px-2.5 py-1.5 text-xs"
                    >
                      重启远端主节点
                    </button>
                  ) : null}
                  {confirmUnpair ? (
                    <div className="ut-reveal flex items-center gap-1.5">
                      <span className="text-xs text-[var(--status-danger)]">确认解除配对？</span>
                      <button
                        type="button"
                        data-testid="unpair-confirm-btn"
                        onClick={() => {
                          setConfirmUnpair(false)
                          void unpair()
                        }}
                        className="px-2.5 py-1 rounded-[var(--r-btn)] bg-[var(--status-danger)] text-white text-xs font-medium"
                      >
                        确认
                      </button>
                      <button
                        type="button"
                        onClick={() => setConfirmUnpair(false)}
                        className="ut-btn-ghost px-2 py-1 text-xs"
                      >
                        取消
                      </button>
                    </div>
                  ) : (
                    <button
                      type="button"
                      data-testid="unpair-btn"
                      onClick={() => setConfirmUnpair(true)}
                      className="ut-btn-ghost px-2.5 py-1.5 text-xs text-[var(--status-danger)]"
                    >
                      解除配对
                    </button>
                  )}
                </div>
              }
            >
              {sshErr ? <div className="text-xs text-[var(--status-danger)]">{sshErr}</div> : null}
              {localStatus && localStatus.migratedBackups.length > 0 ? (
                <div className="mt-2 p-2.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/55 text-xs text-[var(--ink-secondary)]">
                  <div className="font-medium text-[var(--ink-primary)] mb-1">本机只读迁移备份</div>
                  <div className="flex flex-col gap-0.5 font-mono text-xs text-[var(--ink-tertiary)]">
                    {localStatus.migratedBackups.map((b) => (
                      <span key={b} className="break-all">{b}</span>
                    ))}
                  </div>
                </div>
              ) : null}
            </SettingsRow>
          </div>
        ) : (
          <div data-testid="hub-mode-card" className="divide-y divide-[var(--border-subtle)]">
            {localHub ? (
              <SettingsRow
                icon="play"
                title="在本机直接开始（开箱模式）"
                badge={<StatusPill tone="accent">免服务器</StatusPill>}
                description="在本机启动本地主节点与 SQLite，填好模型 Key 即可开聊，后续可一键迁移到 VPS。"
                control={
                  <button
                    type="button"
                    disabled={localBusy}
                    onClick={() => void startLocalHub()}
                    className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium"
                  >
                    {localBusy
                      ? '启动中…'
                      : localStatus?.hasExistingData
                        ? '继续使用本机主节点'
                        : '立即在本机开始'}
                  </button>
                }
              >
                {localErr ? <div className="text-xs text-[var(--status-danger)]">{localErr}</div> : null}
              </SettingsRow>
            ) : null}
            <div className="p-4 flex flex-col gap-3">
              <div className="text-xs font-medium text-[var(--ink-secondary)]">或粘贴已有主节点的配对码</div>
              <div className="flex flex-wrap gap-2">
                <input
                  type="text"
                  value={pairInput}
                  onChange={(e) => setPairInput(e.target.value)}
                  placeholder="粘贴 untread://pair#v1.… 或 v1.…"
                  className="flex-1 min-w-[240px] px-3 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] font-mono text-xs focus:outline-none focus:border-[var(--accent)]"
                />
                <input
                  type="text"
                  value={devName}
                  onChange={(e) => setDevName(e.target.value)}
                  className="w-36 px-3 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs"
                />
                <button type="button" onClick={() => void doPair()} className="ut-btn-primary px-4 py-1.5 text-xs font-medium">
                  配对
                </button>
              </div>
              {pairErr ? <div className="text-xs text-[var(--status-danger)]">{pairErr}</div> : null}
            </div>
          </div>
        )}
      </SettingsSection>

      {/* 2. Featured Local → VPS 7×24 One-Click Migration Wizard */}
      {bridge?.bootstrap && hasLocalOrData ? (
        <div data-testid="migrate-vps-section">
          <SettingsSection
            title="一键迁移到 VPS 7×24 常驻"
            description="把本机全部对话、记忆、惯性记录、模型配置与密钥原封不动迁到 Linux VPS，自动接管当前配对，本机保留只读备份目录。"
          >
            <SettingsRow
              icon="globe"
              title="目标 Linux 服务器（SSH 别名）"
              badge={<StatusPill tone="accent">无损迁徙 · 保留本机只读备份</StatusPill>}
              control={
                <div className="flex flex-wrap items-center gap-1.5">
                  <button
                    type="button"
                    data-testid="migrate-preflight-btn"
                    disabled={migBusy || !migHost.trim()}
                    onClick={() => void runMigratePreflight()}
                    className="ut-btn-sec px-2.5 py-1.5 text-xs"
                  >
                    {migBusy && !migStep ? '预检中…' : '预检目标服务器'}
                  </button>
                  <button
                    type="button"
                    data-testid="migrate-start-btn"
                    disabled={migBusy || !migReady || !migrateLocalFn}
                    onClick={() => void runMigrateLocal()}
                    className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium disabled:opacity-45"
                  >
                    {migBusy && migStep ? '正在迁移…' : '一键迁移到 VPS 常驻'}
                  </button>
                </div>
              }
            >
              <input
                type="text"
                data-testid="migrate-ssh-host"
                value={migHost}
                onChange={(e) => setMigHost(e.target.value)}
                placeholder="例如 my-vps 或 ubuntu@your-server（读取 ~/.ssh/config）"
                className="w-full px-3 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] font-mono text-xs focus:outline-none focus:border-[var(--accent)]"
              />

              {/* Preflight Checklist */}
              {migPreflightValid ? (
                <div
                  data-testid="migrate-preflight-checklist"
                  className="mt-2.5 p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/80 border border-[var(--border-subtle)] flex flex-col gap-2"
                >
                  <div className="flex items-center justify-between gap-2 text-xs">
                    <span className="font-medium text-[var(--ink-primary)]">目标服务器预检清单</span>
                    <StatusPill tone={migReady ? 'ok' : 'danger'} dot>
                      {migReady ? '全部通过，可一键迁移' : '存在未满足项'}
                    </StatusPill>
                  </div>
                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-1.5 text-xs">
                    {migChecks.map((item) => (
                      <div key={item.label} className="flex items-center gap-1.5">
                        <span
                          className={[
                            'inline-flex items-center justify-center w-4 h-4 rounded-full text-xs font-bold shrink-0',
                            item.ok
                              ? 'bg-[var(--status-ok-bg)] text-[var(--status-ok)]'
                              : 'bg-[var(--status-danger-bg)] text-[var(--status-danger)]',
                          ].join(' ')}
                        >
                          {item.ok ? '✓' : '✕'}
                        </span>
                        <span className={item.ok ? 'text-[var(--ink-secondary)]' : 'text-[var(--status-danger)]'}>
                          {item.label}
                        </span>
                      </div>
                    ))}
                  </div>
                  {migPreflight.data !== 'absent' ? (
                    <div className="text-xs text-[var(--status-danger)] pt-1 border-t border-[var(--border-subtle)]">
                      目标服务器已存在主节点实例（{migPreflight.data}），为防覆盖不能直接迁移；如需接管已有服务器请使用下方「接管已有 VPS 主节点」。
                    </div>
                  ) : null}
                </div>
              ) : null}

              {/* Migration Progress Stepper */}
              {migStep ? (
                <div
                  data-testid="migrate-progress"
                  className="mt-2.5 p-3 rounded-[var(--r-inset)] border border-[var(--accent)]/25 bg-[var(--accent-soft)]/30 flex flex-col gap-2"
                >
                  <div className="flex items-center justify-between text-xs">
                    <span className="font-medium text-[var(--accent)]">
                      当前阶段：{MIGRATE_STEPS.find((s) => s.id === migStep)?.label ?? migStep}
                    </span>
                    <span className="ut-num text-xs text-[var(--ink-tertiary)]">
                      {Math.max(1, activeMigIdx + 1)} / {MIGRATE_STEPS.length}
                    </span>
                  </div>
                  <div className="flex flex-wrap items-center gap-1">
                    {MIGRATE_STEPS.map((st, idx) => {
                      const done = activeMigIdx >= 0 && idx < activeMigIdx
                      const current = st.id === migStep
                      return (
                        <span
                          key={st.id}
                          className={[
                            'px-2 py-0.5 rounded-[var(--r-pill)] text-xs border',
                            current
                              ? 'bg-[var(--accent-soft)] border-[var(--accent)]/40 text-[var(--accent)] font-semibold'
                              : done
                                ? 'bg-[var(--status-ok-bg)] border-transparent text-[var(--status-ok)]'
                                : 'bg-[var(--bg-surface)] border-transparent text-[var(--ink-tertiary)]',
                          ].join(' ')}
                        >
                          {st.label}
                        </span>
                      )
                    })}
                  </div>
                </div>
              ) : null}

              {migBackupDir ? (
                <div
                  data-testid="migrate-success"
                  className="mt-2.5 p-3 rounded-[var(--r-inset)] bg-[var(--status-ok-bg)] border border-[var(--status-ok)]/25 text-xs text-[var(--status-ok)] flex flex-col gap-1"
                >
                  <div className="font-medium">已成功迁移到 VPS 常驻并无缝接管当前配对！</div>
                  <div className="text-xs text-[var(--ink-secondary)]">
                    本机原数据已保留为只读备份目录：<span className="font-mono break-all text-[var(--ink-primary)]">{migBackupDir}</span>
                  </div>
                </div>
              ) : null}

              {migErr ? (
                <div className="mt-2.5 px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)]">
                  {migErr}
                </div>
              ) : null}
            </SettingsRow>
          </SettingsSection>
        </div>
      ) : null}

      {/* 3. Secondary VPS Management: Takeover Existing VPS or Provision Empty VPS */}
      {bridge?.bootstrap ? (
        <SettingsSection
          title="接管已有 VPS 主节点 / 全新安装空 VPS"
          description="用于接管已经运行 UnTread 的服务器、在空 VPS 从零新建实例，或手动升级重启远端主节点。"
          actions={
            hasLocalOrData ? (
              <button
                type="button"
                onClick={() => setSecondaryVpsOpen((v) => !v)}
                className="ut-btn-ghost px-2.5 py-1 text-xs inline-flex items-center gap-1"
              >
                <span>{secondaryVpsOpen ? '收起' : '展开高级选项'}</span>
                <Icon name={secondaryVpsOpen ? 'chevronDown' : 'chevron'} size={12} />
              </button>
            ) : undefined
          }
        >
          {!hasLocalOrData || secondaryVpsOpen ? (
            <SettingsRow
              title="SSH 目标主机"
              badge={
                tunnel ? (
                  <StatusPill tone={tunnel.state === 'up' ? 'ok' : tunnel.state === 'error' ? 'danger' : 'neutral'} dot>
                    隧道：{tunnel.state}{tunnel.localPort ? ` :${tunnel.localPort}` : ''}
                  </StatusPill>
                ) : null
              }
              control={
                <div className="flex flex-wrap items-center gap-1.5">
                  <button type="button" disabled={sshBusy || !sshHost.trim()} onClick={() => void runPreflight()} className="ut-btn-sec px-2.5 py-1.5 text-xs">
                    环境预检
                  </button>
                  <button type="button" disabled={sshBusy || !sshHost.trim()} onClick={() => void connectExisting()} className="ut-btn-primary px-3 py-1.5 text-xs font-medium">
                    接管已有主节点
                  </button>
                  <button
                    type="button"
                    disabled={sshBusy || !sshHost.trim()}
                    onClick={() => { setProvisionConfirm(''); setSshErr(null); setProvisionOpen(true) }}
                    className="ut-btn-sec px-2.5 py-1.5 text-xs"
                  >
                    空 VPS 从零新建
                  </button>
                  {bridge.bootstrap.upgrade ? (
                    <button type="button" disabled={sshBusy || !sshHost.trim()} onClick={() => void runUpgrade()} className="ut-btn-sec px-2.5 py-1.5 text-xs">
                      升级主节点
                    </button>
                  ) : null}
                  {bridge.bootstrap.restart ? (
                    <button type="button" disabled={sshBusy || !sshHost.trim()} onClick={() => void runRestart()} className="ut-btn-sec px-2.5 py-1.5 text-xs">
                      重启主节点
                    </button>
                  ) : null}
                </div>
              }
            >
              <input
                type="text"
                value={sshHost}
                onChange={(e) => setSshHost(e.target.value)}
                placeholder="例如 ubuntu@my-vps 或 ~/.ssh/config 别名"
                className="w-full px-3 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] font-mono text-xs focus:outline-none focus:border-[var(--accent)]"
              />
              {sshStep ? (
                <div className="mt-2.5 flex flex-col gap-1.5">
                  <div className="text-xs text-[var(--accent)]">当前阶段：{sshStep}</div>
                  <div className="flex flex-wrap items-center gap-1">
                    {PROVISION_STEPS.map((st, idx) => {
                      const activeIdx = PROVISION_STEPS.indexOf(sshStep as (typeof PROVISION_STEPS)[number])
                      const done = activeIdx >= 0 && idx < activeIdx
                      const current = st === sshStep
                      return (
                        <span
                          key={st}
                          className={[
                            'px-2 py-0.5 rounded-[var(--r-pill)] text-xs font-mono border',
                            current
                              ? 'bg-[var(--accent-soft)] border-[var(--accent)]/40 text-[var(--accent)] font-semibold'
                              : done
                                ? 'bg-[var(--status-ok-bg)] border-transparent text-[var(--status-ok)]'
                                : 'bg-[var(--bg-subtle)] border-transparent text-[var(--ink-tertiary)]',
                          ].join(' ')}
                        >
                          {st}
                        </span>
                      )
                    })}
                  </div>
                </div>
              ) : null}
              {sshErr ? <div className="mt-2 text-xs text-[var(--status-danger)]">{sshErr}</div> : null}
              {preflight ? (
                <div className="mt-2 p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)] text-xs flex flex-wrap gap-3 text-[var(--ink-secondary)]">
                  <span>OS: {preflight.os}</span>
                  <span>Node: {preflight.node ?? '未装'}</span>
                  <span>Hub: {preflight.hubActive ? '运行中' : '未运行'}</span>
                  <span>Relay: {preflight.relayActive ? '运行中' : '未运行'}</span>
                  <span>数据目录: {preflight.data}</span>
                </div>
              ) : null}
            </SettingsRow>
          ) : (
            <div className="px-4 py-3 text-xs text-[var(--ink-tertiary)]">
              当前处于本机开箱模式；如需接管其他已有 VPS 或在空服务器新建全新实例，点击右上角「展开高级选项」。
            </div>
          )}
        </SettingsSection>
      ) : null}

      {/* 4. Connected Execution Nodes */}
      {nodes.length > 0 ? (
        <SettingsSection title={`执行节点（${nodes.length}）`} description="主动连上主节点的干活机器（运行 Antigravity / Claude Code / Codex / Pi 等执行器）。">
          {nodes.map((r) => {
            const n = r.data
            const agents = agentsOf(n)
            const probes = agentProbesOf(n)
            const unavailable = probes.filter((p) => !p.available && p.reason)
            return (
              <SettingsRow
                key={n.id}
                icon="terminal"
                title={n.name}
                badge={
                  <StatusPill tone={n.status === 'online' ? 'ok' : 'neutral'} dot>
                    {nodeStatusText(n.status)}
                  </StatusPill>
                }
                description={
                  <span>
                    {n.os || n.platform || 'host'} · 运行中任务 {n.running}
                    {agents.length ? ` · 就绪执行器 ${agents.length} 个` : ' · 暂无就绪执行器'}
                  </span>
                }
                control={<span className="font-mono text-xs text-[var(--ink-tertiary)]">{n.version || ''}</span>}
              >
                {probes.length > 0 ? (
                  <div className="flex flex-col gap-2" data-testid={`node-probes-${n.id}`}>
                    <div className="flex flex-wrap gap-1.5">
                      {probes.map((p) => (
                        <span
                          key={p.kind}
                          title={p.reason ?? p.bin ?? undefined}
                          className={`inline-flex items-center gap-1 px-2 py-0.5 rounded-[var(--r-micro)] border text-xs font-mono ${
                            p.available
                              ? 'border-[var(--status-ok)]/30 bg-[var(--status-online-bg)]/60 text-[var(--ink-primary)]'
                              : 'border-[var(--border-subtle)] bg-[var(--bg-subtle)]/70 text-[var(--ink-tertiary)]'
                          }`}
                        >
                          <span
                            className={`w-1.5 h-1.5 rounded-full ${
                              p.available ? 'bg-[var(--status-ok)]' : 'bg-[var(--status-warn)]'
                            }`}
                          />
                          <span>{p.kind}</span>
                          {p.version ? (
                            <span className="text-xs opacity-75">
                              {/^\d/.test(p.version) ? `v${p.version}` : p.version}
                            </span>
                          ) : null}
                          {p.offline ? <span className="font-sans text-xs text-[var(--accent)]">· 镜头</span> : null}
                          {!p.available ? <span className="font-sans text-xs text-[var(--status-warn)]">未就绪</span> : null}
                        </span>
                      ))}
                    </div>
                    {unavailable.length > 0 ? (
                      <div className="p-2.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/65 border border-[var(--border-subtle)] flex flex-col gap-1 text-xs text-[var(--ink-secondary)]">
                        {unavailable.map((p) => (
                          <div key={p.kind} className="leading-relaxed">
                            <span className="font-mono font-medium text-[var(--ink-primary)]">{p.kind}</span>
                            <span className="text-[var(--ink-tertiary)]">：</span>
                            <span>{p.reason}</span>
                          </div>
                        ))}
                      </div>
                    ) : null}
                  </div>
                ) : null}
              </SettingsRow>
            )
          })}
        </SettingsSection>
      ) : null}

      {/* 5. 加一台: a pairing code for another of my devices (电脑 / 手机) */}
      {pairing ? <AddDeviceSection /> : null}

      {/* 6. Paired Client Devices */}
      {devices.length > 0 ? (
        <SettingsSection title={`已授权设备（${devices.length}）`}>
          {devices.map((r) => {
            const d = r.data
            const isMe = pairing?.device_id === d.id
            return (
              <SettingsRow
                key={d.id}
                icon="shield"
                title={d.name}
                badge={
                  <div className="flex items-center gap-1.5">
                    {isMe ? <StatusPill tone="accent">本机</StatusPill> : null}
                    <StatusPill tone="neutral">{d.role} · {d.platform ?? 'unknown'}</StatusPill>
                  </div>
                }
                description={`最近活跃 ${fmtTime(d.last_seen)}${d.last_ip_masked ? ` · ${d.last_ip_masked}` : ''}`}
                control={
                  !isMe && !d.removed_at ? (
                    confirmRevokeId === d.id ? (
                      <div className="ut-reveal flex items-center gap-1.5">
                        <span className="text-xs text-[var(--status-danger)]">确认吊销？</span>
                        <button
                          type="button"
                          data-testid={`revoke-device-confirm-${d.id}`}
                          onClick={() => {
                            setConfirmRevokeId(null)
                            void actions.removeDevice(d.id).then((res) => {
                              if (res.ok) toast.message(`已吊销设备「${d.name}」`)
                            })
                          }}
                          className="px-2.5 py-1 rounded-[var(--r-btn)] bg-[var(--status-danger)] text-white text-xs font-medium"
                        >
                          确认
                        </button>
                        <button
                          type="button"
                          onClick={() => setConfirmRevokeId(null)}
                          className="ut-btn-ghost px-2 py-1 text-xs"
                        >
                          取消
                        </button>
                      </div>
                    ) : (
                      <button
                        type="button"
                        data-testid={`revoke-device-${d.id}`}
                        onClick={() => setConfirmRevokeId(d.id)}
                        className="ut-btn-ghost px-2.5 py-1 text-xs text-[var(--status-danger)]"
                      >
                        吊销
                      </button>
                    )
                  ) : null
                }
              />
            )
          })}
        </SettingsSection>
      ) : null}

      <ModalSheet
        open={provisionOpen}
        onClose={() => setProvisionOpen(false)}
        title="确认在空 VPS 上全新安装 UnTread"
        subtitle={`将在 ${sshHost.trim() || '目标主机'} 安装 systemd 服务、Relay 与空主节点数据目录，并自动与本机完成配对。`}
      >
        <div className="flex flex-col gap-3">
          {preflight?.data === 'present' ? (
            <div className="px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)]">
              预检显示远端已有主节点数据（present），如果只是接管旧实例，请改用「接管已有主节点」以免误覆盖。
            </div>
          ) : null}
          <div className="text-xs text-[var(--ink-secondary)] leading-relaxed">
            为防止误操作，请手动输入以下确认口令：
            <div className="mt-1.5 px-2.5 py-1.5 rounded-[var(--r-inset)] bg-[var(--bg-subtle)] font-mono text-xs text-[var(--ink-primary)] select-all">
              {PROVISION_CONFIRM_PHRASE}
            </div>
          </div>
          <input
            type="text"
            value={provisionConfirm}
            onChange={(e) => setProvisionConfirm(e.target.value)}
            placeholder={PROVISION_CONFIRM_PHRASE}
            className="w-full px-3 py-1.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] font-mono text-xs focus:outline-none focus:border-[var(--accent)]"
          />
          <div className="flex items-center justify-end gap-2 pt-1">
            <button type="button" onClick={() => setProvisionOpen(false)} className="ut-btn-ghost px-3 py-1.5 text-xs">
              取消
            </button>
            <button
              type="button"
              disabled={!isValidProvisionConfirm(provisionConfirm) || sshBusy}
              onClick={() => void runProvision()}
              className="ut-btn-primary px-3.5 py-1.5 text-xs font-medium disabled:opacity-45"
            >
              确认安装并配对
            </button>
          </div>
        </div>
      </ModalSheet>
    </div>
  )
}

export const VpsSetupPane = DevicesPane
