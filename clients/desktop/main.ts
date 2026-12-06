// Electron main (07 Electron): the ut-app:// protocol with CSP as a response header, a hardened window, a narrow
// bridge, the device key (keys.ts) and the pairing file. The renderer runs the connection itself (Noise, frames);
// main only holds the key, signs, and decides which relay the CSP lets it reach.
//
//   --selftest  load /selftest (the P11 ③ evil samples) on a throwaway profile, count every request that isn't
//               ut-app:// and every CSP violation, exit 0 only if both are zero (the CI `clients` job runs this).
import {
  app, BrowserWindow, dialog, ipcMain, Menu, nativeImage, nativeTheme, Notification, protocol, safeStorage, screen, session, shell,
  type MenuItemConstructorOptions, type WebContents, type WebFrameMain,
} from 'electron'
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { writeFile } from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { PAIR_LINK_PREFIXES, type PairCode } from '../../protocol/pair.ts'
import type { Pairing, ProgressStep, SaveModelProfileReq, StageArtifactSiteReq, StageArtifactWidgetReq } from '../shared/src/bridge.ts'
import { PAIR_ERROR_TEXT, readPairCode } from '../shared/src/conn/pairCode.ts'
import { classifyLink } from '../shared/src/render/links.ts'
import {
  ARTIFACT_DIR_NAME, ARTIFACT_SCHEME, ARTIFACT_SCHEME_PRIVILEGE, ArtifactStageStore,
  classifyArtifactRequest, cleanupStaleArtifactCache, makeArtifactHandler,
} from './artifact-protocol.ts'
import { initializeEmpty, migrateLocal, pairExisting, preflight, provisionEmpty, restartHub, upgradeHub } from './bootstrap.ts'
import { readBuildInfo } from './build-info.ts'
import { cleanupHtmlCache, HTML_DIR_NAME, openHtmlFile } from './html.ts'
import { backendOf, BackendRefused, canHoldKeys, DeviceKeys } from './keys.ts'
import { LocalHubManager } from './local-hub.ts'
import { ModelVault } from './model-vault.ts'
import { buildCsp, makeHandler, ORIGIN, relayOrigin, SCHEME } from './protocol.ts'
import { DEFAULT_RELAY_PORT, ManagedTunnel } from './tunnel.ts'
import { DesktopUpdater } from './updater.ts'
import {
  DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, loadWindowState, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH,
  saveWindowStateSync, type WindowState,
} from './window-state.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const WEB = path.join(here, 'web')
const APP_ICON = path.join(here, 'assets', 'icon.png')
const SELFTEST = process.argv.includes('--selftest')

const isPairLink = (url: string | undefined): url is string =>
  typeof url === 'string' && PAIR_LINK_PREFIXES.some((prefix) => url.startsWith(prefix))

protocol.registerSchemesAsPrivileged([
  { scheme: SCHEME, privileges: { standard: true, secure: true, supportFetchAPI: true } },
  ARTIFACT_SCHEME_PRIVILEGE,
])
if (SELFTEST) {
  // Never touch the host's real macOS Keychain during headless selftests (prevents OS Keychain popups).
  app.commandLine.appendSwitch('use-mock-keychain')
  app.setPath('userData', mkdtempSync(path.join(os.tmpdir(), 'ut-selftest-')))
}

// ── pairing ───────────────────────────────────────────────────────────────────────────────────────────────────
// What stays on disk: hub key, relay, device id, role, optional mode/host (07: no secrets). The code's secret is
// single-use and only kept in memory until the hub took it.
const pairingFile = () => path.join(app.getPath('userData'), 'pairing.json')
function readPairing(): Pairing | null {
  try {
    const p = JSON.parse(readFileSync(pairingFile(), 'utf8')) as Partial<Pairing>
    if (typeof p.hub_pk !== 'string' || typeof p.relay !== 'string' || typeof p.device_id !== 'string' || (p.role !== 'client' && p.role !== 'node')) {
      return null
    }
    return {
      hub_pk: p.hub_pk,
      relay: p.relay,
      device_id: p.device_id,
      role: p.role,
      ...(p.mode === 'local' || p.mode === 'remote' ? { mode: p.mode } : {}),
      ...(typeof p.host === 'string' && p.host ? { host: p.host } : {}),
    }
  } catch { return null }
}
let pending: PairCode | null = null
let pendingMeta: { mode?: 'local' | 'remote'; host?: string } | null = null
let incomingLink: string | null = null

// connect-src gets exactly the relay origin of the pairing (or of the code being paired); the bundle holds no address
const relayEndpoint = (): string | null => relayOrigin(pending?.relay ?? readPairing()?.relay)
const csp = () => buildCsp({ relayUrl: pending?.relay ?? readPairing()?.relay, unsafeInlineStyle: true })

let keys: DeviceKeys | null = null
let backend = 'unknown'
const getKeys = () => (keys ??= new DeviceKeys(path.join(app.getPath('userData'), 'device.key'), safeStorage, backend))

let modelVault: ModelVault | null = null
const getModelVault = () => (modelVault ??= new ModelVault(path.join(app.getPath('userData'), 'model-vault.enc'), safeStorage, backend))

let tunnel: ManagedTunnel | null = null
const getTunnel = () => (tunnel ??= new ManagedTunnel(path.join(app.getPath('userData'), 'tunnel.json'), {
  onChange: (st) => { win?.webContents.send('bootstrap.tunnelStatus', st) },
}))

let localHub: LocalHubManager | null = null
const getLocalHub = () => (localHub ??= new LocalHubManager({
  dataDir: path.join(app.getPath('userData'), 'local-hub'),
  onStatus: (st) => { win?.webContents.send('localHub.statusChanged', st) },
  onProgress: (step) => { win?.webContents.send('localHub.progress', step) },
}))

let updater: DesktopUpdater | null = null
const getUpdater = () => (updater ??= new DesktopUpdater({
  currentVersion: app.getVersion(),
  cacheDir: path.join(app.getPath('temp'), 'ut-updates'),
  onChange: (st) => { win?.webContents.send('updater.status', st) },
  openPath: (file) => shell.openPath(file),
  quitApp: () => { quitting = true; tunnel?.stop(false); app.quit() },
}))

let artifacts: ArtifactStageStore | null = null
const getArtifacts = () => (artifacts ??= new ArtifactStageStore({
  baseDir: path.join(SELFTEST ? app.getPath('userData') : app.getPath('temp'), ARTIFACT_DIR_NAME),
}))

async function acceptPairLink(
  link: string,
  navigateHome = false,
  meta?: { mode?: 'local' | 'remote'; host?: string },
): Promise<{ ok: true } | { ok: false; error: string }> {
  if (!canHoldKeys(backend)) return { ok: false, error: new BackendRefused(backend).message }
  if (readPairing()) return { ok: false, error: '这台已经配对了：要换一个主，先在设备页「解除配对」' }
  const p = readPairCode(link)
  if (!p.ok) return { ok: false, error: PAIR_ERROR_TEXT[p.error] }
  await getKeys().renew() // every pairing gets a fresh key (06)
  pending = p.code
  pendingMeta = meta ?? null
  incomingLink = null
  // Reload (or load /) so the CSP's connect-src picks up this relay and boot() finishes pairing automatically.
  setTimeout(() => { if (navigateHome) void win?.loadURL(ORIGIN + '/'); else win?.webContents.reload() }, 50)
  return { ok: true }
}

// ── window ────────────────────────────────────────────────────────────────────────────────────────────────────
let win: BrowserWindow | null = null
let quitting = false
const windowStateFile = () => path.join(app.getPath('userData'), 'window-state.json')
const displayRects = () => screen.getAllDisplays().map((d) => d.workArea)

function createWindow(): BrowserWindow {
  const dark = nativeTheme.shouldUseDarkColors
  const mac = process.platform === 'darwin'
  const saved: WindowState = SELFTEST
    ? { width: DEFAULT_WINDOW_WIDTH, height: DEFAULT_WINDOW_HEIGHT, isMaximized: false }
    : loadWindowState(windowStateFile(), displayRects())
  const w = new BrowserWindow({
    ...(saved.x !== undefined && saved.y !== undefined ? { x: saved.x, y: saved.y } : {}),
    width: saved.width,
    height: saved.height,
    minWidth: MIN_WINDOW_WIDTH,
    minHeight: MIN_WINDOW_HEIGHT,
    show: !SELFTEST,
    ...(existsSync(APP_ICON) ? { icon: APP_ICON } : {}),
    backgroundColor: dark ? '#0e1115' : '#f4f6f8',
    ...(mac ? { titleBarStyle: 'hiddenInset' as const, trafficLightPosition: { x: 16, y: 16 } } : {}),
    webPreferences: {
      contextIsolation: true,
      sandbox: true,
      nodeIntegration: false,
      nodeIntegrationInSubFrames: false,
      webSecurity: true,
      preload: path.join(here, 'preload.cjs'),
    },
  })
  if (saved.isMaximized && !SELFTEST) w.maximize()

  let normalBounds = { x: saved.x, y: saved.y, width: saved.width, height: saved.height }
  let saveTimer: ReturnType<typeof setTimeout> | null = null
  const captureAndSave = () => {
    if (SELFTEST || w.isDestroyed()) return
    const isMaximized = w.isMaximized()
    if (!isMaximized) {
      const b = w.getNormalBounds()
      normalBounds = { x: b.x, y: b.y, width: b.width, height: b.height }
    }
    try {
      saveWindowStateSync(windowStateFile(), { ...normalBounds, isMaximized })
    } catch { /* non-fatal */ }
  }
  const scheduleSave = () => {
    if (SELFTEST) return
    if (saveTimer) clearTimeout(saveTimer)
    saveTimer = setTimeout(() => { saveTimer = null; captureAndSave() }, 250)
    saveTimer.unref()
  }
  w.on('resize', scheduleSave)
  w.on('move', scheduleSave)
  w.on('maximize', scheduleSave)
  w.on('unmaximize', scheduleSave)
  w.on('close', (e) => {
    if (saveTimer) { clearTimeout(saveTimer); saveTimer = null }
    captureAndSave()
    if (mac && !quitting && !SELFTEST) {
      e.preventDefault()
      w.hide()
    }
  })
  w.on('closed', () => { if (win === w) win = null })

  w.webContents.on('will-navigate', (e) => e.preventDefault()) // in-app routes are history API, never a navigation
  w.webContents.setWindowOpenHandler(() => ({ action: 'deny' })) // links go through bridge.link.open
  w.webContents.on('will-attach-webview', (e) => e.preventDefault())
  w.webContents.on('context-menu', (_e, params) => {
    const items: MenuItemConstructorOptions[] = []
    if (params.isEditable && params.editFlags.canCut) items.push({ role: 'cut' })
    if (params.selectionText.trim().length > 0 || params.editFlags.canCopy) items.push({ role: 'copy' })
    if (params.isEditable && params.editFlags.canPaste) items.push({ role: 'paste' })
    if (items.length > 0) items.push({ type: 'separator' })
    items.push({ role: 'selectAll' })
    Menu.buildFromTemplate(items).popup({ window: w })
  })
  win = w
  return w
}

/** Only calls from our own main frame count (an artifact subframe or a navigation elsewhere can never use the bridge). */
const fromApp = (sender: WebContents, frame: WebFrameMain | null | undefined) =>
  sender === win?.webContents && frame?.parent == null && (frame?.url ?? '').startsWith(ORIGIN + '/')

function onDeepLink(url: string | undefined) {
  if (!isPairLink(url)) return
  incomingLink = url
  win?.webContents.send('pair.link')
  if (win) { if (!win.isVisible()) win.show(); if (win.isMinimized()) win.restore(); win.focus() }
}

if (!SELFTEST && !app.requestSingleInstanceLock()) app.quit()
app.on('open-url', (e, url) => { e.preventDefault(); onDeepLink(url) }) // macOS
app.on('second-instance', (_e, argv) => {
  onDeepLink(argv.find((a) => isPairLink(a)))
  if (win) { if (!win.isVisible()) win.show(); if (win.isMinimized()) win.restore(); win.focus() }
}) // Windows, Linux
onDeepLink(process.argv.find((a) => isPairLink(a)))

app.on('web-contents-created', (_e, wc) => {
  wc.on('will-navigate', (e) => e.preventDefault())
  wc.setWindowOpenHandler(() => ({ action: 'deny' }))
})

// ── the bridge's other end ────────────────────────────────────────────────────────────────────────────────────
function handle<A extends unknown[], R>(channel: string, fn: (...args: A) => R | Promise<R>) {
  ipcMain.handle(channel, (e, ...args) => {
    if (!fromApp(e.sender, e.senderFrame)) throw new Error('not from the app')
    return fn(...(args as A))
  })
}

function registerBridge() {
  handle('device.publicKey', () => getKeys().publicKey())
  handle('device.sign', (h: unknown, c: unknown, purpose: unknown) => getKeys().sign(String(h), String(c), purpose as 'auth'))

  handle('pair.accept', (link: unknown) => acceptPairLink(String(link), false))
  handle('pair.pending', () => {
    if (pending && pending.exp <= Date.now()) pending = null
    return pending
  })
  handle('pair.cancel', () => { pending = null; pendingMeta = null })
  handle('pair.save', async (raw: unknown) => {
    const p = raw as Pairing
    // only the pairing of the code being paired, with this device's own id
    if (!pending || p?.hub_pk !== pending.hub_pk || p.relay !== pending.relay || p.role !== pending.role) throw new Error('no such pairing')
    if (p.device_id !== (await getKeys().deviceId())) throw new Error('not this device')
    const mode = pendingMeta?.mode ?? (p.mode === 'local' || p.mode === 'remote' ? p.mode : undefined)
    const host = pendingMeta?.host ?? (typeof p.host === 'string' && p.host ? p.host : undefined)
    const out: Pairing = {
      hub_pk: p.hub_pk,
      relay: p.relay,
      device_id: p.device_id,
      role: p.role,
      ...(mode ? { mode } : {}),
      ...(host ? { host } : {}),
    }
    await writeFile(pairingFile(), JSON.stringify(out), { mode: 0o600 })
    pending = null
    pendingMeta = null
  })
  handle('pair.current', () => readPairing())
  handle('pair.forget', async () => {
    const was = readPairing()
    rmSync(pairingFile(), { force: true })
    pending = null
    pendingMeta = null
    getTunnel().stop(true)
    if (was?.mode === 'local' && localHub) {
      // Stop managed local hub cleanly, but NEVER delete local-hub/ user data so the user can reconnect or migrate later.
      await localHub.stop()
    }
    await getKeys().forget()
    setTimeout(() => win?.webContents.reload(), 50)
  })
  handle('pair.takeLink', () => { const l = incomingLink; incomingLink = null; return l })

  // read once: the stamp from packaging, or git HEAD when run from a checkout (never in a packaged app)
  const buildInfo = readBuildInfo(here, app.getVersion(), { fromCheckout: !app.isPackaged, repoDir: path.resolve(here, '../..') })
  handle('app.info', () => buildInfo)
  handle('app.openDataDir', async (scope: unknown) => {
    if (SELFTEST) return { ok: false as const, error: 'selftest disabled' }
    const userDataDir = app.getPath('userData')
    const localHubDir = getLocalHub().dataDir
    const target =
      scope === 'userData'
        ? userDataDir
        : scope === 'local-hub'
          ? localHubDir
          : existsSync(localHubDir)
            ? localHubDir
            : userDataDir
    if (!existsSync(target)) {
      return { ok: false as const, error: '数据目录尚未创建' }
    }
    const err = await shell.openPath(target)
    if (err) return { ok: false as const, error: err }
    return { ok: true as const, path: target }
  })

  handle('link.open', async (url: unknown) => {
    const v = classifyLink(String(url)) // the renderer checked already; check again here, where it counts
    if (!v.ok) return false
    if (SELFTEST) return true
    await shell.openExternal(v.url)
    return true
  })

  // agent HTML (D14): never rendered inside the app; verified against sha and handed to the system browser
  const htmlDir = () => path.join(SELFTEST ? app.getPath('userData') : app.getPath('temp'), HTML_DIR_NAME)
  handle('html.open', (sha: unknown, bytes: unknown) =>
    openHtmlFile(sha, bytes, { dir: htmlDir(), openPath: SELFTEST ? async () => '' : (file) => shell.openPath(file) }),
  )

  // Isolated ut-artifact:// preview & inline Generative UI widgets (never receives preload/IPC, never satisfies fromApp)
  handle('artifact.stageSite', (raw: unknown) =>
    getArtifacts().stageSite((raw && typeof raw === 'object' ? raw : { id: '', files: [] }) as StageArtifactSiteReq),
  )
  handle('artifact.stageWidget', (raw: unknown) =>
    getArtifacts().stageWidget((raw && typeof raw === 'object' ? raw : { id: '', html: '' }) as StageArtifactWidgetReq),
  )
  handle('artifact.setNetwork', (token: unknown, allowNetwork: unknown) =>
    getArtifacts().setNetwork(String(token ?? ''), Boolean(allowNetwork)),
  )
  handle('artifact.revoke', (token: unknown) =>
    getArtifacts().revoke(String(token ?? '')),
  )

  // Mac-only SSH setup (W7): main process runs static scripts, manages the loopback SSH tunnel, and consumes the
  // single-use pairing link internally without exposing raw SSH output or tokens to the renderer.
  const emitStep = (step: ProgressStep) => { win?.webContents.send('bootstrap.progress', step) }
  const startTunnelAndPair = async (host: string, pairLink: string): Promise<{ ok: true } | { ok: false; error: string }> => {
    const parsed = readPairCode(pairLink)
    if (!parsed.ok) return { ok: false, error: PAIR_ERROR_TEXT[parsed.error] }
    const relayUrl = new URL(parsed.code.relay)
    if (relayUrl.protocol === 'ws:') {
      emitStep('tunnel')
      const port = relayUrl.port ? Number(relayUrl.port) : DEFAULT_RELAY_PORT
      const ts = await getTunnel().start(host, port, port)
      if (ts.state !== 'up') return { ok: false, error: ts.error ?? 'SSH 隧道未能连通远端中继' }
    }
    emitStep('connecting')
    return acceptPairLink(pairLink, true, { mode: 'remote', host })
  }

  handle('bootstrap.preflight', (target: unknown) => preflight({ host: String((target as { host?: unknown })?.host ?? '') }))
  handle('bootstrap.initialize', (target: unknown, confirmation: unknown) =>
    initializeEmpty({ host: String((target as { host?: unknown })?.host ?? '') }, String(confirmation ?? '')),
  )
  handle('bootstrap.provision', async (target: unknown, confirmation: unknown) => {
    if (readPairing()) return { ok: false, error: '这台设备已经配对，请先解除配对再初始化新实例' }
    if (!canHoldKeys(backend)) return { ok: false, error: new BackendRefused(backend).message }
    const host = String((target as { host?: unknown })?.host ?? '').trim()
    const res = await provisionEmpty({ host }, String(confirmation ?? ''), emitStep)
    if (!res.ok) return res
    return startTunnelAndPair(host, res.pairLink)
  })
  handle('bootstrap.connectExisting', async (target: unknown) => {
    if (readPairing()) return { ok: false, error: '这台设备已经配对，请先解除配对再重连' }
    if (!canHoldKeys(backend)) return { ok: false, error: new BackendRefused(backend).message }
    const host = String((target as { host?: unknown })?.host ?? '').trim()
    const res = await pairExisting({ host }, emitStep)
    if (!res.ok) return res
    return startTunnelAndPair(host, res.pairLink)
  })
  handle('bootstrap.migrateLocal', async (target: unknown): Promise<{ ok: true; backupDir: string } | { ok: false; error: string }> => {
    if (SELFTEST) return { ok: false, error: 'selftest disabled' }
    const host = String((target as { host?: unknown })?.host ?? '').trim()
    const current = readPairing()
    const mgr = getLocalHub()
    const st = mgr.status()
    const expectedHubPk = current?.hub_pk ?? st.hubPk
    if (!expectedHubPk || !st.hasExistingData) {
      return { ok: false, error: '未检测到可迁移的本机主节点数据' }
    }
    const wasLocalRunning = st.state === 'running' || current?.mode === 'local'
    emitStep('stop_local')
    await mgr.stop()

    const restoreLocal = async () => {
      if (wasLocalRunning) {
        await mgr.ensureStarted().catch(() => {})
      }
    }

    const res = await migrateLocal({ host }, mgr.dataDir, expectedHubPk, emitStep)
    if (!res.ok) {
      await restoreLocal()
      return res
    }

    emitStep('tunnel')
    const ts = await getTunnel().start(host, DEFAULT_RELAY_PORT, DEFAULT_RELAY_PORT)
    if (ts.state !== 'up') {
      await restoreLocal()
      return { ok: false, error: ts.error ?? 'SSH 隧道未能连通远端中继（已恢复本机主节点）' }
    }

    emitStep('connecting')
    if (current) {
      const nextPairing: Pairing = {
        ...current,
        hub_pk: res.hubPk,
        relay: `ws://127.0.0.1:${DEFAULT_RELAY_PORT}/v1/peer`,
        mode: 'remote',
        host,
      }
      await writeFile(pairingFile(), JSON.stringify(nextPairing), { mode: 0o600 })
    }
    const backupDir = mgr.archiveMigrated()
    setTimeout(() => void win?.loadURL(ORIGIN + '/'), 50)
    return { ok: true, backupDir }
  })
  handle('bootstrap.upgrade', (target: unknown) => upgradeHub({ host: String((target as { host?: unknown })?.host ?? '') }))
  handle('bootstrap.restart', (target: unknown) => restartHub({ host: String((target as { host?: unknown })?.host ?? '') }))
  handle('bootstrap.tunnelStatus', () => getTunnel().status())

  // Built-in zero-VPS local Hub + loopback Relay (or external launchd backend)
  handle('localHub.status', async () => {
    const h = getLocalHub()
    if (!SELFTEST && h.status().state === 'stopped') {
      await h.probeExternal().catch(() => {})
    }
    return h.status()
  })
  handle('localHub.startAndPair', async () => {
    if (SELFTEST) return { ok: false, error: 'selftest disabled' }
    if (!canHoldKeys(backend)) return { ok: false, error: new BackendRefused(backend).message }
    if (readPairing()) return { ok: false, error: '这台设备已经配对，请先解除配对后再切换' }
    try {
      const { link } = await getLocalHub().requestPairLink()
      win?.webContents.send('localHub.progress', 'connecting')
      return await acceptPairLink(link, true, { mode: 'local' })
    } catch (e) {
      return { ok: false, error: e instanceof Error ? e.message : '启动本机主节点失败' }
    }
  })
  handle('localHub.restart', () => (SELFTEST ? { ok: false as const, error: 'selftest disabled' } : getLocalHub().restart()))
  handle('localHub.stop', () => (SELFTEST ? { ok: true as const } : getLocalHub().stop()))

  // Native OS notifications & macOS Dock badge (disabled in --selftest)
  handle('notify.show', (raw: unknown) => {
    if (SELFTEST || !Notification.isSupported()) return
    const opts = (raw && typeof raw === 'object' ? raw : {}) as { title?: unknown; body?: unknown; ref?: unknown }
    const title = String(opts.title ?? 'UnTread').slice(0, 120)
    const body = String(opts.body ?? '').slice(0, 300)
    const ref = typeof opts.ref === 'string' && opts.ref.length > 0 ? opts.ref.slice(0, 200) : null
    const n = new Notification({ title, body })
    n.on('click', () => {
      if (win) {
        if (!win.isVisible()) win.show()
        if (win.isMinimized()) win.restore()
        win.focus()
        if (ref) win.webContents.send('notify.click', ref)
      }
    })
    n.show()
  })
  handle('notify.badge', (raw: unknown) => {
    if (SELFTEST) return
    const count = Math.max(0, Math.floor(Number(raw) || 0))
    if (process.platform === 'darwin') {
      app.dock?.setBadge(count > 0 ? (count > 99 ? '99+' : String(count)) : '')
    }
  })

  // In-app updater (GitHub Releases, main process only; renderer never contacts GitHub directly)
  handle('updater.state', () => getUpdater().state())
  handle('updater.check', () => (SELFTEST ? getUpdater().state() : getUpdater().check()))
  handle('updater.download', () => (SELFTEST ? getUpdater().state() : getUpdater().downloadAndInstall()))
  handle('updater.quitAndInstall', () => (SELFTEST ? getUpdater().state() : getUpdater().quitAndInstall()))

  // Encrypted OS-keychain model provider & tier archive (zero plaintext keys cross IPC; restore stays inside main)
  handle('modelVault.list', () => (SELFTEST ? [] : getModelVault().list()))
  handle('modelVault.save', (raw: unknown) =>
    SELFTEST
      ? { ok: false as const, error: 'selftest disabled' }
      : getModelVault().save((raw && typeof raw === 'object' ? raw : { endpoints: [], tiers: {} }) as SaveModelProfileReq),
  )
  handle('modelVault.restoreToLocalHub', async (id: unknown) => {
    if (SELFTEST) return { ok: false as const, error: 'selftest disabled' }
    const current = readPairing()
    if (current && current.mode !== 'local') {
      return {
        ok: false as const,
        error: '当前连接的是远端主节点，为保护只写密钥不越过渲染层，请在模型页重新填入远端 Key 或通过本机迁移同步',
      }
    }
    const mgr = getLocalHub()
    const res = await getModelVault().restoreToLocalHub(String(id ?? ''), mgr.dataDir)
    if (!res.ok) return res
    if (mgr.status().state === 'running') {
      const restarted = await mgr.restart()
      if (!restarted.ok) return { ok: false as const, error: `配置已恢复，但重启本机主节点失败：${restarted.error}` }
    }
    return res
  })
  handle('modelVault.remove', (id: unknown) => (SELFTEST ? { ok: true as const } : getModelVault().remove(String(id ?? ''))))

  // Built-in federated Knowledge Base manager (PR #89): zero-config mount, ingest & local inspector
  handle('localKb.info', () =>
    SELFTEST
      ? { configPath: '', nodeRunning: false, mounts: [], dbPath: '', hasInspector: false }
      : getLocalHub().kbInfo(),
  )
  handle('localKb.addMount', async (domain: unknown) => {
    if (SELFTEST) return { ok: false as const, error: 'selftest disabled' }
    const pick = await (win
      ? dialog.showOpenDialog(win, {
          title: '选择要挂载到本机知识库的文件夹或代码仓库',
          properties: ['openDirectory'],
        })
      : dialog.showOpenDialog({
          title: '选择要挂载到本机知识库的文件夹或代码仓库',
          properties: ['openDirectory'],
        }))
    if (pick.canceled || !pick.filePaths[0]) return { ok: false as const, cancelled: true }
    const d = typeof domain === 'string' && domain.trim() ? domain.trim() : 'work:main'
    return getLocalHub().addKbMount(pick.filePaths[0], d)
  })
  handle('localKb.removeMount', (dirPath: unknown) =>
    SELFTEST ? { ok: false as const, error: 'selftest disabled' } : getLocalHub().removeKbMount(String(dirPath ?? '')),
  )
  handle('localKb.ingestNow', () =>
    SELFTEST ? { ok: false as const, error: 'selftest disabled' } : getLocalHub().ingestKbNow(),
  )
  handle('localKb.openInspector', async () => {
    if (SELFTEST) return { ok: false as const, error: 'selftest disabled' }
    const res = await getLocalHub().openKbInspector()
    if (!res.ok) return res
    await shell.openExternal(res.url)
    return res
  })
}

// ── start ─────────────────────────────────────────────────────────────────────────────────────────────────────
app.whenReady().then(async () => {
  backend = SELFTEST ? 'mock-keychain' : await backendOf(safeStorage, process.platform)
  if (!SELFTEST) {
    void cleanupHtmlCache(path.join(app.getPath('temp'), HTML_DIR_NAME))
    void cleanupStaleArtifactCache(path.join(app.getPath('temp'), ARTIFACT_DIR_NAME))
    // One-time read-only snapshot of existing local-hub model config into encrypted model-vault.enc
    await getModelVault().seedFromLocalHub(path.join(app.getPath('userData'), 'local-hub')).catch(() => {})
    const current = readPairing()
    if (current?.mode === 'local') {
      // Start local Hub+Relay asynchronously so createWindow() opens immediately (matching SSH tunnel).
      void getLocalHub()
        .ensureStarted()
        .then(async (started) => {
          const latest = readPairing()
          if (latest?.mode === 'local' && started.relayUrl !== latest.relay) {
            const updated: Pairing = { ...latest, relay: started.relayUrl }
            await writeFile(pairingFile(), JSON.stringify(updated), { mode: 0o600 })
            win?.webContents.reload()
          }
        })
        .catch(() => {
          // Error state is captured in localHub.status() for the UI
        })
    } else if (current?.relay?.startsWith('ws://')) {
      getTunnel().resume()
    } else if (!current) {
      // Detect an already-running launchd backend even before the desktop app has paired
      void getLocalHub().probeExternal().catch(() => {})
    }
    // Silent background update check a few seconds after launch (never runs during --selftest)
    setTimeout(() => { void getUpdater().check() }, 4000).unref()
  }
  const ses = session.defaultSession
  ses.setPermissionRequestHandler((_wc, _perm, cb) => cb(false)) // no camera, mic, notifications prompts, geolocation …
  ses.setPermissionCheckHandler(() => false)
  const external: string[] = []
  ses.webRequest.onBeforeRequest((d, cb) => {
    const art = classifyArtifactRequest(
      {
        url: d.url,
        frame: d.frame,
        initiatorOrigin: d.initiatorOrigin,
        appOrigin: ORIGIN,
        selftest: SELFTEST,
      },
      getArtifacts(),
    )
    if (art === 'deny-app-cross') {
      cb({ cancel: true })
      return
    }
    if (art === 'allow-artifact' || art === 'allow-external') {
      cb({ cancel: false })
      return
    }
    const own = d.url.startsWith(ORIGIN + '/') || d.url.startsWith('blob:' + ORIGIN + '/') || d.url.startsWith('devtools:')
    if (!own) external.push(`${d.resourceType} ${d.url.slice(0, 120)}`)
    // a connection only to the paired relay's exact scheme + host; everything else is dropped here as well as by the CSP
    const allowed = relayEndpoint()
    const okWs = Boolean(allowed && d.resourceType === 'webSocket' && relayOrigin(d.url) === allowed)
    cb({ cancel: !own && !okWs })
  })
  protocol.handle(SCHEME, makeHandler(WEB, csp))
  protocol.handle(ARTIFACT_SCHEME, makeArtifactHandler(getArtifacts()))
  registerBridge()
  if (process.platform === 'darwin') {
    if (!SELFTEST && existsSync(APP_ICON)) {
      const dockIcon = nativeImage.createFromPath(APP_ICON)
      if (!dockIcon.isEmpty()) app.dock?.setIcon(dockIcon)
    }
    const template: MenuItemConstructorOptions[] = [
      {
        label: 'UnTread',
        submenu: [
          { role: 'about' },
          { label: '检查更新…', click: () => { void getUpdater().check() } },
          { type: 'separator' },
          { role: 'services' },
          { type: 'separator' },
          { role: 'hide' },
          { role: 'hideOthers' },
          { role: 'unhide' },
          { type: 'separator' },
          { role: 'quit' },
        ],
      },
      {
        label: '文件',
        submenu: [{ role: 'close' }],
      },
      { role: 'editMenu' },
      {
        label: '视图',
        submenu: [
          { role: 'reload' },
          { role: 'forceReload' },
          { role: 'toggleDevTools' },
          { type: 'separator' },
          { role: 'resetZoom' },
          { role: 'zoomIn' },
          { role: 'zoomOut' },
          { type: 'separator' },
          { role: 'togglefullscreen' },
        ],
      },
      { role: 'windowMenu' },
    ]
    Menu.setApplicationMenu(Menu.buildFromTemplate(template))
  }
  if (!SELFTEST) {
    if (!app.isDefaultProtocolClient('untread')) app.setAsDefaultProtocolClient('untread')
  }

  const w = createWindow()
  if (!SELFTEST) { await w.loadURL(ORIGIN + '/'); return }

  const cspErrors: string[] = []
  w.webContents.on('console-message', (e) => { if (/Content Security Policy|Refused to/i.test(e.message)) cspErrors.push(e.message.slice(0, 200)) })
  let code = 1
  try {
    await w.loadURL(ORIGIN + '/selftest')
    const t0 = Date.now()
    let done = false
    while (!done && Date.now() - t0 < 20_000) {
      done = await w.webContents.executeJavaScript(`!!document.querySelector('[data-testid="selftest-done"]')`)
      if (!done) await new Promise((r) => setTimeout(r, 200))
    }
    await new Promise((r) => setTimeout(r, 1000)) // late requests (fonts, lazy images) would show up now
    const rendered = done ? await w.webContents.executeJavaScript(`document.querySelectorAll('[data-testid="selftest-sample"]').length`) : 0
    const clean = external.length === 0 && cspErrors.length === 0
    // the hostile diffs must have gone through @pierre/diffs (its shadow root has lines), not the plain fallback,
    // or the zero counts say nothing about it
    const diffs = done ? await w.webContents.executeJavaScript(`[...document.querySelectorAll('[data-testid="selftest-diff"] diffs-container')].filter((e) => (e.shadowRoot?.textContent ?? '').trim().length > 0).length`) : 0
    // and the HTML in them stayed text: no element a sample carries turned up inside a shadow root
    const injected = done ? await w.webContents.executeJavaScript(`[...document.querySelectorAll('[data-testid="selftest-diff"] diffs-container')].reduce((n, e) => n + (e.shadowRoot?.querySelectorAll('img, script, iframe, object, embed, form, a, link[href]:not([rel="stylesheet"])').length ?? 0), 0)`) : -1
    const report = { selftest: done ? 'rendered' : 'timeout', samples: rendered, diffs, injected, backend, external: [...external], cspErrors: [...cspErrors] }
    // canary: a remote fetch from the page must be refused by the CSP and seen here, or the counts above prove nothing
    await w.webContents.executeJavaScript(`fetch('https://canary.invalid/x').catch(() => 0)`)
    await new Promise((r) => setTimeout(r, 500))
    const canary = cspErrors.length > report.cspErrors.length && external.length === report.external.length
    console.log(JSON.stringify({ ...report, canary: canary ? 'refused and seen' : 'NOT SEEN' }))
    code = done && rendered > 0 && diffs > 0 && injected === 0 && clean && canary ? 0 : 1
  } catch (e) {
    console.error('selftest:', e instanceof Error ? e.message : String(e))
  }
  artifacts?.cleanup()
  rmSync(app.getPath('userData'), { recursive: true, force: true })
  app.exit(code)
})

app.on('activate', () => {
  if (SELFTEST) return
  if (win && !win.isDestroyed()) {
    win.show()
    win.focus()
  } else {
    const w = createWindow()
    void w.loadURL(ORIGIN + '/')
  }
})
let localStopped = false
app.on('before-quit', (e) => {
  quitting = true
  artifacts?.cleanup()
  tunnel?.stop(false)
  if (localHub && !localStopped) {
    e.preventDefault()
    localStopped = true
    void localHub.stop().finally(() => app.quit())
  }
})
app.on('window-all-closed', () => {
  if (process.platform !== 'darwin' || SELFTEST) app.quit()
})
