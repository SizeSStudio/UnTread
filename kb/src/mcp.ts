import { createInterface } from "node:readline";
import type { DatabaseSync } from "node:sqlite";
import { withReadOnlyDb } from "./db.ts";
import { dispatchKbTool, isKbToolName, KB_TOOL_DEFINITIONS } from "./dispatch.ts";
import { isAccessScope, KB_VERSION } from "./types.ts";
import type { AccessScope } from "./types.ts";

interface JsonRpcRequest {
  id?: unknown;
  method?: string;
  params?: {
    name?: unknown;
    arguments?: Record<string, unknown>;
    clientInfo?: { name?: unknown };
  };
}

/**
 * Resolve UNTREAD_KB_SCOPE for stdio MCP server.
 * Unset defaults to "owner" (local developer CLI); any unrecognized or empty value fails closed to "work_only".
 */
export function resolveMcpEnvScope(raw: string | undefined): AccessScope {
  if (raw === undefined) return "owner";
  const trimmed = raw.trim();
  if (isAccessScope(trimmed)) return trimmed;
  console.error(`[kb-mcp] invalid UNTREAD_KB_SCOPE=${JSON.stringify(raw)}; failing closed to work_only`);
  return "work_only";
}

export interface McpCliOptions {
  bridgeMode: boolean;
  scope?: AccessScope;
}

export function parseMcpCliOptions(args: readonly string[]): McpCliOptions {
  let bridgeMode = false;
  let scope: AccessScope | undefined;
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (arg === "--bridge-mode") {
      bridgeMode = true;
    } else if (arg === "--scope" && args[i + 1] !== undefined) {
      const raw = args[++i]!.trim();
      if (!isAccessScope(raw)) throw new Error(`Invalid --scope ${JSON.stringify(raw)}`);
      scope = raw;
    } else if (arg?.startsWith("--scope=")) {
      const raw = arg.slice("--scope=".length).trim();
      if (!isAccessScope(raw)) throw new Error(`Invalid --scope ${JSON.stringify(raw)}`);
      scope = raw;
    } else if (arg?.startsWith("--")) {
      throw new Error(`Unknown MCP option ${arg}`);
    }
  }
  return { bridgeMode, scope };
}

export function resolveMcpServerScope(opts: { bridgeMode?: boolean; explicitScope?: AccessScope }): AccessScope {
  const strict = opts.bridgeMode === true || process.env.UNTREAD_KB_BRIDGE_STRICT === "1";
  if (strict) {
    if (!opts.explicitScope) {
      throw new Error("KB bridge mode requires an explicit --scope owner|non_sensitive|work_only");
    }
    return opts.explicitScope;
  }
  if (opts.explicitScope) return opts.explicitScope;
  return resolveMcpEnvScope(process.env.UNTREAD_KB_SCOPE);
}

function send(msg: Record<string, unknown>): void {
  process.stdout.write(JSON.stringify(msg) + "\n");
}

/**
 * Start stdio MCP server.
 * Passing a `dbPath` string (default from cli.ts) opens a short-lived read-only SQLite connection per
 * tools/call and closes it immediately in finally, so idle MCP sessions hold zero FDs and never pin WAL frames.
 */
export function startMcpServer(
  dbOrPath: DatabaseSync | string,
  logPath?: string,
  opts?: { domainLabels?: Record<string, string>; bridgeMode?: boolean; scope?: AccessScope },
): void {
  let clientName = process.env.UNTREAD_KB_CLIENT || "mcp-client";
  const argv = process.argv.slice(2);
  const mcpIndex = argv.lastIndexOf("mcp");
  const cliOpts = parseMcpCliOptions(mcpIndex >= 0 ? argv.slice(mcpIndex + 1) : []);
  const envScope: AccessScope = resolveMcpServerScope({
    bridgeMode: opts?.bridgeMode === true || cliOpts.bridgeMode,
    explicitScope: opts?.scope ?? cliOpts.scope,
  });
  process.stdout.on("error", (err: NodeJS.ErrnoException) => {
    if (err?.code === "EPIPE") process.exit(0);
  });

  const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
  rl.on("line", (line) => {
    if (!line.trim()) return;
    let req: JsonRpcRequest;
    try {
      req = JSON.parse(line) as JsonRpcRequest;
    } catch {
      return;
    }
    const id = req.id;
    const method = req.method;
    if (method === "notifications/initialized") return;

    try {
      if (method === "initialize") {
        if (typeof req.params?.clientInfo?.name === "string" && req.params.clientInfo.name) {
          clientName = `${clientName}:${req.params.clientInfo.name}`;
        }
        send({
          jsonrpc: "2.0",
          id,
          result: {
            protocolVersion: "2024-11-05",
            capabilities: { tools: {} },
            serverInfo: { name: "untread-kb", version: KB_VERSION },
          },
        });
      } else if (method === "tools/list") {
        send({ jsonrpc: "2.0", id, result: { tools: KB_TOOL_DEFINITIONS } });
      } else if (method === "tools/call") {
        const name = String(req.params?.name ?? "");
        const args = (req.params?.arguments ?? {}) as Record<string, unknown>;
        if (!isKbToolName(name)) {
          send({ jsonrpc: "2.0", id, error: { code: -32601, message: `Unknown tool: ${name}` } });
          return;
        }
        const res =
          typeof dbOrPath === "string"
            ? withReadOnlyDb(dbOrPath, (roDb) =>
                dispatchKbTool(roDb, name, args, {
                  scope: envScope,
                  client: clientName,
                  logPath,
                  domainLabels: opts?.domainLabels,
                  readOnly: true,
                }),
              )
            : dispatchKbTool(dbOrPath, name, args, {
                scope: envScope,
                client: clientName,
                logPath,
                domainLabels: opts?.domainLabels,
              });
        if (!res.ok) {
          send({ jsonrpc: "2.0", id, error: { code: -32000, message: res.error || "tool execution failed" } });
          return;
        }
        send({ jsonrpc: "2.0", id, result: { content: [{ type: "text", text: res.text }] } });
      } else if (id !== undefined) {
        send({ jsonrpc: "2.0", id, error: { code: -32601, message: `Unsupported method: ${String(method)}` } });
      }
    } catch (err) {
      if (id !== undefined) {
        const message = err instanceof Error ? err.message : String(err);
        send({ jsonrpc: "2.0", id, error: { code: -32000, message } });
      }
    }
  });
}
