// Regression tests for Issue #321:
// 1. live zombie socket probe on resumeForeground() -> timeout/failure resets backoff & reconnects with zero wait;
// 2. live active/healthy socket (recent frame or 200 probe) does not trigger unnecessary reconnect;
// 3. retry / waiting_hub resumeForeground() & retryNow() reset escalated backoff and connect immediately;
// 4. connecting / handshake / auth / sync stuck >= foregroundStuckSetupMs rebuild immediately, < threshold not killed;
// 5. deduplicated in-flight probes and clean probe timer teardown across stop() / #fail() / socket close / reset.
import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { Thread } from "../../../protocol/api/entities.ts";
import type { BootstrapRes } from "../../../protocol/api/stream.ts";
import { CLOSE_HUB_OFFLINE } from "../../../protocol/envelope.ts";
import { encodeFrame, parseFrame, type Frame, type Req } from "../../../protocol/frames.ts";
import { generateNoiseKeyPair, respond, type Transport } from "../../../protocol/noise/channel.ts";
import { b64u } from "../../../protocol/pair.ts";
import { PROTOCOL } from "../../../protocol/version.ts";
import { BACKOFF_MS } from "../src/conn/backoff.ts";
import { Connection, type ConnState, type Pairing, type Signer, type SocketLike } from "../src/conn/machine.ts";
import { Store } from "../src/store/store.ts";

const makeThread = (title: string): Thread => ({
  id: "th_321",
  lane: "console:t:th_321",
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
  closed: boolean;
  openNow(): void;
  sendFrame(f: Frame): void;
  respondReq(id: number, status: number, body?: unknown, seq?: number): void;
  closeFromPeer(code?: number, reason?: string): void;
}

function createNoiseHarness(opts: {
  autoOpen?: boolean | ((idx: number) => boolean);
  autoHandshakeReply?: boolean | ((idx: number) => boolean);
  throwOnSendReq?: (idx: number, req: Req) => Error | null;
  onReq?: (session: SessionHarness, req: Req, idx: number) => void;
} = {}) {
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
    const idx = sessions.length;
    let transport: Transport | null = null;
    const reqs: Req[] = [];
    const session: SessionHarness = {
      sock: null as unknown as SocketLike,
      reqs,
      closed: false,
      openNow() {
        if (!session.closed) sock.onopen?.();
      },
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
          const sendReply =
            typeof opts.autoHandshakeReply === "function"
              ? opts.autoHandshakeReply(idx)
              : (opts.autoHandshakeReply ?? true);
          if (sendReply) {
            queueMicrotask(() => {
              if (!session.closed) sock.onmessage?.({ data: out.reply });
            });
          }
          return;
        }
        const whole = transport.open(data);
        if (!whole) return;
        const frame = parseFrame(new TextDecoder("utf-8", { fatal: true }).decode(whole));
        if (!frame || frame.t !== "req") return;
        const err = opts.throwOnSendReq?.(idx, frame);
        if (err) throw err;
        reqs.push(frame);
        opts.onReq?.(session, frame, idx);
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
    const shouldOpen = typeof opts.autoOpen === "function" ? opts.autoOpen(idx) : (opts.autoOpen ?? true);
    if (shouldOpen) {
      queueMicrotask(() => {
        if (!session.closed) sock.onopen?.();
      });
    }
    return sock;
  };

  return { pairing, signer, openSocket, sessions };
}

describe("Issue #321 — foreground resume, zombie probe, stuck setup & backoff reset", () => {
  it("live zombie socket (blackhole) times out within default 3.5s, resets backoff, and reconnects with zero wait", async () => {
    const clock = new FakeClock();
    const store = new Store();
    let probeCount = 0;

    const harness = createNoiseHarness({
      onReq(session, req, idx) {
        if (req.path === "/api/v1/meta") {
          if (idx === 0 && session.reqs.filter((r) => r.path === "/api/v1/meta").length > 1) {
            probeCount++;
            return; // session 0 blackholes foreground probe
          }
          session.respondReq(req.id, 200, {
            hub_sha: `sha-${idx}`,
            protocol: { current: PROTOCOL.current, min: PROTOCOL.min },
          });
          return;
        }
        if (req.path === "/api/v1/bootstrap") {
          session.respondReq(req.id, 200, makeBoot(10 + idx, `恢复-${idx}`));
          return;
        }
        if (req.path === "/api/v1/stream") {
          session.respondReq(req.id, 200, { seq: 10 + idx, reset: false });
        }
      },
    });

    const states: ConnState["s"][] = [];
    const conn = new Connection({
      openSocket: harness.openSocket,
      signer: harness.signer,
      store,
      setTimeout: clock.setTimeout,
      clearTimeout: clock.clearTimeout,
      now: clock.now,
    });
    conn.subscribe((s) => states.push(s.s));

    conn.start({ pairing: harness.pairing });
    await flushMicrotasks();
    assert.equal(conn.state.s, "live");
    assert.equal(harness.sessions.length, 1);

    // Silent for >= 3_000ms (default foregroundProbeStaleMs)
    await clock.advance(3_000);
    conn.resumeForeground();
    await flushMicrotasks();
    assert.equal(probeCount, 1);
    assert.equal(conn.state.s, "live", "probe still in flight before 3.5s timeout");
    assert.equal(harness.sessions.length, 1);

    // Just before 3_500ms: still waiting
    await clock.advance(3_499);
    assert.equal(conn.state.s, "live");
    assert.equal(harness.sessions.length, 1);

    // Crossing 3_500ms drops zombie socket and opens session 2 immediately with ZERO wait (never enters retry)
    await clock.advance(1);
    assert.equal(harness.sessions[0]!.closed, true);
    assert.equal(harness.sessions.length, 2);
    assert.equal(conn.state.s, "live");
    assert.equal(states.includes("retry"), false, "zero-wait reconnect skips retry delay");

    // Verify backoff is reset at 0 if session 2 subsequently drops
    harness.sessions[1]!.closeFromPeer(1006, "after-recovery-drop");
    await flushMicrotasks();
    const afterDrop = stateOf(conn);
    assert.equal(afterDrop.s, "retry");
    if (afterDrop.s === "retry") {
      assert.equal(afterDrop.at - clock.now(), BACKOFF_MS[0]);
    }

    conn.stop();
    assert.equal(clock.activeCount(), 0);
  });

  it("live probe failure (500 status, synchronous send throw, or peer 1006 on probe) immediately drops and reconnects with zero wait", async () => {
    for (const mode of ["http500", "sendThrow", "peerClose"] as const) {
      const clock = new FakeClock();
      const store = new Store();
      const harness = createNoiseHarness({
        throwOnSendReq(idx, req) {
          if (mode === "sendThrow" && idx === 0 && req.path === "/api/v1/meta" && harness.sessions[0]!.reqs.length >= 3) {
            return new Error("EPIPE zombie socket");
          }
          return null;
        },
        onReq(session, req, idx) {
          if (req.path === "/api/v1/meta") {
            const isProbe = idx === 0 && session.reqs.filter((r) => r.path === "/api/v1/meta").length > 1;
            if (isProbe) {
              if (mode === "http500") session.respondReq(req.id, 500, { error: "bad gateway" });
              if (mode === "peerClose") session.closeFromPeer(1006, "rst on probe");
              return;
            }
            session.respondReq(req.id, 200, {
              hub_sha: `sha-${mode}`,
              protocol: { current: PROTOCOL.current, min: PROTOCOL.min },
            });
            return;
          }
          if (req.path === "/api/v1/bootstrap") {
            session.respondReq(req.id, 200, makeBoot(1, `mode-${mode}`));
            return;
          }
          if (req.path === "/api/v1/stream") {
            session.respondReq(req.id, 200, { seq: 1, reset: false });
          }
        },
      });

      const states: ConnState["s"][] = [];
      const conn = new Connection({
        openSocket: harness.openSocket,
        signer: harness.signer,
        store,
        setTimeout: clock.setTimeout,
        clearTimeout: clock.clearTimeout,
        now: clock.now,
        foregroundProbeStaleMs: 100,
        foregroundProbeTimeoutMs: 500,
        beatTimeoutMs: 0,
      });
      conn.subscribe((s) => states.push(s.s));

      conn.start({ pairing: harness.pairing });
      await flushMicrotasks();
      assert.equal(conn.state.s, "live");

      await clock.advance(100);
      conn.resumeForeground();
      await flushMicrotasks();

      assert.equal(harness.sessions[0]!.closed, true, `${mode}: zombie socket dropped`);
      assert.equal(harness.sessions.length, 2, `${mode}: reconnected immediately`);
      assert.equal(conn.state.s, "live", `${mode}: recovered to live`);
      assert.equal(states.includes("retry"), false, `${mode}: zero-wait reconnect without retry`);
      assert.equal(clock.activeCount(), 0);
      conn.stop();
    }
  });

  it("live healthy connection (fresh frame or 200 probe) does NOT trigger unnecessary reconnect", async () => {
    const clock = new FakeClock();
    const store = new Store();
    let metaCount = 0;

    const harness = createNoiseHarness({
      onReq(session, req) {
        if (req.path === "/api/v1/meta") {
          metaCount++;
          session.respondReq(req.id, 200, {
            hub_sha: "sha-healthy",
            protocol: { current: PROTOCOL.current, min: PROTOCOL.min },
          });
          return;
        }
        if (req.path === "/api/v1/bootstrap") {
          session.respondReq(req.id, 200, makeBoot(5, "健康连接"));
          return;
        }
        if (req.path === "/api/v1/stream") {
          session.respondReq(req.id, 200, { seq: 5, reset: false });
        }
      },
    });

    const conn = new Connection({
      openSocket: harness.openSocket,
      signer: harness.signer,
      store,
      setTimeout: clock.setTimeout,
      clearTimeout: clock.clearTimeout,
      now: clock.now,
    });

    conn.start({ pairing: harness.pairing });
    await flushMicrotasks();
    assert.equal(conn.state.s, "live");
    assert.equal(metaCount, 1);

    // 1) Within stale threshold (< 3_000ms): no probe sent
    await clock.advance(2_999);
    conn.resumeForeground();
    await flushMicrotasks();
    assert.equal(metaCount, 1);
    assert.equal(harness.sessions.length, 1);

    // 2) Inbound frame (beat) refreshes #lastRecvAt so another 2_999ms later still skips probe
    harness.sessions[0]!.sendFrame({ t: "beat", seq: 6 });
    await flushMicrotasks();
    await clock.advance(2_999);
    conn.resumeForeground();
    await flushMicrotasks();
    assert.equal(metaCount, 1);
    assert.equal(harness.sessions.length, 1);

    // 3) Past stale threshold (>= 3_000ms): sends 1 probe, 200 response clears probe timer and stays on session 0
    await clock.advance(1);
    conn.resumeForeground();
    await flushMicrotasks();
    assert.equal(metaCount, 2);
    assert.equal(harness.sessions.length, 1);
    assert.equal(conn.state.s, "live");
    assert.equal(clock.activeCount(), 1, "only beat watchdog remains after probe 200 clears probe timer");

    // Advancing past probe timeout (3_500ms) does not drop connection
    await clock.advance(4_000);
    assert.equal(conn.state.s, "live");
    assert.equal(harness.sessions.length, 1);

    conn.stop();
    assert.equal(clock.activeCount(), 0);
  });

  it("retry and waiting_hub reset escalated backoff on resumeForeground() and retryNow() and connect immediately", async () => {
    for (const kind of ["retry", "waiting_hub"] as const) {
      const clock = new FakeClock();
      const store = new Store();
      let shouldFail = true;

      const harness = createNoiseHarness({
        autoOpen: false,
        onReq(session, req) {
          if (req.path === "/api/v1/meta") {
            session.respondReq(req.id, 200, {
              hub_sha: `sha-${kind}`,
              protocol: { current: PROTOCOL.current, min: PROTOCOL.min },
            });
          } else if (req.path === "/api/v1/bootstrap") {
            session.respondReq(req.id, 200, makeBoot(1, `重连-${kind}`));
          } else if (req.path === "/api/v1/stream") {
            session.respondReq(req.id, 200, { seq: 1, reset: false });
          }
        },
      });

      const conn = new Connection({
        openSocket: harness.openSocket,
        signer: harness.signer,
        store,
        setTimeout: clock.setTimeout,
        clearTimeout: clock.clearTimeout,
        now: clock.now,
      });

      conn.start({ pairing: harness.pairing });
      const closeCode = kind === "waiting_hub" ? CLOSE_HUB_OFFLINE : 1006;

      // Escalate backoff to maximum 30_000ms: 1s -> 2s -> 5s -> 10s -> 30s
      for (const expectedMs of BACKOFF_MS) {
        const s = harness.sessions.at(-1)!;
        s.closeFromPeer(closeCode, kind);
        await flushMicrotasks();
        const st = stateOf(conn);
        assert.equal(st.s, kind);
        if (st.s === "retry" || st.s === "waiting_hub") {
          assert.equal(st.at - clock.now(), expectedMs);
        }
        if (expectedMs < 30_000) {
          await clock.advance(expectedMs);
        }
      }

      // Currently sitting on 30_000ms timer; resumeForeground() must cancel timer, reset backoff, and connect NOW
      const sessionsBefore = harness.sessions.length;
      conn.resumeForeground();
      assert.equal(stateOf(conn).s, "connecting");
      assert.equal(harness.sessions.length, sessionsBefore + 1);
      assert.equal(clock.activeCount(), 1, "only new setupTimer active, old 30s retry timer cleared");

      // If this immediate attempt fails again, backoff MUST have reset to 1_000ms (not 30_000ms)
      if (shouldFail) {
        shouldFail = false;
        harness.sessions.at(-1)!.closeFromPeer(closeCode, "still down");
        await flushMicrotasks();
        const st = stateOf(conn);
        assert.equal(st.s, kind);
        if (st.s === "retry" || st.s === "waiting_hub") {
          assert.equal(st.at - clock.now(), BACKOFF_MS[0]);
        }
      }

      // Direct retryNow() also resets backoff and connects immediately
      await clock.advance(BACKOFF_MS[0]); // 1s -> triggers next attempt; drop it once to reach 2s
      harness.sessions.at(-1)!.closeFromPeer(closeCode, "bump to 2s");
      await flushMicrotasks();
      const bumpSt = stateOf(conn);
      if (bumpSt.s === "retry" || bumpSt.s === "waiting_hub") assert.equal(bumpSt.at - clock.now(), BACKOFF_MS[1]);

      const beforeManual = harness.sessions.length;
      conn.retryNow();
      assert.equal(stateOf(conn).s, "connecting");
      assert.equal(harness.sessions.length, beforeManual + 1);

      // Fail once after manual retryNow() to prove manual retryNow() also reset backoff to 1_000ms
      harness.sessions.at(-1)!.closeFromPeer(closeCode, "check reset");
      await flushMicrotasks();
      const resetSt = stateOf(conn);
      if (resetSt.s === "retry" || resetSt.s === "waiting_hub") assert.equal(resetSt.at - clock.now(), BACKOFF_MS[0]);

      // Finally succeed
      conn.resumeForeground();
      harness.sessions.at(-1)!.openNow();
      await flushMicrotasks();
      assert.equal(stateOf(conn).s, "live");
      conn.stop();
      assert.equal(clock.activeCount(), 0);
    }
  });

  it("connecting / handshake / auth / sync stuck past threshold rebuild immediately, and below threshold are NOT killed", async () => {
    // 1) connecting stuck
    {
      const clock = new FakeClock();
      const store = new Store();
      const harness = createNoiseHarness({
        autoOpen: (idx) => idx > 2,
        onReq(session, req) {
          if (req.path === "/api/v1/meta") {
            session.respondReq(req.id, 200, { hub_sha: "sha-conn", protocol: { current: PROTOCOL.current, min: PROTOCOL.min } });
          } else if (req.path === "/api/v1/bootstrap") {
            session.respondReq(req.id, 200, makeBoot(1, "connecting恢复"));
          } else if (req.path === "/api/v1/stream") {
            session.respondReq(req.id, 200, { seq: 1, reset: false });
          }
        },
      });

      const conn = new Connection({
        openSocket: harness.openSocket,
        signer: harness.signer,
        store,
        setTimeout: clock.setTimeout,
        clearTimeout: clock.clearTimeout,
        now: clock.now,
      });

      // Escalate backoff to 5_000ms first to verify stuck-connecting rebuild also resets backoff
      conn.start({ pairing: harness.pairing });
      harness.sessions[0]!.closeFromPeer(1006);
      await clock.advance(1_000); // backoff was 1s, next will be 2s
      harness.sessions[1]!.closeFromPeer(1006);
      await clock.advance(2_000); // now session index 2 is in connecting with backoff attempts=2 (next would be 5s)
      assert.equal(conn.state.s, "connecting");
      const stuckIdx = harness.sessions.length - 1;

      // Below threshold (4_999ms < 5_000ms): must NOT kill connecting socket
      await clock.advance(4_999);
      conn.resumeForeground();
      assert.equal(harness.sessions.length, stuckIdx + 1);
      assert.equal(harness.sessions[stuckIdx]!.closed, false);

      // Cross 5_000ms threshold: kills stuck socket, resets backoff, immediately creates next session
      await clock.advance(1);
      conn.resumeForeground();
      assert.equal(harness.sessions[stuckIdx]!.closed, true);
      assert.equal(harness.sessions.length, stuckIdx + 2);

      // Verify backoff was reset (if rebuilt socket drops immediately, retry is 1_000ms not 5_000ms)
      harness.sessions.at(-1)!.closeFromPeer(1006);
      await flushMicrotasks();
      const retrySt = stateOf(conn);
      assert.equal(retrySt.s, "retry");
      if (retrySt.s === "retry") assert.equal(retrySt.at - clock.now(), BACKOFF_MS[0]);

      conn.stop();
      assert.equal(clock.activeCount(), 0);
    }

    // 2) handshake & auth stuck
    for (const stuckStage of ["handshake", "auth"] as const) {
      const clock = new FakeClock();
      const store = new Store();
      const harness = createNoiseHarness({
        autoHandshakeReply: (idx) => (stuckStage === "handshake" ? idx > 0 : true),
        onReq(session, req, idx) {
          if (req.path === "/api/v1/meta") {
            if (stuckStage === "auth" && idx === 0) return; // hang initial meta
            session.respondReq(req.id, 200, { hub_sha: `sha-${stuckStage}`, protocol: { current: PROTOCOL.current, min: PROTOCOL.min } });
          } else if (req.path === "/api/v1/bootstrap") {
            session.respondReq(req.id, 200, makeBoot(2, stuckStage));
          } else if (req.path === "/api/v1/stream") {
            session.respondReq(req.id, 200, { seq: 2, reset: false });
          }
        },
      });

      const conn = new Connection({
        openSocket: harness.openSocket,
        signer: harness.signer,
        store,
        setTimeout: clock.setTimeout,
        clearTimeout: clock.clearTimeout,
        now: clock.now,
        foregroundStuckSetupMs: 5_000,
      });

      conn.start({ pairing: harness.pairing });
      await flushMicrotasks();
      assert.equal(conn.state.s, stuckStage);

      await clock.advance(4_999);
      conn.resumeForeground();
      assert.equal(harness.sessions.length, 1);
      assert.equal(harness.sessions[0]!.closed, false);

      await clock.advance(1);
      conn.resumeForeground();
      assert.equal(harness.sessions[0]!.closed, true);
      assert.equal(harness.sessions.length, 2);
      await flushMicrotasks();
      assert.equal(conn.state.s, "live");

      conn.stop();
      assert.equal(clock.activeCount(), 0);
    }

    // 3) sync stuck + reset-into-sync must not be prematurely killed
    {
      const clock = new FakeClock();
      const store = new Store();
      let bootCall = 0;
      const harness = createNoiseHarness({
        onReq(session, req) {
          if (req.path === "/api/v1/meta") {
            session.respondReq(req.id, 200, { hub_sha: "sha-sync", protocol: { current: PROTOCOL.current, min: PROTOCOL.min } });
          } else if (req.path === "/api/v1/bootstrap") {
            bootCall++;
            if (bootCall === 1 || bootCall === 3) return; // session 0 hangs in sync; bootCall 3 holds resync in sync
            session.respondReq(req.id, 200, makeBoot(10, "sync恢复"));
          } else if (req.path === "/api/v1/stream") {
            session.respondReq(req.id, 200, { seq: 10, reset: false });
          }
        },
      });

      const conn = new Connection({
        openSocket: harness.openSocket,
        signer: harness.signer,
        store,
        setTimeout: clock.setTimeout,
        clearTimeout: clock.clearTimeout,
        now: clock.now,
        beatTimeoutMs: 0,
      });

      conn.start({ pairing: harness.pairing });
      await flushMicrotasks();
      assert.equal(conn.state.s, "sync");

      await clock.advance(4_999);
      conn.resumeForeground();
      assert.equal(harness.sessions.length, 1);

      await clock.advance(1);
      conn.resumeForeground();
      assert.equal(harness.sessions[0]!.closed, true);
      assert.equal(harness.sessions.length, 2);
      await flushMicrotasks();
      assert.equal(conn.state.s, "live");

      // After being live 10s, a server reset enters sync and refreshes #stateEnteredAt (must NOT be killed 1s later)
      await clock.advance(10_000);
      harness.sessions[1]!.sendFrame({ t: "reset" });
      await flushMicrotasks();
      assert.equal(stateOf(conn).s, "sync");
      await clock.advance(1_000);
      conn.resumeForeground();
      assert.equal(harness.sessions.length, 2, "resync just entered 1s ago must not be misclassified as stuck");

      conn.stop();
      assert.equal(clock.activeCount(), 0);
    }
  });

  it("deduplicates concurrent resumeForeground() probes and leaves zero timers on stop(), #fail(), peer close, and reset", async () => {
    const clock = new FakeClock();
    const store = new Store();
    let probeReqs = 0;
    let holdBootstrap = false;

    const harness = createNoiseHarness({
      onReq(session, req) {
        if (req.path === "/api/v1/meta") {
          if (session.reqs.filter((r) => r.path === "/api/v1/meta").length > 1) {
            probeReqs++;
            return; // hold in-flight
          }
          session.respondReq(req.id, 200, { hub_sha: "sha-dedupe", protocol: { current: PROTOCOL.current, min: PROTOCOL.min } });
        } else if (req.path === "/api/v1/bootstrap") {
          if (holdBootstrap) return;
          session.respondReq(req.id, 200, makeBoot(1, "去重测试"));
        } else if (req.path === "/api/v1/stream") {
          session.respondReq(req.id, 200, { seq: 1, reset: false });
        }
      },
    });

    const conn = new Connection({
      openSocket: harness.openSocket,
      signer: harness.signer,
      store,
      setTimeout: clock.setTimeout,
      clearTimeout: clock.clearTimeout,
      now: clock.now,
      beatTimeoutMs: 35_000,
    });

    conn.start({ pairing: harness.pairing });
    await flushMicrotasks();
    assert.equal(conn.state.s, "live");
    assert.equal(clock.activeCount(), 1); // beat watchdog

    await clock.advance(3_000);
    // Repeated burst (e.g. visibilitychange + online)
    conn.resumeForeground();
    conn.resumeForeground();
    conn.resumeForeground();
    await clock.advance(500);
    conn.resumeForeground();
    await flushMicrotasks();

    assert.equal(probeReqs, 1, "must deduplicate in-flight probe requests");
    assert.equal(clock.activeCount(), 2, "only beat watchdog + 1 probe timer");

    // 1) stop() clears probe timer & beat watchdog immediately
    conn.stop();
    assert.equal(clock.activeCount(), 0);
    await clock.advance(60_000);
    assert.equal(conn.state.s, "stopped");
    assert.equal(harness.sessions.length, 1);

    // 2) reset frame while probe in-flight clears probe timer
    conn.start({ pairing: harness.pairing });
    await flushMicrotasks();
    await clock.advance(3_000);
    conn.resumeForeground();
    assert.equal(clock.activeCount(), 2);
    holdBootstrap = true;
    harness.sessions[1]!.sendFrame({ t: "reset" });
    await flushMicrotasks();
    assert.equal(stateOf(conn).s, "sync");
    assert.equal(clock.activeCount(), 1, "only syncTimer remains; probe timer was cleared by reset");

    conn.stop();
    assert.equal(clock.activeCount(), 0);

    // 3) #fail("beat timeout") while probe is in flight clears #probeTimer cleanly
    {
      const failClock = new FakeClock();
      const failStore = new Store();
      const failHarness = createNoiseHarness({
        onReq(session, req) {
          if (req.path === "/api/v1/meta") {
            if (session.reqs.filter((r) => r.path === "/api/v1/meta").length > 1) return; // blackhole probe
            session.respondReq(req.id, 200, { hub_sha: "sha-fail", protocol: { current: PROTOCOL.current, min: PROTOCOL.min } });
          } else if (req.path === "/api/v1/bootstrap") {
            session.respondReq(req.id, 200, makeBoot(1, "fail清理"));
          } else if (req.path === "/api/v1/stream") {
            session.respondReq(req.id, 200, { seq: 1, reset: false });
          }
        },
      });
      const failConn = new Connection({
        openSocket: failHarness.openSocket,
        signer: failHarness.signer,
        store: failStore,
        setTimeout: failClock.setTimeout,
        clearTimeout: failClock.clearTimeout,
        now: failClock.now,
        beatTimeoutMs: 5_000,
        foregroundProbeStaleMs: 3_000,
        foregroundProbeTimeoutMs: 3_500,
      });
      failConn.start({ pairing: failHarness.pairing });
      await flushMicrotasks();
      assert.equal(stateOf(failConn).s, "live");

      await failClock.advance(4_000);
      failConn.resumeForeground(); // probe armed for +3_500ms (t + 7_500)
      assert.equal(failClock.activeCount(), 2);

      // 1_000ms later, beat watchdog fires #fail("beat timeout") at 5_000ms -> MUST clear #probeTimer
      await failClock.advance(1_000);
      assert.equal(stateOf(failConn).s, "retry");
      assert.equal(failClock.activeCount(), 1, "only retry timer remains after #fail() clears probeTimer");

      // Backoff expires and session 2 recovers; advancing past old +3_500ms causes zero phantom drops
      await failClock.advance(1_000);
      assert.equal(stateOf(failConn).s, "live");
      await failClock.advance(3_000);
      assert.equal(stateOf(failConn).s, "live");
      failConn.stop();
      assert.equal(failClock.activeCount(), 0);
    }

    // 4) real timers: probe timeout + stop() leaves zero dangling Node event-loop handles
    const realStore = new Store();
    const realHarness = createNoiseHarness({
      onReq(session, req) {
        if (req.path === "/api/v1/meta") {
          if (session.reqs.filter((r) => r.path === "/api/v1/meta").length > 1) return;
          session.respondReq(req.id, 200, { hub_sha: "sha-real", protocol: { current: PROTOCOL.current, min: PROTOCOL.min } });
        } else if (req.path === "/api/v1/bootstrap") {
          session.respondReq(req.id, 200, makeBoot(1, "真实timer"));
        } else if (req.path === "/api/v1/stream") {
          session.respondReq(req.id, 200, { seq: 1, reset: false });
        }
      },
    });
    const realConn = new Connection({
      openSocket: realHarness.openSocket,
      signer: realHarness.signer,
      store: realStore,
      foregroundProbeStaleMs: 10,
      foregroundProbeTimeoutMs: 25,
      beatTimeoutMs: 0,
    });
    realConn.start({ pairing: realHarness.pairing });
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(realConn.state.s, "live");
    realConn.resumeForeground();
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(realHarness.sessions.length >= 2, true);
    realConn.stop();
  });
});
