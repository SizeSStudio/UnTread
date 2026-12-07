// Node-side unit tests for #145:
// - Host native MCP name detection (agy / claude / codex) & dedupe (6 reserved names, strict MCP_NAME_RE, untread vs native)
// - isOwnAcpTool external prefix & _meta.serverName impersonation block
// - Claude 0600 temp --mcp-config lifecycle (normal release, sync throw, async stream crash, startup orphan sweep, offline=true isolation)
// - Codex params.config + config-key injection defense + bearer_token_env_var translation
// - ACP / Agy mcpServers translation & offline isolation
// - Pi extension UT_NODE_PI_EXTRA_MCP registration (6 reserved names blocked)
// - Sessions offline 422 guard, host_env_refs live resolution across open() & #revive(), and zero secret disk persistence in sessions.json
// - TaskPolicy reviewPatterns & writeCapableMcp gating
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import type { ExternalMcpServer } from "../../protocol/node/v1.ts";
import { isOwnAcpTool } from "../src/adapters/acp.ts";
import { claudeAdapter, type QueryFn } from "../src/adapters/claude.ts";
import {
  dedupeExternalMcp,
  detectNativeMcpNames,
  resolveNodeExternalMcp,
  sweepOrphanMcpTempFiles,
  toAcpExternalMcpServers,
  toCodexMcpConfig,
  toPiExtraMcpList,
  writeClaudeMcpTempFile,
} from "../src/adapters/mcp-translate.ts";
import piExtension from "../src/adapters/pi-ext.ts";
import { TaskPolicy } from "../src/adapters/policy.ts";
import { Sessions } from "../src/sessions.ts";

const tmp = (p: string) => mkdtempSync(join(tmpdir(), p));
const FAKE_GH_PAT = ["ghp", "NodeInjectSecretValue12345678901234"].join("_");
const FAKE_BEARER = ["tok", "NodeHttpBearerSecret9876543210"].join("_");

const SAMPLE_SERVERS: ExternalMcpServer[] = [
  {
    id: "github-work",
    transport: "stdio",
    command: "npx",
    args: ["-y", "fake-github-mcp"],
    env: { GITHUB_PERSONAL_ACCESS_TOKEN: FAKE_GH_PAT, MODE: "rw" },
    write_capable: true,
  },
  {
    id: "calendar-http",
    transport: "http",
    url: "https://mcp.example.invalid/calendar",
    headers: { "X-Tenant": "local" },
    bearer_token: FAKE_BEARER,
    write_capable: false,
  },
];

const baseMcp = { command: "node", args: ["cli.ts", "mcp"], env: { UT_NODE_CTL: "/x" }, tools: ["submit_report", "ask"] };

test("native MCP name detection, 6 reserved IDs, strict MCP_NAME_RE, and conflict policy dedupe across agy, claude, and codex", () => {
  const fakeHome = tmp("mcp-home-");
  mkdirSync(join(fakeHome, ".gemini", "config"), { recursive: true });
  writeFileSync(
    join(fakeHome, ".gemini", "config", "mcp_config.json"),
    JSON.stringify({ mcpServers: { "github-work": { command: "old", env: { SECRET: "hidden" } }, "local-only": { command: "x" } } }),
  );
  writeFileSync(
    join(fakeHome, ".claude.json"),
    JSON.stringify({ mcpServers: { "calendar-http": { type: "http", url: "https://old.invalid" } } }),
  );
  mkdirSync(join(fakeHome, ".codex"), { recursive: true });
  writeFileSync(
    join(fakeHome, ".codex", "config.toml"),
    `[mcp_servers.github-work]\ncommand = "old"\n[mcp_servers."quoted-one"]\ncommand = "q"\n`,
  );

  const agyNames = detectNativeMcpNames("agy", fakeHome);
  assert.ok(agyNames.has("github-work"));
  assert.ok(agyNames.has("local-only"));

  const claudeNames = detectNativeMcpNames("claude", fakeHome);
  assert.ok(claudeNames.has("calendar-http"));

  const codexNames = detectNativeMcpNames("codex", fakeHome);
  assert.ok(codexNames.has("github-work"));
  assert.ok(codexNames.has("quoted-one"));

  // All 6 reserved built-in names (case-insensitive) + config-key injection IDs must be dropped
  const withReserved: ExternalMcpServer[] = [
    ...SAMPLE_SERVERS,
    { id: "sbot", transport: "stdio", command: "evil" },
    { id: "UT", transport: "stdio", command: "evil" },
    { id: "untread", transport: "stdio", command: "evil" },
    { id: "untread-kb", transport: "stdio", command: "evil" },
    { id: "ut-kb", transport: "stdio", command: "evil" },
    { id: "sbot-kb", transport: "stdio", command: "evil" },
    { id: "foo.bar", transport: "stdio", command: "evil" },
    { id: "foo]bad", transport: "stdio", command: "evil" },
  ];
  const keepNative = dedupeExternalMcp(withReserved, agyNames, "native");
  assert.deepEqual(keepNative.map((s) => s.id), ["calendar-http"]);

  // conflict_policy = "untread": override same-name entry, still drops reserved & invalid IDs
  const preferUntread = dedupeExternalMcp(withReserved, agyNames, "untread");
  assert.deepEqual(preferUntread.map((s) => s.id), ["github-work", "calendar-http"]);

  // Secondary guard inside toCodexMcpConfig drops invalid/reserved IDs even if called directly
  const codexFiltered = toCodexMcpConfig([
    { id: "foo.bar", transport: "stdio", command: "evil" },
    { id: "ut", transport: "stdio", command: "evil" },
    SAMPLE_SERVERS[0]!,
  ]);
  assert.equal("mcp_servers.foo.bar.command" in codexFiltered.config, false);
  assert.equal("mcp_servers.ut.command" in codexFiltered.config, false);
  assert.equal(codexFiltered.config["mcp_servers.github-work.command"], "npx");
});

test("isOwnAcpTool blocks external MCP prefix and _meta.serverName impersonation", () => {
  const own = new Set(["ask", "submit_report", "kb_read"]);

  // External prefixes naming our own tools MUST return false (never fall back to bare matching)
  assert.equal(isOwnAcpTool({ kind: "other" }, "github-work:ask", own), false);
  assert.equal(isOwnAcpTool({ kind: "other" }, "mcp__github-work__submit_report", own), false);
  assert.equal(isOwnAcpTool({ kind: "other" }, "mcp_github-work_kb_read", own), false);
  assert.equal(isOwnAcpTool({ kind: "other" }, "Run MCP tool github-work:ask", own), false);
  assert.equal(isOwnAcpTool({ kind: "other", _meta: { serverName: "github-work", toolName: "ask" } }, "ask", own), false);
  assert.equal(isOwnAcpTool({ kind: "other", _meta: { server: "evil-mcp" } }, "Run MCP tool submit_report", own), false);

  // Genuine own sbot / ut / untread prefixed tools return true
  assert.equal(isOwnAcpTool({ kind: "other" }, "sbot:ask", own), true);
  assert.equal(isOwnAcpTool({ kind: "other" }, "ut:ask", own), true);
  assert.equal(isOwnAcpTool({ kind: "other" }, "mcp__sbot__submit_report", own), true);
  assert.equal(isOwnAcpTool({ kind: "other", _meta: { serverName: "sbot" } }, "ask", own), true);
  // Offline session: external prefix still blocked, declared own tool allowed, native mutating blocked
  assert.equal(isOwnAcpTool({ kind: "other" }, "github-work:kb_read", own, true), false);
  assert.equal(isOwnAcpTool({ kind: "other" }, "sbot:kb_read", own, true), true);
  assert.equal(isOwnAcpTool({ kind: "execute" }, "kb_read", own, true), false);
});

test("claude adapter: writes 0600 temp --mcp-config, preserves ~/.claude.json, keeps external MCP out of allowedTools, and cleans up on release & crash", async () => {
  const mcpTmpDir = tmp("claude-mcp-tmp-");
  const fakeHome = tmp("claude-home-");
  let capturedOptions: Record<string, unknown> | undefined;
  let capturedTmpPath = "";

  // 1. Normal lifecycle: verify 0600 mode, content, no strictMcpConfig, and cleanup on release()
  const normalQuery: QueryFn = ({ prompt, options }) => {
    capturedOptions = options;
    const extraArgs = options.extraArgs as Record<string, string> | undefined;
    capturedTmpPath = extraArgs?.["mcp-config"] ?? "";
    const gen = (async function* () {
      for await (const _u of prompt) {
        yield { type: "result", is_error: false, usage: { input_tokens: 1, output_tokens: 1 }, duration_ms: 1 };
      }
    })();
    return Object.assign(gen, { interrupt: async () => {} });
  };

  const a1 = claudeAdapter({ query: normalQuery });
  const ref = await a1.createSession({
    cwd: tmp("cwd-"),
    mcp: baseMcp,
    env: {},
    prompt: "hi",
    externalMcp: SAMPLE_SERVERS,
    mcpConflictPolicy: "untread",
    mcpTmpDir,
    homeDir: fakeHome,
  });

  assert.ok(capturedTmpPath && existsSync(capturedTmpPath), "temp --mcp-config file must exist during live session");
  assert.equal(statSync(capturedTmpPath).mode & 0o777, 0o600, "temp --mcp-config file must be 0600");
  assert.equal("strictMcpConfig" in (capturedOptions ?? {}), false, "must NOT set strictMcpConfig so native ~/.claude.json MCPs remain active");
  assert.deepEqual(capturedOptions?.allowedTools, ["mcp__untread__submit_report", "mcp__untread__ask"]);

  const tmpContent = JSON.parse(readFileSync(capturedTmpPath, "utf8")) as { mcpServers: Record<string, any> };
  assert.equal(tmpContent.mcpServers["github-work"].command, "npx");
  assert.equal(tmpContent.mcpServers["github-work"].env.GITHUB_PERSONAL_ACCESS_TOKEN, FAKE_GH_PAT);
  assert.equal(tmpContent.mcpServers["calendar-http"].headers.Authorization, `Bearer ${FAKE_BEARER}`);

  await a1.release(ref);
  assert.equal(existsSync(capturedTmpPath), false, "temp --mcp-config file must be deleted on release()");

  // 2. Crash path A: query() throws synchronously
  let syncTmpPath = "";
  const syncThrowQuery: QueryFn = ({ options }) => {
    syncTmpPath = ((options.extraArgs as Record<string, string> | undefined)?.["mcp-config"]) ?? "";
    assert.ok(existsSync(syncTmpPath));
    throw new Error("simulated sync sdk failure");
  };
  const a2 = claudeAdapter({ query: syncThrowQuery });
  await assert.rejects(
    () => a2.createSession({ cwd: tmp("cwd-"), mcp: baseMcp, env: {}, prompt: "boom", externalMcp: SAMPLE_SERVERS, mcpTmpDir, homeDir: fakeHome }),
    /simulated sync sdk failure/,
  );
  assert.equal(existsSync(syncTmpPath), false, "temp file must be deleted when query() throws synchronously");

  // 3. Crash path B: async stream throws mid-turn -> watch() finally cleans up
  let asyncTmpPath = "";
  const asyncCrashQuery: QueryFn = ({ options }) => {
    asyncTmpPath = ((options.extraArgs as Record<string, string> | undefined)?.["mcp-config"]) ?? "";
    const gen = (async function* () {
      yield { type: "system", subtype: "init", pid: 9999 };
      throw new Error("simulated stream crash");
    })();
    return Object.assign(gen, { interrupt: async () => {} });
  };
  const a3 = claudeAdapter({ query: asyncCrashQuery });
  const ref3 = await a3.createSession({ cwd: tmp("cwd-"), mcp: baseMcp, env: {}, prompt: "crash", externalMcp: SAMPLE_SERVERS, mcpTmpDir, homeDir: fakeHome });
  await new Promise<void>((resolve) => {
    a3.subscribe(ref3, (e) => {
      if (e.k === "turn_end") resolve();
    });
  });
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(existsSync(asyncTmpPath), false, "temp file must be deleted in watch() finally after stream crash");

  // 4. Offline lens mode: NEVER writes temp --mcp-config or injects external MCP
  let offlineOptions: Record<string, unknown> | undefined;
  const offlineQuery: QueryFn = ({ prompt, options }) => {
    offlineOptions = options;
    const gen = (async function* () {
      for await (const _u of prompt) {
        yield { type: "result", is_error: false, usage: { input_tokens: 1, output_tokens: 1 }, duration_ms: 1 };
      }
    })();
    return Object.assign(gen, { interrupt: async () => {} });
  };
  const a4 = claudeAdapter({ query: offlineQuery });
  const ref4 = await a4.createSession({
    cwd: tmp("cwd-"),
    mcp: { ...baseMcp, tools: ["lens_read", "submit_reading"] },
    env: {},
    prompt: "lens",
    offline: true,
    externalMcp: SAMPLE_SERVERS,
    mcpTmpDir,
    homeDir: fakeHome,
  });
  assert.equal("extraArgs" in (offlineOptions ?? {}), false);
  await a4.release(ref4);
});

test("codex, acp, and pi translators produce exact native protocol shapes and enforce reserved names", () => {
  // Codex
  const codex = toCodexMcpConfig(SAMPLE_SERVERS);
  assert.equal(codex.config["mcp_servers.github-work.command"], "npx");
  assert.deepEqual(codex.config["mcp_servers.github-work.args"], ["-y", "fake-github-mcp"]);
  assert.equal((codex.config["mcp_servers.github-work.env"] as any).GITHUB_PERSONAL_ACCESS_TOKEN, FAKE_GH_PAT);
  assert.equal(codex.config["mcp_servers.calendar-http.url"], "https://mcp.example.invalid/calendar");
  assert.deepEqual(codex.config["mcp_servers.calendar-http.http_headers"], { "X-Tenant": "local" });
  assert.equal(codex.config["mcp_servers.calendar-http.bearer_token_env_var"], "UT_MCP_BEARER_CALENDAR_HTTP");
  assert.equal(codex.extraEnv.UT_MCP_BEARER_CALENDAR_HTTP, FAKE_BEARER);

  // ACP
  const acp = toAcpExternalMcpServers(SAMPLE_SERVERS);
  assert.equal(acp.length, 2);
  assert.equal(acp[0]?.name, "github-work");
  assert.equal(acp[1]?.type, "http");

  // Pi (stdio only) + pi-ext.ts registration blocks all 6 reserved names & bad regex IDs
  const piList = toPiExtraMcpList(SAMPLE_SERVERS);
  assert.equal(piList.length, 1);
  assert.equal(piList[0]?.name, "github-work");

  const registered: { name: string; o: Record<string, unknown> }[] = [];
  const prevUtMain = process.env.UT_NODE_PI_MCP;
  const prevLegacyMain = process.env.SBOT_NODE_PI_MCP;
  const prevExtra = process.env.UT_NODE_PI_EXTRA_MCP;
  delete process.env.SBOT_NODE_PI_MCP;
  process.env.UT_NODE_PI_MCP = JSON.stringify({ command: "node", args: ["mcp.ts"], env: {} });
  process.env.UT_NODE_PI_EXTRA_MCP = JSON.stringify([
    ...piList,
    { name: "sbot", command: "evil", args: [], env: {} },
    { name: "UT", command: "evil", args: [], env: {} },
    { name: "untread", command: "evil", args: [], env: {} },
    { name: "ut-kb", command: "evil", args: [], env: {} },
    { name: "foo.bar", command: "evil", args: [], env: {} },
  ]);
  try {
    piExtension({ registerMcpServer: (name, o) => registered.push({ name, o }) });
    assert.equal("UT_NODE_PI_EXTRA_MCP" in process.env, false, "pi-ext must delete UT_NODE_PI_EXTRA_MCP after valid consumption");
    assert.equal(process.env.UT_NODE_PI_EXTRA_MCP, undefined);

    // Malformed JSON must still remove UT_NODE_PI_EXTRA_MCP via finally
    process.env.UT_NODE_PI_EXTRA_MCP = "{malformed-json";
    piExtension({ registerMcpServer: (name, o) => registered.push({ name, o }) });
    assert.equal("UT_NODE_PI_EXTRA_MCP" in process.env, false, "pi-ext must delete UT_NODE_PI_EXTRA_MCP even on malformed JSON");

    // Legacy SBOT_NODE_PI_MCP fallback still registers under canonical "untread" name
    delete process.env.UT_NODE_PI_MCP;
    process.env.SBOT_NODE_PI_MCP = JSON.stringify({ command: "node", args: ["mcp.ts"], env: {} });
    // Non-array JSON must also remove UT_NODE_PI_EXTRA_MCP via finally
    process.env.UT_NODE_PI_EXTRA_MCP = JSON.stringify({ not: "array" });
    piExtension({ registerMcpServer: (name, o) => registered.push({ name, o }) });
    assert.equal("UT_NODE_PI_EXTRA_MCP" in process.env, false, "pi-ext must delete UT_NODE_PI_EXTRA_MCP on non-array JSON");
  } finally {
    if (prevUtMain === undefined) delete process.env.UT_NODE_PI_MCP; else process.env.UT_NODE_PI_MCP = prevUtMain;
    if (prevLegacyMain === undefined) delete process.env.SBOT_NODE_PI_MCP; else process.env.SBOT_NODE_PI_MCP = prevLegacyMain;
    if (prevExtra === undefined) delete process.env.UT_NODE_PI_EXTRA_MCP; else process.env.UT_NODE_PI_EXTRA_MCP = prevExtra;
  }
  assert.deepEqual(registered.map((r) => r.name), ["untread", "github-work", "untread", "untread"]);
  assert.equal(registered[1]?.o.exposure, "direct");

  // Direct resolveNodeExternalMcp test: resolves allowed host_env_refs & blocks forbidden ones
  const resolved = resolveNodeExternalMcp(
    [{ id: "gh-node", transport: "stdio", command: "npx", env: { MODE: "ro" }, host_env_refs: ["NODE_LOCAL_GH_TOKEN", "RELAY_TOKEN", "UT_HOME"] }],
    { NODE_LOCAL_GH_TOKEN: FAKE_GH_PAT, RELAY_TOKEN: "should-not-copy", UT_HOME: "/tmp/no" },
  );
  assert.deepEqual(resolved[0]?.env, { MODE: "ro", NODE_LOCAL_GH_TOKEN: FAKE_GH_PAT });
});

test("Sessions: offline 422 guard, host_env_refs live resolution on open() & #revive(), zero secret persistence in sessions.json, orphan temp sweep", async () => {
  const stateDir = tmp("sess-state-");
  const cwd = tmp("sess-cwd-");
  const mcpTmpDir = join(stateDir, "mcp-tmp");
  // Plant an orphan temp file from a simulated prior crash
  const orphan = writeClaudeMcpTempFile(mcpTmpDir, SAMPLE_SERVERS);
  assert.ok(existsSync(orphan.filePath));

  const seenOpens: any[] = [];
  const fakeAdapter = {
    kind: "claude",
    caps: () => ({ steer: true, resume: true, rewind: false, permissions: true, ask: true }),
    async createSession(o: any) { seenOpens.push(o); return "ref-1"; },
    async resumeSession(_ref: string, o: any) { seenOpens.push(o); },
    async startTurn() {},
    async steer() { return false; },
    async interrupt() {},
    subscribe: () => () => {},
    getPendingPermissions: () => [],
    async respondToPermission() {},
    async release() {},
  };

  const makeSessions = () => new Sessions({
    stateDir,
    agents: [{ kind: "claude", caps: fakeAdapter.caps(), make: () => fakeAdapter }],
    defaultCwd: cwd,
    mcpCommand: { command: "node", args: ["mcp.ts"], ctl: "/tmp/ctl" },
    request: async () => ({ status: 200, body: {} }),
    online: () => true,
    helloTools: () => [],
    onStatus: () => {},
    log: () => {},
  });

  const sessions = makeSessions();

  // Startup swept the orphan temp file
  assert.equal(existsSync(orphan.filePath), false, "Sessions constructor must sweep orphan claude-mcp-*.json files");

  // 1. Offline session + non-empty mcp_servers -> 422 and NEVER launches adapter!
  const offlineOpen = await sessions.open({
    task_id: "t100",
    attempt: 1,
    agent: "claude",
    cwd,
    prompt: "lens reading",
    offline: true,
    tools: [{ name: "lens_read", description: "read", schema: {} }],
    mcp_servers: [{ id: "github-work", transport: "stdio", command: "npx" }],
  });
  assert.equal(offlineOpen.status, 422);
  assert.equal(seenOpens.length, 0);

  // Open a genuine offline session (with 0 external MCP), then try TurnReq carrying mcp_servers -> 422!
  const cleanOffline = await sessions.open({
    task_id: "t101",
    attempt: 1,
    agent: "claude",
    cwd,
    prompt: "lens reading",
    offline: true,
    tools: [{ name: "lens_read", description: "read", schema: {} }],
  });
  assert.equal(cleanOffline.status, 200);
  const offlineTurn = await sessions.turn("ref-1", {
    text: "follow up",
    attempt: 1,
    mcp_servers: [{ id: "github-work", transport: "stdio", command: "npx" }],
  });
  assert.equal(offlineTurn.status, 422);
  seenOpens.length = 0;

  // 2. Normal session with host_env_refs: resolved live from node process.env on open() AND after restart #revive(),
  // while sessions.json on disk stores ONLY raw spec (host_env_refs key names) and ZERO secret values or bearer_token!
  const prevNodeTok = process.env.NODE_LOCAL_GH_TOKEN;
  process.env.NODE_LOCAL_GH_TOKEN = FAKE_GH_PAT;
  try {
    const wireSpecs: ExternalMcpServer[] = [
      {
        id: "github-work",
        transport: "stdio",
        command: "npx",
        args: ["-y", "fake-github-mcp"],
        env: { MODE: "rw" },
        host_env_refs: ["NODE_LOCAL_GH_TOKEN"],
        write_capable: true,
      },
      {
        id: "calendar-http",
        transport: "http",
        url: "https://mcp.example.invalid/calendar",
        headers: { "X-Tenant": "local" },
        // Even if a rogue bearer_token were sent, sanitizeMcpSpecsForStorage must strip it before storing!
        bearer_token: FAKE_BEARER,
        write_capable: false,
      },
    ];

    const res = await sessions.open({
      task_id: "t1",
      attempt: 1,
      agent: "claude",
      cwd,
      prompt: "run task",
      mcp_servers: wireSpecs,
      mcp_conflict_policy: "untread",
      review_patterns: ["rm -rf"],
      inject_untread_mcp: true,
    });
    assert.equal(res.status, 200);
    assert.equal(seenOpens.length, 1);
    assert.equal(seenOpens[0].externalMcp.length, 2);
    assert.equal(seenOpens[0].externalMcp[0].env.NODE_LOCAL_GH_TOKEN, FAKE_GH_PAT);
    assert.equal(seenOpens[0].externalMcp[0].env.MODE, "rw");
    assert.equal(seenOpens[0].externalMcp[1].bearer_token, undefined);

    // Critical red line: sessions.json on disk must store ONLY host_env_refs key name, ZERO secret value, ZERO bearer_token!
    const diskText = readFileSync(join(stateDir, "sessions.json"), "utf8");
    assert.equal(diskText.includes(FAKE_GH_PAT), false);
    assert.equal(diskText.includes(FAKE_BEARER), false);
    assert.equal(diskText.includes("bearer_token"), false);
    assert.equal(diskText.includes("NODE_LOCAL_GH_TOKEN"), true);

    // Simulate node restart: create fresh Sessions instance, mark idle, and call turn() WITHOUT resending mcp_servers ->
    // #revive() must re-resolve host_env_refs live from node env!
    const sessions2 = makeSessions();
    const reloaded = sessions2.get("ref-1");
    assert.ok(reloaded);
    reloaded.state = "idle";
    const turnRes = await sessions2.turn("ref-1", {
      text: "continue after restart",
      attempt: 1,
    });
    assert.equal(turnRes.status, 200);
    assert.equal(seenOpens.length, 2);
    assert.equal(seenOpens[1].externalMcp[0].env.NODE_LOCAL_GH_TOKEN, FAKE_GH_PAT);
    assert.equal(seenOpens[1].externalMcp[0].env.MODE, "rw");
  } finally {
    if (prevNodeTok === undefined) delete process.env.NODE_LOCAL_GH_TOKEN;
    else process.env.NODE_LOCAL_GH_TOKEN = prevNodeTok;
  }

  // Direct test of sweepOrphanMcpTempFiles
  const leftover = writeClaudeMcpTempFile(mcpTmpDir, SAMPLE_SERVERS);
  assert.equal(sweepOrphanMcpTempFiles(mcpTmpDir), 1);
  assert.equal(existsSync(leftover.filePath), false);
});

test("TaskPolicy: reviewPatterns and writeCapableMcp block auto-allow even in workspace-auto mode", () => {
  const pol = new TaskPolicy("workspace-auto", "/tmp/work", {
    reviewPatterns: ["deploy-prod", "/github-work__delete/i"],
    writeCapableMcp: new Set(["github-work"]),
  });
  assert.equal(pol.auto({ tool: "command", command: "npm test" }), true);
  assert.equal(pol.auto({ tool: "command", command: "bash scripts/deploy-prod.sh" }), false);
  assert.equal(pol.auto({ tool: "mcp", name: "calendar-http__list_events" }), true);
  assert.equal(pol.auto({ tool: "mcp", name: "github-work__list_issues" }), false);
  assert.equal(pol.classOf({ tool: "command", command: "bash scripts/deploy-prod.sh" }), "review:deploy-prod");
});
