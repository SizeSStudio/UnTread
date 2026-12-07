// Mac zero-terminal VPS setup wizard (W7 Beta, docs/tech/11):
// 1) Read-only preflight over system SSH (uses user's ~/.ssh/config & ssh-agent, never asks for passwords/keys)
// 2) One-click provision on empty Linux VPS (installs ut-hub quiet + loopback ut-relay + starts managed SSH tunnel + auto-pairs)
// 3) Or one-click reconnect to an already-installed ut-hub on the VPS
import { useEffect, useState } from 'react'
import { Pressable, ScrollView, Text, TextInput, View } from 'react-native'
import { useRouter } from 'expo-router'
import { bridge, type BootstrapPreflight, type BootstrapResult } from '../src/bridge.ts'
import { useConn } from '../src/conn/client.ts'
import { Icon } from '../src/ui/Icon'

const CONFIRM_PHRASE = 'INITIALIZE EMPTY UNTREAD INSTANCE'
const CONFIRM_PHRASE_LEGACY = 'INITIALIZE EMPTY SSBOT INSTANCE'
const isValidConfirm = (v: string) => v === CONFIRM_PHRASE || v === CONFIRM_PHRASE_LEGACY

const STEP_META: Record<string, { n: number; label: string }> = {
  clone: { n: 1, label: '拉取 UnTread 主分支代码…' },
  hub: { n: 2, label: '在 VPS 上静默安装并启动 ut-hub…' },
  relay: { n: 3, label: '安装本机回环中继（127.0.0.1:7840）…' },
  link: { n: 4, label: '生成中继令牌并打通回环连接…' },
  pair: { n: 5, label: '获取一次性配对码…' },
  tunnel: { n: 6, label: '在本机建立内建 SSH 加密隧道…' },
  connecting: { n: 7, label: '正在自动完成 Noise 加密配对并进入主界面…' },
}

function isPreflight(r: BootstrapResult | null): r is BootstrapPreflight {
  return Boolean(r && 'data' in r)
}

function StatusPill({ ok, label }: { ok: boolean; label: string }) {
  return (
    <View className={`flex-row items-center gap-1 px-2 py-0.5 rounded-full ${ok ? 'bg-success/15' : 'bg-muted'}`}>
      <View className={`w-1.5 h-1.5 rounded-full ${ok ? 'bg-success' : 'bg-muted-foreground/60'}`} />
      <Text className={`text-[11px] font-medium ${ok ? 'text-success' : 'text-muted-foreground'}`}>{label}</Text>
    </View>
  )
}

export default function Setup() {
  const router = useRouter()
  const connState = useConn()
  const [host, setHost] = useState('')
  const [confirm, setConfirm] = useState('')
  const [busy, setBusy] = useState(false)
  const [step, setStep] = useState<string | null>(null)
  const [check, setCheck] = useState<BootstrapResult | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)

  const bootstrap = bridge?.bootstrap

  useEffect(() => {
    if (connState.s === 'live') router.replace('/')
  }, [connState.s, router])

  useEffect(() => {
    if (!bootstrap) return
    return bootstrap.onProgress((s) => setStep(s))
  }, [bootstrap])

  if (!bootstrap) {
    return (
      <View testID="screen" className="flex-1 bg-background items-center justify-center p-6">
        <View className="w-full max-w-[440px] rounded-2xl border border-border bg-card p-6 gap-4">
          <Text className="text-foreground text-lg font-semibold">从零安装 VPS（SSH）</Text>
          <Text className="text-muted-foreground text-sm leading-6">图形化 SSH 首装只在 Mac 桌面客户端里可用。</Text>
          <Pressable onPress={() => router.replace('/pair')} className="self-start px-4 py-2 rounded-xl border border-border bg-card hover:bg-muted">
            <Text className="text-foreground text-sm font-medium">返回配对</Text>
          </Pressable>
        </View>
      </View>
    )
  }

  const runPreflight = async () => {
    const h = host.trim()
    if (!h) return
    setBusy(true)
    setActionError(null)
    setStep(null)
    try {
      setCheck(await bootstrap.preflight({ host: h }))
    } catch {
      setCheck({ ok: false, error: '预检调用失败' })
    } finally {
      setBusy(false)
    }
  }

  const runProvision = async () => {
    const h = host.trim()
    const c = confirm.trim()
    if (!h || !isValidConfirm(c)) return
    setBusy(true)
    setActionError(null)
    setStep('clone')
    try {
      const res = await bootstrap.provision({ host: h }, c)
      if (!res.ok) {
        setActionError(res.error)
        setBusy(false)
        setStep(null)
      }
    } catch {
      setActionError('一键安装流程异常中断')
      setBusy(false)
      setStep(null)
    }
  }

  const runConnectExisting = async () => {
    const h = host.trim()
    if (!h) return
    setBusy(true)
    setActionError(null)
    setStep('pair')
    try {
      const res = await bootstrap.connectExisting({ host: h })
      if (!res.ok) {
        setActionError(res.error)
        setBusy(false)
        setStep(null)
      }
    } catch {
      setActionError('自动建隧道与配对失败')
      setBusy(false)
      setStep(null)
    }
  }

  const pf = isPreflight(check) ? check : null
  const canProvision = Boolean(pf && pf.ok && pf.data === 'absent')
  const canReconnect = Boolean(pf && pf.data === 'hub_only' && pf.hubActive && pf.relayActive)
  const stepMeta = step ? STEP_META[step] : null

  return (
    <View testID="screen" className="flex-1 bg-background">
      <View className="mac-drag flex-row items-center gap-3 px-5 py-3 border-b border-border bg-background">
        <Text className="text-foreground text-[15px] font-semibold tracking-tight flex-1">图形化首装 VPS（Beta）</Text>
        <Pressable disabled={busy} onPress={() => router.replace('/pair')} className="mac-no-drag px-3 py-1.5 rounded-lg border border-border bg-card hover:bg-muted">
          <Text className="text-foreground text-xs font-medium">改用配对码</Text>
        </Pressable>
      </View>

      <ScrollView className="flex-1" contentContainerClassName="px-6 py-8">
        <View className="w-full max-w-[580px] self-center gap-5">
          {/* Intro banner */}
          <View className="rounded-2xl border border-border bg-card p-5 gap-2.5">
            <View className="flex-row items-center gap-2.5">
              <View className="w-8 h-8 rounded-xl bg-accent/15 items-center justify-center">
                <View className="text-accent"><Icon name="server" size={16} /></View>
              </View>
              <View className="flex-1">
                <Text className="text-foreground text-[15px] font-semibold">零终端全图形化部署与连接</Text>
                <Text className="text-muted-foreground text-xs">复用本机 ~/.ssh/config 与 ssh-agent，绝不触碰密码或私钥</Text>
              </View>
            </View>
            <Text className="text-muted-foreground text-xs leading-5">
              安装后默认全静默（飞书 shadow、定时任务与公网端口全关），由客户端自动托管加密 SSH 回环隧道并完成 Noise 端到端配对。
            </Text>
          </View>

          {/* Step 1: Preflight */}
          <View className="rounded-2xl border border-border bg-card p-5 gap-3.5">
            <View className="flex-row items-center gap-2">
              <View className="w-5 h-5 rounded-full bg-primary items-center justify-center">
                <Text className="text-primary-foreground text-[11px] font-semibold">1</Text>
              </View>
              <Text className="text-foreground text-sm font-semibold">输入 VPS 的 SSH 别名并检测环境</Text>
            </View>

            <View className="flex-row items-center gap-2.5">
              <TextInput
                testID="setup-host"
                editable={!busy}
                value={host}
                onChangeText={setHost}
                placeholder="SSH config 主机别名（如 my-vps）"
                autoCapitalize="none"
                autoCorrect={false}
                className="flex-1 border border-border rounded-xl px-3.5 py-2.5 text-sm text-foreground bg-background"
              />
              <Pressable
                testID="setup-preflight"
                disabled={busy || !host.trim()}
                onPress={() => void runPreflight()}
                className={`px-4 py-2.5 rounded-xl bg-primary hover:opacity-90 ${busy || !host.trim() ? 'opacity-45' : ''}`}
              >
                <Text className="text-primary-foreground text-sm font-medium">{busy && !step ? '检测中…' : '检测 VPS'}</Text>
              </Pressable>
            </View>

            {check && !pf && 'error' in check ? (
              <View className="p-3.5 rounded-xl border border-destructive/40 bg-destructive/10">
                <Text testID="setup-error" className="text-destructive text-xs leading-5">{check.error}</Text>
              </View>
            ) : null}

            {pf ? (
              <View className="p-4 rounded-xl bg-secondary border border-border/80 gap-2.5">
                <View className="flex-row items-center gap-2">
                  <View className={pf.ok || canReconnect ? 'text-success' : 'text-accent'}>
                    <Icon name={pf.ok || canReconnect ? 'check' : 'alert'} size={15} />
                  </View>
                  <Text className="text-foreground text-xs font-semibold flex-1">
                    {pf.ok ? '空机就绪，可以一键安装 Beta' : canReconnect ? '检测到已运行的 Beta 实例，可直接建立隧道连接' : '未满足全新安装条件'}
                  </Text>
                </View>

                <Text className="text-muted-foreground text-xs">
                  系统：{pf.os} · Node：{pf.node ?? '未找到'}（需 ≥ 24）
                </Text>

                <View className="flex-row flex-wrap gap-1.5">
                  <StatusPill ok={pf.git} label="git" />
                  <StatusPill ok={pf.curl} label="curl" />
                  <StatusPill ok={pf.openssl} label="openssl" />
                  <StatusPill ok={pf.sudo} label="sudo" />
                  <StatusPill ok={pf.systemd} label="systemd" />
                  <StatusPill ok={pf.hubActive} label={pf.hubActive ? 'ut-hub 运行中' : 'ut-hub 未运行'} />
                  <StatusPill ok={pf.relayActive} label={pf.relayActive ? 'ut-relay 运行中' : 'ut-relay 未运行'} />
                </View>

                <Text className="text-muted-foreground text-[11px]">
                  目录状态：{pf.data === 'absent' ? '空（安全，可从零安装）' : pf.data === 'hub_only' ? '已有 /srv/data/ut-hub（含兼容旧主目录，不覆盖）' : '存在旧目录 /srv/data/sbot 或 /srv/sbot（拒绝覆盖）'}
                </Text>
              </View>
            ) : null}
          </View>

          {/* Step 2A: Provision empty VPS */}
          {canProvision ? (
            <View className="rounded-2xl border border-border bg-card p-5 gap-3.5">
              <View className="flex-row items-center gap-2">
                <View className="w-5 h-5 rounded-full bg-accent items-center justify-center">
                  <Text className="text-accent-foreground text-[11px] font-semibold">2</Text>
                </View>
                <Text className="text-foreground text-sm font-semibold">一键安装并连上 Beta</Text>
              </View>
              <Text className="text-muted-foreground text-xs leading-5">
                将自动安装 ut-hub（静默配置）和本机回环 ut-relay（不暴露公网端口），再由 Mac 客户端拉起加密 SSH 隧道并自动配对。配对后模型与密钥均在窗口内填写。
              </Text>
              <View className="gap-1.5">
                <Text className="text-muted-foreground text-xs">
                  请输入确认文字：<Text selectable className="text-foreground font-mono font-medium">{CONFIRM_PHRASE}</Text>
                </Text>
                <TextInput
                  testID="setup-confirm"
                  editable={!busy}
                  value={confirm}
                  onChangeText={setConfirm}
                  placeholder={CONFIRM_PHRASE}
                  autoCapitalize="characters"
                  autoCorrect={false}
                  className="border border-border rounded-xl px-3.5 py-2.5 text-sm text-foreground bg-background"
                />
              </View>
              <Pressable
                testID="setup-provision"
                disabled={busy || !isValidConfirm(confirm.trim())}
                onPress={() => void runProvision()}
                className={`self-start px-5 py-2.5 rounded-xl bg-accent hover:opacity-90 ${busy || !isValidConfirm(confirm.trim()) ? 'opacity-45' : ''}`}
              >
                <Text className="text-accent-foreground text-sm font-medium">{busy ? '安装并连接中…' : '一键安装并连上 Beta'}</Text>
              </Pressable>
            </View>
          ) : null}

          {/* Step 2B: Reconnect existing VPS */}
          {canReconnect ? (
            <View className="rounded-2xl border border-border bg-card p-5 gap-3">
              <View className="flex-row items-center gap-2">
                <View className="w-5 h-5 rounded-full bg-success items-center justify-center">
                  <Text className="text-primary-foreground text-[11px] font-semibold">2</Text>
                </View>
                <Text className="text-foreground text-sm font-semibold">直接连接到已有 Beta 实例</Text>
              </View>
              <Text className="text-muted-foreground text-xs leading-5">
                目标 VPS 上 ut-hub 与 ut-relay 均已在运行。点击下面按钮自动拉起内建 SSH 隧道并配对这台 Mac。
              </Text>
              <Pressable
                testID="setup-reconnect"
                disabled={busy}
                onPress={() => void runConnectExisting()}
                className={`self-start px-5 py-2.5 rounded-xl bg-primary hover:opacity-90 ${busy ? 'opacity-45' : ''}`}
              >
                <Text className="text-primary-foreground text-sm font-medium">{busy ? '连接并配对中…' : '建立隧道并自动配对'}</Text>
              </Pressable>
            </View>
          ) : null}

          {/* Live progress card */}
          {step ? (
            <View className="p-4 rounded-2xl bg-card border border-accent/40 gap-2.5">
              <View className="flex-row items-center justify-between">
                <Text testID="setup-progress" className="text-foreground text-sm font-medium">
                  {stepMeta ? `${stepMeta.n}/7 ${stepMeta.label}` : '正在处理…'}
                </Text>
                {stepMeta ? <Text className="text-accent text-xs font-semibold">{Math.round((stepMeta.n / 7) * 100)}%</Text> : null}
              </View>
              {stepMeta ? (
                <View className="h-1.5 rounded-full bg-muted overflow-hidden">
                  <View className="h-full rounded-full bg-accent" style={{ width: `${Math.round((stepMeta.n / 7) * 100)}%` }} />
                </View>
              ) : null}
              <Text className="text-muted-foreground text-xs">首次安装会拉取并安装依赖，大约需要 1–2 分钟，请保持窗口打开。</Text>
            </View>
          ) : null}

          {actionError ? (
            <View className="p-4 rounded-2xl border border-destructive/40 bg-destructive/10">
              <Text testID="setup-action-error" className="text-destructive text-sm leading-5">{actionError}</Text>
            </View>
          ) : null}
        </View>
      </ScrollView>
    </View>
  )
}
