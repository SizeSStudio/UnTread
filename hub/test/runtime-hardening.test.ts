// Runtime hardening integration & unit tests:
// 1. AgyAcpRunner credential-free mcp-bridge mode (UT_MCP_BRIDGE_* env, exec wrapper stripping bridge vars, HTTP bridge)
// 2. Strip undeclared `toolSummary` before Zod callTool while preserving declared `toolSummary`
// 3. `cancelGraceMs` force-kill on wedged ACP process after `session/cancel`
// 4. `steer()` delivery tracking returning rejected/cancelled/unsettled inbox_ids in `RunResult.undelivered`
// 5. In-place `notifications/tools/list_changed` without dropping warm ACP lane
// 6. Warm-lane `maxResident` LRU eviction of oldest idle lane
// 7. ACP `usage_update` capture -> `getContextUsage(lane)` + `compact(lane)`
// 8. Dispatcher prompt cache protection (`o.system` byte-identical across turns; volatile live context in leading input line; `others` isolated) + `/compact` + `contextUsage`/`compactLane`
// 9. Proxy per-(endpoint, model) cooldown memory on HTTP 429 Retry-After & usage limit routing directly to fallback
// 10. Scheduler hourly/cron + private `job.<name>.handoff` + `no_news` suppression
// 11. Sentinel 4-state task staleness classification (waiting_node, interrupted, waiting_card, stuck_running)
// Fictional data only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { writeFileSync } from "node:fs";
import http from "node:http";
import { PassThrough } from "node:stream";
import { join } from "node:path";
import { z } from "zod";
import "./helpers.ts";
import { ambientHome, tempHome } from "./helpers.ts";
import { until, w1dHome } from "./w1d-helpers.ts";
import { loadAll, useConfigDir } from "../src/config/load.ts";
import { loadSecrets } from "../src/secrets.ts";
import { openDb } from "../src/db/db.ts";
import { kvGet, run as ambientRun } from "../src/db/ambient.ts";
import { AgyAcpRunner, stripUndeclaredToolSummary } from "../src/runner/agy-acp.ts";
import {
  bridgeHttpMcpServer,
  bridgeStdioMcpServer,
  isBridgeEnvKey,
  runMcpBridge,
  UT_MCP_BRIDGE_TOKEN,
  UT_MCP_BRIDGE_URL,
} from "../src/runner/mcp-shim.ts";
import { Dispatcher } from "../src/dispatch.ts";
import { ingest } from "../src/inbox.ts";
import { issueToken, parseRetryAfterMs, startProxy, type ModelCooldown } from "../src/proxy.ts";
import {
  clearJobHandoff,
  getJobHandoff,
  isNoNews,
  nextCronDue,
  nextDue,
  Scheduler,
  setJobHandoff,
} from "../src/timers/schedule.ts";
import { checks } from "../src/timers/sentinel.ts";
import { wallTime } from "../src/time.ts";
import { setAdminSink } from "../src/notify.ts";
import type { ToolCtx, ToolDef } from "../src/tools/registry.ts";
import type { RunOpts, RunResult, Runner } from "../src/runner/types.ts";

test("credential-free mcp-bridge keeps all tokens/secrets out of session/new mcpServers JSON and exec wrapper strips bridge vars", async () => {
  const h = tempHome("agy-cred-free-bridge");
  useConfigDir(h.config);
  writeFileSync(join(h.root, "secrets.env"), "EXT_STDIO_SECRET=stdio_secret_val_999\nEXT_HTTP_TOKEN=http_bearer_val_888\n", { mode: 0o600 });
  loadSecrets(join(h.root, "secrets.env"));
  writeFileSync(
    join(h.config, "models.yaml"),
    "harness:\n  kind: agy-acp\n  model: gemini-4-neon\n  thought_level: high\n",
  );
  const extProbe = join(h.root, "ext-stdio-probe.mjs");
  writeFileSync(
    extProbe,
    `process.stdout.write(JSON.stringify({
  own: process.env.EXT_STDIO_SECRET || null,
  leakedUrl: process.env.UT_MCP_BRIDGE_URL || null,
  leakedTok: process.env.UT_MCP_BRIDGE_TOKEN || null,
  leakedToolTok: process.env.UT_TOOL_TOKEN || null,
}));\n`,
    "utf8",
  );
  writeFileSync(
    join(h.config, "mcp.yaml"),
    [
      "inject_untread: true",
      "servers:",
      "  - id: ext-stdio",
      "    transport: stdio",
      `    command: ${process.execPath}`,
      `    args: [${JSON.stringify(extProbe)}]`,
      "    secret_env: [EXT_STDIO_SECRET]",
      "  - id: ext-http",
      "    transport: http",
      "    url: http://127.0.0.1:9/mcp",
      "    bearer_secret: EXT_HTTP_TOKEN",
    ].join("\n"),
  );
  loadAll();
  const db = openDb(h.db);

  // Fake ACP agent records exact mcpServers payload + invokes ext-stdio exec wrapper + calls strict Hub tool with extra toolSummary
  const fakeAgy = join(h.root, "fake-agy-bridge.mjs");
  writeFileSync(
    fakeAgy,
    `
import { spawn, execFileSync } from "node:child_process";
import { createInterface } from "node:readline";
const rl = createInterface({ input: process.stdin });
const send = (m) => process.stdout.write(JSON.stringify(m) + "\\n");
let mcpProc = null;
let mcpPending = new Map();
let mcpSeq = 0;
let capturedServers = null;
let extStdioOut = null;

function startMcp(srv) {
  const env = { ...process.env };
  for (const e of srv.env || []) env[e.name] = e.value;
  mcpProc = spawn(srv.command, srv.args, { stdio: ["pipe", "pipe", "pipe"], env });
  const mrl = createInterface({ input: mcpProc.stdout });
  mrl.on("line", (l) => {
    const j = JSON.parse(l);
    if (j.id !== undefined) {
      const p = mcpPending.get(j.id);
      if (p) { mcpPending.delete(j.id); p.resolve(j); }
    }
  });
}
function callMcp(method, params) {
  const id = ++mcpSeq;
  return new Promise((resolve) => {
    mcpPending.set(id, { resolve });
    mcpProc.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\\n");
  });
}

rl.on("line", async (line) => {
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    send({ jsonrpc: "2.0", id: msg.id, result: { protocolVersion: 1, agentCapabilities: {} } });
  } else if (msg.method === "session/new") {
    capturedServers = msg.params?.mcpServers || [];
    const untread = capturedServers.find((s) => s.name === "untread");
    if (untread) {
      startMcp(untread);
      await callMcp("initialize", {});
    }
    const ext = capturedServers.find((s) => s.name === "ext-stdio");
    if (ext) {
      const env = { ...process.env };
      for (const e of ext.env || []) env[e.name] = e.value;
      extStdioOut = execFileSync(ext.command, ext.args, { env, encoding: "utf8" });
    }
    send({ jsonrpc: "2.0", id: msg.id, result: { sessionId: "cred-free-1" } });
  } else if (msg.method === "session/set_config_option") {
    send({ jsonrpc: "2.0", id: msg.id, result: {} });
  } else if (msg.method === "session/prompt") {
    // Call strict Hub tool WITH Antigravity's synthetic toolSummary arg
    const r = await callMcp("tools/call", { name: "strict_echo", arguments: { msg: "ok", toolSummary: "Antigravity summary" } });
    const out = JSON.stringify({
      serversJson: JSON.stringify(capturedServers),
      hasBridgeEnvInAgy: Boolean(process.env.UT_MCP_BRIDGE_URL && process.env.UT_MCP_BRIDGE_TOKEN),
      extStdio: JSON.parse(extStdioOut || "{}"),
      strictResult: r?.result?.content?.[0]?.text ?? "",
      strictError: Boolean(r?.result?.isError),
    });
    send({ jsonrpc: "2.0", method: "session/update", params: { update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: out } } } });
    send({ jsonrpc: "2.0", id: msg.id, result: { stopReason: "end_turn" } });
  }
});
`,
    "utf8",
  );

  const strictTool: ToolDef = {
    name: "strict_echo",
    description: "strict schema tool",
    schema: z.object({ msg: z.string() }).strict(),
    level: "L0",
    cols: { typed: true, system: true, others: false },
    readOnly: true,
    exec: async (a) => `STRICT:${a.msg}`,
  };
  const withSummaryTool: ToolDef = {
    name: "keeps_summary",
    description: "declares toolSummary",
    schema: z.object({ msg: z.string(), toolSummary: z.string().optional() }).strict(),
    level: "L0",
    cols: { typed: true, system: true, others: false },
    readOnly: true,
    exec: async (a) => `${a.msg}|${a.toolSummary}`,
  };
  assert.deepEqual(stripUndeclaredToolSummary(strictTool, { msg: "x", toolSummary: "drop" }), { msg: "x" });
  assert.deepEqual(stripUndeclaredToolSummary(withSummaryTool, { msg: "x", toolSummary: "keep" }), { msg: "x", toolSummary: "keep" });

  const runner = new AgyAcpRunner(h.pi, {
    spawnFn: ((_cmd: string, _args: readonly string[], opts: any) => spawn(process.execPath, [fakeAgy], opts)) as typeof spawn,
  });

  try {
    const ctx: ToolCtx = {
      db, h, run_id: "r-cred-1", lane: "console:main", src: "owner@client", col: "typed",
      turn: { channel: "client", surface: "client", lane: "console:main", src: "owner@client" },
      replies: 0,
    };
    const res = await runner.run({
      lane: "console:main", role: "main", tier: "chat", system: "SOUL", input: "check-bridge",
      tools: [strictTool], ctx, token: "t", signal: new AbortController().signal, onItem: () => {},
    });
    assert.equal(res.stop, "done", res.error ?? "");
    const data = JSON.parse(res.output);
    assert.equal(data.hasBridgeEnvInAgy, true);
    // ZERO secrets or tokens in session/new mcpServers JSON!
    assert.ok(!data.serversJson.includes("UT_TOOL_TOKEN"), "mcpServers must never contain UT_TOOL_TOKEN");
    assert.ok(!data.serversJson.includes("UT_TOOL_URL"), "mcpServers must never contain UT_TOOL_URL");
    assert.ok(!data.serversJson.includes("stdio_secret_val_999"), "mcpServers must never contain stdio secret");
    assert.ok(!data.serversJson.includes("http_bearer_val_888"), "mcpServers must never contain HTTP bearer secret");
    // External stdio child received ONLY its own secret and ZERO bridge vars!
    assert.deepEqual(data.extStdio, {
      own: "stdio_secret_val_999",
      leakedUrl: null,
      leakedTok: null,
      leakedToolTok: null,
    });
    // Strict Zod schema passed after undeclared toolSummary was stripped
    assert.equal(data.strictError, false);
    assert.equal(data.strictResult, "STRICT:ok");
  } finally {
    runner.close();
    db.close();
    useConfigDir(undefined);
  }
});

test("mcp-shim external HTTP bridge mode forwards Streamable HTTP + secret headers from env prefix", async () => {
  assert.equal(isBridgeEnvKey(UT_MCP_BRIDGE_URL), true);
  assert.equal(isBridgeEnvKey(UT_MCP_BRIDGE_TOKEN), true);
  assert.equal(isBridgeEnvKey("UT_MCP_BRIDGE_STDIO_0_EVAL_0_SECRET"), true);
  assert.equal(isBridgeEnvKey("NORMAL_VAR"), false);

  const bridgedStdio = bridgeStdioMcpServer({ command: "node", args: ["shim.ts"] }, { name: "s", command: "echo", env: { K: "V" } }, 0);
  assert.equal(bridgedStdio.server.env.length, 0);
  assert.equal(bridgedStdio.env.UT_MCP_BRIDGE_STDIO_0_EVAL_0_SECRET, "V");

  const seenHeaders: Record<string, string | undefined>[] = [];
  const srv = http.createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on("data", (c: Buffer) => chunks.push(c)).on("end", () => {
      seenHeaders.push({ auth: req.headers.authorization, sess: req.headers["mcp-session-id"] as string | undefined });
      const msg = JSON.parse(Buffer.concat(chunks).toString("utf8"));
      res.writeHead(200, { "content-type": "application/json", "mcp-session-id": "sess-http-42" });
      res.end(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { ok: msg.method } }));
    });
  });
  await new Promise<void>((r) => srv.listen(0, "127.0.0.1", r));
  const port = (srv.address() as { port: number }).port;

  try {
    const bridged = bridgeHttpMcpServer(
      { command: "node", args: ["shim.ts"] },
      { name: "ext", url: `http://127.0.0.1:${port}/mcp`, headers: { Authorization: "Bearer secret-http-42" } },
      0,
    );
    assert.equal(JSON.stringify(bridged.server).includes("secret-http-42"), false);

    const input = new PassThrough();
    const output = new PassThrough();
    const outChunks: string[] = [];
    output.on("data", (c) => outChunks.push(String(c)));

    const runP = runMcpBridge({
      args: ["--env-prefix", "UT_MCP_BRIDGE_HTTP_0"],
      env: bridged.env,
      input,
      output,
    });
    input.write(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize" }) + "\n");
    await until(() => outChunks.join("").includes('"id":1'), 3000, "http init reply");
    input.write(JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/list" }) + "\n");
    await until(() => outChunks.join("").includes('"id":2'), 3000, "http tools/list reply");
    input.end();
    assert.equal(await runP, 0);
    assert.equal(seenHeaders[0]!.auth, "Bearer secret-http-42");
    assert.equal(seenHeaders[1]!.sess, "sess-http-42");
  } finally {
    await new Promise<void>((r) => srv.close(() => r()));
  }
});

test("AgyAcpRunner: cancelGraceMs force-kills wedged process, steer tracks undelivered, tools/list_changed updates in-place, LRU maxResident evicts oldest idle, usage_update + compact()", async () => {
  const h = tempHome("agy-hardening-suite");
  useConfigDir(h.config);
  writeFileSync(join(h.config, "models.yaml"), "harness:\n  kind: agy-acp\n  model: gemini-4-neon\n  thought_level: high\n");
  loadAll();
  const db = openDb(h.db);

  const fakeAgy = join(h.root, "fake-agy-hardening.mjs");
  writeFileSync(
    fakeAgy,
    `
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
const rl = createInterface({ input: process.stdin });
const send = (m) => process.stdout.write(JSON.stringify(m) + "\\n");
let mcpProc = null;
let mcpPending = new Map();
let mcpSeq = 0;
let listChangedCount = 0;
let activeMainId = null;
let mainSteerMode = null;

function startMcp(srv) {
  const env = { ...process.env };
  for (const e of srv.env || []) env[e.name] = e.value;
  mcpProc = spawn(srv.command, srv.args, { stdio: ["pipe", "pipe", "pipe"], env });
  const mrl = createInterface({ input: mcpProc.stdout });
  mrl.on("line", (l) => {
    const j = JSON.parse(l);
    if (j.method === "notifications/tools/list_changed") {
      listChangedCount += 1;
      return;
    }
    if (j.id !== undefined) {
      const p = mcpPending.get(j.id);
      if (p) { mcpPending.delete(j.id); p.resolve(j.result); }
    }
  });
}
function callMcp(method, params) {
  const id = ++mcpSeq;
  return new Promise((resolve) => {
    mcpPending.set(id, { resolve });
    mcpProc.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\\n");
  });
}

rl.on("line", async (line) => {
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    send({ jsonrpc: "2.0", id: msg.id, result: { protocolVersion: 1, agentCapabilities: { sessionCapabilities: { compact: {} } } } });
  } else if (msg.method === "session/new") {
    const untread = (msg.params?.mcpServers || []).find((s) => s.name === "untread");
    if (untread) {
      startMcp(untread);
      await callMcp("initialize", {});
      await callMcp("tools/list", {});
    }
    send({ jsonrpc: "2.0", id: msg.id, result: { sessionId: "hard-" + process.pid } });
  } else if (msg.method === "session/set_config_option") {
    send({ jsonrpc: "2.0", id: msg.id, result: {} });
  } else if (msg.method === "session/compact") {
    send({ jsonrpc: "2.0", id: msg.id, result: { summary: "compacted:" + (msg.params?.instructions || "default") } });
  } else if (msg.method === "session/cancel") {
    // Intentionally ignore session/cancel in "wedge" mode to test cancelGraceMs force-kill!
    return;
  } else if (msg.method === "session/prompt") {
    const txt = msg.params?.prompt?.[0]?.text || "";
    if (txt === "wedge") {
      // Never respond!
      return;
    }
    if (txt === "steer-main") {
      activeMainId = msg.id;
      mainSteerMode = "active";
      setTimeout(() => {
        mainSteerMode = null;
        send({ jsonrpc: "2.0", method: "session/update", params: { update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "main-done" } } } });
        send({ jsonrpc: "2.0", id: activeMainId, result: { stopReason: "end_turn" } });
      }, 150);
      return;
    }
    if (mainSteerMode === "active") {
      if (txt === "steer-ok") {
        send({ jsonrpc: "2.0", id: msg.id, result: { stopReason: "end_turn" } });
      } else if (txt === "steer-fail") {
        send({ jsonrpc: "2.0", id: msg.id, error: { code: -32000, message: "busy" } });
      } else if (txt === "steer-cancel") {
        send({ jsonrpc: "2.0", id: msg.id, result: { stopReason: "cancelled" } });
      }
      return;
    }
    if (txt === "check-tools-and-usage") {
      // Wait briefly for SSE notification delivery if toolset just updated
      await new Promise((r) => setTimeout(r, 40));
      const listed = await callMcp("tools/list", {});
      send({ jsonrpc: "2.0", method: "session/update", params: { update: { sessionUpdate: "usage_update", used: 42_000, size: 200_000 } } });
      send({ jsonrpc: "2.0", method: "session/update", params: { update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: JSON.stringify({ listChangedCount, tools: (listed?.tools || []).map((t) => t.name) }) } } } });
      send({ jsonrpc: "2.0", id: msg.id, result: { stopReason: "end_turn" } });
      return;
    }
    send({ jsonrpc: "2.0", method: "session/update", params: { update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "ok:" + txt } } } });
    send({ jsonrpc: "2.0", id: msg.id, result: { stopReason: "end_turn" } });
  }
});
`,
    "utf8",
  );

  let spawns = 0;
  const runner = new AgyAcpRunner(h.pi, {
    cancelGraceMs: 120,
    maxResident: 2,
    spawnFn: ((_cmd: string, _args: readonly string[], opts: any) => {
      spawns += 1;
      return spawn(process.execPath, [fakeAgy], opts);
    }) as typeof spawn,
  });

  const toolA: ToolDef = {
    name: "tool_a", description: "a", schema: z.object({}), level: "L0",
    cols: { typed: true, system: true, others: false }, readOnly: true, exec: async () => "a",
  };
  const toolB: ToolDef = {
    name: "tool_b", description: "b", schema: z.object({}), level: "L0",
    cols: { typed: true, system: true, others: false }, readOnly: true, exec: async () => "b",
  };
  const makeCtx = (lane: string, runId: string): ToolCtx => ({
    db, h, run_id: runId, lane, src: "owner@client", col: "typed",
    turn: { channel: "client", surface: "client", lane, src: "owner@client" },
    replies: 0,
  });

  try {
    // 1) In-place notifications/tools/list_changed + usage_update + compact()
    const r1 = await runner.run({
      lane: "lane:alpha", role: "main", tier: "chat", system: "SOUL", input: "check-tools-and-usage",
      tools: [toolA], ctx: makeCtx("lane:alpha", "r1"), token: "t", signal: new AbortController().signal, onItem: () => {},
    });
    assert.equal(r1.stop, "done");
    assert.equal(spawns, 1);
    const u1 = runner.getContextUsage("lane:alpha");
    assert.ok(u1);
    assert.equal(u1.used, 42_000);
    assert.equal(u1.window, 200_000);
    assert.equal(u1.percent, 21);
    assert.equal(u1.source, "agy-acp");

    // Add toolB on same lane + same session_ref -> MUST keep warm process (spawns stays 1!) and push tools/list_changed
    const r2 = await runner.run({
      lane: "lane:alpha", role: "main", tier: "chat", session_ref: r1.session_ref, system: "SOUL", input: "check-tools-and-usage",
      tools: [toolA, toolB], ctx: makeCtx("lane:alpha", "r2"), token: "t", signal: new AbortController().signal, onItem: () => {},
    });
    assert.equal(r2.stop, "done");
    assert.equal(spawns, 1, "toolset change alone must NOT restart warm ACP lane");
    const d2 = JSON.parse(r2.output);
    assert.ok(d2.listChangedCount >= 1, "mcp-shim must emit notifications/tools/list_changed");
    assert.deepEqual(d2.tools.sort(), ["tool_a", "tool_b"]);

    // Manual compact on idle warm lane
    const cmp = await runner.compact("lane:alpha", "keep decisions");
    assert.equal(cmp.ok, true);
    assert.equal(cmp.compacted, true);
    assert.equal(cmp.summary, "compacted:keep decisions");

    // 2) steer() delivery tracking: ok steer delivered; rejected + cancelled steers returned in undelivered
    const steerRunP = runner.run({
      lane: "lane:alpha", role: "main", tier: "chat", session_ref: r1.session_ref, system: "SOUL", input: "steer-main",
      tools: [toolA, toolB], ctx: makeCtx("lane:alpha", "r-steer"), token: "t", signal: new AbortController().signal, onItem: () => {},
    });
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(await runner.steer("lane:alpha", "steer-ok", 101), true);
    assert.equal(await runner.steer("lane:alpha", "steer-fail", 102), true);
    assert.equal(await runner.steer("lane:alpha", "steer-cancel", 103), true);
    const steerRes = await steerRunP;
    assert.equal(steerRes.stop, "done");
    assert.deepEqual(steerRes.undelivered, [102, 103], "rejected & cancelled steers must be returned in undelivered");

    // 3) Warm-lane maxResident=2 LRU eviction: alpha + beta -> resident=2; gamma evicts oldest idle (alpha)
    await runner.run({
      lane: "lane:beta", role: "main", tier: "chat", system: "SOUL", input: "hi-b",
      tools: [toolA], ctx: makeCtx("lane:beta", "rb"), token: "t", signal: new AbortController().signal, onItem: () => {},
    });
    assert.equal(runner.residentLaneCount, 2);
    await new Promise((r) => setTimeout(r, 15));
    await runner.run({
      lane: "lane:gamma", role: "main", tier: "chat", system: "SOUL", input: "hi-g",
      tools: [toolA], ctx: makeCtx("lane:gamma", "rg"), token: "t", signal: new AbortController().signal, onItem: () => {},
    });
    assert.equal(runner.residentLaneCount, 2);
    assert.deepEqual(runner.residentLanes().sort(), ["lane:beta", "lane:gamma"]);

    // 4) cancelGraceMs force-kills wedged ACP process ignoring session/cancel
    const ac = new AbortController();
    const t0 = Date.now();
    const wedgeP = runner.run({
      lane: "lane:wedge", role: "main", tier: "chat", system: "SOUL", input: "wedge",
      tools: [toolA], ctx: makeCtx("lane:wedge", "rw"), token: "t", signal: ac.signal, onItem: () => {},
    });
    await new Promise((r) => setTimeout(r, 40));
    ac.abort();
    const wedgeRes = await wedgeP;
    const elapsed = Date.now() - t0;
    assert.equal(wedgeRes.stop, "aborted");
    assert.ok(elapsed < 2000, `wedged process should be force-killed promptly after cancelGraceMs, took ${elapsed}ms`);
  } finally {
    runner.close();
    db.close();
    useConfigDir(undefined);
  }
});

test("Dispatcher keeps systemPrompt byte-identical across volatile task/source mutations, isolates others, and handles /compact + contextUsage", async () => {
  const h = await w1dHome("dispatch-cache-compact", { port: 1 });
  const db = openDb(h.db);
  setAdminSink(() => {});

  const calls: RunOpts[] = [];
  let compactCalls: Array<{ lane: string; instructions?: string }> = [];
  const runner: Runner & {
    getContextUsage: (lane: string) => { used: number; window: number; percent: number; updatedAt: number; source: "pi" } | null;
    compact: (lane: string, instructions?: string) => Promise<{ ok: boolean; compacted: boolean; message: string }>;
  } = {
    async run(o) {
      calls.push(o);
      return {
        output: "收到。", fullText: "收到。", session_ref: "sess-1", stop: "done",
        usage: { input: 100, output: 20, cacheRead: 0, cacheWrite: 0 }, tools: [], undelivered: [],
      };
    },
    async steer() { return false; },
    getContextUsage: (lane) => lane === "console:main" ? { used: 12_345, window: 200_000, percent: 6.2, updatedAt: Date.now(), source: "pi" } : null,
    compact: async (lane, instructions) => {
      compactCalls.push({ lane, instructions });
      return { ok: true, compacted: true, message: `已压缩 ${lane}${instructions ? ` (${instructions})` : ""}` };
    },
  };

  const d = new Dispatcher({ db, h, runner });
  d.start(20);
  try {
    // Turn 1 on console:main
    ingest(db, {
      lane: "console:main", kind: "user", source: "client", source_msg_id: "m1",
      payload: { text: "第一轮" }, turn: { channel: "client", surface: "client" }, device_id: "cli",
    });
    await d.idle();

    // Mutate volatile live state: insert a running task between Turn 1 and Turn 2!
    db.run(
      "INSERT INTO tasks(id, goal, status, node, agent, started, ts) VALUES ('t99', '重构缓存层', 'running', 'n1', 'claude', ?, ?)",
      Date.now(), Date.now(),
    );

    // Turn 2 on console:main
    ingest(db, {
      lane: "console:main", kind: "user", source: "client", source_msg_id: "m2",
      payload: { text: "第二轮" }, turn: { channel: "client", surface: "client" }, device_id: "cli",
    });
    await d.idle();

    assert.equal(calls.length, 2);
    // System prefix MUST be byte-for-byte identical (no volatile tasks/sources busting provider prompt cache!)
    assert.equal(calls[0]!.system, calls[1]!.system, "system prompt must remain stable across task mutations");
    assert.doesNotMatch(calls[0]!.system, /当前节点与后台任务态势|当前已接通的来源与知识库/);
    // Volatile live context rides on dedicated RunOpts.liveContext so systemPrompt stays static and input stays pure
    assert.equal(calls[1]!.input.split("\n").length, 1);
    assert.match(calls[1]!.input, /第二轮$/);
    assert.ok(!calls[1]!.input.includes("<live_context>"));
    assert.match(calls[1]!.liveContext ?? "", /^<live_context>.*重构缓存层.*<\/live_context>$/);

    // Turn on `others` column must NEVER receive live_context
    ingest(db, {
      lane: "feishu:chat:oc_other01", kind: "user", source: "feishu", source_msg_id: "o1",
      payload: { text: "外部消息", sender_name: "路人" }, turn: { channel: "feishu", surface: "feishu:chat" },
    });
    await d.idle();
    const otherCall = calls.find((c) => c.lane === "feishu:chat:oc_other01")!;
    assert.equal(otherCall.liveContext, undefined, "others column must not receive liveContext");
    assert.ok(!otherCall.input.includes("<live_context>"), "others column must not receive live_context");
    assert.ok(!otherCall.input.includes("重构缓存层"));

    // contextUsage & /compact slash command
    assert.equal(d.contextUsage("console:main")?.used, 12_345);
    ingest(db, {
      lane: "console:main", kind: "user", source: "client", source_msg_id: "cmp1",
      payload: { text: "/compact preserve api decisions" }, turn: { channel: "client", surface: "client" }, device_id: "cli",
    });
    await d.idle();
    assert.deepEqual(compactCalls, [{ lane: "console:main", instructions: "preserve api decisions" }]);
    const replies = db.all<{ payload: string }>("SELECT payload FROM outbox WHERE kind = 'text' ORDER BY id").map((r) => r.payload);
    assert.ok(replies.some((t) => t.includes("已压缩 console:main (preserve api decisions)")));
  } finally {
    await d.stop(1000);
    db.close();
  }
});

test("proxy.ts per-(endpoint, model) cooldown routes directly to fallback during cooldown without hitting primary", async () => {
  assert.equal(parseRetryAfterMs("30", 1_000_000), 30_000);
  const futureDate = new Date(1_000_000 + 45_000).toUTCString();
  assert.equal(parseRetryAfterMs(futureDate, 1_000_000), 45_000);

  let primaryHits = 0;
  let fallbackHits = 0;
  let primaryStatus = 429;
  const upstream = http.createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on("data", (c: Buffer) => chunks.push(c)).on("end", () => {
      const b = JSON.parse(Buffer.concat(chunks).toString("utf8"));
      if (b.model === "primary-m") {
        primaryHits += 1;
        if (primaryStatus === 429) {
          res.writeHead(429, { "content-type": "application/json", "retry-after": "30" });
          res.end(JSON.stringify({ type: "error", error: { type: "rate_limit_error", message: "Too many requests" } }));
          return;
        }
        res.writeHead(200, { "content-type": "application/json" });
        res.end(JSON.stringify({ id: "m_p", type: "message", role: "assistant", model: b.model, content: [{ type: "text", text: "from-primary" }], stop_reason: "end_turn", usage: { input_tokens: 5, output_tokens: 3 } }));
        return;
      }
      fallbackHits += 1;
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ id: "m_fb", type: "message", role: "assistant", model: b.model, content: [{ type: "text", text: "from-fallback" }], stop_reason: "end_turn", usage: { input_tokens: 5, output_tokens: 3 } }));
    });
  });
  await new Promise<void>((r) => upstream.listen(0, "127.0.0.1", r));
  const upPort = (upstream.address() as { port: number }).port;

  const h = await w1dHome("proxy-cooldown", {
    models: [
      "endpoints:",
      `  fake: { base_url: "http://127.0.0.1:${upPort}", auth: x-api-key, key_ref: FAKE_LLM_KEY }`,
      "tiers:",
      "  chat:  { endpoint: fake, model: primary-m, price: { in: 1, out: 2 }, fallback: { endpoint: fake, model: fallback-m } }",
      "  work:  { endpoint: fake, model: primary-m, price: { in: 1, out: 2 } }",
      "  light: { endpoint: fake, model: fallback-m, price: { in: 1, out: 2 } }",
      "",
    ].join("\n"),
  });
  const db = openDb(h.db);
  const cooldowns = new Map<string, ModelCooldown>();
  let now = 1_700_000_000_000;
  const proxy = await startProxy(db, h.blobs, 0, { cooldowns, now: () => now });
  const base = `http://127.0.0.1:${(proxy.address() as { port: number }).port}/llm`;

  try {
    db.run("INSERT INTO runs(id, lane, session_key, role, tier, status, started) VALUES ('r_cd', 'client:main', 'client:main', 'main', 'chat', 'running', ?)", now);
    const tok = issueToken(db, { run_id: "r_cd", tier: "chat", requester: "main" });
    const ask = () => fetch(`${base}/v1/messages`, {
      method: "POST",
      headers: { "content-type": "application/json", "x-api-key": tok, "anthropic-version": "2023-06-01" },
      body: JSON.stringify({ model: "sbot-chat", max_tokens: 32, stream: false, messages: [{ role: "user", content: "hi" }] }),
    });

    // Req 1: hits primary (429 Retry-After: 30) -> falls over to fallback & records 30s cooldown
    const r1 = await (await ask()).json() as any;
    assert.equal(r1.content[0].text, "from-fallback");
    assert.equal(primaryHits, 1);
    assert.equal(fallbackHits, 1);
    assert.equal(cooldowns.size, 1);

    // Req 2 & 3 during cooldown (+10s): go DIRECTLY to fallback, ZERO primary hits!
    now += 10_000;
    const r2 = await (await ask()).json() as any;
    const r3 = await (await ask()).json() as any;
    assert.equal(r2.content[0].text, "from-fallback");
    assert.equal(r3.content[0].text, "from-fallback");
    assert.equal(primaryHits, 1, "primary must not be hit while in cooldown");
    assert.equal(fallbackHits, 3);

    // Req 4 after cooldown expires (+35s) and primary recovers -> hits primary & clears cooldown!
    now += 25_000;
    primaryStatus = 200;
    const r4 = await (await ask()).json() as any;
    assert.equal(r4.content[0].text, "from-primary");
    assert.equal(primaryHits, 2);
    assert.equal(cooldowns.size, 0);
  } finally {
    await new Promise<void>((r) => proxy.close(() => r()));
    proxy.closeAllConnections();
    await new Promise<void>((r) => upstream.close(() => r()));
    db.close();
  }
});

test("Scheduler supports hourly, interval_hours, 5-field cron, private job.<name>.handoff, and no_news suppression", async () => {
  // 1) Pure hourly / interval_hours / cron calculations
  const base = wallTime(2026, 12, 7, 9, 10); // Monday 2026-12-07 09:10
  assert.equal(nextDue({ every: "hour", do: "event" }, base), wallTime(2026, 12, 7, 10, 0));
  assert.equal(nextDue({ every: "hour", at: ":15", do: "event" }, base), wallTime(2026, 12, 7, 9, 15));
  assert.equal(nextDue({ every: "hour", interval_hours: 3, at: "00:30", do: "event" }, base), wallTime(2026, 12, 7, 9, 30));
  assert.equal(nextDue({ every: "hour", interval_hours: 3, at: "00:30", do: "event" }, wallTime(2026, 12, 7, 9, 30)), wallTime(2026, 12, 7, 12, 30));

  // 5-field cron: every 15m Mon-Fri 09:00-17:59
  assert.equal(nextCronDue("*/15 9-17 * * 1-5", base), wallTime(2026, 12, 7, 9, 15));
  assert.equal(nextDue({ cron: "30 8 1 * *", do: "event" }, base), wallTime(2027, 1, 1, 8, 30));
  assert.equal(nextCronDue("bad cron", base), undefined);

  // 2) Private handoff + pre-run no_news suppression
  const { h, db } = await ambientHome("sched-handoff-nonews", {
    "jobs.yaml": [
      'watch_quiet: { every: day, at: "10:00", do: watch_quiet, no_news: true }',
      'watch_handoff: { every: day, at: "10:00", do: watch_handoff, no_news: true }',
      "",
    ].join("\n"),
  });
  setJobHandoff("watch_handoff", "上次检查到 PR #42，待复核构建状态。");
  assert.equal(getJobHandoff("watch_handoff"), "上次检查到 PR #42，待复核构建状态。");
  assert.equal(isNoNews("NO_NEWS"), true);
  assert.equal(isNoNews("无新动态。"), true);
  assert.equal(isNoNews("有 2 条新动态"), false);

  const notRuns: string[] = [];
  const s = new Scheduler({
    now: () => wallTime(2026, 12, 7, 10, 0),
    texts: {
      watch_quiet: () => "NO_NEWS",
      watch_handoff: () => "发现 1 条更新。",
    },
    hooks: { notRun: (name) => { notRuns.push(name); } },
  });
  s.syncJobs();
  ambientRun("UPDATE timers SET due_at = ? WHERE kind = 'schedule'", wallTime(2026, 12, 7, 10, 0));
  s.tick();

  // watch_quiet suppressed cleanly with outcome = no_news, ZERO inbox row, ZERO notRun alert!
  assert.equal(JSON.parse(kvGet("job.watch_quiet.last")!).outcome, "no_news");
  assert.equal(db.all("SELECT * FROM inbox WHERE source_msg_id LIKE 'watch_quiet:%'").length, 0);
  assert.deepEqual(notRuns, []);

  // watch_handoff fired with handoff injected into prompt + payload
  const hRow = db.one<{ payload_json: string }>("SELECT payload_json FROM inbox WHERE source_msg_id LIKE 'watch_handoff:%'")!;
  const hPayload = JSON.parse(hRow.payload_json);
  assert.match(hPayload.text, /发现 1 条更新/);
  assert.match(hPayload.text, /上次检查到 PR #42/);
  assert.equal(hPayload.no_news, true);
  clearJobHandoff("watch_handoff");
  assert.equal(getJobHandoff("watch_handoff"), undefined);

  // 3) Post-run no_news reply suppression in Dispatcher when model answers "NO_NEWS"
  const silentRunner: Runner = {
    async run() {
      return {
        output: "NO_NEWS", fullText: "NO_NEWS", session_ref: "s-q", stop: "done",
        usage: { input: 10, output: 2, cacheRead: 0, cacheWrite: 0 }, tools: [], undelivered: [],
      };
    },
    async steer() { return false; },
  };
  const disp = new Dispatcher({ db, h, runner: silentRunner });
  disp.start(20);
  try {
    await disp.idle();
    assert.equal(db.all("SELECT * FROM outbox WHERE kind = 'text'").length, 0, "NO_NEWS reply on no_news job must be suppressed from outbox");
  } finally {
    await disp.stop(1000);
  }
});

test("Sentinel classifies task staleness into 4 distinct states (waiting_node, interrupted, waiting_card, stuck_running)", async () => {
  await ambientHome("sentinel-4-states");
  const now = Date.now();
  const H = 3600_000;
  const M = 60_000;

  // Online node vs offline node
  ambientRun("INSERT INTO nodes(device_id, status, status_at) VALUES ('n_online', 'online', ?), ('n_offline', 'offline', ?)", now, now);
  // 1) waiting_node (explicit status) + running on offline node
  ambientRun("INSERT INTO tasks(id, goal, status, node, started, ts) VALUES ('t_wn', 'g1', 'waiting_node', 'n_offline', ?, ?)", now - 40 * M, now - 40 * M);
  ambientRun("INSERT INTO tasks(id, goal, status, node, last_output_at, started, ts) VALUES ('t_offrun', 'g2', 'running', 'n_offline', ?, ?, ?)", now - 40 * M, now - 40 * M, now - 40 * M);
  // 2) interrupted
  ambientRun("INSERT INTO tasks(id, goal, status, node, last_output_at, started, ts) VALUES ('t_int', 'g3', 'interrupted', 'n_online', ?, ?, ?)", now - 35 * M, now - 50 * M, now - 50 * M);
  // 3) waiting with aged pending glance card (> 2h)
  ambientRun("INSERT INTO tasks(id, goal, status, node, last_output_at, started, ts) VALUES ('t_wait', 'g4', 'waiting', 'n_online', ?, ?, ?)", now - 3 * H, now - 3 * H, now - 3 * H);
  ambientRun("INSERT INTO approvals(kind, title, task_id, status, ts) VALUES ('glance', '确认执行', 't_wait', 'pending', ?)", now - 3 * H);
  // 4) truly stuck online running
  ambientRun("INSERT INTO tasks(id, goal, status, node, last_output_at, started, ts) VALUES ('t_stuck', 'g5', 'running', 'n_online', ?, ?, ?)", now - 30 * M, now - 45 * M, now - 45 * M);
  // Healthy recent running task (must NOT fire)
  ambientRun("INSERT INTO tasks(id, goal, status, node, last_output_at, started, ts) VALUES ('t_ok', 'g6', 'running', 'n_online', ?, ?, ?)", now - 5 * M, now - 10 * M, now - 10 * M);

  const findings = await checks({ now: () => now });
  const byKey = new Map(findings.map((f) => [f.key, f]));

  assert.equal(byKey.get("task.waiting_node.t_wn")?.kind, "waiting_node");
  assert.match(byKey.get("task.waiting_node.t_wn")!.text, /节点当前离线/);
  assert.equal(byKey.get("task.waiting_node.t_offrun")?.kind, "waiting_node");

  assert.equal(byKey.get("task.interrupted.t_int")?.kind, "interrupted");
  assert.match(byKey.get("task.interrupted.t_int")!.text, /已中断/);

  assert.equal(byKey.get("task.waiting.t_wait")?.kind, "waiting_card");
  assert.match(byKey.get("task.waiting.t_wait")!.text, /等用户处理卡片/);

  assert.equal(byKey.get("task.t_stuck")?.kind, "stuck_running");
  assert.match(byKey.get("task.t_stuck")!.text, /在线.*没有回传/);

  assert.equal(byKey.has("task.t_ok"), false);
});
