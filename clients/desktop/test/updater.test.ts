import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { existsSync, mkdtempSync, readFileSync } from 'node:fs'
import http from 'node:http'
import os from 'node:os'
import path from 'node:path'
import {
  compareSemver,
  DesktopUpdater,
  detectAppBundlePath,
  downloadAndVerify,
  fetchReleases,
  isAllowedDownloadUrl,
  MAX_RELEASE_PAGES,
  parseNextLink,
  parseSemver,
  parseSha256Sums,
  pickReleaseUpdate,
  RELEASES_API,
} from '../updater.ts'

test('parseSemver and compareSemver handle strict versions and reject junk', () => {
  assert.deepEqual(parseSemver('0.1.0'), [0, 1, 0])
  assert.deepEqual(parseSemver('client-v0.1.2'), [0, 1, 2])
  assert.equal(parseSemver('0.1'), null)
  assert.equal(parseSemver('0.1.0-beta'), null)
  assert.ok((compareSemver('0.1.2', '0.1.1') ?? 0) > 0)
  assert.ok((compareSemver('0.2.0', '0.1.9') ?? 0) > 0)
  assert.ok((compareSemver('1.0.0', '0.9.9') ?? 0) > 0)
  assert.equal(compareSemver('0.1.1', '0.1.1'), 0)
  assert.ok((compareSemver('0.1.0', '0.1.1') ?? 0) < 0)
})

test('isAllowedDownloadUrl allows only HTTPS GitHub release hosts', () => {
  assert.equal(isAllowedDownloadUrl('https://github.com/SizeSStudio/SStudioBot/releases/download/client-v0.1.1/SStudioBot-0.1.1-unsigned.dmg'), true)
  assert.equal(isAllowedDownloadUrl('https://objects.githubusercontent.com/github-production-release-asset/foo'), true)
  assert.equal(isAllowedDownloadUrl('https://release-assets.githubusercontent.com/foo'), true)
  assert.equal(isAllowedDownloadUrl('http://github.com/SizeSStudio/SStudioBot/releases'), false)
  assert.equal(isAllowedDownloadUrl('https://evil.example/SStudioBot-0.1.1-unsigned.dmg'), false)
  assert.equal(isAllowedDownloadUrl('https://user:pass' + '@github.com/foo'), false)
  assert.equal(isAllowedDownloadUrl('file:///etc/passwd'), false)
})

test('parseSha256Sums matches exact filename and rejects malformed hashes', () => {
  const hashA = 'a'.repeat(64)
  const hashB = 'b'.repeat(64)
  const text = `${hashA}  SStudioBot-0.1.1-unsigned.dmg\n${hashB} *artifacts/SStudioBot-0.1.1-debug.apk\n`
  assert.equal(parseSha256Sums(text, 'SStudioBot-0.1.1-unsigned.dmg'), hashA)
  assert.equal(parseSha256Sums(text, 'SStudioBot-0.1.1-debug.apk'), hashB)
  assert.equal(parseSha256Sums(text, 'other.dmg'), null)
  assert.equal(parseSha256Sums('notahash  SStudioBot-0.1.1-unsigned.dmg', 'SStudioBot-0.1.1-unsigned.dmg'), null)
})

test('pickReleaseUpdate selects newest client-v* UnTread release and ignores retired SStudioBot DMGs', () => {
  const legacyOnly = [
    {
      tag_name: 'client-v0.1.2',
      html_url: 'https://github.com/SizeSStudio/SStudioBot/releases/tag/client-v0.1.2',
      assets: [
        { name: 'SStudioBot-0.1.2-unsigned.dmg', browser_download_url: 'https://github.com/SizeSStudio/SStudioBot/releases/download/client-v0.1.2/SStudioBot-0.1.2-unsigned.dmg' },
        { name: 'SHA256SUMS.txt', browser_download_url: 'https://github.com/SizeSStudio/SStudioBot/releases/download/client-v0.1.2/SHA256SUMS.txt' },
      ],
    },
  ]
  assert.equal(pickReleaseUpdate(legacyOnly, '0.1.0', 'darwin'), null)

  const utReleases = [
    {
      tag_name: 'client-v0.2.0',
      html_url: 'https://github.com/SizeSStudio/SStudioBot/releases/tag/client-v0.2.0',
      assets: [{ name: 'UnTread-0.2.0-unsigned.dmg', browser_download_url: 'https://github.com/SizeSStudio/SStudioBot/releases/download/client-v0.2.0/UnTread-0.2.0-unsigned.dmg' }],
    },
    {
      tag_name: 'client-v0.4.0',
      draft: true,
      assets: [{ name: 'UnTread-0.4.0-unsigned.dmg', browser_download_url: 'https://github.com/SizeSStudio/SStudioBot/releases/download/client-v0.4.0/UnTread-0.4.0-unsigned.dmg' }],
    },
    {
      tag_name: 'client-v0.3.0',
      html_url: 'https://github.com/SizeSStudio/SStudioBot/releases/tag/client-v0.3.0',
      assets: [
        { name: 'UnTread-0.3.0-unsigned.dmg', browser_download_url: 'https://github.com/SizeSStudio/SStudioBot/releases/download/client-v0.3.0/UnTread-0.3.0-unsigned.dmg' },
        { name: 'SHA256SUMS.txt', browser_download_url: 'https://github.com/SizeSStudio/SStudioBot/releases/download/client-v0.3.0/SHA256SUMS.txt' },
      ],
    },
  ]
  const utFound = pickReleaseUpdate(utReleases, '0.2.0', 'darwin')
  assert.ok(utFound)
  assert.equal(utFound.version, '0.3.0')
  assert.equal(utFound.assetName, 'UnTread-0.3.0-unsigned.dmg')
  assert.ok(utFound.sumsUrl?.endsWith('SHA256SUMS.txt'))

  assert.equal(pickReleaseUpdate(utReleases, '0.3.0', 'darwin'), null)
  assert.equal(pickReleaseUpdate(utReleases, '0.2.0', 'linux'), null)
})

test('detectAppBundlePath identifies packaged UnTread.app and ignores legacy SStudioBot.app / dev Electron.app', () => {
  assert.equal(detectAppBundlePath('/Applications/UnTread.app/Contents/MacOS/UnTread', 'darwin'), '/Applications/UnTread.app')
  assert.equal(detectAppBundlePath('/Applications/SStudioBot.app/Contents/MacOS/SStudioBot', 'darwin'), null)
  assert.equal(detectAppBundlePath('/Users/example/node_modules/electron/dist/Electron.app/Contents/MacOS/Electron', 'darwin'), null)
  assert.equal(detectAppBundlePath('/usr/bin/ut', 'linux'), null)
})

test('RELEASES_API requests per_page=100 and parseNextLink extracts RFC 8288 rel=next URLs', () => {
  assert.match(RELEASES_API, /\?per_page=100$/)
  assert.equal(MAX_RELEASE_PAGES, 3)
  assert.equal(
    parseNextLink(
      '<https://api.github.com/repositories/1/releases?per_page=100&page=2>; rel="next", <https://api.github.com/repositories/1/releases?per_page=100&page=5>; rel="last"',
    ),
    'https://api.github.com/repositories/1/releases?per_page=100&page=2',
  )
  assert.equal(parseNextLink('<https://api.github.com/repositories/1/releases?page=1>; rel="prev"'), null)
  assert.equal(parseNextLink('<https://api.github.com/repositories/1/releases?page=3>; rel=next'), 'https://api.github.com/repositories/1/releases?page=3')
  assert.equal(parseNextLink(null), null)
})

test('fetchReleases follows Link rel=next up to 3 pages so non-client tags never hide client-v* releases, and ignores evil Link hosts', async () => {
  const seenPages: string[] = []
  let port = 0
  const server = http.createServer((req, res) => {
    const u = new URL(req.url ?? '/', `http://127.0.0.1:${port}`)
    const page = u.searchParams.get('page') ?? '1'
    seenPages.push(page)
    if (u.pathname === '/evil-link') {
      res.writeHead(200, {
        'content-type': 'application/json',
        link: '<https://evil.example/releases?page=2>; rel="next"',
      })
      res.end(JSON.stringify([{ tag_name: 'hub-v1.0.0', assets: [] }]))
      return
    }
    if (page === '1') {
      res.writeHead(200, {
        'content-type': 'application/json',
        link: `<http://127.0.0.1:${port}/releases?per_page=100&page=2>; rel="next"`,
      })
      res.end(JSON.stringify([{ tag_name: 'hub-v0.9.1', assets: [] }]))
    } else if (page === '2') {
      res.writeHead(200, {
        'content-type': 'application/json',
        link: `<http://127.0.0.1:${port}/releases?per_page=100&page=3>; rel="next"`,
      })
      res.end(JSON.stringify([{ tag_name: 'node-v0.9.2', assets: [] }]))
    } else if (page === '3') {
      res.writeHead(200, {
        'content-type': 'application/json',
        link: `<http://127.0.0.1:${port}/releases?per_page=100&page=4>; rel="next"`,
      })
      res.end(JSON.stringify([
        {
          tag_name: 'client-v0.8.0',
          html_url: `http://127.0.0.1:${port}/releases/tag/client-v0.8.0`,
          assets: [
            { name: 'UnTread-0.8.0-unsigned.dmg', browser_download_url: `http://127.0.0.1:${port}/download/UnTread-0.8.0-unsigned.dmg` },
            { name: 'SHA256SUMS.txt', browser_download_url: `http://127.0.0.1:${port}/download/SHA256SUMS.txt` },
          ],
        },
      ]))
    } else {
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify([{ tag_name: 'client-v9.9.9', assets: [] }]))
    }
  })
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r))
  port = (server.address() as { port: number }).port
  const extraHosts = new Set(['127.0.0.1'])
  try {
    const releases = await fetchReleases({ apiUrl: `http://127.0.0.1:${port}/releases?per_page=100`, extraHosts })
    assert.deepEqual(seenPages, ['1', '2', '3'])
    const found = pickReleaseUpdate(releases, '0.2.1', 'darwin', extraHosts)
    assert.ok(found)
    assert.equal(found.version, '0.8.0')

    // Untrusted next link is ignored (never fetches evil.example)
    const evilBatch = await fetchReleases({ apiUrl: `http://127.0.0.1:${port}/evil-link`, extraHosts })
    assert.equal(evilBatch.length, 1)
  } finally {
    server.close()
  }
})

test('DesktopUpdater.check + quitAndInstall verifies SHA-256 and opens verified DMG when not inside UnTread.app', async () => {
  const payload = Buffer.from('mock-untread-dmg-0-8-1')
  const sha = createHash('sha256').update(payload).digest('hex')
  let port = 0
  const server = http.createServer((req, res) => {
    if (req.url === '/releases') {
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify([
        {
          tag_name: 'client-v0.8.1',
          html_url: `http://127.0.0.1:${port}/tag/client-v0.8.1`,
          assets: [
            { name: 'UnTread-0.8.1-unsigned.dmg', browser_download_url: `http://127.0.0.1:${port}/UnTread-0.8.1-unsigned.dmg` },
            { name: 'SHA256SUMS.txt', browser_download_url: `http://127.0.0.1:${port}/SHA256SUMS.txt` },
          ],
        },
      ]))
      return
    }
    if (req.url === '/SHA256SUMS.txt') {
      res.writeHead(200, { 'content-type': 'text/plain' })
      res.end(`${sha}  UnTread-0.8.1-unsigned.dmg\n`)
      return
    }
    if (req.url === '/UnTread-0.8.1-unsigned.dmg') {
      res.writeHead(200, { 'content-length': String(payload.byteLength) })
      res.end(payload)
      return
    }
    res.writeHead(404).end()
  })
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r))
  port = (server.address() as { port: number }).port
  const cacheDir = mkdtempSync(path.join(os.tmpdir(), 'ut-upd-e2e-'))
  const extraHosts = new Set(['127.0.0.1'])
  const opened: string[] = []
  try {
    const upd = new DesktopUpdater({
      currentVersion: '0.2.1',
      cacheDir,
      apiUrl: `http://127.0.0.1:${port}/releases`,
      extraHosts,
      platform: 'darwin',
      openPath: async (f) => { opened.push(f); return '' },
      quitApp: () => {},
    })
    const st1 = await upd.check()
    assert.equal(st1.status, 'available')
    assert.equal(st1.latestVersion, '0.8.1')

    const st2 = await upd.quitAndInstall()
    assert.equal(st2.status, 'ready')
    assert.equal(opened.length, 1)
    assert.equal(path.basename(opened[0]!), 'UnTread-0.8.1-unsigned.dmg')

    // Calling quitAndInstall again re-opens the already-verified cached DMG cleanly
    const st3 = await upd.quitAndInstall()
    assert.equal(st3.status, 'ready')
    assert.equal(opened.length, 2)
  } finally {
    server.close()
  }
})

test('downloadAndVerify enforces exact SHA-256 and deletes tampered files', async () => {
  const payload = Buffer.from('mock-dmg-bytes-for-sbot-updater-test')
  const goodSha = createHash('sha256').update(payload).digest('hex')
  const server = http.createServer((_req, res) => {
    res.writeHead(200, { 'content-length': String(payload.byteLength) })
    res.end(payload)
  })
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r))
  const port = (server.address() as { port: number }).port
  const dir = mkdtempSync(path.join(os.tmpdir(), 'sbot-upd-'))
  const extraHosts = new Set(['127.0.0.1'])
  try {
    const pcts: number[] = []
    const okPath = await downloadAndVerify(`http://127.0.0.1:${port}/pkg.dmg`, dir, 'SStudioBot-0.1.1-unsigned.dmg', goodSha, {
      extraHosts,
      onProgress: (p) => pcts.push(p),
    })
    assert.deepEqual(readFileSync(okPath), payload)
    assert.equal(pcts.at(-1), 100)

    const badSha = 'f'.repeat(64)
    await assert.rejects(
      () => downloadAndVerify(`http://127.0.0.1:${port}/pkg.dmg`, dir, 'bad.dmg', badSha, { extraHosts }),
      /SHA-256 校验未通过/,
    )
    assert.equal(existsSync(path.join(dir, 'bad.dmg')), false)
  } finally {
    server.close()
  }
})
