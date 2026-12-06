// A fake window.ut (shared/src/bridge.ts) for Chromium: the page gets the same calls Electron's preload gives it, and
// the test process plays desktop/main.ts behind them. The device key is desktop/keys.ts itself (real Ed25519, real
// signed bytes); only safeStorage is swapped for a pass-through store in a throwaway directory, so nothing touches
// the keychain. Pairing follows main.ts: accept checks the code, renews the key, keeps the code and reloads; save only
// takes the pairing of that code with this device's id. `app.info` is desktop/build-info.ts as main runs it from a
// checkout (git HEAD of this repo). Optional bridge parts (localHub, updater, …) are absent, so the page behaves as a
// desktop build without them.
import { readFileSync } from 'node:fs'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import type { BrowserContext, Page } from '@playwright/test'
import type { PairCode } from '../../../protocol/pair.ts'
import { readBuildInfo } from '../../desktop/build-info.ts'
import { DeviceKeys, type SafeStorageLike } from '../../desktop/keys.ts'
import { PAIR_ERROR_TEXT, readPairCode } from '../../shared/src/conn/pairCode.ts'
import type { Pairing } from '../../shared/src/bridge.ts'

const desktopDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../desktop')
const desktopVersion = (JSON.parse(readFileSync(path.join(desktopDir, 'package.json'), 'utf8')) as { version: string }).version

// test-only: the key file is written as is, inside a directory removed after the test
const passThrough: SafeStorageLike = {
  isAsyncEncryptionAvailable: async () => true,
  encryptStringAsync: async (s) => Buffer.from(s, 'utf8'),
  decryptStringAsync: async (b) => ({ result: b.toString('utf8'), shouldReEncrypt: false }),
}

/** What the page calls; runs in the page before any of its scripts (bridge.ts reads window.ut at import). */
function pageBridge() {
  const call = (method: string, ...args: unknown[]) =>
    (window as unknown as { __utE2eCall(m: string, a: unknown[]): Promise<unknown> }).__utE2eCall(method, args)
  const linkCbs: ((l: string) => void)[] = []
  const take = () => call('pair.takeLink').then((l) => { if (l) for (const cb of linkCbs) cb(String(l)) })
  ;(window as unknown as { __utE2eLinkArrived(): void }).__utE2eLinkArrived = () => void take()
  ;(window as unknown as { ut: unknown }).ut = {
    device: {
      publicKey: () => call('device.publicKey'),
      sign: (h: string, c: string, purpose: string) => call('device.sign', String(h), String(c), String(purpose)),
    },
    pair: {
      accept: (link: string) => call('pair.accept', String(link)),
      pending: () => call('pair.pending'),
      cancel: () => call('pair.cancel'),
      save: (p: unknown) => call('pair.save', p),
      current: () => call('pair.current'),
      forget: () => call('pair.forget'),
      onLink: (cb: (l: string) => void) => { linkCbs.push(cb); void take() },
    },
    link: { open: (url: string) => call('link.open', String(url)) },
    app: { info: () => call('app.info') },
  }
}

export class FakeMain {
  /** links the page asked the OS to open (never opened) */
  readonly opened: string[] = []
  #pending: PairCode | null = null
  #pairing: Pairing | null = null
  #incomingLink: string | null = null
  #keys: DeviceKeys
  readonly #dir: string
  #page: Page | null = null

  private constructor(dir: string) {
    this.#dir = dir
    this.#keys = new DeviceKeys(path.join(dir, 'device.key'), passThrough, 'e2e-pass-through')
  }

  static async create(): Promise<FakeMain> {
    return new FakeMain(await mkdtemp(path.join(tmpdir(), 'ut-e2e-device-')))
  }

  /** Expose the bridge to every page of this context (bindings and the init script survive reloads). */
  async install(context: BrowserContext): Promise<void> {
    await context.exposeBinding('__utE2eCall', (source, method: string, args: unknown[]) => {
      this.#page = source.page
      return this.#handle(method, args)
    })
    await context.addInitScript(pageBridge)
  }

  /** The stored pairing, as main.ts keeps it in pairing.json. */
  get pairing(): Pairing | null { return this.#pairing }

  /** An untread://pair link from the OS (a deep link while the app is open). */
  async deliverLink(page: Page, link: string): Promise<void> {
    this.#incomingLink = link
    await page.evaluate(() => (window as unknown as { __utE2eLinkArrived(): void }).__utE2eLinkArrived())
  }

  async dispose(): Promise<void> { await rm(this.#dir, { recursive: true, force: true }) }

  async #handle(method: string, args: unknown[]): Promise<unknown> {
    switch (method) {
      case 'device.publicKey': return this.#keys.publicKey()
      case 'device.sign': return this.#keys.sign(String(args[0]), String(args[1]), args[2] as 'auth' | 'pair')
      case 'pair.accept': {
        if (this.#pairing) return { ok: false, error: '这台已经配对了：要换一个主，先在设备页「解除配对」' }
        const p = readPairCode(String(args[0]))
        if (!p.ok) return { ok: false, error: PAIR_ERROR_TEXT[p.error] }
        await this.#keys.renew()
        this.#pending = p.code
        this.#incomingLink = null
        const page = this.#page
        setTimeout(() => { void page?.reload().catch(() => {}) }, 50)
        return { ok: true }
      }
      case 'pair.pending':
        if (this.#pending && this.#pending.exp <= Date.now()) this.#pending = null
        return this.#pending
      case 'pair.cancel': this.#pending = null; return undefined
      case 'pair.save': {
        const p = args[0] as Pairing
        const pend = this.#pending
        if (!pend || p?.hub_pk !== pend.hub_pk || p.relay !== pend.relay || p.role !== pend.role) throw new Error('no such pairing')
        if (p.device_id !== (await this.#keys.deviceId())) throw new Error('not this device')
        this.#pairing = { hub_pk: p.hub_pk, relay: p.relay, device_id: p.device_id, role: p.role }
        this.#pending = null
        return undefined
      }
      case 'pair.current': return this.#pairing
      case 'pair.forget':
        this.#pairing = null
        this.#pending = null
        await this.#keys.forget()
        return undefined
      case 'pair.takeLink': { const l = this.#incomingLink; this.#incomingLink = null; return l }
      case 'link.open': this.opened.push(String(args[0])); return false
      // the test's device dir has no stamp, so this is the checkout path of main (git HEAD of the repo)
      case 'app.info': return readBuildInfo(this.#dir, desktopVersion, { fromCheckout: true, repoDir: path.resolve(desktopDir, '../..') })
      default: throw new Error(`fake bridge: no ${method}`)
    }
  }
}
