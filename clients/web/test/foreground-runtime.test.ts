// Unit tests for Issue #321 web/desktop foreground & online recovery listener wiring in lib/runtime.tsx.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { after, before, describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'
import { createServer, type ViteDevServer } from 'vite'

const here = path.dirname(fileURLToPath(import.meta.url))
const webRoot = path.resolve(here, '..')

type Listener = (...args: unknown[]) => void

function makeTarget() {
  const map = new Map<string, Set<Listener>>()
  const removed: Array<{ type: string; fn: Listener }> = []
  return {
    addEventListener(type: string, fn: Listener) {
      let set = map.get(type)
      if (!set) {
        set = new Set()
        map.set(type, set)
      }
      set.add(fn)
    },
    removeEventListener(type: string, fn: Listener) {
      removed.push({ type, fn })
      map.get(type)?.delete(fn)
    },
    emit(type: string) {
      for (const fn of [...(map.get(type) ?? [])]) fn()
    },
    count(type: string) {
      return map.get(type)?.size ?? 0
    },
    removed,
  }
}

describe('Issue #321 — web runtime foreground & online listener lifecycle', () => {
  let server: ViteDevServer
  let runtimeMod: {
    attachAppRuntimeListeners: (
      doc: {
        visibilityState: DocumentVisibilityState
        addEventListener: (type: string, fn: Listener, opts?: unknown) => void
        removeEventListener: (type: string, fn: Listener) => void
      },
      win: {
        addEventListener: (type: string, fn: Listener, opts?: unknown) => void
        removeEventListener: (type: string, fn: Listener) => void
      },
      targets: { presence: { foreground: (on: boolean) => void; activity: () => void }; conn: { resumeForeground: () => void } },
    ) => () => void
  }

  before(async () => {
    server = await createServer({
      root: webRoot,
      configFile: false,
      appType: 'custom',
      logLevel: 'silent',
      optimizeDeps: { noDiscovery: true },
      server: { middlewareMode: true, hmr: false, watch: null },
    })
    runtimeMod = (await server.ssrLoadModule('/src/lib/runtime.tsx')) as typeof runtimeMod
  })

  after(async () => {
    await server?.close()
  })

  it('wires visibilitychange -> visible and window online to conn.resumeForeground(), and cleans up all listeners on unmount', () => {
    const docTarget = makeTarget()
    const winTarget = makeTarget()
    const doc = {
      visibilityState: 'hidden' as DocumentVisibilityState,
      addEventListener: docTarget.addEventListener,
      removeEventListener: docTarget.removeEventListener,
    }
    const win = {
      addEventListener: winTarget.addEventListener,
      removeEventListener: winTarget.removeEventListener,
    }

    const fgLog: boolean[] = []
    let activityCount = 0
    let resumeCount = 0

    const cleanup = runtimeMod.attachAppRuntimeListeners(doc, win, {
      presence: {
        foreground: (on) => fgLog.push(on),
        activity: () => { activityCount++ },
      },
      conn: {
        resumeForeground: () => { resumeCount++ },
      },
    })

    assert.equal(docTarget.count('visibilitychange'), 1)
    assert.equal(winTarget.count('online'), 1)

    // Hidden visibilitychange updates presence(false) without triggering resumeForeground
    doc.visibilityState = 'hidden'
    docTarget.emit('visibilitychange')
    assert.deepEqual(fgLog, [false])
    assert.equal(resumeCount, 0)

    // Visible visibilitychange updates presence(true) and triggers resumeForeground
    doc.visibilityState = 'visible'
    docTarget.emit('visibilitychange')
    assert.deepEqual(fgLog, [false, true])
    assert.equal(resumeCount, 1)

    // Window online event triggers resumeForeground
    winTarget.emit('online')
    assert.equal(resumeCount, 2)

    // Focus / activity still route cleanly
    winTarget.emit('focus')
    winTarget.emit('pointerdown')
    assert.deepEqual(fgLog, [false, true, true])
    assert.equal(activityCount, 2)

    // Unmount removes online and visibilitychange listeners cleanly
    cleanup()
    assert.equal(docTarget.count('visibilitychange'), 0)
    assert.equal(winTarget.count('online'), 0)
    assert.equal(winTarget.count('focus'), 0)
    assert.equal(winTarget.count('pointerdown'), 0)
    assert.equal(winTarget.count('keydown'), 0)
    assert.equal(winTarget.count('wheel'), 0)
    assert.ok(winTarget.removed.some((r) => r.type === 'online'))

    winTarget.emit('online')
    docTarget.emit('visibilitychange')
    assert.equal(resumeCount, 2, 'must not trigger resumeForeground after unmount cleanup')

    const runtimeSrc = readFileSync(path.join(webRoot, 'src/lib/runtime.tsx'), 'utf8')
    assert.ok(runtimeSrc.includes('attachAppRuntimeListeners(document, window, { presence, conn })'))
    assert.equal(runtimeSrc.includes('conn.retryNow()'), false)
  })
})
