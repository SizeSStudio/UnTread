// One command from this checkout to an installed desktop app (S0): build web, stage with the commit stamp, package
// with the app icon (package:mac), sign (sign:mac), check the bundle, and put it at /Applications/UnTread.app.
// Hand-packed builds once lost the icon and nobody could tell which commit was installed. @electron/packager copies
// --icon over Resources/electron.icns and keeps that name; package:mac renames it to UnTread.icns (assets/
// Info.extend.plist), so a bundle still naming electron.icns was not built by package:mac; this path always uses the packaging script and checks both before and after installing.
//
//   node scripts/install-local.ts                 build, sign, install to /Applications/UnTread.app
//   node scripts/install-local.ts --dest <path>   install somewhere else (e.g. a temp dir, to try it)
//   node scripts/install-local.ts --no-sign       skip codesign (for trying the path: the bundle fails codesign -v)
//   node scripts/install-local.ts --skip-build    reuse desktop/release/… from the last run, only check + install
//
// Run from clients/ (npm run install:local). macOS arm64 only. Refuses to replace an app that is running: quit it
// first. The app it replaces goes to the Trash. Signing note: macOS ties the keychain's Safe Storage entry to the signing identity; an ad-hoc signed build
// may ask for keychain access again.
import { execFileSync } from 'node:child_process'
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { BUILD_INFO_FILE } from '../desktop/build-info.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const clientsDir = path.resolve(here, '..')
const repoDir = path.resolve(clientsDir, '..')
export const BUILT_APP = path.join(clientsDir, 'desktop/release/UnTread-darwin-arm64/UnTread.app')
export const DEFAULT_DEST = '/Applications/UnTread.app'
export const APP_ICON = path.join(clientsDir, 'desktop/assets/icon.icns')

export type Opts = { dest: string; sign: boolean; build: boolean }

export function parseArgs(argv: readonly string[]): Opts {
  const o: Opts = { dest: DEFAULT_DEST, sign: true, build: true }
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]!
    if (a === '--dest') {
      const v = argv[++i]
      if (!v) throw new Error('--dest needs a path')
      o.dest = path.resolve(v)
    } else if (a === '--no-sign') o.sign = false
    else if (a === '--skip-build') o.build = false
    else throw new Error(`unknown option ${a}`)
  }
  if (!o.dest.endsWith('.app')) throw new Error(`--dest must name the .app itself (…/UnTread.app), got ${o.dest}`)
  return o
}

/** CFBundleIconFile of an XML Info.plist (what electron-packager writes); null when absent. */
export function iconFileOf(plistXml: string): string | null {
  const m = /<key>CFBundleIconFile<\/key>\s*<string>([^<]*)<\/string>/.exec(plistXml)
  return m ? m[1]!.trim() : null
}

/**
 * What is wrong with the bundle at `app`: CFBundleIconFile still names packager's electron.icns (package:mac renames
 * it via assets/Info.extend.plist), the icon file is missing or is not the bytes of `icon` (our assets/icon.icns), or
 * the commit stamp is missing or not `expectShort`. Empty = good.
 */
export function checkBundle(app: string, expectShort: string, icon: string = APP_ICON): string[] {
  const problems: string[] = []
  const plist = path.join(app, 'Contents/Info.plist')
  if (!existsSync(plist)) return [`no ${plist}`]
  const iconName = iconFileOf(readFileSync(plist, 'utf8'))
  if (!iconName) problems.push('Info.plist has no CFBundleIconFile')
  else {
    if (/^electron(\.icns)?$/i.test(iconName)) problems.push(`CFBundleIconFile is ${iconName}: packager's default name, not ours (was package:mac run?)`)
    const file = path.join(app, 'Contents/Resources', iconName.endsWith('.icns') ? iconName : `${iconName}.icns`)
    if (!existsSync(file)) problems.push(`the icon file ${path.relative(app, file)} is missing`)
    else if (!readFileSync(file).equals(readFileSync(icon))) problems.push(`the icon file ${path.relative(app, file)} is not ${path.basename(icon)}: the app would show another icon`)
  }
  const stampFile = path.join(app, 'Contents/Resources/app/clients/desktop', BUILD_INFO_FILE)
  if (!existsSync(stampFile)) problems.push(`no commit stamp (${path.relative(app, stampFile)})`)
  else {
    try {
      const s = JSON.parse(readFileSync(stampFile, 'utf8')) as { short?: string }
      if (s.short !== expectShort) problems.push(`the stamp says ${s.short ?? '?'}, this checkout is ${expectShort}`)
    } catch {
      problems.push('the commit stamp is not JSON')
    }
  }
  return problems
}

/** Is an app at `app` running now (its main executable under Contents/MacOS)? */
export function isRunning(app: string, ps: () => string = () => execFileSync('ps', ['-axo', 'command='], { encoding: 'utf8' })): boolean {
  const exe = path.join(app, 'Contents/MacOS') + '/'
  return ps().split('\n').some((l) => l.startsWith(exe))
}

const git = (...args: string[]) => execFileSync('git', args, { cwd: repoDir, encoding: 'utf8' }).trim()
const run = (cmd: string, args: string[]) => { console.log(`\n$ ${cmd} ${args.join(' ')}`); execFileSync(cmd, args, { cwd: clientsDir, stdio: 'inherit' }) }

function main(): void {
  if (process.platform !== 'darwin' || process.arch !== 'arm64') throw new Error('install-local: macOS on Apple silicon only (package:mac builds darwin-arm64)')
  const o = parseArgs(process.argv.slice(2))
  const short = git('rev-parse', '--short', 'HEAD')
  const dirty = git('status', '--porcelain', '--untracked-files=no').length > 0
  console.log(`install-local: ${short}${dirty ? ' (uncommitted changes to tracked files: the stamp says +改动)' : ''} → ${o.dest}`)
  if (isRunning(o.dest)) throw new Error(`${o.dest} is running: quit UnTread first (this never stops it for you)`)

  if (o.build) {
    run('npm', ['run', 'web'])
    run('npm', ['run', 'desktop:web'])
    run('npm', ['-w', 'desktop', 'run', 'package:mac'])
  } else if (!existsSync(BUILT_APP)) throw new Error(`--skip-build: no ${BUILT_APP} yet`)
  if (o.sign) run('npm', ['-w', 'desktop', 'run', 'sign:mac'])

  const before = checkBundle(BUILT_APP, short)
  if (before.length) throw new Error(`the built bundle is not right, not installing:\n- ${before.join('\n- ')}`)

  // copy next to the target, then swap, so a failed copy never leaves a half app at the destination
  const tmp = `${o.dest}.installing-${process.pid}`
  const old = `${o.dest}.old-${process.pid}`
  rmSync(tmp, { recursive: true, force: true })
  execFileSync('ditto', [BUILT_APP, tmp]) // keeps symlinks, xattrs and the signature as they are
  if (existsSync(o.dest)) renameSync(o.dest, old)
  try {
    renameSync(tmp, o.dest)
  } catch (e) {
    if (existsSync(old)) renameSync(old, o.dest)
    throw e
  }
  // the replaced app goes to the Trash, not away: a bad build can be put back by hand
  if (existsSync(old)) {
    const trash = path.join(os.homedir(), '.Trash')
    const keep = path.join(trash, `UnTread-replaced-${new Date().toISOString().replace(/[:.]/g, '-')}.app`)
    try { mkdirSync(trash, { recursive: true }); renameSync(old, keep); console.log(`install-local: the previous app is in the Trash (${path.basename(keep)})`) }
    catch { rmSync(old, { recursive: true, force: true }) } // another volume: no rename into the Trash
  }

  const after = checkBundle(o.dest, short)
  if (after.length) throw new Error(`installed, but the installed copy is not right:\n- ${after.join('\n- ')}`)
  const icon = iconFileOf(readFileSync(path.join(o.dest, 'Contents/Info.plist'), 'utf8'))
  console.log(`\ninstall-local: installed ${o.dest} @ ${short}${dirty ? '+改动' : ''} (icon ${icon}${o.sign ? '' : ', unsigned'})`)
}

if (import.meta.main) {
  try {
    main()
  } catch (e) {
    console.error(`install-local: ${(e as Error).message}`)
    process.exit(1)
  }
}
