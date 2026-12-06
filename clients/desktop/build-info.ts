// Which commit this desktop build is (S0): stage-desktop.ts stamps build-info.json next to main.ts when packaging;
// main hands it to the page read-only (bridge `app.info`), and 设置 › 运行状态 shows it beside the hub's sha, so
// "is what I installed the fix?" can be answered from the app. A run from a checkout (`electron .`) has no stamp and
// reads git instead; a packaged app without a stamp (built before this) says it doesn't know.
import { execFileSync } from 'node:child_process'
import { existsSync, readFileSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import type { AppBuildInfo } from '../shared/src/bridge.ts'

export const BUILD_INFO_FILE = 'build-info.json'
type Stamp = { sha: string; short: string; dirty: boolean; builtAt: string }

const git = (cwd: string, args: string[]): string =>
  execFileSync('git', args, { cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim()

/** HEAD of the checkout at `repoDir` (short as `git rev-parse --short HEAD` prints it), or null outside a repo. */
export function gitStamp(repoDir: string, now = new Date()): Stamp | null {
  try {
    const sha = git(repoDir, ['rev-parse', 'HEAD'])
    const short = git(repoDir, ['rev-parse', '--short', 'HEAD'])
    // tracked changes only: a build tree always has untracked output (dist, stage) that isn't part of the source
    const dirty = git(repoDir, ['status', '--porcelain', '--untracked-files=no']).length > 0
    if (!/^[0-9a-f]{40}$/.test(sha)) return null
    return { sha, short, dirty, builtAt: now.toISOString() }
  } catch {
    return null
  }
}

export function writeBuildStamp(dir: string, stamp: Stamp): void {
  writeFileSync(path.join(dir, BUILD_INFO_FILE), JSON.stringify(stamp, null, 2) + '\n')
}

function readStamp(dir: string): Stamp | null {
  const file = path.join(dir, BUILD_INFO_FILE)
  if (!existsSync(file)) return null
  try {
    const v = JSON.parse(readFileSync(file, 'utf8')) as Partial<Stamp>
    if (typeof v.sha !== 'string' || !/^[0-9a-f]{40}$/.test(v.sha)) return null
    const short = typeof v.short === 'string' && v.sha.startsWith(v.short) && v.short.length >= 4 ? v.short : v.sha.slice(0, 7)
    return { sha: v.sha, short, dirty: v.dirty === true, builtAt: typeof v.builtAt === 'string' ? v.builtAt : '' }
  } catch {
    return null
  }
}

/**
 * The build's identity: the stamp in `dir` if there is one; else, for a run from a checkout (`fromCheckout`), git
 * HEAD of `repoDir`; else unknown (sha null).
 */
export function readBuildInfo(dir: string, version: string, o: { fromCheckout: boolean; repoDir: string }): AppBuildInfo {
  const stamp = readStamp(dir)
  if (stamp) return { version, ...stamp, builtAt: stamp.builtAt || null, source: 'stamp' }
  const g = o.fromCheckout ? gitStamp(o.repoDir) : null
  if (g) return { version, sha: g.sha, short: g.short, dirty: g.dirty, builtAt: null, source: 'checkout' }
  return { version, sha: null, short: null, dirty: false, builtAt: null, source: 'unknown' }
}
