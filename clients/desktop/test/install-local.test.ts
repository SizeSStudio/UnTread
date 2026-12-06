// S0 install-local.ts: the checks that decide whether a bundle may be installed (icon not Electron's, commit stamp
// = this checkout), on fake bundles; plus the build-info stamp main reads (desktop/build-info.ts).
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, describe, it } from 'node:test'
import { checkBundle, iconFileOf, isRunning, parseArgs } from '../../scripts/install-local.ts'
import { BUILD_INFO_FILE, gitStamp, readBuildInfo, writeBuildStamp } from '../build-info.ts'

const tmp = mkdtempSync(path.join(tmpdir(), 'ut-install-local-'))
after(() => rmSync(tmp, { recursive: true, force: true }))
const ours = path.join(tmp, 'icon.icns')
writeFileSync(ours, 'our icns')

const plist = (icon: string | null) => `<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleExecutable</key><string>UnTread</string>
  ${icon === null ? '' : `<key>CFBundleIconFile</key>\n  <string>${icon}</string>`}
</dict></plist>`

function fakeApp(name: string, o: { icon: string | null; iconFile?: boolean; iconBytes?: string; short?: string | null }): string {
  const app = path.join(tmp, name, 'UnTread.app')
  mkdirSync(path.join(app, 'Contents/Resources/app/clients/desktop'), { recursive: true })
  writeFileSync(path.join(app, 'Contents/Info.plist'), plist(o.icon))
  if (o.icon && o.iconFile !== false) writeFileSync(path.join(app, 'Contents/Resources', o.icon), o.iconBytes ?? 'our icns')
  if (o.short) {
    writeBuildStamp(path.join(app, 'Contents/Resources/app/clients/desktop'), { sha: `${o.short}${'0'.repeat(40 - o.short.length)}`, short: o.short, dirty: false, builtAt: '2026-12-05T00:00:00.000Z' })
  }
  return app
}

describe('install-local', () => {
  it('parses its options; --dest must name the .app', () => {
    assert.deepEqual(parseArgs([]), { dest: '/Applications/UnTread.app', sign: true, build: true })
    assert.deepEqual(parseArgs(['--dest', '/tmp/x/UnTread.app', '--no-sign', '--skip-build']), { dest: '/tmp/x/UnTread.app', sign: false, build: false })
    assert.throws(() => parseArgs(['--dest', '/tmp/x']), /must name the \.app/)
    assert.throws(() => parseArgs(['--dest']), /needs a path/)
    assert.throws(() => parseArgs(['--force']), /unknown option/)
  })

  it('reads CFBundleIconFile from an XML plist', () => {
    assert.equal(iconFileOf(plist('icon.icns')), 'icon.icns')
    assert.equal(iconFileOf(plist(null)), null)
  })

  it('a good bundle: our icon under our name, and the stamp of this checkout', () => {
    assert.deepEqual(checkBundle(fakeApp('good', { icon: 'UnTread.icns', short: 'abc1234' }), 'abc1234', ours), [])
  })

  it("refuses packager's electron.icns name, another icon's bytes, a missing icon, a missing or other stamp", () => {
    const check = (name: string, o: Parameters<typeof fakeApp>[1]) => checkBundle(fakeApp(name, o), 'abc1234', ours).join('\n')
    assert.match(check('electron', { icon: 'electron.icns', short: 'abc1234' }), /packager's default name/)
    assert.match(check('stock', { icon: 'UnTread.icns', iconBytes: 'electron stock icns', short: 'abc1234' }), /is not icon\.icns/)
    assert.match(check('noicon', { icon: null, short: 'abc1234' }), /no CFBundleIconFile/)
    assert.match(check('nofile', { icon: 'UnTread.icns', iconFile: false, short: 'abc1234' }), /icon file .* is missing/)
    assert.match(check('nostamp', { icon: 'UnTread.icns', short: null }), /no commit stamp/)
    assert.match(check('other', { icon: 'UnTread.icns', short: 'def5678' }), /stamp says def5678, this checkout is abc1234/)
    assert.equal(checkBundle(path.join(tmp, 'missing.app'), 'abc1234', ours).length, 1)
  })

  it('knows when the target app is running (its executable under Contents/MacOS)', () => {
    const ps = () => '/usr/sbin/cfprefsd agent\n/Applications/UnTread.app/Contents/MacOS/UnTread\n'
    assert.equal(isRunning('/Applications/UnTread.app', ps), true)
    assert.equal(isRunning('/tmp/x/UnTread.app', ps), false)
  })
})

describe('build-info (what 设置 › 运行状态 shows as the client)', () => {
  it('a stamp wins; a checkout reads git HEAD; a packaged app without a stamp is unknown', () => {
    const repo = path.join(tmp, 'repo')
    mkdirSync(repo)
    const g = (...a: string[]) => execFileSync('git', a, { cwd: repo, encoding: 'utf8', env: { ...process.env, GIT_AUTHOR_NAME: 't', GIT_AUTHOR_EMAIL: 't@localhost', GIT_COMMITTER_NAME: 't', GIT_COMMITTER_EMAIL: 't@localhost' } }).trim()
    g('init', '-q')
    writeFileSync(path.join(repo, 'a.txt'), '1')
    g('add', 'a.txt')
    g('commit', '-qm', 'one')
    const head = g('rev-parse', 'HEAD'), short = g('rev-parse', '--short', 'HEAD')
    const s = gitStamp(repo)!
    assert.deepEqual([s.sha, s.short, s.dirty], [head, short, false])
    writeFileSync(path.join(repo, 'a.txt'), '2')
    assert.equal(gitStamp(repo)!.dirty, true, 'a change to a tracked file')
    assert.equal(gitStamp(path.join(tmp, 'good')), null, 'not a repo')

    const dir = path.join(tmp, 'stamped')
    mkdirSync(dir)
    const none = readBuildInfo(dir, '0.2.1', { fromCheckout: false, repoDir: repo })
    assert.deepEqual([none.sha, none.source], [null, 'unknown'])
    const co = readBuildInfo(dir, '0.2.1', { fromCheckout: true, repoDir: repo })
    assert.deepEqual([co.short, co.dirty, co.source], [short, true, 'checkout'])
    writeBuildStamp(dir, { sha: head, short, dirty: false, builtAt: '2026-12-05T00:00:00.000Z' })
    const st = readBuildInfo(dir, '0.2.1', { fromCheckout: true, repoDir: repo })
    assert.deepEqual([st.sha, st.short, st.dirty, st.source, st.version], [head, short, false, 'stamp', '0.2.1'])
    writeFileSync(path.join(dir, BUILD_INFO_FILE), '{"sha":"not-a-sha"}')
    assert.equal(readBuildInfo(dir, '0.2.1', { fromCheckout: false, repoDir: repo }).source, 'unknown', 'a broken stamp is no stamp')
  })
})
