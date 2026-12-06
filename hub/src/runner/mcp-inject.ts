// Single-source-of-truth external MCP registry compiler & audit helper (#145, AR-05, PD-01).
// - Reuses shared ownSecrets() / isOwnSecret() to block ALL Hub-owned secrets (channel, relay, FCM_*, model endpoint key_refs).
// - Enforces strict channel separation:
//     * Hub-local (`agy-acp`): may resolve non-own secrets from secrets.env in memory on `typed` turns and on `system`
//       turns ONLY for explicitly `allow_in_jobs: true && !write_capable` read-only MCPs (#162, AR-07).
//     * Node-wire (`/node/v1/sessions`): NEVER transmits Hub secrets.env plaintext across the network; forwards only
//       static non-secret `env` / `headers` and node-local `host_env_refs` key names resolved on the target node.
// - Enforces three-tier isolation (AR-07):
//     * `typed`: all enabled external MCPs
//     * `system`: ONLY enabled + `allow_in_jobs: true` + `!write_capable` read-only external MCPs
//     * `others` or `offline: true`: ALWAYS 0 external MCPs.
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import type { ExternalMcpServer } from "../../../protocol/node/v1.ts";
import { recordTrace } from "../audit/traces.ts";
import { mcpConf, type McpConf, type McpConflictPolicy, type McpEngine } from "../config/load.ts";
import { isOwnSecret, ownSecrets } from "../config/own-secrets.ts";
import { MCP_ID_RE, RESERVED_MCP_IDS } from "../config/schemas.ts";
import type { Db } from "../db/db.ts";
import { log } from "../log.ts";
import { secret } from "../secrets.ts";
import type { Col } from "../turn.ts";

export interface SkippedMissingSecret {
  id: string;
  missing: string[];
}

export interface SkippedForbiddenSecret {
  id: string;
  refused: string[];
}

export interface CompiledMcpBundle {
  engine: McpEngine;
  injectUntread: boolean;
  conflictPolicy: McpConflictPolicy;
  servers: ExternalMcpServer[];
  writeCapableIds: string[];
  skippedMissingSecrets: SkippedMissingSecret[];
  skippedForbiddenSecrets: SkippedForbiddenSecret[];
  /** Servers skipped on node dispatch because they require Hub secrets.env (never sent over /node/v1). */
  skippedHubSecrets: string[];
  skippedNativeConflict: string[];
  estimatedTools: number;
  softToolLimit: number;
  softLimitExceeded: boolean;
  nativeUntreadKbOverlap: boolean;
}

export interface CompileMcpOpts {
  engine: McpEngine;
  /**
   * "hub-local" = same-process Hub agy-acp runner (may resolve non-own Hub secrets in memory);
   * "node-wire" = /node/v1/sessions dispatch (NEVER resolves or sends Hub secrets.env plaintext; uses host_env_refs only).
   */
  channel?: "hub-local" | "node-wire";
  /** Main conversation column: `typed` gets all enabled MCPs; `system` gets only `allow_in_jobs && !write_capable`; `others` or omitted fails closed (0 external MCPs). */
  col?: Col;
  /** Offline (lens) task: always 0 external MCPs and forces built-in bridge on. */
  offline?: boolean;
  ownToolCount?: number;
  conf?: McpConf;
  secretLookup?: (name: string) => string | undefined;
  /** Optional host environment lookup for hub-local `host_env_refs` (defaults to process.env). */
  hostEnv?: Readonly<Record<string, string | undefined>>;
  /** Optional override for own-secrets set (defaults to ownSecrets()). */
  ownSecretNames?: ReadonlySet<string>;
  /** Optional native MCP server names detected on host (key names only, never values). */
  nativeNames?: ReadonlySet<string>;
  /**
   * #189 (PD-05): optional specialist MCP server ID allowlist (case-insensitive).
   * When provided (even as `[]`), ONLY enabled servers in this list are compiled — never widens.
   */
  allowServerIds?: readonly string[];
  /** #189 (PD-05): when true (readonly specialist), always exclude `write_capable` external MCP servers. */
  readonlyOnly?: boolean;
}

/** Map a node/hub agent identifier (`agy`, `claude`, `codex`, `pi`, `acp:<name>`) to an MCP engine key. */
export function normalizeMcpEngine(agentKind: string): McpEngine {
  if (agentKind === "agy" || agentKind === "agy-acp") return "agy";
  if (agentKind === "claude") return "claude";
  if (agentKind === "codex") return "codex";
  if (agentKind === "pi") return "pi";
  return "acp";
}

/** Read-only probe of host Antigravity MCP server names (reads JSON keys only, never secret values). */
export function detectNativeAgyMcpNames(homeDir = homedir()): Set<string> {
  const names = new Set<string>();
  const p = join(homeDir, ".gemini", "config", "mcp_config.json");
  if (!existsSync(p)) return names;
  try {
    const parsed = JSON.parse(readFileSync(p, "utf8")) as { mcpServers?: Record<string, unknown> };
    if (parsed?.mcpServers && typeof parsed.mcpServers === "object" && !Array.isArray(parsed.mcpServers)) {
      for (const k of Object.keys(parsed.mcpServers)) names.add(k);
    }
  } catch {
    // ignore malformed host config
  }
  return names;
}

function safeConf(conf?: McpConf): McpConf {
  if (conf) return conf;
  try {
    return mcpConf();
  } catch {
    return { inject_untread: true, conflict_policy: "untread", soft_tool_limit: 40, servers: [] };
  }
}

/** Compile declarative `mcp.yaml` into a runtime memory-only list for one engine and turn/task context. */
export function compileMcpBundle(opts: CompileMcpOpts): CompiledMcpBundle {
  const cfg = safeConf(opts.conf);
  const channel = opts.channel ?? "hub-local";
  const lookup = opts.secretLookup ?? secret;
  const hostEnv = opts.hostEnv ?? process.env;
  const own = opts.ownSecretNames ?? ownSecrets();
  const ownToolCount = Math.max(0, Math.round(opts.ownToolCount ?? 0));

  // Hard isolation: offline sessions, external `others` turns, and omitted/unknown `col` (fail-closed) ALWAYS receive 0 external MCP servers.
  const col: Col = opts.col === "typed" || opts.col === "system" ? opts.col : "others";
  if (opts.offline || col === "others") {
    return {
      engine: opts.engine,
      injectUntread: true,
      conflictPolicy: cfg.conflict_policy,
      servers: [],
      writeCapableIds: [],
      skippedMissingSecrets: [],
      skippedForbiddenSecrets: [],
      skippedHubSecrets: [],
      skippedNativeConflict: [],
      estimatedTools: ownToolCount,
      softToolLimit: cfg.soft_tool_limit,
      softLimitExceeded: ownToolCount > cfg.soft_tool_limit,
      nativeUntreadKbOverlap: false,
    };
  }

  const isSystemCol = col === "system";
  const allowSet = opts.allowServerIds !== undefined
    ? new Set(opts.allowServerIds.map((id) => id.trim().toLowerCase()).filter(Boolean))
    : undefined;
  const injectUntread = isSystemCol ? true : cfg.inject_untread;
  const servers: ExternalMcpServer[] = [];
  const writeCapableIds: string[] = [];
  const skippedMissingSecrets: SkippedMissingSecret[] = [];
  const skippedForbiddenSecrets: SkippedForbiddenSecret[] = [];
  const skippedHubSecrets: string[] = [];
  const skippedNativeConflict: string[] = [];
  const seen = new Set<string>();
  let estimatedTools = injectUntread ? ownToolCount : 0;

  for (const s of cfg.servers) {
    if (!s.enabled) continue;
    // #162 (AR-07): system / job@ turns ONLY receive explicitly job-allowed, non-write-capable external MCPs.
    if (isSystemCol && (!s.allow_in_jobs || s.write_capable)) continue;
    // #189 (PD-05): readonly specialist tasks never receive write-capable external MCPs.
    if (opts.readonlyOnly && s.write_capable) continue;
    const lowId = s.id.toLowerCase();
    if (allowSet !== undefined && !allowSet.has(lowId)) continue;
    if (!MCP_ID_RE.test(s.id) || RESERVED_MCP_IDS.has(lowId) || seen.has(lowId)) continue;
    if (s.engines !== undefined && !s.engines.includes(opts.engine)) continue;
    // Pi RPC extension only supports stdio MCP servers.
    if (opts.engine === "pi" && s.transport === "http") continue;
    if (opts.nativeNames && cfg.conflict_policy === "native" && opts.nativeNames.has(s.id)) {
      skippedNativeConflict.push(s.id);
      continue;
    }

    const secretRefs = new Set<string>();
    for (const n of s.secret_env ?? []) secretRefs.add(n);
    for (const n of Object.values(s.secret_env_map ?? {})) secretRefs.add(n);
    if (s.bearer_secret) secretRefs.add(s.bearer_secret);

    // Unified runtime guard via ownSecrets()/isOwnSecret(): blocks FEISHU_*, RELAY_TOKEN, FCM_*, and ALL model endpoint key_refs.
    const refusedOwn = [...secretRefs].filter((n) => isOwnSecret(n, own));
    const safeHostEnvRefs = (s.host_env_refs ?? []).filter((n) => !isOwnSecret(n, own) && !/^(?:UT|SBOT)_/.test(n));
    const refusedHostRefs = (s.host_env_refs ?? []).filter((n) => isOwnSecret(n, own) || /^(?:UT|SBOT)_/.test(n));
    if (refusedOwn.length || refusedHostRefs.length) {
      const refused = [...new Set([...refusedOwn, ...refusedHostRefs])];
      skippedForbiddenSecrets.push({ id: s.id, refused });
      log("mcp", "refused Hub own secret reference in mcp.yaml", { id: s.id, refused });
      continue;
    }

    // Hard boundary: Hub secrets.env NEVER crosses /node/v1 to nodes.
    // On node-wire dispatch, servers requiring Hub secrets.env are skipped unless configured with node-local host_env_refs instead.
    if (channel === "node-wire") {
      if (secretRefs.size > 0 && safeHostEnvRefs.length === 0) {
        skippedHubSecrets.push(s.id);
        continue;
      }
      if (s.transport === "stdio") {
        if (!s.command?.trim()) continue;
        servers.push({
          id: s.id,
          transport: "stdio",
          command: s.command,
          ...(s.args?.length ? { args: [...s.args] } : {}),
          ...(s.env && Object.keys(s.env).length ? { env: { ...s.env } } : {}),
          ...(safeHostEnvRefs.length ? { host_env_refs: safeHostEnvRefs } : {}),
          ...(s.write_capable ? { write_capable: true } : {}),
        });
      } else {
        if (!s.url?.trim()) continue;
        servers.push({
          id: s.id,
          transport: "http",
          url: s.url,
          ...(s.headers && Object.keys(s.headers).length ? { headers: { ...s.headers } } : {}),
          ...(safeHostEnvRefs.length ? { host_env_refs: safeHostEnvRefs } : {}),
          ...(s.write_capable ? { write_capable: true } : {}),
        });
      }
      seen.add(lowId);
      if (s.write_capable) writeCapableIds.push(s.id);
      estimatedTools += Math.max(1, s.estimated_tools);
      continue;
    }

    // Hub-local (same-machine agy-acp): resolve non-own secrets in memory ONLY.
    const missing: string[] = [];
    const resolved = new Map<string, string>();
    for (const ref of secretRefs) {
      const val = lookup(ref);
      if (val === undefined) missing.push(ref);
      else resolved.set(ref, val);
    }
    if (missing.length) {
      skippedMissingSecrets.push({ id: s.id, missing });
      continue;
    }

    if (s.transport === "stdio") {
      if (!s.command?.trim()) continue;
      const env: Record<string, string> = { ...(s.env ?? {}) };
      for (const n of safeHostEnvRefs) {
        const hv = hostEnv[n];
        if (typeof hv === "string" && hv.length > 0) env[n] = hv;
      }
      for (const n of s.secret_env ?? []) env[n] = resolved.get(n)!;
      for (const [targetVar, refName] of Object.entries(s.secret_env_map ?? {})) env[targetVar] = resolved.get(refName)!;
      servers.push({
        id: s.id,
        transport: "stdio",
        command: s.command,
        ...(s.args?.length ? { args: [...s.args] } : {}),
        ...(Object.keys(env).length ? { env } : {}),
        ...(s.write_capable ? { write_capable: true } : {}),
      });
    } else {
      if (!s.url?.trim()) continue;
      const bearer = s.bearer_secret ? resolved.get(s.bearer_secret) : undefined;
      servers.push({
        id: s.id,
        transport: "http",
        url: s.url,
        ...(s.headers && Object.keys(s.headers).length ? { headers: { ...s.headers } } : {}),
        ...(bearer !== undefined ? { bearer_token: bearer } : {}),
        ...(s.write_capable ? { write_capable: true } : {}),
      });
    }

    seen.add(lowId);
    if (s.write_capable) writeCapableIds.push(s.id);
    estimatedTools += Math.max(1, s.estimated_tools);
  }

  return {
    engine: opts.engine,
    injectUntread,
    conflictPolicy: cfg.conflict_policy,
    servers,
    writeCapableIds,
    skippedMissingSecrets,
    skippedForbiddenSecrets,
    skippedHubSecrets,
    skippedNativeConflict,
    estimatedTools,
    softToolLimit: cfg.soft_tool_limit,
    softLimitExceeded: estimatedTools > cfg.soft_tool_limit,
    nativeUntreadKbOverlap: !isSystemCol && cfg.inject_untread && Boolean(opts.nativeNames?.has("untread-kb")),
  };
}

/** Convenience compiler for Hub main conversation (`agy-acp`, same-machine hub-local channel). */
export function compileMcpForAgy(opts: {
  col: Col;
  ownToolCount?: number;
  includeNativeConfig?: boolean;
  homeDir?: string;
  conf?: McpConf;
  secretLookup?: (name: string) => string | undefined;
  hostEnv?: Readonly<Record<string, string | undefined>>;
  ownSecretNames?: ReadonlySet<string>;
}): CompiledMcpBundle {
  // Non-typed turns force `--include-default-customizations=false`, so host `~/.gemini` MCPs are never loaded there.
  const nativeNames = opts.col === "typed" && opts.includeNativeConfig !== false
    ? detectNativeAgyMcpNames(opts.homeDir)
    : undefined;
  return compileMcpBundle({
    engine: "agy",
    channel: "hub-local",
    col: opts.col,
    ownToolCount: opts.ownToolCount,
    nativeNames,
    conf: opts.conf,
    secretLookup: opts.secretLookup,
    hostEnv: opts.hostEnv,
    ownSecretNames: opts.ownSecretNames,
  });
}

/**
 * Convenience compiler for Node task dispatch (`TaskEngine.#open` / `#turn`).
 * Strictly uses `channel: "node-wire"` so Hub `secrets.env` values NEVER cross `/node/v1`.
 */
export function compileMcpForNode(opts: {
  agent: string;
  offline?: boolean;
  ownToolCount?: number;
  conf?: McpConf;
  ownSecretNames?: ReadonlySet<string>;
  allowServerIds?: readonly string[];
  readonlyOnly?: boolean;
}): CompiledMcpBundle {
  return compileMcpBundle({
    engine: normalizeMcpEngine(opts.agent),
    channel: "node-wire",
    col: "typed",
    offline: opts.offline,
    ownToolCount: opts.ownToolCount,
    conf: opts.conf,
    ownSecretNames: opts.ownSecretNames,
    allowServerIds: opts.allowServerIds,
    readonlyOnly: opts.readonlyOnly,
  });
}

/** Translate compiled external MCP servers to ACP `session/new` / `session/resume` `mcpServers` entries. */
export function toAcpMcpServers(servers: readonly ExternalMcpServer[]): Record<string, unknown>[] {
  const out: Record<string, unknown>[] = [];
  for (const s of servers) {
    if (!MCP_ID_RE.test(s.id) || RESERVED_MCP_IDS.has(s.id.toLowerCase())) continue;
    if (s.transport === "stdio") {
      if (!s.command) continue;
      out.push({
        name: s.id,
        command: s.command,
        args: s.args ?? [],
        env: Object.entries(s.env ?? {}).map(([name, value]) => ({ name, value })),
      });
    } else if (s.transport === "http") {
      if (!s.url) continue;
      const mergedHeaders: Record<string, string> = { ...(s.headers ?? {}) };
      if (s.bearer_token) mergedHeaders.Authorization = `Bearer ${s.bearer_token}`;
      out.push({
        type: "http",
        name: s.id,
        url: s.url,
        headers: Object.entries(mergedHeaders).map(([name, value]) => ({ name, value })),
      });
    }
  }
  return out;
}

const shortHash = (s: string) => createHash("sha256").update(s).digest("hex").slice(0, 8);

/**
 * Secret-free deterministic signature of the compiled MCP bundle.
 * Appended to `AgyAcpRunner`'s `toolSig` so config edits, column switches, or secret rotations
 * cleanly cycle the warm ACP process and reload fresh MCP servers without ever storing plaintext values.
 */
export function mcpSignature(bundle: CompiledMcpBundle): string {
  const material = {
    injectUntread: bundle.injectUntread,
    conflictPolicy: bundle.conflictPolicy,
    servers: bundle.servers.map((s) => ({
      id: s.id,
      transport: s.transport,
      command: s.command ?? null,
      args: s.args ?? [],
      url: s.url ?? null,
      hostEnvRefs: s.host_env_refs ?? [],
      envFp: Object.entries(s.env ?? {})
        .sort(([a], [b]) => a.localeCompare(b))
        .map(([k, v]) => `${k}:${shortHash(v)}`),
      headerFp: Object.entries(s.headers ?? {})
        .sort(([a], [b]) => a.localeCompare(b))
        .map(([k, v]) => `${k}:${shortHash(v)}`),
      bearerFp: s.bearer_token ? shortHash(s.bearer_token) : null,
      writeCapable: Boolean(s.write_capable),
    })),
  };
  return createHash("sha256").update(JSON.stringify(material)).digest("hex").slice(0, 16);
}

/** Write a sanitized, secret-free audit trace for MCP injection, refused own secrets, and soft tool-count alerts. */
export function recordMcpInjectTrace(
  db: Db | undefined | null,
  o: {
    traceId: string;
    bundle: CompiledMcpBundle;
    refs?: readonly string[];
  },
): void {
  if (!db) return;
  const b = o.bundle;
  const injectedIds = b.servers.map((s) => s.id);
  const parts: string[] = [];
  if (injectedIds.length) parts.push(`下发 ${injectedIds.length} 个外部 MCP（${injectedIds.join("、")}）`);
  else parts.push("未下发外部 MCP");
  if (b.skippedForbiddenSecrets.length) {
    parts.push(`拦截主自有密钥引用 ${b.skippedForbiddenSecrets.map((x) => `${x.id}[${x.refused.join(",")}]`).join("、")}`);
  }
  if (b.skippedMissingSecrets.length) {
    parts.push(`跳过缺密钥项 ${b.skippedMissingSecrets.map((x) => x.id).join("、")}`);
  }
  if (b.skippedHubSecrets.length) {
    parts.push(`节点不透传 Hub secrets.env 跳过 ${b.skippedHubSecrets.join("、")}（请改用 host_env_refs）`);
  }
  if (b.softLimitExceeded) {
    parts.push(`预计工具数 ${b.estimatedTools} 超过软提醒线 ${b.softToolLimit}`);
  }
  if (b.nativeUntreadKbOverlap) {
    parts.push("检测到本机存在裸 untread-kb，优先使用内置受控桥接");
  }
  const hasGuardAlert = b.skippedForbiddenSecrets.length > 0;
  recordTrace(db, {
    trace_id: o.traceId,
    category: "guard",
    actor: "mcp-inject",
    stage: "mcp_inject",
    status: "done",
    summary: `MCP 跨引擎下发（${b.engine}）：${parts[0]}`,
    reason: parts.join("；"),
    ...(hasGuardAlert || b.skippedMissingSecrets.length || b.skippedHubSecrets.length || b.softLimitExceeded
      ? { action_hint: "settings:config:mcp.yaml" }
      : {}),
    refs: o.refs,
    detail: {
      engine: b.engine,
      inject_untread: b.injectUntread,
      conflict_policy: b.conflictPolicy,
      injected_ids: injectedIds,
      skipped_forbidden: b.skippedForbiddenSecrets.map((x) => `${x.id}(${x.refused.join(",")})`),
      skipped_missing: b.skippedMissingSecrets.map((x) => `${x.id}(${x.missing.join(",")})`),
      skipped_hub_only: b.skippedHubSecrets,
      skipped_native_conflict: b.skippedNativeConflict,
      estimated_tools: b.estimatedTools,
      soft_tool_limit: b.softToolLimit,
      soft_limit_exceeded: b.softLimitExceeded,
      native_untread_kb_overlap: b.nativeUntreadKbOverlap,
    },
  });
}
