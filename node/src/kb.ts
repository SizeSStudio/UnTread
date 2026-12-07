// Node-local Knowledge Base bridge (protocol/node/kb.ts <-> kb/src/index.ts).
// Uses short-lived read-only SQLite handles per status()/query() call (closed immediately in finally) so the node
// daemon never pins WAL frames; local file watcher opens a writable handle only during active debounced ingests.
import { existsSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import type { DatabaseSync } from "node:sqlite";
import { z } from "zod";
import {
  KbApplyL3Req,
  KbApplyMetaReq,
  KbCommitBlobReq,
  KbPushDeltaReq,
  KbQueryReq,
  KbRenderPreviewReq,
  type KbApplyL3Res,
  type KbApplyMetaRes,
  type KbCapability,
  type KbCommitBlobRes,
  type KbNotifyReq,
  type KbPushDeltaRes,
  type KbQueryRes,
  type KbRenderPreviewRes,
  type KbScope,
} from "../../protocol/node/kb.ts";
import {
  ApplyDeltaError,
  applyDeltaInTx,
  CommitBlobError,
  commitStagedBlob,
  dispatchKbTool,
  expandHome,
  getKbStatus,
  IngestLeaseBusyError,
  isDeltaBatchApplied,
  KB_TOOLS,
  KB_VERSION,
  KbReadOnlyRecoveryError,
  loadKbConfig,
  MAX_NOTIFY_DOCS,
  openDb,
  resolveArtifactBlob,
  resolveKbConfigPath,
  startLocalWatchers,
  verifyDeltaBlobsBeforeTx,
  withDbWriteLock,
  withReadOnlyDb,
  type KbConfig,
  type LoadedKbConfig,
} from "../../kb/src/index.ts";
import {
  applyDocMetaOverride,
  DocMetaError,
  type ApplyDocMetaInput,
  type ApplyDocMetaResult,
} from "../../kb/src/curation/override.ts";
import {
  applyL3Results,
  type ApplyL3Item,
  type ApplyL3Result,
} from "../../kb/src/curation/llm-classify.ts";
import {
  drainVaultUploadQueue,
  resolveIngestBlobStore,
} from "../../kb/src/vault/ingest-hook.ts";
import {
  PreviewError,
  renderOfficePreview,
  type SofficeRunner,
} from "../../kb/src/vault/preview.ts";
import { createBlobStore } from "../../kb/src/vault/store.ts";
import {
  VaultInvalidKeyError,
  VaultKeyMissingError,
  VaultTooLargeError,
  type BlobStore,
  type VaultConfig,
} from "../../kb/src/vault/types.ts";
import { loadNodeSecrets } from "./config.ts";

export const APPLY_META_LOCK_TIMEOUT_MS = 10_000;
export const APPLY_L3_LOCK_TIMEOUT_MS = 30_000;
export const APPLY_DELTA_LOCK_TIMEOUT_MS = 30_000;
export const VAULT_DRAIN_INTERVAL_MS = 60_000;

const KbApplyDeltaWireReq = KbPushDeltaReq.extend({
  origin_node: z.string().min(1).max(128),
});

export interface NodeKb {
  readonly enabled: boolean;
  config(): LoadedKbConfig | undefined;
  status(): KbCapability | undefined;
  query(body: unknown): { status: number; body: unknown };
  applyMeta(body: unknown): Promise<{ status: number; body: unknown }>;
  applyL3(body: unknown): Promise<{ status: number; body: unknown }>;
  commitBlob(body: unknown): Promise<{ status: number; body: unknown }>;
  applyDelta(body: unknown): Promise<{ status: number; body: unknown }>;
  renderPreview(body: unknown): Promise<{ status: number; body: unknown }>;
  drainVaultOnce(): Promise<void>;
  close(): void;
}

export interface NodeKbWriteOps {
  applyDocMetaOverride?: (db: DatabaseSync, input: ApplyDocMetaInput, cfg?: KbConfig) => ApplyDocMetaResult | Promise<ApplyDocMetaResult>;
  applyL3Results?: (db: DatabaseSync, items: readonly ApplyL3Item[], cfg?: KbConfig) => ApplyL3Result | Promise<ApplyL3Result>;
  resolveIngestBlobStore?: typeof resolveIngestBlobStore;
  drainVaultUploadQueue?: typeof drainVaultUploadQueue;
  renderOfficePreview?: typeof renderOfficePreview;
  runSoffice?: SofficeRunner;
  sofficeBin?: string;
}

export interface NodeKbOpts {
  configPath?: string;
  env?: NodeJS.ProcessEnv;
  watch?: boolean;
  sockPath?: string;
  kbIncomingDir?: string;
  log?: (msg: string, fields?: Record<string, unknown>) => void;
  applyMetaTimeoutMs?: number;
  applyL3TimeoutMs?: number;
  applyDeltaTimeoutMs?: number;
  notifyHub?: (req: KbNotifyReq) => Promise<void>;
  onLocalSync?: () => void;
  writeOps?: NodeKbWriteOps;
}

const SCOPE_RANK: Record<KbScope, number> = {
  work_only: 0,
  non_sensitive: 1,
  owner: 2,
};

function expandTilde(p: string, baseDir: string): string {
  if (p.startsWith("~/")) return join(homedir(), p.slice(2));
  return resolve(baseDir, p);
}

/**
 * Resolve kb.json respecting test/process env overrides without leaking host ~/.config when isolated.
 * Discovery order: explicit -> UNTREAD_KB_CONFIG -> UT/SBOT_NODE_CONFIG/kb.json ->
 * $UT_HOME/kb.json -> ~/.config/ut/kb.json -> $SBOT_HOME/kb.json -> ~/.config/sbot/kb.json.
 */
export function resolveNodeKbConfig(explicit?: string, env: NodeJS.ProcessEnv = process.env): string | null {
  if (env.UT_KB_DISABLE === "1" || env.SBOT_KB_DISABLE === "1") return null;
  if (explicit !== undefined) {
    const trimmed = explicit.trim();
    if (!trimmed || trimmed === "off" || trimmed === "none") return null;
    const abs = resolve(expandHome(trimmed));
    return existsSync(abs) ? abs : null;
  }
  if ("UNTREAD_KB_CONFIG" in env) {
    const raw = (env.UNTREAD_KB_CONFIG ?? "").trim();
    if (!raw || raw === "off" || raw === "none") return null;
    const abs = resolve(expandHome(raw));
    return existsSync(abs) ? abs : null;
  }
  const nodeCfgOverride = env.UT_NODE_CONFIG || env.SBOT_NODE_CONFIG;
  if (nodeCfgOverride) {
    const candidate = join(resolve(nodeCfgOverride), "kb.json");
    return existsSync(candidate) ? candidate : null;
  }
  const utHome = env.UT_HOME?.trim();
  if (utHome) {
    const candidate = join(resolve(expandHome(utHome)), "kb.json");
    if (existsSync(candidate)) return candidate;
  }
  const envHome = env.HOME?.trim();
  if (envHome && resolve(envHome) !== resolve(homedir())) {
    const utCand = join(resolve(envHome), ".config", "ut", "kb.json");
    if (existsSync(utCand)) return utCand;
    const sbotHome = env.SBOT_HOME?.trim();
    if (sbotHome) {
      const sc = join(resolve(expandHome(sbotHome)), "kb.json");
      if (existsSync(sc)) return sc;
    }
    const sbotCand = join(resolve(envHome), ".config", "sbot", "kb.json");
    return existsSync(sbotCand) ? sbotCand : null;
  }
  if (utHome || env.SBOT_HOME?.trim()) {
    const sbotHome = env.SBOT_HOME?.trim();
    if (sbotHome) {
      const sc = join(resolve(expandHome(sbotHome)), "kb.json");
      if (existsSync(sc)) return sc;
    }
    return null;
  }
  return resolveKbConfigPath(undefined, env);
}

class KbWriteLockTimeoutError extends Error {
  readonly code = "kb_busy";
  constructor(timeoutMs: number) {
    super(`知识库写入锁等待超时（${timeoutMs}ms），请稍后重试`);
    this.name = "KbWriteLockTimeoutError";
  }
}

function isBusySqliteError(err: unknown): boolean {
  if (err instanceof KbWriteLockTimeoutError || err instanceof IngestLeaseBusyError) return true;
  if (!err || typeof err !== "object") return false;
  const e = err as { errcode?: unknown; code?: unknown; message?: unknown };
  const code = Number(e.errcode);
  if (code === 5 || code === 6 || code === 517 || code === 261) return true; // SQLITE_BUSY / SQLITE_LOCKED
  return /SQLITE_BUSY|SQLITE_LOCKED|database is locked/i.test(String(e.message ?? ""));
}

function resolveKbIncomingDir(opts: NodeKbOpts, env: NodeJS.ProcessEnv): string {
  if (opts.kbIncomingDir?.trim()) return resolve(opts.kbIncomingDir.trim());
  if (env.UT_KB_INCOMING_DIR?.trim()) return resolve(env.UT_KB_INCOMING_DIR.trim());
  if (opts.sockPath?.trim()) return join(dirname(dirname(resolve(opts.sockPath.trim()))), "kb-incoming");
  const envSock = env.UT_NODE_SOCK ?? env.SBOT_NODE_SOCK;
  if (envSock?.trim()) return join(dirname(dirname(resolve(envSock.trim()))), "kb-incoming");
  const utHome = env.UT_HOME ?? env.SBOT_HOME;
  if (utHome?.trim()) return join(resolve(expandHome(utHome.trim())), "kb-incoming");
  return join(tmpdir(), "ut-kb-incoming");
}

function defaultVaultCfg(kb: LoadedKbConfig): VaultConfig {
  if (kb.cfg.vault) return kb.cfg.vault;
  return {
    driver: "file",
    localDir: join(dirname(kb.cfg.dbPath), "vault"),
    spoolDir: join(dirname(kb.cfg.dbPath), "vault-spool"),
  };
}

export function createNodeKb(opts: NodeKbOpts = {}): NodeKb {
  const env = opts.env ?? process.env;
  const log = opts.log ?? (() => {});
  const configPath = resolveNodeKbConfig(opts.configPath, env);
  const applyMetaTimeoutMs = opts.applyMetaTimeoutMs ?? APPLY_META_LOCK_TIMEOUT_MS;
  const applyL3TimeoutMs = opts.applyL3TimeoutMs ?? APPLY_L3_LOCK_TIMEOUT_MS;
  const applyDeltaTimeoutMs = opts.applyDeltaTimeoutMs ?? APPLY_DELTA_LOCK_TIMEOUT_MS;
  const applyMetaFn = opts.writeOps?.applyDocMetaOverride ?? applyDocMetaOverride;
  const applyL3Fn = opts.writeOps?.applyL3Results ?? applyL3Results;
  const resolveStoreFn = opts.writeOps?.resolveIngestBlobStore ?? resolveIngestBlobStore;
  const drainQueueFn = opts.writeOps?.drainVaultUploadQueue ?? drainVaultUploadQueue;
  const renderPreviewFn = opts.writeOps?.renderOfficePreview ?? renderOfficePreview;
  let loaded: LoadedKbConfig | null = null;
  let watcher: { close: () => void; watchedCount: number } | null = null;
  let drainTimer: ReturnType<typeof setInterval> | null = null;
  let draining = false;
  let failed = false;
  let closed = false;
  // Per-NodeKb serialized write queue with bounded acquisition timeout (maps timeouts to 503 kb_busy).
  let writeTail: Promise<void> = Promise.resolve();

  const runWriteWithTimeout = async <T>(timeoutMs: number, fn: () => Promise<T> | T): Promise<T> => {
    const prev = writeTail;
    let release!: () => void;
    const gate = new Promise<void>((res) => { release = res; });
    writeTail = prev.then(() => gate, () => gate);

    let timedOut = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      await Promise.race([
        prev,
        new Promise<never>((_, rej) => {
          timer = setTimeout(() => {
            timedOut = true;
            rej(new KbWriteLockTimeoutError(timeoutMs));
          }, timeoutMs);
          timer.unref?.();
        }),
      ]);
    } catch (err) {
      // Wait for prior turn to settle before releasing our queued gate so later callers keep FIFO order.
      void prev.finally(() => release());
      throw err;
    } finally {
      if (timer) clearTimeout(timer);
    }

    if (timedOut) {
      release();
      throw new KbWriteLockTimeoutError(timeoutMs);
    }
    try {
      return await fn();
    } finally {
      release();
    }
  };

  const runVaultDrainOnce = async (kb: LoadedKbConfig): Promise<void> => {
    if (closed || draining || !kb.cfg.vault || !existsSync(kb.cfg.dbPath)) return;
    draining = true;
    let resolvedStore: ReturnType<typeof resolveIngestBlobStore> = null;
    let db: DatabaseSync | null = null;
    try {
      const secrets = loadNodeSecrets(env);
      resolvedStore = resolveStoreFn(
        kb.cfg,
        { getSecret: (k: string) => secrets.get(k) } as Parameters<typeof resolveIngestBlobStore>[1],
      );
      if (!resolvedStore) return;
      db = openDb(kb.cfg.dbPath);
      const summary = await drainQueueFn(db, resolvedStore.store);
      db.close();
      db = null;
      if (summary && summary.uploaded > 0) {
        opts.onLocalSync?.();
      }
    } catch (e) {
      log("kb vault queue drain failed (non-fatal)", { err: String((e as Error)?.message ?? e).slice(0, 200) });
    } finally {
      if (db) {
        try { db.close(); } catch { /* ignore */ }
      }
      if (resolvedStore?.owned) {
        try { resolvedStore.store.close?.(); } catch { /* ignore */ }
      }
      draining = false;
    }
  };

  const ensureConfig = (): LoadedKbConfig | null => {
    if (closed) return null;
    if (loaded) return loaded;
    if (!configPath || failed) return null;
    try {
      const cfg = loadKbConfig(configPath);
      if (!cfg) {
        failed = true;
        return null;
      }
      loaded = cfg;
      const watchAllowed = opts.watch !== false && env.UT_KB_WATCH !== "0" && env.SBOT_KB_WATCH !== "0";
      const shouldWatch =
        watchAllowed &&
        Array.isArray(loaded.cfg.watchDirs) &&
        loaded.cfg.watchDirs.length > 0;
      if (shouldWatch) {
        try {
          const tplPath = join(loaded.kbRoot, "ui", "inspector.html");
          const snapOut = loaded.cfg.snapshotHtmlPath
            ? expandTilde(loaded.cfg.snapshotHtmlPath, loaded.configDir)
            : undefined;
          // Pass dbPath string so watcher opens a writable handle only during active ingest runs (0 open FDs while idle).
          watcher = startLocalWatchers(
            loaded.cfg.dbPath,
            loaded.cfg,
            loaded.kbRoot,
            existsSync(tplPath) ? tplPath : undefined,
            snapOut,
            opts.onLocalSync ? () => opts.onLocalSync?.() : undefined,
          );
          log("kb watcher started", { watched: watcher.watchedCount });
        } catch (e) {
          log("kb watcher failed (non-fatal)", { err: String((e as Error)?.message ?? e).slice(0, 200) });
        }
      }
      if (watchAllowed && loaded.cfg.vault && !drainTimer) {
        const kbRef = loaded;
        drainTimer = setInterval(() => { void runVaultDrainOnce(kbRef); }, VAULT_DRAIN_INTERVAL_MS);
        drainTimer.unref?.();
      }
      return loaded;
    } catch (e) {
      failed = true;
      log("kb config load failed (non-fatal)", { err: String((e as Error)?.message ?? e).slice(0, 200) });
      return null;
    }
  };

  const openSyncBlobStore = (
    kb: LoadedKbConfig,
    getSecret: (k: string) => string | undefined,
  ): { store: BlobStore; owned: boolean; vaultCfg: VaultConfig } => {
    const resolved = resolveStoreFn(
      kb.cfg,
      { getSecret } as Parameters<typeof resolveIngestBlobStore>[1],
    );
    if (resolved) {
      return { store: resolved.store, owned: resolved.owned, vaultCfg: defaultVaultCfg(kb) };
    }
    const vaultCfg = defaultVaultCfg(kb);
    return { store: createBlobStore(vaultCfg, { getSecret }), owned: true, vaultCfg };
  };

  return {
    get enabled() {
      return Boolean(configPath) && !failed && !closed;
    },

    config(): LoadedKbConfig | undefined {
      return ensureConfig() ?? undefined;
    },

    status(): KbCapability | undefined {
      const kb = ensureConfig();
      if (!kb) return undefined;
      if (!existsSync(kb.cfg.dbPath)) {
        return {
          ready: false,
          version: KB_VERSION,
          artifacts: 0,
          entities: 0,
          claims: 0,
          events: 0,
          views: 0,
          lastIngestAt: "",
          tools: [...KB_TOOLS],
        };
      }
      try {
        return withReadOnlyDb(kb.cfg.dbPath, (db) => getKbStatus(db));
      } catch (e) {
        if (e instanceof KbReadOnlyRecoveryError) {
          log("kb WAL requires recovery; read-only handle will not switch to read-write", { err: e.message });
          return undefined;
        }
        log("kb status failed", { err: String((e as Error)?.message ?? e).slice(0, 200) });
        return undefined;
      }
    },

    query(body: unknown): { status: number; body: unknown } {
      const parsed = KbQueryReq.safeParse(body);
      if (!parsed.success) {
        return {
          status: 400,
          body: { error: `bad kb query: ${parsed.error.issues.slice(0, 3).map((i) => `${i.path.join(".") || "body"} ${i.message}`).join("; ")}` },
        };
      }
      const kb = ensureConfig();
      if (!kb || !existsSync(kb.cfg.dbPath)) {
        return { status: 503, body: { error: "本机知识库未配置或未就绪" } };
      }
      const req = parsed.data;
      // Defense in depth: args.scope may only narrow below req.scope, never widen above hub's ceiling
      const safeArgs: Record<string, unknown> = { ...(req.args ?? {}) };
      const rawArgScope = typeof safeArgs.scope === "string" && safeArgs.scope in SCOPE_RANK
        ? (safeArgs.scope as KbScope)
        : undefined;
      const effectiveScope: KbScope =
        rawArgScope && SCOPE_RANK[rawArgScope] < SCOPE_RANK[req.scope] ? rawArgScope : req.scope;
      delete safeArgs.scope;

      const logPath = kb.cfg.mcpLogPath ? expandTilde(kb.cfg.mcpLogPath, kb.configDir) : undefined;
      try {
        const res: KbQueryRes = withReadOnlyDb(kb.cfg.dbPath, (db) =>
          dispatchKbTool(db, req.tool, safeArgs, {
            scope: effectiveScope,
            client: req.client ?? "untread-hub",
            domainLabels: kb.cfg.routingRules?.domainLabels,
            readOnly: true,
            ...(logPath ? { logPath } : {}),
          }),
        );
        return { status: 200, body: res };
      } catch (e) {
        if (e instanceof KbReadOnlyRecoveryError) {
          log("kb query blocked by WAL recovery state", { tool: req.tool, err: e.message });
          return { status: 503, body: { error: e.message } };
        }
        const msg = String((e as Error)?.message ?? e).slice(0, 200);
        log("kb query failed", { tool: req.tool, err: msg });
        return { status: 500, body: { error: `kb query failed: ${msg}` } };
      }
    },

    async applyMeta(body: unknown): Promise<{ status: number; body: unknown }> {
      const parsed = KbApplyMetaReq.safeParse(body);
      if (!parsed.success) {
        return {
          status: 400,
          body: {
            error: `bad kb apply-meta: ${parsed.error.issues.slice(0, 3).map((i) => `${i.path.join(".") || "body"} ${i.message}`).join("; ")}`,
            code: "invalid_request",
          },
        };
      }
      const kb = ensureConfig();
      if (!kb || !existsSync(kb.cfg.dbPath)) {
        return { status: 503, body: { error: "本机知识库未配置或未就绪", code: "local_node_offline" } };
      }
      try {
        const res: KbApplyMetaRes = await runWriteWithTimeout(applyMetaTimeoutMs, async () => {
          let db: DatabaseSync | null = null;
          try {
            db = openDb(kb.cfg.dbPath);
            return await withDbWriteLock(db, () => applyMetaFn(db!, parsed.data, kb.cfg));
          } finally {
            if (db) {
              try { db.close(); } catch { /* ignore */ }
            }
          }
        });
        return { status: 200, body: res };
      } catch (e) {
        if (e instanceof DocMetaError) {
          return { status: e.status, body: { error: e.message, code: e.code } };
        }
        if (isBusySqliteError(e)) {
          return { status: 503, body: { error: (e as Error).message, code: "kb_busy" } };
        }
        const msg = String((e as Error)?.message ?? e).slice(0, 200);
        log("kb apply-meta failed", { artifact_id: parsed.data.artifact_id, err: msg });
        return { status: 500, body: { error: `kb apply-meta failed: ${msg}`, code: "internal_error" } };
      }
    },

    async applyL3(body: unknown): Promise<{ status: number; body: unknown }> {
      const parsed = KbApplyL3Req.safeParse(body);
      if (!parsed.success) {
        return {
          status: 400,
          body: {
            error: `bad kb apply-l3: ${parsed.error.issues.slice(0, 3).map((i) => `${i.path.join(".") || "body"} ${i.message}`).join("; ")}`,
            code: "invalid_request",
          },
        };
      }
      const kb = ensureConfig();
      if (!kb || !existsSync(kb.cfg.dbPath)) {
        return { status: 503, body: { error: "本机知识库未配置或未就绪", code: "local_node_offline" } };
      }
      try {
        const res: KbApplyL3Res = await runWriteWithTimeout(applyL3TimeoutMs, async () => {
          let db: DatabaseSync | null = null;
          try {
            db = openDb(kb.cfg.dbPath);
            return await withDbWriteLock(db, () => applyL3Fn(db!, parsed.data.items, kb.cfg));
          } finally {
            if (db) {
              try { db.close(); } catch { /* ignore */ }
            }
          }
        });
        return { status: 200, body: res };
      } catch (e) {
        if (isBusySqliteError(e)) {
          return { status: 503, body: { error: (e as Error).message, code: "kb_busy" } };
        }
        const msg = String((e as Error)?.message ?? e).slice(0, 200);
        log("kb apply-l3 failed", { count: parsed.data.items.length, err: msg });
        return { status: 500, body: { error: `kb apply-l3 failed: ${msg}`, code: "internal_error" } };
      }
    },

    async commitBlob(body: unknown): Promise<{ status: number; body: unknown }> {
      const parsed = KbCommitBlobReq.safeParse(body);
      if (!parsed.success) {
        return {
          status: 400,
          body: {
            error: `bad kb commit-blob: ${parsed.error.issues.slice(0, 3).map((i) => `${i.path.join(".") || "body"} ${i.message}`).join("; ")}`,
            code: "invalid_request",
          },
        };
      }
      const kb = ensureConfig();
      if (!kb) {
        return { status: 503, body: { error: "本机知识库未配置或未就绪", code: "local_node_offline" } };
      }

      const stagingDir = resolveKbIncomingDir(opts, env);
      const secrets = loadNodeSecrets(env);
      const getSecret = (k: string) => secrets.get(k);
      let opened: { store: BlobStore; owned: boolean; vaultCfg: VaultConfig } | null = null;
      try {
        opened = openSyncBlobStore(kb, getSecret);
        const res: KbCommitBlobRes = await commitStagedBlob({
          stagingDir,
          ...parsed.data,
          blobStore: opened.store,
          vaultCfg: opened.vaultCfg,
          getSecret,
          spoolDir: opened.vaultCfg.spoolDir,
        });
        return { status: 200, body: res };
      } catch (e) {
        if (e instanceof CommitBlobError) {
          return { status: e.status, body: { error: e.message, code: e.code } };
        }
        if (e instanceof VaultKeyMissingError) {
          return { status: 503, body: { error: e.message, code: "vault_unavailable" } };
        }
        if (e instanceof VaultTooLargeError) {
          return { status: 413, body: { error: e.message, code: "payload_too_large" } };
        }
        if (e instanceof VaultInvalidKeyError) {
          return { status: 400, body: { error: e.message, code: "invalid_request" } };
        }
        const msg = String((e as Error)?.message ?? e).slice(0, 200);
        log("kb commit-blob failed", { vault_key: parsed.data.vault_key, err: msg });
        return { status: 503, body: { error: `kb commit-blob failed: ${msg}`, code: "vault_unavailable" } };
      } finally {
        if (opened?.owned) {
          try { opened.store.close?.(); } catch { /* ignore */ }
        }
      }
    },

    async applyDelta(body: unknown): Promise<{ status: number; body: unknown }> {
      const parsed = KbApplyDeltaWireReq.safeParse(body);
      if (!parsed.success) {
        return {
          status: 400,
          body: {
            error: `bad kb apply-delta: ${parsed.error.issues.slice(0, 3).map((i) => `${i.path.join(".") || "body"} ${i.message}`).join("; ")}`,
            code: "invalid_request",
          },
        };
      }
      const kb = ensureConfig();
      if (!kb || !existsSync(kb.cfg.dbPath)) {
        return { status: 503, body: { error: "本机知识库未配置或未就绪", code: "local_node_offline" } };
      }

      // Step 1: Fast read-only idempotency check before any Vault I/O or write lock
      try {
        const dup = withReadOnlyDb(kb.cfg.dbPath, (db) => isDeltaBatchApplied(db, parsed.data.batch_id));
        if (dup) {
          const dupRes: KbPushDeltaRes = {
            ok: true,
            duplicate: true,
            applied: 0,
            deleted: 0,
            skipped_conflicts: [],
          };
          return { status: 200, body: dupRes };
        }
      } catch (e) {
        if (e instanceof KbReadOnlyRecoveryError) {
          return { status: 503, body: { error: e.message, code: "kb_busy" } };
        }
        if (isBusySqliteError(e)) {
          return { status: 503, body: { error: (e as Error).message, code: "kb_busy" } };
        }
        throw e;
      }

      // Step 2: All-or-Nothing Blob Verification strictly BEFORE BEGIN IMMEDIATE (zero SQLite lock held)
      const secrets = loadNodeSecrets(env);
      const getSecret = (k: string) => secrets.get(k);
      let opened: { store: BlobStore; owned: boolean; vaultCfg: VaultConfig } | null = null;
      let verifyRes;
      try {
        const needsBlobStore = parsed.data.upserts.some((u) => u.blob_key !== "");
        if (needsBlobStore) {
          opened = openSyncBlobStore(kb, getSecret);
        }
        verifyRes = await verifyDeltaBlobsBeforeTx(parsed.data.upserts, opened?.store ?? null);
      } catch (e) {
        if (e instanceof ApplyDeltaError) {
          return { status: e.status, body: { error: e.message, code: e.code } };
        }
        if (e instanceof VaultKeyMissingError) {
          return { status: 503, body: { error: e.message, code: "vault_unavailable" } };
        }
        const msg = String((e as Error)?.message ?? e).slice(0, 200);
        log("kb apply-delta blob verification failed", { batch_id: parsed.data.batch_id, err: msg });
        return { status: 503, body: { error: `Vault 校验失败：${msg}`, code: "vault_unavailable" } };
      } finally {
        if (opened?.owned) {
          try { opened.store.close?.(); } catch { /* ignore */ }
        }
      }

      if (!verifyRes.ok) {
        return {
          status: 409,
          body: {
            ok: false,
            error: "存在缺失或校验未通过的 Vault 原件，已中止批次且未记录 batch_id",
            code: "missing_blobs",
            missing_blobs: verifyRes.missing_blobs,
          },
        };
      }

      // Step 3: Atomic write inside bounded write-lock queue + withDbWriteLock + BEGIN IMMEDIATE
      let txResult;
      try {
        txResult = await runWriteWithTimeout(applyDeltaTimeoutMs, async () => {
          let db: DatabaseSync | null = null;
          try {
            db = openDb(kb.cfg.dbPath);
            return await withDbWriteLock(db, () => applyDeltaInTx(db!, parsed.data, verifyRes.verified, kb.cfg));
          } finally {
            if (db) {
              try { db.close(); } catch { /* ignore */ }
            }
          }
        });
      } catch (e) {
        if (e instanceof ApplyDeltaError) {
          return { status: e.status, body: { error: e.message, code: e.code } };
        }
        if (isBusySqliteError(e)) {
          return { status: 503, body: { error: (e as Error).message, code: "kb_busy" } };
        }
        const msg = String((e as Error)?.message ?? e).slice(0, 200);
        log("kb apply-delta failed", { batch_id: parsed.data.batch_id, err: msg });
        return { status: 500, body: { error: `kb apply-delta failed: ${msg}`, code: "internal_error" } };
      }

      // Step 4: Notify Hub with <= 200 changed doc summaries (best-effort after commit)
      if (!txResult.duplicate && txResult.updated_docs.length > 0 && opts.notifyHub) {
        const now = Date.now();
        const docs = txResult.updated_docs.slice(0, MAX_NOTIFY_DOCS).map((doc) => ({
          id: doc.id,
          entity_id: doc.entity_id,
          domain: doc.domain,
          title: doc.title,
          doc_class: doc.doc_class,
          lifecycle_status: doc.lifecycle_status,
          doc_family_id: doc.doc_family_id,
          inbox_state: doc.inbox_state,
          vault_status: doc.vault_status,
          version_label: doc.version_label,
          version_count: Math.max(1, doc.version_count),
          mtime: doc.mtime,
          ts: now,
        }));
        try {
          await opts.notifyHub({ docs });
        } catch (e) {
          log("kb notify after apply-delta failed (non-fatal)", {
            batch_id: parsed.data.batch_id,
            err: String((e as Error)?.message ?? e).slice(0, 200),
          });
        }
      }

      const wireRes: KbPushDeltaRes = {
        ok: true,
        duplicate: txResult.duplicate,
        applied: txResult.applied,
        deleted: txResult.deleted,
        skipped_conflicts: txResult.skipped_conflicts,
      };
      return { status: 200, body: wireRes };
    },

    async renderPreview(body: unknown): Promise<{ status: number; body: unknown }> {
      const parsed = KbRenderPreviewReq.safeParse(body);
      if (!parsed.success) {
        return {
          status: 400,
          body: {
            error: `bad kb render-preview: ${parsed.error.issues.slice(0, 3).map((i) => `${i.path.join(".") || "body"} ${i.message}`).join("; ")}`,
            code: "invalid_request",
          },
        };
      }
      const kb = ensureConfig();
      if (!kb || !existsSync(kb.cfg.dbPath)) {
        return { status: 503, body: { error: "本机知识库未配置或未就绪", code: "local_node_offline" } };
      }

      const req = parsed.data;
      let resolved;
      try {
        resolved = withReadOnlyDb(kb.cfg.dbPath, (db) =>
          resolveArtifactBlob(db, req.artifact_id, {
            sha: req.sha,
            scope: req.scope,
            isOwnerClient: req.scope === "owner",
          }),
        );
      } catch (e) {
        if (e instanceof KbReadOnlyRecoveryError) {
          return { status: 503, body: { error: e.message, code: "kb_busy" } };
        }
        if (isBusySqliteError(e)) {
          return { status: 503, body: { error: (e as Error).message, code: "kb_busy" } };
        }
        const msg = String((e as Error)?.message ?? e).slice(0, 200);
        log("kb render-preview lookup failed", { artifact_id: req.artifact_id, err: msg });
        return { status: 500, body: { error: `kb render-preview lookup failed: ${msg}`, code: "internal_error" } };
      }

      if (!resolved) {
        return { status: 404, body: { error: "文档或指定版本不存在", code: "not_found" } };
      }
      const isPrivate = resolved.sensitivity === "private_self" || resolved.blob_key.startsWith("personal/");
      if (isPrivate && req.scope !== "owner") {
        return { status: 403, body: { error: "无权预览私密原件", code: "forbidden_scope" } };
      }
      if (
        resolved.vault_status !== "stored" ||
        !resolved.blob_key ||
        !/^[0-9a-f]{64}$/i.test(resolved.blob_sha256)
      ) {
        return { status: 409, body: { error: "原件尚未归档到 Vault", code: "vault_not_ready" } };
      }

      const secrets = loadNodeSecrets(env);
      const getSecret = (k: string) => secrets.get(k);
      let opened: { store: BlobStore; owned: boolean; vaultCfg: VaultConfig } | null = null;
      try {
        opened = openSyncBlobStore(kb, getSecret);
        const rendered = await renderPreviewFn({
          blobStore: opened.store,
          vaultCfg: opened.vaultCfg,
          factoryOpts: { getSecret },
          sourceBlobKey: resolved.blob_key,
          sourceSha256: resolved.blob_sha256.trim().toLowerCase(),
          sourceBlobEncoding: resolved.blob_encoding,
          sourceOriginalBytes: resolved.original_bytes > 0 ? resolved.original_bytes : undefined,
          uri: resolved.uri,
          filename: resolved.title,
          kind: resolved.kind,
          mime: resolved.blob_mime,
          isPrivate,
          ...(opts.writeOps?.runSoffice ? { runSoffice: opts.writeOps.runSoffice } : {}),
          ...((opts.writeOps?.sofficeBin ?? env.UT_SOFFICE_BIN)
            ? { sofficeBin: opts.writeOps?.sofficeBin ?? env.UT_SOFFICE_BIN }
            : {}),
        });
        const wireRes: KbRenderPreviewRes = {
          ok: true,
          preview_key: rendered.previewKey,
          stored_bytes: rendered.storedBytes,
          blob_encoding: rendered.blobEncoding,
          cached: rendered.cached,
        };
        return { status: 200, body: wireRes };
      } catch (e) {
        if (e instanceof PreviewError) {
          return { status: e.status, body: { error: e.message, code: e.code } };
        }
        if (e instanceof VaultKeyMissingError) {
          return { status: 503, body: { error: e.message, code: "vault_unavailable" } };
        }
        if (e instanceof VaultTooLargeError) {
          return { status: 413, body: { error: e.message, code: "preview_source_too_large" } };
        }
        if (e instanceof VaultInvalidKeyError) {
          return { status: 400, body: { error: e.message, code: "invalid_request" } };
        }
        const errCode = (e as NodeJS.ErrnoException | undefined)?.code;
        if (errCode === "ENOENT") {
          return { status: 409, body: { error: "Vault 中暂未找到该原件", code: "vault_not_ready" } };
        }
        const msg = String((e as Error)?.message ?? e).slice(0, 200);
        log("kb render-preview failed", { artifact_id: req.artifact_id, err: msg });
        return { status: 503, body: { error: `kb render-preview failed: ${msg}`, code: "vault_unavailable" } };
      } finally {
        if (opened?.owned) {
          try { opened.store.close?.(); } catch { /* ignore */ }
        }
      }
    },

    async drainVaultOnce(): Promise<void> {
      const kb = ensureConfig();
      if (!kb) return;
      await runVaultDrainOnce(kb);
    },

    close(): void {
      closed = true;
      if (drainTimer) {
        clearInterval(drainTimer);
        drainTimer = null;
      }
      try { watcher?.close(); } catch { /* ignore */ }
      watcher = null;
      loaded = null;
    },
  };
}
