// Shared Hub own-secrets classification (reused by sources/command.ts, runner/mcp-inject.ts, and api/itself-writes.ts).
// Hub's own channel, relay, push, and model-endpoint credentials must never be handed to external plugins or MCP servers.
import { log } from "../log.ts";
import { configDir, modelsConf } from "./load.ts";

export const CORE_OWN_SECRETS: ReadonlySet<string> = new Set([
  "FEISHU_APP_ID",
  "FEISHU_APP_SECRET",
  "RELAY_TOKEN",
  "RELAY_REMOTE_TOKEN",
]);

// Retain last-known own secrets per config dir so a transient models.yaml load/parse failure never fails open.
const lastKnownByDir = new Map<string, ReadonlySet<string>>();

/** Collect all secret names owned by the Hub itself (core credentials + all configured model endpoint key_refs and secret: base_urls). */
export function ownSecrets(): Set<string> {
  const own = new Set(CORE_OWN_SECRETS);
  let dir = "";
  try {
    dir = configDir();
  } catch {
    dir = "";
  }
  try {
    for (const e of Object.values(modelsConf().endpoints ?? {})) {
      if (e?.key_ref) own.add(String(e.key_ref));
      if (typeof e?.base_url === "string" && e.base_url.startsWith("secret:")) {
        const ref = e.base_url.slice(7).trim();
        if (ref) own.add(ref);
      }
    }
    lastKnownByDir.set(dir, new Set(own));
    return own;
  } catch (err) {
    const prev = lastKnownByDir.get(dir);
    log("config", "ownSecrets: failed to load models.yaml, retaining last-known set", {
      level: "warn",
      retained: prev ? prev.size : own.size,
      err: String((err as Error)?.message ?? err).slice(0, 300),
    });
    return prev ? new Set(prev) : own;
  }
}

/** True when `name` is a Hub-owned secret (core channel/relay, any FCM_* key, or a model endpoint key_ref / secret: base_url). */
export function isOwnSecret(name: string, own: ReadonlySet<string> = ownSecrets()): boolean {
  return own.has(name) || /^FCM_/.test(name);
}
