// Regression tests for TLA+ Batch C (Issue #180):
// BUG-11A (sync watchdog timeout), BUG-11B (syncGen stale bootstrap guard),
// BUG-12A (sensitive write zeroing & fail-fast on disconnect),
// BUG-12B (same-liveGen rejection cleanup instead of stranding in queued).
import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { Thread } from "../../../protocol/api/entities.ts";
import type { BootstrapRes } from "../../../protocol/api/stream.ts";
import { encodeFrame, parseFrame, type Frame, type Req, type Res } from "../../../protocol/frames.ts";
import { generateNoiseKeyPair, respond, type Transport } from "../../../protocol/noise/channel.ts";
import { b64u } from "../../../protocol/pair.ts";
import { PROTOCOL } from "../../../protocol/version.ts";
import { Connection, type ConnState, type Pairing, type Signer, type SocketLike } from "../src/conn/machine.ts";
import { Writes, type WriteConn } from "../src/conn/writes.ts";
import { Store } from "../src/store/store.ts";

const LANE = "console:t:th_sm01";
const makeThread = (title: string): Thread => ({
  id: "th_sm01",
  lane: LANE,
  kind: "general",
  domain: "work",
  title,
  matter_id: null,
  task_id: null,
  status: "open",
  pinned: false,
  created_at: 100,
  last_item_at: 200,
});

const makeBoot = (seq: number, title: string): BootstrapRes => ({
  seq,
  threads: [makeThread(title)],
  runs: [],
  approvals: [],
  tasks: [],
  devices: [],
  timelines: {},
  ease: { on: false, since: null, day: null },
  reads: [],
});

const flushMicrotasks = async (rounds = 8): Promise<void> => {
  for (let i = 0; i < rounds; i++) {
    await Promise.resolve();
  }
};

const stateOf = (c: Connection): ConnState => c.state;

class FakeClock {
  nowMs = 1_000;
  #nextId = 1;
  #timers = new Map<number, { due: number; fn: () => void }>();

  now = (): number => this.nowMs;

  setTimeout = (fn: () => void, ms: number): number => {
    const id = this.#nextId++;
    this.#timers.set(id, { due: this.nowMs + Math.max(0, ms), fn });
    return id;
  };

  clearTimeout = (t: unknown): void => {
    if (typeof t === "number") this.#timers.delete(t);
  };

  activeCount(): number {
    return this.#timers.size;
  }

  async advance(ms: number): Promise<void> {
    const target = this.nowMs + ms;
    for (;;) {
      let nextId: number | null = null;
      let nextDue = Infinity;
      for (const [id, entry] of this.#timers) {
        if (entry.due <= target && entry.due < nextDue) {
          nextDue = entry.due;
          nextId = id;
        }
      }
      if (nextId === null) break;
      const entry = this.#timers.get(nextId)!;
      this.#timers.delete(nextId);
      this.nowMs = entry.due;
      entry.fn();
      await flushMicrotasks();
    }
    this.nowMs = target;
  }
}

interface SessionHarness {
  sock: SocketLike;
  reqs: Req[];
  sendFrame(f: Frame): void;
  respondReq(id: number, status: number, body?: unknown, seq?: number): void;
  closed: boolean;
}

function createNoiseHarness(onReq?: (session: SessionHarness, req: Req) => void) {
  const hubKey = generateNoiseKeyPair();
  const pairing: Pairing = {
    hub_pk: b64u(hubKey.publicKey),
    relay: "wss://relay.example.invalid/v1/peer",
    device_id: "0".repeat(64),
    role: "client",
  };
  const signer: Signer = {
    publicKey: async () => b64u(new Uint8Array(32).fill(7)),
    sign: async () => b64u(new Uint8Array(64).fill(9)),
  };
  const sessions: SessionHarness[] = [];

  const openSocket = (): SocketLike => {
    let transport: Transport | null = null;
    const reqs: Req[] = [];
    const session: SessionHarness = {
      sock: null as unknown as SocketLike,
      reqs,
      closed: false,
      sendFrame(f: Frame) {
        if (!transport || session.closed) return;
        const bytes = new TextEncoder().encode(encodeFrame(f));
        for (const piece of transport.seal(bytes)) {
          sock.onmessage?.({ data: piece });
        }
      },
      respondReq(id: number, status: number, body?: unknown, seq?: number) {
        session.sendFrame({
          t: "res",
          id,
          status,
          ...(body !== undefined ? { body } : {}),
          ...(seq !== undefined ? { seq } : {}),
        });
      },
    };

    const sock: SocketLike = {
      binaryType: "arraybuffer",
      send(data: Uint8Array) {
        if (session.closed) return;
        if (!transport) {
          const out = respond(hubKey, data, () => ({
            v: PROTOCOL.current,
            challenge: b64u(new Uint8Array(32).fill(3)),
            hub_time: 1_000,
          }));
          transport = out.transport;
          queueMicrotask(() => {
            if (!session.closed) sock.onmessage?.({ data: out.reply });
          });
          return;
        }
        const whole = transport.open(data);
        if (!whole) return;
        const frame = parseFrame(new TextDecoder("utf-8", { fatal: true }).decode(whole));
        if (!frame || frame.t !== "req") return;
        reqs.push(frame);
        onReq?.(session, frame);
      },
      close() {
        session.closed = true;
      },
      onopen: null,
      onmessage: null,
      onclose: null,
      onerror: null,
    };

    session.sock = sock;
    sessions.push(session);
    queueMicrotask(() => {
      if (!session.closed) sock.onopen?.();
    });
    return sock;
  };

  return { pairing, signer, openSocket, sessions };
}

type FakeSentReq = {
  method: Req["method"];
  path: string;
  body?: unknown;
  client_op_id?: string;
  resolve: (r: Res) => void;
  reject: (e: Error) => void;
};

class FakeWriteConn implements WriteConn {
  live = true;
  sent: FakeSentReq[] = [];
  #subs = new Set<(s: { s: string }) => void>();
  #id = 1;

  request(
    method: Req["method"],
    path: string,
    opts?: { query?: Record<string, string>; body?: unknown; client_op_id?: string },
  ): Promise<Res> {
    if (!this.live) return Promise.reject(new Error("offline"));
    return new Promise<Res>((resolve, reject) => {
      this.sent.push({
        method,
        path,
        body: opts?.body,
        client_op_id: opts?.client_op_id,
        resolve,
        reject,
      });
    });
  }

  subscribe(fn: (s: { s: string }) => void): () => void {
    this.#subs.add(fn);
    return () => this.#subs.delete(fn);
  }

  answer(index: number, status: number, body?: unknown, seq?: number): void {
    this.sent[index]!.resolve({
      t: "res",
      id: this.#id++,
      status,
      ...(body !== undefined ? { body } : {}),
      ...(seq !== undefined ? { seq } : {}),
    });
  }

  rejectOne(index: number, error: Error): void {
    this.sent[index]!.reject(error);
  }

  drop(): void {
    this.live = false;
    for (const s of this.#subs) s({ s: "retry" });
    for (const r of this.sent) r.reject(new Error("disconnected"));
  }

  reconnect(): void {
    this.live = true;
    for (const s of this.#subs) s({ s: "live" });
  }
}

describe("Client connection & offline writes state machine fixes (Issue #180)", () => {
  it("BUG-11A: stalled initial #sync times out via #syncTimer -> retry -> recovers to live", async () => {
    const clock = new FakeClock();
    const store = new Store();
    let stallFirstBootstrap = true;

    const harness = createNoiseHarness((session, req) => {
      if (req.path === "/api/v1/meta") {
        session.respondReq(req.id, 200, {
          hub_sha: "sha-demo-1",
          protocol: { current: PROTOCOL.current, min: PROTOCOL.min },
        });
        return;
      }
      if (req.path === "/api/v1/bootstrap") {
        if (stallFirstBootstrap) {
          stallFirstBootstrap = false;
          return; // simulate network blackhole during sync
        }
        session.respondReq(req.id, 200, makeBoot(10, "恢复后的线程"));
        return;
      }
      if (req.path === "/api/v1/stream") {
        session.respondReq(req.id, 200, { seq: 10, reset: false });
      }
    });

    const states: ConnState[] = [];
    const conn = new Connection({
      openSocket: harness.openSocket,
      signer: harness.signer,
      store,
      setTimeout: clock.setTimeout,
      clearTimeout: clock.clearTimeout,
      now: clock.now,
      setupTimeoutMs: 5_000,
      beatTimeoutMs: 0, // isolate #syncTimer cleanup assertion from the live beat watchdog
    });
    conn.subscribe((s) => states.push(s));

    conn.start({ pairing: harness.pairing });
    await flushMicrotasks();

    assert.equal(stateOf(conn).s, "sync");
    assert.equal(harness.sessions.length, 1);
    assert.equal(harness.sessions[0]!.reqs.at(-1)?.path, "/api/v1/bootstrap");

    // Advance just short of timeout: still syncing
    await clock.advance(4_999);
    assert.equal(stateOf(conn).s, "sync");

    // Cross sync timeout -> enters retry with "sync timeout" and closes stalled socket
    await clock.advance(1);
    const retryState = stateOf(conn);
    assert.equal(retryState.s, "retry");
    assert.equal(retryState.why, "sync timeout");
    assert.equal(harness.sessions[0]!.closed, true);

    // Backoff expires -> reconnects and reaches live
    await clock.advance(1_500);
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "live");
    assert.equal(harness.sessions.length, 2);
    assert.equal(store.seq, 10);
    assert.equal(store.get("thread", "th_sm01")?.data.title, "恢复后的线程");

    // Once live, #syncTimer must be cleared (advancing well past timeout keeps connection live)
    assert.equal(clock.activeCount(), 0);
    await clock.advance(60_000);
    assert.equal(stateOf(conn).s, "live");
    assert.ok(states.some((s) => s.s === "retry" && s.why === "sync timeout"));
    conn.stop();
  });

  it("BUG-11A: stalled resync after reset frame or StreamRes.reset also times out to retry", async () => {
    const clock = new FakeClock();
    const store = new Store();
    let bootstrapCount = 0;

    const harness = createNoiseHarness((session, req) => {
      if (req.path === "/api/v1/meta") {
        session.respondReq(req.id, 200, {
          hub_sha: "sha-demo-2",
          protocol: { current: PROTOCOL.current, min: PROTOCOL.min },
        });
        return;
      }
      if (req.path === "/api/v1/bootstrap") {
        bootstrapCount++;
        if (bootstrapCount === 1) {
          session.respondReq(req.id, 200, makeBoot(5, "初始线程"));
        }
        // 2nd bootstrap (after reset frame) is intentionally blackholed
        return;
      }
      if (req.path === "/api/v1/stream") {
        session.respondReq(req.id, 200, { seq: 10, reset: false });
      }
    });

    const conn = new Connection({
      openSocket: harness.openSocket,
      signer: harness.signer,
      store,
      setTimeout: clock.setTimeout,
      clearTimeout: clock.clearTimeout,
      now: clock.now,
      setupTimeoutMs: 4_000,
      beatTimeoutMs: 0, // isolate #syncTimer assertion from the live beat watchdog
    });

    conn.start({ pairing: harness.pairing });
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "live");
    assert.equal(clock.activeCount(), 0);

    // Hub pushes reset frame while live -> enters sync and arms #syncTimer
    harness.sessions[0]!.sendFrame({ t: "reset" });
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "sync");
    assert.equal(bootstrapCount, 2);

    // Resync hangs -> #syncTimer fires and transitions to retry
    await clock.advance(4_000);
    const retryState = stateOf(conn);
    assert.equal(retryState.s, "retry");
    assert.equal(retryState.why, "sync timeout");
    conn.stop();
  });

  it("BUG-11A: StreamRes { reset: true } with blackholed reset frame keeps #syncTimer armed and times out to retry", async () => {
    const clock = new FakeClock();
    const store = new Store();

    const harness = createNoiseHarness((session, req) => {
      if (req.path === "/api/v1/meta") {
        session.respondReq(req.id, 200, {
          hub_sha: "sha-demo-2b",
          protocol: { current: PROTOCOL.current, min: PROTOCOL.min },
        });
        return;
      }
      if (req.path === "/api/v1/bootstrap") {
        session.respondReq(req.id, 200, makeBoot(5, "需要重置"));
        return;
      }
      if (req.path === "/api/v1/stream") {
        session.respondReq(req.id, 200, { seq: 5, reset: true });
        // intentionally never send the subsequent { t: "reset" } frame
      }
    });

    const conn = new Connection({
      openSocket: harness.openSocket,
      signer: harness.signer,
      store,
      setTimeout: clock.setTimeout,
      clearTimeout: clock.clearTimeout,
      now: clock.now,
      setupTimeoutMs: 3_000,
    });

    conn.start({ pairing: harness.pairing });
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "sync");

    await clock.advance(3_000);
    const retryState = stateOf(conn);
    assert.equal(retryState.s, "retry");
    assert.equal(retryState.why, "sync timeout");
    conn.stop();
  });

  it("BUG-11B: concurrent reset during sync drops stale bootstrap response and never regresses live store", async () => {
    const clock = new FakeClock();
    const store = new Store();
    const bootstrapReqs: Req[] = [];
    const streamReqs: Req[] = [];

    const harness = createNoiseHarness((session, req) => {
      if (req.path === "/api/v1/meta") {
        session.respondReq(req.id, 200, {
          hub_sha: "sha-demo-3",
          protocol: { current: PROTOCOL.current, min: PROTOCOL.min },
        });
        return;
      }
      if (req.path === "/api/v1/bootstrap") {
        bootstrapReqs.push(req);
        return; // controlled manually below
      }
      if (req.path === "/api/v1/stream") {
        streamReqs.push(req);
        session.respondReq(req.id, 200, { seq: 20, reset: false });
      }
    });

    const conn = new Connection({
      openSocket: harness.openSocket,
      signer: harness.signer,
      store,
      setTimeout: clock.setTimeout,
      clearTimeout: clock.clearTimeout,
      now: clock.now,
      setupTimeoutMs: 10_000,
    });

    conn.start({ pairing: harness.pairing });
    await flushMicrotasks();

    assert.equal(stateOf(conn).s, "sync");
    assert.equal(bootstrapReqs.length, 1);
    const sync1BootstrapId = bootstrapReqs[0]!.id;

    // While sync1 bootstrap is still in flight, hub emits reset -> starts sync2 with bumped #syncGen
    const session = harness.sessions[0]!;
    session.sendFrame({ t: "reset" });
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "sync");
    assert.equal(bootstrapReqs.length, 2);
    const sync2BootstrapId = bootstrapReqs[1]!.id;

    // Sync2 finishes first with fresher seq=20 and enters live
    session.respondReq(sync2BootstrapId, 200, makeBoot(20, "最新状态"));
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "live");
    assert.equal(store.seq, 20);
    assert.equal(store.get("thread", "th_sm01")?.data.title, "最新状态");
    assert.equal(streamReqs.length, 1);

    // Late stale response from Sync1 arrives (seq=1, old title) -> MUST be ignored by #syncGen guard
    session.respondReq(sync1BootstrapId, 200, makeBoot(1, "过期旧状态"));
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "live");
    assert.equal(store.seq, 20);
    assert.equal(store.get("thread", "th_sm01")?.data.title, "最新状态");
    assert.equal(streamReqs.length, 1, "stale sync1 must not issue a second /api/v1/stream");

    // Also verify a stale non-200 error from an older sync after another reset cannot fail the active sync
    session.sendFrame({ t: "reset" });
    await flushMicrotasks();
    assert.equal(bootstrapReqs.length, 3);
    const sync3BootstrapId = bootstrapReqs[2]!.id;

    session.sendFrame({ t: "reset" });
    await flushMicrotasks();
    assert.equal(bootstrapReqs.length, 4);
    const sync4BootstrapId = bootstrapReqs[3]!.id;

    // Sync3 returns 500 after Sync4 already superseded it -> must be discarded, not call #fail
    session.respondReq(sync3BootstrapId, 500, { error: "stale error" });
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "sync");

    session.respondReq(sync4BootstrapId, 200, makeBoot(30, "第四代状态"));
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "live");
    assert.equal(store.seq, 30);
    assert.equal(store.get("thread", "th_sm01")?.data.title, "第四代状态");
    conn.stop();
  });

  it("BUG-12A: sensitive write zeroes body and fails immediately on disconnect, never re-queues or resends on reconnect", async () => {
    const store = new Store();
    store.bootstrap(makeBoot(10, "旧标题"));
    const conn = new FakeWriteConn();
    let seq = 0;
    const writes = new Writes({ conn, store, newId: () => `op_secret_00000${++seq}` });

    // 1) Normal mid-flight disconnect
    const p1 = writes.write({
      method: "PUT",
      path: "/api/v1/secrets/DEMO_TOKEN",
      body: { value: "fictional-secret-never-keep" },
      target: "secret:DEMO_TOKEN",
      sensitive: true,
    });
    assert.equal(conn.sent.length, 1);
    const id1 = conn.sent[0]!.client_op_id!;
    assert.equal(writes.op(id1)?.state, "sent");

    conn.drop();
    const res1 = await p1;
    assert.deepEqual(res1, { ok: false, status: 0, error: "disconnected", op: id1 });

    const op1 = writes.op(id1);
    assert.equal(op1?.state, "failed");
    assert.equal(op1?.error, "disconnected");
    assert.equal(op1?.body, null);
    assert.equal(JSON.stringify(op1).includes("fictional-secret-never-keep"), false);
    assert.equal(writes.busy("secret:DEMO_TOKEN"), undefined);
    assert.equal(writes.refusal("secret:DEMO_TOKEN")?.id, id1);

    // Reconnect must NOT resend the sensitive write
    conn.reconnect();
    await flushMicrotasks();
    assert.equal(conn.sent.length, 1);
    assert.equal(writes.op(id1)?.state, "failed");

    // 2) Synchronous drop + immediate reconnect before rejection microtask runs
    const p2 = writes.write({
      method: "PUT",
      path: "/api/v1/secrets/DEMO_TOKEN_2",
      body: { value: "fictional-secret-sync-drop" },
      target: "secret:DEMO_TOKEN_2",
      sensitive: true,
    });
    assert.equal(conn.sent.length, 2);
    const id2 = conn.sent[1]!.client_op_id!;
    conn.drop();
    conn.reconnect();
    const res2 = await p2;
    assert.deepEqual(res2, { ok: false, status: 0, error: "disconnected", op: id2 });
    assert.equal(writes.op(id2)?.state, "failed");
    assert.equal(writes.op(id2)?.body, null);
    assert.equal(JSON.stringify(writes.op(id2)).includes("fictional-secret-sync-drop"), false);
    assert.equal(conn.sent.length, 2, "sensitive write must never auto-resend even on instant reconnect");
  });

  it("BUG-12B: request() rejection while live on same liveGen fails cleanly, drops optimistic overlay, and settles Promise", async () => {
    const store = new Store();
    store.bootstrap(makeBoot(10, "原标题"));
    const conn = new FakeWriteConn();
    const writes = new Writes({ conn, store, newId: () => "op_samegen_00001" });

    const p = writes.write({
      method: "PATCH",
      path: "/api/v1/threads/th_sm01",
      body: { title: "乐观修改标题" },
      target: "thread:th_sm01",
      patches: () => [
        {
          entity: "thread",
          id: "th_sm01",
          fn: (base) => ({ ...(base as Thread), title: "乐观修改标题" }),
        },
      ],
    });

    assert.equal(conn.sent.length, 1);
    assert.equal(writes.op("op_samegen_00001")?.state, "sent");
    assert.equal(store.hasOverlay("op_samegen_00001"), true);
    assert.equal(store.get("thread", "th_sm01")?.data.title, "乐观修改标题");

    // Connection stays live on the same liveGen, but request rejects (e.g. local send / framing error)
    conn.rejectOne(0, new Error("frame too large"));

    const res = await p;
    assert.deepEqual(res, { ok: false, status: 0, error: "frame too large", op: "op_samegen_00001" });
    assert.equal(writes.op("op_samegen_00001")?.state, "failed");
    assert.equal(writes.op("op_samegen_00001")?.error, "frame too large");
    assert.equal(store.hasOverlay("op_samegen_00001"), false, "optimistic overlay must be rolled back");
    assert.equal(store.get("thread", "th_sm01")?.data.title, "原标题");
    assert.equal(writes.busy("thread:th_sm01"), undefined);
    assert.equal(writes.refusal("thread:th_sm01")?.state, "failed");

    // A later disconnect + reconnect must not resurrect or resend this failed op
    conn.drop();
    conn.reconnect();
    await flushMicrotasks();
    assert.equal(conn.sent.length, 1);
  });
});
