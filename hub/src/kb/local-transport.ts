// In-process local read-only KB transport with remote node federation fallback (AR-02, Issue #135).
// - Keeps ut.db and kb.sqlite physically separate; never opens kb.sqlite writable or writes mcp_calls/jsonl.
// - Opens kb.sqlite via short-lived SQLITE_OPEN_READONLY + PRAGMA query_only = ON handles so external
//   reindexing / VACUUM / atomic replacement never encounters WAL pinning or stale inodes.
// - Falls back seamlessly to remote `/node/v1/kb/query` when local KB is absent, disabled, or unready.
import { closeSync, existsSync, openSync, readSync, realpathSync, statSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join, resolve, sep } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { expandHome, loadKbConfig } from "../../../kb/src/config.ts";
import { dispatchKbTool, getKbStatus, resolveEffectiveScope } from "../../../kb/src/dispatch.ts";
import type { LoadedKbConfig } from "../../../kb/src/types.ts";
import { KbQueryReq, type KbCapability, type KbQueryRes, type KbScope } from "../../../protocol/node/kb.ts";
import { NodeOffline } from "../tasks/nodes.ts";
import type { KbNodeTransport } from "../tools/registry.ts";

export const LOCAL_KB_DEVICE_ID = "local";

/** Live RPC bridge to the connected local `ut-node` socket (returns 503 local_node_offline when disconnected). */
export type LocalNodeCaller = (
  path: string,
  body: unknown,
  timeoutMs?: number,
) => Promise<{ status: number; body?: unknown }>;

const STATUS_CACHE_MS = 2_000;
const DISABLED_FLAGS = new Set(["0", "false", "off", "remote"]);
const EMPTY_CFG_FLAGS = new Set(["", "off", "none"]);

export interface LocalKbTransportOpts {
  homeRoot?: string;
  configPath?: string;
  fallback?: KbNodeTransport;
  env?: NodeJS.ProcessEnv;
  mode?: "auto" | "remote" | "off";
  allowHostConfig?: boolean;
}

export interface LocalKbTransport extends KbNodeTransport {
  /** Returns local KB capability (including ready=false when empty sqlite exists) or undefined if absent/disabled. */
  localStatus(): KbCapability | undefined;
  /** Returns loaded local kb.json config without opening SQLite, or undefined if absent/disabled. */
  loadedConfig(): LoadedKbConfig | undefined;
  /** Executes a short-lived read-only SQLite callback against local kb.sqlite; returns undefined if unconfigured/absent. */
  withLocalDb<T>(fn: (db: DatabaseSync, loaded: LoadedKbConfig) => T): T | undefined;
  close(): void;
}

export class LocalKbUnavailable extends Error {
  constructor(msg: string) {
    super(msg);
    this.name = "LocalKbUnavailable";
  }
}

const SQLITE_READONLY_RECOVERY = 264;

export class LocalKbRecoveryNeeded extends Error {
  readonly errcode = SQLITE_READONLY_RECOVERY;
  constructor(dbPath: string) {
    super(
      `本机知识库 SQLite WAL 需要恢复 (SQLITE_READONLY_RECOVERY / 264): ${dbPath}；只读连接不会静默切写，请运行 ut kb recover`,
    );
    this.name = "LocalKbRecoveryNeeded";
  }
}

function hasUnrecoveredWalWithoutShm(dbPath: string): boolean {
  if (!dbPath || dbPath === ":memory:") return false;
  const walPath = `${dbPath}-wal`;
  const shmPath = `${dbPath}-shm`;
  if (!existsSync(walPath) || existsSync(shmPath)) return false;
  try {
    return statSync(walPath).size > 0;
  } catch {
    return false;
  }
}

function isRoRecoveryError(err: unknown, dbPath: string): boolean {
  if (err instanceof LocalKbRecoveryNeeded) return true;
  if (!err || typeof err !== "object") return false;
  const e = err as { errcode?: unknown; errstr?: unknown; message?: unknown };
  const code = Number(e.errcode);
  if (code === SQLITE_READONLY_RECOVERY) return true;
  const text = `${String(e.errstr ?? "")} ${String(e.message ?? "")}`;
  if (/readonly.*recovery|SQLITE_READONLY_RECOVERY|unable to open.*shm/i.test(text)) return true;
  if ((code === 8 || code === 14) && existsSync(`${dbPath}-wal`)) return true;
  return false;
}

function canonPath(p: string): string {
  const abs = resolve(p);
  try { return realpathSync(abs); } catch { return abs; }
}

function isInsideDir(child: string, parent: string): boolean {
  const c = canonPath(child);
  const p = canonPath(parent);
  return c === p || c.startsWith(p.endsWith(sep) ? p : `${p}${sep}`);
}

function isInsideTmpdir(p: string): boolean {
  const rawTmp = tmpdir();
  return isInsideDir(p, rawTmp) || isInsideDir(p, resolve(rawTmp));
}

function isLocalDisabled(opts: LocalKbTransportOpts, env: NodeJS.ProcessEnv): boolean {
  if (opts.mode === "remote" || opts.mode === "off") return true;
  if (env.UT_KB_DISABLE === "1" || env.SBOT_KB_DISABLE === "1") return true;
  const localFlag = (env.UT_KB_LOCAL ?? env.SBOT_KB_LOCAL ?? "").trim().toLowerCase();
  if (localFlag && DISABLED_FLAGS.has(localFlag)) return true;
  if ((env.UT_KB_MODE ?? "").trim().toLowerCase() === "remote") return true;
  if ("UNTREAD_KB_CONFIG" in env && EMPTY_CFG_FLAGS.has((env.UNTREAD_KB_CONFIG ?? "").trim().toLowerCase())) {
    return true;
  }
  return false;
}

/**
 * Locate host/home `kb.json` while isolating temporary-directory tests from developer `~/.config`.
 */
export function resolveHubLocalKbConfig(opts: LocalKbTransportOpts = {}): string | null {
  const env = opts.env ?? process.env;
  if (isLocalDisabled(opts, env)) return null;

  if (opts.configPath !== undefined) {
    const trimmed = opts.configPath.trim();
    if (!trimmed || EMPTY_CFG_FLAGS.has(trimmed.toLowerCase())) return null;
    const p = resolve(expandHome(trimmed));
    return existsSync(p) ? p : null;
  }

  const envCfg = env.UNTREAD_KB_CONFIG?.trim();
  if (envCfg) {
    const p = resolve(expandHome(envCfg));
    return existsSync(p) ? p : null;
  }

  const homeRoot = (opts.homeRoot ?? env.UT_HOME ?? env.SBOT_HOME)?.trim();
  if (homeRoot) {
    const p = join(resolve(expandHome(homeRoot)), "kb.json");
    if (existsSync(p)) return p;
  }

  const forceLocal = (env.UT_KB_LOCAL ?? "").trim() === "1";
  const allowHost =
    opts.allowHostConfig !== false &&
    (forceLocal || !opts.homeRoot || !isInsideTmpdir(opts.homeRoot));
  if (allowHost) {
    const userHome = env.HOME?.trim() ? resolve(env.HOME.trim()) : homedir();
    const utUserCfg = join(userHome, ".config", "ut", "kb.json");
    if (existsSync(utUserCfg)) return utUserCfg;
    const sbotUserCfg = join(userHome, ".config", "sbot", "kb.json");
    if (existsSync(sbotUserCfg)) return sbotUserCfg;
  }

  const sbotHome = env.SBOT_HOME?.trim();
  if (sbotHome) {
    const p = join(resolve(expandHome(sbotHome)), "kb.json");
    if (existsSync(p)) return p;
  }
  return null;
}

function fileStamp(p: string): string | null {
  try {
    const st = statSync(p, { bigint: true });
    return `${st.ino}:${st.size}:${st.mtimeNs}:${st.ctimeNs}`;
  } catch {
    return null;
  }
}

function shmHeaderStamp(p: string): string {
  let fd: number | undefined;
  try {
    fd = openSync(p, "r");
    const buf = Buffer.alloc(48);
    const n = readSync(fd, buf, 0, 48, 0);
    return buf.subarray(0, n).toString("hex");
  } catch {
    return "missing";
  } finally {
    if (fd !== undefined) {
      try { closeSync(fd); } catch { /* ignore */ }
    }
  }
}

/**
 * Fingerprint main DB, -wal file (mtime/size/inode), and -shm WalIndexHdr so WAL commits
 * invalidate localStatus immediately without waiting for the 2s TTL or a checkpoint.
 */
function dbStateStamp(dbPath: string): string | null {
  const main = fileStamp(dbPath);
  if (main === null) return null;
  const wal = fileStamp(`${dbPath}-wal`) ?? "missing";
  const shm = shmHeaderStamp(`${dbPath}-shm`);
  return `${main}|${wal}|${shm}`;
}

export function withReadOnlyKbDb<T>(dbPath: string, fn: (db: DatabaseSync) => T): T {
  if (!dbPath || dbPath === ":memory:" || !existsSync(dbPath)) {
    throw new LocalKbUnavailable("kb.sqlite does not exist");
  }
  if (hasUnrecoveredWalWithoutShm(dbPath)) {
    throw new LocalKbRecoveryNeeded(dbPath);
  }
  let db: DatabaseSync | null = null;
  try {
    db = new DatabaseSync(dbPath, { readOnly: true });
    db.exec("PRAGMA busy_timeout = 2500; PRAGMA query_only = ON;");
    return fn(db);
  } catch (err) {
    if (isRoRecoveryError(err, dbPath)) {
      throw new LocalKbRecoveryNeeded(dbPath);
    }
    throw err;
  } finally {
    if (db) {
      try { db.close(); } catch { /* ignore */ }
    }
  }
}

export function createLocalKbTransport(opts: LocalKbTransportOpts = {}): LocalKbTransport {
  const env = opts.env ?? process.env;
  let closed = false;
  let statusCache: {
    configPath: string;
    dbPath: string;
    stamp: string;
    at: number;
    status: KbCapability;
  } | null = null;

  const localStatus = (): KbCapability | undefined => {
    if (closed || isLocalDisabled(opts, env)) return undefined;
    const cfgPath = resolveHubLocalKbConfig(opts);
    if (!cfgPath) {
      statusCache = null;
      return undefined;
    }
    let dbPath: string;
    try {
      const loaded = loadKbConfig(cfgPath);
      if (!loaded) return undefined;
      dbPath = loaded.cfg.dbPath;
    } catch {
      statusCache = null;
      return undefined;
    }
    if (!dbPath || dbPath === ":memory:" || !existsSync(dbPath)) {
      statusCache = null;
      return undefined;
    }
    const stamp = dbStateStamp(dbPath);
    if (stamp === null) {
      statusCache = null;
      return undefined;
    }
    const now = Date.now();
    if (
      statusCache &&
      statusCache.configPath === cfgPath &&
      statusCache.dbPath === dbPath &&
      statusCache.stamp === stamp &&
      now - statusCache.at < STATUS_CACHE_MS
    ) {
      return statusCache.status;
    }
    try {
      const st = withReadOnlyKbDb(dbPath, (db) => getKbStatus(db));
      // Re-sample stamp after read in case a concurrent WAL commit landed mid-query.
      const postStamp = dbStateStamp(dbPath) ?? stamp;
      statusCache = { configPath: cfgPath, dbPath, stamp: postStamp, at: now, status: st };
      return st;
    } catch {
      statusCache = null;
      return undefined;
    }
  };

  const loadedConfig = (): LoadedKbConfig | undefined => {
    if (closed || isLocalDisabled(opts, env)) return undefined;
    const cfgPath = resolveHubLocalKbConfig(opts);
    if (!cfgPath) return undefined;
    try {
      return loadKbConfig(cfgPath) ?? undefined;
    } catch {
      return undefined;
    }
  };

  const withLocalDb = <T>(fn: (db: DatabaseSync, loaded: LoadedKbConfig) => T): T | undefined => {
    const loaded = loadedConfig();
    if (!loaded || !loaded.cfg.dbPath || loaded.cfg.dbPath === ":memory:" || !existsSync(loaded.cfg.dbPath)) {
      return undefined;
    }
    return withReadOnlyKbDb(loaded.cfg.dbPath, (db) => fn(db, loaded));
  };

  return {
    localStatus,
    loadedConfig,
    withLocalDb,

    kbNode(): { deviceId: string; kb: KbCapability } | undefined {
      const st = localStatus();
      if (st?.ready) return { deviceId: LOCAL_KB_DEVICE_ID, kb: st };
      return opts.fallback?.kbNode();
    },

    async request(
      device: string,
      method: "POST",
      path: string,
      body: unknown,
      timeoutMs?: number,
    ): Promise<{ status: number; body?: unknown }> {
      if (
        method === "POST" &&
        path === "/node/v1/kb/query" &&
        device === LOCAL_KB_DEVICE_ID &&
        !closed &&
        !isLocalDisabled(opts, env)
      ) {
        const parsed = KbQueryReq.safeParse(body);
        if (!parsed.success) {
          return {
            status: 400,
            body: {
              error: `bad kb query: ${parsed.error.issues.slice(0, 3).map((i) => `${i.path.join(".") || "body"} ${i.message}`).join("; ")}`,
            },
          };
        }
        const req = parsed.data;
        // Defense in depth: args.scope may only narrow below req.scope, and invalid explicit scope fails closed to work_only.
        const safeArgs: Record<string, unknown> = { ...(req.args ?? {}) };
        const rawArgScope =
          safeArgs.scope === undefined ? undefined : typeof safeArgs.scope === "string" ? safeArgs.scope : "__invalid__";
        const effectiveScope: KbScope = resolveEffectiveScope(req.scope, rawArgScope);
        delete safeArgs.scope;

        const fallbackOrUnavailable = async (unavailableMsg?: string): Promise<{ status: number; body?: unknown }> => {
          statusCache = null;
          const fb = opts.fallback?.kbNode();
          if (fb && opts.fallback) {
            return opts.fallback.request(fb.deviceId, method, path, body, timeoutMs);
          }
          return { status: 503, body: { error: unavailableMsg ?? "本机知识库未配置或未就绪" } };
        };

        const cfgPath = resolveHubLocalKbConfig(opts);
        if (!cfgPath) return fallbackOrUnavailable();

        try {
          const loaded = loadKbConfig(cfgPath);
          if (!loaded) return fallbackOrUnavailable();
          const res: KbQueryRes = withReadOnlyKbDb(loaded.cfg.dbPath, (db) =>
            dispatchKbTool(db, req.tool, safeArgs, {
              scope: effectiveScope,
              client: req.client ?? "untread-hub",
              domainLabels: loaded.cfg.routingRules?.domainLabels,
              readOnly: true,
            }),
          );
          if (!res.ok && res.error && /no such table|unable to open database/i.test(res.error)) {
            return fallbackOrUnavailable();
          }
          return { status: 200, body: res };
        } catch (err) {
          if (err instanceof LocalKbRecoveryNeeded) return fallbackOrUnavailable(err.message);
          if (err instanceof LocalKbUnavailable) return fallbackOrUnavailable();
          return fallbackOrUnavailable();
        }
      }

      if (opts.fallback) {
        return opts.fallback.request(device, method, path, body, timeoutMs);
      }
      throw new NodeOffline("知识库节点未连接");
    },

    close(): void {
      closed = true;
      statusCache = null;
    },
  };
}
