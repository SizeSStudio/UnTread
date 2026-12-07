// Reading the config repo (§底1.3, 03 「config」). A file is re-read when its mtime or size changes, so an edit takes
// effect on the next read without a restart. Accessors return what the code should use: defaults filled in and the old
// keys 03 still accepts folded into the new ones. Nothing here writes; write.ts is the only way in.
import { existsSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { parse } from "yaml";
import { home } from "../home.ts";
import { log } from "../log.ts";
import { CONFIG_FILES, DEFAULTS, MCP_CONFLICT_POLICIES, MCP_ENGINES, MCP_GROUPS, MCP_TRANSPORTS, parseConfig } from "./schemas.ts";
import { SPECIALIST_ID_RE, SPECIALIST_TIERS, type SpecialistDomain, type SpecialistTier } from "./specialists.ts";

type Obj = Record<string, any>;
const isObj = (v: unknown): v is Obj => !!v && typeof v === "object" && !Array.isArray(v);
const num = (v: unknown, d: number) => (typeof v === "number" && Number.isFinite(v) ? v : d);

let dir: string | undefined;
/** Point the accessors at a config dir (tests, restore); default is $SBOT_HOME/config. */
export function useConfigDir(d: string | undefined) { dir = d; cache.clear(); }
export const configDir = () => dir ?? home().config;

export class ConfigInvalid extends Error {
  file: string;
  constructor(file: string, msg: string) { super(`${file}: ${msg}`); this.file = file; }
}

/** Human-readable issues, one per line, with the line number in the file where yaml can tell us. */
function issues(file: string, text: string, err: { issues: { path: PropertyKey[]; message: string }[] }): string {
  return err.issues.slice(0, 8).map((i) => {
    const path = i.path.map(String);
    const key = path[path.length - 1];
    const line = key ? text.split("\n").findIndex((l) => new RegExp(`^\\s*-?\\s*${key.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}\\s*:`).test(l)) : -1;
    return `- ${path.join(".") || "(根)"}${line >= 0 ? `（第 ${line + 1} 行）` : ""}：${i.message}`;
  }).join("\n");
}

/** Parse and validate one file's text. Throws ConfigInvalid with the reason (and the line, where it can). */
export function parseText(file: string, text: string): unknown {
  let v: unknown;
  try { v = parse(text); } catch (e) { throw new ConfigInvalid(file, `YAML 写错了：${String((e as Error)?.message ?? e).split("\n")[0]}`); }
  const r = parseConfig(file, v);
  if (!r.success) throw new ConfigInvalid(file, "不符合格式：\n" + issues(file, text, r.error));
  return r.data;
}

const cache = new Map<string, { stamp: string; value: unknown }>();
/**
 * The parsed file, re-read when it changes. A file that stops validating after startup (edited by hand on the machine)
 * keeps its last good value and logs once per change; at startup loadAll() refuses instead.
 */
export function cached(file: string): unknown {
  const f = join(configDir(), file);
  if (!existsSync(f)) { cache.delete(f); return undefined; }
  const st = statSync(f), stamp = `${st.mtimeMs}:${st.size}`;
  const hit = cache.get(f);
  if (hit?.stamp === stamp) return hit.value;
  try {
    const value = parseText(file, readFileSync(f, "utf8"));
    cache.set(f, { stamp, value });
    return value;
  } catch (e) {
    if (!hit) throw e;
    log("config", "file no longer valid, keeping the last good version", { file, err: String((e as Error).message).slice(0, 300) });
    cache.set(f, { stamp, value: hit.value });
    return hit.value;
  }
}

/** Startup (03 「启动顺序」): every file that exists must validate, or the hub refuses to start and says where. */
export function loadAll(): string[] {
  cache.clear();
  const bad: string[] = [];
  for (const file of CONFIG_FILES) {
    try { cached(file); } catch (e) { bad.push(String((e as Error).message)); }
  }
  if (bad.length) throw new Error(`config 有错，没启动：\n${bad.join("\n")}`);
  return CONFIG_FILES.filter((f) => existsSync(join(configDir(), f)));
}

const obj = (file: string): Obj => { const v = cached(file); return isObj(v) ? v : {}; };

// ───────── typed accessors ─────────

// bulk: optional, only `sbot import` sorting asks for it; unset, it is light (09 W6b). TIERS stays the live four.
export type Tier = "chat" | "work" | "light" | "expert" | "bulk";
export const TIERS: Tier[] = ["chat", "work", "light", "expert"];

export function gateConf() {
  const g = obj("gate.yaml"), d = DEFAULTS.gate, p: Obj = isObj(g.push) ? g.push : {}, a: Obj = isObj(g.attention) ? g.attention : {};
  return {
    sensitive_words: Array.isArray(g.sensitive_words) ? (g.sensitive_words as string[]) : d.sensitive_words,
    approval_ttl_hours: num(g.approval_ttl_hours, d.approval_ttl_hours),
    send_by_hours: num(g.send_by_hours, d.send_by_hours),
    proactive_daily_cap: num(g.proactive_daily_cap, d.proactive_daily_cap),
    hold_text: typeof g.hold_text === "string" && g.hold_text.trim() ? g.hold_text : d.hold_text,
    hold_timeout_text: typeof g.hold_timeout_text === "string" && g.hold_timeout_text.trim() ? g.hold_timeout_text : d.hold_timeout_text,
    // Y11: improve_budget_usd is the old name
    improve_alert_usd: num(g.improve_alert_usd, num(g.improve_budget_usd, d.improve_alert_usd)),
    attention: {
      wait_minutes: num(a.wait_minutes, d.attention.wait_minutes),
      escalate_wait_minutes: num(a.escalate_wait_minutes, d.attention.escalate_wait_minutes),
      places: (isObj(a.places) ? a.places : {}) as Record<string, number>,
    },
    push: {
      quiet_minutes: num(p.quiet_minutes, d.push.quiet_minutes),
      max_delay_minutes: num(p.max_delay_minutes, d.push.max_delay_minutes),
      night: { ...d.push.night, ...(isObj(p.night) ? p.night : {}) } as typeof d.push.night,
      night_allow: Array.isArray(p.night_allow) ? (p.night_allow as string[]) : d.push.night_allow,
      presence: { ...d.push.presence, ...(isObj(p.presence) ? p.presence : {}) } as typeof d.push.presence,
      snooze_tonight: typeof p.snooze_tonight === "string" ? p.snooze_tonight : d.push.snooze_tonight,
      suggestions: { ...d.push.suggestions, ...(isObj(p.suggestions) ? p.suggestions : {}) } as typeof d.push.suggestions,
    },
  };
}

export type EndpointApi = "anthropic" | "openai";
export interface EndpointSpec {
  base_url: string;
  auth: "bearer" | "x-api-key";
  key_ref?: string;
  api?: EndpointApi;
}

const OPENAI_URL_HINT_RE = /(\/v1(?:\/|$)|\/paas\/v4(?:\/|$)|\/api\/v3(?:\/|$)|openai|deepseek|moonshot|minimax|dashscope|siliconflow|groq|together|fireworks|x\.ai|perplexity|mistral|openrouter|:11434\b|:1234\b)/i;

/**
 * Determine whether an endpoint speaks Anthropic Messages or OpenAI Chat Completions.
 * Explicit `ep.api` always wins; otherwise infer from URL while keeping Anthropic official URLs on Anthropic.
 */
export function inferEndpointApi(ep: Pick<EndpointSpec, "api" | "base_url">, resolvedBase?: string): EndpointApi {
  if (ep.api === "openai" || ep.api === "anthropic") return ep.api;
  const u = (resolvedBase || ep.base_url || "").toLowerCase();
  if (/anthropic\.com/i.test(u) && !/openrouter/i.test(u)) return "anthropic";
  return OPENAI_URL_HINT_RE.test(u) ? "openai" : "anthropic";
}

export type HarnessKind = "pi" | "agy-acp";
export type ThoughtLevel = "low" | "medium" | "high" | "xhigh";
export interface HarnessConf {
  kind: HarnessKind;
  binary: string;
  model: string;
  thought_level: ThoughtLevel;
  tier_models: Partial<Record<Tier, string>>;
  triage_via_harness: boolean;
  triage_model: string;
  sandbox: boolean;
  include_default_customizations: boolean;
  /** #94 / PD-01: how native agy tools are treated on user-typed turns (others / system turns are always strict) */
  permission_mode: "bold" | "controlled" | "strict";
  /** #94 / PD-01: explicit patterns that trigger a glance review card in bold / controlled modes (default empty) */
  review_patterns: string[];
}
export type ExecutorChoice = "auto" | "agy" | "claude" | "codex" | "pi";
export interface ExecutorsConf {
  worker: ExecutorChoice;
  lens: ExecutorChoice;
  /** #295: the policy a task's worker gets when task_start gave none (node policy.ts) */
  worker_permission: "strict" | "workspace-auto";
}
export interface LocalLensConf {
  enabled: boolean;
  base_url: string;
  model: string;
}
export interface TierConf { endpoint: string; model: string; price?: { in: number; out: number; cache_read?: number; cache_write?: number }; context?: number; max_tokens?: number; thinking_budget?: number; daily_alert?: number; fallback?: Obj }
export interface ModelsConf { harness?: Partial<HarnessConf>; executors?: Partial<ExecutorsConf>; local_lens?: Partial<LocalLensConf>; endpoints?: Record<string, EndpointSpec>; tiers?: Partial<Record<Tier, TierConf>>; budgets?: { run_output_tokens?: number; daily_cost?: number } }
export function modelsConf(): ModelsConf {
  const m = cached("models.yaml");
  if (!isObj(m)) throw new Error("models.yaml is missing");
  return m as ModelsConf;
}
export function harnessConf(): HarnessConf {
  const m = isObj(cached("models.yaml")) ? (cached("models.yaml") as ModelsConf) : undefined;
  const h = isObj(m?.harness) ? m.harness : {};
  const d = DEFAULTS.models.harness;
  const kind: HarnessKind = h.kind === "agy-acp" ? "agy-acp" : "pi";
  const tl = h.thought_level === "low" || h.thought_level === "medium" || h.thought_level === "high" || h.thought_level === "xhigh"
    ? h.thought_level : d.thought_level;
  const tm: Partial<Record<Tier, string>> = {};
  if (isObj(h.tier_models)) {
    for (const k of [...TIERS, "bulk" as const]) {
      const v = h.tier_models[k];
      if (typeof v === "string" && v.trim()) tm[k] = v.trim();
    }
  }
  return {
    kind,
    binary: typeof h.binary === "string" && h.binary.trim() ? h.binary.trim() : d.binary,
    model: typeof h.model === "string" && h.model.trim() ? h.model.trim() : d.model,
    thought_level: tl,
    tier_models: tm,
    triage_via_harness: typeof h.triage_via_harness === "boolean" ? h.triage_via_harness : d.triage_via_harness,
    triage_model: typeof h.triage_model === "string" && h.triage_model.trim() ? h.triage_model.trim() : d.triage_model,
    sandbox: typeof h.sandbox === "boolean" ? h.sandbox : d.sandbox,
    include_default_customizations: typeof h.include_default_customizations === "boolean" ? h.include_default_customizations : d.include_default_customizations,
    permission_mode: h.permission_mode === "strict" ? "strict" : h.permission_mode === "controlled" ? "controlled" : h.permission_mode === "bold" ? "bold" : d.permission_mode,
    review_patterns: Array.isArray(h.review_patterns)
      ? h.review_patterns.filter((x): x is string => typeof x === "string").map((s) => s.trim()).filter(Boolean)
      : [...d.review_patterns],
  };
}
const isExecutorChoice = (v: unknown): v is ExecutorChoice =>
  v === "auto" || v === "agy" || v === "claude" || v === "codex" || v === "pi";
export function executorsConf(): ExecutorsConf {
  const m = isObj(cached("models.yaml")) ? (cached("models.yaml") as ModelsConf) : undefined;
  const ex = isObj(m?.executors) ? m.executors : {};
  const d = DEFAULTS.models.executors;
  return {
    worker: isExecutorChoice(ex.worker) ? ex.worker : d.worker,
    lens: isExecutorChoice(ex.lens) ? ex.lens : d.lens,
    worker_permission: ex.worker_permission === "strict" || ex.worker_permission === "workspace-auto" ? ex.worker_permission : d.worker_permission,
  };
}
export function localLensConf(): LocalLensConf {
  const m = isObj(cached("models.yaml")) ? (cached("models.yaml") as ModelsConf) : undefined;
  const ll = isObj(m?.local_lens) ? m.local_lens : {};
  const d = DEFAULTS.models.local_lens;
  return {
    enabled: ll.enabled === true,
    base_url: typeof ll.base_url === "string" ? ll.base_url.trim() : d.base_url,
    model: typeof ll.model === "string" ? ll.model.trim() : d.model,
  };
}
export function tierConf(t: Tier): TierConf {
  const tiers = modelsConf().tiers ?? {};
  const c = tiers[t] ?? (t === "bulk" ? tiers.light : undefined);
  if (!c) throw new Error(`tier ${t} not configured in models.yaml`);
  return c;
}

/** R7 alert lines (nothing is refused when one is reached). */
export function alertLines() {
  const m = isObj(cached("models.yaml")) ? (cached("models.yaml") as ModelsConf) : undefined;
  const g = obj("gate.yaml");
  // Y11: daily_budget_usd folds into budgets.daily_cost; when both are set the smaller line wins
  const costs = [m?.budgets?.daily_cost, g.daily_budget_usd].filter((x): x is number => typeof x === "number" && x > 0);
  const perTier: Partial<Record<Tier, number>> = {};
  for (const t of [...TIERS, "bulk" as const]) {
    const v = m?.tiers?.[t]?.daily_alert;
    if (typeof v === "number") perTier[t] = v;
  }
  // Y11: expert_daily_limit is still read, as tiers.expert.daily_alert; then the old default 20
  perTier.expert ??= num(g.expert_daily_limit, DEFAULTS.models.expert_daily_alert);
  return {
    daily_cost: costs.length ? Math.min(...costs) : undefined,
    run_output_tokens: num(m?.budgets?.run_output_tokens, DEFAULTS.models.run_output_tokens),
    tier_daily: perTier,
  };
}

export interface JobSpec { every: "day" | "week" | "month"; at: string; weekday?: number; day?: number; do: string; lane?: string; text?: string; quota?: boolean; urgent?: boolean; retry_hours?: number; enabled?: boolean; check?: string; [k: string]: unknown }
/** jobs.yaml; `enabled: false` = as if the line weren't there. improve's old `min_days` is ignored (Y11). */
export function jobsConf(): Record<string, JobSpec> {
  const j = obj("jobs.yaml");
  return Object.fromEntries(Object.entries(j).filter(([, v]) => isObj(v) && v.enabled !== false)) as Record<string, JobSpec>;
}
/** dream's knobs live on its job line (§读1.3) */
export function dreamConf() {
  const j: Obj = Object.values(jobsConf()).find((x) => x.do === "dream") ?? {};
  const d = DEFAULTS.dream;
  return { max_delete: num(j.max_delete, d.max_delete), max_add: num(j.max_add, d.max_add), archive_days: num(j.archive_days, d.archive_days) };
}

/** self.yaml measure (§寸8). Old top-level fade_days / see_off_after / restore_after still count; measure.* wins. */
export function measureConf() {
  const s = obj("self.yaml"), m: Obj = isObj(s.measure) ? s.measure : {}, d = DEFAULTS.measure;
  const pick = (k: keyof typeof d) => num(m[k], num(s[k], d[k] as number));
  return {
    fade_days: pick("fade_days"), see_off_after: pick("see_off_after"), restore_after: pick("restore_after"),
    settle: { ...d.settle, ...(isObj(m.settle) ? m.settle : {}) } as typeof d.settle,
    ease_flip: num(m.ease_flip, d.ease_flip), infer_min_convs: num(m.infer_min_convs, d.infer_min_convs),
    dismiss_window: num(m.dismiss_window, d.dismiss_window), breaker: num(m.breaker, d.breaker),
    stuck_minutes: num(m.stuck_minutes, d.stuck_minutes), tidy_wait_minutes: num(m.tidy_wait_minutes, d.tidy_wait_minutes),
  };
}
/** self.yaml's birth block, lens switches, and explicit cloud deep-read opt-in (lens/lens.ts & lens/runner.ts) */
export const selfLensConf = (): {
  birth: unknown;
  lenses: Record<string, { enabled?: boolean; profile?: { cast?: string; notes?: string } }>;
  anonymized_cloud_deep_read: boolean;
} => {
  const s = obj("self.yaml");
  return {
    birth: s.birth ?? null,
    lenses: isObj(s.lenses) ? (s.lenses as Record<string, { enabled?: boolean }>) : {},
    anonymized_cloud_deep_read: s.anonymized_cloud_deep_read === true,
  };
};
export const selfMonth = (): "gregorian" | "solar_term" => (obj("self.yaml").month === "solar_term" ? "solar_term" : "gregorian");

export function consoleConf() {
  const c = obj("console.yaml");
  return {
    relay: {
      enabled: c.relay?.enabled === true, url: typeof c.relay?.url === "string" ? (c.relay.url as string) : undefined,
      // S7-M2: the second (remote) relay; off unless its own switch is on, whatever the main one says
      remote: { enabled: c.relay?.remote?.enabled === true, url: typeof c.relay?.remote?.url === "string" ? (c.relay.remote.url as string) : undefined },
    },
    mcp_open: c.mcp_open === true,
    mcp_local: c.mcp_local === true,
    fcm: { enabled: c.fcm?.enabled === true },
  };
}

export function channelsConf() {
  const c = obj("channels.yaml"), f: Obj = isObj(c.feishu) ? c.feishu : {};
  return {
    outlets: { ...DEFAULTS.channels.outlets, ...(isObj(c.outlets) ? c.outlets : {}) } as Record<string, string[]>,
    feishu: {
      admin_chat: f.admin_chat as string | undefined, workbench_chat: f.workbench_chat as string | undefined, mode: (f.mode === "shadow" ? "shadow" : "live") as "live" | "shadow",
      // #94: the workbench is a group only I am in → its topics see personal things like my DM (turn.ts seesPersonal)
      workbench_private: f.workbench_private === true,
      // S7-M3: the 「在 App 里打开」 button on urgent cards (cards.ts appButton); a new way in, so off by default
      app_links: f.app_links === true,
    },
  };
}

export function backupConf() {
  const b = obj("backup.yaml");
  return { recipient: typeof b.recipient === "string" ? (b.recipient as string) : undefined, to_nodes: Array.isArray(b.to_nodes) ? (b.to_nodes as string[]) : [] };
}

export interface SourceSpec { id: string; kind: string; every?: string; domain?: "work" | "personal"; enabled?: boolean; env?: string[]; [k: string]: unknown }
export type ReactionAckLevel = "reply" | "decide";
export interface ReactionAckConf { enabled: boolean; emojis: string[]; levels: ReactionAckLevel[] }
export interface FeishuDraftConf { group: boolean; dm: boolean }
export function sourcesConf() {
  const s = obj("sources.yaml"), x: Obj = isObj(s.exclude) ? s.exclude : {};
  const f: Obj = isObj(s.feishu) ? s.feishu : {};
  const dr: Obj = isObj(f.draft) ? f.draft : {};
  const dd = DEFAULTS.sources.feishu.draft;
  const ra: Obj = isObj(f.reaction_ack) ? f.reaction_ack : {};
  const d = DEFAULTS.sources.feishu.reaction_ack;
  const list = (v: unknown) => (Array.isArray(v) ? (v as string[]) : []);
  const emojis = Array.isArray(ra.emojis)
    ? ra.emojis.filter((v): v is string => typeof v === "string").map((v) => v.trim()).filter(Boolean)
    : [...d.emojis];
  const levels = Array.isArray(ra.levels)
    ? [...new Set(ra.levels.filter((v): v is ReactionAckLevel => v === "reply" || v === "decide"))]
    : [...d.levels];
  return {
    feishu: {
      dm: f.dm === true,
      draft: {
        group: typeof dr.group === "boolean" ? dr.group : dd.group,
        dm: typeof dr.dm === "boolean" ? dr.dm : dd.dm,
      } as FeishuDraftConf,
      reaction_ack: {
        enabled: typeof ra.enabled === "boolean" ? ra.enabled : d.enabled,
        emojis,
        levels,
      } as ReactionAckConf,
    },
    sources: (Array.isArray(s.sources) ? s.sources : []).filter((v: Obj) => v?.id && v?.kind) as SourceSpec[],
    exclude: { chats: list(x.chats), persons: list(x.persons), mails: list(x.mails) },
  };
}

export type Activation = "always" | "when_mentioned" | "digest" | "disabled";
export const groupsConf = () => obj("groups.yaml") as { reviewed?: boolean; default?: Activation; groups?: Record<string, { name?: string; activation?: Activation; reply?: string }> };
export const reposConf = () => obj("repos.yaml") as Record<string, { url: string; branch?: string }>;
export const peopleConf = () => obj("people.yaml") as { owner?: { name?: string; ids?: { feishu?: string; wechat?: string } }; [slug: string]: unknown };

export type McpGroup = (typeof MCP_GROUPS)[number];
export type McpTransport = (typeof MCP_TRANSPORTS)[number];
export type McpEngine = (typeof MCP_ENGINES)[number];
export type McpConflictPolicy = (typeof MCP_CONFLICT_POLICIES)[number];

export interface McpServerSpec {
  id: string;
  enabled: boolean;
  group: McpGroup;
  transport: McpTransport;
  command?: string;
  args?: string[];
  env?: Record<string, string>;
  url?: string;
  headers?: Record<string, string>;
  bearer_secret?: string;
  secret_env?: string[];
  secret_env_map?: Record<string, string>;
  host_env_refs?: string[];
  write_capable: boolean;
  allow_in_jobs: boolean;
  engines?: McpEngine[];
  estimated_tools: number;
}

export interface McpConf {
  inject_untread: boolean;
  conflict_policy: McpConflictPolicy;
  soft_tool_limit: number;
  servers: McpServerSpec[];
}

const isMcpGroup = (v: unknown): v is McpGroup => typeof v === "string" && (MCP_GROUPS as readonly string[]).includes(v);
const isMcpEngine = (v: unknown): v is McpEngine => typeof v === "string" && (MCP_ENGINES as readonly string[]).includes(v);
const strRecord = (v: unknown): Record<string, string> | undefined => {
  if (!isObj(v)) return undefined;
  const out: Record<string, string> = {};
  for (const [k, val] of Object.entries(v)) {
    if (typeof val === "string") out[k] = val;
  }
  return Object.keys(out).length ? out : undefined;
};

/** #145: single-source-of-truth external MCP registry (`mcp.yaml`). Missing file safely returns defaults. */
export function mcpConf(): McpConf {
  const m = obj("mcp.yaml");
  const d = DEFAULTS.mcp;
  const rawServers = Array.isArray(m.servers) ? m.servers : [];
  const servers: McpServerSpec[] = [];
  for (const raw of rawServers) {
    if (!isObj(raw) || typeof raw.id !== "string" || !raw.id) continue;
    const transport: McpTransport = raw.transport === "http" ? "http" : "stdio";
    const args = Array.isArray(raw.args) ? raw.args.filter((x): x is string => typeof x === "string") : undefined;
    const secret_env = Array.isArray(raw.secret_env) ? raw.secret_env.filter((x): x is string => typeof x === "string") : undefined;
    const host_env_refs = Array.isArray(raw.host_env_refs) ? raw.host_env_refs.filter((x): x is string => typeof x === "string") : undefined;
    const engines = Array.isArray(raw.engines) ? raw.engines.filter(isMcpEngine) : undefined;
    const env = strRecord(raw.env);
    const headers = strRecord(raw.headers);
    const secret_env_map = strRecord(raw.secret_env_map);
    servers.push({
      id: raw.id,
      enabled: raw.enabled !== false,
      group: isMcpGroup(raw.group) ? raw.group : "custom",
      transport,
      ...(typeof raw.command === "string" && raw.command ? { command: raw.command } : {}),
      ...(args?.length ? { args } : {}),
      ...(env ? { env } : {}),
      ...(typeof raw.url === "string" && raw.url ? { url: raw.url } : {}),
      ...(headers ? { headers } : {}),
      ...(typeof raw.bearer_secret === "string" && raw.bearer_secret ? { bearer_secret: raw.bearer_secret } : {}),
      ...(secret_env?.length ? { secret_env } : {}),
      ...(secret_env_map ? { secret_env_map } : {}),
      ...(host_env_refs?.length ? { host_env_refs } : {}),
      write_capable: raw.write_capable === true,
      allow_in_jobs: raw.allow_in_jobs === true,
      ...(engines?.length ? { engines } : {}),
      estimated_tools: Math.max(1, Math.round(num(raw.estimated_tools, 8))),
    });
  }
  return {
    inject_untread: typeof m.inject_untread === "boolean" ? m.inject_untread : d.inject_untread,
    conflict_policy: m.conflict_policy === "native" ? "native" : d.conflict_policy,
    soft_tool_limit: Math.max(5, Math.round(num(m.soft_tool_limit, d.soft_tool_limit))),
    servers,
  };
}

export type { SpecialistDomain, SpecialistTier };
export interface SpecialistSpec {
  id: string;
  name: string;
  description: string;
  instructions: string;
  domain: SpecialistDomain;
  readonly: boolean;
  agent?: ExecutorChoice;
  tier?: SpecialistTier;
  mcp_servers: string[];
  enabled: boolean;
}
export interface SpecialistsConf {
  specialists: SpecialistSpec[];
}

const isSpecialistTier = (v: unknown): v is SpecialistTier =>
  typeof v === "string" && (SPECIALIST_TIERS as readonly string[]).includes(v);

/** #189 (PD-05): declarative specialist profiles (`specialists.yaml`). Missing file safely returns empty list. */
export function specialistsConf(): SpecialistsConf {
  const raw = obj("specialists.yaml");
  const list = Array.isArray(raw.specialists) ? raw.specialists : [];
  const specialists: SpecialistSpec[] = [];
  const seen = new Set<string>();
  for (const item of list) {
    if (!isObj(item)) continue;
    const id = typeof item.id === "string" ? item.id.trim() : "";
    const name = typeof item.name === "string" ? item.name.trim() : "";
    const description = typeof item.description === "string" ? item.description.trim() : "";
    const instructions = typeof item.instructions === "string" ? item.instructions.trim() : "";
    if (!id || !SPECIALIST_ID_RE.test(id) || seen.has(id.toLowerCase()) || !name || !description || !instructions) continue;
    seen.add(id.toLowerCase());
    const mcpServers = Array.isArray(item.mcp_servers)
      ? [...new Set(item.mcp_servers.filter((x): x is string => typeof x === "string").map((s) => s.trim()).filter(Boolean))]
      : [];
    specialists.push({
      id,
      name,
      description,
      instructions,
      domain: item.domain === "personal" ? "personal" : "work",
      readonly: item.readonly !== false,
      ...(isExecutorChoice(item.agent) ? { agent: item.agent } : {}),
      ...(isSpecialistTier(item.tier) ? { tier: item.tier } : {}),
      mcp_servers: mcpServers,
      enabled: item.enabled !== false,
    });
  }
  return { specialists };
}

export function enabledSpecialists(): SpecialistSpec[] {
  return specialistsConf().specialists.filter((s) => s.enabled);
}

export function specialistById(id: string): SpecialistSpec | undefined {
  const want = id.trim().toLowerCase();
  if (!want) return undefined;
  return specialistsConf().specialists.find((s) => s.id.toLowerCase() === want);
}
