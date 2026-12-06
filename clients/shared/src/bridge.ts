// What Electron's preload gives the page (07 bridge; desktop/preload.cjs). Android has no bridge: it uses the
// device-key module directly. The private key never crosses: the page gets a public key and signatures.
import type { PairCode } from '../../../protocol/pair.ts'
import type { Pairing as BasePairing, SigPurpose } from './conn/machine.ts'

export type Pairing = BasePairing & {
  mode?: 'local' | 'remote'
  host?: string
}

export type LocalHubState = {
  state: 'stopped' | 'starting' | 'running' | 'error'
  dataDir: string
  port: number | null
  hubPk: string | null
  hasExistingData: boolean
  migratedBackups: string[]
  managedBy?: 'embedded' | 'launchd'
  error?: string
}

export type LocalHubProgressStep = 'init' | 'relay' | 'hub' | 'pair' | 'connecting'

export type ProgressStep =
  | 'clone' | 'hub' | 'relay' | 'link' | 'pair' | 'tunnel' | 'connecting'
  | 'stop_local' | 'preflight' | 'upload' | 'verify'

export type BootstrapPreflight = {
  ok: boolean
  os: string
  node: string | null
  nodeMajor: number | null
  git: boolean
  curl: boolean
  openssl: boolean
  sudo: boolean
  systemd: boolean
  sbotUser: boolean
  sbotHGroup: boolean
  hubActive: boolean
  relayActive: boolean
  data: 'absent' | 'hub_only' | 'present'
}

export type BootstrapResult = BootstrapPreflight | { ok: false; error: string }
export type BootstrapActionResult = { ok: true } | { ok: false; error: string }
export type TunnelStatus = { state: 'off' | 'starting' | 'up' | 'reconnecting' | 'error'; host: string | null; localPort: number; error?: string }

export type UpdateState = {
  status: 'idle' | 'checking' | 'up_to_date' | 'available' | 'downloading' | 'installing' | 'ready' | 'error'
  currentVersion: string
  latestVersion: string | null
  releaseUrl: string | null
  assetName: string | null
  progressPct: number | null
  error: string | null
}

export type ModelTierPrice = {
  input?: number
  output?: number
  cache_read?: number
  cache_write?: number
}

export type SavedModelProfileSummary = {
  id: string
  label: string
  savedAt: number
  endpoints: Array<{ name: string; base_url: string; auth: 'bearer' | 'x-api-key'; key_ref: string; api?: 'anthropic' | 'openai'; has_secret: boolean }>
  tiers: Record<string, { endpoint: string; model: string; price?: ModelTierPrice; thinking_budget?: number }>
}

export type SaveModelProfileReq = {
  label?: string
  endpoints: Array<{ name: string; base_url: string; auth: 'bearer' | 'x-api-key'; key_ref: string; api?: 'anthropic' | 'openai'; api_key?: string }>
  tiers: Record<string, { endpoint: string; model: string; price?: ModelTierPrice; thinking_budget?: number }>
}

/** Which build of the desktop app this is (desktop/build-info.ts). sha null: a packaged build without a stamp. */
export type AppBuildInfo = {
  version: string
  sha: string | null
  /** as `git rev-parse --short HEAD` printed it at build time */
  short: string | null
  /** built from a tree with uncommitted changes to tracked files */
  dirty: boolean
  builtAt: string | null
  /** stamp: written when packaging; checkout: a run from a git checkout (`electron .`); unknown: neither */
  source: 'stamp' | 'checkout' | 'unknown'
}

export type LocalKbMount = { path: string; domain: string; category: string }

export type LocalKbInfo = {
  configPath: string
  nodeRunning: boolean
  mounts: LocalKbMount[]
  dbPath: string
  hasInspector: boolean
}

export type ArtifactSiteFile = {
  path: string
  bytes?: Uint8Array
  base64?: string
  mime?: string
}

export type StageArtifactSiteReq = {
  id: string
  version?: number | string
  entry?: string
  files: ArtifactSiteFile[]
  allowNetwork?: boolean
}

export type StageArtifactWidgetReq = {
  id: string
  html: string
  themeVars?: Record<string, string>
  theme?: 'light' | 'dark'
  allowNetwork?: boolean
}

export type StagedArtifact = {
  token: string
  url: string
  origin: string
  allowNetwork: boolean
}

export type UtBridge = {
  device: { publicKey(): Promise<string>; sign(handshakeHash: string, challenge: string, purpose: SigPurpose): Promise<string> }
  pair: {
    /** main checks the code and the key store (refuses basic_text), keeps the code in memory, reloads for the CSP */
    accept(link: string): Promise<{ ok: true } | { ok: false; error: string }>
    pending(): Promise<PairCode | null>
    cancel(): Promise<void>
    save(p: Pairing): Promise<void>
    current(): Promise<Pairing | null>
    forget(): Promise<void>
    onLink(cb: (link: string) => void): void
  }
  link: { open(url: string): Promise<boolean> }
  /** S0: read-only identity of this build (设置 › 运行状态) + reveal local data directory in OS file manager. */
  app?: {
    info(): Promise<AppBuildInfo>
    openDataDir?: (scope?: 'local-hub' | 'userData') => Promise<{ ok: true; path: string } | { ok: false; error: string }>
  }
  /** W3: agent HTML → main checks sha256(bytes) = sha, writes <temp>/ut-html/<sha>.html, opens it in the system
   * browser; false = refused. Older desktop builds don't have it. */
  html?: { open(sha: string, bytes: Uint8Array): Promise<boolean> }
  /** Isolated ut-artifact:// in-app HTML preview & inline Generative UI widget runtime (never gets preload/IPC). */
  artifact?: {
    stageSite(req: StageArtifactSiteReq): Promise<StagedArtifact>
    stageWidget(req: StageArtifactWidgetReq): Promise<StagedArtifact>
    setNetwork(token: string, allowNetwork: boolean): Promise<boolean>
    revoke(token: string): Promise<boolean>
  }
  /** W7 Mac-only SSH setup & managed loopback tunnel; main process returns redacted, structured results only. */
  bootstrap?: {
    preflight(target: { host: string }): Promise<BootstrapResult>
    initialize(target: { host: string }, confirmation: string): Promise<BootstrapResult>
    provision(target: { host: string }, confirmation: string): Promise<BootstrapActionResult>
    connectExisting(target: { host: string }): Promise<BootstrapActionResult>
    migrateLocal?: (target: { host: string }) => Promise<{ ok: true; backupDir: string } | { ok: false; error: string }>
    upgrade?: (target: { host: string }) => Promise<BootstrapActionResult>
    restart?: (target: { host: string }) => Promise<BootstrapActionResult>
    tunnelStatus(): Promise<TunnelStatus>
    onTunnelStatus?: (cb: (st: TunnelStatus) => void) => () => void
    onProgress(cb: (step: ProgressStep) => void): () => void
  }
  /** Built-in zero-VPS local Hub + loopback Relay managed by Electron main process. */
  localHub?: {
    status(): Promise<LocalHubState>
    startAndPair(): Promise<{ ok: true } | { ok: false; error: string }>
    restart(): Promise<{ ok: true } | { ok: false; error: string }>
    stop(): Promise<{ ok: true }>
    onStatus(cb: (state: LocalHubState) => void): () => void
    onProgress(cb: (step: LocalHubProgressStep) => void): () => void
  }
  /** Desktop native OS notifications & dock badge (Electron main process). */
  notify?: {
    show(opts: { title: string; body: string; ref?: string }): Promise<void>
    badge(count: number): Promise<void>
    onClick(cb: (ref: string) => void): () => void
  }
  /** Desktop in-app updater (GitHub Releases, SHA-256 verified in main process). */
  updater?: {
    state(): Promise<UpdateState>
    check(): Promise<UpdateState>
    download(): Promise<UpdateState>
    quitAndInstall?: () => Promise<UpdateState>
    onStatus(cb: (st: UpdateState) => void): () => void
  }
  /** Encrypted OS-keychain model provider & tier archive; restore runs strictly in main process (zero plaintext keys over IPC). */
  modelVault?: {
    list(): Promise<SavedModelProfileSummary[]>
    save(profile: SaveModelProfileReq): Promise<{ ok: true; summary: SavedModelProfileSummary } | { ok: false; error: string }>
    restoreToLocalHub(id: string): Promise<{ ok: true; endpointsCount: number } | { ok: false; error: string }>
    remove(id: string): Promise<{ ok: true }>
  }
  /** Built-in federated Knowledge Base manager (PR #89): mount local dirs, trigger ingest, and open inspector UI. */
  localKb?: {
    info(): Promise<LocalKbInfo>
    addMount(domain?: string): Promise<{ ok: true; info: LocalKbInfo } | { ok: false; cancelled?: boolean; error?: string }>
    removeMount(dirPath: string): Promise<{ ok: true; info: LocalKbInfo } | { ok: false; error: string }>
    ingestNow(): Promise<{ ok: true; summary: string } | { ok: false; error: string }>
    openInspector(): Promise<{ ok: true; url: string } | { ok: false; error: string }>
  }
}

export type SbotBridge = UtBridge

export const bridge: UtBridge | undefined =
  typeof window !== 'undefined'
    ? ((window as unknown as { ut?: UtBridge; sbot?: UtBridge }).ut ?? (window as unknown as { sbot?: UtBridge }).sbot)
    : undefined
