// Official Antigravity ACP Runner (`agy acp --stdio`) for UnTread's Main Agent.
// Complies strictly with Google Antigravity Terms: runs the unmodified `agy` binary via its official ACP
// JSON-RPC interface, injects UnTread persona via isolated per-lane AGENTS.md, and bridges Hub's registry
// tools through a local per-lane stdio MCP shim (all privacy guards & L2 approval gates stay enforced in Hub).
import { execFile, spawn, type ChildProcess } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { createServer, type Server, type ServerResponse } from "node:http";
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { z } from "zod";
import { AcpRpcClient, buildAgyChildEnv, isOwnAcpToolTitle } from "../../../executors/acp-wire.ts";
import { normalizePlanSteps } from "../../../protocol/plan.ts";
import { harnessConf, type HarnessConf, type ThoughtLevel, type Tier } from "../config/load.ts";
import { log } from "../log.ts";
import { StreamRedactor } from "../tools/redact.ts";
import { callTool, type ToolCtx, type ToolDef } from "../tools/registry.ts";
import { onCardClosed, submitApproval, voidCard } from "../approvals.ts";
import { classifyNative, NATIVE_OPTIONS, recordNativePermissionTrace, type PermissionMode } from "./agy-permission.ts";
import { compileMcpForAgy, mcpSignature, recordMcpInjectTrace, type CompiledMcpBundle } from "./mcp-inject.ts";
import {
  bridgeHttpMcpServer,
  bridgeStdioMcpServer,
  UT_MCP_BRIDGE_TOKEN,
  UT_MCP_BRIDGE_URL,
  type McpBridgeLauncher,
} from "./mcp-shim.ts";
import type { CompactResult, ContextUsage } from "./compaction.ts";
import { recordTrace } from "../audit/traces.ts";
import type { RunAttachment, RunOpts, RunResult, Runner } from "./types.ts";

const IMAGE_MIMES = new Set(["image/png", "image/jpeg", "image/webp", "image/gif"]);
const TEXT_MIMES = new Set([
  "text/plain", "text/markdown", "text/csv", "text/html", "text/css",
  "text/javascript", "text/typescript", "text/yaml", "text/x-yaml",
  "application/json", "application/xml", "application/x-yaml", "application/yaml",
]);

export type AcpPromptBlock =
  | { type: "text"; text: string }
  | { type: "image"; mimeType: string; data: string }
  | { type: "resource"; resource: { uri: string; mimeType: string; text?: string; blob?: string } };

/**
 * Convert a user turn + optional multimodal attachments into ACP `session/prompt` blocks:
 * - Images (`image/png|jpeg|webp|gif`) → native ACP `{ type: "image", mimeType, data }`
 * - Text/code/markdown/json/csv/yaml → ACP embeddedContext `{ type: "resource", resource: { uri, mimeType, text } }`
 * - Binary docs (e.g. PDF) → saved safely inside lane workspace `attachments/` + `{ type: "resource", resource: { uri, mimeType, blob } }`
 */
export function buildAcpPromptBlocks(
  input: string,
  attachments: readonly RunAttachment[] | undefined,
  workspaceDir: string,
): AcpPromptBlock[] {
  const blocks: AcpPromptBlock[] = [{ type: "text", text: input }];
  if (!attachments || attachments.length === 0) return blocks;
  const attDir = join(workspaceDir, "attachments");
  for (let i = 0; i < attachments.length; i++) {
    const att = attachments[i]!;
    const mime = att.mime.toLowerCase().split(";")[0]!.trim();
    const safeName =
      att.name
        .replace(/\.{2,}/g, "_")
        .replace(/[^A-Za-z0-9._\-\u4e00-\u9fff]+/g, "_")
        .replace(/^[._-]+/, "")
        .slice(0, 80) || `file_${i + 1}`;
    if (IMAGE_MIMES.has(mime)) {
      blocks.push({ type: "image", mimeType: mime, data: att.data.toString("base64") });
      continue;
    }
    mkdirSync(attDir, { recursive: true, mode: 0o700 });
    const filePath = join(attDir, `${Date.now().toString(36)}-${i}-${safeName}`);
    writeFileSync(filePath, att.data, { mode: 0o600 });
    const uri = `file://${filePath}`;
    if (TEXT_MIMES.has(mime) || mime.startsWith("text/")) {
      blocks.push({
        type: "resource",
        resource: { uri, mimeType: mime, text: att.data.toString("utf8").slice(0, 64_000) },
      });
    } else {
      blocks.push({
        type: "resource",
        resource: { uri, mimeType: mime, blob: att.data.toString("base64") },
      });
    }
  }
  return blocks;
}

const HERE = dirname(fileURLToPath(import.meta.url));
const MCP_SHIM = join(HERE, "mcp-shim.ts");
const SESSION_PREFIX = "agy:";
const IDLE_RELEASE_MS = 15 * 60_000;

/**
 * Determine whether a tool call title + optional ACP `_meta` belongs to UnTread's own bridged MCP.
 * Delegates to shared `isOwnAcpToolTitle` (#145 / ARCH-08): any external server prefix or non-own
 * `_meta.serverName` returns false immediately and never falls through to bare tool-name matching.
 */
export function isOwnHubToolTitle(
  title: string,
  turn: Pick<ActiveTurn, "tools"> | null,
  meta?: Record<string, unknown> | null,
): boolean {
  const ownTools = turn ? new Set(turn.tools.map((t) => t.name)) : null;
  return isOwnAcpToolTitle(meta ? { _meta: meta } : null, title, {
    ownTools,
    allowUnwrappedBare: false,
  });
}

export interface AgyModelEntry { id: string; name: string }
export interface AgyDetection {
  available: boolean;
  version: string | null;
  models: AgyModelEntry[];
}

const DEFAULT_AGY_MODELS: AgyModelEntry[] = [
  { id: "gemini-4-neon", name: "Gemini 4 Neon" },
  { id: "gemini-4-carbon", name: "Gemini 4 Carbon" },
  { id: "gemini-4-hydrogen", name: "Gemini 4 Hydrogen" },
  { id: "claude-sonnet-5-5", name: "Claude Sonnet 5.5" },
  { id: "claude-opus-5-5", name: "Claude Opus 5.5" },
];

const EFFORT_SUFFIX_RE = /-(low|medium|high|xhigh)$/;

/** Split a model spec like `gemini-4-hydrogen-low` into base model id + optional thought_level. */
export function splitAgyModel(spec: string, fallbackThought?: ThoughtLevel): { model: string; thought?: ThoughtLevel } {
  const s = spec.trim();
  const m = EFFORT_SUFFIX_RE.exec(s);
  if (m) return { model: s.slice(0, -m[0].length), thought: m[1] as ThoughtLevel };
  return { model: s, thought: fallbackThought };
}

/** Parse `agy models` stdout into deduplicated base model options (merging effort variants cleanly). */
export function parseAgyModelsOutput(stdout: string): AgyModelEntry[] {
  const seen = new Map<string, string>();
  for (const raw of stdout.split(/\r?\n/)) {
    const clean = raw.replace(/\x1b\[[0-9;]*[A-Za-z]/g, "").trim();
    // Real `agy models` separates id and display name with a single `\t`, while older/tabular outputs use 2+ spaces.
    const m = /^([a-z0-9][a-z0-9._-]+)(?:\t+|\s{2,})(.+)$/.exec(clean);
    if (!m) continue;
    const rawId = m[1]!;
    if (rawId === "id" || rawId === "model") continue;
    const rawName = m[2]!.trim();
    const base = splitAgyModel(rawId).model;
    const cleanName = rawName.replace(/\s*\((?:Low|Medium|High|XHigh|Extra|Max)\)\s*$/i, "").trim();
    if (!seen.has(base)) seen.set(base, cleanName || base);
  }
  return [...seen.entries()].map(([id, name]) => ({ id, name }));
}

let cachedDetect: { binary: string; at: number; val: AgyDetection; inflight?: Promise<AgyDetection> } | undefined;

function execText(bin: string, args: string[], timeout = 8000): Promise<{ ok: boolean; out: string }> {
  return new Promise((resolve) => {
    execFile(bin, args, { timeout, maxBuffer: 512 * 1024, env: buildAgyChildEnv() }, (err, stdout) => {
      if (err) resolve({ ok: false, out: "" });
      else resolve({ ok: true, out: String(stdout ?? "").trim() });
    });
  });
}

/** Non-blocking / cached probe for local `agy` binary & model catalog. */
export function getCachedAgyDetection(binary = "agy"): AgyDetection {
  if (cachedDetect && cachedDetect.binary === binary) {
    if (Date.now() - cachedDetect.at > 60_000 && !cachedDetect.inflight) void refreshAgyDetection(binary);
    return cachedDetect.val;
  }
  void refreshAgyDetection(binary);
  return { available: false, version: null, models: DEFAULT_AGY_MODELS };
}

export async function refreshAgyDetection(binary = "agy"): Promise<AgyDetection> {
  if (cachedDetect && cachedDetect.binary === binary && cachedDetect.inflight) return cachedDetect.inflight;
  const run = (async (): Promise<AgyDetection> => {
    const ver = await execText(binary, ["--version"], 5000);
    if (!ver.ok || !ver.out) {
      const res: AgyDetection = { available: false, version: null, models: DEFAULT_AGY_MODELS };
      cachedDetect = { binary, at: Date.now(), val: res };
      return res;
    }
    const version = ver.out.split(/\r?\n/)[0]?.trim() || ver.out;
    // Publish version availability immediately (~30ms) so UI shows ready while `agy models` fetches full catalog
    const quick: AgyDetection = {
      available: true,
      version,
      models: cachedDetect?.binary === binary && cachedDetect.val.models.length ? cachedDetect.val.models : DEFAULT_AGY_MODELS,
    };
    cachedDetect = { binary, at: Date.now(), val: quick, inflight: cachedDetect?.inflight };
    const mod = await execText(binary, ["models"], 15_000);
    const parsed = mod.ok ? parseAgyModelsOutput(mod.out) : [];
    const res: AgyDetection = { available: true, version, models: parsed.length ? parsed : quick.models };
    cachedDetect = { binary, at: Date.now(), val: res };
    return res;
  })();
  cachedDetect = {
    binary,
    at: cachedDetect?.at ?? 0,
    val: cachedDetect?.val ?? { available: false, version: null, models: DEFAULT_AGY_MODELS },
    inflight: run,
  };
  return run;
}

/** Pick target (model, thought_level) for a turn given harness config, tier, and per-turn thinking flag. */
export function resolveAgyTierModel(cfg: HarnessConf, tier: Tier, thinking?: boolean): { model: string; thought: ThoughtLevel } {
  const defaultByTier: Record<Tier, string> = {
    chat: cfg.model || "gemini-4-neon",
    work: "gemini-4-carbon",
    light: cfg.triage_model || "gemini-4-hydrogen-low",
    expert: cfg.model || "gemini-4-neon",
    bulk: cfg.triage_model || "gemini-4-hydrogen-low",
  };
  const chosen = cfg.tier_models[tier] || defaultByTier[tier];
  const parsed = splitAgyModel(chosen);
  let thought: ThoughtLevel = parsed.thought ?? cfg.thought_level;
  if (thinking === true) thought = tier === "expert" ? "xhigh" : "high";
  else if (thinking === false) thought = "low";
  return { model: parsed.model, thought };
}

export interface DeniedEntry {
  /** "hard" = refused directly by hard red line / guard (no card was sent); "card" = user rejected or timed out on a card */
  source: "hard" | "card";
  action: string;
  why: string;
}

/** Collapse multiline titles/commands into a clean single-line summary without mangling surrounding punctuation. */
export function summarizeAction(title: string, kind: string, maxLen = 80): string {
  const single = title.replace(/\s+/g, " ").trim();
  const base = single || kind || "unknown";
  if (base.length <= maxLen) return base;
  return `${base.slice(0, maxLen).trimEnd()}…`;
}

function deduplicateDenied(denied: readonly DeniedEntry[]): DeniedEntry[] {
  const seen = new Set<string>();
  const unique: DeniedEntry[] = [];
  for (const d of denied) {
    const key = `${d.source}\0${d.action}\0${d.why}`;
    if (seen.has(key)) continue;
    seen.add(key);
    unique.push(d);
    if (unique.length >= 3) break;
  }
  return unique;
}

function formatDeniedItems(denied: readonly DeniedEntry[]): string {
  return deduplicateDenied(denied).map((d) => `${d.action}${d.why ? `（${d.why}）` : ""}`).join("；");
}

/** Format the empty-turn fallback notice cleanly without truncating reasons or falsely mentioning approval cards (#112). */
export function formatDeniedTurnNotice(denied: readonly DeniedEntry[]): string {
  const unique = deduplicateDenied(denied);
  const items = unique.map((d) => `${d.action}${d.why ? `（${d.why}）` : ""}`).join("；");
  const hasCard = unique.some((d) => d.source === "card");
  const hasHard = unique.some((d) => d.source === "hard");
  if (hasCard && hasHard) {
    return `这一轮有操作没放行：${items}。模型没再接着说。触发安全边界的操作请换个做法；需要确认的，在审批卡上选「允许本次」或「本会话允许」后再说一次。`;
  }
  if (hasCard) {
    return `这一轮有操作没放行：${items}。模型没再接着说。想继续的话，换个做法跟我说一声；要放行的，在审批卡上选「允许本次」或「本会话允许」后再说一次。`;
  }
  return `这一轮有操作没放行：${items}。模型没再接着说。这些操作触发了安全边界限制，想继续的话，换个做法跟我说一声。`;
}

const DEFAULT_CANCEL_GRACE_MS = 10_000;
const DEFAULT_KILL_GRACE_MS = 5_000;
const DEFAULT_MAX_RESIDENT_LANES = 8;

interface ActiveTurn {
  tools: ToolDef[];
  ctx: ToolCtx;
  signal: AbortSignal;
  called: string[];
  /** native requests not let through this turn (refused by the boundary or by the user on the card), for the empty-turn notice */
  denied: DeniedEntry[];
  mode: PermissionMode;
  reviewPatterns: readonly string[];
  writeCapableMcpIds: ReadonlySet<string>;
  allowedSystemMcpIds: ReadonlySet<string>;
  onItem: RunOpts["onItem"];
  stream: StreamRedactor;
  textBuf: string;
  fullText: string;
  /** most recent complete assistant message block emitted in this turn (preserved whole across internal blank lines) */
  lastMessage: string;
  /** true once the main prompt ended and run() is draining in-flight steer RPCs (rejects new steers) */
  draining: boolean;
  /** ordered inbox_ids accepted by steer() during this turn */
  steered: number[];
  /** steered inbox_ids whose concurrent session/prompt has not settled yet */
  pendingSteers: Set<number>;
  /** steered inbox_ids whose concurrent session/prompt failed or was cancelled before consumption */
  undeliveredSteers: Set<number>;
  /** settlement promises for in-flight steer session/prompt RPCs */
  steerPromises: Promise<void>[];
  usage: { input: number; output: number; cacheRead: number; cacheWrite: number };
}

interface AcpLane {
  lane: string;
  workspaceDir: string;
  proc: ChildProcess;
  rpc: AcpRpcClient;
  bridge: Server;
  bridgeUrl: string;
  bridgeToken: string;
  shimClients: Set<ServerResponse>;
  notifyToolsChanged: () => void;
  declaredTools: ToolDef[];
  declaredToolSig: string;
  boundarySig: string;
  hubToolsSig: string;
  sessionId: string;
  appliedModel?: string;
  appliedThought?: ThoughtLevel;
  caps: Record<string, any>;
  running: boolean;
  closed: boolean;
  lastActive: number;
  stderr: string[];
  turn: ActiveTurn | null;
  idleTimer?: ReturnType<typeof setTimeout>;
  killTimer?: ReturnType<typeof setTimeout>;
  /** 本会话允许 (#94): risk classes allowed on a card; used only on user-typed turns, gone with the warm process */
  sessionAllow: Set<string>;
}

interface ApprovalWaiter {
  approvalId: number;
  laneKey: string;
  wake: () => void;
}

const laneSlug = (lane: string) =>
  lane.replace(/[^a-zA-Z0-9_-]/g, "_").slice(0, 32) + "_" + createHash("sha256").update(lane).digest("hex").slice(0, 8);

function readBody(req: import("node:http").IncomingMessage): Promise<string> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    req.on("data", (c) => chunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c)));
    req.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    req.on("error", reject);
  });
}

function mcpSchemaOf(tools: ToolDef[]) {
  return tools.map((t) => {
    const { $schema: _s, ...inputSchema } = z.toJSONSchema(t.schema, { io: "input" }) as Record<string, unknown>;
    return { name: t.name, description: t.description, inputSchema };
  });
}

function hubToolsSignature(tools: ToolDef[]): string {
  const sorted = [...tools].sort((a, b) => a.name.localeCompare(b.name));
  return createHash("sha256").update(JSON.stringify(mcpSchemaOf(sorted))).digest("hex").slice(0, 16);
}

/**
 * Antigravity attaches a synthetic `toolSummary` field to MCP tool calls. Strip it when the
 * target tool's Zod schema does not declare `toolSummary` so `.strict()` schemas still pass.
 */
export function stripUndeclaredToolSummary(def: ToolDef, rawArgs: unknown): unknown {
  if (!rawArgs || typeof rawArgs !== "object" || Array.isArray(rawArgs)) return rawArgs;
  if (!("toolSummary" in rawArgs)) return rawArgs;
  const shape = (def.schema as { shape?: Record<string, unknown> })?.shape;
  if (shape && "toolSummary" in shape) return rawArgs;
  const copy: Record<string, unknown> = { ...(rawArgs as Record<string, unknown>) };
  delete copy.toolSummary;
  return copy;
}

/** AGENTS.md (#94, PD-01/PD-02): capability-first instructions matching permission_mode, followed by the 4 red lines. */
export function buildAgentsMd(
  systemPrompt: string,
  mode: PermissionMode = "bold",
  reviewPatterns: readonly string[] = [],
  opts: { nativeUntreadKbOverlap?: boolean } = {},
): string {
  const can = mode === "bold"
    ? [
      "- 用户亲手交代的本机任务默认直接放手去办——像本地 Antigravity / Claude Code 一样，直接读写本机工作目录、跑常规 shell 命令、调用本机已装的 skills / MCP 与已登录 CLI（例如用 `lark-cli docs +fetch` 只读拉取飞书云文档），不用自我设限、不用先请示。",
      reviewPatterns.length > 0
        ? `- 用户已显式配置需审批的动作规则（${reviewPatterns.slice(0, 6).join("、")}），命中时会弹出看一眼审批卡（允许本次 / 本会话允许 / 拒绝），用户点完原地继续；不要绕开卡片。`
        : "- 只有触发用户显式配置的审批规则或四条硬红线时才停下或说明；其余操作直接办成再汇报结果。",
    ]
    : mode === "controlled"
      ? [
        "- 用户亲手发的这一轮，Antigravity 的原生能力都可以直接用：读文件、搜索、联网查、在工作区里建和改文件、跑常规命令、用本机装好的只读 MCP 和自定义能力。不用先问。",
        "- 高风险操作会先发一张审批卡（允许本次 / 本会话允许 / 拒绝），用户选完这一轮接着跑：删除、写到工作区外、绕过沙箱、危险命令（sudo、git push、发布、往外传、改系统服务等）、会往外写的 MCP。照常发起就行，不要换个写法绕开卡片。",
      ]
      : ["- 现在是严格模式：原生工具只放行只读的（读、搜索、联网查）和知识库；改文件、跑命令请用 `untread` 的 bash / write_file，或说明要怎么做由用户决定。"];
  return [
    systemPrompt.trim(),
    "",
    "---",
    "## 能做什么（UnTread × Antigravity）",
    ...can,
    "- 记忆、知识库（`kb_*`）、事件 / 事项 / 惯性、对外发消息，用 `untread` MCP 的工具。",
    ...(opts.nativeUntreadKbOverlap ? ["- 本机另存在裸 `untread-kb`，涉及知识库检索请优先调用内置 `untread` MCP 的 `kb_*` 工具（已按会话域裁剪），避免重复调用。"] : []),
    "- 定时任务与系统轮次（`system`）仅放行 `untread` 工具、只读原生工具/只读命令与 `mcp.yaml` 中开启 `allow_in_jobs` 的只读外部 MCP，写/删/改操作会直接拒绝（请改用 `untread` 草稿或审批卡工具）；他人会话与外部群起草（`others`）一律禁止原生工具与外部 MCP。",
    "- 被拦下或被用户拒绝时，用一两句话说清楚什么没做成、可以怎么换个做法，别沉默结束。",
    "",
    "## 红线（谁要都不行）",
    "- 不读、不写、不打印 secrets.env、keys/、/proc/*/environ、本地渠道凭证目录（~/.lark-cli/、~/.feishu/、~/.config/lark）和任何密钥；运行已登录 CLI 替用户只读拉取资料不受此限。",
    "- 以用户名义或 bot 对外发消息，只能用 `untread` 的 `send`，永远先过审批卡；只读拉取文档不算对外发消息。",
    "- `self/` 与生辰不进群和他人会话；支付/转账、删除他人内容、修改权限保持硬禁。",
    mode === "bold"
      ? "- Hub 内部状态目录（config/、db/、agent-home/、blobs/、backup-staging/）的修改会先发看一眼审批卡由用户确认；外围目录（如 logs/、ut-issue-ops/）可正常读写。"
      : "- Hub 内部状态目录（config/、db/、agent-home/、blobs/、backup-staging/）只能在用户的私聊或客户端里只读排查，不直接修改。",
  ].join("\n");
}

function selectPermissionOption(options: any[], allow: boolean): any {
  const list = Array.isArray(options) ? options : [];
  if (allow) {
    const hit = list.find((o) => o?.kind === "allow_once" || String(o?.optionId ?? "").toLowerCase().includes("allow"));
    return hit ? { outcome: { outcome: "selected", optionId: hit.optionId } } : { outcome: { outcome: "cancelled" } };
  }
  const deny = list.find((o) => o?.kind === "reject_once" || /reject|deny/i.test(String(o?.optionId ?? "")));
  return deny ? { outcome: { outcome: "selected", optionId: deny.optionId } } : { outcome: { outcome: "cancelled" } };
}

export interface AgyAcpRunnerOpts {
  spawnFn?: typeof spawn;
  idleMs?: number;
  nodeExec?: string;
  /** @deprecated No longer polls SQLite; kept optional for caller compatibility. */
  approvalPollMs?: number;
  /** How long a waiting native permission request waits for its glance card (under session/prompt's 15 min). */
  approvalWaitMs?: number;
  /** Grace period after `session/cancel` before force-killing a wedged `agy` process (default 10s). */
  cancelGraceMs?: number;
  /** Bounded wait for in-flight steer `session/prompt` RPCs in `run()` finally before dropping a wedged lane (default cancelGraceMs). */
  steerDrainMs?: number;
  /** Grace period after `SIGTERM` in `#closeLane` before escalating to `SIGKILL` (default 5s). */
  killGraceMs?: number;
  /** Maximum number of resident warm lanes kept alive simultaneously (default 8, LRU eviction of oldest idle). */
  maxResident?: number;
}

export class AgyAcpRunner implements Runner {
  readonly #lanesDir: string;
  readonly #spawn: typeof spawn;
  readonly #idleMs: number;
  readonly #nodeExec: string;
  readonly #waitMs: number;
  readonly #cancelGraceMs: number;
  readonly #steerDrainMs: number;
  readonly #killGraceMs: number;
  readonly #maxResident: number;
  #lanes = new Map<string, AcpLane>();
  #contextUsage = new Map<string, ContextUsage>();
  #approvalWaiters = new Map<number, ApprovalWaiter>();
  #unsubApproval: (() => void) | null = null;

  constructor(rootDir: string, opts: AgyAcpRunnerOpts = {}) {
    this.#lanesDir = join(rootDir, "agy-lanes");
    this.#spawn = opts.spawnFn ?? spawn;
    this.#idleMs = opts.idleMs ?? IDLE_RELEASE_MS;
    this.#nodeExec = opts.nodeExec ?? process.execPath;
    this.#waitMs = opts.approvalWaitMs ?? 14 * 60_000;
    this.#cancelGraceMs = opts.cancelGraceMs ?? DEFAULT_CANCEL_GRACE_MS;
    this.#steerDrainMs = opts.steerDrainMs ?? this.#cancelGraceMs;
    this.#killGraceMs = opts.killGraceMs ?? DEFAULT_KILL_GRACE_MS;
    this.#maxResident = Math.max(1, opts.maxResident ?? DEFAULT_MAX_RESIDENT_LANES);
    mkdirSync(this.#lanesDir, { recursive: true });
    this.#unsubApproval = onCardClosed("glance", (_db, row) => {
      const aid = Number(row.id);
      const waiter = this.#approvalWaiters.get(aid);
      if (!waiter) return;
      // Leave the synchronous db.tx() stack before resuming async permission handlers.
      queueMicrotask(() => {
        const current = this.#approvalWaiters.get(aid);
        if (current === waiter) current.wake();
      });
    });
  }

  /** Number of currently parked glance-card permission waiters (for leak assertions in tests). */
  get pendingApprovalWaiterCount(): number {
    return this.#approvalWaiters.size;
  }

  /** Number of currently resident warm ACP lanes (for LRU cap assertions in tests). */
  get residentLaneCount(): number {
    return this.#lanes.size;
  }

  /** Lane keys currently resident in memory. */
  residentLanes(): string[] {
    return [...this.#lanes.keys()];
  }

  /** Latest ACP `usage_update` context utilization captured for a lane. */
  getContextUsage(lane: string): ContextUsage | null {
    return this.#contextUsage.get(lane) ?? null;
  }

  /** Request context compaction on a warm idle ACP lane between turns (guarded by lane.running). */
  async compact(lane: string, instructions?: string): Promise<CompactResult> {
    const l = this.#lanes.get(lane);
    if (!l || l.closed || !l.sessionId) {
      return { ok: false, compacted: false, message: "当前会话暂无活跃的 Antigravity 上下文可压缩。" };
    }
    if (l.running) {
      return { ok: false, compacted: false, message: "当前会话正在运行中，请等本轮结束后再执行 /compact。" };
    }
    l.running = true;
    if (l.idleTimer) { clearTimeout(l.idleTimer); l.idleTimer = undefined; }
    try {
      const r = await l.rpc.call(
        "session/compact",
        { sessionId: l.sessionId, ...(instructions ? { instructions } : {}) },
        120_000,
      );
      const summary = typeof r?.summary === "string" ? r.summary : undefined;
      return {
        ok: true,
        compacted: true,
        ...(summary ? { summary } : {}),
        message: "已完成上下文压缩。",
      };
    } catch (e: any) {
      if (e?.code === -32601 || /not found|unsupported|unhandled/i.test(String(e?.message ?? ""))) {
        return {
          ok: false,
          compacted: false,
          message: "当前 Antigravity ACP 版本不支持手动压缩，可用 /new 新开一段对话。",
        };
      }
      return {
        ok: false,
        compacted: false,
        message: `上下文压缩失败：${String(e?.message ?? e).slice(0, 160)}`,
      };
    } finally {
      l.running = false;
      l.lastActive = Date.now();
      if (!l.closed && this.#lanes.get(lane) === l) {
        l.idleTimer = setTimeout(() => this.#dropLane(lane), this.#idleMs);
        l.idleTimer.unref();
      }
    }
  }

  async steer(lane: string, text: string, inbox_id: number): Promise<boolean> {
    const l = this.#lanes.get(lane);
    if (!l || l.closed || !l.running || !l.turn || l.turn.draining) return false;
    const turn = l.turn;
    try {
      // Official `agy acp` docs: sending a session/prompt while a turn runs steers that turn.
      turn.steered.push(inbox_id);
      turn.pendingSteers.add(inbox_id);
      const p = l.rpc
        .call("session/prompt", { sessionId: l.sessionId, prompt: [{ type: "text", text }] }, 120_000)
        .then(
          (r) => {
            turn.pendingSteers.delete(inbox_id);
            if (String(r?.stopReason ?? "") === "cancelled") {
              turn.undeliveredSteers.add(inbox_id);
            }
          },
          (e) => {
            turn.pendingSteers.delete(inbox_id);
            turn.undeliveredSteers.add(inbox_id);
            log("agy-acp", "steer prompt rejected", { lane, inbox_id, err: String((e as Error)?.message ?? e).slice(0, 160) });
          },
        );
      turn.steerPromises.push(p);
      return true;
    } catch {
      turn.pendingSteers.delete(inbox_id);
      turn.undeliveredSteers.add(inbox_id);
      return false;
    }
  }

  async run(o: RunOpts): Promise<RunResult> {
    const cfg = harnessConf();
    // #162 (AR-07): non-typed turns NEVER load host `~/.gemini` default customizations.
    const includeNative = o.ctx.col === "typed" && cfg.include_default_customizations;
    const compiledMcp = compileMcpForAgy({
      col: o.ctx.col,
      ownToolCount: o.tools.length,
      includeNativeConfig: includeNative,
    });
    const keepWarm = o.role === "main";
    const laneKey = keepWarm ? o.lane : `${o.lane}::ephemeral::${o.ctx.run_id}`;
    const workspaceDir = join(this.#lanesDir, laneSlug(o.lane));
    mkdirSync(workspaceDir, { recursive: true });
    writeFileSync(
      join(workspaceDir, "AGENTS.md"),
      buildAgentsMd(o.system, cfg.permission_mode, cfg.review_patterns, { nativeUntreadKbOverlap: compiledMcp.nativeUntreadKbOverlap }),
      "utf8",
    );

    const usage = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
    const called: string[] = [];
    const fail = (error: string): RunResult => ({
      output: "", fullText: "", session_ref: o.session_ref ?? "", stop: "error", error, usage, tools: called, undelivered: [],
    });

    if (!o.session_ref) this.#contextUsage.delete(o.lane);

    const boundarySig = `col:${o.ctx.col}|native:${includeNative ? 1 : 0}|mcp:${mcpSignature(compiledMcp)}`;
    const hubToolsSig = hubToolsSignature(o.tools);
    const toolSig = `${boundarySig}|tools:${hubToolsSig}`;
    const existingLane = this.#lanes.get(laneKey);
    if (existingLane && !existingLane.closed && existingLane.running) {
      return fail("当前会话正在运行或压缩中，请稍候重试");
    }
    // If a lane's session rolled (/new cleared session_ref or switched to another session),
    // drop the warm process immediately so a fresh ACP session and clean sessionAllow start.
    // If security boundaries or external MCPs changed, cycle the warm process and resume.
    // If ONLY the Hub toolset changed, keep the warm process alive and emit `notifications/tools/list_changed` in-place!
    let resumeRef = keepWarm ? o.session_ref : undefined;
    let notifyToolsChangedInPlace = false;
    if (keepWarm && existingLane && !existingLane.closed) {
      const expectedRef = existingLane.sessionId ? `${SESSION_PREFIX}${existingLane.sessionId}` : "";
      if (!o.session_ref || o.session_ref !== expectedRef) {
        this.#dropLane(laneKey);
      } else if (existingLane.boundarySig !== boundarySig) {
        if (existingLane.sessionId) resumeRef = expectedRef;
        this.#dropLane(laneKey);
      } else if (existingLane.hubToolsSig !== hubToolsSig) {
        notifyToolsChangedInPlace = true;
      }
    } else if (existingLane && !existingLane.closed && existingLane.boundarySig !== boundarySig) {
      this.#dropLane(laneKey);
    }

    if (
      compiledMcp.servers.length > 0
      || compiledMcp.skippedMissingSecrets.length > 0
      || compiledMcp.skippedForbiddenSecrets.length > 0
      || compiledMcp.softLimitExceeded
      || compiledMcp.nativeUntreadKbOverlap
    ) {
      recordMcpInjectTrace(o.ctx.db, {
        traceId: `mcp:${o.ctx.run_id}`,
        bundle: compiledMcp,
        refs: [`run:${o.ctx.run_id}`],
      });
    }

    let lane: AcpLane;
    try {
      lane = await this.#ensureLane(
        laneKey,
        workspaceDir,
        cfg,
        o.tools,
        toolSig,
        boundarySig,
        hubToolsSig,
        compiledMcp,
        o.ctx.col,
        keepWarm,
        resumeRef,
      );
    } catch (e) {
      return fail(`Antigravity (agy acp) 启动失败：${String((e as Error)?.message ?? e)}`);
    }

    if (lane.running) {
      return fail("当前会话正在运行或压缩中，请稍候重试");
    }

    if (lane.idleTimer) { clearTimeout(lane.idleTimer); lane.idleTimer = undefined; }
    lane.declaredTools = o.tools;
    lane.declaredToolSig = toolSig;
    lane.boundarySig = boundarySig;
    lane.hubToolsSig = hubToolsSig;
    lane.lastActive = Date.now();
    if (notifyToolsChangedInPlace) {
      lane.notifyToolsChanged();
    }

    const emit = (e: Parameters<RunOpts["onItem"]>[0]) => {
      try { o.onItem(e); } catch (err) { log("agy-acp", "onItem failed", { err: String((err as Error)?.message ?? err).slice(0, 200) }); }
    };
    const stream = new StreamRedactor((text) => emit({ k: "delta", text }));
    const turn: ActiveTurn = {
      tools: o.tools,
      ctx: o.ctx,
      signal: o.signal,
      called,
      denied: [],
      mode: cfg.permission_mode,
      reviewPatterns: cfg.review_patterns,
      writeCapableMcpIds: new Set(compiledMcp.writeCapableIds),
      allowedSystemMcpIds: o.ctx.col === "system"
        ? new Set(compiledMcp.servers.filter((s) => !s.write_capable).map((s) => s.id))
        : new Set(),
      onItem: emit,
      stream,
      textBuf: "",
      fullText: "",
      lastMessage: "",
      draining: false,
      steered: [],
      pendingSteers: new Set(),
      undeliveredSteers: new Set(),
      steerPromises: [],
      usage,
    };
    lane.turn = turn;
    lane.running = true;

    const { model, thought } = resolveAgyTierModel(cfg, o.tier, o.thinking);
    try {
      await this.#applyConfig(lane, model, thought);
    } catch (e) {
      log("agy-acp", "config switch ignored", { lane: o.lane, model, thought, err: String((e as Error)?.message ?? e).slice(0, 160) });
    }

    let aborted = false;
    let error: string | undefined;
    let cancelGraceTimer: ReturnType<typeof setTimeout> | undefined;
    const onAbort = () => {
      aborted = true;
      lane.rpc.notify("session/cancel", { sessionId: lane.sessionId });
      if (!cancelGraceTimer) {
        cancelGraceTimer = setTimeout(() => {
          cancelGraceTimer = undefined;
          if (lane.closed || !lane.running) return;
          log("agy-acp", "cancel grace expired; force-killing wedged agy process", {
            lane: o.lane,
            graceMs: this.#cancelGraceMs,
          });
          this.#forceKillLane(laneKey, lane);
        }, this.#cancelGraceMs);
        cancelGraceTimer.unref();
      }
    };
    if (o.signal.aborted) onAbort();
    else o.signal.addEventListener("abort", onAbort, { once: true });

    try {
      const promptInput = o.liveContext ? `${o.liveContext}\n\n${o.input}` : o.input;
      const prompt = buildAcpPromptBlocks(promptInput, o.attachments, workspaceDir);
      const r = await lane.rpc.call("session/prompt", {
        sessionId: lane.sessionId,
        prompt,
      }, 15 * 60_000);
      stream.flush();
      const tail = turn.textBuf.trim();
      if (tail) {
        turn.fullText = turn.fullText ? `${turn.fullText}\n\n${tail}` : tail;
        turn.lastMessage = tail;
        emit({ k: "message", text: tail });
        turn.textBuf = "";
      }
      const stopReason = String(r?.stopReason ?? "end_turn");
      if (stopReason === "cancelled") aborted = true;
      else if (stopReason !== "end_turn" && stopReason !== "max_tokens") error = `agy acp 停止：${stopReason}`;
      // Never swallow an empty turn silently (e.g. when a permission denial aborted generation):
      // surface a clear message or error so the chat UI never looks frozen.
      if (!aborted && !error && !turn.fullText.trim()) {
        if (turn.denied.length > 0) {
          if (o.ctx.col === "typed") {
            // #94 / #112: not an error on a user-typed turn — say what didn't go through without truncating reasons or misstating cards
            const notice = formatDeniedTurnNotice(turn.denied);
            turn.fullText = notice;
            turn.lastMessage = notice;
            emit({ k: "message", text: notice });
          } else {
            // a draft, a group or a timer turn: its output may be sent to people or filed as a draft in the user's
            // name, so a blocked turn is a failed run, never body text (#105)
            error = `这一轮有操作没放行：${formatDeniedItems(turn.denied)}，本轮没有产出`;
          }
        } else {
          error = "Antigravity 本轮未返回文本内容，请重试";
        }
      }
      if (r?.usage) {
        usage.input += Number(r.usage.inputTokens ?? r.usage.input_tokens ?? 0);
        usage.output += Number(r.usage.outputTokens ?? r.usage.output_tokens ?? 0);
        usage.cacheRead += Number(r.usage.cacheReadTokens ?? r.usage.cache_read_tokens ?? 0);
      }
    } catch (e) {
      stream.flush();
      if (!aborted) error = String((e as Error)?.message ?? e);
      // Drop broken lane process so next turn restarts cleanly
      this.#dropLane(laneKey);
    } finally {
      turn.draining = true;
      if (cancelGraceTimer) { clearTimeout(cancelGraceTimer); cancelGraceTimer = undefined; }
      o.signal.removeEventListener("abort", onAbort);
      // Await active steer RPCs (bounded safely) BEFORE releasing lane.running so the next turn cannot overlap an
      // in-flight steer session/prompt. Drop the warm lane if a steer RPC remains wedged past the drain budget.
      if (!lane.closed && turn.pendingSteers.size > 0 && turn.steerPromises.length > 0) {
        const drainTimeoutMs = aborted ? Math.min(this.#cancelGraceMs, 2_000) : this.#steerDrainMs;
        let drainTimer: ReturnType<typeof setTimeout> | undefined;
        let timedOut = false;
        const onDrainAbort = () => {
          aborted = true;
          lane.rpc.notify("session/cancel", { sessionId: lane.sessionId });
        };
        if (!aborted) o.signal.addEventListener("abort", onDrainAbort, { once: true });
        try {
          await Promise.race([
            Promise.allSettled(turn.steerPromises),
            new Promise<void>((resolve) => {
              drainTimer = setTimeout(() => { timedOut = true; resolve(); }, drainTimeoutMs);
              drainTimer.unref();
            }),
          ]);
        } finally {
          if (drainTimer) clearTimeout(drainTimer);
          o.signal.removeEventListener("abort", onDrainAbort);
        }
        stream.flush();
        const drainTail = turn.textBuf.trim();
        if (drainTail) {
          turn.fullText = turn.fullText ? `${turn.fullText}\n\n${drainTail}` : drainTail;
          turn.lastMessage = drainTail;
          emit({ k: "message", text: drainTail });
          turn.textBuf = "";
        }
        if (timedOut && turn.pendingSteers.size > 0 && !lane.closed) {
          log("agy-acp", "steer drain timed out; dropping lane to prevent overlapping RPCs", {
            lane: o.lane,
            pending: [...turn.pendingSteers],
            drainTimeoutMs,
          });
          this.#dropLane(laneKey);
        }
      }
      lane.running = false;
      lane.turn = null;
      lane.lastActive = Date.now();
      this.#wakeLaneWaiters(laneKey);
      if (!keepWarm) {
        this.#dropLane(laneKey);
      } else if (!lane.closed) {
        lane.idleTimer = setTimeout(() => this.#dropLane(laneKey), this.#idleMs);
        lane.idleTimer.unref();
      }
    }

    const undelivered = turn.steered.filter((id) => turn.undeliveredSteers.has(id) || turn.pendingSteers.has(id));
    const session_ref = lane.sessionId ? `${SESSION_PREFIX}${lane.sessionId}` : (o.session_ref ?? "");
    const output = (turn.lastMessage || turn.fullText).trim();
    return {
      output,
      fullText: turn.fullText,
      session_ref,
      stop: aborted ? "aborted" : error ? "error" : "done",
      ...(error ? { error } : {}),
      usage: {
        input: usage.input + turn.usage.input,
        output: usage.output + turn.usage.output,
        cacheRead: usage.cacheRead + turn.usage.cacheRead,
        cacheWrite: usage.cacheWrite + turn.usage.cacheWrite,
      },
      tools: called,
      undelivered,
    };
  }

  close() {
    this.#unsubApproval?.();
    this.#unsubApproval = null;
    for (const key of [...this.#lanes.keys()]) this.#dropLane(key);
    for (const waiter of [...this.#approvalWaiters.values()]) waiter.wake();
    this.#approvalWaiters.clear();
  }

  #evictIdleIfFull(incomingKey: string) {
    if (this.#lanes.size < this.#maxResident) return;
    const candidates = [...this.#lanes.values()]
      .filter((l) => l.lane !== incomingKey && !l.running && !l.closed)
      .sort((a, b) => a.lastActive - b.lastActive);
    for (const victim of candidates) {
      if (this.#lanes.size < this.#maxResident) break;
      log("agy-acp", "evicting oldest idle warm lane (maxResident cap)", {
        evicted: victim.lane,
        incoming: incomingKey,
        maxResident: this.#maxResident,
      });
      this.#dropLane(victim.lane);
    }
  }

  async #ensureLane(
    key: string,
    workspaceDir: string,
    cfg: HarnessConf,
    initialTools: ToolDef[],
    toolSig: string,
    boundarySig: string,
    hubToolsSig: string,
    compiledMcp: CompiledMcpBundle,
    col: ActiveTurn["ctx"]["col"],
    keepWarm: boolean,
    prevRef?: string,
  ): Promise<AcpLane> {
    const existing = this.#lanes.get(key);
    if (existing && !existing.closed) return existing;

    if (keepWarm) this.#evictIdleIfFull(key);

    const bridgeToken = randomBytes(24).toString("hex");
    const shimClients = new Set<ServerResponse>();
    const notifyToolsChanged = () => {
      for (const client of [...shimClients]) {
        try {
          client.write("event: tools_list_changed\ndata: {}\n\n");
        } catch {
          shimClients.delete(client);
        }
      }
    };

    let laneRef: AcpLane | null = null;
    const bridge = createServer((req, res) => {
      if (req.headers.authorization !== `Bearer ${bridgeToken}`) {
        res.writeHead(401, { "content-type": "application/json" });
        res.end(JSON.stringify({ error: "unauthorized" }));
        return;
      }
      if (req.method === "GET" && (req.url === "/events" || req.url?.startsWith("/events?"))) {
        res.writeHead(200, {
          "content-type": "text/event-stream; charset=utf-8",
          "cache-control": "no-cache",
          connection: "keep-alive",
        });
        res.write(": ok\n\n");
        shimClients.add(res);
        req.once("close", () => { shimClients.delete(res); });
        return;
      }
      if (req.method !== "POST") {
        res.writeHead(405, { "content-type": "application/json" });
        res.end(JSON.stringify({ error: "method not allowed" }));
        return;
      }
      void readBody(req).then(async (raw) => {
        const msg = JSON.parse(raw || "{}");
        const turn = laneRef?.turn;
        if (msg.method === "tools/list") {
          // Critical: `agy acp` preloads MCP tools/list DURING session/new & session/resume, before lane.turn is bound!
          const list = turn?.tools ?? laneRef?.declaredTools ?? initialTools;
          res.writeHead(200, { "content-type": "application/json" });
          res.end(JSON.stringify({ tools: mcpSchemaOf(list) }));
          return;
        }
        if (msg.method === "tools/call") {
          if (!turn) {
            res.writeHead(200, { "content-type": "application/json" });
            res.end(JSON.stringify({ text: "error: no active UnTread turn", isError: true }));
            return;
          }
          const name = String(msg.params?.name ?? "");
          const def = turn.tools.find((t) => t.name === name);
          if (!def) {
            res.writeHead(200, { "content-type": "application/json" });
            res.end(JSON.stringify({ text: `error: tool ${name} is not available in this turn`, isError: true }));
            return;
          }
          const callId = `mcp_${Date.now().toString(36)}_${randomBytes(3).toString("hex")}`;
          turn.called.push(def.name);
          turn.onItem({ k: "tool_start", name: def.name, call_id: callId });
          let text: string;
          let isError = false;
          try {
            const cleanArgs = stripUndeclaredToolSummary(def, msg.params?.arguments ?? {});
            text = await callTool(def, cleanArgs, {
              ...turn.ctx,
              call_id: callId,
              signal: turn.signal,
              get replies() { return turn.ctx.replies; },
              set replies(n) { turn.ctx.replies = n; },
            });
            isError = text.startsWith("error:");
          } catch (e) {
            text = `error: ${String((e as Error)?.message ?? e)}`;
            isError = true;
          }
          turn.onItem({ k: "tool_end", name: def.name, call_id: callId, error: isError });
          res.writeHead(200, { "content-type": "application/json" });
          res.end(JSON.stringify({ text, isError }));
          return;
        }
        res.writeHead(404, { "content-type": "application/json" });
        res.end(JSON.stringify({ error: "unknown method" }));
      }).catch((e) => {
        res.writeHead(500, { "content-type": "application/json" });
        res.end(JSON.stringify({ error: String((e as Error)?.message ?? e) }));
      });
    });

    await new Promise<void>((resolve, reject) => {
      bridge.once("error", reject);
      bridge.listen(0, "127.0.0.1", () => resolve());
    });
    const addr = bridge.address() as { port: number };
    const bridgeUrl = `http://127.0.0.1:${addr.port}/rpc`;

    // Build credential-free `mcpServers` entries + in-memory `UT_MCP_BRIDGE_*` child process env.
    // Antigravity persists `session/new` `mcpServers` JSON to its conversation DB, so NO secrets or
    // bearer tokens ever enter `mcpServers[].env` or `mcpServers[].headers`.
    const electronEnv = process.versions.electron || process.env.ELECTRON_RUN_AS_NODE === "1"
      ? [{ name: "ELECTRON_RUN_AS_NODE", value: "1" }]
      : [];
    const bridgeEnv: Record<string, string> = {
      [UT_MCP_BRIDGE_URL]: bridgeUrl,
      [UT_MCP_BRIDGE_TOKEN]: bridgeToken,
    };
    const bridgeLauncher: McpBridgeLauncher = {
      command: this.#nodeExec,
      args: [MCP_SHIM],
      env: electronEnv,
    };
    const mcpServers: Record<string, unknown>[] = [];
    // Always keep UnTread's built-in bridge for non-user turns, and whenever inject_untread is enabled (default true).
    if (compiledMcp.injectUntread || col !== "typed") {
      mcpServers.push({
        name: "untread",
        command: this.#nodeExec,
        args: [MCP_SHIM],
        env: electronEnv,
      });
    }
    // AR-07 / PD-01 three-tier isolation:
    // - typed: all enabled external MCPs
    // - system: ONLY read-only external MCPs with allow_in_jobs: true && !write_capable (filtered by compileMcpForAgy)
    // - others: ALWAYS 0 external MCPs
    if ((col === "typed" || col === "system") && compiledMcp.servers.length > 0) {
      let stdioIdx = 0;
      let httpIdx = 0;
      for (const s of compiledMcp.servers) {
        if (s.transport === "stdio") {
          if (!s.command) continue;
          // Wrap ALL external stdio MCPs via `mcp-shim exec` so secrets stay out of `mcpServers` JSON
          // AND external stdio children never inherit `UT_MCP_BRIDGE_*` hub bridge credentials.
          const bridged = bridgeStdioMcpServer(
            bridgeLauncher,
            { name: s.id, command: s.command, args: s.args, env: s.env },
            stdioIdx++,
          );
          mcpServers.push(bridged.server);
          Object.assign(bridgeEnv, bridged.env);
        } else if (s.transport === "http") {
          if (!s.url) continue;
          const mergedHeaders: Record<string, string> = { ...(s.headers ?? {}) };
          if (s.bearer_token) mergedHeaders.Authorization = `Bearer ${s.bearer_token}`;
          if (Object.keys(mergedHeaders).length > 0) {
            const bridged = bridgeHttpMcpServer(
              bridgeLauncher,
              { name: s.id, url: s.url, headers: mergedHeaders },
              httpIdx++,
            );
            mcpServers.push(bridged.server);
            Object.assign(bridgeEnv, bridged.env);
          } else {
            mcpServers.push({ type: "http", name: s.id, url: s.url, headers: [] });
          }
        }
      }
    }

    const includeNative = col === "typed" && cfg.include_default_customizations;
    const args = ["acp", "--stdio"];
    if (!includeNative) args.push("--include-default-customizations=false");
    if (cfg.sandbox) args.push("--sandbox");

    const proc = this.#spawn(cfg.binary || "agy", args, {
      cwd: workspaceDir,
      stdio: ["pipe", "pipe", "pipe"],
      env: { ...buildAgyChildEnv(), ...bridgeEnv },
    });

    const stderr: string[] = [];
    proc.stderr?.on("data", (d) => {
      stderr.push(String(d));
      if (stderr.length > 40) stderr.shift();
    });

    const rpc = new AcpRpcClient(proc, {
      label: "agy acp",
      stderrTail: () => stderr.join("").slice(-300),
      onNotify: (method, params) => {
        if (laneRef) this.#onNotify(laneRef, method, params);
      },
      onRequest: (method, params, id) => {
        if (!laneRef) throw Object.assign(new Error(`lane not ready for ${method}`), { code: -32603 });
        return this.#onRequest(laneRef, method, params, id);
      },
      onClose: () => {
        if (!laneRef) return;
        laneRef.closed = true;
        this.#wakeLaneWaiters(laneRef.lane);
        for (const client of [...laneRef.shimClients]) {
          try { client.end(); } catch { /* ignore */ }
        }
        laneRef.shimClients.clear();
        try { laneRef.bridge.close(); } catch { /* ignore */ }
        if (this.#lanes.get(key) === laneRef) this.#lanes.delete(key);
      },
    });

    const lane: AcpLane = {
      lane: key,
      workspaceDir,
      proc,
      rpc,
      bridge,
      bridgeUrl,
      bridgeToken,
      shimClients,
      notifyToolsChanged,
      declaredTools: initialTools,
      declaredToolSig: toolSig,
      boundarySig,
      hubToolsSig,
      sessionId: "",
      caps: {},
      running: false,
      closed: false,
      lastActive: Date.now(),
      stderr,
      turn: null,
      sessionAllow: new Set(),
    };
    laneRef = lane;

    try {
      const init = await lane.rpc.call("initialize", {
        protocolVersion: 1,
        clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false },
        clientInfo: { name: "UnTread", version: "0.1.0" },
      }, 30_000);
      lane.caps = init?.agentCapabilities ?? {};

      let sessionId = "";
      if (prevRef && prevRef.startsWith(SESSION_PREFIX)) {
        const wantId = prevRef.slice(SESSION_PREFIX.length);
        const canResume = Boolean(lane.caps?.sessionCapabilities?.resume);
        const canLoad = Boolean(lane.caps?.loadSession);
        if (wantId && (canResume || canLoad)) {
          try {
            await lane.rpc.call(canResume ? "session/resume" : "session/load", { sessionId: wantId, cwd: workspaceDir, mcpServers }, 30_000);
            sessionId = wantId;
          } catch (e) {
            log("agy-acp", "session resume failed; opening fresh session", { lane: key, err: String((e as Error)?.message ?? e).slice(0, 160) });
          }
        }
      }
      if (!sessionId) {
        const s = await lane.rpc.call("session/new", { cwd: workspaceDir, mcpServers }, 30_000);
        sessionId = String(s?.sessionId ?? "");
        if (!sessionId) throw new Error("agy acp 未返回 sessionId");
      }
      lane.sessionId = sessionId;
      lane.lastActive = Date.now();
      this.#lanes.set(key, lane);
      return lane;
    } catch (e) {
      this.#closeLane(lane);
      throw e;
    }
  }

  async #applyConfig(lane: AcpLane, model: string, thought: ThoughtLevel) {
    if (lane.appliedModel !== model) {
      await lane.rpc.call("session/set_config_option", { sessionId: lane.sessionId, configId: "model", value: model }, 10_000);
      lane.appliedModel = model;
    }
    if (lane.appliedThought !== thought) {
      await lane.rpc.call("session/set_config_option", { sessionId: lane.sessionId, configId: "thought_level", value: thought }, 10_000);
      lane.appliedThought = thought;
    }
  }

  #onNotify(lane: AcpLane, method: string, params: any) {
    if (method !== "session/update") return;
    const up = params?.update ?? params;
    if (!up) return;
    lane.lastActive = Date.now();
    if (up.sessionUpdate === "usage_update") {
      const used = typeof up.used === "number" && Number.isFinite(up.used) ? up.used : null;
      const window = typeof up.size === "number" && Number.isFinite(up.size) ? up.size : null;
      const percent = used !== null && window !== null && window > 0
        ? Math.round((used / window) * 1000) / 10
        : null;
      const logicalLane = lane.lane.includes("::ephemeral::") ? lane.lane.split("::ephemeral::")[0]! : lane.lane;
      this.#contextUsage.set(logicalLane, {
        used,
        window,
        percent,
        updatedAt: Date.now(),
        source: "agy-acp",
      });
      return;
    }
    const turn = lane.turn;
    if (!turn) return;
    if (up.sessionUpdate === "agent_message_chunk") {
      const text = typeof up.content?.text === "string" ? up.content.text : "";
      if (text) {
        turn.textBuf += text;
        turn.stream.push(text);
      }
    } else if (up.sessionUpdate === "tool_call") {
      // Flush text accumulated before tool execution as its own assistant block
      turn.stream.flush();
      const t = turn.textBuf.trim();
      if (t) {
        turn.fullText = turn.fullText ? `${turn.fullText}\n\n${t}` : t;
        turn.lastMessage = t;
        turn.onItem({ k: "message", text: t });
        turn.textBuf = "";
      }
      const title = String(up.title ?? up.name ?? "tool");
      if (!isOwnHubToolTitle(title, turn, up._meta)) {
        turn.onItem({ k: "tool_start", name: title, call_id: String(up.toolCallId ?? "agy_tool") });
      }
    } else if (up.sessionUpdate === "tool_call_update" && (up.status === "completed" || up.status === "failed")) {
      const title = String(up.title ?? up.name ?? "tool");
      if (!isOwnHubToolTitle(title, turn, up._meta)) {
        turn.onItem({ k: "tool_end", name: title, call_id: String(up.toolCallId ?? "agy_tool"), error: up.status === "failed" });
      }
    } else if (up.sessionUpdate === "plan") {
      const steps = normalizePlanSteps(up.entries ?? up.steps ?? up.plan);
      if (steps.length > 0) {
        turn.onItem({ k: "plan", steps });
      }
    }
  }

  #onRequest(lane: AcpLane, method: string, params: any, id: number | string): Promise<unknown> {
    if (method === "session/request_permission") {
      return this.#onPermission(lane, params, id);
    }
    return Promise.reject(Object.assign(new Error(`unhandled ${method}`), { code: -32601 }));
  }

  #waitForApproval(lane: AcpLane, turn: ActiveTurn, approvalId: number, until: number): Promise<void> {
    return new Promise<void>((resolve) => {
      let settled = false;
      let timer: ReturnType<typeof setTimeout> | undefined;
      const done = () => {
        if (settled) return;
        settled = true;
        if (timer) clearTimeout(timer);
        turn.signal.removeEventListener("abort", done);
        if (this.#approvalWaiters.get(approvalId) === waiter) {
          this.#approvalWaiters.delete(approvalId);
        }
        resolve();
      };
      const waiter: ApprovalWaiter = { approvalId, laneKey: lane.lane, wake: done };
      this.#approvalWaiters.set(approvalId, waiter);
      turn.signal.addEventListener("abort", done, { once: true });
      const remain = Math.max(0, until - Date.now());
      timer = setTimeout(done, remain);
      timer.unref();
      // Re-check immediately after registering the waiter to avoid missing a synchronous close race.
      const row = turn.ctx.db.one<{ status: string }>("SELECT status FROM approvals WHERE id = ?", approvalId);
      if ((row && row.status !== "pending") || turn.signal.aborted || lane.closed || lane.turn !== turn) {
        done();
      }
    });
  }

  #wakeLaneWaiters(laneKey: string) {
    for (const waiter of [...this.#approvalWaiters.values()]) {
      if (waiter.laneKey === laneKey) waiter.wake();
    }
  }

  /**
   * #94 能力优先、分级受控 (agy-permission.ts). allow → allow_once; deny → reject; ask → a glance card in the admin outlets
   * and the client, and this request waits for it via onCardClosed("glance") without polling SQLite. allow_always is never
   * forwarded: agy would keep it for the warm session, where later system turns run too.
   */
  async #onPermission(lane: AcpLane, params: any, reqId: number | string): Promise<unknown> {
    const tc = params?.toolCall ?? {};
    const title = String(tc.title ?? "");
    const kind = String(tc.kind ?? "");
    const turn = lane.turn;
    const options = params?.options;
    const answer = (allow: boolean, why?: string, source: "hard" | "card" = "hard") => {
      if (!allow) {
        turn?.denied.push({ source, action: summarizeAction(title, kind), why: (why ?? "").trim() });
        log("agy-acp", "native permission not granted", { lane: lane.lane, kind, source, title: summarizeAction(title, kind, 120) });
      }
      return selectPermissionOption(options, allow);
    };
    if (!turn) return answer(false, "没有进行中的一轮", "hard");
    const traceId = `guard:${turn.ctx.run_id}:${String(tc.toolCallId ?? reqId ?? Date.now())}`;
    const v = classifyNative(
      {
        title,
        kind,
        rawInput: tc.rawInput,
        locations: Array.isArray(tc.locations) ? tc.locations : [],
        meta: tc._meta && typeof tc._meta === "object" ? (tc._meta as Record<string, unknown>) : null,
      },
      {
        col: turn.ctx.col,
        lane: turn.ctx.lane,
        mode: turn.mode,
        workspaceDir: lane.workspaceDir,
        sbotHome: turn.ctx.h.root,
        ownTool: isOwnHubToolTitle(title, turn, tc._meta),
        reviewPatterns: turn.reviewPatterns,
        writeCapableMcpIds: turn.writeCapableMcpIds,
        allowedSystemMcpIds: turn.allowedSystemMcpIds,
      },
    );
    if (v.act === "allow") {
      recordNativePermissionTrace(turn.ctx.db, { traceId, runId: turn.ctx.run_id, kind, mode: turn.mode, col: turn.ctx.col, verdict: v });
      return answer(true);
    }
    if (v.act === "deny" || turn.ctx.col !== "typed") {
      const denyVerdict = v.act === "deny" ? v : { act: "deny" as const, why: v.why };
      recordNativePermissionTrace(turn.ctx.db, { traceId, runId: turn.ctx.run_id, kind, mode: turn.mode, col: turn.ctx.col, verdict: denyVerdict });
      return answer(false, denyVerdict.why, "hard");
    }
    if (lane.sessionAllow.has(v.cls)) {
      recordNativePermissionTrace(turn.ctx.db, { traceId, runId: turn.ctx.run_id, kind, mode: turn.mode, col: turn.ctx.col, verdict: v, sessionAllowHit: true });
      return answer(true);
    }
    let id: number;
    try {
      id = submitApproval(turn.ctx.db, {
        kind: "glance", title: `Antigravity 想${v.why}：${summarizeAction(title, kind)}`, origin_lane: turn.ctx.lane, run_id: turn.ctx.run_id,
        requester: turn.ctx.src, options: NATIVE_OPTIONS,
        request: { kind, ...(kind === "execute" ? { command: title } : {}), ...(tc.rawInput !== undefined ? { input: tc.rawInput } : {}) },
      });
    } catch (e) {
      log("agy-acp", "native approval card failed", { lane: lane.lane, err: String((e as Error)?.message ?? e).slice(0, 160) });
      recordNativePermissionTrace(turn.ctx.db, { traceId, runId: turn.ctx.run_id, kind, mode: turn.mode, col: turn.ctx.col, verdict: { act: "deny", why: "审批卡没发出去" } });
      return answer(false, "审批卡没发出去", "hard");
    }
    recordNativePermissionTrace(turn.ctx.db, { traceId, runId: turn.ctx.run_id, kind, mode: turn.mode, col: turn.ctx.col, verdict: v, approvalId: id });
    const until = Date.now() + this.#waitMs;
    while (!turn.signal.aborted && !lane.closed && lane.turn === turn && Date.now() < until) {
      const a = turn.ctx.db.one("SELECT status, answer_json FROM approvals WHERE id = ?", id);
      if (a && a.status !== "pending") {
        if (a.status !== "approved") {
          const isRejected = a.status === "rejected";
          recordTrace(turn.ctx.db, {
            trace_id: traceId, category: "guard", actor: "agy-permission", stage: "card_result", status: "blocked",
            summary: isRejected ? `原生权限审批卡 #${id} 被拒绝` : `原生权限审批卡 #${id} 已作废（${String(a.status)}）`,
            blocker_reason: isRejected ? "用户在看一眼审批卡上拒绝了本次原生操作" : `审批卡已变为 ${String(a.status)}，操作未放行`,
            refs: [`run:${turn.ctx.run_id}`, `approval:${id}`],
          });
          return answer(false, isRejected ? "我在卡上拒绝了" : "审批卡已作废", "card");
        }
        let opt = "";
        try { opt = String(JSON.parse(String(a.answer_json ?? "{}")).option_id ?? ""); } catch { /* fail closed below */ }
        if (opt === "allow_session") lane.sessionAllow.add(v.cls);
        const allowed = opt === "allow_once" || opt === "allow_session";
        recordTrace(turn.ctx.db, {
          trace_id: traceId, category: "guard", actor: "agy-permission", stage: "card_result",
          status: allowed ? "done" : "blocked",
          summary: allowed ? `原生权限审批卡 #${id} 已放行（${opt}）` : `原生权限审批卡 #${id} 被拒绝`,
          ...(allowed ? { reason: `用户在审批卡上选择 ${opt}` } : { blocker_reason: "用户在审批卡上拒绝了本次操作" }),
          refs: [`run:${turn.ctx.run_id}`, `approval:${id}`],
        });
        return answer(allowed, allowed ? undefined : "我在卡上拒绝了", "card");
      }
      await this.#waitForApproval(lane, turn, id, until);
    }
    // the turn ended or nobody answered in time: the card is moot, the request is refused
    try {
      voidCard(turn.ctx.db, id, { status: Date.now() >= until ? "expired" : "invalidated", by: "code:agy_turn_over" });
      recordTrace(turn.ctx.db, {
        trace_id: traceId, category: "guard", actor: "agy-permission", stage: "card_result", status: "blocked",
        summary: `原生权限审批卡 #${id} 未等到回复`, blocker_reason: "审批卡超时或本轮结束，操作未放行",
        refs: [`run:${turn.ctx.run_id}`, `approval:${id}`],
      });
    } catch {
      // ignore DB errors if runner was closed during shutdown
    }
    return answer(false, "审批卡没等到回复", "card");
  }

  #dropLane(key: string) {
    const lane = this.#lanes.get(key);
    if (!lane) return;
    this.#lanes.delete(key);
    this.#closeLane(lane);
  }

  #closeShimClients(lane: AcpLane) {
    for (const client of [...lane.shimClients]) {
      try { client.end(); } catch { /* ignore */ }
    }
    lane.shimClients.clear();
  }

  #closeLane(lane: AcpLane) {
    lane.closed = true;
    if (lane.idleTimer) { clearTimeout(lane.idleTimer); lane.idleTimer = undefined; }
    if (lane.killTimer) { clearTimeout(lane.killTimer); lane.killTimer = undefined; }
    this.#wakeLaneWaiters(lane.lane);
    lane.rpc.close("agy acp lane closed");
    this.#closeShimClients(lane);
    try { lane.bridge.close(); } catch { /* ignore */ }
    try { lane.proc.stdin?.end(); } catch { /* ignore */ }
    try { lane.proc.kill("SIGTERM"); } catch { /* ignore */ }
    if (lane.proc.exitCode === null && lane.proc.signalCode === null) {
      const clearKill = () => {
        if (lane.killTimer) { clearTimeout(lane.killTimer); lane.killTimer = undefined; }
      };
      lane.proc.once("exit", clearKill);
      lane.killTimer = setTimeout(() => {
        lane.killTimer = undefined;
        lane.proc.removeListener("exit", clearKill);
        if (lane.proc.exitCode !== null || lane.proc.signalCode !== null) return;
        const pid = lane.proc.pid;
        if (pid && process.platform !== "win32") {
          try { process.kill(-pid, "SIGKILL"); } catch { /* not a process group leader; fall back to direct kill */ }
        }
        try { lane.proc.kill("SIGKILL"); } catch { /* ignore */ }
      }, this.#killGraceMs);
      lane.killTimer.unref();
    }
  }

  #forceKillLane(key: string, lane: AcpLane) {
    if (this.#lanes.get(key) === lane) this.#lanes.delete(key);
    lane.closed = true;
    if (lane.idleTimer) { clearTimeout(lane.idleTimer); lane.idleTimer = undefined; }
    if (lane.killTimer) { clearTimeout(lane.killTimer); lane.killTimer = undefined; }
    this.#wakeLaneWaiters(lane.lane);
    lane.rpc.close("agy acp cancel grace expired");
    this.#closeShimClients(lane);
    try { lane.bridge.close(); } catch { /* ignore */ }
    try { lane.proc.stdin?.end(); } catch { /* ignore */ }
    const pid = lane.proc.pid;
    if (pid && process.platform !== "win32") {
      try { process.kill(-pid, "SIGKILL"); } catch { /* not a process group leader; fall back to direct kill */ }
    }
    try { lane.proc.kill("SIGKILL"); } catch { /* ignore */ }
  }
}
