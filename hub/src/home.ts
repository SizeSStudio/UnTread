// Every path the hub touches, derived from UT_HOME / SBOT_HOME (docs/tech/01 「跨平台」: nothing hard-codes /srv).
import { existsSync } from "node:fs";
import { join, resolve } from "node:path";

export interface Home {
  root: string;
  db: string;            // db/ut.db (default for fresh homes; falls back to existing db/sbot.db)
  config: string;        // config/ (git)
  agentHome: string;     // agent-home/ (git)
  blobs: string;         // blobs/<sha256> (04 「大载荷不进表」)
  raw: string;           // raw/sha256/…
  keys: string;          // keys/ (hub's static key etc.; private, never printed)
  secrets: string;       // secrets.env (write-only for agents)
  run: string;           // run/ (0700): hub-admin.sock
  node: string;          // node/ (0750, group = the local node account's): hub.sock (node-link.ts)
  kbIncoming: string;    // kb-incoming/ (0750 ut:ut-h): Wave 3 staged incoming vault uploads
  pi: string;            // pi/: the embedded runner's private agentDir, session files, cwd (W1d)
  staging: string;       // backup-staging/
  logs: string;
}

export function home(root?: string, env: NodeJS.ProcessEnv = process.env): Home {
  const chosen = root ?? env.UT_HOME ?? env.SBOT_HOME;
  if (!chosen) throw new Error("UT_HOME / SBOT_HOME is not set");
  const r = resolve(chosen);
  const utDb = join(r, "db", "ut.db");
  const sbotDb = join(r, "db", "sbot.db");
  return {
    root: r,
    db: existsSync(utDb) ? utDb : existsSync(sbotDb) ? sbotDb : utDb,
    config: join(r, "config"),
    agentHome: join(r, "agent-home"),
    blobs: join(r, "blobs"),
    raw: join(r, "raw"),
    keys: join(r, "keys"),
    secrets: env.UT_SECRETS ?? env.SBOT_SECRETS ?? join(r, "secrets.env"),
    run: join(r, "run"),
    node: join(r, "node"),
    kbIncoming: join(r, "kb-incoming"),
    pi: join(r, "pi"),
    staging: join(r, "backup-staging"),
    logs: join(r, "logs"),
  };
}

export const larkCliEnv = (env: NodeJS.ProcessEnv = process.env) => env.UT_LARK_CLI ?? env.SBOT_LARK_CLI;
export const larkHomeEnv = (env: NodeJS.ProcessEnv = process.env) => env.UT_LARK_HOME ?? env.SBOT_LARK_HOME;
export const portEnv = (env: NodeJS.ProcessEnv = process.env) => env.UT_PORT ?? env.SBOT_PORT;
export const nodeGroupEnv = (env: NodeJS.ProcessEnv = process.env) => env.UT_NODE_GROUP ?? env.SBOT_NODE_GROUP;
export const tzOf = (env: NodeJS.ProcessEnv = process.env) => env.UT_TZ ?? env.SBOT_TZ ?? "Asia/Shanghai";

/** The owner's timezone for local dates (01: shown and computed in self.yaml's timezone; env until W1e reads it). */
export const TZ = tzOf();
