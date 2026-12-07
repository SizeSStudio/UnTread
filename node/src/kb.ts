// Node-local Knowledge Base bridge (protocol/node/kb.ts <-> kb/src/index.ts).
// Uses short-lived read-only SQLite handles per status()/query() call (closed immediately in finally) so the node
// daemon never pins WAL frames; local file watcher opens a writable handle only during active debounced ingests.
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { KbQueryReq, type KbCapability, type KbQueryRes, type KbScope } from "../../protocol/node/kb.ts";
import {
  dispatchKbTool,
  expandHome,
  getKbStatus,
  KB_TOOLS,
  KB_VERSION,
  KbReadOnlyRecoveryError,
  loadKbConfig,
  resolveKbConfigPath,
  startLocalWatchers,
  withReadOnlyDb,
  type LoadedKbConfig,
} from "../../kb/src/index.ts";

export interface NodeKb {
  readonly enabled: boolean;
  status(): KbCapability | undefined;
  query(body: unknown): { status: number; body: unknown };
  close(): void;
}

export interface NodeKbOpts {
  configPath?: string;
  env?: NodeJS.ProcessEnv;
  watch?: boolean;
  log?: (msg: string, fields?: Record<string, unknown>) => void;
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

export function createNodeKb(opts: NodeKbOpts = {}): NodeKb {
  const env = opts.env ?? process.env;
  const log = opts.log ?? (() => {});
  const configPath = resolveNodeKbConfig(opts.configPath, env);
  let loaded: LoadedKbConfig | null = null;
  let watcher: { close: () => void; watchedCount: number } | null = null;
  let failed = false;
  let closed = false;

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
      const shouldWatch =
        opts.watch !== false &&
        env.UT_KB_WATCH !== "0" &&
        env.SBOT_KB_WATCH !== "0" &&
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

    close(): void {
      closed = true;
      try { watcher?.close(); } catch { /* ignore */ }
      watcher = null;
      loaded = null;
    },
  };
}
