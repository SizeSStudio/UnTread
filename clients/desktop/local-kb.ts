// Built-in federated Knowledge Base configuration, mount management, and on-demand ingest execution.
import { spawn } from 'node:child_process'
import { chmodSync, existsSync, mkdirSync, readFileSync, renameSync, statSync, writeFileSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import type { LocalKbInfo, LocalKbMount } from '../shared/src/bridge.ts'
import {
  appendLocalHubLog,
  buildBaseChildEnv,
  redactLogText,
  resolveHubDbPath,
} from './local-hub-bootstrap.ts'

/** @deprecated External 17842 browser inspector is retired; kept for facade compatibility. */
export const DEFAULT_LOCAL_KB_INSPECTOR_PORT = 17842

const CANONICAL_KB_DOMAIN_RE = /^(?:work|study|ref|archive):[a-z0-9][a-z0-9_-]{0,48}$/

const DEFAULT_KB_EXCLUDE_PATTERNS = [
  '/(?:\\.git|node_modules|\\.venv|venv|site-packages|__pycache__|\\.next|\\.nuxt|\\.expo|dist|build|target|Pods|DerivedData|vendor|\\.obsidian|\\.cache|\\.Trash|\\.system_generated|wiki-view)/',
  'inspector(?:-snapshot)?\\.html$',
  '/(?:me|cases|self|secrets|\\.ssh|\\.aws)/',
  '(?:\\.env|secrets\\.env|id_rsa|\\.pem$|\\.key$|\\.resolved$|package-lock\\.json|pnpm-lock\\.yaml)',
  '(?:bank\\s*statement|balance_transaction|账单|帳單|地址证明|身份证|护照|简历|resume|birth|bazi)',
  '(?:^|/)LICENSE(?:\\.md|\\.txt)?$',
]

export function expandTildePath(p: string, userHome: string): string {
  if (p === '~') return userHome
  if (p.startsWith('~/')) return path.join(userHome, p.slice(2))
  return p
}

export function resolveKbPathField(value: string, configDir: string, userHome: string): string {
  const expanded = expandTildePath(value, userHome)
  return path.isAbsolute(expanded) ? expanded : path.resolve(configDir, expanded)
}

/** Resolve host-side KB config path, preferring `~/.config/ut/kb.json`, `~/.config/sbot/kb.json`, else `<dataDir>/kb.json`. */
export function resolveLocalKbConfigPath(dataDir: string, userHome = os.homedir()): string {
  const utCfg = path.join(userHome, '.config', 'ut', 'kb.json')
  if (existsSync(utCfg)) return utCfg
  const sbotCfg = path.join(userHome, '.config', 'sbot', 'kb.json')
  if (existsSync(sbotCfg)) return sbotCfg
  return path.join(dataDir, 'kb.json')
}

/** Ensure a valid minimal KB config file exists (never overwrites existing host or local config). */
export function ensureLocalKbConfig(dataDir: string, userHome = os.homedir()): string {
  const cfgPath = resolveLocalKbConfigPath(dataDir, userHome)
  if (existsSync(cfgPath)) return cfgPath

  const kbDir = path.join(dataDir, 'kb')
  mkdirSync(kbDir, { recursive: true, mode: 0o700 })
  const minimal = {
    dbPath: path.join(kbDir, 'kb.sqlite'),
    snapshotHtmlPath: path.join(kbDir, 'inspector.html'),
    mcpLogPath: path.join(kbDir, 'mcp-usage.jsonl'),
    wikiViewDir: path.join(kbDir, 'wiki-view'),
    watchDirs: [] as string[],
    sessionLookbackDays: 30,
    maxFileBytes: 35_000_000,
    seedEntities: [
      {
        id: 'ent:domain:work',
        kind: 'domain',
        domain: 'work:main',
        name: 'Workspace',
        summary: 'Local UnTread workspace knowledge base',
      },
    ],
    routingRules: {
      defaultWorkDomain: 'work:main',
      domainLabels: {
        'work:main': 'Work',
        'work:untread': 'UnTread',
        'study:ai': 'AI Research',
        'study:personal': 'Personal',
        'ref:external': 'Reference',
        'archive:legacy': 'Archive',
      },
    },
    excludePatterns: DEFAULT_KB_EXCLUDE_PATTERNS,
    repoRoots: [] as Array<{ path: string; domain: string; org: string }>,
    wikiMounts: [] as Array<{ id: string; path: string; defaultDomain: string; category?: string }>,
    folderMounts: [] as Array<{
      id: string
      path: string
      domain: string
      category: string
      maxDepth: number
      extensions: string[]
    }>,
    agentLogSources: [] as Array<{ kind: string; path: string }>,
    onlineSources: [
      {
        id: 'untread-ledger',
        name: 'UnTread Ledger (Work Matters & Decided Approvals only)',
        script: './plugins/untread-ledger.mjs',
        enabled: true,
        timeoutMs: 10_000,
      },
    ],
  }
  const tmp = `${cfgPath}.${process.pid}.${Date.now()}.tmp`
  writeFileSync(tmp, `${JSON.stringify(minimal, null, 2)}\n`, { mode: 0o600 })
  if (process.platform !== 'win32') chmodSync(tmp, 0o600)
  renameSync(tmp, cfgPath)
  return cfgPath
}

/**
 * Normalize and validate a KB mount domain before persisting to `kb.json`.
 * Maps bare legacy values (`work` -> `work:main`, `personal`/`private`/`private_self`/`self` -> `study:personal`)
 * so personal mounts always receive `private_self` sensitivity and never leak into work queries.
 * Returns `null` for malformed or unrecognized domain strings.
 */
export function normalizeKbMountDomain(raw: unknown): string | null {
  if (raw === undefined || raw === null) return 'work:main'
  if (typeof raw !== 'string') return null
  const lower = raw.trim().toLowerCase()
  if (!lower) return 'work:main'
  if (lower === 'work') return 'work:main'
  if (
    lower === 'personal' ||
    lower === 'private' ||
    lower === 'private_self' ||
    lower === 'self' ||
    lower.startsWith('personal:') ||
    lower.startsWith('private:')
  ) {
    return 'study:personal'
  }
  if (CANONICAL_KB_DOMAIN_RE.test(lower)) return lower
  return null
}

/** Lenient display/repair normalizer for domains already stored on disk in `kb.json`. */
export function coerceLegacyKbDomain(raw: unknown): string {
  const normalized = normalizeKbMountDomain(raw)
  if (normalized) return normalized
  const trimmed = typeof raw === 'string' ? raw.trim() : ''
  if (!trimmed) return 'work:main'
  // Fail closed to private_self if an unrecognized legacy domain hints at personal/private data.
  if (/(?:personal|private|self)/i.test(trimmed)) return 'study:personal'
  return trimmed
}

/** Extract deduplicated mount entries from parsed `kb.json` content. */
export function extractKbMounts(json: Record<string, unknown>, userHome: string): LocalKbMount[] {
  const mounts: LocalKbMount[] = []
  const seen = new Set<string>()
  const addMountEntry = (rawPath: unknown, domain: unknown, category: string) => {
    if (typeof rawPath !== 'string' || !rawPath.trim()) return
    const normalized = expandTildePath(rawPath.trim(), userHome)
    if (seen.has(normalized)) return
    seen.add(normalized)
    mounts.push({
      path: rawPath.trim(),
      domain: coerceLegacyKbDomain(domain),
      category,
    })
  }
  if (Array.isArray(json.repoRoots)) {
    for (const r of json.repoRoots as Array<Record<string, unknown>>) {
      addMountEntry(r?.path, r?.domain, 'repo_doc')
    }
  }
  if (Array.isArray(json.wikiMounts)) {
    for (const w of json.wikiMounts as Array<Record<string, unknown>>) {
      addMountEntry(w?.path, w?.defaultDomain, typeof w?.category === 'string' ? w.category : 'wiki_note')
    }
  }
  if (Array.isArray(json.folderMounts)) {
    for (const f of json.folderMounts as Array<Record<string, unknown>>) {
      addMountEntry(f?.path, f?.domain, typeof f?.category === 'string' ? f.category : 'office_doc')
    }
  }
  return mounts
}

/** Parse concise summary lines from `kb/src/cli.ts ingest` stdout. */
export function parseKbIngestSummary(stdout: string): string {
  const lines = stdout
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter((l) => /^(?:Elapsed:|Entities:|Events:)/.test(l))
  return lines.join(' | ') || '知识库扫描已完成'
}

export type LocalKbControllerOpts = {
  dataDir: string
  userHome: string
  nodeExec: string
  resolveRoot: () => string
  isNodeRunning: () => boolean
  restartLocalNodeIfRunning: () => Promise<void>
}

export class LocalKbController {
  readonly #opts: LocalKbControllerOpts

  constructor(opts: LocalKbControllerOpts) {
    this.#opts = opts
  }

  #repairLegacyMountDomains(json: Record<string, unknown>): boolean {
    let changed = false
    const repairList = (key: 'repoRoots' | 'wikiMounts' | 'folderMounts', field: 'domain' | 'defaultDomain') => {
      const list = json[key]
      if (!Array.isArray(list)) return
      for (const item of list) {
        if (!item || typeof item !== 'object') continue
        const rec = item as Record<string, unknown>
        const current = typeof rec[field] === 'string' ? rec[field] : ''
        const fixed = coerceLegacyKbDomain(current)
        if (fixed !== current) {
          rec[field] = fixed
          changed = true
        }
      }
    }
    repairList('repoRoots', 'domain')
    repairList('wikiMounts', 'defaultDomain')
    repairList('folderMounts', 'domain')
    return changed
  }

  #readKbConfigRaw(): { configPath: string; json: Record<string, unknown> } {
    const configPath = ensureLocalKbConfig(this.#opts.dataDir, this.#opts.userHome)
    try {
      const json = JSON.parse(readFileSync(configPath, 'utf8')) as Record<string, unknown>
      return { configPath, json: json && typeof json === 'object' ? json : {} }
    } catch {
      return { configPath, json: {} }
    }
  }

  #writeKbConfigRaw(configPath: string, json: Record<string, unknown>): void {
    mkdirSync(path.dirname(configPath), { recursive: true, mode: 0o700 })
    const tmp = `${configPath}.${process.pid}.${Date.now()}.tmp`
    writeFileSync(tmp, `${JSON.stringify(json, null, 2)}\n`, { mode: 0o600 })
    if (process.platform !== 'win32') chmodSync(tmp, 0o600)
    renameSync(tmp, configPath)
  }

  kbInfo(): LocalKbInfo {
    const { configPath, json } = this.#readKbConfigRaw()
    const configDir = path.dirname(configPath)
    const mounts = extractKbMounts(json, this.#opts.userHome)
    const dbPath = resolveKbPathField(
      typeof json.dbPath === 'string' && json.dbPath.trim() ? json.dbPath.trim() : './kb/kb.sqlite',
      configDir,
      this.#opts.userHome,
    )
    return {
      configPath,
      nodeRunning: this.#opts.isNodeRunning(),
      mounts,
      dbPath,
      // External 17842 browser inspector is retired for security (in-app workbench replaces it).
      hasInspector: false,
    }
  }

  /** Initialize a fresh KB SQLite database once on first startup (fast on empty mounts). */
  async ensureInitialDb(runtimeRoot: string, baseEnv: NodeJS.ProcessEnv): Promise<string> {
    const kbCfg = ensureLocalKbConfig(this.#opts.dataDir, this.#opts.userHome)
    const kbInfoBefore = this.kbInfo()
    const kbCli = path.join(runtimeRoot, 'kb', 'src', 'cli.ts')
    if (!existsSync(kbInfoBefore.dbPath) && existsSync(kbCli)) {
      await new Promise<void>((resolve) => {
        const initChild = spawn(this.#opts.nodeExec, [kbCli, '--config', kbCfg, 'ingest', '--skip-online'], {
          cwd: this.#opts.dataDir,
          env: { ...baseEnv, UNTREAD_KB_CONFIG: kbCfg, UNTREAD_DB_PATH: resolveHubDbPath(this.#opts.dataDir) },
          stdio: ['ignore', 'ignore', 'pipe'],
        })
        const t = setTimeout(() => { try { initChild.kill('SIGTERM') } catch { /* ignore */ }; resolve() }, 10_000)
        t.unref()
        initChild.once('error', () => { clearTimeout(t); resolve() })
        initChild.once('exit', () => { clearTimeout(t); resolve() })
      })
    }
    return kbCfg
  }

  async addKbMount(dirPath: string, domain = 'work:main'): Promise<{ ok: true; info: LocalKbInfo } | { ok: false; error: string }> {
    const resolvedDir = path.resolve(expandTildePath(String(dirPath ?? '').trim(), this.#opts.userHome))
    if (!resolvedDir || !existsSync(resolvedDir)) {
      return { ok: false, error: '所选目录不存在' }
    }
    try {
      if (!statSync(resolvedDir).isDirectory()) return { ok: false, error: '请选择文件夹而非单个文件' }
    } catch {
      return { ok: false, error: '无法读取所选目录' }
    }

    const safeDomain = normalizeKbMountDomain(domain)
    if (!safeDomain) {
      return { ok: false, error: '无效的挂载域，请使用 work:main 或 study:personal 等规范域' }
    }
    const { configPath, json } = this.#readKbConfigRaw()
    this.#repairLegacyMountDomains(json)
    const norm = (p: unknown) => (typeof p === 'string' ? path.resolve(expandTildePath(p.trim(), this.#opts.userHome)) : '')

    const repoRoots = Array.isArray(json.repoRoots) ? [...(json.repoRoots as Array<Record<string, unknown>>)] : []
    const wikiMounts = Array.isArray(json.wikiMounts) ? [...(json.wikiMounts as Array<Record<string, unknown>>)] : []
    const folderMounts = Array.isArray(json.folderMounts) ? [...(json.folderMounts as Array<Record<string, unknown>>)] : []
    const watchDirs = Array.isArray(json.watchDirs) ? [...(json.watchDirs as string[])] : []

    let alreadyMounted = false
    for (const r of repoRoots) {
      if (norm(r?.path) === resolvedDir) {
        r.domain = safeDomain
        alreadyMounted = true
      }
    }
    for (const w of wikiMounts) {
      if (norm(w?.path) === resolvedDir) {
        w.defaultDomain = safeDomain
        alreadyMounted = true
      }
    }
    for (const f of folderMounts) {
      if (norm(f?.path) === resolvedDir) {
        f.domain = safeDomain
        alreadyMounted = true
      }
    }

    if (!alreadyMounted) {
      if (existsSync(path.join(resolvedDir, '.git'))) {
        repoRoots.push({ path: resolvedDir, domain: safeDomain, org: path.basename(resolvedDir) || 'repo' })
      } else {
        const slug = (path.basename(resolvedDir) || 'folder')
          .toLowerCase()
          .replace(/[^a-z0-9]+/g, '-')
          .replace(/^-+|-+$/g, '') || 'folder'
        const id = `${slug}-${Date.now().toString(36)}`
        folderMounts.push({
          id,
          path: resolvedDir,
          domain: safeDomain,
          category: 'office_doc',
          maxDepth: 4,
          extensions: ['.md', '.txt', '.pdf', '.docx', '.xlsx', '.pptx', '.csv', '.html'],
        })
      }
    }
    if (!watchDirs.some((w) => norm(w) === resolvedDir)) {
      watchDirs.push(resolvedDir)
    }

    json.repoRoots = repoRoots
    json.wikiMounts = wikiMounts
    json.folderMounts = folderMounts
    json.watchDirs = watchDirs
    this.#writeKbConfigRaw(configPath, json)
    await this.#opts.restartLocalNodeIfRunning()
    return { ok: true, info: this.kbInfo() }
  }

  async removeKbMount(dirPath: string): Promise<{ ok: true; info: LocalKbInfo } | { ok: false; error: string }> {
    const raw = String(dirPath ?? '').trim()
    if (!raw) return { ok: false, error: '未指定要移除的目录' }
    const targetNorm = path.resolve(expandTildePath(raw, this.#opts.userHome))
    const norm = (p: unknown) => (typeof p === 'string' ? path.resolve(expandTildePath(p.trim(), this.#opts.userHome)) : '')

    const { configPath, json } = this.#readKbConfigRaw()
    if (Array.isArray(json.repoRoots)) {
      json.repoRoots = (json.repoRoots as Array<Record<string, unknown>>).filter((r) => norm(r?.path) !== targetNorm && r?.path !== raw)
    }
    if (Array.isArray(json.wikiMounts)) {
      json.wikiMounts = (json.wikiMounts as Array<Record<string, unknown>>).filter((w) => norm(w?.path) !== targetNorm && w?.path !== raw)
    }
    if (Array.isArray(json.folderMounts)) {
      json.folderMounts = (json.folderMounts as Array<Record<string, unknown>>).filter((f) => norm(f?.path) !== targetNorm && f?.path !== raw)
    }
    if (Array.isArray(json.watchDirs)) {
      json.watchDirs = (json.watchDirs as string[]).filter((w) => norm(w) !== targetNorm && w !== raw)
    }
    this.#repairLegacyMountDomains(json)
    this.#writeKbConfigRaw(configPath, json)
    await this.#opts.restartLocalNodeIfRunning()
    return { ok: true, info: this.kbInfo() }
  }

  async ingestKbNow(): Promise<{ ok: true; summary: string } | { ok: false; error: string }> {
    let runtimeRoot: string
    try {
      runtimeRoot = this.#opts.resolveRoot()
    } catch (e) {
      return { ok: false, error: e instanceof Error ? e.message : '未找到内置知识库运行时' }
    }
    const kbCli = path.join(runtimeRoot, 'kb', 'src', 'cli.ts')
    if (!existsSync(kbCli)) return { ok: false, error: '当前包未包含内置知识库引擎 (kb/src/cli.ts)' }

    const { configPath, json } = this.#readKbConfigRaw()
    if (this.#repairLegacyMountDomains(json)) {
      this.#writeKbConfigRaw(configPath, json)
    }
    mkdirSync(this.#opts.dataDir, { recursive: true, mode: 0o700 })

    return new Promise((resolve) => {
      const stdout: string[] = []
      const stderr: string[] = []
      const child = spawn(this.#opts.nodeExec, [kbCli, '--config', configPath, 'ingest', '--export-ui'], {
        cwd: this.#opts.dataDir,
        env: {
          ...buildBaseChildEnv(this.#opts.userHome),
          UNTREAD_KB_CONFIG: configPath,
          UNTREAD_DB_PATH: resolveHubDbPath(this.#opts.dataDir),
        },
        stdio: ['ignore', 'pipe', 'pipe'],
      })
      const timer = setTimeout(() => {
        try { child.kill('SIGTERM') } catch { /* ignore */ }
      }, 120_000)
      timer.unref()

      child.stdout?.on('data', (b: Buffer) => stdout.push(b.toString('utf8')))
      child.stderr?.on('data', (b: Buffer) => stderr.push(b.toString('utf8')))
      child.once('error', (err) => {
        clearTimeout(timer)
        resolve({ ok: false, error: `扫描失败：${err.message}` })
      })
      child.once('exit', (code) => {
        clearTimeout(timer)
        if (code !== 0) {
          const msg = redactLogText(stderr.join('') || stdout.join('')).trim().slice(0, 260)
          appendLocalHubLog(this.#opts.dataDir, 'kb-ingest', msg || `exit ${code}`)
          resolve({ ok: false, error: msg || `知识库扫描退出码 ${code ?? 'unknown'}` })
          return
        }
        const summary = parseKbIngestSummary(stdout.join(''))
        void this.#opts.restartLocalNodeIfRunning().finally(() => {
          resolve({ ok: true, summary })
        })
      })
    })
  }

  async openKbInspector(): Promise<{ ok: true; url: string } | { ok: false; error: string }> {
    return { ok: false, error: '外部知识总控台（17842）已停用，请直接在应用内查看知识库' }
  }

  async stopInspector(): Promise<void> {
    // External 17842 inspector is retired; kept as a no-op for LocalHubManager compatibility.
  }
}
