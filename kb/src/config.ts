import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, isAbsolute, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import type { KbConfig, LoadedKbConfig, VaultConfig } from "./types.ts";
import { MAX_ORIGINAL_BYTES } from "./vault/types.ts";

export const KB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");

export function expandHome(p: string): string {
  if (p === "~") return homedir();
  if (p.startsWith("~/")) return join(homedir(), p.slice(2));
  return p;
}

export function resolveConfigPathField(value: string, configDir: string): string {
  const expanded = expandHome(value);
  return isAbsolute(expanded) ? expanded : resolve(configDir, expanded);
}

export function resolvePluginScriptPath(script: string, configDir: string, kbRoot: string = KB_ROOT): string {
  const expanded = expandHome(script);
  if (isAbsolute(expanded)) return expanded;
  const fromConfig = resolve(configDir, expanded);
  if (existsSync(fromConfig)) return fromConfig;
  return resolve(kbRoot, expanded);
}

/**
 * Resolve host-side KB config path.
 * Priority:
 *   1. explicit path argument
 *   2. process.env.UNTREAD_KB_CONFIG
 *   3. join(process.env.UT_HOME, "kb.json")
 *   4. ~/.config/ut/kb.json
 *   5. join(process.env.SBOT_HOME, "kb.json")   (legacy fallback)
 *   6. ~/.config/sbot/kb.json                   (legacy fallback)
 * Returns null when no config file exists (so callers such as node/ can report unconfigured cleanly).
 */
export function resolveKbConfigPath(explicit?: string, env: NodeJS.ProcessEnv = process.env): string | null {
  if (explicit && explicit.trim()) {
    const p = resolve(expandHome(explicit.trim()));
    return existsSync(p) ? p : null;
  }
  const envCfg = env.UNTREAD_KB_CONFIG?.trim();
  if (envCfg) {
    const p = resolve(expandHome(envCfg));
    return existsSync(p) ? p : null;
  }
  const utHome = env.UT_HOME?.trim();
  if (utHome) {
    const p = join(resolve(expandHome(utHome)), "kb.json");
    if (existsSync(p)) return p;
  }
  const userHome = env.HOME?.trim() ? resolve(env.HOME.trim()) : homedir();
  const utUserCfg = join(userHome, ".config", "ut", "kb.json");
  if (existsSync(utUserCfg)) return utUserCfg;
  const sbotHome = env.SBOT_HOME?.trim();
  if (sbotHome) {
    const p = join(resolve(expandHome(sbotHome)), "kb.json");
    if (existsSync(p)) return p;
  }
  const sbotUserCfg = join(userHome, ".config", "sbot", "kb.json");
  if (existsSync(sbotUserCfg)) return sbotUserCfg;
  return null;
}

export function normalizeConfig(raw: KbConfig, configDir: string, kbRoot: string = KB_ROOT): KbConfig {
  const dbPath = resolveConfigPathField(raw.dbPath || "./data/kb.sqlite", configDir);
  const snapshotHtmlPath = resolveConfigPathField(
    raw.snapshotHtmlPath || "./data/inspector-snapshot.html",
    configDir,
  );
  const mcpLogPath = resolveConfigPathField(raw.mcpLogPath || "./data/mcp-usage.jsonl", configDir);
  const ocrBinaryPath = raw.ocrBinaryPath
    ? resolveConfigPathField(raw.ocrBinaryPath, configDir)
    : join(dirname(dbPath), "vision-ocr");

  let onlineSources = (raw.onlineSources ?? [])
    .map((src) => ({
      ...src,
      script: resolvePluginScriptPath(src.script, configDir, kbRoot),
    }))
    .filter((src) => {
      // Wave 4-A retired kb/plugins/untread-ledger.mjs; silently drop stale pre-Wave-4 config entries whose script is absent.
      const isRetiredLedger =
        src.id === "untread-ledger" || /(?:^|[/\\])untread-ledger\.mjs$/i.test(src.script);
      return !(isRetiredLedger && !existsSync(src.script));
    });

  // Zero-Overlap Config Lock (KB-03): edge nodes MUST NEVER invoke online source plugins.
  if (raw.sync?.mode === "edge") {
    const strippedEnabled = onlineSources.filter((s) => s.enabled);
    if (strippedEnabled.length > 0) {
      console.error(
        `[kb-config] sync.mode="edge" unconditionally disables onlineSources; stripped ${strippedEnabled.length} enabled source(s): ${strippedEnabled.map((s) => s.id).join(", ")}`,
      );
    }
    onlineSources = [];
  }

  let vault: VaultConfig | undefined;
  if (raw.vault) {
    vault = {
      ...raw.vault,
      localDir: raw.vault.localDir
        ? resolveConfigPathField(raw.vault.localDir, configDir)
        : join(dirname(dbPath), "vault"),
      spoolDir: raw.vault.spoolDir
        ? resolveConfigPathField(raw.vault.spoolDir, configDir)
        : join(dirname(dbPath), "vault-spool"),
      ...(raw.vault.personalKeyFile
        ? { personalKeyFile: resolveConfigPathField(raw.vault.personalKeyFile, configDir) }
        : {}),
      maxOriginalBytes: Number(raw.vault.maxOriginalBytes ?? MAX_ORIGINAL_BYTES),
    };
  }

  const sync = raw.sync
    ? {
        ...raw.sync,
        ...(raw.sync.outboxDbPath
          ? { outboxDbPath: resolveConfigPathField(raw.sync.outboxDbPath, configDir) }
          : {}),
      }
    : undefined;

  return {
    ...raw,
    dbPath,
    snapshotHtmlPath,
    mcpLogPath,
    ocrBinaryPath,
    sessionLookbackDays: Number(raw.sessionLookbackDays ?? 30),
    maxFileBytes: Number(raw.maxFileBytes ?? MAX_ORIGINAL_BYTES),
    excludePatterns: raw.excludePatterns ?? [],
    repoRoots: raw.repoRoots ?? [],
    wikiMounts: raw.wikiMounts ?? [],
    agentLogSources: raw.agentLogSources ?? [],
    onlineSources,
    ...(vault ? { vault } : {}),
    ...(sync ? { sync } : {}),
  };
}

export function loadKbConfig(
  configPath?: string,
  opts?: { fallbackExample?: boolean },
): LoadedKbConfig | null {
  let resolved = resolveKbConfigPath(configPath);
  if (!resolved && opts?.fallbackExample) {
    const examplePath = join(KB_ROOT, "config.example.json");
    if (existsSync(examplePath)) resolved = examplePath;
  }
  if (!resolved) return null;

  const raw = JSON.parse(readFileSync(resolved, "utf8")) as unknown;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error(`Invalid KB config in ${resolved}: expected a JSON object`);
  }
  const parsed = raw as KbConfig;
  const configDir = dirname(resolved);
  return {
    cfg: normalizeConfig(parsed, configDir, KB_ROOT),
    configPath: resolved,
    configDir,
    kbRoot: KB_ROOT,
  };
}
