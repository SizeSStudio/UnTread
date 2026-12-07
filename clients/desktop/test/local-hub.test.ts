// Real loopback tests for built-in zero-VPS LocalHubManager (Wave 3).
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { decodePairCode, UT_PAIR_LINK_PREFIX } from '../../../protocol/pair.ts'
import {
  adminSocketRequest,
  augmentedPath,
  ensureLocalHubKey,
  ensureLocalKbConfig,
  LocalHubManager,
  resolveLocalLarkHome,
  resolveRuntimeRoot,
  updateConsoleRelayYaml,
  upsertRelayToken,
} from '../local-hub.ts'

test('ensureLocalHubKey creates 0600 x25519 key once and stays stable across calls', () => {
  const root = mkdtempSync(path.join(os.tmpdir(), 'ut-lh-key-'))
  try {
    const keysDir = path.join(root, 'keys')
    const a = ensureLocalHubKey(keysDir)
    const b = ensureLocalHubKey(keysDir)
    assert.match(a.hubPk, /^[A-Za-z0-9_-]{43}$/)
    assert.equal(b.hubPk, a.hubPk)
    const f = path.join(keysDir, 'hub.key')
    assert.equal(statSync(f).mode & 0o777, 0o600)
    assert.match(readFileSync(f, 'utf8'), /^x25519:[A-Za-z0-9_-]{43}\n$/)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('upsertRelayToken preserves existing user secrets and returns exact sha256 hash', () => {
  const root = mkdtempSync(path.join(os.tmpdir(), 'ut-lh-sec-'))
  try {
    const file = path.join(root, 'secrets.env')
    writeFileSync(file, 'MY_LLM_KEY="demo-placeholder-001"\nRELAY_TOKEN="old-value"\nOTHER=1\n', { mode: 0o600 })
    const { tokenHash } = upsertRelayToken(file)
    assert.match(tokenHash, /^[0-9a-f]{64}$/)
    const content = readFileSync(file, 'utf8')
    assert.match(content, /^MY_LLM_KEY="demo-placeholder-001"$/m)
    assert.match(content, /^OTHER=1$/m)
    assert.doesNotMatch(content, /old-value/)
    const m = /^RELAY_TOKEN="([^"]+)"$/m.exec(content)
    assert.ok(m)
    assert.equal(createHash('sha256').update(m[1]!).digest('hex'), tokenHash)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('updateConsoleRelayYaml creates quiet defaults and preserves existing keys on update', () => {
  const fresh = updateConsoleRelayYaml(null, 'ws://127.0.0.1:17840/v1/hub')
  assert.match(fresh, /relay:\n  enabled: true\n  url: ws:\/\/127\.0\.0\.1:17840\/v1\/hub/)
  assert.match(fresh, /mcp_open: false/)

  const existing = 'owners:\n  - me\nrelay:\n  enabled: false\n  url: ws://127.0.0.1:7840/v1/hub\nfcm:\n  enabled: true\n'
  const updated = updateConsoleRelayYaml(existing, 'ws://127.0.0.1:18888/v1/hub')
  assert.match(updated, /owners:\n  - me/)
  assert.match(updated, /relay:\n  enabled: true\n  url: ws:\/\/127\.0\.0\.1:18888\/v1\/hub/)
  assert.match(updated, /fcm:\n  enabled: true/)
})

test('resolveLocalLarkHome handles isolated, host reuse, and default branches; augmentedPath dedupes CLI dirs', () => {
  const root = mkdtempSync(path.join(os.tmpdir(), 'ut-lh-lark-'))
  try {
    const dataDir = path.join(root, 'local-hub')
    const userHome = path.join(root, 'host-home')
    mkdirSync(dataDir, { recursive: true })
    mkdirSync(userHome, { recursive: true })

    // Branch 3: neither isolated nor host ~/.lark-cli/config.json exists → isolated dataDir/lark
    assert.deepEqual(resolveLocalLarkHome(dataDir, userHome), {
      larkHome: path.join(dataDir, 'lark'),
      reusedHostHome: false,
    })

    // Branch 2: host ~/.lark-cli/config.json exists, isolated does not → reuse userHome
    mkdirSync(path.join(userHome, '.lark-cli'), { recursive: true })
    writeFileSync(path.join(userHome, '.lark-cli', 'config.json'), '{}')
    assert.deepEqual(resolveLocalLarkHome(dataDir, userHome), {
      larkHome: userHome,
      reusedHostHome: true,
    })

    // Branch 1: isolated dataDir/lark/.lark-cli/config.json exists → prefer isolated even when host exists
    mkdirSync(path.join(dataDir, 'lark', '.lark-cli'), { recursive: true })
    writeFileSync(path.join(dataDir, 'lark', '.lark-cli', 'config.json'), '{}')
    assert.deepEqual(resolveLocalLarkHome(dataDir, userHome), {
      larkHome: path.join(dataDir, 'lark'),
      reusedHostHome: false,
    })

    // augmentedPath preserves existing PATH, adds all expected dirs, and deduplicates
    const p = augmentedPath(`/usr/bin${path.delimiter}/opt/homebrew/bin${path.delimiter}/usr/bin`, userHome)
    const parts = p.split(path.delimiter)
    assert.equal(parts.filter((x) => x === '/usr/bin').length, 1)
    assert.equal(parts.filter((x) => x === '/opt/homebrew/bin').length, 1)
    for (const expected of [
      '/opt/ut/bin',
      '/opt/sbot/bin',
      '/opt/homebrew/bin',
      '/usr/local/bin',
      path.join(userHome, '.local', 'bin'),
      path.join(userHome, '.npm-global', 'bin'),
    ]) {
      assert.ok(parts.includes(expected), `expected ${expected} in PATH: ${p}`)
    }
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('resolveRuntimeRoot rejects app.asar without unpacked twin, falls back to app.asar.unpacked, and package:mac disables asar', () => {
  const pkg = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8')) as {
    scripts?: Record<string, string>
  }
  assert.match(pkg.scripts?.['package:mac'] ?? '', /--no-asar\b/)

  const root = mkdtempSync(path.join(os.tmpdir(), 'ut-lh-asar-'))
  try {
    const asarFrom = path.join(root, 'app.asar', 'clients', 'desktop')
    assert.throws(() => resolveRuntimeRoot(asarFrom), /app\.asar/)

    const unpacked = path.join(root, 'app.asar.unpacked')
    mkdirSync(path.join(unpacked, 'hub', 'src'), { recursive: true })
    mkdirSync(path.join(unpacked, 'relay', 'src'), { recursive: true })
    writeFileSync(path.join(unpacked, 'hub', 'src', 'main.ts'), '')
    writeFileSync(path.join(unpacked, 'relay', 'src', 'main.ts'), '')
    assert.equal(resolveRuntimeRoot(asarFrom), unpacked)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('LocalHubManager boots real loopback relay + hub + built-in KB node, mints untread:// pair link, mounts/ingests KB, stops cleanly with zero orphans', async () => {
  // Keep tmp path short so macOS Unix socket paths (hub-admin.sock / ctl.sock) stay well below 104 bytes
  const userData = mkdtempSync(path.join(os.tmpdir(), 'ut-lh-'))
  const dataDir = path.join(userData, 'local-hub')
  const fakeHome = path.join(userData, 'h')
  mkdirSync(fakeHome, { recursive: true })
  const progress: string[] = []
  const mgr = new LocalHubManager({
    dataDir,
    nodeExec: process.execPath,
    userHome: fakeHome,
    preferredPort: 0,
    onProgress: (s) => progress.push(s),
  })

  try {
    assert.equal(mgr.status().state, 'stopped')
    assert.equal(mgr.status().hasExistingData, false)

    const { link, port, hubPk } = await mgr.requestPairLink()
    assert.ok(link.startsWith(UT_PAIR_LINK_PREFIX), `expected untread://pair# link, got ${link}`)
    const parsed = decodePairCode(link)
    assert.equal(parsed.hub_pk, hubPk)
    assert.equal(parsed.role, 'client')
    assert.equal(parsed.relay, `ws://127.0.0.1:${port}/v1/peer`)
    assert.equal(mgr.status().state, 'running')
    assert.equal(mgr.status().hasExistingData, true)
    assert.deepEqual(progress.slice(0, 4), ['init', 'relay', 'hub', 'pair'])

    // Built-in local node with KB (PR #89) should auto-boot and advertise Hello.kb to Hub; external 17842 inspector retired
    const kbInfo = mgr.kbInfo()
    assert.equal(kbInfo.nodeRunning, true)
    assert.equal(kbInfo.hasInspector, false)
    const inspRes = await mgr.openKbInspector()
    assert.equal(inspRes.ok, false)
    assert.equal(kbInfo.configPath, path.join(dataDir, 'kb.json'))
    assert.equal(existsSync(kbInfo.configPath), true)
    const kbStatusRes = await adminSocketRequest(path.join(dataDir, 'run'), 'GET', '/api/v1/memory/kb-status', undefined, 3000)
    assert.equal(kbStatusRes.status, 200)
    const kbBody = kbStatusRes.body as { connected?: boolean; kb?: { version?: string; tools?: string[] } }
    assert.equal(kbBody?.connected, true)
    assert.ok(Array.isArray(kbBody?.kb?.tools) && kbBody.kb.tools.length === 10)

    // Local KB mount + ingest + remove round-trip
    const docsDir = path.join(userData, 'docs')
    mkdirSync(docsDir, { recursive: true })
    writeFileSync(path.join(docsDir, 'note.md'), '# Wave 5 Note\nBuilt-in federated KB works.\n')
    const mounted = await mgr.addKbMount(docsDir, 'work:main')
    assert.equal(mounted.ok, true)
    assert.equal(mounted.info.mounts.some((m) => m.path === docsDir), true)

    const ingested = await mgr.ingestKbNow()
    assert.equal(ingested.ok, true)
    assert.ok(ingested.summary.length > 0)

    const unmounted = await mgr.removeKbMount(docsDir)
    assert.equal(unmounted.ok, true)
    assert.equal(unmounted.info.mounts.some((m) => m.path === docsDir), false)

    // Bare 'personal' mount normalizes to 'study:personal' so private docs never leak to work scope
    const privDir = path.join(userData, 'priv-docs')
    mkdirSync(privDir, { recursive: true })
    writeFileSync(path.join(privDir, 'secret.md'), '# Personal\nSENTINEL_PRIV_01\n')
    const mountedPriv = await mgr.addKbMount(privDir, 'personal')
    assert.equal(mountedPriv.ok, true)
    assert.equal(
      mountedPriv.info.mounts.some((m) => m.path === privDir && m.domain === 'study:personal'),
      true,
    )
    const unmountedPriv = await mgr.removeKbMount(privDir)
    assert.equal(unmountedPriv.ok, true)

    // Restart must preserve the exact same hub_pk and bring local KB node back up
    const restarted = await mgr.restart()
    assert.equal(restarted.ok, true)
    assert.equal(mgr.status().state, 'running')
    assert.equal(mgr.status().hubPk, hubPk)
    assert.equal(mgr.kbInfo().nodeRunning, true)

    // Stop cleanly (zero orphans: relay + hub + node all stopped)
    await mgr.stop()
    assert.equal(mgr.status().state, 'stopped')
    assert.equal(mgr.status().port, null)
    assert.equal(mgr.kbInfo().nodeRunning, false)

    // Archive migrated backup
    const backup = mgr.archiveMigrated(new Date(2026, 11, 1, 16, 30, 0))
    assert.ok(existsSync(backup))
    assert.equal(existsSync(dataDir), false)
    assert.deepEqual(mgr.status().migratedBackups, [backup])
    void ensureLocalKbConfig
  } finally {
    await mgr.stop().catch(() => {})
    rmSync(userData, { recursive: true, force: true })
  }
})

test('LocalHubManager auto-detects and reuses an already-running external backend without spawning duplicates or killing it on stop()', async () => {
  const userData = mkdtempSync(path.join(os.tmpdir(), 'ut-lh-ext-'))
  const dataDir = path.join(userData, 'local-hub')
  const fakeHome = path.join(userData, 'h')
  mkdirSync(fakeHome, { recursive: true })

  // Manager 1 simulates an independent launchd-managed backend running on dataDir
  const daemon = new LocalHubManager({
    dataDir,
    nodeExec: process.execPath,
    userHome: fakeHome,
    preferredPort: 0,
  })
  // Manager 2 simulates the Electron desktop app opening against the same dataDir
  const desktop = new LocalHubManager({
    dataDir,
    nodeExec: process.execPath,
    userHome: fakeHome,
    preferredPort: 0,
  })

  try {
    const started = await daemon.ensureStarted()
    assert.equal(daemon.status().managedBy, 'embedded')

    // Desktop should detect and attach to the already-running backend without spawning a second Hub
    const attached = await desktop.ensureStarted()
    assert.equal(attached.port, started.port)
    assert.equal(attached.hubPk, started.hubPk)
    assert.equal(attached.relayUrl, started.relayUrl)
    assert.equal(desktop.status().state, 'running')
    assert.equal(desktop.status().managedBy, 'launchd')
    assert.equal(desktop.kbInfo().nodeRunning, true)

    // Desktop can mint a single-use pair link through the external hub-admin.sock
    const pair = await desktop.requestPairLink()
    assert.ok(pair.link.startsWith(UT_PAIR_LINK_PREFIX))
    assert.equal(pair.hubPk, started.hubPk)
    assert.equal(pair.port, started.port)

    // Quitting desktop (stop) must detach ONLY and leave the external backend 100% alive
    await desktop.stop()
    assert.equal(desktop.status().state, 'stopped')
    assert.equal(daemon.status().state, 'running')
    const statusRes = await adminSocketRequest(path.join(dataDir, 'run'), 'GET', '/api/v1/status', undefined, 3000)
    assert.equal(statusRes.status, 200)
    assert.equal((statusRes.body as { relay?: { connected?: boolean } })?.relay?.connected, true)

    // probeExternal() re-attaches cleanly
    assert.equal(await desktop.probeExternal(), true)
    assert.equal(desktop.status().state, 'running')
    assert.equal(desktop.status().managedBy, 'launchd')
  } finally {
    await desktop.stop().catch(() => {})
    await daemon.stop().catch(() => {})
    rmSync(userData, { recursive: true, force: true })
  }
})

test('scripts/install-mac-services.sh renders valid LaunchAgent plists in --no-load mode and preserves data on uninstall', () => {
  const root = mkdtempSync(path.join(os.tmpdir(), 'ut-mac-svc-'))
  const dataDir = path.join(root, 'UnTread Data', 'local-hub')
  const agentsDir = path.join(root, 'LaunchAgents')
  const repoRoot = resolveRuntimeRoot()
  const script = path.join(repoRoot, 'scripts', 'install-mac-services.sh')

  try {
    const out = execFileSync(
      'bash',
      [script, 'install', '--no-load', '--home', dataDir, '--agents-dir', agentsDir, '--port', '17942', '--node', process.execPath],
      { encoding: 'utf8' },
    )
    assert.match(out, /Rendered LaunchAgents/)
    assert.equal(existsSync(path.join(dataDir, 'keys', 'hub.key')), true)
    assert.equal(statSync(path.join(dataDir, 'secrets.env')).mode & 0o777, 0o600)
    const meta = JSON.parse(readFileSync(path.join(dataDir, 'local-hub.json'), 'utf8')) as { port?: number; managedBy?: string }
    assert.equal(meta.port, 17942)
    assert.equal(meta.managedBy, 'launchd')

    for (const label of ['com.untread.relay', 'com.untread.hub', 'com.untread.node']) {
      const plist = path.join(agentsDir, `${label}.plist`)
      assert.equal(existsSync(plist), true, `missing ${plist}`)
      const xml = readFileSync(plist, 'utf8')
      assert.match(xml, new RegExp(`<string>${label}</string>`))
      assert.ok(xml.includes(dataDir), `${label}.plist should reference UT_HOME`)
      assert.doesNotMatch(xml, /@[A-Z_]+@/, `${label}.plist has unsubstituted placeholder`)
      if (process.platform === 'darwin') {
        execFileSync('plutil', ['-lint', plist], { stdio: 'pipe' })
      }
    }

    // Uninstall removes only plists and managedBy marker while preserving UT_HOME data & hub.key
    execFileSync('bash', [script, 'uninstall', '--no-load', '--home', dataDir, '--agents-dir', agentsDir, '--node', process.execPath], {
      encoding: 'utf8',
    })
    assert.equal(existsSync(path.join(agentsDir, 'com.untread.hub.plist')), false)
    assert.equal(existsSync(path.join(dataDir, 'keys', 'hub.key')), true)
    const afterMeta = JSON.parse(readFileSync(path.join(dataDir, 'local-hub.json'), 'utf8')) as { port?: number; managedBy?: string }
    assert.equal(afterMeta.port, 17942)
    assert.equal(afterMeta.managedBy, undefined)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})
