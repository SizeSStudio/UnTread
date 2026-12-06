// LLM proxy (§办2.2, 03 proxy, R7). Only runs inside the hub process use it (pi); remote nodes never get a token (D3).
//   1. run token: random per run, stored as sha256 only, bound to {run, tier, requester}; revoked when the run ends,
//      no TTL (a run has no time limit). Bad or revoked → 401.
//   2. alias sbot-<tier> → the tier's real model, re-read from models.yaml on every request, so a mid-run model change
//      lands on the next request — always after the tool results are back (P10, IC-11). A run may use its own tier
//      and light; any other tier → 403 permission_error.
//   3. the endpoint's key from secrets.env is added here and nowhere else.
//   4. budgets only alert (R7 限5): run output line, daily cost line, per-tier daily line. Nothing is ever refused.
//   5. metering → usage (source = proxy, device_id = the run's); main/draft requests are kept gzip'd for 7 days.
//   6. when the model differs from the one the lane last used: thinking blocks are dropped and tool-call ids are
//      rewritten to the target family's shape (§办2.4).
import http from "node:http";
import { createHash, randomBytes } from "node:crypto";
import { gzipSync } from "node:zlib";
import type { Db } from "./db/db.ts";
import { alertLines, inferEndpointApi, modelsConf, tierConf, TIERS, type EndpointApi, type Tier, type TierConf } from "./config/load.ts";
import { isLoopbackHost } from "./models-probe.ts";
import { secret } from "./secrets.ts";
import { putBlob } from "./blobs.ts";
import { classifyUpstream } from "./retry.ts";
import * as notify from "./notify.ts";
import { holdNotice, IMPORT_SRC } from "./import/quiet.ts";
import { log } from "./log.ts";
import { TZ } from "./home.ts";

/** §触5.4: roles whose exact model requests are kept (7 days, readable by me only, no tool reads them) */
const CAPTURE_ROLES = new Set(["main", "draft"]);

const sha = (s: string) => createHash("sha256").update(s).digest("hex");
/** Per-run thinking override set by dispatcher (true = enable, false = suppress proxy injection); cleared on revokeRun. */
const runThinking = new Map<string, boolean>();
const DEFAULT_THINKING_BUDGET = 10_000;

export function issueToken(db: Db, o: { run_id: string; tier: Tier; requester?: string; thinking?: boolean }): string {
  const token = "run_" + randomBytes(18).toString("base64url");
  db.run("INSERT INTO run_tokens(hash, run_id, tier, requester_id, budget_output, expires) VALUES (?,?,?,?,?,NULL)",
    sha(token), o.run_id, o.tier, o.requester ?? "main", alertLines().run_output_tokens);
  if (o.thinking !== undefined) runThinking.set(o.run_id, o.thinking);
  return token;
}
export function revokeToken(db: Db, token: string) { db.run("UPDATE run_tokens SET status = 'revoked' WHERE hash = ?", sha(token)); }
export function revokeRun(db: Db, run_id: string) {
  runThinking.delete(run_id);
  db.run("UPDATE run_tokens SET status = 'revoked' WHERE run_id = ? AND status = 'active'", run_id);
}

// ───────── request shaping on a model change ─────────

type Msg = { role: string; content: unknown };
type Block = Record<string, unknown> & { type?: string };

/** Which family's tool-call id shape a model expects. undefined = leave ids alone. */
export function idFamily(model: string): { prefix: string; re: RegExp } | undefined {
  if (/claude|anthropic/i.test(model)) return { prefix: "toolu_", re: /^toolu_[A-Za-z0-9_-]+$/ };
  if (/\bgpt|\bo[1-9]\b|openai|codex/i.test(model)) return { prefix: "call_", re: /^call_[A-Za-z0-9_-]+$/ };
  return undefined;
}

/**
 * Make a request built for one model safe for another (§办2.4): thinking blocks only make sense to the model that wrote
 * them (dropped when `prevModel` differs), and tool ids get the target family's shape everywhere (tool_use.id and
 * tool_result.tool_use_id map the same way, so pairs stay paired). Pure; returns whether anything changed.
 */
export function shapeForModel(body: { messages?: Msg[] }, model: string, prevModel?: string): boolean {
  if (!Array.isArray(body.messages)) return false;
  const strip = !!prevModel && prevModel !== model;
  const fam = idFamily(model);
  const map = new Map<string, string>();
  const fix = (id: unknown): unknown => {
    if (typeof id !== "string" || !fam || fam.re.test(id)) return id;
    let n = map.get(id);
    if (!n) { n = fam.prefix + sha(id).slice(0, 24); map.set(id, n); }
    return n;
  };
  let changed = false;
  for (const m of body.messages) {
    if (!Array.isArray(m.content)) continue;
    const before = m.content.length;
    let blocks = m.content as Block[];
    if (strip && m.role === "assistant") blocks = blocks.filter((b) => b.type !== "thinking" && b.type !== "redacted_thinking");
    if (blocks.length !== before) changed = true;
    m.content = blocks.map((b) => {
      if (b.type === "tool_use" && fix(b.id) !== b.id) { changed = true; return { ...b, id: fix(b.id) }; }
      if (b.type === "tool_result" && fix(b.tool_use_id) !== b.tool_use_id) { changed = true; return { ...b, tool_use_id: fix(b.tool_use_id) }; }
      return b;
    });
  }
  return changed;
}

// ───────── metering ─────────

type Usage = { input: number; output: number; cache_read: number; cache_write: number };
const costOf = (p: TierConf["price"] | undefined, u: Usage): number | null => !p ? null :
  (u.input * p.in + u.output * p.out + u.cache_read * (p.cache_read ?? p.in * 0.1) + u.cache_write * (p.cache_write ?? p.in * 1.25)) / 1e6;

function meter() {
  let buf = "";
  const u: Usage = { input: 0, output: 0, cache_read: 0, cache_write: 0 };
  const take = (x: Record<string, any> | undefined) => {
    if (!x) return;
    if (typeof x.input_tokens === "number" && x.input_tokens > 0) u.input = x.input_tokens;
    else if (typeof x.prompt_tokens === "number" && x.prompt_tokens > 0) u.input = x.prompt_tokens;
    if (typeof x.output_tokens === "number" && x.output_tokens > 0) u.output = x.output_tokens;
    else if (typeof x.completion_tokens === "number" && x.completion_tokens > 0) u.output = x.completion_tokens;
    if (typeof x.cache_read_input_tokens === "number" && x.cache_read_input_tokens > 0) u.cache_read = x.cache_read_input_tokens;
    else if (typeof x.prompt_tokens_details?.cached_tokens === "number" && x.prompt_tokens_details.cached_tokens > 0) {
      u.cache_read = x.prompt_tokens_details.cached_tokens;
    }
    if (typeof x.cache_creation_input_tokens === "number" && x.cache_creation_input_tokens > 0) u.cache_write = x.cache_creation_input_tokens;
  };
  return {
    u,
    take,
    feed(s: string) {
      buf += s;
      for (let i; (i = buf.indexOf("\n")) >= 0;) {
        const line = buf.slice(0, i).trim();
        buf = buf.slice(i + 1);
        if (!line.startsWith("data:")) continue;
        const payload = line.slice(5).trim();
        if (!payload || payload === "[DONE]") continue;
        try { const ev = JSON.parse(payload); take(ev.message?.usage); take(ev.usage); } catch { /* not JSON */ }
      }
    },
    json(s: string) { try { take(JSON.parse(s).usage); } catch { /* not JSON */ } },
  };
}

// ───────── Anthropic Messages <-> OpenAI Chat Completions transparent adapter ─────────

export function openaiChatUrl(base: string): string {
  const clean = base.replace(/\/+$/, "");
  if (clean.endsWith("/chat/completions")) return clean;
  if (/\/v\d+[a-z0-9_-]*$/i.test(clean)) return `${clean}/chat/completions`;
  return `${clean}/v1/chat/completions`;
}

function flattenTextContent(c: unknown): string {
  if (typeof c === "string") return c;
  if (!Array.isArray(c)) return c == null ? "" : String(c);
  return (c as Block[])
    .filter((b) => b && (b.type === "text" || typeof b.text === "string"))
    .map((b) => String(b.text ?? ""))
    .join("\n");
}

function mapStopReason(finishReason: unknown): string {
  if (finishReason === "tool_calls" || finishReason === "function_call") return "tool_use";
  if (finishReason === "length") return "max_tokens";
  return "end_turn";
}

/** Convert an Anthropic `/v1/messages` request body into an OpenAI `/chat/completions` request body. */
export function anthropicToOpenAiReq(j: Record<string, unknown>): Record<string, unknown> {
  const messages: Record<string, unknown>[] = [];
  if (typeof j.system === "string" && j.system) {
    messages.push({ role: "system", content: j.system });
  } else if (Array.isArray(j.system)) {
    const sysText = flattenTextContent(j.system);
    if (sysText) messages.push({ role: "system", content: sysText });
  }

  for (const m of (Array.isArray(j.messages) ? j.messages : []) as Msg[]) {
    if (typeof m.content === "string") {
      messages.push({ role: m.role, content: m.content });
      continue;
    }
    if (!Array.isArray(m.content)) {
      messages.push({ role: m.role, content: m.content == null ? "" : String(m.content) });
      continue;
    }
    const blocks = m.content as Block[];
    if (m.role === "assistant") {
      const textParts: string[] = [];
      const toolCalls: Record<string, unknown>[] = [];
      for (const b of blocks) {
        if (!b || b.type === "thinking" || b.type === "redacted_thinking") continue;
        if (b.type === "text" && typeof b.text === "string") {
          textParts.push(b.text);
        } else if (b.type === "tool_use") {
          toolCalls.push({
            id: typeof b.id === "string" ? b.id : `call_${randomBytes(8).toString("hex")}`,
            type: "function",
            function: {
              name: String(b.name ?? ""),
              arguments: typeof b.input === "string" ? b.input : JSON.stringify(b.input ?? {}),
            },
          });
        }
      }
      const msg: Record<string, unknown> = {
        role: "assistant",
        content: textParts.length ? textParts.join("") : (toolCalls.length ? null : ""),
      };
      if (toolCalls.length) msg.tool_calls = toolCalls;
      messages.push(msg);
      continue;
    }

    // User turn: split tool_result blocks into OpenAI role="tool" messages, keep text/image in user message
    const userParts: Record<string, unknown>[] = [];
    let hasImage = false;
    for (const b of blocks) {
      if (!b) continue;
      if (b.type === "tool_result") {
        messages.push({
          role: "tool",
          tool_call_id: String(b.tool_use_id ?? ""),
          content: flattenTextContent(b.content),
        });
      } else if (b.type === "text" && typeof b.text === "string") {
        userParts.push({ type: "text", text: b.text });
      } else if (b.type === "image" && b.source && typeof b.source === "object") {
        const src = b.source as { type?: string; media_type?: string; data?: string; url?: string };
        const imgUrl = src.type === "base64" && src.data
          ? `data:${src.media_type ?? "image/png"};base64,${src.data}`
          : src.url;
        if (imgUrl) {
          hasImage = true;
          userParts.push({ type: "image_url", image_url: { url: imgUrl } });
        }
      }
    }
    if (userParts.length) {
      messages.push({
        role: m.role,
        content: hasImage ? userParts : userParts.map((p) => String(p.text ?? "")).join("\n"),
      });
    }
  }

  const out: Record<string, unknown> = {
    model: j.model,
    messages,
  };
  if (typeof j.max_tokens === "number") out.max_tokens = j.max_tokens;
  if (typeof j.temperature === "number") out.temperature = j.temperature;
  if (typeof j.top_p === "number") out.top_p = j.top_p;
  if (Array.isArray(j.stop_sequences) && j.stop_sequences.length) out.stop = j.stop_sequences;

  if (Array.isArray(j.tools) && j.tools.length) {
    out.tools = (j.tools as Record<string, unknown>[]).map((t) => ({
      type: "function",
      function: {
        name: String(t.name ?? ""),
        ...(typeof t.description === "string" ? { description: t.description } : {}),
        parameters: t.input_schema ?? { type: "object", properties: {} },
      },
    }));
  }
  if (j.tool_choice && typeof j.tool_choice === "object") {
    const tc = j.tool_choice as { type?: string; name?: string };
    if (tc.type === "auto") out.tool_choice = "auto";
    else if (tc.type === "any") out.tool_choice = "required";
    else if (tc.type === "none") out.tool_choice = "none";
    else if (tc.type === "tool" && tc.name) out.tool_choice = { type: "function", function: { name: tc.name } };
  }
  if (j.stream === true) {
    out.stream = true;
    out.stream_options = { include_usage: true };
  }
  return out;
}

/** Convert a non-streaming OpenAI Chat Completions JSON response into an Anthropic Messages JSON response. */
export function openAiToAnthropicJson(raw: Record<string, any>, fallbackModel: string): Record<string, unknown> {
  const choice = Array.isArray(raw.choices) ? raw.choices[0] : undefined;
  const msg = choice?.message ?? {};
  const content: Record<string, unknown>[] = [];
  if (typeof msg.content === "string" && msg.content.length > 0) {
    content.push({ type: "text", text: msg.content });
  }
  if (Array.isArray(msg.tool_calls)) {
    for (let i = 0; i < msg.tool_calls.length; i++) {
      const tc = msg.tool_calls[i] as { id?: string; function?: { name?: string; arguments?: string } };
      const rawArgs = tc.function?.arguments ?? "{}";
      let input: unknown = {};
      if (typeof rawArgs === "string" && rawArgs.trim()) {
        try { input = JSON.parse(rawArgs); } catch { input = { _raw: rawArgs }; }
      } else if (rawArgs && typeof rawArgs === "object") {
        input = rawArgs;
      }
      content.push({
        type: "tool_use",
        id: tc.id || `toolu_${randomBytes(8).toString("hex")}`,
        name: tc.function?.name ?? "",
        input,
      });
    }
  }
  if (!content.length) content.push({ type: "text", text: "" });

  const u = raw.usage ?? {};
  const inputTokens = Number(u.prompt_tokens ?? u.input_tokens ?? 0) || 0;
  const outputTokens = Number(u.completion_tokens ?? u.output_tokens ?? 0) || 0;
  const cacheRead = Number(u.prompt_tokens_details?.cached_tokens ?? u.cache_read_input_tokens ?? 0) || 0;
  const usage: Record<string, number> = { input_tokens: inputTokens, output_tokens: outputTokens };
  if (cacheRead > 0) usage.cache_read_input_tokens = cacheRead;

  return {
    id: typeof raw.id === "string" && raw.id ? raw.id : `msg_${randomBytes(8).toString("hex")}`,
    type: "message",
    role: "assistant",
    model: typeof raw.model === "string" && raw.model ? raw.model : fallbackModel,
    content,
    stop_reason: mapStopReason(choice?.finish_reason),
    stop_sequence: null,
    usage,
  };
}

function sseEvent(event: string, data: Record<string, unknown>): Uint8Array {
  return new TextEncoder().encode(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`);
}

/** Translate an OpenAI Chat Completions SSE stream into an Anthropic Messages SSE stream (with tool_calls & usage). */
export async function* translateOpenAiSse(
  chunks: AsyncIterable<Uint8Array>,
  fallbackModel: string,
): AsyncGenerator<Uint8Array> {
  const dec = new TextDecoder();
  let buf = "";
  let started = false;
  let msgId = `msg_${randomBytes(8).toString("hex")}`;
  let model = fallbackModel;
  let nextBlockIdx = 0;
  let textBlockIdx: number | null = null;
  const toolBlocks = new Map<number, { blockIdx: number; id: string; name: string }>();
  let stopReason = "end_turn";
  let inputTokens = 0;
  let outputTokens = 0;
  let cacheRead = 0;

  const ensureStart = () => {
    if (started) return [];
    started = true;
    return [sseEvent("message_start", {
      type: "message_start",
      message: {
        id: msgId, type: "message", role: "assistant", model,
        content: [], stop_reason: null, stop_sequence: null,
        usage: { input_tokens: inputTokens, output_tokens: 0 },
      },
    })];
  };

  for await (const chunk of chunks) {
    buf += dec.decode(chunk, { stream: true });
    let nl: number;
    while ((nl = buf.indexOf("\n")) >= 0) {
      const line = buf.slice(0, nl).trim();
      buf = buf.slice(nl + 1);
      if (!line.startsWith("data:")) continue;
      const payload = line.slice(5).trim();
      if (!payload || payload === "[DONE]") continue;
      let ev: Record<string, any>;
      try { ev = JSON.parse(payload); } catch { continue; }
      if (typeof ev.id === "string" && ev.id) msgId = ev.id;
      if (typeof ev.model === "string" && ev.model) model = ev.model;

      if (ev.usage && typeof ev.usage === "object") {
        if (typeof ev.usage.prompt_tokens === "number") inputTokens = ev.usage.prompt_tokens;
        else if (typeof ev.usage.input_tokens === "number") inputTokens = ev.usage.input_tokens;
        if (typeof ev.usage.completion_tokens === "number") outputTokens = ev.usage.completion_tokens;
        else if (typeof ev.usage.output_tokens === "number") outputTokens = ev.usage.output_tokens;
        if (typeof ev.usage.prompt_tokens_details?.cached_tokens === "number") {
          cacheRead = ev.usage.prompt_tokens_details.cached_tokens;
        }
      }

      const choice = Array.isArray(ev.choices) ? ev.choices[0] : undefined;
      if (!choice) continue;
      if (choice.finish_reason) stopReason = mapStopReason(choice.finish_reason);
      const delta = choice.delta as Record<string, any> | undefined;
      if (!delta) continue;

      for (const out of ensureStart()) yield out;

      if (typeof delta.content === "string" && delta.content.length > 0) {
        if (textBlockIdx === null) {
          textBlockIdx = nextBlockIdx++;
          yield sseEvent("content_block_start", {
            type: "content_block_start", index: textBlockIdx, content_block: { type: "text", text: "" },
          });
        }
        yield sseEvent("content_block_delta", {
          type: "content_block_delta", index: textBlockIdx, delta: { type: "text_delta", text: delta.content },
        });
      }

      if (Array.isArray(delta.tool_calls)) {
        if (textBlockIdx !== null) {
          yield sseEvent("content_block_stop", { type: "content_block_stop", index: textBlockIdx });
          textBlockIdx = null;
        }
        for (const tc of delta.tool_calls as Array<{ index?: number; id?: string; function?: { name?: string; arguments?: string } }>) {
          const idx = typeof tc.index === "number" ? tc.index : 0;
          let slot = toolBlocks.get(idx);
          if (!slot) {
            slot = {
              blockIdx: nextBlockIdx++,
              id: tc.id || `toolu_${randomBytes(8).toString("hex")}`,
              name: tc.function?.name ?? "",
            };
            toolBlocks.set(idx, slot);
            yield sseEvent("content_block_start", {
              type: "content_block_start",
              index: slot.blockIdx,
              content_block: { type: "tool_use", id: slot.id, name: slot.name, input: {} },
            });
          } else {
            if (tc.id) slot.id = tc.id;
            if (tc.function?.name) slot.name += tc.function.name;
          }
          if (typeof tc.function?.arguments === "string" && tc.function.arguments.length > 0) {
            yield sseEvent("content_block_delta", {
              type: "content_block_delta",
              index: slot.blockIdx,
              delta: { type: "input_json_delta", partial_json: tc.function.arguments },
            });
          }
        }
      }
    }
  }

  for (const out of ensureStart()) yield out;
  if (textBlockIdx !== null) {
    yield sseEvent("content_block_stop", { type: "content_block_stop", index: textBlockIdx });
  }
  for (const slot of [...toolBlocks.values()].sort((a, b) => a.blockIdx - b.blockIdx)) {
    yield sseEvent("content_block_stop", { type: "content_block_stop", index: slot.blockIdx });
  }
  const finalUsage: Record<string, number> = { input_tokens: inputTokens, output_tokens: outputTokens };
  if (cacheRead > 0) finalUsage.cache_read_input_tokens = cacheRead;
  yield sseEvent("message_delta", {
    type: "message_delta",
    delta: { stop_reason: stopReason, stop_sequence: null },
    usage: finalUsage,
  });
  yield sseEvent("message_stop", { type: "message_stop" });
}

const dayKey = (now = Date.now()) => new Date(now).toLocaleString("sv-SE", { timeZone: TZ }).slice(0, 10);
const startOfDay = (now = Date.now()) => {
  const d = dayKey(now), shown = Date.parse(new Date(now).toLocaleString("sv-SE", { timeZone: TZ }).replace(" ", "T") + "Z");
  return now - (shown - Date.parse(d + "T00:00:00Z"));
};

/** R7: each line alerts once (per token, per day), through the admin outlet. Never refuses. */
async function checkLines(db: Db, t: { hash: string; run_id: string; tier: string; budget_output: number; requester_id?: string | null }, spent: number) {
  const lines = alertLines(), day = dayKey(), once = (k: string) => {
    if (db.kvGet(k)) return false;
    db.kvSet(k, String(Date.now()));
    return true;
  };
  const say: string[] = [];
  if (t.budget_output > 0 && spent >= t.budget_output && once(`proxy.alert.run:${t.hash.slice(0, 16)}`))
    say.push(`run ${t.run_id} 输出已到 ${spent} tokens，过了单 run 告警线 ${t.budget_output}。照常跑，没拦。`);
  if (lines.daily_cost) {
    const c = db.one<{ c: number }>("SELECT COALESCE(SUM(cost), 0) AS c FROM usage WHERE ts >= ?", startOfDay())!.c;
    if (c >= lines.daily_cost && once(`proxy.alert.daily:${day}`)) say.push(`今天模型花费 $${c.toFixed(2)}，过了全天告警线 $${lines.daily_cost}。照常跑，没拦。`);
  }
  const tl = lines.tier_daily[t.tier as Tier];
  if (tl) {
    const n = db.one<{ n: number }>("SELECT COUNT(*) AS n FROM usage WHERE tier = ? AND ts >= ? AND source = 'proxy'", t.tier, startOfDay())!.n;
    if (n >= tl && once(`proxy.alert.tier:${t.tier}:${day}`)) say.push(`今天 ${t.tier} 档已调用 ${n} 次，过了告警线 ${tl}。照常跑，没拦。`);
  }
  // a request from `sbot import` arrives outside its quiet context; its lines wait in `sbot import status` like the rest
  for (const s of say) { log("proxy", "alert line reached", { run: t.run_id }); if (t.requester_id === IMPORT_SRC) holdNotice(s); else await notify.admin(s); }
}

// ───────── the server ─────────

const deny = (res: http.ServerResponse, status: number, type: string, message: string) =>
  res.writeHead(status, { "content-type": "application/json" }).end(JSON.stringify({ type: "error", error: { type, message } }));

function tokenOf(req: http.IncomingMessage) {
  const a = req.headers["authorization"];
  if (typeof a === "string" && a.startsWith("Bearer ")) return a.slice(7);
  const k = req.headers["x-api-key"];
  return typeof k === "string" ? k : undefined;
}

const readBody = (req: http.IncomingMessage) => new Promise<Buffer>((ok, bad) => {
  const parts: Buffer[] = [];
  req.on("data", (c: Buffer) => parts.push(c)).on("end", () => ok(Buffer.concat(parts))).on("error", bad);
});

export interface ModelCooldown {
  until: number;
  reason: string;
}

export interface ProxyOpts {
  cooldowns?: Map<string, ModelCooldown>;
  now?: () => number;
  /** Per-attempt upstream timeout (headers + idle between chunks) in ms. Defaults to DEFAULT_UPSTREAM_TIMEOUT_MS. */
  upstreamTimeoutMs?: number;
}

const DEFAULT_429_COOLDOWN_MS = 60_000;
const DEFAULT_OUTAGE_COOLDOWN_MS = 30_000;
const DEFAULT_LIMIT_COOLDOWN_MS = 5 * 60_000;
const MAX_COOLDOWN_MS = 6 * 3600_000;
export const DEFAULT_UPSTREAM_TIMEOUT_MS = 120_000;

const isOutageStatus = (status: number): boolean => status >= 500 && status <= 599;

export const cooldownKey = (endpoint: string, model: string): string => `${endpoint}\0${model}`;

/** Parse HTTP `Retry-After` header (delta-seconds or HTTP-date) into cooldown milliseconds. */
export function parseRetryAfterMs(header: string | null | undefined, now = Date.now()): number | undefined {
  if (!header) return undefined;
  const trimmed = header.trim();
  if (!trimmed) return undefined;
  if (/^\d+(?:\.\d+)?$/.test(trimmed)) {
    const secs = Number(trimmed);
    if (!Number.isFinite(secs) || secs <= 0) return undefined;
    return Math.max(1_000, Math.min(MAX_COOLDOWN_MS, Math.ceil(secs * 1000)));
  }
  const at = Date.parse(trimmed);
  if (!Number.isFinite(at) || at <= now) return undefined;
  return Math.max(1_000, Math.min(MAX_COOLDOWN_MS, at - now));
}

/** A usage limit can come as an HTTP error or as the first event of a 200 stream: read just enough to tell. */
async function peekLimit(
  up: Response,
  now = Date.now(),
  opts?: { signal?: AbortSignal; onChunk?: () => void },
): Promise<{
  limited: boolean;
  rateLimited: boolean;
  outage: boolean;
  resetAt?: number;
  retryAfterMs?: number;
  reason?: string;
  chunks: AsyncIterable<Uint8Array> | null;
  drop: () => void;
}> {
  const retryAfterMs = parseRetryAfterMs(up.headers.get("retry-after"), now);
  const sse = (up.headers.get("content-type") ?? "").includes("event-stream");
  const outage = isOutageStatus(up.status);
  if (!up.body || (up.ok && !sse)) {
    const rateLimited = up.status === 429;
    return {
      limited: false,
      rateLimited,
      outage,
      retryAfterMs,
      ...(rateLimited
        ? { reason: retryAfterMs ? `HTTP 429 (Retry-After ${Math.ceil(retryAfterMs / 1000)}s)` : "HTTP 429 rate limit" }
        : outage
          ? { reason: retryAfterMs ? `HTTP ${up.status} (Retry-After ${Math.ceil(retryAfterMs / 1000)}s)` : `HTTP ${up.status} upstream outage` }
          : {}),
      chunks: up.body as unknown as AsyncIterable<Uint8Array> | null,
      drop: () => {},
    };
  }
  const reader = up.body.getReader(), head: Uint8Array[] = [], dec = new TextDecoder();
  let text = "", ended = false;
  while (text.length < 64_000 && (!up.ok || !/data:[^\n]*\n\r?\n/.test(text))) {
    let r;
    try { r = await reader.read(); } catch (e) {
      if (opts?.signal?.aborted) throw e;
      break;
    }
    if (r.done) { ended = true; break; }
    opts?.onChunk?.();
    head.push(r.value);
    text += dec.decode(r.value, { stream: true });
  }
  const classified = (!up.ok || /"type"\s*:\s*"error"/.test(text)) ? classifyUpstream(text, now) : undefined;
  const limited = classified?.kind === "limit";
  const rateLimited = up.status === 429;
  const resetAt = classified?.kind === "limit" ? classified.resetAt : undefined;
  const reason = limited
    ? "usage limit"
    : rateLimited
      ? (retryAfterMs ? `HTTP 429 (Retry-After ${Math.ceil(retryAfterMs / 1000)}s)` : "HTTP 429 rate limit")
      : outage
        ? (retryAfterMs ? `HTTP ${up.status} (Retry-After ${Math.ceil(retryAfterMs / 1000)}s)` : `HTTP ${up.status} upstream outage`)
        : undefined;
  return {
    limited,
    rateLimited,
    outage,
    resetAt,
    retryAfterMs,
    reason,
    drop: () => { void reader.cancel().catch(() => {}); },
    chunks: (async function* () {
      yield* head;
      while (!ended) { const { value, done } = await reader.read(); if (done) return; yield value; }
    })(),
  };
}

type TokenRow = { hash: string; run_id: string; tier: string; requester_id: string; budget_output: number; spent_output: number; status: string };

type UpstreamAttempt = {
  response: Response;
  signal: AbortSignal;
  touch: () => void;
  cleanup: () => void;
  timedOut: () => boolean;
};

const isTimeoutErr = (e: unknown): boolean =>
  Boolean((e as { isUpstreamTimeout?: boolean } | null)?.isUpstreamTimeout);

function touchStream(src: AsyncIterable<Uint8Array> | null, touch: () => void): AsyncIterable<Uint8Array> | null {
  if (!src) return null;
  return (async function* () {
    for await (const c of src) {
      touch();
      yield c;
    }
  })();
}

export function proxyHandler(db: Db, blobs: string, opts: ProxyOpts = {}) {
  const cooldowns = opts.cooldowns ?? new Map<string, ModelCooldown>();
  const nowFn = opts.now ?? Date.now;
  const timeoutMs = opts.upstreamTimeoutMs ?? DEFAULT_UPSTREAM_TIMEOUT_MS;

  return async function handle(req: http.IncomingMessage, res: http.ServerResponse) {
    const url = req.url ?? "/";
    if (!url.startsWith("/llm/")) return deny(res, 404, "not_found_error", "not found");
    const token = tokenOf(req);
    const t = token ? db.one<TokenRow>("SELECT * FROM run_tokens WHERE hash = ?", sha(token)) : undefined;
    if (!t || t.status !== "active") return deny(res, 401, "authentication_error", "bad or revoked run token");

    const raw = await readBody(req);
    let body: Buffer | undefined = req.method === "GET" || req.method === "HEAD" ? undefined : raw;
    let tier = t.tier as Tier, j: Record<string, unknown> & { messages?: Msg[] } | undefined;
    const run = db.one<{ role: string | null; lane: string | null; device_id: string | null }>("SELECT role, lane, device_id FROM runs WHERE id = ?", t.run_id);
    if (raw.length && req.method === "POST") {
      try { j = JSON.parse(raw.toString("utf8")); } catch { return deny(res, 400, "invalid_request_error", "body is not JSON"); }
      const asked = typeof j!.model === "string" ? j!.model : "";
      const m = /^(?:ut|sbot)-(chat|work|light|expert|bulk)$/.exec(asked);
      if (m) {
        if (m[1] !== t.tier && m[1] !== "light") return deny(res, 403, "permission_error", `run token is for tier ${t.tier}, not ${m[1]}`);
        tier = m[1] as Tier;
      } else {
        log("proxy", "unmapped model name, using light", { run: t.run_id });
        tier = "light";
      }
    }
    let tc: TierConf;
    try { tc = tierConf(tier); } catch { return deny(res, 500, "api_error", `tier ${tier} not configured`); }
    const cfg = modelsConf();
    const isMessagesPost = Boolean(j && /^\/llm(?:\/v1)?\/messages(?:\?|$)/.test(url));

    const target = (name: string) => {
      const ep = cfg.endpoints?.[name];
      if (!ep) return undefined;
      const key = ep.key_ref ? secret(ep.key_ref) : undefined;
      // base_url may be "secret:NAME" when the endpoint itself shouldn't sit in the agent-readable config repo
      const base = ep.base_url.startsWith("secret:") ? secret(ep.base_url.slice(7)) : ep.base_url;
      if (!base) return undefined;
      let loopback = false;
      try { loopback = isLoopbackHost(new URL(base).hostname); } catch { return undefined; }
      // Local Ollama / LM Studio loopback endpoints may run without an API key
      if (!key && !loopback) return undefined;
      const api: EndpointApi = inferEndpointApi(ep, base);
      const headers: Record<string, string> = {};
      const strip = new Set(["host", "authorization", "x-api-key", "content-length", "connection"]);
      if (api === "openai") {
        strip.add("anthropic-version");
        strip.add("anthropic-beta");
        strip.add("x-stainless-arch");
        strip.add("x-stainless-lang");
        strip.add("x-stainless-os");
        strip.add("x-stainless-package-version");
        strip.add("x-stainless-runtime");
        strip.add("x-stainless-runtime-version");
      }
      for (const [k, v] of Object.entries(req.headers)) {
        if (typeof v !== "string" || strip.has(k.toLowerCase())) continue;
        headers[k] = v;
      }
      if (api === "openai") headers["content-type"] = "application/json";
      if (key) {
        if (ep.auth === "x-api-key" && api !== "openai") headers["x-api-key"] = key;
        else headers["authorization"] = `Bearer ${key}`;
      }
      const upstreamUrl = api === "openai" && isMessagesPost
        ? openaiChatUrl(base)
        : base.replace(/\/$/, "") + url.slice("/llm".length);
      return { url: upstreamUrl, headers, api };
    };

    const primary = target(tc.endpoint);
    if (!primary) return deny(res, 500, "api_error", `endpoint for tier ${tier} not configured`);

    const prevModel = run?.lane ? db.one<{ model: string | null }>("SELECT model FROM sessions WHERE key = ?", run.lane)?.model ?? undefined : undefined;
    const buildPayload = (modelName: string, api: EndpointApi): Buffer | undefined => {
      if (!j) return body;
      const cloned: Record<string, unknown> & { messages?: Msg[] } = structuredClone(j);
      cloned.model = modelName;
      shapeForModel(cloned, modelName, prevModel);
      if (api === "openai" && isMessagesPost) {
        // Never inject Anthropic-only `thinking` parameter into OpenAI Chat Completions requests
        delete cloned.thinking;
        return Buffer.from(JSON.stringify(anthropicToOpenAiReq(cloned)));
      }
      // Per-turn thinking override coordinated with PiRunner (which keeps thinkingLevel: "off" so max_tokens is never
      // double-inflated): false suppresses proxy auto-injection; true enables thinking once; undefined follows models.yaml.
      const wantThinking = runThinking.get(t.run_id);
      if (wantThinking === false) {
        delete cloned.thinking;
      } else if (wantThinking === true) {
        if (cloned.thinking === undefined) {
          const budget = tc.thinking_budget ?? DEFAULT_THINKING_BUDGET;
          cloned.thinking = { type: "enabled", budget_tokens: budget };
          cloned.max_tokens = (typeof cloned.max_tokens === "number" ? cloned.max_tokens : 4000) + budget;
        }
      } else if (tc.thinking_budget && cloned.thinking === undefined) {
        cloned.thinking = { type: "enabled", budget_tokens: tc.thinking_budget };
        cloned.max_tokens = (typeof cloned.max_tokens === "number" ? cloned.max_tokens : 4000) + tc.thinking_budget;
      }
      return Buffer.from(JSON.stringify(cloned));
    };

    body = buildPayload(tc.model, primary.api);
    // Propagate client disconnect (`res` close before writableEnded) to upstream fetch/streams.
    const clientAc = new AbortController();
    const onResClose = () => {
      if (!res.writableEnded) clientAc.abort(new Error("client disconnected"));
    };
    res.once("close", onResClose);
    if (res.destroyed && !res.writableEnded) clientAc.abort(new Error("client disconnected"));

    let activeAttempt: UpstreamAttempt | undefined;
    try {
      const send = async (to: NonNullable<ReturnType<typeof target>>, b: Buffer | undefined): Promise<UpstreamAttempt> => {
        if (clientAc.signal.aborted) throw clientAc.signal.reason ?? new Error("client disconnected");
        const ac = new AbortController();
        let didTimeout = false;
        let timer: ReturnType<typeof setTimeout> | undefined;
        const disarm = () => {
          if (timer !== undefined) { clearTimeout(timer); timer = undefined; }
        };
        const arm = () => {
          disarm();
          if (timeoutMs > 0 && Number.isFinite(timeoutMs)) {
            timer = setTimeout(() => {
              didTimeout = true;
              ac.abort(new Error(`upstream timeout after ${timeoutMs}ms`));
            }, timeoutMs);
            timer.unref?.();
          }
        };
        const onClientAbort = () => {
          disarm();
          ac.abort(clientAc.signal.reason ?? new Error("client disconnected"));
        };
        clientAc.signal.addEventListener("abort", onClientAbort, { once: true });
        const cleanup = () => {
          disarm();
          clientAc.signal.removeEventListener("abort", onClientAbort);
        };
        arm();
        try {
          const response = await fetch(to.url, { method: req.method, headers: to.headers, body: b, signal: ac.signal });
          arm();
          return { response, signal: ac.signal, touch: arm, cleanup, timedOut: () => didTimeout };
        } catch (e) {
          cleanup();
          if (didTimeout) throw Object.assign(new Error(`upstream timeout after ${timeoutMs}ms`), { isUpstreamTimeout: true });
          throw e;
        }
      };

      const book = (status: number, endpoint: string, model: string, u: Usage, cost: number | null, ms: number) =>
        Number(db.run(`INSERT INTO usage(ts, source, device_id, run_id, tier, endpoint, model, requester_id, input_tokens, output_tokens, cache_read, cache_write, cost, status, ms)
                       VALUES (?, 'proxy', ?,?,?,?,?,?,?,?,?,?,?,?,?)`, Date.now(), run?.device_id ?? null, t.run_id, tier, endpoint, model, t.requester_id,
          u.input, u.output, u.cache_read, u.cache_write, cost, status, ms).lastInsertRowid);

      const primaryKey = cooldownKey(tc.endpoint, tc.model);
      const fb = tc.fallback as { model?: string; endpoint?: string; price?: TierConf["price"] } | undefined;
      const now = nowFn();
      const activeCooldown = cooldowns.get(primaryKey);
      if (activeCooldown && activeCooldown.until <= now) {
        cooldowns.delete(primaryKey);
      }

      let t0 = Date.now();
      let up: Response | undefined;
      let used = { endpoint: tc.endpoint, model: tc.model, price: tc.price, api: primary.api };
      let chunks: AsyncIterable<Uint8Array> | null = null;
      let triedFallback = false;

      const tryFallback = async (primaryStatus: number | null, reason: string, cooldownUntil: number): Promise<boolean> => {
        if (!fb?.model || !j || triedFallback) return false;
        triedFallback = true;
        const endpoint = fb.endpoint ?? tc.endpoint;
        const to = target(endpoint);
        const b2 = to ? buildPayload(fb.model, to.api) : undefined;
        if (!to) return false;
        activeAttempt?.touch();
        let altAttempt: UpstreamAttempt | undefined;
        try {
          altAttempt = await send(to, b2);
          if (!altAttempt.response.ok) {
            log("proxy", "fallback refused too", { tier, status: altAttempt.response.status });
            await altAttempt.response.body?.cancel().catch(() => {});
            altAttempt.cleanup();
            activeAttempt?.touch();
            return false;
          }
        } catch (e) {
          altAttempt?.cleanup();
          activeAttempt?.touch();
          if (!clientAc.signal.aborted) {
            log("proxy", "fallback unreachable", { tier, err: String((e as Error)?.message ?? e).slice(0, 200) });
          }
          return false;
        }
        if (primaryStatus != null) {
          book(primaryStatus, tc.endpoint, tc.model, { input: 0, output: 0, cache_read: 0, cache_write: 0 }, null, Date.now() - t0);
        }
        log("proxy", "using the tier's fallback", {
          tier, run: t.run_id, primary: tc.model, fallback: fb.model, reason, cooldownUntil,
        });
        activeAttempt?.cleanup();
        activeAttempt = altAttempt;
        t0 = Date.now();
        up = altAttempt.response;
        chunks = altAttempt.response.body as unknown as AsyncIterable<Uint8Array> | null;
        body = b2;
        used = { endpoint, model: fb.model, price: fb.price ?? tc.price, api: to.api };
        return true;
      };

      // If primary (endpoint, model) is in cooldown and a fallback exists, route directly to fallback
      // without burning a doomed primary round-trip.
      if (fb?.model && j && activeCooldown && activeCooldown.until > now) {
        const fbEndpoint = fb.endpoint ?? tc.endpoint;
        const fbTarget = target(fbEndpoint);
        if (fbTarget) {
          triedFallback = true;
          const fbBody = buildPayload(fb.model, fbTarget.api);
          try {
            const altAttempt = await send(fbTarget, fbBody);
            if (altAttempt.response.ok) {
              log("proxy", "primary in cooldown, routed directly to fallback", {
                tier,
                run: t.run_id,
                primary: tc.model,
                fallback: fb.model,
                until: activeCooldown.until,
                reason: activeCooldown.reason,
              });
              activeAttempt = altAttempt;
              up = altAttempt.response;
              chunks = altAttempt.response.body as unknown as AsyncIterable<Uint8Array> | null;
              body = fbBody;
              used = { endpoint: fbEndpoint, model: fb.model, price: fb.price ?? tc.price, api: fbTarget.api };
            } else {
              log("proxy", "cooldown fallback refused; trying primary", { tier, status: altAttempt.response.status });
              await altAttempt.response.body?.cancel().catch(() => {});
              altAttempt.cleanup();
            }
          } catch (e) {
            if (clientAc.signal.aborted) {
              if (!res.writableEnded) res.end();
              return;
            }
            log("proxy", "cooldown fallback unreachable; trying primary", { tier, err: String((e as Error)?.message ?? e).slice(0, 200) });
          }
        }
      }

      if (!up) {
        let primaryAttempt: UpstreamAttempt | undefined;
        try {
          primaryAttempt = await send(primary, body);
          activeAttempt = primaryAttempt;
        } catch (e) {
          if (clientAc.signal.aborted) {
            log("proxy", "client disconnected before upstream response", { run: t.run_id, tier });
            if (!res.writableEnded) res.end();
            return;
          }
          const timedOut = isTimeoutErr(e);
          const errMsg = String((e as Error)?.message ?? e).slice(0, 200);
          const checkNow = nowFn();
          const until = checkNow + DEFAULT_OUTAGE_COOLDOWN_MS;
          const reason = timedOut ? `upstream timeout (${timeoutMs}ms)` : `upstream network error: ${errMsg.slice(0, 80)}`;
          cooldowns.set(primaryKey, { until, reason });
          log("proxy", timedOut ? "upstream timeout" : "upstream unreachable", { run: t.run_id, tier, err: errMsg });
          const switched = await tryFallback(timedOut ? 504 : 502, reason, until);
          if (!switched) {
            if (clientAc.signal.aborted) {
              if (!res.writableEnded) res.end();
              return;
            }
            return deny(res, timedOut ? 504 : 502, "api_error", timedOut ? "upstream timeout" : "upstream unreachable");
          }
        }

        if (!up && primaryAttempt) {
          up = primaryAttempt.response;
          chunks = up.body as unknown as AsyncIterable<Uint8Array> | null;

          if (fb?.model && j) {
            const checkNow = nowFn();
            let seen: Awaited<ReturnType<typeof peekLimit>>;
            try {
              seen = await peekLimit(up, checkNow, { signal: primaryAttempt.signal, onChunk: primaryAttempt.touch });
            } catch (e) {
              if (clientAc.signal.aborted) {
                log("proxy", "client disconnected during upstream peek", { run: t.run_id, tier });
                if (!res.writableEnded) res.end();
                return;
              }
              const timedOut = primaryAttempt.timedOut() || isTimeoutErr(e);
              const until = checkNow + DEFAULT_OUTAGE_COOLDOWN_MS;
              const reason = timedOut ? `upstream timeout (${timeoutMs}ms)` : `upstream stream error: ${String((e as Error)?.message ?? e).slice(0, 80)}`;
              cooldowns.set(primaryKey, { until, reason });
              log("proxy", timedOut ? "upstream timeout during peek" : "upstream peek error", { run: t.run_id, tier });
              const switched = await tryFallback(timedOut ? 504 : 502, reason, until);
              if (!switched) {
                if (clientAc.signal.aborted) {
                  if (!res.writableEnded) res.end();
                  return;
                }
                return deny(res, timedOut ? 504 : 502, "api_error", timedOut ? "upstream timeout" : "upstream unreachable");
              }
              seen = { limited: false, rateLimited: false, outage: false, chunks, drop: () => {} };
            }

            if (up === primaryAttempt.response) {
              chunks = seen.chunks;
              if (seen.limited || seen.rateLimited || seen.outage) {
                const until = seen.retryAfterMs !== undefined
                  ? checkNow + seen.retryAfterMs
                  : seen.resetAt && seen.resetAt > checkNow
                    ? Math.min(seen.resetAt, checkNow + MAX_COOLDOWN_MS)
                    : checkNow + (seen.limited ? DEFAULT_LIMIT_COOLDOWN_MS : seen.rateLimited ? DEFAULT_429_COOLDOWN_MS : DEFAULT_OUTAGE_COOLDOWN_MS);
                const reason = seen.reason ?? (seen.outage ? `HTTP ${up.status} upstream outage` : "rate/usage limit");
                cooldowns.set(primaryKey, { until, reason });

                const switched = await tryFallback(up.ok ? 429 : up.status, reason, until);
                if (switched) {
                  seen.drop();
                } else if (clientAc.signal.aborted) {
                  seen.drop();
                  if (!res.writableEnded) res.end();
                  return;
                }
              } else if (up.ok) {
                cooldowns.delete(primaryKey);
              }
            }
          } else if (up.status === 429 || isOutageStatus(up.status)) {
            const checkNow = nowFn();
            const ra = parseRetryAfterMs(up.headers.get("retry-after"), checkNow);
            const fallbackMs = up.status === 429 ? DEFAULT_429_COOLDOWN_MS : DEFAULT_OUTAGE_COOLDOWN_MS;
            cooldowns.set(primaryKey, {
              until: checkNow + (ra ?? fallbackMs),
              reason: ra
                ? `HTTP ${up.status} (Retry-After ${Math.ceil(ra / 1000)}s)`
                : up.status === 429 ? "HTTP 429 rate limit" : `HTTP ${up.status} upstream outage`,
            });
          } else if (up.ok) {
            cooldowns.delete(primaryKey);
          }
        }
      }

      if (!up) return deny(res, 502, "api_error", "upstream unreachable");
      const finalUp = up;
      const m = meter();
      const upContentType = finalUp.headers.get("content-type") ?? "";
      const isOpenAiMessages = used.api === "openai" && isMessagesPost;
      const sse = upContentType.includes("event-stream");
      const dec = new TextDecoder();
      let text = "";
      const watchedChunks = touchStream(chunks, () => activeAttempt?.touch());

      try {
        if (isOpenAiMessages && finalUp.ok && sse) {
          res.writeHead(finalUp.status, { "content-type": "text/event-stream; charset=utf-8", "cache-control": "no-cache" });
          if (watchedChunks) {
            for await (const evChunk of translateOpenAiSse(watchedChunks, used.model)) {
              res.write(evChunk);
              m.feed(dec.decode(evChunk, { stream: true }));
            }
          }
        } else if (isOpenAiMessages) {
          if (watchedChunks) {
            for await (const c of watchedChunks) text += dec.decode(c, { stream: true });
          }
          text += dec.decode();
          if (finalUp.ok) {
            let parsed: Record<string, any> = {};
            try { parsed = JSON.parse(text); } catch { /* non-JSON fallback */ }
            const anth = openAiToAnthropicJson(parsed, used.model);
            m.take(anth.usage as Record<string, any>);
            res.writeHead(finalUp.status, { "content-type": "application/json" });
            res.write(JSON.stringify(anth));
          } else {
            let errBody: string;
            try {
              const p = JSON.parse(text) as { type?: string; error?: { type?: string; message?: string } | string; message?: string };
              if (p?.type === "error" && p.error) {
                errBody = text;
              } else {
                const msg = typeof p?.error === "string" ? p.error : p?.error?.message ?? p?.message ?? text.slice(0, 300);
                const errType = typeof p?.error === "object" && p.error?.type ? p.error.type : "api_error";
                errBody = JSON.stringify({ type: "error", error: { type: errType, message: msg } });
              }
            } catch {
              errBody = JSON.stringify({ type: "error", error: { type: "api_error", message: text.slice(0, 300) || `HTTP ${finalUp.status}` } });
            }
            res.writeHead(finalUp.status, { "content-type": "application/json" });
            res.write(errBody);
          }
        } else {
          const out: Record<string, string> = {};
          finalUp.headers.forEach((v, k) => { if (!["content-encoding", "content-length", "transfer-encoding"].includes(k)) out[k] = v; });
          res.writeHead(finalUp.status, out);
          if (watchedChunks) for await (const c of watchedChunks) {
            res.write(c);
            const s = dec.decode(c, { stream: true });
            if (sse) m.feed(s); else text += s;
          }
          if (!sse) m.json(text);
        }
      } catch (e) {
        if (clientAc.signal.aborted) {
          log("proxy", "client disconnected mid-stream", { run: t.run_id, tier });
        } else if (activeAttempt?.timedOut() || isTimeoutErr(e)) {
          log("proxy", "upstream stream timed out", { run: t.run_id, tier });
        } else {
          throw e;
        }
      } finally {
        activeAttempt?.cleanup();
        res.end();
        const cost = costOf(used.price, m.u);
        const keep = !!body?.length && (t.requester_id === "draft" || CAPTURE_ROLES.has(run?.role ?? ""));
        const gz = keep ? gzipSync(body!) : undefined;
        const ref = gz ? putBlob(blobs, gz) : undefined;
        const spent = db.tx(() => {
          const uid = book(finalUp.status, used.endpoint, used.model, m.u, cost, Date.now() - t0);
          db.run("UPDATE run_tokens SET spent_output = spent_output + ? WHERE hash = ?", m.u.output, t.hash);
          if (ref) db.run("INSERT INTO requests(ts, run_id, usage_id, tier, model, bytes, body_ref) VALUES (?,?,?,?,?,?,?)", t0, t.run_id, uid, tier, used.model, gz!.length, ref);
          // the lane's last model, so the next request knows whether the model changed (thinking blocks)
          if (finalUp.ok && run?.lane) db.run("UPDATE sessions SET model = ? WHERE key = ?", used.model, run.lane);
          return t.spent_output + m.u.output;
        });
        await checkLines(db, t, spent);
      }
    } finally {
      activeAttempt?.cleanup();
      res.off("close", onResClose);
    }
  };
}

export const proxyPort = (env: NodeJS.ProcessEnv = process.env) =>
  Number(env.UT_PROXY_PORT ?? env.UT_PORT ?? env.SBOT_PROXY_PORT ?? env.SBOT_PORT ?? 7811);

export function startProxy(db: Db, blobs: string, port = proxyPort(), opts: ProxyOpts = {}): Promise<http.Server> {
  const handle = proxyHandler(db, blobs, opts);
  const server = http.createServer((req, res) => {
    handle(req, res).catch((e) => {
      log("proxy", "handler error", { err: String((e as Error)?.message ?? e).slice(0, 200) });
      if (!res.headersSent) deny(res, 500, "api_error", "proxy error"); else res.end();
    });
  });
  return new Promise((ok, bad) => {
    server.once("error", bad);
    server.listen(port, "127.0.0.1", () => {
      server.off("error", bad);
      let tiers: string[] = [];
      try { tiers = [...TIERS, "bulk" as const].filter((x) => modelsConf().tiers?.[x]); } catch { /* models.yaml not filled in yet */ }
      log("proxy", "listening", { port: (server.address() as { port: number }).port, tiers });
      ok(server);
    });
  });
}
