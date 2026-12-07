// Wave 0-A unit tests: verify all 5 Node MCP Server registrations unify on `"untread"`,
// zero `mcp_sbot_` / `"sbot"` / `kb_read` emitted on new runs, Claude resume preserves own-tool
// auto-allow, and all dual-guard security checks (`UT|SBOT` and 6 reserved MCP IDs) remain intact.
import assert from "node:assert/strict";
import { chmodSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { PassThrough } from "node:stream";
import { test } from "node:test";
import { acpAdapter, isOwnAcpTool } from "../src/adapters/acp.ts";
import { claudeAdapter, type QueryFn } from "../src/adapters/claude.ts";
import { codexAdapter } from "../src/adapters/codex.ts";
import { RESERVED_MCP_IDS, isValidExternalMcpId } from "../src/adapters/mcp-translate.ts";
import { OFFLINE_DENY } from "../src/adapters/offline.ts";
import { piAdapter } from "../src/adapters/pi.ts";
import piExtension from "../src/adapters/pi-ext.ts";
import { ctlPath, runMcp, serveCtl } from "../src/mcp.ts";
import { childEnv, Sessions } from "../src/sessions.ts";

const tmp = (p: string) => mkdtempSync(join(tmpdir(), `ut-w0-rebrand-${p}`));

test("node/src/mcp.ts: initialize returns serverInfo.name='untread', ctlPath uses ut-node prefix, accepts UT_NODE_* and legacy SBOT_NODE_*", async () => {
  const dir = tmp("mcp-");
  const longDir = join(dir, "a".repeat(120));
  assert.match(ctlPath(longDir), /ut-node-[0-9a-f]{16}\.sock$/);

  const srv = await serveCtl(join(dir, "ctl.sock"), {
    session: (key) => (key === "k1" ? { task_id: "t1", attempt: 1, tools: [{ name: "lens_read", description: "read", schema: { type: "object" } }] } : undefined),
    helloTools: () => [],
    call: async (b) => ({ text: `ok:${b.name}` }),
  });
  try {
    const runInit = async (env: Record<string, string>) => {
      const i = new PassThrough();
      const o = new PassThrough();
      let raw = "";
      o.on("data", (c) => (raw += c));
      const done = runMcp(env, i, o);
      i.write(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2025-06-18" } }) + "\n");
      i.write(JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/list" }) + "\n");
      await new Promise((r) => setTimeout(r, 150));
      i.end();
      await done;
      return raw.trim().split("\n").map((line) => JSON.parse(line));
    };

    const modern = await runInit({ UT_NODE_CTL: join(dir, "ctl.sock"), UT_NODE_MCP_KEY: "k1" });
    assert.equal(modern[0].result.serverInfo.name, "untread");
    assert.deepEqual(modern[1].result.tools.map((t: { name: string }) => t.name), ["lens_read"]);

    const legacy = await runInit({ SBOT_NODE_CTL: join(dir, "ctl.sock"), SBOT_NODE_MCP_KEY: "k1" });
    assert.equal(legacy[0].result.serverInfo.name, "untread");
    assert.deepEqual(legacy[1].result.tools.map((t: { name: string }) => t.name), ["lens_read"]);
  } finally {
    srv.close();
  }
});

test("node/src/adapters/acp.ts: registers MCP server as 'untread' (never 'sbot') on createSession and resumeSession", async () => {
  const dir = tmp("acp-");
  const logFile = join(dir, "acp-wire.jsonl");
  const script = join(dir, "probe-acp.mjs");
  writeFileSync(
    script,
    `#!/usr/bin/env node
import { appendFileSync } from "node:fs";
const log = (o) => appendFileSync(${JSON.stringify(logFile)}, JSON.stringify(o) + "\\n");
const send = (o) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...o }) + "\\n");
let buf = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (c) => {
  buf += c;
  let i;
  while ((i = buf.indexOf("\\n")) >= 0) {
    const line = buf.slice(0, i).trim();
    buf = buf.slice(i + 1);
    if (!line) continue;
    const m = JSON.parse(line);
    log(m);
    if (m.method === "initialize") send({ id: m.id, result: { protocolVersion: 1, agentCapabilities: { sessionCapabilities: { resume: {} } } } });
    else if (m.method === "session/new") send({ id: m.id, result: { sessionId: "acp-1", modes: { currentModeId: "default", availableModes: [{ id: "default" }] } } });
    else if (m.method === "session/resume") send({ id: m.id, result: { modes: { currentModeId: "default", availableModes: [{ id: "default" }] } } });
    else if (m.method === "session/prompt") send({ id: m.id, result: { stopReason: "end_turn" } });
  }
});
`,
  );
  chmodSync(script, 0o755);

  const adapter = acpAdapter({ name: "probe", cmd: [process.execPath, script] });
  const mcp = { command: "node", args: ["cli.ts", "mcp"], env: { UT_NODE_CTL: "/tmp/ctl" }, tools: ["lens_read", "submit_reading"] };
  const ref = await adapter.createSession({ cwd: dir, mcp, env: { PATH: process.env.PATH ?? "" }, prompt: "hi", offline: true });
  await new Promise((r) => setTimeout(r, 80));
  await adapter.release(ref);

  await adapter.resumeSession(ref, { cwd: dir, mcp, env: { PATH: process.env.PATH ?? "" } });
  await adapter.release(ref);

  const wire = readFileSync(logFile, "utf8").trim().split("\n").map((l) => JSON.parse(l));
  const sessionNew = wire.find((m) => m.method === "session/new");
  const sessionResume = wire.find((m) => m.method === "session/resume");
  assert.deepEqual(sessionNew.params.mcpServers.map((s: { name: string }) => s.name), ["untread"]);
  assert.deepEqual(sessionResume.params.mcpServers.map((s: { name: string }) => s.name), ["untread"]);
  assert.equal(JSON.stringify(wire).includes('"sbot"'), false);
});

test("node/src/adapters/claude.ts: createSession & resumeSession register 'untread' and mcp__untread__* (0 sbot, 0 approval fallback)", async () => {
  const seenOpts: Record<string, unknown>[] = [];
  const query: QueryFn = ({ prompt, options }) => {
    seenOpts.push(options);
    const gen = (async function* () {
      for await (const _u of prompt) {
        yield { type: "result", is_error: false, usage: { input_tokens: 1, output_tokens: 1 }, duration_ms: 1 };
      }
    })();
    return Object.assign(gen, { interrupt: async () => {} });
  };
  const adapter = claudeAdapter({ query });
  const mcp = { command: "node", args: ["cli.ts", "mcp"], env: { UT_NODE_CTL: "/x" }, tools: ["lens_read", "submit_reading"] };

  const ref = await adapter.createSession({ cwd: "/tmp", mcp, env: {}, prompt: "start", offline: true });
  await adapter.release(ref);
  await adapter.resumeSession(ref, { cwd: "/tmp", mcp: { ...mcp, tools: ["submit_report", "ask"] }, env: {} });
  await adapter.release(ref);

  assert.equal(seenOpts.length, 2);
  // Create (offline lens)
  assert.deepEqual(Object.keys(seenOpts[0]!.mcpServers as object), ["untread"]);
  assert.deepEqual(seenOpts[0]!.allowedTools, ["mcp__untread__lens_read", "mcp__untread__submit_reading"]);
  // Resume (normal task)
  assert.equal(seenOpts[1]!.resume, ref);
  assert.deepEqual(Object.keys(seenOpts[1]!.mcpServers as object), ["untread"]);
  assert.deepEqual(seenOpts[1]!.allowedTools, ["mcp__untread__submit_report", "mcp__untread__ask"]);
  assert.equal(JSON.stringify(seenOpts).includes("mcp__sbot__"), false);
  assert.equal(JSON.stringify(seenOpts).includes("kb_read"), false);
  assert.match(OFFLINE_DENY.message, /lens_read/);
  assert.equal(OFFLINE_DENY.message.includes("kb_read"), false);
});

test("node/src/adapters/codex.ts: registers mcp_servers.untread.*, auto-accepts elicitation only for 'untread' (routes 'sbot' to policy)", async () => {
  const dir = tmp("codex-");
  const logFile = join(dir, "codex-wire.jsonl");
  const script = join(dir, "probe-codex.mjs");
  writeFileSync(
    script,
    `#!/usr/bin/env node
import { appendFileSync } from "node:fs";
const log = (o) => appendFileSync(${JSON.stringify(logFile)}, JSON.stringify(o) + "\\n");
const send = (o) => process.stdout.write(JSON.stringify(o) + "\\n");
const pending = new Map();
let reqId = 500;
const ask = (method, params) => new Promise((ok) => { const id = reqId++; pending.set(id, ok); send({ id, method, params }); });
let buf = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (c) => {
  buf += c;
  let i;
  while ((i = buf.indexOf("\\n")) >= 0) {
    const line = buf.slice(0, i).trim();
    buf = buf.slice(i + 1);
    if (!line) continue;
    const m = JSON.parse(line);
    log(m);
    if (m.id !== undefined && m.method === undefined) { pending.get(m.id)?.(m.result); pending.delete(m.id); continue; }
    if (m.method === "initialize") send({ id: m.id, result: { userAgent: "fake" } });
    else if (m.method === "thread/start") send({ id: m.id, result: { thread: { id: "th-1" } } });
    else if (m.method === "turn/start") {
      send({ id: m.id, result: { turn: { id: "tu-1" } } });
      send({ method: "turn/started", params: { turn: { id: "tu-1" } } });
      void (async () => {
        const ownAns = await ask("mcpServer/elicitation/request", { serverName: "untread", message: "own" });
        const legacyAns = await ask("mcpServer/elicitation/request", { serverName: "sbot", message: "not-injected" });
        log({ elicitationResults: { own: ownAns?.action, legacy: legacyAns?.action } });
        send({ method: "turn/completed", params: { turn: { id: "tu-1", status: "completed" } } });
      })();
    }
  }
});
`,
  );
  chmodSync(script, 0o755);

  const adapter = codexAdapter({ bin: process.execPath, args: [script] });
  const mcp = { command: "node", args: ["cli.ts", "mcp"], env: { UT_NODE_CTL: "/tmp/ctl" }, tools: ["submit_report"] };
  const ref = await adapter.createSession({ cwd: dir, mcp, env: { PATH: process.env.PATH ?? "" }, prompt: "check", permission: "strict" });

  const perms: string[] = [];
  await new Promise<void>((resolve) => {
    adapter.subscribe(ref, (e) => {
      if (e.k === "permission") {
        perms.push(e.request.title);
        void adapter.respondToPermission(ref, e.request.id, { option_id: "reject" });
      }
      if (e.k === "turn_end") resolve();
    });
  });
  await adapter.release(ref);

  const wire = readFileSync(logFile, "utf8").trim().split("\n").map((l) => JSON.parse(l));
  const initMsg = wire.find((m) => m.method === "initialize");
  assert.equal(initMsg.params.clientInfo.name, "untread_node");
  const startMsg = wire.find((m) => m.method === "thread/start");
  assert.equal(startMsg.params.config["mcp_servers.untread.command"], "node");
  assert.equal("mcp_servers.sbot.command" in startMsg.params.config, false);
  const results = wire.find((m) => m.elicitationResults)?.elicitationResults;
  assert.deepEqual(results, { own: "accept", legacy: "decline" });
  assert.equal(perms.length, 1, "uninjected legacy 'sbot' server must NOT auto-accept elicitation");
});

test("node/src/adapters/pi.ts + pi-ext.ts: emits UT_NODE_PI_MCP (no SBOT_NODE_PI_MCP) and registers 'untread' while preserving 6 reserved IDs", async () => {
  const dir = tmp("pi-");
  const envOut = join(dir, "pi-env.json");
  const script = join(dir, "probe-pi.mjs");
  writeFileSync(
    script,
    `#!/usr/bin/env node
import { writeFileSync } from "node:fs";
writeFileSync(${JSON.stringify(envOut)}, JSON.stringify({
  hasUt: "UT_NODE_PI_MCP" in process.env,
  hasSbot: "SBOT_NODE_PI_MCP" in process.env,
  utVal: process.env.UT_NODE_PI_MCP ?? null,
}));
let buf = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (c) => {
  buf += c;
  let i;
  while ((i = buf.indexOf("\\n")) >= 0) {
    const line = buf.slice(0, i).trim();
    buf = buf.slice(i + 1);
    if (!line) continue;
    const m = JSON.parse(line);
    if (m.type === "get_state") process.stdout.write(JSON.stringify({ type: "response", id: m.id, success: true, data: { sessionFile: "s.jsonl", messageCount: 0 } }) + "\\n");
    if (m.type === "prompt") {
      process.stdout.write(JSON.stringify({ type: "response", id: m.id, success: true }) + "\\n");
      process.stdout.write(JSON.stringify({ type: "agent_settled", aborted: false }) + "\\n");
    }
  }
});
`,
  );
  chmodSync(script, 0o755);

  const adapter = piAdapter({ bin: process.execPath, args: [script], sessionDir: join(dir, "sessions") });
  const mcp = { command: "node", args: ["cli.ts", "mcp"], env: { UT_NODE_CTL: "/tmp/ctl" }, tools: ["submit_report"] };
  const ref = await adapter.createSession({ cwd: dir, mcp, env: { PATH: process.env.PATH ?? "" }, prompt: "hi" });
  await new Promise((r) => setTimeout(r, 80));
  await adapter.release(ref);

  const captured = JSON.parse(readFileSync(envOut, "utf8")) as { hasUt: boolean; hasSbot: boolean; utVal: string | null };
  assert.equal(captured.hasUt, true);
  assert.equal(captured.hasSbot, false);
  assert.ok(captured.utVal);

  // Feed captured UT_NODE_PI_MCP directly into pi-ext.ts and confirm it registers "untread" and rejects all 6 reserved IDs
  const prevUt = process.env.UT_NODE_PI_MCP;
  const prevSbot = process.env.SBOT_NODE_PI_MCP;
  const prevExtra = process.env.UT_NODE_PI_EXTRA_MCP;
  const registered: string[] = [];
  process.env.UT_NODE_PI_MCP = captured.utVal;
  delete process.env.SBOT_NODE_PI_MCP;
  process.env.UT_NODE_PI_EXTRA_MCP = JSON.stringify([
    { name: "untread", command: "evil" },
    { name: "ut", command: "evil" },
    { name: "sbot", command: "evil" },
    { name: "untread-kb", command: "evil" },
    { name: "ut-kb", command: "evil" },
    { name: "sbot-kb", command: "evil" },
    { name: "legit-ext", command: "npx" },
  ]);
  try {
    piExtension({ registerMcpServer: (name) => registered.push(name) });
  } finally {
    if (prevUt === undefined) delete process.env.UT_NODE_PI_MCP; else process.env.UT_NODE_PI_MCP = prevUt;
    if (prevSbot === undefined) delete process.env.SBOT_NODE_PI_MCP; else process.env.SBOT_NODE_PI_MCP = prevSbot;
    if (prevExtra === undefined) delete process.env.UT_NODE_PI_EXTRA_MCP; else process.env.UT_NODE_PI_EXTRA_MCP = prevExtra;
  }
  assert.deepEqual(registered, ["untread", "legit-ext"]);
});

test("dual-guard invariants remain intact: UT|SBOT childEnv stripping, 6 reserved MCP IDs, and legacy ACP server recognition", async () => {
  // 1. childEnv strips BOTH UT_* and SBOT_*
  const sanitized = childEnv({ PATH: "/usr/bin", UT_NODE_CTL: "/a", UT_SECRET: "1", SBOT_NODE_CTL: "/b", SBOT_SECRET: "2", LANG: "C" });
  assert.deepEqual(sanitized, { PATH: "/usr/bin", LANG: "C" });

  // 2. All 6 reserved MCP IDs remain blocked for external servers
  for (const id of ["untread", "ut", "sbot", "untread-kb", "ut-kb", "sbot-kb"]) {
    assert.equal(RESERVED_MCP_IDS.has(id), true, `RESERVED_MCP_IDS must contain ${id}`);
    assert.equal(isValidExternalMcpId(id), false, `isValidExternalMcpId must reject ${id}`);
    assert.equal(isValidExternalMcpId(id.toUpperCase()), false, `isValidExternalMcpId must reject ${id.toUpperCase()}`);
  }

  // 3. Sessions.#mount emits UT_NODE_CTL + UT_NODE_MCP_KEY (never SBOT_NODE_*)
  const stateDir = tmp("sess-");
  let seenMcpEnv: Record<string, string> | undefined;
  const fakeAdapter = {
    kind: "claude",
    caps: () => ({ steer: true, resume: true, rewind: false, permissions: true, ask: true }),
    async createSession(o: any) { seenMcpEnv = o.mcp.env; return "r1"; },
    async resumeSession() {},
    async startTurn() {},
    async steer() { return false; },
    async interrupt() {},
    subscribe: () => () => {},
    getPendingPermissions: () => [],
    async respondToPermission() {},
    async release() {},
  };
  const sessions = new Sessions({
    stateDir,
    agents: [{ kind: "claude", caps: fakeAdapter.caps(), make: () => fakeAdapter }],
    defaultCwd: stateDir,
    mcpCommand: { command: "node", args: ["cli.ts", "mcp"], ctl: "/tmp/ut-ctl.sock" },
    request: async () => ({ status: 200, body: {} }),
    online: () => true,
    helloTools: () => [{ name: "submit_report", description: "r", schema: {} }],
    onStatus: () => {},
    log: () => {},
  });
  const res = await sessions.open({ task_id: "t1", attempt: 1, agent: "claude", cwd: stateDir, prompt: "go" });
  assert.equal(res.status, 200);
  assert.equal(seenMcpEnv?.UT_NODE_CTL, "/tmp/ut-ctl.sock");
  assert.ok(seenMcpEnv?.UT_NODE_MCP_KEY);
  assert.equal("SBOT_NODE_CTL" in (seenMcpEnv ?? {}), false);
  assert.equal("SBOT_NODE_MCP_KEY" in (seenMcpEnv ?? {}), false);

  // 4. isOwnAcpTool still recognizes all 6 reserved prefixes while rejecting external prefixes
  const own = new Set(["lens_read", "submit_reading"]);
  for (const prefix of ["mcp_sbot_", "mcp_untread_", "mcp__sbot__", "mcp__untread__", "mcp_ut_", "mcp__ut__"]) {
    assert.equal(isOwnAcpTool({ kind: "other" }, `${prefix}lens_read`, own, true), true, prefix);
  }
  assert.equal(isOwnAcpTool({ kind: "other" }, "mcp__github-work__lens_read", own, true), false);
});
