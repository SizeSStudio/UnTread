// W5d: offline sessions (the lens run, DESIGN §参3; adapters/offline.ts). Claude Code gets no built-in tools, nothing
// from the machine's settings, only the hub's tools; anything else it asks for is denied without a card. An agent that
// can't promise that is refused (422), and so is an offline open without the hub's tool list. Fictional data only.
import { afterEach, test } from "node:test";
import assert from "node:assert/strict";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { acpAdapter, isOwnAcpTool } from "../src/adapters/acp.ts";
import { claudeAdapter, type QueryFn } from "../src/adapters/claude.ts";
import { AGY_OFFLINE_ARGS, CLAUDE_OFFLINE, OFFLINE } from "../src/adapters/offline.ts";
import { codexAdapter } from "../src/adapters/codex.ts";
import { piAdapter } from "../src/adapters/pi.ts";
import { FakeHub, until } from "./fakes/fake-hub.ts";
import { runNode, type Stop } from "../src/main.ts";
import { detectAll, onPath, sdkBundled, sdkHasBundledBinary, type Found } from "../src/adapters/index.ts";

process.env.SBOT_LOG = "off";
const FAKE = join(import.meta.dirname, "fakes", "fake-agent.ts");
chmodSync(FAKE, 0o755);
const cleanups: (() => Promise<void>)[] = [];
afterEach(async () => { for (const e of cleanups.splice(0)) await e(); });

function fakeClaude() {
  const seen: { options?: any } = {};
  const query: QueryFn = ({ prompt, options }) => {
    seen.options = options;
    const gen = (async function* () {
      for await (const _u of prompt) {
        yield { type: "system", subtype: "init", pid: 4243 };
        yield { type: "result", is_error: false, usage: { input_tokens: 1, output_tokens: 1 }, duration_ms: 1 };
      }
    })();
    return Object.assign(gen, { interrupt: async () => {} });
  };
  return { seen, a: claudeAdapter({ query }) };
}
const mcp = { command: "node", args: ["cli.ts", "mcp"], env: { UT_NODE_CTL: "/x" }, tools: ["lens_read", "submit_reading"] };

test("claude offline: no built-in tools, no machine settings, only the hub's MCP, everything else denied", async () => {
  const { seen, a } = fakeClaude();
  const ref = await a.createSession({ cwd: "/tmp", mcp, env: { PATH: "/usr/bin" }, prompt: "镜头解读（虚构）", offline: true });
  const o = seen.options;
  assert.deepEqual(o.tools, [], "every built-in tool off");
  assert.deepEqual(o.settingSources, [], "no user / project / local settings, CLAUDE.md, hooks or plugins");
  assert.equal(o.strictMcpConfig, true, "only the MCP servers we pass");
  assert.deepEqual(Object.keys(o.mcpServers), ["untread"]);
  assert.equal(o.permissionMode, "default");
  assert.deepEqual(o.allowedTools, ["mcp__untread__lens_read", "mcp__untread__submit_reading"]);
  for (const t of ["Bash", "Read", "Write", "WebFetch", "WebSearch"]) assert.ok(o.disallowedTools.includes(t), t);
  const v = await o.canUseTool("Bash", { command: "curl example.invalid" });
  assert.equal(v.behavior, "deny", "asked for anything else: denied, no card");
  assert.equal(a.getPendingPermissions(ref).length, 0);
  await a.release(ref);
});

test("claude: a normal session is untouched by the offline policy", async () => {
  const { seen, a } = fakeClaude();
  const ref = await a.createSession({ cwd: "/tmp", mcp, env: { PATH: "/usr/bin" }, prompt: "你好" });
  assert.deepEqual(seen.options.settingSources, ["user", "project", "local"]);
  assert.equal("tools" in seen.options, false);
  assert.equal("strictMcpConfig" in seen.options, false);
  assert.deepEqual(Object.keys(CLAUDE_OFFLINE).sort(), ["disallowedTools", "permissionMode", "settingSources", "strictMcpConfig", "tools"]);
  await a.release(ref);
});

test("node: offline is refused for an agent that can't promise it, and without the hub's tools", async () => {
  const root = mkdtempSync(join(tmpdir(), "sbn-off-"));
  const hub = new FakeHub();
  const sock = join(root, "hub.sock");
  await hub.listen(sock);
  const state = join(root, "state");
  const agents: Found[] = [
    { kind: "codex", caps: codexAdapter({ bin: FAKE }).caps(), make: () => codexAdapter({ bin: FAKE, args: ["codex"] }) },
    { kind: "pi", caps: piAdapter({ bin: FAKE, sessionDir: "" }).caps(), make: () => piAdapter({ bin: FAKE, args: ["pi"], sessionDir: join(state, "pi") }) },
  ];
  const stop: Stop = { now: false };
  const done = runNode({ target: { kind: "local", path: sock }, stop, agents, env: { ...process.env, SBOT_NODE_STATE: state, SBOT_NODE_CONFIG: join(root, "conf"), SBOT_LOG: "off", SBOT_NODE_CWD: root } });
  cleanups.push(async () => { stop.now = true; await hub.close(); await done; });
  await until(() => hub.hellos.length > 0, 10_000, "hello");
  const tools = [{ name: "lens_read", description: "读材料", schema: { type: "object" } }];
  for (const agent of ["pi", "codex"]) {
    assert.ok(!OFFLINE.has(agent));
    const r = await hub.request("POST", "/node/v1/sessions", { task_id: agent === "pi" ? "t1" : "t2", attempt: 1, agent, cwd: root, prompt: "镜头（虚构）", tools, offline: true });
    assert.equal(r.status, 422, `${agent}: ${JSON.stringify(r.body)}`);
  }
  // no claude here: still refused; and claude without the hub's tools would be refused before anything runs
  const r = await hub.request("POST", "/node/v1/sessions", { task_id: "t3", attempt: 1, agent: "claude", cwd: root, prompt: "镜头（虚构）", offline: true });
  assert.equal(r.status, 422);
});

test("#116 isOwnAcpTool: matches untread/sbot/ut/MCP hub tool titles and blocks native mutating spoofing in offline mode", () => {
  const lensTools = new Set(["lens_read", "submit_reading"]);
  assert.equal(isOwnAcpTool({ kind: "other" }, "untread:lens_read", lensTools, true), true);
  assert.equal(isOwnAcpTool({ kind: "other" }, "mcp__untread__submit_reading", lensTools, true), true);
  assert.equal(isOwnAcpTool({ kind: "other" }, "mcp_untread_lens_read", lensTools, true), true);
  assert.equal(isOwnAcpTool({ kind: "other" }, "sbot:lens_read", lensTools, true), true);
  assert.equal(isOwnAcpTool({ kind: "other" }, "mcp__sbot__submit_reading", lensTools, true), true);
  assert.equal(isOwnAcpTool({ kind: "other" }, "mcp_sbot_lens_read", lensTools, true), true);
  assert.equal(isOwnAcpTool({ kind: "other" }, "Run MCP tool lens_read", lensTools, true), true);
  assert.equal(isOwnAcpTool({ kind: "other" }, "Run MCP tool mcp_untread_submit_reading", lensTools, true), true);
  assert.equal(isOwnAcpTool({ kind: "other" }, "lens_read", lensTools, true), true);
  assert.equal(isOwnAcpTool({ kind: "other", _meta: { toolName: "submit_reading" } }, "tool", lensTools, true), true);
  // Offline blocks any non-session tool or native action even with matching prefix/name
  assert.equal(isOwnAcpTool({ kind: "other" }, "untread:send", lensTools, true), false);
  assert.equal(isOwnAcpTool({ kind: "other" }, "sbot:send", lensTools, true), false);
  assert.equal(isOwnAcpTool({ kind: "execute" }, "lens_read", lensTools, true), false);
  assert.equal(isOwnAcpTool({ kind: "execute" }, "Run MCP tool lens_read", lensTools, true), false);
  assert.equal(isOwnAcpTool({ kind: "fetch" }, "https://example.invalid", lensTools, true), false);
  // Normal session still allows prefixed own tools
  assert.equal(isOwnAcpTool({ kind: "other" }, "untread:submit_report", new Set(["submit_report"]), false), true);
  assert.equal(isOwnAcpTool({ kind: "other" }, "sbot:submit_report", new Set(["submit_report"]), false), true);
  assert.equal(isOwnAcpTool({ kind: "execute" }, "rm -rf build", new Set(["submit_report"]), false), false);
});

test("#116 agy adapter: normal task asks permission; offline lens passes --include-default-customizations=false, allows lens_read/submit_reading, hard-denies others without cards", async () => {
  assert.ok(OFFLINE.has("agy"));
  const root = mkdtempSync(join(tmpdir(), "sbn-agy-"));
  const hub = new FakeHub();
  const sock = join(root, "hub.sock");
  await hub.listen(sock);
  const state = join(root, "state");
  const fakeLog = join(root, "fake.log");
  const prevFakeLog = process.env.FAKE_LOG;
  process.env.FAKE_LOG = fakeLog;
  const agyOpts = { name: "agy", kind: "agy", cmd: [FAKE, "acp"], offlineArgs: AGY_OFFLINE_ARGS, model: "gemini-4-neon" };
  const agents: Found[] = [
    { kind: "agy", version: "9.9.9", offline: true, caps: acpAdapter(agyOpts).caps(), make: () => acpAdapter(agyOpts) },
  ];
  const stop: Stop = { now: false };
  const done = runNode({
    target: { kind: "local", path: sock },
    stop,
    agents,
    agentProbes: [{ kind: "agy", available: true, version: "9.9.9", bin: FAKE, offline: true }],
    env: { ...process.env, SBOT_NODE_STATE: state, SBOT_NODE_CONFIG: join(root, "conf"), SBOT_LOG: "off", SBOT_NODE_CWD: root, FAKE_LOG: fakeLog },
  });
  cleanups.push(async () => {
    stop.now = true;
    await hub.close();
    await done;
    if (prevFakeLog === undefined) delete process.env.FAKE_LOG;
    else process.env.FAKE_LOG = prevFakeLog;
  });
  await until(() => hub.hellos.length > 0, 10_000, "hello");
  assert.equal(hub.hellos[0].agents[0].kind, "agy");
  assert.equal(hub.hellos[0].agents[0].offline, true);
  assert.equal(hub.hellos[0].agent_probes[0].kind, "agy");

  // 1) Offline lens session: appends --include-default-customizations=false, allows lens_read/submit_reading, hard-denies shell/fetch without any card
  const lensTools = [
    { name: "lens_read", description: "读材料", schema: { type: "object" } },
    { name: "submit_reading", description: "交回看法", schema: { type: "object" } },
  ];
  const offOpen = await hub.request("POST", "/node/v1/sessions", {
    task_id: "t10", attempt: 1, agent: "agy", cwd: root, prompt: "OFFLINE_MIX", tools: lensTools, offline: true,
  });
  assert.equal(offOpen.status, 200, JSON.stringify(offOpen.body));
  await until(() => hub.ended("t10"), 10_000, "t10 turn_end");
  assert.equal(hub.permissions.length, 0, "offline mode must NEVER open an approval card");
  const offText = hub.ev("t10").filter((e) => e.k === "text").map((e: any) => e.delta).join("");
  assert.match(offText, /o1=ao/, "Run MCP tool lens_read allowed");
  assert.match(offText, /o2=ao/, "mcp_untread_submit_reading allowed");
  assert.match(offText, /o3=ro/, "rm -rf / hard-rejected");
  assert.match(offText, /o4=ro/, "execute spoofed as lens_read hard-rejected");
  assert.match(offText, /o5=ro/, "web fetch hard-rejected");
  const logAfterOffline = existsSync(fakeLog) ? readFileSync(fakeLog, "utf8") : "";
  assert.match(logAfterOffline, /--include-default-customizations=false/);
  assert.match(logAfterOffline, /config model=gemini-4-neon/);

  // 2) Normal agy task: no offline flag, asks approval card for dangerous command
  const normOpen = await hub.request("POST", "/node/v1/sessions", {
    task_id: "t11", attempt: 1, agent: "agy", cwd: root, prompt: "ASK",
  });
  assert.equal(normOpen.status, 200, JSON.stringify(normOpen.body));
  await until(() => hub.permissions.length === 1, 10_000, "normal permission card");
  const perm = hub.permissions[0];
  await hub.request("POST", `/node/v1/permissions/${perm.request_id}`, { task_id: "t11", attempt: 1, option_id: "allow_once" });
  await until(() => hub.ended("t11"), 10_000, "t11 turn_end");
  const normText = hub.ev("t11").filter((e) => e.k === "text").map((e: any) => e.delta).join("");
  assert.match(normText, /allowed/);
});

test("#116 detectAll: scans extra local bin dirs, detects agy/codex/pi, and reports missing claude SDK reason without crashing", () => {
  const root = mkdtempSync(join(tmpdir(), "sbn-detect-"));
  const localBin = join(root, ".local", "bin");
  const brewBin = join(root, "homebrew", "bin");
  mkdirSync(localBin, { recursive: true });
  mkdirSync(brewBin, { recursive: true });
  const makeFakeCli = (dir: string, name: string) => {
    const p = join(dir, name);
    writeFileSync(p, "#!/bin/sh\necho '1.2.3'\n");
    chmodSync(p, 0o755);
    return p;
  };
  const agyBin = makeFakeCli(brewBin, "agy");
  const claudeBin = makeFakeCli(localBin, "claude");
  const codexBin = makeFakeCli(brewBin, "codex");

  // Minimal PATH (like macOS .app launch) — binaries live only in extraDirs
  const env = { PATH: "/usr/bin:/bin", HOME: root };
  assert.equal(onPath("agy", { env, extraDirs: [localBin, brewBin] }), agyBin);
  assert.equal(onPath("claude", { env, extraDirs: [localBin, brewBin] }), claudeBin);

  // Case 1: claude CLI found, SDK missing (packaged .app case)
  const resNoSdk = detectAll({}, join(root, "state"), {
    env,
    extraDirs: [localBin, brewBin],
    sdkBundled: () => undefined,
    probeVersion: (bin) => (bin === agyBin ? "2.0.1" : bin === claudeBin ? "2.1.3" : bin === codexBin ? "0.9.0" : undefined),
  });
  assert.deepEqual(resNoSdk.agents.map((a) => a.kind), ["agy", "codex"]);
  assert.equal(resNoSdk.agents.find((a) => a.kind === "agy")?.offline, true);
  const byKind = Object.fromEntries(resNoSdk.probes.map((p) => [p.kind, p]));
  assert.equal(byKind.agy?.available, true);
  assert.equal(byKind.agy?.bin, agyBin);
  assert.equal(byKind.agy?.offline, true);
  assert.equal(byKind.claude?.available, false);
  assert.equal(byKind.claude?.bin, claudeBin);
  assert.equal(byKind.claude?.offline, true);
  assert.match(byKind.claude?.reason ?? "", /@anthropic-ai\/claude-agent-sdk/);
  assert.equal(byKind.codex?.available, true);
  assert.equal(byKind.codex?.offline, false);
  assert.equal(byKind.pi?.available, false);
  assert.match(byKind.pi?.reason ?? "", /未在 PATH/);

  // Case 2: claude SDK present + CLI found
  const resWithSdk = detectAll({}, join(root, "state"), {
    env,
    extraDirs: [localBin, brewBin],
    sdkBundled: () => "sdk 0.3.332",
    probeVersion: () => "2.1.3",
  });
  assert.deepEqual(resWithSdk.agents.map((a) => a.kind), ["agy", "claude", "codex"]);
  assert.equal(resWithSdk.probes.find((p) => p.kind === "claude")?.available, true);
  assert.equal(resWithSdk.probes.find((p) => p.kind === "claude")?.version, "2.1.3");
});

test("#193 sdkBundled resolves real @anthropic-ai/claude-agent-sdk version under Node 24/25 strict exports", () => {
  const realSdk = sdkBundled();
  assert.ok(realSdk, "real sdkBundled() must detect installed @anthropic-ai/claude-agent-sdk");
  assert.match(realSdk, /^sdk \d+\.\d+\.\d+/);
  assert.equal(typeof sdkHasBundledBinary(), "boolean");
});

test("#193 detectAll: pure-JS claude SDK without bundled binary requires local claude CLI", () => {
  const root = mkdtempSync(join(tmpdir(), "sbn-detect-193-"));
  const emptyBin = join(root, "empty-bin");
  const localBin = join(root, "local-bin");
  mkdirSync(emptyBin, { recursive: true });
  mkdirSync(localBin, { recursive: true });
  const claudeBin = join(localBin, "claude");
  writeFileSync(claudeBin, "#!/bin/sh\necho '2.1.332'\n");
  chmodSync(claudeBin, 0o755);

  const isolatedEnv = { PATH: emptyBin, HOME: root };

  // Pure-JS SDK shell only (desktop bundle) + no local claude CLI -> unavailable with actionable CLI prompt
  const resNoCli = detectAll({}, join(root, "state"), {
    env: isolatedEnv,
    extraDirs: [emptyBin],
    sdkBundled: () => "sdk 0.3.332",
    sdkHasBinary: () => false,
  });
  assert.equal(resNoCli.agents.some((a) => a.kind === "claude"), false);
  const noCliProbe = resNoCli.probes.find((p) => p.kind === "claude");
  assert.equal(noCliProbe?.available, false);
  assert.equal(noCliProbe?.offline, true);
  assert.equal(noCliProbe?.reason, "未在 PATH 或常见本机目录找到 claude CLI（安装 Claude Code CLI 后即可使用）");

  // Pure-JS SDK shell only + local claude CLI found -> available using local CLI
  const resWithCli = detectAll({}, join(root, "state"), {
    env: isolatedEnv,
    extraDirs: [localBin],
    sdkBundled: () => "sdk 0.3.332",
    sdkHasBinary: () => false,
    probeVersion: () => "2.1.332",
  });
  assert.equal(resWithCli.agents.some((a) => a.kind === "claude"), true);
  const withCliProbe = resWithCli.probes.find((p) => p.kind === "claude");
  assert.equal(withCliProbe?.available, true);
  assert.equal(withCliProbe?.bin, claudeBin);
  assert.equal(withCliProbe?.version, "2.1.332");

  // Backwards compatibility: custom sdkBundled without sdkHasBinary defaults to bundled binary present
  const resCompat = detectAll({}, join(root, "state"), {
    env: isolatedEnv,
    extraDirs: [emptyBin],
    sdkBundled: () => "sdk 0.3.332",
  });
  assert.equal(resCompat.agents.some((a) => a.kind === "claude"), true);
  const compatProbe = resCompat.probes.find((p) => p.kind === "claude");
  assert.equal(compatProbe?.available, true);
  assert.equal(compatProbe?.version, "sdk 0.3.332");
});
