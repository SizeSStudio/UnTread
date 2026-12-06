// Isolated ut-artifact:// protocol, staging store, widget host document, dynamic CSP, and webRequest classifier tests.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { existsSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, symlinkSync, utimesSync, writeFileSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import {
  ARTIFACT_OFFLINE_CSP,
  ARTIFACT_ONLINE_CSP,
  ARTIFACT_ORIGIN,
  ARTIFACT_STALE_AGE_MS,
  ArtifactStageStore,
  buildArtifactCsp,
  buildWidgetDocument,
  classifyArtifactRequest,
  cleanupStaleArtifactCache,
  makeArtifactHandler,
  tokenFromArtifactUrl,
  validateRelativeArtifactPath,
} from '../artifact-protocol.ts'
import { ORIGIN } from '../protocol.ts'

const mkBase = () => path.join(mkdtempSync(path.join(os.tmpdir(), 'ut-art-test-')), 'ut-artifacts')

test('validateRelativeArtifactPath accepts clean relative paths and rejects traversal, absolute, NUL, and control chars', () => {
  assert.equal(validateRelativeArtifactPath('index.html'), 'index.html')
  assert.equal(validateRelativeArtifactPath('assets/js/app.mjs'), 'assets/js/app.mjs')
  assert.equal(validateRelativeArtifactPath('sub\\nested\\chart.css'), 'sub/nested/chart.css')

  for (const bad of [
    '',
    '.',
    '..',
    './index.html',
    '../secret.txt',
    'a/../../secret.txt',
    'a/./b.html',
    '..\\secret.txt',
    '/etc/passwd',
    '\\etc\\passwd',
    'C:\\Windows\\win.ini',
    'a//b.html',
    'index.html\0.png',
    'bad\nname.html',
    'a/'.repeat(26) + 'x.html',
  ]) {
    assert.throws(() => validateRelativeArtifactPath(bad), /artifact path|unsafe/, `should reject ${JSON.stringify(bad)}`)
  }
})

test('stageSite stages multi-file site (bytes + base64), serves with online CSP by default, and rejects traversal/symlinks', async () => {
  const baseDir = mkBase()
  const store = new ArtifactStageStore({ baseDir })
  const handler = makeArtifactHandler(store)

  try {
    const htmlBytes = new TextEncoder().encode('<!doctype html><script src="assets/app.js"></script><p>ok</p>')
    // Subarray view with non-zero byteOffset verifies exact slice writing
    const backing = new Uint8Array([0xde, 0xad, ...htmlBytes, 0xbe, 0xef])
    const htmlView = backing.subarray(2, 2 + htmlBytes.length)

    const staged = await store.stageSite({
      id: 'demo-site',
      version: 1,
      entry: 'index.html',
      files: [
        { path: 'index.html', bytes: htmlView },
        { path: 'assets/app.js', base64: Buffer.from('console.log("hi")', 'utf8').toString('base64'), mime: 'text/javascript; charset=utf-8' },
      ],
    })

    assert.equal(staged.origin, ARTIFACT_ORIGIN)
    assert.equal(staged.allowNetwork, true)
    assert.match(staged.token, /^[0-9a-f]{32}$/)
    assert.equal(staged.url, `${ARTIFACT_ORIGIN}/${staged.token}/index.html`)
    assert.equal(tokenFromArtifactUrl(staged.url), staged.token)

    // Verify 0700 dir and 0600 files
    const entryMeta = store.get(staged.token)
    assert.ok(entryMeta)
    assert.equal(lstatSync(entryMeta.dir).mode & 0o777, 0o700)
    assert.equal(lstatSync(path.join(entryMeta.dir, 'index.html')).mode & 0o777, 0o600)

    // Serve entry & sub-asset
    const resHtml = await handler(new Request(staged.url))
    assert.equal(resHtml.status, 200)
    assert.equal(await resHtml.text(), '<!doctype html><script src="assets/app.js"></script><p>ok</p>')
    assert.equal(resHtml.headers.get('content-type'), 'text/html; charset=utf-8')
    assert.equal(resHtml.headers.get('x-content-type-options'), 'nosniff')
    assert.equal(resHtml.headers.get('referrer-policy'), 'no-referrer')
    assert.equal(resHtml.headers.get('cache-control'), 'no-store')
    assert.equal(resHtml.headers.get('content-security-policy'), ARTIFACT_ONLINE_CSP)
    assert.match(resHtml.headers.get('content-security-policy') ?? '', /script-src[^;]*https:/)
    assert.match(resHtml.headers.get('content-security-policy') ?? '', /connect-src[^;]*https:/)

    const resJs = await handler(new Request(`${ARTIFACT_ORIGIN}/${staged.token}/assets/app.js`))
    assert.equal(resJs.status, 200)
    assert.equal(await resJs.text(), 'console.log("hi")')
    assert.equal(resJs.headers.get('content-type'), 'text/javascript; charset=utf-8')

    // HEAD works cleanly with empty body
    const resHead = await handler(new Request(staged.url, { method: 'HEAD' }))
    assert.equal(resHead.status, 200)
    assert.equal(await resHead.text(), '')

    // Non-GET/HEAD rejected with 405
    const resPost = await handler(new Request(staged.url, { method: 'POST' }))
    assert.equal(resPost.status, 405)

    // Plant a symlink inside staged dir and verify handler refuses it
    const outsideSecret = path.join(path.dirname(baseDir), 'secret.txt')
    writeFileSync(outsideSecret, 'TOP SECRET')
    symlinkSync(outsideSecret, path.join(entryMeta.dir, 'evil-link.txt'))

    for (const badUrl of [
      `${ARTIFACT_ORIGIN}/${staged.token}/%2e%2e/secret.txt`,
      `${ARTIFACT_ORIGIN}/${staged.token}/assets/%2e%2e/%2e%2e/secret.txt`,
      `${ARTIFACT_ORIGIN}/${staged.token}/..%5csecret.txt`,
      `${ARTIFACT_ORIGIN}/${staged.token}/%00index.html`,
      `${ARTIFACT_ORIGIN}/${staged.token}/evil-link.txt`,
      `${ARTIFACT_ORIGIN}/${staged.token}/missing.js`,
      `${ARTIFACT_ORIGIN}/${'f'.repeat(32)}/index.html`,
      `ut-artifact://other/${staged.token}/index.html`,
    ]) {
      const r = await handler(new Request(badUrl))
      assert.equal(r.status, 404, `expected 404 for ${badUrl}`)
    }

    // Reject path traversal & missing entry at staging time
    await assert.rejects(
      () => store.stageSite({ id: 'bad', entry: 'index.html', files: [{ path: '../escape.html', base64: 'YQ==' }] }),
      /unsafe|artifact path/,
    )
    await assert.rejects(
      () => store.stageSite({ id: 'bad-entry', entry: 'missing.html', files: [{ path: 'index.html', base64: 'YQ==' }] }),
      /entry not found/,
    )
    await assert.rejects(
      () => store.stageSite({
        id: 'dup',
        entry: 'index.html',
        files: [
          { path: 'index.html', base64: 'YQ==' },
          { path: 'index.html', base64: 'Yg==' },
        ],
      }),
      /duplicate/,
    )

    // Reject symlinked baseDir
    const symBase = path.join(path.dirname(baseDir), 'sym-base')
    symlinkSync(baseDir, symBase)
    const symStore = new ArtifactStageStore({ baseDir: symBase })
    await assert.rejects(
      () => symStore.stageSite({ id: 'sym', entry: 'index.html', files: [{ path: 'index.html', base64: 'YQ==' }] }),
      /unsafe|unavailable/,
    )
  } finally {
    store.cleanup()
  }
})

test('stageWidget wraps fragment with theme vars, ResizeObserver height postMessage, and sendPrompt; sanitizes unsafe CSS vars', async () => {
  const baseDir = mkBase()
  const store = new ArtifactStageStore({ baseDir })
  const handler = makeArtifactHandler(store)

  try {
    const staged = await store.stageWidget({
      id: 'widget-</script><img onerror=1>',
      html: '<svg viewBox="0 0 640 120"><rect class="box" width="100" height="40"/></svg><button onclick="sendPrompt(\'drill down\')">More</button>',
      theme: 'dark',
      themeVars: {
        '--color-text-primary': '#f5f5f5',
        '--color-background-primary': '#101418',
        '--color-series-1': '#5b9dff',
        // Injection attempts must be dropped cleanly
        '--bad-breakout': '#fff; } body { background: url(https://evil.example) } </style><script>alert(1)</script>',
        'background': 'red',
      },
      allowNetwork: true,
    })

    assert.equal(staged.allowNetwork, true)
    const res = await handler(new Request(staged.url))
    assert.equal(res.status, 200)
    const html = await res.text()

    assert.match(html, /data-theme="dark"/)
    assert.match(html, /--color-text-primary:#f5f5f5;/)
    assert.match(html, /--color-background-primary:#101418;/)
    assert.match(html, /--color-series-1:#5b9dff;/)
    assert.match(html, /--color-series-6:/)
    assert.doesNotMatch(html, /--bad-breakout/)
    assert.doesNotMatch(html, /evil\.example/)
    assert.match(html, /ResizeObserver/)
    assert.match(html, /ut:widget-height/)
    assert.match(html, /window\.sendPrompt/)
    assert.match(html, /ut:widget-prompt/)
    // </script> inside widget id must be escaped so it cannot close the runtime script tag
    assert.doesNotMatch(html, /const id = "widget-<\/script>/)
    assert.match(html, /\\u003c\/script>/)

    // Full HTML document passed to buildWidgetDocument still receives runtime injection
    const fullDoc = buildWidgetDocument({ id: 'w-full', html: '<!doctype html><html><head><title>X</title></head><body>Hi</body></html>' })
    assert.match(fullDoc, /window\.sendPrompt/)
    assert.match(fullDoc, /ut:widget-height/)
  } finally {
    store.cleanup()
  }
})

test('setNetwork toggles offline vs online CSP headers live, and revoke/cleanup remove staged directories', async () => {
  const baseDir = mkBase()
  const store = new ArtifactStageStore({ baseDir })
  const handler = makeArtifactHandler(store)

  try {
    const staged = await store.stageWidget({
      id: 'w-net',
      html: '<canvas id="c"></canvas>',
      allowNetwork: false,
    })
    assert.equal(staged.allowNetwork, false)
    assert.equal(store.isNetworkAllowed(staged.token), false)

    // Initially offline CSP
    const offlineRes = await handler(new Request(staged.url))
    assert.equal(offlineRes.status, 200)
    assert.equal(offlineRes.headers.get('content-security-policy'), ARTIFACT_OFFLINE_CSP)
    assert.equal(buildArtifactCsp(false), ARTIFACT_OFFLINE_CSP)
    assert.match(offlineRes.headers.get('content-security-policy') ?? '', /connect-src 'none'/)
    assert.match(offlineRes.headers.get('content-security-policy') ?? '', /img-src 'self' data: blob:/)

    // Toggle online live
    assert.equal(store.setNetwork(staged.token, true), true)
    assert.equal(store.isNetworkAllowed(staged.token), true)
    const onlineRes = await handler(new Request(staged.url))
    assert.equal(onlineRes.status, 200)
    assert.equal(onlineRes.headers.get('content-security-policy'), ARTIFACT_ONLINE_CSP)

    // Toggle back offline live
    assert.equal(store.setNetwork(staged.token, false), true)
    const backOffline = await handler(new Request(staged.url))
    assert.equal(backOffline.headers.get('content-security-policy'), ARTIFACT_OFFLINE_CSP)

    // Unknown token returns false
    assert.equal(store.setNetwork('0'.repeat(32), true), false)
    assert.equal(store.setNetwork('not-a-token', true), false)

    // Revoke removes temp dir and returns 404
    const stagedDir = store.get(staged.token)!.dir
    assert.equal(existsSync(stagedDir), true)
    assert.equal(store.revoke(staged.token), true)
    assert.equal(existsSync(stagedDir), false)
    assert.equal((await handler(new Request(staged.url))).status, 404)
    assert.equal(store.revoke(staged.token), false)

    // Cleanup clears all remaining tokens
    const s2 = await store.stageWidget({ id: 'w2', html: '<p>2</p>' })
    const s2Dir = store.get(s2.token)!.dir
    assert.equal(existsSync(s2Dir), true)
    store.cleanup()
    assert.equal(existsSync(s2Dir), false)
    assert.equal(store.size, 0)
  } finally {
    store.cleanup()
  }
})

test('classifyArtifactRequest permits external http(s) only for online artifact/widget subframes and keeps main frame & selftest strictly locked', async () => {
  const baseDir = mkBase()
  const store = new ArtifactStageStore({ baseDir })

  try {
    const online = await store.stageWidget({ id: 'w-on', html: '<p>on</p>', allowNetwork: true })
    const offline = await store.stageWidget({ id: 'w-off', html: '<p>off</p>', allowNetwork: false })

    const appMain = { url: `${ORIGIN}/`, parent: null }
    const onlineFrame = { url: online.url, parent: appMain }
    const offlineFrame = { url: offline.url, parent: appMain }
    const nestedInOnline = { url: 'about:blank', parent: onlineFrame }
    const srcdocFrame = { url: 'about:srcdoc', parent: appMain }

    // 1. ut-artifact://preview/* itself is allowed directly
    assert.equal(
      classifyArtifactRequest({ url: online.url, frame: appMain, appOrigin: ORIGIN, selftest: false }, store),
      'allow-artifact',
    )

    // 2. Online artifact subframe can load CDN scripts, images, and APIs over https/http
    assert.equal(
      classifyArtifactRequest({ url: 'https://cdnjs.cloudflare.com/ajax/libs/Chart.js/4.4.1/chart.umd.min.js', frame: onlineFrame, appOrigin: ORIGIN, selftest: false }, store),
      'allow-external',
    )
    assert.equal(
      classifyArtifactRequest({ url: 'http://localhost:3000/api/data', frame: onlineFrame, appOrigin: ORIGIN, selftest: false }, store),
      'allow-external',
    )
    // Nested child frame inside online artifact inherits permission
    assert.equal(
      classifyArtifactRequest({ url: 'https://example.com/embed', frame: nestedInOnline, appOrigin: ORIGIN, selftest: false }, store),
      'allow-external',
    )

    // 3. Offline artifact subframe is denied external requests live!
    assert.equal(
      classifyArtifactRequest({ url: 'https://cdnjs.cloudflare.com/ajax/libs/d3/7.8.5/d3.min.js', frame: offlineFrame, appOrigin: ORIGIN, selftest: false }, store),
      'passthrough',
    )
    store.setNetwork(online.token, false)
    assert.equal(
      classifyArtifactRequest({ url: 'https://api.example.com/v1', frame: onlineFrame, appOrigin: ORIGIN, selftest: false }, store),
      'passthrough',
    )
    store.setNetwork(online.token, true)

    // 4. about:srcdoc subframe under ut-app://app/ allows http(s) when !selftest
    assert.equal(
      classifyArtifactRequest({ url: 'https://cdn.jsdelivr.net/npm/chart.js', frame: srcdocFrame, appOrigin: ORIGIN, selftest: false }, store),
      'allow-external',
    )

    // 5. Main frame ut-app://app/ canary fetch MUST stay strictly gated (passthrough -> cancelled)
    assert.equal(
      classifyArtifactRequest({ url: 'https://canary.invalid/x', frame: appMain, appOrigin: ORIGIN, selftest: false }, store),
      'passthrough',
    )
    assert.equal(
      classifyArtifactRequest({ url: 'https://canary.invalid/x', frame: appMain, appOrigin: ORIGIN, selftest: true }, store),
      'passthrough',
    )

    // 6. SELFTEST mode NEVER allows external requests even from artifact/srcdoc frames
    assert.equal(
      classifyArtifactRequest({ url: 'https://cdnjs.cloudflare.com/x.js', frame: onlineFrame, appOrigin: ORIGIN, selftest: true }, store),
      'passthrough',
    )
    assert.equal(
      classifyArtifactRequest({ url: 'https://cdnjs.cloudflare.com/x.js', frame: srcdocFrame, appOrigin: ORIGIN, selftest: true }, store),
      'passthrough',
    )

    // 7. Artifact subframe can NEVER reach ut-app://app/ or non-http(s) protocols like file:// or ws://
    assert.equal(
      classifyArtifactRequest({ url: `${ORIGIN}/index.html`, frame: onlineFrame, appOrigin: ORIGIN, selftest: false }, store),
      'deny-app-cross',
    )
    assert.equal(
      classifyArtifactRequest({ url: 'file:///etc/passwd', frame: onlineFrame, appOrigin: ORIGIN, selftest: false }, store),
      'passthrough',
    )
    assert.equal(
      classifyArtifactRequest({ url: 'ws://127.0.0.1:7840/v1/peer', frame: onlineFrame, appOrigin: ORIGIN, selftest: false }, store),
      'passthrough',
    )
  } finally {
    store.cleanup()
  }
})

test('cleanupStaleArtifactCache removes only stale 32-hex dirs and leaves fresh dirs, foreign entries, and symlinks alone', async () => {
  const baseDir = mkBase()
  mkdirSync(baseDir, { recursive: true, mode: 0o700 })
  const now = 1_750_000_000_000
  const old = new Date(now - ARTIFACT_STALE_AGE_MS - 5000)
  const fresh = new Date(now - 30_000)

  const staleTok = 'a'.repeat(32)
  const freshTok = 'b'.repeat(32)
  const symTok = 'c'.repeat(32)
  mkdirSync(path.join(baseDir, staleTok))
  writeFileSync(path.join(baseDir, staleTok, 'index.html'), 'old')
  mkdirSync(path.join(baseDir, freshTok))
  const foreign = path.join(baseDir, 'keep-me')
  mkdirSync(foreign)
  symlinkSync(foreign, path.join(baseDir, symTok))

  utimesSync(path.join(baseDir, staleTok), old, old)
  utimesSync(path.join(baseDir, freshTok), fresh, fresh)
  utimesSync(foreign, old, old)

  const removed = await cleanupStaleArtifactCache(baseDir, ARTIFACT_STALE_AGE_MS, () => now)
  assert.equal(removed, 1)
  assert.deepEqual(readdirSync(baseDir).sort(), [freshTok, symTok, 'keep-me'].sort())
})
