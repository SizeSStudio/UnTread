// Shared Hub own-secrets classification (reused by sources/command.ts, runner/mcp-inject.ts, and api/itself-writes.ts).
// Hub's own channel, relay, push, and model-endpoint credentials must never be handed to external plugins or MCP servers.
import { modelsConf } from "./load.ts";

export const CORE_OWN_SECRETS: ReadonlySet<string> = new Set([
  "FEISHU_APP_ID",
  "FEISHU_APP_SECRET",
  "RELAY_TOKEN",
  "RELAY_REMOTE_TOKEN",
]);

/** Collect all secret names owned by the Hub itself (core credentials + all configured model endpoint key_refs). */
export function ownSecrets(): Set<string> {
  const own = new Set(CORE_OWN_SECRETS);
  try {
    for (const e of Object.values(modelsConf().endpoints ?? {})) {
      if (e?.key_ref) own.add(String(e.key_ref));
    }
  } catch {
    /* missing or invalid models.yaml */
  }
  return own;
}

/** True when `name` is a Hub-owned secret (core channel/relay, any FCM_* key, or a model endpoint key_ref). */
export function isOwnSecret(name: string, own: ReadonlySet<string> = ownSecrets()): boolean {
  return own.has(name) || /^FCM_/.test(name);
}
