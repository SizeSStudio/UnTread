// Source: online channel plugins (async child processes emitting JSONL items with strict env allowlist);
// with skipOnline their artifacts are only kept alive.
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { resolvePluginScriptPath } from "../../config.ts";
import type { ArtifactKind, KbConfig, KbOnlineSourceConfig } from "../../types.ts";
import type { IngestContext } from "../context.ts";
import type { AliasResolver } from "../routing.ts";
import type { IngestOptions, OnlineSourceStatus, Route } from "../types.ts";
import { parsePluginSensitivity } from "../util.ts";
import { recordPerson, upsertArtifactFull } from "../writer.ts";

const MAX_STDOUT_BYTES = 16 * 1024 * 1024;
const MAX_STDERR_BYTES = 64 * 1024;
const SIGKILL_GRACE_MS = 1_500;

const ONLINE_ENV_ALLOWLIST = [
  "PATH", "HOME", "USER", "LOGNAME",
  "LANG", "LC_ALL", "LC_CTYPE", "TZ", "TMPDIR", "NODE_ENV",
  // Windows runtime basics
  "SYSTEMROOT", "COMSPEC", "PATHEXT", "USERPROFILE", "APPDATA", "LOCALAPPDATA",
  // Strictly non-secret local KB plugin paths/binaries verified across kb/plugins/*.mjs
  "UNTREAD_DB_PATH", "LARK_CLI_BIN", "GH_BIN", "GLAB_BIN",
] as const;

// Core sovereignty and API credential prefixes/names that online plugins must NEVER receive, even via allowEnv.
export const FORBIDDEN_ONLINE_ENV_RE =
  /^(?:ANTHROPIC_|OPENAI_|GEMINI_|GOOGLE_|DEEPSEEK_|ARK_|DASHSCOPE_|MOONSHOT_|MINIMAX_|XAI_|OPENROUTER_|FEISHU_|LARK_APP_|SBOT_|UT_|FCM_|AWS_|AZURE_|GCP_|GH_TOKEN$|GITHUB_TOKEN$|GITLAB_TOKEN$|GLAB_TOKEN$|RELAY_TOKEN$|CLAUDE_CODE_OAUTH_TOKEN$)/i;

const VALID_ENV_NAME_RE = /^[A-Z][A-Z0-9_]{1,63}$/;

/** Build a strictly allowlisted child environment for an online source plugin (never spreads parentEnv). */
export function buildOnlinePluginEnv(
  src: KbOnlineSourceConfig,
  parentEnv: NodeJS.ProcessEnv = process.env,
): NodeJS.ProcessEnv {
  const out: NodeJS.ProcessEnv = {};
  for (const key of ONLINE_ENV_ALLOWLIST) {
    const val = parentEnv[key];
    if (val !== undefined && val !== "" && !FORBIDDEN_ONLINE_ENV_RE.test(key)) {
      out[key] = val;
    }
  }
  if (!out.PATH) out.PATH = "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin";
  if (!out.LANG) out.LANG = "C.UTF-8";

  if (Array.isArray(src.allowEnv)) {
    for (const rawKey of src.allowEnv) {
      if (typeof rawKey !== "string" || !VALID_ENV_NAME_RE.test(rawKey)) continue;
      if (FORBIDDEN_ONLINE_ENV_RE.test(rawKey)) continue;
      const val = parentEnv[rawKey];
      if (val !== undefined && val !== "") out[rawKey] = val;
    }
  }

  out.UNTREAD_SOURCE_ARGS = JSON.stringify(src.args ?? {});
  return out;
}

interface OnlinePluginRunResult {
  code: number | null;
  signal: NodeJS.Signals | null;
  stdout: string;
  stderr: string;
  timedOut: boolean;
  truncated: boolean;
  spawnError?: string;
}

function runOnlinePlugin(
  scriptAbs: string,
  env: NodeJS.ProcessEnv,
  timeoutMs: number,
): Promise<OnlinePluginRunResult> {
  return new Promise((resolve) => {
    const child = spawn(process.execPath, [scriptAbs], {
      env,
      stdio: ["ignore", "pipe", "pipe"],
    });

    const outChunks: Buffer[] = [];
    const errChunks: Buffer[] = [];
    let outBytes = 0;
    let errBytes = 0;
    let timedOut = false;
    let truncated = false;
    let settled = false;
    let killTimer: ReturnType<typeof setTimeout> | null = null;

    const terminate = () => {
      try { child.kill("SIGTERM"); } catch { /* already exited */ }
      if (!killTimer) {
        killTimer = setTimeout(() => {
          try { child.kill("SIGKILL"); } catch { /* already exited */ }
        }, SIGKILL_GRACE_MS);
        killTimer.unref();
      }
    };

    const timer = setTimeout(() => {
      timedOut = true;
      terminate();
    }, timeoutMs);
    timer.unref();

    const finish = (code: number | null, signal: NodeJS.Signals | null, spawnError?: string) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (killTimer) clearTimeout(killTimer);
      resolve({
        code,
        signal,
        stdout: Buffer.concat(outChunks).toString("utf8"),
        stderr: Buffer.concat(errChunks).toString("utf8"),
        timedOut,
        truncated,
        ...(spawnError ? { spawnError } : {}),
      });
    };

    child.stdout?.on("data", (chunk: Buffer) => {
      if (truncated) return;
      const remain = MAX_STDOUT_BYTES - outBytes;
      if (chunk.length <= remain) {
        outChunks.push(chunk);
        outBytes += chunk.length;
      } else {
        if (remain > 0) {
          outChunks.push(chunk.subarray(0, remain));
          outBytes += remain;
        }
        truncated = true;
        terminate();
      }
    });

    child.stderr?.on("data", (chunk: Buffer) => {
      const remain = MAX_STDERR_BYTES - errBytes;
      if (remain <= 0) return;
      if (chunk.length <= remain) {
        errChunks.push(chunk);
        errBytes += chunk.length;
      } else {
        errChunks.push(chunk.subarray(0, remain));
        errBytes += remain;
      }
    });

    child.once("error", (err) => {
      finish(null, null, err instanceof Error ? err.message : String(err));
    });
    child.once("close", (code, signal) => {
      finish(code, signal);
    });
  });
}

export interface FetchedOnlineSource {
  src: KbOnlineSourceConfig;
  elapsedMs: number;
  statusOverride?: OnlineSourceStatus;
  res?: OnlinePluginRunResult;
}

const SNAPSHOT_CORE_KEYS = new Set([
  "id",
  "kind",
  "title",
  "link",
  "rev",
  "ts",
  "people",
  "summary",
  "text",
  "raw_meta",
]);

function canonicalizeJsonValue(val: unknown): unknown {
  if (Array.isArray(val)) return val.map(canonicalizeJsonValue);
  if (val && typeof val === "object") {
    const out: Record<string, unknown> = {};
    const keys = Object.keys(val as Record<string, unknown>).sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
    for (const k of keys) {
      const v = (val as Record<string, unknown>)[k];
      if (v !== undefined) out[k] = canonicalizeJsonValue(v);
    }
    return out;
  }
  return val;
}

export interface OnlineSnapshotPayload {
  schema: "ut-online-snapshot/1";
  source: string;
  id: string;
  kind: ArtifactKind;
  title: string;
  link: string;
  rev: unknown;
  ts: number;
  people: string[];
  summary: string;
  text: string;
  raw_meta: Record<string, unknown>;
}

/** Build the deterministic canonical JSON snapshot for an online source record (Wave 1-A Vault archival). */
export function buildOnlineSnapshotPayload(
  sourceId: string,
  item: Record<string, unknown>,
  kind: ArtifactKind,
): OnlineSnapshotPayload {
  const extraMeta: Record<string, unknown> =
    item.raw_meta && typeof item.raw_meta === "object" && !Array.isArray(item.raw_meta)
      ? { ...(item.raw_meta as Record<string, unknown>) }
      : {};
  for (const [k, v] of Object.entries(item)) {
    if (!SNAPSHOT_CORE_KEYS.has(k) && v !== undefined) {
      extraMeta[k] = v;
    }
  }
  const tsRaw = Number(item.ts);
  return {
    schema: "ut-online-snapshot/1",
    source: sourceId,
    id: String(item.id),
    kind,
    title: String(item.title),
    link: String(item.link ?? ""),
    rev: item.rev ?? null,
    ts: Number.isFinite(tsRaw) ? tsRaw : 0,
    people: Array.isArray(item.people) ? item.people.map(String) : [],
    summary: String(item.summary ?? ""),
    text: String(item.text ?? item.summary ?? item.title),
    raw_meta: canonicalizeJsonValue(extraMeta) as Record<string, unknown>,
  };
}

/** Serialize an online record as deterministic UTF-8 canonical JSON so identical snapshots yield stable SHA-256. */
export function serializeOnlineSnapshot(
  sourceId: string,
  item: Record<string, unknown>,
  kind: ArtifactKind,
): string {
  return JSON.stringify(buildOnlineSnapshotPayload(sourceId, item, kind));
}

/** Parse valid non-empty JSONL items from an online plugin's stdout. */
export function parseOnlinePluginItems(stdout: string): Record<string, unknown>[] {
  const out: Record<string, unknown>[] = [];
  for (const line of (stdout || "").split("\n")) {
    if (!line.trim()) continue;
    let it: Record<string, unknown>;
    try {
      it = JSON.parse(line) as Record<string, unknown>;
    } catch {
      continue;
    }
    if (!it || typeof it !== "object" || !it.id || !it.title) continue;
    out.push(it);
  }
  return out;
}

/**
 * Fetch all enabled online source plugins asynchronously without touching SQLite or holding any transaction.
 */
export async function fetchOnlineSources(
  cfg: KbConfig,
  rootDir: string,
  opts: IngestOptions,
): Promise<FetchedOnlineSource[]> {
  if (opts.skipOnline || cfg.sync?.mode === "edge") return [];
  const fetched: FetchedOnlineSource[] = [];
  for (const src of cfg.onlineSources ?? []) {
    const ts0 = performance.now();
    if (!src.enabled) {
      fetched.push({
        src,
        elapsedMs: 0,
        statusOverride: {
          id: src.id,
          name: src.name,
          enabled: false,
          status: "disabled",
          count: 0,
          elapsedMs: 0,
          note: src.note || "默认关闭，待配置启用",
        },
      });
      continue;
    }
    const scriptAbs = resolvePluginScriptPath(src.script, rootDir, rootDir);
    if (!existsSync(scriptAbs)) {
      fetched.push({
        src,
        elapsedMs: 0,
        statusOverride: {
          id: src.id,
          name: src.name,
          enabled: true,
          status: "error",
          count: 0,
          elapsedMs: 0,
          note: `插件缺失: ${src.script}`,
        },
      });
      continue;
    }
    const timeoutMs = Math.max(100, src.timeoutMs ?? 28_000);
    const env = buildOnlinePluginEnv(src);
    const res = await runOnlinePlugin(scriptAbs, env, timeoutMs);
    const elapsedMs = Math.round(performance.now() - ts0);
    fetched.push({ src, elapsedMs, res });
  }
  return fetched;
}

/**
 * Plugins only know their own few routing rules, so most work items arrive pinned to the catch-all work entity (or
 * none). Re-route those with the main KB's knowledge: a PRJ…/BO… code first, then entity aliases. Only work-domain
 * items are touched and only work-domain entities are accepted, so nothing moves across the work/personal line.
 */
export function refineOnlineRoute(
  aliases: AliasResolver,
  fallbackEntityId: string | null,
  domain: string,
  entityId: string | null,
  hintText: string,
): (Route & { via: "strong_key" | "alias" }) | null {
  if (!domain.startsWith("work:")) return null;
  if (entityId !== null && entityId !== fallbackEntityId) return null;
  const byKey = aliases.resolveByStrongKey(hintText);
  const hit = byKey ?? aliases.resolveByAliases(hintText, domain, entityId);
  if (!hit.entityId || hit.entityId === entityId || !hit.domain.startsWith("work:")) return null;
  return { ...hit, via: byKey ? "strong_key" : "alias" };
}

/** Apply already-fetched online source payloads synchronously inside the caller's write transaction. */
export function applyOnlineSources(ctx: IngestContext, fetched: FetchedOnlineSource[], aliases?: AliasResolver): void {
  const { opts, onlineStatuses, n } = ctx;
  const { defaultWorkDomain, defaultWorkEntityId } = ctx.routing;
  const { upsertView, insertEvent } = ctx.st;

  if (opts.skipOnline || ctx.cfg.sync?.mode === "edge") {
    // Do NOT add online:* scopes to completedScopes and never mark allOnlineSucceeded=true
    // so existing online artifacts and auto-discovered online collaborator people remain untouched.
    ctx.allOnlineSucceeded = false;
    return;
  }

  let allSucceeded = true;
  for (const entry of fetched) {
    const { src, elapsedMs, statusOverride, res } = entry;
    if (statusOverride) {
      onlineStatuses.push(statusOverride);
      if (src.enabled) allSucceeded = false;
      continue;
    }
    if (!res) {
      allSucceeded = false;
      continue;
    }
    const timeoutMs = Math.max(100, src.timeoutMs ?? 28_000);
    if (!res.timedOut && res.code === 2) {
      allSucceeded = false;
      onlineStatuses.push({
        id: src.id,
        name: src.name,
        enabled: true,
        status: "unconfigured",
        count: 0,
        elapsedMs,
        note: (res.stderr || src.note || "待配置凭证").trim().slice(0, 140),
      });
      continue;
    }
    let cnt = 0;
    for (const line of (res.stdout || "").split("\n")) {
      if (!line.trim()) continue;
      let it: Record<string, unknown>;
      try {
        it = JSON.parse(line) as Record<string, unknown>;
      } catch {
        continue;
      }
      if (!it.id || !it.title) continue;
      cnt++;
      n.onlineSourcesIndexed++;
      const aid = `art:online:${String(it.id)}`;
      let dom = String(it.domain || defaultWorkDomain);
      const kind = String(it.kind || "markdown") as ArtifactKind;
      let eid = it.entity_hint ? String(it.entity_hint) : null;
      const refined = aliases
        ? refineOnlineRoute(aliases, defaultWorkEntityId, dom, eid, `${String(it.title)}\n${String(it.summary || "")}`)
        : null;
      if (refined) {
        dom = refined.domain;
        eid = refined.entityId;
      }
      const itemSens = parsePluginSensitivity(it.sensitivity, kind, dom);
      const mtime = Number(it.ts) || Date.now();
      if (it.is_view) {
        upsertView.run(
          `online:${String(it.id)}`,
          dom,
          eid,
          String(it.observer || src.id),
          String(it.title),
          String(it.summary || it.text || ""),
          aid,
          itemSens,
        );
        continue;
      }
      if (Array.isArray(it.people)) {
        for (const person of it.people) recordPerson(ctx, String(person), dom, `online:${src.id}`, aid);
      }
      const rawBody = String(it.text || it.summary || it.title);
      upsertArtifactFull(ctx, {
        id: aid,
        kind,
        category: "online_source",
        domain: dom,
        entityId: eid,
        mountId: `online:${src.id}`,
        uri: String(it.link || it.id),
        title: String(it.title),
        summary: String(it.summary || "").slice(0, 140),
        mtime,
        bytes: Buffer.byteLength(rawBody),
        text: rawBody,
        headings: [String(it.title)],
        parseNote: `source=${src.id}${it.rev ? ` rev=${String(it.rev)}` : ""}${refined ? ` routed=${refined.via}` : ""}`,
        sensitivity: itemSens,
      });
      const evTs = new Date(mtime).toISOString().slice(0, 16).replace("T", " ");
      if (kind === "git_pr" || kind === "git_mr" || kind === "jira_issue" || kind === "sdlc_item") {
        insertEvent.run(`online:${String(it.id)}`, "decision", dom, eid, evTs, src.id, String(it.title).slice(0, 140), aid, 0, itemSens);
      } else if (kind === "feishu_chat" || kind === "feishu_dm" || kind === "feishu_mail") {
        const evSummary = String(it.event_summary || it.summary || it.title).slice(0, 140);
        insertEvent.run(`online:${String(it.id)}`, kind, dom, eid, evTs, src.id, evSummary, aid, 0, itemSens);
      }
    }
    const completedCleanly = !res.timedOut && !res.truncated && !res.spawnError && res.code === 0;
    if (completedCleanly) {
      // Only mark online scope complete when plugin finished cleanly; timeouts/errors fail closed and preserve prior docs.
      ctx.completedScopes.add(`online:${src.id}`);
    } else {
      allSucceeded = false;
    }
    if (res.timedOut) {
      onlineStatuses.push({
        id: src.id,
        name: src.name,
        enabled: true,
        status: cnt > 0 ? "partial" : "error",
        count: cnt,
        elapsedMs,
        note: `插件执行超时 (${timeoutMs}ms)`,
      });
    } else {
      const noteText = (res.spawnError || res.stderr || (res.truncated ? "输出超出上限已截断" : "")).trim().slice(0, 120) || src.note || "";
      onlineStatuses.push({
        id: src.id,
        name: src.name,
        enabled: true,
        status: completedCleanly ? (cnt > 0 ? "ok" : "empty") : (res.spawnError && cnt === 0 ? "error" : "partial"),
        count: cnt,
        elapsedMs,
        note: noteText,
      });
    }
  }
  ctx.allOnlineSucceeded = allSucceeded;
}
