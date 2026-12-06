// Assemble a self-contained staging directory (clients/desktop/stage/) for electron-packager.
// Preserves the exact relative directory depth so Electron's main.ts AND embedded Node 24 child processes
// (`hub/src/main.ts`, `relay/src/main.ts`) resolve all relative imports (`../../protocol/…`) and transitive
// production dependencies cleanly inside the packaged .app bundle, while automatically excluding heavy dev/worker
// packages like @anthropic-ai/claude-agent-sdk-* platform native binaries, typescript, and electron
// (keeping the ~5 MB pure-JS @anthropic-ai/claude-agent-sdk protocol shell so embedded node can drive local claude CLI).
import { execFileSync } from 'node:child_process'
import { cpSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { gitStamp, writeBuildStamp } from '../desktop/build-info.ts'

const SEMVER_RE = /^(?:client-v|v)?(\d+)\.(\d+)\.(\d+)$/

function parseSemver(raw: string): [number, number, number] | null {
  const m = SEMVER_RE.exec(raw.trim())
  return m ? [Number(m[1]), Number(m[2]), Number(m[3])] : null
}

function compareSemver(a: [number, number, number], b: [number, number, number]): number {
  for (let i = 0; i < 3; i++) if (a[i]! !== b[i]!) return a[i]! - b[i]!
  return 0
}

/**
 * Resolve the effective desktop version for packaging:
 * - Explicit `UT_APP_VERSION` (strict X.Y.Z, optional `v`/`client-v` prefix) always wins.
 * - Otherwise takes max(desktop package.json version, highest `client-vX.Y.Z` git tag) so local builds
 *   from main never report a stale version behind the latest tagged GitHub release.
 */
export function resolveDesktopAppVersion(
  pkgVersion: string,
  gitTags: readonly string[] = [],
  env: Record<string, string | undefined> = process.env,
): string {
  const explicit = env.UT_APP_VERSION?.trim()
  if (explicit) {
    const parsed = parseSemver(explicit)
    if (parsed) return parsed.join('.')
  }
  let best = parseSemver(pkgVersion)
  let bestStr = best ? best.join('.') : pkgVersion
  for (const raw of gitTags) {
    const tag = raw.trim()
    if (!tag.startsWith('client-v')) continue
    const parsed = parseSemver(tag)
    if (!parsed) continue
    if (!best || compareSemver(parsed, best) > 0) {
      best = parsed
      bestStr = parsed.join('.')
    }
  }
  return bestStr
}

function readClientReleaseTags(cwd: string): string[] {
  try {
    const out = execFileSync('git', ['tag', '-l', 'client-v*'], {
      cwd,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    })
    return out.split(/\r?\n/).map((s) => s.trim()).filter(Boolean)
  } catch {
    return []
  }
}

/** Exclude dev/build packages and heavy ~366 MB platform native binaries while keeping the ~5 MB pure-JS Claude Agent SDK shell. */
export function isExcludedStagePackage(name: string): boolean {
  return (
    name === 'electron' ||
    name === 'typescript' ||
    name.startsWith('@typescript/') ||
    name.startsWith('@anthropic-ai/claude-agent-sdk-')
  )
}

export function stageDesktop(): void {
  const here = path.dirname(fileURLToPath(import.meta.url))
  const clientsDir = path.resolve(here, '..')
  const repoDir = path.resolve(clientsDir, '..')
  const desktopDir = path.join(clientsDir, 'desktop')
  const stageDir = path.join(desktopDir, 'stage')

  const EXCLUDED_PKG = isExcludedStagePackage

  const pkg = JSON.parse(readFileSync(path.join(desktopDir, 'package.json'), 'utf8')) as {
    name: string
    version: string
    productName?: string
  }
  const appVersion = resolveDesktopAppVersion(pkg.version, readClientReleaseTags(repoDir))

  const webDir = path.join(desktopDir, 'web')
  if (!existsSync(path.join(webDir, 'index.html'))) {
    console.error('stage-desktop: clients/desktop/web/index.html missing; run `npm run web && npm run desktop:web` first')
    process.exit(1)
  }

  rmSync(stageDir, { recursive: true, force: true })
  mkdirSync(stageDir, { recursive: true })

  function copyFile(relFromRepo: string) {
    const src = path.join(repoDir, relFromRepo)
    const dst = path.join(stageDir, relFromRepo)
    if (!existsSync(src)) throw new Error(`stage-desktop: missing ${relFromRepo}`)
    mkdirSync(path.dirname(dst), { recursive: true })
    cpSync(src, dst)
  }

  function copyDir(relFromRepo: string, filter?: (srcPath: string) => boolean) {
    const src = path.join(repoDir, relFromRepo)
    const dst = path.join(stageDir, relFromRepo)
    if (!existsSync(src)) throw new Error(`stage-desktop: missing dir ${relFromRepo}`)
    mkdirSync(path.dirname(dst), { recursive: true })
    cpSync(src, dst, { recursive: true, ...(filter ? { filter } : {}) })
  }

  // 1) Full shared protocol & executors (excluding test/) + embedded hub/, relay/, node/, and kb/ runtime trees
  copyDir('protocol', (p) => path.basename(p) !== 'test')
  copyDir('executors', (p) => path.basename(p) !== 'test')
  copyFile('executors/package.json')
  copyDir('hub/src')
  copyDir('hub/seed')
  copyFile('hub/package.json')
  copyDir('relay/src')
  copyFile('relay/package.json')
  copyDir('node/src')
  copyFile('node/package.json')
  copyDir('kb', (p) => {
    const base = path.basename(p)
    return base !== 'test' && base !== 'data' && base !== 'node_modules'
  })

  // 2) Zero-framework shared client modules imported by desktop main process
  copyDir('clients/shared/src')
  copyFile('clients/shared/package.json')

  // 3) Desktop main/preload sources (no tests, no tsconfig), app icons, + built web assets
  for (const name of readdirSync(desktopDir)) {
    if (name.endsWith('.ts') || name === 'preload.cjs') copyFile(`clients/desktop/${name}`)
  }
  if (existsSync(path.join(desktopDir, 'assets'))) {
    copyDir('clients/desktop/assets')
  }
  cpSync(webDir, path.join(stageDir, 'clients/desktop/web'), { recursive: true })

  // 3b) Which commit this is (desktop/build-info.ts): main shows it in 设置 › 运行状态. No git, no stamp: the app
  //     then says it doesn't know, rather than showing a guess.
  const stamp = gitStamp(repoDir)
  if (stamp) writeBuildStamp(path.join(stageDir, 'clients/desktop'), stamp)
  else console.warn('stage-desktop: not a git checkout; the build carries no commit stamp')

  // 4) Resolve transitive production dependencies for hub + relay + node + protocol from root node_modules
  //    (automatically excludes devDependencies and @anthropic-ai/claude-agent-sdk-* platform binaries, keeping pure-JS @anthropic-ai/claude-agent-sdk)
  const rootNm = path.join(repoDir, 'node_modules')
  const clientsNm = path.join(clientsDir, 'node_modules')
  const seedPkgs = new Set<string>(['zod', '@noble/hashes'])
  for (const manifestRel of ['protocol/package.json', 'executors/package.json', 'hub/package.json', 'relay/package.json', 'node/package.json']) {
    const m = JSON.parse(readFileSync(path.join(repoDir, manifestRel), 'utf8')) as {
      dependencies?: Record<string, string>
      optionalDependencies?: Record<string, string>
    }
    for (const dep of [...Object.keys(m.dependencies ?? {}), ...Object.keys(m.optionalDependencies ?? {})]) {
      if (!EXCLUDED_PKG(dep)) seedPkgs.add(dep)
    }
  }

  const resolved = new Set<string>()
  const queue = [...seedPkgs]
  while (queue.length > 0) {
    const dep = queue.shift()!
    if (resolved.has(dep) || EXCLUDED_PKG(dep)) continue
    const srcRoot = path.join(rootNm, dep)
    const srcClient = path.join(clientsNm, dep)
    const src = existsSync(srcRoot) ? srcRoot : existsSync(srcClient) ? srcClient : null
    if (!src) continue
    resolved.add(dep)
    const pkgJsonPath = path.join(src, 'package.json')
    if (existsSync(pkgJsonPath)) {
      try {
        const meta = JSON.parse(readFileSync(pkgJsonPath, 'utf8')) as {
          dependencies?: Record<string, string>
          optionalDependencies?: Record<string, string>
        }
        for (const next of [...Object.keys(meta.dependencies ?? {}), ...Object.keys(meta.optionalDependencies ?? {})]) {
          if (!resolved.has(next) && !EXCLUDED_PKG(next)) queue.push(next)
        }
      } catch { /* malformed package.json */ }
    }
  }

  const keepRuntimeNodeModuleFile = (srcPath: string): boolean => {
    const base = path.basename(srcPath)
    if (base === 'dist-types' || base === '.bin') return false
    if (/\.(?:d\.[cm]?ts|map|md)$/i.test(base)) return false
    return true
  }

  for (const dep of resolved) {
    const srcRoot = path.join(rootNm, dep)
    const src = existsSync(srcRoot) ? srcRoot : path.join(clientsNm, dep)
    const dst = path.join(stageDir, 'node_modules', dep)
    mkdirSync(path.dirname(dst), { recursive: true })
    cpSync(src, dst, { recursive: true, dereference: true, filter: keepRuntimeNodeModuleFile })
  }

  // 5) Minimal stage package.json pointing main at the mirrored desktop entry
  writeFileSync(
    path.join(stageDir, 'package.json'),
    JSON.stringify(
      {
        name: pkg.name,
        private: true,
        version: appVersion,
        productName: pkg.productName ?? 'UnTread',
        type: 'module',
        main: 'clients/desktop/main.ts',
      },
      null,
      2,
    ) + '\n',
  )

  console.log(`stage-desktop: staged ${pkg.productName ?? 'UnTread'} v${appVersion}${stamp ? ` @ ${stamp.short}${stamp.dirty ? '+dirty' : ''}` : ''} (${resolved.size} prod packages) into ${path.relative(repoDir, stageDir)}`)
}

if (import.meta.main) {
  stageDesktop()
}
