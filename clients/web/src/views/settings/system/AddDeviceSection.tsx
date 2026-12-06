import { useState } from 'react'
import { actions } from '../../../conn/client.ts'
import { SettingsSection } from '../../../components/ui.tsx'
import { inviteBody, inviteOutcome, phoneReadiness, type AddDeviceKind } from '../../../lib/add-device.ts'
import { useHubGet } from '../../../lib/workbench.ts'

const KINDS: { id: AddDeviceKind; label: string }[] = [
  { id: 'desktop', label: '电脑' },
  { id: 'phone', label: '手机' },
]

/** 加一台: pick 电脑 or 手机, get a one-time pairing code for it. 手机 needs the hub's remote relay (lib/add-device.ts). */
export function AddDeviceSection() {
  const { data: status, error: statusErr } = useHubGet<unknown>('/api/v1/status')
  const phone = phoneReadiness(status)
  const [kind, setKind] = useState<AddDeviceKind>('desktop')
  const [busy, setBusy] = useState(false)
  const [code, setCode] = useState<string | null>(null)
  const [err, setErr] = useState<string | null>(null)
  const [copied, setCopied] = useState(false)

  const pick = (k: AddDeviceKind) => {
    setKind(k)
    setCode(null)
    setErr(null)
  }

  const create = async () => {
    setBusy(true)
    setErr(null)
    setCode(null)
    try {
      const r = await actions.invite(inviteBody(kind))
      if (!r.ok) {
        setErr(r.error || '生成配对码失败（请确认主节点已配置中继地址）')
        return
      }
      const out = inviteOutcome(kind, r.body)
      if ('code' in out) setCode(out.code)
      else setErr(out.error)
    } finally {
      setBusy(false)
    }
  }

  const phoneOff = !phone.ok
  // if 手机 was picked and the hub then stops reporting the remote relay, fall back rather than offer a dead code
  const effective: AddDeviceKind = kind === 'phone' && phoneOff ? 'desktop' : kind

  return (
    <SettingsSection title="加一台" description="给自己的另一台设备出一次性配对码，在那台设备上粘贴或打开链接。">
      <div className="p-4 flex flex-col gap-3" data-testid="add-device">
        <div className="flex flex-wrap items-center gap-2">
          <div
            role="radiogroup"
            aria-label="设备类型"
            className="inline-flex items-center p-0.5 rounded-[var(--r-inset)] bg-[var(--bg-track)] border border-[var(--border-subtle)]"
          >
            {KINDS.map((k) => {
              const active = effective === k.id
              const disabled = k.id === 'phone' && phoneOff
              return (
                <button
                  key={k.id}
                  type="button"
                  role="radio"
                  aria-checked={active}
                  disabled={disabled}
                  aria-describedby={disabled ? 'add-device-phone-reason' : undefined}
                  data-testid={`add-device-kind-${k.id}`}
                  onClick={() => pick(k.id)}
                  className={`px-3 py-1.5 text-[13px] rounded-[6px] font-medium transition-colors ${
                    active
                      ? 'bg-[var(--bg-surface)] shadow-[var(--shadow-sm)] text-[var(--ink-primary)]'
                      : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
                  } disabled:opacity-45 disabled:cursor-not-allowed disabled:hover:text-[var(--ink-secondary)]`}
                >
                  {k.label}
                </button>
              )
            })}
          </div>
          <button
            type="button"
            data-testid="add-device-create"
            disabled={busy}
            onClick={() => void create()}
            className="ut-btn-primary px-3 py-1.5 text-xs font-medium"
          >
            {busy ? '生成中…' : effective === 'phone' ? '生成手机配对码' : '生成配对码'}
          </button>
        </div>

        {phoneOff ? (
          <div id="add-device-phone-reason" data-testid="add-device-phone-reason" className="text-xs text-[var(--ink-secondary)] leading-relaxed">
            <span className="font-medium text-[var(--ink-primary)]">手机：{phone.reason}。</span>
            {phone.detail}
            {statusErr ? `（没读到主的状态：${statusErr}）` : ''}
          </div>
        ) : effective === 'phone' && !phone.connected ? (
          <div data-testid="add-device-phone-offline" className="text-xs text-[var(--status-warn)] leading-relaxed">
            远端中继开着但现在没连上：码可以先出，连上之前手机配不上。
          </div>
        ) : null}

        {err ? (
          <div data-testid="add-device-error" className="px-3 py-2 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)]">
            {err}
          </div>
        ) : null}
        {code ? (
          <div data-testid="add-device-code" className="p-3 rounded-[var(--r-inset)] bg-[var(--accent-soft)]/50 border border-[var(--accent)]/30 flex flex-col gap-1.5">
            <div className="flex items-center justify-between gap-2">
              <div className="text-xs font-semibold text-[var(--accent)]">
                一次性{effective === 'phone' ? '手机' : '设备'}配对码（只在本人设备上用）
              </div>
              <button
                type="button"
                onClick={() => {
                  void navigator.clipboard?.writeText(code).then(() => {
                    setCopied(true)
                    window.setTimeout(() => setCopied(false), 1600)
                  })
                }}
                className="ut-btn-sec px-2 py-0.5 text-xs"
              >
                {copied ? '已复制' : '复制配对码'}
              </button>
            </div>
            <div className="font-mono text-xs break-all select-text text-[var(--ink-primary)]">{code}</div>
          </div>
        ) : null}
      </div>
    </SettingsSection>
  )
}
