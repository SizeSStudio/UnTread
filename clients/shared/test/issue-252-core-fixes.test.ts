// Regression tests for Issue #252 (clients/shared core hardening):
// 1. Store.ev settling liveness on early-return / skipped paths + atomic bootstrap swap
// 2. Connection live beat watchdog (beatTimeoutMs), per-request timeout (requestTimeoutMs), reset double-buffer
// 3. Writes.#flushQueue per-target serialization while allowing independent targets concurrently
// 4. actions.markRead monotonic overlay & sendMessage/steerTask clock-skew clamp
// 5. runtime.ts isBooted / subscribeBooted cold-start gating
// 6. w5/actions.ts optimistic patches (patchPerson, actRelation, dismiss outlook) & v0.27 Writes helpers
// 7. render/links.ts looksLikeAddress & hostOf phishing checks for host:port, host?query, host#frag
import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { Item, Outlook, Thread } from "../../../protocol/api/entities.ts";
import type { Person, Relation } from "../../../protocol/api/ledgers.ts";
import type { BootstrapRes } from "../../../protocol/api/stream.ts";
import { encodeFrame, parseFrame, type Frame, type Req, type Res } from "../../../protocol/frames.ts";
import { generateNoiseKeyPair, respond, type Transport } from "../../../protocol/noise/channel.ts";
import { b64u } from "../../../protocol/pair.ts";
import { PROTOCOL } from "../../../protocol/version.ts";
import { makeActions, taskLane } from "../src/conn/actions.ts";
import { Connection, type ConnState, type Pairing, type Signer, type SocketLike } from "../src/conn/machine.ts";
import { createClientRuntime } from "../src/conn/runtime.ts";
import { routeOf, Writes, type WriteConn } from "../src/conn/writes.ts";
import type { DeviceApi } from "../src/device/types.ts";
import { classifyLink } from "../src/render/links.ts";
import { Store } from "../src/store/store.ts";
import { makeW5Actions } from "../src/w5/actions.ts";

const LANE = "console:t:th_252";
const makeThread = (title: string): Thread => ({
  id: "th_252",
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

const makeEmptyBoot = (seq: number): BootstrapRes => ({
  seq,
  threads: [],
  runs: [],
  approvals: [],
  tasks: [],
  devices: [],
  timelines: {},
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
  closeFromPeer(code?: number, reason?: string): void;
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
      closeFromPeer(code = 1006, reason = "dropped") {
        session.closed = true;
        sock.onclose?.({ code, reason });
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

describe("Issue #252 — 1. Store.ev settling liveness & atomic bootstrap", () => {
  it("settles confirmed Writes when Store.ev advances seq on unknown entity, held.seq>=e.seq, absent delete, or Zod skip", async () => {
    const store = new Store();
    store.bootstrap(makeBoot(10, "初始"));
    const conn = new FakeWriteConn();
    let seqId = 0;
    const writes = new Writes({ conn, store, newId: () => `op_live_0000000${++seqId}` });
    const actions = makeActions(writes, store, () => "dev_self", () => 1_000);

    // a) Unknown entity early-return at seq=12
    const p1 = actions.setEase(true);
    conn.answer(0, 200, { ease: { on: true, since: 1000, day: 1 } }, 12);
    await flushMicrotasks();
    assert.equal(writes.busy("ease")?.state, "settling");
    const vSeq0 = store.version("seq");
    store.ev({ t: "ev", seq: 12, ts: 1000, entity: "future_unknown_entity", id: "u1", op: "upsert", data: {} });
    assert.equal(store.version("seq"), vSeq0 + 1);
    assert.equal((await p1).ok, true);
    assert.equal(writes.busy("ease"), undefined);

    // b) held.seq >= e.seq early-return (row pre-loaded at seq=14 while store.seq is 12)
    store.current("ease", { on: false, since: null, day: null }, 14);
    assert.equal(store.seq, 12);
    const p2 = actions.setEase(false);
    conn.answer(1, 200, { ease: { on: false, since: null, day: null } }, 14);
    await flushMicrotasks();
    assert.equal(writes.busy("ease")?.state, "settling");
    store.ev({ t: "ev", seq: 14, ts: 1001, entity: "ease", id: "ease", op: "upsert", data: { on: false, since: null, day: null } });
    assert.equal((await p2).ok, true);
    assert.equal(writes.busy("ease"), undefined);

    // c) delete of absent row at seq=16
    const p3 = actions.setEase(true);
    conn.answer(2, 200, { ease: { on: true, since: 1002, day: 1 } }, 16);
    await flushMicrotasks();
    store.ev({ t: "ev", seq: 16, ts: 1002, entity: "thread", id: "does_not_exist", op: "delete" });
    assert.equal((await p3).ok, true);

    // d) Zod safeParse skip at seq=18
    const p4 = actions.setEase(false);
    conn.answer(3, 200, { ease: { on: false, since: null, day: null } }, 18);
    await flushMicrotasks();
    store.ev({ t: "ev", seq: 18, ts: 1003, entity: "input", id: "bad_row", op: "upsert", data: { id: "bad_row", text: 12345 } });
    assert.equal(store.get("input", "bad_row"), undefined);
    assert.equal((await p4).ok, true);

    // e) Empty bootstrap still flushes "seq" and settles confirmed write at seq=25
    const p5 = actions.setEase(true);
    conn.answer(4, 200, { ease: { on: true, since: 1004, day: 1 } }, 25);
    await flushMicrotasks();
    store.bootstrap(makeEmptyBoot(25));
    assert.equal((await p5).ok, true);
  });

  it("store.bootstrap replaces rows atomically in a single flush without intermediate empty snapshot", () => {
    const store = new Store();
    store.bootstrap(makeBoot(5, "第一版"));
    const observed: Array<{ loaded: boolean; titles: Array<string | null>; seq: number }> = [];
    const unsub = store.subscribe(() => {
      observed.push({
        loaded: store.loaded,
        titles: store.list("thread").map((r) => r.data.title),
        seq: store.seq,
      });
    });

    store.bootstrap(makeBoot(15, "第二版"));
    unsub();

    assert.deepEqual(observed, [{ loaded: true, titles: ["第二版"], seq: 15 }]);
  });
});

describe("Issue #252 — 2. Connection beat watchdog, request timeout & reset double-buffer", () => {
  it("live beat watchdog triggers #fail('beat timeout') after default 35s silence, resets on inbound frames, and reconnects", async () => {
    const clock = new FakeClock();
    const store = new Store();
    const harness = createNoiseHarness((session, req) => {
      if (req.path === "/api/v1/meta") {
        session.respondReq(req.id, 200, { hub_sha: "sha-beat", protocol: { current: PROTOCOL.current, min: PROTOCOL.min } });
      } else if (req.path === "/api/v1/bootstrap") {
        session.respondReq(req.id, 200, makeBoot(10, "心跳测试"));
      } else if (req.path === "/api/v1/stream") {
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
    });
    conn.subscribe((s) => states.push(s));

    conn.start({ pairing: harness.pairing });
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "live");
    assert.equal(clock.activeCount(), 1, "beat watchdog armed while live");

    // Receiving a beat before 35s resets the watchdog
    await clock.advance(25_000);
    assert.equal(stateOf(conn).s, "live");
    harness.sessions[0]!.sendFrame({ t: "beat", seq: 11 });
    await flushMicrotasks();

    // Another 25s later: still live because beat refreshed the 35s window
    await clock.advance(25_000);
    assert.equal(stateOf(conn).s, "live");
    // Any inbound frame (e.g. ev) also refreshes the watchdog
    harness.sessions[0]!.sendFrame({
      t: "ev",
      seq: 12,
      ts: 1_200,
      entity: "thread",
      id: "th_252",
      op: "upsert",
      data: makeThread("续期后的标题"),
    });
    await flushMicrotasks();

    // 34_999ms of silence: still live
    await clock.advance(34_999);
    assert.equal(stateOf(conn).s, "live");

    // 1ms more crosses 35_000ms default beatTimeoutMs -> fails with "beat timeout" and closes half-open socket
    await clock.advance(1);
    const retryState = stateOf(conn);
    assert.equal(retryState.s, "retry");
    if (retryState.s === "retry") assert.equal(retryState.why, "beat timeout");
    assert.equal(harness.sessions[0]!.closed, true);

    // Backoff expires -> reconnects and returns to live
    await clock.advance(1_500);
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "live");
    assert.equal(harness.sessions.length, 2);

    conn.stop();
    assert.equal(clock.activeCount(), 0, "stop() clears beat watchdog");
    assert.ok(states.some((s) => s.s === "retry" && s.why === "beat timeout"));
  });

  it("per-request timeout rejects hung requests cleanly, respects per-call override, and does not cut short setup/sync", async () => {
    const clock = new FakeClock();
    const store = new Store();
    const bootstrapReqs: Array<{ session: SessionHarness; id: number }> = [];
    const hungReqs: Array<{ session: SessionHarness; req: Req }> = [];

    const harness = createNoiseHarness((session, req) => {
      if (req.path === "/api/v1/meta") {
        session.respondReq(req.id, 200, { hub_sha: "sha-req", protocol: { current: PROTOCOL.current, min: PROTOCOL.min } });
      } else if (req.path === "/api/v1/bootstrap") {
        bootstrapReqs.push({ session, id: req.id }); // reply slowly after requestTimeoutMs to prove sync uses setupTimeoutMs
      } else if (req.path === "/api/v1/stream") {
        session.respondReq(req.id, 200, { seq: 10, reset: false });
      } else if (req.path === "/api/v1/fast") {
        session.respondReq(req.id, 200, { ok: true });
      } else {
        hungReqs.push({ session, req });
      }
    });

    const conn = new Connection({
      openSocket: harness.openSocket,
      signer: harness.signer,
      store,
      setTimeout: clock.setTimeout,
      clearTimeout: clock.clearTimeout,
      now: clock.now,
      setupTimeoutMs: 20_000,
      beatTimeoutMs: 0,
      requestTimeoutMs: 5_000,
    });

    conn.start({ pairing: harness.pairing });
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "sync");
    assert.equal(bootstrapReqs.length, 1);

    // Advance 8s (> requestTimeoutMs=5s, < setupTimeoutMs=20s): bootstrap must NOT be prematurely killed
    await clock.advance(8_000);
    assert.equal(stateOf(conn).s, "sync");
    bootstrapReqs[0]!.session.respondReq(bootstrapReqs[0]!.id, 200, makeBoot(10, "慢首屏"));
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "live");
    assert.equal(clock.activeCount(), 0);

    // 1) Normal answered request clears its timeout timer
    const okRes = await conn.request("GET", "/api/v1/fast");
    assert.equal(okRes.status, 200);
    assert.equal(clock.activeCount(), 0);

    // 2) Hung request rejects at requestTimeoutMs=5_000 while keeping connection live
    const pHung = conn.request("GET", "/api/v1/hung");
    assert.equal(clock.activeCount(), 1);
    await clock.advance(4_999);
    assert.equal(clock.activeCount(), 1);
    const errPromise = pHung.then(
      () => null,
      (e: Error) => e,
    );
    await clock.advance(1);
    const err = await errPromise;
    assert.ok(err instanceof Error);
    assert.match(err.message, /request timeout/);
    assert.equal(stateOf(conn).s, "live", "single slow request timeout does not drop a healthy connection");
    assert.equal(clock.activeCount(), 0);

    // 3) Per-call timeoutMs override (timeoutMs: 1_500 and timeoutMs: 0)
    const pShort = conn.request("GET", "/api/v1/short", { timeoutMs: 1_500 }).then(
      () => null,
      (e: Error) => e,
    );
    const pNoTimeout = conn.request("GET", "/api/v1/never-times-out", { timeoutMs: 0 });
    await clock.advance(1_500);
    const shortErr = await pShort;
    assert.ok(shortErr instanceof Error);
    assert.match(shortErr.message, /request timeout/);

    // pNoTimeout is still pending after 60s and clears cleanly on drop/answer
    await clock.advance(60_000);
    const lastHung = hungReqs.at(-1)!;
    assert.equal(lastHung.req.path, "/api/v1/never-times-out");
    lastHung.session.respondReq(lastHung.req.id, 200, { waited: true });
    const longRes = await pNoTimeout;
    assert.equal(longRes.status, 200);
    assert.equal(clock.activeCount(), 0);

    conn.stop();
  });

  it("reset frame double-buffers: keeps rows visible until fresh bootstrap swaps atomically, and re-bootstraps if dropped mid-resync", async () => {
    const clock = new FakeClock();
    const store = new Store();
    const bootReqs: Array<{ session: SessionHarness; req: Req }> = [];

    const harness = createNoiseHarness((session, req) => {
      if (req.path === "/api/v1/meta") {
        session.respondReq(req.id, 200, { hub_sha: "sha-reset", protocol: { current: PROTOCOL.current, min: PROTOCOL.min } });
      } else if (req.path === "/api/v1/bootstrap") {
        bootReqs.push({ session, req });
      } else if (req.path === "/api/v1/stream") {
        session.respondReq(req.id, 200, { seq: store.seq, reset: false });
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
      beatTimeoutMs: 0,
    });

    conn.start({ pairing: harness.pairing });
    await flushMicrotasks();
    assert.equal(bootReqs.length, 1);
    bootReqs[0]!.session.respondReq(bootReqs[0]!.req.id, 200, makeBoot(10, "旧内容"));
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "live");
    assert.equal(store.loaded, true);
    assert.equal(store.get("thread", "th_252")?.data.title, "旧内容");

    const snapshots: Array<{ loaded: boolean; count: number; title: string | undefined }> = [];
    const unsub = store.subscribe(() => {
      snapshots.push({
        loaded: store.loaded,
        count: store.list("thread").length,
        title: store.get("thread", "th_252")?.data.title ?? undefined,
      });
    });

    // 1) Hub sends reset frame: old rows MUST stay visible while new bootstrap is in flight
    harness.sessions[0]!.sendFrame({ t: "reset" });
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "sync");
    assert.equal(bootReqs.length, 2);
    assert.equal(store.loaded, true, "loaded stays true during double-buffered resync");
    assert.equal(store.get("thread", "th_252")?.data.title, "旧内容", "old rows stay visible until bootstrap arrives");
    assert.equal(snapshots.length, 0, "no empty store flush emitted on reset frame");

    // 2) Socket drops BEFORE bootstrap #2 responds -> old rows STILL visible, and reconnect MUST bootstrap again
    harness.sessions[0]!.closeFromPeer(1006, "mid-resync-drop");
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "retry");
    assert.equal(store.get("thread", "th_252")?.data.title, "旧内容");

    await clock.advance(1_500);
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "sync");
    assert.equal(bootReqs.length, 3, "reconnect after interrupted reset must still issue /api/v1/bootstrap");
    assert.equal(store.get("thread", "th_252")?.data.title, "旧内容");

    // 3) Bootstrap #3 arrives -> atomic swap to new title with zero empty snapshots ever observed
    bootReqs[2]!.session.respondReq(bootReqs[2]!.req.id, 200, makeBoot(25, "原子替换新内容"));
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "live");
    assert.equal(store.seq, 25);
    assert.equal(store.get("thread", "th_252")?.data.title, "原子替换新内容");
    assert.deepEqual(snapshots, [{ loaded: true, count: 1, title: "原子替换新内容" }]);

    unsub();
    conn.stop();
  });
});

describe("Issue #252 — 3. Writes.#flushQueue per-target serialization", () => {
  it("serializes queued writes sharing a non-null target while flushing independent and null targets concurrently", async () => {
    const store = new Store();
    store.bootstrap(makeBoot(10, "原标题"));
    const conn = new FakeWriteConn();
    conn.live = false;
    let n = 0;
    const writes = new Writes({ conn, store, newId: () => `op_ser_0000000${++n}` });

    // Enqueue 3 writes on target thread:th_252, 1 on approval:ap_1, and 2 with target: null
    const p1 = writes.write({ method: "PATCH", path: "/api/v1/threads/th_252", body: { title: "第一改" }, target: "thread:th_252" });
    const p2 = writes.write({ method: "PATCH", path: "/api/v1/threads/th_252", body: { title: "第二改" }, target: "thread:th_252" });
    const p3 = writes.write({ method: "PATCH", path: "/api/v1/threads/th_252", body: { title: "第三改" }, target: "thread:th_252" });
    const pOther = writes.write({ method: "POST", path: "/api/v1/approvals/ap_1/snooze", body: { until: "tonight" }, target: "approval:ap_1" });
    const pNull1 = writes.write({ method: "PUT", path: "/api/v1/ease", body: { on: true }, target: null });
    const pNull2 = writes.write({ method: "PUT", path: "/api/v1/ease", body: { on: false }, target: null });
    assert.equal(conn.sent.length, 0);

    // Reconnect: only p1 for thread:th_252 goes out, while pOther + pNull1 + pNull2 flush concurrently
    conn.reconnect();
    assert.equal(conn.sent.length, 4);
    assert.deepEqual(
      conn.sent.map((r) => r.client_op_id),
      ["op_ser_00000001", "op_ser_00000004", "op_ser_00000005", "op_ser_00000006"],
    );
    assert.equal(writes.op("op_ser_00000001")?.state, "sent");
    assert.equal(writes.op("op_ser_00000002")?.state, "queued");
    assert.equal(writes.op("op_ser_00000003")?.state, "queued");

    // A live write issued on thread:th_252 while op2/op3 are queued must wait behind them
    const p4 = writes.write({ method: "PATCH", path: "/api/v1/threads/th_252", body: { title: "第四改" }, target: "thread:th_252" });
    assert.equal(conn.sent.length, 4);
    assert.equal(writes.op("op_ser_00000007")?.state, "queued");

    // Answering p1 (200) immediately dispatches p2 (and still holds p3, p4)
    conn.answer(0, 200, { thread: makeThread("第一改") }, 11);
    await flushMicrotasks();
    assert.equal(conn.sent.length, 5);
    assert.equal(conn.sent[4]!.client_op_id, "op_ser_00000002");
    assert.equal(writes.op("op_ser_00000003")?.state, "queued");

    // Refusing p2 (409) immediately dispatches p3
    conn.answer(4, 409, { error: "conflict", thread: makeThread("第一改") }, 12);
    await flushMicrotasks();
    assert.equal((await p2).ok, false);
    assert.equal(conn.sent.length, 6);
    assert.equal(conn.sent[5]!.client_op_id, "op_ser_00000003");

    // Same-liveGen local error on p3 immediately dispatches p4
    conn.rejectOne(5, new Error("request timeout"));
    await flushMicrotasks();
    assert.equal((await p3).ok, false);
    assert.equal(conn.sent.length, 7);
    assert.equal(conn.sent[6]!.client_op_id, "op_ser_00000007");

    // Finish remaining writes cleanly
    conn.answer(1, 200, {}, 13);
    conn.answer(2, 200, {}, 14);
    conn.answer(3, 200, {}, 15);
    conn.answer(6, 200, { thread: makeThread("第四改") }, 16);
    store.beat(16);
    const results = await Promise.all([p1, pOther, pNull1, pNull2, p4]);
    for (const r of results) assert.equal(r.ok, true);
  });

  it("serializes same-target ops in FIFO order even across synchronous drop + immediate reconnect", async () => {
    const store = new Store();
    store.bootstrap(makeBoot(10, "瞬断重连"));
    const conn = new FakeWriteConn();
    let n = 0;
    const writes = new Writes({ conn, store, newId: () => `op_syncser_0000${++n}` });

    const p1 = writes.write({ method: "PATCH", path: "/api/v1/threads/th_252", body: { title: "甲" }, target: "thread:th_252" });
    const p2 = writes.write({ method: "PATCH", path: "/api/v1/threads/th_252", body: { title: "乙" }, target: "thread:th_252" });
    assert.equal(conn.sent.length, 2);

    // Synchronous drop + reconnect before rejection microtasks execute
    conn.drop();
    conn.reconnect();
    await flushMicrotasks();

    // Only op1 should be re-sent immediately; op2 must stay queued behind op1
    assert.equal(conn.sent.length, 3);
    assert.equal(conn.sent[2]!.client_op_id, "op_syncser_00001");
    assert.equal(writes.op("op_syncser_00001")?.state, "sent");
    assert.equal(writes.op("op_syncser_00002")?.state, "queued");

    conn.answer(2, 200, { thread: makeThread("甲") }, 11);
    await flushMicrotasks();
    assert.equal(conn.sent.length, 4);
    assert.equal(conn.sent[3]!.client_op_id, "op_syncser_00002");

    conn.answer(3, 200, { thread: makeThread("乙") }, 12);
    store.beat(12);
    assert.equal((await p1).ok, true);
    assert.equal((await p2).ok, true);
  });
});

describe("Issue #252 — 4. actions.markRead monotonicity & sendMessage/steerTask clock-skew clamp", () => {
  it("markRead optimistic overlay never regresses a fresher remote read watermark", async () => {
    const store = new Store();
    store.bootstrap(makeBoot(10, "已读测试"));
    const conn = new FakeWriteConn();
    let n = 0;
    const writes = new Writes({ conn, store, newId: () => `op_read_0000000${++n}` });
    const actions = makeActions(writes, store, () => "dev_self", () => 1_000);

    // Local device marks read up to 500
    const p1 = actions.markRead("thread", "th_252", 500);
    assert.ok(p1);
    assert.equal(store.get("read", "thread:th_252")?.data.upto_ts, 500);

    // Before p1 settles, another device's fresher read watermark (800) arrives on the stream
    store.ev({
      t: "ev",
      seq: 11,
      ts: 1_200,
      entity: "read",
      id: "thread:th_252",
      op: "upsert",
      data: { ref: "thread:th_252", upto_ts: 800, read_at: 1_200, via: "device:other" },
    });

    // Optimistic overlay for 500 MUST NOT clobber 800 back down to 500
    assert.equal(store.get("read", "thread:th_252")?.data.upto_ts, 800);
    assert.equal(store.get("read", "thread:th_252")?.data.via, "device:other");

    conn.answer(0, 200, { read: { ref: "thread:th_252", upto_ts: 800, read_at: 1_200, via: "device:other" } }, 12);
    store.beat(12);
    assert.equal((await p1).ok, true);
    assert.equal(store.get("read", "thread:th_252")?.data.upto_ts, 800);

    // Also: markRead without upto_ts must not clobber a remote numeric upto_ts to null
    const p2 = actions.markRead("approval", "ap_9");
    assert.ok(p2);
    assert.equal(store.get("read", "approval:ap_9")?.data.upto_ts, null);
    store.ev({
      t: "ev",
      seq: 13,
      ts: 1_300,
      entity: "read",
      id: "approval:ap_9",
      op: "upsert",
      data: { ref: "approval:ap_9", upto_ts: 999, read_at: 1_300, via: "device:other" },
    });
    assert.equal(store.get("read", "approval:ap_9")?.data.upto_ts, 999);
    conn.answer(1, 200, {}, 14);
    store.beat(14);
    assert.equal((await p2).ok, true);
  });

  it("sendMessage and steerTask clamp optimistic Input.ts above latest timeline ts when client clock lags Hub", () => {
    const store = new Store();
    const replyItem: Item = {
      id: "item_1",
      lane: LANE,
      run_id: "r_1",
      kind: "assistant",
      status: "done",
      ts: 50_000,
      ended: 50_000,
      name: null,
      call_id: null,
      body: { text: "主时钟超前的回复" },
      blob: null,
      truncated: false,
      live_key: null,
    };
    const taskItem: Item = {
      ...replyItem,
      id: "item_t1",
      lane: taskLane("t_42"),
      ts: 80_000,
      ended: 80_000,
    };
    store.bootstrap({
      ...makeBoot(10, "时钟偏移测试"),
      timelines: {
        th_252: { entries: [{ entity: "item", id: "item_1", ts: 50_000, data: replyItem }], next_before: null },
        t_42: { entries: [{ entity: "item", id: "item_t1", ts: 80_000, data: taskItem }], next_before: null },
      },
    });

    const conn = new FakeWriteConn();
    let n = 0;
    const writes = new Writes({ conn, store, newId: () => `op_skew_0000000${++n}` });
    let clockNow = 10_000; // client clock is 40s behind Hub
    const actions = makeActions(writes, store, () => "dev_self", () => clockNow);

    void actions.sendMessage(makeThread("时钟偏移测试"), "第一句");
    void actions.sendMessage(makeThread("时钟偏移测试"), "第二句");
    const tl = store.timeline(LANE);
    assert.deepEqual(tl.map((r) => r.id), ["item_1", "op:op_skew_00000001", "op:op_skew_00000002"]);
    assert.equal(tl[1]!.ts, 50_001);
    assert.equal(tl[2]!.ts, 50_002);

    // When local clock is ahead, now() is used directly
    clockNow = 60_000;
    void actions.sendMessage(makeThread("时钟偏移测试"), "第三句");
    assert.equal(store.timeline(LANE).at(-1)?.ts, 60_000);

    // steerTask also clamps above latest task timeline ts
    clockNow = 10_000;
    void actions.steerTask("t_42", "顺便检查边界");
    const taskTl = store.timeline(taskLane("t_42"));
    assert.deepEqual(taskTl.map((r) => r.id), ["item_t1", "op:op_skew_00000004"]);
    assert.equal(taskTl[1]!.ts, 80_001);
  });
});

describe("Issue #252 — 5. runtime isBooted & subscribeBooted", () => {
  const makeFakeSocket = (): SocketLike => ({
    binaryType: "arraybuffer",
    send() {},
    close() {},
    onopen: null,
    onmessage: null,
    onclose: null,
    onerror: null,
  });

  const makeFakeDevice = (overrides: Partial<DeviceApi> = {}): DeviceApi => ({
    platform: "macos",
    canPair: true,
    publicKey: async () => "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    sign: async () => "sig",
    keyInfo: async () => "test-key",
    pairing: async () => null,
    beginPair: async () => ({ ok: true, reloading: true }),
    pendingPair: async () => null,
    savePairing: async () => {},
    forget: async () => {},
    onLink: () => () => {},
    ...overrides,
  });

  it("flips isBooted() true only after pairing lookup finishes (eliminating UnpairedWelcome cold-start flash)", async () => {
    let resolvePairing!: (p: Pairing | null) => void;
    const pairingPromise = new Promise<Pairing | null>((resolve) => {
      resolvePairing = resolve;
    });
    const storedPairing: Pairing = {
      hub_pk: "hub-pk-boot",
      relay: "wss://relay.example.invalid/v1/peer",
      device_id: "dev-boot",
      role: "client",
    };

    const rt = createClientRuntime({
      device: makeFakeDevice({ pairing: () => pairingPromise }),
      openSocket: makeFakeSocket,
    });

    assert.equal(rt.isBooted(), false);
    const seen: Array<{ booted: boolean; hasPairing: boolean }> = [];
    const unsub = rt.subscribeBooted(() => {
      seen.push({ booted: rt.isBooted(), hasPairing: rt.getPairing() !== null });
    });

    const pBoot = rt.boot();
    await flushMicrotasks();
    assert.equal(rt.isBooted(), false);
    assert.equal(seen.length, 0);

    resolvePairing(storedPairing);
    await pBoot;
    assert.equal(rt.isBooted(), true);
    assert.deepEqual(seen, [{ booted: true, hasPairing: true }], "pairing is already set when booted notifies");

    // Calling boot() again is idempotent and does not re-notify
    await rt.boot();
    assert.equal(seen.length, 1);

    unsub();
    await rt.unpair();
  });

  it("notifies subscribeBooted on unpaired cold start as well", async () => {
    const rt = createClientRuntime({
      device: makeFakeDevice({ pairing: async () => null, pendingPair: async () => null }),
      openSocket: makeFakeSocket,
    });
    assert.equal(rt.isBooted(), false);
    let calls = 0;
    const unsub = rt.subscribeBooted(() => {
      calls++;
    });
    await rt.boot();
    assert.equal(rt.isBooted(), true);
    assert.equal(rt.getPairing(), null);
    assert.equal(calls, 1);
    unsub();
  });
});

describe("Issue #252 — 6. w5/actions optimistic patches & v0.27 Writes helpers", () => {
  const PERSON: Person = {
    id: "p1",
    name: "林清",
    circle: "work",
    note: "产品同学",
    first_seen: 100,
    last_seen: 200,
    status: "active",
    merged_into: null,
  };
  const RELATION: Relation = {
    id: "rel1",
    a: 1,
    b: 2,
    rel: "同事",
    conf: "INFERRED",
    src: "agent",
    evidence: "群里一起对过稿",
    ts: 300,
    status: "active",
  };
  const OUTLOOK: Outlook = {
    id: "o9",
    horizon: "week",
    period: "2026-W50",
    lane: null,
    parent_id: null,
    text: "这周留意节奏别排太满",
    why_refs: ["review:1"],
    look_for: null,
    revisit_at: "2026-12-13",
    reading_ids: [],
    frozen_hash: "h1",
    status: "sent",
    matter_id: null,
    ts: 400,
    revisits: [],
  };

  it("applies and rolls back optimistic patches for patchPerson, actRelation, and dismiss('outlook')", async () => {
    const store = new Store();
    store.bootstrap(makeBoot(10, "W5测试"));
    store.current("person", PERSON, 10);
    store.current("relation", RELATION, 10);
    store.current("outlook", OUTLOOK, 10);

    const conn = new FakeWriteConn();
    let n = 0;
    const writes = new Writes({ conn, store, newId: () => `op_w5opt_000000${++n}` });
    const w5 = makeW5Actions(writes, store, () => 2_000);

    // 1) patchPerson optimistic update + rollback on 400
    const pPerson = w5.patchPerson("p1", { name: " 林清改名 ", circle: "friend", hidden: true });
    assert.equal(store.get("person", "p1")?.data.name, "林清改名");
    assert.equal(store.get("person", "p1")?.data.circle, "friend");
    assert.equal(store.get("person", "p1")?.data.status, "hidden");
    conn.answer(0, 400, { error: "bad" });
    assert.equal((await pPerson).ok, false);
    assert.equal(store.get("person", "p1")?.data.name, "林清");
    assert.equal(store.get("person", "p1")?.data.status, "active");

    // 2) actRelation confirm + drop optimistic updates & rollback
    const pRelConfirm = w5.actRelation("rel1", "confirm");
    assert.equal(store.get("relation", "rel1")?.data.conf, "EXTRACTED");
    conn.answer(1, 500, { error: "boom" });
    assert.equal((await pRelConfirm).ok, false);
    assert.equal(store.get("relation", "rel1")?.data.conf, "INFERRED");

    const pRelDrop = w5.actRelation("rel1", "drop");
    assert.equal(store.get("relation", "rel1")?.data.status, "dropped");
    conn.answer(2, 200, { relation: { ...RELATION, status: "dropped" } }, 11);
    store.beat(11);
    assert.equal((await pRelDrop).ok, true);

    // 3) dismiss("outlook:o9") hides outlook immediately and restores on refusal
    const pOutlook = w5.dismiss("outlook:o9", "不需要");
    assert.equal(store.get("outlook", "o9"), undefined);
    assert.equal(store.list("outlook").some((r) => r.data.id === "o9"), false);
    conn.answer(3, 404, { error: "missing" });
    assert.equal((await pOutlook).ok, false);
    assert.equal(store.get("outlook", "o9")?.data.id, "o9");
  });

  it("exposes Writes-backed v0.27 helpers registered in protocol WRITES with client_op_id and offline queuing", async () => {
    assert.equal(routeOf("PATCH", "/api/v1/rooms/rm_1")?.kind, "optimistic");
    assert.equal(routeOf("POST", "/api/v1/rooms/rm_1/messages")?.kind, "optimistic");
    assert.equal(routeOf("PATCH", "/api/v1/tasks/t_1")?.kind, "confirmed");
    assert.equal(routeOf("PATCH", "/api/v1/matters/42/stage")?.kind, "confirmed");
    assert.equal(routeOf("POST", "/api/v1/memory/kb-claim-stage")?.kind, "confirmed");
    assert.equal(routeOf("POST", "/api/v1/threads/th_252/compact")?.kind, "confirmed");
    assert.equal(routeOf("PATCH", "/api/v1/artifacts/art_1")?.kind, "confirmed");

    const store = new Store();
    store.bootstrap(makeBoot(10, "v0.27路由"));
    const conn = new FakeWriteConn();
    conn.live = false; // verify offline queuing too
    let n = 0;
    const writes = new Writes({ conn, store, newId: () => `op_v27_0000000${++n}` });
    const w5 = makeW5Actions(writes, store, () => 3_000);

    const calls = [
      w5.patchRoom("rm_1", { title: "作战室改名" }),
      w5.postRoomMessage("rm_1", { text: "请看方案", mode: "queue" }),
      w5.patchTask("t_1", { review_state: "in_review" }),
      w5.patchMatterStage("42", { board_stage: "active", why: "看板拖动" }),
      w5.kbClaimStage({ claim_id: "c_1", stage: "verified", note: "已核实" }),
      w5.compactThread("th_252", { keep_recent: 12 }),
      w5.patchArtifact("art_1", { allow_network: false }),
    ];

    assert.equal(conn.sent.length, 0, "all 7 v0.27 writes queue cleanly while offline");
    conn.reconnect();
    assert.equal(conn.sent.length, 7, "all 7 distinct targets flush concurrently on reconnect");

    assert.deepEqual(
      conn.sent.map((r) => `${r.method} ${r.path}`),
      [
        "PATCH /api/v1/rooms/rm_1",
        "POST /api/v1/rooms/rm_1/messages",
        "PATCH /api/v1/tasks/t_1",
        "PATCH /api/v1/matters/42/stage",
        "POST /api/v1/memory/kb-claim-stage",
        "POST /api/v1/threads/th_252/compact",
        "PATCH /api/v1/artifacts/art_1",
      ],
    );
    for (const r of conn.sent) assert.ok(r.client_op_id, `${r.path} must carry client_op_id`);

    conn.sent.forEach((_, idx) => conn.answer(idx, 200, { ok: true }, 11 + idx));
    store.beat(20);
    const out = await Promise.all(calls);
    for (const r of out) assert.equal(r.ok, true);
  });
});

describe("Issue #252 — 7. render/links.ts phishing mismatch checks", () => {
  it("flags deceptive host:port, host?query, and host#frag link texts without slash", () => {
    const deceptive = [
      "https://good.example:443",
      "http://good.example:8080",
      "good.example:443",
      "good.example:8443?login=1",
      "good.example?login=1",
      "https://good.example?login=1",
      "good.example#signin",
      "https://good.example#signin",
      "  GOOD.EXAMPLE:443  ",
    ];
    for (const text of deceptive) {
      const v = classifyLink("https://evil.example/steal", text);
      assert.equal(v.ok, true, text);
      assert.equal(v.mismatch, true, `expected mismatch for deceptive text: ${text}`);
    }
  });

  it("does not flag same-host port/query/hash links or normal prose labels", () => {
    assert.equal(classifyLink("https://good.example/login", "https://good.example:443").mismatch, false);
    assert.equal(classifyLink("https://good.example/login", "good.example:443").mismatch, false);
    assert.equal(classifyLink("https://good.example/?login=1", "good.example?login=1").mismatch, false);
    assert.equal(classifyLink("https://good.example/#top", "good.example#top").mismatch, false);
    assert.equal(classifyLink("https://evil.example/doc", "查看原消息").mismatch, false);
    assert.equal(classifyLink("https://evil.example/pr/42", "PR #42").mismatch, false);
  });
});
