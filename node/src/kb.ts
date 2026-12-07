// Node-local Knowledge Base bridge (protocol/node/kb.ts <-> kb/src/index.ts).
// Uses short-lived read-only SQLite handles per status()/query() call (closed immediately in finally) so the node
// daemon never pins WAL frames; local file watcher opens a writable handle only during active debounced ingests.
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import type { DatabaseSync } from "node:sqlite";
import {
  KbApplyL3Req,
  KbApplyMetaReq,
  KbQueryReq,
  type KbApplyL3Res,
  type KbApplyMetaRes,
  type KbCapability,
  type KbQueryRes,
  type KbScope,
} from "../../protocol/node/kb.ts";
import {
  dispatchKbTool,
  expandHome,
  getKbStatus,
  IngestLeaseBusyError,
  KB_TOOLS,
  KB_VERSION,
  KbReadOnlyRecoveryError,
  loadKbConfig,
  openDb,
  resolveKbConfigPath,
  startLocalWatchers,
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
import { loadNodeSecrets } from "./config.ts";

export const APPLY_META_LOCK_TIMEOUT_MS = 10_000;
export const APPLY_L3_LOCK_TIMEOUT_MS = 30_000;
export const VAULT_DRAIN_INTERVAL_MS = 60_000;

export interface NodeKb {
  readonly enabled: boolean;
  status(): KbCapability | undefined;
  query(body: unknown): { status: number; body: unknown };
  applyMeta(body: unknown): Promise<{ status: number; body: unknown }>;
  applyL3(body: unknown): Promise<{ status: number; body: unknown }>;
  drainVaultOnce(): Promise<void>;
  close(): void;
}

export interface NodeKbWriteOps {
  applyDocMetaOverride?: (db: DatabaseSync, input: ApplyDocMetaInput, cfg?: KbConfig) => ApplyDocMetaResult | Promise<ApplyDocMetaResult>;
  applyL3Results?: (db: DatabaseSync, items: readonly ApplyL3Item[], cfg?: KbConfig) => ApplyL3Result | Promise<ApplyL3Result>;
  resolveIngestBlobStore?: typeof resolveIngestBlobStore;
  drainVaultUploadQueue?: typeof drainVaultUploadQueue;
}

export interface NodeKbOpts {
  configPath?: string;
  env?: NodeJS.ProcessEnv;
  watch?: boolean;
  log?: (msg: string, fields?: Record<string, unknown>) => void;
  applyMetaTimeoutMs?: number;
  applyL3TimeoutMs?: number;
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

export function createNodeKb(opts: NodeKbOpts = {}): NodeKb {
  const env = opts.env ?? process.env;
  const log = opts.log ?? (() => {});
  const configPath = resolveNodeKbConfig(opts.configPath, env);
  const applyMetaTimeoutMs = opts.applyMetaTimeoutMs ?? APPLY_META_LOCK_TIMEOUT_MS;
  const applyL3TimeoutMs = opts.applyL3TimeoutMs ?? APPLY_L3_LOCK_TIMEOUT_MS;
  const applyMetaFn = opts.writeOps?.applyDocMetaOverride ?? applyDocMetaOverride;
  const applyL3Fn = opts.writeOps?.applyL3Results ?? applyL3Results;
  const resolveStoreFn = opts.writeOps?.resolveIngestBlobStore ?? resolveIngestBlobStore;
  const drainQueueFn = opts.writeOps?.drainVaultUploadQueue ?? drainVaultUploadQueue;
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
      await drainQueueFn(db, resolvedStore.store);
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

  return {
    get enabled() {
      return Boolean(configPath) && !failed && !closed;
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
