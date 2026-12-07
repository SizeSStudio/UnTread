// Client edits of secrets.env (W5; protocol/api/itself.ts 「secrets: write-only」, CLAUDE.md 底线 密钥只写不读).
// The whole write path is in this one file so it can be read line by line. A value comes in once and goes to exactly
// two places: secrets.env (atomic replace, 0600) and secrets.ts memory (the proxy reads keys there; redact() learns
// it). It never reaches logs, events, change_log, client_ops (route is in NO_BODY_DIGEST, ops.ts drops the body from
// its digest), config_changes ("added/updated/cleared NAME"), the admin notice (name only) or any response.
// Errors thrown from here name the secret, never the value.
import { closeSync, existsSync, fsyncSync, openSync, readFileSync, renameSync, unlinkSync, writeSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { randomBytes } from "node:crypto";
import type { z } from "zod";
import { SECRET_NAME, type SecretInfo as SecretInfoSchema, type SecretRes } from "../../protocol/api/itself.ts";
import { mcpConf, modelsConf, sourcesConf } from "./config/load.ts";
import type { Db } from "./db/db.ts";
import { log } from "./log.ts";
import * as notify from "./notify.ts";
import { loadSecrets, parseEnv, secret } from "./secrets.ts";
import { refreshKnown } from "./tools/redact.ts";

/**
 * Not settable from a client: the relay token is what the client's own connection rides on, so a wrong value from a
 * client would cut every client off with no way back but the hub's shell. The hub's CLI on the box still can.
 */
type SecretInfo = z.infer<typeof SecretInfoSchema>;

export const UNSETTABLE: ReadonlySet<string> = new Set([
  "RELAY_TOKEN",
  "RELAY_REMOTE_TOKEN",
  "UT_S3_ACCESS_KEY",
  "UT_S3_SECRET_KEY",
  "UT_VAULT_PERSONAL_KEY",
]);

const isUnsettable = (name: string): boolean =>
  UNSETTABLE.has(name) || /^UT_S3_/.test(name) || /^UT_VAULT_/.test(name);

/** Names the hub's code reads directly (not through a config reference). */
const BUILTIN: Record<string, string> = {
  RELAY_TOKEN: "relay", RELAY_REMOTE_TOKEN: "relay:remote", FEISHU_APP_ID: "channel:feishu", FEISHU_APP_SECRET: "channel:feishu",
  FCM_PROJECT_ID: "push:fcm", FCM_CLIENT_EMAIL: "push:fcm", FCM_PRIVATE_KEY: "push:fcm",
  UT_S3_ACCESS_KEY: "kb:vault", UT_S3_SECRET_KEY: "kb:vault", UT_VAULT_PERSONAL_KEY: "kb:vault",
};

export class SecretRefused extends Error {
  status: number;
  code?: string;
  constructor(msg: string, status: number, code?: string) { super(msg); this.status = status; this.code = code; }
}

/** Who references each name: endpoints (models.yaml key_ref), source plugins (sources.yaml env), built-ins. */
function usedBy(): Map<string, string[]> {
  const out = new Map<string, string[]>();
  const add = (name: string, who: string) => { const l = out.get(name) ?? []; if (!l.includes(who)) l.push(who); out.set(name, l); };
  for (const [n, who] of Object.entries(BUILTIN)) add(n, who);
  try { for (const [ep, e] of Object.entries(modelsConf().endpoints ?? {})) if (e?.key_ref) add(e.key_ref, `endpoint:${ep}`); } catch { /* bad models.yaml: no refs */ }
  try { for (const s of sourcesConf().sources) for (const n of s.env ?? []) add(n, `source:${s.id}`); } catch { /* same */ }
  try {
    for (const s of mcpConf().servers) {
      for (const n of s.secret_env ?? []) add(n, `mcp:${s.id}`);
      for (const n of Object.values(s.secret_env_map ?? {})) add(n, `mcp:${s.id}`);
      if (s.bearer_secret) add(s.bearer_secret, `mcp:${s.id}`);
    }
  } catch { /* bad mcp.yaml: skip */ }
  return out;
}

/** GET /api/v1/secrets: names, whether set, who uses them. Reads names from the file, never keeps a value. */
export function listSecrets(file: string): SecretInfo[] {
  const names = new Set<string>(existsSync(file) ? parseEnv(readFileSync(file, "utf8")).keys() : []);
  const refs = usedBy();
  for (const n of refs.keys()) names.add(n);
  return [...names].filter((n) => SECRET_NAME.safeParse(n).success).sort().map((name) => ({
    name, set: secret(name) !== undefined, used_by: refs.get(name) ?? [], settable: !isUnsettable(name),
  }));
}

/** One NAME=value line. Always double-quoted: parseEnv strips exactly one pair, so any value round-trips. */
const line = (name: string, value: string) => `${name}="${value}"`;
const nameOf = (l: string) => /^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=/.exec(l)?.[1];

/** Replace `file` with `text` atomically: a 0600 temp file in the same directory, fsync, rename over. */
function atomicWrite(file: string, text: string) {
  const tmp = join(dirname(file), `.${basename(file)}.${process.pid}.${randomBytes(6).toString("hex")}.tmp`);
  const fd = openSync(tmp, "wx", 0o600);
  try {
    writeSync(fd, text);
    fsyncSync(fd);
  } catch (e) {
    closeSync(fd);
    try { unlinkSync(tmp); } catch { /* already gone */ }
    throw e;
  }
  closeSync(fd);
  renameSync(tmp, file);
}

/** Values the redactor keeps hiding after they leave secrets.env (an old key may still sit in an earlier log). */
const retired: string[] = [];

type SecretWrittenListener = (name: string) => void | Promise<void>;
const secretWrittenListeners = new Set<SecretWrittenListener>();

/** Subscribe to secret writes (name only, never values — for runtime hot-reload such as Feishu bot credentials). */
export function onSecretWritten(fn: SecretWrittenListener): () => void {
  secretWrittenListeners.add(fn);
  return () => { secretWrittenListeners.delete(fn); };
}

/**
 * Set (value) or clear (null) one secret. Synchronous so it can run inside the client_ops transaction (withOp).
 * Returns the answer and what to do after commit (the admin notice). `actor` is device:<id> or cli.
 */
export function writeSecret(db: Db, o: { file: string; keysDir: string; name: string; value: string | null; actor: string }): { res: SecretRes; after: () => void } {
  const { file, name, value } = o;
  if (!SECRET_NAME.safeParse(name).success) throw new SecretRefused("密钥名要像 ABC_TOKEN（大写字母开头，2–64 个 [A-Z0-9_]）", 400);
  if (isUnsettable(name)) throw new SecretRefused(`${name} 只能在主机上用命令行改`, 403, "secret_unsettable");
  if (value !== null && (value.length < 1 || value.length > 8192 || /[\r\n\0]/.test(value))) throw new SecretRefused("值要是一行，1–8192 个字符", 400);

  const lines = existsSync(file) ? readFileSync(file, "utf8").split(/\r?\n/) : [];
  if (lines.length && lines[lines.length - 1] === "") lines.pop();
  const had = lines.some((l) => nameOf(l) === name);
  const old = secret(name);
  if (value === null && !had) return { res: { name, set: false, replaced: false }, after: () => {} };

  const kept = lines.filter((l) => nameOf(l) !== name);
  if (value !== null) kept.push(line(name, value));
  atomicWrite(file, kept.length ? `${kept.join("\n")}\n` : "");

  // memory follows the file: the proxy uses the new key from the next request; the redactor learns it at once
  if (old !== undefined && old !== value) retired.push(old);
  loadSecrets(file, o.keysDir);
  refreshKnown(retired);

  const what = value === null ? "cleared" : had ? "updated" : "added";
  db.run("INSERT INTO config_changes(ts, file, diff, source, actor) VALUES (?, 'secrets.env', ?, 'console', ?)", Date.now(), `${what} ${name}`, o.actor);
  log("secrets", "secret written", { name, what, by: o.actor });
  const zh = what === "cleared" ? "清掉了" : what === "updated" ? "换了" : "设了";
  return {
    res: { name, set: value !== null, replaced: had },
    after: () => {
      void notify.admin(`🔑 客户端${zh}密钥 ${name}`);
      for (const fn of secretWrittenListeners) {
        try {
          const p = fn(name);
          if (p && typeof (p as Promise<unknown>).catch === "function") {
            void (p as Promise<unknown>).catch((e) => log("secrets", "onSecretWritten hook failed", { name, err: String((e as Error)?.message ?? e).slice(0, 200) }));
          }
        } catch (e) {
          log("secrets", "onSecretWritten hook failed", { name, err: String((e as Error)?.message ?? e).slice(0, 200) });
        }
      }
    },
  };
}
