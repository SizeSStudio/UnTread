// Zero-framework client runtime factory shared by desktop web and mobile app.
// Wires Connection, Store, Writes, Actions, W5Actions, Presence, and PushRegistrar with platform-injected deps.
import type { FeishuGroupsSummary } from '../../../../protocol/api/itself.ts'
import type { DeviceApi } from '../device/types.ts'
import { PushRegistrar, type PushPref, type PushState, type TokenSource } from '../push/push.ts'
import { Store } from '../store/store.ts'
import { makeW5Actions, type W5Actions } from '../w5/actions.ts'
import { makeActions, type Actions } from './actions.ts'
import { Connection, type ConnState, type HubMeta, type Pairing, type SocketLike } from './machine.ts'
import { Presence } from './presence.ts'
import { Writes } from './writes.ts'

export type StorageLike = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>

export interface ClientRuntimeDeps {
  device: DeviceApi
  setupCrypto?: () => string
  tokenSource?: TokenSource
  pushPref?: PushPref
  openSocket?: (url: string) => SocketLike
  getSessionStorage?: () => StorageLike | null
}

export const NOOP_TOKEN_SOURCE: TokenSource = {
  available: false,
  permission: async () => false,
  token: () => Promise.reject(new Error('no FCM here')),
  onToken: () => () => {},
}

export const NOOP_PUSH_PREF: PushPref = {
  get: async () => null,
  set: async () => {},
}

export function createClientRuntime(deps: ClientRuntimeDeps) {
  const cryptoBackend = (deps.setupCrypto ?? (() => 'noble'))()
  const store = new Store()
  let paired: Pairing | null = null
  const pairedSubs = new Set<() => void>()
  const setPaired = (p: Pairing | null) => {
    paired = p
    for (const f of pairedSubs) f()
  }

  const conn = new Connection({
    openSocket: deps.openSocket ?? ((url) => new WebSocket(url) as unknown as SocketLike),
    signer: deps.device,
    store,
    onPaired: async (p) => {
      await deps.device.savePairing(p)
      setPaired(p)
    },
  })

  const writes = new Writes({ conn, store })
  const actions: Actions = makeActions(writes, store, () => paired?.device_id ?? null)
  const w5: W5Actions = makeW5Actions(writes, store)
  const presence = new Presence({ send: (p) => { void actions.presence(p) } })
  const push = new PushRegistrar({
    source: deps.tokenSource ?? NOOP_TOKEN_SOURCE,
    pref: deps.pushPref ?? NOOP_PUSH_PREF,
    send: async (token) => {
      const r = await actions.setPushToken(token)
      return r.ok ? { ok: true, body: r.body } : { ok: false, error: r.error }
    },
    hasToken: () => (paired ? store.get('device', paired.device_id)?.data.push === true : false),
  })
  conn.subscribe((s) => {
    if (s.s === 'live') {
      presence.reconnected()
      void push.sync()
    }
  })

  // The desktop reloads between taking the code and pairing; the name waits in sessionStorage (not a secret).
  const NAME_KEY = 'ut.pair-name'
  const LEGACY_NAME_KEY = 'sbot.pair-name'
  const ss = deps.getSessionStorage ?? (() => (typeof sessionStorage !== 'undefined' ? sessionStorage : null))
  const keepName = (n: string) => { try { ss()?.setItem(NAME_KEY, n.trim()) } catch { /* only a convenience */ } }
  const pendingName = (): string | null => {
    try {
      const s = ss()
      const n = s?.getItem(NAME_KEY) || s?.getItem(LEGACY_NAME_KEY)
      s?.removeItem(NAME_KEY)
      s?.removeItem(LEGACY_NAME_KEY)
      return n || null
    } catch { return null }
  }

  const defaultName = () =>
    ({ android: '安卓手机', macos: 'Mac 桌面', windows: 'Windows 桌面', linux: 'Linux 桌面' } as Record<string, string>)[
      deps.device.platform
    ] ?? '这台设备'

  let bootDone = false
  const bootedSubs = new Set<() => void>()
  const markBooted = () => {
    if (bootDone) return
    bootDone = true
    for (const f of bootedSubs) f()
  }

  let bootPromise: Promise<void> | null = null
  /** On launch: a stored pairing connects; on the desktop a code main is holding (after the CSP reload) pairs. */
  function boot(): Promise<void> {
    bootPromise ??= (async () => {
      try {
        const p = await deps.device.pairing().catch(() => null)
        if (p) { setPaired(p); conn.start({ pairing: p }); return }
        const code = await deps.device.pendingPair().catch(() => null)
        if (code) conn.start({ pair: { code, name: pendingName() ?? defaultName(), platform: deps.device.platform } })
      } finally {
        markBooted()
      }
    })()
    return bootPromise
  }

  /** Pair with a pasted / scanned / opened code. On the desktop the page reloads and boot() carries on. */
  async function pair(text: string, name: string): Promise<{ ok: true } | { ok: false; error: string }> {
    keepName(name)
    const r = await deps.device.beginPair(text)
    if (!r.ok) return r
    if ('code' in r) conn.start({ pair: { code: r.code, name: name.trim() || defaultName(), platform: deps.device.platform } })
    return { ok: true }
  }

  /** Unpair here (the hub still lists this device until it is removed there). */
  async function unpair(): Promise<void> {
    conn.stop()
    writes.clear()
    store.reset()
    await deps.device.forget()
    setPaired(null)
  }

  function getPairing(): Pairing | null { return paired }
  function subscribePairing(cb: () => void): () => void {
    pairedSubs.add(cb)
    return () => { pairedSubs.delete(cb) }
  }

  function isBooted(): boolean { return bootDone }
  function subscribeBooted(cb: () => void): () => void {
    bootedSubs.add(cb)
    return () => { bootedSubs.delete(cb) }
  }

  /** Explicit user confirmation for Feishu group/DM observer activation (DESIGN §触2.5). */
  async function reviewFeishuGroups(
    defaultAct: 'always' | 'when_mentioned',
  ): Promise<{ ok: true; groups: FeishuGroupsSummary } | { ok: false; error: string }> {
    const client_op_id =
      typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
        ? crypto.randomUUID()
        : `op_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 10)}`
    try {
      const r = await conn.request('POST', '/api/v1/connectors/feishu/groups/review', {
        body: { default: defaultAct },
        client_op_id,
      })
      if (r.status === 200) {
        const body = r.body as { ok?: boolean; groups?: FeishuGroupsSummary } | null
        if (body?.groups) return { ok: true, groups: body.groups }
      }
      const msg = (r.body as { error?: string } | null)?.error
      return { ok: false, error: msg || `开启飞书群观察失败（HTTP ${r.status}）` }
    } catch (e) {
      return { ok: false, error: e instanceof Error ? e.message : '开启飞书群观察失败' }
    }
  }

  return {
    cryptoBackend, store, conn, writes, actions, w5, presence, push,
    boot, isBooted, subscribeBooted, pair, unpair, defaultName, getPairing, subscribePairing, reviewFeishuGroups,
  }
}

export type { ConnState, FeishuGroupsSummary, HubMeta, Pairing, PushState }
