import { useEffect, useState } from 'react'
import { actions } from '../../../conn/client.ts'
import { QrSvg } from '../../../components/QrSvg.tsx'
import { SettingsSection } from '../../../components/ui.tsx'
import { inviteBody, inviteOutcome, phoneReadiness, type AddDeviceKind } from '../../../lib/add-device.ts'
import { Icon } from '../../../lib/icons.tsx'
import { useHubGet } from '../../../lib/workbench.ts'

const KINDS: { id: AddDeviceKind; label: string }[] = [
  { id: 'desktop', label: '电脑' },
  { id: 'phone', label: '手机' },
]

/** Default & maximum on-screen QR/code retention window (10 minutes). */
const PAIRING_TTL_MS = 10 * 60_000
const PAIRING_TTL_SECONDS = Math.round(PAIRING_TTL_MS / 1000)

function resolvePairingExpiresAt(body: unknown, nowMs = Date.now()): number {
  const rec = body && typeof body === 'object' ? (body as Record<string, unknown>) : null
  const raw = typeof rec?.expires === 'number' && Number.isFinite(rec.expires) ? rec.expires : null
  if (raw !== null && raw > nowMs + 1000 && raw <= nowMs + 30 * 60_000) {
    return Math.min(raw, nowMs + PAIRING_TTL_MS)
  }
  return nowMs + PAIRING_TTL_MS
}

function formatPairingCountdown(totalSeconds: number): string {
  const clamped = Math.max(0, Math.floor(totalSeconds))
  const mm = String(Math.floor(clamped / 60)).padStart(2, '0')
  const ss = String(clamped % 60).padStart(2, '0')
  return `${mm}:${ss}`
}

/** 加一台: pick 电脑 or 手机, get a one-time pairing code + click-to-reveal QR code with 10-minute auto-expiry. */
export function AddDeviceSection() {
  const { data: status, error: statusErr } = useHubGet<unknown>('/api/v1/status')
  const phone = phoneReadiness(status)
  const [kind, setKind] = useState<AddDeviceKind>('desktop')
  const [busy, setBusy] = useState(false)
  const [code, setCode] = useState<string | null>(null)
  const [expiresAt, setExpiresAt] = useState<number | null>(null)
  const [secondsLeft, setSecondsLeft] = useState(0)
  const [qrVisible, setQrVisible] = useState(false)
  const [expiredNotice, setExpiredNotice] = useState(false)
  const [err, setErr] = useState<string | null>(null)
  const [copied, setCopied] = useState(false)

  useEffect(() => {
    if (!code || expiresAt === null) return
    const sync = () => {
      const left = Math.max(0, Math.ceil((expiresAt - Date.now()) / 1000))
      if (left <= 0) {
        setCode(null)
        setExpiresAt(null)
        setSecondsLeft(0)
        setQrVisible(false)
        setCopied(false)
        setExpiredNotice(true)
        return true
      }
      setSecondsLeft(left)
      return false
    }
    if (sync()) return
    const timer = window.setInterval(() => {
      if (sync()) window.clearInterval(timer)
    }, 1000)
    return () => window.clearInterval(timer)
  }, [code, expiresAt])

  const pick = (k: AddDeviceKind) => {
    setKind(k)
    setCode(null)
    setExpiresAt(null)
    setSecondsLeft(0)
    setQrVisible(false)
    setExpiredNotice(false)
    setCopied(false)
    setErr(null)
  }

  const create = async () => {
    setBusy(true)
    setErr(null)
    setCode(null)
    setExpiresAt(null)
    setSecondsLeft(0)
    setQrVisible(false)
    setExpiredNotice(false)
    setCopied(false)
    try {
      const r = await actions.invite(inviteBody(kind))
      if (!r.ok) {
        setErr(r.error || '生成配对码失败（请确认主节点已配置中继地址）')
        return
      }
      const out = inviteOutcome(kind, r.body)
      if ('code' in out) {
        const now = Date.now()
        const deadline = resolvePairingExpiresAt(r.body, now)
        setCode(out.code)
        setExpiresAt(deadline)
        setSecondsLeft(Math.max(1, Math.ceil((deadline - now) / 1000)))
      } else {
        setErr(out.error)
      }
    } finally {
      setBusy(false)
    }
  }

  const phoneOff = !phone.ok
  // if 手机 was picked and the hub then stops reporting the remote relay, fall back rather than offer a dead code
  const effective: AddDeviceKind = kind === 'phone' && phoneOff ? 'desktop' : kind
  const ttlProgressPct = Math.min(100, Math.max(0, (secondsLeft / PAIRING_TTL_SECONDS) * 100))
  const expiringSoon = secondsLeft > 0 && secondsLeft <= 60

  return (
    <SettingsSection title="加一台" description="给自己的另一台设备出一次性配对码，在那台设备上粘贴、扫码或打开链接。">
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

        {expiredNotice && !code ? (
          <div
            data-testid="add-device-expired"
            className="px-3 py-2 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/70 text-xs text-[var(--ink-secondary)] flex items-center gap-2"
          >
            <Icon name="clock" size={13} className="text-[var(--ink-tertiary)] shrink-0" />
            <span>一次性配对码与二维码已到期并自动清除，请按需重新生成。</span>
          </div>
        ) : null}

        {code ? (
          <div data-testid="add-device-code" className="p-3 rounded-[var(--r-inset)] bg-[var(--accent-soft)]/50 border border-[var(--accent)]/30 flex flex-col gap-2.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2 flex-wrap">
                <span className="text-xs font-semibold text-[var(--accent)]">
                  一次性{effective === 'phone' ? '手机' : '设备'}配对码（只在本人设备上用）
                </span>
                <span
                  data-testid="add-device-countdown"
                  className={`inline-flex items-center gap-1 px-2 py-0.5 rounded-full border text-xs font-mono ut-num ${
                    expiringSoon
                      ? 'bg-[var(--status-pending-bg)] border-[var(--status-warn)]/30 text-[var(--status-warn)]'
                      : 'bg-[var(--bg-surface)] border-[var(--border-subtle)] text-[var(--ink-secondary)]'
                  }`}
                >
                  <Icon name="clock" size={11} />
                  <span>{formatPairingCountdown(secondsLeft)} 后失效</span>
                </span>
              </div>
              <div className="flex items-center gap-1.5 shrink-0">
                <button
                  type="button"
                  data-testid="add-device-qr-toggle"
                  aria-expanded={qrVisible}
                  onClick={() => setQrVisible((v) => !v)}
                  className="ut-btn-sec px-2 py-0.5 text-xs"
                >
                  {qrVisible ? '隐藏二维码' : '显示二维码'}
                </button>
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
            </div>

            <div className="font-mono text-xs break-all select-text text-[var(--ink-primary)]">{code}</div>

            {qrVisible ? (
              <div
                data-testid="add-device-qr-card"
                className="ut-reveal p-3.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] flex flex-col sm:flex-row items-center gap-4"
              >
                <QrSvg
                  value={code}
                  size={176}
                  label={effective === 'phone' ? '手机配对二维码' : '设备配对二维码'}
                />
                <div className="flex-1 min-w-0 flex flex-col gap-2 text-xs">
                  <div className="font-medium text-[var(--ink-primary)]">
                    使用本人{effective === 'phone' ? '手机' : '设备'}扫描配对
                  </div>
                  <p className="text-[var(--ink-secondary)] leading-relaxed">
                    配对码等同一次性密钥，请勿截图转发给他人。10 分钟倒计时归零后会自动隐藏并清空当前配对码与二维码。
                  </p>
                  <div className="flex flex-col gap-1 pt-0.5">
                    <div className="flex items-center justify-between text-xs text-[var(--ink-tertiary)] font-mono ut-num">
                      <span>有效倒计时</span>
                      <span className={expiringSoon ? 'text-[var(--status-warn)] font-medium' : ''}>
                        {formatPairingCountdown(secondsLeft)}
                      </span>
                    </div>
                    <div className="h-1.5 w-full rounded-full bg-[var(--bg-track)] overflow-hidden">
                      <div
                        className={`h-full rounded-full transition-[width] duration-500 ${
                          expiringSoon ? 'bg-[var(--status-warn)]' : 'bg-[var(--accent)]'
                        }`}
                        style={{ width: `${ttlProgressPct}%` }}
                      />
                    </div>
                  </div>
                </div>
              </div>
            ) : null}
          </div>
        ) : null}
      </div>
    </SettingsSection>
  )
}

