// Desktop in-app updater (GitHub Releases, main-process only):
// - Renderer never gets external network access (CSP stays strictly locked).
// - Only contacts public GitHub Release endpoints on an explicit HTTPS host allowlist (every redirect hop checked).
// - Enforces SHA-256 verification against the release's SHA256SUMS.txt before opening or replacing the macOS .app.
// - On macOS when running inside a writable UnTread.app bundle, performs a detached atomic swap + relaunch after quit;
//   otherwise opens the verified DMG in Finder.
import { createHash } from 'node:crypto'
import { execFile, spawn } from 'node:child_process'
import { accessSync, constants as fsConst, createWriteStream, existsSync, mkdirSync, mkdtempSync, rmSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { Readable } from 'node:stream'
import { promisify } from 'node:util'

const execFileAsync = promisify(execFile)

export const GITHUB_REPO = 'SizeSStudio/UnTread'
export const RELEASES_API = `https://api.github.com/repos/${GITHUB_REPO}/releases?per_page=100`
export const RELEASES_PAGE = `https://github.com/${GITHUB_REPO}/releases`
export const MAX_RELEASE_PAGES = 3
const MAX_DOWNLOAD_BYTES = 512 * 1024 * 1024 // 512 MiB hard ceiling
const MAX_REDIRECTS = 5

const ALLOWED_HOSTS = new Set([
  'api.github.com',
  'github.com',
  'objects.githubusercontent.com',
  'release-assets.githubusercontent.com',
])

export type UpdateStatusKind = 'idle' | 'checking' | 'up_to_date' | 'available' | 'downloading' | 'installing' | 'ready' | 'error'

export type UpdateState = {
  status: UpdateStatusKind
  currentVersion: string
  latestVersion: string | null
  releaseUrl: string | null
  assetName: string | null
  progressPct: number | null
  error: string | null
}

export type ReleaseAsset = { name: string; browser_download_url: string; size?: number }
export type GitHubRelease = {
  tag_name: string
  draft?: boolean
  prerelease?: boolean
  html_url?: string
  assets?: ReleaseAsset[]
}

export type FoundRelease = {
  version: string
  releaseUrl: string
  assetName: string
  assetUrl: string
  sumsUrl: string | null
}

/** Parse strict X.Y.Z semver (optional leading client-v or v). Returns null if malformed. */
export function parseSemver(raw: string): [number, number, number] | null {
  const s = raw.trim().replace(/^client-v|^v/, '')
  const m = /^(\d+)\.(\d+)\.(\d+)$/.exec(s)
  if (!m) return null
  return [Number(m[1]), Number(m[2]), Number(m[3])]
}

/** Compare two strict semver strings: >0 if a > b, <0 if a < b, 0 if equal, null if either is invalid. */
export function compareSemver(a: string, b: string): number | null {
  const pa = parseSemver(a), pb = parseSemver(b)
  if (!pa || !pb) return null
  for (let i = 0; i < 3; i++) if (pa[i]! !== pb[i]!) return pa[i]! - pb[i]!
  return 0
}

/** Only allow HTTPS URLs on GitHub's own release/asset hosts (never arbitrary redirects or plaintext HTTP). */
export function isAllowedDownloadUrl(raw: string, extraHosts?: ReadonlySet<string>): boolean {
  let u: URL
  try { u = new URL(raw) } catch { return false }
  if (u.protocol !== 'https:' && !(extraHosts && u.protocol === 'http:' && extraHosts.has(u.hostname))) return false
  if (u.username || u.password) return false
  return ALLOWED_HOSTS.has(u.hostname) || Boolean(extraHosts?.has(u.hostname))
}

/** Extract the 64-hex SHA-256 digest for `fileName` from a standard `sha256sum` file. */
export function parseSha256Sums(text: string, fileName: string): string | null {
  const want = path.basename(fileName)
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim()
    if (!line) continue
    const m = /^([0-9a-f]{64})\s+\*?(.+)$/.exec(line)
    if (m && path.basename(m[2]!.trim()) === want) return m[1]!
  }
  return null
}

/** Find the newest published `client-v*` release newer than `currentVersion` with a matching macOS DMG. */
export function pickReleaseUpdate(
  releases: GitHubRelease[],
  currentVersion: string,
  platform: NodeJS.Platform = process.platform,
  extraHosts?: ReadonlySet<string>,
): FoundRelease | null {
  if (platform !== 'darwin') return null
  let best: FoundRelease | null = null
  for (const r of releases) {
    if (r.draft || !r.tag_name?.startsWith('client-v')) continue
    const ver = r.tag_name.slice('client-v'.length)
    const cmp = compareSemver(ver, currentVersion)
    if (cmp === null || cmp <= 0) continue
    if (best && (compareSemver(ver, best.version) ?? 0) <= 0) continue
    const assets = Array.isArray(r.assets) ? r.assets : []
    // Only accept UnTread-*.dmg; retired SStudioBot-*.dmg releases must never overwrite UnTread.app.
    const dmg = assets.find(
      (a) => a.name === `UnTread-${ver}-unsigned.dmg` || (a.name.startsWith(`UnTread-${ver}`) && a.name.endsWith('.dmg')),
    )
    if (!dmg || !isAllowedDownloadUrl(dmg.browser_download_url, extraHosts)) continue
    const sums = assets.find((a) => a.name === 'SHA256SUMS.txt' && isAllowedDownloadUrl(a.browser_download_url, extraHosts))
    const releaseUrl = r.html_url && isAllowedDownloadUrl(r.html_url, extraHosts) ? r.html_url : `${RELEASES_PAGE}/tag/${encodeURIComponent(r.tag_name)}`
    best = { version: ver, releaseUrl, assetName: dmg.name, assetUrl: dmg.browser_download_url, sumsUrl: sums?.browser_download_url ?? null }
  }
  return best
}

/** Parse RFC 8288 HTTP Link header and return the URL for `rel="next"`, or null if absent. */
export function parseNextLink(linkHeader: string | null | undefined): string | null {
  if (!linkHeader) return null
  for (const part of linkHeader.split(',')) {
    const m = /^\s*<([^>]+)>\s*(?:;(.*))?$/.exec(part)
    if (!m) continue
    const url = m[1]!.trim()
    const params = m[2] ?? ''
    if (/(?:^|;)\s*rel\s*=\s*(?:"next"|next)(?:\s*;|\s*$)/i.test(params)) {
      return url
    }
  }
  return null
}

/** Detect if we are running from a packaged UnTread.app bundle (returns `/…/UnTread.app` or null in dev mode). */
export function detectAppBundlePath(execPath = process.execPath, platform: NodeJS.Platform = process.platform): string | null {
  if (platform !== 'darwin') return null
  const m = /^(.+\/UnTread\.app)\/Contents\/MacOS\/[^/]+$/.exec(execPath)
  return m ? m[1]! : null
}

/** Follow up to MAX_REDIRECTS manually, validating every hop against the HTTPS host allowlist. */
export async function safeFetch(
  url: string,
  opts?: { headers?: Record<string, string>; extraHosts?: ReadonlySet<string> },
): Promise<Response> {
  let cur = url
  for (let hop = 0; hop <= MAX_REDIRECTS; hop++) {
    if (!isAllowedDownloadUrl(cur, opts?.extraHosts)) throw new Error('拒绝访问非允许域名的更新地址')
    const res = await fetch(cur, {
      redirect: 'manual',
      headers: { 'user-agent': 'UnTread-Desktop', ...(opts?.headers ?? {}) },
    })
    if (res.status >= 300 && res.status < 400) {
      const loc = res.headers.get('location')
      if (!loc) throw new Error('更新重定向缺少目标地址')
      cur = new URL(loc, cur).toString()
      continue
    }
    if (!res.ok) throw new Error(`下载更新失败（HTTP ${res.status}）`)
    return res
  }
  throw new Error('更新重定向次数过多')
}

/**
 * Fetch GitHub Releases across up to `maxPages` pages (default 3) following RFC 8288 `Link: rel="next"` headers.
 * Every next-page URL is validated against the HTTPS GitHub host allowlist so non-client tags never hide desktop updates.
 */
export async function fetchReleases(opts?: {
  apiUrl?: string
  maxPages?: number
  extraHosts?: ReadonlySet<string>
}): Promise<GitHubRelease[]> {
  const maxPages = Math.max(1, opts?.maxPages ?? MAX_RELEASE_PAGES)
  const all: GitHubRelease[] = []
  let nextUrl: string | null = opts?.apiUrl ?? RELEASES_API
  for (let page = 0; page < maxPages && nextUrl; page++) {
    let res: Response
    try {
      res = await safeFetch(nextUrl, {
        headers: { accept: 'application/vnd.github+json' },
        extraHosts: opts?.extraHosts,
      })
    } catch (e) {
      if (page > 0 && all.length > 0) break
      throw e
    }
    const batch = (await res.json()) as unknown
    if (Array.isArray(batch)) {
      all.push(...(batch as GitHubRelease[]))
    }
    const next = parseNextLink(res.headers.get('link'))
    if (next && isAllowedDownloadUrl(next, opts?.extraHosts)) {
      nextUrl = next
    } else {
      nextUrl = null
    }
  }
  return all
}

/** Download a file to `destDir/<fileName>`, verify exact SHA-256 against `expectedSha`, and clean up on any error. */
export async function downloadAndVerify(
  url: string,
  destDir: string,
  fileName: string,
  expectedSha: string,
  opts?: { onProgress?: (pct: number) => void; extraHosts?: ReadonlySet<string> },
): Promise<string> {
  if (!/^[0-9a-f]{64}$/.test(expectedSha)) throw new Error('更新校验和格式不合法')
  const cleanName = path.basename(fileName)
  if (!cleanName || cleanName !== fileName || !/^[A-Za-z0-9._-]+$/.test(cleanName)) throw new Error('更新文件名不合法')

  mkdirSync(destDir, { recursive: true, mode: 0o700 })
  const dest = path.join(destDir, cleanName)
  const tmp = `${dest}.${process.pid}.${Date.now()}.tmp`

  const res = await safeFetch(url, { extraHosts: opts?.extraHosts })
  if (!res.body) throw new Error('更新响应体为空')
  const total = Number(res.headers.get('content-length') ?? 0)
  if (total > MAX_DOWNLOAD_BYTES) throw new Error('更新包体积超过安全上限')

  const hash = createHash('sha256')
  let received = 0
  let lastPct = -1
  const out = createWriteStream(tmp, { mode: 0o600 })
  try {
    for await (const chunk of Readable.fromWeb(res.body as never)) {
      const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk)
      received += buf.byteLength
      if (received > MAX_DOWNLOAD_BYTES) throw new Error('更新包体积超过安全上限')
      hash.update(buf)
      if (!out.write(buf)) await new Promise<void>((r) => out.once('drain', r))
      if (total > 0 && opts?.onProgress) {
        const pct = Math.min(99, Math.floor((received / total) * 100))
        if (pct !== lastPct) { lastPct = pct; opts.onProgress(pct) }
      }
    }
    await new Promise<void>((resolve, reject) => { out.once('error', reject); out.end(() => resolve()) })
    const actual = hash.digest('hex')
    if (actual !== expectedSha) throw new Error('更新包 SHA-256 校验未通过，已拒绝安装并清理')
    rmSync(dest, { force: true })
    await import('node:fs/promises').then((fs) => fs.rename(tmp, dest))
    opts?.onProgress?.(100)
    return dest
  } catch (e) {
    out.destroy()
    rmSync(tmp, { force: true })
    throw e
  }
}

/** Mount a verified macOS DMG read-only and spawn a detached post-exit atomic swap + relaunch script. */
export async function launchMacAppSwap(dmgPath: string, targetApp: string, parentPid = process.pid): Promise<void> {
  const mountDir = mkdtempSync(path.join(os.tmpdir(), 'ut-dmg-'))
  try {
    await execFileAsync('hdiutil', ['attach', '-nobrowse', '-readonly', '-mountpoint', mountDir, dmgPath])
  } catch {
    rmSync(mountDir, { recursive: true, force: true })
    throw new Error('无法挂载更新 DMG')
  }
  const sourceApp = path.join(mountDir, 'UnTread.app')
  if (!existsSync(path.join(sourceApp, 'Contents', 'Info.plist'))) {
    await execFileAsync('hdiutil', ['detach', mountDir, '-force']).catch(() => {})
    rmSync(mountDir, { recursive: true, force: true })
    throw new Error('更新 DMG 中未找到有效的 UnTread.app')
  }

  // Detached swap helper: waits for Electron to exit, copies verified .app via ditto, swaps atomically, detaches DMG, relaunches.
  const script = `
set -eu
pid="$1"; src="$2"; dst="$3"; mnt="$4"
cleanup() { hdiutil detach "$mnt" -force >/dev/null 2>&1 || true; rm -rf "$mnt" >/dev/null 2>&1 || true; }
trap cleanup EXIT
i=0
while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 60 ]; do sleep 0.5; i=$((i + 1)); done
staging="\${dst}.new.$$"
backup="\${dst}.prev.$$"
rm -rf "$staging" "$backup"
ditto "$src" "$staging"
if [ -d "$dst" ]; then mv "$dst" "$backup"; fi
if mv "$staging" "$dst"; then
  rm -rf "$backup"
  xattr -dr com.apple.quarantine "$dst" >/dev/null 2>&1 || true
else
  if [ -d "$backup" ]; then mv "$backup" "$dst" || true; fi
  exit 1
fi
open -a "$dst"
`
  const child = spawn('/bin/sh', ['-c', script, 'ut-swap', String(parentPid), sourceApp, targetApp, mountDir], {
    detached: true,
    stdio: 'ignore',
  })
  child.unref()
}

export class DesktopUpdater {
  #state: UpdateState
  #found: FoundRelease | null = null
  #downloadedDmg: string | null = null
  #swapLaunched = false
  #cacheDir: string
  #apiUrl: string
  #extraHosts?: ReadonlySet<string>
  #platform: NodeJS.Platform
  #onChange?: (s: UpdateState) => void
  #openPath: (file: string) => Promise<string>
  #quitApp: () => void
  #busy = false

  constructor(opts: {
    currentVersion: string
    cacheDir: string
    apiUrl?: string
    extraHosts?: ReadonlySet<string>
    platform?: NodeJS.Platform
    onChange?: (s: UpdateState) => void
    openPath: (file: string) => Promise<string>
    quitApp: () => void
  }) {
    this.#cacheDir = opts.cacheDir
    this.#apiUrl = opts.apiUrl ?? RELEASES_API
    this.#extraHosts = opts.extraHosts
    this.#platform = opts.platform ?? process.platform
    this.#onChange = opts.onChange
    this.#openPath = opts.openPath
    this.#quitApp = opts.quitApp
    this.#state = {
      status: 'idle',
      currentVersion: opts.currentVersion,
      latestVersion: null,
      releaseUrl: null,
      assetName: null,
      progressPct: null,
      error: null,
    }
  }

  state(): UpdateState { return { ...this.#state } }

  #set(patch: Partial<UpdateState>) {
    this.#state = { ...this.#state, ...patch }
    this.#onChange?.(this.state())
  }

  async check(): Promise<UpdateState> {
    if (this.#busy) return this.state()
    this.#busy = true
    this.#set({ status: 'checking', error: null, progressPct: null })
    try {
      const releases = await fetchReleases({
        apiUrl: this.#apiUrl,
        maxPages: MAX_RELEASE_PAGES,
        extraHosts: this.#extraHosts,
      })
      const found = pickReleaseUpdate(releases, this.#state.currentVersion, this.#platform, this.#extraHosts)
      if (!found || found.version !== this.#found?.version) {
        this.#downloadedDmg = null
        this.#swapLaunched = false
      }
      this.#found = found
      if (!found) {
        this.#set({ status: 'up_to_date', latestVersion: this.#state.currentVersion, releaseUrl: RELEASES_PAGE, assetName: null, error: null })
      } else {
        this.#set({ status: 'available', latestVersion: found.version, releaseUrl: found.releaseUrl, assetName: found.assetName, error: null })
      }
    } catch (e) {
      this.#set({ status: 'error', error: e instanceof Error ? e.message : '检查更新失败' })
    } finally {
      this.#busy = false
    }
    return this.state()
  }

  async #applyDownloadedDmg(dmgPath: string): Promise<void> {
    this.#set({ status: 'installing', progressPct: 100 })
    const bundle = detectAppBundlePath(process.execPath, this.#platform)
    let canSwap = false
    if (bundle) {
      try { accessSync(path.dirname(bundle), fsConst.W_OK); canSwap = true } catch { canSwap = false }
    }
    if (canSwap && bundle) {
      await launchMacAppSwap(dmgPath, bundle)
      this.#swapLaunched = true
      this.#set({ status: 'ready', progressPct: 100 })
      setTimeout(() => this.#quitApp(), 150)
    } else {
      const err = await this.#openPath(dmgPath)
      if (err) throw new Error('校验已通过，但无法自动打开 DMG')
      this.#set({ status: 'ready', progressPct: 100 })
    }
  }

  /** Download the available update, strictly verify SHA-256, and either swap+relaunch (packaged .app) or open the DMG. */
  async downloadAndInstall(): Promise<UpdateState> {
    if (this.#busy) return this.state()
    if (!this.#found) {
      await this.check()
      if (!this.#found) return this.state()
    }
    const target = this.#found
    if (!target.sumsUrl) {
      this.#set({ status: 'error', error: '该版本缺少 SHA256SUMS.txt 校验文件，已拒绝自动下载（可点前往发布页手动查看）' })
      return this.state()
    }
    this.#busy = true
    this.#set({ status: 'downloading', progressPct: 0, error: null })
    try {
      const sumsRes = await safeFetch(target.sumsUrl, { extraHosts: this.#extraHosts })
      const expectedSha = parseSha256Sums(await sumsRes.text(), target.assetName)
      if (!expectedSha) throw new Error('SHA256SUMS.txt 中未找到该安装包的校验和')

      const dmgPath = await downloadAndVerify(target.assetUrl, this.#cacheDir, target.assetName, expectedSha, {
        extraHosts: this.#extraHosts,
        onProgress: (pct) => this.#set({ status: 'downloading', progressPct: pct }),
      })
      this.#downloadedDmg = dmgPath
      await this.#applyDownloadedDmg(dmgPath)
    } catch (e) {
      this.#set({ status: 'error', progressPct: null, error: e instanceof Error ? e.message : '下载或安装更新失败' })
    } finally {
      this.#busy = false
    }
    return this.state()
  }

  /** Complete an already-verified update (relaunch swapped .app or open verified DMG), or download and install if not yet fetched. */
  async quitAndInstall(): Promise<UpdateState> {
    if (this.#busy) return this.state()
    if (this.#swapLaunched) {
      this.#quitApp()
      return this.state()
    }
    if (this.#downloadedDmg && existsSync(this.#downloadedDmg)) {
      this.#busy = true
      try {
        await this.#applyDownloadedDmg(this.#downloadedDmg)
      } catch (e) {
        this.#set({ status: 'error', progressPct: null, error: e instanceof Error ? e.message : '安装更新失败' })
      } finally {
        this.#busy = false
      }
      return this.state()
    }
    return this.downloadAndInstall()
  }
}
