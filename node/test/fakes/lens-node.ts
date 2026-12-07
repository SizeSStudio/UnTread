// The real node daemon (runNode) on the hub's local socket, with Claude Code stood in by a fake query() — for the W5d
// smoke (hub/test/smoke-w5d.ts spawns this; it is never imported). The fake does what a lens session would: checks the
// offline options the adapter handed it (prints them as one `LENS-OPTS {…}` line), starts the sbot MCP program it was
// given and, over MCP stdio, lists the tools, reads the material and submits a reading. Fictional text only.
// env: SBOT_NODE_SOCK, SBOT_NODE_STATE, SBOT_NODE_CONFIG, SBOT_NODE_CWD (the smoke sets them inside its own home).
import { spawn } from "node:child_process";
import { claudeAdapter, type QueryFn } from "../../src/adapters/claude.ts";
import { runNode, targetOf, type Stop } from "../../src/main.ts";

/** one MCP stdio client: newline-delimited JSON-RPC, as `sbot-node mcp` speaks it */
function mcpClient(cfg: { command: string; args?: string[]; env?: Record<string, string> }) {
  const p = spawn(cfg.command, cfg.args ?? [], { env: { ...process.env, ...(cfg.env ?? {}) }, stdio: ["pipe", "pipe", "ignore"] });
  const wait = new Map<number, (r: any) => void>();
  let buf = "", n = 0;
  p.stdout.setEncoding("utf8");
  p.stdout.on("data", (c: string) => {
    buf += c;
    let i: number;
    while ((i = buf.indexOf("\n")) >= 0) {
      const line = buf.slice(0, i); buf = buf.slice(i + 1);
      if (!line.trim()) continue;
      const m = JSON.parse(line);
      wait.get(m.id)?.(m); wait.delete(m.id);
    }
  });
  const rpc = (method: string, params: unknown = {}) => new Promise<any>((ok) => {
    const id = ++n;
    wait.set(id, ok);
    p.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
  });
  return { rpc, close: () => { p.stdin.end(); p.kill(); } };
}

const fakeQuery: QueryFn = ({ prompt, options }) => {
  const gen = (async function* () {
    for await (const _u of prompt) {
      yield { type: "system", subtype: "init", pid: process.pid };
      const o = options as any;
      const probe = await o.canUseTool?.("Bash", { command: "curl example.invalid" });
      console.log(`LENS-OPTS ${JSON.stringify({
        tools: o.tools, settingSources: o.settingSources, strictMcpConfig: o.strictMcpConfig, permissionMode: o.permissionMode,
        mcp: Object.keys(o.mcpServers ?? {}), allowed: o.allowedTools, bash: probe?.behavior,
      })}`);
      const mcp = mcpClient(o.mcpServers.untread);
      try {
        await mcp.rpc("initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "fake-claude", version: "0" } });
        const list = await mcp.rpc("tools/list");
        const names = (list.result?.tools ?? []).map((t: { name: string }) => t.name);
        const files = await mcp.rpc("tools/call", { name: "lens_read", arguments: {} });
        const job = await mcp.rpc("tools/call", { name: "lens_read", arguments: { path: "job.md" } });
        const sub = await mcp.rpc("tools/call", { name: "submit_reading", arguments: {
          reading: "（虚构的看法）卦里地天泰，九二动：眼下的变动有人帮衬，宜包容、先探路，不宜急于求成。",
          notice: ["谈条件时别一口答应（虚构）"], claims: [{ claim: "两周内会有一次面谈（虚构）", revisit_at: "2026-12-12" }],
        } });
        console.log(`LENS-RUN ${JSON.stringify({ names, files: files.result?.content?.[0]?.text?.split("\n").length ?? 0, job: (job.result?.content?.[0]?.text ?? "").length, submitted: !sub.result?.isError })}`);
      } finally { mcp.close(); }
      yield { type: "result", is_error: false, usage: { input_tokens: 1, output_tokens: 1 }, duration_ms: 1 };
    }
  })();
  return Object.assign(gen, { interrupt: async () => {} });
};

const stop: Stop = { now: false };
process.on("SIGTERM", () => { stop.now = true; });
const a = claudeAdapter({ query: fakeQuery });
await runNode({ target: targetOf(), stop, agents: [{ kind: "claude", version: "0.0.0-fake", caps: a.caps(), make: () => claudeAdapter({ query: fakeQuery }) }] });
process.exit(0);
