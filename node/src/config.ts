// The node's own files (05 「配置」). Instance data, never in the repo:
//   config  ~/.config/ut-node/   (UT_NODE_CONFIG; legacy fallback ~/.config/sbot-node/)  node.yaml, hub.json, device.key
//   state   ~/.local/state/ut-node/ (UT_NODE_STATE; legacy fallback ~/.local/state/sbot-node/) sessions.json, spool/, ctl.sock, upgrade.json, pi sessions
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { parse } from "yaml";
import { z } from "zod";

const Bin = z.object({ bin: z.string().optional(), args: z.array(z.string()).optional(), model: z.string().optional() });
export const NodeConf = z.object({
  agents: z.object({
    agy: Bin.optional(), claude: Bin.optional(), codex: Bin.optional(), pi: Bin.optional(),
    acp: z.array(z.object({ name: z.string().regex(/^[a-z0-9][a-z0-9_-]{0,40}$/), cmd: z.union([z.string(), z.array(z.string())]) })).optional(),
  }).optional(),
  /** only these agents, even if others are on PATH */
  only: z.array(z.string()).optional(),
  max_parallel: z.number().int().positive().nullable().optional(),
  workdirs: z.array(z.string()).optional(),
  linux: z.object({ account: z.string().optional(), memory_max: z.string().optional(), worker_exec: z.string().optional() }).optional(),
  /** #94: the policy for a task that names none (adapters/policy.ts); absent = strict, as before */
  worker_permission: z.enum(["strict", "workspace-auto"]).optional(),
}).passthrough();
export type NodeConf = z.infer<typeof NodeConf>;

export const configDir = (env = process.env) => {
  const chosen = env.UT_NODE_CONFIG || env.SBOT_NODE_CONFIG;
  if (chosen) return resolve(chosen);
  const ut = join(homedir(), ".config", "ut-node");
  const legacy = join(homedir(), ".config", "sbot-node");
  return resolve(existsSync(ut) ? ut : existsSync(legacy) ? legacy : ut);
};
export const stateDir = (env = process.env) => {
  const chosen = env.UT_NODE_STATE || env.SBOT_NODE_STATE;
  if (chosen) return resolve(chosen);
  const ut = join(homedir(), ".local", "state", "ut-node");
  const legacy = join(homedir(), ".local", "state", "sbot-node");
  return resolve(existsSync(ut) ? ut : existsSync(legacy) ? legacy : ut);
};

export function ensureDir(d: string, mode = 0o700) { mkdirSync(d, { recursive: true, mode }); return d; }

export function loadConf(dir = configDir()): NodeConf {
  const f = join(dir, "node.yaml");
  if (!existsSync(f)) return {};
  const r = NodeConf.safeParse(parse(readFileSync(f, "utf8")) ?? {});
  if (!r.success) throw new Error(`node.yaml 不对：${r.error.issues.map((i) => `${i.path.join(".")} ${i.message}`).join("；").slice(0, 500)}`);
  return r.data;
}

/** Parse a KEY=VALUE secrets.env file (comments, optional `export `, optional matching quotes). */
export function parseNodeSecretsEnv(text: string): Map<string, string> {
  const out = new Map<string, string>();
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line || line.startsWith("#")) continue;
    const m = /^(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$/.exec(line);
    if (!m) continue;
    let v = m[2]!;
    if ((v.startsWith('"') && v.endsWith('"')) || (v.startsWith("'") && v.endsWith("'"))) v = v.slice(1, -1);
    if (v) out.set(m[1]!, v);
  }
  return out;
}

/** Resolve the node-local secrets.env path ($UT_NODE_SECRETS or $UT_NODE_CONFIG/secrets.env). */
export function nodeSecretsPath(env: NodeJS.ProcessEnv = process.env): string {
  const explicit = env.UT_NODE_SECRETS?.trim();
  if (explicit) return resolve(explicit);
  return join(configDir(env), "secrets.env");
}

/**
 * Load node-local Vault/S3 secrets into an in-memory Map from $UT_NODE_SECRETS or $UT_NODE_CONFIG/secrets.env.
 * Values NEVER enter process.env, logs, or child worker environments.
 */
export function loadNodeSecrets(env: NodeJS.ProcessEnv = process.env): Map<string, string> {
  const file = nodeSecretsPath(env);
  if (!existsSync(file)) return new Map();
  try {
    return parseNodeSecretsEnv(readFileSync(file, "utf8"));
  } catch {
    return new Map();
  }
}

/** `cmd` as written in node.yaml: an argv list, or one string split on spaces (no shell). */
export const argv = (cmd: string | string[]) => (Array.isArray(cmd) ? cmd : cmd.trim().split(/\s+/)).filter(Boolean);
