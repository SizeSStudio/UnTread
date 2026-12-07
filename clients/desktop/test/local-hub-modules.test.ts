// Unit tests for the four flat desktop local-hub modules and facade re-export parity.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import http from 'node:http'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import { test } from 'node:test'
import * as localHubFacade from '../local-hub.ts'
import {
  archiveMigratedDataDir,
  augmentedPath,
  DEFAULT_LOCAL_PROXY_PORT,
  DEFAULT_LOCAL_RELAY_PORT,
  ensureLocalHubDirs,
  ensureLocalHubKey,
  formatBackupStamp,
  hasLocalHubData,
  listMigratedBackups,
  LOCAL_HUB_SUBDIRS,
  prepareLocalHubConfigs,
  readExistingHubPk,
  readRelayYamlPort,
  readSavedLocalHubMeta,
  redactLogText,
  resolveHubDbPath,
  resolveLocalLarkHome,
  resolveRuntimeRoot,
  saveLocalHubMeta,
  updateConsoleRelayYaml,
  upsertRelayToken,
} from '../local-hub-bootstrap.ts'
import {
  adminSocketRequest,
  collectRelayPortCandidates,
  normalizePairInviteResponse,
  pickFreePort,
  probeHealthz,
  probeHttpOk,
} from '../local-hub-probe.ts'
import {
  computeRestartBackoffMs,
  MAX_CRASH_RETRIES,
  stopChild,
} from '../local-hub-process.ts'
import {
  coerceLegacyKbDomain,
  DEFAULT_LOCAL_KB_INSPECTOR_PORT,
  ensureLocalKbConfig,
  expandTildePath,
  extractKbMounts,
  LocalKbController,
  normalizeKbMountDomain,
  parseKbIngestSummary,
  resolveKbPathField,
  resolveLocalKbConfigPath,
} from '../local-kb.ts'

test('local-hub.ts facade re-exports all compatibility symbols identically', () => {
  assert.equal(localHubFacade.DEFAULT_LOCAL_RELAY_PORT, DEFAULT_LOCAL_RELAY_PORT)
  assert.equal(localHubFacade.DEFAULT_LOCAL_PROXY_PORT, DEFAULT_LOCAL_PROXY_PORT)
  assert.equal(localHubFacade.DEFAULT_LOCAL_KB_INSPECTOR_PORT, DEFAULT_LOCAL_KB_INSPECTOR_PORT)
  assert.equal(localHubFacade.augmentedPath, augmentedPath)
  assert.equal(localHubFacade.resolveLocalLarkHome, resolveLocalLarkHome)
  assert.equal(localHubFacade.resolveRuntimeRoot, resolveRuntimeRoot)
  assert.equal(localHubFacade.ensureLocalHubKey, ensureLocalHubKey)
  assert.equal(localHubFacade.readExistingHubPk, readExistingHubPk)
  assert.equal(localHubFacade.upsertRelayToken, upsertRelayToken)
  assert.equal(localHubFacade.updateConsoleRelayYaml, updateConsoleRelayYaml)
  assert.equal(localHubFacade.listMigratedBackups, listMigratedBackups)
  assert.equal(localHubFacade.hasLocalHubData, hasLocalHubData)
  assert.equal(localHubFacade.pickFreePort, pickFreePort)
  assert.equal(localHubFacade.adminSocketRequest, adminSocketRequest)
  assert.equal(localHubFacade.resolveLocalKbConfigPath, resolveLocalKbConfigPath)
  assert.equal(localHubFacade.ensureLocalKbConfig, ensureLocalKbConfig)
  assert.equal(typeof localHubFacade.LocalHubManager, 'function')
})

test('local-hub-bootstrap redacts secrets, initializes dirs/configs, resolves db & metadata, and archives backups', () => {
  const redacted = redactLogText('auth Bearer token1234567890 key sk-testsecretvalue999 RELAY_TOKEN="abc123" ok')
  assert.doesNotMatch(redacted, /token1234567890|sk-testsecretvalue999|abc123/)
  assert.match(redacted, /\[redacted\]/)
  assert.match(redacted, /RELAY_TOKEN=\[redacted\]/)

  assert.equal(formatBackupStamp(new Date(2026, 0, 5, 9, 4, 7)), '20260105-090407')

  const root = mkdtempSync(path.join(os.tmpdir(), 'ut-lh-boot-'))
  try {
    const dataDir = path.join(root, 'local-hub')
    assert.equal(hasLocalHubData(dataDir), false)
    ensureLocalHubDirs(dataDir)
    for (const sub of LOCAL_HUB_SUBDIRS) {
      assert.equal(existsSync(path.join(dataDir, sub)), true, `missing subdir ${sub}`)
    }

    // resolveHubDbPath falls back to legacy sbot.db only when ut.db is absent
    assert.equal(resolveHubDbPath(dataDir), path.join(dataDir, 'db', 'ut.db'))
    writeFileSync(path.join(dataDir, 'db', 'sbot.db'), '')
    assert.equal(resolveHubDbPath(dataDir), path.join(dataDir, 'db', 'sbot.db'))
    writeFileSync(path.join(dataDir, 'db', 'ut.db'), '')
    assert.equal(resolveHubDbPath(dataDir), path.join(dataDir, 'db', 'ut.db'))
    assert.equal(hasLocalHubData(dataDir), true)

    const { hubPk } = ensureLocalHubKey(path.join(dataDir, 'keys'))
    assert.equal(readExistingHubPk(dataDir), hubPk)

    const { relayYaml, tokenHash } = prepareLocalHubConfigs(dataDir, hubPk, 18912)
    assert.equal(readRelayYamlPort(dataDir), 18912)
    assert.match(readFileSync(relayYaml, 'utf8'), new RegExp(tokenHash))
    assert.equal(existsSync(path.join(dataDir, 'config', 'channels.yaml')), true)
    assert.match(readFileSync(path.join(dataDir, 'config', 'console.yaml'), 'utf8'), /ws:\/\/127\.0\.0\.1:18912\/v1\/hub/)

    saveLocalHubMeta(dataDir, 18912, 'launchd')
    assert.deepEqual(readSavedLocalHubMeta(dataDir), { port: 18912, managedBy: 'launchd' })

    const backup = archiveMigratedDataDir(dataDir, new Date(2026, 11, 3, 12, 30, 45))
    assert.equal(existsSync(dataDir), false)
    assert.equal(existsSync(backup), true)
    assert.deepEqual(listMigratedBackups(dataDir), [backup])
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('local-hub-probe deduplicates relay port candidates, normalizes pair invites, and probes HTTP endpoints', async () => {
  const root = mkdtempSync(path.join(os.tmpdir(), 'ut-lh-probe-'))
  try {
    const dataDir = path.join(root, 'local-hub')
    mkdirSync(dataDir, { recursive: true })
    saveLocalHubMeta(dataDir, 17901, 'embedded')
    writeFileSync(path.join(dataDir, 'local-relay.yaml'), 'listen: { host: 127.0.0.1, port: 17902 }\n')

    assert.deepEqual(collectRelayPortCandidates(dataDir, 17902), [17901, 17902, DEFAULT_LOCAL_RELAY_PORT])
    assert.deepEqual(collectRelayPortCandidates(dataDir, 0), [17901, 17902, DEFAULT_LOCAL_RELAY_PORT])

    assert.equal(
      normalizePairInviteResponse({ code: 'v1.abc123', link: 'sstudiobot://pair#v1.other' }),
      'untread://pair#v1.abc123',
    )
    assert.equal(
      normalizePairInviteResponse({ link: 'sstudiobot://pair#v1.legacy' }),
      'untread://pair#v1.legacy',
    )
    assert.throws(() => normalizePairInviteResponse({ link: 'https://example.invalid' }), /无效的配对链接/)

    // Real loopback HTTP probe + pickFreePort fallback on occupied port
    const server = http.createServer((req, res) => {
      res.statusCode = req.url === '/healthz' ? 200 : 503
      res.end('ok')
    })
    await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', () => resolve()))
    const addr = server.address() as net.AddressInfo
    try {
      assert.equal(await probeHealthz(addr.port, 1000), true)
      assert.equal(await probeHttpOk(addr.port, '/other', 1000), false)
      const fallback = await pickFreePort(addr.port)
      assert.notEqual(fallback, addr.port)
      assert.ok(fallback >= 1024 && fallback <= 65535)
    } finally {
      await new Promise<void>((resolve) => server.close(() => resolve()))
    }
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('local-hub-process computes exponential backoff and terminates child processes cleanly', async () => {
  assert.equal(MAX_CRASH_RETRIES, 3)
  assert.equal(computeRestartBackoffMs(1), 1500)
  assert.equal(computeRestartBackoffMs(2), 3000)
  assert.equal(computeRestartBackoffMs(3), 6000)

  await stopChild(null, 500)
  const child = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { stdio: 'ignore' })
  await stopChild(child, 2000)
  assert.ok(child.exitCode !== null || child.signalCode !== null)
})

test('local-kb resolves config precedence, extracts deduplicated mounts, parses ingest output, and updates mounts', async () => {
  const root = mkdtempSync(path.join(os.tmpdir(), 'ut-lh-kb-'))
  try {
    const dataDir = path.join(root, 'local-hub')
    const userHome = path.join(root, 'home')
    mkdirSync(dataDir, { recursive: true })
    mkdirSync(userHome, { recursive: true })

    assert.equal(expandTildePath('~', userHome), userHome)
    assert.equal(expandTildePath('~/docs', userHome), path.join(userHome, 'docs'))
    assert.equal(resolveKbPathField('./kb.sqlite', dataDir, userHome), path.join(dataDir, 'kb.sqlite'))
    assert.equal(resolveKbPathField('~/kb.sqlite', dataDir, userHome), path.join(userHome, 'kb.sqlite'))

    // Config path precedence: ~/.config/ut/kb.json > ~/.config/sbot/kb.json > <dataDir>/kb.json
    assert.equal(resolveLocalKbConfigPath(dataDir, userHome), path.join(dataDir, 'kb.json'))
    const createdCfg = ensureLocalKbConfig(dataDir, userHome)
    assert.equal(createdCfg, path.join(dataDir, 'kb.json'))
    if (process.platform !== 'win32') {
      assert.equal(statSync(createdCfg).mode & 0o777, 0o600)
    }

    const sbotCfgDir = path.join(userHome, '.config', 'sbot')
    mkdirSync(sbotCfgDir, { recursive: true })
    writeFileSync(path.join(sbotCfgDir, 'kb.json'), '{"dbPath":"./sbot.sqlite"}\n')
    assert.equal(resolveLocalKbConfigPath(dataDir, userHome), path.join(sbotCfgDir, 'kb.json'))

    const utCfgDir = path.join(userHome, '.config', 'ut')
    mkdirSync(utCfgDir, { recursive: true })
    writeFileSync(path.join(utCfgDir, 'kb.json'), '{"dbPath":"./ut.sqlite"}\n')
    assert.equal(resolveLocalKbConfigPath(dataDir, userHome), path.join(utCfgDir, 'kb.json'))

    // Pure extractKbMounts deduplication across tilde and expanded paths
    const mounts = extractKbMounts(
      {
        repoRoots: [{ path: '~/repo', domain: 'work:main' }],
        wikiMounts: [{ path: path.join(userHome, 'repo'), defaultDomain: 'study:ai' }, { path: '~/wiki', defaultDomain: 'study:ai' }],
        folderMounts: [{ path: '~/docs', domain: 'ref:external', category: 'notes' }],
      },
      userHome,
    )
    assert.deepEqual(mounts, [
      { path: '~/repo', domain: 'work:main', category: 'repo_doc' },
      { path: '~/wiki', domain: 'study:ai', category: 'wiki_note' },
      { path: '~/docs', domain: 'ref:external', category: 'notes' },
    ])

    assert.equal(
      parseKbIngestSummary('noise\nElapsed: 120ms\nEntities: 4\nEvents: 9\n'),
      'Elapsed: 120ms | Entities: 4 | Events: 9',
    )
    assert.equal(parseKbIngestSummary('no metrics'), '知识库扫描已完成')

    // LocalKbController mount validation & git vs folder classification
    const freshHome = path.join(root, 'fresh-home')
    mkdirSync(freshHome, { recursive: true })
    let restartedCount = 0
    const ctrl = new LocalKbController({
      dataDir,
      userHome: freshHome,
      nodeExec: process.execPath,
      resolveRoot: () => resolveRuntimeRoot(),
      isNodeRunning: () => false,
      restartLocalNodeIfRunning: async () => { restartedCount++ },
    })

    const missingRes = await ctrl.addKbMount(path.join(root, 'does-not-exist'))
    assert.equal(missingRes.ok, false)

    const singleFile = path.join(root, 'single.md')
    writeFileSync(singleFile, '# hi\n')
    const fileRes = await ctrl.addKbMount(singleFile)
    assert.equal(fileRes.ok, false)

    const gitRepo = path.join(root, 'sample-repo')
    mkdirSync(path.join(gitRepo, '.git'), { recursive: true })
    const addRepo = await ctrl.addKbMount(gitRepo, 'work:untread')
    assert.equal(addRepo.ok, true)
    assert.equal(addRepo.info.mounts.some((m) => m.path === gitRepo && m.category === 'repo_doc'), true)

    const plainDir = path.join(root, 'sample-folder')
    mkdirSync(plainDir, { recursive: true })
    const addFolder = await ctrl.addKbMount(plainDir, 'work:main')
    assert.equal(addFolder.ok, true)
    assert.equal(addFolder.info.mounts.some((m) => m.path === plainDir && m.category === 'office_doc'), true)

    const emptyRemove = await ctrl.removeKbMount('   ')
    assert.equal(emptyRemove.ok, false)

    const removedRepo = await ctrl.removeKbMount(gitRepo)
    assert.equal(removedRepo.ok, true)
    assert.equal(removedRepo.info.mounts.some((m) => m.path === gitRepo), false)
    assert.equal(restartedCount, 3)

    // P0-2 privacy fix: bare 'personal'/'work' domain normalization + rejection of invalid domains
    assert.equal(normalizeKbMountDomain('personal'), 'study:personal')
    assert.equal(normalizeKbMountDomain('PERSONAL'), 'study:personal')
    assert.equal(normalizeKbMountDomain('private'), 'study:personal')
    assert.equal(normalizeKbMountDomain('private_self'), 'study:personal')
    assert.equal(normalizeKbMountDomain('self'), 'study:personal')
    assert.equal(normalizeKbMountDomain('personal:diary'), 'study:personal')
    assert.equal(normalizeKbMountDomain('work'), 'work:main')
    assert.equal(normalizeKbMountDomain('work:untread'), 'work:untread')
    assert.equal(normalizeKbMountDomain('study:personal'), 'study:personal')
    assert.equal(normalizeKbMountDomain(undefined), 'work:main')
    assert.equal(normalizeKbMountDomain(''), 'work:main')
    assert.equal(normalizeKbMountDomain('bogus-domain'), null)
    assert.equal(normalizeKbMountDomain('work:../../bad'), null)
    assert.equal(coerceLegacyKbDomain('my_private_notes'), 'study:personal')

    const privDir = path.join(root, 'private-diary')
    mkdirSync(privDir, { recursive: true })
    const addPriv = await ctrl.addKbMount(privDir, 'personal')
    assert.equal(addPriv.ok, true)
    assert.equal(
      addPriv.info.mounts.some((m) => m.path === privDir && m.domain === 'study:personal'),
      true,
      'bare "personal" mount must be normalized and persisted as "study:personal"',
    )
    const savedCfg = JSON.parse(readFileSync(addPriv.info.configPath, 'utf8')) as {
      folderMounts?: Array<{ path: string; domain: string }>
    }
    assert.equal(
      savedCfg.folderMounts?.some((f) => f.path === privDir && f.domain === 'study:personal'),
      true,
    )

    // Invalid domain rejected cleanly
    const badDom = await ctrl.addKbMount(privDir, 'not-a-valid-domain')
    assert.equal(badDom.ok, false)

    // Re-mounting an existing work folder as 'personal' upgrades its persisted domain to 'study:personal'
    const upgradePriv = await ctrl.addKbMount(plainDir, 'personal')
    assert.equal(upgradePriv.ok, true)
    assert.equal(
      upgradePriv.info.mounts.some((m) => m.path === plainDir && m.domain === 'study:personal'),
      true,
    )

    // Legacy bare 'personal' / 'work' in kb.json are normalized on read and repaired on disk
    const legacyMounts = extractKbMounts(
      {
        repoRoots: [{ path: '~/legacy-work', domain: 'work' }],
        wikiMounts: [{ path: '~/legacy-wiki', defaultDomain: 'personal' }],
        folderMounts: [{ path: '~/legacy-priv', domain: 'personal' }],
      },
      userHome,
    )
    assert.deepEqual(
      legacyMounts.map((m) => m.domain),
      ['work:main', 'study:personal', 'study:personal'],
    )

    // P0-3: external 17842 browser inspector is retired
    assert.equal(ctrl.kbInfo().hasInspector, false)
    const inspRes = await ctrl.openKbInspector()
    assert.equal(inspRes.ok, false)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})
