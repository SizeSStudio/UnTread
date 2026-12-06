// Regression tests for Issue #248 (hub transport liveness):
// 1. NodeLink.#accept rejects & clears pending requests BEFORE replacing socket, and exec/readFile/writeFile enforce timeouts.
// 2. Session.send catches NoiseProtocolError (oversized frame) without throwing and closes cleanly with C_PROTOCOL.
// 3. Session.request timeout sends { t: "cancel", id } down to the node.
// 4. RelayLink keepalive ping/activity watchdog terminates half-open TCP blackholes and reconnects.
import { test } from "node:test";
import assert from "node:assert/strict";
import { createConnection, type Socket } from "node:net";
import { WebSocketServer, type WebSocket } from "ws";
import { tempHome } from "./helpers.ts";
import { useCrypto } from "../../protocol/noise/crypto.ts";
import { nodeAead, nodeDh } from "../../protocol/noise/node-crypto.ts";
import { finishInitiator, MAX_FRAME_BYTES, startInitiator, type Transport } from "../../protocol/noise/channel.ts";
import { encodeFrame, parseFrame, type Frame } from "../../protocol/frames.ts";
import { encodeLen, FrameReader } from "../../protocol/lenframe.ts";
import { AUTH_PREFIX, b64u, signedBytes } from "../../protocol/pair.ts";
import { PROTOCOL } from "../../protocol/version.ts";
import { DeviceKey } from "./fake-device.ts";
import { openDb } from "../src/db/db.ts";
import { loadOrCreateHubKey } from "../src/link/keys.ts";
import { C_PROTOCOL, Session } from "../src/link/session.ts";
import { RelayLink } from "../src/link/relay-link.ts";
import { NodeLink } from "../src/node-link.ts";

useCrypto({ aead: nodeAead, dh: nodeDh });

const until = async (cond: () => boolean, ms = 4000, what = "condition") => {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error(`timed out: ${what}`);
    await new Promise((r) => setTimeout(r, 15));
  }
};

type RawNodeClient = {
  sock: Socket;
  frames: Frame[];
  closed: Promise<void>;
  send(f: Frame): void;
  close(): void;
};

async function connectRawNode(sockPath: string): Promise<RawNodeClient> {
  const sock = createConnection(sockPath);
  await new Promise<void>((res, rej) => {
    sock.once("connect", () => res());
    sock.once("error", rej);
  });
  const reader = new FrameReader();
  const frames: Frame[] = [];
  sock.on("data", (chunk) => {
    for (const t of reader.push(chunk)) {
      const f = parseFrame(t);
      if (f) frames.push(f);
    }
  });
  const closed = new Promise<void>((res) => sock.once("close", () => res()));
  const send = (f: Frame) => { if (!sock.destroyed) sock.write(encodeLen(encodeFrame(f))); };
  send({
    t: "req",
    id: 1,
    method: "POST",
    path: "/node/v1/hello",
    body: { version: PROTOCOL.current, sha: "dev", os: process.platform, agents: [], capabilities: {}, quotas: {}, cwd: "/tmp" },
  });
  await until(() => frames.some((f) => f.t === "res" && f.id === 1 && f.status === 200), 3000, "hello res");
  return { sock, frames, closed, send, close: () => sock.destroy() };
}

test("NodeLink.#accept rejects in-flight pending requests before replacing socket on reconnect", async () => {
  const h = tempHome("nodelink-reconn");
  const link = new NodeLink("dev");
  const sockPath = await link.listen(h.node);
  let c1: RawNodeClient | undefined;
  let c2: RawNodeClient | undefined;
  try {
    c1 = await connectRawNode(sockPath);
    assert.equal(link.connected(), true);

    // Start two requests that c1 intentionally never answers.
    const pExec = link.exec({ cmd: "sleep 60", cwd: "/tmp" });
    const pRead = link.readFile("/tmp/fictional.txt");
    const rExec = assert.rejects(pExec, /本机节点断开了/);
    const rRead = assert.rejects(pRead, /本机节点断开了/);
    await until(() => c1!.frames.filter((f) => f.t === "req").length === 2, 2000, "two reqs arrived on c1");

    // A second connection arrives BEFORE c1 closes (simulating restart / rapid reconnect).
    c2 = await connectRawNode(sockPath);

    // Both in-flight requests from c1 must reject promptly instead of hanging forever.
    await Promise.all([rExec, rRead]);
    await c1.closed;

    // c2 remains healthy and serves new requests cleanly after c1's close event ran.
    assert.equal(link.connected(), true);
    const pAfter = link.readFile("/tmp/after.txt");
    await until(() => c2!.frames.some((f) => f.t === "req" && f.path === "/node/v1/fs/read"), 2000, "req on c2");
    const req = c2.frames.find((f) => f.t === "req" && f.path === "/node/v1/fs/read") as Extract<Frame, { t: "req" }>;
    c2.send({ t: "res", id: req.id, status: 200, body: { data_b64: Buffer.from("ok").toString("base64"), total: 2 } });
    const out = await pAfter;
    assert.equal(out.data.toString("utf8"), "ok");
  } finally {
    c1?.close();
    c2?.close();
    await link.close();
  }
});

test("NodeLink exec/readFile/writeFile enforce default and per-call timeouts and send cancel", async () => {
  const h = tempHome("nodelink-timeout");
  const link = new NodeLink("dev", { execTimeoutMs: 70, fsTimeoutMs: 70 });
  const sockPath = await link.listen(h.node);
  let c: RawNodeClient | undefined;
  try {
    c = await connectRawNode(sockPath);

    // Default constructor timeouts fire when caller omits timeoutMs.
    await assert.rejects(() => link.exec({ cmd: "sleep 30", cwd: "/tmp" }), /本机节点没回应/);
    await assert.rejects(() => link.readFile("/tmp/a.txt"), /本机节点没回应/);
    await assert.rejects(() => link.writeFile("/tmp/a.txt", Buffer.from("x")), /本机节点没回应/);

    // Explicit per-call timeout override also works.
    await assert.rejects(() => link.exec({ cmd: "sleep 30", cwd: "/tmp", timeoutMs: 40 }), /本机节点没回应/);

    await until(() => c!.frames.filter((f) => f.t === "cancel").length >= 4, 2000, "4 cancel frames sent");
    assert.equal(c.frames.filter((f) => f.t === "cancel").length, 4);
  } finally {
    c?.close();
    await link.close();
  }
});

function openAuthenticatedNodeSession(opts: {
  handle?: (req: Extract<Frame, { t: "req" }>) => Promise<{ status: number; body?: unknown }>;
} = {}) {
  const h = tempHome("session-liveness");
  const db = openDb(h.db);
  const hubKey = loadOrCreateHubKey(h.keys);
  const dev = new DeviceKey();
  db.run(
    "INSERT INTO devices(id, role, name, platform, public_key, created_at) VALUES (?, 'node', 'test-node', 'linux', ?, ?)",
    dev.id,
    Buffer.from(dev.pub),
    Date.now(),
  );

  const wireFromHub: Uint8Array[] = [];
  const closes: Array<{ code: number; reason: string }> = [];
  let endedCount = 0;
  let clientTransport: Transport | undefined;
  const clientFrames: Frame[] = [];

  const session = new Session({
    db,
    hubKey,
    ipMasked: "203.0.113.0/24",
    handle: async (req) => (opts.handle ? opts.handle(req) : { status: 200, body: {} }),
    send(msg) {
      wireFromHub.push(msg);
      if (clientTransport) {
        const bytes = clientTransport.open(msg);
        if (bytes) {
          const f = parseFrame(new TextDecoder().decode(bytes));
          if (f) clientFrames.push(f);
        }
      }
    },
    writable: () => true,
    close(code, reason) { closes.push({ code, reason }); },
    ended() { endedCount++; },
    onOpen() {},
    onPaired() {},
    onNewIp() {},
  });

  // Complete NK handshake + auth frame.
  const { hs, message: m1 } = startInitiator(hubKey.publicKey, { v: PROTOCOL.current, role: "node", purpose: "auth" });
  session.data(m1);
  assert.equal(wireFromHub.length, 1);
  const { transport, hello } = finishInitiator(hs, wireFromHub[0]!);
  clientTransport = transport;
  const sig = dev.sign(signedBytes(AUTH_PREFIX, transport.handshakeHash, Buffer.from(hello.challenge, "base64url")));
  for (const piece of transport.seal(new TextEncoder().encode(encodeFrame({ t: "auth", device_id: dev.id, sig })))) {
    session.data(piece);
  }
  assert.equal(session.state, "open");

  return {
    session,
    clientTransport,
    clientFrames,
    closes,
    get endedCount() { return endedCount; },
    sendFromClient(f: Frame) {
      for (const piece of clientTransport!.seal(new TextEncoder().encode(encodeFrame(f)))) session.data(piece);
    },
    cleanup() {
      session.gone();
      clientTransport?.destroy();
      db.close();
    },
  };
}

test("Session.send catches NoiseProtocolError on oversized frame and closes cleanly with C_PROTOCOL", async () => {
  const s = openAuthenticatedNodeSession();
  try {
    const huge = "a".repeat(MAX_FRAME_BYTES + 128);
    assert.doesNotThrow(() => {
      s.session.send({ t: "res", id: 9, status: 200, body: { huge } });
    });
    assert.equal(s.session.state, "closed");
    assert.deepEqual(s.closes, [{ code: C_PROTOCOL, reason: "protocol" }]);
    assert.equal(s.endedCount, 1);
  } finally {
    s.cleanup();
  }

  // Also verify via #serve: an oversized handler response does not throw an unhandled rejection.
  const s2 = openAuthenticatedNodeSession({
    handle: async () => ({ status: 200, body: { huge: "b".repeat(MAX_FRAME_BYTES + 128) } }),
  });
  try {
    s2.sendFromClient({ t: "req", id: 1, method: "POST", path: "/node/v1/test", body: {} });
    await until(() => s2.session.state === "closed", 2000, "session closed on oversized response");
    assert.deepEqual(s2.closes, [{ code: C_PROTOCOL, reason: "protocol" }]);
  } finally {
    s2.cleanup();
  }
});

test("Session.request sends { t: 'cancel', id } to node when timeoutMs expires", async () => {
  const s = openAuthenticatedNodeSession();
  try {
    await assert.rejects(
      () => s.session.request("POST", "/node/v1/exec", { cmd: "sleep 10" }, { timeoutMs: 50 }),
      /节点没回应/,
    );
    const req = s.clientFrames.find((f) => f.t === "req") as Extract<Frame, { t: "req" }> | undefined;
    assert.ok(req, "req frame arrived on node side");
    const cancel = s.clientFrames.find((f) => f.t === "cancel" && f.id === req.id);
    assert.ok(cancel, "cancel frame with matching id sent on timeout");
  } finally {
    s.cleanup();
  }
});

test("RelayLink keepalive ping watchdog terminates blackholed TCP socket and reconnects", async () => {
  const h = tempHome("relaylink-watchdog");
  const db = openDb(h.db);
  const hubKey = loadOrCreateHubKey(h.keys);
  const wss = new WebSocketServer({ host: "127.0.0.1", port: 0 });
  await new Promise<void>((res) => wss.once("listening", () => res()));
  const port = (wss.address() as { port: number }).port;

  let connections = 0;
  let pingsOnSecond = 0;
  const serverSockets: WebSocket[] = [];
  wss.on("connection", (ws) => {
    serverSockets.push(ws);
    connections++;
    if (connections === 1) {
      // Simulate a half-open TCP blackhole: stop reading so no pings are read and no pongs are sent.
      (ws as unknown as { _socket: { pause(): void } })._socket.pause();
    } else {
      ws.on("ping", () => { pingsOnSecond++; });
    }
  });

  const link = new RelayLink({
    db,
    hubKey,
    handle: async () => ({ status: 200 }),
    url: `ws://127.0.0.1:${port}/v1/hub`,
    token: "fake-token-watchdog-test",
    pingIntervalMs: 60,
    pongTimeoutMs: 60,
    backoffMs: [40],
  });

  try {
    link.start();
    await until(() => connections === 1 && link.connected, 3000, "first connection open");
    // Watchdog should detect blackhole (~120ms), terminate conn #1, and reconnect as conn #2.
    await until(() => connections >= 2 && link.connected, 3000, "reconnected after keepalive timeout");
    // Healthy second connection should stay up across multiple ping cycles.
    await until(() => pingsOnSecond >= 2, 3000, "healthy pings answered on conn #2");
    assert.equal(connections, 2, "healthy connection was not falsely terminated");
    assert.equal(link.connected, true);
  } finally {
    await link.close();
    for (const s of serverSockets) s.terminate();
    await new Promise<void>((res) => wss.close(() => res()));
    db.close();
  }
});
