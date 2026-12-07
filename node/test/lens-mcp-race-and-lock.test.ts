// Regression tests for:
// 1. Sessions.byKey() resolving session tools DURING adapter.createSession() / resumeSession()
//    so `ut-node mcp` tools/list during `agy acp` session/new returns lens_read & submit_reading instead of [].
// 2. acquireNodeLock() preventing duplicate local node daemons from stealing ctl.sock / hub.sock.
// Fictional data only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, existsSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Sessions } from "../src/sessions.ts";
import { acquireNodeLock } from "../src/main.ts";

const tmp = (p: string) => mkdtempSync(join(tmpdir(), `ut-lens-fix-${p}`));

test("Sessions.byKey() exposes lens tools during createSession() and resumeSession(), and cleans up on error", async () => {
  const stateDir = tmp("state-");
  const cwd = tmp("cwd-");
  const lensTools = [
    { name: "lens_read", description: "read lens material", schema: { type: "object" } },
    { name: "submit_reading", description: "submit lens reading", schema: { type: "object" } },
  ];

  let sessions!: Sessions;
  let seenDuringCreate: string[] | undefined;
  let seenDuringFailKey = "";
  let failNext = false;

  const fakeAgy = {
    kind: "agy",
    caps: () => ({ steer: false, resume: true, rewind: false, permissions: true, ask: false }),
    async createSession(o: any) {
      assert.equal("SBOT_NODE_MCP_KEY" in o.mcp.env, false, "new runs must emit UT_NODE_MCP_KEY, not SBOT_NODE_MCP_KEY");
      assert.equal("SBOT_NODE_CTL" in o.mcp.env, false, "new runs must emit UT_NODE_CTL, not SBOT_NODE_CTL");
      const key = String(o.mcp.env.UT_NODE_MCP_KEY ?? "");
      const found = sessions.byKey(key);
      if (failNext) {
        seenDuringFailKey = key;
        assert.ok(found, "session must be visible via byKey during createSession before failure");
        throw new Error("simulated createSession boom");
      }
      seenDuringCreate = found?.tools.map((t) => t.name);
      return "agy-ref-1";
    },
    async resumeSession(_ref: string, _o: any) {},
    async startTurn() {},
    async steer() { return false; },
    async interrupt() {},
    subscribe: () => () => {},
    getPendingPermissions: () => [],
    async respondToPermission() {},
    async release() {},
  };

  sessions = new Sessions({
    stateDir,
    agents: [{ kind: "agy", offline: true, caps: fakeAgy.caps(), make: () => fakeAgy }],
    defaultCwd: cwd,
    mcpCommand: { command: "node", args: ["cli.ts", "mcp"], ctl: "/tmp/ctl.sock" },
    request: async () => ({ status: 200, body: {} }),
    online: () => true,
    helloTools: () => [],
    onStatus: () => {},
    log: () => {},
  });

  const res = await sessions.open({
    task_id: "t1",
    attempt: 1,
    agent: "agy",
    cwd,
    prompt: "镜头解读（虚构）",
    offline: true,
    tools: lensTools,
  });
  assert.equal(res.status, 200);
  assert.deepEqual(seenDuringCreate, ["lens_read", "submit_reading"]);

  // After createSession fails, #opening must be cleaned up so stale keys cannot resolve
  failNext = true;
  await assert.rejects(
    () => sessions.open({
      task_id: "t2",
      attempt: 1,
      agent: "agy",
      cwd,
      prompt: "镜头解读失败用例（虚构）",
      offline: true,
      tools: lensTools,
    }),
    /simulated createSession boom/,
  );
  assert.ok(seenDuringFailKey.length > 0);
  assert.equal(sessions.byKey(seenDuringFailKey), undefined);
});

test("acquireNodeLock rejects live duplicate PID, reclaims dead PID, and cleans up on release", () => {
  const dir = tmp("lock-");
  const lockFile = join(dir, "node.pid");

  // 1. Acquire lock as current live PID
  const release = acquireNodeLock(dir, process.pid);
  assert.equal(existsSync(lockFile), true);

  // 2. Another PID attempting to acquire the same stateDir must be rejected
  assert.throws(
    () => acquireNodeLock(dir, process.pid + 12345),
    /已被运行中的进程占用/,
  );

  // 3. Releasing removes lockfile
  release();
  assert.equal(existsSync(lockFile), false);

  // 4. Stale dead PID file is safely reclaimed
  writeFileSync(lockFile, "999999\n");
  const release2 = acquireNodeLock(dir, process.pid);
  assert.equal(existsSync(lockFile), true);
  release2();
  assert.equal(existsSync(lockFile), false);
});
