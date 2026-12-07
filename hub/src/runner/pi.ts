// pi embedded (§办1.1, 03 runner), ported from core/src/runner.ts (10):
//   - discovery off: DefaultResourceLoader with every no* switch, a private agentDir; builtin tools off
//     (noTools: "builtin"), only our customTools, each going through callTool
//   - the run token never goes into process.env (lanes run concurrently): each run gets its own ModelRuntime with an
//     in-memory credential store holding that token only ※ (03 said `apiKey: "$SBOT_RUN_TOKEN"`; an env var would be
//     shared by every lane in the process)
//   - one session file per lane (sessions.session_ref), reopened each run, so a crash loses nothing already appended
//   - the model is the alias sbot-<tier>; the proxy resolves it per request, so a switch lands after the tool results
//     (P10) and the proxy reshapes history for the new model
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { z } from "zod";
import * as pi from "@earendil-works/pi-coding-agent";
import { InMemoryCredentialStore } from "@earendil-works/pi-ai";
import { Type } from "typebox";
import { modelsConf, TIERS, type Tier } from "../config/load.ts";
import { callTool, type ToolCtx, type ToolDef } from "../tools/registry.ts";
import { StreamRedactor } from "../tools/redact.ts";
import { log } from "../log.ts";
import {
  DEFAULT_KEEP_RECENT_TOKENS,
  DEFAULT_MAX_CONTEXT_TOKENS,
  DEFAULT_RESERVE_TOKENS,
  deterministicDigest,
  estimateMessageTokens,
  estimateMessagesTokens,
  fitCompactionSettings,
  shouldCompact,
  type CompactResult,
  type CompactionMessage,
  type CompactionSettings,
  type ContextUsage,
} from "./compaction.ts";
import { describeRepair, isTranscript400Error, repairSessionJsonl } from "./transcript-repair.ts";
import type { RunOpts, RunResult, Runner } from "./types.ts";

const alias = (t: Tier) => `ut-${t}`;
const legacyAlias = (t: Tier) => `sbot-${t}`;

export interface PiDirs { agentDir: string; sessions: string; cwd: string }
export const piDirs = (piRoot: string): PiDirs => ({ agentDir: join(piRoot, "agent"), sessions: join(piRoot, "sessions"), cwd: join(piRoot, "cwd") });

/** models.json for pi: provider "ut" (+ legacy "sbot" for resuming older Pi JSONL) → the proxy, one model per configured tier alias. No key in the file. */
export function writePiModels(d: PiDirs, proxyBase: string) {
  mkdirSync(d.agentDir, { recursive: true });
  let tiers: Partial<Record<Tier, { context?: number; max_tokens?: number }>> = {};
  try { tiers = modelsConf().tiers ?? {}; } catch { /* models.yaml not filled in yet: no models, every run fails and says so */ }
  const makeModels = (nameFn: (t: Tier) => string) =>
    TIERS.filter((t) => tiers[t]).map((t) => ({
      id: nameFn(t), name: nameFn(t), reasoning: false, input: ["text"],
      contextWindow: tiers[t]!.context ?? 200_000, maxTokens: tiers[t]!.max_tokens ?? 16_000,
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },   // metering is the proxy's job
    }));
  writeFileSync(join(d.agentDir, "models.json"), JSON.stringify({
    providers: {
      ut: { baseUrl: proxyBase, api: "anthropic-messages", models: makeModels(alias) },
      // Keep legacy provider block so resuming pre-rebrand Pi JSONL sessions never breaks.
      sbot: { baseUrl: proxyBase, api: "anthropic-messages", models: makeModels(legacyAlias) },
    },
  }, null, 2));
}

function piTools(tools: ToolDef[], ctx: ToolCtx, calls: string[], signal: AbortSignal) {
  return tools.map((t) => {
    // input shape: pi validates the model's arguments against this before execute(), and in zod's default (output)
    // shape a field with a default is "required", so a call leaning on the default would never reach callTool
    const { $schema: _s, ...json } = z.toJSONSchema(t.schema, { io: "input" }) as Record<string, unknown>;
    return {
      name: t.name, label: t.name, description: t.description, parameters: Type.Unsafe(json),
      execute: async (id: string, params: unknown) => {
        calls.push(t.name);
        const text = await callTool(t, params, { ...ctx, call_id: id, signal, get replies() { return ctx.replies; }, set replies(n) { ctx.replies = n; } });
        return { content: [{ type: "text" as const, text }], details: {} };
      },
    };
  });
}

function computeDeterministicCut(
  branch: ReadonlyArray<{ type?: string; id?: string; message?: CompactionMessage }>,
  keepRecentTokens: number,
): { prefixMessages: CompactionMessage[]; firstKeptEntryId: string | undefined } {
  const validCuts: number[] = [];
  for (let i = 0; i < branch.length; i++) {
    const e = branch[i]!;
    if (e.type === "branch_summary") { validCuts.push(i); continue; }
    if (e.type === "message" && e.message && (e.message.role === "user" || e.message.role === "assistant")) {
      validCuts.push(i);
    }
  }
  if (validCuts.length === 0) return { prefixMessages: [], firstKeptEntryId: undefined };

  let acc = 0;
  let cutIndex = validCuts[0]!;
  for (let i = branch.length - 1; i >= 0; i--) {
    const e = branch[i]!;
    if (e.type !== "message" || !e.message) continue;
    acc += estimateMessageTokens(e.message);
    if (acc < keepRecentTokens) continue;
    const hit = validCuts.find((idx) => idx >= i);
    if (hit !== undefined) cutIndex = hit;
    break;
  }

  // If the keep budget covers the entire branch but the user asked for manual compaction,
  // still summarize at least the older half when multiple cut points exist.
  if (cutIndex === validCuts[0] && validCuts.length > 1) {
    cutIndex = validCuts[Math.max(1, Math.floor(validCuts.length / 2))]!;
  }

  const prefixMessages: CompactionMessage[] = [];
  for (let i = 0; i < cutIndex; i++) {
    const e = branch[i]!;
    if (e.type === "message" && e.message) prefixMessages.push(e.message);
  }
  const firstKeptEntryId = branch[cutIndex]?.id;
  return { prefixMessages, firstKeptEntryId };
}

function buildContextUsage(used: number | null, window: number | null): ContextUsage {
  const percent = used !== null && window !== null && window > 0
    ? Math.round((used / window) * 1000) / 10
    : null;
  return { used, window, percent, updatedAt: Date.now(), source: "pi" };
}

type Live = {
  session: {
    steer(text: string): Promise<unknown>;
    isStreaming: boolean;
    getContextUsage(): { tokens: number | null; contextWindow: number; percent: number | null } | undefined;
  };
  steered: number[];
};

export interface PiRunnerOpts {
  /** Absolute context ceiling in tokens before proactive compaction triggers (default 64,000). */
  maxContextTokens?: number;
}

export class PiRunner implements Runner {
  readonly dirs: PiDirs;
  readonly #proxyBase: string;
  readonly #maxContextTokens: number;
  #live = new Map<string, Live>();
  #contextUsage = new Map<string, ContextUsage>();
  #lastSessionRef = new Map<string, string>();
  #lastTier = new Map<string, Tier>();

  constructor(piRoot: string, proxyBase: string, opts: PiRunnerOpts = {}) {
    this.dirs = piDirs(piRoot);
    this.#proxyBase = proxyBase;
    this.#maxContextTokens = opts.maxContextTokens ?? DEFAULT_MAX_CONTEXT_TOKENS;
    for (const d of Object.values(this.dirs)) mkdirSync(d, { recursive: true });
    writePiModels(this.dirs, proxyBase);
  }

  /** Latest observed context window utilization for a lane (live if streaming, else cached). */
  getContextUsage(lane: string): ContextUsage | null {
    const live = this.#live.get(lane);
    if (live) {
      try {
        const u = live.session.getContextUsage();
        if (u) {
          const snap = buildContextUsage(u.tokens, u.contextWindow > 0 ? u.contextWindow : null);
          this.#contextUsage.set(lane, snap);
          return snap;
        }
      } catch { /* fall back to cached */ }
    }
    return this.#contextUsage.get(lane) ?? null;
  }

  /**
   * Manually compact a lane's Pi session JSONL file between turns.
   * Uses Pi's native `session.compact()` when a model + proxy token are available, and falls back
   * cleanly to `deterministicDigest` so compaction never crashes or leaves an empty summary.
   */
  async compact(
    lane: string,
    instructions?: string,
    opts: { sessionRef?: string; tier?: Tier; token?: string } = {},
  ): Promise<CompactResult> {
    if (this.#live.has(lane)) {
      return { ok: false, compacted: false, message: "当前会话正在运行中，请等本轮结束后再执行 /compact。" };
    }
    const sessionRef = opts.sessionRef ?? this.#lastSessionRef.get(lane);
    if (!sessionRef || !existsSync(sessionRef)) {
      return { ok: false, compacted: false, message: "当前会话还没有可压缩的历史记录。" };
    }
    try {
      const rep = repairSessionJsonl(sessionRef);
      if (rep) log("runner", "repaired pi session before compact", { lane, summary: describeRepair(rep) });
    } catch (e) {
      log("runner", "pi session pre-compact repair failed", { lane, err: String((e as Error)?.message ?? e).slice(0, 200) });
    }

    const tier: Tier = opts.tier ?? this.#lastTier.get(lane) ?? "chat";
    let contextWindow = 200_000;
    try { contextWindow = modelsConf().tiers?.[tier]?.context ?? 200_000; } catch { /* default */ }
    const fitted = this.#compactionSettings(contextWindow);

    const sm = pi.SessionManager.open(sessionRef, this.dirs.sessions);
    const branch = sm.getBranch() as Array<{ type?: string; id?: string; message?: CompactionMessage }>;
    if (branch.length === 0 || branch[branch.length - 1]?.type === "compaction") {
      return { ok: true, compacted: false, message: "当前上下文已经很精简，无需压缩。" };
    }
    const projectedMessages = sm.buildSessionProjection().messages as CompactionMessage[];
    if (projectedMessages.length === 0) {
      return { ok: true, compacted: false, message: "当前上下文已经很精简，无需压缩。" };
    }
    const tokensBefore = estimateMessagesTokens(projectedMessages);

    // Try model-backed compaction first when a proxy run token & configured model exist.
    if (opts.token) {
      writePiModels(this.dirs, this.#proxyBase);
      let session: pi.AgentSession | undefined;
      try {
        const runtime = await pi.ModelRuntime.create({
          credentials: new InMemoryCredentialStore(),
          modelsPath: join(this.dirs.agentDir, "models.json"),
          allowModelNetwork: false,
          refreshOnCreate: false,
        } as never);
        await runtime.setRuntimeApiKey("ut", opts.token);
        await runtime.setRuntimeApiKey("sbot", opts.token);
        const model = runtime.getModel("ut", alias(tier));
        if (model) {
          const modelFitted = this.#compactionSettings(model.contextWindow ?? contextWindow);
          const settingsManager = pi.SettingsManager.inMemory({
            compaction: {
              enabled: true,
              reserveTokens: modelFitted.reserveTokens,
              keepRecentTokens: modelFitted.keepRecentTokens,
            },
            retry: { enabled: true, maxRetries: 1 },
            cacheWarming: "off",
          } as never);
          const resourceLoader = new pi.DefaultResourceLoader({
            cwd: this.dirs.cwd, agentDir: this.dirs.agentDir, settingsManager, systemPrompt: "",
            noExtensions: true, noSkills: true, noPromptTemplates: true, noThemes: true, noContextFiles: true,
          } as never);
          await resourceLoader.reload();
          const created = await pi.createAgentSession({
            cwd: this.dirs.cwd, agentDir: this.dirs.agentDir, model, thinkingLevel: "off",
            modelRuntime: runtime, resourceLoader, settingsManager, sessionManager: sm,
            noTools: "builtin", tools: [], customTools: [],
          } satisfies pi.CreateAgentSessionOptions);
          session = created.session;
          const res = await session.compact(instructions);
          const afterMsgs = sm.buildSessionProjection().messages as CompactionMessage[];
          const tokensAfter = estimateMessagesTokens(afterMsgs);
          this.#contextUsage.set(lane, buildContextUsage(tokensAfter, model.contextWindow ?? contextWindow));
          return {
            ok: true,
            compacted: true,
            summary: res?.summary,
            tokensBefore: res?.tokensBefore ?? tokensBefore,
            tokensAfter,
            message: `已完成上下文压缩（约 ${res?.tokensBefore ?? tokensBefore} → ${tokensAfter} tokens）。`,
          };
        }
      } catch (e) {
        log("runner", "pi model compact failed; falling back to deterministic digest", {
          lane,
          err: String((e as Error)?.message ?? e).slice(0, 200),
        });
      } finally {
        session?.dispose();
      }
    }

    // Deterministic fallback: never crashes, never returns empty.
    const { prefixMessages, firstKeptEntryId } = computeDeterministicCut(branch, fitted.keepRecentTokens);
    const toDigest = prefixMessages.length > 0 ? prefixMessages : projectedMessages;
    const summary = deterministicDigest(toDigest, Math.max(4_000, Math.floor(fitted.reserveTokens * 2)));
    const keptId = firstKeptEntryId ?? branch[branch.length - 1]!.id!;
    sm.appendCompaction(summary, keptId, tokensBefore, { fallback: "deterministic" }, false);
    const afterMsgs = sm.buildSessionProjection().messages as CompactionMessage[];
    const tokensAfter = estimateMessagesTokens(afterMsgs);
    this.#contextUsage.set(lane, buildContextUsage(tokensAfter, contextWindow));
    return {
      ok: true,
      compacted: true,
      summary,
      tokensBefore,
      tokensAfter,
      fallback: "deterministic",
      message: `已完成上下文压缩（确定性摘要降级，约 ${tokensBefore} → ${tokensAfter} tokens）。`,
    };
  }

  #compactionSettings(contextWindow: number): CompactionSettings {
    return fitCompactionSettings(
      {
        enabled: true,
        reserveTokens: DEFAULT_RESERVE_TOKENS,
        keepRecentTokens: DEFAULT_KEEP_RECENT_TOKENS,
        maxContextTokens: this.#maxContextTokens,
      },
      { contextWindow },
    );
  }

  async steer(lane: string, text: string, inbox_id: number): Promise<boolean> {
    const l = this.#live.get(lane);
    if (!l || !l.session.isStreaming) return false;
    try { await l.session.steer(text); } catch { return false; }
    l.steered.push(inbox_id);
    return true;
  }

  async run(o: RunOpts): Promise<RunResult> {
    // Refresh models.json from the live models.yaml cache so configuring models from a client
    // takes effect on the very next turn without restarting the hub.
    writePiModels(this.dirs, this.#proxyBase);
    if (!o.session_ref) this.#contextUsage.delete(o.lane);
    this.#lastTier.set(o.lane, o.tier);

    const usage = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
    const tools: string[] = [];
    const runtime = await pi.ModelRuntime.create({
      credentials: new InMemoryCredentialStore(), modelsPath: join(this.dirs.agentDir, "models.json"),
      allowModelNetwork: false, refreshOnCreate: false,
    } as never);
    await runtime.setRuntimeApiKey("ut", o.token);
    await runtime.setRuntimeApiKey("sbot", o.token);
    const model = runtime.getModel("ut", alias(o.tier));
    const fail = (error: string): RunResult => ({ output: "", fullText: "", session_ref: o.session_ref ?? "", stop: "error", error, usage, tools, undelivered: [] });
    if (!model) return fail(`tier ${o.tier} not configured in models.yaml`);

    const modelWindow = model.contextWindow ?? 200_000;
    const fitted = this.#compactionSettings(modelWindow);
    const settingsManager = pi.SettingsManager.inMemory({
      compaction: {
        enabled: true,
        reserveTokens: fitted.reserveTokens,
        keepRecentTokens: fitted.keepRecentTokens,
      },
      retry: { enabled: true, maxRetries: 2 },
      cacheWarming: "off",
    } as never);
    const resourceLoader = new pi.DefaultResourceLoader({
      cwd: this.dirs.cwd, agentDir: this.dirs.agentDir, settingsManager, systemPrompt: o.system,
      noExtensions: true, noSkills: true, noPromptTemplates: true, noThemes: true, noContextFiles: true,
    } as never);
    await resourceLoader.reload();

    if (o.session_ref && existsSync(o.session_ref)) {
      try {
        const rep = repairSessionJsonl(o.session_ref);
        if (rep) log("runner", "repaired pi session transcript on open", { lane: o.lane, summary: describeRepair(rep) });
      } catch (e) {
        log("runner", "pi transcript repair on open failed", { lane: o.lane, err: String((e as Error)?.message ?? e).slice(0, 200) });
      }
    }

    const openSession = async (sessionFile?: string) => {
      const sm = sessionFile && existsSync(sessionFile)
        ? pi.SessionManager.open(sessionFile, this.dirs.sessions)
        : pi.SessionManager.create(this.dirs.cwd, this.dirs.sessions);
      // two locks on pi's own tools (read, bash, edit, write): builtins off, and an allowlist of exactly this round's
      // names (a custom tool replaces a builtin of the same name, so our `bash` is ours). Typed, so a misspelt option fails tsc.
      // thinkingLevel stays "off" here so proxy.ts is the single place that applies per-turn `o.thinking` / `thinking_budget`
      // without double-inflating `max_tokens`.
      const opts = {
        cwd: this.dirs.cwd, agentDir: this.dirs.agentDir, model, thinkingLevel: "off", modelRuntime: runtime, resourceLoader,
        settingsManager, sessionManager: sm, noTools: "builtin", tools: o.tools.map((t) => t.name),
        customTools: piTools(o.tools, o.ctx, tools, o.signal) as unknown as pi.ToolDefinition[],
      } satisfies pi.CreateAgentSessionOptions;
      const { session } = await pi.createAgentSession(opts);
      return { sm, session };
    };

    let { sm, session } = await openSession(o.session_ref);

    // Enforce the window-independent ceiling (64k by default) before sending another large prompt.
    try {
      const preUsage = session.getContextUsage();
      const preTokens = preUsage?.tokens ?? estimateMessagesTokens(sm.buildSessionProjection().messages as CompactionMessage[]);
      if (preTokens > 0) {
        this.#contextUsage.set(o.lane, buildContextUsage(preTokens, modelWindow));
      }
      if (shouldCompact(preTokens, modelWindow, fitted)) {
        try {
          await session.compact();
        } catch (ce) {
          log("runner", "proactive pi compact failed; applying deterministic digest", {
            lane: o.lane,
            err: String((ce as Error)?.message ?? ce).slice(0, 200),
          });
          const branch = sm.getBranch() as Array<{ type?: string; id?: string; message?: CompactionMessage }>;
          const { prefixMessages, firstKeptEntryId } = computeDeterministicCut(branch, fitted.keepRecentTokens);
          if (prefixMessages.length > 0 && firstKeptEntryId) {
            const digest = deterministicDigest(prefixMessages, Math.max(4_000, Math.floor(fitted.reserveTokens * 2)));
            sm.appendCompaction(digest, firstKeptEntryId, preTokens, { fallback: "deterministic" }, false);
            session.refreshContext();
          }
        }
      }
    } catch { /* never fail run startup on usage probe */ }

    const promptParts = (): string => {
      const base = o.liveContext ? `${o.liveContext}\n\n${o.input}` : o.input;
      if (!o.attachments || o.attachments.length === 0) return base;
      const parts: string[] = [base];
      for (const att of o.attachments) {
        if (att.mime.startsWith("text/") || att.mime === "application/json" || att.mime === "application/xml" || att.mime.includes("yaml")) {
          parts.push(`\n[附件: ${att.name} (${att.mime})]\n${att.data.toString("utf8").slice(0, 24_000)}`);
        } else {
          parts.push(`\n[附件: ${att.name} (${att.mime}, ${att.data.byteLength} bytes；当前 Pi 引擎不直接解析二进制图像，切换至 Antigravity agy 订阅即可原生多模态识图)]`);
        }
      }
      return parts.join("\n");
    };
    const promptText = promptParts();

    const emit = (e: Parameters<RunOpts["onItem"]>[0]) => { try { o.onItem(e); } catch (err) { log("runner", "onItem failed", { err: String((err as Error)?.message ?? err).slice(0, 200) }); } };
    const textOf = (m: { content?: unknown }) => (Array.isArray(m?.content) ? m.content : []).filter((c: { type?: string }) => c.type === "text").map((c: { text?: string }) => c.text ?? "").join("");

    let error: string | undefined;
    let aborted = false;
    let full = "";
    const carriedUndelivered: number[] = [];
    let live: Live = { session, steered: [] };

    const executeAttempt = async () => {
      live = { session, steered: [] };
      this.#live.set(o.lane, live);
      error = undefined;
      const onAbort = () => { aborted = true; void session.abort().catch(() => {}); };
      if (o.signal.aborted) onAbort(); else o.signal.addEventListener("abort", onAbort, { once: true });
      const stream = new StreamRedactor((text) => emit({ k: "delta", text }));
      let seen = 0;
      const unsub = session.subscribe((ev: any) => {
        if (ev.type === "message_update" && ev.assistantMessageEvent?.type === "text_delta") {
          const t = textOf(ev.message);
          if (t.length > seen) { stream.push(t.slice(seen)); seen = t.length; }
        } else if (ev.type === "tool_execution_start") emit({ k: "tool_start", name: ev.toolName, call_id: ev.toolCallId });
        else if (ev.type === "tool_execution_end") emit({ k: "tool_end", name: ev.toolName, call_id: ev.toolCallId, error: !!ev.isError });
        if (ev.type === "message_end" && ev.message?.role === "assistant") {
          stream.flush();
          seen = 0;
          const t = textOf(ev.message).trim();
          if (t) { full = full ? `${full}\n\n${t}` : t; emit({ k: "message", text: t }); }
          const u = ev.message.usage ?? {};
          usage.input += u.input ?? 0; usage.output += u.output ?? 0; usage.cacheRead += u.cacheRead ?? 0; usage.cacheWrite += u.cacheWrite ?? 0;
          const ctxTokens = Number(u.totalTokens ?? 0) || (
            Number(u.input ?? 0) + Number(u.output ?? 0) + Number(u.cacheRead ?? 0) + Number(u.cacheWrite ?? 0)
          );
          if (ctxTokens > 0) this.#contextUsage.set(o.lane, buildContextUsage(ctxTokens, modelWindow));
          if (ev.message.errorMessage) error = ev.message.errorMessage;
        }
      });
      try {
        await session.prompt(promptText);
      } catch (e) {
        error = String((e as Error)?.message ?? e);
      } finally {
        unsub();
        stream.flush();
        o.signal.removeEventListener("abort", onAbort);
        this.#live.delete(o.lane);
      }
    };

    await executeAttempt();

    // If the provider rejected the transcript with HTTP 400 before emitting any text, repair JSONL and retry once.
    const currentFile = session.sessionFile ?? o.session_ref;
    if (!aborted && error && !full.trim() && isTranscript400Error(error) && currentFile && existsSync(currentFile)) {
      // Preserve attempt-1 steers still sitting in session 1's queue before disposing it.
      try {
        const prevLeft = session.clearQueue().steering.length;
        if (prevLeft > 0) carriedUndelivered.push(...live.steered.slice(-prevLeft));
      } catch {
        carriedUndelivered.push(...live.steered);
      }
      session.dispose();
      const rep = repairSessionJsonl(currentFile);
      if (rep) {
        log("runner", "repaired pi session after HTTP 400; retrying once", { lane: o.lane, summary: describeRepair(rep) });
        const reopened = await openSession(currentFile);
        sm = reopened.sm;
        session = reopened.session;
        await executeAttempt();
      } else {
        const reopened = await openSession(currentFile);
        sm = reopened.sm;
        session = reopened.session;
      }
    }

    // Update final context usage snapshot for this lane.
    try {
      const postUsage = session.getContextUsage();
      if (postUsage && postUsage.tokens !== null) {
        this.#contextUsage.set(o.lane, buildContextUsage(postUsage.tokens, postUsage.contextWindow > 0 ? postUsage.contextWindow : modelWindow));
      }
    } catch { /* ignore */ }

    // steers still queued when the prompt ended were never seen by the model: FIFO, so they are the last ones
    const left = session.clearQueue().steering.length;
    const attemptUndelivered = left > 0 ? live.steered.slice(-left) : [];
    const undelivered = [...carriedUndelivered, ...attemptUndelivered];
    const output = session.getLastAssistantText() ?? "";
    const session_ref = session.sessionFile ?? o.session_ref ?? "";
    if (session_ref) this.#lastSessionRef.set(o.lane, session_ref);
    session.dispose();
    if (error && !aborted) log("runner", "pi error", { run: o.ctx.run_id, err: error.slice(0, 300) });
    return { output, fullText: full, session_ref, stop: aborted ? "aborted" : error ? "error" : "done", error, usage, tools, undelivered };
  }
}
