// Regression tests for Issue #248 (node transport & liveness):
// 1. Outbox bounded retry timer, connect() while busy (`again`), and atomic `#rewrite` via temp+rename.
// 2. Sessions `#postPermission` bounded retry timer on transient error / non-200 and timer cleanup on closeAll.
// 3. connectRelay connect/handshake timeout and NoiseProtocolError handling on send.
// 4. runNode closes conn.peer when POST /node/v1/hello fails/returns non-200 or times out instead of hanging forever.
// 5. acquireNodeLock atomic `wx` lock under concurrent processes and corrupt/empty lockfiles.
// 6. killTree escalates SIGTERM → SIGKILL after grace timeout for processes trapping SIGTERM.
import { test } from "node:test";
import assert from "node:assert/strict";
import { createServer, type Socket } from "node:net";
import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { WebSocketServer } from "ws";
import { useCrypto } from "../../protocol/noise/crypto.ts";
import { nodeAead, nodeDh } from "../../protocol/noise/node-crypto.ts";
import { generateNoiseKeyPair, MAX_FRAME_BYTES, respond } from "../../protocol/noise/channel.ts";
import { encodeFrame, parseFrame, type Frame } from "../../protocol/frames.ts";
import { encodeLen, FrameReader } from "../../protocol/lenframe.ts";
import { b64u } from "../../protocol/pair.ts";
import { PROTOCOL } from "../../protocol/version.ts";
import { Outbox, type Send } from "../src/outbox.ts";
import { Sessions } from "../src/sessions.ts";
import { connectRelay } from "../src/link.ts";
import { freshKey, keyStore } from "../src/keys.ts";
import { acquireNodeLock, runNode, type Stop } from "../src/main.ts";
import { killTree, spawnAgent } from "../src/adapters/rpc.ts";
import type { AgentEvent, PermissionRequest } from "../src/adapters/types.ts";

useCrypto({ aead: nodeAead, dh: nodeDh });
process.env.SBOT_LOG = "off";

const tmp = (p: string) => mkdtempSync(join(tmpdir(), `ut-node-248-${p}`));
const until = async (cond: () => boolean, ms = 4000, what = "condition") => {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error(`timed out: ${what}`);
    await new Promise((r) => setTimeout(r, 15));
  }
};

test("Outbox retries on transient failure via bounded timer and rewrites spool atomically", async () => {
  const dir = tmp("outbox-retry-");
  const outbox = new Outbox(dir, {}, [25, 40]);
  let attempts = 0;
  let sawPartialDisk = false;
  const send: Send = async (_task, body) => {
    attempts++;
    if (attempts === 1) throw new Error("transient network error");
    if (attempts === 2) return undefined; // non-200
    if (attempts === 3) {
      // Partial ack: only seq 0 acked; seq 1 remains and is atomically rewritten.
      return { acked: body.events[0]!.seq };
    }
    // Before final ack, verify spool file on disk has remaining seq 1 and no leftover .tmp file.
    const files = readdirSync(dir);
    assert.ok(!files.some((f) => f.endsWith(".tmp")), "no leftover .tmp after atomic rename");
    const lines = readFileSync(join(dir, "t1-1.jsonl"), "utf8").trim().split("\n");
    assert.equal(lines.length, 1);
    assert.equal(JSON.parse(lines[0]!).seq, 1);
    sawPartialDisk = true;
    return { acked: body.events.at(-1)!.seq };
  };

  try {
    outbox.connect(send);
    outbox.push("t1", 1, "ref-1", { k: "message", item: "m1", text: "first" });
    outbox.push("t1", 1, "ref-1", { k: "message", item: "m2", text: "second" });
    // No reconnect call: bounded retry timer must drive retries to completion.
    await until(() => outbox.empty("t1"), 3000, "outbox drained via retry timer");
    assert.equal(sawPartialDisk, true);
    assert.ok(attempts >= 4);
    assert.equal(existsSync(join(dir, "t1-1.jsonl")), false, "empty spool file unlinked");
  } finally {
    outbox.close();
  }
});

test("Outbox connect() while flush is busy sets again flag so reconnect wakeup is not lost", async () => {
  const dir = tmp("outbox-busy-");
  const outbox = new Outbox(dir, {}, [5_000]); // long retry timer proves flush was immediate via `again`
  let releaseFirst!: () => void;
  let firstStarted = false;
  let secondCalls = 0;

  const send1: Send = async () => {
    firstStarted = true;
    await new Promise<void>((res) => (releaseFirst = res));
    return undefined;
  };
  const send2: Send = async (_task, body) => {
    secondCalls++;
    return { acked: body.events.at(-1)!.seq };
  };

  try {
    outbox.connect(send1);
    outbox.push("t2", 1, "ref-2", { k: "message", item: "m1", text: "queued" });
    await until(() => firstStarted, 2000, "first send in flight");

    // Reconnect arrives while b.busy === true.
    outbox.connect(send2);
    releaseFirst();

    await until(() => outbox.empty("t2"), 1500, "drained immediately by send2 without waiting 5s");
    assert.equal(secondCalls, 1);
  } finally {
    outbox.close();
  }
});

test("Sessions #postPermission retries on transient error/non-200 and cleans up timers on closeAll", async () => {
  const stateDir = tmp("perm-retry-");
  const cwd = tmp("perm-cwd-");
  const listeners = new Map<string, (e: AgentEvent) => void>();
  const pending: PermissionRequest[] = [];
  const fakeAdapter = {
    kind: "codex",
    caps: () => ({ steer: false, resume: true, rewind: false, permissions: true, ask: false }),
    async createSession() { return "ref-perm-1"; },
    async resumeSession() {},
    async startTurn() {},
    async steer() { return false; },
    async interrupt() {},
    subscribe(ref: string, fn: (e: AgentEvent) => void) {
      listeners.set(ref, fn);
      return () => { listeners.delete(ref); };
    },
    getPendingPermissions: () => [...pending],
    async respondToPermission() {},
    async release() {},
  };

  let postCalls = 0;
  const sessions = new Sessions({
    stateDir,
    agents: [{ kind: "codex", caps: fakeAdapter.caps(), make: () => fakeAdapter }],
    defaultCwd: cwd,
    mcpCommand: { command: "node", args: ["cli.ts", "mcp"], ctl: "/tmp/ctl.sock" },
    permRetryMs: [25, 40],
    request: async (_method, path) => {
      if (path === "/node/v1/permissions") {
        postCalls++;
        if (postCalls === 1) throw new Error("transient network error");
        if (postCalls === 2) return { status: 503, body: { error: "busy" } };
        return { status: 200, body: {} };
      }
      return { status: 200, body: {} };
    },
    online: () => true,
    helloTools: () => [],
    onStatus: () => {},
    log: () => {},
  });

  try {
    const open = await sessions.open({ task_id: "t1", attempt: 1, agent: "codex", cwd, prompt: "hi" });
    assert.equal(open.status, 200);
    const req: PermissionRequest = {
      id: "perm-1",
      kind: "exec",
      title: "Run command",
      detail: { command: "echo hi" },
      options: [{ id: "allow_once", label: "允许本次", kind: "allow_once" }],
    };
    pending.push(req);
    listeners.get("ref-perm-1")!({ k: "permission", request: req });

    // Without calling reconnected(), the retry timer must deliver on attempt 3.
    await until(() => postCalls === 3, 2000, "permission retried to 200");
    await new Promise((r) => setTimeout(r, 80));
    assert.equal(postCalls, 3, "no extra retries after 200");
  } finally {
    await sessions.closeAll();
  }

  // Verify closeAll() cancels any active permission retry timer.
  const stateDir2 = tmp("perm-close-");
  let postCalls2 = 0;
  const pending2: PermissionRequest[] = [];
  const listeners2 = new Map<string, (e: AgentEvent) => void>();
  const fakeAdapter2 = {
    ...fakeAdapter,
    async createSession() { return "ref-perm-2"; },
    subscribe(ref: string, fn: (e: AgentEvent) => void) {
      listeners2.set(ref, fn);
      return () => { listeners2.delete(ref); };
    },
    getPendingPermissions: () => [...pending2],
  };
  const sessions2 = new Sessions({
    stateDir: stateDir2,
    agents: [{ kind: "codex", caps: fakeAdapter2.caps(), make: () => fakeAdapter2 }],
    defaultCwd: cwd,
    mcpCommand: { command: "node", args: ["cli.ts", "mcp"], ctl: "/tmp/ctl.sock" },
    permRetryMs: [40],
    request: async () => { postCalls2++; return { status: 503 }; },
    online: () => true,
    helloTools: () => [],
    onStatus: () => {},
    log: () => {},
  });
  await sessions2.open({ task_id: "t2", attempt: 1, agent: "codex", cwd, prompt: "hi" });
  const req2: PermissionRequest = {
    id: "perm-2",
    kind: "exec",
    title: "Run",
    detail: {},
    options: [{ id: "allow_once", label: "允许本次", kind: "allow_once" }],
  };
  pending2.push(req2);
  listeners2.get("ref-perm-2")!({ k: "permission", request: req2 });
  await until(() => postCalls2 === 1, 1000, "initial permission post");
  await sessions2.closeAll();
  const countAtClose = postCalls2;
  await new Promise((r) => setTimeout(r, 120));
  assert.equal(postCalls2, countAtClose, "no permission retries after closeAll");
});

test("connectRelay times out stalled handshakes and handles NoiseProtocolError on oversized send", async () => {
  const keyDir = tmp("relay-key-");
  const signer = freshKey(keyStore(keyDir, { SBOT_NODE_KEYSTORE: "file" }));
  const hubKey = generateNoiseKeyPair();
  const hubPk = b64u(hubKey.publicKey);

  // 1. Handshake timeout when server never replies to Noise message 1.
  const silentWss = new WebSocketServer({ host: "127.0.0.1", port: 0 });
  await new Promise<void>((res) => silentWss.once("listening", () => res()));
  const silentPort = (silentWss.address() as { port: number }).port;
  try {
    await assert.rejects(
      () => connectRelay({ relay: `ws://127.0.0.1:${silentPort}/v1/peer`, hubPk, signer, timeoutMs: 80 }, async () => ({ status: 404 })),
      /relay 握手超时/,
    );
  } finally {
    for (const c of silentWss.clients) c.terminate();
    await new Promise<void>((res) => silentWss.close(() => res()));
  }

  // 2. Oversized send catches NoiseProtocolError, closes cleanly, and rejects the in-flight request.
  const noiseWss = new WebSocketServer({ host: "127.0.0.1", port: 0 });
  await new Promise<void>((res) => noiseWss.once("listening", () => res()));
  const noisePort = (noiseWss.address() as { port: number }).port;
  noiseWss.on("connection", (ws) => {
    let answered = false;
    ws.on("message", (raw: Buffer) => {
      if (answered) return;
      answered = true;
      const r = respond(hubKey, new Uint8Array(raw), () => ({ v: PROTOCOL.current, challenge: b64u(new Uint8Array(32).fill(5)), hub_time: Date.now() }));
      ws.send(r.reply);
    });
  });

  try {
    const conn = await connectRelay({ relay: `ws://127.0.0.1:${noisePort}/v1/peer`, hubPk, signer, timeoutMs: 3000 }, async () => ({ status: 404 }));
    const huge = "z".repeat(MAX_FRAME_BYTES + 256);
    await assert.rejects(
      () => conn.peer.request("POST", "/node/v1/test", { huge }),
      /和主的连接断了/,
    );
    const end = await conn.done;
    assert.ok(end.code !== undefined, "conn.done resolved cleanly after oversized frame");
  } finally {
    for (const c of noiseWss.clients) c.terminate();
    await new Promise<void>((res) => noiseWss.close(() => res()));
  }
});

test("runNode closes conn.peer and reconnects when POST /node/v1/hello returns non-200 or times out", async () => {
  const dir = tmp("hello-fail-");
  const sockPath = join(dir, "hub.sock");
  let connCount = 0;
  let firstClosed = false;
  let secondHelloOk = false;
  const sockets = new Set<Socket>();

  const srv = createServer((sock) => {
    sockets.add(sock);
    const idx = ++connCount;
    const reader = new FrameReader();
    sock.on("close", () => { sockets.delete(sock); if (idx === 1) firstClosed = true; });
    sock.on("data", (chunk) => {
      for (const t of reader.push(chunk)) {
        const f = parseFrame(t);
        if (f?.t !== "req" || f.path !== "/node/v1/hello") continue;
        if (idx === 1) {
          // Return 500 and deliberately leave socket open: node MUST close conn.peer itself!
          sock.write(encodeLen(encodeFrame({ t: "res", id: f.id, status: 500, body: { error: "temporary failure" } })));
        } else if (idx === 2) {
          // Never answer hello: node MUST time out and close conn.peer itself!
        } else {
          sock.write(encodeLen(encodeFrame({ t: "res", id: f.id, status: 200, body: { target_sha: "dev", min_version: PROTOCOL.min } })));
          secondHelloOk = true;
        }
      }
    });
  });
  await new Promise<void>((res) => srv.listen(sockPath, () => res()));

  const stop: Stop = { now: false };
  const env = { ...process.env, SBOT_NODE_STATE: join(dir, "state"), SBOT_NODE_CONFIG: join(dir, "conf"), SBOT_LOG: "off", SBOT_NODE_CWD: dir };
  const running = runNode({ target: { kind: "local", path: sockPath }, stop, agents: [], env, helloTimeoutMs: 80, backoffMs: [20] });
  try {
    await until(() => firstClosed, 2000, "node closed socket after hello 500");
    await until(() => secondHelloOk, 3000, "node recovered after hello 500 and hello timeout");
    assert.equal(connCount, 3);
  } finally {
    stop.now = true;
    for (const s of sockets) s.destroy();
    await new Promise<void>((res) => { srv.close(() => res()); });
    await running;
  }
});

test("acquireNodeLock uses atomic wx lock: reclaims empty/corrupt lockfiles and allows only one concurrent process", async () => {
  const dir = tmp("atomic-lock-");
  const lockFile = join(dir, "node.pid");

  // Reclaims empty and corrupt lockfiles and creates with 0600 mode.
  writeFileSync(lockFile, "");
  const rel1 = acquireNodeLock(dir, process.pid);
  if (process.platform !== "win32") assert.equal(statSync(lockFile).mode & 0o777, 0o600);
  rel1();
  assert.equal(existsSync(lockFile), false);

  writeFileSync(lockFile, "not-a-number\n");
  const rel2 = acquireNodeLock(dir, process.pid);
  rel2();

  // Spawn 4 concurrent child processes and release them simultaneously at a barrier to race on acquireNodeLock.
  const mainUrl = new URL("../src/main.ts", import.meta.url).href;
  const script = `
    import { acquireNodeLock } from ${JSON.stringify(mainUrl)};
    process.stdout.write("READY\\n");
    process.stdin.once("data", () => {
      try {
        const release = acquireNodeLock(${JSON.stringify(dir)});
        process.stdout.write("WON\\n");
        process.stdin.once("end", () => { release(); process.exit(0); });
      } catch (e) {
        process.stdout.write("LOST:" + String(e.message) + "\\n");
        process.exit(1);
      }
    });
  `;
  const children = Array.from({ length: 4 }, () => {
    const child = spawn(process.execPath, ["--input-type=module", "-e", script], { stdio: ["pipe", "pipe", "pipe"] });
    let out = "";
    let ready = false;
    let decided = false;
    child.stdout.on("data", (d) => {
      out += d.toString();
      if (out.includes("READY")) ready = true;
      if (out.includes("WON") || out.includes("LOST:")) decided = true;
    });
    const exited = new Promise<{ code: number | null; out: string }>((res) => child.on("exit", (code) => res({ code, out })));
    return { child, get ready() { return ready; }, get decided() { return decided; }, exited };
  });
  try {
    await until(() => children.every((c) => c.ready), 5000, "all 4 children imported and ready");
    for (const c of children) c.child.stdin.write("GO\n");
    await until(() => children.every((c) => c.decided), 5000, "all 4 children finished acquireNodeLock");
    for (const c of children) c.child.stdin.end();
    const results = await Promise.all(children.map((c) => c.exited));
    const winners = results.filter((r) => r.code === 0 && r.out.includes("WON"));
    const losers = results.filter((r) => r.code === 1 && r.out.includes("LOST:"));
    assert.equal(winners.length, 1, `expected exactly 1 winner, got ${JSON.stringify(results)}`);
    assert.equal(losers.length, 3, `expected 3 losers, got ${JSON.stringify(results)}`);
    assert.equal(existsSync(lockFile), false, "winner released lock cleanly");
  } finally {
    for (const c of children) if (c.child.exitCode === null) c.child.kill("SIGKILL");
  }
});

test("killTree escalates SIGTERM to SIGKILL after grace timeout when child ignores SIGTERM", { skip: process.platform === "win32" }, async () => {
  const sp = spawnAgent(
    process.execPath,
    ["-e", "process.on('SIGTERM', () => {}); console.log('READY'); setInterval(() => {}, 1000);"],
    { cwd: tmpdir(), env: process.env as Record<string, string> },
  );
  let ready = false;
  sp.proc.stdout!.on("data", (d) => { if (String(d).includes("READY")) ready = true; });
  await until(() => ready, 3000, "child ready");

  const t0 = Date.now();
  killTree(sp.proc, "SIGTERM", 120);
  const res = await sp.exited;
  const elapsed = Date.now() - t0;
  assert.equal(res.signal, "SIGKILL");
  assert.ok(elapsed >= 80 && elapsed < 3000, `escalated in ${elapsed}ms`);
});
