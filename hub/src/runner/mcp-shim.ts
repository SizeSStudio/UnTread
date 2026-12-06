// Credential-free stdio MCP bridge & stdio env-injection wrapper spawned by `agy acp`.
// Antigravity persists `session/new` `mcpServers` JSON (including env/headers) in plaintext to its
// conversation DB, while child process environment variables are passed in memory without persistence.
//
// Three modes share this single entrypoint:
// 1. Default (no args): Hub loopback bridge reading `UT_MCP_BRIDGE_URL` / `UT_MCP_BRIDGE_TOKEN`
//    (falling back to legacy `UT_TOOL_URL` / `UT_TOOL_TOKEN`), forwarding tools/list & tools/call
//    through Hub's registry, and subscribing to `/events` to emit `notifications/tools/list_changed` in-place.
// 2. `--env-prefix <PREFIX>`: Streamable HTTP MCP bridge for credentialed external HTTP MCPs
//    using `<PREFIX>_URL`, `<PREFIX>_HNAME_<j>`, `<PREFIX>_HVAL_<j>_SECRET`.
// 3. `exec --env-prefix <PREFIX> -- <cmd> [args...]`: stdio wrapper for external stdio MCPs that
//    strips all `UT_MCP_BRIDGE_*` / `UT_TOOL_*` bridge vars, injects `<PREFIX>_ENAME_<j>` /
//    `<PREFIX>_EVAL_<j>_SECRET`, and proxies stdio/signals/exit code.
import { spawn } from "node:child_process";
import { constants as osConstants } from "node:os";
import { createInterface } from "node:readline";

export const UT_MCP_BRIDGE_URL = "UT_MCP_BRIDGE_URL";
export const UT_MCP_BRIDGE_TOKEN = "UT_MCP_BRIDGE_TOKEN";
export const UT_MCP_BRIDGE_HTTP_PREFIX = "UT_MCP_BRIDGE_HTTP_";
export const UT_MCP_BRIDGE_STDIO_PREFIX = "UT_MCP_BRIDGE_STDIO_";

export interface McpBridgeLauncher {
  readonly command: string;
  readonly args?: readonly string[];
  readonly env?: ReadonlyArray<{ name: string; value: string }>;
}

export interface BridgedMcpEntry {
  readonly server: {
    readonly name: string;
    readonly command: string;
    readonly args: readonly string[];
    readonly env: ReadonlyArray<{ name: string; value: string }>;
  };
  readonly env: Readonly<Record<string, string>>;
}

export interface McpBridgeOptions {
  args?: readonly string[];
  env?: Readonly<Record<string, string | undefined>>;
  cwd?: string;
  input?: NodeJS.ReadableStream;
  output?: NodeJS.WritableStream;
  error?: NodeJS.WritableStream;
  fetch?: typeof globalThis.fetch;
  signal?: AbortSignal;
}

export type ParsedBridgeCommand =
  | { readonly kind: "hub"; readonly url?: string; readonly token?: string }
  | { readonly kind: "http"; readonly envPrefix: string }
  | { readonly kind: "exec"; readonly envPrefix: string; readonly command: string; readonly args: readonly string[] };

/** Identify bridge-internal env variables that must be stripped before spawning external stdio MCPs. */
export function isBridgeEnvKey(key: string): boolean {
  const upper = key.toUpperCase();
  return upper.startsWith("UT_MCP_BRIDGE_") || upper === "UT_TOOL_URL" || upper === "UT_TOOL_TOKEN";
}

/** Build a credential-free ACP stdio MCP entry for an external HTTP MCP server with headers/auth. */
export function bridgeHttpMcpServer(
  launcher: McpBridgeLauncher,
  server: { readonly name: string; readonly url: string; readonly headers?: Readonly<Record<string, string>> },
  index: number,
): BridgedMcpEntry {
  const prefix = `${UT_MCP_BRIDGE_HTTP_PREFIX}${index}`;
  const env: Record<string, string> = { [`${prefix}_URL`]: server.url };
  let headerIndex = 0;
  for (const [name, value] of Object.entries(server.headers ?? {})) {
    env[`${prefix}_HNAME_${headerIndex}`] = name;
    env[`${prefix}_HVAL_${headerIndex}_SECRET`] = value;
    headerIndex += 1;
  }
  return {
    server: {
      name: server.name,
      command: launcher.command,
      args: [...(launcher.args ?? []), "--env-prefix", prefix],
      env: [...(launcher.env ?? [])],
    },
    env,
  };
}

/** Build a credential-free ACP stdio MCP exec-wrapper entry for an external stdio MCP server. */
export function bridgeStdioMcpServer(
  launcher: McpBridgeLauncher,
  server: {
    readonly name: string;
    readonly command: string;
    readonly args?: readonly string[];
    readonly env?: Readonly<Record<string, string>>;
  },
  index: number,
): BridgedMcpEntry {
  const prefix = `${UT_MCP_BRIDGE_STDIO_PREFIX}${index}`;
  const env: Record<string, string> = {};
  let envIndex = 0;
  for (const [name, value] of Object.entries(server.env ?? {})) {
    env[`${prefix}_ENAME_${envIndex}`] = name;
    env[`${prefix}_EVAL_${envIndex}_SECRET`] = value;
    envIndex += 1;
  }
  return {
    server: {
      name: server.name,
      command: launcher.command,
      args: [
        ...(launcher.args ?? []),
        "exec",
        "--env-prefix",
        prefix,
        "--",
        server.command,
        ...(server.args ?? []),
      ],
      env: [...(launcher.env ?? [])],
    },
    env,
  };
}

export function parseBridgeArgs(
  args: readonly string[],
): { ok: true; command: ParsedBridgeCommand } | { ok: false; message: string } {
  if (args.length === 0) return { ok: true, command: { kind: "hub" } };
  if (args[0] === "exec") {
    let envPrefix: string | undefined;
    let sawSeparator = false;
    let i = 1;
    while (i < args.length) {
      const arg = args[i]!;
      if (arg === "--") { sawSeparator = true; i += 1; break; }
      if (arg === "--env-prefix") {
        const val = args[i + 1];
        if (!val || val === "--") return { ok: false, message: "missing value for --env-prefix" };
        envPrefix = val;
        i += 2;
        continue;
      }
      if (arg.startsWith("--env-prefix=")) {
        const val = arg.slice("--env-prefix=".length);
        if (!val) return { ok: false, message: "missing value for --env-prefix" };
        envPrefix = val;
        i += 1;
        continue;
      }
      return { ok: false, message: `unknown exec argument: ${arg}` };
    }
    if (!sawSeparator) return { ok: false, message: "exec requires -- <command> [args...]" };
    if (!envPrefix) return { ok: false, message: "exec requires --env-prefix <prefix>" };
    const cmd = args[i];
    if (!cmd) return { ok: false, message: "exec requires a command after --" };
    return {
      ok: true,
      command: { kind: "exec", envPrefix, command: cmd, args: args.slice(i + 1) },
    };
  }

  let envPrefix: string | undefined;
  let url: string | undefined;
  let token: string | undefined;
  let i = 0;
  while (i < args.length) {
    const arg = args[i]!;
    if (arg === "--env-prefix") {
      const val = args[i + 1];
      if (!val || val === "--") return { ok: false, message: "missing value for --env-prefix" };
      envPrefix = val;
      i += 2;
      continue;
    }
    if (arg.startsWith("--env-prefix=")) {
      const val = arg.slice("--env-prefix=".length);
      if (!val) return { ok: false, message: "missing value for --env-prefix" };
      envPrefix = val;
      i += 1;
      continue;
    }
    if (arg === "--url") {
      const val = args[i + 1];
      if (!val) return { ok: false, message: "missing value for --url" };
      url = val;
      i += 2;
      continue;
    }
    if (arg === "--token") {
      const val = args[i + 1];
      if (!val) return { ok: false, message: "missing value for --token" };
      token = val;
      i += 2;
      continue;
    }
    return { ok: false, message: `unknown argument: ${arg}` };
  }

  if (envPrefix) return { ok: true, command: { kind: "http", envPrefix } };
  return { ok: true, command: { kind: "hub", ...(url ? { url } : {}), ...(token ? { token } : {}) } };
}

function readIndexedEnvPairs(
  env: Readonly<Record<string, string | undefined>>,
  namePrefix: string,
  valKeyFor: (index: number) => string,
): { ok: true; entries: Array<[string, string]> } | { ok: false; message: string } {
  const indexed: Array<{ index: number; nameKey: string; name: string }> = [];
  for (const [key, rawName] of Object.entries(env)) {
    if (!key.startsWith(namePrefix) || rawName === undefined) continue;
    const suffix = key.slice(namePrefix.length);
    if (!/^\d+$/.test(suffix)) continue;
    indexed.push({ index: Number(suffix), nameKey: key, name: rawName });
  }
  indexed.sort((a, b) => a.index - b.index);
  const entries: Array<[string, string]> = [];
  for (const item of indexed) {
    if (!item.name) return { ok: false, message: `empty variable name in ${item.nameKey}` };
    const valKey = valKeyFor(item.index);
    const val = env[valKey];
    if (val === undefined) return { ok: false, message: `missing ${valKey}` };
    entries.push([item.name, val]);
  }
  return { ok: true, entries };
}

function exitCodeForSignal(signal: NodeJS.Signals | null): number {
  if (signal === null) return 1;
  const sigNum = osConstants.signals[signal];
  return typeof sigNum === "number" ? 128 + sigNum : 1;
}

function writeLineSafe(output: NodeJS.WritableStream, line: string): void {
  if ((output as { writableEnded?: boolean }).writableEnded === true) return;
  try { output.write(`${line}\n`); } catch { /* ignore closing pipe */ }
}

async function runExecBridge(
  cmd: Extract<ParsedBridgeCommand, { kind: "exec" }>,
  options: McpBridgeOptions,
): Promise<number> {
  const env = options.env ?? process.env;
  const error = options.error ?? process.stderr;
  const cwd = options.cwd ?? process.cwd();

  const parsedEnv = readIndexedEnvPairs(
    env,
    `${cmd.envPrefix}_ENAME_`,
    (index) => `${cmd.envPrefix}_EVAL_${index}_SECRET`,
  );
  if (!parsedEnv.ok) {
    error.write(`[ut-mcp-shim] ${parsedEnv.message}\n`);
    return 1;
  }

  const childEnv: Record<string, string> = {};
  for (const [k, v] of Object.entries(env)) {
    if (v === undefined || isBridgeEnvKey(k)) continue;
    childEnv[k] = v;
  }
  for (const [k, v] of parsedEnv.entries) {
    childEnv[k] = v;
  }

  if (options.signal?.aborted) return 143;

  const customIn = options.input;
  const customOut = options.output;
  const customErr = options.error;
  const child = spawn(cmd.command, [...cmd.args], {
    env: childEnv,
    cwd,
    stdio: [
      customIn !== undefined ? "pipe" : "inherit",
      customOut !== undefined ? "pipe" : "inherit",
      customErr !== undefined ? "pipe" : "inherit",
    ],
    windowsHide: true,
  });

  if (customIn !== undefined && child.stdin) {
    child.stdin.on("error", () => {});
    customIn.pipe(child.stdin);
  }
  if (customOut !== undefined && child.stdout) child.stdout.pipe(customOut, { end: false });
  if (customErr !== undefined && child.stderr) child.stderr.pipe(customErr, { end: false });

  const forwardSig = (sig: NodeJS.Signals) => {
    if (child.exitCode !== null || child.signalCode !== null) return;
    try { child.kill(sig); } catch { /* ignore */ }
  };
  const onSigInt = () => forwardSig("SIGINT");
  const onSigTerm = () => forwardSig("SIGTERM");
  const onAbort = () => forwardSig("SIGTERM");
  if (options.signal) {
    options.signal.addEventListener("abort", onAbort, { once: true });
  } else {
    process.on("SIGINT", onSigInt);
    process.on("SIGTERM", onSigTerm);
  }

  try {
    return await new Promise<number>((resolve) => {
      let settled = false;
      const done = (code: number) => { if (!settled) { settled = true; resolve(code); } };
      child.once("error", (err) => {
        error.write(`[ut-mcp-shim] failed to spawn ${cmd.command}: ${err.message}\n`);
        done(1);
      });
      child.once("close", (code, sig) => done(code !== null ? code : exitCodeForSignal(sig)));
    });
  } finally {
    options.signal?.removeEventListener("abort", onAbort);
    if (!options.signal) {
      process.off("SIGINT", onSigInt);
      process.off("SIGTERM", onSigTerm);
    }
    if (customIn !== undefined && child.stdin) customIn.unpipe(child.stdin);
  }
}

function forwardSseBlock(block: string, write: (line: string) => void): void {
  const dataLines: string[] = [];
  for (const rawLine of block.split(/\r?\n/)) {
    if (rawLine.startsWith("data:")) dataLines.push(rawLine.slice(5).replace(/^ /, ""));
  }
  const payload = dataLines.join("\n").trim();
  if (!payload) return;
  try { write(JSON.stringify(JSON.parse(payload))); } catch { write(payload.replace(/[\r\n]+/g, " ")); }
}

async function forwardSseResponse(res: Response, write: (line: string) => void): Promise<void> {
  if (!res.body) {
    const text = await res.text();
    for (const block of text.split(/\r?\n\r?\n/)) forwardSseBlock(block, write);
    return;
  }
  const reader = res.body.getReader();
  const dec = new TextDecoder();
  let buf = "";
  for (;;) {
    const { value, done } = await reader.read();
    if (done) break;
    buf += dec.decode(value, { stream: true });
    let m = /\r?\n\r?\n/.exec(buf);
    while (m) {
      forwardSseBlock(buf.slice(0, m.index), write);
      buf = buf.slice(m.index + m[0].length);
      m = /\r?\n\r?\n/.exec(buf);
    }
  }
  buf += dec.decode();
  if (buf.trim()) forwardSseBlock(buf, write);
}

async function runExternalHttpBridge(
  envPrefix: string,
  options: McpBridgeOptions,
): Promise<number> {
  const env = options.env ?? process.env;
  const input = options.input ?? process.stdin;
  const output = options.output ?? process.stdout;
  const error = options.error ?? process.stderr;
  const fetchImpl = options.fetch ?? globalThis.fetch;

  const urlKey = `${envPrefix}_URL`;
  const targetUrl = env[urlKey]?.trim();
  if (!targetUrl) {
    error.write(`[ut-mcp-shim] missing ${urlKey}\n`);
    return 1;
  }
  const parsedHeaders = readIndexedEnvPairs(
    env,
    `${envPrefix}_HNAME_`,
    (index) => `${envPrefix}_HVAL_${index}_SECRET`,
  );
  if (!parsedHeaders.ok) {
    error.write(`[ut-mcp-shim] ${parsedHeaders.message}\n`);
    return 1;
  }
  const extraHeaders: Record<string, string> = {};
  for (const [k, v] of parsedHeaders.entries) {
    const norm = k.trim().toLowerCase();
    if (!norm) { error.write(`[ut-mcp-shim] empty header name for ${envPrefix}\n`); return 1; }
    extraHeaders[norm] = v;
  }

  const ac = new AbortController();
  const onAbort = () => ac.abort();
  if (options.signal) {
    if (options.signal.aborted) ac.abort();
    else options.signal.addEventListener("abort", onAbort, { once: true });
  }

  const write = (line: string) => writeLineSafe(output, line);
  let sessionId: string | undefined;
  const pending = new Set<Promise<void>>();

  const forward = async (line: string, parsed: any) => {
    const id = parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed.id : undefined;
    try {
      const res = await fetchImpl(targetUrl, {
        method: "POST",
        headers: {
          "content-type": "application/json",
          accept: "application/json, text/event-stream",
          ...extraHeaders,
          ...(sessionId ? { "mcp-session-id": sessionId } : {}),
        },
        body: line,
        signal: ac.signal,
      });
      const nextSess = res.headers.get("mcp-session-id");
      if (nextSess) sessionId = nextSess;
      if (res.status === 202 || res.status === 204) {
        await res.body?.cancel().catch(() => {});
        return;
      }
      if (!res.ok) {
        const body = await res.text().catch(() => "");
        if (id !== undefined) {
          write(JSON.stringify({ jsonrpc: "2.0", id, error: { code: -32603, message: `HTTP ${res.status}: ${body.slice(0, 200)}` } }));
        }
        return;
      }
      const ct = res.headers.get("content-type") ?? "";
      if (ct.includes("text/event-stream")) {
        await forwardSseResponse(res, write);
        return;
      }
      const text = (await res.text()).trim();
      if (!text) return;
      try { write(JSON.stringify(JSON.parse(text))); } catch { write(text.replace(/[\r\n]+/g, " ")); }
    } catch (e) {
      if (ac.signal.aborted) return;
      if (id !== undefined) {
        write(JSON.stringify({ jsonrpc: "2.0", id, error: { code: -32603, message: String((e as Error)?.message ?? e) } }));
      }
    }
  };

  try {
    await new Promise<void>((resolve) => {
      const rl = createInterface({ input });
      rl.on("line", (raw) => {
        const line = raw.trim();
        if (!line) return;
        let parsed: unknown;
        try { parsed = JSON.parse(line); } catch { write(JSON.stringify({ jsonrpc: "2.0", id: null, error: { code: -32700, message: "parse error" } })); return; }
        const work = forward(line, parsed).finally(() => pending.delete(work));
        pending.add(work);
      });
      rl.once("close", () => resolve());
      ac.signal.addEventListener("abort", () => { rl.close(); resolve(); }, { once: true });
    });
    await Promise.allSettled(pending);
    return 0;
  } finally {
    options.signal?.removeEventListener("abort", onAbort);
  }
}

async function runHubBridge(
  cmd: Extract<ParsedBridgeCommand, { kind: "hub" }>,
  options: McpBridgeOptions,
): Promise<number> {
  const env = options.env ?? process.env;
  const input = options.input ?? process.stdin;
  const output = options.output ?? process.stdout;
  const fetchImpl = options.fetch ?? globalThis.fetch;

  const url = (cmd.url ?? env[UT_MCP_BRIDGE_URL] ?? env.UT_TOOL_URL ?? "").trim();
  const token = (cmd.token ?? env[UT_MCP_BRIDGE_TOKEN] ?? env.UT_TOOL_TOKEN ?? "").trim();

  const send = (msg: unknown) => writeLineSafe(output, JSON.stringify(msg));

  async function rpcHub(method: string, params?: unknown): Promise<any> {
    if (!url || !token) throw new Error("UnTread tool bridge env missing");
    const res = await fetchImpl(url, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${token}`,
      },
      body: JSON.stringify({ method, params }),
    });
    const text = await res.text();
    if (!res.ok) throw new Error(`bridge HTTP ${res.status}: ${text.slice(0, 200)}`);
    return JSON.parse(text);
  }

  // Subscribe to Hub's loopback SSE channel to push `notifications/tools/list_changed` in-place
  // without restarting the warm `agy` process.
  const eventsAc = new AbortController();
  const onAbort = () => eventsAc.abort();
  if (options.signal) {
    if (options.signal.aborted) eventsAc.abort();
    else options.signal.addEventListener("abort", onAbort, { once: true });
  }

  const startEventSubscription = async () => {
    if (!url || !token || eventsAc.signal.aborted) return;
    let eventsUrl: string;
    try {
      const u = new URL(url);
      u.pathname = "/events";
      u.search = "";
      eventsUrl = u.toString();
    } catch {
      return;
    }
    try {
      const res = await fetchImpl(eventsUrl, {
        method: "GET",
        headers: {
          accept: "text/event-stream",
          authorization: `Bearer ${token}`,
        },
        signal: eventsAc.signal,
      });
      if (!res.ok || !res.body) {
        await res.body?.cancel().catch(() => {});
        return;
      }
      const reader = res.body.getReader();
      const dec = new TextDecoder();
      let buf = "";
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        buf += dec.decode(value, { stream: true });
        let sep = /\r?\n\r?\n/.exec(buf);
        while (sep) {
          const block = buf.slice(0, sep.index);
          buf = buf.slice(sep.index + sep[0].length);
          let eventName = "";
          for (const line of block.split(/\r?\n/)) {
            if (line.startsWith("event:")) eventName = line.slice(6).trim();
          }
          if (eventName === "tools_list_changed") {
            send({ jsonrpc: "2.0", method: "notifications/tools/list_changed" });
          }
          sep = /\r?\n\r?\n/.exec(buf);
        }
      }
    } catch {
      // Event stream is best-effort; ignore abort / unsupported test bridges.
    }
  };

  void startEventSubscription();

  const pending = new Set<Promise<void>>();
  try {
    await new Promise<void>((resolve) => {
      const rl = createInterface({ input });
      rl.on("line", (line) => {
        const raw = line.trim();
        if (!raw) return;
        let req: any;
        try { req = JSON.parse(raw); } catch { return; }
        const { id, method, params } = req;

        if (method === "notifications/initialized" || method === "notifications/cancelled") return;

        if (method === "initialize") {
          send({
            jsonrpc: "2.0",
            id,
            result: {
              protocolVersion: params?.protocolVersion ?? "2024-11-05",
              capabilities: { tools: { listChanged: true } },
              serverInfo: { name: "untread-hub-bridge", version: "0.2.0" },
            },
          });
          return;
        }

        if (method === "ping") {
          if (id !== undefined) send({ jsonrpc: "2.0", id, result: {} });
          return;
        }

        if (method === "tools/list") {
          const p = rpcHub("tools/list").then(
            (r) => send({ jsonrpc: "2.0", id, result: { tools: Array.isArray(r?.tools) ? r.tools : [] } }),
            (e) => send({ jsonrpc: "2.0", id, error: { code: -32000, message: String((e as Error)?.message ?? e) } }),
          ).finally(() => pending.delete(p));
          pending.add(p);
          return;
        }

        if (method === "tools/call") {
          const p = rpcHub("tools/call", { name: params?.name, arguments: params?.arguments ?? {} }).then(
            (r) => send({
              jsonrpc: "2.0",
              id,
              result: {
                content: [{ type: "text", text: typeof r?.text === "string" ? r.text : String(r?.text ?? "") }],
                isError: Boolean(r?.isError),
              },
            }),
            (e) => send({
              jsonrpc: "2.0",
              id,
              result: { content: [{ type: "text", text: `error: ${String((e as Error)?.message ?? e)}` }], isError: true },
            }),
          ).finally(() => pending.delete(p));
          pending.add(p);
          return;
        }

        if (id !== undefined) {
          send({ jsonrpc: "2.0", id, error: { code: -32601, message: `Method not found: ${method}` } });
        }
      });

      rl.once("close", () => {
        eventsAc.abort();
        resolve();
      });
      eventsAc.signal.addEventListener("abort", () => {
        rl.close();
        resolve();
      }, { once: true });
    });
    await Promise.allSettled(pending);
    return 0;
  } finally {
    eventsAc.abort();
    options.signal?.removeEventListener("abort", onAbort);
  }
}

export async function runMcpBridge(options: McpBridgeOptions = {}): Promise<number> {
  const error = options.error ?? process.stderr;
  const parsed = parseBridgeArgs(options.args ?? []);
  if (!parsed.ok) {
    error.write(`[ut-mcp-shim] ${parsed.message}\n`);
    return 1;
  }
  if (parsed.command.kind === "exec") return runExecBridge(parsed.command, options);
  if (parsed.command.kind === "http") return runExternalHttpBridge(parsed.command.envPrefix, options);
  return runHubBridge(parsed.command, options);
}

if (import.meta.main) {
  void runMcpBridge({ args: process.argv.slice(2) }).then((code) => process.exit(code));
}
