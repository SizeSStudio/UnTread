// One-shot MCP connectivity tester (stdio + Streamable HTTP / legacy SSE) and HTTP credential hygiene helpers.
// - Stdio: spawns with a strictly stripped environment + resolved non-own secrets & host_env_refs,
//   runs JSON-RPC `initialize` -> `notifications/initialized` -> `tools/list`, and kills child in `finally` within 15s.
// - HTTP / SSE: enforces `sameOriginFetch` (refusing cross-origin redirects) and `ownHeadersOnly` (stripping
//   configured server headers on any cross-origin request), and exports `createRefreshDedupingFetch` for OAuth reuse.
// - Never invokes any tool (`tools/call` is never sent). Masks every known secret before returning errors or metadata.
import { spawn, type ChildProcess } from "node:child_process";
import process from "node:process";
import { isOwnSecret, ownSecrets } from "../config/own-secrets.ts";
import { scrubDiagnosticText } from "../diagnostics/store.ts";
import { secret } from "../secrets.ts";

export const DEFAULT_MCP_TEST_TIMEOUT_MS = 15_000;
const MAX_RETURNED_TOOLS = 100;
const MAX_ERROR_LEN = 300;
const MAX_STDERR_BYTES = 4096;
const MAX_REDIRECT_HOPS = 5;
const PROTOCOL_VERSION = "2025-03-26";

const HEADER_NAME_RE = /^[!#$%&'*+.^\w`|~-]+$/;
const ENV_NAME_RE = /^[A-Za-z_][A-Za-z0-9_]*$/;

const SAFE_BASE_ENV_KEYS = [
  "PATH",
  "HOME",
  "USER",
  "LOGNAME",
  "SHELL",
  "LANG",
  "LC_ALL",
  "LC_CTYPE",
  "TZ",
  "TMPDIR",
  "TEMP",
  "TMP",
  "TERM",
  "NODE_ENV",
  "SSL_CERT_FILE",
  "SSL_CERT_DIR",
  "SYSTEMROOT",
  "COMSPEC",
  "APPDATA",
  "LOCALAPPDATA",
  "XDG_CONFIG_HOME",
  "XDG_CACHE_HOME",
  "XDG_DATA_HOME",
] as const;

export type FetchLike = (input: string | URL, init?: RequestInit) => Promise<Response>;

export type McpTestStage = "validate" | "connect" | "initialize" | "tools_list" | "done";

export interface McpTestEntry {
  id: string;
  transport: "stdio" | "http" | "sse";
  command?: string;
  args?: string[];
  env?: Record<string, string>;
  url?: string;
  headers?: Record<string, string>;
  bearer_secret?: string;
  bearer_token?: string;
  secret_env?: string[];
  secret_env_map?: Record<string, string>;
  host_env_refs?: string[];
}

export interface McpTestOpts {
  timeoutMs?: number;
  secretLookup?: (name: string) => string | undefined;
  hostEnv?: Readonly<Record<string, string | undefined>>;
  ownSecretNames?: ReadonlySet<string>;
  /** For unit tests: custom fetch implementation replacing global fetch. */
  fetchImpl?: FetchLike;
  cwd?: string;
}

export interface McpTestResult {
  ok: boolean;
  server_id: string;
  tool_count: number;
  tools: string[];
  latency_ms: number;
  stage: McpTestStage;
  error?: string;
}

interface JsonRpcResponse {
  jsonrpc?: string;
  id?: string | number | null;
  result?: Record<string, unknown>;
  error?: { code?: number; message?: string; data?: unknown };
}

/**
 * Fetch wrapper that sends requests only to `origin`: any 3xx redirect to another origin is refused so
 * server-scoped headers/tokens can never leak to a third-party host. Same-origin redirects are followed manually.
 */
export function sameOriginFetch(base: FetchLike, origin: string, maxHops = MAX_REDIRECT_HOPS): FetchLike {
  const allowedOrigin = new URL(origin).origin;
  const allowedHost = new URL(allowedOrigin).host;
  return async (input, init) => {
    let target: string | URL = input;
    let currentInit: RequestInit = { ...init, redirect: "manual" };

    for (let hop = 0; hop <= maxHops; hop++) {
      const response = await base(target, currentInit);
      const location = response.headers.get("location");
      if (response.status < 300 || response.status >= 400 || location === null) {
        return response;
      }
      const next = new URL(location, target);
      if (next.origin !== allowedOrigin) {
        await response.body?.cancel().catch(() => undefined);
        throw new Error(
          `the server redirected to another host (${next.host}); request headers are sent only to ${allowedHost}, so it was refused`,
        );
      }
      await response.body?.cancel().catch(() => undefined);
      target = next;
      // Preserve method/body for 307/308; downgrade POST to GET for 301/302/303 per RFC 9110.
      const method = (currentInit.method ?? "GET").toUpperCase();
      if (response.status === 303 || ((response.status === 301 || response.status === 302) && method === "POST")) {
        const nextHeaders = new Headers(currentInit.headers);
        nextHeaders.delete("content-type");
        nextHeaders.delete("content-length");
        currentInit = { ...currentInit, method: "GET", body: undefined, headers: nextHeaders, redirect: "manual" };
      }
    }
    throw new Error("too many redirects");
  };
}

/**
 * Strip server-specific custom headers from any request whose destination origin differs from `origin`
 * (e.g., third-party OAuth metadata/token/refresh endpoints).
 */
export function ownHeadersOnly(base: FetchLike, origin: string, names: readonly string[]): FetchLike {
  const allowedOrigin = new URL(origin).origin;
  const own = new Set(names.map((name) => name.toLowerCase()));
  return async (input, init) => {
    if (own.size === 0 || new URL(String(input)).origin === allowedOrigin) {
      return await base(input, init);
    }
    const next = new Headers(init?.headers);
    for (const name of [...next.keys()]) {
      if (own.has(name.toLowerCase())) next.delete(name);
    }
    return await base(input, { ...init, headers: next });
  };
}

function refreshKeyOf(input: string | URL, init: RequestInit | undefined): string | undefined {
  const body = init?.body;
  let params: URLSearchParams;
  if (body instanceof URLSearchParams) params = body;
  else if (typeof body === "string") params = new URLSearchParams(body);
  else return undefined;
  if (params.get("grant_type") !== "refresh_token") return undefined;
  return [String(input), params.get("client_id") ?? "", params.get("refresh_token") ?? ""].join("\0");
}

/**
 * Deduplicate concurrent OAuth `grant_type=refresh_token` requests for the same `(url, client_id, refresh_token)`.
 * Rotating refresh tokens invalidate on concurrent use; sharing one in-flight request prevents `invalid_grant` races.
 * Each caller receives its own `.clone()` so every consumer can read the response body independently.
 */
export function createRefreshDedupingFetch(base: FetchLike = fetch): FetchLike {
  const inflight = new Map<string, Promise<Response>>();
  const share = (pending: Promise<Response>) => pending.then((res) => res.clone());
  return (input, init) => {
    const key = refreshKeyOf(input, init);
    if (key === undefined) return base(input, init);
    const existing = inflight.get(key);
    if (existing) return share(existing);
    const pending = base(input, init).finally(() => {
      if (inflight.get(key) === pending) inflight.delete(key);
    });
    inflight.set(key, pending);
    return share(pending);
  };
}

/** Mask every provided secret value plus standard credential patterns and clip to safe UI length. */
export function maskMcpText(text: string, secrets: readonly string[], maxLen = MAX_ERROR_LEN): string {
  if (!text) return "";
  let out = text;
  const sorted = [...new Set(secrets)]
    .filter((s) => typeof s === "string" && s.length >= 4)
    .sort((a, b) => b.length - a.length);
  for (const s of sorted) {
    if (out.includes(s)) out = out.split(s).join("***");
  }
  out = scrubDiagnosticText(out);
  return out
    .replace(/[\u0000-\u001f]+/g, " ")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, maxLen);
}

/** Collect all secret-bearing strings from an entry and its resolved values for error masking. */
export function collectSecretsToMask(
  entry: Pick<McpTestEntry, "headers" | "env" | "bearer_token">,
  resolvedSecrets: readonly string[] = [],
): string[] {
  const raw: string[] = [
    ...Object.values(entry.headers ?? {}),
    ...Object.values(entry.env ?? {}),
    ...(entry.bearer_token ? [entry.bearer_token] : []),
    ...resolvedSecrets,
  ];
  const expanded: string[] = [];
  for (const v of raw) {
    if (!v) continue;
    expanded.push(v);
    const bare = v.replace(/^(?:Bearer|Basic)\s+/i, "");
    if (bare && bare !== v) expanded.push(bare);
  }
  return expanded;
}

function validateHeader(name: string, value: string): string | undefined {
  if (!name.trim() || name.length > 128 || !HEADER_NAME_RE.test(name)) {
    return `invalid HTTP header name: ${JSON.stringify(name)}`;
  }
  if (value.length > 4096 || /[\r\n\0]/.test(value)) {
    return `invalid HTTP header value for ${name}`;
  }
  return undefined;
}

function validateEnv(name: string, value: string): string | undefined {
  if (!ENV_NAME_RE.test(name) || name.length > 128) {
    return `invalid environment variable name: ${JSON.stringify(name)}`;
  }
  if (value.includes("\0") || value.length > 8192) {
    return `invalid environment variable value for ${name}`;
  }
  return undefined;
}

function buildStrippedEnv(
  hostEnv: Readonly<Record<string, string | undefined>>,
  own: ReadonlySet<string>,
): Record<string, string> {
  const out: Record<string, string> = {};
  for (const k of SAFE_BASE_ENV_KEYS) {
    if (isOwnSecret(k, own) || /^(?:UT|SBOT|FCM)_/.test(k)) continue;
    const v = hostEnv[k];
    if (typeof v === "string" && v.length > 0 && !v.includes("\0")) {
      out[k] = v;
    }
  }
  if (!out.PATH) out.PATH = "/usr/bin:/bin";
  if (!out.LANG) out.LANG = "C.UTF-8";
  return out;
}

function extractToolNames(result: Record<string, unknown> | undefined, secrets: readonly string[]): {
  tool_count: number;
  tools: string[];
} {
  const rawTools = Array.isArray(result?.tools) ? (result.tools as unknown[]) : [];
  const names: string[] = [];
  for (const item of rawTools) {
    if (item && typeof item === "object" && typeof (item as { name?: unknown }).name === "string") {
      const name = (item as { name: string }).name.trim();
      if (name) names.push(maskMcpText(name, secrets, 120));
    }
  }
  return {
    tool_count: rawTools.length,
    tools: names.slice(0, MAX_RETURNED_TOOLS),
  };
}

function isRpcMethodNotFound(err: JsonRpcResponse["error"]): boolean {
  return err?.code === -32601 || /method not found/i.test(err?.message ?? "");
}

class StageError extends Error {
  readonly stage: McpTestStage;
  constructor(stage: McpTestStage, message: string) {
    super(message);
    this.stage = stage;
  }
}

// ---------------------------------------------------------------------------
// Stdio JSON-RPC transport (supports both newline-delimited JSON and LSP Content-Length framing)
// ---------------------------------------------------------------------------

class StdioRpcParser {
  #buf: Buffer = Buffer.alloc(0);

  push(chunk: Buffer): JsonRpcResponse[] {
    this.#buf = this.#buf.length === 0 ? chunk : Buffer.concat([this.#buf, chunk]);
    return this.#drain(false);
  }

  flush(): JsonRpcResponse[] {
    return this.#drain(true);
  }

  #drain(eof: boolean): JsonRpcResponse[] {
    const out: JsonRpcResponse[] = [];
    while (this.#buf.length > 0) {
      // Skip leading blank CR/LF
      let start = 0;
      while (start < this.#buf.length && (this.#buf[start] === 0x0d || this.#buf[start] === 0x0a)) {
        start++;
      }
      if (start > 0) this.#buf = this.#buf.subarray(start);
      if (this.#buf.length === 0) break;

      const headStr = this.#buf.subarray(0, Math.min(this.#buf.length, 32)).toString("latin1");
      if (/^content-length\s*:/i.test(headStr)) {
        const sepCrlf = this.#buf.indexOf("\r\n\r\n");
        const sepLf = this.#buf.indexOf("\n\n");
        const sep = sepCrlf >= 0 ? sepCrlf : sepLf;
        const sepLen = sepCrlf >= 0 ? 4 : 2;
        if (sep < 0) break;
        const header = this.#buf.subarray(0, sep).toString("latin1");
        const match = /content-length\s*:\s*(\d+)/i.exec(header);
        if (!match) {
          this.#buf = this.#buf.subarray(sep + sepLen);
          continue;
        }
        const len = Number(match[1]);
        const bodyStart = sep + sepLen;
        if (this.#buf.length < bodyStart + len) break;
        const body = this.#buf.subarray(bodyStart, bodyStart + len).toString("utf8").trim();
        this.#buf = this.#buf.subarray(bodyStart + len);
        this.#tryParse(body, out);
        continue;
      }

      const nl = this.#buf.indexOf(0x0a);
      if (nl < 0) {
        if (!eof) break;
        const line = this.#buf.toString("utf8").trim();
        this.#buf = Buffer.alloc(0);
        this.#tryParse(line, out);
        break;
      }

      const line = this.#buf.subarray(0, nl).toString("utf8").trim();
      this.#buf = this.#buf.subarray(nl + 1);
      this.#tryParse(line, out);
    }
    return out;
  }

  #tryParse(raw: string, out: JsonRpcResponse[]): void {
    if (!raw || !raw.startsWith("{")) return;
    try {
      const parsed = JSON.parse(raw) as unknown;
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        out.push(parsed as JsonRpcResponse);
      }
    } catch {
      // ignore non-JSON debug line on stdout
    }
  }
}

async function killChildCleanly(child: ChildProcess | null, immediateKill = false): Promise<void> {
  if (!child) return;
  try {
    child.stdin?.end();
  } catch {
    // ignore
  }
  if (child.exitCode !== null || child.signalCode !== null) return;

  await new Promise<void>((resolveDone) => {
    let settled = false;
    let escalate: ReturnType<typeof setTimeout> | undefined;
    let giveUp: ReturnType<typeof setTimeout> | undefined;
    const finish = () => {
      if (settled) return;
      settled = true;
      if (escalate !== undefined) clearTimeout(escalate);
      if (giveUp !== undefined) clearTimeout(giveUp);
      child.off("close", finish);
      child.off("exit", finish);
      resolveDone();
    };
    child.once("close", finish);
    child.once("exit", finish);

    try {
      child.kill(immediateKill ? "SIGKILL" : "SIGTERM");
    } catch {
      finish();
      return;
    }

    escalate = setTimeout(() => {
      if (child.exitCode === null && child.signalCode === null) {
        try {
          child.kill("SIGKILL");
        } catch {
          // ignore
        }
      }
    }, immediateKill ? 50 : 300);
    escalate.unref();

    giveUp = setTimeout(finish, immediateKill ? 200 : 800);
    giveUp.unref();
  });
}

async function testStdioServer(
  entry: McpTestEntry,
  childEnv: Record<string, string>,
  secrets: readonly string[],
  timeoutMs: number,
  cwd: string | undefined,
): Promise<{ tool_count: number; tools: string[] }> {
  const command = entry.command?.trim();
  if (!command || /[\r\n\0]/.test(command)) {
    throw new StageError("validate", "stdio MCP server requires a valid command");
  }

  let child: ChildProcess | null = null;
  let timedOut = false;
  let currentStage: McpTestStage = "connect";
  const stderrChunks: Buffer[] = [];
  let stderrBytes = 0;

  const stderrSnippet = (): string => {
    if (stderrChunks.length === 0) return "";
    const text = Buffer.concat(stderrChunks).toString("utf8").trim();
    return text ? ` (stderr: ${text})` : "";
  };

  try {
    child = spawn(command, entry.args ?? [], {
      cwd,
      env: childEnv,
      stdio: ["pipe", "pipe", "pipe"],
    });

    const proc = child;
    const parser = new StdioRpcParser();
    const pending = new Map<
      number,
      {
        stage: McpTestStage;
        resolve: (msg: JsonRpcResponse) => void;
        reject: (err: Error) => void;
      }
    >();

    const failAll = (err: Error) => {
      for (const [, waiter] of pending) waiter.reject(err);
      pending.clear();
    };

    const timer = setTimeout(() => {
      timedOut = true;
      failAll(new StageError(currentStage, `timed out after ${timeoutMs}ms waiting for MCP server`));
      try {
        proc.kill("SIGKILL");
      } catch {
        // ignore
      }
    }, timeoutMs);
    timer.unref();

    try {
      proc.stdin?.on("error", () => {
        // handled by close/error listeners
      });

      proc.stderr?.on("data", (chunk: Buffer) => {
        if (stderrBytes >= MAX_STDERR_BYTES) return;
        const take = chunk.subarray(0, MAX_STDERR_BYTES - stderrBytes);
        stderrChunks.push(take);
        stderrBytes += take.length;
      });

      const dispatchMessages = (msgs: JsonRpcResponse[]) => {
        for (const msg of msgs) {
          if (typeof msg.id === "number") {
            const waiter = pending.get(msg.id);
            if (waiter) {
              pending.delete(msg.id);
              waiter.resolve(msg);
            }
          }
        }
      };

      proc.stdout?.on("data", (chunk: Buffer) => {
        dispatchMessages(parser.push(chunk));
      });

      proc.on("error", (err) => {
        failAll(new StageError(currentStage, `failed to spawn stdio MCP command: ${err.message}`));
      });

      proc.on("close", (code, signal) => {
        dispatchMessages(parser.flush());
        if (pending.size > 0) {
          const detail = timedOut
            ? `timed out after ${timeoutMs}ms waiting for MCP server`
            : `stdio MCP process exited prematurely (code=${code ?? "null"}, signal=${signal ?? "none"})${stderrSnippet()}`;
          failAll(new StageError(currentStage, detail));
        }
      });

      const sendRpc = (id: number, method: string, params: unknown, stage: McpTestStage): Promise<JsonRpcResponse> => {
        currentStage = stage;
        return new Promise<JsonRpcResponse>((resolve, reject) => {
          if (timedOut) {
            reject(new StageError(stage, `timed out after ${timeoutMs}ms waiting for MCP server`));
            return;
          }
          if (proc.exitCode !== null || proc.signalCode !== null) {
            reject(new StageError(stage, `stdio MCP process already exited${stderrSnippet()}`));
            return;
          }
          pending.set(id, { stage, resolve, reject });
          const payload = `${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`;
          proc.stdin?.write(payload, (writeErr) => {
            if (writeErr) {
              pending.delete(id);
              reject(new StageError(stage, `failed to write to stdio MCP stdin: ${writeErr.message}`));
            }
          });
        });
      };

      // 1) initialize
      const initRes = await sendRpc(
        1,
        "initialize",
        {
          protocolVersion: PROTOCOL_VERSION,
          capabilities: {},
          clientInfo: { name: "untread-mcp-test", version: "0.1.0" },
        },
        "initialize",
      );
      if (initRes.error) {
        throw new StageError("initialize", `initialize failed: ${initRes.error.message ?? JSON.stringify(initRes.error)}`);
      }

      // Send notifications/initialized (best effort, no response expected)
      try {
        proc.stdin?.write(`${JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" })}\n`);
      } catch {
        // ignore if child doesn't accept notifications
      }

      // 2) tools/list (never calls tools/call)
      const caps = (initRes.result?.capabilities ?? undefined) as Record<string, unknown> | undefined;
      const listRes = await sendRpc(2, "tools/list", {}, "tools_list");
      if (listRes.error) {
        if (isRpcMethodNotFound(listRes.error) && caps !== undefined && !("tools" in caps)) {
          return { tool_count: 0, tools: [] };
        }
        throw new StageError("tools_list", `tools/list failed: ${listRes.error.message ?? JSON.stringify(listRes.error)}`);
      }
      return extractToolNames(listRes.result, secrets);
    } finally {
      clearTimeout(timer);
    }
  } finally {
    await killChildCleanly(child, timedOut);
  }
}

// ---------------------------------------------------------------------------
// Streamable HTTP + Legacy SSE JSON-RPC transport
// ---------------------------------------------------------------------------

interface SseEvent {
  event: string;
  data: string;
}

class SseParser {
  #buf = "";

  push(chunk: string): SseEvent[] {
    this.#buf += chunk.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
    const events: SseEvent[] = [];
    for (;;) {
      const idx = this.#buf.indexOf("\n\n");
      if (idx < 0) break;
      const block = this.#buf.slice(0, idx);
      this.#buf = this.#buf.slice(idx + 2);
      const parsed = this.#parseBlock(block);
      if (parsed) events.push(parsed);
    }
    return events;
  }

  flush(): SseEvent[] {
    if (!this.#buf.trim()) return [];
    const block = this.#buf;
    this.#buf = "";
    const parsed = this.#parseBlock(block);
    return parsed ? [parsed] : [];
  }

  #parseBlock(block: string): SseEvent | null {
    let event = "message";
    const dataLines: string[] = [];
    for (const line of block.split("\n")) {
      if (!line || line.startsWith(":")) continue;
      const colon = line.indexOf(":");
      const field = colon < 0 ? line : line.slice(0, colon);
      let val = colon < 0 ? "" : line.slice(colon + 1);
      if (val.startsWith(" ")) val = val.slice(1);
      if (field === "event") event = val || "message";
      else if (field === "data") dataLines.push(val);
    }
    if (dataLines.length === 0) return null;
    return { event, data: dataLines.join("\n") };
  }
}

async function readJsonRpcFromResponse(
  response: Response,
  expectedId: number,
  stage: McpTestStage,
): Promise<JsonRpcResponse> {
  const ct = (response.headers.get("content-type") ?? "").toLowerCase();
  if (ct.includes("text/event-stream")) {
    const reader = response.body?.getReader();
    if (!reader) {
      throw new StageError(stage, "empty SSE response body from MCP server");
    }
    const decoder = new TextDecoder();
    const parser = new SseParser();
    try {
      for (;;) {
        const { done, value } = await reader.read();
        const events = done
          ? [...parser.push(decoder.decode()), ...parser.flush()]
          : parser.push(decoder.decode(value, { stream: true }));
        for (const ev of events) {
          try {
            const parsed = JSON.parse(ev.data) as JsonRpcResponse;
            if (parsed && typeof parsed === "object" && parsed.id === expectedId) {
              return parsed;
            }
          } catch {
            // ignore non-JSON SSE data frames
          }
        }
        if (done) break;
      }
    } finally {
      await reader.cancel().catch(() => undefined);
    }
    throw new StageError(stage, `SSE stream closed without JSON-RPC response id=${expectedId}`);
  }

  const text = await response.text();
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    throw new StageError(stage, `server did not return valid JSON-RPC: ${text.slice(0, 160)}`);
  }
  if (Array.isArray(parsed)) {
    const match = (parsed as JsonRpcResponse[]).find((item) => item && item.id === expectedId);
    if (match) return match;
  }
  if (parsed && typeof parsed === "object") {
    return parsed as JsonRpcResponse;
  }
  throw new StageError(stage, "unexpected non-object JSON-RPC response");
}

function shouldFallbackToLegacySse(status: number): boolean {
  return status === 404 || status === 405 || status === 406 || status === 415;
}

async function testLegacySseServer(
  url: string,
  origin: string,
  configuredHeaders: Record<string, string>,
  safeFetch: FetchLike,
  secrets: readonly string[],
  timeoutMs: number,
  deadline: number,
): Promise<{ tool_count: number; tools: string[] }> {
  const controller = new AbortController();
  const remaining = () => Math.max(1, deadline - Date.now());
  const timeoutTimer = setTimeout(() => controller.abort(new Error("timeout")), remaining());
  timeoutTimer.unref();

  let reader: ReadableStreamDefaultReader<Uint8Array> | null = null;
  try {
    const sseRes = await safeFetch(url, {
      method: "GET",
      headers: {
        ...configuredHeaders,
        accept: "text/event-stream",
      },
      signal: controller.signal,
    });
    if (!sseRes.ok) {
      const body = await sseRes.text().catch(() => "");
      throw new StageError("connect", `HTTP ${sseRes.status}${body ? `: ${body.slice(0, 160)}` : ""}`);
    }
    if (!sseRes.body) {
      throw new StageError("connect", "SSE endpoint returned no response stream");
    }

    reader = sseRes.body.getReader();
    const decoder = new TextDecoder();
    const parser = new SseParser();
    const bufferedRpc = new Map<number, JsonRpcResponse>();
    const rpcWaiters = new Map<number, { resolve: (msg: JsonRpcResponse) => void; reject: (err: Error) => void }>();
    const { promise: endpointPromise, resolve: endpointResolved, reject: endpointRejected } = Promise.withResolvers<string>();
    let endpointUrl: string | null = null;
    let streamClosed = false;
    let streamErr: Error | null = null;

    const handleSseEvent = (ev: SseEvent) => {
      if (ev.event === "endpoint" && endpointUrl === null) {
        try {
          const next = new URL(ev.data.trim(), url);
          if (next.origin !== origin) {
            const err = new StageError(
              "connect",
              `the server redirected to another host (${next.host}); request headers are sent only to ${new URL(origin).host}, so it was refused`,
            );
            endpointRejected(err);
            return;
          }
          endpointUrl = next.href;
          endpointResolved(endpointUrl);
        } catch {
          endpointRejected(new StageError("connect", "SSE server sent an invalid endpoint URL"));
        }
        return;
      }

      if (ev.event === "message") {
        try {
          const msg = JSON.parse(ev.data) as JsonRpcResponse;
          if (msg && typeof msg === "object" && typeof msg.id === "number") {
            const waiter = rpcWaiters.get(msg.id);
            if (waiter) {
              rpcWaiters.delete(msg.id);
              waiter.resolve(msg);
            } else {
              bufferedRpc.set(msg.id, msg);
            }
          }
        } catch {
          // ignore non-JSON SSE events
        }
      }
    };

    const pump = (async () => {
      try {
        for (;;) {
          const { done, value } = await reader!.read();
          const events = done
            ? [...parser.push(decoder.decode()), ...parser.flush()]
            : parser.push(decoder.decode(value, { stream: true }));
          for (const ev of events) handleSseEvent(ev);
          if (done) break;
        }
      } catch (err) {
        streamErr = err instanceof Error ? err : new Error(String(err));
      } finally {
        streamClosed = true;
        const closeErr = controller.signal.aborted
          ? new StageError("connect", `timed out after ${timeoutMs}ms waiting for MCP server`)
          : streamErr ?? new StageError("connect", "SSE stream closed before completing handshake");
        if (endpointUrl === null) endpointRejected(closeErr);
        for (const [, waiter] of rpcWaiters) waiter.reject(closeErr);
        rpcWaiters.clear();
      }
    })();
    // Prevent unhandled rejection when caller exits early
    void pump.catch(() => undefined);

    const postUrl = await endpointPromise;

    const sendSseRpc = async (id: number, method: string, params: unknown, stage: McpTestStage): Promise<JsonRpcResponse> => {
      const waitFromStream = new Promise<JsonRpcResponse>((resolve, reject) => {
        const cached = bufferedRpc.get(id);
        if (cached) {
          bufferedRpc.delete(id);
          resolve(cached);
          return;
        }
        if (streamClosed) {
          reject(new StageError(stage, "SSE stream closed before response arrived"));
          return;
        }
        rpcWaiters.set(id, { resolve, reject });
      });
      // Prevent unhandled rejection if POST returns inline JSON directly
      void waitFromStream.catch(() => undefined);

      const postRes = await safeFetch(postUrl, {
        method: "POST",
        headers: {
          ...configuredHeaders,
          "content-type": "application/json",
          accept: "application/json, text/event-stream",
        },
        body: JSON.stringify({ jsonrpc: "2.0", id, method, params }),
        signal: controller.signal,
      });

      if (!postRes.ok) {
        rpcWaiters.delete(id);
        const body = await postRes.text().catch(() => "");
        throw new StageError(stage, `HTTP ${postRes.status}${body ? `: ${body.slice(0, 160)}` : ""}`);
      }

      const ct = (postRes.headers.get("content-type") ?? "").toLowerCase();
      if (postRes.status === 200 && ct.includes("application/json")) {
        rpcWaiters.delete(id);
        return await readJsonRpcFromResponse(postRes, id, stage);
      }
      await postRes.body?.cancel().catch(() => undefined);
      return await waitFromStream;
    };

    const initRes = await sendSseRpc(
      1,
      "initialize",
      {
        protocolVersion: PROTOCOL_VERSION,
        capabilities: {},
        clientInfo: { name: "untread-mcp-test", version: "0.1.0" },
      },
      "initialize",
    );
    if (initRes.error) {
      throw new StageError("initialize", `initialize failed: ${initRes.error.message ?? JSON.stringify(initRes.error)}`);
    }

    // Best-effort notifications/initialized
    await safeFetch(postUrl, {
      method: "POST",
      headers: {
        ...configuredHeaders,
        "content-type": "application/json",
      },
      body: JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" }),
      signal: controller.signal,
    })
      .then((res) => res.body?.cancel().catch(() => undefined))
      .catch(() => undefined);

    const caps = (initRes.result?.capabilities ?? undefined) as Record<string, unknown> | undefined;
    const listRes = await sendSseRpc(2, "tools/list", {}, "tools_list");
    if (listRes.error) {
      if (isRpcMethodNotFound(listRes.error) && caps !== undefined && !("tools" in caps)) {
        return { tool_count: 0, tools: [] };
      }
      throw new StageError("tools_list", `tools/list failed: ${listRes.error.message ?? JSON.stringify(listRes.error)}`);
    }
    return extractToolNames(listRes.result, secrets);
  } finally {
    clearTimeout(timeoutTimer);
    controller.abort();
    await reader?.cancel().catch(() => undefined);
  }
}

async function testHttpOrSseServer(
  entry: McpTestEntry,
  configuredHeaders: Record<string, string>,
  secrets: readonly string[],
  timeoutMs: number,
  baseFetch: FetchLike,
): Promise<{ tool_count: number; tools: string[] }> {
  const rawUrl = entry.url?.trim();
  if (!rawUrl) {
    throw new StageError("validate", `${entry.transport} MCP server requires a url`);
  }
  let parsedUrl: URL;
  try {
    parsedUrl = new URL(rawUrl);
  } catch {
    throw new StageError("validate", "invalid MCP server URL");
  }
  if (parsedUrl.protocol !== "http:" && parsedUrl.protocol !== "https:") {
    throw new StageError("validate", `unsupported MCP URL protocol: ${parsedUrl.protocol}`);
  }
  if (parsedUrl.username || parsedUrl.password) {
    throw new StageError("validate", "URL must not contain embedded credentials; use bearer_secret instead");
  }

  const origin = parsedUrl.origin;
  const ownHeaderNames = Object.keys(configuredHeaders);
  const safeFetch = sameOriginFetch(ownHeadersOnly(baseFetch, origin, ownHeaderNames), origin);
  const deadline = Date.now() + timeoutMs;

  if (entry.transport === "sse") {
    return await testLegacySseServer(parsedUrl.href, origin, configuredHeaders, safeFetch, secrets, timeoutMs, deadline);
  }

  const remainingSignal = () => AbortSignal.timeout(Math.max(1, deadline - Date.now()));
  let sessionId: string | null = null;

  const postJsonRpc = async (
    id: number,
    method: string,
    params: unknown,
    stage: McpTestStage,
  ): Promise<{ response: Response; rpc?: JsonRpcResponse }> => {
    const headers: Record<string, string> = {
      ...configuredHeaders,
      "content-type": "application/json",
      accept: "application/json, text/event-stream",
      ...(sessionId ? { "mcp-session-id": sessionId } : {}),
    };
    let response: Response;
    try {
      response = await safeFetch(parsedUrl.href, {
        method: "POST",
        headers,
        body: JSON.stringify({ jsonrpc: "2.0", id, method, params }),
        signal: remainingSignal(),
      });
    } catch (err) {
      if (err instanceof StageError) throw err;
      const isAbort =
        err instanceof Error &&
        (err.name === "TimeoutError" || err.name === "AbortError" || /aborted|timed out/i.test(err.message));
      const msg = isAbort
        ? `timed out after ${timeoutMs}ms waiting for MCP server`
        : err instanceof Error
          ? err.message
          : String(err);
      throw new StageError(stage, msg);
    }
    const nextSession = response.headers.get("mcp-session-id");
    if (nextSession) sessionId = nextSession;
    return { response };
  };

  // 1) Streamable HTTP initialize
  const initCall = await postJsonRpc(
    1,
    "initialize",
    {
      protocolVersion: PROTOCOL_VERSION,
      capabilities: {},
      clientInfo: { name: "untread-mcp-test", version: "0.1.0" },
    },
    "initialize",
  );

  if (shouldFallbackToLegacySse(initCall.response.status)) {
    await initCall.response.body?.cancel().catch(() => undefined);
    return await testLegacySseServer(parsedUrl.href, origin, configuredHeaders, safeFetch, secrets, timeoutMs, deadline);
  }

  if (!initCall.response.ok) {
    const body = await initCall.response.text().catch(() => "");
    throw new StageError(
      "initialize",
      `HTTP ${initCall.response.status}${body ? `: ${body.slice(0, 160)}` : ""}`,
    );
  }

  const initRpc = await readJsonRpcFromResponse(initCall.response, 1, "initialize");
  if (initRpc.error) {
    throw new StageError("initialize", `initialize failed: ${initRpc.error.message ?? JSON.stringify(initRpc.error)}`);
  }

  // Best-effort notifications/initialized
  await safeFetch(parsedUrl.href, {
    method: "POST",
    headers: {
      ...configuredHeaders,
      "content-type": "application/json",
      accept: "application/json, text/event-stream",
      ...(sessionId ? { "mcp-session-id": sessionId } : {}),
    },
    body: JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" }),
    signal: remainingSignal(),
  })
    .then((res) => res.body?.cancel().catch(() => undefined))
    .catch(() => undefined);

  // 2) tools/list (never invokes tools/call)
  const listCall = await postJsonRpc(2, "tools/list", {}, "tools_list");
  if (!listCall.response.ok) {
    const body = await listCall.response.text().catch(() => "");
    throw new StageError(
      "tools_list",
      `HTTP ${listCall.response.status}${body ? `: ${body.slice(0, 160)}` : ""}`,
    );
  }
  const listRpc = await readJsonRpcFromResponse(listCall.response, 2, "tools_list");
  const caps = (initRpc.result?.capabilities ?? undefined) as Record<string, unknown> | undefined;
  if (listRpc.error) {
    if (isRpcMethodNotFound(listRpc.error) && caps !== undefined && !("tools" in caps)) {
      return { tool_count: 0, tools: [] };
    }
    throw new StageError("tools_list", `tools/list failed: ${listRpc.error.message ?? JSON.stringify(listRpc.error)}`);
  }
  return extractToolNames(listRpc.result, secrets);
}

/**
 * Run a one-shot connectivity check against a single MCP server definition (`stdio`, `http`, or `sse`).
 * - Resolves non-own secrets and safe `host_env_refs` in memory only (refuses Hub-owned secrets).
 * - Performs `initialize` + `tools/list` and NEVER invokes any tool.
 * - Kills spawned children and aborts HTTP/SSE streams in `finally` within `timeoutMs` (default 15s).
 * - Masks every secret from returned errors and tool names.
 */
export async function testMcpServer(entry: McpTestEntry, opts: McpTestOpts = {}): Promise<McpTestResult> {
  const started = Date.now();
  const elapsed = () => Math.max(0, Date.now() - started);
  const timeoutMs = Math.max(50, Math.min(opts.timeoutMs ?? DEFAULT_MCP_TEST_TIMEOUT_MS, 60_000));
  const lookup = opts.secretLookup ?? secret;
  const hostEnv = opts.hostEnv ?? process.env;
  const own = opts.ownSecretNames ?? ownSecrets();
  const resolvedValues: string[] = [];

  const fail = (stage: McpTestStage, rawError: string): McpTestResult => ({
    ok: false,
    server_id: entry.id,
    tool_count: 0,
    tools: [],
    latency_ms: elapsed(),
    stage,
    error: maskMcpText(rawError, collectSecretsToMask(entry, resolvedValues)),
  });

  if (!entry.id || typeof entry.id !== "string") {
    return fail("validate", "server entry is missing id");
  }

  // 1) Guard against Hub-owned secret references (channel, relay, FCM_*, model endpoint keys)
  const secretRefs = new Set<string>();
  for (const name of entry.secret_env ?? []) secretRefs.add(name);
  for (const name of Object.values(entry.secret_env_map ?? {})) secretRefs.add(name);
  if (entry.bearer_secret) secretRefs.add(entry.bearer_secret);

  const refusedOwn = [...secretRefs].filter((name) => isOwnSecret(name, own));
  const refusedHost = (entry.host_env_refs ?? []).filter((name) => isOwnSecret(name, own) || /^(?:UT|SBOT)_/.test(name));
  if (refusedOwn.length > 0 || refusedHost.length > 0) {
    const refused = [...new Set([...refusedOwn, ...refusedHost])];
    return fail("validate", `refused Hub-owned secret reference: ${refused.join(", ")}`);
  }

  // 2) Resolve non-own secrets in memory
  const resolvedMap = new Map<string, string>();
  const missing: string[] = [];
  for (const ref of secretRefs) {
    const val = lookup(ref);
    if (val === undefined || val === "") missing.push(ref);
    else {
      resolvedMap.set(ref, val);
      resolvedValues.push(val);
    }
  }
  if (missing.length > 0) {
    return fail("validate", `missing required secret(s): ${missing.join(", ")}`);
  }

  // 3) Transport-specific execution
  try {
    if (entry.transport === "stdio") {
      const childEnv = buildStrippedEnv(hostEnv, own);
      for (const [k, v] of Object.entries(entry.env ?? {})) {
        const problem = validateEnv(k, v);
        if (problem) return fail("validate", problem);
        childEnv[k] = v;
      }
      for (const ref of entry.host_env_refs ?? []) {
        const hv = hostEnv[ref];
        if (typeof hv === "string" && hv.length > 0) {
          const problem = validateEnv(ref, hv);
          if (problem) return fail("validate", problem);
          childEnv[ref] = hv;
          resolvedValues.push(hv);
        }
      }
      for (const ref of entry.secret_env ?? []) {
        const val = resolvedMap.get(ref)!;
        const problem = validateEnv(ref, val);
        if (problem) return fail("validate", problem);
        childEnv[ref] = val;
      }
      for (const [targetVar, ref] of Object.entries(entry.secret_env_map ?? {})) {
        const val = resolvedMap.get(ref)!;
        const problem = validateEnv(targetVar, val);
        if (problem) return fail("validate", problem);
        childEnv[targetVar] = val;
      }

      const secrets = collectSecretsToMask(entry, resolvedValues);
      const res = await testStdioServer(entry, childEnv, secrets, timeoutMs, opts.cwd);
      return {
        ok: true,
        server_id: entry.id,
        tool_count: res.tool_count,
        tools: res.tools,
        latency_ms: elapsed(),
        stage: "done",
      };
    }

    if (entry.transport === "http" || entry.transport === "sse") {
      const headers: Record<string, string> = {};
      for (const [k, v] of Object.entries(entry.headers ?? {})) {
        const problem = validateHeader(k, v);
        if (problem) return fail("validate", problem);
        headers[k] = v;
      }
      const bearer = entry.bearer_secret ? resolvedMap.get(entry.bearer_secret) : entry.bearer_token;
      if (bearer) {
        const problem = validateHeader("Authorization", `Bearer ${bearer}`);
        if (problem) return fail("validate", problem);
        headers.Authorization = `Bearer ${bearer}`;
      }

      const secrets = collectSecretsToMask(entry, resolvedValues);
      const res = await testHttpOrSseServer(entry, headers, secrets, timeoutMs, opts.fetchImpl ?? fetch);
      return {
        ok: true,
        server_id: entry.id,
        tool_count: res.tool_count,
        tools: res.tools,
        latency_ms: elapsed(),
        stage: "done",
      };
    }

    return fail("validate", `unsupported MCP transport: ${String(entry.transport)}`);
  } catch (err) {
    if (err instanceof StageError) {
      return fail(err.stage, err.message);
    }
    const isAbort =
      err instanceof Error &&
      (err.name === "TimeoutError" || err.name === "AbortError" || /aborted|timed out/i.test(err.message));
    const msg = isAbort
      ? `timed out after ${timeoutMs}ms waiting for MCP server`
      : err instanceof Error
        ? err.message
        : String(err);
    return fail("connect", msg);
  }
}
